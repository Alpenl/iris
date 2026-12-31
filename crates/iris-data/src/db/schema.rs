//! Internal Next schema. No legacy client database is opened for migration.
use super::{Change, DbError, from_sql_int, sql_int};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

const APP: i64 = i32::from_be_bytes(*b"IRIS") as i64;
pub(super) const VERSION: i64 = 2;

// Keep the declared schema closed. An unknown column, view or trigger means
// this build cannot guarantee lossless writes.
const STATE: &str = "CREATE TABLE state (
    slot INTEGER PRIMARY KEY CHECK(slot=1),
    profile INTEGER NOT NULL CHECK(profile>0),
    revision INTEGER NOT NULL CHECK(revision>=0)
) STRICT, WITHOUT ROWID";
const RECORDS: &str = "CREATE TABLE records (
    collection INTEGER NOT NULL CHECK(collection BETWEEN 1 AND 7),
    key TEXT NOT NULL CHECK(length(CAST(key AS BLOB)) BETWEEN 1 AND 4096
        AND instr(CAST(key AS BLOB), X'00')=0),
    revision INTEGER NOT NULL CHECK(revision>0),
    value BLOB NOT NULL CHECK(length(value)<=16777216),
    PRIMARY KEY(collection,key)
) STRICT, WITHOUT ROWID";
// One local marker per key, including the revision it superseded. It contains
// no payload, destination or upload state and does not accumulate sync work.
const CHANGES: &str = "CREATE TABLE changes (
    collection INTEGER NOT NULL,
    key TEXT NOT NULL,
    revision INTEGER NOT NULL CHECK(revision>0),
    previous INTEGER CHECK(previous>0 AND previous<revision),
    PRIMARY KEY(collection,key),
    FOREIGN KEY(collection,key) REFERENCES records(collection,key)
) STRICT, WITHOUT ROWID";

pub(super) fn create(conn: &mut Connection, profile: u64) -> Result<(), DbError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Exclusive)?;
    tx.pragma_update(None, "application_id", APP)?;
    tx.execute_batch(STATE)?;
    tx.execute_batch(RECORDS)?;
    tx.execute("INSERT INTO state VALUES(1,?1,0)", [sql_int(profile)?])?;
    tx.pragma_update(None, "user_version", 1)?;
    tx.commit()?;
    Ok(())
}

pub(super) fn upgrade(
    conn: &mut Connection,
    profile: u64,
    before_commit: impl FnOnce() -> Result<(), DbError>,
) -> Result<(), DbError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Exclusive)?;
    let (version, before) = inspect(&tx, profile)?;
    if version != 1 {
        return Err(DbError::Unsupported);
    }
    tx.execute_batch(CHANGES)?;
    tx.execute(
        "INSERT INTO changes SELECT collection,key,revision,NULL FROM records",
        [],
    )?;
    tx.pragma_update(None, "user_version", VERSION)?;
    if inspect(&tx, profile)? != (VERSION, before) {
        return Err(DbError::Corrupt);
    }
    before_commit()?;
    tx.commit()?;
    Ok(())
}

pub(super) fn revision(conn: &Connection, profile: u64) -> Result<u64, DbError> {
    let (id, revision): (i64, i64) = conn
        .query_row(
            "SELECT profile, revision FROM state WHERE slot=1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?
        .ok_or(DbError::Corrupt)?;
    if from_sql_int(id)? != profile {
        return Err(DbError::Stale);
    }
    from_sql_int(revision)
}

pub(super) fn inspect(conn: &Connection, profile: u64) -> Result<(i64, u64), DbError> {
    let version: i64 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    let app: i64 = conn.query_row("PRAGMA application_id", [], |row| row.get(0))?;
    if app != APP || !(1..=VERSION).contains(&version) {
        return Err(DbError::Unsupported);
    }
    let mut objects = conn.prepare("SELECT sql FROM sqlite_schema ORDER BY name LIMIT 4")?;
    let mut rows = objects.query([])?;
    let expected = [CHANGES, RECORDS, STATE];
    for sql in &expected[usize::from(version == 1)..] {
        let Some(row) = rows.next()? else {
            return Err(DbError::Corrupt);
        };
        if row.get_ref(0)?.as_str().ok() != Some(*sql) {
            return Err(DbError::Unsupported);
        }
    }
    if rows.next()?.is_some() {
        return Err(DbError::Unsupported);
    }
    let check: String = conn.query_row("PRAGMA integrity_check(1)", [], |row| row.get(0))?;
    if check != "ok" {
        return Err(DbError::Corrupt);
    }
    let revision = revision(conn, profile)?;
    let highest: i64 =
        conn.query_row("SELECT coalesce(max(revision),0) FROM records", [], |row| {
            row.get(0)
        })?;
    if from_sql_int(highest)? != revision {
        return Err(DbError::Corrupt);
    }
    if version == VERSION {
        let inconsistent: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM records r LEFT JOIN changes c USING(collection,key)
                 WHERE c.revision IS NOT r.revision) OR EXISTS(SELECT 1 FROM pragma_foreign_key_check)",
            [], |row| row.get(0)
        )?;
        if inconsistent {
            return Err(DbError::Corrupt);
        }
    }
    Ok((version, revision))
}

