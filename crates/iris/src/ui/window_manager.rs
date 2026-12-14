//! App-level multi-window coordinator (`WindowManager` GPUI `Global`).
//!
//! Owns process-wide singletons shared across all open player windows:
//! - shared `Arc<PluginHost>` (up to `MAX_PLUGIN_WINDOWS` concurrent plugin sessions; 5th+ degrade cleanly to native-only)
//! - singleton `Arc<PluginUpdaterHandle>` (`ThreadRole::PluginUpdater`) with deterministic initiating/MRU modal routing
//! - singleton `UpdaterController` (`ThreadRole::AppUpdater`, cap = 1) mirrored into every window's titlebar & Settings UI
//! - single app-level macOS `MediaKeyBridge` (`MPRemoteCommandCenter` / `MPNowPlayingInfoCenter`) with active/playing arbitration
//! - process-wide exclusive active timed playback (`Video | Audio` yield coordination across sibling windows)
//! - single `debug::control_channel()` (`ThreadRole::ControlPipe`, cap = 1)
//!
//! ## Borrow & Re-entrancy Rule
//! Never call `entity.update(cx, ...)`, `handle.update(cx, ...)`, or `cx.open_window(...)`
//! while holding a mutable borrow on `WindowManager` (`cx.global_mut` / `cx.update_global`).
//! Always snapshot handles/state out of `WindowManager`, drop the global borrow, mutate
//! windows, and re-acquire briefly if needed.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::StreamExt;
use gpui::{
    App, AppContext as _, Bounds, DisplayId, Global, Pixels, Size, TitlebarOptions, WeakEntity,
    WindowBackgroundAppearance, WindowBounds, WindowHandle, WindowOptions, point, px, size,
};
use iris_app::{
    AUTO_CHECK_INTERVAL, InitialWindowMode, InitialWindowState, OpenBatchTarget, OpenOrigin,
    OpenRouteDecision, StartupWorkbench, UpdateApplyAction, UpdaterController, UpdaterEvent,
    WindowOccupancy, WorkbenchSyncSnapshot, classify_open_paths, route_open_request,
};
use iris_core::locale::UiLocale;
use iris_core::media_uri::MediaUri;
use iris_core::player::Session;
use iris_core::settings::AutoUpdateMode;
use iris_plugin_host::{PluginHost, PluginRegistry, PluginUpdaterConfig, PluginUpdaterHandle};

use super::{IrisWindow, WindowShell};
use crate::platform;
use crate::theme::ThemeTokens;

const STARTUP_UPDATE_CHECK_DELAY: Duration = Duration::from_secs(3);
const CASCADE_STEP_PX: f32 = 28.0;

/// Initial action dispatched to a newly opened window once its shell initializes.
#[derive(Clone, Debug)]
pub(crate) enum WindowLaunchAction {
    /// Local files/folders/subtitles/packages (or empty for `Cmd/Ctrl+N`).
    Paths(Vec<PathBuf>),
    /// Open a local, HTTP, or plugin media URI with optional display title.
    MediaUri {
        uri: MediaUri,
        title: Option<String>,
    },
    /// Open a local or plugin folder (e.g. right-click folder -> "Open in New Window").
    Folder {
        uri: MediaUri,
        folder_id: Option<String>,
    },
    /// Open a user-submitted stream/plugin URL from the Open URL dialog.
    UserUrl { url: String, resolver: String },
}

/// Plugin lifecycle mutation broadcast from one window to all sibling windows so stale
/// plugin detail views, slider drags, form fields, and per-window SVG caches clear cleanly.
#[derive(Clone, Debug)]
pub(super) enum PluginLifecycleBroadcast {
    Disabled(String),
    Uninstalled(String),
    Reloaded(Vec<String>),
    ResetAppearance(Vec<String>),
}

#[derive(Clone)]
struct ManagedWindow {
    id: u64,
    handle: WindowHandle<IrisWindow>,
    shell: WeakEntity<WindowShell>,
    pending_workbench_edits: usize,
}

pub(crate) struct WindowManager {
    next_id: u64,
    /// Open windows in most-recently-focused (MRU) order (`windows[0]` is active/MRU).
    windows: Vec<ManagedWindow>,
    plugin_host: Arc<PluginHost>,
    github_updater: Arc<PluginUpdaterHandle>,
    plugin_updater_target: Option<u64>,
    updater: UpdaterController,
    media_keys: Option<platform::MediaKeyBridge>,
    now_playing_owner: Option<u64>,
    pending_playback_claims: Vec<u64>,
    shutting_down_app: bool,
    syncing_workbench: bool,
    syncing_stores: bool,
}

impl Global for WindowManager {}

pub(crate) fn centered_on_display(
    desired_size: Size<Pixels>,
    display: Option<Bounds<Pixels>>,
) -> Bounds<Pixels> {
    if let Some(d) = display {
        let w = desired_size
            .width
            .min((d.size.width - px(24.)).max(px(480.)));
        let h = desired_size
            .height
            .min((d.size.height - px(48.)).max(px(300.)));
        Bounds::centered_at(d.center(), size(w, h))
    } else {
        Bounds::new(point(px(0.), px(0.)), desired_size)
    }
}

fn display_matches_candidate(d: Bounds<Pixels>, candidate: Bounds<Pixels>) -> bool {
    if d.contains(&candidate.center()) {
        return true;
    }
    let overlap_x = candidate.right().min(d.right()) - candidate.left().max(d.left());
    let top_min = d.origin.y - px(8.);
    let top_max = d.origin.y + d.size.height - px(60.);
    overlap_x >= px(120.) && candidate.top() >= top_min && candidate.top() <= top_max
}

pub(crate) fn resolve_window_placement<Id: Copy>(
    initial: InitialWindowState,
    displays: &[(Id, Bounds<Pixels>)],
    primary: Option<(Id, Bounds<Pixels>)>,
) -> (WindowBounds, Option<Id>) {
    let desired = size(px(initial.size.0), px(initial.size.1));
    let fallback_display = primary.or_else(|| displays.first().copied());
    let (bounds, display_id) = if let Some((x, y)) = initial.origin {
        let candidate = Bounds::new(point(px(x), px(y)), desired);
        let center = candidate.center();
        let matched = primary
            .filter(|&(_, d)| d.contains(&center))
            .or_else(|| displays.iter().copied().find(|&(_, d)| d.contains(&center)))
            .or_else(|| primary.filter(|&(_, d)| display_matches_candidate(d, candidate)))
            .or_else(|| {
                displays
                    .iter()
                    .copied()
                    .find(|&(_, d)| display_matches_candidate(d, candidate))
            });
        if let Some((id, d)) = matched {
            let w = desired.width.clamp(px(480.), d.size.width.max(px(480.)));
            let h = desired.height.clamp(px(300.), d.size.height.max(px(300.)));
            let min_y = d.origin.y;
            let max_y = (d.origin.y + d.size.height - px(60.)).max(min_y);
            let clamped_y = candidate.origin.y.clamp(min_y, max_y);
            (
                Bounds::new(point(candidate.origin.x, clamped_y), size(w, h)),
                Some(id),
            )
        } else {
            (
                centered_on_display(desired, fallback_display.map(|(_, b)| b)),
                fallback_display.map(|(id, _)| id),
            )
        }
    } else {
        (
            centered_on_display(desired, fallback_display.map(|(_, b)| b)),
            fallback_display.map(|(id, _)| id),
        )
    };

    let window_bounds = match initial.mode {
        InitialWindowMode::Fullscreen => WindowBounds::Fullscreen(bounds),
        InitialWindowMode::Maximized => WindowBounds::Maximized(bounds),
        InitialWindowMode::Windowed => WindowBounds::Windowed(bounds),
    };
    (window_bounds, display_id)
}

