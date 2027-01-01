//! An ordered, profile-local document. Edits address occurrences, not media
//! identities or visible indices. Paths and access grants belong to the library.
use crate::library::{MediaKey, ProfileId};
use std::sync::OnceLock;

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

const MAX_DENSE_ROW_ID: u64 = 65_535;
const ABSENT_POS: u16 = u16::MAX;

#[derive(Clone)]
enum RowIndex {
    Dense(Vec<u16>),
    Sparse(Vec<(RowId, u16)>),
}

impl RowIndex {
    fn build(last_row: u64, rows: &[PlaylistRow]) -> Result<Self, PlaylistError> {
        if last_row <= MAX_DENSE_ROW_ID {
            let mut table = vec![ABSENT_POS; last_row as usize + 1];
            for (i, r) in rows.iter().enumerate() {
                let slot = &mut table[r.id.0 as usize];
                if *slot != ABSENT_POS {
                    return Err(PlaylistError::Invalid);
                }
                *slot = i as u16;
            }
            Ok(Self::Dense(table))
        } else {
            let mut pairs: Vec<_> = rows
                .iter()
                .enumerate()
                .map(|(i, r)| (r.id, i as u16))
                .collect();
            pairs.sort_unstable_by_key(|&(id, _)| id.0);
            if pairs.windows(2).any(|w| w[0].0 == w[1].0) {
                return Err(PlaylistError::Invalid);
            }
            Ok(Self::Sparse(pairs))
        }
    }

    #[inline]
    fn get(&self, row: RowId) -> Option<usize> {
        match self {
            Self::Dense(t) => t
                .get(usize::try_from(row.0).ok()?)
                .copied()
                .filter(|&p| p != ABSENT_POS)
                .map(usize::from),
            Self::Sparse(p) => p
                .binary_search_by_key(&row.0, |&(id, _)| id.0)
                .ok()
                .map(|i| usize::from(p[i].1)),
        }
    }
}

#[derive(Clone)]
pub struct Playlist {
    version: ListVersion,
    name: String,
    // A high-water mark survives deletion of the last row and whole-list clears.
    last_row: u64,
    rows: Vec<PlaylistRow>,
    index: OnceLock<RowIndex>,
}

impl PartialEq for Playlist {
    fn eq(&self, other: &Self) -> bool {
        self.version == other.version
            && self.last_row == other.last_row
            && self.name == other.name
            && self.rows == other.rows
    }
}

impl Eq for Playlist {}

/// Structural constraints shared by the in-memory document and M3U.
/// Text entering or leaving an adapter must also pass iris-base text policy.
pub fn valid_label(text: &str) -> bool {
    !text.trim().is_empty()
        && text.len() <= MAX_LABEL_BYTES
        && !text.contains("://")
        && !text
            .chars()
            .any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'))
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
        if version.id.0 == 0
            || version.profile.0 == 0
            || version.revision == 0
            || !valid_label(&name)
            || rows.iter().any(|r| {
                r.id.0 == 0 || r.id.0 > last_row || !valid_track(version.profile, &r.track)
            })
        {
            return Err(PlaylistError::Invalid);
        }
        let index = OnceLock::from(RowIndex::build(last_row, &rows)?);
        Ok(Self {
            version,
            name,
            last_row,
            rows,
            index,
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

    #[inline]
    fn quick_probe(&self, row: RowId) -> Option<usize> {
        let len = self.rows.len();
        if len == 0 {
            return None;
        }
        row.0
            .checked_sub(1)
            .and_then(|i| usize::try_from(i).ok())
            .filter(|&i| self.rows.get(i).is_some_and(|r| r.id == row))
            .or_else(|| (self.rows[0].id == row).then_some(0))
            .or_else(|| (self.rows[len - 1].id == row).then_some(len - 1))
    }

    /// O(1) dense lookup for `row` (lazily built after reorders so edit bursts stay allocation-free).
    #[inline]
    pub fn position_of(&self, row: RowId) -> Option<usize> {
        if let Some(idx) = self.index.get() {
            return idx.get(row);
        }
        self.quick_probe(row).or_else(|| {
            self.index
                .get_or_init(|| RowIndex::build(self.last_row, &self.rows).expect("valid rows"))
                .get(row)
        })
    }

    /// Capture while rendering. A callback must carry this value, never a
    /// numeric row to be looked up against a later snapshot.
    pub fn select(&self, index: usize) -> Option<Selection> {
        Some(Selection {
            version: self.version,
            row: self.rows.get(index)?.id,
        })
    }

    #[inline]
    pub fn get(&self, selected: Selection) -> Result<&Track, PlaylistError> {
        Ok(&self.rows[self.position(selected)?].track)
    }

    #[inline]
    fn check(&self, expected: ListVersion) -> Result<(), PlaylistError> {
        (self.version == expected)
            .then_some(())
            .ok_or(PlaylistError::Stale)
    }

    #[inline]
    fn position(&self, selected: Selection) -> Result<usize, PlaylistError> {
        self.check(selected.version)?;
        self.position_of(selected.row).ok_or(PlaylistError::Stale)
    }

    fn edit_insertion(&self, before: Option<RowId>) -> Result<usize, PlaylistError> {
        before.map_or(Ok(self.rows.len()), |row| {
            self.position_of(row).ok_or(PlaylistError::Stale)
        })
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
        let position = self.edit_insertion(before)?;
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
        let appending = position == self.rows.len();
        let rows = tracks
            .into_iter()
            .enumerate()
            .map(|(i, track)| PlaylistRow {
                id: RowId(previous + i as u64 + 1),
                track,
            });
        if appending {
            let start = self.rows.len();
            self.rows.extend(rows);
            if last <= MAX_DENSE_ROW_ID
                && let Some(RowIndex::Dense(table)) = self.index.get_mut()
            {
                table.resize(last as usize + 1, ABSENT_POS);
                for (offset, r) in self.rows[start..].iter().enumerate() {
                    table[r.id.0 as usize] = (start + offset) as u16;
                }
            } else {
                self.index.take();
            }
        } else {
            self.rows.splice(position..position, rows);
            self.index.take();
        }
        self.last_row = last;
        Ok(())
    }

    pub fn move_before(
        &mut self,
        selected: Selection,
        before: Option<RowId>,
    ) -> Result<(), PlaylistError> {
        let source = self.position(selected)?;
        let target = self.edit_insertion(before)?;
        // Target is an anchor in the pre-edit list. Remove the source first.
        let target = if source < target { target - 1 } else { target };
        if source != target {
            self.bump()?;
            if source < target {
                self.rows[source..=target].rotate_left(1);
            } else {
                self.rows[target..=source].rotate_right(1);
            }
            self.index.take();
        }
        Ok(())
    }

    pub fn remove(&mut self, selected: Selection) -> Result<(), PlaylistError> {
        let index = self.position(selected)?;
        self.bump()?;
        self.rows.remove(index);
        self.index.take();
        Ok(())
    }

    pub fn clear(&mut self, expected: ListVersion) -> Result<(), PlaylistError> {
        self.check(expected)?;
        if !self.rows.is_empty() {
            self.bump()?;
            self.rows.clear();
            self.index.take();
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "playlist/tests.rs"]
mod tests;
