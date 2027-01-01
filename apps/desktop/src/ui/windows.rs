//! Window lifetime belongs to the process. The player, input state and video
//! endpoint stay in their own Desktop, including during asynchronous shutdown.
use super::{
    Desktop,
    plugins::PluginCenter,
    settings::{SettingsActions, SettingsWindow},
    window_placement::{self, LayoutState},
};
use crate::{platform, profile::ProfileClient, progress::History, startup};
use futures::future::join_all;
use gpui::{
    App, AppContext, Context, Entity, Global, QuitMode, SharedString, WeakEntity, Window,
    WindowBounds, WindowHandle, WindowId, WindowOptions, px, size,
};
use iris_app::{LocalBatch, Phase};
use iris_data::config::Preferences;
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    rc::Rc,
    sync::{Arc, Mutex},
};

#[cfg(feature = "devtools")]
use std::path::PathBuf;

mod notes;
mod playback;
mod preferences;
#[cfg(feature = "devtools")]
mod probe;
#[path = "../startup/safe/prompt.rs"]
mod recovery;
mod reference;
#[cfg(feature = "devtools")]
mod restart;
mod session;
mod settings_bridge;
use playback::Playback;
pub(super) use playback::configured_action;
pub(super) use preferences::{
    TimelineVisibility, apply_appearance, audio_effects_from_preferences, capture_format_from_str,
    capture_format_to_str, output_policy_from_preferences, playback_mode_from_str,
    playback_mode_to_str, subtitle_style_from_preferences, timeline_visibility_from_str,
};
pub(super) use reference::{Reference, ReferenceMode};
pub(in crate::ui) use settings_bridge::{apply_saved_keymap, is_favorite, toggle_favorite};

struct SettingsHost {
    handle: WindowHandle<SettingsWindow>,
    mode: startup::Mode,
    owner: WeakEntity<Desktop>,
}

#[derive(Default)]
struct Windows {
    opening: usize,
    preferences: Preferences,
    playback: Playback,
    edits: Option<preferences::Writes>,
    latest_playing: Option<iris_app::LoadId>,
    last_active_normal: Option<WindowId>,
    quitting: bool,
    cleanup_failed: bool,
    startup: Option<startup::safe::Attempt>,
    profile: Option<ProfileClient>,
    selected_portable: Option<bool>,
    repair: Option<startup::safe::RepairTarget>,
    #[cfg(feature = "devtools")]
    fixture_session: Option<(u64, u64)>,
    history: Option<Rc<RefCell<History>>>,
    plugin_center: Option<Entity<PluginCenter>>,
    settings: Option<SettingsHost>,
    settings_opening: bool,
    notes: Option<notes::Host>,
    bridge: settings_bridge::BridgeState,
    // Native destruction can remove the GPUI root before the close observer
    // runs. Hold each owner only through its own worker's last join.
    owners: HashMap<WindowId, Entity<Desktop>>,
}

impl Global for Windows {}

pub(super) fn ensure_history(mode: startup::Mode, cx: &mut App) -> Option<Rc<RefCell<History>>> {
    Windows::ensure_history(mode, cx)
}

impl Desktop {
    pub(in crate::ui) fn repair_target(&self, cx: &App) -> Option<startup::safe::RepairTarget> {
        let windows = cx.try_global::<Windows>()?;
        (self.mode == startup::Mode::Safe
            && !windows.quitting
            && self.profile.is_none()
            && self.reference.is_none())
        .then(|| windows.repair.clone())
        .flatten()
    }

    /// A persistent worker alone is insufficient. It may belong to a fixture
    /// or another window. Never expose a path in the command catalog.
    pub(in crate::ui) fn selected_profile_portable(&self, cx: &App) -> Option<bool> {
        let windows = cx.try_global::<Windows>()?.normal(self.mode)?;
        let client = self.profile.as_ref()?;
        let owner = windows.profile.as_ref()?;
        if !client.persistent()
            || client.profile_id() != owner.profile_id()
            || client.session_id() != owner.session_id()
        {
            return None;
        }
        windows.selected_portable
    }
}

#[cfg(feature = "devtools")]
impl Desktop {
    /// Explicit, script-created fixtures only. A normal ephemeral launch,
    /// a private window or a diagnostic invocation cannot enable this path.
    pub(in crate::ui) fn is_dev_profile(&self, cx: &App) -> bool {
        self.mode == startup::Mode::Normal
            && self.profile.as_ref().is_some_and(|client| {
                cx.try_global::<Windows>().is_some_and(|windows| {
                    !windows.quitting
                        && windows.fixture_session
                            == Some((client.profile_id(), client.session_id()))
                })
            })
    }
}

enum Slot<T> {
    Empty,
    Active(T),
    Done(Result<(), &'static str>),
}

impl<T> Slot<T> {
    fn install(slot: &Mutex<Self>, value: T) -> Result<(), &'static str> {
        let mut guard = slot.lock().map_err(|_| "session installation failed")?;
        *guard = Self::Active(value);
        Ok(())
    }

