//! The window owns input and presentation, while Player accepts or rejects
//! each observation. No platform, media or file work is started by render().
use crate::{platform, startup};
use futures::{FutureExt, future::Shared};
use gpui::{
    Bounds, Context, Div, Entity, FocusHandle, PathPromptOptions, Pixels, Role, SharedString,
    Stateful, Task, Window, div, prelude::*, px, rgb,
};
use iris_app::{Action, LoadId, OpenRequest, Phase, Player, shortcuts::Command as ShortcutCommand};
use iris_media::{Error, Playback};
use kit::ThemeTokens;
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

#[cfg(feature = "devtools")]
use std::path::PathBuf;

mod account;
mod context_menu;
mod controls;
use controls::inputs;
mod culling;
mod details;
mod devices;
mod document;
mod feed;
mod feedback;
mod gallery;
mod home;
mod input;
mod jump;
mod kit;
mod lyrics;
mod media_keys;
mod notes;
mod output;
mod palette;
mod photo;
mod plugins;
#[path = "../progress/view.rs"]
mod progress_view;
#[cfg(all(feature = "devtools", iris_native_video_probe))]
mod seek_probe;
mod semantic_control;
mod settings;
mod shortcuts;
mod side;
mod skip;
mod sources;
mod speed;
mod study;
mod subtitles;
mod titlebar;
mod tools;
mod video;
mod window_drag;
mod window_placement;
mod windows;
mod workspaces;
use window_placement::Policy;
pub(crate) use window_placement::{Layout, LayoutState};

pub use windows::launch;

/// The timeline row above the buttons.
fn timeline_height(t: ThemeTokens) -> f32 {
    let row = f32::from(t.timeline_hit);
    (row * t.ui_scale).round().max(row)
}
/// Height of the shade behind the row on top of the picture.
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

enum CommandOrigin<'a> {
    User,
    Transcript(study::TranscriptLink<'a>),
    Preferences,
}

impl CommandOrigin<'_> {
    fn claims_transport(&self, action: Action) -> bool {
        // Applying a default on a slow first frame or broadcasting settings
        // is not a new user gesture in that window.
        !matches!(self, Self::Preferences) && action != Action::Replay
    }
}

#[derive(Clone, Debug)]
enum ContextMenuTarget {
    Stage,
    GalleryFile {
        index: usize,
        path: Option<std::path::PathBuf>,
    },
    GalleryPlaylist {
        target: gallery::PlaylistMenuTarget,
        path: Option<std::path::PathBuf>,
    },
}

pub(crate) struct Desktop {
    reference: Option<windows::Reference>,
    mode: startup::Mode,
    appearance: kit::Appearance,
    local_preferences: iris_data::config::Preferences,
    /// The keyboard is in the column, which needs no controls.
    column_keyboard: bool,
    light_hover: titlebar::LightHover,
    dock_hover: bool,
    fine_tools: bool,
    music_mode_fit: bool,
    music_fitted: Option<LoadId>,
    osd_position: String,
    fullscreen_clock: String,
    clock_task: Option<Task<()>>,
    timeline_visibility: windows::TimelineVisibility,
    audio_prefs_applied: Option<LoadId>,
    preset_menu_open: bool,
    stage_menu: Option<context_menu::ContextMenuState<ContextMenuTarget>>,
    local_favorites: std::collections::BTreeSet<String>,
    home: home::Home,
    workspace: workspaces::Workspace,
    profile: Option<crate::profile::ProfileClient>,
    history: Option<Rc<RefCell<crate::progress::History>>>,
    tracking: Option<crate::progress::Tracking>,
    target: Option<iris_app::resume::Target>,
    known: Option<iris_app::resume::Target>,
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
    script_panels: Vec<plugins::ScriptPanel>,
    script_bookmarks: Vec<std::time::Duration>,
    study: study::Study,
    notes: notes::Capture,
    #[cfg(feature = "devtools")]
    plugin_examples: Option<Entity<plugins::PluginCenter>>,
    plugins: Option<plugins::Panel>,
    viewer_picker: Option<plugins::viewers::Picker>,
    viewer_bookmark: Option<plugins::viewers::Bookmark>,
    palette: Option<palette::Palette>,
    menu_focus: FocusHandle,
    tools: tools::Tools,
    pin_focus: FocusHandle,
    keymap: iris_app::shortcuts::Keymap,
    shortcut_keys: shortcuts::WindowKeys,
    pub(crate) focus: FocusHandle,
    pub(crate) settings_focus: FocusHandle,
    open_focus: FocusHandle,
    empty_folder_focus: FocusHandle,
    home_search_focus: FocusHandle,
    failure_feedback_focus: Option<FocusHandle>,
    pub(crate) toggle_focus: FocusHandle,
    jump: Option<jump::Jump>,
    timeline: controls::Timeline,
    volume_focus: FocusHandle,
    /// Where the playback dock was painted last. Its menus open above it.
    dock: Rc<Cell<Bounds<Pixels>>>,
    speed: speed::Speed,
    speed_focus: FocusHandle,
    audio_controls: controls::AudioControls,
    more: controls::More,
    audio_output: output::OutputPanel,
    subtitles: subtitles::Subtitles,
    lyrics: lyrics::Lyrics,
    screen_focus: FocusHandle,
    feedback: Option<feedback::Feedback>,
    feed: Option<feed::Panel>,
    diagnostics: iris_app::diagnostics::Diagnostics,
}

