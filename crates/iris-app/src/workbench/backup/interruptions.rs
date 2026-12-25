//! Run the real restore and cold-start paths in separate processes. Exiting just
//! after rename skips Rust destructors and all in-memory rollback machinery.

use std::cell::RefCell;
use std::path::Path;
use std::process::Command;
use std::{fs, io};

use iris_core::backup::{BackupError, BackupSelection};
use iris_core::bookmarks::LocationStore;
use iris_core::keymap::KeymapScheme;
use iris_core::profile_restore::{checksum, journal_path, lock};
use iris_core::settings::{DockStyle, WindowFrame};

use super::tests::unique_dir;
use crate::workbench::{StartupWorkbench, WorkbenchController};

const ORIGINALS: [(&str, Option<&str>); 4] = [
    (
        "settings.conf",
        Some("# comment\r\nprivacy_mode = true\r\nwindow_frame = frameless\r\n"),
    ),
    ("keymap.json", None),
    (
        "locations.json",
        Some(r#"{ "bookmarks": [{"id":"old","name":"Old","uri":"file:///old"}] }"#),
    ),
    (
        "presets.json",
        Some(r#"[{"id":"old-desk","name":"Old","layout":{"window_frame":"frameless"}}]"#),
    ),
];

const BUNDLE: &[u8] = br#"{
    "schema_version":1, "app_version":"0.0.39",
    "sections":{
        "settings_conf":"theme_id = glacier\nprivacy_mode = false\n",
        "keymap_json":"{\"scheme\":\"iina\",\"overrides\":{}}",
        "bookmarks":[{"id":"new","name":"New","uri":"file:///new"}],
        "presets":[{"id":"new-desk","name":"New","layout":{"window_frame":"frameless","dock_style":"floating"}}]
    }
}"#;

const STEP: &str = "IRIS_TEST_RESTORE_STEP";
const INTERRUPTED: i32 = 91;

type Hook = Box<dyn Fn(&str, &Path) -> io::Result<()>>;

thread_local! {
    static HOOK: RefCell<Option<Hook>> = const { RefCell::new(None) };
}

pub(super) fn checkpoint(phase: &str, path: &Path) -> io::Result<()> {
    HOOK.with_borrow(|hook| match hook {
        Some(hook) => hook(phase, path),
        None => Ok(()),
    })
}

fn hook(f: impl Fn(&str, &Path) -> io::Result<()> + 'static) {
    HOOK.set(Some(Box::new(f)));
}

fn profile(dir: &Path) -> (WorkbenchController, LocationStore) {
    StartupWorkbench::from_paths(dir.join("settings.conf"), dir.join("keymap.json")).into_parts()
}

fn snapshot(dir: &Path) -> [Option<Vec<u8>>; 4] {
    ORIGINALS.map(|(name, _)| super::read_section(&dir.join(name)).unwrap())
}

fn journal(dir: &Path) -> std::path::PathBuf {
    journal_path(&dir.join("settings.conf"))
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
    let overrides = if step == "stale-overrides" {
        dir.join("overrides")
    } else {
        dir.to_owned()
    };
    let result = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", test, "--nocapture"])
        .env("IRIS_SETTINGS", dir.join("settings.conf"))
        .env("IRIS_KEYMAP", overrides.join("keymap.json"))
        .env("IRIS_PRESETS", overrides.join("presets.json"))
        .env("IRIS_TEST_RESTORE_DIR", dir)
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
    let dir = std::path::PathBuf::from(std::env::var_os("IRIS_TEST_RESTORE_DIR").unwrap());
    assert!(dir.starts_with(std::env::temp_dir()));
    assert!(
        dir.file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("iris-app-backup-")
    );
    assert_eq!(iris_core::settings::path(), Some(dir.join("settings.conf")));
    if step == "stale-overrides" {
        let overrides = dir.join("overrides");
        let keymap = overrides.join("keymap.json");
        let presets = overrides.join("presets.json");
        assert_eq!(iris_core::keymap::keymap_path().as_ref(), Some(&keymap));
        assert_eq!(iris_core::preset::presets_path().as_ref(), Some(&presets));
        assert!(iris_core::keymap::Keymap::load().save_to(&keymap).is_err());
        assert!(iris_core::preset::PresetManager::load().save().is_err());
        assert!(!keymap.exists() && !presets.exists());
        return;
    }
    assert_eq!(
        iris_core::keymap::keymap_path(),
        Some(dir.join("keymap.json"))
    );
    assert_eq!(
        iris_core::preset::presets_path(),
        Some(dir.join("presets.json"))
    );
    let stop = step.clone();
    hook(move |phase, path| {
        if (phase == "installed" && path.ends_with(&stop))
            || (phase == "install" && path.ends_with("settings.conf") && stop == "prepared")
            || (phase == "undo" && path.ends_with("locations.json") && stop == "recovering")
            || (phase == "committed" && stop == "committed")
        {
            std::process::exit(INTERRUPTED);
        }
        Ok(())
    });
    let startup = StartupWorkbench::load();
    if step == "restart-blocked" {
        assert!(
            startup.is_err(),
            "unsafe startup must not produce a workbench"
        );
        let (mut wb, mut locations) = profile(&dir);
        assert_blocked(&mut wb, &mut locations);
        return;
    }
    let (mut wb, mut locations) = startup.unwrap().into_parts();
    if step == "restart" {
        assert!(wb.write_blocked_configs().is_empty());
        assert!(wb.settings().privacy_mode);
        assert_eq!(wb.settings().window_frame, WindowFrame::Frameless);
        assert_ne!(wb.keymap().scheme, KeymapScheme::Iina);
        assert_eq!(locations.bookmarks[0].id, "old");
        assert!(wb.presets().get("old-desk").is_some());
        return;
    }
    if step == "restart-new" {
        assert!(wb.write_blocked_configs().is_empty());
        assert!(!wb.settings().privacy_mode);
        assert_eq!(wb.settings().theme_id, "glacier");
        assert_eq!(wb.keymap().scheme, KeymapScheme::Iina);
        assert_eq!(locations.bookmarks[0].id, "new");
        assert_eq!(
            wb.presets()
                .get("new-desk")
                .unwrap()
                .layout
                .as_ref()
                .unwrap()
                .dock_style,
            Some(DockStyle::Floating)
        );
        return;
    }
    assert_ne!(step, "recovering", "failed to reach the undo checkpoint");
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
            assert!(!journal(&dir).exists());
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

fn assert_blocked(wb: &mut WorkbenchController, loc: &mut LocationStore) {
    assert!(wb.is_settings_write_blocked());
    assert!(wb.keymap().is_write_blocked());
    assert!(wb.is_presets_write_blocked());
    assert!(loc.has_restore_conflict());
    assert!(wb.settings().privacy_mode);
    wb.set_theme_id("daylight");
    wb.persist_shutdown_baseline(None);
    wb.set_keymap_scheme(KeymapScheme::MpvClassic);
    assert!(wb.presets().save().is_err());
    loc.reload();
    assert!(loc.replace_bookmarks(Vec::new()).is_err());
    assert!(matches!(
        wb.import_profile_bundle_bytes(BUNDLE, BackupSelection::all(), loc),
        Err(BackupError::WriteBlocked(_))
    ));
}

#[test]
fn interrupted_preparation_undo_and_commit_each_have_one_restart_outcome() {
    for stop in ["prepared", "recovering", "committed"] {
        let dir = unique_dir("boundaries");
        seed(&dir);
        // Local path preferences are not portable backup sections.
        let rules = dir.join("folder-skips.json");
        let local_only =
            br#"{"version":1,"folders":{"/local-only":{"intro_seconds":5,"outro_seconds":3}}}"#;
        fs::write(&rules, local_only).unwrap();
        let before = snapshot(&dir);
        if stop == "recovering" {
            child(&dir, "presets.json", INTERRUPTED);
        }
        child(&dir, stop, INTERRUPTED);
        let after = snapshot(&dir);
        if stop == "committed" {
            assert!(!journal(&dir).exists());
            child(&dir, "restart-new", 0);
            assert_eq!(snapshot(&dir), after);
            let conf = fs::read_to_string(dir.join("settings.conf")).unwrap();
            assert!(conf.contains("theme_id = glacier"));
        } else {
            let marker = fs::read(journal(&dir)).unwrap();
            assert!(!String::from_utf8_lossy(&marker).contains("local-only"));
            if stop == "prepared" {
                assert_eq!(after, before);
            } else {
                assert_eq!(after[3], before[3]);
                assert_ne!(after[2], before[2]);
            }
            child(&dir, "restart", 0);
            assert_eq!(snapshot(&dir), before);
        }
        assert!(!journal(&dir).exists());
        assert_eq!(fs::read(&rules).unwrap(), local_only);
        fs::remove_dir_all(dir).unwrap();
    }
}

#[test]
fn failed_writes_restore_bytes_and_absence_without_committing_memory() {
    for (phase, name, kind) in [
        ("journal", "", io::ErrorKind::StorageFull),
        ("install", "settings.conf", io::ErrorKind::PermissionDenied),
        ("install", "keymap.json", io::ErrorKind::StorageFull),
        ("install", "locations.json", io::ErrorKind::PermissionDenied),
        ("install", "presets.json", io::ErrorKind::StorageFull),
    ] {
        let dir = unique_dir("failed-write");
        seed(&dir);
        let before = snapshot(&dir);
        let (mut wb, mut loc) = profile(&dir);
        hook(move |at, path| {
            if at == phase && (name.is_empty() || path.ends_with(name)) {
                return Err(kind.into());
            }
            Ok(())
        });
        let result = wb.import_profile_bundle_bytes(BUNDLE, BackupSelection::all(), &mut loc);
        HOOK.set(None);
        assert_eq!(
            result,
            Err(super::backup_io(kind.into())),
            "{phase}: {name}"
        );
        assert_eq!(snapshot(&dir), before);
        assert!(wb.settings().privacy_mode && wb.baseline_settings().privacy_mode);
        assert_eq!(loc.bookmarks[0].id, "old");
        assert!(wb.presets().get("old-desk").is_some());
        assert!(!journal(&dir).exists());
        wb.import_profile_bundle_bytes(BUNDLE, BackupSelection::all(), &mut loc)
            .unwrap();
        assert!(!journal(&dir).exists());
        fs::remove_dir_all(dir).unwrap();
    }
}

#[test]
fn failed_rollback_blocks_saves_before_sibling_broadcast_and_retries_on_restart() {
    let dir = unique_dir("failed-undo");
    seed(&dir);
    let before = snapshot(&dir);
    let (mut source, mut locations) = profile(&dir);
    let (mut peer, mut other_locations) = profile(&dir);
    hook(|phase, path| match phase {
        "install" if path.ends_with("presets.json") => Err(io::ErrorKind::StorageFull.into()),
        "undo" if path.ends_with("keymap.json") || path.ends_with("locations.json") => {
            Err(io::ErrorKind::PermissionDenied.into())
        }
        _ => Ok(()),
    });
    let result = source.import_profile_bundle_bytes(BUNDLE, BackupSelection::all(), &mut locations);
    HOOK.set(None);
    assert_eq!(
        result,
        Err(BackupError::RollbackIncomplete(vec![
            "locations.json",
            "keymap.json"
        ]))
    );
    let pending = snapshot(&dir);
    assert_ne!(pending[1], before[1]);
    assert_ne!(pending[2], before[2]);
    for i in [0, 3] {
        assert_eq!(pending[i], before[i]);
    }
    assert_blocked(&mut source, &mut locations);
    assert!(journal(&dir).is_file());

    // This stale peer has not received the source's guard snapshot yet.
    peer.set_theme_id("daylight");
    peer.persist_shutdown_baseline(None);
    assert!(peer.keymap().save_to(&dir.join("keymap.json")).is_err());
    assert!(peer.presets().save().is_err());
    assert!(other_locations.replace_bookmarks(Vec::new()).is_err());
    other_locations.reload();
    assert!(other_locations.has_restore_conflict());
    assert_eq!(other_locations.bookmarks[0].id, "old");
    assert!(LocationStore::load_from(&dir.join("locations.json")).has_restore_conflict());
    child(&dir, "stale-overrides", 0);
    assert_eq!(snapshot(&dir), pending);

    child(&dir, "restart", 0);
    assert_eq!(snapshot(&dir), before);
    assert!(!journal(&dir).exists());
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn foreign_edit_during_install_aborts_before_replacing_the_next_file() {
    let dir = unique_dir("raced-install");
    seed(&dir);
    let before = snapshot(&dir);
    let (mut wb, mut loc) = profile(&dir);
    hook(|phase, path| {
        if phase == "replace" && path.ends_with("keymap.json") {
            fs::write(path, b"{ }")?;
        }
        Ok(())
    });
    let result = wb.import_profile_bundle_bytes(BUNDLE, BackupSelection::all(), &mut loc);
    HOOK.set(None);
    assert_eq!(result, Err(BackupError::WriteBlocked(vec!["keymap.json"])));
    assert!(wb.keymap().is_write_blocked());
    assert_eq!(snapshot(&dir)[0], before[0]);
    assert_eq!(fs::read(dir.join("keymap.json")).unwrap(), b"{ }");
    assert!(!journal(&dir).exists());
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn unreadable_original_at_replace_blocks_stale_saves_after_path_repair() {
    let dir = unique_dir("unreadable-at-replace");
    seed(&dir);
    let before = snapshot(&dir);
    let (mut wb, mut loc) = profile(&dir);
    hook(|phase, path| {
        if phase == "replace" && path.ends_with("keymap.json") {
            fs::create_dir(path)?;
        }
        Ok(())
    });
    let result = wb.import_profile_bundle_bytes(BUNDLE, BackupSelection::all(), &mut loc);
    HOOK.set(None);
    assert_eq!(result, Err(BackupError::WriteBlocked(vec!["keymap.json"])));
    assert_eq!(wb.write_blocked_configs(), vec!["keymap.json"]);
    assert!(!journal(&dir).exists());

    let keymap = dir.join("keymap.json");
    fs::remove_dir(&keymap).unwrap();
    assert_eq!(snapshot(&dir), before);
    let edit = br#"{"scheme":"iina","overrides":{}}"#;
    fs::write(&keymap, edit).unwrap();
    assert!(wb.keymap().save_to(&keymap).is_err());
    assert_eq!(fs::read(&keymap).unwrap(), edit);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn restart_reverts_only_owned_files_and_protects_foreign_edits_across_retries() {
    let dir = unique_dir("raced-restart");
    seed(&dir);
    let before = snapshot(&dir);
    child(&dir, "presets.json", INTERRUPTED);
    let marker = fs::read(journal(&dir)).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(journal(&dir)).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
    let edited = b"{ \"bookmarks\": [], \"external\":true }";
    fs::write(dir.join("locations.json"), edited).unwrap();
    fs::remove_file(dir.join("settings.conf")).unwrap();
    for _ in 0..2 {
        child(&dir, "restart-blocked", 0);
        let current = snapshot(&dir);
        assert_eq!(current[0], None);
        assert_eq!(current[1], before[1]);
        assert_eq!(current[2].as_deref(), Some(edited.as_slice()));
        assert_eq!(current[3], before[3]);
        assert_eq!(fs::read(journal(&dir)).unwrap(), marker);
    }
    // Once the external conflict is resolved a fresh process can retire the record.
    seed(&dir);
    child(&dir, "restart", 0);
    assert!(!journal(&dir).exists());
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn corrupt_future_or_misbound_journals_never_authorize_a_write() {
    let dir = unique_dir("invalid-journal");
    seed(&dir);
    child(&dir, "keymap.json", INTERRUPTED);
    let pending = snapshot(&dir);
    let original = fs::read(journal(&dir)).unwrap();
    let mut damaged = original.clone();
    damaged[0] ^= 1;
    let mut doc: serde_json::Value =
        serde_json::from_slice(&original[..original.len() - 32]).unwrap();
    doc["version"] = 2.into();
    let mut future = serde_json::to_vec(&doc).unwrap();
    future.extend(checksum(&future));
    for invalid in [damaged, future, b"{".to_vec()] {
        fs::write(journal(&dir), &invalid).unwrap();
        let (mut wb, mut locations) = profile(&dir);
        assert_blocked(&mut wb, &mut locations);
        assert_eq!(snapshot(&dir), pending);
        assert_eq!(fs::read(journal(&dir)).unwrap(), invalid);
    }
    fs::write(journal(&dir), &original).unwrap();

    // Use a different keymap with exactly the installed bytes. Contents alone
    // are insufficient evidence of ownership after a profile override changes.
    let other = dir.join("other.json");
    fs::copy(dir.join("keymap.json"), &other).unwrap();
    let (mut wb, mut locations) =
        StartupWorkbench::from_paths(dir.join("settings.conf"), other.clone()).into_parts();
    assert_blocked(&mut wb, &mut locations);
    assert_eq!(snapshot(&dir), pending);
    assert_eq!(Some(fs::read(other).unwrap()), pending[1]);
    assert_eq!(fs::read(journal(&dir)).unwrap(), original);
    child(&dir, "restart", 0);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn live_restore_lock_serializes_only_this_profile() {
    let dir = unique_dir("locked");
    let other = unique_dir("unlocked");
    seed(&dir);
    let before = snapshot(&dir);
    let (mut wb, mut loc) = profile(&dir);
    let guard = lock(&dir.join("settings.conf")).unwrap();
    assert!(matches!(
        wb.import_profile_bundle_bytes(BUNDLE, BackupSelection::all(), &mut loc),
        Err(BackupError::Io(_))
    ));
    assert_eq!(snapshot(&dir), before);
    let (mut independent, mut bookmarks) = profile(&other);
    independent
        .import_profile_bundle_bytes(BUNDLE, BackupSelection::all(), &mut bookmarks)
        .unwrap();
    drop(guard);
    wb.import_profile_bundle_bytes(BUNDLE, BackupSelection::all(), &mut loc)
        .unwrap();
    assert_eq!(snapshot(&dir)[1], snapshot(&other)[1]);
    fs::remove_dir_all(dir).unwrap();
    fs::remove_dir_all(other).unwrap();
}

#[cfg(unix)]
#[test]
fn recovery_never_follows_journal_or_section_links_even_with_matching_bytes() {
    use std::os::unix::fs::symlink;
    let dir = unique_dir("links");
    seed(&dir);
    child(&dir, "keymap.json", INTERRUPTED);
    let installed = snapshot(&dir);
    let marker = journal(&dir);
    let keymap = dir.join("keymap.json");
    for file in [&marker, &keymap] {
        let target = dir.join("unrelated");
        fs::rename(file, &target).unwrap();
        let bytes = fs::read(&target).unwrap();
        symlink(&target, file).unwrap();
        child(&dir, "restart-blocked", 0);
        assert_eq!(fs::read_link(file).unwrap(), target);
        assert_eq!(fs::read(&target).unwrap(), bytes);
        fs::remove_file(file).unwrap();
        fs::rename(target, file).unwrap();
        if file == &marker {
            assert_eq!(snapshot(&dir), installed);
        }
    }
    child(&dir, "restart", 0);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn edit_while_undo_bytes_are_being_staged_is_not_overwritten() {
    let dir = unique_dir("late-edit");
    seed(&dir);
    child(&dir, "settings.conf", INTERRUPTED);
    let edit = "privacy_mode = true\nfuture_flag = independent\n";
    hook(move |phase, path| {
        if phase == "replace" && path.ends_with("settings.conf") {
            fs::write(path, edit)?;
        }
        Ok(())
    });
    let (mut wb, mut locations) = profile(&dir);
    HOOK.set(None);
    assert_blocked(&mut wb, &mut locations);
    assert_eq!(fs::read_to_string(dir.join("settings.conf")).unwrap(), edit);
    assert!(journal(&dir).is_file());
    fs::remove_dir_all(dir).unwrap();
}

#[cfg(windows)]
#[test]
fn windows_readable_but_delete_locked_last_section_rolls_back_prior_writes() {
    use std::os::windows::fs::OpenOptionsExt;
    let dir = unique_dir("sharing-violation");
    seed(&dir);
    let before = snapshot(&dir);
    let (mut wb, mut loc) = profile(&dir);
    // FILE_SHARE_READ lets validation and snapshot reads succeed, but denies
    // the rename that would replace this file until the handle is closed.
    let held = fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(dir.join("presets.json"))
        .unwrap();
    let result = wb.import_profile_bundle_bytes(BUNDLE, BackupSelection::all(), &mut loc);
    assert!(matches!(result, Err(BackupError::Io(_))));
    assert_eq!(snapshot(&dir), before);
    assert!(!journal(&dir).exists());
    drop(held);
    wb.import_profile_bundle_bytes(BUNDLE, BackupSelection::all(), &mut loc)
        .unwrap();
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn startup_rejects_a_partial_profile_before_loading_any_policy() {
    let dir = unique_dir("startup-policy");
    seed(&dir);
    child(&dir, "presets.json", INTERRUPTED);
    fs::write(journal(&dir), b"damaged").unwrap();
    let pending = snapshot(&dir);
    child(&dir, "restart-blocked", 0);
    let (wb, locations) = profile(&dir);
    assert_ne!(wb.settings().theme_id, "glacier");
    assert_eq!(
        wb.settings().auto_update,
        iris_core::settings::AutoUpdateMode::Off
    );
    assert_ne!(wb.keymap().scheme, KeymapScheme::Iina);
    assert!(wb.presets().get("new-desk").is_none());
    assert!(locations.bookmarks.is_empty());
    assert_eq!(snapshot(&dir), pending);
    assert_eq!(fs::read(journal(&dir)).unwrap(), b"damaged");
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn startup_excludes_a_restore_even_before_its_journal_is_written() {
    let dir = unique_dir("startup-lock");
    seed(&dir);
    let settings = dir.join("settings.conf");
    let guard = lock(&settings).unwrap();
    assert!(!journal(&dir).exists());
    child(&dir, "restart-blocked", 0);
    drop(guard);
    let startup = StartupWorkbench::from_paths(settings, dir.join("keymap.json"));
    fs::write(dir.join("locations.json"), b"{}").unwrap();
    let (wb, locations) = startup.into_parts();
    assert!(wb.write_blocked_configs().is_empty());
    assert_eq!(locations.bookmarks[0].id, "old");
    fs::remove_dir_all(dir).unwrap();
}

#[cfg(unix)]
#[test]
fn startup_reads_a_read_only_profile_and_recovers_unusual_paths() {
    use std::os::unix::fs::PermissionsExt;
    let base = unique_dir("opaque");
    let mut name = base.file_name().unwrap().to_owned();
    // APFS rejects invalid UTF-8 at rename. Exercise a decomposed Unicode
    // component there and retain byte-opaque paths on other Unix systems.
    #[cfg(target_os = "macos")]
    name.push(" 资料 e\u{301}");
    #[cfg(not(target_os = "macos"))]
    {
        use std::os::unix::ffi::OsStrExt;
        name.push(std::ffi::OsStr::from_bytes(b"\xff"));
    }
    let dir = base.with_file_name(name);
    fs::rename(&base, &dir).unwrap();
    seed(&dir);
    let before = snapshot(&dir);
    let mode = fs::metadata(&dir).unwrap().permissions();
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o555)).unwrap();
    child(&dir, "restart", 0);
    fs::set_permissions(&dir, mode).unwrap();
    child(&dir, "locations.json", INTERRUPTED);
    child(&dir, "restart", 0);
    assert_eq!(snapshot(&dir), before);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn restore_checks_unchanged_selected_sections_without_replacing_them() {
    let dir = unique_dir("unchanged");
    seed(&dir);
    let keymap = dir.join("keymap.json");
    let mut exact = iris_core::keymap::Keymap::default();
    exact.set_scheme(KeymapScheme::Iina);
    fs::write(&keymap, exact.export_json().unwrap()).unwrap();
    let mut expected = snapshot(&dir);
    let (mut wb, mut loc) = profile(&dir);
    let edit = br#"{"scheme":"mpv","overrides":{}}"#;
    hook(move |phase, path| {
        if phase == "installed" && path.ends_with("settings.conf") {
            fs::write(&keymap, edit)?;
        }
        assert!(
            !path.ends_with("keymap.json"),
            "no install or undo for this file"
        );
        Ok(())
    });
    let result = wb.import_profile_bundle_bytes(BUNDLE, BackupSelection::all(), &mut loc);
    HOOK.set(None);
    assert_eq!(result, Err(BackupError::WriteBlocked(vec!["keymap.json"])));
    assert!(wb.keymap().is_write_blocked());
    assert!(wb.settings().privacy_mode);
    expected[1] = Some(edit.to_vec());
    assert_eq!(snapshot(&dir), expected);
    assert!(!journal(&dir).exists());
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn recovery_protects_an_oversized_replacement_without_loading_it() {
    let dir = unique_dir("oversized");
    seed(&dir);
    child(&dir, "keymap.json", INTERRUPTED);
    let keymap = dir.join("keymap.json");
    let len = super::MAX_RESTORE_BYTES as u64 + 1;
    fs::File::create(&keymap).unwrap().set_len(len).unwrap();
    let record = fs::read(journal(&dir)).unwrap();
    child(&dir, "restart-blocked", 0);
    assert_eq!(fs::metadata(&keymap).unwrap().len(), len);
    assert_eq!(fs::read(journal(&dir)).unwrap(), record);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn expanded_keymap_cannot_commit_any_section_of_a_restore() {
    let dir = unique_dir("expanded-keymap");
    seed(&dir);
    let before = snapshot(&dir);
    let (mut wb, mut loc) = profile(&dir);
    let bindings = (0..16_000)
        .map(|n| (format!("act{n}"), "a"))
        .collect::<std::collections::BTreeMap<_, _>>();
    let compact = serde_json::json!({"scheme": "iris_default", "overrides": bindings}).to_string();
    assert!(compact.len() < 256 * 1024);
    let mut bundle: serde_json::Value = serde_json::from_slice(BUNDLE).unwrap();
    bundle["sections"]["keymap_json"] = compact.into();
    let bytes = serde_json::to_vec(&bundle).unwrap();
    assert!(
        wb.import_profile_bundle_bytes(&bytes, BackupSelection::all(), &mut loc)
            .is_err()
    );
    assert_eq!(snapshot(&dir), before);
    assert!(wb.write_blocked_configs().is_empty());
    assert!(wb.keymap().overrides.is_empty());
    assert!(wb.settings().privacy_mode);
    assert_eq!(loc.bookmarks[0].id, "old");
    assert!(!journal(&dir).exists());
    fs::remove_dir_all(dir).unwrap();
}