    fn finish(
        slot: &Mutex<Self>,
        poisoned: &'static str,
        close: impl FnOnce(T) -> Result<(), &'static str>,
    ) -> Result<(), &'static str> {
        let mut guard = slot.lock().map_err(|_| poisoned)?;
        match std::mem::replace(&mut *guard, Self::Done(Err(poisoned))) {
            Self::Empty => {
                *guard = Self::Empty;
                Ok(())
            }
            Self::Done(result) => {
                *guard = Self::Done(result);
                result
            }
            Self::Active(value) => {
                let result = close(value);
                *guard = Self::Done(result);
                result
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum QuitPhase {
    NotStarted,
    Windows,
    Background,
    Finished,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct QuitProgress {
    phase: QuitPhase,
    prior: Result<(), &'static str>,
    windows: Result<(), &'static str>,
    #[cfg(feature = "devtools")]
    announced: bool,
}

impl Default for QuitProgress {
    fn default() -> Self {
        Self {
            phase: QuitPhase::NotStarted,
            prior: Ok(()),
            windows: Ok(()),
            #[cfg(feature = "devtools")]
            announced: false,
        }
    }
}

fn complete_shutdown(
    outcome: &Cell<Result<(), &'static str>>,
    progress: &Cell<QuitProgress>,
    finish_plugin: impl FnOnce() -> Result<(), &'static str>,
    finish_session: impl FnOnce() -> Result<(), &'static str>,
    #[cfg(feature = "devtools")] announce: impl FnOnce(),
) -> Result<(), &'static str> {
    // Always drain plugin and session resources, even when on_app_quit never
    // ran, failed in an earlier phase, or hit GPUI's native quit deadline.
    let plugin = finish_plugin();
    let session = finish_session();
    let mut state = progress.get();
    match state.phase {
        QuitPhase::NotStarted | QuitPhase::Windows | QuitPhase::Finished => {
            outcome.get().and(plugin).and(session)
        }
        QuitPhase::Background => {
            // Foreground window teardown already completed; GPUI's quit
            // timeout only interrupted waiting for background cleanup.
            let closed = state.windows.and(plugin).and(session);
            let final_result = closed.and(state.prior);
            outcome.set(final_result);
            #[cfg(feature = "devtools")]
            if closed.is_ok() && state.prior.is_ok() && !state.announced {
                announce();
                state.announced = true;
            }
            state.phase = QuitPhase::Finished;
            progress.set(state);
            final_result
        }
    }
}

pub fn launch(
    scope: startup::Scope,
    batch: LocalBatch,
    #[cfg(feature = "devtools")] probe: Option<super::Probe>,
) -> Result<(), &'static str> {
    let outcome = Rc::new(Cell::new(Err("could not create a window")));
    let launched = Rc::clone(&outcome);
    let progress = Rc::new(Cell::new(QuitProgress::default()));
    let quit_progress = Rc::clone(&progress);
    let Some(launch) = recovery::Launch::prepare(scope, &batch)? else {
        return Ok(());
    };
    let accepting = Rc::new(Cell::new(launch.associations()));
    let filter = Rc::clone(&accepting);
    let application = match platform::application() {
        Ok(app) => app,
        Err(error) => {
            launch.cancel()?;
            return Err(error);
        }
    };
    // Native shutdown can drop its quit future at GPUI's quit deadline.
    // Share one serialized slot per background resource so post-loop cleanup
    // can finish or observe the exact in-flight result without double-running.
    let plugin_slot = Arc::new(Mutex::new(Slot::<iris_plugin_host::runner::Runner>::Empty));
    let install_plugin = Arc::clone(&plugin_slot);
    let finish_plugin = move || -> Result<(), &'static str> {
        Slot::finish(&plugin_slot, "plugin shutdown failed", |runner| {
            runner.shutdown().map_err(|_| "plugin shutdown failed")
        })
    };
    let post_plugin = finish_plugin.clone();
    let session_slot = Arc::new(Mutex::new(Slot::<session::Session>::Empty));
    let install_session = Arc::clone(&session_slot);
    let finish_session = move || -> Result<(), &'static str> {
        Slot::finish(&session_slot, "profile shutdown failed", |session| {
            session.finish()
        })
    };
    let post_session = finish_session.clone();
    // Associations can arrive before the first GPUI window exists. Coalesce
    // the wakeup without dropping paths or sharing a window's playback state.
    let waiting = Rc::new(RefCell::new(Vec::new()));
    let pending = waiting.clone();
    let (notify, incoming) = async_channel::bounded(1);
    application.on_open_urls(move |urls| {
        if filter.get() && !urls.is_empty() {
            pending.borrow_mut().extend(urls);
            let _ = notify.try_send(());
        }
    });
    let run = {
        let opening = Rc::clone(&launched);
        let connect = move |cx: &mut App,
                            mut session: session::Session,
                            source_root: super::sources::SourceRoot| {
            let mode = session.scope().mode;
            let associations = session.associations();
            let repair = session.scope().repair.clone();
            accepting.set(associations);
            let profile = session.client();
            let selected_portable = session
                .scope()
                .persistent
                .as_ref()
                .filter(|selection| selection.action == startup::ProfileAction::Window)
                .map(|selection| selection.portable);
            #[cfg(feature = "devtools")]
            let fixture_session = session
                .scope()
                .fixture
                .as_ref()
                .filter(|f| f.action == startup::Operation::Window)
                .and_then(|f| f.expected)
                .zip(profile.as_ref())
                .filter(|(expected, client)| *expected == client.profile_id())
                .map(|(id, client)| (id, client.session_id()));
            let preferences = session.saved_preferences();
            let playback = session.playback();
            let edits = session
                .editable_revision()
                .map(|rev| preferences::Writes::new(rev, preferences.clone()));
            let history = profile
                .clone()
                .filter(|_| session.resume_playback())
                .map(|client| Rc::new(RefCell::new(History::new(client))));
            let layout = session.take_layout();
            let controls = session.take_controls();
            let plugin_trust = session.take_plugin_trust();
            let warning = match mode {
                startup::Mode::Normal if profile.is_none() => {
                    Some("资料无法打开，本次不能保存播放进度和窗口布局")
                }
                startup::Mode::Normal if layout.is_none() => {
                    Some("偏好或窗口布局无法读取，本次保留原文件")
                }
                startup::Mode::Normal
                    if layout.as_ref().is_some_and(|state| state.invalid_layout) =>
                {
                    Some("窗口位置恢复失败，已使用默认位置。本次不保存窗口布局，原文件已保留")
                }
                startup::Mode::Normal if controls.is_none() => {
                    Some("无法读取播放设备和手势，已保留原文件。本次修改只用于当前窗口。")
                }
                _ => None,
            };
            let startup = session.startup.take();
            let forwarded = session.forwarded.take();
            if let Err(error) = Slot::install(&install_session, session) {
                launched.set(Err(error));
                cx.quit();
                return;
            }
            cx.set_global(source_root);
            if let Some(controls) = controls {
                cx.set_global(controls);
            }
            cx.set_global(layout.unwrap_or_default());
            // V01: Keep PdfEngine empty at startup with zero worker discovery
            // or process launch. Discovery runs lazily only when a verified PDF
            // viewer plugin opens an authorized PDF document.
            cx.set_global(platform::pdf::PdfEngine::default());
            super::feed::MediaTargets::install(mode, cx);
            let plugin_center = (mode == startup::Mode::Normal).then(|| {
                cx.new(|_| {
                    PluginCenter::with_trust(iris_plugin_host::ProfileMode::Normal, plugin_trust)
                })
            });
            cx.set_global(Windows {
                startup,
                preferences,
                playback,
                edits,
                profile,
                selected_portable,
                repair,
                #[cfg(feature = "devtools")]
                fixture_session,
                history,
                plugin_center,
                ..Windows::default()
            });
            cx.on_window_closed(Windows::closed).detach();
            // Settings and notes have windows without a player that could quit.
            cx.observe_keystrokes(|event, window, cx| {
                let stroke = &event.keystroke;
                let recording_shortcut = window
                    .window_handle()
                    .downcast::<SettingsWindow>()
                    .and_then(|handle| handle.read(cx).ok())
                    .is_some_and(SettingsWindow::is_recording_shortcut);
                if stroke.key == "q"
                    && stroke.modifiers == gpui::Modifiers::secondary_key(cx)
                    && !recording_shortcut
                    && window.window_handle().downcast::<Desktop>().is_none()
                {
                    cx.defer(Windows::quit_any);
                }
            })
            .detach();
            let cleanup = Rc::clone(&launched);
            cx.on_app_quit(move |cx| {
                // Native quit can arrive during the debounced resize, without
                // passing through request_close. Preserve the active window
                // while its handle is still available. An explicit quit has
                // already frozen its initiating window.
                if !cx.global::<Windows>().quitting
                    && let Some(handle) = cx.active_window().and_then(|h| h.downcast::<Desktop>())
                {
                    let _ =
                        handle.update(cx, |view, window, cx| view.capture_placement(window, cx));
                }
                cx.global_mut::<LayoutState>().freeze();
                cx.global_mut::<super::feed::MediaTargets>().quit();
                cx.set_global(platform::pdf::PdfEngine::default());
                let windows = cx.global_mut::<Windows>();
                windows.quitting = true;
                let settings = windows.settings.take();
                let failed = windows.cleanup_failed;
                let history = windows.history.take();
                windows.edits = None;
                let plugins = windows.plugin_center.take();
                let owners = std::mem::take(&mut windows.owners);
                if let Some(settings) = settings {
                    let _ = settings.handle.update(cx, |view, window, cx| {
                        view.forget_appearance(window, cx);
                        window.remove_window();
                    });
                }
                let tasks: Vec<_> = owners
                    .into_values()
                    .filter_map(|owner| owner.update(cx, Desktop::shutdown))
                    .collect();
                // A closing player can still leave text behind for the notes.
                let notes = Windows::finish_notes(cx);
                cx.global_mut::<Windows>().profile = None;
                let executor = cx.background_executor().clone();
                let runner =
                    plugins.map(|center| center.update(cx, |center, _| center.take_runner()));
                let stopped = runner.map(|runner| {
                    let installed = Slot::install(&install_plugin, runner)
                        .map_err(|_| "plugin shutdown failed");
                    let finish_plugin = finish_plugin.clone();
                    executor.spawn(async move {
                        installed?;
                        finish_plugin()
                    })
                });
                let finish_session = finish_session.clone();
                let cleanup = Rc::clone(&cleanup);
                let quit_progress = Rc::clone(&quit_progress);
                // GPUI may drop this future at its native quit deadline. Leave
                // the outstanding phase visible and preserve any earlier failure.
                let prior = cleanup.replace(Err("window shutdown interrupted"));
                quit_progress.set(QuitProgress {
                    phase: QuitPhase::Windows,
                    prior,
                    windows: Err("window shutdown interrupted"),
                    #[cfg(feature = "devtools")]
                    announced: false,
                });
                async move {
                    let released = join_all(tasks).await.into_iter().all(|r| r.is_ok());
                    let stored = match notes {
                        Some(notes) => notes.await,
                        None => true,
                    };
                    // Final checkpoints retain their authorization until the
                    // last window's progress and playback tasks have finished.
                    drop(history);
                    let windows = if failed || !released {
                        Err("window shutdown failed")
                    } else if !stored {
                        Err("notes were not stored")
                    } else {
                        Ok(())
                    };
                    let mut state = quit_progress.get();
                    state.phase = QuitPhase::Background;
                    state.windows = windows;
                    quit_progress.set(state);
                    let mut status = windows;
                    if let Some(task) = stopped {
                        cleanup.set(status.and(Err("plugin shutdown interrupted")));
                        status = status.and(task.await);
                    }
                    cleanup.set(status.and(Err("profile shutdown interrupted")));
                    // Always drain the profile, even when a previous join failed.
                    let cleaned = executor.spawn(async move { finish_session() }).await;
                    let closed = status.and(cleaned);
                    cleanup.set(closed.and(prior));
                    let mut done = quit_progress.get();
                    done.phase = QuitPhase::Finished;
                    #[cfg(feature = "devtools")]
                    if closed.is_ok() && prior.is_ok() && probe.is_some() && !done.announced {
                        println!("iris-probe: shutdown finished");
                        done.announced = true;
                    }
                    quit_progress.set(done);
                }
            })
            .detach();
            let options = window_placement::initial(mode, cx);
            Windows::open(cx, options, mode, None, move |root, window, cx| {
                launched.set(Ok(()));
                #[cfg(feature = "devtools")]
                let has_initial_media = !batch.items().is_empty();
                if !batch.items().is_empty() {
                    #[cfg(feature = "devtools")]
                    let trial = probe.zip(batch.playback().map(PathBuf::from));
                    #[cfg(feature = "devtools")]
                    Desktop::probe_capture(root, window, cx);
                    root.update(cx, |view, cx| {
                        #[cfg(feature = "devtools")]
                        if trial.is_some() && platform::simulate("software") {
                            view.video.disable_surface(window);
                        }
                        view.accept_inputs(batch, window, cx)
                    });
                    #[cfg(feature = "devtools")]
                    if let Some((start, input)) = trial {
                        if platform::simulate("two-windows") {
                            probe::start(root, window, cx, input);
                        } else {
                            start(root, window, cx, input);
                        }
                    }
                }
                if let Some(warning) = warning {
                    root.update(cx, |view, cx| {
                        view.message.get_or_insert(warning);
                        cx.notify();
                    });
                }
                #[cfg(feature = "devtools")]
                schedule_dev_snapshot(root, window, has_initial_media, cx);
                if let Some(inbox) = forwarded {
                    cx.spawn(async move |cx| {
                        while let Ok(open) = inbox.recv().await {
                            if let Some(open) = open.verified().await {
                                cx.update(|cx| Windows::open_forwarded(cx, open));
                            }
                        }
                    })
                    .detach();
                }
                if associations {
                    cx.spawn(async move |cx| {
                        while incoming.recv().await.is_ok() {
                            let urls = waiting.take();
                            cx.update(|cx| Windows::open_urls(cx, urls));
                        }
                    })
                    .detach();
                }
            });
        };
        move |cx: &mut App| launch.open(cx, opening, connect)
    };
    application.with_quit_mode(QuitMode::Explicit).run(run);
    complete_shutdown(
        &outcome,
        &progress,
        post_plugin,
        post_session,
        #[cfg(feature = "devtools")]
        || {
            if probe.is_some() {
                println!("iris-probe: shutdown finished");
            }
        },
    )
}

