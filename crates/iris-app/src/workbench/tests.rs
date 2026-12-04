//! Headless unit tests for [`super::WorkbenchController`], `ChromeStyle` & appearance
//! defaults/reset, Fail-Closed `settings.conf` protection, `initial_window_size`,
//! and shortcut recording / conflict detection / scheme switching.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use iris_core::keymap::{ConflictTarget, Keymap, KeymapScheme};
use iris_core::settings::{
    ChromeStylePreference, DEFAULT_UI_FONT_SCALE, DEFAULT_WINDOW_SIZE, OsdAnchor, Settings, Side,
};

use super::{
    ShortcutRecordOutcome, StartupWorkbench, WorkbenchController, WorkbenchDomainChanges,
    initial_window_size,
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
}
