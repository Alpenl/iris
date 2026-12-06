//! Contrast guardrails, WCAG luminance/compositing math, and hue-preserving HSL lightness search
//! for plugin [`iris_api::UiThemeSpec`] overrides.

use gpui::{Rgba, rgba};

use super::{DAYLIGHT_PALETTE, GRAPHITE_PALETTE, PAPER_PALETTE, ThemePalette};

pub(super) const MIN_TEXT_CONTRAST: f32 = 4.5;
pub(super) const MIN_DIM_CONTRAST: f32 = 3.0;
pub(super) const MIN_FAINT_CONTRAST: f32 = 1.8;
pub(super) const MIN_BRAND_CONTRAST: f32 = 3.2;
const MIN_DOCK_ALPHA: f32 = 0.78;
const CLAMPED_DOCK_ALPHA_BYTE: u32 = 0xD9;
const HIGH_CONTRAST_LIGHT: u32 = 0xF2F4F8FF;
const HIGH_CONTRAST_DARK: u32 = 0x111317FF;

pub(super) fn linearize_srgb(channel: f32) -> f32 {
    let c = channel.clamp(0.0, 1.0);
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

pub(super) fn relative_luminance(color: Rgba) -> f32 {
    0.2126 * linearize_srgb(color.r)
        + 0.7152 * linearize_srgb(color.g)
        + 0.0722 * linearize_srgb(color.b)
}

pub(super) fn composite(foreground: Rgba, background: Rgba) -> Rgba {
    let a = foreground.a;
    Rgba {
        r: foreground.r * a + background.r * (1. - a),
        g: foreground.g * a + background.g * (1. - a),
        b: foreground.b * a + background.b * (1. - a),
        a: 1.,
    }
}

pub(super) fn contrast(foreground: Rgba, background: Rgba) -> f32 {
    let a = relative_luminance(composite(foreground, background));
    let b = relative_luminance(background);
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

pub(super) struct GuardedComponentSurfaces<'a> {
    pub(super) titlebar_bg: &'a mut u32,
    pub(super) dock_bg: &'a mut u32,
    pub(super) sidebar_bg: &'a mut u32,
    pub(super) card_bg: &'a mut u32,
}

/// Applies non-destructive contrast & legibility guardrails when a plugin supplies `UiThemeSpec`.
///
/// - Forces opaque window/chrome surfaces while preserving intentional translucent `dock_bg`
///   (`alpha >= 0.78`; lower alphas clamp to ~`0.85` and evaluate contrast composited on `window_bg`).
/// - Enforces layered foreground thresholds (`text`/`text_muted` >= 4.5, `text_dim` >= 3.0,
///   `text_faint` >= 1.8) plus polarity-aware luminance monotonicity.
/// - Tunes `accent` and `danger` via hue-preserving HSL binary lightness search (>= 3.2) so brand
///   hues and red danger semantics are never washed to grey/white/black.
pub(super) fn guard_plugin_palette(
    base_id: &str,
    p: &mut ThemePalette,
    comp: GuardedComponentSurfaces<'_>,
) {
    p.window_bg |= 0xFF;
    let window = rgba(p.window_bg);
    let is_dark = contrast(rgba(0xFFFFFFFF), window) >= contrast(rgba(0x000000FF), window);
    let preferred = if is_dark {
        HIGH_CONTRAST_LIGHT
    } else {
        HIGH_CONTRAST_DARK
    };
    let extreme = if is_dark { 0xFFFFFFFF } else { 0x000000FF };

    for surface in [
        &mut p.panel,
        &mut p.hover,
        &mut p.selected,
        comp.titlebar_bg,
        comp.sidebar_bg,
        comp.card_bg,
    ] {
        *surface |= 0xFF;
        if contrast(rgba(extreme), rgba(*surface)) < MIN_TEXT_CONTRAST {
            *surface = p.window_bg;
        }
    }

    if rgba(*comp.dock_bg).a < MIN_DOCK_ALPHA {
        *comp.dock_bg = (*comp.dock_bg & 0xFFFFFF00) | CLAMPED_DOCK_ALPHA_BYTE;
    }
    let mut dock_surface = composite(rgba(*comp.dock_bg), window);
    if contrast(rgba(extreme), dock_surface) < MIN_TEXT_CONTRAST {
        *comp.dock_bg = p.window_bg;
        dock_surface = window;
    }

    let mut overlay = rgba(p.overlay);
    let black = rgba(0x000000FF);
    let white = rgba(0xFFFFFFFF);
    if overlay.a < 0.85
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
        rgba(*comp.titlebar_bg),
        dock_surface,
        rgba(*comp.sidebar_bg),
        rgba(*comp.card_bg),
        composite(overlay, black),
        composite(overlay, white),
    ];

    let curated = if is_dark {
        if base_id.eq_ignore_ascii_case("daylight") || base_id.eq_ignore_ascii_case("paper") {
            GRAPHITE_PALETTE
        } else {
            ThemePalette::for_id(base_id)
        }
    } else if base_id.eq_ignore_ascii_case("paper") {
        PAPER_PALETTE
    } else {
        DAYLIGHT_PALETTE
    };

    for (slot, fallback, min_cr) in [
        (&mut p.text, curated.text, MIN_TEXT_CONTRAST),
        (&mut p.text_muted, curated.text_muted, MIN_TEXT_CONTRAST),
        (&mut p.text_dim, curated.text_dim, MIN_DIM_CONTRAST),
        (&mut p.text_faint, curated.text_faint, MIN_FAINT_CONTRAST),
    ] {
        *slot = [*slot, fallback, preferred, extreme]
            .into_iter()
            .find(|&value| meets_contrast(value, &surfaces, min_cr))
            .unwrap_or(extreme);
    }
    enforce_text_monotonicity(is_dark, p.window_bg, &surfaces, curated, p);

    p.accent = resolve_brand_color(
        p.accent,
        curated.accent,
        preferred,
        extreme,
        is_dark,
        &surfaces,
        MIN_BRAND_CONTRAST,
    );
    p.danger = resolve_brand_color(
        p.danger,
        curated.danger,
        preferred,
        extreme,
        is_dark,
        &surfaces,
        MIN_BRAND_CONTRAST,
    );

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
}

