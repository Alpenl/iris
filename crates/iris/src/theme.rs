//! Direction C "Modular panels" tokens and GPUI `Global` runtime theme engine.
//!
//! Detail rules follow Zed and Sooty: ghost buttons with no frame at rest,
//! one filled step for hover and another for selected, list rows without
//! separators, and text in three weights of grey.

use gpui::{App, Global, Pixels, Rgba, SharedString, px, rgba};
use iris_api::{ControlDensity, ThemeMode, UiThemeSpec};
use iris_core::locale::UiLocale;

/// GPUI `Global` carrying the active resolved [`UiLocale`] for instant bilingual rendering.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ActiveLocale(pub UiLocale);

impl Global for ActiveLocale {}

impl ActiveLocale {
    pub(crate) fn of(cx: &App) -> UiLocale {
        cx.try_global::<Self>().copied().unwrap_or_default().0
    }
}

pub(crate) const FONT_UI: &str = "Space Grotesk";
pub(crate) const FONT_MONO: &str = "IBM Plex Mono";

pub(crate) const SPACE_XS: f32 = 4.;
pub(crate) const SPACE_SM: f32 = 8.;
pub(crate) const SPACE_MD: f32 = 12.;
pub(crate) const SPACE_LG: f32 = 16.;

const TITLEBAR_H: f32 = 36.;
/// The control bar under the picture; floating in fullscreen.
const DOCK_H: f32 = 44.;
/// Padding for fullscreen overlays such as the media title and info panel.
pub(crate) const FLOAT_GAP: f32 = SPACE_LG;
const ROW_H: f32 = 28.;

const DEFAULT_CORNER_RADIUS: f32 = 0.0;
const MIN_TEXT_CONTRAST: f32 = 4.5;
const HIGH_CONTRAST_LIGHT: u32 = 0xF2F4F8FF;
const HIGH_CONTRAST_DARK: u32 = 0x111317FF;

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
        description: "清透浅灰 #F5F6F8 与深橙强调色 #D9480F，适合日间环境",
        description_en: "Clean light grey #F5F6F8 with burnt orange #D9480F for bright rooms",
    },
    BuiltinThemeInfo {
        id: "paper",
        name: "柔纸浅灰",
        name_en: "Warm Paper",
        description: "低眩光暖白纸感 #EFECE6 与暖琥珀强调色 #B45309",
        description_en: "Low-glare warm paper #EFECE6 with amber #B45309 accents",
    },
];

#[derive(Clone, Copy)]
struct ThemePalette {
    window_bg: u32,
    panel: u32,
    hover: u32,
    selected: u32,
    line: u32,
    line_strong: u32,
    text: u32,
    text_muted: u32,
    text_dim: u32,
    text_faint: u32,
    accent: u32,
    danger: u32,
    overlay: u32,
    scrim: u32,
}

const DANGER_DEFAULT: u32 = 0xF05252FF;

const GRAPHITE_PALETTE: ThemePalette = ThemePalette {
    window_bg: 0x0E0F11FF,
    panel: 0x15171AFF,
    hover: 0x1F2226FF,
    selected: 0x25292EFF,
    line: 0x2A2E33FF,
    line_strong: 0x3A3F46FF,
    text: 0xE6E8EBFF,
    text_muted: 0xB4B9BFFF,
    text_dim: 0x8D939AFF,
    text_faint: 0x5C6168FF,
    accent: 0xFF5B1FFF,
    danger: DANGER_DEFAULT,
    overlay: 0x15171AE6,
    scrim: 0x00000099,
};

const OLED_PALETTE: ThemePalette = ThemePalette {
    window_bg: 0x000000FF,
    panel: 0x08090BFF,
    hover: 0x121418FF,
    selected: 0x1A1D23FF,
    line: 0x1E2127FF,
    line_strong: 0x2E333BFF,
    text: 0xE0E2E6FF,
    text_muted: 0xA6ABB3FF,
    text_dim: 0x7A8088FF,
    text_faint: 0x4E535AFF,
    accent: 0xFF5B1FFF,
    danger: DANGER_DEFAULT,
    overlay: 0x08090BEB,
    scrim: 0x000000BB,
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
    text_dim: 0x8F8981FF,
    text_faint: 0x635E58FF,
    accent: 0xE59934FF,
    danger: DANGER_DEFAULT,
    overlay: 0x1C1A18E6,
    scrim: 0x09080799,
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
    text_faint: 0x556378FF,
    accent: 0x38BDF8FF,
    danger: DANGER_DEFAULT,
    overlay: 0x111620E6,
    scrim: 0x04070CA6,
};

