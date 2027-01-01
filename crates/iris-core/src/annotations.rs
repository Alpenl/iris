//! Photo marks, document bindings and the existing Iris Markdown references.
use crate::{
    Action,
    history::{PointLink, TimeLink, clock, valid_digest},
    library::{MediaKey, ProfileId},
};
use std::{collections::BTreeSet, ops::Range, time::Duration};

/// The native Markdown editor's existing UTF-8 byte limit.
pub const NOTE_BYTES: usize = 256 * 1024;
pub const MINUTES_BYTES: usize = 16 * 1024;

pub use crate::history::ColorLabel;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PhotoMarks {
    rating: u8,
    color: Option<ColorLabel>,
    rejected: bool,
}

/// Rejection is a reversible display decision. It never names a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mark {
    Rating(u8),
    Color(Option<ColorLabel>),
    Rejected(bool),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MarkChange {
    pub media: MediaKey,
    before: Mark,
    after: Mark,
}

impl PhotoMarks {
    pub fn new(rating: u8, color: Option<ColorLabel>, rejected: bool) -> Option<Self> {
        (rating <= 5).then_some(Self {
            rating,
            color,
            rejected,
        })
    }

    pub fn rating(self) -> u8 {
        self.rating
    }
    pub fn color(self) -> Option<ColorLabel> {
        self.color
    }
    pub fn rejected(self) -> bool {
        self.rejected
    }

    fn field(self, mark: Mark) -> Mark {
        match mark {
            Mark::Rating(_) => Mark::Rating(self.rating),
            Mark::Color(_) => Mark::Color(self.color),
            Mark::Rejected(_) => Mark::Rejected(self.rejected),
        }
    }

    pub fn matches(self, mark: Mark) -> bool {
        self.field(mark) == mark
    }

    pub fn change(self, media: MediaKey, after: Mark) -> Option<MarkChange> {
        let before = self.field(after);
        (after != before && !matches!(after, Mark::Rating(6..))).then_some(MarkChange {
            media,
            before,
            after,
        })
    }
}

impl MarkChange {
    pub fn target(self) -> Mark {
        self.after
    }

    pub fn inverse(self) -> Self {
        Self {
            media: self.media,
            before: self.after,
            after: self.before,
        }
    }

