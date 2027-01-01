//! What a note says, and the exact text that insertions add to it.
use super::super::{
    is_own,
    preview::{self, Heading},
};
use iris_app::resume::{MediaKey, PointLink, References, TimeLink};
use iris_base::{fs_util::new_file::content_sha256, text::hex_encode};
use iris_plugin_host::highlights::{Addition, AppendTarget};
use std::{ops::Range, time::Duration};

pub(super) struct Reading {
    pub title: String,
    pub outline: Vec<Heading>,
    pub words: usize,
    pub frames: Vec<String>,
    times: Vec<TimeLink>,
    points: Vec<PointLink>,
}

impl Reading {
    pub fn of(text: &str) -> Self {
        let refs = References::read(text);
        let frames = refs.frames().map(str::to_owned).collect();
        let (title, outline) = preview::title_and_outline(text);
        Self {
            title,
            outline,
            words: preview::count(text, is_own),
            frames,
            times: refs.times,
            points: refs.points,
        }
    }

    pub fn moments(&self, digest: Option<&str>, own: bool) -> Vec<Duration> {
        let mut at: Vec<_> = self
            .times
            .iter()
            .filter(|l| l.media.as_deref().map_or(own, |m| digest == Some(m)))
            .map(|l| Duration::from_millis(l.position_ms))
            .collect();
        at.sort_unstable();
        at.dedup();
        at
    }

    pub fn points(&self, digest: &str) -> Vec<(f32, f32)> {
        let u = f32::from(PointLink::UNIT);
        self.points
            .iter()
            .filter(|l| l.media == digest)
            .map(|l| (f32::from(l.x) / u, f32::from(l.y) / u))
            .collect()
    }

    pub fn section(&self, caret: usize) -> Option<usize> {
        self.outline
            .partition_point(|h| h.offset <= caret)
            .checked_sub(1)
    }
}

pub(super) enum Piece {
    Time(Duration),
    Frame {
        at: Duration,
        jpeg: Vec<u8>,
        sha: String,
    },
    Caption(Duration, String),
    Point(f32, f32),
}

impl Piece {
    pub fn frame(at: Duration, jpeg: Vec<u8>) -> Self {
        let sha = hex_encode(&content_sha256(&jpeg));
        Self::Frame { at, jpeg, sha }
    }

    pub fn text(&self, media: MediaKey, digest: &str, note: &str, english: bool) -> Option<String> {
        let link = |at: Duration| {
            Some(TimeLink {
                position_ms: at.as_millis().try_into().ok()?,
                media: Some(digest.to_owned()),
            })
        };
        let fragment = |addition: Addition, sha: Option<&str>| {
            addition.fragment(
                AppendTarget {
                    profile: media.profile,
                    session: 0,
                    note: [0; 16],
                    draft: None,
                    caret: None,
                    revision: 0,
                    media: Some(media),
                },
                sha,
            )
        };
        match self {
            Self::Time(at) => {
                let mut text = fragment(Addition::Highlight(link(*at)?), None)?;
                text.truncate(text.find(')')? + 1);
                text.push(' ');
                Some(text)
            }
            Self::Frame { at, sha, .. } => Some(
                fragment(
                    Addition::Frame {
                        at: link(*at)?,
                        jpeg: Vec::new(),
                    },
                    Some(sha),
                )? + "\n",
            ),
            Self::Caption(at, words) => Some(
                fragment(
                    Addition::Excerpt {
                        at: link(*at)?,
                        text: words.clone(),
                    },
                    None,
                )? + "\n\n",
            ),
            Self::Point(x, y) => {
                let scale = |v: f32| (v.clamp(0., 1.) * f32::from(PointLink::UNIT)).round() as u16;
                let point = PointLink {
                    x: scale(*x),
                    y: scale(*y),
                    media: digest.to_owned(),
                };
                let n = References::read(note)
                    .points
                    .iter()
                    .filter(|p| p.media == digest)
                    .count()
                    + 1;
                Some(format!(
                    "[{} {n}]({point})",
                    if english { "Point" } else { "位置" }
                ))
            }
        }
    }
}

pub(super) fn heading(file: &str) -> String {
    let name = file
        .rsplit_once('.')
        .filter(|(n, ext)| {
            !n.trim().is_empty()
                && (1..=5).contains(&ext.len())
                && ext.bytes().all(|b| b.is_ascii_alphanumeric())
        })
        .map_or(file, |(n, _)| n)
        .trim();
    if name.is_empty() {
        String::new()
    } else {
        format!("# {name}\n\n")
    }
}

/// The reference to a picture that could not be stored, with its line break.
pub(super) fn reference(text: &str, sha: &str) -> Option<Range<usize>> {
    let target = text.rfind(&format!("](attachment:{sha})"))?;
    let end = target + "](attachment:)".len() + sha.len();
    let line_start = text[..target].rfind('\n').map_or(0, |at| at + 1);
    let start = line_start + text[line_start..target].rfind("![")?;
    if text[start + 2..target].contains("](") {
        return None;
    }
    let start = if text[..start].ends_with("\r\n") {
        start - 2
    } else {
        start - usize::from(text[..start].ends_with('\n'))
    };
    Some(start..end)
}

pub(super) fn same_title(a: &str, b: &str) -> bool {
    let (a, b) = (a.trim(), b.trim());
    if a.is_ascii() && b.is_ascii() {
        a.eq_ignore_ascii_case(b)
    } else {
        a.to_lowercase() == b.to_lowercase()
    }
}

