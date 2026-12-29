//! Bounded input and output for a single native decoder job.
use super::{DocumentError, LocalPdf, MAX_PAGES, ReadHandle, ResourceId};
use crate::resources::MAX_READ_BYTES;
use iris_base::text::is_disallowed_multiline_char;
use std::sync::{Arc, Weak};

pub const MAX_PAGE_EDGE: u32 = 2048;

/// Preserve the page aspect ratio under the same bound as the native viewers.
pub fn raster_size(width: f64, height: f64) -> Result<(u32, u32), DocumentError> {
    if !width.is_finite() || !height.is_finite() || width <= 0.0 || height <= 0.0 {
        return Err(DocumentError::InvalidResult);
    }
    let pixels = |length: f64| {
        (length / width.max(height) * f64::from(MAX_PAGE_EDGE))
            .round()
            .max(1.0) as u32
    };
    Ok((pixels(width), pixels(height)))
}

#[derive(Debug, PartialEq, Eq)]
pub enum PageText {
    /// Reading order from the trusted decoder. Never inferred from the file name.
    Extracted(String),
    /// Image-only or extraction unavailable. This does not request OCR.
    Unavailable,
}

/// One complete page in tightly packed BGRA8, top row first. The decoder
/// must enforce the edge and text budgets before allocating its output.
pub struct RenderedPage {
    pub page: u32,
    pub count: u32,
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
    pub text: PageText,
}

impl RenderedPage {
    fn validate(mut self, number: u32, count: Option<u32>) -> Result<Self, DocumentError> {
        if !(1..=MAX_PAGES).contains(&self.count)
            || self.page != number
            || self.page > self.count
            || count.is_some_and(|expected| self.count != expected)
            || !(1..=MAX_PAGE_EDGE).contains(&self.width)
            || !(1..=MAX_PAGE_EDGE).contains(&self.height)
            || self.bgra.len() != self.width as usize * self.height as usize * 4
        {
            return Err(DocumentError::InvalidResult);
        }
        if let PageText::Extracted(text) = &mut self.text {
            if text.len() > MAX_READ_BYTES {
                self.text = PageText::Unavailable;
            } else {
                text.retain(|ch| !is_disallowed_multiline_char(ch));
            }
        }
        Ok(self)
    }
}

/// Move this to a trusted worker. No URL, source listing or file path is exposed.
pub struct PageRequest {
    pub(super) reader: Arc<ReadHandle>,
    pub(super) local: Option<LocalPdf>,
    pub(super) ticket: Weak<()>,
    pub(super) number: u32,
    pub(super) count: Option<u32>,
}

/// Only the originating view can commit this result, at most once.
pub struct PageResult {
    pub(super) ticket: Weak<()>,
    pub(super) page: Result<RenderedPage, DocumentError>,
}

impl PageRequest {
    pub fn page(&self) -> u32 {
        self.number
    }

    pub fn identity(&self) -> &ResourceId {
        self.reader.identity()
    }

    pub fn size(&self) -> u64 {
        self.reader.size()
    }

    /// Worker-only. Poll before expensive work and between chunks. Check the
    /// selected file too, even if a decoder is still using its old byte snapshot.
    pub fn check(&self) -> Result<(), DocumentError> {
        self.reader.check()?;
        if self.ticket.strong_count() == 0 {
            return Err(DocumentError::Stale);
        }
        if let Some(local) = &self.local {
            local.recheck()?;
        }
        Ok(())
    }

    pub fn read_at(&self, offset: u64, length: usize) -> Result<Vec<u8>, DocumentError> {
        self.check()?;
        let bytes = self.reader.read_at(offset, length)?;
        self.check()?;
        Ok(bytes)
    }

    /// For an explicitly approved complete input to a memory-only decoder.
    /// Random-access renderers should request only their required ranges.
    pub fn read_all(&self) -> Result<Vec<u8>, DocumentError> {
        self.check()?;
        let size = self.size() as usize;
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(size)
            .map_err(|_| DocumentError::Size)?;
        while bytes.len() < size {
            let length = (size - bytes.len()).min(MAX_READ_BYTES);
            bytes.extend_from_slice(&self.read_at(bytes.len() as u64, length)?);
        }
        self.check()?;
        Ok(bytes)
    }

    /// Complete on the worker, including file revision checks. A renderer error
    /// cannot publish partial pixels or advance the visible page.
    pub fn finish(self, rendered: Result<RenderedPage, DocumentError>) -> PageResult {
        let page = self
            .check()
            .and_then(|()| rendered?.validate(self.number, self.count));
        PageResult {
            ticket: self.ticket,
            page,
        }
    }
}
