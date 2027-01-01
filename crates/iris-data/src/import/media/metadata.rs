//! Explicit, locked snapshots of the frozen 0.0.67 stores. Resolve only
//! previously indexed paths. Never stat a location supplied by old data.
use super::{
    Collection, Database, ImportError::InvalidSource, LibraryIndex, Location, Plan, Report, Result,
    Status, Unmatched, UnmatchedReason, Write, frozen, index_wanted_uris, unresolved_reason,
};
use crate::{
    annotations::{decode_marks_row, encode_marks, mark_key},
    db::{DbError, from_sql_int},
    library::folders,
};
use iris_base::{
    bounded_json,
    text::{hex_encode, is_control_or_bidi},
};
use iris_core::{
    annotations::PhotoMarks,
    history::{ColorLabel, FolderSkip, TimeMarker, encode_progress, progress_key},
};
use rusqlite::params;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::Path,
};

pub(super) const ANNOTATION_BYTES: usize = 16 << 20;
pub(super) const FOLDER_BYTES: usize = 1 << 20;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Point {
    id: String,
    position_ms: String,
    label: String,
    color: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Marks {
    rating: u8,
    color: Option<String>,
    rejected: bool,
    markers: BTreeMap<String, Point>,
}

fn color(value: Option<String>) -> Result<Option<ColorLabel>> {
    value
        .map(|s| ColorLabel::parse(&s).ok_or(InvalidSource))
        .transpose()
}

fn prepare_lookup<'a>(db: &'a Database<'_>) -> Result<rusqlite::CachedStatement<'a>> {
    let sql = "SELECT revision, value FROM records WHERE collection=?1 AND key=?2";
    Ok(db
        .conn_for_read()
        .prepare_cached(sql)
        .map_err(DbError::from)?)
}

fn query_row<T>(
    stmt: &mut rusqlite::CachedStatement<'_>,
    col: Collection,
    key: &str,
    map: impl FnOnce(u64, &[u8]) -> Result<T>,
) -> Result<Option<T>> {
    let mut rows = stmt
        .query(params![col as i64, key])
        .map_err(DbError::from)?;
    let Some(r) = rows.next().map_err(DbError::from)? else {
        return Ok(None);
    };
    let rev = from_sql_int(r.get(0).map_err(|_| DbError::Corrupt)?)?;
    let blob = r
        .get_ref(1)
        .map_err(DbError::from)?
        .as_blob()
        .map_err(|_| DbError::Corrupt)?;
    map(rev, blob).map(Some)
}

impl Marks {
    fn validated(self) -> Result<(PhotoMarks, Vec<TimeMarker>)> {
        let marks =
            PhotoMarks::new(self.rating, color(self.color)?, self.rejected).ok_or(InvalidSource)?;
        if self.markers.len() > TimeMarker::LIMIT {
            return Err(InvalidSource);
        }
        let mut items = Vec::with_capacity(self.markers.len());
        for (id, point) in self.markers {
            let ms =
                iris_base::text::parse_canonical_u64(&point.position_ms).ok_or(InvalidSource)?;
            let item = TimeMarker {
                id,
                position_ms: ms,
                label: point.label,
                color: color(point.color)?,
            };
            if point.id != item.id
                || !item.valid_fields()
                || item
                    .label
                    .chars()
                    .any(|c| iris_base::text::is_unsafe_line_char(c) && !matches!(c, '\t' | '\n'))
            {
                return Err(InvalidSource);
            }
            items.push(item);
        }
        items.sort_by(|a, b| (a.position_ms, &a.id).cmp(&(b.position_ms, &b.id)));
        Ok((marks, items))
    }
}

impl Plan {
    fn metadata(size: usize, items: usize) -> Self {
        let summary = Report {
            status: Status::AlreadyMatches,
            source_bytes: size as u64,
            items,
            unmatched: vec![],
            offline: 0,
            duplicates: 0,
        };
        Self {
            summary,
            writes: vec![],
            playlist_copy: None,
        }
    }

    fn unmatched(&mut self, row: usize, reason: UnmatchedReason) {
        self.summary.unmatched.push(Unmatched {
            row: row + 1,
            reason,
        });
        self.summary.status = Status::Conflict;
    }

    // An existing record, even a cleared rule or an empty set of markers,
    // belongs to the user. Only absent rows can receive imported metadata.
    fn stage(
        &mut self,
        stmt: &mut rusqlite::CachedStatement<'_>,
        collection: Collection,
        key: String,
        value: Vec<u8>,
    ) -> Result<()> {
        match query_row(stmt, collection, &key, |_, blob| {
            Ok(blob == value.as_slice())
        })? {
            Some(false) => self.summary.status = Status::Conflict,
            Some(true) => {}
            None => {
                if self.summary.status == Status::AlreadyMatches {
                    self.summary.status = Status::Ready;
                }
                self.writes.push(Write {
                    collection,
                    key,
                    value,
                    expected: None,
                });
            }
        }
        Ok(())
    }
}

pub(super) fn annotations(db: &Database<'_>, library: &LibraryIndex, bytes: &[u8]) -> Result<Plan> {
    let records: BTreeMap<String, Marks> =
        bounded_json::decode_exact(bytes, ANNOTATION_BYTES).map_err(|_| InvalidSource)?;
    if records.len() > 4096 || records.values().map(|v| v.markers.len()).sum::<usize>() > 10_000 {
        return Err(InvalidSource);
    }
    db.check_live()?;
    let wanted: HashSet<&str> = records.keys().map(String::as_str).collect();
    let indexed = index_wanted_uris(library, &wanted);
    let mut stmt = prepare_lookup(db)?;
    let mut plan = Plan::metadata(bytes.len(), records.len());
    for (row, (uri, marks)) in records.into_iter().enumerate() {
        if uri.is_empty() || uri.len() > 8192 || uri.chars().any(is_control_or_bidi) {
            return Err(InvalidSource);
        }
        let (marks, points) = marks.validated()?;
        let Some(Some((entry, digest))) = indexed.get(&uri) else {
            plan.unmatched(row, unresolved_reason(&indexed, &uri));
            continue;
        };
        plan.summary.offline += usize::from(!entry.available);
        if marks != PhotoMarks::default() {
            let mkey = mark_key(entry.key);
            let existing = query_row(&mut stmt, Collection::PhotoMarks, &mkey, |rev, blob| {
                Ok(decode_marks_row(rev, blob)?.0)
            })?
            .unwrap_or_default();
            if existing != marks {
                let raw = encode_marks(marks, [0; 3])?;
                plan.stage(&mut stmt, Collection::PhotoMarks, mkey, raw)?;
            }
        }
        if !points.is_empty() {
            let val = TimeMarker::encode(&hex_encode(digest), &points).ok_or(InvalidSource)?;
            plan.stage(
                &mut stmt,
                Collection::TimeMarkers,
                TimeMarker::key(entry.key),
                val,
            )?;
        }
    }
    drop(stmt);
    db.check_live()?;
    Ok(plan)
}

/// Only positive-duration records carry a playback checkpoint. Do not infer
/// ordering between the two players or replace a local progress candidate.
pub(super) fn progress(db: &Database<'_>, library: &LibraryIndex, bytes: &[u8]) -> Result<Plan> {
    let records = frozen::records(bytes).ok_or(InvalidSource)?;
    let wanted = records
        .iter()
        .filter(|r| r.progress.is_some())
        .map(|r| r.uri.as_str())
        .collect::<HashSet<_>>();
    let indexed = index_wanted_uris(library, &wanted);
    let mut plan = Plan::metadata(bytes.len(), wanted.len());
    let mut stmt = prepare_lookup(db)?;
    for record in records {
        let Some(point) = record.progress else {
            continue;
        };
        let Some(Some((entry, _))) = indexed.get(&record.uri) else {
            plan.unmatched(record.row - 1, unresolved_reason(&indexed, &record.uri));
            continue;
        };
        plan.summary.offline += usize::from(!entry.available);
        plan.stage(
            &mut stmt,
            Collection::Progress,
            progress_key(entry.key),
            encode_progress(&[point]).ok_or(InvalidSource)?,
        )?;
    }
    db.check_live()?;
    Ok(plan)
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Cuts {
    intro_seconds: u16,
    outro_seconds: u16,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Rules {
    version: u8,
    folders: BTreeMap<String, Cuts>,
}

pub(super) fn skips(db: &Database<'_>, library: &LibraryIndex, bytes: &[u8]) -> Result<Plan> {
    let rules: Rules =
        bounded_json::decode_exact(bytes, FOLDER_BYTES).map_err(|_| InvalidSource)?;
    if rules.version != 1
        || rules.folders.len() > 65_536
        || rules
            .folders
            .keys()
            .any(|p| p.contains('\0') || !Path::new(p).is_absolute())
    {
        return Err(InvalidSource);
    }
    db.check_live()?;
    let rule_rows: Vec<(Option<String>, Cuts)> = rules
        .folders
        .into_iter()
        .map(|(path, cuts)| (frozen::local_uri(Path::new(&path)), cuts))
        .collect();
    let wanted: HashSet<&str> = rule_rows.iter().filter_map(|(u, _)| u.as_deref()).collect();
    let profile_id = db.profile_id();
    let mut indexed: HashMap<String, (Option<[u8; 32]>, bool)> = HashMap::new();
    if !wanted.is_empty() {
        let mut parent_cache: HashMap<&Path, Option<String>> = HashMap::new();
        let mut uri_buf = String::with_capacity(128);
        for entry in library.view().entries() {
            let Location::Local(file) = &entry.location else {
                continue;
            };
            let Some(parent) = file.path.parent() else {
                continue;
            };
            let matched_uri = parent_cache.entry(parent).or_insert_with(|| {
                (frozen::local_uri_into(parent, &mut uri_buf) && wanted.contains(uri_buf.as_str()))
                    .then(|| uri_buf.clone())
            });
            if let Some(uri) = matched_uri {
                let digest = folders::directory_id(profile_id, parent);
                if let Some((slot, available)) = indexed.get_mut(uri.as_str()) {
                    *available |= entry.available;
                    if *slot != Some(digest) {
                        *slot = None;
                    }
                } else {
                    indexed.insert(uri.clone(), (Some(digest), entry.available));
                }
            }
        }
    }
    drop(wanted);
    let mut stmt = prepare_lookup(db)?;
    let (mut plan, mut seen) = (Plan::metadata(bytes.len(), rule_rows.len()), HashSet::new());
    for (row, (uri, cuts)) in rule_rows.into_iter().enumerate() {
        let Some(uri) = uri else {
            plan.unmatched(row, UnmatchedReason::Unsupported);
            continue;
        };
        let Some((digest, available)) = indexed.get(&uri) else {
            plan.unmatched(row, UnmatchedReason::NotIndexed);
            continue;
        };
        let Some(digest) = digest.filter(|v| seen.insert(*v)) else {
            plan.unmatched(row, UnmatchedReason::Ambiguous);
            continue;
        };
        plan.summary.offline += usize::from(!available);
        let rule = FolderSkip {
            intro_seconds: cuts.intro_seconds,
            outro_seconds: cuts.outro_seconds,
        };
        if rule != FolderSkip::default() {
            let (k, v) = (folders::key(&digest), folders::encode(&digest, rule));
            plan.stage(&mut stmt, Collection::Progress, k, v)?;
        }
    }
    drop(stmt);
    db.check_live()?;
    Ok(plan)
}
