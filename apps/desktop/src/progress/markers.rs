//! Marker revisions are independent of the playback checkpoint. A late
//! writer cannot overwrite another window's additions or a different cut.
mod export;
pub(crate) use export::Format;

use super::{Tracking, profile_error, valid};
use crate::profile::ProfileClient;
use futures::future::LocalBoxFuture;
use iris_app::{
    Player,
    resume::{Markers, Target},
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

    pub(crate) fn add_marker(&self, player: &Player, target: Target, row: &Row) -> Option<Read> {
        if !self.current(player, target) || !self.markers_ready() {
            return None;
        }
        let key = target.marker_key(player)?;
        let mut items = row.decode(target, player)?;
        let expected = row.record.as_ref().map(|record| record.revision);
        let id = format!(
            "m-{}-{}",
            expected.unwrap_or_default(),
            player.state().position.as_millis()
        );
        if !target.add_marker(player, &row.digest, &mut items, id, String::new(), None) {
            return None;
        }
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
