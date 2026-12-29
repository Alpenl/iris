//! The window owns input and presentation, while Player accepts or rejects
//! each observation. No platform, media or file work is started by render().
use crate::{platform, startup};
use futures::{FutureExt, future::Shared};
use gpui::{App, AppContext, Context, FocusHandle, PathPromptOptions, QuitMode, Task, Window};
use iris_app::{Action, LoadId, OpenRequest, Player};
use iris_media::{Error, Playback};
use std::{cell::Cell, path::PathBuf, rc::Rc};

mod controls;
mod jump;

const TEXT: u32 = 0xe5e6e8;
const SECONDARY: u32 = 0x9c9ea4;
const ACCENT: u32 = 0xeb713f;
const LINE: u32 = 0x303238;
const HOVER: u32 = 0x272a30;

#[cfg(feature = "devtools")]
pub(crate) type Probe = fn(&gpui::Entity<Desktop>, &mut Window, &mut App, PathBuf);

pub fn launch(
    scope: startup::Scope,
    path: Option<PathBuf>,
    #[cfg(feature = "devtools")] probe: Option<Probe>,
) -> Result<(), &'static str> {
    let outcome = Rc::new(Cell::new(Err("could not create a window")));
    let launched = Rc::clone(&outcome);
    platform::application()?
        .with_quit_mode(QuitMode::LastWindowClosed)
        .run(move |cx| {
            let opened = Rc::clone(&launched);
            let result = cx.open_window(platform::options(cx), move |window, cx| {
                let root = cx.new(|cx| Desktop::new(window, cx));
                if let Some(file) = path {
                    #[cfg(feature = "devtools")]
                    let trial = probe.map(|start| (start, file.clone()));
                    root.update(cx, |view, cx| {
                        #[cfg(feature = "devtools")]
                        if trial.is_some() && platform::simulate("software") {
                            view.video.disable_surface(window);
                        }
                        view.open(file, window, cx)
                    });
                    #[cfg(feature = "devtools")]
                    if let Some((start, input)) = trial {
                        start(&root, window, cx, input);
                    }
                }
                // Keep the owner alive even if the platform releases the root view
                // before the quit future runs. Wait for native shutdown off-thread.
                let owner = root.clone();
                let cleanup = Rc::clone(&launched);
                let mut scope = Some(scope);
                cx.on_app_quit(move |cx| {
                    let shutdown = owner.update(cx, |view, cx| {
                        view.player.close();
                        view.retire(cx);
                        view.retiring.take()
                    });
                    let scope = scope.take();
                    let cleanup = Rc::clone(&cleanup);
                    async move {
                        let released = match shutdown {
                            Some(task) => task.await.is_ok(),
                            None => true,
                        };
                        let cleaned = scope.is_none_or(|scope| scope.finish().is_ok());
                        if !released || !cleaned {
                            cleanup.set(Err("session cleanup failed"));
                        }
                        #[cfg(feature = "devtools")]
                        if released && cleaned && probe.is_some() {
                            println!("iris-probe: shutdown finished");
                        }
                    }
                })
                .detach();
                root
            });
            cx.spawn(async move |cx| {
                if result.await.is_err() {
                    cx.update(|cx| cx.quit());
                } else {
                    opened.set(Ok(()));
                    cx.update(|cx| cx.activate(true));
                }
            })
            .detach();
        });
    outcome.get()
}

pub(crate) struct Desktop {
    pub(crate) player: Player,
    media: Option<Playback>,
    #[cfg(feature = "devtools")]
    pub(crate) toggles: u32,
    #[cfg(feature = "devtools")]
    pub(crate) command_failed: bool,
    pub(crate) retiring: Option<Shared<Task<Result<(), Error>>>>,
    pub(crate) video: platform::Video,
    title: String,
    message: Option<&'static str>,
    choosing: bool,
    pub(crate) focus: FocusHandle,
    pub(crate) open_focus: FocusHandle,
    pub(crate) toggle_focus: FocusHandle,
    jump: Option<jump::Jump>,
    jump_focus: FocusHandle,
    time_focus: FocusHandle,
    volume_focus: FocusHandle,
    screen_focus: FocusHandle,
}

