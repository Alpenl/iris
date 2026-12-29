//! One fresh guest and one execution budget for a complete user action.
//! Continuations stay inside the same checked installation and input.
use super::{Executor, Guest, Mode, guest::Gate, window};
use crate::{
    Capability,
    catalog::{LocalTrust, viewers::trusted},
    install::{InstallStore, InstalledPackage, SelectedRelease},
    runtime::{Completion, Invocation},
};
use iris_api::v2::{
    CHUNK_LIMIT, ErrorCode, HostCommand, HostEvent, Id, MESSAGE_LIMIT, Reply, VIEWER_MAX_BYTES,
    VIEWER_MAX_READS, ViewerInput, ViewerResult, WireU64,
};
use iris_base::bounded_json;
use iris_core::resource::{ReadError, ReadPurpose, ReadScope};
use std::{
    sync::atomic::{AtomicU64, Ordering},
    time::Instant,
};

type Reader = Box<dyn FnMut(u64, usize) -> Result<Vec<u8>, ReadError> + Send>;

#[cfg(test)]
mod tests;

pub(crate) struct ViewerWork {
    bounds: ReadScope,
    input: ViewerInput,
    extension: Option<String>,
    reader: Reader,
    calls: usize,
    bytes: usize,
}

fn ids() -> Result<(Id, Id), ErrorCode> {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let request = NEXT
        .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
            n.checked_add(2).filter(|&next| next <= i64::MAX as u64)
        })
        .map_err(|_| ErrorCode::QuotaExceeded)?;
    Ok((Id(request), Id(request + 1)))
}

impl ViewerWork {
    pub(crate) fn new(
        size: u64,
        deadline: Instant,
        extension: Option<String>,
        locator: Option<String>,
        reader: Reader,
    ) -> Result<Self, ErrorCode> {
        let bounds = ReadScope::new(size, ReadPurpose::Open, 0..size, deadline, Instant::now())
            .map_err(|_| ErrorCode::Timeout)?;
        let (request_id, blob) = ids()?;
        let input = ViewerInput {
            request_id,
            blob,
            locator,
            size: WireU64(size),
            offset: WireU64(0),
            len: size.min(CHUNK_LIMIT as u64) as u32,
        };
        input.validate().map_err(|_| ErrorCode::InvalidArgument)?;
        Ok(Self {
            bounds,
            input,
            extension,
            reader,
            calls: 0,
            bytes: 0,
        })
    }

    fn read(&mut self) -> Result<Vec<u8>, ErrorCode> {
        let len = self.input.len as usize;
        let offset = self.input.offset.0;
        self.bounds
            .check(Instant::now())
            .map_err(|_| ErrorCode::Timeout)?;
        self.bounds
            .select(offset, len)
            .map_err(|_| ErrorCode::RangeInvalid)?;
        if self.calls >= VIEWER_MAX_READS || len > VIEWER_MAX_BYTES - self.bytes {
            return Err(ErrorCode::QuotaExceeded);
        }
        self.calls += 1;
        self.bytes += len;
        let bytes = (self.reader)(offset, len).map_err(|error| match error {
            ReadError::Changed => ErrorCode::StaleHandle,
            ReadError::Expired | ReadError::Revoked => ErrorCode::Cancelled,
            ReadError::Denied => ErrorCode::Denied,
            ReadError::InvalidRange => ErrorCode::RangeInvalid,
            ReadError::LimitExceeded => ErrorCode::QuotaExceeded,
            ReadError::Transport | ReadError::InvalidResponse => ErrorCode::IoError,
        })?;
        if bytes.len() != len {
            return Err(ErrorCode::RangeInvalid);
        }
        Ok(bytes)
    }
}

pub(super) struct Blob {
    pub id: Id,
    pub bytes: Vec<u8>,
    pub remaining: usize,
    selected: SelectedRelease,
    trust: LocalTrust,
}

impl Blob {
    pub fn owns(&self, id: i64) -> bool {
        id > 0 && self.id.0 == id as u64 && trusted(&self.trust, &self.selected)
    }
}

struct Authority<'a> {
    package: &'a InstalledPackage,
    trust: &'a LocalTrust,
    store: &'a InstallStore,
    selected: &'a SelectedRelease,
    job: &'a Invocation,
}

