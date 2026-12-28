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

mod draft_close;
mod lifecycle;
mod online;
mod placement;
mod sync;

#[cfg(any(debug_assertions, feature = "devtools"))]
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt;
use gpui::{App, AppContext as _, Global, Task, WeakEntity, WindowHandle};
use iris_app::{StartupWorkbench, UpdaterController, UpdaterEvent};
use iris_core::player::Session;
use iris_core::safe_mode::{LaunchMode, StartupHealthStore};
use iris_plugin_host::{PluginHost, PluginRegistry, PluginUpdaterConfig, PluginUpdaterHandle};

pub(in crate::ui) use lifecycle::LocalOpen;
use lifecycle::{AuxiliaryWindowRegistry, PresenterWindowRegistry};
pub(crate) use lifecycle::{LaunchPaths, WindowLaunchAction};
#[allow(unused_imports)]
pub(crate) use placement::{
    cascade_window_bounds, centered_on_display, clamp_auxiliary_window_bounds,
    resolve_window_placement, select_macos_now_playing_owner,
};
use sync::PeriodicCheckOutcome;
pub(in crate::ui) use sync::{PluginLifecycleBroadcast, ProfileRequest};

use super::{IrisWindow, WindowShell};
use crate::platform;

const STARTUP_UPDATE_CHECK_DELAY: Duration = Duration::from_secs(3);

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
    shutdown: iris_app::WindowShutdownCoordinator,
}

impl ManagedWindow {
    // Synchronous broadcasts can run inside a WindowShell update. Reading the
    // initiating entity again would panic, even to inspect a single flag.
    fn is_live(&self) -> bool {
        !self.shutdown.is_done() && self.shell.upgrade().is_some()
    }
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
    account: Option<iris_app::account::Account>,
    github_expiry: Option<Task<()>>,
    telemetry: Option<(Arc<iris_app::telemetry::Telemetry>, Task<()>)>,
    media_keys: Option<platform::MediaKeyBridge>,
    now_playing_owner: Option<u64>,
    // Pending and open auxiliary windows share one generation-fenced registry so
    // close+reopen races can never steal slots or orphan a live OS window on late failure.
    auxiliary_windows: AuxiliaryWindowRegistry,
    // Dual-screen fullscreen Presenter Control Windows keyed by parent window ID (#324).
    presenter_windows: PresenterWindowRegistry,
    pending_playback_claims: Vec<u64>,
    profile_imports: sync::ProfileImports,
    shutting_down_app: bool,
    syncing_stores: bool,
}

impl Global for WindowManager {}

type PluginRuntimeInit = (
    Arc<PluginHost>,
    Option<Arc<PluginUpdaterHandle>>,
    Option<futures::channel::mpsc::UnboundedReceiver<()>>,
);

struct BackgroundStreams {
    updater_rx: Option<futures::channel::mpsc::UnboundedReceiver<UpdaterEvent>>,
    gh_wake_rx: Option<futures::channel::mpsc::UnboundedReceiver<()>>,
    app_mk_rx: Option<futures::channel::mpsc::UnboundedReceiver<platform::MediaKey>>,
}

impl WindowManager {
    fn init_plugin_runtime(
        launch_mode: LaunchMode,
        disabled_plugins: &[String],
    ) -> PluginRuntimeInit {
        if launch_mode.is_safe_mode() {
            return (Arc::new(PluginHost::open_safe_mode(None)), None, None);
        }
        let host = Arc::new(PluginHost::open_default(disabled_plugins));
        let (gh_wake_tx, gh_wake_rx) = futures::channel::mpsc::unbounded::<()>();
        let updater_handle = Arc::new(PluginUpdaterHandle::new(
            PluginUpdaterConfig::default(),
            Some(Arc::new(move || {
                let _ = gh_wake_tx.unbounded_send(());
            })),
        ));
        (host, Some(updater_handle), Some(gh_wake_rx))
    }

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
        let (plugin_host, plugin_updater, gh_wake_rx) =
            Self::init_plugin_runtime(launch_mode, &startup.settings().disabled_plugins);

