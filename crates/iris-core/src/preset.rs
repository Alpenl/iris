//! Sparse `1B+` workspace presets (`LayoutPatch`, `PlaybackPatch`, `PluginPatch`)
//! and reversible personal-baseline runtime (`PresetRuntime`).
//!
//! Aligned with `Theme × WindowFrame × DockStyle × FitWindowToVideoPreference`:
//! supports built-in presets, persisted user custom presets (`presets.json`,
//! Fail-Closed), and runtime plugin-contributed presets via unified
//! `WorkspacePreset` evaluation without depending on `iris-api`.

mod runtime;

use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::catalog::SidebarMode;
use crate::fs_util;
use crate::locale::UiLocale;
use crate::player::AspectMode;
use crate::settings::{
    AlwaysOnTopMode, AssOverride, AudioChannelsMode, AudioEqPreset, DeinterlaceMode, DockStyle,
    FitWindowToVideoPreference, MAX_DIRECTORY_WIDTH, MAX_SPEED, MAX_SUB_BACK_OPACITY,
    MAX_SUB_BORDER_SIZE, MAX_SUB_POS, MAX_SUB_SCALE, MAX_SUB_SHADOW_OFFSET, MIN_DIRECTORY_WIDTH,
    MIN_SPEED, MIN_SUB_BACK_OPACITY, MIN_SUB_BORDER_SIZE, MIN_SUB_POS, MIN_SUB_SCALE,
    MIN_SUB_SHADOW_OFFSET, OnEof, OsdAnchor, PhotoDefault, Settings, Side, UiSize, WindowFrame,
    sanitize_font_name,
};
use crate::write_guard::{WriteGuard, save_fail_closed_json};

pub use runtime::{PersistMode, PresetRuntime};

/// Maximum persisted custom presets in `presets.json` or portable backup bundles.
pub const MAX_CUSTOM_PRESETS: usize = 64;

/// Maximum plugin IDs allowed in each `PluginPatch` list (`enable_plugins` / `disable_plugins`).
pub const MAX_PLUGIN_PATCH_ENTRIES: usize = 64;

/// Maximum serialized size of `presets.json` (`512 KiB`).
pub const MAX_PRESETS_FILE_BYTES: usize = 512 * 1024;

/// Builds the canonical global ID for a plugin-contributed preset: `"plugin:<plugin_id>"`.
pub fn plugin_preset_id(plugin_id: &str) -> String {
    format!("plugin:{plugin_id}")
}

/// Parses `"plugin:<plugin_id>"` into `plugin_id` (rejects legacy 3-part `"plugin:<pid>:<old>"`).
pub fn parse_plugin_preset_id(id: &str) -> Option<&str> {
    id.strip_prefix("plugin:")
        .filter(|rest| !rest.is_empty() && !rest.contains(':'))
}

/// Returns whether `id` uses the `"plugin:<plugin_id>"` namespace.
pub fn is_plugin_preset_id(id: &str) -> bool {
    parse_plugin_preset_id(id).is_some()
}

/// Scope mask controlling which dimensions are captured when saving or updating a custom preset.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PresetCaptureScope {
    /// Theme, chrome style, fit-to-video, sidebar layout, pin, filmstrip, OSD anchor, UI scale.
    pub layout: bool,
    /// Explicitly record current windowed `(width, height)` (opt-in; default `false`).
    #[serde(default)]
    pub window_size: bool,
    /// Playback speed, EOF, seek step, subtitle/audio/video policies, aspect, photo default.
    pub playback: bool,
    /// Explicit plugin enable/disable delta relative to personal baseline plus active plugin source.
    pub plugins: bool,
}

impl Default for PresetCaptureScope {
    fn default() -> Self {
        Self {
            layout: true,
            window_size: false,
            playback: true,
            plugins: true,
        }
    }
}

/// Origin metadata distinguishing built-in, user custom, and plugin-contributed presets.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum PresetOrigin {
    Builtin,
    #[default]
    Custom,
    Plugin {
        plugin_id: String,
        plugin_name: String,
        icon: Option<String>,
    },
}

/// Sparse appearance, shell chrome, sidebar, and optional window-size patch.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LayoutPatch {
    pub theme_id: Option<String>,
    pub window_frame: Option<WindowFrame>,
    pub dock_style: Option<DockStyle>,
    pub dock_precision_controls: Option<bool>,
    pub fit_window_to_video: Option<FitWindowToVideoPreference>,
    pub directory_side: Option<Side>,
    pub directory_width: Option<f32>,
    pub directory_open: Option<bool>,
    pub sidebar_mode: Option<SidebarMode>,
    pub window_size: Option<(f32, f32)>,
    #[serde(with = "preset_pin")]
    pub always_on_top: Option<AlwaysOnTopMode>,
    pub photo_filmstrip: Option<bool>,
    pub osd_anchor: Option<OsdAnchor>,
    pub ui_size: Option<UiSize>,
}

/// A fixed pin is a JSON boolean. Only the playback-dependent policy uses a string.
mod preset_pin {
    use serde::{Deserialize, Deserializer, Serializer};
    use serde_json::Value;

    use super::AlwaysOnTopMode::{self, Always, Never, WhilePlaying};

    const WHILE_PLAYING: &str = "while_playing";

    pub fn serialize<S: Serializer>(
        mode: &Option<AlwaysOnTopMode>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        match mode {
            None => serializer.serialize_none(),
            Some(Never) => serializer.serialize_bool(false),
            Some(Always) => serializer.serialize_bool(true),
            Some(WhilePlaying) => serializer.serialize_str(WHILE_PLAYING),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<AlwaysOnTopMode>, D::Error> {
        match Value::deserialize(deserializer)? {
            Value::Null => Ok(None),
            Value::Bool(false) => Ok(Some(Never)),
            Value::Bool(true) => Ok(Some(Always)),
            Value::String(mode) if mode == WHILE_PLAYING => Ok(Some(WhilePlaying)),
            _ => Err(serde::de::Error::custom("invalid preset pin policy")),
        }
    }
}

/// Sparse playback, subtitle, audio, and photo policy patch.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PlaybackPatch {
    pub speed: Option<f64>,
    pub on_eof: Option<OnEof>,
    pub seek_step: Option<f64>,
    pub sub_scale: Option<f64>,
    pub sub_pos: Option<i64>,
    pub sub_font: Option<String>,
    pub sub_border_size: Option<f64>,
    pub sub_shadow_offset: Option<f64>,
    pub sub_back_opacity: Option<u8>,
    pub sub_ass_override: Option<AssOverride>,
    pub deinterlace: Option<DeinterlaceMode>,
    pub audio_channels: Option<AudioChannelsMode>,
    pub audio_eq_preset: Option<AudioEqPreset>,
    pub volume_boost: Option<bool>,
    pub audio_pitch_correction: Option<bool>,
    pub aspect: Option<AspectMode>,
    pub photo_default: Option<PhotoDefault>,
    pub single_click_pause: Option<bool>,
}

/// Explicit plugin enable/disable delta (used only by built-in and user custom presets).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PluginPatch {
    pub enable_plugins: Vec<String>,
    pub disable_plugins: Vec<String>,
}

/// Named sparse workspace preset (`1B+` model).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkspacePreset {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(skip)]
    pub origin: PresetOrigin,
    #[serde(default)]
    pub layout: Option<LayoutPatch>,
    #[serde(default)]
    pub playback: Option<PlaybackPatch>,
    #[serde(default)]
    pub plugins: Option<PluginPatch>,
    /// Optional `(plugin_id, source_id)` to browse automatically when this preset activates.
    #[serde(default)]
    pub open_source: Option<(String, String)>,
}

impl WorkspacePreset {
    pub fn is_builtin(&self) -> bool {
        matches!(self.origin, PresetOrigin::Builtin)
    }

    pub fn is_custom(&self) -> bool {
        matches!(self.origin, PresetOrigin::Custom)
    }

    pub fn is_plugin(&self) -> bool {
        matches!(self.origin, PresetOrigin::Plugin { .. })
    }

    /// Returns the display name for `locale`, localizing built-in presets while
    /// preserving user-defined custom and plugin preset names verbatim.
    pub fn localized_name(&self, locale: UiLocale) -> &str {
        if self.is_builtin() {
            match self.id.as_str() {
                "default" => return locale.pick("默认工作区", "Default Workspace"),
                "cinema" => return locale.pick("沉浸观影", "Cinema"),
                "study" => return locale.pick("精听学习", "Study"),
                "compact" => return locale.pick("小窗置顶", "Compact Pin"),
                _ => {}
            }
        }
        &self.name
    }

    /// Returns the description for `locale`, localizing built-in presets while
    /// preserving user-defined custom and plugin preset descriptions verbatim.
    pub fn localized_description(&self, locale: UiLocale) -> &str {
        if self.is_builtin() {
            match self.id.as_str() {
                "default" => {
                    return locale.pick(
                        "恢复你的个人日常基线配置",
                        "Restore your personal baseline configuration",
                    );
                }
                "cinema" => {
                    return locale.pick(
                        "纯黑 OLED 主题 · 无边框 · 悬浮胶囊控制栏 · 收起侧栏",
                        "Pure black OLED theme · Frameless · Floating capsule dock · Collapsed sidebar",
                    );
                }
                "study" => {
                    return locale.pick(
                        "控制栏逐帧与 A-B 按钮 · 3 秒快进步长 · 放大字幕 · 变速不变调",
                        "Frame-step & A-B loop controls · 3s seek step · Larger subtitles · Pitch-preserving speed",
                    );
                }
                "compact" => {
                    return locale.pick(
                        "640×360 无边框窗口置顶 · 贴合画面比例",
                        "640×360 frameless always-on-top window · Fit window to video",
                    );
                }
                _ => {}
            }
        }
        &self.description
    }
}

