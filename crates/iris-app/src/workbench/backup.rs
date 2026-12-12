//! Headless portable configuration backup/restore orchestration on [`WorkbenchController`].
//!
//! Covers the 3 portable configuration sections (`settings`, `keymap`, `bookmarks`) with
//! full pre-validation and Fail-Closed `write_blocked` checks across ALL targeted stores
//! BEFORE mutating any in-memory or on-disk configuration.

use iris_core::backup::{
    BackupError, BackupSelection, BackupSummary, export_profile_bundle, inspect_backup_bundle,
    serialize_profile_bundle,
};
use iris_core::bookmarks::{LocationStore, PinnedBookmark};
use iris_core::keymap::{Keymap, KeymapImportError};

use super::{WorkbenchController, WorkbenchDomainChanges};

/// Result of atomically restoring a validated portable configuration backup bundle.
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

    /// Validates and atomically restores selected sections from a portable backup bundle.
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
        if want_settings && self.settings_write_blocked {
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
        let next_keymap = parsed.keymap.filter(|_| want_keymap);
        let next_bookmarks = parsed.bookmarks.filter(|_| want_bookmarks);
        let next_presets = parsed.presets.filter(|_| want_presets);

        // Persist ALL targeted stores BEFORE committing any in-memory mutation.
        // If a later write fails, roll back earlier writes best-effort so neither
        // in-memory nor on-disk state ends up partially applied.
        let mut settings_written = false;
        if let Some(ref s) = next_settings
            && let Some(ref path) = self.settings_path
        {
            s.save_to(path)
                .map_err(|e| BackupError::Io(e.to_string()))?;
            settings_written = true;
        }

        let mut staged_keymap: Option<(Keymap, usize)> = None;
        if let Some((scheme, overrides)) = next_keymap {
            let mut candidate = self.keymap.clone();
            match candidate.apply_validated(scheme, overrides) {
                Ok(count) => staged_keymap = Some((candidate, count)),
                Err(err) => {
                    if settings_written
                        && let Some(ref path) = self.settings_path
                        && let Err(rb_err) = self.preset_rt.baseline().save_to(path)
                    {
                        log::warn!(
                            "rolling back settings.conf after keymap write failure failed: {rb_err}"
                        );
                    }
                    return Err(match err {
                        KeymapImportError::WriteBlocked => {
                            BackupError::WriteBlocked(vec!["keymap.json"])
                        }
                        KeymapImportError::Io(io_err) => BackupError::Io(io_err.to_string()),
                        other => BackupError::InvalidKeymap(other.to_string()),
                    });
                }
            }
        }

        let mut staged_locations: Option<(LocationStore, usize)> = None;
        if let Some(bms) = next_bookmarks {
            let mut candidate = locations.clone();
            match candidate.replace_bookmarks(bms) {
                Ok(count) => staged_locations = Some((candidate, count)),
                Err(io_err) => {
                    if settings_written
                        && let Some(ref path) = self.settings_path
                        && let Err(rb_err) = self.preset_rt.baseline().save_to(path)
                    {
                        log::warn!(
                            "rolling back settings.conf after bookmarks write failure failed: {rb_err}"
                        );
                    }
                    if staged_keymap.is_some() {
                        self.keymap.save();
                    }
                    return Err(BackupError::Io(io_err.to_string()));
                }
            }
        }

        let mut staged_presets: Option<(iris_core::preset::PresetManager, usize)> = None;
        if let Some(incoming_presets) = next_presets {
            let mut candidate = self.presets.clone();
            match candidate.replace_custom_presets(incoming_presets) {
                Ok(count) => staged_presets = Some((candidate, count)),
                Err(err) => {
                    if settings_written
                        && let Some(ref path) = self.settings_path
                        && let Err(rb_err) = self.preset_rt.baseline().save_to(path)
                    {
                        log::warn!(
                            "rolling back settings.conf after presets write failure failed: {rb_err}"
                        );
                    }
                    if staged_keymap.is_some() {
                        self.keymap.save();
                    }
                    if staged_locations.is_some() {
                        let _ = locations.replace_bookmarks(locations.bookmarks.clone());
                    }
                    return Err(BackupError::Io(err));
                }
            }
        }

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

        if let Some((km, count)) = staged_keymap {
            self.keymap = km;
            summary.keymap_override_count = Some(count);
            changes.changed = true;
            changes.keymap_changed = true;
        }

        if let Some((loc, count)) = staged_locations {
            *locations = loc;
            summary.bookmark_count = Some(count);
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
mod tests {
    use std::path::PathBuf;

    use iris_core::backup::{BackupError, BackupSelection};
    use iris_core::bookmarks::{LocationStore, PinnedBookmark};
    use iris_core::keymap::KeymapScheme;
    use iris_core::media_uri::MediaUri;
    use iris_core::settings::WindowFrame;

    use crate::workbench::StartupWorkbench;

    fn unique_dir(label: &str) -> PathBuf {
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
    fn backup_import_disk_write_failures_propagate_io_error_without_partial_memory_state() {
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

        // 1. Keymap target becomes a directory after load -> BackupError::Io, settings/keymap/locations untouched.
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
            .expect_err("keymap disk-write failure must return BackupError::Io");
        assert!(matches!(err, BackupError::Io(_)));
        assert_eq!(wb_km.settings().theme_id, "nord");
        assert_eq!(wb_km.settings().window_frame, WindowFrame::Standard);
        assert_eq!(wb_km.keymap().scheme, KeymapScheme::MpvClassic);
        assert_eq!(loc_km.bookmarks, vec![kept_bm.clone()]);
        // Rolled-back settings.conf on disk still matches prior settings.
        assert_eq!(
            iris_core::settings::Settings::load_from(&km_fail_settings).theme_id,
            "nord"
        );

        // 2. Locations target becomes a directory after load -> BackupError::Io, settings/keymap/locations untouched.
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
            .expect_err("locations disk-write failure must return BackupError::Io");
        assert!(matches!(err, BackupError::Io(_)));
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
