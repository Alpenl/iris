//! Direction C "Modular panels" visual tokens, WCAG contrast math, and layout metrics.
//!
//! All built-in themes follow main's modular visual language: crisp `0px` default
//! radii (`r_xs..r_lg`), `1px` `line`/`line_strong` hairlines, layered surfaces
//! (`bg` -> `surface` -> `surface_raised` -> `hover` -> `selected`), four calibrated
//! WCAG AA text tiers (`text`, `text_muted`, `text_dim`, `text_faint`), and
//! `Space Grotesk` + `IBM Plex Mono` typography scaled across all four `UiSize` tiers.
//!
//! Platform-specific titlebar height stays platform-neutral here (`titlebar_height(native)`
//! takes `platform::TITLE_HEIGHT`) so the UI layer contains zero `target_os` cfg scatter.
#![allow(dead_code)]

use gpui::{BoxShadow, Pixels, Rgba, point, px, rgb, rgba};

use super::model::Appearance;

pub const FONT_UI: &str = "Space Grotesk";
pub const FONT_MONO: &str = "IBM Plex Mono";

pub const SPACE_XS: f32 = 4.;
pub const SPACE_SM: f32 = 8.;
pub const SPACE_MD: f32 = 12.;
pub const SPACE_LG: f32 = 16.;
pub const FLOAT_GAP: f32 = SPACE_LG;

pub const MACOS_TITLEBAR_H: f32 = 36.;
pub const WINDOWS_TITLEBAR_H: f32 = 32.;
pub const DOCK_H: f32 = 36.;
pub const ROW_H: f32 = 28.;

pub const TIMELINE_IDLE_H: f32 = 4.;
pub const TIMELINE_ACTIVE_H: f32 = 6.;
pub const TIMELINE_HIT_H: f32 = 18.;

const SHARP_END_RADIUS_PX: f32 = 1.;
const PILL_END_RADIUS_PX: f32 = 99.;
const PILL_RADIUS_PX: f32 = 999.;
const MIN_TEXT_CONTRAST: f32 = 4.5;

/// Converts a 24-bit RGB hex value into an opaque GPUI [`Rgba`].
#[inline]
pub(crate) fn rgb_opaque(hex: u32) -> Rgba {
    rgb(hex & 0x00ff_ffff)
}

/// Returns `color` with its alpha channel replaced by `alpha` (clamped to `0.0..=1.0`).
#[inline]
pub(crate) fn with_alpha(color: Rgba, alpha: f32) -> Rgba {
    Rgba {
        a: alpha.clamp(0., 1.),
        ..color
    }
}

/// Linearly blends `from` toward `to` by `t` in sRGB space, preserving opaque alpha.
#[inline]
pub(crate) fn blend(from: Rgba, to: Rgba, t: f32) -> Rgba {
    let t = t.clamp(0., 1.);
    let inv = 1. - t;
    Rgba {
        r: from.r * inv + to.r * t,
        g: from.g * inv + to.g * t,
        b: from.b * inv + to.b * t,
        a: 1.,
    }
}

