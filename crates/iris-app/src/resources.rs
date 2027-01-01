//! Host-owned, synchronous read capabilities. Only the application keeps the source.
//! Dispatch reads on a managed I/O worker. Neither URLs nor credentials go to viewers.
pub mod archive;
pub mod hls;
mod http;
pub mod related;

use std::{
    ops::Range,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};

pub use http::{HttpDestination, HttpSelection, http_scope, strong_http_revision};
pub use iris_base::net::http_auth::{AuthError, HttpAuth, SecretString};
use iris_base::{fs_util::selected_file::SelectedFile, rt::CancelToken};
use iris_core::resource::ReadScope;
pub use iris_core::resource::{MAX_READ_BYTES, ReadError, ReadPurpose, ResourceId};

enum Data {
    Bytes(Arc<[u8]>),
    File(SelectedFile),
    Http(Box<http::Remote>),
}

/// One immutable representation, for one account login and installation. Construct a
/// fresh source after reauthentication, even for the same logical resource.
struct Selected {
    id: ResourceId,
    size: u64,
    data: Data,
    cancel: CancelToken,
    cacheable: AtomicBool,
}

impl Selected {
    fn resume_binding(&self) -> Option<[u8; 32]> {
        if self.cancel.is_cancelled() || !self.cacheable.load(Ordering::Acquire) {
            return None;
        }
        match &self.data {
            Data::Http(remote) => remote.resume_binding(&self.id),
            Data::Bytes(_) | Data::File(..) => None,
        }
    }
}

/// Trusted application side of the boundary. Never give this to a consumer.
/// On logout, account switch, view teardown or permission withdrawal call revoke_all.
pub struct ReadSource(Arc<Selected>);

impl ReadSource {
    /// Already acquired immutable bytes, including documents and untitled objects.
    pub fn from_bytes(id: ResourceId, bytes: Arc<[u8]>) -> Self {
        Self::new(
            id,
            bytes.len() as u64,
            Data::Bytes(bytes),
            CancelToken::new(),
        )
    }

    /// Accept an already authorized open file, never a path or a directory.
    pub fn from_file(id: ResourceId, file: SelectedFile) -> Result<Self, ReadError> {
        file.verify().map_err(file_error)?;
        Ok(Self::new(
            id,
            file.stamp().len(),
            Data::File(file),
            CancelToken::new(),
        ))
    }

    pub fn size(&self) -> u64 {
        self.0.size
    }

    /// Pin the host-selected transport and strong revision. Performs no I/O.
    pub fn from_http(id: ResourceId, selection: HttpSelection<'_>) -> Result<Self, ReadError> {
        let (cancel, size) = (CancelToken::new(), selection.size);
        Ok(Self::new(
            id,
            size,
            Data::Http(Box::new(http::Remote::new(selection, cancel.clone())?)),
            cancel,
        ))
    }

    fn new(id: ResourceId, size: u64, data: Data, cancel: CancelToken) -> Self {
        Self(Arc::new(Selected {
            id,
            size,
            data,
            cancel,
            cacheable: AtomicBool::new(true),
        }))
    }

    /// Disable reuse for this authority and all its readers, including existing ones.
    #[must_use]
    pub fn no_store(self) -> Self {
        self.0.cacheable.store(false, Ordering::Release);
        self.clear_cache();
        self
    }

    /// Drop only transient HTTP data. User-selected files, verified prefixes
    /// and the underlying read permissions have independent lifetimes.
    pub fn clear_cache(&self) {
        if let Data::Http(remote) = &self.0.data {
            remote.clear_cache();
        }
    }

    /// Check the host's selected profile before involving a durable writer.
    pub fn profile_id(&self) -> u64 {
        self.0.id.profile
    }

    /// Compare a host selection with the expected resource before granting access.
    pub fn identity(&self) -> &ResourceId {
        &self.0.id
    }

    pub(crate) fn resume_candidate(&self) -> Option<([u8; 32], u64)> {
        Some((self.0.resume_binding()?, self.0.size))
    }

    /// Commit a single explicit user decision for this consumer and purpose.
    /// One grant can perform several reads but cannot mint another grant.
    pub fn grant(
        &self,
        purpose: ReadPurpose,
        range: Range<u64>,
        expires: Instant,
    ) -> Result<ReadHandle, ReadError> {
        let scope = ReadScope::new(self.0.size, purpose, range, expires, Instant::now())?;
        let cancel = self.0.cancel.child().map_err(|_| ReadError::Revoked)?;
        Ok(ReadHandle {
            source: Arc::clone(&self.0),
            scope,
            cancel,
            members: None,
        })
    }

