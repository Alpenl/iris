//! Direction C "Modular panels" tokens and GPUI `Global` runtime theme engine.
//!
//! Detail rules follow Zed and Sooty: ghost buttons with no frame at rest,
//! one filled step for hover and another for selected, list rows without
//! separators, and text in four calibrated grey tiers.

mod contrast;

use gpui::{App, Global, Pixels, Rgba, SharedString, px, rgba};
use iris_api::{ThemeMode, UiThemeSpec};
use iris_core::locale::UiLocale;
use iris_core::settings::UiSize;

use self::contrast::guard_plugin_palette;

/// GPUI `Global` carrying the active resolved [`UiLocale`] for instant bilingual rendering.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ActiveLocale(pub UiLocale);

impl Global for ActiveLocale {}

impl ActiveLocale {
    pub(crate) fn of(cx: &App) -> UiLocale {
        cx.try_global::<Self>().copied().unwrap_or_default().0
    }
}

const FONT_UI: &str = "Space Grotesk";
const FONT_MONO: &str = "IBM Plex Mono";

pub(crate) const SPACE_XS: f32 = 4.;
pub(crate) const SPACE_SM: f32 = 8.;
pub(crate) const SPACE_MD: f32 = 12.;
pub(crate) const SPACE_LG: f32 = 16.;

const MACOS_TITLEBAR_H: f32 = 36.;
const WINDOWS_TITLEBAR_H: f32 = 32.;
#[cfg(test)]
const TITLEBAR_H: f32 = if cfg!(target_os = "macos") {
    MACOS_TITLEBAR_H
} else {
    WINDOWS_TITLEBAR_H
};
/// The control bar under the picture; floating in fullscreen or Floating chrome style.
const DOCK_H: f32 = 36.;
/// Padding for fullscreen overlays such as the media title and info panel.
pub(crate) const FLOAT_GAP: f32 = SPACE_LG;
const ROW_H: f32 = 28.;
const DEFAULT_CORNER_RADIUS: f32 = 0.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct BuiltinThemeInfo {
    pub(crate) id: &'static str,
    pub(crate) name: &'static str,
    pub(crate) name_en: &'static str,
    pub(crate) description: &'static str,
    pub(crate) description_en: &'static str,
}

impl BuiltinThemeInfo {
    pub(crate) const fn display_name(self, locale: UiLocale) -> &'static str {
        locale.pick(self.name, self.name_en)
    }

    pub(crate) const fn display_description(self, locale: UiLocale) -> &'static str {
        locale.pick(self.description, self.description_en)
    }
}

pub(crate) const BUILTIN_THEMES: &[BuiltinThemeInfo] = &[
    BuiltinThemeInfo {
        id: "graphite",
        name: "石墨模块",
        name_en: "Graphite Modular",
        description: "方向 C 默认硬朗深灰与信号橙 #FF5B1F",
        description_en: "Crisp dark graphite panels with signal orange #FF5B1F accents",
    },
    BuiltinThemeInfo {
        id: "oled",
        name: "OLED 纯黑暗房",
        name_en: "OLED True Black",
        description: "纯黑 #000000 零漏光背景，适合暗室沉浸观影",
        description_en: "True black #000000 background for zero-glow darkroom viewing",
    },
    BuiltinThemeInfo {
        id: "studio",
        name: "胶片暖灰审片",
        name_en: "Warm Film Studio",
        description: "中性暖灰 #141312 与琥珀强调色 #E59934，适合摄影选片与审片",
        description_en: "Neutral warm charcoal #141312 with amber #E59934 for culling & review",
    },
    BuiltinThemeInfo {
        id: "glacier",
        name: "冰川高对比",
        name_en: "Glacier Contrast",
        description: "深海冷灰 #0B0E14 与冰蓝强调色 #38BDF8",
        description_en: "Cool deep slate #0B0E14 paired with ice blue #38BDF8 highlights",
    },
    BuiltinThemeInfo {
        id: "daylight",
        name: "明亮日间审片",
        name_en: "Daylight Studio",
        description: "清透浅灰 #F5F6F8 与深橙强调色 #B83B0B，适合日间环境",
        description_en: "Clean light grey #F5F6F8 with burnt orange #B83B0B for bright rooms",
    },
    BuiltinThemeInfo {
        id: "paper",
        name: "柔纸浅灰",
        name_en: "Warm Paper",
        description: "低眩光暖白纸感 #EFECE6 与暖琥珀强调色 #9A4406",
        description_en: "Low-glare warm paper #EFECE6 with amber #9A4406 accents",
    },
];

#[derive(Clone, Copy)]
pub(super) struct ThemePalette {
    pub(super) window_bg: u32,
    pub(super) panel: u32,
    pub(super) hover: u32,
    pub(super) selected: u32,
    pub(super) line: u32,
    pub(super) line_strong: u32,
    pub(super) text: u32,
    pub(super) text_muted: u32,
    pub(super) text_dim: u32,
    pub(super) text_faint: u32,
    pub(super) accent: u32,
    pub(super) danger: u32,
    pub(super) overlay: u32,
    pub(super) scrim: u32,
    pub(super) timeline_track: u32,
    pub(super) timeline_buffer: u32,
}

const DANGER_DEFAULT: u32 = 0xF05252FF;

