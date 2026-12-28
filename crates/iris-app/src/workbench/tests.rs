//! Headless unit tests for [`super::WorkbenchController`], window frame & appearance
//! defaults/reset, Fail-Closed `settings.conf` protection, `initial_window_state`,
//! and shortcut recording / conflict detection / scheme switching.

use iris_core::keymap::{
    BindingSource, ConflictTarget, Keymap, KeymapScheme, SCOPE_ALL, SCOPE_AUDIO, SCOPE_DOCUMENT,
    SCOPE_IMAGE, SCOPE_VIDEO, ShortcutConflict,
};
use iris_core::locale::UiLocale;
use iris_core::settings::{
    DEFAULT_DIRECTORY_WIDTH, DEFAULT_WINDOW_SIZE, DockStyle, MAX_DIRECTORY_WIDTH,
    MIN_DIRECTORY_WIDTH, OsdAnchor, Settings, Side, SidebarRowDensity, TimelineVisibility, UiSize,
    WindowFrame,
};

use crate::test_support::TempDir;

use super::{
    BOTTOM_DRAWER_MIN_H, BOTTOM_DRAWER_TOP_CLEARANCE, InitialWindowMode, InitialWindowState,
    ShortcutRecordOutcome, SidebarLayoutMode, SidebarWidthParams, StartupWorkbench,
    WindowStateSnapshot, WorkbenchController, WorkbenchDomainChanges, compute_auto_sidebar_width,
    compute_bottom_drawer_height, compute_side_drawer_width, initial_window_state,
    max_sidebar_width, resolve_responsive_sidebar_width, resolve_sidebar_layout_mode,
    sidebar_compact_height_at, sidebar_is_narrow_at,
};

fn open_workbench(dir: &TempDir) -> WorkbenchController {
    StartupWorkbench::from_paths(dir.0.join("settings.conf"), dir.0.join("keymap.json")).workbench
}

#[test]
fn ui_size_steps_stop_at_bounds_and_noop_does_not_save() {
    let dir = TempDir::new("ui-size-steps");
    let path = dir.0.join("settings.conf");
    let mut wb = open_workbench(&dir);
    assert_eq!(wb.settings().ui_size, UiSize::Standard);
    assert!(wb.step_ui_size(-1).theme_changed);
    assert_eq!(wb.settings().ui_size, UiSize::Small);
    std::fs::write(&path, "# marker\n").unwrap();
    assert!(!wb.step_ui_size(-1).changed);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "# marker\n");
    for _ in 0..3 {
        wb.step_ui_size(1);
    }
    assert_eq!(wb.settings().ui_size, UiSize::XLarge);
    assert!(!wb.step_ui_size(1).changed);
    assert!(wb.reset_ui_size().theme_changed);
    assert_eq!(wb.settings().ui_size, UiSize::Standard);
}

#[test]
fn always_on_top_mode_persists_three_policies_and_reports_native_target() {
    let dir = TempDir::new("always-on-top-mode");
    let path = dir.0.join("settings.conf");
    let mut wb = open_workbench(&dir);

    for (mode, native_when_idle) in [
        (iris_core::settings::AlwaysOnTopMode::Never, false),
        (iris_core::settings::AlwaysOnTopMode::Always, true),
        (iris_core::settings::AlwaysOnTopMode::WhilePlaying, false),
    ] {
        let changed = wb.settings().always_on_top_mode != mode;
        let changes = wb.set_always_on_top_mode(mode);
        assert_eq!(changes.changed, changed);
        assert_eq!(
            changes.always_on_top_changed,
            changed.then_some(native_when_idle)
        );
        assert_eq!(Settings::load_from(&path).always_on_top_mode, mode);
        assert_eq!(wb.always_on_top_for_playback(false), native_when_idle);
        assert_eq!(
            wb.always_on_top_for_playback(true),
            mode != iris_core::settings::AlwaysOnTopMode::Never
        );
    }
}

#[test]
fn settings_defaults_chrome_style_appearance_reset_and_window_size() {
    let dir = TempDir::new("appearance");
    let settings_file = dir.0.join("settings.conf");
    let keymap_file = dir.0.join("keymap.json");

    let startup = StartupWorkbench::from_paths(settings_file.clone(), keymap_file);
    assert_eq!(startup.initial_window_state().size, DEFAULT_WINDOW_SIZE);
    assert!(!startup.settings().directory_open);
    assert!(startup.settings().directory_width_auto);
    assert_eq!(
        startup.settings().sidebar_row_density,
        SidebarRowDensity::Comfortable
    );
    assert_eq!(startup.settings().window_frame, WindowFrame::Standard);
    assert_eq!(startup.settings().dock_style, DockStyle::Standard);
    assert!(!startup.settings().dock_precision_controls);
    assert_eq!(startup.settings().osd_anchor, OsdAnchor::TopCenter);

    let mut wb = startup.workbench;

    // Frame / dock setters are clean persisted mutations with zero destructive side effects.
    assert_eq!(
        wb.set_dock_style(DockStyle::Standard),
        WorkbenchDomainChanges::empty()
    );
    let _ = wb.set_theme_id("nord");
    let _ = wb.set_osd_anchor(OsdAnchor::BottomCenter);
    let opened = wb.set_docked_directory_open(true).unwrap();
    assert!(opened.layout_changed);
    assert!(wb.settings().directory_open);
    assert!(wb.set_docked_directory_open(true).is_none());
    let _ = wb.set_seek_step(15.0);

    let style_changes = wb.set_dock_style(DockStyle::Floating);
    assert!(style_changes.changed && style_changes.layout_changed);
    assert!(!style_changes.theme_changed);
    assert_eq!(wb.settings().dock_style, DockStyle::Floating);
    assert_eq!(wb.settings().theme_id, "nord");
    assert_eq!(wb.settings().osd_anchor, OsdAnchor::BottomCenter);
    assert!(wb.settings().directory_open);
    assert_eq!(wb.settings().seek_step, 15.0);

    assert_eq!(
        wb.set_dock_precision_controls(false),
        WorkbenchDomainChanges::empty()
    );
    let precision_changes = wb.set_dock_precision_controls(true);
    assert!(precision_changes.changed && precision_changes.layout_changed);
    assert!(!precision_changes.theme_changed);
    assert!(wb.settings().dock_precision_controls);

    use iris_core::settings::FullscreenClock;
    assert!(
        wb.set_fullscreen_clock(FullscreenClock::Seconds)
            .layout_changed
    );
    assert!(!wb.set_fullscreen_clock(FullscreenClock::Seconds).changed);
    assert!(wb.set_timeline_curve(false).layout_changed);
    assert!(!wb.set_timeline_curve(false).layout_changed);
    let timeline_changes = wb.set_timeline_visibility(TimelineVisibility::Always);
    assert!(timeline_changes.changed && timeline_changes.layout_changed);
    assert_eq!(
        wb.settings().timeline_visibility,
        TimelineVisibility::Always
    );

    let disk_after_style = Settings::load_from(&settings_file);
    assert_eq!(disk_after_style.dock_style, DockStyle::Floating);
    assert!(disk_after_style.dock_precision_controls);
    assert!(!disk_after_style.timeline_curve);
    assert_eq!(disk_after_style.fullscreen_clock, FullscreenClock::Seconds);
    assert_eq!(
        disk_after_style.timeline_visibility,
        TimelineVisibility::Always
    );
    assert_eq!(disk_after_style.theme_id, "nord");

    // Mutate all appearance fields, then run `reset_appearance()` and verify exact defaults.
    let _ = wb.set_theme_id("plugin:rogue.theme");
    let _ = wb.set_window_frame(WindowFrame::Frameless);
    let _ = wb.set_osd_anchor(OsdAnchor::TopRight);
    let (pinned, pin_changes) = wb.toggle_always_on_top();
    assert!(pinned && pin_changes.always_on_top_changed == Some(true));
    let _ = wb.step_ui_size(1);
    let _ = wb.set_ui_font("Inter");
    let _ = wb.set_mono_font("JetBrains Mono");
    let _ = wb.set_directory_side(Side::Right);
    let _ = wb.set_sidebar_row_density(SidebarRowDensity::Compact);
    let _ = wb.set_directory_width(340.0);

    let reset_changes = wb.reset_appearance();
    assert!(reset_changes.changed);
    assert!(reset_changes.theme_changed);
    assert!(reset_changes.layout_changed);
    assert_eq!(reset_changes.always_on_top_changed, Some(false));
    assert_eq!(wb.settings().theme_id, "graphite");
    assert_eq!(wb.settings().window_frame, WindowFrame::Standard);
    assert_eq!(wb.settings().dock_style, DockStyle::Standard);
    assert_eq!(wb.settings().timeline_visibility, TimelineVisibility::Auto);
    assert!(!wb.settings().dock_precision_controls);
    assert!(wb.settings().timeline_curve);
    assert_eq!(wb.settings().fullscreen_clock, FullscreenClock::Off);
    assert_eq!(wb.settings().osd_anchor, OsdAnchor::TopCenter);
    assert!(!wb.settings().always_on_top_mode.should_pin(false));
    assert_eq!(wb.settings().ui_size, UiSize::Standard);
    assert!(wb.settings().ui_font.is_empty());
    assert!(wb.settings().mono_font.is_empty());
    // Non-appearance user preferences stay intact.
    assert_eq!(wb.settings().seek_step, 15.0);
    assert_eq!(wb.settings().directory_side, Side::Right);
    assert_eq!(
        wb.settings().sidebar_row_density,
        SidebarRowDensity::Compact
    );
    assert!(!wb.settings().directory_width_auto);
    assert_eq!(wb.settings().directory_width, 340.0);

    let disk_after_reset = Settings::load_from(&settings_file);
    assert_eq!(disk_after_reset.theme_id, "graphite");
    assert_eq!(disk_after_reset.window_frame, WindowFrame::Standard);
    assert_eq!(disk_after_reset.osd_anchor, OsdAnchor::TopCenter);
    assert!(!disk_after_reset.always_on_top_mode.should_pin(false));
    assert_eq!(disk_after_reset.ui_size, UiSize::Standard);
    assert!(disk_after_reset.ui_font.is_empty());
    assert!(disk_after_reset.mono_font.is_empty());

    // `initial_window_state().size` depends strictly on `remember_window_size` + `DEFAULT_WINDOW_SIZE`.
    let remembered = Settings {
        remember_window_size: true,
        window_width: Some(1600.0),
        window_height: Some(900.0),
        ..Settings::default()
    };
    assert_eq!(initial_window_state(&remembered).size, (1600.0, 900.0));

    let clamped = Settings {
        remember_window_size: true,
        window_width: Some(100.0),
        window_height: Some(9999.0),
        ..Settings::default()
    };
    assert_eq!(initial_window_state(&clamped).size, (480.0, 4320.0));

    let not_remembered = Settings {
        remember_window_size: false,
        window_width: Some(1600.0),
        window_height: Some(900.0),
        ..Settings::default()
    };
    assert_eq!(
        initial_window_state(&not_remembered).size,
        DEFAULT_WINDOW_SIZE
    );
}

