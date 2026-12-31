use super::icons::Glyph;
use super::model::fraction;
use super::tokens::{composite, contrast_ratio, relative_luminance, rgb_opaque};
use super::*;
use gpui::{Overflow, SharedString, Styled, TextOverflow, WhiteSpace, px};

fn luminance(rgb: u32) -> f64 {
    let channel = |shift: u32| {
        let n = f64::from((rgb >> shift) & 255) / 255.;
        if n <= 0.04045 {
            n / 12.92
        } else {
            ((n + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * channel(16) + 0.7152 * channel(8) + 0.0722 * channel(0)
}

#[test]
fn builtin_palettes_keep_legible_text_on_all_interactive_backgrounds() {
    let expected = [
        ("graphite", "石墨模块", 0x0e0f11, 0xff5b1f),
        ("oled", "OLED 纯黑暗房", 0x000000, 0xff5b1f),
        ("studio", "胶片暖灰审片", 0x141312, 0xe59934),
        ("glacier", "冰川高对比", 0x0b0e14, 0x38bdf8),
        ("daylight", "明亮日间审片", 0xf5f6f8, 0xb83b0b),
        ("paper", "柔纸浅灰", 0xefece6, 0x9a4406),
    ];
    for (id, name, window, accent) in expected {
        let a = Appearance::default()
            .with_theme(id)
            .expect("built-in theme must resolve");
        let p = a.colors();
        assert_eq!(
            (a.theme_info().display_name(false), p.window, p.accent),
            (name, window, accent)
        );
        for bg in [p.window, p.panel, p.hover, p.selected] {
            for fg in [p.text, p.muted, p.dim, p.faint] {
                let b = luminance(bg);
                let f = luminance(fg);
                assert!(
                    (b.max(f) + 0.05) / (b.min(f) + 0.05) >= 4.5,
                    "{name} {fg:x} on {bg:x}"
                );
            }
        }
    }
    assert_eq!(Appearance::default().theme_id(), "graphite");
    assert_eq!(Appearance::default().with_theme("missing"), None);
}

#[test]
fn scale_clamps_and_keeps_buttons_inside_the_title_bar() {
    use std::cmp::Ordering;

    let mut size = UiSize::Standard
        .scaled(Ordering::Less)
        .scaled(Ordering::Less);
    for (expected, text, row, dock, icon, title) in [
        (UiSize::Small, 12., 28., 30., 16., 30.),
        (UiSize::Standard, 13., 28., 30., 16., 32.),
        (UiSize::Large, 15., 32., 34., 18., 36.),
        (UiSize::XLarge, 17., 36., 38., 20., 40.),
    ] {
        assert_eq!(size, expected);
        let a = Appearance::default().with_size(size);
        let m = a.metrics();
        assert_eq!(
            (m.text, m.row, m.dock, m.icon, m.title),
            (text, row, dock, icon, title)
        );
        assert!(m.icon + 4. <= m.icon_hit() && m.icon_hit() <= 32. && m.control_md + 2. <= m.dock);
        assert!(m.control_sm + 6. <= m.title);
        assert!(m.text * 1.8 <= m.row);
        size = size.scaled(Ordering::Greater);
    }
    let max = Appearance::default().with_size(size);
    assert_eq!(max.ui_size(), UiSize::XLarge);
    assert_eq!(max.metrics().text, 17.);
    assert!(compact(824., max));
    let reset = max.with_size(max.ui_size().scaled(Ordering::Equal));
    assert_eq!(reset, Appearance::default());
    assert!(!compact(824., reset));
    assert!(compact(430., reset));
}

#[test]
fn reset_preserves_detected_fonts_and_setters_never_change_another_preference() {
    let initial = Appearance::new(Some("Test Mono"));
    assert_eq!(initial.font(), "Space Grotesk");
    assert_eq!(initial.mono(), "IBM Plex Mono");
    assert!(initial.has_alternate_mono());
    assert!(!initial.alternate_mono());
    assert!(!initial.system_ui());

    let updated = initial
        .with_theme("oled")
        .expect("oled theme")
        .with_size(UiSize::Large)
        .with_english(true)
        .with_system_ui(true)
        .with_alternate_mono(true)
        .with_timeline_curve(true);
    assert_eq!(updated.theme_id(), "oled");
    assert_eq!(updated.theme_info().display_name(true), "OLED True Black");
    assert_eq!(updated.ui_size(), UiSize::Large);
    assert_eq!(updated.ui_size().display_name(true), "Large");
    assert_eq!(updated.font(), ".SystemUIFont");
    assert!(updated.system_ui());
    assert_eq!(updated.mono(), "Test Mono");
    assert!(updated.alternate_mono());
    assert!(updated.timeline_curve());
    assert_eq!(updated.label("中文", "English"), "English");
    assert_eq!(updated.reset(), initial);

    let no_alt = Appearance::default();
    assert!(!no_alt.has_alternate_mono());
    let attempted = no_alt.with_alternate_mono(true);
    assert!(!attempted.alternate_mono());
    assert_eq!(attempted.mono(), "IBM Plex Mono");
}

#[test]
fn custom_font_names_validate_preserve_cjk_and_reset_cleanly() {
    let base = Appearance::new(Some("Menlo"));
    let ui = base.with_ui_font(Some("  Inter  "));
    assert_eq!(ui.ui_font_name(), "Inter");
    assert_eq!(ui.custom_ui_font(), Some("Inter"));
    assert!(!ui.system_ui());
    assert_eq!(ui.font(), "Space Grotesk");

    let cjk = "苹方".repeat(40);
    assert_eq!(cjk.chars().count(), 80);
    let cjk_ui = base.with_ui_font(Some(&cjk));
    assert_eq!(cjk_ui.ui_font_name(), cjk);

    let too_long = "字".repeat(81);
    assert_eq!(base.with_ui_font(Some(&too_long)).custom_ui_font(), None);
    assert_eq!(
        base.with_ui_font(Some("irf-reserved")).custom_ui_font(),
        None
    );
    assert_eq!(base.with_ui_font(Some("IRF-Upper")).custom_ui_font(), None);
    assert_eq!(base.with_ui_font(Some("bad\nfont")).custom_ui_font(), None);
    assert_eq!(
        base.with_ui_font(Some("system")).ui_font_name(),
        ".SystemUIFont"
    );
    assert!(base.with_ui_font(Some("system")).system_ui());
    assert_eq!(ui.with_ui_font(Some("iris")).custom_ui_font(), None);
    assert_eq!(ui.with_system_ui(true).custom_ui_font(), None);

    let mono = ui.with_mono_font(Some("JetBrains Mono"));
    assert_eq!(mono.mono_font_name(), "JetBrains Mono");
    assert_eq!(mono.custom_mono_font(), Some("JetBrains Mono"));
    assert_eq!(
        mono.with_mono_font(Some("system")).mono_font_name(),
        "Menlo"
    );
    assert_eq!(
        mono.with_mono_font(Some("iris")).mono_font_name(),
        "IBM Plex Mono"
    );
    assert_eq!(mono.with_alternate_mono(true).custom_mono_font(), None);
    assert_eq!(mono.reset(), base);
}

#[test]
fn panel_and_track_bounds_are_finite_during_resize() {
    for width in [430., 640., 824., 1280.] {
        for height in [280., 420., 720.] {
            let b = panel_bounds(width, height);
            assert!(b.width <= width - 24. && b.width <= 560.);
            assert!(b.height <= 440. && b.top + b.height <= height - 12.);
        }
    }
    for n in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -20., 0.] {
        assert!(compact(n, Appearance::default()));
        let b = panel_bounds(n, n);
        assert!(b.width.is_finite() && b.height.is_finite() && b.top.is_finite());
        assert_eq!(fraction(n), 0.);
    }
    assert_eq!(fraction(0.25), 0.25);
    assert_eq!(fraction(1.5), 1.);
}

#[test]
fn unavailable_controls_keep_selection_and_explain_why() {
    let mut state = ControlState {
        selected: Some(true),
        disabled: Some("not authorized"),
        busy: Some("in progress"),
    };
    assert_eq!(state.reason(), Some("in progress"));
    assert!(!state.enabled());
    assert_eq!(state.selected, Some(true));
    state.busy = None;
    assert!(!state.enabled());
    assert_eq!(state.reason(), Some("not authorized"));
    state.disabled = None;
    assert!(state.enabled());
    assert_eq!(state.reason(), None);
}

#[test]
fn temporary_palette_leaves_the_original_and_all_non_color_preferences_untouched() {
    let base = Appearance::new(Some("Test Mono"))
        .with_english(true)
        .with_system_ui(true)
        .with_alternate_mono(true)
        .with_size(UiSize::Large);
    let mut custom = base.colors();
    custom.accent = 0x55aaee;
    let temporary = base.with_palette(custom);
    assert_ne!(temporary.colors(), base.colors());
    assert_eq!(temporary.metrics(), base.metrics());
    assert_eq!(temporary.mono(), base.mono());
    assert_eq!(temporary.font(), base.font());
    assert_eq!(temporary.english(), base.english());
    assert_eq!(temporary.system_ui(), base.system_ui());
    assert_eq!(temporary.alternate_mono(), base.alternate_mono());
    assert_eq!(base.colors().accent, 0xff5b1f);
}

#[test]
fn a_timeline_style_is_a_preference_and_reset_restores_the_plain_track() {
    let a = Appearance::default();
    assert!(!a.timeline_curve());
    let enabled = a.with_timeline_curve(true).with_english(true);
    assert!(enabled.timeline_curve());
    assert!(enabled.english());
    let overlay = enabled.with_palette(Appearance::default().colors());
    assert!(overlay.timeline_curve());
    assert!(!enabled.reset().timeline_curve());
}

#[test]
fn theme_tokens_verify_wcag_aa_and_monotonic_tiers_across_all_six_builtin_themes() {
    let expected_ids = ["graphite", "oled", "studio", "glacier", "daylight", "paper"];
    let themes = builtin_themes();
    let ids: Vec<&str> = themes.iter().map(|t| t.id).collect();
    assert_eq!(ids, expected_ids);

    for info in themes {
        assert_eq!(builtin_theme_id(info.id), Some(info.id));
        assert_eq!(
            builtin_theme_id(&info.id.to_ascii_uppercase()),
            Some(info.id)
        );
        let a = Appearance::default()
            .with_theme(info.id)
            .expect("built-in theme must resolve");
        assert_eq!(a.theme_id(), info.id);
        assert!(!a.has_custom_palette());

        let t = a.tokens();
        assert_eq!(t.bg.a, 1.0, "{}: bg must stay opaque", info.id);
        assert_eq!(t.is_light, matches!(info.id, "daylight" | "paper"));
        assert_eq!(t.is_dark(), !t.is_light);
        assert_eq!(
            (t.r_xs, t.r_sm, t.r_md, t.r_lg),
            (px(0.), px(0.), px(0.), px(0.))
        );
        assert_eq!(t.r_pill, px(999.));
        assert_eq!(t.timeline_end_radius(), px(1.));

        let surfaces = [
            ("bg", t.bg),
            ("surface", t.surface),
            ("surface_raised", t.surface_raised),
            ("titlebar_bg", t.titlebar_bg),
            ("dock_bg", t.dock_bg),
            ("sidebar_bg", t.sidebar_bg),
            ("card_bg", t.card_bg),
            ("hover", t.hover),
            ("selected", t.selected),
            ("overlay", composite(t.overlay, t.bg)),
            ("badge_bg", t.badge_bg),
        ];
        let text_tiers = [
            ("text", t.text),
            ("text_muted", t.text_muted),
            ("text_dim", t.text_dim),
            ("text_faint", t.text_faint),
        ];
        for (surface_name, bg) in surfaces {
            for (tier_name, fg) in text_tiers {
                let cr = contrast_ratio(fg, bg);
                assert!(
                    cr >= 4.5,
                    "{}: {tier_name} on {surface_name} contrast {cr:.2} < 4.5",
                    info.id
                );
            }
        }

        // Accent and danger contrast across interactive surfaces.
        for bg in [t.bg, t.surface, t.selected] {
            let cr = contrast_ratio(t.accent, bg);
            assert!(cr >= 4.5, "{}: accent contrast {cr:.2} < 4.5", info.id);
        }
        for bg in [t.bg, t.surface] {
            let cr = contrast_ratio(t.danger, bg);
            assert!(cr >= 4.5, "{}: danger contrast {cr:.2} < 4.5", info.id);
        }

        // Primary CTA text on accent & accent_hover.
        assert!(
            contrast_ratio(t.on_accent, t.accent) >= 4.5,
            "{}: on_accent on accent < 4.5",
            info.id
        );
        assert!(
            contrast_ratio(t.on_accent, t.accent_hover) >= 4.5,
            "{}: on_accent on accent_hover < 4.5",
            info.id
        );
        assert_eq!(
            t.on_accent, t.bg,
            "{}: Direction C primary CTA ink matches window bg",
            info.id
        );

        // Tinted badges/banners remain legible with primary text.
        assert!(
            contrast_ratio(t.text, composite(t.accent_tint, t.surface)) >= 4.5,
            "{}: text on accent_tint < 4.5",
            info.id
        );
        assert!(
            contrast_ratio(t.text, composite(t.danger_tint, t.surface)) >= 4.5,
            "{}: text on danger_tint < 4.5",
            info.id
        );

        // Strictly monotonic text luminance hierarchy.
        let (l0, l1, l2, l3) = (
            relative_luminance(t.text),
            relative_luminance(t.text_muted),
            relative_luminance(t.text_dim),
            relative_luminance(t.text_faint),
        );
        if t.is_dark() {
            assert!(
                l0 > l1 && l1 > l2 && l2 > l3,
                "{}: dark text tiers not strictly monotonic",
                info.id
            );
        } else {
            assert!(
                l0 < l1 && l1 < l2 && l2 < l3,
                "{}: light text tiers not strictly monotonic",
                info.id
            );
        }

        // Timeline track & buffer contrast across bg, surface, and overlay.
        assert_eq!(t.timeline_track, t.track);
        assert_eq!(t.timeline_fill, t.accent);
        assert_eq!(t.timeline_ab, t.text);
        assert_eq!(t.timeline_marker, t.accent);
        for (surface_name, bg) in [
            ("bg", t.bg),
            ("surface", t.surface),
            ("overlay", composite(t.overlay, t.bg)),
        ] {
            let track_cr = contrast_ratio(t.timeline_track, bg);
            let buf_cr = contrast_ratio(t.timeline_buffer, bg);
            assert!(
                track_cr >= 2.2,
                "{}: timeline_track on {surface_name} {track_cr:.2} < 2.2",
                info.id
            );
            assert!(
                buf_cr > track_cr,
                "{}: timeline_buffer ({buf_cr:.2}) must exceed timeline_track ({track_cr:.2}) on {surface_name}",
                info.id
            );
        }
    }

    // OLED surface separation invariant from main's contrast.rs.
    let oled = ThemeTokens::for_theme("oled");
    assert!(contrast_ratio(oled.selected, oled.surface) >= 1.25);
    assert!(contrast_ratio(oled.hover, oled.surface) >= 1.12);
    assert_eq!(
        ThemeTokens::for_theme("graphite").titlebar_bg,
        rgb_opaque(0x1b1d20)
    );
    assert_eq!(oled.titlebar_bg, rgb_opaque(0x050506));
    assert_eq!(
        ThemeTokens::for_theme("studio").titlebar_bg,
        rgb_opaque(0x23201e)
    );
    assert_eq!(
        ThemeTokens::for_theme("glacier").titlebar_bg,
        rgb_opaque(0x161d2a)
    );
    assert_eq!(
        ThemeTokens::for_theme("daylight").titlebar_bg,
        rgb_opaque(0xeceef2)
    );
    assert_eq!(
        ThemeTokens::for_theme("paper").titlebar_bg,
        rgb_opaque(0xe6e2da)
    );
    assert_eq!(builtin_theme_id("nonexistent"), None);
}

#[test]
fn theme_tokens_metrics_and_spacing_scale_across_all_four_ui_sizes() {
    let expected = [
        (
            UiSize::Small,
            (10., 11., 12., 13.),
            (12., 16., 20.),
            (24., 28., 28., 30., 30.),
            (4., 8., 12., 16.),
        ),
        (
            UiSize::Standard,
            (11., 12., 13., 15.),
            (14., 16., 20.),
            (24., 28., 28., 30., 32.),
            (4., 8., 12., 16.),
        ),
        (
            UiSize::Large,
            (12., 13., 15., 17.),
            (16., 18., 22.),
            (28., 32., 32., 34., 36.),
            (5., 9., 14., 18.),
        ),
        (
            UiSize::XLarge,
            (13., 15., 17., 20.),
            (18., 20., 24.),
            (32., 36., 36., 38., 40.),
            (5., 10., 16., 21.),
        ),
    ];

    for (
        size,
        (xs, sm, md, lg),
        (ism, imd, ilg),
        (csm, cmd, row, dock, title),
        (sp1, sp2, sp3, sp4),
    ) in expected
    {
        let a = Appearance::default().with_size(size);
        assert_eq!(a.ui_size(), size);
        let t = a.tokens();
        assert_eq!(
            (t.text_xs, t.text_sm, t.text_md, t.text_lg),
            (px(xs), px(sm), px(md), px(lg))
        );
        assert_eq!(
            (t.icon_sm, t.icon_md, t.icon_lg),
            (px(ism), px(imd), px(ilg))
        );
        assert_eq!(
            (
                t.control_h_sm,
                t.control_h_md,
                t.row_h,
                t.dock_h,
                t.titlebar_h,
            ),
            (px(csm), px(cmd), px(row), px(dock), px(title))
        );
        assert_eq!(
            (t.sp_1, t.sp_2, t.sp_3, t.sp_4),
            (px(sp1), px(sp2), px(sp3), px(sp4))
        );
        assert_eq!(
            (t.timeline_idle, t.timeline_active, t.timeline_hit),
            (px(4.), px(6.), px(18.))
        );
        assert_eq!(t.font_ui, FONT_UI);
        assert_eq!(t.font_mono, FONT_MONO);
    }
}

#[test]
fn custom_palette_derives_safe_contrast_tokens_and_rounded_override() {
    let base = Appearance::default();
    let mut custom = base.colors();
    custom.accent = 0x112233;
    let t = base.with_palette(custom).tokens();
    assert_eq!(t.bg.a, 1.0);
    assert!(contrast_ratio(t.on_accent, t.accent) >= 4.5);
    assert!(contrast_ratio(t.on_accent, t.accent_hover) >= 4.5);
    assert!(t.overlay.a > 0.85 && t.overlay.a < 1.0);

    let rounded = t.with_corner_radius(10.);
    assert_eq!(
        (rounded.r_lg, rounded.r_md, rounded.r_sm, rounded.r_xs),
        (px(10.), px(7.), px(4.), px(3.))
    );
    assert_eq!(rounded.timeline_end_radius(), px(99.));
    assert_eq!(rounded.timeline_thumb_geometry(false), (10., 10., px(99.)));
    assert_eq!(rounded.timeline_thumb_geometry(true), (12., 12., px(99.)));
    assert_eq!(t.timeline_thumb_geometry(false), (4., 10., px(1.)));
    assert_eq!(t.timeline_thumb_geometry(true), (6., 12., px(1.)));
}

#[test]
fn bundled_svg_glyphs_cover_all_63_icons_and_round_trip_names() {
    assert_eq!(Glyph::ALL.len(), 63);
    for &g in Glyph::ALL {
        let name = g.name();
        assert_eq!(Glyph::from_name(name), Some(g), "lookup failed for {name}");
        assert_eq!(
            Glyph::from_name(&name.to_ascii_uppercase()),
            Some(g),
            "case-insensitive lookup failed for {name}"
        );
        let raw = std::str::from_utf8(g.bytes())
            .expect("valid utf-8 svg")
            .trim();
        assert!(
            raw.starts_with("<svg ") && raw.ends_with("</svg>"),
            "invalid svg wrapper for {name}"
        );
    }
    assert_eq!(Glyph::from_name("star_fill"), Some(Glyph::StarFill));
    assert_eq!(Glyph::from_name(""), None);
    assert_eq!(Glyph::from_name("nonexistent-glyph"), None);
}

#[test]
fn ellipsis_helpers_configure_single_and_multi_line_truncation_safely() {
    let clean = SharedString::from("山脊线 S01E02 暮色.mkv");
    assert_eq!(normalize_single_line(clean.clone()), clean);
    assert_eq!(
        normalize_single_line(SharedString::from("a\nb\r\nc\u{2028}d")).as_ref(),
        "a b c d"
    );

    let mut single = ellipsis_text("single");
    assert_eq!(single.style().text.white_space, Some(WhiteSpace::Nowrap));
    assert_eq!(single.style().text.line_clamp, None);
    assert_eq!(
        single.style().text.text_overflow,
        Some(TextOverflow::Truncate(SharedString::new_static("…")))
    );
    assert_eq!(single.style().overflow.x, Some(Overflow::Hidden));

    let mut multi = ellipsis_text_lines("line 1\nline 2", 2);
    assert_eq!(multi.style().text.white_space, None);
    assert_eq!(multi.style().text.line_clamp, Some(2));
    assert_eq!(
        multi.style().text.text_overflow,
        Some(TextOverflow::Truncate(SharedString::new_static("…")))
    );
}
