//! Shared Unicode case-insensitive substring matching (`crates/iris-app/src/text_match.rs`).
//!
//! Single source of truth used by catalog filtering, plugin directory search, and UI
//! command-palette / settings search with exact parity against
//! `haystack.to_lowercase().contains(needle_lower)`.

/// Pre-processed lowercased search needle avoiding redundant per-item allocations.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CaseInsensitiveNeedle {
    lower: String,
    is_ascii: bool,
    may_fold_non_ascii: bool,
    has_foldable_non_ascii: bool,
}

impl CaseInsensitiveNeedle {
    /// Builds a matcher from an un-lowercased search query or token.
    pub fn new(raw: &str) -> Self {
        let lower = if raw.is_ascii() {
            raw.to_ascii_lowercase()
        } else {
            raw.to_lowercase()
        };
        Self::from_lowercased(lower)
    }

    /// Builds a matcher from an already-lowercased search needle.
    pub fn from_lowercased(lower: String) -> Self {
        let is_ascii = lower.is_ascii();
        let may_fold_non_ascii =
            is_ascii && lower.as_bytes().iter().any(|&b| b == b'i' || b == b'k');
        let has_foldable_non_ascii =
            !is_ascii && lower.chars().any(|c| c.is_lowercase() || c == '\u{0307}');
        Self {
            lower,
            is_ascii,
            may_fold_non_ascii,
            has_foldable_non_ascii,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.lower.is_empty()
    }

    /// Matches against `haystack` without a caller-provided scratch buffer.
    #[inline]
    pub fn matches(&self, haystack: &str) -> bool {
        contains_lowercased_impl(
            haystack,
            &self.lower,
            self.is_ascii,
            self.may_fold_non_ascii,
            self.has_foldable_non_ascii,
            None,
        )
    }

    /// Matches against `haystack` using a caller-owned reusable `scratch` buffer.
    #[inline]
    pub fn matches_with_scratch(&self, haystack: &str, scratch: &mut String) -> bool {
        contains_lowercased_impl(
            haystack,
            &self.lower,
            self.is_ascii,
            self.may_fold_non_ascii,
            self.has_foldable_non_ascii,
            Some(scratch),
        )
    }
}

/// Returns whether `haystack` contains `needle_lower` (already lowercased), avoiding UTF-8
/// decoding and heap allocations for ASCII needles while preserving exact Unicode parity with
/// `haystack.to_lowercase().contains(needle_lower)`.
#[inline]
pub fn contains_lowercased_needle(haystack: &str, needle_lower: &str) -> bool {
    let is_ascii = needle_lower.is_ascii();
    let may_fold_non_ascii = is_ascii
        && needle_lower
            .as_bytes()
            .iter()
            .any(|&b| b == b'i' || b == b'k');
    let has_foldable_non_ascii = !is_ascii
        && needle_lower
            .chars()
            .any(|c| c.is_lowercase() || c == '\u{0307}');
    contains_lowercased_impl(
        haystack,
        needle_lower,
        is_ascii,
        may_fold_non_ascii,
        has_foldable_non_ascii,
        None,
    )
}

fn contains_ascii_ignore_case_raw(haystack: &[u8], needle_lower: &[u8]) -> bool {
    let nlen = needle_lower.len();
    if nlen == 0 {
        return true;
    }
    if nlen > haystack.len() {
        return false;
    }
    let first = needle_lower[0];
    let first_upper = first.to_ascii_uppercase();
    let last = haystack.len() - nlen;
    let mut i = 0;
    while i <= last {
        let b = haystack[i];
        if (b == first || b == first_upper)
            && haystack[i..i + nlen].eq_ignore_ascii_case(needle_lower)
        {
            return true;
        }
        i += 1;
    }
    false
}

fn contains_lowercased_impl(
    haystack: &str,
    needle_lower: &str,
    is_ascii: bool,
    may_fold_non_ascii: bool,
    has_foldable_non_ascii: bool,
    scratch: Option<&mut String>,
) -> bool {
    if needle_lower.is_empty() {
        return true;
    }
    if is_ascii {
        if contains_ascii_ignore_case_raw(haystack.as_bytes(), needle_lower.as_bytes()) {
            return true;
        }
        // Only U+0130 ('İ' -> "i\u{0307}") and U+212A ('K' -> "k") lowercase from non-ASCII to ASCII.
        if haystack.is_ascii()
            || !may_fold_non_ascii
            || (!haystack.contains('\u{0130}') && !haystack.contains('\u{212A}'))
        {
            return false;
        }
    } else if haystack.is_ascii() {
        return false;
    } else if haystack.contains(needle_lower) {
        return true;
    } else if !has_foldable_non_ascii {
        // Pure CJK / symbol needles contain no lowercase scalars (and no U+0307 combining dot
        // emitted by `'İ'.to_lowercase()`), so lowercasing `haystack` cannot create a new match.
        return false;
    }

    if haystack.contains('\u{03A3}') {
        return haystack.to_lowercase().contains(needle_lower);
    }
    match scratch {
        Some(buf) => {
            buf.clear();
            for ch in haystack.chars() {
                for lc in ch.to_lowercase() {
                    buf.push(lc);
                }
            }
            buf.contains(needle_lower)
        }
        None => haystack.to_lowercase().contains(needle_lower),
    }
}

#[cfg(test)]
mod tests {
    use super::{CaseInsensitiveNeedle, contains_lowercased_needle};

