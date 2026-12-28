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

pub const MAX_FONT_NAME_BYTES: usize = 128;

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

/// Each variant owns its settings.conf spelling. Serde names belong to a separate format.
pub(super) trait ConfEnum: Sized {
    fn from_conf(value: &str) -> Option<Self>;
}

macro_rules! conf_enum {
    ($(#[$attr:meta])* pub enum $name:ident {
        $($(#[$variant_attr:meta])* $variant:ident => $text:literal),+ $(,)?
    }) => {
        $(#[$attr])*
        #[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
        #[serde(rename_all = "snake_case")]
        pub enum $name {
            $($(#[$variant_attr])* $variant,)+
        }
        conf_enum!(impl $name { $($variant => $text),+ });
    };
    (impl $name:ident { $($variant:ident => $text:literal),+ $(,)? }) => {
        impl ConfEnum for $name {
            fn from_conf(value: &str) -> Option<Self> {
                match value {
                    $($text => Some(Self::$variant),)+
                    _ => None,
                }
            }
        }

        impl $name {
            pub(super) const fn conf_name(self) -> &'static str {
                match self {
                    $(Self::$variant => $text,)+
                }
            }
        }
    };
}

conf_enum! {
    #[derive(Hash)]
    pub enum UiSize {
        Small => "small",
        #[default]
        Standard => "standard",
        Large => "large",
        #[serde(rename = "xlarge")]
        XLarge => "xlarge",
    }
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
        let index = (self as i32).saturating_add(delta);
        Self::ALL[index.clamp(0, Self::ALL.len() as i32 - 1) as usize]
    }
}

pub const DEFAULT_WINDOW_SIZE: (f32, f32) = (1280., 800.);

pub(super) const DEFAULT_THEME_ID: &str = "graphite";
pub(super) const DEFAULT_AUDIO_DEVICE: &str = "auto";

conf_enum! {
    /// Window frame: a standard titlebar, or frameless (titlebar hidden; window controls and
    /// media info appear on top-edge hover, and dragging the picture moves the window).
    pub enum WindowFrame {
        #[default]
        Standard => "standard",
        Frameless => "frameless",
    }
}

conf_enum! {
    /// Form of the bottom playback dock, independent of the window frame.
    pub enum DockStyle {
        /// Full-width bar along the bottom edge.
        #[default]
        Standard => "standard",
        /// Rounded capsule floating above the bottom edge.
        Floating => "floating",
    }
}

conf_enum! {
    /// Local 24-hour time in the fullscreen viewport.
    pub enum FullscreenClock {
        #[default]
        Off => "off",
        Minutes => "minutes",
        Seconds => "seconds",
    }
}

conf_enum! {
    /// Controls whether the playback timeline is shown with the transport dock.
    /// `Auto` follows the pointer hover policy, while `Always` and `Never` pin the
    /// timeline visibility for users who need a persistent or distraction-free bar.
    pub enum TimelineVisibility {
        #[default]
        Auto => "auto",
        Always => "always",
        Never => "never",
    }
}

conf_enum! {
    /// User preference for resizing and aspect-locking the windowed frame to the active video.
    pub enum FitWindowToVideoPreference {
        /// Always fit windowed playback to the video's display aspect ratio.
        On => "on",
        /// Never resize or aspect-lock the window to the video.
        #[default]
        Off => "off",
    }
}

conf_enum! {
    /// Initial window / display size applied when opening a video.
    pub enum OpenWindowSize {
        /// Keep the current window size and mode (existing default behavior).
        #[default]
        Default => "default",
        /// Resize windowed frame to 50% of video pixel dimensions (bounded by min size and desktop work area).
        Scale50 => "50%",
        /// Resize windowed frame to 100% of video pixel dimensions (shrinking proportionally if larger than work area).
        Scale100 => "100%",
        /// Resize windowed frame to 150% of video pixel dimensions (clamped to desktop work area).
        Scale150 => "150%",
        /// Resize windowed frame to 200% of video pixel dimensions (clamped to desktop work area).
        Scale200 => "200%",
        /// Enter fullscreen when opening a video.
        Fullscreen => "fullscreen",
    }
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

conf_enum! {
    pub enum Side {
        #[default]
        Left => "left",
        Right => "right",
    }
}

conf_enum! {
    /// Row density for sidebar media/file lists (`comfortable` = 2x large-cover rows, `compact` = 1x).
    pub enum SidebarRowDensity {
        Compact => "compact",
        #[default]
        Comfortable => "comfortable",
    }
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

conf_enum! {
    /// What happens when a video or audio track reaches its end.
    #[derive(Hash)]
    pub enum OnEof {
        /// Stay on the last frame (Space replays from start).
        #[default]
        Pause => "pause",
        /// Advance sequentially through the active list and stop at the end.
        Next => "next",
        /// Advance sequentially through the active list and wrap from the last item to the first.
        RepeatAll => "repeat_all",
        /// Loop the current track seamlessly via mpv `loop-file=inf`.
        Loop => "loop",
        /// Advance through the active list in shuffled order (re-shuffling cleanly on wrap).
        Shuffle => "shuffle",
    }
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
        self.conf_name()
    }
}

conf_enum! {
    pub enum Hwdec {
        #[default]
        AutoSafe => "auto-safe",
        Off => "no",
    }
}

impl Hwdec {
    pub(crate) fn mpv_value(self) -> &'static str {
        self.conf_name()
    }
}

conf_enum! {
    pub enum SubLang {
        #[default]
        ZhHans => "zh-hans",
        ZhHant => "zh-hant",
        En => "en",
        Auto => "auto",
    }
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

conf_enum! {
    pub enum VideoWheel {
        #[default]
        Volume => "volume",
        Seek => "seek",
        Speed => "speed",
        None => "none",
    }
}

conf_enum! {
    /// Modifier-assisted wheel action (`Ctrl/⌘ + Wheel`, `Shift + Wheel`).
    pub enum WheelAction {
        #[default]
        Zoom => "zoom",
        Volume => "volume",
        Seek => "seek",
        Speed => "speed",
        None => "none",
    }
}

conf_enum! {
    /// Configurable mouse click action (middle-click, video double-click).
    pub enum MouseAction {
        None => "none",
        TogglePlayback => "toggle_playback",
        #[default]
        ToggleFullscreen => "toggle_fullscreen",
        ToggleMute => "toggle_mute",
        ToggleAlwaysOnTop => "toggle_always_on_top",
        OpenPalette => "open_palette",
        OpenFile => "open_file",
    }
}

conf_enum! {
    /// Configurable mouse side-button (Back / Forward) mapping.
    pub enum SideButtonsMode {
        #[default]
        MediaPrevNext => "media_prev_next",
        SeekStep => "seek_step",
        VolumeStep => "volume_step",
        None => "none",
    }
}

conf_enum! {
    pub enum PhotoDefault {
        #[default]
        Fit => "fit",
        Actual => "actual",
    }
}

conf_enum! {
    /// Supported auto-advance intervals for the photo slideshow.
    pub enum SlideshowInterval {
        Sec3 => "3s",
        #[default]
        Sec5 => "5s",
        Sec10 => "10s",
    }
}

impl SlideshowInterval {
    pub const ALL: &'static [Self] = &[Self::Sec3, Self::Sec5, Self::Sec10];

    pub const fn duration(self) -> Duration {
        Duration::from_secs(self.secs())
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

conf_enum! {
    /// Output image format for screenshots (`mpv screenshot-to-file`).
    pub enum ScreenshotFormat {
        #[default]
        Png => "png",
        Jpg => "jpg",
        Webp => "webp",
    }
}

impl ScreenshotFormat {
    pub const fn extension(self) -> &'static str {
        self.conf_name()
    }
}

conf_enum! {
    /// Viewport anchor for transient OSD pills and toasts.
    pub enum OsdAnchor {
        #[default]
        TopCenter => "top_center",
        TopLeft => "top_left",
        TopRight => "top_right",
        BottomCenter => "bottom_center",
    }
}

conf_enum! {
    /// Controls how mpv applies custom subtitle styling over ASS/SSA subtitles (`sub-ass-override`).
    pub enum AssOverride {
        #[default]
        No => "no",
        Scale => "scale",
        Force => "force",
        Strip => "strip",
    }
}

impl AssOverride {
    pub const fn mpv_value(self) -> &'static str {
        self.conf_name()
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

conf_enum! {
    /// Hardware/software video deinterlacing mode (`mpv deinterlace`).
    pub enum DeinterlaceMode {
        #[default]
        Auto => "auto",
        Yes => "yes",
        No => "no",
    }
}

impl DeinterlaceMode {
    pub const fn mpv_value(self) -> &'static str {
        self.conf_name()
    }
}

conf_enum! {
    /// Output speaker channel layout / downmix policy (`mpv audio-channels`).
    pub enum AudioChannelsMode {
        AutoSafe => "auto-safe",
        #[default]
        Stereo => "stereo",
        Mono => "mono",
        Surround51 => "5.1",
        Surround71 => "7.1",
    }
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
        self.conf_name()
    }
}

conf_enum! {
    /// Bitstream passthrough policy for Dolby & DTS codecs (`mpv audio-spdif`).
    pub enum AudioPassthroughMode {
        /// Decode all audio tracks to PCM in software (default).
        #[default]
        Off => "off",
        /// Pass through Dolby Digital (AC-3) and DTS bitstreams (S/PDIF & HDMI).
        Ac3Dts => "ac3_dts",
        /// Pass through all Dolby & DTS formats including E-AC-3, DTS-HD, and TrueHD (HDMI).
        All => "all",
    }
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

conf_enum! {
    /// Safe static FFmpeg `lavfi` audio processing presets (never interpolates user input).
    pub enum AudioEqPreset {
        #[default]
        Flat => "flat",
        Voice => "voice",
        BassBoost => "bass_boost",
        Cinema => "cinema",
        LateNight => "late_night",
    }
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

conf_enum! {
    /// Client self-update check and download policy.
    pub enum AutoUpdateMode {
        /// Automatically check on startup, download and verify in the background, and offer 1-click restart.
        #[default]
        AutoDownload => "auto",
        /// Automatically check on startup and notify when a newer release exists without pre-downloading.
        NotifyOnly => "notify",
        /// Disable automatic startup/periodic update checks (manual check in Settings still works).
        Off => "off",
    }
}

conf_enum! {
    /// Policy controlling the native window's topmost state.
    pub enum AlwaysOnTopMode {
        /// Never place the window above other applications.
        #[default]
        Never => "never",
        /// Keep the window above other applications regardless of playback state.
        Always => "always",
        /// Place the window above other applications only while timed media plays.
        WhilePlaying => "while_playing",
    }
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

conf_enum! {
    /// Single-tap increment used by `speed_up` / `speed_down` shortcuts.
    pub enum SpeedStep {
        #[default]
        Cents1 => "0.01",
        Cents5 => "0.05",
        Cents10 => "0.1",
        Cents25 => "0.25",
    }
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

conf_enum! {
    /// Temporary playback speed multiplier used by hold-Right and `hold_speed_boost`.
    pub enum HoldSpeedBoostRate {
        Two => "2x",
        TwoPointFive => "2.5x",
        #[default]
        Three => "3x",
    }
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

// Types defined by the library, photo and locale modules.
conf_enum!(impl SortBy { Name => "name", Modified => "modified", Size => "size", DateTaken => "date_taken" });
conf_enum!(impl SortOrder { Asc => "asc", Desc => "desc" });
conf_enum!(impl PhotoBackground { Dark => "dark", Light => "light", Checker => "checker" });
conf_enum!(impl AppLocale { System => "system", ZhHans => "zh-hans", En => "en" });
