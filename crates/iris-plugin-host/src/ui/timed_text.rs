//! A completed text track is media-scoped. Seeking only changes the lookup time.
//! Its segments stay inside the host, including when used by a layout-only package.
use super::WindowSession;
use crate::{
    ledger::{Reservation, Resource},
    validation::{identifier, text},
};
use iris_api::v2::{
    ErrorCode, Id,
    enhance::{TIMED_TEXT_MAX_BYTES, TIMED_TEXT_MAX_SEGMENTS, TimedTextSegment},
};
use std::{
    collections::BTreeSet,
    time::{Duration, Instant},
};

const MAX_OVERLAP: usize = 8;
const MAX_TRACKS: usize = 4;

#[derive(Clone, Copy, Default)]
struct Boundary {
    at: u64,
    rows: [u16; MAX_OVERLAP],
    len: u8,
}

struct Index {
    rows: Vec<TimedTextSegment>,
    boundaries: Vec<Boundary>,
    translated: bool,
}

impl Index {
    fn parse(bytes: &[u8]) -> Result<Self, ErrorCode> {
        if bytes.len() > TIMED_TEXT_MAX_BYTES {
            return Err(ErrorCode::QuotaExceeded);
        }
        let rows: Vec<TimedTextSegment> =
            serde_json::from_slice(bytes).map_err(|_| ErrorCode::InvalidArgument)?;
        if rows.is_empty() {
            return Err(ErrorCode::InvalidArgument);
        }
        if rows.len() > TIMED_TEXT_MAX_SEGMENTS {
            return Err(ErrorCode::QuotaExceeded);
        }
        let mut ids = BTreeSet::new();
        let mut events = Vec::with_capacity(rows.len() * 2);
        let mut last = 0;
        for (index, row) in rows.iter().enumerate() {
            identifier(&row.segment_id)?;
            text(&row.text, 4096)?;
            if let Some(translation) = &row.translation {
                text(translation, 4096)?;
            }
            let (start, end) = (row.start_ms.0, row.end_ms.0);
            if row.text.trim().is_empty()
                || !ids.insert(&row.segment_id)
                || start < last
                || start >= end
                || end > 604_800_000
            {
                return Err(ErrorCode::InvalidArgument);
            }
            last = start;
            events.push((start, true, index as u16));
            events.push((end, false, index as u16));
        }
        // End events precede starts. Row order within a timestamp follows the source.
        events.sort_unstable();
        let mut active = Vec::with_capacity(MAX_OVERLAP);
        let mut boundaries = Vec::with_capacity(events.len());
        for slice in events.chunk_by(|a, b| a.0 == b.0) {
            for &(_, start, index) in slice {
                if start {
                    if active.len() == MAX_OVERLAP {
                        return Err(ErrorCode::QuotaExceeded);
                    }
                    active.push(index);
                } else {
                    active.retain(|&row| row != index);
                }
            }
            let mut marker = Boundary {
                at: slice[0].0,
                len: active.len() as u8,
                ..Default::default()
            };
            marker.rows[..active.len()].copy_from_slice(&active);
            boundaries.push(marker);
        }
        let translated = rows.iter().any(|row| row.translation.is_some());
        Ok(Self {
            rows,
            boundaries,
            translated,
        })
    }

    fn at(&self, position: i64) -> (&[u16], Option<u64>) {
        let index = self.boundaries.partition_point(|b| b.at as i64 <= position);
        let active = index
            .checked_sub(1)
            .map(|i| {
                let b = &self.boundaries[i];
                &b.rows[..usize::from(b.len)]
            })
            .unwrap_or_default();
        (active, self.boundaries.get(index).map(|b| b.at))
    }
}

pub(super) struct Track {
    pub owner: String,
    pub name: String,
    revision: Id,
    key: u64,
    index: Index,
    _lease: Reservation,
}