pub(super) const GRAPHITE_PALETTE: ThemePalette = ThemePalette {
    window_bg: 0x0E0F11FF,
    panel: 0x15171AFF,
    hover: 0x1F2226FF,
    selected: 0x25292EFF,
    line: 0x2A2E33FF,
    line_strong: 0x3A3F46FF,
    text: 0xE6E8EBFF,
    text_muted: 0xB4B9BFFF,
    text_dim: 0x8D939AFF,
    text_faint: 0x676D75FF,
    accent: 0xFF5B1FFF,
    danger: DANGER_DEFAULT,
    overlay: 0x15171AE6,
    scrim: 0x00000099,
    timeline_track: 0x5A616CFF,
    timeline_buffer: 0x78808CFF,
};

const OLED_PALETTE: ThemePalette = ThemePalette {
    window_bg: 0x000000FF,
    panel: 0x08090BFF,
    hover: 0x171A20FF,
    selected: 0x22262EFF,
    line: 0x242830FF,
    line_strong: 0x343A45FF,
    text: 0xE0E2E6FF,
    text_muted: 0xA6ABB3FF,
    text_dim: 0x8A9099FF,
    text_faint: 0x646A73FF,
    accent: 0xFF5B1FFF,
    danger: DANGER_DEFAULT,
    overlay: 0x08090BEB,
    scrim: 0x000000BB,
    timeline_track: 0x4F5663FF,
    timeline_buffer: 0x6E7787FF,
};

const STUDIO_PALETTE: ThemePalette = ThemePalette {
    window_bg: 0x141312FF,
    panel: 0x1C1A18FF,
    hover: 0x262421FF,
    selected: 0x302D29FF,
    line: 0x36322EFF,
    line_strong: 0x4A453FFF,
    text: 0xEAE6E1FF,
    text_muted: 0xB8B2AAFF,
    text_dim: 0x9B948BFF,
    text_faint: 0x746E67FF,
    accent: 0xE59934FF,
    danger: DANGER_DEFAULT,
    overlay: 0x1C1A18E6,
    scrim: 0x09080799,
    timeline_track: 0x635D56FF,
    timeline_buffer: 0x827B72FF,
};

const GLACIER_PALETTE: ThemePalette = ThemePalette {
    window_bg: 0x0B0E14FF,
    panel: 0x111620FF,
    hover: 0x19202EFF,
    selected: 0x222B3DFF,
    line: 0x263145FF,
    line_strong: 0x374661FF,
    text: 0xECF2FAFF,
    text_muted: 0xB6C2D4FF,
    text_dim: 0x8695ABFF,
    text_faint: 0x64738AFF,
    accent: 0x38BDF8FF,
    danger: DANGER_DEFAULT,
    overlay: 0x111620E6,
    scrim: 0x04070CA6,
    timeline_track: 0x4D5E7AFF,
    timeline_buffer: 0x6B7FA1FF,
};

pub(super) const DAYLIGHT_PALETTE: ThemePalette = ThemePalette {
    window_bg: 0xF5F6F8FF,
    panel: 0xFFFFFFFF,
    hover: 0xECEEF2FF,
    selected: 0xE2E6EDFF,
    line: 0xD8DCE3FF,
    line_strong: 0xBFC6D1FF,
    text: 0x16181DFF,
    text_muted: 0x3D434FFF,
    text_dim: 0x5C6472FF,
    text_faint: 0x7A8290FF,
    accent: 0xB83B0BFF,
    danger: 0xC81E1EFF,
    overlay: 0xFFFFFFEB,
    scrim: 0x0F172A66,
    timeline_track: 0x919AA8FF,
    timeline_buffer: 0x747E8FFF,
};

pub(super) const PAPER_PALETTE: ThemePalette = ThemePalette {
    window_bg: 0xEFECE6FF,
    panel: 0xF8F6F1FF,
    hover: 0xE6E2DAFF,
    selected: 0xDCD7CDFF,
    line: 0xD0C9BDFF,
    line_strong: 0xB8B0A2FF,
    text: 0x1E1B18FF,
    text_muted: 0x45403AFF,
    text_dim: 0x625C54FF,
    text_faint: 0x80796FFF,
    accent: 0x9A4406FF,
    danger: 0xC81E1EFF,
    overlay: 0xF8F6F1EB,
    scrim: 0x1E1B1866,
    timeline_track: 0x968E82FF,
    timeline_buffer: 0x787065FF,
};

impl ThemePalette {
    pub(super) fn for_id(id: &str) -> Self {
        match builtin_theme_id(id) {
            Some("oled") => OLED_PALETTE,
            Some("studio") => STUDIO_PALETTE,
            Some("glacier") => GLACIER_PALETTE,
            Some("daylight") => DAYLIGHT_PALETTE,
            Some("paper") => PAPER_PALETTE,
            _ => GRAPHITE_PALETTE,
        }
    }
}

/// Resolves a stored theme ID to its [`BUILTIN_THEMES`] ID; `None` for plugin or unknown themes.
///
/// The published plugin preset API names Glacier `nord` and Studio `warm`. Duplicating such a
/// preset also writes those names to disk, so they are resolved on read.
pub(crate) fn builtin_theme_id(id: &str) -> Option<&'static str> {
    let key = id.trim();
    let key = if key.eq_ignore_ascii_case("nord") {
        "glacier"
    } else if key.eq_ignore_ascii_case("warm") {
        "studio"
    } else {
        key
    };
    BUILTIN_THEMES
        .iter()
        .map(|t| t.id)
        .find(|id| id.eq_ignore_ascii_case(key))
}

