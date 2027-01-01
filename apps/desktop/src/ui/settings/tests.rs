use super::{
    JumpState, appearance_from_preferences,
    catalog::{
        ControlKind, QueryTerms, SETTINGS, SearchTarget, SettingId, advanced_count,
        change_for_segment, change_for_stepper, change_for_toggle, scroll_slot_for, search,
        selected_index, shortcut_row_matches_terms, stepper_value, toggle_value,
    },
    types::{
        AboutLink, AboutSnapshot, Category, GeneralSnapshot, GestureRow, PluginEntry,
        PluginsSnapshot, PresetEntry, PresetsSnapshot, SettingsCommand, SettingsState,
        ShortcutConflict, ShortcutRow, ShortcutsSnapshot, Subpage,
    },
    valid_confirm_key, valid_recording_target,
};
use crate::ui::kit::UiSize;
use iris_data::config::{Change, Preferences};

#[test]
fn pinning_is_unavailable_only_on_unsupported_window_systems() {
    use crate::platform::window_placement::Failure;
    for english in [false, true] {
        let reason =
            super::unavailable_setting(SettingId::AlwaysOnTopMode, false, english).unwrap();
        assert_eq!(reason, Failure::PinUnsupported.message(english));
        assert!(reason.contains(if english {
            "cannot pin"
        } else {
            "无法置顶"
        }));
        assert_eq!(
            super::unavailable_setting(SettingId::AlwaysOnTopMode, true, english),
            None
        );
        assert_eq!(
            super::unavailable_setting(SettingId::FramelessWindow, false, english),
            None
        );
    }
}

fn make_shortcut_row(
    id: &str,
    zh: String,
    en: String,
    key: String,
    customized: bool,
) -> ShortcutRow {
    ShortcutRow {
        id: id.into(),
        group_zh: "播放".into(),
        group_en: "Playback".into(),
        label_zh: zh,
        label_en: en,
        keys: vec![key],
        customized,
    }
}

fn sample_state() -> SettingsState {
    SettingsState {
        persisted: true,
        alternate_mono: Some("Menlo"),
        gestures: vec![GestureRow {
            content: "video".into(),
            slot: "wheel".into(),
            label_zh: "滚轮".into(),
            label_en: "Scroll wheel".into(),
            value: "volume".into(),
            options: Vec::new(),
        }],
        shortcuts: ShortcutsSnapshot {
            rows: vec![make_shortcut_row(
                "toggle_pause",
                "播放或暂停".into(),
                "Play or pause".into(),
                "Space".into(),
                false,
            )],
            ..Default::default()
        },
        plugins: PluginsSnapshot {
            available: true,
            plugins: vec![PluginEntry {
                id: "webdav".into(),
                name: "WebDAV 远程存储".into(),
                version: "0.0.13".into(),
                enabled: true,
                summary: "浏览 NAS".into(),
                status_label: None,
                is_error: false,
                can_uninstall: true,
                permissions: Vec::new(),
            }],
            ..Default::default()
        },
        about: AboutSnapshot {
            version: "0.0.67",
            update_status: "离线模式".into(),
            links: vec![AboutLink {
                id: "releases".into(),
                label_zh: "更新日志".into(),
                label_en: "Changelog".into(),
                desc_zh: "版本说明".into(),
                desc_en: "Release notes".into(),
                url: "https://github.com/Alpenl/iris/releases".into(),
            }],
            ..Default::default()
        },
        ..SettingsState {
            preferences: Preferences::default(),
            persisted: false,
            resolved_english: false,
            notice: None,
            alternate_mono: None,
            plugin_themes: Vec::new(),
            general: GeneralSnapshot::default(),
            presets: PresetsSnapshot::default(),
            gestures: Vec::new(),
            shortcuts: ShortcutsSnapshot::default(),
            plugins: PluginsSnapshot::default(),
            about: AboutSnapshot::default(),
        }
    }
}

fn has_hit(state: &SettingsState, q: &str, en: bool, f: impl Fn(&SearchTarget) -> bool) -> bool {
    search(state, q, en).iter().any(|h| f(&h.target))
}

#[test]
fn local_help_and_feedback_can_be_found_without_any_external_links() {
    let mut state = sample_state();
    state.about.links.clear();
    for (queries, expected) in [
        (
            ["帮助与入门", "getting started", "help"],
            SettingsCommand::OpenHelp,
        ),
        (
            ["离线反馈", "Offline feedback", "feedback"],
            SettingsCommand::OpenFeedback,
        ),
    ] {
        for query in queries {
            for english in [false, true] {
                let hits = search(&state, query, english);
                let Some(SearchTarget::Local(action)) = hits.first().map(|hit| &hit.target) else {
                    panic!("missing local action for {query}");
                };
                assert_eq!(action.command(&state).as_ref(), Some(&expected));
                assert_eq!(hits[0].breadcrumb, Category::About.label(english));
            }
        }
    }
}

