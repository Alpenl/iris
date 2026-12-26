//! GPUI action declarations, runtime `Keymap` binding with `!TextInput` firewall,
//! dynamic `key_hint` lookup, and `#root` action listener registration.

use std::rc::Rc;

use gpui::{
    Action, App, Context, Div, Entity, InteractiveElement, KeyBinding, KeyBindingContextPredicate,
    Menu, MenuItem, OsAction, SharedString, Stateful, SystemMenuType, Window, actions,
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
        FullscreenDisplay1,
        FullscreenDisplay2,
        CycleWindowSize,
        ExitFullscreen,
        OpenSettings,
        OpenCommandPalette,
        ToggleAlwaysOnTop,
        ToggleWindowFrame,
        ToggleInfo,
        ToggleStatsHud,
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
        AdvancePhoto,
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
        UndoPhotoMark,
        RedoPhotoMark,
        TogglePhotoRejection,
        TrashPhoto,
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
        SaveMarkdown,
        FindMarkdown,
        OsCut,
        OsCopy,
        OsPaste,
        OsSelectAll,
        ExitCustomWorkbench,
        RelaunchNormalMode,
        Quit
    ]
);

#[derive(Clone, PartialEq, Debug, Default, Action)]
#[action(namespace = iris, no_json)]
pub(super) struct SeekForwardExact {
    pub(super) key: String,
}

#[derive(Clone, PartialEq, Debug, Default, Action)]
#[action(namespace = iris, no_json)]
pub(super) struct HoldSpeedBoost {
    pub(super) key: String,
}

#[derive(Clone, PartialEq, Debug, Default, Action)]
#[action(namespace = iris, no_json)]
pub(super) struct PeekPhoto {
    pub(super) key: String,
}

#[derive(Clone, PartialEq, Debug, Action)]
#[action(namespace = iris, no_json)]
pub(in crate::ui) struct SelectCustomWorkbench {
    pub(in crate::ui) plugin_id: String,
}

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

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum VideoScale {
    Fit,
    Pixels(f32),
    Relative(f32),
}

#[derive(Clone, PartialEq, Debug, Action)]
#[action(namespace = iris, no_json)]
struct VideoWindowSize {
    scale: VideoScale,
}

fn video_window_size(id: &str) -> Option<VideoWindowSize> {
    Some(VideoWindowSize {
        scale: match id {
            "video_window_fit" => VideoScale::Fit,
            "video_window_half" => VideoScale::Pixels(0.5),
            "video_window_actual" => VideoScale::Pixels(1.0),
            "video_window_one_half" => VideoScale::Pixels(1.5),
            "video_window_double" => VideoScale::Pixels(2.0),
            _ => return None,
        },
    })
}

