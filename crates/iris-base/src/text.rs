//! Unified Unicode control and bidirectional formatting character checks.
//!
//! Shared across host networking, URL validation, configuration parsers, and
//! persistence stores so security policies never drift across crates.

/// Returns `true` if `ch` is a Unicode bidirectional formatting character or BOM
/// (`U+061C`, `U+200E..=U+200F`, `U+202A..=U+202E`, `U+2066..=U+2069`, `U+FEFF`).
#[inline]
pub const fn is_bidi_format(ch: char) -> bool {
    matches!(
        ch,
        '\u{061C}'
            | '\u{200E}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2066}'..='\u{2069}'
            | '\u{FEFF}'
    )
}

/// Returns `true` if `ch` is a Unicode control character or a bidi formatting character.
#[inline]
pub const fn is_control_or_bidi(ch: char) -> bool {
    ch.is_control() || is_bidi_format(ch)
}

/// Returns `true` if `s` contains any Unicode control or bidi formatting character.
#[inline]
pub fn has_control_or_bidi(s: &str) -> bool {
    s.chars().any(is_control_or_bidi)
}

/// Returns `true` if `ch` is disallowed in multiline text: any control character
/// other than `\n`, `\r`, and `\t`, or any Unicode bidi formatting character.
#[inline]
pub const fn is_disallowed_multiline_char(ch: char) -> bool {
    (ch.is_control() && !matches!(ch, '\n' | '\r' | '\t')) || is_bidi_format(ch)
}

/// Returns `true` if `s` contains any character disallowed in multiline text
/// (control characters other than `\n`, `\r`, `\t`, or any bidi formatting character).
#[inline]
pub fn has_disallowed_multiline_char(s: &str) -> bool {
    s.chars().any(is_disallowed_multiline_char)
}

/// Encodes `bytes` as lowercase hexadecimal in a single allocation.
pub fn hex_encode(bytes: &[u8]) -> String {
    const LUT: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(LUT[(b >> 4) as usize] as char);
        out.push(LUT[(b & 0x0f) as usize] as char);
    }
    out
}

#[inline]
fn fold_unicode_into(src: &str, out: &mut String) {
    out.clear();
    out.reserve(src.len());
    for ch in src.chars() {
        if ch == '\u{03C2}' {
            out.push('\u{03C3}');
        } else {
            out.extend(ch.to_lowercase());
        }
    }
}

