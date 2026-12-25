//! Lyrics text: LRC, SubRip and WebVTT with times, or plain text without any.

use std::io;
use std::path::Path;
use std::time::{Duration, Instant};

use chardetng::EncodingDetector;
use encoding_rs::Encoding;
use iris_base::fs_util::read_regular_file_bounded;
use iris_base::net::http_client::{
    HttpCancel, NetworkScope, Request, open_stream_once, read_bounded,
};
use iris_base::text::is_bidi_format;
use url::{Host, Url};

pub const MAX_LYRICS_BYTES: usize = 1 << 20;
/// A shorter silence keeps the sung line in place instead of blinking.
const MIN_INTERLUDE_SECS: f64 = 5.;

#[derive(Clone, Debug, PartialEq)]
pub struct LyricLine {
    pub start: f64,
    /// Empty for an interlude. Lines sharing one time, such as a translation, are joined.
    pub text: String,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Lyrics {
    Timed(Vec<LyricLine>),
    Plain(Vec<String>),
}

impl Lyrics {
    pub fn parse(text: &str) -> Option<Self> {
        if text.len() > MAX_LYRICS_BYTES {
            return None;
        }
        let text: String = text
            .replace("\r\n", "\n")
            .replace('\r', "\n")
            .chars()
            .filter(|ch| *ch == '\n' || (!ch.is_control() && !is_bidi_format(*ch)))
            .collect();
        let timed = if text.contains("-->") {
            parse_cues(&text)
        } else {
            parse_lrc(&text)?
        };
        if !timed.is_empty() {
            let lines = settle(timed);
            return (!lines.is_empty()).then_some(Self::Timed(lines));
        }
        let mut plain: Vec<String> = Vec::new();
        for line in text.lines().map(str::trim) {
            let tag = line
                .strip_prefix('[')
                .and_then(|rest| rest.strip_suffix(']'))
                .is_some_and(|inner| lrc_tag(inner).is_some());
            if tag || (line.is_empty() && plain.last().is_none_or(String::is_empty)) {
                continue;
            }
            plain.push(line.to_owned());
        }
        while plain.last().is_some_and(String::is_empty) {
            plain.pop();
        }
        (!plain.is_empty()).then_some(Self::Plain(plain))
    }

    pub fn read(path: &Path) -> io::Result<Option<Self>> {
        Ok(read_regular_file_bounded(path, MAX_LYRICS_BYTES)?
            .as_deref()
            .and_then(decode)
            .and_then(|text| Self::parse(&text)))
    }

    /// Whether `url` is a track Iris itself serves to mpv, such as a plugin's.
    pub fn is_served_locally(url: &Url) -> bool {
        url.scheme() == "http"
            && matches!(url.host(), Some(Host::Ipv4(ip)) if ip.is_loopback())
            && url.port().is_some()
    }

    /// Reads a track accepted by [`Self::is_served_locally`]. Blocks for at most five seconds.
    pub fn fetch(url: &Url) -> anyhow::Result<Option<Self>> {
        anyhow::ensure!(Self::is_served_locally(url), "lyrics address is not local");
        let cancel = HttpCancel::new();
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut response = open_stream_once(
            Request {
                method: "GET",
                url: url.clone(),
                headers: &Default::default(),
                body: None,
                range: None,
            },
            &NetworkScope::new(url.clone()),
            &cancel,
            deadline,
        )?;
        anyhow::ensure!(response.status == 200, "HTTP status {}", response.status);
        let bytes = read_bounded(&mut response, MAX_LYRICS_BYTES, false, &cancel, deadline)?;
        Ok(decode(&bytes).and_then(|text| Self::parse(&text)))
    }