/// Computes cascaded windowed bounds (`+28px, +28px`) for a secondary window relative to
/// `anchor`, clamped inside `display` with top-left wrap-around when nearing the display edge.
pub(crate) fn cascade_window_bounds(
    anchor: Option<Bounds<Pixels>>,
    anchor_is_normal: bool,
    default_size: Size<Pixels>,
    display: Bounds<Pixels>,
) -> Bounds<Pixels> {
    let max_w = (display.size.width - px(24.)).max(px(480.));
    let max_h = (display.size.height - px(48.)).max(px(300.));
    let base = match anchor {
        Some(a) if anchor_is_normal => {
            let w = a.size.width.clamp(px(480.), max_w);
            let h = a.size.height.clamp(px(300.), max_h);
            Bounds::new(a.origin, size(w, h))
        }
        _ => centered_on_display(default_size, Some(display)),
    };
    let step = px(CASCADE_STEP_PX);
    let min_x = display.origin.x + px(12.);
    let min_y = display.origin.y + px(24.);
    let max_x = (display.origin.x + display.size.width - base.size.width - px(12.)).max(min_x);
    let max_y = (display.origin.y + display.size.height - base.size.height - px(24.)).max(min_y);

    let mut x = base.origin.x + step;
    let mut y = base.origin.y + step;
    if x > max_x || y > max_y {
        x = (min_x + step).min(max_x);
        y = (min_y + step).min(max_y);
    }
    Bounds::new(
        point(x.clamp(min_x, max_x), y.clamp(min_y, max_y)),
        base.size,
    )
}

/// Arbitrates which window owns macOS system media keys & `MPNowPlayingInfoCenter`.
///
/// `candidates_mru` lists `(window_id, has_media, actively_playing)` in MRU focus order.
/// Priority:
/// 1. Focused/MRU window if actively playing
/// 2. Current owner if still alive and actively playing (focusing a photo/idle window won't steal)
/// 3. Any other actively playing window (in MRU order)
/// 4. Focused/MRU window if it holds paused video/audio
/// 5. Current owner if it still holds paused video/audio
/// 6. Any other window holding paused video/audio (in MRU order)
pub(crate) fn select_macos_now_playing_owner(
    current_owner: Option<u64>,
    candidates_mru: &[(u64, bool, bool)],
) -> Option<u64> {
    if let Some(&(id, true, true)) = candidates_mru.first() {
        return Some(id);
    }
    if let Some(owner) = current_owner
        && candidates_mru
            .iter()
            .any(|&(id, has_media, playing)| id == owner && has_media && playing)
    {
        return Some(owner);
    }
    if let Some(&(id, _, _)) = candidates_mru
        .iter()
        .find(|&&(_, has_media, playing)| has_media && playing)
    {
        return Some(id);
    }
    if let Some(&(id, true, _)) = candidates_mru.first() {
        return Some(id);
    }
    if let Some(owner) = current_owner
        && candidates_mru
            .iter()
            .any(|&(id, has_media, _)| id == owner && has_media)
    {
        return Some(owner);
    }
    candidates_mru
        .iter()
        .find(|&&(_, has_media, _)| has_media)
        .map(|&(id, _, _)| id)
}

/// Picks the newest claimant in chronological order that is still alive and
/// holds an active timed-media playback claim.
fn resolve_playback_claim_winner(
    claimants: &[u64],
    mut still_claiming: impl FnMut(u64) -> bool,
) -> Option<u64> {
    claimants
        .iter()
        .rev()
        .copied()
        .find(|&id| still_claiming(id))
}

impl WindowManager {
    /// Initializes app-level singletons, spawns background coordinators, and opens the first window.
    pub(crate) fn bootstrap(
        startup: StartupWorkbench,
        initial_paths: Vec<PathBuf>,
        cx: &mut App,
    ) -> anyhow::Result<()> {
        let ui_locale = iris_core::locale::resolve_locale(
            startup.settings().locale,
            platform::system_locale_tag().as_deref(),
        );
        if startup.settings().privacy_mode {
            platform::clear_os_recent_documents();
        }
        PluginRegistry::set_error_locale(ui_locale);
        let plugin_host = Arc::new(PluginHost::open_default(
            &startup.settings().disabled_plugins,
        ));
        let (gh_wake_tx, mut gh_wake_rx) = futures::channel::mpsc::unbounded::<()>();
        let github_updater = Arc::new(PluginUpdaterHandle::new(
            PluginUpdaterConfig::default(),
            Some(Arc::new(move || {
                let _ = gh_wake_tx.unbounded_send(());
            })),
        ));
        let mut updater = UpdaterController::live();
        updater.set_locale(ui_locale);
        let updater_rx = updater.take_receiver();

        let (media_keys, app_mk_rx) = match platform::MediaKeyBridge::attach_app() {
            Some((bridge, rx)) => (Some(bridge), Some(rx)),
            None => (None, None),
        };

        cx.set_global(Self {
            next_id: 1,
            windows: Vec::new(),
            plugin_host,
            github_updater,
            plugin_updater_target: None,
            updater,
            media_keys,
            now_playing_owner: None,
            pending_playback_claims: Vec::new(),
            shutting_down_app: false,
            syncing_workbench: false,
            syncing_stores: false,
        });

        // 1. App-level client updater event stream.
        if let Some(mut rx) = updater_rx {
            cx.spawn(async move |cx| {
                while let Some(ev) = rx.next().await {
                    if cx.update(|cx| Self::on_app_updater_event(ev, cx)).is_err() {
                        break;
                    }
                }
            })
            .detach();
        }

        // 2. Single startup + 12h periodic check schedule for client + GitHub plugin updates.
        cx.spawn(async move |cx| {
            cx.background_executor()
                .timer(STARTUP_UPDATE_CHECK_DELAY)
                .await;
            loop {
                let keep_going = cx.update(Self::run_periodic_auto_checks).unwrap_or(false);
                if !keep_going {
                    break;
                }
                cx.background_executor().timer(AUTO_CHECK_INTERVAL).await;
            }
        })
        .detach();

        // 3. Single GitHub plugin updater wakeup stream (routes events deterministically).
        cx.spawn(async move |cx| {
            while gh_wake_rx.next().await.is_some() {
                if cx.update(Self::drain_shared_github_updater).is_err() {
                    break;
                }
            }
        })
        .detach();

        // 4. Single app-level macOS media key listener (`attach_app` returns `None` on Windows).
        if let Some(mut mk_rx) = app_mk_rx {
            cx.spawn(async move |cx| {
                while let Some(key) = mk_rx.next().await {
                    if cx
                        .update(|cx| Self::dispatch_macos_media_key(key, cx))
                        .is_err()
                    {
                        break;
                    }
                }
            })
            .detach();
        }

        // 5. Single app-level IRIS_CONTROL debug pipe listener (`ThreadRole::ControlPipe`, cap = 1).
        #[cfg(any(debug_assertions, feature = "devtools"))]
        if let Some(mut control) = crate::debug::control_channel() {
            cx.spawn(async move |cx| {
                while let Some(line) = control.next().await {
                    let Ok(dispatch) = cx.update(|cx| Self::handle_debug_control_line(&line, cx))
                    else {
                        break;
                    };
                    // Native input can synchronously re-enter GPUI. Release App first.
                    if let Some(send) = dispatch {
                        send();
                    }
                }
            })
            .detach();
        }

        Self::open_window_inner(
            startup,
            WindowLaunchAction::Paths(initial_paths),
            None,
            false,
            cx,
        )?;
        Ok(())
    }

    /// Returns whether any window other than `window_id` is currently registered and alive.
    pub(super) fn has_other_windows(window_id: u64, cx: &App) -> bool {
        cx.try_global::<Self>().is_some_and(|mgr| {
            mgr.windows
                .iter()
                .any(|w| w.id != window_id && w.shell.upgrade().is_some())
        })
    }

    fn live_windows(cx: &mut App) -> Vec<ManagedWindow> {
        if !cx.has_global::<Self>() {
            return Vec::new();
        }
        let mgr = cx.global_mut::<Self>();
        mgr.windows.retain(|w| w.shell.upgrade().is_some());
        mgr.windows.clone()
    }

    fn build_window_options(
        window_bounds: WindowBounds,
        display_id: Option<DisplayId>,
        cx: &App,
    ) -> WindowOptions {
        let tokens = ThemeTokens::of(cx);
        let traffic_light_position = platform::IS_MACOS.then(|| {
            let tb_h = f32::from(tokens.titlebar_h);
            let top_inset = ((tb_h - 16.) * 0.5).clamp(4., 12.);
            point(px(12.), px(top_inset))
        });
        WindowOptions {
            window_bounds: Some(window_bounds),
            display_id,
            titlebar: Some(TitlebarOptions {
                title: Some("Iris".into()),
                appears_transparent: true,
                traffic_light_position,
            }),
            window_min_size: Some(size(px(480.), px(300.))),
            window_background: WindowBackgroundAppearance::Opaque,
            app_id: Some("app.iris.player".into()),
            ..Default::default()
        }
    }

