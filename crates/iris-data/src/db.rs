//! One ordinary profile, one writer. A stale key cancels the entire batch,
//! including any queue changes. Database snapshots exclude settings and works.

use crate::Profile;
use iris_base::{fs_util::FileStamp, text::has_control_or_bidi};
use rusqlite::{Connection, ErrorCode, OptionalExtension, params};
use std::{collections::HashSet, fmt, io, path::Path};

mod files;
mod progress;
pub use progress::{OpenFile, Recent, RecentFile};
mod schema;
#[cfg(test)]
mod tests;

pub(crate) const FILE: &str = "library.sqlite3";
const RECORD_BYTES: usize = 16 * 1024 * 1024;
const BATCH_BYTES: usize = 64 * 1024 * 1024;
const BATCH_ROWS: usize = 65_536;
const PAGE_ROWS: usize = 4096;
const FAVORITE_PREFIX: &str = "favorite/";

/// Persisted discriminants. Only ordinary local records belong here.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(i64)]
pub enum Collection {
    Library = 1,
    PhotoMarks = 2,
    Notes = 3,
    NoteDrafts = 4,
    Progress = 5,
    Queue = 6,
    TimeMarkers = 7,
}

#[derive(Clone, PartialEq, Eq)]
pub struct Record {
    pub revision: u64,
    pub value: Vec<u8>,
}

impl fmt::Debug for Record {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Record")
            .field("revision", &self.revision)
            .field("bytes", &self.value.len())
            .finish()
    }
}

const RECENT_LIMIT: usize = 20;

#[derive(Clone, Copy)]
pub struct Change<'a> {
    pub collection: Collection,
    pub key: &'a str,
    /// None requires absence. Some requires an exact previous key revision.
    pub expected: Option<u64>,
    pub value: &'a [u8],
}

/// No SQLite message, record contents or path crosses this boundary.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DbError {
    Conflict,
    Invalid,
    Stale,
    ReadOnly,
    Storage,
    Corrupt,
    Limit,
    Busy,
    Unsupported,
}

impl fmt::Display for DbError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "local database {self:?}")
    }
}

impl std::error::Error for DbError {}

impl From<io::Error> for DbError {
    fn from(error: io::Error) -> Self {
        match error.kind() {
            io::ErrorKind::AlreadyExists => Self::Conflict,
            io::ErrorKind::WouldBlock => Self::Busy,
            io::ErrorKind::PermissionDenied | io::ErrorKind::ReadOnlyFilesystem => Self::ReadOnly,
            io::ErrorKind::InvalidInput => Self::Invalid,
            io::ErrorKind::UnexpectedEof | io::ErrorKind::InvalidData => Self::Corrupt,
            _ => Self::Storage,
        }
    }
}

impl From<rusqlite::Error> for DbError {
    fn from(error: rusqlite::Error) -> Self {
        match error.sqlite_error_code() {
            Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked) => Self::Busy,
            Some(ErrorCode::DatabaseCorrupt | ErrorCode::NotADatabase) => Self::Corrupt,
            Some(ErrorCode::ReadOnly) => Self::ReadOnly,
            Some(ErrorCode::TooBig) => Self::Limit,
            _ => Self::Storage,
        }
    }
}

pub struct Database<'p> {
    // Drop the connection before releasing the writer lock.
    conn: Connection,
    lease: files::Lease<'p>,
    stamp: Option<FileStamp>,
    read_only: bool,
    open_files: progress::OpenFiles,
}

