//! Explicit, non-renewable offline copies from anonymous, confirmed local
//! sources. A playback review supplies a fingerprint, never reusable bytes.
//! Only the desktop save worker owns these grants and the output destination.
mod package;
pub use package::{Playback, is_index, verify};

use super::{
    MAX_SEGMENTS, MAX_VOD_BYTES, Plan, ReadError, ReadHandle, ReadPurpose, Result, Segments,
    related, target, target_for, transport,
};
use iris_base::text::has_disallowed_multiline_char;
use iris_core::history::valid_digest;
use std::{
    ops::Range,
    time::{Duration, Instant},
};

pub const MAX_CAPTION_BYTES: usize = 256 << 10;
pub const MAX_RECORDING_SECS: u64 = 120;
// Stored ZIP32 with up to 32 digest leaves, timeline, caption and receipt.
const INDEX_BUDGET: u64 = 64 << 10;
const SAVE: ReadPurpose = ReadPurpose::Download;

/// The caller presents the exact manifest and all segment names first.
/// The optional caption is a separate user selection in the same listing.
pub struct Selection {
    pub root: ReadHandle,
    pub segments: Vec<ReadHandle>,
    pub subtitle: Option<ReadHandle>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Intent {
    Vod,
    /// Maximum *declared media duration*. Never transfer a partial segment.
    Record {
        seconds: u64,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    Vod,
    EndList,
    Limit,
    Stalled,
    /// Inclusive sequence numbers that vanished before they could be read.
    Gap {
        first: u64,
        last: u64,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Summary {
    pub segments: usize,
    pub duration: Duration,
    pub bytes: u64,
    pub subtitles: bool,
    pub end: End,
}

pub fn caption_digest(leaf: &str) -> Option<&str> {
    leaf.strip_suffix(".vtt").filter(|s| valid_digest(s))
}

impl Selection {
    pub(crate) fn budget(&self, intent: Intent) -> Result<u64> {
        if self.segments.is_empty() || self.segments.len() > MAX_SEGMENTS {
            return Err(ReadError::LimitExceeded);
        }
        let mut bytes = 0;
        for segment in &self.segments {
            target_for(segment, SAVE)?;
            bytes = segment
                .size()
                .checked_add(bytes)
                .filter(|&n| n <= MAX_VOD_BYTES as u64)
                .ok_or(ReadError::LimitExceeded)?;
        }
        if let Some(subtitle) = &self.subtitle {
            target_for(subtitle, SAVE)?;
            if subtitle.size() > MAX_CAPTION_BYTES as u64 {
                return Err(ReadError::LimitExceeded);
            }
            bytes += subtitle.size();
        }
        if let Intent::Record { seconds } = intent {
            if !(1..=MAX_RECORDING_SECS).contains(&seconds) || self.subtitle.is_some() {
                return Err(ReadError::Denied);
            }
            bytes = MAX_VOD_BYTES as u64;
        }
        Ok(bytes + INDEX_BUDGET)
    }
}

struct Part {
    name: String,
    duration: Duration,
    range: Range<usize>,
}

pub(crate) struct Capture {
    grants: Vec<Segments>,
    gap: Option<Plan>,
    subtitle: Option<(ReadHandle, String)>,
    parts: Vec<Part>,
    media: Vec<u8>,
    transport: transport::Transport,
    duration: Duration,
    limit: Duration,
    idle: u8,
    end: Option<End>,
}

fn same_manifest(previous: &Plan, root: &ReadHandle, first: bool) -> Result<()> {
    let (super::Data::Http(old), super::Data::Http(new)) =
        (&previous.root.source.data, &root.source.data)
    else {
        return Err(ReadError::Denied);
    };
    let before = previous.root.identity();
    let now = root.identity();
    let same = now.revision == before.revision;
    let origin = if first {
        target(&previous.root)?
    } else {
        target_for(&previous.root, SAVE)?
    };
    if origin != target_for(root, SAVE)?
        || now.profile == 0
        || now.revision < before.revision
        || same != old.same_validator(new)
        || same && root.size() != previous.root.size()
        || (super::super::ResourceId {
            revision: now.revision,
            ..*before
        }) != *now
        || first && !same
    {
        return Err(ReadError::Changed);
    }
    Ok(())
}

fn checked_caption(group: &Segments, reader: ReadHandle) -> Result<(ReadHandle, String)> {
    let root = &group.plan.root;
    let (base, addr) = target_for(root, SAVE)?;
    let (url, peer) = target_for(&reader, SAVE)?;
    let (folder, leaf) = url.path().rsplit_once('/').ok_or(ReadError::Denied)?;
    let digest = caption_digest(leaf).ok_or(ReadError::Denied)?.to_owned();
    if peer != addr
        || base.origin() != url.origin()
        || base.path().rsplit_once('/').map(|p| p.0) != Some(folder)
        || !root.same_scope_as(&reader)
        || group
            .segments
            .iter()
            .any(|s| s.identity().object == reader.identity().object)
        || reader.size() == 0
        || reader.size() > MAX_CAPTION_BYTES as u64
    {
        return Err(ReadError::Denied);
    }
    Ok((reader, digest))
}

impl Capture {
    pub(crate) fn start(
        review: &Plan,
        selection: Selection,
        intent: Intent,
        available: impl Fn() -> bool,
    ) -> Result<Self> {
        if !available() || review.playlist.live != matches!(intent, Intent::Record { .. }) {
            return Err(ReadError::Denied);
        }
        let Selection {
            mut root,
            segments,
            mut subtitle,
        } = selection;
        same_manifest(review, &root, true)?;
        // Withdrawal of even the last selected caption or segment must
        // interrupt a blocked first GET. This group cannot extend a grant.
        let cancel = root.cancellation();
        let mut expires = root.expires();
        for child in segments.iter().chain(&subtitle) {
            child.link_bidirectional(&cancel)?;
            expires = expires.min(child.expires());
        }
        let now = Instant::now();
        root.narrow_expiry(expires, now)?;
        if let Some(caption) = &mut subtitle {
            caption.narrow_expiry(expires, now)?;
        }
        let plan = Plan::read_manifest(root, SAVE)?;
        review.check()?;
        if plan.digest != review.digest {
            return Err(ReadError::Changed);
        }
        let group = plan.approve_for(segments, SAVE)?;
        let subtitle = subtitle
            .map(|reader| checked_caption(&group, reader))
            .transpose()?;
        let mut save = Self {
            grants: vec![group],
            gap: None,
            subtitle,
            parts: Vec::new(),
            media: Vec::new(),
            transport: transport::Transport::default(),
            duration: Duration::ZERO,
            limit: match intent {
                Intent::Vod => Duration::from_secs(1800),
                Intent::Record { seconds } => Duration::from_secs(seconds),
            },
            idle: 0,
            end: None,
        };
        save.append(0, available)?;
        if save.parts.is_empty() {
            return Err(ReadError::LimitExceeded);
        }
        Ok(save)
    }

    pub(crate) fn check(&self) -> Result<()> {
        if let Some(plan) = &self.gap {
            target_for(&plan.root, SAVE)?;
        }
        for group in &self.grants {
            group.check()?;
            if !group.plan.root.may_retain() || group.segments.iter().any(|s| !s.may_retain()) {
                return Err(ReadError::Denied);
            }
        }
        if let Some((caption, _)) = &self.subtitle {
            caption.check()?;
            if !caption.may_retain() {
                return Err(ReadError::Denied);
            }
        }
        Ok(())
    }

    pub(crate) fn interval(&self) -> Option<Duration> {
        self.end
            .is_none()
            .then_some(self.grants[0].plan.playlist.target)
    }

    pub(crate) fn matches_manifest(&self, url: &str) -> bool {
        target_for(&self.grants[0].plan.root, SAVE).is_ok_and(|(u, _)| u.as_str() == url)
    }

    /// A failed refresh consumes the capture. Never publish a prefix after
    /// withdrawal, a changed representation or a failed transport check.
    pub(crate) fn advance(
        mut self,
        root: ReadHandle,
        resolve: impl FnOnce(&[String]) -> Result<Vec<ReadHandle>>,
        available: impl Fn() -> bool,
    ) -> Result<Self> {
        self.check()?;
        if self.end.is_some() || !available() {
            return Err(ReadError::Denied);
        }
        let prev = self.grants.last().ok_or(ReadError::Denied)?;
        same_manifest(&prev.plan, &root, false)?;
        let first = &self.grants[0];
        if root.expires() > prev.segments[0].expires() {
            return Err(ReadError::Denied);
        }
        root.link_bidirectional(&first.cancel)?;
        let plan = Plan::read_manifest(root, SAVE)?;
        if plan.playlist.target != prev.plan.playlist.target {
            return Err(ReadError::Changed);
        }
        let same = plan.root.identity().revision == prev.plan.root.identity().revision;
        if same && plan.digest != prev.plan.digest {
            return Err(ReadError::Changed);
        }
        let expected = first
            .plan
            .playlist
            .sequence
            .checked_add(self.parts.len() as u64)
            .ok_or(ReadError::InvalidResponse)?;
        if plan.playlist.sequence > expected {
            // The new window proves the gap. Do not request a single byte
            // of its media, or splice a different timeline onto the prefix.
            self.end = Some(End::Gap {
                first: expected,
                last: plan.playlist.sequence - 1,
            });
            self.gap = Some(plan);
            self.check()?;
            return Ok(self);
        }
        let overlap = prev.plan.playlist.overlap(&plan.playlist, same)?;
        let group = resolve(&plan.playlist.names)?;
        let group = plan.approve_for(group, SAVE)?;
        self.grants.push(group);
        self.append(overlap, available)?;
        Ok(self)
    }

    fn append(&mut self, from: usize, available: impl Fn() -> bool) -> Result<()> {
        self.check()?;
        let group = self.grants.last().ok_or(ReadError::Denied)?;
        let list = &group.plan.playlist;
        let mut to = from;
        let mut size = self.media.len();
        let mut duration = self.duration;
        for (index, segment) in group.segments.iter().enumerate().skip(from) {
            if self.parts.iter().any(|p| p.name == list.names[index]) {
                return Err(ReadError::Changed);
            }
            let next = duration + list.intervals[index];
            let bytes = size + segment.size() as usize;
            if next > self.limit
                || bytes > MAX_VOD_BYTES
                || self.parts.len() + to - from >= MAX_SEGMENTS
            {
                self.end = Some(End::Limit);
                break;
            }
            to += 1;
            duration = next;
            size = bytes;
        }
        if to > from {
            self.idle = 0;
            let current = || {
                available()
                    && self.grants.iter().all(Segments::is_active)
                    && self
                        .subtitle
                        .as_ref()
                        .is_none_or(|(s, _)| s.check().is_ok())
            };
            let media = group.transfer(from..to, &mut self.transport, current, &mut |_| {})?;
            let mut offset = self.media.len();
            for index in from..to {
                let end = offset + group.segments[index].size() as usize;
                self.parts.push(Part {
                    name: list.names[index].clone(),
                    duration: list.intervals[index],
                    range: offset..end,
                });
                offset = end;
            }
            self.media.extend_from_slice(&media);
            self.duration = duration;
        } else {
            self.idle += 1;
        }
        if self.end.is_none() {
            self.end = if !list.live {
                Some(if self.grants.len() == 1 {
                    End::Vod
                } else {
                    End::EndList
                })
            } else if self.duration >= self.limit
                || self.parts.len() == MAX_SEGMENTS
                || size >= MAX_VOD_BYTES
            {
                Some(End::Limit)
            } else if self.idle >= 3 {
                Some(End::Stalled)
            } else {
                None
            };
        }
        self.check()
    }

    pub(crate) fn encode(
        &self,
        available: impl Fn() -> bool,
        accepts: impl FnOnce(&str) -> bool,
    ) -> Result<(Vec<u8>, Summary)> {
        self.check()?;
        let end = self.end.ok_or(ReadError::Denied)?;
        let check = || {
            self.check()?;
            available().then_some(()).ok_or(ReadError::Revoked)
        };
        let mut caption = Vec::new();
        if let Some((reader, digest)) = &self.subtitle {
            related::append_verified(
                &self.grants[0].plan.root,
                reader,
                digest,
                &mut caption,
                MAX_CAPTION_BYTES,
                check,
            )?;
            let text = caption_text(&caption)?;
            if !accepts(text) {
                return Err(ReadError::InvalidResponse);
            }
        }
        let bytes = self.pack(end, &caption, check)?;
        let summary = Summary {
            segments: self.parts.len(),
            duration: self.duration,
            bytes: bytes.len() as u64,
            subtitles: !caption.is_empty(),
            end,
        };
        check()?;
        Ok((bytes, summary))
    }
}

fn caption_text(bytes: &[u8]) -> Result<&str> {
    let text = std::str::from_utf8(bytes).map_err(|_| ReadError::InvalidResponse)?;
    if text.lines().next() != Some("WEBVTT") || has_disallowed_multiline_char(text) {
        return Err(ReadError::InvalidResponse);
    }
    Ok(text)
}
