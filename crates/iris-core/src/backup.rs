//! Portable configuration backup & restore bundle (`ProfileBundle`).
//!
//! Covers user configuration (`settings.conf`, `keymap.json`, and optional
//! `locations.json` bookmarks) with strict privacy exclusion (never exports
//! `CredentialVault`, plugin secrets/cookies, `records.tsv`, `recent.tsv`,
//! `annotations.json`, or `queue.json`), bounded JSON decoding (`<= 2 MiB`),
//! and control/bidi character validation.

use std::fmt;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::bookmarks::PinnedBookmark;
use crate::bounded_json::{self, BoundedJsonError};
use crate::export::{self, ExportError};
use crate::keymap::{Keymap, ValidatedKeymap};
use crate::media_uri::MediaUri;
use crate::preset::{WorkspacePreset, validate_custom_presets_list};
use crate::settings::Settings;

/// Current portable configuration backup schema version.
pub const BACKUP_SCHEMA_VERSION: u32 = 1;

/// Maximum accepted byte size for an imported backup bundle (`2 MiB`).
pub const MAX_BACKUP_BYTES: usize = 2 * 1024 * 1024;

/// Maximum pinned bookmarks allowed inside a single backup bundle.
pub const MAX_BACKUP_BOOKMARKS: usize = crate::bookmarks::MAX_LOCATIONS_BOOKMARKS;

/// Section selection mask for exporting or importing a [`ProfileBundle`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BackupSelection {
    pub settings: bool,
    pub keymap: bool,
    pub bookmarks: bool,
    pub presets: bool,
}

impl Default for BackupSelection {
    fn default() -> Self {
        Self {
            settings: true,
            keymap: true,
            bookmarks: false,
            presets: true,
        }
    }
}

impl BackupSelection {
    pub const fn all() -> Self {
        Self {
            settings: true,
            keymap: true,
            bookmarks: true,
            presets: true,
        }
    }

    pub const fn any(&self) -> bool {
        self.settings || self.keymap || self.bookmarks || self.presets
    }
}

/// Serialized portable configuration bundle (`schema_version = 1`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProfileBundle {
    pub schema_version: u32,
    pub app_version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exported_unix_secs: Option<u64>,
    pub sections: BackupSections,
}

/// Optional configuration sections inside a [`ProfileBundle`].
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct BackupSections {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub settings_conf: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub keymap_json: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bookmarks: Option<Vec<PinnedBookmark>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub presets: Option<Vec<WorkspacePreset>>,
}

impl BackupSections {
    pub fn is_empty(&self) -> bool {
        self.settings_conf.is_none()
            && self.keymap_json.is_none()
            && self.bookmarks.is_none()
            && self.presets.is_none()
    }
}

/// Human-facing summary of sections present or restored from a [`ProfileBundle`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BackupSummary {
    pub has_settings: bool,
    pub keymap_override_count: Option<usize>,
    pub bookmark_count: Option<usize>,
    pub preset_count: Option<usize>,
}

/// Pre-validated bundle returned by [`inspect_backup_bundle`] before any disk writes.
#[derive(Clone, Debug, PartialEq)]
pub struct ValidatedBundle {
    pub bundle: ProfileBundle,
    pub settings: Option<Settings>,
    pub keymap: Option<ValidatedKeymap>,
    pub bookmarks: Option<Vec<PinnedBookmark>>,
    pub presets: Option<Vec<WorkspacePreset>>,
    pub summary: BackupSummary,
}

