//! Desktop exercise on an isolated, persistent profile. The synchronous
//! Journal runs on the local analysis worker, never GPUI or ProfileWriter.
//! Ordinary desktop activation stays closed until a local provider is selected.
use super::{Target, work};
use crate::profile::{
    ProfileClient, SubmitError,
    journal::{Domain, SqliteJournal},
};
use futures::executor::block_on;
use iris_base::fs_util::new_file::{NewFile, PendingFile, checkpoint_digest, content_sha256};
use iris_data::ProfileMode;
use iris_plugin_host::{
    grants::{Access, Requester},
    highlights::{
        Capability, ErrorCode, Host, Invocation,
        study::{LocalPlan, LocalTranscription, ProcessedBlock},
    },
    jobs::{Error, Journal},
};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

mod tests;

fn invoke(host: &mut Host<'_>, access: Access) -> Result<Invocation, ErrorCode> {
    let approved = host.session.bind(host.index, access)?;
    host.access = access;
    Invocation::begin(host, &approved, Instant::now() + Duration::from_secs(60))
}

struct Checkpoints {
    client: ProfileClient,
    target: Target,
    digest: String,
    job: u64,
    lease: Arc<Invocation>,
}

impl Checkpoints {
    fn run<T: Send + 'static>(
        &self,
        profile: u64,
        id: u64,
        operation: impl FnOnce(&mut dyn Journal) -> Result<T, Error> + Send + 'static,
    ) -> Result<T, Error> {
        if id != self.job || profile != self.target.media.profile.0 || !self.lease.active() {
            return Err(Error::Denied);
        }
        let target = self.target;
        let lease = self.lease.clone();
        let digest = self.digest.clone();
        let pending = self
            .client
            .submit(move |db| {
                if !lease.active() || work::digest(db, target).as_ref() != Ok(&digest) {
                    return Err(Error::Changed);
                }
                let mut journal = SqliteJournal::new(
                    db,
                    (profile, target.session),
                    Domain::Transcription,
                    || lease.active(),
                );
                operation(&mut journal)
            })
            .map_err(|error| match error {
                SubmitError::Busy => Error::Pending,
                _ => Error::Journal,
            })?;
        block_on(pending.recv()).map_err(|_| Error::Unknown)?
    }
}

impl Journal for Checkpoints {
    fn load(&self, profile: u64, id: u64) -> Result<Option<(u64, Vec<u8>)>, Error> {
        self.run(profile, id, move |log| log.load(profile, id))
    }

    fn commit(
        &mut self,
        profile: u64,
        id: u64,
        expected: Option<u64>,
        value: &[u8],
    ) -> Result<u64, Error> {
        let bytes = value.to_vec();
        self.run(profile, id, move |log| {
            log.commit(profile, id, expected, &bytes)
        })
    }
}

#[derive(Clone, Copy)]
enum Start {
    Create,
    Resume,
}

struct Task {
    job: LocalTranscription,
    journal: Checkpoints,
}

impl Task {
    fn open(
        host: &mut Host<'_>,
        client: &ProfileClient,
        target: Target,
        media_sha256: [u8; 32],
        input: LocalPlan<'_>,
        start: Start,
    ) -> Result<Self, ErrorCode> {
        if !client.persistent()
            || target.mode != ProfileMode::Normal
            || target.session != client.session_id()
            || target.media.profile.0 != client.profile_id()
            || target.media != input.track.scene.key
            || input.resource.object != target.media.content.0
            || input.resource.revision != target.media.revision.0
            || input.resource.account != 0
        {
            return Err(ErrorCode::Denied);
        }
        let mut journal = Checkpoints {
            client: client.clone(),
            target,
            digest: iris_base::text::hex_encode(&media_sha256),
            job: input.job,
            lease: Arc::new(invoke(host, input.access())?),
        };
        let event = invoke(host, input.access())?;
        let job = match start {
            Start::Create => LocalTranscription::create(host, event, input, &mut journal)?,
            Start::Resume => LocalTranscription::resume(host, event, input, &mut journal)?,
        };
        Ok(Self { job, journal })
    }

    fn confirm(
        &mut self,
        host: &Host<'_>,
        current: LocalPlan<'_>,
        block: ProcessedBlock,
    ) -> Result<(), ErrorCode> {
        self.job.confirm(host, current, block, &mut self.journal)
    }

    fn export(
        &self,
        host: &mut Host<'_>,
        current: LocalPlan<'_>,
        destination: NewFile,
    ) -> Result<Export<'_>, ErrorCode> {
        self.job.verify_checkpoint(host, current, &self.journal)?;
        let transcript = self.job.transcript(host, current)?;
        let access = output_access(&destination, current);
        let lease = invoke(host, access)?;
        let event = invoke(host, access)?;
        let mut srt = transcript.subrip(host, event, current.track, Vec::new())?;
        while !srt.advance(host, current.track)? {}
        let bytes = srt.finish(host, current.track)?;
        let file = destination
            .stage(bytes.len() as u64, Some(content_sha256(&bytes)))
            .map_err(|_| ErrorCode::IoError)?;
        Ok(Export {
            task: self,
            lease,
            file,
            bytes,
        })
    }
}

// The approval is for this picker result and this exact source. Neither
// the path nor a plugin-provided selection number goes into a persisted job.
fn output_access(destination: &NewFile, input: LocalPlan<'_>) -> Access {
    let media = input.track.scene.key;
    let key = checkpoint_digest(&[
        b"iris-study-subrip",
        &destination.checkpoint_key(),
        &input.job.to_be_bytes(),
        &media.profile.0.to_be_bytes(),
        &media.content.0.to_be_bytes(),
        &media.revision.0.to_be_bytes(),
        input.track.name.as_bytes(),
        &input.audio_sha256,
        &input.recognizer_sha256,
    ]);
    let (fields, _) = key.as_chunks::<8>();
    Access::local(
        Capability::MediaEnhance,
        Requester::User,
        u64::from_be_bytes(fields[0]),
        u64::from_be_bytes(fields[1]),
    )
}

/// Treat each step as one bounded turn. Publishing consumes the selected
/// target, even on a conflict. Retry requires a new user action.
struct Export<'a> {
    task: &'a Task,
    lease: Invocation,
    file: PendingFile,
    bytes: Vec<u8>,
}

impl Export<'_> {
    fn check(&self, host: &Host<'_>, current: LocalPlan<'_>) -> Result<(), ErrorCode> {
        if !self.lease.active() || !self.task.journal.lease.active() {
            return Err(ErrorCode::Denied);
        }
        self.task
            .job
            .verify_checkpoint(host, current, &self.task.journal)
    }

    fn advance(
        &mut self,
        host: &Host<'_>,
        current: LocalPlan<'_>,
        budget: usize,
    ) -> Result<bool, ErrorCode> {
        self.check(host, current)?;
        if budget == 0 {
            return Err(ErrorCode::Backpressure);
        }
        let remaining = &self.bytes[self.file.confirmed() as usize..];
        if !remaining.is_empty() {
            self.file
                .append(&remaining[..remaining.len().min(budget).min(16 * 1024)])
                .map_err(|_| ErrorCode::IoError)?;
        }
        Ok(self.file.confirmed() == self.bytes.len() as u64)
    }

    fn publish(mut self, host: &Host<'_>, current: LocalPlan<'_>) -> Result<[u8; 32], ErrorCode> {
        self.check(host, current)?;
        self.file
            .publish(|| self.lease.active() && self.task.journal.lease.active())
            .map_err(|_| ErrorCode::IoError)
    }
}
