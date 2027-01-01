//! Selective portable backup and restore for settings, shortcuts, workspace
//! presets, and favorite bookmarks. Never exports credentials, device state,
//! plugin secrets, playback history, or queue data.
use crate::{
    config::{Change, Config, DeviceFile, Preferences, SavedKeymap, external},
    db::{Database, DbError, favorite_key},
    profile::single_file,
};
use iris_base::{
    bounded_json,
    fs_util::{
        self, FileStamp,
        new_file::{NewFile, content_sha256},
    },
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    io,
    path::{Path, PathBuf},
};

pub const SELECTIVE_BACKUP_LIMIT: usize = 2 << 20;
const BUNDLE_VERSION: u8 = 2;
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
    preset: Option<String>,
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
            presets: self.preset.is_some(),
            bookmarks: self.bookmarks.is_some(),
        }
    }
}

/// The host owns the semantics of both portable documents. Use the same
/// readers as the shortcut editor and the personal workspace import.
#[derive(Clone, Copy)]
pub struct SelectionChecks {
    pub shortcuts: fn(&SavedKeymap) -> bool,
    pub preset: fn(&str) -> bool,
}

impl Bundle {
    fn report(&self, bytes: u64) -> SelectiveBackupReport {
        SelectiveBackupReport {
            settings: self.settings.is_some(),
            shortcuts: self.shortcuts.is_some(),
            presets: usize::from(self.preset.is_some()),
            bookmarks: self.bookmarks.as_ref().map_or(0, Vec::len),
            bytes,
        }
    }

    fn validate(&self, checks: SelectionChecks) -> Result<(), DbError> {
        if !self.sections().any() {
            return Err(DbError::Invalid);
        }
        if let Some(settings) = &self.settings {
            settings.validate()?;
            if !settings.screenshot_dir.is_empty() {
                return Err(DbError::Corrupt);
            }
        }
        validate_keys(self.shortcuts.as_ref(), checks)?;
        if self.preset.as_deref().is_some_and(|p| !(checks.preset)(p)) {
            return Err(DbError::Corrupt);
        }
        if let Some(items) = &self.bookmarks {
            if items.len() > MAX_BOOKMARKS {
                return Err(DbError::Limit);
            }
            let mut seen = BTreeSet::new();
            for uri in items {
                favorite_key(uri)?;
                let local = Path::new(uri).is_absolute()
                    || (uri.starts_with("file:///") && !uri.contains(['?', '#']));
                if !local || !seen.insert(uri) {
                    return Err(DbError::Corrupt);
                }
            }
        }
        Ok(())
    }
}

fn validate_keys(saved: Option<&SavedKeymap>, checks: SelectionChecks) -> Result<(), DbError> {
    if saved.is_some_and(|k| k.validate().is_err() || !(checks.shortcuts)(k)) {
        return Err(DbError::Corrupt);
    }
    Ok(())
}