impl Desktop {
    fn new(
        mode: startup::Mode,
        preferences: iris_data::config::Preferences,
        profile: Option<crate::profile::ProfileClient>,
        history: Option<Rc<RefCell<crate::progress::History>>>,
        plugin_center: Entity<plugins::PluginCenter>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let base_appearance = kit::install_fonts(cx);
        let appearance = windows::apply_appearance(base_appearance, &preferences);
        let mut player = Player::default();
        player.set_playback_mode(windows::playback_mode_from_str(&preferences.end_behavior));
        let mut speed = speed::Speed::default();
        speed.apply_preferences(&preferences);
        let gallery = gallery::Gallery::new(cx);
        let mut details = details::Details::default();
        details.apply_preferences(&preferences);
        let mut subtitles = subtitles::Subtitles::new(cx);
        subtitles.apply_style(windows::subtitle_style_from_preferences(&preferences));
        subtitles.apply_secondary_sub_pos(preferences.secondary_sub_pos);
        let fine_tools = preferences.fine_tools;
        let music_mode_fit = preferences.music_mode_fit;
        let osd_position = preferences.osd_position.clone();
        let fullscreen_clock = preferences.fullscreen_clock.clone();
        let timeline_visibility =
            windows::timeline_visibility_from_str(&preferences.timeline_visibility);
        let device_controls = devices::Controls::for_window(mode, profile.as_ref(), cx);
        let (mut keymap, mut route) = device_controls
            .as_ref()
            .and_then(devices::Controls::restore)
            .unwrap_or_default();
        if route.device.is_none() {
            route.policy =
                windows::output_policy_from_preferences(&preferences, route.policy, None);
        }
        if mode == startup::Mode::Normal {
            windows::apply_saved_keymap(&mut keymap, cx);
        }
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
                view.audio_controls.volume_press = None;
                view.shortcut_keys.clear();
                view.stop_slideshow(window, cx);
                view.gallery.cancel_drag(cx);
                view.cancel_speed(cx);
                view.photo.release(cx);
            } else {
                view.speed.clear_suppressed();
                if view.mode == startup::Mode::Normal
                    && view.reference.is_none()
                    && view.player.phase() != Phase::Closed
                {
                    windows::remember_active_normal(window.window_handle().window_id(), cx);
                }
                view.lead_notes(window, cx);
            }
        })
        .detach();
        cx.observe_window_visibility(window, |view, visibility, window, cx| {
            view.gallery
                .preview_visibility(visibility.is_visible(), window, cx);
            if !visibility.is_visible() {
                view.audio_controls.volume_press = None;
                view.shortcut_keys.clear();
                view.stop_slideshow(window, cx);
                view.gallery.cancel_drag(cx);
                view.cancel_speed(cx);
                view.cancel_preview(cx);
                view.photo.release(cx);
            }
            view.lead_notes(window, cx);
            if let Some(media) = &view.media {
                media.set_visible(visibility.is_visible());
            }
        })
        .detach();
        cx.observe_window_bounds(window, |view, window, cx| {
            view.audio_controls.volume_press = None;
            view.gallery.cancel_drag(cx);
            view.sync_picture(window, cx);
        })
        .detach();
        let video = platform::Video::attach(window, cx);
        let timeline = controls::Timeline::new(window, cx);
        let placement = window_placement::Placement::new(mode, window, cx);
        let script_window_id = plugin_center.update(cx, |center, _| center.allocate_window_id());
        let tab = |index| cx.focus_handle().tab_index(index).tab_stop(true);
        let view = Self {
            reference: None,
            mode,
            appearance,
            local_preferences: preferences.clone(),
            column_keyboard: false,
            light_hover: titlebar::LightHover::default(),
            dock_hover: false,
            fine_tools,
            music_mode_fit,
            music_fitted: None,
            osd_position,
            fullscreen_clock,
            clock_task: None,
            timeline_visibility,
            audio_prefs_applied: None,
            preset_menu_open: false,
            stage_menu: None,
            local_favorites: std::collections::BTreeSet::new(),
            home: home::Home::default(),
            workspace: workspaces::Workspace::new(cx),
            profile,
            history,
            tracking: None,
            target: None,
            known: None,
            progress_cancel: None,
            skip: None,
            placement,
            player,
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
            details,
            document: None,
            sources: None,
            source_playback: None,
            remote_queue: sources::RemoteQueue::default(),
            gallery,
            plugin_center,
            contributions: Default::default(),
            script_window_id,
            script_load_gen: 1,
            script_panel_generation: 0,
            script_panels: Vec::new(),
            script_bookmarks: Vec::new(),
            study: Default::default(),
            notes: Default::default(),
            #[cfg(feature = "devtools")]
            plugin_examples: None,
            plugins: None,
            viewer_picker: None,
            viewer_bookmark: None,
            palette: None,
            menu_focus: tab(12),
            tools: tools::Tools::new(24, cx),
            pin_focus: tab(25),
            keymap,
            shortcut_keys: Default::default(),
            focus,
            settings_focus: tab(23),
            open_focus: tab(0),
            empty_folder_focus: tab(1),
            home_search_focus: tab(2),
            failure_feedback_focus: None,
            toggle_focus: tab(1),
            jump: None,
            timeline,
            volume_focus: tab(4),
            dock: Rc::default(),
            speed,
            speed_focus: tab(5),
            audio_controls: controls::AudioControls::new(cx),
            more: controls::More::new(cx),
            audio_output: output::OutputPanel::new(),
            subtitles,
            lyrics: lyrics::Lyrics::new(cx),
            screen_focus: tab(7),
            feedback: None,
            feed: None,
            diagnostics: feedback::diagnostics(mode),
        };
        // Load photo preferences & welcome recent items after constructing Self.
        let mut view = view;
        view.set_photo_prefs(
            preferences.photo_default_view == "actual",
            preferences.photo_dblclick == "follow",
        );
        view.gallery.want_filmstrip(preferences.photo_filmstrip);
        view.observe_column(window, cx);
        Self::observe_notes_window(window, cx);
        cx.on_focus(&view.focus, window, |_, _, cx| cx.notify())
            .detach();
        cx.on_blur(&view.focus, window, |_, _, cx| cx.notify())
            .detach();
        cx.on_blur(&view.volume_focus, window, |view, _, _| {
            view.audio_controls.volume_press = None;
        })
        .detach();
        cx.observe_in(&view.plugin_center, window, |view, _, window, cx| {
            view.sync_appearance(window, cx);
        })
        .detach();
        cx.observe_in(&cx.entity(), window, |view, _, window, cx| {
            view.sync_presentation(window, cx);
        })
        .detach();
        view.sync_presentation(window, cx);
        view
    }

    fn sync_presentation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.player.phase() == Phase::Closed {
            return;
        }
        self.sync_tools(window, cx);
        self.sync_appearance(window, cx);
        self.sync_picture(window, cx);
    }

    fn sync_appearance(&mut self, window: &Window, cx: &mut Context<Self>) {
        if self.player.phase() != Phase::Closed {
            let appearance = self.workspace_appearance(cx);
            input::sync_window_appearance(window, appearance, cx);
            self.dress_notes(appearance, cx);
        }
    }

    fn sync_picture(&mut self, window: &Window, cx: &mut Context<Self>) {
        if self.player.phase() == Phase::Closed {
            return;
        }
        self.sync_chrome(window, cx);
        self.sync_fullscreen_clock(window, cx);
        if self.player.state().still_image {
            self.apply_photo_point(window);
        } else {
            self.lift_embedded_captions(window);
        }
    }

    fn timeline_visible(&self, window: &Window) -> bool {
        match self.timeline_visibility {
            windows::TimelineVisibility::Always => true,
            windows::TimelineVisibility::Hidden => false,
            windows::TimelineVisibility::Hover => self.dock_hover || self.timeline.active(window),
        }
    }

    pub(super) fn apply_preferences(
        &mut self,
        prefs: &iris_data::config::Preferences,
        mut window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        let prev_english = self.appearance.english();
        let prev_resume = self.local_preferences.resume_playback;
        self.appearance = windows::apply_appearance(self.appearance, prefs);
        if self.appearance.english() != prev_english {
            self.gallery
                .update_playlist_language(self.appearance.english(), cx);
            self.gallery
                .update_search_language(self.appearance.english(), cx);
        }
        self.fine_tools = prefs.fine_tools;
        self.music_mode_fit = prefs.music_mode_fit;
        self.osd_position = prefs.osd_position.clone();
        if prefs.fullscreen_clock != self.fullscreen_clock {
            self.fullscreen_clock = prefs.fullscreen_clock.clone();
            self.clock_task = None;
        }
        self.timeline_visibility =
            windows::timeline_visibility_from_str(&prefs.timeline_visibility);
        self.player
            .set_playback_mode(windows::playback_mode_from_str(&prefs.end_behavior));
        if self.speed.apply_preferences(prefs) {
            self.cancel_speed(cx);
        }
        self.details.apply_preferences(prefs);
        self.set_photo_prefs(
            prefs.photo_default_view == "actual",
            prefs.photo_dblclick == "follow",
        );
        if prefs.photo_filmstrip != self.local_preferences.photo_filmstrip
            && let Some(window) = window.as_deref_mut()
        {
            self.set_filmstrip(prefs.photo_filmstrip, window, cx);
        }
        let next_sub_style = windows::subtitle_style_from_preferences(prefs);
        if next_sub_style != self.subtitles.style {
            self.subtitles.apply_style(next_sub_style.clone());
            if let Some(media) = &self.media {
                let _ = media.set_subtitle_style(next_sub_style);
            }
        }
        if prefs.secondary_sub_pos != self.subtitles.secondary_sub_pos {
            self.subtitles
                .apply_secondary_sub_pos(prefs.secondary_sub_pos);
            if let Some(media) = &self.media {
                media.set_secondary_sub_pos(prefs.secondary_sub_pos);
            }
        }
        if prefs.audio_pitch != self.local_preferences.audio_pitch
            && !self.player.state().still_image
            && self.media.is_some()
        {
            self.perform_from(
                Action::PitchCorrection(prefs.audio_pitch),
                CommandOrigin::Preferences,
                cx,
            );
        }
        if !self.player.state().still_image
            && let Some(device) = self.audio_output.live_device()
        {
            let current = self.audio_output.snapshot().policy;
            let policy = windows::output_policy_from_preferences(
                prefs,
                current,
                Some(&self.local_preferences),
            );
            if current != policy {
                self.perform_from(
                    Action::AudioOutput(iris_app::audio_output::OutputRequest { device, policy }),
                    CommandOrigin::Preferences,
                    cx,
                );
            }
            if prefs.audio_gain != self.local_preferences.audio_gain && self.audio_output.pcm() {
                let effects = windows::audio_effects_from_preferences(
                    prefs,
                    self.audio_output.snapshot().effects.equalizer,
                );
                self.perform_from(
                    Action::AudioEffects { device, effects },
                    CommandOrigin::Preferences,
                    cx,
                );
            }
        } else if self.media.is_none() || self.player.state().still_image {
            // A downmix edit before opening media can set defaults. There
            // is no observed output to authorize a bitstream on.
            self.route.policy = windows::output_policy_from_preferences(
                prefs,
                self.route.policy,
                Some(&self.local_preferences),
            );
        }
        if prefs.hardware_decoding != self.local_preferences.hardware_decoding
            && video::video_ready(self.player.state())
        {
            let desired = if prefs.hardware_decoding {
                iris_app::Hwdec::AutoSafe
            } else {
                iris_app::Hwdec::Off
            };
            if self.player.state().hwdec != Some(desired) {
                self.perform_from(Action::Hwdec(desired), CommandOrigin::Preferences, cx);
            }
        }
        self.local_preferences = prefs.clone();
        if prefs.resume_playback != prev_resume
            && self.mode == startup::Mode::Normal
            && !self.reference_mode().preview()
        {
            if prefs.resume_playback {
                self.history = windows::ensure_history(self.mode, cx);
                self.refresh_recent_items(cx);
            } else {
                self.tracking = None;
                self.history = None;
                self.clear_recent_items(cx);
            }
        }
        if self.mode != startup::Mode::Normal
            && let Some(window) = window
        {
            self.apply_policy(Policy::from(prefs), window, cx);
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
            || self.more.is_open()
            || self.gallery_menu_open()
            || self.tools_menu_open()
            || self.stage_menu.is_some()
            || self.preset_menu_open
    }

    pub(in crate::ui) fn prepare_dock_overlay(&mut self, cx: &mut Context<Self>) {
        self.cancel_speed(cx);
        self.cancel_preview(cx);
        self.preset_menu_open = false;
        self.message = None;
    }

    pub(in crate::ui) fn confirm_keymap(&mut self, preview: iris_app::shortcuts::Preview) -> bool {
        let ok = self.keymap.confirm(preview).is_ok();
        if ok {
            self.shortcut_keys.clear();
        }
        ok
    }

    fn retire(&mut self, cx: &mut Context<Self>) {
        self.failure_feedback_focus = None;
        if !self
            .recovery
            .as_ref()
            .is_some_and(|r| r.starting(&self.player))
        {
            self.recovery = None;
        }
        let source = self.source_playback.take().map(sources::Playing::retire);
        self.preset_menu_open = false;
        self.release_contributions(cx);
        self.retire_study();
        // Every way out of a load (new request, failure, source stop, close)
        // passes here, so script panels and media state never outlive it.
        self.advance_script_media_load(cx);
        self.details.clear();
        self.reset_progress();
        self.audio_output = output::OutputPanel::new();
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
        // Cancel feedback export and draft jobs before anything else can wait.
        self.feedback = None;
        self.stage_menu = None;
        self.preset_menu_open = false;
        self.attach_preview_drains(cx);
        self.clear_recent_items(cx);
        self.clock_task = None;
        self.inputs.stop();
        self.gallery.retire_slideshow();
        self.close_feed(cx);
        self.transport_detach(cx);
        self.close_references(cx);
        self.gallery.cancel_previews();
        self.gallery.album = None;
        self.release_document(cx);
        self.remote_queue.clear();
        self.palette = None;
        self.release_workspace(cx);
        self.release_script_panels(cx);
        let script_window = self.script_window_id;
        self.plugin_center
            .update(cx, |center, _| center.close_window(script_window));
        self.release_viewer(cx);
        self.plugins = None;
        #[cfg(feature = "devtools")]
        {
            self.plugin_examples = None;
        }
        self.jump = None;
        self.parent_title = None;
        self.retire(cx);
        // Grants are cancelled here; the OS vault delete runs off this thread.
        self.stop_sources(cx);
        true
    }

    pub(crate) fn request_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.close_after_notes(window, cx) {
            return;
        }
        input::forget_window_appearance(window, cx);
        self.revoke_culling(window, cx);
        self.revoke_study(window, cx);
        self.release_script_panels(cx);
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
        if !self.gallery.slideshow_loaded(request.id()) {
            self.stop_slideshow(window, cx);
        }
        self.photo.prepare(same_album);
        self.note_load(request.id());
        self.retire(cx);
        self.details.authorize_photo(request, self.mode);
        self.decoding = video::Decoding::for_load(self.recovery.is_some());
        self.audio_prefs_applied = None;
        self.music_fitted = None;
        self.stage_menu = None;
        self.colors = video::color::Colors::new(request.id());
        let saved_style = self.subtitles.style.clone();
        let saved_secondary_pos = self.subtitles.secondary_sub_pos;
        self.subtitles = subtitles::Subtitles::new(cx);
        self.subtitles.apply_style(saved_style);
        self.subtitles.apply_secondary_sub_pos(saved_secondary_pos);
        self.lyrics = lyrics::Lyrics::new(cx);
        self.audio_controls = controls::AudioControls::new(cx);
        self.more = controls::More::new(cx);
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
        // A modal or a gallery selection/search retains focus during automatic advancement.
        if !self.modal_open()
            && !self.tools_focused(window, cx)
            && !self.gallery.any_focused(window, cx)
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
                let _ = media.set_subtitle_style(self.subtitles.style.clone());
                media.set_secondary_sub_pos(self.subtitles.secondary_sub_pos);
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
            self.more.dismiss(window, cx);
            self.jump = None;
            self.video.clear(window);
            self.placement_media(window, cx);
            self.message = Some(if restoring {
                self.appearance.label(
                    "无法恢复中断位置，请重新选择原文件。",
                    "Could not restore the interrupted video. Select the original file again.",
                )
            } else {
                self.appearance.label(
                    "无法播放此文件，请检查文件是否完整或选择其他文件",
                    "Could not play this file. Check it or choose another file.",
                )
            });
            // Failed loads have no current media owner. Give this action its
            // own lifetime so a retry cannot reuse an old accessibility node.
            self.failure_feedback_focus = Some(cx.focus_handle().tab_index(3).tab_stop(true));
            self.note_load_failed(id, cx);
            if !self.modal_open()
                && !self.tools_focused(window, cx)
                && !self.gallery.any_focused(window, cx)
                && !self.gallery.slideshow_focused(window)
            {
                window.focus(self.entry_focus(), cx);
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
                    "超出此格式的图片尺寸、文件大小或解码内存上限。可继续翻页。",
                    "This image exceeds the dimensions, file size or decode memory limit for its format. You can continue browsing.",
                ));
                return;
            }
            Err(Error::ImageUnsupported) => {
                self.failed(id, window, cx);
                self.message = Some(self.appearance.label(
                    "暂不支持预览此图片，可继续翻页。支持 PNG/JPEG/WebP/GIF/APNG/TIFF、未压缩 BMP、部分静态 JPEG XL 和部分 DNG/CR2/NEF/ARW 的内嵌 JPEG 预览。",
                    "This image cannot be previewed. You can continue browsing PNG, JPEG, WebP, GIF, APNG, TIFF, uncompressed BMP, supported JPEG XL stills and embedded JPEG previews in some DNG, CR2, NEF and ARW files.",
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
        self.observe_output(id, &update.output, &update.receipts, window, cx);
        if self.audio_prefs_applied != Some(id)
            && !update.state.still_image
            && let Some(device) = self.audio_output.live_device()
        {
            self.audio_prefs_applied = Some(id);
            let prefs = self.local_preferences.clone();
            if update.state.pitch_correction != prefs.audio_pitch {
                self.perform_from(
                    Action::PitchCorrection(prefs.audio_pitch),
                    CommandOrigin::Preferences,
                    cx,
                );
            }
            let effects =
                windows::audio_effects_from_preferences(&prefs, update.output.effects.equalizer);
            if effects != update.output.effects && self.audio_output.pcm() {
                self.perform_from(
                    Action::AudioEffects { device, effects },
                    CommandOrigin::Preferences,
                    cx,
                );
            }
        }
        if self.music_mode_fit
            && self.music_fitted != Some(id)
            && self.music_mode_active()
            && window.is_visible()
        {
            self.music_fitted = Some(id);
            let size = self.music_mode_target_size(None, self.appearance.tokens());
            self.place_music_fit(size, window, cx);
        }
        if let Some(action) = self
            .decoding
            .initial(update.state, self.local_preferences.hardware_decoding)
        {
            self.perform_from(action, CommandOrigin::Preferences, cx);
        }
        let promoted = self.confirm_reference(id, &update.receipts);
        self.arrive_from_notes(id, cx);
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
        self.observe_video_controls(id, &update.receipts, window, cx);
        self.audio_controls.names = update.audio_names;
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
        for &receipt in &update.receipts {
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
                Action::Subtitle(iris_app::SubtitleAction::SeekLine { .. }) => {
                    self.appearance.label(
                        "当前字幕无法继续向这个方向跳转",
                        "No reachable line in this direction for the current subtitles.",
                    )
                }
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
            self.track_note_photo(&update.receipts);
            self.photo
                .mount(id, update.frame.as_ref(), update.full_size, cx);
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
        self.follow_notes(cx);
        self.offer_to_notes(window, cx);
        if let Some(action) = self.player.advance_on_eof(id) {
            self.dispatch_queue(action, false, window, cx);
        }
        cx.notify();
    }

    pub(crate) fn perform(&mut self, action: Action, cx: &mut Context<Self>) {
        let _ = self.perform_from(action, CommandOrigin::User, cx);
    }

    fn perform_from(
        &mut self,
        action: Action,
        origin: CommandOrigin<'_>,
        cx: &mut Context<Self>,
    ) -> Option<iris_app::Command> {
        let action = windows::configured_action(self.mode, action, self.player.state(), cx);
        let state = self.player.state();
        if self.player.phase() == Phase::Closed
            || (state.still_image
                && !(state.can_toggle_animation() && action == Action::Toggle)
                && !matches!(action, Action::Video(v) if v.applies_to_still()))
            || (matches!(action, Action::VideoAdjust(_)) && !self.permits_color(action))
            || matches!(&origin, CommandOrigin::Transcript(link) if !link.permits(self, action, cx))
        {
            return None;
        }
        if self.modal_open() || self.choosing {
            match action {
                Action::Seek(_)
                    if matches!(origin, CommandOrigin::Transcript(_))
                        || self.subtitles.is_open() => {}
                // The queue consumes EOF once. Keep its automatic loop running
                // while a dialog owns input. The play button sends Toggle.
                Action::Replay if self.player.phase() == Phase::Ended => {}
                Action::PitchCorrection(_) | Action::SpeedPercent(_)
                    if self.speed.menu.is_some() => {}
                Action::Subtitle(_) if self.subtitles.is_open() => {}
                Action::Hwdec(_) | Action::Deinterlace(_) if self.permits_decode(action) => {}
                Action::VideoAdjust(_) => {}
                Action::AudioOutput(_) | Action::AudioEffects { .. }
                    if self.audio_output.is_open() => {}
                Action::VolumeBoost(_) | Action::AudioDelayMs(_)
                    if self.audio_controls.is_open() => {}
                Action::Video(_)
                | Action::PrevChapter
                | Action::NextChapter
                | Action::ClearAbLoop
                    if self.more.is_open() => {}
                _ => return None,
            }
        }
        if matches!(
            action,
            Action::Seek(_)
                | Action::SeekBy(_)
                | Action::Subtitle(iris_app::SubtitleAction::SeekLine { .. })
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
                if origin.claims_transport(action) && self.reference_mode().claims(command.action())
                {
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
        self.shortcut_keys
            .cached_key_hint(&self.keymap, self.shortcut_content(), command)
    }

    fn activate_open(&mut self, directories: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.modal_open() || self.choosing || self.player.phase() == Phase::Closed {
            return;
        }
        self.gallery.cancel_drag(cx);
        self.choose(directories, window, cx);
    }

    /// The first control that is mounted in the current view. Losing a control
    /// must always leave the keyboard on something visible.
    pub(crate) fn entry_focus(&self) -> &FocusHandle {
        if self.home_listed() {
            &self.open_focus
        } else {
            &self.settings_focus
        }
    }

    pub(in crate::ui) fn timeline_stays(&self) -> bool {
        self.timeline_visibility == windows::TimelineVisibility::Always
    }

    /// Nothing is played, so the window offers what was played lately.
    pub(in crate::ui) fn at_home(&self) -> bool {
        matches!(self.player.phase(), Phase::Empty | Phase::Failed)
    }

    pub(in crate::ui) fn current_favorite_uri(&self) -> Option<String> {
        let path = self.inputs.current_path(&self.player)?;
        path.is_absolute()
            .then(|| path.to_str())
            .flatten()
            .filter(|s| !s.is_empty() && s.len() <= 4096)
            .map(str::to_owned)
    }

    pub(in crate::ui) fn is_favorite_uri(&self, uri: &str, cx: &gpui::App) -> bool {
        if self.mode == startup::Mode::Normal {
            windows::is_favorite(uri, cx)
        } else {
            self.local_favorites.contains(uri)
        }
    }

    pub(in crate::ui) fn toggle_favorite_uri(&mut self, uri: String, cx: &mut Context<Self>) {
        if self.player.phase() == Phase::Closed || uri.is_empty() || uri.len() > 4096 {
            return;
        }
        if self.mode == startup::Mode::Normal {
            windows::toggle_favorite(self.mode, uri, cx);
        } else if !self.local_favorites.remove(&uri) {
            self.local_favorites.insert(uri);
        }
        cx.notify();
    }

    pub(in crate::ui) fn toggle_current_favorite(&mut self, cx: &mut Context<Self>) {
        if self.player.phase() == Phase::Closed {
            return;
        }
        if let Some(uri) = self.current_favorite_uri() {
            self.toggle_favorite_uri(uri, cx);
        }
    }

    fn cycle_speed_quick(&mut self, cx: &mut Context<Self>) {
        const SPEEDS: &[u16] = &[75, 100, 125, 150, 200];
        let current = self.player.state().speed_percent;
        let next = SPEEDS
            .iter()
            .copied()
            .find(|&s| s > current)
            .unwrap_or(SPEEDS[0]);
        self.perform(Action::SpeedPercent(next), cx);
    }

    fn cycle_audio_quick(&mut self, cx: &mut Context<Self>) {
        if self.player.state().audio.is_some_and(|t| t.count > 1) {
            self.perform(Action::CycleAudio, cx);
        }
    }

    pub(super) fn open_stage_menu(
        &mut self,
        position: gpui::Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.modal_open() || self.choosing || self.player.phase() == Phase::Closed {
            return;
        }
        let a = self.workspace_appearance(cx);
        let state = self.player.state();
        let can_prev = self.player.can_step_queue(iris_app::QueueStep::Previous);
        let can_next = self.player.can_step_queue(iris_app::QueueStep::Next);
        let fav_uri = self.current_favorite_uri();
        let is_fav = fav_uri
            .as_deref()
            .is_some_and(|uri| self.is_favorite_uri(uri, cx));
        let has_multi_audio = state.audio.is_some_and(|t| t.count > 1);
        let has_subs = self.subtitles.has_any();
        let subs_shown = self.subtitles.is_shown();
        let is_photo = state.still_image;
        let can_transform = is_photo || self.video.layout().is_some();
        use context_menu::MenuEntry;
        let mut entries = vec![
            MenuEntry::action(
                "toggle",
                if state.paused {
                    a.label("播放", "Play")
                } else {
                    a.label("暂停", "Pause")
                },
            )
            .shortcut("Space"),
            MenuEntry::toggle("mute", a.label("静音", "Mute"), state.muted).shortcut("M"),
            MenuEntry::action("prev", a.label("上一个", "Previous")).enabled(can_prev),
            MenuEntry::action("next", a.label("下一个", "Next")).enabled(can_next),
            MenuEntry::Separator,
        ];
        if !is_photo {
            entries.push(MenuEntry::action(
                "speed",
                format!(
                    "{} ({:.2}×)",
                    a.label("切换倍速", "Cycle speed"),
                    f64::from(state.speed_percent) / 100.
                ),
            ));
            entries.push(
                MenuEntry::toggle("subs", a.label("显示字幕", "Show subtitles"), subs_shown)
                    .enabled(has_subs),
            );
            entries.push(
                MenuEntry::action("audio", a.label("切换音轨", "Next audio track"))
                    .enabled(has_multi_audio),
            );
        }
        entries.push(
            MenuEntry::action("rotate", a.label("顺时针旋转 90°", "Rotate 90° CW"))
                .enabled(can_transform),
        );
        entries.push(
            MenuEntry::action("flip-h", a.label("水平翻转", "Flip horizontal"))
                .enabled(can_transform),
        );
        entries.push(MenuEntry::Separator);
        entries.push(
            MenuEntry::toggle("favorite", a.label("收藏", "Favorite"), is_fav)
                .enabled(fav_uri.is_some()),
        );
        entries.push(MenuEntry::toggle(
            "frameless",
            a.label("无边框窗口", "Frameless window"),
            self.frameless(),
        ));
        entries.push(MenuEntry::toggle(
            "pin",
            a.label("窗口置顶", "Keep on top"),
            self.pinned(),
        ));
        entries.push(MenuEntry::Separator);
        entries.push(
            MenuEntry::action("screenshot", a.label("截图", "Screenshot"))
                .enabled(self.screenshot_available()),
        );
        entries.push(
            MenuEntry::action("copy-frame", a.label("复制画面", "Copy frame"))
                .enabled(self.screenshot_available()),
        );
        entries.push(
            MenuEntry::action("notes", a.label("笔记", "Notes"))
                .enabled(self.mode == crate::startup::Mode::Normal && self.profile.is_some()),
        );
        entries.push(
            MenuEntry::action("details", a.label("媒体信息", "Media info"))
                .enabled(self.details_available()),
        );
        entries.push(MenuEntry::Separator);
        entries.push(MenuEntry::action("settings", a.label("设置…", "Settings…")));
        self.stage_menu = Some(context_menu::ContextMenuState::new(
            [f32::from(position.x), f32::from(position.y)],
            entries,
            ContextMenuTarget::Stage,
        ));
        window.focus(&self.focus, cx);
        cx.notify();
    }

    fn open_path_context_menu(
        &mut self,
        play_label: &'static str,
        reorder: Option<(bool, bool)>,
        position: gpui::Point<Pixels>,
        target: ContextMenuTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.player.phase() == Phase::Closed {
            return;
        }
        let path = match &target {
            ContextMenuTarget::GalleryFile { path, .. }
            | ContextMenuTarget::GalleryPlaylist { path, .. } => path.as_deref(),
            ContextMenuTarget::Stage => None,
        };
        let uri = path
            .and_then(|p| p.to_str())
            .filter(|s| !s.is_empty() && s.len() <= 4096);
        let is_fav = uri.is_some_and(|u| self.is_favorite_uri(u, cx));
        let has_local = path.is_some_and(|p| p.is_absolute());
        let a = self.workspace_appearance(cx);
        use context_menu::MenuEntry;
        let mut entries = vec![
            MenuEntry::action("play", play_label),
            MenuEntry::toggle("favorite", a.label("收藏", "Favorite"), is_fav)
                .enabled(uri.is_some()),
            MenuEntry::Separator,
        ];
        if let Some((can_up, can_down)) = reorder {
            entries.extend([
                MenuEntry::action("move-up", a.label("上移", "Move up")).enabled(can_up),
                MenuEntry::action("move-down", a.label("下移", "Move down")).enabled(can_down),
                MenuEntry::Separator,
            ]);
        }
        entries.extend([
            MenuEntry::action("reveal", a.label("在访达中显示", "Reveal in file manager"))
                .enabled(has_local),
            MenuEntry::action("copy-path", a.label("复制路径", "Copy path")).enabled(has_local),
        ]);
        self.stage_menu = Some(context_menu::ContextMenuState::new(
            [f32::from(position.x), f32::from(position.y)],
            entries,
            target,
        ));
        window.focus(&self.focus, cx);
        cx.notify();
    }

    pub(in crate::ui) fn open_gallery_file_menu(
        &mut self,
        index: usize,
        slot: usize,
        position: gpui::Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.player.phase() == Phase::Closed
            || self.modal_open()
            || self.choosing
            || self.gallery_row_info(index).is_none()
        {
            return;
        }
        let path = self
            .inputs
            .gallery_batch()
            .items()
            .get(slot)
            .and_then(|item| item.path())
            .map(std::path::Path::to_owned);
        let play_label = self
            .workspace_appearance(cx)
            .label("打开 / 播放", "Play / Open");
        self.open_path_context_menu(
            play_label,
            None,
            position,
            ContextMenuTarget::GalleryFile { index, path },
            window,
            cx,
        );
    }

    pub(in crate::ui) fn open_playlist_row_menu(
        &mut self,
        target: gallery::PlaylistMenuTarget,
        path: Option<std::path::PathBuf>,
        reorder: (bool, bool),
        position: gpui::Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.player.phase() == Phase::Closed
            || self.modal_open()
            || self.choosing
            || self
                .gallery
                .validate_playlist_menu_target(&target)
                .is_none()
        {
            return;
        }
        let play_label = self.workspace_appearance(cx).label("播放", "Play");
        self.open_path_context_menu(
            play_label,
            Some(reorder),
            position,
            ContextMenuTarget::GalleryPlaylist { target, path },
            window,
            cx,
        );
    }

    pub(in crate::ui) fn dismiss_playlist_menu(&mut self, cx: &mut Context<Self>) {
        if self
            .stage_menu
            .as_ref()
            .is_some_and(|menu| matches!(menu.target, ContextMenuTarget::GalleryPlaylist { .. }))
        {
            self.stage_menu = None;
            cx.notify();
        }
    }

    fn dismiss_stage_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.stage_menu.take().is_some() {
            window.focus(&self.focus, cx);
            cx.notify();
        }
    }

    fn context_menu_key(
        &mut self,
        event: &gpui::KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(menu) = self.stage_menu.as_mut() else {
            return;
        };
        match menu.handle_key(&event.keystroke.key) {
            context_menu::ContextMenuKey::Moved => {
                cx.notify();
            }
            context_menu::ContextMenuKey::Activate(id) => {
                self.activate_context_menu(id, window, cx);
            }
            context_menu::ContextMenuKey::Dismiss => {
                self.dismiss_stage_menu(window, cx);
            }
            context_menu::ContextMenuKey::Ignore => {}
        }
        window.prevent_default();
        cx.stop_propagation();
    }

    fn activate_context_menu(
        &mut self,
        action_id: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.player.phase() == Phase::Closed {
            self.stage_menu = None;
            return;
        }
        let Some(menu) = self.stage_menu.take() else {
            return;
        };
        window.focus(&self.focus, cx);
        match menu.target {
            ContextMenuTarget::Stage => match action_id {
                "toggle" => self.perform(Action::Toggle, cx),
                "mute" => self.perform(self.player.toggle_mute(), cx),
                "prev" => self.step_queue_action(iris_app::QueueStep::Previous, window, cx),
                "next" => self.step_queue_action(iris_app::QueueStep::Next, window, cx),
                "speed" => self.cycle_speed_quick(cx),
                "subs" => self.toggle_subtitles(cx),
                "audio" => self.cycle_audio_quick(cx),
                "rotate" => self.perform(Action::Video(iris_app::VideoAction::RotateClockwise), cx),
                "flip-h" => self.perform(Action::Video(iris_app::VideoAction::FlipHorizontal), cx),
                "favorite" => self.toggle_current_favorite(cx),
                "frameless" => self.toggle_frameless(window, cx),
                "pin" => self.press_pin(window, cx),
                "screenshot" => self.begin_screenshot(window, cx),
                "copy-frame" => self.begin_copy_frame(window, cx),
                "notes" => self.open_notes(window, cx),
                "details" => self.begin_details(window, cx),
                "settings" => self.open_settings(window, cx),
                _ => {}
            },
            ContextMenuTarget::GalleryFile { index, path } => match action_id {
                "play" => self.activate_gallery_row(index, window, cx),
                _ => self.activate_path_menu_action(action_id, path, cx),
            },
            ContextMenuTarget::GalleryPlaylist { target, path } => {
                if self
                    .gallery
                    .validate_playlist_menu_target(&target)
                    .is_none()
                {
                    cx.notify();
                    return;
                }
                match action_id {
                    "play" => self.playlist_context_action(target, "play", window, cx),
                    "move-up" => self.playlist_context_action(target, "up", window, cx),
                    "move-down" => self.playlist_context_action(target, "down", window, cx),
                    _ => self.activate_path_menu_action(action_id, path, cx),
                }
            }
        }
        cx.notify();
    }

    fn activate_path_menu_action(
        &mut self,
        action_id: &str,
        path: Option<std::path::PathBuf>,
        cx: &mut Context<Self>,
    ) {
        match action_id {
            "favorite" => {
                if let Some(uri) = path.as_deref().and_then(|p| p.to_str()) {
                    self.toggle_favorite_uri(uri.to_owned(), cx);
                }
            }
            "reveal" => {
                if let Some(path) = path.filter(|p| p.is_absolute()) {
                    cx.reveal_path(&path);
                }
            }
            "copy-path" => {
                if let Some(path) = path.filter(|p| p.is_absolute()) {
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                        path.display().to_string(),
                    ));
                }
            }
            _ => {}
        }
    }

    fn stage_menu_overlay(
        &self,
        window: &Window,
        cx: &Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        if self.player.phase() == Phase::Closed {
            return None;
        }
        let menu = self.stage_menu.as_ref()?;
        let a = self.workspace_appearance(cx);
        let size = window.viewport_size();
        let viewport = [f32::from(size.width), f32::from(size.height)];
        let weak_select = cx.weak_entity();
        let weak_dismiss = weak_select.clone();
        let menu_id = match menu.target {
            ContextMenuTarget::Stage => "stage-context-menu",
            ContextMenuTarget::GalleryFile { .. } => "gallery-file-context-menu",
            ContextMenuTarget::GalleryPlaylist { .. } => "playlist-row-context-menu",
        };
        Some(context_menu::render_context_menu(
            menu_id,
            menu.origin,
            &menu.entries,
            menu.selected,
            a,
            viewport,
            move |id, window, cx| {
                let _ = weak_select.update(cx, |view, cx| {
                    view.activate_context_menu(id, window, cx);
                });
            },
            move |window, cx| {
                let _ = weak_dismiss.update(cx, |view, cx| {
                    view.dismiss_stage_menu(window, cx);
                });
            },
        ))
    }

    fn sync_fullscreen_clock(&mut self, window: &Window, cx: &mut Context<Self>) {
        if !window.is_fullscreen() || self.fullscreen_clock == "off" {
            self.clock_task = None;
            return;
        }
        if self.clock_task.is_none() {
            let interval = if self.fullscreen_clock == "hms" {
                std::time::Duration::from_secs(1)
            } else {
                std::time::Duration::from_secs(15)
            };
            self.clock_task = Some(cx.spawn(async move |weak, cx| {
                loop {
                    cx.background_executor().timer(interval).await;
                    if weak
                        .update(cx, |_, cx| {
                            cx.notify();
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            }));
        }
    }

    fn render_fullscreen_clock(
        &self,
        window: &Window,
        a: kit::Appearance,
        t: ThemeTokens,
    ) -> Option<Stateful<Div>> {
        self.clock_task.as_ref()?;
        let (h, m, s) = platform::local_time();
        let text = if self.fullscreen_clock == "hms" {
            format!("{h:02}:{m:02}:{s:02}")
        } else {
            format!("{h:02}:{m:02}")
        };
        Some(
            div()
                .id("fullscreen-clock")
                .accessibility_id("fullscreen-clock")
                .role(Role::Status)
                .aria_label(text.clone())
                .absolute()
                .top(px(8. + self.floating_header(window)))
                .left(px(12.))
                .h(t.control_h_md)
                .px(px(10.))
                .rounded(px(7.))
                .bg(t.overlay)
                .border_1()
                .border_color(t.line_strong)
                .flex()
                .items_center()
                .font_family(a.mono_font_name().to_owned())
                .text_size(t.text_md)
                .text_color(t.text)
                .child(text),
        )
    }

    fn render_stage_status(
        &self,
        message: &'static str,
        active: bool,
        t: ThemeTokens,
        window: &Window,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let feedback = self.failure_feedback_button(t, cx);
        let width = if feedback.is_some() {
            (self.tools.room(window)[0] - 28.).clamp(0., 560.)
        } else {
            560.
        };
        let mut el = div()
            .id("media-status-row")
            .absolute()
            .max_w(px(width))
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
            .text_size(t.text_sm)
            .text_color(t.text)
            .child(
                div()
                    .flex_none()
                    .size(px(6.))
                    .rounded(t.r_pill)
                    .bg(t.accent),
            )
            // Keep actions outside the live status region.
            .child(
                div()
                    .id("media-status")
                    .accessibility_id("media-status")
                    .role(Role::Status)
                    .aria_label(message)
                    .min_w_0()
                    .child(message),
            )
            .children(feedback);
        let header_inset = self.floating_header(window);
        let dock_inset = self.floating_dock(window);
        el = match self.osd_position.as_str() {
            "top_left" => el.top(px(12. + header_inset)).left(px(14.)),
            "top_right" => el.top(px(12. + header_inset)).right(px(14.)),
            "bottom_center" => el.bottom(px(14. + dock_inset)),
            _ => el.top(px(12. + header_inset)),
        };
        el
    }
}

impl Render for Desktop {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let state = self.player.state();
        let phase = self.player.phase();
        let owner = self.media.as_ref().map(|media| media.id());
        let empty = self.at_home();
        let active = matches!(phase, Phase::Playing | Phase::Paused | Phase::Ended);
        let still = active && state.still_image;
        let shown = self.chrome_shown(window);
        let a = self.workspace_appearance(cx);
        let t = a.tokens();
        // What lies on the picture is dark in every theme.
        let stage_a = self.stage_appearance(cx);
        let s = stage_a.tokens();
        let over = self.chrome_over_picture(window);

        let header = div()
            .flex_none()
            .w_full()
            .flex()
            .flex_col()
            .when(over, |v| v.absolute().top_0().left_0().occlude())
            .child(self.render_titlebar(a, window, cx))
            .children(self.render_input_bar(cx));

        let video_canvas = active && !still && !self.show_lyrics();
        let ground = if self.show_lyrics() {
            lyrics::GROUND
        } else {
            rgb(0x000000)
        };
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
            .bg(ground)
            .text_color(kit::tokens::rgb_opaque(0xf5f7fa));
        let stage = if still {
            self.photo_stage(stage, window, cx)
        } else if self.show_lyrics() {
            self.lyrics_stage(stage, window, cx)
        } else {
            self.video
                .compose_capture(stage, self.capture_cues(window, a.font()))
        };
        let clock_pill = self.render_fullscreen_clock(window, stage_a, s);
        let stage = self
            .stage_gestures(stage, cx)
            .children(self.plugin_overlay(stage_a, cx))
            .when_some(self.stats_overlay(), |v, overlay| v.child(overlay))
            .children(clock_pill)
            .when(video_canvas, |v| v.child(self.subtitle_lines(window)))
            .when(empty, |v| v.child(self.render_home(stage_a, window, cx)))
            .when(phase == Phase::Opening, |v| {
                v.child(
                    div()
                        .text_size(s.text_lg)
                        .text_color(s.text_muted)
                        .child(a.label("正在打开…", "Opening…")),
                )
            })
            .when_some(self.message, |v, message| {
                v.child(self.render_stage_status(message, active, s, window, cx))
            });

        let dock = active.then(|| {
            if still {
                self.render_photo_dock(window, cx).into_any_element()
            } else {
                self.render_playback_dock(window, cx).into_any_element()
            }
        });
        let seat = self.tools.seat(window);
        // The list keeps the keyboard while the column is on its way out.
        let list = self.gallery.rest().filter(|_| seat.is_none());
        let (bar, header) = if over {
            (None, Some(header))
        } else {
            (Some(header), None)
        };
        let picture = div()
            .id("playback-stage")
            .relative()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .bg(ground)
            .map(|v| {
                if !shown {
                    // Hidden controls lie behind the picture, out of reach of
                    // the pointer. Screen readers still find and press them.
                    v.children(header).children(dock).child(stage.occlude())
                } else {
                    v.child(stage).children(dock).children(header)
                }
            })
            .children(list)
            .when_some(
                self.workspace_bar(window, cx, controls::time_label),
                |v, bar| v.child(bar),
            );
        let column = seat.map(|seat| (seat.form, self.tools_panel(seat, window, cx)));
        let below = matches!(column, Some((side::Form::Below, _)));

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
            .text_color(t.text)
            .font_family(a.ui_font_name().to_owned())
            .bg(t.bg)
            .on_key_down(cx.listener(move |view, key, window, cx| view.key(owner, key, window, cx)))
            .child(Self::watch_pointer(cx))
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
                    .children(bar)
                    .child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .w_full()
                            .flex()
                            .when(below, |body| body.flex_col())
                            .child(picture)
                            .children(column.map(|(_, column)| column)),
                    )
                    .children(self.tools_drag_layer(cx))
                    .when(self.gallery.dragging(), |body| {
                        body.children(self.gallery_drag_layer(cx))
                    }),
            )
            .when_some(self.titlebar_preset_overlay(t, window, cx), |v, panel| {
                v.child(panel)
            })
            .when_some(self.speed_overlay(window, cx), |v, panel| v.child(panel))
            .when_some(self.more_overlay(window, cx), |v, panel| v.child(panel))
            .when_some(self.gallery_menu_overlay(window, cx), |v, panel| {
                v.child(panel)
            })
            .when_some(self.tools_menu_overlay(window, cx), |v, panel| {
                v.child(panel)
            })
            .when_some(self.stage_menu_overlay(window, cx), |v, panel| {
                v.child(panel)
            })
            .when_some(self.audio_overlay(window, cx), |v, panel| v.child(panel))
            .when_some(self.output_overlay(cx), |v, panel| v.child(panel))
            .when_some(self.subtitle_overlay(window, cx), |v, panel| v.child(panel))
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
            .when_some(self.feed_overlay(window, cx), |v, panel| v.child(panel))
            .when_some(self.plugins.as_ref(), |v, panel| {
                v.child(self.plugins_overlay(panel, cx))
            })
            .when_some(self.palette.as_ref(), |v, panel| {
                v.child(self.palette_overlay(panel, window, cx))
            })
    }
}
