//! Sparse `1B+` workspace presets (`LayoutPatch`, `PlaybackPatch`, `PluginPatch`)
//! and reversible personal-baseline runtime (`PresetRuntime`).

mod runtime;

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::fs_util;
use crate::player::AspectMode;
use crate::settings::{
    AssOverride, AudioChannelsMode, AudioEqPreset, DEFAULT_DIRECTORY_WIDTH, DeinterlaceMode,
    MAX_DIRECTORY_WIDTH, MAX_SPEED, MAX_SUB_BACK_OPACITY, MAX_SUB_BORDER_SIZE, MAX_SUB_SCALE,
    MAX_SUB_SHADOW_OFFSET, MIN_DIRECTORY_WIDTH, MIN_SPEED, MIN_SUB_BACK_OPACITY,
    MIN_SUB_BORDER_SIZE, MIN_SUB_SCALE, MIN_SUB_SHADOW_OFFSET, OnEof, OsdAnchor, PhotoDefault,
    Settings, Side, sanitize_sub_font,
};

pub use runtime::PresetRuntime;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PresetCaptureScope {
    pub layout: bool,
    pub playback: bool,
    pub plugins: bool,
}

impl Default for PresetCaptureScope {
    fn default() -> Self {
        Self {
            layout: true,
            playback: true,
            plugins: true,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SidebarMode {
    #[default]
    Files,
    Sources,
    Queue,
    Plugins,
}

/// Sparse layout, window geometry, theme, and control-bar chrome patch.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LayoutPatch {
    pub directory_side: Option<Side>,
    pub directory_width: Option<f32>,
    pub directory_open: Option<bool>,
    pub sidebar_mode: Option<SidebarMode>,
    pub window_size: Option<(f32, f32)>,
    pub always_on_top: Option<bool>,
    pub photo_filmstrip: Option<bool>,
    pub theme_id: Option<String>,
    pub floating_dock: Option<bool>,
    pub hide_titlebar: Option<bool>,
    pub show_titlebar_meta: Option<bool>,
    pub compact_controls: Option<bool>,
    pub layout_template: Option<String>,
    pub osd_anchor: Option<OsdAnchor>,
    pub shell_layout: Option<serde_json::Value>,
}

/// Sparse playback policy patch.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PlaybackPatch {
    pub speed: Option<f64>,
    pub on_eof: Option<OnEof>,
    pub seek_step: Option<f64>,
    pub sub_scale: Option<f64>,
    pub sub_font: Option<String>,
    pub sub_border_size: Option<f64>,
    pub sub_shadow_offset: Option<f64>,
    pub sub_back_opacity: Option<u8>,
    pub sub_ass_override: Option<AssOverride>,
    pub deinterlace: Option<DeinterlaceMode>,
    pub audio_channels: Option<AudioChannelsMode>,
    pub audio_eq_preset: Option<AudioEqPreset>,
    pub aspect: Option<AspectMode>,
    pub photo_default: Option<PhotoDefault>,
    pub single_click_pause: Option<bool>,
}

/// Explicit plugin enable/disable delta and entry/exit command hooks.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginPatch {
    #[serde(default)]
    pub enable_plugins: Vec<String>,
    #[serde(default)]
    pub disable_plugins: Vec<String>,
    #[serde(default)]
    pub plugin_commands: Vec<(String, String)>,
    #[serde(default)]
    pub on_exit_commands: Vec<(String, String)>,
}

/// Named sparse workspace preset (`1B+` model).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WorkspacePreset {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub builtin: bool,
    #[serde(default)]
    pub layout: Option<LayoutPatch>,
    #[serde(default)]
    pub playback: Option<PlaybackPatch>,
    #[serde(default)]
    pub plugins: Option<PluginPatch>,
}

macro_rules! def_preset_bits {
    ($(($idx:expr, $name:ident, $eq:expr, $cp:expr)),+ $(,)?) => {
        mod mask { $(pub const $name: u32 = 1 << $idx;)+ }
        const ALL_BITS: &[u32] = &[$(mask::$name),+];
        fn field_matches(bit: u32, a: &Settings, b: &Settings) -> bool {
            match bit { $(mask::$name => ($eq as fn(&Settings, &Settings) -> bool)(a, b),)+ _ => true }
        }
        fn copy_masked_fields(bits: u32, dst: &mut Settings, src: &Settings) {
            $(if bits & mask::$name != 0 { ($cp as fn(&mut Settings, &Settings))(dst, src); })+
        }
    };
}

