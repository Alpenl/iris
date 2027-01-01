//! Time-based annotations and viewing history for a single media revision.
use crate::Action;
use std::{fmt, time::Duration};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TimeMarker {
    pub id: String,
    pub position_ms: u64,
    pub label: String,
    pub color: Option<ColorLabel>,
}

impl TimeMarker {
    pub const LIMIT: usize = 1000;

    pub fn valid_fields(&self) -> bool {
        !self.id.is_empty()
            && self.id.len() <= 256
            && self
                .id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
            && self.label.len() <= 256
            && !self.label.chars().any(|ch| {
                !matches!(ch, '\t' | '\n')
                    && (ch.is_control() || matches!(ch, '\u{2028}' | '\u{2029}'))
            })
    }

    pub fn key(media: crate::library::MediaKey) -> String {
        format!(
            "markers/{}/{}/{}",
            media.profile.0, media.content.0, media.revision.0
        )
    }

    /// Both offline imports and playback edits bind the ordered points to
    /// the same verified content digest. Duration is checked on playback.
    pub fn encode(digest: &str, items: &[Self]) -> Option<Vec<u8>> {
        if !valid_digest(digest)
            || items.len() > Self::LIMIT
            || !items.iter().all(Self::valid_fields)
        {
            return None;
        }
        let mut bytes = vec![1];
        bytes.extend(digest.as_bytes());
        bytes.extend((items.len() as u16).to_le_bytes());
        for m in items {
            bytes.extend(m.position_ms.to_le_bytes());
            for f in [
                m.id.as_str(),
                m.label.as_str(),
                m.color.map_or("", ColorLabel::as_str),
            ] {
                bytes.extend(u16::try_from(f.len()).ok()?.to_le_bytes());
                bytes.extend(f.as_bytes());
            }
        }
        Some(bytes)
    }
}

/// A bit records an intersection with a confirmed playback interval `[start, end)`.
/// The layout is the original 1024 bins in chronological, low-bit-first order.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Watched([u64; 16]);

impl Watched {
    pub const BINS: usize = 1024;

    pub fn from_words(words: [u64; 16]) -> Self {
        Self(words)
    }

    pub fn words(self) -> [u64; 16] {
        self.0
    }

    pub fn mark(&mut self, start: Duration, end: Duration, duration: Duration) {
        if start >= end || end > duration {
            return;
        }
        let first = start.as_nanos() * Self::BINS as u128 / duration.as_nanos();
        let limit = (end.as_nanos() * Self::BINS as u128).div_ceil(duration.as_nanos());
        for bin in first as usize..limit as usize {
            self.0[bin / 64] |= 1 << (bin % 64);
        }
    }

    pub fn union(&mut self, other: Self) {
        for (word, bits) in self.0.iter_mut().zip(other.0) {
            *word |= bits;
        }
    }

    pub fn ranges(&self) -> Vec<std::ops::Range<usize>> {
        let mut ranges = vec![];
        let mut start = None;
        for bin in 0..=Self::BINS {
            if bin < Self::BINS && self.0[bin / 64] & (1 << (bin % 64)) != 0 {
                start.get_or_insert(bin);
            } else if let Some(begin) = start.take() {
                ranges.push(begin..bin);
            }
        }
        ranges
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Progress {
    pub position: Duration,
    pub duration: Duration,
    pub watched: Watched,
}

impl Progress {
    pub fn valid(&self) -> bool {
        !self.duration.is_zero() && self.position <= self.duration
    }

    pub fn effective(&self) -> bool {
        effective(self.position, self.duration)
    }
}

/// Where the position in this media is stored.
pub fn progress_key(media: crate::library::MediaKey) -> String {
    format!(
        "progress/{}/{}/{}",
        media.profile.0, media.content.0, media.revision.0
    )
}

// Progress v1: version byte followed by 1..64 fixed records. Each stores
// two (seconds: u64, nanoseconds: u32) pairs and 16 coverage words, all LE.
pub const MAX_PROGRESS_CHOICES: usize = 64;
const RECORD_SIZE: usize = 2 * 12 + 16 * 8;

/// Encode a complete set of confirmed or unordered points for one media revision.
pub fn encode_progress(progress: &[Progress]) -> Option<Vec<u8>> {
    if progress.is_empty()
        || progress.len() > MAX_PROGRESS_CHOICES
        || !progress.iter().all(Progress::valid)
    {
        return None;
    }
    let mut bytes = Vec::with_capacity(1 + progress.len() * RECORD_SIZE);
    bytes.push(1);
    for p in progress {
        for time in [p.position, p.duration] {
            bytes.extend(time.as_secs().to_le_bytes());
            bytes.extend(time.subsec_nanos().to_le_bytes());
        }
        for word in p.watched.words() {
            bytes.extend(word.to_le_bytes());
        }
    }
    Some(bytes)
}

/// Reject the entire record if a timestamp or the candidate set is malformed.
pub fn decode_progress(bytes: &[u8]) -> Option<Vec<Progress>> {
    fn read<const N: usize>(data: &mut &[u8]) -> Option<[u8; N]> {
        let (field, rest) = data.split_first_chunk()?;
        *data = rest;
        Some(*field)
    }

    let records = bytes.strip_prefix(&[1])?;
    if records.is_empty()
        || records.len() > RECORD_SIZE * MAX_PROGRESS_CHOICES
        || !records.len().is_multiple_of(RECORD_SIZE)
    {
        return None;
    }
    records
        .as_chunks::<RECORD_SIZE>()
        .0
        .iter()
        .map(|record| {
            let mut data = record.as_slice();
            let mut time = || {
                let seconds = u64::from_le_bytes(read(&mut data)?);
                let nanos = u32::from_le_bytes(read(&mut data)?);
                (nanos < 1_000_000_000).then(|| Duration::new(seconds, nanos))
            };
            let position = time()?;
            let duration = time()?;
            let mut words = [0; 16];
            for word in &mut words {
                *word = u64::from_le_bytes(read(&mut data)?);
            }
            let progress = Progress {
                position,
                duration,
                watched: Watched::from_words(words),
            };
            progress.valid().then_some(progress)
        })
        .collect()
}

fn effective(position: Duration, duration: Duration) -> bool {
    let margin = Duration::from_secs(5);
    position >= margin && position < duration.saturating_sub(margin)
}

/// Resolve only for the current local video's exact parent directory.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FolderSkip {
    pub intro_seconds: u16,
    pub outro_seconds: u16,
}

impl FolderSkip {
    fn cuts(self, duration: Duration) -> Option<(Duration, Duration)> {
        let intro = Duration::from_secs(self.intro_seconds.into());
        let end = duration.checked_sub(Duration::from_secs(self.outro_seconds.into()))?;
        (end >= intro + Duration::from_secs(1)).then_some((intro, end))
    }

