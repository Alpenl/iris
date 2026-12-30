//! The window owns input and presentation, while Player accepts or rejects
//! each observation. No platform, media or file work is started by render().
use crate::{platform, startup};
use futures::{FutureExt, future::Shared};
use gpui::{Context, Entity, FocusHandle, PathPromptOptions, Task, Window};
use iris_app::{Action, LoadId, OpenRequest, Phase, Player};
use iris_media::{Error, Playback};
use std::{cell::RefCell, rc::Rc};

#[cfg(feature = "devtools")]
use std::path::PathBuf;

mod account;
mod controls;
use controls::inputs;
mod culling;
mod details;
mod devices;
mod document;
mod feed;
mod feedback;
mod gallery;
mod input;
mod jump;
mod kit;
mod lyrics;
mod media_keys;
mod output;
mod palette;
mod photo;
mod plugins;
#[path = "../progress/view.rs"]
mod progress_view;
#[cfg(all(feature = "devtools", iris_native_video_probe))]
mod seek_probe;
mod semantic_control;
mod shortcuts;
mod skip;
mod sources;
mod speed;
mod study;
mod subtitles;
mod video;
mod window_placement;
mod windows;
mod workspaces;
pub(crate) use window_placement::{Layout, LayoutState};

pub use windows::launch;

const TIMELINE_HEIGHT: f32 = 20.;
const TRANSPORT_HEIGHT: f32 = 36.;
const TEXT: u32 = 0xe5e6e8;
const SECONDARY: u32 = 0x9c9ea4;
const ACCENT: u32 = 0xeb713f;
const LINE: u32 = 0x303238;
const HOVER: u32 = 0x272a30;
pub(super) const PPTX_DISABLED: &str =
    "未启用 PPTX 转换，原件已保留。可在原应用中导出 PDF 后再打开。";

/// Host-owned binding between an open PDF document and the verified, enabled,
/// user-granted viewer plugin session that authorized it.
pub(in crate::ui) struct PluginLease {
    pub(in crate::ui) profile: (u64, u64),
    pub(in crate::ui) owner: iris_plugin_host::manifest::Registration,
    pub(in crate::ui) selected: iris_plugin_host::install::SelectedRelease,
    pub(in crate::ui) session: iris_plugin_host::session::SessionId,
    pub(in crate::ui) scope: iris_plugin_host::grants::Scope,
    pub(in crate::ui) access: iris_plugin_host::grants::Access,
    pub(in crate::ui) binding: iris_plugin_host::grants::Binding,
    pub(in crate::ui) expires: std::time::Instant,
}

#[cfg(feature = "devtools")]
pub(crate) type Probe = fn(&Entity<Desktop>, &mut Window, &mut gpui::App, PathBuf);

type Shutdown = Shared<Task<Result<(), Error>>>;