/// A short-lived read-only host view. No source URL, grant or selection goes to the guest.
pub struct TimedTextFrame<'a> {
    pub key: u64,
    pub name: &'a str,
    pub rows: &'a [TimedTextSegment],
    pub active: &'a [u16],
    pub next: Option<Duration>,
    pub offset_ms: i64,
    pub track_count: usize,
    pub translated: bool,
}

impl TimedTextFrame<'_> {
    pub fn anchor(&self) -> Option<usize> {
        self.active.last().map(|&i| usize::from(i))
    }
    pub fn seek_target(&self, index: usize) -> Option<f64> {
        Some((self.rows.get(index)?.start_ms.0 as i64 + self.offset_ms).max(0) as f64 / 1000.)
    }
}

impl Track {
    pub(super) fn parse(
        owner: String,
        name: String,
        revision: Id,
        key: u64,
        bytes: &[u8],
        mut lease: Reservation,
    ) -> Result<Self, ErrorCode> {
        let index = Index::parse(bytes)?;
        let strings: usize = index
            .rows
            .iter()
            .map(|r| {
                r.text.capacity()
                    + r.segment_id.capacity()
                    + r.translation.as_ref().map_or(0, String::capacity)
            })
            .sum();
        let resident = strings
            + index.rows.capacity() * size_of::<TimedTextSegment>()
            + index.boundaries.capacity() * size_of::<Boundary>()
            + size_of::<Self>()
            + owner.capacity()
            + name.capacity();
        lease.replace(&[(Resource::HostBytes, resident as u64)])?;
        Ok(Self {
            owner,
            name,
            revision,
            key,
            index,
            _lease: lease,
        })
    }
}

#[derive(Default)]
pub(super) struct TextTracks {
    pub tracks: Vec<Track>,
    offset_ms: i64,
}

impl TextTracks {
    fn change(&mut self, delta_ms: Option<i64>) -> bool {
        if let Some(delta) = delta_ms {
            self.offset_ms = self.offset_ms.saturating_add(delta).clamp(-60_000, 60_000);
        } else if self.tracks.len() > 1 {
            self.tracks.rotate_left(1);
        } else {
            return false;
        }
        true
    }

    pub(super) fn install(&mut self, track: Track) -> Result<(), ErrorCode> {
        if let Some(old) = self
            .tracks
            .iter_mut()
            .find(|t| t.owner == track.owner && t.name == track.name)
        {
            if old.revision.0 >= track.revision.0 {
                return Err(ErrorCode::StaleHandle);
            }
            *old = track;
        } else {
            if self.tracks.len() >= MAX_TRACKS {
                return Err(ErrorCode::QuotaExceeded);
            }
            self.tracks.push(track);
        }
        Ok(())
    }
}

