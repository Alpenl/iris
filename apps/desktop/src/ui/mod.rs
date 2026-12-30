//! The window owns input and presentation, while Player accepts or rejects
//! each observation. No platform, media or file work is started by render().
use crate::{platform, startup};
use futures::{FutureExt, future::Shared};
use gpui::{
    Context, Div, Entity, FocusHandle, FontWeight, MouseButton, PathPromptOptions, Role,
    SharedString, Stateful, Task, Window, div, prelude::*, px, rgb, rgba,
};
use iris_app::{Action, LoadId, OpenRequest, Phase, Player, shortcuts::Command as ShortcutCommand};
use iris_media::{Error, Playback};
use kit::{Glyph, IconSize, ThemeTokens};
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

struct EmptyCta<'a> {
    id: &'static str,
    label: &'static str,
    glyph: Glyph,
    accent_icon: bool,
    key: Option<SharedString>,
    focus: &'a FocusHandle,
}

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
    parent_title: Option<String>,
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
    empty_folder_focus: FocusHandle,
    empty_sources_focus: FocusHandle,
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
            parent_title: None,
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
            empty_folder_focus: tab(1),
            empty_sources_focus: tab(2),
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
        self.parent_title = None;
        self.retire(cx);
        true
    }

    pub(crate) fn request_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        input::forget_window_appearance(window, cx);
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
        self.parent_title = request
            .path()
            .parent()
            .map(startup::file_title)
            .filter(|name| !name.is_empty());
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

    fn key_hint(&self, command: ShortcutCommand) -> Option<SharedString> {
        let keys = self.keymap.keys(command, self.shortcut_content());
        keys.into_iter().next().map(SharedString::from)
    }

    fn activate_open(&mut self, directories: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.hide_chrome(window)
            || self.modal_open()
            || self.choosing
            || self.player.phase() == Phase::Closed
        {
            return;
        }
        self.gallery.cancel_drag(cx);
        self.choose(directories, window, cx);
    }

    fn activate_new_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.hide_chrome(window)
            || self.modal_open()
            || self.choosing
            || self.player.phase() == Phase::Closed
        {
            return;
        }
        self.gallery.cancel_drag(cx);
        self.new_window(window, cx);
    }

    fn titlebar_divider(t: ThemeTokens) -> Div {
        div()
            .flex_none()
            .w(px(1.))
            .h(px(if platform::IS_MACOS { 14. } else { 12. }))
            .bg(t.line)
    }

    fn keycap_pill(key: SharedString, mono: &'static str, t: ThemeTokens) -> Div {
        div()
            .flex_none()
            .px(px(6.))
            .py(px(3.))
            .rounded(t.r_xs)
            .bg(t.badge_bg)
            .border_1()
            .border_color(t.badge_border)
            .font_family(mono)
            .text_size(t.text_xs)
            .line_height(t.text_xs)
            .text_color(t.text_dim)
            .whitespace_nowrap()
            .child(key)
    }

    fn chrome_button<F>(
        id: &'static str,
        label: &'static str,
        focus: &FocusHandle,
        t: ThemeTokens,
        cx: &Context<Self>,
        invoke: F,
    ) -> Stateful<Div>
    where
        F: Fn(&mut Self, &mut Window, &mut Context<Self>) + Clone + 'static,
    {
        kit::command_button(id, label, focus, cx, invoke)
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .gap(px(5.))
            .h(t.icon_hit)
            .min_w(t.icon_hit)
            .px(px(6.))
            .rounded(t.r_sm)
            .border_1()
            .border_color(rgba(0))
            .cursor_pointer()
            .text_size(t.text_sm)
            .text_color(t.text_muted)
            .hover(move |s| s.bg(t.hover).text_color(t.text))
            .active(move |s| s.bg(t.selected).text_color(t.text))
            .focus_visible(move |s| s.border_color(t.accent).bg(t.hover).text_color(t.text))
    }

    fn render_titlebar(
        &self,
        a: kit::Appearance,
        t: ThemeTokens,
        window: &Window,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let phase = self.player.phase();
        let empty = matches!(phase, Phase::Empty | Phase::Failed);
        let width = f32::from(window.viewport_size().width);
        let narrow = kit::compact(width, a);
        let indicator = self
            .mode
            .indicator()
            .or_else(|| self.reference.map(|role| role.indicator(a)));
        let is_safe = self.reference.is_none() && self.mode == startup::Mode::Safe;
        let show_version = self.title.is_empty() && !narrow && indicator.is_none();
        let remote_source = self.source_playback.is_some();
        let folder_label = if remote_source {
            Some(a.label("远程媒体", "Remote").to_owned())
        } else {
            self.parent_title.clone()
        };
        let show_folder = !narrow && width >= 680. && folder_label.is_some();
        let folder_cap = (width * 0.15).clamp(56., 136.);
        let bar_bg = if window.is_fullscreen() {
            t.overlay
        } else {
            t.bg
        };
        let pill_h =
            px((f32::from(t.control_h_sm) - 2.).max(if platform::IS_MACOS { 22. } else { 20. }));

        let drag_area = div()
            .id("titlebar-drag")
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .items_center()
            .gap(t.sp_2)
            .px(px(4.))
            .overflow_hidden()
            .on_mouse_down(MouseButton::Left, |_, window, _| window.start_window_move())
            .when(!narrow || indicator.is_none(), |v| {
                v.child(
                    div()
                        .flex_none()
                        .font_weight(FontWeight::BOLD)
                        .text_size(if platform::IS_MACOS {
                            t.text_lg
                        } else {
                            t.text_md
                        })
                        .text_color(t.text)
                        .whitespace_nowrap()
                        .child("IRIS"),
                )
            })
            .when(show_version, |v| {
                v.child(
                    div()
                        .flex_none()
                        .px(px(5.))
                        .py(px(3.))
                        .rounded(t.r_sm)
                        .bg(t.surface)
                        .border_1()
                        .border_color(t.line)
                        .font_family(a.mono())
                        .text_size(t.text_xs)
                        .line_height(t.text_xs)
                        .text_color(t.text_dim)
                        .whitespace_nowrap()
                        .child(concat!("v", env!("CARGO_PKG_VERSION"))),
                )
            })
            .when_some(indicator, |v, label| {
                let (full, short) = if self.reference.is_some() {
                    (label, label)
                } else if is_safe {
                    (
                        a.label(label, "Safe mode (playback only)"),
                        a.label("安全模式", "Safe mode"),
                    )
                } else {
                    (
                        a.label(label, "Private window (experimental)"),
                        a.label("隐私窗口", "Private"),
                    )
                };
                let (pill_bg, pill_border, pill_fg) = if is_safe {
                    (t.danger_tint, t.danger, t.danger)
                } else {
                    (t.accent_tint, t.accent, t.accent)
                };
                v.child(
                    div()
                        .id("launch-mode")
                        .accessibility_id("launch-mode")
                        .role(Role::Status)
                        .aria_label(full)
                        .flex_none()
                        .h(pill_h)
                        .px(px(7.))
                        .rounded(t.r_md)
                        .bg(pill_bg)
                        .border_1()
                        .border_color(pill_border)
                        .flex()
                        .items_center()
                        .gap(px(5.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_size(t.text_xs)
                        .text_color(pill_fg)
                        .whitespace_nowrap()
                        .when(is_safe, |p| {
                            p.child(kit::icons::render(Glyph::Info, IconSize::Sm, pill_fg, t))
                        })
                        .when(!is_safe, |p| {
                            p.child(div().flex_none().size(px(5.)).rounded(t.r_pill).bg(pill_fg))
                        })
                        .child(if narrow { short } else { full }),
                )
            })
            .when(!self.title.is_empty(), |v| {
                v.child(Self::titlebar_divider(t)).child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .font_family(a.mono())
                        .text_size(t.text_sm)
                        .when(show_folder, |bc| {
                            let folder = folder_label.unwrap_or_default();
                            bc.child(
                                kit::ellipsis_text(folder)
                                    .flex_shrink_1()
                                    .max_w(px(folder_cap))
                                    .text_color(if remote_source { t.accent } else { t.text_dim }),
                            )
                            .child(div().flex_none().text_color(t.text_faint).child("/"))
                        })
                        .child(
                            kit::ellipsis_text(self.title.clone())
                                .flex_1()
                                .text_color(t.text),
                        ),
                )
            });

        let help_label = a.label("帮助与反馈", "Help and feedback");
        let help_btn = Self::chrome_button(
            "help-feedback",
            help_label,
            &self.help_focus,
            t,
            cx,
            Self::begin_help,
        )
        .when(width >= 520., |b| {
            b.child(kit::icons::render(Glyph::Info, IconSize::Sm, t.text_dim, t))
        })
        .child(if width < 520. {
            "?"
        } else if narrow {
            a.label("帮助", "Help")
        } else {
            help_label
        });

        let open_label = a.label("打开文件", "Open file");
        let new_window_label = a.label("新建窗口", "New window");

        let tools = div()
            .flex_none()
            .flex()
            .items_center()
            .gap(px(if narrow { 2. } else { 4. }))
            .when_some(
                self.video
                    .layout()
                    .filter(|_| !narrow)
                    .and_then(video::status),
                |v, label| {
                    v.child(
                        div()
                            .id("video-geometry")
                            .accessibility_id("video-geometry")
                            .role(Role::Status)
                            .aria_label(format!("{} {label}", a.label("画面", "Video")))
                            .flex_none()
                            .h(pill_h)
                            .px(px(6.))
                            .rounded(t.r_sm)
                            .bg(t.surface)
                            .border_1()
                            .border_color(t.line)
                            .flex()
                            .items_center()
                            .font_family(a.mono())
                            .text_size(t.text_xs)
                            .text_color(t.text_muted)
                            .whitespace_nowrap()
                            .child(label),
                    )
                },
            )
            .when(!empty, |v| {
                v.child(
                    Self::chrome_button(
                        "open",
                        open_label,
                        &self.open_focus,
                        t,
                        cx,
                        |view, window, cx| view.activate_open(false, window, cx),
                    )
                    .px(px(0.))
                    .child(kit::icons::render(
                        Glyph::FolderOpen,
                        IconSize::Md,
                        t.text_muted,
                        t,
                    )),
                )
            })
            .child(self.palette_button(cx))
            .child(help_btn)
            .when(phase != Phase::Closed, |v| {
                v.when(!narrow, |v| v.child(Self::titlebar_divider(t)))
                    .child(
                        Self::chrome_button(
                            "new-window",
                            new_window_label,
                            &self.new_window_focus,
                            t,
                            cx,
                            Self::activate_new_window,
                        )
                        .when(narrow, |b| b.px(px(0.)))
                        .child(kit::icons::render(Glyph::Plus, IconSize::Sm, t.text_dim, t))
                        .when(!narrow, |b| b.child(new_window_label)),
                    )
            });

        div()
            .id("titlebar")
            .flex_none()
            .h(t.titlebar_h)
            .w_full()
            .when(width < 520., |v| v.text_size(t.text_sm))
            .flex()
            .items_center()
            .gap(px(if narrow { 4. } else { 6. }))
            .pl(px(platform::TITLE_INSET))
            .pr(px(10.))
            .bg(bar_bg)
            .border_b_1()
            .border_color(t.line)
            .overflow_hidden()
            .child(self.gallery_button(cx))
            .child(drag_area)
            .child(tools)
    }

    fn render_empty_cta<F>(
        spec: EmptyCta<'_>,
        a: kit::Appearance,
        t: ThemeTokens,
        cx: &Context<Self>,
        invoke: F,
    ) -> Stateful<Div>
    where
        F: Fn(&mut Self, &mut Window, &mut Context<Self>) + Clone + 'static,
    {
        kit::command_button(spec.id, spec.label, spec.focus, cx, invoke)
            .flex_none()
            .whitespace_nowrap()
            .h(t.control_h_md + px(4.))
            .px(t.sp_3)
            .flex()
            .items_center()
            .gap(t.sp_2)
            .rounded(t.r_md)
            .bg(t.surface)
            .border_1()
            .border_color(t.line_strong)
            .text_size(t.text_md)
            .text_color(t.text)
            .cursor_pointer()
            .hover(move |s| s.bg(t.hover).border_color(t.accent))
            .active(move |s| s.bg(t.selected))
            .focus_visible(move |s| s.border_color(t.accent).bg(t.hover))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(kit::icons::render(
                spec.glyph,
                IconSize::Sm,
                if spec.accent_icon {
                    t.accent
                } else {
                    t.text_dim
                },
                t,
            ))
            .child(spec.label)
            .when_some(spec.key, |d, k| d.child(Self::keycap_pill(k, a.mono(), t)))
    }

    fn render_empty_state(
        &self,
        a: kit::Appearance,
        t: ThemeTokens,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let open_file_key = self.key_hint(ShortcutCommand::OpenFile);
        let open_folder_key = self.key_hint(ShortcutCommand::OpenFolder);
        let palette_key = self.key_hint(ShortcutCommand::OpenPalette);
        let emblem_side = px((44. * t.ui_scale).round());
        let emblem_icon = px((20. * t.ui_scale).round());
        let normal_mode = self.mode == startup::Mode::Normal;
        let is_safe = self.mode == startup::Mode::Safe;
        let is_private = self.mode == startup::Mode::Private;

        let cta_row = div()
            .flex()
            .flex_wrap()
            .justify_center()
            .items_center()
            .gap(t.sp_2)
            .child(Self::render_empty_cta(
                EmptyCta {
                    id: "open",
                    label: a.label("打开文件", "Open file"),
                    glyph: Glyph::FolderOpen,
                    accent_icon: true,
                    key: open_file_key,
                    focus: &self.open_focus,
                },
                a,
                t,
                cx,
                |view, window, cx| view.activate_open(false, window, cx),
            ))
            .child(Self::render_empty_cta(
                EmptyCta {
                    id: "empty-open-folder",
                    label: a.label("打开文件夹", "Open folder"),
                    glyph: Glyph::Folder,
                    accent_icon: false,
                    key: open_folder_key,
                    focus: &self.empty_folder_focus,
                },
                a,
                t,
                cx,
                |view, window, cx| view.activate_open(true, window, cx),
            ))
            .when(normal_mode, |row| {
                row.child(Self::render_empty_cta(
                    EmptyCta {
                        id: "empty-manage-sources",
                        label: a.label("管理来源", "Manage sources"),
                        glyph: Glyph::Globe,
                        accent_icon: true,
                        key: None,
                        focus: &self.empty_sources_focus,
                    },
                    a,
                    t,
                    cx,
                    Self::begin_sources,
                ))
            });

        let hint_row = div()
            .flex()
            .flex_wrap()
            .justify_center()
            .items_center()
            .gap(px(6.))
            .text_size(t.text_sm)
            .text_color(t.text_dim)
            .child(kit::icons::render(
                Glyph::Command,
                IconSize::Sm,
                t.text_faint,
                t,
            ))
            .child(a.label("命令面板", "Command palette"))
            .when_some(palette_key, |d, k| {
                d.child(Self::keycap_pill(k, a.mono(), t))
            });

        div()
            .id("empty-state-scroll")
            .size_full()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .child(
                div()
                    .w_full()
                    .flex_none()
                    .my_auto()
                    .px(px(24.))
                    .py(px(20.))
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(14.))
                    .child(
                        div()
                            .relative()
                            .size(emblem_side)
                            .rounded(t.r_md)
                            .bg(t.surface)
                            .border_1()
                            .border_color(t.line_strong)
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(kit::icons::render_px(Glyph::Play, emblem_icon, t.accent))
                            .child(
                                div()
                                    .absolute()
                                    .left_0()
                                    .right_0()
                                    .bottom_0()
                                    .h(px(2.))
                                    .bg(t.accent),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .items_center()
                            .gap(t.sp_1)
                            .child(
                                div()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_size(t.text_lg)
                                    .text_color(t.text)
                                    .child("IRIS"),
                            )
                            .child(
                                div()
                                    .text_size(t.text_md)
                                    .text_color(t.text_dim)
                                    .text_center()
                                    .child(a.label(
                                        "拖入本地媒体或文件夹，或从下方选择入口",
                                        "Drop local media or folders, or choose an entry below",
                                    )),
                            ),
                    )
                    .child(cta_row)
                    .child(hint_row)
                    .when(is_private || is_safe, |d| {
                        let dot = if is_safe { t.danger } else { t.accent };
                        let note = if is_safe {
                            a.label(
                                "安全模式已启用 · 仅播放本地媒体，插件与第三方主题已禁用",
                                "Safe mode active · Local playback only; plugins and third-party themes disabled",
                            )
                        } else {
                            a.label(
                                "隐私窗口 · 本次不写入播放历史、进度或本机诊断",
                                "Private window · History, progress, and local diagnostics are not saved",
                            )
                        };
                        d.child(
                            div()
                                .mt(px(2.))
                                .px(px(10.))
                                .py(t.sp_1)
                                .rounded(t.r_md)
                                .bg(t.surface)
                                .border_1()
                                .border_color(t.line)
                                .flex()
                                .items_center()
                                .gap(px(6.))
                                .text_size(t.text_xs)
                                .text_color(t.text_dim)
                                .child(div().flex_none().size(px(6.)).rounded(t.r_pill).bg(dot))
                                .child(note),
                        )
                    }),
            )
    }

    fn render_stage_status(message: &'static str, active: bool, t: ThemeTokens) -> Stateful<Div> {
        div()
            .id("media-status")
            .accessibility_id("media-status")
            .absolute()
            .top(t.sp_3)
            .max_w(px(560.))
            .px(t.sp_3)
            .py(px(6.))
            .rounded(t.r_md)
            .bg(if active { t.overlay } else { t.surface })
            .border_1()
            .border_color(t.line_strong)
            .shadow(t.popover_shadow())
            .flex()
            .items_center()
            .gap(t.sp_2)
            .role(Role::Status)
            .aria_label(message)
            .text_size(t.text_sm)
            .text_color(t.text)
            .child(
                div()
                    .flex_none()
                    .size(px(6.))
                    .rounded(t.r_pill)
                    .bg(t.accent),
            )
            .child(message)
    }
}