/// Returns `(window_bg_rgb, accent_rgb)` for theme card swatches from the single palette table.
pub(crate) fn theme_preview_colors(id: &str) -> (u32, u32) {
    let p = ThemePalette::for_id(id);
    (p.window_bg >> 8, p.accent >> 8)
}

/// Resolved active UI & monospace font family names stored alongside `ThemeTokens`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ThemeFonts {
    pub(crate) ui: SharedString,
    pub(crate) mono: SharedString,
}

impl Global for ThemeFonts {}

impl Default for ThemeFonts {
    fn default() -> Self {
        Self {
            ui: SharedString::from(FONT_UI),
            mono: SharedString::from(FONT_MONO),
        }
    }
}

impl ThemeFonts {
    pub(crate) fn of(cx: &App) -> Self {
        cx.try_global::<Self>().cloned().unwrap_or_default()
    }

    pub(crate) fn resolve(
        user_ui: &str,
        user_mono: &str,
        plugin_override: Option<&UiThemeSpec>,
    ) -> Self {
        let ui = [
            Some(user_ui.trim()).filter(|s| !s.is_empty()),
            plugin_override
                .and_then(|s| s.ui_font.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty()),
        ]
        .into_iter()
        .flatten()
        .next()
        .unwrap_or(FONT_UI);
        let mono = [
            Some(user_mono.trim()).filter(|s| !s.is_empty()),
            plugin_override
                .and_then(|s| s.mono_font.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty()),
        ]
        .into_iter()
        .flatten()
        .next()
        .unwrap_or(FONT_MONO);
        Self {
            ui: SharedString::from(ui.to_string()),
            mono: SharedString::from(mono.to_string()),
        }
    }
}

/// Precomputed GPUI `Global` visual palette and clamped layout metrics.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct ThemeTokens {
    pub(crate) window_bg: Rgba,
    pub(crate) panel: Rgba,
    pub(crate) hover: Rgba,
    pub(crate) selected: Rgba,
    pub(crate) line: Rgba,
    pub(crate) line_strong: Rgba,
    pub(crate) text: Rgba,
    pub(crate) text_muted: Rgba,
    pub(crate) text_dim: Rgba,
    pub(crate) text_faint: Rgba,
    pub(crate) accent: Rgba,
    pub(crate) accent_text: Rgba,
    pub(crate) danger: Rgba,
    pub(crate) overlay: Rgba,
    pub(crate) scrim: Rgba,
    // Theme v2 component colors
    pub(crate) titlebar_bg: Rgba,
    pub(crate) dock_bg: Rgba,
    pub(crate) sidebar_bg: Rgba,
    pub(crate) card_bg: Rgba,
    pub(crate) timeline_track: Rgba,
    pub(crate) timeline_buffer: Rgba,
    pub(crate) timeline_fill: Rgba,
    pub(crate) timeline_ab: Rgba,
    pub(crate) timeline_marker: Rgba,
    pub(crate) radius_lg: Pixels,
    pub(crate) radius_md: Pixels,
    pub(crate) radius_sm: Pixels,
    pub(crate) titlebar_h: Pixels,
    pub(crate) dock_h: Pixels,
    pub(crate) row_h: Pixels,
    pub(crate) text_xs: Pixels,
    pub(crate) text_sm: Pixels,
    pub(crate) text_md: Pixels,
    pub(crate) text_lg: Pixels,
    pub(crate) control_h_sm: Pixels,
    pub(crate) control_h_md: Pixels,
    pub(crate) ui_scale: f32,
    pub(crate) icon_sm: Pixels,
    pub(crate) icon_md: Pixels,
    pub(crate) icon_lg: Pixels,
}

impl Global for ThemeTokens {}

impl Default for ThemeTokens {
    fn default() -> Self {
        Self::resolve("graphite", None)
    }
}

impl ThemeTokens {
    /// Reads the active [`ThemeTokens`] from GPUI `App` state, falling back to Direction C graphite.
    #[inline]
    pub(crate) fn of(cx: &App) -> Self {
        cx.try_global::<Self>().copied().unwrap_or_default()
    }

    /// Whether this theme uses a dark window surface (`window_bg` luminance < 0.5).
    #[inline]
    pub(crate) fn is_dark(self) -> bool {
        contrast::relative_luminance(self.window_bg) < 0.5
    }

    /// Resolves `base_id` merged with optional plugin [`UiThemeSpec`] overrides at Standard size.
    pub(crate) fn resolve(base_id: &str, plugin_override: Option<&UiThemeSpec>) -> Self {
        Self::resolve_scaled(base_id, plugin_override, UiSize::Standard)
    }

    /// Resolves `base_id` merged with optional plugin [`UiThemeSpec`] overrides and
    /// user `UiSize`, keeping `window_bg` opaque and enforcing
    /// anti-clipping container bounds across all scale factors.
    pub(crate) fn resolve_scaled(
        base_id: &str,
        plugin_override: Option<&UiThemeSpec>,
        ui_size: UiSize,
    ) -> Self {
        Self::resolve_for_platform(base_id, plugin_override, ui_size, cfg!(target_os = "macos"))
    }

