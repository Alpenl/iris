//! Bounded HLS from already approved local resources. Only the host sees the
//! playlist and selects each separate grant. Playback confers no save rights.
use super::{CancelToken, Data, ReadError, ReadHandle, ReadPurpose, related};
use iris_base::fs_util::new_file::content_sha256;
#[cfg(test)]
use iris_base::text::hex_encode;
use std::{
    net::SocketAddr,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};
use url::Url;

pub mod offline;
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
    digest: [u8; 32],
}

fn register_revoke(
    cancel: &CancelToken,
    wake: impl Fn() + Send + Sync + 'static,
) -> Result<iris_base::rt::CancelCallbackRegistration> {
    cancel
        .register_callback(std::sync::Arc::new(wake))
        .map_err(|_| ReadError::Revoked)
}

fn bind_group<'a>(
    root: Option<&ReadHandle>,
    handles: impl IntoIterator<Item = &'a mut ReadHandle>,
    expires: Instant,
) -> Result<CancelToken> {
    let cancel = CancelToken::new();
    let now = Instant::now();
    if let Some(root) = root {
        root.link_bidirectional(&cancel)?;
    }
    for handle in handles {
        handle.link_bidirectional(&cancel)?;
        handle.narrow_expiry(expires, now)?;
    }
    Ok(cancel)
}

fn target(reader: &ReadHandle) -> Result<(&Url, SocketAddr)> {
    target_for(reader, ReadPurpose::Open)
}