#[test]
fn diagnostic_search_rechecks_availability_before_opening_the_preview() {
    let mut state = sample_state();
    for english in [false, true] {
        for query in ["导出离线诊断包", "Export offline diagnostics"] {
            state.general.local_recording = None;
            assert!(search(&state, query, english).is_empty());
            for recording in [true, false] {
                state.general.local_recording = Some(recording);
                let hits = search(&state, query, english);
                let SearchTarget::Local(action) = hits[0].target else {
                    panic!("expected a preview action");
                };
                assert_eq!(
                    action.command(&state),
                    Some(SettingsCommand::ExportDiagnostics)
                );
                state.general.local_recording = None;
                assert_eq!(action.command(&state), None);
            }
        }
    }
}

#[test]
fn settings_search_controls_follow_the_target_across_filters_and_languages() {
    let mut state = sample_state();
    state.general.local_recording = Some(true);
    let result = |q: &str, english| search(&state, q, english).remove(0).control_id;
    assert_eq!(result("帮助与入门", false), result("getting started", true));
    assert_ne!(result("帮助与入门", false), result("离线反馈", false));
    assert_ne!(result("离线反馈", false), result("导出离线诊断包", false));
    let hits = search(&state, "offline", true);
    assert!(hits.len() >= 2);
    for hit in hits {
        assert_eq!(result(&hit.title, true), hit.control_id);
    }
}

#[test]
fn search_matches_all_7_categories_aliases_themes_subpages_and_empty() {
    let s = sample_state();
    assert!(has_hit(&s, "硬解", false, |t| matches!(
        t,
        SearchTarget::Setting {
            id: SettingId::HardwareDecoding,
            category: Category::Playback,
            advanced: true
        }
    )));
    let ass = search(&s, "ASS", true);
    let hit = ass
        .iter()
        .find(|h| {
            matches!(
                h.target,
                SearchTarget::Setting {
                    id: SettingId::AssOverride,
                    ..
                }
            )
        })
        .expect("ass_override hit");
    assert_eq!(hit.breadcrumb, "Tracks & Audio › Advanced");

    for q in "主题|theme|冰川|glacier|OLED|Warm Paper".split('|') {
        assert!(
            search(&s, q, false).first().is_some_and(|h| matches!(
                h.target,
                SearchTarget::Setting {
                    id: SettingId::Theme,
                    category: Category::Appearance,
                    advanced: false
                }
            )),
            "expected Theme hit first for {q:?}"
        );
    }
    assert!(has_hit(&s, "备份", false, |t| matches!(
        t,
        SearchTarget::Subpage {
            category: Category::General,
            subpage: Subpage::Backup
        }
    )));
    assert!(has_hit(&s, "播放或暂停", false, |t| matches!(
        t,
        SearchTarget::ShortcutQuery(_)
    )));
    assert!(has_hit(&s, "WebDAV", false, |t| matches!(
        t,
        SearchTarget::Subpage {
            category: Category::Plugins,
            subpage: Subpage::PluginDetail(_)
        }
    )));
    assert!(has_hit(&s, "更新日志", false, |t| matches!(
        t,
        SearchTarget::Category(Category::About)
    )));
    assert!(has_hit(&s, "滚轮", false, |t| matches!(
        t,
        SearchTarget::Gestures
    )));
    assert!(search(&s, "   ", false).is_empty());
    assert!(search(&s, "definitely-no-such-setting-xyz", true).is_empty());
}

#[test]
fn passthrough_search_never_edits_a_shared_profile_value() {
    let state = sample_state();
    for (query, english) in [
        ("Dolby", true),
        ("透传", false),
        ("直通", false),
        ("passthrough", true),
    ] {
        let hit = search(&state, query, english).remove(0);
        let SearchTarget::Setting {
            id,
            category: Category::Tracks,
            advanced: false,
        } = hit.target
        else {
            panic!("missing receiver controls");
        };
        assert_eq!(id, SettingId::OutputChannels);
        assert!(
            change_for_segment(id, 2).is_none(),
            "a window cannot set another receiver's policy"
        );
    }
}