    fn resolve_for_platform(
        base_id: &str,
        plugin_override: Option<&UiThemeSpec>,
        ui_size: UiSize,
        macos: bool,
    ) -> Self {
        let titlebar_base = if macos {
            MACOS_TITLEBAR_H
        } else {
            WINDOWS_TITLEBAR_H
        };
        let s = ui_size.layout_scale();
        let mut p = if plugin_override.and_then(|sp| sp.mode) == Some(ThemeMode::Light)
            && !base_id.eq_ignore_ascii_case("daylight")
            && !base_id.eq_ignore_ascii_case("paper")
        {
            DAYLIGHT_PALETTE
        } else {
            ThemePalette::for_id(base_id)
        };
        let mut tb_h = titlebar_base;
        let mut dk_h = DOCK_H;
        let mut rw_h = ROW_H;
        let mut radius = DEFAULT_CORNER_RADIUS;
        let mut radius_md = 0.0_f32;
        let mut radius_sm = 0.0_f32;
        let mut accent_text = p.window_bg;
        let mut titlebar_bg = p.window_bg;
        let mut dock_bg = p.window_bg;
        let mut sidebar_bg = p.panel;
        let mut card_bg = p.window_bg;
        let mut timeline_track = p.timeline_track;
        let mut timeline_buffer = p.timeline_buffer;
        let mut timeline_fill = p.accent;
        let mut timeline_ab = p.text;
        let mut timeline_marker = p.accent;

        if let Some(spec) = plugin_override {
            apply_hex_override(&mut p.window_bg, spec.window_bg.as_deref());
            apply_hex_override(&mut p.panel, spec.panel.as_deref());
            apply_hex_override(&mut p.hover, spec.hover.as_deref());
            apply_hex_override(&mut p.selected, spec.selected.as_deref());
            apply_hex_override(&mut p.line, spec.line.as_deref());
            apply_hex_override(&mut p.line_strong, spec.line_strong.as_deref());
            apply_hex_override(&mut p.text, spec.text.as_deref());
            apply_hex_override(&mut p.text_muted, spec.text_muted.as_deref());
            apply_hex_override(&mut p.text_dim, spec.text_dim.as_deref());
            apply_hex_override(&mut p.text_faint, spec.text_faint.as_deref());
            apply_hex_override(&mut p.accent, spec.accent.as_deref());
            apply_hex_override(&mut p.danger, spec.danger.as_deref());
            apply_hex_override(&mut p.overlay, spec.overlay.as_deref());
            apply_hex_override(&mut p.scrim, spec.scrim.as_deref());

            guard_plugin_palette(&mut p);

            // Component colors default to updated base palette tokens before individual override.
            accent_text = p.window_bg;
            titlebar_bg = p.window_bg;
            dock_bg = p.window_bg;
            sidebar_bg = p.panel;
            card_bg = p.window_bg;
            timeline_track = if spec.line.is_some() {
                p.line
            } else {
                p.timeline_track
            };
            timeline_buffer = if spec.line_strong.is_some() {
                p.line_strong
            } else {
                p.timeline_buffer
            };
            timeline_fill = p.accent;
            timeline_ab = p.text;
            timeline_marker = p.accent;

            apply_hex_override(&mut accent_text, spec.accent_text.as_deref());
            apply_hex_override(&mut titlebar_bg, spec.titlebar_bg.as_deref());
            apply_hex_override(&mut dock_bg, spec.dock_bg.as_deref());
            apply_hex_override(&mut sidebar_bg, spec.sidebar_bg.as_deref());
            apply_hex_override(&mut card_bg, spec.card_bg.as_deref());
            apply_hex_override(&mut timeline_track, spec.timeline_track.as_deref());
            apply_hex_override(&mut timeline_buffer, spec.timeline_buffer.as_deref());
            apply_hex_override(&mut timeline_fill, spec.timeline_fill.as_deref());
            apply_hex_override(&mut timeline_ab, spec.timeline_ab.as_deref());
            apply_hex_override(&mut timeline_marker, spec.timeline_marker.as_deref());

            apply_metric_override(&mut tb_h, spec.titlebar_height, 20.0, 96.0);
            apply_metric_override(&mut dk_h, spec.dock_height, 28.0, 120.0);
            apply_metric_override(&mut rw_h, spec.row_height, 18.0, 72.0);
            apply_metric_override(&mut radius, spec.corner_radius, 0.0, 32.0);
            radius_md = (radius * 0.65).round().clamp(0.0, 32.0);
            radius_sm = (radius * 0.40).round().clamp(0.0, 32.0);
            apply_metric_override(&mut radius_md, spec.corner_radius_md, 0.0, 32.0);
            apply_metric_override(&mut radius_sm, spec.corner_radius_sm, 0.0, 32.0);
        }

        let [xs, sm, md, lg, ism, imd, ilg, csm, cmd, row, dock, mac, win] = match ui_size {
            UiSize::Small => [
                10., 11., 12., 13., 12., 16., 20., 24., 28., 28., 36., 36., 30.,
            ],
            UiSize::Standard => [
                11., 12., 13., 15., 14., 16., 20., 24., 28., 28., 36., 36., 32.,
            ],
            UiSize::Large => [
                12., 13., 15., 17., 16., 18., 22., 28., 32., 32., 40., 40., 36.,
            ],
            UiSize::XLarge => [
                13., 15., 17., 20., 18., 20., 24., 32., 36., 36., 44., 44., 40.,
            ],
        };
        let titlebar = if macos { mac } else { win };
        let text_xs = px(xs);
        let text_sm = px(sm);
        let text_md = px(md);
        let text_lg = px(lg);
        let control_h_sm = px(csm);
        let control_h_md = px(cmd);
        let tb_h = (tb_h * titlebar / titlebar_base)
            .round()
            .max((md * 1.8 + 6.).ceil());
        let dk_h = (dk_h * dock / DOCK_H)
            .round()
            .max((md * 1.8 + 8.).ceil())
            .max(cmd + 4.);
        let rw_h = (rw_h * row / ROW_H).round().max((md * 1.8).ceil());

        Self {
            window_bg: rgba(p.window_bg),
            panel: rgba(p.panel),
            hover: rgba(p.hover),
            selected: rgba(p.selected),
            line: rgba(p.line),
            line_strong: rgba(p.line_strong),
            text: rgba(p.text),
            text_muted: rgba(p.text_muted),
            text_dim: rgba(p.text_dim),
            text_faint: rgba(p.text_faint),
            accent: rgba(p.accent),
            accent_text: rgba(accent_text),
            danger: rgba(p.danger),
            overlay: rgba(p.overlay),
            scrim: rgba(p.scrim),
            titlebar_bg: rgba(titlebar_bg),
            dock_bg: rgba(dock_bg),
            sidebar_bg: rgba(sidebar_bg),
            card_bg: rgba(card_bg),
            timeline_track: rgba(timeline_track),
            timeline_buffer: rgba(timeline_buffer),
            timeline_fill: rgba(timeline_fill),
            timeline_ab: rgba(timeline_ab),
            timeline_marker: rgba(timeline_marker),
            radius_lg: px(radius.clamp(0.0, 32.0)),
            radius_md: px(radius_md.clamp(0.0, 32.0)),
            radius_sm: px(radius_sm.clamp(0.0, 32.0)),
            titlebar_h: px(tb_h),
            dock_h: px(dk_h),
            row_h: px(rw_h),
            text_xs,
            text_sm,
            text_md,
            text_lg,
            control_h_sm,
            control_h_md,
            ui_scale: s,
            icon_sm: px(ism),
            icon_md: px(imd),
            icon_lg: px(ilg),
        }
    }
}

