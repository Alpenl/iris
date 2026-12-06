//! Headless unit tests for [`super::WorkbenchController`], `ChromeStyle` & appearance
//! defaults/reset, Fail-Closed `settings.conf` protection, `initial_window_size`,
//! and shortcut recording / conflict detection / scheme switching.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use iris_core::keymap::{ConflictTarget, Keymap, KeymapScheme};
use iris_core::locale::UiLocale;
use iris_core::settings::{
    ChromeStylePreference, DEFAULT_UI_FONT_SCALE, DEFAULT_WINDOW_SIZE, OsdAnchor, Settings, Side,
};

use super::{
    InitialWindowMode, InitialWindowState, ShortcutRecordOutcome, StartupWorkbench,
    WindowStateSnapshot, WorkbenchController, WorkbenchDomainChanges, initial_window_size,
    initial_window_state,
};

struct TempWorkbenchDir {
    path: PathBuf,
}

impl TempWorkbenchDir {
    fn new(tag: &str) -> Self {
        static NEXT_ID: AtomicU64 = AtomicU64::new(1);
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "iris-app-workbench-{tag}-{}-{id}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("create temp workbench dir");
        Self {
            path: iris_core::library::safe_resolve_path(&path),
        }
    }

    fn join(&self, name: &str) -> PathBuf {
        self.path.join(name)
    }
}

impl Drop for TempWorkbenchDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

#[test]
fn settings_defaults_chrome_style_appearance_reset_and_window_size() {
    let dir = TempWorkbenchDir::new("appearance");
    let settings_file = dir.join("settings.conf");
    let keymap_file = dir.join("keymap.json");

    let startup = StartupWorkbench::from_paths(settings_file.clone(), keymap_file);
    assert_eq!(startup.initial_window_size(), DEFAULT_WINDOW_SIZE);
    assert!(!startup.settings().directory_open);
    assert_eq!(startup.settings().chrome_style, ChromeStylePreference::Auto);
    assert_eq!(startup.settings().osd_anchor, OsdAnchor::TopCenter);

    let mut wb = startup.workbench;

    // `set_chrome_style` is a clean persisted mutation with zero destructive side effects.
    assert_eq!(
        wb.set_chrome_style(ChromeStylePreference::Auto),
        WorkbenchDomainChanges::empty()
    );
    let _ = wb.set_theme_id("nord");
    let _ = wb.set_osd_anchor(OsdAnchor::BottomCenter);
    let _ = wb.toggle_docked_directory();
    let _ = wb.set_seek_step(15.0);

    let style_changes = wb.set_chrome_style(ChromeStylePreference::DualRow);
    assert!(style_changes.changed && style_changes.layout_changed);
    assert!(!style_changes.theme_changed);
    assert_eq!(wb.settings().chrome_style, ChromeStylePreference::DualRow);
    assert_eq!(wb.settings().theme_id, "nord");
    assert_eq!(wb.settings().osd_anchor, OsdAnchor::BottomCenter);
    assert!(wb.settings().directory_open);
    assert_eq!(wb.settings().seek_step, 15.0);

    let disk_after_style = Settings::load_from(&settings_file);
    assert_eq!(
        disk_after_style.chrome_style,
        ChromeStylePreference::DualRow
    );
    assert_eq!(disk_after_style.theme_id, "nord");

    // Mutate all appearance fields, then run `reset_appearance()` and verify exact defaults.
    let _ = wb.set_theme_id("plugin:rogue.theme");
    let _ = wb.set_chrome_style(ChromeStylePreference::Floating);
    let _ = wb.set_osd_anchor(OsdAnchor::TopRight);
    let (pinned, pin_changes) = wb.toggle_always_on_top();
    assert!(pinned && pin_changes.always_on_top_changed == Some(true));
    let _ = wb.step_ui_font_scale(0.25);
    let _ = wb.set_ui_font("Inter");
    let _ = wb.set_mono_font("JetBrains Mono");
    let _ = wb.set_directory_side(Side::Right);

    let reset_changes = wb.reset_appearance();
    assert!(reset_changes.changed);
    assert!(reset_changes.theme_changed);
    assert!(reset_changes.layout_changed);
    assert_eq!(reset_changes.always_on_top_changed, Some(false));
    assert_eq!(wb.settings().theme_id, "graphite");
    assert_eq!(wb.settings().chrome_style, ChromeStylePreference::Auto);
    assert_eq!(wb.settings().osd_anchor, OsdAnchor::TopCenter);
    assert!(!wb.settings().always_on_top);
    assert!((wb.settings().ui_font_scale - DEFAULT_UI_FONT_SCALE).abs() < 1e-6);
    assert!(wb.settings().ui_font.is_empty());
    assert!(wb.settings().mono_font.is_empty());
    // Non-appearance user preferences stay intact.
    assert_eq!(wb.settings().seek_step, 15.0);
    assert_eq!(wb.settings().directory_side, Side::Right);

    let disk_after_reset = Settings::load_from(&settings_file);
    assert_eq!(disk_after_reset.theme_id, "graphite");
    assert_eq!(disk_after_reset.chrome_style, ChromeStylePreference::Auto);
    assert_eq!(disk_after_reset.osd_anchor, OsdAnchor::TopCenter);
    assert!(!disk_after_reset.always_on_top);
    assert!((disk_after_reset.ui_font_scale - DEFAULT_UI_FONT_SCALE).abs() < 1e-6);
    assert!(disk_after_reset.ui_font.is_empty());
    assert!(disk_after_reset.mono_font.is_empty());

    // `initial_window_size` depends strictly on `remember_window_size` + `DEFAULT_WINDOW_SIZE`.
    let remembered = Settings {
        remember_window_size: true,
        window_width: Some(1600.0),
        window_height: Some(900.0),
        ..Settings::default()
    };
    assert_eq!(initial_window_size(&remembered), (1600.0, 900.0));

    let clamped = Settings {
        remember_window_size: true,
        window_width: Some(100.0),
        window_height: Some(9999.0),
        ..Settings::default()
    };
    assert_eq!(initial_window_size(&clamped), (480.0, 4320.0));

    let not_remembered = Settings {
        remember_window_size: false,
        window_width: Some(1600.0),
        window_height: Some(900.0),
        ..Settings::default()
    };
    assert_eq!(initial_window_size(&not_remembered), DEFAULT_WINDOW_SIZE);
}