pub(super) fn select_preferred_window_id(
    active: Option<WindowId>,
    last_active: Option<WindowId>,
    candidates: &[(WindowId, bool)],
) -> Option<WindowId> {
    if let Some(active) = active
        && candidates.iter().any(|&(id, _)| id == active)
    {
        return Some(active);
    }
    if let Some(last) = last_active
        && candidates.iter().any(|&(id, ready)| id == last && ready)
    {
        return Some(last);
    }
    if let Some(&(id, _)) = candidates.iter().find(|&&(_, ready)| ready) {
        return Some(id);
    }
    if let Some(last) = last_active
        && candidates.iter().any(|&(id, _)| id == last)
    {
        return Some(last);
    }
    candidates.first().map(|&(id, _)| id)
}

impl Windows {
    // Window mode belongs to the destination. A private peer opened by a
    // normal process cannot inherit any of that process's profile services.
    fn normal(&self, mode: startup::Mode) -> Option<&Self> {
        (mode == startup::Mode::Normal && !self.quitting).then_some(self)
    }

    pub(super) fn preferred_desktop(
        cx: &App,
        eligible: impl Fn(&Desktop) -> bool,
    ) -> Option<WindowHandle<Desktop>> {
        let handles: Vec<_> = cx
            .windows()
            .into_iter()
            .filter_map(|handle| handle.downcast::<Desktop>())
            .collect();
        let mut candidates = Vec::with_capacity(handles.len());
        for &handle in &handles {
            if let Ok(view) = handle.read(cx)
                && eligible(view)
            {
                let ready = !view.choosing && !view.modal_open();
                candidates.push((handle.window_id(), ready));
            }
        }
        let active = cx.active_window().map(|h| h.window_id());
        let last_active = cx.try_global::<Self>().and_then(|w| w.last_active_normal);
        let chosen = select_preferred_window_id(active, last_active, &candidates)?;
        handles.into_iter().find(|h| h.window_id() == chosen)
    }

