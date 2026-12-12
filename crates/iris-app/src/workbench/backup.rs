//! Headless portable configuration backup/restore orchestration on [`WorkbenchController`].
//!
//! Covers settings, keymap, bookmarks and presets with
//! full pre-validation and Fail-Closed `write_blocked` checks across ALL targeted stores
//! BEFORE mutating any in-memory or on-disk configuration.

use std::io;
use std::path::{Path, PathBuf};

use iris_core::backup::{
    BackupError, BackupSelection, BackupSummary, export_profile_bundle, inspect_backup_bundle,
    serialize_profile_bundle,
};
use iris_core::bookmarks::{LocationStore, PinnedBookmark};
use iris_core::fs_util;

use super::{WorkbenchController, WorkbenchDomainChanges};

/// Roll back only files actually installed by this restore. A parsed model loses
/// comments, future fields, and the distinction between defaults and no file.
struct SectionWrite {
    name: &'static str,
    path: PathBuf,
    original: Option<Vec<u8>>,
    installed: Vec<u8>,
}

fn backup_io(err: io::Error) -> BackupError {
    BackupError::Io(err.to_string())
}

fn read_section(path: &Path) -> io::Result<Option<Vec<u8>>> {
    fs_util::retry_sharing_violation(|| {
        // Following a symlink would capture its target, then replace the link
        // itself on rollback. Only regular files can be restored byte-for-byte.
        match std::fs::symlink_metadata(path) {
            Ok(meta) if meta.is_file() => std::fs::read(path).map(Some),
            Ok(_) => Err(io::Error::other("backup section is not a regular file")),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    })
}

fn write_section(
    written: &mut Vec<SectionWrite>,
    name: &'static str,
    path: Option<PathBuf>,
    encode: impl FnOnce(Option<&str>) -> io::Result<String>,
) -> Result<(), BackupError> {
    let Some(path) = path else { return Ok(()) };
    // An unreadable original may still be replaceable by rename. Protect it
    // from later saves, including in siblings, even if the recheck failed.
    let read_original = || {
        read_section(&path).map_err(|err| {
            log::warn!("cannot read {name} for backup restore: {:?}", err.kind());
            BackupError::WriteBlocked(vec![name])
        })
    };
    let original = read_original()?;
    let previous = original
        .as_deref()
        .map(std::str::from_utf8)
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
    if original.as_deref() != Some(installed.as_slice()) {
        fs_util::atomic_write(&path, &installed).map_err(backup_io)?;
        #[cfg(test)]
        interruptions::after_install(name);
        written.push(SectionWrite {
            name,
            path,
            original,
            installed,
        });
    }
    Ok(())
}

fn rollback(
    written: Vec<SectionWrite>,
    cause: BackupError,
    workbench: &mut WorkbenchController,
    locations: &mut LocationStore,
) -> BackupError {
    let mut failed = Vec::new();
    for file in written.into_iter().rev() {
        // Do not erase a concurrent edit that arrived after our write.
        let restored = read_section(&file.path).and_then(|current| {
            if current == file.original {
                return Ok(());
            }
            if current.as_deref() != Some(file.installed.as_slice()) {
                return Err(io::Error::other("file changed during restore"));
            }
            match file.original {
                Some(bytes) => fs_util::atomic_write(&file.path, bytes),
                None => fs_util::retry_sharing_violation(|| std::fs::remove_file(&file.path)),
            }
        });
        if let Err(err) = restored {
            log::error!(
                "could not roll back {} after backup restore: {err}",
                file.name
            );
            failed.push(file.name);
        }
    }
    // Also retain guards for conflicts detected after the initial load.
    // A later edit (including shutdown) must not overwrite those files.
    let blocked = match &cause {
        BackupError::WriteBlocked(files) => files.as_slice(),
        _ => &[],
    };
    for &name in failed.iter().chain(blocked) {
        match name {
            "settings.conf" => workbench.preset_rt.block_settings_writes(),
            "keymap.json" => workbench.keymap.block_writes(),
            "locations.json" => locations.block_writes(),
            "presets.json" => workbench.presets.block_writes(),
            _ => {}
        }
    }
    if failed.is_empty() {
        cause
    } else {
        BackupError::RollbackIncomplete(failed)
    }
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
    /// Exports selected user configuration sections into a portable UTF-8 JSON backup bundle.
    pub fn export_profile_bundle_json(
        &self,
        app_version: &str,
        selection: BackupSelection,
        bookmarks: &[PinnedBookmark],
    ) -> Result<String, BackupError> {
        let custom_presets = self.presets.custom_presets();
        let bundle = export_profile_bundle(
            app_version,
            selection,
            self.preset_rt.baseline(),
            &self.keymap,
            bookmarks,
            &custom_presets,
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
        let parsed = inspect_backup_bundle(bytes)?;

        let want_settings = selection.settings && parsed.settings.is_some();
        let want_keymap = selection.keymap && parsed.keymap.is_some();
        let want_bookmarks = selection.bookmarks && parsed.bookmarks.is_some();
        let want_presets = selection.presets && parsed.presets.is_some();

        if !(want_settings || want_keymap || want_bookmarks || want_presets) {
            return Err(BackupError::EmptyBundle);
        }

        // Fail-Closed check across ALL targeted stores BEFORE any mutation.
        let mut blocked: Vec<&'static str> = Vec::new();
        if want_settings && self.is_settings_write_blocked() {
            blocked.push("settings.conf");
        }
        if want_keymap && self.keymap.is_write_blocked() {
            blocked.push("keymap.json");
        }
        if want_bookmarks && locations.is_write_blocked() {
            blocked.push("locations.json");
        }
        if want_presets && self.presets.is_write_blocked() {
            blocked.push("presets.json");
        }
        if !blocked.is_empty() {
            return Err(BackupError::WriteBlocked(blocked));
        }

        let next_settings = parsed.settings.filter(|_| want_settings);
        let staged_keymap = parsed
            .keymap
            .filter(|_| want_keymap)
            .map(|(scheme, overrides)| {
                let mut candidate = self.keymap.clone();
                candidate.scheme = scheme;
                candidate.overrides = overrides;
                candidate
            });
        let staged_locations = parsed
            .bookmarks
            .filter(|_| want_bookmarks)
            .map(|bookmarks| {
                let mut candidate = locations.clone();
                candidate.bookmarks = bookmarks;
                candidate
            });
        let staged_presets = parsed
            .presets
            .filter(|_| want_presets)
            .map(|items| {
                let count = items.len();
                self.presets
                    .with_custom_presets(items)
                    .map(|candidate| (candidate, count))
                    .map_err(BackupError::InvalidPresets)
            })
            .transpose()?;

        let mut written = Vec::new();
        let result = (|| {
            if let Some(s) = &next_settings {
                write_section(
                    &mut written,
                    "settings.conf",
                    self.preset_rt.settings_path().map(Path::to_owned),
                    |previous| s.to_conf_text_preserving(previous.unwrap_or_default()),
                )?;
            }
            if let Some(km) = &staged_keymap {
                write_section(
                    &mut written,
                    "keymap.json",
                    km.persistence_path(),
                    |previous| km.to_persisted_json(previous),
                )?;
            }
            if let Some(loc) = &staged_locations {
                write_section(
                    &mut written,
                    "locations.json",
                    loc.persistence_path(),
                    |previous| loc.to_persisted_json(previous),
                )?;
            }
            if let Some((mgr, _)) = &staged_presets {
                write_section(
                    &mut written,
                    "presets.json",
                    mgr.persistence_path(),
                    |previous| mgr.to_persisted_json(previous),
                )?;
            }
            Ok(())
        })();
        result.map_err(|cause| rollback(written, cause, self, locations))?;

        let prev_locale = self.settings.locale;
        let prev_on_top = self.settings.always_on_top;
        let mut changes = WorkbenchDomainChanges::empty();
        let mut summary = BackupSummary::default();
        let mut settings_changed = false;
        let mut bookmarks_changed = false;
        let mut presets_changed = false;

        if let Some(s) = next_settings {
            self.settings = s;
            self.preset_rt.reset_baseline_from_import(&self.settings);
            self.pending_startup_preset = None;
            self.startup_preset_transition = None;
            self.pending_startup_open_source = None;
            summary.has_settings = true;
            settings_changed = true;
            changes.changed = true;
            changes.theme_changed = true;
            changes.layout_changed = true;
            if self.settings.locale != prev_locale {
                changes.locale_changed = true;
            }
            if self.settings.always_on_top != prev_on_top {
                changes.always_on_top_changed = Some(self.settings.always_on_top);
            }
        }

        if let Some(km) = staged_keymap {
            summary.keymap_override_count = Some(km.overrides.len());
            self.keymap = km;
            changes.changed = true;
            changes.keymap_changed = true;
        }

        if let Some(loc) = staged_locations {
            summary.bookmark_count = Some(loc.bookmarks.len());
            *locations = loc;
            bookmarks_changed = true;
            changes.changed = true;
        }

        if let Some((mgr, count)) = staged_presets {
            self.presets = mgr;
            summary.preset_count = Some(count);
            presets_changed = true;
            changes.changed = true;
        }

        Ok(BackupImportOutcome {
            summary,
            workbench: changes,
            settings_changed,
            bookmarks_changed,
            presets_changed,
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
        loc_km.add_bookmark(kept_bm.clone());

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
        loc_fail.add_bookmark(kept_bm.clone());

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
        super::write_section(
            &mut written,
            "settings.conf",
            Some(path.clone()),
            |previous| {
                assert_eq!(previous, Some(original));
                Ok(installed.to_owned())
            },
        )
        .unwrap();
        assert_eq!(written[0].original.as_deref(), Some(original.as_bytes()));
        assert_eq!(written[0].installed, installed.as_bytes());
        assert_eq!(std::fs::read(&path).unwrap(), written[0].installed);
        super::write_section(&mut written, "settings.conf", Some(path.clone()), |_| {
            Ok(installed.to_owned())
        })
        .unwrap();
        assert_eq!(written.len(), 1, "an unchanged file needs no rollback");

        let other = "privacy_mode = false\nfuture_key = independent\n";
        let result =
            super::write_section(&mut written, "settings.conf", Some(path.clone()), |_| {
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
            super::write_section(&mut written, "settings.conf", Some(path.clone()), |_| {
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
        let mut wb = StartupWorkbench::from_paths(path.clone(), dir.join("keymap.json")).workbench;
        let mut locations = LocationStore::load_from(&dir.join("locations.json"));
        for original in [None, Some(b"privacy_mode = true\r\n".to_vec())] {
            if let Some(bytes) = &original {
                std::fs::write(&path, bytes).unwrap();
            }
            let file = super::SectionWrite {
                name: "settings.conf",
                path: path.clone(),
                original: original.clone(),
                installed: b"privacy_mode = false\n".to_vec(),
            };
            let failure = BackupError::Io("later section failed".into());
            let err = super::rollback(vec![file], failure.clone(), &mut wb, &mut locations);
            assert_eq!(err, failure);
            assert!(!wb.is_settings_write_blocked());
            assert_eq!(std::fs::read(&path).ok(), original);
        }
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
                write_blocked: false,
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
            super::write_section(&mut written, name, Some(path), |old| {
                assert_eq!(old, Some("before"));
                Ok("installed".to_owned())
            })
            .unwrap();
        }
        // The last section failed. While prior writes were visible, another
        // writer changed keymap and made locations impossible to replace.
        let locations = dir.join("locations.json");
        std::fs::remove_file(&locations).unwrap();
        std::fs::create_dir(&locations).unwrap();
        std::fs::write(dir.join("keymap.json"), "independent edit").unwrap();
        let err = super::rollback(
            written,
            BackupError::Io("presets failed".into()),
            &mut wb,
            &mut store,
        );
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
        assert_eq!(wb.write_blocked_configs(), vec!["keymap.json"]);
        assert!(store.is_write_blocked());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn failed_last_section_restores_exact_files_and_absence() {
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
        // The last original cannot be read after all three earlier writes succeeded.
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

    #[test]
    fn v011_backup_needs_explicit_partial_restore_and_preserves_current_presets() {
        // Same sections as v0.0.11's exporter, including its empty custom preset
        // array and the optional shell_layout example from its core backup test.
        let raw = br#"{
            "schema_version":1,"app_version":"0.0.11",
            "sections":{
                "settings_conf":"theme_id = daylight\nactive_preset = cinema\nlayout_template = default\n",
                "keymap_json":"{\"scheme\":\"iina\",\"overrides\":{}}",
                "bookmarks":[{"id":"clips","name":"Clips","uri":"file:///clips"}],
                "custom_presets":[],
                "shell_layout":{"osd_anchor":"top_center"}
            }
        }"#;
        let dir = unique_dir("v011");
        let settings = dir.join("settings.conf");
        let keymap = dir.join("keymap.json");
        let presets = dir.join("presets.json");
        let locations = dir.join("locations.json");
        let baseline = b"theme_id = oled\n";
        std::fs::write(&settings, baseline).unwrap();
        let mut wb = StartupWorkbench::from_paths_with_presets(
            settings.clone(),
            keymap.clone(),
            presets.clone(),
        )
        .workbench;
        let mut loc = LocationStore::load_from(&locations);
        assert_eq!(
            wb.import_profile_bundle_bytes(raw, BackupSelection::all(), &mut loc)
                .unwrap_err(),
            BackupError::InvalidJson
        );
        let converted = iris_core::backup::prepare_v011_restore(raw).unwrap();
        assert_eq!(std::fs::read(&settings).unwrap(), baseline);
        assert!(!keymap.exists() && !presets.exists() && !locations.exists());
        assert_eq!(wb.settings().theme_id, "oled");

        let restored = wb
            .import_profile_bundle_bytes(converted.as_bytes(), BackupSelection::all(), &mut loc)
            .unwrap();
        assert_eq!(wb.settings().theme_id, "daylight");
        assert_eq!(wb.settings().active_preset, "default");
        assert_eq!(wb.keymap.scheme, KeymapScheme::Iina);
        assert_eq!(loc.bookmarks[0].id, "clips");
        assert!(!restored.presets_changed && !presets.exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn frozen_pre_v0_0_31_backup_bundle_migrates_legacy_chrome_style_and_custom_presets() {
        use iris_core::settings::{DockStyle, FitWindowToVideoPreference};

        // Frozen v0.0.30 backup bundle fixture: retired `chrome_style = minimal`,
        // `fit_window_to_video = auto`, `active_preset = minimal`, and custom presets
        // carrying legacy `chrome_style` / `hide_titlebar` / `floating_dock` fields.
        let frozen_v030 = br#"{
            "schema_version": 1,
            "app_version": "0.0.30",
            "exported_unix_secs": 1730000000,
            "sections": {
                "settings_conf": "theme_id = nord\nchrome_style = minimal\nfit_window_to_video = auto\nactive_preset = minimal\nseek_step = 7\n",
                "presets": [
                    {
                        "id": "theater-old",
                        "name": "Theater Old",
                        "layout": {
                            "theme_id": "oled",
                            "chrome_style": "floating",
                            "fit_window_to_video": "auto"
                        },
                        "playback": { "speed": 1.25 }
                    },
                    {
                        "id": "dual-old",
                        "name": "Dual Old",
                        "layout": {
                            "chrome_style": "dual_row"
                        }
                    },
                    {
                        "id": "bare-old",
                        "name": "Bare Old",
                        "layout": {
                            "hide_titlebar": true
                        }
                    },
                    {
                        "id": "float-old",
                        "name": "Float Old",
                        "layout": {
                            "floating_dock": true
                        }
                    }
                ]
            }
        }"#;

        let dst_dir = unique_dir("frozen-v030");
        let settings_path = dst_dir.join("settings.conf");
        let keymap_path = dst_dir.join("keymap.json");
        let presets_path = dst_dir.join("presets.json");
        let mut wb = StartupWorkbench::from_paths_with_presets(
            settings_path.clone(),
            keymap_path.clone(),
            presets_path.clone(),
        )
        .workbench;
        let mut loc = LocationStore::load_from(&dst_dir.join("locations.json"));

        let outcome = wb
            .import_profile_bundle_bytes(frozen_v030, BackupSelection::all(), &mut loc)
            .expect("frozen v0.0.30 bundle must import cleanly");
        assert!(outcome.settings_changed);
        assert!(outcome.presets_changed);
        assert_eq!(outcome.summary.preset_count, Some(4));

        // Settings migrated `chrome_style = minimal` -> Frameless + Standard dock, `auto` -> Off.
        assert_eq!(wb.settings().theme_id, "nord");
        assert_eq!(wb.settings().window_frame, WindowFrame::Frameless);
        assert_eq!(wb.settings().dock_style, DockStyle::Standard);
        assert_eq!(
            wb.settings().fit_window_to_video,
            FitWindowToVideoPreference::Off
        );

        // Custom presets migrated and persisted cleanly to `presets.json` (not null!).
        let reloaded_presets = iris_core::preset::PresetManager::load_from(&presets_path);
        assert!(!reloaded_presets.is_write_blocked());

        let theater = reloaded_presets.get("theater-old").expect("theater-old");
        let tl = theater.layout.as_ref().unwrap();
        assert_eq!(tl.window_frame, Some(WindowFrame::Frameless));
        assert_eq!(tl.dock_style, Some(DockStyle::Floating));
        assert_eq!(
            tl.fit_window_to_video,
            Some(FitWindowToVideoPreference::Off)
        );
        assert_eq!(theater.playback.as_ref().unwrap().speed, Some(1.25));

        let dual = reloaded_presets.get("dual-old").expect("dual-old");
        let dl = dual.layout.as_ref().unwrap();
        assert_eq!(dl.window_frame, Some(WindowFrame::Standard));
        assert_eq!(dl.dock_style, Some(DockStyle::DualRow));

        let bare = reloaded_presets.get("bare-old").expect("bare-old");
        let bl = bare.layout.as_ref().unwrap();
        assert_eq!(bl.window_frame, Some(WindowFrame::Frameless));
        assert_eq!(bl.dock_style, Some(DockStyle::Standard));

        let float_p = reloaded_presets.get("float-old").expect("float-old");
        let fl = float_p.layout.as_ref().unwrap();
        assert_eq!(fl.window_frame, Some(WindowFrame::Frameless));
        assert_eq!(fl.dock_style, Some(DockStyle::Floating));

        // Cold startup from the imported settings.conf migrates retired `active_preset = minimal`
        // to `"default"` while preserving `WindowFrame::Frameless`.
        let restarted =
            StartupWorkbench::from_paths_with_presets(settings_path, keymap_path, presets_path)
                .workbench;
        assert_eq!(restarted.settings().active_preset, "default");
        assert_eq!(restarted.settings().window_frame, WindowFrame::Frameless);
        assert_eq!(restarted.baseline_settings().active_preset, "default");

        let _ = std::fs::remove_dir_all(&dst_dir);
    }
}