    /// Adds each timed line of `other` below the sung line closest to it in time.
    pub fn with_translation(mut self, other: &Self) -> Self {
        let (Self::Timed(lines), Self::Timed(other)) = (&mut self, other) else {
            return self;
        };
        let sung: Vec<(usize, f64)> = lines
            .iter()
            .enumerate()
            .filter(|(_, line)| !line.text.is_empty())
            .map(|(index, line)| (index, line.start))
            .collect();
        for line in other.iter().filter(|line| !line.text.is_empty()) {
            let after = sung.partition_point(|(_, start)| *start < line.start);
            let closest = sung[after.saturating_sub(1)..(after + 1).min(sung.len())]
                .iter()
                .min_by(|a, b| {
                    (a.1 - line.start)
                        .abs()
                        .total_cmp(&(b.1 - line.start).abs())
                });
            if let Some((index, _)) = closest {
                let text = &mut lines[*index].text;
                text.push('\n');
                text.push_str(&line.text);
            }
        }
        self
    }

    /// The timed line being sung at `position`, or `None` before the first one.
    pub fn line_at(&self, position: f64) -> Option<usize> {
        let Self::Timed(lines) = self else {
            return None;
        };
        // A seek may land a fraction of a frame early.
        lines
            .partition_point(|line| line.start <= position + 0.02)
            .checked_sub(1)
    }
}

fn decode(bytes: &[u8]) -> Option<String> {
    if let Some((encoding, bom)) = Encoding::for_bom(bytes) {
        return Some(encoding.decode_without_bom_handling(&bytes[bom..]).0.into());
    }
    if let Ok(text) = std::str::from_utf8(bytes) {
        return Some(text.to_owned());
    }
    let mut detector = EncodingDetector::new();
    detector.feed(bytes, true);
    detector
        .guess(None, false)
        .decode_without_bom_handling_and_without_replacement(bytes)
        .map(Into::into)
}

/// `mm:ss`, `mm:ss.xx`, `mm:ss:xx`, and `hh:mm:ss.xxx` as used by subtitles.
fn parse_time(raw: &str, hours: bool) -> Option<f64> {
    let raw = raw.trim();
    let (clock, fraction) = match raw.split_once(['.', ',']) {
        Some((clock, fraction)) => (clock, Some(fraction)),
        None => (raw, None),
    };
    let mut parts: Vec<&str> = clock.split(':').collect();
    let mut fraction = fraction;
    if parts.len() == 3 && !hours {
        if fraction.is_some() {
            return None;
        }
        fraction = parts.pop();
    }
    if !(2..=3).contains(&parts.len()) {
        return None;
    }
    let digits = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
    let mut seconds = 0.;
    for part in parts {
        if !digits(part) || part.len() > 4 {
            return None;
        }
        seconds = seconds * 60. + part.parse::<f64>().ok()?;
    }
    if let Some(fraction) = fraction {
        if !digits(fraction) || fraction.len() > 6 {
            return None;
        }
        seconds += format!("0.{fraction}").parse::<f64>().ok()?;
    }
    Some(seconds)
}

/// Splits `ti:Title` style metadata. Section marks such as `[Chorus]` are lyrics.
fn lrc_tag(inner: &str) -> Option<(&str, &str)> {
    let (key, value) = inner.split_once(':')?;
    let known = [
        "ti", "ar", "al", "au", "by", "offset", "re", "ve", "length", "id", "lr",
    ];
    known
        .into_iter()
        .find(|name| key.trim().eq_ignore_ascii_case(name))
        .map(|name| (name, value.trim()))
}

fn parse_lrc(text: &str) -> Option<Vec<LyricLine>> {
    // One sung line can carry many timestamps. Bound its expanded text
    // across the whole track before copying it into the individual rows.
    let mut remaining = MAX_LYRICS_BYTES;
    let mut lines = Vec::new();
    let mut offset = 0.;
    for raw in text.lines() {
        let mut rest = raw.trim();
        let first = lines.len();
        while let Some((inner, after)) = rest.strip_prefix('[').and_then(|r| r.split_once(']')) {
            if let Some(start) = parse_time(inner, false) {
                lines.push(LyricLine {
                    start,
                    text: String::new(),
                });
            } else {
                if let Some(("offset", value)) = lrc_tag(inner) {
                    offset = value.parse::<f64>().unwrap_or(0.) / 1000.;
                }
                break;
            }
            rest = after.trim_start();
        }
        if first == lines.len() {
            continue;
        }
        let sung = strip_word_times(rest);
        remaining = remaining.checked_sub(sung.len().checked_mul(lines.len() - first)?)?;
        for line in &mut lines[first..] {
            line.text.clone_from(&sung);
        }
    }
    if offset.is_finite() {
        // A positive offset shows the lyrics earlier.
        for line in &mut lines {
            line.start = (line.start - offset).max(0.);
        }
    }
    Some(lines)
}

/// Removes per-word times such as `<00:12.34>` from enhanced LRC.
fn strip_word_times(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(open) = rest.find(['<', '[']) {
        let close = if rest.as_bytes()[open] == b'<' {
            '>'
        } else {
            ']'
        };
        let (before, tail) = rest.split_at(open);
        out.push_str(before);
        match tail[1..].split_once(close) {
            Some((inner, after)) if parse_time(inner, false).is_some() => rest = after,
            _ => {
                out.push_str(&tail[..1]);
                rest = &tail[1..];
            }
        }
    }
    out.push_str(rest);
    out.trim().to_owned()
}

fn parse_cues(text: &str) -> Vec<LyricLine> {
    let mut lines = Vec::new();
    let mut raw = text.lines();
    while let Some(line) = raw.next() {
        let Some((start, end)) = line.split_once("-->") else {
            continue;
        };
        // WebVTT cue settings may follow the end time.
        let end = end.split_whitespace().next().unwrap_or_default();
        let (Some(start), Some(end)) = (parse_time(start, true), parse_time(end, true)) else {
            continue;
        };
        let body: Vec<String> = raw
            .by_ref()
            .take_while(|line| !line.trim().is_empty())
            .map(strip_markup)
            .filter(|line| !line.is_empty())
            .collect();
        lines.push(LyricLine {
            start,
            text: body.join("\n"),
        });
        lines.push(LyricLine {
            start: end.max(start),
            text: String::new(),
        });
    }
    lines
}

fn strip_markup(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(open) = rest.find(['<', '{']) {
        let (before, tail) = rest.split_at(open);
        out.push_str(before);
        let markup = tail.starts_with("{\\")
            || tail[1..].starts_with(|ch: char| ch == '/' || ch.is_ascii_alphanumeric());
        let close = if tail.starts_with('<') { '>' } else { '}' };
        match tail[1..].split_once(close) {
            Some((_, after)) if markup => rest = after,
            _ => {
                out.push_str(&tail[..1]);
                rest = &tail[1..];
            }
        }
    }
    out.push_str(rest);
    out.trim().to_owned()
}

/// Orders the lines, joins those sharing a time, and keeps only real interludes.
fn settle(mut lines: Vec<LyricLine>) -> Vec<LyricLine> {
    lines.sort_by(|a, b| a.start.total_cmp(&b.start));
    let mut joined: Vec<LyricLine> = Vec::with_capacity(lines.len());
    for line in lines {
        match joined.last_mut() {
            Some(last) if (last.start - line.start).abs() < 0.001 => {
                if !last.text.is_empty() && !line.text.is_empty() {
                    last.text.push('\n');
                }
                last.text.push_str(&line.text);
            }
            _ => joined.push(line),
        }
    }
    let next: Vec<f64> = joined
        .iter()
        .skip(1)
        .map(|line| line.start)
        .chain([0.])
        .collect();
    let mut index = 0;
    joined.retain(|line| {
        index += 1;
        !line.text.is_empty() || next[index - 1] - line.start >= MIN_INTERLUDE_SECS
    });
    // Without any words the file has no lyrics.
    if joined.iter().all(|line| line.text.is_empty()) {
        joined.clear();
    }
    joined
}

#[cfg(test)]
mod tests {
    use super::*;

