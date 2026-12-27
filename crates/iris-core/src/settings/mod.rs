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
    preserved_unknown_entries, read_conf, sanitize_line_value, validate_conf_text,
};
use types::{ConfEnum, DEFAULT_AUDIO_DEVICE, DEFAULT_THEME_ID};

pub(crate) use parse::MAX_SETTINGS_FILE_BYTES;
pub(crate) use parse::sanitize_bounded_text;
pub use parse::sanitize_sub_font;
pub use types::{
    AlwaysOnTopMode, AssOverride, AudioChannelsMode, AudioEqPreset, AudioPassthroughMode,
    AutoUpdateMode, BOOST_MAX_VOLUME, DEFAULT_AUDIO_GAIN_DB, DEFAULT_AUDIO_MIX_DB,
    DEFAULT_DIRECTORY_WIDTH, DEFAULT_FULLSCREEN_HIDE_MS, DEFAULT_MAX_VOLUME,
    DEFAULT_SECONDARY_SUB_GAP, DEFAULT_SECONDARY_SUB_POS, DEFAULT_SUB_BACK_OPACITY,
    DEFAULT_SUB_BORDER_SIZE, DEFAULT_SUB_POS, DEFAULT_SUB_SCALE, DEFAULT_SUB_SHADOW_OFFSET,
    DEFAULT_WINDOW_SIZE, DeinterlaceMode, DockStyle, FitWindowToVideoPreference, FullscreenClock,
    HoldSpeedBoostRate, Hwdec, MAX_AUDIO_DELAY, MAX_AUDIO_GAIN_DB, MAX_AUDIO_MIX_DB,
    MAX_DIRECTORY_WIDTH, MAX_FULLSCREEN_HIDE_MS, MAX_SECONDARY_SUB_GAP, MAX_SPEED,
    MAX_SUB_BACK_OPACITY, MAX_SUB_BORDER_SIZE, MAX_SUB_DELAY, MAX_SUB_FONT_LEN, MAX_SUB_POS,
    MAX_SUB_SCALE, MAX_SUB_SHADOW_OFFSET, MAX_VIDEO_EQ, MIN_AUDIO_GAIN_DB, MIN_AUDIO_MIX_DB,
    MIN_DIRECTORY_WIDTH, MIN_FULLSCREEN_HIDE_MS, MIN_SECONDARY_SUB_GAP, MIN_SPEED,
    MIN_SUB_BACK_OPACITY, MIN_SUB_BORDER_SIZE, MIN_SUB_POS, MIN_SUB_SCALE, MIN_SUB_SHADOW_OFFSET,
    MouseAction, OnEof, OpenWindowSize, OsdAnchor, PhotoDefault, ScreenshotFormat, Side,
    SideButtonsMode, SidebarRowDensity, SlideshowInterval, SpeedStep, SubLang, TimelineVisibility,
    UiSize, VideoEqProfile, VideoWheel, WheelAction, WindowFrame, audio_swresample_opts,
    sub_back_color_hex,
};

