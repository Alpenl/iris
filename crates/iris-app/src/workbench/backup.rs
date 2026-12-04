//! Headless portable configuration backup/restore orchestration on [`WorkbenchController`].
//!
//! Performs full pre-validation (including `iris_api::ShellLayoutSpec` schema validation)
//! and Fail-Closed `write_blocked` checks across ALL targeted stores BEFORE mutating any
//! in-memory or on-disk configuration.

use iris_api::ShellLayoutSpec;
use iris_core::backup::{
    BackupError, BackupSelection, BackupSummary, export_profile_bundle, inspect_backup_bundle,
    serialize_profile_bundle,
};
use iris_core::bookmarks::{LocationStore, PinnedBookmark};

use super::{WorkbenchController, WorkbenchDomainChanges, validate_shell_layout};

/// Result of atomically restoring a validated portable configuration backup bundle.
#[derive(Clone, Debug, PartialEq)]
pub struct BackupImportOutcome {
    pub summary: BackupSummary,
    pub workbench: WorkbenchDomainChanges,
    pub deferred_plugin_commands: Vec<(String, String)>,
    pub settings_changed: bool,
    pub bookmarks_changed: bool,
}

impl WorkbenchController {
    /// Exports selected user configuration sections into a portable UTF-8 JSON backup bundle.
    pub fn export_profile_bundle_json(
        &self,
        app_version: &str,
        selection: BackupSelection,
        bookmarks: &[PinnedBookmark],
    ) -> Result<String, BackupError> {
        let shell_layout = if selection.layout {
            match self.layout.custom() {
                Some(spec) => Some(
                    serde_json::to_value(spec)
                        .map_err(|e| BackupError::InvalidLayout(e.to_string()))?,
                ),
                None => None,
            }
        } else {
            None
        };
        let bundle = export_profile_bundle(
            app_version,
            selection,
            self.preset_rt.baseline(),
            &self.presets.custom_presets(),
            shell_layout,
            &self.keymap,
            bookmarks,
        )?;
        serialize_profile_bundle(&bundle)
    }

    /// Validates and atomically restores selected sections from a portable backup bundle.
    ///
    /// Guarantees Fail-Closed refusal: if ANY store targeted by `selection` and present in the
    /// bundle is `write_blocked` (or if `shell_layout` fails schema validation), returns `Err`
    /// without modifying any in-memory or on-disk state.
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
        let want_presets = selection.presets && parsed.custom_presets.is_some();
        let want_layout = selection.layout && parsed.bundle.sections.shell_layout.is_some();
        let want_keymap = selection.keymap && parsed.keymap.is_some();
        let want_bookmarks = selection.bookmarks && parsed.bookmarks.is_some();

        if !(want_settings || want_presets || want_layout || want_keymap || want_bookmarks) {
            return Err(BackupError::EmptyBundle);
        }

        let validated_layout = if want_layout {
            let raw_val = parsed
                .bundle
                .sections
                .shell_layout
                .clone()
                .expect("checked Some");
            let spec: ShellLayoutSpec = serde_json::from_value(raw_val)
                .map_err(|e| BackupError::InvalidLayout(e.to_string()))?;
            validate_shell_layout(&spec).map_err(BackupError::InvalidLayout)?;
            Some(spec)
        } else {
            None
        };

        // Fail-Closed check across ALL targeted stores BEFORE any mutation.
        let mut blocked: Vec<&'static str> = Vec::new();
        if want_settings && self.preset_rt.is_settings_write_blocked() {
            blocked.push("settings.conf");
        }
        if want_presets && self.presets.is_write_blocked() {
            blocked.push("presets.json");
        }
        if want_layout && self.layout.is_write_blocked() {
            blocked.push("layout.json");
        }
        if want_keymap && self.keymap.is_write_blocked() {
            blocked.push("keymap.json");
        }
        if want_bookmarks && locations.is_write_blocked() {
            blocked.push("locations.json");
        }
        if !blocked.is_empty() {
            return Err(BackupError::WriteBlocked(blocked));
        }

        let prev_locale = self.settings.locale;
        let prev_on_top = self.settings.always_on_top;
        let mut changes = WorkbenchDomainChanges::empty();
        let mut summary = BackupSummary::default();
        let mut deferred_plugin_commands = Vec::new();
        let mut settings_changed = false;
        let mut bookmarks_changed = false;

        // Apply custom presets first so restored settings.active_preset resolves against them.
        if let Some(custom_presets) = parsed.custom_presets.filter(|_| want_presets) {
            let count = self
                .presets
                .replace_custom_presets(custom_presets)
                .map_err(BackupError::InvalidPresets)?;
            summary.preset_count = Some(count);
            changes.changed = true;
            changes.layout_changed = true;
        }