impl WindowSession {
    pub fn timed_text_frame(&self, now: Instant) -> Option<TimedTextFrame<'_>> {
        let state = &self.enhance.text;
        let track = state.tracks.first()?;
        if !self.enhance.bindings.get(&track.owner)?.is_live() {
            return None;
        }
        let clock = &self.enhance.clock;
        let position = clock.position_ms(now) as i64 - state.offset_ms;
        let (active, next) = track.index.at(position);
        let next = next.filter(|_| !clock.effectively_paused(now)).map(|at| {
            Duration::from_secs_f64(
                ((at as i64 - position) as f64 / 1000. / clock.speed()).clamp(0.008, 604_800.),
            )
        });
        Some(TimedTextFrame {
            key: track.key,
            name: &track.name,
            rows: &track.index.rows,
            active,
            next,
            offset_ms: state.offset_ms,
            track_count: state.tracks.len(),
            translated: track.index.translated,
        })
    }

    pub fn change_timed_text(&mut self, key: u64, delta_ms: Option<i64>) -> bool {
        if !self
            .timed_text_frame(Instant::now())
            .is_some_and(|f| f.key == key)
        {
            return false;
        }
        self.enhance.text.change(delta_ms)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use iris_api::v2::WireU64;
    fn row(id: &str, start: u64, end: u64) -> TimedTextSegment {
        TimedTextSegment {
            segment_id: id.to_owned(),
            start_ms: WireU64(start),
            end_ms: WireU64(end),
            text: id.to_owned(),
            translation: Some("test".into()),
        }
    }
    fn parse(rows: &[TimedTextSegment]) -> Result<Index, ErrorCode> {
        Index::parse(&serde_json::to_vec(rows).unwrap())
    }
    #[test]
    fn exact_intervals_ties_gaps_and_seeks() {
        let track = parse(&[
            row("a", 0, 480),
            row("b", 20, 50),
            row("c", 20, 60),
            row("d", 500, 520),
        ])
        .unwrap();
        assert_eq!(track.at(-1), (&[][..], Some(0)));
        assert_eq!(track.at(20), (&[0, 1, 2][..], Some(50)));
        assert_eq!(track.at(50), (&[0, 2][..], Some(60)));
        assert_eq!(track.at(480), (&[][..], Some(500)));
        assert_eq!(track.at(520), (&[][..], None));
        assert_eq!(track.at(0), (&[0][..], Some(20)));
    }
    #[test]
    fn revisions_are_per_owner_and_track_and_release_resident_bytes() {
        let ledger = crate::ledger::Ledger::default();
        let make = |owner: &str, name: &str, revision, key| {
            let bytes = serde_json::to_vec(&[row("line", 0, 100)]).unwrap();
            Track::parse(
                owner.to_owned(),
                name.to_owned(),
                Id(revision),
                key,
                &bytes,
                ledger.reserve(owner, &[]).unwrap(),
            )
            .unwrap()
        };
        let mut state = TextTracks::default();
        state.install(make("a", "main", 2, 1)).unwrap();
        let bytes = || ledger.used(None, Resource::HostBytes);
        let first = bytes();
        assert!(first > 0);
        for revision in [1, 2] {
            assert_eq!(
                state.install(make("a", "main", revision, 2)),
                Err(ErrorCode::StaleHandle)
            );
            assert_eq!(bytes(), first);
            assert_eq!(state.tracks[0].key, 1);
        }
        state.install(make("b", "main", 1, 3)).unwrap();
        state.install(make("a", "other", 1, 4)).unwrap();
        state.install(make("b", "other", 1, 5)).unwrap();
        let full = bytes();
        assert_eq!(
            state.install(make("c", "extra", 1, 6)),
            Err(ErrorCode::QuotaExceeded)
        );
        state.install(make("a", "main", 3, 7)).unwrap();
        assert_eq!(bytes(), full);
        assert_eq!(state.tracks[0].key, 7);
        assert!(state.change(Some(150)));
        assert!(state.change(None));
        assert_eq!(state.tracks[0].key, 3);
        assert_eq!(state.offset_ms, 150);
        state.tracks.retain(|t| t.owner != "a");
        assert_eq!(state.tracks[0].key, 3);
        assert_eq!(bytes(), full / 2);
        drop(state);
        assert_eq!(bytes(), 0);
    }

    #[test]
    fn malformed_tracks_are_rejected_atomically() {
        for rows in [
            vec![row("a", 100, 200), row("b", 90, 110)],
            vec![row("a", 1, 2), row("a", 2, 3)],
            vec![row("a", 2, 2)],
        ] {
            assert!(matches!(parse(&rows), Err(ErrorCode::InvalidArgument)));
        }
        let flood = (0..=MAX_OVERLAP)
            .map(|n| row(&format!("s{n}"), 0, 20))
            .collect::<Vec<_>>();
        assert!(matches!(parse(&flood), Err(ErrorCode::QuotaExceeded)));
        assert!(matches!(
            Index::parse(&vec![0; TIMED_TEXT_MAX_BYTES + 1]),
            Err(ErrorCode::QuotaExceeded)
        ));
    }
}
