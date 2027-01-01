//! Creation, snapshots and upgrade all publish verified SQLite data. Never
//! open an existing file with CREATE or copy a live database with fs::copy.
use super::{Database, DbError, FILE, Profile, schema};
use crate::profile::ProfileLock;
use iris_base::fs_util::{self, FileStamp};
use rusqlite::{
    Connection, OpenFlags,
    backup::{Backup, StepResult},
};
use std::{
    io::Read,
    path::{Path, PathBuf},
    time::Duration,
};
use tempfile::{Builder, NamedTempFile};

const LOCK: &str = "library.writer";

pub(super) struct Lease<'p> {
    pub(super) profile: &'p Profile,
    _lock: ProfileLock,
    lock_stamp: FileStamp,
}

impl<'p> Lease<'p> {
    fn acquire(profile: &'p Profile) -> Result<Self, DbError> {
        let lock = ProfileLock(fs_util::lock_file(&profile.checked_file(LOCK)?)?);
        let lock_stamp = FileStamp::from_file(&lock.0, &lock.0.metadata()?)?;
        Ok(Self {
            profile,
            _lock: lock,
            lock_stamp,
        })
    }

    fn path(&self) -> Result<PathBuf, DbError> {
        let root = self.profile.root()?;
        let (lock, file) = (root.join(LOCK), root.join(FILE));
        crate::profile::validate_file(&lock)?;
        FileStamp::verify(&lock, Some(&self.lock_stamp)).map_err(|_| DbError::Stale)?;
        crate::profile::validate_file(&file)?;
        Ok(file)
    }

    pub(super) fn current_stamp(&self) -> Result<FileStamp, DbError> {
        FileStamp::read(&self.path()?)?.ok_or(DbError::Stale)
    }
    pub(super) fn check_identity(&self, expected: &FileStamp) -> Result<(), DbError> {
        (self.current_stamp()?.object_id() == expected.object_id())
            .then_some(())
            .ok_or(DbError::Stale)
    }

    pub(super) fn check(&self, expected: &FileStamp) -> Result<(), DbError> {
        let path = self.path()?;
        reject_sidecars(&path)?;
        FileStamp::verify(&path, Some(expected)).map_err(|_| DbError::Stale)
    }
}

// This store uses DELETE journaling. Unknown journals, links and WAL files
// must survive for explicit recovery, even when the main file is missing.
pub(super) fn reject_sidecars(path: &Path) -> Result<(), DbError> {
    for suffix in ["-journal", "-wal", "-shm"] {
        let mut name = path.as_os_str().to_owned();
        name.push(suffix);
        match Path::new(&name).symlink_metadata() {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
            Ok(_) => return Err(DbError::ReadOnly),
        }
    }
    Ok(())
}