const DAYLIGHT_PALETTE: ThemePalette = ThemePalette {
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
    accent: 0xD9480FFF,
    danger: 0xDC2626FF,
    overlay: 0xFFFFFFEB,
    scrim: 0x0F172A66,
};

const PAPER_PALETTE: ThemePalette = ThemePalette {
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
    accent: 0xB45309FF,
    danger: 0xC81E1EFF,
    overlay: 0xF8F6F1EB,
    scrim: 0x1E1B1866,
};

impl ThemePalette {
    fn for_id(id: &str) -> Self {
        let key = id.trim();
        if key.eq_ignore_ascii_case("oled") {
            OLED_PALETTE
        } else if key.eq_ignore_ascii_case("studio") {
            STUDIO_PALETTE
        } else if key.eq_ignore_ascii_case("glacier") {
            GLACIER_PALETTE
        } else if key.eq_ignore_ascii_case("daylight") {
            DAYLIGHT_PALETTE
        } else if key.eq_ignore_ascii_case("paper") {
            PAPER_PALETTE
        } else {
            GRAPHITE_PALETTE
        }
    }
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

    /// Resolves `base_id` merged with optional plugin [`UiThemeSpec`] overrides at `1.0` scale.
    pub(crate) fn resolve(base_id: &str, plugin_override: Option<&UiThemeSpec>) -> Self {
        Self::resolve_scaled(base_id, plugin_override, 1.0)
    }

    /// Resolves `base_id` merged with optional plugin [`UiThemeSpec`] overrides and
    /// user `ui_font_scale` (`0.85`..=`1.35`), enforcing contrast floors and anti-clipping
    /// container heights across all scale factors.
    pub(crate) fn resolve_scaled(
        base_id: &str,
        plugin_override: Option<&UiThemeSpec>,
        ui_font_scale: f32,
    ) -> Self {
        let s = if ui_font_scale.is_finite() {
            ui_font_scale.clamp(
                iris_core::settings::MIN_UI_FONT_SCALE,
                iris_core::settings::MAX_UI_FONT_SCALE,
            )
        } else {
            iris_core::settings::DEFAULT_UI_FONT_SCALE
        };
        let mut p = if plugin_override.and_then(|sp| sp.mode) == Some(ThemeMode::Light)
            && !base_id.eq_ignore_ascii_case("daylight")
            && !base_id.eq_ignore_ascii_case("paper")
        {
            DAYLIGHT_PALETTE
        } else {
            ThemePalette::for_id(base_id)
        };
        let mut tb_h = TITLEBAR_H;
        let mut dk_h = DOCK_H;
        let mut rw_h = ROW_H;
        let mut radius = DEFAULT_CORNER_RADIUS;
        let mut density_mul = 1.0_f32;
        let mut titlebar_bg = p.window_bg;
        let mut dock_bg = p.window_bg;
        let mut sidebar_bg = p.panel;
        let mut card_bg = p.window_bg;
        let mut timeline_track = p.line;
        let mut timeline_buffer = p.line_strong;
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
            apply_hex_override(&mut p.overlay, spec.overlay.as_deref());
            apply_hex_override(&mut p.scrim, spec.scrim.as_deref());

            // Component colors default to updated base palette tokens before individual override.
            titlebar_bg = p.window_bg;
            dock_bg = p.window_bg;
            sidebar_bg = p.panel;
            card_bg = p.window_bg;
            timeline_track = p.line;
            timeline_buffer = p.line_strong;
            timeline_fill = p.accent;
            timeline_ab = p.text;
            timeline_marker = p.accent;

            apply_hex_override(&mut titlebar_bg, spec.titlebar_bg.as_deref());
            apply_hex_override(&mut dock_bg, spec.dock_bg.as_deref());
            apply_hex_override(&mut sidebar_bg, spec.sidebar_bg.as_deref());
            apply_hex_override(&mut card_bg, spec.card_bg.as_deref());
            apply_hex_override(&mut timeline_track, spec.timeline_track.as_deref());
            apply_hex_override(&mut timeline_buffer, spec.timeline_buffer.as_deref());
            apply_hex_override(&mut timeline_fill, spec.timeline_fill.as_deref());
            apply_hex_override(&mut timeline_ab, spec.timeline_ab.as_deref());
            apply_hex_override(&mut timeline_marker, spec.timeline_marker.as_deref());

            apply_metric_override(&mut tb_h, spec.titlebar_height, 28.0, 52.0);
            apply_metric_override(&mut dk_h, spec.dock_height, 34.0, 64.0);
            apply_metric_override(&mut rw_h, spec.row_height, 22.0, 40.0);
            apply_metric_override(&mut radius, spec.corner_radius, 0.0, 14.0);
            if let Some(density) = spec.density {
                density_mul = match density {
                    ControlDensity::Compact => 0.90,
                    ControlDensity::Standard => 1.0,
                    ControlDensity::Comfortable => 1.12,
                };
            }
        }