impl Authority<'_> {
    fn check(&self, executor: &Executor) -> Result<(), ErrorCode> {
        executor.check(self.package, self.trust, self.job)?;
        let selected = self
            .store
            .selected(self.selected.id())
            .map_err(|_| ErrorCode::StaleHandle)?
            .ok_or(ErrorCode::StaleHandle)?;
        if !selected.same_selection(self.selected) || !self.package.matches_selection(&selected) {
            return Err(ErrorCode::StaleHandle);
        }
        self.job.check()
    }
}

impl Executor {
    pub(crate) fn view_resource(
        &mut self,
        package: &InstalledPackage,
        trust: &LocalTrust,
        invocation: Invocation,
        work: ViewerWork,
        store: &InstallStore,
        selected: &SelectedRelease,
    ) -> Completion {
        invocation.exchange_viewer(|job| {
            let authority = Authority {
                package,
                trust,
                store,
                selected,
                job,
            };
            let result = self.run_viewer(authority, work);
            // No guest state or control instance survives a private input.
            self.active = None;
            result
        })
    }

    fn run_viewer(
        &mut self,
        auth: Authority<'_>,
        mut work: ViewerWork,
    ) -> Result<Vec<u8>, ErrorCode> {
        let manifest = auth.package.manifest();
        if auth.job.capability() != Capability::ReadSelectedResource
            || !manifest.supports_viewer()
            || !auth.package.matches_registration(auth.job.registration())
            || !auth.job.manifest_matches(manifest)
        {
            return Err(ErrorCode::Denied);
        }
        let spec = manifest.viewer.as_ref().ok_or(ErrorCode::Unsupported)?;
        let mut guest: Option<Guest> = None;
        loop {
            auth.check(self)?;
            if let Some(guest) = &guest {
                guest.check_viewer()?;
            }
            let bytes = work.read()?;
            auth.check(self)?;
            if guest.is_none() {
                if !spec.matches(work.extension.as_deref(), &bytes) {
                    return Err(ErrorCode::Unsupported);
                }
                self.prepare(auth.package, auth.trust, auth.job)?;
                let active = self.active.as_mut().ok_or(ErrorCode::Internal)?;
                active.control = None;
                guest = Some(Guest::open(
                    &self.timer.engine,
                    &active.code,
                    Gate::new(auth.job.call(), &self.timer),
                    Mode::Viewer,
                )?);
                auth.check(self)?;
            }
            let event = window(
                auth.job.scope(),
                HostEvent::ViewerInput {
                    input: work.input.clone(),
                },
            )?;
            let blob = Blob {
                id: work.input.blob,
                remaining: bytes.len(),
                bytes,
                trust: auth.trust.clone(),
                selected: auth.selected.clone(),
            };
            let reply = guest
                .as_mut()
                .ok_or(ErrorCode::Internal)?
                .invoke_viewer(&event, blob)?;
            auth.check(self)?;
            match continuation(&reply, &work.input)? {
                None => return Ok(reply),
                Some((offset, len)) => {
                    work.input.offset = offset;
                    work.input.len = len;
                    (work.input.request_id, work.input.blob) = ids()?;
                    work.input.validate().map_err(|_| ErrorCode::RangeInvalid)?;
                }
            }
        }
    }
}

/// Keep the original, validated terminal reply for the common completion
/// decoder. A guest error cannot request another read or fault a transport.
fn continuation(bytes: &[u8], input: &ViewerInput) -> Result<Option<(WireU64, u32)>, ErrorCode> {
    let reply: Reply<HostCommand> =
        bounded_json::decode_exact(bytes, MESSAGE_LIMIT).map_err(|_| ErrorCode::InvalidArgument)?;
    let commands = match reply {
        Reply::Error { error } => {
            if error.message.len() > 1024 || ErrorCode::from_i32(error.code).is_none() {
                return Err(ErrorCode::InvalidArgument);
            }
            return Ok(None);
        }
        Reply::Ok { ok } => ok,
    };
    let [HostCommand::ViewerResult { request_id, result }] = commands.as_slice() else {
        return Err(ErrorCode::Denied);
    };
    if *request_id != input.request_id {
        return Err(ErrorCode::StaleHandle);
    }
    result.validate_for(input).map_err(|_| match result {
        ViewerResult::Read { len, .. } if *len as usize > CHUNK_LIMIT => ErrorCode::QuotaExceeded,
        ViewerResult::Read { .. } => ErrorCode::RangeInvalid,
        ViewerResult::Display { .. } => ErrorCode::InvalidArgument,
    })?;
    match result {
        ViewerResult::Read { offset, len } => Ok(Some((*offset, *len))),
        ViewerResult::Display { .. } => Ok(None),
    }
}