    fn open_forwarded(cx: &mut App, open: startup::forward::Open) {
        let (quitting, single_window, has_normal) = {
            let windows = cx.global::<Self>();
            let has_normal = windows.owners.values().any(|owner| {
                let view = owner.read(cx);
                view.mode == startup::Mode::Normal && view.player.phase() != Phase::Closed
            });
            (
                windows.quitting,
                windows.preferences.single_window,
                has_normal,
            )
        };
        if quitting || !has_normal {
            return;
        }
        if single_window {
            let target = Self::preferred_desktop(cx, |view| {
                view.mode == startup::Mode::Normal
                    && view.reference.is_none()
                    && view.player.phase() != Phase::Closed
            });
            if let Some(target) = target {
                let _ = target.update(cx, |view, window, cx| {
                    if open.deliver(view.profile.clone(), |batch| {
                        view.accept_inputs(batch, window, cx)
                    }) {
                        settings_bridge::raise_window(window);
                    }
                });
                return;
            }
        }
        // Do not replace a playing queue or guess a destination from focus.
        // The new regular window receives one pre-checked local batch.
        let mode = startup::Mode::Normal;
        let options = window_placement::initial(mode, cx);
        Self::open(cx, options, mode, None, move |root, window, cx| {
            root.update(cx, |view, cx| {
                if !open.deliver(view.profile.clone(), |batch| {
                    view.accept_inputs(batch, window, cx)
                }) {
                    view.request_close(window, cx);
                }
            });
        });
    }

    fn open_urls(cx: &mut App, urls: Vec<String>) {
        if cx.global::<Self>().quitting || urls.is_empty() {
            return;
        }
        // Only an untargeted OS open may select a window here. As soon as
        // preparation begins the window and its input revision own the work.
        let target = Self::preferred_desktop(cx, |view| {
            view.mode.accepts_associations()
                && view.reference.is_none()
                && view.player.phase() != Phase::Closed
        });
        if let Some(target) = target {
            let _ = target.update(cx, |view, window, cx| {
                view.prepare_inputs(startup::Selection::Urls(urls), window, cx);
            });
        }
    }

    fn open(
        cx: &mut App,
        options: WindowOptions,
        mode: startup::Mode,
        origin: Option<WeakEntity<Desktop>>,
        initialize: impl FnOnce(&Entity<Desktop>, &mut Window, &mut App) + 'static,
    ) {
        let windows = cx.global_mut::<Self>();
        if windows.quitting {
            return;
        }
        windows.opening += 1;
        let task = cx.open_window(options, move |window, cx| {
            let history = Self::ensure_history(mode, cx);
            let (profile, plugin_center, preferences) = match cx.global::<Self>().normal(mode) {
                Some(n) => (
                    n.profile.clone(),
                    n.plugin_center.clone(),
                    n.preferences.clone(),
                ),
                None => (None, None, Preferences::default()),
            };
            let plugin_center =
                plugin_center.unwrap_or_else(|| cx.new(|_| PluginCenter::new(mode)));
            let root = cx.new(|cx| {
                Desktop::new(
                    mode,
                    preferences,
                    profile,
                    history,
                    plugin_center,
                    window,
                    cx,
                )
            });
            let win_id = window.window_handle().window_id();
            let windows = cx.global_mut::<Self>();
            windows.owners.insert(win_id, root.clone());
            if mode == startup::Mode::Normal {
                windows.last_active_normal = Some(win_id);
            }
            if !windows.quitting {
                initialize(&root, window, cx);
                Self::refresh_settings_metadata(mode, cx);
            }
            root
        });
        cx.spawn(async move |cx| {
            let result = task.await;
            cx.update(|cx| {
                cx.global_mut::<Self>().opening -= 1;
                if origin.is_none()
                    && let Ok(handle) = &result
                {
                    Self::window_ready(*handle, cx);
                }
                match result {
                    Ok(handle) if cx.global::<Self>().quitting => {
                        let _ = handle.update(cx, Desktop::request_close);
                    }
                    Ok(handle) => {
                        let _ = handle.update(cx, |_, window, _| {
                            settings_bridge::raise_window(window);
                        });
                        if origin.is_none() {
                            cx.activate(true);
                        }
                        Self::refocus_notes(cx);
                    }
                    Err(_) => {
                        if let Some(origin) = origin {
                            let _ = origin.update(cx, |view, cx| {
                                if view.player.phase() != Phase::Closed {
                                    view.message = Some("新建窗口失败");
                                    cx.notify();
                                }
                            });
                        }
                    }
                }
                Self::quit_if_idle(cx);
            });
        })
        .detach();
    }

    pub(super) fn ensure_history(
        mode: startup::Mode,
        cx: &mut App,
    ) -> Option<Rc<RefCell<History>>> {
        let windows = cx.global_mut::<Self>();
        if mode != startup::Mode::Normal || windows.quitting || !windows.preferences.resume_playback
        {
            return None;
        }
        if windows.history.is_none()
            && let Some(client) = windows.profile.clone()
        {
            windows.history = Some(Rc::new(RefCell::new(History::new(client))));
        }
        windows.history.clone()
    }

    fn sync_settings_for(
        mode: startup::Mode,
        owner: Option<WeakEntity<Desktop>>,
        notice: Option<SharedString>,
        cx: &mut App,
    ) {
        let Some((handle, resolved_owner)) = ({
            let windows = cx.global::<Self>();
            windows.settings.as_ref().and_then(|host| {
                let matches = host.mode == mode
                    && (mode == startup::Mode::Normal
                        || owner
                            .as_ref()
                            .is_some_and(|w| w.entity_id() == host.owner.entity_id()));
                matches.then(|| (host.handle, owner.unwrap_or_else(|| host.owner.clone())))
            })
        }) else {
            return;
        };
        let state = Self::build_settings_state(mode, Some(&resolved_owner), notice, cx);
        let title = if state.resolved_english {
            "Settings"
        } else {
            "设置"
        };
        let _ = handle.update(cx, |view, window, cx| {
            window.set_window_title(title);
            view.sync(state, window, cx);
        });
    }

    fn close_settings_handle(handle: WindowHandle<SettingsWindow>, cx: &mut App) {
        let _ = handle.update(cx, |view, window, cx| {
            view.forget_appearance(window, cx);
            window.remove_window();
        });
    }