        if plugin_override.is_some() {
            p.window_bg |= 0xFF;
            // Pick a common foreground polarity. Independently accepting a black panel and
            // white window can leave no usable foreground shared by the two surfaces.
            let window = rgba(p.window_bg);
            let preferred =
                if contrast(rgba(0xFFFFFFFF), window) >= contrast(rgba(0x000000FF), window) {
                    HIGH_CONTRAST_LIGHT
                } else {
                    HIGH_CONTRAST_DARK
                };
            let extreme = if preferred == HIGH_CONTRAST_LIGHT {
                0xFFFFFFFF
            } else {
                0x000000FF
            };
            for surface in [
                &mut p.panel,
                &mut p.hover,
                &mut p.selected,
                &mut titlebar_bg,
                &mut dock_bg,
                &mut sidebar_bg,
                &mut card_bg,
            ] {
                *surface |= 0xFF;
                if contrast(rgba(extreme), rgba(*surface)) < MIN_TEXT_CONTRAST {
                    *surface = p.window_bg;
                }
            }
            // The overlay can sit over arbitrary media, so test the worst case for the
            // fallback foreground as well as checking each foreground over both extremes.
            let mut overlay = rgba(p.overlay);
            let black = rgba(0x000000FF);
            let white = rgba(0xFFFFFFFF);
            if overlay.a < 0.9
                || [black, white]
                    .map(|bg| composite(overlay, bg))
                    .into_iter()
                    .any(|bg| contrast(rgba(extreme), bg) < MIN_TEXT_CONTRAST)
            {
                p.overlay = p.window_bg;
                overlay = window;
            }
            let surfaces = [
                window,
                rgba(p.panel),
                rgba(p.hover),
                rgba(p.selected),
                rgba(titlebar_bg),
                rgba(dock_bg),
                rgba(sidebar_bg),
                rgba(card_bg),
                composite(overlay, black),
                composite(overlay, white),
            ];
            let curated = if preferred == HIGH_CONTRAST_DARK {
                DAYLIGHT_PALETTE
            } else {
                ThemePalette::for_id(base_id)
            };
            for (slot, fallback) in [
                (&mut p.text, curated.text),
                (&mut p.text_muted, curated.text_muted),
                (&mut p.text_dim, curated.text_dim),
                (&mut p.text_faint, curated.text_faint),
                (&mut p.accent, curated.accent),
                (&mut p.danger, curated.danger),
            ] {
                *slot = [*slot, fallback, preferred, extreme]
                    .into_iter()
                    .find(|&value| {
                        let foreground = rgba(value);
                        foreground.a >= 0.9
                            && surfaces
                                .iter()
                                .all(|&bg| contrast(foreground, bg) >= MIN_TEXT_CONTRAST)
                    })
                    .unwrap_or(extreme);
            }
            for (slot, fallback, minimum) in [
                (&mut p.line, curated.line, 1.2),
                (&mut p.line_strong, curated.line_strong, 1.5),
            ] {
                *slot = [*slot, fallback, preferred, extreme]
                    .into_iter()
                    .find(|&value| {
                        let outline = rgba(value);
                        outline.a >= 0.9
                            && [window, rgba(p.panel)]
                                .into_iter()
                                .all(|bg| contrast(outline, bg) >= minimum)
                    })
                    .unwrap_or(extreme);
            }
            if rgba(p.scrim).a < 0.35 {
                p.scrim = curated.scrim;
            }
            if plugin_override.is_some_and(|sp| sp.timeline_track.is_none()) {
                timeline_track = p.line;
            }
            if plugin_override.is_some_and(|sp| sp.timeline_buffer.is_none()) {
                timeline_buffer = p.line_strong;
            }
            if plugin_override.is_some_and(|sp| sp.timeline_fill.is_none()) {
                timeline_fill = p.accent;
            }
            if plugin_override.is_some_and(|sp| sp.timeline_ab.is_none()) {
                timeline_ab = p.text;
            }
            if plugin_override.is_some_and(|sp| sp.timeline_marker.is_none()) {
                timeline_marker = p.accent;
            }
        }