    /// A paused foreground consumer may be waiting on a command rather than
    /// a live socket. Wake it on withdrawal as well, without exposing a token
    /// that could mint readers or cancel the granting session.
    pub fn on_revoke(
        &self,
        wake: impl Fn() + Send + Sync + 'static,
    ) -> Result<iris_base::rt::CancelCallbackRegistration, ReadError> {
        self.0
            .cancel
            .register_callback(Arc::new(wake))
            .map_err(|_| ReadError::Revoked)
    }

    pub fn revoke_all(&self) {
        self.0.cancel.cancel();
    }

    pub fn is_revoked(&self) -> bool {
        self.0.cancel.is_cancelled()
    }

    /// Tie this exact selection to the granting session or the owning window.
    /// Revoking the selection does not cancel the parent or sibling selections.
    pub fn revoke_with(&self, owner: &CancelToken) -> Result<(), ReadError> {
        owner.link(&self.0.cancel).map_err(|_| ReadError::Revoked)
    }
}

/// Opaque to the consumer. No source navigation, renewal, persistence or write access.
pub struct ReadHandle {
    source: Arc<Selected>,
    scope: ReadScope,
    cancel: CancelToken,
    members: Option<[(CancelToken, Instant); 2]>,
}

impl Drop for ReadHandle {
    fn drop(&mut self) {
        self.revoke();
    }
}

impl ReadHandle {
    pub fn identity(&self) -> &ResourceId {
        &self.source.id
    }

    pub fn size(&self) -> u64 {
        self.source.size
    }

    pub fn range(&self) -> Range<u64> {
        self.scope.range()
    }

    pub fn expires(&self) -> Instant {
        self.scope.expires()
    }

    pub fn purpose(&self) -> ReadPurpose {
        self.scope.purpose()
    }

    pub fn cacheable(&self) -> bool {
        self.source.cacheable.load(Ordering::Acquire)
    }

