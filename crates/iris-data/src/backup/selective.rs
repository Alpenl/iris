//! Selective portable backup and restore for settings, shortcuts, workspace
//! presets, and favorite bookmarks. Never exports credentials, device state,
//! plugin secrets, playback history, or queue data.
use crate::{
    config::{Config, DeviceFile, Preferences, SavedKeymap, SavedPresets, external},
    db::{Database, DbError, favorite_key},
};
use iris_base::{
    bounded_json,
    fs_util::{self, new_file::NewFile},
};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeSet, path::Path};

pub const SELECTIVE_BACKUP_LIMIT: usize = 2 << 20;
const BUNDLE_VERSION: u8 = 1;
const MAX_BOOKMARKS: usize = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BackupSections {
    pub settings: bool,
    pub shortcuts: bool,
    pub presets: bool,
    pub bookmarks: bool,
}

impl Default for BackupSections {
    fn default() -> Self {
        Self {
            settings: true,
            shortcuts: true,
            presets: true,
            bookmarks: true,
        }
    }
}

impl BackupSections {
    pub fn any(self) -> bool {
        self.settings || self.shortcuts || self.presets || self.bookmarks
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SelectiveBackupReport {
    pub settings: bool,
    pub shortcuts: bool,
    pub presets: usize,
    pub bookmarks: usize,
    pub bytes: u64,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Bundle {
    version: u8,
    settings: Option<Preferences>,
    shortcuts: Option<SavedKeymap>,
    presets: Option<SavedPresets>,
    bookmarks: Option<Vec<String>>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Archive {
    payload: Bundle,
    digest: [u8; 32],
}

impl Bundle {
    fn digest(&self) -> Result<[u8; 32], DbError> {
        let bytes =
            bounded_json::encode(self, SELECTIVE_BACKUP_LIMIT).map_err(|_| DbError::Limit)?;
        ring::digest::digest(&ring::digest::SHA256, &bytes)
            .as_ref()
            .try_into()
            .map_err(|_| DbError::Corrupt)
    }

    fn sections(&self) -> BackupSections {
        BackupSections {
            settings: self.settings.is_some(),
            shortcuts: self.shortcuts.is_some(),
            presets: self.presets.is_some(),
            bookmarks: self.bookmarks.is_some(),
        }
    }
}

fn read_archive(path: &Path) -> Result<(Bundle, u64), DbError> {
    if !path.is_absolute()
        || path
            .components()
            .any(|c| c == std::path::Component::ParentDir)
    {
        return Err(DbError::Invalid);
    }
    let meta = path.symlink_metadata()?;
    if fs_util::is_symlink_or_reparse(&meta) || !meta.is_file() {
        return Err(DbError::Invalid);
    }
    let bytes = fs_util::read_stamped_file_bounded(path, SELECTIVE_BACKUP_LIMIT)?
        .ok_or(DbError::Invalid)?
        .0;
    let size = bytes.len() as u64;
    let archive: Archive =
        bounded_json::decode_exact(&bytes, SELECTIVE_BACKUP_LIMIT).map_err(|_| DbError::Corrupt)?;
    if archive.payload.version != BUNDLE_VERSION || archive.payload.digest()? != archive.digest {
        return Err(DbError::Corrupt);
    }
    Ok((archive.payload, size))
}

fn validate_bookmarks(items: &[String]) -> Result<(), DbError> {
    if items.len() > MAX_BOOKMARKS {
        return Err(DbError::Limit);
    }
    let mut seen = BTreeSet::new();
    for uri in items {
        let _ = favorite_key(uri)?;
        if !seen.insert(uri.as_str()) {
            return Err(DbError::Corrupt);
        }
    }
    Ok(())
}

fn read_validated<T: serde::de::DeserializeOwned + Serialize + 'static>(
    mut file: DeviceFile<'_>,
    validate: impl FnOnce(&T) -> std::io::Result<()>,
) -> Result<Option<T>, DbError> {
    let saved = file.read::<T>()?;
    if let Some(ref value) = saved {
        validate(value)?;
    }
    Ok(saved)
}

fn commit_device_file<T: serde::de::DeserializeOwned + Serialize + 'static>(
    mut file: DeviceFile<'_>,
    value: &T,
) -> Result<(), DbError> {
    let _ = file.read::<T>()?;
    file.commit(value)?;
    Ok(())
}

/// Inspect which sections are stored in a verified selective backup file.
pub fn preview_selective_sections(source: &Path) -> Result<BackupSections, DbError> {
    let (bundle, _) = read_archive(source)?;
    Ok(bundle.sections())
}

/// Export only the requested real sections into a brand-new external file.
pub fn export_selective(
    db: &Database<'_>,
    destination: &Path,
    sections: BackupSections,
) -> Result<SelectiveBackupReport, DbError> {
    if !sections.any() {
        return Err(DbError::Invalid);
    }
    let parent = destination.parent().ok_or(DbError::Invalid)?;
    let folder = external(db.profile(), parent)?;
    let leaf = destination.file_name().ok_or(DbError::Invalid)?;
    let target_path = folder.join(leaf);
    let profile = db.profile();

    let payload = Bundle {
        version: BUNDLE_VERSION,
        settings: sections
            .settings
            .then(|| Config::open(profile).map(|c| c.preferences().clone()))
            .transpose()?,
        shortcuts: sections
            .shortcuts
            .then(|| read_validated(DeviceFile::keymap(profile)?, SavedKeymap::validate))
            .transpose()?
            .flatten(),
        presets: sections
            .presets
            .then(|| read_validated(DeviceFile::presets(profile)?, SavedPresets::validate))
            .transpose()?
            .flatten(),
        bookmarks: sections
            .bookmarks
            .then(|| {
                let items = db.list_favorites()?;
                validate_bookmarks(&items)?;
                Ok::<_, DbError>(items)
            })
            .transpose()?,
    };
    if !payload.sections().any() {
        return Err(DbError::Invalid);
    }
    let mut report = SelectiveBackupReport {
        settings: payload.settings.is_some(),
        shortcuts: payload.shortcuts.is_some(),
        presets: usize::from(payload.presets.is_some()),
        bookmarks: payload.bookmarks.as_ref().map_or(0, Vec::len),
        bytes: 0,
    };
    let digest = payload.digest()?;
    let bytes = bounded_json::encode(&Archive { payload, digest }, SELECTIVE_BACKUP_LIMIT)
        .map_err(|_| DbError::Limit)?;
    report.bytes = bytes.len() as u64;
    let _guard = profile.publish_guard()?;
    let target = NewFile::selected(&target_path)?;
    target.check_space(report.bytes)?;
    let mut pending = target.stage(report.bytes, None)?;
    pending.append(&bytes)?;
    pending.publish(|| true)?;
    Ok(report)
}

/// Restore only the intersection of `sections` and sections present in the
/// verified archive. Fails closed before any write if any selected section
/// is malformed or exceeds bounds.
pub fn restore_selective(
    db: &mut Database<'_>,
    source: &Path,
    sections: BackupSections,
) -> Result<SelectiveBackupReport, DbError> {
    if !sections.any() {
        return Err(DbError::Invalid);
    }
    let _ = db.writable_stamp()?;
    let (bundle, bytes) = read_archive(source)?;
    let (settings, shortcuts, presets, bookmarks) = (
        bundle.settings.filter(|_| sections.settings),
        bundle.shortcuts.filter(|_| sections.shortcuts),
        bundle.presets.filter(|_| sections.presets),
        bundle.bookmarks.filter(|_| sections.bookmarks),
    );
    if settings.is_none() && shortcuts.is_none() && presets.is_none() && bookmarks.is_none() {
        return Err(DbError::Invalid);
    }
    let check = |r: Option<std::io::Result<()>>| r.transpose().map_err(|_| DbError::Corrupt);
    check(settings.as_ref().map(Preferences::validate))?;
    check(shortcuts.as_ref().map(SavedKeymap::validate))?;
    check(presets.as_ref().map(SavedPresets::validate))?;
    bookmarks.as_deref().map(validate_bookmarks).transpose()?;

    let (profile, session) = (db.profile(), db.session_id());
    let mut report = SelectiveBackupReport {
        bytes,
        ..Default::default()
    };
    if let Some(ref prefs) = settings {
        Config::open(profile)?.replace_all(prefs)?;
        report.settings = true;
    }
    if let Some(ref map) = shortcuts {
        commit_device_file(DeviceFile::keymap(profile)?, map)?;
        report.shortcuts = true;
    }
    if let Some(ref list) = presets {
        commit_device_file(DeviceFile::presets(profile)?, list)?;
        report.presets = 1;
    }
    if let Some(ref items) = bookmarks {
        report.bookmarks = db.add_favorites_batch(session, items)?;
    }
    Ok(report)
}
