//! User settings, kept in a small `key = value` file:
//! macOS `~/Library/Application Support/Iris/settings.conf`,
//! Windows `%APPDATA%\Iris\settings.conf`. `IRIS_SETTINGS` overrides the path.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::fs_util;
use crate::library::{SortBy, SortOrder};

pub const MIN_SPEED: f64 = 0.25;
pub const MAX_SPEED: f64 = 4.0;

pub const DEFAULT_SUB_SCALE: f64 = 1.0;
pub const MIN_SUB_SCALE: f64 = 0.5;
pub const MAX_SUB_SCALE: f64 = 2.5;

pub const DEFAULT_FULLSCREEN_HIDE_MS: u64 = 2000;
pub const MIN_FULLSCREEN_HIDE_MS: u64 = 1000;
pub const MAX_FULLSCREEN_HIDE_MS: u64 = 10_000;

pub const DEFAULT_DIRECTORY_WIDTH: f32 = 288.;
pub const MIN_DIRECTORY_WIDTH: f32 = 220.;
pub const MAX_DIRECTORY_WIDTH: f32 = 520.;

pub const DEFAULT_UI_FONT_SCALE: f32 = 1.0;

const DEFAULT_THEME_ID: &str = "graphite";
const DEFAULT_PRESET_ID: &str = "default";
const DEFAULT_AUDIO_DEVICE: &str = "auto";
pub const MIN_UI_FONT_SCALE: f32 = 0.85;
pub const MAX_UI_FONT_SCALE: f32 = 1.35;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Side {
    #[default]
    Left,
    Right,
}

/// What happens when a video reaches its end.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OnEof {
    /// Stay on the last frame (Space replays from start).
    #[default]
    Pause,
    /// Advance to the next item in the filtered directory.
    Next,
    /// Loop the current video seamlessly.
    Loop,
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
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VideoWheel {
    #[default]
    Volume,
    None,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PhotoDefault {
    #[default]
    Fit,
    Actual,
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

#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    /// Which edge the directory sits on, docked and in the fullscreen popup.
    pub directory_side: Side,
    /// Width of the directory panel in logical pixels.
    pub directory_width: f32,
    /// Whether the directory starts expanded in windowed mode.
    pub directory_open: bool,
    /// Remember and restore the windowed dimensions across launches.
    pub remember_window_size: bool,
    pub window_width: Option<f32>,
    pub window_height: Option<f32>,
    pub volume: Option<f64>,
    pub speed: Option<f64>,
    /// Restore the last playback speed on launch (otherwise start at 1.0x).
    pub remember_speed: bool,
    pub on_eof: OnEof,
    /// Seek step in seconds for Left / Right keys.
    pub seek_step: f64,
    pub hwdec: Hwdec,
    /// Resume videos from their last recorded position.
    pub resume_playback: bool,
    pub sub_lang: SubLang,
    /// Subtitle font scale multiplier (mpv `sub-scale`).
    pub sub_scale: f64,
    /// Mouse wheel action over the video viewport.
    pub video_wheel: VideoWheel,
    /// Single-click on the video viewport pauses / resumes playback.
    pub single_click_pause: bool,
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
    /// Keep window floating above other apps.
    pub always_on_top: bool,
    /// Show bottom thumbnail filmstrip when browsing photos.
    pub photo_filmstrip: bool,
    /// Plugin IDs explicitly disabled by the user.
    pub disabled_plugins: Vec<String>,
    /// Active UI color/chrome theme ID (built-in or plugin-provided).
    pub theme_id: String,
    /// Active workspace layout/scene preset ID.
    pub active_preset: String,
    /// Render the control bar as a floating dock even in windowed mode.
    pub floating_dock: bool,
    /// Show media resolution and codec metadata in the titlebar.
    pub show_titlebar_meta: bool,
    /// Prefer compact control bar density.
    pub compact_controls: bool,
    /// Built-in dock button IDs hidden from the control bar.
    pub hidden_dock_buttons: Vec<String>,
    /// Preferred audio output device name (`"auto"` by default).
    pub audio_device: String,
    /// Global UI typography & control height scale multiplier (`0.85`..=`1.35`).
    pub ui_font_scale: f32,
    /// Automatic client update check and background download policy.
    pub auto_update: AutoUpdateMode,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            directory_side: Side::Left,
            directory_width: DEFAULT_DIRECTORY_WIDTH,
            directory_open: true,
            remember_window_size: true,
            window_width: None,
            window_height: None,
            volume: None,
            speed: None,
            remember_speed: true,
            on_eof: OnEof::Pause,
            seek_step: 5.,
            hwdec: Hwdec::AutoSafe,
            resume_playback: true,
            sub_lang: SubLang::ZhHans,
            sub_scale: DEFAULT_SUB_SCALE,
            video_wheel: VideoWheel::Volume,
            single_click_pause: true,
            photo_double_click_actual: true,
            fullscreen_hide_ms: DEFAULT_FULLSCREEN_HIDE_MS,
            photo_default: PhotoDefault::Fit,
            sort_by: SortBy::Name,
            sort_order: SortOrder::Asc,
            screenshot_subs: true,
            always_on_top: false,
            photo_filmstrip: true,
            disabled_plugins: Vec::new(),
            theme_id: DEFAULT_THEME_ID.into(),
            active_preset: DEFAULT_PRESET_ID.into(),
            floating_dock: false,
            show_titlebar_meta: true,
            compact_controls: false,
            hidden_dock_buttons: Vec::new(),
            audio_device: DEFAULT_AUDIO_DEVICE.into(),
            ui_font_scale: DEFAULT_UI_FONT_SCALE,
            auto_update: AutoUpdateMode::AutoDownload,
        }
    }
}

