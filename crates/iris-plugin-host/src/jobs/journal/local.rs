//! Only the normal profile owner can inspect or discard a saved local task.
//! This metadata conveys no permission to open a file, run a plugin or send.
use super::{Error, Host, Jobs, Journal, Record, ReleaseVerifier, Status, linear};
use crate::jobs::{Control, Progress};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LocalCheckpoint {
    profile: u64,
    revision: u64,
    progress: Progress,
}

impl LocalCheckpoint {
    pub fn progress(&self) -> Progress {
        self.progress
    }
}

impl Record {
    pub(super) fn local_checkpoint(&self) -> Result<LocalCheckpoint, Error> {
        if self.definition.recipient.is_some() {
            return Err(Error::Denied);
        }
        if !matches!(self.status, Status::Running | Status::Paused) {
            return Err(Error::Closed);
        }
        Ok(LocalCheckpoint {
            profile: self.definition.input[0],
            revision: self.revision.ok_or(Error::Denied)?,
            progress: Progress {
                id: self.id(),
                frames: self.counts.frames,
                total: self.definition.input_bytes / linear::FRAME_BYTES,
            },
        })
    }
}

impl Jobs {
    /// No installation or media access on startup. Only return progress,
    /// never the payload, local identities or intermediate classification.
    pub fn local_checkpoint(
        &self,
        journal: &dyn Journal,
        id: u64,
    ) -> Result<LocalCheckpoint, Error> {
        Record::read(journal, self.profile, id)?.local_checkpoint()
    }

    /// Persist the actual position, then release this invocation and its PCM.
    /// Failed writes keep the current position in memory and leave it paused.
    pub fn pause_local(
        &mut self,
        host: &Host<'_, impl ReleaseVerifier>,
        control: &Control,
        journal: &mut dyn Journal,
    ) -> Result<LocalCheckpoint, Error> {
        let i = self
            .work
            .iter()
            .position(|w| control.same_invocation(&w.control))
            .ok_or(Error::Changed)?;
        let work = &mut self.work[i];
        work.record.local_checkpoint()?;
        control.set_paused(true);
        if !work.live() {
            return Err(Error::Denied);
        }
        let current = host.current(&work.selection.owner)?;
        if !work.selection.release.same_selection(&current) || !work.live() {
            return Err(Error::Denied);
        }
        work.record.status = Status::Paused;
        if let Err(error) = work.record.save(journal) {
            work.record.status = Status::Running;
            return Err(error);
        }
        let checkpoint = work.record.local_checkpoint()?;
        self.work.remove(i);
        Ok(checkpoint)
    }

    /// Keep a terminal record so the same job identifier cannot be inserted
    /// again. Always suspend a live instance first, using its own control.
    /// Discard remains possible after uninstall or withdrawal of approval.
    pub fn cancel_local(
        &mut self,
        journal: &mut dyn Journal,
        checkpoint: LocalCheckpoint,
    ) -> Result<(), Error> {
        if checkpoint.profile != self.profile {
            return Err(Error::Denied);
        }
        let id = checkpoint.progress.id;
        let mut record = Record::read(journal, self.profile, id)?;
        if record.local_checkpoint()? != checkpoint {
            return Err(Error::Changed);
        }
        self.reap_stopped();
        if self.work.iter().any(|w| w.record.id() == id) {
            return Err(Error::Pending);
        }
        record.status = Status::Cancelled;
        record.save(journal)
    }
}
