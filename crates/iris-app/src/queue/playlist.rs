//! Browsing owns a view, not a player. Only explicit selection installs a
//! snapshot in the player's existing queue. Each move requests a fresh grant.
use super::{Entry, Player, Queue, QueueState, QueueStep};
use crate::{LoadId, OpenRequest, Phase, file_intent};
pub use iris_core::playlist::{
    ListVersion, MAX_PLAYLIST_ROWS, PlaybackMode, Playlist, PlaylistCheckpoint, PlaylistError,
    PlaylistId, PlaylistRow, RowId, Selection, Track,
};
use iris_core::{
    library::{Library, Location, MediaKey, ProfileId},
    resource::ResourceId,
};
use std::{path::PathBuf, sync::Arc};

mod browser;
pub use browser::{SourceBrowser, SourceRow};
pub mod m3u;

#[derive(Clone)]
pub(super) enum Destination {
    Local(PathBuf),
    Registered { id: RowId, media: MediaKey },
}

impl Destination {
    pub(super) fn local(&self) -> Option<PathBuf> {
        if let Self::Local(path) = self {
            Some(path.clone())
        } else {
            None
        }
    }
    fn registered(&self) -> Option<(RowId, MediaKey)> {
        if let Self::Registered { id, media } = self {
            Some((*id, *media))
        } else {
            None
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Origin {
    Playlist(ListVersion),
    Source {
        profile: ProfileId,
        scope: u64,
        revision: u64,
    },
}

impl Origin {
    fn profile(self) -> ProfileId {
        match self {
            Self::Playlist(version) => version.profile,
            Self::Source { profile, .. } => profile,
        }
    }
}

/// The occurrence of a particular open intent. Do not clone or serialize a
/// request. A retry, even on the same occurrence, invalidates the previous one.
pub struct PlaylistRequest {
    token: Arc<u64>,
    media: MediaKey,
}

impl PlaylistRequest {
    pub(super) fn new(token: Arc<u64>, media: MediaKey) -> Self {
        Self { token, media }
    }

    pub fn media(&self) -> MediaKey {
        self.media
    }
}

/// The desktop must revalidate access before issuing the grant. A remote
/// object can use the file backend only after authorized local materialization.
pub enum PlaylistGrant {
    Local(PathBuf),
    Materialized { identity: ResourceId, path: PathBuf },
}

#[derive(Clone, Default)]
pub(super) struct Playback {
    origin: Option<Origin>,
    // The queue cursor remains on the source occurrence during these inserts.
    inserts: Vec<MediaKey>,
    current: Option<usize>,
    // Navigation can select a pending insert while a source occurrence
    // is still playing. Only an accepted grant changes the active load.
    inserted_load: Option<(LoadId, usize)>,
}

pub(super) enum InterludeStep {
    Play { media: MediaKey, index: usize },
    Anchor,
    Continue,
}

impl Playback {
    pub(super) fn interrupted(&self) -> bool {
        self.current.is_some()
    }

    pub(super) fn has_next(&self) -> bool {
        self.current.map_or(0, |i| i + 1) < self.inserts.len()
    }

    pub(super) fn clear_inserted_load(&mut self) {
        self.inserted_load = None;
    }

    pub(super) fn clear_interludes(&mut self) {
        self.inserts.clear();
        self.current = None;
        self.inserted_load = None;
    }

    pub(super) fn step(&mut self, step: QueueStep) -> InterludeStep {
        match step {
            QueueStep::Next if self.has_next() => {
                let index = self.current.map_or(0, |index| index + 1);
                self.current = Some(index);
                InterludeStep::Play {
                    media: self.inserts[index],
                    index,
                }
            }
            QueueStep::Previous if self.current == Some(0) => {
                self.current = None;
                InterludeStep::Anchor
            }
            QueueStep::Previous if self.interrupted() => {
                let index = self.current.unwrap() - 1;
                self.current = Some(index);
                InterludeStep::Play {
                    media: self.inserts[index],
                    index,
                }
            }
            _ => {
                self.current = None;
                self.inserts.clear();
                InterludeStep::Continue
            }
        }
    }
}

impl QueueState {
    fn registered_pos(entries: &[Entry], selected: RowId) -> Result<usize, PlaylistError> {
        entries
            .iter()
            .position(|e| {
                e.destination
                    .registered()
                    .is_some_and(|(id, _)| id == selected)
            })
            .ok_or(PlaylistError::Stale)
    }

    fn current_media(&self) -> Result<MediaKey, PlaylistError> {
        if let Some(index) = self.playback.current {
            self.playback
                .inserts
                .get(index)
                .copied()
                .ok_or(PlaylistError::Stale)
        } else {
            self.entries
                .get(self.cursor)
                .and_then(|entry| entry.destination.registered())
                .ok_or(PlaylistError::Stale)
                .map(|(_, media)| media)
        }
    }
}

impl Queue {
    fn install(
        &mut self,
        origin: Origin,
        rows: impl Iterator<Item = (RowId, MediaKey)>,
        selected: RowId,
        selected_hint: Option<usize>,
        restore: Option<PlaylistCheckpoint>,
    ) -> Result<PlaylistRequest, PlaylistError> {
        let next = if restore.is_none() && self.active.playback.origin == Some(origin) {
            let mut next = self.active.clone();
            let cursor = match selected_hint.and_then(|idx| next.find_row(idx)) {
                Some(c)
                    if next.entries[c]
                        .destination
                        .registered()
                        .is_some_and(|(id, _)| id == selected) =>
                {
                    c
                }
                _ => QueueState::registered_pos(&next.entries, selected)?,
            };
            next.select(cursor);
            next
        } else {
            let mut cursor = None;
            let entries: Vec<_> = rows
                .enumerate()
                .map(|(row, (id, media))| {
                    if id == selected {
                        cursor = Some(row);
                    }
                    Entry {
                        row,
                        destination: Destination::Registered { id, media },
                    }
                })
                .collect();
            let cursor = cursor.ok_or(PlaylistError::Stale)?;
            let mut next = QueueState {
                order: restore.map_or(PlaybackMode::Next, |state| state.order),
                looping: restore.is_some_and(|state| state.looping),
                entries,
                cursor,
                playback: Playback {
                    origin: Some(origin),
                    ..Default::default()
                },
                ..QueueState::default()
            };
            if next.order == PlaybackMode::Shuffle {
                next.start_shuffle();
            }
            next
        };
        let media = next.current_media()?;
        self.stage(next, media, None).ok_or(PlaylistError::Limit)
    }
}

impl Player {
    pub(super) fn playing_insert(&self) -> bool {
        self.queue
            .active
            .playback
            .inserted_load
            .is_some_and(|(id, _)| self.is_current(id))
    }

    /// Browser UI must not apply an ordered playlist's row number to an
    /// unrelated local gesture which happens to be visible.
    pub fn follows_batch(&self, batch: &crate::LocalBatch) -> bool {
        self.queue
            .visible()
            .gesture
            .ptr_eq(&Arc::downgrade(&batch.gesture))
            && !self.playing_insert()
    }

    pub fn play_playlist(
        &mut self,
        list: &Playlist,
        selected: Selection,
    ) -> Result<PlaylistRequest, PlaylistError> {
        self.select_playlist(list, selected, None)
    }

    pub fn resume_playlist(
        &mut self,
        list: &Playlist,
        checkpoint: PlaylistCheckpoint,
    ) -> Result<PlaylistRequest, PlaylistError> {
        checkpoint.validate(list)?;
        self.select_playlist(list, checkpoint.selected, Some(checkpoint))
    }

    fn select_playlist(
        &mut self,
        list: &Playlist,
        selected: Selection,
        checkpoint: Option<PlaylistCheckpoint>,
    ) -> Result<PlaylistRequest, PlaylistError> {
        if self.phase() == Phase::Closed {
            return Err(PlaylistError::Stale);
        }
        let stale_against = |origin: Option<Origin>| {
            matches!(
                origin,
                Some(Origin::Playlist(existing))
                    if existing.profile == selected.version.profile
                        && existing.id == selected.version.id
                        && existing.revision > selected.version.revision
            )
        };
        if stale_against(self.queue.active.playback.origin)
            || stale_against(self.queue.visible().playback.origin)
        {
            return Err(PlaylistError::Stale);
        }
        list.get(selected)?;
        self.queue.install(
            Origin::Playlist(list.version()),
            list.rows().iter().map(|r| (r.id, r.track.media)),
            selected.row,
            list.position_of(selected.row),
            checkpoint,
        )
    }

    /// Restore after explicit user choice only. An unconfirmed request or
    /// temporary interlude never replaces the last confirmed source anchor.
    pub fn playlist_checkpoint(&self) -> Option<PlaylistCheckpoint> {
        let state = self.queue.visible();
        let Origin::Playlist(version) = state.playback.origin? else {
            return None;
        };
        let confirmed = state.confirmed?;
        let entry = &state.entries[state.find_row(confirmed)?];
        let (row, _) = entry.destination.registered()?;
        Some(PlaylistCheckpoint {
            selected: Selection { version, row },
            order: state.order,
            looping: state.looping,
        })
    }

    /// Apply a successful named-list edit. Keep the playing occurrence and
    /// shuffle history, even when its display position has changed. Deleting
    /// that occurrence detaches the queue but does not stop the current media.
    /// Any in-flight navigation bound to the superseded revision is cancelled
    /// cleanly so stale resolutions cannot advance the updated queue.
    pub fn update_playlist(
        &mut self,
        previous: ListVersion,
        list: &Playlist,
    ) -> Result<(), PlaylistError> {
        let current = list.version();
        if previous.id != current.id
            || previous.profile != current.profile
            || current.revision <= previous.revision
        {
            return Err(PlaylistError::Stale);
        }
        let pending_matches = self.queue.live_pending().is_some_and(|pending| {
            pending.state.playback.origin == Some(Origin::Playlist(previous))
        });
        let active_matches = self.queue.active.playback.origin == Some(Origin::Playlist(previous));
        if !active_matches {
            if pending_matches {
                self.queue.pending = None;
            }
            return Err(PlaylistError::Stale);
        }
        let queue = &self.queue.active;
        let (anchor, media) = queue.entries[queue.cursor]
            .destination
            .registered()
            .ok_or(PlaylistError::Stale)?;
        let rows = list.rows();
        let Some(display) = list
            .position_of(anchor)
            .filter(|&r| rows[r].track.media == media)
        else {
            self.queue.active = QueueState::default();
            if pending_matches {
                self.queue.pending = None;
            }
            return Ok(());
        };
        let mut entries = Vec::with_capacity(rows.len());
        let (mut kept, mut confirmed) = (vec![false; rows.len()], None);
        for entry in &queue.entries {
            let (id, media) = entry.destination.registered().ok_or(PlaylistError::Stale)?;
            if let Some(row) = list.position_of(id) {
                if rows[row].track.media != media {
                    return Err(PlaylistError::Stale);
                }
                if Some(entry.row) == queue.confirmed {
                    confirmed = Some(row);
                }
                entries.push(Entry {
                    row,
                    destination: Destination::Registered { id, media },
                });
                kept[row] = true;
            }
        }
        for (row, item) in rows.iter().enumerate().filter(|&(r, _)| !kept[r]) {
            entries.push(Entry {
                row,
                destination: Destination::Registered {
                    id: item.id,
                    media: item.track.media,
                },
            });
        }
        let cursor = if queue.order != PlaybackMode::Shuffle {
            entries.sort_unstable_by_key(|entry| entry.row);
            display
        } else {
            entries
                .iter()
                .position(|i| i.row == display)
                .ok_or(PlaylistError::Stale)?
        };
        let queue = &mut self.queue.active;
        queue.cursor = cursor;
        queue.entries = entries;
        queue.confirmed = confirmed;
        queue.playback.origin = Some(Origin::Playlist(current));
        if pending_matches {
            self.queue.pending = None;
        }
        Ok(())
    }

    pub fn retry_playlist(&mut self) -> Result<PlaylistRequest, PlaylistError> {
        if let Some(pending) = self.queue.live_pending() {
            let state = (*pending.state).clone();
            let insert = pending.insert;
            let media = state.current_media()?;
            return self
                .queue
                .stage(state, media, insert)
                .ok_or(PlaylistError::Limit);
        }
        let state = self.queue.active.clone();
        let insert = state.playback.current;
        let media = state.current_media()?;
        self.queue
            .stage(state, media, insert)
            .ok_or(PlaylistError::Limit)
    }

    /// After the named document is retired, revoke its pending opens and
    /// stop automatic advancement without revoking the current media load.
    pub fn detach_playlist(&mut self, version: ListVersion) -> bool {
        let target = Some(Origin::Playlist(version));
        let mut detached = false;
        if self.queue.active.playback.origin == target {
            self.queue.active = QueueState::default();
            detached = true;
        }
        if self
            .queue
            .live_pending()
            .is_some_and(|pending| pending.state.playback.origin == target)
        {
            self.queue.pending = None;
            detached = true;
        }
        detached
    }

    pub fn waiting_playlist(&self) -> bool {
        self.phase() != Phase::Closed && self.queue.waiting()
    }

    pub fn awaiting_playlist(&self, request: &PlaylistRequest) -> bool {
        self.phase() != Phase::Closed
            && self
                .queue
                .live_pending()
                .is_some_and(|pending| pending.token.ptr_eq(&Arc::downgrade(&request.token)))
    }

    /// Cancel any in-flight playlist/source navigation without altering the
    /// committed active queue or its temporary inserts.
    pub fn cancel_playlist(&mut self) -> bool {
        let waiting = self.queue.waiting();
        self.queue.pending = None;
        waiting
    }

    /// Withdraw a failed or cancelled playlist/source/insert request.
    /// Restores the committed active queue and clears waiting state; for a
    /// temporary `play_next` insert, also withdraws that unpersisted occurrence.
    /// A superseded request (including after a list edit) returns `false`.
    pub fn reject_playlist(&mut self, request: &PlaylistRequest) -> bool {
        if !self.awaiting_playlist(request) {
            return false;
        }
        let pending = self.queue.pending.take().unwrap();
        if let Some(failed) = pending.insert {
            let accepted = self
                .queue
                .active
                .playback
                .inserted_load
                .filter(|(id, _)| self.is_current(*id));
            let playback = &mut self.queue.active.playback;
            playback.inserted_load = accepted;
            if accepted.is_none_or(|(_, at)| at != failed) && failed < playback.inserts.len() {
                playback.inserts.remove(failed);
                if let Some((_, at)) = &mut playback.inserted_load
                    && *at > failed
                {
                    *at -= 1;
                }
            }
            playback.current = playback.inserted_load.map(|(_, at)| at);
        }
        true
    }

    /// Re-check the current library after authorization. Old revisions,
    /// remapped locations and cross-account materializations cannot open.
    pub fn resolve_playlist(
        &mut self,
        request: &PlaylistRequest,
        library: &Library,
        grant: PlaylistGrant,
    ) -> Result<OpenRequest, PlaylistError> {
        if !self.awaiting_playlist(request) {
            return Err(PlaylistError::Stale);
        }
        let key = request.media();
        let item = library
            .get(key)
            .filter(|entry| entry.available)
            .ok_or(PlaylistError::Unavailable)?;
        let (path, materialized) = match (&item.location, grant) {
            (Location::Local(f), PlaylistGrant::Local(p)) if f.path == p => (p, false),
            (
                Location::Remote {
                    source,
                    account,
                    object,
                },
                PlaylistGrant::Materialized { identity: i, path },
            ) if (i.profile, i.account, i.source, i.object, i.revision)
                == (key.profile.0, *account, *source, *object, key.revision.0) =>
            {
                (path, true)
            }
            _ => return Err(PlaylistError::Stale),
        };
        let staged_source = materialized
            && path.file_name().and_then(|n| n.to_str()).is_some_and(|n| {
                (n.starts_with(".iris-") || n.starts_with(".source-playback"))
                    && n.ends_with(".part")
            });
        if !path.is_absolute() || (!staged_source && !file_intent(&path).can_play()) {
            return Err(PlaylistError::Unavailable);
        }
        let open = self
            .begin_ordered(path, *request.token)
            .ok_or(PlaylistError::Stale)?;
        let mut committed = *self.queue.pending.take().unwrap().state;
        committed.playback.inserted_load = committed.playback.current.map(|at| (open.id(), at));
        self.queue.active = committed;
        Ok(open)
    }

    /// Explicit "play next" is scoped to the observed load. It survives a
    /// change in browsing view, but never becomes part of the saved playlist.
    pub fn play_next(
        &mut self,
        load: LoadId,
        profile: ProfileId,
        tracks: &[MediaKey],
    ) -> Result<(), PlaylistError> {
        let activity = &self.queue.active.playback;
        if !self.is_current(load)
            || self.phase() == Phase::Opening
            || self.queue.active.target().is_none()
            || self.queue.waiting()
            || activity
                .origin
                .is_some_and(|origin| origin.profile() != profile)
            || activity
                .inserts
                .first()
                .is_some_and(|item| item.profile != profile)
        {
            return Err(PlaylistError::Stale);
        }
        if tracks.is_empty()
            || profile.0 == 0
            || tracks
                .iter()
                .any(|key| key.profile != profile || key.content.0 == 0)
        {
            return Err(PlaylistError::Invalid);
        }
        if tracks.len() > MAX_PLAYLIST_ROWS - activity.inserts.len() {
            return Err(PlaylistError::Limit);
        }
        let at = activity.current.map_or(0, |index| index + 1);
        self.queue
            .active
            .playback
            .inserts
            .splice(at..at, tracks.iter().copied());
        Ok(())
    }
}

#[cfg(test)]
mod tests;
