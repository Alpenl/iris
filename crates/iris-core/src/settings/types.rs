//! Value enums, bounds constants, and `settings.conf` enum serialization mappings.

use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::library::{SortBy, SortOrder};
use crate::locale::{AppLocale, UiLocale};
use crate::photo::PhotoBackground;

pub const MIN_SPEED: f64 = 0.25;
pub const MAX_SPEED: f64 = 4.0;

/// Symmetric command and control limits. Delays are in seconds.
pub const MAX_SUB_DELAY: f64 = 60.0;
pub const MAX_AUDIO_DELAY: f64 = 10.0;
pub const MAX_VIDEO_EQ: i64 = 100;

pub const DEFAULT_SUB_SCALE: f64 = 1.0;
pub const MIN_SUB_SCALE: f64 = 0.5;
pub const MAX_SUB_SCALE: f64 = 2.5;

pub const DEFAULT_SUB_POS: i64 = 100;
pub const MIN_SUB_POS: i64 = 0;
/// mpv accepts positions through 150%. Values above 100% place subtitles in
/// the lower letterbox area when one is available.
pub const MAX_SUB_POS: i64 = 150;
/// Default vertical position of the secondary subtitle slot in percent
/// (`0` places it at the top edge in independent mode; overlaid fullscreen
/// or frameless titlebars add transient clearance automatically).
pub const DEFAULT_SECONDARY_SUB_POS: i64 = 0;
/// Default gap in percent points between the primary subtitle anchor and a
/// secondary subtitle stacked directly above it. One rendered line of text is
/// roughly 8-10% of the video height at the default mpv font size and scale.
pub const DEFAULT_SECONDARY_SUB_GAP: i64 = 10;
pub const MIN_SECONDARY_SUB_GAP: i64 = 0;
pub const MAX_SECONDARY_SUB_GAP: i64 = 50;

pub const MAX_SUB_FONT_LEN: usize = 128;

pub const DEFAULT_SUB_BORDER_SIZE: f64 = 3.0;
pub const MIN_SUB_BORDER_SIZE: f64 = 0.0;
pub const MAX_SUB_BORDER_SIZE: f64 = 6.0;

pub const DEFAULT_SUB_SHADOW_OFFSET: f64 = 0.0;
pub const MIN_SUB_SHADOW_OFFSET: f64 = 0.0;
pub const MAX_SUB_SHADOW_OFFSET: f64 = 4.0;

pub const DEFAULT_SUB_BACK_OPACITY: u8 = 0;
pub const MIN_SUB_BACK_OPACITY: u8 = 0;
pub const MAX_SUB_BACK_OPACITY: u8 = 100;

/// Maps subtitle box opacity (`0..=100%`) deterministically to mpv's `#AARRGGBB` black tint.
pub fn sub_back_color_hex(opacity_percent: u8) -> String {
    let clamped = opacity_percent.clamp(MIN_SUB_BACK_OPACITY, MAX_SUB_BACK_OPACITY);
    let alpha = ((u16::from(clamped) * 255 + 50) / 100) as u8;
    format!("#{alpha:02X}000000")
}

pub const DEFAULT_MAX_VOLUME: f64 = 100.0;
pub const BOOST_MAX_VOLUME: f64 = 200.0;

pub const DEFAULT_AUDIO_MIX_DB: f64 = 0.0;
pub const MIN_AUDIO_MIX_DB: f64 = -12.0;
pub const MAX_AUDIO_MIX_DB: f64 = 12.0;

pub const DEFAULT_AUDIO_GAIN_DB: f64 = 0.0;
pub const MIN_AUDIO_GAIN_DB: f64 = -12.0;
pub const MAX_AUDIO_GAIN_DB: f64 = 12.0;

/// Builds a strictly static, injection-free `audio-swresample-o` value from clamped
/// center/surround downmix dB adjustments and LFE redirection toggle.
/// Returns an empty string when all parameters match FFmpeg `libswresample` defaults.
pub fn audio_swresample_opts(
    center_mix_db: f64,
    surround_mix_db: f64,
    lfe_downmix: bool,
) -> String {
    let clamp_db = |db: f64| {
        if db.is_finite() {
            db.clamp(MIN_AUDIO_MIX_DB, MAX_AUDIO_MIX_DB)
        } else {
            DEFAULT_AUDIO_MIX_DB
        }
    };
    let center_db = clamp_db(center_mix_db);
    let surround_db = clamp_db(surround_mix_db);
    let mut parts = Vec::with_capacity(3);
    if center_db.abs() >= 0.05 {
        let level = std::f64::consts::FRAC_1_SQRT_2 * 10_f64.powf(center_db / 20.0);
        parts.push(format!("center_mix_level={level:.4}"));
    }
    if surround_db.abs() >= 0.05 {
        let level = std::f64::consts::FRAC_1_SQRT_2 * 10_f64.powf(surround_db / 20.0);
        parts.push(format!("surround_mix_level={level:.4}"));
    }
    if lfe_downmix {
        // Standard ITU-R / Dolby -3 dB LFE fold-down level (0.7071).
        parts.push("lfe_mix_level=0.7071".into());
    }
    parts.join(",")
}