    fn open_window_inner(
        startup: StartupWorkbench,
        launch_action: WindowLaunchAction,
        anchor_id: Option<u64>,
        is_secondary: bool,
        cx: &mut App,
    ) -> anyhow::Result<u64> {
        let session = Session::new()?;
        let (window_id, plugin_host, github_updater, current_updater_state, initial_gh_mirror) = {
            let mgr = cx.global_mut::<Self>();
            let id = mgr.next_id;
            mgr.next_id = mgr.next_id.wrapping_add(1).max(1);
            let host = Arc::clone(&mgr.plugin_host);
            let gh = Arc::clone(&mgr.github_updater);
            let upd_state = mgr.updater.state().clone();
            let first_shell = mgr.windows.first().and_then(|w| w.shell.upgrade());
            (id, host, gh, upd_state, first_shell)
        };
        let gh_mirror = initial_gh_mirror.map(|e| e.read(cx).app.export_plugin_github_mirror());

        let displays: Vec<(DisplayId, Bounds<Pixels>)> = cx
            .displays()
            .into_iter()
            .map(|d| (d.id(), d.bounds()))
            .collect();
        let primary = cx.primary_display().map(|d| (d.id(), d.bounds()));

        let (window_bounds, display_id) = if is_secondary {
            let anchor_info = Self::resolve_anchor_geometry(anchor_id, cx);
            let target_display = anchor_info
                .and_then(|(_, _, disp_id)| {
                    disp_id.and_then(|did| displays.iter().copied().find(|&(id, _)| id == did))
                })
                .or(primary)
                .or_else(|| displays.first().copied());
            let default_sz = {
                let sz = startup.initial_window_size();
                size(px(sz.0), px(sz.1))
            };
            let bounds = match target_display {
                Some((_, d_bounds)) => cascade_window_bounds(
                    anchor_info.map(|(b, _, _)| b),
                    anchor_info.is_some_and(|(_, normal, _)| normal),
                    default_sz,
                    d_bounds,
                ),
                None => Bounds::new(point(px(40.), px(40.)), default_sz),
            };
            (
                WindowBounds::Windowed(bounds),
                target_display.map(|(id, _)| id),
            )
        } else {
            resolve_window_placement(startup.initial_window_state(), &displays, primary)
        };

        let options = Self::build_window_options(window_bounds, display_id, cx);
        let handle = cx.open_window(options, move |window, cx| {
            cx.new(|cx| {
                IrisWindow::new_shared(
                    window_id,
                    session,
                    plugin_host,
                    github_updater,
                    startup,
                    launch_action,
                    window,
                    cx,
                )
            })
        })?;

        let shell_weak = handle
            .update(cx, |view, window, cx| {
                let shell = view.shell_entity();
                shell.update(cx, |m, cx| {
                    let _ = m.app.mirror_updater_state(current_updater_state);
                    if let Some(mirror) = gh_mirror {
                        let _ = m.app.apply_plugin_github_mirror(&mirror);
                    }
                    m.notify_ui(cx);
                });
                window.activate_window();
                shell.downgrade()
            })
            .ok();

        if let Some(shell) = shell_weak {
            let mgr = cx.global_mut::<Self>();
            mgr.windows.retain(|w| w.id != window_id);
            mgr.windows.insert(
                0,
                ManagedWindow {
                    id: window_id,
                    handle,
                    shell,
                    pending_workbench_edits: 0,
                },
            );
        }
        cx.activate(true);
        Self::refresh_macos_now_playing(cx);
        Ok(window_id)
    }

    fn resolve_anchor_geometry(
        anchor_id: Option<u64>,
        cx: &mut App,
    ) -> Option<(Bounds<Pixels>, bool, Option<DisplayId>)> {
        let windows = Self::live_windows(cx);
        let target = anchor_id
            .and_then(|id| windows.iter().find(|w| w.id == id))
            .or_else(|| windows.first())
            .cloned()?;
        target
            .handle
            .update(cx, |_, window, cx| {
                let normal = !window.is_fullscreen() && !platform::is_window_maximized(window);
                let display_id = window.display(cx).map(|d| d.id());
                (window.bounds(), normal, display_id)
            })
            .ok()
    }

    fn secondary_startup_for(
        anchor_id: Option<u64>,
        cx: &mut App,
    ) -> std::io::Result<StartupWorkbench> {
        let windows = Self::live_windows(cx);
        let source = anchor_id
            .and_then(|id| windows.iter().find(|w| w.id == id))
            .or_else(|| windows.first())
            .and_then(|w| w.shell.upgrade());
        match source {
            Some(entity) => Ok(entity.read(cx).app.clone_workbench_for_secondary_window()),
            None => StartupWorkbench::load(),
        }
    }

    /// Spawns an empty cascaded window (`Cmd/Ctrl+N`, File → New Window, App Menu, Palette).
    pub(crate) fn spawn_new_empty_window(anchor_id: Option<u64>, cx: &mut App) {
        Self::spawn_window_with_action(anchor_id, WindowLaunchAction::Paths(Vec::new()), cx);
    }

    /// Spawns a new cascaded window executing `action`.
    pub(crate) fn spawn_window_with_action(
        anchor_id: Option<u64>,
        action: WindowLaunchAction,
        cx: &mut App,
    ) {
        if !cx.has_global::<Self>() || cx.global::<Self>().shutting_down_app {
            return;
        }
        let opened = Self::secondary_startup_for(anchor_id, cx)
            .map_err(anyhow::Error::from)
            .and_then(|startup| Self::open_window_inner(startup, action, anchor_id, true, cx));
        if let Err(err) = opened {
            log::error!("spawning new window failed: {err:#}");
            if let Some(mru) = Self::live_windows(cx)
                .first()
                .and_then(|w| w.shell.upgrade())
            {
                mru.update(cx, |shell, cx| {
                    let loc = shell.ui_locale();
                    shell.show_error_toast(
                        loc.pick("新建窗口失败", "Failed to open new window"),
                        cx,
                    );
                });
            }
        }
    }

    /// Handles macOS Dock reopen (`on_reopen`): activates the MRU window if one exists.
    pub(crate) fn activate_or_reopen(cx: &mut App) {
        let windows = Self::live_windows(cx);
        if let Some(mru) = windows.first() {
            let _ = mru.handle.update(cx, |_, window, cx| {
                window.activate_window();
                cx.activate(true);
            });
        } else {
            cx.activate(true);
        }
    }

    fn collect_occupancies(windows: &[ManagedWindow], cx: &App) -> Vec<WindowOccupancy> {
        windows
            .iter()
            .map(|w| {
                w.shell
                    .upgrade()
                    .map_or(WindowOccupancy::Idle, |e| e.read(cx).app.window_occupancy())
            })
            .collect()
    }

    /// Routes an external OS open request (macOS Finder/Dock `on_open_urls`, Windows
    /// single-instance IPC) according to the approved multi-window occupancy policy.
    pub(crate) fn route_external_open(paths: Vec<PathBuf>, cx: &mut App) {
        if !cx.has_global::<Self>() || cx.global::<Self>().shutting_down_app {
            return;
        }
        let target = classify_open_paths(&paths);
        let windows = Self::live_windows(cx);
        let occupancies = Self::collect_occupancies(&windows, cx);
        let decision = route_open_request(OpenOrigin::ExternalOs, target, None, &occupancies);
        Self::execute_paths_route(decision, None, paths, &windows, cx);
    }

    /// Routes an in-app explicit open (`File → Open`, `Open Folder`) or drag-and-drop
    /// originating on `source_id`.
    pub(super) fn route_open_paths_from_window(
        source_id: u64,
        origin: OpenOrigin,
        paths: Vec<PathBuf>,
        cx: &mut App,
    ) {
        if !cx.has_global::<Self>() || cx.global::<Self>().shutting_down_app {
            return;
        }
        let target = classify_open_paths(&paths);
        let windows = Self::live_windows(cx);
        let current_ix = windows.iter().position(|w| w.id == source_id);
        let occupancies = Self::collect_occupancies(&windows, cx);
        let decision = route_open_request(origin, target, current_ix, &occupancies);
        Self::execute_paths_route(decision, Some(source_id), paths, &windows, cx);
    }

