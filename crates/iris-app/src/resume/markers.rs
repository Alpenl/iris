//! Validated user markers and exports for a verified media revision.
use super::{Action, MediaKey};
use iris_base::text::is_unsafe_line_char;
use iris_core::history::{TimeLink, valid_digest};
use std::{collections::HashSet, fmt::Write, time::Duration};

pub use iris_core::history::TimeMarker;

/// IDs survive edits and disambiguate annotations at identical timestamps.
pub struct Markers {
    key: MediaKey,
    digest: String,
    duration: Duration,
    sorted: Vec<TimeMarker>,
}

impl Markers {
    pub const LIMIT: usize = TimeMarker::LIMIT;

    pub fn new(key: MediaKey, verified_digest: &str, duration: Duration) -> Option<Self> {
        (valid_digest(verified_digest) && !duration.is_zero()).then(|| Self {
            key,
            digest: verified_digest.into(),
            duration,
            sorted: vec![],
        })
    }

    pub fn items(&self) -> &[TimeMarker] {
        &self.sorted
    }

    pub fn matches(&self, current: MediaKey, verified_digest: &str, duration: Duration) -> bool {
        self.key == current && self.digest == verified_digest && self.duration == duration
    }

    /// Duration is a property of the current playback observation, not
    /// evidence that a saved annotation (possibly from a longer cut) is bad.
    pub fn playable(&self) -> &[TimeMarker] {
        &self.sorted[..self
            .sorted
            .partition_point(|m| Duration::from_millis(m.position_ms) <= self.duration)]
    }

    pub fn can_seek(&self, id: &str) -> bool {
        self.playable().iter().any(|m| m.id == id)
    }

    pub fn insert(&mut self, marker: TimeMarker) -> bool {
        Duration::from_millis(marker.position_ms) <= self.duration && self.restore(marker)
    }

    fn valid_marker(marker: &TimeMarker) -> bool {
        marker.valid_fields()
            && !marker
                .label
                .chars()
                .any(|ch| is_unsafe_line_char(ch) && !matches!(ch, '\t' | '\n'))
    }

    pub(super) fn restore(&mut self, marker: TimeMarker) -> bool {
        if self.sorted.len() >= Self::LIMIT
            || !Self::valid_marker(&marker)
            || self.sorted.iter().any(|m| m.id == marker.id)
        {
            return false;
        }
        let index = self
            .sorted
            .partition_point(|m| (m.position_ms, &m.id) < (marker.position_ms, &marker.id));
        self.sorted.insert(index, marker);
        true
    }

    pub(super) fn restore_batch(&mut self, mut items: Vec<TimeMarker>) -> bool {
        if !self.sorted.is_empty() || items.len() > Self::LIMIT {
            return false;
        }
        let mut seen = HashSet::with_capacity(items.len());
        if !items
            .iter()
            .all(|m| Self::valid_marker(m) && seen.insert(m.id.as_str()))
        {
            return false;
        }
        drop(seen);
        items.sort_unstable_by(|a, b| (a.position_ms, &a.id).cmp(&(b.position_ms, &b.id)));
        self.sorted = items;
        true
    }

    pub fn remove(&mut self, id: &str) -> bool {
        self.sorted
            .iter()
            .position(|m| m.id == id)
            .map(|i| self.sorted.remove(i))
            .is_some()
    }

    pub fn neighbor(&self, selected: &str, forward: bool) -> Option<&TimeMarker> {
        let i = self.sorted.iter().position(|m| m.id == selected)?;
        self.sorted
            .get(if forward { i + 1 } else { i.checked_sub(1)? })
    }

    pub fn seek(&self, current: MediaKey, id: &str) -> Option<Action> {
        let marker = self.playable().iter().find(|m| m.id == id)?;
        (current == self.key).then(|| Action::Seek(Duration::from_millis(marker.position_ms)))
    }

    /// Project the already checked record, including out-of-range points.
    pub fn for_export(mut self, selected: Option<&str>) -> Self {
        for (i, point) in self.sorted.iter_mut().enumerate() {
            if point.label.is_empty() {
                point.label = format!("Marker {}", i + 1);
            }
        }
        if let Some(id) = selected {
            self.sorted.retain(|m| m.id == id);
        }
        self
    }