pub(super) fn quote(excerpt: &str) -> String {
    let mut text: String = excerpt
        .trim()
        .lines()
        .map(|l| format!("> {}\n", l.trim_end()))
        .collect();
    text.push('\n');
    text
}

pub(super) fn file_name(title: &str, blank: &str) -> String {
    let name: String = title
        .chars()
        .take(60)
        .map(|c| {
            if c.is_control() || r#"/\:*?"<>|"#.contains(c) {
                ' '
            } else {
                c
            }
        })
        .collect();
    let name = name.trim_matches(|c: char| c == '.' || c.is_whitespace());
    format!("{}.zip", if name.is_empty() { blank } else { name })
}

pub(super) fn grouped(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use iris_app::resume::{ContentId, ContentRevision, ProfileId};

    fn piece(piece: &Piece, note: &str) -> String {
        let media = MediaKey {
            profile: ProfileId(1),
            content: ContentId(1),
            revision: ContentRevision(1),
        };
        piece.text(media, &"a".repeat(64), note, false).unwrap()
    }

    #[test]
    fn insertions_use_the_shared_link_format() {
        let a = "a".repeat(64);
        let at = Duration::from_millis(3_723_045);
        let time = format!("[1:02:03](#t=3723045&media={a})");
        assert_eq!(piece(&Piece::Time(at), ""), format!("{time} "));

        let sha = "b".repeat(64);
        let frame = Piece::Frame {
            at,
            jpeg: Vec::new(),
            sha: sha.clone(),
        };
        assert_eq!(
            piece(&frame, ""),
            format!("{time}\n![视频帧](attachment:{sha})\n")
        );
        assert_eq!(
            piece(&Piece::Caption(at, "一\n二".into()), ""),
            format!("{time}\n> 一\n> 二\n\n")
        );
    }

    #[test]
    fn points_are_numbered_per_picture() {
        let (a, b) = ("a".repeat(64), "b".repeat(64));
        let first = piece(&Piece::Point(0.25, 1.2), "");
        assert_eq!(first, format!("[位置 1](#p=2500,10000&media={a})"));
        let note = format!("{first} [位置 1](#p=1,1&media={b})");
        assert!(piece(&Piece::Point(0., 0.), &note).starts_with("[位置 2]("));
        assert_eq!(Reading::of(&note).points(&a), [(0.25, 1.)]);
    }

    #[test]
    fn moments_belong_to_one_file() {
        let (a, b) = ("a".repeat(64), "b".repeat(64));
        let note = Reading::of(&format!(
            "[x](#t=9000&media={a}) [y](#t=5000) [z](#t=1000&media={b}) [w](#t=9000&media={a})"
        ));
        let s = Duration::from_secs;
        assert_eq!(note.moments(Some(&a), true), [s(5), s(9)]);
        assert_eq!(note.moments(Some(&a), false), [s(9)]);
        assert_eq!(note.moments(None, false), []);
    }

    #[test]
    fn reading_extracts_only_real_attachment_digests() {
        let (a, b) = ("a".repeat(64), "b".repeat(64));
        let note = Reading::of(&format!(
            "![ok](attachment:{a})\n`![code](attachment:{b})`\n![bad](attachment:short)\n```\n![fence](attachment:{b})\n```\n![dup](attachment:{a})\n"
        ));
        assert_eq!(note.frames, [a]);
    }

    #[test]
    fn a_refused_picture_takes_only_its_own_reference_away() {
        let (a, b) = ("a".repeat(64), "b".repeat(64));
        let mut text = format!("时间\n![视频帧](attachment:{b})\n![视频帧](attachment:{a})\n后文");
        text.replace_range(reference(&text, &a).unwrap(), "");
        assert_eq!(text, format!("时间\n![视频帧](attachment:{b})\n后文"));
        assert_eq!(reference(&text, &a), None);

        // An orphaned suffix (on a later line or the same line) must never swallow earlier content.
        let orphan = format!("![早前的图](attachment:{b})\n重要正文\n](attachment:{a})");
        assert_eq!(reference(&orphan, &a), None);
        let same_line = format!("![ok](attachment:{b}) text ](attachment:{a})");
        assert_eq!(reference(&same_line, &a), None);

        // CRLF line break is stripped cleanly without leaving a lone CR.
        let mut crlf = format!("时间\r\n![视频帧](attachment:{a})\r\n后文");
        crlf.replace_range(reference(&crlf, &a).unwrap(), "");
        assert_eq!(crlf, "时间\r\n后文");
    }

    #[test]
    fn a_new_note_is_named_after_its_file() {
        assert_eq!(heading("山谷的黄昏.mp4"), "# 山谷的黄昏\n\n");
        assert_eq!(heading("第 1. 集"), "# 第 1. 集\n\n");
        assert_eq!(heading(".mp4"), "# .mp4\n\n");
        assert_eq!(heading(" "), "");
    }

    #[test]
    fn exported_names_are_safe() {
        assert_eq!(file_name("a/b: c?", "笔记"), "a b  c.zip");
        assert_eq!(file_name(" .. ", "笔记"), "笔记.zip");
        assert_eq!(grouped(1_234_567), "1,234,567");
        assert_eq!(grouped(12), "12");
    }
}
