//! Portable configuration backup & restore bundle (`ProfileBundle`).
//!
//! Covers user configuration (`settings.conf`, `keymap.json`, and optional
//! `locations.json` bookmarks) with strict privacy exclusion (never exports
//! `CredentialVault`, plugin secrets/cookies, `records.tsv`, `recent.tsv`,
//! `annotations.json`, or `queue.json`), bounded JSON decoding (`<= 2 MiB`),
//! and control/bidi character validation.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::bookmarks::PinnedBookmark;
use crate::bounded_json::{self, BoundedJsonError};
use crate::keymap::{Keymap, KeymapScheme};
use crate::preset::{
    WorkspacePreset, parse_custom_presets_from_values, validate_custom_presets_list,
};
use crate::settings::Settings;

/// Current portable configuration backup schema version.
pub const BACKUP_SCHEMA_VERSION: u32 = 1;

/// Maximum accepted byte size for an imported backup bundle (`2 MiB`).
pub const MAX_BACKUP_BYTES: usize = 2 * 1024 * 1024;

/// Maximum pinned bookmarks allowed inside a single backup bundle.
pub const MAX_BACKUP_BOOKMARKS: usize = 256;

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

impl BackupSummary {
    pub fn section_count(&self) -> usize {
        usize::from(self.has_settings)
            + usize::from(self.keymap_override_count.is_some())
            + usize::from(self.bookmark_count.is_some())
            + usize::from(self.preset_count.is_some())
    }
}

/// Pre-validated bundle returned by [`inspect_backup_bundle`] before any disk writes.
#[derive(Clone, Debug, PartialEq)]
pub struct ValidatedBundle {
    pub bundle: ProfileBundle,
    pub settings: Option<Settings>,
    pub keymap: Option<(KeymapScheme, BTreeMap<String, String>)>,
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
    keymap: &Keymap,
    bookmarks: &[PinnedBookmark],
    custom_presets: &[WorkspacePreset],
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

