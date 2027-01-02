//! Immutable originals retain their native names, including previous revisions.
//! Unrelated loose files are left in place and counted, never copied blindly.
use super::{Report, Result};
use crate::{
    annotations::{self, FRAME_BUDGET, IMAGE_LIMIT},
    db::DbError,
    profile::single_file,
};
use iris_base::{
    fs_util::{self, FileStamp, new_file::NewFile},
    rt::CancelToken,
};
use iris_core::{annotations::NOTE_BYTES, history::valid_digest};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
};

pub(super) const MAX_FILES: usize = 65_536;

pub(super) fn directory(path: &Path) -> Result<bool> {
    let meta = match path.symlink_metadata() {
        Ok(meta) => meta,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e.into()),
    };
    if !meta.is_dir() || fs_util::is_symlink_or_reparse(&meta) || path.canonicalize()? != path {
        return Err(DbError::Invalid);
    }
    Ok(true)
}

// Keep even an empty destination pinned across user confirmation. File
// stamps alone cannot detect a replacement when every original is missing.
pub(super) fn open_directory(path: &Path) -> Result<Option<fs::File>> {
    if !directory(path)? {
        return Ok(None);
    }
    fs_util::open_directory(path)
        .map(Some)
        .map_err(|err| match err.kind() {
            ErrorKind::AlreadyExists | ErrorKind::NotADirectory | ErrorKind::InvalidInput => {
                DbError::Stale
            }
            _ => err.into(),
        })
}

pub(super) fn same_directory(root: &Path, pinned: Option<&fs::File>) -> Result<()> {
    let same = match (pinned, open_directory(root)?) {
        (None, None) => true,
        (Some(a), Some(b)) => fs_util::same_directory(a, &b)?,
        _ => false,
    };
    if same { Ok(()) } else { Err(DbError::Stale) }
}

fn stamp(path: &Path) -> Result<Option<FileStamp>> {
    let present = single_file(path)?.is_some();
    let stamp = FileStamp::read(path)?;
    if present != stamp.is_some() {
        return Err(DbError::Stale);
    }
    Ok(stamp)
}

fn digest_and_limit(name: &str) -> Option<(&str, usize)> {
    let (owner, leaf) = name.split_once('-')?;
    let (digest, extension) = leaf.split_once('.')?;
    if owner.len() != 32
        || !owner
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
        || !valid_digest(digest)
    {
        return None;
    }
    Some((
        digest,
        match extension {
            "md" => NOTE_BYTES,
            "jpg" => IMAGE_LIMIT,
            _ => return None,
        },
    ))
}

fn read(root: &Path, name: &str, expected: FileStamp) -> Result<Vec<u8>> {
    let (digest, limit) = digest_and_limit(name).ok_or(DbError::Invalid)?;
    if !directory(root)? {
        return Err(DbError::Stale);
    }
    let path = root.join(name);
    let (bytes, actual) =
        fs_util::read_stamped_file_bounded(&path, limit)?.ok_or(DbError::Stale)?;
    if expected != actual || stamp(&path)? != Some(actual) {
        return Err(DbError::Stale);
    }
    if name.ends_with(".jpg") {
        annotations::verify_jpeg(digest, &bytes)?;
    } else if std::str::from_utf8(&bytes).is_err() || annotations::sha(&bytes) != digest {
        return Err(DbError::Corrupt);
    }
    Ok(bytes)
}

pub(super) struct Originals {
    root: PathBuf,
    pinned: Option<fs::File>,
    pub files: BTreeMap<String, FileStamp>,
    // Damaged unindexed work files stay untouched on disk, pinned by stamp
    // against mid-backup replacement, and are never copied into a backup.
    pub damaged: BTreeMap<String, FileStamp>,
    // A changed omitted file must invalidate a displayed total too. Keep
    // its stamp and name private, never copy or interpret its contents.
    ignored: BTreeMap<OsString, FileStamp>,
}

impl Originals {
    fn scan(root: &Path) -> Result<Self> {
        Self::scan_checked(root, &CancelToken::new())
    }

