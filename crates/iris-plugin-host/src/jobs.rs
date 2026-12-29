//! Cooperative local audio analysis. The application owns one queue per
//! normal profile, drives it on a bounded worker, and owns all approval,
//! resource resolution, persistence and final delivery decisions.
mod control;
mod journal;
mod linear;
mod model;
mod schedule;

use crate::{
    grants::{Access, Binding, Requester, Scope},
    install::{InstallStore, ReleaseVerifier, SelectedRelease, verified_release},
    manifest::{ManifestIndex, Registration},
    session::{Call, Session},
};
pub use control::Control;
use iris_api::v2::{
    COMMAND_LIMIT, Capability, MESSAGE_LIMIT,
    task::{MEDIA_AUDIO_MAX_MS, MEDIA_AUDIO_SAMPLE_RATE},
};
use iris_base::{bounded_json, rt::CancelToken};
use iris_core::ProfileMode;
pub use iris_core::resource::{ReadPurpose, ReadScope, ResourceId};
use journal::Record;
pub use journal::{Dispatch, Journal, LocalCheckpoint, Persistence, Review};
use model::Selection;
pub use model::{Approval, PCM_LINEAR};
use ring::digest::{SHA256, digest};
pub use schedule::{Pressure, Priority};
use std::{collections::VecDeque, time::Instant};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Error {
    Denied,
    InvalidInput,
    Incompatible,
    Digest,
    License,
    Budget,
    Changed,
    Pending,
    Journal,
    Closed,
    Unknown,
}

fn sha256(data: &[u8]) -> [u8; 32] {
    let mut sha = [0; 32];
    sha.copy_from_slice(digest(&SHA256, data).as_ref());
    sha
}

pub struct Host<'a, T> {
    pub index: &'a ManifestIndex,
    pub store: &'a InstallStore,
    pub trust: &'a T,
}

impl<T: ReleaseVerifier> Host<'_, T> {
    fn current(&self, owner: &Registration) -> Result<SelectedRelease, Error> {
        let manifest = self.index.get(owner).ok_or(Error::Denied)?;
        let selected = self
            .store
            .selected(owner.id())
            .map_err(|_| Error::Denied)?
            .filter(|release| release.matches_registration(owner))
            .ok_or(Error::Denied)?;
        let installed = self
            .store
            .current(owner.id(), self.trust)
            .map_err(|_| Error::Denied)?
            .ok_or(Error::Denied)?;
        if !installed.matches_registration(owner)
            || !installed.matches_selection(&selected)
            || !manifest.permissions.contains(&Capability::ReadMediaAudio)
            || bounded_json::encode(manifest, MESSAGE_LIMIT).map_err(|_| Error::Denied)?
                != bounded_json::encode(installed.manifest(), MESSAGE_LIMIT)
                    .map_err(|_| Error::Denied)?
        {
            return Err(Error::Denied);
        }
        Ok(selected)
    }

    fn trusted(&self, selection: &Selection) -> bool {
        let release = &selection.release;
        self.index.get(&selection.owner).is_some()
            && verified_release(
                self.trust,
                release.id(),
                release.version(),
                release.sha256(),
            )
            .is_ok_and(|r| &r.source == release.source())
            && self
                .store
                .selected(release.id())
                .is_ok_and(|s| s.is_some_and(|s| s.same_selection(release)))
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub enum Visibility {
    Private,
    PublicReadOnly,
}

/// Already resolved by the trusted resource reader. Only private copies of
/// the input are kept, including for material eligible for checkpointing.
pub struct Bytes<'a> {
    pub id: ResourceId,
    pub visibility: Visibility,
    pub scope: &'a ReadScope,
    pub data: &'a [u8],
}

impl Bytes<'_> {
    fn check(&self, limit: usize) -> Result<(), Error> {
        if self.scope.purpose() != ReadPurpose::Component
            || self.scope.check(Instant::now()).is_err()
        {
            return Err(Error::Denied);
        }
        if self.data.len() > limit
            || self.scope.select(0, self.data.len()) != Ok(self.scope.range())
        {
            return Err(Error::InvalidInput);
        }
        Ok(())
    }
}

pub struct Request<'a> {
    /// Host-allocated identity for this independent workflow.
    pub id: u64,
    pub owner: &'a Registration,
    pub scope: Scope,
    pub pcm: Bytes<'a>,
    pub priority: Priority,
}

