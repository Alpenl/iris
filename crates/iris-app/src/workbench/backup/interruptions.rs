//! Run the real restore and cold-start paths in separate processes. Exiting just
//! after rename skips Rust destructors and all in-memory rollback machinery.

use std::cell::Cell;
use std::fs;
use std::path::Path;
use std::process::Command;

use iris_core::backup::BackupSelection;
use iris_core::bookmarks::LocationStore;
use iris_core::keymap::KeymapScheme;
use iris_core::settings::WindowFrame;

use super::tests::unique_dir;
use crate::workbench::StartupWorkbench;

const ORIGINALS: [(&str, Option<&str>); 4] = [
    (
        "settings.conf",
        Some(
            "# comment\r\nprivacy_mode = true\r\nfuture_flag = keep\r\nchrome_style = minimal\r\n",
        ),
    ),
    ("keymap.json", None),
    (
        "locations.json",
        Some(
            r#"{ "bookmarks": [{"id":"old","name":"Old","uri":"webdav://nas/old"}], "future": 42 }"#,
        ),
    ),
    (
        "presets.json",
        Some(r#"[{"id":"old-desk","name":"Old","layout":{"hide_titlebar":true}}]"#),
    ),
];

const BUNDLE: &[u8] = br#"{
    "schema_version":1, "app_version":"0.0.30",
    "sections":{
        "settings_conf":"theme_id = nord\nprivacy_mode = false\n",
        "keymap_json":"{\"scheme\":\"iina\",\"overrides\":{}}",
        "bookmarks":[{"id":"new","name":"New","uri":"file:///new"}],
        "presets":[{"id":"new-desk","name":"New","layout":{"chrome_style":"floating"}}]
    }
}"#;

const STEP: &str = "IRIS_TEST_RESTORE_STEP";
const INTERRUPTED: i32 = 91;

thread_local! {
    static STOP: Cell<Option<&'static str>> = const { Cell::new(None) };
}

pub(super) fn after_install(name: &str) {
    if STOP.get() == Some(name) {
        std::process::exit(INTERRUPTED);
    }
}

fn seed(dir: &Path) {
    for (name, original) in ORIGINALS {
        if let Some(bytes) = original {
            fs::write(dir.join(name), bytes).unwrap();
        }
    }
}

fn child(dir: &Path, step: &str, expected: i32) {
    let (_, test) = concat!(module_path!(), "::restore_worker")
        .split_once("::")
        .unwrap();
    let result = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", test, "--nocapture"])
        .env("IRIS_SETTINGS", dir.join("settings.conf"))
        .env("IRIS_KEYMAP", dir.join("keymap.json"))
        .env("IRIS_PRESETS", dir.join("presets.json"))
        .env(STEP, step)
        .output()
        .unwrap();
    assert_eq!(
        result.status.code(),
        Some(expected),
        "{step}: {} {}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
}

#[test]
fn restore_worker() {
    let Ok(step) = std::env::var(STEP) else {
        return;
    };
    let startup = StartupWorkbench::load();
    let mut locations = LocationStore::load();
    let mut wb = startup.into_workbench(&mut locations);
    if step == "restart" {
        assert!(wb.write_blocked_configs().is_empty());
        assert!(wb.settings().privacy_mode);
        assert_eq!(wb.settings().window_frame, WindowFrame::Frameless);
        assert_ne!(wb.keymap().scheme, KeymapScheme::Iina);
        assert_eq!(locations.bookmarks[0].id, "old");
        assert!(wb.presets().get("old-desk").is_some());
        return;
    }
    STOP.set(Some(
        ORIGINALS.iter().find(|(name, _)| *name == step).unwrap().0,
    ));
    wb.import_profile_bundle_bytes(BUNDLE, BackupSelection::all(), &mut locations)
        .unwrap();
    panic!("restore did not reach the requested interruption point");
}

#[test]
fn interrupted_restore_recovers_before_loading_the_profile() {
    for (index, (stop, _)) in ORIGINALS.iter().enumerate() {
        let dir = unique_dir("interrupted");
        seed(&dir);
        child(&dir, stop, INTERRUPTED);
        for (i, (name, original)) in ORIGINALS.iter().enumerate() {
            let current = fs::read(dir.join(name)).ok();
            assert_eq!(
                current.as_deref() != original.map(str::as_bytes),
                i <= index,
                "{stop} / {name}"
            );
        }
        for _ in 0..2 {
            child(&dir, "restart", 0);
            for (name, original) in ORIGINALS {
                assert_eq!(
                    fs::read(dir.join(name)).ok().as_deref(),
                    original.map(str::as_bytes),
                    "{stop} / {name}"
                );
            }
        }
        fs::remove_dir_all(dir).unwrap();
    }
}