fn action_for_id(action_id: &str, canonical_key: &str) -> Option<Box<dyn Action>> {
    if let Some(size) = video_window_size(action_id) {
        return Some(Box::new(size));
    }
    Some(match action_id {
        "toggle_pause" => Box::new(TogglePause),
        "seek_back" => Box::new(SeekBackwardExact),
        "seek_forward" => Box::new(SeekForwardExact {
            key: canonical_key.to_owned(),
        }),
        "seek_back_large" => Box::new(SeekBackwardLarge),
        "seek_forward_large" => Box::new(SeekForwardLarge),
        "frame_back" => Box::new(FrameBack),
        "frame_forward" => Box::new(FrameForward),
        "volume_up" => Box::new(VolumeUp),
        "volume_down" => Box::new(VolumeDown),
        "toggle_mute" => Box::new(ToggleMute),
        "speed_down" => Box::new(SpeedDown),
        "speed_up" => Box::new(SpeedUp),
        "reset_speed" => Box::new(ResetSpeed),
        "hold_speed_boost" => Box::new(HoldSpeedBoost {
            key: canonical_key.to_owned(),
        }),
        "toggle_loop" => Box::new(ToggleLoop),
        "cycle_playback_mode" => Box::new(CyclePlaybackMode),
        "cycle_ab_loop" => Box::new(CycleAbLoop),
        "clear_ab_loop" => Box::new(ClearAbLoop),
        "toggle_directory" => Box::new(ToggleDirectory),
        "toggle_search" => Box::new(ToggleSearch),
        "refresh_directory" => Box::new(RefreshDirectory),
        "toggle_fullscreen" => Box::new(ToggleFullscreen),
        "fullscreen_display_1" => Box::new(FullscreenDisplay1),
        "fullscreen_display_2" => Box::new(FullscreenDisplay2),
        "cycle_window_size" => Box::new(CycleWindowSize),
        "open_settings" => Box::new(OpenSettings),
        "open_palette" => Box::new(OpenCommandPalette),
        "toggle_always_on_top" => Box::new(ToggleAlwaysOnTop),
        "toggle_window_frame" => Box::new(ToggleWindowFrame),
        "toggle_info" => Box::new(ToggleInfo),
        "toggle_stats_hud" => Box::new(ToggleStatsHud),
        "cycle_preset" => Box::new(CyclePreset),
        "toggle_privacy_mode" => Box::new(TogglePrivacyMode),
        "take_screenshot" => Box::new(TakeScreenshot),
        "cycle_aspect" => Box::new(CycleAspect),
        "toggle_subs" => Box::new(ToggleSubs),
        "cycle_sub" => Box::new(CycleSub),
        "sub_seek_prev" => Box::new(SubSeekPrev),
        "sub_seek_next" => Box::new(SubSeekNext),
        "sub_delay_back" => Box::new(SubDelayBack),
        "sub_delay_forward" => Box::new(SubDelayForward),
        "sub_delay_reset" => Box::new(SubDelayReset),
        "cycle_audio" => Box::new(CycleAudio),
        "audio_delay_back" => Box::new(AudioDelayBack),
        "audio_delay_forward" => Box::new(AudioDelayForward),
        "audio_delay_reset" => Box::new(AudioDelayReset),
        "load_subtitle" => Box::new(LoadSubtitle),
        "prev_chapter" => Box::new(PrevChapter),
        "next_chapter" => Box::new(NextChapter),
        "jump_to_time" => Box::new(JumpToTime),
        "add_time_marker" => Box::new(AddTimeMarker),
        "prev_time_marker" => Box::new(PrevTimeMarker),
        "next_time_marker" => Box::new(NextTimeMarker),
        "photo_prev" => Box::new(PreviousPhoto),
        "photo_next" => Box::new(NextPhoto),
        "photo_shuffle" => Box::new(ShuffleSlideshow),
        "photo_gallery" => Box::new(PhotoGallery),
        "photo_compare" => Box::new(ComparePhotos),
        "photo_keep_view" => Box::new(KeepPhotoView),
        "photo_peek" => Box::new(PeekPhoto {
            key: canonical_key.to_owned(),
        }),
        "photo_undo" => Box::new(UndoPhotoMark),
        "photo_redo" => Box::new(RedoPhotoMark),
        "photo_reject" => Box::new(TogglePhotoRejection),
        "photo_trash" => Box::new(TrashPhoto),
        "open_prev" => Box::new(OpenPreviousMedia),
        "open_next" => Box::new(OpenNextMedia),
        "photo_advance" => Box::new(AdvancePhoto),
        "toggle_image_size" => Box::new(ToggleImageSize),
        "fit_image" => Box::new(FitImage),
        "zoom_in" => Box::new(ZoomIn),
        "zoom_out" => Box::new(ZoomOut),
        "rotate_cw" => Box::new(RotateCw),
        "rotate_ccw" => Box::new(RotateCcw),
        "toggle_hflip" => Box::new(ToggleHFlip),
        "toggle_vflip" => Box::new(ToggleVFlip),
        "toggle_filmstrip" => Box::new(ToggleFilmstrip),
        "toggle_slideshow" => Box::new(ToggleSlideshow),
        "open_file" => Box::new(OpenFile),
        "open_folder" => Box::new(OpenFolder),
        "open_url" => Box::new(OpenStreamUrl),
        "new_window" => Box::new(NewWindow),
        "toggle_favorite" => Box::new(ToggleFavorite),
        "quit" => Box::new(Quit),
        "exit_fullscreen" => Box::new(ExitFullscreen),
        "ui_size_up" => Box::new(UiSizeUp),
        "ui_size_down" => Box::new(UiSizeDown),
        "ui_size_reset" => Box::new(UiSizeReset),
        "reset_appearance" => Box::new(ResetAppearance),
        _ => Box::new(RatePhoto::from_id(action_id)?),
    })
}