/// Export to a new file. A personal preset lives in its owner window,
/// whereas the saved keyboard, preferences and favorites belong to the profile.
pub fn export_selective(
    db: &Database<'_>,
    destination: &Path,
    sections: BackupSections,
    preset: Option<String>,
    checks: SelectionChecks,
) -> Result<SelectiveBackupReport, DbError> {
    let profile = db.profile();
    let parent = destination.parent().ok_or(DbError::Invalid)?;
    let folder = external(profile, parent)?;
    let target_path = folder.join(destination.file_name().ok_or(DbError::Invalid)?);
    let config = sections
        .settings
        .then(|| Config::open(profile))
        .transpose()?;
    let mut keys = sections
        .shortcuts
        .then(|| DeviceFile::keymap(profile))
        .transpose()?;
    let payload = Bundle {
        version: BUNDLE_VERSION,
        settings: config.as_ref().map(|c| {
            let mut value = c.preferences().clone();
            // Granting write access to a local directory isn't portable.
            value.screenshot_dir.clear();
            value
        }),
        shortcuts: keys.as_mut().map(DeviceFile::read).transpose()?.flatten(),
        preset: preset.filter(|_| sections.presets),
        bookmarks: sections
            .bookmarks
            .then(|| db.list_favorites())
            .transpose()?,
    };
    payload.validate(checks)?;
    let mut report = payload.report(0);
    let digest = payload.digest()?;
    let bytes = bounded_json::encode(&Archive { payload, digest }, SELECTIVE_BACKUP_LIMIT)
        .map_err(|_| DbError::Limit)?;
    report.bytes = bytes.len() as u64;
    let _guard = profile.publish_guard()?;
    let target = NewFile::selected(&target_path)?;
    target.check_space(report.bytes)?;
    let mut pending = target.stage(report.bytes, None)?;
    pending.append(&bytes)?;
    pending.publish(|| {
        config.as_ref().is_none_or(|c| c.verify().is_ok())
            && keys.as_ref().is_none_or(|k| k.verify().is_ok())
            && external(profile, parent).is_ok_and(|p| p == folder)
    })?;
    Ok(report)
}

struct Source {
    path: PathBuf,
    stamp: FileStamp,
    digest: [u8; 32],
}

impl Source {
    fn read(path: &Path) -> Result<(Vec<u8>, FileStamp), DbError> {
        if !path.is_absolute()
            || path
                .components()
                .any(|c| c == std::path::Component::ParentDir)
        {
            return Err(DbError::Invalid);
        }
        single_file(path)?.ok_or(DbError::Invalid)?;
        let (bytes, stamp) = fs_util::read_stamped_file_bounded(path, SELECTIVE_BACKUP_LIMIT)?
            .ok_or(DbError::Invalid)?;
        if single_file(path)?.is_none() || FileStamp::read(path)? != Some(stamp) {
            return Err(DbError::Stale);
        }
        Ok((bytes, stamp))
    }

    fn verify(&self) -> Result<(), DbError> {
        let (bytes, stamp) = Self::read(&self.path).map_err(|_| DbError::Stale)?;
        (stamp == self.stamp && content_sha256(&bytes) == self.digest)
            .then_some(())
            .ok_or(DbError::Stale)
    }
}

#[derive(PartialEq)]
struct Keys {
    stamp: Option<FileStamp>,
    saved: Option<SavedKeymap>,
}

impl Keys {
    fn read(file: &mut DeviceFile<'_>) -> Result<Self, DbError> {
        Ok(Self {
            stamp: file.stamp(),
            saved: file.read()?,
        })
    }
}

/// An immutable proposal. Reading it does not open a second preference
/// writer. The window owns the personal preset, including its change check.
pub struct SelectiveRestore {
    session: u64,
    source: Source,
    bundle: Bundle,
    report: SelectiveBackupReport,
    settings: Option<FileStamp>,
    keys: Option<Keys>,
    favorites: Option<Vec<String>>,
}

