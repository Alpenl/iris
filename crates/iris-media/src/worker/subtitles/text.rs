//! An inert text timeline. No decoder command, network, path or font loader
//! receives any part of a supplied subtitle. Files are parsed off the UI thread.
use iris_base::text::has_disallowed_multiline_char;
use std::{collections::BTreeSet, sync::Arc};

#[path = "ass.rs"]
mod ass;
#[path = "lrc.rs"]
mod lrc;

pub const MAX_SUBTITLE_BYTES: usize = 8 * 1024 * 1024;
pub(super) const MAX_CUES: usize = 65_536;
const MAX_LINE: usize = 8192;
pub(super) const MAX_DISPLAY: usize = 4096;

pub struct SubtitleTrack {
    pub(super) bytes: usize,
    pub(super) starts: Vec<i64>,
    pub(super) plain: Option<Arc<str>>,
    complete_subrip: bool,
    changes: Vec<(i64, Option<usize>)>,
    cues: Vec<Cue>,
}

impl SubtitleTrack {
    /// Apply the same limit before opening a sidecar and before parsing it.
    pub fn source_limit(extension: &str) -> Option<usize> {
        match extension.to_ascii_lowercase().as_str() {
            "txt" => Some(super::music::MAX_TEXT),
            "lrc" => Some(lrc::MAX_LYRICS_BYTES),
            "srt" | "vtt" | "ass" | "ssa" => Some(MAX_SUBTITLE_BYTES),
            _ => None,
        }
    }

    /// Dispatch by the checked file extension, never a guessed demuxer.
    pub fn parse(extension: &str, source: &str) -> Option<Self> {
        if source.len() > Self::source_limit(extension)? {
            return None;
        }
        let text = source.strip_prefix('\u{feff}').unwrap_or(source);
        if has_disallowed_multiline_char(text) || text.lines().any(|line| line.len() > MAX_LINE) {
            return None;
        }
        let mut complete_subrip = false;
        let cues = match extension.to_ascii_lowercase().as_str() {
            "txt" => {
                let words = text.trim();
                if words.is_empty()
                    || words.lines().count() > 1024
                    || [
                        "#EXTM3U",
                        "# mpv EDL",
                        "[playlist]",
                        "[Script Info]",
                        "file://",
                        "http://",
                        "https://",
                    ]
                    .iter()
                    .any(|prefix| {
                        words
                            .get(..prefix.len())
                            .is_some_and(|s| s.eq_ignore_ascii_case(prefix))
                    })
                {
                    return None;
                }
                return Some(Self {
                    bytes: source.len(),
                    plain: Some(words.replace("\r\n", "\n").into()),
                    starts: Vec::new(),
                    complete_subrip,
                    cues: Vec::new(),
                    changes: Vec::new(),
                });
            }
            "srt" | "vtt" => {
                let subrip = extension.eq_ignore_ascii_case("srt");
                let (cues, complete) = timed_blocks(text, !subrip)?;
                complete_subrip = subrip && complete;
                cues
            }
            "ass" | "ssa" => ass::dialogues(text)?,
            "lrc" => lrc::lyrics(text)?,
            _ => return None,
        };
        if cues.is_empty() {
            return None;
        }
        // Build an ordered change list once, so seeking backwards costs the
        // same as forward playback. A short overlapping line temporarily wins.
        let mut edges = Vec::with_capacity(2 * cues.len());
        for (index, cue) in cues.iter().enumerate() {
            edges.push((cue.start, true, index));
            edges.push((cue.end, false, index));
        }
        edges.sort_unstable();
        let mut active = BTreeSet::new();
        let mut changes = Vec::with_capacity(edges.len());
        let mut starts = Vec::with_capacity(cues.len());
        for (at, start, index) in edges {
            let key = (cues[index].start, index);
            if start {
                starts.push(at);
                active.insert(key);
            } else {
                active.remove(&key);
            }
            let visible = active.last().map(|&(_, i)| i);
            if changes
                .last()
                .is_none_or(|&(_, previous)| visible != previous)
            {
                changes.push((at, visible));
            }
        }
        starts.dedup();
        Some(Self {
            // A repeated LRC line can occupy more bytes than its source.
            bytes: source
                .len()
                .max(cues.iter().map(|cue| cue.text.len()).sum()),
            starts,
            plain: None,
            complete_subrip,
            changes,
            cues,
        })
    }

    pub(super) fn cue_count(&self) -> usize {
        self.cues.len()
    }

    /// Only an unabridged SubRip track may supply text for a study excerpt.
    pub fn subrip_cues(
        &self,
    ) -> Option<impl ExactSizeIterator<Item = (std::ops::Range<i64>, Arc<str>)>> {
        self.complete_subrip.then(|| {
            self.cues
                .iter()
                .map(|cue| (cue.start..cue.end, Arc::clone(&cue.text)))
        })
    }

    /// Index into subrip_cues at the original millisecond offset. Reuse the
    /// player's overlap and gap decisions even when seeking backwards.
    pub fn visible_subrip_cue(&self, millis: i64) -> Option<usize> {
        self.complete_subrip.then_some(self.visible(millis)?.1)
    }

    fn state(&self, millis: i64) -> Option<(i64, Option<usize>)> {
        let n = self.changes.partition_point(|(at, _)| *at <= millis);
        self.changes.get(n.checked_sub(1)?).copied()
    }