    fn open_settings_window(mode: startup::Mode, owner: WeakEntity<Desktop>, cx: &mut App) {
        let existing = {
            let windows = cx.global_mut::<Self>();
            if windows.quitting || windows.settings_opening {
                return;
            }
            match windows.settings.as_ref() {
                Some(host)
                    if host.mode == mode
                        && (mode == startup::Mode::Normal
                            || host.owner.entity_id() == owner.entity_id()) =>
                {
                    Some(Ok(host.handle))
                }
                Some(_) => Some(Err(windows.settings.take())),
                None => None,
            }
        };
        match existing {
            Some(Ok(handle)) => {
                Self::refresh_settings_metadata(mode, cx);
                Self::sync_settings_for(mode, Some(owner), None, cx);
                let _ = handle.update(cx, |_, window, _| settings_bridge::raise_window(window));
                return;
            }
            Some(Err(Some(stale))) => Self::close_settings_handle(stale.handle, cx),
            Some(Err(None)) | None => {}
        }

        Self::refresh_settings_metadata(mode, cx);
        let initial = Self::build_settings_state(mode, Some(&owner), None, cx);
        let mut options = platform::options(cx);
        options.window_bounds = Some(WindowBounds::centered(None, size(px(880.), px(660.)), cx));
        options.window_min_size = Some(size(px(680.), px(480.)));
        if let Some(titlebar) = options.titlebar.as_mut() {
            let title = if initial.resolved_english {
                "Settings"
            } else {
                "设置"
            };
            titlebar.title = Some(title.into());
        }

        let cmd_owner = owner.clone();
        let actions = SettingsActions {
            on_command: Box::new(move |command, window, cx| {
                Self::handle_settings_command(mode, cmd_owner.clone(), command, window, cx);
            }),
        };

        cx.global_mut::<Self>().settings_opening = true;
        let task = cx.open_window(options, move |window, cx| {
            let root = cx.new(|cx| SettingsWindow::new(initial, actions, window, cx));
            let weak = root.downgrade();
            window.on_window_should_close(cx, move |window, cx| {
                let _ = weak.update(cx, |view, cx| view.forget_appearance(window, cx));
                true
            });
            root
        });
        cx.spawn(async move |cx| {
            let result = task.await;
            cx.update(|cx| {
                let windows = cx.global_mut::<Self>();
                windows.settings_opening = false;
                match result {
                    Ok(handle) if windows.quitting || windows.owners.is_empty() => {
                        Self::close_settings_handle(handle, cx);
                    }
                    Ok(handle) => {
                        windows.settings = Some(SettingsHost {
                            handle,
                            mode,
                            owner,
                        });
                        let _ = handle.update(cx, |_, window, _| {
                            settings_bridge::raise_window(window);
                        });
                    }
                    Err(_) => {}
                }
            });
        })
        .detach();
    }

    fn open_feedback(mode: startup::Mode, owner: WeakEntity<Desktop>, cx: &mut App) {
        if cx.global::<Self>().quitting {
            return;
        }
        let Some(target) = settings_bridge::find_target_window(mode, &owner, cx) else {
            return;
        };
        let _ = target.update(cx, |view, window, cx| {
            settings_bridge::raise_window(window);
            view.begin_help(window, cx);
        });
    }

    fn closed(cx: &mut App, id: WindowId) {
        {
            let windows = cx.global_mut::<Self>();
            if windows.last_active_normal == Some(id) {
                windows.last_active_normal = None;
            }
            if windows
                .settings
                .as_ref()
                .is_some_and(|host| host.handle.window_id() == id)
            {
                windows.settings = None;
                return;
            }
        }
        if Self::notes_closed(id, cx) {
            Self::quit_if_idle(cx);
            return;
        }
        let Some(owner) = cx.global::<Self>().owners.get(&id).cloned() else {
            return;
        };
        let shutdown = owner.update(cx, Desktop::shutdown);
        cx.spawn(async move |cx| {
            let failed = match shutdown {
                Some(work) => work.await.is_err(),
                None => false,
            };
            cx.update(|cx| {
                let windows = cx.global_mut::<Self>();
                windows.cleanup_failed |= failed;
                windows.owners.remove(&id);
                Self::quit_if_idle(cx);
            });
        })
        .detach();
    }

    fn idle(&self) -> bool {
        self.opening == 0 && self.owners.is_empty()
    }

    fn quit_if_idle(cx: &mut App) {
        if cx.global::<Self>().idle() && !Self::leave_notes(cx, Self::finish_if_idle) {
            Self::finish_if_idle(cx);
        }
    }

    fn finish_if_idle(cx: &mut App) {
        // A window may have opened while the notes were being stored.
        if cx.global::<Self>().idle() {
            if let Some(settings) = cx.global_mut::<Self>().settings.take() {
                Self::close_settings_handle(settings.handle, cx);
            }
            cx.quit();
        }
    }
}

impl Desktop {
    fn shutdown(&mut self, cx: &mut Context<Self>) -> Option<super::Shutdown> {
        self.stop(cx);
        self.history = None;
        self.profile = None;
        self.retiring.clone()
    }

    pub(super) fn record_normal_activation(&self, window: &Window, cx: &mut App) {
        if self.mode == startup::Mode::Normal
            && self.reference.is_none()
            && self.player.phase() != Phase::Closed
            && cx.has_global::<Windows>()
        {
            cx.global_mut::<Windows>().last_active_normal =
                Some(window.window_handle().window_id());
        }
    }

    pub(in crate::ui) fn open_settings(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if self.player.phase() == Phase::Closed {
            return;
        }
        self.cancel_speed(cx);
        self.cancel_preview(cx);
        self.preset_menu_open = false;
        let mode = self.mode;
        let owner = cx.weak_entity();
        cx.defer(move |cx| Windows::open_settings_window(mode, owner, cx));
    }

    pub(super) fn new_window(&mut self, window: &Window, cx: &mut Context<Self>) {
        self.open_peer(self.mode, window, cx, |_, _, _| {});
    }

    pub(super) fn can_open_private(&self) -> bool {
        self.mode.allows_peer(startup::Mode::Private)
            && self.player.phase() != Phase::Closed
            && !self.choosing
    }

    pub(super) fn new_private_window(&mut self, window: &Window, cx: &mut Context<Self>) -> bool {
        self.can_open_private() && self.open_peer(startup::Mode::Private, window, cx, |_, _, _| {})
    }