    /// Stable IDs alone do not prove the same permission domain or login.
    pub fn same_authority(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.source, &other.source)
    }

    /// A durable checkpoint is only available for anonymous, immutable HTTP
    /// selections in a real ordinary profile. It conveys no read authority.
    pub(crate) fn resume_binding(&self) -> Option<[u8; 32]> {
        self.may_retain()
            .then(|| self.source.resume_binding())
            .flatten()
    }

    /// A pause revokes the individual request. The parent permission, expiry
    /// and no-store decision still govern whether the file may be retained.
    pub(crate) fn may_retain(&self) -> bool {
        self.purpose() == ReadPurpose::Download
            && self.members.is_none()
            && self.cacheable()
            && !self.source.cancel.is_cancelled()
            && self.scope.check(Instant::now()).is_ok()
    }

    pub fn revoke(&self) {
        self.cancel.cancel();
    }

    /// Withdraw only this read (e.g. a scrolled-out thumbnail). The
    /// source and other grants remain live for a subsequent visible row.
    pub fn cancel_with(&self, consumer: &CancelToken) -> Result<(), ReadError> {
        consumer.link(&self.cancel).map_err(|_| ReadError::Revoked)
    }

    pub(super) fn is_open_full(&self) -> bool {
        self.is_full_for(ReadPurpose::Open)
    }

    /// A fresh save decision must be distinct from the non-retainable
    /// handles used to review and play the exact same resources.
    fn is_full_for(&self, purpose: ReadPurpose) -> bool {
        self.purpose() == purpose
            && self.range() == (0..self.size())
            && self.identity().revision != 0
            && match purpose {
                ReadPurpose::Open => !self.cacheable(),
                ReadPurpose::Download => self.may_retain(),
                ReadPurpose::Preview | ReadPurpose::Component => false,
            }
    }

    pub(super) fn link_bidirectional(&self, cancel: &CancelToken) -> Result<(), ReadError> {
        self.cancel.link(cancel).map_err(|_| ReadError::Revoked)?;
        cancel.link(&self.cancel).map_err(|_| ReadError::Revoked)
    }

    pub(super) fn narrow_expiry(
        &mut self,
        expires: Instant,
        now: Instant,
    ) -> Result<(), ReadError> {
        self.scope = ReadScope::new(self.size(), self.purpose(), self.range(), expires, now)?;
        Ok(())
    }

    pub(super) fn same_scope_as(&self, other: &Self) -> bool {
        let (a, b) = (self.identity(), other.identity());
        (a.profile, a.account, a.source, a.representation)
            == (b.profile, b.account, b.source, b.representation)
            && a.object != b.object
            && std::mem::discriminant(&self.source.data)
                == std::mem::discriminant(&other.source.data)
    }

    pub(crate) fn cancellation(&self) -> CancelToken {
        self.cancel.clone()
    }

    /// An internal download transfer, never a new consumer authorization. Its
    /// recipients must each pass their own check immediately before delivery.
    pub(crate) fn shared_read(&self, other: &Self, range: Range<u64>) -> Result<Self, ReadError> {
        self.check()?;
        other.check()?;
        if !self.same_authority(other)
            || self.cancel.same_token(&other.cancel)
            || !self.cacheable()
            || self.members.is_some()
            || other.members.is_some()
            || self.purpose() != ReadPurpose::Download
            || other.purpose() != ReadPurpose::Download
        {
            return Err(ReadError::Denied);
        }
        let len = range
            .end
            .checked_sub(range.start)
            .ok_or(ReadError::InvalidRange)
            .and_then(|n| usize::try_from(n).map_err(|_| ReadError::LimitExceeded))?;
        self.scope.select(range.start, len)?;
        other.scope.select(range.start, len)?;
        let expires = self.scope.expires().max(other.scope.expires());
        let mut transfer =
            ReadSource(Arc::clone(&self.source)).grant(self.purpose(), range, expires)?;
        transfer.members = Some([
            (self.cancellation(), self.scope.expires()),
            (other.cancellation(), other.scope.expires()),
        ]);
        transfer.check()?;
        Ok(transfer)
    }

    pub fn check(&self) -> Result<(), ReadError> {
        self.check_readers()?;
        (self.members.is_none() || self.cacheable())
            .then_some(())
            .ok_or(ReadError::Denied)
    }

    /// A response may disable reuse while an approved transfer is in flight.
    /// Cancellation still depends on the live readers, not the cache policy.
    pub(crate) fn check_readers(&self) -> Result<(), ReadError> {
        if self.source.cancel.is_cancelled() || self.cancel.is_cancelled() {
            return Err(ReadError::Revoked);
        }
        let now = Instant::now();
        self.scope.check(now)?;
        self.members
            .as_ref()
            .is_none_or(|m| m.iter().any(|(t, end)| !t.is_cancelled() && now < *end))
            .then_some(())
            .ok_or(ReadError::Revoked)
    }

    /// Check the original descriptor. A different version invalidates all
    /// readers of this selection, even if its byte count is unchanged.
    fn check_revision(&self) -> Result<(), ReadError> {
        self.check()?;
        if let Data::File(file) = &self.source.data {
            if let Err(error) = file.verify() {
                self.source.cancel.cancel();
                return Err(file_error(error));
            }
            self.check()?;
        }
        Ok(())
    }

    /// Absolute offsets, exact positive length. No implicit full fetch on a failed range.
    pub fn read_at(&self, offset: u64, length: usize) -> Result<Vec<u8>, ReadError> {
        self.check()?;
        let req = self.scope.select(offset, length)?;
        let result = match &self.source.data {
            // The scope is bounded by this immutable allocation's usize length.
            Data::Bytes(bytes) => Ok(bytes[req.start as usize..req.end as usize].to_vec()),
            Data::File(file) => {
                let mut bytes = vec![0; length];
                file.read_exact_at(req.start, &mut bytes)
                    .map(|()| bytes)
                    .map_err(file_error)
            }
            Data::Http(remote) => remote.read(req, self),
        };
        // open_stream_once rejects a redirect with Location before returning
        // headers. Treat that protocol failure like a changed representation:
        // no other reader may serve a cached range for the rejected selection.
        if matches!(
            result,
            Err(ReadError::Changed | ReadError::Denied | ReadError::InvalidResponse)
        ) {
            self.source.cancel.cancel();
            return result;
        }
        // Recheck authority. An internal transfer that discovers no-store
        // still owes its first live save the response. Download checks reuse
        // at each delivery. A new combined request still requires check().
        self.check_readers()?;
        result
    }
}

fn file_error(error: std::io::Error) -> ReadError {
    use std::io::ErrorKind;
    match error.kind() {
        ErrorKind::UnexpectedEof | ErrorKind::InvalidData => ReadError::Changed,
        ErrorKind::PermissionDenied => ReadError::Denied,
        _ => ReadError::Transport,
    }
}

#[cfg(test)]
mod tests;
