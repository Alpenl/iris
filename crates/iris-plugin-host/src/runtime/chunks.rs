//! Output of a granted media enhancement. No source data, write privilege or
//! destination is supplied by this queue. A single slot belongs to one call.
use super::{Capability, ErrorCode, Invocation};
use iris_api::v2::CHUNK_LIMIT;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ChunkMode {
    Preview,
    Export,
}

pub struct Chunks<'a> {
    job: &'a Invocation,
    mode: ChunkMode,
    next: u64,
    slot: Option<(u64, Vec<u8>)>,
}

impl Invocation {
    pub fn chunks(&mut self, mode: ChunkMode) -> Result<Chunks<'_>, ErrorCode> {
        self.check()?;
        if !self.dispatched || self.capability != Capability::MediaEnhance {
            return Err(ErrorCode::Denied);
        }
        if self.opened_chunks {
            return Err(ErrorCode::BadState);
        }
        self.opened_chunks = true;
        Ok(Chunks {
            job: self,
            mode,
            next: 0,
            slot: None,
        })
    }
}

impl Drop for Chunks<'_> {
    fn drop(&mut self) {
        // Never acknowledge an incomplete export as a successful operation.
        if self.mode == ChunkMode::Export && self.slot.is_some() {
            self.job.call.cancel_token().cancel();
        }
    }
}

impl Chunks<'_> {
    /// Zero-based sequences. Export backpressure leaves the producer's input
    /// and expected sequence untouched. A preview can skip or replace old frames.
    pub fn offer(&mut self, sequence: u64, bytes: &[u8]) -> Result<(), ErrorCode> {
        self.job.check()?;
        if bytes.is_empty() {
            return Err(ErrorCode::InvalidArgument);
        }
        if bytes.len() > CHUNK_LIMIT {
            return Err(ErrorCode::QuotaExceeded);
        }
        if sequence < self.next {
            return Err(ErrorCode::StaleHandle);
        }
        if self.mode == ChunkMode::Export {
            if sequence != self.next {
                return Err(ErrorCode::OutOfWindow);
            }
            if self.slot.is_some() {
                return Err(ErrorCode::Backpressure);
            }
        }
        self.next = sequence.checked_add(1).ok_or(ErrorCode::QuotaExceeded)?;
        self.slot = Some((sequence, bytes.to_vec()));
        Ok(())
    }

    pub fn take(&mut self) -> Result<Option<(u64, Vec<u8>)>, ErrorCode> {
        if let Err(e) = self.job.check() {
            self.slot = None;
            return Err(e);
        }
        Ok(self.slot.take())
    }
}
