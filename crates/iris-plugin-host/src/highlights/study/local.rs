//! One trusted local recognizer, one fixed stream, one confirmed prefix.
//! The profile owner supplies its Journal only at the save/load boundary.
use super::{
    Access, Capability, ErrorCode, Host, Id, Invocation, Origin, Requester, Scene, SourceClock,
    TIMED_TEXT_MAX_SEGMENTS, TimedTextSegment, Track, Transcript, bounded_json, ticket,
};
use crate::jobs::{Error, Journal};
use iris_api::v2::{
    MESSAGE_LIMIT,
    task::{MEDIA_AUDIO_MAX_MS, MEDIA_AUDIO_SAMPLE_RATE},
};
use iris_core::resource::ResourceId;
use ring::digest::{SHA256, digest};
use serde::{Deserialize, Serialize};
use std::ops::Range;

const MAX_SAMPLES: u32 = MEDIA_AUDIO_MAX_MS * MEDIA_AUDIO_SAMPLE_RATE / 1000;

/// Resolved by the host after the user's local task and persistence decision.
/// The two fingerprints cover the original audio and the complete local
/// recognizer setup (engine, model, parameters and package), respectively.
#[derive(Clone, Copy)]
pub struct LocalPlan<'a> {
    pub job: u64,
    pub track: Track<'a>,
    pub resource: ResourceId,
    pub clock: SourceClock,
    pub audio_sha256: [u8; 32],
    pub recognizer_sha256: [u8; 32],
}

impl LocalPlan<'_> {
    pub fn access(&self) -> Access {
        Access::local(
            Capability::TranscribeAudio,
            Requester::User,
            self.job,
            self.track.scene.key.revision.0,
        )
        .with_source(self.resource.source, self.resource.account)
    }
}

/// Original half-open PTS interval. Only a confirmed discontinuity may
/// advance through a hole. A missing, short or failed read is not a gap.
pub enum AudioBlock<'a> {
    Samples {
        pts: Range<i64>,
        mono_16khz: &'a [i16],
    },
    Gap(Range<i64>),
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Definition {
    job: u64,
    plugin: String,
    manifest: [u8; 32],
    resource: [u64; 6],
    content: [u64; 2],
    audio: [u8; 32],
    recognizer: [u8; 32],
    track: String,
    duration_ms: u64,
    origin: i64,
    time_base: [u32; 2],
}

fn identity(resource: ResourceId) -> [u64; 6] {
    [
        resource.profile,
        resource.account,
        resource.source,
        resource.object,
        resource.revision,
        resource.representation,
    ]
}

impl Definition {
    fn resolve(host: &Host<'_>, plan: LocalPlan<'_>) -> Result<Self, ErrorCode> {
        let scene = plan.track.scene;
        let resource = plan.resource;
        if !scene.valid(host.scope) || host.access != plan.access() {
            return Err(ErrorCode::Denied);
        }
        if plan.job == 0
            || resource.profile != scene.key.profile.0
            || resource.object == 0
            || resource.revision == 0
            || resource.representation == 0
            || plan.audio_sha256 == [0; 32]
            || plan.recognizer_sha256 == [0; 32]
            || plan.track.revision.0 == 0
            || !iris_api::is_valid_id(plan.track.name)
            || plan.clock.position(plan.clock.zero_pts) != Some(0)
            || scene.duration_ms > 604_800_000
        {
            return Err(ErrorCode::InvalidArgument);
        }
        let manifest = host
            .index
            .get(host.registration)
            .ok_or(ErrorCode::StaleHandle)?;
        let bytes =
            bounded_json::encode(manifest, MESSAGE_LIMIT).map_err(|_| ErrorCode::QuotaExceeded)?;
        let mut fingerprint = [0; 32];
        fingerprint.copy_from_slice(digest(&SHA256, &bytes).as_ref());
        Ok(Self {
            job: plan.job,
            plugin: host.registration.id().to_owned(),
            manifest: fingerprint,
            resource: identity(resource),
            content: [scene.key.content.0, scene.key.revision.0],
            audio: plan.audio_sha256,
            recognizer: plan.recognizer_sha256,
            track: plan.track.name.into(),
            duration_ms: scene.duration_ms,
            origin: plan.clock.zero_pts,
            time_base: [plan.clock.numerator, plan.clock.denominator],
        })
    }
}

/// Durable data contains no URL, plaintext audio, backend ordinal, active
/// generation, grant, session or pending delivery handle.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    definition: Definition,
    blocks: Vec<Block>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Block {
    start: i64,
    end: i64,
    samples: u32,
    rows: Vec<TimedTextSegment>,
}

fn journal_error(error: Error) -> ErrorCode {
    match error {
        Error::Changed => ErrorCode::StaleHandle,
        Error::Denied => ErrorCode::Denied,
        Error::Budget => ErrorCode::QuotaExceeded,
        Error::Pending => ErrorCode::Backpressure,
        _ => ErrorCode::IoError,
    }
}