/// Structured error returned by backup export, inspection, validation, or restore.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BackupError {
    TooLarge,
    InvalidJson,
    UnsupportedSchemaVersion(u32),
    EmptyBundle,
    InvalidSettings(String),
    InvalidKeymap(String),
    InvalidBookmarks(String),
    InvalidPresets(String),
    WriteBlocked(Vec<&'static str>),
    /// Only fixed logical names. Never include paths or imported values in the UI.
    RollbackIncomplete(Vec<&'static str>),
    DestinationExists,
    ProtectedDestination,
    Io(String),
}

impl fmt::Display for BackupError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooLarge => write!(f, "backup bundle exceeds {MAX_BACKUP_BYTES} byte limit"),
            Self::InvalidJson => f.write_str("invalid or malformed backup JSON"),
            Self::UnsupportedSchemaVersion(v) => {
                write!(f, "unsupported backup schema_version {v}")
            }
            Self::EmptyBundle => f.write_str("backup bundle contains no applicable sections"),
            Self::InvalidSettings(msg) => write!(f, "invalid settings section: {msg}"),
            Self::InvalidKeymap(msg) => write!(f, "invalid keymap section: {msg}"),
            Self::InvalidBookmarks(msg) => write!(f, "invalid bookmarks section: {msg}"),
            Self::InvalidPresets(msg) => write!(f, "invalid presets section: {msg}"),
            Self::WriteBlocked(files) => {
                write!(f, "config files are write-blocked: {}", files.join(", "))
            }
            Self::RollbackIncomplete(files) => {
                write!(
                    f,
                    "backup restore failed and could not revert {}",
                    files.join(", ")
                )
            }
            Self::ProtectedDestination => {
                f.write_str("destination is reserved for Iris profile data")
            }
            Self::DestinationExists => f.write_str("auto-suffixed backup already exists"),
            Self::Io(msg) => write!(f, "backup I/O error: {msg}"),
        }
    }
}

impl std::error::Error for BackupError {}

use crate::text::{has_control_or_bidi, has_disallowed_multiline_char as has_conf_forbidden_chars};

/// Builds a sanitized portable [`ProfileBundle`] from the caller's clean personal baseline.
///
/// Strictly excludes credentials, plugin secrets/cookies, watch history (`records.tsv`,
/// `recent.tsv`), annotations, and play queue. Scrubs machine-local `screenshot_dir` from
/// exported `settings_conf`.
pub fn export_profile_bundle(
    app_version: &str,
    selection: BackupSelection,
    baseline_settings: &Settings,
    keymap: &Keymap,
    bookmarks: &[PinnedBookmark],
    custom_presets: &[WorkspacePreset],
) -> Result<ProfileBundle, BackupError> {
    if !selection.any() {
        return Err(BackupError::EmptyBundle);
    }
    let app_version = app_version.trim();
    if app_version.is_empty() || app_version.len() > 64 || has_control_or_bidi(app_version) {
        return Err(BackupError::InvalidJson);
    }
    let settings_conf = if selection.settings {
        let mut portable = baseline_settings.clone();
        portable.screenshot_dir.clear();
        Some(portable.to_conf_text())
    } else {
        None
    };

    let keymap_json = if selection.keymap {
        Some(
            keymap
                .export_json()
                .map_err(|e| BackupError::InvalidKeymap(e.to_string()))?,
        )
    } else {
        None
    };

    let exported_bookmarks = if selection.bookmarks {
        // Check the complete list before omitting private URLs. A malformed
        // URL must not disappear from a backup that replaces the list on import.
        let mut list = crate::bookmarks::validate_and_normalize_bookmarks(bookmarks, false)
            .map_err(BackupError::InvalidBookmarks)?;
        list.retain(|bm| !matches!(bm.uri, MediaUri::HttpUrl(_)) || bm.uri.may_share_identity());
        Some(list)
    } else {
        None
    };

    let exported_presets = if selection.presets {
        let list: Vec<WorkspacePreset> = custom_presets
            .iter()
            .filter(|p| p.is_custom())
            .cloned()
            .collect();
        Some(validate_custom_presets_list(list).map_err(BackupError::InvalidPresets)?)
    } else {
        None
    };

    let sections = BackupSections {
        settings_conf,
        keymap_json,
        bookmarks: exported_bookmarks,
        presets: exported_presets,
    };
    if sections.is_empty() {
        return Err(BackupError::EmptyBundle);
    }

    let exported_unix_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(|d| d.as_secs());

    Ok(ProfileBundle {
        schema_version: BACKUP_SCHEMA_VERSION,
        app_version: app_version.to_owned(),
        exported_unix_secs,
        sections,
    })
}

