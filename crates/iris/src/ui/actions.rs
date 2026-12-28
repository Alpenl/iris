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
use iris_core::player::SubtitleSlot;

use super::WindowShell;
use super::views::model_listener;
use crate::platform;

/// The two explicit list commands stay separate. A generic step button chooses
/// which one to offer. A document owns the viewport's list keys while open.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum ContentIntent {
    StepMedia(isize),
    StepPhoto(isize),
    Pause,
    PhotoAdvance,
    Slideshow,
}

impl ContentIntent {
    pub(super) fn for_action(id: &str) -> Option<Self> {
        CONTENT_ACTIONS
            .iter()
            .find(|(key, _)| *key == id)
            .map(|(_, intent)| *intent)
    }

    /// Raw navigation is lower priority than any bound command, including
    /// commands the companion window cannot execute.
    pub(super) fn document_key(keys: &Keymap, key: &str) -> Option<Self> {
        let intent = match key {
            "left" => Self::StepMedia(-1),
            "right" => Self::StepMedia(1),
            "pageup" if !keys.is_overridden("open_prev") => Self::StepMedia(-1),
            "pagedown" if !keys.is_overridden("open_next") => Self::StepMedia(1),
            _ => return None,
        };
        let claimed = keys
            .overrides
            .keys()
            .chain(keys.extra_bindings.keys())
            .any(|id| {
                keys.effective_keys_in_scope(id, keymap::SCOPE_DOCUMENT)
                    .iter()
                    .any(|binding| binding == key)
            });
        (!claimed).then_some(intent)
    }

    pub(super) fn id(self) -> &'static str {
        CONTENT_ACTIONS
            .iter()
            .find(|(_, intent)| *intent == self)
            .expect("registered content action")
            .0
    }
}

macro_rules! unit_keymap_actions {
    (content { $( $id:literal => $action:ident : $intent:expr ),+ $(,)? } $($rest:tt)*) => {
        // GPUI, palette availability and the companion's live keymap share this mapping.
        pub(super) const CONTENT_ACTIONS: &[(&str, ContentIntent)] = &[$(($id, $intent)),+];

        unit_keymap_actions! {
            $( $id => $action : |this, _, cx| this.run_content($intent, true, cx), )+
            $($rest)*
        }
    };
    ($( $id:literal => $action:ident : |$this:ident, $w:pat_param, $cx:ident| $body:expr ),+ $(,)?) => {
        actions!(iris, [ $( $action ),+ ]);

        fn unit_action_for_id(action_id: &str) -> Option<Box<dyn Action>> {
            Some(match action_id {
                $( $id => Box::new($action), )+
                _ => return None,
            })
        }

        fn unit_trigger(action: &dyn Action) -> Option<ShortcutTrigger> {
            $( if action.as_any().is::<$action>() {
                return Some(shortcut_trigger($id));
            } )+
            None
        }

        fn dispatch_unit_action_id(
            shell: &mut WindowShell,
            action_id: &str,
            window: &mut Window,
            cx: &mut Context<WindowShell>,
        ) -> bool {
            match action_id {
                $( $id => {
                    let $this = shell;
                    let $w = window;
                    let $cx = cx;
                    let _ = $body;
                    true
                } )+
                _ => false,
            }
        }

        fn bind_unit_window_actions(
            root: Stateful<Div>,
            model: &Entity<WindowShell>,
        ) -> Stateful<Div> {
            root
                $( .on_action(model_listener(
                    model,
                    |$this, _: &$action, $w, $cx| {
                        let _ = $body;
                    },
                )) )+
        }
    };
}

