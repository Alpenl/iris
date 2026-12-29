use super::*;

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
    let mut a = Appearance::default();
    for (name, window, accent) in [
        ("石墨模块", 0x0e0f11, 0xff5b1f),
        ("OLED 纯黑暗房", 0x000000, 0xff5b1f),
        ("胶片暖灰审片", 0x141312, 0xe59934),
        ("冰川高对比", 0x0b0e14, 0x38bdf8),
        ("明亮日间审片", 0xf5f6f8, 0xb83b0b),
        ("柔纸浅灰", 0xefece6, 0x9a4406),
    ] {
        let p = a.colors();
        assert_eq!(
            (a.value(Change::Theme), p.window, p.accent),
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
        a.apply(Change::Theme);
    }
    assert_eq!(a, Appearance::default());
}

#[test]
fn scale_clamps_and_keeps_buttons_inside_native_titles() {
    let mut a = Appearance::default();
    a.scale(-1);
    a.scale(-1);
    for (text, row, dock, icon, mac, win) in [
        (12., 28., 36., 16., 36., 30.),
        (13., 28., 36., 16., 36., 32.),
        (15., 32., 40., 18., 40., 36.),
        (17., 36., 44., 20., 44., 40.),
    ] {
        let m = a.metrics();
        assert_eq!(
            (
                m.text,
                m.row,
                m.dock,
                m.icon,
                m.title_height(36.),
                m.title_height(32.)
            ),
            (text, row, dock, icon, mac, win)
        );
        assert!(m.icon + 4. <= m.icon_hit() && m.icon_hit() <= 32. && m.row + 4. <= m.dock);
        assert!(m.text * 1.8 <= m.row);
        a.scale(1);
    }
    assert_eq!(a.metrics().text, 17.);
    assert!(compact(824., a));
    a.scale(0);
    assert_eq!(a, Appearance::default());
    assert!(!compact(824., a));
    assert!(compact(430., a));
}

#[test]
fn reset_preserves_detected_fonts_and_cycling_never_changes_another_preference() {
    let mut a = Appearance::new(Some("Test Mono"));
    let initial = a;
    assert_eq!(a.font(), "Space Grotesk");
    assert_eq!(a.mono(), "IBM Plex Mono");
    for setting in Change::ALL {
        if setting != Change::Reset {
            let before = a.value(setting);
            assert!(a.apply(setting));
            assert_ne!(a.value(setting), before);
        }
    }
    assert_eq!(a.mono(), "Test Mono");
    assert_eq!(a.label("中文", "English"), "English");
    assert_eq!(a.value(Change::Theme), "OLED True Black");
    assert_eq!(a.value(Change::Size), "Large");
    assert!(a.apply(Change::Reset));
    assert_eq!(a, initial);
    assert!(!Appearance::default().apply(Change::Mono));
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
    let mut base = Appearance::new(Some("Test Mono"));
    for change in [Change::Language, Change::Font, Change::Mono, Change::Size] {
        base.apply(change);
    }
    let mut custom = base.colors();
    custom.accent = 0x55aaee;
    let temporary = base.with_palette(custom);
    assert_ne!(temporary.colors(), base.colors());
    assert_eq!(temporary.metrics(), base.metrics());
    assert_eq!(temporary.mono(), base.mono());
    assert_eq!(temporary.font(), base.font());
    assert_eq!(temporary.english(), base.english());
    assert_eq!(base.colors().accent, 0xff5b1f);
}

#[test]
fn a_timeline_style_is_a_preference_and_reset_restores_the_plain_track() {
    let mut a = Appearance::default();
    assert!(!a.timeline_curve());
    assert_eq!(a.value(Change::TimelineCurve), "标准");
    assert!(a.apply(Change::TimelineCurve));
    assert!(a.timeline_curve());
    assert!(a.value(Change::TimelineCurve).contains("无数据"));
    a.apply(Change::Language);
    assert_eq!(a.title(Change::TimelineCurve), "Timeline style");
    assert_eq!(
        a.value(Change::TimelineCurve),
        "Energy (standard without data)"
    );
    let overlay = a.with_palette(Appearance::default().colors());
    assert!(overlay.timeline_curve());
    a.apply(Change::Reset);
    assert!(!a.timeline_curve());
}