    fn execute_paths_route(
        decision: OpenRouteDecision,
        anchor_id: Option<u64>,
        paths: Vec<PathBuf>,
        windows: &[ManagedWindow],
        cx: &mut App,
    ) {
        match decision {
            OpenRouteDecision::ActivateOnly => {
                Self::activate_or_reopen(cx);
            }
            OpenRouteDecision::OpenNewWindow => {
                Self::spawn_window_with_action(anchor_id, WindowLaunchAction::Paths(paths), cx);
            }
            OpenRouteDecision::UseCurrentWindow => {
                let target = anchor_id
                    .and_then(|id| windows.iter().find(|w| w.id == id))
                    .or_else(|| windows.first());
                if let Some(win) = target {
                    let _ = win.handle.update(cx, |iris, window, cx| {
                        window.activate_window();
                        iris.open_paths(paths, window, cx);
                    });
                    cx.activate(true);
                } else {
                    Self::spawn_window_with_action(anchor_id, WindowLaunchAction::Paths(paths), cx);
                }
            }
            OpenRouteDecision::ReuseWindow(ix)
            | OpenRouteDecision::AttachSubtitles(ix)
            | OpenRouteDecision::ReviewPluginPackage(ix) => {
                if let Some(win) = windows.get(ix) {
                    let _ = win.handle.update(cx, |iris, window, cx| {
                        window.activate_window();
                        iris.open_paths(paths, window, cx);
                    });
                    cx.activate(true);
                } else {
                    Self::spawn_window_with_action(anchor_id, WindowLaunchAction::Paths(paths), cx);
                }
            }
        }
    }

    /// Routes an explicit `MediaUri` open (e.g. Sidebar Recent / Command Palette Recent)
    /// from `source_id`: opens in a new cascaded window when `source_id` is protected.
    pub(super) fn route_open_media_uri_from_window(
        source_id: u64,
        origin: OpenOrigin,
        uri: MediaUri,
        title: Option<String>,
        cx: &mut App,
    ) {
        if !cx.has_global::<Self>() || cx.global::<Self>().shutting_down_app {
            return;
        }
        let windows = Self::live_windows(cx);
        let current_ix = windows.iter().position(|w| w.id == source_id);
        let occupancies = Self::collect_occupancies(&windows, cx);
        let decision = route_open_request(origin, OpenBatchTarget::Media, current_ix, &occupancies);
        match decision {
            OpenRouteDecision::UseCurrentWindow => {
                if let Some(shell) = current_ix
                    .and_then(|ix| windows.get(ix))
                    .and_then(|win| win.shell.upgrade())
                {
                    shell.update(cx, |m, cx| {
                        m.open_media_uri(&uri, title, cx);
                        m.notify_ui(cx);
                    });
                }
            }
            OpenRouteDecision::ReuseWindow(ix) => {
                if let Some(win) = windows.get(ix) {
                    let _ = win.handle.update(cx, |iris, window, cx| {
                        window.activate_window();
                        iris.shell_entity().update(cx, |m, cx| {
                            m.open_media_uri(&uri, title, cx);
                            m.notify_ui(cx);
                        });
                    });
                    cx.activate(true);
                }
            }
            OpenRouteDecision::OpenNewWindow => {
                Self::spawn_window_with_action(
                    Some(source_id),
                    WindowLaunchAction::MediaUri { uri, title },
                    cx,
                );
            }
            _ => {}
        }
    }

    /// Routes a user-submitted Open URL dialog request (`OpenUrl` -> `OpenOrigin::InAppExplicit`).
    pub(super) fn route_open_user_url_from_window(
        source_id: u64,
        origin: OpenOrigin,
        url: String,
        resolver: String,
        cx: &mut App,
    ) {
        if !cx.has_global::<Self>() || cx.global::<Self>().shutting_down_app {
            return;
        }
        let windows = Self::live_windows(cx);
        let current_ix = windows.iter().position(|w| w.id == source_id);
        let occupancies = Self::collect_occupancies(&windows, cx);
        let decision = route_open_request(origin, OpenBatchTarget::Media, current_ix, &occupancies);
        match decision {
            OpenRouteDecision::OpenNewWindow => {
                Self::spawn_window_with_action(
                    Some(source_id),
                    WindowLaunchAction::UserUrl { url, resolver },
                    cx,
                );
            }
            _ => {
                if let Some(shell) = current_ix
                    .and_then(|ix| windows.get(ix))
                    .and_then(|w| w.shell.upgrade())
                {
                    shell.update(cx, |m, cx| {
                        let _ = m.open_user_url(&url, &resolver, cx);
                    });
                }
            }
        }
    }

    /// Updates MRU ordering when a window becomes active (and refreshes macOS Now Playing).
    pub(super) fn on_window_activated(window_id: u64, cx: &mut App) {
        if !cx.has_global::<Self>() {
            return;
        }
        {
            let mgr = cx.global_mut::<Self>();
            if let Some(pos) = mgr.windows.iter().position(|w| w.id == window_id)
                && pos > 0
            {
                let entry = mgr.windows.remove(pos);
                mgr.windows.insert(0, entry);
            }
        }
        Self::refresh_macos_now_playing(cx);
    }

    /// Unregisters a closing window, re-arbitrates macOS Now Playing, and tears down
    /// app-level singletons if it was the last open window.
    pub(super) fn on_window_closed(window_id: u64, cx: &mut App) {
        if !cx.has_global::<Self>() {
            return;
        }
        let became_empty = {
            let mgr = cx.global_mut::<Self>();
            mgr.windows.retain(|w| w.id != window_id);
            if mgr.plugin_updater_target == Some(window_id) {
                mgr.plugin_updater_target = None;
            }
            if mgr.now_playing_owner == Some(window_id) {
                mgr.now_playing_owner = None;
            }
            mgr.pending_playback_claims.retain(|&id| id != window_id);
            mgr.windows.is_empty()
        };
        if became_empty {
            Self::shutdown_app_singletons(cx);
        } else {
            Self::refresh_macos_now_playing(cx);
        }
    }

    /// Idempotent multi-window application quit sequence:
    /// 1. Shuts down background windows first (`persist_settings = false`) so each flushes
    ///    its own `Store` progress and drops `InlineSvgCache` + `VideoSurface` before `Session`,
    ///    without overwriting `settings.conf`.
    /// 2. Shuts down the focused/MRU window (`windows[0]`) with `persist_settings = true`
    ///    so its final window geometry, volume, and speed win cleanly on disk.
    /// 3. Tears down app-level singletons (`UpdaterController`, `PluginUpdaterHandle`,
    ///    macOS `MediaKeyBridge`, and `PluginHost::shutdown()`).
    pub(crate) fn shutdown_all_for_quit(cx: &mut App) {
        if !cx.has_global::<Self>() {
            return;
        }
        let windows = {
            let mgr = cx.global_mut::<Self>();
            if mgr.shutting_down_app {
                return;
            }
            mgr.shutting_down_app = true;
            std::mem::take(&mut mgr.windows)
        };

        // Background windows first (flush Store progress only; do not overwrite settings.conf).
        for win in windows.iter().skip(1) {
            let updated = win.handle.update(cx, |iris, _, cx| {
                iris.shell_entity()
                    .update(cx, |shell, _| shell.shutdown_with_persist(false));
            });
            if updated.is_err()
                && let Some(shell) = win.shell.upgrade()
            {
                shell.update(cx, |shell, _| shell.shutdown_with_persist(false));
            }
        }

        // Focused / MRU window last (persists authoritative window_state + volume + speed).
        if let Some(mru) = windows.first() {
            let updated = mru.handle.update(cx, |iris, window, cx| {
                iris.shell_entity().update(cx, |shell, cx| {
                    shell.snapshot_window_state(window, cx);
                    shell.shutdown_with_persist(true);
                });
            });
            if updated.is_err()
                && let Some(shell) = mru.shell.upgrade()
            {
                shell.update(cx, |shell, _| shell.shutdown_with_persist(true));
            }
        }

        Self::shutdown_app_singletons(cx);
    }

