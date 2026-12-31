//! Local index adapter. The caller selects a directory and supplies its
//! authorized media entries. No recursive discovery or reading stored paths.
pub mod folders;
use crate::db::{Change, Collection, Database, DbError, Record};
use iris_base::fs_util::{FileStamp, is_symlink_or_reparse, open_stamped_file};
use iris_base::rt::CancelToken;
use iris_base::text::hex_encode;
use iris_core::{
    library::{
        ContentId, ContentRevision, Entry, Filter, Library, LibraryError, LocalFile, Location,
        Mark, MediaKey, ProfileId, Scope, Sort,
    },
    resource::ResourceId,
};
use ring::digest::{Context, SHA256};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashSet},
    fs,
    io::{self, Read},
    path::{Component, Path, PathBuf},
    time::SystemTime,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IndexError {
    Database(DbError),
    Library(LibraryError),
    File(io::ErrorKind),
}

impl std::fmt::Display for IndexError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "media index {self:?}")
    }
}

impl std::error::Error for IndexError {}

impl From<DbError> for IndexError {
    fn from(error: DbError) -> Self {
        Self::Database(error)
    }
}
impl From<LibraryError> for IndexError {
    fn from(error: LibraryError) -> Self {
        Self::Library(error)
    }
}
impl From<io::Error> for IndexError {
    fn from(error: io::Error) -> Self {
        Self::File(error.kind())
    }
}

/// The profile session is ephemeral. Only the SQLite collection revision
/// survives reopening the profile.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LibraryRevision {
    profile: ProfileId,
    session: u64,
    version: Option<u64>,
    // A successful no-op scan still supersedes an older observation.
    observation: u64,
}

pub struct AuthorizedFile {
    pub path: PathBuf,
    pub captured: Option<i64>,
}

struct Observation {
    file: LocalFile,
    stamp: FileStamp,
}

pub struct Scan {
    base: LibraryRevision,
    directory: PathBuf,
    modified: SystemTime,
    observations: Vec<Observation>,
}

impl Scan {
    /// Ephemeral versions of the handles inspected by this scan. Use only
    /// with the original directory grants after successful publication.
    pub fn file_stamps(&self) -> impl Iterator<Item = (&Path, FileStamp)> {
        self.observations
            .iter()
            .map(|entry| (entry.file.path.as_path(), entry.stamp))
    }
}

/// A transient match from one granted local file, never a grant to open it.
pub struct LocalMatch {
    base: LibraryRevision,
    key: MediaKey,
    path: PathBuf,
    stamp: FileStamp,
}

impl LocalMatch {
    /// The registry or the file can change while the digest is computed.
    /// Return the identity only after checking both on the profile worker.
    pub fn confirm(self, db: &Database<'_>) -> Result<MediaKey, IndexError> {
        self.base.check(db)?;
        check_directory(self.path.parent().ok_or(LibraryError::Invalid)?)?;
        FileStamp::verify(&self.path, Some(&self.stamp))?;
        Ok(self.key)
    }
}

/// One file the user opened, read in full before it joins the library.
pub struct VerifiedFile(Observation);

impl VerifiedFile {
    /// Read on a background thread, never on the profile writer.
    pub fn read(path: PathBuf, cancel: &CancelToken) -> Result<Self, IndexError> {
        check_directory(path.parent().ok_or(LibraryError::Invalid)?)?;
        let file = AuthorizedFile {
            path,
            captured: None,
        };
        Ok(Self(inspect(file, Some(cancel))?))
    }
}

pub struct Relink {
    base: LibraryRevision,
    key: MediaKey,
    candidate: Observation,
}

/// A fresh digest of the exact file the user has just approved. This is
/// single-use. The writer still checks the stamp and current library revision.
pub struct VerifiedRelink(Relink);

impl Relink {
    pub fn target(&self) -> (MediaKey, &Path) {
        (self.key, &self.candidate.file.path)
    }

    /// Check the origin before re-opening a picker grant on a reader thread.
    pub fn belongs_to(&self, profile: u64, session: u64) -> bool {
        self.base.profile.0 == profile && self.base.session == session
    }

    /// Re-read the approved candidate on a background reader, never while
    /// waiting for a decision and never by following a path from the index.
    pub fn recheck(self, cancel: &CancelToken) -> Result<VerifiedRelink, IndexError> {
        active(Some(cancel))?;
        let old = &self.candidate;
        check_directory(old.file.path.parent().ok_or(LibraryError::Invalid)?)?;
        FileStamp::verify(&old.file.path, Some(&old.stamp))?;
        let current = inspect(
            AuthorizedFile {
                path: old.file.path.clone(),
                captured: old.file.captured,
            },
            Some(cancel),
        )?;
        if current.stamp != old.stamp || current.file.digest != old.file.digest {
            return Err(LibraryError::Mismatch.into());
        }
        active(Some(cancel))?;
        Ok(VerifiedRelink(Self {
            candidate: current,
            ..self
        }))
    }
}