#[test]
fn initial_window_state_and_shutdown_persistence_cover_modes_origin_and_default_centered() {
    let dir = TempDir::new("window-state");
    let settings_file = dir.0.join("settings.conf");
    let keymap_file = dir.0.join("keymap.json");

    // 1. `initial_window_state` resolves Windowed, Maximized, Fullscreen (with Fullscreen priority),
    //    clamps origin/size, drops incomplete/non-finite origins, and resets when disabled.
    let fullscreen_wins = Settings {
        remember_window_size: true,
        window_width: Some(1600.0),
        window_height: Some(900.0),
        window_x: Some(-1920.0),
        window_y: Some(120.0),
        window_maximized: true,
        window_fullscreen: true,
        ..Settings::default()
    };
    assert_eq!(
        initial_window_state(&fullscreen_wins),
        InitialWindowState {
            origin: Some((-1920.0, 120.0)),
            size: (1600.0, 900.0),
            mode: InitialWindowMode::Fullscreen,
        }
    );

    let maximized = Settings {
        remember_window_size: true,
        window_width: Some(1440.0),
        window_height: Some(860.0),
        window_x: Some(20000.0),
        window_y: Some(-20000.0),
        window_maximized: true,
        window_fullscreen: false,
        ..Settings::default()
    };
    assert_eq!(
        initial_window_state(&maximized),
        InitialWindowState {
            origin: Some((16384.0, -16384.0)),
            size: (1440.0, 860.0),
            mode: InitialWindowMode::Maximized,
        }
    );

    let incomplete_origin = Settings {
        remember_window_size: true,
        window_width: Some(f32::NAN),
        window_height: Some(900.0),
        window_x: Some(100.0),
        window_y: None,
        ..Settings::default()
    };
    assert_eq!(
        initial_window_state(&incomplete_origin),
        InitialWindowState {
            origin: None,
            size: (DEFAULT_WINDOW_SIZE.0, 900.0),
            mode: InitialWindowMode::Windowed,
        }
    );

    let default_centered = Settings {
        remember_window_size: false,
        window_width: Some(1600.0),
        window_height: Some(900.0),
        window_x: Some(240.0),
        window_y: Some(120.0),
        window_maximized: true,
        window_fullscreen: true,
        ..Settings::default()
    };
    assert_eq!(
        initial_window_state(&default_centered),
        InitialWindowState {
            origin: None,
            size: DEFAULT_WINDOW_SIZE,
            mode: InitialWindowMode::Windowed,
        }
    );

    // 2. `StartupWorkbench::initial_window_state`, `set_remember_window_size`, and
    //    `persist_shutdown_baseline` roundtrip through `settings.conf`.
    let startup = StartupWorkbench::from_paths(settings_file.clone(), keymap_file.clone());
    assert_eq!(
        startup.initial_window_state(),
        InitialWindowState {
            origin: None,
            size: DEFAULT_WINDOW_SIZE,
            mode: InitialWindowMode::Windowed,
        }
    );
    let mut wb = startup.workbench;

    // Idempotent no-op returns empty changes.
    assert_eq!(
        wb.set_remember_window_size(true),
        WorkbenchDomainChanges::empty()
    );

    // Persist normal position/size + maximized mode.
    wb.persist_shutdown_baseline(Some(WindowStateSnapshot {
        normal_origin: Some((-1400.0, 80.0)),
        normal_size: Some((1500.0, 880.0)),
        maximized: true,
        fullscreen: false,
    }));
    let reloaded = StartupWorkbench::from_paths(settings_file.clone(), keymap_file.clone());
    assert_eq!(
        reloaded.initial_window_state(),
        InitialWindowState {
            origin: Some((-1400.0, 80.0)),
            size: (1500.0, 880.0),
            mode: InitialWindowMode::Maximized,
        }
    );

    // Persist fullscreen with both flags set -> `window_maximized` is cleared, invalid tiny size is ignored.
    wb.persist_shutdown_baseline(Some(WindowStateSnapshot {
        normal_origin: Some((120.0, 60.0)),
        normal_size: Some((200.0, 150.0)),
        maximized: true,
        fullscreen: true,
    }));
    let disk_fs = Settings::load_from(&settings_file);
    assert_eq!(disk_fs.window_width, Some(1500.0));
    assert_eq!(disk_fs.window_height, Some(880.0));
    assert_eq!(disk_fs.window_x, Some(120.0));
    assert_eq!(disk_fs.window_y, Some(60.0));
    assert!(disk_fs.window_fullscreen);
    assert!(!disk_fs.window_maximized);

    // Disabling `remember_window_size` leaves stored window geometry untouched on shutdown and
    // causes next launch to start centered in windowed mode.
    let disabled_changes = wb.set_remember_window_size(false);
    assert!(disabled_changes.changed);
    wb.persist_shutdown_baseline(Some(WindowStateSnapshot {
        normal_origin: Some((500.0, 500.0)),
        normal_size: Some((1920.0, 1080.0)),
        maximized: true,
        fullscreen: false,
    }));
    let disk_disabled = Settings::load_from(&settings_file);
    assert!(!disk_disabled.remember_window_size);
    assert_eq!(disk_disabled.window_width, Some(1500.0));
    assert_eq!(disk_disabled.window_x, Some(120.0));
    assert!(disk_disabled.window_fullscreen);
    assert_eq!(
        initial_window_state(&disk_disabled),
        InitialWindowState {
            origin: None,
            size: DEFAULT_WINDOW_SIZE,
            mode: InitialWindowMode::Windowed,
        }
    );
}

#[test]
fn corrupt_settings_conf_enforces_fail_closed_write_blocking() {
    let dir = TempDir::new("fail-closed");
    let settings_file = dir.0.join("settings.conf");
    let corrupt_text = "corrupt_line_missing_equals\n";
    std::fs::write(&settings_file, corrupt_text).unwrap();

    let mut wb = open_workbench(&dir);
    assert!(wb.is_settings_write_blocked());
    assert_eq!(wb.write_blocked_configs(), vec!["settings.conf"]);

    let _ = wb.set_window_frame(WindowFrame::Frameless);
    let _ = wb.reset_appearance();
    assert_eq!(
        std::fs::read_to_string(&settings_file).unwrap(),
        corrupt_text,
        "Fail-Closed write guard must preserve original corrupt settings.conf on disk"
    );
}

fn record_primary(
    wb: &mut WorkbenchController,
    action: &str,
    chord: &str,
    is_macos: bool,
) -> ShortcutRecordOutcome {
    wb.record_normalized_shortcut(
        action,
        &super::ShortcutRecordMode::Replace(None),
        chord,
        is_macos,
        &Default::default(),
    )
}

fn add_space_conflict(wb: &mut WorkbenchController, action: &str) -> ShortcutConflict {
    pending_shortcut(wb.record_normalized_shortcut(
        action,
        &super::ShortcutRecordMode::Add,
        "space",
        false,
        &Default::default(),
    ))
}

fn pending_shortcut(result: ShortcutRecordOutcome) -> ShortcutConflict {
    let ShortcutRecordOutcome::Conflict(pending) = result else {
        panic!("expected a shortcut conflict, got {result:?}");
    };
    pending
}

