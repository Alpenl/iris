//! The window owns input and presentation, while Player accepts or rejects
//! each observation. No platform, media or file work is started by render().
use crate::{platform, startup};
use futures::{FutureExt, future::Shared};
use gpui::{App, Context, FocusHandle, PathPromptOptions, Task, Window};
use iris_app::{Action, LoadId, OpenRequest, Phase, Player};
use iris_media::{Error, Playback};

#[cfg(feature = "devtools")]
use std::path::PathBuf;

mod controls;
use controls::inputs;
mod feedback;
mod input;
mod jump;
mod photo;
mod speed;
mod video;
mod windows;

pub use windows::launch;

const TEXT: u32 = 0xe5e6e8;
const SECONDARY: u32 = 0x9c9ea4;
const ACCENT: u32 = 0xeb713f;
const LINE: u32 = 0x303238;
const HOVER: u32 = 0x272a30;

#[cfg(feature = "devtools")]
pub(crate) type Probe = fn(&gpui::Entity<Desktop>, &mut Window, &mut App, PathBuf);

type Shutdown = Shared<Task<Result<(), Error>>>;

pub(crate) struct Desktop {
    mode: startup::Mode,
    pub(crate) player: Player,
    media: Option<Playback>,
    #[cfg(feature = "devtools")]
    pub(crate) toggles: u32,
    #[cfg(feature = "devtools")]
    pub(crate) command_failed: bool,
    pub(crate) retiring: Option<Shutdown>,
    pub(crate) video: platform::Video,
    photo: photo::Photo,
    title: String,
    message: Option<&'static str>,
    choosing: bool,
    inputs: inputs::Inputs,
    pub(crate) focus: FocusHandle,
    pub(crate) open_focus: FocusHandle,
    pub(crate) toggle_focus: FocusHandle,
    jump: Option<jump::Jump>,
    timeline: controls::Timeline,
    volume_focus: FocusHandle,
    speed: speed::Speed,
    speed_focus: FocusHandle,
    audio_controls: controls::AudioControls,
    screen_focus: FocusHandle,
    help_focus: FocusHandle,
    feedback: Option<feedback::Feedback>,
    new_window_focus: FocusHandle,
}

impl Desktop {
    fn new(mode: startup::Mode, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        let handle = cx.weak_entity();
        window.on_window_should_close(cx, move |window, cx| {
            // Veto native close until the media thread has actually stopped.
            handle
                .update(cx, |view, cx| view.request_close(window, cx))
                .is_err()
        });
        cx.observe_window_activation(window, |view, window, cx| {
            if !window.is_window_active() {
                view.cancel_speed(cx);
                view.photo.release(cx);
            }
        })
        .detach();
        cx.observe_window_visibility(window, |view, visibility, _, cx| {
            if !visibility.is_visible() {
                view.cancel_speed(cx);
                view.cancel_preview(cx);
                view.photo.release(cx);
            }
            if let Some(media) = &view.media {
                media.set_visible(visibility.is_visible());
            }
        })
        .detach();
        let video = platform::Video::attach(window, cx);
        let timeline = controls::Timeline::new(window, cx);
        let tab = |index| cx.focus_handle().tab_index(index).tab_stop(true);
        Self {
            mode,
            player: Player::default(),
            media: None,
            #[cfg(feature = "devtools")]
            toggles: 0,
            #[cfg(feature = "devtools")]
            command_failed: false,
            retiring: None,
            video,
            photo: photo::Photo::default(),
            title: String::new(),
            message: None,
            choosing: false,
            inputs: inputs::Inputs::new(cx),
            focus,
            open_focus: tab(0),
            toggle_focus: tab(1),
            jump: None,
            timeline,
            volume_focus: tab(4),
            speed: speed::Speed::default(),
            speed_focus: tab(5),
            audio_controls: controls::AudioControls::new(cx),
            screen_focus: tab(7),
            help_focus: tab(11),
            feedback: None,
            new_window_focus: tab(12),
        }
    }

    fn modal_open(&self) -> bool {
        self.jump.is_some()
            || self.feedback.is_some()
            || self.speed.menu.is_some()
            || self.audio_controls.is_open()
    }

