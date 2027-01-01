//! An inert text timeline. No decoder command, network, path or font loader
//! receives any part of a supplied subtitle. Files are parsed off the UI thread.
use iris_base::text::has_disallowed_multiline_char;
use std::sync::{
    Arc,
    atomic::{AtomicU32, Ordering},
};

#[path = "ass.rs"]
mod ass;
#[path = "lrc.rs"]
mod lrc;

pub const MAX_SUBTITLE_BYTES: usize = 8 * 1024 * 1024;
pub(super) const MAX_CUES: usize = 65_536;
const MAX_LINE: usize = 8192;
pub(super) const MAX_DISPLAY: usize = 4096;
const NO_CUE: u32 = u32::MAX;

pub(super) type Arena = String;

pub struct SubtitleTrack {
    pub(super) bytes: usize,
    pub(super) starts: Vec<i64>,
    pub(super) plain: Option<Arc<str>>,
    complete_subrip: bool,
    changes: Vec<(i64, u32)>,
    cues: Vec<Cue>,
    arena: String,
    cursor: AtomicU32,
}

#[inline]
fn fast_trim(s: &str) -> &str {
    let b = s.as_bytes();
    if b.first().is_some_and(|&c| (0x21..0x80).contains(&c))
        && b.last().is_some_and(|&c| (0x21..0x80).contains(&c))
    {
        s
    } else {
        s.trim()
    }
}

fn valid_source(text: &str) -> bool {
    let bytes = text.as_bytes();
    let (mut line_len, mut has_non_ascii, mut i) = (0usize, false, 0usize);
    while i < bytes.len() {
        if let Some(chunk) = bytes.get(i..i + 16)
            && chunk
                .iter()
                .fold(true, |ok, &b| ok & (0x20..0x7f).contains(&b))
        {
            line_len += 16;
            if line_len > MAX_LINE {
                return false;
            }
            i += 16;
            continue;
        }
        let b = bytes[i];
        if b == b'\n' {
            if line_len - usize::from(i > 0 && bytes[i - 1] == b'\r' && line_len > 0) > MAX_LINE {
                return false;
            }
            line_len = 0;
        } else {
            has_non_ascii |= b >= 0x80;
            if (b < 0x20 && b != b'\r' && b != b'\t') || b == 0x7f {
                return false;
            }
            line_len += 1;
        }
        i += 1;
    }
    line_len <= MAX_LINE && (!has_non_ascii || !has_disallowed_multiline_char(text))
}

impl SubtitleTrack {
    /// Apply the same limit before opening a sidecar and before parsing it.
    pub fn source_limit(ext: &str) -> Option<usize> {
        if ext.eq_ignore_ascii_case("txt") {
            Some(super::music::MAX_TEXT)
        } else if ext.eq_ignore_ascii_case("lrc") {
            Some(lrc::MAX_LYRICS_BYTES)
        } else {
            ["srt", "vtt", "ass", "ssa"]
                .iter()
                .any(|k| ext.eq_ignore_ascii_case(k))
                .then_some(MAX_SUBTITLE_BYTES)
        }
    }