#[test]
fn every_control_can_return_to_the_default_value() {
    let defaults = Preferences::default();
    let with = |changes: Vec<Change>| {
        let mut prefs = defaults.clone();
        for change in changes {
            apply_change(&mut prefs, change);
        }
        prefs
    };
    for spec in SETTINGS {
        let id = spec.id;
        match spec.kind {
            ControlKind::Toggle => {
                let current = toggle_value(id, &defaults);
                let there = change_for_toggle(id, !current).unwrap();
                let back = change_for_toggle(id, current).unwrap();
                assert_ne!(with(vec![there.clone()]), defaults, "{id:?}");
                assert_eq!(with(vec![there, back]), defaults, "{id:?}");
            }
            ControlKind::Segmented(options) => {
                let home = selected_index(id, &defaults);
                for index in 0..options.len() {
                    let there = change_for_segment(id, index).unwrap();
                    let back = change_for_segment(id, home).unwrap();
                    let changed = with(vec![there.clone()]);
                    assert_eq!(selected_index(id, &changed), index, "{id:?}");
                    assert_eq!(changed == defaults, index == home, "{id:?}");
                    assert_eq!(with(vec![there, back]), defaults, "{id:?}");
                }
            }
            ControlKind::Stepper { min, max, step, .. } => {
                let current = stepper_value(id, &defaults);
                let target = if current + step <= max {
                    current + step
                } else {
                    min
                };
                let there = change_for_stepper(id, target).unwrap();
                let back = change_for_stepper(id, current).unwrap();
                assert_ne!(with(vec![there.clone()]), defaults, "{id:?}");
                assert_eq!(with(vec![there, back]), defaults, "{id:?}");
            }
            // An empty font field and "Ask each time" save these defaults.
            ControlKind::FontWithPreset { .. } => {
                let font = match id {
                    SettingId::UiFont => &defaults.ui_font,
                    _ => &defaults.mono_font,
                };
                assert_eq!(font, "iris");
            }
            ControlKind::FontOnly { .. } => assert!(defaults.sub_font.is_empty()),
            ControlKind::FolderPicker => assert!(defaults.screenshot_dir.is_empty()),
            ControlKind::OutputChannels => {
                assert_eq!(id, SettingId::OutputChannels);
                assert!(change_for_toggle(id, true).is_none());
                assert!(change_for_stepper(id, 1.0).is_none());
            }
        }
    }
    assert_eq!(SETTINGS.len() + 1, 47);
}

#[test]
fn jump_expands_advanced_and_epoch_guards_stale_clear() {
    let mut nav = JumpState::default();
    assert_eq!(nav.category, Category::Appearance);
    assert_eq!(advanced_count(Category::Appearance), 8);
    assert_eq!(advanced_count(Category::Playback), 8);
    assert_eq!(advanced_count(Category::Tracks), 7);

    let (e1, slot1) = nav.jump_to(SettingId::HardwareDecoding, Category::Playback, true);
    assert_eq!(nav.category, Category::Playback);
    assert!(nav.advanced_open[Category::Playback.index()]);
    assert!(!nav.advanced_open[Category::Tracks.index()]);
    assert!(nav.highlighted(SettingId::HardwareDecoding));
    assert_eq!(
        slot1,
        scroll_slot_for(SettingId::HardwareDecoding, Category::Playback)
    );

    let (e2, _) = nav.jump_to(SettingId::DownmixSurround, Category::Tracks, true);
    assert_ne!(e1, e2);
    assert!(nav.advanced_open[Category::Tracks.index()]);
    assert!(!nav.clear_if_epoch(e1));
    assert!(nav.highlighted(SettingId::DownmixSurround));
    assert!(nav.clear_if_epoch(e2));
    assert!(!nav.highlighted(SettingId::DownmixSurround));

    nav.open_subpage(Category::General, Some(Subpage::Backup));
    assert_eq!(nav.subpage, Some(Subpage::Backup));
    nav.select_category(Category::About);
    assert_eq!(nav.subpage, None);

    // Opening gestures expands Playback Advanced and points past Playback rows.
    let mut gnav = JumpState::default();
    let gslot = gnav.open_gestures();
    assert_eq!(gnav.category, Category::Playback);
    assert!(gnav.advanced_open[Category::Playback.index()]);
    // Page title (1) + 10 main rows + 2 non-Playback headings (Window, Screenshots)
    // + Advanced toggle (1) + 8 adv rows + 2 non-Playback headings (Screenshots, Photos) = 24.
    assert_eq!(gslot, 24);
    // Page title (1) + 0 heading for first Playback group -> EndBehavior sits at child 1.
    assert_eq!(
        scroll_slot_for(SettingId::EndBehavior, Category::Playback),
        1
    );
    // Appearance: title (0), hero (1), UiSize (2); Theme jumps to top (0).
    assert_eq!(scroll_slot_for(SettingId::Theme, Category::Appearance), 0);
    assert_eq!(scroll_slot_for(SettingId::UiSize, Category::Appearance), 2);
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

    let appearance = appearance_from_preferences(&prefs, true, Some("Menlo"));
    assert_eq!(appearance.theme_id(), "daylight");
    assert_eq!(appearance.ui_size(), UiSize::XLarge);
    assert!(appearance.english());
    assert!(appearance.system_ui());
    assert!(appearance.alternate_mono());
    assert!(!appearance.timeline_curve());

    let custom = Preferences {
        ui_font: "PingFang SC".into(),
        mono_font: "JetBrains Mono".into(),
        ..Preferences::default()
    };
    let custom_a = appearance_from_preferences(&custom, false, Some("Menlo"));
    assert_eq!(custom_a.ui_font_name(), "PingFang SC");
    assert_eq!(custom_a.mono_font_name(), "JetBrains Mono");
}