fn window_dimension_matches(a: Option<f32>, b: Option<f32>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => (a - b).abs() <= 1.,
        _ => a == b,
    }
}

def_preset_bits! {
    (0, DIR_SIDE, |a, b| a.directory_side == b.directory_side, |d, s| d.directory_side = s.directory_side),
    (1, DIR_WIDTH, |a, b| (a.directory_width - b.directory_width).abs() <= 0.5, |d, s| d.directory_width = s.directory_width),
    (2, DIR_OPEN, |a, b| a.directory_open == b.directory_open, |d, s| d.directory_open = s.directory_open),
    (3, WIN_SIZE, |a, b| window_dimension_matches(a.window_width, b.window_width) && window_dimension_matches(a.window_height, b.window_height), |d, s| { d.window_width = s.window_width; d.window_height = s.window_height; }),
    (4, ON_TOP, |a, b| a.always_on_top == b.always_on_top, |d, s| d.always_on_top = s.always_on_top),
    (5, FILMSTRIP, |a, b| a.photo_filmstrip == b.photo_filmstrip, |d, s| d.photo_filmstrip = s.photo_filmstrip),
    (6, THEME, |a, b| a.theme_id == b.theme_id, |d, s| d.theme_id.clone_from(&s.theme_id)),
    (7, FLOAT_DOCK, |a, b| a.floating_dock == b.floating_dock, |d, s| d.floating_dock = s.floating_dock),
    (8, TITLE_META, |a, b| a.show_titlebar_meta == b.show_titlebar_meta, |d, s| d.show_titlebar_meta = s.show_titlebar_meta),
    (9, COMPACT, |a, b| a.compact_controls == b.compact_controls, |d, s| d.compact_controls = s.compact_controls),
    (10, HIDE_TITLEBAR, |a, b| a.hide_titlebar == b.hide_titlebar, |d, s| d.hide_titlebar = s.hide_titlebar),
    (11, SPEED, |a, b| a.speed.zip(b.speed).map_or(a.speed.is_none() && b.speed.is_none(), |(x, y)| (x - y).abs() <= 1e-4), |d, s| d.speed = s.speed),
    (12, ON_EOF, |a, b| a.on_eof == b.on_eof, |d, s| d.on_eof = s.on_eof),
    (13, SEEK_STEP, |a, b| (a.seek_step - b.seek_step).abs() <= 1e-4, |d, s| d.seek_step = s.seek_step),
    (14, SUB_SCALE, |a, b| (a.sub_scale - b.sub_scale).abs() <= 1e-4, |d, s| d.sub_scale = s.sub_scale),
    (15, PHOTO_DEF, |a, b| a.photo_default == b.photo_default, |d, s| d.photo_default = s.photo_default),
    (16, CLICK_PAUSE, |a, b| a.single_click_pause == b.single_click_pause, |d, s| d.single_click_pause = s.single_click_pause),
    (17, LAYOUT_TPL, |a, b| a.layout_template == b.layout_template, |d, s| d.layout_template.clone_from(&s.layout_template)),
    (18, OSD_ANCHOR, |a, b| a.osd_anchor == b.osd_anchor, |d, s| d.osd_anchor = s.osd_anchor),
    (19, SUB_FONT, |a, b| a.sub_font == b.sub_font, |d, s| d.sub_font.clone_from(&s.sub_font)),
    (20, SUB_BORDER, |a, b| (a.sub_border_size - b.sub_border_size).abs() <= 1e-4, |d, s| d.sub_border_size = s.sub_border_size),
    (21, SUB_SHADOW, |a, b| (a.sub_shadow_offset - b.sub_shadow_offset).abs() <= 1e-4, |d, s| d.sub_shadow_offset = s.sub_shadow_offset),
    (22, SUB_BACK_OP, |a, b| a.sub_back_opacity == b.sub_back_opacity, |d, s| d.sub_back_opacity = s.sub_back_opacity),
    (23, SUB_ASS_OVR, |a, b| a.sub_ass_override == b.sub_ass_override, |d, s| d.sub_ass_override = s.sub_ass_override),
    (24, DEINTERLACE, |a, b| a.deinterlace == b.deinterlace, |d, s| d.deinterlace = s.deinterlace),
    (25, AUDIO_CH, |a, b| a.audio_channels == b.audio_channels, |d, s| d.audio_channels = s.audio_channels),
    (26, AUDIO_EQ, |a, b| a.audio_eq_preset == b.audio_eq_preset, |d, s| d.audio_eq_preset = s.audio_eq_preset),
}