/// Pre-processed case-folded search needle avoiding redundant per-item allocations.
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
            let mut folded = String::new();
            fold_unicode_into(raw, &mut folded);
            folded
        };
        Self::from_lowercased(lower)
    }

    /// Builds a matcher from an already-lowercased search needle.
    pub fn from_lowercased(mut lower: String) -> Self {
        let is_ascii = lower.is_ascii();
        if !is_ascii && lower.contains('\u{03C2}') {
            lower = lower.replace('\u{03C2}', "\u{03C3}");
        }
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
/// decoding and heap allocations for ASCII needles while preserving Unicode case-folding
/// equivalence (including Greek final sigma `Σ` / `ς` / `σ`).
#[inline]
pub fn contains_lowercased_needle(haystack: &str, needle_lower: &str) -> bool {
    let is_ascii = needle_lower.is_ascii();
    let normalized = if !is_ascii && needle_lower.contains('\u{03C2}') {
        std::borrow::Cow::Owned(needle_lower.replace('\u{03C2}', "\u{03C3}"))
    } else {
        std::borrow::Cow::Borrowed(needle_lower)
    };
    let may_fold_non_ascii = is_ascii
        && normalized
            .as_bytes()
            .iter()
            .any(|&b| b == b'i' || b == b'k');
    let has_foldable_non_ascii = !is_ascii
        && normalized
            .chars()
            .any(|c| c.is_lowercase() || c == '\u{0307}');
    contains_lowercased_impl(
        haystack,
        &normalized,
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

    match scratch {
        Some(buf) => {
            fold_unicode_into(haystack, buf);
            buf.contains(needle_lower)
        }
        None => {
            let mut buf = String::new();
            fold_unicode_into(haystack, &mut buf);
            buf.contains(needle_lower)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        CaseInsensitiveNeedle, contains_lowercased_needle, has_control_or_bidi,
        has_disallowed_multiline_char, hex_encode, is_bidi_format, is_control_or_bidi,
        is_disallowed_multiline_char,
    };

    const BIDI_CODEPOINTS: [char; 13] = [
        '\u{061C}', // ALM
        '\u{200E}', // LRM
        '\u{200F}', // RLM
        '\u{202A}', // LRE
        '\u{202B}', // RLE
        '\u{202C}', // PDF
        '\u{202D}', // LRO
        '\u{202E}', // RLO
        '\u{2066}', // LRI
        '\u{2067}', // RLI
        '\u{2068}', // FSI
        '\u{2069}', // PDI
        '\u{FEFF}', // BOM / ZWNBSP
    ];

    #[test]
    fn bidi_format_matches_exact_canonical_set() {
        for ch in BIDI_CODEPOINTS {
            assert!(is_bidi_format(ch), "expected U+{:04X} to match", ch as u32);
            assert!(is_control_or_bidi(ch));
            assert!(is_disallowed_multiline_char(ch));
            let s = format!("prefix{ch}suffix");
            assert!(has_control_or_bidi(&s));
            assert!(has_disallowed_multiline_char(&s));
        }

        // Adjacent non-bidi codepoints must remain allowed.
        for benign in [
            '\u{061B}', '\u{061D}', '\u{200D}', '\u{2010}', '\u{2029}', '\u{202F}', '\u{2065}',
            '\u{206A}', '\u{FEFE}', 'A', ' ', '中', '🎬',
        ] {
            assert!(
                !is_bidi_format(benign),
                "unexpected bidi match for U+{:04X}",
                benign as u32
            );
        }
    }

    #[test]
    fn single_line_and_multiline_control_policies_distinguish_whitespace_controls() {
        for ws in ['\n', '\r', '\t'] {
            assert!(is_control_or_bidi(ws));
            assert!(!is_disallowed_multiline_char(ws));
            let s = format!("a{ws}b");
            assert!(has_control_or_bidi(&s));
            assert!(!has_disallowed_multiline_char(&s));
        }

        for bad in ['\0', '\x07', '\x08', '\x1B', '\x7F', '\u{0085}', '\u{009B}'] {
            assert!(is_control_or_bidi(bad));
            assert!(is_disallowed_multiline_char(bad));
            let s = format!("a{bad}b");
            assert!(has_control_or_bidi(&s));
            assert!(has_disallowed_multiline_char(&s));
        }

        assert!(!has_control_or_bidi("Hello 世界 123"));
        assert!(!has_disallowed_multiline_char("line1\nline2\r\n\tindented"));
        assert_eq!(hex_encode(&[]), "");
        assert_eq!(hex_encode(&[0x00, 0x0f, 0xa5, 0xff]), "000fa5ff");
    }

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
    fn greek_final_sigma_matches_mutually_across_word_and_extension_boundaries() {
        let mut scratch = String::new();
        let word_forms = ["ΟΔΥΣΣΕΥΣ", "οδυσσευς", "οδυσσευσ"];
        let file_forms = ["ΟΔΥΣΣΕΥΣ.mkv", "οδυσσευς.mkv", "οδυσσευσ.mkv"];
        for q in word_forms {
            let needle = CaseInsensitiveNeedle::new(q);
            let from_std_lower = CaseInsensitiveNeedle::from_lowercased(q.to_lowercase());
            for hay in word_forms.into_iter().chain(file_forms) {
                assert!(needle.matches(hay), "q={q:?} hay={hay:?}");
                assert!(
                    needle.matches_with_scratch(hay, &mut scratch),
                    "scratch q={q:?} hay={hay:?}"
                );
                assert!(
                    from_std_lower.matches(hay),
                    "from_lower q={q:?} hay={hay:?}"
                );
                assert!(
                    contains_lowercased_needle(hay, &q.to_lowercase()),
                    "direct q={q:?} hay={hay:?}"
                );
            }
        }
        for q in file_forms {
            let needle = CaseInsensitiveNeedle::new(q);
            for hay in file_forms {
                assert!(needle.matches(hay), "file q={q:?} hay={hay:?}");
                assert!(
                    needle.matches_with_scratch(hay, &mut scratch),
                    "file scratch q={q:?} hay={hay:?}"
                );
                assert!(
                    contains_lowercased_needle(hay, &q.to_lowercase()),
                    "file direct q={q:?} hay={hay:?}"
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
