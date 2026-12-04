//! Portable configuration backup & restore bundle (`ProfileBundle`).
//!
//! Covers user configuration (`settings.conf`, custom `presets.json`, `layout.json`,
//! `keymap.json`, and optional `locations.json` bookmarks) with strict privacy
//! exclusion (never exports `CredentialVault`, plugin secrets/cookies, `records.tsv`,
//! `recent.tsv`, `annotations.json`, or `queue.json`), bounded JSON decoding (`<= 2 MiB`),
//! and control/bidi character validation.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::bookmarks::PinnedBookmark;
use crate::bounded_json::{self, BoundedJsonError};
use crate::keymap::{Keymap, KeymapScheme};
use crate::preset::{PresetManager, WorkspacePreset, is_valid_slug, sanitize_preset};
use crate::settings::Settings;

/// Current portable configuration backup schema version.
pub const BACKUP_SCHEMA_VERSION: u32 = 1;

/// Maximum accepted byte size for an imported backup bundle (`2 MiB`).
pub const MAX_BACKUP_BYTES: usize = 2 * 1024 * 1024;

/// Maximum custom presets allowed inside a single backup bundle.
pub const MAX_BACKUP_PRESETS: usize = 128;

/// Maximum pinned bookmarks allowed inside a single backup bundle.
pub const MAX_BACKUP_BOOKMARKS: usize = 256;

/// Section selection mask for exporting or importing a [`ProfileBundle`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BackupSelection {
    pub settings: bool,
    pub presets: bool,
    pub layout: bool,
    pub keymap: bool,
    pub bookmarks: bool,
}

impl Default for BackupSelection {
    fn default() -> Self {
        Self {
            settings: true,
            presets: true,
            layout: true,
            keymap: true,
            bookmarks: false,
        }
    }
}

impl BackupSelection {
    pub const fn all() -> Self {
        Self {
            settings: true,
            presets: true,
            layout: true,
            keymap: true,
            bookmarks: true,
        }
    }

    pub const fn any(&self) -> bool {
        self.settings || self.presets || self.layout || self.keymap || self.bookmarks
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
    pub custom_presets: Option<Vec<WorkspacePreset>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shell_layout: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub keymap_json: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bookmarks: Option<Vec<PinnedBookmark>>,
}

impl BackupSections {
    pub fn is_empty(&self) -> bool {
        self.settings_conf.is_none()
            && self.custom_presets.is_none()
            && self.shell_layout.is_none()
            && self.keymap_json.is_none()
            && self.bookmarks.is_none()
    }
}

/// Human-facing summary of sections present or restored from a [`ProfileBundle`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BackupSummary {
    pub has_settings: bool,
    pub preset_count: Option<usize>,
    pub has_layout: bool,
    pub keymap_override_count: Option<usize>,
    pub bookmark_count: Option<usize>,
}

impl BackupSummary {
    pub fn section_count(&self) -> usize {
        usize::from(self.has_settings)
            + usize::from(self.preset_count.is_some())
            + usize::from(self.has_layout)
            + usize::from(self.keymap_override_count.is_some())
            + usize::from(self.bookmark_count.is_some())
    }
}

/// Pre-validated bundle returned by [`inspect_backup_bundle`] before any disk writes.
#[derive(Clone, Debug, PartialEq)]
pub struct ValidatedBundle {
    pub bundle: ProfileBundle,
    pub settings: Option<Settings>,
    pub custom_presets: Option<Vec<WorkspacePreset>>,
    pub keymap: Option<(KeymapScheme, BTreeMap<String, String>)>,
    pub bookmarks: Option<Vec<PinnedBookmark>>,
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
    InvalidPresets(String),
    InvalidKeymap(String),
    InvalidBookmarks(String),
    InvalidLayout(String),
    WriteBlocked(Vec<&'static str>),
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
            Self::InvalidPresets(msg) => write!(f, "invalid presets section: {msg}"),
            Self::InvalidKeymap(msg) => write!(f, "invalid keymap section: {msg}"),
            Self::InvalidBookmarks(msg) => write!(f, "invalid bookmarks section: {msg}"),
            Self::InvalidLayout(msg) => write!(f, "invalid shell layout section: {msg}"),
            Self::WriteBlocked(files) => {
                write!(f, "config files are write-blocked: {}", files.join(", "))
            }
            Self::Io(msg) => write!(f, "backup I/O error: {msg}"),
        }
    }
}

impl std::error::Error for BackupError {}

fn is_bidi_format(ch: char) -> bool {
    matches!(
        ch,
        '\u{061C}' | '\u{200E}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
    )
}

