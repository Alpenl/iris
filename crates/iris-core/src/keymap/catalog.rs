//! Built-in shortcut schemes and static catalog of bindable player actions.

use serde::{Deserialize, Serialize};

use super::{
    SCOPE_ALL, SCOPE_AUDIO, SCOPE_DOCUMENT, SCOPE_IMAGE, SCOPE_VIDEO, effective_gpui_context_for_os,
};

const AV: u8 = SCOPE_VIDEO | SCOPE_AUDIO;
const AV_DOCUMENT: u8 = AV | SCOPE_DOCUMENT;
const VISUAL: u8 = SCOPE_VIDEO | SCOPE_IMAGE;

/// Built-in keyboard shortcut scheme families.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default, Serialize, Deserialize)]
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
    scope: u8,
    through_modal: bool,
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
    pub const fn scope_mask(&self) -> u8 {
        self.scope
    }

    pub(super) fn gpui_contexts_for_os(
        &self,
        keystroke: &str,
        is_macos: bool,
    ) -> &'static [&'static str] {
        let Some(context) = effective_gpui_context_for_os(self.context, keystroke, is_macos) else {
            return &[];
        };
        match self.scope {
            AV_DOCUMENT => &[VIDEO_CTX, AUDIO_CTX, "Viewport && Document"],
            AV => &[VIDEO_CTX, AUDIO_CTX],
            VISUAL => &[VIDEO_CTX, IMAGE_CTX],
            SCOPE_VIDEO => &[VIDEO_CTX],
            SCOPE_IMAGE => &[IMAGE_CTX],
            _ => match context {
                "Viewport" => &["Viewport"],
                "Workspace && !TextInput && !Modal" => &["Workspace && !TextInput && !Modal"],
                "Workspace && !Modal" if self.through_modal => &["Workspace"],
                "Workspace && !Modal" => &["Workspace && !Modal"],
                _ => &[],
            },
        }
    }
}

#[derive(Clone, Copy)]
struct Scope {
    context: &'static str,
    mask: u8,
    through_modal: bool,
}

const fn scope(context: &'static str, mask: u8) -> Scope {
    Scope {
        context,
        mask,
        through_modal: false,
    }
}

const VIDEO_CTX: &str = "Viewport && media == video";
const IMAGE_CTX: &str = "Viewport && media == image";
const AUDIO_CTX: &str = "Viewport && media == audio";

const VIDEO: Scope = scope(VIDEO_CTX, SCOPE_VIDEO);
const IMAGE: Scope = scope(IMAGE_CTX, SCOPE_IMAGE);
const PLAYBACK: Scope = scope(VIDEO_CTX, AV);
const PLAYBACK_DOC: Scope = scope(VIDEO_CTX, AV_DOCUMENT);
const VIDEO_IMAGE: Scope = scope(VIDEO_CTX, VISUAL);
const IMAGE_VIDEO: Scope = scope(IMAGE_CTX, VISUAL);
const VIEWPORT: Scope = scope("Viewport", SCOPE_ALL);
const WORKSPACE: Scope = scope("Workspace", SCOPE_ALL);
const OUTSIDE_TEXT: Scope = scope("Workspace && !TextInput", SCOPE_ALL);
const GLOBAL: Scope = Scope {
    through_modal: true,
    ..WORKSPACE
};

