//! Identity and byte limits for a single read authorization. No locator or credentials.
use std::{fmt, ops::Range, time::Instant};

/// Host-assigned identifiers. A transport URL, filename or byte count is never an identity.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ResourceId {
    pub profile: u64,
    pub account: u64,
    pub source: u64,
    pub object: u64,
    pub revision: u64,
    pub representation: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadPurpose {
    Open,
    Preview,
    Component,
    Download,
}

/// Maximum allocation for one request, independent of the selected object's size.
pub const MAX_READ_BYTES: usize = 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadError {
    Denied,
    Revoked,
    Expired,
    Changed,
    InvalidRange,
    LimitExceeded,
    InvalidResponse,
    Transport,
}

impl fmt::Display for ReadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Denied => "resource access denied",
            Self::Revoked => "resource authorization revoked",
            Self::Expired => "resource authorization expired",
            Self::Changed => "resource revision changed",
            Self::InvalidRange => "read outside authorized range",
            Self::LimitExceeded => "read exceeds byte budget",
            Self::InvalidResponse => "unexpected resource response",
            Self::Transport => "resource request failed",
        })
    }
}

impl std::error::Error for ReadError {}

/// Bounds of a single user decision. End offsets and the deadline are exclusive.
pub struct ReadScope {
    purpose: ReadPurpose,
    bytes: Range<u64>,
    expires: Instant,
}

impl ReadScope {
    pub fn new(
        size: u64,
        purpose: ReadPurpose,
        bytes: Range<u64>,
        expires: Instant,
        now: Instant,
    ) -> Result<Self, ReadError> {
        if bytes.end > size || bytes.start > bytes.end || (size != 0 && bytes.is_empty()) {
            return Err(ReadError::InvalidRange);
        }
        let scope = Self {
            purpose,
            bytes,
            expires,
        };
        scope.check(now)?;
        Ok(scope)
    }

    pub fn purpose(&self) -> ReadPurpose {
        self.purpose
    }

    pub fn range(&self) -> Range<u64> {
        self.bytes.clone()
    }

    pub fn expires(&self) -> Instant {
        self.expires
    }

    pub fn check(&self, now: Instant) -> Result<(), ReadError> {
        if now >= self.expires {
            return Err(ReadError::Expired);
        }
        Ok(())
    }

    /// Reject rather than clip. A caller can never mistake a prefix for a complete read.
    pub fn select(&self, offset: u64, length: usize) -> Result<Range<u64>, ReadError> {
        if length > MAX_READ_BYTES {
            return Err(ReadError::LimitExceeded);
        }
        let end = offset
            .checked_add(length as u64)
            .ok_or(ReadError::InvalidRange)?;
        if length == 0 || offset < self.bytes.start || end > self.bytes.end {
            return Err(ReadError::InvalidRange);
        }
        Ok(offset..end)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn an_interior_grant_never_expands_to_the_entire_object() {
        let now = Instant::now();
        let deadline = now + Duration::from_secs(60);
        let scope = ReadScope::new(100, ReadPurpose::Preview, 40..50, deadline, now).unwrap();
        assert_eq!(scope.select(40, 10), Ok(40..50));
        assert_eq!(scope.select(49, 1), Ok(49..50));
        for (offset, length) in [(39, 1), (40, 0), (40, 11), (50, 1), (u64::MAX, 1)] {
            assert_eq!(scope.select(offset, length), Err(ReadError::InvalidRange));
        }
        assert_eq!(scope.check(deadline), Err(ReadError::Expired));
        assert!(ReadScope::new(100, ReadPurpose::Preview, 40..101, deadline, now).is_err());
        assert!(ReadScope::new(100, ReadPurpose::Preview, 50..50, deadline, now).is_err());
        assert!(ReadScope::new(100, ReadPurpose::Preview, 0..100, now, now).is_err());
    }

    #[test]
    fn large_objects_never_imply_large_allocations_or_wrapping_offsets() {
        let now = Instant::now();
        let scope = ReadScope::new(
            u64::MAX,
            ReadPurpose::Download,
            0..u64::MAX,
            now + Duration::from_secs(10),
            now,
        )
        .unwrap();
        assert_eq!(
            scope.select(0, MAX_READ_BYTES),
            Ok(0..MAX_READ_BYTES as u64)
        );
        assert_eq!(
            scope.select(0, MAX_READ_BYTES + 1),
            Err(ReadError::LimitExceeded)
        );
        assert_eq!(scope.select(u64::MAX - 1, 2), Err(ReadError::InvalidRange));
    }
}