pub const DEFAULT_WINDOW_SIZE: (f32, f32) = (1440., 900.);

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PresetLayout {
    pub sidebar_mode: SidebarMode,
    pub window_size: Option<(f32, f32)>,
}

/// Imperative side-effects produced when switching workspace presets.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PresetTransition {
    pub preset_id: String,
    pub sidebar_mode: Option<SidebarMode>,
    pub window_size: Option<(f32, f32)>,
    pub aspect: Option<AspectMode>,
    pub speed: Option<f64>,
    pub on_exit_commands: Vec<(String, String)>,
    pub plugin_commands: Vec<(String, String)>,
}

pub fn presets_path() -> Option<PathBuf> {
    std::env::var_os("IRIS_PRESETS")
        .map(PathBuf::from)
        .or_else(|| fs_util::data_dir().map(|d| d.join("presets.json")))
}

pub(crate) fn is_valid_slug(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
}

fn set_plugin_disabled(list: &mut Vec<String>, id: &str, disabled: bool) {
    if disabled && !list.iter().any(|x| x == id) {
        list.push(id.to_string());
    } else if !disabled {
        list.retain(|x| x != id);
    }
}

fn clamp_opt(v: Option<f64>, min: f64, max: f64) -> Option<f64> {
    v.filter(|x| x.is_finite()).map(|x| x.clamp(min, max))
}

fn sanitize_control_text(raw: &str) -> String {
    raw.chars()
        .filter(|c| !c.is_control())
        .collect::<String>()
        .trim()
        .to_string()
}

fn sanitize_id_item(raw: &str) -> Option<String> {
    if raw.contains(',') || raw.chars().any(char::is_control) {
        return None;
    }
    let clean = raw.trim();
    (!clean.is_empty()).then(|| clean.to_string())
}

fn sanitize_id_list(list: &mut Vec<String>) {
    *list = list.iter().filter_map(|id| sanitize_id_item(id)).collect();
}

fn sanitize_command_pairs(pairs: &mut Vec<(String, String)>) {
    *pairs = pairs
        .iter()
        .filter_map(|(plugin_id, cmd_id)| {
            Some((sanitize_id_item(plugin_id)?, sanitize_id_item(cmd_id)?))
        })
        .collect();
}

pub(crate) fn sanitize_preset(preset: &mut WorkspacePreset) {
    preset.builtin = false;
    preset.name = sanitize_control_text(&preset.name);
    preset.description = sanitize_control_text(&preset.description);
    if let Some(l) = &mut preset.layout {
        l.directory_width = l.directory_width.map(|w| {
            if w.is_finite() {
                w.clamp(MIN_DIRECTORY_WIDTH, MAX_DIRECTORY_WIDTH)
            } else {
                DEFAULT_DIRECTORY_WIDTH
            }
        });
        l.window_size = l.window_size.and_then(|(w, h)| {
            (w.is_finite() && h.is_finite()).then_some((w.clamp(480., 7680.), h.clamp(300., 4320.)))
        });
        l.theme_id = l.theme_id.as_ref().and_then(|t| {
            let clean = sanitize_control_text(t);
            (!clean.is_empty()).then_some(clean)
        });
        l.layout_template = l.layout_template.as_ref().and_then(|t| {
            let clean = sanitize_control_text(t);
            (!clean.is_empty()).then_some(clean)
        });
    }
    if let Some(pb) = &mut preset.playback {
        pb.speed = clamp_opt(pb.speed, MIN_SPEED, MAX_SPEED);
        pb.seek_step = clamp_opt(pb.seek_step, 1.0, 60.0);
        pb.sub_scale = clamp_opt(pb.sub_scale, MIN_SUB_SCALE, MAX_SUB_SCALE);
        pb.sub_font = pb.sub_font.as_deref().map(sanitize_sub_font);
        pb.sub_border_size =
            clamp_opt(pb.sub_border_size, MIN_SUB_BORDER_SIZE, MAX_SUB_BORDER_SIZE);
        pb.sub_shadow_offset = clamp_opt(
            pb.sub_shadow_offset,
            MIN_SUB_SHADOW_OFFSET,
            MAX_SUB_SHADOW_OFFSET,
        );
        pb.sub_back_opacity = pb
            .sub_back_opacity
            .map(|v| v.clamp(MIN_SUB_BACK_OPACITY, MAX_SUB_BACK_OPACITY));
    }
    if let Some(pl) = &mut preset.plugins {
        sanitize_id_list(&mut pl.enable_plugins);
        sanitize_id_list(&mut pl.disable_plugins);
        sanitize_command_pairs(&mut pl.plugin_commands);
        sanitize_command_pairs(&mut pl.on_exit_commands);
    }
}

