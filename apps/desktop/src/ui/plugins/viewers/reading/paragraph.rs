//! Plain text and original UTF-8 offsets of the one displayed chapter. A
//! paragraph is independent of wrapping, window geometry and font size.
use iris_base::fs_util::FileStamp;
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

    pub fn zoom(&mut self, step: i8) {
        self.scale = self.scale.saturating_add(step).clamp(-2, 4);
    }

    pub fn size(&self) -> f32 {
        16. + f32::from(self.scale) * 2.
    }
}

/// No paths, readers, installation handles, source grants or adjacent text.
/// Only the user-selected passage and its scope live in this window.
pub(in crate::ui) struct Bookmark {
    chapter: Chapter,
    at: usize,
    quote: String,
}

pub(super) struct Chapter {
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
            chapter,
            at: sections.index()?,
            quote: sections.selected(text)?.to_owned(),
        })
    }

    pub(super) fn owned(&self, profile: (u64, u64)) -> bool {
        self.chapter.profile == profile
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
        let matches = |span: &Range<usize>| text.get(span.clone()) == Some(self.quote.as_str());
        if self.chapter.revision == current.revision
            && sections.spans.get(self.at).is_some_and(matches)
        {
            return Ok((self.at, false));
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
