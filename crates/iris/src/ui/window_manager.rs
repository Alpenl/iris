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

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::StreamExt;
use gpui::{
    AnyWindowHandle, App, AppContext as _, Bounds, DisplayId, Global, Pixels, Size, Task,
    TitlebarOptions, WeakEntity, WindowBackgroundAppearance, WindowBounds, WindowHandle,
    WindowOptions, point, px, size,
};
use iris_api::v2::Id as WorkbenchId;
use iris_api::workbench_view::{
    WORKBENCH_MAX_AUXILIARY_WINDOWS, WORKBENCH_MIN_HEIGHT, WORKBENCH_MIN_WIDTH,
};
use iris_app::{
    AUTO_CHECK_INTERVAL, InitialWindowMode, InitialWindowState, OpenBatchTarget, OpenOrigin,
    OpenRouteDecision, StartupWorkbench, UpdateApplyAction, UpdaterController, UpdaterEvent,
    WindowOccupancy, WorkbenchSyncSnapshot, classify_open_paths, route_open_request,
};
use iris_core::locale::UiLocale;
use iris_core::media_uri::MediaUri;
use iris_core::player::Session;
use iris_core::safe_mode::{LaunchMode, StartupHealthStore, current_unix_ms};
use iris_core::settings::AutoUpdateMode;
use iris_plugin_host::{PluginHost, PluginRegistry, PluginUpdaterConfig, PluginUpdaterHandle};

use super::{IrisWindow, WindowShell};
use crate::platform;
use crate::theme::ThemeTokens;

const STARTUP_UPDATE_CHECK_DELAY: Duration = Duration::from_secs(3);
const CASCADE_STEP_PX: f32 = 28.0;
const MAX_TOTAL_AUXILIARY_WINDOWS: usize = WORKBENCH_MAX_AUXILIARY_WINDOWS;

/// Initial action dispatched to a newly opened window once its shell initializes.
pub(crate) enum WindowLaunchAction {
    /// Local files/folders/subtitles/packages (or empty for `Cmd/Ctrl+N`).
    Paths(Box<super::events::LaunchPaths>),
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

impl WindowLaunchAction {
    pub(crate) fn paths(paths: Vec<PathBuf>) -> Self {
        Self::Paths(Box::new(super::events::LaunchPaths::new(paths)))
    }

