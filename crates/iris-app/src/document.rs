//! Per-viewport PDF state. Only a trusted desktop decoder sees the byte input.
//! Opening, rendering and finishing a request are worker operations. Navigation
//! and committing a finished page do no file I/O and never invoke a renderer.
mod local;
mod page;

use crate::resources::{ReadError, ReadHandle, ReadPurpose, ResourceId};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

pub use local::LocalPdf;
pub use page::{MAX_PAGE_EDGE, PageRequest, PageResult, PageText, RenderedPage, raster_size};

// Frozen desktop document bounds and presentation intervals.
pub const MAX_PDF_BYTES: u64 = 512 * 1024 * 1024;
pub const MAX_PAGES: u32 = 10_000;
const INTERVAL_SECONDS: [u64; 5] = [5, 10, 15, 30, 3];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DocumentError {
    Read(ReadError),
    Source,
    Size,
    NotPdf,
    Password,
    PageNumber,
    InvalidResult,
    Render,
    Stale,
}

impl From<ReadError> for DocumentError {
    fn from(error: ReadError) -> Self {
        Self::Read(error)
    }
}

impl std::fmt::Display for DocumentError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Read(error) => return std::fmt::Display::fmt(error, f),
            Self::Source => "selected document unavailable",
            Self::Size => "document is empty or exceeds the input budget",
            Self::NotPdf => "this viewer requires PDF input",
            Self::Password => "password-protected PDF is unavailable",
            Self::PageNumber => "page outside document",
            Self::InvalidResult => "invalid PDF page response",
            Self::Render => "PDF page could not be rendered",
            Self::Stale => "page request no longer active",
        })
    }
}

impl std::error::Error for DocumentError {}

/// Page numbers are one-based, including at the renderer boundary.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PageTarget {
    First,
    Previous,
    Number(u32),
    Next,
    Last,
}

pub struct DocumentView {
    reader: Arc<ReadHandle>,
    local: Option<LocalPdf>,
    visible: Option<RenderedPage>,
    // Only this view owns the strong reference. Its single weak counterpart
    // travels from the job to the result; losing either permits a retry.
    pending: Option<Arc<()>>,
    playing: bool,
    interval: usize,
    next_turn: Option<Instant>,
}

impl DocumentView {
    /// Use a distinct Open grant for every view. Probe only the header; never infer
    /// a renderer from the filename or attempt to launch a converter on failure.
    pub fn open(reader: ReadHandle) -> Result<Self, DocumentError> {
        reader.check()?;
        if reader.purpose() != ReadPurpose::Open || reader.range() != (0..reader.size()) {
            return Err(ReadError::Denied.into());
        }
        if !(1..=MAX_PDF_BYTES).contains(&reader.size()) {
            return Err(DocumentError::Size);
        }
        let header = reader.read_at(0, reader.size().min(1024) as usize)?;
        let header = header.trim_ascii_start();
        let header = header
            .strip_prefix(b"\xef\xbb\xbf")
            .unwrap_or(header)
            .trim_ascii_start();
        if !header.starts_with(b"%PDF-") {
            return Err(DocumentError::NotPdf);
        }
        Ok(Self {
            reader: Arc::new(reader),
            local: None,
            visible: None,
            pending: None,
            playing: false,
            interval: 0,
            next_turn: None,
        })
    }

    pub fn identity(&self) -> &ResourceId {
        self.reader.identity()
    }

    /// The page, its semantic text and its pixels always belong to one revision.
    pub fn page(&self) -> Option<&RenderedPage> {
        self.reader.check().ok()?;
        self.visible.as_ref()
    }

    pub fn loading(&self) -> bool {
        self.pending
            .as_ref()
            .is_some_and(|ticket| Arc::weak_count(ticket) != 0)
            && self.reader.check().is_ok()
    }

    /// A new valid target supersedes any previous work for this view only.
    pub fn request(&mut self, target: PageTarget) -> Result<PageRequest, DocumentError> {
        self.reader.check()?;
        let current = self.visible.as_ref().map(|page| page.page);
        let count = self.visible.as_ref().map(|page| page.count);
        let number = match target {
            PageTarget::First => Some(1),
            PageTarget::Number(number) => Some(number),
            PageTarget::Previous => current.map(|number| number - 1),
            PageTarget::Next => current.map(|number| number + 1),
            PageTarget::Last => count,
        }
        .filter(|number| (1..=count.unwrap_or(MAX_PAGES)).contains(number))
        .ok_or(DocumentError::PageNumber)?;
        self.pause();
        self.begin(number)
    }

    fn begin(&mut self, number: u32) -> Result<PageRequest, DocumentError> {
        self.reader.check()?;
        let pending = Arc::new(());
        let ticket = Arc::downgrade(&pending);
        self.pending = Some(pending);
        self.next_turn = None;
        Ok(PageRequest {
            reader: Arc::clone(&self.reader),
            local: self.local.clone(),
            ticket,
            number,
            count: self.visible.as_ref().map(|page| page.count),
        })
    }

    pub fn commit(&mut self, result: PageResult) -> Result<(), DocumentError> {
        if !self
            .pending
            .as_ref()
            .is_some_and(|pending| result.ticket.ptr_eq(&Arc::downgrade(pending)))
        {
            return Err(DocumentError::Stale);
        }
        self.pending = None;
        if let Err(error) = self.reader.check() {
            self.visible = None;
            self.pause();
            return Err(error.into());
        }
        match result.page {
            Ok(page) => {
                self.visible = Some(page);
                self.schedule(Instant::now());
                Ok(())
            }
            Err(error) => {
                self.pause();
                Err(error)
            }
        }
    }

    pub fn interval(&self) -> Duration {
        Duration::from_secs(INTERVAL_SECONDS[self.interval])
    }

    pub fn next_turn(&self) -> Option<Instant> {
        self.reader.check().ok()?;
        self.next_turn
    }

    pub fn playing(&self) -> bool {
        self.playing && (self.next_turn().is_some() || self.loading())
    }

    pub fn cycle_interval(&mut self, now: Instant) {
        self.interval = (self.interval + 1) % INTERVAL_SECONDS.len();
        self.schedule(now);
    }

    fn schedule(&mut self, now: Instant) {
        if !self.playing || self.loading() {
            return;
        }
        if self.page().is_none_or(|page| page.page == page.count) {
            self.pause();
            return;
        }
        self.next_turn = now.checked_add(self.interval());
        self.playing = self.next_turn.is_some();
    }

    pub fn pause(&mut self) {
        self.playing = false;
        self.next_turn = None;
    }

    /// Starting from the last page replays from page one. A full interval only
    /// starts once a successful render becomes visible.
    pub fn play(&mut self, now: Instant) -> Result<Option<PageRequest>, DocumentError> {
        self.reader.check()?;
        let page = self.page().ok_or(DocumentError::PageNumber)?;
        let restart = page.page == page.count && !self.loading();
        self.playing = true;
        if restart {
            return self.begin(1).map(Some);
        }
        self.schedule(now);
        Ok(None)
    }

    /// Drive this with the host's timer, never a private thread.
    pub fn tick(&mut self, now: Instant) -> Result<Option<PageRequest>, DocumentError> {
        self.reader.check()?;
        if self.next_turn.is_none_or(|due| now < due) {
            return Ok(None);
        }
        let page = self.page().ok_or(DocumentError::PageNumber)?;
        self.begin(page.page + 1).map(Some)
    }
}

impl Drop for DocumentView {
    fn drop(&mut self) {
        self.reader.revoke();
    }
}

#[cfg(test)]
mod tests;