impl SelectiveRestore {
    pub fn review(
        db: &Database<'_>,
        path: &Path,
        sections: BackupSections,
        checks: SelectionChecks,
    ) -> Result<Self, DbError> {
        db.writable_stamp()?;
        let (bytes, stamp) = Source::read(path)?;
        let source = Source {
            path: path.into(),
            stamp,
            digest: content_sha256(&bytes),
        };
        let Archive { payload, digest } =
            bounded_json::decode_exact(&bytes, SELECTIVE_BACKUP_LIMIT)
                .map_err(|_| DbError::Corrupt)?;
        if payload.version != BUNDLE_VERSION || payload.digest()? != digest {
            return Err(DbError::Corrupt);
        }
        let bundle = Bundle {
            version: payload.version,
            settings: payload.settings.filter(|_| sections.settings),
            shortcuts: payload.shortcuts.filter(|_| sections.shortcuts),
            preset: payload.preset.filter(|_| sections.presets),
            bookmarks: payload.bookmarks.filter(|_| sections.bookmarks),
        };
        bundle.validate(checks)?;
        let settings = bundle
            .settings
            .as_ref()
            .map(|prefs| {
                let config = Config::open(db.profile())?;
                let changes = portable_changes(prefs, &config);
                if !changes.is_empty() {
                    config.preview_bytes(&changes)?;
                }
                Ok::<_, DbError>(config.stamp())
            })
            .transpose()?
            .flatten();
        let keys = bundle
            .shortcuts
            .as_ref()
            .map(|_| {
                let keys = Keys::read(&mut DeviceFile::keymap(db.profile())?)?;
                validate_keys(keys.saved.as_ref(), checks)?;
                Ok::<_, DbError>(keys)
            })
            .transpose()?;
        let mut report = bundle.report(bytes.len() as u64);
        let favorites = bundle
            .bookmarks
            .as_ref()
            .map(|items| {
                let current = db.list_favorites()?;
                let seen: BTreeSet<_> = current.iter().collect();
                report.bookmarks = items.iter().filter(|item| !seen.contains(*item)).count();
                Ok::<_, DbError>(current)
            })
            .transpose()?;
        Ok(Self {
            session: db.session_id(),
            source,
            bundle,
            report,
            settings,
            keys,
            favorites,
        })
    }

    pub fn report(&self) -> SelectiveBackupReport {
        self.report
    }

    pub fn preset(&self) -> Option<&str> {
        self.bundle.preset.as_deref()
    }

    /// Recheck every selected target before the first write. Independent
    /// destinations use checked publications and unchanged sections are
    /// skipped, so a retry after interruption can complete missing work.
    pub fn confirm(
        self,
        db: &mut Database<'_>,
        config: Option<&mut Config<'_>>,
    ) -> Result<SelectiveBackupReport, DbError> {
        db.writable_stamp()?;
        if self.session != db.session_id() {
            return Err(DbError::Stale);
        }
        let settings = if let Some(prefs) = self.bundle.settings.as_ref() {
            let config = config
                .filter(|c| c.profile().session_id() == self.session && c.stamp() == self.settings)
                .ok_or(DbError::Stale)?;
            config.verify().map_err(|_| DbError::Stale)?;
            Some((portable_changes(prefs, config), config))
        } else {
            None
        };
        let mut keys = self
            .keys
            .as_ref()
            .map(|expected| {
                let mut file = DeviceFile::keymap(db.profile())?;
                if Keys::read(&mut file)? != *expected {
                    return Err(DbError::Stale);
                }
                Ok(file)
            })
            .transpose()?;
        if let Some(expected) = self.favorites
            && db.list_favorites()? != expected
        {
            return Err(DbError::Stale);
        }
        self.source.verify()?;
        let verify = || {
            self.source
                .verify()
                .map_err(|_| io::ErrorKind::AlreadyExists.into())
        };
        if let (Some(map), Some(file)) = (&self.bundle.shortcuts, &mut keys)
            && self.keys.as_ref().and_then(|k| k.saved.as_ref()) != Some(map)
        {
            file.commit_checked(map, verify)?;
        }
        if let Some(items) = &self.bundle.bookmarks {
            self.source.verify()?;
            db.add_favorites_batch(self.session, items)?;
        }
        // The live preference writer commits last. On any prior failure it
        // still matches the snapshot held by the windows' normal edit queue.
        if let Some((changes, config)) = settings
            && !changes.is_empty()
        {
            config.apply(config.revision(), &changes, verify)?;
        }
        Ok(self.report)
    }
}

fn portable_changes(value: &Preferences, config: &Config<'_>) -> Vec<Change> {
    value
        .changes()
        .into_iter()
        .filter(|field| {
            !matches!(field, Change::ScreenshotDir(_))
                && field != &field.from_preferences(config.preferences())
        })
        .collect()
}