    fn visible(&self, millis: i64) -> Option<(i64, usize)> {
        let (at, index) = self.state(millis)?;
        Some((at, index?))
    }

    /// The primary target can precede a translation change or the start
    /// of a gap. In that case seek to the current pair's common interval.
    pub(super) fn paired_start(&self, other: &Self, target: i64, sample: i64) -> i64 {
        if let Some((changed, current)) = other.state(sample)
            && changed > target
            && other.visible(target).map(|(_, index)| index) != current
            && let Some((since, _)) = self.visible(sample)
        {
            return since.max(changed);
        }
        target
    }

    /// Prefer the original cue start. If another line occupied that point
    /// (or the clipped origin), only its reappearance can seek to this text.
    pub(super) fn seek_point(&self, millis: i64, origin: i64) -> Option<(i64, bool)> {
        self.seek_point_index(millis, origin)
            .map(|(at, restored, _)| (at, restored))
    }

    pub(super) fn seek_point_index(&self, millis: i64, origin: i64) -> Option<(i64, bool, usize)> {
        let (since, index) = self.visible(millis)?;
        let start = self.cues[index].start;
        let target = start.max(origin);
        if since > target && self.visible(target)?.1 != index {
            Some((since, true, index))
        } else {
            Some((start, false, index))
        }
    }

    pub(super) fn cue_text(&self, index: usize) -> Arc<str> {
        Arc::clone(&self.cues[index].text)
    }

    pub(super) fn at(&self, millis: i64) -> Option<Arc<str>> {
        Some(Arc::clone(&self.cues[self.visible(millis)?.1].text))
    }
}

struct Cue {
    start: i64,
    end: i64,
    text: Arc<str>,
}

fn push(cues: &mut Vec<Cue>, start: i64, end: i64, text: &str) -> Option<()> {
    if start >= end || cues.len() >= MAX_CUES {
        return None;
    }
    let text = text.trim();
    if !text.is_empty() {
        let text = &text[..text.floor_char_boundary(MAX_DISPLAY)];
        cues.push(Cue {
            start,
            end,
            text: Arc::from(text),
        });
    }
    Some(())
}

#[derive(Clone, Copy)]
enum Clock {
    SubRip,
    WebVtt,
    Ass,
}

fn timestamp(raw: &str, kind: Clock) -> Option<i64> {
    let decimal = |s: &str, width: usize| {
        if s.len() == width && s.bytes().all(|b| b.is_ascii_digit()) {
            s.parse::<i64>().ok()
        } else {
            None
        }
    };
    let (time, fraction) = match kind {
        Clock::SubRip => raw.split_once([',', '.'])?,
        _ => raw.split_once('.')?,
    };
    let millis = match kind {
        Clock::Ass => decimal(fraction, 2)? * 10,
        _ => decimal(fraction, 3)?,
    };
    let mut parts = time.rsplit(':');
    let secs = decimal(parts.next()?, 2)?;
    let mins = decimal(parts.next()?, 2)?;
    let hours = match (parts.next(), kind) {
        (None, Clock::WebVtt) => 0,
        (Some(h), Clock::Ass) if h.len() == 1 => decimal(h, 1)?,
        (Some(h), _) => decimal(h, 2)?,
        _ => return None,
    };
    if parts.next().is_some() || mins >= 60 || secs >= 60 {
        return None;
    }
    Some(((hours * 60 + mins) * 60 + secs) * 1000 + millis)
}

fn timed_blocks(text: &str, vtt: bool) -> Option<(Vec<Cue>, bool)> {
    let mut complete = true;
    let mut lines = text.trim().lines().map(str::trim);
    let mut cues = Vec::new();
    let clock = if vtt {
        if lines.next()?.split_ascii_whitespace().next()? != "WEBVTT" {
            return None;
        }
        Clock::WebVtt
    } else {
        Clock::SubRip
    };
    while let Some(mut timing) = lines.next() {
        if timing.is_empty() {
            continue;
        }
        if vtt && timing.split_ascii_whitespace().next() == Some("NOTE") {
            lines.by_ref().find(|line| line.is_empty());
            continue;
        }
        if !timing.contains("-->") {
            if !vtt && !timing.bytes().all(|byte| byte.is_ascii_digit()) {
                return None;
            }
            timing = lines.next()?;
        }
        let (start, rest) = timing.split_once("-->")?;
        let start = timestamp(start.trim(), clock)?;
        let end = timestamp(rest.split_ascii_whitespace().next()?, clock)?;
        let mut body = String::new();
        for line in lines.by_ref().take_while(|line| !line.is_empty()) {
            if body.len() >= MAX_DISPLAY {
                // Keep the bounded playback preview, but never quote it.
                complete = false;
                continue;
            }
            if !body.is_empty() {
                body.push('\n');
            }
            // Strip only closed markup. A mathematical less-than sign
            // must not discard the rest of a spoken sentence.
            for piece in line.split_inclusive('>') {
                if let Some((plain, tag)) = piece.strip_suffix('>').and_then(|s| s.rsplit_once('<'))
                    && tag
                        .trim_start_matches('/')
                        .as_bytes()
                        .first()
                        .is_some_and(u8::is_ascii_alphabetic)
                {
                    body.push_str(plain);
                } else {
                    body.push_str(piece);
                }
            }
        }
        complete &= body.trim().len() <= MAX_DISPLAY;
        push(&mut cues, start, end, &body)?;
    }
    Some((cues, complete))
}
