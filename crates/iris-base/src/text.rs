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

#[cfg(test)]
mod tests {
    use super::{
        has_control_or_bidi, has_disallowed_multiline_char, is_bidi_format, is_control_or_bidi,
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
    }
}
