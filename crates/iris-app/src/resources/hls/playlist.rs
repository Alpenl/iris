use super::{MAX_MANIFEST_BYTES, MAX_SEGMENTS, Result};
use iris_base::text::has_control_or_bidi;
use iris_core::{
    history::valid_digest,
    resource::ReadError::{Denied, InvalidResponse as Invalid, LimitExceeded as Limit},
};
use std::time::Duration;

pub(super) struct Playlist {
    pub names: Vec<String>,
    pub duration: Duration,
}

/// Bounded sliding window for a live HLS playlist (no `#EXT-X-ENDLIST`).
pub(super) const MAX_LIVE_WINDOW_SEGMENTS: usize = 6;
pub(super) const MAX_LIVE_WINDOW_SECS: u64 = 120;

pub(super) struct LivePlaylist {
    pub sequence: u64,
    pub target_duration: Duration,
    pub names: Vec<String>,
    pub duration: Duration,
}

fn integer(text: &str) -> Result<u64> {
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
        return Err(Invalid);
    }
    text.parse().map_err(|_| Invalid)
}

// Parse integral microseconds. Exponents, signs, NaN and rounding a tiny
// interval down to zero must never affect approval or the declared budget.
fn interval(text: &str, target: u64, fractional: bool) -> Result<Duration> {
    let (duration, _) = text.split_once(',').ok_or(Invalid)?;
    let (seconds, micros) = match duration.split_once('.') {
        None => (integer(duration)?, 0),
        Some((whole, decimal)) if fractional && decimal.len() <= 6 => (
            integer(whole)?,
            integer(decimal)? * 10u64.pow(6 - decimal.len() as u32),
        ),
        Some(_) => return Err(Invalid),
    };
    if (seconds == 0 && micros == 0) || seconds > target || (seconds == target && micros >= 500_000)
    {
        return Err(Invalid);
    }
    Ok(Duration::new(seconds, micros as u32 * 1000))
}

pub(super) fn parse(bytes: &[u8]) -> Result<Playlist> {
    if bytes.len() > MAX_MANIFEST_BYTES {
        return Err(Limit);
    }
    let mut lines = std::str::from_utf8(bytes).map_err(|_| Invalid)?.lines();
    if lines.next() != Some("#EXTM3U") {
        return Err(Invalid);
    }
    let mut names = Vec::new();
    let mut duration = Duration::ZERO;
    let mut target = None;
    let mut version = None;
    let mut sequence = None;
    let mut vod = false;
    let mut independent = false;
    let mut pending = None;
    let mut ended = false;
    for line in lines.filter(|line| !line.is_empty()) {
        if line.len() > 1024 {
            return Err(Limit);
        }
        if ended || has_control_or_bidi(line) || line.contains(['\u{2028}', '\u{2029}']) {
            return Err(Invalid);
        }
        if let Some(length) = pending.take() {
            // A validator for each child alone cannot prove a coherent
            // snapshot. The selected root itself must commit to these bytes.
            if !line.strip_suffix(".ts").is_some_and(valid_digest) {
                return Err(Denied);
            }
            if names.len() == MAX_SEGMENTS {
                return Err(Limit);
            }
            if names.iter().any(|name| name == line) {
                return Err(Invalid);
            }
            duration += length;
            if duration > Duration::from_secs(1800) {
                return Err(Limit);
            }
            names.push(line.to_owned());
        } else if let Some(info) = line.strip_prefix("#EXTINF:") {
            pending = Some(interval(info, target.ok_or(Invalid)?, version.is_some())?);
        } else if line == "#EXT-X-ENDLIST" && !names.is_empty() {
            ended = true;
        } else if !names.is_empty() {
            return Err(Denied);
        } else if let Some(value) = line.strip_prefix("#EXT-X-TARGETDURATION:") {
            let seconds = integer(value)?;
            if !(1..=120).contains(&seconds) || target.replace(seconds).is_some() {
                return Err(Invalid);
            }
        } else if let Some(value) = line.strip_prefix("#EXT-X-VERSION:") {
            let n = integer(value)?;
            if !matches!(n, 3 | 6) || version.replace(n).is_some() {
                return Err(Denied);
            }
        } else if let Some(value) = line.strip_prefix("#EXT-X-MEDIA-SEQUENCE:") {
            if sequence.replace(integer(value)?).is_some() {
                return Err(Invalid);
            }
        } else if line == "#EXT-X-PLAYLIST-TYPE:VOD" && !vod {
            vod = true;
        } else if line == "#EXT-X-INDEPENDENT-SEGMENTS" && !independent {
            independent = true;
        } else {
            // Includes variant lists, byteranges, keys, maps, live updates,
            // discontinuities, secondary playlists and arbitrary URI lines.
            return Err(Denied);
        }
    }
    if !ended
        || pending.is_some()
        || names.is_empty()
        || sequence
            .unwrap_or(0)
            .checked_add(names.len() as u64 - 1)
            .is_none()
    {
        return Err(Invalid);
    }
    Ok(Playlist { names, duration })
}