#[test]
fn shortcut_recorder_enforces_reserved_chords_scope_conflicts_schemes_and_reset() {
    use super::ShortcutRecordMode;
    let dir = TempDir::new("shortcuts");
    let keymap_file = dir.0.join("keymap.json");
    let mut wb = WorkbenchController::new(Settings::default(), Keymap::load_from(&keymap_file));
    let replace_primary = ShortcutRecordMode::Replace(None);

    // 1. Escape cancels without mutating overrides; malformed chords are ignored.
    assert_eq!(
        record_primary(&mut wb, "toggle_pause", "escape", false),
        ShortcutRecordOutcome::Cancelled
    );
    assert_eq!(
        record_primary(&mut wb, "toggle_pause", "ctrl--a", false),
        ShortcutRecordOutcome::Ignored
    );

    // 2. Emergency `reset_appearance` shortcut passes through even while recorder is open.
    assert_eq!(
        record_primary(&mut wb, "toggle_pause", "secondary-alt-shift-r", true),
        ShortcutRecordOutcome::PassThroughReserved("reset_appearance")
    );

    // 3. The destination scope comes from the action, including both video and photo.
    let photo = pending_shortcut(record_primary(&mut wb, "toggle_filmstrip", "left", false));
    assert_eq!(photo.display(), "←");
    assert_eq!(photo.key(), "left");
    assert_eq!(photo.affected().len(), 1);
    assert_eq!(
        photo.affected()[0].target,
        ConflictTarget::Action("photo_prev")
    );
    let zoom = pending_shortcut(record_primary(&mut wb, "zoom_in", "left", false));
    assert_eq!(zoom.affected().len(), 2);
    assert_eq!(
        zoom.affected()[0].target,
        ConflictTarget::Action("seek_back")
    );
    assert_eq!(zoom.affected()[0].lost_scope, SCOPE_VIDEO);
    assert_eq!(zoom.affected()[0].retained_scope, SCOPE_AUDIO);
    assert_eq!(
        zoom.affected()[1].target,
        ConflictTarget::Action("photo_prev")
    );
    assert_eq!(zoom.affected()[1].lost_scope, SCOPE_IMAGE);
    let reserved = pending_shortcut(record_primary(&mut wb, "zoom_in", "secondary-i", true));
    assert_eq!(reserved.display(), "⌘I");
    assert_eq!(
        reserved.affected()[0].target,
        ConflictTarget::Reserved("toggle_info")
    );
    assert!(!reserved.can_override());
    assert_eq!(
        wb.confirm_shortcut(&reserved, &Default::default()),
        ShortcutRecordOutcome::Conflict(reserved)
    );
    assert!(!keymap_file.exists());

    // 4. Valid custom binding persists to `keymap.json` and updates formatted key hints.
    let bound = record_primary(&mut wb, "plugin:iris.guides:thirds", "alt-g", true);
    assert!(matches!(
        bound,
        ShortcutRecordOutcome::Bound {
            ref display,
            ref changes
        } if display == "⌥G" && changes.keymap_changed
    ));
    assert_eq!(
        Keymap::load_from(&keymap_file).bindings().plugin_bindings(),
        vec![("iris.guides", "thirds", "alt-g")]
    );

    // 5. Scheme switch & reset update effective keys across macOS and Windows display formats.
    assert_eq!(
        wb.keymap()
            .key_hint_string("open_url", SCOPE_ALL, true)
            .as_deref(),
        Some("⌘U")
    );
    assert_eq!(
        wb.keymap()
            .key_hint_string("open_url", SCOPE_ALL, false)
            .as_deref(),
        Some("Ctrl+U")
    );
    let scheme_changes = wb.set_keymap_scheme(KeymapScheme::MpvClassic);
    assert!(scheme_changes.unwrap().keymap_changed);
    assert_eq!(wb.keymap().scheme, KeymapScheme::MpvClassic);

    wb.reset_shortcut_binding("plugin:iris.guides:thirds");
    assert!(wb.keymap().bindings().plugin_bindings().is_empty());

    record_primary(&mut wb, "toggle_mute", "alt-m", false);
    assert!(!wb.keymap().overrides.is_empty());
    wb.reset_all_shortcuts();
    assert!(wb.keymap().overrides.is_empty());

    // 6. OS window-lifecycle chords pass through the recorder on their native OS.
    for key in ["q", "w", "m", "h"] {
        assert!(matches!(
            wb.record_shortcut_keystroke(
                "toggle_pause",
                &replace_primary,
                key,
                true,
                false,
                false,
                false,
                true,
                &Default::default()
            ),
            ShortcutRecordOutcome::PassThroughReserved(_)
        ));
    }
    assert_eq!(
        wb.record_shortcut_keystroke(
            "toggle_pause",
            &replace_primary,
            "f4",
            false,
            false,
            true,
            false,
            false,
            &Default::default()
        ),
        ShortcutRecordOutcome::PassThroughReserved("os_close_window")
    );
    // Non-native combinations remain bindable (e.g. Ctrl+W on Windows).
    assert!(matches!(
        wb.record_shortcut_keystroke(
            "toggle_favorite",
            &replace_primary,
            "w",
            false,
            true,
            false,
            false,
            false,
            &Default::default()
        ),
        ShortcutRecordOutcome::Bound { .. }
    ));

    // 7. Keymap import errors are localized strictly by WorkbenchController locale.
    let oversize = " ".repeat(256 * 1024 + 1);
    wb.set_resolved_locale(UiLocale::ZhHans);
    assert!(
        wb.import_keymap_json(&oversize)
            .unwrap_err()
            .contains("体积过大")
    );
    assert!(
        wb.import_keymap_json("{ invalid")
            .unwrap_err()
            .contains("格式无效")
    );

    wb.set_resolved_locale(UiLocale::En);
    assert!(
        wb.import_keymap_json(&oversize)
            .unwrap_err()
            .contains("too large")
    );
    assert!(
        wb.import_keymap_json("{ invalid")
            .unwrap_err()
            .contains("Invalid keymap JSON")
    );

    let blocked_file = dir.0.join("blocked-keymap.json");
    std::fs::write(&blocked_file, "{ broken").unwrap();
    let mut blocked_wb =
        WorkbenchController::new(Settings::default(), Keymap::load_from(&blocked_file));
    blocked_wb.set_resolved_locale(UiLocale::ZhHans);
    assert!(
        blocked_wb
            .export_keymap_json()
            .unwrap_err()
            .contains("保留")
    );
    assert!(
        blocked_wb
            .import_keymap_json(r#"{"scheme":"iris_default","overrides":{}}"#)
            .unwrap_err()
            .contains("写入保护")
    );
    blocked_wb.set_resolved_locale(UiLocale::En);
    assert!(
        blocked_wb
            .export_keymap_json()
            .unwrap_err()
            .contains("Keep a copy")
    );
    assert!(
        blocked_wb
            .import_keymap_json(r#"{"scheme":"iris_default","overrides":{}}"#)
            .unwrap_err()
            .contains("write-blocked")
    );

    // 8. Keymap disk-write failure returns localized error and preserves prior bindings.
    let io_fail_file = dir.0.join("io-fail-keymap.json");
    let mut io_wb = WorkbenchController::new(Settings::default(), Keymap::load_from(&io_fail_file));
    let _ = io_wb.set_keymap_scheme(KeymapScheme::Iina);
    std::fs::remove_file(&io_fail_file).unwrap();
    std::fs::create_dir_all(&io_fail_file).unwrap();
    io_wb.set_resolved_locale(UiLocale::ZhHans);
    assert!(
        io_wb
            .import_keymap_json(r#"{"scheme":"mpv_classic","overrides":{}}"#)
            .unwrap_err()
            .contains("保存快捷键配置失败")
    );
    io_wb.set_resolved_locale(UiLocale::En);
    assert!(
        io_wb
            .import_keymap_json(r#"{"scheme":"mpv_classic","overrides":{}}"#)
            .unwrap_err()
            .contains("Failed to save keymap.json")
    );
    assert_eq!(
        record_primary(&mut io_wb, "plugin:iris.guides:thirds", "alt-g", true),
        ShortcutRecordOutcome::SaveFailed
    );
    assert!(io_wb.set_keymap_scheme(KeymapScheme::MpvClassic).is_none());
    assert_eq!(io_wb.keymap().scheme, KeymapScheme::Iina);
    assert!(io_wb.keymap().overrides.is_empty());
}

#[test]
fn shortcut_confirmation_rechecks_all_space_owners_after_a_sibling_reset() {
    use super::ShortcutRecordMode::Add;
    let dir = TempDir::new("shortcut-confirm");
    let file = dir.0.join("keymap.json");
    let open = || WorkbenchController::new(Settings::default(), Keymap::load_from(&file));
    let mut a = open();
    a.import_keymap_json(
        r#"{
        "scheme":"iris_default",
        "overrides":{"photo_advance":""},
        "extra_bindings":{"toggle_pause":["alt-7"]}
    }"#,
    )
    .unwrap();
    let mut b = open();
    let before = std::fs::read(&file).unwrap();
    let first = add_space_conflict(&mut a, "open_settings");
    assert_eq!(first.affected().len(), 1);
    assert_eq!(
        first.affected()[0].target,
        ConflictTarget::Action("toggle_pause")
    );
    assert_eq!(first.affected()[0].other_keys, ["alt-7"]);
    assert_eq!(std::fs::read(&file).unwrap(), before);
    assert_eq!(a.keymap(), b.keymap());

    // The image shortcut became available while the warning was visible.
    b.reset_shortcut_binding("photo_advance").unwrap();
    a.apply_sync_snapshot(&b.export_sync_snapshot());
    let restored = std::fs::read(&file).unwrap();
    let revised = pending_shortcut(a.confirm_shortcut(&first, &Default::default()));
    assert_eq!(revised.affected().len(), 2);
    let [av, photo] = revised.affected() else {
        unreachable!()
    };
    assert_eq!(av.target, ConflictTarget::Action("toggle_pause"));
    assert_eq!(av.lost_scope, SCOPE_VIDEO | SCOPE_AUDIO | SCOPE_DOCUMENT);
    assert_eq!(photo.target, ConflictTarget::Action("photo_advance"));
    assert_eq!(photo.lost_scope, SCOPE_IMAGE);
    assert_eq!(std::fs::read(&file).unwrap(), restored);
    assert_eq!(a.keymap(), b.keymap());
    assert_eq!(
        a.record_normalized_shortcut("open_settings", &Add, "escape", false, &Default::default()),
        ShortcutRecordOutcome::Cancelled
    );
    assert_eq!(std::fs::read(&file).unwrap(), restored);

    let accepted = add_space_conflict(&mut a, "open_settings");
    assert!(matches!(
        a.confirm_shortcut(&accepted, &Default::default()),
        ShortcutRecordOutcome::Bound { .. }
    ));
    assert_eq!(
        a.confirm_shortcut(&accepted, &Default::default()),
        ShortcutRecordOutcome::Cancelled
    );
    let mut restarted = open();
    assert_eq!(
        restarted.keymap().effective_keys("open_settings"),
        ["secondary-,", "space"]
    );
    assert_eq!(restarted.keymap().effective_keys("toggle_pause"), ["alt-7"]);
    assert!(
        restarted
            .keymap()
            .effective_keys("photo_advance")
            .is_empty()
    );
    restarted.reset_shortcut_binding("open_settings").unwrap();
    assert_eq!(
        open().keymap().effective_keys("toggle_pause"),
        ["space", "alt-7"]
    );
    assert_eq!(open().keymap().effective_keys("photo_advance"), ["space"]);
}

#[test]
fn shortcut_confirmation_distinguishes_a_stored_slot_from_a_shadowed_default() {
    let mut wb = WorkbenchController::new(Settings::default(), Keymap::default());
    let before = add_space_conflict(&mut wb, "preset:cinema");
    assert_eq!(before.affected().len(), 2);
    wb.import_keymap_json(
        r#"{
        "scheme":"iris_default",
        "overrides":{"toggle_pause":"space"},
        "extra_bindings":{"photo_advance":["alt-8"]}
    }"#,
    )
    .unwrap();
    let revised = pending_shortcut(wb.confirm_shortcut(&before, &Default::default()));
    assert_eq!(revised.affected()[0].source, BindingSource::Primary);
    assert!(revised.affected()[0].removed);
    assert_eq!(revised.affected()[1].other_keys, ["alt-8"]);
    assert!(wb.keymap().bindings().preset_bindings().is_empty());
    assert!(matches!(
        wb.confirm_shortcut(&revised, &Default::default()),
        ShortcutRecordOutcome::Bound { .. }
    ));
    assert_eq!(
        wb.keymap().bindings().preset_bindings(),
        [("cinema", "space")]
    );
    assert_eq!(wb.keymap().effective_keys("photo_advance"), ["alt-8"]);

    let plugin = add_space_conflict(&mut wb, "plugin:demo:play");
    assert_eq!(plugin.affected().len(), 1);
    assert_eq!(
        plugin.affected()[0].target,
        ConflictTarget::Preset("cinema".into())
    );
    assert!(matches!(
        wb.confirm_shortcut(&plugin, &Default::default()),
        ShortcutRecordOutcome::Bound { .. }
    ));
    assert!(wb.keymap().bindings().preset_bindings().is_empty());
    assert_eq!(
        wb.keymap().bindings().plugin_bindings(),
        [("demo", "play", "space")]
    );
    let back = add_space_conflict(&mut wb, "open_settings");
    assert_eq!(
        back.affected()[0].target,
        ConflictTarget::Plugin("demo:play".into())
    );
    wb.reset_shortcut_binding("plugin:demo:play").unwrap();
    assert_eq!(
        wb.keymap().effective_keys("photo_advance"),
        ["space", "alt-8"]
    );
    assert!(wb.keymap().effective_keys("toggle_pause").is_empty());
}

#[test]
fn shortcut_confirmation_does_not_commit_a_stale_slot_or_overwrite_unreadable_disk() {
    use super::ShortcutRecordMode::Replace;
    let dir = TempDir::new("shortcut-stale");
    let file = dir.0.join("keymap.json");
    let mut wb = WorkbenchController::new(Settings::default(), Keymap::load_from(&file));
    let old = pending_shortcut(wb.record_normalized_shortcut(
        "frame_forward",
        &Replace(Some(".".into())),
        "space",
        false,
        &Default::default(),
    ));
    wb.import_keymap_json(r#"{"scheme":"iris_default","overrides":{"frame_forward":"alt-8"}}"#)
        .unwrap();
    assert_eq!(
        wb.confirm_shortcut(&old, &Default::default()),
        ShortcutRecordOutcome::Cancelled
    );
    assert_eq!(
        Keymap::load_from(&file).effective_keys("frame_forward"),
        ["alt-8"]
    );
    let latest = pending_shortcut(wb.record_normalized_shortcut(
        "frame_forward",
        &Replace(Some("alt-8".into())),
        "space",
        false,
        &Default::default(),
    ));
    std::fs::write(&file, b"{broken").unwrap();
    assert_eq!(
        wb.confirm_shortcut(&latest, &Default::default()),
        ShortcutRecordOutcome::SaveFailed
    );
    assert_eq!(wb.keymap().effective_keys("frame_forward"), ["alt-8"]);
    assert_eq!(wb.keymap().effective_keys("toggle_pause"), ["space"]);
    assert_eq!(std::fs::read(&file).unwrap(), b"{broken");
    assert!(wb.keymap().is_write_blocked());
}

#[test]
fn frame_forward_space_recorder_and_import_preserve_audio_through_reset() {
    use super::ShortcutRecordMode;
    let dir = TempDir::new("frame-forward-space");
    let file = dir.0.join("keymap.json");
    let open = || WorkbenchController::new(Settings::default(), Keymap::load_from(&file));
    let mode = ShortcutRecordMode::Replace(Some(".".into()));
    let mut wb = open();
    let result = wb.record_shortcut_keystroke(
        "frame_forward",
        &mode,
        " ",
        false,
        false,
        false,
        false,
        cfg!(target_os = "macos"),
        &Default::default(),
    );
    let pending = pending_shortcut(result);
    assert_eq!(pending.affected().len(), 1);
    assert_eq!(pending.key(), "space");
    let owner = &pending.affected()[0];
    assert_eq!(owner.target, ConflictTarget::Action("toggle_pause"));
    assert_eq!(owner.lost_scope, SCOPE_VIDEO);
    assert_eq!(owner.retained_scope, SCOPE_AUDIO | SCOPE_DOCUMENT);
    assert_eq!(owner.source, BindingSource::Scheme);
    assert!(!owner.removed);
    assert!(!file.exists());
    assert_eq!(wb.keymap().effective_key("frame_forward"), ".");
    assert!(
        matches!(wb.confirm_shortcut(&pending, &Default::default()), ShortcutRecordOutcome::Bound { changes, .. } if changes.keymap_changed)
    );

    for import in [false, true] {
        if import {
            wb.import_keymap_json(
                r#"{"scheme":"iris_default","overrides":{"frame_forward":"space"}}"#,
            )
            .unwrap();
        }
        assert_eq!(
            wb.keymap()
                .key_hint_string("toggle_pause", SCOPE_VIDEO, false),
            None
        );
        assert_eq!(
            wb.keymap()
                .key_hint_string("toggle_pause", SCOPE_AUDIO, false)
                .as_deref(),
            Some("Space")
        );
        assert_eq!(
            wb.keymap()
                .key_hint_string("photo_advance", SCOPE_IMAGE, false)
                .as_deref(),
            Some("Space")
        );
        for km in [wb.keymap(), &Keymap::load_from(&file)] {
            assert_eq!(km.effective_keys("frame_forward"), ["space"]);
            assert_eq!(
                km.effective_keys_in_scope("toggle_pause", SCOPE_AUDIO),
                ["space"]
            );
            assert_eq!(km.effective_keys("photo_advance"), ["space"]);
            assert!(!km.is_overridden("toggle_pause"));
        }
        assert!(
            wb.reset_shortcut_binding("frame_forward")
                .unwrap()
                .keymap_changed
        );
        let restarted = open();
        assert_eq!(restarted.keymap().effective_key("frame_forward"), ".");
        assert_eq!(
            restarted
                .keymap()
                .effective_keys_in_scope("toggle_pause", SCOPE_VIDEO),
            ["space"]
        );
        assert!(!restarted.keymap().has_overrides());
    }
}

#[test]
fn custom_chord_wins_when_switching_schemes_without_masking_other_media() {
    let dir = TempDir::new("switch-shortcut-scheme");
    let file = dir.0.join("keymap.json");
    let mut wb = WorkbenchController::new(Settings::default(), Keymap::load_from(&file));
    let mac = cfg!(target_os = "macos");
    assert!(matches!(
        record_primary(&mut wb, "toggle_pause", "2", mac),
        ShortcutRecordOutcome::Bound { .. }
    ));
    assert_eq!(wb.keymap().effective_key("rate_photo_2"), "2");
    wb.set_keymap_scheme(KeymapScheme::MpvClassic);
    assert!(matches!(
        record_primary(&mut wb, "photo_next", "2", mac),
        ShortcutRecordOutcome::Bound { .. }
    ));
    wb.set_keymap_scheme(KeymapScheme::IrisDefault);
    assert_eq!(
        wb.keymap()
            .key_hint_string("photo_next", SCOPE_IMAGE, mac)
            .as_deref(),
        Some("2")
    );
    assert_eq!(
        wb.keymap()
            .key_hint_string("rate_photo_2", SCOPE_IMAGE, mac),
        None
    );
    for km in [wb.keymap(), &Keymap::load_from(&file)] {
        assert_eq!(km.effective_key("photo_next"), "2");
        assert_eq!(km.effective_key("toggle_pause"), "2");
        assert_eq!(km.effective_key("rate_photo_2"), "");
        assert_eq!(
            km.effective_keys_in_scope("toggle_pause", SCOPE_VIDEO),
            ["2"]
        );
        assert_eq!(km.effective_keys_in_scope("photo_next", SCOPE_IMAGE), ["2"]);
        assert!(!km.is_overridden("rate_photo_2"));
    }
    wb.reset_shortcut_binding("photo_next");
    assert_eq!(wb.keymap().effective_key("rate_photo_2"), "2");
}

#[test]
fn preset_only_import_rebinds_sibling_when_a_saved_shortcut_target_appears_or_disappears() {
    use iris_core::backup::BackupSelection;
    use iris_core::bookmarks::LocationStore;

    let src = TempDir::new("preset-source");
    let dir = TempDir::new("preset-keys");
    let keys = r#"{"scheme":"iris_default","overrides":{"preset:desk":"space"},"extra_bindings":{"preset:podcast":["alt-8"]}}"#;
    std::fs::write(dir.0.join("keymap.json"), keys).unwrap();
    let mut sender = open_workbench(&dir);
    let mut sibling = open_workbench(&dir);
    let mut locations = LocationStore::load_from(&dir.0.join("locations.json"));
    let selection = BackupSelection {
        settings: false,
        keymap: false,
        bookmarks: false,
        presets: true,
    };

    for (presets, rebind) in [
        (r#"[{"id":"desk","name":"Desk"}]"#, true),
        (r#"[{"id":"desk","name":"Renamed"}]"#, false),
        ("[]", true),
        ("[]", false),
        (r#"[{"id":"unbound","name":"Other"}]"#, false),
        (r#"[{"id":"podcast","name":"Podcast"}]"#, true),
        ("[]", true),
    ] {
        std::fs::write(src.0.join("presets.json"), presets).unwrap();
        let backup = open_workbench(&src)
            .export_profile_bundle_json("1", selection, &[])
            .unwrap();
        let restored = sender
            .import_profile_bundle_bytes(backup.as_bytes(), selection, &mut locations)
            .unwrap();
        assert!(restored.presets_changed && !restored.settings_changed);
        let delta = sibling.apply_sync_snapshot(&sender.export_sync_snapshot());
        assert_eq!(delta.keymap_changed, rebind, "{presets}");
        assert_eq!(sibling.keymap(), sender.keymap());
        assert_eq!(
            std::fs::read_to_string(dir.0.join("keymap.json")).unwrap(),
            keys
        );
    }
}

#[test]
fn workbench_multi_binding_recording_conflict_override_and_sibling_sync() {
    use super::ShortcutRecordMode;
    let dir = TempDir::new("multibind-workbench");
    let file = dir.0.join("keymap.json");
    let mut wb1 = WorkbenchController::new(Settings::default(), Keymap::load_from(&file));
    let mut wb2 = WorkbenchController::new(Settings::default(), Keymap::load_from(&file));

    // Add `d` to `seek_forward` -> `[right, d]`, primary display stays `→`.
    let out = wb1.record_normalized_shortcut(
        "seek_forward",
        &ShortcutRecordMode::Add,
        "d",
        false,
        &Default::default(),
    );
    assert!(matches!(
        out,
        ShortcutRecordOutcome::Bound {
            ref display,
            ref changes
        } if display == "D" && changes.keymap_changed
    ));
    assert_eq!(
        wb1.keymap().effective_keys("seek_forward"),
        vec!["right", "d"]
    );
    assert_eq!(
        wb1.keymap()
            .key_hint_string("seek_forward", SCOPE_VIDEO, false)
            .as_deref(),
        Some("→")
    );

    // Sibling window sync propagates `extra_bindings` and flags `keymap_changed`.
    let snap = wb1.export_sync_snapshot();
    let sync_changes = wb2.apply_sync_snapshot(&snap);
    assert!(sync_changes.keymap_changed);
    assert_eq!(
        wb2.keymap().effective_keys("seek_forward"),
        vec!["right", "d"]
    );

    // A confirmed additional key shadows only the scheme default.
    let pending = pending_shortcut(wb1.record_normalized_shortcut(
        "seek_back",
        &ShortcutRecordMode::Add,
        "a",
        false,
        &Default::default(),
    ));
    assert_eq!(pending.affected().len(), 1);
    assert_eq!(
        pending.affected()[0].target,
        ConflictTarget::Action("cycle_audio")
    );
    assert!(matches!(
        wb1.confirm_shortcut(&pending, &Default::default()), ShortcutRecordOutcome::Bound { changes, .. }
            if changes.keymap_changed
    ));
    assert_eq!(wb1.keymap().effective_keys("seek_back"), vec!["left", "a"]);
    assert!(wb1.keymap().effective_keys("cycle_audio").is_empty());

    // Replace slot `d` on `seek_forward` with `k` -> `[right, k]`.
    assert!(matches!(
        wb1.record_normalized_shortcut(
            "seek_forward",
            &ShortcutRecordMode::Replace(Some("d".into())),
            "k",
            false,
            &Default::default()
        ),
        ShortcutRecordOutcome::Bound { .. }
    ));
    assert_eq!(
        wb1.keymap().effective_keys("seek_forward"),
        vec!["right", "k"]
    );

    // Remove primary `right` -> promotes `k` to primary.
    let rm_changes = wb1
        .remove_shortcut_binding("seek_forward", "right")
        .expect("remove primary");
    assert!(rm_changes.keymap_changed);
    assert_eq!(wb1.keymap().effective_keys("seek_forward"), vec!["k"]);
    assert_eq!(
        Keymap::load_from(&file).effective_keys("seek_forward"),
        vec!["k"]
    );
}

#[test]
fn shortcut_import_rejects_profile_bundles_without_resetting_active_bindings() {
    let dir = TempDir::new("keymap-clipboard");
    let file = dir.0.join("keymap.json");
    let mut wb = StartupWorkbench::from_paths(dir.0.join("settings.conf"), file.clone()).workbench;
    wb.set_keymap_scheme(KeymapScheme::MpvClassic);
    wb.unbind_shortcut("photo_next");
    let before = std::fs::read(&file).unwrap();
    let original = wb.keymap().clone();
    let profile = wb
        .export_profile_bundle_json(env!("CARGO_PKG_VERSION"), Default::default(), &[])
        .unwrap();
    for bad in [
        profile.as_str(),
        "{}",
        r#"{"scheme":"iina"}"#,
        r#"{"scheme":"iina","overrides":{},"other":true}"#,
    ] {
        assert!(wb.import_keymap_json(bad).is_err());
        assert_eq!(wb.keymap(), &original);
        assert_eq!(std::fs::read(&file).unwrap(), before);
        assert_eq!(Keymap::load_from(&file), original);
    }
    let json = wb.export_keymap_json().unwrap();
    assert_eq!(wb.import_keymap_json(&json).unwrap().0, 1);
}

#[test]
fn set_ui_and_mono_font_truncate_utf8_bytes_to_128_and_roundtrip_cjk() {
    let dir = TempDir::new("cjk-fonts");
    let settings_file = dir.0.join("settings.conf");
    let mut wb = open_workbench(&dir);

    // 50 CJK chars = 150 UTF-8 bytes (> 128 bytes, but <= 128 chars).
    let long_ui = format!("  {}\n\t  ", "思源黑体".repeat(13)); // 52 CJK chars = 156 bytes
    let long_mono = "更纱黑体等宽".repeat(10); // 60 CJK chars = 180 bytes
    let _ = wb.set_ui_font(&long_ui);
    let _ = wb.set_mono_font(&long_mono);

    let ui_saved = wb.settings().ui_font.clone();
    let mono_saved = wb.settings().mono_font.clone();
    assert!(!ui_saved.is_empty() && ui_saved.len() <= 128);
    assert!(!mono_saved.is_empty() && mono_saved.len() <= 128);
    // 42 CJK chars * 3 bytes = 126 bytes <= 128 < 43 * 3 = 129 bytes.
    assert_eq!(ui_saved.chars().count(), 42);
    assert_eq!(ui_saved.len(), 126);
    assert_eq!(mono_saved.chars().count(), 42);
    assert_eq!(mono_saved.len(), 126);

    // Must survive save/load round-trip through settings.conf instead of being dropped.
    let reloaded = Settings::load_from(&settings_file);
    assert_eq!(reloaded.ui_font, ui_saved);
    assert_eq!(reloaded.mono_font, mono_saved);

    // Trailing space exposed by byte-boundary truncation is trimmed so in-memory == reloaded.
    let spaced = format!("{} 中", "A".repeat(125)); // 125 + 1 + 3 = 129 bytes -> trims trailing space
    let _ = wb.set_ui_font(&spaced);
    assert_eq!(wb.settings().ui_font, "A".repeat(125));
    assert_eq!(Settings::load_from(&settings_file).ui_font, "A".repeat(125));
}

#[test]
fn responsive_sidebar_width_solver_covers_breakpoints_scales_density_and_fit_to_video() {
    // 1. `max_sidebar_width` docked vs floating & invalid/non-positive fallback.
    assert_eq!(max_sidebar_width(0.0, false), MAX_DIRECTORY_WIDTH);
    assert_eq!(max_sidebar_width(-100.0, true), MAX_DIRECTORY_WIDTH);
    assert_eq!(max_sidebar_width(f32::NAN, false), MAX_DIRECTORY_WIDTH);
    assert_eq!(max_sidebar_width(f32::INFINITY, true), MAX_DIRECTORY_WIDTH);
    assert_eq!(max_sidebar_width(400.0, false), 180.0);
    assert_eq!(max_sidebar_width(480.0, false), 180.0);
    assert!((max_sidebar_width(800.0, false) - 264.0).abs() < 0.01);
    // At the dock threshold the cap meets the 272 auto floor.
    assert!((max_sidebar_width(824.0, false) - 271.92).abs() < 0.01);
    assert!((max_sidebar_width(1280.0, false) - 422.4).abs() < 0.01);
    assert!((max_sidebar_width(1440.0, false) - 475.2).abs() < 0.01);
    assert_eq!(max_sidebar_width(800.0, true), 736.0);
    assert_eq!(max_sidebar_width(200.0, true), 180.0);

    // 1b. Windows narrower than 824 float the sidebar over the video.
    assert!(resolve_sidebar_layout_mode(760.0, 600.0, false).is_floating());
    assert!(resolve_sidebar_layout_mode(823.9, 600.0, false).is_floating());
    assert!(!resolve_sidebar_layout_mode(824.0, 600.0, false).is_floating());
    assert!(!resolve_sidebar_layout_mode(1280.0, 800.0, false).is_floating());
    assert!(!resolve_sidebar_layout_mode(0.0, 0.0, false).is_floating());
    assert!(!resolve_sidebar_layout_mode(f32::NAN, f32::NAN, false).is_floating());

    // 2. At 1× both densities share a floor, but the compact cap is lower.
    for (width, compact, comfortable) in [
        (800.0, 272.0, 272.0),
        (1024.0, 272.0, 272.0),
        (1280.0, 301.0, 301.0),
        (1440.0, 338.0, 338.0),
        (1920.0, 360.0, 384.0),
        (3840.0, 360.0, 384.0),
    ] {
        assert_eq!(
            compute_auto_sidebar_width(width, 1.0, SidebarRowDensity::Compact),
            compact,
            "compact auto width at {width}"
        );
        assert_eq!(
            compute_auto_sidebar_width(width, 1.0, SidebarRowDensity::Comfortable),
            comfortable,
            "comfortable auto width at {width}"
        );
    }

    // 3. Scaling moves both bounds. Invalid inputs use the default viewport and scale.
    for (width, scale, density, expected) in [
        (1280.0, 1.25, SidebarRowDensity::Compact, 340.0),
        (1920.0, 1.25, SidebarRowDensity::Compact, 450.0),
        (3840.0, 1.25, SidebarRowDensity::Compact, 450.0),
        (3840.0, 1.25, SidebarRowDensity::Comfortable, 480.0),
        (3840.0, 0.85, SidebarRowDensity::Comfortable, 380.0),
        (f32::NAN, f32::NAN, SidebarRowDensity::Comfortable, 301.0),
    ] {
        assert_eq!(
            compute_auto_sidebar_width(width, scale, density),
            expected,
            "{density:?} width={width} scale={scale}"
        );
    }

    // 4. `resolve_responsive_sidebar_width` precedence & viewport safety clamp.
    let base = SidebarWidthParams {
        custom_width: 420.0,
        auto_width: true,
        density: SidebarRowDensity::Comfortable,
        ui_scale: 1.0,
        ref_width: 1920.0,
        viewport_w: 1920.0,
        floating: false,
    };
    // Priority 1: auto width.
    assert_eq!(resolve_responsive_sidebar_width(base), 384.0);
    // Priority 2: manual custom width applies when auto_width == false, capped on narrow docked viewport.
    assert_eq!(
        resolve_responsive_sidebar_width(SidebarWidthParams {
            auto_width: false,
            viewport_w: 1920.0,
            ..base
        }),
        420.0
    );
    assert_eq!(
        resolve_responsive_sidebar_width(SidebarWidthParams {
            auto_width: false,
            viewport_w: 800.0,
            floating: false,
            ..base
        }),
        max_sidebar_width(800.0, false)
    );
    // Floating (fullscreen or narrow-window) sidebar keeps wider cap (`viewport_w - 64`).
    assert_eq!(
        resolve_responsive_sidebar_width(SidebarWidthParams {
            auto_width: false,
            viewport_w: 800.0,
            floating: true,
            ..base
        }),
        420.0
    );

    // 5. Fit-to-Video anti-loop: passing stable work-area `ref_width = work_w * 0.85` with
    //    `viewport_w = 0.0` (chrome insets query) stays invariant across window resizes.
    let fit_inset_w = resolve_responsive_sidebar_width(SidebarWidthParams {
        custom_width: DEFAULT_DIRECTORY_WIDTH,
        auto_width: true,
        density: SidebarRowDensity::Comfortable,
        ui_scale: 1.0,
        ref_width: 1920.0 * 0.85,
        viewport_w: 0.0,
        floating: false,
    });
    assert_eq!(fit_inset_w, 384.0);
}

#[test]
fn sidebar_density_and_width_auto_mutations_persist_and_reset_cleanly() {
    let dir = TempDir::new("sidebar-prefs");
    let settings_file = dir.0.join("settings.conf");
    let mut wb = open_workbench(&dir);

    // Defaults: 2x Comfortable rows + Auto responsive width.
    assert_eq!(
        wb.settings().sidebar_row_density,
        SidebarRowDensity::Comfortable
    );
    assert!(wb.settings().directory_width_auto);

    // Idempotent density set returns empty changes.
    assert_eq!(
        wb.set_sidebar_row_density(SidebarRowDensity::Comfortable),
        WorkbenchDomainChanges::empty()
    );

    let (next_density, toggle_changes) = wb.toggle_sidebar_row_density();
    assert_eq!(next_density, SidebarRowDensity::Compact);
    assert!(toggle_changes.changed && toggle_changes.layout_changed);
    assert_eq!(
        Settings::load_from(&settings_file).sidebar_row_density,
        SidebarRowDensity::Compact
    );

    // The settings control edits the default. Per-panel resizing belongs to the UI deck.
    let changes = wb.set_directory_width(264.);
    assert!(changes.changed && changes.layout_changed);
    let reloaded = Settings::load_from(&settings_file);
    assert!(!reloaded.directory_width_auto);
    assert!((reloaded.directory_width - 264.0).abs() < 1.0);

    // `reset_directory_width_auto` re-enables responsive auto width and persists.
    let auto_changes = wb.reset_directory_width_auto();
    assert!(auto_changes.changed && auto_changes.layout_changed);
    assert!(wb.settings().directory_width_auto);

    // `windowed_edge_hover_sidebar` defaults to false, is idempotent, persists, and syncs across windows.
    assert!(!wb.settings().windowed_edge_hover_sidebar);
    assert_eq!(
        wb.set_windowed_edge_hover_sidebar(false),
        WorkbenchDomainChanges::empty()
    );
    let edge_on = wb.set_windowed_edge_hover_sidebar(true);
    assert!(edge_on.changed && edge_on.layout_changed);
    assert!(wb.settings().windowed_edge_hover_sidebar);
    assert!(Settings::load_from(&settings_file).windowed_edge_hover_sidebar);

    let mut sibling =
        StartupWorkbench::from_paths(settings_file.clone(), dir.0.join("k2.json")).workbench;
    let _ = sibling.set_windowed_edge_hover_sidebar(false);
    let sync = sibling.apply_sync_snapshot(&wb.export_sync_snapshot());
    assert!(sync.changed && sync.layout_changed);
    assert!(sibling.settings().windowed_edge_hover_sidebar);
    assert!(Settings::load_from(&settings_file).directory_width_auto);
    assert_eq!(
        wb.reset_directory_width_auto(),
        WorkbenchDomainChanges::empty()
    );

    // `step_directory_width_from` steps from live auto width and switches to manual.
    let step_changes = wb.step_directory_width_from(256.0, -20.0);
    assert!(step_changes.changed && step_changes.layout_changed);
    assert!(!wb.settings().directory_width_auto);
    assert_eq!(wb.settings().directory_width, 236.0);
    assert!(!Settings::load_from(&settings_file).directory_width_auto);

    // `set_directory_width` clamps to MIN_DIRECTORY_WIDTH..=MAX_DIRECTORY_WIDTH.
    let _ = wb.set_directory_width(100.0);
    assert_eq!(wb.settings().directory_width, MIN_DIRECTORY_WIDTH);
    assert!(!wb.settings().directory_width_auto);

    // `reset_directory_width` restores default width AND re-enables auto width.
    let _ = wb.reset_directory_width();
    assert_eq!(wb.settings().directory_width, DEFAULT_DIRECTORY_WIDTH);
    assert!(wb.settings().directory_width_auto);
}

#[test]
fn secondary_edits_keep_the_personal_pin_in_backups_and_across_restart() {
    use iris_core::backup::{BackupSelection, inspect_backup_bundle};
    use iris_core::locale::AppLocale;
    use iris_core::preset::PresetLayout;
    use iris_core::settings::AlwaysOnTopMode::{Always, Never};

    for preset in ["default", "cinema"] {
        let dir = TempDir::new("secondary-locale");
        let path = dir.0.join("settings.conf");
        let open = || open_workbench(&dir);
        let mut a = open();
        a.set_always_on_top(true).unwrap();
        if preset != "default" {
            let target = a.presets().get(preset).cloned().unwrap();
            a.switch_to_resolved_preset(preset, Some(&target), PresetLayout::default());
        }
        let mut expected = a.baseline_settings().clone();
        let mut b = a.clone_for_secondary_window().workbench;
        assert_eq!(b.settings().always_on_top_mode, Never);
        assert!(b.set_locale(AppLocale::En).unwrap().locale_changed);
        expected.locale = AppLocale::En;
        assert!(
            a.apply_sync_snapshot(&b.export_sync_snapshot())
                .locale_changed
        );
        assert_eq!(a.settings().always_on_top_mode, Always);
        assert_eq!(b.settings().always_on_top_mode, Never);
        for window in [&a, &b] {
            assert_eq!(window.baseline_settings(), &expected);
            let json = window
                .export_profile_bundle_json("0.0.1", BackupSelection::default(), &[])
                .unwrap();
            let backup = inspect_backup_bundle(json.as_bytes()).unwrap();
            assert_eq!(backup.settings.as_ref(), Some(&expected));
        }
        assert_eq!(Settings::load_from(&path), expected);
        let restarted = open();
        assert_eq!(restarted.baseline_settings(), &expected);
        assert_eq!(restarted.settings().always_on_top_mode, Always);
        assert_eq!(restarted.settings().active_preset, preset);
        if preset == "cinema" {
            assert_eq!(restarted.settings().theme_id, "oled");
            assert_eq!(restarted.baseline_settings().theme_id, "graphite");
        }
    }
}

#[test]
fn secondary_edits_retry_only_the_remembered_pair_and_preserve_unknown_keys() {
    use iris_core::preset::PresetLayout;

    let dir = TempDir::new("secondary-retry");
    let path = dir.0.join("settings.conf");
    let mut a = open_workbench(&dir);
    a.set_always_on_top(true).unwrap();
    let study = a.presets().get("study").cloned().unwrap();
    a.switch_to_resolved_preset("study", Some(&study), PresetLayout::default());
    let mut expected = a.baseline_settings().clone();
    let mut b = a.clone_for_secondary_window().workbench;
    let edit = b.commit_settings_edit(super::PersistMode::Deferred, |s| {
        s.volume = Some(53.0);
        s.muted = true;
    });
    assert!(edit.deferred_save);
    expected.volume = Some(53.0);
    expected.muted = true;
    assert_ne!(b.settings().seek_step, expected.seek_step);
    assert_eq!(b.baseline_settings(), &expected);
    assert_eq!(
        b.clone_for_secondary_window().workbench.baseline_settings(),
        &expected
    );
    assert_ne!(Settings::load_from(&path).volume, expected.volume);

    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
    b.flush_deferred_save();
    assert!(b.settings_save_pending());
    a.apply_sync_snapshot(&b.export_sync_snapshot());
    std::fs::remove_dir(&path).unwrap();
    std::fs::write(&path, "future_key = untouched\n").unwrap();
    assert!(a.retry_settings_save());
    assert_eq!(Settings::load_from(&path), expected);
    assert!(
        std::fs::read_to_string(&path)
            .unwrap()
            .contains("future_key = untouched")
    );
    b.apply_sync_snapshot(&a.export_sync_snapshot());
    assert!(!b.settings_save_pending());
    assert!(b.set_seek_step(7.0).changed);
    expected.seek_step = 7.0;
    assert_eq!(b.baseline_settings(), &expected);
    b.switch_to_resolved_preset("default", None, PresetLayout::default());
    expected.active_preset = "default".into();
    assert_eq!(Settings::load_from(&path), expected);
}

#[test]
fn unsynced_windows_merge_edits_across_deferred_save_retry_sync_and_exit() {
    let dir = TempDir::new("settings-late-writer");
    let path = dir.0.join("settings.conf");
    std::fs::write(&path, "future_key = retained\nvolume = 34\n").unwrap();
    let open = || open_workbench(&dir);
    let mut a = open();
    let mut b = a.clone_for_secondary_window().workbench;
    let mut peer = a.clone_for_secondary_window().workbench;
    b.commit_settings_edit(super::PersistMode::Deferred, |s| s.volume = Some(72.));
    a.set_privacy_mode(true);
    a.set_telemetry_enabled(false);
    a.set_seek_step(7.);
    let mut expected = a.baseline_settings().clone();
    expected.volume = Some(72.);
    assert!(b.flush_deferred_save());
    assert_eq!(Settings::load_from(&path), expected);
    b.set_plugin_enabled_preference("local", false);
    a.set_plugin_enabled_preference("sibling", false);
    expected.disabled_plugins = vec!["local".into(), "sibling".into()];
    assert_eq!(Settings::load_from(&path), expected);

    // The retry runs in another window and must use the original edit's baseline.
    let parked = dir.0.join("parked");
    std::fs::rename(&path, &parked).unwrap();
    std::fs::create_dir(&path).unwrap();
    b.set_ui_size(UiSize::Large);
    assert!(b.settings_save_pending());
    peer.apply_sync_snapshot(&b.export_sync_snapshot());
    std::fs::remove_dir(&path).unwrap();
    std::fs::rename(&parked, &path).unwrap();
    a.set_telemetry_errors(false);
    assert!(peer.retry_settings_save());
    expected.ui_size = UiSize::Large;
    expected.telemetry_errors = false;
    assert_eq!(Settings::load_from(&path), expected);

    b.apply_sync_snapshot(&peer.export_sync_snapshot());
    assert!(!b.settings_save_pending());
    a.set_seek_step(8.);
    b.persist_shutdown_baseline(Some(WindowStateSnapshot {
        normal_size: Some((900., 600.)),
        ..Default::default()
    }));
    expected.seek_step = 8.;
    expected.window_width = Some(900.);
    expected.window_height = Some(600.);
    assert_eq!(open().settings(), &expected);
    assert!(
        std::fs::read_to_string(path)
            .unwrap()
            .contains("future_key = retained\n")
    );
}

#[test]
fn failed_portable_settings_reload_keeps_policy_and_fences_siblings() {
    use iris_core::portable_import::PortableProfileFile;
    use iris_core::settings::AutoUpdateMode;

    let dir = TempDir::new("portable-settings-reload");
    let path = dir.0.join("settings.conf");
    let mut a = open_workbench(&dir);
    a.set_auto_update_mode(AutoUpdateMode::Off).unwrap();
    a.set_privacy_mode(true);
    let mut b = a.clone_for_secondary_window().workbench;
    let before = a.baseline_settings().clone();
    let corrupt = "corrupt line without equals\n";
    std::fs::write(&path, corrupt).unwrap();
    let (changes, settings_changed, _) =
        a.reload_imported_files(&dir.0, &[PortableProfileFile::Settings]);
    assert!(changes.changed && !settings_changed);
    b.apply_sync_snapshot(&a.export_sync_snapshot());
    for window in [&a, &b] {
        assert!(window.is_settings_write_blocked());
        assert_eq!(window.settings().auto_update, AutoUpdateMode::Off);
        assert!(window.settings().privacy_mode);
        assert_eq!(window.baseline_settings(), &before);
    }
    b.set_privacy_mode(false);
    assert_eq!(std::fs::read_to_string(path).unwrap(), corrupt);
}

#[test]
fn secondary_edits_release_only_changed_preset_fields_and_selected_plugin_ids() {
    use iris_core::preset::{PluginPatch, PresetLayout};

    let dir = TempDir::new("secondary-ownership");
    let path = dir.0.join("settings.conf");
    let mut a = open_workbench(&dir);
    let mut b = a.clone_for_secondary_window().workbench;
    a.set_docked_directory_open(true).unwrap();
    b.apply_sync_snapshot(&a.export_sync_snapshot());
    assert!(!b.settings().directory_open);
    let mut cinema = b.presets().get("cinema").cloned().unwrap();
    cinema.plugins = Some(PluginPatch {
        disable_plugins: vec!["vendor.temporary".into()],
        ..PluginPatch::default()
    });
    b.switch_to_resolved_preset("cinema", Some(&cinema), PresetLayout::default());
    b.set_window_layout(WindowFrame::Standard, DockStyle::Floating);
    assert!(b.is_preset_modified());
    b.set_plugin_enabled_preference("vendor.selected", false);
    assert_eq!(b.settings().dock_style, DockStyle::Floating);
    assert_eq!(b.baseline_settings().dock_style, DockStyle::Standard);
    assert_eq!(b.baseline_settings().disabled_plugins, ["vendor.selected"]);
    assert_eq!(b.baseline_settings().active_preset, "cinema");
    assert_eq!(&Settings::load_from(&path), b.baseline_settings());

    b.finish_appearance_reset(None, &["vendor.theme".into()]);
    assert!(!b.settings().directory_open);
    assert!(b.baseline_settings().directory_open);
    assert_eq!(b.baseline_settings().active_preset, "default");
    assert_eq!(
        b.baseline_settings().disabled_plugins,
        ["vendor.selected", "vendor.theme"]
    );
    assert_eq!(&Settings::load_from(&path), b.baseline_settings());
}

#[test]
fn preset_revert_restores_the_local_directory_and_pin() {
    use iris_core::preset::PresetLayout;
    use iris_core::settings::AlwaysOnTopMode::{Always, Never};

    let dir = TempDir::new("local-preset-revert");
    let path = dir.0.join("settings.conf");
    let mut a = open_workbench(&dir);
    a.set_always_on_top(true).unwrap();
    let mut b = a.clone_for_secondary_window().workbench;
    a.set_docked_directory_open(true).unwrap();
    b.apply_sync_snapshot(&a.export_sync_snapshot());
    let mut expected = a.baseline_settings().clone();
    assert!(!b.settings().directory_open);
    assert_eq!(b.settings().always_on_top_mode, Never);

    let compact = b.presets().get("compact").cloned().unwrap();
    b.switch_to_resolved_preset("compact", Some(&compact), PresetLayout::default());
    assert_eq!(b.settings().always_on_top_mode, Always);
    a.apply_sync_snapshot(&b.export_sync_snapshot());
    a.set_seek_step(7.0);
    b.apply_sync_snapshot(&a.export_sync_snapshot());
    let revert = b.switch_to_resolved_preset("default", None, PresetLayout::default());
    assert_eq!(revert.changes.always_on_top_changed, Some(false));
    assert_eq!(b.settings().always_on_top_mode, Never);
    assert!(!b.settings().directory_open);
    a.apply_sync_snapshot(&b.export_sync_snapshot());
    assert_eq!(a.settings().always_on_top_mode, Always);
    assert!(a.settings().directory_open);
    expected.seek_step = 7.0;
    assert_eq!(b.baseline_settings(), &expected);
    assert_eq!(Settings::load_from(&path), expected);
}

#[test]
fn sibling_reverting_compact_does_not_make_its_size_a_personal_preference() {
    use iris_core::backup::{BackupSelection, inspect_backup_bundle};
    use iris_core::preset::PresetLayout;

    for (actual, expected) in [
        ((640.0, 360.0), (1280.0, 720.0)),
        ((960.0, 540.0), (960.0, 540.0)),
    ] {
        let dir = TempDir::new("compact-peer-exit");
        let path = dir.0.join("settings.conf");
        let open = || StartupWorkbench::from_paths(path.clone(), dir.0.join("keymap.json"));
        Settings {
            window_width: Some(1280.0),
            window_height: Some(720.0),
            ..Settings::default()
        }
        .save_to(&path)
        .unwrap();
        let mut a = open().workbench;
        let mut b = a.clone_for_secondary_window().workbench;
        let compact = a.presets().get("compact").cloned().unwrap();
        let layout = PresetLayout {
            window_size: Some((1280.0, 720.0)),
            ..PresetLayout::default()
        };
        a.switch_to_resolved_preset("compact", Some(&compact), layout);
        b.apply_sync_snapshot(&a.export_sync_snapshot());
        assert!(a.preset_owns_window_size());
        assert!(!b.preset_owns_window_size());
        b.switch_to_resolved_preset("default", None, PresetLayout::default());
        a.apply_sync_snapshot(&b.export_sync_snapshot());
        b.set_seek_step(7.0);
        a.apply_sync_snapshot(&b.export_sync_snapshot());
        assert_eq!(a.settings().active_preset, "default");
        assert!(!a.is_preset_modified());
        assert!(!a.preset_owns_window_size());
        assert_eq!(
            a.settings().window_width.zip(a.settings().window_height),
            Some((640.0, 360.0))
        );

        let mut c = a.clone_for_secondary_window().workbench;
        assert!(!c.preset_owns_window_size());
        c.persist_shutdown_baseline(Some(WindowStateSnapshot {
            normal_size: Some((640.0, 360.0)),
            ..WindowStateSnapshot::default()
        }));
        assert_eq!(c.baseline_settings(), b.baseline_settings());
        a.apply_sync_snapshot(&c.export_sync_snapshot());
        a.persist_shutdown_baseline(Some(WindowStateSnapshot {
            normal_size: Some(actual),
            ..WindowStateSnapshot::default()
        }));
        let baseline = a.baseline_settings();
        assert_eq!(
            baseline.window_width.zip(baseline.window_height),
            Some(expected)
        );
        assert_eq!(baseline.active_preset, "default");
        assert_eq!(baseline.seek_step, 7.0);
        let json = a
            .export_profile_bundle_json("0.0.1", BackupSelection::default(), &[])
            .unwrap();
        assert_eq!(
            inspect_backup_bundle(json.as_bytes())
                .unwrap()
                .settings
                .as_ref(),
            Some(baseline)
        );
        assert_eq!(&Settings::load_from(&path), baseline);
        assert_eq!(open().initial_window_state().size, expected);
    }
}

#[test]
fn peer_edit_keeps_local_preset_modification_until_reapplied() {
    use iris_core::preset::PresetLayout;

    let dir = TempDir::new("local-modified");
    let mut a = open_workbench(&dir);
    let mut b = a.clone_for_secondary_window().workbench;
    let compact = a.presets().get("compact").cloned().unwrap();
    a.switch_to_resolved_preset("compact", Some(&compact), PresetLayout::default());
    b.apply_sync_snapshot(&a.export_sync_snapshot());
    a.set_always_on_top(false).unwrap();
    assert!(a.is_preset_modified());
    b.apply_sync_snapshot(&a.export_sync_snapshot());
    assert!(!b.is_preset_modified());
    b.set_seek_step(7.0);
    a.apply_sync_snapshot(&b.export_sync_snapshot());
    assert!(!a.settings().always_on_top_mode.should_pin(false));
    assert!(a.is_preset_modified());
    assert!(
        !a.clone_for_secondary_window()
            .workbench
            .is_preset_modified()
    );
    a.switch_to_resolved_preset("compact", Some(&compact), PresetLayout::default());
    assert!(a.settings().always_on_top_mode.should_pin(false));
    assert_eq!(a.settings().seek_step, 7.0);
    assert!(!a.is_preset_modified());
}

#[test]
fn a_peer_preset_switch_cancels_the_previous_startup_request() {
    let dir = TempDir::new("deferred-preset");
    let path = dir.0.join("settings.conf");
    std::fs::write(&path, "active_preset = plugin:vendor.pending\n").unwrap();
    let mut local = open_workbench(&dir);
    let mut peer = local.clone_for_secondary_window().workbench;
    peer.set_seek_step(6.);
    local.apply_sync_snapshot(&peer.export_sync_snapshot());
    assert_eq!(
        local.pending_startup_preset(),
        Some("plugin:vendor.pending")
    );

    let study = peer.presets().get("study").unwrap().clone();
    peer.switch_to_resolved_preset("study", Some(&study), Default::default());
    local.apply_sync_snapshot(&peer.export_sync_snapshot());
    assert_eq!(local.pending_startup_preset(), None);
    assert_eq!(local.settings().active_preset, "study");
    assert_eq!(Settings::load_from(&path).active_preset, "study");
}

#[test]
fn pending_source_follows_the_active_custom_preset_until_replaced() {
    use iris_core::preset::PresetCaptureScope;

    let dir = TempDir::new("deferred-source");
    let path = dir.0.join("settings.conf");
    std::fs::write(&path, "active_preset = desk\n").unwrap();
    std::fs::write(
        dir.0.join("presets.json"),
        r#"[{"id":"desk","name":"Desk",
        "open_source":["vendor.pending","feed"],"layout":{"window_size":[680,420]}}]"#,
    )
    .unwrap();
    let mut reset = StartupWorkbench::from_paths(path, dir.0.join("keymap.json"));
    assert_eq!(reset.initial_window_state().size, (680., 420.));
    let mut local = open_workbench(&dir);
    let mut peer = open_workbench(&dir);
    let pending = Some(("vendor.pending".to_owned(), "feed".to_owned()));
    local.rename_custom_preset("desk", "Reading", "").unwrap();
    peer.apply_sync_snapshot(&local.export_sync_snapshot());
    assert_eq!(local.pending_startup_open_source, pending);
    assert_eq!(peer.pending_startup_open_source, pending);

    let scope = PresetCaptureScope {
        layout: true,
        window_size: false,
        playback: false,
        plugins: false,
    };
    local
        .update_custom_preset("desk", scope, &Default::default())
        .unwrap()
        .unwrap();
    peer.apply_sync_snapshot(&local.export_sync_snapshot());
    assert!(local.pending_startup_open_source.is_none());
    assert!(peer.pending_startup_open_source.is_none());

    // A different source restored from the previous workspace is independent of this edit.
    local.pending_startup_open_source = pending.clone();
    local
        .update_custom_preset("desk", scope, &Default::default())
        .unwrap()
        .unwrap();
    assert_eq!(local.pending_startup_open_source, pending);

    reset.workbench.reset_appearance();
    assert_eq!(reset.initial_window_state().size, DEFAULT_WINDOW_SIZE);
    assert!(reset.workbench.pending_startup_open_source.is_none());
}

#[test]
fn peer_preset_switch_cannot_reclaim_a_previous_window_size() {
    use iris_core::preset::PresetLayout;

    let original = (1280., 720.);
    let compact_size = (640., 360.);
    let resized = (960., 540.);
    let layout = |size| PresetLayout {
        window_size: Some(size),
        ..PresetLayout::default()
    };
    for via_default in [true, false] {
        let setup = || {
            let dir = TempDir::new("peer-study");
            let path = dir.0.join("settings.conf");
            Settings {
                window_width: Some(original.0),
                window_height: Some(original.1),
                ..Settings::default()
            }
            .save_to(&path)
            .unwrap();
            let mut a = open_workbench(&dir);
            let mut b = a.clone_for_secondary_window().workbench;
            let compact = a.presets().get("compact").cloned().unwrap();
            let study = b.presets().get("study").cloned().unwrap();
            a.switch_to_resolved_preset("compact", Some(&compact), layout(original));
            b.apply_sync_snapshot(&a.export_sync_snapshot());
            if via_default {
                b.switch_to_resolved_preset("default", None, PresetLayout::default());
                a.apply_sync_snapshot(&b.export_sync_snapshot());
            }
            b.switch_to_resolved_preset("study", Some(&study), PresetLayout::default());
            a.apply_sync_snapshot(&b.export_sync_snapshot());
            assert!(!a.preset_owns_window_size());
            assert!(!a.is_preset_modified());
            (dir, a)
        };
        // A closing window must exclude the old temporary size but accept a real resize.
        for (actual, expected) in [(compact_size, original), (resized, resized)] {
            let (dir, mut a) = setup();
            a.persist_shutdown_baseline(Some(WindowStateSnapshot {
                normal_size: Some(actual),
                ..WindowStateSnapshot::default()
            }));
            let disk = Settings::load_from(&dir.0.join("settings.conf"));
            assert_eq!(disk.window_width.zip(disk.window_height), Some(expected));
        }
        let (_dir, mut a) = setup();
        let next = a.switch_to_resolved_preset("default", None, layout(resized));
        assert_eq!(next.changes.window_resize, None);
        assert_eq!(
            a.settings().window_width.zip(a.settings().window_height),
            Some(resized)
        );
    }
}

#[test]
fn local_resize_after_a_peer_revert_survives_the_next_preset_switch() {
    use iris_core::preset::PresetLayout;

    let dir = TempDir::new("compact-peer-resize");
    let mut a = open_workbench(&dir);
    let mut b = a.clone_for_secondary_window().workbench;
    let compact = a.presets().get("compact").cloned().unwrap();
    let layout = |size| PresetLayout {
        window_size: Some(size),
        ..PresetLayout::default()
    };
    a.switch_to_resolved_preset("compact", Some(&compact), layout((1280.0, 720.0)));
    b.apply_sync_snapshot(&a.export_sync_snapshot());
    b.switch_to_resolved_preset("default", None, PresetLayout::default());
    a.apply_sync_snapshot(&b.export_sync_snapshot());
    let study = a.presets().get("study").cloned().unwrap();
    let resized = (960.0, 540.0);
    let next = a.switch_to_resolved_preset("study", Some(&study), layout(resized));
    assert_eq!(next.changes.window_resize, None);
    assert_eq!(
        a.settings().window_width.zip(a.settings().window_height),
        Some(resized)
    );
    assert_eq!(a.baseline_settings().window_width, None);
    assert!(!a.preset_owns_window_size());
}

#[test]
fn secondary_edits_do_not_inherit_the_donors_pre_preset_layout_or_source() {
    use iris_core::preset::PresetLayout;

    let dir = TempDir::new("secondary-preset-layout");
    let mut a = open_workbench(&dir);
    let mut compact = a.presets().get("compact").cloned().unwrap();
    compact.open_source = Some(("vendor.one".into(), "feed".into()));
    let previous = PresetLayout {
        window_size: Some((1280.0, 720.0)),
        active_source: Some(("vendor.two".into(), "library".into())),
        ..PresetLayout::default()
    };
    a.switch_to_resolved_preset("compact", Some(&compact), previous.clone());
    let mut b = a.clone_for_secondary_window().workbench;
    let revert = b.switch_to_resolved_preset("default", None, PresetLayout::default());
    assert_eq!(revert.transition.open_source, None);
    assert!(!revert.transition.restore_local_source);
    assert_ne!(revert.transition.window_size, previous.window_size);
    let revert = a.switch_to_resolved_preset("default", None, PresetLayout::default());
    assert_eq!(revert.transition.open_source, previous.active_source);
    assert_eq!(revert.transition.window_size, previous.window_size);
}

#[test]
fn multi_window_workbench_sync_isolates_window_local_state_and_prevents_shutdown_clobber() {
    let dir = TempDir::new("multi-window-sync");
    let settings_file = dir.0.join("settings.conf");

    let mut win_a = open_workbench(&dir);
    win_a.settings.always_on_top_mode = iris_core::settings::AlwaysOnTopMode::Always;
    win_a.settings.window_fullscreen = true;
    win_a.settings.window_maximized = true;
    win_a.settings.directory_open = true;

    // 1. Secondary clone starts windowed & unpinned, inheriting global preferences and paths.
    let mut win_b = win_a.clone_for_secondary_window().workbench;
    assert!(!win_b.settings().always_on_top_mode.should_pin(false));
    assert!(!win_b.settings().window_fullscreen);
    assert!(!win_b.settings().window_maximized);
    assert_eq!(
        initial_window_state(win_b.settings()).mode,
        InitialWindowMode::Windowed
    );

    // Give Window B its own window-local layout, pin, and geometry.
    win_b.settings.directory_open = false;
    win_b.settings.always_on_top_mode = iris_core::settings::AlwaysOnTopMode::Never;
    win_b.settings.window_width = Some(900.0);
    win_b.settings.window_height = Some(600.0);

    // 2. Window A edits global theme, locale, and remembered speed/volume, exports a snapshot,
    //    and Window B applies it.
    let _ = win_a.set_theme_id("daylight");
    let _ = win_a.set_locale(iris_core::locale::AppLocale::En);
    let _ = win_a.commit_settings_edit(super::PersistMode::Immediate, |s| {
        s.volume = Some(65.0);
        s.speed = Some(1.25);
    });
    let snap = win_a.export_sync_snapshot();

    let delta = win_b.apply_sync_snapshot(&snap);
    assert!(delta.changed);
    assert!(delta.theme_changed);
    assert!(delta.locale_changed);
    assert_eq!(win_b.settings().theme_id, "daylight");
    assert_eq!(win_b.settings().locale, iris_core::locale::AppLocale::En);
    assert_eq!(win_b.settings().volume, Some(65.0));
    assert_eq!(win_b.settings().speed, Some(1.25));
    // Window B's window-local state stays isolated.
    assert!(!win_b.settings().directory_open);
    assert!(!win_b.settings().always_on_top_mode.should_pin(false));
    assert_eq!(win_b.settings().window_width, Some(900.0));

    // 3. Window B persists shutdown geometry -> must NOT clobber Window A's saved theme,
    //    locale, volume, or speed on disk.
    win_b.persist_shutdown_baseline(Some(WindowStateSnapshot {
        normal_origin: Some((120.0, 90.0)),
        normal_size: Some((1024.0, 680.0)),
        maximized: false,
        fullscreen: false,
    }));
    let on_disk = Settings::load_from(&settings_file);
    assert_eq!(on_disk.theme_id, "daylight");
    assert_eq!(on_disk.locale, iris_core::locale::AppLocale::En);
    assert_eq!(on_disk.volume, Some(65.0));
    assert_eq!(on_disk.speed, Some(1.25));
    assert_eq!(on_disk.window_width, Some(1024.0));
    assert_eq!(on_disk.window_height, Some(680.0));

    // 4. Fail-Closed `write_blocked` propagates into secondary windows so they never overwrite
    //    a corrupt settings file either.
    std::fs::write(&settings_file, "corrupted_without_equals_sign\n").unwrap();
    let blocked_a = open_workbench(&dir);
    assert!(blocked_a.is_settings_write_blocked());
    let blocked_b = blocked_a.clone_for_secondary_window().workbench;
    assert!(blocked_b.is_settings_write_blocked());
}

#[test]
fn responsive_sidebar_layout_mode_bottom_drawer_compact_and_narrow_breakpoints() {
    // 1. Width boundaries use 560 and 824 points.
    // 2. A height above 1.25× width forces a bottom drawer, even in fullscreen.
    for (width, height, fullscreen, expected) in [
        (559.0, 600.0, false, SidebarLayoutMode::BottomDrawer),
        (560.0, 600.0, false, SidebarLayoutMode::SideDrawer),
        (823.9, 600.0, false, SidebarLayoutMode::SideDrawer),
        (824.0, 600.0, false, SidebarLayoutMode::Docked),
        (900.0, 1125.0, false, SidebarLayoutMode::Docked),
        (900.0, 1126.0, false, SidebarLayoutMode::BottomDrawer),
        (600.0, 750.0, false, SidebarLayoutMode::SideDrawer),
        (600.0, 751.0, false, SidebarLayoutMode::BottomDrawer),
        (1920.0, 1080.0, true, SidebarLayoutMode::SideDrawer),
        (1080.0, 1920.0, true, SidebarLayoutMode::BottomDrawer),
        (0.0, 0.0, false, SidebarLayoutMode::Docked),
        (f32::NAN, 800.0, true, SidebarLayoutMode::SideDrawer),
    ] {
        assert_eq!(
            resolve_sidebar_layout_mode(width, height, fullscreen),
            expected,
            "{width}×{height} fullscreen={fullscreen}"
        );
    }

    // 3. Bottom drawer height (`0.62 * vp_h`, clamped to preserve top scrim clearance).
    assert!((compute_bottom_drawer_height(800.0) - 496.0).abs() < 0.01);
    assert!((compute_bottom_drawer_height(400.0) - 248.0).abs() < 0.01);
    assert_eq!(compute_bottom_drawer_height(320.0), BOTTOM_DRAWER_MIN_H);
    assert_eq!(
        compute_bottom_drawer_height(240.0),
        240.0 - BOTTOM_DRAWER_TOP_CLEARANCE
    );
    assert_eq!(compute_bottom_drawer_height(0.0), 320.0);
    assert_eq!(compute_bottom_drawer_height(f32::NAN), 320.0);

    // 4. Side overlay drawer width caps at `min(300, vp_w - 64)` in narrow windowed side-drawer
    //    mode (`vp_w < 824`), and uses `min(base, max_w)` on wide windows and in fullscreen.
    assert_eq!(compute_side_drawer_width(340.0, 700.0, false), 300.0);
    assert_eq!(compute_side_drawer_width(280.0, 700.0, false), 280.0);
    assert_eq!(compute_side_drawer_width(300.0, 340.0, false), 276.0);
    assert_eq!(compute_side_drawer_width(360.0, 1280.0, false), 360.0);
    assert_eq!(compute_side_drawer_width(384.0, 1920.0, true), 384.0);

    // 5. Compact header (`vp_h < 480`) and narrow sidebar (`sidebar_w < 272`) predicates.
    assert!(sidebar_compact_height_at(479.9));
    assert!(!sidebar_compact_height_at(480.0));
    assert!(sidebar_compact_height_at(360.0));
    assert!(!sidebar_compact_height_at(0.0));
    assert!(!sidebar_compact_height_at(f32::NAN));

    assert!(sidebar_is_narrow_at(271.9));
    assert!(!sidebar_is_narrow_at(272.0));
    assert!(sidebar_is_narrow_at(220.0));
    assert!(!sidebar_is_narrow_at(0.0));
    assert!(!sidebar_is_narrow_at(f32::NAN));
}

#[test]
fn missing_active_preset_falls_back_to_default_without_clobbering_custom_or_corrupt() {
    use iris_core::settings::WindowFrame;

    // 1. Missing `active_preset = minimal` with no custom preset named `minimal` falls back
    //    to `default` without changing `window_frame`.
    let dir = TempDir::new("missing-preset");
    let settings_file = dir.0.join("settings.conf");
    let keymap_file = dir.0.join("keymap.json");
    let presets_file = dir.0.join("presets.json");
    std::fs::write(
        &settings_file,
        "active_preset = minimal\nwindow_frame = standard\n",
    )
    .unwrap();
    let mut wb = StartupWorkbench::from_paths_with_presets(
        settings_file.clone(),
        keymap_file.clone(),
        presets_file.clone(),
    )
    .workbench;
    assert_eq!(wb.settings().active_preset, "default");
    assert_eq!(wb.settings().window_frame, WindowFrame::Standard);
    assert_eq!(wb.baseline_settings().active_preset, "default");
    assert_eq!(wb.baseline_settings().window_frame, WindowFrame::Standard);
    assert!(!wb.has_deferred_save());
    assert_eq!(Settings::load_from(&settings_file).active_preset, "minimal");
    let mut old = wb.clone_for_secondary_window().workbench;
    // Persisting another setting writes the normalized state cleanly.
    let _ = wb.set_theme_id("glacier");
    let reloaded = Settings::load_from(&settings_file);
    assert_eq!(reloaded.active_preset, "default");
    assert_eq!(reloaded.window_frame, WindowFrame::Standard);
    let study = wb.presets().get("study").unwrap().clone();
    wb.switch_to_resolved_preset("study", Some(&study), Default::default());
    old.set_seek_step(9.);
    let latest = Settings::load_from(&settings_file);
    assert_eq!(latest.active_preset, "study");
    assert_eq!(latest.seek_step, 9.);

    // 2. If the user created a custom preset whose id is `minimal`, startup keeps it intact.
    let custom_dir = TempDir::new("custom-minimal-preset");
    let custom_settings = custom_dir.0.join("settings.conf");
    let custom_keymap = custom_dir.0.join("keymap.json");
    let custom_presets = custom_dir.0.join("presets.json");
    std::fs::write(
        &custom_settings,
        "active_preset = minimal\nwindow_frame = standard\n",
    )
    .unwrap();
    std::fs::write(
        &custom_presets,
        r#"[{"id":"minimal","name":"My Minimal","layout":{"theme_id":"glacier"}}]"#,
    )
    .unwrap();
    let custom_wb =
        StartupWorkbench::from_paths_with_presets(custom_settings, custom_keymap, custom_presets)
            .workbench;
    assert_eq!(custom_wb.settings().active_preset, "minimal");
    assert_eq!(custom_wb.settings().theme_id, "glacier");
    assert_eq!(custom_wb.settings().window_frame, WindowFrame::Standard);

    // 3. When `presets.json` is corrupt/write-blocked, startup must NOT rewrite `active_preset`
    //    or clobber `window_frame`.
    let corrupt_dir = TempDir::new("corrupt-presets-minimal");
    let corrupt_settings = corrupt_dir.0.join("settings.conf");
    let corrupt_keymap = corrupt_dir.0.join("keymap.json");
    let corrupt_presets = corrupt_dir.0.join("presets.json");
    std::fs::write(
        &corrupt_settings,
        "active_preset = minimal\nwindow_frame = standard\n",
    )
    .unwrap();
    std::fs::write(&corrupt_presets, "{ broken json ").unwrap();
    let mut blocked_wb = StartupWorkbench::from_paths_with_presets(
        corrupt_settings.clone(),
        corrupt_keymap,
        corrupt_presets,
    )
    .workbench;
    assert!(blocked_wb.is_presets_write_blocked());
    assert_eq!(blocked_wb.settings().active_preset, "minimal");
    assert_eq!(blocked_wb.settings().window_frame, WindowFrame::Standard);
    // Saving an unrelated setting preserves `active_preset = minimal` and `window_frame = standard`.
    let _ = blocked_wb.set_seek_step(7.0);
    let saved = Settings::load_from(&corrupt_settings);
    assert_eq!(saved.active_preset, "minimal");
    assert_eq!(saved.window_frame, WindowFrame::Standard);
    assert_eq!(saved.seek_step, 7.0);
}

#[test]
fn multi_window_sync_preserves_preset_runtime_and_prevents_baking_overrides_into_baseline() {
    use iris_core::preset::PresetLayout;

    let dir = TempDir::new("multi-window-preset-sync");
    let settings_file = dir.0.join("settings.conf");

    let mut win_a = open_workbench(&dir);
    let _ = win_a.set_theme_id("graphite");
    let _ = win_a.set_window_frame(WindowFrame::Standard);
    let _ = win_a.set_dock_style(DockStyle::Standard);
    let _ = win_a.set_seek_step(10.0);

    let mut win_b = win_a.clone_for_secondary_window().workbench;
    win_b.settings.directory_open = true;
    win_b.settings.always_on_top_mode = iris_core::settings::AlwaysOnTopMode::Never;

    // 1. Window A activates `"cinema"` (`oled`, `Frameless`, `Floating`, `directory_open = false`)
    //    and broadcasts a sync snapshot to Window B.
    let cinema = win_a.presets().get("cinema").cloned();
    let _ = win_a.switch_to_resolved_preset("cinema", cinema.as_ref(), PresetLayout::default());
    assert_eq!(win_a.settings().active_preset, "cinema");
    assert_eq!(win_a.settings().theme_id, "oled");
    assert_eq!(win_a.settings().window_frame, WindowFrame::Frameless);
    assert_eq!(win_a.settings().dock_style, DockStyle::Floating);

    let snap = win_a.export_sync_snapshot();
    let delta = win_b.apply_sync_snapshot(&snap);
    assert!(delta.changed && delta.theme_changed && delta.layout_changed);
    assert_eq!(win_b.settings().active_preset, "cinema");
    assert_eq!(win_b.settings().theme_id, "oled");
    assert_eq!(win_b.settings().window_frame, WindowFrame::Frameless);
    assert_eq!(win_b.settings().dock_style, DockStyle::Floating);
    assert!(win_b.settings().directory_open);
    assert!(!win_b.is_preset_modified());

    // 2. User edits an unrelated setting (`seek_step = 7.0`) in Window B:
    //    `settings.conf` MUST NOT bake `"cinema"`'s temporary overrides (`oled`/`Frameless`/`Floating`).
    let _ = win_b.set_seek_step(7.0);
    let disk_after_edit = Settings::load_from(&settings_file);
    assert_eq!(disk_after_edit.active_preset, "cinema");
    assert_eq!(disk_after_edit.seek_step, 7.0);
    assert_eq!(disk_after_edit.theme_id, "graphite");
    assert_eq!(disk_after_edit.window_frame, WindowFrame::Standard);
    assert_eq!(disk_after_edit.dock_style, DockStyle::Standard);

    // 3. Returning to `"default"` from Window B cleanly reverts all preset overrides to baseline
    //    while keeping the user's `seek_step = 7.0` edit.
    let _ = win_b.switch_to_resolved_preset("default", None, PresetLayout::default());
    assert_eq!(win_b.settings().active_preset, "default");
    assert_eq!(win_b.settings().theme_id, "graphite");
    assert_eq!(win_b.settings().window_frame, WindowFrame::Standard);
    assert_eq!(win_b.settings().dock_style, DockStyle::Standard);
    assert_eq!(win_b.settings().seek_step, 7.0);
    let disk_after_revert = Settings::load_from(&settings_file);
    assert_eq!(disk_after_revert.active_preset, "default");
    assert_eq!(disk_after_revert.theme_id, "graphite");
    assert_eq!(disk_after_revert.window_frame, WindowFrame::Standard);
    assert_eq!(disk_after_revert.dock_style, DockStyle::Standard);
    assert_eq!(disk_after_revert.seek_step, 7.0);
}

#[test]
fn pending_settings_save_survives_sync_and_retries_only_the_baseline() {
    use iris_core::preset::PresetLayout;
    let dir = TempDir::new("pending-save");
    let path = dir.0.join("settings.conf");
    let mut first = open_workbench(&dir);
    let mut second = first.clone_for_secondary_window().workbench;
    let preset = first.presets().get("cinema").cloned();
    first.switch_to_resolved_preset("cinema", preset.as_ref(), PresetLayout::default());
    let expected_base = first.baseline_settings().clone();
    assert_ne!(first.settings().theme_id, expected_base.theme_id);
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
    assert!(first.set_privacy_mode(true).changed);
    assert!(first.settings().privacy_mode);
    assert!(first.settings_save_pending());
    assert!(!first.is_settings_write_blocked());
    assert!(!first.retry_settings_save());
    assert_eq!(first.saved_settings().as_ref(), &expected_base);
    assert!(
        second
            .apply_sync_snapshot(&first.export_sync_snapshot())
            .changed
    );
    assert!(second.settings_save_pending());
    assert!(second.settings().privacy_mode);
    assert_eq!(second.saved_settings().as_ref(), &expected_base);

    std::fs::remove_dir(&path).unwrap();
    assert!(second.retry_settings_save());
    assert!(!second.settings_save_pending());
    let disk = Settings::load_from_checked(&path);
    assert!(!disk.is_write_blocked());
    assert!(disk.settings.privacy_mode);
    assert_eq!(disk.settings.theme_id, expected_base.theme_id);
    assert_eq!(disk.settings.active_preset, "cinema");
    assert_eq!(second.saved_settings().as_ref(), &disk.settings);

    // Only the failure status changed. The originating window should redraw
    // without writing or re-broadcasting the now-clean baseline.
    std::fs::write(&path, "# already persisted elsewhere\n").unwrap();
    let delta = first.apply_sync_snapshot(&second.export_sync_snapshot());
    assert!(delta.changed);
    assert!(!delta.theme_changed && !delta.layout_changed);
    assert!(!first.settings_save_pending());
    assert!(!first.retry_settings_save());
    assert_eq!(first.saved_settings(), second.saved_settings());
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "# already persisted elsewhere\n"
    );
}

#[test]
fn shutdown_retries_unsaved_changes_but_never_overwrites_incompatible_data() {
    let dir = TempDir::new("shutdown-save");
    let path = dir.0.join("settings.conf");
    let mut wb = open_workbench(&dir);
    std::fs::create_dir(&path).unwrap();
    wb.set_privacy_mode(true);
    assert!(wb.settings_save_pending());
    std::fs::remove_dir(&path).unwrap();
    wb.preset_rt.commit_shutdown_fields(|_| {});
    assert!(Settings::load_from(&path).privacy_mode);
    assert!(!wb.settings_save_pending());

    let mut peer = wb.clone_for_secondary_window().workbench;
    let corrupt = "privacy_mode = true\ncorrupt line without equals\n";
    std::fs::write(&path, corrupt).unwrap();
    wb.set_privacy_mode(false);
    assert!(wb.is_settings_write_blocked());
    assert!(!wb.settings_save_pending());
    assert!(!wb.retry_settings_save());
    peer.apply_sync_snapshot(&wb.export_sync_snapshot());
    assert!(peer.is_settings_write_blocked());
    peer.persist_shutdown_baseline(None);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), corrupt);
}

#[test]
fn ui_size_edits_preserve_window_local_state_and_the_replayed_preset() {
    use iris_core::preset::PresetLayout;
    let dir = TempDir::new("ui-size-preset");
    let presets = dir.0.join("presets.json");
    let original = r#"[{"id":"ui-scale-probe","name":"Study","layout":{"ui_size":"large","theme_id":"studio"}}]"#;
    std::fs::write(&presets, original).unwrap();
    for (requested, expected_base) in [
        (UiSize::Large, UiSize::Standard),
        (UiSize::Standard, UiSize::Standard),
        (UiSize::XLarge, UiSize::XLarge),
    ] {
        let path = dir.0.join(format!("{requested:?}.conf"));
        let open =
            || StartupWorkbench::from_paths(path.clone(), dir.0.join("keymap.json")).workbench;
        let mut first = open();
        let mut second = first.clone_for_secondary_window().workbench;
        second.settings.window_width = Some(990.);
        second.settings.directory_open = true;
        let preset = first.presets().get("ui-scale-probe").unwrap().clone();
        assert!(preset.is_custom());
        first.switch_to_resolved_preset("ui-scale-probe", Some(&preset), PresetLayout::default());
        assert_eq!(first.settings().ui_size, UiSize::Large);
        assert!(
            second
                .apply_sync_snapshot(&first.export_sync_snapshot())
                .theme_changed
        );
        let marker = format!("{}# before edit\n", std::fs::read_to_string(&path).unwrap());
        std::fs::write(&path, &marker).unwrap();
        let change = match requested {
            UiSize::Large => first.set_ui_size(UiSize::Large),
            UiSize::Standard => first.reset_ui_size(),
            UiSize::XLarge => first.step_ui_size(1),
            UiSize::Small => unreachable!(),
        };
        assert_eq!(change.changed, requested != UiSize::Large);
        assert_eq!(change.theme_changed, change.changed);
        assert_eq!(change.layout_changed, change.changed);
        let before_sync = std::fs::read_to_string(&path).unwrap();
        assert_eq!(before_sync != marker, requested == UiSize::XLarge);
        let received = second.apply_sync_snapshot(&first.export_sync_snapshot());
        assert_eq!(received.theme_changed, change.theme_changed);
        assert_eq!(received.layout_changed, change.layout_changed);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), before_sync);
        assert_eq!(second.settings().window_width, Some(990.));
        assert!(second.settings().directory_open);
        assert_eq!(second.settings().ui_size, requested);
        assert_eq!(second.settings().theme_id, "studio");
        assert_eq!(second.baseline_settings().ui_size, expected_base);
        second.set_privacy_mode(true);
        let disk = Settings::load_from_checked(&path);
        assert!(!disk.is_write_blocked() && disk.settings.privacy_mode);
        assert_eq!(disk.settings.ui_size, expected_base);
        assert_eq!(disk.settings.theme_id, Settings::default().theme_id);

        let before_reopen = std::fs::read(&path).unwrap();
        let mut replay = open();
        assert_eq!(replay.settings().ui_size, UiSize::Large);
        assert_eq!(replay.settings().theme_id, "studio");
        assert_eq!(replay.baseline_settings().ui_size, expected_base);
        assert_eq!(std::fs::read(&path).unwrap(), before_reopen);
        replay.switch_to_resolved_preset("default", None, PresetLayout::default());
        assert_eq!(replay.settings().ui_size, expected_base);
        assert_eq!(Settings::load_from(&path).ui_size, expected_base);
        assert_eq!(std::fs::read_to_string(&presets).unwrap(), original);
    }
}