#[cfg(any(debug_assertions, feature = "devtools"))]
pub(crate) fn rgba_to_hex(c: Rgba) -> String {
    let r = (c.r.clamp(0.0, 1.0) * 255.0).round() as u8;
    let g = (c.g.clamp(0.0, 1.0) * 255.0).round() as u8;
    let b = (c.b.clamp(0.0, 1.0) * 255.0).round() as u8;
    let a = (c.a.clamp(0.0, 1.0) * 255.0).round() as u8;
    if a == 255 {
        format!("#{r:02X}{g:02X}{b:02X}")
    } else {
        format!("#{r:02X}{g:02X}{b:02X}{a:02X}")
    }
}

fn parse_hex_packed(s: &str) -> Option<u32> {
    let hex = s.strip_prefix('#')?;
    match hex.len() {
        6 if hex.bytes().all(|b| b.is_ascii_hexdigit()) => {
            let rgb = u32::from_str_radix(hex, 16).ok()?;
            Some((rgb << 8) | 0xFF)
        }
        8 if hex.bytes().all(|b| b.is_ascii_hexdigit()) => u32::from_str_radix(hex, 16).ok(),
        _ => None,
    }
}

/// Parses a `#RRGGBB` or `#RRGGBBAA` hex string (case-insensitive) into [`Rgba`].
pub(crate) fn parse_hex_rgba(s: &str) -> Option<Rgba> {
    parse_hex_packed(s).map(rgba)
}

fn apply_hex_override(slot: &mut u32, hex: Option<&str>) {
    if let Some(s) = hex
        && let Some(packed) = parse_hex_packed(s)
    {
        *slot = packed;
    }
}

fn apply_metric_override(slot: &mut f32, value: Option<f32>, min: f32, max: f32) {
    if let Some(v) = value
        && v.is_finite()
    {
        *slot = v.clamp(min, max);
    }
}

#[cfg(test)]
mod tests {
    use iris_core::settings::UiSize;
    use std::path::Path;

    use gpui::{px, rgb, rgba};
    use iris_api::UiThemeSpec;
    use iris_api::v2::Manifest;

    use super::contrast::{MIN_BRAND_CONTRAST, contrast, relative_luminance};
    use super::{
        BUILTIN_THEMES, DOCK_H, OLED_PALETTE, ROW_H, TITLEBAR_H, ThemeTokens, parse_hex_rgba,
    };

    #[test]
    fn parses_hex_rgb_and_rgba_case_insensitively() {
        assert_eq!(parse_hex_rgba("#FF5B1F"), Some(rgb(0xFF5B1F)));
        assert_eq!(parse_hex_rgba("#ff5b1f"), Some(rgb(0xFF5B1F)));
        assert_eq!(parse_hex_rgba("#15171AE6"), Some(rgba(0x15171AE6)));
        assert_eq!(parse_hex_rgba("#15171ae6"), Some(rgba(0x15171AE6)));
        assert_eq!(parse_hex_rgba("#00000000"), Some(rgba(0x00000000)));

        for invalid in [
            "",
            "FF5B1F",
            "#FFF",
            "#FFFF",
            "#12345",
            "#1234567",
            "#123456789",
            "#GGGGGG",
            "#+12345",
            "#12345G",
        ] {
            assert_eq!(parse_hex_rgba(invalid), None, "expected None for {invalid}");
        }
    }