        let text_xs = px((10. * s).round());
        let text_sm = px((11. * s).round());
        let text_md = px((12. * s).round());
        let text_lg = px((13. * s).round());
        let control_h_sm = px((24. * s * density_mul).round().max(20.));
        let control_h_md = px((28. * s * density_mul).round().max(24.));
        let min_line_h = (f32::from(text_md) * 1.8).ceil();
        let tb_h = (tb_h * s * density_mul)
            .round()
            .max(min_line_h + 6.)
            .clamp(28., (52. * s * density_mul).ceil());
        let dk_h = (dk_h * s * density_mul)
            .round()
            .max(min_line_h + 12.)
            .clamp(34., (64. * s * density_mul).ceil());
        let rw_h = (rw_h * s * density_mul)
            .round()
            .max(min_line_h)
            .clamp(22., (40. * s * density_mul).ceil());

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
            radius_lg: px(radius.clamp(0.0, 14.0)),
            radius_md: px(radius.clamp(0.0, 6.0)),
            radius_sm: px(radius.clamp(0.0, 3.0)),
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
        }
    }

    /// Exports the resolved palette, metrics, and fonts into a valid declarative [`UiThemeSpec`].
    pub(crate) fn to_theme_spec(&self, fonts: &ThemeFonts) -> UiThemeSpec {
        let scale = self.ui_scale.max(0.5);
        let is_light = relative_luminance(self.window_bg) > 0.5;
        UiThemeSpec {
            name: Some("Custom Iris Theme".into()),
            mode: Some(if is_light {
                ThemeMode::Light
            } else {
                ThemeMode::Dark
            }),
            window_bg: Some(rgba_to_hex(self.window_bg)),
            panel: Some(rgba_to_hex(self.panel)),
            hover: Some(rgba_to_hex(self.hover)),
            selected: Some(rgba_to_hex(self.selected)),
            line: Some(rgba_to_hex(self.line)),
            line_strong: Some(rgba_to_hex(self.line_strong)),
            text: Some(rgba_to_hex(self.text)),
            text_muted: Some(rgba_to_hex(self.text_muted)),
            text_dim: Some(rgba_to_hex(self.text_dim)),
            text_faint: Some(rgba_to_hex(self.text_faint)),
            accent: Some(rgba_to_hex(self.accent)),
            overlay: Some(rgba_to_hex(self.overlay)),
            scrim: Some(rgba_to_hex(self.scrim)),
            titlebar_bg: Some(rgba_to_hex(self.titlebar_bg)),
            dock_bg: Some(rgba_to_hex(self.dock_bg)),
            sidebar_bg: Some(rgba_to_hex(self.sidebar_bg)),
            card_bg: Some(rgba_to_hex(self.card_bg)),
            timeline_track: Some(rgba_to_hex(self.timeline_track)),
            timeline_buffer: Some(rgba_to_hex(self.timeline_buffer)),
            timeline_fill: Some(rgba_to_hex(self.timeline_fill)),
            timeline_ab: Some(rgba_to_hex(self.timeline_ab)),
            timeline_marker: Some(rgba_to_hex(self.timeline_marker)),
            corner_radius: Some(f32::from(self.radius_lg).clamp(0.0, 14.0)),
            border_width: None,
            density: None,
            titlebar_height: Some(
                (f32::from(self.titlebar_h) / scale)
                    .round()
                    .clamp(28.0, 56.0),
            ),
            dock_height: Some((f32::from(self.dock_h) / scale).round().clamp(36.0, 64.0)),
            row_height: Some((f32::from(self.row_h) / scale).round().clamp(22.0, 40.0)),
            ui_font: (fonts.ui.as_ref() != FONT_UI).then(|| fonts.ui.to_string()),
            mono_font: (fonts.mono.as_ref() != FONT_MONO).then(|| fonts.mono.to_string()),
            icons: Default::default(),
        }
    }
}

