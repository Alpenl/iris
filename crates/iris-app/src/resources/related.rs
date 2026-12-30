//! Internal read primitive for a single already-approved dependency, plus
//! explicit per-file multi-resource selection and host-coordinated short-link
//! lease renewal. The host resolves each reference and independently authorizes
//! each object. No path, credential, directory enumeration or follow-up URL
//! request is ever exposed to the consumer or converter.
use super::{MAX_READ_BYTES, ReadError, ReadHandle, ReadPurpose, ResourceId};
use iris_base::{fs_util::new_file::content_sha256, rt::CancelToken, text::hex_encode};
use iris_core::history::valid_digest;
use std::time::{Duration, Instant};

/// The expected SHA-256 comes from the reviewed root, never from a listing,
/// a child ETag, or the child itself. Format and origin policy, graph limits
/// and the current view's exact grants remain the caller's responsibility.
/// Keep the output private until the entire selection passes its final check.
pub(super) fn append_verified(
    root: &ReadHandle,
    member: &ReadHandle,
    expected: &str,
    output: &mut Vec<u8>,
    limit: usize,
    check: impl Fn() -> Result<(), ReadError>,
) -> Result<(), ReadError> {
    let parent = root.identity();
    let item = member.identity();
    if !valid_digest(expected)
        || parent.profile != item.profile
        || parent.account != item.account
        || parent.source != item.source
        || parent.representation != item.representation
        || parent.object == item.object
        || std::mem::discriminant(&root.source.data) != std::mem::discriminant(&member.source.data)
        || [root, member].iter().any(|handle| {
            handle.purpose() != ReadPurpose::Open
                || handle.cacheable()
                || handle.range() != (0..handle.size())
                || handle.size() == 0
                || handle.identity().revision == 0
        })
    {
        return Err(ReadError::Denied);
    }
    let start = output.len();
    let size = usize::try_from(member.size()).map_err(|_| ReadError::LimitExceeded)?;
    if start.checked_add(size).is_none_or(|end| end > limit) {
        return Err(ReadError::LimitExceeded);
    }
    let verify = || {
        check()?;
        root.check_revision()?;
        member.check_revision()
    };
    verify()?;
    output
        .try_reserve_exact(size)
        .map_err(|_| ReadError::LimitExceeded)?;
    let result = (|| {
        let mut offset = 0;
        while offset < size {
            let count = (size - offset).min(MAX_READ_BYTES);
            let chunk = member.read_at(offset as u64, count)?;
            output.extend_from_slice(&chunk);
            offset += count;
            verify()?;
        }
        if hex_encode(&content_sha256(&output[start..])) != expected {
            return Err(ReadError::Changed);
        }
        verify()
    })();
    if result.is_err() {
        output.truncate(start);
    }
    result
}

/// One declared dependency of a reviewed root resource (e.g., a model texture).
/// A `None` handle means the user explicitly declined that file; no sibling or
/// directory grant is ever inferred.
pub struct RelatedMember {
    pub expected_digest: String,
    pub handle: Option<ReadHandle>,
}

/// An approved per-file set of related resources bound to one root and one view.
/// Each approved member is checked independently against `root` before any read.
pub struct RelatedSelection {
    root: ReadHandle,
    members: Vec<RelatedMember>,
    limit: usize,
    cancel: CancelToken,
}

impl RelatedSelection {
    pub fn approve(
        root: ReadHandle,
        members: Vec<RelatedMember>,
        limit: usize,
    ) -> Result<Self, ReadError> {
        root.check_revision()?;
        if root.purpose() != ReadPurpose::Open
            || root.cacheable()
            || root.range() != (0..root.size())
            || root.size() == 0
            || root.identity().revision == 0
        {
            return Err(ReadError::Denied);
        }
        let parent = root.identity();
        let mut total = 0usize;
        let mut seen_objects = Vec::new();
        for member in &members {
            let Some(handle) = &member.handle else {
                continue;
            };
            if !valid_digest(&member.expected_digest) {
                return Err(ReadError::Denied);
            }
            handle.check_revision()?;
            let item = handle.identity();
            if item.profile != parent.profile
                || item.account != parent.account
                || item.source != parent.source
                || item.representation != parent.representation
                || item.object == parent.object
                || item.revision == 0
                || handle.purpose() != ReadPurpose::Open
                || handle.cacheable()
                || handle.range() != (0..handle.size())
                || handle.size() == 0
                || std::mem::discriminant(&root.source.data)
                    != std::mem::discriminant(&handle.source.data)
                || seen_objects.contains(&item.object)
            {
                return Err(ReadError::Denied);
            }
            seen_objects.push(item.object);
            let size = usize::try_from(handle.size()).map_err(|_| ReadError::LimitExceeded)?;
            total = total
                .checked_add(size)
                .filter(|&sum| sum <= limit)
                .ok_or(ReadError::LimitExceeded)?;
        }
        let cancel = CancelToken::new();
        root.cancel.link(&cancel).map_err(|_| ReadError::Revoked)?;
        cancel.link(&root.cancel).map_err(|_| ReadError::Revoked)?;
        for member in &members {
            if let Some(handle) = &member.handle {
                handle
                    .cancel
                    .link(&cancel)
                    .map_err(|_| ReadError::Revoked)?;
                cancel
                    .link(&handle.cancel)
                    .map_err(|_| ReadError::Revoked)?;
            }
        }
        Ok(Self {
            root,
            members,
            limit,
            cancel,
        })
    }

