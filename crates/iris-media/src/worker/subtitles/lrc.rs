//! Local timed lyrics share the subtitle clock and its selection rules.
use super::{Arena, Cue, MAX_CUES, fast_trim, push};
use std::borrow::Cow;

pub(super) const MAX_LYRICS_BYTES: usize = 1 << 20;
const MIN_INTERLUDE_MS: i64 = 5_000;

/// Plain mm:ss, mm:ss.xx and mm:ss:xx. Retain millisecond precision.
fn time(raw: &str) -> Option<i64> {
    let number = |s: &[u8], width: usize| -> Option<i64> {
        (!s.is_empty() && s.len() <= width).then_some(())?;
        s.iter().try_fold(0i64, |n, &b| {
            b.is_ascii_digit().then(|| n * 10 + i64::from(b - b'0'))
        })
    };
    let bytes = fast_trim(raw).as_bytes();
    let colon = bytes.iter().position(|&b| b == b':')?;
    let (minutes, rest) = (number(&bytes[..colon], 4)?, &bytes[colon + 1..]);
    let (seconds, millis) = match rest.iter().position(|&b| matches!(b, b'.' | b',' | b':')) {
        Some(sep) => {
            let dec = &rest[sep + 1..];
            (
                &rest[..sep],
                1000 * number(dec, 6)? / 10i64.pow(dec.len() as u32),
            )
        }
        None => (rest, 0),
    };
    let seconds = number(seconds, 2)?;
    (seconds < 60).then_some((60 * minutes + seconds) * 1000 + millis)
}

/// Keep section labels and literal punctuation. A word-level timing tag
/// cannot consume following text if its closing bracket is missing.
fn remove_times(mut text: &str) -> Cow<'_, str> {
    if !text.as_bytes().contains(&b'<') && !text.as_bytes().contains(&b'[') {
        return Cow::Borrowed(fast_trim(text));
    }
    let mut plain = String::with_capacity(text.len());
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
    let trimmed = plain.trim();
    if trimmed.len() == plain.len() {
        Cow::Owned(plain)
    } else {
        Cow::Owned(trimmed.to_owned())
    }
}

pub(super) fn lyrics(text: &str, arena: &mut Arena) -> Option<Vec<Cue>> {
    if text.len() > MAX_LYRICS_BYTES {
        return None;
    }
    let (mut expand_budget, mut budget, mut offset, mut count) =
        (MAX_LYRICS_BYTES, MAX_LYRICS_BYTES, 0i32, 0usize);
    let mut times = Vec::with_capacity(4);
    let mut scratch = String::with_capacity(text.len() / 2);
    let mut entries: Vec<(i64, u32, u32)> = Vec::with_capacity((text.len() / 16).min(MAX_CUES));
    for line in text.lines().map(fast_trim).filter(|l| !l.is_empty()) {
        times.clear();
        let mut body = line;
        while let Some((tag, rest)) = body.strip_prefix('[').and_then(|s| s.split_once(']')) {
            if let Some(start) = time(tag) {
                count += 1;
                if count > MAX_CUES {
                    return None;
                }
                times.push(start);
                body = if rest
                    .as_bytes()
                    .first()
                    .is_some_and(|&c| (0x21..0x80).contains(&c))
                {
                    rest
                } else {
                    rest.trim_start()
                };
            } else {
                if times.is_empty()
                    && let Some((name, val)) = tag.split_once(':')
                    && name.trim().eq_ignore_ascii_case("offset")
                {
                    offset = val.trim().parse().ok()?;
                }
                break;
            }
        }
        if !times.is_empty() {
            let words = remove_times(body);
            let (off, len) = if words.is_empty() {
                (0, 0)
            } else {
                expand_budget =
                    expand_budget.checked_sub(words.len().saturating_mul(times.len()))?;
                let off = scratch.len() as u32;
                scratch.push_str(&words);
                (off, words.len() as u32)
            };
            for &start in &times {
                entries.push((start, off, len));
            }
        }
    }
    if entries.windows(2).any(|w| w[0].0 > w[1].0) {
        entries.sort_by_key(|&(start, _, _)| start);
    }

    let (mut cues, mut current, mut pending_start, mut i) = (
        Vec::with_capacity(entries.len()),
        String::new(),
        None::<i64>,
        0,
    );
    while i < entries.len() {
        let (start, group_start) = (entries[i].0, i);
        let mut has_words = false;
        while i < entries.len() && entries[i].0 == start {
            has_words |= entries[i].2 != 0;
            i += 1;
        }
        if !has_words
            && entries
                .get(i)
                .is_some_and(|&(next, _, _)| next - start < MIN_INTERLUDE_MS)
        {
            continue;
        }
        let at = start - i64::from(offset);
        if let Some(prev) = pending_start.take()
            && prev < at
        {
            push(&mut cues, arena, prev, at, &current)?;
        }
        current.clear();
        if has_words {
            for &(_, off, len) in &entries[group_start..i] {
                if len != 0 {
                    let w = &scratch[off as usize..(off + len) as usize];
                    let sep = !current.is_empty();
                    budget = budget.checked_sub(w.len() + usize::from(sep))?;
                    if sep {
                        current.push('\n');
                    }
                    current.push_str(w);
                }
            }
            pending_start = Some(at);
        }
    }
    if let Some(start) = pending_start {
        push(&mut cues, arena, start, i64::MAX, &current)?;
    }
    Some(cues)
}