fn push_dynamic_binding(
    out: &mut Vec<KeyBinding>,
    key: &str,
    action: Box<dyn Action>,
    ctx: &'static str,
    label: &str,
    cx: &App,
) {
    if key.trim().is_empty() {
        return;
    }
    let predicate =
        KeyBindingContextPredicate::parse(ctx).expect("valid static key context predicate");
    match KeyBinding::load(key, action, Some(Rc::new(predicate)), false, None, cx) {
        Ok(binding) => out.push(binding),
        Err(_) => log::warn!("skipping invalid keystroke '{key}' for action '{label}'"),
    }
}

fn push_action_binding(
    out: &mut Vec<KeyBinding>,
    action_id: &str,
    canonical_key: &str,
    gpui_key: &str,
    ctx: &'static str,
    cx: &App,
) {
    let Some(action) = action_for_id(action_id, canonical_key) else {
        return;
    };
    push_dynamic_binding(out, gpui_key, action, ctx, action_id, cx);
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
    let bindings = runtime_bindings(keymap, cx);
    cx.bind_keys(bindings);
}

pub(super) fn runtime_bindings(keymap: &Keymap, cx: &App) -> Vec<KeyBinding> {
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

    bindings.push(KeyBinding::new(
        if platform::IS_MACOS {
            "cmd-s"
        } else {
            "ctrl-s"
        },
        SaveMarkdown,
        Some("MarkdownEditor"),
    ));

    bindings.push(KeyBinding::new(
        if platform::IS_MACOS {
            "cmd-f"
        } else {
            "ctrl-f"
        },
        FindMarkdown,
        Some("MarkdownEditor"),
    ));
    for entry in keymap::actions() {
        for key in keymap.effective_keys(entry.id) {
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
                    &key,
                    &binding,
                    with_navigation_firewall(ctx, &key),
                    cx,
                );
            }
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
        push_action_binding(&mut bindings, action, key, key, context, cx);
    }

    for (plugin_id, cmd_id, key) in keymap.plugin_bindings() {
        if keymap::reserved_shortcut(key).is_none()
            && let Some(binding) = keymap::gpui_binding(key)
            && let Some(ctx) = keymap::effective_gpui_context("Workspace", key)
        {
            push_dynamic_binding(
                &mut bindings,
                &binding,
                Box::new(TriggerPluginCommand {
                    plugin_id: plugin_id.to_string(),
                    command_id: cmd_id.to_string(),
                }),
                with_navigation_firewall(ctx, key),
                cmd_id,
                cx,
            );
        }
    }

    for (preset_id, key) in keymap.preset_bindings() {
        if keymap::reserved_shortcut(key).is_none()
            && let Some(binding) = keymap::gpui_binding(key)
            && let Some(ctx) = keymap::effective_gpui_context("Workspace", key)
        {
            push_dynamic_binding(
                &mut bindings,
                &binding,
                Box::new(ActivatePreset {
                    id: preset_id.to_string(),
                }),
                with_navigation_firewall(ctx, key),
                preset_id,
                cx,
            );
        }
    }

    // GPUI resolves shortcuts before KeyDown. Let focused workbench controls
    // consume their own keys instead of dispatching a second player action.
    for (context, keys) in [
        ("WorkbenchRange", &["left", "right", "up", "down"][..]),
        ("WorkbenchButton", &["enter", "space"][..]),
        ("EpisodeButton", &["enter", "space"][..]),
        ("WorkbenchNavigation", &["tab", "shift-tab"][..]),
    ] {
        bindings.extend(
            keys.iter()
                .map(|key| KeyBinding::new(key, gpui::NoAction {}, Some(context))),
        );
    }
    bindings
}

