//! Ordinary Normal-mode local transcription lifecycle. Strictly gated on an
//! explicit user-selected verified local provider/model: never auto-runs and
//! never falls back to a cloud service. The synchronous `Journal` runs on the
//! local analysis worker, never GPUI or `ProfileWriter`.
#[cfg(test)]
use super::{Target, work};
#[cfg(test)]
use crate::profile::{
    ProfileClient, SubmitError,
    journal::{Domain, SqliteJournal},
};
#[cfg(test)]
use futures::executor::block_on;
use iris_app::AudioTrack;
#[cfg(test)]
use iris_base::{
    fs_util::new_file::{NewFile, PendingFile, checkpoint_digest, content_sha256},
    text::has_control_or_bidi,
};
#[cfg(test)]
use iris_data::ProfileMode;
#[cfg(test)]
use iris_plugin_host::{
    grants::{Access, Requester},
    highlights::{
        Capability, ErrorCode, Host, Invocation,
        study::{LocalPlan, LocalTranscription, ProcessedBlock},
    },
    jobs::{Error, Journal},
};
#[cfg(test)]
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

#[cfg(test)]
mod tests;

/// Explicitly user-selected local speech recognizer identity. `None` by
/// default so local transcription never auto-runs or fabricates cloud output.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct LocalProvider {
    pub id: String,
    pub version: String,
    pub sha256: [u8; 32],
    pub license: String,
}