#[derive(Clone, Debug)]
pub struct PresetManager {
    presets: Vec<WorkspacePreset>,
    backing_path: Option<PathBuf>,
    write_blocked: bool,
}

impl Default for PresetManager {
    fn default() -> Self {
        Self {
            presets: Self::builtin_presets(),
            backing_path: None,
            write_blocked: false,
        }
    }
}

macro_rules! builtin_list {
    ($(($id:expr, $l:expr, $pb:expr, $pl:expr)),+ $(,)?) => {
        vec![$(WorkspacePreset {
            id: $id.into(), name: String::new(), description: String::new(),
            builtin: true, layout: $l, playback: $pb, plugins: $pl,
        }),+]
    };
}

impl PresetManager {
    pub fn builtin_presets() -> Vec<WorkspacePreset> {
        builtin_list! {
            ("default", None, None, None),
            ("cinema",
                Some(LayoutPatch { theme_id: Some("oled".into()), directory_open: Some(false), floating_dock: Some(true), ..Default::default() }),
                Some(PlaybackPatch { on_eof: Some(OnEof::Next), ..Default::default() }), None),
            ("review",
                Some(LayoutPatch { theme_id: Some("studio".into()), directory_side: Some(Side::Right), directory_width: Some(360.0), directory_open: Some(true), photo_filmstrip: Some(true), ..Default::default() }),
                Some(PlaybackPatch { on_eof: Some(OnEof::Pause), ..Default::default() }),
                Some(PluginPatch {
                    enable_plugins: vec!["iris.guides".into()],
                    disable_plugins: Vec::new(),
                    plugin_commands: vec![("iris.guides".into(), "thirds".into())],
                    on_exit_commands: vec![("iris.guides".into(), "off".into())],
                })),
            ("study",
                Some(LayoutPatch { directory_side: Some(Side::Left), directory_open: Some(true), sidebar_mode: Some(SidebarMode::Plugins), ..Default::default() }),
                Some(PlaybackPatch { seek_step: Some(3.0), sub_scale: Some(1.25), ..Default::default() }), None),
            ("pip",
                Some(LayoutPatch { window_size: Some((560.0, 320.0)), always_on_top: Some(true), directory_open: Some(false), show_titlebar_meta: Some(false), compact_controls: Some(true), layout_template: Some("minimal".into()), ..Default::default() }),
                None, None),
        }
    }

    pub fn load() -> Self {
        presets_path()
            .map(|p| Self::load_from(&p))
            .unwrap_or_default()
    }

    pub fn load_from(path: &Path) -> Self {
        let mut presets = Self::builtin_presets();
        let mut write_blocked = false;
        match fs_util::retry_sharing_violation(|| std::fs::read_to_string(path)) {
            Ok(raw) => match serde_json::from_str::<Vec<WorkspacePreset>>(&raw) {
                Ok(custom_list) => {
                    for mut item in custom_list {
                        let id = item.id.trim().to_string();
                        if is_valid_slug(&id) && !presets.iter().any(|existing| existing.id == id) {
                            item.id = id;
                            sanitize_preset(&mut item);
                            presets.push(item);
                        }
                    }
                }
                Err(e) => {
                    log::warn!(
                        "parsing presets from {} failed ({e}); keeping file intact and blocking writes",
                        path.display()
                    );
                    write_blocked = true;
                }
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                log::warn!(
                    "reading presets from {} failed ({e}); keeping file intact and blocking writes",
                    path.display()
                );
                write_blocked = true;
            }
        }
        Self {
            presets,
            backing_path: Some(path.to_path_buf()),
            write_blocked,
        }
    }

