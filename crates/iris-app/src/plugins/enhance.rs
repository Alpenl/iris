//! Media enhancement application (`ReadyEffect`), timed-overlay frame stepping,
//! and host/plugin annotation coordination for [`super::PluginController`].

use std::sync::Arc;
use std::time::{Duration, Instant};

use iris_api::v2::{
    ErrorCode, Generation,
    enhance::{HeatRange, SkipRange},
};
use iris_base::net::http_client::HttpCancel;
use iris_core::library::Kind;
use iris_core::media_uri::MediaUri;
use iris_core::store::{
    AnnotationEdit as StoreAnnotationEdit, AnnotationSnapshot, AnnotationTarget, Store,
};
use iris_plugin_host::{
    EnhancementOutcome, EnhancementRequest, HostAnnotationJob, OverlayFrame, OverlayStep,
    PluginHost, PollReport, ReadyEffect, WindowSession, annotation_error_code,
};

use super::ports::{PluginBatchOutcome, PluginSideEffect, SessionPort};
use crate::state_util::CoalescingJobSlot;

/// Prepared arguments needed to spawn a background host annotation job on a UI executor.
pub struct PendingHostAnnotation {
    pub job_id: u64,
    pub target: AnnotationTarget,
    pub uri: MediaUri,
    pub edit: Option<StoreAnnotationEdit>,
    pub cancel: HttpCancel,
    pub host_job: HostAnnotationJob,
}

/// Returns `true` when clicking a rendered skip range is still valid for the current media generation.
pub fn can_seek_skip_range(
    rendered_generation: Generation,
    current_generation: Generation,
    has_timeline_ranges: bool,
) -> bool {
    current_generation == rendered_generation && has_timeline_ranges
}

#[derive(Default)]
pub(super) struct AnnotationJobState {
    next_job_id: u64,
    slot: CoalescingJobSlot<ActiveAnnotation>,
}

struct ActiveAnnotation {
    job_id: u64,
    cancel: HttpCancel,
    local_photo_edit: bool,
}

impl super::PluginController {
    /// Export must wait until the catalog reflects any pending annotation edit.
    pub fn host_annotation_in_flight(&self) -> bool {
        self.annotations.slot.is_active()
    }
}

impl AnnotationJobState {
    pub fn cancel_in_flight(&self) {
        if let Some(job) = self.slot.active() {
            job.cancel.cancel();
        }
    }

    pub fn media_changed(&mut self) {
        // A user edit already owns its local file URI. Navigating elsewhere
        // cannot retarget it. Reads and media-scoped work expire and detach immediately
        // so new edits on the newly opened media are never blocked by a cancelled read.
        if self.slot.active().is_some_and(|job| !job.local_photo_edit)
            && let Some(job) = self.slot.clear()
        {
            job.cancel.cancel();
        }
    }

    pub fn begin(
        &mut self,
        host: &PluginHost,
        player: &impl SessionPort,
        store: &Store,
        edit: Option<StoreAnnotationEdit>,
        locale: iris_core::locale::UiLocale,
    ) -> Result<Option<PendingHostAnnotation>, PluginBatchOutcome> {
        let Some(uri) = player
            .may_share_current_identity()
            .then(|| player.current_media_uri())
            .flatten()
            .filter(|uri| !uri.is_archive())
        else {
            return Ok(None);
        };
        if self.slot.is_active() {
            if edit.is_none() {
                self.slot.mark_rerun();
                return Ok(None);
            }
            let mut out = PluginBatchOutcome::default();
            out.push_toast(
                locale.pick(
                    "标记正在保存，请稍后重试",
                    "Annotations are saving; please try again shortly",
                ),
                false,
            );
            return Err(out);
        }
        let setup = (|| {
            let target = store.annotation_target().map_err(annotation_error_code)?;
            let host_job = host.begin_host_annotation()?;
            Ok::<_, ErrorCode>((target, host_job))
        })();
        match setup {
            Ok((target, host_job)) => {
                self.next_job_id = self.next_job_id.wrapping_add(1).max(1);
                let job_id = self.next_job_id;
                let cancel = HttpCancel::default();
                self.slot.start(ActiveAnnotation {
                    job_id,
                    cancel: cancel.clone(),
                    local_photo_edit: player.kind() == Some(Kind::Photo)
                        && matches!(uri, MediaUri::Local(_))
                        && matches!(
                            edit,
                            Some(
                                StoreAnnotationEdit::Rating { .. }
                                    | StoreAnnotationEdit::Color { .. }
                                    | StoreAnnotationEdit::Rejected { .. }
                                    | StoreAnnotationEdit::Photo(_)
                            )
                        ),
                });
                Ok(Some(PendingHostAnnotation {
                    job_id,
                    target,
                    uri,
                    edit,
                    cancel,
                    host_job,
                }))
            }
            Err(error) => {
                let mut out = PluginBatchOutcome::default();
                let prefix = locale.pick("个人标记不可用", "Annotations unavailable");
                out.push_toast(
                    format!(
                        "{prefix} · {}",
                        crate::i18n::error_code_label(locale, error)
                    ),
                    false,
                );
                Err(out)
            }
        }
    }

