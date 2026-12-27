//! Built-in shortcut schemes and static catalog of bindable player actions.

use serde::{Deserialize, Serialize};

use super::{SCOPE_AUDIO, SCOPE_DOCUMENT, SCOPE_IMAGE, SCOPE_VIDEO, effective_gpui_context_for_os};

const AV: u8 = SCOPE_VIDEO | SCOPE_AUDIO;
const AV_DOCUMENT: u8 = AV | SCOPE_DOCUMENT;
const VISUAL: u8 = SCOPE_VIDEO | SCOPE_IMAGE;

/// Built-in keyboard shortcut scheme families.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeymapScheme {
    #[default]
    IrisDefault,
    MpvClassic,
    PotPlayer,
    Iina,
}

impl KeymapScheme {
    pub const ALL: &'static [KeymapScheme] = &[
        KeymapScheme::IrisDefault,
        KeymapScheme::MpvClassic,
        KeymapScheme::PotPlayer,
        KeymapScheme::Iina,
    ];
}

/// Logical grouping for bindable core player actions.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ActionCategory {
    Playback,
    AudioSub,
    View,
    Photo,
    Files,
    Window,
}

/// Static metadata and scheme defaults for a core player action.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ActionEntry {
    pub id: &'static str,
    pub category: ActionCategory,
    pub context: &'static str,
    pub default_key: &'static str,
    pub mpv_key: &'static str,
    pub pot_key: &'static str,
    pub iina_key: &'static str,
}

impl ActionEntry {
    pub fn key_for_scheme(&self, scheme: KeymapScheme) -> &'static str {
        match scheme {
            KeymapScheme::IrisDefault => self.default_key,
            KeymapScheme::MpvClassic => self.mpv_key,
            KeymapScheme::PotPlayer => self.pot_key,
            KeymapScheme::Iina => self.iina_key,
        }
    }

    /// Returns all effective GPUI `KeyContext` predicates where this action should be active
    /// for `keystroke`, enforcing the `!TextInput` firewall on unmodified `Workspace` keys.
    pub fn gpui_contexts(&self, keystroke: &str) -> &'static [&'static str] {
        self.gpui_contexts_for_os(keystroke, cfg!(target_os = "macos"))
    }

    /// Surface bits matching [`Self::gpui_contexts`]. Workspace and general viewport
    /// actions include the idle surface, independently of the four media scopes.
    pub fn scope_mask(&self) -> u8 {
        match self.id {
            "toggle_pause" => AV_DOCUMENT,
            "seek_back"
            | "seek_forward"
            | "seek_back_large"
            | "seek_forward_large"
            | "volume_up"
            | "volume_down"
            | "toggle_mute"
            | "speed_down"
            | "speed_up"
            | "reset_speed"
            | "hold_speed_boost"
            | "toggle_loop"
            | "cycle_playback_mode"
            | "cycle_ab_loop"
            | "clear_ab_loop"
            | "prev_chapter"
            | "next_highlight"
            | "play_highlights"
            | "note_highlight"
            | "next_chapter"
            | "toggle_subs"
            | "cycle_audio"
            | "audio_delay_back"
            | "audio_delay_forward"
            | "audio_delay_reset"
            | "jump_to_time"
            | "add_time_marker"
            | "prev_time_marker"
            | "next_time_marker" => AV,
            "rotate_cw" | "rotate_ccw" | "toggle_hflip" | "toggle_vflip" | "fit_image"
            | "zoom_in" | "zoom_out" => VISUAL,
            _ => super::scope_mask_for_context(self.context),
        }
    }

    pub(super) fn gpui_contexts_for_os(
        &self,
        keystroke: &str,
        is_macos: bool,
    ) -> &'static [&'static str] {
        if keystroke.trim().is_empty() {
            return &[];
        }
        // Dispatch and conflict detection must agree about multi-surface actions.
        match self.scope_mask() {
            AV_DOCUMENT => {
                return &[
                    "Viewport && media == video",
                    "Viewport && media == audio",
                    "Viewport && Document",
                ];
            }
            AV => return &["Viewport && media == video", "Viewport && media == audio"],
            VISUAL => return &["Viewport && media == video", "Viewport && media == image"],
            _ => {}
        }
        match self.id {
            "quit" | "open_settings" | "ui_size_up" | "ui_size_down" | "ui_size_reset" => {
                match effective_gpui_context_for_os(self.context, keystroke, is_macos) {
                    Some("Workspace && !Modal") => &["Workspace"],
                    Some("Workspace && !TextInput && !Modal") => {
                        &["Workspace && !TextInput && !Modal"]
                    }
                    _ => &[],
                }
            }
            _ => match effective_gpui_context_for_os(self.context, keystroke, is_macos) {
                Some("Viewport && media == video") => &["Viewport && media == video"],
                Some("Viewport && media == image") => &["Viewport && media == image"],
                Some("Viewport && media == audio") => &["Viewport && media == audio"],
                Some("Viewport") => &["Viewport"],
                Some("Workspace && !TextInput && !Modal") => &["Workspace && !TextInput && !Modal"],
                Some("Workspace && !Modal") => &["Workspace && !Modal"],
                _ => &[],
            },
        }
    }
}

