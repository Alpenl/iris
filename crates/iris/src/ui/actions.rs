//! GPUI action declarations, runtime `Keymap` binding with `!TextInput` firewall,
//! dynamic `key_hint` lookup, and `#root` action listener registration.

use gpui::{
    Action, App, Context, Div, Entity, InteractiveElement, KeyBinding, Menu, MenuItem, OsAction,
    SharedString, Stateful, SystemMenuType, Window, actions,
};
use iris_app::{PhotoHistoryAction, WorkbenchDomainChanges};
use iris_core::keymap::{self, Keymap};
use iris_core::locale::UiLocale;

use super::WindowShell;
use super::views::model_listener;
use crate::platform;

actions!(
    iris,
    [
        TogglePause,
        SeekBackwardExact,
        SeekForwardExact,
        SeekBackwardLarge,
        SeekForwardLarge,
        FrameBack,
        FrameForward,
        VolumeUp,
        VolumeDown,
        ToggleMute,
        SpeedDown,
        SpeedUp,
        ResetSpeed,
        ToggleLoop,
        CyclePlaybackMode,
        CycleAbLoop,
        ClearAbLoop,
        ToggleDirectory,
        ToggleSearch,
        RefreshDirectory,
        ToggleFullscreen,
        CycleWindowSize,
        ExitFullscreen,
        OpenSettings,
        OpenCommandPalette,
        ToggleAlwaysOnTop,
        ToggleWindowFrame,
        ToggleInfo,
        CyclePreset,
        TogglePrivacyMode,
        TakeScreenshot,
        CycleAspect,
        ToggleSubs,
        CycleSub,
        SubSeekPrev,
        SubSeekNext,
        SubDelayBack,
        SubDelayForward,
        SubDelayReset,
        CycleAudio,
        AudioDelayBack,
        AudioDelayForward,
        AudioDelayReset,
        LoadSubtitle,
        PrevChapter,
        NextChapter,
        JumpToTime,
        AddTimeMarker,
        PrevTimeMarker,
        NextTimeMarker,
        ToggleImageSize,
        FitImage,
        ZoomIn,
        ZoomOut,
        RotateCw,
        RotateCcw,
        ToggleHFlip,
        ToggleVFlip,
        ToggleFilmstrip,
        ToggleSlideshow,
        OpenNextMedia,
        OpenPreviousMedia,
        NextPhoto,
        PreviousPhoto,
        ComparePhotos,
        PhotoGallery,
        ShuffleSlideshow,
        KeepPhotoView,
        PeekPhoto,
        UndoPhotoMark,
        RedoPhotoMark,
        TogglePhotoRejection,
        NewWindow,
        OpenFile,
        OpenFolder,
        OpenStreamUrl,
        ResetAppearance,
        UiSizeUp,
        UiSizeDown,
        UiSizeReset,
        ToggleFavorite,
        HideApp,
        CloseWindow,
        MinimizeWindow,
        ZoomWindow,
        OsCut,
        OsCopy,
        OsPaste,
        OsSelectAll,
        Quit
    ]
);

#[derive(Clone, PartialEq, Debug, Action)]
#[action(namespace = iris, no_json)]
pub(super) struct TriggerPluginCommand {
    pub(super) plugin_id: String,
    pub(super) command_id: String,
}

#[derive(Clone, PartialEq, Debug, Action)]
#[action(namespace = iris, no_json)]
pub(super) struct ActivatePreset {
    pub(super) id: String,
}

#[derive(Clone, PartialEq, Debug, Action)]
#[action(namespace = iris, no_json)]
pub(super) struct RatePhoto(pub(super) u8);

impl RatePhoto {
    fn from_id(id: &str) -> Option<Self> {
        keymap::PHOTO_RATING_ACTIONS
            .iter()
            .position(|&action| action == id)
            .map(|stars| Self(stars as u8))
    }
}

