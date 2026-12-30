//! Finite HLS playback from already approved local resources. Only the host
//! sees the playlist and selects each separate grant. No URL resolution,
//! retries, speculative segment requests, cache or offline rights.
use super::{CancelToken, Data, ReadError, ReadHandle, ReadPurpose, ReadScope, related};
#[cfg(test)]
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
        self.read_checked(|| true, |_| {})
    }

    /// Recheck the consumer's temporary destination between ranges. Report
    /// only whole segments whose digest and transport have passed. Neither
    /// callback receives any media or authority over the next object.
    pub fn read_checked(
        &self,
        available: impl Fn() -> bool,
        mut verified: impl FnMut(u64),
    ) -> Result<Vec<u8>> {
        self.check()?;
        if self.started.swap(true, Ordering::AcqRel) {
            return Err(ReadError::Denied);
        }
        let check = || {
            self.check()?;
            available().then_some(()).ok_or(ReadError::Revoked)
        };
        let result = self.read_all(check, &mut verified);
        if result.is_err() {
            self.cancel();
        }
        result
    }

    fn read_all(
        &self,
        check: impl Fn() -> Result<()>,
        verified: &mut impl FnMut(u64),
    ) -> Result<Vec<u8>> {
        check()?;
        let mut bytes = Vec::with_capacity(self.total as usize);
        let mut transport = transport::Transport::default();
        for (segment, name) in self.segments.iter().zip(&self.plan.playlist.names) {
            let start = bytes.len();
            // Only the already-approved playlist supplies this digest.
            let digest = name.strip_suffix(".ts").ok_or(ReadError::Changed)?;
            related::append_verified(
                &self.plan.root,
                segment,
                digest,
                &mut bytes,
                MAX_VOD_BYTES,
                &check,
            )?;
            let data = &bytes[start..];
            transport.segment(data, || self.check())?;
            check()?;
            verified(bytes.len() as u64);
        }
        check()?;
        Ok(bytes)
    }
}

/// Verified pairing of separate approved video and audio track handles bound to
/// the same session, origin, representation and narrowed expiry. Revoking or
/// expiring either handle immediately revokes both.
pub struct SplitTracks {
    video: ReadHandle,
    audio: ReadHandle,
    cancel: CancelToken,
}

impl SplitTracks {
    pub fn approve(mut video: ReadHandle, mut audio: ReadHandle) -> Result<Self> {
        video.check()?;
        audio.check()?;
        let vid = video.identity();
        let aid = audio.identity();
        if vid.profile != aid.profile
            || vid.account != aid.account
            || vid.source != aid.source
            || vid.representation != aid.representation
            || vid.object == aid.object
            || vid.revision == 0
            || aid.revision == 0
            || video.purpose() != ReadPurpose::Open
            || audio.purpose() != ReadPurpose::Open
            || video.cacheable()
            || audio.cacheable()
            || video.range() != (0..video.size())
            || audio.range() != (0..audio.size())
            || video.size() == 0
            || audio.size() == 0
        {
            return Err(ReadError::Denied);
        }
        if matches!(&video.source.data, Data::Http(_))
            || matches!(&audio.source.data, Data::Http(_))
        {
            let (v_url, v_peer) = target(&video)?;
            let (a_url, a_peer) = target(&audio)?;
            if v_peer != a_peer || v_url.origin() != a_url.origin() {
                return Err(ReadError::Denied);
            }
        }
        let total = video
            .size()
            .checked_add(audio.size())
            .ok_or(ReadError::LimitExceeded)?;
        if total > MAX_VOD_BYTES as u64 {
            return Err(ReadError::LimitExceeded);
        }
        let expires = video.scope.expires().min(audio.scope.expires());
        let cancel = CancelToken::new();
        for handle in [&video, &audio] {
            handle
                .cancel
                .link(&cancel)
                .map_err(|_| ReadError::Revoked)?;
            cancel
                .link(&handle.cancel)
                .map_err(|_| ReadError::Revoked)?;
        }
        let now = Instant::now();
        video.scope = ReadScope::new(video.size(), video.purpose(), video.range(), expires, now)?;
        audio.scope = ReadScope::new(audio.size(), audio.purpose(), audio.range(), expires, now)?;
        Ok(Self {
            video,
            audio,
            cancel,
        })
    }

    pub fn total_bytes(&self) -> u64 {
        self.video.size() + self.audio.size()
    }

    pub fn check(&self) -> Result<()> {
        self.video.check()?;
        self.audio.check()
    }

    pub fn cancel(&self) {
        self.cancel.cancel();
    }

