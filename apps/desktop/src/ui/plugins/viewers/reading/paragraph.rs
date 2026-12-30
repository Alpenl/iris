//! Plain text and original UTF-8 offsets of the one displayed chapter. A
//! paragraph is independent of wrapping, window geometry and font size.
use iris_base::fs_util::{FileStamp, new_file::checkpoint_digest};
use serde::{Deserialize, Serialize};
use std::ops::Range;

const MAX_CHARS: usize = 512;

#[derive(Default)]
pub(super) struct Sections {
    spans: Vec<Range<usize>>,
    current: Option<usize>,
    scale: i8,
}

impl Sections {
    pub fn reset(&mut self, text: &str) {
        self.spans.clear();
        self.current = None;
        let mut start = 0;
        let mut chars = 0;
        // Bound unusually long, unbroken paragraphs. Never split a byte
        // sequence or drop user text from the original full-page view.
        for (i, ch) in text.char_indices() {
            let newline = matches!(ch, '\r' | '\n' | '\u{2028}' | '\u{2029}');
            if newline || chars == MAX_CHARS {
                if !text[start..i].trim().is_empty() {
                    self.spans.push(start..i);
                }
                start = if newline { i + ch.len_utf8() } else { i };
                chars = 0;
            }
            if !newline {
                chars += 1;
            }
        }
        if !text[start..].trim().is_empty() {
            self.spans.push(start..text.len());
        }
    }

    pub fn count(&self) -> usize {
        self.spans.len()
    }

    pub fn index(&self) -> Option<usize> {
        self.current
    }

    pub fn select(&mut self, index: Option<usize>) {
        self.current = index.filter(|i| *i < self.spans.len());
    }

    pub fn selected<'a>(&self, text: &'a str) -> Option<&'a str> {
        text.get(self.spans.get(self.current?)?.clone())
    }

    pub fn span(&self) -> Option<Range<usize>> {
        self.range(self.current?)
    }

    pub fn range(&self, index: usize) -> Option<Range<usize>> {
        self.spans.get(index).cloned()
    }

    /// At paragraph separators, resume with the next nonblank passage.
    pub fn at_byte(&self, byte: usize) -> Option<usize> {
        let last = self.spans.len().checked_sub(1)?;
        Some(
            self.spans
                .partition_point(|span| span.end <= byte)
                .min(last),
        )
    }

    pub fn zoom(&mut self, step: i8) {
        self.scale = self.scale.saturating_add(step).clamp(-2, 4);
    }

    pub fn size(&self) -> f32 {
        16. + f32::from(self.scale) * 2.
    }

    pub fn restore_size(&mut self, passage: &Passage) {
        self.scale = passage.scale;
    }
}

/// No plaintext, paths, readers, source grants or private page keys.
#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Passage {
    page: [u8; 32],
    quote: [u8; 32],
    at: u16,
    scale: i8,
}

impl Passage {
    pub(super) fn capture(revision: FileStamp, sections: &Sections, text: &str) -> Option<Self> {
        Some(Self {
            page: checkpoint_digest(&[&revision.revision_key(), text.as_bytes()]),
            quote: checkpoint_digest(&[sections.selected(text)?.as_bytes()]),
            at: sections.index()?.try_into().ok()?,
            scale: sections.scale,
        })
    }

    pub(super) fn valid(&self) -> bool {
        self.at < 32 * 1024 && (-2..=4).contains(&self.scale)
    }

    pub(super) fn locate(
        &self,
        revision: FileStamp,
        sections: &Sections,
        text: &str,
    ) -> Result<(usize, bool), Mismatch> {
        let matches = |span: &Range<usize>| {
            text.get(span.clone())
                .is_some_and(|quote| checkpoint_digest(&[quote.as_bytes()]) == self.quote)
        };
        // An unchanged file need not produce the same rendered chapter.
        // A saved ordinal is meaningful only when both revisions match.
        let at = usize::from(self.at);
        if self.page == checkpoint_digest(&[&revision.revision_key(), text.as_bytes()])
            && sections.spans.get(at).is_some_and(matches)
        {
            return Ok((at, false));
        }
        let mut hits = sections
            .spans
            .iter()
            .enumerate()
            .filter(|(_, span)| matches(span));
        let (i, _) = hits.next().ok_or(Mismatch::Missing)?;
        if hits.next().is_some() {
            return Err(Mismatch::Ambiguous);
        }
        Ok((i, true))
    }
}

/// Temporary profiles retain only a window-scoped bookmark.
pub(in crate::ui) struct Bookmark {
    chapter: Chapter,
    pub(super) passage: Passage,
}

pub(in crate::ui::plugins::viewers) struct Chapter {
    pub profile: (u64, u64),
    pub revision: FileStamp,
    pub package: [u8; 32],
    pub locator: String,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Mismatch {
    File,
    Viewer,
    Page,
    Missing,
    Ambiguous,
}

impl Bookmark {
    pub(super) fn new(chapter: Chapter, sections: &Sections, text: &str) -> Option<Self> {
        let (volume, object) = chapter.revision.object_id()?;
        if volume == 0 || object == 0 {
            return None;
        }
        Some(Self {
            passage: Passage::capture(chapter.revision, sections, text)?,
            chapter,
        })
    }

    pub(super) fn owned(&self, profile: (u64, u64)) -> bool {
        self.chapter.profile == profile
    }

    pub(super) fn belongs_to(&self, chapter: &Chapter) -> bool {
        self.owned(chapter.profile)
            && self.chapter.revision.object_id() == chapter.revision.object_id()
            && self.chapter.package == chapter.package
    }

    pub(in crate::ui::plugins::viewers) fn locator(&self) -> &str {
        &self.chapter.locator
    }

    pub(in crate::ui::plugins::viewers) fn matches_file_and_viewer(
        &self,
        profile: (u64, u64),
        revision: FileStamp,
        package: [u8; 32],
    ) -> bool {
        self.owned(profile) && self.chapter.revision == revision && self.chapter.package == package
    }

    /// Return the stored page locator only when profile, exact file revision
    /// stamp, and viewer package all match and the bookmark sits on another
    /// page. Prevents leaking a saved locator after file modification or inode
    /// recycling.
    pub(super) fn auto_locate_page(&self, current: &Chapter) -> Option<&str> {
        (self.owned(current.profile)
            && self.chapter.revision == current.revision
            && self.chapter.package == current.package
            && self.chapter.locator != current.locator)
            .then_some(self.chapter.locator.as_str())
    }

    /// Never supply the saved private key to a plugin. Match only a page
    /// already authorized and displayed, after a fresh local file check.
    pub(super) fn locate(
        &self,
        current: &Chapter,
        sections: &Sections,
        text: &str,
    ) -> Result<(usize, bool), Mismatch> {
        if !self.owned(current.profile)
            || self.chapter.revision.object_id() != current.revision.object_id()
        {
            return Err(Mismatch::File);
        }
        if self.chapter.package != current.package {
            return Err(Mismatch::Viewer);
        }
        if self.chapter.locator != current.locator {
            return Err(Mismatch::Page);
        }
        self.passage.locate(current.revision, sections, text)
    }
}
