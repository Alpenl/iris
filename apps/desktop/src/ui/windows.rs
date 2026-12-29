//! Window lifetime belongs to the process. The player, input state and video
//! endpoint stay in their own Desktop, including during asynchronous shutdown.
use super::{
    Desktop,
    plugins::PluginCenter,
    window_placement::{self, LayoutState},
};
use crate::{platform, profile::ProfileClient, progress::History, startup};
use futures::future::join_all;
use gpui::{
    App, AppContext, Context, Entity, Global, QuitMode, WeakEntity, Window, WindowId, WindowOptions,
};
use iris_app::{LocalBatch, Phase};
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    rc::Rc,
    sync::{Arc, Mutex},
};

#[cfg(feature = "devtools")]
use std::path::PathBuf;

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
use playback::Playback;
pub(super) use playback::configured_action;
pub(super) use preferences::Edit as PlaybackEdit;
pub(super) use reference::{Reference, ReferenceMode};

#[derive(Default)]
struct Windows {
    opening: usize,
    playback: Playback,
    edits: Option<preferences::Writes>,
    latest_playing: Option<iris_app::LoadId>,
    quitting: bool,
    cleanup_failed: bool,
    startup: Option<startup::safe::Attempt>,
    profile: Option<ProfileClient>,
    selected_portable: Option<bool>,
    #[cfg(feature = "devtools")]
    fixture_session: Option<(u64, u64)>,
    history: Option<Rc<RefCell<History>>>,
    plugin_center: Option<Entity<PluginCenter>>,
    // Native destruction can remove the GPUI root before the close observer
    // runs. Hold each owner only through its own worker's last join.
    owners: HashMap<WindowId, Entity<Desktop>>,
}

impl Global for Windows {}