    /// Read and digest-verify both tracks into memory. Fails closed with zero
    /// partial output if either track fails verification, expires, or revokes.
    pub fn read_verified(
        &self,
        video_digest: &str,
        audio_digest: &str,
        check: impl Fn() -> Result<()>,
    ) -> Result<(Vec<u8>, Vec<u8>)> {
        self.check()?;
        let mut video_bytes = Vec::new();
        let mut audio_bytes = Vec::new();
        let result = (|| {
            related::append_verified(
                &self.audio,
                &self.video,
                video_digest,
                &mut video_bytes,
                MAX_VOD_BYTES,
                &check,
            )?;
            let remaining = MAX_VOD_BYTES.saturating_sub(video_bytes.len());
            related::append_verified(
                &self.video,
                &self.audio,
                audio_digest,
                &mut audio_bytes,
                remaining,
                &check,
            )?;
            self.check()?;
            check()
        })();
        if result.is_err() {
            self.cancel();
        }
        result.map(|()| (video_bytes, audio_bytes))
    }
}

/// Bounded live-window HLS plan. Enforces a finite sliding window (`<= 6`
/// segments, `<= 16 MiB`, `<= 120 s`), stops immediately on revocation or
/// expiry, and never records or buffers unboundedly.
pub struct LivePlan {
    root: ReadHandle,
    playlist: playlist::LivePlaylist,
}

impl LivePlan {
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
        let playlist = playlist::parse_live(&root.read_at(0, root.size() as usize)?)?;
        root.check()?;
        Ok(Self { root, playlist })
    }

    pub fn sequence(&self) -> u64 {
        self.playlist.sequence
    }

    pub fn target_duration(&self) -> Duration {
        self.playlist.target_duration
    }

    pub fn duration(&self) -> Duration {
        self.playlist.duration
    }

    pub fn names(&self) -> &[String] {
        if self.root.check().is_ok() {
            &self.playlist.names
        } else {
            &[]
        }
    }

    pub fn approve_window(self, mut segments: Vec<ReadHandle>) -> Result<LiveWindow> {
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
        let cancel = CancelToken::new();
        for handle in std::iter::once(&self.root).chain(&segments) {
            handle
                .cancel
                .link(&cancel)
                .map_err(|_| ReadError::Revoked)?;
            cancel
                .link(&handle.cancel)
                .map_err(|_| ReadError::Revoked)?;
        }
        let now = Instant::now();
        for segment in &mut segments {
            segment.scope = ReadScope::new(
                segment.size(),
                segment.purpose(),
                segment.range(),
                expires,
                now,
            )?;
        }
        Ok(LiveWindow {
            plan: self,
            segments,
            total,
            cancel,
            consumed: AtomicBool::new(false),
        })
    }
}

/// One finite, non-recorded live window. Stops on revocation, expiry, or once
/// its bounded segments finish; never persists or records offline.
pub struct LiveWindow {
    plan: LivePlan,
    segments: Vec<ReadHandle>,
    total: u64,
    cancel: CancelToken,
    consumed: AtomicBool,
}

impl LiveWindow {
    pub fn sequence(&self) -> u64 {
        self.plan.sequence()
    }

    pub fn total_bytes(&self) -> u64 {
        self.total
    }

    pub fn check(&self) -> Result<()> {
        self.plan.root.check()?;
        self.segments.iter().try_for_each(ReadHandle::check)
    }

    pub fn cancel(&self) {
        self.cancel.cancel();
    }

    pub fn read_window(
        &self,
        available: impl Fn() -> bool,
        mut verified: impl FnMut(u64),
    ) -> Result<Vec<u8>> {
        self.check()?;
        if self.consumed.swap(true, Ordering::AcqRel) {
            return Err(ReadError::Denied);
        }
        let check = || {
            self.check()?;
            available().then_some(()).ok_or(ReadError::Revoked)
        };
        let mut bytes = Vec::with_capacity(self.total as usize);
        let mut transport = transport::Transport::default();
        let result = (|| {
            for (segment, name) in self.segments.iter().zip(&self.plan.playlist.names) {
                let start = bytes.len();
                let digest = name.strip_suffix(".ts").ok_or(ReadError::Changed)?;
                related::append_verified(
                    &self.plan.root,
                    segment,
                    digest,
                    &mut bytes,
                    MAX_VOD_BYTES,
                    check,
                )?;
                transport.segment(&bytes[start..], || self.check())?;
                check()?;
                verified(bytes.len() as u64);
            }
            check()
        })();
        if let Err(err) = result {
            self.cancel();
            return Err(err);
        }
        Ok(bytes)
    }
}