    /// Dispatch by the checked file extension, never a guessed demuxer.
    pub fn parse(ext: &str, source: &str) -> Option<Self> {
        if source.len() > Self::source_limit(ext)? {
            return None;
        }
        let text = source.strip_prefix('\u{feff}').unwrap_or(source);
        if !valid_source(text) {
            return None;
        }
        if ext.eq_ignore_ascii_case("txt") {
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
                .any(|p| {
                    words
                        .get(..p.len())
                        .is_some_and(|s| s.eq_ignore_ascii_case(p))
                })
            {
                return None;
            }
            return Some(Self {
                bytes: source.len(),
                plain: Some(words.replace("\r\n", "\n").into()),
                starts: Vec::new(),
                complete_subrip: false,
                cues: Vec::new(),
                changes: Vec::new(),
                arena: String::new(),
                cursor: AtomicU32::new(0),
            });
        }

        let mut arena = String::with_capacity(text.len().min(MAX_SUBTITLE_BYTES) / 2);
        let mut complete_subrip = false;
        let cues = if ext.eq_ignore_ascii_case("srt") || ext.eq_ignore_ascii_case("vtt") {
            let subrip = ext.eq_ignore_ascii_case("srt");
            let (cues, complete) = timed_blocks(text, !subrip, &mut arena)?;
            complete_subrip = subrip && complete;
            cues
        } else if ext.eq_ignore_ascii_case("ass") || ext.eq_ignore_ascii_case("ssa") {
            ass::dialogues(text, &mut arena)?
        } else if ext.eq_ignore_ascii_case("lrc") {
            lrc::lyrics(text, &mut arena)?
        } else {
            return None;
        };
        if cues.is_empty() {
            return None;
        }

        // O(N) fast path for monotonic non-overlapping tracks; small-vec sweep otherwise.
        let (starts, changes) = if cues.windows(2).all(|w| w[0].end <= w[1].start) {
            let mut starts = Vec::with_capacity(cues.len());
            let mut changes = Vec::with_capacity(2 * cues.len());
            for (i, cue) in cues.iter().enumerate() {
                starts.push(cue.start);
                changes.push((cue.start, i as u32));
                if cues.get(i + 1).is_none_or(|next| cue.end < next.start) {
                    changes.push((cue.end, NO_CUE));
                }
            }
            (starts, changes)
        } else {
            let mut edges = Vec::with_capacity(2 * cues.len());
            for (i, cue) in cues.iter().enumerate() {
                edges.push((cue.start, true, i as u32));
                edges.push((cue.end, false, i as u32));
            }
            edges.sort_unstable();
            let mut active: Vec<(i64, u32)> = Vec::with_capacity(8);
            let mut changes: Vec<(i64, u32)> = Vec::with_capacity(edges.len());
            let mut starts = Vec::with_capacity(cues.len());
            let mut idx = 0;
            while idx < edges.len() {
                let at = edges[idx].0;
                while idx < edges.len() && edges[idx].0 == at {
                    let (_, is_start, cue_idx) = edges[idx];
                    let key = (cues[cue_idx as usize].start, cue_idx);
                    if is_start {
                        starts.push(at);
                        active.insert(active.partition_point(|&k| k < key), key);
                    } else if let Ok(pos) = active.binary_search(&key) {
                        active.remove(pos);
                    }
                    idx += 1;
                }
                let visible = active.last().map_or(NO_CUE, |&(_, i)| i);
                if changes.last().is_none_or(|&(_, prev)| visible != prev) {
                    changes.push((at, visible));
                }
            }
            starts.dedup();
            (starts, changes)
        };

        Some(Self {
            bytes: source.len().max(arena.len()),
            starts,
            plain: None,
            complete_subrip,
            changes,
            cues,
            arena,
            cursor: AtomicU32::new(0),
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
                .map(|&cue| (cue.start..cue.end, self.slice_arc(cue)))
        })
    }

    /// Index into subrip_cues at the original millisecond offset. Reuse the
    /// player's overlap and gap decisions even when seeking backwards.
    pub fn visible_subrip_cue(&self, millis: i64) -> Option<usize> {
        self.complete_subrip.then_some(self.visible(millis)?.1)
    }

    /// Returns `(state_at_millis, next_transition_millis)` with an atomic cursor hint.
    pub(super) fn state_window(&self, millis: i64) -> (Option<(i64, Option<usize>)>, Option<i64>) {
        let len = self.changes.len();
        if len == 0 {
            return (None, None);
        }
        let hint = self.cursor.load(Ordering::Relaxed) as usize;
        let hit = [hint, hint.wrapping_add(1)].into_iter().find(|&i| {
            i < len
                && self.changes[i].0 <= millis
                && self
                    .changes
                    .get(i + 1)
                    .is_none_or(|&(next, _)| millis < next)
        });
        let n = if let Some(i) = hit {
            if i != hint {
                self.cursor.store(i as u32, Ordering::Relaxed);
            }
            i + 1
        } else {
            let found = self.changes.partition_point(|&(at, _)| at <= millis);
            if let Some(i) = found.checked_sub(1) {
                self.cursor.store(i as u32, Ordering::Relaxed);
            }
            found
        };
        let cur = n.checked_sub(1).map(|i| {
            let (at, raw) = self.changes[i];
            (at, (raw != NO_CUE).then_some(raw as usize))
        });
        (cur, self.changes.get(n).map(|&(at, _)| at))
    }