    fn open_peer(
        &mut self,
        destination: startup::Mode,
        window: &Window,
        cx: &mut Context<Self>,
        initialize: impl FnOnce(&Entity<Desktop>, &mut Window, &mut App) + 'static,
    ) -> bool {
        if !self.mode.allows_peer(destination)
            || self.player.phase() == Phase::Closed
            || self.modal_open()
            || self.choosing
        {
            return false;
        }
        let id = window.window_handle().window_id();
        let windows = cx.global::<Windows>();
        if windows.quitting
            || windows
                .owners
                .get(&id)
                .is_none_or(|view| view.entity_id() != cx.entity_id())
        {
            return false;
        }
        // No media, queue, open request or saved window placement is carried
        // into the new private window. Its own inputs start out empty.
        let options = if destination == startup::Mode::Private {
            window_placement::initial(destination, cx)
        } else {
            window_placement::peer(window, cx)
        };
        self.cancel_speed(cx);
        self.cancel_preview(cx);
        let origin = cx.weak_entity();
        Windows::open(cx, options, destination, Some(origin), initialize);
        true
    }

    pub(super) fn request_quit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let handle = window.window_handle().downcast::<Self>();
        let waits = Windows::leave_notes(cx, move |cx| {
            let gone = handle.is_none_or(|handle| handle.update(cx, Self::quit).is_err());
            if gone {
                Windows::quit_any(cx);
            }
        });
        if !waits {
            self.quit(window, cx);
        }
    }

    fn quit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let windows = cx.global_mut::<Windows>();
        if windows.quitting {
            return;
        }
        windows.quitting = true;
        self.capture_placement(window, cx);
        cx.global_mut::<LayoutState>().freeze();
        cx.global_mut::<super::feed::MediaTargets>().quit();
        self.request_close(window, cx);
        for handle in cx.windows() {
            if handle != window.window_handle()
                && let Some(other) = handle.downcast::<Self>()
            {
                let _ = other.update(cx, Self::request_close);
            }
        }
    }
}

/// Send one pointer step the way the platform does, without the real pointer.
#[cfg(feature = "devtools")]
fn send_pointer(
    step: &str,
    held: &mut Option<gpui::MouseButton>,
    window: &mut Window,
    cx: &mut App,
) {
    let modifiers = gpui::Modifiers::default();
    let position = window.mouse_position();
    let button = gpui::MouseButton::Left;
    let event = match step {
        "down" => {
            *held = Some(button);
            gpui::PlatformInput::MouseDown(gpui::MouseDownEvent {
                button,
                position,
                modifiers,
                click_count: 1,
                first_mouse: false,
            })
        }
        "up" => {
            *held = None;
            gpui::PlatformInput::MouseUp(gpui::MouseUpEvent {
                button,
                position,
                modifiers,
                click_count: 1,
            })
        }
        "exit" => gpui::PlatformInput::MouseExited(gpui::MouseExitEvent {
            position,
            pressed_button: *held,
            modifiers,
        }),
        _ => {
            let Some((Ok(x), Ok(y))) = step
                .split_once(',')
                .map(|(x, y)| (x.parse::<f32>(), y.parse::<f32>()))
            else {
                return;
            };
            let y = if y < 0. {
                f32::from(window.viewport_size().height) + y
            } else {
                y
            };
            gpui::PlatformInput::MouseMove(gpui::MouseMoveEvent {
                position: gpui::point(px(x), px(y)),
                pressed_button: *held,
                modifiers,
            })
        }
    };
    window.dispatch_event(event, cx);
}

#[cfg(feature = "devtools")]
fn env_lower(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|v| v.trim().to_ascii_lowercase())
        .filter(|v| !v.is_empty())
}

#[cfg(feature = "devtools")]
fn env_flag(name: &str) -> bool {
    std::env::var(name).is_ok_and(|v| v.trim() == "1")
}

#[cfg(feature = "devtools")]
fn apply_snapshot_env_overrides(prefs: &mut Preferences) -> bool {
    let mut changed = false;
    let mut set_str = |dst: &mut String, val: Option<String>| {
        if let Some(v) = val {
            *dst = v;
            changed = true;
        }
    };
    let theme = env_lower("IRIS_DEV_SNAPSHOT_THEME").and_then(|v| match v.as_str() {
        "0" | "graphite" => Some("graphite"),
        "1" | "oled" => Some("oled"),
        "2" | "studio" | "warm-film" => Some("studio"),
        "3" | "glacier" => Some("glacier"),
        "4" | "daylight" | "light" => Some("daylight"),
        "5" | "paper" | "warm-paper" => Some("paper"),
        _ => None,
    });
    set_str(&mut prefs.theme, theme.map(str::to_owned));
    set_str(
        &mut prefs.language,
        (env_lower("IRIS_DEV_SNAPSHOT_LANG").as_deref() == Some("en")).then(|| "en".into()),
    );
    for (var, dst, allowed) in [
        (
            "IRIS_DEV_SNAPSHOT_DOCK",
            &mut prefs.dock_style,
            &["docked", "floating"][..],
        ),
        (
            "IRIS_DEV_SNAPSHOT_TIMELINE",
            &mut prefs.timeline_visibility,
            &["always", "hover", "hidden"],
        ),
        (
            "IRIS_DEV_SNAPSHOT_SIDEBAR",
            &mut prefs.sidebar_side,
            &["left", "right"],
        ),
        (
            "IRIS_DEV_SNAPSHOT_OSD",
            &mut prefs.osd_position,
            &["top_center", "top_left", "top_right", "bottom_center"],
        ),
        (
            "IRIS_DEV_SNAPSHOT_CLOCK",
            &mut prefs.fullscreen_clock,
            &["hm", "hms"],
        ),
    ] {
        set_str(
            dst,
            env_lower(var).filter(|v| allowed.contains(&v.as_str())),
        );
    }
    if env_flag("IRIS_DEV_SNAPSHOT_FINE_TOOLS") {
        prefs.fine_tools = true;
        changed = true;
    }
    changed
}