pub fn path() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("IRIS_SETTINGS") {
        return Some(PathBuf::from(p));
    }
    fs_util::data_dir().map(|d| d.join("settings.conf"))
}

pub fn data_dir() -> Option<PathBuf> {
    fs_util::data_dir()
}

impl Settings {
    pub fn load() -> Self {
        path().map(|p| Self::load_from(&p)).unwrap_or_default()
    }

    /// Lenient read for callers that never write the result back: any read
    /// failure yields defaults. Writers must use [`Self::try_load_from`].
    pub fn load_from(path: &Path) -> Self {
        Self::try_load_from(path).unwrap_or_else(|e| {
            log::warn!(
                "reading settings from {} failed ({e}); using defaults",
                path.display()
            );
            Self::default()
        })
    }

    /// A missing file yields defaults. Any other read failure (non-UTF-8 text,
    /// permissions, a lasting sharing violation) is returned so the caller can
    /// run on defaults without ever writing them back over the original file.
    pub fn try_load_from(path: &Path) -> std::io::Result<Self> {
        let mut s = Self::default();
        let text = match fs_util::retry_sharing_violation(|| std::fs::read_to_string(path)) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(s),
            Err(e) => return Err(e),
        };
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some((k, v)) = line.split_once('=') else {
                continue;
            };
            // Unknown keys, including the legacy network keys (`proxy_mode`, `proxy_url`,
            // `fake_ip_doh_fallback`, `doh_resolvers`) of older files, are ignored.
            if let Some(field) = FIELDS.iter().find(|f| f.key == k.trim()) {
                (field.load)(&mut s, v.trim());
            }
        }
        Ok(s)
    }

    pub fn save(&self) {
        let Some(p) = path() else { return };
        if let Err(e) = self.save_to(&p) {
            log::error!("saving settings to {} failed: {e}", p.display());
        }
    }

    pub fn save_to(&self, path: &Path) -> std::io::Result<()> {
        let mut text = String::new();
        for field in FIELDS {
            if let Some(value) = (field.save)(self) {
                text.push_str(field.key);
                text.push_str(" = ");
                text.push_str(&value);
                text.push('\n');
            }
        }
        for (key, value) in preserved_unknown_entries(path)? {
            text.push_str(&key);
            text.push_str(" = ");
            text.push_str(&value);
            text.push('\n');
        }
        fs_util::atomic_write(path, &text)
    }
}

const RETIRED_KEYS: &[&str] = &[
    "proxy_mode",
    "proxy_url",
    "fake_ip_doh_fallback",
    "doh_resolvers",
];

fn is_valid_unknown_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 128
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