    fn chapters<'a>(&self, input: &[(u64, &'a str)]) -> Vec<(u64, &'a str)> {
        let mut out: Vec<_> = input
            .iter()
            .copied()
            .filter(|(ms, _)| Duration::from_millis(*ms) <= self.duration)
            .collect();
        out.sort_by_key(|c| c.0);
        out
    }

    pub fn markdown(&self, title: &str, chapters: &[(u64, &str)]) -> String {
        let mut out = format!("# {}\n", markdown_text(title.trim(), "Media Markers"));
        if !self.sorted.is_empty() {
            out.push_str("\n## Markers\n");
            for m in &self.sorted {
                let color = m
                    .color
                    .map_or(String::new(), |c| format!("[{}] ", c.as_str()));
                let _ = writeln!(
                    out,
                    "- {} {color}{}",
                    self.markdown_link(m.position_ms),
                    markdown_text(&m.label, "Marker")
                );
            }
        }
        let chapters = self.chapters(chapters);
        if !chapters.is_empty() {
            out.push_str("\n## Chapters\n");
            for (i, (ms, name)) in chapters.into_iter().enumerate() {
                let _ = writeln!(
                    out,
                    "- {} {}",
                    self.markdown_link(ms),
                    markdown_text(name.trim(), &format!("Chapter {}", i + 1))
                );
            }
        }
        out
    }

    fn markdown_link(&self, position_ms: u64) -> String {
        if Duration::from_millis(position_ms) > self.duration {
            return format!("{} (outside playback duration)", stamp(position_ms));
        }
        format!(
            "[{}]({})",
            stamp(position_ms),
            TimeLink {
                position_ms,
                media: Some(self.digest.clone())
            }
        )
    }

    /// None means a nonfinal title would continue into the record separator
    /// on FFmpeg readback. Never truncate a label or silently omit a point.
    pub fn ffmetadata(&self, chapters: &[(u64, &str)]) -> Option<String> {
        let mut points: Vec<_> = self
            .sorted
            .iter()
            .map(|m| {
                let title = if m.label.is_empty() {
                    stamp(m.position_ms)
                } else {
                    m.label.clone()
                };
                (m.position_ms, title)
            })
            .collect();
        for (index, (ms, title)) in self.chapters(chapters).into_iter().enumerate() {
            points.push((
                ms,
                if title.trim().is_empty() {
                    format!("Chapter {}", index + 1)
                } else {
                    title.into()
                },
            ));
        }
        points.sort_by_key(|point| point.0);
        let mut out = format!(";FFMETADATA1\nmedia={}\n", self.digest);
        for (i, (start, title)) in points.iter().enumerate() {
            let end = points.get(i + 1).map_or(*start, |next| next.0);
            let _ = writeln!(
                out,
                "\n[CHAPTER]\nTIMEBASE=1/1000\nSTART={start}\nEND={end}"
            );
            out.push_str("title=");
            let mut chars = title.chars().peekable();
            while let Some(raw) = chars.next() {
                let ch = if raw == '\r' {
                    chars.next_if_eq(&'\n');
                    '\n'
                } else {
                    raw
                };
                if !matches!(ch, '\n' | '\t') && is_unsafe_line_char(ch) {
                    continue;
                }
                if matches!(ch, '=' | ';' | '#' | '\\' | '\n') {
                    out.push('\\');
                }
                out.push(ch);
            }
            // Check after filtering and chronological ordering, including
            // equal-time chapters. FFmpeg consumes a line ending even after a
            // doubled backslash. Only EOF can terminate that title intact.
            if out.ends_with('\\') {
                if i + 1 < points.len() {
                    return None;
                }
            } else {
                out.push('\n');
            }
        }
        Some(out)
    }
}

fn stamp(ms: u64) -> String {
    let seconds = ms / 1000;
    let minutes = seconds / 60;
    let hours = minutes / 60;
    let short = format!("{:02}:{:02}.{:03}", minutes % 60, seconds % 60, ms % 1000);
    if hours > 0 {
        format!("{hours:02}:{short}")
    } else {
        short
    }
}

fn markdown_text(text: &str, fallback: &str) -> String {
    let mut out = String::new();
    // Keep one physical line per marker. Distinguish significant whitespace
    // from the ordinary spaces between words. Literal entities in the user's
    // text are escaped as punctuation, never interpreted as our references.
    let mut chars = text.chars().peekable();
    let mut boundary = true;
    while let Some(ch) = chars.next() {
        match ch {
            '\t' => out.push_str("&#9;"),
            '\n' => out.push_str("&#10;"),
            ' ' if boundary || chars.peek().is_none_or(|c| c.is_whitespace()) => {
                out.push_str("&#32;");
            }
            _ if is_unsafe_line_char(ch) => out.push(' '),
            _ => {
                if ch.is_ascii_punctuation() && !matches!(ch, '.' | ',' | '-' | ':') {
                    out.push('\\');
                }
                out.push(ch);
            }
        }
        boundary = ch.is_whitespace();
    }
    if out.trim_matches(' ').is_empty() {
        fallback.into()
    } else {
        out
    }
}

#[cfg(test)]
mod tests;