    fn scan_checked(root: &Path, cancel: &CancelToken) -> Result<Self> {
        let mut found = Self {
            root: root.to_owned(),
            pinned: open_directory(root)?,
            files: BTreeMap::new(),
            damaged: BTreeMap::new(),
            ignored: BTreeMap::new(),
        };
        if found.pinned.is_none() {
            return Ok(found);
        }
        let mut budgets = BTreeMap::new();
        for entry in root.read_dir()? {
            if cancel.is_cancelled() {
                return Err(DbError::Stale);
            }
            if found.ignored.len() + found.files.len() >= MAX_FILES {
                return Err(DbError::Limit);
            }
            let entry = entry?;
            let leaf = entry.file_name();
            let Some(name) = leaf
                .to_str()
                .filter(|name| digest_and_limit(name).is_some())
            else {
                let stamp = FileStamp::read(&entry.path())?.ok_or(DbError::Stale)?;
                found.ignored.insert(leaf, stamp);
                continue;
            };
            let stamp = stamp(&root.join(name))?.ok_or(DbError::Stale)?;
            if name.ends_with(".jpg") {
                let budget = budgets
                    .entry(name[..32].to_owned())
                    .or_insert(FRAME_BUDGET as u64);
                *budget = budget.checked_sub(stamp.len()).ok_or(DbError::Limit)?;
            }
            found.files.insert(name.to_owned(), stamp);
        }
        same_directory(root, found.pinned.as_ref())?;
        Ok(found)
    }

    pub fn open(root: &Path, report: &mut Report) -> Result<Self> {
        Self::open_checked(root, report, &CancelToken::new(), false)
    }

    pub fn open_for_backup(root: &Path, report: &mut Report, cancel: &CancelToken) -> Result<Self> {
        Self::open_checked(root, report, cancel, true)
    }

    fn open_checked(
        root: &Path,
        report: &mut Report,
        cancel: &CancelToken,
        quarantine_damaged: bool,
    ) -> Result<Self> {
        let mut found = Self::scan_checked(root, cancel)?;
        let mut damaged = Vec::new();
        for (name, &stamp) in &found.files {
            if cancel.is_cancelled() {
                return Err(DbError::Stale);
            }
            match read(root, name, stamp) {
                Ok(_) => {}
                Err(DbError::Corrupt) if quarantine_damaged => {
                    damaged.push((name.clone(), stamp));
                }
                Err(err) => return Err(err),
            }
        }
        for (name, stamp) in damaged {
            found.files.remove(&name);
            found.damaged.insert(name, stamp);
        }
        report.damaged_originals = found.damaged.len();
        report.unrecognized = found.ignored.len();
        Ok(found)
    }

    pub fn total_bytes(&self, database: FileStamp) -> Result<u64> {
        self.files
            .values()
            .chain(self.damaged.values())
            .chain(self.ignored.values())
            .try_fold(database.len(), |total, stamp| {
                total.checked_add(stamp.len()).ok_or(DbError::Limit)
            })
    }

    pub fn text(&self, name: &str) -> Result<String> {
        let stamp = self.files.get(name).ok_or(DbError::Corrupt)?;
        String::from_utf8(read(&self.root, name, *stamp)?).map_err(|_| DbError::Corrupt)
    }

    pub fn verify(&self) -> Result<()> {
        let mut current = Self::scan(&self.root)?;
        same_directory(&self.root, self.pinned.as_ref())?;
        for (name, &stamp) in &self.damaged {
            if current.files.remove(name) != Some(stamp) {
                return Err(DbError::Stale);
            }
        }
        if current.files != self.files || current.ignored != self.ignored {
            return Err(DbError::Stale);
        }
        Ok(())
    }

    // A retry may reuse identical copies left by an interrupted attempt.
    // Preflight the entire set before publishing even the first missing file.
    pub fn plan(
        &self,
        root: PathBuf,
        selected: Option<&BTreeSet<String>>,
        report: &mut Report,
    ) -> Result<Transfer> {
        self.plan_checked(root, selected, report, &CancelToken::new())
    }

