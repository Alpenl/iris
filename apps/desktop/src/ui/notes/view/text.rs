//! What a note says, and the exact text that insertions add to it.
use super::super::{
    is_own,
    preview::{self, Heading},
};
use iris_app::resume::{MediaKey, PointLink, References, TimeLink};
use iris_base::{
    fs_util::new_file::content_sha256,
    text::{has_control_or_bidi, hex_encode},
};
use iris_plugin_host::highlights::{Addition, AppendTarget};
use std::{cell::Cell, collections::HashSet, ops::Range, sync::Arc, time::Duration};
use unicode_segmentation::UnicodeSegmentation;

pub(super) struct Reading {
    pub title: String,
    pub outline: Vec<Heading>,
    pub words: usize,
    pub frames: Vec<String>,
    own_moments: Vec<Duration>,
    media_moments: Vec<(String, Vec<Duration>)>,
    media_points: Vec<(String, Vec<(f32, f32)>)>,
    media_links: Arc<[Option<String>]>,
    section_cursor: Cell<usize>,
    moment_cursor: Cell<usize>,
}

pub(in crate::ui) fn cursor_index<T>(
    slice: &[T],
    cursor: &Cell<usize>,
    le: impl Fn(&T) -> bool,
) -> Option<usize> {
    if !slice.first().is_some_and(&le) {
        return None;
    }
    let c = cursor.get();
    if slice.get(c).is_some_and(&le) {
        if !slice.get(c + 1).is_some_and(&le) {
            return Some(c);
        }
        if !slice.get(c + 2).is_some_and(&le) {
            cursor.set(c + 1);
            return Some(c + 1);
        }
    }
    let idx = slice.partition_point(le) - 1;
    cursor.set(idx);
    Some(idx)
}

fn push_grouped<T>(groups: &mut Vec<(String, Vec<T>)>, key: String, item: T) {
    match groups.binary_search_by(|(k, _)| k.cmp(&key)) {
        Ok(i) => groups[i].1.push(item),
        Err(i) => groups.insert(i, (key, vec![item])),
    }
}

fn find_group<'a, T>(groups: &'a [(String, Vec<T>)], key: &str) -> &'a [T] {
    groups
        .binary_search_by(|(k, _)| k.as_str().cmp(key))
        .ok()
        .map_or(&[], |i| &groups[i].1)
}

impl Reading {
    pub fn of(text: &str) -> Self {
        let refs = References::read(text);
        let frames = refs.frames().map(str::to_owned).collect();
        let (title, outline) = preview::title_and_outline(text);

        let (mut own_moments, mut by_media_t) = (Vec::new(), Vec::new());
        for link in refs.times {
            let d = Duration::from_millis(link.position_ms);
            match link.media {
                None => own_moments.push(d),
                Some(m) => push_grouped(&mut by_media_t, m, d),
            }
        }
        own_moments.sort_unstable();
        own_moments.dedup();
        by_media_t.iter_mut().for_each(|(_, l)| {
            l.sort_unstable();
            l.dedup();
        });

        let (u, mut media_points) = (f32::from(PointLink::UNIT), Vec::new());
        for p in refs.points {
            push_grouped(
                &mut media_points,
                p.media,
                (f32::from(p.x) / u, f32::from(p.y) / u),
            );
        }

        let (mut seen_own, mut seen) = (false, HashSet::new());
        let media_links = refs
            .media
            .into_iter()
            .filter(|link| match link {
                None => !std::mem::replace(&mut seen_own, true),
                Some(d) => seen.insert(d.clone()),
            })
            .collect::<Vec<_>>()
            .into();

        Self {
            title,
            outline,
            words: preview::count(text, is_own),
            frames,
            own_moments,
            media_moments: by_media_t,
            media_points,
            media_links,
            section_cursor: Cell::new(0),
            moment_cursor: Cell::new(0),
        }
    }

    fn media_slice(&self, digest: Option<&str>) -> &[Duration] {
        digest.map_or(&[], |d| find_group(&self.media_moments, d))
    }