    pub fn finish(
        &mut self,
        store: &mut Store,
        job_id: u64,
        saving: bool,
        result: Result<AnnotationSnapshot, ErrorCode>,
        locale: iris_core::locale::UiLocale,
    ) -> (bool, PluginBatchOutcome) {
        // Ignore stale completions from detached reads cancelled on `media_changed`.
        let Some((job, mut refresh)) = self.slot.finish_if(|active| active.job_id == job_id) else {
            return (false, PluginBatchOutcome::default());
        };
        let cancelled = job.cancel.is_cancelled();
        let mut out = PluginBatchOutcome::default();
        out.domain.annotations_changed = true;
        if cancelled {
            return (refresh, out);
        }
        match result {
            Ok(snapshot) => {
                out.domain.annotations_changed =
                    store.apply_annotation_snapshot(snapshot).unwrap_or(false);
                if saving {
                    out.push_toast(locale.pick("个人标记已保存", "Annotations saved"), false);
                }
            }
            Err(ErrorCode::Cancelled) => {}
            Err(ErrorCode::StaleHandle) => {
                refresh = true;
                out.push_toast(
                    locale.pick(
                        "照片标记已在别处更改，正在刷新",
                        "Photo mark changed elsewhere. Refreshing…",
                    ),
                    false,
                );
            }
            Err(ErrorCode::IoError) => {
                // The canonical file may have become unreadable after startup.
                // Preserve the last in-memory snapshot, but block annotation
                // reads and writes until a valid disk refresh is observed.
                store.block_annotation_writes();
                let prefix = locale.pick("个人标记未更新", "Annotations not updated");
                out.push_toast(
                    format!(
                        "{prefix} · {}",
                        crate::i18n::error_code_label(locale, ErrorCode::IoError)
                    ),
                    false,
                );
            }
            Err(error) => {
                let prefix = locale.pick("个人标记未更新", "Annotations not updated");
                out.push_toast(
                    format!(
                        "{prefix} · {}",
                        crate::i18n::error_code_label(locale, error)
                    ),
                    false,
                );
            }
        }
        (refresh, out)
    }
}

impl Drop for AnnotationJobState {
    fn drop(&mut self) {
        self.cancel_in_flight();
    }
}

pub(super) enum EnhancementStep {
    Done(PluginBatchOutcome),
    Effect(ReadyEffect, PluginBatchOutcome),
    NestedReports(Vec<PollReport>, PluginBatchOutcome),
}

pub(super) fn execute_enhancement_step<P: SessionPort>(
    window: &mut WindowSession,
    player: &P,
    store: &Store,
    request: EnhancementRequest,
    locale: iris_core::locale::UiLocale,
) -> EnhancementStep {
    let (media_loaded, position_ms) = {
        let st = player.state();
        (player.is_loaded(), (st.time_pos.max(0.) * 1000.) as u64)
    };
    let mut out = PluginBatchOutcome::default();
    out.domain.playback_changed = true;
    match window.execute_enhancement(request, media_loaded, position_ms, || {
        store.annotation_target()
    }) {
        EnhancementOutcome::Queued | EnhancementOutcome::Noop => EnhancementStep::Done(out),
        EnhancementOutcome::Immediate(effect) => EnhancementStep::Effect(effect, out),
        EnhancementOutcome::Rejected {
            code,
            superseded,
            report,
        } => {
            if superseded {
                log::debug!("ignoring superseded plugin enhancement action: {code:?}");
            } else {
                log::warn!("plugin enhancement action failed: {code:?}");
                let prefix = locale.pick("插件操作未完成", "Plugin action incomplete");
                out.push_toast(
                    format!("{prefix} · {}", crate::i18n::error_code_label(locale, code)),
                    false,
                );
            }
            EnhancementStep::NestedReports(vec![report], out)
        }
    }
}

