//! UTF-8 internally, UTF-16 only at the OS text input boundary.
use super::Purpose;
use iris_app::FeedbackPreview;
use std::ops::Range;
use unicode_segmentation::UnicodeSegmentation;

#[derive(Default)]
pub(crate) struct Draft {
    pub(super) purpose: Purpose,
    pub text: String,
    pub mark: Option<Range<usize>>,
    pub anchor: usize,
    pub caret: usize,
    pub error: Option<&'static str>,
    #[cfg(feature = "devtools")]
    pub revision: u32,
}

fn snap_char_floor(text: &str, index: usize) -> usize {
    let mut i = index.min(text.len());
    while i > 0 && !text.is_char_boundary(i) {
        i -= 1;
    }
    i
}

fn snap_char_ceil(text: &str, index: usize) -> usize {
    let mut i = index.min(text.len());
    while i < text.len() && !text.is_char_boundary(i) {
        i += 1;
    }
    i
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

// An edit may join characters on either side of the insertion point. Use the
// resulting line's boundaries, expanding a selection and moving a lone caret
// to the end of the joined grapheme. Keep the direction of a backward selection.
pub(super) fn grapheme_selection(text: &str, anchor: usize, caret: usize) -> (usize, usize) {
    let snap = |offset, other| {
        for (start, grapheme) in text.grapheme_indices(true) {
            let end = start + grapheme.len();
            if offset < end {
                return if offset == start || offset < other {
                    start
                } else {
                    end
                };
            }
        }
        text.len()
    };
    (snap(anchor, caret), snap(caret, anchor))
}

fn search_error(english: bool) -> &'static str {
    if english {
        "Enter a single line of up to 240 bytes."
    } else {
        "请输入单行搜索词，最多 240 字节"
    }
}

fn playlist_error(english: bool) -> &'static str {
    if english {
        "Use one line of up to 256 bytes."
    } else {
        "请输入单行名称，最多 256 字节。"
    }
}

impl Draft {
    /// A localized search label must not count as an edit or reset the IME.
    pub fn set_search_english(&mut self, english: bool) {
        if let Purpose::Search { english: current } = &mut self.purpose {
            *current = english;
            if self.error.is_some() {
                self.error = Some(search_error(english));
            }
        }
    }

    pub fn set_playlist_english(&mut self, english: bool) {
        if let Purpose::PlaylistName { english: current } = &mut self.purpose {
            *current = english;
            if self.error.is_some() {
                self.error = Some(playlist_error(english));
            }
        }
    }

    pub fn selection(&self) -> Range<usize> {
        self.caret.min(self.anchor)..self.caret.max(self.anchor)
    }

    pub fn bytes(&self, units: Range<usize>) -> Range<usize> {
        let start = byte_at(&self.text, units.start);
        start..byte_at(&self.text, units.end).max(start)
    }

    pub fn units(&self, bytes: Range<usize>) -> Range<usize> {
        let at = |i| {
            self.text[..snap_char_floor(&self.text, i)]
                .encode_utf16()
                .count()
        };
        let start = at(bytes.start);
        start..at(bytes.end).max(start)
    }

    pub fn set_selection(&mut self, range: Range<usize>) {
        // The IME can select a portion of a grapheme while composing.
        (self.anchor, self.caret) = if self.mark.is_some() {
            (range.start, range.end)
        } else {
            grapheme_selection(&self.text, range.start, range.end)
        };
    }

    pub fn unmark(&mut self) -> bool {
        if self.mark.take().is_none() {
            return false;
        }
        self.set_selection(self.anchor..self.caret);
        true
    }