#[cfg(feature = "devtools")]
fn schedule_dev_snapshot(
    root: &Entity<Desktop>,
    window: &mut Window,
    has_media: bool,
    cx: &mut App,
) {
    use super::settings::{Category, SnapshotConfig, Subpage};
    let Some(path) = std::env::var_os("IRIS_DEV_SNAPSHOT")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
    else {
        return;
    };
    let Some(handle) = window.window_handle().downcast::<Desktop>() else {
        return;
    };
    let settings_tab = env_lower("IRIS_DEV_SNAPSHOT_SETTINGS_TAB")
        .and_then(|v| match v.as_str() {
            "general" => Some(Category::General),
            "appearance" => Some(Category::Appearance),
            "playback" => Some(Category::Playback),
            "tracks" => Some(Category::Tracks),
            "shortcuts" => Some(Category::Shortcuts),
            "plugins" => Some(Category::Plugins),
            "about" => Some(Category::About),
            _ => None,
        })
        .unwrap_or_default();
    let settings_subpage =
        env_lower("IRIS_DEV_SNAPSHOT_SETTINGS_SUBPAGE").and_then(|v| match v.as_str() {
            "account" => Some(Subpage::Account),
            "files" => Some(Subpage::Files),
            "backup" => Some(Subpage::Backup),
            "history" => Some(Subpage::History),
            "presets" => Some(Subpage::Presets),
            "perms" | "plugin_perms" => Some(Subpage::PluginPerms),
            "add" | "plugin_add" => Some(Subpage::PluginAdd),
            _ => None,
        });
    let (photo_grid, photo_zoom, rotate_cw) = (
        env_flag("IRIS_DEV_SNAPSHOT_PHOTO_GRID"),
        env_flag("IRIS_DEV_SNAPSHOT_PHOTO_ZOOM"),
        env_flag("IRIS_DEV_SNAPSHOT_ROTATE_CW"),
    );
    let context_menu_kind = env_lower("IRIS_DEV_SNAPSHOT_CONTEXT_MENU")
        .filter(|v| matches!(v.as_str(), "stage" | "gallery"));
    let (settings_advanced, settings_jump, keep_open) = (
        env_flag("IRIS_DEV_SNAPSHOT_SETTINGS_ADVANCED"),
        env_flag("IRIS_DEV_SNAPSHOT_SETTINGS_JUMP"),
        env_flag("IRIS_DEV_SNAPSHOT_KEEP_OPEN"),
    );
    let settings_query = std::env::var("IRIS_DEV_SNAPSHOT_SETTINGS_QUERY")
        .ok()
        .filter(|v| !v.is_empty());
    let panel = env_lower("IRIS_DEV_SNAPSHOT_PANEL");
    let delay_ms: u64 = std::env::var("IRIS_DEV_SNAPSHOT_DELAY_MS")
        .ok()
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(if has_media { 900 } else { 400 });
    let pointer = std::env::var("IRIS_DEV_SNAPSHOT_POINTER").unwrap_or_default();
    let mut prefs = cx.global::<Windows>().preferences.clone();
    if apply_snapshot_env_overrides(&mut prefs) {
        cx.global_mut::<Windows>().preferences = prefs.clone();
        root.update(cx, |view, cx| {
            view.apply_preferences(&prefs, None, cx);
            cx.notify();
        });
    }
    cx.spawn(async move |cx| {
        let wait_ms = |ms: u64| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(ms))
        };
        wait_ms(delay_ms).await;
        let mut held = None;
        for step in pointer.split_whitespace() {
            let any = gpui::AnyWindowHandle::from(handle);
            cx.update(|cx| _ = any.update(cx, |_, w, cx| send_pointer(step, &mut held, w, cx)));
            wait_ms(if step == "rest" { 5000 } else { 60 }).await;
        }
        let mut settings_capture = None;
        if let Some(panel_kind) = panel.as_deref() {
            if panel_kind == "settings" {
                cx.update(|cx| _ = handle.update(cx, Desktop::open_settings));
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(4);
                while std::time::Instant::now() < deadline {
                    if let Some(sh) =
                        cx.update(|cx| cx.global::<Windows>().settings.as_ref().map(|s| s.handle))
                    {
                        let cfg = SnapshotConfig {
                            category: settings_tab,
                            subpage: settings_subpage.clone(),
                            advanced: settings_advanced,
                            query: settings_query.clone(),
                            jump_first: settings_jump,
                        };
                        cx.update(|cx| {
                            _ = sh.update(cx, |s, w, cx| s.configure_snapshot(cfg, w, cx))
                        });
                        settings_capture = Some(sh);
                        break;
                    }
                    wait_ms(25).await;
                }
            } else {
                cx.update(|cx| {
                    _ = handle.update(cx, |v, w, cx| match panel_kind {
                        "palette" => v.begin_palette(w, cx),
                        "help" => v.begin_help(w, cx),
                        "gallery" => v.toggle_directory(w, cx),
                        "more" => v.show_more(v.media.as_ref().map(|m| m.id()), w, cx),
                        "feedback" => v.begin_feedback(w, cx),
                        "plugins" => v.begin_plugins(w, cx),
                        "sources" => v.begin_sources(w, cx),
                        "feed" => v.begin_feed(w, cx),
                        "notes" => v.open_notes(w, cx),
                        "details" => v.begin_details(w, cx),
                        "study" => _ = v.begin_study(w, cx),
                        _ => {}
                    });
                });
            }
            wait_ms(220).await;
        }
        if photo_grid {
            cx.update(|cx| _ = handle.update(cx, |v, _, cx| v.set_photo_grid_open(true, cx)));
            wait_ms(200).await;
        }
        if photo_zoom {
            cx.update(|cx| _ = handle.update(cx, |v, _, cx| v.open_photo_zoom_menu(true, cx)));
            wait_ms(120).await;
        }
        if rotate_cw {
            let act = iris_app::Action::Video(iris_app::VideoAction::RotateClockwise);
            cx.update(|cx| _ = handle.update(cx, |v, _, cx| v.perform(act, cx)));
            wait_ms(220).await;
        }
        if let Some(menu_kind) = context_menu_kind.as_deref() {
            let pt = gpui::point(px(260.), px(160.));
            cx.update(|cx| {
                _ = handle.update(cx, |v, w, cx| match menu_kind {
                    "stage" => v.open_stage_menu(pt, w, cx),
                    "gallery" => {
                        if let Some((slot, _)) = v.gallery_row_info(0) {
                            v.open_gallery_file_menu(0, slot, pt, w, cx);
                        }
                    }
                    _ => {}
                });
            });
            wait_ms(140).await;
        }
        let capture = |w: &mut Window| {
            w.refresh();
            platform::capture_window_png(w, &path)
        };
        let started = cx.update(|cx| match settings_capture {
            Some(sh) => sh.update(cx, |_, w, _| capture(w)),
            None => handle.update(cx, |_, w, _| capture(w)),
        });
        let result = match started {
            Ok(Ok(rx)) => {
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(6);
                loop {
                    match rx.try_recv() {
                        Ok(outcome) => break outcome,
                        Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                            break Err("snapshot channel closed");
                        }
                        Err(std::sync::mpsc::TryRecvError::Empty)
                            if std::time::Instant::now() >= deadline =>
                        {
                            break Err("snapshot timed out");
                        }
                        Err(std::sync::mpsc::TryRecvError::Empty) => wait_ms(25).await,
                    }
                }
            }
            Ok(Err(err)) => Err(err),
            Err(_) => Err("snapshot window closed"),
        };
        match result {
            Ok(()) => println!("iris-snapshot: ok {}", path.display()),
            Err(err) => eprintln!("iris-snapshot: err {err}"),
        }
        if !keep_open {
            _ = cx.update(|cx| {
                if let Some(s) = cx.global_mut::<Windows>().settings.take() {
                    Windows::close_settings_handle(s.handle, cx);
                }
                handle.update(cx, Desktop::request_close)
            });
        }
    })
    .detach();
}

#[cfg(test)]
mod routing_tests {
    use super::select_preferred_window_id;
    use gpui::WindowId;