impl WindowShell {
    /// Returns the live formatted shortcut label for `action_id` under the active `Keymap`.
    pub(in crate::ui) fn key_hint(&self, action_id: &str) -> Option<SharedString> {
        let action_id = if action_id == "toggle_pause" && self.photo_animated() {
            "photo_advance"
        } else {
            action_id
        };
        self.app
            .workbench()
            .key_hint_string(action_id, platform::IS_MACOS)
            .map(SharedString::from)
    }

    fn advance_photo(&mut self, _: &AdvancePhoto, window: &mut Window, cx: &mut Context<Self>) {
        if self.catalog_ui.slideshow.is_active() {
            self.toggle_slideshow(&ToggleSlideshow, window, cx);
        } else if self.photo_animated() {
            self.toggle_photo_animation(cx);
        } else if self.playback_view().kind() == Some(iris_core::library::Kind::Photo)
            || self.photo_open_failed()
        {
            self.next_photo(&NextPhoto, window, cx);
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
        if let Some(size) = video_window_size(action_id) {
            self.resize_video_window(size.scale, window, cx);
            return true;
        }
        match action_id {
            "toggle_pause" => self.toggle_pause(&TogglePause, window, cx),
            "seek_back" => self.seek_back(&SeekBackwardExact, window, cx),
            "seek_forward" => self.seek_forward_immediate(cx),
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
            "toggle_stats_hud" => self.toggle_stats_hud(&ToggleStatsHud, window, cx),
            "cycle_preset" => self.cycle_preset_action(&CyclePreset, window, cx),
            "toggle_privacy_mode" => self.toggle_privacy_mode(&TogglePrivacyMode, window, cx),
            "take_screenshot" => self.take_screenshot(&TakeScreenshot, window, cx),
            "cycle_aspect" => self.cycle_aspect(&CycleAspect, window, cx),
            "toggle_fullscreen" => self.toggle_fullscreen(&ToggleFullscreen, window, cx),
            "fullscreen_display_1" => self.fullscreen_display_1(&FullscreenDisplay1, window, cx),
            "fullscreen_display_2" => self.fullscreen_display_2(&FullscreenDisplay2, window, cx),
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
            "photo_advance" => self.advance_photo(&AdvancePhoto, window, cx),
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
            "photo_trash" => self.trash_current_photo(window, cx),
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
            "exit_custom_workbench" => self.exit_custom_workbench_from_ui(
                iris_app::WorkbenchExitReason::UserExit,
                window,
                cx,
            ),
            "relaunch_normal_mode" => self.relaunch_normal_action(cx),
            "toggle_favorite" => self.toggle_favorite(&ToggleFavorite, window, cx),
            "quit" => crate::ui::WindowManager::request_quit(cx),
            _ => {
                if let Some(rating) = RatePhoto::from_id(action_id) {
                    self.rate_photo(&rating, window, cx);
                    return true;
                }
                if let Some(plugin_id) = action_id.strip_prefix("workbench:")
                    && !plugin_id.is_empty()
                {
                    self.open_custom_workbench_from_ui(plugin_id, window, cx);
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
        .on_action(model_listener(model, WindowShell::hold_speed_boost))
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
        .on_action(model_listener(model, WindowShell::toggle_stats_hud))
        .on_action(model_listener(model, WindowShell::cycle_preset_action))
        .on_action(model_listener(model, WindowShell::toggle_privacy_mode))
        .on_action(model_listener(model, WindowShell::activate_preset_action))
        .on_action(model_listener(model, WindowShell::take_screenshot))
        .on_action(model_listener(model, WindowShell::cycle_aspect))
        .on_action(model_listener(model, WindowShell::toggle_fullscreen))
        .on_action(model_listener(model, WindowShell::fullscreen_display_1))
        .on_action(model_listener(model, WindowShell::fullscreen_display_2))
        .on_action(model_listener(
            model,
            |this, size: &VideoWindowSize, w, cx| this.resize_video_window(size.scale, w, cx),
        ))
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
        .on_action(model_listener(model, WindowShell::toggle_image_size))
        .on_action(model_listener(model, WindowShell::advance_photo))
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
        .on_action(model_listener(
            model,
            |this, act: &PeekPhoto, window, cx| {
                this.begin_photo_peek(&act.key, window, cx);
            },
        ))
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
        .on_action(model_listener(model, |this, _: &TrashPhoto, window, cx| {
            this.trash_photo_key_action(window, cx);
        }))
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
        .on_action(model_listener(
            model,
            |this, act: &SelectCustomWorkbench, window, cx| {
                if !this.has_active_modal() {
                    this.overlays.close_menus();
                    this.open_custom_workbench_from_ui(&act.plugin_id, window, cx);
                }
            },
        ))
        .on_action(model_listener(
            model,
            |this, _: &ExitCustomWorkbench, window, cx| {
                this.exit_custom_workbench_from_ui(
                    iris_app::WorkbenchExitReason::UserExit,
                    window,
                    cx,
                );
            },
        ))
        .on_action(model_listener(
            model,
            |this, _: &RelaunchNormalMode, _, cx| {
                this.relaunch_normal_action(cx);
            },
        ))
        .on_action(model_listener(model, WindowShell::toggle_favorite))
        .on_action(model_listener(
            model,
            |this, _: &CloseWindow, window, cx| {
                this.close_window(window, cx);
            },
        ))
        .on_action(model_listener(
            model,
            |this, _: &MinimizeWindow, window, cx| {
                this.minimize_window(window, cx);
            },
        ))
        .on_action(|_: &ZoomWindow, window, _| platform::toggle_maximize(window))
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
        Menu::new("Iris").items(app_items),
        Menu::new(locale.pick("文件", "File")).items(file_items),
    ];

    if platform::IS_MACOS {
        menus.push(Menu::new(locale.pick("编辑", "Edit")).items([
            MenuItem::os_action(locale.pick("剪切", "Cut"), OsCut, OsAction::Cut),
            MenuItem::os_action(locale.pick("拷贝", "Copy"), OsCopy, OsAction::Copy),
            MenuItem::os_action(locale.pick("粘贴", "Paste"), OsPaste, OsAction::Paste),
            MenuItem::separator(),
            MenuItem::os_action(
                locale.pick("全选", "Select All"),
                OsSelectAll,
                OsAction::SelectAll,
            ),
        ]));
    }

    menus.push(Menu::new(locale.pick("播放", "Playback")).items([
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
    ]));

    let mut view_items = vec![
        MenuItem::action(action_title(locale, "open_palette"), OpenCommandPalette),
        MenuItem::action(action_title(locale, "cycle_preset"), CyclePreset),
        MenuItem::action(chrome::reset_appearance_label(locale), ResetAppearance),
        MenuItem::separator(),
        MenuItem::action(action_title(locale, "toggle_directory"), ToggleDirectory),
        MenuItem::action(chrome::media_info_label(locale), ToggleInfo),
        MenuItem::action(action_title(locale, "toggle_stats_hud"), ToggleStatsHud),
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
    menus.push(Menu::new(locale.pick("视图", "View")).items(view_items));

    if platform::IS_MACOS {
        menus.push(Menu::new(locale.pick("窗口", "Window")).items([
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
        ]));
    }

    menus
}

#[cfg(test)]
mod tests {
    use super::super::strings::actions::{action_search_keywords, action_title};
    use super::*;

    #[test]
    fn catalog_actions_bind_and_supply_localized_titles_and_search_terms() {
        crate::with_test_app(|cx| {
            for action in keymap::actions() {
                let id = action.id;
                let mut bindings = Vec::new();
                push_action_binding(&mut bindings, id, "a", "a", "Workspace", cx);
                assert_eq!(bindings.len(), 1, "{id}");
                assert!(!action_search_keywords(id).is_empty(), "{id}");
                for loc in [UiLocale::ZhHans, UiLocale::En] {
                    assert_ne!(action_title(loc, id), action_title(loc, ""), "{id}");
                }
            }
        });
    }

    #[test]
    fn size_bindings_select_the_corresponding_actions() {
        crate::with_test_app(|cx| {
            for (id, expected) in [
                ("ui_size_up", &UiSizeUp as &dyn Action),
                ("ui_size_down", &UiSizeDown),
                ("ui_size_reset", &UiSizeReset),
            ] {
                let mut bindings = Vec::new();
                push_action_binding(&mut bindings, id, "a", "a", "Workspace", cx);
                assert!(expected.partial_eq(bindings[0].action()), "{id}");
            }
        });
    }

    #[test]
    fn runtime_bindings_emit_all_multi_bindings_for_actions_presets_and_plugins() {
        use gpui::Keystroke;

        let mut km = Keymap::default();
        assert!(km.add_binding("seek_forward", "d".into()));
        assert!(km.add_binding("seek_back", "a".into()));
        assert!(km.add_binding("hold_speed_boost", "alt-d".into()));
        assert!(km.add_binding("hold_speed_boost", "shift-d".into()));
        assert!(km.add_binding("toggle_image_size", "1".into()));
        assert!(km.add_binding("photo_peek", "v".into()));
        assert!(km.add_binding("preset:cinema", "alt-1".into()));
        assert!(km.add_binding("preset:cinema", "alt-2".into()));
        assert!(km.add_binding("plugin:iris.guides:thirds", "alt-3".into()));
        assert!(km.add_binding("plugin:iris.guides:thirds", "alt-4".into()));

        crate::with_test_app(|cx| {
            let bindings = runtime_bindings(&km, cx);
            let has_binding = |spec: &'static str, expected: &dyn Action| {
                let ks = Keystroke::parse(spec).unwrap();
                bindings.iter().any(|b| {
                    expected.partial_eq(b.action())
                        && b.match_keystrokes(std::slice::from_ref(&ks)) == Some(false)
                })
            };

            // `seek_forward` binds both `right` and `d` with distinct triggering key payloads.
            assert!(has_binding(
                "right",
                &SeekForwardExact {
                    key: "right".into()
                }
            ));
            assert!(has_binding("d", &SeekForwardExact { key: "d".into() }));
            // `seek_back` binds both `left` and `a`.
            assert!(has_binding("left", &SeekBackwardExact));
            assert!(has_binding("a", &SeekBackwardExact));
            // `hold_speed_boost` emits both `alt-d` and `shift-d`.
            assert!(has_binding(
                "alt-d",
                &HoldSpeedBoost {
                    key: "alt-d".into()
                }
            ));
            assert!(has_binding(
                "shift-d",
                &HoldSpeedBoost {
                    key: "shift-d".into()
                }
            ));
            // Navigation and actual size remain independently configurable.
            assert!(has_binding("space", &AdvancePhoto));
            assert!(has_binding("1", &ToggleImageSize));
            // `photo_peek` binds both `z` and `v` with distinct triggering keys.
            assert!(has_binding("z", &PeekPhoto { key: "z".into() }));
            assert!(has_binding("v", &PeekPhoto { key: "v".into() }));
            // Presets and plugin commands emit all multi-bindings.
            assert!(has_binding(
                "alt-1",
                &ActivatePreset {
                    id: "cinema".into()
                }
            ));
            assert!(has_binding(
                "alt-2",
                &ActivatePreset {
                    id: "cinema".into()
                }
            ));
            assert!(has_binding(
                "alt-3",
                &TriggerPluginCommand {
                    plugin_id: "iris.guides".into(),
                    command_id: "thirds".into(),
                }
            ));
            assert!(has_binding(
                "alt-4",
                &TriggerPluginCommand {
                    plugin_id: "iris.guides".into(),
                    command_id: "thirds".into(),
                }
            ));
        });
    }
}