/// Parse a finite live-window HLS media playlist (no `#EXT-X-ENDLIST` and no
/// `#EXT-X-PLAYLIST-TYPE:VOD`). Enforces strict SHA-256 leaf names, finite
/// segment count (`<= MAX_LIVE_WINDOW_SEGMENTS`), and finite duration so a live
/// stream can never buffer unboundedly or implicitly record.
pub(super) fn parse_live(bytes: &[u8]) -> Result<LivePlaylist> {
    if bytes.len() > MAX_MANIFEST_BYTES {
        return Err(Limit);
    }
    let mut lines = std::str::from_utf8(bytes).map_err(|_| Invalid)?.lines();
    if lines.next() != Some("#EXTM3U") {
        return Err(Invalid);
    }
    let mut names = Vec::new();
    let mut duration = Duration::ZERO;
    let mut target = None;
    let mut version = None;
    let mut sequence = None;
    let mut independent = false;
    let mut pending = None;
    for line in lines.filter(|line| !line.is_empty()) {
        if line.len() > 1024 {
            return Err(Limit);
        }
        if has_control_or_bidi(line) || line.contains(['\u{2028}', '\u{2029}']) {
            return Err(Invalid);
        }
        if let Some(length) = pending.take() {
            if !line.strip_suffix(".ts").is_some_and(valid_digest) {
                return Err(Denied);
            }
            if names.len() == MAX_LIVE_WINDOW_SEGMENTS {
                return Err(Limit);
            }
            if names.iter().any(|name| name == line) {
                return Err(Invalid);
            }
            duration += length;
            if duration > Duration::from_secs(MAX_LIVE_WINDOW_SECS) {
                return Err(Limit);
            }
            names.push(line.to_owned());
        } else if let Some(info) = line.strip_prefix("#EXTINF:") {
            pending = Some(interval(info, target.ok_or(Invalid)?, version.is_some())?);
        } else if !names.is_empty() {
            return Err(Denied);
        } else if let Some(value) = line.strip_prefix("#EXT-X-TARGETDURATION:") {
            let seconds = integer(value)?;
            if !(1..=30).contains(&seconds) || target.replace(seconds).is_some() {
                return Err(Invalid);
            }
        } else if let Some(value) = line.strip_prefix("#EXT-X-VERSION:") {
            let n = integer(value)?;
            if !matches!(n, 3 | 6) || version.replace(n).is_some() {
                return Err(Denied);
            }
        } else if let Some(value) = line.strip_prefix("#EXT-X-MEDIA-SEQUENCE:") {
            if sequence.replace(integer(value)?).is_some() {
                return Err(Invalid);
            }
        } else if line == "#EXT-X-INDEPENDENT-SEGMENTS" && !independent {
            independent = true;
        } else {
            return Err(Denied);
        }
    }
    let target = target.ok_or(Invalid)?;
    let sequence = sequence.ok_or(Invalid)?;
    if pending.is_some()
        || names.is_empty()
        || sequence.checked_add(names.len() as u64 - 1).is_none()
    {
        return Err(Invalid);
    }
    Ok(LivePlaylist {
        sequence,
        target_duration: Duration::from_secs(target),
        names,
        duration,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = include_str!("fixtures/test.m3u8");

    #[test]
    fn finite_playlist_uses_exact_bound_names_and_durations() {
        let playlist = parse(SAMPLE.as_bytes()).unwrap();
        assert_eq!(playlist.names.len(), 2);
        assert_eq!(playlist.duration, Duration::from_secs(4));
        assert_eq!(
            parse(SAMPLE.replace('\n', "\r\n").as_bytes())
                .unwrap()
                .names,
            playlist.names
        );
        assert_eq!(
            parse(SAMPLE.replace("2.000000,", "1.234567,").as_bytes())
                .unwrap()
                .duration,
            Duration::from_micros(2_469_134)
        );
        let repeated = SAMPLE.replace(&playlist.names[1], &playlist.names[0]);
        assert!(parse(repeated.as_bytes()).is_err());
    }

    #[test]
    fn nested_or_unbound_uris_and_unsupported_transforms_are_never_approved() {
        let name = &parse(SAMPLE.as_bytes()).unwrap().names[0];
        for bad in [
            "part.ts",
            "../path.ts",
            "%2fhidden.ts",
            "file:///movie.ts",
            "other.m3u8",
            "http://127.0.0.1/part.ts",
            &format!("/{name}"),
            &format!("{name}?q=1"),
            &format!("{name}#part"),
            &name.to_uppercase(),
        ] {
            assert!(parse(SAMPLE.replace(name, bad).as_bytes()).is_err());
        }
        for tag in [
            "#EXT-X-KEY:METHOD=NONE",
            "#EXT-X-STREAM-INF:BANDWIDTH=1",
            "#EXT-X-MAP:URI=\"init.ts\"",
            "#EXT-X-BYTERANGE:188@0",
            "#EXT-X-DISCONTINUITY",
            "#EXT-X-TARGETDURATION:2",
            "#EXT-X-MEDIA:TYPE=AUDIO",
            "#EXT-X-INDEPENDENT-SEGMENTS\n#EXT-X-INDEPENDENT-SEGMENTS",
            "#EXT-X-PART:URI=\"p.ts\"",
            "#EXT-X-I-FRAMES-ONLY",
        ] {
            let changed = SAMPLE.replacen("#EXTINF:", &format!("{tag}\n#EXTINF:"), 1);
            assert!(parse(changed.as_bytes()).is_err());
        }
    }

    #[test]
    fn malformed_open_ended_or_unbounded_playlists_never_return_a_prefix() {
        for bad in [
            "-1",
            "NaN",
            "+1",
            "1e2",
            "0",
            "0.000000",
            "1.2345678",
            "2.5",
            "99999999999999999999999",
        ] {
            assert!(parse(SAMPLE.replace("2.000000", bad).as_bytes()).is_err());
        }
        for bad in [
            SAMPLE.replace("#EXT-X-ENDLIST", ""),
            SAMPLE.replace("#EXT-X-TARGETDURATION:2", ""),
            SAMPLE.replace(":VOD", ":EVENT"),
            SAMPLE.replace("#EXT-X-VERSION:3", "#EXT-X-VERSION:9"),
            format!("{SAMPLE}#EXT-X-ENDLIST"),
            format!("\u{feff}{SAMPLE}"),
        ] {
            assert!(parse(bad.as_bytes()).is_err());
        }
        assert!(parse(SAMPLE.replace("VOD", "VO\rD").as_bytes()).is_err());
        let mut too_many = String::from("#EXTM3U\n#EXT-X-TARGETDURATION:1\n");
        for i in 0..=MAX_SEGMENTS {
            too_many.push_str(&format!("#EXTINF:1,\n{i:064x}.ts\n"));
        }
        too_many.push_str("#EXT-X-ENDLIST\n");
        assert_eq!(parse(too_many.as_bytes()).err(), Some(Limit));
        assert_eq!(parse(&vec![0; MAX_MANIFEST_BYTES + 1]).err(), Some(Limit));
    }
}