    #[test]
    fn graphite_default_matches_direction_c_hex_spec_and_curated_themes() {
        let ids: Vec<&str> = BUILTIN_THEMES.iter().map(|t| t.id).collect();
        assert_eq!(
            ids,
            vec!["graphite", "oled", "studio", "glacier", "daylight", "paper"]
        );

        let g = ThemeTokens::default();
        assert_eq!(g, ThemeTokens::resolve("graphite", None));
        assert_eq!(g, ThemeTokens::resolve("unknown-theme", None));
        assert_eq!(g.window_bg, rgba(0x0E0F11FF));
        assert_eq!(g.panel, rgba(0x15171AFF));
        assert_eq!(g.hover, rgba(0x1F2226FF));
        assert_eq!(g.selected, rgba(0x25292EFF));
        assert_eq!(g.line, rgba(0x2A2E33FF));
        assert_eq!(g.line_strong, rgba(0x3A3F46FF));
        assert_eq!(g.text, rgba(0xE6E8EBFF));
        assert_eq!(g.text_muted, rgba(0xB4B9BFFF));
        assert_eq!(g.text_dim, rgba(0x8D939AFF));
        assert_eq!(g.text_faint, rgba(0x676D75FF));
        assert_eq!(g.accent, rgba(0xFF5B1FFF));
        assert_eq!(g.accent_text, g.window_bg);
        assert_eq!(g.danger, rgba(0xF05252FF));
        assert_eq!(g.overlay, rgba(0x15171AE6));
        assert_eq!(g.scrim, rgba(0x00000099));
        assert_eq!(g.radius_lg, px(0.0));
        assert_eq!(g.radius_md, px(0.0));
        assert_eq!(g.radius_sm, px(0.0));
        assert_eq!(g.titlebar_h, px(TITLEBAR_H));
        assert_eq!(g.dock_h, px(DOCK_H));
        assert_eq!(g.row_h, px(ROW_H));

        assert_eq!(ThemeTokens::resolve("oled", None).window_bg, rgb(0x000000));
        assert_eq!(ThemeTokens::resolve("studio", None).accent, rgb(0xE59934));
        assert_eq!(ThemeTokens::resolve("glacier", None).accent, rgb(0x38BDF8));
        assert_eq!(
            ThemeTokens::resolve("daylight", None).window_bg,
            rgb(0xF5F6F8)
        );
        assert_eq!(ThemeTokens::resolve("paper", None).window_bg, rgb(0xEFECE6));
        assert!(g.is_dark());
        assert!(ThemeTokens::resolve("oled", None).is_dark());
        assert!(ThemeTokens::resolve("studio", None).is_dark());
        assert!(ThemeTokens::resolve("glacier", None).is_dark());
        assert!(!ThemeTokens::resolve("daylight", None).is_dark());
        assert!(!ThemeTokens::resolve("paper", None).is_dark());
    }

    /// Every theme ID `iris-api` lets plugin presets name must reach its own palette, and every
    /// built-in theme must stay reachable; an unmapped ID would silently render as Graphite.
    #[test]
    fn every_api_builtin_theme_id_reaches_a_distinct_host_palette() {
        let previews: std::collections::BTreeSet<_> = iris_api::BUILTIN_THEME_IDS
            .iter()
            .map(|id| super::theme_preview_colors(id))
            .collect();
        let host: std::collections::BTreeSet<_> = BUILTIN_THEMES
            .iter()
            .map(|t| super::theme_preview_colors(t.id))
            .collect();
        assert_eq!(previews, host);
        assert_eq!(previews.len(), iris_api::BUILTIN_THEME_IDS.len());
        assert_eq!(
            ThemeTokens::resolve("nord", None),
            ThemeTokens::resolve("glacier", None)
        );
        assert_eq!(
            ThemeTokens::resolve("warm", None),
            ThemeTokens::resolve("studio", None)
        );
    }

    #[test]
    fn empty_plugin_spec_causes_zero_distortion_to_graphite() {
        let base = ThemeTokens::resolve("graphite", None);
        let empty = UiThemeSpec::default();
        let with_empty = ThemeTokens::resolve("graphite", Some(&empty));
        assert_eq!(with_empty.accent, base.accent);
        assert_eq!(with_empty.danger, base.danger);
        assert_eq!(with_empty.text, base.text);
        assert_eq!(with_empty.text_muted, base.text_muted);
        assert_eq!(with_empty.text_dim, base.text_dim);
        assert_eq!(with_empty.text_faint, base.text_faint);
        assert_eq!(with_empty.dock_bg, base.dock_bg);
        assert_eq!(with_empty.overlay, base.overlay);
        assert_eq!(with_empty.timeline_track, base.timeline_track);
        assert_eq!(with_empty.timeline_buffer, base.timeline_buffer);
    }

