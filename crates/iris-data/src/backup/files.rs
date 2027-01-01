//! Immutable originals retain their native names, including previous revisions.
//! Unrelated loose files are left in place and counted, never copied blindly.
use super::{Report, Result};
use crate::{
    annotations::{self, FRAME_BUDGET, IMAGE_LIMIT},
    db::DbError,
    profile::single_file,
};
use iris_base::fs_util::{self, FileStamp, new_file::NewFile};
use iris_core::{annotations::NOTE_BYTES, history::valid_digest};
use std::{
    collections::{BTreeMap, BTreeSet},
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
fn open_directory(path: &Path) -> Result<Option<fs::File>> {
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

crate::getters! {
    fn same_directory(root: &Path, pinned: Option<&fs::File>) -> Result<()> {
        let same = match (pinned, open_directory(root)?) {
            (None, None) => true,
            (Some(a), Some(b)) => fs_util::same_directory(a, &b)?,
            _ => false,
        };
        same.then_some(()).ok_or(DbError::Stale)
    }
    fn stamp(path: &Path) -> Result<Option<FileStamp>> {
        let (present, s) = (single_file(path)?.is_some(), FileStamp::read(path)?);
        (present == s.is_some()).then_some(s).ok_or(DbError::Stale)
    }
}

fn digest_and_limit(name: &str) -> Option<(&str, usize)> {
    let (owner, leaf) = name.split_once('-')?;
    let (digest, ext) = leaf.split_once('.')?;
    let hex_id = owner.len() == 32
        && owner
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c));
    if !hex_id || !valid_digest(digest) {
        return None;
    }
    Some((
        digest,
        match ext {
            "md" => NOTE_BYTES,
            "jpg" => IMAGE_LIMIT,
            _ => return None,
        },
    ))
}

fn read_checked(
    root: &Path,
    name: &str,
    expected: FileStamp,
    check_root: bool,
    decode_jpeg: bool,
) -> Result<Vec<u8>> {
    let (digest, limit) = digest_and_limit(name).ok_or(DbError::Invalid)?;
    if check_root && !directory(root)? {
        return Err(DbError::Stale);
    }
    let path = root.join(name);
    let (bytes, actual) =
        fs_util::read_stamped_file_bounded(&path, limit)?.ok_or(DbError::Stale)?;
    if expected != actual || stamp(&path)? != Some(actual) {
        return Err(DbError::Stale);
    }
    if name.ends_with(".jpg") {
        if decode_jpeg {
            annotations::verify_jpeg(digest, &bytes)?;
        } else if !annotations::sha_eq(&bytes, digest) {
            return Err(DbError::Corrupt);
        }
    } else if std::str::from_utf8(&bytes).is_err() || !annotations::sha_eq(&bytes, digest) {
        return Err(DbError::Corrupt);
    }
    Ok(bytes)
}

pub(super) struct Originals {
    root: PathBuf,
    pub files: BTreeMap<String, FileStamp>,
    texts: BTreeMap<String, String>,
    ignored: usize,
}

impl PartialEq for Originals {
    fn eq(&self, other: &Self) -> bool {
        self.root == other.root && self.files == other.files && self.ignored == other.ignored
    }
}
impl Eq for Originals {}

impl Originals {
    fn scan(root: &Path) -> Result<Self> {
        let mut found = Self {
            root: root.to_owned(),
            files: BTreeMap::new(),
            texts: BTreeMap::new(),
            ignored: 0,
        };
        if !directory(root)? {
            return Ok(found);
        }
        let mut budgets = BTreeMap::new();
        for entry in root.read_dir()? {
            if found.ignored + found.files.len() >= MAX_FILES {
                return Err(DbError::Limit);
            }
            let entry = entry?;
            let leaf = entry.file_name();
            let Some(name) = leaf.to_str().filter(|n| digest_and_limit(n).is_some()) else {
                found.ignored += 1;
                continue;
            };
            let stamp = stamp(&root.join(name))?.ok_or(DbError::Stale)?;
            if name.ends_with(".jpg") {
                let b = budgets
                    .entry(name[..32].to_owned())
                    .or_insert(FRAME_BUDGET as u64);
                *b = b.checked_sub(stamp.len()).ok_or(DbError::Limit)?;
            }
            found.files.insert(name.to_owned(), stamp);
        }
        Ok(found)
    }

    pub fn open(root: &Path, report: &mut Report) -> Result<Self> {
        let mut found = Self::scan(root)?;
        for (name, &stamp) in &found.files {
            let bytes = read_checked(root, name, stamp, false, true)?;
            if name.ends_with(".md") {
                let text = String::from_utf8(bytes).map_err(|_| DbError::Corrupt)?;
                found.texts.insert(name.clone(), text);
            }
        }
        report.unrecognized = found.ignored;
        Ok(found)
    }

    crate::getters! {
        pub fn text(&self, name: &str) -> Result<String> {
            if let Some(t) = self.texts.get(name) {
                return Ok(t.clone());
            }
            let s = self.files.get(name).ok_or(DbError::Corrupt)?;
            String::from_utf8(read_checked(&self.root, name, *s, true, true)?).map_err(|_| DbError::Corrupt)
        }
        pub fn verify(&self) -> Result<()> {
            (&Self::scan(&self.root)? == self).then_some(()).ok_or(DbError::Stale)
        }
        pub fn check_backup_destination(&self, root: &Path) -> Result<()> {
            let p = Self::scan(root)?;
            (p.ignored == 0 && p.files.keys().all(|k| self.files.contains_key(k)))
                .then_some(())
                .ok_or(DbError::Conflict)
        }
    }

    // A retry may reuse identical copies left by an interrupted attempt.
    // Preflight the entire set before publishing even the first missing file.
    pub fn plan(
        &self,
        root: PathBuf,
        selected: Option<&BTreeSet<String>>,
        report: &mut Report,
    ) -> Result<Transfer> {
        let mut baseline = BTreeMap::new();
        let pinned = open_directory(&root)?;
        for (name, &original) in &self.files {
            if selected.is_some_and(|set| !set.contains(name)) {
                continue;
            }
            let prior = pinned
                .is_some()
                .then(|| stamp(&root.join(name)))
                .transpose()?
                .flatten();
            if let Some(existing) = prior {
                if existing.len() != original.len() {
                    return Err(DbError::Conflict);
                }
                let dst = read_checked(&root, name, existing, false, false)
                    .map_err(|_| DbError::Conflict)?;
                let matches = match self.texts.get(name) {
                    Some(t) => dst == t.as_bytes(),
                    None => dst == read_checked(&self.root, name, original, false, false)?,
                };
                if !matches {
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
            if existing.is_some() {
                continue;
            }
            validate()?;
            let expected = source.files.get(name).ok_or(DbError::Stale)?;
            let bytes = read_checked(&source.root, name, *expected, false, false)?;
            let destination = self.root.join(name);
            let selected = NewFile::selected(&destination)?;
            same_directory(&self.root, self.pinned.as_ref())?;
            let mut pending = selected.stage(expected.len(), None)?;
            pending.append(&bytes)?;
            let mut blocked = None;
            pending
                .publish(|| {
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
            if read_checked(&self.root, name, published, false, false)? != bytes {
                return Err(DbError::Stale);
            }
            *existing = Some(published);
        }
        validate()?;
        source.verify()?;
        self.verify()
    }
}