fn push_action_binding(out: &mut Vec<KeyBinding>, action_id: &str, key: &str, ctx: &'static str) {
    if key.is_empty() {
        return;
    }
    if gpui::Keystroke::parse(key).is_err() {
        log::warn!("skipping invalid keystroke '{key}' for action '{action_id}'");
        return;
    }
    let b = match action_id {
        "toggle_pause" => KeyBinding::new(key, TogglePause, Some(ctx)),
        "seek_back" => KeyBinding::new(key, SeekBackwardExact, Some(ctx)),
        "seek_forward" => KeyBinding::new(key, SeekForwardExact, Some(ctx)),
        "seek_back_large" => KeyBinding::new(key, SeekBackwardLarge, Some(ctx)),
        "seek_forward_large" => KeyBinding::new(key, SeekForwardLarge, Some(ctx)),
        "frame_back" => KeyBinding::new(key, FrameBack, Some(ctx)),
        "frame_forward" => KeyBinding::new(key, FrameForward, Some(ctx)),
        "volume_up" => KeyBinding::new(key, VolumeUp, Some(ctx)),
        "volume_down" => KeyBinding::new(key, VolumeDown, Some(ctx)),
        "toggle_mute" => KeyBinding::new(key, ToggleMute, Some(ctx)),
        "speed_down" => KeyBinding::new(key, SpeedDown, Some(ctx)),
        "speed_up" => KeyBinding::new(key, SpeedUp, Some(ctx)),
        "reset_speed" => KeyBinding::new(key, ResetSpeed, Some(ctx)),
        "toggle_loop" => KeyBinding::new(key, ToggleLoop, Some(ctx)),
        "cycle_playback_mode" => KeyBinding::new(key, CyclePlaybackMode, Some(ctx)),
        "cycle_ab_loop" => KeyBinding::new(key, CycleAbLoop, Some(ctx)),
        "clear_ab_loop" => KeyBinding::new(key, ClearAbLoop, Some(ctx)),
        "toggle_directory" => KeyBinding::new(key, ToggleDirectory, Some(ctx)),
        "toggle_search" => KeyBinding::new(key, ToggleSearch, Some(ctx)),
        "refresh_directory" => KeyBinding::new(key, RefreshDirectory, Some(ctx)),
        "toggle_fullscreen" => KeyBinding::new(key, ToggleFullscreen, Some(ctx)),
        "cycle_window_size" => KeyBinding::new(key, CycleWindowSize, Some(ctx)),
        "open_settings" => KeyBinding::new(key, OpenSettings, Some(ctx)),
        "open_palette" => KeyBinding::new(key, OpenCommandPalette, Some(ctx)),
        "toggle_always_on_top" => KeyBinding::new(key, ToggleAlwaysOnTop, Some(ctx)),
        "toggle_window_frame" => KeyBinding::new(key, ToggleWindowFrame, Some(ctx)),
        "toggle_info" => KeyBinding::new(key, ToggleInfo, Some(ctx)),
        "cycle_preset" => KeyBinding::new(key, CyclePreset, Some(ctx)),
        "toggle_privacy_mode" => KeyBinding::new(key, TogglePrivacyMode, Some(ctx)),
        "take_screenshot" => KeyBinding::new(key, TakeScreenshot, Some(ctx)),
        "cycle_aspect" => KeyBinding::new(key, CycleAspect, Some(ctx)),
        "toggle_subs" => KeyBinding::new(key, ToggleSubs, Some(ctx)),
        "cycle_sub" => KeyBinding::new(key, CycleSub, Some(ctx)),
        "sub_seek_prev" => KeyBinding::new(key, SubSeekPrev, Some(ctx)),
        "sub_seek_next" => KeyBinding::new(key, SubSeekNext, Some(ctx)),
        "sub_delay_back" => KeyBinding::new(key, SubDelayBack, Some(ctx)),
        "sub_delay_forward" => KeyBinding::new(key, SubDelayForward, Some(ctx)),
        "sub_delay_reset" => KeyBinding::new(key, SubDelayReset, Some(ctx)),
        "cycle_audio" => KeyBinding::new(key, CycleAudio, Some(ctx)),
        "audio_delay_back" => KeyBinding::new(key, AudioDelayBack, Some(ctx)),
        "audio_delay_forward" => KeyBinding::new(key, AudioDelayForward, Some(ctx)),
        "audio_delay_reset" => KeyBinding::new(key, AudioDelayReset, Some(ctx)),
        "load_subtitle" => KeyBinding::new(key, LoadSubtitle, Some(ctx)),
        "prev_chapter" => KeyBinding::new(key, PrevChapter, Some(ctx)),
        "next_chapter" => KeyBinding::new(key, NextChapter, Some(ctx)),
        "jump_to_time" => KeyBinding::new(key, JumpToTime, Some(ctx)),
        "add_time_marker" => KeyBinding::new(key, AddTimeMarker, Some(ctx)),
        "prev_time_marker" => KeyBinding::new(key, PrevTimeMarker, Some(ctx)),
        "next_time_marker" => KeyBinding::new(key, NextTimeMarker, Some(ctx)),
        "photo_prev" => KeyBinding::new(key, PreviousPhoto, Some(ctx)),
        "photo_next" => KeyBinding::new(key, NextPhoto, Some(ctx)),
        "photo_shuffle" => KeyBinding::new(key, ShuffleSlideshow, Some(ctx)),
        "photo_gallery" => KeyBinding::new(key, PhotoGallery, Some(ctx)),
        "photo_compare" => KeyBinding::new(key, ComparePhotos, Some(ctx)),
        "photo_keep_view" => KeyBinding::new(key, KeepPhotoView, Some(ctx)),
        "photo_peek" => KeyBinding::new(key, PeekPhoto, Some(ctx)),
        "photo_undo" => KeyBinding::new(key, UndoPhotoMark, Some(ctx)),
        "photo_redo" => KeyBinding::new(key, RedoPhotoMark, Some(ctx)),
        "photo_reject" => KeyBinding::new(key, TogglePhotoRejection, Some(ctx)),
        "open_prev" => KeyBinding::new(key, OpenPreviousMedia, Some(ctx)),
        "open_next" => KeyBinding::new(key, OpenNextMedia, Some(ctx)),
        "toggle_image_size" => KeyBinding::new(key, ToggleImageSize, Some(ctx)),
        "fit_image" => KeyBinding::new(key, FitImage, Some(ctx)),
        "zoom_in" => KeyBinding::new(key, ZoomIn, Some(ctx)),
        "zoom_out" => KeyBinding::new(key, ZoomOut, Some(ctx)),
        "rotate_cw" => KeyBinding::new(key, RotateCw, Some(ctx)),
        "rotate_ccw" => KeyBinding::new(key, RotateCcw, Some(ctx)),
        "toggle_hflip" => KeyBinding::new(key, ToggleHFlip, Some(ctx)),
        "toggle_vflip" => KeyBinding::new(key, ToggleVFlip, Some(ctx)),
        "toggle_filmstrip" => KeyBinding::new(key, ToggleFilmstrip, Some(ctx)),
        "toggle_slideshow" => KeyBinding::new(key, ToggleSlideshow, Some(ctx)),
        "open_file" => KeyBinding::new(key, OpenFile, Some(ctx)),
        "open_folder" => KeyBinding::new(key, OpenFolder, Some(ctx)),
        "open_url" => KeyBinding::new(key, OpenStreamUrl, Some(ctx)),
        "new_window" => KeyBinding::new(key, NewWindow, Some(ctx)),
        "toggle_favorite" => KeyBinding::new(key, ToggleFavorite, Some(ctx)),
        "quit" => KeyBinding::new(key, Quit, Some(ctx)),
        "exit_fullscreen" => KeyBinding::new(key, ExitFullscreen, Some(ctx)),
        "ui_size_up" => KeyBinding::new(key, UiSizeUp, Some(ctx)),
        "ui_size_down" => KeyBinding::new(key, UiSizeDown, Some(ctx)),
        "ui_size_reset" => KeyBinding::new(key, UiSizeReset, Some(ctx)),
        "reset_appearance" => KeyBinding::new(key, ResetAppearance, Some(ctx)),
        _ => {
            let Some(rating) = RatePhoto::from_id(action_id) else {
                return;
            };
            KeyBinding::new(key, rating, Some(ctx))
        }
    };
    out.push(b);
}

