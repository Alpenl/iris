//! Caret moves that need only the text. Moves between rows live in the view.
use super::{Model, Selection};
use icu_segmenter::{WordSegmenter, options::WordBreakInvariantOptions};
use std::ops::Range;
use unicode_segmentation::UnicodeSegmentation;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Motion {
    Left,
    Right,
    WordLeft,
    WordRight,
    Start,
    End,
}

/// Pieces between word breaks. Chinese and Japanese go through a dictionary,
/// so a double click picks a word instead of one character.
fn words(text: &str) -> impl Iterator<Item = (usize, &str)> {
    let segmenter = WordSegmenter::new_dictionary(WordBreakInvariantOptions::default());
    let breaks: Vec<usize> = segmenter.segment_str(text).collect();
    (1..breaks.len()).map(move |i| (breaks[i - 1], &text[breaks[i - 1]..breaks[i]]))
}

impl Model {
    /// Move every caret. Without `extend`, a selection collapses first.
    pub fn go(&mut self, motion: Motion, extend: bool) {
        let selections = self
            .selections()
            .iter()
            .map(|s| {
                let range = s.range();
                let head = match motion {
                    Motion::Left if !extend && !s.is_empty() => range.start,
                    Motion::Right if !extend && !s.is_empty() => range.end,
                    _ => self.target(s.head, motion),
                };
                Selection::new(if extend { s.anchor } else { head }, head)
            })
            .collect();
        self.select(selections, self.primary);
    }

    pub fn target(&self, at: usize, motion: Motion) -> usize {
        let to = match motion {
            Motion::Left => self.previous_grapheme(at),
            Motion::Right => self.next_grapheme(at),
            Motion::WordLeft => self.previous_word(at),
            Motion::WordRight => self.next_word(at),
            Motion::Start => 0,
            Motion::End => self.text().len(),
        };
        self.clear(to, to < at)
    }

    /// Step out of a concealed link, to its start with `back`.
    pub fn clear(&self, at: usize, back: bool) -> usize {
        self.atom_around(at)
            .map_or(at, |atom| if back { atom.start } else { atom.end })
    }

    pub fn previous_grapheme(&self, at: usize) -> usize {
        let line = self.line_range(self.line_of(at));
        if at == line.start {
            return at.saturating_sub(1);
        }
        self.text()[line.start..at]
            .grapheme_indices(true)
            .next_back()
            .map_or(line.start, |(i, _)| line.start + i)
    }

    pub fn next_grapheme(&self, at: usize) -> usize {
        let line = self.line_range(self.line_of(at));
        if at >= line.end {
            return (at + 1).min(self.text().len());
        }
        at + self.text()[at..line.end]
            .graphemes(true)
            .next()
            .map_or(0, str::len)
    }

    /// Start of the grapheme that holds `at`.
    pub fn snap(&self, at: usize) -> usize {
        let line = self.line_range(self.line_of(at));
        self.text()[line.clone()]
            .grapheme_indices(true)
            .map(|(i, _)| line.start + i)
            .take_while(|start| *start <= at)
            .last()
            .filter(|_| at < line.end)
            .unwrap_or(at)
    }

    fn previous_word(&self, at: usize) -> usize {
        let line = self.line_range(self.line_of(at));
        if at == line.start {
            return at.saturating_sub(1);
        }
        let mut found = line.start;
        for (i, word) in words(&self.text()[line.start..at]) {
            if !word.trim().is_empty() {
                found = line.start + i;
            }
        }
        found
    }

    fn next_word(&self, at: usize) -> usize {
        let line = self.line_range(self.line_of(at));
        if at == line.end {
            return (at + 1).min(self.text().len());
        }
        words(&self.text()[at..line.end])
            .find(|(_, word)| !word.trim().is_empty())
            .map_or(line.end, |(i, word)| at + i + word.len())
    }

    /// The word around an offset. Punctuation counts when nothing else is near.
    pub fn word_at(&self, at: usize) -> Range<usize> {
        if let Some(atom) = self.atom_around(at) {
            return atom;
        }
        let line = self.line_range(self.line_of(at));
        let is_word = |s: &str| s.chars().any(char::is_alphanumeric);
        let mut fallback = at..at;
        for (i, word) in words(&self.text()[line.clone()]) {
            let range = line.start + i..line.start + i + word.len();
            if range.start <= at && at < range.end {
                if is_word(word) || fallback.is_empty() {
                    return range;
                }
                return fallback;
            }
            if range.end == at && is_word(word) {
                fallback = range;
            }
        }
        fallback
    }
}
