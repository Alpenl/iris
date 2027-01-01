//! A private host-owned staging writer. Only a complete flushed result can
//! be handed back to the caller for publication at the selected destination.
use super::{Capability, ErrorCode, Host, Invocation, Origin, Track, Transcript};
use std::io::{ErrorKind, Write};

mod output;
pub use output::cue as encode_cue;

pub struct SubRip<'a, W> {
    transcript: &'a Transcript,
    approval: Origin,
    staged: Option<W>,
    bytes: Vec<u8>,
    cursor: usize,
    flushed: bool,
}

impl Transcript {
    /// Use the existing artifact-write capability independently of the
    /// transcription permission. The sink is selected by the trusted host.
    pub fn subrip<W: Write>(
        &self,
        host: &mut Host<'_>,
        event: Invocation,
        track: Track<'_>,
        staged: W,
    ) -> Result<SubRip<'_, W>, ErrorCode> {
        self.check(host, track)?;
        let approval = event.origin.clone();
        event.finish(host, &[Capability::MediaEnhance], || {
            let mut bytes = Vec::new();
            for (i, row) in self.rows.iter().enumerate() {
                output::cue(&mut bytes, i + 1, row.start_ms.0, row.end_ms.0, &row.text)
                    .map_err(|_| ErrorCode::InvalidArgument)?;
            }
            Ok(SubRip {
                transcript: self,
                approval,
                staged: Some(staged),
                bytes,
                cursor: 0,
                flushed: false,
            })
        })?
    }
}

impl<W: Write> SubRip<'_, W> {
    fn check(&self, host: &Host<'_>, current: Track<'_>) -> Result<(), ErrorCode> {
        if !self.approval.valid(host) || self.approval.registration != *host.registration {
            return Err(ErrorCode::Denied);
        }
        self.transcript.check(host, current)
    }

    /// One write or flush per turn. Backpressure retains the exact byte
    /// cursor, including when a short write splits a UTF-8 character.
    pub fn advance(&mut self, host: &Host<'_>, current: Track<'_>) -> Result<bool, ErrorCode> {
        if let Err(error) = self.check(host, current) {
            self.staged = None;
            return Err(error);
        }
        let writer = self.staged.as_mut().ok_or(ErrorCode::BadState)?;
        if self.flushed {
            return Ok(true);
        }
        match output::advance(writer, &self.bytes, &mut self.cursor) {
            Ok(done) => {
                self.flushed = done;
                Ok(done)
            }
            Err(error)
                if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) =>
            {
                Err(ErrorCode::Backpressure)
            }
            Err(_) => {
                self.staged = None;
                Err(ErrorCode::IoError)
            }
        }
    }

    pub fn finish(self, host: &Host<'_>, current: Track<'_>) -> Result<W, ErrorCode> {
        self.check(host, current)?;
        if !self.flushed {
            return Err(ErrorCode::BadState);
        }
        self.staged.ok_or(ErrorCode::BadState)
    }
}
