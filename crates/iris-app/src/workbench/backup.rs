//! Headless portable configuration backup/restore orchestration on [`WorkbenchController`].
//!
//! Covers settings, keymap, bookmarks and presets with
//! full pre-validation and Fail-Closed `write_blocked` checks across ALL targeted stores
//! BEFORE mutating any in-memory or on-disk configuration.

use std::io;
use std::path::{Path, PathBuf};

use iris_core::backup::{
    BackupError, BackupSelection, BackupSummary, ValidatedBundle, export_profile_bundle,
    inspect_selected_backup, serialize_profile_bundle,
};
use iris_core::bookmarks::{LocationStore, PinnedBookmark};
use iris_core::fs_util;
use iris_core::profile_restore::Original;

use super::{WorkbenchController, WorkbenchDomainChanges};

mod recovery;
pub(super) use recovery::recover_before_load;

const MAX_RESTORE_BYTES: usize = 16 << 20;

/// Roll back only files actually installed by this restore. A parsed model loses
/// comments, future fields, and the distinction between defaults and no file.
struct SectionWrite {
    name: &'static str,
    path: PathBuf,
    original: Option<Original>,
    installed: Vec<u8>,
}

impl SectionWrite {
    fn original_bytes(&self) -> Option<&[u8]> {
        self.original.as_ref().map(|(bytes, _)| bytes.as_slice())
    }

    fn changed(&self) -> bool {
        self.original_bytes() != Some(self.installed.as_slice())
    }
}

fn backup_io(err: io::Error) -> BackupError {
    BackupError::Io(err.to_string())
}

fn read_section(path: &Path) -> io::Result<Option<Vec<u8>>> {
    fs_util::read_regular_file_bounded(path, MAX_RESTORE_BYTES)
}

fn prepare_section(
    staged: &mut Vec<SectionWrite>,
    name: &'static str,
    path: Option<PathBuf>,
    encode: impl FnOnce(Option<&str>) -> io::Result<String>,
) -> Result<(), BackupError> {
    let Some(path) = path else { return Ok(()) };
    // An unreadable original may still be replaceable by rename. Protect it
    // from later saves, including in siblings, even if the recheck failed.
    let read_original = || {
        fs_util::read_stamped_file_bounded(&path, MAX_RESTORE_BYTES).map_err(|err| {
            log::warn!("cannot read {name} for backup restore: {:?}", err.kind());
            BackupError::WriteBlocked(vec![name])
        })
    };
    let original = read_original()?;
    let previous = original
        .as_ref()
        .map(|(bytes, _)| std::str::from_utf8(bytes))
        .transpose()
        .map_err(|_| BackupError::WriteBlocked(vec![name]))?;
    // Retain the exact payload sent to atomic_write. Reading it back after
    // rename could mistake a different writer's edit for our installation.
    let installed = encode(previous)
        .map_err(|err| {
            if err.kind() == io::ErrorKind::InvalidData {
                BackupError::WriteBlocked(vec![name])
            } else {
                backup_io(err)
            }
        })?
        .into_bytes();
    if read_original()? != original {
        return Err(BackupError::WriteBlocked(vec![name]));
    }
    // Even if the bytes already match, the model is about to adopt this
    // section. Verify it again at commit without rewriting or rolling it back.
    staged.push(SectionWrite {
        name,
        path,
        original,
        installed,
    });
    Ok(())
}

/// Result of restoring a validated portable configuration backup bundle.
#[derive(Clone, Debug, PartialEq)]
pub struct BackupImportOutcome {
    pub summary: BackupSummary,
    pub workbench: WorkbenchDomainChanges,
    pub settings_changed: bool,
    pub bookmarks_changed: bool,
    pub presets_changed: bool,
}

impl WorkbenchController {
    fn block_failed_restore(&mut self, locations: &mut LocationStore, cause: &BackupError) {
        let blocked = match cause {
            BackupError::WriteBlocked(files) => files.as_slice(),
            // No window may replace even an already reverted file while
            // it remains part of an unresolved journal.
            BackupError::RollbackIncomplete(_) => &recovery::NAMES,
            _ => &[],
        };
        self.block_profile_writes(locations, blocked);
    }

    pub(crate) fn block_profile_writes(&mut self, locations: &mut LocationStore, files: &[&str]) {
        for &name in files {
            match name {
                "settings.conf" => self.preset_rt.block_settings_writes(),
                "keymap.json" => self.keymap.block_writes(),
                "locations.json" => locations.block_writes(),
                "presets.json" => self.presets.block_writes(),
                _ => {}
            }
        }
    }

    fn restore_targets(&self, locations: &LocationStore) -> [Option<PathBuf>; 4] {
        [
            self.preset_rt.settings_path().map(Path::to_owned),
            self.keymap.persistence_path(),
            locations.persistence_path(),
            self.presets.persistence_path(),
        ]
    }

    /// Exports selected user configuration sections into a portable UTF-8 JSON backup bundle.
    pub fn export_profile_bundle_json(
        &self,
        app_version: &str,
        selection: BackupSelection,
        bookmarks: &[PinnedBookmark],
    ) -> Result<String, BackupError> {
        let blocked = self.blocked_profile_sections(selection);
        if !blocked.is_empty() {
            return Err(BackupError::WriteBlocked(blocked));
        }
        let bundle = export_profile_bundle(
            app_version,
            selection,
            self.preset_rt.baseline(),
            &self.keymap,
            bookmarks,
            self.presets.list(),
        )?;
        serialize_profile_bundle(&bundle)
    }