        if let Some(next_baseline) = parsed.settings.filter(|_| want_settings) {
            let (active, cmds) = self
                .preset_rt
                .replace_baseline(&self.presets, next_baseline)
                .map_err(BackupError::InvalidSettings)?;
            self.settings = active;
            deferred_plugin_commands = cmds;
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

        if let Some(spec) = validated_layout {
            self.layout
                .replace_custom(Some(spec))
                .map_err(BackupError::InvalidLayout)?;
            summary.has_layout = true;
            changes.changed = true;
            changes.layout_changed = true;
        }

        if let Some((scheme, overrides)) = parsed.keymap.filter(|_| want_keymap) {
            let count = self
                .keymap
                .apply_validated(scheme, overrides)
                .map_err(BackupError::InvalidKeymap)?;
            summary.keymap_override_count = Some(count);
            changes.changed = true;
            changes.keymap_changed = true;
        }

        if let Some(bms) = parsed.bookmarks.filter(|_| want_bookmarks) {
            let count = locations
                .replace_bookmarks(bms)
                .map_err(BackupError::InvalidBookmarks)?;
            summary.bookmark_count = Some(count);
            bookmarks_changed = true;
            changes.changed = true;
        }

        Ok(BackupImportOutcome {
            summary,
            workbench: changes,
            deferred_plugin_commands,
            settings_changed,
            bookmarks_changed,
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
    use iris_core::preset::{LayoutPatch, WorkspacePreset};

    use crate::workbench::{LayoutZone, StartupWorkbench};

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
            src_dir.join("presets.json"),
            src_dir.join("keymap.json"),
        )
        .workbench;
        let _ = src.set_theme_id("daylight");
        let _ = src.set_keymap_scheme(KeymapScheme::Iina);
        src.presets.save_custom(WorkspacePreset {
            id: "studio-review".into(),
            name: "Studio Review".into(),
            description: "Calibrated".into(),
            builtin: false,
            layout: Some(LayoutPatch {
                theme_id: Some("studio".into()),
                ..Default::default()
            }),
            playback: None,
            plugins: None,
        });
        let base_layout = crate::workbench::builtin_shell_layout("iris_default");
        src.layout.toggle_control(
            LayoutZone::DockVideo,
            0,
            iris_api::HostControlId::Screenshot,
            &base_layout,
        );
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
            blocked_dir.join("presets.json"),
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
        assert!(blocked_wb.presets().custom_presets().is_empty());
        assert!(!blocked_wb.layout_store().has_custom());
        assert!(blocked_loc.bookmarks.is_empty());
        assert_eq!(
            std::fs::read_to_string(blocked_dir.join("keymap.json")).unwrap(),
            corrupt_keymap
        );

        // Clean target restores all 5 sections atomically.
        let dst_dir = unique_dir("dst");
        let mut dst_wb = StartupWorkbench::from_paths(
            dst_dir.join("settings.conf"),
            dst_dir.join("presets.json"),
            dst_dir.join("keymap.json"),
        )
        .workbench;
        let mut dst_loc = LocationStore::load_from(&dst_dir.join("locations.json"));

        let outcome = dst_wb
            .import_profile_bundle_bytes(exported.as_bytes(), BackupSelection::all(), &mut dst_loc)
            .expect("clean import");
        assert!(outcome.summary.has_settings);
        assert_eq!(outcome.summary.preset_count, Some(1));
        assert!(outcome.summary.has_layout);
        assert!(outcome.summary.keymap_override_count.is_some());
        assert_eq!(outcome.summary.bookmark_count, Some(1));
        assert!(outcome.workbench.theme_changed);
        assert!(outcome.workbench.keymap_changed);
        assert_eq!(dst_wb.settings().theme_id, "daylight");
        assert_eq!(dst_wb.keymap().scheme, KeymapScheme::Iina);
        assert_eq!(dst_wb.presets().custom_presets().len(), 1);
        assert!(dst_wb.layout_store().has_custom());
        assert_eq!(dst_loc.bookmarks.len(), 1);

        // Invalid shell_layout payload is rejected before mutating anything.
        let bad_layout = serde_json::json!({
            "schema_version": 1,
            "app_version": "0.0.11",
            "sections": {
                "settings_conf": "theme_id = oled\n",
                "shell_layout": { "unknown_field": 123 }
            }
        })
        .to_string();
        assert!(matches!(
            dst_wb.import_profile_bundle_bytes(
                bad_layout.as_bytes(),
                BackupSelection::all(),
                &mut dst_loc
            ),
            Err(BackupError::InvalidLayout(_))
        ));
        assert_eq!(dst_wb.settings().theme_id, "daylight");

        let _ = std::fs::remove_dir_all(&src_dir);
        let _ = std::fs::remove_dir_all(&blocked_dir);
        let _ = std::fs::remove_dir_all(&dst_dir);
    }
}
