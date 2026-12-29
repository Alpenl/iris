//! An explicit, same-profile SQLite snapshot and its immutable originals.
//! Uses the native library.sqlite3 and works/ layout. Settings have their own
//! selective backup. Never clone the profile, its identity, grants or caches.
//!
//! The database is published last. Interrupted copies remain recoverable,
//! and a retry accepts only byte-identical files. The repair operation never
//! rolls back a database or restores an earlier version of an edited note.
mod files;

use crate::{
    Profile,
    annotations::{self, NoteId},
    db::{self, Collection, Database, DbError, Record},
    profile::{LEGACY_JOURNALS, LEGACY_LOCKS, LEGACY_SETTINGS, single_file},
};
use files::{MAX_FILES, Originals, Transfer, directory};
use iris_base::fs_util::{self, FileStamp};
use std::{
    collections::BTreeSet,
    io::ErrorKind,
    path::{Component, Path, PathBuf},
};

type Result<T> = std::result::Result<T, DbError>;

#[derive(Default, Debug, PartialEq, Eq)]
pub struct Report {
    /// The SQLite revision captured by the backup.
    pub revision: u64,
    pub notes: usize,
    pub drafts: usize,
    /// Unavailable frames remain referenced in their exact Markdown.
    pub missing_frames: Vec<(NoteId, String)>,
    /// Native originals outside the current index, including older revisions.
    pub detached: usize,
    /// Unrecognized files stay in the original directory.
    pub unrecognized: usize,
    /// Repair excludes changed or absent records in the current database.
    pub skipped: usize,
    pub already_present: usize,
    pub to_copy: usize,
    /// Original file bytes and, when applicable, the SQLite snapshot size.
    /// Temporary staging, journals and filesystem overhead are additional.
    pub write_bytes: u64,
}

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
                Err(e) if e.kind() == ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
                Ok(_) => return Err(DbError::Invalid),
            }
        }
    }
    Ok(folder)
}

fn database_stamp(folder: &Path) -> Result<FileStamp> {
    let path = folder.join(db::FILE);
    single_file(&path)?.ok_or(DbError::Stale)?;
    FileStamp::read(&path)?.ok_or(DbError::Stale)
}

fn check_new(folder: &Path) -> Result<()> {
    if !directory(folder)? {
        return Err(DbError::Stale);
    }
    for child in folder.read_dir()? {
        if child?.file_name() != "works" {
            return Err(DbError::Conflict);
        }
    }
    Ok(())
}

#[derive(Default)]
struct Index {
    all: BTreeSet<String>,
    matched: BTreeSet<String>,
    report: Report,
}