#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    /// Which edge the directory sits on, docked and in the fullscreen popup.
    pub directory_side: Side,
    /// Width of the directory panel in logical pixels.
    pub directory_width: f32,
    /// Automatically size the directory width proportionally to viewport/screen width.
    pub directory_width_auto: bool,
    /// Whether the directory starts expanded in windowed mode.
    pub directory_open: bool,
    /// Row density for sidebar lists (`comfortable` = 2x large-cover rows, `compact` = 1x rows).
    pub sidebar_row_density: SidebarRowDensity,
    /// Reveal the collapsed sidebar on edge hover in windowed mode (fullscreen always enables it).
    pub windowed_edge_hover_sidebar: bool,
    /// Remember and restore the windowed dimensions, position, and mode across launches.
    pub remember_window_size: bool,
    pub window_width: Option<f32>,
    pub window_height: Option<f32>,
    pub window_x: Option<f32>,
    pub window_y: Option<f32>,
    pub window_maximized: bool,
    pub window_fullscreen: bool,
    pub volume: Option<f64>,
    /// Whether audio output is muted.
    pub muted: bool,
    pub speed: Option<f64>,
    /// Single-tap increment for `speed_up` / `speed_down` shortcuts (`0.01×`..`0.25×`).
    pub speed_step: SpeedStep,
    pub on_eof: OnEof,
    /// Seek step in seconds for Left / Right keys.
    pub seek_step: f64,
    pub hwdec: Hwdec,
    /// Resume videos from their last recorded position.
    pub resume_playback: bool,
    /// Always reuse the current window when opening new media from the file manager or
    /// File → Open instead of spawning a new window (dropping onto a window always replaces it).
    pub single_window: bool,
    /// Allow several windows to play video/audio at the same time. Off by default:
    /// starting or resuming timed playback in one window pauses siblings.
    pub simultaneous_playback: bool,
    /// Whether primary subtitles are visible (`mpv sub-visibility`).
    pub sub_visible: bool,
    pub sub_lang: SubLang,
    /// Subtitle font scale multiplier (mpv `sub-scale`).
    pub sub_scale: f64,
    /// Vertical subtitle position in percent (`0` top ..= `150`, mpv `sub-pos`).
    /// Values above 100% place subtitles below the video when a letterbox area exists.
    pub sub_pos: i64,
    /// Vertical position of the secondary subtitle slot in percent
    /// (`0` top ..= `150`, mpv `secondary-sub-pos`). Independent of `sub_pos`.
    pub secondary_sub_pos: i64,
    /// Place the secondary subtitle directly above the primary subtitle,
    /// following `sub_pos` instead of the independent `secondary_sub_pos`.
    pub secondary_sub_follow_primary: bool,
    /// Gap in percent points kept above the primary subtitle while
    /// `secondary_sub_follow_primary` is enabled.
    pub secondary_sub_gap: i64,
    /// Optional custom subtitle font family name (empty uses mpv default `sans-serif`).
    pub sub_font: String,
    /// Subtitle outline/border thickness (`0.0..=6.0`, mpv `sub-border-size`).
    pub sub_border_size: f64,
    /// Subtitle drop-shadow offset (`0.0..=4.0`, mpv `sub-shadow-offset`).
    pub sub_shadow_offset: f64,
    /// Subtitle background box opacity in percent (`0..=100`, mapped to mpv `sub-back-color`).
    pub sub_back_opacity: u8,
    /// How custom subtitle styling interacts with ASS/SSA scripts (`mpv sub-ass-override`).
    pub sub_ass_override: AssOverride,
    /// Video deinterlacing mode (`mpv deinterlace`).
    pub deinterlace: DeinterlaceMode,
    /// Audio channel layout downmix mode (`mpv audio-channels`).
    pub audio_channels: AudioChannelsMode,
    /// Dolby / DTS bitstream passthrough policy (`mpv audio-spdif`).
    pub audio_passthrough: AudioPassthroughMode,
    /// Normalize surround-to-stereo downmix to prevent clipping (`mpv audio-normalize-downmix`).
    pub audio_normalize_downmix: bool,
    /// Fold LFE (.1) channel into downmixed output (`libswresample lfe_mix_level`).
    pub audio_lfe_downmix: bool,
    /// Center-channel downmix level offset in dB (`-12.0..=+12.0`, `libswresample center_mix_level`).
    pub audio_center_mix_db: f64,
    /// Surround-channel downmix level offset in dB (`-12.0..=+12.0`, `libswresample surround_mix_level`).
    pub audio_surround_mix_db: f64,
    /// Static software audio gain in dB (`-12.0..=+12.0`, `lavfi=[volume=<dB>]`).
    pub audio_gain_db: f64,
    /// Safe static `lavfi` audio EQ / loudness preset (`mpv af`).
    pub audio_eq_preset: AudioEqPreset,
    /// Persistent global video equalizer values (`mpv brightness`, `contrast`,
    /// `saturation`, and `gamma`). Values are clamped to `-100..=100`.
    pub video_eq_brightness: i64,
    pub video_eq_contrast: i64,
    pub video_eq_saturation: i64,
    pub video_eq_gamma: i64,
    /// Mouse wheel action over the video viewport.
    pub video_wheel: VideoWheel,
    /// Action when scrolling with Ctrl (Windows) / Cmd (macOS) held.
    pub ctrl_wheel: WheelAction,
    /// Action when scrolling with Shift held.
    pub shift_wheel: WheelAction,
    /// Mouse middle-click action over the viewport.
    pub middle_click: MouseAction,
    /// Double-click action over video/audio viewport.
    pub video_double_click: MouseAction,
    /// Mouse side buttons (Back / Forward) action.
    pub side_buttons: SideButtonsMode,
    /// Single-click on the video viewport pauses / resumes playback.
    pub single_click_pause: bool,
    pub plugin_gestures: bool,
    /// Double-clicking a photo toggles 1:1 actual size (otherwise fullscreen).
    pub photo_double_click_actual: bool,
    /// Milliseconds of idle mouse before hiding fullscreen chrome.
    pub fullscreen_hide_ms: u64,
    /// Default view when opening a photo.
    pub photo_default: PhotoDefault,
    /// Directory sort criterion and direction.
    pub sort_by: SortBy,
    pub sort_order: SortOrder,
    /// Include subtitles when taking screenshots.
    pub screenshot_subs: bool,
    /// Output image format for screenshots (`png` / `jpg` / `webp`).
    pub screenshot_format: ScreenshotFormat,
    /// Optional custom screenshot save directory (empty uses platform Pictures/Desktop default).
    pub screenshot_dir: String,
    /// Automatically copy saved screenshots to the system clipboard.
    pub screenshot_copy_clipboard: bool,
    /// Keep window floating above other apps.
    pub always_on_top_mode: AlwaysOnTopMode,
    /// Show bottom thumbnail filmstrip when browsing photos.
    pub photo_filmstrip: bool,
    /// Photo canvas background (`dark` / `light` / `checker`).
    pub photo_background: PhotoBackground,
    /// Preserve zoom and pan transform when switching between photos.
    pub photo_keep_view: bool,
    /// Auto-advance interval for photo slideshows (`3s` / `5s` / `10s`).
    pub slideshow_interval: SlideshowInterval,
    /// Shuffle photo slideshow order.
    pub slideshow_shuffle: bool,
    /// Plugin IDs explicitly disabled by the user.
    pub disabled_plugins: Vec<String>,
    /// Release-build developer mode: shows local plugin dev-folder sideload and hot
    /// reload. Off by default; each sideload still goes through permission review.
    pub plugin_developer_mode: bool,
    /// Active workspace preset ID (`"default"`, built-in, custom slug, or `"plugin:<pid>"`).
    pub active_preset: String,
    /// Active UI visual theme ID (built-in or plugin-provided).
    pub theme_id: String,
    /// Window frame: standard titlebar or frameless. Plugin themes never change it.
    pub window_frame: WindowFrame,
    /// Bottom playback dock form (`standard`, `floating`).
    pub dock_style: DockStyle,
    /// Timeline visibility in the playback dock (`auto`, `always`, `never`).
    pub timeline_visibility: TimelineVisibility,
    /// Use a heat or loudness silhouette instead of the classic seek bar.
    pub timeline_curve: bool,
    /// Show frame-step (-1f/+1f) and idle A-B loop buttons directly on the playback dock.
    pub dock_precision_controls: bool,
    /// Fit windowed playback frame to the active video's display size and aspect ratio.
    pub fit_window_to_video: FitWindowToVideoPreference,
    /// Initial window / display size applied when opening a video.
    pub open_window_size: OpenWindowSize,
    /// Fit windowed music playback to a compact fixed-scale frame matching embedded cover aspect.
    pub music_fit_window: bool,
    /// Viewport anchor position for transient OSD and toast banners.
    pub osd_anchor: OsdAnchor,
    pub fullscreen_clock: FullscreenClock,
    /// Preferred audio output device name (`"auto"` by default).
    pub audio_device: String,
    /// Allow software volume gain up to 200% (`mpv volume-max`).
    pub volume_boost: bool,
    /// Preserve audio pitch when playback speed is not 1.0x (`mpv audio-pitch-correction`).
    pub audio_pitch_correction: bool,
    /// Global UI size: Small, Standard, Large, or XLarge.
    pub ui_size: UiSize,
    /// Optional custom UI font family name (empty uses built-in Space Grotesk).
    pub ui_font: String,
    /// Optional custom monospace font family name (empty uses built-in IBM Plex Mono).
    pub mono_font: String,
    /// Automatic client update check and background download policy.
    pub auto_update: AutoUpdateMode,
    /// UI language preference (`system`, `zh-hans`, or `en`).
    pub locale: AppLocale,
    /// Privacy mode: stops recording recent/progress history, hides history UI,
    /// and clears OS taskbar/recent-documents entries.
    pub privacy_mode: bool,
    /// Send a daily installation heartbeat when privacy and protection gates permit it.
    pub telemetry_enabled: bool,
    /// Include bounded, allowlisted error counters in telemetry.
    pub telemetry_errors: bool,
    /// Hold Right Arrow (300ms) while playing to engage temporary speed boost; short taps still seek forward.
    pub hold_right_speed_boost: bool,
    /// Temporary playback speed multiplier shared by hold-Right and the `hold_speed_boost` action.
    pub hold_speed_boost_rate: HoldSpeedBoostRate,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            directory_side: Side::Left,
            directory_width: DEFAULT_DIRECTORY_WIDTH,
            directory_width_auto: true,
            directory_open: false,
            sidebar_row_density: SidebarRowDensity::Comfortable,
            windowed_edge_hover_sidebar: false,
            remember_window_size: true,
            window_width: None,
            window_height: None,
            window_x: None,
            window_y: None,
            window_maximized: false,
            window_fullscreen: false,
            volume: None,
            muted: false,
            speed: None,
            speed_step: SpeedStep::Cents1,
            on_eof: OnEof::Pause,
            seek_step: 5.,
            hwdec: Hwdec::AutoSafe,
            resume_playback: true,
            single_window: false,
            simultaneous_playback: false,
            sub_visible: true,
            sub_lang: SubLang::ZhHans,
            sub_scale: DEFAULT_SUB_SCALE,
            sub_pos: DEFAULT_SUB_POS,
            secondary_sub_pos: DEFAULT_SECONDARY_SUB_POS,
            secondary_sub_follow_primary: false,
            secondary_sub_gap: DEFAULT_SECONDARY_SUB_GAP,
            sub_font: String::new(),
            sub_border_size: DEFAULT_SUB_BORDER_SIZE,
            sub_shadow_offset: DEFAULT_SUB_SHADOW_OFFSET,
            sub_back_opacity: DEFAULT_SUB_BACK_OPACITY,
            sub_ass_override: AssOverride::No,
            deinterlace: DeinterlaceMode::Auto,
            audio_channels: AudioChannelsMode::default(),
            audio_passthrough: AudioPassthroughMode::default(),
            audio_normalize_downmix: false,
            audio_lfe_downmix: false,
            audio_center_mix_db: DEFAULT_AUDIO_MIX_DB,
            audio_surround_mix_db: DEFAULT_AUDIO_MIX_DB,
            audio_gain_db: DEFAULT_AUDIO_GAIN_DB,
            audio_eq_preset: AudioEqPreset::Flat,
            video_eq_brightness: 0,
            video_eq_contrast: 0,
            video_eq_saturation: 0,
            video_eq_gamma: 0,
            video_wheel: VideoWheel::Volume,
            ctrl_wheel: WheelAction::Zoom,
            shift_wheel: WheelAction::Seek,
            middle_click: MouseAction::ToggleFullscreen,
            video_double_click: MouseAction::ToggleFullscreen,
            side_buttons: SideButtonsMode::MediaPrevNext,
            single_click_pause: true,
            plugin_gestures: true,
            photo_double_click_actual: true,
            fullscreen_hide_ms: DEFAULT_FULLSCREEN_HIDE_MS,
            photo_default: PhotoDefault::Fit,
            sort_by: SortBy::Name,
            sort_order: SortOrder::Asc,
            screenshot_subs: true,
            screenshot_format: ScreenshotFormat::Png,
            screenshot_dir: String::new(),
            screenshot_copy_clipboard: true,
            always_on_top_mode: AlwaysOnTopMode::Never,
            photo_filmstrip: true,
            photo_background: PhotoBackground::Dark,
            photo_keep_view: false,
            slideshow_interval: SlideshowInterval::Sec5,
            slideshow_shuffle: false,
            disabled_plugins: Vec::new(),
            plugin_developer_mode: false,
            active_preset: "default".into(),
            theme_id: DEFAULT_THEME_ID.into(),
            window_frame: WindowFrame::Standard,
            dock_style: DockStyle::Standard,
            timeline_visibility: TimelineVisibility::Auto,
            timeline_curve: true,
            dock_precision_controls: false,
            fit_window_to_video: FitWindowToVideoPreference::Off,
            open_window_size: OpenWindowSize::Default,
            music_fit_window: false,
            osd_anchor: OsdAnchor::TopCenter,
            fullscreen_clock: FullscreenClock::Off,
            audio_device: DEFAULT_AUDIO_DEVICE.into(),
            volume_boost: false,
            audio_pitch_correction: true,
            ui_size: UiSize::Standard,
            ui_font: String::new(),
            mono_font: String::new(),
            auto_update: AutoUpdateMode::AutoDownload,
            locale: AppLocale::System,
            privacy_mode: false,
            telemetry_enabled: true,
            telemetry_errors: true,
            hold_right_speed_boost: false,
            hold_speed_boost_rate: HoldSpeedBoostRate::Three,
        }
    }
}