    pub fn plan_checked(
        &self,
        root: PathBuf,
        selected: Option<&BTreeSet<String>>,
        report: &mut Report,
        cancel: &CancelToken,
    ) -> Result<Transfer> {
        let mut baseline = BTreeMap::new();
        let pinned = open_directory(&root)?;
        for (name, &original) in &self.files {
            if cancel.is_cancelled() {
                return Err(DbError::Stale);
            }
            if selected.is_some_and(|set| !set.contains(name)) {
                continue;
            }
            let prior = pinned
                .is_some()
                .then(|| stamp(&root.join(name)))
                .transpose()?
                .flatten();
            if let Some(existing) = prior {
                if existing.len() != original.len()
                    || read(&root, name, existing).map_err(|_| DbError::Conflict)?
                        != read(&self.root, name, original)?
                {
                    return Err(DbError::Conflict);
                }
                report.already_present += 1;
            } else {
                report.to_copy += 1;
                report.write_bytes += original.len();
            }
            baseline.insert(name.clone(), prior);
        }
        Ok(Transfer {
            root,
            pinned,
            baseline,
        })
    }

    pub fn check_backup_destination(&self, root: &Path) -> Result<()> {
        let present = Self::scan(root)?;
        if !present.ignored.is_empty()
            || present
                .files
                .keys()
                .any(|name| !self.files.contains_key(name))
        {
            return Err(DbError::Conflict);
        }
        Ok(())
    }
}

pub(super) struct Transfer {
    root: PathBuf,
    pinned: Option<fs::File>,
    baseline: BTreeMap<String, Option<FileStamp>>,
}

impl Transfer {
    pub fn verify(&self) -> Result<()> {
        same_directory(&self.root, self.pinned.as_ref())?;
        for (name, expected) in &self.baseline {
            if stamp(&self.root.join(name))? != *expected {
                return Err(DbError::Stale);
            }
        }
        Ok(())
    }

    pub fn copy(
        &mut self,
        source: &Originals,
        profile: Option<&crate::Profile>,
        validate: impl Fn() -> Result<()>,
    ) -> Result<()> {
        self.copy_checked(source, profile, &CancelToken::new(), validate)
    }

    pub fn copy_checked(
        &mut self,
        source: &Originals,
        profile: Option<&crate::Profile>,
        cancel: &CancelToken,
        validate: impl Fn() -> Result<()>,
    ) -> Result<()> {
        if cancel.is_cancelled() {
            return Err(DbError::Stale);
        }
        validate()?;
        source.verify()?;
        self.verify()?;
        if !self.baseline.is_empty() && self.pinned.is_none() {
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                fs::DirBuilder::new().mode(0o700).create(&self.root)?;
            }
            #[cfg(not(unix))]
            fs::create_dir(&self.root)?;
            self.pinned = Some(open_directory(&self.root)?.ok_or(DbError::Stale)?);
        }
        if let Some(profile) = profile
            && self.pinned.is_some()
            && profile.works_dir()? != self.root
        {
            return Err(DbError::Stale);
        }
        for (name, existing) in &mut self.baseline {
            if cancel.is_cancelled() {
                return Err(DbError::Stale);
            }
            if existing.is_some() {
                continue;
            }
            validate()?;
            let expected = source.files.get(name).ok_or(DbError::Stale)?;
            let bytes = read(&source.root, name, *expected)?;
            let destination = self.root.join(name);
            let selected = NewFile::selected(&destination)?;
            same_directory(&self.root, self.pinned.as_ref())?;
            let mut pending = selected.stage(expected.len(), None)?;
            pending.append(&bytes)?;
            let mut blocked = None;
            pending
                .publish(|| {
                    if cancel.is_cancelled() {
                        blocked = Some(DbError::Stale);
                        return false;
                    }
                    blocked = validate().err();
                    blocked.is_none()
                        && stamp(&source.root.join(name)).ok() == Some(Some(*expected))
                })
                .map_err(|e| {
                    blocked.unwrap_or_else(|| {
                        if e.kind() == ErrorKind::Interrupted {
                            DbError::Stale
                        } else {
                            e.into()
                        }
                    })
                })?;
            let published = stamp(&destination)?.ok_or(DbError::Stale)?;
            if read(&self.root, name, published)? != bytes {
                return Err(DbError::Stale);
            }
            *existing = Some(published);
        }
        if cancel.is_cancelled() {
            return Err(DbError::Stale);
        }
        validate()?;
        source.verify()?;
        self.verify()
    }
}