    fn shutdown_app_singletons(cx: &mut App) {
        if !cx.has_global::<Self>() {
            return;
        }
        let mgr = cx.global_mut::<Self>();
        mgr.updater.shutdown();
        mgr.github_updater.shutdown();
        mgr.media_keys.take();
        mgr.now_playing_owner = None;
        mgr.pending_playback_claims.clear();
        mgr.plugin_host.shutdown();
    }

    /// Snapshot each edit before deferring. The source may close, or switch privacy
    /// twice in one turn, before GPUI runs the broadcast.
    pub(super) fn defer_workbench_sync(source: &WindowShell, cx: &mut App) {
        if !cx.has_global::<Self>() {
            return;
        }
        let source_id = source.window_id;
        let mgr = cx.global_mut::<Self>();
        if mgr.shutting_down_app {
            return;
        }
        if let Some(win) = mgr.windows.iter_mut().find(|w| w.id == source_id) {
            win.pending_workbench_edits += 1;
        }
        let snap = source.app.export_workbench_sync_snapshot();
        let loc = source.ui_locale();
        cx.defer(move |cx| Self::broadcast_workbench_sync(source_id, &snap, loc, cx));
    }

    fn broadcast_workbench_sync(
        source_id: u64,
        snap: &WorkbenchSyncSnapshot,
        loc: UiLocale,
        cx: &mut App,
    ) {
        if !cx.has_global::<Self>() {
            return;
        }
        {
            let mgr = cx.global_mut::<Self>();
            if let Some(win) = mgr.windows.iter_mut().find(|w| w.id == source_id) {
                win.pending_workbench_edits = win.pending_workbench_edits.saturating_sub(1);
            }
            if mgr.syncing_workbench || mgr.shutting_down_app {
                return;
            }
            mgr.syncing_workbench = true;
            mgr.updater.set_locale(loc);
        }
        for win in Self::live_windows(cx) {
            if win.id == source_id {
                continue;
            }
            // A sibling with its own later edit queued must not be rolled back.
            // It still needs write guards and preview invalidation.
            if win.pending_workbench_edits > 0 {
                if let Some(shell) = win.shell.upgrade() {
                    shell.update(cx, |shell, cx| {
                        let blocked = shell.app.inherit_workbench_write_blocks(snap);
                        let privacy_changed =
                            shell.settings().privacy_mode != snap.active_settings.privacy_mode;
                        if privacy_changed {
                            shell.clear_history_previews(cx);
                        }
                        if blocked || privacy_changed {
                            shell.notify_ui(cx);
                        }
                    });
                }
                continue;
            }
            let updated = win.handle.update(cx, |iris, window, cx| {
                iris.shell_entity().update(cx, |shell, cx| {
                    shell.apply_synced_workbench_snapshot(snap, Some(window), cx);
                });
            });
            if updated.is_err()
                && let Some(shell) = win.shell.upgrade()
            {
                shell.update(cx, |shell, cx| {
                    shell.apply_synced_workbench_snapshot(snap, None, cx);
                });
            }
        }
        if cx.has_global::<Self>() {
            cx.global_mut::<Self>().syncing_workbench = false;
        }
    }

    /// Run synchronously on the UI thread, before any sibling can open a new
    /// item or flush a pre-clear push. Never reborrow the initiating shell.
    pub(super) fn broadcast_history_cleared(source_id: u64, cx: &mut App) {
        let Some(mgr) = cx.try_global::<Self>() else {
            return;
        };
        let siblings: Vec<_> = mgr
            .windows
            .iter()
            .filter(|win| win.id != source_id)
            .filter_map(|win| win.shell.upgrade())
            .collect();
        for sibling in siblings {
            sibling.update(cx, |shell, cx| {
                shell.app.observe_recent_clear();
                shell.clear_history_previews(cx);
                shell.notify_ui(cx);
            });
        }
    }

    /// Share the immutable committed view without re-reading files on the UI thread.
    pub(super) fn broadcast_photo_annotations(
        source_id: u64,
        snapshot: iris_core::store::AnnotationSnapshot,
        cx: &mut App,
    ) {
        for win in Self::live_windows(cx) {
            if win.id != source_id
                && let Some(shell) = win.shell.upgrade()
            {
                shell.update(cx, |shell, cx| {
                    if shell.app.accept_shared_photo_annotations(snapshot.clone()) {
                        shell.ensure_filmstrip_thumbnails(cx);
                        if shell.catalog_ui.sidebar_kb_active {
                            shell.sync_sidebar_kb_cursor();
                        }
                        shell.notify_ui(cx);
                    }
                });
            }
        }
    }

    /// Apply just the committed folder preference, without rebroadcasting unrelated settings.
    pub(super) fn broadcast_folder_skip(source_id: u64, cx: &mut App) {
        for win in Self::live_windows(cx) {
            if win.id != source_id
                && let Some(shell) = win.shell.upgrade()
            {
                shell.update(cx, |shell, cx| {
                    if shell.app.refresh_folder_skip() {
                        shell.notify_ui(cx);
                    }
                });
            }
        }
    }

    /// Reloads shared bookmarks and `Store` records/recent/favorites on sibling windows after
    /// `source_id` mutates shared persistence (favorites, bookmarks, recent, progress reset).
    pub(super) fn broadcast_store_sync(source_id: u64, cx: &mut App) {
        if !cx.has_global::<Self>() {
            return;
        }
        {
            let mgr = cx.global_mut::<Self>();
            if mgr.syncing_stores || mgr.shutting_down_app {
                return;
            }
            mgr.syncing_stores = true;
        }
        let windows = Self::live_windows(cx);
        for win in windows {
            if win.id == source_id {
                continue;
            }
            if let Some(shell) = win.shell.upgrade() {
                shell.update(cx, |shell, cx| {
                    shell.refresh_shared_stores(cx);
                });
            }
        }
        if cx.has_global::<Self>() {
            cx.global_mut::<Self>().syncing_stores = false;
        }
    }

    /// Synchronizes plugin enable/disable/uninstall/reload/reset cleanup across sibling windows
    /// so stale `plugin_detail`, `active_slider_drag`, `text_inputs`, and per-window SVG caches
    /// clear immediately across every open window.
    pub(super) fn broadcast_plugin_lifecycle(
        source_id: u64,
        event: PluginLifecycleBroadcast,
        cx: &mut App,
    ) {
        if !cx.has_global::<Self>() || cx.global::<Self>().shutting_down_app {
            return;
        }
        let windows = Self::live_windows(cx);
        for win in windows {
            if win.id == source_id {
                continue;
            }
            let ev = event.clone();
            let _ = win.handle.update(cx, |iris, window, cx| {
                iris.shell_entity().update(cx, |shell, cx| {
                    shell.on_peer_plugin_lifecycle(&ev, window, cx);
                });
            });
        }
    }

    /// Records the window that initiated a GitHub plugin fetch/review/directory request so
    /// the resulting `HostConsent` / `ReviewSummary` modal lands deterministically on it.
    pub(super) fn set_plugin_updater_target(window_id: u64, cx: &mut App) {
        if cx.has_global::<Self>() {
            cx.global_mut::<Self>().plugin_updater_target = Some(window_id);
        }
    }

    /// Mirrors shared GitHub installer / community directory UI state from `source_id` to siblings.
    pub(super) fn broadcast_github_mirror(source_id: u64, cx: &mut App) {
        if !cx.has_global::<Self>() || cx.global::<Self>().shutting_down_app {
            return;
        }
        let windows = Self::live_windows(cx);
        let mirror = windows
            .iter()
            .find(|w| w.id == source_id)
            .and_then(|w| w.shell.upgrade())
            .map(|e| e.read(cx).app.export_plugin_github_mirror());
        let Some(mirror) = mirror else {
            return;
        };
        for win in windows {
            if win.id == source_id {
                continue;
            }
            if let Some(shell) = win.shell.upgrade() {
                shell.update(cx, |shell, cx| {
                    if shell.app.apply_plugin_github_mirror(&mirror) && shell.overlays.settings_open
                    {
                        shell.notify_ui(cx);
                    }
                });
            }
        }
    }