        let mut updater = Self::app_updater(startup.settings().auto_update);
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
            account: (!launch_mode.is_safe_mode())
                .then(iris_app::account::Account::configured)
                .flatten(),
            github_expiry: None,
            telemetry: None,
            media_keys,
            now_playing_owner: None,
            auxiliary_windows: AuxiliaryWindowRegistry::default(),
            presenter_windows: PresenterWindowRegistry::default(),
            pending_playback_claims: Vec::new(),
            profile_imports: sync::ProfileImports::default(),
            shutting_down_app: false,
            syncing_stores: false,
        });

        cx.on_window_closed(Self::on_window_closed).detach();

        let streams = BackgroundStreams {
            updater_rx,
            gh_wake_rx,
            app_mk_rx,
        };
        let open_first =
            Self::open_window_inner(first_session, Some(startup), first_action, None, cx);
        cx.spawn(async move |cx| {
            open_first.await?;
            cx.update(|cx| Self::start_background_coordinators(streams, cx));
            Ok(())
        })
    }

    fn app_updater(mode: iris_core::settings::AutoUpdateMode) -> UpdaterController {
        #[cfg(any(debug_assertions, feature = "devtools"))]
        if platform::is_disposable_devtools_profile(std::env::var_os)
            && let Ok(port) = std::env::var("IRIS_TEST_UPDATER_PORT")
        {
            return UpdaterController::loopback(
                port.parse().expect("invalid test updater port"),
                mode,
            );
        }
        UpdaterController::live(mode)
    }

    fn start_background_coordinators(streams: BackgroundStreams, cx: &mut App) {
        if !cx.has_global::<Self>() || cx.global::<Self>().shutting_down_app {
            return;
        }
        // 1. App-level client updater event stream.
        if let Some(rx) = streams.updater_rx {
            Self::spawn_app_updater_stream(rx, cx);
        }
        // 2. Single startup + 12h periodic check schedule for client (+ GitHub plugin updates in normal mode).
        Self::spawn_periodic_auto_check_loop(cx);
        Self::start_telemetry(cx);
        // 3. Single GitHub plugin updater wakeup stream (disabled completely in Safe Mode).
        if let Some(gh_wake_rx) = streams.gh_wake_rx {
            Self::spawn_github_updater_stream(gh_wake_rx, cx);
        }
        // 4. Single app-level macOS media key listener (`attach_app` returns `None` on Windows).
        if let Some(mk_rx) = streams.app_mk_rx {
            Self::spawn_macos_media_key_stream(mk_rx, cx);
        }
        // 5. Single app-level debug pipe listener (`ThreadRole::ControlPipe`, cap = 1).
        #[cfg(any(debug_assertions, feature = "devtools"))]
        Self::spawn_debug_control_stream(cx);
    }

    fn spawn_app_updater_stream(
        mut rx: futures::channel::mpsc::UnboundedReceiver<UpdaterEvent>,
        cx: &mut App,
    ) {
        cx.spawn(async move |cx| {
            while let Some(ev) = rx.next().await {
                cx.update(|cx| Self::on_app_updater_event(ev, cx));
            }
        })
        .detach();
    }

    fn spawn_periodic_auto_check_loop(cx: &mut App) {
        cx.spawn(async move |cx| {
            cx.background_executor()
                .timer(STARTUP_UPDATE_CHECK_DELAY)
                .await;
            while let PeriodicCheckOutcome::Next(next_wait) =
                cx.update(Self::run_periodic_auto_checks)
            {
                cx.background_executor().timer(next_wait).await;
            }
        })
        .detach();
    }

    fn spawn_github_updater_stream(
        mut gh_wake_rx: futures::channel::mpsc::UnboundedReceiver<()>,
        cx: &mut App,
    ) {
        cx.spawn(async move |cx| {
            while gh_wake_rx.next().await.is_some() {
                cx.update(Self::drain_shared_github_updater);
            }
        })
        .detach();
    }

    fn spawn_macos_media_key_stream(
        mut mk_rx: futures::channel::mpsc::UnboundedReceiver<platform::MediaKey>,
        cx: &mut App,
    ) {
        cx.spawn(async move |cx| {
            while let Some(key) = mk_rx.next().await {
                cx.update(|cx| Self::dispatch_macos_media_key(key, cx));
            }
        })
        .detach();
    }

    // ---- App-level debug control pipe dispatch ----

    #[cfg(any(debug_assertions, feature = "devtools"))]
    fn spawn_debug_control_stream(cx: &mut App) {
        if let Some(mut control) = crate::debug::control_channel() {
            cx.spawn(async move |cx| {
                while let Some(line) = control.next().await {
                    let outcome = cx.update(|cx| Self::handle_debug_control_line(&line, cx));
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
    }

    #[cfg(any(debug_assertions, feature = "devtools"))]
    fn handle_debug_window_command(trimmed: &str, cx: &mut App) -> Option<DebugControlOutcome> {
        if let Some(pair) = trimmed.strip_prefix("paired-edits ")
            && platform::is_disposable_devtools_profile(std::env::var_os)
        {
            // Run two edits inside one App::update. Real OS events may have a
            // separate defer queue for each input and cannot force this ordering.
            use iris_core::{keymap::KeymapScheme, locale::AppLocale};
            let windows = Self::live_windows(cx);
            let applied = pair.split_once(' ').is_some_and(|(first, second)| {
                let [recent, other] = windows.as_slice() else {
                    return false;
                };
                [(other, first), (recent, second)]
                    .into_iter()
                    .all(|(win, edit)| {
                        let Some(shell) = win.shell.upgrade() else {
                            return false;
                        };
                        shell.update(cx, |shell, cx| {
                            let change = match edit {
                                "en" => shell.app.set_locale(AppLocale::En),
                                "zh" => shell.app.set_locale(AppLocale::ZhHans),
                                "mpv" => shell
                                    .app
                                    .workbench_mut()
                                    .set_keymap_scheme(KeymapScheme::MpvClassic),
                                "iris" => shell
                                    .app
                                    .workbench_mut()
                                    .set_keymap_scheme(KeymapScheme::IrisDefault),
                                "privacy" => {
                                    shell.set_privacy_mode(
                                        !shell.settings().privacy_mode,
                                        None,
                                        cx,
                                    );
                                    return true;
                                }
                                _ => return false,
                            };
                            if let Some(change) = change {
                                shell.apply_workbench_changes(change, None, cx);
                                return true;
                            }
                            false
                        })
                    })
            });
            eprintln!("[iris/control] paired-edits {applied}");
            return Some(DebugControlOutcome::None);
        }
        if trimmed == "windows" {
            let windows = Self::live_windows(cx);
            let mut entries = Vec::with_capacity(windows.len());
            for (ix, w) in windows.iter().enumerate() {
                if let Some(shell) = w.shell.upgrade() {
                    let occ = shell.read(cx).window_occupancy();
                    entries.push(format!(
                        "{{\"index\":{ix},\"id\":{},\"occupancy\":\"{occ:?}\"}}",
                        w.id
                    ));
                }
            }
            eprintln!("[iris/control] windows [{}]", entries.join(","));
            return Some(DebugControlOutcome::None);
        }
        if trimmed == "new-window" || trimmed.starts_with("new-window ") {
            let paths = trimmed
                .strip_prefix("new-window ")
                .map(|path| PathBuf::from(path.trim()))
                .into_iter()
                .collect();
            return Some(DebugControlOutcome::AwaitWindow {
                task: Self::spawn_window_with_action_task(
                    None,
                    WindowLaunchAction::paths(paths),
                    cx,
                ),
                command: "new-window",
            });
        }
        if let Some(arg) = trimmed.strip_prefix("open-external ") {
            return Some(DebugControlOutcome::AwaitWindow {
                task: Self::route_external_open(vec![PathBuf::from(arg.trim())], cx),
                command: "open-external",
            });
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
            return Some(DebugControlOutcome::None);
        }
        None
    }

    #[cfg(any(debug_assertions, feature = "devtools"))]
    fn handle_debug_key_press(
        key: &str,
        windows: &[ManagedWindow],
        cx: &mut App,
    ) -> DebugControlOutcome {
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
        DebugControlOutcome::DeferNative(Box::new(move || {
            let status = if release.is_some_and(|send| send()) {
                "ok"
            } else {
                "failed"
            };
            eprintln!("[iris/control] key-press {status}");
        }))
    }

    #[cfg(any(debug_assertions, feature = "devtools"))]
    fn handle_debug_mouse_command(
        mru: &ManagedWindow,
        trimmed: &str,
        action: platform::SyntheticMouse,
        x: f32,
        y: f32,
        cx: &mut App,
    ) -> DebugControlOutcome {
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
        DebugControlOutcome::DeferNative(Box::new(move || {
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
        }))
    }

    #[cfg(any(debug_assertions, feature = "devtools"))]
    fn handle_debug_control_line(line: &str, cx: &mut App) -> DebugControlOutcome {
        let trimmed = line.trim();
        if let Some(outcome) = Self::handle_debug_window_command(trimmed, cx) {
            return outcome;
        }
        let windows = Self::live_windows(cx);
        if let ("key-press", key) = trimmed.split_once(' ').unwrap_or((trimmed, "")) {
            return Self::handle_debug_key_press(key, &windows, cx);
        }
        let Some(mru) = windows.first() else {
            return DebugControlOutcome::None;
        };
        let child = trimmed
            .strip_prefix("settings-window ")
            .map(|command| ("settings-window", None, command))
            .or_else(|| {
                trimmed
                    .strip_prefix("panel-window ")?
                    .split_once(' ')
                    .map(|(id, command)| ("panel-window", Some(id), command))
            });
        if let Some((kind, panel, command)) = child
            && platform::is_disposable_devtools_profile(std::env::var_os)
        {
            let Some(handle) = mru.shell.upgrade().and_then(|s| match panel {
                Some(id) => s.read(cx).panel_window_handle(id, cx),
                None => s.read(cx).settings_window,
            }) else {
                eprintln!("[iris/control] {kind} missing");
                return DebugControlOutcome::None;
            };
            if command == "id" {
                eprintln!("[iris/control] {kind} {:?}", handle.window_id());
            } else if command == "focus" {
                let activated = cx
                    .update_window(handle, |_, window, cx| {
                        window.activate_window();
                        cx.activate(true);
                    })
                    .is_ok();
                eprintln!("[iris/control] {kind} focus {activated}");
            } else if command == "input" && panel.is_some() {
                if cx
                    .update_window(handle, |_, window, cx| {
                        mru.shell
                            .upgrade()
                            .map(|s| s.read(cx).debug_panel_input(window))
                    })
                    .ok()
                    .flatten()
                    .is_none()
                {
                    eprintln!("[iris/control] panel-window missing");
                }
            } else if let Some(k) = command.strip_prefix("key ") {
                let handled = cx
                    .update_window(handle, |_, window, cx| {
                        gpui::Keystroke::parse_with_os(k, cx.platform_info().os)
                            .is_ok_and(|k| window.dispatch_keystroke(k, cx))
                    })
                    .unwrap_or(false);
                eprintln!("[iris/control] {kind} key {handled}");
            } else if let Some((action, x, y)) = parse_mouse_command(command) {
                let send = cx
                    .update_window(handle, |_, w, cx| {
                        platform::synth_mouse(w, cx, action, x as f64, y as f64)
                    })
                    .ok()
                    .flatten();
                return DebugControlOutcome::DeferNative(Box::new(move || {
                    eprintln!(
                        "[iris/control] {kind} pointer {}",
                        send.is_some_and(|f| f())
                    )
                }));
            }
            return DebugControlOutcome::None;
        }
        if let Some(arg) = trimmed.strip_prefix("key-repeat ")
            && platform::is_disposable_devtools_profile(std::env::var_os)
        {
            // dispatch_keystroke always synthesizes a fresh key-down. Exercise
            // GPUI's actual held-key path without generating another press.
            let sent = cx
                .update_window(mru.handle.into(), |_, window, cx| {
                    let Ok(keystroke) = gpui::Keystroke::parse_with_os(arg, cx.platform_info().os)
                    else {
                        return false;
                    };
                    window.dispatch_event(
                        gpui::PlatformInput::KeyDown(gpui::KeyDownEvent {
                            keystroke,
                            is_held: true,
                            prefer_character_input: false,
                        }),
                        cx,
                    );
                    true
                })
                .unwrap_or(false);
            eprintln!("[iris/control] key-repeat {sent}");
            return DebugControlOutcome::None;
        }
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
        if trimmed.starts_with("scroll-px ") {
            // Unlike wheel notches, precise scrolls carry a touch lifecycle. Dispatch
            // through GPUI hit testing so panels and controls can consume the event.
            let Some(event) = parse_pixel_scroll(trimmed) else {
                eprintln!("[iris/control] scroll-px invalid");
                return DebugControlOutcome::None;
            };
            let result = cx.update_window(mru.handle.into(), |_, window, cx| {
                window.dispatch_event(gpui::PlatformInput::Scroll(event), cx);
            });
            let status = if result.is_ok() { "ok" } else { "failed" };
            eprintln!("[iris/control] scroll-px {status}");
            return DebugControlOutcome::None;
        }
        if let Some((action, x, y)) = parse_mouse_command(trimmed) {
            return Self::handle_debug_mouse_command(mru, trimmed, action, x, y, cx);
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

#[cfg(any(debug_assertions, feature = "devtools"))]
fn parse_mouse_command(line: &str) -> Option<(platform::SyntheticMouse, f32, f32)> {
    use platform::SyntheticMouse;
    let (cmd, arg) = line.split_once(' ')?;
    let mut it = arg.split_whitespace();
    let action = match cmd {
        "move" => SyntheticMouse::Move,
        "wheel" => {
            let ticks = it.next_back()?.parse::<i16>().ok()?;
            // WM_MOUSEWHEEL represents the delta in a signed 16-bit word.
            if !matches!(ticks, -200..=-1 | 1..=200) {
                return None;
            }
            SyntheticMouse::Wheel(ticks)
        }
        "click" => SyntheticMouse::Click,
        "toggle-click" => SyntheticMouse::ToggleClick,
        "shift-click" => SyntheticMouse::ShiftClick,
        "double-click" => SyntheticMouse::DoubleClick,
        "right-click" => SyntheticMouse::RightClick,
        "drag-start" => SyntheticMouse::DragStart,
        "drag-move" => SyntheticMouse::DragMove,
        "drag-end" => SyntheticMouse::DragEnd,
        _ => return None,
    };
    let x = it.next()?.parse::<f32>().ok()?;
    let y = it.next()?.parse::<f32>().ok()?;
    (x.is_finite() && y.is_finite() && it.next().is_none()).then_some((action, x, y))
}

#[cfg(all(test, any(debug_assertions, feature = "devtools")))]
mod tests {
    use super::parse_mouse_command;
    use crate::platform::SyntheticMouse;

    #[test]
    fn pointer_gestures_require_exactly_two_finite_coordinates() {
        for (name, action) in [
            ("move", SyntheticMouse::Move),
            ("click", SyntheticMouse::Click),
            ("toggle-click", SyntheticMouse::ToggleClick),
            ("shift-click", SyntheticMouse::ShiftClick),
            ("double-click", SyntheticMouse::DoubleClick),
            ("right-click", SyntheticMouse::RightClick),
            ("drag-start", SyntheticMouse::DragStart),
            ("drag-move", SyntheticMouse::DragMove),
            ("drag-end", SyntheticMouse::DragEnd),
        ] {
            let input = format!("{name} 1.25 -2");
            assert_eq!(parse_mouse_command(&input), Some((action, 1.25, -2.)));
        }
        for n in [-200, -1, 1, 200] {
            let input = format!("wheel 150.5 280 {n}");
            assert_eq!(
                parse_mouse_command(&input),
                Some((SyntheticMouse::Wheel(n), 150.5, 280.))
            );
        }
        for invalid in [
            "wheel 12 20",
            "wheel nan 20 1",
            "wheel 12 20 1.5",
            "wheel 12 20 -201",
            "wheel 12 20 201",
            "wheel 12 20 0",
            "wheel 12 20 1 extra",
            "click NaN 1",
            "move 2 inf",
            "double-click 5",
            "click x 1 2",
            "right-click 1 2 3",
            "drag-start -inf 1",
            "drag-move 1",
            "drag-end 0 0 extra",
            "bogus 0 1",
        ] {
            assert!(parse_mouse_command(invalid).is_none());
        }
    }
}

#[cfg(any(debug_assertions, feature = "devtools"))]
fn parse_pixel_scroll(line: &str) -> Option<gpui::ScrollEvent> {
    use gpui::{ScrollDelta, ScrollSource, TouchPhase, point, px};
    let mut args = line.strip_prefix("scroll-px ")?.split_whitespace();
    let touch_phase = match args.next()? {
        "start" => TouchPhase::Started,
        "move" => TouchPhase::Moved,
        "end" => TouchPhase::Ended,
        "cancel" => TouchPhase::Cancelled,
        _ => return None,
    };
    let mut value = || {
        args.next()?
            .parse::<f32>()
            .ok()
            .filter(|v| v.is_finite())
            .map(px)
    };
    let position = point(value()?, value()?);
    let delta = ScrollDelta::Pixels(point(value()?, value()?));
    args.next().is_none().then_some(gpui::ScrollEvent {
        position,
        delta,
        touch_phase,
        // scroll-px supplies finger displacement directly. It is dispatched
        // outside AppKit and must not inherit a previous wheel event's sign.
        source: ScrollSource::Touch,
        modifiers: Default::default(),
    })
}

#[cfg(test)]
mod pixel_scroll_tests {
    #[test]
    fn precise_scroll_requires_a_phase_position_and_finite_pixel_delta() {
        use super::parse_pixel_scroll;
        let event = parse_pixel_scroll("scroll-px move 80 190 1 -95.5").unwrap();
        assert_eq!(event.touch_phase, gpui::TouchPhase::Moved);
        assert_eq!(event.source, gpui::ScrollSource::Touch);
        let gpui::ScrollDelta::Pixels(delta) = event.delta else {
            panic!("expected precise scrolling");
        };
        assert_eq!(delta, gpui::point(gpui::px(1.), gpui::px(-95.5)));
        for command in [
            "scroll-px hold 1 2 3 4",
            "scroll-px start 1 2 0",
            "scroll-px end 1 2 nan 4",
            "scroll-px cancel 1 2 0 0 extra",
        ] {
            assert!(parse_pixel_scroll(command).is_none(), "{command}");
        }
    }
}