impl Record {
    fn cursor(&self) -> i64 {
        self.blocks
            .last()
            .map_or(self.definition.origin, |block| block.end)
    }

    fn save(&self, writer: &mut dyn Journal, expected: Option<u64>) -> Result<u64, ErrorCode> {
        let bytes =
            bounded_json::encode(self, MESSAGE_LIMIT).map_err(|_| ErrorCode::QuotaExceeded)?;
        let revision = writer
            .commit(
                self.definition.resource[0],
                self.definition.job,
                expected,
                &bytes,
            )
            .map_err(journal_error)?;
        if revision <= expected.unwrap_or_default() {
            return Err(ErrorCode::StaleHandle);
        }
        Ok(revision)
    }

    fn validate(
        &self,
        clock: SourceClock,
        track: Track<'_>,
        source: &Origin,
    ) -> Result<(), ErrorCode> {
        let mut cursor = clock.zero_pts;
        let mut rows = Vec::new();
        for block in &self.blocks {
            let samples =
                (block.samples != 0).then_some((block.samples as usize, MEDIA_AUDIO_SAMPLE_RATE));
            let range = clock
                .interval(
                    cursor,
                    block.start..block.end,
                    track.scene.duration_ms,
                    samples,
                )
                .ok_or(ErrorCode::RangeInvalid)?;
            if (block.samples == 0 && !block.rows.is_empty())
                || block.samples > MAX_SAMPLES
                || block.rows.iter().any(|row| {
                    row.start_ms.0 < range.start
                        || row.end_ms.0 > range.end
                        || row.translation.is_some()
                })
            {
                return Err(ErrorCode::InvalidArgument);
            }
            cursor = block.end;
            rows.extend_from_slice(&block.rows);
        }
        if !rows.is_empty() {
            Transcript::build(source.clone(), track, rows)?;
        }
        Ok(())
    }
}

/// An outstanding local result. The process-local ticket is never restored.
pub struct ProcessedBlock {
    id: Id,
    block: Block,
}

pub struct LocalTranscription {
    source: Origin,
    scene: Scene,
    track_revision: Id,
    clock: SourceClock,
    record: Record,
    revision: Option<u64>,
    pending: Option<Id>,
}

impl LocalTranscription {
    pub fn create(
        host: &mut Host<'_>,
        event: Invocation,
        plan: LocalPlan<'_>,
        journal: &mut dyn Journal,
    ) -> Result<Self, ErrorCode> {
        let definition = Definition::resolve(host, plan)?;
        let source = event.origin.clone();
        event.finish(host, &[Capability::TranscribeAudio], || {
            let record = Record {
                definition,
                blocks: Vec::new(),
            };
            let revision = record.save(journal, None)?;
            Ok(Self::open(plan, source, record, revision))
        })?
    }

    /// Re-resolve the logical track and request a fresh grant first. Backend
    /// track numbers and load identifiers can legitimately change on reopen.
    pub fn resume(
        host: &mut Host<'_>,
        event: Invocation,
        plan: LocalPlan<'_>,
        journal: &mut dyn Journal,
    ) -> Result<Self, ErrorCode> {
        let expected = Definition::resolve(host, plan)?;
        let source = event.origin.clone();
        event.finish(host, &[Capability::TranscribeAudio], || {
            let (revision, bytes) = journal
                .load(plan.resource.profile, plan.job)
                .map_err(journal_error)?
                .ok_or(ErrorCode::StaleHandle)?;
            let record: Record = bounded_json::decode_exact(&bytes, MESSAGE_LIMIT)
                .map_err(|_| ErrorCode::InvalidArgument)?;
            if revision == 0 || record.definition != expected {
                return Err(ErrorCode::StaleHandle);
            }
            record.validate(plan.clock, plan.track, &source)?;
            // Claim the current revision before a suspended instance can
            // commit a stale in-flight segment over the recovered prefix.
            let revision = record.save(journal, Some(revision))?;
            Ok(Self::open(plan, source, record, revision))
        })?
    }

    fn open(plan: LocalPlan<'_>, source: Origin, record: Record, revision: u64) -> Self {
        Self {
            source,
            scene: plan.track.scene,
            track_revision: plan.track.revision,
            clock: plan.clock,
            record,
            revision: Some(revision),
            pending: None,
        }
    }

    pub fn next_pts(&self) -> i64 {
        self.record.cursor()
    }