fn target_for(reader: &ReadHandle, purpose: ReadPurpose) -> Result<(&Url, SocketAddr)> {
    reader.check()?;
    if !reader.is_full_for(purpose)
        || reader.identity().account != 0
        || reader.identity().source == 0
        || reader.identity().object == 0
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
        Self::read_manifest(root, ReadPurpose::Open)
    }

    fn read_manifest(root: ReadHandle, purpose: ReadPurpose) -> Result<Self> {
        let (url, _) = target_for(&root, purpose)?;
        if !url.path().rsplit('/').next().is_some_and(|leaf| {
            leaf.rsplit_once('.')
                .is_some_and(|(stem, ext)| !stem.is_empty() && ext.eq_ignore_ascii_case("m3u8"))
        }) {
            return Err(ReadError::Denied);
        }
        if root.size() > MAX_MANIFEST_BYTES as u64 {
            return Err(ReadError::LimitExceeded);
        }
        let bytes = root.read_at(0, root.size() as usize)?;
        target_for(&root, purpose)?;
        let playlist = playlist::parse(&bytes)?;
        Ok(Self {
            root,
            playlist,
            digest: content_sha256(&bytes),
        })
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
    pub fn live_sequence(&self) -> Option<u64> {
        self.playlist.live.then_some(self.playlist.sequence)
    }
    /// Declared time only. Actual media duration comes from the decoder.
    pub fn duration(&self) -> Duration {
        self.playlist.duration
    }

    /// After independent confirmation of every selected object and byte
    /// count. Checks the whole set before any segment can be requested.
    pub fn approve(self, segments: Vec<ReadHandle>) -> Result<Segments> {
        self.approve_for(segments, ReadPurpose::Open)
    }

    fn approve_for(self, mut segments: Vec<ReadHandle>, purpose: ReadPurpose) -> Result<Segments> {
        let (root, peer) = target_for(&self.root, purpose)?;
        let id = self.root.identity();
        let (folder, _) = root.path().rsplit_once('/').ok_or(ReadError::Denied)?;
        if segments.len() != self.playlist.names.len() {
            return Err(ReadError::Denied);
        }
        let mut expires = self.root.scope.expires();
        let mut total = 0u64;
        for (index, (segment, name)) in segments.iter().zip(&self.playlist.names).enumerate() {
            let (url, addr) = target_for(segment, purpose)?;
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
        let cancel = bind_group(Some(&self.root), &mut segments, expires)?;
        let vod = Segments {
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
pub struct Segments {
    plan: Plan,
    segments: Vec<ReadHandle>,
    total: u64,
    cancel: CancelToken,
    started: AtomicBool,
}

impl Segments {
    pub fn is_live(&self) -> bool {
        self.plan.playlist.live
    }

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

    pub fn on_revoke(
        &self,
        wake: impl Fn() + Send + Sync + 'static,
    ) -> Result<iris_base::rt::CancelCallbackRegistration> {
        register_revoke(&self.cancel, wake)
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
        if self.is_live() {
            return Err(ReadError::Denied);
        }
        self.transfer(
            0..self.segments.len(),
            &mut transport::Transport::default(),
            available,
            &mut verified,
        )
    }

    fn transfer(
        &self,
        range: std::ops::Range<usize>,
        transport: &mut transport::Transport,
        available: impl Fn() -> bool,
        verified: &mut impl FnMut(u64),
    ) -> Result<Vec<u8>> {
        self.check()?;
        if self.started.swap(true, Ordering::AcqRel) {
            return Err(ReadError::Denied);
        }
        let check = || {
            self.check()?;
            available().then_some(()).ok_or(ReadError::Revoked)
        };
        let result = self.read_all(range, transport, check, verified);
        if result.is_err() {
            self.cancel();
        }
        result
    }

    fn read_all(
        &self,
        range: std::ops::Range<usize>,
        transport: &mut transport::Transport,
        check: impl Fn() -> Result<()>,
        verified: &mut impl FnMut(u64),
    ) -> Result<Vec<u8>> {
        check()?;
        let cap = self.segments[range.clone()]
            .iter()
            .map(|s| s.size() as usize)
            .sum();
        let mut bytes = Vec::with_capacity(cap);
        for (segment, name) in self.segments[range.clone()]
            .iter()
            .zip(&self.plan.playlist.names[range])
        {
            let start = bytes.len();
            let digest = name.strip_suffix(".ts").ok_or(ReadError::Changed)?;
            related::append_verified(
                &self.plan.root,
                segment,
                digest,
                &mut bytes,
                MAX_VOD_BYTES,
                &check,
            )?;
            transport.segment(&bytes[start..], &check)?;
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
    /// Only literal content-addressed siblings, never user display names.
    pub fn digest(leaf: &str, audio: bool) -> Option<&str> {
        let (digest, ext) = leaf.rsplit_once('.')?;
        (iris_core::history::valid_digest(digest)
            && if audio {
                matches!(ext, "m4a" | "wav")
            } else {
                ext == "mp4"
            })
        .then_some(digest)
    }

    pub fn approve(mut video: ReadHandle, mut audio: ReadHandle) -> Result<Self> {
        video.check()?;
        audio.check()?;
        if !video.is_open_full()
            || !audio.is_open_full()
            || video.size() == 0
            || audio.size() == 0
            || !video.same_scope_as(&audio)
        {
            return Err(ReadError::Denied);
        }
        if matches!(&video.source.data, Data::Http(_)) {
            let (v_url, v_peer) = target(&video)?;
            let (a_url, a_peer) = target(&audio)?;
            if v_peer != a_peer
                || v_url.origin() != a_url.origin()
                || v_url.path().rsplit_once('/').map(|v| v.0)
                    != a_url.path().rsplit_once('/').map(|a| a.0)
            {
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
        let cancel = bind_group(None, [&mut video, &mut audio], expires)?;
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

    pub fn on_revoke(
        &self,
        wake: impl Fn() + Send + Sync + 'static,
    ) -> Result<iris_base::rt::CancelCallbackRegistration> {
        register_revoke(&self.cancel, wake)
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
        let (mut video_bytes, mut audio_bytes, mut remaining) =
            (Vec::new(), Vec::new(), MAX_VOD_BYTES);
        let result = (|| {
            for (root, member, digest, out) in [
                (&self.audio, &self.video, video_digest, &mut video_bytes),
                (&self.video, &self.audio, audio_digest, &mut audio_bytes),
            ] {
                related::append_verified(root, member, digest, out, remaining, &check)?;
                remaining -= out.len();
            }
            self.check()?;
            check()
        })();
        if result.is_err() {
            self.cancel();
        }
        result.map(|()| (video_bytes, audio_bytes))
    }
}

/// The first reviewed window owns the grant. Refreshes may only extend the
/// same object's verified TS sequence within its original session deadline.
/// No URL or network authority is exposed to the decoder.
pub struct LiveCursor {
    url: Url,
    peer: SocketAddr,
    id: super::ResourceId,
    expires: Instant,
    authority: CancelToken,
    window: playlist::Playlist,
    transport: transport::Transport,
}

impl LiveCursor {
    pub fn start(
        group: &Segments,
        available: impl Fn() -> bool,
        mut verified: impl FnMut(u64),
    ) -> Result<(Self, Vec<u8>)> {
        let plan = &group.plan;
        if !plan.playlist.live {
            return Err(ReadError::Denied);
        }
        let (url, peer) = target(&plan.root)?;
        let mut transport = transport::Transport::default();
        let bytes = group.transfer(
            0..group.segments.len(),
            &mut transport,
            available,
            &mut verified,
        )?;
        let expires = group.segments[0].expires();
        Ok((
            Self {
                url: url.clone(),
                peer,
                id: *plan.root.identity(),
                expires,
                authority: group.cancel.clone(),
                window: plan.playlist.clone(),
                transport,
            },
            bytes,
        ))
    }

    pub fn interval(&self) -> Duration {
        self.window.target
    }

    pub fn matches_manifest(&self, url: &str) -> bool {
        url == self.url.as_str()
    }

    pub fn check(&self) -> Result<()> {
        (!self.authority.is_cancelled())
            .then_some(())
            .ok_or(ReadError::Revoked)
            .and_then(|()| {
                (Instant::now() < self.expires)
                    .then_some(())
                    .ok_or(ReadError::Expired)
            })
    }

    pub fn advance(&mut self, group: &Segments) -> Result<Vec<u8>> {
        self.read_next(group).inspect_err(|_| {
            self.authority.cancel();
        })
    }

    fn read_next(&mut self, group: &Segments) -> Result<Vec<u8>> {
        self.check()?;
        let plan = &group.plan;
        let (url, peer) = target(&plan.root)?;
        let next = &plan.playlist;
        let id = *plan.root.identity();
        if url != &self.url
            || peer != self.peer
            || self.id.revision > id.revision
            || (super::ResourceId {
                revision: id.revision,
                ..self.id
            }) != id
            || !next.live
            || group.segments[0].expires() != self.expires
        {
            return Err(ReadError::Changed);
        }
        let overlap = self.window.overlap(next, self.id.revision == id.revision)?;
        self.authority
            .link(&group.cancel)
            .map_err(|_| ReadError::Revoked)?;
        let bytes = group.transfer(
            overlap..group.segments.len(),
            &mut self.transport,
            || true,
            &mut |_| {},
        )?;
        self.check()?;
        self.id = id;
        self.window.clone_from(next);
        Ok(bytes)
    }
}