fn meets_contrast(packed: u32, surfaces: &[Rgba], min_cr: f32) -> bool {
    let fg = rgba(packed);
    fg.a >= 0.9 && surfaces.iter().all(|&bg| contrast(fg, bg) >= min_cr)
}

fn pack_rgba(r: f32, g: f32, b: f32, a: f32) -> u32 {
    let rb = (r.clamp(0.0, 1.0) * 255.0).round() as u32;
    let gb = (g.clamp(0.0, 1.0) * 255.0).round() as u32;
    let bb = (b.clamp(0.0, 1.0) * 255.0).round() as u32;
    let ab = (a.clamp(0.0, 1.0) * 255.0).round() as u32;
    (rb << 24) | (gb << 16) | (bb << 8) | ab
}

fn blend_packed(from: u32, to: u32, factor: f32) -> u32 {
    let a = rgba(from);
    let b = rgba(to);
    let t = factor.clamp(0.0, 1.0);
    pack_rgba(
        a.r + (b.r - a.r) * t,
        a.g + (b.g - a.g) * t,
        a.b + (b.b - a.b) * t,
        1.0,
    )
}

fn in_order_strict(is_dark: bool, stronger: f32, weaker: f32) -> bool {
    if is_dark {
        stronger > weaker
    } else {
        stronger < weaker
    }
}

fn in_order_weak(is_dark: bool, stronger: f32, weaker: f32) -> bool {
    if is_dark {
        stronger >= weaker
    } else {
        stronger <= weaker
    }
}