    pub fn save(&self) {
        if self.write_blocked {
            log::warn!("refusing to overwrite unreadable or corrupt presets.json");
            return;
        }
        if let Some(p) = self.backing_path.clone().or_else(presets_path)
            && let Err(e) = self.save_to(&p)
        {
            log::error!("saving presets to {} failed: {e}", p.display());
        }
    }

    pub fn save_to(&self, path: &Path) -> std::io::Result<()> {
        let custom: Vec<&WorkspacePreset> = self.presets.iter().filter(|p| !p.builtin).collect();
        let json = serde_json::to_string_pretty(&custom).map_err(std::io::Error::other)?;
        fs_util::atomic_write(path, json.as_bytes())
    }

    pub fn is_write_blocked(&self) -> bool {
        self.write_blocked
    }

    pub fn list(&self) -> &[WorkspacePreset] {
        &self.presets
    }
    pub fn get(&self, id: &str) -> Option<&WorkspacePreset> {
        self.presets.iter().find(|p| p.id == id)
    }

    pub fn next_id(&self, current_id: &str) -> &str {
        let ix = self
            .presets
            .iter()
            .position(|p| p.id == current_id)
            .map_or(0, |i| (i + 1) % self.presets.len());
        self.presets[ix].id.as_str()
    }

    pub fn restore_on_startup(
        &self,
        loaded_baseline: Settings,
    ) -> (Settings, PresetRuntime, Vec<(String, String)>) {
        PresetRuntime::restore_on_startup(self, loaded_baseline)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn capture_from_current(
        id: impl Into<String>,
        name: impl Into<String>,
        description: impl Into<String>,
        scope: PresetCaptureScope,
        s: &Settings,
        runtime: &PresetRuntime,
        mode: SidebarMode,
        win: Option<(f32, f32)>,
        sp: f64,
        asp: AspectMode,
    ) -> WorkspacePreset {
        macro_rules! some_struct {
            ($T:ident { $($f:ident : $v:expr),+ $(,)? }) => { $T { $($f: Some($v)),+ } };
        }
        let w = s
            .directory_width
            .clamp(MIN_DIRECTORY_WIDTH, MAX_DIRECTORY_WIDTH);
        let ws = win.or_else(|| s.window_width.zip(s.window_height));
        let layout = scope.layout.then(|| LayoutPatch {
            directory_side: Some(s.directory_side),
            directory_width: Some(w),
            directory_open: Some(s.directory_open),
            sidebar_mode: Some(mode),
            window_size: ws,
            always_on_top: Some(s.always_on_top),
            photo_filmstrip: Some(s.photo_filmstrip),
            theme_id: Some(s.theme_id.clone()),
            floating_dock: Some(s.floating_dock),
            hide_titlebar: Some(s.hide_titlebar),
            show_titlebar_meta: Some(s.show_titlebar_meta),
            compact_controls: Some(s.compact_controls),
            layout_template: Some(s.layout_template.clone()),
            osd_anchor: Some(s.osd_anchor),
            shell_layout: None,
        });
        let eff_sp = Some(sp)
            .filter(|v| v.is_finite() && *v > 0.0)
            .or(s.speed)
            .unwrap_or(1.0);
        let playback = scope.playback.then(|| some_struct! { PlaybackPatch {
            speed: eff_sp.clamp(MIN_SPEED, MAX_SPEED),
            on_eof: s.on_eof,
            seek_step: s.seek_step.clamp(1.0, 60.0),
            sub_scale: s.sub_scale.clamp(MIN_SUB_SCALE, MAX_SUB_SCALE),
            sub_font: sanitize_sub_font(&s.sub_font),
            sub_border_size: s.sub_border_size.clamp(MIN_SUB_BORDER_SIZE, MAX_SUB_BORDER_SIZE),
            sub_shadow_offset: s.sub_shadow_offset.clamp(MIN_SUB_SHADOW_OFFSET, MAX_SUB_SHADOW_OFFSET),
            sub_back_opacity: s.sub_back_opacity.clamp(MIN_SUB_BACK_OPACITY, MAX_SUB_BACK_OPACITY),
            sub_ass_override: s.sub_ass_override,
            deinterlace: s.deinterlace,
            audio_channels: s.audio_channels,
            audio_eq_preset: s.audio_eq_preset,
            aspect: asp,
            photo_default: s.photo_default,
            single_click_pause: s.single_click_pause,
        }});
        let plugins = scope
            .plugins
            .then(|| runtime.capture_plugin_patch_for(s, None));
        let mut p = WorkspacePreset {
            id: id.into(),
            name: name.into(),
            description: description.into(),
            builtin: false,
            layout,
            playback,
            plugins,
        };
        sanitize_preset(&mut p);
        p
    }

    pub fn save_custom(&mut self, mut preset: WorkspacePreset) -> String {
        sanitize_preset(&mut preset);
        let t = preset.id.trim().to_string();
        let ok = is_valid_slug(&t) && !self.presets.iter().any(|p| p.builtin && p.id == t);
        preset.id = if ok {
            t
        } else {
            (1..)
                .map(|n| format!("custom-{n}"))
                .find(|c| !self.presets.iter().any(|p| &p.id == c))
                .unwrap()
        };
        let id = preset.id.clone();
        match self.presets.iter_mut().find(|p| !p.builtin && p.id == id) {
            Some(ex) => *ex = preset,
            None => self.presets.push(preset),
        }
        self.save();
        id
    }

    #[allow(clippy::too_many_arguments)]
    pub fn update_from_current(
        &mut self,
        id: &str,
        scope: PresetCaptureScope,
        s: &Settings,
        runtime: &PresetRuntime,
        mode: SidebarMode,
        win: Option<(f32, f32)>,
        sp: f64,
        asp: AspectMode,
    ) -> bool {
        let Some(ix) = self.presets.iter().position(|p| !p.builtin && p.id == id) else {
            return false;
        };
        let prev = &self.presets[ix];
        let (n, d) = (prev.name.clone(), prev.description.clone());
        let target_plugins = scope
            .plugins
            .then(|| runtime.capture_plugin_patch_for(s, Some(prev)));
        let hooks = prev
            .plugins
            .as_ref()
            .map(|p| (p.plugin_commands.clone(), p.on_exit_commands.clone()));
        let mut scope_no_plugins = scope;
        scope_no_plugins.plugins = false;
        let mut up =
            Self::capture_from_current(id, n, d, scope_no_plugins, s, runtime, mode, win, sp, asp);
        up.plugins = target_plugins;
        if let (Some(pl), Some((cmds, exit))) = (&mut up.plugins, hooks) {
            (pl.plugin_commands, pl.on_exit_commands) = (cmds, exit);
        }
        self.presets[ix] = up;
        self.save();
        true
    }

    pub fn delete_custom(&mut self, id: &str) -> bool {
        let Some(ix) = self.presets.iter().position(|p| !p.builtin && p.id == id) else {
            return false;
        };
        self.presets.remove(ix);
        self.save();
        true
    }

    /// Returns a cloned snapshot of all user-defined (non-builtin) presets.
    pub fn custom_presets(&self) -> Vec<WorkspacePreset> {
        self.presets
            .iter()
            .filter(|p| !p.builtin)
            .cloned()
            .collect()
    }

    /// Replaces all custom presets with validated `incoming` entries and saves `presets.json`.
    /// Refuses mutation when `presets.json` is write-blocked.
    pub fn replace_custom_presets(
        &mut self,
        incoming: Vec<WorkspacePreset>,
    ) -> Result<usize, String> {
        if self.write_blocked {
            return Err("presets.json is write-blocked".into());
        }
        let mut next = Self::builtin_presets();
        let mut count = 0usize;
        for mut preset in incoming {
            let id = preset.id.trim().to_string();
            if !is_valid_slug(&id) {
                return Err(format!("invalid preset id: {id:?}"));
            }
            if next.iter().any(|existing| existing.id == id) {
                return Err(format!("duplicate or built-in preset id: {id}"));
            }
            preset.id = id;
            sanitize_preset(&mut preset);
            next.push(preset);
            count += 1;
        }
        self.presets = next;
        self.save();
        Ok(count)
    }
}

#[cfg(test)]
mod tests {
    use super::{PlaybackPatch, PresetManager, WorkspacePreset};
    use crate::settings::{AssOverride, AudioChannelsMode, AudioEqPreset, DeinterlaceMode};
    use crate::test_util::TestDir;

