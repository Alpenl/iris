//! Bounded LRC decoding and timeline selection.

use std::borrow::Cow;
use std::path::PathBuf;

use encoding_rs::{BIG5, GB18030};

pub const MAX_LYRICS_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_LYRICS_LINES: usize = 4_096;
pub const MAX_LYRICS_LINE_CHARS: usize = 2_048;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LyricGroup {
    pub time_ms: u64,
    pub text: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LyricsContent {
    Synced(Vec<LyricGroup>),
    Plain(Vec<String>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LyricsSource {
    Sidecar(PathBuf),
    EmbeddedSynced,
    EmbeddedUnsync,
    UserSelected(PathBuf),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AudioLyrics {
    pub source: LyricsSource,
    pub content: LyricsContent,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LyricsError {
    TooLarge,
    InvalidEncoding,
    Empty,
}

pub fn parse_lrc_bytes(bytes: &[u8]) -> Result<LyricsContent, LyricsError> {
    let text = decode_text(bytes)?;
    parse_lrc_text(&text)
}

pub fn parse_plain_bytes(bytes: &[u8]) -> Result<LyricsContent, LyricsError> {
    let text = decode_text(bytes)?;
    parse_plain_text(&text)
}

pub fn parse_lrc_text(text: &str) -> Result<LyricsContent, LyricsError> {
    validate_text(text)?;
    let lines = text.lines().collect::<Vec<_>>();
    if lines.len() > MAX_LYRICS_LINES {
        return Err(LyricsError::TooLarge);
    }
    let mut offset_ms = 0i64;
    for line in &lines {
        if let Some(offset) = parse_offset(line.trim()) {
            offset_ms = offset.clamp(-86_400_000, 86_400_000);
            break;
        }
    }

    let mut groups: Vec<LyricGroup> = Vec::new();
    let mut plain = Vec::new();
    let mut last_raw_ms: Option<u64> = None;
    for line in lines {
        let mut cursor = line.trim_start();
        let mut times = Vec::new();
        while let Some((time_ms, rest)) = parse_leading_time(cursor) {
            times.push(time_ms);
            cursor = rest;
        }
        if times.is_empty() {
            let trimmed = line.trim();
            if !trimmed.is_empty() && !is_metadata_tag(trimmed) {
                plain.push(trimmed.to_owned());
            }
            continue;
        }
        let text = cursor.trim();
        if text.is_empty() {
            continue;
        }
        for raw_ms in times {
            if last_raw_ms.is_some_and(|last| raw_ms < last) {
                continue;
            }
            last_raw_ms = Some(raw_ms);
            let shifted = (raw_ms as i128 + i128::from(offset_ms)).max(0) as u64;
            if let Some(group) = groups.last_mut().filter(|group| group.time_ms == shifted) {
                if !group.text.iter().any(|existing| existing == text) {
                    group.text.push(text.to_owned());
                }
            } else {
                groups.push(LyricGroup {
                    time_ms: shifted,
                    text: vec![text.to_owned()],
                });
            }
        }
    }

    if !groups.is_empty() {
        Ok(LyricsContent::Synced(groups))
    } else if !plain.is_empty() {
        Ok(LyricsContent::Plain(plain))
    } else {
        Err(LyricsError::Empty)
    }
}

pub fn parse_plain_text(text: &str) -> Result<LyricsContent, LyricsError> {
    validate_text(text)?;
    let mut lines = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if lines.len() == MAX_LYRICS_LINES {
            return Err(LyricsError::TooLarge);
        }
        lines.push(line.to_owned());
    }
    if lines.is_empty() {
        Err(LyricsError::Empty)
    } else {
        Ok(LyricsContent::Plain(lines))
    }
}

pub fn current_lyric_group(content: &LyricsContent, time_ms: u64) -> Option<usize> {
    let LyricsContent::Synced(groups) = content else {
        return None;
    };
    let after = groups.partition_point(|group| group.time_ms <= time_ms);
    after.checked_sub(1)
}

/// Returns the single line to display at `time_ms`: the first text row of the
/// current timestamp group. Plain lyrics never invent a timeline.
pub fn current_lyric_line(content: &LyricsContent, time_ms: u64) -> Option<&str> {
    let LyricsContent::Synced(groups) = content else {
        return None;
    };
    let group = current_lyric_group(content, time_ms)?;
    groups.get(group)?.text.first().map(String::as_str)
}

fn decode_text(bytes: &[u8]) -> Result<String, LyricsError> {
    if bytes.len() > MAX_LYRICS_BYTES {
        return Err(LyricsError::TooLarge);
    }
    let decoded = if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        std::str::from_utf8(rest)
            .map(Cow::Borrowed)
            .map_err(|_| LyricsError::InvalidEncoding)?
    } else if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        decode_utf16(rest, true)?
    } else if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        decode_utf16(rest, false)?
    } else if let Ok(text) = std::str::from_utf8(bytes) {
        Cow::Borrowed(text)
    } else {
        let gb = GB18030
            .decode_without_bom_handling_and_without_replacement(bytes)
            .filter(|text| validate_text(text).is_ok());
        let big5 = BIG5
            .decode_without_bom_handling_and_without_replacement(bytes)
            .filter(|text| validate_text(text).is_ok());
        match (gb, big5) {
            (Some(text), _) => text,
            (None, Some(text)) => text,
            (None, None) => return Err(LyricsError::InvalidEncoding),
        }
    };
    validate_text(&decoded)?;
    Ok(decoded.into_owned())
}

fn decode_utf16(bytes: &[u8], little_endian: bool) -> Result<Cow<'static, str>, LyricsError> {
    let mut units = Vec::with_capacity(bytes.len() / 2);
    let (chunks, remainder) = bytes.as_chunks::<2>();
    for chunk in chunks {
        units.push(if little_endian {
            u16::from_le_bytes([chunk[0], chunk[1]])
        } else {
            u16::from_be_bytes([chunk[0], chunk[1]])
        });
    }
    if !remainder.is_empty() {
        return Err(LyricsError::InvalidEncoding);
    }
    String::from_utf16(&units)
        .map(Cow::Owned)
        .map_err(|_| LyricsError::InvalidEncoding)
}