    pub fn edit(
        &mut self,
        units: Option<Range<usize>>,
        text: &str,
        composing: bool,
        selected: Option<Range<usize>>,
    ) {
        let raw = units
            .map(|r| self.bytes(r))
            .or_else(|| self.mark.clone())
            .unwrap_or_else(|| self.selection());
        let start = snap_char_floor(&self.text, raw.start);
        let target = start..snap_char_ceil(&self.text, raw.end).max(start);
        let tr = |en, zh, e| if en { e } else { zh };
        let (limit, error) = match self.purpose {
            Purpose::Time => (64, "请使用单行时间，最多 64 字节"),
            Purpose::PlaylistName { english } => (256, playlist_error(english)),
            Purpose::Search { english } | Purpose::ViewerSearch { english } => {
                (240, search_error(english))
            }
            Purpose::FeedDraft { english } => (
                iris_app::feed::DRAFT_BYTES,
                tr(
                    english,
                    "请使用单行文字，最多 512 字节。",
                    "Use one line of up to 512 bytes.",
                ),
            ),
            Purpose::Source { english } => (
                240,
                tr(
                    english,
                    "请使用单行地址，最多 240 字节。",
                    "Use one line of up to 240 bytes.",
                ),
            ),
            Purpose::Feedback { .. } | Purpose::Study => (
                4 * FeedbackPreview::MAX_CHARS,
                tr(
                    matches!(self.purpose, Purpose::Feedback { english: true }),
                    "请使用单行文字，最多 4,000 字",
                    "Enter a single line of up to 4,000 characters.",
                ),
            ),
        };
        if self
            .text
            .len()
            .saturating_sub(target.len())
            .saturating_add(text.len())
            > limit
            || iris_base::text::has_control_or_bidi(text)
            || text.contains(['\u{2028}', '\u{2029}'])
        {
            self.error = Some(error);
            return;
        }
        if let Purpose::Source { english } = self.purpose
            && text.contains(['@', '?', '#'])
        {
            self.error = Some(tr(
                english,
                "地址不能包含账号、查询参数或片段。",
                "An address cannot contain an account, a query or a fragment.",
            ));
            return;
        }
        if matches!(
            self.purpose,
            Purpose::Feedback { .. } | Purpose::Study | Purpose::FeedDraft { .. }
        ) {
            let mut next = self.text.clone();
            next.replace_range(target.clone(), text);
            if next.chars().nth(FeedbackPreview::MAX_CHARS).is_some() {
                self.error = Some(error);
                return;
            }
            if next.graphemes(true).any(|g| g.len() > usize::from(u8::MAX)) {
                let en = matches!(
                    self.purpose,
                    Purpose::Feedback { english: true } | Purpose::FeedDraft { english: true }
                );
                self.error = Some(tr(
                    en,
                    "单个组合字符过长，请简化后重试",
                    "A combined character is too long. Simplify it and try again.",
                ));
                return;
            }
        }
        #[cfg(feature = "devtools")]
        {
            self.revision = self.revision.wrapping_add(1);
        }
        self.error = None;
        let end = start + text.len();
        self.text.replace_range(target, text);
        self.mark = (composing && !text.is_empty()).then_some(start..end);
        self.set_selection(match selected {
            Some(r) => {
                let a = start + byte_at(text, r.start);
                a..(start + byte_at(text, r.end)).max(a)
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
    fn single_line_fields_reject_overflow_without_losing_composition() {
        for (purpose, count) in [
            (Purpose::Feedback { english: true }, 4000),
            (Purpose::ViewerSearch { english: true }, 80),
            (Purpose::FeedDraft { english: true }, 170),
        ] {
            let mut draft = Draft {
                purpose,
                ..Draft::default()
            };
            let text = "甲".repeat(count);
            draft.edit(None, &text, true, Some(1..2));
            assert!(draft.error.is_none());
            let mark = draft.mark.clone();
            let selection = draft.selection();
            draft.edit(None, &"乙".repeat(count + 1), false, None);
            assert!(draft.error.is_some());
            assert_eq!(draft.text, text);
            assert_eq!(draft.mark, mark);
            assert_eq!(draft.selection(), selection);
        }
    }

    #[test]
    fn source_address_never_commits_embedded_credentials_or_queries() {
        let mut draft = Draft {
            purpose: Purpose::Source { english: false },
            ..Default::default()
        };
        let endpoint = "https://fixture.invalid/dav/";
        draft.edit(None, endpoint, false, None);
        draft.set_selection(0..endpoint.len());
        for bad in [
            "https://name:fixture@fixture.invalid/dav/",
            "https://fixture.invalid/?token=fixture",
            "https://fixture.invalid/#fixture",
        ] {
            draft.edit(None, bad, false, None);
            assert!(draft.error.is_some());
            assert_eq!(draft.text, endpoint);
            assert_eq!(draft.selection(), 0..endpoint.len());
        }
    }

    #[test]
    fn switching_language_keeps_the_playlist_name_composition_and_selection() {
        let mut draft = Draft {
            purpose: Purpose::PlaylistName { english: false },
            ..Draft::default()
        };
        draft.edit(None, "演出 🎙", true, Some(1..2));
        let selection = draft.selection();
        let mark = draft.mark.clone();
        draft.edit(None, &"x".repeat(257), false, None);
        for english in [true, false] {
            draft.set_playlist_english(english);
            assert!(
                matches!(draft.purpose,Purpose::PlaylistName{english:active} if active==english)
            );
            assert_eq!(draft.error, Some(playlist_error(english)));
            assert_eq!(draft.mark, mark);
            assert_eq!(draft.selection(), selection);
            assert_eq!(draft.text, "演出 🎙");
        }
        draft.edit(None, "曲目", false, None);
        draft.set_playlist_english(true);
        assert!(draft.error.is_none());
        assert_eq!(draft.text, "曲目");
    }

    #[test]
    fn search_locale_changes_keep_the_mark_selection_and_validation_state() {
        let mut draft = Draft {
            purpose: Purpose::Search { english: false },
            ..Draft::default()
        };
        draft.edit(None, "搜索", true, Some(1..2));
        let selection = draft.selection();
        let mark = draft.mark.clone();
        draft.set_search_english(true);
        draft.edit(None, "\n", false, None);
        assert_eq!(draft.error, Some(search_error(true)));
        draft.set_search_english(false);
        assert_eq!(draft.error, Some(search_error(false)));
        assert_eq!(draft.text, "搜索");
        assert_eq!(draft.selection(), selection);
        assert_eq!(draft.mark, mark);
        assert!(draft.unmark());
    }

    #[test]
    fn search_rejects_pasted_controls_and_keeps_the_original_query() {
        let mut draft = Draft {
            purpose: Purpose::Search { english: false },
            ..Draft::default()
        };
        draft.edit(None, "打开 Open", false, None);
        draft.set_selection(0..6);
        for bad in ["\n跳转", "bad\u{202e}", &"界".repeat(90)] {
            draft.edit(None, bad, false, None);
            assert_eq!(draft.text, "打开 Open");
            assert_eq!(draft.selection(), 0..6);
            assert!(draft.error.is_some());
        }
        draft.edit(None, "文件夹", false, None);
        assert_eq!(draft.text, "文件夹 Open");
        assert!(draft.error.is_none());
    }

    #[test]
    fn english_feedback_keeps_the_mark_and_selection_when_validation_fails() {
        let mut draft = Draft {
            purpose: Purpose::Feedback { english: true },
            ..Draft::default()
        };
        draft.edit(None, "预览 ⭐", true, Some(1..2));
        let mark = draft.mark.clone();
        let selection = draft.selection();
        for (invalid, expected) in [
            (
                "x".repeat(4001),
                "Enter a single line of up to 4,000 characters.",
            ),
            (
                "new\nline".into(),
                "Enter a single line of up to 4,000 characters.",
            ),
            (
                format!("e{}", "\u{301}".repeat(128)),
                "A combined character is too long. Simplify it and try again.",
            ),
        ] {
            draft.edit(None, &invalid, false, None);
            assert_eq!(draft.error, Some(expected));
            assert_eq!(draft.mark, mark);
            assert_eq!(draft.selection(), selection);
            assert_eq!(draft.text, "预览 ⭐");
        }
    }

    #[test]
    fn feedback_limits_whole_characters_and_keeps_the_previous_selection_on_failure() {
        let mut draft = Draft {
            purpose: Purpose::Feedback { english: false },
            ..Draft::default()
        };
        let full = "星".repeat(4_000);
        draft.edit(None, &full, false, None);
        assert_eq!(draft.text, full);
        draft.set_selection(0..3);
        for bad in [
            "星星",
            "8\n0",
            "\u{202e}",
            &format!("e{}", "\u{301}".repeat(128)),
        ] {
            draft.edit(None, bad, false, None);
            assert!(draft.error.is_some());
            assert_eq!(draft.text, full);
            assert_eq!(draft.selection(), 0..3);
        }
        draft.edit(None, "⭐", false, None);
        assert!(draft.error.is_none());
        assert!(draft.text.starts_with("⭐星"));
        assert_eq!(draft.text.chars().count(), 4_000);
    }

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
    fn a_single_line_edit_rejects_unicode_breaks_without_replacing_the_selection() {
        let mut draft = Draft::default();
        draft.edit(None, "02", false, None);
        draft.set_selection(0..2);
        for text in ["8\u{2028}", "\u{2029}8", "0\u{2028}8", "8\u{2029}"] {
            draft.edit(None, text, false, None);
            assert_eq!(draft.text, "02");
            assert_eq!(draft.selection(), 0..2);
            assert!(draft.error.is_some());
        }
    }

    #[test]
    fn an_edit_can_join_the_following_grapheme_without_splitting_it_on_backspace() {
        let mut draft = Draft::default();
        draft.edit(None, "\u{301}8", false, None);
        draft.set_selection(0..0);
        draft.edit(None, "e", false, None);
        assert_eq!(draft.selection(), 3..3);
        draft.navigate(false, true, false);
        draft.edit(None, "", false, None);
        assert_eq!(draft.text, "8");
    }

    #[test]
    fn only_marked_text_keeps_a_partial_grapheme_selection() {
        let mut draft = Draft::default();
        draft.edit(None, "e\u{301}8", true, Some(1..2));
        assert_eq!(draft.units(draft.selection()), 1..2);
        assert!(draft.unmark());
        assert_eq!(draft.selection(), 0..3);
        assert!(!draft.unmark());
        draft.set_selection(draft.bytes(1..2));
        assert_eq!(draft.selection(), 0..3);
        draft.set_selection(draft.bytes(0..1));
        assert_eq!(draft.selection(), 0..3);
        draft.set_selection(draft.bytes(1..1));
        assert_eq!(draft.selection(), 3..3);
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

    #[test]
    fn units_and_edit_never_underflow_or_split_utf8_boundaries() {
        let mut draft = Draft {
            text: "x".repeat(80),
            ..Draft::default()
        };
        // Pre-populated draft larger than Purpose::Time's 64-byte limit must reject cleanly without underflow.
        draft.edit(None, "1", false, None);
        assert!(draft.error.is_some());
        assert_eq!(draft.text.len(), 80);

        let mut utf8 = Draft::default();
        utf8.edit(None, "中🙂文", false, None);
        assert_eq!(utf8.units(1..999), 0..4);
        assert_eq!(utf8.units(Range { start: 8, end: 2 }), 3..3);
    }
}