impl<'p> Database<'p> {
    /// Existing data must pass a read-only inspection before any write.
    pub fn open(profile: &'p Profile) -> Result<Self, DbError> {
        files::open(profile, None, || Ok(()))
    }
    /// Reopen a known current profile. Neither recreate a missing database
    /// nor migrate a different schema while resuming an explicit session.
    pub fn open_current(profile: &'p Profile) -> Result<Self, DbError> {
        files::existing(profile, false)
    }
    /// Hold the same exclusive lease as a writer but deny SQLite writes,
    /// file creation and schema migration. Useful for offline diagnostics.
    pub fn open_read_only(profile: &'p Profile) -> Result<Self, DbError> {
        files::existing(profile, true)
    }
    /// Restore only into an absent database of the same profile. Never
    /// overwrite an edited database, even when its contents are unreadable.
    pub fn restore(profile: &'p Profile, source: &Path) -> Result<Self, DbError> {
        Self::restore_checked(profile, source, || Ok(()))
    }
    /// Publish a verified SQLite-only backup to a new absolute path outside
    /// the active profile. Returns the revision captured in the snapshot.
    pub fn backup(&self, destination: &Path) -> Result<u64, DbError> {
        self.backup_checked(destination, |_| Ok(()))
    }
    pub fn profile(&self) -> &'p Profile {
        self.lease.profile
    }
    pub fn profile_id(&self) -> u64 {
        self.profile().id()
    }
    pub fn session_id(&self) -> u64 {
        self.profile().session_id()
    }
    pub fn is_read_only(&self) -> bool {
        self.read_only
    }
    pub(crate) fn conn_for_read(&self) -> &Connection {
        &self.conn
    }
    fn check(&self) -> Result<(), DbError> {
        self.lease.check(self.stamp.as_ref().ok_or(DbError::Stale)?)
    }
    pub(crate) fn check_live(&self) -> Result<(), DbError> {
        self.check()
    }
    /// A literal case-sensitive prefix. A complete list exceeding the
    /// batch budget fails explicitly so it cannot be mistaken for EOF.
    pub fn list(
        &self,
        collection: Collection,
        prefix: &str,
    ) -> Result<Vec<(String, Record)>, DbError> {
        self.scan(collection, prefix, None, None)
    }
    /// Each touched record gets the returned revision. A previous session
    /// cannot update a reopened profile, even when key revisions still match.
    pub fn commit(&mut self, session: u64, changes: &[Change<'_>]) -> Result<u64, DbError> {
        self.commit_checked(session, changes, || Ok(()))
    }
    /// Delete saved playback progress (`progress/`), preserving folder skips
    /// and viewer reading bookmarks in `Collection::Progress`.
    pub fn clear_progress(&mut self, session: u64) -> Result<usize, DbError> {
        self.delete_prefix(session, Collection::Progress, "progress/")
    }
    /// Delete saved recent items (`recent/`) in `Collection::Queue`,
    /// preserving playlists, downloads, and selection state.
    pub fn clear_recent(&mut self, session: u64) -> Result<usize, DbError> {
        self.delete_prefix(session, Collection::Queue, "recent/")
    }
    /// Check whether a media URI or absolute path is bookmarked as a favorite.
    pub fn is_favorite(&self, uri: &str) -> Result<bool, DbError> {
        Ok(self
            .get(Collection::Library, &favorite_key(uri)?)?
            .is_some())
    }

    pub(crate) fn restore_checked(
        profile: &'p Profile,
        source: &Path,
        validate: impl Fn() -> Result<(), DbError>,
    ) -> Result<Self, DbError> {
        files::open(profile, Some(source), validate)
    }

    pub(crate) fn backup_checked(
        &self,
        destination: &Path,
        validate: impl FnOnce(&Path) -> Result<(), DbError>,
    ) -> Result<u64, DbError> {
        let _guard = self.profile().publish_guard()?;
        self.check()?;
        files::snapshot(&self.conn, destination, self.profile(), |staged| {
            validate(staged)?;
            self.check()
        })
    }

    pub(crate) fn visit_works(
        &self,
        visit: impl FnMut(Collection, &str, Record) -> Result<(), DbError>,
    ) -> Result<(), DbError> {
        self.check()?;
        visit_works(&self.conn, visit)?;
        self.check()
    }

    pub(crate) fn writable_stamp(&self) -> Result<FileStamp, DbError> {
        self.check()?;
        (!self.read_only).then_some(()).ok_or(DbError::ReadOnly)?;
        self.stamp.ok_or(DbError::Stale)
    }

    pub fn revision(&self) -> Result<u64, DbError> {
        self.check()?;
        schema::revision(&self.conn, self.profile_id())
    }

    pub fn get(&self, collection: Collection, key: &str) -> Result<Option<Record>, DbError> {
        check_key(key)?;
        self.check()?;
        let sql = "SELECT revision, value FROM records WHERE collection=?1 AND key=?2";
        let mut stmt = self.conn.prepare_cached(sql)?;
        let row = stmt
            .query_row(params![collection as i64, key], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .optional()?;
        row.map(|(rev, value)| {
            Ok(Record {
                revision: from_sql_int(rev)?,
                value,
            })
        })
        .transpose()
    }

    /// Continue after the last key until the page is empty. A byte-limited
    /// page can be shorter than the requested number of rows.
    pub fn list_page(
        &self,
        collection: Collection,
        prefix: &str,
        after: Option<&str>,
        limit: usize,
    ) -> Result<Vec<(String, Record)>, DbError> {
        (1..=PAGE_ROWS)
            .contains(&limit)
            .then_some(())
            .ok_or(DbError::Limit)?;
        self.scan(collection, prefix, after, Some(limit))
    }

    /// Stream records matching a literal prefix while borrowing SQLite's row
    /// memory directly, avoiding intermediate `String`/`Vec<u8>` allocations.
    pub(crate) fn for_each_prefix(
        &self,
        collection: Collection,
        prefix: &str,
        mut visit: impl FnMut(&str, u64, &[u8]) -> Result<(), DbError>,
    ) -> Result<(), DbError> {
        if !prefix.is_empty() {
            check_key(prefix)?;
        }
        self.check()?;
        let upper = schema::prefix_upper_bound(prefix);
        let mut stmt = self.conn.prepare_cached(if upper.is_some() {
            "SELECT key, revision, value FROM records WHERE collection=?1 AND key>=?2 AND key<?3 ORDER BY key"
        } else {
            "SELECT key, revision, value FROM records WHERE collection=?1 AND key>=?2 ORDER BY key"
        })?;
        let mut rows = match upper.as_deref() {
            Some(end) => stmt.query(params![collection as i64, prefix, end])?,
            None => stmt.query(params![collection as i64, prefix])?,
        };
        while let Some(row) = rows.next()? {
            visit(
                row.get_ref(0)?.as_str().map_err(|_| DbError::Corrupt)?,
                from_sql_int(row.get(1)?)?,
                row.get_ref(2)?.as_blob().map_err(|_| DbError::Corrupt)?,
            )?;
        }
        Ok(())
    }

    fn scan(
        &self,
        collection: Collection,
        prefix: &str,
        after: Option<&str>,
        page: Option<usize>,
    ) -> Result<Vec<(String, Record)>, DbError> {
        if !prefix.is_empty() {
            check_key(prefix)?;
        }
        if let Some(cursor) = after {
            check_key(cursor)?;
            if !cursor.starts_with(prefix) {
                return Err(DbError::Invalid);
            }
        }
        self.check()?;
        let limit = page.unwrap_or(BATCH_ROWS);
        let fetch = i64::try_from(limit + 1).map_err(|_| DbError::Limit)?;
        let upper = schema::prefix_upper_bound(prefix);
        let mut query = self.conn.prepare_cached(if upper.is_some() {
            "SELECT key, revision, value FROM records WHERE collection=?1 AND key>=?2 AND key<?3 AND key>?4 ORDER BY key LIMIT ?5"
        } else {
            "SELECT key, revision, value FROM records WHERE collection=?1 AND key>=?2 AND key>?3 ORDER BY key LIMIT ?4"
        })?;
        let cursor = after.unwrap_or("");
        let mut rows = match upper.as_deref() {
            Some(end) => query.query(params![collection as i64, prefix, end, cursor, fetch])?,
            None => query.query(params![collection as i64, prefix, cursor, fetch])?,
        };
        let (mut answer, mut bytes) = (Vec::new(), 0);
        while let Some(row) = rows.next()? {
            let key = row.get_ref(0)?.as_str().map_err(|_| DbError::Corrupt)?;
            let value = row.get_ref(2)?.as_blob().map_err(|_| DbError::Corrupt)?;
            bytes += key.len() + value.len();
            if bytes > BATCH_BYTES || answer.len() == limit {
                if page.is_some() {
                    break;
                }
                return Err(DbError::Limit);
            }
            answer.push((
                key.to_owned(),
                Record {
                    revision: from_sql_int(row.get(1)?)?,
                    value: value.to_vec(),
                },
            ));
        }
        Ok(answer)
    }

    fn check_writable(&self, session: u64) -> Result<(), DbError> {
        (session == self.session_id())
            .then_some(())
            .ok_or(DbError::Stale)?;
        (!self.read_only).then_some(()).ok_or(DbError::ReadOnly)
    }

    /// Execute one write transaction under the profile publisher guard and
    /// lease checks, always updating or detaching `self.stamp` when storage
    /// was modified or an error occurred.
    fn mutate_tx<T>(
        &mut self,
        session: u64,
        f: impl FnOnce(
            &mut Connection,
            u64,
            &dyn Fn() -> Result<(), DbError>,
        ) -> Result<(T, bool), DbError>,
    ) -> Result<T, DbError> {
        self.check_writable(session)?;
        let _guard = self.profile().publish_guard()?;
        self.check()?;
        let lease = &self.lease;
        let stamp = self.stamp.ok_or(DbError::Stale)?;
        let check_identity = || lease.check_identity(&stamp);
        let result = f(&mut self.conn, lease.profile.id(), &check_identity);
        // A rollback can also touch the file after dirty pages spill. Report
        // the actual transaction result even if the file disappears after it,
        // and prevent further access through a detached handle.
        if matches!(result, Ok((_, true))) || result.is_err() {
            self.stamp = lease
                .current_stamp()
                .ok()
                .filter(|new| new.object_id() == stamp.object_id());
        }
        result.map(|(value, _)| value)
    }

    /// Same session and compare-and-swap checks as [`Self::commit`].
    /// Run a final, nonblocking authorization check inside the SQLite
    /// transaction immediately before commit. Failure rolls back every
    /// row and the revision counter. Do not re-enter the profile writer.
    pub fn commit_checked(
        &mut self,
        session: u64,
        changes: &[Change<'_>],
        preflight: impl FnOnce() -> Result<(), DbError>,
    ) -> Result<u64, DbError> {
        (session == self.session_id())
            .then_some(())
            .ok_or(DbError::Stale)?;
        validate(changes)?;
        self.write_records(session, changes, None, &[], preflight)
    }

    /// Save a position and optionally promote its file in the recent list.
    /// Both records use the same media identity, revision and final check.
    pub fn commit_progress(
        &mut self,
        session: u64,
        position: Change<'_>,
        recent: Option<RecentFile<'_>>,
        preflight: impl FnOnce() -> Result<(), DbError>,
    ) -> Result<u64, DbError> {
        self.check_writable(session)?;
        let media = position
            .key
            .strip_prefix("progress/")
            .filter(|m| !m.is_empty() && position.collection == Collection::Progress)
            .ok_or(DbError::Invalid)?;
        validate(&[position])?;
        self.write_records(
            session,
            &[position],
            recent.map(|file| (media, file)),
            &[],
            preflight,
        )
    }

    pub(crate) fn commit_index(
        &mut self,
        session: u64,
        changes: &[Change<'_>],
        positions: progress::Positions,
        preflight: impl FnOnce() -> Result<(), DbError>,
    ) -> Result<u64, DbError> {
        validate(changes)?;
        let revision = self.write_records(session, changes, None, &positions.moves, preflight)?;
        positions.committed(revision);
        Ok(revision)
    }

    fn write_records(
        &mut self,
        session: u64,
        changes: &[Change<'_>],
        recent: Option<(&str, RecentFile<'_>)>,
        moves: &[progress::Move],
        preflight: impl FnOnce() -> Result<(), DbError>,
    ) -> Result<u64, DbError> {
        if let Some((media, RecentFile { path, .. })) = recent {
            if media.is_empty() || path.is_empty() || media.contains('\0') || path.contains('\0') {
                return Err(DbError::Invalid);
            }
            if progress::RECENT_PREFIX + media.len() > 4096 || path.len() > RECORD_BYTES {
                return Err(DbError::Limit);
            }
        }
        self.mutate_tx(session, |conn, profile, check| {
            let rev = schema::commit(conn, profile, changes, recent, moves, || {
                preflight().and_then(|()| check())
            })?;
            Ok((rev, true))
        })
    }

    /// Count records whose key begins with a literal case-sensitive prefix.
    pub fn count_prefix(&self, collection: Collection, prefix: &str) -> Result<usize, DbError> {
        check_key(prefix)?;
        self.check()?;
        let upper = schema::prefix_upper_bound(prefix);
        let mut stmt = self.conn.prepare_cached(if upper.is_some() {
            "SELECT count(*) FROM records WHERE collection=?1 AND key>=?2 AND key<?3"
        } else {
            "SELECT count(*) FROM records WHERE collection=?1 AND key>=?2"
        })?;
        let count: i64 = match upper.as_deref() {
            Some(end) => stmt.query_row(params![collection as i64, prefix, end], |r| r.get(0))?,
            None => stmt.query_row(params![collection as i64, prefix], |r| r.get(0))?,
        };
        usize::try_from(count).map_err(|_| DbError::Limit)
    }

    /// Remove all records matching a literal case-sensitive prefix in one
    /// transaction and advance `state.revision` monotonically when rows change.
    /// Does not touch unrelated namespaces or write when nothing matches.
    pub fn delete_prefix(
        &mut self,
        session: u64,
        collection: Collection,
        prefix: &str,
    ) -> Result<usize, DbError> {
        if session != self.session_id() {
            return Err(DbError::Stale);
        }
        check_key(prefix)?;
        self.mutate_tx(session, |conn, profile, check_identity| {
            let deleted =
                schema::delete_prefix(conn, profile, collection as i64, prefix, check_identity)?;
            Ok((deleted, deleted > 0))
        })
    }

    /// Delete exact `(collection, key)` entries in one transaction, advancing
    /// `state.revision` monotonically when at least one row is removed.
    pub(crate) fn delete_keys(
        &mut self,
        session: u64,
        targets: &[(Collection, String)],
    ) -> Result<usize, DbError> {
        self.check_writable(session)?;
        if targets.is_empty() {
            return Ok(0);
        }
        let mut raw = Vec::with_capacity(targets.len());
        for (collection, key) in targets {
            check_key(key)?;
            raw.push((*collection as i64, key.clone()));
        }
        self.mutate_tx(session, |conn, profile, check_identity| {
            let deleted = schema::delete_keys(conn, profile, &raw, check_identity)?;
            Ok((deleted, deleted > 0))
        })
    }

    /// Recent local files, newest first, each with its raw progress record.
    pub fn recent(&self) -> Result<Vec<Recent>, DbError> {
        self.check()?;
        let mut scan = self.conn.prepare_cached(
            "SELECT key, value FROM records
             WHERE collection=?1 AND key>='recent/' AND key<'recent0' ORDER BY key DESC",
        )?;
        let mut lookup = self
            .conn
            .prepare_cached("SELECT value FROM records WHERE collection=?1 AND key=?2")?;
        let mut rows = scan.query([Collection::Queue as i64])?;
        let mut items = Vec::new();
        let mut prog_key = String::with_capacity(64);
        let mut bytes = 0usize;
        while let Some(row) = rows.next()? {
            let key = row.get_ref(0)?.as_str().map_err(|_| DbError::Corrupt)?;
            let value = row.get_ref(1)?.as_blob().map_err(|_| DbError::Corrupt)?;
            bytes += key.len() + value.len();
            if bytes > BATCH_BYTES || items.len() == BATCH_ROWS {
                return Err(DbError::Limit);
            }
            let Ok(path) = std::str::from_utf8(value) else {
                continue;
            };
            let Some((_, version, media)) = progress::recent_parts(key) else {
                continue;
            };
            prog_key.clear();
            prog_key.push_str("progress/");
            prog_key.push_str(media);
            check_key(&prog_key)?;
            let p = params![Collection::Progress as i64, &prog_key];
            let progress = lookup.query_row(p, |r| r.get::<_, Vec<u8>>(0)).optional()?;
            items.push(Recent {
                path: path.to_owned(),
                media: media.to_owned(),
                version: version.to_owned(),
                progress,
            });
        }
        Ok(items)
    }

    /// Delete `recent/` entries (and any UTF-8 local path or `file://` URI
    /// `progress/` entries, including Unix `/` and Windows drive / `\\?\`
    /// paths) for which `should_prune` returns true. Binary `Resume`
    /// checkpoints are never guessed or dropped.
    pub fn prune_missing(
        &mut self,
        session: u64,
        mut should_prune: impl FnMut(&str) -> bool,
    ) -> Result<usize, DbError> {
        self.check_writable(session)?;
        let mut targets = Vec::new();
        for (col, prefix, uri_only) in [
            (Collection::Queue, "recent/", false),
            (Collection::Progress, "progress/", true),
        ] {
            self.for_each_prefix(col, prefix, |key, _, value| {
                if let Ok(t) = std::str::from_utf8(value).map(str::trim)
                    && ((!uri_only && !t.is_empty()) || is_local_progress_target(t))
                    && should_prune(t)
                {
                    targets.push((col as i64, key.to_owned()));
                }
                Ok(())
            })?;
        }
        if targets.is_empty() {
            return Ok(0);
        }
        self.mutate_tx(session, |conn, profile, check_identity| {
            let deleted = schema::delete_keys(conn, profile, &targets, check_identity)?;
            Ok((deleted, deleted > 0))
        })
    }

    /// List all bookmarked favorite URIs/paths in ascending key order.
    pub fn list_favorites(&self) -> Result<Vec<String>, DbError> {
        let mut out = Vec::new();
        self.for_each_prefix(Collection::Library, FAVORITE_PREFIX, |key, _, _| {
            if let Some(uri) = key.strip_prefix(FAVORITE_PREFIX) {
                out.push(uri.to_owned());
            }
            Ok(())
        })?;
        Ok(out)
    }

    /// Toggle a favorite bookmark. Returns `Ok(true)` if storage changed,
    /// `Ok(false)` when already in the requested state.
    pub fn set_favorite(
        &mut self,
        session: u64,
        uri: &str,
        favorite: bool,
    ) -> Result<bool, DbError> {
        self.check_writable(session)?;
        let key = favorite_key(uri)?;
        let col = Collection::Library as i64;
        self.mutate_tx(session, |conn, profile, check| {
            let n = if favorite {
                schema::insert_absent_tx(conn, profile, col, &[key], b"1", check)?
            } else {
                schema::delete_keys(conn, profile, &[(col, key)], check)?
            };
            Ok((n > 0, n > 0))
        })
    }

    /// Atomically add all absent favorite bookmarks in one transaction.
    pub(crate) fn add_favorites_batch(
        &mut self,
        session: u64,
        uris: &[String],
    ) -> Result<usize, DbError> {
        self.check_writable(session)?;
        let keys: Vec<_> = uris
            .iter()
            .map(|u| favorite_key(u))
            .collect::<Result<_, _>>()?;
        if keys.is_empty() {
            return self.check().map(|()| 0);
        }
        let col = Collection::Library as i64;
        self.mutate_tx(session, |conn, profile, check| {
            let n = schema::insert_absent_tx(conn, profile, col, &keys, b"1", check)?;
            Ok((n, n > 0))
        })
    }
}

pub(crate) fn favorite_key(uri: &str) -> Result<String, DbError> {
    if uri.is_empty() || has_control_or_bidi(uri) {
        return Err(DbError::Invalid);
    }
    let key = format!("{FAVORITE_PREFIX}{uri}");
    check_key(&key).map(|()| key)
}

fn strip_ascii_prefix<'a>(input: &'a str, prefix: &str) -> Option<&'a str> {
    input
        .get(..prefix.len())
        .filter(|head| head.eq_ignore_ascii_case(prefix))
        .map(|_| &input[prefix.len()..])
}

fn percent_decode(input: &str) -> Option<String> {
    let (bytes, mut out, mut i) = (input.as_bytes(), Vec::with_capacity(input.len()), 0);
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = std::str::from_utf8(bytes.get(i + 1..i + 3)?).ok()?;
            if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                return None;
            }
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn is_windows_drive_prefix(path: &str, allow_slash: bool) -> bool {
    match path.as_bytes() {
        [drive, b':', b'\\', ..] => drive.is_ascii_alphabetic(),
        [drive, b':', b'/', ..] if allow_slash => drive.is_ascii_alphabetic(),
        _ => false,
    }
}

/// Parse a local absolute path or `file://` URI for the selected OS path syntax
/// (`windows = true` for drive / `\\?\` verbatim disk paths, `false` for POSIX
/// `/` paths). Non-local URIs, UNC shares, relative paths, and malformed inputs
/// return `None`.
fn parse_local_path_for(raw: &str, windows: bool) -> Option<String> {
    let raw = raw.trim();
    if raw.is_empty() || raw.chars().any(char::is_control) {
        return None;
    }
    if let Some(rest) = strip_ascii_prefix(raw, "file://") {
        if rest.contains(['?', '#', '\\']) {
            return None;
        }
        let path_part = match strip_ascii_prefix(rest, "localhost") {
            Some(after) => after.starts_with('/').then_some(after)?,
            None => rest,
        };
        if !path_part.starts_with('/') || path_part.starts_with("//") {
            return None;
        }
        let decoded = percent_decode(path_part)?;
        if decoded.chars().any(char::is_control) {
            return None;
        }
        return if windows {
            let win = decoded.strip_prefix('/')?;
            if win.contains('\\')
                || !is_windows_drive_prefix(win, true)
                || win[3..].split('/').any(|s| s == "..")
            {
                return None;
            }
            Some(win.replace('/', "\\"))
        } else {
            if !decoded.starts_with('/')
                || decoded.starts_with("//")
                || decoded.split('/').any(|s| s == "..")
            {
                return None;
            }
            Some(decoded)
        };
    }
    if raw.contains("://") {
        return None;
    }
    if windows {
        if let Some(tail) = raw.strip_prefix(r"\\?\") {
            if !is_windows_drive_prefix(tail, false)
                || tail.contains('/')
                || tail[3..].split('\\').any(|s| s == "..")
            {
                return None;
            }
            return Some(raw.to_owned());
        }
        if is_windows_drive_prefix(raw, true) && !raw[3..].split(['\\', '/']).any(|s| s == "..") {
            return Some(raw.to_owned());
        }
        None
    } else {
        if !raw.starts_with('/') || raw.starts_with("//") || raw.split('/').any(|s| s == "..") {
            return None;
        }
        Some(raw.to_owned())
    }
}

fn is_local_progress_target(raw: &str) -> bool {
    parse_local_path_for(raw, false).is_some() || parse_local_path_for(raw, true).is_some()
}

fn local_uri_missing_with(
    raw: &str,
    windows: bool,
    probe: impl FnOnce(&Path) -> io::Result<bool>,
) -> bool {
    let Some(parsed) = parse_local_path_for(raw, windows) else {
        return false;
    };
    let path = Path::new(&parsed);
    if windows == cfg!(windows) && !path.is_absolute() {
        return false;
    }
    matches!(probe(path), Ok(false))
}

/// Returns `true` only when `raw` names a local absolute path or `file://` URI
/// for the current OS whose target is definitively absent (`ErrorKind::NotFound`).
/// Non-local URIs, UNC/relative paths, and any non-`NotFound` I/O error (such as
/// `PermissionDenied` or a temporarily inaccessible volume) fail closed (`false`).
pub fn local_uri_missing(raw: &str) -> bool {
    local_uri_missing_with(raw, cfg!(windows), Path::try_exists)
}

pub(crate) fn sql_int(value: u64) -> Result<i64, DbError> {
    i64::try_from(value).map_err(|_| DbError::Limit)
}
pub(crate) fn from_sql_int(value: i64) -> Result<u64, DbError> {
    u64::try_from(value).map_err(|_| DbError::Corrupt)
}
pub(crate) fn check_snapshot(path: &Path, stamp: FileStamp) -> Result<(), DbError> {
    files::reject_sidecars(path)?;
    FileStamp::verify(path, Some(&stamp)).map_err(|_| DbError::Stale)
}

pub(crate) fn require_absent(profile: &Profile) -> Result<(), DbError> {
    let path = profile.checked_file(FILE)?;
    files::reject_sidecars(&path)?;
    FileStamp::read(&path)?
        .is_none()
        .then_some(())
        .ok_or(DbError::Conflict)
}

// A backup is never opened as a second writable profile. Apply the same
// schema, journal and identity checks as restore before inspecting any work.
pub(crate) fn inspect_backup(
    profile: &Profile,
    source: &Path,
    visit: impl FnMut(Collection, &str, Record) -> Result<(), DbError>,
) -> Result<(FileStamp, u64), DbError> {
    let (reader, stamp) = files::read_only(source)?;
    let (_, revision) = schema::inspect(&reader, profile.id())?;
    visit_works(&reader, visit)?;
    check_snapshot(source, stamp)?;
    Ok((stamp, revision))
}

fn visit_works(
    conn: &Connection,
    mut visit: impl FnMut(Collection, &str, Record) -> Result<(), DbError>,
) -> Result<(), DbError> {
    let mut query = conn.prepare_cached(
        "SELECT key,revision,value FROM records WHERE collection=?1 ORDER BY key",
    )?;
    for collection in [Collection::Notes, Collection::NoteDrafts] {
        let mut rows = query.query([collection as i64])?;
        while let Some(row) = rows.next()? {
            let key = row.get_ref(0)?.as_str().map_err(|_| DbError::Corrupt)?;
            let record = Record {
                revision: from_sql_int(row.get(1)?)?,
                value: row.get(2)?,
            };
            visit(collection, key, record)?;
        }
    }
    Ok(())
}

fn check_key(key: &str) -> Result<(), DbError> {
    if key.is_empty() || key.contains('\0') {
        return Err(DbError::Invalid);
    }
    if key.len() > 4096 {
        return Err(DbError::Limit);
    }
    Ok(())
}

pub(crate) fn json_u64(b: &[u8]) -> Option<(u64, &[u8])> {
    let n = b.iter().take_while(|c| c.is_ascii_digit()).count();
    if n == 0 || (n > 1 && b[0] == b'0') {
        return None;
    }
    let mut v = 0u64;
    for &d in &b[..n] {
        v = v.checked_mul(10)?.checked_add(u64::from(d - b'0'))?;
    }
    Some((v, &b[n..]))
}

pub(crate) fn json_plain_str(b: &[u8]) -> Option<(&str, &[u8])> {
    let rest = b.strip_prefix(b"\"")?;
    let q = rest.iter().position(|&c| c == b'"')?;
    (!rest[..q].iter().any(|&c| c == b'\\' || c < 0x20))
        .then(|| std::str::from_utf8(&rest[..q]).ok())
        .flatten()
        .map(|s| (s, &rest[q + 1..]))
}

pub(crate) fn json_bool(b: &[u8]) -> Option<(bool, &[u8])> {
    b.strip_prefix(b"true")
        .map(|r| (true, r))
        .or_else(|| b.strip_prefix(b"false").map(|r| (false, r)))
}

fn validate(changes: &[Change<'_>]) -> Result<(), DbError> {
    if changes.is_empty() {
        return Err(DbError::Invalid);
    }
    if changes.len() > BATCH_ROWS {
        return Err(DbError::Limit);
    }
    let mut keys = HashSet::with_capacity(changes.len());
    let mut bytes = 0;
    for change in changes {
        check_key(change.key)?;
        if !keys.insert((change.collection, change.key)) {
            return Err(DbError::Invalid);
        }
        if change.value.len() > RECORD_BYTES {
            return Err(DbError::Limit);
        }
        bytes += change.key.len() + change.value.len();
        if bytes > BATCH_BYTES {
            return Err(DbError::Limit);
        }
        if change
            .expected
            .is_some_and(|revision| revision == 0 || revision > i64::MAX as u64)
        {
            return Err(DbError::Invalid);
        }
    }
    Ok(())
}