impl Request<'_> {
    pub fn access(&self) -> Access {
        let media = self.pcm.id;
        Access::local(
            Capability::ReadMediaAudio,
            Requester::Workflow(self.id),
            media.object,
            media.revision,
        )
        .with_source(media.source, media.account)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Progress {
    pub id: u64,
    pub frames: usize,
    pub total: usize,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Counts {
    pub frames: usize,
    pub positive: usize,
}

struct Work {
    selection: Selection,
    call: Call,
    control: Control,
    binding: Binding,
    scope: Scope,
    priority: Priority,
    pcm: Box<[u8]>,
    record: Record,
}

impl Work {
    fn live(&self) -> bool {
        !self.call.cancel_token().is_cancelled()
            && !self.call.worker().is_cancelled()
            && !self.call.deadline().is_expired()
    }

    fn check(
        &self,
        host: &Host<'_, impl ReleaseVerifier>,
        session: &Session,
        scope: Scope,
    ) -> Result<(), Error> {
        if self.live()
            && scope == self.scope
            && host.trusted(&self.selection)
            && session.is_enabled(&self.selection.owner)
            && session
                .bind(host.index, self.binding.access())
                .is_ok_and(|b| b.same_grant(&self.binding))
        {
            Ok(())
        } else {
            Err(Error::Denied)
        }
    }

    fn ready(&self) -> bool {
        self.record.counts.frames == self.pcm.len() / linear::FRAME_BYTES
    }
}

impl Drop for Work {
    fn drop(&mut self) {
        self.call.cancel_token().cancel();
    }
}

pub struct Jobs {
    profile: u64,
    budget: usize,
    selected: Vec<Selection>,
    work: VecDeque<Work>,
}

impl Jobs {
    pub fn new(profile: u64, mode: ProfileMode, payload_budget: usize) -> Result<Self, Error> {
        if mode != ProfileMode::Normal || profile == 0 {
            return Err(Error::Denied);
        }
        Ok(Self {
            profile,
            budget: payload_budget,
            selected: Vec::new(),
            work: VecDeque::new(),
        })
    }

    fn reserve(&self, bytes: usize) -> Result<(), Error> {
        if bytes > self.budget.saturating_sub(self.bytes_in_use()) {
            return Err(Error::Budget);
        }
        Ok(())
    }

    // The queue may see a new command before its next advance. A caller's
    // cancellation is final even while playback prevents background work.
    // Do not consult storage, drop paused live calls or touch the journal.
    fn reap_stopped(&mut self) {
        self.work.retain(Work::live);
    }

    /// One active item per registration prevents a single plugin filling the
    /// queue. A restart must supply fresh resource bytes, session and approval.
    pub fn start(
        &mut self,
        host: &Host<'_, impl ReleaseVerifier>,
        session: &mut Session,
        request: Request<'_>,
        persistence: Persistence<'_>,
    ) -> Result<(), Error> {
        self.reap_stopped();
        let input = &request.pcm;
        let selection = self
            .selected
            .iter()
            .find(|s| s.owner == *request.owner)
            .ok_or(Error::Denied)?;
        let model = &selection.model.approval;
        if request.id == 0
            || input.id.profile != self.profile
            || !matches!(request.scope, Scope::Normal { profile, media, .. }
                if profile == self.profile && media == input.id.object)
            || !session.is_enabled(request.owner)
            || (model.visibility == Visibility::Private && input.id.account != model.source.account)
            || !selection
                .release
                .same_selection(&host.current(request.owner)?)
        {
            return Err(Error::Denied);
        }
        if self.work.len() == COMMAND_LIMIT
            || self
                .work
                .iter()
                .any(|w| w.record.id() == request.id || w.selection.owner == *request.owner)
        {
            return Err(Error::Pending);
        }
        input.check((MEDIA_AUDIO_MAX_MS * MEDIA_AUDIO_SAMPLE_RATE / 1000 * 2) as usize)?;
        if !input.data.len().is_multiple_of(linear::FRAME_BYTES) {
            return Err(Error::InvalidInput);
        }
        self.reserve(input.data.len())?;
        let access = request.access();
        let binding = session
            .bind(host.index, access)
            .map_err(|_| Error::Denied)?;
        let call = session
            .begin(
                host.index,
                &binding,
                request.scope,
                access,
                input.scope.expires(),
            )
            .map_err(|_| Error::Denied)?;
        let record = match Record::open(&request, selection, persistence) {
            Ok(record) => record,
            Err(error) => {
                session.cancel(&call);
                return Err(error);
            }
        };
        self.work.push_back(Work {
            control: Control::new(&call),
            priority: request.priority,
            pcm: input.data.into(),
            scope: request.scope,
            selection: selection.clone(),
            record,
            call,
            binding,
        });
        Ok(())
    }

    /// At most one frame per turn. Rotation within each priority class also
    /// bounds work before cancellation takes effect. No realtime audio enters
    /// this queue and playback pressure does not trigger any I/O.
    pub fn advance(
        &mut self,
        host: &Host<'_, impl ReleaseVerifier>,
        pressure: Pressure,
    ) -> Result<Option<Progress>, Error> {
        self.work
            .retain(|w| w.live() && host.index.get(&w.selection.owner).is_some());
        let next = pressure.next_ready(
            self.work
                .iter()
                .map(|w| (!w.ready() && !w.control.paused()).then_some(w.priority)),
        );
        let Some(mut work) = next.and_then(|i| self.work.remove(i)) else {
            return Ok(None);
        };
        if !host.trusted(&work.selection) || !work.live() {
            return Err(Error::Denied);
        }
        let positive = linear::classify(
            work.selection.model.weights,
            &work.pcm,
            work.record.counts.frames,
        )
        .ok_or(Error::InvalidInput)?;
        work.record.counts.positive += usize::from(positive);
        work.record.counts.frames += 1;
        if !work.live() {
            return Err(Error::Denied);
        }
        let progress = Progress {
            id: work.record.id(),
            frames: work.record.counts.frames,
            total: work.pcm.len() / linear::FRAME_BYTES,
        };
        self.work.push_back(work);
        Ok(Some(progress))
    }

    pub fn cancel(&mut self, id: u64) -> bool {
        self.work
            .iter()
            .position(|w| w.record.id() == id)
            .and_then(|i| self.work.remove(i))
            .is_some()
    }

    /// A handle scoped to this invocation. A late cancellation cannot
    /// affect another job after resume, even with the same persistent id.
    pub fn cancellation(&self, id: u64) -> Option<CancelToken> {
        self.work
            .iter()
            .find(|w| w.record.id() == id)
            .map(|w| w.call.cancel_token().clone())
    }
}