#[test]
fn secondary_window_cloned_from_compact_preset_syncs_external_runtime_baseline() {
    use iris_core::preset::PresetLayout;

    let dir = TempDir::new("compact-secondary-sync");
    let settings_file = dir.0.join("settings.conf");
    let mut win_a = open_workbench(&dir);
    let compact = win_a.presets().get("compact").cloned().unwrap();
    let _ = win_a.switch_to_resolved_preset("compact", Some(&compact), PresetLayout::default());
    assert!(win_a.settings().always_on_top_mode.should_pin(false));
    assert!(!win_a.is_preset_modified());

    // Secondary window clears window-local flags (`always_on_top`, `window_fullscreen`, `window_maximized`)
    // and must keep its PresetRuntime aligned so it neither shows as modified nor corrupts baseline on sync.
    let mut win_b = win_a.clone_for_secondary_window().workbench;
    assert_eq!(win_b.settings().active_preset, "compact");
    assert!(!win_b.settings().always_on_top_mode.should_pin(false));
    assert!(!win_b.is_preset_modified());
    assert!(
        !win_b
            .baseline_settings()
            .always_on_top_mode
            .should_pin(false)
    );

    // Editing an unrelated setting in Window B and syncing back to Window A preserves baseline & preset cleanly.
    let _ = win_b.set_seek_step(9.0);
    assert!(!win_b.is_preset_modified());
    let delta = win_a.apply_sync_snapshot(&win_b.export_sync_snapshot());
    assert!(delta.changed);
    assert_eq!(win_a.settings().seek_step, 9.0);
    assert!(win_a.settings().always_on_top_mode.should_pin(false));
    assert!(!win_a.is_preset_modified());

    // Reverting Window B back to default restores baseline `always_on_top = false` and keeps `seek_step = 9.0`.
    let _ = win_b.switch_to_resolved_preset("default", None, PresetLayout::default());
    assert!(!win_b.settings().always_on_top_mode.should_pin(false));
    assert_eq!(win_b.settings().seek_step, 9.0);
    assert!(
        !Settings::load_from(&settings_file)
            .always_on_top_mode
            .should_pin(false)
    );
}

