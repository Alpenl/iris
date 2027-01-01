//! Find is restricted to the literal body of one already validated page.
//! The cursor has no copy of the query, the text or the guest's locator.
use iris_base::fs_util::new_file::checkpoint_digest;
use std::ops::Range;

const MAX_INDEXED_HITS: usize = 65_536;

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
        if self.start > self.end
            || source.start > source.end
            || self.start < source.start
            || self.end > source.end
        {
            return None;
        }
        let header = len.checked_sub(source.len())?;
        let start = header.checked_add(self.start - source.start)?;
        let end = header.checked_add(self.end - source.start)?;
        (end <= len).then_some(start..end)
    }

    pub fn in_literal_str(self, source: Range<usize>, literal: &str) -> Option<Range<usize>> {
        let range = self.in_literal(source, literal.len())?;
        (literal.is_char_boundary(range.start) && literal.is_char_boundary(range.end))
            .then_some(range)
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

/// Bounded sorted byte-offset index for O(log M) `FindNext` / `FindPrevious`
/// navigation across large multi-thousand-paragraph pages. Falls back to
/// constant-space `locate` if match count exceeds `MAX_INDEXED_HITS`.
pub(super) struct MatchIndex {
    query_digest: [u8; 32],
    query_len: usize,
    starts: Option<Vec<usize>>,
}

impl MatchIndex {
    pub(super) fn new(text: &str, query: &str) -> Option<Self> {
        if query.trim().is_empty() {
            return None;
        }
        let query_digest = checkpoint_digest(&[query.as_bytes()]);
        let mut starts = Vec::new();
        let mut overflow = false;
        for (byte, _) in text.match_indices(query) {
            if starts.len() == MAX_INDEXED_HITS {
                overflow = true;
                starts.clear();
                starts.shrink_to_fit();
                break;
            }
            starts.push(byte);
        }
        Some(Self {
            query_digest,
            query_len: query.len(),
            starts: (!overflow).then_some(starts),
        })
    }

    pub(super) fn matches_query(&self, query_digest: &[u8; 32]) -> bool {
        &self.query_digest == query_digest
    }

    pub(super) fn locate(&self, text: &str, query: &str, from: usize, backward: bool) -> Outcome {
        let Some(starts) = &self.starts else {
            return locate(text, query, from, backward);
        };
        let total = starts.len();
        if total == 0 {
            return Outcome::Missing;
        }
        let idx = starts.partition_point(|&byte| byte < from);
        let (start, ordinal, wrapped) = if backward {
            if idx > 0 {
                (starts[idx - 1], idx, false)
            } else {
                (starts[total - 1], total, true)
            }
        } else if idx < total {
            (starts[idx], idx + 1, false)
        } else {
            (starts[0], 1, true)
        };
        Outcome::Found(Hit {
            start,
            end: start + self.query_len,
            ordinal,
            total,
            wrapped,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hit(text: &str, query: &str, from: usize, backward: bool) -> Hit {
        let Outcome::Found(hit) = locate(text, query, from, backward) else {
            panic!("expected a match")
        };
        let idx = MatchIndex::new(text, query).unwrap();
        assert_eq!(idx.locate(text, query, from, backward), Outcome::Found(hit));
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
        let range = hit.in_literal_str(start..text.len(), &literal).unwrap();
        assert_eq!(literal.get(range.clone()), Some("🌸"));
        assert_eq!(range.start, literal.rfind('🌸').unwrap());
        assert_eq!(hit.in_literal(0..start, literal.len()), None);
        assert_eq!(hit.in_literal(0..text.len(), 1), None);
        // Non-char-boundary highlight offset in literal is safely rejected without panicking.
        assert_eq!(hit.in_literal_str(start..text.len() - 1, "🌸"), None);
    }
}
