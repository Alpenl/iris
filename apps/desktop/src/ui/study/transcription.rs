//! Ordinary Normal-mode local transcription lifecycle. Strictly gated on an
//! explicit user-selected verified local provider/model: never auto-runs and
//! never falls back to a cloud service. The synchronous `Journal` runs on the
//! local analysis worker, never GPUI or `ProfileWriter`.
use iris_app::AudioTrack;
use iris_base::{rt::CancelToken, text::has_control_or_bidi};
use iris_plugin_host::highlights::{Capability, ErrorCode};
#[cfg(test)]
use {
    super::{Target, work},
    crate::profile::{
        ProfileClient, SubmitError,
        journal::{Domain, SqliteJournal},
    },
    futures::executor::block_on,
    iris_base::fs_util::new_file::{NewFile, PendingFile, checkpoint_digest, content_sha256},
    iris_data::ProfileMode,
    iris_plugin_host::{
        grants::{Access, Requester},
        highlights::{
            Host, Invocation,
            study::{LocalPlan, LocalTranscription, ProcessedBlock},
        },
        jobs::{Error, Journal},
    },
    std::{
        sync::Arc,
        time::{Duration, Instant},
    },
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

impl LocalProvider {
    #[cfg_attr(not(test), allow(dead_code))]
    pub(super) fn validated(
        id: impl Into<String>,
        version: impl Into<String>,
        sha256: [u8; 32],
        license: impl Into<String>,
    ) -> Result<Self, ErrorCode> {
        let (id, version, license) = (id.into(), version.into(), license.into());
        let ok = |s: &str, max| {
            let t = s.trim();
            !t.is_empty()
                && t.len() == s.len()
                && t.chars().count() <= max
                && !has_control_or_bidi(t)
        };
        if !ok(&id, 80) || !ok(&version, 32) || !ok(&license, 128) || sha256 == [0; 32] {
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
            Self::ExportSrt => ("study-transcribe-export", "导出 SRT"),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Phase {
    #[default]
    Idle,
    Running,
    Paused,
    Completed,
    Cancelled,
}

/// Track-bound monotonic generation token attached to every local
/// transcription run. Switching audio tracks, reordering the track list
/// (changing `AudioTrack::revision`), cancelling, or starting a new run bumps
/// `generation` so late callbacks from prior runs fail closed with zero state
/// mutation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct TrackGeneration {
    pub track: Option<AudioTrack>,
    pub generation: u64,
}

/// Host-owned study-panel controller for explicit local transcription tasks.
/// Bound to the active local audio track and media PTS; resilient to seek and
/// playback speed changes, while invalidating cleanly on audio track switches
/// or track-list reorders.
pub(super) struct Controller {
    provider: Option<LocalProvider>,
    phase: Phase,
    bound_track: Option<AudioTrack>,
    generation: u64,
    operations: CancelToken,
    confirmed_pts_ms: Option<i64>,
    segments: usize,
}

impl Controller {
    pub(super) fn new(audio_track: Option<AudioTrack>) -> Self {
        Self {
            provider: None,
            phase: Phase::Idle,
            bound_track: audio_track,
            generation: 1,
            operations: CancelToken::new(),
            confirmed_pts_ms: None,
            segments: 0,
        }
    }

    pub(super) fn current_generation(&self) -> TrackGeneration {
        TrackGeneration {
            track: self.bound_track,
            generation: self.generation,
        }
    }

    pub(super) fn bind_operation(&self, stop: &CancelToken) -> bool {
        self.operations.link(stop).is_ok()
    }

    fn advance_generation(&mut self) {
        std::mem::take(&mut self.operations).cancel();
        self.generation = self.generation.saturating_add(1);
    }

    fn cancel_run(&mut self) {
        self.advance_generation();
        self.phase = Phase::Cancelled;
        self.confirmed_pts_ms = None;
        self.segments = 0;
    }

    pub(super) fn controls(&self, authorized: bool) -> Vec<Control> {
        if !authorized {
            return Vec::new();
        }
        let mut out = match self.phase {
            Phase::Idle | Phase::Cancelled => vec![Control::Start],
            Phase::Running => vec![Control::Pause, Control::Cancel],
            Phase::Paused => vec![Control::Resume, Control::Cancel],
            Phase::Completed => Vec::new(),
        };
        if matches!(self.phase, Phase::Paused | Phase::Completed) && self.segments > 0 {
            out.push(Control::ExportSrt);
        }
        if self.phase == Phase::Completed {
            out.push(Control::Start);
        }
        out
    }

    pub(super) fn status_detail(&self, authorized: bool) -> Option<String> {
        if !authorized {
            return None;
        }
        let base = match self.phase {
            Phase::Idle if self.provider.is_none() => {
                "本地转写未启动：需先显式选择已核验的本地模型，不自动运行，也不上传音频。"
            }
            Phase::Idle => "已选本地转写模型，待手动开始，音频仅在本机处理。",
            Phase::Running => "正在按媒体时间轴本地转写当前音轨，快进或倍速不会中断进度。",
            Phase::Paused => "本地转写已暂停，保留已确认进度，可随时继续或导出 SRT。",
            Phase::Completed => "本地转写已完成，可通过原生保存对话框分块导出 SRT。",
            Phase::Cancelled => "本地转写已取消或因切换音轨重置，请重新确认后开始。",
        };
        let mut notes = Vec::with_capacity(3);
        if let Some(p) = &self.provider {
            notes.push(format!("模型 {} {}", p.id, p.version));
        }
        if let Some(t) = self.bound_track {
            notes.push(format!(
                "音轨 {}/{} · 修订 {}",
                t.ordinal, t.count, t.revision
            ));
        }
        if let Some(pts_ms) = self.confirmed_pts_ms
            && matches!(
                self.phase,
                Phase::Running | Phase::Paused | Phase::Completed
            )
        {
            notes.push(format!("已确认 {} 段 · {} ms", self.segments, pts_ms));
        }
        Some(if notes.is_empty() {
            base.to_owned()
        } else {
            format!("{base}（{}）", notes.join(" · "))
        })
    }

    pub(super) fn apply(
        &mut self,
        action: Control,
        current_track: Option<AudioTrack>,
    ) -> &'static str {
        if self.bound_track != current_track {
            let active = self.phase != Phase::Idle;
            self.reset_on_track_change(current_track);
            if active {
                return "音轨已切换，原本地转写任务已取消，请重新开始。";
            }
        }
        match action {
            Control::Start
                if matches!(
                    self.phase,
                    Phase::Idle | Phase::Cancelled | Phase::Completed
                ) =>
            {
                if self.provider.is_none() {
                    return "尚未选择已核验的本地转写模型，未启动任务，也没有上传任何音频。";
                }
                self.bound_track = current_track;
                self.advance_generation();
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
                    self.cancel_run();
                    return "本地转写模型不可用，已取消恢复。";
                }
                self.phase = Phase::Running;
                "已按已确认的媒体时间点继续本地转写。"
            }
            Control::Cancel if matches!(self.phase, Phase::Running | Phase::Paused) => {
                self.cancel_run();
                "已取消本地转写任务。"
            }
            Control::ExportSrt
                if matches!(self.phase, Phase::Paused | Phase::Completed) && self.segments > 0 =>
            {
                "请通过原生保存对话框选择尚不存在的 .srt 文件，按 16 KiB 分块写入。"
            }
            _ => "当前状态下无法执行该本地转写操作。",
        }
    }

    pub(super) fn force_track_switch(&mut self, current_track: Option<AudioTrack>) -> bool {
        let interrupted = matches!(self.phase, Phase::Running | Phase::Paused);
        self.bound_track = current_track;
        if interrupted || self.phase == Phase::Completed {
            self.cancel_run();
        } else {
            self.advance_generation();
        }
        interrupted
    }

    pub(super) fn reset_on_track_change(&mut self, current_track: Option<AudioTrack>) -> bool {
        (self.bound_track != current_track) && self.force_track_switch(current_track)
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(super) fn select_provider(&mut self, provider: LocalProvider) {
        if self.provider.as_ref() == Some(&provider) {
            return;
        }
        if matches!(
            self.phase,
            Phase::Running | Phase::Paused | Phase::Completed
        ) {
            self.cancel_run();
        }
        self.provider = Some(provider);
    }

    pub(super) fn phase(&self) -> Phase {
        self.phase
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(super) fn confirm_progress(
        &mut self,
        expected: TrackGeneration,
        current_track: Option<AudioTrack>,
        pts_ms: i64,
        segments: usize,
        completed: bool,
    ) -> Result<(), ErrorCode> {
        if expected != self.current_generation()
            || current_track != self.bound_track
            || self.provider.is_none()
            || self.phase != Phase::Running
        {
            return Err(ErrorCode::StaleHandle);
        }
        if pts_ms < 0 {
            return Err(ErrorCode::RangeInvalid);
        }
        if self.confirmed_pts_ms.is_some_and(|prev| pts_ms < prev) || segments < self.segments {
            return Err(ErrorCode::StaleHandle);
        }
        self.confirmed_pts_ms = Some(pts_ms);
        self.segments = segments;
        if completed {
            self.phase = Phase::Completed;
        }
        Ok(())
    }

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
#[cfg_attr(not(test), allow(dead_code))]
pub(super) struct CloudTranslationApproval {
    pub recipient: String,
    pub bytes: usize,
    pub paid_service_acknowledged: bool,
    pub capabilities: Vec<Capability>,
}

#[cfg_attr(not(test), allow(dead_code))]
pub(super) fn request_cloud_translation(
    approval: Option<&CloudTranslationApproval>,
    recipient: &str,
    payload: &[u8],
    _egress_bytes: &mut u64,
) -> Result<(), ErrorCode> {
    let a = approval.ok_or(ErrorCode::Denied)?;
    let req = [
        Capability::SubtitleTranslate,
        Capability::NetHttp,
        Capability::UploadSelection,
    ];
    if !req.iter().all(|c| a.capabilities.contains(c))
        || !a.paid_service_acknowledged
        || a.recipient.trim().is_empty()
        || has_control_or_bidi(&a.recipient)
        || a.recipient != recipient
        || a.bytes != payload.len()
        || payload.is_empty()
    {
        return Err(ErrorCode::Denied);
    }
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
        resume: bool,
    ) -> Result<Self, ErrorCode> {
        if !client.persistent()
            || target.mode != ProfileMode::Normal
            || target.session != client.session_id()
            || target.media.profile.0 != client.profile_id()
            || target.media != input.track.scene.key
            || (
                input.resource.object,
                input.resource.revision,
                input.resource.account,
            ) != (target.media.content.0, target.media.revision.0, 0)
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
        let job = if resume {
            LocalTranscription::resume(host, event, input, &mut journal)?
        } else {
            LocalTranscription::create(host, event, input, &mut journal)?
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
        let (lease, event) = (invoke(host, access)?, invoke(host, access)?);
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

#[cfg(test)]
pub(super) fn output_access(destination: &NewFile, input: LocalPlan<'_>) -> Access {
    let m = input.track.scene.key;
    let key = checkpoint_digest(&[
        b"iris-study-subrip",
        &destination.checkpoint_key(),
        &input.job.to_be_bytes(),
        &m.profile.0.to_be_bytes(),
        &m.content.0.to_be_bytes(),
        &m.revision.0.to_be_bytes(),
        input.track.name.as_bytes(),
        &input.audio_sha256,
        &input.recognizer_sha256,
    ]);
    let f = key.as_chunks::<8>().0;
    let (a, b) = (u64::from_be_bytes(f[0]), u64::from_be_bytes(f[1]));
    Access::local(Capability::MediaEnhance, Requester::User, a, b)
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
