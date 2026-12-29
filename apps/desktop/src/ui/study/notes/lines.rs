//! Editing a single line must preserve all other bytes including CRLF,
//! time links and attachment markup. Never abbreviate a line before editing.
use std::ops::Range;

pub(super) fn count(text: &str) -> usize {
    text.lines().count()
}

fn range(text: &str, index: usize) -> Option<Range<usize>> {
    let mut start = 0;
    for (i, line) in text.split_inclusive('\n').enumerate() {
        if i == index {
            let content = line
                .strip_suffix("\r\n")
                .or_else(|| line.strip_suffix('\n'))
                .unwrap_or(line);
            return Some(start..start + content.len());
        }
        start += line.len();
    }
    None
}

pub(super) fn get(text: &str, index: usize) -> Option<&str> {
    text.get(range(text, index)?)
}

pub(super) fn replace(text: &mut String, index: usize, next: &str) -> bool {
    let Some(span) = range(text, index) else {
        return false;
    };
    if next.contains(['\n', '\r', '\u{2028}', '\u{2029}'])
        || next.chars().count() > 4000
        || text[span.clone()].chars().count() > 4000
    {
        return false;
    }
    text.replace_range(span, next);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unicode_edits_leave_all_other_bytes_and_endings_alone() {
        let mut body = "原作 🍀\r\n[时间](#t=1000)\r\n\r\n![帧](attachment:image)\n尾".to_owned();
        assert_eq!(count(&body), 5);
        assert_eq!(get(&body, 1), Some("[时间](#t=1000)"));
        assert_eq!(get(&body, 2), Some(""));
        assert!(replace(&mut body, 0, "👩‍🎓 新题"));
        assert!(replace(&mut body, 2, "> 字幕"));
        assert!(replace(&mut body, 4, "end"));
        assert_eq!(
            body,
            "👩‍🎓 新题\r\n[时间](#t=1000)\r\n> 字幕\r\n![帧](attachment:image)\nend"
        );
    }

    #[test]
    fn no_truncated_or_retargeted_edits() {
        let mut body = format!("{}\r\n尾行\n", "甲".repeat(4001));
        let original = body.clone();
        assert_eq!(count(&body), 2);
        for (i, value) in [
            (0, "unsafe"),
            (1, "换\n行"),
            (1, "a\u{2029}b"),
            (2, "失效"),
            (usize::MAX, "越界"),
        ] {
            assert!(!replace(&mut body, i, value));
        }
        assert_eq!(body, original);
        assert!(get("", 0).is_none());
        assert!(get("A\n", 1).is_none());
        assert_eq!(get("\r\n", 0), Some(""));
    }
}