#[cfg(test)]
impl LocalProvider {
    pub(super) fn validated(
        id: impl Into<String>,
        version: impl Into<String>,
        sha256: [u8; 32],
        license: impl Into<String>,
    ) -> Result<Self, ErrorCode> {
        let id = id.into();
        let version = version.into();
        let license = license.into();
        let valid_text = |s: &str, max: usize| {
            let trimmed = s.trim();
            !trimmed.is_empty()
                && trimmed.len() == s.len()
                && trimmed.chars().count() <= max
                && !has_control_or_bidi(trimmed)
        };
        if !valid_text(&id, 80) || !valid_text(&version, 32) || !valid_text(&license, 128) {
            return Err(ErrorCode::InvalidArgument);
        }
        Ok(Self {
            id,
            version,
            sha256,
            license,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Control {
    Start,
    Resume,
    Pause,
    Cancel,
    ExportSrt,
}

impl Control {
    pub(super) fn strings(self) -> (&'static str, &'static str) {
        match self {
            Self::Start => ("study-transcribe-start", "开始本地转写"),
            Self::Resume => ("study-transcribe-resume", "继续本地转写"),
            Self::Pause => ("study-transcribe-pause", "暂停本地转写"),
            Self::Cancel => ("study-transcribe-cancel", "取消本地转写"),
            Self::ExportSrt => ("study-transcribe-export", "导出 SRT…"),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Phase {
    #[default]
    Idle,
    Running,
    Paused,
    #[cfg(test)]
    Completed,
    Cancelled,
}

/// Host-owned study-panel controller for explicit local transcription tasks.
/// Bound to the active local audio track and media PTS; resilient to seek and
/// playback speed changes, while invalidating cleanly on audio track switches.
pub(super) struct Controller {
    provider: Option<LocalProvider>,
    phase: Phase,
    bound_track: Option<AudioTrack>,
    confirmed_pts_ms: Option<i64>,
    segments: usize,
}

impl Controller {
    pub(super) fn new(audio_track: Option<AudioTrack>) -> Self {
        Self {
            provider: None,
            phase: Phase::Idle,
            bound_track: audio_track,
            confirmed_pts_ms: None,
            segments: 0,
        }
    }

    pub(super) fn controls(&self, authorized: bool) -> Vec<Control> {
        if !authorized {
            return Vec::new();
        }
        match self.phase {
            Phase::Idle | Phase::Cancelled => vec![Control::Start],
            Phase::Running => vec![Control::Pause, Control::Cancel],
            Phase::Paused => {
                let mut out = vec![Control::Resume, Control::Cancel];
                if self.segments > 0 {
                    out.push(Control::ExportSrt);
                }
                out
            }
            #[cfg(test)]
            Phase::Completed => vec![Control::ExportSrt, Control::Start],
        }
    }

    pub(super) fn status_line(&self, authorized: bool) -> Option<&'static str> {
        if !authorized {
            return None;
        }
        Some(match self.phase {
            Phase::Idle if self.provider.is_none() => {
                "本地转写未启动：需先显式选择已核验的本地模型，不自动运行，也不上传音频。"
            }
            Phase::Idle => "已选本地转写模型，待手动开始，音频仅在本机处理。",
            Phase::Running => "正在按媒体时间轴本地转写当前音轨，快进或倍速不会中断进度。",
            Phase::Paused => "本地转写已暂停，保留已确认进度，可随时继续或导出 SRT。",
            #[cfg(test)]
            Phase::Completed => "本地转写已完成，可通过原生保存对话框分块导出 SRT。",
            Phase::Cancelled => "本地转写已取消或因切换音轨重置，请重新确认后开始。",
        })
    }

    pub(super) fn apply(
        &mut self,
        action: Control,
        current_track: Option<AudioTrack>,
    ) -> &'static str {
        if self.phase != Phase::Idle && self.bound_track != current_track {
            self.reset_on_track_change(current_track);
            return "音轨已切换，原本地转写任务已取消，请重新开始。";
        }
        match action {
            Control::Start => {
                if self.provider.is_none() {
                    return "尚未选择已核验的本地转写模型，未启动任务，也没有上传任何音频。";
                }
                self.bound_track = current_track;
                self.phase = Phase::Running;
                self.confirmed_pts_ms = Some(0);
                self.segments = 0;
                "已启动本机当前音轨转写，不发送任何网络请求。"
            }
            Control::Pause if self.phase == Phase::Running => {
                self.phase = Phase::Paused;
                "已暂停本地转写，已确认的媒体时间点已保留。"
            }
            Control::Resume if self.phase == Phase::Paused => {
                if self.provider.is_none() {
                    self.phase = Phase::Cancelled;
                    return "本地转写模型不可用，已取消恢复。";
                }
                self.phase = Phase::Running;
                "已按已确认的媒体时间点继续本地转写。"
            }
            Control::Cancel if matches!(self.phase, Phase::Running | Phase::Paused) => {
                self.phase = Phase::Cancelled;
                "已取消本地转写任务。"
            }
            #[cfg(test)]
            Control::ExportSrt if self.phase == Phase::Completed && self.segments > 0 => {
                "请通过原生保存对话框选择尚不存在的 .srt 文件，按 16 KiB 分块写入。"
            }
            Control::ExportSrt if self.phase == Phase::Paused && self.segments > 0 => {
                "请通过原生保存对话框选择尚不存在的 .srt 文件，按 16 KiB 分块写入。"
            }
            _ => "当前状态下无法执行该本地转写操作。",
        }
    }

    pub(super) fn reset_on_track_change(&mut self, current_track: Option<AudioTrack>) -> bool {
        if self.bound_track == current_track {
            return false;
        }
        let interrupted = matches!(self.phase, Phase::Running | Phase::Paused);
        self.bound_track = current_track;
        if interrupted {
            self.phase = Phase::Cancelled;
            self.confirmed_pts_ms = None;
        }
        interrupted
    }

    #[cfg(test)]
    pub(super) fn select_provider(&mut self, provider: LocalProvider) {
        self.provider = Some(provider);
    }

    #[cfg(test)]
    pub(super) fn phase(&self) -> Phase {
        self.phase
    }

    #[cfg(test)]
    pub(super) fn record_progress(&mut self, pts_ms: i64, segments: usize, completed: bool) {
        if self.phase == Phase::Running {
            self.confirmed_pts_ms = Some(pts_ms);
            self.segments = segments;
            if completed {
                self.phase = Phase::Completed;
            }
        }
    }

    /// Seek and playback speed changes do not disturb a PTS-anchored local
    /// transcription task as long as the audio track identity is unchanged.
    #[cfg(test)]
    pub(super) fn observe_playback_seek_or_speed(
        &mut self,
        current_track: Option<AudioTrack>,
    ) -> bool {
        if self.bound_track != current_track {
            self.reset_on_track_change(current_track);
            return false;
        }
        matches!(self.phase, Phase::Running | Phase::Paused)
    }
}

/// Explicit outbound cloud translation gate. Never executes or sends any byte
/// unless all three capabilities (`SubtitleTranslate`, `NetHttp`,
/// `UploadSelection`) are granted and the user explicitly approved the exact
/// recipient, byte count, and paid-service disclosure.
#[cfg(test)]
pub(super) struct CloudTranslationApproval {
    pub recipient: String,
    pub bytes: usize,
    pub paid_service_acknowledged: bool,
    pub capabilities: Vec<Capability>,
}

#[cfg(test)]
pub(super) fn request_cloud_translation(
    approval: Option<&CloudTranslationApproval>,
    recipient: &str,
    payload: &[u8],
    egress_bytes: &mut u64,
) -> Result<(), ErrorCode> {
    let Some(approval) = approval else {
        return Err(ErrorCode::Denied);
    };
    let required = [
        Capability::SubtitleTranslate,
        Capability::NetHttp,
        Capability::UploadSelection,
    ];
    if !required
        .iter()
        .all(|cap| approval.capabilities.contains(cap))
        || !approval.paid_service_acknowledged
        || approval.recipient.trim().is_empty()
        || approval.recipient != recipient
        || approval.bytes != payload.len()
        || payload.is_empty()
    {
        return Err(ErrorCode::Denied);
    }
    // Even with approval, this local-only module never fabricates cloud replies.
    let _ = egress_bytes;
    Err(ErrorCode::Unsupported)
}

#[cfg(test)]
fn invoke(host: &mut Host<'_>, access: Access) -> Result<Invocation, ErrorCode> {
    let approved = host.session.bind(host.index, access)?;
    host.access = access;
    Invocation::begin(host, &approved, Instant::now() + Duration::from_secs(60))
}

#[cfg(test)]
struct Checkpoints {
    client: ProfileClient,
    target: Target,
    digest: String,
    job: u64,
    lease: Arc<Invocation>,
}

#[cfg(test)]
impl Checkpoints {
    fn run<T: Send + 'static>(
        &self,
        profile: u64,
        id: u64,
        operation: impl FnOnce(&mut dyn Journal) -> Result<T, Error> + Send + 'static,
    ) -> Result<T, Error> {
        if id != self.job || profile != self.target.media.profile.0 || !self.lease.active() {
            return Err(Error::Denied);
        }
        let target = self.target;
        let lease = self.lease.clone();
        let digest = self.digest.clone();
        let pending = self
            .client
            .submit(move |db| {
                if !lease.active() || work::digest(db, target).as_ref() != Ok(&digest) {
                    return Err(Error::Changed);
                }
                let mut journal = SqliteJournal::new(
                    db,
                    (profile, target.session),
                    Domain::Transcription,
                    || lease.active(),
                );
                operation(&mut journal)
            })
            .map_err(|error| match error {
                SubmitError::Busy => Error::Pending,
                _ => Error::Journal,
            })?;
        block_on(pending.recv()).map_err(|_| Error::Unknown)?
    }
}

#[cfg(test)]
impl Journal for Checkpoints {
    fn load(&self, profile: u64, id: u64) -> Result<Option<(u64, Vec<u8>)>, Error> {
        self.run(profile, id, move |log| log.load(profile, id))
    }

    fn commit(
        &mut self,
        profile: u64,
        id: u64,
        expected: Option<u64>,
        value: &[u8],
    ) -> Result<u64, Error> {
        let bytes = value.to_vec();
        self.run(profile, id, move |log| {
            log.commit(profile, id, expected, &bytes)
        })
    }
}

#[cfg(test)]
#[derive(Clone, Copy)]
enum Start {
    Create,
    Resume,
}

#[cfg(test)]
struct Task {
    job: LocalTranscription,
    journal: Checkpoints,
}

#[cfg(test)]
impl Task {
    fn open(
        host: &mut Host<'_>,
        client: &ProfileClient,
        target: Target,
        media_sha256: [u8; 32],
        input: LocalPlan<'_>,
        start: Start,
    ) -> Result<Self, ErrorCode> {
        if !client.persistent()
            || target.mode != ProfileMode::Normal
            || target.session != client.session_id()
            || target.media.profile.0 != client.profile_id()
            || target.media != input.track.scene.key
            || input.resource.object != target.media.content.0
            || input.resource.revision != target.media.revision.0
            || input.resource.account != 0
        {
            return Err(ErrorCode::Denied);
        }
        let mut journal = Checkpoints {
            client: client.clone(),
            target,
            digest: iris_base::text::hex_encode(&media_sha256),
            job: input.job,
            lease: Arc::new(invoke(host, input.access())?),
        };
        let event = invoke(host, input.access())?;
        let job = match start {
            Start::Create => LocalTranscription::create(host, event, input, &mut journal)?,
            Start::Resume => LocalTranscription::resume(host, event, input, &mut journal)?,
        };
        Ok(Self { job, journal })
    }

    fn confirm(
        &mut self,
        host: &Host<'_>,
        current: LocalPlan<'_>,
        block: ProcessedBlock,
    ) -> Result<(), ErrorCode> {
        self.job.confirm(host, current, block, &mut self.journal)
    }

    fn export(
        &self,
        host: &mut Host<'_>,
        current: LocalPlan<'_>,
        destination: NewFile,
    ) -> Result<Export<'_>, ErrorCode> {
        self.job.verify_checkpoint(host, current, &self.journal)?;
        let transcript = self.job.transcript(host, current)?;
        let access = output_access(&destination, current);
        let lease = invoke(host, access)?;
        let event = invoke(host, access)?;
        let mut srt = transcript.subrip(host, event, current.track, Vec::new())?;
        while !srt.advance(host, current.track)? {}
        let bytes = srt.finish(host, current.track)?;
        let file = destination
            .stage(bytes.len() as u64, Some(content_sha256(&bytes)))
            .map_err(|_| ErrorCode::IoError)?;
        Ok(Export {
            task: self,
            lease,
            file,
            bytes,
        })
    }
}

/// Bind export approval to the picker destination and exact source.
#[cfg(test)]
pub(super) fn output_access(destination: &NewFile, input: LocalPlan<'_>) -> Access {
    let media = input.track.scene.key;
    let key = checkpoint_digest(&[
        b"iris-study-subrip",
        &destination.checkpoint_key(),
        &input.job.to_be_bytes(),
        &media.profile.0.to_be_bytes(),
        &media.content.0.to_be_bytes(),
        &media.revision.0.to_be_bytes(),
        input.track.name.as_bytes(),
        &input.audio_sha256,
        &input.recognizer_sha256,
    ]);
    let (fields, _) = key.as_chunks::<8>();
    Access::local(
        Capability::MediaEnhance,
        Requester::User,
        u64::from_be_bytes(fields[0]),
        u64::from_be_bytes(fields[1]),
    )
}

#[cfg(test)]
struct Export<'a> {
    task: &'a Task,
    lease: Invocation,
    file: PendingFile,
    bytes: Vec<u8>,
}

#[cfg(test)]
impl Export<'_> {
    fn check(&self, host: &Host<'_>, current: LocalPlan<'_>) -> Result<(), ErrorCode> {
        if !self.lease.active() || !self.task.journal.lease.active() {
            return Err(ErrorCode::Denied);
        }
        self.task
            .job
            .verify_checkpoint(host, current, &self.task.journal)
    }

    fn advance(
        &mut self,
        host: &Host<'_>,
        current: LocalPlan<'_>,
        budget: usize,
    ) -> Result<bool, ErrorCode> {
        self.check(host, current)?;
        if budget == 0 {
            return Err(ErrorCode::Backpressure);
        }
        let remaining = &self.bytes[self.file.confirmed() as usize..];
        if !remaining.is_empty() {
            self.file
                .append(&remaining[..remaining.len().min(budget).min(16 * 1024)])
                .map_err(|_| ErrorCode::IoError)?;
        }
        Ok(self.file.confirmed() == self.bytes.len() as u64)
    }

    fn publish(mut self, host: &Host<'_>, current: LocalPlan<'_>) -> Result<[u8; 32], ErrorCode> {
        self.check(host, current)?;
        self.file
            .publish(|| self.lease.active() && self.task.journal.lease.active())
            .map_err(|_| ErrorCode::IoError)
    }
}