pub const DEFAULT_FULLSCREEN_HIDE_MS: u64 = 2000;
pub const MIN_FULLSCREEN_HIDE_MS: u64 = 1000;
pub const MAX_FULLSCREEN_HIDE_MS: u64 = 10_000;

pub const DEFAULT_DIRECTORY_WIDTH: f32 = 288.;
pub const MIN_DIRECTORY_WIDTH: f32 = 216.;
pub const MAX_DIRECTORY_WIDTH: f32 = 520.;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UiSize {
    Small,
    #[default]
    Standard,
    Large,
    XLarge,
}

impl UiSize {
    pub const ALL: [Self; 4] = [Self::Small, Self::Standard, Self::Large, Self::XLarge];

    pub const fn layout_scale(self) -> f32 {
        (match self {
            Self::Small => 12.,
            Self::Standard => 13.,
            Self::Large => 15.,
            Self::XLarge => 17.,
        }) / 12.
    }

    pub fn as_str(self) -> &'static str {
        self.conf_name()
    }

    pub fn step(self, delta: i32) -> Self {
        Self::ALL[(self as i32 + delta).clamp(0, 3) as usize]
    }
}

impl ConfEnum for UiSize {
    const NAMES: &'static [(&'static str, Self)] = &[
        ("small", Self::Small),
        ("standard", Self::Standard),
        ("large", Self::Large),
        ("xlarge", Self::XLarge),
    ];
}

pub const DEFAULT_WINDOW_SIZE: (f32, f32) = (1280., 800.);

pub(super) const DEFAULT_THEME_ID: &str = "graphite";
pub(super) const DEFAULT_AUDIO_DEVICE: &str = "auto";

/// Window frame: a standard titlebar, or frameless (titlebar hidden; window controls and
/// media info appear on top-edge hover, and dragging the picture moves the window).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WindowFrame {
    #[default]
    Standard,
    Frameless,
}

/// Form of the bottom playback dock, independent of the window frame.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DockStyle {
    /// Full-width bar along the bottom edge.
    #[default]
    Standard,
    /// Rounded capsule floating above the bottom edge.
    Floating,
}

/// Local 24-hour time in the fullscreen viewport.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FullscreenClock {
    #[default]
    Off,
    Minutes,
    Seconds,
}

/// Controls whether the playback timeline is shown with the transport dock.
/// `Auto` follows the pointer hover policy, while `Always` and `Never` pin the
/// timeline visibility for users who need a persistent or distraction-free bar.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TimelineVisibility {
    #[default]
    Auto,
    Always,
    Never,
}

/// User preference for resizing and aspect-locking the windowed frame to the active video.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FitWindowToVideoPreference {
    /// Always fit windowed playback to the video's display aspect ratio.
    On,
    /// Never resize or aspect-lock the window to the video.
    #[default]
    Off,
}

/// Initial window / display size applied when opening a video.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OpenWindowSize {
    /// Keep the current window size and mode (existing default behavior).
    #[default]
    Default,
    /// Resize windowed frame to 50% of video pixel dimensions (bounded by min size and desktop work area).
    Scale50,
    /// Resize windowed frame to 100% of video pixel dimensions (shrinking proportionally if larger than work area).
    Scale100,
    /// Resize windowed frame to 150% of video pixel dimensions (clamped to desktop work area).
    Scale150,
    /// Resize windowed frame to 200% of video pixel dimensions (clamped to desktop work area).
    Scale200,
    /// Enter fullscreen when opening a video.
    Fullscreen,
}

impl OpenWindowSize {
    pub const ALL: [Self; 6] = [
        Self::Default,
        Self::Scale50,
        Self::Scale100,
        Self::Scale150,
        Self::Scale200,
        Self::Fullscreen,
    ];

