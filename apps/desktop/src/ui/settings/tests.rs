use super::{
    JumpState, appearance_from_preferences,
    catalog::{
        Category, ControlKind, MainPanel, SETTINGS, SearchTarget, SettingId, advanced_count,
        change_for_segment, change_for_toggle, is_default, reset_change, scroll_slot_for, search,
        selected_index, toggle_value,
    },
};
use crate::ui::kit::{UiSize, builtin_themes};
use iris_data::config::{Change, Preferences};

#[test]
fn search_matches_zh_en_options_advanced_links_themes_and_empty() {
    // Chinese title + option labels
    let hits = search("悬浮胶囊", false);
    assert!(hits.iter().any(|hit| {
        matches!(
            hit.target,
            SearchTarget::Setting {
                id: SettingId::DockStyle,
                category: Category::Appearance,
                advanced: false
            }
        )
    }));

    // English option label
    let hits = search("shuffle", true);
    assert!(hits.iter().any(|hit| {
        matches!(
            hit.target,
            SearchTarget::Setting {
                id: SettingId::EndBehavior,
                category: Category::Playback,
                advanced: false
            }
        )
    }));

    // Advanced item carries category breadcrumb ("外观 › 高级" / "Appearance › Advanced")
    let zh_adv = search("等宽字体", false);
    let mono_zh = zh_adv
        .iter()
        .find(|hit| {
            matches!(
                hit.target,
                SearchTarget::Setting {
                    id: SettingId::MonoFont,
                    ..
                }
            )
        })
        .expect("mono_font hit in zh");
    assert_eq!(mono_zh.breadcrumb, "外观 › 高级");

    let en_adv = search("artifacts", true);
    let hw_en = en_adv
        .iter()
        .find(|hit| {
            matches!(
                hit.target,
                SearchTarget::Setting {
                    id: SettingId::HardwareDecoding,
                    category: Category::Playback,
                    advanced: true
                }
            )
        })
        .expect("hardware_decoding description hit in en");
    assert_eq!(hw_en.breadcrumb, "Playback › Advanced");

    // Theme keyword and built-in theme names resolve to Theme
    for q in ["主题", "theme", "冰川", "glacier", "OLED", "Warm Paper"] {
        let hits = search(q, false);
        assert!(
            hits.first().is_some_and(|hit| matches!(
                hit.target,
                SearchTarget::Setting {
                    id: SettingId::Theme,
                    category: Category::Appearance,
                    advanced: false
                }
            )),
            "expected Theme hit first for {q:?}, got {hits:?}"
        );
    }

    // Navigation link discovery
    let nav = search("快捷键", false);
    assert!(nav.iter().any(|hit| matches!(
        hit.target,
        SearchTarget::Link {
            panel: MainPanel::Shortcuts,
            category: Category::General
        }
    )));

    // Empty / whitespace / unmatched
    assert!(search("   ", false).is_empty());
    assert!(search("definitely-no-such-setting-xyz", true).is_empty());
}

#[test]
fn reset_visibility_matches_preferences_default_for_all_26_fields() {
    let defaults = Preferences::default();
    assert!(is_default(SettingId::Theme, &defaults));
    for spec in SETTINGS {
        assert!(
            is_default(spec.id, &defaults),
            "default check failed for {:?}",
            spec.id
        );
        match spec.kind {
            ControlKind::Toggle => {
                let current = toggle_value(spec.id, &defaults);
                let toggled = change_for_toggle(spec.id, !current).expect("toggle change");
                let mut modified = defaults.clone();
                apply_change(&mut modified, toggled);
                assert!(
                    !is_default(spec.id, &modified),
                    "{:?} should differ",
                    spec.id
                );
                apply_change(&mut modified, reset_change(spec.id));
                assert!(is_default(spec.id, &modified), "{:?} should reset", spec.id);
            }
            ControlKind::Segmented(options) => {
                let def_idx = selected_index(spec.id, &defaults);
                for idx in 0..options.len() {
                    let change = change_for_segment(spec.id, idx).expect("segment change");
                    let mut modified = defaults.clone();
                    apply_change(&mut modified, change);
                    assert_eq!(selected_index(spec.id, &modified), idx);
                    assert_eq!(is_default(spec.id, &modified), idx == def_idx);
                    apply_change(&mut modified, reset_change(spec.id));
                    assert!(is_default(spec.id, &modified));
                }
            }
        }
    }

    // Theme reset restores default theme across every built-in theme.
    for info in builtin_themes() {
        let mut modified = defaults.clone();
        modified.theme = info.id.into();
        assert_eq!(
            is_default(SettingId::Theme, &modified),
            info.id == defaults.theme
        );
        apply_change(&mut modified, reset_change(SettingId::Theme));
        assert!(is_default(SettingId::Theme, &modified));
    }
    assert_eq!(SETTINGS.len() + 1, 26); // 25 rows + Theme swatch grid = 26 fields
}