    fn drain_shared_github_updater(cx: &mut App) {
        if !cx.has_global::<Self>() || cx.global::<Self>().shutting_down_app {
            return;
        }
        let windows = Self::live_windows(cx);
        if windows.is_empty() {
            return;
        }
        let target_id = cx
            .global::<Self>()
            .plugin_updater_target
            .filter(|id| windows.iter().any(|w| w.id == *id))
            .unwrap_or(windows[0].id);

        let mut active_elsewhere = BTreeSet::new();
        for w in &windows {
            if w.id != target_id
                && let Some(shell) = w.shell.upgrade()
            {
                active_elsewhere.extend(shell.read(cx).app.active_playing_plugin_ids());
            }
        }

        if let Some(target) = windows.iter().find(|w| w.id == target_id) {
            let _ = target.handle.update(cx, |iris, window, cx| {
                iris.shell_entity().update(cx, |shell, cx| {
                    let out = shell
                        .app
                        .drain_shared_github_updater_events(&active_elsewhere);
                    shell.apply_plugin_outcome(out, Some(window), cx);
                });
            });
            Self::broadcast_github_mirror(target_id, cx);
        }
    }

    /// Checks whether any window holds deferred playback-idle GitHub updates and flushes
    /// those whose plugin is no longer playing in *any* open window.
    pub(super) fn maybe_flush_deferred_github_updates(cx: &mut App) {
        if !cx.has_global::<Self>() || cx.global::<Self>().shutting_down_app {
            return;
        }
        let windows = Self::live_windows(cx);
        for target in &windows {
            let mut active_elsewhere = BTreeSet::new();
            for other in &windows {
                if other.id != target.id
                    && let Some(shell) = other.shell.upgrade()
                {
                    active_elsewhere.extend(shell.read(cx).app.active_playing_plugin_ids());
                }
            }
            let _ = target.handle.update(cx, |iris, window, cx| {
                iris.shell_entity().update(cx, |shell, cx| {
                    let out = shell
                        .app
                        .flush_shared_idle_github_updates(&active_elsewhere);
                    if out.status_changed || !out.effects.is_empty() {
                        shell.apply_plugin_outcome(out, Some(window), cx);
                    }
                });
            });
        }
    }

    // ---- App-level client UpdaterController coordination ----

    fn run_periodic_auto_checks(cx: &mut App) -> bool {
        if !cx.has_global::<Self>() || cx.global::<Self>().shutting_down_app {
            return false;
        }
        let windows = Self::live_windows(cx);
        if windows.is_empty() {
            return false;
        }
        let (mode, now) = match windows.first().and_then(|w| w.shell.upgrade()) {
            Some(shell) => (shell.read(cx).settings().auto_update, Instant::now()),
            None => return false,
        };
        let _ = cx
            .global_mut::<Self>()
            .updater
            .check_for_updates(false, mode, now);
        // Trigger a single app-wide GitHub plugin auto-check on the MRU window.
        let mru_id = windows[0].id;
        cx.global_mut::<Self>().plugin_updater_target = Some(mru_id);
        if let Some(shell) = windows[0].shell.upgrade() {
            shell.update(cx, |shell, cx| {
                let (started_plg, _) = shell.app.check_github_plugin_updates(false, None, now);
                if started_plg && shell.overlays.settings_open {
                    shell.notify_ui(cx);
                }
            });
            Self::broadcast_github_mirror(mru_id, cx);
        }
        true
    }

    fn on_app_updater_event(event: UpdaterEvent, cx: &mut App) {
        if !cx.has_global::<Self>() || cx.global::<Self>().shutting_down_app {
            return;
        }
        let delta = cx.global_mut::<Self>().updater.apply_event(event);
        Self::mirror_app_updater_state(delta.toast, cx);
    }

    fn mirror_app_updater_state(toast: Option<(String, bool)>, cx: &mut App) {
        let next_state = cx.global::<Self>().updater.state().clone();
        let windows = Self::live_windows(cx);
        for (ix, win) in windows.into_iter().enumerate() {
            let toast = if ix == 0 { toast.clone() } else { None };
            let state = next_state.clone();
            if let Some(shell) = win.shell.upgrade() {
                shell.update(cx, |shell, cx| {
                    shell.on_mirrored_updater_state(state, toast, cx);
                });
            }
        }
    }

    pub(super) fn trigger_manual_update_check(source_id: u64, cx: &mut App) {
        if !cx.has_global::<Self>() {
            return;
        }
        let windows = Self::live_windows(cx);
        let mode = windows
            .iter()
            .find(|w| w.id == source_id)
            .and_then(|w| w.shell.upgrade())
            .map(|e| e.read(cx).settings().auto_update)
            .unwrap_or_default();
        let started = cx
            .global_mut::<Self>()
            .updater
            .check_for_updates(true, mode, Instant::now());
        if let Some(shell) = windows
            .iter()
            .find(|w| w.id == source_id)
            .and_then(|w| w.shell.upgrade())
        {
            shell.update(cx, |shell, cx| {
                if started {
                    shell.notify_ui(cx);
                } else {
                    let loc = shell.ui_locale();
                    shell.show_toast(
                        loc.pick("正在执行更新任务，请稍候…", "Update task already running…"),
                        cx,
                    );
                }
            });
        }
    }

    pub(super) fn trigger_update_download(source_id: u64, cx: &mut App) {
        if !cx.has_global::<Self>() {
            return;
        }
        let (started, fallback_url) = {
            let mgr = cx.global_mut::<Self>();
            if mgr.updater.download_available() {
                (true, None)
            } else {
                let url = match mgr.updater.state() {
                    iris_app::UpdaterState::Available { info, .. } => Some(info.html_url.clone()),
                    iris_app::UpdaterState::Error {
                        retry_info: Some(info),
                        ..
                    } => Some(info.html_url.clone()),
                    _ => None,
                };
                (false, url)
            }
        };
        let windows = Self::live_windows(cx);
        if started {
            if let Some(shell) = windows
                .iter()
                .find(|w| w.id == source_id)
                .and_then(|w| w.shell.upgrade())
            {
                shell.update(cx, |shell, cx| {
                    let loc = shell.ui_locale();
                    shell.show_toast(
                        loc.pick(
                            "正在后台下载并校验新版本更新包…",
                            "Downloading and verifying update in background…",
                        ),
                        cx,
                    );
                    shell.notify_ui(cx);
                });
            }
        } else if let Some(url) = fallback_url {
            cx.open_url(&url);
        }
    }

    pub(super) fn apply_ready_update_and_restart(source_id: u64, cx: &mut App) {
        if !cx.has_global::<Self>() || cx.global::<Self>().shutting_down_app {
            return;
        }
        let verify = match cx.global_mut::<Self>().updater.prepare_relaunch() {
            Ok(verify) => verify,
            Err(message) => {
                Self::handle_update_action(source_id, UpdateApplyAction::Unavailable(message), cx);
                return;
            }
        };
        cx.spawn(async move |cx| {
            let checked = cx
                .background_executor()
                .spawn(async move { verify() })
                .await;
            let _ = cx.update(|cx| {
                if !cx.has_global::<Self>() || cx.global::<Self>().shutting_down_app {
                    return;
                }
                let action = cx.global_mut::<Self>().updater.finish_relaunch(checked);
                if let Some(action) = action {
                    Self::handle_update_action(source_id, action, cx);
                }
            });
        })
        .detach();
    }

    fn handle_update_action(source_id: u64, action: UpdateApplyAction, cx: &mut App) {
        match action {
            UpdateApplyAction::SpawnedInPlace { .. } => {
                Self::shutdown_all_for_quit(cx);
                cx.quit();
            }
            UpdateApplyAction::RevealStaged { path, reason } => {
                cx.reveal_path(&path);
                if let Some(shell) = Self::live_windows(cx)
                    .iter()
                    .find(|w| w.id == source_id)
                    .and_then(|w| w.shell.upgrade())
                {
                    shell.update(cx, |shell, cx| shell.show_toast(reason, cx));
                }
            }
            UpdateApplyAction::Unavailable(msg) => {
                // A damaged download transitions to a retryable error in every
                // window, including when the requesting window has since closed.
                Self::mirror_app_updater_state(None, cx);
                if let Some(shell) = Self::live_windows(cx)
                    .iter()
                    .find(|w| w.id == source_id)
                    .and_then(|w| w.shell.upgrade())
                {
                    shell.update(cx, |shell, cx| shell.show_error_toast(msg, cx));
                }
            }
        }
    }