    /// Physical-pixel video scale factor for scaled variants, or `None` for [`Self::Default`]
    /// and [`Self::Fullscreen`].
    pub const fn pixel_scale(self) -> Option<f32> {
        match self {
            Self::Scale50 => Some(0.5),
            Self::Scale100 => Some(1.0),
            Self::Scale150 => Some(1.5),
            Self::Scale200 => Some(2.0),
            Self::Default | Self::Fullscreen => None,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Side {
    #[default]
    Left,
    Right,
}

/// Row density for sidebar media/file lists (`comfortable` = 2x large-cover rows, `compact` = 1x).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SidebarRowDensity {
    Compact,
    #[default]
    Comfortable,
}

impl SidebarRowDensity {
    /// Multiplier applied to base `ThemeTokens.row_h` for sidebar list rows (`1.0` or `2.0`).
    pub const fn row_height_multiplier(self) -> f32 {
        match self {
            Self::Compact => 1.0,
            Self::Comfortable => 2.0,
        }
    }

    /// Returns `true` when 2x large-cover sidebar rows are enabled.
    pub const fn is_comfortable(self) -> bool {
        matches!(self, Self::Comfortable)
    }

    /// Toggles between [`Self::Comfortable`] (2x) and [`Self::Compact`] (1x).
    pub const fn toggle(self) -> Self {
        match self {
            Self::Compact => Self::Comfortable,
            Self::Comfortable => Self::Compact,
        }
    }
}

/// What happens when a video or audio track reaches its end.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OnEof {
    /// Stay on the last frame (Space replays from start).
    #[default]
    Pause,
    /// Advance sequentially through the active list and stop at the end.
    Next,
    /// Advance sequentially through the active list and wrap from the last item to the first.
    RepeatAll,
    /// Loop the current track seamlessly via mpv `loop-file=inf`.
    Loop,
    /// Advance through the active list in shuffled order (re-shuffling cleanly on wrap).
    Shuffle,
}

impl OnEof {
    /// All playback/end modes in canonical UI display and cycle order.
    pub const ALL: [Self; 5] = [
        Self::Pause,
        Self::Next,
        Self::RepeatAll,
        Self::Loop,
        Self::Shuffle,
    ];

    pub const fn next(self) -> Self {
        match self {
            Self::Pause => Self::Next,
            Self::Next => Self::RepeatAll,
            Self::RepeatAll => Self::Loop,
            Self::Loop => Self::Shuffle,
            Self::Shuffle => Self::Pause,
        }
    }

    pub const fn auto_advances(self) -> bool {
        matches!(self, Self::Next | Self::RepeatAll | Self::Shuffle)
    }

    pub const fn wraps_on_eof(self) -> bool {
        matches!(self, Self::RepeatAll | Self::Shuffle)
    }

    pub const fn is_loop_file(self) -> bool {
        matches!(self, Self::Loop)
    }

