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
    editor: settings_bridge::ShortcutEditor,
}

#[derive(Default)]
struct Windows {
    opening: usize,
    preferences: Preferences,
    playback: Playback,
    edits: Option<preferences::Writes>,
    last_active_normal: Option<WindowId>,
    quitting: bool,
    forward_stop: Option<iris_base::rt::CancelToken>,
    accepting_urls: Option<Rc<Cell<bool>>>,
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
    finish_prompt: impl FnOnce() -> Result<(), &'static str>,
    finish_plugin: impl FnOnce() -> Result<(), &'static str>,
    finish_session: impl FnOnce() -> Result<(), &'static str>,
    #[cfg(feature = "devtools")] announce: impl FnOnce(),
) -> Result<(), &'static str> {
    // Always drain prompt, plugin and session resources, even when on_app_quit
    // never ran, failed in an earlier phase, or hit GPUI's native quit deadline.
    let prompt = finish_prompt();
    let plugin = finish_plugin();
    let session = finish_session();
    let mut state = progress.get();
    match state.phase {
        QuitPhase::NotStarted | QuitPhase::Windows | QuitPhase::Finished => {
            outcome.get().and(prompt).and(plugin).and(session)
        }
        QuitPhase::Background => {
            // Foreground window teardown already completed; GPUI's quit
            // timeout only interrupted waiting for background cleanup.
            let closed = state.windows.and(prompt).and(plugin).and(session);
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
    let (launch, prompt_shutdown) = launch.split_shutdown();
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
            let forward_stop = session.forward_stop();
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
                forward_stop,
                accepting_urls: Some(Rc::clone(&accepting)),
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
                windows.begin_quit();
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
                        if probe::requested() {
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
        || prompt_shutdown.finish(),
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

pub(super) fn remember_active_normal(id: WindowId, cx: &mut App) {
    if cx.has_global::<Windows>() {
        cx.global_mut::<Windows>().last_active_normal = Some(id);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ForwardTarget {
    Reject,
    Existing(WindowId),
    NewWindow,
}

#[derive(Clone, Copy, Debug)]
struct ForwardCandidate {
    id: WindowId,
    normal: bool,
    accepts_associations: bool,
    reference: bool,
    open: bool,
    closing_for_notes: bool,
    ready: bool,
}

fn select_forwarded_target(
    quitting: bool,
    notes_quitting: bool,
    single_window: bool,
    candidates: &[ForwardCandidate],
) -> ForwardTarget {
    if quitting || notes_quitting {
        return ForwardTarget::Reject;
    }
    let has_normal = candidates
        .iter()
        .any(|c| c.normal && c.open && !c.closing_for_notes);
    if !has_normal {
        return ForwardTarget::Reject;
    }
    if single_window {
        if let Some(target) = candidates
            .iter()
            .find(|c| c.normal && !c.reference && c.open && !c.closing_for_notes && c.ready)
        {
            return ForwardTarget::Existing(target.id);
        }
        // In single-window mode, if a regular window exists but is blocked by a
        // modal or file picker, refuse rather than opening a surprise second window.
        let has_regular = candidates
            .iter()
            .any(|c| c.normal && !c.reference && c.open && !c.closing_for_notes);
        if has_regular {
            return ForwardTarget::Reject;
        }
    }
    ForwardTarget::NewWindow
}

fn select_url_target(
    quitting: bool,
    notes_quitting: bool,
    candidates: &[ForwardCandidate],
) -> Option<WindowId> {
    if quitting || notes_quitting {
        return None;
    }
    candidates
        .iter()
        .find(|c| {
            c.accepts_associations && !c.reference && c.open && !c.closing_for_notes && c.ready
        })
        .map(|c| c.id)
}

impl Windows {
    fn begin_quit(&mut self) {
        self.quitting = true;
        if let Some(stop) = &self.forward_stop {
            stop.cancel();
        }
        if let Some(accepting) = &self.accepting_urls {
            accepting.set(false);
        }
    }

    // Window mode belongs to the destination. A private peer opened by a
    // normal process cannot inherit any of that process's profile services.
    fn normal(&self, mode: startup::Mode) -> Option<&Self> {
        (mode == startup::Mode::Normal && !self.quitting).then_some(self)
    }

    fn desktop_candidates(cx: &App) -> (Vec<WindowHandle<Desktop>>, Vec<ForwardCandidate>) {
        let windows = cx.global::<Self>();
        let mut handles = Vec::new();
        let mut candidates = Vec::new();
        for handle in cx
            .active_window()
            .into_iter()
            .chain(cx.windows())
            .filter_map(|handle| handle.downcast::<Desktop>())
        {
            let id = handle.window_id();
            if handles
                .iter()
                .any(|existing: &WindowHandle<Desktop>| existing.window_id() == id)
            {
                continue;
            }
            if let Ok(view) = handle.read(cx) {
                handles.push(handle);
                candidates.push(ForwardCandidate {
                    id,
                    normal: view.mode == startup::Mode::Normal,
                    accepts_associations: view.mode.accepts_associations(),
                    reference: view.reference.is_some(),
                    open: view.player.phase() != Phase::Closed,
                    closing_for_notes: windows.notes_closing_window(id),
                    ready: !view.modal_open() && !view.choosing,
                });
            }
        }
        (handles, candidates)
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
        let (handles, candidates) = Self::desktop_candidates(cx);
        let decision = {
            let windows = cx.global::<Self>();
            select_forwarded_target(
                windows.quitting,
                windows.notes_quitting(),
                windows.preferences.single_window,
                &candidates,
            )
        };
        match decision {
            ForwardTarget::Reject => {}
            ForwardTarget::Existing(id) => {
                if let Some(target) = handles.into_iter().find(|h| h.window_id() == id) {
                    let _ = target.update(cx, |view, window, cx| {
                        if open.deliver(view.profile.clone(), |batch| {
                            view.accept_inputs(batch, window, cx)
                        }) {
                            #[cfg(windows)]
                            platform::request_foreground(window);
                            #[cfg(not(windows))]
                            window.activate_window();
                        }
                    });
                }
            }
            ForwardTarget::NewWindow => {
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
        }
    }

    fn open_urls(cx: &mut App, urls: Vec<String>) {
        if urls.is_empty() {
            return;
        }
        let (handles, candidates) = Self::desktop_candidates(cx);
        let target_id = {
            let windows = cx.global::<Self>();
            select_url_target(windows.quitting, windows.notes_quitting(), &candidates)
        };
        // Only an untargeted OS open may select a window here. As soon as
        // preparation begins the window and its input revision own the work.
        if let Some(target) =
            target_id.and_then(|id| handles.into_iter().find(|h| h.window_id() == id))
        {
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
        if windows.quitting || windows.notes_quitting() {
            return;
        }
        windows.opening += 1;
        let initialized = Rc::new(Cell::new(false));
        let ran_init = Rc::clone(&initialized);
        let task = cx.open_window(options, move |window, cx| {
            let (profile, history, plugin_center, preferences) = {
                let windows = cx.global_mut::<Self>();
                if let Some(normal) = windows.normal(mode) {
                    if normal.preferences.resume_playback
                        && normal.history.is_none()
                        && let Some(client) = normal.profile.clone()
                    {
                        windows.history = Some(Rc::new(RefCell::new(History::new(client))));
                    }
                    let normal = windows.normal(mode).unwrap();
                    let profile = normal.profile.clone();
                    let history = normal
                        .preferences
                        .resume_playback
                        .then(|| normal.history.clone())
                        .flatten();
                    let plugin_center = normal.plugin_center.clone();
                    let preferences = normal.preferences.clone();
                    (profile, history, plugin_center, preferences)
                } else {
                    (None, None, None, Preferences::default())
                }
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
            let windows = cx.global_mut::<Self>();
            let win_id = window.window_handle().window_id();
            windows.owners.insert(win_id, root.clone());
            if mode == startup::Mode::Normal && windows.last_active_normal.is_none() {
                windows.last_active_normal = Some(win_id);
            }
            if !windows.quitting && !windows.notes_quitting() {
                ran_init.set(true);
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
                    && initialized.get()
                    && let Ok(handle) = &result
                {
                    Self::window_ready(*handle, cx);
                }
                match result {
                    Ok(handle)
                        if !initialized.get()
                            || cx.global::<Self>().quitting
                            || cx.global::<Self>().notes_quitting() =>
                    {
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
                // Profile-wide changes may originate in a peer, but this
                // settings window still displays its own window's counters.
                matches.then(|| (host.handle, host.owner.clone()))
            })
        }) else {
            return;
        };
        let state = Self::build_settings_state(mode, &resolved_owner, notice, cx);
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
        if settings_bridge::owner_window(mode, &owner, cx).is_none() {
            return;
        }
        let existing = {
            let windows = cx.global_mut::<Self>();
            if windows.quitting || windows.settings_opening {
                return;
            }
            if let Some(host) = windows.settings.as_ref() {
                let matches = host.mode == mode && host.owner.entity_id() == owner.entity_id();
                if matches {
                    Some(Ok(host.handle))
                } else {
                    windows.settings.take().map(Err)
                }
            } else {
                None
            }
        };
        match existing {
            Some(Ok(handle)) => {
                Self::refresh_settings_metadata(mode, cx);
                Self::sync_settings_for(mode, Some(owner), None, cx);
                let _ = handle.update(cx, |_, window, _| settings_bridge::raise_window(window));
                return;
            }
            Some(Err(stale)) => Self::close_settings_handle(stale.handle, cx),
            None => {}
        }

        Self::refresh_settings_metadata(mode, cx);
        let initial = Self::build_settings_state(mode, &owner, None, cx);
        let mut options = platform::options(cx);
        options.window_bounds = Some(WindowBounds::centered(None, size(px(880.), px(660.)), cx));
        options.window_min_size = Some(size(px(680.), px(480.)));
        if let Some(titlebar) = options.titlebar.as_mut() {
            titlebar.title = Some(
                if initial.resolved_english {
                    "Settings"
                } else {
                    "设置"
                }
                .into(),
            );
        }

        let cmd_owner = owner.clone();
        let actions = SettingsActions {
            on_command: Box::new(move |command, window, cx| {
                // A command can synchronously update the settings snapshot.
                // Release the emitting view before returning to it and reject
                // callbacks from a closed or replaced settings window.
                let id = window.window_handle().window_id();
                let owner = cmd_owner.clone();
                cx.defer(move |cx| {
                    Self::handle_settings_command(id, mode, owner, command, cx);
                });
            }),
        };

        let observed_owner = owner.clone();
        cx.global_mut::<Self>().settings_opening = true;
        let task = cx.open_window(options, move |window, cx| {
            let root = cx.new(|cx| {
                // Plugin approval happens back in the player. A settings
                // window left open must follow grants, restores and expiry.
                if mode == startup::Mode::Normal
                    && let Some(center) = cx.global::<Self>().plugin_center.clone()
                {
                    let id = window.window_handle().window_id();
                    cx.observe(&center, move |_, _, cx| {
                        let owner = observed_owner.clone();
                        cx.defer(move |cx| {
                            if settings_bridge::settings_target(id, mode, &owner, cx).is_some() {
                                Self::sync_settings_for(mode, Some(owner), None, cx);
                            }
                        });
                    })
                    .detach();
                }
                SettingsWindow::new(initial, actions, window, cx)
            });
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
                let live = settings_bridge::owner_window(mode, &owner, cx).is_some();
                let windows = cx.global_mut::<Self>();
                windows.settings_opening = false;
                match result {
                    Ok(handle) if windows.quitting || !live => {
                        Self::close_settings_handle(handle, cx);
                    }
                    Ok(handle) => {
                        windows.settings = Some(SettingsHost {
                            handle,
                            mode,
                            owner,
                            editor: Default::default(),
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
        if cx
            .global::<Self>()
            .settings
            .as_ref()
            .is_some_and(|host| host.owner.entity_id() == owner.entity_id())
            && let Some(host) = cx.global_mut::<Self>().settings.take()
        {
            Self::close_settings_handle(host.handle, cx);
        }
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
        if cx.global::<Self>().idle()
            && !Self::leave_notes(notes::LeaveTarget::Quit, cx, Self::finish_if_idle)
        {
            Self::finish_if_idle(cx);
        }
    }

    fn quit_now(handle: Option<WindowHandle<Desktop>>, cx: &mut App) {
        let target = handle
            .filter(|h| h.read(cx).is_ok())
            .or_else(|| Self::preferred_desktop(cx, |_| true));
        match target {
            Some(player) => _ = player.update(cx, Desktop::quit),
            None => Self::finish_if_idle(cx),
        }
    }

    fn finish_if_idle(cx: &mut App) {
        // A window may have opened while the notes were being stored.
        if cx.global::<Self>().idle() {
            cx.global_mut::<Self>().begin_quit();
            if let Some(settings) = cx.global_mut::<Self>().settings.take() {
                Self::close_settings_handle(settings.handle, cx);
            }
            cx.quit();
        }
    }
}

impl Desktop {
    fn shutdown(&mut self, cx: &mut Context<Self>) -> Option<super::Shutdown> {
        self.cancel_enrolling();
        self.stop(cx);
        self.history = None;
        self.profile = None;
        self.retiring.clone()
    }

    pub(in crate::ui) fn open_settings(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if self.player.phase() == Phase::Closed {
            return;
        }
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
            || windows.notes_quitting()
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
        let waits = Windows::leave_notes(notes::LeaveTarget::Quit, cx, move |cx| {
            Windows::quit_now(handle, cx);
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
        windows.begin_quit();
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
fn schedule_dev_snapshot(
    root: &Entity<Desktop>,
    window: &mut Window,
    has_media: bool,
    cx: &mut App,
) {
    let Some(path) = std::env::var_os("IRIS_DEV_SNAPSHOT").filter(|v| !v.is_empty()) else {
        return;
    };
    let path = PathBuf::from(path);
    let theme_id = env_lower("IRIS_DEV_SNAPSHOT_THEME").and_then(|v| match v.as_str() {
        "0" | "graphite" => Some("graphite"),
        "1" | "oled" => Some("oled"),
        "2" | "studio" | "warm-film" => Some("studio"),
        "3" | "glacier" => Some("glacier"),
        "4" | "daylight" | "light" => Some("daylight"),
        "5" | "paper" | "warm-paper" => Some("paper"),
        _ => None,
    });
    let english = env_lower("IRIS_DEV_SNAPSHOT_LANG").as_deref() == Some("en");
    let timeline_vis = env_lower("IRIS_DEV_SNAPSHOT_TIMELINE")
        .filter(|v| matches!(v.as_str(), "always" | "hover" | "hidden"));
    let settings_tab = env_lower("IRIS_DEV_SNAPSHOT_SETTINGS_TAB")
        .and_then(|v| match v.as_str() {
            "general" => Some(super::settings::Category::General),
            "appearance" => Some(super::settings::Category::Appearance),
            "playback" => Some(super::settings::Category::Playback),
            "tracks" => Some(super::settings::Category::Tracks),
            "shortcuts" => Some(super::settings::Category::Shortcuts),
            "plugins" => Some(super::settings::Category::Plugins),
            "about" => Some(super::settings::Category::About),
            _ => None,
        })
        .unwrap_or_default();
    let settings_subpage =
        env_lower("IRIS_DEV_SNAPSHOT_SETTINGS_SUBPAGE").and_then(|v| match v.as_str() {
            "account" => Some(super::settings::Subpage::Account),
            "files" => Some(super::settings::Subpage::Files),
            "backup" => Some(super::settings::Subpage::Backup),
            "history" => Some(super::settings::Subpage::History),
            "presets" => Some(super::settings::Subpage::Presets),
            "perms" | "plugin_perms" => Some(super::settings::Subpage::PluginPerms),
            "add" | "plugin_add" => Some(super::settings::Subpage::PluginAdd),
            _ => None,
        });
    let fine_tools = env_flag("IRIS_DEV_SNAPSHOT_FINE_TOOLS");
    let osd_pos = env_lower("IRIS_DEV_SNAPSHOT_OSD").filter(|v| {
        matches!(
            v.as_str(),
            "top_center" | "top_left" | "top_right" | "bottom_center"
        )
    });
    let clock_mode =
        env_lower("IRIS_DEV_SNAPSHOT_CLOCK").filter(|v| matches!(v.as_str(), "hm" | "hms"));
    let photo_grid = env_flag("IRIS_DEV_SNAPSHOT_PHOTO_GRID");
    let photo_zoom = env_flag("IRIS_DEV_SNAPSHOT_PHOTO_ZOOM");
    let rotate_cw = env_flag("IRIS_DEV_SNAPSHOT_ROTATE_CW");
    let context_menu_kind = env_lower("IRIS_DEV_SNAPSHOT_CONTEXT_MENU")
        .filter(|v| matches!(v.as_str(), "stage" | "gallery"));
    let settings_advanced = env_flag("IRIS_DEV_SNAPSHOT_SETTINGS_ADVANCED");
    let settings_query = std::env::var("IRIS_DEV_SNAPSHOT_SETTINGS_QUERY")
        .ok()
        .filter(|v| !v.is_empty());
    let settings_jump = env_flag("IRIS_DEV_SNAPSHOT_SETTINGS_JUMP");
    let panel = env_lower("IRIS_DEV_SNAPSHOT_PANEL");
    let delay_ms: u64 = std::env::var("IRIS_DEV_SNAPSHOT_DELAY_MS")
        .ok()
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(if has_media { 900 } else { 400 });
    // `x,y` moves there (a negative y counts from the bottom), `down` and `up`
    // press and release, `exit` leaves the window and `rest` waits.
    let pointer = std::env::var("IRIS_DEV_SNAPSHOT_POINTER").unwrap_or_default();
    let keep_open = env_flag("IRIS_DEV_SNAPSHOT_KEEP_OPEN");
    let Some(handle) = window.window_handle().downcast::<Desktop>() else {
        return;
    };
    let size = std::env::var("IRIS_DEV_SNAPSHOT_SIZE").ok();
    let fullscreen = size.as_deref() == Some("full");
    let size = size.and_then(|v| {
        let (w, h) = v.split_once('x')?;
        Some((w.parse::<f32>().ok()?, h.parse::<f32>().ok()?))
    });
    if theme_id.is_some()
        || english
        || timeline_vis.is_some()
        || fine_tools
        || osd_pos.is_some()
        || clock_mode.is_some()
    {
        let mut prefs = cx.global::<Windows>().preferences.clone();
        if let Some(theme) = theme_id {
            prefs.theme = theme.to_owned();
        }
        if english {
            prefs.language = "en".to_owned();
        }
        if let Some(vis) = timeline_vis {
            prefs.timeline_visibility = vis;
        }
        if fine_tools {
            prefs.fine_tools = true;
        }
        if let Some(pos) = osd_pos {
            prefs.osd_position = pos;
        }
        if let Some(clock) = clock_mode {
            prefs.fullscreen_clock = clock;
        }
        cx.global_mut::<Windows>().preferences = prefs.clone();
        root.update(cx, |view, cx| {
            view.apply_preferences(&prefs, None, cx);
            cx.notify();
        });
    }
    cx.spawn(async move |cx| {
        cx.background_executor()
            .timer(std::time::Duration::from_millis(delay_ms))
            .await;
        let mut held = None;
        for step in pointer.split_whitespace() {
            let pause = if step == "rest" { 5000 } else { 60 };
            cx.update(|cx| {
                // The listeners update the view, so it must not be borrowed here.
                let any = gpui::AnyWindowHandle::from(handle);
                let _ = any.update(cx, |_, window, cx| {
                    send_pointer(step, &mut held, window, cx);
                });
            });
            cx.background_executor()
                .timer(std::time::Duration::from_millis(pause))
                .await;
        }
        let mut panel_capture = None;
        if let Some(panel_kind) = panel.as_deref() {
            if matches!(panel_kind, "settings" | "settings-navigation") {
                cx.update(|cx| {
                    let _ = handle.update(cx, |view, window, cx| view.open_settings(window, cx));
                });
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(4);
                let found = loop {
                    let existing = cx.update(|cx| {
                        cx.global::<Windows>()
                            .settings
                            .as_ref()
                            .map(|host| host.handle)
                    });
                    if let Some(handle) = existing {
                        break Some(handle);
                    }
                    if std::time::Instant::now() >= deadline {
                        break None;
                    }
                    cx.background_executor()
                        .timer(std::time::Duration::from_millis(25))
                        .await;
                };
                if panel_kind == "settings-navigation" {
                    if let Some(settings) = found {
                        if let Err(error) = SettingsWindow::probe_navigation(settings, cx).await {
                            eprintln!("iris-snapshot: err {error}");
                        }
                        panel_capture = Some(gpui::AnyWindowHandle::from(settings));
                    } else {
                        eprintln!("iris-snapshot: err settings window did not open");
                    }
                } else if let Some(settings_handle) = found {
                    cx.update(|cx| {
                        let _ = settings_handle.update(cx, |settings, window, cx| {
                            settings.configure_snapshot(
                                super::settings::SnapshotConfig {
                                    category: settings_tab,
                                    subpage: settings_subpage.clone(),
                                    advanced: settings_advanced,
                                    query: settings_query.clone(),
                                    jump_first: settings_jump,
                                },
                                window,
                                cx,
                            );
                        });
                    });
                    panel_capture = Some(gpui::AnyWindowHandle::from(settings_handle));
                }
            } else if matches!(panel_kind, "note-roundtrip" | "note-restart") {
                if let Err(error) =
                    probe::note_roundtrip(handle, panel_kind == "note-restart", cx).await
                {
                    eprintln!("iris-snapshot: err {error}");
                    let _ = cx.update(|cx| handle.update(cx, Desktop::request_close));
                    return;
                }
            } else if panel_kind == "note-window" {
                cx.update(|cx| {
                    let _ = handle.update(cx, |view, window, cx| {
                        view.open_notes(window, cx);
                        Desktop::pop_out_notes(cx);
                    });
                });
                cx.background_executor()
                    .timer(std::time::Duration::from_secs(2))
                    .await;
                let any = gpui::AnyWindowHandle::from(handle);
                panel_capture =
                    cx.update(|cx| cx.windows().into_iter().find(|window| *window != any));
            } else {
                cx.update(|cx| {
                    let _ = handle.update(cx, |view, window, cx| match panel_kind {
                        "palette" => view.begin_palette(window, cx),
                        "help" => view.begin_help(window, cx),
                        "gallery" => view.toggle_directory(window, cx),
                        "more" => view.show_more(view.command_owner(), window, cx),
                        "feedback" => view.begin_feedback(window, cx),
                        "plugins" => view.begin_plugins(window, cx),
                        "sources" => view.begin_sources(window, cx),
                        "feed" => view.begin_feed(window, cx),
                        "notes" => view.open_notes(window, cx),
                        "details" => view.begin_details(window, cx),
                        "study" => {
                            let _ = view.begin_study(window, cx);
                        }
                        _ => {}
                    });
                });
            }
            cx.background_executor()
                .timer(std::time::Duration::from_millis(220))
                .await;
        }
        if photo_grid {
            cx.update(|cx| {
                let _ = handle.update(cx, |view, _, cx| view.set_photo_grid_open(true, cx));
            });
            cx.background_executor()
                .timer(std::time::Duration::from_millis(200))
                .await;
        }
        if photo_zoom {
            cx.update(|cx| {
                let _ = handle.update(cx, |view, _, cx| view.open_photo_zoom_menu(true, cx));
            });
            cx.background_executor()
                .timer(std::time::Duration::from_millis(120))
                .await;
        }
        if rotate_cw {
            cx.update(|cx| {
                let _ = handle.update(cx, |view, _, cx| {
                    view.perform(
                        iris_app::Action::Video(iris_app::VideoAction::RotateClockwise),
                        cx,
                    );
                });
            });
            cx.background_executor()
                .timer(std::time::Duration::from_millis(220))
                .await;
        }
        if let Some(menu_kind) = context_menu_kind.as_deref() {
            cx.update(|cx| {
                let _ = handle.update(cx, |view, window, cx| match menu_kind {
                    "stage" => view.open_stage_menu(gpui::point(px(260.), px(160.)), window, cx),
                    "gallery" => {
                        if let Some((slot, _)) = view.gallery_row_info(0) {
                            view.open_gallery_file_menu(
                                0,
                                slot,
                                gpui::point(px(260.), px(160.)),
                                window,
                                cx,
                            );
                        }
                    }
                    _ => {}
                });
            });
            cx.background_executor()
                .timer(std::time::Duration::from_millis(140))
                .await;
        }
        // `620x900` resizes every window once it shows what was asked for, and
        // `full` fills the screen with the player.
        if fullscreen {
            let _ = cx.update(|cx| handle.update(cx, |_, window, _| window.toggle_fullscreen()));
            cx.background_executor()
                .timer(std::time::Duration::from_millis(2500))
                .await;
        }
        if let Some((w, h)) = size {
            cx.update(|cx| {
                for window in cx.windows() {
                    let _ = window.update(cx, |_, window, _| {
                        window.resize(gpui::size(px(w), px(h)));
                    });
                }
            });
            cx.background_executor()
                .timer(std::time::Duration::from_millis(600))
                .await;
        }
        let started = cx.update(|cx| {
            if let Some(panel) = panel_capture {
                panel.update(cx, |_, window, _| {
                    window.refresh();
                    platform::capture_window_png(window, &path)
                })
            } else {
                handle.update(cx, |_, window, _| {
                    window.refresh();
                    platform::capture_window_png(window, &path)
                })
            }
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
                        Err(std::sync::mpsc::TryRecvError::Empty) => {
                            if std::time::Instant::now() >= deadline {
                                break Err("snapshot timed out");
                            }
                            cx.background_executor()
                                .timer(std::time::Duration::from_millis(25))
                                .await;
                        }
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
            let _ = cx.update(|cx| {
                if let Some(settings) = cx.global_mut::<Windows>().settings.take() {
                    Windows::close_settings_handle(settings.handle, cx);
                }
                handle.update(cx, Desktop::request_close)
            });
        }
    })
    .detach();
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
            || Ok(()),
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
        assert_eq!(
            Slot::finish(&failed, "poisoned", |_| Err(
                "temporary profile cleanup failed"
            )),
            Err("temporary profile cleanup failed")
        );
        assert_eq!(
            Slot::finish(&failed, "poisoned", |_| Ok(())),
            Err("temporary profile cleanup failed")
        );
    }

    #[test]
    fn background_interruption_completes_after_loop_exit_and_preserves_concrete_errors() {
        // GPUI dropped on_app_quit while waiting for profile/plugin teardown,
        // even though foreground window shutdown had already succeeded.
        let outcome = Cell::new(Err("profile shutdown interrupted"));
        let progress = Cell::new(QuitProgress {
            phase: QuitPhase::Background,
            prior: Ok(()),
            windows: Ok(()),
            #[cfg(feature = "devtools")]
            announced: false,
        });
        let plugin = Mutex::new(Slot::Active(()));
        let session = Mutex::new(Slot::Active(()));
        let (result, announced) = run_complete(
            &outcome,
            &progress,
            || Slot::finish(&plugin, "plugin shutdown failed", |_| Ok(())),
            || Slot::finish(&session, "profile shutdown failed", |_| Ok(())),
        );
        assert_eq!(result, Ok(()));
        assert_eq!(outcome.get(), Ok(()));
        assert_eq!(progress.get().phase, QuitPhase::Finished);
        #[cfg(feature = "devtools")]
        assert_eq!(announced, 1);
        #[cfg(not(feature = "devtools"))]
        assert_eq!(announced, 0);

        // If the background session finish actually failed after the timeout,
        // its concrete error is observed via the shared slot instead of Ok(()).
        let outcome = Cell::new(Err("profile shutdown interrupted"));
        let progress = Cell::new(QuitProgress {
            phase: QuitPhase::Background,
            prior: Ok(()),
            windows: Ok(()),
            #[cfg(feature = "devtools")]
            announced: false,
        });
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
        assert_eq!(outcome.get(), Err("temporary profile cleanup failed"));
        assert_eq!(announced, 0);

        // A plugin failure still drains the session and preserves the plugin error.
        let outcome = Cell::new(Err("plugin shutdown interrupted"));
        let progress = Cell::new(QuitProgress {
            phase: QuitPhase::Background,
            prior: Ok(()),
            windows: Ok(()),
            #[cfg(feature = "devtools")]
            announced: false,
        });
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
        assert!(session_drained);
        assert_eq!(result, Err("plugin shutdown failed"));
        assert_eq!(announced, 0);
    }

    #[test]
    fn window_interruption_and_prior_launch_errors_stay_fatal_while_draining() {
        let outcome = Cell::new(Err("window shutdown interrupted"));
        let progress = Cell::new(QuitProgress {
            phase: QuitPhase::Windows,
            prior: Ok(()),
            windows: Err("window shutdown interrupted"),
            #[cfg(feature = "devtools")]
            announced: false,
        });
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
        assert_eq!(drained, (true, true));
        assert_eq!(result, Err("window shutdown interrupted"));
        assert_eq!(announced, 0);

        // Prior launch failure is preserved even when post-loop background cleanup succeeds.
        let outcome = Cell::new(Err("profile shutdown interrupted"));
        let progress = Cell::new(QuitProgress {
            phase: QuitPhase::Background,
            prior: Err("could not create a window"),
            windows: Ok(()),
            #[cfg(feature = "devtools")]
            announced: false,
        });
        let (result, announced) = run_complete(&outcome, &progress, || Ok(()), || Ok(()));
        assert_eq!(result, Err("could not create a window"));
        assert_eq!(announced, 0);

        // If on_app_quit already finished and announced, post-loop never double-announces.
        let outcome = Cell::new(Ok(()));
        let progress = Cell::new(QuitProgress {
            phase: QuitPhase::Finished,
            prior: Ok(()),
            windows: Ok(()),
            #[cfg(feature = "devtools")]
            announced: true,
        });
        let (result, announced) = run_complete(&outcome, &progress, || Ok(()), || Ok(()));
        assert_eq!(result, Ok(()));
        assert_eq!(announced, 0);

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
        assert!(session_drained);
        assert_eq!(result, Err("session installation failed"));
    }

    #[test]
    fn v01_startup_pdf_engine_starts_empty_without_discovering_worker() {
        let startup_engine = platform::pdf::PdfEngine::default();
        assert!(!startup_engine.available());
        assert!(startup_engine.window_token().is_none());
    }

    #[test]
    fn forwarded_and_url_routing_rejects_quitting_or_notes_closing_windows_and_resumes_after_refusal()
     {
        let w1 = WindowId::from(1u64);
        let w2 = WindowId::from(2u64);
        let make = |id: WindowId, closing_for_notes: bool, ready: bool| ForwardCandidate {
            id,
            normal: true,
            accepts_associations: true,
            reference: false,
            open: true,
            closing_for_notes,
            ready,
        };

        let healthy = [make(w1, false, true)];
        // Normal controls: live normal window accepts both forwarded opens and OS URLs.
        assert_eq!(
            select_forwarded_target(false, false, true, &healthy),
            ForwardTarget::Existing(w1)
        );
        assert_eq!(
            select_forwarded_target(false, false, false, &healthy),
            ForwardTarget::NewWindow
        );
        assert_eq!(select_url_target(false, false, &healthy), Some(w1));

        // IR-003 Path A: global quit or notes-flush quit rejects all forwards and URLs.
        for (quitting, notes_quitting) in [(true, false), (false, true), (true, true)] {
            assert_eq!(
                select_forwarded_target(quitting, notes_quitting, true, &healthy),
                ForwardTarget::Reject
            );
            assert_eq!(
                select_forwarded_target(quitting, notes_quitting, false, &healthy),
                ForwardTarget::Reject
            );
            assert_eq!(select_url_target(quitting, notes_quitting, &healthy), None);
        }

        // IR-003 Path B: sole normal window waiting on docked-notes flush rejects
        // forwarded opens (single- and multi-window) and OS URLs instead of ACKing then closing.
        let sole_closing = [make(w1, true, true)];
        assert_eq!(
            select_forwarded_target(false, false, true, &sole_closing),
            ForwardTarget::Reject
        );
        assert_eq!(
            select_forwarded_target(false, false, false, &sole_closing),
            ForwardTarget::Reject
        );
        assert_eq!(select_url_target(false, false, &sole_closing), None);

        // Refusal recovery: once close/quit refusal clears `closing_for_notes`, forwarding resumes.
        let recovered = [make(w1, false, true)];
        assert_eq!(
            select_forwarded_target(false, false, true, &recovered),
            ForwardTarget::Existing(w1)
        );
        assert_eq!(select_url_target(false, false, &recovered), Some(w1));

        // Multi-window with W1 closing for notes and W2 still open routes to W2 / NewWindow.
        let sibling_open = [make(w1, true, true), make(w2, false, true)];
        assert_eq!(
            select_forwarded_target(false, false, true, &sibling_open),
            ForwardTarget::Existing(w2)
        );
        assert_eq!(
            select_forwarded_target(false, false, false, &sibling_open),
            ForwardTarget::NewWindow
        );
        assert_eq!(select_url_target(false, false, &sibling_open), Some(w2));

        // Modal / file-picker busy regular window is skipped; in single-window mode
        // with no other regular window, refuse instead of clobbering modal or opening a second window.
        let busy_only = [make(w1, false, false)];
        assert_eq!(
            select_forwarded_target(false, false, true, &busy_only),
            ForwardTarget::Reject
        );
        assert_eq!(select_url_target(false, false, &busy_only), None);
        let busy_plus_ready = [make(w1, false, false), make(w2, false, true)];
        assert_eq!(
            select_forwarded_target(false, false, true, &busy_plus_ready),
            ForwardTarget::Existing(w2)
        );
        assert_eq!(select_url_target(false, false, &busy_plus_ready), Some(w2));

        // Reference-only normal window still allows opening a new regular window.
        let reference_only = [ForwardCandidate {
            reference: true,
            ..make(w1, false, true)
        }];
        assert_eq!(
            select_forwarded_target(false, false, true, &reference_only),
            ForwardTarget::NewWindow
        );
        assert_eq!(select_url_target(false, false, &reference_only), None);
    }
}
