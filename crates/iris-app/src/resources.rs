//! Host-owned, synchronous read capabilities. Only the application keeps the source.
//! Dispatch reads on a managed I/O worker. Neither URLs nor credentials go to viewers.
mod http;

use std::{
    ops::Range,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};

pub use http::{HttpDestination, HttpSelection, http_scope, strong_http_revision};
use iris_base::rt::CancelToken;
use iris_core::resource::ReadScope;
pub use iris_core::resource::{MAX_READ_BYTES, ReadError, ReadPurpose, ResourceId};

enum Data {
    Bytes(Arc<[u8]>),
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

    /// Pin the host-selected transport and strong revision. Performs no I/O.
    pub fn from_http(id: ResourceId, selection: HttpSelection<'_>) -> Result<Self, ReadError> {
        let cancel = CancelToken::new();
        let size = selection.size;
        let remote = http::Remote::new(selection, cancel.clone())?;
        Ok(Self::new(id, size, Data::Http(Box::new(remote)), cancel))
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

    pub fn revoke_all(&self) {
        self.0.cancel.cancel();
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

    pub fn revoke(&self) {
        self.cancel.cancel();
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
        let length = range
            .end
            .checked_sub(range.start)
            .ok_or(ReadError::InvalidRange)?;
        let length = usize::try_from(length).map_err(|_| ReadError::LimitExceeded)?;
        self.scope.select(range.start, length)?;
        other.scope.select(range.start, length)?;
        let mut transfer = ReadSource(Arc::clone(&self.source)).grant(
            self.purpose(),
            range,
            self.scope.expires().max(other.scope.expires()),
        )?;
        transfer.members = Some([
            (self.cancellation(), self.scope.expires()),
            (other.cancellation(), other.scope.expires()),
        ]);
        transfer.check()?;
        Ok(transfer)
    }

    pub fn check(&self) -> Result<(), ReadError> {
        if self.source.cancel.is_cancelled() || self.cancel.is_cancelled() {
            return Err(ReadError::Revoked);
        }
        let now = Instant::now();
        self.scope.check(now)?;
        if let Some(members) = &self.members {
            if !self.cacheable() {
                return Err(ReadError::Denied);
            }
            if !members
                .iter()
                .any(|(token, end)| !token.is_cancelled() && now < *end)
            {
                return Err(ReadError::Revoked);
            }
        }
        Ok(())
    }

    /// Absolute offsets, exact positive length. No implicit full fetch on a failed range.
    pub fn read_at(&self, offset: u64, length: usize) -> Result<Vec<u8>, ReadError> {
        self.check()?;
        let requested = self.scope.select(offset, length)?;
        let result = match &self.source.data {
            Data::Bytes(bytes) => {
                // The scope is bounded by this immutable allocation's usize length.
                Ok(bytes[requested.start as usize..requested.end as usize].to_vec())
            }
            Data::Http(remote) => remote.read(requested, self),
        };
        // Rejected credentials or a changed revision invalidate every old reader,
        // even if the triggering reader was cancelled while the request ran.
        if matches!(result, Err(ReadError::Changed | ReadError::Denied)) {
            self.source.cancel.cancel();
            return result;
        }
        // The authority may have changed between request and delivery.
        self.check()?;
        result
    }
}

#[cfg(test)]
mod tests;