    pub const fn wire_name(self) -> &'static str {
        match self {
            Self::Pause => "pause",
            Self::Next => "next",
            Self::RepeatAll => "repeat_all",
            Self::Loop => "loop",
            Self::Shuffle => "shuffle",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Hwdec {
    #[default]
    AutoSafe,
    Off,
}

impl Hwdec {
    pub(crate) fn mpv_value(self) -> &'static str {
        match self {
            Hwdec::AutoSafe => "auto-safe",
            Hwdec::Off => "no",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubLang {
    #[default]
    ZhHans,
    ZhHant,
    En,
    Auto,
}

impl SubLang {
    pub(crate) fn mpv_slang(self) -> &'static str {
        match self {
            SubLang::ZhHans => "zh-Hans,zh-CN,chs,sc,zh,chi,zho,zh-Hant,zh-TW,cht,tc,en,eng",
            SubLang::ZhHant => "zh-Hant,zh-TW,cht,tc,zh,chi,zho,zh-Hans,zh-CN,chs,sc,en,eng",
            SubLang::En => "en,eng,zh-Hans,zh-CN,chs,sc,zh,chi,zho",
            SubLang::Auto => "",
        }
    }

    /// Infers a [`SubLang`] preference from a manually selected subtitle track's
    /// language tag and title. Returns `None` for other languages (such as Japanese
    /// or Korean) or tracks without recognizable language clues so the existing
    /// preference stays untouched. When a track is tagged as generic Chinese without
    /// a script hint, `current` is preserved if it is already [`SubLang::ZhHant`].
    pub fn from_track(lang: &str, title: &str, current: Self) -> Option<Self> {
        let normalized_lang = lang.trim().to_ascii_lowercase().replace('_', "-");
        let fallback_zh = || {
            if current == Self::ZhHant {
                Self::ZhHant
            } else {
                Self::ZhHans
            }
        };

        if matches!(
            normalized_lang.as_str(),
            "zh-hant"
                | "zh-tw"
                | "zh-hk"
                | "zh-mo"
                | "cht"
                | "tc"
                | "zht"
                | "big5"
                | "cmn-hant"
                | "yue"
                | "yue-hant"
        ) || normalized_lang.starts_with("zh-hant-")
            || normalized_lang.starts_with("zh-tw-")
            || normalized_lang.starts_with("zh-hk-")
            || normalized_lang.starts_with("zh-mo-")
            || normalized_lang.starts_with("cmn-hant-")
        {
            return Some(Self::ZhHant);
        }

        if matches!(
            normalized_lang.as_str(),
            "zh-hans" | "zh-cn" | "zh-sg" | "chs" | "sc" | "zhs" | "gb" | "gbk" | "cmn-hans"
        ) || normalized_lang.starts_with("zh-hans-")
            || normalized_lang.starts_with("zh-cn-")
            || normalized_lang.starts_with("zh-sg-")
            || normalized_lang.starts_with("cmn-hans-")
        {
            return Some(Self::ZhHans);
        }

        if normalized_lang == "en" || normalized_lang == "eng" || normalized_lang.starts_with("en-")
        {
            return Some(Self::En);
        }

        let is_generic_zh = matches!(normalized_lang.as_str(), "zh" | "chi" | "zho" | "cmn");
        let is_undetermined = matches!(
            normalized_lang.as_str(),
            "" | "und" | "undetermined" | "mul" | "zxx" | "mis"
        );
        if !is_generic_zh && !is_undetermined {
            return None;
        }

        let title_lower = title.trim().to_ascii_lowercase();
        let has_token = |candidates: &[&str]| {
            title_lower
                .split(|c: char| !c.is_ascii_alphanumeric() && c != '-')
                .any(|tok| !tok.is_empty() && candidates.contains(&tok))
        };
        let has_any = |needles: &[&str]| needles.iter().any(|n| title_lower.contains(n));

        let title_hant =
            has_any(&[
                "繁体",
                "繁體",
                "繁中",
                "繁英",
                "正体",
                "正體",
                "台湾",
                "台灣",
                "香港",
                "粵語",
                "粤语",
                "traditional",
                "hant",
                "big5",
            ]) || has_token(&["cht", "tc", "zht", "zh-tw", "zh-hk", "zh-mo", "zh-hant"]);

        let title_hans = has_any(&[
            "简体",
            "簡體",
            "简中",
            "簡中",
            "简英",
            "国语",
            "國語",
            "大陆",
            "大陸",
            "simplified",
            "hans",
        ]) || has_token(&["chs", "sc", "zhs", "zh-cn", "zh-sg", "zh-hans"]);

        if title_hant && !title_hans {
            return Some(Self::ZhHant);
        }
        if title_hans && !title_hant {
            return Some(Self::ZhHans);
        }
        if title_hant && title_hans {
            return Some(fallback_zh());
        }
        if is_generic_zh {
            return Some(fallback_zh());
        }

        if has_any(&["中文", "chinese", "汉语", "漢語", "中字", "中英"]) {
            return Some(fallback_zh());
        }
        if has_any(&["english", "英文", "英语", "英語"])
            || has_token(&["eng", "en-us", "en-gb", "en-au", "en-ca"])
        {
            return Some(Self::En);
        }

        None
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VideoWheel {
    #[default]
    Volume,
    Seek,
    Speed,
    None,
}

/// Modifier-assisted wheel action (`Ctrl/⌘ + Wheel`, `Shift + Wheel`).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WheelAction {
    #[default]
    Zoom,
    Volume,
    Seek,
    Speed,
    None,
}

/// Configurable mouse click action (middle-click, video double-click).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MouseAction {
    None,
    TogglePlayback,
    #[default]
    ToggleFullscreen,
    ToggleMute,
    ToggleAlwaysOnTop,
    OpenPalette,
    OpenFile,
}

/// Configurable mouse side-button (Back / Forward) mapping.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SideButtonsMode {
    #[default]
    MediaPrevNext,
    SeekStep,
    VolumeStep,
    None,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PhotoDefault {
    #[default]
    Fit,
    Actual,
}

/// Supported auto-advance intervals for the photo slideshow.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SlideshowInterval {
    Sec3,
    #[default]
    Sec5,
    Sec10,
}

impl SlideshowInterval {
    pub const ALL: &'static [Self] = &[Self::Sec3, Self::Sec5, Self::Sec10];

    pub const fn duration(self) -> Duration {
        match self {
            Self::Sec3 => Duration::from_secs(3),
            Self::Sec5 => Duration::from_secs(5),
            Self::Sec10 => Duration::from_secs(10),
        }
    }

    pub const fn secs(self) -> u64 {
        match self {
            Self::Sec3 => 3,
            Self::Sec5 => 5,
            Self::Sec10 => 10,
        }
    }

    pub const fn label(self, locale: UiLocale) -> &'static str {
        match self {
            Self::Sec3 => locale.pick("3 秒", "3s"),
            Self::Sec5 => locale.pick("5 秒", "5s"),
            Self::Sec10 => locale.pick("10 秒", "10s"),
        }
    }

    pub const fn next(self) -> Self {
        match self {
            Self::Sec3 => Self::Sec5,
            Self::Sec5 => Self::Sec10,
            Self::Sec10 => Self::Sec3,
        }
    }
}

/// Output image format for screenshots (`mpv screenshot-to-file`).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScreenshotFormat {
    #[default]
    Png,
    Jpg,
    Webp,
}

impl ScreenshotFormat {
    pub const fn extension(self) -> &'static str {
        match self {
            ScreenshotFormat::Png => "png",
            ScreenshotFormat::Jpg => "jpg",
            ScreenshotFormat::Webp => "webp",
        }
    }
}

