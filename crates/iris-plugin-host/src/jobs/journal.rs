//! The normal profile's trusted single writer owns checkpoint storage. A
//! compare-and-swap must commit durably before handing a delivery to native
//! transport. Neither losing a race nor losing a receipt can trigger a retry.

use super::{Counts, Error, Host, Jobs, Request, Selection, Visibility, linear, sha256};
use crate::{
    grants::{Access, Requester, Scope},
    install::{ReleaseVerifier, VerifiedSource},
    session::Session,
};
use iris_api::v2::{Capability, DeliveryOutcome, MESSAGE_LIMIT};
use iris_base::bounded_json;
use iris_core::resource::ResourceId;
use serde::{Deserialize, Serialize};

mod local;
pub use local::LocalCheckpoint;

/// Adapter to the current normal profile's SQLite writer. The key is the
/// stable job id within that profile. None means insert only. Successful
/// revisions strictly increase and cannot be reused after deletion.
pub trait Journal {
    fn load(&self, profile: u64, id: u64) -> Result<Option<(u64, Vec<u8>)>, Error>;
    fn commit(
        &mut self,
        profile: u64,
        id: u64,
        expected: Option<u64>,
        value: &[u8],
    ) -> Result<u64, Error>;
}

pub enum Persistence<'a> {
    Temporary,
    Create {
        journal: &'a mut dyn Journal,
        recipient: Option<u64>,
    },
    Resume {
        journal: &'a mut dyn Journal,
        recipient: Option<u64>,
    },
    /// An explicit choice of the particular local progress shown to the user.
    ResumeLocal {
        journal: &'a mut dyn Journal,
        checkpoint: LocalCheckpoint,
    },
}