    /// Compare just the edited field. A peer's unrelated changes survive
    /// undo, redo and clearing a rating.
    pub fn apply(self, media: MediaKey, mut current: PhotoMarks) -> Option<PhotoMarks> {
        if self.media != media || !current.matches(self.before) {
            return None;
        }
        match self.after {
            Mark::Rating(value) => current.rating = value,
            Mark::Color(value) => current.color = value,
            Mark::Rejected(value) => current.rejected = value,
        }
        Some(current)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PhotoRatingFilter {
    #[default]
    Any,
    Unrated,
    Exact(u8),
    AtLeast(u8),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PhotoColorFilter {
    #[default]
    Any,
    Unlabelled,
    Label(ColorLabel),
}

/// A per-window intersection, applied to the existing ordered selection.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PhotoFilter {
    pub rating: PhotoRatingFilter,
    pub color: PhotoColorFilter,
    pub hide_rejected: bool,
}

impl PhotoFilter {
    pub fn valid(self) -> bool {
        !matches!(
            self.rating,
            PhotoRatingFilter::Exact(0 | 6..) | PhotoRatingFilter::AtLeast(0 | 6..)
        )
    }

    pub fn matches(self, marks: PhotoMarks) -> bool {
        self.valid()
            && !(self.hide_rejected && marks.rejected())
            && match self.rating {
                PhotoRatingFilter::Any => true,
                PhotoRatingFilter::Unrated => marks.rating() == 0,
                PhotoRatingFilter::Exact(v) => marks.rating() == v,
                PhotoRatingFilter::AtLeast(v) => marks.rating() >= v,
            }
            && match self.color {
                PhotoColorFilter::Any => true,
                PhotoColorFilter::Unlabelled => marks.color().is_none(),
                PhotoColorFilter::Label(l) => marks.color() == Some(l),
            }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NoteTarget {
    General,
    Media(MediaKey),
    /// Retain the old document key when no verified URI is available.
    Unmatched(String),
}

impl NoteTarget {
    /// Resolve only against a currently verified cut. Bare timestamps in
    /// old notes are meaningful only when the note is bound to that cut.
    pub fn seek(
        &self,
        link: &TimeLink,
        current: MediaKey,
        verified_digest: &str,
        duration: Duration,
    ) -> Option<Action> {
        match self {
            Self::Unmatched(_) => None,
            Self::Media(key) if *key != current => None,
            Self::Media(_) if link.media.is_none() => {
                let position = Duration::from_millis(link.position_ms);
                (!duration.is_zero() && position <= duration).then_some(Action::Seek(position))
            }
            _ => link.seek(verified_digest, duration),
        }
    }

    pub fn imported(stem: &str, verified: Option<(MediaKey, &str)>) -> Option<Self> {
        if stem == "notes" {
            return Some(Self::General);
        }
        if !valid_digest(stem) {
            return None;
        }
        Some(match verified {
            Some((key, digest)) if digest == stem => Self::Media(key),
            _ => Self::Unmatched(stem.to_owned()),
        })
    }
}

/// An application-owned choice, never accepted from a plugin. The revision
/// identifies the exact draft checkpoint or committed note being displayed.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct AppendTarget {
    pub profile: ProfileId,
    pub session: u64,
    pub note: [u8; 16],
    pub draft: Option<[u8; 16]>,
    /// UTF-8 byte position for a live media editor. Saved notes append only.
    pub caret: Option<usize>,
    pub revision: u64,
    pub media: Option<MediaKey>,
}

/// These values are assembled locally by the host. Only Minutes can originate
/// as inter-plugin text. They never authorize a read of the rest of the note.
pub enum Addition {
    Minutes(String),
    Highlight(TimeLink),
    Excerpt { at: TimeLink, text: String },
    Frame { at: TimeLink, jpeg: Vec<u8> },
}

struct NormalizedLines<'a>(&'a str);

impl<'a> Iterator for NormalizedLines<'a> {
    type Item = &'a str;

    fn next(&mut self) -> Option<&'a str> {
        if self.0.is_empty() {
            return None;
        }
        let b = self.0.as_bytes();
        let Some(i) = b.iter().position(|&c| c == b'\n' || c == b'\r') else {
            return Some(std::mem::take(&mut self.0));
        };
        let skip = 1 + usize::from(b[i] == b'\r' && b.get(i + 1) == Some(&b'\n'));
        let line = &self.0[..i];
        self.0 = &self.0[i + skip..];
        Some(line)
    }
}

impl Addition {
    /// Build only the appended fragment. Indent arbitrary minutes and quote
    /// subtitles literally so embedded links cannot request any assets.
    pub fn fragment(&self, target: AppendTarget, frame_sha: Option<&str>) -> Option<String> {
        let at = match self {
            Self::Minutes(text) => {
                if target.media.is_some()
                    || target.draft.is_some()
                    || target.caret.is_some()
                    || text.trim().is_empty()
                    || text.len() > MINUTES_BYTES
                    || text.chars().any(|c| {
                        matches!(c, '\u{2028}' | '\u{2029}')
                            || (c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
                    })
                {
                    return None;
                }
                let mut body = String::with_capacity(text.len() + 16);
                for line in NormalizedLines(text) {
                    body.push_str("    ");
                    body.push_str(line);
                    body.push('\n');
                }
                return Some(body);
            }
            Self::Highlight(at) | Self::Excerpt { at, .. } | Self::Frame { at, .. } => at,
        };
        if target.media?.profile != target.profile || !valid_digest(at.media.as_deref()?) {
            return None;
        }
        // The label is for reading. The link keeps the exact moment.
        let label = clock(Duration::from_millis(at.position_ms));
        let mut body = format!("[{label}]({at})");
        match self {
            Self::Highlight(_) => body.push_str(" ★"),
            Self::Frame { .. } => {
                let sha = frame_sha.filter(|s| valid_digest(s))?;
                body.push_str(&format!("\n![视频帧](attachment:{sha})"));
            }
            Self::Excerpt { text, .. } => {
                if text.trim().is_empty() || text.len() > NOTE_BYTES {
                    return None;
                }
                for line in NormalizedLines(text) {
                    body.push_str("\n> ");
                    for c in line.chars() {
                        if c.is_ascii_punctuation() {
                            body.push('\\');
                        }
                        if (!c.is_control() && !matches!(c, '\u{2028}' | '\u{2029}')) || c == '\t' {
                            body.push(c);
                        }
                    }
                }
            }
            Self::Minutes(_) => return None,
        }
        Some(body)
    }
}

/// Byte ranges in source order. A bare timestamp has an empty digest range
/// at the end of its destination, before any Markdown title.
enum Destination<'a> {
    Image(Range<usize>, &'a str),
    Time(Range<usize>),
}

/// Recognize a complete destination and its optional title before extracting
/// any media token. The desktop tests compare this bounded grammar with the
/// independent GPUI editor, which cannot be a dependency of this crate.
fn destination(source: &str) -> Option<(&str, usize)> {
    let source = &source[..source.floor_char_boundary(2048)];
    let rest = source.trim_start_matches([' ', '\t']);
    let mut depth = 0;
    let end = rest.find(|c| match c {
        '(' if depth < 4 => {
            depth += 1;
            false
        }
        ')' if depth > 0 => {
            depth -= 1;
            false
        }
        '(' | ')' | '[' | ' ' | '\t' | '\r' | '\n' => true,
        _ => false,
    })?;
    if end == 0 || depth != 0 {
        return None;
    }
    let (target, suffix) = rest.split_at(end);
    let mut suffix = suffix.trim_start_matches([' ', '\t']);
    if let Some(title) = suffix.strip_prefix('"') {
        let (title, after) = title.split_once('"')?;
        if title.contains(['\r', '\n']) {
            return None;
        }
        suffix = after.trim_start_matches([' ', '\t']);
    }
    suffix
        .starts_with(')')
        .then_some((target, source.len() - suffix.len() + 1))
}

/// Recognize the inline tokens emitted by the native editor. The Markdown
/// stays authoritative, including unrecognized syntax and line endings.
pub struct References<'a> {
    source: &'a str,
    destinations: Vec<Destination<'a>>,
    pub times: Vec<TimeLink>,
    pub points: Vec<PointLink>,
    /// The file each time or point link leads to, in document order. `None`
    /// means the note's own media.
    pub media: Vec<Option<String>>,
}

/// Document order matters for previews: a repeated asset can illustrate
/// multiple passages. Line numbers count from zero, as in str::lines.
#[derive(Default)]
pub struct ReferenceLines<'a> {
    pub times: Vec<(usize, TimeLink)>,
    pub points: Vec<(usize, PointLink)>,
    /// Source line, original image label and validated attachment digest.
    pub frames: Vec<(usize, &'a str, &'a str)>,
}