/// Viewport anchor for transient OSD pills and toasts.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OsdAnchor {
    #[default]
    TopCenter,
    TopLeft,
    TopRight,
    BottomCenter,
}

/// Controls how mpv applies custom subtitle styling over ASS/SSA subtitles (`sub-ass-override`).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AssOverride {
    #[default]
    No,
    Scale,
    Force,
    Strip,
}

impl AssOverride {
    pub const fn mpv_value(self) -> &'static str {
        match self {
            AssOverride::No => "no",
            AssOverride::Scale => "scale",
            AssOverride::Force => "force",
            AssOverride::Strip => "strip",
        }
    }

    /// Secondary subtitles are always positioned by `secondary-sub-pos` (either near
    /// the top edge or stacked above Primary). Upgrading `No` to `"scale"` enables
    /// `ass_set_line_position` in mpv/libass while preserving ASS font/color styling
    /// instead of mpv's stripped plain-text default (`"strip"`).
    pub const fn secondary_mpv_value(self) -> &'static str {
        match self {
            AssOverride::No | AssOverride::Scale => "scale",
            AssOverride::Force => "force",
            AssOverride::Strip => "strip",
        }
    }
}

/// Hardware/software video deinterlacing mode (`mpv deinterlace`).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeinterlaceMode {
    #[default]
    Auto,
    Yes,
    No,
}

impl DeinterlaceMode {
    pub const fn mpv_value(self) -> &'static str {
        match self {
            DeinterlaceMode::Auto => "auto",
            DeinterlaceMode::Yes => "yes",
            DeinterlaceMode::No => "no",
        }
    }
}

/// Output speaker channel layout / downmix policy (`mpv audio-channels`).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioChannelsMode {
    AutoSafe,
    #[default]
    Stereo,
    Mono,
    Surround51,
    Surround71,
}

impl AudioChannelsMode {
    pub const ALL: [Self; 5] = [
        Self::AutoSafe,
        Self::Stereo,
        Self::Mono,
        Self::Surround51,
        Self::Surround71,
    ];

    pub const fn mpv_value(self) -> &'static str {
        match self {
            AudioChannelsMode::AutoSafe => "auto-safe",
            AudioChannelsMode::Stereo => "stereo",
            AudioChannelsMode::Mono => "mono",
            AudioChannelsMode::Surround51 => "5.1",
            AudioChannelsMode::Surround71 => "7.1",
        }
    }
}

/// Bitstream passthrough policy for Dolby & DTS codecs (`mpv audio-spdif`).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioPassthroughMode {
    /// Decode all audio tracks to PCM in software (default).
    #[default]
    Off,
    /// Pass through Dolby Digital (AC-3) and DTS bitstreams (S/PDIF & HDMI).
    Ac3Dts,
    /// Pass through all Dolby & DTS formats including E-AC-3, DTS-HD, and TrueHD (HDMI).
    All,
}

impl AudioPassthroughMode {
    pub const ALL: [Self; 3] = [Self::Off, Self::Ac3Dts, Self::All];

    pub const fn mpv_spdif(self) -> &'static str {
        match self {
            AudioPassthroughMode::Off => "",
            AudioPassthroughMode::Ac3Dts => "ac3,dts",
            AudioPassthroughMode::All => "ac3,eac3,dts,dts-hd,truehd",
        }
    }
}

/// Safe static FFmpeg `lavfi` audio processing presets (never interpolates user input).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioEqPreset {
    #[default]
    Flat,
    Voice,
    BassBoost,
    Cinema,
    LateNight,
}

impl AudioEqPreset {
    pub const ALL: [AudioEqPreset; 5] = [
        AudioEqPreset::Flat,
        AudioEqPreset::Voice,
        AudioEqPreset::BassBoost,
        AudioEqPreset::Cinema,
        AudioEqPreset::LateNight,
    ];