    fn timed(text: &str) -> Vec<(f64, String)> {
        match Lyrics::parse(text) {
            Some(Lyrics::Timed(lines)) => lines
                .into_iter()
                .map(|l| ((l.start * 1000.).round() / 1000., l.text))
                .collect(),
            other => panic!("expected timed lyrics, got {other:?}"),
        }
    }

    fn owned(lines: &[(f64, &str)]) -> Vec<(f64, String)> {
        lines.iter().map(|(t, s)| (*t, (*s).into())).collect()
    }

    #[test]
    fn lrc_limits_total_text_after_expanding_repeated_times() {
        let verse = "a".repeat(MAX_LYRICS_BYTES / 4);
        let pair = format!("[00:01][00:02]{verse}");
        assert!(Lyrics::parse(&format!("{pair}\n{pair}")).is_some());
        assert!(Lyrics::parse(&format!("{pair}\n{pair}\n[00:03]b")).is_none());
    }

    #[test]
    fn lrc_repeats_translations_offsets_and_word_times() {
        let text = "[ti:Song]\r\n[offset:+500]\r\n[00:10.50][00:40.5]Chorus\r\n\
                    [00:12]<00:12.00>Two <00:12.80>words\r\n[00:12:00]两个词\r\n\
                    [00:14.00]\r\n[00:15.00][Bridge] a < b\r\n[00:20.00]\r\n";
        assert_eq!(
            timed(text),
            owned(&[
                (10., "Chorus"),
                (11.5, "Two words\n两个词"),
                (14.5, "[Bridge] a < b"),
                // One second of silence is dropped, twenty are an interlude.
                (19.5, ""),
                (40., "Chorus"),
            ])
        );
    }