    pub fn cancel(&self) {
        self.cancel.cancel();
    }

    /// Read all approved members in order, returning `None` for explicitly
    /// declined entries. Fails closed with zero partial output if any approved
    /// member was modified, version-swapped, revoked, or expired.
    pub fn read_all(
        &self,
        check: impl Fn() -> Result<(), ReadError>,
    ) -> Result<Vec<Option<Vec<u8>>>, ReadError> {
        let mut results = Vec::with_capacity(self.members.len());
        let mut remaining = self.limit;
        for member in &self.members {
            let Some(handle) = &member.handle else {
                results.push(None);
                continue;
            };
            let mut bytes = Vec::new();
            append_verified(
                &self.root,
                handle,
                &member.expected_digest,
                &mut bytes,
                remaining,
                &check,
            )?;
            remaining -= bytes.len();
            results.push(Some(bytes));
        }
        check()?;
        self.root.check_revision()?;
        Ok(results)
    }
}

/// Host-coordinated reader that can refresh a short-lived lease during a long
/// conversion without giving the converter any URL, credential, or retry loop.
///
/// Each window/view owns its own `CancelToken`; revoking or closing one view
/// never affects a sibling view's independent `RenewingReader`.
pub struct RenewingReader {
    current: ReadHandle,
    view: CancelToken,
    identity: ResourceId,
    size: u64,
    purpose: ReadPurpose,
    margin: Duration,
    renewals: usize,
    max_renewals: usize,
    terminated: bool,
}

impl RenewingReader {
    pub fn new(
        handle: ReadHandle,
        view: CancelToken,
        margin: Duration,
        max_renewals: usize,
    ) -> Result<Self, ReadError> {
        if view.is_cancelled() {
            return Err(ReadError::Revoked);
        }
        handle.check()?;
        view.link(&handle.cancel).map_err(|_| ReadError::Revoked)?;
        let identity = *handle.identity();
        let size = handle.size();
        let purpose = handle.purpose();
        Ok(Self {
            current: handle,
            view,
            identity,
            size,
            purpose,
            margin,
            renewals: 0,
            max_renewals,
            terminated: false,
        })
    }

    pub fn renewals(&self) -> usize {
        self.renewals
    }

    pub fn is_active(&self) -> bool {
        !self.terminated && !self.view.is_cancelled() && self.current.check().is_ok()
    }

    /// Read one chunk. If the active short-link lease is expired or within
    /// `margin` of expiry, invoke the host's `renew` callback AT MOST ONCE
    /// for this chunk. Any renewal failure, revocation, or identity/revision
    /// mismatch terminates the reader immediately (zero retry loop).
    pub fn read_at(
        &mut self,
        offset: u64,
        length: usize,
        mut renew: impl FnMut(&ResourceId) -> Result<ReadHandle, ReadError>,
    ) -> Result<Vec<u8>, ReadError> {
        if self.terminated || self.view.is_cancelled() {
            self.terminated = true;
            return Err(ReadError::Revoked);
        }
        let needs_renewal = match self.current.check() {
            Err(ReadError::Expired) => true,
            Err(other) => {
                self.terminated = true;
                return Err(other);
            }
            Ok(()) => {
                self.current
                    .expires()
                    .saturating_duration_since(Instant::now())
                    <= self.margin
            }
        };
        if needs_renewal {
            self.attempt_renew(&mut renew)?;
        }
        match self.current.read_at(offset, length) {
            Ok(bytes) => Ok(bytes),
            Err(ReadError::Expired) if !needs_renewal => {
                self.attempt_renew(&mut renew)?;
                self.current.read_at(offset, length).inspect_err(|_| {
                    self.terminated = true;
                })
            }
            Err(error) => {
                self.terminated = true;
                Err(error)
            }
        }
    }

    fn attempt_renew(
        &mut self,
        renew: &mut impl FnMut(&ResourceId) -> Result<ReadHandle, ReadError>,
    ) -> Result<(), ReadError> {
        if self.view.is_cancelled() {
            self.terminated = true;
            return Err(ReadError::Revoked);
        }
        if self.renewals >= self.max_renewals {
            self.terminated = true;
            return Err(ReadError::Expired);
        }
        let next = match renew(&self.identity) {
            Ok(handle) => handle,
            Err(error) => {
                self.terminated = true;
                return Err(error);
            }
        };
        if next.identity() != &self.identity
            || next.size() != self.size
            || next.purpose() != self.purpose
            || next.range() != self.current.range()
            || next.check().is_err()
        {
            self.terminated = true;
            return Err(ReadError::Denied);
        }
        if self.view.link(&next.cancel).is_err() {
            self.terminated = true;
            return Err(ReadError::Revoked);
        }
        self.current = next;
        self.renewals += 1;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