pub(crate) struct Desktop {
    reference: Option<windows::Reference>,
    mode: startup::Mode,
    appearance: kit::Appearance,
    workspace: workspaces::Workspace,
    profile: Option<crate::profile::ProfileClient>,
    history: Option<Rc<RefCell<crate::progress::History>>>,
    tracking: Option<crate::progress::Tracking>,
    target: Option<iris_app::resume::Target>,
    progress_cancel: Option<iris_base::rt::CancelToken>,
    skip: Option<skip::Binding>,
    placement: window_placement::Placement,
    pub(crate) player: Player,
    media: Option<Playback>,
    route: iris_media::AudioRoute,
    device_controls: Option<devices::Controls>,
    #[cfg(feature = "devtools")]
    pub(crate) toggles: u32,
    #[cfg(feature = "devtools")]
    pub(crate) command_failed: bool,
    #[cfg(all(feature = "devtools", iris_native_video_probe))]
    seek_trial: Option<seek_probe::Trial>,
    pub(crate) retiring: Option<Shutdown>,
    pub(crate) video: platform::Video,
    recovery: Option<video::Recovery>,
    decoding: video::Decoding,
    colors: video::color::Colors,
    photo: photo::Photo,
    title: String,
    message: Option<&'static str>,
    choosing: bool,
    inputs: inputs::Inputs,
    culling: culling::Culling,
    details: details::Details,
    document: Option<document::Document>,
    sources: Option<sources::Panel>,
    source_playback: Option<sources::Playing>,
    remote_queue: sources::RemoteQueue,
    gallery: gallery::Gallery,
    plugin_center: Entity<plugins::PluginCenter>,
    contributions: plugins::Contributions,
    script_window_id: u64,
    script_load_gen: u64,
    script_panel_generation: u64,
    script_panel: Option<plugins::ScriptPanel>,
    script_bookmarks: Vec<std::time::Duration>,
    study: study::Study,
    #[cfg(feature = "devtools")]
    plugin_examples: Option<Entity<plugins::PluginCenter>>,
    plugins: Option<plugins::Panel>,
    viewer_picker: Option<plugins::viewers::Picker>,
    viewer_bookmark: Option<plugins::viewers::Bookmark>,
    palette: Option<palette::Palette>,
    palette_focus: FocusHandle,
    keymap: iris_app::shortcuts::Keymap,
    shortcut_keys: shortcuts::WindowKeys,
    pub(crate) focus: FocusHandle,
    pub(crate) open_focus: FocusHandle,
    pub(crate) toggle_focus: FocusHandle,
    jump: Option<jump::Jump>,
    timeline: controls::Timeline,
    volume_focus: FocusHandle,
    speed: speed::Speed,
    speed_focus: FocusHandle,
    audio_controls: controls::AudioControls,
    audio_output: output::OutputPanel,
    subtitles: subtitles::Subtitles,
    lyrics: lyrics::Lyrics,
    screen_focus: FocusHandle,
    help_focus: FocusHandle,
    feedback: Option<feedback::Feedback>,
    feed: Option<feed::Panel>,
    diagnostics: iris_app::diagnostics::Diagnostics,
    new_window_focus: FocusHandle,
}

