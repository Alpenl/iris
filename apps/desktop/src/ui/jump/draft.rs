//! UTF-8 internally, UTF-16 only at the OS text input boundary.
use std::ops::Range;
use unicode_segmentation::UnicodeSegmentation;

#[derive(Default)]
pub(crate) struct Draft {
    pub text: String,
    pub mark: Option<Range<usize>>,
    pub anchor: usize,
    pub caret: usize,
    pub error: Option<&'static str>,
    #[cfg(feature = "devtools")]
    pub revision: u32,
}

fn byte_at(text: &str, units: usize) -> usize {
    let mut remaining = units;
    for (index, ch) in text.char_indices() {
        if remaining < ch.len_utf16() {
            return index;
        }
        remaining -= ch.len_utf16();
    }
    text.len()
}

impl Draft {
    pub fn selection(&self) -> Range<usize> {
        self.caret.min(self.anchor)..self.caret.max(self.anchor)
    }

    pub fn bytes(&self, units: Range<usize>) -> Range<usize> {
        let start = byte_at(&self.text, units.start);
        start..byte_at(&self.text, units.end).max(start)
    }

    pub fn units(&self, bytes: Range<usize>) -> Range<usize> {
        let at = |i| self.text[..i].encode_utf16().count();
        at(bytes.start)..at(bytes.end)
    }

    pub fn set_selection(&mut self, range: Range<usize>) {
        self.anchor = range.start;
        self.caret = range.end;
    }

    pub fn edit(
        &mut self,
        units: Option<Range<usize>>,
        text: &str,
        composing: bool,
        selected: Option<Range<usize>>,
    ) {
        let target = units
            .map(|r| self.bytes(r))
            .or_else(|| self.mark.clone())
            .unwrap_or_else(|| self.selection());
        // Reject the entire paste. A truncated timestamp can be valid but wrong.
        if text.len() > 64 - (self.text.len() - target.len())
            || iris_base::text::has_control_or_bidi(text)
        {
            self.error = Some("请使用单行时间，最多 64 字节");
            return;
        }
        #[cfg(feature = "devtools")]
        {
            self.revision = self.revision.wrapping_add(1);
        }
        self.error = None;
        let start = target.start;
        let end = start + text.len();
        self.text.replace_range(target, text);
        self.mark = (composing && !text.is_empty()).then_some(start..end);
        self.set_selection(match selected {
            Some(range) => {
                let a = start + byte_at(text, range.start);
                a..(start + byte_at(text, range.end)).max(a)
            }
            None => end..end,
        });
    }

    pub fn navigate(&mut self, forward: bool, extend: bool, edge: bool) {
        let selection = self.selection();
        self.caret = if edge {
            if forward { self.text.len() } else { 0 }
        } else if !extend && !selection.is_empty() {
            if forward {
                selection.end
            } else {
                selection.start
            }
        } else if forward {
            self.text
                .grapheme_indices(true)
                .map(|(i, _)| i)
                .find(|i| *i > self.caret)
                .unwrap_or(self.text.len())
        } else {
            self.text
                .grapheme_indices(true)
                .rev()
                .map(|(i, _)| i)
                .find(|i| *i < self.caret)
                .unwrap_or(0)
        };
        if !extend {
            self.anchor = self.caret;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn composition_replaces_only_the_mark_and_cannot_split_a_surrogate_pair() {
        let mut input = Draft::default();
        input.edit(None, "1🕕3", false, None);
        assert_eq!(input.bytes(2..usize::MAX), 1..6);
        assert_eq!(input.bytes(Range { start: 6, end: 0 }), 6..6);
        input.edit(Some(1..3), "时间", true, Some(1..2));
        assert_eq!(input.text, "1时间3");
        assert_eq!(input.units(input.selection()), 2..3);
        assert_eq!(input.units(input.mark.clone().unwrap()), 1..3);
        input.edit(None, "2", false, None);
        assert_eq!(input.text, "123");
        assert_eq!(input.selection(), 2..2);
        assert_eq!(input.mark, None);
    }

    #[test]
    fn editing_is_atomic_bounded_and_respects_graphemes() {
        let mut input = Draft::default();
        input.edit(None, "1e\u{301}🕕", false, None);
        input.navigate(false, true, false);
        input.navigate(false, true, false);
        input.edit(None, "", false, None);
        assert_eq!(input.text, "1");
        for invalid in ["2\n3", "2\x003", "2\u{202e}3", &"0".repeat(64)] {
            input.edit(None, invalid, false, None);
            assert_eq!(input.text, "1");
            assert!(input.error.is_some());
        }
        input.edit(None, "0", false, None);
        assert!(input.error.is_none());
        assert_eq!(input.text, "10");
    }
}