pub(super) fn apply_ready_effect_step<P: SessionPort>(
    window: &mut WindowSession,
    player: &mut P,
    store: &mut Store,
    overlay_frame: &mut Option<Arc<OverlayFrame>>,
    effect: ReadyEffect,
    now: Instant,
    locale: iris_core::locale::UiLocale,
) -> (Vec<PollReport>, PluginBatchOutcome) {
    let mut out = PluginBatchOutcome::default();
    let mut reports = Vec::new();
    match effect {
        ReadyEffect::Timeline(lease) => {
            let chapters = lease.chapters();
            let owner = lease.owner().to_owned();
            match player.set_plugin_timeline(owner, &chapters) {
                Ok(()) => {
                    window.commit_timeline(lease);
                    out.domain.timeline_changed = true;
                }
                Err(_) => {
                    log::warn!(
                        "plugin enhancement action failed: {:?}",
                        ErrorCode::BadState
                    );
                    let prefix = locale.pick("插件操作未完成", "Plugin action incomplete");
                    out.push_toast(
                        format!(
                            "{prefix} · {}",
                            crate::i18n::error_code_label(locale, ErrorCode::BadState)
                        ),
                        false,
                    );
                }
            }
        }
        ReadyEffect::Attachment(attachment) => {
            out.domain.track_changed = true;
            if let Err(error) = player.attach_plugin_track(attachment.into_external_track()) {
                let prefix = locale.pick("媒体轨道添加失败", "Failed to attach media track");
                out.push_toast(format!("{prefix} · {error}"), false);
            }
        }
        ReadyEffect::MonitorLut(ready_lut) => {
            let (owner, filter) = ready_lut.into_filter();
            out.domain.lut_changed = true;
            match player.set_monitor_lut(Some(filter)) {
                Ok(()) => window.commit_lut_owner(owner),
                Err(error) => {
                    let prefix = locale.pick("LUT 未应用", "LUT not applied");
                    out.push_toast(format!("{prefix} · {error}"), false);
                }
            }
        }
        ReadyEffect::ClearMonitorLut { owner } => match player.set_monitor_lut(None) {
            Ok(()) => {
                window.confirm_lut_cleared(&owner);
                out.domain.lut_changed = true;
            }
            Err(_) => {
                log::warn!("plugin enhancement action failed: {:?}", ErrorCode::IoError);
                let prefix = locale.pick("插件操作未完成", "Plugin action incomplete");
                out.push_toast(
                    format!(
                        "{prefix} · {}",
                        crate::i18n::error_code_label(locale, ErrorCode::IoError)
                    ),
                    false,
                );
            }
        },
        ReadyEffect::TimedTextChanged => out.domain.workbench_region_changed = true,
        ReadyEffect::TimedOverlay(_ready) => {
            out.effects.push(PluginSideEffect::ClearOverlayWake);
            out.domain.overlay_changed = true;
            let (step_reports, step_out) =
                step_overlay_frame_inner(window, player.is_loaded(), overlay_frame, now);
            reports.extend(step_reports);
            out.merge(step_out);
        }
        ReadyEffect::StreamUpdated(ready) => {
            reports.push(window.notify_stream_status(&ready.plugin_id, None));
        }
        ReadyEffect::Annotations(ready) => {
            let ready = *ready;
            if let Some(snapshot) = ready.snapshot {
                let _ = store.apply_annotation_snapshot(snapshot);
            }
            out.domain.annotations_changed = true;
            reports.push(window.send_to(&ready.plugin_id, ready.event));
        }
        ReadyEffect::Failed { code, .. } => {
            log::warn!("plugin enhancement job failed: {code:?}");
            let prefix = locale.pick("插件操作未完成", "Plugin action incomplete");
            out.push_toast(
                format!("{prefix} · {}", crate::i18n::error_code_label(locale, code)),
                false,
            );
        }
    }
    (reports, out)
}

pub(super) fn step_overlay_frame_inner(
    window: &mut WindowSession,
    media_loaded: bool,
    overlay_frame: &mut Option<Arc<OverlayFrame>>,
    now: Instant,
) -> (Vec<PollReport>, PluginBatchOutcome) {
    let mut out = PluginBatchOutcome::default();
    match window.step_overlay_frame(media_loaded, now) {
        OverlayStep::Empty => {
            if overlay_frame.take().is_some() {
                out.domain.overlay_changed = true;
            }
            (Vec::new(), out)
        }
        OverlayStep::Busy { retry_after } => {
            if let Some(delay) = retry_after {
                out.effects
                    .push(PluginSideEffect::ScheduleOverlayWake { delay });
            }
            (Vec::new(), out)
        }
        OverlayStep::Updated { frame, reports } => {
            let Some(frame) = frame else {
                if overlay_frame.take().is_some() {
                    out.domain.overlay_changed = true;
                }
                return (reports, out);
            };
            if !frame.animate
                && let Some(delay) = frame.next_change
            {
                out.effects.push(PluginSideEffect::ScheduleOverlayWake {
                    delay: delay.max(Duration::from_millis(1)),
                });
            }
            let had_visible = overlay_frame
                .as_ref()
                .is_some_and(|prev| !prev.cues.is_empty());
            let has_visible = !frame.cues.is_empty();
            *overlay_frame = Some(frame);
            if had_visible || has_visible {
                out.domain.overlay_changed = true;
            }
            (reports, out)
        }
    }
}

pub fn timeline_ranges_view(window: &WindowSession) -> Option<(&[HeatRange], &[SkipRange])> {
    window.timeline_ranges()
}
