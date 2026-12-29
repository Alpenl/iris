//! An ordered, profile-local document. Edits address occurrences, not media
//! identities or visible indices. Paths and access grants belong to the library.
use crate::library::{MediaKey, ProfileId};
use std::collections::HashSet;

pub const MAX_PLAYLIST_ROWS: usize = 10_000;
pub const MAX_LABEL_BYTES: usize = 256;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum PlaybackMode {
    #[default]
    Pause,
    Next,
    RepeatAll,
    Loop,
    Shuffle,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PlaylistId(pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct RowId(pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ListVersion {
    pub profile: ProfileId,
    pub id: PlaylistId,
    pub revision: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Selection {
    pub version: ListVersion,
    pub row: RowId,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PlaylistCheckpoint {
    pub selected: Selection,
    /// Base order to recover after switching off single-item looping.
    pub order: PlaybackMode,
    pub looping: bool,
}

impl PlaylistCheckpoint {
    pub fn validate(self, list: &Playlist) -> Result<(), PlaylistError> {
        if self.order == PlaybackMode::Loop {
            return Err(PlaylistError::Invalid);
        }
        list.get(self.selected).map(|_| ())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlaylistError {
    Invalid,
    Limit,
    Stale,
    Unavailable,
    HlsManifest,
}

#[derive(Clone, PartialEq, Eq)]
pub struct Track {
    pub media: MediaKey,
    /// Optional imported or user-supplied label. Never a locator.
    pub title: Option<String>,
}

impl From<MediaKey> for Track {
    fn from(media: MediaKey) -> Self {
        Self { media, title: None }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct PlaylistRow {
    pub id: RowId,
    pub track: Track,
}

#[derive(Clone, PartialEq, Eq)]
pub struct Playlist {
    version: ListVersion,
    name: String,
    // A high-water mark survives deletion of the last row and whole-list clears.
    last_row: u64,
    rows: Vec<PlaylistRow>,
}

/// Structural constraints shared by the in-memory document and M3U.
/// Text entering or leaving an adapter must also pass iris-base text policy.
pub fn valid_label(text: &str) -> bool {
    !text.trim().is_empty()
        && text.len() <= MAX_LABEL_BYTES
        && !text.contains("://")
        && !text.contains(['\u{2028}', '\u{2029}'])
        && !text.chars().any(char::is_control)
}

fn valid_track(profile: ProfileId, item: &Track) -> bool {
    item.media.profile == profile
        && item.media.content.0 != 0
        && item.title.as_deref().is_none_or(valid_label)
}

impl Playlist {
    pub fn new(profile: ProfileId, id: PlaylistId, name: String) -> Result<Self, PlaylistError> {
        Self::restore(
            ListVersion {
                profile,
                id,
                revision: 1,
            },
            name,
            0,
            Vec::new(),
        )
    }

    pub fn restore(
        version: ListVersion,
        name: String,
        last_row: u64,
        rows: Vec<PlaylistRow>,
    ) -> Result<Self, PlaylistError> {
        if rows.len() > MAX_PLAYLIST_ROWS {
            return Err(PlaylistError::Limit);
        }
        let mut identities = HashSet::with_capacity(rows.len());
        if version.id.0 == 0
            || version.profile.0 == 0
            || version.revision == 0
            || !valid_label(&name)
            || rows.iter().any(|row| {
                row.id.0 == 0
                    || row.id.0 > last_row
                    || !identities.insert(row.id)
                    || !valid_track(version.profile, &row.track)
            })
        {
            return Err(PlaylistError::Invalid);
        }
        Ok(Self {
            version,
            name,
            last_row,
            rows,
        })
    }

    pub fn version(&self) -> ListVersion {
        self.version
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn rows(&self) -> &[PlaylistRow] {
        &self.rows
    }

    pub fn last_row(&self) -> u64 {
        self.last_row
    }

    /// Capture while rendering. A callback must carry this value, never a
    /// numeric row to be looked up against a later snapshot.
    pub fn select(&self, index: usize) -> Option<Selection> {
        Some(Selection {
            version: self.version,
            row: self.rows.get(index)?.id,
        })
    }

    pub fn get(&self, selected: Selection) -> Result<&Track, PlaylistError> {
        let position = self.position(selected)?;
        Ok(&self.rows[position].track)
    }

    fn check(&self, expected: ListVersion) -> Result<(), PlaylistError> {
        if self.version != expected {
            return Err(PlaylistError::Stale);
        }
        Ok(())
    }

    fn position(&self, selected: Selection) -> Result<usize, PlaylistError> {
        self.check(selected.version)?;
        self.rows
            .iter()
            .position(|row| row.id == selected.row)
            .ok_or(PlaylistError::Stale)
    }

    fn insertion(&self, before: Option<RowId>) -> Result<usize, PlaylistError> {
        match before {
            Some(row) => self.position(Selection {
                version: self.version,
                row,
            }),
            None => Ok(self.rows.len()),
        }
    }

    fn bump(&mut self) -> Result<(), PlaylistError> {
        self.version.revision = self
            .version
            .revision
            .checked_add(1)
            .ok_or(PlaylistError::Limit)?;
        Ok(())
    }

    pub fn rename(&mut self, expected: ListVersion, name: String) -> Result<(), PlaylistError> {
        self.check(expected)?;
        if !valid_label(&name) {
            return Err(PlaylistError::Invalid);
        }
        if self.name != name {
            self.bump()?;
            self.name = name;
        }
        Ok(())
    }

    /// One drop, one revision. Reject the entire drop if any item is invalid.
    pub fn insert_before(
        &mut self,
        expected: ListVersion,
        before: Option<RowId>,
        tracks: Vec<Track>,
    ) -> Result<(), PlaylistError> {
        self.check(expected)?;
        let position = self.insertion(before)?;
        if tracks.is_empty() {
            return Ok(());
        }
        if tracks.len() > MAX_PLAYLIST_ROWS - self.rows.len() {
            return Err(PlaylistError::Limit);
        }
        if !tracks
            .iter()
            .all(|track| valid_track(self.version.profile, track))
        {
            return Err(PlaylistError::Invalid);
        }
        let previous = self.last_row;
        let last = previous
            .checked_add(tracks.len() as u64)
            .ok_or(PlaylistError::Limit)?;
        self.bump()?;
        self.rows.splice(
            position..position,
            tracks
                .into_iter()
                .enumerate()
                .map(|(offset, track)| PlaylistRow {
                    id: RowId(previous + offset as u64 + 1),
                    track,
                }),
        );
        self.last_row = last;
        Ok(())
    }

    pub fn move_before(
        &mut self,
        selected: Selection,
        before: Option<RowId>,
    ) -> Result<(), PlaylistError> {
        let source = self.position(selected)?;
        let target = self.insertion(before)?;
        // Target is an anchor in the pre-edit list. Remove the source first.
        let target = if source < target { target - 1 } else { target };
        if source != target {
            self.bump()?;
            let row = self.rows.remove(source);
            self.rows.insert(target, row);
        }
        Ok(())
    }

    pub fn remove(&mut self, selected: Selection) -> Result<(), PlaylistError> {
        let index = self.position(selected)?;
        self.bump()?;
        self.rows.remove(index);
        Ok(())
    }

    pub fn clear(&mut self, expected: ListVersion) -> Result<(), PlaylistError> {
        self.check(expected)?;
        if !self.rows.is_empty() {
            self.bump()?;
            self.rows.clear();
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "playlist/tests.rs"]
mod tests;