#[test]
fn initial_window_state_and_shutdown_persistence_cover_modes_origin_and_default_centered() {
    let dir = TempWorkbenchDir::new("window-state");
    let settings_file = dir.join("settings.conf");
    let keymap_file = dir.join("keymap.json");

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
    wb.persist_shutdown_baseline(
        80.0,
        1.0,
        Some(WindowStateSnapshot {
            normal_origin: Some((-1400.0, 80.0)),
            normal_size: Some((1500.0, 880.0)),
            maximized: true,
            fullscreen: false,
        }),
    );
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
    wb.persist_shutdown_baseline(
        80.0,
        1.0,
        Some(WindowStateSnapshot {
            normal_origin: Some((120.0, 60.0)),
            normal_size: Some((200.0, 150.0)),
            maximized: true,
            fullscreen: true,
        }),
    );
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
    wb.persist_shutdown_baseline(
        75.0,
        1.0,
        Some(WindowStateSnapshot {
            normal_origin: Some((500.0, 500.0)),
            normal_size: Some((1920.0, 1080.0)),
            maximized: true,
            fullscreen: false,
        }),
    );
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
    let dir = TempWorkbenchDir::new("fail-closed");
    let settings_file = dir.join("settings.conf");
    let keymap_file = dir.join("keymap.json");
    let corrupt_text = "corrupt_line_missing_equals\n";
    std::fs::write(&settings_file, corrupt_text).unwrap();

    let mut wb = StartupWorkbench::from_paths(settings_file.clone(), keymap_file).workbench;
    assert!(wb.is_settings_write_blocked());
    assert_eq!(wb.write_blocked_configs(), vec!["settings.conf"]);

    let _ = wb.set_chrome_style(ChromeStylePreference::Floating);
    let _ = wb.reset_appearance();
    assert_eq!(
        std::fs::read_to_string(&settings_file).unwrap(),
        corrupt_text,
        "Fail-Closed write guard must preserve original corrupt settings.conf on disk"
    );
}