    /// Only for an ordinary open. An explicit target bypasses both automatic choices.
    pub fn opening_target(
        self,
        actual: Duration,
        duration: Duration,
        saved: Option<Duration>,
    ) -> Option<Duration> {
        let resume = saved.filter(|&p| effective(p, duration));
        let intro = self.cuts(duration).map(|(start, _)| start);
        resume.max(intro).filter(|&position| position > actual)
    }

    pub fn outro(self, duration: Duration) -> Option<Duration> {
        self.cuts(duration)
            .map(|(_, end)| end)
            .filter(|&end| end < duration)
    }
}

/// A fragment is a hint, never permission to open a resource. Legacy links
/// without a digest require the containing note's verified media binding.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TimeLink {
    pub position_ms: u64,
    pub media: Option<String>,
}

pub fn valid_digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

impl TimeLink {
    pub fn parse(fragment: &str) -> Option<Self> {
        let raw = fragment.strip_prefix("#t=")?;
        let (digits, media) = raw
            .split_once("&media=")
            .map_or((raw, None), |(t, media)| (t, Some(media)));
        if !digits.bytes().all(|b| b.is_ascii_digit()) || media.is_some_and(|m| !valid_digest(m)) {
            return None;
        }
        Some(Self {
            position_ms: digits.parse().ok()?,
            media: media.map(str::to_owned),
        })
    }

    pub fn matches(&self, verified_digest: &str) -> bool {
        valid_digest(verified_digest) && self.media.as_deref() == Some(verified_digest)
    }

    pub fn seek(&self, verified_digest: &str, duration: Duration) -> Option<Action> {
        let position = Duration::from_millis(self.position_ms);
        (self.matches(verified_digest) && !duration.is_zero() && position <= duration)
            .then_some(Action::Seek(position))
    }
}

/// `12:41`, or `1:12:41` from the first hour on.
pub fn clock(at: Duration) -> String {
    let s = at.as_secs();
    let (h, m, s) = (s / 3600, s / 60 % 60, s % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m:02}:{s:02}")
    }
}

impl fmt::Display for TimeLink {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "#t={}", self.position_ms)?;
        self.media
            .as_deref()
            .map_or(Ok(()), |m| write!(f, "&media={m}"))
    }
}

/// A numbered place on a photo, in ten-thousandths of its width and height.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PointLink {
    pub x: u16,
    pub y: u16,
    pub media: String,
}

impl PointLink {
    pub const UNIT: u16 = 10_000;

    pub fn parse(fragment: &str) -> Option<Self> {
        let (at, media) = fragment.strip_prefix("#p=")?.split_once("&media=")?;
        let (x, y) = at.split_once(',')?;
        let part = |raw: &str| {
            raw.bytes()
                .all(|b| b.is_ascii_digit())
                .then(|| raw.parse::<u16>().ok())
                .flatten()
                .filter(|v| *v <= Self::UNIT)
        };
        valid_digest(media).then_some(Self {
            x: part(x)?,
            y: part(y)?,
            media: media.to_owned(),
        })
    }
}

impl fmt::Display for PointLink {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "#p={},{}&media={}", self.x, self.y, self.media)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColorLabel {
    Red,
    Orange,
    Yellow,
    Green,
    Blue,
    Purple,
    Gray,
}

impl ColorLabel {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Red => "red",
            Self::Orange => "orange",
            Self::Yellow => "yellow",
            Self::Green => "green",
            Self::Blue => "blue",
            Self::Purple => "purple",
            Self::Gray => "gray",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        use ColorLabel::*;
        [Red, Orange, Yellow, Green, Blue, Purple, Gray]
            .into_iter()
            .find(|c| c.as_str() == value)
    }
}

#[cfg(test)]
#[path = "history/tests.rs"]
mod tests;