/// Live transient window/playback state captured before entering a preset so switching back
/// restores transient dimensions not stored in `settings.conf`.
#[derive(Clone, Debug, PartialEq)]
pub struct PresetLayout {
    pub sidebar_mode: SidebarMode,
    pub window_size: Option<(f32, f32)>,
    pub speed: f64,
    pub aspect: AspectMode,
    pub active_source: Option<(String, String)>,
}

impl Default for PresetLayout {
    fn default() -> Self {
        Self {
            sidebar_mode: SidebarMode::Browse,
            window_size: None,
            speed: 1.0,
            aspect: AspectMode::Original,
            active_source: None,
        }
    }
}

/// Side-effect description emitted by [`PresetRuntime::switch_to_preset`] for the app orchestrator.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PresetTransition {
    pub sidebar_mode: Option<SidebarMode>,
    pub window_size: Option<(f32, f32)>,
    pub speed: Option<f64>,
    pub aspect: Option<AspectMode>,
    pub open_source: Option<(String, String)>,
    /// True when exiting a preset that opened a plugin source back to a preset that does not,
    /// and the user was browsing local files before entering.
    pub restore_local_source: bool,
    pub enable_plugins: Vec<String>,
    pub disable_plugins: Vec<String>,
}

// Each bit names the settings it compares and restores. Only measured window
// geometry tolerates rounding. An explicit playback edit can be arbitrarily small.
macro_rules! def_preset_bits {
    ($(($idx:literal, $name:ident, $($field:ident),+)),+ $(,)?) => {
        pub(super) mod mask { $(pub const $name: u64 = 1u64 << $idx;)+ }
        pub(super) const ALL_BITS: &[u64] = &[$(mask::$name),+];
        pub(super) fn field_matches(bit: u64, a: &Settings, b: &Settings) -> bool {
            match bit {
                $(mask::$name => def_preset_bits!(@matches a, b, $($field),+),)+
                _ => true,
            }
        }
        pub(super) fn copy_masked_fields(bits: u64, dst: &mut Settings, src: &Settings) {
            $(if bits & mask::$name != 0 { $(dst.$field.clone_from(&src.$field);)+ })+
        }
    };
    (@matches $a:ident, $b:ident, $field:ident) => { $a.$field == $b.$field };
    (@matches $a:ident, $b:ident, directory_width, directory_width_auto) => {
        ($a.directory_width - $b.directory_width).abs() <= 0.5
            && $a.directory_width_auto == $b.directory_width_auto
    };
    (@matches $a:ident, $b:ident, window_width, window_height) => {
        opt_f32_matches($a.window_width, $b.window_width, 1.0)
            && opt_f32_matches($a.window_height, $b.window_height, 1.0)
    };
}

fn opt_f32_matches(a: Option<f32>, b: Option<f32>, tol: f32) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => (a - b).abs() <= tol,
        _ => a == b,
    }
}

def_preset_bits! {
    (0, DIR_SIDE, directory_side),
    (1, DIR_WIDTH, directory_width, directory_width_auto),
    (2, DIR_OPEN, directory_open),
    (3, WIN_SIZE, window_width, window_height),
    (4, ON_TOP, always_on_top_mode),
    (5, FILMSTRIP, photo_filmstrip),
    (6, THEME, theme_id),
    (7, WINDOW_FRAME, window_frame),
    (8, FIT_WINDOW, fit_window_to_video),
    (9, OSD_ANCHOR, osd_anchor),
    (10, UI_SIZE, ui_size),
    (11, SPEED, speed),
    (12, ON_EOF, on_eof),
    (13, SEEK_STEP, seek_step),
    (14, SUB_SCALE, sub_scale),
    (15, SUB_POS, sub_pos),
    (16, SUB_FONT, sub_font),
    (17, SUB_BORDER, sub_border_size),
    (18, SUB_SHADOW, sub_shadow_offset),
    (19, SUB_BACK_OPACITY, sub_back_opacity),
    (20, SUB_ASS_OVERRIDE, sub_ass_override),
    (21, DEINTERLACE, deinterlace),
    (22, AUDIO_CHANNELS, audio_channels),
    (23, AUDIO_EQ, audio_eq_preset),
    (24, VOLUME_BOOST, volume_boost),
    (25, AUDIO_PITCH, audio_pitch_correction),
    (26, PHOTO_DEFAULT, photo_default),
    (27, SINGLE_CLICK_PAUSE, single_click_pause),
    (28, DOCK_STYLE, dock_style),
    (29, DOCK_PRECISION_CONTROLS, dock_precision_controls),
}

pub(super) fn set_plugin_disabled(list: &mut Vec<String>, id: &str, disabled: bool) {
    if disabled {
        if !list.iter().any(|x| x == id) {
            list.push(id.to_owned());
        }
    } else {
        list.retain(|x| x != id);
    }
}

pub fn sanitize_preset_text(raw: &str, max_bytes: usize) -> String {
    crate::settings::sanitize_bounded_text(raw, max_bytes)
}

pub fn is_valid_custom_slug(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && !id.starts_with("plugin:")
        && !id.contains(':')
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

fn is_valid_plugin_ref(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn slugify_name(name: &str) -> String {
    let mut out = String::new();
    let mut last_dash = false;
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            last_dash = false;
        } else if !last_dash && !out.is_empty() {
            out.push('-');
            last_dash = true;
        }
        if out.len() >= 40 {
            break;
        }
    }
    let trimmed = out.trim_matches('-').to_owned();
    if trimmed.is_empty() {
        "custom".into()
    } else {
        trimmed
    }
}

/// Sanitizes and clamps all fields of a [`WorkspacePreset`] in place.
pub fn sanitize_preset(preset: &mut WorkspacePreset) {
    preset.name = sanitize_preset_text(&preset.name, 64);
    if preset.name.is_empty() {
        preset.name = preset.id.clone();
    }
    preset.description = sanitize_preset_text(&preset.description, 160);
    if let Some(layout) = &mut preset.layout {
        layout.theme_id = layout
            .theme_id
            .as_deref()
            .map(|s| sanitize_preset_text(s, 128))
            .filter(|s| !s.is_empty());
        layout.directory_width = layout
            .directory_width
            .filter(|w| w.is_finite())
            .map(|w| w.clamp(MIN_DIRECTORY_WIDTH, MAX_DIRECTORY_WIDTH));
        layout.window_size = layout
            .window_size
            .filter(|(w, h)| w.is_finite() && h.is_finite())
            .map(|(w, h)| (w.clamp(480., 7680.), h.clamp(300., 4320.)));
    }
    if let Some(pb) = &mut preset.playback {
        pb.speed = pb
            .speed
            .filter(|s| s.is_finite())
            .map(|s| s.clamp(MIN_SPEED, MAX_SPEED));
        pb.seek_step = pb
            .seek_step
            .filter(|s| s.is_finite())
            .map(|s| s.clamp(1.0, 60.0));
        pb.sub_scale = pb
            .sub_scale
            .filter(|s| s.is_finite())
            .map(|s| s.clamp(MIN_SUB_SCALE, MAX_SUB_SCALE));
        pb.sub_pos = pb.sub_pos.map(|p| p.clamp(MIN_SUB_POS, MAX_SUB_POS));
        pb.sub_font = pb.sub_font.as_deref().map(sanitize_font_name);
        pb.sub_border_size = pb
            .sub_border_size
            .filter(|v| v.is_finite())
            .map(|v| v.clamp(MIN_SUB_BORDER_SIZE, MAX_SUB_BORDER_SIZE));
        pb.sub_shadow_offset = pb
            .sub_shadow_offset
            .filter(|v| v.is_finite())
            .map(|v| v.clamp(MIN_SUB_SHADOW_OFFSET, MAX_SUB_SHADOW_OFFSET));
        pb.sub_back_opacity = pb
            .sub_back_opacity
            .map(|v| v.clamp(MIN_SUB_BACK_OPACITY, MAX_SUB_BACK_OPACITY));
    }
    if let Some(pl) = &mut preset.plugins {
        pl.enable_plugins.retain(|id| is_valid_plugin_ref(id));
        pl.disable_plugins.retain(|id| is_valid_plugin_ref(id));
        pl.enable_plugins.sort();
        pl.enable_plugins.dedup();
        pl.disable_plugins.sort();
        pl.disable_plugins.dedup();
        pl.enable_plugins
            .retain(|id| pl.disable_plugins.binary_search(id).is_err());
        pl.enable_plugins.truncate(MAX_PLUGIN_PATCH_ENTRIES);
        pl.disable_plugins.truncate(MAX_PLUGIN_PATCH_ENTRIES);
    }
    preset.open_source = preset
        .open_source
        .take()
        .filter(|(pid, sid)| is_valid_plugin_ref(pid) && is_valid_plugin_ref(sid));
}

/// Returns the default user presets file path (`IRIS_PRESETS` or `<data_dir>/presets.json`).
pub fn presets_path() -> Option<PathBuf> {
    crate::profile_restore::PortableProfileFile::Presets.path()
}

/// Manages built-in and persisted custom workspace presets (`presets.json`) with Fail-Closed
/// write protection when disk loading/parsing fails.
#[derive(Clone, Debug)]
pub struct PresetManager {
    presets: Vec<WorkspacePreset>,
    backing_path: Option<PathBuf>,
    write_guard: WriteGuard,
}

impl Default for PresetManager {
    fn default() -> Self {
        Self::in_memory()
    }
}

impl PresetManager {
    pub fn in_memory() -> Self {
        Self {
            presets: Self::builtin_presets(),
            backing_path: None,
            write_guard: WriteGuard::default(),
        }
    }

