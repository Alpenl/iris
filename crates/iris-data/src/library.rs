//! Local index adapter. The caller selects a directory and supplies its
//! authorized media entries. No recursive discovery or reading stored paths.
pub mod folders;
use crate::db::{Change, Collection, Database, DbError, Recent, Record};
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
    borrow::Cow,
    collections::{HashMap, HashSet},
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
    fn from(e: DbError) -> Self {
        Self::Database(e)
    }
}
impl From<LibraryError> for IndexError {
    fn from(e: LibraryError) -> Self {
        Self::Library(e)
    }
}
impl From<io::Error> for IndexError {
    fn from(e: io::Error) -> Self {
        Self::File(e.kind())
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
            .map(|e| (e.file.path.as_path(), e.stamp))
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
    /// Version of the exact handle whose bytes matched the indexed digest.
    pub fn stamp(&self) -> FileStamp {
        self.stamp
    }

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
        let auth = AuthorizedFile {
            path,
            captured: None,
        };
        Ok(Self(inspect(auth, Some(cancel))?))
    }

    /// Read on a background thread only while `path` still identifies the
    /// exact file version captured when playback opened.
    pub fn read_stamped(
        path: PathBuf,
        expected: FileStamp,
        cancel: &CancelToken,
    ) -> Result<Self, IndexError> {
        check_directory(path.parent().ok_or(LibraryError::Invalid)?)?;
        let auth = AuthorizedFile {
            path,
            captured: None,
        };
        Ok(Self(inspect_expected(auth, Some(expected), Some(cancel))?))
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
        let auth = AuthorizedFile {
            path: old.file.path.clone(),
            captured: old.file.captured,
        };
        let current = inspect(auth, Some(cancel))?;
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
    (!cancel.is_some_and(CancelToken::is_cancelled))
        .then_some(())
        .ok_or_else(|| io::ErrorKind::Interrupted.into())
}

fn inspect(file: AuthorizedFile, cancel: Option<&CancelToken>) -> io::Result<Observation> {
    inspect_expected(file, None, cancel)
}

fn inspect_expected(
    AuthorizedFile { path, captured }: AuthorizedFile,
    expected: Option<FileStamp>,
    cancel: Option<&CancelToken>,
) -> io::Result<Observation> {
    active(cancel)?;
    if let Some(expected) = expected {
        FileStamp::verify(&path, Some(&expected))?;
    }
    let (file, stamp) = open_stamped_file(&path)?.ok_or(io::ErrorKind::NotFound)?;
    if expected.is_some_and(|want| stamp != want) {
        return Err(io::ErrorKind::AlreadyExists.into());
    }
    let mut reader = (&file).take(stamp.len().saturating_add(1));
    let (mut digest, mut buffer, mut length) = (Context::new(&SHA256), [0; 64 * 1024], 0u64);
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
    let digest = digest
        .finish()
        .as_ref()
        .try_into()
        .expect("SHA-256 is 32 bytes");
    Ok(Observation {
        file: LocalFile {
            path,
            captured,
            digest,
            object: stamp.object_id(),
        },
        stamp,
    })
}

impl LibraryRevision {
    fn check(self, db: &Database<'_>) -> Result<(), IndexError> {
        let head_rev = db.get(Collection::Library, HEADER)?.map(|r| r.revision);
        (db.session_id() == self.session
            && db.profile_id() == self.profile.0
            && head_rev == self.version)
            .then_some(())
            .ok_or_else(|| DbError::Stale.into())
    }

