//! Window lifetime belongs to the process. The player, input state and video
//! endpoint stay in their own Desktop, including during asynchronous shutdown.
use super::Desktop;
use crate::{platform, startup};
use futures::future::join_all;
use gpui::{
    App, AppContext, Context, Entity, Global, QuitMode, WeakEntity, Window, WindowBounds, WindowId,
    WindowOptions, point, px,
};
use iris_app::{LocalBatch, Phase};
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    rc::Rc,
};

#[cfg(feature = "devtools")]
use std::path::PathBuf;

#[cfg(feature = "devtools")]
mod probe;

#[derive(Default)]
struct Windows {
    opening: usize,
    quitting: bool,
    cleanup_failed: bool,
    // Native destruction can remove the GPUI root before the close observer
    // runs. Hold each owner only through its own worker's last join.
    owners: HashMap<WindowId, Entity<Desktop>>,
}

impl Global for Windows {}

pub fn launch(
    scope: startup::Scope,
    batch: LocalBatch,
    #[cfg(feature = "devtools")] probe: Option<super::Probe>,
) -> Result<(), &'static str> {
    let outcome = Rc::new(Cell::new(Err("could not create a window")));
    let launched = Rc::clone(&outcome);
    let application = platform::application()?;
    let mode = scope.mode;
    // Associations can arrive before the first GPUI window exists. Coalesce
    // the wakeup without dropping paths or sharing a window's playback state.
    let waiting = Rc::new(RefCell::new(Vec::new()));
    let pending = waiting.clone();
    let (notify, incoming) = async_channel::bounded(1);
    application.on_open_urls(move |urls| {
        if mode.accepts_associations() && !urls.is_empty() {
            pending.borrow_mut().extend(urls);
            let _ = notify.try_send(());
        }
    });
    application
        .with_quit_mode(QuitMode::Explicit)
        .run(move |cx| {
            cx.set_global(Windows::default());
            cx.on_window_closed(Windows::closed).detach();
            let cleanup = Rc::clone(&launched);
            let mut scope = Some(scope);
            cx.on_app_quit(move |cx| {
                // System shutdown can bypass ordinary window close requests.
                // Cancel every live session before waiting for any one of them.
                let windows = cx.global_mut::<Windows>();
                windows.quitting = true;
                let failed = windows.cleanup_failed;
                let owners = std::mem::take(&mut windows.owners);
                let tasks: Vec<_> = owners
                    .into_values()
                    .filter_map(|owner| owner.update(cx, Desktop::shutdown))
                    .collect();
                let scope = scope.take();
                let cleanup = Rc::clone(&cleanup);
                let prior = cleanup.replace(Err("session cleanup failed"));
                async move {
                    let released = join_all(tasks).await.into_iter().all(|r| r.is_ok());
                    let cleaned = scope.is_none_or(|scope| scope.finish().is_ok());
                    if !failed && released && cleaned {
                        cleanup.set(prior);
                        #[cfg(feature = "devtools")]
                        if probe.is_some() {
                            println!("iris-probe: shutdown finished");
                        }
                    }
                }
            })
            .detach();
            let options = platform::options(cx);
            Windows::open(cx, options, mode, None, move |root, window, cx| {
                launched.set(Ok(()));
                if !batch.items().is_empty() {
                    #[cfg(feature = "devtools")]
                    let trial = probe.zip(batch.playback().map(PathBuf::from));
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
                if mode.accepts_associations() {
                    cx.spawn(async move |cx| {
                        while incoming.recv().await.is_ok() {
                            let urls = waiting.take();
                            cx.update(|cx| Windows::open_urls(cx, urls));
                        }
                    })
                    .detach();
                }
            });
        });
    outcome.get()
}

impl Windows {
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
                    view.mode.accepts_associations() && view.player.phase() != Phase::Closed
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
            let root = cx.new(|cx| Desktop::new(mode, window, cx));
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
        self.retiring.clone()
    }

    pub(super) fn new_window(&mut self, window: &Window, cx: &mut Context<Self>) {
        if self.player.phase() == Phase::Closed || self.modal_open() || self.choosing {
            return;
        }
        self.cancel_speed(cx);
        self.cancel_preview(cx);
        let mut options = platform::options(cx);
        if let Some(display) = window.display(cx) {
            options.display_id = Some(display.id());
            let screen = display.visible_bounds();
            let mut bounds = window.window_bounds().get_bounds();
            bounds.origin += point(px(28.), px(28.));
            if bounds.right() > screen.right() || bounds.bottom() > screen.bottom() {
                bounds.origin = screen.origin;
            }
            bounds = bounds.intersect(&screen);
            if options.window_min_size.is_some_and(|min| {
                bounds.size.width >= min.width && bounds.size.height >= min.height
            }) {
                options.window_bounds = Some(WindowBounds::Windowed(bounds));
            }
        }
        let origin = cx.weak_entity();
        Windows::open(cx, options, self.mode, Some(origin), |_, _, _| {});
    }

    pub(super) fn request_quit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let windows = cx.global_mut::<Windows>();
        if windows.quitting {
            return;
        }
        windows.quitting = true;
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