    #[test]
    fn corrupt_presets_file_blocks_writes_instead_of_overwriting() {
        let dir = TestDir::new("presets-corrupt");
        let file = dir.join("presets.json");
        let corrupt = r#"[{ "id": "mine", broken json "#;
        std::fs::write(&file, corrupt).unwrap();

        let mut mgr = PresetManager::load_from(&file);
        assert!(mgr.list().iter().all(|p| p.builtin));
        mgr.save_custom(WorkspacePreset {
            id: "new-one".into(),
            name: "New".into(),
            description: String::new(),
            builtin: false,
            layout: None,
            playback: None,
            plugins: None,
        });
        assert_eq!(std::fs::read_to_string(&file).unwrap(), corrupt);
    }

    #[test]
    fn playback_patch_serde_roundtrip_and_sanitization_preserve_sparse_fields() {
        // Legacy sparse JSON omits all v0.0.10 fields and deserializes them as None.
        let legacy: PlaybackPatch = serde_json::from_str(r#"{"speed": 1.25}"#).unwrap();
        assert_eq!(legacy.speed, Some(1.25));
        assert_eq!(legacy.sub_font, None);
        assert_eq!(legacy.sub_border_size, None);
        assert_eq!(legacy.sub_shadow_offset, None);
        assert_eq!(legacy.sub_back_opacity, None);
        assert_eq!(legacy.sub_ass_override, None);
        assert_eq!(legacy.deinterlace, None);
        assert_eq!(legacy.audio_channels, None);
        assert_eq!(legacy.audio_eq_preset, None);

        // Full v0.0.10 PlaybackPatch roundtrips via serde snake_case.
        let full = PlaybackPatch {
            sub_font: Some("Noto Sans".into()),
            sub_border_size: Some(2.5),
            sub_shadow_offset: Some(1.0),
            sub_back_opacity: Some(60),
            sub_ass_override: Some(AssOverride::Force),
            deinterlace: Some(DeinterlaceMode::Yes),
            audio_channels: Some(AudioChannelsMode::Stereo),
            audio_eq_preset: Some(AudioEqPreset::LateNight),
            ..Default::default()
        };
        let json = serde_json::to_string(&full).unwrap();
        assert!(json.contains(r#""sub_ass_override":"force""#));
        assert!(json.contains(r#""deinterlace":"yes""#));
        assert!(json.contains(r#""audio_channels":"stereo""#));
        assert!(json.contains(r#""audio_eq_preset":"late_night""#));
        let decoded: PlaybackPatch = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, full);

        // PresetManager::load_from sanitizes adversarial sub_font and clamps out-of-range fields.
        let dir = TestDir::new("presets-av-pro");
        let file = dir.join("presets.json");
        std::fs::write(
            &file,
            r#"[{
                "id": "night-cinema",
                "name": "Night Cinema",
                "playback": {
                    "sub_font": "  Inter\u202e\nBold  ",
                    "sub_border_size": 99.0,
                    "sub_shadow_offset": -3.0,
                    "sub_back_opacity": 250,
                    "sub_ass_override": "strip",
                    "deinterlace": "no",
                    "audio_channels": "mono",
                    "audio_eq_preset": "bass_boost"
                }
            }]"#,
        )
        .unwrap();
        let mgr = PresetManager::load_from(&file);
        let pb = mgr.get("night-cinema").unwrap().playback.as_ref().unwrap();
        assert_eq!(pb.sub_font.as_deref(), Some("InterBold"));
        assert_eq!(pb.sub_border_size, Some(6.0));
        assert_eq!(pb.sub_shadow_offset, Some(0.0));
        assert_eq!(pb.sub_back_opacity, Some(100));
        assert_eq!(pb.sub_ass_override, Some(AssOverride::Strip));
        assert_eq!(pb.deinterlace, Some(DeinterlaceMode::No));
        assert_eq!(pb.audio_channels, Some(AudioChannelsMode::Mono));
        assert_eq!(pb.audio_eq_preset, Some(AudioEqPreset::BassBoost));
    }
}