#[test]
fn screenshot_copy_clipboard_persists_and_syncs_across_sibling_windows() {
    let dir = TempDir::new("screenshot-copy-clipboard");
    let settings_file = dir.0.join("settings.conf");

    let mut win_a = open_workbench(&dir);
    let mut win_b = win_a.clone_for_secondary_window().workbench;

    // Default is true and setting true again is idempotent.
    assert!(win_a.settings().screenshot_copy_clipboard);
    assert!(win_b.settings().screenshot_copy_clipboard);
    assert_eq!(
        win_a.set_screenshot_copy_clipboard(true),
        WorkbenchDomainChanges::empty()
    );

    // Disabling persists to disk and propagates to sibling windows via sync snapshot.
    let disabled = win_a.set_screenshot_copy_clipboard(false);
    assert!(disabled.changed);
    assert!(!win_a.settings().screenshot_copy_clipboard);
    assert!(!Settings::load_from(&settings_file).screenshot_copy_clipboard);

    let synced = win_b.apply_sync_snapshot(&win_a.export_sync_snapshot());
    assert!(synced.changed);
    assert!(!win_b.settings().screenshot_copy_clipboard);

    // Releasing an earlier click in B after A disabled the same switch is a no-op.
    assert!(!win_b.set_screenshot_copy_clipboard(false).changed);
    assert!(!Settings::load_from(&settings_file).screenshot_copy_clipboard);

    // Toggling back on persists and syncs back to Window A.
    let toggled = win_b.set_screenshot_copy_clipboard(true);
    assert!(toggled.changed);
    assert!(win_b.settings().screenshot_copy_clipboard);
    assert!(Settings::load_from(&settings_file).screenshot_copy_clipboard);

    let synced_back = win_a.apply_sync_snapshot(&win_b.export_sync_snapshot());
    assert!(synced_back.changed);
    assert!(win_a.settings().screenshot_copy_clipboard);
}

