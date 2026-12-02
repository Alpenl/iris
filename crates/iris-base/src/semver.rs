//! Strict `MAJOR.MINOR.PATCH` semantic version parser shared by `iris-updater`
//! and `iris-plugin-host` without pulling archive/network dependencies into `iris-core`.

use std::cmp::Ordering;
use std::fmt;

/// Strict `MAJOR.MINOR.PATCH` semantic version (pre-release suffixes rejected).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SemVer {
    pub major: u32,
    pub minor: u32,
    pub patch: u32,
}

impl Ord for SemVer {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.major, self.minor, self.patch).cmp(&(other.major, other.minor, other.patch))
    }
}

impl PartialOrd for SemVer {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl fmt::Display for SemVer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

/// Parses a stable `vX.Y.Z` or `X.Y.Z` release version, rejecting pre-releases (`-rc`, `+meta`).
pub fn parse_semver(raw: &str) -> Option<SemVer> {
    let clean = raw.trim().strip_prefix('v').unwrap_or(raw.trim());
    if clean.is_empty() || clean.contains('-') || clean.contains('+') {
        return None;
    }
    let mut parts = clean.split('.');
    let parse_part = |s: &str| -> Option<u32> {
        if s.is_empty()
            || (s.len() > 1 && s.starts_with('0'))
            || !s.bytes().all(|b| b.is_ascii_digit())
        {
            return None;
        }
        s.parse::<u32>().ok()
    };
    let major = parse_part(parts.next()?)?;
    let minor = parse_part(parts.next()?)?;
    let patch = parse_part(parts.next()?)?;
    if parts.next().is_some() {
        return None;
    }
    Some(SemVer {
        major,
        minor,
        patch,
    })
}
