//! Portable media classification; never opens a native path.
use std::{cmp::Ordering, path::Path};
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Video,
    Photo,
    Audio,
}
pub fn kind_of(path: &Path) -> Option<Kind> {
    Some(
        match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
            "mp4" | "m4v" | "mkv" | "mov" | "webm" | "avi" | "ts" | "m2ts" | "flv" | "wmv"
            | "mpg" | "mpeg" => Kind::Video,
            "jpg" | "jpeg" | "png" | "apng" | "webp" | "gif" | "heic" | "heif" | "avif" | "tif"
            | "tiff" | "bmp" => Kind::Photo,
            "mp3" | "flac" | "wav" | "m4a" | "aac" | "ogg" | "opus" | "alac" | "aiff" | "wma" => {
                Kind::Audio
            }
            _ => return None,
        },
    )
}
pub fn is_subtitle(path: &Path) -> bool {
    path.extension().and_then(|s| s.to_str()).is_some_and(|s| {
        matches!(
            s.to_ascii_lowercase().as_str(),
            "srt" | "vtt" | "ass" | "ssa"
        )
    })
}
/// Compares file names the way people read them: runs of ASCII digits
/// compare by value (`ep2` before `ep10`), other characters compare
/// case-insensitively. Names that only differ in case or leading zeros
/// fall back to a plain comparison, so the order is total and stable.
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    fn number<'a>(s: &mut &'a str) -> &'a str {
        let end = s.bytes().take_while(u8::is_ascii_digit).count();
        let (digits, rest) = s.split_at(end);
        *s = rest;
        digits.trim_start_matches('0')
    }

    // Match the catalog search and local natural order, including final sigma.
    fn fold(c: char) -> std::char::ToLowercase {
        if c == 'ς' { 'σ' } else { c }.to_lowercase()
    }

    fn next_folded(s: &mut &str, lower: &mut std::char::ToLowercase) -> Option<char> {
        if lower.len() == 0 {
            let c = s.chars().next()?;
            *s = &s[c.len_utf8()..];
            *lower = fold(c);
        }
        lower.next()
    }

    let (mut ra, mut rb) = (a, b);
    while let (Some(c), Some(d)) = (ra.chars().next(), rb.chars().next()) {
        let ord = if c.is_ascii_digit() && d.is_ascii_digit() {
            let (m, n) = (number(&mut ra), number(&mut rb));
            m.len().cmp(&n.len()).then_with(|| m.cmp(n))
        } else {
            ra = &ra[c.len_utf8()..];
            rb = &rb[d.len_utf8()..];
            if c == d {
                continue;
            }
            // A single scalar such as İ can match several on the other side.
            let (mut x, mut y) = (fold(c), fold(d));
            let mut ord = x.next().cmp(&y.next());
            while ord.is_eq() && (x.len() != 0 || y.len() != 0) {
                ord = next_folded(&mut ra, &mut x).cmp(&next_folded(&mut rb, &mut y));
            }
            ord
        };
        if !ord.is_eq() {
            return ord;
        }
    }
    ra.len().cmp(&rb.len()).then_with(|| a.cmp(b))
}

#[test]
fn mixed_names_and_number_ties_form_a_total_order() {
    let ranked = [
        "",
        "0",
        "00",
        "002",
        "2",
        "10",
        "999999999999999999999",
        "1000000000000000000000",
        "i",
        "I2",
        "i02",
        "i\u{307}",
        "İ",
        "i\u{307}02",
        "İ2",
        "I\u{307}10",
        "K2",
        "k10",
        "Σ02",
        "σ2",
        "ς10",
        "第2集",
        "第10集",
    ];
    for (i, a) in ranked.iter().enumerate() {
        for (j, b) in ranked.iter().enumerate() {
            assert_eq!(natural_cmp(a, b), i.cmp(&j), "{a:?} vs {b:?}");
        }
    }
}