    #[test]
    fn preferred_window_routing_remembers_last_active_normal_when_auxiliary_window_has_focus() {
        let (bg, act, aux) = (WindowId::from(1), WindowId::from(2), WindowId::from(99));
        let both = [(bg, true), (act, true)];
        assert_eq!(
            select_preferred_window_id(Some(aux), Some(act), &both),
            Some(act)
        );
        assert_eq!(
            select_preferred_window_id(Some(bg), Some(act), &both),
            Some(bg)
        );
        assert_eq!(
            select_preferred_window_id(Some(aux), Some(act), &[(bg, true), (act, false)]),
            Some(bg)
        );
        assert_eq!(
            select_preferred_window_id(Some(aux), Some(act), &[(bg, false), (act, false)]),
            Some(act)
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run_complete(
        outcome: &Cell<Result<(), &'static str>>,
        progress: &Cell<QuitProgress>,
        plugin: impl FnOnce() -> Result<(), &'static str>,
        session: impl FnOnce() -> Result<(), &'static str>,
    ) -> (Result<(), &'static str>, usize) {
        #[cfg(feature = "devtools")]
        let announced = Cell::new(0usize);
        let result = complete_shutdown(
            outcome,
            progress,
            plugin,
            session,
            #[cfg(feature = "devtools")]
            || announced.set(announced.get() + 1),
        );
        #[cfg(feature = "devtools")]
        let count = announced.get();
        #[cfg(not(feature = "devtools"))]
        let count = 0;
        (result, count)
    }

    fn progress_cell(
        phase: QuitPhase,
        prior: Result<(), &'static str>,
        windows: Result<(), &'static str>,
        _announced: bool,
    ) -> Cell<QuitProgress> {
        Cell::new(QuitProgress {
            phase,
            prior,
            windows,
            #[cfg(feature = "devtools")]
            announced: _announced,
        })
    }

    #[test]
    fn slot_finish_runs_once_and_replays_exact_result() {
        let empty = Mutex::new(Slot::<u8>::Empty);
        assert_eq!(Slot::finish(&empty, "poisoned", |_| Err("unused")), Ok(()));

        let ok = Mutex::new(Slot::Empty);
        Slot::install(&ok, 7u8).unwrap();
        let mut calls = 0;
        assert_eq!(
            Slot::finish(&ok, "poisoned", |v| {
                calls += 1;
                assert_eq!(v, 7);
                Ok(())
            }),
            Ok(())
        );
        assert_eq!(
            Slot::finish(&ok, "poisoned", |_| {
                calls += 1;
                Err("second call")
            }),
            Ok(())
        );
        assert_eq!(calls, 1);

        let failed = Mutex::new(Slot::Empty);
        Slot::install(&failed, 9u8).unwrap();
        let err = Err("temporary profile cleanup failed");
        assert_eq!(Slot::finish(&failed, "poisoned", |_| err), err);
        assert_eq!(Slot::finish(&failed, "poisoned", |_| Ok(())), err);
    }

    #[test]
    fn background_interruption_completes_after_loop_exit_and_preserves_concrete_errors() {
        // GPUI dropped on_app_quit while waiting for profile/plugin teardown,
        // even though foreground window shutdown had already succeeded.
        let outcome = Cell::new(Err("profile shutdown interrupted"));
        let progress = progress_cell(QuitPhase::Background, Ok(()), Ok(()), false);
        let (plugin, session) = (Mutex::new(Slot::Active(())), Mutex::new(Slot::Active(())));
        let (result, announced) = run_complete(
            &outcome,
            &progress,
            || Slot::finish(&plugin, "plugin shutdown failed", |_| Ok(())),
            || Slot::finish(&session, "profile shutdown failed", |_| Ok(())),
        );
        assert_eq!(
            (result, outcome.get(), progress.get().phase),
            (Ok(()), Ok(()), QuitPhase::Finished)
        );
        assert_eq!(announced, usize::from(cfg!(feature = "devtools")));

        // If the background session finish actually failed after the timeout,
        // its concrete error is observed via the shared slot instead of Ok(()).
        let outcome = Cell::new(Err("profile shutdown interrupted"));
        let progress = progress_cell(QuitPhase::Background, Ok(()), Ok(()), false);
        let session = Mutex::new(Slot::Active(()));
        let _ = Slot::finish(&session, "profile shutdown failed", |_| {
            Err("temporary profile cleanup failed")
        });
        let (result, announced) = run_complete(
            &outcome,
            &progress,
            || Ok(()),
            || Slot::finish(&session, "profile shutdown failed", |_| Ok(())),
        );
        assert_eq!(result, Err("temporary profile cleanup failed"));
        assert_eq!((outcome.get(), announced), (result, 0));

        // A plugin failure still drains the session and preserves the plugin error.
        let outcome = Cell::new(Err("plugin shutdown interrupted"));
        let progress = progress_cell(QuitPhase::Background, Ok(()), Ok(()), false);
        let mut session_drained = false;
        let (result, announced) = run_complete(
            &outcome,
            &progress,
            || Err("plugin shutdown failed"),
            || {
                session_drained = true;
                Ok(())
            },
        );
        assert!(session_drained && result == Err("plugin shutdown failed") && announced == 0);
    }

    #[test]
    fn window_interruption_and_prior_launch_errors_stay_fatal_while_draining() {
        let win_err = Err("window shutdown interrupted");
        let outcome = Cell::new(win_err);
        let progress = progress_cell(QuitPhase::Windows, Ok(()), win_err, false);
        let mut drained = (false, false);
        let (result, announced) = run_complete(
            &outcome,
            &progress,
            || {
                drained.0 = true;
                Ok(())
            },
            || {
                drained.1 = true;
                Ok(())
            },
        );
        assert_eq!((drained, result, announced), ((true, true), win_err, 0));

        // Prior launch failure is preserved even when post-loop background cleanup succeeds.
        let outcome = Cell::new(Err("profile shutdown interrupted"));
        let progress = progress_cell(
            QuitPhase::Background,
            Err("could not create a window"),
            Ok(()),
            false,
        );
        let (result, announced) = run_complete(&outcome, &progress, || Ok(()), || Ok(()));
        assert_eq!((result, announced), (Err("could not create a window"), 0));

        // If on_app_quit already finished and announced, post-loop never double-announces.
        let outcome = Cell::new(Ok(()));
        let progress = progress_cell(QuitPhase::Finished, Ok(()), Ok(()), true);
        let (result, announced) = run_complete(&outcome, &progress, || Ok(()), || Ok(()));
        assert_eq!((result, announced), (Ok(()), 0));

        // If on_app_quit never ran, session is still drained and prior failure is kept.
        let outcome = Cell::new(Err("session installation failed"));
        let progress = Cell::new(QuitProgress::default());
        let mut session_drained = false;
        let (result, _) = run_complete(
            &outcome,
            &progress,
            || Ok(()),
            || {
                session_drained = true;
                Ok(())
            },
        );
        assert!(session_drained && result == Err("session installation failed"));
    }

    #[test]
    fn v01_startup_pdf_engine_starts_empty_without_discovering_worker() {
        let startup_engine = platform::pdf::PdfEngine::default();
        assert!(!startup_engine.available());
        assert!(startup_engine.window_token().is_none());
    }
}
