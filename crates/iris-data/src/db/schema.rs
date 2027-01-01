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
        .prepare_cached("SELECT profile, revision FROM state WHERE slot=1")?
        .query_row([], |row| Ok((row.get(0)?, row.get(1)?)))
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
    let mut objects = conn.prepare_cached("SELECT sql FROM sqlite_schema ORDER BY name LIMIT 4")?;
    let mut rows = objects.query([])?;
    let expected = [CHANGES, RECORDS, STATE];
    for sql in &expected[usize::from(version == 1)..] {
        let row = rows.next()?.ok_or(DbError::Corrupt)?;
        if row.get_ref(0)?.as_str().ok() != Some(*sql) {
            return Err(DbError::Unsupported);
        }
    }
    if rows.next()?.is_some() {
        return Err(DbError::Unsupported);
    }
    drop(rows);
    drop(objects);
    if conn.query_row("PRAGMA integrity_check(1)", [], |r| r.get::<_, String>(0))? != "ok" {
        return Err(DbError::Corrupt);
    }
    let revision = revision(conn, profile)?;
    let max_sql = if version == VERSION {
        "SELECT coalesce(max(revision),0) FROM changes"
    } else {
        "SELECT coalesce(max(revision),0) FROM records"
    };
    let highest: i64 = conn.prepare_cached(max_sql)?.query_row([], |r| r.get(0))?;
    if from_sql_int(highest)? != revision {
        return Err(DbError::Corrupt);
    }
    let bad_sql = "SELECT EXISTS(SELECT 1 FROM records r LEFT JOIN changes c USING(collection,key)
        WHERE c.revision IS NOT r.revision) OR EXISTS(SELECT 1 FROM pragma_foreign_key_check)";
    if version == VERSION && conn.prepare_cached(bad_sql)?.query_row([], |r| r.get(0))? {
        return Err(DbError::Corrupt);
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

fn advance_tx<T>(
    conn: &mut Connection,
    profile: u64,
    before_commit: impl FnOnce() -> Result<(), DbError>,
    write: impl FnOnce(&rusqlite::Transaction<'_>, i64) -> Result<(T, bool), DbError>,
) -> Result<T, DbError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let previous = sql_int(revision(&tx, profile)?)?;
    let next = previous.checked_add(1).ok_or(DbError::Limit)?;
    let (value, dirty) = write(&tx, next)?;
    if !dirty {
        return Ok(value);
    }
    let set_rev = "UPDATE state SET revision=?1 WHERE slot=1 AND revision=?2";
    if tx.prepare_cached(set_rev)?.execute([next, previous])? != 1 {
        return Err(DbError::Conflict);
    }
    before_commit()?;
    tx.commit()?;
    Ok(value)
}

pub(super) fn commit(
    conn: &mut Connection,
    profile: u64,
    changes: &[Change<'_>],
    recent: Option<(&str, super::RecentFile<'_>)>,
    moves: &[super::progress::Move],
    before_commit: impl FnOnce() -> Result<(), DbError>,
) -> Result<u64, DbError> {
    advance_tx(conn, profile, before_commit, |tx, next| {
        let mut ins = tx.prepare_cached(INSERT)?;
        let mut upd = tx.prepare_cached(UPDATE)?;
        let mut mrk = tx.prepare_cached(MARK)?;
        for c in changes {
            let (col, exp) = (c.collection as i64, c.expected.map(sql_int).transpose()?);
            let n = match exp {
                None => ins.execute(params![col, c.key, next, c.value])?,
                Some(old) => upd.execute(params![col, c.key, next, c.value, old])?,
            };
            if n != 1 {
                return Err(DbError::Conflict);
            }
            if mrk.execute(params![col, c.key, next, exp])? != 1 {
                return Err(DbError::Corrupt);
            }
        }
        for item in moves {
            let col = item.collection as i64;
            let prior = sql_int(item.revision)?;
            if item.from == item.to {
                let path = item.path.as_deref().ok_or(DbError::Invalid)?;
                if upd.execute(params![col, item.to, next, path, prior])? != 1
                    || mrk.execute(params![col, item.to, next, prior])? != 1
                {
                    return Err(DbError::Conflict);
                }
                continue;
            }
            let copy = "INSERT INTO records(collection,key,revision,value)
                        SELECT collection, ?3, ?4, coalesce(?6, value) FROM records
                        WHERE collection=?1 AND key=?2 AND revision=?5
                        ON CONFLICT(collection,key) DO NOTHING";
            let rename = "UPDATE changes SET key=?3, revision=?4, previous=?5 WHERE collection=?1 AND key=?2 AND revision=?5";
            let remove = "DELETE FROM records WHERE collection=?1 AND key=?2 AND revision=?3";
            if tx
                .prepare_cached(copy)?
                .execute(params![col, item.from, item.to, next, prior, item.path])?
                != 1
                || tx
                    .prepare_cached(rename)?
                    .execute(params![col, item.from, item.to, next, prior])?
                    != 1
                || tx
                    .prepare_cached(remove)?
                    .execute(params![col, item.from, prior])?
                    != 1
            {
                return Err(DbError::Conflict);
            }
        }
        if let Some((media, file)) = recent {
            write_recent(tx, next, media, file)?;
        }
        Ok((from_sql_int(next)?, true))
    })
}

/// Smallest valid UTF-8 string strictly greater than every UTF-8 string
/// starting with `prefix` under SQLite's `BINARY` collation, or `None` when
/// `prefix` is empty or every character is `char::MAX`.
pub(super) fn prefix_upper_bound(prefix: &str) -> Option<String> {
    for (idx, ch) in prefix.char_indices().rev() {
        if ch < char::MAX {
            let next = if ch == '\u{D7FF}' {
                '\u{E000}'
            } else {
                char::from_u32(ch as u32 + 1).expect("valid Unicode scalar")
            };
            let mut upper = String::with_capacity(idx + next.len_utf8());
            upper.push_str(&prefix[..idx]);
            upper.push(next);
            return Some(upper);
        }
    }
    None
}

fn delete_tx(
    conn: &mut Connection,
    profile: u64,
    before_commit: impl FnOnce() -> Result<(), DbError>,
    run: impl FnOnce(&rusqlite::Transaction<'_>, i64) -> Result<(usize, bool), DbError>,
) -> Result<usize, DbError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let current = sql_int(revision(&tx, profile)?)?;
    let (deleted, hit_max) = run(&tx, current)?;
    if deleted == 0 {
        return Ok(0);
    }
    if hit_max {
        // `changes` mirrors every `(collection, key, revision)` without multi-MB blobs.
        let max_sql = "SELECT coalesce(max(revision),0) FROM changes";
        let highest: i64 = tx.prepare_cached(max_sql)?.query_row([], |r| r.get(0))?;
        let set_sql = "UPDATE state SET revision=?1 WHERE slot=1";
        tx.prepare_cached(set_sql)?.execute([highest])?;
    }
    before_commit()?;
    tx.commit()?;
    Ok(deleted)
}

pub(super) fn delete_prefix(
    conn: &mut Connection,
    profile: u64,
    collection: i64,
    prefix: &str,
    before_commit: impl FnOnce() -> Result<(), DbError>,
) -> Result<usize, DbError> {
    delete_tx(conn, profile, before_commit, |tx, current| {
        let upper = prefix_upper_bound(prefix);
        let (c_sql, r_sql) = if upper.is_some() {
            (
                "DELETE FROM changes WHERE collection=?1 AND key>=?2 AND key<?3",
                "DELETE FROM records WHERE collection=?1 AND key>=?2 AND key<?3 RETURNING revision",
            )
        } else {
            (
                "DELETE FROM changes WHERE collection=?1 AND key>=?2",
                "DELETE FROM records WHERE collection=?1 AND key>=?2 RETURNING revision",
            )
        };
        let (mut chg, mut rec) = (tx.prepare_cached(c_sql)?, tx.prepare_cached(r_sql)?);
        let mut rows = if let Some(end) = upper.as_deref() {
            chg.execute(params![collection, prefix, end])?;
            rec.query(params![collection, prefix, end])?
        } else {
            chg.execute(params![collection, prefix])?;
            rec.query(params![collection, prefix])?
        };
        let (mut count, mut hit_max) = (0usize, false);
        while let Some(row) = rows.next()? {
            count += 1;
            hit_max |= row.get::<_, i64>(0)? == current;
        }
        Ok((count, hit_max))
    })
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
    delete_tx(conn, profile, before_commit, |tx, current| {
        let mut dc = tx.prepare_cached("DELETE FROM changes WHERE collection=?1 AND key=?2")?;
        let r_sql = "DELETE FROM records WHERE collection=?1 AND key=?2 RETURNING revision";
        let mut dr = tx.prepare_cached(r_sql)?;
        let (mut deleted, mut hit_max) = (0usize, false);
        for (col, key) in targets {
            dc.execute(params![col, key])?;
            let q = dr.query_row(params![col, key], |r| r.get::<_, i64>(0));
            if let Some(rev) = q.optional()? {
                deleted += 1;
                hit_max |= rev == current;
            }
        }
        Ok((deleted, hit_max))
    })
}

/// Reorder and bound the list inside the transaction that recorded playback.
fn write_recent(
    tx: &rusqlite::Transaction<'_>,
    next: i64,
    media: &str,
    file: super::RecentFile<'_>,
) -> Result<(), DbError> {
    let path = file.path.as_bytes();
    let collection = super::Collection::Queue as i64;
    let (mut latest, mut same, mut other) = (None::<u64>, Vec::new(), Vec::new());
    let mut scan = tx.prepare_cached(
        "SELECT key, value FROM records WHERE collection=?1 AND key>='recent/' AND key<'recent0' ORDER BY key",
    )?;
    let mut rows = scan.query([collection])?;
    while let Some(row) = rows.next()? {
        let key = row.get_ref(0)?.as_str().map_err(|_| DbError::Corrupt)?;
        let value = row.get_ref(1)?.as_blob().map_err(|_| DbError::Corrupt)?;
        let Some((ts, _, prior)) = super::progress::recent_parts(key) else {
            continue;
        };
        latest = Some(latest.map_or(ts, |cur| cur.max(ts)));
        let bucket = if prior == media || value == path {
            &mut same
        } else {
            &mut other
        };
        bucket.push(key.to_owned());
    }
    drop(rows);
    drop(scan);
    let min_at = latest.map_or(Ok(1), |ts| ts.checked_add(1).ok_or(DbError::Limit))?;
    let new_key = super::progress::recent_key(media, file.time.max(min_at), &file.version);
    super::check_key(&new_key)?;
    let surplus = (other.len() + 1).saturating_sub(super::RECENT_LIMIT);
    let mut del_c = tx.prepare_cached("DELETE FROM changes WHERE collection=?1 AND key=?2")?;
    let mut del_r = tx.prepare_cached("DELETE FROM records WHERE collection=?1 AND key=?2")?;
    for old_key in same.into_iter().chain(other.into_iter().take(surplus)) {
        del_c.execute(params![collection, old_key])?;
        del_r.execute(params![collection, old_key])?;
    }
    let (mut insert, mut mark) = (tx.prepare_cached(INSERT)?, tx.prepare_cached(MARK)?);
    if insert.execute(params![collection, &new_key, next, path])? == 0 {
        return Err(DbError::Conflict);
    }
    if mark.execute(params![collection, &new_key, next, None::<i64>])? != 1 {
        return Err(DbError::Corrupt);
    }
    Ok(())
}

/// Atomically insert every absent key in `keys` with the same `value` in one
/// transaction, skipping keys that already exist. Returns the number inserted.
pub(super) fn insert_absent_tx(
    conn: &mut Connection,
    profile: u64,
    collection: i64,
    keys: &[String],
    value: &[u8],
    before_commit: impl FnOnce() -> Result<(), DbError>,
) -> Result<usize, DbError> {
    if keys.is_empty() {
        return Ok(0);
    }
    advance_tx(conn, profile, before_commit, |tx, next| {
        let (mut insert, mut mark) = (tx.prepare_cached(INSERT)?, tx.prepare_cached(MARK)?);
        let mut inserted = 0usize;
        for key in keys {
            if insert.execute(params![collection, key, next, value])? != 0 {
                if mark.execute(params![collection, key, next, None::<i64>])? != 1 {
                    return Err(DbError::Corrupt);
                }
                inserted += 1;
            }
        }
        Ok((inserted, inserted > 0))
    })
}