/// Pretty-prints a [`ProfileBundle`] to UTF-8 JSON while verifying it stays within `MAX_BACKUP_BYTES`.
pub fn serialize_profile_bundle(bundle: &ProfileBundle) -> Result<String, BackupError> {
    let json = serde_json::to_string_pretty(bundle).map_err(|_| BackupError::InvalidJson)?;
    if json.len() > MAX_BACKUP_BYTES {
        return Err(BackupError::TooLarge);
    }
    Ok(json)
}

/// Save serialized backup JSON using the exact path returned by the save dialog.
pub fn write_backup_file(path: &Path, json: &str) -> Result<(), BackupError> {
    let has_json = path
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("json"));
    let extension = (!has_json).then_some("json");
    export::write_file(path, json.as_bytes(), extension).map_err(|err| match err {
        ExportError::ProtectedDestination => BackupError::ProtectedDestination,
        ExportError::DestinationExists => BackupError::DestinationExists,
        ExportError::Io(err) => BackupError::Io(err.to_string()),
    })
}

fn validate_bookmarks(raw: &[PinnedBookmark]) -> Result<Vec<PinnedBookmark>, BackupError> {
    crate::bookmarks::validate_and_normalize_bookmarks(raw, true)
        .map_err(BackupError::InvalidBookmarks)
}

/// Decodes and validates a [`ProfileBundle`] from raw UTF-8 JSON bytes without mutating disk or stores.
pub fn inspect_backup_bundle(bytes: &[u8]) -> Result<ValidatedBundle, BackupError> {
    inspect_selected_backup(bytes, BackupSelection::all())
}

