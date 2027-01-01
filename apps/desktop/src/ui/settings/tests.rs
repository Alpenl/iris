use super::{
    JumpState, appearance_from_preferences,
    catalog::{
        ControlKind, SETTINGS, SearchTarget, SettingId, advanced_count, change_for_segment,
        change_for_stepper, change_for_toggle, scroll_slot_for, search, selected_index,
        stepper_value, toggle_value,
    },
    types::{
        AboutLink, AboutSnapshot, Category, GeneralSnapshot, GestureRow, PluginEntry,
        PluginsSnapshot, PresetsSnapshot, SettingsState, ShortcutRow, ShortcutsSnapshot, Subpage,
    },
};
use crate::ui::kit::UiSize;
use iris_data::config::{Change, Preferences};

fn sample_state() -> SettingsState {
    SettingsState {
        preferences: Preferences::default(),
        persisted: true,
        resolved_english: false,
        notice: None,
        alternate_mono: Some("Menlo"),
        plugin_themes: Vec::new(),
        general: GeneralSnapshot::default(),
        presets: PresetsSnapshot::default(),
        gestures: vec![GestureRow {
            content: "video".into(),
            slot: "wheel".into(),
            label_zh: "滚轮".into(),
            label_en: "Scroll wheel".into(),
            value: "volume".into(),
            options: Vec::new(),
        }],
        shortcuts: ShortcutsSnapshot {
            rows: vec![ShortcutRow {
                id: "toggle_pause".into(),
                group_zh: "播放".into(),
                group_en: "Playback".into(),
                label_zh: "播放或暂停".into(),
                label_en: "Play or pause".into(),
                keys: vec!["Space".into()],
                customized: false,
            }],
            ..ShortcutsSnapshot::default()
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
            ..PluginsSnapshot::default()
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
            ..AboutSnapshot::default()
        },
    }
}

#[test]
fn search_matches_all_7_categories_aliases_themes_subpages_and_empty() {
    let state = sample_state();

    // Hardware decoding alias "硬解"
    let hw = search(&state, "硬解", false);
    assert!(hw.iter().any(|hit| matches!(
        hit.target,
        SearchTarget::Setting {
            id: SettingId::HardwareDecoding,
            category: Category::Playback,
            advanced: true
        }
    )));

    // Tracks subtitle advanced item + breadcrumb
    let ass = search(&state, "ASS", true);
    let hit = ass
        .iter()
        .find(|hit| {
            matches!(
                hit.target,
                SearchTarget::Setting {
                    id: SettingId::AssOverride,
                    category: Category::Tracks,
                    advanced: true
                }
            )
        })
        .expect("ass_override hit");
    assert_eq!(hit.breadcrumb, "Tracks & Audio › Advanced");

    // Theme keyword & built-in names
    for q in ["主题", "theme", "冰川", "glacier", "OLED", "Warm Paper"] {
        let hits = search(&state, q, false);
        assert!(
            hits.first().is_some_and(|h| matches!(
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

    // Subpage search
    assert!(search(&state, "备份", false).iter().any(|h| matches!(
        h.target,
        SearchTarget::Subpage {
            category: Category::General,
            subpage: Subpage::Backup
        }
    )));

    // Shortcuts & Plugins & About live entries
    assert!(
        search(&state, "播放或暂停", false)
            .iter()
            .any(|h| matches!(h.target, SearchTarget::ShortcutQuery(_)))
    );
    assert!(search(&state, "WebDAV", false).iter().any(|h| matches!(
        h.target,
        SearchTarget::Subpage {
            category: Category::Plugins,
            subpage: Subpage::PluginDetail(_)
        }
    )));
    assert!(
        search(&state, "更新日志", false)
            .iter()
            .any(|h| matches!(h.target, SearchTarget::Category(Category::About)))
    );

    // Empty / unmatched
    assert!(search(&state, "   ", false).is_empty());
    assert!(search(&state, "definitely-no-such-setting-xyz", true).is_empty());

    // Gesture search targets Playback -> Advanced -> Mouse & Gestures
    assert!(
        search(&state, "滚轮", false)
            .iter()
            .any(|h| matches!(h.target, SearchTarget::Gestures))
    );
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
        }
    }
    assert_eq!(SETTINGS.len() + 1, 50);
}

#[test]
fn jump_expands_advanced_and_epoch_guards_stale_clear() {
    let mut nav = JumpState::default();
    assert_eq!(nav.category, Category::Appearance);
    assert_eq!(advanced_count(Category::Appearance), 9);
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
        Change::StartWindow(v) => prefs.start_window = v,
        Change::MusicModeFit(v) => prefs.music_mode_fit = v,
        Change::FineTools(v) => prefs.fine_tools = v,
        Change::OsdPosition(v) => prefs.osd_position = v,
        Change::FullscreenClock(v) => prefs.fullscreen_clock = v,
        Change::ScreenshotDir(v) => prefs.screenshot_dir = v,
        Change::ScreenshotClipboard(v) => prefs.screenshot_clipboard = v,
        Change::PhotoDefaultView(v) => prefs.photo_default_view = v,
        Change::PhotoDblclick(v) => prefs.photo_dblclick = v,
        Change::PhotoFilmstrip(v) => prefs.photo_filmstrip = v,
        Change::SubLang(v) => prefs.sub_lang = v,
        Change::SubFont(v) => prefs.sub_font = v,
        Change::SubBorder(v) => prefs.sub_border = v,
        Change::SubShadow(v) => prefs.sub_shadow = v,
        Change::SubBgOpacity(v) => prefs.sub_bg_opacity = v,
        Change::AssOverride(v) => prefs.ass_override = v,
        Change::AudioPitch(v) => prefs.audio_pitch = v,
        Change::AudioPassthrough(v) => prefs.audio_passthrough = v,
        Change::AudioGain(v) => prefs.audio_gain = v,
        Change::DownmixNormalize(v) => prefs.downmix_normalize = v,
        Change::DownmixLfe(v) => prefs.downmix_lfe = v,
        Change::DownmixCenter(v) => prefs.downmix_center = v,
        Change::DownmixSurround(v) => prefs.downmix_surround = v,
        Change::SecondarySubPos(v) => prefs.secondary_sub_pos = v,
    }
}