unit_keymap_actions! {
    content {
        "toggle_pause" => TogglePause: ContentIntent::Pause,
        "open_prev" => OpenPreviousMedia: ContentIntent::StepMedia(-1),
        "open_next" => OpenNextMedia: ContentIntent::StepMedia(1),
        "photo_prev" => PreviousPhoto: ContentIntent::StepPhoto(-1),
        "photo_next" => NextPhoto: ContentIntent::StepPhoto(1),
        "photo_advance" => AdvancePhoto: ContentIntent::PhotoAdvance,
        "toggle_slideshow" => ToggleSlideshow: ContentIntent::Slideshow,
    }
    "seek_back" => SeekBackwardExact: |this, _, cx| this.seek_relative_step(false, cx),
    "seek_back_large" => SeekBackwardLarge: |this, _, cx| this.seek_relative_large(false, cx),
    "seek_forward_large" => SeekForwardLarge: |this, _, cx| this.seek_relative_large(true, cx),
    "frame_back" => FrameBack: |this, _, cx| this.frame_step(false, cx),
    "frame_forward" => FrameForward: |this, _, cx| this.frame_step(true, cx),
    "volume_up" => VolumeUp: |this, _, cx| this.adjust_volume_by(5., cx),
    "volume_down" => VolumeDown: |this, _, cx| this.adjust_volume_by(-5., cx),
    "toggle_mute" => ToggleMute: |this, _, cx| this.toggle_mute(cx),
    "reset_speed" => ResetSpeed: |this, _, cx| this.reset_speed(cx),
    "toggle_loop" => ToggleLoop: |this, w, cx| this.toggle_loop(w, cx),
    "cycle_playback_mode" => CyclePlaybackMode: |this, w, cx| this.cycle_playback_mode(w, cx),
    "cycle_ab_loop" => CycleAbLoop: |this, _, cx| this.cycle_ab_loop(cx),
    "clear_ab_loop" => ClearAbLoop: |this, _, cx| this.clear_ab_loop(cx),
    "toggle_directory" => ToggleDirectory: |this, w, cx| this.toggle_directory_with_kb(true, w, cx),
    "toggle_search" => ToggleSearch: |this, w, cx| this.toggle_search(w, cx),
    "refresh_directory" => RefreshDirectory: |this, _, cx| this.refresh_directory(cx),
    "toggle_fullscreen" => ToggleFullscreen: |this, w, cx| this.toggle_fullscreen(w, cx),
    "fullscreen_display_1" => FullscreenDisplay1: |this, w, cx| this.fullscreen_on_display(0, w, cx),
    "fullscreen_display_2" => FullscreenDisplay2: |this, w, cx| this.fullscreen_on_display(1, w, cx),
    "cycle_window_size" => CycleWindowSize: |this, w, cx| this.perform_window_size_cycle(w, cx),
    "exit_fullscreen" => ExitFullscreen: |this, w, cx| this.handle_escape(w, cx),
    "open_settings" => OpenSettings: |this, w, cx| this.open_settings(w, cx),
    "open_palette" => OpenCommandPalette: |this, w, cx| this.open_command_palette(w, cx),
    "toggle_always_on_top" => ToggleAlwaysOnTop: |this, w, cx| this.toggle_always_on_top(w, cx),
    "toggle_window_frame" => ToggleWindowFrame: |this, w, cx| this.toggle_window_frame_action(w, cx),
    "toggle_info" => ToggleInfo: |this, _, cx| this.toggle_info(cx),
    "toggle_stats_hud" => ToggleStatsHud: |this, _, cx| this.toggle_stats_hud(cx),
    "cycle_preset" => CyclePreset: |this, w, cx| this.cycle_preset_action(w, cx),
    "toggle_privacy_mode" => TogglePrivacyMode: |this, w, cx| this.toggle_privacy_mode(w, cx),
    "take_screenshot" => TakeScreenshot: |this, w, cx| this.capture_screenshot(true, w, cx),
    "cycle_aspect" => CycleAspect: |this, _, cx| this.cycle_aspect(cx),
    "toggle_subs" => ToggleSubs: |this, _, cx| this.toggle_subs(cx),
    "cycle_sub" => CycleSub: |this, _, cx| this.cycle_sub(cx),
    "sub_seek_prev" => SubSeekPrev: |this, _, cx| this.seek_subtitle_cue(false, cx),
    "sub_seek_next" => SubSeekNext: |this, _, cx| this.seek_subtitle_cue(true, cx),
    "sub_delay_back" => SubDelayBack: |this, _, cx| this.adjust_sub_delay(-0.1, cx),
    "sub_delay_forward" => SubDelayForward: |this, _, cx| this.adjust_sub_delay(0.1, cx),
    "sub_delay_reset" => SubDelayReset: |this, _, cx| this.sub_delay_reset(cx),
    "cycle_audio" => CycleAudio: |this, _, cx| this.cycle_audio(cx),
    "audio_delay_back" => AudioDelayBack: |this, _, cx| this.adjust_audio_delay(-0.05, cx),
    "audio_delay_forward" => AudioDelayForward: |this, _, cx| this.adjust_audio_delay(0.05, cx),
    "audio_delay_reset" => AudioDelayReset: |this, _, cx| this.audio_delay_reset(cx),
    "load_subtitle" => LoadSubtitle: |this, _, cx| this.prompt_load_subtitles(SubtitleSlot::Primary, cx),
    "prev_chapter" => PrevChapter: |this, _, cx| this.step_chapter(false, cx),
    "next_chapter" => NextChapter: |this, _, cx| this.step_chapter(true, cx),
    "next_highlight" => NextHighlight: |this, _, cx| this.highlight_action(super::highlights::HighlightAction::Next,cx),
    "play_highlights" => PlayHighlights: |this, _, cx| this.highlight_action(super::highlights::HighlightAction::Play,cx),
    "note_highlight" => NoteHighlight: |this, _, cx| this.highlight_action(super::highlights::HighlightAction::Note,cx),
    "jump_to_time" => JumpToTime: |this, w, cx| this.jump_to_time(w, cx),
    "add_time_marker" => AddTimeMarker: |this, _, cx| this.add_time_marker(cx),
    "prev_time_marker" => PrevTimeMarker: |this, _, cx| this.step_time_marker(false, cx),
    "next_time_marker" => NextTimeMarker: |this, _, cx| this.step_time_marker(true, cx),
    "toggle_image_size" => ToggleImageSize: |this, w, cx| this.toggle_image_size_at(None, w, cx),
    "fit_image" => FitImage: |this, _, cx| this.fit_image(cx),
    "zoom_in" => ZoomIn: |this, w, cx| this.zoom_by_key(0.25, w, cx),
    "zoom_out" => ZoomOut: |this, w, cx| this.zoom_by_key(-0.25, w, cx),
    "rotate_cw" => RotateCw: |this, _, cx| this.rotate_media(true, cx),
    "rotate_ccw" => RotateCcw: |this, _, cx| this.rotate_media(false, cx),
    "toggle_hflip" => ToggleHFlip: |this, _, cx| this.flip_display_axis(true, cx),
    "toggle_vflip" => ToggleVFlip: |this, _, cx| this.flip_display_axis(false, cx),
    "toggle_filmstrip" => ToggleFilmstrip: |this, _, cx| this.toggle_filmstrip(cx),
    "photo_compare" => ComparePhotos: |this, _, cx| this.toggle_photo_compare(cx),
    "photo_gallery" => PhotoGallery: |this, _, cx| this.toggle_gallery(cx),
    "photo_shuffle" => ShuffleSlideshow: |this, _, cx| this.toggle_slideshow_shuffle(cx),
    "photo_keep_view" => KeepPhotoView: |this, _, cx| this.toggle_keep_photo_view(cx),
    "photo_undo" => UndoPhotoMark: |this, _, cx| this.replay_photo_edit(PhotoHistoryAction::Undo, cx),
    "photo_redo" => RedoPhotoMark: |this, _, cx| this.replay_photo_edit(PhotoHistoryAction::Redo, cx),
    "photo_reject" => TogglePhotoRejection: |this, _, cx| this.toggle_photo_rejection(None, cx),
    "new_window" => NewWindow: |this, _, cx| this.new_window(cx),
    "open_file" => OpenFile: |this, w, cx| this.open_file(w, cx),
    "open_folder" => OpenFolder: |this, w, cx| this.open_folder(w, cx),
    "open_url" => OpenStreamUrl: |this, w, cx| this.open_stream_url_action(w, cx),
    "reset_appearance" => ResetAppearance: |this, w, cx| this.reset_appearance(w, cx),
    "ui_size_up" => UiSizeUp: |this, _, cx| this.step_ui_size(1, cx),
    "ui_size_down" => UiSizeDown: |this, _, cx| this.step_ui_size(-1, cx),
    "ui_size_reset" => UiSizeReset: |this, _, cx| this.ui_size_reset(cx),
    "toggle_favorite" => ToggleFavorite: |this, _, cx| this.toggle_favorite(cx),
}