/// Check the entire JSON envelope and all duplicate keys and size limits.
/// Only selected sections must match their content schemas. A malformed
/// selected section aborts the whole restore before any write is prepared.
pub fn inspect_selected_backup(
    bytes: &[u8],
    selection: BackupSelection,
) -> Result<ValidatedBundle, BackupError> {
    let mut document: serde_json::Value =
        bounded_json::decode(bytes, MAX_BACKUP_BYTES).map_err(|err| match err {
            BoundedJsonError::QuotaExceeded => BackupError::TooLarge,
            BoundedJsonError::Invalid => BackupError::InvalidJson,
        })?;
    let fields = document
        .get_mut("sections")
        .and_then(serde_json::Value::as_object_mut)
        .ok_or(BackupError::InvalidJson)?;
    if !selection.settings {
        fields.remove("settings_conf");
    }
    if !selection.keymap {
        fields.remove("keymap_json");
    }
    if !selection.bookmarks {
        fields.remove("bookmarks");
    }
    // Decode presets separately to report an invalid entry as a section
    // error, so the user can choose to restore the other sections.
    let presets = fields.remove("presets");
    let mut bundle: ProfileBundle =
        serde_json::from_value(document).map_err(|_| BackupError::InvalidJson)?;
    if bundle.schema_version != BACKUP_SCHEMA_VERSION {
        return Err(BackupError::UnsupportedSchemaVersion(bundle.schema_version));
    }
    if bundle.app_version.is_empty()
        || has_control_or_bidi(&bundle.app_version)
        || bundle.app_version.len() > 64
    {
        return Err(BackupError::InvalidJson);
    }
    if selection.presets
        && let Some(raw) = presets
    {
        bundle.sections.presets = serde_json::from_value(raw)
            .map_err(|_| BackupError::InvalidPresets("invalid preset data".into()))?;
    }
    if bundle.sections.is_empty() {
        return Err(BackupError::EmptyBundle);
    }

    let settings = match &bundle.sections.settings_conf {
        Some(conf) => {
            if has_conf_forbidden_chars(conf) {
                return Err(BackupError::InvalidSettings(
                    "settings_conf contains disallowed control or bidi characters".into(),
                ));
            }
            let parsed =
                Settings::parse_backup_conf_text(conf).map_err(BackupError::InvalidSettings)?;
            Some(parsed)
        }
        None => None,
    };

    let keymap = match &bundle.sections.keymap_json {
        Some(raw_km) => Some(
            Keymap::validate_import_json(raw_km)
                .map_err(|e| BackupError::InvalidKeymap(e.to_string()))?,
        ),
        None => None,
    };

    let bookmarks = match &bundle.sections.bookmarks {
        Some(list) => Some(validate_bookmarks(list)?),
        None => None,
    };

    let presets = match bundle.sections.presets.take() {
        Some(list) => {
            let validated =
                validate_custom_presets_list(list).map_err(BackupError::InvalidPresets)?;
            bundle.sections.presets = Some(validated.clone());
            Some(validated)
        }
        None => None,
    };

    let summary = BackupSummary {
        has_settings: settings.is_some(),
        keymap_override_count: keymap.as_ref().map(ValidatedKeymap::custom_target_count),
        bookmark_count: bookmarks.as_ref().map(Vec::len),
        preset_count: presets.as_ref().map(Vec::len),
    };

    Ok(ValidatedBundle {
        bundle,
        settings,
        keymap,
        bookmarks,
        presets,
        summary,
    })
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use crate::bookmarks::PinnedBookmark;
    use crate::keymap::{Keymap, KeymapScheme};
    use crate::media_uri::MediaUri;
    use crate::settings::Settings;

    use super::{
        BACKUP_SCHEMA_VERSION, BackupError, BackupSelection, MAX_BACKUP_BYTES,
        export_profile_bundle, inspect_backup_bundle, serialize_profile_bundle, write_backup_file,
    };

    #[test]
    fn backup_keeps_live_profile_files_intact() {
        // The profile is fixed for the lifetime of the process. Exercise the
        // real save path without changing another test's environment.
        let Some(root) = std::env::var_os("IRIS_TEST_BACKUP_ROOT") else {
            let dir = crate::test_util::TestDir::new("backup-export");
            let (_, name) = concat!(module_path!(), "::backup_keeps_live_profile_files_intact")
                .split_once("::")
                .unwrap();
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", name, "--nocapture"])
                .env("IRIS_TEST_BACKUP_ROOT", dir.path())
                .env("IRIS_SETTINGS", dir.join("live/custom.json"))
                .env("IRIS_KEYMAP", dir.join("keys.json"))
                .env_remove("IRIS_PRESETS")
                .status()
                .unwrap();
            assert!(status.success());
            assert_eq!(
                std::fs::read(dir.join("live/backup.json")).unwrap(),
                b"export"
            );
            return;
        };
        let root = std::path::PathBuf::from(root);
        assert_eq!(root.parent(), Some(std::env::temp_dir().as_path()));
        assert!(
            root.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("iris-backup-export-")
        );
        let live = root.join("live");
        assert_eq!(crate::fs_util::data_dir().unwrap(), live);
        std::fs::create_dir(&live).unwrap();
        let queue = live.join("queue.json");
        std::fs::write(&queue, b"saved").unwrap();
        for name in [
            "live/queue.json",
            "live/new/../queue.json",
            "live/custom.json",
            "live/locations",
            "keys",
            "keys.json/archive",
            "live/records.tsv/../archive",
            ".iris-profile-restore/archive",
        ] {
            assert_eq!(
                write_backup_file(&root.join(name), "export"),
                Err(BackupError::ProtectedDestination),
                "{name}"
            );
        }
        assert_eq!(std::fs::read(queue).unwrap(), b"saved");
        assert_eq!(std::fs::read_dir(&live).unwrap().count(), 1);
        assert!(!root.join("keys.json").exists());
        assert!(!root.join(".iris-profile-restore").exists());
        #[cfg(unix)]
        {
            // A damaged profile can already contain a directory in a file slot.
            let occupied = live.join("recent.tsv");
            std::fs::create_dir(&occupied).unwrap();
            let alias = root.join("alias");
            std::os::unix::fs::symlink(&occupied, &alias).unwrap();
            assert_eq!(
                write_backup_file(&alias.join("archive"), "export"),
                Err(BackupError::ProtectedDestination)
            );
            assert_eq!(std::fs::read_dir(occupied).unwrap().count(), 0);
        }
        write_backup_file(&live.join("backup"), "export").unwrap();
    }

    #[test]
    fn backup_export_only_replaces_the_confirmed_path() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["backup", "iris-backup-v0.0.13", "my.profile.2026"] {
            let chosen = dir.path().join(name);
            let dest = dir.path().join(format!("{name}.json"));
            write_backup_file(&chosen, "original").unwrap();
            assert!(!chosen.exists());
            assert_eq!(
                write_backup_file(&chosen, "replacement"),
                Err(BackupError::DestinationExists)
            );
            assert_eq!(std::fs::read(&dest).unwrap(), b"original");
            write_backup_file(&dest, "replacement").unwrap();
            assert_eq!(std::fs::read(&dest).unwrap(), b"replacement");
        }
        let uppercase = dir.path().join("explicit.JSON");
        std::fs::write(&uppercase, b"original").unwrap();
        write_backup_file(&uppercase, "replacement").unwrap();
        assert_eq!(std::fs::read(uppercase).unwrap(), b"replacement");
    }

    #[test]
    fn export_and_inspect_roundtrip_scrubs_screenshot_dir_and_honors_selection() {
        let settings = Settings {
            theme_id: "daylight".into(),
            screenshot_dir: "/Users/secret/Pictures".into(),
            sub_scale: 1.2,
            ..Settings::default()
        };

        let mut keymap = Keymap::default();
        keymap.scheme = KeymapScheme::Iina;
        keymap.overrides.insert("play_pause".into(), "p".into());
        keymap
            .extra_bindings
            .insert("seek_forward".into(), vec!["d".into()]);

        let bookmarks = vec![
            PinnedBookmark {
                id: "bm-1".into(),
                name: "Movies".into(),
                uri: MediaUri::Local(PathBuf::from("/media/movies")),
                folder_id: None,
            },
            PinnedBookmark {
                id: "bm-private".into(),
                name: "Tokenized".into(),
                uri: MediaUri::parse("https://cdn.example/clip.mp4?token=secret"),
                folder_id: None,
            },
        ];

        // Default selection omits bookmarks and includes custom presets.
        let bundle = export_profile_bundle(
            "0.0.11",
            BackupSelection::default(),
            &settings,
            &keymap,
            &bookmarks,
            &[],
        )
        .expect("export default");
        assert_eq!(bundle.schema_version, BACKUP_SCHEMA_VERSION);
        assert!(bundle.sections.bookmarks.is_none());
        let json = serialize_profile_bundle(&bundle).expect("serialize");
        assert!(!json.contains("/Users/secret/Pictures"));

        let parsed = inspect_backup_bundle(json.as_bytes()).expect("inspect");
        assert_eq!(parsed.settings.as_ref().unwrap().theme_id, "daylight");
        assert!(parsed.settings.as_ref().unwrap().screenshot_dir.is_empty());
        assert_eq!(parsed.summary.keymap_override_count, Some(2));
        assert_eq!(
            parsed
                .keymap
                .as_ref()
                .unwrap()
                .extra_bindings
                .get("seek_forward"),
            Some(&vec!["d".to_string()])
        );
        assert_eq!(parsed.summary.bookmark_count, None);
        assert_eq!(parsed.summary.preset_count, Some(0));
        assert!(parsed.summary.has_settings);

        // Full selection includes only non-private bookmarks.
        let full = export_profile_bundle(
            "0.0.11",
            BackupSelection::all(),
            &settings,
            &keymap,
            &bookmarks,
            &[],
        )
        .expect("export all");
        let full_json = serialize_profile_bundle(&full).expect("serialize full");
        let full_parsed = inspect_backup_bundle(full_json.as_bytes()).expect("inspect full");
        assert_eq!(full_parsed.summary.bookmark_count, Some(1));
        assert_eq!(full_parsed.summary.preset_count, Some(0));
        assert!(
            full_parsed.summary.has_settings && full_parsed.summary.keymap_override_count.is_some()
        );
        assert_eq!(full_parsed.bookmarks.as_ref().unwrap()[0].id, "bm-1");
    }

    #[test]
    fn backup_roundtrips_plugin_source_root_without_accepting_invalid_entries() {
        let root = PinnedBookmark {
            id: "bm-1".into(),
            name: "NAS".into(),
            uri: MediaUri::Plugin {
                plugin_id: "iris.webdav".into(),
                source_id: "home".into(),
                entry_id: String::new(),
            },
            folder_id: None,
        };
        assert!(!root.uri.may_share_identity());
        let explicit_root = PinnedBookmark {
            id: "bm-2".into(),
            folder_id: Some(String::new()),
            ..root.clone()
        };
        let bookmarks = vec![root, explicit_root];
        let bundle = export_profile_bundle(
            "1",
            BackupSelection {
                bookmarks: true,
                settings: false,
                keymap: false,
                presets: false,
            },
            &Settings::default(),
            &Keymap::default(),
            &bookmarks,
            &[],
        )
        .unwrap();
        let json = serialize_profile_bundle(&bundle).unwrap();
        let parsed = inspect_backup_bundle(json.as_bytes()).unwrap();
        assert_eq!(parsed.bookmarks, Some(bookmarks));
        let mut missing_entry = serde_json::to_value(&bundle).unwrap();
        missing_entry["sections"]["bookmarks"][1]["folder_id"] = "Movies".into();
        assert!(inspect_backup_bundle(missing_entry.to_string().as_bytes()).is_err());
        for invalid in [
            "iris-plugin://iris.webdav/home",
            "iris-plugin://iris.webdav/home/%ff",
            "iris-plugin://iris.webdav//",
        ] {
            let bad = json.replace("iris-plugin://iris.webdav/home/", invalid);
            assert!(inspect_backup_bundle(bad.as_bytes()).is_err(), "{invalid}");
        }
    }

    #[test]
    fn section_selection_never_skips_envelope_or_quota_checks() {
        let settings_only = BackupSelection {
            settings: true,
            keymap: false,
            bookmarks: false,
            presets: false,
        };
        let parse = |json: &str| super::inspect_selected_backup(json.as_bytes(), settings_only);
        let partial = r#"{"schema_version":1,"app_version":"1","sections":{"settings_conf":"theme_id = daylight","keymap_json":"broken","bookmarks":false,"presets":[{}]}}"#;
        let decoded = parse(partial).unwrap();
        assert!(
            decoded.summary.has_settings
                && decoded.summary.keymap_override_count.is_none()
                && decoded.summary.bookmark_count.is_none()
                && decoded.summary.preset_count.is_none()
        );
        assert_eq!(decoded.settings.unwrap().theme_id, "daylight");
        assert!(
            decoded.keymap.is_none() && decoded.bookmarks.is_none() && decoded.presets.is_none()
        );
        assert!(inspect_backup_bundle(partial.as_bytes()).is_err());
        let duplicate = partial.replace("[{}]", r#"[{"id":"a","id":"b"}]"#);
        assert_eq!(parse(&duplicate), Err(BackupError::InvalidJson));
        let unknown = partial.replace("presets", "other");
        assert_eq!(parse(&unknown), Err(BackupError::InvalidJson));
        assert_eq!(
            parse(&" ".repeat(MAX_BACKUP_BYTES + 1)),
            Err(BackupError::TooLarge)
        );
    }

    #[test]
    fn reject_settings_that_cannot_survive_a_backup_import() {
        for conf in ["ui_size = huge", "future_hdr_profile = custom"] {
            let input = serde_json::json!({
                "schema_version": 1,
                "app_version":"0.0.99",
                "sections": {"settings_conf":conf}
            });
            assert!(
                matches!(
                    inspect_backup_bundle(input.to_string().as_bytes()),
                    Err(BackupError::InvalidSettings(_))
                ),
                "{conf}"
            );
        }
    }

    #[test]
    fn inspect_rejects_oversize_unknown_fields_duplicates_bad_schema_and_bidi() {
        // Oversize > 2 MiB
        let big = vec![b' '; MAX_BACKUP_BYTES + 1];
        assert_eq!(inspect_backup_bundle(&big), Err(BackupError::TooLarge));

        // Unknown top-level field
        let unknown = br#"{"schema_version":1,"app_version":"0.0.40","extra":true,"sections":{"settings_conf":"theme_id = oled\n"}}"#;
        assert_eq!(
            inspect_backup_bundle(unknown),
            Err(BackupError::InvalidJson)
        );

        // Unknown section rejected strictly
        let unknown_section =
            br#"{"schema_version":1,"app_version":"0.0.40","sections":{"custom_presets":[]}}"#;
        assert_eq!(
            inspect_backup_bundle(unknown_section),
            Err(BackupError::InvalidJson)
        );

        // Duplicate JSON keys
        let dup = br#"{"schema_version":1,"schema_version":1,"app_version":"0.0.40","sections":{"settings_conf":"theme_id = oled\n"}}"#;
        assert_eq!(inspect_backup_bundle(dup), Err(BackupError::InvalidJson));

        // Unsupported schema version
        let v2 = br#"{"schema_version":2,"app_version":"0.0.40","sections":{"settings_conf":"theme_id = oled\n"}}"#;
        assert_eq!(
            inspect_backup_bundle(v2),
            Err(BackupError::UnsupportedSchemaVersion(2))
        );

        // Empty sections
        let empty = br#"{"schema_version":1,"app_version":"0.0.40","sections":{}}"#;
        assert_eq!(inspect_backup_bundle(empty), Err(BackupError::EmptyBundle));

        // Malformed settings syntax rejected
        let bad_conf = br#"{"schema_version":1,"app_version":"0.0.40","sections":{"settings_conf":"missing_equals\n"}}"#;
        assert!(matches!(
            inspect_backup_bundle(bad_conf),
            Err(BackupError::InvalidSettings(_))
        ));

        // Bidi override inside settings_conf
        let bidi_conf = "{\"schema_version\":1,\"app_version\":\"0.0.40\",\"sections\":{\"settings_conf\":\"theme_id = oled\\u202e\\n\"}}";
        assert!(matches!(
            inspect_backup_bundle(bidi_conf.as_bytes()),
            Err(BackupError::InvalidSettings(_))
        ));

        // Private tokenized bookmark URI rejected
        let priv_bm = br#"{"schema_version":1,"app_version":"0.0.40","sections":{"bookmarks":[{"id":"bm-1","name":"Secret","uri":"https://a.test/v.mp4?token=123"}]}}"#;
        assert!(matches!(
            inspect_backup_bundle(priv_bm),
            Err(BackupError::InvalidBookmarks(_))
        ));
    }

    #[test]
    fn export_rejects_metadata_and_sections_that_import_would_reject() {
        let settings = Settings::default();
        let keymap = Keymap::default();
        let selection = BackupSelection {
            settings: false,
            keymap: false,
            bookmarks: true,
            presets: false,
        };
        let bookmark = |id: String, name: String| PinnedBookmark {
            id,
            name,
            uri: MediaUri::Local(PathBuf::from("/media/movies")),
            folder_id: None,
        };

        assert_eq!(
            export_profile_bundle(
                "0.0.11\u{202e}",
                selection,
                &settings,
                &keymap,
                &[bookmark("bm-1".into(), "Movies".into())],
                &[],
            ),
            Err(BackupError::InvalidJson)
        );

        let too_many = (0..=super::MAX_BACKUP_BOOKMARKS)
            .map(|ix| bookmark(format!("bm-{ix}"), "Movies".into()))
            .collect::<Vec<_>>();
        assert!(matches!(
            export_profile_bundle("0.0.11", selection, &settings, &keymap, &too_many, &[],),
            Err(BackupError::InvalidBookmarks(_))
        ));

        for invalid in [
            PinnedBookmark {
                uri: MediaUri::parse("https://example.org/clip%ZZ"),
                ..bookmark("bm-1".into(), "Stream".into())
            },
            PinnedBookmark {
                uri: MediaUri::parse("iris-plugin://iris.webdav//"),
                ..bookmark("bm-1".into(), "NAS".into())
            },
            bookmark("bm-1".into(), "Movies\n".into()),
        ] {
            assert!(matches!(
                export_profile_bundle("0.0.11", selection, &settings, &keymap, &[invalid], &[]),
                Err(BackupError::InvalidBookmarks(_))
            ));
        }
    }
}