    #[test]
    fn subtitles_become_lines_with_interludes() {
        let srt = "1\n00:00:01,500 --> 00:00:03,000\n<i>Hello</i> {\\an8}you\nthere\n\n\
                   2\n00:00:03,200 --> 00:00:04,000\n1 < 2\n\n\
                   3\n00:01:00,000 --> 00:01:02,000\nBye\n";
        let lines = owned(&[
            (1.5, "Hello you\nthere"),
            (3.2, "1 < 2"),
            (4., ""),
            (60., "Bye"),
        ]);
        assert_eq!(timed(srt), lines);
        let vtt = "WEBVTT\n\n00:01.500 --> 00:03.000 align:start\n<v Ann>Hi\n";
        assert_eq!(timed(vtt), owned(&[(1.5, "Hi")]));
    }

    #[test]
    fn plain_text_keeps_verses_and_drops_tags() {
        assert_eq!(
            Lyrics::parse("[ar:Someone]\n\nOne\n[Chorus]\n\n\nTwo\u{202e}\n\n"),
            Some(Lyrics::Plain(vec![
                "One".into(),
                "[Chorus]".into(),
                String::new(),
                "Two".into()
            ]))
        );
        assert_eq!(Lyrics::parse("[ti:x]\n[00:01.00]\n \n"), None);
        assert_eq!(Lyrics::parse(&"a".repeat(MAX_LYRICS_BYTES + 1)), None);
    }