#[test]
fn open_window_size_persists_syncs_and_reports_preset_window_ownership() {
    use iris_core::preset::PresetLayout;
    use iris_core::settings::OpenWindowSize;

    let dir = TempDir::new("open-window-size");
    let settings_file = dir.0.join("settings.conf");

    let mut win_a = open_workbench(&dir);
    let mut win_b = win_a.clone_for_secondary_window().workbench;

    assert_eq!(win_a.settings().open_window_size, OpenWindowSize::Default);
    assert!(!win_a.preset_owns_window_size());
    assert_eq!(
        win_a.set_open_window_size(OpenWindowSize::Default),
        WorkbenchDomainChanges::empty()
    );

    for size in [
        OpenWindowSize::Scale50,
        OpenWindowSize::Scale100,
        OpenWindowSize::Scale150,
        OpenWindowSize::Scale200,
        OpenWindowSize::Fullscreen,
    ] {
        let delta = win_a.set_open_window_size(size);
        assert!(delta.changed);
        assert!(!delta.layout_changed);
        assert_eq!(win_a.settings().open_window_size, size);
        assert_eq!(Settings::load_from(&settings_file).open_window_size, size);

        let synced = win_b.apply_sync_snapshot(&win_a.export_sync_snapshot());
        assert!(synced.changed);
        assert_eq!(win_b.settings().open_window_size, size);
    }

    let compact = win_a.presets().get("compact").cloned().unwrap();
    let _ = win_a.switch_to_resolved_preset("compact", Some(&compact), PresetLayout::default());
    assert!(win_a.preset_owns_window_size());
    let _ = win_a.switch_to_resolved_preset("default", None, PresetLayout::default());
    assert!(!win_a.preset_owns_window_size());
}