    let exported_presets = if selection.presets {
        let list: Vec<WorkspacePreset> = custom_presets
            .iter()
            .filter(|p| p.is_custom())
            .cloned()
            .collect();
        Some(list)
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

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawProfileBundle {
    schema_version: u32,
    app_version: String,
    #[serde(default)]
    exported_unix_secs: Option<u64>,
    sections: RawBackupSections,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct RawBackupSections {
    settings_conf: Option<String>,
    keymap_json: Option<String>,
    bookmarks: Option<Vec<PinnedBookmark>>,
    presets: Option<Vec<serde_json::Value>>,
}

/// Builds a separate, validated candidate for a *confirmed* partial restore. Only
/// v0.0.11 shipped these retired sections. Never alias them to modern presets or
/// let their presence relax the normal importer’s schema.
pub fn prepare_v011_restore(bytes: &[u8]) -> Result<String, BackupError> {
    let mut doc: serde_json::Value =
        bounded_json::decode(bytes, MAX_BACKUP_BYTES).map_err(|err| match err {
            BoundedJsonError::QuotaExceeded => BackupError::TooLarge,
            BoundedJsonError::Invalid => BackupError::InvalidJson,
        })?;
    if doc["app_version"] != "0.0.11" || doc["schema_version"] != BACKUP_SCHEMA_VERSION {
        return Err(BackupError::InvalidJson);
    }
    let sections = doc
        .get_mut("sections")
        .and_then(|v| v.as_object_mut())
        .ok_or(BackupError::InvalidJson)?;
    let old_presets = sections.remove("custom_presets");
    let old_layout = sections.remove("shell_layout");
    if (old_presets.is_none() && old_layout.is_none())
        || old_presets.is_some_and(|v| !v.is_array())
        || old_layout.is_some_and(|v| !v.is_object())
        || sections.contains_key("presets")
    {
        return Err(BackupError::InvalidJson);
    }

    if let Some(conf) = sections.get_mut("settings_conf") {
        let raw = conf.as_str().ok_or(BackupError::InvalidJson)?;
        *conf = serde_json::Value::String(v011_settings(raw)?);
    }
    let json = serde_json::to_string(&doc).map_err(|_| BackupError::InvalidJson)?;
    // Reject extra keys inside retained objects, including individual bookmarks.
    let _: ProfileBundle = bounded_json::decode_exact(json.as_bytes(), MAX_BACKUP_BYTES)
        .map_err(|_| BackupError::InvalidJson)?;
    let candidate = inspect_backup_bundle(json.as_bytes())?;
    if let Some(km) = candidate.bundle.sections.keymap_json {
        let map: serde_json::Value = bounded_json::decode(km.as_bytes(), MAX_BACKUP_BYTES)
            .map_err(|_| BackupError::InvalidKeymap("invalid keymap".into()))?;
        if !map
            .as_object()
            .is_some_and(|m| m.len() == 2 && m.contains_key("scheme"))
            || map["overrides"].as_object().map(|m| m.len())
                != candidate.summary.keymap_override_count
        {
            return Err(BackupError::InvalidKeymap(
                "unsupported legacy keymap".into(),
            ));
        }
    }
    Ok(json)
}

// Frozen v0.0.11 settings::FIELDS. Reject misspelled or newer keys rather than
// importing defaults for a configuration the compatibility path cannot interpret.
fn v011_settings(raw: &str) -> Result<String, BackupError> {
    const KEYS: &str = "
    directory_side directory_width directory_open remember_window_size window_width
    window_height volume speed remember_speed on_eof seek_step hwdec resume_playback
    sub_lang sub_scale sub_pos sub_font sub_border_size sub_shadow_offset sub_back_opacity
    sub_ass_override deinterlace audio_channels audio_eq_preset video_wheel ctrl_wheel
    shift_wheel middle_click video_double_click side_buttons single_click_pause
    photo_double_click_actual fullscreen_hide_ms photo_default sort_by sort_order
    screenshot_subs screenshot_format screenshot_dir always_on_top photo_filmstrip
    disabled_plugins theme_id active_preset floating_dock hide_titlebar show_titlebar_meta
    compact_controls layout_template osd_anchor audio_device volume_boost
    audio_pitch_correction ui_font_scale ui_font mono_font auto_update locale
    ";
    let mut seen = BTreeSet::new();
    let mut result = String::new();
    if has_conf_forbidden_chars(raw) {
        return Err(BackupError::InvalidSettings("invalid characters".into()));
    }
    for line in raw.lines().filter(|line| !line.trim().is_empty()) {
        let key = line
            .split_once('=')
            .map(|(key, _)| key.trim())
            .unwrap_or_default();
        if !KEYS.split_ascii_whitespace().any(|k| k == key) || !seen.insert(key) {
            return Err(BackupError::InvalidSettings(
                "unknown or duplicate legacy key".into(),
            ));
        }
        // A retired id can collide with an unrelated current preset.
        if !matches!(
            key,
            "active_preset"
                | "floating_dock"
                | "hide_titlebar"
                | "show_titlebar_meta"
                | "compact_controls"
                | "layout_template"
        ) {
            result.push_str(line);
            result.push('\n');
        }
    }
    if result.is_empty() {
        return Err(BackupError::InvalidSettings(
            "no compatible settings".into(),
        ));
    }
    Ok(result)
}

/// Decodes and validates a [`ProfileBundle`] from raw UTF-8 JSON bytes without mutating disk or stores.
pub fn inspect_backup_bundle(bytes: &[u8]) -> Result<ValidatedBundle, BackupError> {
    let raw: RawProfileBundle =
        bounded_json::decode(bytes, MAX_BACKUP_BYTES).map_err(|err| match err {
            BoundedJsonError::QuotaExceeded => BackupError::TooLarge,
            BoundedJsonError::Invalid => BackupError::InvalidJson,
        })?;
    if raw.schema_version != BACKUP_SCHEMA_VERSION {
        return Err(BackupError::UnsupportedSchemaVersion(raw.schema_version));
    }
    if has_control_or_bidi(&raw.app_version) || raw.app_version.len() > 64 {
        return Err(BackupError::InvalidJson);
    }
    if raw.sections.settings_conf.is_none()
        && raw.sections.keymap_json.is_none()
        && raw.sections.bookmarks.is_none()
        && raw.sections.presets.is_none()
    {
        return Err(BackupError::EmptyBundle);
    }

    let settings = match &raw.sections.settings_conf {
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

    let keymap = match &raw.sections.keymap_json {
        Some(raw_km) => Some(
            Keymap::validate_import_json(raw_km)
                .map_err(|e| BackupError::InvalidKeymap(e.to_string()))?,
        ),
        None => None,
    };

    let bookmarks = match &raw.sections.bookmarks {
        Some(list) => Some(validate_bookmarks(list)?),
        None => None,
    };

    let presets = match raw.sections.presets {
        Some(raw_list) => {
            let migrated =
                parse_custom_presets_from_values(raw_list).map_err(BackupError::InvalidPresets)?;
            Some(validate_custom_presets_list(migrated).map_err(BackupError::InvalidPresets)?)
        }
        None => None,
    };

    let bundle = ProfileBundle {
        schema_version: raw.schema_version,
        app_version: raw.app_version,
        exported_unix_secs: raw.exported_unix_secs,
        sections: BackupSections {
            settings_conf: raw.sections.settings_conf,
            keymap_json: raw.sections.keymap_json,
            bookmarks: raw.sections.bookmarks,
            presets: presets.clone(),
        },
    };

    let summary = BackupSummary {
        has_settings: settings.is_some(),
        keymap_override_count: keymap.as_ref().map(|(_, ovr)| ovr.len()),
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
        export_profile_bundle, inspect_backup_bundle, serialize_profile_bundle,
    };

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
        assert_eq!(parsed.summary.keymap_override_count, Some(1));
        assert_eq!(parsed.summary.bookmark_count, None);
        assert_eq!(parsed.summary.preset_count, Some(0));
        assert_eq!(parsed.summary.section_count(), 3);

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
        assert_eq!(full_parsed.summary.section_count(), 4);
        assert_eq!(full_parsed.bookmarks.as_ref().unwrap()[0].id, "bm-1");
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
        let unknown = br#"{"schema_version":1,"app_version":"0.0.11","extra":true,"sections":{"settings_conf":"theme_id = oled\n"}}"#;
        assert_eq!(
            inspect_backup_bundle(unknown),
            Err(BackupError::InvalidJson)
        );

        // Unknown retired section (`custom_presets` / `shell_layout`) rejected strictly
        let retired_section =
            br#"{"schema_version":1,"app_version":"0.0.11","sections":{"custom_presets":[]}}"#;
        assert_eq!(
            inspect_backup_bundle(retired_section),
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

        // Private tokenized bookmark URI rejected
        let priv_bm = br#"{"schema_version":1,"app_version":"0.0.11","sections":{"bookmarks":[{"id":"bm-1","name":"Secret","uri":"https://a.test/v.mp4?token=123"}]}}"#;
        assert!(matches!(
            inspect_backup_bundle(priv_bm),
            Err(BackupError::InvalidBookmarks(_))
        ));
    }

    #[test]
    fn v011_compatibility_never_accepts_ambiguous_or_unknown_sections() {
        for sections in [
            r#"{"custom_presets":[],"presets":[],"settings_conf":"speed = 1.5"}"#,
            r#"{"custom_presets":[],"future":{},"settings_conf":"speed = 1.5"}"#,
            r#"{"shell_layout":{},"custom_presets":[]}"#,
            r#"{"custom_presets":null,"settings_conf":"speed = 1.5"}"#,
            r#"{"custom_presets":[],"custom_presets":[],"settings_conf":"speed = 1.5"}"#,
            r#"{"custom_presets":[],"settings_conf":"future = yes"}"#,
            r#"{"custom_presets":[],"settings_conf":"speed = 1.5\nspeed = 2.0"}"#,
            r#"{"custom_presets":[],"keymap_json":"{\"scheme\":\"iina\",\"overrides\":{},\"extra\":1}"}"#,
            r#"{"shell_layout":{},"bookmarks":[{"id":"one","name":"A","uri":"file:///clips","extra":1}]}"#,
        ] {
            let raw =
                format!(r#"{{"schema_version":1,"app_version":"0.0.11","sections":{sections}}}"#);
            assert!(
                super::prepare_v011_restore(raw.as_bytes()).is_err(),
                "{sections}"
            );
        }
        let modern = br#"{"schema_version":1,"app_version":"0.0.34","sections":{"custom_presets":[],"settings_conf":"speed = 1.5"}}"#;
        assert_eq!(
            super::prepare_v011_restore(modern),
            Err(BackupError::InvalidJson)
        );
    }

    #[test]
    fn inspect_migrates_legacy_preset_chrome_style_hide_titlebar_and_floating_dock() {
        use crate::settings::{DockStyle, FitWindowToVideoPreference, WindowFrame};

        let legacy_bundle = br#"{
            "schema_version": 1,
            "app_version": "0.0.30",
            "sections": {
                "presets": [
                    {
                        "id": "legacy-floating",
                        "name": "Legacy Floating",
                        "layout": {
                            "theme_id": "oled",
                            "chrome_style": "floating",
                            "fit_window_to_video": "auto"
                        }
                    },
                    {
                        "id": "legacy-dual",
                        "name": "Legacy Dual",
                        "layout": {
                            "chrome_style": "dual_row"
                        }
                    },
                    {
                        "id": "legacy-titlebar",
                        "name": "Legacy Hide Titlebar",
                        "layout": {
                            "hide_titlebar": true
                        }
                    },
                    {
                        "id": "legacy-dock",
                        "name": "Legacy Floating Dock",
                        "layout": {
                            "floating_dock": true
                        }
                    }
                ]
            }
        }"#;

        let parsed = inspect_backup_bundle(legacy_bundle).expect("legacy bundle parses");
        let presets = parsed.presets.as_ref().expect("presets section");
        assert_eq!(presets.len(), 4);

        let p0 = presets[0].layout.as_ref().unwrap();
        assert_eq!(p0.window_frame, Some(WindowFrame::Frameless));
        assert_eq!(p0.dock_style, Some(DockStyle::Floating));
        assert_eq!(
            p0.fit_window_to_video,
            Some(FitWindowToVideoPreference::Off)
        );

        let p1 = presets[1].layout.as_ref().unwrap();
        assert_eq!(p1.window_frame, Some(WindowFrame::Standard));
        assert_eq!(p1.dock_style, Some(DockStyle::DualRow));

        let p2 = presets[2].layout.as_ref().unwrap();
        assert_eq!(p2.window_frame, Some(WindowFrame::Frameless));
        assert_eq!(p2.dock_style, Some(DockStyle::Standard));

        let p3 = presets[3].layout.as_ref().unwrap();
        assert_eq!(p3.window_frame, Some(WindowFrame::Frameless));
        assert_eq!(p3.dock_style, Some(DockStyle::Floating));
    }
}