    /// A different window may have claimed this task since the last segment.
    /// Re-read the authenticated profile row before an external publication.
    pub fn verify_checkpoint(
        &self,
        host: &Host<'_>,
        current: LocalPlan<'_>,
        journal: &dyn Journal,
    ) -> Result<(), ErrorCode> {
        self.check(host, current)?;
        let (revision, bytes) = journal
            .load(current.resource.profile, current.job)
            .map_err(journal_error)?
            .ok_or(ErrorCode::StaleHandle)?;
        if self.revision != Some(revision)
            || bytes
                != bounded_json::encode(&self.record, MESSAGE_LIMIT)
                    .map_err(|_| ErrorCode::QuotaExceeded)?
        {
            return Err(ErrorCode::StaleHandle);
        }
        Ok(())
    }

    fn check(&self, host: &Host<'_>, current: LocalPlan<'_>) -> Result<(), ErrorCode> {
        if self.revision.is_none() {
            return Err(ErrorCode::BadState);
        }
        let fixed = &self.record.definition;
        if self.source.registration != *host.registration
            || !self.source.valid(host)
            || !self.scene.same_load(current.track.scene)
            || self.track_revision != current.track.revision
            || fixed.track != current.track.name
            || fixed.job != current.job
            || fixed.resource != identity(current.resource)
            || fixed.audio != current.audio_sha256
            || fixed.recognizer != current.recognizer_sha256
            || self.clock != current.clock
        {
            return Err(ErrorCode::StaleHandle);
        }
        Ok(())
    }

    /// The host resolves the job's original stream independently of the UI's
    /// selected track. Dispatch on a bounded worker. The recognizer supplies millisecond
    /// offsets relative to this PCM block. It never sees playback position,
    /// speed, a network endpoint, or any implicit translation service.
    pub fn process(
        &mut self,
        host: &Host<'_>,
        current: LocalPlan<'_>,
        audio: AudioBlock<'_>,
        recognize: impl FnOnce(&[i16]) -> Result<Vec<TimedTextSegment>, ErrorCode>,
    ) -> Result<ProcessedBlock, ErrorCode> {
        self.pending = None;
        self.check(host, current)?;
        let (pts, pcm) = match audio {
            AudioBlock::Samples { pts, mono_16khz } => (pts, Some(mono_16khz)),
            AudioBlock::Gap(pts) => (pts, None),
        };
        let samples = pcm.map(|data| (data.len(), MEDIA_AUDIO_SAMPLE_RATE));
        let interval = self
            .clock
            .interval(
                self.next_pts(),
                pts.clone(),
                self.scene.duration_ms,
                samples,
            )
            .ok_or(ErrorCode::RangeInvalid)?;
        if pcm.is_some_and(|data| data.len() > MAX_SAMPLES as usize) {
            return Err(ErrorCode::QuotaExceeded);
        }
        let mut rows = match pcm {
            Some(data) => recognize(data)?,
            None => Vec::new(),
        };
        if rows.len() > TIMED_TEXT_MAX_SEGMENTS
            || bounded_json::encode(&rows, MESSAGE_LIMIT).is_err()
        {
            return Err(ErrorCode::QuotaExceeded);
        }
        for row in &mut rows {
            if row.end_ms.0 > interval.end - interval.start
                || row.start_ms >= row.end_ms
                || row.translation.is_some()
            {
                return Err(ErrorCode::InvalidArgument);
            }
            row.start_ms.0 += interval.start;
            row.end_ms.0 += interval.start;
        }
        let id = ticket()?;
        let block = Block {
            start: pts.start,
            end: pts.end,
            samples: pcm.map_or(0, |data| data.len() as u32),
            rows,
        };
        self.pending = Some(id);
        Ok(ProcessedBlock { id, block })
    }

    /// Only a successful compare-and-swap advances the durable cursor. On an
    /// uncertain write, re-open the journal to discover what actually committed.
    pub fn confirm(
        &mut self,
        host: &Host<'_>,
        current: LocalPlan<'_>,
        result: ProcessedBlock,
        journal: &mut dyn Journal,
    ) -> Result<(), ErrorCode> {
        if self.pending != Some(result.id) {
            return Err(ErrorCode::StaleHandle);
        }
        self.pending = None;
        self.check(host, current)?;
        let mut next = self.record.clone();
        next.blocks.push(result.block);
        next.validate(self.clock, current.track, &self.source)?;
        // Do not submit a second write or repeat analysis after losing a reply.
        let expected = self.revision.take().ok_or(ErrorCode::BadState)?;
        self.revision = Some(next.save(journal, Some(expected))?);
        self.record = next;
        Ok(())
    }

    pub fn transcript(
        &self,
        host: &Host<'_>,
        current: LocalPlan<'_>,
    ) -> Result<Transcript, ErrorCode> {
        self.check(host, current)?;
        if self.clock.position(self.next_pts()) != Some(self.scene.duration_ms) {
            return Err(ErrorCode::BadState);
        }
        let rows = self
            .record
            .blocks
            .iter()
            .flat_map(|block| block.rows.iter().cloned())
            .collect();
        Transcript::build(self.source.clone(), current.track, rows)
    }
}