impl Desktop {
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

pub fn launch(
    scope: startup::Scope,
    batch: LocalBatch,
    #[cfg(feature = "devtools")] probe: Option<super::Probe>,
) -> Result<(), &'static str> {
    let outcome = Rc::new(Cell::new(Err("could not create a window")));
    let launched = Rc::clone(&outcome);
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
    // Native shutdown can time out its quit callback. The application loop
    // also owns a final attempt, serialized with the background shutdown.
    let owner = Arc::new(Mutex::new(None::<session::Session>));
    let install = Arc::clone(&owner);
    let finish = move || -> Result<(), &'static str> {
        let mut owner = owner.lock().map_err(|_| "session cleanup failed")?;
        if let Some(session) = owner.take() {
            session.finish()?;
        }
        Ok(())
    };
    let fallback = finish.clone();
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
            let playback = session.playback();
            let edits = session.editable_revision().map(preferences::Writes::new);
            let history = profile
                .clone()
                .filter(|_| session.resume_playback())
                .map(|client| Rc::new(RefCell::new(History::new(client))));
            let layout = session.take_layout();
            let warning = match mode {
                startup::Mode::Normal if profile.is_none() => {
                    Some("临时资料无法打开，本次不能保存播放进度和窗口布局")
                }
                startup::Mode::Normal if layout.is_none() => {
                    Some("偏好或窗口布局无法读取，本次保留原文件")
                }
                startup::Mode::Normal
                    if layout.as_ref().is_some_and(|state| state.invalid_layout) =>
                {
                    Some("窗口位置恢复失败，已使用默认位置。本次不保存窗口布局，原文件已保留")
                }
                _ => None,
            };
            let startup = session.startup.take();
            let forwarded = session.forwarded.take();
            let Ok(mut owner) = install.lock() else {
                launched.set(Err("session installation failed"));
                cx.quit();
                return;
            };
            *owner = Some(session);
            drop(owner);
            cx.set_global(source_root);
            cx.set_global(layout.unwrap_or_default());
            super::feed::MediaTargets::install(mode, cx);
            let plugin_center =
                (mode == startup::Mode::Normal).then(|| cx.new(|_| PluginCenter::new(mode)));
            cx.set_global(Windows {
                startup,
                playback,
                edits,
                profile,
                selected_portable,
                #[cfg(feature = "devtools")]
                fixture_session,
                history,
                plugin_center,
                ..Windows::default()
            });
            cx.on_window_closed(Windows::closed).detach();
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
                let windows = cx.global_mut::<Windows>();
                windows.quitting = true;
                let failed = windows.cleanup_failed;
                let history = windows.history.take();
                windows.profile = None;
                windows.edits = None;
                let plugins = windows.plugin_center.take();
                let owners = std::mem::take(&mut windows.owners);
                let tasks: Vec<_> = owners
                    .into_values()
                    .filter_map(|owner| owner.update(cx, Desktop::shutdown))
                    .collect();
                let executor = cx.background_executor().clone();
                let runner =
                    plugins.map(|center| center.update(cx, |center, _| center.take_runner()));
                let stopped = runner.map(|runner| executor.spawn(async move { runner.shutdown() }));
                let finish = finish.clone();
                let cleanup = Rc::clone(&cleanup);
                let prior = cleanup.replace(Err("session cleanup failed"));
                async move {
                    let released = join_all(tasks).await.into_iter().all(|r| r.is_ok());
                    // Final checkpoints retain their authorization until the
                    // last window's progress and playback tasks have finished.
                    drop(history);
                    let plugins_stopped = match stopped {
                        Some(task) => task.await.is_ok(),
                        None => true,
                    };
                    let cleaned = executor.spawn(async move { finish() }).await.is_ok();
                    if !failed && released && plugins_stopped && cleaned {
                        cleanup.set(prior);
                        #[cfg(feature = "devtools")]
                        if probe.is_some() {
                            println!("iris-probe: shutdown finished");
                        }
                    }
                }
            })
            .detach();
            let options = window_placement::initial(mode, cx);
            Windows::open(cx, options, mode, None, move |root, window, cx| {
                launched.set(Ok(()));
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
    let closed = fallback();
    outcome.get().and(closed)
}

impl Windows {
    // Window mode belongs to the destination. A private peer opened by a
    // normal process cannot inherit any of that process's profile services.
    fn normal(&self, mode: startup::Mode) -> Option<&Self> {
        (mode == startup::Mode::Normal && !self.quitting).then_some(self)
    }

    fn open_forwarded(cx: &mut App, open: startup::forward::Open) {
        let windows = cx.global::<Self>();
        if windows.quitting
            || !windows.owners.values().any(|owner| {
                let view = owner.read(cx);
                view.mode == startup::Mode::Normal && view.player.phase() != Phase::Closed
            })
        {
            return;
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
        let target = cx
            .active_window()
            .into_iter()
            .chain(cx.windows())
            .filter_map(|handle| handle.downcast::<Desktop>())
            .find(|handle| {
                handle.read(cx).is_ok_and(|view| {
                    view.mode.accepts_associations()
                        && view.reference.is_none()
                        && view.player.phase() != Phase::Closed
                })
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
            let normal = cx.global::<Self>().normal(mode);
            let profile = normal.and_then(|w| w.profile.clone());
            let history = normal.and_then(|w| w.history.clone());
            let plugin_center = normal
                .and_then(|w| w.plugin_center.clone())
                .unwrap_or_else(|| cx.new(|_| PluginCenter::new(mode)));
            let root = cx.new(|cx| Desktop::new(mode, profile, history, plugin_center, window, cx));
            let windows = cx.global_mut::<Self>();
            windows
                .owners
                .insert(window.window_handle().window_id(), root.clone());
            if !windows.quitting {
                initialize(&root, window, cx);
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
                        #[cfg(windows)]
                        let _ =
                            handle.update(cx, |_, window, _| platform::request_foreground(window));
                        #[cfg(not(windows))]
                        let _ = handle.update(cx, |_, window, _| window.activate_window());
                        if origin.is_none() {
                            cx.activate(true);
                        }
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

    fn closed(cx: &mut App, id: WindowId) {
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

    fn quit_if_idle(cx: &App) {
        let windows = cx.global::<Self>();
        if windows.opening == 0 && windows.owners.is_empty() {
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