impl<'a> References<'a> {
    pub fn read(source: &'a str) -> Self {
        Self::parse(source, None)
    }

    /// Same occurrences as read(), with zero-based source lines as counted
    /// by str::lines. A repeated timestamp can refer to another passage.
    pub fn timed_lines(source: &'a str) -> Vec<(usize, TimeLink)> {
        Self::lines(source).times
    }

    pub fn lines(source: &'a str) -> ReferenceLines<'a> {
        let mut lines = ReferenceLines::default();
        Self::parse(source, Some(&mut lines));
        lines
    }

    fn parse(source: &'a str, mut indexed: Option<&mut ReferenceLines<'a>>) -> Self {
        let mut refs = Self {
            source,
            destinations: Vec::new(),
            times: Vec::new(),
            points: Vec::new(),
            media: Vec::new(),
        };
        if !source.contains("](") {
            return refs;
        }
        let (mut row, mut offset, mut fence, mut labels) = (0, 0, None, Vec::new());
        let process = |line: &'a str| {
            let trimmed = line.trim_start();
            if let Some((first, width)) = fence {
                if trimmed.bytes().take_while(|c| *c == first).count() >= width
                    && trimmed[width..]
                        .trim_start_matches(first as char)
                        .trim()
                        .is_empty()
                {
                    fence = None;
                }
            } else if line.starts_with("    ") || line.starts_with('\t') {
                // Literal indented blocks cannot open a fence in later text.
            } else if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
                let first = trimmed.as_bytes()[0];
                fence = Some((first, trimmed.bytes().take_while(|c| *c == first).count()));
            } else if line.contains("](") {
                refs.inline(line, offset, row, &mut labels, indexed.as_deref_mut());
            }
            offset += line.len();
            // A classic CR-only break ends a row; the CR of a CRLF pair does not.
            row += usize::from(
                line.ends_with('\n')
                    || (line.ends_with('\r') && !source[offset..].starts_with('\n')),
            );
        };
        source.split_inclusive(['\r', '\n']).for_each(process);
        refs
    }

    fn inline(
        &mut self,
        line: &'a str,
        offset: usize,
        row: usize,
        labels: &mut Vec<Option<usize>>,
        mut indexed: Option<&mut ReferenceLines<'a>>,
    ) {
        let bytes = line.as_bytes();
        labels.clear();
        let mut code = 0;
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'`' {
                let count = bytes[i..].iter().take_while(|c| **c == b'`').count();
                if code == 0 {
                    code = count;
                } else if code == count {
                    code = 0;
                }
                i += count;
                continue;
            }
            if code != 0 {
                i += 1;
                continue;
            }
            match bytes[i] {
                b'\\' => {
                    i += 2;
                    continue;
                }
                b'!' if bytes.get(i + 1) == Some(&b'[') => {
                    labels.push(Some(i + 2));
                    i += 1;
                }
                b'[' => labels.push(None),
                b']' if bytes.get(i + 1) == Some(&b'(') => {
                    let Some(image) = labels.pop() else {
                        i += 1;
                        continue;
                    };
                    let start = i + 2;
                    let rest = &line[start..];
                    let Some((dest, consumed)) = destination(rest) else {
                        i = start;
                        continue;
                    };
                    let target =
                        offset + start + (rest.len() - rest.trim_start_matches([' ', '\t']).len());
                    if let Some(ls) = image {
                        if let Some(d) =
                            dest.strip_prefix("attachment:").filter(|v| valid_digest(v))
                        {
                            match &mut indexed {
                                Some(l) => l.frames.push((row, &line[ls..i], d)),
                                None => self
                                    .destinations
                                    .push(Destination::Image(target..target + dest.len(), d)),
                            }
                        }
                    } else if let Some(link) = TimeLink::parse(dest) {
                        match &mut indexed {
                            Some(l) => l.times.push((row, link)),
                            None => {
                                let end = target + dest.len();
                                let len = link.media.as_ref().map_or(0, String::len);
                                self.destinations.push(Destination::Time(end - len..end));
                                self.media.push(link.media.clone());
                                self.times.push(link);
                            }
                        }
                    } else if let Some(link) = PointLink::parse(dest) {
                        match &mut indexed {
                            Some(l) => l.points.push((row, link)),
                            None => {
                                (
                                    self.media.push(Some(link.media.clone())),
                                    self.points.push(link),
                                )
                                    .1
                            }
                        }
                    }
                    i = start + consumed;
                    continue;
                }
                b']' => {
                    labels.pop();
                }
                _ => {}
            }
            i += 1;
        }
    }

    pub fn frames(&self) -> impl Iterator<Item = &'a str> {
        self.destinations
            .iter()
            .filter_map(|dest| match dest {
                Destination::Image(_, digest) => Some(*digest),
                Destination::Time(_) => None,
            })
            .collect::<BTreeSet<_>>()
            .into_iter()
    }

    /// Rebind only the explicit media tokens an importer could verify.
    /// Leave bare times, unresolved links, code and all surrounding bytes intact.
    pub fn bind_times(&self, mut resolve: impl FnMut(&str) -> Option<String>) -> String {
        let mut output = self.source.to_owned();
        for dest in &self.destinations {
            if let Destination::Time(range) = dest
                && !range.is_empty()
                && let Some(digest) = resolve(&self.source[range.clone()])
                && valid_digest(&digest)
            {
                output.replace_range(range.clone(), &digest);
            }
        }
        output
    }

    /// A detached Markdown file cannot rely on the profile's note binding.
    /// Add the verified cut only to bare times. Explicit links may point at
    /// other media and must remain exactly as the author wrote them.
    pub fn portable(&self, own_media: Option<&str>) -> String {
        let own_media = own_media.filter(|digest| valid_digest(digest));
        let mut output = String::with_capacity(self.source.len());
        let mut start = 0;
        for dest in &self.destinations {
            match dest {
                Destination::Image(range, digest) => {
                    output.push_str(&self.source[start..range.start]);
                    output.push_str("attachments/");
                    output.push_str(digest);
                    output.push_str(".jpg");
                    start = range.end;
                }
                Destination::Time(range) if range.is_empty() => {
                    if let Some(digest) = own_media {
                        output.push_str(&self.source[start..range.start]);
                        output.push_str("&media=");
                        output.push_str(digest);
                        start = range.end;
                    }
                }
                Destination::Time(_) => {}
            }
        }
        output.push_str(&self.source[start..]);
        output
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::{ContentId, ContentRevision};

    fn key() -> MediaKey {
        MediaKey {
            profile: ProfileId(1),
            content: ContentId(4),
            revision: ContentRevision(7),
        }
    }

    #[test]
    fn clearing_rating_and_undoing_rejection_leave_a_peers_label_intact() {
        let original = PhotoMarks::new(5, Some(ColorLabel::Blue), false).unwrap();
        let clear = original.change(key(), Mark::Rating(0)).unwrap();
        let cleared = clear.apply(key(), original).unwrap();
        assert_eq!(cleared.rating(), 0);
        assert!(cleared.matches(Mark::Color(Some(ColorLabel::Blue))));
        let reject = cleared.change(key(), Mark::Rejected(true)).unwrap();
        let peer = PhotoMarks::new(4, Some(ColorLabel::Yellow), true).unwrap();
        let restored = reject.inverse().apply(key(), peer).unwrap();
        assert_eq!(
            restored,
            PhotoMarks::new(4, Some(ColorLabel::Yellow), false).unwrap()
        );
        assert_eq!(reject.apply(key(), restored), Some(peer));
        assert_eq!(clear.apply(key(), restored), None);
        assert!(original.change(key(), Mark::Rating(6)).is_none());
        assert!(original.change(key(), Mark::Rating(5)).is_none());
        let mut replacement = key();
        replacement.revision = ContentRevision(8);
        assert_eq!(clear.apply(replacement, original), None);
    }

    #[test]
    fn filtering_intersects_rating_color_and_rejection_without_treating_zero_as_a_star() {
        let mut filter = PhotoFilter {
            rating: PhotoRatingFilter::AtLeast(3),
            color: PhotoColorFilter::Label(ColorLabel::Green),
            hide_rejected: true,
        };
        assert!(filter.matches(PhotoMarks::new(4, Some(ColorLabel::Green), false).unwrap()));
        assert!(!filter.matches(PhotoMarks::new(4, Some(ColorLabel::Green), true).unwrap()));
        assert!(!filter.matches(PhotoMarks::new(4, None, false).unwrap()));
        assert!(!filter.matches(PhotoMarks::new(2, Some(ColorLabel::Green), false).unwrap()));
        filter.color = PhotoColorFilter::Unlabelled;
        for rating in [PhotoRatingFilter::Exact(0), PhotoRatingFilter::AtLeast(6)] {
            filter.rating = rating;
            assert!(!filter.valid());
            assert!(!filter.matches(PhotoMarks::default()));
        }
        filter.rating = PhotoRatingFilter::Unrated;
        assert!(filter.matches(PhotoMarks::default()));
    }

    #[test]
    fn original_markdown_and_all_occurrences_of_frame_references_survive_export() {
        let sha = "a5".repeat(32);
        let frame = format!("![图](attachment:{sha} \"50 center\")");
        let body = format!(
            "# 学习\r\n[0:05](#t=5000&media={sha})\r\n> 字幕与转写\r\n\r\n{frame} {frame}\n![尾页](  attachment:{sha} \"原题\")\n[回看](#t=0)\n"
        );
        let refs = References::read(&body);
        assert_eq!(References::lines(&body).frames.len(), 3);
        assert_eq!(refs.frames().collect::<Vec<_>>(), [sha.as_str()]);
        assert_eq!(refs.times.len(), 2);
        assert!(refs.times[0].matches(&sha));
        assert_eq!(refs.times[1].position_ms, 0);
        assert_eq!(
            refs.portable(None),
            body.replace(
                &format!("attachment:{sha}"),
                &format!("attachments/{sha}.jpg")
            )
        );
        assert!(body.contains("](attachment:"));
    }

    #[test]
    fn code_foreign_paths_and_ambiguous_tokens_never_select_an_attachment() {
        let id = "f".repeat(64);
        let body = format!(
            "![bad](attachment:../{id}) ![other](file:///x)\n![bad](attachment:{id}0) \n`[t](#t=1)`\n~~~md\n![x](attachment:{id})\n~~~\n[not a frame](attachment:{id})\n\\![escaped](attachment:{id})"
        );
        let refs = References::read(&body);
        assert_eq!(refs.frames().count(), 0);
        assert!(refs.times.is_empty());
        assert_eq!(refs.portable(None), body);
    }

    #[test]
    fn rebinding_changes_only_verified_time_digests_in_the_original_bytes() {
        let (old, new, unknown) = ("a".repeat(64), "b".repeat(64), "c".repeat(64));
        let prefix = format!(
            "旧摘要 {old}\r\n![同名图片](attachment:{old})\r\n[裸](#t=12) [点](#p=1,2&media={old})\r"
        );
        let tail = format!(
            "\n    [纪要](#t=7&media={old})\r\n~~~\r\n[代码](#t=2&media={old})\r\n~~~\n\
             `[字面](#t=3&media={old})` \\[字面](#t=4&media={old})"
        );
        let body = |id: &str| {
            format!(
                "{prefix}[一](#t=0009&media={id} \"原文\") [二](  #t=0&media={id}) [三](#t=3&media={unknown}){tail}"
            )
        };
        let original = body(&old);
        let refs = References::read(&original);
        let mut seen = Vec::new();
        let edited = refs.bind_times(|digest| {
            seen.push(digest.to_owned());
            (digest == old).then(|| new.clone())
        });
        assert_eq!(seen, [&old, &old, &unknown].map(String::clone));
        assert_eq!(edited, body(&new));
        assert_eq!(edited.len(), original.len());
        assert_eq!(refs.bind_times(|_| Some("bad digest".into())), original);
    }

    #[test]
    fn legacy_links_never_seek_an_unmatched_or_replaced_media() {
        let digest = "1a".repeat(32);
        let other_sha = "a".repeat(64);
        let dur = Duration::from_millis(70);
        let old = TimeLink::parse("#t=13").unwrap();
        let tagged = TimeLink::parse(&format!("#t=13&media={digest}")).unwrap();
        let (k, rep) = (
            key(),
            MediaKey {
                revision: ContentRevision(8),
                ..key()
            },
        );
        let (media, general, unmatched) = (
            NoteTarget::Media(k),
            NoteTarget::General,
            NoteTarget::Unmatched(digest.clone()),
        );
        for (target, link, cur, sha, d, ok) in [
            (&media, &old, k, &digest, dur, true),
            (&media, &old, rep, &digest, dur, false),
            (&media, &tagged, rep, &digest, dur, false),
            (&media, &tagged, k, &other_sha, dur, false),
            (&media, &old, k, &digest, Duration::ZERO, false),
            (&general, &old, k, &digest, dur, false),
            (&general, &tagged, k, &digest, dur, true),
            (&unmatched, &tagged, k, &digest, dur, false),
        ] {
            assert_eq!(target.seek(link, cur, sha, d).is_some(), ok);
        }
    }

    #[test]
    fn preview_keeps_occurrences_but_export_keeps_one_asset_per_digest() {
        let a = "a".repeat(64);
        let b = "b".repeat(64);
        let text = format!(
            "正文 🍀\r\n    ![literal](attachment:{a})\r\n![甲](attachment:{b}) ![乙](attachment:{a}) [t](#t=42)\r\n~~~\n![skip](attachment:{a})\n~~~\n![重[复]](attachment:{b})\n`![skip](attachment:{a})` ![外部](https://example.invalid/f.jpg)"
        );
        let located = References::lines(&text);
        assert_eq!(
            located.frames,
            vec![
                (2, "甲", b.as_str()),
                (2, "乙", a.as_str()),
                (6, "重[复]", b.as_str())
            ]
        );
        assert_eq!(located.times[0].0, 2);
        let refs = References::read(&text);
        assert_eq!(refs.frames().collect::<Vec<_>>(), [a.as_str(), b.as_str()]);
        assert_eq!(refs.portable(None).matches("attachments/").count(), 3);
        assert_eq!(
            refs.times,
            located
                .times
                .into_iter()
                .map(|(_, v)| v)
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn photo_points_and_times_keep_document_order_outside_code() {
        let a = "a".repeat(64);
        let b = "b".repeat(64);
        let text = format!(
            "[1](#p=1200,3400&media={a}) [t](#t=7) [2](#p=0,10000&media={b})\n`[x](#p=1,1&media={a})`\n    [x](#p=1,1&media={a})\n~~~\n[x](#p=1,1&media={a})\n~~~\n![x](#p=1,1&media={a})\n[t](#t=9&media={a}) [bad](#p=1,1)"
        );
        let refs = References::read(&text);
        assert_eq!(
            refs.points.iter().map(|p| (p.x, p.y)).collect::<Vec<_>>(),
            [(1200, 3400), (0, 10_000)]
        );
        assert_eq!(refs.times.len(), 2);
        assert_eq!(refs.media, [Some(a.clone()), None, Some(b), Some(a)]);
        let lines = References::lines(&text);
        assert_eq!(
            lines.points.into_iter().collect::<Vec<_>>(),
            refs.points.into_iter().map(|p| (0, p)).collect::<Vec<_>>()
        );
    }

    #[test]
    fn duplicate_timestamps_keep_their_real_source_lines_including_crlf() {
        let text = "引言\r\n    [x](#t=7)\r\n[甲](#t=7) [乙](#t=7)\r\n~~~\n[x](#t=7)\n~~~\n\\[x](#t=7)\n[丙](#t=7)";
        let lines = References::timed_lines(text);
        assert_eq!(
            lines.iter().map(|(row, _)| *row).collect::<Vec<_>>(),
            [2, 2, 7]
        );
        assert_eq!(text.lines().nth(lines[2].0), Some("[丙](#t=7)"));
        assert_eq!(
            lines.into_iter().map(|(_, link)| link).collect::<Vec<_>>(),
            References::read(text).times
        );
        // Classic CR-only (`\r`) line breaks count rows identically to LF/CRLF.
        let cr_only = "引言\r```\r[skip](#t=1)\r```\r[丙](#t=7)";
        assert_eq!(
            References::timed_lines(cr_only)
                .into_iter()
                .map(|(row, link)| (row, link.position_ms))
                .collect::<Vec<_>>(),
            [(4, 7)]
        );
    }

    #[test]
    fn generated_fragments_preserve_plain_text_and_cannot_embed_a_second_action() {
        let mut target = AppendTarget {
            profile: key().profile,
            session: 1,
            note: [5; 16],
            draft: None,
            caret: None,
            revision: 4,
            media: None,
        };
        let digest = "aa".repeat(32);
        let attack = format!("[click](#t=8)\r![file](attachment:{digest})\r\n~~~");
        let literal = Addition::Minutes(attack.clone())
            .fragment(target, None)
            .unwrap();
        assert_eq!(References::read(&literal).frames().count(), 0);
        assert!(References::read(&literal).times.is_empty());
        target.media = Some(key());
        let at = TimeLink {
            position_ms: 70_014,
            media: Some(digest.clone()),
        };
        let quoted = Addition::Excerpt {
            at: at.clone(),
            text: attack,
        }
        .fragment(target, None)
        .unwrap();
        let combined = format!("{literal}\n\n{quoted}");
        assert_eq!(
            References::read(&combined).times.as_slice(),
            std::slice::from_ref(&at)
        );
        assert_eq!(References::read(&combined).frames().count(), 0);
        assert!(quoted.starts_with("[01:10](#t=70014&"));
        let frame = Addition::Frame { at, jpeg: vec![] };
        assert!(frame.fragment(target, Some("../../escape")).is_none());
        let body = frame.fragment(target, Some(&digest)).unwrap();
        assert_eq!(
            References::read(&body).frames().collect::<Vec<_>>(),
            [digest.as_str()]
        );
        assert!(
            Addition::Minutes("ignored".into())
                .fragment(target, None)
                .is_none()
        );
        // Unicode line/paragraph separators are rejected in Minutes and stripped in Excerpts.
        let mut general = target;
        general.media = None;
        assert!(
            Addition::Minutes("sep\u{2028}text".into())
                .fragment(general, None)
                .is_none()
        );
        let excerpt_sep = Addition::Excerpt {
            at: TimeLink {
                position_ms: 1000,
                media: Some(digest),
            },
            text: "sub\u{2029}line".into(),
        }
        .fragment(target, None)
        .unwrap();
        assert!(!excerpt_sep.contains('\u{2029}') && excerpt_sep.contains("subline"));
    }

    #[test]
    fn verified_media_requires_the_exact_revision_and_uri_digest() {
        let digest = "12".repeat(32);
        let other = "bc".repeat(32);
        assert_eq!(
            NoteTarget::imported("notes", None),
            Some(NoteTarget::General)
        );
        assert_eq!(
            NoteTarget::imported(&digest, Some((key(), &other))),
            Some(NoteTarget::Unmatched(digest.clone()))
        );
        assert_eq!(
            NoteTarget::imported(&digest, Some((key(), &digest))),
            Some(NoteTarget::Media(key()))
        );
        assert_eq!(NoteTarget::imported("../note", None), None);
        assert_eq!(NoteTarget::imported(&"A".repeat(64), None), None);
    }
}
