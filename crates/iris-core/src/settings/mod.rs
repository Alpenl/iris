//! User settings, kept in a small `key = value` file:
//! macOS `~/Library/Application Support/Iris/settings.conf`,
//! Windows `%APPDATA%\Iris\settings.conf`. `IRIS_SETTINGS` overrides the path.

mod parse;
mod types;

use std::path::Path;

use crate::fs_util;
pub use crate::fs_util::{data_dir, settings_path as path};
use crate::library::{SortBy, SortOrder};
pub use crate::locale::AppLocale;
pub use crate::photo::PhotoBackground;
use crate::write_guard::{WriteBlock, WriteGuard};

use parse::{
    WINDOW_HEIGHT, WINDOW_POS, WINDOW_WIDTH, join_id_list, list_id, parse_bool, parse_finite,
    read_conf, sanitize_line_value,
};
use types::{ConfEnum, DEFAULT_AUDIO_DEVICE, DEFAULT_THEME_ID};

pub(crate) use parse::MAX_SETTINGS_FILE_BYTES;
pub(crate) use parse::sanitize_bounded_text;
pub use parse::sanitize_font_name;
pub use types::{
    AlwaysOnTopMode, AssOverride, AudioChannelsMode, AudioEqPreset, AudioPassthroughMode,
    AutoUpdateMode, BOOST_MAX_VOLUME, DEFAULT_AUDIO_GAIN_DB, DEFAULT_AUDIO_MIX_DB,
    DEFAULT_DIRECTORY_WIDTH, DEFAULT_FULLSCREEN_HIDE_MS, DEFAULT_MAX_VOLUME,
    DEFAULT_SECONDARY_SUB_GAP, DEFAULT_SECONDARY_SUB_POS, DEFAULT_SUB_BACK_OPACITY,
    DEFAULT_SUB_BORDER_SIZE, DEFAULT_SUB_POS, DEFAULT_SUB_SCALE, DEFAULT_SUB_SHADOW_OFFSET,
    DEFAULT_WINDOW_SIZE, DeinterlaceMode, DockStyle, FitWindowToVideoPreference, FullscreenClock,
    HoldSpeedBoostRate, Hwdec, MAX_AUDIO_DELAY, MAX_AUDIO_GAIN_DB, MAX_AUDIO_MIX_DB,
    MAX_DIRECTORY_WIDTH, MAX_FONT_NAME_BYTES, MAX_FULLSCREEN_HIDE_MS, MAX_SECONDARY_SUB_GAP,
    MAX_SPEED, MAX_SUB_BACK_OPACITY, MAX_SUB_BORDER_SIZE, MAX_SUB_DELAY, MAX_SUB_POS,
    MAX_SUB_SCALE, MAX_SUB_SHADOW_OFFSET, MAX_VIDEO_EQ, MIN_AUDIO_GAIN_DB, MIN_AUDIO_MIX_DB,
    MIN_DIRECTORY_WIDTH, MIN_FULLSCREEN_HIDE_MS, MIN_SECONDARY_SUB_GAP, MIN_SPEED,
    MIN_SUB_BACK_OPACITY, MIN_SUB_BORDER_SIZE, MIN_SUB_POS, MIN_SUB_SCALE, MIN_SUB_SHADOW_OFFSET,
    MouseAction, OnEof, OpenWindowSize, OsdAnchor, PhotoDefault, ScreenshotFormat, Side,
    SideButtonsMode, SidebarRowDensity, SlideshowInterval, SpeedStep, SubLang, TimelineVisibility,
    UiSize, VideoEqProfile, VideoWheel, WheelAction, WindowFrame, audio_swresample_opts,
    sub_back_color_hex,
};

/// One `settings.conf` key: how its value is parsed into, and written from, [`Settings`].
/// `save` returns `None` to omit the line. Invalid values leave the current value unchanged
/// unless the field's `load` says otherwise.
struct Field {
    key: &'static str,
    load: fn(&mut Settings, &str),
    save: fn(&Settings) -> Option<String>,
}

macro_rules! field {
    ($name:ident: $ty:ty $(= $initial:expr)? => bool) => {
        Field {
            key: stringify!($name),
            load: |s, v| {
                if let Some(b) = parse_bool(v) {
                    s.$name = b;
                }
            },
            save: |s| Some(s.$name.to_string()),
        }
    };
    ($name:ident: $ty:ty $(= $initial:expr)? => enum) => {
        Field {
            key: stringify!($name),
            load: |s, v| {
                if let Some(x) = ConfEnum::from_conf(v) {
                    s.$name = x;
                }
            },
            save: |s| Some(s.$name.conf_name().to_owned()),
        }
    };
    ($name:ident: $ty:ty = $default:expr => text) => {
        Field {
            key: stringify!($name),
            load: |s, v| {
                let clean = sanitize_line_value(v);
                if !clean.is_empty() {
                    s.$name = clean;
                }
            },
            save: |s| {
                let clean = sanitize_line_value(&s.$name);
                Some(if clean.is_empty() { $default } else { clean })
            },
        }
    };
    ($name:ident: $ty:ty => font($normalize:expr)) => {{
        const NORMALIZE: fn(&str) -> Option<String> = $normalize;
        Field {
            key: stringify!($name),
            load: |s, v| {
                if let Some(clean) = NORMALIZE(v) {
                    s.$name = clean;
                }
            },
            save: |s| NORMALIZE(&s.$name).filter(|name| !name.is_empty()),
        }
    }};
    ($name:ident: $ty:ty $(= $initial:expr)? => ids) => {
        Field {
            key: stringify!($name),
            load: |s, v| s.$name = v.split(',').filter_map(list_id).map(String::from).collect(),
            save: |s| join_id_list(&s.$name),
        }
    };
    ($name:ident: $ty:ty $(= $initial:expr)? => int($min:expr, $max:expr)) => {
        Field {
            key: stringify!($name),
            load: |s, v| {
                if let Ok(val) = v.parse::<$ty>() {
                    s.$name = val.clamp($min, $max);
                }
            },
            save: |s| Some(s.$name.clamp($min, $max).to_string()),
        }
    };
    ($name:ident: $ty:ty = $default:expr => float($min:expr, $max:expr, $fmt:literal)) => {
        Field {
            key: stringify!($name),
            load: |s, v| {
                if let Some(val) = parse_finite::<$ty>(v) {
                    s.$name = val.clamp($min, $max);
                }
            },
            save: |s| {
                let val = if s.$name.is_finite() {
                    s.$name.clamp($min, $max)
                } else {
                    $default
                };
                Some(format!($fmt, val))
            },
        }
    };
    ($name:ident: $ty:ty $(= $initial:expr)? => custom(load = $load:expr, save = $save:expr)) => {
        Field {
            key: stringify!($name),
            load: $load,
            save: $save,
        }
    };
}