    #[test]
    fn unicode_and_mixed_cjk_ascii_parity_matches_std_to_lowercase() {
        let haystacks = [
            "Hello World",
            "电影_Episode_01.mkv",
            "İstanbul",
            "300\u{212A} Kelvin",
            "ΜΈΓΑΣ ΣΙΓΜΑ",
            "ǅep",
            "Straße",
            "STRAẞE",
        ];
        let queries = [
            "",
            "hello",
            "EPISODE",
            "电影",
            "i",
            "k",
            "i\u{0307}",
            "ς",
            "σ",
            "ǆ",
            "ß",
            "missing",
        ];
        let mut scratch = String::new();
        for hay in haystacks {
            let lowered_hay = hay.to_lowercase();
            for q in queries {
                let lower_q = q.to_lowercase();
                let expected = lowered_hay.contains(&lower_q);
                let needle = CaseInsensitiveNeedle::new(q);
                assert_eq!(
                    needle.matches(hay),
                    expected,
                    "needle.matches mismatch for hay={hay:?} q={q:?}"
                );
                assert_eq!(
                    needle.matches_with_scratch(hay, &mut scratch),
                    expected,
                    "needle mismatch for hay={hay:?} q={q:?}"
                );
                assert_eq!(
                    contains_lowercased_needle(hay, &lower_q),
                    expected,
                    "direct mismatch for hay={hay:?} q={q:?}"
                );
            }
        }
    }

    #[test]
    fn exhaustive_unicode_folding_invariants_and_ligature_parity() {
        // Verify the two Unicode folding assumptions relied on by `contains_lowercased_impl`
        // across all 1,114,112 Unicode code points:
        // 1. Only U+0130 ('İ') and U+212A ('K') fold from non-ASCII (`>= U+0080`) to any ASCII scalar.
        // 2. Every character `ch` whose lowercase differs from `ch` yields scalars satisfying
        //    `lc.is_lowercase() || lc == '\u{0307}'`.
        for code in 0x80u32..=0x10FFFF {
            let Some(ch) = char::from_u32(code) else {
                continue;
            };
            let mut changed = false;
            let mut has_ascii = false;
            for (idx, lc) in ch.to_lowercase().enumerate() {
                if idx > 0 || lc != ch {
                    changed = true;
                }
                if lc.is_ascii() {
                    has_ascii = true;
                }
                if changed {
                    assert!(
                        lc.is_lowercase() || lc == '\u{0307}',
                        "U+{code:04X} ({ch:?}) lowercases to unexpected scalar U+{:04X}",
                        lc as u32
                    );
                }
            }
            if has_ascii {
                assert!(
                    matches!(ch, '\u{0130}' | '\u{212A}'),
                    "unexpected non-ASCII scalar lowercasing to ASCII: U+{code:04X} ({ch:?})"
                );
            }
        }

        // Verify ligatures (`ﬁ` U+FB01, `ﬂ` U+FB02) and ASCII fast-path zero-scratch usage.
        let mut scratch = String::with_capacity(0);
        for (hay, q) in [
            ("ﬁle_01.mkv", "FI"),
            ("ﬁle_01.mkv", "ﬁ"),
            ("FILE_01.MKV", "ﬁ"),
            ("ﬂow_ﬁeld", "ﬂow"),
            ("pure_ascii_take_42.mp4", "TAKE_42"),
        ] {
            let expected = hay.to_lowercase().contains(&q.to_lowercase());
            let needle = CaseInsensitiveNeedle::new(q);
            assert_eq!(needle.matches_with_scratch(hay, &mut scratch), expected);
            assert_eq!(contains_lowercased_needle(hay, &q.to_lowercase()), expected);
        }
        // Pure ASCII fast path must never allocate `scratch`.
        let mut zero_buf = String::new();
        let ascii_needle = CaseInsensitiveNeedle::new("TAKE-42-");
        assert!(ascii_needle.matches_with_scratch("take-42-999.mp4", &mut zero_buf));
        assert!(!ascii_needle.matches_with_scratch("take-00-0.mp4", &mut zero_buf));
        assert_eq!(zero_buf.capacity(), 0);
    }
}