#[test]
fn jump_expands_advanced_and_generation_guards_stale_clear() {
    let mut nav = JumpState::default();
    assert_eq!(nav.category, Category::Appearance);
    assert_eq!(nav.advanced_open, [false, false, false]);
    assert!(advanced_count(Category::Appearance) == 5);
    assert!(advanced_count(Category::Playback) == 4);

    let (gen1, slot1) = nav.jump_to(SettingId::HardwareDecoding, Category::Playback, true);
    assert_eq!(nav.category, Category::Playback);
    assert!(nav.advanced_open[Category::Playback.index()]);
    assert!(!nav.advanced_open[Category::Appearance.index()]);
    assert!(nav.highlighted(SettingId::HardwareDecoding));
    assert_eq!(
        slot1,
        scroll_slot_for(SettingId::HardwareDecoding, Category::Playback)
    );
    assert!(slot1 > 0);

    // A second jump supersedes the first; stale timer cannot clear the new row.
    let (gen2, _) = nav.jump_to(SettingId::MonoFont, Category::Appearance, true);
    assert_ne!(gen1, gen2);
    assert!(nav.advanced_open[Category::Appearance.index()]);
    assert!(!nav.clear_if_gen(gen1));
    assert!(nav.highlighted(SettingId::MonoFont));
    assert!(nav.clear_if_gen(gen2));
    assert!(!nav.highlighted(SettingId::MonoFont));

    // Manual category switch clears any active highlight.
    nav.jump_to(SettingId::SeekStep, Category::Playback, false);
    assert!(nav.highlighted(SettingId::SeekStep));
    nav.select_category(Category::General);
    assert!(!nav.highlighted(SettingId::SeekStep));
}

#[test]
fn appearance_projection_mirrors_preferences() {
    let prefs = Preferences {
        theme: "daylight".into(),
        ui_size: "xlarge".into(),
        language: "en".into(),
        ui_font: "system".into(),
        mono_font: "system".into(),
        timeline_style: "standard".into(),
        ..Preferences::default()
    };

    let appearance = appearance_from_preferences(&prefs, Some("Menlo"));
    assert_eq!(appearance.theme_id(), "daylight");
    assert_eq!(appearance.ui_size(), UiSize::XLarge);
    assert!(appearance.english());
    assert!(appearance.system_ui());
    assert!(appearance.alternate_mono());
    assert!(!appearance.timeline_curve());
}

fn apply_change(prefs: &mut Preferences, change: Change) {
    match change {
        Change::SeekStep(v) => prefs.seek_step = v,
        Change::ResumePlayback(v) => prefs.resume_playback = v,
        Change::SimultaneousPlayback(v) => prefs.simultaneous_playback = v,
        Change::RememberWindowSize(v) => prefs.remember_window_size = v,
        Change::AlwaysOnTopMode(v) => prefs.always_on_top_mode = v,
        Change::OpenWindowSize(v) => prefs.open_window_size = v,
        Change::FitWindowToVideo(v) => prefs.fit_window_to_video = v,
        Change::FramelessWindow(v) => prefs.frameless_window = v,
        Change::FullscreenHideMs(v) => prefs.fullscreen_hide_ms = v,
        Change::Theme(v) => prefs.theme = v,
        Change::UiSize(v) => prefs.ui_size = v,
        Change::Language(v) => prefs.language = v,
        Change::UiFont(v) => prefs.ui_font = v,
        Change::MonoFont(v) => prefs.mono_font = v,
        Change::TimelineStyle(v) => prefs.timeline_style = v,
        Change::TimelineVisibility(v) => prefs.timeline_visibility = v,
        Change::DockStyle(v) => prefs.dock_style = v,
        Change::SidebarSide(v) => prefs.sidebar_side = v,
        Change::SidebarEdgeReveal(v) => prefs.sidebar_edge_reveal = v,
        Change::EndBehavior(v) => prefs.end_behavior = v,
        Change::HoldSpeed(v) => prefs.hold_speed = v,
        Change::SpeedStep(v) => prefs.speed_step = v,
        Change::SingleWindow(v) => prefs.single_window = v,
        Change::HardwareDecoding(v) => prefs.hardware_decoding = v,
        Change::ScreenshotFormat(v) => prefs.screenshot_format = v,
        Change::ScreenshotSubtitles(v) => prefs.screenshot_subtitles = v,
    }
}