    pub(super) fn on_auto_update_mode_changed(mode: AutoUpdateMode, cx: &mut App) {
        if !cx.has_global::<Self>() {
            return;
        }
        {
            let mgr = cx.global_mut::<Self>();
            match mode {
                AutoUpdateMode::AutoDownload => {
                    if !mgr.updater.download_available() {
                        let _ = mgr.updater.check_for_updates(false, mode, Instant::now());
                    }
                }
                AutoUpdateMode::NotifyOnly => {
                    let _ = mgr.updater.check_for_updates(false, mode, Instant::now());
                }
                AutoUpdateMode::Off => {
                    let _ = mgr.updater.cancel_and_reset();
                }
            }
        }
        Self::mirror_app_updater_state(None, cx);
    }

    // ---- Process-wide exclusive active playback & macOS Now Playing arbitration ----

    /// Schedules deferred cross-window exclusive active playback coordination for
    /// `active_window_id`. Multiple claims queued in the same GPUI turn are resolved
    /// once in reverse chronological order (newest live still-claiming window wins),
    /// so an earlier claim never pauses a newer claimant and a closed/paused claimant
    /// falls back cleanly to the previous live claimant.
    pub(super) fn defer_claim_active_playback(active_window_id: u64, cx: &mut App) {
        if !cx.has_global::<Self>() {
            return;
        }
        let schedule = {
            let mgr = cx.global_mut::<Self>();
            if mgr.shutting_down_app {
                return;
            }
            let was_empty = mgr.pending_playback_claims.is_empty();
            mgr.pending_playback_claims
                .retain(|&id| id != active_window_id);
            mgr.pending_playback_claims.push(active_window_id);
            was_empty
        };
        if schedule {
            cx.defer(Self::flush_playback_claims);
        }
    }

    fn flush_playback_claims(cx: &mut App) {
        if !cx.has_global::<Self>() {
            return;
        }
        let claimants = {
            let mgr = cx.global_mut::<Self>();
            if mgr.shutting_down_app {
                mgr.pending_playback_claims.clear();
                return;
            }
            std::mem::take(&mut mgr.pending_playback_claims)
        };
        if claimants.is_empty() {
            return;
        }
        let windows = Self::live_windows(cx);
        let winner = resolve_playback_claim_winner(&claimants, |id| {
            windows
                .iter()
                .find(|w| w.id == id)
                .and_then(|w| w.shell.upgrade())
                .is_some_and(|shell| shell.read(cx).app.holds_active_playback_claim())
        });
        if let Some(winner_id) = winner {
            Self::claim_active_playback(winner_id, cx);
        }
    }

    /// Enforces process-wide exclusive active timed playback (`Kind::Video | Kind::Audio`):
    /// when `active_window_id` still holds an active playback claim, silently pauses every
    /// sibling window (and marks in-flight non-photo sibling loads to open paused) without
    /// showing a background pause OSD, then refreshes macOS Now Playing focus.
    pub(super) fn claim_active_playback(active_window_id: u64, cx: &mut App) {
        if !cx.has_global::<Self>() || cx.global::<Self>().shutting_down_app {
            return;
        }
        let windows = Self::live_windows(cx);
        let still_claiming = windows
            .iter()
            .find(|w| w.id == active_window_id)
            .and_then(|w| w.shell.upgrade())
            .is_some_and(|shell| shell.read(cx).app.holds_active_playback_claim());
        if !still_claiming {
            return;
        }
        for win in &windows {
            if win.id == active_window_id {
                continue;
            }
            if let Some(shell) = win.shell.upgrade() {
                shell.update(cx, |shell, cx| {
                    if shell.app.yield_playback_to_sibling() {
                        shell.notify_ui(cx);
                    }
                });
            }
        }
        if platform::IS_MACOS && cx.has_global::<Self>() {
            let mgr = cx.global_mut::<Self>();
            if !mgr.shutting_down_app {
                mgr.now_playing_owner = Some(active_window_id);
            }
        }
        Self::refresh_macos_now_playing(cx);
    }

    pub(super) fn refresh_macos_now_playing(cx: &mut App) {
        if !platform::IS_MACOS
            || !cx.has_global::<Self>()
            || cx.global::<Self>().shutting_down_app
            || cx.global::<Self>().media_keys.is_none()
        {
            return;
        }
        let windows = Self::live_windows(cx);
        let current_owner = cx.global::<Self>().now_playing_owner;
        let mut candidates = Vec::with_capacity(windows.len());
        let mut snapshots = Vec::with_capacity(windows.len());
        for w in &windows {
            if let Some(shell) = w.shell.upgrade() {
                let m = shell.read(cx);
                let np = m.app.current_now_playing_snapshot();
                let st = m.playback_view().state().clone();
                let has_media = np.is_some();
                let playing = has_media && m.app.holds_active_playback_claim();
                candidates.push((w.id, has_media, playing));
                snapshots.push((w.id, np, st));
            }
        }
        let next_owner = select_macos_now_playing_owner(current_owner, &candidates);
        let chosen = next_owner.and_then(|owner_id| {
            snapshots
                .into_iter()
                .find(|(id, _, _)| *id == owner_id)
                .and_then(|(_, np, st)| np.map(|info| (info, st)))
        });

        let mgr = cx.global_mut::<Self>();
        mgr.now_playing_owner = next_owner;
        if let Some(bridge) = mgr.media_keys.as_mut() {
            let media = chosen.as_ref().map(|(info, st)| platform::NowPlaying {
                title: std::borrow::Cow::Borrowed(info.title.as_str()),
                is_video: info.is_video,
                state: st,
            });
            bridge.update_now_playing(media);
        }
    }

    fn dispatch_macos_media_key(key: platform::MediaKey, cx: &mut App) {
        if !cx.has_global::<Self>() || cx.global::<Self>().shutting_down_app {
            return;
        }
        let windows = Self::live_windows(cx);
        let target_id = cx
            .global::<Self>()
            .now_playing_owner
            .filter(|id| windows.iter().any(|w| w.id == *id))
            .or_else(|| windows.first().map(|w| w.id));
        if let Some(shell) = target_id
            .and_then(|id| windows.iter().find(|w| w.id == id))
            .and_then(|w| w.shell.upgrade())
        {
            shell.update(cx, |shell, cx| shell.handle_platform_media_key(key, cx));
        }
    }

    // ---- App-level debug control pipe dispatch ----