    #[test]
    fn only_locally_served_tracks_are_fetched() {
        use std::io::{Read, Write};
        for url in [
            "https://127.0.0.1:80/a.vtt",
            "http://127.0.0.1/a.vtt",
            "http://localhost:8080/a.vtt",
            "http://192.168.1.2:8080/a.vtt",
            "http://example.com:8080/a.vtt",
        ] {
            assert!(Lyrics::fetch(&Url::parse(url).unwrap()).is_err(), "{url}");
        }

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/a.vtt", listener.local_addr().unwrap());
        let served = "WEBVTT\n\n00:01.500 --> 00:03.000\nHi\n";
        let server = std::thread::spawn(move || {
            for reply in [
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{served}",
                    served.len()
                ),
                "HTTP/1.1 302 Found\r\nLocation: http://example.com/\r\nContent-Length: 0\r\n\r\n"
                    .into(),
            ] {
                let (mut socket, _) = listener.accept().unwrap();
                assert!(socket.read(&mut [0; 2048]).unwrap() > 0);
                socket.write_all(reply.as_bytes()).unwrap();
            }
        });
        let url = Url::parse(&url).unwrap();
        assert_eq!(Lyrics::fetch(&url).unwrap(), Lyrics::parse(served));
        assert!(Lyrics::fetch(&url).is_err());
        server.join().unwrap();
    }

    #[test]
    fn a_translation_joins_the_closest_line() {
        let sung = Lyrics::parse("[00:01.00]a\n[00:02.00]\n[00:09.00]b\n[00:12.00]c").unwrap();
        let other = Lyrics::parse("[00:00.50]A\n[00:08.90]B\n[00:12.30]C\n[00:20.00]D").unwrap();
        assert_eq!(
            sung.clone().with_translation(&other),
            Lyrics::Timed(
                [(1., "a\nA"), (2., ""), (9., "b\nB"), (12., "c\nC\nD")]
                    .map(|(start, text)| LyricLine {
                        start,
                        text: text.into()
                    })
                    .into()
            )
        );
        let plain = Lyrics::parse("x").unwrap();
        assert_eq!(sung.clone().with_translation(&plain), sung);
        assert_eq!(plain.clone().with_translation(&sung), plain);
    }

    #[test]
    fn long_transcripts_keep_every_line() {
        let text: String = (0..5000)
            .map(|i| format!("[{:02}:{:02}.00]{i}\n", i / 60, i % 60))
            .collect();
        let lyrics = Lyrics::parse(&text).unwrap();
        assert_eq!(lyrics.line_at(9999.), Some(4999));
    }

    #[test]
    fn current_line_follows_the_position() {
        let lyrics = Lyrics::parse("[00:01.00]a\n[00:02.00]b").unwrap();
        for (position, line) in [(0., None), (0.99, Some(0)), (1.5, Some(0)), (90., Some(1))] {
            assert_eq!(lyrics.line_at(position), line, "{position}");
        }
        assert_eq!(Lyrics::parse("a").unwrap().line_at(5.), None);
    }

    #[test]
    fn legacy_chinese_and_japanese_files_decode() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("song.lrc");
        let chinese = "[00:01.00]月光洒在安静的街道上\n[00:05.00]我们沿着河边慢慢走回家\n";
        let japanese = "[00:01.00]夜空に浮かぶ月を見ていた\n[00:05.00]あなたのことを思い出す\n";
        let utf16: Vec<u8> = "\u{feff}"
            .encode_utf16()
            .chain(chinese.encode_utf16())
            .flat_map(u16::to_le_bytes)
            .collect();
        for (bytes, text) in [
            (chinese.as_bytes().to_vec(), chinese),
            (encoding_rs::GBK.encode(chinese).0.to_vec(), chinese),
            (
                encoding_rs::BIG5
                    .encode("[00:01.00]月光灑在安靜的街道上\n[00:05.00]我們沿著河邊慢慢走回家\n")
                    .0
                    .to_vec(),
                "[00:01.00]月光灑在安靜的街道上\n[00:05.00]我們沿著河邊慢慢走回家\n",
            ),
            (encoding_rs::SHIFT_JIS.encode(japanese).0.to_vec(), japanese),
            (utf16, chinese),
        ] {
            std::fs::write(&path, bytes).unwrap();
            assert_eq!(Lyrics::read(&path).unwrap(), Lyrics::parse(text));
        }
        assert_eq!(Lyrics::read(&dir.path().join("absent.lrc")).unwrap(), None);
    }
}