/// Fails when an existing file cannot be read, so `save_to` never replaces a
/// file whose unknown keys it could not carry over.
fn preserved_unknown_entries(path: &Path) -> std::io::Result<Vec<(String, String)>> {
    const MAX_UNKNOWN_ENTRIES: usize = 256;
    const MAX_UNKNOWN_VALUE_BYTES: usize = 4096;
    let existing = match fs_util::retry_sharing_violation(|| std::fs::read_to_string(path)) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let mut entries: Vec<(String, String)> = Vec::new();
    for line in existing.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((raw_k, raw_v)) = line.split_once('=') else {
            continue;
        };
        let key = raw_k.trim();
        if !is_valid_unknown_key(key)
            || FIELDS.iter().any(|f| f.key == key)
            || RETIRED_KEYS.contains(&key)
        {
            continue;
        }
        let value = sanitize_line_value(raw_v);
        if value.len() > MAX_UNKNOWN_VALUE_BYTES {
            continue;
        }
        if let Some((_, slot)) = entries.iter_mut().find(|(k, _)| k == key) {
            *slot = value;
        } else if entries.len() < MAX_UNKNOWN_ENTRIES {
            entries.push((key.to_owned(), value));
        }
    }
    Ok(entries)
}

/// Conf-file spelling of an enum setting. Every listed name is accepted on load;
/// the first name listed for a variant is the one written.
trait ConfEnum: Copy + PartialEq + 'static {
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

impl ConfEnum for OnEof {
    const NAMES: &'static [(&'static str, Self)] = &[
        ("pause", OnEof::Pause),
        ("next", OnEof::Next),
        ("loop", OnEof::Loop),
    ];
}

impl ConfEnum for Hwdec {
    const NAMES: &'static [(&'static str, Self)] = &[
        ("auto-safe", Hwdec::AutoSafe),
        ("no", Hwdec::Off),
        ("off", Hwdec::Off),
    ];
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
    const NAMES: &'static [(&'static str, Self)] =
        &[("volume", VideoWheel::Volume), ("none", VideoWheel::None)];
}

impl ConfEnum for PhotoDefault {
    const NAMES: &'static [(&'static str, Self)] =
        &[("fit", PhotoDefault::Fit), ("actual", PhotoDefault::Actual)];
}

impl ConfEnum for SortBy {
    const NAMES: &'static [(&'static str, Self)] = &[
        ("name", SortBy::Name),
        ("modified", SortBy::Modified),
        ("size", SortBy::Size),
    ];
}

impl ConfEnum for SortOrder {
    const NAMES: &'static [(&'static str, Self)] =
        &[("asc", SortOrder::Asc), ("desc", SortOrder::Desc)];
}

