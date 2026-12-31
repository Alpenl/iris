//! External copies keep the existing record and its same-profile binding.
//! Both directions are create-only. A retry rechecks even an exact match.
use super::{BACKUP, Config, ImDocument, LIMIT, Preferences, decode_backup};
use crate::{
    Profile,
    db::{self, DbError},
    profile::{LEGACY_JOURNALS, LEGACY_LOCKS, LEGACY_SETTINGS, single_file},
};
use iris_base::fs_util::{
    self, FileStamp,
    new_file::{NewFile, content_sha256},
};
use std::{
    io,
    path::{Component, Path, PathBuf},
};

type Result<T> = std::result::Result<T, DbError>;

pub(crate) fn external(profile: &Profile, selection: &Path) -> Result<PathBuf> {
    if !selection.is_absolute() || selection.components().any(|c| c == Component::ParentDir) {
        return Err(DbError::Invalid);
    }
    let meta = selection.symlink_metadata()?;
    if fs_util::is_symlink_or_reparse(&meta) || !meta.is_dir() {
        return Err(DbError::Invalid);
    }
    let folder = selection.canonicalize()?;
    let local = profile.root()?;
    if folder.starts_with(local) || local.starts_with(&folder) {
        return Err(DbError::Invalid);
    }
    // Never write inside another selected profile or a legacy installation.
    for ancestor in folder.ancestors() {
        for name in ["profile.id", LEGACY_SETTINGS]
            .into_iter()
            .chain(LEGACY_LOCKS)
            .chain(LEGACY_JOURNALS)
        {
            match ancestor.join(name).symlink_metadata() {
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
                Ok(_) => return Err(DbError::Invalid),
            }
        }
    }
    Ok(folder)
}

struct Snapshot {
    folder: PathBuf,
    file: Option<(Vec<u8>, FileStamp)>,
}

impl Snapshot {
    fn open(profile: &Profile, directory: &Path) -> Result<Self> {
        let folder = external(profile, directory)?;
        if folder != directory {
            return Err(DbError::Invalid);
        }
        // Don't extend a library archive or an interrupted originals copy.
        let libraries = folder.ancestors().map(|parent| parent.join(db::FILE));
        for entry in std::iter::once(folder.join("works")).chain(libraries) {
            match entry.symlink_metadata() {
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
                Ok(_) => return Err(DbError::Conflict),
            }
        }
        let path = folder.join(BACKUP);
        let present = single_file(&path)?.is_some();
        let file = fs_util::read_stamped_file_bounded(&path, LIMIT)?;
        if present != file.is_some() {
            return Err(DbError::Stale);
        }
        Ok(Self { folder, file })
    }

    fn verify(&self, profile: &Profile) -> Result<()> {
        let actual = Self::open(profile, &self.folder).map_err(|_| DbError::Stale)?;
        if actual.file != self.file {
            return Err(DbError::Stale);
        }
        Ok(())
    }
}

fn backup_scope(config: &Config<'_>) -> Result<(u64, usize)> {
    let raw = config.file.bytes().ok_or(DbError::Invalid)?;
    let source_bytes = raw.len() as u64;
    let document = ImDocument::parse(std::str::from_utf8(raw).map_err(|_| DbError::Corrupt)?)
        .map_err(|_| DbError::Corrupt)?;
    let known = config
        .preferences
        .changes()
        .iter()
        .filter(|change| document.as_table().contains_key(change.field().0))
        .count();
    if known == 0 {
        return Err(DbError::Unsupported);
    }
    let omitted = document.as_table().len() - known;
    Ok((source_bytes, omitted))
}

/// Metadata only. The source bytes, profile borrow and destination handles
/// never have to cross the wait for a user's choice of backup directory.
pub struct PreferenceBackup {
    session: u64,
    stamp: FileStamp,
    digest: [u8; 32],
    write_bytes: u64,
    omitted: usize,
}

impl PreferenceBackup {
    pub const FILE: &'static str = BACKUP;

    pub fn review(profile: &Profile) -> Result<Self> {
        let config = Config::open(profile)?;
        let (_, omitted) = backup_scope(&config)?;
        let (raw, stamp) = config.file.baseline.as_ref().ok_or(DbError::Invalid)?;
        let write_bytes = config.backup_bytes()?.len() as u64;
        config.file.verify()?;
        Ok(Self {
            session: profile.session_id(),
            stamp: *stamp,
            digest: content_sha256(raw),
            write_bytes,
            omitted,
        })
    }

    pub fn write_bytes(&self) -> u64 {
        self.write_bytes
    }

    pub fn omitted(&self) -> usize {
        self.omitted
    }

