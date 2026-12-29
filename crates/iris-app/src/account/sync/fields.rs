//! Three-way comparison on already validated and locally paired documents.
//! Neither a path nor an index is accepted as a document/occurrence identity.
use super::{Decision, Id, PreviewError, Row, Value};
use crate::resume::TimeMarker;
use iris_core::playlist::{Playlist, PlaylistRow, RowId, Track};
use std::collections::HashMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Field {
    Position,
    Label,
    Color,
    ListName,
    Order,
    Occurrence(RowId),
    Media(RowId),
    Title(RowId),
}

#[derive(Clone, Copy)]
pub enum Side {
    Local,
    Remote,
}

/// A partial choice never yields a publishable document.
pub struct Comparison<T> {
    pub unresolved: Vec<Field>,
    pub merged: Option<T>,
}

struct Choices<F> {
    choose: F,
    unresolved: Vec<Field>,
}

impl<F: FnMut(Field) -> Option<Side>> Choices<F> {
    fn conflict<T: Clone>(&mut self, field: Field, left: &T, right: &T) -> T {
        match (self.choose)(field) {
            Some(Side::Local) => left.clone(),
            Some(Side::Remote) => right.clone(),
            None => {
                self.unresolved.push(field);
                left.clone()
            }
        }
    }

    fn field<T: Clone + Eq>(&mut self, field: Field, base: &T, left: &T, right: &T) -> T {
        if left == right || right == base {
            left.clone()
        } else if left == base {
            right.clone()
        } else {
            self.conflict(field, left, right)
        }
    }

    fn finish<T>(self, item: T) -> Comparison<T> {
        Comparison {
            merged: self.unresolved.is_empty().then_some(item),
            unresolved: self.unresolved,
        }
    }
}

impl Row {
    fn revisions(&self, base: Id) -> Result<(Value, Value), PreviewError> {
        let invalid = PreviewError::InconsistentRecord;
        let left = self.local.ok_or(invalid)?;
        let right = self.remote.ok_or(invalid)?;
        if self.decision != Decision::Conflict || left.base != Some(base) {
            return Err(PreviewError::Stale);
        }
        Ok((
            left.record.value.ok_or(invalid)?,
            right.record.value.ok_or(invalid)?,
        ))
    }

    /// Load validated markers from the local registry for this media cut.
    pub fn bookmark_fields<'a>(
        &self,
        (revision, base): (Id, &TimeMarker),
        mut load: impl FnMut(Id) -> Option<&'a TimeMarker>,
        choose: impl FnMut(Field) -> Option<Side>,
    ) -> Result<Comparison<TimeMarker>, PreviewError> {
        let invalid = PreviewError::InconsistentRecord;
        let (Value::Bookmark(a), Value::Bookmark(b)) = self.revisions(revision)? else {
            return Err(invalid);
        };
        let left = load(a).ok_or(invalid)?;
        let right = load(b).ok_or(invalid)?;
        if base.id.is_empty() || base.id != left.id || base.id != right.id {
            return Err(invalid);
        }
        let mut choices = Choices {
            choose,
            unresolved: Vec::new(),
        };
        let merged = TimeMarker {
            id: base.id.clone(),
            position_ms: choices.field(
                Field::Position,
                &base.position_ms,
                &left.position_ms,
                &right.position_ms,
            ),
            label: choices.field(Field::Label, &base.label, &left.label, &right.label),
            color: choices.field(Field::Color, &base.color, &left.color, &right.color),
        };
        Ok(choices.finish(merged))
    }

    /// Stable occurrence IDs must be paired before this comparison. Keep
    /// both complete copies on concurrent reorder or deletion versus edit.
    pub fn playlist_fields<'a>(
        &self,
        (revision, base): (Id, &Playlist),
        mut load: impl FnMut(Id) -> Option<&'a Playlist>,
        choose: impl FnMut(Field) -> Option<Side>,
    ) -> Result<Comparison<Playlist>, PreviewError> {
        let invalid = PreviewError::InconsistentRecord;
        let (Value::NamedList(a), Value::NamedList(b)) = self.revisions(revision)? else {
            return Err(invalid);
        };
        let left = load(a).ok_or(invalid)?;
        let right = load(b).ok_or(invalid)?;
        let mut version = left.version();
        if version.profile.0 != self.profile.get()
            || [base, right]
                .iter()
                .any(|p| p.version().profile != version.profile || p.version().id != version.id)
        {
            return Err(invalid);
        }
        let mut choices = Choices {
            choose,
            unresolved: Vec::new(),
        };
        let name = choices.field(Field::ListName, &base.name(), &left.name(), &right.name());
        let rows = choices.rows(base, left, right)?;
        version.revision = version.revision.checked_add(1).ok_or(invalid)?;
        let last = base.last_row().max(left.last_row()).max(right.last_row());
        let merged =
            Playlist::restore(version, name.to_owned(), last, rows).map_err(|_| invalid)?;
        Ok(choices.finish(merged))
    }
}

fn tracks(list: &Playlist) -> HashMap<RowId, &Track> {
    list.rows().iter().map(|row| (row.id, &row.track)).collect()
}

impl<F: FnMut(Field) -> Option<Side>> Choices<F> {
    fn rows(
        &mut self,
        base: &Playlist,
        left: &Playlist,
        right: &Playlist,
    ) -> Result<Vec<PlaylistRow>, PreviewError> {
        let order = |list: &Playlist| list.rows().iter().map(|r| r.id).collect::<Vec<_>>();
        let [original, ours, theirs] = [base, left, right].map(order);
        let [base, left, right] = [base, left, right].map(tracks);
        let deletion_conflict =
            base.iter()
                .any(|(id, track)| match (left.get(id), right.get(id)) {
                    (Some(edit), None) | (None, Some(edit)) => edit != track,
                    _ => false,
                });
        let ordered = if deletion_conflict {
            self.conflict(Field::Order, &ours, &theirs)
        } else {
            self.field(Field::Order, &original, &ours, &theirs)
        };
        let mut rows = Vec::with_capacity(ordered.len());
        for id in ordered {
            let track = match (
                base.get(&id).copied(),
                left.get(&id).copied(),
                right.get(&id).copied(),
            ) {
                (Some(b), Some(l), Some(r)) => Track {
                    media: self.field(Field::Media(id), &b.media, &l.media, &r.media),
                    title: self.field(Field::Title(id), &b.title, &l.title, &r.title),
                },
                (None, Some(l), Some(r)) if l != r => self.conflict(Field::Occurrence(id), l, r),
                (_, Some(item), _) | (_, _, Some(item)) => item.clone(),
                _ => return Err(PreviewError::InconsistentRecord),
            };
            rows.push(PlaylistRow { id, track });
        }
        Ok(rows)
    }
}