/// Result of loading `settings.conf` with Fail-Closed write protection state.
#[derive(Clone, Debug, PartialEq)]
pub struct SettingsLoad {
    pub settings: Settings,
    pub write_guard: WriteGuard,
    pub error: Option<String>,
}

impl SettingsLoad {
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
            || SettingsLoad {
                settings: Self::default(),
                write_guard: WriteGuard::load_error(),
                error: Some("无法确定配置目录".into()),
            },
            |p| Self::load_from_checked(&p),
        )
    }

    pub fn load_from(path: &Path) -> Self {
        Self::load_from_checked(path).settings
    }

    pub fn load_from_checked(path: &Path) -> SettingsLoad {
        let s = Self::default();
        if crate::profile_restore::is_restore_pending(path) {
            log::warn!(
                "profile restore is pending for {}; blocking settings writes until restart",
                path.display()
            );
            return SettingsLoad {
                settings: s,
                write_guard: WriteGuard::restore_conflict(),
                error: Some("配置恢复等待重启完成".into()),
            };
        }
        let text = match read_conf(path) {
            Ok(text) => text,
            Err(e) => {
                log::warn!(
                    "reading settings from {} failed ({e}); keeping file intact and blocking writes",
                    path.display()
                );
                return SettingsLoad {
                    settings: s,
                    write_guard: WriteGuard::load_error(),
                    error: Some(format!("读取失败：{e}")),
                };
            }
        };
        let s = match Self::parse_conf_text(&text) {
            Ok(parsed) => parsed,
            Err(reason) => {
                log::warn!(
                    "parsing settings from {} failed ({reason}); keeping file intact and blocking writes",
                    path.display()
                );
                return SettingsLoad {
                    settings: s,
                    write_guard: WriteGuard::load_error(),
                    error: Some(reason),
                };
            }
        };
        // A newer file may be readable but impossible to rewrite losslessly.
        // Keep all understood settings (notably privacy mode) active in this case.
        let error = preserved_unknown_entries(&text).err();
        let write_guard = if let Some(reason) = error {
            log::warn!("blocking writes to settings.conf: {reason}");
            WriteGuard::load_error()
        } else {
            WriteGuard::default()
        };
        SettingsLoad {
            settings: s,
            write_guard,
            error: error.map(str::to_owned),
        }
    }

    /// A backup has no local file from which to carry unknown entries forward.
    pub(crate) fn parse_backup_conf_text(text: &str) -> Result<Self, String> {
        let parsed = Self::parse_conf_text(text)?;
        if !preserved_unknown_entries(text)?.is_empty() {
            return Err("backup contains unsupported settings".into());
        }
        Ok(parsed)
    }

    /// Portable imports must reject the same write-blocking values as a normal save.
    pub(crate) fn validate_persisted_bytes(bytes: &[u8]) -> Result<(), String> {
        if bytes.len() > MAX_SETTINGS_FILE_BYTES {
            return Err("settings.conf exceeds size limit".into());
        }
        let text = std::str::from_utf8(bytes)
            .map_err(|_| "settings.conf is not valid UTF-8".to_owned())?;
        validate_conf_text(text)?;
        preserved_unknown_entries(text)?;
        Ok(())
    }

    /// Validates and parses raw `settings.conf` text into a [`Settings`] value.
    pub fn parse_conf_text(text: &str) -> Result<Self, String> {
        validate_conf_text(text)?;
        let mut s = Self::default();
        for line in text.lines() {
            let line = line.trim_start();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some((k, v)) = line.split_once('=') else {
                continue;
            };
            let key = k.trim();
            if let Some(field) = FIELDS.iter().find(|f| f.key == key) {
                (field.load)(&mut s, parse::conf_value(key, v));
            }
        }
        Ok(s)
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
        let _guard = crate::profile_restore::guard_save(path)?;
        // Another window or version may have replaced the file since load.
        let existing = read_conf(path)?;
        fs_util::atomic_write(path, self.to_conf_text_preserving(&existing)?)
    }

    /// Render the exact bytes for either a regular save or a backup restore
    /// while keeping unknown fields from the version being replaced.
    pub fn to_conf_text_preserving(&self, existing: &str) -> std::io::Result<String> {
        if !Self::valid_screenshot_dir(&self.screenshot_dir) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "screenshot directory cannot be saved losslessly",
            ));
        }
        validate_conf_text(existing).map_err(|_| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "invalid settings.conf syntax",
            )
        })?;
        let unknown = preserved_unknown_entries(existing)
            .map_err(|reason| std::io::Error::new(std::io::ErrorKind::InvalidData, reason))?;
        let mut text = self.to_conf_text();
        for (key, value) in unknown {
            text.push_str(key);
            text.push_str(" = ");
            text.push_str(value);
            text.push('\n');
        }
        Ok(text)
    }
}