    pub fn moments(&self, digest: Option<&str>, own: bool) -> Vec<Duration> {
        let by_digest = self.media_slice(digest);
        if !own || self.own_moments.is_empty() {
            return by_digest.to_vec();
        }
        if by_digest.is_empty() {
            return self.own_moments.clone();
        }
        let mut merged = Vec::with_capacity(by_digest.len() + self.own_moments.len());
        merged.extend_from_slice(by_digest);
        merged.extend_from_slice(&self.own_moments);
        merged.sort_unstable();
        merged.dedup();
        merged
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn active_moment(&self, digest: Option<&str>, own: bool, at: Duration) -> Option<Duration> {
        let slice = self.media_slice(digest);
        let by_digest = cursor_index(slice, &self.moment_cursor, |&d| d <= at).map(|i| slice[i]);
        if !own || self.own_moments.is_empty() {
            return by_digest;
        }
        let own_hit = self
            .own_moments
            .partition_point(|&d| d <= at)
            .checked_sub(1)
            .map(|i| self.own_moments[i]);
        by_digest.max(own_hit)
    }

    pub fn points(&self, digest: &str) -> Vec<(f32, f32)> {
        find_group(&self.media_points, digest).to_vec()
    }

    pub fn point_count(&self, digest: &str) -> usize {
        find_group(&self.media_points, digest).len()
    }

    pub fn media_links(&self) -> &Arc<[Option<String>]> {
        &self.media_links
    }

    pub fn same_marks(&self, other: &Self) -> bool {
        self.own_moments == other.own_moments
            && self.media_moments == other.media_moments
            && self.media_points == other.media_points
    }

    pub fn section(&self, caret: usize) -> Option<usize> {
        cursor_index(&self.outline, &self.section_cursor, |h| h.offset <= caret)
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

    #[cfg(test)]
    pub fn text(&self, media: MediaKey, digest: &str, note: &str, english: bool) -> Option<String> {
        self.text_with_points(media, digest, None, note, english)
    }

    pub fn text_with_points(
        &self,
        media: MediaKey,
        digest: &str,
        known_points: Option<usize>,
        note: &str,
        english: bool,
    ) -> Option<String> {
        let target = AppendTarget {
            profile: media.profile,
            session: 0,
            note: [0; 16],
            draft: None,
            caret: None,
            revision: 0,
            media: Some(media),
        };
        let link = |at: Duration| {
            Some(TimeLink {
                position_ms: at.as_millis().try_into().ok()?,
                media: Some(digest.to_owned()),
            })
        };
        match self {
            Self::Time(at) => {
                let mut text = Addition::Highlight(link(*at)?).fragment(target, None)?;
                text.truncate(text.find(')')? + 1);
                text.push(' ');
                Some(text)
            }
            Self::Frame { at, sha, .. } => {
                let add = Addition::Frame {
                    at: link(*at)?,
                    jpeg: Vec::new(),
                };
                Some(add.fragment(target, Some(sha))? + "\n")
            }
            Self::Caption(at, words) => {
                let add = Addition::Excerpt {
                    at: link(*at)?,
                    text: words.clone(),
                };
                Some(add.fragment(target, None)? + "\n\n")
            }
            Self::Point(x, y) => {
                let scale = |v: f32| (v.clamp(0., 1.) * f32::from(PointLink::UNIT)).round() as u16;
                let pt = PointLink {
                    x: scale(*x),
                    y: scale(*y),
                    media: digest.to_owned(),
                };
                let count = known_points.unwrap_or_else(|| {
                    References::read(note)
                        .points
                        .iter()
                        .filter(|p| p.media == digest)
                        .count()
                }) + 1;
                let label = if english { "Point" } else { "位置" };
                Some(format!("[{label} {count}]({pt})"))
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
    let (mut name, mut chars) = (String::new(), 0usize);
    for g in title.graphemes(true) {
        let len = g.chars().count();
        if chars + len > 60 {
            break;
        }
        chars += len;
        if has_control_or_bidi(g)
            || g.chars()
                .any(|c| c.is_control() || r#"/\:*?"<>|"#.contains(c))
        {
            name.push(' ');
        } else {
            name.push_str(g);
        }
    }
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
        let (a, sha, at) = (
            "a".repeat(64),
            "b".repeat(64),
            Duration::from_millis(3_723_045),
        );
        let time = format!("[1:02:03](#t=3723045&media={a})");
        assert_eq!(piece(&Piece::Time(at), ""), format!("{time} "));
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