    /// Commits in-memory changes only after all selected writes succeed.
    /// Files are replaced individually; report any incomplete rollback to the caller.
    ///
    /// Guarantees Fail-Closed refusal: if ANY store targeted by `selection` and present in the
    /// bundle is `write_blocked`, returns `Err` without modifying any in-memory or on-disk state.
    pub fn import_profile_bundle_bytes(
        &mut self,
        bytes: &[u8],
        selection: BackupSelection,
        locations: &mut LocationStore,
    ) -> Result<BackupImportOutcome, BackupError> {
        if !selection.any() {
            return Err(BackupError::EmptyBundle);
        }
        let ValidatedBundle {
            settings: mut next_settings,
            keymap,
            bookmarks,
            presets,
            summary,
            ..
        } = inspect_selected_backup(bytes, selection)?;

        // Fail-Closed check across ALL targeted stores BEFORE any mutation.
        let mut blocked = self.blocked_profile_sections(BackupSelection {
            settings: next_settings.is_some(),
            keymap: keymap.is_some(),
            bookmarks: bookmarks.is_some(),
            presets: presets.is_some(),
        });
        if bookmarks.is_some() && locations.is_write_blocked() {
            blocked.push("locations.json");
        }
        if !blocked.is_empty() {
            return Err(BackupError::WriteBlocked(blocked));
        }

        let staged_keymap = keymap.map(|validated| {
            let mut candidate = self.keymap.clone();
            candidate.scheme = validated.scheme;
            candidate.overrides = validated.overrides;
            candidate.extra_bindings = validated.extra_bindings;
            candidate
        });
        let staged_locations = bookmarks.map(|bookmarks| {
            let mut candidate = locations.clone();
            candidate.bookmarks = bookmarks;
            candidate
        });
        let staged_presets = presets
            .map(|items| self.presets.with_custom_presets(items))
            .transpose()
            .map_err(BackupError::InvalidPresets)?;

        // A selected destination can alias an unselected store, even before
        // that store has created its first file.
        let paths = self.restore_targets(locations);
        let [settings_path, keymap_path, locations_path, presets_path] = &paths;
        let mut staged = Vec::new();
        let result = (|| {
            if let Some(s) = &mut next_settings {
                // Restoring a profile must never opt this installation into sharing.
                // A pending opt-out may exist only in memory, a newer one only on disk.
                s.telemetry_enabled = self.settings.telemetry_enabled;
                s.telemetry_errors = self.settings.telemetry_errors;
                prepare_section(
                    &mut staged,
                    "settings.conf",
                    settings_path.clone(),
                    |previous| {
                        let text = previous.unwrap_or_default();
                        let installed = iris_core::settings::Settings::parse_conf_text(text)
                            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
                        s.telemetry_enabled &= installed.telemetry_enabled;
                        s.telemetry_errors &= installed.telemetry_errors;
                        s.to_conf_text_preserving(text)
                    },
                )?;
            }
            if let Some(km) = &staged_keymap {
                prepare_section(
                    &mut staged,
                    "keymap.json",
                    keymap_path.clone(),
                    |previous| km.to_persisted_json(previous),
                )?;
            }
            if let Some(loc) = &staged_locations {
                prepare_section(
                    &mut staged,
                    "locations.json",
                    locations_path.clone(),
                    |previous| loc.to_persisted_json(previous),
                )?;
            }
            if let Some(mgr) = &staged_presets {
                prepare_section(
                    &mut staged,
                    "presets.json",
                    presets_path.clone(),
                    |previous| mgr.to_persisted_json(previous),
                )?;
            }
            recovery::install(&paths, &staged)
        })();
        result.inspect_err(|cause| self.block_failed_restore(locations, cause))?;

        let mut changes = if let Some(settings) = next_settings {
            let changes = self.adopt_imported_settings(settings);
            self.preset_rt.reset_baseline_from_import(&self.settings);
            changes
        } else {
            WorkbenchDomainChanges::changed()
        };
        if let Some(km) = staged_keymap {
            self.keymap = km;
            changes.keymap_changed = true;
        }
        if let Some(loc) = staged_locations {
            *locations = loc;
        }
        if let Some(mgr) = staged_presets {
            self.replace_presets(mgr);
        }

        Ok(BackupImportOutcome {
            settings_changed: summary.has_settings,
            bookmarks_changed: summary.bookmark_count.is_some(),
            presets_changed: summary.preset_count.is_some(),
            summary,
            workbench: changes,
        })
    }
}