impl Desktop {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        let handle = cx.weak_entity();
        window.on_window_should_close(cx, move |window, cx| {
            // Veto native close until the media thread has actually stopped.
            handle
                .update(cx, |view, cx| view.request_close(window, cx))
                .is_err()
        });
        cx.observe_window_visibility(window, |view, visibility, _, _| {
            if let Some(media) = &view.media {
                media.set_visible(visibility.is_visible());
            }
        })
        .detach();
        let video = platform::Video::attach(window, cx);
        let tab = |index| cx.focus_handle().tab_index(index).tab_stop(true);
        Self {
            player: Player::default(),
            media: None,
            #[cfg(feature = "devtools")]
            toggles: 0,
            #[cfg(feature = "devtools")]
            command_failed: false,
            retiring: None,
            video,
            title: String::new(),
            message: None,
            choosing: false,
            focus,
            open_focus: tab(0),
            toggle_focus: tab(1),
            jump: None,
            jump_focus: tab(2),
            time_focus: tab(3),
            volume_focus: tab(4),
            screen_focus: tab(5),
        }
    }

    fn retire(&mut self, cx: &App) {
        if let Some(media) = self.media.take() {
            media.cancel();
            let earlier = self.retiring.take();
            self.retiring = Some(
                cx.background_executor()
                    .spawn(async move {
                        let result = media.shutdown();
                        if let Some(done) = earlier {
                            done.await?;
                        }
                        result
                    })
                    .shared(),
            );
        }
    }

    pub(crate) fn request_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.player.close() {
            return;
        }
        self.retire(cx);
        let pending = self.retiring.clone();
        let slow = cx
            .background_executor()
            .timer(std::time::Duration::from_secs(2));
        // Never detach a live renderer to satisfy the framework's quit timer.
        // Make a long wait visible without blocking the input thread.
        cx.spawn_in(window, async move |view, cx| {
            if let Some(work) = pending
                && let futures::future::Either::Right((_, work)) =
                    futures::future::select(work, slow).await
            {
                let _ = view.update_in(cx, |view, window, cx| {
                    view.jump = None;
                    view.video.clear(window);
                    view.message = Some("正在等待媒体资源释放，完成后将自动关闭");
                    cx.notify();
                });
                let _ = work.await;
            }
            let _ = cx.update(|window, _| window.remove_window());
        })
        .detach();
    }

    fn choose(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.choosing || self.player.phase() == iris_app::Phase::Closed {
            return;
        }
        self.choosing = true;
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("打开".into()),
        });
        cx.spawn_in(window, async move |view, cx| {
            let file = match picked.await {
                Ok(Ok(Some(files))) => files.into_iter().next().ok_or("未选择文件"),
                Ok(Ok(None)) => {
                    let _ = view.update(cx, |view, _| view.choosing = false);
                    return;
                }
                _ => Err("无法打开文件选择器"),
            };
            let input = cx
                .background_executor()
                .spawn(async move {
                    file.and_then(|file| {
                        startup::local_file(file).map_err(|_| "无法读取这个本地文件")
                    })
                })
                .await;
            let _ = view.update_in(cx, |view, window, cx| {
                view.choosing = false;
                match input {
                    Ok(path) => view.open(path, window, cx),
                    Err(message) => {
                        view.message = Some(message);
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    pub(crate) fn open(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let Some(request) = self.player.open(path) else {
            return;
        };
        let id = request.id();
        self.retire(cx);
        self.jump = None;
        self.video.clear(window);
        self.message = None;
        self.title = startup::file_title(request.path());
        window.focus(&self.focus, cx);
        if let Some(previous) = self.retiring.clone() {
            cx.notify();
            cx.spawn_in(window, async move |view, cx| {
                let retired = previous.await;
                let _ = view.update_in(cx, |view, window, cx| {
                    if !view.player.is_current(id) {
                        return;
                    }
                    // A completed join failure belongs to this request only.
                    // Leave a clean slate for a later explicit retry.
                    view.retiring = None;
                    if retired.is_err() {
                        view.failed(id, window, cx);
                        view.message = Some("上一个播放会话未正常结束，请重新打开文件");
                        return;
                    }
                    view.attach(request, window, cx);
                });
            })
            .detach();
        } else {
            self.attach(request, window, cx);
        }
    }

    fn attach(&mut self, request: OpenRequest, window: &mut Window, cx: &mut Context<Self>) {
        let id = request.id();
        let (notify, wake) = async_channel::bounded(1);
        match Playback::start_with_output(
            id,
            request.path().to_owned(),
            request.volume(),
            self.video.output(),
            move || {
                let _ = notify.try_send(());
            },
        ) {
            Ok(media) => {
                media.set_visible(window.is_visible());
                self.media = Some(media);
                cx.spawn_in(window, async move |view, cx| {
                    while wake.recv().await.is_ok() {
                        if view
                            .update_in(cx, |view, window, cx| view.receive(id, window, cx))
                            .is_err()
                        {
                            return;
                        }
                    }
                    // A worker that unexpectedly drops its notifier must
                    // not leave the window stuck in Opening or Playing.
                    let _ = view.update_in(cx, |view, window, cx| {
                        if view.media.as_ref().is_some_and(|media| media.id() == id) {
                            view.failed(id, window, cx);
                        }
                    });
                })
                .detach();
            }
            Err(_) => self.failed(id, window, cx),
        }
        cx.notify();
    }

    fn failed(&mut self, id: LoadId, window: &mut Window, cx: &mut Context<Self>) {
        if self.player.failed(id) {
            self.retire(cx);
            self.jump = None;
            self.video.clear(window);
            self.message = Some("无法播放此文件，请检查文件是否完整或选择其他文件");
            window.focus(&self.open_focus, cx);
            cx.notify();
        }
    }

    fn receive(&mut self, id: LoadId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(delivery) = self
            .media
            .as_ref()
            .filter(|p| p.id() == id)
            .and_then(Playback::take)
        else {
            return;
        };
        let update = match delivery {
            Ok(update) => update,
            Err(Error::Surface) => return self.surface_lost(window, cx),
            Err(Error::Audio) => {
                self.failed(id, window, cx);
                self.message = Some("无法输出音频，请检查音频设备后重新打开");
                return;
            }
            Err(_) => return self.failed(id, window, cx),
        };
        if !self.player.observe(update.id, update.state) {
            return;
        }
        if let Some(action) = update.rejected {
            self.player.rejected(id, action);
            #[cfg(feature = "devtools")]
            {
                self.command_failed = true;
            }
            self.message = Some("未能执行此操作，可继续播放");
        }
        if let Some(frame) = update.frame {
            match self.video.present(frame, window) {
                Ok(()) => {}
                Err(Error::Surface) => return self.surface_lost(window, cx),
                Err(_) => return self.failed(id, window, cx),
            }
        }
        cx.notify();
    }

    fn surface_lost(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.media.as_ref().map(Playback::id) else {
            return;
        };
        if !self.player.is_current(id) {
            return;
        }
        self.failed(id, window, cx);
        // Never silently restart a file at a different position. The next
        // explicit open in this window will use software output.
        self.video.disable_surface(window);
        self.message = Some("原生视频输出已中断，请重新打开文件以使用软件输出");
    }

    pub(crate) fn perform(&mut self, action: Action, cx: &mut Context<Self>) {
        if self.jump.is_some() {
            return;
        }
        #[cfg(feature = "devtools")]
        if action == Action::Toggle {
            self.toggles += 1;
        }
        if let Some(media) = &self.media {
            let accepted = self
                .player
                .submit(action, |command| media.send(command).is_ok());
            #[cfg(feature = "devtools")]
            {
                self.command_failed |= !accepted;
            }
            self.message = (!accepted).then_some("操作暂不可用，请重试");
            cx.notify();
        }
    }
}