    pub fn load() -> Self {
        match presets_path() {
            Some(path) => Self::load_from(&path),
            None => Self {
                write_guard: WriteGuard::load_error(),
                ..Self::in_memory()
            },
        }
    }

    pub fn load_from(path: &Path) -> Self {
        let mut presets = Self::builtin_presets();
        if crate::profile_restore::is_restore_pending(path) {
            return Self {
                presets,
                backing_path: Some(path.to_path_buf()),
                write_guard: WriteGuard::restore_conflict(),
            };
        }
        let bytes = match fs_util::read_regular_file_bounded(path, MAX_PRESETS_FILE_BYTES) {
            Ok(Some(bytes)) => bytes,
            Ok(None) => {
                return Self {
                    presets,
                    backing_path: Some(path.to_path_buf()),
                    write_guard: WriteGuard::default(),
                };
            }
            Err(e) => {
                log::warn!(
                    "reading presets from {} failed ({e}); keeping file intact and blocking writes",
                    path.display()
                );
                return Self {
                    presets,
                    backing_path: Some(path.to_path_buf()),
                    write_guard: WriteGuard::load_error(),
                };
            }
        };
        let read = read_custom_presets(&bytes, &mut presets);
        let write_guard = if let Err(err) = &read {
            log::warn!(
                "cannot read all presets from {} ({err}); keeping file intact and blocking writes",
                path.display()
            );
            WriteGuard::load_error()
        } else {
            WriteGuard::default()
        };
        Self {
            presets,
            backing_path: Some(path.to_path_buf()),
            write_guard,
        }
    }

    /// Validates raw persisted `presets.json` bytes using the canonical preset reader.
    pub(crate) fn validate_persisted_bytes(bytes: &[u8]) -> Result<(), String> {
        if bytes.len() > MAX_PRESETS_FILE_BYTES {
            return Err("presets.json exceeds size limit".into());
        }
        let mut sink = Self::builtin_presets();
        read_custom_presets(bytes, &mut sink)
    }

    /// The 4 built-in presets aligned with `Theme × WindowFrame × DockStyle × FitWindowToVideo`.
    pub fn builtin_presets() -> Vec<WorkspacePreset> {
        vec![
            WorkspacePreset {
                id: "default".into(),
                name: "默认工作区".into(),
                description: "恢复你的个人日常基线配置".into(),
                origin: PresetOrigin::Builtin,
                layout: None,
                playback: None,
                plugins: None,
                open_source: None,
            },
            WorkspacePreset {
                id: "cinema".into(),
                name: "沉浸观影".into(),
                description: "纯黑 OLED 主题 · 无边框 · 悬浮胶囊控制栏 · 收起侧栏".into(),
                origin: PresetOrigin::Builtin,
                layout: Some(LayoutPatch {
                    theme_id: Some("oled".into()),
                    window_frame: Some(WindowFrame::Frameless),
                    dock_style: Some(DockStyle::Floating),
                    directory_open: Some(false),
                    osd_anchor: Some(OsdAnchor::TopCenter),
                    ..Default::default()
                }),
                playback: None,
                plugins: None,
                open_source: None,
            },
            WorkspacePreset {
                id: "study".into(),
                name: "精听学习".into(),
                description: "控制栏逐帧与 A-B 按钮 · 3 秒快进步长 · 放大字幕 · 变速不变调".into(),
                origin: PresetOrigin::Builtin,
                layout: Some(LayoutPatch {
                    dock_precision_controls: Some(true),
                    ..Default::default()
                }),
                playback: Some(PlaybackPatch {
                    seek_step: Some(3.0),
                    on_eof: Some(OnEof::Pause),
                    sub_scale: Some(1.15),
                    single_click_pause: Some(true),
                    audio_pitch_correction: Some(true),
                    ..Default::default()
                }),
                plugins: None,
                open_source: None,
            },
            WorkspacePreset {
                id: "compact".into(),
                name: "小窗置顶".into(),
                description: "640×360 无边框窗口置顶 · 贴合画面比例".into(),
                origin: PresetOrigin::Builtin,
                layout: Some(LayoutPatch {
                    window_frame: Some(WindowFrame::Frameless),
                    dock_style: Some(DockStyle::Standard),
                    fit_window_to_video: Some(FitWindowToVideoPreference::On),
                    directory_open: Some(false),
                    always_on_top: Some(AlwaysOnTopMode::Always),
                    window_size: Some((640., 360.)),
                    ..Default::default()
                }),
                playback: None,
                plugins: None,
                open_source: None,
            },
        ]
    }

    pub fn is_write_blocked(&self) -> bool {
        self.write_guard.is_blocked()
    }

    pub fn block_writes(&mut self) {
        self.write_guard.mark_restore_conflict();
    }

    pub fn has_restore_conflict(&self) -> bool {
        self.write_guard.has_restore_conflict()
    }

    pub fn persistence_path(&self) -> Option<PathBuf> {
        self.backing_path.clone()
    }

    pub fn list(&self) -> &[WorkspacePreset] {
        &self.presets
    }

    pub fn custom_presets(&self) -> Vec<WorkspacePreset> {
        self.presets
            .iter()
            .filter(|p| p.is_custom())
            .cloned()
            .collect()
    }

    pub fn get(&self, id: &str) -> Option<&WorkspacePreset> {
        self.presets.iter().find(|p| p.id == id)
    }

    pub fn is_builtin_id(id: &str) -> bool {
        matches!(id, "default" | "cinema" | "study" | "compact")
    }

    fn allocate_custom_id(&self, preferred: &str, name: &str) -> String {
        let base = if is_valid_custom_slug(preferred) && !Self::is_builtin_id(preferred) {
            preferred.to_owned()
        } else {
            slugify_name(name)
        };
        if !self.presets.iter().any(|p| p.id == base) && !Self::is_builtin_id(&base) {
            return base;
        }
        // Reserve 5 bytes (`-9999`) so every suffixed slug stays <= 64 bytes (`is_valid_custom_slug`).
        let prefix = base[..base.len().min(59)].trim_end_matches('-');
        let prefix = if prefix.is_empty() { "custom" } else { prefix };
        for suffix in 2..=9999 {
            let candidate = format!("{prefix}-{suffix}");
            if !self.presets.iter().any(|p| p.id == candidate) && !Self::is_builtin_id(&candidate) {
                return candidate;
            }
        }
        format!("custom-{}", self.presets.len() + 1)
    }

    /// Captures the current live workspace state into a [`WorkspacePreset`] according to `scope`.
    #[allow(clippy::too_many_arguments)]
    pub fn capture_from_current(
        id: &str,
        name: &str,
        description: String,
        scope: PresetCaptureScope,
        active: &Settings,
        runtime: &PresetRuntime,
        layout_snap: &PresetLayout,
        target_existing: Option<&WorkspacePreset>,
    ) -> WorkspacePreset {
        let layout = (scope.layout || scope.window_size).then(|| {
            let mut lp = LayoutPatch::default();
            if scope.layout {
                lp.theme_id = Some(active.theme_id.clone());
                lp.window_frame = Some(active.window_frame);
                lp.dock_style = Some(active.dock_style);
                lp.dock_precision_controls = Some(active.dock_precision_controls);
                lp.fit_window_to_video = Some(active.fit_window_to_video);
                lp.directory_side = Some(active.directory_side);
                lp.directory_width =
                    (!active.directory_width_auto).then_some(active.directory_width);
                lp.directory_open = Some(active.directory_open);
                lp.sidebar_mode = Some(layout_snap.sidebar_mode);
                lp.always_on_top = Some(active.always_on_top_mode);
                lp.photo_filmstrip = Some(active.photo_filmstrip);
                lp.osd_anchor = Some(active.osd_anchor);
                lp.ui_size = Some(active.ui_size);
            }
            if scope.window_size {
                lp.window_size = layout_snap
                    .window_size
                    .or_else(|| active.window_width.zip(active.window_height));
            }
            lp
        });

        let playback = scope.playback.then(|| PlaybackPatch {
            speed: Some(layout_snap.speed),
            on_eof: Some(active.on_eof),
            seek_step: Some(active.seek_step),
            sub_scale: Some(active.sub_scale),
            sub_pos: Some(active.sub_pos),
            sub_font: Some(active.sub_font.clone()),
            sub_border_size: Some(active.sub_border_size),
            sub_shadow_offset: Some(active.sub_shadow_offset),
            sub_back_opacity: Some(active.sub_back_opacity),
            sub_ass_override: Some(active.sub_ass_override),
            deinterlace: Some(active.deinterlace),
            audio_channels: Some(active.audio_channels),
            audio_eq_preset: Some(active.audio_eq_preset),
            volume_boost: Some(active.volume_boost),
            audio_pitch_correction: Some(active.audio_pitch_correction),
            aspect: Some(layout_snap.aspect),
            photo_default: Some(active.photo_default),
            single_click_pause: Some(active.single_click_pause),
        });

        let plugins = scope
            .plugins
            .then(|| runtime.capture_plugin_patch_for(active, target_existing));
        let open_source = scope
            .plugins
            .then(|| layout_snap.active_source.clone())
            .flatten();

        let mut preset = WorkspacePreset {
            id: id.to_owned(),
            name: name.to_owned(),
            description,
            origin: PresetOrigin::Custom,
            layout,
            playback,
            plugins,
            open_source,
        };
        sanitize_preset(&mut preset);
        preset
    }

