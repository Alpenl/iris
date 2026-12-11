//! WCAG luminance math and minimal crash-safety backing guard for plugin
//! [`iris_api::UiThemeSpec`] overrides.
//!
//! Built-in palettes remain WCAG AA verified by unit tests below; plugin themes
//! enjoy full aesthetic freedom (translucent surfaces, borderless `#00000000`
//! dividers, custom hues) with only opaque `window_bg` backing enforced for the
//! native video surface layer.

use gpui::Rgba;

use super::ThemePalette;

#[cfg(test)]
pub(super) const MIN_TEXT_CONTRAST: f32 = 4.5;
#[cfg(test)]
pub(super) const MIN_BRAND_CONTRAST: f32 = 3.2;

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

#[cfg(test)]
pub(super) fn composite(foreground: Rgba, background: Rgba) -> Rgba {
    let a = foreground.a;
    Rgba {
        r: foreground.r * a + background.r * (1. - a),
        g: foreground.g * a + background.g * (1. - a),
        b: foreground.b * a + background.b * (1. - a),
        a: 1.,
    }
}

#[cfg(test)]
pub(super) fn contrast(foreground: Rgba, background: Rgba) -> f32 {
    let a = relative_luminance(composite(foreground, background));
    let b = relative_luminance(background);
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

/// Applies only hard rendering safety for plugin [`iris_api::UiThemeSpec`] overrides:
/// keeps `window_bg` opaque (`|= 0xFF`) so Metal/DirectComposition video backing never
/// composites against transparent window pixels. All other palette colors (including
/// borderless `#00000000` dividers, translucent docks/overlays, and custom brand hues)
/// are preserved verbatim.
pub(super) fn guard_plugin_palette(p: &mut ThemePalette) {
    p.window_bg |= 0xFF;
}

#[cfg(test)]
mod tests {
    use gpui::rgba;
    use iris_api::UiThemeSpec;

    use super::{MIN_TEXT_CONTRAST, composite, contrast, relative_luminance};
    use crate::theme::{BUILTIN_THEMES, ThemeTokens};

    const MIN_TIMELINE_TRACK_CONTRAST: f32 = 2.2;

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

    #[test]
    fn builtin_timeline_tracks_meet_high_contrast_and_preserve_plugin_override() {
        for info in BUILTIN_THEMES {
            let t = ThemeTokens::resolve(info.id, None);
            let overlay_bg = composite(t.overlay, t.window_bg);
            for (surface_name, bg) in [
                ("window_bg", t.window_bg),
                ("panel", t.panel),
                ("overlay", overlay_bg),
            ] {
                let track_cr = contrast(t.timeline_track, bg);
                assert!(
                    track_cr >= MIN_TIMELINE_TRACK_CONTRAST,
                    "{}: timeline_track contrast on {surface_name} {:.2} < {MIN_TIMELINE_TRACK_CONTRAST}",
                    info.id,
                    track_cr
                );
                let buf_cr = contrast(t.timeline_buffer, bg);
                assert!(
                    buf_cr > track_cr,
                    "{}: timeline_buffer contrast on {surface_name} ({buf_cr:.2}) must exceed timeline_track ({track_cr:.2})",
                    info.id
                );
            }
        }

        let spec = UiThemeSpec {
            timeline_track: Some("#334455".into()),
            timeline_buffer: Some("#667788".into()),
            ..Default::default()
        };
        let overridden = ThemeTokens::resolve("graphite", Some(&spec));
        assert_eq!(overridden.timeline_track, rgba(0x334455FF));
        assert_eq!(overridden.timeline_buffer, rgba(0x667788FF));
    }
}