impl ConfEnum for AutoUpdateMode {
    const NAMES: &'static [(&'static str, Self)] = &[
        ("auto", AutoUpdateMode::AutoDownload),
        ("auto_download", AutoUpdateMode::AutoDownload),
        ("notify", AutoUpdateMode::NotifyOnly),
        ("notify_only", AutoUpdateMode::NotifyOnly),
        ("off", AutoUpdateMode::Off),
        ("false", AutoUpdateMode::Off),
        ("disabled", AutoUpdateMode::Off),
    ];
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
    ($name:ident: ids) => {
        Field {
            key: stringify!($name),
            load: |s, v| s.$name = v.split(',').filter_map(list_id).map(String::from).collect(),
            save: |s| join_id_list(&s.$name),
        }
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
    field!(directory_width:
    load = |s, v| {
        if let Some(w) = parse_finite::<f32>(v) {
            s.directory_width = w.clamp(MIN_DIRECTORY_WIDTH, MAX_DIRECTORY_WIDTH);
        }
    },
    save = |s| Some(format!(
        "{:.0}",
        s.directory_width.clamp(MIN_DIRECTORY_WIDTH, MAX_DIRECTORY_WIDTH)
    ))),
    field!(directory_open: bool),
    field!(remember_window_size: bool),
    field!(window_width:
        load = |s, v| s.window_width = parse_finite(v).filter(|w| WINDOW_WIDTH.contains(w)),
        save = |s| saved_window_size(s).map(|(w, _)| format!("{w:.0}"))),
    field!(window_height:
        load = |s, v| s.window_height = parse_finite(v).filter(|h| WINDOW_HEIGHT.contains(h)),
        save = |s| saved_window_size(s).map(|(_, h)| format!("{h:.0}"))),
    field!(volume:
        load = |s, v| s.volume = parse_finite(v).filter(|v| (0. ..=100.).contains(v)),
        save = |s| s.volume.filter(|v| v.is_finite()).map(|v| format!("{:.0}", v.clamp(0., 100.)))),
    field!(speed:
        load = |s, v| s.speed = parse_finite(v).filter(|v| (MIN_SPEED..=MAX_SPEED).contains(v)),
        save = |s| s.speed.filter(|v| v.is_finite()).map(|v| format!("{:.2}", v.clamp(MIN_SPEED, MAX_SPEED)))),
    field!(remember_speed: bool),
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
    field!(sub_lang: enum),
    field!(sub_scale:
        load = |s, v| {
            if let Some(scale) = parse_finite::<f64>(v) {
                s.sub_scale = scale.clamp(MIN_SUB_SCALE, MAX_SUB_SCALE);
            }
        },
        save = |s| Some(format!("{:.2}", s.sub_scale.clamp(MIN_SUB_SCALE, MAX_SUB_SCALE)))),
    field!(video_wheel: enum),
    field!(single_click_pause: bool),
    field!(photo_double_click_actual: bool),
    field!(fullscreen_hide_ms:
        load = |s, v| {
            if let Ok(ms) = v.parse::<u64>() {
                s.fullscreen_hide_ms = ms.clamp(MIN_FULLSCREEN_HIDE_MS, MAX_FULLSCREEN_HIDE_MS);
            }
        },
        save = |s| Some(s.fullscreen_hide_ms.clamp(MIN_FULLSCREEN_HIDE_MS, MAX_FULLSCREEN_HIDE_MS).to_string())),
    field!(photo_default: enum),
    field!(sort_by: enum),
    field!(sort_order: enum),
    field!(screenshot_subs: bool),
    field!(always_on_top: bool),
    field!(photo_filmstrip: bool),
    field!(disabled_plugins: ids),
    field!(theme_id: text or DEFAULT_THEME_ID),
    field!(active_preset: text or DEFAULT_PRESET_ID),
    field!(floating_dock: bool),
    field!(show_titlebar_meta: bool),
    field!(compact_controls: bool),
    field!(hidden_dock_buttons: ids),
    field!(audio_device: text or DEFAULT_AUDIO_DEVICE),
    field!(ui_font_scale:
    load = |s, v| {
        if let Some(scale) = parse_finite::<f32>(v) {
            s.ui_font_scale = scale.clamp(MIN_UI_FONT_SCALE, MAX_UI_FONT_SCALE);
        }
    },
    save = |s| {
        let scale = if s.ui_font_scale.is_finite() {
            s.ui_font_scale.clamp(MIN_UI_FONT_SCALE, MAX_UI_FONT_SCALE)
        } else {
            DEFAULT_UI_FONT_SCALE
        };
        Some(format!("{scale:.2}"))
    }),
    field!(auto_update: enum),
];

const WINDOW_WIDTH: std::ops::RangeInclusive<f32> = 480. ..=7680.;
const WINDOW_HEIGHT: std::ops::RangeInclusive<f32> = 300. ..=4320.;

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

fn parse_finite<T: std::str::FromStr + Into<f64> + Copy>(v: &str) -> Option<T> {
    v.parse::<T>().ok().filter(|x| (*x).into().is_finite())
}

fn list_id(id: &str) -> Option<&str> {
    if id.contains(',') || id.chars().any(char::is_control) {
        return None;
    }
    let id = id.trim();
    (!id.is_empty()).then_some(id)
}

fn join_id_list(ids: &[String]) -> Option<String> {
    let ids: Vec<&str> = ids.iter().filter_map(|id| list_id(id)).collect();
    (!ids.is_empty()).then(|| ids.join(","))
}

fn sanitize_line_value(v: &str) -> String {
    v.chars()
        .filter(|c| !c.is_control())
        .collect::<String>()
        .trim()
        .to_string()
}