fn has_control_or_bidi(text: &str) -> bool {
    text.chars().any(|c| c.is_control() || is_bidi_format(c))
}

fn has_conf_forbidden_chars(text: &str) -> bool {
    text.chars()
        .any(|c| (c.is_control() && !matches!(c, '\n' | '\r' | '\t')) || is_bidi_format(c))
}

/// Builds a sanitized portable [`ProfileBundle`] from the caller's clean personal baseline.
///
/// Strictly excludes credentials, plugin secrets/cookies, watch history (`records.tsv`,
/// `recent.tsv`), annotations, and play queue. Scrubs machine-local `screenshot_dir` from
/// exported `settings_conf`.
pub fn export_profile_bundle(
    app_version: &str,
    selection: BackupSelection,
    baseline_settings: &Settings,
    custom_presets: &[WorkspacePreset],
    shell_layout: Option<serde_json::Value>,
    keymap: &Keymap,
    bookmarks: &[PinnedBookmark],
) -> Result<ProfileBundle, BackupError> {
    if !selection.any() {
        return Err(BackupError::EmptyBundle);
    }
    let settings_conf = if selection.settings {
        let mut portable = baseline_settings.clone();
        portable.screenshot_dir.clear();
        Some(portable.to_conf_text())
    } else {
        None
    };

    let exported_presets = if selection.presets {
        let list: Vec<WorkspacePreset> = custom_presets
            .iter()
            .filter(|p| !p.builtin)
            .take(MAX_BACKUP_PRESETS)
            .cloned()
            .map(|mut p| {
                sanitize_preset(&mut p);
                p
            })
            .collect();
        Some(list)
    } else {
        None
    };

    let exported_layout = if selection.layout { shell_layout } else { None };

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
        let list: Vec<PinnedBookmark> = bookmarks
            .iter()
            .filter(|bm| bm.uri.may_share_identity())
            .take(MAX_BACKUP_BOOKMARKS)
            .cloned()
            .collect();
        Some(list)
    } else {
        None
    };

    let sections = BackupSections {
        settings_conf,
        custom_presets: exported_presets,
        shell_layout: exported_layout,
        keymap_json,
        bookmarks: exported_bookmarks,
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
        app_version: app_version.trim().to_owned(),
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

fn validate_custom_presets(raw: &[WorkspacePreset]) -> Result<Vec<WorkspacePreset>, BackupError> {
    if raw.len() > MAX_BACKUP_PRESETS {
        return Err(BackupError::InvalidPresets(format!(
            "preset count {} exceeds limit {MAX_BACKUP_PRESETS}",
            raw.len()
        )));
    }
    let builtin_ids: BTreeSet<String> = PresetManager::builtin_presets()
        .into_iter()
        .map(|p| p.id)
        .collect();
    let mut seen = BTreeSet::new();
    let mut out = Vec::with_capacity(raw.len());
    for item in raw {
        let id = item.id.trim();
        if has_control_or_bidi(&item.id) || !is_valid_slug(id) {
            return Err(BackupError::InvalidPresets(format!(
                "invalid preset id {:?}",
                item.id
            )));
        }
        if builtin_ids.contains(id) {
            return Err(BackupError::InvalidPresets(format!(
                "preset id collides with built-in preset {id:?}"
            )));
        }
        if !seen.insert(id.to_owned()) {
            return Err(BackupError::InvalidPresets(format!(
                "duplicate preset id {id:?}"
            )));
        }
        if has_control_or_bidi(&item.name) || has_control_or_bidi(&item.description) {
            return Err(BackupError::InvalidPresets(format!(
                "preset {id:?} contains disallowed control or bidi characters"
            )));
        }
        if item.name.len() > 128 || item.description.len() > 512 {
            return Err(BackupError::InvalidPresets(format!(
                "preset {id:?} name or description is too long"
            )));
        }
        if let Some(layout) = &item.layout
            && (layout.theme_id.as_deref().is_some_and(has_control_or_bidi)
                || layout
                    .layout_template
                    .as_deref()
                    .is_some_and(has_control_or_bidi))
        {
            return Err(BackupError::InvalidPresets(format!(
                "preset {id:?} layout contains disallowed characters"
            )));
        }
        let mut clean = item.clone();
        clean.id = id.to_owned();
        sanitize_preset(&mut clean);
        out.push(clean);
    }
    Ok(out)
}

fn validate_bookmarks(raw: &[PinnedBookmark]) -> Result<Vec<PinnedBookmark>, BackupError> {
    if raw.len() > MAX_BACKUP_BOOKMARKS {
        return Err(BackupError::InvalidBookmarks(format!(
            "bookmark count {} exceeds limit {MAX_BACKUP_BOOKMARKS}",
            raw.len()
        )));
    }
    let mut seen = BTreeSet::new();
    let mut out = Vec::with_capacity(raw.len());
    for bm in raw {
        let id = bm.id.trim();
        let name = bm.name.trim();
        if id.is_empty() || id.len() > 64 || has_control_or_bidi(&bm.id) {
            return Err(BackupError::InvalidBookmarks(format!(
                "invalid bookmark id {:?}",
                bm.id
            )));
        }
        if !seen.insert(id.to_owned()) {
            return Err(BackupError::InvalidBookmarks(format!(
                "duplicate bookmark id {id:?}"
            )));
        }
        if name.is_empty() || name.len() > 256 || has_control_or_bidi(&bm.name) {
            return Err(BackupError::InvalidBookmarks(format!(
                "invalid bookmark name for {id:?}"
            )));
        }
        if let Some(folder_id) = &bm.folder_id
            && (folder_id.len() > 512 || has_control_or_bidi(folder_id))
        {
            return Err(BackupError::InvalidBookmarks(format!(
                "invalid bookmark folder_id for {id:?}"
            )));
        }
        if !bm.uri.may_share_identity() || has_control_or_bidi(&bm.uri.to_uri_string()) {
            return Err(BackupError::InvalidBookmarks(format!(
                "bookmark {id:?} URI is private or contains disallowed characters"
            )));
        }
        out.push(PinnedBookmark {
            id: id.to_owned(),
            name: name.to_owned(),
            uri: bm.uri.clone(),
            folder_id: bm.folder_id.clone(),
        });
    }
    Ok(out)
}

/// Decodes and validates a [`ProfileBundle`] from raw UTF-8 JSON bytes without mutating disk or stores.
///
/// Note: `sections.shell_layout` is schema-validated in `iris-app` where `iris_api::ShellLayoutSpec` lives.
pub fn inspect_backup_bundle(bytes: &[u8]) -> Result<ValidatedBundle, BackupError> {
    let bundle: ProfileBundle =
        bounded_json::decode(bytes, MAX_BACKUP_BYTES).map_err(|err| match err {
            BoundedJsonError::QuotaExceeded => BackupError::TooLarge,
            BoundedJsonError::Invalid => BackupError::InvalidJson,
        })?;
    if bundle.schema_version != BACKUP_SCHEMA_VERSION {
        return Err(BackupError::UnsupportedSchemaVersion(bundle.schema_version));
    }
    if has_control_or_bidi(&bundle.app_version) || bundle.app_version.len() > 64 {
        return Err(BackupError::InvalidJson);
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
            let parsed = Settings::parse_conf_text(conf).map_err(BackupError::InvalidSettings)?;
            Some(parsed)
        }
        None => None,
    };

    let custom_presets = match &bundle.sections.custom_presets {
        Some(list) => Some(validate_custom_presets(list)?),
        None => None,
    };

    let keymap = match &bundle.sections.keymap_json {
        Some(raw) => Some(Keymap::validate_import_json(raw).map_err(BackupError::InvalidKeymap)?),
        None => None,
    };

    let bookmarks = match &bundle.sections.bookmarks {
        Some(list) => Some(validate_bookmarks(list)?),
        None => None,
    };

    let summary = BackupSummary {
        has_settings: settings.is_some(),
        preset_count: custom_presets.as_ref().map(Vec::len),
        has_layout: bundle.sections.shell_layout.is_some(),
        keymap_override_count: keymap.as_ref().map(|(_, ovr)| ovr.len()),
        bookmark_count: bookmarks.as_ref().map(Vec::len),
    };

    Ok(ValidatedBundle {
        bundle,
        settings,
        custom_presets,
        keymap,
        bookmarks,
        summary,
    })
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use crate::bookmarks::PinnedBookmark;
    use crate::keymap::{Keymap, KeymapScheme};
    use crate::media_uri::MediaUri;
    use crate::preset::{LayoutPatch, PlaybackPatch, WorkspacePreset};
    use crate::settings::Settings;

    use super::{
        BACKUP_SCHEMA_VERSION, BackupError, BackupSelection, MAX_BACKUP_BYTES,
        export_profile_bundle, inspect_backup_bundle, serialize_profile_bundle,
    };

    fn sample_custom_preset() -> WorkspacePreset {
        WorkspacePreset {
            id: "my-cinema".into(),
            name: "My Cinema".into(),
            description: "Dark room".into(),
            builtin: false,
            layout: Some(LayoutPatch {
                theme_id: Some("oled".into()),
                ..Default::default()
            }),
            playback: Some(PlaybackPatch {
                speed: Some(1.25),
                ..Default::default()
            }),
            plugins: None,
        }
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

        let presets = vec![sample_custom_preset()];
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

        // Default selection omits bookmarks.
        let bundle = export_profile_bundle(
            "0.0.11",
            BackupSelection::default(),
            &settings,
            &presets,
            Some(serde_json::json!({ "osd_anchor": "top_center" })),
            &keymap,
            &bookmarks,
        )
        .expect("export default");
        assert_eq!(bundle.schema_version, BACKUP_SCHEMA_VERSION);
        assert!(bundle.sections.bookmarks.is_none());
        let json = serialize_profile_bundle(&bundle).expect("serialize");
        assert!(!json.contains("/Users/secret/Pictures"));

        let parsed = inspect_backup_bundle(json.as_bytes()).expect("inspect");
        assert_eq!(parsed.settings.as_ref().unwrap().theme_id, "daylight");
        assert!(parsed.settings.as_ref().unwrap().screenshot_dir.is_empty());
        assert_eq!(parsed.summary.preset_count, Some(1));
        assert!(parsed.summary.has_layout);
        assert_eq!(parsed.summary.keymap_override_count, Some(1));
        assert_eq!(parsed.summary.bookmark_count, None);

        // Full selection includes only non-private bookmarks.
        let full = export_profile_bundle(
            "0.0.11",
            BackupSelection::all(),
            &settings,
            &presets,
            None,
            &keymap,
            &bookmarks,
        )
        .expect("export all");
        let full_json = serialize_profile_bundle(&full).expect("serialize full");
        let full_parsed = inspect_backup_bundle(full_json.as_bytes()).expect("inspect full");
        assert_eq!(full_parsed.summary.bookmark_count, Some(1));
        assert_eq!(full_parsed.bookmarks.as_ref().unwrap()[0].id, "bm-1");
    }

    #[test]
    fn inspect_rejects_oversize_unknown_fields_duplicates_bad_schema_and_bidi() {
        // Oversize > 2 MiB
        let big = vec![b' '; MAX_BACKUP_BYTES + 1];
        assert_eq!(inspect_backup_bundle(&big), Err(BackupError::TooLarge));

        // Unknown top-level field
        let unknown = br#"{"schema_version":1,"app_version":"0.0.11","extra":true,"sections":{"settings_conf":"theme_id = oled\n"}}"#;
        assert_eq!(
            inspect_backup_bundle(unknown),
            Err(BackupError::InvalidJson)
        );

        // Duplicate JSON keys
        let dup = br#"{"schema_version":1,"schema_version":1,"app_version":"0.0.11","sections":{"settings_conf":"theme_id = oled\n"}}"#;
        assert_eq!(inspect_backup_bundle(dup), Err(BackupError::InvalidJson));

        // Unsupported schema version
        let v2 = br#"{"schema_version":2,"app_version":"0.0.11","sections":{"settings_conf":"theme_id = oled\n"}}"#;
        assert_eq!(
            inspect_backup_bundle(v2),
            Err(BackupError::UnsupportedSchemaVersion(2))
        );

        // Empty sections
        let empty = br#"{"schema_version":1,"app_version":"0.0.11","sections":{}}"#;
        assert_eq!(inspect_backup_bundle(empty), Err(BackupError::EmptyBundle));

        // Bidi override inside settings_conf
        let bidi_conf = "{\"schema_version\":1,\"app_version\":\"0.0.11\",\"sections\":{\"settings_conf\":\"theme_id = oled\\u202e\\n\"}}";
        assert!(matches!(
            inspect_backup_bundle(bidi_conf.as_bytes()),
            Err(BackupError::InvalidSettings(_))
        ));

        // Built-in preset ID collision
        let builtin_col = br#"{"schema_version":1,"app_version":"0.0.11","sections":{"custom_presets":[{"id":"cinema","name":"Fake"}]}}"#;
        assert!(matches!(
            inspect_backup_bundle(builtin_col),
            Err(BackupError::InvalidPresets(_))
        ));

        // Private tokenized bookmark URI rejected
        let priv_bm = br#"{"schema_version":1,"app_version":"0.0.11","sections":{"bookmarks":[{"id":"bm-1","name":"Secret","uri":"https://a.test/v.mp4?token=123"}]}}"#;
        assert!(matches!(
            inspect_backup_bundle(priv_bm),
            Err(BackupError::InvalidBookmarks(_))
        ));
    }
}