fn validate_text(text: &str) -> Result<(), LyricsError> {
    if text.chars().count() > MAX_LYRICS_BYTES {
        return Err(LyricsError::TooLarge);
    }
    if text.contains('\0')
        || text.contains('\u{FFFD}')
        || text
            .chars()
            .any(|ch| ('\u{E000}'..='\u{F8FF}').contains(&ch))
    {
        return Err(LyricsError::InvalidEncoding);
    }
    for line in text.lines() {
        if line.chars().count() > MAX_LYRICS_LINE_CHARS {
            return Err(LyricsError::TooLarge);
        }
    }
    if text
        .chars()
        .any(|ch| ch.is_control() && !matches!(ch, '\n' | '\r' | '\t'))
    {
        return Err(LyricsError::InvalidEncoding);
    }
    Ok(())
}

fn parse_offset(line: &str) -> Option<i64> {
    let inner = line.strip_prefix('[')?.strip_suffix(']')?.trim();
    let (key, value) = inner.split_once(':')?;
    if !key.trim().eq_ignore_ascii_case("offset") {
        return None;
    }
    value.trim().parse().ok()
}

fn is_metadata_tag(line: &str) -> bool {
    line.strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
        .is_some_and(|inner| inner.contains(':'))
}

fn parse_leading_time(input: &str) -> Option<(u64, &str)> {
    let rest = input.strip_prefix('[')?;
    let end = rest.find(']')?;
    let time = parse_time(&rest[..end])?;
    Some((time, &rest[end + 1..]))
}