fn enforce_text_monotonicity(
    is_dark: bool,
    window_bg: u32,
    surfaces: &[Rgba],
    curated: ThemePalette,
    p: &mut ThemePalette,
) {
    let l_text = relative_luminance(rgba(p.text));
    let l_muted = relative_luminance(rgba(p.text_muted));
    let l_dim = relative_luminance(rgba(p.text_dim));
    let l_faint = relative_luminance(rgba(p.text_faint));
    if in_order_strict(is_dark, l_text, l_muted)
        && in_order_strict(is_dark, l_muted, l_dim)
        && in_order_weak(is_dark, l_dim, l_faint)
    {
        return;
    }
    if !in_order_strict(is_dark, l_text, l_muted) {
        for cand in [
            curated.text_muted,
            blend_packed(p.text, window_bg, 0.18),
            blend_packed(p.text, window_bg, 0.28),
            blend_packed(p.text, window_bg, 0.10),
        ] {
            if in_order_strict(is_dark, l_text, relative_luminance(rgba(cand)))
                && meets_contrast(cand, surfaces, MIN_TEXT_CONTRAST)
            {
                p.text_muted = cand;
                break;
            }
        }
    }
    let l_muted = relative_luminance(rgba(p.text_muted));
    if !in_order_strict(is_dark, l_muted, relative_luminance(rgba(p.text_dim))) {
        for cand in [
            curated.text_dim,
            blend_packed(p.text_muted, window_bg, 0.22),
            blend_packed(p.text_muted, window_bg, 0.34),
            blend_packed(p.text_muted, window_bg, 0.12),
        ] {
            if in_order_strict(is_dark, l_muted, relative_luminance(rgba(cand)))
                && meets_contrast(cand, surfaces, MIN_DIM_CONTRAST)
            {
                p.text_dim = cand;
                break;
            }
        }
    }
    let l_dim = relative_luminance(rgba(p.text_dim));
    if !in_order_weak(is_dark, l_dim, relative_luminance(rgba(p.text_faint))) {
        let mut chosen = p.text_dim;
        for cand in [
            curated.text_faint,
            blend_packed(p.text_dim, window_bg, 0.28),
            blend_packed(p.text_dim, window_bg, 0.16),
        ] {
            if in_order_weak(is_dark, l_dim, relative_luminance(rgba(cand)))
                && meets_contrast(cand, surfaces, MIN_FAINT_CONTRAST)
            {
                chosen = cand;
                break;
            }
        }
        p.text_faint = chosen;
    }
}

fn rgb_to_hsl(r: f32, g: f32, b: f32) -> (f32, f32, f32) {
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let l = (max + min) * 0.5;
    let d = max - min;
    if d <= 1e-6 {
        return (0.0, 0.0, l);
    }
    let s = if l > 0.5 {
        d / (2.0 - max - min)
    } else {
        d / (max + min)
    };
    let mut h = if (max - r).abs() <= 1e-6 {
        (g - b) / d + if g < b { 6.0 } else { 0.0 }
    } else if (max - g).abs() <= 1e-6 {
        (b - r) / d + 2.0
    } else {
        (r - g) / d + 4.0
    };
    h /= 6.0;
    (h.rem_euclid(1.0), s.clamp(0.0, 1.0), l.clamp(0.0, 1.0))
}

fn hue_to_rgb(p: f32, q: f32, t: f32) -> f32 {
    let t = t.rem_euclid(1.0);
    if t < 1.0 / 6.0 {
        p + (q - p) * 6.0 * t
    } else if t < 0.5 {
        q
    } else if t < 2.0 / 3.0 {
        p + (q - p) * (2.0 / 3.0 - t) * 6.0
    } else {
        p
    }
}

fn hsl_to_packed(h: f32, s: f32, l: f32) -> u32 {
    let (r, g, b) = if s <= 1e-6 {
        (l, l, l)
    } else {
        let q = if l < 0.5 {
            l * (1.0 + s)
        } else {
            l + s - l * s
        };
        let p = 2.0 * l - q;
        (
            hue_to_rgb(p, q, h + 1.0 / 3.0),
            hue_to_rgb(p, q, h),
            hue_to_rgb(p, q, h - 1.0 / 3.0),
        )
    };
    pack_rgba(r, g, b, 1.0)
}