const fn act(
    id: &'static str,
    category: ActionCategory,
    context: &'static str,
    default_key: &'static str,
    mpv_key: &'static str,
    pot_key: &'static str,
    iina_key: &'static str,
) -> ActionEntry {
    ActionEntry {
        id,
        category,
        context,
        default_key,
        mpv_key,
        pot_key,
        iina_key,
    }
}

const C_PLAY: ActionCategory = ActionCategory::Playback;
const C_AV: ActionCategory = ActionCategory::AudioSub;
const C_VIEW: ActionCategory = ActionCategory::View;
const C_PHOTO: ActionCategory = ActionCategory::Photo;
const C_FILE: ActionCategory = ActionCategory::Files;
const C_WIN: ActionCategory = ActionCategory::Window;

const CTX_VID: &str = "Viewport && media == video";
const CTX_IMG: &str = "Viewport && media == image";
const CTX_VP: &str = "Viewport";
const CTX_WS: &str = "Workspace";
const CTX_WS_SAFE: &str = "Workspace && !TextInput";

/// Indexed by star count. Zero clears just the rating and leaves any colour label intact.
pub const PHOTO_RATING_ACTIONS: [&str; 6] = [
    "clear_photo_rating",
    "rate_photo_1",
    "rate_photo_2",
    "rate_photo_3",
    "rate_photo_4",
    "rate_photo_5",
];

const fn rating(stars: usize, key: &'static str, mpv_key: &'static str) -> ActionEntry {
    act(
        PHOTO_RATING_ACTIONS[stars],
        C_PHOTO,
        CTX_IMG,
        key,
        mpv_key,
        key,
        key,
    )
}