fn identity(id: ResourceId) -> [u64; 6] {
    [
        id.profile,
        id.account,
        id.source,
        id.object,
        id.revision,
        id.representation,
    ]
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Definition {
    id: u64,
    plugin: String,
    release: String,
    source: VerifiedSource,
    package_sha256: [u8; 32],
    input: [u64; 6],
    input_bytes: usize,
    input_sha256: [u8; 32],
    model: String,
    version: String,
    variant: String,
    license: String,
    weights: [u64; 6],
    weights_sha256: [u8; 32],
    // Only an explicit null identifies a local result. Missing data must
    // never convert an outbound checkpoint into a local one.
    #[serde(deserialize_with = "Option::deserialize")]
    recipient: Option<u64>,
}

// A missing terminal marker must fail decoding, never mean "resumable".
#[derive(Serialize, Deserialize, PartialEq, Eq)]
enum Status {
    Running,
    Paused,
    Cancelled,
    Closed(DeliveryOutcome),
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Record {
    definition: Definition,
    pub counts: Counts,
    status: Status,
    #[serde(skip)]
    revision: Option<u64>,
}

impl Record {
    pub(super) fn id(&self) -> u64 {
        self.definition.id
    }

    pub(super) fn open(
        request: &Request<'_>,
        selection: &Selection,
        persistence: Persistence<'_>,
    ) -> Result<Self, Error> {
        let model = &selection.model.approval;
        let (journal, recipient, resume, requested) = match persistence {
            Persistence::Temporary => (None, None, false, None),
            Persistence::Create { journal, recipient } => (Some(journal), recipient, false, None),
            Persistence::Resume { journal, recipient } => (Some(journal), recipient, true, None),
            Persistence::ResumeLocal {
                journal,
                checkpoint,
            } => (Some(journal), None, true, Some(checkpoint)),
        };
        if journal.is_some()
            && (model.visibility == Visibility::Private
                || request.pcm.visibility == Visibility::Private
                || recipient == Some(0))
        {
            return Err(Error::Denied);
        }
        let definition = Definition {
            id: request.id,
            plugin: request.owner.id().to_owned(),
            release: selection.release.version().to_owned(),
            source: selection.release.source().clone(),
            package_sha256: selection.release.sha256(),
            input: identity(request.pcm.id),
            input_bytes: request.pcm.data.len(),
            input_sha256: sha256(request.pcm.data),
            model: model.id.clone(),
            version: model.version.clone(),
            variant: model.variant.clone(),
            license: model.license.clone(),
            weights: identity(model.source),
            weights_sha256: model.sha256,
            recipient,
        };
        let mut record = Self {
            definition,
            counts: Counts {
                frames: 0,
                positive: 0,
            },
            revision: None,
            status: Status::Running,
        };
        if let Some(journal) = journal {
            if resume {
                let previous = Self::read(journal, request.pcm.id.profile, request.id)?;
                if previous.definition != record.definition {
                    return Err(Error::Changed);
                }
                match previous.status {
                    Status::Closed(DeliveryOutcome::Unknown) => return Err(Error::Unknown),
                    Status::Closed(_) | Status::Cancelled => return Err(Error::Closed),
                    Status::Paused if requested.is_none() => return Err(Error::Denied),
                    Status::Running | Status::Paused => {}
                }
                if let Some(checkpoint) = requested
                    && previous.local_checkpoint()? != checkpoint
                {
                    return Err(Error::Changed);
                }
                record = previous;
                record.status = Status::Running;
            }
            // Fence older instances, including a suspended transport preview.
            record.save(journal)?;
        }
        Ok(record)
    }

    fn read(journal: &dyn Journal, profile: u64, id: u64) -> Result<Self, Error> {
        let (revision, bytes) = journal.load(profile, id)?.ok_or(Error::Journal)?;
        let mut record: Self =
            bounded_json::decode_exact(&bytes, MESSAGE_LIMIT).map_err(|_| Error::Journal)?;
        if revision == 0
            || profile == 0
            || id == 0
            || record.definition.input[0] != profile
            || record.definition.weights[0] != profile
            || record.definition.input_bytes == 0
            || !record
                .definition
                .input_bytes
                .is_multiple_of(linear::FRAME_BYTES)
            || record.definition.input_bytes
                > (super::MEDIA_AUDIO_MAX_MS * super::MEDIA_AUDIO_SAMPLE_RATE / 1000 * 2) as usize
            || record.definition.recipient == Some(0)
            || record.id() != id
            || record.counts.positive > record.counts.frames
            || record.counts.frames > record.definition.input_bytes / linear::FRAME_BYTES
            || (matches!(record.status, Status::Cancelled | Status::Paused)
                && record.definition.recipient.is_some())
            || (matches!(record.status, Status::Closed(_))
                && record.counts.frames != record.definition.input_bytes / linear::FRAME_BYTES)
        {
            return Err(Error::Journal);
        }
        record.revision = Some(revision);
        Ok(record)
    }

    fn save(&mut self, journal: &mut dyn Journal) -> Result<(), Error> {
        let bytes = bounded_json::encode(self, MESSAGE_LIMIT).map_err(|_| Error::Journal)?;
        let rev = journal.commit(self.definition.input[0], self.id(), self.revision, &bytes)?;
        if rev <= self.revision.unwrap_or(0) {
            return Err(Error::Journal);
        }
        self.revision = Some(rev);
        Ok(())
    }
}

/// Display the exact immutable payload to the user. A separate outbound
/// session must have both grants for this destination and checkpoint revision.
#[derive(PartialEq, Eq)]
pub struct Review {
    id: u64,
    recipient: u64,
    bytes: Vec<u8>,
    grants: [Access; 2],
}

impl Review {
    pub fn recipient(&self) -> u64 {
        self.recipient
    }
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }
    pub fn grants(&self) -> [Access; 2] {
        self.grants
    }
}

pub struct Dispatch<'a> {
    pub scope: Scope,
    pub source: &'a mut Session,
    pub outbound: &'a mut Session,
    pub journal: &'a mut dyn Journal,
}

impl Jobs {
    fn position(&self, id: u64) -> Result<usize, Error> {
        self.work
            .iter()
            .position(|w| w.record.id() == id)
            .ok_or(Error::Changed)
    }

    pub fn checkpoint(
        &mut self,
        host: &Host<'_, impl ReleaseVerifier>,
        id: u64,
        journal: &mut dyn Journal,
    ) -> Result<(), Error> {
        let i = self.position(id)?;
        let work = &mut self.work[i];
        if !work.live() || !host.trusted(&work.selection) || work.record.revision.is_none() {
            return Err(Error::Denied);
        }
        work.record.save(journal)
    }

    /// Local results cannot also be consumed as outbound work.
    pub fn finish(
        &mut self,
        host: &Host<'_, impl ReleaseVerifier>,
        id: u64,
        session: &mut Session,
        scope: Scope,
        journal: Option<&mut dyn Journal>,
    ) -> Result<Counts, Error> {
        let i = self.position(id)?;
        let work = &self.work[i];
        work.check(host, session, scope)?;
        if !work.ready() || work.control.paused() {
            return Err(Error::Pending);
        }
        if work.record.definition.recipient.is_some()
            || work.record.revision.is_some() != journal.is_some()
        {
            return Err(Error::Denied);
        }
        // The retained archive can change independently of its selection
        // while waiting for the desktop to collect a completed local job.
        if !work
            .selection
            .release
            .same_selection(&host.current(&work.selection.owner)?)
        {
            return Err(Error::Denied);
        }
        let mut work = self.work.remove(i).ok_or(Error::Changed)?;
        session
            .execute(host.index, &work.call, scope, work.binding.access(), || {
                if let Some(journal) = journal {
                    work.record.status = Status::Closed(DeliveryOutcome::Completed);
                    work.record.save(journal)?;
                }
                Ok(work.record.counts)
            })
            .map_err(|_| Error::Denied)?
    }

