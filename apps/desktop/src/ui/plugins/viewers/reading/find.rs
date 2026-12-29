//! Find is restricted to the literal body of one already validated page.
//! The cursor has no copy of the query, the text or the guest's locator.
use std::ops::Range;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Hit {
    pub start: usize,
    pub end: usize,
    pub ordinal: usize,
    pub total: usize,
    pub wrapped: bool,
}

impl Hit {
    /// GPUI's styled text includes a host-supplied heading. Only translate
    /// a hit when the entire range is present in the displayed body.
    pub fn in_literal(self, source: Range<usize>, len: usize) -> Option<Range<usize>> {
        if self.start < source.start || self.end > source.end {
            return None;
        }
        let header = len.checked_sub(source.len())?;
        Some(header + (self.start - source.start)..header + (self.end - source.start))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Outcome {
    Empty,
    Missing,
    Found(Hit),
}

/// Exact, non-overlapping matches in original UTF-8 coordinates. Count all
/// matches but keep constant space even on a page of repeated characters.
pub(super) fn locate(text: &str, query: &str, from: usize, backward: bool) -> Outcome {
    if query.trim().is_empty() {
        return Outcome::Empty;
    }
    let mut total = 0;
    let mut chosen = None;
    let mut fallback = None;
    for (byte, _) in text.match_indices(query) {
        total += 1;
        if backward || fallback.is_none() {
            fallback = Some((byte, total));
        }
        if (backward && byte < from) || (!backward && chosen.is_none() && byte >= from) {
            chosen = Some((byte, total));
        }
    }
    let Some((start, ordinal)) = chosen.or(fallback) else {
        return Outcome::Missing;
    };
    Outcome::Found(Hit {
        start,
        end: start + query.len(),
        ordinal,
        total,
        wrapped: chosen.is_none(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hit(text: &str, query: &str, from: usize, backward: bool) -> Hit {
        let Outcome::Found(hit) = locate(text, query, from, backward) else {
            panic!("expected a match")
        };
        assert_eq!(text.get(hit.start..hit.end), Some(query));
        hit
    }

    #[test]
    fn repeats_inside_one_passage_and_wraps_in_both_directions() {
        let text = "起点\n云·云\n云";
        let first = hit(text, "云", 0, false);
        let second = hit(text, "云", first.end, false);
        assert_eq!((second.start, second.ordinal, second.total), (12, 2, 3));
        assert_eq!(hit(text, "云", second.start, true), first);
        let last = hit(text, "云", first.start, true);
        assert!(last.wrapped && last.ordinal == 3);
        let again = hit(text, "云", last.end, false);
        assert!(again.wrapped && again.start == first.start);
        let selected = hit(text, "云", second.start, false);
        assert_eq!(selected, second);
    }

    #[test]
    fn exact_literal_search_never_changes_bytes_or_matches_an_empty_term() {
        let text = "iI e\u{301} .* 🐚🐚";
        assert_eq!(locate(text, "", 0, false), Outcome::Empty);
        assert_eq!(locate(text, "　", 0, true), Outcome::Empty);
        assert_eq!(locate(text, "é", 0, true), Outcome::Missing);
        assert_eq!(hit(text, "I", 0, false).total, 1);
        assert_eq!(hit(text, ".*", 0, false).total, 1);
        assert_eq!(hit(text, "🐚", 0, true).ordinal, 2);
        assert_eq!(hit("aaa", "aa", 0, false).total, 1);
        assert_eq!(hit(&"a".repeat(32768), "a", 0, true).ordinal, 32768);
    }

    #[test]
    fn highlights_only_the_matching_body_after_the_display_prefix() {
        let text = "位置\n甲🌸乙";
        let hit = hit(text, "🌸", 0, false);
        let start = text.find('甲').unwrap();
        let literal = format!("🌸 title\n\n{}", &text[start..]);
        let range = hit.in_literal(start..text.len(), literal.len()).unwrap();
        assert_eq!(literal.get(range.clone()), Some("🌸"));
        assert_eq!(range.start, literal.rfind('🌸').unwrap());
        assert_eq!(hit.in_literal(0..start, literal.len()), None);
        assert_eq!(hit.in_literal(0..text.len(), 1), None);
    }
}