    /// Only the original live session can complete the reviewed backup.
    /// The caller rechecks the picker grant and cancellation until publish.
    pub fn save(
        self,
        profile: &Profile,
        directory: &Path,
        allowed: impl Fn() -> bool,
    ) -> Result<()> {
        if profile.session_id() != self.session || !allowed() {
            return Err(DbError::Stale);
        }
        let plan = PreferenceCopy::backup(profile, directory)?;
        if plan.already_matches()
            || plan.config.stamp() != Some(self.stamp)
            || plan.config.file.bytes().map(content_sha256) != Some(self.digest)
            || plan.write_bytes != self.write_bytes
            || plan.omitted != self.omitted
        {
            return Err(DbError::Stale);
        }
        if directory.read_dir()?.next().transpose()?.is_some() {
            return Err(DbError::Conflict);
        }
        // Before staging the folder must still be empty. During publish
        // PendingFile verifies the sole entry is our own unchanged stage.
        plan.confirm_if(|staged| {
            let Ok(mut entries) = directory.read_dir() else {
                return false;
            };
            (!staged || matches!(entries.next(), Some(Ok(_))))
                && entries.next().is_none()
                && allowed()
        })
    }
}

enum Step {
    WriteBackup(NewFile, Vec<u8>),
    RestoreMissing(Box<Preferences>),
    AlreadyMatches,
}

/// A one-shot preview. It retains the original settings, the selected file
/// and any new destination handle until confirmation or cancellation.
pub struct PreferenceCopy<'p> {
    config: Config<'p>,
    selected: Snapshot,
    step: Step,
    source_bytes: u64,
    write_bytes: u64,
    omitted: usize,
}

impl<'p> PreferenceCopy<'p> {
    /// Require at least one saved, supported preference. A missing or
    /// unrecognized configuration must not turn into a backup of defaults.
    pub fn backup(profile: &'p Profile, directory: &Path) -> Result<Self> {
        let config = Config::open(profile)?;
        let (source_bytes, omitted) = backup_scope(&config)?;
        let selected = Snapshot::open(profile, directory)?;
        let (step, write_bytes) = if let Some((bytes, _)) = &selected.file {
            if decode_backup(bytes, profile.id())? != config.preferences {
                return Err(DbError::Conflict);
            }
            (Step::AlreadyMatches, 0)
        } else {
            let bytes = config.backup_bytes()?;
            let size = bytes.len() as u64;
            let target = NewFile::selected(&selected.folder.join(BACKUP))?;
            target.check_space(size)?;
            (Step::WriteBackup(target, bytes), size)
        };
        Ok(Self {
            config,
            selected,
            step,
            source_bytes,
            write_bytes,
            omitted,
        })
    }

    /// Restore only an absent settings file. A different existing document
    /// (including data we cannot read losslessly) always stays in place.
    pub fn restore(profile: &'p Profile, directory: &Path) -> Result<Self> {
        let config = Config::open(profile)?;
        let selected = Snapshot::open(profile, directory)?;
        let (bytes, _) = selected.file.as_ref().ok_or(DbError::Invalid)?;
        let source_bytes = bytes.len() as u64;
        let preferences = decode_backup(bytes, profile.id())?;
        let (step, write_bytes) = if config.file.bytes().is_none() {
            let size = config.preview_bytes(&preferences.changes())? as u64;
            (Step::RestoreMissing(Box::new(preferences)), size)
        } else if config.preferences == preferences {
            (Step::AlreadyMatches, 0)
        } else {
            return Err(DbError::Conflict);
        };
        Ok(Self {
            config,
            selected,
            step,
            source_bytes,
            write_bytes,
            omitted: 0,
        })
    }

    pub fn transaction_id(&self) -> u64 {
        self.config.revision.opening
    }

    pub fn source_bytes(&self) -> u64 {
        self.source_bytes
    }

    pub fn write_bytes(&self) -> u64 {
        self.write_bytes
    }

    /// Unknown top-level keys or tables never leave the source document.
    pub fn omitted(&self) -> usize {
        self.omitted
    }

    pub fn already_matches(&self) -> bool {
        matches!(self.step, Step::AlreadyMatches)
    }

    pub fn confirm(self) -> Result<()> {
        self.confirm_if(|_| true)
    }

    fn confirm_if(self, allowed: impl Fn(bool) -> bool) -> Result<()> {
        let Self {
            mut config,
            selected,
            step,
            ..
        } = self;
        let profile = config.file.profile;
        config.file.verify().map_err(|_| DbError::Stale)?;
        selected.verify(profile)?;
        match step {
            Step::AlreadyMatches => {}
            Step::WriteBackup(target, bytes) => {
                let _guard = profile.publish_guard()?;
                target.check().map_err(|_| DbError::Stale)?;
                if !allowed(false) {
                    return Err(DbError::Stale);
                }
                let mut pending = target.stage(bytes.len() as u64, None)?;
                pending.append(&bytes)?;
                let mut stale = false;
                pending
                    .publish(|| {
                        stale = config.file.verify().is_err()
                            || selected.verify(profile).is_err()
                            || !allowed(true);
                        !stale
                    })
                    .map_err(|e| if stale { DbError::Stale } else { e.into() })?;
            }
            Step::RestoreMissing(preferences) => {
                config
                    .apply(config.revision(), &preferences.changes(), || {
                        selected.verify(profile).map_err(|_| super::conflict())
                    })
                    .map_err(|e| match e.kind() {
                        io::ErrorKind::AlreadyExists => DbError::Stale,
                        _ => e.into(),
                    })?;
            }
        }
        Ok(())
    }
}