const INSERT: &str = "INSERT INTO records(collection,key,revision,value) VALUES(?1,?2,?3,?4)
                      ON CONFLICT(collection,key) DO NOTHING";
const UPDATE: &str = "UPDATE records SET revision=?3,value=?4
                      WHERE collection=?1 AND key=?2 AND revision=?5";
const MARK: &str = "INSERT INTO changes(collection,key,revision,previous) VALUES(?1,?2,?3,?4)
                    ON CONFLICT(collection,key) DO UPDATE
                    SET revision=excluded.revision,previous=excluded.previous
                    WHERE changes.revision=excluded.previous";

pub(super) fn commit(
    conn: &mut Connection,
    profile: u64,
    changes: &[Change<'_>],
    before_commit: impl FnOnce() -> Result<(), DbError>,
) -> Result<u64, DbError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let previous = sql_int(revision(&tx, profile)?)?;
    let next = previous.checked_add(1).ok_or(DbError::Limit)?;
    {
        let mut insert = tx.prepare_cached(INSERT)?;
        let mut update = tx.prepare_cached(UPDATE)?;
        let mut mark = tx.prepare_cached(MARK)?;
        for change in changes {
            let collection = change.collection as i64;
            let key = change.key;
            let expected = change.expected.map(sql_int).transpose()?;
            let changed = match expected {
                None => insert.execute(params![collection, key, next, change.value])?,
                Some(old) => update.execute(params![collection, key, next, change.value, old])?,
            };
            if changed != 1 {
                return Err(DbError::Conflict);
            }
            if mark.execute(params![collection, key, next, expected])? != 1 {
                return Err(DbError::Corrupt);
            }
        }
    }
    if tx.execute(
        "UPDATE state SET revision=?1 WHERE slot=1 AND revision=?2",
        [next, previous],
    )? != 1
    {
        return Err(DbError::Conflict);
    }
    before_commit()?;
    tx.commit()?;
    from_sql_int(next)
}

pub(super) fn delete_prefix(
    conn: &mut Connection,
    profile: u64,
    collection: i64,
    prefix: &str,
    before_commit: impl FnOnce() -> Result<(), DbError>,
) -> Result<usize, DbError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let version: i64 = tx.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    let _ = revision(&tx, profile)?;
    if version == VERSION {
        tx.execute(
            "DELETE FROM changes WHERE collection=?1 AND substr(key, 1, length(?2))=?2",
            params![collection, prefix],
        )?;
    }
    let deleted = tx.execute(
        "DELETE FROM records WHERE collection=?1 AND substr(key, 1, length(?2))=?2",
        params![collection, prefix],
    )?;
    if deleted == 0 {
        return Ok(0);
    }
    let highest: i64 =
        tx.query_row("SELECT coalesce(max(revision),0) FROM records", [], |row| {
            row.get(0)
        })?;
    tx.execute("UPDATE state SET revision=?1 WHERE slot=1", [highest])?;
    before_commit()?;
    tx.commit()?;
    Ok(deleted)
}

pub(super) fn delete_keys(
    conn: &mut Connection,
    profile: u64,
    targets: &[(i64, String)],
    before_commit: impl FnOnce() -> Result<(), DbError>,
) -> Result<usize, DbError> {
    if targets.is_empty() {
        return Ok(0);
    }
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let version: i64 = tx.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    let _ = revision(&tx, profile)?;
    let mut deleted = 0usize;
    {
        let mut del_change = if version == VERSION {
            Some(tx.prepare_cached("DELETE FROM changes WHERE collection=?1 AND key=?2")?)
        } else {
            None
        };
        let mut del_record =
            tx.prepare_cached("DELETE FROM records WHERE collection=?1 AND key=?2")?;
        for (collection, key) in targets {
            if let Some(stmt) = del_change.as_mut() {
                stmt.execute(params![collection, key])?;
            }
            deleted += del_record.execute(params![collection, key])?;
        }
    }
    if deleted == 0 {
        return Ok(0);
    }
    let highest: i64 =
        tx.query_row("SELECT coalesce(max(revision),0) FROM records", [], |row| {
            row.get(0)
        })?;
    tx.execute("UPDATE state SET revision=?1 WHERE slot=1", [highest])?;
    before_commit()?;
    tx.commit()?;
    Ok(deleted)
}