#[inline]
fn linearize_srgb(channel: f32) -> f32 {
    let c = channel.clamp(0., 1.);
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

/// WCAG 2.1 relative luminance (`0.0` black .. `1.0` white).
#[inline]
pub(crate) fn relative_luminance(color: Rgba) -> f32 {
    0.2126 * linearize_srgb(color.r)
        + 0.7152 * linearize_srgb(color.g)
        + 0.0722 * linearize_srgb(color.b)
}

/// Alpha-composites `foreground` over opaque `background`.
#[inline]
pub(crate) fn composite(foreground: Rgba, background: Rgba) -> Rgba {
    let a = foreground.a.clamp(0., 1.);
    Rgba {
        r: foreground.r * a + background.r * (1. - a),
        g: foreground.g * a + background.g * (1. - a),
        b: foreground.b * a + background.b * (1. - a),
        a: 1.,
    }
}

/// WCAG 2.1 contrast ratio (`1.0..=21.0`) of `foreground` composited over `background`.
#[inline]
pub(crate) fn contrast_ratio(foreground: Rgba, background: Rgba) -> f32 {
    let a = relative_luminance(composite(foreground, background));
    let b = relative_luminance(background);
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

/// Picks a WCAG-legible foreground color on top of `accent` and `accent_hover`.
///
/// Matches main's Direction C rule (`accent_text = window_bg`) whenever `bg`
/// clears 4.5:1 on both resting and hovered accent surfaces, falling back to
/// dark ink or pure white when a custom palette requires higher contrast.
fn derive_on_accent(bg: Rgba, accent: Rgba, accent_hover: Rgba) -> Rgba {
    if contrast_ratio(bg, accent) >= MIN_TEXT_CONTRAST
        && contrast_ratio(bg, accent_hover) >= MIN_TEXT_CONTRAST
    {
        return bg;
    }
    let dark = rgb_opaque(0x0e0f11);
    let light = rgb_opaque(0xffffff);
    let dark_min = contrast_ratio(dark, accent).min(contrast_ratio(dark, accent_hover));
    let light_min = contrast_ratio(light, accent).min(contrast_ratio(light, accent_hover));
    if dark_min >= light_min { dark } else { light }
}

/// Precomputed Direction C visual palette, typography, radii, spacing, and layout tokens.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ThemeTokens {
    // Core surfaces & borders
    pub bg: Rgba,
    pub surface: Rgba,
    pub surface_raised: Rgba,
    pub hover: Rgba,
    pub selected: Rgba,
    pub line: Rgba,
    pub line_strong: Rgba,

    // Four calibrated WCAG AA text tiers
    pub text: Rgba,
    pub text_muted: Rgba,
    pub text_dim: Rgba,
    pub text_faint: Rgba,

    // Brand, danger, overlays & badges
    pub accent: Rgba,
    pub accent_tint: Rgba,
    pub accent_hover: Rgba,
    pub accent_glow: Rgba,
    pub on_accent: Rgba,
    pub danger: Rgba,
    pub danger_tint: Rgba,
    pub overlay: Rgba,
    pub badge_bg: Rgba,
    pub badge_border: Rgba,
    pub track: Rgba,
    pub scrim: Rgba,
    pub is_light: bool,

    // Mainline timeline tokens
    pub timeline_track: Rgba,
    pub timeline_buffer: Rgba,
    pub timeline_fill: Rgba,
    pub timeline_ab: Rgba,
    pub timeline_marker: Rgba,

    // Radii (`0px` default Direction C modular corners; `r_pill = 999px`)
    pub r_xs: Pixels,
    pub r_sm: Pixels,
    pub r_md: Pixels,
    pub r_lg: Pixels,
    pub r_pill: Pixels,

    // Spacing scale (`4 / 8 / 12 / 16` at Standard/Small, scaled for Large/XLarge)
    pub sp_1: Pixels,
    pub sp_2: Pixels,
    pub sp_3: Pixels,
    pub sp_4: Pixels,

    // Layout & timeline geometry
    pub titlebar_h: Pixels,
    pub titlebar_h_macos: Pixels,
    pub titlebar_h_windows: Pixels,
    pub dock_h: Pixels,
    pub row_h: Pixels,
    pub control_h_sm: Pixels,
    pub control_h_md: Pixels,
    pub icon_hit: Pixels,
    pub timeline_idle: Pixels,
    pub timeline_active: Pixels,
    pub timeline_hit: Pixels,

    // Typography & icon scale
    pub text_xs: Pixels,
    pub text_sm: Pixels,
    pub text_md: Pixels,
    pub text_lg: Pixels,
    pub icon_sm: Pixels,
    pub icon_md: Pixels,
    pub icon_lg: Pixels,
    pub ui_scale: f32,
    pub font_ui: &'static str,
    pub font_mono: &'static str,
}

impl Default for ThemeTokens {
    fn default() -> Self {
        Self::from_appearance(Appearance::default())
    }
}

impl ThemeTokens {
    /// Derives the complete token table from `appearance`, using the standard
    /// `36px` titlebar baseline. Shell/titlebar code on platforms with `32px`
    /// chrome should call [`Self::from_appearance_with_titlebar`] or
    /// [`Self::titlebar_height`] with `platform::TITLE_HEIGHT`.
    pub fn from_appearance(appearance: Appearance) -> Self {
        Self::from_appearance_with_titlebar(appearance, MACOS_TITLEBAR_H)
    }

    /// Derives the complete token table from `appearance` with `titlebar_h`
    /// resolved for the host platform's native titlebar baseline (`36.0` on
    /// macOS/Linux, `32.0` on Windows).
    pub fn from_appearance_with_titlebar(appearance: Appearance, native_titlebar: f32) -> Self {
        let c = appearance.colors();
        let m = appearance.metrics();

        // Keep window background strictly opaque for native video compositing.
        let bg = rgb_opaque(c.window);
        let surface = rgb_opaque(c.panel);
        let hover = rgb_opaque(c.hover);
        let selected = rgb_opaque(c.selected);
        let line = rgb_opaque(c.line);
        let text = rgb_opaque(c.text);
        let text_muted = rgb_opaque(c.muted);
        let text_dim = rgb_opaque(c.dim);
        let text_faint = rgb_opaque(c.faint);
        let accent = rgb_opaque(c.accent);
        let track = rgb_opaque(c.track);
        let scrim = rgba(c.scrim);
        let is_light = relative_luminance(bg) >= 0.5;

        let (surface_raised, line_strong, danger, overlay, timeline_buffer) =
            if let Some(ext) = appearance.theme_extras() {
                (
                    rgb_opaque(ext.surface_raised),
                    rgb_opaque(ext.line_strong),
                    rgb_opaque(ext.danger),
                    rgba(ext.overlay),
                    rgb_opaque(ext.track_buffer),
                )
            } else {
                let raised = if is_light {
                    blend(surface, rgb_opaque(0xffffff), 0.5)
                } else {
                    blend(surface, hover, 0.55)
                };
                let strong = if is_light {
                    blend(line, rgb_opaque(0x000000), 0.14)
                } else {
                    blend(line, rgb_opaque(0xffffff), 0.12)
                };
                let danger = rgb_opaque(if is_light { 0xc81e1e } else { 0xf05252 });
                let overlay = with_alpha(surface, if is_light { 0.92 } else { 0.90 });
                let buffer = if is_light {
                    blend(track, rgb_opaque(0x000000), 0.18)
                } else {
                    blend(track, rgb_opaque(0xffffff), 0.18)
                };
                (raised, strong, danger, overlay, buffer)
            };

        let accent_tint = with_alpha(accent, if is_light { 0.12 } else { 0.15 });
        let accent_hover = if is_light {
            blend(accent, rgb_opaque(0x000000), 0.10)
        } else {
            blend(accent, rgb_opaque(0xffffff), 0.10)
        };
        let accent_glow = with_alpha(accent, if is_light { 0.22 } else { 0.28 });
        let on_accent = derive_on_accent(bg, accent, accent_hover);
        let danger_tint = with_alpha(danger, if is_light { 0.12 } else { 0.15 });

        let space_scale = (m.text / 13.).max(1.);
        let sp = |base: f32| px((base * space_scale).round());

        let titlebar_h_macos = px(m.title_height(MACOS_TITLEBAR_H));
        let titlebar_h_windows = px(m.title_height(WINDOWS_TITLEBAR_H));
        let titlebar_h = px(m.title_height(native_titlebar));

        Self {
            bg,
            surface,
            surface_raised,
            hover,
            selected,
            line,
            line_strong,
            text,
            text_muted,
            text_dim,
            text_faint,
            accent,
            accent_tint,
            accent_hover,
            accent_glow,
            on_accent,
            danger,
            danger_tint,
            overlay,
            badge_bg: bg,
            badge_border: line,
            track,
            scrim,
            is_light,
            timeline_track: track,
            timeline_buffer,
            timeline_fill: accent,
            timeline_ab: text,
            timeline_marker: accent,
            r_xs: px(0.),
            r_sm: px(0.),
            r_md: px(0.),
            r_lg: px(0.),
            r_pill: px(PILL_RADIUS_PX),
            sp_1: sp(SPACE_XS),
            sp_2: sp(SPACE_SM),
            sp_3: sp(SPACE_MD),
            sp_4: sp(SPACE_LG),
            titlebar_h,
            titlebar_h_macos,
            titlebar_h_windows,
            dock_h: px(m.dock),
            row_h: px(m.row),
            control_h_sm: px(m.control_sm),
            control_h_md: px(m.control_md),
            icon_hit: px(m.icon_hit()),
            timeline_idle: px(TIMELINE_IDLE_H),
            timeline_active: px(TIMELINE_ACTIVE_H),
            timeline_hit: px(TIMELINE_HIT_H),
            text_xs: px(m.text_xs),
            text_sm: px(m.small),
            text_md: px(m.text),
            text_lg: px(m.text_lg),
            icon_sm: px(m.icon_sm),
            icon_md: px(m.icon),
            icon_lg: px(m.icon_lg),
            ui_scale: m.ui_scale,
            font_ui: appearance.font(),
            font_mono: appearance.mono(),
        }
    }

    /// Resolves tokens for a built-in theme ID at Standard size, falling back to Graphite.
    pub fn for_theme(id: &str) -> Self {
        let appearance = Appearance::default().with_theme(id).unwrap_or_default();
        Self::from_appearance(appearance)
    }

    /// Whether this theme uses a dark window surface (`!self.is_light`).
    #[inline]
    pub const fn is_dark(self) -> bool {
        !self.is_light
    }

    /// Returns the scaled titlebar height for a given native baseline (`36.0` macOS/Linux, `32.0` Windows).
    #[inline]
    pub fn titlebar_height(self, native_titlebar: f32) -> Pixels {
        if native_titlebar >= MACOS_TITLEBAR_H {
            self.titlebar_h_macos
        } else {
            self.titlebar_h_windows
        }
    }

    /// Derives rounded corner tokens for custom themes that request non-zero corner radii.
    /// Built-in Direction C themes keep `0px` corners by default.
    pub fn with_corner_radius(mut self, radius: f32) -> Self {
        let r = if radius.is_finite() {
            radius.clamp(0., 32.)
        } else {
            0.
        };
        self.r_lg = px(r);
        self.r_md = px((r * 0.65).round().clamp(0., 32.));
        self.r_sm = px((r * 0.40).round().clamp(0., 32.));
        self.r_xs = px((r * 0.25).round().clamp(0., 32.));
        self
    }

    /// End-cap radius for timeline bars: crisp `1px` on Direction C sharp themes, pill when rounded.
    #[inline]
    pub fn timeline_end_radius(self) -> Pixels {
        if f32::from(self.r_sm) > 0. {
            px(PILL_END_RADIUS_PX)
        } else {
            px(SHARP_END_RADIUS_PX)
        }
    }

    /// `(width, height, radius)` for the timeline scrub thumb: slim modular bar on Direction C
    /// (`4×10` idle, `6×12` active, `1px` radius) or circular knob on rounded themes.
    #[inline]
    pub fn timeline_thumb_geometry(self, active: bool) -> (f32, f32, Pixels) {
        if f32::from(self.r_sm) > 0. {
            let size = if active { 12. } else { 10. };
            (size, size, px(PILL_END_RADIUS_PX))
        } else if active {
            (6., 12., px(SHARP_END_RADIUS_PX))
        } else {
            (4., 10., px(SHARP_END_RADIUS_PX))
        }
    }

    /// Layered drop shadow calibrated for floating docks, palette spotlight, and modals.
    pub fn elevation_shadow(self) -> Vec<BoxShadow> {
        let (outer, inner) = if self.is_light {
            (rgba(0x0f172a24), rgba(0x0f172a12))
        } else {
            (rgba(0x00000073), rgba(0x00000040))
        };
        vec![
            BoxShadow {
                color: outer.into(),
                offset: point(px(0.), px(8.)),
                blur_radius: px(24.),
                spread_radius: px(0.),
                inset: false,
            },
            BoxShadow {
                color: inner.into(),
                offset: point(px(0.), px(2.)),
                blur_radius: px(6.),
                spread_radius: px(0.),
                inset: false,
            },
        ]
    }

    /// Compact crisp shadow for popovers, tooltips, and floating HUD cards.
    pub fn popover_shadow(self) -> Vec<BoxShadow> {
        let color = if self.is_light {
            rgba(0x0f172a1c)
        } else {
            rgba(0x00000059)
        };
        vec![BoxShadow {
            color: color.into(),
            offset: point(px(0.), px(4.)),
            blur_radius: px(14.),
            spread_radius: px(0.),
            inset: false,
        }]
    }
}

impl Appearance {
    /// Derives the full [`ThemeTokens`] snapshot for this window appearance.
    #[inline]
    pub fn tokens(self) -> ThemeTokens {
        ThemeTokens::from_appearance(self)
    }

    /// Derives [`ThemeTokens`] with `titlebar_h` matched to the host platform's native baseline.
    #[inline]
    pub fn tokens_for_titlebar(self, native_titlebar: f32) -> ThemeTokens {
        ThemeTokens::from_appearance_with_titlebar(self, native_titlebar)
    }
}
