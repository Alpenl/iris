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

/// Returns `true` if `ch` is a Unicode control, bidi formatting, or Unicode line/paragraph
/// separator (`U+2028` / `U+2029`) character unsafe in single-line fields.
#[inline]
pub const fn is_unsafe_line_char(ch: char) -> bool {
    is_control_or_bidi(ch) || matches!(ch, '\u{2028}' | '\u{2029}')
}

/// Returns `true` if `s` contains any character disallowed in single-line fields
/// (controls, bidi formatting, or Unicode line/paragraph separators).
#[inline]
pub fn has_unsafe_line_char(s: &str) -> bool {
    s.chars().any(is_unsafe_line_char)
}

/// Font family names in settings count Unicode scalar values, not UTF-8 bytes.
pub const MAX_FONT_NAME_CHARS: usize = 80;
/// Each scalar in a valid family name can require four bytes in UTF-8.
pub const MAX_FONT_NAME_BYTES: usize = MAX_FONT_NAME_CHARS * 4;

/// Validate the exact value used in preferences and the window's font model.
/// The internal alias prefix is reserved even for user-installed fonts.
pub fn valid_font_name(name: &str, allow_empty: bool) -> bool {
    if name.is_empty() {
        return allow_empty;
    }
    name.chars().count() <= MAX_FONT_NAME_CHARS
        && name.trim() == name
        && !has_unsafe_line_char(name)
        && !name
            .get(..4)
            .is_some_and(|p| p.eq_ignore_ascii_case("irf-"))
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

/// Overwrites `bytes` with zeroes using a compiler barrier so sensitive buffers
/// are scrubbed before deallocation.
#[inline]
pub fn zeroize_bytes(bytes: &mut [u8]) {
    bytes.fill(0);
    std::hint::black_box(bytes);
}

/// Scrubs and clears a heap-allocated `String` containing sensitive material.
#[inline]
pub fn zeroize_string(value: &mut String) {
    let mut bytes = std::mem::take(value).into_bytes();
    zeroize_bytes(&mut bytes);
}

/// Parses a canonical base-10 `u64` (non-empty ASCII digits, no `+`, no leading zeros except `"0"`).
#[inline]
pub fn parse_canonical_u64(s: &str) -> Option<u64> {
    (!s.is_empty()
        && (s.len() == 1 || !s.starts_with('0'))
        && s.bytes().all(|b| b.is_ascii_digit()))
    .then(|| s.parse().ok())
    .flatten()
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
        if ch.is_ascii() {
            out.push(ch.to_ascii_lowercase());
        } else if ch == '\u{03C2}' {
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
    mode: MatchMode,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MatchMode {
    Exact,
    Ascii { check_unicode: bool },
    Unicode,
}

impl MatchMode {
    // A case-invariant CJK or emoji prefix does not require folding entire
    // filenames. Of the non-ASCII scalars only İ and K lowercase into ASCII.
    fn for_lower(lower: &str) -> Self {
        if !lower.is_ascii()
            && lower
                .chars()
                .any(|c| !c.is_ascii() && (c.is_lowercase() || c == '\u{0307}'))
        {
            return Self::Unicode;
        }
        if !lower.as_bytes().iter().any(u8::is_ascii_alphabetic) {
            return Self::Exact;
        }
        Self::Ascii {
            check_unicode: lower.as_bytes().iter().any(|&b| matches!(b, b'i' | b'k')),
        }
    }

    #[inline]
    fn ascii_only(check_unicode: bool, text: &str) -> bool {
        !check_unicode || text.is_ascii() || (!text.contains('İ') && !text.contains('K'))
    }

    #[inline]
    fn matches(self, lower: &str, haystack: &str, scratch: &mut String) -> bool {
        match self {
            Self::Exact => return haystack.contains(lower),
            Self::Ascii { check_unicode } => {
                if find_ascii_ignore_case_raw(haystack.as_bytes(), lower.as_bytes()).is_some() {
                    return true;
                }
                if Self::ascii_only(check_unicode, haystack) {
                    return false;
                }
            }
            Self::Unicode if haystack.is_ascii() => return false,
            Self::Unicode if haystack.contains(lower) => return true,
            Self::Unicode => {}
        }
        fold_unicode_into(haystack, scratch);
        scratch.contains(lower)
    }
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
    pub fn from_lowercased(lower: String) -> Self {
        let lower = normalize_final_sigma(&lower).unwrap_or(lower);
        Self {
            mode: MatchMode::for_lower(&lower),
            lower,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.lower.is_empty()
    }

    /// Matches against `haystack` without a caller-provided scratch buffer.
    #[inline]
    pub fn matches(&self, haystack: &str) -> bool {
        self.matches_with_scratch(haystack, &mut String::new())
    }

    /// Matches against `haystack` using a caller-owned reusable `scratch` buffer.
    #[inline]
    pub fn matches_with_scratch(&self, haystack: &str, scratch: &mut String) -> bool {
        self.mode.matches(&self.lower, haystack, scratch)
    }

    /// Non-overlapping highlights in the original UTF-8 text. A partial match
    /// of a lowercase expansion (e.g. the i in İ) covers the source scalar.
    pub fn match_ranges(&self, text: &str) -> Vec<std::ops::Range<usize>> {
        if self.is_empty() {
            return Vec::new();
        }
        match self.mode {
            MatchMode::Exact => {
                return text
                    .match_indices(&self.lower)
                    .map(|(i, s)| i..i + s.len())
                    .collect();
            }
            MatchMode::Ascii { check_unicode } if MatchMode::ascii_only(check_unicode, text) => {
                let (mut ranges, bytes, needle, mut pos) =
                    (Vec::new(), text.as_bytes(), self.lower.as_bytes(), 0);
                while let Some(d) = find_ascii_ignore_case_raw(&bytes[pos..], needle) {
                    pos += d + needle.len();
                    ranges.push(pos - needle.len()..pos);
                }
                return ranges;
            }
            MatchMode::Unicode if text.is_ascii() => return Vec::new(),
            _ => {}
        }
        let mut folded = String::new();
        fold_unicode_into(text, &mut folded);
        // Walk the original text once in match order. Both lowercase sigma
        // forms have the same byte length, even when folded to one form.
        let (mut chars, mut source, mut end) = (text.char_indices(), 0..0, 0);
        let mut locate = |byte| {
            while end <= byte {
                let (start, c) = chars.next().expect("byte within folded text");
                source = start..start + c.len_utf8();
                end += c.to_lowercase().map(char::len_utf8).sum::<usize>();
            }
            source.clone()
        };
        let mut ranges: Vec<std::ops::Range<usize>> = Vec::new();
        for (i, s) in folded.match_indices(&self.lower) {
            let span = locate(i).start..locate(i + s.len() - 1).end;
            // Consecutive hits can share one expanded source character.
            if let Some(last) = ranges.last_mut()
                && span.start < last.end
            {
                last.end = span.end;
            } else {
                ranges.push(span);
            }
        }
        ranges
    }
}

/// Returns whether `haystack` contains `needle_lower` (already lowercased), avoiding UTF-8
/// decoding and heap allocations for ASCII needles while preserving Unicode case-folding
/// equivalence (including Greek final sigma `Σ` / `ς` / `σ`).
#[inline]
pub fn contains_lowercased_needle(haystack: &str, needle_lower: &str) -> bool {
    let normalized = normalize_final_sigma(needle_lower);
    let needle = normalized.as_deref().unwrap_or(needle_lower);
    MatchMode::for_lower(needle).matches(needle, haystack, &mut String::new())
}

fn normalize_final_sigma(lower: &str) -> Option<String> {
    (!lower.is_ascii() && lower.contains('ς')).then(|| lower.replace('ς', "σ"))
}

// Match one byte of the pattern at a time before comparing whole candidates.
// A failed comparison selects the next byte to look for: this skips repeated
// prefixes without allocating a lowercased copy, even with uncased UTF-8 bytes.
#[inline]
pub(crate) fn find_ascii_ignore_case_raw(haystack: &[u8], needle_lower: &[u8]) -> Option<usize> {
    let nlen = needle_lower.len();
    let last = haystack.len().checked_sub(nlen)?;
    let (mut start, Some(mut anchor)) = (0, nlen.checked_sub(1)) else {
        return Some(0);
    };
    while start <= last {
        let key = needle_lower[anchor];
        start += memchr::memchr2(
            key,
            key.to_ascii_uppercase(),
            &haystack[start + anchor..=last + anchor],
        )?;
        let Some(mismatch) = haystack[start..start + nlen]
            .iter()
            .zip(needle_lower)
            .position(|(a, b)| !a.eq_ignore_ascii_case(b))
        else {
            return Some(start);
        };
        anchor = mismatch;
        start += 1;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::{
        CaseInsensitiveNeedle, MAX_FONT_NAME_CHARS, contains_lowercased_needle,
        has_control_or_bidi, has_disallowed_multiline_char, hex_encode, is_bidi_format,
        is_control_or_bidi, is_disallowed_multiline_char, valid_font_name,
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
    fn valid_font_name_rejects_bidi_bom_and_line_separators_including_irf_bypass() {
        // Counterexamples: all 13 Bidi/BOM codepoints, BOM-prefixed `irf-` bypass,
        // Unicode line/paragraph separators, ASCII controls, reserved prefix, and outer whitespace.
        for ch in BIDI_CODEPOINTS {
            assert!(
                !valid_font_name(&format!("Inter{ch}Mono"), false),
                "expected valid_font_name to reject U+{:04X}",
                ch as u32
            );
            assert!(
                !valid_font_name(&format!("{ch}irf-u-012345"), false),
                "expected valid_font_name to reject leading U+{:04X} before irf-",
                ch as u32
            );
        }
        for bad in [
            "irf-u-012345",
            "IRF-custom",
            "Font\u{2028}Name",
            "Font\u{2029}Name",
            "Font\nName",
            "Font\x7fName",
            " Inter",
            "Inter ",
            &"字".repeat(MAX_FONT_NAME_CHARS + 1),
        ] {
            assert!(!valid_font_name(bad, false), "expected rejection: {bad:?}");
        }
        assert!(!valid_font_name("", false));

        // Normal controls.
        assert!(valid_font_name("", true));
        for ok in [
            "IBM Plex Mono",
            "思源黑体 CN",
            "Noto Sans Arabic",
            &"字".repeat(MAX_FONT_NAME_CHARS),
        ] {
            assert!(valid_font_name(ok, false), "expected acceptance: {ok:?}");
        }
    }

    #[test]
    fn highlights_keep_source_offsets_when_lowercase_changes_byte_lengths() {
        let text = "İKiK Σσς 音乐 İİ";
        let matched = |query| {
            CaseInsensitiveNeedle::new(query)
                .match_ranges(text)
                .into_iter()
                .map(|range| &text[range])
                .collect::<Vec<_>>()
        };
        assert_eq!(matched("i"), ["İ", "i", "İ", "İ"]);
        assert_eq!(matched("k"), ["K", "K"]);
        assert_eq!(matched("\u{0307}k"), ["İK"]);
        assert_eq!(
            CaseInsensitiveNeedle::new("\u{0307}i").match_ranges("İİİ"),
            std::iter::once(0..6).collect::<Vec<_>>()
        );
        assert_eq!(matched("ς"), ["Σ", "σ", "ς"]);
        assert_eq!(matched("音乐"), ["音乐"]);
        assert!(matched("").is_empty());
    }

    #[test]
    fn unicode_and_mixed_cjk_ascii_parity_matches_std_to_lowercase() {
        const HAYS: &str = "Hello World|电影_Episode_01.mkv|发布_İ_300K|xabbababABA|📷_A|İstanbul|300\u{212A} Kelvin|ΜΈΓΑΣ ΣΙΓΜΑ|ǅep|Straße|STRAẞE";
        const QS: &str = "|hello|EPISODE|电影_epi|发布_i|300k|_300k|ababa|📷_a|电影|i|k|i\u{0307}|ς|σ|ǆ|ß|missing";
        let mut scratch = String::new();
        for hay in HAYS.split('|') {
            let lowered_hay = hay.to_lowercase();
            for q in QS.split('|') {
                let lower_q = q.to_lowercase();
                let expected = lowered_hay.contains(&lower_q);
                let needle = CaseInsensitiveNeedle::new(q);
                assert_eq!(needle.matches(hay), expected, "hay={hay:?} q={q:?}");
                assert_eq!(
                    needle.matches_with_scratch(hay, &mut scratch),
                    expected,
                    "hay={hay:?} q={q:?}"
                );
                assert_eq!(
                    contains_lowercased_needle(hay, &lower_q),
                    expected,
                    "hay={hay:?} q={q:?}"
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

        // `match_ranges` ASCII fast-path inside mixed UTF-8/CJK text and Unicode fallback parity.
        let mixed = "笔记 TODO 一 todo 二";
        let ranges = CaseInsensitiveNeedle::new("todo").match_ranges(mixed);
        assert_eq!(
            ranges.iter().map(|r| &mixed[r.clone()]).collect::<Vec<_>>(),
            vec!["TODO", "todo"]
        );
        let dotted = "İstanbul kelvin K";
        let i_ranges = CaseInsensitiveNeedle::new("i").match_ranges(dotted);
        assert_eq!(
            i_ranges
                .iter()
                .map(|r| &dotted[r.clone()])
                .collect::<Vec<_>>(),
            vec!["İ", "i"]
        );
        let k_ranges = CaseInsensitiveNeedle::new("k").match_ranges(dotted);
        assert_eq!(
            k_ranges
                .iter()
                .map(|r| &dotted[r.clone()])
                .collect::<Vec<_>>(),
            vec!["k", "K"]
        );
    }
}