// One declaration fixes field order, defaults, edits and both directions of the file format.
macro_rules! settings {
    ($($(#[$attr:meta])* $name:ident: $ty:ty $(= $initial:expr)? => $codec:ident $(($($args:tt)*))?,)+
        $(($first:ident, $second:ident),)*) => {
        #[derive(Clone, Debug, PartialEq)]
        pub struct Settings {
            $($(#[$attr])* pub $name: $ty,)+
        }

        const FIELDS: &[Field] = &[
            $(field!($name: $ty $(= $initial)? => $codec $(($($args)*))?),)+
        ];

        impl Default for Settings {
            fn default() -> Self {
                Self { $($name: settings!(@value $ty $(, $initial)?),)+ }
            }
        }

        impl Settings {
            fn apply_edits(&mut self, before: &Self, edited: &Self) {
                $(if before.$name != edited.$name {
                    settings!(@apply self, before, edited, $name);
                })+
                $(if before.$first != edited.$first || before.$second != edited.$second {
                    (self.$first, self.$second) = (edited.$first, edited.$second);
                })*
            }
        }
    };
    (@apply $disk:ident, $before:ident, $edited:ident, disabled_plugins) => {
        merge_plugin_edits(&mut $disk.disabled_plugins, &$before.disabled_plugins, &$edited.disabled_plugins)
    };
    (@apply $disk:ident, $before:ident, $edited:ident, active_preset) => {
        // Releasing a missing or outgoing preset must not clear a newer selection.
        if $edited.active_preset != "default" || $disk.active_preset == $before.active_preset {
            $disk.active_preset.clone_from(&$edited.active_preset);
        }
    };
    (@apply $disk:ident, $before:ident, $edited:ident, $name:ident) => {
        $disk.$name.clone_from(&$edited.$name)
    };
    (@value $ty:ty, $initial:expr) => { $initial };
    (@value $ty:ty) => { <$ty>::default() };
}

settings! {
    /// Which edge the directory sits on, docked and in the fullscreen popup.
    directory_side: Side => enum,
    /// Width of the directory panel in logical pixels.
    directory_width: f32 = DEFAULT_DIRECTORY_WIDTH => float(MIN_DIRECTORY_WIDTH, MAX_DIRECTORY_WIDTH, "{:.0}"),
    /// Automatically size the directory width proportionally to viewport/screen width.
    directory_width_auto: bool = true => bool,
    /// Whether the directory starts expanded in windowed mode.
    directory_open: bool => bool,
    /// Row density for sidebar lists (`comfortable` = 2x large-cover rows, `compact` = 1x rows).
    sidebar_row_density: SidebarRowDensity => enum,
    /// Reveal the collapsed sidebar on edge hover in windowed mode (fullscreen always enables it).
    windowed_edge_hover_sidebar: bool => bool,
    /// Remember and restore the windowed dimensions, position, and mode across launches.
    remember_window_size: bool = true => bool,
    window_width: Option<f32> => custom(
        load = |s, v| s.window_width = parse_finite(v).filter(|w| WINDOW_WIDTH.contains(w)),
        save = |s| saved_window_size(s).map(|(w, _)| format!("{w:.0}"))
    ),
    window_height: Option<f32> => custom(
        load = |s, v| s.window_height = parse_finite(v).filter(|h| WINDOW_HEIGHT.contains(h)),
        save = |s| saved_window_size(s).map(|(_, h)| format!("{h:.0}"))
    ),
    window_x: Option<f32> => custom(
        load = |s, v| s.window_x = parse_finite(v).filter(|x| WINDOW_POS.contains(x)),
        save = |s| saved_window_pos(s).map(|(x, _)| format!("{x:.0}"))
    ),
    window_y: Option<f32> => custom(
        load = |s, v| s.window_y = parse_finite(v).filter(|y| WINDOW_POS.contains(y)),
        save = |s| saved_window_pos(s).map(|(_, y)| format!("{y:.0}"))
    ),
    window_maximized: bool => bool,
    window_fullscreen: bool => bool,
    volume: Option<f64> => custom(
        load = |s, v| s.volume = parse_finite(v).filter(|v| (0. ..=BOOST_MAX_VOLUME).contains(v)),
        save = |s| s.volume.filter(|v| v.is_finite()).map(|v| format!("{:.0}", v.clamp(0., BOOST_MAX_VOLUME)))
    ),
    /// Whether audio output is muted.
    muted: bool => bool,
    speed: Option<f64> => custom(
        load = |s, v| s.speed = parse_finite(v).filter(|v| (MIN_SPEED..=MAX_SPEED).contains(v)),
        save = |s| s.speed.filter(|v| v.is_finite()).map(|v| format!("{:.2}", v.clamp(MIN_SPEED, MAX_SPEED)))
    ),
    /// Single-tap increment for `speed_up` / `speed_down` shortcuts (`0.01×`..`0.25×`).
    speed_step: SpeedStep => enum,
    on_eof: OnEof => enum,
    /// Seek step in seconds for Left / Right keys.
    seek_step: f64 = 5. => custom(
        load = |s, v| {
            if let Some(step) = parse_finite(v).filter(|step| (1. ..=60.).contains(step)) {
                s.seek_step = step;
            }
        },
        save = |s| {
            let step = if s.seek_step.is_finite() {
                (s.seek_step.clamp(1., 60.) * 100.).round() / 100.
            } else {
                5.
            };
            Some(if step.fract() == 0. { format!("{step:.0}") } else { step.to_string() })
        }
    ),
    hwdec: Hwdec => enum,
    /// Resume videos from their last recorded position.
    resume_playback: bool = true => bool,
    /// Always reuse the current window when opening new media from the file manager or
    /// File → Open instead of spawning a new window (dropping onto a window always replaces it).
    single_window: bool => bool,
    /// Allow several windows to play video/audio at the same time. Off by default:
    /// starting or resuming timed playback in one window pauses siblings.
    simultaneous_playback: bool => bool,
    /// Whether primary subtitles are visible (`mpv sub-visibility`).
    sub_visible: bool = true => bool,
    sub_lang: SubLang => enum,
    /// Subtitle font scale multiplier (mpv `sub-scale`).
    sub_scale: f64 = DEFAULT_SUB_SCALE => float(MIN_SUB_SCALE, MAX_SUB_SCALE, "{:.2}"),
    /// Vertical subtitle position in percent (`0` top ..= `150`, mpv `sub-pos`).
    /// Values above 100% place subtitles below the video when a letterbox area exists.
    sub_pos: i64 = DEFAULT_SUB_POS => int(MIN_SUB_POS, MAX_SUB_POS),
    /// Vertical position of the secondary subtitle slot in percent
    /// (`0` top ..= `150`, mpv `secondary-sub-pos`). Independent of `sub_pos`.
    secondary_sub_pos: i64 = DEFAULT_SECONDARY_SUB_POS => int(MIN_SUB_POS, MAX_SUB_POS),
    /// Place the secondary subtitle directly above the primary subtitle,
    /// following `sub_pos` instead of the independent `secondary_sub_pos`.
    secondary_sub_follow_primary: bool => bool,
    /// Gap in percent points kept above the primary subtitle while
    /// `secondary_sub_follow_primary` is enabled.
    secondary_sub_gap: i64 = DEFAULT_SECONDARY_SUB_GAP => int(MIN_SECONDARY_SUB_GAP, MAX_SECONDARY_SUB_GAP),
    /// Optional custom subtitle font family name (empty uses mpv default `sans-serif`).
    sub_font: String => font(|v| Some(sanitize_font_name(v))),
    /// Subtitle outline/border thickness (`0.0..=6.0`, mpv `sub-border-size`).
    sub_border_size: f64 = DEFAULT_SUB_BORDER_SIZE => float(MIN_SUB_BORDER_SIZE, MAX_SUB_BORDER_SIZE, "{:.2}"),
    /// Subtitle drop-shadow offset (`0.0..=4.0`, mpv `sub-shadow-offset`).
    sub_shadow_offset: f64 = DEFAULT_SUB_SHADOW_OFFSET => float(MIN_SUB_SHADOW_OFFSET, MAX_SUB_SHADOW_OFFSET, "{:.2}"),
    /// Subtitle background box opacity in percent (`0..=100`, mapped to mpv `sub-back-color`).
    sub_back_opacity: u8 = DEFAULT_SUB_BACK_OPACITY => custom(
        load = |s, v| {
            if let Ok(op) = v.parse::<i64>() {
                s.sub_back_opacity =
                    op.clamp(i64::from(MIN_SUB_BACK_OPACITY), i64::from(MAX_SUB_BACK_OPACITY)) as u8;
            }
        },
        save = |s| Some(s.sub_back_opacity.clamp(MIN_SUB_BACK_OPACITY, MAX_SUB_BACK_OPACITY).to_string())
    ),
    /// How custom subtitle styling interacts with ASS/SSA scripts (`mpv sub-ass-override`).
    sub_ass_override: AssOverride => enum,
    /// Video deinterlacing mode (`mpv deinterlace`).
    deinterlace: DeinterlaceMode => enum,
    /// Audio channel layout downmix mode (`mpv audio-channels`).
    audio_channels: AudioChannelsMode => enum,
    /// Dolby / DTS bitstream passthrough policy (`mpv audio-spdif`).
    audio_passthrough: AudioPassthroughMode => enum,
    /// Normalize surround-to-stereo downmix to prevent clipping (`mpv audio-normalize-downmix`).
    audio_normalize_downmix: bool => bool,
    /// Fold LFE (.1) channel into downmixed output (`libswresample lfe_mix_level`).
    audio_lfe_downmix: bool => bool,
    /// Center-channel downmix level offset in dB (`-12.0..=+12.0`, `libswresample center_mix_level`).
    audio_center_mix_db: f64 = DEFAULT_AUDIO_MIX_DB => float(MIN_AUDIO_MIX_DB, MAX_AUDIO_MIX_DB, "{:.1}"),
    /// Surround-channel downmix level offset in dB (`-12.0..=+12.0`, `libswresample surround_mix_level`).
    audio_surround_mix_db: f64 = DEFAULT_AUDIO_MIX_DB => float(MIN_AUDIO_MIX_DB, MAX_AUDIO_MIX_DB, "{:.1}"),
    /// Static software audio gain in dB (`-12.0..=+12.0`, `lavfi=[volume=<dB>]`).
    audio_gain_db: f64 = DEFAULT_AUDIO_GAIN_DB => float(MIN_AUDIO_GAIN_DB, MAX_AUDIO_GAIN_DB, "{:.1}"),
    /// Safe static `lavfi` audio EQ / loudness preset (`mpv af`).
    audio_eq_preset: AudioEqPreset => enum,
    /// Persistent global video equalizer values (`mpv brightness`, `contrast`,
    /// `saturation`, and `gamma`). Values are clamped to `-100..=100`.
    video_eq_brightness: i64 => int(-MAX_VIDEO_EQ, MAX_VIDEO_EQ),
    video_eq_contrast: i64 => int(-MAX_VIDEO_EQ, MAX_VIDEO_EQ),
    video_eq_saturation: i64 => int(-MAX_VIDEO_EQ, MAX_VIDEO_EQ),
    video_eq_gamma: i64 => int(-MAX_VIDEO_EQ, MAX_VIDEO_EQ),
    /// Mouse wheel action over the video viewport.
    video_wheel: VideoWheel => enum,
    /// Action when scrolling with Ctrl (Windows) / Cmd (macOS) held.
    ctrl_wheel: WheelAction => enum,
    /// Action when scrolling with Shift held.
    shift_wheel: WheelAction = WheelAction::Seek => enum,
    /// Mouse middle-click action over the viewport.
    middle_click: MouseAction => enum,
    /// Double-click action over video/audio viewport.
    video_double_click: MouseAction => enum,
    /// Mouse side buttons (Back / Forward) action.
    side_buttons: SideButtonsMode => enum,
    /// Single-click on the video viewport pauses / resumes playback.
    single_click_pause: bool = true => bool,
    plugin_gestures: bool = true => bool,
    /// Double-clicking a photo toggles 1:1 actual size (otherwise fullscreen).
    photo_double_click_actual: bool = true => bool,
    /// Milliseconds of idle mouse before hiding fullscreen chrome.
    fullscreen_hide_ms: u64 = DEFAULT_FULLSCREEN_HIDE_MS => int(MIN_FULLSCREEN_HIDE_MS, MAX_FULLSCREEN_HIDE_MS),
    /// Default view when opening a photo.
    photo_default: PhotoDefault => enum,
    /// Directory sort criterion and direction.
    sort_by: SortBy => enum,
    sort_order: SortOrder => enum,
    /// Include subtitles when taking screenshots.
    screenshot_subs: bool = true => bool,
    /// Output image format for screenshots (`png` / `jpg` / `webp`).
    screenshot_format: ScreenshotFormat => enum,
    /// Optional custom screenshot save directory (empty uses platform Pictures/Desktop default).
    screenshot_dir: String => custom(
        load = |s, dir| {
            if Settings::valid_screenshot_dir(dir) {
                dir.clone_into(&mut s.screenshot_dir);
            }
        },
        save = |s| {
            (!s.screenshot_dir.is_empty() && Settings::valid_screenshot_dir(&s.screenshot_dir))
                .then(|| s.screenshot_dir.clone())
        }
    ),
    /// Automatically copy saved screenshots to the system clipboard.
    screenshot_copy_clipboard: bool = true => bool,
    /// Keep window floating above other apps.
    always_on_top_mode: AlwaysOnTopMode => enum,
    /// Show bottom thumbnail filmstrip when browsing photos.
    photo_filmstrip: bool = true => bool,
    /// Photo canvas background (`dark` / `light` / `checker`).
    photo_background: PhotoBackground => enum,
    /// Preserve zoom and pan transform when switching between photos.
    photo_keep_view: bool => bool,
    /// Auto-advance interval for photo slideshows (`3s` / `5s` / `10s`).
    slideshow_interval: SlideshowInterval => enum,
    /// Shuffle photo slideshow order.
    slideshow_shuffle: bool => bool,
    /// Plugin IDs explicitly disabled by the user.
    disabled_plugins: Vec<String> => ids,
    /// Release-build developer mode: shows local plugin dev-folder sideload and hot
    /// reload. Off by default; each sideload still goes through permission review.
    plugin_developer_mode: bool => bool,
    /// Active workspace preset ID (`"default"`, built-in, custom slug, or `"plugin:<pid>"`).
    active_preset: String = "default".into() => text,
    /// Active UI visual theme ID (built-in or plugin-provided).
    theme_id: String = DEFAULT_THEME_ID.into() => text,
    /// Window frame: standard titlebar or frameless. Plugin themes never change it.
    window_frame: WindowFrame => enum,
    /// Bottom playback dock form (`standard`, `floating`).
    dock_style: DockStyle => enum,
    /// Timeline visibility in the playback dock (`auto`, `always`, `never`).
    timeline_visibility: TimelineVisibility => enum,
    /// Use a heat or loudness silhouette instead of the classic seek bar.
    timeline_curve: bool = true => bool,
    /// Show frame-step (-1f/+1f) and idle A-B loop buttons directly on the playback dock.
    dock_precision_controls: bool => bool,
    /// Fit windowed playback frame to the active video's display size and aspect ratio.
    fit_window_to_video: FitWindowToVideoPreference => enum,
    /// Initial window / display size applied when opening a video.
    open_window_size: OpenWindowSize => enum,
    /// Fit windowed music playback to a compact fixed-scale frame matching embedded cover aspect.
    music_fit_window: bool => bool,
    /// Viewport anchor position for transient OSD and toast banners.
    osd_anchor: OsdAnchor => enum,
    fullscreen_clock: FullscreenClock => enum,
    /// Preferred audio output device name (`"auto"` by default).
    audio_device: String = DEFAULT_AUDIO_DEVICE.into() => text,
    /// Allow software volume gain up to 200% (`mpv volume-max`).
    volume_boost: bool => bool,
    /// Preserve audio pitch when playback speed is not 1.0x (`mpv audio-pitch-correction`).
    audio_pitch_correction: bool = true => bool,
    /// Global UI size: Small, Standard, Large, or XLarge.
    ui_size: UiSize => enum,
    /// Optional custom UI font family name (empty uses built-in Space Grotesk).
    ui_font: String => font(parse::checked_font_name),
    /// Optional custom monospace font family name (empty uses built-in IBM Plex Mono).
    mono_font: String => font(parse::checked_font_name),
    /// Automatic client update check and background download policy.
    auto_update: AutoUpdateMode => enum,
    /// UI language preference (`system`, `zh-hans`, or `en`).
    locale: AppLocale => enum,
    /// Privacy mode: stops recording recent/progress history, hides history UI,
    /// and clears OS taskbar/recent-documents entries.
    privacy_mode: bool => bool,
    /// Send a daily installation heartbeat when privacy and protection gates permit it.
    telemetry_enabled: bool = true => bool,
    /// Include bounded, allowlisted error counters in telemetry.
    telemetry_errors: bool = true => bool,
    /// Hold Right Arrow (300ms) while playing to engage temporary speed boost; short taps still seek forward.
    hold_right_speed_boost: bool => bool,
    /// Temporary playback speed multiplier shared by hold-Right and the `hold_speed_boost` action.
    hold_speed_boost_rate: HoldSpeedBoostRate => enum,

    // Each pair describes one choice. Keep the two halves from the same window.
    (window_width, window_height),
    (window_x, window_y),
    (window_fullscreen, window_maximized),
    (directory_width, directory_width_auto),
    (sort_by, sort_order),
}

/// Each plugin toggle owns only that ID. Preserve concurrent additions, removals and order.
fn merge_plugin_edits(disk: &mut Vec<String>, before: &[String], edited: &[String]) {
    use std::collections::HashSet;

    if disk == before {
        edited.clone_into(disk);
        return;
    }
    let previous: HashSet<_> = before.iter().collect();
    let mut next: HashSet<_> = edited.iter().collect();
    disk.retain(|id| !previous.contains(id) || next.contains(id));
    for id in disk.iter() {
        next.remove(id);
    }
    disk.extend(
        edited
            .iter()
            .filter(|id| !previous.contains(*id) && next.remove(*id))
            .cloned(),
    );
}

/// Result of loading `settings.conf` with Fail-Closed write protection state.
#[derive(Clone, Debug, PartialEq)]
pub struct SettingsLoad {
    pub settings: Settings,
    pub write_guard: WriteGuard,
    pub error: Option<String>,
}

impl SettingsLoad {
    fn failed(reason: impl Into<String>) -> Self {
        Self {
            settings: Settings::default(),
            write_guard: WriteGuard::load_error(),
            error: Some(reason.into()),
        }
    }

    pub fn is_write_blocked(&self) -> bool {
        self.write_guard.is_blocked()
    }

    pub fn write_block(&self) -> WriteBlock {
        self.write_guard.state()
    }
}

impl Settings {
    /// Maximum allowed playback volume (`200.0` when `volume_boost` is enabled, otherwise `100.0`).
    pub const fn max_volume(&self) -> f64 {
        if self.volume_boost {
            BOOST_MAX_VOLUME
        } else {
            DEFAULT_MAX_VOLUME
        }
    }

    /// Returns `true` when every field applied by `Session::apply_settings` matches `other`.
    /// Used by cross-window sync so updating global memory baselines (`speed`, `volume`,
    /// `muted`, `sub_visible`, photo preferences, etc.) propagates to sibling windows for
    /// future windows and relaunches without replaying live mpv session configuration.
    pub fn live_session_config_eq(&self, other: &Self) -> bool {
        self.hwdec == other.hwdec
            && self.sub_lang == other.sub_lang
            && self.sub_scale == other.sub_scale
            && self.on_eof == other.on_eof
            && self.sub_pos == other.sub_pos
            && self.secondary_sub_pos == other.secondary_sub_pos
            && self.secondary_sub_follow_primary == other.secondary_sub_follow_primary
            && self.secondary_sub_gap == other.secondary_sub_gap
            && self.sub_font == other.sub_font
            && self.sub_border_size == other.sub_border_size
            && self.sub_shadow_offset == other.sub_shadow_offset
            && self.sub_back_opacity == other.sub_back_opacity
            && self.sub_ass_override == other.sub_ass_override
            && self.deinterlace == other.deinterlace
            && self.audio_channels == other.audio_channels
            && self.audio_passthrough == other.audio_passthrough
            && self.audio_normalize_downmix == other.audio_normalize_downmix
            && self.audio_lfe_downmix == other.audio_lfe_downmix
            && (self.audio_center_mix_db - other.audio_center_mix_db).abs() < 0.001
            && (self.audio_surround_mix_db - other.audio_surround_mix_db).abs() < 0.001
            && (self.audio_gain_db - other.audio_gain_db).abs() < 0.001
            && self.audio_eq_preset == other.audio_eq_preset
            && self.video_eq_brightness == other.video_eq_brightness
            && self.video_eq_contrast == other.video_eq_contrast
            && self.video_eq_saturation == other.video_eq_saturation
            && self.video_eq_gamma == other.video_eq_gamma
            && self.volume_boost == other.volume_boost
            && self.audio_pitch_correction == other.audio_pitch_correction
            && self.audio_device == other.audio_device
    }

    /// Paths must survive the line-based settings format without any edits.
    /// The empty string is the explicit reset to the system default.
    pub fn valid_screenshot_dir(dir: &str) -> bool {
        dir.is_empty()
            || (Path::new(dir).is_absolute()
                && dir.len() <= 1024
                && dir.trim() == dir
                && !dir.chars().any(char::is_control))
    }

    pub fn load() -> Self {
        Self::load_checked().settings
    }

    pub fn load_checked() -> SettingsLoad {
        path().map_or_else(
            || SettingsLoad::failed("无法确定配置目录"),
            |p| Self::load_from_checked(&p),
        )
    }

    pub fn load_from(path: &Path) -> Self {
        Self::load_from_checked(path).settings
    }

    pub fn load_from_checked(path: &Path) -> SettingsLoad {
        if crate::profile_restore::is_restore_pending(path) {
            log::warn!(
                "profile restore is pending for {}; blocking settings writes until restart",
                path.display()
            );
            return SettingsLoad {
                settings: Self::default(),
                write_guard: WriteGuard::restore_conflict(),
                error: Some("配置恢复等待重启完成".into()),
            };
        }
        let text = match read_conf(path) {
            Ok((text, _)) => text,
            Err(e) => {
                log::warn!(
                    "reading settings from {} failed ({e}); keeping file intact and blocking writes",
                    path.display()
                );
                return SettingsLoad::failed(format!("读取失败：{e}"));
            }
        };
        let doc = match parse::document(&text) {
            Ok(parsed) => parsed,
            Err(reason) => {
                log::warn!(
                    "parsing settings from {} failed ({reason}); keeping file intact and blocking writes",
                    path.display()
                );
                return SettingsLoad::failed(reason);
            }
        };
        // A newer file may be readable but impossible to rewrite losslessly.
        // Keep all understood settings (notably privacy mode) active in this case.
        let error = doc.unknown.err();
        let write_guard = if let Some(reason) = error {
            log::warn!("blocking writes to settings.conf: {reason}");
            WriteGuard::load_error()
        } else {
            WriteGuard::default()
        };
        SettingsLoad {
            settings: doc.settings.unwrap_or_default(),
            write_guard,
            error: error.map(str::to_owned),
        }
    }

    /// A backup has no local file from which to carry unknown entries forward.
    pub(crate) fn parse_backup_conf_text(text: &str) -> Result<Self, String> {
        let parsed = parse::document(text)?;
        if !parsed.unknown?.is_empty() {
            return Err("backup contains unsupported settings".into());
        }
        Ok(parsed.settings.unwrap_or_default())
    }

    /// Portable imports must reject the same write-blocking values as a normal save.
    pub(crate) fn validate_persisted_bytes(bytes: &[u8]) -> Result<(), String> {
        if bytes.len() > MAX_SETTINGS_FILE_BYTES {
            return Err("settings.conf exceeds size limit".into());
        }
        let text = std::str::from_utf8(bytes)
            .map_err(|_| "settings.conf is not valid UTF-8".to_owned())?;
        parse::document(text)?.unknown?;
        Ok(())
    }

    /// Validates and parses raw `settings.conf` text into a [`Settings`] value.
    pub fn parse_conf_text(text: &str) -> Result<Self, String> {
        Ok(parse::document(text)?.settings.unwrap_or_default())
    }

    /// Serializes all fields to canonical `settings.conf` text.
    pub fn to_conf_text(&self) -> String {
        let mut text = String::new();
        for field in FIELDS {
            if let Some(value) = (field.save)(self) {
                text.push_str(field.key);
                text.push_str(" = ");
                text.push_str(&value);
                text.push('\n');
            }
        }
        text
    }

    pub fn save(&self) {
        let Some(p) = path() else { return };
        if let Err(e) = self.save_to(&p) {
            log::error!("saving settings to {} failed: {e}", p.display());
        }
    }

    pub fn save_to(&self, path: &Path) -> std::io::Result<()> {
        self.write_to(path, None)
    }

    /// A regular window owns its edits, while explicit saves replace all known preferences.
    pub(crate) fn write_to(&self, path: &Path, before: Option<&Self>) -> std::io::Result<()> {
        let _guard = crate::profile_restore::guard_save(path, "settings.conf")?;
        let (existing, original) = read_conf(path)?;
        let text = self.render_changes(&existing, before)?;
        if text == existing && original.is_some() {
            return fs_util::FileStamp::verify(path, original.as_ref());
        }
        fs_util::atomic_write_at(path, text, original.as_ref()).map(drop)
    }

    /// Render the exact bytes for either a regular save or a backup restore
    /// while keeping unknown fields from the version being replaced.
    pub fn to_conf_text_preserving(&self, existing: &str) -> std::io::Result<String> {
        self.render_changes(existing, None)
    }

    fn render_changes(&self, existing: &str, before: Option<&Self>) -> std::io::Result<String> {
        // Backup restores stage several sections under a larger combined limit.
        if existing.len() > MAX_SETTINGS_FILE_BYTES {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "settings.conf exceeds size limit",
            ));
        }
        let mut doc = parse::document(existing).map_err(|_| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "invalid settings.conf syntax",
            )
        })?;
        // A new file, including one with only unknown keys, needs the full baseline.
        // For initialized files an omitted optional field is an explicit reset.
        let settings = if let (Some(previous), Some(disk)) = (before, doc.settings.as_mut()) {
            disk.apply_edits(previous, self);
            &*disk
        } else {
            self
        };
        if !Self::valid_screenshot_dir(&settings.screenshot_dir) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "screenshot directory cannot be saved losslessly",
            ));
        }
        let unknown = doc
            .unknown
            .map_err(|reason| std::io::Error::new(std::io::ErrorKind::InvalidData, reason))?;
        let mut text = settings.to_conf_text();
        for (key, value) in unknown {
            text.push_str(key);
            text.push_str(" = ");
            text.push_str(value);
            text.push('\n');
        }
        // Canonical defaults and carried entries can push a readable file over the limit.
        if text.len() > MAX_SETTINGS_FILE_BYTES {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "settings.conf exceeds size limit",
            ));
        }
        Ok(text)
    }
}