    /// Strictly static `lavfi` filter graph string for mpv `af` (empty string clears filters).
    pub const fn mpv_af(self) -> &'static str {
        match self {
            AudioEqPreset::Flat => "",
            AudioEqPreset::Voice => "lavfi=[highpass=f=100,equalizer=f=2500:t=q:w=1.2:g=4]",
            AudioEqPreset::BassBoost => "lavfi=[equalizer=f=80:t=q:w=1.0:g=5]",
            AudioEqPreset::Cinema => {
                "lavfi=[equalizer=f=70:t=q:w=1.0:g=3,equalizer=f=2500:t=q:w=1.2:g=2,equalizer=f=10000:t=q:w=1.0:g=2]"
            }
            AudioEqPreset::LateNight => "lavfi=[dynaudnorm=f=150:g=15:p=0.9:m=10]",
        }
    }
}

/// One-click four-channel video equalizer profiles `(brightness, contrast, saturation, gamma)`.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VideoEqProfile {
    #[default]
    Standard,
    Cinema,
    Vivid,
    Night,
    Warm,
}

impl VideoEqProfile {
    pub const ALL: [VideoEqProfile; 5] = [
        VideoEqProfile::Standard,
        VideoEqProfile::Cinema,
        VideoEqProfile::Vivid,
        VideoEqProfile::Night,
        VideoEqProfile::Warm,
    ];

    /// Returns `(brightness, contrast, saturation, gamma)` within mpv's `-100..=100` range.
    pub const fn eq_values(self) -> (i64, i64, i64, i64) {
        match self {
            VideoEqProfile::Standard => (0, 0, 0, 0),
            VideoEqProfile::Cinema => (-3, 8, -4, -4),
            VideoEqProfile::Vivid => (2, 10, 18, 2),
            VideoEqProfile::Night => (-10, -4, -6, -8),
            VideoEqProfile::Warm => (0, 4, 8, -2),
        }
    }

    /// Matches an exact `(brightness, contrast, saturation, gamma)` tuple back to a profile.
    pub fn from_eq_values(
        brightness: i64,
        contrast: i64,
        saturation: i64,
        gamma: i64,
    ) -> Option<Self> {
        let target = (brightness, contrast, saturation, gamma);
        Self::ALL
            .into_iter()
            .find(|profile| profile.eq_values() == target)
    }
}

/// Client self-update check and download policy.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AutoUpdateMode {
    /// Automatically check on startup, download and verify in the background, and offer 1-click restart.
    #[default]
    AutoDownload,
    /// Automatically check on startup and notify when a newer release exists without pre-downloading.
    NotifyOnly,
    /// Disable automatic startup/periodic update checks (manual check in Settings still works).
    Off,
}

/// Policy controlling the native window's topmost state.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AlwaysOnTopMode {
    /// Never place the window above other applications.
    #[default]
    Never,
    /// Keep the window above other applications regardless of playback state.
    Always,
    /// Place the window above other applications only while timed media plays.
    WhilePlaying,
}

impl AlwaysOnTopMode {
    pub const ALL: [Self; 3] = [Self::Never, Self::Always, Self::WhilePlaying];

    pub const fn should_pin(self, actively_playing: bool) -> bool {
        match self {
            Self::Never => false,
            Self::Always => true,
            Self::WhilePlaying => actively_playing,
        }
    }
}

/// Single-tap increment used by `speed_up` / `speed_down` shortcuts.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SpeedStep {
    #[default]
    Cents1,
    Cents5,
    Cents10,
    Cents25,
}

impl SpeedStep {
    pub const ALL: [Self; 4] = [Self::Cents1, Self::Cents5, Self::Cents10, Self::Cents25];

    pub const fn cents(self) -> i32 {
        match self {
            Self::Cents1 => 1,
            Self::Cents5 => 5,
            Self::Cents10 => 10,
            Self::Cents25 => 25,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Cents1 => "0.01×",
            Self::Cents5 => "0.05×",
            Self::Cents10 => "0.10×",
            Self::Cents25 => "0.25×",
        }
    }
}

/// Temporary playback speed multiplier used by hold-Right and `hold_speed_boost`.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HoldSpeedBoostRate {
    Two,
    TwoPointFive,
    #[default]
    Three,
}

impl HoldSpeedBoostRate {
    pub const ALL: [Self; 3] = [Self::Two, Self::TwoPointFive, Self::Three];

    pub const fn multiplier(self) -> f64 {
        match self {
            Self::Two => 2.0,
            Self::TwoPointFive => 2.5,
            Self::Three => 3.0,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Two => "2×",
            Self::TwoPointFive => "2.5×",
            Self::Three => "3×",
        }
    }
}

/// Canonical conf-file spelling of an enum setting (one name per variant).
pub(super) trait ConfEnum: Copy + PartialEq + 'static {
    const NAMES: &'static [(&'static str, Self)];

    fn from_conf(v: &str) -> Option<Self> {
        Self::NAMES.iter().find(|(n, _)| *n == v).map(|(_, x)| *x)
    }

    fn conf_name(self) -> &'static str {
        Self::NAMES
            .iter()
            .find(|(_, x)| *x == self)
            .map_or("", |(n, _)| *n)
    }
}