#[test]
fn shortcut_recorder_enforces_reserved_chords_scope_conflicts_schemes_and_reset() {
    let dir = TempWorkbenchDir::new("shortcuts");
    let keymap_file = dir.join("keymap.json");
    let mut wb = WorkbenchController::new(Settings::default(), Keymap::load_from(&keymap_file));

    // 1. Escape cancels without mutating overrides; malformed chords are ignored.
    assert_eq!(
        wb.record_normalized_shortcut("toggle_pause", "Viewport", "escape", false),
        ShortcutRecordOutcome::Cancelled
    );
    assert_eq!(
        wb.record_normalized_shortcut("toggle_pause", "Viewport", "ctrl--a", false),
        ShortcutRecordOutcome::Ignored
    );

    // 2. Emergency `reset_appearance` shortcut passes through even while recorder is open.
    assert_eq!(
        wb.record_normalized_shortcut("toggle_pause", "Viewport", "secondary-alt-shift-r", true),
        ShortcutRecordOutcome::PassThroughReserved("reset_appearance")
    );

    // 3. Overlapping scope conflicts are rejected with structured `ConflictTarget`.
    assert_eq!(
        wb.record_normalized_shortcut(
            "toggle_filmstrip",
            "Viewport && media == image",
            "left",
            false
        ),
        ShortcutRecordOutcome::Conflict {
            display: "←".into(),
            canonical: "left".into(),
            target: ConflictTarget::Action("photo_prev"),
        }
    );
    assert_eq!(
        wb.record_normalized_shortcut("zoom_in", "Viewport && media == image", "left", false),
        ShortcutRecordOutcome::Conflict {
            display: "←".into(),
            canonical: "left".into(),
            target: ConflictTarget::Action("seek_back"),
        }
    );
    assert_eq!(
        wb.record_normalized_shortcut("zoom_in", "Viewport", "secondary-i", true),
        ShortcutRecordOutcome::Conflict {
            display: "⌘I".into(),
            canonical: "secondary-i".into(),
            target: ConflictTarget::Reserved("toggle_info"),
        }
    );

    // 4. Valid custom binding persists to `keymap.json` and updates formatted key hints.
    let bound =
        wb.record_normalized_shortcut("plugin:iris.guides:thirds", "Workspace", "alt-g", true);
    assert!(matches!(
        bound,
        ShortcutRecordOutcome::Bound {
            ref display,
            ref changes
        } if display == "⌥G" && changes.keymap_changed
    ));
    assert_eq!(
        Keymap::load_from(&keymap_file).plugin_bindings(),
        vec![("iris.guides", "thirds", "alt-g")]
    );

    // 5. Scheme switch & reset update effective keys across macOS and Windows display formats.
    assert_eq!(
        wb.key_hint_string("open_stream_url", true).as_deref(),
        Some("⌘U")
    );
    assert_eq!(
        wb.key_hint_string("open_stream_url", false).as_deref(),
        Some("Ctrl+U")
    );
    let scheme_changes = wb.set_keymap_scheme(KeymapScheme::MpvClassic);
    assert!(scheme_changes.keymap_changed);
    assert_eq!(wb.keymap().scheme, KeymapScheme::MpvClassic);

    wb.reset_shortcut_binding("plugin:iris.guides:thirds");
    assert!(wb.keymap().plugin_bindings().is_empty());

    wb.record_normalized_shortcut("toggle_mute", "Viewport", "alt-m", false);
    assert!(!wb.keymap().overrides.is_empty());
    wb.reset_all_shortcuts();
    assert!(wb.keymap().overrides.is_empty());

    // 6. OS window-lifecycle chords pass through the recorder on their native OS.
    for key in ["q", "w", "m", "h"] {
        assert!(matches!(
            wb.record_shortcut_keystroke(
                "toggle_pause",
                "Viewport",
                key,
                true,
                false,
                false,
                false,
                true
            ),
            ShortcutRecordOutcome::PassThroughReserved(_)
        ));
    }
    assert_eq!(
        wb.record_shortcut_keystroke(
            "toggle_pause",
            "Viewport",
            "f4",
            false,
            false,
            true,
            false,
            false
        ),
        ShortcutRecordOutcome::PassThroughReserved("os_close_window")
    );
    // Non-native combinations remain bindable (e.g. Ctrl+W on Windows).
    assert!(matches!(
        wb.record_shortcut_keystroke(
            "toggle_favorite",
            "Viewport",
            "w",
            false,
            true,
            false,
            false,
            false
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

    let blocked_file = dir.join("blocked-keymap.json");
    std::fs::write(&blocked_file, "{ broken").unwrap();
    let mut blocked_wb =
        WorkbenchController::new(Settings::default(), Keymap::load_from(&blocked_file));
    blocked_wb.set_resolved_locale(UiLocale::ZhHans);
    assert!(
        blocked_wb
            .import_keymap_json("{}")
            .unwrap_err()
            .contains("写入保护")
    );
    blocked_wb.set_resolved_locale(UiLocale::En);
    assert!(
        blocked_wb
            .import_keymap_json("{}")
            .unwrap_err()
            .contains("write-blocked")
    );

    // 8. Keymap disk-write failure returns localized error and preserves prior bindings.
    let io_fail_file = dir.join("io-fail-keymap.json");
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
    assert_eq!(io_wb.keymap().scheme, KeymapScheme::Iina);
}

#[test]
fn set_ui_and_mono_font_truncate_utf8_bytes_to_128_and_roundtrip_cjk() {
    let dir = TempWorkbenchDir::new("cjk-fonts");
    let settings_file = dir.join("settings.conf");
    let keymap_file = dir.join("keymap.json");
    let mut wb = StartupWorkbench::from_paths(settings_file.clone(), keymap_file).workbench;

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