fn parse_bool(v: &str) -> Option<bool> {
    match v {
        "true" | "1" | "yes" | "on" => Some(true),
        "false" | "0" | "no" | "off" => Some(false),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::{
        AutoUpdateMode, ConfEnum, DEFAULT_UI_FONT_SCALE, FIELDS, Hwdec, MAX_DIRECTORY_WIDTH,
        MAX_UI_FONT_SCALE, OnEof, PhotoDefault, Settings, Side, SubLang, VideoWheel,
    };
    use crate::library::{SortBy, SortOrder};

    #[test]
    fn settings_roundtrip_and_clamps_invalid_values() {
        let dir = crate::test_util::TestDir::new("settings");
        let file = dir.join("settings.conf");

        let custom = Settings {
            directory_side: Side::Right,
            directory_width: 360.,
            directory_open: false,
            remember_window_size: false,
            window_width: Some(1600.),
            window_height: Some(980.),
            volume: Some(72.),
            speed: Some(1.5),
            remember_speed: false,
            on_eof: OnEof::Next,
            seek_step: 10.,
            hwdec: Hwdec::Off,
            resume_playback: false,
            sub_lang: SubLang::En,
            sub_scale: 1.25,
            video_wheel: VideoWheel::None,
            single_click_pause: false,
            photo_double_click_actual: false,
            fullscreen_hide_ms: 3000,
            photo_default: PhotoDefault::Actual,
            sort_by: SortBy::Modified,
            sort_order: SortOrder::Desc,
            screenshot_subs: false,
            always_on_top: true,
            photo_filmstrip: false,
            disabled_plugins: vec!["foo".into(), "bar".into()],
            theme_id: "oled".into(),
            active_preset: "cinema".into(),
            floating_dock: true,
            show_titlebar_meta: false,
            compact_controls: true,
            hidden_dock_buttons: vec!["screenshot".into(), "loop".into()],
            audio_device: "coreaudio/BuiltInSpeakerDevice".into(),
            ui_font_scale: 1.15,
            auto_update: AutoUpdateMode::NotifyOnly,
        };
        custom.save_to(&file).unwrap();
        let loaded = Settings::load_from(&file);
        assert_eq!(loaded, custom);

        std::fs::write(
            &file,
            "directory_width = 9999\nfullscreen_hide_ms = 50\nsub_scale = NaN\nvolume = 180\ntheme_id =   \naudio_device = \nui_font_scale = 9.5\nproxy_mode = custom\nproxy_url = socks5://127.0.0.1:7890\nfake_ip_doh_fallback = true\ndoh_resolvers = 1.1.1.1,8.8.8.8\n",
        )
        .unwrap();
        let clamped = Settings::load_from(&file);
        assert_eq!(clamped.directory_width, MAX_DIRECTORY_WIDTH);
        assert_eq!(clamped.fullscreen_hide_ms, 1000);
        assert_eq!(clamped.sub_scale, 1.0);
        assert_eq!(clamped.volume, None);
        assert_eq!(clamped.theme_id, "graphite");
        assert_eq!(clamped.active_preset, "default");
        assert!(!clamped.floating_dock);
        assert!(clamped.show_titlebar_meta);
        assert!(!clamped.compact_controls);
        assert!(clamped.hidden_dock_buttons.is_empty());
        assert_eq!(clamped.audio_device, "auto");
        assert_eq!(clamped.ui_font_scale, MAX_UI_FONT_SCALE);
        clamped.save_to(&file).unwrap();
        let saved_text = std::fs::read_to_string(&file).unwrap();
        assert!(!saved_text.contains("proxy_mode"));
        assert!(!saved_text.contains("doh_resolvers"));

        std::fs::write(&file, "ui_font_scale = NaN\n").unwrap();
        assert_eq!(
            Settings::load_from(&file).ui_font_scale,
            DEFAULT_UI_FONT_SCALE
        );

        // Verify serde snake_case serialization for preset-shared enums.
        let json = serde_json::to_string(&(
            Side::Right,
            OnEof::Loop,
            Hwdec::AutoSafe,
            SubLang::ZhHant,
            VideoWheel::Volume,
            PhotoDefault::Actual,
        ))
        .unwrap();
        assert_eq!(
            json,
            r#"["right","loop","auto_safe","zh_hant","volume","actual"]"#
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
            hidden_dock_buttons: vec![
                "loop".into(),
                "screenshot,share".into(),
                "x\r\nalways_on_top = true".into(),
            ],
            ..Settings::default()
        };
        settings.save_to(&file).unwrap();
        let loaded = Settings::load_from(&file);
        assert_eq!(loaded.disabled_plugins, ["good.id"]);
        assert_eq!(loaded.hidden_dock_buttons, ["loop"]);
        assert_eq!(loaded.volume, settings.volume);
        assert_eq!(loaded.always_on_top, settings.always_on_top);
    }
    #[test]
    fn saved_file_matches_previous_format() {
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
            "directory_side = left\ndirectory_width = 288\ndirectory_open = true\n\
             remember_window_size = true\nwindow_width = 1280\nwindow_height = 800\nvolume = 55\n\
             speed = 1.25\nremember_speed = true\non_eof = pause\nseek_step = 2.5\n\
             hwdec = auto-safe\nresume_playback = true\nsub_lang = zh-hans\nsub_scale = 1.00\n\
             video_wheel = volume\nsingle_click_pause = true\nphoto_double_click_actual = true\n\
             fullscreen_hide_ms = 2000\nphoto_default = fit\nsort_by = name\nsort_order = asc\n\
             screenshot_subs = true\nalways_on_top = false\nphoto_filmstrip = true\n\
             disabled_plugins = a,b\ntheme_id = graphite\nactive_preset = default\n\
             floating_dock = false\nshow_titlebar_meta = true\ncompact_controls = false\n\
             audio_device = auto\nui_font_scale = 1.00\nauto_update = auto\n"
        );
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
    fn conf_enum_names_cover_every_variant_and_alias() {
        fn written<T: ConfEnum + std::fmt::Debug>(variants: &[T]) {
            for v in variants {
                assert!(!v.conf_name().is_empty(), "{v:?} has no conf name");
                assert_eq!(T::from_conf(v.conf_name()), Some(*v));
            }
        }
        written(&[Side::Left, Side::Right]);
        written(&[OnEof::Pause, OnEof::Next, OnEof::Loop]);
        written(&[Hwdec::AutoSafe, Hwdec::Off]);
        written(&[SubLang::ZhHans, SubLang::ZhHant, SubLang::En, SubLang::Auto]);
        written(&[VideoWheel::Volume, VideoWheel::None]);
        written(&[PhotoDefault::Fit, PhotoDefault::Actual]);
        written(&[SortBy::Name, SortBy::Modified, SortBy::Size]);
        written(&[SortOrder::Asc, SortOrder::Desc]);
        written(&[
            AutoUpdateMode::AutoDownload,
            AutoUpdateMode::NotifyOnly,
            AutoUpdateMode::Off,
        ]);
        // Written spellings stay stable for existing files and mpv.
        assert_eq!(Hwdec::Off.conf_name(), Hwdec::Off.mpv_value());
        assert_eq!(Hwdec::AutoSafe.conf_name(), Hwdec::AutoSafe.mpv_value());
        assert_eq!(AutoUpdateMode::NotifyOnly.conf_name(), "notify");
        assert_eq!(Hwdec::from_conf("off"), Some(Hwdec::Off));
        assert_eq!(
            AutoUpdateMode::from_conf("disabled"),
            Some(AutoUpdateMode::Off)
        );
    }

    #[test]
    fn save_to_preserves_unknown_future_keys_while_dropping_retired_keys() {
        let dir = crate::test_util::TestDir::new("settings-forward-compat");
        let file = dir.join("settings.conf");
        std::fs::write(
            &file,
            "volume = 42\nfuture_hdr_mode = pq\nproxy_mode = manual\ndoh_resolvers = https://dns.test\nfuture_hdr_mode = hlg\nfuture_flag = true\n",
        )
        .unwrap();

        let mut loaded = Settings::load_from(&file);
        assert_eq!(loaded.volume, Some(42.0));
        loaded.volume = Some(60.0);
        loaded.save_to(&file).unwrap();

        let saved = std::fs::read_to_string(&file).unwrap();
        assert!(saved.contains("volume = 60\n"));
        assert!(saved.contains("future_hdr_mode = hlg\n"));
        assert!(!saved.contains("future_hdr_mode = pq\n"));
        assert!(saved.contains("future_flag = true\n"));
        assert!(!saved.contains("proxy_mode"));
        assert!(!saved.contains("doh_resolvers"));
    }

    #[test]
    fn unreadable_file_fails_closed_and_missing_file_uses_defaults() {
        let dir = crate::test_util::TestDir::new("settings-fail-closed");

        let missing = dir.join("missing.conf");
        assert_eq!(
            Settings::try_load_from(&missing).unwrap(),
            Settings::default()
        );
        Settings::default().save_to(&missing).unwrap();
        assert!(
            std::fs::read_to_string(&missing)
                .unwrap()
                .starts_with("directory_side = left\n")
        );
        assert_eq!(Settings::load_from(&missing), Settings::default());

        let corrupt = dir.join("settings.conf");
        let original: &[u8] = b"volume = 42\nfuture_hdr_mode = pq\n\xff\xfe\n";
        std::fs::write(&corrupt, original).unwrap();
        let err = Settings::try_load_from(&corrupt).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
        let fallback = Settings::load_from(&corrupt);
        assert_eq!(fallback, Settings::default());
        assert!(fallback.save_to(&corrupt).is_err());
        assert_eq!(std::fs::read(&corrupt).unwrap(), original);
    }
}