/// The window size is written only as a finite pair, clamped to the accepted range.
fn saved_window_size(s: &Settings) -> Option<(f32, f32)> {
    let (w, h) = (s.window_width?, s.window_height?);
    (w.is_finite() && h.is_finite()).then(|| {
        (
            w.clamp(*WINDOW_WIDTH.start(), *WINDOW_WIDTH.end()),
            h.clamp(*WINDOW_HEIGHT.start(), *WINDOW_HEIGHT.end()),
        )
    })
}

/// The window origin is written only as a finite pair, clamped to the accepted range.
fn saved_window_pos(s: &Settings) -> Option<(f32, f32)> {
    let (x, y) = (s.window_x?, s.window_y?);
    (x.is_finite() && y.is_finite()).then(|| {
        (
            x.clamp(*WINDOW_POS.start(), *WINDOW_POS.end()),
            y.clamp(*WINDOW_POS.start(), *WINDOW_POS.end()),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::{
        AlwaysOnTopMode, AppLocale, AssOverride, AudioChannelsMode, AudioEqPreset,
        AudioPassthroughMode, AutoUpdateMode, BOOST_MAX_VOLUME, ConfEnum, DEFAULT_AUDIO_GAIN_DB,
        DEFAULT_AUDIO_MIX_DB, DEFAULT_MAX_VOLUME, DEFAULT_SECONDARY_SUB_GAP,
        DEFAULT_SECONDARY_SUB_POS, DEFAULT_SUB_BACK_OPACITY, DEFAULT_SUB_BORDER_SIZE,
        DEFAULT_SUB_POS, DEFAULT_SUB_SHADOW_OFFSET, DeinterlaceMode, DockStyle, FIELDS,
        FitWindowToVideoPreference, FullscreenClock, HoldSpeedBoostRate, Hwdec, MAX_AUDIO_GAIN_DB,
        MAX_AUDIO_MIX_DB, MAX_DIRECTORY_WIDTH, MAX_FONT_NAME_BYTES, MAX_SECONDARY_SUB_GAP,
        MAX_SUB_BACK_OPACITY, MAX_SUB_BORDER_SIZE, MAX_SUB_POS, MAX_SUB_SHADOW_OFFSET,
        MAX_VIDEO_EQ, MIN_AUDIO_GAIN_DB, MIN_AUDIO_MIX_DB, MIN_SECONDARY_SUB_GAP,
        MIN_SUB_BACK_OPACITY, MIN_SUB_BORDER_SIZE, MIN_SUB_POS, MIN_SUB_SHADOW_OFFSET, MouseAction,
        OnEof, OpenWindowSize, OsdAnchor, PhotoBackground, PhotoDefault, ScreenshotFormat,
        Settings, Side, SideButtonsMode, SidebarRowDensity, SlideshowInterval, SpeedStep, SubLang,
        TimelineVisibility, UiSize, VideoEqProfile, VideoWheel, WheelAction, WindowFrame,
        audio_swresample_opts, sanitize_font_name, sub_back_color_hex,
    };
    use crate::library::{SortBy, SortOrder};

    #[test]
    fn always_on_top_mode_roundtrips_and_maps_playback_targets() {
        assert!(!AlwaysOnTopMode::Never.should_pin(false));
        assert!(!AlwaysOnTopMode::Never.should_pin(true));
        assert!(AlwaysOnTopMode::Always.should_pin(false));
        assert!(AlwaysOnTopMode::Always.should_pin(true));
        assert!(!AlwaysOnTopMode::WhilePlaying.should_pin(false));
        assert!(AlwaysOnTopMode::WhilePlaying.should_pin(true));

        let dir = crate::test_util::TestDir::new("always-on-top-mode");
        let path = dir.join("settings.conf");
        for mode in AlwaysOnTopMode::ALL {
            let settings = Settings {
                always_on_top_mode: mode,
                ..Settings::default()
            };
            settings.save_to(&path).unwrap();
            let text = std::fs::read_to_string(&path).unwrap();
            let parsed = Settings::parse_conf_text(&text).unwrap();
            assert_eq!(parsed.always_on_top_mode, mode);
        }
    }

    #[test]
    fn timeline_visibility_roundtrips_and_rejects_unknown_values() {
        let dir = crate::test_util::TestDir::new("timeline-visibility");
        let path = dir.join("settings.conf");
        for visibility in [
            TimelineVisibility::Auto,
            TimelineVisibility::Always,
            TimelineVisibility::Never,
        ] {
            let settings = Settings {
                timeline_visibility: visibility,
                ..Settings::default()
            };
            settings.save_to(&path).unwrap();
            assert_eq!(Settings::load_from(&path).timeline_visibility, visibility);
        }
        assert_eq!(
            Settings::parse_conf_text("timeline_visibility = unsupported\n")
                .unwrap()
                .timeline_visibility,
            TimelineVisibility::Auto
        );
    }

    #[test]
    fn ui_size_roundtrip() {
        let dir = crate::test_util::TestDir::new("ui-size");
        let path = dir.join("settings.conf");
        for size in UiSize::ALL {
            assert_eq!(size.step(i32::MIN), UiSize::Small);
            assert_eq!(size.step(i32::MAX), UiSize::XLarge);
            assert_eq!(size.step(0), size);
            let s = Settings {
                ui_size: size,
                ..Settings::default()
            };
            s.save_to(&path).unwrap();
            assert_eq!(Settings::load_from(&path).ui_size, size);
        }
        assert_eq!(
            Settings::parse_conf_text("ui_size = invalid\n")
                .unwrap()
                .ui_size,
            UiSize::Standard
        );
    }

    #[test]
    fn settings_roundtrip_and_clamps_invalid_values() {
        let dir = crate::test_util::TestDir::new("settings");
        let file = dir.join("settings.conf");

        let custom = Settings {
            directory_side: Side::Right,
            directory_width: 360.,
            directory_width_auto: false,
            directory_open: false,
            sidebar_row_density: SidebarRowDensity::Compact,
            windowed_edge_hover_sidebar: true,
            remember_window_size: false,
            window_width: Some(1600.),
            window_height: Some(980.),
            window_x: Some(-1200.),
            window_y: Some(140.),
            window_maximized: true,
            window_fullscreen: false,
            volume: Some(180.),
            muted: true,
            speed: Some(1.5),
            speed_step: SpeedStep::Cents10,
            on_eof: OnEof::Next,
            seek_step: 10.,
            hwdec: Hwdec::Off,
            resume_playback: false,
            single_window: true,
            simultaneous_playback: true,
            sub_visible: false,
            sub_lang: SubLang::En,
            sub_scale: 1.25,
            sub_pos: 85,
            secondary_sub_pos: 25,
            secondary_sub_follow_primary: true,
            secondary_sub_gap: 17,
            sub_font: "Noto Sans CJK SC".into(),
            sub_border_size: 2.5,
            sub_shadow_offset: 1.5,
            sub_back_opacity: 45,
            sub_ass_override: AssOverride::Force,
            deinterlace: DeinterlaceMode::Yes,
            audio_channels: AudioChannelsMode::Surround51,
            audio_passthrough: AudioPassthroughMode::All,
            audio_normalize_downmix: true,
            audio_lfe_downmix: true,
            audio_center_mix_db: 3.5,
            audio_surround_mix_db: -2.5,
            audio_gain_db: 4.0,
            audio_eq_preset: AudioEqPreset::Cinema,
            video_eq_brightness: 12,
            video_eq_contrast: -8,
            video_eq_saturation: 25,
            video_eq_gamma: -4,
            video_wheel: VideoWheel::Seek,
            ctrl_wheel: WheelAction::Speed,
            shift_wheel: WheelAction::Volume,
            middle_click: MouseAction::ToggleMute,
            video_double_click: MouseAction::TogglePlayback,
            side_buttons: SideButtonsMode::SeekStep,
            single_click_pause: false,
            plugin_gestures: false,
            photo_double_click_actual: false,
            fullscreen_hide_ms: 3000,
            photo_default: PhotoDefault::Actual,
            sort_by: SortBy::Modified,
            sort_order: SortOrder::Desc,
            screenshot_subs: false,
            screenshot_format: ScreenshotFormat::Webp,
            screenshot_dir: dir.join("iris-shots").to_str().unwrap().to_owned(),
            screenshot_copy_clipboard: false,
            always_on_top_mode: AlwaysOnTopMode::Always,
            photo_filmstrip: false,
            photo_background: PhotoBackground::Checker,
            photo_keep_view: true,
            slideshow_interval: SlideshowInterval::Sec10,
            slideshow_shuffle: true,
            disabled_plugins: vec!["foo".into(), "bar".into()],
            plugin_developer_mode: true,
            active_preset: "cinema".into(),
            theme_id: "oled".into(),
            window_frame: WindowFrame::Frameless,
            dock_style: DockStyle::Floating,
            timeline_visibility: TimelineVisibility::Always,
            timeline_curve: false,
            dock_precision_controls: true,
            fit_window_to_video: FitWindowToVideoPreference::On,
            open_window_size: OpenWindowSize::Scale100,
            music_fit_window: false,
            osd_anchor: OsdAnchor::BottomCenter,
            fullscreen_clock: super::FullscreenClock::Seconds,
            audio_device: "coreaudio/BuiltInSpeakerDevice".into(),
            volume_boost: true,
            audio_pitch_correction: false,
            ui_size: UiSize::Large,
            ui_font: "Inter".into(),
            mono_font: "JetBrains Mono".into(),
            auto_update: AutoUpdateMode::NotifyOnly,
            locale: AppLocale::En,
            privacy_mode: true,
            telemetry_enabled: false,
            telemetry_errors: false,
            hold_right_speed_boost: true,
            hold_speed_boost_rate: HoldSpeedBoostRate::TwoPointFive,
        };
        custom.save_to(&file).unwrap();
        let loaded = Settings::load_from(&file);
        assert_eq!(loaded, custom);

        std::fs::write(
            &file,
            "directory_width = 9999\nfullscreen_hide_ms = 50\nsub_scale = NaN\nsub_pos = 250\n\
             sub_border_size = 20\nsub_shadow_offset = 99\nsub_back_opacity = 250\n\
             sub_font = PingFang\u{202E}SC\x07\nsub_ass_override = scale\n\
             deinterlace = no\naudio_channels = mono\naudio_passthrough = ac3_dts\n\
             audio_normalize_downmix = true\naudio_lfe_downmix = true\n\
             audio_center_mix_db = 99\naudio_surround_mix_db = -99\naudio_gain_db = NaN\n\
             audio_eq_preset = late_night\n\
             video_eq_brightness = 999\nvideo_eq_contrast = -999\nvideo_eq_saturation = 13\nvideo_eq_gamma = -7\n\
             screenshot_format = jpg\nvolume = 250\ntheme_id =   \naudio_device = \n\
             music_fit_window = false\n\
             locale = zh-hans\nui_size = xlarge\nunknown_key = ignored\n",
        )
        .unwrap();
        let clamped = Settings::load_from(&file);
        assert_eq!(clamped.directory_width, MAX_DIRECTORY_WIDTH);
        assert_eq!(clamped.fullscreen_hide_ms, 1000);
        assert_eq!(clamped.sub_scale, 1.0);
        assert_eq!(clamped.sub_pos, MAX_SUB_POS);
        assert_eq!(clamped.sub_border_size, MAX_SUB_BORDER_SIZE);
        assert_eq!(clamped.sub_shadow_offset, MAX_SUB_SHADOW_OFFSET);
        assert_eq!(clamped.sub_back_opacity, MAX_SUB_BACK_OPACITY);
        assert_eq!(clamped.sub_font, "PingFangSC");
        assert_eq!(clamped.sub_ass_override, AssOverride::Scale);
        assert_eq!(clamped.deinterlace, DeinterlaceMode::No);
        assert_eq!(clamped.audio_channels, AudioChannelsMode::Mono);
        assert_eq!(clamped.audio_passthrough, AudioPassthroughMode::Ac3Dts);
        assert!(clamped.audio_normalize_downmix);
        assert!(clamped.audio_lfe_downmix);
        assert_eq!(clamped.audio_center_mix_db, MAX_AUDIO_MIX_DB);
        assert_eq!(clamped.audio_surround_mix_db, MIN_AUDIO_MIX_DB);
        assert_eq!(clamped.audio_gain_db, DEFAULT_AUDIO_GAIN_DB);
        assert_eq!(clamped.audio_eq_preset, AudioEqPreset::LateNight);
        assert!(!clamped.music_fit_window);
        assert_eq!(clamped.video_eq_brightness, MAX_VIDEO_EQ);
        assert_eq!(clamped.video_eq_contrast, -MAX_VIDEO_EQ);
        assert_eq!(clamped.video_eq_saturation, 13);
        assert_eq!(clamped.video_eq_gamma, -7);
        assert_eq!(clamped.screenshot_format, ScreenshotFormat::Jpg);
        assert_eq!(clamped.volume, None);
        assert_eq!(clamped.theme_id, "graphite");
        assert_eq!(clamped.window_frame, WindowFrame::Standard);
        assert_eq!(clamped.dock_style, DockStyle::Standard);
        assert!(!clamped.dock_precision_controls);
        assert_eq!(clamped.fit_window_to_video, FitWindowToVideoPreference::Off);
        assert_eq!(clamped.osd_anchor, OsdAnchor::TopCenter);
        assert_eq!(clamped.audio_device, "auto");
        assert!(!clamped.volume_boost);
        assert!(clamped.audio_pitch_correction);
        assert_eq!(clamped.ui_size, UiSize::XLarge);
        assert_eq!(clamped.locale, AppLocale::ZhHans);
        clamped.save_to(&file).unwrap();
        let saved_text = std::fs::read_to_string(&file).unwrap();
        assert!(saved_text.contains("unknown_key = ignored\n"));

        std::fs::write(
            &file,
            "ui_size = invalid\nsub_pos = -5\nsub_border_size = -1\nsub_shadow_offset = NaN\nsub_back_opacity = -10\n",
        )
        .unwrap();
        let neg = Settings::load_from(&file);
        assert_eq!(neg.ui_size, UiSize::Standard);
        assert_eq!(neg.sub_pos, MIN_SUB_POS);
        assert_eq!(neg.sub_border_size, MIN_SUB_BORDER_SIZE);
        assert_eq!(neg.sub_shadow_offset, DEFAULT_SUB_SHADOW_OFFSET);
        assert_eq!(neg.sub_back_opacity, MIN_SUB_BACK_OPACITY);
        assert_eq!(Settings::default().sub_pos, DEFAULT_SUB_POS);
        assert_eq!(
            Settings::default().secondary_sub_pos,
            DEFAULT_SECONDARY_SUB_POS
        );
        assert_eq!(DEFAULT_SECONDARY_SUB_POS, 0);
        let positions =
            Settings::parse_conf_text("sub_pos = 85\nsecondary_sub_pos = 25\n").unwrap();
        assert_eq!((positions.sub_pos, positions.secondary_sub_pos), (85, 25));
        assert_eq!(
            Settings::parse_conf_text("secondary_sub_pos = 250\n")
                .unwrap()
                .secondary_sub_pos,
            MAX_SUB_POS
        );
        assert_eq!(
            Settings::parse_conf_text("secondary_sub_pos = -5\n")
                .unwrap()
                .secondary_sub_pos,
            MIN_SUB_POS
        );
        assert_eq!(DEFAULT_SECONDARY_SUB_GAP, 10);
        assert!(!Settings::default().secondary_sub_follow_primary);
        assert_eq!(
            Settings::default().secondary_sub_gap,
            DEFAULT_SECONDARY_SUB_GAP
        );
        let stacked = Settings::parse_conf_text(
            "secondary_sub_follow_primary = true\nsecondary_sub_gap = 999\n",
        )
        .unwrap();
        assert!(stacked.secondary_sub_follow_primary);
        assert_eq!(stacked.secondary_sub_gap, MAX_SECONDARY_SUB_GAP);
        assert_eq!(
            Settings::parse_conf_text("secondary_sub_gap = -5\n")
                .unwrap()
                .secondary_sub_gap,
            MIN_SECONDARY_SUB_GAP
        );
        assert_eq!(Settings::default().sub_border_size, DEFAULT_SUB_BORDER_SIZE);
        assert_eq!(
            Settings::default().sub_back_opacity,
            DEFAULT_SUB_BACK_OPACITY
        );
        assert_eq!(MIN_SUB_SHADOW_OFFSET, 0.0);
        assert_eq!(Settings::default().max_volume(), DEFAULT_MAX_VOLUME);
        assert_eq!(custom.max_volume(), BOOST_MAX_VOLUME);
        assert_eq!(BOOST_MAX_VOLUME, 200.0);
        assert_eq!(
            Settings::parse_conf_text("volume = 200\n").unwrap().volume,
            Some(200.0)
        );
        assert_eq!(
            Settings::parse_conf_text("volume = 201\n").unwrap().volume,
            None
        );

        // Verify serde snake_case serialization for preset-shared & sidebar enums.
        let json = serde_json::to_string(&(
            Side::Right,
            SidebarRowDensity::Comfortable,
            SidebarRowDensity::Compact,
            OnEof::Loop,
            Hwdec::AutoSafe,
            SubLang::ZhHant,
            VideoWheel::Volume,
            PhotoDefault::Actual,
            ScreenshotFormat::Webp,
        ))
        .unwrap();
        assert_eq!(
            json,
            r#"["right","comfortable","compact","loop","auto_safe","zh_hant","volume","actual","webp"]"#
        );
    }

    #[test]
    fn list_entries_cannot_create_new_ids_or_settings() {
        let dir = crate::test_util::TestDir::new("settings-list");
        let file = dir.join("settings.conf");
        let settings = Settings {
            disabled_plugins: vec![
                "good.id".into(),
                "one,two".into(),
                "bad\nvolume = 17".into(),
            ],
            ..Settings::default()
        };
        settings.save_to(&file).unwrap();
        let loaded = Settings::load_from(&file);
        assert_eq!(loaded.disabled_plugins, ["good.id"]);
        assert_eq!(loaded.volume, settings.volume);
        assert_eq!(loaded.always_on_top_mode, settings.always_on_top_mode);
    }

    #[test]
    fn window_edits_merge_plugin_ids_and_keep_cleared_options_and_layout_pairs() {
        let dir = crate::test_util::TestDir::new("settings-merge");
        let path = dir.join("settings.conf");
        let original = Settings {
            window_width: Some(1200.),
            window_height: Some(800.),
            window_x: Some(20.),
            window_y: Some(40.),
            speed: Some(1.25),
            volume: Some(51.),
            screenshot_dir: dir.display().to_string(),
            sub_font: "A".into(),
            disabled_plugins: vec!["one".into(), "two".into()],
            ..Settings::default()
        };
        let mut current = Settings {
            window_width: Some(900.),
            window_height: Some(600.),
            window_x: Some(1.),
            window_y: Some(2.),
            window_maximized: true,
            disabled_plugins: vec!["two".into(), "three".into(), "both".into()],
            ..Settings::default()
        };
        current.save_to(&path).unwrap();
        let local = Settings {
            window_width: Some(1100.),
            window_y: Some(100.),
            window_fullscreen: true,
            disabled_plugins: vec!["one".into(), "both".into(), "four".into()],
            ..original.clone()
        };
        local.write_to(&path, Some(&original)).unwrap();
        current.window_width = Some(1100.);
        current.window_height = Some(800.);
        current.window_x = Some(20.);
        current.window_y = Some(100.);
        current.window_maximized = false;
        current.window_fullscreen = true;
        current.disabled_plugins = vec!["three".into(), "both".into(), "four".into()];
        assert_eq!(Settings::load_from(&path), current);

        // A direct save is still a full replacement, including explicit local clears.
        original.save_to(&path).unwrap();
        assert_eq!(Settings::load_from(&path), original);
        Settings::default()
            .write_to(&path, Some(&original))
            .unwrap();
        assert_eq!(Settings::load_from(&path), Settings::default());
    }

    #[test]
    fn shared_data_outcomes_preserve_settings_resets_and_unknown_keys_across_retries() {
        let original = Settings {
            locale: AppLocale::ZhHans,
            speed: Some(1.25),
            volume: Some(42.),
            privacy_mode: true,
            always_on_top_mode: AlwaysOnTopMode::Always,
            ..Settings::default()
        };
        let expected = Settings {
            speed: None,
            locale: AppLocale::En,
            ..original.clone()
        };
        for reverse in [false, true] {
            let dir = crate::test_util::TestDir::new("settings-edit-retry");
            let path = dir.join("settings.conf");
            original.save_to(&path).unwrap();
            let a = Settings::load_from(&path);
            let b = Settings::load_from(&path);
            let mut reset = a.clone();
            reset.speed = None;
            let mut language = b.clone();
            language.locale = AppLocale::En;
            let mut edits = [(&a, &reset), (&b, &language)];
            if reverse {
                edits.reverse();
            }

            // A new key appears after both readers have opened their copies.
            let extra = "future.display = keep=both";
            let raw = std::fs::read_to_string(&path).unwrap();
            std::fs::write(&path, format!("{raw}{extra}\n")).unwrap();
            let check = |wanted: &Settings| {
                let saved = Settings::load_from_checked(&path);
                assert!(!saved.is_write_blocked());
                assert_eq!(&saved.settings, wanted);
                let raw = std::fs::read_to_string(&path).unwrap();
                assert_eq!(raw.lines().filter(|line| *line == extra).count(), 1);
            };

            let [(first, edit), (second, draft)] = edits;
            edit.write_to(&path, Some(first)).unwrap();
            check(edit);
            let valid = std::fs::read_to_string(&path).unwrap();
            let broken = format!("{valid}unfinished line\n");
            std::fs::write(&path, &broken).unwrap();
            assert!(Settings::load_from_checked(&path).is_write_blocked());
            let error = draft.write_to(&path, Some(second)).unwrap_err();
            assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
            assert_eq!(std::fs::read_to_string(&path).unwrap(), broken);

            std::fs::write(&path, valid).unwrap();
            draft.write_to(&path, Some(second)).unwrap();
            check(&expected);
            let restarted = Settings::load_from(&path);
            let mut next = restarted.clone();
            next.volume = None;
            next.write_to(&path, Some(&restarted)).unwrap();
            check(&Settings {
                volume: None,
                ..expected.clone()
            });
        }
    }

    #[test]
    fn saved_file_uses_canonical_format() {
        let dir = crate::test_util::TestDir::new("settings-format");
        let file = dir.join("settings.conf");
        Settings {
            window_width: Some(1280.4),
            window_height: Some(800.),
            volume: Some(55.),
            speed: Some(1.25),
            seek_step: 2.5,
            disabled_plugins: vec!["a".into(), "b".into()],
            ..Settings::default()
        }
        .save_to(&file)
        .unwrap();
        let text = std::fs::read_to_string(&file).unwrap();
        assert_eq!(
            text,
            "directory_side = left\ndirectory_width = 288\ndirectory_width_auto = true\n\
             directory_open = false\nsidebar_row_density = comfortable\n\
             windowed_edge_hover_sidebar = false\n\
             remember_window_size = true\nwindow_width = 1280\nwindow_height = 800\n\
             window_maximized = false\nwindow_fullscreen = false\nvolume = 55\nmuted = false\n\
             speed = 1.25\nspeed_step = 0.01\non_eof = pause\nseek_step = 2.5\n\
             hwdec = auto-safe\nresume_playback = true\nsingle_window = false\nsimultaneous_playback = false\nsub_visible = true\nsub_lang = zh-hans\nsub_scale = 1.00\n\
             sub_pos = 100\nsecondary_sub_pos = 0\nsecondary_sub_follow_primary = false\nsecondary_sub_gap = 10\nsub_border_size = 3.00\nsub_shadow_offset = 0.00\nsub_back_opacity = 0\n\
             sub_ass_override = no\ndeinterlace = auto\naudio_channels = stereo\n\
             audio_passthrough = off\naudio_normalize_downmix = false\naudio_lfe_downmix = false\n\
             audio_center_mix_db = 0.0\naudio_surround_mix_db = 0.0\naudio_gain_db = 0.0\n\
             audio_eq_preset = flat\n\
             video_eq_brightness = 0\nvideo_eq_contrast = 0\nvideo_eq_saturation = 0\nvideo_eq_gamma = 0\n\
             video_wheel = volume\nctrl_wheel = zoom\nshift_wheel = seek\n\
             middle_click = toggle_fullscreen\nvideo_double_click = toggle_fullscreen\n\
             side_buttons = media_prev_next\nsingle_click_pause = true\nplugin_gestures = true\nphoto_double_click_actual = true\n\
             fullscreen_hide_ms = 2000\nphoto_default = fit\nsort_by = name\nsort_order = asc\n\
             screenshot_subs = true\nscreenshot_format = png\nscreenshot_copy_clipboard = true\nalways_on_top_mode = never\nphoto_filmstrip = true\n\
             photo_background = dark\nphoto_keep_view = false\nslideshow_interval = 5s\nslideshow_shuffle = false\n\
             disabled_plugins = a,b\nplugin_developer_mode = false\nactive_preset = default\ntheme_id = graphite\nwindow_frame = standard\ndock_style = standard\ntimeline_visibility = auto\ntimeline_curve = true\ndock_precision_controls = false\nfit_window_to_video = off\nopen_window_size = default\nmusic_fit_window = false\nosd_anchor = top_center\nfullscreen_clock = off\n\
             audio_device = auto\nvolume_boost = false\naudio_pitch_correction = true\n\
             ui_size = standard\nauto_update = auto\nlocale = system\nprivacy_mode = false\n\
             telemetry_enabled = true\ntelemetry_errors = true\n\
             hold_right_speed_boost = false\nhold_speed_boost_rate = 3x\n"
        );
    }

    #[test]
    fn malformed_telemetry_preferences_block_late_overwrites() {
        let dir = crate::test_util::TestDir::new("telemetry-preferences");
        let path = dir.join("settings.conf");
        let before_edit = Settings::load_from(&path);
        for key in ["telemetry_enabled", "telemetry_errors"] {
            let invalid = format!("privacy_mode = true\n{key} = malformed\n");
            std::fs::write(&path, &invalid).unwrap();
            let read = Settings::load_from_checked(&path);
            assert!(read.is_write_blocked() && read.settings.privacy_mode);
            assert!(before_edit.save_to(&path).is_err());
            assert_eq!(std::fs::read_to_string(&path).unwrap(), invalid);
        }
    }

    #[test]
    fn field_table_covers_every_settings_field() {
        // `{:#?}` prints one `name: value` line per struct field at four-space indent.
        let debug = format!("{:#?}", Settings::default());
        let struct_fields: Vec<&str> = debug
            .lines()
            .filter_map(|line| line.strip_prefix("    "))
            .filter(|line| !line.starts_with(' '))
            .filter_map(|line| line.split_once(':').map(|(name, _)| name))
            .collect();
        let keys: Vec<&str> = FIELDS.iter().map(|f| f.key).collect();
        assert_eq!(
            keys, struct_fields,
            "settings.conf keys must follow struct order"
        );
    }

    #[test]
    fn conf_enum_names_cover_every_variant() {
        macro_rules! names {
            ($ty:ident $(::$all:ident)?: $($variant:ident = $token:literal),+ $(,)?) => {{
                let variants = [$($ty::$variant),+];
                $(assert_eq!(variants.as_slice(), $ty::$all);)?
                for variant in variants {
                    let expected = match variant {
                        $($ty::$variant => $token,)+
                    };
                    assert_eq!(variant.conf_name(), expected);
                    assert_eq!($ty::from_conf(expected), Some(variant));
                }
            }};
        }

        names!(UiSize::ALL:
            Small = "small", Standard = "standard", Large = "large", XLarge = "xlarge",
        );
        names!(Side: Left = "left", Right = "right");
        names!(SidebarRowDensity: Compact = "compact", Comfortable = "comfortable");
        names!(OnEof::ALL:
            Pause = "pause", Next = "next", RepeatAll = "repeat_all", Loop = "loop",
            Shuffle = "shuffle",
        );
        names!(Hwdec: AutoSafe = "auto-safe", Off = "no");
        names!(SubLang: ZhHans = "zh-hans", ZhHant = "zh-hant", En = "en", Auto = "auto");
        names!(VideoWheel: Volume = "volume", Seek = "seek", Speed = "speed", None = "none");
        names!(WheelAction:
            Zoom = "zoom", Volume = "volume", Seek = "seek", Speed = "speed", None = "none",
        );
        names!(MouseAction:
            None = "none", TogglePlayback = "toggle_playback",
            ToggleFullscreen = "toggle_fullscreen", ToggleMute = "toggle_mute",
            ToggleAlwaysOnTop = "toggle_always_on_top", OpenPalette = "open_palette",
            OpenFile = "open_file",
        );
        names!(SideButtonsMode:
            MediaPrevNext = "media_prev_next", SeekStep = "seek_step", VolumeStep = "volume_step",
            None = "none",
        );
        names!(PhotoDefault: Fit = "fit", Actual = "actual");
        names!(PhotoBackground::ALL: Dark = "dark", Light = "light", Checker = "checker");
        names!(SlideshowInterval::ALL: Sec3 = "3s", Sec5 = "5s", Sec10 = "10s");
        names!(ScreenshotFormat: Png = "png", Jpg = "jpg", Webp = "webp");
        names!(SortBy:
            Name = "name", Modified = "modified", Size = "size", DateTaken = "date_taken",
        );
        names!(SortOrder: Asc = "asc", Desc = "desc");
        names!(WindowFrame: Standard = "standard", Frameless = "frameless");
        names!(DockStyle: Standard = "standard", Floating = "floating");
        names!(FullscreenClock: Off = "off", Minutes = "minutes", Seconds = "seconds");
        names!(TimelineVisibility: Auto = "auto", Always = "always", Never = "never");
        names!(FitWindowToVideoPreference: On = "on", Off = "off");
        names!(OpenWindowSize::ALL:
            Default = "default", Scale50 = "50%", Scale100 = "100%", Scale150 = "150%",
            Scale200 = "200%", Fullscreen = "fullscreen",
        );
        names!(OsdAnchor:
            TopCenter = "top_center", TopLeft = "top_left", TopRight = "top_right",
            BottomCenter = "bottom_center",
        );
        names!(AutoUpdateMode: AutoDownload = "auto", NotifyOnly = "notify", Off = "off");
        names!(AlwaysOnTopMode::ALL:
            Never = "never", Always = "always", WhilePlaying = "while_playing",
        );
        names!(AssOverride: No = "no", Scale = "scale", Force = "force", Strip = "strip");
        names!(DeinterlaceMode: Auto = "auto", Yes = "yes", No = "no");
        names!(AudioChannelsMode::ALL:
            AutoSafe = "auto-safe", Stereo = "stereo", Mono = "mono", Surround51 = "5.1",
            Surround71 = "7.1",
        );
        names!(AudioPassthroughMode::ALL: Off = "off", Ac3Dts = "ac3_dts", All = "all");
        names!(AudioEqPreset::ALL:
            Flat = "flat", Voice = "voice", BassBoost = "bass_boost", Cinema = "cinema",
            LateNight = "late_night",
        );
        names!(AppLocale::ALL: System = "system", ZhHans = "zh-hans", En = "en");
        names!(SpeedStep::ALL: Cents1 = "0.01", Cents5 = "0.05", Cents10 = "0.1", Cents25 = "0.25");
        names!(HoldSpeedBoostRate::ALL: Two = "2x", TwoPointFive = "2.5x", Three = "3x");
    }

    #[test]
    fn setting_choices_keep_their_behavior_and_backend_values() {
        assert_eq!(SidebarRowDensity::default(), SidebarRowDensity::Comfortable);
        assert_eq!(SidebarRowDensity::Comfortable.conf_name(), "comfortable");
        assert_eq!(SidebarRowDensity::Compact.conf_name(), "compact");
        assert_eq!(SidebarRowDensity::from_conf("standard"), None);
        assert_eq!(SidebarRowDensity::Compact.row_height_multiplier(), 1.0);
        assert_eq!(SidebarRowDensity::Comfortable.row_height_multiplier(), 2.0);
        assert!(!SidebarRowDensity::Compact.is_comfortable());
        assert!(SidebarRowDensity::Comfortable.is_comfortable());
        assert_eq!(
            SidebarRowDensity::Comfortable.toggle(),
            SidebarRowDensity::Compact
        );
        assert_eq!(
            SidebarRowDensity::Compact.toggle(),
            SidebarRowDensity::Comfortable
        );
        let unknown_eof = Settings::parse_conf_text("on_eof = unknown_mode\n").unwrap();
        assert_eq!(unknown_eof.on_eof, OnEof::Pause);
        assert_eq!(PhotoBackground::from_conf("sepia"), None);
        assert_eq!(SlideshowInterval::from_conf("15s"), None);
        assert_eq!(AudioChannelsMode::Surround51.conf_name(), "5.1");
        assert_eq!(AudioChannelsMode::Surround71.conf_name(), "7.1");
        assert_eq!(AudioChannelsMode::Surround51.mpv_value(), "5.1");
        assert_eq!(AudioChannelsMode::Surround71.mpv_value(), "7.1");
        assert_eq!(AudioPassthroughMode::Off.mpv_spdif(), "");
        assert_eq!(AudioPassthroughMode::Ac3Dts.mpv_spdif(), "ac3,dts");
        assert_eq!(
            AudioPassthroughMode::All.mpv_spdif(),
            "ac3,eac3,dts,dts-hd,truehd"
        );
        assert_eq!(AudioPassthroughMode::from_conf("spdif"), None);
        assert_eq!(audio_swresample_opts(0.0, 0.0, false), "");
        assert_eq!(audio_swresample_opts(f64::NAN, f64::INFINITY, false), "");
        assert_eq!(
            audio_swresample_opts(0.0, 0.0, true),
            "lfe_mix_level=0.7071"
        );
        let swr = audio_swresample_opts(6.0, -6.0, true);
        assert!(swr.contains("center_mix_level=1.4109"), "{swr}");
        assert!(swr.contains("surround_mix_level=0.3544"), "{swr}");
        assert!(swr.contains("lfe_mix_level=0.7071"), "{swr}");
        assert_eq!(DEFAULT_AUDIO_MIX_DB, 0.0);
        assert_eq!(MIN_AUDIO_GAIN_DB, -12.0);
        assert_eq!(MAX_AUDIO_GAIN_DB, 12.0);
        assert_eq!(SpeedStep::default(), SpeedStep::Cents1);
        assert_eq!(SpeedStep::Cents10.cents(), 10);
        assert_eq!(SpeedStep::from_conf("0.5"), None);
        assert_eq!(HoldSpeedBoostRate::default(), HoldSpeedBoostRate::Three);
        assert_eq!(HoldSpeedBoostRate::Two.multiplier(), 2.0);
        assert_eq!(HoldSpeedBoostRate::TwoPointFive.multiplier(), 2.5);
        assert_eq!(HoldSpeedBoostRate::Three.multiplier(), 3.0);
        assert_eq!(HoldSpeedBoostRate::from_conf("4x"), None);
        assert_eq!(OpenWindowSize::default(), OpenWindowSize::Default);
        assert_eq!(OpenWindowSize::Default.pixel_scale(), None);
        assert_eq!(OpenWindowSize::Scale50.pixel_scale(), Some(0.5));
        assert_eq!(OpenWindowSize::Scale100.pixel_scale(), Some(1.0));
        assert_eq!(OpenWindowSize::Scale150.pixel_scale(), Some(1.5));
        assert_eq!(OpenWindowSize::Scale200.pixel_scale(), Some(2.0));
        assert_eq!(OpenWindowSize::Fullscreen.pixel_scale(), None);
        assert_eq!(OpenWindowSize::from_conf("75%"), None);
        assert_eq!(FitWindowToVideoPreference::from_conf("auto"), None);
        assert_eq!(DockStyle::from_conf("dual_row"), None);
        assert_eq!(WindowFrame::Frameless.conf_name(), "frameless");
        assert_eq!(WindowFrame::from_conf("unknown_frame"), None);
        assert_eq!(AppLocale::System.conf_name(), "system");
        assert_eq!(AppLocale::ZhHans.conf_name(), "zh-hans");
        assert_eq!(AppLocale::En.conf_name(), "en");
        assert_eq!(AppLocale::from_conf("auto"), None);
        assert_eq!(Hwdec::Off.mpv_value(), "no");
        assert_eq!(Hwdec::AutoSafe.mpv_value(), "auto-safe");
        assert_eq!(AssOverride::Force.mpv_value(), "force");
        assert_eq!(DeinterlaceMode::Auto.mpv_value(), "auto");
        assert_eq!(AudioChannelsMode::AutoSafe.mpv_value(), "auto-safe");
        assert_eq!(AutoUpdateMode::NotifyOnly.conf_name(), "notify");
        assert_eq!(Hwdec::from_conf("off"), None);
        assert_eq!(AutoUpdateMode::from_conf("disabled"), None);
        assert_eq!(ScreenshotFormat::from_conf("jpeg"), None);
        assert_eq!(ScreenshotFormat::Png.extension(), "png");
        assert_eq!(ScreenshotFormat::Jpg.extension(), "jpg");
        assert_eq!(ScreenshotFormat::Webp.extension(), "webp");
    }

    #[test]
    fn save_preserves_last_unknown_value_at_entry_and_byte_limits() {
        let dir = crate::test_util::TestDir::new("settings-preserve-limits");
        let file = dir.join("settings.conf");
        // A file arriving after startup must still be preserved on the next save.
        let mut settings = Settings::load_from(&file);
        settings.privacy_mode = true;
        let key = "k".repeat(128);
        let value = format!("{}x", "界".repeat(1365));
        assert_eq!(value.len(), 4096);
        let mut raw = format!("{key} = before\nempty =\n");
        for i in 2..256 {
            raw.push_str(&format!("future_{i} = keep={i}\n"));
        }
        let expected = raw
            .replace("before", &value)
            .replace("empty =\n", "empty = \n");
        raw.push_str(&format!("{key} = {value}\n"));
        std::fs::write(&file, raw).unwrap();
        assert!(!Settings::load_from_checked(&file).is_write_blocked());
        settings.save_to(&file).unwrap();
        let saved = std::fs::read_to_string(&file).unwrap();
        assert_eq!(saved, settings.to_conf_text() + &expected);
        let loaded = Settings::load_from_checked(&file);
        assert!(!loaded.is_write_blocked());
        assert!(loaded.settings.privacy_mode);
        loaded.settings.save_to(&file).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), saved);
    }

    #[test]
    fn incompatible_settings_keep_known_preferences_and_refuse_even_late_overwrites() {
        let dir = crate::test_util::TestDir::new("settings-refuse-lossy-save");
        let file = dir.join("settings.conf");
        std::fs::write(&file, "volume = 90\n").unwrap();
        let earlier = Settings::load_from_checked(&file);
        assert!(!earlier.is_write_blocked());

        let too_many = (0..257)
            .map(|i| format!("future_{i} = ok\n"))
            .collect::<String>();
        for extra in [
            too_many,
            format!("secret_key = {}xx\n", "界".repeat(1365)),
            format!("{} = secret_value\n", "k".repeat(129)),
            "bad key = secret_value\n".into(),
            "secret_key = secret_value\0tail\n".into(),
            "secret_key = a\tb\n".into(),
            "ui_size = huge\n".into(),
        ] {
            let original =
                format!("# keep verbatim\r\nprivacy_mode = true\r\nvolume = 42\n{extra}");
            std::fs::write(&file, &original).unwrap();
            let loaded = Settings::load_from_checked(&file);
            assert!(loaded.is_write_blocked());
            assert!(loaded.settings.privacy_mode);
            assert_eq!(loaded.settings.volume, Some(42.));
            assert_eq!(loaded.settings.ui_size, UiSize::Standard);
            assert!(!loaded.error.unwrap().contains("secret"));
            for settings in [&earlier.settings, &loaded.settings] {
                let error = settings.save_to(&file).unwrap_err();
                assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
                assert!(!error.to_string().contains("secret"));
                assert_eq!(std::fs::read(&file).unwrap(), original.as_bytes());
            }
        }

        for broken in [
            b"missing separator\n".as_slice(),
            b"= empty key\n",
            b"k = \xff\n",
        ] {
            std::fs::write(&file, broken).unwrap();
            let error = earlier.settings.save_to(&file).unwrap_err();
            assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
            assert_eq!(std::fs::read(&file).unwrap(), broken);
        }
    }

    #[test]
    fn corrupt_settings_file_blocks_writes_instead_of_overwriting() {
        let dir = crate::test_util::TestDir::new("settings-corrupt");
        let file = dir.join("settings.conf");
        let corrupt = "volume = 50\nnot_a_valid_key_value_line\n";
        std::fs::write(&file, corrupt).unwrap();

        let loaded = Settings::load_from_checked(&file);
        assert!(loaded.is_write_blocked());
        assert!(loaded.error.is_some());
        assert_eq!(loaded.settings, Settings::default());

        let mut modified = loaded.settings;
        modified.volume = Some(80.0);
        let err = modified.save_to(&file).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), corrupt);

        for broken in [
            b"missing separator\n".as_slice(),
            b"= empty key\n",
            b"k = \xff\n",
        ] {
            std::fs::write(&file, broken).unwrap();
            let err = modified.save_to(&file).unwrap_err();
            assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
            assert_eq!(std::fs::read(&file).unwrap(), broken);
        }
    }

    #[test]
    fn oversized_settings_file_blocks_reads_and_preserves_bytes() {
        let dir = crate::test_util::TestDir::new("settings-oversized");
        let file = dir.join("settings.conf");
        let oversized = vec![b'x'; super::parse::MAX_SETTINGS_FILE_BYTES + 1];
        std::fs::write(&file, &oversized).unwrap();

        let loaded = Settings::load_from_checked(&file);
        assert!(loaded.is_write_blocked());
        assert_eq!(loaded.settings, Settings::default());
        assert_eq!(std::fs::read(&file).unwrap(), oversized);

        let error = loaded.settings.save_to(&file).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
        assert_eq!(std::fs::read(&file).unwrap(), oversized);
        let comments = "#".repeat(oversized.len());
        let error = loaded
            .settings
            .to_conf_text_preserving(&comments)
            .unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
    }

    #[test]
    fn save_limits_the_final_file_including_defaults_and_unknown_entries() {
        let dir = crate::test_util::TestDir::new("settings-save-limit");
        let path = dir.join("settings.conf");
        let limit = super::MAX_SETTINGS_FILE_BYTES;
        let future = "future = 界\n";
        std::fs::write(&path, future).unwrap();
        let mut settings = Settings::default();
        let padding = limit - settings.to_conf_text().len() - future.len();
        settings.theme_id.push_str(&"a".repeat(padding));
        settings.save_to(&path).unwrap();
        let exact = std::fs::read_to_string(&path).unwrap();
        assert_eq!(exact.len(), limit);
        assert!(exact.ends_with(future));
        assert_eq!(Settings::load_from(&path), settings);

        settings.theme_id.push('a');
        assert!(settings.to_conf_text_preserving("").is_ok());
        let error = settings.save_to(&path).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), exact);

        let original = format!("theme_id = {}\n", "a".repeat(limit - "theme_id = \n".len()));
        std::fs::write(&path, &original).unwrap();
        let loaded = Settings::load_from_checked(&path);
        assert!(!loaded.is_write_blocked());
        assert!(loaded.settings.save_to(&path).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
    }

    #[test]
    fn font_names_share_cleanup_and_keep_distinct_disk_overflow_rules() {
        let clean = format!("{} 字", "A".repeat(MAX_FONT_NAME_BYTES - 4));
        let raw = format!("\u{FEFF}\t \u{202E}{clean}\0\u{2066}  ");
        let input = format!("ui_font = {raw}\nmono_font = {raw}\nsub_font = {raw}\n");
        let read = Settings::parse_conf_text(&input).unwrap();
        assert_eq!(read.ui_font, clean);
        assert_eq!(read.mono_font, clean);
        assert_eq!(read.sub_font, clean);
        let saved = |name: String| {
            Settings {
                ui_font: name.clone(),
                mono_font: name.clone(),
                sub_font: name,
                ..Settings::default()
            }
            .to_conf_text()
        };
        assert_eq!(saved(raw), read.to_conf_text());

        // A repeated, oversized value must leave the earlier valid family intact.
        let long = "思".repeat(43);
        let read = Settings::parse_conf_text(&format!(
            "{input}ui_font = {long}\nmono_font = {long}\nsub_font = {long}\n"
        ))
        .unwrap();
        assert_eq!(read.ui_font, clean);
        assert_eq!(read.mono_font, clean);
        assert_eq!(read.sub_font, "思".repeat(42));
        let saved = saved(long);
        assert!(!saved.contains("ui_font =") && !saved.contains("mono_font ="));
        assert!(saved.contains(&format!("sub_font = {}\n", read.sub_font)));
        assert_eq!(
            sanitize_font_name("  \u{FEFF}Arial\u{202E}\n\r\t\0 Bold\u{2066}  "),
            "Arial Bold"
        );
    }

    #[test]
    fn sub_back_color_audio_eq_and_video_eq_profiles_enforce_invariants() {
        // Deterministic #AARRGGBB mapping.
        assert_eq!(sub_back_color_hex(0), "#00000000");
        assert_eq!(sub_back_color_hex(50), "#80000000");
        assert_eq!(sub_back_color_hex(100), "#FF000000");
        assert_eq!(sub_back_color_hex(255), "#FF000000");

        // Static lavfi filter graphs for AudioEqPreset.
        assert_eq!(AudioEqPreset::Flat.mpv_af(), "");
        for preset in [
            AudioEqPreset::Voice,
            AudioEqPreset::BassBoost,
            AudioEqPreset::Cinema,
            AudioEqPreset::LateNight,
        ] {
            let af = preset.mpv_af();
            assert!(af.starts_with("lavfi=[") && af.ends_with(']'));
        }

        // All VideoEqProfile values stay within -100..=100 and roundtrip uniquely via from_eq_values.
        for profile in VideoEqProfile::ALL {
            let (b, c, s, g) = profile.eq_values();
            for v in [b, c, s, g] {
                assert!((-100..=100).contains(&v));
            }
            assert_eq!(VideoEqProfile::from_eq_values(b, c, s, g), Some(profile));
        }
        assert_eq!(VideoEqProfile::from_eq_values(13, -7, 4, 1), None);
    }

    #[test]
    fn window_position_and_mode_roundtrip_clamp_and_omit_incomplete_pairs() {
        let dir = crate::test_util::TestDir::new("settings-window-pos");
        let file = dir.join("settings.conf");

        // Negative multi-monitor coordinates and fullscreen/maximized flags roundtrip cleanly.
        let multi = Settings {
            window_width: Some(1440.),
            window_height: Some(900.),
            window_x: Some(-1920.),
            window_y: Some(-120.),
            window_maximized: false,
            window_fullscreen: true,
            ..Settings::default()
        };
        multi.save_to(&file).unwrap();
        let saved = std::fs::read_to_string(&file).unwrap();
        assert!(saved.contains("window_x = -1920\n"));
        assert!(saved.contains("window_y = -120\n"));
        assert!(saved.contains("window_maximized = false\n"));
        assert!(saved.contains("window_fullscreen = true\n"));
        assert_eq!(Settings::load_from(&file), multi);

        // Out-of-range coordinates clamp on save.
        let extreme = Settings {
            window_x: Some(-99_999.),
            window_y: Some(50_000.),
            ..Settings::default()
        };
        extreme.save_to(&file).unwrap();
        let loaded_extreme = Settings::load_from(&file);
        assert_eq!(loaded_extreme.window_x, Some(-16384.));
        assert_eq!(loaded_extreme.window_y, Some(16384.));

        // Single-coordinate or non-finite pairs are omitted on save.
        for incomplete in [
            Settings {
                window_x: Some(100.),
                window_y: None,
                ..Settings::default()
            },
            Settings {
                window_x: None,
                window_y: Some(200.),
                ..Settings::default()
            },
            Settings {
                window_x: Some(f32::NAN),
                window_y: Some(100.),
                ..Settings::default()
            },
            Settings {
                window_x: Some(100.),
                window_y: Some(f32::INFINITY),
                ..Settings::default()
            },
        ] {
            incomplete.save_to(&file).unwrap();
            let text = std::fs::read_to_string(&file).unwrap();
            assert!(!text.contains("window_x ="));
            assert!(!text.contains("window_y ="));
            let loaded = Settings::load_from(&file);
            assert_eq!(loaded.window_x, None);
            assert_eq!(loaded.window_y, None);
        }

        // Out-of-range or non-finite values on disk are rejected to None on load.
        std::fs::write(
            &file,
            "window_x = -20000\nwindow_y = NaN\nwindow_maximized = true\nwindow_fullscreen = false\n",
        )
        .unwrap();
        let bad = Settings::load_from(&file);
        assert_eq!(bad.window_x, None);
        assert_eq!(bad.window_y, None);
        assert!(bad.window_maximized);
        assert!(!bad.window_fullscreen);
    }

    #[test]
    fn stereo_is_the_default_but_explicit_device_negotiation_is_preserved() {
        assert_eq!(
            Settings::parse_conf_text("").unwrap().audio_channels,
            AudioChannelsMode::Stereo
        );
        assert_eq!(
            Settings::parse_conf_text("audio_channels = auto-safe")
                .unwrap()
                .audio_channels,
            AudioChannelsMode::AutoSafe
        );
    }

    #[test]
    fn privacy_mode_roundtrip_defaults_and_invalid_values() {
        let dir = crate::test_util::TestDir::new("settings-privacy-mode");
        let file = dir.join("settings.conf");

        // Default is `false`.
        assert!(!Settings::default().privacy_mode);

        // Save with `privacy_mode = true`.
        let enabled = Settings {
            privacy_mode: true,
            ..Settings::default()
        };
        enabled.save_to(&file).unwrap();
        let saved_text = std::fs::read_to_string(&file).unwrap();
        assert!(saved_text.contains("privacy_mode = true\n"));
        let checked = Settings::load_from_checked(&file);
        assert!(!checked.is_write_blocked());
        assert!(checked.settings.privacy_mode);

        // A damaged privacy preference must not allow uploads or be overwritten.
        std::fs::write(&file, "privacy_mode = maybe\n").unwrap();
        let invalid = Settings::load_from_checked(&file);
        assert!(invalid.is_write_blocked());
        assert!(invalid.settings.save_to(&file).is_err());
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            "privacy_mode = maybe\n"
        );

        // Explicit `false` roundtrip.
        std::fs::remove_file(&file).unwrap();
        let disabled = Settings {
            privacy_mode: false,
            ..Settings::default()
        };
        disabled.save_to(&file).unwrap();
        let disabled_text = std::fs::read_to_string(&file).unwrap();
        assert!(disabled_text.contains("privacy_mode = false\n"));
        assert!(!Settings::load_from(&file).privacy_mode);
    }

    #[test]
    fn mouse_action_open_file_roundtrips_for_double_click_and_middle_click() {
        let dir = crate::test_util::TestDir::new("settings-mouse-open-file");
        let file = dir.join("settings.conf");
        let settings = Settings {
            video_double_click: MouseAction::OpenFile,
            middle_click: MouseAction::OpenFile,
            ..Settings::default()
        };
        settings.save_to(&file).unwrap();
        let saved = std::fs::read_to_string(&file).unwrap();
        assert!(saved.contains("video_double_click = open_file\n"));
        assert!(saved.contains("middle_click = open_file\n"));

        let checked = Settings::load_from_checked(&file);
        assert!(!checked.is_write_blocked());
        assert!(checked.error.is_none());
        assert_eq!(checked.settings.video_double_click, MouseAction::OpenFile);
        assert_eq!(checked.settings.middle_click, MouseAction::OpenFile);
        assert_eq!(
            serde_json::to_string(&MouseAction::OpenFile).unwrap(),
            r#""open_file""#
        );
    }

    #[test]
    fn pending_profile_restore_arms_restore_conflict_on_settings_load() {
        let dir = crate::test_util::TestDir::new("settings-restore-pending");
        let file = dir.join("settings.conf");
        Settings {
            volume: Some(66.0),
            ..Settings::default()
        }
        .save_to(&file)
        .unwrap();
        std::fs::write(crate::profile_restore::journal_path(&file), b"{}").unwrap();

        let loaded = Settings::load_from_checked(&file);
        assert!(loaded.is_write_blocked());
        assert_eq!(loaded.write_block(), super::WriteBlock::RestoreConflict);
        assert_eq!(loaded.settings, Settings::default());
        assert_eq!(
            loaded.settings.save_to(&file).unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
    }

    #[test]
    fn windowed_edge_hover_sidebar_roundtrips_and_rejects_invalid_values() {
        let dir = crate::test_util::TestDir::new("settings-windowed-edge-hover");
        let file = dir.join("settings.conf");

        assert!(!Settings::default().windowed_edge_hover_sidebar);

        let enabled = Settings {
            windowed_edge_hover_sidebar: true,
            ..Settings::default()
        };
        enabled.save_to(&file).unwrap();
        let saved = std::fs::read_to_string(&file).unwrap();
        assert!(saved.contains("windowed_edge_hover_sidebar = true\n"));
        let checked = Settings::load_from_checked(&file);
        assert!(!checked.is_write_blocked());
        assert!(checked.settings.windowed_edge_hover_sidebar);

        std::fs::write(&file, "windowed_edge_hover_sidebar = sometimes\n").unwrap();
        let invalid = Settings::load_from_checked(&file);
        assert!(!invalid.is_write_blocked());
        assert!(!invalid.settings.windowed_edge_hover_sidebar);

        let disabled = Settings {
            windowed_edge_hover_sidebar: false,
            ..Settings::default()
        };
        disabled.save_to(&file).unwrap();
        let disabled_text = std::fs::read_to_string(&file).unwrap();
        assert!(disabled_text.contains("windowed_edge_hover_sidebar = false\n"));
        assert!(!Settings::load_from(&file).windowed_edge_hover_sidebar);
    }

    #[test]
    fn hold_speed_boost_settings_roundtrip_and_reject_invalid_values() {
        let dir = crate::test_util::TestDir::new("settings-hold-speed-boost");
        let file = dir.join("settings.conf");

        let defaults = Settings::default();
        assert!(!defaults.hold_right_speed_boost);
        assert_eq!(defaults.hold_speed_boost_rate, HoldSpeedBoostRate::Three);

        for (enabled, rate, expected_rate) in [
            (false, HoldSpeedBoostRate::Two, "2x"),
            (true, HoldSpeedBoostRate::TwoPointFive, "2.5x"),
            (true, HoldSpeedBoostRate::Three, "3x"),
        ] {
            let s = Settings {
                hold_right_speed_boost: enabled,
                hold_speed_boost_rate: rate,
                ..Settings::default()
            };
            s.save_to(&file).unwrap();
            let raw = std::fs::read_to_string(&file).unwrap();
            assert!(raw.contains(&format!("hold_right_speed_boost = {enabled}\n")));
            assert!(raw.contains(&format!("hold_speed_boost_rate = {expected_rate}\n")));
            let loaded = Settings::load_from_checked(&file);
            assert!(!loaded.is_write_blocked());
            assert_eq!(loaded.settings.hold_right_speed_boost, enabled);
            assert_eq!(loaded.settings.hold_speed_boost_rate, rate);
        }

        // Invalid tokens fall back cleanly to defaults without blocking writes.
        std::fs::write(
            &file,
            "hold_right_speed_boost = maybe\nhold_speed_boost_rate = 5x\n",
        )
        .unwrap();
        let invalid = Settings::load_from_checked(&file);
        assert!(!invalid.is_write_blocked());
        assert!(!invalid.settings.hold_right_speed_boost);
        assert_eq!(
            invalid.settings.hold_speed_boost_rate,
            HoldSpeedBoostRate::Three
        );
    }

    #[test]
    fn simultaneous_playback_roundtrips_with_false_default_and_rejects_invalid_values() {
        let dir = crate::test_util::TestDir::new("settings-simultaneous-playback");
        let file = dir.join("settings.conf");

        assert!(!Settings::default().simultaneous_playback);

        for enabled in [false, true] {
            let s = Settings {
                simultaneous_playback: enabled,
                ..Settings::default()
            };
            s.save_to(&file).unwrap();
            let raw = std::fs::read_to_string(&file).unwrap();
            assert!(raw.contains(&format!("simultaneous_playback = {enabled}\n")));
            let loaded = Settings::load_from_checked(&file);
            assert!(!loaded.is_write_blocked());
            assert_eq!(loaded.settings.simultaneous_playback, enabled);
        }

        std::fs::write(&file, "simultaneous_playback = maybe\n").unwrap();
        let invalid = Settings::load_from_checked(&file);
        assert!(!invalid.is_write_blocked());
        assert!(!invalid.settings.simultaneous_playback);
    }

    #[test]
    fn screenshot_copy_clipboard_roundtrips_with_true_default_and_rejects_invalid_values() {
        let dir = crate::test_util::TestDir::new("settings-screenshot-copy-clipboard");
        let file = dir.join("settings.conf");

        assert!(Settings::default().screenshot_copy_clipboard);

        for enabled in [false, true] {
            let s = Settings {
                screenshot_copy_clipboard: enabled,
                ..Settings::default()
            };
            s.save_to(&file).unwrap();
            let raw = std::fs::read_to_string(&file).unwrap();
            assert!(raw.contains(&format!("screenshot_copy_clipboard = {enabled}\n")));
            let loaded = Settings::load_from_checked(&file);
            assert!(!loaded.is_write_blocked());
            assert_eq!(loaded.settings.screenshot_copy_clipboard, enabled);
        }

        // Invalid boolean token falls back cleanly to default `true` without blocking writes.
        std::fs::write(&file, "screenshot_copy_clipboard = maybe\n").unwrap();
        let invalid = Settings::load_from_checked(&file);
        assert!(!invalid.is_write_blocked());
        assert!(invalid.settings.screenshot_copy_clipboard);
    }

    #[test]
    fn sub_lang_from_track_maps_zh_en_and_preserves_other_or_ambiguous_tracks() {
        for (lang, title, current, expected) in [
            ("zh-Hant", "", SubLang::ZhHans, Some(SubLang::ZhHant)),
            ("zh-TW", "", SubLang::ZhHans, Some(SubLang::ZhHant)),
            ("zh_HK", "", SubLang::Auto, Some(SubLang::ZhHant)),
            ("cht", "", SubLang::ZhHans, Some(SubLang::ZhHant)),
            ("cmn-Hant-TW", "", SubLang::En, Some(SubLang::ZhHant)),
            ("zh-Hans", "", SubLang::ZhHant, Some(SubLang::ZhHans)),
            ("zh-CN", "", SubLang::ZhHant, Some(SubLang::ZhHans)),
            ("chs", "", SubLang::En, Some(SubLang::ZhHans)),
            ("en", "", SubLang::ZhHans, Some(SubLang::En)),
            ("eng", "", SubLang::Auto, Some(SubLang::En)),
            ("en-US", "", SubLang::ZhHant, Some(SubLang::En)),
            ("zh", "繁體中文", SubLang::ZhHans, Some(SubLang::ZhHant)),
            ("chi", "CHT & ENG", SubLang::ZhHans, Some(SubLang::ZhHant)),
            ("zho", "简体中文", SubLang::ZhHant, Some(SubLang::ZhHans)),
            ("zh", "简英双语", SubLang::ZhHant, Some(SubLang::ZhHans)),
            ("zh", "", SubLang::ZhHant, Some(SubLang::ZhHant)),
            ("chi", "Chinese", SubLang::ZhHans, Some(SubLang::ZhHans)),
            ("und", "English [SDH]", SubLang::ZhHans, Some(SubLang::En)),
            ("", "中英双语", SubLang::ZhHant, Some(SubLang::ZhHant)),
            ("", "简体字幕", SubLang::En, Some(SubLang::ZhHans)),
            ("", "繁體字幕", SubLang::En, Some(SubLang::ZhHant)),
            ("", "French", SubLang::ZhHans, None),
            ("", "Open Captions", SubLang::ZhHans, None),
            ("ja", "Japanese", SubLang::ZhHans, None),
            ("jpn", "Japanese (English signs)", SubLang::ZhHans, None),
            ("ko", "Korean", SubLang::En, None),
        ] {
            assert_eq!(
                SubLang::from_track(lang, title, current),
                expected,
                "lang={lang:?} title={title:?} current={current:?}"
            );
        }
    }

    #[test]
    fn live_session_config_eq_distinguishes_live_mpv_config_from_remembered_baselines() {
        let base = Settings::default();
        let baseline_only = Settings {
            volume: Some(42.0),
            muted: true,
            speed: Some(1.75),
            sub_visible: false,
            photo_background: PhotoBackground::Checker,
            photo_keep_view: true,
            slideshow_interval: SlideshowInterval::Sec10,
            slideshow_shuffle: true,
            window_width: Some(1400.0),
            ..base.clone()
        };
        assert!(base.live_session_config_eq(&baseline_only));

        let mut live_changed = base.clone();
        live_changed.sub_lang = SubLang::En;
        assert!(!base.live_session_config_eq(&live_changed));

        let mut live_eof = base.clone();
        live_eof.on_eof = OnEof::Loop;
        assert!(!base.live_session_config_eq(&live_eof));

        let mut live_boost = base.clone();
        live_boost.volume_boost = true;
        assert!(!base.live_session_config_eq(&live_boost));
    }

    #[test]
    fn removed_remember_speed_key_is_preserved_as_unknown_entry_without_blocking_writes() {
        let dir = crate::test_util::TestDir::new("settings-removed-remember-speed");
        let file = dir.join("settings.conf");
        std::fs::write(&file, "speed = 1.50\nremember_speed = false\n").unwrap();

        let loaded = Settings::load_from_checked(&file);
        assert!(!loaded.is_write_blocked());
        assert_eq!(loaded.settings.speed, Some(1.5));

        let mut updated = loaded.settings;
        updated.muted = true;
        updated.save_to(&file).unwrap();
        let saved = std::fs::read_to_string(&file).unwrap();
        assert!(saved.contains("muted = true\n"));
        assert!(saved.contains("remember_speed = false\n"));
    }

    #[test]
    fn open_window_size_roundtrips_rejects_invalid_and_preserves_unknown_keys() {
        let dir = crate::test_util::TestDir::new("settings-open-window-size");
        let file = dir.join("settings.conf");

        assert_eq!(
            Settings::default().open_window_size,
            OpenWindowSize::Default
        );

        std::fs::write(&file, "future_window_flag = keep_me\n").unwrap();
        for (mode, expected) in [
            (OpenWindowSize::Default, "default"),
            (OpenWindowSize::Scale50, "50%"),
            (OpenWindowSize::Scale100, "100%"),
            (OpenWindowSize::Scale150, "150%"),
            (OpenWindowSize::Scale200, "200%"),
            (OpenWindowSize::Fullscreen, "fullscreen"),
        ] {
            let s = Settings {
                open_window_size: mode,
                ..Settings::default()
            };
            s.save_to(&file).unwrap();
            let raw = std::fs::read_to_string(&file).unwrap();
            assert!(raw.contains(&format!("open_window_size = {expected}\n")));
            assert!(raw.contains("future_window_flag = keep_me\n"));
            let loaded = Settings::load_from_checked(&file);
            assert!(!loaded.is_write_blocked());
            assert_eq!(loaded.settings.open_window_size, mode);
        }

        // Invalid token falls back cleanly to Default without blocking writes or dropping unknown keys.
        std::fs::write(
            &file,
            "open_window_size = maximized\nfuture_window_flag = still_here\n",
        )
        .unwrap();
        let invalid = Settings::load_from_checked(&file);
        assert!(!invalid.is_write_blocked());
        assert_eq!(invalid.settings.open_window_size, OpenWindowSize::Default);
        invalid.settings.save_to(&file).unwrap();
        let saved = std::fs::read_to_string(&file).unwrap();
        assert!(saved.contains("open_window_size = default\n"));
        assert!(saved.contains("future_window_flag = still_here\n"));
    }

    #[test]
    fn non_finite_clamped_floats_fall_back_to_defaults_without_writing_nan_or_inf() {
        for (sub_scale, directory_width) in [
            (f64::NAN, f32::NAN),
            (f64::INFINITY, f32::INFINITY),
            (f64::NEG_INFINITY, f32::NEG_INFINITY),
        ] {
            let s = Settings {
                sub_scale,
                directory_width,
                ..Settings::default()
            };
            let conf = s.to_conf_text();
            assert!(!conf.contains("NaN") && !conf.contains("inf"), "{conf}");
            assert!(conf.contains("sub_scale = 1.00\n"), "{conf}");
            assert!(conf.contains("directory_width = 288\n"), "{conf}");
            let parsed = Settings::parse_conf_text(&conf).unwrap();
            assert_eq!(parsed.sub_scale, super::DEFAULT_SUB_SCALE);
            assert_eq!(parsed.directory_width, super::DEFAULT_DIRECTORY_WIDTH);
        }
    }
}
