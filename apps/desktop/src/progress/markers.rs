//! Marker revisions are independent of the playback checkpoint. A late
//! writer cannot overwrite another window's additions or a different cut.
mod export;
pub(crate) use export::{Format, RenderError};

use super::{Tracking, profile_error, valid};
use crate::profile::ProfileClient;
use futures::future::LocalBoxFuture;
use iris_app::{
    Player,
    resume::{Markers, Target, TimeMarker},
};
use iris_data::{
    db::{Change, Collection, Database, DbError, Record},
    library::{IndexError, LibraryIndex},
};
use std::{sync::atomic::AtomicBool, time::Duration};

pub(crate) type Read = LocalBoxFuture<'static, Result<Row, DbError>>;

/// Explicit marks share the profile writer. The optional tracking reference
/// only fences in-flight transport commands and the resume session lifetime.
pub(crate) struct Access<'a> {
    pub client: &'a ProfileClient,
    pub tracking: Option<&'a Tracking>,
}

pub(crate) struct Row {
    target: Target,
    duration: Duration,
    digest: String,
    record: Option<Record>,
}

/// A failed conditional append retains the time at the original click.
/// The retry is a new append against a freshly displayed row, never a replay
/// of the previously encoded collection or a read of the moving playhead.
#[derive(Clone)]
pub(crate) struct Draft {
    target: Target,
    duration: Duration,
    digest: String,
    position_ms: u64,
}

impl Draft {
    fn capture(player: &Player, target: Target, row: &Row) -> Option<Self> {
        let state = player.state();
        target.marker_key(player)?;
        if target != row.target
            || state.duration != Some(row.duration)
            || state.position > row.duration
        {
            return None;
        }
        Some(Self {
            target,
            duration: row.duration,
            digest: row.digest.clone(),
            position_ms: u64::try_from(state.position.as_millis()).ok()?,
        })
    }

    pub(crate) fn position(&self) -> Duration {
        Duration::from_millis(self.position_ms)
    }

    fn id(&self, row: &Row) -> String {
        let revision = row.record.as_ref().map_or(0, |r| r.revision);
        format!("m-{revision}-{}", self.position_ms)
    }

    fn matches(&self, row: &Row) -> bool {
        self.target == row.target && self.duration == row.duration && self.digest == row.digest
    }
}

impl Row {
    pub(crate) fn decode(&self, target: Target, player: &Player) -> Option<Markers> {
        if self.target != target || player.state().duration != Some(self.duration) {
            return None;
        }
        let value = self.record.as_ref().map(|record| record.value.as_slice());
        target.markers(player, &self.digest, value)
    }
}

fn digest(
    db: &Database<'_>,
    target: Target,
    active: Option<&AtomicBool>,
) -> Result<String, DbError> {
    if !valid(db, target, active) {
        return Err(DbError::Stale);
    }
    let entry = LibraryIndex::entry(db, target.media).map_err(|error| match error {
        IndexError::Database(e) => e,
        IndexError::Library(_) => DbError::Stale,
        IndexError::File(_) => DbError::Storage,
    })?;
    target.marker_digest(&entry).ok_or(DbError::Stale)
}

impl Access<'_> {
    pub(crate) fn markers_ready(&self) -> bool {
        self.tracking
            .is_none_or(|tracking| tracking.pending.is_empty())
    }

    fn current(&self, player: &Player, target: Target) -> bool {
        self.client.session_id() == target.session
            && self.client.profile_id() == target.media.profile.0
            && self
                .tracking
                .is_none_or(|tracking| tracking.current(player, target))
    }

    pub(crate) fn load_markers(&self, player: &Player, target: Target) -> Option<Read> {
        if !self.current(player, target) {
            return None;
        }
        let duration = player.state().duration?;
        let key = target.marker_key(player)?;
        let active = self.tracking.map(|tracking| tracking.row.active.clone());
        let pending = self.client.submit(move |db| {
            let digest = digest(db, target, active.as_deref())?;
            let record = db.get(Collection::TimeMarkers, &key)?;
            Ok(Row {
                target,
                duration,
                digest,
                record,
            })
        });
        Some(Box::pin(async move {
            pending
                .map_err(profile_error)?
                .recv()
                .await
                .map_err(profile_error)?
        }))
    }

    pub(crate) fn add_marker(
        &self,
        player: &Player,
        target: Target,
        row: &Row,
    ) -> Option<(Draft, Read)> {
        let draft = Draft::capture(player, target, row)?;
        let mut items = row.decode(target, player)?;
        if !target.add_marker(
            player,
            &row.digest,
            &mut items,
            draft.id(row),
            String::new(),
            None,
        ) {
            return None;
        }
        let save = self.commit_markers(player, target, row, items)?;
        Some((draft, save))
    }

    pub(crate) fn retry_marker(
        &self,
        player: &Player,
        target: Target,
        row: &Row,
        draft: &Draft,
    ) -> Option<Read> {
        if !draft.matches(row) {
            return None;
        }
        let mut items = row.decode(target, player)?;
        if !items.insert(TimeMarker {
            id: draft.id(row),
            position_ms: draft.position_ms,
            label: String::new(),
            color: None,
        }) {
            return None;
        }
        self.commit_markers(player, target, row, items)
    }

    fn commit_markers(
        &self,
        player: &Player,
        target: Target,
        row: &Row,
        items: Markers,
    ) -> Option<Read> {
        if !self.current(player, target) || !self.markers_ready() {
            return None;
        }
        let key = target.marker_key(player)?;
        let expected = row.record.as_ref().map(|record| record.revision);
        let value = target.encode_markers(player, &row.digest, &items)?;
        let active = self.tracking.map(|tracking| tracking.row.active.clone());
        let duration = row.duration;
        let original = row.digest.clone();
        let pending = self.client.submit(move |db| {
            if digest(db, target, active.as_deref())? != original
                || !valid(db, target, active.as_deref())
            {
                return Err(DbError::Stale);
            }
            let revision = db.commit(
                target.session,
                &[Change {
                    collection: Collection::TimeMarkers,
                    key: &key,
                    expected,
                    value: &value,
                }],
            )?;
            Ok(Row {
                target,
                duration,
                digest: original,
                record: Some(Record { revision, value }),
            })
        });
        Some(Box::pin(async move {
            pending
                .map_err(profile_error)?
                .recv()
                .await
                .map_err(profile_error)?
        }))
    }
}

#[cfg(test)]
mod tests;