impl Desktop {
    fn new(
        mode: startup::Mode,
        profile: Option<crate::profile::ProfileClient>,
        history: Option<Rc<RefCell<crate::progress::History>>>,
        plugin_center: Entity<plugins::PluginCenter>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let appearance = kit::install_fonts(cx);
        let device_controls = devices::Controls::for_window(mode, profile.as_ref(), cx);
        let (keymap, route) = device_controls
            .as_ref()
            .and_then(devices::Controls::restore)
            .unwrap_or_default();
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
                view.shortcut_keys.clear();
                view.stop_slideshow(window, cx);
                view.gallery.cancel_drag(cx);
                view.cancel_speed(cx);
                view.photo.release(cx);
            }
        })
        .detach();
        cx.observe_window_visibility(window, |view, visibility, window, cx| {
            view.gallery
                .preview_visibility(visibility.is_visible(), window, cx);
            if !visibility.is_visible() {
                view.shortcut_keys.clear();
                view.stop_slideshow(window, cx);
                view.gallery.cancel_drag(cx);
                view.cancel_speed(cx);
                view.cancel_preview(cx);
                view.photo.release(cx);
            }
            if let Some(media) = &view.media {
                media.set_visible(visibility.is_visible());
            }
        })
        .detach();
        cx.observe_window_bounds(window, |view, _, cx| view.gallery.cancel_drag(cx))
            .detach();
        let video = platform::Video::attach(window, cx);
        let timeline = controls::Timeline::new(window, cx);
        let placement = window_placement::Placement::new(mode, window, cx);
        let script_window_id = plugin_center.update(cx, |center, _| center.allocate_window_id());
        let tab = |index| cx.focus_handle().tab_index(index).tab_stop(true);
        Self {
            reference: None,
            mode,
            appearance,
            workspace: workspaces::Workspace::new(cx),
            profile,
            history,
            tracking: None,
            target: None,
            progress_cancel: None,
            skip: None,
            placement,
            player: Player::default(),
            media: None,
            device_controls,
            route,
            #[cfg(feature = "devtools")]
            toggles: 0,
            #[cfg(feature = "devtools")]
            command_failed: false,
            #[cfg(all(feature = "devtools", iris_native_video_probe))]
            seek_trial: None,
            retiring: None,
            video,
            recovery: None,
            decoding: video::Decoding::default(),
            colors: video::color::Colors::default(),
            photo: photo::Photo::default(),
            title: String::new(),
            message: None,
            choosing: false,
            inputs: inputs::Inputs::new(cx),
            culling: Default::default(),
            details: details::Details::default(),
            document: None,
            sources: None,
            source_playback: None,
            remote_queue: sources::RemoteQueue::default(),
            gallery: gallery::Gallery::new(cx),
            plugin_center,
            contributions: Default::default(),
            script_window_id,
            script_load_gen: 1,
            script_panel_generation: 0,
            script_panel: None,
            script_bookmarks: Vec::new(),
            study: Default::default(),
            #[cfg(feature = "devtools")]
            plugin_examples: None,
            plugins: None,
            viewer_picker: None,
            viewer_bookmark: None,
            palette: None,
            palette_focus: tab(24),
            keymap,
            shortcut_keys: Default::default(),
            focus,
            open_focus: tab(0),
            toggle_focus: tab(1),
            jump: None,
            timeline,
            volume_focus: tab(4),
            speed: speed::Speed::default(),
            speed_focus: tab(5),
            audio_controls: controls::AudioControls::new(cx),
            audio_output: output::OutputPanel::new(cx),
            subtitles: subtitles::Subtitles::new(cx),
            lyrics: lyrics::Lyrics::new(cx),
            screen_focus: tab(7),
            help_focus: tab(11),
            feedback: None,
            feed: None,
            diagnostics: feedback::diagnostics(mode),
            new_window_focus: tab(12),
        }
    }

    pub(super) fn live_playback(&self) -> bool {
        self.source_playback
            .as_ref()
            .is_some_and(sources::Playing::live)
    }

    fn modal_open(&self) -> bool {
        self.study.is_open() || self.non_study_modal_open()
    }

    fn non_study_modal_open(&self) -> bool {
        self.jump.is_some()
            || self.culling.is_open()
            || self.details.is_open()
            || self.marker_panel_open()
            || self.document.is_some()
            || self.sources.is_some()
            || self.feedback.is_some()
            || self.feed.is_some()
            || self.palette.is_some()
            || self.plugins.is_some()
            || self.viewer_picker.is_some()
            || self.subtitles.is_open()
            || self.speed.menu.is_some()
            || self.audio_controls.is_open()
            || self.audio_output.is_open()
    }

    fn retire(&mut self, cx: &mut Context<Self>) {
        if !self
            .recovery
            .as_ref()
            .is_some_and(|r| r.starting(&self.player))
        {
            self.recovery = None;
        }
        let source = self.source_playback.take().map(sources::Playing::retire);
        self.release_contributions(cx);
        self.retire_study();
        self.details.clear();
        self.reset_progress();
        self.audio_output = output::OutputPanel::new(cx);
        self.subtitles.clear();
        self.shortcut_keys.clear();
        self.gallery.cancel_drag(cx);
        self.timeline.clear();
        self.speed.retire();
        if let Some(media) = self.media.take() {
            media.cancel();
            let earlier = self.retiring.take();
            let shutdown = cx.background_executor().spawn(async move {
                let result = media.shutdown();
                drop(source);
                result
            });
            // A progress checkpoint can own foreground-only state. Join its
            // receipt here while the actual media shutdown runs off the UI.
            self.retiring = Some(
                cx.spawn(async move |_, _| {
                    let result = shutdown.await;
                    if let Some(done) = earlier {
                        done.await?;
                    }
                    result
                })
                .shared(),
            );
        }
    }

    fn stop(&mut self, cx: &mut Context<Self>) -> bool {
        if self.player.phase() == Phase::Closed {
            return false;
        }
        self.finish_progress(cx);
        if !self.player.close() {
            return false;
        }
        self.diagnostics.close();
        self.inputs.stop();
        self.gallery.retire_slideshow();
        self.close_feed(cx);
        self.transport_detach(cx);
        self.close_references(cx);
        self.gallery.cancel_previews();
        self.gallery.album = None;
        self.release_document(cx);
        self.sources = None;
        self.remote_queue.clear();
        self.palette = None;
        self.release_workspace(cx);
        self.release_script_panel(cx);
        let script_window = self.script_window_id;
        self.plugin_center
            .update(cx, |center, _| center.close_window(script_window));
        self.release_viewer(cx);
        self.plugins = None;
        #[cfg(feature = "devtools")]
        {
            self.plugin_examples = None;
        }
        self.feedback = None;
        self.jump = None;
        self.retire(cx);
        true
    }

    pub(crate) fn request_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.revoke_culling(window, cx);
        self.revoke_study(window, cx);
        self.close_script_panel(window, cx);
        self.close_document(window, cx);
        self.gallery.preview_visibility(false, window, cx);
        self.close_placement(window, cx);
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
        self.gallery.cancel_drag(cx);
        self.stop_slideshow(window, cx);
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
        self.dismiss_palette(window, cx);
        self.revoke_culling(window, cx);
        self.revoke_study(window, cx);
        self.script_load_gen = self.script_load_gen.saturating_add(1).max(1);
        let script_window = self.script_window_id;
        let script_load = self.script_load_gen;
        self.plugin_center.update(cx, |center, _| {
            center.advance_media_load(script_window, script_load)
        });
        self.check_script_panel(window, cx);
        if !self.gallery.slideshow_loaded(request.id()) {
            self.stop_slideshow(window, cx);
        }
        self.photo.prepare(same_album);
        self.retire(cx);
        self.details.authorize_photo(request, self.mode);
        self.decoding = video::Decoding::default();
        self.colors = video::color::Colors::new(request.id());
        self.subtitles = subtitles::Subtitles::new(cx);
        self.lyrics = lyrics::Lyrics::new(cx);
        self.audio_controls = controls::AudioControls::new(cx);
        self.jump = None;
        // UIA actions belong to this load. Reopening the same file must
        // not let an old play button or speed menu control the new player.
        self.toggle_focus = cx
            .focus_handle()
            .tab_index(self.toggle_focus.tab_index)
            .tab_stop(true);
        self.speed_focus = cx
            .focus_handle()
            .tab_index(self.speed_focus.tab_index)
            .tab_stop(true);
        self.video.clear(window);
        self.message = None;
        self.placement_media(window, cx);
        self.title = startup::file_title(request.path());
        // A modal or a gallery selection retains focus during automatic advancement.
        if !self.modal_open()
            && !self.gallery.focused(window)
            && !self.gallery.slideshow_focused(window)
        {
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
        if !self.source_delivery(id, window, cx) {
            return;
        }
        let (notify, wake) = async_channel::bounded(1);
        let mut levels = request.levels();
        levels.muted |= self.reference_mode().preview();
        let notify = move || {
            let _ = notify.try_send(());
        };
        let path = request.path().to_owned();
        let opened = if let Some(recovery) = self.recovery.as_mut() {
            recovery
                .take(id)
                .ok_or(Error::Open)
                .and_then(|ticket| ticket.start(id, path, levels, self.route, notify))
        } else {
            Playback::start_with_output(
                id,
                path,
                levels,
                iris_media::PlaybackOptions {
                    video: self.video.output(),
                    audio: self.route,
                    input: self
                        .source_playback
                        .as_ref()
                        .map(sources::Playing::kind)
                        .unwrap_or_default(),
                },
                notify,
            )
        };
        match opened {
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
        if !self.player.is_current(id) {
            return;
        }
        self.finish_progress(cx);
        let restoring = self
            .recovery
            .as_ref()
            .is_some_and(|r| r.starting(&self.player));
        if self.player.failed(id) {
            self.transport_retired(id, cx);
            self.diagnostics
                .record_error(iris_app::diagnostics::Fault::Open);
            self.dismiss_palette(window, cx);
            self.revoke_culling(window, cx);
            self.revoke_study(window, cx);
            self.retire(cx);
            self.audio_controls.dismiss(window, cx);
            self.jump = None;
            self.video.clear(window);
            self.placement_media(window, cx);
            self.message = Some(if restoring {
                self.appearance.label(
                    "无法恢复中断位置，请重新选择原文件。",
                    "Could not restore the interrupted video. Select the original file again.",
                )
            } else {
                "无法播放此文件，请检查文件是否完整或选择其他文件"
            });
            if !self.modal_open()
                && !self.gallery.focused(window)
                && !self.gallery.slideshow_focused(window)
            {
                window.focus(&self.open_focus, cx);
            }
            self.slideshow_frame(id, window, cx);
            cx.notify();
        }
    }

    fn receive(&mut self, id: LoadId, window: &mut Window, cx: &mut Context<Self>) {
        if !self.source_delivery(id, window, cx) {
            return;
        }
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
            Err(Error::ImageProfile) => {
                self.failed(id, window, cx);
                self.message = Some(self.appearance.label(
                    "无法读取图片的 ICC 色彩配置，请选择其他图片",
                    "Cannot read the embedded ICC color profile. Choose another image.",
                ));
                return;
            }
            Err(Error::ImageLimit) => {
                self.failed(id, window, cx);
                self.message = Some(self.appearance.label(
                    "图片超出预览限制，请选择较小的图片",
                    "Image exceeds the preview size limit. Choose a smaller image.",
                ));
                return;
            }
            Err(Error::ImageUnsupported) => {
                self.failed(id, window, cx);
                self.message = Some(self.appearance.label(
                    "暂不支持预览此图片格式（支持 PNG/JPEG/WebP/GIF/APNG/TIFF 与含内嵌预览的 DNG），可继续浏览其他文件",
                    "This image format is not supported for bounded preview (supported: PNG, JPEG, WebP, GIF, APNG, TIFF, and DNG with embedded preview). You can continue browsing other items.",
                ));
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
        let previous_phase = self.player.phase();
        if !self.player.observe(update.id, update.state) {
            return;
        }
        if previous_phase == Phase::Opening {
            if self.recovery.take().is_some() && self.message.is_none() {
                self.message = Some(self.appearance.label(
                    "已在中断处暂停，按空格继续播放。",
                    "Paused at the interruption. Press Space to continue.",
                ));
            }
            self.diagnostics
                .record_usage(iris_app::diagnostics::Metric::Open);
        }
        let promoted = self.confirm_reference(id, &update.receipts);
        self.observe_progress(&update.receipts, cx);
        self.transport_observed(id, &update.receipts, cx);
        if (previous_phase != Phase::Playing || promoted)
            && self.player.phase() == Phase::Playing
            && !update.state.still_image
        {
            self.started_playing(id, window, cx);
        }
        self.observe_details(&update, window, cx);
        self.observe_lyrics(&update);
        self.observe_output(id, &update.output, &update.receipts, window, cx);
        self.observe_video_controls(id, &update.receipts, window, cx);
        self.observe_subtitles(id, update.subtitles, window, cx);
        self.study_tick(&update.receipts, cx);
        self.transcript_tick(&update.receipts, window, cx);
        self.observe_plugin_playback(id, &update.receipts, cx);
        if self.player.state().duration != previous_duration {
            if previous_duration.is_none() {
                // The mounted clock and slider need fresh focus and AX identities.
                self.timeline = controls::Timeline::new(window, cx);
            } else {
                // A load can lose its approved clock and later regain the
                // same duration. Retire invalid leases on the first change.
                self.check_contributions(window, cx);
                self.timeline.clear();
            }
        }
        self.observe_timeline(update.timeline, cx);
        self.check_audio_panel(window, cx);
        if (update.state.paused || update.state.ended) && self.speed.is_holding() {
            self.cancel_speed(cx);
        }
        for receipt in update.receipts {
            #[cfg(all(feature = "devtools", iris_native_video_probe))]
            if let Some(trial) = &mut self.seek_trial {
                trial.meter.observe(receipt, trial.meter.elapsed());
            }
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
                Action::Subtitle(_) => "未能更改字幕，请重试",
                Action::Hwdec(_) => self.appearance.label(
                    "解码设置未确认，请检查实际解码方式",
                    "Decoder change unconfirmed. Check the active decoder.",
                ),
                Action::Deinterlace(_) => self.appearance.label(
                    "去隔行设置未确认，请尝试其他选项",
                    "Deinterlace change unconfirmed. Try another mode.",
                ),
                Action::VideoAdjust(_) => self.appearance.label(
                    "视频色彩调整未确认，请核对当前数值",
                    "Video color adjustment unconfirmed. Check the current values.",
                ),
                Action::AudioOutput(_) | Action::AudioEffects { .. } => {
                    "未能确认音频输出，请检查设备或设置"
                }
                Action::Volume(_)
                | Action::VolumeBoost(_)
                | Action::Mute(_)
                | Action::AudioDelayMs(_) => "未能确认音频设置，请重试",
                _ => "未能执行此操作，可继续播放",
            });
        }
        if update.state.still_image {
            self.photo.mount(id, update.frame.as_ref(), cx);
            if update.state.animation_failed {
                self.message = Some(self.appearance.label(
                    "动图已停止，保留最后一帧",
                    "Animation stopped. Keeping the last frame.",
                ));
                if self.toggle_focus.is_focused(window) {
                    window.focus(&self.focus, cx);
                }
            }
        }
        if let Some(frame) = update.frame {
            match self.video.present(frame, update.video, window) {
                Ok(()) => {}
                Err(Error::Surface) => return self.surface_lost(window, cx),
                Err(_) => return self.failed(id, window, cx),
            }
        }
        self.slideshow_frame(id, window, cx);
        self.placement_media(window, cx);
        if let Some(action) = self.player.advance_on_eof(id) {
            self.dispatch_queue(action, false, window, cx);
        }
        cx.notify();
    }

    pub(crate) fn perform(&mut self, action: Action, cx: &mut Context<Self>) {
        let _ = self.perform_with_link(action, None, cx);
    }

    fn perform_with_link(
        &mut self,
        action: Action,
        link: Option<study::TranscriptLink<'_>>,
        cx: &mut Context<Self>,
    ) -> Option<iris_app::Command> {
        let action = windows::configured_action(self.mode, action, self.player.state(), cx);
        let state = self.player.state();
        if self.player.phase() == Phase::Closed
            || (state.still_image && !(state.can_toggle_animation() && action == Action::Toggle))
            || (matches!(action, Action::VideoAdjust(_)) && !self.permits_color(action))
            || link
                .as_ref()
                .is_some_and(|click| !click.permits(self, action, cx))
        {
            return None;
        }
        if self.modal_open() || self.choosing {
            match action {
                Action::Seek(_) if link.is_some() => {}
                // The queue consumes EOF once. Keep its automatic loop running
                // while a dialog owns input. The play button sends Toggle.
                Action::Replay if self.player.phase() == Phase::Ended => {}
                Action::PitchCorrection(_) if self.speed.menu.is_some() => {}
                Action::Subtitle(_) if self.subtitles.is_open() => {}
                Action::Hwdec(_) | Action::Deinterlace(_) if self.permits_decode(action) => {}
                Action::VideoAdjust(_) => {}
                Action::AudioOutput(_) | Action::AudioEffects { .. }
                    if self.audio_output.is_open() => {}
                Action::VolumeBoost(_) | Action::AudioDelayMs(_)
                    if self.audio_controls.is_open() => {}
                _ => return None,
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
            let mut sent = None;
            let accepted = self.player.submit(action, |command| {
                #[cfg(all(feature = "devtools", iris_native_video_probe))]
                if let Some(trial) = &mut self.seek_trial
                    && trial.meter.queue(command)
                {
                    sent = Some(command);
                    return true;
                }
                if media.send(command).is_err() {
                    return false;
                }
                sent = Some(command);
                true
            });
            if accepted && let Some(command) = sent {
                self.study_seek(command);
                self.audio_output.submitted(command);
                self.decoding.submitted(command);
                self.colors.submitted(command);
                self.submitted_progress(command, action);
                if action != Action::Replay && self.reference_mode().claims(command.action()) {
                    self.transport_submitted(command, cx);
                }
            }
            #[cfg(feature = "devtools")]
            {
                self.command_failed |= !accepted;
            }
            if accepted && matches!(action, Action::SpeedPercent(_)) {
                self.speed.supersede();
            }
            self.message = (!accepted).then_some("操作暂不可用，请重试");
            cx.notify();
            return sent.filter(|_| accepted);
        }
        None
    }
}