    /// Only start a window's work after its profile has been restored.
    pub(crate) fn start(
        mut self,
        executor: &gpui::BackgroundExecutor,
    ) -> (Task<anyhow::Result<Session>>, Self) {
        let session = executor.spawn(async { Session::new() });
        if let Self::Paths(paths) = &mut self {
            paths.start(executor);
        }
        (session, self)
    }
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

#[cfg(any(debug_assertions, feature = "devtools"))]
enum DebugControlOutcome {
    None,
    DeferNative(Box<dyn FnOnce()>),
    AwaitWindow {
        task: Task<bool>,
        command: &'static str,
    },
}

#[derive(Clone)]
struct ManagedWindow {
    id: u64,
    handle: WindowHandle<IrisWindow>,
    root: WeakEntity<IrisWindow>,
    shell: WeakEntity<WindowShell>,
    pending_workbench_edits: usize,
}

pub(crate) struct WindowManager {
    next_id: u64,
    /// Opening a window yields to the event loop. A close may arrive before GPUI builds its root.
    pending_opens: usize,
    /// Open windows in most-recently-focused (MRU) order (`windows[0]` is active/MRU).
    windows: Vec<ManagedWindow>,
    launch_mode: LaunchMode,
    startup_health: Option<StartupHealthStore>,
    startup_settled_recorded: bool,
    plugin_host: Arc<PluginHost>,
    plugin_updater: Option<Arc<PluginUpdaterHandle>>,
    plugin_updater_target: Option<u64>,
    updater: UpdaterController,
    media_keys: Option<platform::MediaKeyBridge>,
    now_playing_owner: Option<u64>,
    // A pending native open reserves the same slot as its eventual handle.
    // Workbench instances can reuse a target name, including after a package update.
    auxiliary_windows: BTreeMap<(u64, WorkbenchId, String), Option<AnyWindowHandle>>,
    pending_playback_claims: Vec<u64>,
    shutting_down_app: bool,
    syncing_workbench: bool,
    syncing_stores: bool,
}

impl Global for WindowManager {}

fn bounds_to_fit_rect(b: Bounds<Pixels>) -> iris_app::FitWindowRect {
    iris_app::FitWindowRect {
        x: f32::from(b.origin.x),
        y: f32::from(b.origin.y),
        w: f32::from(b.size.width),
        h: f32::from(b.size.height),
    }
}

pub(crate) fn centered_on_display(
    desired_size: Size<Pixels>,
    display: Option<Bounds<Pixels>>,
) -> Bounds<Pixels> {
    if let Some(d) = display {
        let (w, h) = super::chrome::geometry::clamp_centered_size_in_display(
            (
                f32::from(desired_size.width),
                f32::from(desired_size.height),
            ),
            f32::from(d.size.width),
            f32::from(d.size.height),
            false,
        );
        Bounds::centered_at(d.center(), size(px(w), px(h)))
    } else {
        Bounds::new(point(px(0.), px(0.)), desired_size)
    }
}

fn display_matches_candidate(d: Bounds<Pixels>, candidate: Bounds<Pixels>) -> bool {
    d.contains(&candidate.center())
        || super::chrome::geometry::rect_overlaps_display(
            bounds_to_fit_rect(candidate),
            bounds_to_fit_rect(d),
            f32::from(d.origin.y),
        )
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
            let clamped = super::chrome::geometry::clamp_rect_on_display(
                (x, y),
                initial.size,
                bounds_to_fit_rect(d),
                0.,
            );
            (
                Bounds::new(
                    point(px(clamped.x), px(clamped.y)),
                    size(px(clamped.w), px(clamped.h)),
                ),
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

/// Computes bounded placement for a custom workbench auxiliary window, clamping its
/// requested size and origin strictly within visible display bounds.
pub(crate) fn clamp_auxiliary_window_bounds(
    desired: Size<Pixels>,
    parent_bounds: Option<Bounds<Pixels>>,
    display: Option<Bounds<Pixels>>,
) -> Bounds<Pixels> {
    let min_w = px(WORKBENCH_MIN_WIDTH as f32);
    let min_h = px(WORKBENCH_MIN_HEIGHT as f32);
    let Some(d) = display else {
        let w = desired.width.max(min_w);
        let h = desired.height.max(min_h);
        return Bounds::new(point(px(40.), px(40.)), size(w, h));
    };
    let max_w = (d.size.width - px(24.)).max(min_w);
    let max_h = (d.size.height - px(48.)).max(min_h);
    let w = desired.width.clamp(min_w, max_w);
    let h = desired.height.clamp(min_h, max_h);
    let min_x = d.origin.x + px(12.);
    let min_y = d.origin.y + px(24.);
    let max_x = (d.origin.x + d.size.width - w - px(12.)).max(min_x);
    let max_y = (d.origin.y + d.size.height - h - px(24.)).max(min_y);
    let (raw_x, raw_y) = if let Some(parent) = parent_bounds {
        let right_x = parent.origin.x + parent.size.width + px(12.);
        if right_x <= max_x {
            (right_x, parent.origin.y)
        } else {
            let left_x = parent.origin.x - w - px(12.);
            if left_x >= min_x {
                (left_x, parent.origin.y)
            } else {
                (
                    parent.origin.x + px(CASCADE_STEP_PX),
                    parent.origin.y + px(CASCADE_STEP_PX),
                )
            }
        }
    } else {
        let centered = Bounds::centered_at(d.center(), size(w, h));
        (centered.origin.x, centered.origin.y)
    };
    Bounds::new(
        point(raw_x.clamp(min_x, max_x), raw_y.clamp(min_y, max_y)),
        size(w, h),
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

fn routing_occupancy(shutting_down: bool, occupancy: WindowOccupancy) -> WindowOccupancy {
    shutting_down
        .then_some(WindowOccupancy::Loading)
        .unwrap_or(occupancy)
}

impl WindowManager {
    /// Initializes app-level singletons, opens the initial window asynchronously, and starts
    /// background coordinators once the first window is registered.
    pub(crate) fn bootstrap(
        startup: StartupWorkbench,
        first_action: WindowLaunchAction,
        launch_mode: LaunchMode,
        startup_health: Option<StartupHealthStore>,
        first_session: Task<anyhow::Result<Session>>,
        cx: &mut App,
    ) -> Task<anyhow::Result<()>> {
        let ui_locale = iris_core::locale::resolve_locale(
            startup.settings().locale,
            platform::system_locale_tag().as_deref(),
        );
        if startup.settings().privacy_mode {
            platform::clear_os_recent_documents();
        }
        PluginRegistry::set_error_locale(ui_locale);
        let (plugin_host, plugin_updater, gh_wake_rx) = if launch_mode.is_safe_mode() {
            (Arc::new(PluginHost::open_safe_mode(None)), None, None)
        } else {
            let host = Arc::new(PluginHost::open_default(
                &startup.settings().disabled_plugins,
            ));
            let (gh_wake_tx, gh_wake_rx) = futures::channel::mpsc::unbounded::<()>();
            let updater_handle = Arc::new(PluginUpdaterHandle::new(
                PluginUpdaterConfig::default(),
                Some(Arc::new(move || {
                    let _ = gh_wake_tx.unbounded_send(());
                })),
            ));
            (host, Some(updater_handle), Some(gh_wake_rx))
        };
        let mut updater = UpdaterController::live();
        updater.set_locale(ui_locale);
        let updater_rx = updater.take_receiver();

        let (media_keys, app_mk_rx) = match platform::MediaKeyBridge::attach_app() {
            Some((bridge, rx)) => (Some(bridge), Some(rx)),
            None => (None, None),
        };

        cx.set_global(Self {
            next_id: 1,
            pending_opens: 0,
            windows: Vec::new(),
            launch_mode,
            startup_health,
            startup_settled_recorded: false,
            plugin_host,
            plugin_updater,
            plugin_updater_target: None,
            updater,
            media_keys,
            now_playing_owner: None,
            auxiliary_windows: BTreeMap::new(),
            pending_playback_claims: Vec::new(),
            shutting_down_app: false,
            syncing_workbench: false,
            syncing_stores: false,
        });

        cx.on_window_closed(Self::on_window_closed).detach();

        let open_first =
            Self::open_window_inner(first_session, startup, first_action, None, false, cx);
        cx.spawn(async move |cx| {
            open_first.await?;
            cx.update(|cx| {
                if !cx.has_global::<Self>() || cx.global::<Self>().shutting_down_app {
                    return;
                }
                // 1. App-level client updater event stream.
                if let Some(mut rx) = updater_rx {
                    cx.spawn(async move |cx| {
                        while let Some(ev) = rx.next().await {
                            cx.update(|cx| Self::on_app_updater_event(ev, cx));
                        }
                    })
                    .detach();
                }

                // 2. Single startup + 12h periodic check schedule for client (+ GitHub plugin updates in normal mode).
                cx.spawn(async move |cx| {
                    cx.background_executor()
                        .timer(STARTUP_UPDATE_CHECK_DELAY)
                        .await;
                    loop {
                        let keep_going = cx.update(Self::run_periodic_auto_checks);
                        if !keep_going {
                            break;
                        }
                        cx.background_executor().timer(AUTO_CHECK_INTERVAL).await;
                    }
                })
                .detach();

                // 3. Single GitHub plugin updater wakeup stream (disabled completely in Safe Mode).
                if let Some(mut gh_wake_rx) = gh_wake_rx {
                    cx.spawn(async move |cx| {
                        while gh_wake_rx.next().await.is_some() {
                            cx.update(Self::drain_shared_github_updater);
                        }
                    })
                    .detach();
                }

                // 4. Single app-level macOS media key listener (`attach_app` returns `None` on Windows).
                if let Some(mut mk_rx) = app_mk_rx {
                    cx.spawn(async move |cx| {
                        while let Some(key) = mk_rx.next().await {
                            cx.update(|cx| Self::dispatch_macos_media_key(key, cx));
                        }
                    })
                    .detach();
                }

                // 5. Single app-level IRIS_CONTROL debug pipe listener (`ThreadRole::ControlPipe`, cap = 1).
                #[cfg(any(debug_assertions, feature = "devtools"))]
                if let Some(mut control) = crate::debug::control_channel() {
                    cx.spawn(async move |cx| {
                        while let Some(line) = control.next().await {
                            let outcome =
                                cx.update(|cx| Self::handle_debug_control_line(&line, cx));
                            match outcome {
                                DebugControlOutcome::None => {}
                                DebugControlOutcome::DeferNative(send) => {
                                    // Native input can synchronously re-enter GPUI. Release App first.
                                    send();
                                }
                                DebugControlOutcome::AwaitWindow { task, command } => {
                                    let status = if task.await { "ok" } else { "failed" };
                                    eprintln!("[iris/control] {command} {status}");
                                }
                            }
                        }
                    })
                    .detach();
                }
            });
            Ok(())
        })
    }

    /// Records normal-mode startup completion in `startup-health.json` exactly once after
    /// the first window settles (never writes success in Safe Mode).
    pub(in crate::ui) fn notify_first_window_settled(cx: &mut App) {
        if !cx.has_global::<Self>() {
            return;
        }
        let mgr = cx.global_mut::<Self>();
        if mgr.launch_mode.is_safe_mode() || mgr.startup_settled_recorded {
            return;
        }
        mgr.startup_settled_recorded = true;
        if let Some(health) = mgr.startup_health.as_mut() {
            health.mark_startup_succeeded(current_unix_ms());
        }
    }

    /// Cleanly relaunches Iris in normal mode from Safe Mode: flushes all stores/settings
    /// via `shutdown_all_for_quit` BEFORE releasing the primary single-instance lock, then
    /// spawns a detached normal process (with `--safe-mode` stripped) and exits cleanly so
    /// the spawned normal process can never race profile reads against exiting Safe Mode writes.
    pub(in crate::ui) fn relaunch_normal_from_safe_mode(cx: &mut App) {
        if !cx.has_global::<Self>() || cx.global::<Self>().shutting_down_app {
            return;
        }
        let loc = Self::live_windows(cx)
            .first()
            .and_then(|w| w.shell.upgrade())
            .map(|s| s.read(cx).ui_locale())
            .unwrap_or(UiLocale::En);
        Self::shutdown_all_for_quit(cx);
        crate::instance::release_primary_instance_lock();
        if let Err(err) = platform::relaunch_normal() {
            log::error!("failed to relaunch Iris in normal mode: {err:#}");
            platform::show_profile_error(loc.pick(
                "无法以正常模式重新启动 Iris，请手动重新打开应用。",
                "Failed to relaunch Iris normally. Please reopen Iris manually.",
            ));
        }
        cx.quit();
    }

    /// Collects plugin IDs currently actively streaming in sibling windows (excluding
    /// `exclude_window_id`) for the global preset stream conflict guard.
    pub(in crate::ui) fn peer_active_stream_plugins(
        exclude_window_id: u64,
        cx: &App,
    ) -> BTreeSet<String> {
        let mut active = BTreeSet::new();
        let Some(mgr) = cx.try_global::<Self>() else {
            return active;
        };
        for win in &mgr.windows {
            if win.id != exclude_window_id
                && let Some(shell) = win.shell.upgrade()
            {
                active.extend(shell.read(cx).app.active_playing_plugin_ids());
            }
        }
        active
    }

    /// Open or focus one auxiliary view of this exact parent workbench.
    pub(in crate::ui) fn open_or_focus_auxiliary_window(
        parent_window_id: u64,
        workbench_id: WorkbenchId,
        target_id: String,
        cx: &mut App,
    ) {
        cx.defer(move |cx| {
            Self::open_or_focus_auxiliary_window_now(parent_window_id, workbench_id, target_id, cx);
        });
    }

    fn open_or_focus_auxiliary_window_now(
        parent_window_id: u64,
        workbench_id: WorkbenchId,
        target_id: String,
        cx: &mut App,
    ) {
        if !cx.has_global::<Self>() {
            return;
        }
        let key = (parent_window_id, workbench_id, target_id.clone());
        let mgr = cx.global::<Self>();
        if mgr.shutting_down_app || mgr.launch_mode.is_safe_mode() {
            return;
        }
        let Some(parent) = mgr
            .windows
            .iter()
            .find(|w| w.id == parent_window_id)
            .cloned()
        else {
            return;
        };
        let Some(parent_shell) = parent.shell.upgrade() else {
            return;
        };
        let shell = parent_shell.read(cx);
        let Some(wb) = shell.app.active_custom_workbench().filter(|wb| {
            wb.workbench_instance_id == workbench_id && wb.auxiliary_open.contains(&target_id)
        }) else {
            return;
        };
        if let Some(existing) = mgr.auxiliary_windows.get(&key).copied() {
            if let Some(handle) = existing {
                let _ = handle.update(cx, |_, window, cx| {
                    window.activate_window();
                    cx.activate(true);
                });
            }
            return;
        }
        let budget_exceeded = mgr.auxiliary_windows.len() >= MAX_TOTAL_AUXILIARY_WINDOWS;
        if budget_exceeded {
            parent_shell.update(cx, |shell, cx| {
                shell.app.close_auxiliary_window(&target_id);
                let loc = shell.ui_locale();
                let msg = match loc {
                    UiLocale::ZhHans => {
                        format!("辅助窗口数量已达上限（最多 {MAX_TOTAL_AUXILIARY_WINDOWS} 个）")
                    }
                    UiLocale::En => {
                        format!("Maximum auxiliary windows reached ({MAX_TOTAL_AUXILIARY_WINDOWS})")
                    }
                };
                shell.show_toast(msg, cx);
            });
            return;
        }

        let (initial_size, aux_title) = {
            let init_sz = wb
                .spec
                .auxiliary
                .iter()
                .find(|a| a.id == target_id)
                .and_then(|a| a.initial_size)
                .map(|[w, h]| size(px(w as f32), px(h as f32)))
                .unwrap_or_else(|| size(px(420.), px(320.)));
            let plugin_name = shell.plugins().display_name(&wb.plugin_id);
            let title = format!("{plugin_name} · {target_id} — Iris");
            (init_sz, title)
        };

        let parent_geom = parent
            .handle
            .update(cx, |_, window, cx| {
                let b = window.bounds();
                let disp = window.display(cx).map(|d| (d.id(), d.visible_bounds()));
                (b, disp)
            })
            .ok();
        let fallback_display = cx
            .primary_display()
            .or_else(|| cx.displays().into_iter().next())
            .map(|d| (d.id(), d.visible_bounds()));
        let target_display = parent_geom
            .as_ref()
            .and_then(|(_, disp)| *disp)
            .or(fallback_display);
        let bounds = clamp_auxiliary_window_bounds(
            initial_size,
            parent_geom.map(|(b, _)| b),
            target_display.map(|(_, b)| b),
        );
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            display_id: target_display.map(|(id, _)| id),
            titlebar: Some(TitlebarOptions {
                title: Some(aux_title.into()),
                appears_transparent: false,
                traffic_light_position: None,
            }),
            window_min_size: Some(size(
                px(WORKBENCH_MIN_WIDTH as f32),
                px(WORKBENCH_MIN_HEIGHT as f32),
            )),
            app_id: Some("app.iris.player".into()),
            ..Default::default()
        };

        cx.global_mut::<Self>()
            .auxiliary_windows
            .insert(key.clone(), None);
        let parent_root = parent.root;
        let key_in_builder = key.clone();
        let open_task = cx.open_window(options, move |window, cx| {
            let view = cx.new(|cx| {
                super::workbench_view::AuxiliaryWorkbenchWindow::new(
                    parent_root,
                    target_id,
                    workbench_id,
                    cx,
                )
            });
            // The parent may have switched workbenches while GPUI opened the window.
            if cx.has_global::<Self>()
                && let Some(slot) = cx
                    .global_mut::<Self>()
                    .auxiliary_windows
                    .get_mut(&key_in_builder)
                && slot.is_none()
            {
                *slot = Some(window.window_handle());
            } else {
                window.remove_window();
            }
            view
        });

        cx.spawn(async move |cx| {
            let opened = open_task.await;
            cx.update(|cx| {
                let still_matching = parent.shell.upgrade().is_some_and(|shell| {
                    shell
                        .read(cx)
                        .app
                        .active_custom_workbench()
                        .is_some_and(|wb| {
                            wb.workbench_instance_id == workbench_id
                                && wb.auxiliary_open.contains(&key.2)
                        })
                });
                if !cx.has_global::<Self>() {
                    if let Ok(handle) = opened {
                        let _ = handle.update(cx, |_, window, _| window.remove_window());
                    }
                    return;
                }
                let mgr = cx.global_mut::<Self>();
                match opened {
                    Ok(handle) => {
                        let registered =
                            mgr.auxiliary_windows.get(&key) == Some(&Some(handle.into()));
                        if registered && !still_matching {
                            mgr.auxiliary_windows.remove(&key);
                        }
                        let _ = handle.update(cx, |_, window, _| {
                            if registered && still_matching {
                                window.activate_window();
                            } else {
                                window.remove_window();
                            }
                        });
                    }
                    Err(err) => {
                        log::warn!("opening auxiliary workbench window failed: {err:#}");
                        if mgr.auxiliary_windows.remove(&key).is_some()
                            && still_matching
                            && let Some(shell) = parent.shell.upgrade()
                        {
                            shell.update(cx, |shell, cx| {
                                shell.app.close_auxiliary_window(&key.2);
                                shell.notify_ui(cx);
                            });
                        }
                    }
                }
            });
        })
        .detach();
    }

    /// Closes a single auxiliary workbench window belonging to `parent_window_id`.
    pub(in crate::ui) fn close_auxiliary_window(
        parent_window_id: u64,
        workbench_id: WorkbenchId,
        target_id: &str,
        cx: &mut App,
    ) {
        if !cx.has_global::<Self>() {
            return;
        }
        let removed = cx.global_mut::<Self>().auxiliary_windows.remove(&(
            parent_window_id,
            workbench_id,
            target_id.to_owned(),
        ));
        if let Some(Some(handle)) = removed {
            cx.defer(move |cx| {
                let _ = handle.update(cx, |_, window, _| window.remove_window());
            });
        }
    }

    /// Closes every open auxiliary workbench window belonging to `parent_window_id`.
    pub(in crate::ui) fn close_auxiliary_windows_for_parent(parent_window_id: u64, cx: &mut App) {
        let handles = Self::take_auxiliary_windows_for_parent(parent_window_id, cx);
        if !handles.is_empty() {
            cx.defer(move |cx| {
                for handle in handles {
                    let _ = handle.update(cx, |_, window, _| window.remove_window());
                }
            });
        }
    }

    fn take_auxiliary_windows_for_parent(
        parent_window_id: u64,
        cx: &mut App,
    ) -> Vec<AnyWindowHandle> {
        if !cx.has_global::<Self>() {
            return Vec::new();
        }
        let mgr = cx.global_mut::<Self>();
        let keys: Vec<_> = mgr
            .auxiliary_windows
            .keys()
            .filter(|(pid, _, _)| *pid == parent_window_id)
            .cloned()
            .collect();
        let mut handles = Vec::with_capacity(keys.len());
        for key in keys {
            if let Some(Some(handle)) = mgr.auxiliary_windows.remove(&key) {
                handles.push(handle);
            }
        }
        handles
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
        let live_ids: Vec<u64> = cx
            .global::<Self>()
            .windows
            .iter()
            .filter_map(|w| {
                w.shell
                    .upgrade()
                    .is_some_and(|shell| !shell.read(cx).shutdown_started())
                    .then_some(w.id)
            })
            .collect();
        let mgr = cx.global_mut::<Self>();
        mgr.windows
            .retain(|w| live_ids.iter().any(|id| *id == w.id));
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
            window_min_size: Some(size(
                px(WORKBENCH_MIN_WIDTH as f32),
                px(WORKBENCH_MIN_HEIGHT as f32),
            )),
            // GPUI 0.3.0 clears `Opaque` windows to solid white (D3D11) / alpha=1.0 black (Metal),
            // hiding Iris's native video underlay. `Transparent` clears to alpha=0.0; on Windows,
            // the video surface resets Win11's accent tint during attachment.
            window_background: WindowBackgroundAppearance::Transparent,
            app_owns_titlebar_drag: true,
            app_id: Some("app.iris.player".into()),
            ..Default::default()
        }
    }

    fn open_window_inner(
        session: Task<anyhow::Result<Session>>,
        startup: StartupWorkbench,
        launch_action: WindowLaunchAction,
        anchor_id: Option<u64>,
        is_secondary: bool,
        cx: &mut App,
    ) -> Task<anyhow::Result<u64>> {
        // Reserve the id and keep the app alive across *both* async operations.
        // A failed session must release this reservation just like a failed window.
        let mgr = cx.global_mut::<Self>();
        mgr.pending_opens += 1;
        let window_id = mgr.next_id;
        mgr.next_id = mgr.next_id.wrapping_add(1).max(1);
        cx.spawn(async move |cx| {
            let opened = match session.await {
                Ok(session) => {
                    cx.update(|cx| {
                        Self::create_window(
                            window_id,
                            session,
                            startup,
                            launch_action,
                            anchor_id,
                            is_secondary,
                            cx,
                        )
                    })
                    .await
                }
                Err(err) => Err(err),
            };
            cx.update(|cx| {
                let mgr = cx.global_mut::<Self>();
                mgr.pending_opens -= 1;
                anyhow::ensure!(!mgr.shutting_down_app, "application is shutting down");
                let result = opened.and_then(|handle| {
                    anyhow::ensure!(
                        cx.global::<Self>()
                            .windows
                            .iter()
                            .any(|w| w.handle == handle),
                        "window was closed or failed to initialize before activation"
                    );
                    handle.update(cx, |_, window, _| window.activate_window())?;
                    cx.activate(true);
                    Self::refresh_macos_now_playing(cx);
                    Ok(window_id)
                });
                if is_secondary && result.is_err() {
                    Self::quit_if_idle(cx);
                }
                result
            })
        })
    }

    fn create_window(
        window_id: u64,
        session: Session,
        startup: StartupWorkbench,
        launch_action: WindowLaunchAction,
        anchor_id: Option<u64>,
        is_secondary: bool,
        cx: &mut App,
    ) -> Task<anyhow::Result<WindowHandle<IrisWindow>>> {
        let mgr = cx.global::<Self>();
        if mgr.shutting_down_app {
            return Task::ready(Err(anyhow::anyhow!("application is shutting down")));
        }
        let launch_mode = mgr.launch_mode;
        let plugin_host = Arc::clone(&mgr.plugin_host);
        let plugin_updater = mgr.plugin_updater.as_ref().map(Arc::clone);
        let current_updater_state = mgr.updater.state().clone();
        let initial_gh_mirror = (!launch_mode.is_safe_mode())
            .then(|| mgr.windows.first().and_then(|w| w.shell.upgrade()))
            .flatten();
        let gh_mirror = initial_gh_mirror.map(|e| e.read(cx).app.export_plugin_github_mirror());

        let displays: Vec<(DisplayId, Bounds<Pixels>)> = cx
            .displays()
            .into_iter()
            .map(|d| (d.id(), d.visible_bounds()))
            .collect();
        let primary = cx.primary_display().map(|d| (d.id(), d.visible_bounds()));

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
        cx.open_window(options, move |window, cx| {
            let view = cx.new(|cx| {
                IrisWindow::new_with_mode(
                    window_id,
                    session,
                    plugin_host,
                    plugin_updater,
                    startup,
                    launch_mode,
                    window,
                    cx,
                )
            });
            let shell = view.read(cx).shell_entity();
            if cx.global::<Self>().shutting_down_app
                || shell.read(cx).viewport.video.borrow().is_none()
            {
                window.remove_window();
                return view;
            }
            shell.update(cx, |m, cx| {
                m.finish_startup(launch_action, window, cx);
                let _ = m.app.mirror_updater_state(current_updater_state);
                if let Some(mirror) = gh_mirror {
                    let _ = m.app.apply_plugin_github_mirror(&mirror);
                }
                m.notify_ui(cx);
            });
            // GPUI paints and runs deferred callbacks before the task resolves. Register the
            // root now so a peer close, settings broadcast or app quit sees the new shell.
            let handle = window
                .window_handle()
                .downcast::<IrisWindow>()
                .expect("GPUI created this window with an IrisWindow root");
            cx.global_mut::<Self>().windows.insert(
                0,
                ManagedWindow {
                    id: window_id,
                    handle,
                    root: view.downgrade(),
                    shell: shell.downgrade(),
                    pending_workbench_edits: 0,
                },
            );
            view
        })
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
            .update(cx, |iris, window, cx| {
                let mut bounds = window.bounds();
                let mut normal = !window.is_fullscreen() && !window.is_maximized();
                // Cascade from the same normal size that exiting the workbench
                // restores. Its temporary frame belongs only to the source window.
                if normal
                    && let Some(wb) = iris.shell_entity().read(cx).app.active_custom_workbench()
                {
                    if let Some((width, height)) = wb.pre_enter_normal_size {
                        bounds.size = size(px(width as f32), px(height as f32));
                    } else {
                        normal = false;
                    }
                }
                let display_id = window.display(cx).map(|d| d.id());
                (bounds, normal, display_id)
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
        Self::spawn_window_with_action(anchor_id, WindowLaunchAction::paths(Vec::new()), cx);
    }

    fn report_spawn_window_failure(err: &anyhow::Error, cx: &mut App) {
        log::error!("spawning new window failed: {err:#}");
        if let Some(mru) = Self::live_windows(cx)
            .first()
            .and_then(|w| w.shell.upgrade())
        {
            mru.update(cx, |shell, cx| {
                let loc = shell.ui_locale();
                shell.show_error_toast(loc.pick("新建窗口失败", "Failed to open new window"), cx);
            });
        }
    }

    fn spawn_window_with_action_task(
        anchor_id: Option<u64>,
        action: WindowLaunchAction,
        cx: &mut App,
    ) -> Task<bool> {
        if !cx.has_global::<Self>() || cx.global::<Self>().shutting_down_app {
            return Task::ready(false);
        }
        let startup = match Self::secondary_startup_for(anchor_id, cx) {
            Ok(startup) => startup,
            Err(err) => {
                Self::report_spawn_window_failure(&anyhow::Error::from(err), cx);
                return Task::ready(false);
            }
        };
        let (session, action) = action.start(cx.background_executor());
        let open_task = Self::open_window_inner(session, startup, action, anchor_id, true, cx);
        cx.spawn(async move |cx| {
            if let Err(err) = open_task.await {
                cx.update(|cx| Self::report_spawn_window_failure(&err, cx));
                return false;
            }
            true
        })
    }

    /// Spawns a new cascaded window executing `action`.
    pub(crate) fn spawn_window_with_action(
        anchor_id: Option<u64>,
        action: WindowLaunchAction,
        cx: &mut App,
    ) {
        Self::spawn_window_with_action_task(anchor_id, action, cx).detach();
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
                w.shell.upgrade().map_or(WindowOccupancy::Idle, |e| {
                    let shell = e.read(cx);
                    // A close callback tears down the surface before GPUI removes the
                    // managed window. Keep that shell protected during the handoff so a
                    // concurrent external open cannot route media into a dead session.
                    routing_occupancy(shell.shutdown_started(), shell.app.window_occupancy())
                })
            })
            .collect()
    }

    /// Routes an external OS open request (macOS Finder/Dock `on_open_urls`, Windows
    /// single-instance IPC) according to the approved multi-window occupancy policy.
    /// Resolves once routing is complete, including registration for newly opened windows.
    pub(crate) fn route_external_open(paths: Vec<PathBuf>, cx: &mut App) -> Task<bool> {
        if !cx.has_global::<Self>() || cx.global::<Self>().shutting_down_app {
            return Task::ready(false);
        }
        let target = classify_open_paths(&paths);
        let windows = Self::live_windows(cx);
        let occupancies = Self::collect_occupancies(&windows, cx);
        let decision = route_open_request(OpenOrigin::ExternalOs, target, None, &occupancies);
        Self::execute_paths_route(decision, None, paths, &windows, cx)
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
        let current_ix = windows
            .iter()
            .position(|w| w.id == source_id)
            .filter(|&ix| {
                windows[ix]
                    .shell
                    .upgrade()
                    .is_some_and(|shell| !shell.read(cx).shutdown_started())
            });
        let occupancies = Self::collect_occupancies(&windows, cx);
        let decision = route_open_request(origin, target, current_ix, &occupancies);
        Self::execute_paths_route(decision, Some(source_id), paths, &windows, cx).detach();
    }

    fn execute_paths_route(
        decision: OpenRouteDecision,
        anchor_id: Option<u64>,
        paths: Vec<PathBuf>,
        windows: &[ManagedWindow],
        cx: &mut App,
    ) -> Task<bool> {
        let target = match decision {
            OpenRouteDecision::ActivateOnly => {
                Self::activate_or_reopen(cx);
                return Task::ready(true);
            }
            OpenRouteDecision::OpenNewWindow => None,
            OpenRouteDecision::UseCurrentWindow => anchor_id
                .and_then(|id| windows.iter().find(|w| w.id == id))
                .or_else(|| windows.first()),
            OpenRouteDecision::ReuseWindow(ix)
            | OpenRouteDecision::AttachSubtitles(ix)
            | OpenRouteDecision::ReviewPluginPackage(ix) => windows.get(ix),
        };
        let Some(win) = target else {
            return Self::spawn_window_with_action_task(
                anchor_id,
                WindowLaunchAction::paths(paths),
                cx,
            );
        };
        let opened = win
            .handle
            .update(cx, |iris, window, cx| {
                window.activate_window();
                iris.open_paths(paths, window, cx);
            })
            .is_ok();
        if opened {
            cx.activate(true);
        }
        Task::ready(opened)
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
        let current_ix = windows
            .iter()
            .position(|w| w.id == source_id)
            .filter(|&ix| {
                windows[ix]
                    .shell
                    .upgrade()
                    .is_some_and(|shell| !shell.read(cx).shutdown_started())
            });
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
        let current_ix = windows
            .iter()
            .position(|w| w.id == source_id)
            .filter(|&ix| {
                windows[ix]
                    .shell
                    .upgrade()
                    .is_some_and(|shell| !shell.read(cx).shutdown_started())
            });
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

    /// Called by GPUI after removal, including windows discarded during initialization.
    fn on_window_closed(cx: &mut App, closed: gpui::WindowId) {
        if !cx.has_global::<Self>() {
            return;
        }
        let (closed_aux, closed_parent_id) = {
            let mgr = cx.global_mut::<Self>();
            if mgr.shutting_down_app {
                return;
            }
            let aux_key = mgr.auxiliary_windows.iter().find_map(|(k, h)| {
                h.is_some_and(|h| h.window_id() == closed)
                    .then(|| k.clone())
            });
            if let Some(key) = aux_key {
                mgr.auxiliary_windows.remove(&key);
                let parent_shell = mgr
                    .windows
                    .iter()
                    .find(|w| w.id == key.0)
                    .map(|w| w.shell.clone());
                (Some((key, parent_shell)), None)
            } else if let Some(index) = mgr
                .windows
                .iter()
                .position(|w| gpui::AnyWindowHandle::from(w.handle).window_id() == closed)
            {
                let window_id = mgr.windows.remove(index).id;
                mgr.pending_playback_claims.retain(|&id| id != window_id);
                if mgr.plugin_updater_target == Some(window_id) {
                    mgr.plugin_updater_target = None;
                }
                if mgr.now_playing_owner == Some(window_id) {
                    mgr.now_playing_owner = None;
                }
                (None, Some(window_id))
            } else {
                (None, None)
            }
        };

        if let Some((key, Some(parent_shell))) = closed_aux {
            cx.defer(move |cx| {
                if let Some(shell) = parent_shell.upgrade()
                    && cx
                        .try_global::<Self>()
                        .is_some_and(|mgr| !mgr.auxiliary_windows.contains_key(&key))
                {
                    shell.update(cx, |shell, cx| {
                        if shell
                            .app
                            .active_custom_workbench()
                            .is_some_and(|wb| wb.workbench_instance_id == key.1)
                            && shell.app.close_auxiliary_window(&key.2)
                        {
                            shell.notify_ui(cx);
                        }
                    });
                }
            });
        }
        if let Some(parent_id) = closed_parent_id {
            let child_handles = Self::take_auxiliary_windows_for_parent(parent_id, cx);
            for handle in child_handles {
                let _ = handle.update(cx, |_, window, _| window.remove_window());
            }
        }
        Self::quit_if_idle(cx);
        Self::refresh_macos_now_playing(cx);
    }

    fn quit_if_idle(cx: &App) {
        let mgr = cx.global::<Self>();
        if mgr.pending_opens == 0 && (cx.windows().is_empty() || mgr.windows.is_empty()) {
            // Only on_app_quit may tear down the shared host after normal window closure.
            cx.quit();
        }
    }

    /// Idempotent multi-window application quit sequence:
    /// 1. Closes any open auxiliary workbench windows.
    /// 2. Shuts down background windows first (`persist_settings = false`) so each flushes
    ///    its own `Store` progress and drops `InlineSvgCache` + `VideoSurface` before `Session`,
    ///    without overwriting `settings.conf`.
    /// 3. Shuts down the focused/MRU window (`windows[0]`) with `persist_settings = true`
    ///    so its final window geometry, volume, and speed win cleanly on disk.
    /// 4. Tears down app-level singletons (`UpdaterController`, `PluginUpdaterHandle`,
    ///    macOS `MediaKeyBridge`, and `PluginHost::shutdown()`).
    pub(crate) fn shutdown_all_for_quit(cx: &mut App) {
        if !cx.has_global::<Self>() {
            return;
        }
        let (windows, aux_handles) = {
            let mgr = cx.global_mut::<Self>();
            if mgr.shutting_down_app {
                return;
            }
            mgr.shutting_down_app = true;
            (
                std::mem::take(&mut mgr.windows),
                std::mem::take(&mut mgr.auxiliary_windows),
            )
        };
        crate::instance::stop_windows_ipc_listener();

        for handle in aux_handles.into_values().flatten() {
            let _ = handle.update(cx, |_, window, _| window.remove_window());
        }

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

        let mgr = cx.global_mut::<Self>();
        mgr.updater.shutdown();
        if let Some(gh) = mgr.plugin_updater.as_ref() {
            gh.shutdown();
        }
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
        if !cx.has_global::<Self>()
            || cx.global::<Self>().shutting_down_app
            || cx.global::<Self>().plugin_updater.is_none()
        {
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
        if !cx.has_global::<Self>()
            || cx.global::<Self>().shutting_down_app
            || cx.global::<Self>().plugin_updater.is_none()
        {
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
        if cx.global::<Self>().plugin_updater.is_none() {
            return true;
        }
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
            cx.update(|cx| {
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
                .is_some_and(|shell| {
                    let shell = shell.read(cx);
                    !shell.shutdown_started() && shell.app.holds_active_playback_claim()
                })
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
            .is_some_and(|shell| {
                let shell = shell.read(cx);
                !shell.shutdown_started() && shell.app.holds_active_playback_claim()
            });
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
                let has_media = !m.shutdown_started() && np.is_some();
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
            .filter(|id| {
                windows.iter().any(|w| {
                    w.id == *id
                        && w.shell
                            .upgrade()
                            .is_some_and(|shell| !shell.read(cx).shutdown_started())
                })
            })
            .or_else(|| {
                windows.iter().find_map(|w| {
                    w.shell
                        .upgrade()
                        .is_some_and(|shell| !shell.read(cx).shutdown_started())
                        .then_some(w.id)
                })
            });
        if let Some(shell) = target_id
            .and_then(|id| windows.iter().find(|w| w.id == id))
            .and_then(|w| w.shell.upgrade())
        {
            shell.update(cx, |shell, cx| shell.handle_platform_media_key(key, cx));
        }
    }

    // ---- App-level debug control pipe dispatch ----

    #[cfg(any(debug_assertions, feature = "devtools"))]
    fn handle_debug_control_line(line: &str, cx: &mut App) -> DebugControlOutcome {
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
            return DebugControlOutcome::None;
        }
        if trimmed == "new-window" || trimmed.starts_with("new-window ") {
            let paths = trimmed
                .strip_prefix("new-window ")
                .map(|path| PathBuf::from(path.trim()))
                .into_iter()
                .collect();
            return DebugControlOutcome::AwaitWindow {
                task: Self::spawn_window_with_action_task(
                    None,
                    WindowLaunchAction::paths(paths),
                    cx,
                ),
                command: "new-window",
            };
        }
        if let Some(arg) = trimmed.strip_prefix("open-external ") {
            return DebugControlOutcome::AwaitWindow {
                task: Self::route_external_open(vec![PathBuf::from(arg.trim())], cx),
                command: "open-external",
            };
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
            return DebugControlOutcome::None;
        }

        let windows = Self::live_windows(cx);
        if let ("key-press", key) = trimmed.split_once(' ').unwrap_or((trimmed, "")) {
            let button = match key {
                "enter" => gpui::KeyboardButton::Enter,
                "space" => gpui::KeyboardButton::Space,
                _ => {
                    eprintln!("[iris/control] key-press invalid");
                    return DebugControlOutcome::None;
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
            return DebugControlOutcome::DeferNative(Box::new(move || {
                let status = if release.is_some_and(|send| send()) {
                    "ok"
                } else {
                    "failed"
                };
                eprintln!("[iris/control] key-press {status}");
            }));
        }
        let Some(mru) = windows.first() else {
            return DebugControlOutcome::None;
        };
        if let Some(arg) = trimmed.strip_prefix("key ") {
            let arg = arg.trim().to_string();
            // Dispatch may borrow IrisWindow again through its action handlers.
            let _ = cx.update_window(mru.handle.into(), |_, window, cx| {
                match gpui::Keystroke::parse_with_os(&arg, cx.platform_info().os) {
                    Ok(k) => {
                        let handled = window.dispatch_keystroke(k, cx);
                        eprintln!("[iris/control] key {arg} handled={handled}");
                    }
                    Err(e) => eprintln!("[iris/control] bad keystroke {arg}: {e:?}"),
                }
            });
            return DebugControlOutcome::None;
        }
        if let Some((action, x, y)) = super::debug_cmd::parse_mouse_command(trimmed) {
            let send = mru
                .handle
                .update(cx, |iris, window, cx| {
                    iris.shell_entity().update(cx, |this, cx| {
                        let vp = window.viewport_size();
                        let inside = x.is_finite()
                            && y.is_finite()
                            && x >= 0.
                            && y >= 0.
                            && x <= f32::from(vp.width)
                            && y <= f32::from(vp.height);
                        let send = platform::synth_mouse(window, cx, action, x as f64, y as f64);
                        if send.is_some() {
                            this.chrome.synth_pointer_active = inside;
                        }
                        send
                    })
                })
                .ok()
                .flatten();
            let Some(send) = send else {
                return DebugControlOutcome::None;
            };
            let Some((cmd_raw, _)) = trimmed.split_once(' ') else {
                return DebugControlOutcome::None;
            };
            let cmd = cmd_raw.to_owned();
            return DebugControlOutcome::DeferNative(Box::new(move || {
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
        DebugControlOutcome::None
    }
}

#[cfg(test)]
mod tests {
    use gpui::{Bounds, point, px, size};

    use super::{
        CASCADE_STEP_PX, cascade_window_bounds, clamp_auxiliary_window_bounds,
        resolve_playback_claim_winner, routing_occupancy, select_macos_now_playing_owner,
    };

    use iris_app::{
        OpenBatchTarget, OpenOrigin, OpenRouteDecision, WindowOccupancy, route_open_request,
    };

    #[test]
    fn auxiliary_window_bounds_clamp_within_visible_display_and_min_size() {
        let display = Bounds::new(point(px(0.), px(0.)), size(px(1280.), px(720.)));
        let parent = Bounds::new(point(px(100.), px(100.)), size(px(680.), px(360.)));

        // Fits cleanly to the right of parent when room is available.
        let lyrics =
            clamp_auxiliary_window_bounds(size(px(560.), px(160.)), Some(parent), Some(display));
        assert_eq!(lyrics.size, size(px(560.), px(160.)));
        assert!(lyrics.origin.x >= px(12.));
        assert!(lyrics.origin.x + lyrics.size.width <= px(1280. - 12.));
        assert!(lyrics.origin.y >= px(24.));
        assert!(lyrics.origin.y + lyrics.size.height <= px(720. - 24.));

        // Tiny requested size clamps up to WORKBENCH_MIN_WIDTH x WORKBENCH_MIN_HEIGHT (240x120).
        let tiny = clamp_auxiliary_window_bounds(size(px(80.), px(50.)), None, Some(display));
        assert_eq!(tiny.size, size(px(240.), px(120.)));

        // Oversized requested size clamps down inside visible display margins.
        let huge = clamp_auxiliary_window_bounds(size(px(2400.), px(1600.)), None, Some(display));
        assert_eq!(huge.size, size(px(1280. - 24.), px(720. - 48.)));
        assert_eq!(huge.origin, point(px(12.), px(24.)));
    }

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
    fn shutting_down_window_stays_protected_from_media_routing() {
        let occupancy = routing_occupancy(true, WindowOccupancy::Photo);
        assert_eq!(occupancy, WindowOccupancy::Loading);
        assert!(occupancy.is_protected());
        assert_eq!(
            route_open_request(
                OpenOrigin::ExternalOs,
                OpenBatchTarget::Media,
                None,
                &[occupancy],
            ),
            OpenRouteDecision::OpenNewWindow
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