fn search_brand_lightness(
    packed: u32,
    is_dark: bool,
    surfaces: &[Rgba],
    min_cr: f32,
) -> Option<u32> {
    let c = rgba(packed);
    if c.a < 0.9 {
        return None;
    }
    let (h, s, l) = rgb_to_hsl(c.r, c.g, c.b);
    if is_dark {
        let (mut lo, mut hi) = (l, 0.92_f32);
        if !meets_contrast(hsl_to_packed(h, s, hi), surfaces, min_cr) {
            return None;
        }
        for _ in 0..14 {
            let mid = (lo + hi) * 0.5;
            if meets_contrast(hsl_to_packed(h, s, mid), surfaces, min_cr) {
                hi = mid;
            } else {
                lo = mid;
            }
        }
        Some(hsl_to_packed(h, s, hi))
    } else {
        let (mut lo, mut hi) = (0.08_f32, l);
        if !meets_contrast(hsl_to_packed(h, s, lo), surfaces, min_cr) {
            return None;
        }
        for _ in 0..14 {
            let mid = (lo + hi) * 0.5;
            if meets_contrast(hsl_to_packed(h, s, mid), surfaces, min_cr) {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        Some(hsl_to_packed(h, s, lo))
    }
}

fn resolve_brand_color(
    value: u32,
    fallback: u32,
    preferred: u32,
    extreme: u32,
    is_dark: bool,
    surfaces: &[Rgba],
    min_cr: f32,
) -> u32 {
    if meets_contrast(value, surfaces, min_cr) {
        return value;
    }
    if let Some(tuned) = search_brand_lightness(value, is_dark, surfaces, min_cr) {
        return tuned;
    }
    if meets_contrast(fallback, surfaces, min_cr) {
        return fallback;
    }
    if let Some(tuned) = search_brand_lightness(fallback, is_dark, surfaces, min_cr) {
        return tuned;
    }
    if meets_contrast(preferred, surfaces, min_cr) {
        preferred
    } else {
        extreme
    }
}

#[cfg(test)]
mod tests {
    use super::{MIN_TEXT_CONTRAST, contrast, relative_luminance};
    use crate::theme::{BUILTIN_THEMES, ThemeTokens};

    #[test]
    fn builtin_palettes_meet_wcag_aa_legibility_and_oled_surface_separation() {
        for info in BUILTIN_THEMES {
            let t = ThemeTokens::resolve(info.id, None);
            let surfaces = [t.window_bg, t.panel, t.hover, t.selected];

            for bg in surfaces {
                assert!(
                    contrast(t.text, bg) >= MIN_TEXT_CONTRAST,
                    "{}: text contrast {:.2} < 4.5",
                    info.id,
                    contrast(t.text, bg)
                );
                assert!(
                    contrast(t.text_muted, bg) >= MIN_TEXT_CONTRAST,
                    "{}: text_muted contrast {:.2} < 4.5",
                    info.id,
                    contrast(t.text_muted, bg)
                );
                assert!(
                    contrast(t.text_dim, bg) >= MIN_TEXT_CONTRAST,
                    "{}: text_dim contrast {:.2} < 4.5",
                    info.id,
                    contrast(t.text_dim, bg)
                );
            }

            // Primary buttons draw `window_bg` text on `accent`; badges/active rows draw
            // `accent` on `panel` / `selected`. All three must clear WCAG AA (4.5:1).
            for bg in [t.window_bg, t.panel, t.selected] {
                assert!(
                    contrast(t.accent, bg) >= MIN_TEXT_CONTRAST,
                    "{}: accent contrast {:.2} < 4.5",
                    info.id,
                    contrast(t.accent, bg)
                );
            }
            for bg in [t.window_bg, t.panel] {
                assert!(
                    contrast(t.danger, bg) >= MIN_TEXT_CONTRAST,
                    "{}: danger contrast {:.2} < 4.5",
                    info.id,
                    contrast(t.danger, bg)
                );
                assert!(
                    contrast(t.text_faint, bg) >= 3.4,
                    "{}: text_faint contrast {:.2} < 3.4",
                    info.id,
                    contrast(t.text_faint, bg)
                );
            }
            assert!(
                contrast(t.text_faint, t.selected) >= 2.5,
                "{}: text_faint on selected {:.2} < 2.5",
                info.id,
                contrast(t.text_faint, t.selected)
            );

            let (l_text, l_muted, l_dim, l_faint) = (
                relative_luminance(t.text),
                relative_luminance(t.text_muted),
                relative_luminance(t.text_dim),
                relative_luminance(t.text_faint),
            );
            if t.is_dark() {
                assert!(
                    l_text > l_muted && l_muted > l_dim && l_dim > l_faint,
                    "{}: dark text luminance tiers not strictly monotonic",
                    info.id
                );
            } else {
                assert!(
                    l_text < l_muted && l_muted < l_dim && l_dim < l_faint,
                    "{}: light text luminance tiers not strictly monotonic",
                    info.id
                );
            }
        }

        let oled = ThemeTokens::resolve("oled", None);
        assert!(
            contrast(oled.selected, oled.panel) >= 1.25,
            "oled selected/panel separation {:.2} < 1.25",
            contrast(oled.selected, oled.panel)
        );
        assert!(
            contrast(oled.hover, oled.panel) >= 1.12,
            "oled hover/panel separation {:.2} < 1.12",
            contrast(oled.hover, oled.panel)
        );
    }
}