    /// Saves a new custom preset and persists `presets.json`. Returns the assigned slug ID.
    pub fn save_custom(&mut self, mut preset: WorkspacePreset) -> Result<String, String> {
        if self.is_write_blocked() {
            return Err("presets.json is write-blocked".into());
        }
        if self.presets.iter().filter(|p| p.is_custom()).count() >= MAX_CUSTOM_PRESETS {
            return Err(format!(
                "custom preset limit ({MAX_CUSTOM_PRESETS}) reached"
            ));
        }
        preset.origin = PresetOrigin::Custom;
        preset.id = self.allocate_custom_id(&preset.id, &preset.name);
        sanitize_preset(&mut preset);
        let id = preset.id.clone();
        self.commit(|next| next.push(preset))?;
        Ok(id)
    }

    fn edit_custom(
        &mut self,
        id: &str,
        edit: impl FnOnce(&mut Vec<WorkspacePreset>, usize),
    ) -> Result<bool, String> {
        if self.is_write_blocked() {
            return Err("presets.json is write-blocked".into());
        }
        let Some(ix) = self
            .presets
            .iter()
            .position(|p| p.id == id && p.is_custom())
        else {
            return Ok(false);
        };
        self.commit(|next| edit(next, ix))?;
        Ok(true)
    }

    /// Overwrites an existing custom preset's patches from live state, keeping its ID/name/description.
    pub fn update_from_current(
        &mut self,
        id: &str,
        scope: PresetCaptureScope,
        active: &Settings,
        runtime: &PresetRuntime,
        layout_snap: &PresetLayout,
    ) -> Result<bool, String> {
        self.edit_custom(id, |next, ix| {
            let existing = &next[ix];
            next[ix] = Self::capture_from_current(
                &existing.id,
                &existing.name,
                existing.description.clone(),
                scope,
                active,
                runtime,
                layout_snap,
                Some(existing),
            );
        })
    }

    /// Updates a custom preset's display name and description.
    pub fn rename_custom(
        &mut self,
        id: &str,
        name: &str,
        description: &str,
    ) -> Result<bool, String> {
        if self.is_write_blocked() {
            return Err("presets.json is write-blocked".into());
        }
        let clean_name = sanitize_preset_text(name, 64);
        if clean_name.is_empty() {
            return Err("preset name cannot be empty".into());
        }
        self.edit_custom(id, |next, ix| {
            next[ix].name = clean_name;
            next[ix].description = sanitize_preset_text(description, 160);
        })
    }

    /// Clones any preset (built-in, plugin, or custom) into a new editable custom preset.
    pub fn duplicate_as_custom(
        &mut self,
        source: &WorkspacePreset,
        new_name: &str,
    ) -> Result<String, String> {
        let mut cloned = source.clone();
        cloned.id.clear();
        cloned.name = new_name.to_owned();
        cloned.origin = PresetOrigin::Custom;
        self.save_custom(cloned)
    }

    /// Deletes a custom preset by ID. Built-in presets cannot be deleted.
    pub fn delete_custom(&mut self, id: &str) -> Result<bool, String> {
        self.edit_custom(id, |next, ix| {
            next.remove(ix);
        })
    }

    /// Prepare the replacement without changing the live manager or writing to disk.
    pub fn with_custom_presets(&self, incoming: Vec<WorkspacePreset>) -> Result<Self, String> {
        if self.is_write_blocked() {
            return Err("presets.json is write-blocked".into());
        }
        let mut presets = Self::builtin_presets();
        presets.extend(validate_custom_presets_list(incoming)?);
        Ok(Self {
            presets,
            backing_path: self.backing_path.clone(),
            write_guard: WriteGuard::default(),
        })
    }

    fn commit(&mut self, change: impl FnOnce(&mut Vec<WorkspacePreset>)) -> Result<(), String> {
        self.presets = self.write_change(change)?;
        Ok(())
    }

    pub fn save(&self) -> Result<(), String> {
        self.write_change(|_| {}).map(drop)
    }

    // Indices and slugs were resolved against the full displayed list. Under the
    // profile lock, validate that same list, then publish the edit only on success.
    fn write_change(
        &self,
        change: impl FnOnce(&mut Vec<WorkspacePreset>),
    ) -> Result<Vec<WorkspacePreset>, String> {
        if self.is_write_blocked() {
            return Err("presets.json is write-blocked".into());
        }
        let Some(path) = &self.backing_path else {
            let mut next = self.presets.clone();
            change(&mut next);
            return Ok(next);
        };
        save_fail_closed_json(
            path,
            &self.write_guard,
            "presets.json",
            MAX_PRESETS_FILE_BYTES,
            |existing| {
                let mut next = Self::builtin_presets();
                Self::read_original(existing, &mut next)?;
                if next != self.presets {
                    return Err(io::Error::new(
                        io::ErrorKind::ResourceBusy,
                        "presets.json changed since load",
                    ));
                }
                change(&mut next);
                Ok((Self::encode(&next)?, next))
            },
        )
        .map_err(|e| e.to_string())
    }

    fn read_original(original: Option<&str>, out: &mut Vec<WorkspacePreset>) -> io::Result<()> {
        if let Some(text) = original {
            read_custom_presets(text.as_bytes(), out)
                .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
        }
        Ok(())
    }

    /// Explicit restore replaces a validated original, even if the list differs.
    pub fn to_persisted_json(&self, original: Option<&str>) -> io::Result<String> {
        Self::read_original(original, &mut Vec::new())?;
        Self::encode(&self.presets)
    }

    fn encode(presets: &[WorkspacePreset]) -> io::Result<String> {
        let custom: Vec<_> = presets.iter().filter(|p| p.is_custom()).collect();
        let json = serde_json::to_string_pretty(&custom).map_err(io::Error::other)?;
        if json.len() > MAX_PRESETS_FILE_BYTES {
            return Err(io::Error::other(format!(
                "presets.json exceeds {MAX_PRESETS_FILE_BYTES} bytes"
            )));
        }
        Ok(json)
    }
}

/// Validates and sanitizes a batch of custom presets (for backup import / replacement).
pub fn validate_custom_presets_list(
    incoming: Vec<WorkspacePreset>,
) -> Result<Vec<WorkspacePreset>, String> {
    if incoming.len() > MAX_CUSTOM_PRESETS {
        return Err(format!(
            "custom preset count {} exceeds limit {MAX_CUSTOM_PRESETS}",
            incoming.len()
        ));
    }
    let mut seen = std::collections::BTreeSet::new();
    let mut out = Vec::with_capacity(incoming.len());
    for mut preset in incoming {
        let id = preset.id.trim().to_owned();
        if !is_valid_custom_slug(&id) {
            return Err(format!("invalid preset id: {id:?}"));
        }
        if PresetManager::is_builtin_id(&id) || !seen.insert(id.clone()) {
            return Err(format!("duplicate or built-in preset id: {id}"));
        }
        preset.id = id;
        preset.origin = PresetOrigin::Custom;
        sanitize_preset(&mut preset);
        out.push(preset);
    }
    let json = serde_json::to_string_pretty(&out).map_err(|e| e.to_string())?;
    if json.len() > MAX_PRESETS_FILE_BYTES {
        return Err(format!(
            "presets.json exceeds {MAX_PRESETS_FILE_BYTES} bytes"
        ));
    }
    Ok(out)
}