impl ConfEnum for Side {
    const NAMES: &'static [(&'static str, Self)] = &[("left", Side::Left), ("right", Side::Right)];
}

impl ConfEnum for SidebarRowDensity {
    const NAMES: &'static [(&'static str, Self)] = &[
        ("comfortable", SidebarRowDensity::Comfortable),
        ("compact", SidebarRowDensity::Compact),
    ];
}

impl ConfEnum for OnEof {
    const NAMES: &'static [(&'static str, Self)] = &[
        ("pause", OnEof::Pause),
        ("next", OnEof::Next),
        ("repeat_all", OnEof::RepeatAll),
        ("loop", OnEof::Loop),
        ("shuffle", OnEof::Shuffle),
    ];
}

impl ConfEnum for Hwdec {
    const NAMES: &'static [(&'static str, Self)] =
        &[("auto-safe", Hwdec::AutoSafe), ("no", Hwdec::Off)];
}

impl ConfEnum for SubLang {
    const NAMES: &'static [(&'static str, Self)] = &[
        ("zh-hans", SubLang::ZhHans),
        ("zh-hant", SubLang::ZhHant),
        ("en", SubLang::En),
        ("auto", SubLang::Auto),
    ];
}

impl ConfEnum for VideoWheel {
    const NAMES: &'static [(&'static str, Self)] = &[
        ("volume", VideoWheel::Volume),
        ("seek", VideoWheel::Seek),
        ("speed", VideoWheel::Speed),
        ("none", VideoWheel::None),
    ];
}

impl ConfEnum for WheelAction {
    const NAMES: &'static [(&'static str, Self)] = &[
        ("zoom", WheelAction::Zoom),
        ("volume", WheelAction::Volume),
        ("seek", WheelAction::Seek),
        ("speed", WheelAction::Speed),
        ("none", WheelAction::None),
    ];
}

impl ConfEnum for MouseAction {
    const NAMES: &'static [(&'static str, Self)] = &[
        ("none", MouseAction::None),
        ("toggle_playback", MouseAction::TogglePlayback),
        ("toggle_fullscreen", MouseAction::ToggleFullscreen),
        ("toggle_mute", MouseAction::ToggleMute),
        ("toggle_always_on_top", MouseAction::ToggleAlwaysOnTop),
        ("open_palette", MouseAction::OpenPalette),
        ("open_file", MouseAction::OpenFile),
    ];
}

impl ConfEnum for SideButtonsMode {
    const NAMES: &'static [(&'static str, Self)] = &[
        ("media_prev_next", SideButtonsMode::MediaPrevNext),
        ("seek_step", SideButtonsMode::SeekStep),
        ("volume_step", SideButtonsMode::VolumeStep),
        ("none", SideButtonsMode::None),
    ];
}

impl ConfEnum for PhotoDefault {
    const NAMES: &'static [(&'static str, Self)] =
        &[("fit", PhotoDefault::Fit), ("actual", PhotoDefault::Actual)];
}

impl ConfEnum for PhotoBackground {
    const NAMES: &'static [(&'static str, Self)] = &[
        ("dark", PhotoBackground::Dark),
        ("light", PhotoBackground::Light),
        ("checker", PhotoBackground::Checker),
    ];
}

impl ConfEnum for SlideshowInterval {
    const NAMES: &'static [(&'static str, Self)] = &[
        ("3s", SlideshowInterval::Sec3),
        ("5s", SlideshowInterval::Sec5),
        ("10s", SlideshowInterval::Sec10),
    ];
}

impl ConfEnum for ScreenshotFormat {
    const NAMES: &'static [(&'static str, Self)] = &[
        ("png", ScreenshotFormat::Png),
        ("jpg", ScreenshotFormat::Jpg),
        ("webp", ScreenshotFormat::Webp),
    ];
}

impl ConfEnum for SortBy {
    const NAMES: &'static [(&'static str, Self)] = &[
        ("name", SortBy::Name),
        ("modified", SortBy::Modified),
        ("size", SortBy::Size),
        ("date_taken", SortBy::DateTaken),
    ];
}

impl ConfEnum for SortOrder {
    const NAMES: &'static [(&'static str, Self)] =
        &[("asc", SortOrder::Asc), ("desc", SortOrder::Desc)];
}

impl ConfEnum for WindowFrame {
    const NAMES: &'static [(&'static str, Self)] = &[
        ("standard", WindowFrame::Standard),
        ("frameless", WindowFrame::Frameless),
    ];
}

impl ConfEnum for DockStyle {
    const NAMES: &'static [(&'static str, Self)] = &[
        ("standard", DockStyle::Standard),
        ("floating", DockStyle::Floating),
    ];
}