    /// The file was outside the index when the desktop resolved its path.
    /// The writer must not start an independent row after another scan.
    pub fn track_file(
        self,
        db: &mut Database<'_>,
        media: MediaKey,
        file: &crate::db::OpenFile,
    ) -> Result<(), DbError> {
        self.check(db).map_err(|e| match e {
            IndexError::Database(err) => err,
            _ => DbError::Stale,
        })?;
        db.watch_open_file(media, file)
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
        let (modified, mut observations) = (check_directory(directory)?, Vec::new());
        for entry in entries {
            let input = entry?;
            (input.path.parent() == Some(directory))
                .then_some(())
                .ok_or(LibraryError::Invalid)?;
            (check_directory(directory)? == modified)
                .then_some(())
                .ok_or(LibraryError::Stale)?;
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
enum StoredLocation<'a> {
    Local {
        path: Cow<'a, Path>,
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
struct StoredEntry<'a> {
    revision: u64,
    location: StoredLocation<'a>,
    title: Cow<'a, str>,
    available: bool,
    favorite: bool,
    bookmarked: bool,
    last_opened: Option<u64>,
}

impl StoredEntry<'_> {
    fn encode(row: &Entry) -> Result<Vec<u8>, DbError> {
        let location = match &row.location {
            Location::Local(f) => StoredLocation::Local {
                path: Cow::Borrowed(&f.path),
                object: f.object,
                digest: f.digest,
                captured: f.captured,
            },
            &Location::Remote {
                source,
                account,
                object,
            } => StoredLocation::Remote {
                source,
                account,
                object,
            },
        };
        serde_json::to_vec(&StoredEntry {
            revision: row.key.revision.0,
            location,
            title: Cow::Borrowed(&row.title),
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
                path.is_absolute().then_some(()).ok_or(DbError::Corrupt)?;
                Location::Local(LocalFile {
                    path: path.into_owned(),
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
            title: self.title.into_owned(),
            available: self.available,
            favorite: self.favorite,
            bookmarked: self.bookmarked,
            last_opened: self.last_opened,
        })
    }
}

fn parse_entry_id(key: &str) -> Option<u64> {
    key.strip_prefix(ITEMS)
        .and_then(iris_base::text::parse_canonical_u64)
}

const HEADER: &str = "head";
const ITEMS: &str = "entry/";

pub struct LibraryIndex {
    library: Library,
    base: LibraryRevision,
    versions: Versions,
}

struct Versions {
    dense: Vec<u64>,
    extra: HashMap<ContentId, u64>,
}

impl Versions {
    fn with_capacity(count: usize) -> Self {
        Self {
            dense: vec![0; count.min(131_072).saturating_add(2)],
            extra: HashMap::new(),
        }
    }

    fn insert_unique(&mut self, id: ContentId, rev: u64) -> bool {
        if rev != 0
            && let Some(slot) = self.dense.get_mut(id.0 as usize)
        {
            return (*slot == 0).then(|| *slot = rev).is_some();
        }
        self.extra.insert(id, rev).is_none()
    }

    fn set(&mut self, id: ContentId, rev: u64) {
        if rev != 0
            && let Some(slot) = self.dense.get_mut(id.0 as usize)
        {
            *slot = rev;
            self.extra.remove(&id);
        } else {
            if let Some(slot) = self.dense.get_mut(id.0 as usize) {
                *slot = 0;
            }
            self.extra.insert(id, rev);
        }
    }

    fn get(&self, id: ContentId) -> Option<u64> {
        self.dense
            .get(id.0 as usize)
            .copied()
            .filter(|&v| v != 0)
            .or_else(|| self.extra.get(&id).copied())
    }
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
                let present =
                    entry.available && fs::symlink_metadata(&file.path).is_ok_and(|m| m.is_file());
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

fn parse_header(bytes: &[u8], profile: u64) -> Result<Header, DbError> {
    let header: Header = serde_json::from_slice(bytes).map_err(|_| DbError::Corrupt)?;
    (header.profile == profile)
        .then_some(header)
        .ok_or(DbError::Corrupt)
}

/// The revision of a nonempty index, or `None` before the first scan.
fn head(db: &Database<'_>) -> Result<Option<u64>, IndexError> {
    let Some(head) = db.get(Collection::Library, HEADER)? else {
        return Ok(None);
    };
    let header = parse_header(&head.value, db.profile_id())?;
    (header.count > 0 && (1..=db.revision()?).contains(&head.revision))
        .then_some(Some(head.revision))
        .ok_or_else(|| DbError::Corrupt.into())
}

fn decode_hex_digest(s: &str) -> Option<[u8; 32]> {
    let bytes = s.as_bytes();
    if bytes.len() != 64 {
        return None;
    }
    let nibble = |b: u8| match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        _ => None,
    };
    let mut out = [0u8; 32];
    for (i, slot) in out.iter_mut().enumerate() {
        *slot = (nibble(bytes[2 * i])? << 4) | nibble(bytes[2 * i + 1])?;
    }
    Some(out)
}

fn first_byte_mask(wanted: &HashSet<[u8; 32]>) -> [u64; 4] {
    let mut mask = [0u64; 4];
    for d in wanted {
        mask[(d[0] >> 6) as usize] |= 1u64 << (d[0] & 63);
    }
    mask
}

/// Fast zero-alloc check whether a serialized `StoredEntry` JSON payload may
/// contain a local digest in `wanted`. Returns `true` on match, malformed
/// `"digest":[` syntax, or `\u` escapes so strict `serde_json` decode handles
/// every unusual valid JSON representation with zero false negatives.
fn raw_entry_may_match_digest(value: &[u8], wanted: &HashSet<[u8; 32]>, mask: &[u64; 4]) -> bool {
    fn parse_u8_ws(mut b: &[u8]) -> Option<(u8, &[u8])> {
        b = b.trim_ascii_start();
        let (mut v, mut n) = (0u16, 0usize);
        while let Some(&c @ b'0'..=b'9') = b.get(n) {
            v = v * 10 + u16::from(c - b'0');
            if v > 255 {
                return None;
            }
            n += 1;
        }
        (n > 0).then_some((v as u8, &b[n..]))
    }
    let mut rest = value;
    while let Some(pos) = rest.windows(8).position(|w| w == b"\"digest\"") {
        rest = &rest[pos + 8..];
        let Some(after) = rest
            .trim_ascii_start()
            .strip_prefix(b":")
            .and_then(|s| s.trim_ascii_start().strip_prefix(b"["))
        else {
            continue;
        };
        let Some((b0, tail0)) = parse_u8_ws(after) else {
            return true;
        };
        let Some(mut b) = tail0.trim_ascii_start().strip_prefix(b",") else {
            return true;
        };
        if (mask[(b0 >> 6) as usize] & (1u64 << (b0 & 63))) == 0 {
            continue;
        }
        let mut digest = [0u8; 32];
        digest[0] = b0;
        for (idx, slot) in digest.iter_mut().enumerate().skip(1) {
            let Some((val, tail)) = parse_u8_ws(b) else {
                return true;
            };
            *slot = val;
            let sep = if idx < 31 { b"," } else { b"]" };
            let Some(next) = tail.trim_ascii_start().strip_prefix(sep) else {
                return true;
            };
            b = next;
        }
        if wanted.contains(&digest) {
            return true;
        }
    }
    value.contains(&b'\\') && value.windows(2).any(|w| w == b"\\u")
}

fn lib_change<'a>(key: &'a str, value: &'a [u8], expected: Option<u64>) -> Change<'a> {
    Change {
        collection: Collection::Library,
        key,
        value,
        expected,
    }
}

fn decode_entry(profile: ProfileId, content: ContentId, value: &[u8]) -> Result<Entry, DbError> {
    serde_json::from_slice::<StoredEntry>(value)
        .map_err(|_| DbError::Corrupt)?
        .into_entry(profile, content)
}

fn read_entry_bytes(
    profile: ProfileId,
    content: ContentId,
    head: u64,
    revision: u64,
    value: &[u8],
) -> Result<Entry, DbError> {
    (1..=head)
        .contains(&revision)
        .then_some(())
        .ok_or(DbError::Corrupt)?;
    let entry = decode_entry(profile, content, value)?;
    Library::is_valid_entry(profile, &entry)
        .then_some(entry)
        .ok_or(DbError::Corrupt)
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
        let entry = read_entry_bytes(profile, key.content, head, record.revision, &record.value)?;
        if entry.key != key {
            return Err(LibraryError::Stale.into());
        }
        Ok(entry)
    }

    /// Check the recorded cut and path inside this profile. No file access
    /// or whole-library scan on the writer. Recheck the stamp on a reader.
    pub fn recent(db: &Database<'_>) -> Result<Vec<(MediaKey, Recent)>, DbError> {
        let mut files = Vec::new();
        for record in db.recent()? {
            let Some(media) = record.media_key() else {
                continue;
            };
            if media.profile.0 != db.profile_id() {
                continue;
            }
            if !media.is_loose() {
                let Ok(entry) = Self::entry(db, media) else {
                    continue;
                };
                if !entry.available
                    || !matches!(entry.location, Location::Local(file) if file.path == Path::new(&record.path))
                {
                    continue;
                }
            }
            files.push((media, record));
        }
        Ok(files)
    }

    /// Every local file with one of these SHA-256 digests. Copies share a
    /// digest. A damaged row is skipped and never hides another.
    pub fn copies(
        db: &Database<'_>,
        digests: &HashSet<&str>,
    ) -> Result<Vec<LibraryFile>, IndexError> {
        let wanted: HashSet<[u8; 32]> = digests
            .iter()
            .filter_map(|d| decode_hex_digest(d))
            .collect();
        let (Some(head), false) = (head(db)?, wanted.is_empty()) else {
            return Ok(Vec::new());
        };
        let mask = first_byte_mask(&wanted);
        let (profile, mut found) = (ProfileId(db.profile_id()), Vec::new());
        db.for_each_prefix(Collection::Library, ITEMS, |key, revision, value| {
            if let Some(id) = parse_entry_id(key)
                && (1..=head).contains(&revision)
                && raw_entry_may_match_digest(value, &wanted, &mask)
                && let Ok(entry) = read_entry_bytes(profile, ContentId(id), head, revision, value)
                && matches!(&entry.location, Location::Local(f) if wanted.contains(&f.digest))
            {
                found.push(LibraryFile::new(entry));
            }
            Ok(())
        })?;
        Ok(found)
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
        let count = header
            .map(|r| parse_header(&r.value, profile.0))
            .transpose()?
            .map_or(0, |h| h.count);
        let mut versions = Versions::with_capacity(count);
        let mut rows = Vec::with_capacity(count.min(65_536));
        db.for_each_prefix(Collection::Library, ITEMS, |key, revision, value| {
            let content = ContentId(parse_entry_id(key).ok_or(DbError::Corrupt)?);
            if Some(revision) > base.version
                || !versions.insert_unique(content, revision)
                || rows.len() >= count
            {
                return Err(DbError::Corrupt);
            }
            rows.push(decode_entry(profile, content, value)?);
            Ok(())
        })?;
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
    pub fn revision(&self) -> LibraryRevision {
        self.base
    }
    pub fn file(db: &Database<'_>, key: MediaKey) -> Result<LibraryFile, IndexError> {
        Ok(LibraryFile::new(Self::entry(db, key)?))
    }
    pub fn publish(&mut self, db: &mut Database<'_>, scan: Scan) -> Result<(), IndexError> {
        self.publish_scans(db, vec![scan])
    }
    pub fn publish_scans(&mut self, db: &mut Database<'_>, s: Vec<Scan>) -> Result<(), IndexError> {
        self.publish_cancellable(db, s, &CancelToken::new())
    }
    /// Only an explicit offline notification can disconnect an inaccessible
    /// directory. A failed iterator never generates this transition.
    pub fn disconnect(
        &mut self,
        db: &mut Database<'_>,
        b: LibraryRevision,
        dir: &Path,
    ) -> Result<(), IndexError> {
        self.disconnect_cancellable(db, b, dir, &CancelToken::new())
    }
    pub fn preview_relink(
        &self,
        key: MediaKey,
        file: AuthorizedFile,
    ) -> Result<Relink, IndexError> {
        self.preview_relink_cancellable(key, file, &CancelToken::new())
    }
    pub fn mark(
        &mut self,
        db: &mut Database<'_>,
        b: LibraryRevision,
        k: MediaKey,
        m: Mark,
    ) -> Result<(), IndexError> {
        self.mark_cancellable(db, b, k, m, &CancelToken::new())
    }
    pub fn observe_remote(
        &mut self,
        db: &mut Database<'_>,
        b: LibraryRevision,
        id: ResourceId,
        title: String,
    ) -> Result<MediaKey, IndexError> {
        self.update(db, b, None, &[], |lib| Ok(lib.observe_remote(id, title)?))
    }

    /// For joining a committed scan to the caller's selected rows. Registered
    /// paths are metadata only and never grant permission to read a file.
    pub fn local_files(&self, dir: &Path) -> impl Iterator<Item = (MediaKey, &Path)> {
        let rows = self.library.search(
            Scope::Directory(dir),
            "",
            Filter::Available,
            Sort::Name,
            false,
        );
        rows.into_iter().filter_map(|row| match &row.location {
            Location::Local(f) => Some((row.key, f.path.as_path())),
            _ => None,
        })
    }

    /// Look up the caller's authorized file only. Don't enumerate its siblings,
    /// revive disconnected rows, or silently add a file to the library.
    pub fn resolve_local(
        &self,
        path: &Path,
        cancel: &CancelToken,
    ) -> Result<Option<LocalMatch>, IndexError> {
        active(Some(cancel))?;
        let Some((key, Location::Local(reg))) = self
            .library
            .local_by_path(path)
            .map(|r| (r.key, &r.location))
        else {
            return Ok(None);
        };
        check_directory(path.parent().ok_or(LibraryError::Invalid)?)?;
        let auth = AuthorizedFile {
            path: path.into(),
            captured: None,
        };
        let v = inspect(auth, Some(cancel))?;
        if v.file.object != reg.object || v.file.digest != reg.digest {
            return Ok(None);
        }
        Ok(Some(LocalMatch {
            base: self.base,
            key,
            path: v.file.path,
            stamp: v.stamp,
        }))
    }

    // Publish the complete scan in one transaction. The header also
    // guards against concurrent inserts. Unchanged rows keep their revisions.
    fn update<T>(
        &mut self,
        db: &mut Database<'_>,
        base: LibraryRevision,
        cancel: Option<&CancelToken>,
        approved: &[(PathBuf, FileStamp)],
        edit: impl FnOnce(&mut Library) -> Result<T, IndexError>,
    ) -> Result<T, IndexError> {
        active(cancel)?;
        if self.base != base {
            return Err(DbError::Stale.into());
        }
        base.check(db)?;
        let observation = self.base.observation.checked_add(1).ok_or(DbError::Limit)?;
        let (versions, mut committed_rows) = (&self.versions, None);
        let result = self.library.try_update(edit, |next, changed| {
            let positions = db.positions(next, approved)?;
            let pending = changed
                .iter()
                .map(|&id| {
                    active(cancel)?;
                    let row = next.get_by_id(id).ok_or(DbError::Corrupt)?;
                    Ok((id, format!("{ITEMS}{}", id.0), StoredEntry::encode(row)?))
                })
                .collect::<Result<Vec<_>, IndexError>>()?;
            let hdr = Header {
                profile: base.profile.0,
                count: next.len(),
            };
            let header = serde_json::to_vec(&hdr).map_err(|_| DbError::Invalid)?;
            let mut changes = Vec::with_capacity(1 + pending.len());
            changes.push(lib_change(HEADER, &header, base.version));
            changes.extend(
                pending
                    .iter()
                    .map(|(id, key, val)| lib_change(key, val, versions.get(*id))),
            );
            let mut last_directory = None;
            for (path, stamp) in approved {
                active(cancel)?;
                let directory = path.parent().ok_or(LibraryError::Invalid)?;
                if last_directory != Some(directory) {
                    check_directory(directory)?;
                    last_directory = Some(directory);
                }
                FileStamp::verify(path, Some(stamp))?;
            }
            active(cancel)?;
            if changed.is_empty() && positions.empty() {
                positions.committed(base.version.unwrap_or(0));
                return Ok(());
            }
            committed_rows = Some((
                db.commit_index(base.session, &changes, positions, || {
                    if cancel.is_some_and(CancelToken::is_cancelled) {
                        Err(DbError::Stale)
                    } else {
                        Ok(())
                    }
                })?,
                pending.into_iter().map(|(id, _, _)| id).collect::<Vec<_>>(),
            ));
            Ok(())
        })?;
        if let Some((committed, ids)) = committed_rows {
            for id in ids {
                self.versions.set(id, committed);
            }
            self.base.version = Some(committed);
        }
        self.base.observation = observation;
        Ok(result)
    }

    pub fn publish_cancellable(
        &mut self,
        db: &mut Database<'_>,
        scans: Vec<Scan>,
        cancel: &CancelToken,
    ) -> Result<(), IndexError> {
        let base = scans.first().ok_or(LibraryError::Invalid)?.base;
        let approved = scans
            .iter()
            .flat_map(Scan::file_stamps)
            .map(|(path, stamp)| (path.to_owned(), stamp))
            .collect::<Vec<_>>();
        self.update(db, base, Some(cancel), &approved, |library| {
            let mut listings = Vec::with_capacity(scans.len());
            for scan in scans {
                if scan.base != base || check_directory(&scan.directory)? != scan.modified {
                    return Err(LibraryError::Stale.into());
                }
                let mut files = Vec::with_capacity(scan.observations.len());
                for obs in scan.observations {
                    active(Some(cancel))?;
                    files.push(obs.file);
                }
                listings.push((scan.directory, files));
            }
            Ok(library.rescan_directories(listings)?)
        })
    }

    /// Add one file without looking at the rest of its directory.
    pub fn add(
        &mut self,
        db: &mut Database<'_>,
        VerifiedFile(Observation { file, stamp }): VerifiedFile,
        cancel: &CancelToken,
    ) -> Result<MediaKey, IndexError> {
        let path = file.path.clone();
        FileStamp::verify(&path, Some(&stamp))?;
        self.update(db, self.base, Some(cancel), &[(path, stamp)], |lib| {
            Ok(lib.add(file)?)
        })
    }

    pub fn disconnect_cancellable(
        &mut self,
        db: &mut Database<'_>,
        base: LibraryRevision,
        directory: &Path,
        cancel: &CancelToken,
    ) -> Result<(), IndexError> {
        self.update(db, base, Some(cancel), &[], |lib| {
            Ok(lib.rescan(directory, Vec::new())?)
        })
    }

    pub fn preview_relink_cancellable(
        &self,
        key: MediaKey,
        file: AuthorizedFile,
        cancel: &CancelToken,
    ) -> Result<Relink, IndexError> {
        active(Some(cancel))?;
        if self.library.get(key).ok_or(LibraryError::Stale)?.available {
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
        (self.base == choice.base)
            .then_some(())
            .ok_or(DbError::Stale)?;
        choice.base.check(db)?;
        let cancel = CancelToken::new();
        self.confirm_verified_relink(db, choice.recheck(&cancel)?, &cancel)
    }

    /// Consume a checked candidate. A changed file or stale observation
    /// cannot be committed while the foreground task is waiting for the writer.
    pub fn confirm_verified_relink(
        &mut self,
        db: &mut Database<'_>,
        VerifiedRelink(choice): VerifiedRelink,
        cancel: &CancelToken,
    ) -> Result<(), IndexError> {
        let Observation { file, stamp } = choice.candidate;
        let path = file.path.clone();
        self.update(db, choice.base, Some(cancel), &[(path, stamp)], |lib| {
            Ok(lib.relink(choice.key, file)?)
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
                    revision: self.versions.get(key.content).ok_or(DbError::Stale)?,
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

    pub fn mark_cancellable(
        &mut self,
        db: &mut Database<'_>,
        base: LibraryRevision,
        key: MediaKey,
        mark: Mark,
        cancel: &CancelToken,
    ) -> Result<(), IndexError> {
        self.update(db, base, Some(cancel), &[], |library| {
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
        self.update(db, base, Some(cancel), &[], |library| {
            Ok(library.relink_remote(key, new_id, title)?)
        })
    }
}

#[cfg(test)]
mod entry_tests {
    use super::{lib_change as ch, *};
    use crate::{Profile, ProfileMode};

    fn stored_local(path: PathBuf, digest: [u8; 32]) -> StoredEntry<'static> {
        let location = StoredLocation::Local {
            path: path.into(),
            object: None,
            digest,
            captured: None,
        };
        StoredEntry {
            revision: 1,
            title: "track.mkv".into(),
            location,
            available: true,
            favorite: false,
            bookmarked: false,
            last_opened: None,
        }
    }

    #[test]
    fn single_lookup_rejects_another_profile_revision_and_corrupt_rows() {
        let temp = tempfile::tempdir().unwrap();
        let profile = Profile::open(temp.path(), ProfileMode::Normal).unwrap();
        let mut db = Database::open(&profile).unwrap();
        let mk = |p, c, r| MediaKey {
            profile: ProfileId(p),
            content: ContentId(c),
            revision: ContentRevision(r),
        };
        let (pid, session, name) = (db.profile_id(), db.session_id(), "entry/1");
        let key = mk(pid, 1, 1);
        let header = serde_json::to_vec(&Header {
            profile: pid,
            count: 1,
        })
        .unwrap();
        let mut entry = stored_local(temp.path().join("track.mkv"), [5; 32]);
        let orig = serde_json::to_vec(&entry).unwrap();
        let init = [ch(HEADER, &header, None), ch(name, &orig, None)];
        let first = db.commit(session, &init).unwrap();
        assert_eq!(LibraryIndex::entry(&db, key).unwrap().key, key);
        let stale_err = IndexError::Library(LibraryError::Stale);
        for stale in [mk(pid ^ 1, 1, 1), mk(pid, 1, 2), mk(pid, 2, 1)] {
            assert_eq!(LibraryIndex::entry(&db, stale).err(), Some(stale_err));
        }
        let digest = hex_encode(&[5; 32]);
        let find = |db: &Database<'_>| {
            let rows = LibraryIndex::copies(db, &HashSet::from([digest.as_str()])).unwrap();
            rows.into_iter()
                .map(|f| (f.key, f.path))
                .collect::<Vec<_>>()
        };
        assert_eq!(find(&db), [(key, None)]);
        fs::write(temp.path().join("track.mkv"), b"x").unwrap();
        assert_eq!(find(&db), [(key, Some(temp.path().join("track.mkv")))]);
        db.commit(session, &[ch("entry/0broken", b"{", None)])
            .unwrap();
        assert_eq!(find(&db).len(), 1);
        let orphan = db.commit(session, &[ch(name, &orig, Some(first))]).unwrap();
        let corrupt = Some(IndexError::Database(DbError::Corrupt));
        assert_eq!(LibraryIndex::entry(&db, key).err(), corrupt);
        entry.title = "wrong.mkv".into();
        let bad = serde_json::to_vec(&entry).unwrap();
        db.commit(
            session,
            &[
                ch(HEADER, &header, Some(first)),
                ch(name, &bad, Some(orphan)),
            ],
        )
        .unwrap();
        assert_eq!(LibraryIndex::entry(&db, key).err(), corrupt);
    }

    #[test]
    fn copies_ignores_noncanonical_entry_keys() {
        let temp = tempfile::tempdir().unwrap();
        let profile = Profile::open(temp.path(), ProfileMode::Normal).unwrap();
        let mut db = Database::open(&profile).unwrap();
        let hdr = Header {
            profile: db.profile_id(),
            count: 1,
        };
        let header = serde_json::to_vec(&hdr).unwrap();
        let raw =
            serde_json::to_vec(&stored_local(temp.path().join("track.mkv"), [6; 32])).unwrap();
        let ops = [
            ch(HEADER, &header, None),
            ch("entry/1", &raw, None),
            ch("entry/+1", &raw, None),
            ch("entry/01", &raw, None),
        ];
        db.commit(db.session_id(), &ops).unwrap();
        let digest = hex_encode(&[6; 32]);
        let found = LibraryIndex::copies(&db, &HashSet::from([digest.as_str()])).unwrap();
        assert_eq!((found.len(), found[0].key.content), (1, ContentId(1)));
    }

    #[test]
    fn copies_prefilter_never_misses_decoy_digest_in_filename_or_escaped_keys() {
        let (d7, d9) = ([7u8; 32], [9u8; 32]);
        let wanted = HashSet::from([d7]);
        let mask = first_byte_mask(&wanted);
        let decoy_name =
            "\"digest\":[0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0].mkv";
        let decoy = serde_json::to_vec(&serde_json::json!({
            "revision": 1u64, "title": decoy_name, "available": true, "favorite": false, "bookmarked": false, "last_opened": null,
            "location": { "Local": { "path": format!("/tmp/{decoy_name}"), "object": null, "digest": d7, "captured": null } }
        }))
        .unwrap();
        assert!(raw_entry_may_match_digest(&decoy, &wanted, &mask));
        let escaped = br#"{"title":"\"digest\":[bad","location":{"Local":{"\u0064igest":[7,7]}}}"#;
        assert!(raw_entry_may_match_digest(escaped, &wanted, &mask));
        let other =
            serde_json::to_vec(&serde_json::json!({ "location": { "Local": { "digest": d9 } } }))
                .unwrap();
        assert!(!raw_entry_may_match_digest(&other, &wanted, &mask));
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

    fn setup() -> (tempfile::TempDir, PathBuf, Profile) {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let profile = Profile::open(&root, ProfileMode::Normal).unwrap();
        (temp, root, profile)
    }

    #[test]
    fn revalidation_cannot_outlive_a_grant_rescan_or_file_replacement() {
        let (_temp, root, profile) = setup();
        let (home, other) = (root.join("original"), root.join("other"));
        fs::create_dir(&home).unwrap();
        fs::create_dir(&other).unwrap();
        let (original, candidate) = (home.join("same.mp4"), other.join("same.mp4"));
        fs::write(&original, b"original").unwrap();
        fs::write(&candidate, b"new take").unwrap();
        let mut db = Database::open(&profile).unwrap();
        let mut idx = LibraryIndex::open(&db).unwrap();
        let scan = idx.revision().scan(&home, [Ok(file(&original))]).unwrap();
        idx.publish(&mut db, scan).unwrap();
        let key = idx.view().entries().next().unwrap().key;
        idx.mark(&mut db, idx.revision(), key, Mark::Favorite(true))
            .unwrap();
        let (live, dead) = (CancelToken::new(), CancelToken::new());
        dead.cancel();
        let rev = idx.revision();
        assert!(
            idx.disconnect_cancellable(&mut db, rev, &home, &dead)
                .is_err()
        );
        assert!(
            idx.mark_cancellable(&mut db, rev, key, Mark::Favorite(false), &dead)
                .is_err()
        );
        assert!(idx.view().get(key).unwrap().available);
        idx.disconnect(&mut db, rev, &home).unwrap();
        assert!(idx.preview_relink(key, file(&candidate)).is_err());
        fs::write(&candidate, b"original").unwrap();
        assert!(
            idx.preview_relink_cancellable(key, file(&candidate), &dead)
                .is_err()
        );
        let pick = |i: &LibraryIndex| i.preview_relink(key, file(&candidate)).unwrap();
        assert!(pick(&idx).recheck(&dead).is_err());
        let v = pick(&idx).recheck(&live).unwrap();
        assert!(idx.confirm_verified_relink(&mut db, v, &dead).is_err());
        let v = pick(&idx).recheck(&live).unwrap();
        fs::rename(&candidate, other.join("new.mp4")).unwrap();
        fs::write(&candidate, b"original").unwrap();
        assert!(idx.confirm_verified_relink(&mut db, v, &live).is_err());
        let v = pick(&idx).recheck(&live).unwrap();
        let scan = idx.revision().scan(&home, [Ok(file(&original))]).unwrap();
        idx.publish(&mut db, scan).unwrap();
        assert!(idx.confirm_verified_relink(&mut db, v, &live).is_err());
        let reopened = LibraryIndex::open(&db).unwrap();
        let row = reopened.view().get(key).unwrap();
        assert!(row.available && row.favorite);
        assert!(matches!(&row.location, Location::Local(local) if local.path == original));
    }

    #[test]
    fn a_corrupt_standalone_position_cannot_be_moved_or_publish_its_index() {
        let (_temp, root, profile) = setup();
        let path = root.join("one.mp4");
        fs::write(&path, b"one").unwrap();
        let mut db = Database::open(&profile).unwrap();
        let mut idx = LibraryIndex::open(&db).unwrap();
        let stamp = FileStamp::follow(&path).unwrap();
        let loose = MediaKey::loose(
            ProfileId(db.profile_id()),
            path.to_str().unwrap(),
            stamp.revision_key(),
        );
        let key = iris_core::history::progress_key(loose);
        let bad = Change {
            collection: Collection::Progress,
            key: &key,
            expected: None,
            value: b"unreadable",
        };
        assert_eq!(db.commit(db.session_id(), &[bad]), Ok(1));
        let link = crate::db::OpenFile::default();
        idx.revision().track_file(&mut db, loose, &link).unwrap();
        let cancel = CancelToken::new();
        let verified = VerifiedFile::read(path, &cancel).unwrap();
        assert_eq!(
            idx.add(&mut db, verified, &cancel),
            Err(IndexError::Database(DbError::Corrupt))
        );
        assert!(idx.view().is_empty());
        assert!(link.indexed().is_none() && !link.blocked());
        drop(db);
        let db = Database::open(&profile).unwrap();
        assert_eq!(db.revision(), Ok(1));
        assert_eq!(
            db.get(Collection::Progress, &key).unwrap().unwrap().value,
            bad.value
        );
        assert!(LibraryIndex::open(&db).unwrap().view().is_empty());
    }

    #[test]
    fn one_opened_file_joins_without_its_neighbors() {
        let (_temp, root, profile) = setup();
        let folder = root.join("films");
        fs::create_dir(&folder).unwrap();
        let (known, opened) = (folder.join("known.mp4"), folder.join("opened.mp4"));
        fs::write(&known, b"known").unwrap();
        fs::write(&opened, b"opened").unwrap();
        let mut db = Database::open(&profile).unwrap();
        let mut idx = LibraryIndex::open(&db).unwrap();
        let (live, revoked) = (CancelToken::new(), CancelToken::new());
        revoked.cancel();
        let read = |path: &Path| VerifiedFile::read(path.to_owned(), &live).unwrap();
        let first = idx.add(&mut db, read(&known), &live).unwrap();
        let waiting = read(&opened);
        idx.mark(&mut db, idx.revision(), first, Mark::Favorite(true))
            .unwrap();
        let second = idx.add(&mut db, waiting, &live).unwrap();
        assert_ne!(first, second);
        assert_eq!(idx.add(&mut db, read(&opened), &live).unwrap(), second);
        assert!(idx.add(&mut db, read(&opened), &revoked).is_err());
        let changed = read(&opened);
        fs::write(&opened, b"another film").unwrap();
        assert!(idx.add(&mut db, changed, &live).is_err());
        let stored = LibraryIndex::open(&db).unwrap();
        assert!(
            stored.view().get(first).unwrap().favorite
                && stored.view().get(second).unwrap().available
        );
        assert_eq!(stored.view().entries().count(), 2);
        assert!(LibraryIndex::file(&db, second).unwrap().digest.is_some());
    }

    #[test]
    fn verified_file_read_stamped_rejects_replacement_and_accepts_unchanged() {
        let (_temp, root, profile) = setup();
        let clip = root.join("clip.mp4");
        let other = root.join("other.mp4");
        fs::write(&clip, b"takeA").unwrap();
        fs::write(&other, b"takeB").unwrap();
        let mtime = fs::metadata(&clip).unwrap().modified().unwrap();
        fs::File::options()
            .write(true)
            .open(&other)
            .unwrap()
            .set_times(fs::FileTimes::new().set_modified(mtime))
            .unwrap();
        let stamp_a = FileStamp::read(&clip).unwrap().unwrap();
        let live = CancelToken::new();

        // Normal control: unchanged file with matching open-time stamp succeeds.
        let ok = VerifiedFile::read_stamped(clip.clone(), stamp_a, &live).unwrap();
        let mut db = Database::open(&profile).unwrap();
        let mut idx = LibraryIndex::open(&db).unwrap();
        let key_a = idx.add(&mut db, ok, &live).unwrap();

        // Counterexample 1: atomic swap with matching size & mtime is rejected.
        fs::rename(&clip, root.join("orig.mp4")).unwrap();
        fs::rename(&other, &clip).unwrap();
        assert_eq!(fs::metadata(&clip).unwrap().modified().unwrap(), mtime);
        assert!(VerifiedFile::read_stamped(clip.clone(), stamp_a, &live).is_err());

        // Counterexample 2: in-place overwrite is rejected for its prior stamp.
        let stamp_b = FileStamp::read(&clip).unwrap().unwrap();
        fs::write(&clip, b"takeC_edited").unwrap();
        assert!(VerifiedFile::read_stamped(clip.clone(), stamp_b, &live).is_err());

        // Counterexample 3: symlink replacement is rejected (Unix).
        #[cfg(unix)]
        {
            let stamp_c = FileStamp::read(&clip).unwrap().unwrap();
            fs::remove_file(&clip).unwrap();
            std::os::unix::fs::symlink(root.join("orig.mp4"), &clip).unwrap();
            assert!(VerifiedFile::read_stamped(clip.clone(), stamp_c, &live).is_err());
        }

        // Only the original verified file was ever added to the index.
        let reopened = LibraryIndex::open(&db).unwrap();
        assert_eq!(reopened.view().entries().count(), 1);
        assert!(reopened.view().get(key_a).is_some());
    }

    #[test]
    fn remote_relink_preserves_marks_isolates_revision_and_blocks_cross_account_merge() {
        let (_temp, _root, profile) = setup();
        let mut db = Database::open(&profile).unwrap();
        let mut idx = LibraryIndex::open(&db).unwrap();
        let (live, pid) = (CancelToken::new(), db.profile_id());
        let rid = move |account, source, object, revision| ResourceId {
            profile: pid,
            account,
            source,
            object,
            revision,
            representation: 0,
        };
        let r1 = rid(7, 3, 100, 1);
        let key_a = idx
            .observe_remote(&mut db, idx.revision(), r1, "Ep 1".into())
            .unwrap();
        let r2 = rid(7, 3, 200, 1);
        idx.observe_remote(&mut db, idx.revision(), r2, "Ep 2".into())
            .unwrap();
        idx.mark(&mut db, idx.revision(), key_a, Mark::Favorite(true))
            .unwrap();
        idx.mark(&mut db, idx.revision(), key_a, Mark::Bookmarked(true))
            .unwrap();
        for (bad, exp) in [
            (rid(8, 3, 300, 2), LibraryError::Invalid),
            (rid(7, 9, 300, 2), LibraryError::Invalid),
            (rid(7, 3, 200, 2), LibraryError::Occupied),
        ] {
            let res = idx.relink_remote(&mut db, idx.revision(), key_a, bad, None, &live);
            assert_eq!(res, Err(IndexError::Library(exp)));
        }
        let rev = idx.revision();
        let updated = idx
            .relink_remote(
                &mut db,
                rev,
                key_a,
                rid(7, 3, 305, 1),
                Some("Ep 1 HD".into()),
                &live,
            )
            .unwrap();
        assert_eq!((updated.content, updated.revision.0), (key_a.content, 2));
        assert!(idx.view().get(key_a).is_none());
        let rev = idx.revision();
        let third = idx
            .relink_remote(&mut db, rev, updated, rid(7, 3, 306, 1), None, &live)
            .unwrap();
        assert_eq!((third.content, third.revision.0), (key_a.content, 3));
        assert!(third != key_a && third != updated && idx.view().get(updated).is_none());
        let reopened = LibraryIndex::open(&db).unwrap();
        let entry = reopened.view().get(third).unwrap();
        assert!(entry.favorite && entry.bookmarked && entry.available && entry.title == "Ep 1 HD");
        let exp_loc = Location::Remote {
            source: 3,
            account: 7,
            object: 306,
        };
        assert!(entry.location == exp_loc);
    }
}