/// Complete catalog of bindable core player actions.
pub const ACTIONS: &[ActionEntry] = &[
    // Playback & timeline
    act(
        "toggle_pause",
        C_PLAY,
        CTX_VID,
        "space",
        "space",
        "space",
        "space",
    ),
    act("seek_back", C_PLAY, CTX_VID, "left", "left", "left", "left"),
    act(
        "seek_forward",
        C_PLAY,
        CTX_VID,
        "right",
        "right",
        "right",
        "right",
    ),
    act(
        "seek_back_large",
        C_PLAY,
        CTX_VID,
        "shift-left",
        "down",
        "alt-left",
        "shift-left",
    ),
    act(
        "seek_forward_large",
        C_PLAY,
        CTX_VID,
        "shift-right",
        "up",
        "alt-right",
        "shift-right",
    ),
    act("frame_back", C_PLAY, CTX_VID, ",", ",", "d", ","),
    act("frame_forward", C_PLAY, CTX_VID, ".", ".", "f", "."),
    act("speed_down", C_PLAY, CTX_VID, "[", "[", "x", "["),
    act("speed_up", C_PLAY, CTX_VID, "]", "]", "c", "]"),
    act(
        "reset_speed",
        C_PLAY,
        CTX_VID,
        "backspace",
        "backspace",
        "z",
        "backspace",
    ),
    act("hold_speed_boost", C_PLAY, CTX_VID, "", "", "", ""),
    act(
        "toggle_loop",
        C_PLAY,
        CTX_VID,
        "l",
        "shift-l",
        "alt-l",
        "secondary-l",
    ),
    act(
        "cycle_playback_mode",
        C_PLAY,
        CTX_VID,
        "shift-l",
        "alt-shift-l",
        "shift-l",
        "shift-l",
    ),
    act(
        "cycle_ab_loop",
        C_PLAY,
        CTX_VID,
        "ctrl-shift-l",
        "ctrl-shift-l",
        "ctrl-shift-l",
        "ctrl-shift-l",
    ),
    act(
        "clear_ab_loop",
        C_PLAY,
        CTX_VID,
        "ctrl-alt-shift-l",
        "ctrl-alt-shift-l",
        "ctrl-alt-shift-l",
        "ctrl-alt-shift-l",
    ),
    act(
        "prev_chapter",
        C_PLAY,
        CTX_VID,
        "shift-[",
        "pageup",
        "shift-pageup",
        "shift-[",
    ),
    act(
        "next_chapter",
        C_PLAY,
        CTX_VID,
        "shift-]",
        "pagedown",
        "shift-pagedown",
        "shift-]",
    ),
    act(
        "next_highlight",
        C_PLAY,
        CTX_VID,
        "ctrl-alt-j",
        "ctrl-alt-j",
        "ctrl-alt-j",
        "ctrl-alt-j",
    ),
    act(
        "play_highlights",
        C_PLAY,
        CTX_VID,
        "ctrl-alt-h",
        "ctrl-alt-h",
        "ctrl-alt-h",
        "ctrl-alt-h",
    ),
    act(
        "note_highlight",
        C_PLAY,
        CTX_VID,
        "ctrl-alt-n",
        "ctrl-alt-n",
        "ctrl-alt-n",
        "ctrl-alt-n",
    ),
    act(
        "jump_to_time",
        C_PLAY,
        CTX_VID,
        "secondary-g",
        "secondary-g",
        "g",
        "secondary-g",
    ),
    act(
        "add_time_marker",
        C_PLAY,
        CTX_VID,
        "shift-m",
        "shift-m",
        "shift-m",
        "shift-m",
    ),
    act(
        "prev_time_marker",
        C_PLAY,
        CTX_VID,
        "alt-[",
        "alt-[",
        "alt-[",
        "alt-[",
    ),
    act(
        "next_time_marker",
        C_PLAY,
        CTX_VID,
        "alt-]",
        "alt-]",
        "alt-]",
        "alt-]",
    ),
    // Audio & subtitles
    act("volume_up", C_AV, CTX_VID, "up", "0", "up", "up"),
    act("volume_down", C_AV, CTX_VID, "down", "9", "down", "down"),
    act("toggle_mute", C_AV, CTX_VID, "m", "m", "m", "m"),
    act("toggle_subs", C_AV, CTX_VID, "v", "v", "alt-h", "v"),
    act("cycle_sub", C_AV, CTX_VID, "j", "j", "l", "shift-s"),
    act(
        "sub_seek_prev",
        C_AV,
        CTX_VID,
        "shift-,",
        "ctrl-left",
        "shift-,",
        "shift-,",
    ),
    act(
        "sub_seek_next",
        C_AV,
        CTX_VID,
        "shift-.",
        "ctrl-right",
        "shift-.",
        "shift-.",
    ),
    act("sub_delay_back", C_AV, CTX_VID, "z", "z", ",", "z"),
    act("sub_delay_forward", C_AV, CTX_VID, "x", "x", ".", "x"),
    act(
        "sub_delay_reset",
        C_AV,
        CTX_VID,
        "shift-z",
        "ctrl-shift-z",
        "/",
        "shift-z",
    ),
    act("cycle_audio", C_AV, CTX_VID, "a", "3", "a", "a"),
    act(
        "audio_delay_back",
        C_AV,
        CTX_VID,
        "alt-z",
        "ctrl--",
        "alt-,",
        "alt-z",
    ),
    act(
        "audio_delay_forward",
        C_AV,
        CTX_VID,
        "alt-x",
        "ctrl-=",
        "alt-.",
        "alt-x",
    ),
    act(
        "audio_delay_reset",
        C_AV,
        CTX_VID,
        "alt-shift-z",
        "ctrl-shift-0",
        "alt-/",
        "alt-shift-z",
    ),
    act(
        "load_subtitle",
        C_AV,
        CTX_VID,
        "secondary-alt-o",
        "secondary-alt-o",
        "secondary-alt-o",
        "secondary-alt-o",
    ),
    // Video view & transform
    act("cycle_aspect", C_VIEW, CTX_VID, "c", "shift-a", "f6", "c"),
    act("rotate_cw", C_VIEW, CTX_VID, "r", "alt-right", "alt-k", "r"),
    act(
        "rotate_ccw",
        C_VIEW,
        CTX_VID,
        "shift-r",
        "alt-left",
        "alt-j",
        "shift-r",
    ),
    act("toggle_hflip", C_VIEW, CTX_VID, "h", "alt-h", "alt-m", "h"),
    act(
        "toggle_vflip",
        C_VIEW,
        CTX_VID,
        "shift-h",
        "alt-v",
        "alt-v",
        "shift-h",
    ),
    act(
        "video_window_fit",
        C_WIN,
        CTX_VID,
        "alt-shift-0",
        "alt-shift-0",
        "alt-shift-0",
        "alt-shift-0",
    ),
    act(
        "video_window_half",
        C_WIN,
        CTX_VID,
        "alt-shift-1",
        "alt-shift-1",
        "alt-shift-1",
        "alt-shift-1",
    ),
    act(
        "video_window_actual",
        C_WIN,
        CTX_VID,
        "alt-shift-2",
        "alt-shift-2",
        "alt-shift-2",
        "alt-shift-2",
    ),
    act(
        "video_window_one_half",
        C_WIN,
        CTX_VID,
        "alt-shift-3",
        "alt-shift-3",
        "alt-shift-3",
        "alt-shift-3",
    ),
    act(
        "video_window_double",
        C_WIN,
        CTX_VID,
        "alt-shift-4",
        "alt-shift-4",
        "alt-shift-4",
        "alt-shift-4",
    ),
    // Photo viewer
    act(
        "photo_advance",
        C_PHOTO,
        CTX_IMG,
        "space",
        "space",
        "space",
        "space",
    ),
    act(
        "photo_prev",
        C_PHOTO,
        CTX_IMG,
        "left",
        "left",
        "left",
        "left",
    ),
    act(
        "photo_next",
        C_PHOTO,
        CTX_IMG,
        "right",
        "right",
        "right",
        "right",
    ),
    act(
        "toggle_image_size",
        C_PHOTO,
        CTX_IMG,
        "alt-i",
        "1",
        "alt-i",
        "alt-i",
    ),
    act("fit_image", C_PHOTO, CTX_IMG, "0", "alt-0", "0", "0"),
    act("zoom_in", C_PHOTO, CTX_IMG, "=", "=", "=", "="),
    act("zoom_out", C_PHOTO, CTX_IMG, "-", "-", "-", "-"),
    act("toggle_filmstrip", C_PHOTO, CTX_IMG, "g", "g", "g", "g"),
    act("toggle_slideshow", C_PHOTO, CTX_IMG, "p", "p", "p", "p"),
    act(
        "photo_shuffle",
        C_PHOTO,
        CTX_IMG,
        "shift-p",
        "shift-p",
        "shift-p",
        "shift-p",
    ),
    act(
        "photo_gallery",
        C_PHOTO,
        CTX_IMG,
        "shift-g",
        "shift-g",
        "shift-g",
        "shift-g",
    ),
    act("photo_compare", C_PHOTO, CTX_IMG, "c", "c", "c", "c"),
    act("photo_keep_view", C_PHOTO, CTX_IMG, "k", "k", "k", "k"),
    act("photo_peek", C_PHOTO, CTX_IMG, "z", "z", "z", "z"),
    // mpv Classic already uses 1 for actual size. Keep its five ratings together.
    rating(0, "x", "x"),
    rating(1, "1", "secondary-1"),
    rating(2, "2", "secondary-2"),
    rating(3, "3", "secondary-3"),
    rating(4, "4", "secondary-4"),
    rating(5, "5", "secondary-5"),
    act(
        "photo_reject",
        C_PHOTO,
        CTX_IMG,
        "shift-x",
        "shift-x",
        "shift-x",
        "shift-x",
    ),
    act(
        "photo_trash",
        C_PHOTO,
        CTX_IMG,
        "delete",
        "delete",
        "delete",
        "delete",
    ),
    act(
        "photo_undo",
        C_PHOTO,
        CTX_IMG,
        "secondary-z",
        "secondary-z",
        "secondary-z",
        "secondary-z",
    ),
    act(
        "photo_redo",
        C_PHOTO,
        CTX_IMG,
        "secondary-shift-z",
        "secondary-shift-z",
        "secondary-shift-z",
        "secondary-shift-z",
    ),
    // Files & list
    act(
        "open_prev",
        C_FILE,
        CTX_VP,
        "pageup",
        "shift-,",
        "pageup",
        "secondary-left",
    ),
    act(
        "open_next",
        C_FILE,
        CTX_VP,
        "pagedown",
        "shift-.",
        "pagedown",
        "secondary-right",
    ),
    act(
        "open_file",
        C_FILE,
        CTX_WS,
        "secondary-o",
        "secondary-o",
        "f3",
        "secondary-o",
    ),
    act(
        "open_folder",
        C_FILE,
        CTX_WS,
        "secondary-shift-o",
        "secondary-shift-o",
        "secondary-shift-o",
        "secondary-shift-o",
    ),
    act(
        "open_url",
        C_FILE,
        CTX_WS,
        "secondary-u",
        "secondary-u",
        "secondary-u",
        "secondary-u",
    ),
    act(
        "refresh_directory",
        C_FILE,
        CTX_WS,
        "secondary-r",
        "secondary-r",
        "secondary-r",
        "secondary-r",
    ),
    act(
        "toggle_search",
        C_FILE,
        CTX_WS,
        "secondary-f",
        "secondary-f",
        "secondary-f",
        "secondary-f",
    ),
    act("toggle_favorite", C_FILE, CTX_VP, "s", "shift-f", "b", "b"),
    act(
        "take_screenshot",
        C_FILE,
        CTX_WS,
        "secondary-s",
        "s",
        "secondary-e",
        "secondary-s",
    ),
    // Window & workspace
    act(
        "new_window",
        C_WIN,
        CTX_WS,
        "secondary-n",
        "secondary-n",
        "secondary-n",
        "secondary-n",
    ),
    act(
        "toggle_directory",
        C_WIN,
        CTX_WS_SAFE,
        "tab",
        "tab",
        "f7",
        "tab",
    ),
    act(
        "toggle_fullscreen",
        C_WIN,
        CTX_WS_SAFE,
        "f",
        "f",
        "enter",
        "f",
    ),
    act(
        "fullscreen_display_1",
        C_WIN,
        CTX_WS_SAFE,
        "f11",
        "f11",
        "f11",
        "f11",
    ),
    act(
        "fullscreen_display_2",
        C_WIN,
        CTX_WS_SAFE,
        "f12",
        "f12",
        "f12",
        "f12",
    ),
    act(
        "ui_size_up",
        C_WIN,
        CTX_WS,
        "secondary-=",
        "",
        "secondary-=",
        "secondary-=",
    ),
    act(
        "ui_size_down",
        C_WIN,
        CTX_WS,
        "secondary--",
        "",
        "secondary--",
        "secondary--",
    ),
    act(
        "ui_size_reset",
        C_WIN,
        CTX_WS,
        "secondary-0",
        "",
        "secondary-0",
        "secondary-0",
    ),
    act(
        "cycle_window_size",
        C_WIN,
        CTX_WS_SAFE,
        "enter",
        "enter",
        "alt-enter",
        "enter",
    ),
    act(
        "toggle_always_on_top",
        C_WIN,
        CTX_WS_SAFE,
        "t",
        "shift-t",
        "t",
        "secondary-shift-t",
    ),
    act(
        "toggle_window_frame",
        C_WIN,
        CTX_WS,
        "secondary-shift-b",
        "secondary-shift-b",
        "secondary-shift-b",
        "secondary-shift-b",
    ),
    act("toggle_info", C_WIN, CTX_VP, "i", "i", "tab", "i"),
    act(
        "toggle_stats_hud",
        C_WIN,
        CTX_VP,
        "shift-i",
        "shift-i",
        "shift-i",
        "shift-i",
    ),
    act(
        "open_palette",
        C_WIN,
        CTX_WS,
        "secondary-p",
        "secondary-p",
        "secondary-p",
        "secondary-p",
    ),
    act(
        "open_settings",
        C_WIN,
        CTX_WS,
        "secondary-,",
        "secondary-,",
        "f5",
        "secondary-,",
    ),
    act(
        "cycle_preset",
        C_WIN,
        CTX_WS,
        "alt-w",
        "alt-w",
        "alt-w",
        "alt-w",
    ),
    act(
        "toggle_privacy_mode",
        C_WIN,
        CTX_WS,
        "secondary-shift-n",
        "secondary-shift-n",
        "secondary-shift-n",
        "secondary-shift-n",
    ),
    act(
        "quit",
        C_WIN,
        CTX_WS,
        "secondary-q",
        "q",
        "secondary-q",
        "secondary-q",
    ),
];

pub fn actions() -> &'static [ActionEntry] {
    ACTIONS
}

pub fn find_action(id: &str) -> Option<&'static ActionEntry> {
    ACTIONS.iter().find(|a| a.id == id)
}
