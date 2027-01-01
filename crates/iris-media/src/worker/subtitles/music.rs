//! The event pump supplies only whitelisted embedded text tags. A cover
//! is the already-presented album-art frame, never a path from metadata.
use super::{SubtitleTrack, Subtitles};
use iris_base::text::is_control_or_bidi;
use std::{sync::Arc, time::Duration};

pub(super) const MAX_TEXT: usize = 64 * 1024;
pub(super) const PROPERTIES: [&str; 6] = [
    "metadata/by-key/title",
    "metadata/by-key/artist",
    "metadata/by-key/album",
    "metadata/by-key/lyrics",
    "metadata/by-key/unsyncedlyrics",
    "metadata/by-key/lyrics-eng",
];

#[derive(Default)]
pub(super) struct Tags {
    pub(super) audio: bool,
    pub(super) embedded: Option<u32>,
    fields: [Option<Arc<str>>; 3],
    pending: Option<String>,
    tried: bool,
    changed: bool,
    cover: bool,
}

#[derive(Clone, PartialEq, Eq)]
pub struct Song {
    pub title: Option<Arc<str>>,
    pub artist: Option<Arc<str>>,
    pub album: Option<Arc<str>>,
    pub cover: bool,
    pub embedded: Option<u32>,
    pub rows: Vec<Row>,
    pub plain: [Option<Arc<str>>; 2],
}

#[derive(Clone, PartialEq, Eq)]
pub struct Row {
    /// Primary cue anchor for ordering and scroll tracking.
    pub time: Duration,
    /// Clicking the row must reproduce the text in both visible slots.
    pub seek: Duration,
    pub active: bool,
    pub primary: Option<Arc<str>>,
    pub secondary: Option<Arc<str>>,
}

fn label(text: &str) -> Option<Arc<str>> {
    if text.len() > 512 || text.chars().any(is_control_or_bidi) {
        return None;
    }
    let text = text.trim();
    if text.is_empty()
        || text.contains("://")
        || text.starts_with(['/', '\\'])
        || matches!(text.as_bytes(), [_, b':', b'\\' | b'/', ..])
    {
        return None;
    }
    Some(text.into())
}

fn embedded(words: &str) -> Option<SubtitleTrack> {
    let header = words.strip_prefix('\u{feff}').unwrap_or(words).trim_start();
    if header.starts_with("WEBVTT") {
        SubtitleTrack::parse("vtt", words)
    } else if words.contains("-->") {
        SubtitleTrack::parse("srt", words).or_else(|| SubtitleTrack::parse("lrc", words))
    } else {
        SubtitleTrack::parse("lrc", words).or_else(|| SubtitleTrack::parse("txt", words))
    }
}

impl Subtitles {
    pub(in super::super) fn metadata(&mut self, name: &str, value: Option<String>) {
        let Some(index) = PROPERTIES.iter().position(|key| *key == name) else {
            return;
        };
        let tags = &mut self.tags;
        if let Some(field) = tags.fields.get_mut(index) {
            let next = value.as_deref().and_then(label);
            if next != *field {
                *field = next;
                tags.changed = true;
                self.invalidate_cache();
            }
        } else if !tags.tried && tags.pending.is_none() {
            tags.pending = value.filter(|s| s.len() <= MAX_TEXT && !s.trim().is_empty());
        }
    }

    /// Called only at publishable observations. The same tag may be sent
    /// repeatedly on seek. It cannot override a manual choice or removal.
    pub(in super::super) fn refresh_song(&mut self, audio: bool, cover: bool) -> bool {
        let mut changed = self.tags.audio != audio;
        self.tags.audio = audio;
        if !audio {
            if let Some(id) = self.tags.embedded {
                self.remove(id);
                self.selection_changed();
            }
            if changed {
                self.invalidate_cache();
            }
            return changed;
        }
        changed |= self.tags.cover != cover;
        changed |= std::mem::take(&mut self.tags.changed);
        self.tags.cover = cover;
        if let Some(words) = self.tags.pending.take() {
            self.tags.tried = true;
            if let Some(track) = embedded(&words)
                && let Some(id) = self.insert(track)
            {
                self.tags.embedded = Some(id);
                if id == 1 {
                    self.selected[0] = Some(id);
                    self.selection_changed();
                }
                changed = true;
            }
        }
        if changed {
            self.invalidate_cache();
        }
        changed
    }

    pub(super) fn song(
        &self,
        selected: [Option<&SubtitleTrack>; 2],
        starts: &[i64],
        clipped: Option<i64>,
        clock: Option<i64>,
        point: Option<(i64, bool)>,
    ) -> Option<Song> {
        if !self.tags.audio {
            return None;
        }
        let [title, artist, album] = self.tags.fields.clone();
        let mut song = Song {
            title,
            artist,
            album,
            cover: self.tags.cover,
            embedded: self.tags.embedded,
            plain: selected.map(|track| track.and_then(|t| t.plain.clone())),
            rows: Vec::new(),
        };
        if clipped.is_some() || !starts.is_empty() {
            // Keep the highlighted lyric in the middle where possible.
            // During an interlude the upcoming line remains visible but
            // nothing is marked active until the clock reaches it.
            let current = point.map(|point| point.0);
            let restored = point.and_then(|(start, restored)| restored.then_some(start));
            let anchor = current.or(clock).unwrap_or(0);
            let split = starts.partition_point(|start| *start < anchor);
            let center = split + usize::from(clipped.is_some_and(|start| start < anchor));
            let count =
                starts.len() + usize::from(clipped.is_some()) + usize::from(restored.is_some());
            let first = center.saturating_sub(2).min(count.saturating_sub(5));
            for start in clipped
                .into_iter()
                .chain(starts[..split].iter().copied())
                .chain(restored)
                .chain(starts[split..].iter().copied())
                .skip(first)
                .take(5)
            {
                let active = Some(start) == current;
                let anchor = if Some(start) == clipped {
                    // Sample both tracks at the reachable seek target. The
                    // translation may have changed during the clipped interval.
                    -i64::from(self.delay_ms)
                } else {
                    start
                };
                let sample = if active {
                    clock.unwrap_or(anchor)
                } else {
                    anchor
                };
                let target = match selected {
                    [Some(main), Some(other)] if active => main.paired_start(other, anchor, sample),
                    _ => anchor,
                };
                let [primary, secondary] = selected.map(|track| track.and_then(|t| t.at(sample)));
                song.rows.push(Row {
                    time: self.display_time(anchor),
                    seek: self.display_time(target),
                    active,
                    primary,
                    secondary,
                });
            }
        }
        Some(song)
    }
}