fn connect(path: &Path, access: OpenFlags) -> Result<Connection, DbError> {
    reject_sidecars(path)?;
    let conn = Connection::open_with_flags(
        path,
        access | OpenFlags::SQLITE_OPEN_NOFOLLOW | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    conn.busy_timeout(Duration::ZERO)?;
    conn.set_prepared_statement_cache_capacity(64);
    conn.execute_batch(
        "PRAGMA trusted_schema=OFF; PRAGMA temp_store=MEMORY; PRAGMA foreign_keys=ON; PRAGMA cache_size=-16384;",
    )?;
    if access == OpenFlags::SQLITE_OPEN_READ_WRITE {
        conn.execute_batch("PRAGMA synchronous=FULL; PRAGMA secure_delete=ON;")?;
    }
    Ok(conn)
}

pub(super) fn read_only(path: &Path) -> Result<(Connection, FileStamp), DbError> {
    // A read-only SQLite handle can still initialize a WAL shared-memory
    // file. Check the header before allowing SQLite to open the candidate.
    let (mut file, stamp) = fs_util::open_stamped_file(path)?.ok_or(DbError::Storage)?;
    let mut header = [0; 20];
    file.read_exact(&mut header)?;
    drop(file);
    if &header[..16] != b"SQLite format 3\0" {
        return Err(DbError::Corrupt);
    }
    if header[18..] != [1, 1] {
        return Err(DbError::Unsupported);
    }
    let conn = connect(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    // SQLite can report integrity_check=ok with an unknown trailer. Its
    // backup API would silently omit those bytes when staging an upgrade.
    let pages = super::from_sql_int(conn.query_row("PRAGMA page_count", [], |r| r.get(0))?)?;
    let size = super::from_sql_int(conn.query_row("PRAGMA page_size", [], |r| r.get(0))?)?;
    if pages.checked_mul(size) != Some(stamp.len()) {
        return Err(DbError::Corrupt);
    }
    FileStamp::verify(path, Some(&stamp)).map_err(|_| DbError::Stale)?;
    Ok((conn, stamp))
}

fn absolute(path: &Path) -> Result<PathBuf, DbError> {
    if !path.is_absolute() {
        return Err(DbError::Invalid);
    }
    Ok(path
        .parent()
        .ok_or(DbError::Invalid)?
        .canonicalize()?
        .join(path.file_name().ok_or(DbError::Invalid)?))
}
fn staged(parent: &Path, prefix: &str) -> Result<NamedTempFile, DbError> {
    Ok(Builder::new()
        .prefix(prefix)
        .suffix(".sqlite3")
        .tempfile_in(parent)?)
}

fn verify(temp: &NamedTempFile, profile: u64, expected: (i64, u64)) -> Result<FileStamp, DbError> {
    temp.as_file().sync_all()?;
    let (reader, stamp) = read_only(temp.path())?;
    (schema::inspect(&reader, profile)? == expected)
        .then_some(())
        .ok_or(DbError::Corrupt)?;
    let file = temp.as_file();
    (FileStamp::from_file(file, &file.metadata()?)? == stamp)
        .then_some(stamp)
        .ok_or(DbError::Stale)
}

// Reviewing works and the destination can take longer than copying SQLite.
// At publication the path AND the original handle must still name the
// inspected image. A replacement at the staging name is not ours to delete.
fn preflight(
    temp: &mut NamedTempFile,
    verified: FileStamp,
    check: impl FnOnce(&Path) -> Result<(), DbError>,
) -> Result<(), DbError> {
    temp.disable_cleanup(true);
    let result = check(temp.path()).and_then(|_| reject_sidecars(temp.path()));
    let file = temp.as_file();
    let handle = FileStamp::from_file(file, &file.metadata()?)?;
    let single = fs_util::has_single_link(file)?;
    let current = FileStamp::read(temp.path())
        .map_err(|_| DbError::Stale)?
        .ok_or(DbError::Stale)?;
    if current.object_id().is_none() || current.object_id() != handle.object_id() {
        return Err(DbError::Stale);
    }
    temp.disable_cleanup(false);
    result?;
    (single && current == verified && handle == verified)
        .then_some(())
        .ok_or(DbError::Stale)
}

fn copy(
    source: &Connection,
    profile: u64,
    target: &NamedTempFile,
) -> Result<(i64, u64, FileStamp), DbError> {
    let expected = schema::inspect(source, profile)?;
    let mut output = connect(target.path(), OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    (Backup::new(source, &mut output)?.step(-1)? == StepResult::Done)
        .then_some(())
        .ok_or(DbError::Busy)?;
    drop(output);
    let stamp = verify(target, profile, expected)?;
    Ok((expected.0, expected.1, stamp))
}

pub(super) fn snapshot(
    source: &Connection,
    destination: &Path,
    profile: &Profile,
    check: impl FnOnce(&Path) -> Result<(), DbError>,
) -> Result<u64, DbError> {
    let path = absolute(destination)?;
    let parent = path.parent().ok_or(DbError::Invalid)?;
    (!parent.starts_with(profile.root()?))
        .then_some(())
        .ok_or(DbError::Invalid)?;
    FileStamp::read(&path)?
        .is_none()
        .then_some(())
        .ok_or(DbError::Conflict)?;
    reject_sidecars(&path)?;
    let mut temp = staged(parent, "iris-backup-")?;
    let (_, revision, verified) = copy(source, profile.id(), &temp)?;
    preflight(&mut temp, verified, |stage| {
        check(stage)?;
        reject_sidecars(&path)
    })?;
    temp.persist_noclobber(path).map_err(|e| e.error)?;
    Ok(revision)
}

// Upgrade only a staged copy. A failed transaction or process interruption
// before publication leaves the original bytes and verified v1 backup intact.
fn install(
    lease: &Lease<'_>,
    source: Option<&Path>,
    original: Option<&FileStamp>,
    validate: impl Fn() -> Result<(), DbError>,
) -> Result<FileStamp, DbError> {
    let profile = lease.profile.id();
    let path = lease.path()?;
    let mut temp = staged(lease.profile.root()?, "library-stage-")?;
    let ((version, revision), baseline) = if let Some(source) = source {
        let source = absolute(source)?;
        let (reader, stamp) = read_only(&source)?;
        let (version, revision, _) = copy(&reader, profile, &temp)?;
        ((version, revision), Some((source, stamp)))
    } else {
        let mut db = connect(temp.path(), OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        schema::create(&mut db, profile)?;
        ((1, 0), None)
    };

    let check = || {
        validate()?;
        if let Some((source, stamp)) = &baseline {
            reject_sidecars(source)?;
            FileStamp::verify(source, Some(stamp)).map_err(|_| DbError::Stale)?;
        }
        let file = lease.path()?;
        reject_sidecars(&file)?;
        FileStamp::verify(&file, original).map_err(|_| DbError::Stale)
    };
    if version != schema::VERSION {
        let mut db = connect(temp.path(), OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        schema::upgrade(&mut db, profile, check)?;
    }
    let verified = verify(&temp, profile, (schema::VERSION, revision))?;
    preflight(&mut temp, verified, |_| check())?;
    let file = if original.is_some() {
        temp.persist(&path)
    } else {
        temp.persist_noclobber(&path)
    }
    .map_err(|e| e.error)?;
    Ok(FileStamp::published(&path, file)?)
}

pub(super) fn existing(profile: &Profile, inspect: bool) -> Result<Database<'_>, DbError> {
    let _guard = profile.publish_guard()?;
    let lock = FileStamp::read(&profile.checked_file(LOCK)?)?.ok_or(DbError::Stale)?;
    let lease = Lease::acquire(profile)?;
    (lease.lock_stamp == lock)
        .then_some(())
        .ok_or(DbError::Stale)?;
    let path = lease.path()?;
    let (reader, stamp) = read_only(&path)?;
    let (version, _) = schema::inspect(&reader, profile.id())?;
    (version == schema::VERSION)
        .then_some(())
        .ok_or(DbError::Unsupported)?;
    lease.check(&stamp)?;
    let conn = if inspect {
        reader
    } else {
        drop(reader);
        let writer = connect(&path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        lease.check(&stamp)?;
        writer
    };
    Ok(Database {
        conn,
        lease,
        stamp: Some(stamp),
        read_only: inspect,
        open_files: Default::default(),
    })
}

pub(super) fn open<'p>(
    profile: &'p Profile,
    restore: Option<&Path>,
    validate: impl Fn() -> Result<(), DbError>,
) -> Result<Database<'p>, DbError> {
    let _guard = profile.publish_guard()?;
    let lease = Lease::acquire(profile)?;
    let path = lease.path()?;
    reject_sidecars(&path)?;
    let stamp = if FileStamp::read(&path)?.is_none() {
        install(&lease, restore, None, validate)?
    } else {
        restore.is_none().then_some(()).ok_or(DbError::Conflict)?;
        let (reader, original) = read_only(&path)?;
        let (version, _) = schema::inspect(&reader, profile.id())?;
        lease.check(&original)?;
        if version == schema::VERSION {
            original
        } else {
            let mut backup = staged(profile.root()?, "library-before-upgrade-")?;
            let (_, _, verified) = copy(&reader, profile.id(), &backup)?;
            drop(reader);
            preflight(&mut backup, verified, |_| lease.check(&original))?;
            backup.keep().map_err(|e| e.error)?;
            install(&lease, Some(&path), Some(&original), || Ok(()))?
        }
    };
    lease.check(&stamp)?;
    let conn = connect(&path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    lease.check(&stamp)?;
    Ok(Database {
        conn,
        lease,
        stamp: Some(stamp),
        read_only: false,
        open_files: Default::default(),
    })
}

#[cfg(all(test, unix))]
#[test]
fn inherited_descriptor_does_not_extend_a_database_lease() {
    let room = tempfile::tempdir().unwrap();
    let parent = room.path().canonicalize().unwrap();
    let profile = Profile::create(&parent, crate::ProfileMode::Normal, false).unwrap();
    let lease = Lease::acquire(&profile).unwrap();
    let inherited = lease._lock.0.try_clone().unwrap();
    let writer = std::fs::File::options()
        .read(true)
        .write(true)
        .open(profile.checked_file(LOCK).unwrap())
        .unwrap();
    assert!(matches!(
        writer.try_lock(),
        Err(std::fs::TryLockError::WouldBlock)
    ));
    drop(lease);
    writer.try_lock().unwrap();
    drop(inherited);
}
