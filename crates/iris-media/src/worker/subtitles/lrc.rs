//! Local timed lyrics share the subtitle clock and its selection rules.
use super::{Cue, MAX_CUES, push};
use std::collections::BTreeMap;

pub(super) const MAX_LYRICS_BYTES: usize = 1 << 20;
const MIN_INTERLUDE_MS: i64 = 5_000;

/// Plain mm:ss, mm:ss.xx and mm:ss:xx. Retain millisecond precision.
fn time(raw: &str) -> Option<i64> {
    fn number(raw: &str, width: usize) -> Option<i64> {
        if raw.len() > width || !raw.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        raw.parse().ok()
    }
    let (minutes, rest) = raw.trim().split_once(':')?;
    let (seconds, millis) = match rest.split_once(['.', ',', ':']) {
        Some((seconds, decimal)) => {
            let fraction = number(decimal, 6)?;
            (seconds, 1000 * fraction / 10i64.pow(decimal.len() as u32))
        }
        None => (rest, 0),
    };
    let seconds = number(seconds, 2)?;
    if seconds >= 60 {
        return None;
    }
    Some((60 * number(minutes, 4)? + seconds) * 1000 + millis)
}

/// Keep section labels and literal punctuation. A word-level timing tag
/// cannot consume following text if its closing bracket is missing.
fn remove_times(mut text: &str) -> String {
    let mut plain = String::new();
    while let Some((i, ch)) = text.match_indices(['<', '[']).next() {
        plain.push_str(&text[..i]);
        text = &text[i + 1..];
        let close = if ch == "<" { '>' } else { ']' };
        if let Some(end) = text.find(['[', '<', close])
            && text[end..].starts_with(close)
            && time(&text[..end]).is_some()
        {
            text = &text[end + 1..];
        } else {
            plain.push_str(ch);
        }
    }
    plain.push_str(text);
    plain
}

pub(super) fn lyrics(text: &str) -> Option<Vec<Cue>> {
    if text.len() > MAX_LYRICS_BYTES {
        return None;
    }
    let mut budget = MAX_LYRICS_BYTES;
    let mut offset = 0i32;
    let mut times = Vec::new();
    let mut verses: BTreeMap<i64, String> = BTreeMap::new();
    let mut count = 0;
    for line in text.lines().map(str::trim).filter(|line| !line.is_empty()) {
        times.clear();
        let mut body = line;
        while let Some((tag, rest)) = body.strip_prefix('[').and_then(|s| s.split_once(']')) {
            if let Some(start) = time(tag) {
                count += 1;
                if count > MAX_CUES {
                    return None;
                }
                times.push(start);
                body = rest.trim_start();
            } else {
                if times.is_empty()
                    && let Some((name, value)) = tag.split_once(':')
                    && name.trim().eq_ignore_ascii_case("offset")
                {
                    offset = value.trim().parse().ok()?;
                }
                break;
            }
        }
        if times.is_empty() {
            continue;
        }
        let words = remove_times(body);
        let words = words.trim();
        for &start in &times {
            let target = verses.entry(start).or_default();
            if !words.is_empty() {
                let separator = !target.is_empty();
                budget = budget.checked_sub(words.len() + usize::from(separator))?;
                if separator {
                    target.push('\n');
                }
                target.push_str(words);
            }
        }
    }
    // Positive LRC offsets advance the words, independently of user delay.
    let mut cues = Vec::new();
    let mut lines = verses.into_iter().peekable();
    let mut current: Option<(i64, String)> = None;
    while let Some((start, words)) = lines.next() {
        if words.is_empty()
            && lines
                .peek()
                .is_some_and(|(next, _)| next - start < MIN_INTERLUDE_MS)
        {
            continue;
        }
        // Do not collapse early lines into zero before applying user delay.
        let at = start - i64::from(offset);
        if let Some((prev, last)) = current.take()
            && prev < at
        {
            push(&mut cues, prev, at, &last)?;
        }
        if !words.is_empty() {
            current = Some((at, words));
        }
    }
    if let Some((start, last)) = current {
        push(&mut cues, start, i64::MAX, &last)?;
    }
    Some(cues)
}