    fn retire(&mut self, cx: &App) {
        self.timeline.clear();
        self.speed.retire();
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

    fn stop(&mut self, cx: &App) -> bool {
        if !self.player.close() {
            return false;
        }
        self.inputs.request();
        self.retire(cx);
        true
    }

    pub(crate) fn request_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.stop(cx) {
            return;
        }
        self.audio_controls.dismiss(window, cx);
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
                    view.feedback = None;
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

    fn choose(&mut self, directories: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.choosing || self.modal_open() || self.player.phase() == Phase::Closed {
            return;
        }
        self.cancel_speed(cx);
        self.cancel_preview(cx);
        self.choosing = true;
        let request = self.inputs.request();
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: !directories,
            directories,
            multiple: true,
            prompt: Some("打开".into()),
        });
        cx.spawn_in(window, async move |view, cx| {
            let result = picked.await;
            let _ = view.update_in(cx, |view, window, cx| {
                view.choosing = false;
                if !view.inputs.current(request) || view.player.phase() == Phase::Closed {
                    return;
                }
                match result {
                    Ok(Ok(Some(paths))) if !paths.is_empty() => {
                        view.prepare_inputs(startup::Selection::Paths(paths), window, cx);
                    }
                    Ok(Ok(_)) => cx.notify(),
                    _ => {
                        view.message = Some("无法打开文件选择器");
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    fn prepare_request(
        &mut self,
        request: &OpenRequest,
        same_album: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.photo.prepare(same_album);
        self.retire(cx);
        self.audio_controls = controls::AudioControls::new(cx);
        self.jump = None;
        // A retained accessibility action from the old file must not open
        // the next session's speed menu.
        self.speed_focus = cx
            .focus_handle()
            .tab_index(self.speed_focus.tab_index)
            .tab_stop(true);
        self.video.clear(window);
        self.message = None;
        self.title = startup::file_title(request.path());
        // Automatic advancement must not steal focus from a feedback draft.
        if self.feedback.is_none() {
            window.focus(&self.focus, cx);
        }
        cx.notify();
    }

    fn start_request(&mut self, request: OpenRequest, window: &mut Window, cx: &mut Context<Self>) {
        let id = request.id();
        if !self.player.is_current(id) {
            return;
        }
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
            request.levels(),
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
            self.audio_controls.dismiss(window, cx);
            self.jump = None;
            self.video.clear(window);
            self.message = Some("无法播放此文件，请检查文件是否完整或选择其他文件");
            if self.feedback.is_none() {
                window.focus(&self.open_focus, cx);
            }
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
            Err(Error::ImageLimit) => {
                self.failed(id, window, cx);
                self.message = Some("图片超出预览限制，请选择较小的图片");
                return;
            }
            Err(Error::Audio) => {
                self.failed(id, window, cx);
                self.message = Some("无法输出音频，请检查音频设备后重新打开");
                return;
            }
            Err(_) => return self.failed(id, window, cx),
        };
        let previous_duration = self.player.state().duration;
        if !self.player.observe(update.id, update.state) {
            return;
        }
        if self.player.state().duration != previous_duration {
            if previous_duration.is_none() {
                // The mounted clock and slider need fresh focus and AX identities.
                self.timeline = controls::Timeline::new(window, cx);
            } else {
                self.timeline.clear();
            }
        }
        self.check_audio_panel(window, cx);
        if (update.state.paused || update.state.ended) && self.speed.is_holding() {
            self.cancel_speed(cx);
        }
        for receipt in update.receipts {
            if self.player.settle(receipt) {
                self.restore_speed(cx);
            }
            let iris_app::Receipt::Rejected(command) = receipt else {
                continue;
            };
            let action = command.action();
            #[cfg(feature = "devtools")]
            {
                self.command_failed = true;
            }
            self.message = Some(match action {
                Action::CycleAudio | Action::SelectAudio(_) => "未能确认音轨切换，请重新选择",
                Action::Volume(_)
                | Action::VolumeBoost(_)
                | Action::Mute(_)
                | Action::AudioDelayMs(_) => "未能确认音频设置，请重试",
                _ => "未能执行此操作，可继续播放",
            });
        }
        if update.state.still_image {
            self.photo.mount(id, update.frame.as_ref(), cx);
        }
        if let Some(frame) = update.frame {
            match self.video.present(frame, update.video, window) {
                Ok(()) => {}
                Err(Error::Surface) => return self.surface_lost(window, cx),
                Err(_) => return self.failed(id, window, cx),
            }
        }
        if let Some(action) = self.player.advance_on_eof(id) {
            self.queue_action(action, window, cx);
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
        if self.player.phase() == Phase::Closed || self.player.state().still_image {
            return;
        }
        if self.modal_open() || self.choosing {
            match action {
                // The queue consumes EOF once. Keep its automatic loop running
                // while a dialog owns input. The play button sends Toggle.
                Action::Replay if self.player.phase() == Phase::Ended => {}
                Action::PitchCorrection(_) if self.speed.menu.is_some() => {}
                Action::VolumeBoost(_) | Action::AudioDelayMs(_)
                    if self.audio_controls.is_open() => {}
                _ => return,
            }
        }
        if matches!(
            action,
            Action::Seek(_)
                | Action::SeekBy(_)
                | Action::FrameBack
                | Action::FrameForward
                | Action::PrevChapter
                | Action::NextChapter
                | Action::CycleAudio
                | Action::SelectAudio(_)
                | Action::Toggle
                | Action::Replay
        ) {
            self.cancel_preview(cx);
        }
        if matches!(
            action,
            Action::Toggle | Action::FrameBack | Action::FrameForward
        ) {
            self.cancel_speed(cx);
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
            if accepted && matches!(action, Action::SpeedPercent(_)) {
                self.speed.supersede();
            }
            self.message = (!accepted).then_some("操作暂不可用，请重试");
            cx.notify();
        }
    }
}
