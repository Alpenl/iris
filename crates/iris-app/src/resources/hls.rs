//! Finite HLS playback from already approved local resources. Only the host
//! sees the playlist and selects each separate grant. No URL resolution,
//! retries, speculative segment requests, cache or offline rights.
use super::{CancelToken, Data, MAX_READ_BYTES, ReadError, ReadHandle, ReadPurpose, ReadScope};
use iris_base::{fs_util::new_file::content_sha256, text::hex_encode};
use std::{
    net::SocketAddr,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};
use url::Url;

mod playlist;
#[cfg(test)]
mod tests;
mod transport;

pub const MAX_MANIFEST_BYTES: usize = 64 * 1024;
pub const MAX_SEGMENT_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_VOD_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_SEGMENTS: usize = 32;

type Result<T> = std::result::Result<T, ReadError>;

/// A reviewed root commits to an ordered set of leaf names, without
/// conferring any permission to list siblings or read those objects.
pub struct Plan {
    root: ReadHandle,
    playlist: playlist::Playlist,
}

fn target(reader: &ReadHandle) -> Result<(&Url, SocketAddr)> {
    reader.check()?;
    if reader.purpose() != ReadPurpose::Open
        || reader.cacheable()
        || reader.range() != (0..reader.size())
        || reader.identity().account != 0
        || reader.identity().source == 0
        || reader.identity().object == 0
        || reader.identity().revision == 0
    {
        return Err(ReadError::Denied);
    }
    let Data::Http(remote) = &reader.source.data else {
        return Err(ReadError::Denied);
    };
    remote.local_vod_target()
}

impl Plan {
    /// Reads the small manifest only, on a managed I/O worker.
    pub fn open(root: ReadHandle) -> Result<Self> {
        let (url, _) = target(&root)?;
        if !url.path().rsplit('/').next().is_some_and(|leaf| {
            leaf.rsplit_once('.')
                .is_some_and(|(stem, ext)| !stem.is_empty() && ext.eq_ignore_ascii_case("m3u8"))
        }) {
            return Err(ReadError::Denied);
        }
        if root.size() > MAX_MANIFEST_BYTES as u64 {
            return Err(ReadError::LimitExceeded);
        }
        let playlist = playlist::parse(&root.read_at(0, root.size() as usize)?)?;
        root.check()?;
        Ok(Self { root, playlist })
    }

    pub fn check(&self) -> Result<()> {
        self.root.check()
    }

    pub fn is_active(&self) -> bool {
        self.check().is_ok()
    }

    /// Reopening the same row or URL is a different authorization.
    pub fn authorized_by(&self, source: &super::ReadSource) -> bool {
        self.is_active() && std::sync::Arc::ptr_eq(&self.root.source, &source.0)
    }

    pub fn names(&self) -> &[String] {
        if self.is_active() {
            &self.playlist.names
        } else {
            &[]
        }
    }

    /// Declared time only. Actual media duration comes from the decoder.
    pub fn duration(&self) -> Duration {
        self.playlist.duration
    }

    /// After independent confirmation of every selected object and byte
    /// count. Checks the whole set before any segment can be requested.
    pub fn approve(self, mut segments: Vec<ReadHandle>) -> Result<Vod> {
        let (root, peer) = target(&self.root)?;
        let id = self.root.identity();
        let (folder, _) = root.path().rsplit_once('/').ok_or(ReadError::Denied)?;
        if segments.len() != self.playlist.names.len() {
            return Err(ReadError::Denied);
        }
        let mut expires = self.root.scope.expires();
        let mut total = 0u64;
        for (index, (segment, name)) in segments.iter().zip(&self.playlist.names).enumerate() {
            let (url, addr) = target(segment)?;
            let item = segment.identity();
            if addr != peer
                || url.origin() != root.origin()
                || url.path().rsplit_once('/') != Some((folder, name.as_str()))
                || item.profile != id.profile
                || item.source != id.source
                || item.representation != id.representation
                || item.object == id.object
                || segments[..index]
                    .iter()
                    .any(|prior| prior.identity().object == item.object)
            {
                return Err(ReadError::Denied);
            }
            let size = segment.size();
            if size > MAX_SEGMENT_BYTES as u64 {
                return Err(ReadError::LimitExceeded);
            }
            if size == 0 || !size.is_multiple_of(transport::PACKET as u64) {
                return Err(ReadError::InvalidResponse);
            }
            total += size;
            if total > MAX_VOD_BYTES as u64 {
                return Err(ReadError::LimitExceeded);
            }
            expires = expires.min(segment.scope.expires());
        }

        // Narrow the in-flight deadline as well. Losing one authority must
        // interrupt a blocked read on any other, without touching the owner's
        // session or a different grant for the same source.
        let cancel = CancelToken::new();
        for handle in std::iter::once(&self.root).chain(&segments) {
            // CancelToken links are weak and cancellation is idempotent.
            // Include direct grant withdrawal as well as source revocation.
            handle
                .cancel
                .link(&cancel)
                .map_err(|_| ReadError::Revoked)?;
            cancel
                .link(&handle.cancel)
                .map_err(|_| ReadError::Revoked)?;
        }
        for segment in &mut segments {
            segment.scope = ReadScope::new(
                segment.size(),
                segment.purpose(),
                segment.range(),
                expires,
                Instant::now(),
            )?;
        }
        let vod = Vod {
            plan: self,
            segments,
            total,
            cancel,
            started: AtomicBool::new(false),
        };
        vod.check()?;
        Ok(vod)
    }
}

/// Keep this guard for as long as any of the delivered bytes are in use.
pub struct Vod {
    plan: Plan,
    segments: Vec<ReadHandle>,
    total: u64,
    cancel: CancelToken,
    started: AtomicBool,
}

impl Vod {
    pub fn total_bytes(&self) -> u64 {
        self.total
    }

    pub fn check(&self) -> Result<()> {
        self.plan.check()?;
        self.segments.iter().try_for_each(ReadHandle::check)
    }

    pub fn is_active(&self) -> bool {
        self.check().is_ok()
    }

    pub fn cancel(&self) {
        self.cancel.cancel();
    }

    /// One bounded transfer per confirmation. No prefix is ever returned.
    /// The consumer must recheck the guard before publishing to its viewer.
    pub fn read(&self) -> Result<Vec<u8>> {
        self.check()?;
        if self.started.swap(true, Ordering::AcqRel) {
            return Err(ReadError::Denied);
        }
        let result = self.read_all();
        if result.is_err() {
            self.cancel();
        }
        result
    }

    fn read_all(&self) -> Result<Vec<u8>> {
        let mut bytes = Vec::with_capacity(self.total as usize);
        let mut transport = transport::Transport::default();
        for (segment, name) in self.segments.iter().zip(&self.plan.playlist.names) {
            let start = bytes.len();
            let mut offset = 0;
            while offset < segment.size() {
                self.check()?;
                let length = ((segment.size() - offset) as usize).min(MAX_READ_BYTES);
                bytes.extend_from_slice(&segment.read_at(offset, length)?);
                offset += length as u64;
            }
            self.check()?;
            let data = &bytes[start..];
            let digest = hex_encode(&content_sha256(data));
            if name.strip_suffix(".ts") != Some(digest.as_str()) {
                return Err(ReadError::Changed);
            }
            transport.segment(data, || self.check())?;
        }
        self.check()?;
        Ok(bytes)
    }
}
