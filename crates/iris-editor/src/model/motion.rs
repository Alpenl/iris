//! Caret moves that need only the text. Moves between rows live in the view.
use super::{Model, Selection};
use icu_segmenter::{WordSegmenter, WordSegmenterBorrowed, options::WordBreakInvariantOptions};
use std::{ops::Range, sync::LazyLock};
use unicode_segmentation::{GraphemeCursor, UnicodeSegmentation};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Motion {
    Left,
    Right,
    WordLeft,
    WordRight,
    Start,
    End,
}

static WORD_SEGMENTER: LazyLock<WordSegmenterBorrowed<'static>> =
    LazyLock::new(|| WordSegmenter::new_dictionary(WordBreakInvariantOptions::default()));

fn words(text: &str) -> impl Iterator<Item = (usize, &str)> {
    let mut breaks = WORD_SEGMENTER.segment_str(text);
    let mut prev = breaks.next().unwrap_or(0);
    std::iter::from_fn(move || {
        let next = breaks.next()?;
        let start = std::mem::replace(&mut prev, next);
        Some((start, &text[start..next]))
    })
}

fn is_ws(b: &u8) -> bool {
    matches!(b, b' ' | b'\t')
}

impl Model {
    /// Move every caret. Without `extend`, a selection collapses first.
    pub fn go(&mut self, motion: Motion, extend: bool) {
        let mut sels = Vec::with_capacity(self.selections.len());
        for s in &self.selections {
            let head = match motion {
                Motion::Left if !extend && !s.is_empty() => s.range().start,
                Motion::Right if !extend && !s.is_empty() => s.range().end,
                _ => self.target(s.head, motion),
            };
            sels.push(Selection::new(if extend { s.anchor } else { head }, head));
        }
        self.select(sels, self.primary);
    }

    pub fn target(&self, at: usize, motion: Motion) -> usize {
        let to = match motion {
            Motion::Left => self.previous_grapheme(at),
            Motion::Right => self.next_grapheme(at),
            Motion::WordLeft => self.previous_word(at),
            Motion::WordRight => self.next_word(at),
            Motion::Start => 0,
            Motion::End => self.text.len(),
        };
        self.clear(to, to < at)
    }

    /// Step out of a concealed link, to its start with `back`.
    pub fn clear(&self, at: usize, back: bool) -> usize {
        let at = self.boundary(at);
        self.atoms(self.line_of(at))
            .into_iter()
            .find(|a| a.range.start < at && at < a.range.end)
            .map_or(at, |a| if back { a.range.start } else { a.range.end })
    }

    pub fn previous_grapheme(&self, at: usize) -> usize {
        let at = self.boundary(at);
        let line = self.line_range(self.line_of(at));
        if at <= line.start {
            return at.saturating_sub(1);
        }
        let s = &self.text[line.start..at];
        let b = s.as_bytes();
        if b.len() >= 2 && b[b.len() - 1] < 0x80 && b[b.len() - 2] < 0x80 {
            return at - 1;
        }
        let mut cur = GraphemeCursor::new(s.len(), s.len(), true);
        line.start + cur.prev_boundary(s, 0).ok().flatten().unwrap_or(0)
    }

    pub fn next_grapheme(&self, at: usize) -> usize {
        let at = self.boundary(at);
        let line = self.line_range(self.line_of(at));
        if at >= line.end {
            return (at + 1).min(self.text.len());
        }
        let s = &self.text[at..line.end];
        let b = s.as_bytes();
        if b.len() >= 2 && b[0] < 0x80 && b[1] < 0x80 {
            return at + 1;
        }
        at + s.graphemes(true).next().map_or(0, str::len)
    }

    /// Start of the grapheme that holds `at`.
    pub fn snap(&self, at: usize) -> usize {
        let at = self.boundary(at);
        let line = self.line_range(self.line_of(at));
        if at <= line.start || at >= line.end {
            return at;
        }
        let (s, rel) = (&self.text[line.clone()], at - line.start);
        if s.as_bytes()[rel] < 0x80 && s.as_bytes()[rel - 1] < 0x80 {
            return at;
        }
        let mut cur = GraphemeCursor::new(rel, s.len(), true);
        if cur.is_boundary(s, 0).unwrap_or(true) {
            at
        } else {
            line.start + cur.prev_boundary(s, 0).ok().flatten().unwrap_or(0)
        }
    }

    fn previous_word(&self, at: usize) -> usize {
        let at = self.boundary(at);
        let line = self.line_range(self.line_of(at));
        if at <= line.start {
            return at.saturating_sub(1);
        }
        let prefix = self.text[line.start..at].trim_end();
        if prefix.is_empty() {
            return line.start;
        }
        let win = prefix
            .as_bytes()
            .iter()
            .rposition(is_ws)
            .map_or(0, |i| i + 1);
        let hit = words(&prefix[win..])
            .filter(|(_, w)| !w.trim().is_empty())
            .last();
        line.start + win + hit.map_or(0, |(i, _)| i)
    }

    fn next_word(&self, at: usize) -> usize {
        let at = self.boundary(at);
        let line = self.line_range(self.line_of(at));
        if at >= line.end {
            return (at + 1).min(self.text.len());
        }
        let rest = &self.text[at..line.end];
        let trim = rest.trim_start();
        if trim.is_empty() {
            return line.end;
        }
        let end = trim.as_bytes().iter().position(is_ws).unwrap_or(trim.len());
        let hit = words(&trim[..end]).find(|(_, w)| !w.trim().is_empty());
        hit.map_or(line.end, |(i, w)| {
            at + rest.len() - trim.len() + i + w.len()
        })
    }

    /// The word around an offset. Concealed links stay whole; punctuation counts as fallback.
    pub fn word_at(&self, at: usize) -> Range<usize> {
        let at = self.boundary(at);
        let line_ix = self.line_of(at);
        let next_w = self.text[at..]
            .chars()
            .next()
            .is_some_and(char::is_alphanumeric);
        let in_atom = |a: &super::Atom| {
            (a.range.start <= at && at < a.range.end) || (a.range.end == at && !next_w)
        };
        if let Some(a) = self.atoms(line_ix).into_iter().find(in_atom) {
            return a.range;
        }
        let line = self.line_range(line_ix);
        let (s, rel) = (&self.text[line.clone()], at - line.start);
        let b = s.as_bytes();
        let trimmed = s[..rel].trim_end_matches([' ', '\t']).len();
        let ws = b[..trimmed].iter().rposition(is_ws).map_or(0, |i| i + 1);
        let tail = rel + b[rel..].iter().take_while(|x| is_ws(x)).count();
        let we = b[tail..]
            .iter()
            .position(is_ws)
            .map_or(s.len(), |i| tail + i);
        let (base, is_word) = (line.start + ws, |p: &str| {
            p.chars().any(char::is_alphanumeric)
        });
        let mut fallback = at..at;
        for (i, w) in words(&s[ws..we]) {
            let r = base + i..base + i + w.len();
            if r.start <= at && at < r.end {
                return if is_word(w) || fallback.is_empty() {
                    r
                } else {
                    fallback
                };
            }
            if r.end == at && is_word(w) {
                fallback = r;
            } else if r.start > at {
                break;
            }
        }
        fallback
    }
}