fn parse_time(token: &str) -> Option<u64> {
    let (minutes, rest) = token.split_once(':')?;
    if minutes.is_empty() || !minutes.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let minutes: u64 = minutes.parse().ok()?;
    let (seconds, fraction) = match rest.split_once('.') {
        Some((seconds, fraction)) => (seconds, Some(fraction)),
        None => (rest, None),
    };
    if seconds.len() != 2 || !seconds.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let seconds: u64 = seconds.parse().ok()?;
    if seconds >= 60 {
        return None;
    }
    let fraction_ms = match fraction {
        None => 0,
        Some(fraction) if fraction.len() == 2 => fraction.parse::<u64>().ok()? * 10,
        Some(fraction) if fraction.len() == 3 => fraction.parse::<u64>().ok()?,
        Some(_) => return None,
    };
    minutes
        .checked_mul(60_000)?
        .checked_add(seconds.checked_mul(1_000)?)?
        .checked_add(fraction_ms)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn synced(text: &str) -> Vec<LyricGroup> {
        match parse_lrc_text(text).unwrap() {
            LyricsContent::Synced(groups) => groups,
            LyricsContent::Plain(_) => panic!("expected synced lyrics"),
        }
    }

    #[test]
    fn parses_centisecond_millisecond_multiple_labels_and_offset() {
        let groups = synced("[offset:+500]\n[ti:Song]\n[00:01.25][00:08.500]First\n[01:00]Last\n");
        assert_eq!(groups.len(), 3);
        assert_eq!(groups[0].time_ms, 1_750);
        assert_eq!(groups[1].time_ms, 9_000);
        assert_eq!(groups[2].time_ms, 60_500);
        assert_eq!(groups[1].text, vec!["First"]);
    }

    #[test]
    fn groups_same_timestamp_translations_and_ignores_backwards_rows() {
        let groups = synced(
            "[00:10.00]Original\n[00:10.00]译文\n[00:10.000]Translation\n[00:05.00]Backwards\n[00:20.00]Next\n",
        );
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].text, vec!["Original", "译文", "Translation"]);
        assert_eq!(groups[1].time_ms, 20_000);
    }

    #[test]
    fn pure_text_stays_plain_and_timeline_never_invents_progress() {
        let content = parse_lrc_text("[ti:Song]\nFirst line\nSecond line\n").unwrap();
        assert_eq!(
            content,
            LyricsContent::Plain(vec!["First line".into(), "Second line".into()])
        );
        assert_eq!(current_lyric_group(&content, 10_000), None);
    }

    #[test]
    fn current_line_is_last_group_not_after_position() {
        let content = parse_lrc_text("[00:01.00]One\n[00:03.00]Two\n[00:05.00]Three").unwrap();
        assert_eq!(current_lyric_group(&content, 0), None);
        assert_eq!(current_lyric_group(&content, 1_000), Some(0));
        assert_eq!(current_lyric_group(&content, 4_999), Some(1));
        assert_eq!(current_lyric_group(&content, 50_000), Some(2));
    }

    #[test]
    fn single_line_picks_the_first_row_of_the_current_group() {
        let content = parse_lrc_text("[00:10.00]Original\n[00:10.00]译文\n[00:20.00]Next").unwrap();
        assert_eq!(current_lyric_line(&content, 10_000), Some("Original"));
        assert_eq!(current_lyric_line(&content, 19_999), Some("Original"));
        assert_eq!(current_lyric_line(&content, 20_000), Some("Next"));
    }

    #[test]
    fn single_line_tracks_playback_position_across_pauses_and_seeks() {
        let content = parse_lrc_text("[00:01.00]One\n[00:03.00]Two\n[00:05.00]Three").unwrap();
        assert_eq!(current_lyric_line(&content, 0), None);
        assert_eq!(current_lyric_line(&content, 1_000), Some("One"));
        assert_eq!(current_lyric_line(&content, 2_999), Some("One"));
        assert_eq!(current_lyric_line(&content, 4_999), Some("Two"));
        // Jump past the end, then back before the first timestamp.
        assert_eq!(current_lyric_line(&content, 50_000), Some("Three"));
        assert_eq!(current_lyric_line(&content, 200), None);
    }

    #[test]
    fn single_line_is_absent_for_plain_lyrics_and_empty_groups() {
        let plain = parse_lrc_text("First line\nSecond line\n").unwrap();
        assert_eq!(current_lyric_line(&plain, 10_000), None);
        let empty = LyricsContent::Synced(Vec::new());
        assert_eq!(current_lyric_line(&empty, 0), None);
    }

    #[test]
    fn rejects_invalid_encoding_replacement_and_oversized_inputs() {
        assert_eq!(
            parse_lrc_bytes(&[0xFF, 0xFF, 0xFF]),
            Err(LyricsError::InvalidEncoding)
        );
        assert_eq!(
            parse_lrc_bytes("[00:01]bad\0text".as_bytes()),
            Err(LyricsError::InvalidEncoding)
        );
        let huge = vec![b'a'; MAX_LYRICS_BYTES + 1];
        assert_eq!(parse_lrc_bytes(&huge), Err(LyricsError::TooLarge));
        let long_line = "x".repeat(MAX_LYRICS_LINE_CHARS + 1);
        assert_eq!(parse_lrc_text(&long_line), Err(LyricsError::TooLarge));
    }

    #[test]
    fn decodes_bom_utf16_and_confirmed_legacy_chinese_samples() {
        let mut utf16 = vec![0xFF, 0xFE];
        for unit in "[00:01.00]你好".encode_utf16() {
            utf16.extend_from_slice(&unit.to_le_bytes());
        }
        assert_eq!(
            parse_lrc_bytes(&utf16).unwrap(),
            LyricsContent::Synced(vec![LyricGroup {
                time_ms: 1_000,
                text: vec!["你好".into()]
            }])
        );

        let gbk = [
            0x5B, 0x30, 0x30, 0x3A, 0x30, 0x31, 0x2E, 0x30, 0x30, 0x5D, 0xC4, 0xE3, 0xBA, 0xC3,
        ];
        assert_eq!(
            parse_lrc_bytes(&gbk).unwrap(),
            LyricsContent::Synced(vec![LyricGroup {
                time_ms: 1_000,
                text: vec!["你好".into()]
            }])
        );
        let big5 = [
            0x5B, 0x30, 0x30, 0x3A, 0x30, 0x31, 0x2E, 0x30, 0x30, 0x5D, 0xA7, 0x41, 0xA6, 0x6E,
        ];
        assert_eq!(
            parse_lrc_bytes(&big5).unwrap(),
            LyricsContent::Synced(vec![LyricGroup {
                time_ms: 1_000,
                text: vec!["你好".into()]
            }])
        );
    }
}
