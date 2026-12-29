//! Media-note operations on the selected user work. Host capture, selection
//! and transfer stay separate from the plugin's read-only presentation.
mod axis;
mod local;
mod subrip;
#[cfg(test)]
mod tests;

pub use axis::SourceClock;
pub use local::{AudioBlock, LocalPlan, LocalTranscription, ProcessedBlock};
pub use subrip::SubRip;

use super::{
    Host, Invocation, Origin, Scene,
    delivery::{Position, ticket},
};
use crate::grants::{Access, Requester};
use iris_api::SpeechService;
use iris_api::v2::{
    Capability, DeliveryOutcome, ErrorCode, HostCommand, Id,
    enhance::{TIMED_TEXT_MAX_BYTES, TIMED_TEXT_MAX_SEGMENTS, TimedTextSegment},
    task::MEDIA_AUDIO_SAMPLE_RATE,
};
use iris_base::{bounded_json, text::CaseInsensitiveNeedle};
use iris_core::{
    annotations::{Addition, AppendTarget},
    history::TimeLink,
};
use std::collections::BTreeSet;

pub struct Insertion {
    event: Invocation,
    target: AppendTarget,
    scene: Scene,
    at: TimeLink,
}

pub enum Captured {
    /// Already encoded by the host, never forwarded to guest memory.
    Frame(Vec<u8>),
    Subtitle(String),
}

impl Insertion {
    /// Pin the original selected cut, checkpoint and action before asking
    /// the player for a frame or cue. A cursor move must not retarget it.
    pub fn begin(
        host: &Host<'_>,
        event: Invocation,
        target: AppendTarget,
        position: Position<'_>,
    ) -> Result<Self, ErrorCode> {
        if !event.matches(
            host,
            &[Capability::InsertVideoFrame, Capability::ReadSubtitleCue],
        ) || !position.scene.valid(host.scope)
            || target.media != Some(position.scene.key)
            || target.profile != position.scene.key.profile
        {
            return Err(ErrorCode::Denied);
        }
        let at = position.scene.link(position.ms, position.digest)?;
        Ok(Self {
            event,
            target,
            scene: position.scene,
            at,
        })
    }

    pub fn finish(
        self,
        host: &mut Host<'_>,
        current: Option<AppendTarget>,
        position: Position<'_>,
        content: Captured,
        append: impl FnOnce(AppendTarget, Addition) -> DeliveryOutcome,
    ) -> Result<DeliveryOutcome, ErrorCode> {
        if current != Some(self.target)
            || position.scene != self.scene
            || position.ms != self.at.position_ms
            || !self.at.matches(position.digest)
        {
            return Err(ErrorCode::StaleHandle);
        }
        let (cap, item) = match content {
            Captured::Frame(jpeg) => {
                if jpeg.is_empty() || jpeg.len() > 4 << 20 {
                    return Err(ErrorCode::QuotaExceeded);
                }
                (
                    Capability::InsertVideoFrame,
                    Addition::Frame { at: self.at, jpeg },
                )
            }
            Captured::Subtitle(text) => {
                if text.trim().is_empty()
                    || iris_api::validate_text(&text, TIMED_TEXT_MAX_BYTES).is_err()
                {
                    return Err(ErrorCode::InvalidArgument);
                }
                (
                    Capability::ReadSubtitleCue,
                    Addition::Excerpt { at: self.at, text },
                )
            }
        };
        self.event
            .finish(host, &[cap], || append(self.target, item))
    }
}

/// A checked snapshot of an existing SetTimedText blob or a local result.
/// Never indexed globally. Hiding the view drops all presentation text.
pub struct Transcript {
    source: Origin,
    scene: Scene,
    track: String,
    revision: Id,
    rows: Vec<TimedTextSegment>,
}

#[derive(Clone, Copy)]
pub struct Track<'a> {
    pub scene: Scene,
    pub name: &'a str,
    pub revision: Id,
}

impl Transcript {
    pub fn from_command(
        host: &mut Host<'_>,
        event: Invocation,
        scene: Scene,
        command: &HostCommand,
        read_blob: impl FnOnce(Id) -> Result<Vec<u8>, ErrorCode>,
    ) -> Result<Self, ErrorCode> {
        let HostCommand::SetTimedText {
            media,
            generation,
            track,
            revision,
            segments,
        } = command
        else {
            return Err(ErrorCode::InvalidArgument);
        };
        if *media != scene.generation.media
            || *generation != scene.generation
            || segments.0 == 0
            || !scene.valid(host.scope)
        {
            return Err(ErrorCode::StaleHandle);
        }
        let source = event.origin.clone();
        event.finish(
            host,
            &[Capability::MediaEnhance, Capability::MediaSource],
            || {
                let blob = read_blob(*segments)?;
                let rows: Vec<TimedTextSegment> =
                    bounded_json::decode_exact(&blob, TIMED_TEXT_MAX_BYTES)
                        .map_err(|_| ErrorCode::InvalidArgument)?;
                Self::build(
                    source,
                    Track {
                        scene,
                        name: track,
                        revision: *revision,
                    },
                    rows,
                )
            },
        )?
    }

