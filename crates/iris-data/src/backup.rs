//! An explicit, same-profile SQLite snapshot and its immutable originals.
//! Uses the native library.sqlite3 and works/ layout. Settings have their own
//! selective backup. Never clone the profile, its identity, grants or caches.
//!
//! The database is published last. Interrupted copies remain recoverable,
//! and a retry accepts only byte-identical files. The repair operation never
//! rolls back a database or restores an earlier version of an edited note.
mod files;
mod selective;
pub use selective::{
    BackupSections, SELECTIVE_BACKUP_LIMIT, SelectionChecks, SelectiveBackupReport,
    SelectiveRestore, export_selective,
};

use crate::{
    Profile,
    annotations::{self, NoteId},
    config::external,
    db::{self, Collection, Database, DbError, Record},
    profile::single_file,
};
use files::{MAX_FILES, Originals, Transfer, directory, open_directory, same_directory};
use iris_base::fs_util::{FileStamp, new_file::NewFile};
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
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

fn database_stamp(folder: &Path) -> Result<FileStamp> {
    let path = folder.join(db::FILE);
    single_file(&path)?.ok_or(DbError::Stale)?;
    FileStamp::read(&path)?.ok_or(DbError::Stale)
}

fn check_new(folder: &Path, staged: Option<&Path>) -> Result<()> {
    directory(folder)?.then_some(()).ok_or(DbError::Stale)?;
    for child in folder.read_dir()? {
        let child = child?;
        if child.file_name() != "works" && staged.is_none_or(|path| child.path() != path) {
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
    fn row_matches_live(
        db: &Database<'_>,
        collection: Collection,
        key: &str,
        record: &Record,
    ) -> Result<bool> {
        let mut stmt = db
            .conn_for_read()
            .prepare_cached("SELECT revision, value FROM records WHERE collection=?1 AND key=?2")?;
        let mut rows = stmt.query(rusqlite::params![collection as i64, key])?;
        let Some(row) = rows.next()? else {
            return Ok(false);
        };
        let rev = db::from_sql_int(row.get(0).map_err(|_| DbError::Corrupt)?)?;
        let val = row.get_ref(1)?.as_blob().map_err(|_| DbError::Corrupt)?;
        Ok(rev == record.revision && val == record.value.as_slice())
    }

    fn collect(
        &mut self,
        originals: &Originals,
        collection: Collection,
        key: &str,
        record: &Record,
        target: (&Profile, Option<&Database<'_>>),
    ) -> Result<()> {
        let read_md = |name: &str| originals.text(name);
        let Some(work) = annotations::work_files(target.0.id(), collection, key, record, read_md)?
        else {
            return Ok(());
        };
        let selected = match target.1 {
            None => false,
            Some(db) if Self::row_matches_live(db, collection, key, record)? => true,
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
                let (_, leaf) = name.split_once('-').ok_or(DbError::Corrupt)?;
                let digest = leaf.strip_suffix(".jpg").ok_or(DbError::Corrupt)?;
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

/// Pin a complete, read-only review, including the empty destination and
/// any verified files reusable after an interrupted copy. No temporary
/// SQLite database or works directory is created during the review.
pub struct Creation {
    session: u64,
    database: FileStamp,
    selection: PathBuf,
    folder: PathBuf,
    destination: NewFile,
    source_bytes: u64,
    originals: Originals,
    transfer: Transfer,
    report: Report,
}

pub fn preview_create(db: &Database<'_>, destination: &Path) -> Result<Creation> {
    let profile = db.profile();
    let folder = external(profile, destination)?;
    check_new(&folder, None)?;
    let destination_file = NewFile::selected(&folder.join(db::FILE))?;
    let revision = db.revision()?;
    let database = database_stamp(profile.root()?)?;
    let mut index = Index::default();
    let source = Originals::open(&profile.root()?.join("works"), &mut index.report)?;
    db.visit_works(|collection, key, row| {
        index.collect(&source, collection, key, &row, (profile, None))
    })?;
    index.finish(&source);
    let works = folder.join("works");
    source.check_backup_destination(&works)?;
    let transfer = source.plan(works, None, &mut index.report)?;
    index.report.write_bytes = index
        .report
        .write_bytes
        .checked_add(database.len())
        .ok_or(DbError::Limit)?;
    index.report.revision = revision;
    let source_bytes = source.total_bytes(database)?;
    source.verify()?;
    transfer.verify()?;
    destination_file.check_space(index.report.write_bytes)?;
    if db.revision()? != revision {
        return Err(DbError::Stale);
    }
    Ok(Creation {
        session: db.session_id(),
        database,
        selection: destination.to_owned(),
        folder,
        destination: destination_file,
        source_bytes,
        originals: source,
        transfer,
        report: index.report,
    })
}

impl Creation {
    pub fn report(&self) -> &Report {
        &self.report
    }

    /// Size and count include unrelated files left in the original folder.
    pub fn source_bytes(&self) -> u64 {
        self.source_bytes
    }
    pub fn source_files(&self) -> usize {
        self.originals.files.len() + self.report.unrecognized
    }

    pub fn cancel(self) {}

    pub fn create(mut self, db: &Database<'_>) -> Result<Report> {
        let check = |staged: Option<&Path>| {
            if db.session_id() != self.session
                || db.revision()? != self.report.revision
                || database_stamp(db.profile().root()?)? != self.database
                || external(db.profile(), &self.selection)? != self.folder
            {
                return Err(DbError::Stale);
            }
            self.destination.check().map_err(|_| DbError::Stale)?;
            check_new(&self.folder, staged).map_err(|_| DbError::Stale)
        };
        check(None)?;
        let works = self.folder.join("works");
        self.originals
            .check_backup_destination(&works)
            .map_err(|_| DbError::Stale)?;
        self.destination.check_space(self.report.write_bytes)?;
        self.transfer.copy(&self.originals, None, || check(None))?;
        db.backup_checked(&self.folder.join(db::FILE), |staged| {
            check(Some(staged))?;
            self.originals.verify()?;
            self.originals.check_backup_destination(&works)?;
            self.transfer.verify()
        })?;
        Ok(self.report)
    }
}

/// Bind both the database file and the profile opening. Equal revision
/// numbers cannot distinguish an intervening restore from the preview.
pub struct Preview {
    session: u64,
    current: Option<FileStamp>,
    folder: PathBuf,
    pinned: std::fs::File,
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
    let pinned = open_directory(&folder)?.ok_or(DbError::Stale)?;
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
        pinned,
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
    pub fn cancel(self) {}

    fn verify(&self, p: &Profile) -> Result<()> {
        validate(
            p,
            self.session,
            self.current,
            &self.folder,
            &self.pinned,
            self.database,
        )?;
        self.originals.verify()?;
        self.transfer.verify()
    }

    fn copy(&mut self, p: &Profile) -> Result<()> {
        self.verify(p)?;
        let (s, cur, dir, db) = (self.session, self.current, &self.folder, self.database);
        self.transfer.copy(&self.originals, Some(p), || {
            validate(p, s, cur, dir, &self.pinned, db)
        })
    }

    pub fn restore<'p>(mut self, profile: &'p Profile) -> Result<Database<'p>> {
        self.current
            .is_none()
            .then_some(())
            .ok_or(DbError::Invalid)?;
        {
            let _guard = profile.publish_guard()?;
            self.copy(profile)?;
        }
        let db_file = self.folder.join(db::FILE);
        Database::restore_checked(profile, &db_file, || self.verify(profile))
    }

    pub fn repair(mut self, db: &Database<'_>) -> Result<Report> {
        self.current
            .is_some()
            .then_some(())
            .ok_or(DbError::Invalid)?;
        let _guard = db.profile().publish_guard()?;
        db.writable_stamp()?;
        self.copy(db.profile())?;
        db.revision().map(|_| self.report)
    }
}

fn validate(
    p: &Profile,
    s: u64,
    cur: Option<FileStamp>,
    dir: &Path,
    pinned: &std::fs::File,
    db: FileStamp,
) -> Result<()> {
    if s != p.session_id() {
        return Err(DbError::Stale);
    }
    // Reject a replaced root before probing any path inside it.
    same_directory(dir, Some(pinned))?;
    if external(p, dir)? != dir || database_stamp(dir)? != db {
        return Err(DbError::Stale);
    }
    db::check_snapshot(&dir.join(db::FILE), db)?;
    match cur {
        None => db::require_absent(p),
        Some(stamp) if database_stamp(p.root()?)? == stamp => Ok(()),
        Some(_) => Err(DbError::Stale),
    }
}