#[test]
fn multi_term_search_and_ephemeral_recorder_confirm_reconciliation() {
    let mut state = sample_state();
    for (q, en) in [("字幕 粗细", false), ("subtitle width", true)] {
        assert!(search(&state, q, en).iter().any(|h| matches!(
            h.target,
            SearchTarget::Setting {
                id: SettingId::SubBorder,
                ..
            }
        )));
    }
    let mut nav = JumpState::default();
    assert!(!valid_recording_target(
        &state,
        &nav,
        "",
        false,
        "toggle_pause"
    ));
    nav.select_category(Category::Shortcuts);
    for (q, mod_only, ok) in [
        ("", false, true),
        ("play space", false, true),
        ("nonexistent", false, false),
        ("", true, false),
    ] {
        assert_eq!(
            valid_recording_target(&state, &nav, q, mod_only, "toggle_pause"),
            ok
        );
    }
    state.shortcuts.conflict = Some(ShortcutConflict {
        target_id: "toggle_pause".into(),
        conflict_key: "Space".into(),
        displaced_label: "Other".into(),
    });
    assert!(!valid_recording_target(
        &state,
        &nav,
        "",
        false,
        "toggle_pause"
    ));

    for (key, ok) in [
        ("uninstall:webdav", true),
        ("uninstall:missing", false),
        ("shortcuts-reset-all", false),
        ("clear-recent", false),
    ] {
        assert_eq!(valid_confirm_key(&state, key), ok);
    }
    state.shortcuts.modified_count = 2;
    state.general.recent_count = 3;
    state.presets.items.push(PresetEntry {
        id: "user-1".into(),
        label: "Custom".into(),
        desc: String::new(),
        active: false,
        deletable: true,
    });
    for key in ["shortcuts-reset-all", "clear-recent", "preset-del:user-1"] {
        assert!(valid_confirm_key(&state, key));
    }
    state.persisted = false;
    assert!(!valid_confirm_key(&state, "clear-recent"));
    assert!(!valid_confirm_key(&state, "prune-missing"));
}