fn check_directory(directory: &Path) -> io::Result<SystemTime> {
    if !directory.is_absolute()
        || directory
            .components()
            .any(|c| matches!(c, Component::ParentDir))
    {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    // Check parents first, including junctions along a selected directory.
    let mut path = PathBuf::new();
    for part in directory.components() {
        path.push(part);
        if matches!(part, Component::Normal(_)) {
            let meta = fs::symlink_metadata(&path)?;
            if !meta.is_dir() || is_symlink_or_reparse(&meta) {
                return Err(io::ErrorKind::InvalidInput.into());
            }
        }
    }
    fs::symlink_metadata(directory)?.modified()
}

fn active(cancel: Option<&CancelToken>) -> io::Result<()> {
    if cancel.is_some_and(CancelToken::is_cancelled) {
        return Err(io::ErrorKind::Interrupted.into());
    }
    Ok(())
}

fn inspect(input: AuthorizedFile, cancel: Option<&CancelToken>) -> io::Result<Observation> {
    active(cancel)?;
    let AuthorizedFile { path, captured } = input;
    let (file, stamp) = open_stamped_file(&path)?.ok_or(io::ErrorKind::NotFound)?;
    let mut reader = (&file).take(stamp.len().saturating_add(1));
    let mut digest = Context::new(&SHA256);
    let mut buffer = [0; 64 * 1024];
    let mut length = 0_u64;
    loop {
        active(cancel)?;
        let bytes = reader.read(&mut buffer)?;
        if bytes == 0 {
            break;
        }
        length += bytes as u64;
        digest.update(&buffer[..bytes]);
    }
    if length != stamp.len() || FileStamp::from_file(&file, &file.metadata()?)? != stamp {
        return Err(io::ErrorKind::InvalidData.into());
    }
    FileStamp::verify(&path, Some(&stamp))?;
    let hash = digest.finish();
    let bytes: &[u8] = hash.as_ref();
    Ok(Observation {
        file: LocalFile {
            path,
            captured,
            digest: bytes.try_into().expect("SHA-256 is 32 bytes"),
            object: stamp.object_id(),
        },
        stamp,
    })
}

impl LibraryRevision {
    fn check(self, db: &Database<'_>) -> Result<(), IndexError> {
        if db.session_id() != self.session
            || db.profile_id() != self.profile.0
            || db
                .get(Collection::Library, HEADER)?
                .map(|record| record.revision)
                != self.version
        {
            return Err(DbError::Stale.into());
        }
        Ok(())
    }

    /// Off the playback path. Any enumeration or read error discards
    /// the batch. Only a complete listing can mark missing files offline.
    pub fn scan(
        self,
        directory: &Path,
        entries: impl IntoIterator<Item = io::Result<AuthorizedFile>>,
    ) -> Result<Scan, IndexError> {
        self.scan_cancellable(directory, entries, &CancelToken::new())
    }

    pub fn scan_cancellable(
        self,
        directory: &Path,
        entries: impl IntoIterator<Item = io::Result<AuthorizedFile>>,
        cancel: &CancelToken,
    ) -> Result<Scan, IndexError> {
        active(Some(cancel))?;
        let modified = check_directory(directory)?;
        let mut observations = Vec::new();
        for entry in entries {
            let input = entry?;
            if input.path.parent() != Some(directory) {
                return Err(LibraryError::Invalid.into());
            }
            if check_directory(directory)? != modified {
                return Err(LibraryError::Stale.into());
            }
            observations.push(inspect(input, Some(cancel))?);
        }
        active(Some(cancel))?;
        Ok(Scan {
            base: self,
            directory: directory.to_owned(),
            modified,
            observations,
        })
    }
}

// Only SQLite records use these representations. Neither file handles,
// device stamps, expiring URLs nor session IDs are stored.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Header {
    profile: u64,
    count: usize,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
enum StoredLocation {
    Local {
        path: PathBuf,
        object: Option<(u64, u64)>,
        digest: [u8; 32],
        captured: Option<i64>,
    },
    Remote {
        source: u64,
        account: u64,
        object: u64,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredEntry {
    revision: u64,
    location: StoredLocation,
    title: String,
    available: bool,
    favorite: bool,
    bookmarked: bool,
    last_opened: Option<u64>,
}

impl StoredEntry {
    fn encode(row: &Entry) -> Result<Vec<u8>, DbError> {
        let location = match &row.location {
            Location::Local(file) => StoredLocation::Local {
                path: file.path.clone(),
                object: file.object,
                digest: file.digest,
                captured: file.captured,
            },
            Location::Remote {
                source,
                account,
                object,
            } => StoredLocation::Remote {
                source: *source,
                account: *account,
                object: *object,
            },
        };
        serde_json::to_vec(&Self {
            revision: row.key.revision.0,
            location,
            title: row.title.clone(),
            available: row.available,
            favorite: row.favorite,
            bookmarked: row.bookmarked,
            last_opened: row.last_opened,
        })
        .map_err(|_| DbError::Invalid)
    }

    fn into_entry(self, profile: ProfileId, content: ContentId) -> Result<Entry, DbError> {
        let location = match self.location {
            StoredLocation::Local {
                path,
                object,
                digest,
                captured,
            } => {
                if !path.is_absolute() {
                    return Err(DbError::Corrupt);
                }
                Location::Local(LocalFile {
                    path,
                    object,
                    digest,
                    captured,
                })
            }
            StoredLocation::Remote {
                source,
                account,
                object,
            } => Location::Remote {
                source,
                account,
                object,
            },
        };
        Ok(Entry {
            key: MediaKey {
                profile,
                content,
                revision: ContentRevision(self.revision),
            },
            location,
            title: self.title,
            available: self.available,
            favorite: self.favorite,
            bookmarked: self.bookmarked,
            last_opened: self.last_opened,
        })
    }
}

const HEADER: &str = "head";
const ITEMS: &str = "entry/";

pub struct LibraryIndex {
    library: Library,
    base: LibraryRevision,
    versions: BTreeMap<ContentId, u64>,
}

/// What a link in a note needs to know about a file. Not a grant to open it:
/// opening verifies the contents again.
#[derive(Clone)]
pub struct LibraryFile {
    pub key: MediaKey,
    pub title: String,
    /// `None` for a remote entry.
    pub digest: Option<String>,
    /// `None` for a remote entry or a file that is missing right now.
    pub path: Option<PathBuf>,
}

impl LibraryFile {
    fn new(entry: Entry) -> Self {
        let (digest, path) = match entry.location {
            Location::Local(file) => {
                let present = entry.available
                    && fs::symlink_metadata(&file.path).is_ok_and(|meta| meta.is_file());
                (Some(hex_encode(&file.digest)), present.then_some(file.path))
            }
            Location::Remote { .. } => (None, None),
        };
        Self {
            key: entry.key,
            title: entry.title,
            digest,
            path,
        }
    }
}

/// The revision of a nonempty index, or `None` before the first scan.
fn head(db: &Database<'_>) -> Result<Option<u64>, IndexError> {
    let Some(head) = db.get(Collection::Library, HEADER)? else {
        return Ok(None);
    };
    let header: Header = serde_json::from_slice(&head.value).map_err(|_| DbError::Corrupt)?;
    if header.profile != db.profile_id()
        || header.count == 0
        || head.revision == 0
        || head.revision > db.revision()?
    {
        return Err(DbError::Corrupt.into());
    }
    Ok(Some(head.revision))
}

fn read_entry(
    profile: ProfileId,
    content: ContentId,
    head: u64,
    record: &Record,
) -> Result<Entry, DbError> {
    if record.revision == 0 || record.revision > head {
        return Err(DbError::Corrupt);
    }
    let stored: StoredEntry =
        serde_json::from_slice(&record.value).map_err(|_| DbError::Corrupt)?;
    let entry = stored.into_entry(profile, content)?;
    // Use the same local title/path and remote identity checks as open.
    let single = Library::restore(profile, [entry]).map_err(|_| DbError::Corrupt)?;
    single.entries().next().cloned().ok_or(DbError::Corrupt)
}

impl LibraryIndex {
    /// Recheck one already-selected revision on the profile writer. Never use
    /// a stored path as a file grant or this point lookup as a full index.
    pub fn entry(db: &Database<'_>, key: MediaKey) -> Result<Entry, IndexError> {
        let profile = ProfileId(db.profile_id());
        if key.profile != profile || key.content.0 == 0 {
            return Err(LibraryError::Stale.into());
        }
        let head = head(db)?.ok_or(LibraryError::Stale)?;
        let record = db
            .get(Collection::Library, &format!("{ITEMS}{}", key.content.0))?
            .ok_or(LibraryError::Stale)?;
        let entry = read_entry(profile, key.content, head, &record)?;
        if entry.key != key {
            return Err(LibraryError::Stale.into());
        }
        Ok(entry)
    }

    pub fn file(db: &Database<'_>, key: MediaKey) -> Result<LibraryFile, IndexError> {
        Ok(LibraryFile::new(Self::entry(db, key)?))
    }

    /// Every local file with one of these SHA-256 digests. Copies share a
    /// digest. A damaged row is skipped and never hides another.
    pub fn copies(
        db: &Database<'_>,
        digests: &HashSet<&str>,
    ) -> Result<Vec<LibraryFile>, IndexError> {
        let mut found = Vec::new();
        if digests.is_empty() {
            return Ok(found);
        }
        let Some(head) = head(db)? else {
            return Ok(found);
        };
        let profile = ProfileId(db.profile_id());
        let mut after = None;
        loop {
            let page = db.list_page(Collection::Library, ITEMS, after.as_deref(), 4096)?;
            let Some((last, _)) = page.last() else {
                return Ok(found);
            };
            after = Some(last.clone());
            for (key, record) in &page {
                let Some(id) = key.strip_prefix(ITEMS).and_then(|s| s.parse::<u64>().ok()) else {
                    continue;
                };
                if let Ok(entry) = read_entry(profile, ContentId(id), head, record)
                    && matches!(&entry.location, Location::Local(file)
                        if digests.contains(hex_encode(&file.digest).as_str()))
                {
                    found.push(LibraryFile::new(entry));
                }
            }
        }
    }

    pub fn open(db: &Database<'_>) -> Result<Self, IndexError> {
        let profile = ProfileId(db.profile_id());
        let header = db.get(Collection::Library, HEADER)?;
        let base = LibraryRevision {
            profile,
            session: db.session_id(),
            version: header.as_ref().map(|record| record.revision),
            observation: 0,
        };
        let count = if let Some(record) = header {
            let header: Header =
                serde_json::from_slice(&record.value).map_err(|_| DbError::Corrupt)?;
            if header.profile != profile.0 {
                return Err(DbError::Corrupt.into());
            }
            header.count
        } else {
            0
        };
        let mut versions = BTreeMap::new();
        let mut rows = Vec::new();
        let mut after = None;
        loop {
            let page = db.list_page(Collection::Library, ITEMS, after.as_deref(), 4096)?;
            if page.is_empty() {
                break;
            }
            for (key, record) in page {
                let id = key
                    .strip_prefix(ITEMS)
                    .and_then(|s| s.parse::<u64>().ok())
                    .ok_or(DbError::Corrupt)?;
                let content = ContentId(id);
                if key != format!("{ITEMS}{id}")
                    || Some(record.revision) > base.version
                    || versions.insert(content, record.revision).is_some()
                    || rows.len() >= count
                {
                    return Err(DbError::Corrupt.into());
                }
                let entry: StoredEntry =
                    serde_json::from_slice(&record.value).map_err(|_| DbError::Corrupt)?;
                rows.push(entry.into_entry(profile, content)?);
                after = Some(key);
            }
        }
        if rows.len() != count {
            return Err(DbError::Corrupt.into());
        }
        let library = Library::restore(profile, rows).map_err(|_| DbError::Corrupt)?;
        Ok(Self {
            library,
            base,
            versions,
        })
    }

    pub fn view(&self) -> &Library {
        &self.library
    }

    /// For joining a committed scan to the caller's selected rows. Registered
    /// paths are metadata only and never grant permission to read a file.
    pub fn local_files(&self, directory: &Path) -> impl Iterator<Item = (MediaKey, &Path)> {
        self.library
            .search(
                Scope::Directory(directory),
                "",
                Filter::Available,
                Sort::Name,
                false,
            )
            .into_iter()
            .filter_map(|row| match &row.location {
                Location::Local(file) => Some((row.key, file.path.as_path())),
                _ => None,
            })
    }

    pub fn revision(&self) -> LibraryRevision {
        self.base
    }

    /// Look up the caller's authorized file only. Don't enumerate its siblings,
    /// revive disconnected rows, or silently add a file to the library.
    pub fn resolve_local(
        &self,
        path: &Path,
        cancel: &CancelToken,
    ) -> Result<Option<LocalMatch>, IndexError> {
        active(Some(cancel))?;
        let Some((key, registered)) = self.library.entries().find_map(|row| match &row.location {
            Location::Local(file) if row.available && file.path == path => Some((row.key, file)),
            _ => None,
        }) else {
            return Ok(None);
        };
        check_directory(path.parent().ok_or(LibraryError::Invalid)?)?;
        let verified = inspect(
            AuthorizedFile {
                path: path.into(),
                captured: None,
            },
            Some(cancel),
        )?;
        if verified.file.object != registered.object || verified.file.digest != registered.digest {
            return Ok(None);
        }
        Ok(Some(LocalMatch {
            base: self.base,
            key,
            path: verified.file.path,
            stamp: verified.stamp,
        }))
    }

    // Publish the complete scan in one transaction. The header also
    // guards against concurrent inserts. Unchanged rows keep their revisions.
    fn update<T>(
        &mut self,
        db: &mut Database<'_>,
        base: LibraryRevision,
        cancel: Option<&CancelToken>,
        approved: Option<(&Path, &FileStamp)>,
        edit: impl FnOnce(&mut Library) -> Result<T, IndexError>,
    ) -> Result<T, IndexError> {
        active(cancel)?;
        if self.base != base {
            return Err(DbError::Stale.into());
        }
        base.check(db)?;
        let observation = self.base.observation.checked_add(1).ok_or(DbError::Limit)?;
        let mut next = self.library.clone();
        let result = edit(&mut next)?;
        let mut pending = Vec::new();
        for row in next.entries() {
            active(cancel)?;
            if self.library.get(row.key) != Some(row) {
                let id = row.key.content;
                pending.push((id, format!("{ITEMS}{}", id.0), StoredEntry::encode(row)?));
            }
        }
        if pending.is_empty() {
            self.base.observation = observation;
            return Ok(result);
        }
        let header = serde_json::to_vec(&Header {
            profile: base.profile.0,
            count: next.entries().count(),
        })
        .map_err(|_| DbError::Invalid)?;
        let mut changes = vec![Change {
            collection: Collection::Library,
            key: HEADER,
            value: &header,
            expected: base.version,
        }];
        changes.extend(pending.iter().map(|(id, key, value)| Change {
            collection: Collection::Library,
            key,
            value,
            expected: self.versions.get(id).copied(),
        }));
        // Large indexes can take time to serialize. Check the approved
        // object after assembling the batch, just before publication.
        if let Some((path, stamp)) = approved {
            active(cancel)?;
            check_directory(path.parent().ok_or(LibraryError::Invalid)?)?;
            FileStamp::verify(path, Some(stamp))?;
        }
        active(cancel)?;
        let committed = db.commit(base.session, &changes)?;
        for (id, _, _) in pending {
            self.versions.insert(id, committed);
        }
        self.base.version = Some(committed);
        self.base.observation = observation;
        self.library = next;
        Ok(result)
    }

    pub fn publish(&mut self, db: &mut Database<'_>, scan: Scan) -> Result<(), IndexError> {
        self.publish_scans(db, vec![scan])
    }

    pub fn publish_scans(
        &mut self,
        db: &mut Database<'_>,
        scans: Vec<Scan>,
    ) -> Result<(), IndexError> {
        self.publish_cancellable(db, scans, &CancelToken::new())
    }

    pub fn publish_cancellable(
        &mut self,
        db: &mut Database<'_>,
        scans: Vec<Scan>,
        cancel: &CancelToken,
    ) -> Result<(), IndexError> {
        let base = scans.first().ok_or(LibraryError::Invalid)?.base;
        self.update(db, base, Some(cancel), None, |library| {
            let mut listings = Vec::with_capacity(scans.len());
            for scan in scans {
                if scan.base != base || check_directory(&scan.directory)? != scan.modified {
                    return Err(LibraryError::Stale.into());
                }
                let mut files = Vec::with_capacity(scan.observations.len());
                for observation in scan.observations {
                    active(Some(cancel))?;
                    FileStamp::verify(&observation.file.path, Some(&observation.stamp))?;
                    files.push(observation.file);
                }
                listings.push((scan.directory, files));
            }
            library.rescan_directories(listings)?;
            Ok(())
        })
    }

    /// Add one file without looking at the rest of its directory.
    pub fn add(
        &mut self,
        db: &mut Database<'_>,
        file: VerifiedFile,
        cancel: &CancelToken,
    ) -> Result<MediaKey, IndexError> {
        let VerifiedFile(Observation { file, stamp }) = file;
        let path = file.path.clone();
        FileStamp::verify(&path, Some(&stamp))?;
        self.update(
            db,
            self.base,
            Some(cancel),
            Some((&path, &stamp)),
            |library| Ok(library.add(file)?),
        )
    }

    /// Only an explicit offline notification can disconnect an inaccessible
    /// directory. A failed iterator never generates this transition.
    pub fn disconnect(
        &mut self,
        db: &mut Database<'_>,
        base: LibraryRevision,
        directory: &Path,
    ) -> Result<(), IndexError> {
        self.disconnect_cancellable(db, base, directory, &CancelToken::new())
    }

    pub fn disconnect_cancellable(
        &mut self,
        db: &mut Database<'_>,
        base: LibraryRevision,
        directory: &Path,
        cancel: &CancelToken,
    ) -> Result<(), IndexError> {
        self.update(db, base, Some(cancel), None, |library| {
            library.rescan(directory, Vec::new())?;
            Ok(())
        })
    }

    pub fn preview_relink(
        &self,
        key: MediaKey,
        file: AuthorizedFile,
    ) -> Result<Relink, IndexError> {
        self.preview_relink_cancellable(key, file, &CancelToken::new())
    }

    pub fn preview_relink_cancellable(
        &self,
        key: MediaKey,
        file: AuthorizedFile,
        cancel: &CancelToken,
    ) -> Result<Relink, IndexError> {
        active(Some(cancel))?;
        let entry = self.library.get(key).ok_or(LibraryError::Stale)?;
        if entry.available {
            return Err(LibraryError::NotMissing.into());
        }
        check_directory(file.path.parent().ok_or(LibraryError::Invalid)?)?;
        let candidate = inspect(file, Some(cancel))?;
        active(Some(cancel))?;
        self.library.check_relink(key, &candidate.file)?;
        Ok(Relink {
            base: self.base,
            key,
            candidate,
        })
    }

    /// Consume the exact choice shown to the user. Never reopen a different
    /// file, even if the new occupant has the same length or filename.
    pub fn confirm_relink(
        &mut self,
        db: &mut Database<'_>,
        choice: Relink,
    ) -> Result<(), IndexError> {
        if self.base != choice.base {
            return Err(DbError::Stale.into());
        }
        choice.base.check(db)?;
        let cancel = CancelToken::new();
        self.confirm_verified_relink(db, choice.recheck(&cancel)?, &cancel)
    }

    /// Consume a checked candidate. A changed file or stale observation
    /// cannot be committed while the foreground task is waiting for the writer.
    pub fn confirm_verified_relink(
        &mut self,
        db: &mut Database<'_>,
        verified: VerifiedRelink,
        cancel: &CancelToken,
    ) -> Result<(), IndexError> {
        let choice = verified.0;
        let Observation { file, stamp } = choice.candidate;
        let path = file.path.clone();
        self.update(
            db,
            choice.base,
            Some(cancel),
            Some((&path, &stamp)),
            |library| {
                library.relink(choice.key, file)?;
                Ok(())
            },
        )
    }

    pub fn observe_remote(
        &mut self,
        db: &mut Database<'_>,
        base: LibraryRevision,
        id: ResourceId,
        title: String,
    ) -> Result<MediaKey, IndexError> {
        self.update(db, base, None, None, |library| {
            Ok(library.observe_remote(id, title)?)
        })
    }

    /// Prepare only changed favorites, keeping the current header and row
    /// revisions as preconditions for the importer's single checked commit.
    pub(crate) fn favorite_changes(
        mut self,
        db: &Database<'_>,
        keys: impl Iterator<Item = MediaKey>,
    ) -> Result<Vec<(String, Record)>, DbError> {
        let mut changes = Vec::new();
        for key in keys {
            if self.library.get(key).ok_or(DbError::Stale)?.favorite {
                continue;
            }
            self.library
                .mark(key, Mark::Favorite(true))
                .map_err(|_| DbError::Stale)?;
            let entry = self.library.get(key).ok_or(DbError::Stale)?;
            changes.push((
                format!("{ITEMS}{}", key.content.0),
                Record {
                    revision: *self.versions.get(&key.content).ok_or(DbError::Stale)?,
                    value: StoredEntry::encode(entry)?,
                },
            ));
        }
        if !changes.is_empty() {
            let header = db.get(Collection::Library, HEADER)?.ok_or(DbError::Stale)?;
            if Some(header.revision) != self.base.version {
                return Err(DbError::Stale);
            }
            changes.push((HEADER.to_owned(), header));
        }
        Ok(changes)
    }

    pub fn mark(
        &mut self,
        db: &mut Database<'_>,
        base: LibraryRevision,
        key: MediaKey,
        mark: Mark,
    ) -> Result<(), IndexError> {
        self.mark_cancellable(db, base, key, mark, &CancelToken::new())
    }

    pub fn mark_cancellable(
        &mut self,
        db: &mut Database<'_>,
        base: LibraryRevision,
        key: MediaKey,
        mark: Mark,
        cancel: &CancelToken,
    ) -> Result<(), IndexError> {
        self.update(db, base, Some(cancel), None, |library| {
            Ok(library.mark(key, mark)?)
        })
    }

    /// Rebind a remote record after a provider object ID or short-link target
    /// change within the same profile, account and source. Advances revision
    /// to keep earlier cut progress isolated, without merging across accounts.
    pub fn relink_remote(
        &mut self,
        db: &mut Database<'_>,
        base: LibraryRevision,
        key: MediaKey,
        new_id: ResourceId,
        title: Option<String>,
        cancel: &CancelToken,
    ) -> Result<MediaKey, IndexError> {
        self.update(db, base, Some(cancel), None, |library| {
            Ok(library.relink_remote(key, new_id, title)?)
        })
    }
}

#[cfg(test)]
mod entry_tests {
    use super::*;
    use crate::{Profile, ProfileMode};

    #[test]
    fn single_lookup_rejects_another_profile_revision_and_corrupt_rows() {
        let temp = tempfile::tempdir().unwrap();
        let profile = Profile::open(temp.path(), ProfileMode::Normal).unwrap();
        let mut db = Database::open(&profile).unwrap();
        let key = MediaKey {
            profile: ProfileId(db.profile_id()),
            content: ContentId(1),
            revision: ContentRevision(1),
        };
        let header = serde_json::to_vec(&Header {
            profile: key.profile.0,
            count: 1,
        })
        .unwrap();
        let mut entry = StoredEntry {
            revision: 1,
            title: "track.mkv".into(),
            location: StoredLocation::Local {
                path: temp.path().join("track.mkv"),
                object: None,
                digest: [5; 32],
                captured: None,
            },
            available: true,
            favorite: false,
            bookmarked: false,
            last_opened: None,
        };
        let session = db.session_id();
        let collection = Collection::Library;
        let name = "entry/1";
        let original = serde_json::to_vec(&entry).unwrap();
        let first = db
            .commit(
                session,
                &[
                    Change {
                        collection,
                        key: HEADER,
                        value: &header,
                        expected: None,
                    },
                    Change {
                        collection,
                        key: name,
                        value: &original,
                        expected: None,
                    },
                ],
            )
            .unwrap();
        assert_eq!(LibraryIndex::entry(&db, key).unwrap().key, key);
        for stale in [
            MediaKey {
                profile: ProfileId(key.profile.0 ^ 1),
                ..key
            },
            MediaKey {
                revision: ContentRevision(2),
                ..key
            },
            MediaKey {
                content: ContentId(2),
                ..key
            },
        ] {
            assert!(matches!(
                LibraryIndex::entry(&db, stale),
                Err(IndexError::Library(LibraryError::Stale))
            ));
        }
        // The scan by digest keeps the good row beside a damaged one.
        let digest = hex_encode(&[5; 32]);
        let find = |db: &Database<'_>| {
            LibraryIndex::copies(db, &HashSet::from([digest.as_str()]))
                .unwrap()
                .into_iter()
                .map(|file| (file.key, file.path))
                .collect::<Vec<_>>()
        };
        assert_eq!(find(&db), [(key, None)]);
        fs::write(temp.path().join("track.mkv"), b"x").unwrap();
        assert_eq!(find(&db), [(key, Some(temp.path().join("track.mkv")))]);
        db.commit(
            session,
            &[Change {
                collection,
                key: "entry/0broken",
                value: b"{",
                expected: None,
            }],
        )
        .unwrap();
        assert_eq!(find(&db).len(), 1);
        // Even valid JSON cannot supersede the collection header.
        let orphan = db
            .commit(
                session,
                &[Change {
                    collection,
                    key: name,
                    value: &original,
                    expected: Some(first),
                }],
            )
            .unwrap();
        let broken = |db: &Database<'_>| {
            matches!(
                LibraryIndex::entry(db, key),
                Err(IndexError::Database(DbError::Corrupt))
            )
        };
        assert!(broken(&db));
        entry.title = "wrong.mkv".into();
        db.commit(
            session,
            &[
                Change {
                    collection,
                    key: HEADER,
                    value: &header,
                    expected: Some(first),
                },
                Change {
                    collection,
                    key: name,
                    value: &serde_json::to_vec(&entry).unwrap(),
                    expected: Some(orphan),
                },
            ],
        )
        .unwrap();
        assert!(broken(&db));
    }
}

#[cfg(test)]
mod relink_tests {
    use super::*;
    use crate::{Profile, ProfileMode};

    fn file(path: &Path) -> AuthorizedFile {
        AuthorizedFile {
            path: path.to_owned(),
            captured: None,
        }
    }

    #[test]
    fn revalidation_cannot_outlive_a_grant_rescan_or_file_replacement() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let home = root.join("original");
        let other = root.join("other");
        fs::create_dir(&home).unwrap();
        fs::create_dir(&other).unwrap();
        let original = home.join("same.mp4");
        let candidate = other.join("same.mp4");
        fs::write(&original, b"original").unwrap();
        fs::write(&candidate, b"new take").unwrap();
        let profile = Profile::open(&root, ProfileMode::Normal).unwrap();
        let mut db = Database::open(&profile).unwrap();
        let mut index = LibraryIndex::open(&db).unwrap();
        let scan = index.revision().scan(&home, [Ok(file(&original))]).unwrap();
        index.publish(&mut db, scan).unwrap();
        let key = index.view().entries().next().unwrap().key;
        index
            .mark(&mut db, index.revision(), key, Mark::Favorite(true))
            .unwrap();
        let revoked = CancelToken::new();
        revoked.cancel();
        assert!(
            index
                .disconnect_cancellable(&mut db, index.revision(), &home, &revoked)
                .is_err()
        );
        assert!(
            index
                .mark_cancellable(
                    &mut db,
                    index.revision(),
                    key,
                    Mark::Favorite(false),
                    &revoked
                )
                .is_err()
        );
        assert!(index.view().get(key).unwrap().available);
        index.disconnect(&mut db, index.revision(), &home).unwrap();
        assert!(index.preview_relink(key, file(&candidate)).is_err());
        fs::write(&candidate, b"original").unwrap();
        let pick = |index: &LibraryIndex| index.preview_relink(key, file(&candidate)).unwrap();
        let live = CancelToken::new();
        assert!(
            index
                .preview_relink_cancellable(key, file(&candidate), &revoked)
                .is_err()
        );
        assert!(pick(&index).recheck(&revoked).is_err());
        let verified = pick(&index).recheck(&live).unwrap();
        assert!(
            index
                .confirm_verified_relink(&mut db, verified, &revoked)
                .is_err()
        );
        let verified = pick(&index).recheck(&live).unwrap();
        let other_file = other.join("new.mp4");
        fs::rename(&candidate, &other_file).unwrap();
        fs::write(&candidate, b"original").unwrap();
        assert!(
            index
                .confirm_verified_relink(&mut db, verified, &live)
                .is_err()
        );
        let verified = pick(&index).recheck(&live).unwrap();
        let scan = index.revision().scan(&home, [Ok(file(&original))]).unwrap();
        index.publish(&mut db, scan).unwrap();
        assert!(
            index
                .confirm_verified_relink(&mut db, verified, &live)
                .is_err()
        );
        let restored = LibraryIndex::open(&db).unwrap();
        let row = restored.view().get(key).unwrap();
        assert!(row.available && row.favorite);
        assert!(matches!(&row.location,Location::Local(local) if local.path==original));
    }

    #[test]
    fn one_opened_file_joins_without_its_neighbors() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let folder = root.join("films");
        fs::create_dir(&folder).unwrap();
        let known = folder.join("known.mp4");
        let opened = folder.join("opened.mp4");
        fs::write(&known, b"known").unwrap();
        fs::write(&opened, b"opened").unwrap();
        let profile = Profile::open(&root, ProfileMode::Normal).unwrap();
        let mut db = Database::open(&profile).unwrap();
        let mut index = LibraryIndex::open(&db).unwrap();
        let live = CancelToken::new();
        let read = |path: &Path| VerifiedFile::read(path.to_owned(), &live).unwrap();
        let first = index.add(&mut db, read(&known), &live).unwrap();
        // Read before another change to the library, committed after it.
        let waiting = read(&opened);
        index
            .mark(&mut db, index.revision(), first, Mark::Favorite(true))
            .unwrap();
        let second = index.add(&mut db, waiting, &live).unwrap();
        assert_ne!(first, second);
        assert_eq!(index.add(&mut db, read(&opened), &live).unwrap(), second);
        let revoked = CancelToken::new();
        revoked.cancel();
        assert!(index.add(&mut db, read(&opened), &revoked).is_err());
        let changed = read(&opened);
        fs::write(&opened, b"another film").unwrap();
        assert!(index.add(&mut db, changed, &live).is_err());
        let stored = LibraryIndex::open(&db).unwrap();
        assert!(stored.view().get(first).unwrap().favorite);
        assert!(stored.view().get(second).unwrap().available);
        assert_eq!(stored.view().entries().count(), 2);
        assert!(LibraryIndex::file(&db, second).unwrap().digest.is_some());
    }

    #[test]
    fn remote_relink_preserves_marks_isolates_revision_and_blocks_cross_account_merge() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let profile = Profile::open(&root, ProfileMode::Normal).unwrap();
        let mut db = Database::open(&profile).unwrap();
        let mut index = LibraryIndex::open(&db).unwrap();
        let pid = db.profile_id();
        let live = CancelToken::new();

        let original_id = ResourceId {
            profile: pid,
            account: 7,
            source: 3,
            object: 100,
            revision: 1,
            representation: 0,
        };
        let other_id = ResourceId {
            object: 200,
            ..original_id
        };
        let key_a = index
            .observe_remote(&mut db, index.revision(), original_id, "Episode 1".into())
            .unwrap();
        let _key_b = index
            .observe_remote(&mut db, index.revision(), other_id, "Episode 2".into())
            .unwrap();
        index
            .mark(&mut db, index.revision(), key_a, Mark::Favorite(true))
            .unwrap();
        index
            .mark(&mut db, index.revision(), key_a, Mark::Bookmarked(true))
            .unwrap();

        // Cross-account, cross-source, and occupied-target relinks must fail closed.
        for (bad, expected) in [
            (
                ResourceId {
                    account: 8,
                    object: 300,
                    revision: 2,
                    ..original_id
                },
                LibraryError::Invalid,
            ),
            (
                ResourceId {
                    source: 9,
                    object: 300,
                    revision: 2,
                    ..original_id
                },
                LibraryError::Invalid,
            ),
            (
                ResourceId {
                    object: 200,
                    revision: 2,
                    ..original_id
                },
                LibraryError::Occupied,
            ),
        ] {
            assert_eq!(
                index.relink_remote(&mut db, index.revision(), key_a, bad, None, &live),
                Err(IndexError::Library(expected))
            );
        }

        // Valid same-account/same-source short-URL / object rotation succeeds
        // and advances revision so previous cut progress does not mix.
        let rotated = ResourceId {
            object: 305,
            revision: 1, // same raw revision still advances ContentRevision
            ..original_id
        };
        let updated = index
            .relink_remote(
                &mut db,
                index.revision(),
                key_a,
                rotated,
                Some("Episode 1 (Remastered)".into()),
                &live,
            )
            .unwrap();
        assert_eq!(updated.content, key_a.content);
        assert_eq!(updated.revision.0, 2);
        assert!(index.view().get(key_a).is_none());

        // A second rotation supplying a lower raw revision (e.g. 1 <= 2) must
        // advance monotonically (2 -> 3) and never rewind to collide with key_a.
        let rotated_again = ResourceId {
            object: 306,
            revision: 1,
            ..original_id
        };
        let third = index
            .relink_remote(
                &mut db,
                index.revision(),
                updated,
                rotated_again,
                None,
                &live,
            )
            .unwrap();
        assert_eq!(third.content, key_a.content);
        assert_eq!(third.revision.0, 3);
        assert_ne!(third, key_a);
        assert_ne!(third, updated);
        assert!(index.view().get(key_a).is_none());
        assert!(index.view().get(updated).is_none());

        let reopened = LibraryIndex::open(&db).unwrap();
        let entry = reopened.view().get(third).unwrap();
        assert!(entry.favorite && entry.bookmarked && entry.available);
        assert_eq!(entry.title, "Episode 1 (Remastered)");
        assert!(matches!(
            entry.location,
            Location::Remote {
                source: 3,
                account: 7,
                object: 306
            }
        ));
    }
}