    #[test]
    fn example_plugin_manifests_preserve_hue_monotonicity_and_translucent_dock() {
        let repo_root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(Path::parent)
            .expect("workspace root");
        for (dir_name, expect_translucent) in [
            ("cinema-ui", true),
            ("daylight-studio", false),
            ("nordic-glass", true),
            ("pot-studio", false),
            ("slate-minimal", true),
        ] {
            let manifest_path = repo_root
                .join("examples/plugins")
                .join(dir_name)
                .join("plugin.json");
            let raw = std::fs::read_to_string(&manifest_path)
                .unwrap_or_else(|e| panic!("read {manifest_path:?}: {e}"));
            let manifest: Manifest = iris_base::bounded_json::decode(raw.as_bytes(), 256 * 1024)
                .unwrap_or_else(|e| panic!("parse {manifest_path:?}: {e}"));
            let spec = manifest.theme.expect("example plugin theme spec");
            let t = ThemeTokens::resolve_scaled("graphite", Some(&spec), UiSize::Standard);

            assert!(
                t.danger.r > t.danger.g && t.danger.r > t.danger.b && t.danger.a >= 0.9,
                "{dir_name}: danger lost red hue: {:?}",
                t.danger
            );
            assert!(
                contrast(t.danger, t.window_bg) >= MIN_BRAND_CONTRAST,
                "{dir_name}: danger contrast too low"
            );
            assert!(
                contrast(t.accent, t.window_bg) >= MIN_BRAND_CONTRAST,
                "{dir_name}: accent contrast too low"
            );
            assert!(
                t.accent != rgb(0xFFFFFF) && t.accent != rgb(0x000000),
                "{dir_name}: accent washed to extreme: {:?}",
                t.accent
            );

            let is_dark = relative_luminance(t.window_bg) < 0.5;
            let (l_text, l_muted, l_dim, l_faint) = (
                relative_luminance(t.text),
                relative_luminance(t.text_muted),
                relative_luminance(t.text_dim),
                relative_luminance(t.text_faint),
            );
            if is_dark {
                assert!(
                    l_text > l_muted && l_muted > l_dim && l_dim >= l_faint,
                    "{dir_name}: dark monotonicity broken: {l_text}, {l_muted}, {l_dim}, {l_faint}"
                );
            } else {
                assert!(
                    l_text < l_muted && l_muted < l_dim && l_dim <= l_faint,
                    "{dir_name}: light monotonicity broken: {l_text}, {l_muted}, {l_dim}, {l_faint}"
                );
            }
            if expect_translucent {
                assert!(
                    (0.78..0.99).contains(&t.dock_bg.a),
                    "{dir_name}: expected translucent dock_bg, got alpha {}",
                    t.dock_bg.a
                );
            }
            if dir_name == "slate-minimal" {
                assert_eq!(t.line, rgba(0x00000000));
                assert_eq!(t.line_strong, rgba(0x00000000));
                assert_eq!(t.radius_lg, px(0.0));
                assert_eq!(t.radius_md, px(0.0));
                assert_eq!(t.radius_sm, px(0.0));
                assert_eq!(t.accent_text, rgb(0x0B0D10));
                assert_eq!(
                    spec.preferred_chrome_style,
                    Some(iris_api::ChromeStyle::Minimal)
                );
                let shell = spec.shell.expect("slate-minimal UiShellSpec");
                assert_eq!(shell.titlebar, Some(iris_api::TitlebarMode::Hidden));
                assert_eq!(shell.dock, Some(iris_api::DockMode::BottomHover));
                assert_eq!(shell.hide_dividers, Some(true));
                assert_eq!(
                    shell.sidebar_entries,
                    Some(iris_api::SidebarEntryPlacement::Bottom)
                );
                assert_eq!(shell.viewport_drag_window, Some(true));
                assert_eq!(shell.fit_window_to_video, Some(true));
                assert_eq!(shell.dock_margin, Some(0.0));
            }
        }
    }

    #[test]
    fn clamps_extreme_and_non_finite_metrics_with_proportional_and_override_radii() {
        let cases = [
            (-50.0, -10.0, -99.0, -5.0, 0.0, 0.0, 0.0, 30.0, 32.0, 24.0),
            (
                999.0, 999.0, 999.0, 999.0, 32.0, 21.0, 13.0, 96.0, 120.0, 72.0,
            ),
            (
                f32::NAN,
                f32::NAN,
                f32::INFINITY,
                f32::NEG_INFINITY,
                0.0,
                0.0,
                0.0,
                TITLEBAR_H,
                DOCK_H,
                ROW_H,
            ),
            (12.0, 40.0, 48.0, 30.0, 12.0, 8.0, 5.0, 40.0, 48.0, 30.0),
            (20.0, 24.0, 30.0, 20.0, 20.0, 13.0, 8.0, 30.0, 32.0, 24.0),
        ];
        for (r, tb, dk, rw, exp_lg, exp_md, exp_sm, exp_tb, exp_dk, exp_rw) in cases {
            let spec = UiThemeSpec {
                corner_radius: Some(r),
                titlebar_height: Some(tb),
                dock_height: Some(dk),
                row_height: Some(rw),
                hover: Some("not-a-hex".into()),
                ..Default::default()
            };
            let t = ThemeTokens::resolve("oled", Some(&spec));
            assert_eq!(t.hover, rgba(OLED_PALETTE.hover));
            assert_eq!(t.radius_lg, px(exp_lg));
            assert_eq!(t.radius_md, px(exp_md));
            assert_eq!(t.radius_sm, px(exp_sm));
            assert_eq!(t.titlebar_h, px(exp_tb));
            assert_eq!(t.dock_h, px(exp_dk));
            assert_eq!(t.row_h, px(exp_rw));
        }

        // Explicit sub-radius overrides win over proportional derivation and clamp to 0..=32.
        let explicit = UiThemeSpec {
            corner_radius: Some(16.0),
            corner_radius_md: Some(12.0),
            corner_radius_sm: Some(6.0),
            ..Default::default()
        };
        let t = ThemeTokens::resolve("graphite", Some(&explicit));
        assert_eq!(t.radius_lg, px(16.0));
        assert_eq!(t.radius_md, px(12.0));
        assert_eq!(t.radius_sm, px(6.0));

        // Non-finite sub-radius overrides fall back cleanly to proportional values.
        let non_finite = UiThemeSpec {
            corner_radius: Some(20.0),
            corner_radius_md: Some(f32::NAN),
            corner_radius_sm: Some(f32::INFINITY),
            ..Default::default()
        };
        let t_nf = ThemeTokens::resolve("graphite", Some(&non_finite));
        assert_eq!(t_nf.radius_lg, px(20.0));
        assert_eq!(t_nf.radius_md, px(13.0));
        assert_eq!(t_nf.radius_sm, px(8.0));
    }