    /// No raw PCM is a deliverable. The payload is limited to the two counts.
    pub fn review(
        &self,
        host: &Host<'_, impl ReleaseVerifier>,
        id: u64,
        source: &Session,
        scope: Scope,
    ) -> Result<Review, Error> {
        let work = &self.work[self.position(id)?];
        work.check(host, source, scope)?;
        if !work.ready() || work.control.paused() {
            return Err(Error::Pending);
        }
        let recipient = work.record.definition.recipient.ok_or(Error::Denied)?;
        let revision = work.record.revision.ok_or(Error::Denied)?;
        let bytes = bounded_json::encode(&work.record.counts, 128).map_err(|_| Error::Journal)?;
        let grants = [Capability::NetHttp, Capability::UploadSelection].map(|cap| {
            Access::local(cap, Requester::Workflow(id), id, revision)
                .to_recipient(recipient, bytes.len() as u64)
        });
        Ok(Review {
            id,
            recipient,
            bytes,
            grants,
        })
    }

    /// The callback is the irreversible handoff to the trusted host. It must
    /// enforce destination/network policy. No automatic fallback or retry.
    pub fn send(
        &mut self,
        host: &Host<'_, impl ReleaseVerifier>,
        dispatch: Dispatch<'_>,
        review: Review,
        send: impl FnOnce(u64, &[u8]) -> DeliveryOutcome,
    ) -> Result<DeliveryOutcome, Error> {
        let Dispatch {
            scope,
            source,
            outbound,
            journal,
        } = dispatch;
        if self.review(host, review.id, source, scope)? != review {
            return Err(Error::Changed);
        }
        let i = self.position(review.id)?;
        let work = &self.work[i];
        if !outbound.is_enabled(&work.selection.owner) {
            return Err(Error::Denied);
        }
        let [net, upload] = review.grants;
        let http = outbound.bind(host.index, net).map_err(|_| Error::Denied)?;
        let transfer = outbound
            .bind(host.index, upload)
            .map_err(|_| Error::Denied)?;
        let deadline = work.call.deadline().instant().min(http.expires().instant());
        let network = outbound
            .begin(host.index, &http, scope, net, deadline)
            .map_err(|_| Error::Denied)?;
        let send_call = outbound
            .begin(host.index, &transfer, scope, upload, deadline)
            .map_err(|_| {
                outbound.cancel(&network);
                Error::Denied
            })?;
        let mut work = self.work.remove(i).ok_or(Error::Changed)?;
        work.record.status = Status::Closed(DeliveryOutcome::Unknown);
        if let Err(error) = work.record.save(journal) {
            outbound.cancel(&network);
            outbound.cancel(&send_call);
            return Err(error);
        }
        // The durable operation can block. Validate all authority again at
        // the handoff. Only the outbound session runs the final effect.
        let outcome = if work.check(host, source, scope).is_ok()
            && source
                .execute(host.index, &work.call, scope, work.binding.access(), || ())
                .is_ok()
            && outbound
                .execute(host.index, &network, scope, net, || ())
                .is_ok()
        {
            outbound
                .execute(host.index, &send_call, scope, upload, || {
                    if work.live() {
                        send(review.recipient, &review.bytes)
                    } else {
                        DeliveryOutcome::Rejected
                    }
                })
                .unwrap_or(DeliveryOutcome::Rejected)
        } else {
            outbound.cancel(&network);
            outbound.cancel(&send_call);
            DeliveryOutcome::Rejected
        };
        if outcome != DeliveryOutcome::Unknown {
            work.record.status = Status::Closed(outcome);
            if work.record.save(journal).is_err() {
                return Ok(DeliveryOutcome::Unknown);
            }
        }
        Ok(outcome)
    }

    /// A trusted receipt can close an uncertain operation. No transition
    /// back to resumable exists, including for a negative receipt.
    pub fn reconcile(
        &self,
        journal: &mut dyn Journal,
        id: u64,
        recipient: u64,
        receipt: DeliveryOutcome,
    ) -> Result<(), Error> {
        let mut record = Record::read(journal, self.profile, id)?;
        if record.definition.recipient != Some(recipient)
            || record.status != Status::Closed(DeliveryOutcome::Unknown)
            || receipt == DeliveryOutcome::Unknown
        {
            return Err(Error::Changed);
        }
        record.status = Status::Closed(receipt);
        record.save(journal)
    }
}
