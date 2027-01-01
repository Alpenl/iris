//! Plain text and original UTF-8 offsets of the one displayed chapter. A
//! paragraph is independent of wrapping, window geometry and font size.
use iris_base::fs_util::{FileStamp, new_file::checkpoint_digest};
use serde::{Deserialize, Serialize};
use std::{
    cell::{Cell, OnceCell},
    ops::Range,
};
use unicode_segmentation::UnicodeSegmentation;

const MAX_CHARS: usize = 512;

#[inline]
fn nonblank(s: &str) -> bool {
    let bytes = s.as_bytes();
    !bytes.is_empty() && ((bytes[0] > 0x20 && bytes[0] <= 0x7e) || !s.trim_start().is_empty())
}

#[derive(Default)]
pub(super) struct Sections {
    spans: Vec<Range<usize>>,
    current: Option<usize>,
    scale: i8,
    text_sig: (usize, usize),
    page_cache: Cell<Option<([u8; 32], [u8; 32])>>,
    quote_index: OnceCell<Vec<([u8; 32], u32)>>,
}

impl Sections {
    pub fn reset(&mut self, text: &str) {
        self.spans.clear();
        self.current = None;
        self.text_sig = (text.as_ptr() as usize, text.len());
        self.page_cache.set(None);
        self.quote_index = OnceCell::new();
        if text.is_empty() {
            return;
        }
        let est = text.len() / 96;
        if self.spans.capacity() < est {
            self.spans.reserve(est - self.spans.capacity());
        }
        let base = text.as_ptr() as usize;
        let has_cr = text.as_bytes().contains(&b'\r');
        let has_unicode_sep = text.contains('\u{2028}') || text.contains('\u{2029}');
        if !has_cr && !has_unicode_sep {
            for line in text.split('\n') {
                let len = line.len();
                if len == 0 {
                    continue;
                }
                let start = line.as_ptr() as usize - base;
                if len <= MAX_CHARS {
                    let b = line.as_bytes()[0];
                    if (b > 0x20 && b <= 0x7e) || !line.trim_start().is_empty() {
                        self.spans.push(start..start + len);
                    }
                } else {
                    self.push_long_line(text, start, start + len);
                }
            }
            return;
        }
        for raw in text.split('\n') {
            let line = raw.strip_suffix('\r').unwrap_or(raw);
            if line.is_empty() {
                continue;
            }
            if !has_unicode_sep && !line.as_bytes().contains(&b'\r') {
                let start = line.as_ptr() as usize - base;
                self.push_line(text, start, start + line.len());
            } else {
                for sub in line.split(['\r', '\u{2028}', '\u{2029}']) {
                    if !sub.is_empty() {
                        let start = sub.as_ptr() as usize - base;
                        self.push_line(text, start, start + sub.len());
                    }
                }
            }
        }
    }

    fn push_line(&mut self, text: &str, start: usize, end: usize) {
        if end - start <= MAX_CHARS {
            if nonblank(&text[start..end]) {
                self.spans.push(start..end);
            }
        } else {
            self.push_long_line(text, start, end);
        }
    }

    fn push_long_line(&mut self, text: &str, start: usize, end: usize) {
        let line = &text[start..end];
        if line
            .bytes()
            .all(|b| (0x20..=0x7e).contains(&b) || b == b'\t')
        {
            let mut pos = start;
            while pos < end {
                let next = (pos + MAX_CHARS).min(end);
                if nonblank(&text[pos..next]) {
                    self.spans.push(pos..next);
                }
                pos = next;
            }
            return;
        }
        let mut chunk_start = start;
        let mut graphemes = 0;
        for (rel, _) in line.grapheme_indices(true) {
            if graphemes == MAX_CHARS {
                let split = start + rel;
                if nonblank(&text[chunk_start..split]) {
                    self.spans.push(chunk_start..split);
                }
                chunk_start = split;
                graphemes = 0;
            }
            graphemes += 1;
        }
        if chunk_start < end && nonblank(&text[chunk_start..end]) {
            self.spans.push(chunk_start..end);
        }
    }

    fn matches_text(&self, text: &str) -> bool {
        (text.as_ptr() as usize, text.len()) == self.text_sig
    }

    pub(super) fn page_digest(&self, revision: FileStamp, text: &str) -> [u8; 32] {
        let rev_key = revision.revision_key();
        if self.matches_text(text) {
            let rev_digest = checkpoint_digest(&[&rev_key]);
            if let Some((cached_rev, cached_page)) = self.page_cache.get()
                && cached_rev == rev_digest
            {
                return cached_page;
            }
            let digest = checkpoint_digest(&[&rev_key, text.as_bytes()]);
            self.page_cache.set(Some((rev_digest, digest)));
            return digest;
        }
        checkpoint_digest(&[&rev_key, text.as_bytes()])
    }

    fn locate_unique_quote(&self, target_quote: [u8; 32], text: &str) -> Result<usize, Mismatch> {
        let matches = |span: &Range<usize>| {
            text.get(span.clone())
                .is_some_and(|q| checkpoint_digest(&[q.as_bytes()]) == target_quote)
        };
        if self.matches_text(text) && u32::try_from(self.spans.len()).is_ok() {
            let index = self.quote_index.get_or_init(|| {
                let mut entries: Vec<_> = self
                    .spans
                    .iter()
                    .enumerate()
                    .filter_map(|(i, span)| {
                        Some((
                            checkpoint_digest(&[text.get(span.clone())?.as_bytes()]),
                            i as u32,
                        ))
                    })
                    .collect();
                entries.sort_unstable_by_key(|a| a.0);
                entries
            });
            let pos = index.partition_point(|(d, _)| *d < target_quote);
            let &(digest, idx) = index
                .get(pos)
                .filter(|(d, _)| *d == target_quote)
                .ok_or(Mismatch::Missing)?;
            let _ = digest;
            if index
                .get(pos + 1)
                .is_some_and(|(next, _)| *next == target_quote)
            {
                return Err(Mismatch::Ambiguous);
            }
            if self.spans.get(idx as usize).is_some_and(matches) {
                return Ok(idx as usize);
            }
        }
        let mut hits = self
            .spans
            .iter()
            .enumerate()
            .filter(|(_, span)| matches(span));
        let (i, _) = hits.next().ok_or(Mismatch::Missing)?;
        hits.next()
            .is_none()
            .then_some(i)
            .ok_or(Mismatch::Ambiguous)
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
        let passage = Self {
            page: sections.page_digest(revision, text),
            quote: checkpoint_digest(&[sections.selected(text)?.as_bytes()]),
            at: sections.index()?.try_into().ok()?,
            scale: sections.scale,
        };
        passage.valid().then_some(passage)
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
        let at = usize::from(self.at);
        if self.page == sections.page_digest(revision, text)
            && sections
                .spans
                .get(at)
                .and_then(|s| text.get(s.clone()))
                .is_some_and(|q| checkpoint_digest(&[q.as_bytes()]) == self.quote)
        {
            return Ok((at, false));
        }
        sections
            .locate_unique_quote(self.quote, text)
            .map(|i| (i, true))
    }
}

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
        (volume != 0 && object != 0).then_some(Self {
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

    pub(super) fn auto_locate_page(&self, current: &Chapter) -> Option<&str> {
        (self.matches_file_and_viewer(current.profile, current.revision, current.package)
            && self.chapter.locator != current.locator)
            .then_some(self.chapter.locator.as_str())
    }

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