impl Index {
    fn collect(
        &mut self,
        originals: &Originals,
        collection: Collection,
        key: &str,
        record: &Record,
        target: (&Profile, Option<&Database<'_>>),
    ) -> Result<()> {
        let Some(work) = annotations::work_files(target.0.id(), collection, key, record, |name| {
            originals.text(name)
        })?
        else {
            return Ok(());
        };
        let selected = match target.1 {
            None => false,
            Some(db) if db.get(collection, key)?.as_ref() == Some(record) => true,
            Some(_) => {
                self.report.skipped += 1;
                false
            }
        };
        if work.markdown.is_some() {
            self.report.notes += 1;
        } else {
            self.report.drafts += 1;
        }
        for name in work.markdown.into_iter().chain(work.frames) {
            if !originals.files.contains_key(&name) {
                if self.report.missing_frames.len() >= MAX_FILES {
                    return Err(DbError::Limit);
                }
                // The name is produced by Card::frame_name from a validated
                // digest. Only the digest is needed by the note repair UI.
                let digest = name
                    .split_once('-')
                    .and_then(|(_, leaf)| leaf.strip_suffix(".jpg"))
                    .ok_or(DbError::Corrupt)?;
                self.report
                    .missing_frames
                    .push((work.note, digest.to_owned()));
                continue;
            }
            if selected {
                self.matched.insert(name.clone());
            }
            self.all.insert(name);
        }
        Ok(())
    }

    fn finish(&mut self, originals: &Originals) {
        self.report.detached = originals.files.len() - self.all.len();
    }
}

/// The selected folder must be empty or contain only identical originals
/// from an interrupted copy. A previously completed backup is never replaced.
pub fn create(db: &Database<'_>, destination: &Path) -> Result<Report> {
    let profile = db.profile();
    let folder = external(profile, destination)?;
    check_new(&folder)?;
    let revision = db.revision()?;
    let mut index = Index::default();
    let source = Originals::open(&profile.root()?.join("works"), &mut index.report)?;
    db.visit_works(|collection, key, row| {
        index.collect(&source, collection, key, &row, (profile, None))
    })?;
    index.finish(&source);
    let works = folder.join("works");
    source.check_backup_destination(&works)?;
    let mut transfer = source.plan(works.clone(), None, &mut index.report)?;
    transfer.copy(&source, None, || {
        if db.revision()? != revision {
            return Err(DbError::Stale);
        }
        check_new(&folder)
    })?;
    index.report.write_bytes += database_stamp(profile.root()?)?.len();
    index.report.revision = db.backup_checked(&folder.join(db::FILE), || {
        if external(profile, destination)? != folder || db.revision()? != revision {
            return Err(DbError::Stale);
        }
        source.verify()?;
        source.check_backup_destination(&works)?;
        transfer.verify()
    })?;
    Ok(index.report)
}

/// Bind both the database file and the profile opening. Equal revision
/// numbers cannot distinguish an intervening restore from the preview.
pub struct Preview {
    session: u64,
    current: Option<FileStamp>,
    folder: PathBuf,
    database: FileStamp,
    originals: Originals,
    transfer: Transfer,
    report: Report,
}

fn preview(profile: &Profile, source: &Path, repair: Option<&Database<'_>>) -> Result<Preview> {
    let current = if let Some(db) = repair {
        Some(db.writable_stamp()?)
    } else {
        db::require_absent(profile)?;
        None
    };
    let folder = external(profile, source)?;
    let database = database_stamp(&folder)?;
    let mut index = Index::default();
    let originals = Originals::open(&folder.join("works"), &mut index.report)?;
    let (stamp, revision) = db::inspect_backup(profile, &folder.join(db::FILE), |c, k, row| {
        index.collect(&originals, c, k, &row, (profile, repair))
    })?;
    if stamp != database {
        return Err(DbError::Stale);
    }
    index.report.revision = revision;
    index.finish(&originals);
    let selected = if repair.is_some() {
        Some(&index.matched)
    } else {
        index.report.write_bytes += database.len();
        None
    };
    let transfer = originals.plan(profile.root()?.join("works"), selected, &mut index.report)?;
    let plan = Preview {
        session: profile.session_id(),
        current,
        folder,
        database,
        originals,
        transfer,
        report: index.report,
    };
    plan.verify(profile)?;
    Ok(plan)
}

/// Restore an absent SQLite database to the original profile only.
pub fn preview_restore(profile: &Profile, source: &Path) -> Result<Preview> {
    preview(profile, source, None)
}

/// Repair missing originals still referenced by byte-identical local rows.
/// No detached original, changed record or SQLite page is merged.
pub fn preview_repair(db: &Database<'_>, source: &Path) -> Result<Preview> {
    preview(db.profile(), source, Some(db))
}

impl Preview {
    pub fn report(&self) -> &Report {
        &self.report
    }

    pub fn cancel(self) {
        drop(self);
    }

    fn verify(&self, profile: &Profile) -> Result<()> {
        validate(
            profile,
            self.session,
            self.current,
            &self.folder,
            self.database,
        )?;
        self.originals.verify()?;
        self.transfer.verify()
    }

    fn copy(&mut self, profile: &Profile) -> Result<()> {
        self.verify(profile)?;
        self.transfer.copy(&self.originals, Some(profile), || {
            validate(
                profile,
                self.session,
                self.current,
                &self.folder,
                self.database,
            )
        })
    }

    pub fn restore<'p>(mut self, profile: &'p Profile) -> Result<Database<'p>> {
        if self.current.is_some() {
            return Err(DbError::Invalid);
        }
        {
            let _guard = profile.publish_guard()?;
            self.copy(profile)?;
        }
        Database::restore_checked(profile, &self.folder.join(db::FILE), || {
            self.verify(profile)
        })
    }

    pub fn repair(mut self, db: &Database<'_>) -> Result<Report> {
        if self.current.is_none() {
            return Err(DbError::Invalid);
        }
        let _guard = db.profile().publish_guard()?;
        db.writable_stamp()?;
        self.copy(db.profile())?;
        db.revision()?;
        Ok(self.report)
    }
}

fn validate(
    profile: &Profile,
    session: u64,
    current: Option<FileStamp>,
    folder: &Path,
    database: FileStamp,
) -> Result<()> {
    if session != profile.session_id() || !directory(folder)? || database_stamp(folder)? != database
    {
        return Err(DbError::Stale);
    }
    db::check_snapshot(&folder.join(db::FILE), database)?;
    match current {
        None => db::require_absent(profile),
        Some(stamp) if database_stamp(profile.root()?)? == stamp => Ok(()),
        Some(_) => Err(DbError::Stale),
    }
}