fn rgba_to_hex(c: Rgba) -> String {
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

fn linearize_srgb(channel: f32) -> f32 {
    let c = channel.clamp(0.0, 1.0);
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

fn relative_luminance(color: Rgba) -> f32 {
    0.2126 * linearize_srgb(color.r)
        + 0.7152 * linearize_srgb(color.g)
        + 0.0722 * linearize_srgb(color.b)
}

fn composite(foreground: Rgba, background: Rgba) -> Rgba {
    let a = foreground.a;
    Rgba {
        r: foreground.r * a + background.r * (1. - a),
        g: foreground.g * a + background.g * (1. - a),
        b: foreground.b * a + background.b * (1. - a),
        a: 1.,
    }
}

fn contrast(foreground: Rgba, background: Rgba) -> f32 {
    let a = relative_luminance(composite(foreground, background));
    let b = relative_luminance(background);
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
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
    use gpui::{px, rgb, rgba};
    use iris_api::UiThemeSpec;

    use super::{
        BUILTIN_THEMES, DOCK_H, MIN_TEXT_CONTRAST, OLED_PALETTE, ROW_H, TITLEBAR_H, ThemeTokens,
        contrast, parse_hex_rgba,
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
        assert_eq!(g.text_faint, rgba(0x5C6168FF));
        assert_eq!(g.accent, rgba(0xFF5B1FFF));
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
    }

    #[test]
    fn clamps_extreme_and_non_finite_metrics_table_driven() {
        // (input_radius, input_tb, input_dock, input_row, exp_r_lg, exp_r_md, exp_r_sm, exp_tb, exp_dock, exp_row)
        let cases = [
            (-50.0, -10.0, -99.0, -5.0, 0.0, 0.0, 0.0, 28.0, 34.0, 22.0),
            (999.0, 999.0, 999.0, 999.0, 14.0, 6.0, 3.0, 52.0, 64.0, 40.0),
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
            (5.0, 40.0, 48.0, 30.0, 5.0, 5.0, 3.0, 40.0, 48.0, 30.0),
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
    }

    #[test]
    fn conflicting_or_transparent_theme_colors_preserve_text_contrast() {
        for (window, panel) in [("#00000000", "#FFFFFF"), ("#FFFFFF00", "#000000")] {
            let spec = UiThemeSpec {
                window_bg: Some(window.into()),
                panel: Some(panel.into()),
                hover: Some(panel.into()),
                selected: Some(panel.into()),
                overlay: Some("#00000000".into()),
                text: Some("#FFFFFF00".into()),
                text_muted: Some("#00000000".into()),
                text_dim: Some("#FFFFFF00".into()),
                text_faint: Some("#FFFFFF00".into()),
                accent: Some("#FFFFFF00".into()),
                ..Default::default()
            };
            let resolved = ThemeTokens::resolve("graphite", Some(&spec));
            assert_eq!(resolved.window_bg.a, 1.);
            for fg in [
                resolved.text,
                resolved.text_muted,
                resolved.text_dim,
                resolved.text_faint,
                resolved.accent,
            ] {
                assert!(fg.a >= 0.9);
                for bg in [
                    resolved.window_bg,
                    resolved.panel,
                    resolved.hover,
                    resolved.selected,
                    resolved.overlay,
                ] {
                    assert!(contrast(fg, bg) >= MIN_TEXT_CONTRAST);
                }
            }
        }
    }

    #[test]
    fn ui_font_scaling_prevents_container_clipping_across_full_range() {
        for scale in [0.5, 0.85, 1.0, 1.2, 1.35, 2.0, f32::NAN] {
            let t = ThemeTokens::resolve_scaled("graphite", None, scale);
            assert!(
                (0.85..=1.35).contains(&t.ui_scale),
                "clamped ui_scale={}",
                t.ui_scale
            );
            assert!(t.text_xs <= t.text_sm && t.text_sm <= t.text_md && t.text_md <= t.text_lg);
            assert!(f32::from(t.row_h) >= f32::from(t.text_md) * 1.8);
            assert!(f32::from(t.titlebar_h) >= f32::from(t.text_md) * 1.8 + 6.);
            assert!(f32::from(t.dock_h) >= f32::from(t.text_md) * 1.8 + 12.);
            assert!(f32::from(t.control_h_sm) >= f32::from(t.text_sm) * 1.8);
            assert!(f32::from(t.control_h_md) >= f32::from(t.text_md) * 1.8);
        }
        let max_t = ThemeTokens::resolve_scaled("graphite", None, 1.35);
        assert_eq!(max_t.text_md, px(16.0));
        assert!(f32::from(max_t.row_h) >= 29.0);
        assert_eq!(super::theme_preview_colors("oled"), (0x000000, 0xFF5B1F));
        assert_eq!(super::theme_preview_colors("glacier"), (0x0B0E14, 0x38BDF8));
    }
}
