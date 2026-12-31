//! One ordinary profile, one writer. A stale key cancels the entire batch,
//! including any queue changes. Database snapshots exclude settings and works.

use crate::Profile;
use iris_base::{fs_util::FileStamp, text::has_control_or_bidi};
use rusqlite::{Connection, ErrorCode, OptionalExtension, params};
use std::{collections::HashSet, fmt, io, path::Path};

mod files;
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

/// The path of a recent file with its raw progress record.
pub type Recent = (String, Option<Vec<u8>>);

pub struct Database<'p> {
    // Drop the connection before releasing the writer lock.
    conn: Connection,
    lease: files::Lease<'p>,
    stamp: Option<FileStamp>,
    read_only: bool,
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

    pub(crate) fn restore_checked(
        profile: &'p Profile,
        source: &Path,
        validate: impl Fn() -> Result<(), DbError>,
    ) -> Result<Self, DbError> {
        files::open(profile, Some(source), validate)
    }

    /// Publish a verified SQLite-only backup to a new absolute path outside
    /// the active profile. Returns the revision captured in the snapshot.
    pub fn backup(&self, destination: &Path) -> Result<u64, DbError> {
        self.backup_checked(destination, || Ok(()))
    }

    pub(crate) fn backup_checked(
        &self,
        destination: &Path,
        validate: impl FnOnce() -> Result<(), DbError>,
    ) -> Result<u64, DbError> {
        let _guard = self.profile().publish_guard()?;
        self.check()?;
        files::snapshot(&self.conn, destination, self.profile(), || {
            validate()?;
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

    pub fn profile(&self) -> &'p Profile {
        self.lease.profile
    }

    pub fn profile_id(&self) -> u64 {
        self.profile().id()
    }

    pub fn session_id(&self) -> u64 {
        self.profile().session_id()
    }

    fn check(&self) -> Result<(), DbError> {
        self.lease.check(self.stamp.as_ref().ok_or(DbError::Stale)?)
    }

    pub(crate) fn writable_stamp(&self) -> Result<FileStamp, DbError> {
        self.check()?;
        if self.read_only {
            return Err(DbError::ReadOnly);
        }
        self.stamp.ok_or(DbError::Stale)
    }

    pub fn revision(&self) -> Result<u64, DbError> {
        self.check()?;
        schema::revision(&self.conn, self.profile_id())
    }

    pub fn get(&self, collection: Collection, key: &str) -> Result<Option<Record>, DbError> {
        check_key(key)?;
        self.check()?;
        let row: Option<(i64, Vec<u8>)> = self
            .conn
            .query_row(
                "SELECT revision, value FROM records WHERE collection=?1 AND key=?2",
                params![collection as i64, key],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        row.map(|(revision, value)| {
            Ok(Record {
                revision: from_sql_int(revision)?,
                value,
            })
        })
        .transpose()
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

    /// Continue after the last key until the page is empty. A byte-limited
    /// page can be shorter than the requested number of rows.
    pub fn list_page(
        &self,
        collection: Collection,
        prefix: &str,
        after: Option<&str>,
        limit: usize,
    ) -> Result<Vec<(String, Record)>, DbError> {
        if !(1..=PAGE_ROWS).contains(&limit) {
            return Err(DbError::Limit);
        }
        self.scan(collection, prefix, after, Some(limit))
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
        let mut query = self.conn.prepare(
            "SELECT key, revision, value FROM records
             WHERE collection=?1 AND key>=?2 AND key>?3 ORDER BY key LIMIT ?4",
        )?;
        let fetch = i64::try_from(limit + 1).map_err(|_| DbError::Limit)?;
        let mut rows = query.query(params![
            collection as i64,
            prefix,
            after.unwrap_or(""),
            fetch
        ])?;
        let mut answer = Vec::new();
        let mut bytes = 0;
        while let Some(row) = rows.next()? {
            let key: String = row.get(0)?;
            if !key.starts_with(prefix) {
                break;
            }
            let value = row.get_ref(2)?.as_blob().map_err(|_| DbError::Corrupt)?;
            bytes += key.len() + value.len();
            if bytes > BATCH_BYTES || answer.len() == limit {
                if page.is_some() {
                    break;
                }
                return Err(DbError::Limit);
            }
            answer.push((
                key,
                Record {
                    revision: from_sql_int(row.get(1)?)?,
                    value: value.to_vec(),
                },
            ));
        }
        Ok(answer)
    }

    /// Each touched record gets the returned revision. A previous session
    /// cannot update a reopened profile, even when key revisions still match.
    pub fn commit(&mut self, session: u64, changes: &[Change<'_>]) -> Result<u64, DbError> {
        self.commit_checked(session, changes, || Ok(()))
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
        if session != self.session_id() {
            return Err(DbError::Stale);
        }
        validate(changes)?;
        let _guard = self.profile().publish_guard()?;
        self.check()?;
        let lease = &self.lease;
        let stamp = self.stamp.ok_or(DbError::Stale)?;
        let result = schema::commit(&mut self.conn, lease.profile.id(), changes, || {
            preflight()?;
            lease.check_identity(&stamp)
        });
        // A rollback can also touch the file after dirty pages spill. Report
        // the actual transaction result even if the file disappears after it,
        // and prevent further access through a detached handle.
        self.stamp = lease
            .current_stamp()
            .ok()
            .filter(|new| new.object_id() == stamp.object_id());
        result
    }

    /// Count records whose key begins with a literal case-sensitive prefix.
    pub fn count_prefix(&self, collection: Collection, prefix: &str) -> Result<usize, DbError> {
        check_key(prefix)?;
        self.check()?;
        let count: i64 = self.conn.query_row(
            "SELECT count(*) FROM records WHERE collection=?1 AND substr(key, 1, length(?2))=?2",
            params![collection as i64, prefix],
            |row| row.get(0),
        )?;
        usize::try_from(count).map_err(|_| DbError::Limit)
    }

    /// Remove all records matching a literal case-sensitive prefix in one
    /// transaction and resync `state.revision` to the remaining max revision.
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
        if self.read_only {
            return Err(DbError::ReadOnly);
        }
        let _guard = self.profile().publish_guard()?;
        self.check()?;
        let lease = &self.lease;
        let stamp = self.stamp.ok_or(DbError::Stale)?;
        let result = schema::delete_prefix(
            &mut self.conn,
            lease.profile.id(),
            collection as i64,
            prefix,
            || lease.check_identity(&stamp),
        );
        if matches!(result, Ok(n) if n > 0) || result.is_err() {
            self.stamp = lease
                .current_stamp()
                .ok()
                .filter(|new| new.object_id() == stamp.object_id());
        }
        result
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

    /// Put a local file at the head of the recent list. The key orders by time
    /// and ends in the media identity, which finds its `progress/` record.
    pub fn touch_recent(
        &mut self,
        session: u64,
        media: &str,
        path: &str,
        now_ms: u64,
    ) -> Result<(), DbError> {
        let old = self.list(Collection::Queue, "recent/")?;
        // A clock set back must not hide the file that was just opened.
        let latest = old
            .iter()
            .filter_map(|(key, _)| key.split('/').nth(1)?.parse::<u64>().ok())
            .max()
            .unwrap_or(0);
        let at = now_ms.max(latest.saturating_add(1));
        let key = format!("recent/{at:020}/{media}");
        self.commit(
            session,
            &[Change {
                collection: Collection::Queue,
                key: &key,
                expected: None,
                value: path.as_bytes(),
            }],
        )?;
        let suffix = format!("/{media}");
        let (same, other): (Vec<_>, Vec<_>) = old
            .into_iter()
            .partition(|(key, rec)| key.ends_with(&suffix) || rec.value == path.as_bytes());
        let surplus = (other.len() + 1).saturating_sub(RECENT_LIMIT);
        for (key, _) in same.into_iter().chain(other.into_iter().take(surplus)) {
            self.delete_prefix(session, Collection::Queue, &key)?;
        }
        Ok(())
    }

    /// Recent local files, newest first, each with its raw progress record.
    pub fn recent(&self) -> Result<Vec<Recent>, DbError> {
        let mut items = Vec::new();
        for (key, rec) in self.list(Collection::Queue, "recent/")?.into_iter().rev() {
            let Ok(path) = String::from_utf8(rec.value) else {
                continue;
            };
            let progress = match key.splitn(3, '/').nth(2) {
                Some(media) => self
                    .get(Collection::Progress, &format!("progress/{media}"))?
                    .map(|rec| rec.value),
                None => None,
            };
            items.push((path, progress));
        }
        Ok(items)
    }

    /// Delete `recent/` entries (and any UTF-8 path/URI-valued `progress/`
    /// entries starting with `file://` or `/`) for which `should_prune`
    /// returns true. Binary `Resume` checkpoints are never guessed or dropped.
    pub fn prune_missing(
        &mut self,
        session: u64,
        mut should_prune: impl FnMut(&str) -> bool,
    ) -> Result<usize, DbError> {
        if session != self.session_id() {
            return Err(DbError::Stale);
        }
        if self.read_only {
            return Err(DbError::ReadOnly);
        }
        self.check()?;
        let mut targets = Vec::new();
        for (key, rec) in self.list(Collection::Queue, "recent/")? {
            if let Ok(text) = std::str::from_utf8(&rec.value) {
                let target = text.trim();
                if !target.is_empty() && should_prune(target) {
                    targets.push((Collection::Queue as i64, key));
                }
            }
        }
        for (key, rec) in self.list(Collection::Progress, "progress/")? {
            if let Ok(text) = std::str::from_utf8(&rec.value) {
                let target = text.trim();
                if (target.starts_with("file://") || target.starts_with('/'))
                    && should_prune(target)
                {
                    targets.push((Collection::Progress as i64, key));
                }
            }
        }
        if targets.is_empty() {
            return Ok(0);
        }
        let _guard = self.profile().publish_guard()?;
        self.check()?;
        let lease = &self.lease;
        let stamp = self.stamp.ok_or(DbError::Stale)?;
        let result = schema::delete_keys(&mut self.conn, lease.profile.id(), &targets, || {
            lease.check_identity(&stamp)
        });
        if matches!(result, Ok(n) if n > 0) || result.is_err() {
            self.stamp = lease
                .current_stamp()
                .ok()
                .filter(|new| new.object_id() == stamp.object_id());
        }
        result
    }

    /// Check whether a media URI or absolute path is bookmarked as a favorite.
    pub fn is_favorite(&self, uri: &str) -> Result<bool, DbError> {
        let key = favorite_key(uri)?;
        Ok(self.get(Collection::Library, &key)?.is_some())
    }

    /// List all bookmarked favorite URIs/paths in ascending key order.
    pub fn list_favorites(&self) -> Result<Vec<String>, DbError> {
        Ok(self
            .list(Collection::Library, FAVORITE_PREFIX)?
            .into_iter()
            .filter_map(|(key, _)| key.strip_prefix(FAVORITE_PREFIX).map(str::to_owned))
            .collect())
    }

    /// Toggle a favorite bookmark. Returns `Ok(true)` if storage changed,
    /// `Ok(false)` when already in the requested state.
    pub fn set_favorite(
        &mut self,
        session: u64,
        uri: &str,
        favorite: bool,
    ) -> Result<bool, DbError> {
        if session != self.session_id() {
            return Err(DbError::Stale);
        }
        if self.read_only {
            return Err(DbError::ReadOnly);
        }
        let key = favorite_key(uri)?;
        if favorite {
            if self.get(Collection::Library, &key)?.is_some() {
                return Ok(false);
            }
            self.commit(
                session,
                &[Change {
                    collection: Collection::Library,
                    key: &key,
                    expected: None,
                    value: b"1",
                }],
            )?;
            Ok(true)
        } else {
            let _guard = self.profile().publish_guard()?;
            self.check()?;
            let lease = &self.lease;
            let stamp = self.stamp.ok_or(DbError::Stale)?;
            let targets = [(Collection::Library as i64, key)];
            let deleted =
                schema::delete_keys(&mut self.conn, lease.profile.id(), &targets, || {
                    lease.check_identity(&stamp)
                })?;
            if deleted > 0 {
                self.stamp = lease
                    .current_stamp()
                    .ok()
                    .filter(|new| new.object_id() == stamp.object_id());
            }
            Ok(deleted > 0)
        }
    }
}

pub(crate) fn favorite_key(uri: &str) -> Result<String, DbError> {
    if uri.is_empty() || has_control_or_bidi(uri) {
        return Err(DbError::Invalid);
    }
    let key = format!("{FAVORITE_PREFIX}{uri}");
    check_key(&key)?;
    Ok(key)
}

pub(crate) fn check_snapshot(path: &Path, stamp: FileStamp) -> Result<(), DbError> {
    files::reject_sidecars(path)?;
    FileStamp::verify(path, Some(&stamp)).map_err(|_| DbError::Stale)
}

pub(crate) fn require_absent(profile: &Profile) -> Result<(), DbError> {
    let path = profile.checked_file(FILE)?;
    files::reject_sidecars(&path)?;
    if FileStamp::read(&path)?.is_some() {
        return Err(DbError::Conflict);
    }
    Ok(())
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
    let mut query =
        conn.prepare("SELECT key,revision,value FROM records WHERE collection=?1 ORDER BY key")?;
    for collection in [Collection::Notes, Collection::NoteDrafts] {
        let mut rows = query.query([collection as i64])?;
        while let Some(row) = rows.next()? {
            let key: String = row.get(0).map_err(|_| DbError::Corrupt)?;
            let record = Record {
                revision: from_sql_int(row.get(1)?)?,
                value: row.get(2)?,
            };
            visit(collection, &key, record)?;
        }
    }
    Ok(())
}

fn sql_int(value: u64) -> Result<i64, DbError> {
    i64::try_from(value).map_err(|_| DbError::Limit)
}

fn from_sql_int(value: i64) -> Result<u64, DbError> {
    u64::try_from(value).map_err(|_| DbError::Corrupt)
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