/// One `settings.conf` key: how its value is parsed into, and written from, [`Settings`].
/// `save` returns `None` to omit the line. Invalid values leave the current value unchanged
/// unless the field's `load` says otherwise.
struct Field {
    key: &'static str,
    load: fn(&mut Settings, &str),
    save: fn(&Settings) -> Option<String>,
}

macro_rules! field {
    ($name:ident: bool) => {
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
    ($name:ident: enum) => {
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
    ($name:ident: text or $default:expr) => {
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
                Some(if clean.is_empty() {
                    $default.to_owned()
                } else {
                    clean
                })
            },
        }
    };
    ($name:ident: opt_text max $max:expr) => {
        Field {
            key: stringify!($name),
            load: |s, v| {
                let clean = sanitize_line_value(v);
                if clean.len() <= $max {
                    s.$name = clean;
                }
            },
            save: |s| {
                let clean = sanitize_line_value(&s.$name);
                (!clean.is_empty() && clean.len() <= $max).then_some(clean)
            },
        }
    };
    ($name:ident: ids) => {
        Field {
            key: stringify!($name),
            load: |s, v| s.$name = v.split(',').filter_map(list_id).map(String::from).collect(),
            save: |s| join_id_list(&s.$name),
        }
    };
    ($name:ident: clamped_int $ty:ty, $min:expr, $max:expr) => {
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
    ($name:ident: clamped_float $ty:ty, $min:expr, $max:expr, default = $default:expr, fmt = $fmt:literal) => {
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
    ($name:ident: clamped_f64 $min:expr, $max:expr, default = $default:expr, fmt = $fmt:literal) => {
        field!($name: clamped_float f64, $min, $max, default = $default, fmt = $fmt)
    };
    ($name:ident: load = $load:expr, save = $save:expr) => {
        Field {
            key: stringify!($name),
            load: $load,
            save: $save,
        }
    };
}

/// Every persisted setting, in file order. A struct field missing here fails
/// `field_table_covers_every_settings_field`.
const FIELDS: &[Field] = &[
    field!(directory_side: enum),
    field!(directory_width: clamped_float f32, MIN_DIRECTORY_WIDTH, MAX_DIRECTORY_WIDTH, default = DEFAULT_DIRECTORY_WIDTH, fmt = "{:.0}"),
    field!(directory_width_auto: bool),
    field!(directory_open: bool),
    field!(sidebar_row_density: enum),
    field!(windowed_edge_hover_sidebar: bool),
    field!(remember_window_size: bool),
    field!(window_width:
        load = |s, v| s.window_width = parse_finite(v).filter(|w| WINDOW_WIDTH.contains(w)),
        save = |s| saved_window_size(s).map(|(w, _)| format!("{w:.0}"))),
    field!(window_height:
        load = |s, v| s.window_height = parse_finite(v).filter(|h| WINDOW_HEIGHT.contains(h)),
        save = |s| saved_window_size(s).map(|(_, h)| format!("{h:.0}"))),
    field!(window_x:
        load = |s, v| s.window_x = parse_finite(v).filter(|x| WINDOW_POS.contains(x)),
        save = |s| saved_window_pos(s).map(|(x, _)| format!("{x:.0}"))),
    field!(window_y:
        load = |s, v| s.window_y = parse_finite(v).filter(|y| WINDOW_POS.contains(y)),
        save = |s| saved_window_pos(s).map(|(_, y)| format!("{y:.0}"))),
    field!(window_maximized: bool),
    field!(window_fullscreen: bool),
    field!(volume:
        load = |s, v| s.volume = parse_finite(v).filter(|v| (0. ..=BOOST_MAX_VOLUME).contains(v)),
        save = |s| s.volume.filter(|v| v.is_finite()).map(|v| format!("{:.0}", v.clamp(0., BOOST_MAX_VOLUME)))),
    field!(muted: bool),
    field!(speed:
        load = |s, v| s.speed = parse_finite(v).filter(|v| (MIN_SPEED..=MAX_SPEED).contains(v)),
        save = |s| s.speed.filter(|v| v.is_finite()).map(|v| format!("{:.2}", v.clamp(MIN_SPEED, MAX_SPEED)))),
    field!(speed_step: enum),
    field!(on_eof: enum),
    field!(seek_step:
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
    }),
    field!(hwdec: enum),
    field!(resume_playback: bool),
    field!(single_window: bool),
    field!(simultaneous_playback: bool),
    field!(sub_visible: bool),
    field!(sub_lang: enum),
    field!(sub_scale: clamped_f64 MIN_SUB_SCALE, MAX_SUB_SCALE, default = DEFAULT_SUB_SCALE, fmt = "{:.2}"),
    field!(sub_pos: clamped_int i64, MIN_SUB_POS, MAX_SUB_POS),
    field!(secondary_sub_pos: clamped_int i64, MIN_SUB_POS, MAX_SUB_POS),
    field!(secondary_sub_follow_primary: bool),
    field!(secondary_sub_gap: clamped_int i64, MIN_SECONDARY_SUB_GAP, MAX_SECONDARY_SUB_GAP),
    field!(sub_font:
    load = |s, v| {
        s.sub_font = sanitize_sub_font(v);
    },
    save = |s| {
        let clean = sanitize_sub_font(&s.sub_font);
        (!clean.is_empty()).then_some(clean)
    }),
    field!(sub_border_size: clamped_f64 MIN_SUB_BORDER_SIZE, MAX_SUB_BORDER_SIZE, default = DEFAULT_SUB_BORDER_SIZE, fmt = "{:.2}"),
    field!(sub_shadow_offset: clamped_f64 MIN_SUB_SHADOW_OFFSET, MAX_SUB_SHADOW_OFFSET, default = DEFAULT_SUB_SHADOW_OFFSET, fmt = "{:.2}"),
    field!(sub_back_opacity:
        load = |s, v| {
            if let Ok(op) = v.parse::<i64>() {
                s.sub_back_opacity =
                    op.clamp(i64::from(MIN_SUB_BACK_OPACITY), i64::from(MAX_SUB_BACK_OPACITY)) as u8;
            }
        },
        save = |s| Some(s.sub_back_opacity.clamp(MIN_SUB_BACK_OPACITY, MAX_SUB_BACK_OPACITY).to_string())),
    field!(sub_ass_override: enum),
    field!(deinterlace: enum),
    field!(audio_channels: enum),
    field!(audio_passthrough: enum),
    field!(audio_normalize_downmix: bool),
    field!(audio_lfe_downmix: bool),
    field!(audio_center_mix_db: clamped_f64 MIN_AUDIO_MIX_DB, MAX_AUDIO_MIX_DB, default = DEFAULT_AUDIO_MIX_DB, fmt = "{:.1}"),
    field!(audio_surround_mix_db: clamped_f64 MIN_AUDIO_MIX_DB, MAX_AUDIO_MIX_DB, default = DEFAULT_AUDIO_MIX_DB, fmt = "{:.1}"),
    field!(audio_gain_db: clamped_f64 MIN_AUDIO_GAIN_DB, MAX_AUDIO_GAIN_DB, default = DEFAULT_AUDIO_GAIN_DB, fmt = "{:.1}"),
    field!(audio_eq_preset: enum),
    field!(video_eq_brightness: clamped_int i64, -MAX_VIDEO_EQ, MAX_VIDEO_EQ),
    field!(video_eq_contrast: clamped_int i64, -MAX_VIDEO_EQ, MAX_VIDEO_EQ),
    field!(video_eq_saturation: clamped_int i64, -MAX_VIDEO_EQ, MAX_VIDEO_EQ),
    field!(video_eq_gamma: clamped_int i64, -MAX_VIDEO_EQ, MAX_VIDEO_EQ),
    field!(video_wheel: enum),
    field!(ctrl_wheel: enum),
    field!(shift_wheel: enum),
    field!(middle_click: enum),
    field!(video_double_click: enum),
    field!(side_buttons: enum),
    field!(single_click_pause: bool),
    field!(plugin_gestures: bool),
    field!(photo_double_click_actual: bool),
    field!(fullscreen_hide_ms: clamped_int u64, MIN_FULLSCREEN_HIDE_MS, MAX_FULLSCREEN_HIDE_MS),
    field!(photo_default: enum),
    field!(sort_by: enum),
    field!(sort_order: enum),
    field!(screenshot_subs: bool),
    field!(screenshot_format: enum),
    Field {
        key: "screenshot_dir",
        load: |s, dir| {
            if Settings::valid_screenshot_dir(dir) {
                dir.clone_into(&mut s.screenshot_dir);
            }
        },
        save: |s| {
            (!s.screenshot_dir.is_empty() && Settings::valid_screenshot_dir(&s.screenshot_dir))
                .then(|| s.screenshot_dir.clone())
        },
    },
    field!(screenshot_copy_clipboard: bool),
    field!(always_on_top_mode: enum),
    field!(photo_filmstrip: bool),
    field!(photo_background: enum),
    field!(photo_keep_view: bool),
    field!(slideshow_interval: enum),
    field!(slideshow_shuffle: bool),
    field!(disabled_plugins: ids),
    field!(plugin_developer_mode: bool),
    field!(active_preset: text or "default"),
    field!(theme_id: text or DEFAULT_THEME_ID),
    field!(window_frame: enum),
    field!(dock_style: enum),
    field!(timeline_visibility: enum),
    field!(timeline_curve: bool),
    field!(dock_precision_controls: bool),
    field!(fit_window_to_video: enum),
    field!(open_window_size: enum),
    field!(music_fit_window: bool),
    field!(osd_anchor: enum),
    field!(fullscreen_clock: enum),
    field!(audio_device: text or DEFAULT_AUDIO_DEVICE),
    field!(volume_boost: bool),
    field!(audio_pitch_correction: bool),
    field!(ui_size: enum),
    field!(ui_font: opt_text max 128),
    field!(mono_font: opt_text max 128),
    field!(auto_update: enum),
    field!(locale: enum),
    field!(privacy_mode: bool),
    field!(telemetry_enabled: bool),
    field!(telemetry_errors: bool),
    field!(hold_right_speed_boost: bool),
    field!(hold_speed_boost_rate: enum),
];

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
        FitWindowToVideoPreference, HoldSpeedBoostRate, Hwdec, MAX_AUDIO_GAIN_DB, MAX_AUDIO_MIX_DB,
        MAX_DIRECTORY_WIDTH, MAX_SECONDARY_SUB_GAP, MAX_SUB_BACK_OPACITY, MAX_SUB_BORDER_SIZE,
        MAX_SUB_FONT_LEN, MAX_SUB_POS, MAX_SUB_SHADOW_OFFSET, MAX_VIDEO_EQ, MIN_AUDIO_GAIN_DB,
        MIN_AUDIO_MIX_DB, MIN_SECONDARY_SUB_GAP, MIN_SUB_BACK_OPACITY, MIN_SUB_BORDER_SIZE,
        MIN_SUB_POS, MIN_SUB_SHADOW_OFFSET, MouseAction, OnEof, OpenWindowSize, OsdAnchor,
        PhotoBackground, PhotoDefault, ScreenshotFormat, Settings, Side, SideButtonsMode,
        SidebarRowDensity, SlideshowInterval, SpeedStep, SubLang, TimelineVisibility, UiSize,
        VideoEqProfile, VideoWheel, WheelAction, WindowFrame, audio_swresample_opts,
        sanitize_sub_font, sub_back_color_hex,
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
        fn written<T: ConfEnum + std::fmt::Debug>(variants: &[T]) {
            for v in variants {
                assert!(!v.conf_name().is_empty(), "{v:?} has no conf name");
                assert_eq!(T::from_conf(v.conf_name()), Some(*v));
            }
        }
        written(&[Side::Left, Side::Right]);
        written(&[SidebarRowDensity::Compact, SidebarRowDensity::Comfortable]);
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
        written(&[
            OnEof::Pause,
            OnEof::Next,
            OnEof::RepeatAll,
            OnEof::Loop,
            OnEof::Shuffle,
        ]);
        let unknown_eof = Settings::parse_conf_text("on_eof = unknown_mode\n").unwrap();
        assert_eq!(unknown_eof.on_eof, OnEof::Pause);
        written(&[Hwdec::AutoSafe, Hwdec::Off]);
        written(&[SubLang::ZhHans, SubLang::ZhHant, SubLang::En, SubLang::Auto]);
        written(&[
            VideoWheel::Volume,
            VideoWheel::Seek,
            VideoWheel::Speed,
            VideoWheel::None,
        ]);
        written(&[
            WheelAction::Zoom,
            WheelAction::Volume,
            WheelAction::Seek,
            WheelAction::Speed,
            WheelAction::None,
        ]);
        written(&[
            MouseAction::None,
            MouseAction::TogglePlayback,
            MouseAction::ToggleFullscreen,
            MouseAction::ToggleMute,
            MouseAction::ToggleAlwaysOnTop,
            MouseAction::OpenPalette,
            MouseAction::OpenFile,
        ]);
        written(&[PhotoDefault::Fit, PhotoDefault::Actual]);
        written(&PhotoBackground::ALL);
        written(SlideshowInterval::ALL);
        assert_eq!(PhotoBackground::from_conf("sepia"), None);
        assert_eq!(SlideshowInterval::from_conf("15s"), None);
        written(&[
            ScreenshotFormat::Png,
            ScreenshotFormat::Jpg,
            ScreenshotFormat::Webp,
        ]);
        written(&[
            SortBy::Name,
            SortBy::Modified,
            SortBy::Size,
            SortBy::DateTaken,
        ]);
        written(&[SortOrder::Asc, SortOrder::Desc]);
        written(&[
            AutoUpdateMode::AutoDownload,
            AutoUpdateMode::NotifyOnly,
            AutoUpdateMode::Off,
        ]);
        written(&[
            AssOverride::No,
            AssOverride::Scale,
            AssOverride::Force,
            AssOverride::Strip,
        ]);
        written(&[
            DeinterlaceMode::Auto,
            DeinterlaceMode::Yes,
            DeinterlaceMode::No,
        ]);
        written(&AudioChannelsMode::ALL);
        assert_eq!(AudioChannelsMode::Surround51.conf_name(), "5.1");
        assert_eq!(AudioChannelsMode::Surround71.conf_name(), "7.1");
        assert_eq!(
            AudioChannelsMode::Surround51.mpv_value(),
            AudioChannelsMode::Surround51.conf_name()
        );
        assert_eq!(
            AudioChannelsMode::Surround71.mpv_value(),
            AudioChannelsMode::Surround71.conf_name()
        );
        written(&AudioPassthroughMode::ALL);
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
        written(&[
            AudioEqPreset::Flat,
            AudioEqPreset::Voice,
            AudioEqPreset::BassBoost,
            AudioEqPreset::Cinema,
            AudioEqPreset::LateNight,
        ]);
        written(&[AppLocale::System, AppLocale::ZhHans, AppLocale::En]);
        written(&HoldSpeedBoostRate::ALL);
        written(&SpeedStep::ALL);
        assert_eq!(SpeedStep::default(), SpeedStep::Cents1);
        assert_eq!(SpeedStep::Cents10.cents(), 10);
        assert_eq!(SpeedStep::from_conf("0.5"), None);
        assert_eq!(HoldSpeedBoostRate::default(), HoldSpeedBoostRate::Three);
        assert_eq!(HoldSpeedBoostRate::Two.multiplier(), 2.0);
        assert_eq!(HoldSpeedBoostRate::TwoPointFive.multiplier(), 2.5);
        assert_eq!(HoldSpeedBoostRate::Three.multiplier(), 3.0);
        assert_eq!(HoldSpeedBoostRate::from_conf("4x"), None);
        written(&[WindowFrame::Standard, WindowFrame::Frameless]);
        written(&[DockStyle::Standard, DockStyle::Floating]);
        written(&[
            FitWindowToVideoPreference::On,
            FitWindowToVideoPreference::Off,
        ]);
        written(&OpenWindowSize::ALL);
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
        // Written spellings stay aligned with mpv values.
        assert_eq!(Hwdec::Off.conf_name(), Hwdec::Off.mpv_value());
        assert_eq!(Hwdec::AutoSafe.conf_name(), Hwdec::AutoSafe.mpv_value());
        assert_eq!(
            AssOverride::Force.conf_name(),
            AssOverride::Force.mpv_value()
        );
        assert_eq!(
            DeinterlaceMode::Auto.conf_name(),
            DeinterlaceMode::Auto.mpv_value()
        );
        assert_eq!(
            AudioChannelsMode::AutoSafe.conf_name(),
            AudioChannelsMode::AutoSafe.mpv_value()
        );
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
    }

    #[test]
    fn sub_font_sanitization_back_color_audio_eq_and_video_eq_profiles_enforce_invariants() {
        // Control chars, bidi overrides, BOM, and >128 UTF-8 byte inputs are stripped/truncated safely.
        assert_eq!(
            sanitize_sub_font("  \u{FEFF}Arial\u{202E}\n\r\t\0 Bold\u{2066}  "),
            "Arial Bold"
        );
        let overlong = "思源黑体".repeat(40);
        let truncated = sanitize_sub_font(&overlong);
        assert!(truncated.len() <= MAX_SUB_FONT_LEN);
        assert!(truncated.starts_with("思源黑体"));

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