    #[cfg(any(debug_assertions, feature = "devtools"))]
    fn handle_debug_control_line(line: &str, cx: &mut App) -> Option<Box<dyn FnOnce()>> {
        let trimmed = line.trim();
        if trimmed == "windows" {
            let windows = Self::live_windows(cx);
            let mut entries = Vec::with_capacity(windows.len());
            for (ix, w) in windows.iter().enumerate() {
                if let Some(shell) = w.shell.upgrade() {
                    let m = shell.read(cx);
                    let occ = m.app.window_occupancy();
                    entries.push(format!(
                        "{{\"index\":{ix},\"id\":{},\"occupancy\":\"{occ:?}\"}}",
                        w.id
                    ));
                }
            }
            eprintln!("[iris/control] windows [{}]", entries.join(","));
            return None;
        }
        if trimmed == "new-window" {
            Self::spawn_new_empty_window(None, cx);
            eprintln!("[iris/control] new-window ok");
            return None;
        }
        if let Some(arg) = trimmed.strip_prefix("new-window ") {
            let path = PathBuf::from(arg.trim());
            Self::spawn_window_with_action(None, WindowLaunchAction::Paths(vec![path]), cx);
            eprintln!("[iris/control] new-window ok");
            return None;
        }
        if let Some(arg) = trimmed.strip_prefix("open-external ") {
            let path = PathBuf::from(arg.trim());
            Self::route_external_open(vec![path], cx);
            eprintln!("[iris/control] open-external ok");
            return None;
        }
        if let Some(arg) = trimmed.strip_prefix("focus-window ")
            && let Ok(ix) = arg.trim().parse::<usize>()
        {
            let windows = Self::live_windows(cx);
            if let Some(win) = windows.get(ix) {
                let _ = win.handle.update(cx, |_, window, cx| {
                    window.activate_window();
                    cx.activate(true);
                });
                eprintln!("[iris/control] focus-window {ix} ok");
            }
            return None;
        }

        let windows = Self::live_windows(cx);
        if let ("key-press", key) = trimmed.split_once(' ').unwrap_or((trimmed, "")) {
            let button = match key {
                "enter" => gpui::KeyboardButton::Enter,
                "space" => gpui::KeyboardButton::Space,
                _ => {
                    eprintln!("[iris/control] key-press invalid");
                    return None;
                }
            };
            let release = windows.first().and_then(|target| {
                let release = cx
                    .update_window(target.handle.into(), |_, window, cx| {
                        let release = platform::synth_key_up(window, button)?;
                        // A focused GPUI button activates on key-up, so a key-down
                        // that propagates still needs its matching release.
                        window.dispatch_keystroke(
                            gpui::Keystroke {
                                key: key.into(),
                                ..Default::default()
                            },
                            cx,
                        );
                        Some(release)
                    })
                    .ok()?;
                // Key-down may have closed this window. Never release into a replacement.
                target.handle.read(cx).ok()?;
                release
            });
            return Some(Box::new(move || {
                let status = if release.is_some_and(|send| send()) {
                    "ok"
                } else {
                    "failed"
                };
                eprintln!("[iris/control] key-press {status}");
            }));
        }
        let mru = windows.first()?;
        if let Some(arg) = trimmed.strip_prefix("key ") {
            let arg = arg.trim().to_string();
            // Dispatch may borrow IrisWindow again through its action handlers.
            let _ = cx.update_window(
                mru.handle.into(),
                |_, window, cx| match gpui::Keystroke::parse(&arg) {
                    Ok(k) => {
                        let handled = window.dispatch_keystroke(k, cx);
                        eprintln!("[iris/control] key {arg} handled={handled}");
                    }
                    Err(e) => eprintln!("[iris/control] bad keystroke {arg}: {e:?}"),
                },
            );
            return None;
        }
        if let Some((action, x, y)) = super::debug_cmd::parse_mouse_command(trimmed) {
            let send = mru
                .handle
                .update(cx, |iris, window, cx| {
                    iris.shell_entity().update(cx, |this, _| {
                        let vp = window.viewport_size();
                        let inside = x.is_finite()
                            && y.is_finite()
                            && x >= 0.
                            && y >= 0.
                            && x <= f32::from(vp.width)
                            && y <= f32::from(vp.height);
                        let send = platform::synth_mouse(window, action, x as f64, y as f64);
                        if send.is_some() {
                            this.chrome.synth_pointer_active = inside;
                        }
                        send
                    })
                })
                .ok()
                .flatten();
            let send = send?;
            let cmd = trimmed.split_once(' ')?.0.to_owned();
            return Some(Box::new(move || {
                use platform::SyntheticMouse;
                if !send() {
                    eprintln!("[iris/control] {cmd} failed");
                } else if matches!(
                    action,
                    SyntheticMouse::Wheel(_)
                        | SyntheticMouse::DragStart
                        | SyntheticMouse::DragMove
                        | SyntheticMouse::DragEnd
                ) {
                    eprintln!("[iris/control] {cmd} ok");
                } else {
                    eprintln!("[iris/control] {cmd} {x} {y}");
                }
            }));
        }
        let line_owned = trimmed.to_owned();
        let _ = mru.handle.update(cx, |iris, window, cx| {
            iris.shell_entity().update(cx, |this, cx| {
                this.debug_command(&line_owned, window, cx);
            });
        });
        None
    }
}

#[cfg(test)]
mod tests {
    use gpui::{Bounds, point, px, size};

    use super::{
        CASCADE_STEP_PX, cascade_window_bounds, resolve_playback_claim_winner,
        select_macos_now_playing_owner,
    };

    #[test]
    fn cascade_window_bounds_offsets_and_wraps_cleanly_within_display() {
        let display = Bounds::new(point(px(0.), px(0.)), size(px(1920.), px(1080.)));
        let default_sz = size(px(1280.), px(800.));

        // Normal anchor shifts by (+28, +28) preserving size.
        let anchor = Bounds::new(point(px(100.), px(80.)), size(px(1000.), px(640.)));
        let cascaded = cascade_window_bounds(Some(anchor), true, default_sz, display);
        assert_eq!(
            cascaded,
            Bounds::new(
                point(px(100. + CASCADE_STEP_PX), px(80. + CASCADE_STEP_PX)),
                size(px(1000.), px(640.))
            )
        );

        // Anchor near bottom-right edge wraps back to top-left cascade inset inside display.
        let edge_anchor = Bounds::new(point(px(910.), px(420.)), size(px(1000.), px(640.)));
        let wrapped = cascade_window_bounds(Some(edge_anchor), true, default_sz, display);
        assert_eq!(
            wrapped.origin,
            point(px(12. + CASCADE_STEP_PX), px(24. + CASCADE_STEP_PX))
        );
        assert_eq!(wrapped.size, size(px(1000.), px(640.)));

        // Fullscreen/maximized anchor (`anchor_is_normal = false`) cascades off centered default size.
        let fs_anchor = Bounds::new(point(px(0.), px(0.)), size(px(1920.), px(1080.)));
        let from_fs = cascade_window_bounds(Some(fs_anchor), false, default_sz, display);
        assert_eq!(from_fs.size, default_sz);
        assert!(from_fs.origin.x >= px(12.) && from_fs.origin.y >= px(24.));
    }

    #[test]
    fn macos_now_playing_arbitration_prefers_playing_and_hands_off_on_close() {
        // Window 1 playing, Window 2 focused but idle -> Window 1 keeps ownership.
        assert_eq!(
            select_macos_now_playing_owner(Some(1), &[(2, false, false), (1, true, true)]),
            Some(1)
        );
        // Window 2 focused and actively playing -> Window 2 takes ownership from Window 1.
        assert_eq!(
            select_macos_now_playing_owner(Some(1), &[(2, true, true), (1, true, true)]),
            Some(2)
        );
        // Window 2 closes (no longer in candidates) -> hands off cleanly to Window 1.
        assert_eq!(
            select_macos_now_playing_owner(Some(2), &[(1, true, true)]),
            Some(1)
        );
        // Both paused -> focused MRU window with media wins.
        assert_eq!(
            select_macos_now_playing_owner(Some(1), &[(2, true, false), (1, true, false)]),
            Some(2)
        );
        // No windows with media -> clears Now Playing.
        assert_eq!(
            select_macos_now_playing_owner(Some(1), &[(2, false, false)]),
            None
        );
        // Yielding focused Window 1 while background Window 2 claims playback hands off immediately.
        assert_eq!(
            select_macos_now_playing_owner(Some(1), &[(1, true, false), (2, true, true)]),
            Some(2)
        );
        // Focused photo window + transiently paused windows preserve newly claimed owner (Window 2).
        assert_eq!(
            select_macos_now_playing_owner(
                Some(2),
                &[(3, false, false), (1, true, false), (2, true, false)]
            ),
            Some(2)
        );
    }

    #[test]
    fn playback_claim_winner_prefers_newest_live_claimant_and_falls_back_on_stale() {
        // Single active claimant wins.
        assert_eq!(resolve_playback_claim_winner(&[1], |id| id == 1), Some(1));
        // Multiple claimants in the same turn: newest claimant wins so older never yields newer.
        assert_eq!(
            resolve_playback_claim_winner(&[1, 2], |id| id == 1 || id == 2),
            Some(2)
        );
        // If newest claimant paused/closed before flush, fall back cleanly to earlier live claimant.
        assert_eq!(
            resolve_playback_claim_winner(&[1, 2], |id| id == 1),
            Some(1)
        );
        // If no claimant still holds an active claim, yield nothing.
        assert_eq!(resolve_playback_claim_winner(&[1, 2], |_| false), None);
        assert_eq!(resolve_playback_claim_winner(&[], |_| true), None);
    }
}