/// Keep independent, valid entries usable in read-only mode. Any unreadable
/// row makes the entire file unsafe to replace, including during restore.
fn read_custom_presets(bytes: &[u8], out: &mut Vec<WorkspacePreset>) -> Result<(), String> {
    let rows: Vec<serde_json::Value> =
        crate::bounded_json::decode(bytes, MAX_PRESETS_FILE_BYTES).map_err(|e| e.to_string())?;
    if rows.len() > MAX_CUSTOM_PRESETS {
        return Err("custom preset limit exceeded".into());
    }
    let mut complete = true;
    for row in rows {
        let Ok(mut preset) = serde_json::from_value::<WorkspacePreset>(row) else {
            complete = false;
            continue;
        };
        if !is_valid_custom_slug(&preset.id)
            || PresetManager::is_builtin_id(&preset.id)
            || out.iter().any(|p| p.id == preset.id)
        {
            complete = false;
            continue;
        }
        sanitize_preset(&mut preset);
        out.push(preset);
    }
    if !complete {
        return Err("invalid or duplicate custom preset".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{
        LayoutPatch, PersistMode, PlaybackPatch, PresetCaptureScope, PresetLayout, PresetManager,
        PresetOrigin, PresetRuntime, WorkspacePreset, is_plugin_preset_id, parse_plugin_preset_id,
        plugin_preset_id,
    };
    use crate::catalog::SidebarMode;
    use crate::player::AspectMode;
    use crate::settings::{
        AlwaysOnTopMode, AssOverride, AudioChannelsMode, AudioEqPreset, DEFAULT_DIRECTORY_WIDTH,
        DeinterlaceMode, DockStyle, FitWindowToVideoPreference, OnEof, Settings, Side, WindowFrame,
    };
    use crate::test_util::TestDir;

    #[test]
    fn small_playback_edits_survive_preset_revert_and_reload() {
        let dir = TestDir::new("preset-small-edits");
        let path = dir.join("settings.conf");
        let mut live = Settings {
            speed: Some(1.75),
            seek_step: 12.,
            sub_scale: 1.25,
            sub_border_size: 2.,
            sub_shadow_offset: 1.,
            ..Settings::default()
        };
        let mut rt = PresetRuntime::new(live.clone(), Some(path.clone()), Default::default());
        let preset = PresetManager::capture_from_current(
            "small-edits",
            "Small edits",
            String::new(),
            PresetCaptureScope::default(),
            &Settings {
                seek_step: 3.01,
                sub_scale: 1.004,
                sub_border_size: 2.99,
                sub_shadow_offset: 0.01,
                sub_pos: 80,
                ..Settings::default()
            },
            &rt,
            &PresetLayout {
                speed: 1.004,
                ..Default::default()
            },
            None,
        );
        rt.switch_to_preset(
            &preset.id,
            Some(&preset),
            &mut live,
            PresetLayout {
                speed: 1.75,
                ..Default::default()
            },
        );
        assert_eq!(live.speed, Some(1.004));
        assert!(!rt.is_modified(&live));
        rt.record_user_edit(&mut live, PersistMode::Immediate, |s| s.seek_step = 3.);
        assert!(rt.is_modified(&live));
        assert_eq!(Settings::load_from(&path).seek_step, 3.);
        assert_eq!(rt.baseline().sub_shadow_offset, 1.);

        rt.record_user_edit(&mut live, PersistMode::Immediate, |s| {
            s.speed = Some(1.);
            s.sub_scale = 1.;
            s.sub_border_size = 3.;
            s.sub_shadow_offset = 0.;
        });
        assert_eq!(live.sub_pos, 80);
        let values = |s: &Settings| {
            (
                s.speed,
                s.seek_step,
                s.sub_scale,
                s.sub_border_size,
                s.sub_shadow_offset,
                s.sub_pos,
            )
        };
        let expected = (Some(1.), 3., 1., 3., 0., 100);
        assert_eq!(values(&Settings::load_from(&path)), expected);
        rt.switch_to_preset("default", None, &mut live, PresetLayout::default());
        assert_eq!(values(&live), expected);
        assert_eq!(values(&Settings::load_from(&path)), expected);
    }

    #[test]
    fn captured_pin_policies_survive_save_activation_restart_and_revert() {
        use AlwaysOnTopMode::{Always, Never, WhilePlaying};
        use serde_json::json;

        let dir = TestDir::new("preset-pin");
        for (policy, encoded, previous) in [
            (Never, json!(false), WhilePlaying),
            (Always, json!(true), Never),
            (WhilePlaying, json!("while_playing"), Always),
        ] {
            let path = dir.join(format!("{policy:?}.json"));
            let mut settings = Settings {
                always_on_top_mode: previous,
                ..Settings::default()
            };
            let mut rt = PresetRuntime::new(settings.clone(), None, Default::default());
            let captured = PresetManager::capture_from_current(
                "custom-pin",
                "Pin",
                String::new(),
                PresetCaptureScope::default(),
                &Settings {
                    always_on_top_mode: policy,
                    ..settings.clone()
                },
                &rt,
                &PresetLayout::default(),
                None,
            );
            let id = PresetManager::load_from(&path)
                .save_custom(captured)
                .unwrap();
            let raw: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            assert_eq!(raw[0]["layout"]["always_on_top"], encoded);
            let stored = PresetManager::load_from(&path);
            assert!(!stored.is_write_blocked());
            let preset = stored.get(&id).unwrap();
            rt.switch_to_preset(&id, Some(preset), &mut settings, PresetLayout::default());
            assert_eq!(settings.always_on_top_mode, policy);
            let mut cold = rt.baseline().clone();
            assert_eq!(cold.always_on_top_mode, previous);
            let mut startup = PresetRuntime::new(cold.clone(), None, Default::default());
            startup.apply_startup_preset(preset, &mut cold, PresetLayout::default());
            assert_eq!(cold.always_on_top_mode, policy);
            rt.switch_to_preset("default", None, &mut settings, PresetLayout::default());
            assert_eq!(settings.always_on_top_mode, previous);
        }
    }

    #[test]
    fn absent_preset_pin_is_sparse_and_invalid_values_block_overwrites() {
        use serde_json::json;

        for raw in [r#"{}"#, r#"{"always_on_top":null}"#] {
            assert_eq!(
                serde_json::from_str::<LayoutPatch>(raw)
                    .unwrap()
                    .always_on_top,
                None
            );
        }
        let dir = TestDir::new("preset-pin-invalid");
        let path = dir.join("presets.json");
        let earlier = PresetManager::load_from(&path);
        for invalid in [
            json!("always"),
            json!("never"),
            json!("true"),
            json!("WhilePlaying"),
            json!(0),
            json!(1),
            json!({}),
            json!([]),
        ] {
            let raw = json!([{
                "id": "custom-pin", "name": "Pin", "layout": {"always_on_top": invalid}
            }])
            .to_string();
            std::fs::write(&path, &raw).unwrap();
            let loaded = PresetManager::load_from(&path);
            assert!(loaded.is_write_blocked(), "{invalid}");
            assert!(loaded.save().is_err());
            assert!(earlier.save().is_err());
            assert_eq!(std::fs::read_to_string(&path).unwrap(), raw);
        }
    }

    #[test]
    fn corrupt_presets_file_blocks_writes_instead_of_overwriting() {
        let dir = TestDir::new("presets-corrupt");
        let file = dir.join("presets.json");
        let corrupt = r#"[{ "id": "mine", broken json "#;
        std::fs::write(&file, corrupt).unwrap();

        let mut mgr = PresetManager::load_from(&file);
        assert!(mgr.is_write_blocked());
        assert!(mgr.list().iter().all(WorkspacePreset::is_builtin));
        let err = mgr
            .save_custom(WorkspacePreset {
                id: "new-one".into(),
                name: "New".into(),
                description: String::new(),
                origin: PresetOrigin::Custom,
                layout: None,
                playback: None,
                plugins: None,
                open_source: None,
            })
            .unwrap_err();
        assert!(err.contains("write-blocked"));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), corrupt);
    }

    #[test]
    fn preset_runtime_1b_plus_reverts_builtin_custom_and_plugin_presets_cleanly() {
        let dir = TestDir::new("presets-1b-plus");
        let settings_path = dir.join("settings.conf");
        let mut settings = Settings {
            theme_id: "graphite".into(),
            window_frame: WindowFrame::Standard,
            fit_window_to_video: FitWindowToVideoPreference::Off,
            directory_side: Side::Left,
            directory_open: true,
            seek_step: 10.0,
            on_eof: OnEof::Pause,
            sub_pos: 92,
            volume_boost: false,
            ..Settings::default()
        };
        settings.save_to(&settings_path).unwrap();

        let mut rt = PresetRuntime::new(
            settings.clone(),
            Some(settings_path.clone()),
            crate::write_guard::WriteBlock::None,
        );

        // 1. Activate plugin preset ("B站模式").
        let bili_id = plugin_preset_id("community.bilibili");
        assert!(is_plugin_preset_id(&bili_id));
        assert_eq!(parse_plugin_preset_id(&bili_id), Some("community.bilibili"));
        assert!(!is_plugin_preset_id(
            "plugin:community.bilibili:legacy_mode"
        ));
        assert_eq!(
            parse_plugin_preset_id("plugin:community.bilibili:legacy_mode"),
            None
        );
        let bili = WorkspacePreset {
            id: bili_id.clone(),
            name: "B站模式".into(),
            description: "B站弹幕与分区".into(),
            origin: PresetOrigin::Plugin {
                plugin_id: "community.bilibili".into(),
                plugin_name: "哔哩哔哩".into(),
                icon: Some("layers".into()),
            },
            layout: Some(LayoutPatch {
                theme_id: Some("plugin:community.bilibili".into()),
                window_frame: Some(WindowFrame::Frameless),
                dock_style: Some(DockStyle::Floating),
                directory_side: Some(Side::Right),
                directory_width: Some(360.0),
                directory_open: Some(true),
                sidebar_mode: Some(SidebarMode::Browse),
                ..Default::default()
            }),
            playback: Some(PlaybackPatch {
                on_eof: Some(OnEof::Next),
                seek_step: Some(5.0),
                sub_pos: Some(85),
                volume_boost: Some(true),
                aspect: Some(AspectMode::Ratio16x9),
                ..Default::default()
            }),
            plugins: None,
            open_source: Some(("community.bilibili".into(), "bili".into())),
        };

        let cur_layout = PresetLayout {
            sidebar_mode: SidebarMode::Browse,
            window_size: Some((1280., 800.)),
            speed: 1.0,
            aspect: AspectMode::Original,
            active_source: None,
        };
        let tr = rt.switch_to_preset(&bili_id, Some(&bili), &mut settings, cur_layout);
        assert_eq!(settings.active_preset, bili_id);
        assert_eq!(settings.theme_id, "plugin:community.bilibili");
        assert_eq!(settings.window_frame, WindowFrame::Frameless);
        assert_eq!(settings.dock_style, DockStyle::Floating);
        assert_eq!(settings.directory_side, Side::Right);
        assert_eq!(settings.directory_width, 360.0);
        assert!(!settings.directory_width_auto);
        assert_eq!(settings.on_eof, OnEof::Next);
        assert_eq!(settings.seek_step, 5.0);
        assert_eq!(settings.sub_pos, 85);
        assert!(settings.volume_boost);
        assert_eq!(tr.sidebar_mode, Some(SidebarMode::Browse));
        assert_eq!(tr.aspect, Some(AspectMode::Ratio16x9));
        assert_eq!(
            tr.open_source,
            Some(("community.bilibili".into(), "bili".into()))
        );
        assert!(!rt.is_modified(&settings));

        // On disk, personal baseline stays clean (only `active_preset` points to B站模式).
        let persisted = Settings::load_from(&settings_path);
        assert_eq!(persisted.active_preset, bili_id);
        assert_eq!(persisted.theme_id, "graphite");
        assert_eq!(persisted.seek_step, 10.0);
        assert_eq!(persisted.sub_pos, 92);
        assert!(!persisted.volume_boost);

        // 2. User tweaks `seek_step` while in B站模式 -> baseline updates and preset becomes modified.
        rt.record_user_edit(&mut settings, PersistMode::Immediate, |s| s.seek_step = 7.0);
        assert!(rt.is_modified(&settings));
        assert_eq!(Settings::load_from(&settings_path).seek_step, 7.0);

        // 3. Switch back to default -> all untouched fields revert to baseline, user's 7.0 stays!
        let tr_back = rt.switch_to_preset(
            "default",
            None,
            &mut settings,
            PresetLayout {
                sidebar_mode: SidebarMode::Browse,
                window_size: Some((1280., 800.)),
                speed: 1.0,
                aspect: AspectMode::Ratio16x9,
                active_source: Some(("community.bilibili".into(), "bili".into())),
            },
        );
        assert_eq!(settings.active_preset, "default");
        assert_eq!(settings.theme_id, "graphite");
        assert_eq!(settings.window_frame, WindowFrame::Standard);
        assert_eq!(settings.dock_style, DockStyle::Standard);
        assert_eq!(settings.directory_side, Side::Left);
        assert_eq!(settings.directory_width, DEFAULT_DIRECTORY_WIDTH);
        assert!(settings.directory_width_auto);
        assert_eq!(settings.on_eof, OnEof::Pause);
        assert_eq!(settings.seek_step, 7.0);
        assert_eq!(settings.sub_pos, 92);
        assert!(!settings.volume_boost);
        assert_eq!(tr_back.sidebar_mode, Some(SidebarMode::Browse));
        assert_eq!(tr_back.aspect, Some(AspectMode::Original));
        assert!(tr_back.restore_local_source);
        assert!(!rt.is_modified(&settings));
    }

    #[test]
    fn capture_scope_window_size_defaults_off_and_sanitizes_fields() {
        let scope = PresetCaptureScope::default();
        assert!(scope.layout && scope.playback && scope.plugins);
        assert!(!scope.window_size);

        let settings = Settings {
            sub_font: "  Inter\u{202E}\nBold  ".into(),
            sub_border_size: 99.0,
            sub_shadow_offset: -3.0,
            sub_back_opacity: 250,
            sub_pos: 200,
            sub_ass_override: AssOverride::Strip,
            deinterlace: DeinterlaceMode::No,
            audio_channels: AudioChannelsMode::Mono,
            audio_eq_preset: AudioEqPreset::BassBoost,
            ..Settings::default()
        };
        let rt = PresetRuntime::new(settings.clone(), None, crate::write_guard::WriteBlock::None);
        let snap = PresetLayout {
            window_size: Some((900., 600.)),
            ..PresetLayout::default()
        };

        let captured = PresetManager::capture_from_current(
            "",
            "Night",
            "desc".into(),
            scope,
            &settings,
            &rt,
            &snap,
            None,
        );
        assert_eq!(captured.layout.as_ref().unwrap().window_size, None);
        assert_eq!(captured.layout.as_ref().unwrap().directory_width, None);
        let pb = captured.playback.as_ref().unwrap();
        assert_eq!(pb.sub_font.as_deref(), Some("InterBold"));
        assert_eq!(pb.sub_border_size, Some(6.0));
        assert_eq!(pb.sub_shadow_offset, Some(0.0));
        assert_eq!(pb.sub_back_opacity, Some(100));
        assert_eq!(pb.sub_pos, Some(150));

        // Opt-in window_size records clamped dimensions.
        let with_win = PresetManager::capture_from_current(
            "",
            "Mini",
            String::new(),
            PresetCaptureScope {
                window_size: true,
                ..scope
            },
            &settings,
            &rt,
            &snap,
            None,
        );
        assert_eq!(
            with_win.layout.as_ref().unwrap().window_size,
            Some((900., 600.))
        );
    }

    #[test]
    fn preset_manager_rolls_back_crud_on_save_failure_and_caps_slugs_and_plugin_patches() {
        use super::{
            MAX_PLUGIN_PATCH_ENTRIES, PluginPatch, is_valid_custom_slug,
            validate_custom_presets_list,
        };

        // 1. Colliding 64-byte preferred slug must stay <= 64 bytes and pass is_valid_custom_slug.
        let dir = TestDir::new("presets-crud-rollback");
        let file = dir.join("presets.json");
        let mut mgr = PresetManager::load_from(&file);
        let long_slug = "a".repeat(64);
        let mk = |id: &str, name: &str| WorkspacePreset {
            id: id.into(),
            name: name.into(),
            description: "desc".into(),
            origin: PresetOrigin::Custom,
            layout: None,
            playback: None,
            plugins: Some(PluginPatch {
                enable_plugins: (0..100).map(|i| format!("vendor.en-{i:03}")).collect(),
                disable_plugins: (0..100).map(|i| format!("vendor.dis-{i:03}")).collect(),
            }),
            open_source: None,
        };
        let first_id = mgr.save_custom(mk(&long_slug, "First")).unwrap();
        let second_id = mgr.save_custom(mk(&long_slug, "Second")).unwrap();
        assert_eq!(first_id, long_slug);
        assert!(is_valid_custom_slug(&second_id));
        assert!(second_id.len() <= 64);
        assert_ne!(first_id, second_id);

        // PluginPatch lists are capped at MAX_PLUGIN_PATCH_ENTRIES.
        let saved_first = mgr.get(&first_id).unwrap();
        assert_eq!(
            saved_first.plugins.as_ref().unwrap().enable_plugins.len(),
            MAX_PLUGIN_PATCH_ENTRIES
        );
        assert_eq!(
            saved_first.plugins.as_ref().unwrap().disable_plugins.len(),
            MAX_PLUGIN_PATCH_ENTRIES
        );
        // Reloading from disk preserves both slugs cleanly.
        let reloaded = PresetManager::load_from(&file);
        assert!(reloaded.get(&first_id).is_some());
        assert!(reloaded.get(&second_id).is_some());

        // 2. Replace backing path with an unwritable directory so every CRUD save() fails and
        //    must roll back in-memory mutations identically.
        let bad_dir = dir.join("not-a-file-dir");
        std::fs::create_dir(&bad_dir).unwrap();
        let mut failing = PresetManager {
            presets: mgr.presets.clone(),
            backing_path: Some(bad_dir),
            write_guard: super::WriteGuard::default(),
        };
        let before = failing.presets.clone();
        assert!(failing.save_custom(mk("third", "Third")).is_err());
        assert_eq!(failing.presets, before);

        assert!(
            failing
                .rename_custom(&first_id, "Renamed", "NewDesc")
                .is_err()
        );
        assert_eq!(failing.presets, before);

        let rt = PresetRuntime::new(
            Settings::default(),
            None,
            crate::write_guard::WriteBlock::None,
        );
        assert!(
            failing
                .update_from_current(
                    &first_id,
                    PresetCaptureScope::default(),
                    &Settings::default(),
                    &rt,
                    &PresetLayout::default(),
                )
                .is_err()
        );
        assert_eq!(failing.presets, before);

        assert!(failing.delete_custom(&first_id).is_err());
        assert_eq!(failing.presets, before);

        // 3. validate_custom_presets_list rejects batches exceeding MAX_PRESETS_FILE_BYTES early.
        let huge_plugins: Vec<String> = (0..MAX_PLUGIN_PATCH_ENTRIES)
            .map(|i| format!("{}.{i:03}", "x".repeat(120)))
            .collect();
        let huge_batch: Vec<WorkspacePreset> = (0..super::MAX_CUSTOM_PRESETS)
            .map(|i| WorkspacePreset {
                id: format!("huge-{i:02}"),
                name: "Huge".into(),
                description: "d".repeat(160),
                origin: PresetOrigin::Custom,
                layout: None,
                playback: None,
                plugins: Some(PluginPatch {
                    enable_plugins: huge_plugins.clone(),
                    disable_plugins: (0..MAX_PLUGIN_PATCH_ENTRIES)
                        .map(|j| format!("{}.{j:03}", "y".repeat(120)))
                        .collect(),
                }),
                open_source: None,
            })
            .collect();
        assert!(validate_custom_presets_list(huge_batch).is_err());
    }

    #[test]
    fn is_builtin_id_matches_builtin_presets_and_fallback_theme_preserves_baseline() {
        let builtins = PresetManager::builtin_presets();
        for preset in &builtins {
            assert!(PresetManager::is_builtin_id(&preset.id));
        }
        assert!(!PresetManager::is_builtin_id("custom-preset"));
        assert!(!PresetManager::is_builtin_id(""));

        // Regression: falling back a rejected preset theme to `"graphite"` when the user's
        // baseline theme is another theme (e.g. an unavailable plugin theme) must NOT corrupt
        // `baseline.theme_id` when the user edits an unrelated setting.
        let dir = TestDir::new("presets-fallback-theme-baseline");
        let settings_path = dir.join("settings.conf");
        let mut settings = Settings {
            theme_id: "plugin:my-daily-theme".into(),
            seek_step: 10.0,
            ..Settings::default()
        };
        settings.save_to(&settings_path).unwrap();
        let mut rt = PresetRuntime::new(
            settings.clone(),
            Some(settings_path.clone()),
            crate::write_guard::WriteBlock::None,
        );
        let preset = WorkspacePreset {
            id: "themed-custom".into(),
            name: "Themed".into(),
            description: String::new(),
            origin: PresetOrigin::Custom,
            layout: Some(LayoutPatch {
                theme_id: Some("plugin:missing-preset-theme".into()),
                ..Default::default()
            }),
            playback: None,
            plugins: None,
            open_source: None,
        };
        rt.switch_to_preset(
            "themed-custom",
            Some(&preset),
            &mut settings,
            PresetLayout::default(),
        );
        assert_eq!(settings.theme_id, "plugin:missing-preset-theme");

        rt.fallback_rejected_theme(&mut settings, "graphite");
        assert_eq!(settings.theme_id, "graphite");
        assert!(!rt.is_modified(&settings));

        // User changes an unrelated field; baseline.theme_id must remain intact on disk.
        rt.record_user_edit(&mut settings, PersistMode::Immediate, |s| s.seek_step = 5.0);
        assert_eq!(rt.baseline().theme_id, "plugin:my-daily-theme");
        assert_eq!(
            Settings::load_from(&settings_path).theme_id,
            "plugin:my-daily-theme"
        );
        assert_eq!(Settings::load_from(&settings_path).seek_step, 5.0);

        // Switching back to default restores baseline.theme_id while keeping the seek_step edit.
        rt.switch_to_preset("default", None, &mut settings, PresetLayout::default());
        assert_eq!(settings.theme_id, "plugin:my-daily-theme");
        assert_eq!(settings.seek_step, 5.0);
    }

    #[test]
    fn preset_playback_on_eof_supports_repeat_all_and_shuffle_with_baseline_isolation() {
        let dir = TestDir::new("presets-on-eof-modes");
        let presets_path = dir.join("presets.json");
        let settings_path = dir.join("settings.conf");
        let mut settings = Settings {
            on_eof: OnEof::Next,
            ..Settings::default()
        };
        settings.save_to(&settings_path).unwrap();

        let mut mgr = PresetManager::load_from(&presets_path);
        for (id, mode) in [
            ("binge-repeat", OnEof::RepeatAll),
            ("music-shuffle", OnEof::Shuffle),
        ] {
            mgr.save_custom(WorkspacePreset {
                id: id.into(),
                name: id.into(),
                description: String::new(),
                origin: PresetOrigin::Custom,
                layout: None,
                playback: Some(PlaybackPatch {
                    on_eof: Some(mode),
                    ..Default::default()
                }),
                plugins: None,
                open_source: None,
            })
            .unwrap();
        }
        let reloaded = PresetManager::load_from(&presets_path);
        assert_eq!(
            reloaded
                .get("binge-repeat")
                .and_then(|p| p.playback.as_ref())
                .and_then(|pb| pb.on_eof),
            Some(OnEof::RepeatAll)
        );
        assert_eq!(
            reloaded
                .get("music-shuffle")
                .and_then(|p| p.playback.as_ref())
                .and_then(|pb| pb.on_eof),
            Some(OnEof::Shuffle)
        );

        let mut rt = PresetRuntime::new(
            settings.clone(),
            Some(settings_path.clone()),
            crate::write_guard::WriteBlock::None,
        );
        rt.switch_to_preset(
            "music-shuffle",
            reloaded.get("music-shuffle"),
            &mut settings,
            PresetLayout::default(),
        );
        assert_eq!(settings.on_eof, OnEof::Shuffle);
        rt.switch_to_preset("default", None, &mut settings, PresetLayout::default());
        assert_eq!(settings.on_eof, OnEof::Next);
        assert_eq!(Settings::load_from(&settings_path).on_eof, OnEof::Next);
    }

    #[test]
    fn study_preset_toggles_dock_precision_controls_with_baseline_isolation_and_capture() {
        let dir = TestDir::new("presets-study-precision");
        let settings_path = dir.join("settings.conf");
        let mut settings = Settings::default();
        settings.save_to(&settings_path).unwrap();

        let mgr = PresetManager::in_memory();
        let study = mgr.get("study").expect("builtin study preset");
        let mut rt = PresetRuntime::new(
            settings.clone(),
            Some(settings_path.clone()),
            crate::write_guard::WriteBlock::None,
        );

        rt.switch_to_preset("study", Some(study), &mut settings, PresetLayout::default());
        assert!(settings.dock_precision_controls);
        assert!(!rt.is_modified(&settings));
        assert!(!Settings::load_from(&settings_path).dock_precision_controls);

        let captured = PresetManager::capture_from_current(
            "",
            "StudyCopy",
            String::new(),
            PresetCaptureScope::default(),
            &settings,
            &rt,
            &PresetLayout::default(),
            None,
        );
        assert_eq!(
            captured.layout.as_ref().unwrap().dock_precision_controls,
            Some(true)
        );

        rt.switch_to_preset("default", None, &mut settings, PresetLayout::default());
        assert!(!settings.dock_precision_controls);
        assert!(!Settings::load_from(&settings_path).dock_precision_controls);
    }

    #[test]
    fn stale_preset_edits_never_overwrite_a_new_or_changed_list() {
        let dir = TestDir::new("stale-presets");
        let path = dir.join("presets.json");
        let mut first = PresetManager::load_from(&path);
        let mut second = first.clone();
        let mut source = first.get("study").unwrap().clone();
        // A value that requires correctly rounded JSON -> f64 conversion.
        source.playback.as_mut().unwrap().speed = Some(1.0593082811131607);
        let id = first.duplicate_as_custom(&source, "Alpha").unwrap();
        let original = std::fs::read(&path).unwrap();
        assert!(second.duplicate_as_custom(&source, "Bravo").is_err());
        assert!(second.custom_presets().is_empty());
        assert_eq!(std::fs::read(&path).unwrap(), original);
        let mut second = PresetManager::load_from(&path);
        assert_eq!(first.list(), second.list());
        assert!(first.rename_custom(&id, "New", "").unwrap());
        let renamed = std::fs::read(&path).unwrap();
        assert!(second.rename_custom(&id, "Late", "").is_err());
        assert!(second.delete_custom(&id).is_err());
        assert!(second.save().is_err());
        assert!(!second.is_write_blocked());
        assert_eq!(second.get(&id).unwrap().name, "Alpha");
        assert_eq!(std::fs::read(&path).unwrap(), renamed);
        assert!(first.delete_custom(&id).unwrap());
        assert!(PresetManager::load_from(&path).custom_presets().is_empty());
    }

    #[test]
    fn preset_manager_save_fails_closed_on_late_disk_corruption_or_future_unknown_field() {
        let dir = TestDir::new("presets-late-corrupt");
        let path = dir.join("presets.json");
        let mut mgr = PresetManager::load_from(&path);
        let first = WorkspacePreset {
            id: "alpha".into(),
            name: "Alpha".into(),
            description: String::new(),
            origin: PresetOrigin::Custom,
            layout: None,
            playback: None,
            plugins: None,
            open_source: None,
        };
        mgr.save_custom(first).unwrap();
        assert!(!mgr.is_write_blocked());

        // Replace presets.json on disk with a newer-schema entry containing an unknown field.
        let future_json = r#"[{"id":"alpha","name":"Alpha","description":"","future_v2":true}]"#;
        std::fs::write(&path, future_json).unwrap();
        let second = WorkspacePreset {
            id: "beta".into(),
            name: "Beta".into(),
            description: String::new(),
            origin: PresetOrigin::Custom,
            layout: None,
            playback: None,
            plugins: None,
            open_source: None,
        };
        assert!(mgr.save_custom(second.clone()).is_err());
        assert!(mgr.is_write_blocked());
        assert!(mgr.get("beta").is_none());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), future_json);

        // Replacing presets.json with a directory fails the save without latching write_blocked,
        // and recovers once the directory obstruction is removed.
        let io_path = dir.join("presets-io.json");
        let mut io_mgr = PresetManager::load_from(&io_path);
        std::fs::create_dir_all(&io_path).unwrap();
        assert!(io_mgr.save_custom(second.clone()).is_err());
        assert!(!io_mgr.is_write_blocked());
        assert!(io_mgr.get("beta").is_none());
        std::fs::remove_dir_all(&io_path).unwrap();
        assert_eq!(io_mgr.save_custom(second).unwrap(), "beta");
    }

    #[test]
    fn builtin_presets_provide_localized_names_and_descriptions() {
        use crate::locale::UiLocale;

        for preset in PresetManager::builtin_presets() {
            assert_eq!(preset.localized_name(UiLocale::ZhHans), preset.name);
            assert_eq!(
                preset.localized_description(UiLocale::ZhHans),
                preset.description
            );
            let en_name = preset.localized_name(UiLocale::En);
            let en_desc = preset.localized_description(UiLocale::En);
            assert!(!en_name.is_empty() && en_name != preset.name);
            assert!(!en_desc.is_empty() && en_desc != preset.description);
        }

        let custom = WorkspacePreset {
            id: "default".into(),
            name: "My Custom".into(),
            description: "Custom desc".into(),
            origin: PresetOrigin::Custom,
            layout: None,
            playback: None,
            plugins: None,
            open_source: None,
        };
        assert_eq!(custom.localized_name(UiLocale::En), "My Custom");
        assert_eq!(custom.localized_description(UiLocale::En), "Custom desc");
    }

    #[test]
    fn profile_restore_pending_arms_restore_conflict_on_load_and_runtime_save() {
        use crate::write_guard::WriteBlock;

        let dir = TestDir::new("presets-restore-pending");
        let settings_path = dir.join("settings.conf");
        let presets_path = dir.join("presets.json");
        let keymap_path = dir.join("keymap.json");
        std::fs::write(&settings_path, "volume = 70\n").unwrap();
        std::fs::write(&presets_path, "[]").unwrap();
        std::fs::write(&keymap_path, r#"{"scheme":"iris","overrides":{}}"#).unwrap();

        // Plant a pending restore journal in the profile directory.
        let journal = crate::profile_restore::journal_path(&settings_path);
        std::fs::write(&journal, b"pending").unwrap();

        let loaded_settings = Settings::load_from_checked(&settings_path);
        assert!(loaded_settings.is_write_blocked());
        assert_eq!(loaded_settings.write_block(), WriteBlock::RestoreConflict);

        let loaded_presets = PresetManager::load_from(&presets_path);
        assert!(loaded_presets.is_write_blocked());
        assert!(loaded_presets.has_restore_conflict());

        let loaded_keymap = crate::keymap::Keymap::load_from(&keymap_path);
        assert!(loaded_keymap.is_write_blocked());
        assert!(loaded_keymap.has_restore_conflict());

        // A live PresetRuntime encountering a pending restore journal during save
        // must latch RestoreConflict instead of treating WouldBlock as a plain retry.
        let mut rt = PresetRuntime::new(
            Settings::default(),
            Some(settings_path.clone()),
            WriteBlock::None,
        );
        let mut active = Settings::default();
        rt.record_user_edit(&mut active, PersistMode::Immediate, |s| {
            s.volume = Some(45.0)
        });
        assert!(rt.is_settings_write_blocked());
        assert!(rt.has_restore_conflict());
        assert!(!rt.settings_save_pending());

        // Calling reset_baseline_from_import while the journal is still pending must
        // NOT clear RestoreConflict.
        rt.reset_baseline_from_import(&active);
        assert!(rt.is_settings_write_blocked());
        assert!(rt.has_restore_conflict());

        // Removing the journal allows a committed import to clear the write block.
        std::fs::remove_file(&journal).unwrap();
        rt.reset_baseline_from_import(&active);
        assert!(!rt.is_settings_write_blocked());
        assert!(!rt.has_restore_conflict());
    }

    #[test]
    fn deferred_user_edits_isolate_dirty_flag_from_error_retry_and_flush_cleanly() {
        use crate::write_guard::WriteBlock;

        let dir = crate::test_util::TestDir::new("preset-rt-deferred");
        let settings_path = dir.join("settings.conf");
        let mut rt = PresetRuntime::new(
            Settings::default(),
            Some(settings_path.clone()),
            WriteBlock::None,
        );

        // Deferred edit updates baseline in memory without touching disk or arming error banner.
        let edit = |s: &mut Settings| {
            s.volume = Some(42.0);
            s.speed = Some(1.35);
        };
        assert!(rt.record_user_edit(&mut Settings::default(), PersistMode::Deferred, edit));
        assert!(rt.has_deferred_save());
        assert!(!rt.settings_save_pending());
        assert_eq!(rt.baseline().volume, Some(42.0));
        assert_eq!(rt.baseline().speed, Some(1.35));
        assert!(!settings_path.exists());

        // Flushing writes cleanly and clears deferred dirty state.
        assert!(rt.flush_deferred_save());
        assert!(!rt.has_deferred_save());
        assert!(!rt.settings_save_pending());
        let saved = Settings::load_from(&settings_path);
        assert_eq!(saved.volume, Some(42.0));
        assert_eq!(saved.speed, Some(1.35));

        // Transient flush error promotes dirty state into `settings_save_pending`.
        let dir_blocker = dir.join("blocked-settings.conf");
        std::fs::create_dir(&dir_blocker).unwrap();
        let mut failing_rt = PresetRuntime::new(
            Settings::default(),
            Some(dir_blocker.clone()),
            WriteBlock::None,
        );
        assert!(failing_rt.record_user_edit(&mut Settings::default(), PersistMode::Deferred, edit));
        assert!(!failing_rt.settings_save_pending());
        assert!(!failing_rt.flush_deferred_save());
        assert!(!failing_rt.has_deferred_save());
        assert!(failing_rt.settings_save_pending());

        // Under Fail-Closed write block, deferred edits never arm a dirty flush or write.
        let corrupt_path = dir.join("corrupt.conf");
        let corrupt = "not_a_key_value_line\n";
        std::fs::write(&corrupt_path, corrupt).unwrap();
        let mut blocked_rt = PresetRuntime::new(
            Settings::default(),
            Some(corrupt_path.clone()),
            WriteBlock::LoadError,
        );
        assert!(blocked_rt.record_user_edit(&mut Settings::default(), PersistMode::Deferred, edit));
        assert!(!blocked_rt.has_deferred_save());
        assert!(!blocked_rt.flush_deferred_save());
        assert_eq!(std::fs::read_to_string(&corrupt_path).unwrap(), corrupt);
    }

    #[test]
    fn cinema_preset_preserves_user_on_eof_across_activation_and_cold_startup() {
        let dir = TestDir::new("cinema-preserves-on-eof");
        let settings_path = dir.join("settings.conf");
        let mut settings = Settings {
            on_eof: OnEof::Next,
            ..Settings::default()
        };
        settings.save_to(&settings_path).unwrap();

        let mgr = PresetManager::in_memory();
        let cinema = mgr.get("cinema").expect("builtin cinema preset");
        assert!(cinema.playback.is_none());

        let mut rt = PresetRuntime::new(
            settings.clone(),
            Some(settings_path.clone()),
            crate::write_guard::WriteBlock::None,
        );
        rt.switch_to_preset(
            "cinema",
            Some(cinema),
            &mut settings,
            PresetLayout::default(),
        );
        assert_eq!(settings.on_eof, OnEof::Next);
        assert!(!rt.is_modified(&settings));

        // Changing `on_eof` while `"cinema"` is active persists cleanly and survives cold restart.
        rt.record_user_edit(&mut settings, PersistMode::Immediate, |s| {
            s.on_eof = OnEof::RepeatAll
        });
        assert!(!rt.is_modified(&settings));

        let mut reloaded = Settings::load_from(&settings_path);
        assert_eq!(reloaded.active_preset, "cinema");
        assert_eq!(reloaded.on_eof, OnEof::RepeatAll);
        let mut cold_rt = PresetRuntime::new(
            reloaded.clone(),
            Some(settings_path),
            crate::write_guard::WriteBlock::None,
        );
        cold_rt.apply_startup_preset(cinema, &mut reloaded, PresetLayout::default());
        assert_eq!(reloaded.on_eof, OnEof::RepeatAll);
        assert!(!cold_rt.is_modified(&reloaded));
    }

    #[test]
    fn sync_external_runtime_keeps_window_local_previous_layout_and_unapplied_window_fields_isolated()
     {
        let base = Settings {
            theme_id: "graphite".into(),
            directory_open: false,
            speed: Some(1.0),
            ..Settings::default()
        };
        let mut win1_settings = base.clone();
        let mut win1_rt =
            PresetRuntime::new(base.clone(), None, crate::write_guard::WriteBlock::None);

        let mut win2_settings = Settings {
            directory_open: true,
            window_width: Some(1280.),
            window_height: Some(720.),
            ..base.clone()
        };
        let mut win2_rt =
            PresetRuntime::new(base.clone(), None, crate::write_guard::WriteBlock::None);

        // Window 1 enters a preset with window_size, speed, aspect, sidebar_mode, and open_source
        // starting from Window 1's own pre-preset layout (1920x1080, 2.0x, 16:9, Playlist, plugin source).
        let rich_preset = WorkspacePreset {
            id: "rich-mode".into(),
            name: "Rich".into(),
            description: String::new(),
            origin: PresetOrigin::Custom,
            layout: Some(LayoutPatch {
                theme_id: Some("oled".into()),
                directory_open: Some(false),
                always_on_top: Some(AlwaysOnTopMode::Always),
                window_size: Some((640., 360.)),
                sidebar_mode: Some(SidebarMode::Browse),
                ..Default::default()
            }),
            playback: Some(PlaybackPatch {
                speed: Some(1.5),
                aspect: Some(AspectMode::Ratio4x3),
                ..Default::default()
            }),
            plugins: None,
            open_source: Some(("vendor.plug".into(), "feed".into())),
        };
        let win1_prev_layout = PresetLayout {
            sidebar_mode: SidebarMode::Playlist,
            window_size: Some((1920., 1080.)),
            speed: 2.0,
            aspect: AspectMode::Ratio16x9,
            active_source: Some(("vendor.other".into(), "history".into())),
        };
        win1_rt.switch_to_preset(
            "rich-mode",
            Some(&rich_preset),
            &mut win1_settings,
            win1_prev_layout,
        );
        assert!(win1_rt.owns_window_size());

        // Sync shared settings + PresetRuntime to Window 2 while keeping Window 2's local geometry.
        let mut merged_win2 = win1_settings.clone();
        merged_win2.directory_open = win2_settings.directory_open;
        merged_win2.always_on_top_mode = win2_settings.always_on_top_mode;
        merged_win2.window_width = win2_settings.window_width;
        merged_win2.window_height = win2_settings.window_height;
        win2_settings = merged_win2;
        win2_rt.sync_external_runtime(&win1_rt, &win2_settings);

        assert!(!win2_rt.owns_window_size());
        assert!(!win2_rt.is_modified(&win2_settings));

        // Reverting to `"default"` on Window 2 must NOT hijack Window 2 with Window 1's
        // 1920x1080 size, 2.0x speed, 16:9 aspect, Playlist mode, or plugin source.
        let revert_tr = win2_rt.switch_to_preset(
            "default",
            None,
            &mut win2_settings,
            PresetLayout {
                sidebar_mode: SidebarMode::Browse,
                window_size: Some((1280., 720.)),
                speed: 1.5,
                aspect: AspectMode::Original,
                active_source: None,
            },
        );
        assert_eq!(win2_settings.theme_id, "graphite");
        assert!(win2_settings.directory_open);
        assert_eq!(win2_settings.window_width, Some(1280.));
        assert_eq!(win2_settings.window_height, Some(720.));
        assert_eq!(revert_tr.window_size, None);
        assert_eq!(revert_tr.speed, Some(1.0));
        assert_eq!(revert_tr.sidebar_mode, None);
        assert_eq!(revert_tr.aspect, None);
        assert_eq!(revert_tr.open_source, None);
        assert!(!revert_tr.restore_local_source);
    }
}
