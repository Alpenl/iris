use super::{MediaKey, Origin, Player, PlaylistError, PlaylistRequest, ProfileId, RowId};
use crate::{OpenRequest, Phase, file_intent};
use std::path::PathBuf;

/// Snapshot of the visible source, independent of the player's active queue.
pub struct SourceBrowser {
    scope: u64,
    revision: u64,
    profile: ProfileId,
    rows: Vec<(RowId, MediaKey)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SourceRow {
    scope: u64,
    revision: u64,
    index: usize,
    id: RowId,
    media: MediaKey,
}

impl SourceRow {
    pub fn id(self) -> RowId {
        self.id
    }
    pub fn media(self) -> MediaKey {
        self.media
    }
}

impl SourceBrowser {
    pub fn new(
        profile: ProfileId,
        rows: impl IntoIterator<Item = MediaKey>,
    ) -> Result<Self, PlaylistError> {
        static NEXT: iris_base::rt::CheckedIdCounter = iris_base::rt::CheckedIdCounter::new(1);
        if profile.0 == 0 {
            return Err(PlaylistError::Invalid);
        }
        let rows = rows
            .into_iter()
            .enumerate()
            .map(|(index, media)| {
                if media.profile != profile || media.content.0 == 0 {
                    return Err(PlaylistError::Invalid);
                }
                Ok((RowId(index as u64 + 1), media))
            })
            .collect::<Result<_, _>>()?;
        let scope = NEXT.next().ok_or(PlaylistError::Limit)?;
        Ok(Self {
            scope,
            revision: 1,
            profile,
            rows,
        })
    }

    fn origin(&self) -> Origin {
        Origin::Source {
            profile: self.profile,
            scope: self.scope,
            revision: self.revision,
        }
    }

    pub fn profile(&self) -> ProfileId {
        self.profile
    }
    pub fn scope(&self) -> u64 {
        self.scope
    }
    pub fn revision(&self) -> u64 {
        self.revision
    }
    pub fn len(&self) -> usize {
        self.rows.len()
    }
    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    pub fn row(&self, index: usize) -> Option<SourceRow> {
        let &(id, media) = self.rows.get(index)?;
        Some(SourceRow {
            scope: self.scope,
            revision: self.revision,
            index,
            id,
            media,
        })
    }

    /// A sort must describe a permutation of the full view. A new source,
    /// filter or account gets a new browser and cannot reuse old callbacks.
    pub fn reorder(&mut self, order: &[RowId]) -> Result<(), PlaylistError> {
        if order.len() != self.len() {
            return Err(PlaylistError::Invalid);
        }
        // SourceBrowser assigns dense RowIds 1..=len; index directly in O(1) without hashing.
        let mut slots = vec![None; self.rows.len()];
        for &(id, media) in &self.rows {
            slots[id.0 as usize - 1] = Some(media);
        }
        let mut next = Vec::with_capacity(order.len());
        for &id in order {
            let slot =
                id.0.checked_sub(1)
                    .and_then(|idx| usize::try_from(idx).ok())
                    .and_then(|idx| slots.get_mut(idx))
                    .ok_or(PlaylistError::Stale)?;
            let media = slot.take().ok_or(PlaylistError::Stale)?;
            next.push((id, media));
        }
        if self.rows != next {
            self.revision = self.revision.checked_add(1).ok_or(PlaylistError::Limit)?;
            self.rows = next;
        }
        Ok(())
    }
}

impl Player {
    /// The source cursor remains parked during an insert. It is neither
    /// the displayed target nor a grant for the temporary occurrence.
    pub fn source_target(&self, browser: &SourceBrowser) -> Option<usize> {
        let queue = self.queue.visible();
        if queue.playback.interrupted() || queue.playback.origin != Some(browser.origin()) {
            return None;
        }
        let entry = queue.entries.get(queue.cursor)?;
        let row = browser.row(entry.row)?;
        (entry.destination.registered()? == (row.id(), row.media())).then_some(entry.row)
    }

    pub fn play_source(
        &mut self,
        browser: &SourceBrowser,
        selected: &SourceRow,
    ) -> Result<PlaylistRequest, PlaylistError> {
        if self.phase() == Phase::Closed || browser.row(selected.index).as_ref() != Some(selected) {
            return Err(PlaylistError::Stale);
        }
        self.queue.install(
            browser.origin(),
            browser.rows.iter().copied(),
            selected.id,
            Some(selected.index),
            None,
        )
    }

    pub fn recover_source(
        &mut self,
        browser: &SourceBrowser,
        row: usize,
        path: PathBuf,
    ) -> Option<OpenRequest> {
        (self.phase() == Phase::Failed
            && !self.queue.waiting()
            && self.source_target(browser) == Some(row)
            && self.queue_row() == Some(row)
            && path.is_absolute()
            && file_intent(&path).can_play())
        .then(|| self.begin(path))
        .flatten()
    }
}