fn is_sidebar_nav_reserved_key(canonical_key: &str) -> bool {
    matches!(
        canonical_key,
        "up" | "down" | "home" | "end" | "enter" | "backspace" | "delete" | "[" | "]" | "/"
    )
}

fn is_sidebar_grid_nav_reserved_key(canonical_key: &str) -> bool {
    matches!(canonical_key, "left" | "right")
}

fn with_navigation_firewall(ctx: &'static str, canonical_key: &str) -> &'static str {
    if ctx == "Workspace && !TextInput && !Modal" && matches!(canonical_key, "pageup" | "pagedown")
    {
        return "Workspace && !TextInput && !Modal && !PhotoGallery";
    }
    if is_sidebar_grid_nav_reserved_key(canonical_key) {
        return match ctx {
            "Workspace && !TextInput && !Modal" => {
                "Workspace && !TextInput && !Modal && !SidebarGridNav && !PhotoGallery"
            }
            "Viewport" => "Viewport && !SidebarGridNav",
            "Viewport && media == video" => "Viewport && media == video && !SidebarGridNav",
            "Viewport && media == image" => "Viewport && media == image && !SidebarGridNav",
            "Viewport && media == audio" => "Viewport && media == audio && !SidebarGridNav",
            _ => ctx,
        };
    }
    if !is_sidebar_nav_reserved_key(canonical_key) {
        return ctx;
    }
    match ctx {
        "Workspace && !TextInput && !Modal" => {
            "Workspace && !TextInput && !Modal && !SidebarNav && !PhotoGallery"
        }
        "Viewport" => "Viewport && !SidebarNav",
        "Viewport && media == video" => "Viewport && media == video && !SidebarNav",
        "Viewport && media == image" => "Viewport && media == image && !SidebarNav",
        "Viewport && media == audio" => "Viewport && media == audio && !SidebarNav",
        _ => ctx,
    }
}

/// Clears and re-applies all active keyboard bindings from `keymap` at runtime.
pub(crate) fn rebind_keys(cx: &mut App, keymap: &Keymap) {
    cx.clear_key_bindings();
    cx.bind_keys(runtime_bindings(keymap));
}

pub(super) fn runtime_bindings(keymap: &Keymap) -> Vec<KeyBinding> {
    let mut bindings = Vec::with_capacity(104);

    if platform::IS_MACOS {
        bindings.extend([
            KeyBinding::new("cmd-h", HideApp, Some("Workspace")),
            KeyBinding::new("cmd-w", CloseWindow, Some("Workspace")),
            KeyBinding::new("cmd-m", MinimizeWindow, Some("Workspace")),
            // Populate macOS `Edit` NSMenu key equivalents for native panels (`NSOpenPanel`)
            // without intercepting Iris's own `TextField` key-down handlers.
            KeyBinding::new("cmd-x", OsCut, Some("OsMenuOnly")),
            KeyBinding::new("cmd-c", OsCopy, Some("OsMenuOnly")),
            KeyBinding::new("cmd-v", OsPaste, Some("OsMenuOnly")),
            KeyBinding::new("cmd-a", OsSelectAll, Some("OsMenuOnly")),
        ]);
    }

    for entry in keymap::actions() {
        let key = keymap.effective_key(entry.id);
        if keymap::reserved_shortcut(&key).is_some() {
            continue;
        }
        let Some(binding) = keymap::gpui_binding(&key) else {
            continue;
        };
        for &ctx in entry.gpui_contexts(&key) {
            push_action_binding(
                &mut bindings,
                entry.id,
                &binding,
                with_navigation_firewall(ctx, &key),
            );
        }
    }

    if platform::IS_MACOS {
        // Keep `⌘Q` unconditionally bound on macOS so schemes like `MpvClassic` (`q`) or
        // unbound `quit` never break standard macOS application quit (including inside modals).
        bindings.push(KeyBinding::new("cmd-q", Quit, Some("Workspace")));
    }

    for (key, action) in keymap::RESERVED_SHORTCUTS {
        let context = match action {
            "exit_fullscreen" => "Workspace && !TextInput",
            "reset_appearance" => "Workspace || ShortcutRecorder",
            "open_palette" => "Workspace && !Modal",
            _ => "Workspace && !Modal",
        };
        push_action_binding(&mut bindings, action, key, context);
    }

    for (plugin_id, cmd_id, key) in keymap.plugin_bindings() {
        if keymap::reserved_shortcut(key).is_none()
            && let Some(binding) = keymap::gpui_binding(key)
            && gpui::Keystroke::parse(&binding).is_ok()
            && let Some(ctx) = keymap::effective_gpui_context("Workspace", key)
        {
            bindings.push(KeyBinding::new(
                &binding,
                TriggerPluginCommand {
                    plugin_id: plugin_id.to_string(),
                    command_id: cmd_id.to_string(),
                },
                Some(with_navigation_firewall(ctx, key)),
            ));
        }
    }

    for (preset_id, key) in keymap.preset_bindings() {
        if keymap::reserved_shortcut(key).is_none()
            && let Some(binding) = keymap::gpui_binding(key)
            && gpui::Keystroke::parse(&binding).is_ok()
            && let Some(ctx) = keymap::effective_gpui_context("Workspace", key)
        {
            bindings.push(KeyBinding::new(
                &binding,
                ActivatePreset {
                    id: preset_id.to_string(),
                },
                Some(with_navigation_firewall(ctx, key)),
            ));
        }
    }

    bindings
}

impl WindowShell {
    /// Returns the live formatted shortcut label for `action_id` under the active `Keymap`.
    pub(in crate::ui) fn key_hint(&self, action_id: &str) -> Option<SharedString> {
        let action_id = match action_id {
            "toggle_image_size" if self.space_controls_animation() => return None,
            "toggle_pause" if self.photo_animated() => {
                if !self.space_controls_animation() {
                    return None;
                }
                "toggle_image_size"
            }
            _ => action_id,
        };
        self.app
            .workbench()
            .key_hint_string(action_id, platform::IS_MACOS)
            .map(SharedString::from)
    }

    fn space_controls_animation(&self) -> bool {
        self.photo_animated() && self.keymap().effective_key("toggle_image_size") == "space"
    }

    // Only the image context's Space binding changes with animated media.
    // Explicit 1:1 controls and remapped size shortcuts keep their meaning.
    fn photo_size_key(
        &mut self,
        action: &ToggleImageSize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.space_controls_animation() {
            self.toggle_photo_animation(cx);
        } else {
            self.toggle_image_size(action, window, cx);
        }
    }

    fn ui_size_up(&mut self, _: &UiSizeUp, _: &mut Window, cx: &mut Context<Self>) {
        let changes = self.app.workbench_mut().step_ui_size(1);
        self.finish_ui_size_change(changes, cx);
    }

    fn ui_size_down(&mut self, _: &UiSizeDown, _: &mut Window, cx: &mut Context<Self>) {
        let changes = self.app.workbench_mut().step_ui_size(-1);
        self.finish_ui_size_change(changes, cx);
    }

    fn ui_size_reset(&mut self, _: &UiSizeReset, _: &mut Window, cx: &mut Context<Self>) {
        let changes = self.app.workbench_mut().reset_ui_size();
        self.finish_ui_size_change(changes, cx);
    }

    fn finish_ui_size_change(&mut self, changes: WorkbenchDomainChanges, cx: &mut Context<Self>) {
        self.apply_workbench_changes(changes, None, cx);
        let loc = self.ui_locale();
        let mut message = super::strings::presets::ui_size_label(self.settings().ui_size, loc);
        if let Some(key) = self.key_hint("ui_size_reset") {
            message.push_str(&format!(" · {key} {}", loc.pick("恢复", "Reset")));
        }
        self.show_toast(message, cx);
    }

    pub(super) fn reset_appearance_action(
        &mut self,
        _: &ResetAppearance,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.reset_appearance(window, cx);
    }

    /// Dispatches a canonical keymap `action_id` directly on `WindowShell`.
    /// Shared by Command Palette, custom toolbar `ActionButton`s, and mouse action bindings.
    pub(in crate::ui) fn dispatch_action_id(
        &mut self,
        action_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        match action_id {
            "toggle_pause" => self.toggle_pause(&TogglePause, window, cx),
            "seek_back" => self.seek_back(&SeekBackwardExact, window, cx),
            "seek_forward" => self.seek_forward(&SeekForwardExact, window, cx),
            "seek_back_large" => self.seek_back_large(&SeekBackwardLarge, window, cx),
            "seek_forward_large" => self.seek_forward_large(&SeekForwardLarge, window, cx),
            "frame_back" => self.frame_back(&FrameBack, window, cx),
            "frame_forward" => self.frame_forward(&FrameForward, window, cx),
            "volume_up" => self.volume_up(&VolumeUp, window, cx),
            "volume_down" => self.volume_down(&VolumeDown, window, cx),
            "toggle_mute" => self.toggle_mute(&ToggleMute, window, cx),
            "speed_down" => self.step_speed_fine(-1, cx),
            "speed_up" => self.step_speed_fine(1, cx),
            "reset_speed" => self.reset_speed(&ResetSpeed, window, cx),
            "toggle_loop" => self.toggle_loop(&ToggleLoop, window, cx),
            "cycle_playback_mode" => self.cycle_playback_mode(&CyclePlaybackMode, window, cx),
            "cycle_ab_loop" => self.cycle_ab_loop(&CycleAbLoop, window, cx),
            "clear_ab_loop" => self.clear_ab_loop(&ClearAbLoop, window, cx),
            "toggle_directory" => self.toggle_directory(&ToggleDirectory, window, cx),
            "toggle_search" => self.toggle_search(&ToggleSearch, window, cx),
            "refresh_directory" => self.refresh_directory(&RefreshDirectory, window, cx),
            "open_settings" => self.open_settings(&OpenSettings, window, cx),
            "open_palette" => self.open_command_palette(&OpenCommandPalette, window, cx),
            "toggle_always_on_top" => self.toggle_always_on_top(&ToggleAlwaysOnTop, window, cx),
            "toggle_window_frame" => {
                self.toggle_window_frame_action(&ToggleWindowFrame, window, cx)
            }
            "toggle_info" => self.toggle_info(&ToggleInfo, window, cx),
            "cycle_preset" => self.cycle_preset_action(&CyclePreset, window, cx),
            "toggle_privacy_mode" => self.toggle_privacy_mode(&TogglePrivacyMode, window, cx),
            "take_screenshot" => self.take_screenshot(&TakeScreenshot, window, cx),
            "cycle_aspect" => self.cycle_aspect(&CycleAspect, window, cx),
            "toggle_fullscreen" => self.toggle_fullscreen(&ToggleFullscreen, window, cx),
            "cycle_window_size" => self.cycle_window_size(&CycleWindowSize, window, cx),
            "exit_fullscreen" => self.exit_fullscreen(&ExitFullscreen, window, cx),
            "toggle_subs" => self.toggle_subs(&ToggleSubs, window, cx),
            "cycle_sub" => self.cycle_sub(&CycleSub, window, cx),
            "sub_seek_prev" => self.sub_seek_prev(&SubSeekPrev, window, cx),
            "sub_seek_next" => self.sub_seek_next(&SubSeekNext, window, cx),
            "sub_delay_back" => self.sub_delay_back(&SubDelayBack, window, cx),
            "sub_delay_forward" => self.sub_delay_forward(&SubDelayForward, window, cx),
            "sub_delay_reset" => self.sub_delay_reset(&SubDelayReset, window, cx),
            "cycle_audio" => self.cycle_audio(&CycleAudio, window, cx),
            "audio_delay_back" => self.audio_delay_back(&AudioDelayBack, window, cx),
            "audio_delay_forward" => self.audio_delay_forward(&AudioDelayForward, window, cx),
            "audio_delay_reset" => self.audio_delay_reset(&AudioDelayReset, window, cx),
            "load_subtitle" => self.load_subtitle(&LoadSubtitle, window, cx),
            "prev_chapter" => self.prev_chapter(&PrevChapter, window, cx),
            "next_chapter" => self.next_chapter(&NextChapter, window, cx),
            "jump_to_time" => self.jump_to_time(&JumpToTime, window, cx),
            "add_time_marker" => self.add_time_marker(&AddTimeMarker, window, cx),
            "prev_time_marker" => self.prev_time_marker(&PrevTimeMarker, window, cx),
            "next_time_marker" => self.next_time_marker(&NextTimeMarker, window, cx),
            "toggle_image_size" => self.toggle_image_size(&ToggleImageSize, window, cx),
            "fit_image" => self.fit_image(&FitImage, window, cx),
            "zoom_in" => self.zoom_in(&ZoomIn, window, cx),
            "zoom_out" => self.zoom_out(&ZoomOut, window, cx),
            "rotate_cw" => self.rotate_cw(&RotateCw, window, cx),
            "rotate_ccw" => self.rotate_ccw(&RotateCcw, window, cx),
            "toggle_hflip" => self.toggle_hflip(&ToggleHFlip, window, cx),
            "toggle_vflip" => self.toggle_vflip(&ToggleVFlip, window, cx),
            "toggle_filmstrip" => self.toggle_filmstrip(&ToggleFilmstrip, window, cx),
            "toggle_slideshow" => self.toggle_slideshow(&ToggleSlideshow, window, cx),
            "photo_prev" => self.prev_photo(&PreviousPhoto, window, cx),
            "photo_next" => self.next_photo(&NextPhoto, window, cx),
            "photo_compare" => self.toggle_photo_compare(cx),
            "photo_gallery" => self.toggle_gallery(cx),
            "photo_shuffle" => self.toggle_slideshow_shuffle(cx),
            "photo_keep_view" => self.toggle_keep_photo_view(cx),
            "photo_peek" => self.toggle_image_size(&ToggleImageSize, window, cx),
            "photo_undo" => self.replay_photo_edit(PhotoHistoryAction::Undo, cx),
            "photo_redo" => self.replay_photo_edit(PhotoHistoryAction::Redo, cx),
            "photo_reject" => self.toggle_photo_rejection(None, cx),
            "open_prev" => self.prev_item(&OpenPreviousMedia, window, cx),
            "open_next" => self.next_item(&OpenNextMedia, window, cx),
            "open_file" => self.open_file(&OpenFile, window, cx),
            "open_folder" => self.open_folder(&OpenFolder, window, cx),
            "open_url" => self.open_stream_url_action(&OpenStreamUrl, window, cx),
            "new_window" => self.new_window(&NewWindow, window, cx),
            "import_playlist" => self.prompt_import_playlist(window, cx),
            "export_playlist" => self.prompt_export_playlist(window, cx),
            "copy_markers_markdown" => self.copy_markers_markdown(cx),
            "copy_markers_ffmetadata" => self.copy_markers_ffmetadata(cx),
            "ui_size_up" => self.ui_size_up(&UiSizeUp, window, cx),
            "ui_size_down" => self.ui_size_down(&UiSizeDown, window, cx),
            "ui_size_reset" => self.ui_size_reset(&UiSizeReset, window, cx),
            "reset_appearance" => self.reset_appearance(window, cx),
            "toggle_favorite" => self.toggle_favorite(&ToggleFavorite, window, cx),
            "quit" => cx.quit(),
            _ => {
                if let Some(rating) = RatePhoto::from_id(action_id) {
                    self.rate_photo(&rating, window, cx);
                    return true;
                }
                if let Some(preset_id) = action_id.strip_prefix("preset:")
                    && !preset_id.is_empty()
                {
                    self.activate_preset_action(
                        &ActivatePreset {
                            id: preset_id.to_owned(),
                        },
                        window,
                        cx,
                    );
                    return true;
                }
                if let Some(rest) = action_id.strip_prefix("plugin:")
                    && let Some((pid, cid)) = rest.split_once(':')
                    && !pid.is_empty()
                    && !cid.is_empty()
                    && !cid.contains(':')
                {
                    self.invoke_plugin_command(pid, cid, window, cx);
                    return true;
                }
                return false;
            }
        }
        true
    }
}

pub(super) fn bind_window_actions(
    root: Stateful<Div>,
    model: &Entity<WindowShell>,
) -> Stateful<Div> {
    root.on_action(model_listener(model, WindowShell::toggle_pause))
        .on_action(model_listener(model, WindowShell::seek_back))
        .on_action(model_listener(model, WindowShell::seek_forward))
        .on_action(model_listener(model, WindowShell::seek_back_large))
        .on_action(model_listener(model, WindowShell::seek_forward_large))
        .on_action(model_listener(model, WindowShell::frame_back))
        .on_action(model_listener(model, WindowShell::frame_forward))
        .on_action(model_listener(model, WindowShell::volume_up))
        .on_action(model_listener(model, WindowShell::volume_down))
        .on_action(model_listener(model, WindowShell::toggle_mute))
        .on_action(model_listener(model, WindowShell::speed_down))
        .on_action(model_listener(model, WindowShell::speed_up))
        .on_action(model_listener(model, WindowShell::reset_speed))
        .on_action(model_listener(model, WindowShell::toggle_loop))
        .on_action(model_listener(model, WindowShell::cycle_playback_mode))
        .on_action(model_listener(model, WindowShell::cycle_ab_loop))
        .on_action(model_listener(model, WindowShell::clear_ab_loop))
        .on_action(model_listener(model, WindowShell::toggle_directory))
        .on_action(model_listener(model, WindowShell::toggle_search))
        .on_action(model_listener(model, WindowShell::refresh_directory))
        .on_action(model_listener(model, WindowShell::open_settings))
        .on_action(model_listener(model, WindowShell::open_command_palette))
        .on_action(model_listener(model, WindowShell::toggle_always_on_top))
        .on_action(model_listener(
            model,
            WindowShell::toggle_window_frame_action,
        ))
        .on_action(model_listener(model, WindowShell::toggle_info))
        .on_action(model_listener(model, WindowShell::cycle_preset_action))
        .on_action(model_listener(model, WindowShell::toggle_privacy_mode))
        .on_action(model_listener(model, WindowShell::activate_preset_action))
        .on_action(model_listener(model, WindowShell::take_screenshot))
        .on_action(model_listener(model, WindowShell::cycle_aspect))
        .on_action(model_listener(model, WindowShell::toggle_fullscreen))
        .on_action(model_listener(model, WindowShell::cycle_window_size))
        .on_action(model_listener(model, WindowShell::exit_fullscreen))
        .on_action(model_listener(model, WindowShell::toggle_subs))
        .on_action(model_listener(model, WindowShell::cycle_sub))
        .on_action(model_listener(model, WindowShell::sub_seek_prev))
        .on_action(model_listener(model, WindowShell::sub_seek_next))
        .on_action(model_listener(model, WindowShell::sub_delay_back))
        .on_action(model_listener(model, WindowShell::sub_delay_forward))
        .on_action(model_listener(model, WindowShell::sub_delay_reset))
        .on_action(model_listener(model, WindowShell::cycle_audio))
        .on_action(model_listener(model, WindowShell::audio_delay_back))
        .on_action(model_listener(model, WindowShell::audio_delay_forward))
        .on_action(model_listener(model, WindowShell::audio_delay_reset))
        .on_action(model_listener(model, WindowShell::load_subtitle))
        .on_action(model_listener(model, WindowShell::prev_chapter))
        .on_action(model_listener(model, WindowShell::next_chapter))
        .on_action(model_listener(model, WindowShell::jump_to_time))
        .on_action(model_listener(model, WindowShell::add_time_marker))
        .on_action(model_listener(model, WindowShell::prev_time_marker))
        .on_action(model_listener(model, WindowShell::next_time_marker))
        .on_action(model_listener(model, WindowShell::photo_size_key))
        .on_action(model_listener(model, WindowShell::fit_image))
        .on_action(model_listener(model, WindowShell::zoom_in))
        .on_action(model_listener(model, WindowShell::zoom_out))
        .on_action(model_listener(model, WindowShell::rotate_cw))
        .on_action(model_listener(model, WindowShell::rotate_ccw))
        .on_action(model_listener(model, WindowShell::toggle_hflip))
        .on_action(model_listener(model, WindowShell::toggle_vflip))
        .on_action(model_listener(model, WindowShell::toggle_filmstrip))
        .on_action(model_listener(model, WindowShell::toggle_slideshow))
        .on_action(model_listener(model, WindowShell::next_item))
        .on_action(model_listener(model, WindowShell::prev_item))
        .on_action(model_listener(model, WindowShell::next_photo))
        .on_action(model_listener(model, WindowShell::prev_photo))
        .on_action(model_listener(model, WindowShell::rate_photo))
        .on_action(model_listener(
            model,
            |this, _: &ShuffleSlideshow, _, cx| {
                this.toggle_slideshow_shuffle(cx);
            },
        ))
        .on_action(model_listener(model, |this, _: &PhotoGallery, _, cx| {
            this.toggle_gallery(cx);
        }))
        .on_action(model_listener(model, |this, _: &ComparePhotos, _, cx| {
            this.toggle_photo_compare(cx);
        }))
        .on_action(model_listener(model, |this, _: &KeepPhotoView, _, cx| {
            this.toggle_keep_photo_view(cx);
        }))
        .on_action(model_listener(model, |this, _: &PeekPhoto, window, cx| {
            this.begin_photo_peek(window, cx);
        }))
        .on_action(model_listener(model, |this, _: &UndoPhotoMark, _, cx| {
            this.replay_photo_edit(PhotoHistoryAction::Undo, cx);
        }))
        .on_action(model_listener(model, |this, _: &RedoPhotoMark, _, cx| {
            this.replay_photo_edit(PhotoHistoryAction::Redo, cx);
        }))
        .on_action(model_listener(
            model,
            |this, _: &TogglePhotoRejection, _, cx| {
                this.toggle_photo_rejection(None, cx);
            },
        ))
        .on_action(model_listener(model, WindowShell::new_window))
        .on_action(model_listener(model, WindowShell::open_file))
        .on_action(model_listener(model, WindowShell::open_folder))
        .on_action(model_listener(model, WindowShell::open_stream_url_action))
        .on_action(model_listener(
            model,
            WindowShell::trigger_plugin_command_action,
        ))
        .on_action(model_listener(model, WindowShell::ui_size_up))
        .on_action(model_listener(model, WindowShell::ui_size_down))
        .on_action(model_listener(model, WindowShell::ui_size_reset))
        .on_action(model_listener(model, WindowShell::reset_appearance_action))
        .on_action(model_listener(model, WindowShell::toggle_favorite))
        .on_action(model_listener(
            model,
            |this, _: &CloseWindow, window, cx| {
                this.close_window(window, cx);
            },
        ))
        .on_action(|_: &MinimizeWindow, window, _| window.minimize_window())
        .on_action(model_listener(model, |this, _: &ZoomWindow, window, cx| {
            this.request_maximize(window, cx);
        }))
}

/// Builds the localized native macOS/Windows application menu bar for `locale`.
pub(crate) fn app_menus(locale: UiLocale) -> Vec<Menu> {
    use super::strings::{actions::action_title, chrome};

    let mut app_items = vec![
        MenuItem::action(action_title(locale, "open_settings"), OpenSettings),
        MenuItem::action(
            action_title(locale, "toggle_privacy_mode"),
            TogglePrivacyMode,
        ),
        MenuItem::separator(),
    ];
    if platform::IS_MACOS {
        app_items.push(MenuItem::os_submenu(
            locale.pick("服务", "Services"),
            SystemMenuType::Services,
        ));
        app_items.push(MenuItem::separator());
        app_items.push(MenuItem::action(
            locale.pick("隐藏 Iris", "Hide Iris"),
            HideApp,
        ));
        app_items.push(MenuItem::separator());
    }
    app_items.push(MenuItem::action(action_title(locale, "quit"), Quit));

    let mut file_items = vec![
        MenuItem::action(action_title(locale, "new_window"), NewWindow),
        MenuItem::separator(),
        MenuItem::action(action_title(locale, "open_file"), OpenFile),
    ];
    if !platform::IS_MACOS {
        file_items.push(MenuItem::action(
            action_title(locale, "open_folder"),
            OpenFolder,
        ));
    }
    file_items.extend([
        MenuItem::action(chrome::open_stream_label(locale), OpenStreamUrl),
        MenuItem::separator(),
        MenuItem::action(action_title(locale, "toggle_search"), ToggleSearch),
        MenuItem::action(action_title(locale, "refresh_directory"), RefreshDirectory),
        MenuItem::separator(),
        MenuItem::action(action_title(locale, "take_screenshot"), TakeScreenshot),
    ]);
    if platform::IS_MACOS {
        file_items.push(MenuItem::separator());
        file_items.push(MenuItem::action(
            locale.pick("关闭窗口", "Close Window"),
            CloseWindow,
        ));
    }

    let mut menus = vec![
        Menu {
            name: "Iris".into(),
            items: app_items,
        },
        Menu {
            name: locale.pick("文件", "File").into(),
            items: file_items,
        },
    ];

    if platform::IS_MACOS {
        menus.push(Menu {
            name: locale.pick("编辑", "Edit").into(),
            items: vec![
                MenuItem::os_action(locale.pick("剪切", "Cut"), OsCut, OsAction::Cut),
                MenuItem::os_action(locale.pick("拷贝", "Copy"), OsCopy, OsAction::Copy),
                MenuItem::os_action(locale.pick("粘贴", "Paste"), OsPaste, OsAction::Paste),
                MenuItem::separator(),
                MenuItem::os_action(
                    locale.pick("全选", "Select All"),
                    OsSelectAll,
                    OsAction::SelectAll,
                ),
            ],
        });
    }

    menus.push(Menu {
        name: locale.pick("播放", "Playback").into(),
        items: vec![
            MenuItem::action(action_title(locale, "toggle_pause"), TogglePause),
            MenuItem::action(action_title(locale, "toggle_mute"), ToggleMute),
            MenuItem::action(action_title(locale, "toggle_loop"), ToggleLoop),
            MenuItem::action(
                action_title(locale, "cycle_playback_mode"),
                CyclePlaybackMode,
            ),
            MenuItem::separator(),
            MenuItem::action(action_title(locale, "prev_chapter"), PrevChapter),
            MenuItem::action(action_title(locale, "next_chapter"), NextChapter),
            MenuItem::separator(),
            MenuItem::action(action_title(locale, "open_prev"), OpenPreviousMedia),
            MenuItem::action(action_title(locale, "open_next"), OpenNextMedia),
        ],
    });

    let mut view_items = vec![
        MenuItem::action(action_title(locale, "open_palette"), OpenCommandPalette),
        MenuItem::action(action_title(locale, "cycle_preset"), CyclePreset),
        MenuItem::action(chrome::reset_appearance_label(locale), ResetAppearance),
        MenuItem::separator(),
        MenuItem::action(action_title(locale, "toggle_directory"), ToggleDirectory),
        MenuItem::action(chrome::media_info_label(locale), ToggleInfo),
    ];
    if !platform::IS_MACOS {
        view_items.push(MenuItem::action(
            action_title(locale, "toggle_always_on_top"),
            ToggleAlwaysOnTop,
        ));
        view_items.push(MenuItem::action(
            action_title(locale, "toggle_window_frame"),
            ToggleWindowFrame,
        ));
    }
    view_items.push(MenuItem::action(
        action_title(locale, "cycle_aspect"),
        CycleAspect,
    ));
    if !platform::IS_MACOS {
        view_items.push(MenuItem::separator());
        view_items.push(MenuItem::action(
            action_title(locale, "toggle_fullscreen"),
            ToggleFullscreen,
        ));
    }
    menus.push(Menu {
        name: locale.pick("视图", "View").into(),
        items: view_items,
    });

    if platform::IS_MACOS {
        menus.push(Menu {
            name: locale.pick("窗口", "Window").into(),
            items: vec![
                MenuItem::action(locale.pick("最小化", "Minimize"), MinimizeWindow),
                MenuItem::action(locale.pick("缩放", "Zoom"), ZoomWindow),
                MenuItem::separator(),
                MenuItem::action(
                    action_title(locale, "toggle_always_on_top"),
                    ToggleAlwaysOnTop,
                ),
                MenuItem::action(
                    action_title(locale, "toggle_window_frame"),
                    ToggleWindowFrame,
                ),
                MenuItem::action(action_title(locale, "toggle_fullscreen"), ToggleFullscreen),
            ],
        });
    }

    menus
}

#[cfg(test)]
mod tests {
    use super::super::strings::actions::{action_search_keywords, action_title};
    use super::*;

    #[test]
    fn catalog_actions_bind_and_supply_localized_titles_and_search_terms() {
        for action in keymap::actions() {
            let id = action.id;
            let mut bindings = Vec::new();
            push_action_binding(&mut bindings, id, "a", "Workspace");
            assert_eq!(bindings.len(), 1, "{id}");
            assert!(!action_search_keywords(id).is_empty(), "{id}");
            for loc in [UiLocale::ZhHans, UiLocale::En] {
                assert_ne!(action_title(loc, id), action_title(loc, ""), "{id}");
            }
        }
    }

    #[test]
    fn size_bindings_select_the_corresponding_actions() {
        for (id, expected) in [
            ("ui_size_up", &UiSizeUp as &dyn Action),
            ("ui_size_down", &UiSizeDown),
            ("ui_size_reset", &UiSizeReset),
        ] {
            let mut bindings = Vec::new();
            push_action_binding(&mut bindings, id, "a", "Workspace");
            assert!(expected.partial_eq(bindings[0].action()), "{id}");
        }
    }
}