actions!(
    iris,
    [
        SpeedDown,
        SpeedUp,
        TrashPhoto,
        HideApp,
        CloseWindow,
        MinimizeWindow,
        OpenNotes,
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

/// A displayed command belongs to one installation even if the plugin and
/// command IDs are reused after replacement.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct MenuPluginCommand {
    plugin_id: String,
    command_id: String,
    installation: String,
}

impl MenuPluginCommand {
    pub(super) fn new(plugin_id: &str, command_id: &str, installation: &str) -> Self {
        Self {
            plugin_id: plugin_id.into(),
            command_id: command_id.into(),
            installation: installation.into(),
        }
    }

    pub(super) fn shortcut_id(&self) -> String {
        format!("plugin:{}:{}", self.plugin_id, self.command_id)
    }

    fn matches_owner(&self, owner: Option<&str>) -> bool {
        owner == Some(self.installation.as_str())
    }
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ShortcutTrigger {
    Press,
    Step,
    SpeedRamp,
    TapOrHold,
    Hold,
}

pub(super) fn shortcut_trigger(id: &str) -> ShortcutTrigger {
    use ShortcutTrigger::*;
    match id {
        "seek_back"
        | "seek_back_large"
        | "seek_forward_large"
        | "frame_back"
        | "frame_forward"
        | "volume_up"
        | "volume_down"
        | "sub_delay_back"
        | "sub_delay_forward"
        | "audio_delay_back"
        | "audio_delay_forward"
        | "photo_prev"
        | "photo_next"
        | "zoom_in"
        | "zoom_out"
        | "ui_size_up"
        | "ui_size_down" => Step,
        "speed_up" | "speed_down" => SpeedRamp,
        "seek_forward" => TapOrHold,
        "photo_peek" | "hold_speed_boost" => Hold,
        _ => Press,
    }
}

fn binding_trigger(action: &dyn Action) -> Option<ShortcutTrigger> {
    let a = action.as_any();
    if a.is::<SeekForwardExact>() {
        Some(ShortcutTrigger::TapOrHold)
    } else if a.is::<SpeedUp>() || a.is::<SpeedDown>() {
        Some(ShortcutTrigger::SpeedRamp)
    } else if a.is::<PeekPhoto>() || a.is::<HoldSpeedBoost>() {
        Some(ShortcutTrigger::Hold)
    } else if a.is::<RatePhoto>()
        || a.is::<TrashPhoto>()
        || a.is::<VideoWindowSize>()
        || a.is::<ActivatePreset>()
        || a.is::<TriggerPluginCommand>()
        || a.is::<Quit>()
    {
        Some(ShortcutTrigger::Press)
    } else {
        unit_trigger(action)
    }
}

fn action_for_id(action_id: &str, canonical_key: &str) -> Option<Box<dyn Action>> {
    if let Some(size) = video_window_size(action_id) {
        return Some(Box::new(size));
    }
    if let Some(unit) = unit_action_for_id(action_id) {
        return Some(unit);
    }
    Some(match action_id {
        "seek_forward" => Box::new(SeekForwardExact {
            key: canonical_key.to_owned(),
        }),
        "speed_down" => Box::new(SpeedDown),
        "speed_up" => Box::new(SpeedUp),
        "hold_speed_boost" => Box::new(HoldSpeedBoost {
            key: canonical_key.to_owned(),
        }),
        "photo_peek" => Box::new(PeekPhoto {
            key: canonical_key.to_owned(),
        }),
        "photo_trash" => Box::new(TrashPhoto),
        "quit" => Box::new(Quit),
        _ => Box::new(RatePhoto::from_id(action_id)?),
    })
}

fn push_dynamic_binding(
    out: &mut Vec<KeyBinding>,
    key: &str,
    action: Box<dyn Action>,
    ctx: &str,
    label: &str,
    cx: &App,
) {
    if key.trim().is_empty() {
        return;
    }
    let predicate = KeyBindingContextPredicate::parse(ctx).expect("valid key context predicate");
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
    ctx: &str,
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
    let keymap = keymap.bindings();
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
            if keymap::reserved_shortcut(key).is_some()
                || keymap::os_reserved_window_shortcut(key, platform::IS_MACOS).is_some()
            {
                continue;
            }
            let Some(binding) = keymap::gpui_binding(key) else {
                continue;
            };
            for &ctx in entry.gpui_contexts(key) {
                let guarded = with_navigation_firewall(ctx, key);
                if let Some(active) = keymap.binding_context(entry.id, key, guarded) {
                    push_action_binding(&mut bindings, entry.id, key, &binding, &active, cx);
                }
            }
        }
    }

    if let Some(key) = keymap::fixed_binding("quit", platform::IS_MACOS) {
        // Keep `⌘Q` unconditionally bound on macOS so schemes like `MpvClassic` (`q`) or
        // unbound `quit` never break standard macOS application quit (including inside modals).
        bindings.push(KeyBinding::new(key, Quit, Some("Workspace")));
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
            && let Some(active) = keymap.binding_context(
                &format!("plugin:{plugin_id}:{cmd_id}"),
                key,
                with_navigation_firewall(ctx, key),
            )
        {
            push_dynamic_binding(
                &mut bindings,
                &binding,
                Box::new(TriggerPluginCommand {
                    plugin_id: plugin_id.to_string(),
                    command_id: cmd_id.to_string(),
                }),
                &active,
                cmd_id,
                cx,
            );
        }
    }

    for (preset_id, key) in keymap.preset_bindings() {
        if keymap::reserved_shortcut(key).is_none()
            && let Some(binding) = keymap::gpui_binding(key)
            && let Some(ctx) = keymap::effective_gpui_context("Workspace", key)
            && let Some(active) = keymap.binding_context(
                &format!("preset:{preset_id}"),
                key,
                with_navigation_firewall(ctx, key),
            )
        {
            push_dynamic_binding(
                &mut bindings,
                &binding,
                Box::new(ActivatePreset {
                    id: preset_id.to_string(),
                }),
                &active,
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

pub(super) fn media_shortcut_scope(kind: Option<iris_core::library::Kind>) -> u8 {
    use iris_core::library::Kind;
    match kind {
        Some(Kind::Video) => keymap::SCOPE_VIDEO,
        Some(Kind::Audio) => keymap::SCOPE_AUDIO,
        Some(Kind::Photo) => keymap::SCOPE_IMAGE,
        None => keymap::SCOPE_IDLE,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PhotoPrimaryAction {
    StopSlideshow,
    ToggleAnimation,
    Next,
}

pub(super) fn photo_primary_action(slideshow: bool, animated: bool) -> PhotoPrimaryAction {
    if slideshow {
        PhotoPrimaryAction::StopSlideshow
    } else if animated {
        PhotoPrimaryAction::ToggleAnimation
    } else {
        PhotoPrimaryAction::Next
    }
}

impl WindowShell {
    // GPUI 0.3 dispatches actions before raw key events, and only KeyDownEvent
    // carries is_held. Route the winning single-stroke binding through this
    // window's first key-down capture when it requires a fresh press. Keep the
    // GPUI resolver (including NoAction, editor focus and modal predicates).
    pub(super) fn observe_shortcut_input(
        window: &Window,
        cx: &mut Context<Self>,
    ) -> gpui::Subscription {
        let handle = window.window_handle();
        let model = cx.weak_entity();
        cx.intercept_keystrokes(move |event, window, cx| {
            if window.window_handle() != handle {
                return;
            }
            let binding = if event.input_preference == gpui::InputPreference::KeyBindings {
                let (bindings, pending) = cx.key_bindings().borrow().bindings_for_input(
                    std::slice::from_ref(&event.keystroke),
                    &event.context_stack,
                );
                bindings.into_iter().next().filter(|_| !pending)
            } else {
                None
            };
            let _ = model.update(cx, |this, cx| {
                this.pending_key_action = None;
                if let Some(binding) = binding {
                    match binding_trigger(binding.action()) {
                        Some(ShortcutTrigger::Press | ShortcutTrigger::Hold) => {
                            this.pending_key_action = Some(binding);
                            cx.stop_propagation();
                        }
                        Some(ShortcutTrigger::SpeedRamp) => {
                            let key = super::held_key(event.keystroke.clone());
                            if this.speed_ramp_key.as_ref() != Some(&key) {
                                this.end_speed_ramp();
                                this.speed_ramp_key = Some(key);
                            }
                        }
                        _ => {}
                    }
                }
            });
        })
    }

    pub(super) fn end_speed_ramp(&mut self) {
        self.speed_ramp_key = None;
        self.app.playback_mut().reset_speed_shortcut_ramp();
    }

    pub(super) fn shortcut_scope(&self) -> u8 {
        if self.document_viewer.is_open() {
            keymap::SCOPE_DOCUMENT
        } else {
            media_shortcut_scope(self.viewport_media_kind())
        }
    }

    /// Saved plugin and preset bindings survive temporary unavailability. Only
    /// live commands may mask defaults, appear in hints or receive input.
    pub(super) fn live_keymap(&self) -> std::borrow::Cow<'_, Keymap> {
        self.keymap()
            .for_available_targets(|id| self.shortcut_target_available(id))
    }

    pub(super) fn shortcut_target_available(&self, id: &str) -> bool {
        if let Some(preset) = id.strip_prefix("preset:") {
            return self.app.find_preset(preset).is_some()
                && preset.strip_prefix("plugin:").is_none_or(|pid| {
                    !self.plugins().is_safe_mode() && self.is_plugin_enabled_live(pid)
                });
        }
        if let Some(target) = id.strip_prefix("plugin:") {
            return target
                .split_once(':')
                .is_some_and(|(pid, cmd)| self.live_command_owner(pid, cmd).is_some());
        }
        true
    }

    /// Dormant commands remain wakeable. A disabled or replaced installation
    /// must not receive input accepted for a previous one.
    fn live_plugin(&self, plugin_id: &str) -> Option<(&iris_plugin_host::PluginInfo, &str)> {
        if self.plugins().is_safe_mode() || !self.is_plugin_enabled_live(plugin_id) {
            return None;
        }
        let info = self
            .plugins()
            .list()
            .iter()
            .find(|info| info.id == plugin_id)?;
        let installation = if let Some(binding) = &info.binding {
            binding.is_live().then_some(&binding.installed)?
        } else {
            info.installed.as_ref()?
        };
        Some((info, installation.installation_id.as_str()))
    }

    pub(super) fn live_plugin_installation(&self, plugin_id: &str) -> Option<&str> {
        self.live_plugin(plugin_id)
            .map(|(_, installation)| installation)
    }

    pub(super) fn live_command_owner(&self, plugin_id: &str, command_id: &str) -> Option<&str> {
        let (info, installation) = self.live_plugin(plugin_id)?;
        info.manifest
            .as_ref()?
            .commands
            .iter()
            .any(|cmd| cmd.id == command_id)
            .then_some(installation)
    }

    pub(super) fn menu_plugin_command(
        &self,
        plugin_id: &str,
        command_id: &str,
    ) -> Option<MenuPluginCommand> {
        let installation = self.live_command_owner(plugin_id, command_id)?;
        Some(MenuPluginCommand::new(plugin_id, command_id, installation))
    }

    pub(super) fn invoke_menu_plugin_command(
        &mut self,
        command: MenuPluginCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if command.matches_owner(self.live_command_owner(&command.plugin_id, &command.command_id)) {
            self.invoke_plugin_command(&command.plugin_id, &command.command_id, window, cx);
        }
    }

    pub(super) fn hint_target<'a>(&self, id: &'a str, scope: u8) -> Option<&'a str> {
        if id == "toggle_pause" && scope == keymap::SCOPE_IMAGE {
            return self
                .content_control(ContentIntent::PhotoAdvance)
                .plays_animation()
                .then_some("photo_advance");
        }
        Some(id)
    }

    pub(in crate::ui) fn key_hint(&self, action_id: &str) -> Option<SharedString> {
        let scope = self.shortcut_scope();
        let id = self.hint_target(action_id, scope)?;
        self.live_keymap()
            .key_hint_string(id, scope, platform::IS_MACOS)
            .map(SharedString::from)
    }

    fn step_ui_size(&mut self, delta: i32, cx: &mut Context<Self>) {
        let changes = self.app.workbench_mut().step_ui_size(delta);
        self.finish_ui_size_change(changes, cx);
    }

    fn ui_size_reset(&mut self, cx: &mut Context<Self>) {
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
        if dispatch_unit_action_id(self, action_id, window, cx) {
            return true;
        }
        match action_id {
            "seek_forward" => self.seek_relative_step(true, cx),
            "speed_down" => self.step_speed_fine(-1, cx),
            "speed_up" => self.step_speed_fine(1, cx),
            "photo_trash" => self.trash_current_photo(window, cx),
            "import_playlist" => self.prompt_import_playlist(window, cx),
            "export_playlist" => self.prompt_export_playlist(window, cx),
            "copy_markers_markdown" => self.copy_markers_markdown(cx),
            "copy_markers_ffmetadata" => self.copy_markers_ffmetadata(cx),
            "exit_custom_workbench" => self.exit_custom_workbench_from_ui(
                iris_app::WorkbenchExitReason::UserExit,
                window,
                cx,
            ),
            "relaunch_normal_mode" => self.relaunch_normal_action(cx),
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
                    && self.live_command_owner(pid, cid).is_some()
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
    bind_unit_window_actions(root, model)
        .on_action(model_listener(model, WindowShell::seek_forward))
        .on_action(model_listener(model, WindowShell::speed_down))
        .on_action(model_listener(model, WindowShell::speed_up))
        .on_action(model_listener(model, WindowShell::hold_speed_boost))
        .on_action(model_listener(model, WindowShell::activate_preset_action))
        .on_action(model_listener(
            model,
            |this, size: &VideoWindowSize, w, cx| this.resize_video_window(size.scale, w, cx),
        ))
        .on_action(model_listener(model, WindowShell::rate_photo))
        .on_action(model_listener(
            model,
            |this, act: &PeekPhoto, window, cx| {
                this.begin_photo_peek(&act.key, window, cx);
            },
        ))
        .on_action(model_listener(model, |this, _: &TrashPhoto, window, cx| {
            this.trash_photo_key_action(window, cx);
        }))
        .on_action(model_listener(
            model,
            WindowShell::trigger_plugin_command_action,
        ))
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
        .on_action(model_listener(model, |this, _: &OpenNotes, window, cx| {
            if this.can_open_host_modal() {
                this.overlays.close_menus();
                this.open_notes(false, cx);
                this.reconcile_input_focus(window, cx);
            }
        }))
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
        MenuItem::action(action_title(locale, "open_prev"), OpenPreviousMedia),
        MenuItem::action(action_title(locale, "open_next"), OpenNextMedia),
        MenuItem::separator(),
        MenuItem::action(action_title(locale, "prev_chapter"), PrevChapter),
        MenuItem::action(action_title(locale, "next_chapter"), NextChapter),
        MenuItem::separator(),
        MenuItem::action(action_title(locale, "next_highlight"), NextHighlight),
        MenuItem::action(action_title(locale, "play_highlights"), PlayHighlights),
        MenuItem::action(action_title(locale, "note_highlight"), NoteHighlight),
        MenuItem::separator(),
        MenuItem::action(action_title(locale, "toggle_loop"), ToggleLoop),
        MenuItem::action(
            action_title(locale, "cycle_playback_mode"),
            CyclePlaybackMode,
        ),
        MenuItem::action(action_title(locale, "toggle_mute"), ToggleMute),
    ]));

    let mut view_items = vec![
        MenuItem::action(action_title(locale, "toggle_directory"), ToggleDirectory),
        MenuItem::action(locale.pick("笔记", "Notes"), OpenNotes),
        MenuItem::action(chrome::media_info_label(locale), ToggleInfo),
        MenuItem::action(action_title(locale, "toggle_stats_hud"), ToggleStatsHud),
        MenuItem::separator(),
        MenuItem::action(action_title(locale, "cycle_aspect"), CycleAspect),
        MenuItem::action(action_title(locale, "cycle_preset"), CyclePreset),
        MenuItem::separator(),
        MenuItem::action(action_title(locale, "open_palette"), OpenCommandPalette),
        MenuItem::action(chrome::reset_appearance_label(locale), ResetAppearance),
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
mod catalog_tests;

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

    // Exercise the actual host predicates and assert the entire set of matches.
    // Checking only that the new action exists would miss a second dispatch.
    #[track_caller]
    fn assert_viewport_key(
        bindings: &[KeyBinding],
        key: &'static str,
        kind: Option<iris_core::library::Kind>,
        document: bool,
        expected: &dyn Action,
    ) {
        use crate::ui::{build_root_key_context, viewport::build_viewport_key_context};
        let stroke = gpui::Keystroke::parse(key).unwrap();
        for (blocked, typing) in [(false, false), (true, false), (false, true)] {
            let mut viewport = build_viewport_key_context(blocked, false, typing, kind, false);
            if document {
                viewport.add("Document");
            }
            let ctx = [build_root_key_context(false, blocked, typing), viewport];
            let hits = bindings
                .iter()
                .filter(|b| {
                    b.match_keystrokes(std::slice::from_ref(&stroke)) == Some(false)
                        && b.predicate().is_none_or(|p| p.depth_of(&ctx).is_some())
                })
                .collect::<Vec<_>>();
            let active = !blocked && !typing;
            assert_eq!(
                hits.len(),
                usize::from(active),
                "{key}: {kind:?}, document={document}, blocked={blocked}, typing={typing}"
            );
            if active {
                assert!(expected.partial_eq(hits[0].action()), "{key}: {kind:?}");
            }
        }
    }

    #[test]
    fn frame_forward_space_dispatches_by_media_and_respects_text_focus() {
        use iris_core::library::Kind;
        crate::with_test_app(|cx| {
            let check = |km: &Keymap, video: &dyn Action| {
                let bindings = runtime_bindings(km, cx);
                assert_viewport_key(&bindings, "space", Some(Kind::Video), false, video);
                assert_viewport_key(&bindings, "space", Some(Kind::Audio), false, &TogglePause);
                assert_viewport_key(&bindings, "space", Some(Kind::Photo), false, &AdvancePhoto);
                assert_viewport_key(&bindings, "space", None, true, &TogglePause);
            };
            let mut km = Keymap::default();
            check(&km, &TogglePause);
            km.import_json(r#"{"scheme":"iris_default","overrides":{"frame_forward":"space"}}"#)
                .unwrap();
            check(&km, &FrameForward);
            assert!(km.reset_binding("frame_forward"));
            check(&km, &TogglePause);
        });
    }

    #[test]
    fn document_content_commands_obey_live_bindings_and_the_input_firewall() {
        let mut km = Keymap::default();
        km.import_json(
            r#"{
            "scheme":"iris_default",
            "overrides":{"toggle_pause":"f8","open_next":"alt-n","toggle_info":"left"},
            "extra_bindings":{"toggle_pause":["alt-p"]}
        }"#,
        )
        .unwrap();
        let bindings = crate::with_test_app(|cx| runtime_bindings(&km, cx));
        assert_viewport_key(&bindings, "alt-n", None, true, &OpenNextMedia);
        assert_viewport_key(&bindings, "pageup", None, true, &OpenPreviousMedia);
        assert_viewport_key(&bindings, "f8", None, true, &TogglePause);
        assert_viewport_key(&bindings, "alt-p", None, true, &TogglePause);
        assert_viewport_key(&bindings, "left", None, true, &ToggleInfo);
    }

    #[test]
    fn player_nav_respects_media_claims_extras_and_reset() {
        use iris_core::library::Kind;
        let mut km = Keymap::default();
        km.import_json(
            r#"{
            "scheme":"iris_default",
            "overrides":{"photo_next":"pageup"},
            "extra_bindings":{"open_prev":["alt-p"]}
        }"#,
        )
        .unwrap();
        let bindings = crate::with_test_app(|cx| runtime_bindings(&km, cx));
        assert_viewport_key(&bindings, "pageup", Some(Kind::Photo), false, &NextPhoto);
        assert_viewport_key(
            &bindings,
            "pageup",
            Some(Kind::Video),
            false,
            &OpenPreviousMedia,
        );
        assert_viewport_key(
            &bindings,
            "alt-p",
            Some(Kind::Photo),
            false,
            &OpenPreviousMedia,
        );
        assert!(km.reset_binding("photo_next"));
        let bindings = crate::with_test_app(|cx| runtime_bindings(&km, cx));
        assert_viewport_key(
            &bindings,
            "pageup",
            Some(Kind::Photo),
            false,
            &OpenPreviousMedia,
        );
    }

    #[test]
    fn scoped_custom_primaries_and_dynamic_keys_do_not_double_dispatch() {
        use iris_core::library::Kind;
        let mut km = Keymap::default();
        km.import_json(r#"{
            "scheme":"iris_default",
            "overrides":{"toggle_pause":"p","frame_forward":"p","preset:cinema":"alt-9","frame_back":"alt-9"},
            "extra_bindings":{"plugin:iris.guides:thirds":["alt-7"],"photo_next":["alt-7"]}
        }"#).unwrap();
        let bindings = crate::with_test_app(|cx| runtime_bindings(&km, cx));
        assert_viewport_key(&bindings, "p", Some(Kind::Video), false, &FrameForward);
        assert_viewport_key(&bindings, "p", Some(Kind::Audio), false, &TogglePause);
        assert_viewport_key(&bindings, "p", None, true, &TogglePause);
        assert_viewport_key(&bindings, "alt-9", Some(Kind::Video), false, &FrameBack);
        assert_viewport_key(
            &bindings,
            "alt-9",
            Some(Kind::Photo),
            false,
            &ActivatePreset {
                id: "cinema".into(),
            },
        );
        assert_viewport_key(&bindings, "alt-7", Some(Kind::Photo), false, &NextPhoto);
        assert_viewport_key(
            &bindings,
            "alt-7",
            Some(Kind::Audio),
            false,
            &TriggerPluginCommand {
                plugin_id: "iris.guides".into(),
                command_id: "thirds".into(),
            },
        );
    }

    #[test]
    fn media_overrides_keep_workspace_default_in_idle_windows() {
        use iris_core::library::Kind;
        let mut km = Keymap::default();
        km.import_json(
            r#"{"scheme":"iris_default","overrides":{},"extra_bindings":{"toggle_pause":["f"]}}"#,
        )
        .unwrap();
        let bindings = crate::with_test_app(|cx| runtime_bindings(&km, cx));
        assert_viewport_key(&bindings, "f", Some(Kind::Video), false, &TogglePause);
        assert_viewport_key(&bindings, "f", Some(Kind::Photo), false, &ToggleFullscreen);
        km.import_json(
            r#"{
            "scheme":"iris_default",
            "overrides":{},
            "extra_bindings":{"toggle_pause":["f"],"photo_advance":["f"]}
        }"#,
        )
        .unwrap();
        let bindings = crate::with_test_app(|cx| runtime_bindings(&km, cx));
        assert_viewport_key(&bindings, "f", Some(Kind::Audio), false, &TogglePause);
        assert_viewport_key(&bindings, "f", Some(Kind::Photo), false, &AdvancePhoto);
        assert_viewport_key(&bindings, "f", None, true, &TogglePause);
        assert_viewport_key(&bindings, "f", None, false, &ToggleFullscreen);
        assert_eq!(
            km.effective_key_in_scope("toggle_fullscreen", keymap::SCOPE_IDLE),
            "f"
        );
    }

    #[test]
    fn runtime_bindings_emit_all_multi_bindings_for_actions_presets_and_plugins() {
        use gpui::Keystroke;

        let mut km = Keymap::default();
        km.import_json(
            r#"{
            "scheme":"iris_default",
            "overrides":{},
            "extra_bindings":{
                "seek_forward":["d"],"seek_back":["a"],"hold_speed_boost":["alt-d","shift-d"],
                "toggle_image_size":["1"],"photo_peek":["v"],"preset:cinema":["alt-1","alt-2"],
                "plugin:iris.guides:thirds":["alt-3","alt-4"]
            }
        }"#,
        )
        .unwrap();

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