    fn state(&self, millis: i64) -> Option<(i64, Option<usize>)> {
        self.state_window(millis).0
    }

    fn visible(&self, millis: i64) -> Option<(i64, usize)> {
        let (at, index) = self.state(millis)?;
        Some((at, index?))
    }

    pub(super) fn paired_start(&self, other: &Self, target: i64, sample: i64) -> i64 {
        if let Some((changed, current)) = other.state(sample)
            && changed > target
            && other.visible(target).map(|(_, i)| i) != current
            && let Some((since, _)) = self.visible(sample)
        {
            return since.max(changed);
        }
        target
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

    #[inline]
    fn slice_arc(&self, cue: Cue) -> Arc<str> {
        let s = cue.offset as usize;
        Arc::from(&self.arena[s..s + usize::from(cue.len)])
    }

    pub(super) fn cue_text(&self, index: usize) -> Arc<str> {
        self.slice_arc(self.cues[index])
    }

    pub(super) fn at(&self, millis: i64) -> Option<Arc<str>> {
        Some(self.cue_text(self.visible(millis)?.1))
    }
}

#[derive(Clone, Copy)]
pub(super) struct Cue {
    pub(super) start: i64,
    pub(super) end: i64,
    offset: u32,
    len: u16,
}

fn push(cues: &mut Vec<Cue>, arena: &mut Arena, start: i64, end: i64, text: &str) -> Option<()> {
    if start >= end || cues.len() >= MAX_CUES {
        return None;
    }
    let text = fast_trim(text);
    if !text.is_empty() {
        let text = &text[..text.floor_char_boundary(MAX_DISPLAY)];
        let (offset, len) = (
            u32::try_from(arena.len()).ok()?,
            u16::try_from(text.len()).ok()?,
        );
        arena.push_str(text);
        cues.push(Cue {
            start,
            end,
            offset,
            len,
        });
    }
    Some(())
}

#[derive(Clone, Copy)]
pub(super) enum Clock {
    SubRip,
    WebVtt,
    Ass,
}

#[inline]
fn d2(a: u8, b: u8) -> Option<i64> {
    (a.is_ascii_digit() && b.is_ascii_digit())
        .then(|| i64::from(a - b'0') * 10 + i64::from(b - b'0'))
}

#[inline]
fn d3(a: u8, b: u8, c: u8) -> Option<i64> {
    c.is_ascii_digit()
        .then(|| d2(a, b).map(|hi| hi * 10 + i64::from(c - b'0')))?
}

pub(super) fn timestamp(raw: &str, kind: Clock) -> Option<i64> {
    let (h, m, s, ms) = match (raw.as_bytes(), kind) {
        (&[h1, h0, b':', m1, m0, b':', s1, s0, b',' | b'.', f2, f1, f0], Clock::SubRip) => {
            (d2(h1, h0)?, d2(m1, m0)?, d2(s1, s0)?, d3(f2, f1, f0)?)
        }
        (&[h1, h0, b':', m1, m0, b':', s1, s0, b'.', f2, f1, f0], Clock::WebVtt) => {
            (d2(h1, h0)?, d2(m1, m0)?, d2(s1, s0)?, d3(f2, f1, f0)?)
        }
        (&[m1, m0, b':', s1, s0, b'.', f2, f1, f0], Clock::WebVtt) => {
            (0, d2(m1, m0)?, d2(s1, s0)?, d3(f2, f1, f0)?)
        }
        (&[h0, b':', m1, m0, b':', s1, s0, b'.', f1, f0], Clock::Ass) if h0.is_ascii_digit() => (
            i64::from(h0 - b'0'),
            d2(m1, m0)?,
            d2(s1, s0)?,
            d2(f1, f0)? * 10,
        ),
        (&[h1, h0, b':', m1, m0, b':', s1, s0, b'.', f1, f0], Clock::Ass) => {
            (d2(h1, h0)?, d2(m1, m0)?, d2(s1, s0)?, d2(f1, f0)? * 10)
        }
        _ => return None,
    };
    (m < 60 && s < 60).then_some(((h * 60 + m) * 60 + s) * 1000 + ms)
}

fn is_subtitle_tag(tag: &str, vtt: bool) -> bool {
    if vtt && timestamp(tag, Clock::WebVtt).is_some() {
        return true;
    }
    let (closing, rest) = tag.strip_prefix('/').map_or((false, tag), |r| (true, r));
    let n = rest.bytes().take_while(u8::is_ascii_alphanumeric).count();
    if n == 0 || !rest.as_bytes()[0].is_ascii_alphabetic() {
        return false;
    }
    let (name, tail) = rest.split_at(n);
    let trimmed = tail.trim_ascii();
    if closing {
        return trimmed.is_empty();
    }
    trimmed.is_empty()
        || trimmed == "/"
        || (tail.starts_with('.') && !tail.contains(['<', '>']))
        || (tail.as_bytes()[0].is_ascii_whitespace()
            && (tail.contains('=')
                || ["v", "lang", "font", "c", "span"]
                    .iter()
                    .any(|k| name.eq_ignore_ascii_case(k))))
}

#[inline]
fn parse_timing(line: &str, vtt: bool, clock: Clock) -> Option<(i64, i64)> {
    if !vtt && line.len() == 29 && &line.as_bytes()[12..17] == b" --> " {
        return Some((
            timestamp(&line[..12], clock)?,
            timestamp(&line[17..29], clock)?,
        ));
    }
    let (start, rest) = line.split_once("-->")?;
    Some((
        timestamp(start.trim_ascii(), clock)?,
        timestamp(rest.split_ascii_whitespace().next()?, clock)?,
    ))
}

fn timed_blocks(text: &str, vtt: bool, arena: &mut Arena) -> Option<(Vec<Cue>, bool)> {
    let mut complete = true;
    let mut lines = text.trim().lines().map(fast_trim);
    let mut cues = Vec::with_capacity((text.len() / 36).min(MAX_CUES));
    let mut body = String::new();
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
        let (start, end) = match parse_timing(timing, vtt, clock) {
            Some(pair) => pair,
            None if !timing.contains("-->") => {
                if !vtt && !timing.bytes().all(|b| b.is_ascii_digit()) {
                    return None;
                }
                timing = lines.next()?;
                parse_timing(timing, vtt, clock)?
            }
            None => return None,
        };
        if start >= end || cues.len() >= MAX_CUES {
            return None;
        }
        let Some(first) = lines.next() else {
            return Some((cues, complete));
        };
        if first.is_empty() {
            continue;
        }
        let second = lines.next();
        if second.is_none_or(str::is_empty) && !first.as_bytes().contains(&b'<') {
            complete &= fast_trim(first).len() <= MAX_DISPLAY;
            push(&mut cues, arena, start, end, first)?;
            continue;
        }
        body.clear();
        let mut cur = Some(first);
        let mut queued = second;
        while let Some(line) = cur.filter(|l| !l.is_empty()) {
            if body.len() >= MAX_DISPLAY {
                complete = false;
            } else {
                if !body.is_empty() {
                    body.push('\n');
                }
                if !line.as_bytes().contains(&b'<') {
                    body.push_str(line);
                } else {
                    for piece in line.split_inclusive('>') {
                        if let Some((plain, tag)) =
                            piece.strip_suffix('>').and_then(|s| s.rsplit_once('<'))
                            && is_subtitle_tag(tag, vtt)
                        {
                            body.push_str(plain);
                        } else {
                            body.push_str(piece);
                        }
                    }
                }
            }
            cur = queued.take().or_else(|| lines.next());
        }
        complete &= body.trim().len() <= MAX_DISPLAY;
        push(&mut cues, arena, start, end, &body)?;
    }
    Some((cues, complete))
}