#[test]
fn bench_after_palette_settings_and_feedback_hotspots() {
    use crate::ui::{
        feedback::pixels::flatten,
        kit::Appearance,
        palette::catalog_bench_probe,
        settings::preview::{build_preview_scene, rasterize_preview_pixels},
    };
    use std::{hint::black_box, time::Instant};

    let mut big = sample_state();
    big.shortcuts.rows = (0..10_000)
        .map(|i| {
            let mut r = make_shortcut_row(
                &format!("cmd_{i}"),
                format!("动作说明 {i}"),
                format!("Playback action item {i}"),
                format!("Ctrl+Shift+F{}", i % 12 + 1),
                i % 5 == 0,
            );
            r.keys.push("Alt+K".into());
            r
        })
        .collect();
    big.plugins.plugins = (0..10_000)
        .map(|i| PluginEntry {
            id: format!("org.plugin.{i}"),
            name: format!("Plugin Extension {i}"),
            version: "0.0.1".into(),
            enabled: true,
            summary: format!(" Offline media helper {i} "),
            status_label: None,
            is_error: false,
            can_uninstall: true,
            permissions: Vec::new(),
        })
        .collect();

    let queries = [
        "硬解",
        "Playback action item 9999",
        "Plugin Extension 9999",
        "ctrl+shift+f12",
        "definitely-missing-xyz",
    ];
    let t0 = Instant::now();
    let total_hits: usize = (0..4)
        .flat_map(|_| queries)
        .map(|q| search(black_box(&big), black_box(q), false).len())
        .sum();
    let settings_search_us = t0.elapsed().as_micros();
    assert_eq!(total_hits, 3344);

    let rows_20k: Vec<ShortcutRow> = (0..20_000)
        .map(|i| {
            let mut r = make_shortcut_row(
                &format!("cmd_{i}"),
                format!("播放动作 {i}"),
                format!("Playback shortcut {i}"),
                format!("Ctrl+Alt+{}", i % 9),
                false,
            );
            r.keys.push("Shift+P".into());
            r
        })
        .collect();
    let t1 = Instant::now();
    let matched_rows: usize = (0..10)
        .map(|_| {
            let terms = QueryTerms::parse(black_box("ctrl+alt+7"));
            rows_20k
                .iter()
                .filter(|r| shortcut_row_matches_terms(r, &terms))
                .count()
        })
        .sum();
    let shortcuts_filter_us = t1.elapsed().as_micros();
    assert_eq!(matched_rows, 22220);

    let (palette_us, palette_hits) = catalog_bench_probe(Appearance::default());
    assert_eq!(palette_hits, 708);

    let tr_raw = Instant::now();
    for _ in 0..20 {
        black_box(rasterize_preview_pixels());
    }
    let preview_raw_us = tr_raw.elapsed().as_micros();

    black_box(build_preview_scene());
    let t3 = Instant::now();
    for _ in 0..20 {
        black_box(build_preview_scene());
    }
    let preview_scene_us = t3.elapsed().as_micros();

    let mut template = vec![0u8; 3840 * 2160 * 4];
    for (i, px) in template.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        *px = [
            (i & 0xff) as u8,
            ((i >> 3) & 0xff) as u8,
            ((i >> 6) & 0xff) as u8,
            if i % 20 == 0 { (i % 255) as u8 } else { 255 },
        ];
    }
    let mut flatten_4k_us = 0u128;
    for _ in 0..3 {
        let mut buf = template.clone();
        let tf = Instant::now();
        flatten(black_box(&mut buf));
        flatten_4k_us += tf.elapsed().as_micros();
        black_box(buf[0]);
    }
    eprintln!(
        "AFTER_BENCH: settings_search_20kx20={settings_search_us}us (hits={total_hits}) | shortcuts_filter_20kx10={shortcuts_filter_us}us (hits={matched_rows}) | palette_20kx5={palette_us}us (hits={palette_hits}) | preview_raw_x20={preview_raw_us}us | preview_scene_x20={preview_scene_us}us | flatten_4k_x3={flatten_4k_us}us"
    );
}

fn apply_change(prefs: &mut Preferences, change: Change) {
    macro_rules! assign {
        ($( $variant:ident => $field:ident ),+ $(,)?) => {
            match change { $( Change::$variant(v) => prefs.$field = v, )+ }
        };
    }
    assign! {
        SeekStep => seek_step, ResumePlayback => resume_playback,
        SimultaneousPlayback => simultaneous_playback, RememberWindowSize => remember_window_size,
        AlwaysOnTopMode => always_on_top_mode, OpenWindowSize => open_window_size,
        FitWindowToVideo => fit_window_to_video, FramelessWindow => frameless_window,
        FullscreenHideMs => fullscreen_hide_ms, Theme => theme, UiSize => ui_size,
        Language => language, UiFont => ui_font, MonoFont => mono_font,
        TimelineStyle => timeline_style, TimelineVisibility => timeline_visibility,
        EndBehavior => end_behavior, HoldSpeed => hold_speed, SpeedStep => speed_step,
        SingleWindow => single_window, HardwareDecoding => hardware_decoding,
        ScreenshotFormat => screenshot_format, ScreenshotSubtitles => screenshot_subtitles,
        StartWindow => start_window, MusicModeFit => music_mode_fit, FineTools => fine_tools,
        OsdPosition => osd_position, FullscreenClock => fullscreen_clock,
        ScreenshotDir => screenshot_dir, ScreenshotClipboard => screenshot_clipboard,
        PhotoDefaultView => photo_default_view, PhotoDblclick => photo_dblclick,
        PhotoFilmstrip => photo_filmstrip, SubLang => sub_lang, SubFont => sub_font,
        SubBorder => sub_border, SubShadow => sub_shadow, SubBgOpacity => sub_bg_opacity,
        AssOverride => ass_override, AudioPitch => audio_pitch,
        AudioGain => audio_gain, DownmixNormalize => downmix_normalize, DownmixLfe => downmix_lfe,
        DownmixCenter => downmix_center, DownmixSurround => downmix_surround,
        SecondarySubPos => secondary_sub_pos,
    }
}