impl Render for Desktop {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let state = self.player.state();
        let phase = self.player.phase();
        let owner = self.media.as_ref().map(|media| media.id());
        let empty = matches!(phase, Phase::Empty | Phase::Failed);
        let active = matches!(phase, Phase::Playing | Phase::Paused | Phase::Ended);
        let still = active && state.still_image;
        let hide_chrome = self.hide_chrome(window);
        let a = self.workspace_appearance(cx);
        input::sync_window_appearance(window, a, cx);
        let t = a.tokens_for_titlebar(platform::TITLE_HEIGHT);

        let header = self.render_titlebar(a, t, window, cx);

        let video_canvas = active && !still && !self.show_lyrics();
        let stage = div()
            .relative()
            .flex_1()
            .min_h_0()
            .w_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(t.sp_3)
            .overflow_hidden()
            .bg(if video_canvas { rgb(0x000000) } else { t.bg })
            .text_color(if video_canvas { rgb(TEXT) } else { t.text });
        let stage = if still {
            self.photo_stage(stage, window, cx)
        } else if self.show_lyrics() {
            self.lyrics_stage(stage, window, cx)
        } else {
            self.video
                .compose_capture(stage, self.capture_cues(window, a.font()))
        };
        let stage = self
            .stage_gestures(stage, cx)
            .when_some(self.stats_overlay(), |v, overlay| v.child(overlay))
            .when(video_canvas, |v| v.child(self.subtitle_lines()))
            .when(empty, |v| v.child(self.render_empty_state(a, t, cx)))
            .when(phase == Phase::Opening, |v| {
                v.child(
                    div()
                        .px(t.sp_3)
                        .py(px(6.))
                        .rounded(t.r_md)
                        .bg(t.surface)
                        .border_1()
                        .border_color(t.line)
                        .text_size(t.text_sm)
                        .text_color(t.text_muted)
                        .child(a.label("正在打开…", "Opening…")),
                )
            })
            .when_some(self.message, |v, message| {
                v.child(Self::render_stage_status(message, active, t))
            });