impl ConfEnum for FullscreenClock {
    const NAMES: &'static [(&'static str, Self)] = &[
        ("off", Self::Off),
        ("minutes", Self::Minutes),
        ("seconds", Self::Seconds),
    ];
}

impl ConfEnum for TimelineVisibility {
    const NAMES: &'static [(&'static str, Self)] = &[
        ("auto", TimelineVisibility::Auto),
        ("always", TimelineVisibility::Always),
        ("never", TimelineVisibility::Never),
    ];
}

impl ConfEnum for FitWindowToVideoPreference {
    const NAMES: &'static [(&'static str, Self)] = &[
        ("on", FitWindowToVideoPreference::On),
        ("off", FitWindowToVideoPreference::Off),
    ];
}

impl ConfEnum for OpenWindowSize {
    const NAMES: &'static [(&'static str, Self)] = &[
        ("default", OpenWindowSize::Default),
        ("50%", OpenWindowSize::Scale50),
        ("100%", OpenWindowSize::Scale100),
        ("150%", OpenWindowSize::Scale150),
        ("200%", OpenWindowSize::Scale200),
        ("fullscreen", OpenWindowSize::Fullscreen),
    ];
}

impl ConfEnum for OsdAnchor {
    const NAMES: &'static [(&'static str, Self)] = &[
        ("top_center", OsdAnchor::TopCenter),
        ("top_left", OsdAnchor::TopLeft),
        ("top_right", OsdAnchor::TopRight),
        ("bottom_center", OsdAnchor::BottomCenter),
    ];
}

impl ConfEnum for AutoUpdateMode {
    const NAMES: &'static [(&'static str, Self)] = &[
        ("auto", AutoUpdateMode::AutoDownload),
        ("notify", AutoUpdateMode::NotifyOnly),
        ("off", AutoUpdateMode::Off),
    ];
}

impl ConfEnum for AlwaysOnTopMode {
    const NAMES: &'static [(&'static str, Self)] = &[
        ("never", AlwaysOnTopMode::Never),
        ("always", AlwaysOnTopMode::Always),
        ("while_playing", AlwaysOnTopMode::WhilePlaying),
    ];
}

impl ConfEnum for AssOverride {
    const NAMES: &'static [(&'static str, Self)] = &[
        ("no", AssOverride::No),
        ("scale", AssOverride::Scale),
        ("force", AssOverride::Force),
        ("strip", AssOverride::Strip),
    ];
}

impl ConfEnum for DeinterlaceMode {
    const NAMES: &'static [(&'static str, Self)] = &[
        ("auto", DeinterlaceMode::Auto),
        ("yes", DeinterlaceMode::Yes),
        ("no", DeinterlaceMode::No),
    ];
}

impl ConfEnum for AudioChannelsMode {
    const NAMES: &'static [(&'static str, Self)] = &[
        ("auto-safe", AudioChannelsMode::AutoSafe),
        ("stereo", AudioChannelsMode::Stereo),
        ("mono", AudioChannelsMode::Mono),
        ("5.1", AudioChannelsMode::Surround51),
        ("7.1", AudioChannelsMode::Surround71),
    ];
}

impl ConfEnum for AudioPassthroughMode {
    const NAMES: &'static [(&'static str, Self)] = &[
        ("off", AudioPassthroughMode::Off),
        ("ac3_dts", AudioPassthroughMode::Ac3Dts),
        ("all", AudioPassthroughMode::All),
    ];
}

impl ConfEnum for AudioEqPreset {
    const NAMES: &'static [(&'static str, Self)] = &[
        ("flat", AudioEqPreset::Flat),
        ("voice", AudioEqPreset::Voice),
        ("bass_boost", AudioEqPreset::BassBoost),
        ("cinema", AudioEqPreset::Cinema),
        ("late_night", AudioEqPreset::LateNight),
    ];
}

impl ConfEnum for AppLocale {
    const NAMES: &'static [(&'static str, Self)] = &[
        ("system", AppLocale::System),
        ("zh-hans", AppLocale::ZhHans),
        ("en", AppLocale::En),
    ];
}

impl ConfEnum for SpeedStep {
    const NAMES: &'static [(&'static str, Self)] = &[
        ("0.01", SpeedStep::Cents1),
        ("0.05", SpeedStep::Cents5),
        ("0.1", SpeedStep::Cents10),
        ("0.25", SpeedStep::Cents25),
    ];
}

impl ConfEnum for HoldSpeedBoostRate {
    const NAMES: &'static [(&'static str, Self)] = &[
        ("2x", HoldSpeedBoostRate::Two),
        ("2.5x", HoldSpeedBoostRate::TwoPointFive),
        ("3x", HoldSpeedBoostRate::Three),
    ];
}