#[test]
fn music_fit_window_sync_snapshot_emits_layout_changed_on_sibling_window() {
    let dir = TempDir::new("music-fit-window-sync");
    let settings_file = dir.0.join("settings.conf");
    let mut win_a = open_workbench(&dir);
    let mut win_b = win_a.clone_for_secondary_window().workbench;

    assert!(!win_a.settings().music_fit_window);
    assert!(!win_b.settings().music_fit_window);

    let local = win_a.set_music_fit_window(true);
    assert!(local.changed && local.layout_changed);
    assert!(Settings::load_from(&settings_file).music_fit_window);

    let synced = win_b.apply_sync_snapshot(&win_a.export_sync_snapshot());
    assert!(synced.changed && synced.layout_changed);
    assert!(win_b.settings().music_fit_window);

    let synced_noop = win_b.apply_sync_snapshot(&win_a.export_sync_snapshot());
    assert!(!synced_noop.layout_changed);
}

#[test]
fn cinema_preset_preserves_on_eof_next_across_cold_restart() {
    use iris_core::preset::PresetLayout;
    use iris_core::settings::OnEof;

    let dir = TempDir::new("cinema-on-eof-restart");

    let mut wb = open_workbench(&dir);
    let cinema = wb.presets().get("cinema").cloned().unwrap();
    let _ = wb.switch_to_resolved_preset("cinema", Some(&cinema), PresetLayout::default());
    let _ = wb.set_on_eof(OnEof::Next);
    assert_eq!(wb.settings().on_eof, OnEof::Next);
    assert!(!wb.is_preset_modified());

    let restarted = open_workbench(&dir);
    assert_eq!(restarted.settings().active_preset, "cinema");
    assert_eq!(restarted.settings().on_eof, OnEof::Next);
    assert!(!restarted.is_preset_modified());
}