    pub fn local(
        host: &mut Host<'_>,
        event: Invocation,
        track: Track<'_>,
        rows: Vec<TimedTextSegment>,
    ) -> Result<Self, ErrorCode> {
        let source = event.origin.clone();
        event.finish(host, &[Capability::TranscribeAudio], || {
            Self::build(source, track, rows)
        })?
    }

    fn build(
        source: Origin,
        track: Track<'_>,
        rows: Vec<TimedTextSegment>,
    ) -> Result<Self, ErrorCode> {
        if rows.is_empty()
            || track.revision.0 == 0
            || !track.scene.valid(source.scope)
            || !iris_api::is_valid_id(track.name)
        {
            return Err(ErrorCode::InvalidArgument);
        }
        if rows.len() > TIMED_TEXT_MAX_SEGMENTS
            || bounded_json::encode(&rows, TIMED_TEXT_MAX_BYTES).is_err()
        {
            return Err(ErrorCode::QuotaExceeded);
        }
        let mut ids = BTreeSet::new();
        let mut previous = 0;
        let mut active = Vec::with_capacity(8);
        for row in &rows {
            if !iris_api::is_valid_id(&row.segment_id)
                || !ids.insert(&row.segment_id)
                || row.start_ms.0 < previous
                || row.start_ms >= row.end_ms
                || row.end_ms.0 > track.scene.duration_ms.min(604_800_000)
                || row.text.trim().is_empty()
                || iris_api::validate_text(&row.text, 4096).is_err()
                || row
                    .translation
                    .as_ref()
                    .is_some_and(|text| iris_api::validate_text(text, 4096).is_err())
            {
                return Err(ErrorCode::InvalidArgument);
            }
            active.retain(|end| *end > row.start_ms.0);
            if active.len() == 8 {
                return Err(ErrorCode::QuotaExceeded);
            }
            active.push(row.end_ms.0);
            previous = row.start_ms.0;
        }
        Ok(Self {
            source,
            scene: track.scene,
            track: track.name.to_owned(),
            revision: track.revision,
            rows,
        })
    }

    fn check(&self, host: &Host<'_>, track: Track<'_>) -> Result<(), ErrorCode> {
        if !self.source.valid(host)
            || !host.session.is_enabled(host.registration)
            || host.index.get(host.registration).is_none()
            || !self.scene.same_load(track.scene)
            || !track.scene.valid(host.scope)
            || self.track != track.name
            || self.revision != track.revision
        {
            return Err(ErrorCode::StaleHandle);
        }
        Ok(())
    }

    /// Follow the displayed media clock. A seek never moves a background
    /// transcription task's cursor, and gaps display no stale previous row.
    pub fn follow(
        &self,
        host: &Host<'_>,
        track: Track<'_>,
        position_ms: u64,
    ) -> Result<Vec<&TimedTextSegment>, ErrorCode> {
        self.check(host, track)?;
        let end = self.rows.partition_point(|r| r.start_ms.0 <= position_ms);
        Ok(self.rows[..end]
            .iter()
            .filter(|r| r.end_ms.0 > position_ms)
            .collect())
    }

    pub fn search(
        &self,
        host: &Host<'_>,
        track: Track<'_>,
        query: &str,
    ) -> Result<Vec<&TimedTextSegment>, ErrorCode> {
        self.check(host, track)?;
        let needle = CaseInsensitiveNeedle::new(query);
        Ok(self
            .rows
            .iter()
            .filter(|r| {
                needle.matches(&r.text) || r.translation.as_ref().is_some_and(|t| needle.matches(t))
            })
            .collect())
    }

    pub fn quote(
        &self,
        host: &mut Host<'_>,
        event: Invocation,
        track: Track<'_>,
        selected: Quote<'_>,
        append: impl FnOnce(AppendTarget, Addition) -> DeliveryOutcome,
    ) -> Result<DeliveryOutcome, ErrorCode> {
        self.check(host, track)?;
        if selected.target.media != Some(track.scene.key)
            || selected.target.profile != track.scene.key.profile
        {
            return Err(ErrorCode::Denied);
        }
        let row = self
            .rows
            .iter()
            .find(|row| row.segment_id == selected.segment)
            .ok_or(ErrorCode::StaleHandle)?;
        let at = track.scene.link(row.start_ms.0, selected.digest)?;
        event.finish(host, &[Capability::TranscribeAudio], || {
            append(
                selected.target,
                Addition::Excerpt {
                    at,
                    text: row.text.clone(),
                },
            )
        })
    }
}

pub struct Quote<'a> {
    pub target: AppendTarget,
    pub segment: &'a str,
    pub digest: &'a str,
}