const fn act(
    id: &'static str,
    category: ActionCategory,
    scope: Scope,
    [default_key, mpv_key, pot_key, iina_key]: [&'static str; 4],
) -> ActionEntry {
    ActionEntry {
        id,
        category,
        context: scope.context,
        scope: scope.mask,
        through_modal: scope.through_modal,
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
        IMAGE,
        [key, mpv_key, key, key],
    )
}

/// Defaults in Iris, mpv, PotPlayer and IINA order. The same scope drives
/// conflict detection and dispatch, including shortcuts usable in modals.
pub const ACTIONS: &[ActionEntry] = &[
    // Playback & timeline
    act("toggle_pause", C_PLAY, PLAYBACK_DOC, ["space"; 4]),
    act("seek_back", C_PLAY, PLAYBACK, ["left"; 4]),
    act("seek_forward", C_PLAY, PLAYBACK, ["right"; 4]),
    act(
        "seek_back_large",
        C_PLAY,
        PLAYBACK,
        ["shift-left", "down", "alt-left", "shift-left"],
    ),
    act(
        "seek_forward_large",
        C_PLAY,
        PLAYBACK,
        ["shift-right", "up", "alt-right", "shift-right"],
    ),
    act("frame_back", C_PLAY, VIDEO, [",", ",", "d", ","]),
    act("frame_forward", C_PLAY, VIDEO, [".", ".", "f", "."]),
    act("speed_down", C_PLAY, PLAYBACK, ["[", "[", "x", "["]),
    act("speed_up", C_PLAY, PLAYBACK, ["]", "]", "c", "]"]),
    act(
        "reset_speed",
        C_PLAY,
        PLAYBACK,
        ["backspace", "backspace", "z", "backspace"],
    ),
    act("hold_speed_boost", C_PLAY, PLAYBACK, [""; 4]),
    act(
        "toggle_loop",
        C_PLAY,
        PLAYBACK,
        ["l", "shift-l", "alt-l", "secondary-l"],
    ),
    act(
        "cycle_playback_mode",
        C_PLAY,
        PLAYBACK,
        ["shift-l", "alt-shift-l", "shift-l", "shift-l"],
    ),
    act("cycle_ab_loop", C_PLAY, PLAYBACK, ["ctrl-shift-l"; 4]),
    act("clear_ab_loop", C_PLAY, PLAYBACK, ["ctrl-alt-shift-l"; 4]),
    act(
        "prev_chapter",
        C_PLAY,
        PLAYBACK,
        ["shift-[", "pageup", "shift-pageup", "shift-["],
    ),
    act(
        "next_chapter",
        C_PLAY,
        PLAYBACK,
        ["shift-]", "pagedown", "shift-pagedown", "shift-]"],
    ),
    act("next_highlight", C_PLAY, PLAYBACK, ["ctrl-alt-j"; 4]),
    act("play_highlights", C_PLAY, PLAYBACK, ["ctrl-alt-h"; 4]),
    act("note_highlight", C_PLAY, PLAYBACK, ["ctrl-alt-n"; 4]),
    act(
        "jump_to_time",
        C_PLAY,
        PLAYBACK,
        ["secondary-g", "secondary-g", "g", "secondary-g"],
    ),
    act("add_time_marker", C_PLAY, PLAYBACK, ["shift-m"; 4]),
    act("prev_time_marker", C_PLAY, PLAYBACK, ["alt-["; 4]),
    act("next_time_marker", C_PLAY, PLAYBACK, ["alt-]"; 4]),
    // Audio & subtitles
    act("volume_up", C_AV, PLAYBACK, ["up", "0", "up", "up"]),
    act("volume_down", C_AV, PLAYBACK, ["down", "9", "down", "down"]),
    act("toggle_mute", C_AV, PLAYBACK, ["m"; 4]),
    act("toggle_subs", C_AV, PLAYBACK, ["v", "v", "alt-h", "v"]),
    act("cycle_sub", C_AV, VIDEO, ["j", "j", "l", "shift-s"]),
    act(
        "sub_seek_prev",
        C_AV,
        VIDEO,
        ["shift-,", "ctrl-left", "shift-,", "shift-,"],
    ),
    act(
        "sub_seek_next",
        C_AV,
        VIDEO,
        ["shift-.", "ctrl-right", "shift-.", "shift-."],
    ),
    act("sub_delay_back", C_AV, VIDEO, ["z", "z", ",", "z"]),
    act("sub_delay_forward", C_AV, VIDEO, ["x", "x", ".", "x"]),
    act(
        "sub_delay_reset",
        C_AV,
        VIDEO,
        ["shift-z", "ctrl-shift-z", "/", "shift-z"],
    ),
    act("cycle_audio", C_AV, PLAYBACK, ["a", "3", "a", "a"]),
    act(
        "audio_delay_back",
        C_AV,
        PLAYBACK,
        ["alt-z", "ctrl--", "alt-,", "alt-z"],
    ),
    act(
        "audio_delay_forward",
        C_AV,
        PLAYBACK,
        ["alt-x", "ctrl-=", "alt-.", "alt-x"],
    ),
    act(
        "audio_delay_reset",
        C_AV,
        PLAYBACK,
        ["alt-shift-z", "ctrl-shift-0", "alt-/", "alt-shift-z"],
    ),
    act("load_subtitle", C_AV, VIDEO, ["secondary-alt-o"; 4]),
    // Video view & transform
    act("cycle_aspect", C_VIEW, VIDEO, ["c", "shift-a", "f6", "c"]),
    act(
        "rotate_cw",
        C_VIEW,
        VIDEO_IMAGE,
        ["r", "alt-right", "alt-k", "r"],
    ),
    act(
        "rotate_ccw",
        C_VIEW,
        VIDEO_IMAGE,
        ["shift-r", "alt-left", "alt-j", "shift-r"],
    ),
    act(
        "toggle_hflip",
        C_VIEW,
        VIDEO_IMAGE,
        ["h", "alt-h", "alt-m", "h"],
    ),
    act(
        "toggle_vflip",
        C_VIEW,
        VIDEO_IMAGE,
        ["shift-h", "alt-v", "alt-v", "shift-h"],
    ),
    act("video_window_fit", C_WIN, VIDEO, ["alt-shift-0"; 4]),
    act("video_window_half", C_WIN, VIDEO, ["alt-shift-1"; 4]),
    act("video_window_actual", C_WIN, VIDEO, ["alt-shift-2"; 4]),
    act("video_window_one_half", C_WIN, VIDEO, ["alt-shift-3"; 4]),
    act("video_window_double", C_WIN, VIDEO, ["alt-shift-4"; 4]),
    // Photo viewer
    act("photo_advance", C_PHOTO, IMAGE, ["space"; 4]),
    act("photo_prev", C_PHOTO, IMAGE, ["left"; 4]),
    act("photo_next", C_PHOTO, IMAGE, ["right"; 4]),
    act(
        "toggle_image_size",
        C_PHOTO,
        IMAGE,
        ["alt-i", "1", "alt-i", "alt-i"],
    ),
    act("fit_image", C_PHOTO, IMAGE_VIDEO, ["0", "alt-0", "0", "0"]),
    act("zoom_in", C_PHOTO, IMAGE_VIDEO, ["="; 4]),
    act("zoom_out", C_PHOTO, IMAGE_VIDEO, ["-"; 4]),
    act("toggle_filmstrip", C_PHOTO, IMAGE, ["g"; 4]),
    act("toggle_slideshow", C_PHOTO, IMAGE, ["p"; 4]),
    act("photo_shuffle", C_PHOTO, IMAGE, ["shift-p"; 4]),
    act("photo_gallery", C_PHOTO, IMAGE, ["shift-g"; 4]),
    act("photo_compare", C_PHOTO, IMAGE, ["c"; 4]),
    act("photo_keep_view", C_PHOTO, IMAGE, ["k"; 4]),
    act("photo_peek", C_PHOTO, IMAGE, ["z"; 4]),
    // mpv Classic already uses 1 for actual size. Keep its five ratings together.
    rating(0, "x", "x"),
    rating(1, "1", "secondary-1"),
    rating(2, "2", "secondary-2"),
    rating(3, "3", "secondary-3"),
    rating(4, "4", "secondary-4"),
    rating(5, "5", "secondary-5"),
    act("photo_reject", C_PHOTO, IMAGE, ["shift-x"; 4]),
    act("photo_trash", C_PHOTO, IMAGE, ["delete"; 4]),
    act("photo_undo", C_PHOTO, IMAGE, ["secondary-z"; 4]),
    act("photo_redo", C_PHOTO, IMAGE, ["secondary-shift-z"; 4]),
    // Files & list
    act(
        "open_prev",
        C_FILE,
        VIEWPORT,
        ["pageup", "shift-,", "pageup", "secondary-left"],
    ),
    act(
        "open_next",
        C_FILE,
        VIEWPORT,
        ["pagedown", "shift-.", "pagedown", "secondary-right"],
    ),
    act(
        "open_file",
        C_FILE,
        WORKSPACE,
        ["secondary-o", "secondary-o", "f3", "secondary-o"],
    ),
    act("open_folder", C_FILE, WORKSPACE, ["secondary-shift-o"; 4]),
    act("open_url", C_FILE, WORKSPACE, ["secondary-u"; 4]),
    act("refresh_directory", C_FILE, WORKSPACE, ["secondary-r"; 4]),
    act("toggle_search", C_FILE, WORKSPACE, ["secondary-f"; 4]),
    act(
        "toggle_favorite",
        C_FILE,
        VIEWPORT,
        ["s", "shift-f", "b", "b"],
    ),
    act(
        "take_screenshot",
        C_FILE,
        WORKSPACE,
        ["secondary-s", "s", "secondary-e", "secondary-s"],
    ),
    // Window & workspace
    act("new_window", C_WIN, WORKSPACE, ["secondary-n"; 4]),
    act(
        "toggle_directory",
        C_WIN,
        OUTSIDE_TEXT,
        ["tab", "tab", "f7", "tab"],
    ),
    act(
        "toggle_fullscreen",
        C_WIN,
        OUTSIDE_TEXT,
        ["f", "f", "enter", "f"],
    ),
    act("fullscreen_display_1", C_WIN, OUTSIDE_TEXT, ["f11"; 4]),
    act("fullscreen_display_2", C_WIN, OUTSIDE_TEXT, ["f12"; 4]),
    act(
        "ui_size_up",
        C_WIN,
        GLOBAL,
        ["secondary-=", "", "secondary-=", "secondary-="],
    ),
    act(
        "ui_size_down",
        C_WIN,
        GLOBAL,
        ["secondary--", "", "secondary--", "secondary--"],
    ),
    act(
        "ui_size_reset",
        C_WIN,
        GLOBAL,
        ["secondary-0", "", "secondary-0", "secondary-0"],
    ),
    act("toggle_portrait_window", C_WIN, OUTSIDE_TEXT, [""; 4]),
    act(
        "cycle_window_size",
        C_WIN,
        OUTSIDE_TEXT,
        ["enter", "enter", "alt-enter", "enter"],
    ),
    act(
        "toggle_always_on_top",
        C_WIN,
        OUTSIDE_TEXT,
        ["t", "shift-t", "t", "secondary-shift-t"],
    ),
    act(
        "toggle_window_frame",
        C_WIN,
        WORKSPACE,
        ["secondary-shift-b"; 4],
    ),
    act("toggle_info", C_WIN, VIEWPORT, ["i", "i", "tab", "i"]),
    act("toggle_stats_hud", C_WIN, VIEWPORT, ["shift-i"; 4]),
    act("open_palette", C_WIN, WORKSPACE, ["secondary-p"; 4]),
    act(
        "open_settings",
        C_WIN,
        GLOBAL,
        ["secondary-,", "secondary-,", "f5", "secondary-,"],
    ),
    act("cycle_preset", C_WIN, WORKSPACE, ["alt-w"; 4]),
    act(
        "toggle_privacy_mode",
        C_WIN,
        WORKSPACE,
        ["secondary-shift-n"; 4],
    ),
    act(
        "quit",
        C_WIN,
        GLOBAL,
        ["secondary-q", "q", "secondary-q", "secondary-q"],
    ),
];

pub fn actions() -> &'static [ActionEntry] {
    ACTIONS
}

pub fn find_action(id: &str) -> Option<&'static ActionEntry> {
    ACTIONS.iter().find(|a| a.id == id)
}
