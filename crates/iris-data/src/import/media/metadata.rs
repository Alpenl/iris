//! Explicit, locked snapshots of the frozen 0.0.67 stores. Resolve only
//! previously indexed paths. Never stat a location supplied by old data.
use super::{
    Collection, Database, ImportError::InvalidSource, LibraryIndex, Location, Plan, Report, Result,
    Status, Unmatched, UnmatchedReason, Write, frozen,
};
use crate::{
    annotations::{encode_marks, mark_key},
    library::folders,
};
use iris_base::{
    bounded_json,
    text::{hex_encode, is_control_or_bidi},
};
use iris_core::{
    annotations::PhotoMarks,
    history::{ColorLabel, FolderSkip, TimeMarker},
};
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

impl Marks {
    fn validated(self) -> Result<(PhotoMarks, Vec<TimeMarker>)> {
        let marks =
            PhotoMarks::new(self.rating, color(self.color)?, self.rejected).ok_or(InvalidSource)?;
        if self.markers.len() > TimeMarker::LIMIT {
            return Err(InvalidSource);
        }
        let mut items = Vec::with_capacity(self.markers.len());
        for (id, point) in self.markers {
            let ms = point
                .position_ms
                .parse::<u64>()
                .map_err(|_| InvalidSource)?;
            let item = TimeMarker {
                id,
                position_ms: ms,
                label: point.label,
                color: color(point.color)?,
            };
            if point.id != item.id
                || point.position_ms != ms.to_string()
                || !item.valid_fields()
                || item.label.chars().any(|c| {
                    (is_control_or_bidi(c) && !matches!(c, '\t' | '\n'))
                        || matches!(c, '\u{2028}' | '\u{2029}')
                })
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
        Self {
            summary: Report {
                status: Status::AlreadyMatches,
                source_bytes: size as u64,
                items,
                unmatched: vec![],
                offline: 0,
                duplicates: 0,
            },
            writes: vec![],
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
        db: &Database<'_>,
        collection: Collection,
        key: String,
        value: Vec<u8>,
    ) -> Result<()> {
        if let Some(current) = db.get(collection, &key)? {
            if current.value != value {
                self.summary.status = Status::Conflict;
            }
        } else {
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
        Ok(())
    }
}

pub(super) fn annotations(db: &Database<'_>, library: &LibraryIndex, bytes: &[u8]) -> Result<Plan> {
    let records: BTreeMap<String, Marks> =
        bounded_json::decode_exact(bytes, ANNOTATION_BYTES).map_err(|_| InvalidSource)?;
    if records.len() > 4096 || records.values().map(|v| v.markers.len()).sum::<usize>() > 10_000 {
        return Err(InvalidSource);
    }
    let mut indexed = HashMap::new();
    for entry in library.view().entries() {
        if let Location::Local(file) = &entry.location
            && let Some(uri) = frozen::local_uri(&file.path)
            && records.contains_key(&uri)
        {
            indexed
                .entry(uri)
                .and_modify(|v| *v = None)
                .or_insert(Some((entry, file.digest)));
        }
    }
    let mut plan = Plan::metadata(bytes.len(), records.len());
    for (row, (uri, marks)) in records.into_iter().enumerate() {
        if uri.is_empty() || uri.len() > 8192 || uri.chars().any(is_control_or_bidi) {
            return Err(InvalidSource);
        }
        let (marks, points) = marks.validated()?;
        let Some(Some((entry, digest))) = indexed.get(&uri) else {
            plan.unmatched(
                row,
                if indexed.contains_key(&uri) {
                    UnmatchedReason::Ambiguous
                } else {
                    frozen::absent(&uri)
                },
            );
            continue;
        };
        plan.summary.offline += usize::from(!entry.available);
        if marks != PhotoMarks::default() && db.photo_marks(entry.key)?.value() != marks {
            plan.stage(
                db,
                Collection::PhotoMarks,
                mark_key(entry.key),
                encode_marks(marks, [0; 3])?,
            )?;
        }
        if !points.is_empty() {
            let value = TimeMarker::encode(&hex_encode(digest), &points).ok_or(InvalidSource)?;
            plan.stage(
                db,
                Collection::TimeMarkers,
                TimeMarker::key(entry.key),
                value,
            )?;
        }
    }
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
    if rules.version != 1 || rules.folders.len() > 65_536 {
        return Err(InvalidSource);
    }
    let mut indexed = HashMap::new();
    for entry in library.view().entries() {
        if let Location::Local(file) = &entry.location
            && let Some(parent) = file.path.parent()
            && let Some(uri) = frozen::local_uri(parent)
        {
            let digest = folders::directory_id(db.profile_id(), parent);
            let (slot, available) = indexed.entry(uri).or_insert((Some(digest), false));
            *available |= entry.available;
            if *slot != Some(digest) {
                *slot = None;
            }
        }
    }
    let mut plan = Plan::metadata(bytes.len(), rules.folders.len());
    let mut seen = HashSet::new();
    for (row, (path, cuts)) in rules.folders.into_iter().enumerate() {
        if path.contains('\0') || !Path::new(&path).is_absolute() {
            return Err(InvalidSource);
        }
        let Some(uri) = frozen::local_uri(Path::new(&path)) else {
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
            plan.stage(
                db,
                Collection::Progress,
                folders::key(&digest),
                folders::encode(&digest, rule),
            )?;
        }
    }
    Ok(plan)
}
