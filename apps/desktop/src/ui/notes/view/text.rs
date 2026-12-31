//! What a note says, and the exact text that insertions add to it.
use super::super::{
    preview::{self, Heading},
    store::Row,
};
use super::follow::is_own;
use iris_app::resume::{MediaKey, PointLink, References, TimeLink};
use iris_base::{fs_util::new_file::content_sha256, text::hex_encode};
use iris_plugin_host::highlights::{Addition, AppendTarget};
use std::{ops::Range, time::Duration};

/// Worked out once per revision.
pub(super) struct Reading {
    pub title: String,
    pub outline: Vec<Heading>,
    pub words: usize,
    times: Vec<TimeLink>,
    points: Vec<PointLink>,
}

impl Reading {
    pub fn of(text: &str) -> Self {
        let references = References::read(text);
        Self {
            title: preview::title(text),
            outline: preview::outline(text),
            words: preview::count(text, is_own),
            times: references.times,
            points: references.points,
        }
    }

    /// A link without a digest means the note's own media (`own`).
    pub fn moments(&self, digest: Option<&str>, own: bool) -> Vec<Duration> {
        let mut at: Vec<_> = self
            .times
            .iter()
            .filter(|link| match &link.media {
                Some(media) => digest == Some(media),
                None => own,
            })
            .map(|link| Duration::from_millis(link.position_ms))
            .collect();
        at.sort_unstable();
        at.dedup();
        at
    }

    pub fn points(&self, digest: &str) -> Vec<(f32, f32)> {
        let unit = f32::from(PointLink::UNIT);
        self.points
            .iter()
            .filter(|link| link.media == digest)
            .map(|link| (f32::from(link.x) / unit, f32::from(link.y) / unit))
            .collect()
    }

    /// The last heading at or before the caret.
    pub fn section(&self, caret: usize) -> Option<usize> {
        self.outline
            .partition_point(|heading| heading.offset <= caret)
            .checked_sub(1)
    }
}

/// Something the player hands over to be put at the caret.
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

    pub fn text(
        &self,
        media: MediaKey,
        digest: &str,
        note: &Reading,
        english: bool,
    ) -> Option<String> {
        let link = |at: Duration| {
            Some(TimeLink {
                position_ms: at.as_millis().try_into().ok()?,
                media: Some(digest.to_owned()),
            })
        };
        // The same form plugins append, so every reader knows it.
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
            Self::Frame { at, sha, .. } => {
                let frame = Addition::Frame {
                    at: link(*at)?,
                    jpeg: Vec::new(),
                };
                Some(fragment(frame, Some(sha))? + "\n")
            }
            Self::Caption(at, words) => {
                let excerpt = Addition::Excerpt {
                    at: link(*at)?,
                    text: words.clone(),
                };
                // Without the empty line the next words join the quote.
                Some(fragment(excerpt, None)? + "\n\n")
            }
            Self::Point(x, y) => {
                let unit = f32::from(PointLink::UNIT);
                let scale = |v: f32| (v.clamp(0., 1.) * unit).round() as u16;
                let point = PointLink {
                    x: scale(*x),
                    y: scale(*y),
                    media: digest.to_owned(),
                };
                let number = note.points(digest).len() + 1;
                let name = if english { "Point" } else { "位置" };
                Some(format!("[{name} {number}]({point})"))
            }
        }
    }
}

/// First line of a note about a file, without the extension of its name.
pub(super) fn heading(file: &str) -> String {
    let name = file
        .rsplit_once('.')
        .filter(|(name, kind)| {
            !name.trim().is_empty()
                && (1..=5).contains(&kind.len())
                && kind.bytes().all(|b| b.is_ascii_alphanumeric())
        })
        .map_or(file, |(name, _)| name)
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
    let start = text[..target].rfind("![")?;
    let start = if text[..start].ends_with('\n') {
        start - 1
    } else {
        start
    };
    Some(start..end)
}

pub(super) fn same_title(a: &str, b: &str) -> bool {
    a.trim().to_lowercase() == b.trim().to_lowercase()
}

/// Rows come newest first.
pub(super) fn named<'a>(rows: &'a [Row], name: &str) -> Option<&'a Row> {
    rows.iter().find(|row| same_title(&row.title, name))
}

pub(super) fn quote(excerpt: &str) -> String {
    let mut text = String::new();
    for line in excerpt.trim().lines() {
        text.push_str("> ");
        text.push_str(line.trim_end());
        text.push('\n');
    }
    text.push('\n');
    text
}

/// A name every system accepts for the exported file.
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

pub(super) fn clock(at: Duration) -> String {
    let s = at.as_secs();
    let (h, m, s) = (s / 3600, s / 60 % 60, s % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m:02}:{s:02}")
    }
}

pub(super) fn grouped(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::new();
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
        piece
            .text(media, &"a".repeat(64), &Reading::of(note), false)
            .unwrap()
    }

    #[test]
    fn insertions_use_the_shared_link_format() {
        let a = "a".repeat(64);
        let at = Duration::from_millis(3_723_045);
        let time = format!("[01:02:03.045](#t=3723045&media={a})");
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
    fn a_refused_picture_takes_only_its_own_reference_away() {
        let (a, b) = ("a".repeat(64), "b".repeat(64));
        let mut text = format!("时间\n![视频帧](attachment:{b})\n![视频帧](attachment:{a})\n后文");
        text.replace_range(reference(&text, &a).unwrap(), "");
        assert_eq!(text, format!("时间\n![视频帧](attachment:{b})\n后文"));
        assert_eq!(reference(&text, &a), None);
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