/// The host resolves an embedded audio track and a fixed endpoint/account
/// handle. No plugin-supplied URL or file bytes enter this path.
#[derive(Clone, Copy)]
pub struct Clip<'a> {
    pub panel: &'a str,
    pub track: Track<'a>,
    pub start_ms: u64,
    pub recipient: u64,
}

/// One selected clip and one independent, explicitly approved upload. An
/// approval for an equally sized clip or a different account cannot match.
pub struct Transfer {
    source: Origin,
    scene: Scene,
    track: String,
    revision: Id,
    service: SpeechService,
    time: std::ops::Range<u64>,
    recipient: u64,
    access: Access,
    bytes: Vec<u8>,
}

impl Transfer {
    pub fn preview(
        host: &mut Host<'_>,
        event: Invocation,
        clip: Clip<'_>,
        pcm: &[i16],
    ) -> Result<Self, ErrorCode> {
        let Clip {
            panel,
            track,
            start_ms,
            recipient,
        } = clip;
        let scene = track.scene;
        if !scene.valid(host.scope)
            || recipient == 0
            || pcm.is_empty()
            || track.revision.0 == 0
            || !iris_api::is_valid_id(track.name)
        {
            return Err(ErrorCode::InvalidArgument);
        }
        // The learning panel's existing limit is eight seconds of mono
        // 16 kHz s16le. Show and send the very same canonical WAV.
        if pcm.len() > 8 * MEDIA_AUDIO_SAMPLE_RATE as usize {
            return Err(ErrorCode::QuotaExceeded);
        }
        let duration = (pcm.len() as u64 * 1000).div_ceil(u64::from(MEDIA_AUDIO_SAMPLE_RATE));
        let end = start_ms
            .checked_add(duration)
            .filter(|ms| *ms <= scene.duration_ms)
            .ok_or(ErrorCode::RangeInvalid)?;
        let service = host
            .index
            .get(host.registration)
            .and_then(|m| m.dock_panels.iter().find(|p| p.id == panel))
            .and_then(|p| p.speech.clone())
            .ok_or(ErrorCode::Denied)?;
        service.validate().map_err(|_| ErrorCode::Denied)?;
        let source = event.origin.clone();
        let handle = ticket()?.0;
        let access = Access::local(
            Capability::UploadSelection,
            Requester::User,
            handle,
            scene.key.revision.0,
        )
        .to_recipient(recipient, 44 + pcm.len() as u64 * 2);
        event.finish(host, &[Capability::TranscribeAudio], || Self {
            source,
            scene,
            track: track.name.to_owned(),
            revision: track.revision,
            service,
            time: start_ms..end,
            recipient,
            access,
            bytes: wav(pcm),
        })
    }

    pub fn reviewed_access(&self) -> Access {
        self.access
    }
    pub fn recipient(&self) -> u64 {
        self.recipient
    }
    pub fn byte_count(&self) -> usize {
        self.bytes.len()
    }
    pub fn service(&self) -> &SpeechService {
        &self.service
    }
    pub fn time_range(&self) -> std::ops::Range<u64> {
        self.time.clone()
    }
    pub fn track(&self) -> &str {
        &self.track
    }

    /// The trusted transport receives the reviewed bytes only inside execute.
    /// Do not grant a raw network capability to the media-notes worker.
    pub fn send<T>(
        self,
        uploader: &mut Host<'_>,
        event: Invocation,
        current: Track<'_>,
        recipient: u64,
        send: impl FnOnce(u64, &SpeechService, &[u8]) -> T,
    ) -> Result<T, ErrorCode> {
        if uploader.access != self.access
            || current.scene != self.scene
            || current.name != self.track
            || current.revision != self.revision
            || recipient != self.recipient
            || !self.source.valid(uploader)
            || self.source.registration == *uploader.registration
        {
            return Err(ErrorCode::Denied);
        }
        event.finish(uploader, &[Capability::UploadSelection], || {
            send(self.recipient, &self.service, &self.bytes)
        })
    }
}

fn wav(pcm: &[i16]) -> Vec<u8> {
    let size = pcm.len() as u32 * 2;
    let mut bytes = Vec::with_capacity(size as usize + 44);
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&(size + 36).to_le_bytes());
    bytes.extend_from_slice(b"WAVEfmt ");
    bytes.extend_from_slice(&16_u32.to_le_bytes());
    bytes.extend_from_slice(&1_u16.to_le_bytes());
    bytes.extend_from_slice(&1_u16.to_le_bytes());
    bytes.extend_from_slice(&MEDIA_AUDIO_SAMPLE_RATE.to_le_bytes());
    bytes.extend_from_slice(&(MEDIA_AUDIO_SAMPLE_RATE * 2).to_le_bytes());
    bytes.extend_from_slice(&2_u16.to_le_bytes());
    bytes.extend_from_slice(&16_u16.to_le_bytes());
    bytes.extend_from_slice(b"data");
    bytes.extend_from_slice(&size.to_le_bytes());
    bytes.extend(pcm.iter().flat_map(|s| s.to_le_bytes()));
    bytes
}