    #[test]
    fn plugin_palette_preserves_borderless_translucent_and_accent_text_with_opaque_window_bg() {
        let spec = UiThemeSpec {
            window_bg: Some("#10121600".into()),
            panel: Some("#151820CC".into()),
            line: Some("#00000000".into()),
            line_strong: Some("#FFFFFF0D".into()),
            dock_bg: Some("#10121640".into()),
            overlay: Some("#10121666".into()),
            scrim: Some("#00000018".into()),
            accent: Some("#C7D2FE".into()),
            accent_text: Some("#0B0C0E".into()),
            danger: Some("#7F1D1D".into()),
            text: Some("#D4D8E0".into()),
            text_muted: Some("#9AA3B2".into()),
            text_dim: Some("#6B7280".into()),
            text_faint: Some("#4B5563".into()),
            ..Default::default()
        };
        let resolved = ThemeTokens::resolve("graphite", Some(&spec));
        // Hard crash/video-layer safety: window_bg alpha is always forced opaque.
        assert_eq!(resolved.window_bg, rgba(0x101216FF));
        assert_eq!(resolved.window_bg.a, 1.0);
        // Zero aesthetic policing: borderless dividers, translucent surfaces, custom brand & accent_text stay verbatim.
        assert_eq!(resolved.panel, rgba(0x151820CC));
        assert_eq!(resolved.line, rgba(0x00000000));
        assert_eq!(resolved.line_strong, rgba(0xFFFFFF0D));
        assert_eq!(resolved.dock_bg, rgba(0x10121640));
        assert_eq!(resolved.overlay, rgba(0x10121666));
        assert_eq!(resolved.scrim, rgba(0x00000018));
        assert_eq!(resolved.accent, rgba(0xC7D2FEFF));
        assert_eq!(resolved.accent_text, rgba(0x0B0C0EFF));
        assert_eq!(resolved.danger, rgba(0x7F1D1DFF));
        assert_eq!(resolved.timeline_track, rgba(0x00000000));

        // Omitting `accent_text` defaults cleanly to opaque `window_bg`.
        let no_accent_text = UiThemeSpec {
            window_bg: Some("#14161A00".into()),
            ..Default::default()
        };
        let resolved_default = ThemeTokens::resolve("graphite", Some(&no_accent_text));
        assert_eq!(resolved_default.window_bg, rgba(0x14161AFF));
        assert_eq!(resolved_default.accent_text, rgba(0x14161AFF));
    }

    #[test]
    fn ui_size_tables_and_overrides() {
        let tables = [
            [
                10., 11., 12., 13., 12., 16., 20., 24., 28., 28., 36., 36., 30.,
            ],
            [
                11., 12., 13., 15., 14., 16., 20., 24., 28., 28., 36., 36., 32.,
            ],
            [
                12., 13., 15., 17., 16., 18., 22., 28., 32., 32., 40., 40., 36.,
            ],
            [
                13., 15., 17., 20., 18., 20., 24., 32., 36., 36., 44., 44., 40.,
            ],
        ];
        for macos in [false, true] {
            for (size, expected) in UiSize::ALL.into_iter().zip(tables) {
                let t = ThemeTokens::resolve_for_platform("graphite", None, size, macos);
                let actual = [
                    t.text_xs,
                    t.text_sm,
                    t.text_md,
                    t.text_lg,
                    t.icon_sm,
                    t.icon_md,
                    t.icon_lg,
                    t.control_h_sm,
                    t.control_h_md,
                    t.row_h,
                    t.dock_h,
                ];
                assert_eq!(actual.map(f32::from), expected[..11]);
                assert_eq!(
                    f32::from(t.titlebar_h),
                    expected[if macos { 11 } else { 12 }]
                );
                assert_eq!(t.ui_scale, size.layout_scale());
                for value in [-100., 10000., f32::NAN, f32::INFINITY] {
                    let mut results = Vec::new();
                    for density in [
                        iris_api::ControlDensity::Compact,
                        iris_api::ControlDensity::Standard,
                        iris_api::ControlDensity::Comfortable,
                    ] {
                        let spec = UiThemeSpec {
                            titlebar_height: Some(value),
                            dock_height: Some(value),
                            row_height: Some(value),
                            density: Some(density),
                            ..Default::default()
                        };
                        let t =
                            ThemeTokens::resolve_for_platform("graphite", Some(&spec), size, macos);
                        assert!(f32::from(t.row_h) >= f32::from(t.text_md) * 1.8);
                        assert!(f32::from(t.titlebar_h) >= f32::from(t.text_md) * 1.8 + 6.);
                        assert!(f32::from(t.dock_h) >= f32::from(t.text_md) * 1.8 + 8.);
                        assert!(t.dock_h >= t.control_h_md + px(4.));
                        assert!(f32::from(t.control_h_sm) >= f32::from(t.text_sm) * 1.8);
                        assert!(f32::from(t.control_h_md) >= f32::from(t.text_md) * 1.8);
                        assert!(t.control_h_sm >= t.icon_sm + px(8.));
                        assert!(t.control_h_md >= t.icon_md + px(8.));
                        results.push(t);
                    }
                    assert_eq!(results[0], results[1]);
                    assert_eq!(results[1], results[2]);
                }
            }
        }
    }
}