#[cfg(test)]
mod interruptions;

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use iris_core::backup::{BackupError, BackupSelection};
    use iris_core::bookmarks::{LocationStore, PinnedBookmark};
    use iris_core::keymap::KeymapScheme;
    use iris_core::media_uri::MediaUri;
    use iris_core::settings::WindowFrame;

    use crate::workbench::StartupWorkbench;

    pub(super) fn unique_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "iris-app-backup-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    const RESTORE_ALL: &[u8] = br#"{
        "schema_version":1, "app_version":"1", "sections":{
            "settings_conf":"seek_step = 18\n",
            "keymap_json":"{\"scheme\":\"iina\",\"overrides\":{}}",
            "bookmarks":[], "presets":[]
        }
    }"#;

    #[test]
    fn partial_restore_cannot_claim_a_sibling_store_or_a_control_file() {
        let dir = unique_dir("restore-alias");
        let settings = dir.join("settings.conf");
        std::fs::create_dir(dir.join("keys")).unwrap();
        for name in [
            "locations.json",
            "keys/../locations.json",
            "queue.json",
            "portable-import.json",
            ".iris-portable-import",
            ".iris-profile-restore",
            #[cfg(any(target_os = "macos", windows))]
            "LOCATIONS.JSON",
        ] {
            let keymap = dir.join(name);
            let open =
                || StartupWorkbench::from_paths(settings.clone(), keymap.clone()).into_parts();
            let (mut wb, mut loc) = open();
            assert!(wb.write_blocked_configs().is_empty());
            let result =
                wb.import_profile_bundle_bytes(RESTORE_ALL, BackupSelection::default(), &mut loc);
            assert!(
                matches!(result, Err(BackupError::WriteBlocked(_))),
                "{name}"
            );
            assert!(wb.keymap().is_write_blocked());
            assert!(!wb.is_settings_write_blocked());
            assert!(!settings.exists() && !keymap.exists());
            let (reopened, bookmarks) = open();
            assert!(reopened.write_blocked_configs().is_empty());
            assert!(!bookmarks.is_write_blocked());
        }
        // An unselected collision must not block an independent settings restore.
        let selection = BackupSelection {
            keymap: false,
            presets: false,
            ..Default::default()
        };
        for omitted in ["locations.json", "keys/.."] {
            let (mut wb, mut loc) =
                StartupWorkbench::from_paths(settings.clone(), dir.join(omitted)).into_parts();
            let blocked = wb.keymap().is_write_blocked();
            let restored = wb
                .import_profile_bundle_bytes(RESTORE_ALL, selection, &mut loc)
                .unwrap();
            assert!(restored.settings_changed);
            assert_eq!(restored.summary.keymap_override_count, None);
            assert_eq!(wb.settings().seek_step, 18.);
            assert_eq!(wb.keymap().is_write_blocked(), blocked);
            assert!(!dir.join("locations.json").exists());
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn partial_restore_leaves_unselected_file_slots_and_their_locks_free() {
        let dir = unique_dir("restore-parents");
        let open = |keys: &str, sets: &str| {
            StartupWorkbench::from_paths_with_presets(
                dir.join("settings.conf"),
                dir.join(keys),
                dir.join(sets),
            )
            .into_parts()
        };
        let selection = BackupSelection {
            settings: false,
            presets: false,
            ..Default::default()
        };
        for (keys, sets) in [
            ("queue.json/keys", "sets"),
            ("nested/sets/keys", "nested/sets"),
            ("nested/keys", "nested/keys/sets"),
            ("nested/.iris-profile-restore.lock/keys", "nested/sets"),
        ] {
            let (mut wb, mut loc) = open(keys, sets);
            let result = wb.import_profile_bundle_bytes(RESTORE_ALL, selection, &mut loc);
            assert!(
                matches!(result, Err(BackupError::WriteBlocked(_))),
                "{keys}"
            );
            assert!(!dir.join("queue.json").exists() && !dir.join("nested").exists());
            assert!(open(keys, sets).0.write_blocked_configs().is_empty());
        }
        let keys = "nested/queue.json/keys";
        let sets = "other/keys";
        let (mut wb, mut loc) = open(keys, sets);
        wb.import_profile_bundle_bytes(RESTORE_ALL, selection, &mut loc)
            .unwrap();
        assert_eq!(open(keys, sets).0.keymap().scheme, KeymapScheme::Iina);
        assert!(!dir.join("other").exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn override_locks_and_unfinished_restores_protect_install_and_restart() {
        use iris_core::profile_restore::{Entry, encode_journal, journal_path, lock};
        use std::fs;

        let dir = unique_dir("override-recovery");
        let settings = dir.join("settings.conf");
        let nested = dir.join("overrides");
        fs::create_dir_all(nested.join("inner")).unwrap();
        let keymap = nested.join("keymap.json");
        let presets = nested.join("inner/../presets.json");
        let original = br#"{"scheme":"iina","overrides":{"toggle_pause":"ctrl-alt-k"}}"#;
        let staged = br#"{"scheme":"iina","overrides":{"toggle_pause":"ctrl-alt-v"}}"#;
        fs::write(&keymap, original).unwrap();
        let open = || {
            StartupWorkbench::from_paths_with_presets(
                settings.clone(),
                keymap.clone(),
                presets.clone(),
            )
            .into_parts()
        };
        let (mut wb, mut loc) = open();
        let held = lock(&keymap).unwrap();
        let result = wb.import_profile_bundle_bytes(RESTORE_ALL, BackupSelection::all(), &mut loc);
        assert!(matches!(result, Err(BackupError::Io(_))));
        assert!(wb.write_blocked_configs().is_empty());
        assert_eq!(fs::read(&keymap).unwrap(), original);
        assert!(!settings.exists() && !presets.exists());
        drop(held);

        // Both a nested restore and the outer one can legitimately target this file.
        let entry = Entry::capture(&keymap, Some(original), staged).unwrap();
        let bytes =
            encode_journal([None, Some(entry), None, None], super::MAX_RESTORE_BYTES).unwrap();
        let foreign = journal_path(&keymap);
        let own = journal_path(&settings);
        fs::write(&foreign, &bytes).unwrap();
        fs::write(&keymap, staged).unwrap();
        let result = wb.import_profile_bundle_bytes(RESTORE_ALL, BackupSelection::all(), &mut loc);
        assert_eq!(
            result,
            Err(BackupError::WriteBlocked(vec![
                "keymap.json",
                "presets.json"
            ]))
        );
        assert!(wb.keymap().is_write_blocked());
        assert!(wb.is_presets_write_blocked());
        assert_eq!(fs::read(&foreign).unwrap(), bytes);
        assert_eq!(fs::read(&keymap).unwrap(), staged);
        assert!(!settings.exists() && !own.exists());

        // Recovery must also stop before undoing a still-owned external edit.
        fs::write(&own, &bytes).unwrap();
        assert!(open().0.is_settings_write_blocked());
        assert_eq!(fs::read(&keymap).unwrap(), staged);
        assert_eq!(fs::read(&own).unwrap(), bytes);
        let nested_wb =
            StartupWorkbench::from_paths(nested.join("settings.conf"), keymap.clone()).workbench;
        assert!(!nested_wb.keymap().is_write_blocked());
        assert_eq!(fs::read(&keymap).unwrap(), original);
        assert!(!foreign.exists());

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&own, &foreign).unwrap();
            assert!(open().0.is_settings_write_blocked());
            assert_eq!(fs::read(&own).unwrap(), bytes);
            fs::remove_file(&foreign).unwrap();
        }
        let (mut wb, mut loc) = open();
        assert!(wb.write_blocked_configs().is_empty());
        assert!(!own.exists());
        let restored = wb
            .import_profile_bundle_bytes(RESTORE_ALL, BackupSelection::all(), &mut loc)
            .unwrap();
        assert_eq!(restored.summary.bookmark_count, Some(0));
        assert_eq!(restored.summary.preset_count, Some(0));
        assert_eq!(restored.summary.keymap_override_count, Some(0));
        assert!(restored.presets_changed && restored.bookmarks_changed);
        assert_eq!(open().0.settings().seek_step, 18.);
        fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn missing_unicode_overrides_cannot_claim_the_same_apfs_filename() {
        let dir = unique_dir("restore-unicode");
        let settings = dir.join("settings.conf");
        let keys = dir.join("café.json");
        let open = |preset_name: &str| {
            StartupWorkbench::from_paths_with_presets(
                settings.clone(),
                keys.clone(),
                dir.join(preset_name),
            )
            .into_parts()
        };

        // APFS aliases the composed and decomposed é before either file exists.
        let (mut wb, mut loc) = open("cafe\u{301}.json");
        let selection = BackupSelection {
            presets: false,
            ..Default::default()
        };
        assert_eq!(
            wb.import_profile_bundle_bytes(RESTORE_ALL, selection, &mut loc),
            Err(BackupError::WriteBlocked(vec![
                "keymap.json",
                "presets.json"
            ]))
        );
        assert!(!keys.exists() && !settings.exists());

        // An unaccented e identifies a different file. Both sections must survive reopening.
        let (mut wb, mut loc) = open("cafe.json");
        wb.import_profile_bundle_bytes(RESTORE_ALL, BackupSelection::default(), &mut loc)
            .unwrap();
        assert!(keys.is_file() && dir.join("cafe.json").is_file());
        let (reopened, _) = open("cafe.json");
        assert!(reopened.write_blocked_configs().is_empty());
        assert_eq!(reopened.keymap().scheme, KeymapScheme::Iina);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn layout_records_use_stable_sidebar_ids_across_save_export_and_restore() {
        use iris_core::catalog::SidebarMode;

        let src = unique_dir("preset-layout-source");
        let dst = unique_dir("preset-layout-destination");
        let open = |dir: &std::path::Path| {
            StartupWorkbench::from_paths(dir.join("settings.conf"), dir.join("keymap.json"))
                .workbench
        };
        let layouts = r#"[
            {"id":"desk","name":"Desk","layout":{"dock_style":"standard","sidebar_mode":"files"}},
            {"id":"cinema-list","name":"List","layout":{"dock_style":"floating","sidebar_mode":"queue"}}
        ]"#;
        std::fs::write(src.join("presets.json"), layouts).unwrap();
        let source = open(&src);
        assert!(!source.is_presets_write_blocked());
        assert_eq!(source.presets().custom_presets().len(), 2);
        let json = source
            .export_profile_bundle_json("1", BackupSelection::default(), &[])
            .unwrap();
        let mut target = open(&dst);
        let mut locations = LocationStore::load_from(&dst.join("locations.json"));
        let restored = target
            .import_profile_bundle_bytes(
                json.as_bytes(),
                BackupSelection::default(),
                &mut locations,
            )
            .unwrap();
        assert_eq!(restored.summary.preset_count, Some(2));
        let reopened = open(&dst);
        for (id, mode) in [
            ("desk", SidebarMode::Browse),
            ("cinema-list", SidebarMode::Playlist),
        ] {
            let layout = reopened.presets().get(id).unwrap().layout.as_ref().unwrap();
            assert_eq!(layout.sidebar_mode, Some(mode));
        }
        assert_eq!(
            std::fs::read_to_string(src.join("presets.json")).unwrap(),
            layouts
        );
        std::fs::remove_dir_all(src).unwrap();
        std::fs::remove_dir_all(dst).unwrap();
    }

    #[test]
    fn incomplete_preset_files_are_read_only_and_never_exported_as_a_replacement() {
        let dir = unique_dir("preset-protected");
        let file = dir.join("presets.json");
        let open = || {
            StartupWorkbench::from_paths(dir.join("settings.conf"), dir.join("keymap.json"))
                .workbench
        };
        let mut locations = LocationStore::load_from(&dir.join("locations.json"));
        let without_presets = BackupSelection {
            presets: false,
            ..Default::default()
        };
        let mixed = r#"[
            {"id":"bad","name":"Bad","layout":{"dock_style":"unsupported"}},
            {"id":"desk","name":"Desk","layout":{"sidebar_mode":"files"}}
        ]"#;
        for original in ["{ broken", mixed] {
            std::fs::write(&file, original).unwrap();
            let wb = open();
            assert!(wb.is_presets_write_blocked());
            assert_eq!(wb.presets().get("desk").is_some(), original == mixed);
            assert_eq!(
                wb.export_profile_bundle_json("1", BackupSelection::default(), &[]),
                Err(BackupError::WriteBlocked(vec!["presets.json"]))
            );
            let partial = wb
                .export_profile_bundle_json("1", without_presets, &[])
                .unwrap();
            let selected = iris_core::backup::inspect_backup_bundle(partial.as_bytes()).unwrap();
            assert!(selected.presets.is_none());
            assert!(selected.settings.is_some());
            assert!(wb.presets().save().is_err());
            assert_eq!(std::fs::read_to_string(&file).unwrap(), original);
        }
        let target = r#"[{"id":"kept","name":"Kept"}]"#;
        std::fs::write(&file, target).unwrap();
        let mut wb = open();
        let incoming = format!(
            r#"{{"schema_version":1,"app_version":"1","sections":{{"settings_conf":"theme_id = daylight\n","presets":{mixed}}}}}"#
        );
        assert!(matches!(
            wb.import_profile_bundle_bytes(
                incoming.as_bytes(),
                BackupSelection::default(),
                &mut locations
            ),
            Err(BackupError::InvalidPresets(_))
        ));
        assert_eq!(wb.settings().theme_id, "graphite");
        let restored = wb
            .import_profile_bundle_bytes(incoming.as_bytes(), without_presets, &mut locations)
            .unwrap();
        assert!(restored.settings_changed && !restored.presets_changed);
        assert_eq!(open().settings().theme_id, "daylight");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), target);
        assert!(open().presets().get("kept").is_some());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn backup_export_import_roundtrip_and_fail_closed_write_blocked_refusal() {
        let src_dir = unique_dir("src");
        let mut src = StartupWorkbench::from_paths(
            src_dir.join("settings.conf"),
            src_dir.join("keymap.json"),
        )
        .workbench;
        let _ = src.set_theme_id("daylight");
        let _ = src.set_window_frame(WindowFrame::Frameless);
        let _ = src.set_keymap_scheme(KeymapScheme::Iina);
        let bookmarks = vec![PinnedBookmark {
            id: "bm-1".into(),
            name: "Clips".into(),
            uri: MediaUri::Local(PathBuf::from("/clips")),
            folder_id: None,
        }];

        let exported = src
            .export_profile_bundle_json("0.0.11", BackupSelection::all(), &bookmarks)
            .expect("export");

        // Corrupt target `keymap.json` must trigger Fail-Closed refusal BEFORE mutating ANY store.
        let blocked_dir = unique_dir("blocked");
        let corrupt_keymap = "{ broken json";
        std::fs::write(blocked_dir.join("keymap.json"), corrupt_keymap).unwrap();
        let mut blocked_wb = StartupWorkbench::from_paths(
            blocked_dir.join("settings.conf"),
            blocked_dir.join("keymap.json"),
        )
        .workbench;
        let mut blocked_loc = LocationStore::load_from(&blocked_dir.join("locations.json"));
        assert_eq!(
            blocked_wb.export_profile_bundle_json("1", BackupSelection::default(), &[]),
            Err(BackupError::WriteBlocked(vec!["keymap.json"])),
        );

        let err = blocked_wb
            .import_profile_bundle_bytes(
                exported.as_bytes(),
                BackupSelection::all(),
                &mut blocked_loc,
            )
            .expect_err("must refuse when keymap.json is write-blocked");
        assert_eq!(err, BackupError::WriteBlocked(vec!["keymap.json"]));
        // Zero mutation on any other store either!
        assert_eq!(blocked_wb.settings().theme_id, "graphite");
        assert_eq!(blocked_wb.settings().window_frame, WindowFrame::Standard);
        assert!(blocked_loc.bookmarks.is_empty());
        assert_eq!(
            std::fs::read_to_string(blocked_dir.join("keymap.json")).unwrap(),
            corrupt_keymap
        );

        // Corrupt target `settings.conf` also triggers Fail-Closed refusal before mutating anything.
        let blocked_settings_dir = unique_dir("blocked-settings");
        let corrupt_settings = "not a valid settings line without equals";
        std::fs::write(blocked_settings_dir.join("settings.conf"), corrupt_settings).unwrap();
        let mut blocked_settings_wb = StartupWorkbench::from_paths(
            blocked_settings_dir.join("settings.conf"),
            blocked_settings_dir.join("keymap.json"),
        )
        .workbench;
        let mut blocked_settings_loc =
            LocationStore::load_from(&blocked_settings_dir.join("locations.json"));
        let err = blocked_settings_wb
            .import_profile_bundle_bytes(
                exported.as_bytes(),
                BackupSelection::all(),
                &mut blocked_settings_loc,
            )
            .expect_err("must refuse when settings.conf is write-blocked");
        assert_eq!(err, BackupError::WriteBlocked(vec!["settings.conf"]));
        assert_eq!(
            std::fs::read_to_string(blocked_settings_dir.join("settings.conf")).unwrap(),
            corrupt_settings
        );

        // Clean target restores all 3 sections atomically.
        let dst_dir = unique_dir("dst");
        std::fs::write(dst_dir.join("settings.conf"), "future_flag = local\n").unwrap();
        let mut dst_wb = StartupWorkbench::from_paths(
            dst_dir.join("settings.conf"),
            dst_dir.join("keymap.json"),
        )
        .workbench;
        let mut dst_loc = LocationStore::load_from(&dst_dir.join("locations.json"));

        let outcome = dst_wb
            .import_profile_bundle_bytes(exported.as_bytes(), BackupSelection::all(), &mut dst_loc)
            .expect("clean import");
        assert!(outcome.summary.has_settings);
        assert!(outcome.summary.keymap_override_count.is_some());
        assert_eq!(outcome.summary.bookmark_count, Some(1));
        assert!(outcome.workbench.theme_changed);
        assert!(outcome.workbench.keymap_changed);
        assert_eq!(dst_wb.settings().theme_id, "daylight");
        assert_eq!(dst_wb.settings().window_frame, WindowFrame::Frameless);
        assert_eq!(dst_wb.keymap().scheme, KeymapScheme::Iina);
        assert_eq!(dst_loc.bookmarks.len(), 1);
        let persisted = std::fs::read_to_string(dst_dir.join("settings.conf")).unwrap();
        assert!(persisted.contains("future_flag = local\n"));

        let _ = std::fs::remove_dir_all(&src_dir);
        let _ = std::fs::remove_dir_all(&blocked_dir);
        let _ = std::fs::remove_dir_all(&blocked_settings_dir);
        let _ = std::fs::remove_dir_all(&dst_dir);
    }

    #[test]
    fn backup_import_blocks_unreadable_originals_without_partial_memory_state() {
        let src_dir = unique_dir("io-fail-src");
        let mut src = StartupWorkbench::from_paths(
            src_dir.join("settings.conf"),
            src_dir.join("keymap.json"),
        )
        .workbench;
        let _ = src.set_theme_id("daylight");
        let _ = src.set_window_frame(WindowFrame::Frameless);
        let _ = src.set_keymap_scheme(KeymapScheme::Iina);
        let incoming_bookmarks = vec![PinnedBookmark {
            id: "bm-imported".into(),
            name: "Imported".into(),
            uri: MediaUri::Local(PathBuf::from("/imported")),
            folder_id: None,
        }];
        let exported = src
            .export_profile_bundle_json("0.0.15", BackupSelection::all(), &incoming_bookmarks)
            .expect("export");

        // 1. The keymap becomes a directory after load. Only keymap writes are blocked.
        let km_fail_dir = unique_dir("io-fail-keymap");
        let km_fail_settings = km_fail_dir.join("settings.conf");
        let km_fail_keymap = km_fail_dir.join("keymap.json");
        let km_fail_locations = km_fail_dir.join("locations.json");
        let mut wb_km =
            StartupWorkbench::from_paths(km_fail_settings.clone(), km_fail_keymap.clone())
                .workbench;
        let _ = wb_km.set_theme_id("nord");
        let _ = wb_km.set_keymap_scheme(KeymapScheme::MpvClassic);
        let mut loc_km = LocationStore::load_from(&km_fail_locations);
        let kept_bm = PinnedBookmark {
            id: "bm-kept".into(),
            name: "Kept".into(),
            uri: MediaUri::Local(PathBuf::from("/kept")),
            folder_id: None,
        };
        loc_km.add_bookmark(kept_bm.clone()).unwrap();

        std::fs::remove_file(&km_fail_keymap).unwrap();
        std::fs::create_dir_all(&km_fail_keymap).unwrap();

        let err = wb_km
            .import_profile_bundle_bytes(exported.as_bytes(), BackupSelection::all(), &mut loc_km)
            .expect_err("cannot snapshot a keymap directory");
        assert_eq!(err, BackupError::WriteBlocked(vec!["keymap.json"]));
        assert_eq!(wb_km.write_blocked_configs(), vec!["keymap.json"]);
        assert!(!loc_km.is_write_blocked());
        assert_eq!(wb_km.settings().theme_id, "nord");
        assert_eq!(wb_km.settings().window_frame, WindowFrame::Standard);
        assert_eq!(wb_km.keymap().scheme, KeymapScheme::MpvClassic);
        assert_eq!(loc_km.bookmarks, vec![kept_bm.clone()]);
        // Rolled-back settings.conf on disk still matches prior settings.
        assert_eq!(
            iris_core::settings::Settings::load_from(&km_fail_settings).theme_id,
            "nord"
        );

        // 2. Locations become unreadable. Revert the earlier writes and protect locations.
        let loc_fail_dir = unique_dir("io-fail-locations");
        let loc_fail_settings = loc_fail_dir.join("settings.conf");
        let loc_fail_keymap = loc_fail_dir.join("keymap.json");
        let loc_fail_locations = loc_fail_dir.join("locations.json");
        let mut wb_loc =
            StartupWorkbench::from_paths(loc_fail_settings.clone(), loc_fail_keymap.clone())
                .workbench;
        let _ = wb_loc.set_theme_id("nord");
        let _ = wb_loc.set_keymap_scheme(KeymapScheme::MpvClassic);
        let mut loc_fail = LocationStore::load_from(&loc_fail_locations);
        loc_fail.add_bookmark(kept_bm.clone()).unwrap();

        std::fs::remove_file(&loc_fail_locations).unwrap();
        std::fs::create_dir_all(&loc_fail_locations).unwrap();

        let err = wb_loc
            .import_profile_bundle_bytes(exported.as_bytes(), BackupSelection::all(), &mut loc_fail)
            .expect_err("cannot snapshot a locations directory");
        assert_eq!(err, BackupError::WriteBlocked(vec!["locations.json"]));
        assert!(loc_fail.has_restore_conflict());
        assert!(wb_loc.write_blocked_configs().is_empty());
        assert_eq!(wb_loc.settings().theme_id, "nord");
        assert_eq!(wb_loc.settings().window_frame, WindowFrame::Standard);
        assert_eq!(wb_loc.keymap().scheme, KeymapScheme::MpvClassic);
        assert_eq!(loc_fail.bookmarks, vec![kept_bm]);
        // Earlier settings.conf and keymap.json disk writes are rolled back to prior values.
        assert_eq!(
            iris_core::settings::Settings::load_from(&loc_fail_settings).theme_id,
            "nord"
        );
        assert_eq!(
            iris_core::keymap::Keymap::load_from(&loc_fail_keymap).scheme,
            KeymapScheme::MpvClassic
        );

        let _ = std::fs::remove_dir_all(&src_dir);
        let _ = std::fs::remove_dir_all(&km_fail_dir);
        let _ = std::fs::remove_dir_all(&loc_fail_dir);
    }

    #[cfg(unix)]
    #[test]
    fn atomic_write_failure_allows_retry_after_fixing_the_destination() {
        let dir = unique_dir("restore-retry");
        let settings = dir.join("settings.conf");
        let profile = dir.join("shortcuts");
        let target = dir.join("unavailable");
        let keymap = profile.join("keymap.json");
        let mut wb = StartupWorkbench::from_paths(settings.clone(), keymap.clone()).workbench;
        let mut loc = LocationStore::load_from(&dir.join("locations.json"));
        let json = wb
            .export_profile_bundle_json("1.0.0", BackupSelection::all(), &[])
            .unwrap();

        // No original keymap exists. The broken parent link prevents creating
        // the destination directory during atomic_write, even as root.
        std::os::unix::fs::symlink(&target, &profile).unwrap();
        let result =
            wb.import_profile_bundle_bytes(json.as_bytes(), BackupSelection::all(), &mut loc);
        assert!(matches!(result, Err(BackupError::Io(_))));
        assert!(wb.write_blocked_configs().is_empty());
        assert!(!settings.exists());
        assert!(!keymap.exists());

        std::fs::create_dir(&target).unwrap();
        wb.import_profile_bundle_bytes(json.as_bytes(), BackupSelection::all(), &mut loc)
            .unwrap();
        assert!(settings.is_file());
        assert!(keymap.is_file());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn section_write_records_the_submitted_payload_and_refuses_a_changed_original() {
        let dir = unique_dir("restore-conflict");
        let path = dir.join("settings.conf");
        let original = "# original\r\nfuture_key = keep\r\n";
        let installed = "privacy_mode = true\nfuture_key = keep\n";
        std::fs::write(&path, original).unwrap();
        let mut written = Vec::new();
        super::prepare_section(
            &mut written,
            "settings.conf",
            Some(path.clone()),
            |previous| {
                assert_eq!(previous, Some(original));
                Ok(installed.to_owned())
            },
        )
        .unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
        super::recovery::install(&[Some(path.clone()), None, None, None], &written).unwrap();
        assert_eq!(written[0].original_bytes(), Some(original.as_bytes()));
        assert_eq!(written[0].installed, installed.as_bytes());
        assert_eq!(std::fs::read(&path).unwrap(), written[0].installed);
        super::prepare_section(&mut written, "settings.conf", Some(path.clone()), |_| {
            Ok(installed.to_owned())
        })
        .unwrap();
        let unchanged = written.pop().unwrap();
        assert!(!unchanged.changed(), "an unchanged file needs no rollback");

        // Both preparation and publication must reject a replacement with equal bytes.
        for during_prepare in [true, false] {
            let mut staged = Vec::new();
            let result =
                super::prepare_section(&mut staged, "settings.conf", Some(path.clone()), |_| {
                    if during_prepare {
                        iris_core::fs_util::atomic_write(&path, installed)?;
                    }
                    Ok(original.to_owned())
                });
            let result = if during_prepare {
                result
            } else {
                result.unwrap();
                iris_core::fs_util::atomic_write(&path, installed).unwrap();
                super::recovery::install(&[Some(path.clone()), None, None, None], &staged)
            };
            assert_eq!(
                result,
                Err(BackupError::WriteBlocked(vec!["settings.conf"]))
            );
            assert_eq!(std::fs::read_to_string(&path).unwrap(), installed);
        }

        let other = "privacy_mode = false\nfuture_key = independent\n";
        let result =
            super::prepare_section(&mut written, "settings.conf", Some(path.clone()), |_| {
                std::fs::write(&path, other)?;
                Ok(original.to_owned())
            });
        assert_eq!(
            result,
            Err(BackupError::WriteBlocked(vec!["settings.conf"]))
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), other);
        assert_eq!(written.len(), 1);

        // Failure to re-read the original is as unsafe as a byte mismatch.
        let result =
            super::prepare_section(&mut written, "settings.conf", Some(path.clone()), |_| {
                std::fs::remove_file(&path)?;
                std::fs::create_dir(&path)?;
                Ok(original.to_owned())
            });
        assert_eq!(
            result,
            Err(BackupError::WriteBlocked(vec!["settings.conf"]))
        );
        assert!(path.is_dir());
        assert_eq!(written.len(), 1);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn malformed_files_that_appeared_after_startup_stay_protected_after_restore_failure() {
        let dir = unique_dir("restore-late-corruption");
        let settings = dir.join("settings.conf");
        let keymap = dir.join("keymap.json");
        let locations = dir.join("locations.json");
        for name in [
            "settings.conf",
            "keymap.json",
            "locations.json",
            "presets.json",
        ] {
            let mut wb = StartupWorkbench::from_paths(settings.clone(), keymap.clone()).workbench;
            let mut loc = LocationStore::load_from(&locations);
            let json = wb
                .export_profile_bundle_json("1.0.0", BackupSelection::all(), &[])
                .unwrap();
            let path = dir.join(name);
            std::fs::write(&path, "broken").unwrap();
            let result =
                wb.import_profile_bundle_bytes(json.as_bytes(), BackupSelection::all(), &mut loc);
            assert_eq!(result, Err(BackupError::WriteBlocked(vec![name])));
            match name {
                "settings.conf" => {
                    assert!(wb.is_settings_write_blocked());
                    wb.set_privacy_mode(true);
                }
                "keymap.json" => {
                    assert!(wb.keymap().is_write_blocked());
                    wb.set_keymap_scheme(KeymapScheme::Iina);
                }
                "locations.json" => {
                    assert!(loc.is_write_blocked());
                    loc.save();
                }
                _ => {
                    assert!(wb.is_presets_write_blocked());
                    assert!(wb.presets.save().is_err());
                }
            }
            assert_eq!(std::fs::read_to_string(&path).unwrap(), "broken");
            std::fs::remove_file(path).unwrap();
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn rollback_treats_an_already_restored_file_or_absence_as_success() {
        let dir = unique_dir("rollback-already-restored");
        let path = dir.join("settings.conf");
        let wb = StartupWorkbench::from_paths(path.clone(), dir.join("keymap.json")).workbench;
        for original in [None, Some(b"privacy_mode = true\r\n".to_vec())] {
            if let Some(bytes) = &original {
                std::fs::write(&path, bytes).unwrap();
            }
            let file = super::SectionWrite {
                name: "settings.conf",
                path: path.clone(),
                original: iris_core::fs_util::read_stamped_file_bounded(
                    &path,
                    super::MAX_RESTORE_BYTES,
                )
                .unwrap(),
                installed: b"privacy_mode = false\n".to_vec(),
            };
            assert!(super::recovery::rollback([(&file, None)].into_iter()).is_empty());
            assert!(!wb.is_settings_write_blocked());
            assert_eq!(std::fs::read(&path).ok(), original);
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn restore_respects_newer_disk_and_unsaved_local_telemetry_opt_outs() {
        use iris_core::settings::Settings;

        let dir = unique_dir("restore-telemetry");
        let path = dir.join("settings.conf");
        let mut locations = LocationStore::default();
        let mut wb = StartupWorkbench::from_paths(path.clone(), dir.join("keymap.json")).workbench;
        let mut stale = wb.clone_for_secondary_window().workbench;
        let mut peer = wb.clone_for_secondary_window().workbench;
        std::fs::create_dir(&path).unwrap();
        wb.set_telemetry_errors(false);
        assert!(wb.settings_save_pending());
        std::fs::remove_dir(&path).unwrap();
        std::fs::write(
            &path,
            "privacy_mode = true\ntelemetry_enabled = false\ntelemetry_errors = true\nfuture = kept\n",
        )
        .unwrap();
        let incoming = br#"{"schema_version":1,"app_version":"1","sections":{"settings_conf":"privacy_mode = false\ntelemetry_enabled = true\ntelemetry_errors = true\nseek_step = 9\n"}}"#;
        let result = wb
            .import_profile_bundle_bytes(incoming, BackupSelection::all(), &mut locations)
            .unwrap();
        assert!(result.settings_changed);
        assert!(!wb.settings_save_pending());
        peer.apply_sync_snapshot(&wb.export_sync_snapshot());
        let expected = Settings {
            telemetry_enabled: false,
            telemetry_errors: false,
            seek_step: 9.,
            ..Settings::default()
        };
        for window in [&wb, &peer] {
            assert_eq!(window.settings(), &expected);
            assert_eq!(window.baseline_settings(), &expected);
        }
        assert_eq!(Settings::load_from(&path), expected);
        stale.persist_shutdown_baseline(Some(crate::workbench::WindowStateSnapshot {
            normal_size: Some((1024., 680.)),
            ..Default::default()
        }));
        assert_eq!(
            Settings::load_from(&path),
            Settings {
                window_width: Some(1024.),
                window_height: Some(680.),
                ..expected
            }
        );
        assert!(
            std::fs::read_to_string(&path)
                .unwrap()
                .contains("future = kept\n")
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn unresolved_settings_path_blocks_import_but_memory_only_workbenches_can_restore() {
        use iris_core::keymap::Keymap;
        use iris_core::preset::PresetManager;
        use iris_core::settings::{Settings, SettingsLoad};

        let bytes = br#"{"schema_version":1,"app_version":"1.0.0","sections":{"settings_conf":"privacy_mode = true"}}"#;
        let mut loc = LocationStore::default();
        let mut live = super::WorkbenchController::from_loaded(
            SettingsLoad {
                settings: Settings::default(),
                write_guard: iris_core::write_guard::WriteGuard::default(),
                error: None,
            },
            Keymap::default(),
            PresetManager::in_memory(),
            None,
        );
        assert!(live.is_settings_write_blocked());
        assert_eq!(
            live.import_profile_bundle_bytes(bytes, BackupSelection::all(), &mut loc),
            Err(BackupError::WriteBlocked(vec!["settings.conf"])),
        );
        assert!(!live.settings().privacy_mode);
        let mut memory = super::WorkbenchController::new(Settings::default(), Keymap::default());
        assert!(!memory.is_settings_write_blocked());
        assert!(memory.keymap.persistence_path().is_none());
        assert!(loc.persistence_path().is_none());
        memory
            .import_profile_bundle_bytes(bytes, BackupSelection::all(), &mut loc)
            .unwrap();
        assert!(memory.settings().privacy_mode);
    }

    #[test]
    fn first_restore_creates_the_profile_when_only_the_directory_is_missing() {
        let dir = unique_dir("restore-first-launch");
        let profile = dir.join("new-profile");
        let mut wb = StartupWorkbench::from_paths(
            profile.join("settings.conf"),
            profile.join("keymap.json"),
        )
        .workbench;
        let mut loc = LocationStore::load_from(&profile.join("locations.json"));
        let json = wb
            .export_profile_bundle_json("1.0.0", BackupSelection::all(), &[])
            .unwrap();
        assert!(!profile.exists());
        wb.import_profile_bundle_bytes(json.as_bytes(), BackupSelection::all(), &mut loc)
            .unwrap();
        for name in [
            "settings.conf",
            "keymap.json",
            "locations.json",
            "presets.json",
        ] {
            assert!(profile.join(name).is_file(), "{name}");
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn rollback_reports_every_unrecovered_file_and_keeps_other_edits() {
        let dir = unique_dir("failed-rollback");
        let mut wb =
            StartupWorkbench::from_paths(dir.join("settings.conf"), dir.join("keymap.json"))
                .workbench;
        let mut store = LocationStore::load_from(&dir.join("locations.json"));
        let mut written = Vec::new();
        for name in ["settings.conf", "keymap.json", "locations.json"] {
            let path = dir.join(name);
            std::fs::write(&path, "before").unwrap();
            super::prepare_section(&mut written, name, Some(path), |old| {
                assert_eq!(old, Some("before"));
                Ok("installed".to_owned())
            })
            .unwrap();
        }
        super::recovery::install(&wb.restore_targets(&store), &written).unwrap();
        // The last section failed. While prior writes were visible, another
        // writer changed keymap and made locations impossible to replace.
        let locations = dir.join("locations.json");
        std::fs::remove_file(&locations).unwrap();
        std::fs::create_dir(&locations).unwrap();
        std::fs::write(dir.join("keymap.json"), "independent edit").unwrap();
        let failed = super::recovery::rollback(written.iter().map(|file| (file, None)));
        let err = BackupError::RollbackIncomplete(failed);
        wb.block_failed_restore(&mut store, &err);
        assert_eq!(
            err,
            BackupError::RollbackIncomplete(vec!["locations.json", "keymap.json"])
        );
        assert_eq!(std::fs::read(dir.join("settings.conf")).unwrap(), b"before");
        assert_eq!(
            std::fs::read(dir.join("keymap.json")).unwrap(),
            b"independent edit"
        );
        assert!(locations.is_dir());
        assert_eq!(
            wb.write_blocked_configs(),
            vec!["settings.conf", "keymap.json", "presets.json"]
        );
        assert!(store.is_write_blocked());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn failed_last_preflight_preserves_exact_files_and_absence() {
        let dir = unique_dir("rollback-presets");
        let settings = dir.join("settings.conf");
        let keymap = dir.join("keymap.json");
        let locations = dir.join("locations.json");
        let presets = dir.join("presets.json");
        let original = "# user comment\r\nprivacy_mode = true\r\nfuture_key = 1\r\n";
        std::fs::write(&settings, original).unwrap();
        // Keymap is deliberately absent and locations has non-canonical whitespace.
        let original_locations = "{ \"bookmarks\" : [] }\n";
        std::fs::write(&locations, original_locations).unwrap();
        let mut wb = StartupWorkbench::from_paths(settings.clone(), keymap.clone()).workbench;
        let mut loc = LocationStore::load_from(&locations);
        let json = wb
            .export_profile_bundle_json(
                "0.0.34",
                BackupSelection::all(),
                &[PinnedBookmark {
                    id: "incoming".into(),
                    name: "Incoming".into(),
                    uri: MediaUri::Local(dir.join("movie.mkv")),
                    folder_id: None,
                }],
            )
            .unwrap();
        let json = json.replace("privacy_mode = true", "privacy_mode = false");
        assert!(json.contains("privacy_mode = false"));
        // The last original is unreadable. Complete preflight before installing anything.
        std::fs::create_dir(&presets).unwrap();
        let err = wb
            .import_profile_bundle_bytes(json.as_bytes(), BackupSelection::all(), &mut loc)
            .expect_err("cannot replace a directory with presets.json");
        assert_eq!(err, BackupError::WriteBlocked(vec!["presets.json"]));
        assert_eq!(wb.write_blocked_configs(), vec!["presets.json"]);
        assert!(wb.settings().privacy_mode);
        assert!(wb.baseline_settings().privacy_mode);
        assert!(loc.bookmarks.is_empty());
        assert_eq!(std::fs::read_to_string(&settings).unwrap(), original);
        assert!(!keymap.exists());
        assert_eq!(
            std::fs::read_to_string(&locations).unwrap(),
            original_locations
        );
        assert!(presets.is_dir());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