        div()
            .id("player")
            .tab_group()
            .relative()
            .track_focus(&self.focus)
            .size_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .text_size(t.text_md)
            // Legacy dialogs in Waves 2-4 still provide a dark surface. Keep a readable
            // foreground there until they migrate to ThemeTokens.
            .text_color(rgb(TEXT))
            .font_family(a.font())
            .bg(t.bg)
            .on_key_down(cx.listener(move |view, key, window, cx| view.key(owner, key, window, cx)))
            .on_mouse_move(cx.listener(|view, _, window, cx| view.window_activity(window, cx)))
            .when(!self.modal_open() && !self.choosing, |v| {
                v.on_drop(cx.listener(Self::handle_drop_files))
            })
            .capture_key_up(cx.listener(Self::shortcut_up))
            .child(
                div()
                    .id("playback-content")
                    .relative()
                    .text_color(t.text)
                    .size_full()
                    .flex()
                    .flex_col()
                    .when(self.modal_open(), |body| {
                        // The scrim occludes pointer input. Exclude the same
                        // subtree from assistive navigation until focus returns.
                        body.role(Role::Group)
                            .a11y_synthetic_children(|tree| tree.parent_node().set_hidden())
                    })
                    .when(!hide_chrome, |body| {
                        body.child(header)
                            .when_some(self.render_input_bar(cx), |body, bar| body.child(bar))
                    })
                    .child(self.gallery_stage(stage, window, cx))
                    .when(active && !still && !hide_chrome, |v| {
                        v.child(self.render_playback_dock(window, cx))
                    })
                    .when(still, |v| v.child(self.render_photo_dock(window, cx)))
                    .when_some(
                        self.workspace_bar(window, cx, controls::time_label),
                        |v, bar| v.child(bar),
                    )
                    .when_some(self.script_panel_overlay(window, cx), |v, panel| {
                        v.child(panel)
                    }),
            )
            .when_some(self.speed.menu.as_ref(), |v, menu| {
                v.child(self.speed_menu(menu, cx))
            })
            .when_some(self.render_audio_overlay(cx), |v, panel| v.child(panel))
            .when_some(self.output_overlay(cx), |v, panel| v.child(panel))
            .when_some(self.subtitle_overlay(cx), |v, panel| v.child(panel))
            .when_some(self.culling_overlay(cx), |v, panel| v.child(panel))
            .when_some(self.study_panel(cx), |v, panel| v.child(panel))
            .when_some(self.marker_panel_overlay(window, cx), |v, panel| {
                v.child(panel)
            })
            .when_some(self.details_overlay(cx), |v, overlay| v.child(overlay))
            .when_some(self.sources_overlay(cx), |v, panel| v.child(panel))
            .when_some(self.document_overlay(window, cx), |v, panel| v.child(panel))
            .when_some(self.viewer_picker_overlay(window, cx), |v, panel| {
                v.child(panel)
            })
            .when_some(self.jump.as_ref(), |v, jump| {
                v.child(self.jump_overlay(jump, cx))
            })
            .when_some(self.feedback.as_ref(), |v, feedback| {
                v.child(self.feedback_overlay(feedback, cx))
            })
            .when_some(self.feed_overlay(cx), |v, panel| v.child(panel))
            .when_some(self.plugins.as_ref(), |v, panel| {
                v.child(self.plugins_overlay(panel, window, cx))
            })
            .when_some(self.palette.as_ref(), |v, panel| {
                v.child(self.palette_overlay(panel, window, cx))
            })
    }
}
