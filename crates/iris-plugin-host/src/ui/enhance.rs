//! Bounded enhancement job execution, timed-overlay frame stepping, annotation
//! selection grants, and remote thumbnail preparation for [`super::WindowSession`].
use super::{
    Event, PollReport, WindowSession,
    effects::{
        EnhancementOutcome, EnhancementRequest, POLL_EFFECT_LIMIT, ReadyAnnotations,
        ReadyAttachment, ReadyEffect, ReadyMonitorLut, ReadyOverlayUpdate, ReadyStreamUpdate,
        TimelineLease, is_superseded_error,
    },
};
use crate::{
    enhancement::{Attachment, AttachmentSpec},
    hub::{Binding, Client},
    lut::MonitorLut,
    overlay::{CueSubmission, OverlayBank, OverlayClock},
    runtime::{BackgroundResult, WindowAccess},
    scope::EventScope,
    selection::{
        SelectionGrants, annotation_error_code, edit_to_store, error_code_to_annotation,
        page_to_api, transact_annotations,
    },
    subtitle_transfer::{SubtitleBindingContext, SubtitleSubmission},
};
use iris_api::v2::{
    Capability, ErrorCode, Generation, GuestError, HostCommand, HostEvent, Id, Reply,
    enhance::{HeatRange, SkipRange},
    source::PlaybackSnapshot,
};
use iris_base::net::http_client::HttpCancel;
use iris_core::{
    media_uri::MediaUri,
    store::{AnnotationError, AnnotationSnapshot, AnnotationTarget},
};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    sync::{Arc, Mutex, PoisonError},
};

enum WorkerPayload {
    Attachment(Arc<Attachment>),
    Lut(Arc<MonitorLut>),
    Overlay,
    Text(Box<super::timed_text::Track>),
    Stream,
    Annotations(Option<AnnotationSnapshot>, Box<Event>),
}

struct EnhancementCtx<'a> {
    request: &'a EnhancementRequest,
    access: WindowAccess,
    current_gen: Generation,
    media_loaded: bool,
    position_ms: u64,
}

impl EnhancementCtx<'_> {
    fn check_media(&self, media: Id, generation: Generation) -> Result<(), (ErrorCode, bool)> {
        let same_scope = if crate::scope::media_update(self.request.command()) {
            generation.seek <= self.current_gen.seek
                && EventScope::MediaScoped.matches(generation, self.current_gen)
        } else {
            generation == self.current_gen
        };
        if media != self.current_gen.media || !same_scope {
            return Err((ErrorCode::StaleHandle, false));
        }
        if !self.media_loaded {
            return Err((ErrorCode::BadState, false));
        }
        Ok(())
    }
}

struct TrackAttachArgs<'a> {
    media: Id,
    generation: Generation,
    id: &'a str,
    label: &'a str,
    lang: &'a Option<String>,
    subtitle: Option<iris_api::v2::enhance::SubtitleFormat>,
    resource: &'a iris_api::v2::enhance::EnhancementResource,
}

const ANNOTATION_JOB: &str = "annotations";

struct AnnotationOp {
    request_id: Id,
    selection: Id,
    edit: Option<iris_api::v2::enhance::AnnotationEdit>,
    page: (u32, u32),
}

#[derive(Clone)]
struct SubtitleDeliveryGuard {
    track_id: i64,
    track_revision: u64,
    workbench_instance_id: Option<Id>,
    grant_cancel: HttpCancel,
}

pub(super) struct QueuedReady {
    key: (String, String),
    job_id: Id,
    binding: Arc<Binding>,
    generation: Generation,
    seek_tolerant: bool,
    subtitle_guard: Option<SubtitleDeliveryGuard>,
    outcome: Result<BackgroundResult<WorkerPayload>, ErrorCode>,
}

impl QueuedReady {
    pub(super) fn owner(&self) -> &str {
        &self.key.0
    }
}

#[derive(Clone, Copy)]
pub(super) struct PendingEnhancementJob {
    pub(super) job_id: Id,
    pub(super) seek_tolerant: bool,
}

pub(super) struct ReadyQueue {
    closed: bool,
    generation: Generation,
    pub(super) pending: BTreeMap<(String, String), PendingEnhancementJob>,
    pub(super) items: VecDeque<QueuedReady>,
}

impl ReadyQueue {
    pub(super) fn shutdown(&mut self) {
        self.closed = true;
        self.pending.clear();
        self.items.clear();
    }

    pub(super) fn finish_job(&mut self, key: &(String, String), id: Id) -> bool {
        if self.pending.get(key).map(|entry| entry.job_id) != Some(id) {
            return false;
        }
        self.pending.remove(key);
        true
    }

    #[cfg(test)]
    pub(super) fn insert_pending_for_test(
        &mut self,
        key: (String, String),
        job_id: Id,
        seek_tolerant: bool,
    ) {
        self.pending.insert(
            key,
            PendingEnhancementJob {
                job_id,
                seek_tolerant,
            },
        );
    }
}

/// Ensures any abandoned/panicked/dropped enhancement job completion always
/// releases its `ReadyQueue::pending` key and never wedges future submissions.
struct PendingJobGuard {
    ready: Arc<Mutex<ReadyQueue>>,
    key: (String, String),
    job_id: Id,
    armed: bool,
}

impl PendingJobGuard {
    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for PendingJobGuard {
    fn drop(&mut self) {
        if self.armed {
            let mut guard = self.ready.lock().unwrap_or_else(PoisonError::into_inner);
            guard.finish_job(&self.key, self.job_id);
        }
    }
}

pub(super) struct EnhancementState {
    pub sequence: u64,
    pub media_announced: Option<Id>,
    pub announced: BTreeMap<String, Generation>,
    pub bindings: BTreeMap<String, Arc<Binding>>,
    pub lut_owner: Option<String>,
    pub timeline: Option<TimelineLease>,
    pub bank: Option<Arc<Mutex<OverlayBank>>>,
    pub pending_overlay_revocations: BTreeSet<String>,
    pub clock: OverlayClock,
    pub text: super::timed_text::TextTracks,
    pub disconnected_generation: Generation,
    overlay_seek_pending: bool,
    pub selections: BTreeMap<String, SelectionGrants>,
    pub pending_annotation_grants: BTreeMap<String, (Id, Vec<MediaUri>)>,
    pub ready: Arc<Mutex<ReadyQueue>>,
}

impl EnhancementState {
    pub(super) fn new(generation: Generation) -> Self {
        Self {
            sequence: 0,
            media_announced: None,
            announced: BTreeMap::new(),
            bindings: BTreeMap::new(),
            lut_owner: None,
            timeline: None,
            bank: None,
            pending_overlay_revocations: BTreeSet::new(),
            clock: OverlayClock::default(),
            text: Default::default(),
            disconnected_generation: generation,
            overlay_seek_pending: false,
            selections: BTreeMap::new(),
            pending_annotation_grants: BTreeMap::new(),
            ready: Arc::new(Mutex::new(ReadyQueue {
                closed: false,
                generation,
                pending: BTreeMap::new(),
                items: VecDeque::new(),
            })),
        }
    }

    pub(super) fn cancel_lut(&mut self, owner: &str) -> bool {
        // A clear also supersedes preparation of a first LUT, or a replacement
        // while another plugin still owns the currently applied filter.
        self.ready
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pending
            .remove(&(owner.into(), "lut".into()));
        self.lut_owner.as_deref() == Some(owner)
    }

    pub(super) fn remove_pending_for_owner(&mut self, owner: &str) {
        let mut ready = self.ready.lock().unwrap_or_else(PoisonError::into_inner);
        ready.pending.retain(|(id, _), _| id != owner);
        ready.items.retain(|item| item.owner() != owner);
    }

    pub(super) fn reset_overlays(&mut self) {
        self.bank = None;
        self.pending_overlay_revocations.clear();
        self.announced.clear();
    }

    pub(super) fn on_seek(&mut self, next_generation: Generation) {
        self.disconnected_generation = next_generation;
        self.overlay_seek_pending = true;
        self.clock.seek();
        self.reset_overlays();
        let mut ready = self.ready.lock().unwrap_or_else(PoisonError::into_inner);
        ready.generation = next_generation;
        ready.pending.retain(|_, job| job.seek_tolerant);
        ready.items.retain(|item| item.seek_tolerant);
    }

    pub(super) fn consume_pending_overlay_seek(&mut self) -> bool {
        std::mem::take(&mut self.overlay_seek_pending)
    }

    fn clear_annotation_selections(&mut self) {
        self.selections.clear();
        self.pending_annotation_grants.clear();
    }

    pub(super) fn reset_for_media(&mut self, next_generation: Generation) {
        self.clear_annotation_selections();
        self.media_announced = None;
        self.disconnected_generation = next_generation;
        self.overlay_seek_pending = false;
        self.clock = OverlayClock::default();
        self.text = Default::default();
        self.reset_overlays();
        self.lut_owner = None;
        self.timeline = None;
        let mut ready = self.ready.lock().unwrap_or_else(PoisonError::into_inner);
        ready.generation = next_generation;
        ready.pending.clear();
        ready.items.clear();
    }
}

impl WindowSession {
    pub(super) fn drain_ready_effects(&mut self, current: Generation) -> Vec<ReadyEffect> {
        let mut out = Vec::new();
        let ready_arc = self.enhance.ready.clone();
        let mut items = Vec::new();
        let has_more = {
            let mut ready = ready_arc.lock().unwrap_or_else(PoisonError::into_inner);
            ready.generation = current;
            while items.len() < POLL_EFFECT_LIMIT
                && let Some(item) = ready.items.pop_front()
            {
                if ready.finish_job(&item.key, item.job_id) {
                    items.push(item);
                }
            }
            !ready.items.is_empty() && !ready.closed
        };
        for item in items {
            if let Some(effect) = self.resolve_ready_effect(item, current) {
                out.push(effect);
            }
        }
        if has_more {
            self.client.notify_wake();
        }
        out
    }

    fn resolve_ready_effect(
        &mut self,
        item: QueuedReady,
        current: Generation,
    ) -> Option<ReadyEffect> {
        let scope = if item.seek_tolerant {
            EventScope::MediaScoped
        } else {
            EventScope::Exact
        };
        if !item.binding.is_live() || !scope.matches(item.generation, current) {
            return None;
        }
        if let Some(guard) = &item.subtitle_guard
            && !self.is_subtitle_guard_valid(guard)
        {
            return None;
        }
        let plugin_id = item.binding.installed.plugin_id.clone();
        let owner = item.key.0;
        match item.outcome {
            Ok(bg) => self.materialize_worker_payload(plugin_id, owner, current, bg),
            Err(code) if is_superseded_error(code) => {
                log::debug!("ignoring superseded plugin enhancement job: {code:?}");
                None
            }
            Err(code) => Some(ReadyEffect::Failed { plugin_id, code }),
        }
    }

    fn is_subtitle_guard_valid(&self, guard: &SubtitleDeliveryGuard) -> bool {
        let rev_ok = self
            .subtitle_track_revisions
            .get(&guard.track_id)
            .copied()
            .unwrap_or(0)
            == guard.track_revision;
        let wb_ok = guard
            .workbench_instance_id
            .is_none_or(|wb| self.alive_workbenches.contains(&wb));
        !guard.grant_cancel.is_cancelled() && rev_ok && wb_ok
    }

    fn materialize_worker_payload(
        &mut self,
        plugin_id: String,
        owner: String,
        current: Generation,
        bg: BackgroundResult<WorkerPayload>,
    ) -> Option<ReadyEffect> {
        let (payload, lease) = bg.into_parts();
        match payload {
            WorkerPayload::Attachment(track) => Some(ReadyEffect::Attachment(ReadyAttachment {
                track,
                _worker_lease: lease,
            })),
            WorkerPayload::Lut(lut) => Some(ReadyEffect::MonitorLut(ReadyMonitorLut {
                owner,
                lut,
                _worker_lease: lease,
            })),
            WorkerPayload::Text(track) => match self.enhance.text.install(*track) {
                Ok(()) => Some(ReadyEffect::TimedTextChanged),
                Err(code) => Some(ReadyEffect::Failed { plugin_id, code }),
            },
            WorkerPayload::Overlay => Some(ReadyEffect::TimedOverlay(ReadyOverlayUpdate {
                _worker_lease: lease,
            })),
            WorkerPayload::Stream => {
                let active_matches = self.live_active_stream().is_some_and(|active| {
                    active.plugin_id == plugin_id
                        && EventScope::MediaScoped.matches(active.admitted_generation, current)
                });
                active_matches.then_some(ReadyEffect::StreamUpdated(ReadyStreamUpdate {
                    plugin_id,
                    _worker_lease: lease,
                }))
            }
            WorkerPayload::Annotations(snapshot, event) => {
                Some(ReadyEffect::Annotations(Box::new(ReadyAnnotations {
                    plugin_id,
                    snapshot,
                    event: *event,
                    _worker_lease: lease,
                })))
            }
        }
    }

    pub fn commit_timeline(&mut self, lease: TimelineLease) {
        self.enhance.timeline = Some(lease);
        self.sync_retained_dependencies();
    }

    pub fn timeline_ranges(&self) -> Option<(&[HeatRange], &[SkipRange])> {
        let lease = self.enhance.timeline.as_ref()?;
        if !self.enhance.bindings.get(lease.owner())?.is_live() {
            return None;
        }
        lease.ranges()
    }

    pub fn commit_lut_owner(&mut self, owner: String) {
        self.enhance.lut_owner = Some(owner);
        self.sync_retained_dependencies();
    }

    pub fn confirm_lut_cleared(&mut self, owner: &str) {
        if self.enhance.lut_owner.as_deref() == Some(owner) {
            self.enhance.lut_owner = None;
            self.sync_retained_dependencies();
        }
    }

    pub fn announce_media_opened(&mut self, snapshot: PlaybackSnapshot) -> Option<PollReport> {
        let media = self.generation().media;
        if self.enhance.media_announced == Some(media) {
            return None;
        }
        self.enhance.media_announced = Some(media);
        Some(self.broadcast(&HostEvent::MediaOpened {
            generation: self.generation(),
            snapshot,
        }))
    }

    /// Privacy can change without a new media generation. Dropping the grants
    /// cancels live permits. Retiring job IDs also prevents finish_job from
    /// delivering pages already read by a worker before cancellation.
    pub fn revoke_annotation_grants(&mut self) {
        self.enhance.clear_annotation_selections();
        self.enhance
            .ready
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pending
            .retain(|(_, key), _| key != ANNOTATION_JOB);
        self.sync_retained_dependencies();
    }

    /// Grants a bounded annotation selection over `uris` to `plugin` and sends `SelectionGranted`.
    /// When `plugin` is `Dormant` or `Loading` and authorized for `Capability::Annotations`,
    /// queues the media-scoped grant and wakes the plugin on demand so `SelectionGranted`
    /// is delivered as soon as the plugin attaches.
    pub fn grant_annotations(&mut self, plugin: &str, uris: Vec<MediaUri>) -> Option<PollReport> {
        let Ok(access) = self.client.access(plugin) else {
            let eligible = self.catalog.plugins.iter().any(|p| {
                p.id == plugin
                    && self.is_info_available(p)
                    && p.has_capability(Capability::Annotations)
            });
            if !eligible || uris.is_empty() || u32::try_from(uris.len()).is_err() {
                return None;
            }
            let current_media = self.generation().media;
            self.enhance
                .pending_annotation_grants
                .insert(plugin.to_owned(), (current_media, uris));
            let wake_res = self.client.activate_plugin(plugin, false);
            if wake_res.is_err() {
                self.enhance.pending_annotation_grants.remove(plugin);
            }
            self.sync_retained_dependencies();
            return Some(Self::sent(Some(plugin), wake_res));
        };
        if !access.capabilities.contains(&Capability::Annotations) {
            return None;
        }
        self.enhance.pending_annotation_grants.remove(plugin);
        if let Some(binding) = self
            .client
            .catalog()
            .plugins
            .iter()
            .find(|p| p.id == plugin)
            .and_then(|p| p.binding.clone())
        {
            self.enhance.bindings.insert(access.owner.clone(), binding);
        }
        let grants = self
            .enhance
            .selections
            .entry(access.owner.clone())
            .or_insert_with(|| {
                SelectionGrants::new(
                    access.owner.clone(),
                    &access.capabilities,
                    access.resources.ledger.clone(),
                )
            });
        grants.revoke();
        let count = u32::try_from(uris.len()).ok()?;
        let selection = grants
            .approve(access.instance, access.generation.media, uris)
            .ok()?;
        self.sync_retained_dependencies();
        Some(self.send_to(
            plugin,
            HostEvent::SelectionGranted {
                selection,
                media: access.generation.media,
                count,
            },
        ))
    }

    pub(super) fn flush_pending_annotation_grants(
        &mut self,
        current_media: Id,
        report: &mut PollReport,
    ) {
        if self.enhance.pending_annotation_grants.is_empty() {
            return;
        }
        let mut stale = Vec::new();
        let mut ready_to_grant = Vec::new();
        for (plugin_id, (media_gen, _)) in &self.enhance.pending_annotation_grants {
            let eligible = self.catalog.plugins.iter().any(|p| {
                p.id == *plugin_id
                    && self.is_info_available(p)
                    && p.has_capability(Capability::Annotations)
            });
            if *media_gen != current_media || !eligible {
                stale.push(plugin_id.clone());
            } else if self.is_ready(plugin_id) && self.client.access(plugin_id).is_ok() {
                ready_to_grant.push(plugin_id.clone());
            }
        }
        for plugin_id in stale {
            self.enhance.pending_annotation_grants.remove(&plugin_id);
        }
        for plugin_id in ready_to_grant {
            if let Some((_, uris)) = self.enhance.pending_annotation_grants.remove(&plugin_id)
                && let Some(sub_report) = self.grant_annotations(&plugin_id, uris)
            {
                report.notices.extend(sub_report.notices);
            }
        }
    }

    /// Validates and executes/schedules an [`EnhancementRequest`], preserving all
    /// `Ledger` quotas, cancel-token links, and stale-generation rejections.
    pub fn execute_enhancement(
        &mut self,
        request: EnhancementRequest,
        media_loaded: bool,
        position_ms: u64,
        annotation_target: impl FnOnce() -> Result<AnnotationTarget, AnnotationError>,
    ) -> EnhancementOutcome {
        let outcome = match self.try_execute_enhancement(
            &request,
            media_loaded,
            position_ms,
            annotation_target,
        ) {
            Ok(Some(immediate)) => EnhancementOutcome::Immediate(immediate),
            Ok(None) => EnhancementOutcome::Queued,
            Err((_, true)) => EnhancementOutcome::Noop,
            Err((code, false)) => {
                let report = self.annotation_error_reply(&request, code);
                EnhancementOutcome::Rejected {
                    code,
                    superseded: is_superseded_error(code),
                    report,
                }
            }
        };
        self.sync_retained_dependencies();
        outcome
    }

    fn annotation_error_reply(&self, request: &EnhancementRequest, code: ErrorCode) -> PollReport {
        let (HostCommand::ReadAnnotation {
            request_id,
            selection,
            ..
        }
        | HostCommand::EditAnnotation {
            request_id,
            selection,
            ..
        }) = request.command()
        else {
            return PollReport::default();
        };
        self.send_to(
            &request.binding.installed.plugin_id,
            HostEvent::AnnotationResult {
                request_id: *request_id,
                selection: *selection,
                result: Reply::Error {
                    error: GuestError {
                        code: code as i32,
                        message: crate::diagnostics::error_code_display(code).to_owned(),
                    },
                },
            },
        )
    }

    fn try_execute_enhancement(
        &mut self,
        request: &EnhancementRequest,
        media_loaded: bool,
        position_ms: u64,
        annotation_target: impl FnOnce() -> Result<AnnotationTarget, AnnotationError>,
    ) -> Result<Option<ReadyEffect>, (ErrorCode, bool)> {
        let current_gen = self.generation();
        if !request.binding.is_live() || request.update.is_cancelled() {
            return Err((ErrorCode::Cancelled, false));
        }
        let scope = if crate::scope::media_update(request.command()) {
            EventScope::MediaScoped
        } else {
            EventScope::Exact
        };
        if !scope.matches(request.update.generation, current_gen) {
            return Err((ErrorCode::StaleHandle, false));
        }
        let access = self
            .client
            .access(&request.binding.installed.plugin_id)
            .map_err(|e| (e, false))?;
        self.enhance
            .bindings
            .insert(access.owner.clone(), request.binding.clone());
        let ctx = EnhancementCtx {
            request,
            access,
            current_gen,
            media_loaded,
            position_ms,
        };

        match request.command() {
            HostCommand::SetTimedText {
                media,
                generation,
                track,
                revision,
                segments,
            } => {
                ctx.check_media(*media, *generation)?;
                if !ctx.access.capabilities.contains(&Capability::MediaEnhance)
                    && !(ctx.access.capabilities.contains(&Capability::MediaSource)
                        && self.has_active_stream_for(Some(&request.binding.installed.plugin_id)))
                {
                    return Err((ErrorCode::Denied, false));
                }
                let blob = request
                    .update
                    .blobs
                    .get(segments)
                    .ok_or((ErrorCode::StaleHandle, false))?
                    .data
                    .clone();
                let name = track.clone();
                let revision = *revision;
                let key = self
                    .enhance
                    .sequence
                    .checked_add(1)
                    .ok_or((ErrorCode::QuotaExceeded, false))?;
                self.submit_enhancement_job_scoped(
                    request,
                    ctx.access,
                    format!("timed-text:{name}:{}", revision.0),
                    true,
                    None,
                    move |access| {
                        let lease = access.resources.ledger.reserve(&access.owner, &[])?;
                        let track = super::timed_text::Track::parse(
                            access.owner,
                            name,
                            revision,
                            key,
                            &blob.bytes,
                            lease,
                        )?;
                        Ok(WorkerPayload::Text(Box::new(track)))
                    },
                )
                .map_err(|code| (code, false))?;
                Ok(None)
            }
            &HostCommand::SetTimelineMeta {
                media, generation, ..
            } => {
                ctx.check_media(media, generation)?;
                Ok(Some(ReadyEffect::Timeline(TimelineLease {
                    binding: request.binding.clone(),
                    update: request.update.clone(),
                    index: request.index,
                })))
            }
            &HostCommand::SetMonitorLut {
                media,
                generation,
                artifact,
            } => self.exec_monitor_lut(ctx, media, generation, artifact),
            HostCommand::AttachSubtitle {
                media,
                generation,
                id,
                label,
                lang,
                format,
                resource,
            } => self.exec_attach_track(
                ctx,
                TrackAttachArgs {
                    media: *media,
                    generation: *generation,
                    id,
                    label,
                    lang,
                    subtitle: Some(*format),
                    resource,
                },
            ),
            HostCommand::AttachAudioTrack {
                media,
                generation,
                id,
                label,
                lang,
                resource,
            } => self.exec_attach_track(
                ctx,
                TrackAttachArgs {
                    media: *media,
                    generation: *generation,
                    id,
                    label,
                    lang,
                    subtitle: None,
                    resource,
                },
            ),
            HostCommand::SetTimedOverlay {
                media,
                generation,
                track,
                window_revision,
                cues,
            } => self.exec_timed_overlay(
                ctx,
                *media,
                *generation,
                track,
                Some((*window_revision, *cues, false)),
            ),
            HostCommand::AppendTimedCues {
                media,
                generation,
                track,
                window_revision,
                cues,
            } => self.exec_timed_overlay(
                ctx,
                *media,
                *generation,
                track,
                Some((*window_revision, *cues, true)),
            ),
            HostCommand::ClearTimedOverlay {
                media,
                generation,
                track,
            } => self.exec_timed_overlay(ctx, *media, *generation, track, None),
            HostCommand::UpdateManifest { .. } | HostCommand::UpdateStreamContext { .. } => {
                self.exec_stream_update(ctx)
            }
            HostCommand::EditAnnotation {
                request_id,
                selection,
                edit,
            } => self
                .submit_plugin_annotation(
                    request,
                    ctx.access,
                    AnnotationOp {
                        request_id: *request_id,
                        selection: *selection,
                        edit: Some(edit.clone()),
                        page: (0, 0),
                    },
                    annotation_target,
                )
                .map(|()| None)
                .map_err(|e| (e, false)),
            &HostCommand::ReadAnnotation {
                request_id,
                selection,
                index,
                marker_offset,
            } => self
                .submit_plugin_annotation(
                    request,
                    ctx.access,
                    AnnotationOp {
                        request_id,
                        selection,
                        edit: None,
                        page: (index, marker_offset),
                    },
                    annotation_target,
                )
                .map(|()| None)
                .map_err(|e| (e, false)),
            HostCommand::SubmitTranslatedSubtitle { .. } => self.exec_translated_subtitle(ctx),
            _ => Err((ErrorCode::BadState, false)),
        }
    }

    fn exec_monitor_lut(
        &mut self,
        ctx: EnhancementCtx<'_>,
        media: Id,
        generation: Generation,
        artifact: Option<Id>,
    ) -> Result<Option<ReadyEffect>, (ErrorCode, bool)> {
        ctx.check_media(media, generation)?;
        let owner = ctx.access.owner.clone();
        if let Some(id) = artifact {
            self.submit_enhancement_job(ctx.request, ctx.access, "lut".into(), move |access| {
                access.check(generation, Capability::MediaEnhance)?;
                let artifact = access
                    .files
                    .approved_artifact(&access.owner, id, generation)?;
                let lut = MonitorLut::prepare(artifact, &access.resources.ledger, &access.cancel)?;
                Ok(WorkerPayload::Lut(lut))
            })
            .map(|()| None)
            .map_err(|e| (e, false))
        } else if self.enhance.cancel_lut(&owner) {
            Ok(Some(ReadyEffect::ClearMonitorLut { owner }))
        } else {
            Err((ErrorCode::Cancelled, true))
        }
    }

    fn exec_attach_track(
        &mut self,
        ctx: EnhancementCtx<'_>,
        args: TrackAttachArgs<'_>,
    ) -> Result<Option<ReadyEffect>, (ErrorCode, bool)> {
        ctx.check_media(args.media, args.generation)?;
        let inline_blob = match (args.subtitle, args.resource) {
            (Some(_), iris_api::v2::enhance::EnhancementResource::Blob { blob }) => Some(
                ctx.request
                    .update
                    .blobs
                    .get(blob)
                    .ok_or((ErrorCode::StaleHandle, false))?
                    .data
                    .clone(),
            ),
            (None, iris_api::v2::enhance::EnhancementResource::Blob { .. }) => {
                return Err((ErrorCode::Unsupported, false));
            }
            _ => None,
        };
        let (id, label, lang, resource) = (
            args.id.to_owned(),
            args.label.to_owned(),
            args.lang.clone(),
            args.resource.clone(),
        );
        let generation = args.generation;
        let subtitle = args.subtitle;
        self.submit_enhancement_job(
            ctx.request,
            ctx.access,
            format!("track:{id}"),
            move |access| {
                let track = access.prepare_attachment_for(
                    generation,
                    AttachmentSpec {
                        id,
                        label,
                        lang,
                        subtitle,
                        resource,
                        inline_blob,
                    },
                )?;
                Ok(WorkerPayload::Attachment(track))
            },
        )
        .map(|()| None)
        .map_err(|e| (e, false))
    }

    fn exec_timed_overlay(
        &mut self,
        ctx: EnhancementCtx<'_>,
        media: Id,
        generation: Generation,
        track: &str,
        update: Option<(Id, Id, bool)>,
    ) -> Result<Option<ReadyEffect>, (ErrorCode, bool)> {
        if media != ctx.current_gen.media || generation != self.overlay_generation() {
            return Err((ErrorCode::StaleHandle, false));
        }
        let bank = self.ensure_overlay_bank(&ctx.access, ctx.position_ms);
        let track = track.to_owned();
        let revoke_first = self
            .enhance
            .pending_overlay_revocations
            .remove(&ctx.access.owner);
        let cue_payload = match update {
            Some((window_revision, cues, append)) => {
                let blob = ctx
                    .request
                    .update
                    .blobs
                    .get(&cues)
                    .ok_or((ErrorCode::StaleHandle, false))?
                    .data
                    .clone();
                Some((window_revision, blob, append))
            }
            None => None,
        };
        self.submit_enhancement_job(
            ctx.request,
            ctx.access,
            format!("overlay:{track}"),
            move |access| {
                let mut guard = bank.lock().unwrap_or_else(PoisonError::into_inner);
                if revoke_first {
                    guard.revoke(&access.owner);
                }
                if let Some((revision, blob, append)) = cue_payload {
                    guard.submit(CueSubmission {
                        owner: &access.owner,
                        media,
                        generation,
                        name: &track,
                        revision,
                        blob: &blob,
                        append,
                    })?;
                } else {
                    guard.clear(&access.owner, media, generation, &track)?;
                }
                Ok(WorkerPayload::Overlay)
            },
        )
        .map(|()| None)
        .map_err(|e| (e, false))
    }

    fn exec_stream_update(
        &mut self,
        ctx: EnhancementCtx<'_>,
    ) -> Result<Option<ReadyEffect>, (ErrorCode, bool)> {
        let owner = ctx.access.owner.clone();
        match ctx.request.command() {
            &HostCommand::UpdateManifest {
                session,
                expected_revision,
                format,
                document,
            } => {
                let current = self
                    .live_active_stream()
                    .filter(|s| {
                        s.session.id == session
                            && s.owner == owner
                            && s.session.allows_guest_manifest_updates()
                    })
                    .map(|s| s.session)
                    .ok_or((ErrorCode::Denied, false))?;
                let blob = ctx
                    .request
                    .update
                    .blobs
                    .get(&document)
                    .ok_or((ErrorCode::StaleHandle, false))?
                    .data
                    .clone();
                self.submit_enhancement_job_scoped(
                    ctx.request,
                    ctx.access,
                    "stream-manifest".into(),
                    true,
                    None,
                    move |_| {
                        current.commit(current.prepare_manifest(
                            expected_revision,
                            format,
                            &blob.bytes,
                        )?)?;
                        Ok(WorkerPayload::Stream)
                    },
                )
                .map(|()| None)
                .map_err(|e| (e, false))
            }
            HostCommand::UpdateStreamContext {
                session,
                expected_version,
                context,
            } => {
                let (session, expected_version) = (*session, *expected_version);
                let current = self
                    .live_active_stream()
                    .filter(|s| s.session.id == session && s.owner == owner)
                    .map(|s| s.session)
                    .ok_or((ErrorCode::Denied, false))?;
                let blob = ctx
                    .request
                    .update
                    .blobs
                    .get(&context.blob)
                    .ok_or((ErrorCode::StaleHandle, false))?
                    .data
                    .clone();
                let context = context.clone();
                self.submit_enhancement_job_scoped(
                    ctx.request,
                    ctx.access,
                    "stream-context".into(),
                    true,
                    None,
                    move |_| {
                        current.refresh_context(expected_version, &context, blob)?;
                        Ok(WorkerPayload::Stream)
                    },
                )
                .map(|()| None)
                .map_err(|e| (e, false))
            }
            _ => Err((ErrorCode::BadState, false)),
        }
    }

    fn exec_translated_subtitle(
        &mut self,
        ctx: EnhancementCtx<'_>,
    ) -> Result<Option<ReadyEffect>, (ErrorCode, bool)> {
        let HostCommand::SubmitTranslatedSubtitle {
            request_id,
            media,
            generation,
            label,
            lang,
            format,
            subtitle_blob,
        } = ctx.request.command()
        else {
            return Err((ErrorCode::BadState, false));
        };
        if !ctx.media_loaded {
            return Err((ErrorCode::BadState, false));
        }
        let blob = ctx
            .request
            .update
            .blobs
            .get(subtitle_blob)
            .ok_or((ErrorCode::StaleHandle, false))?
            .data
            .clone();
        let registry = self
            .client
            .subtitle_transfers()
            .ok_or((ErrorCode::Cancelled, false))?;
        let diagnostics = self.client.diagnostics_store();
        let grant_meta = registry.get_grant(*request_id);
        let binding_ctx = SubtitleBindingContext::for_window_grant(
            grant_meta.as_ref(),
            self.subtitle_session_id,
            ctx.current_gen.media,
            ctx.current_gen.media,
            self.active_subtitle_track_id,
            &self.subtitle_track_revisions,
            &self.alive_workbenches,
            ctx.request.binding.installed.installation_id.clone(),
            ctx.request.binding.installed.digest,
        );
        let (grant, grant_cancel, prev_state) = registry
            .verify_and_consume_submission_with_cancel(
                SubtitleSubmission {
                    plugin_id: &ctx.request.binding.installed.plugin_id,
                    request_id: *request_id,
                    media: *media,
                    generation: *generation,
                    format: *format,
                    subtitle_bytes: &blob.bytes,
                },
                &binding_ctx,
                diagnostics.as_ref(),
            )
            .map_err(|code| (code, false))?;
        let delivery_guard = SubtitleDeliveryGuard {
            track_id: grant.track_id,
            track_revision: grant.track_revision,
            workbench_instance_id: grant.workbench_instance_id,
            grant_cancel: grant_cancel.clone(),
        };
        let (gen_val, fmt_val, blob_id, req_id) =
            (*generation, *format, *subtitle_blob, *request_id);
        let (label_owned, lang_owned) = (label.clone(), lang.clone());
        let submit_res = self.submit_enhancement_job_scoped(
            ctx.request,
            ctx.access,
            format!("translated-sub:{}", req_id.0),
            true,
            Some(delivery_guard),
            move |access| {
                let track = access.prepare_translated_subtitle_for(
                    gen_val,
                    &grant_cancel,
                    AttachmentSpec {
                        id: format!("translated-{}", req_id.0),
                        label: label_owned,
                        lang: Some(lang_owned),
                        subtitle: Some(fmt_val),
                        resource: iris_api::v2::enhance::EnhancementResource::Blob {
                            blob: blob_id,
                        },
                        inline_blob: Some(blob),
                    },
                )?;
                Ok(WorkerPayload::Attachment(track))
            },
        );
        if let Err(err) = submit_res {
            registry.release_unstarted_submission(req_id, prev_state);
            return Err((err, false));
        }
        Ok(None)
    }

    fn submit_plugin_annotation(
        &mut self,
        request: &EnhancementRequest,
        access: WindowAccess,
        op: AnnotationOp,
        annotation_target: impl FnOnce() -> Result<AnnotationTarget, AnnotationError>,
    ) -> Result<(), ErrorCode> {
        let AnnotationOp {
            request_id,
            selection,
            edit,
            page,
        } = op;
        access.check(request.update.generation, Capability::Annotations)?;
        let permit = self
            .enhance
            .selections
            .get(&access.owner)
            .ok_or(ErrorCode::StaleHandle)?
            .permit(
                &access.owner,
                access.instance,
                access.generation.media,
                selection,
            )?;
        let target = annotation_target().map_err(annotation_error_code)?;
        let store_edit = edit.as_ref().map(edit_to_store);
        let binding = request.binding.clone();
        self.submit_enhancement_job(request, access, ANNOTATION_JOB.into(), move |access| {
            let result: Result<_, ErrorCode> = (|| {
                let uris = permit.uris()?;
                let snapshot = transact_annotations(
                    &target,
                    store_edit.as_ref().map(|e| (uris, e)),
                    &access.owner,
                    &access.resources.ledger,
                    || {
                        permit.check().map_err(error_code_to_annotation)?;
                        if !binding.is_live() || access.cancel.is_cancelled() {
                            Err(AnnotationError::Cancelled)
                        } else {
                            Ok(())
                        }
                    },
                )?;
                let values = if store_edit.is_some() {
                    Vec::new()
                } else {
                    vec![page_to_api(
                        snapshot
                            .page(uris, page.0, page.1)
                            .map_err(annotation_error_code)?,
                    )]
                };
                Ok((snapshot, values))
            })();
            let (snapshot, reply) = match result {
                Ok((snapshot, values)) => (Some(snapshot), Reply::Ok { ok: values }),
                Err(error) => (
                    None,
                    Reply::Error {
                        error: GuestError {
                            code: error as i32,
                            message: crate::diagnostics::error_code_display(error).to_owned(),
                        },
                    },
                ),
            };
            Ok(WorkerPayload::Annotations(
                snapshot,
                Box::new(HostEvent::AnnotationResult {
                    request_id,
                    selection,
                    result: reply,
                }),
            ))
        })
    }

    fn submit_enhancement_job(
        &mut self,
        request: &EnhancementRequest,
        access: WindowAccess,
        key: String,
        work: impl FnOnce(WindowAccess) -> Result<WorkerPayload, ErrorCode> + Send + 'static,
    ) -> Result<(), ErrorCode> {
        self.submit_enhancement_job_scoped(request, access, key, false, None, work)
    }

    fn submit_enhancement_job_scoped(
        &mut self,
        request: &EnhancementRequest,
        access: WindowAccess,
        key: String,
        seek_tolerant: bool,
        subtitle_guard: Option<SubtitleDeliveryGuard>,
        work: impl FnOnce(WindowAccess) -> Result<WorkerPayload, ErrorCode> + Send + 'static,
    ) -> Result<(), ErrorCode> {
        let key = (access.owner.clone(), key);
        let serial = self
            .enhance
            .sequence
            .checked_add(1)
            .ok_or(ErrorCode::QuotaExceeded)?;
        let job_id = Id(serial);
        let previous = {
            let mut guard = self
                .enhance
                .ready
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if guard.pending.len() >= 32 && !guard.pending.contains_key(&key) {
                return Err(ErrorCode::Backpressure);
            }
            if (key.1.starts_with("overlay:")
                || key.1.starts_with("stream-")
                || key.1 == ANNOTATION_JOB)
                && guard.pending.contains_key(&key)
            {
                return Err(ErrorCode::Backpressure);
            }
            guard.pending.insert(
                key.clone(),
                PendingEnhancementJob {
                    job_id,
                    seek_tolerant,
                },
            )
        };
        self.enhance.sequence = serial;
        let binding = request.binding.clone();
        let generation = request.update.generation;
        let ready = self.enhance.ready.clone();
        let client_wake = ClientWake::from_client(&self.client);
        let job_key = key.clone();
        let mut pending_guard = PendingJobGuard {
            ready: ready.clone(),
            key: job_key.clone(),
            job_id,
            armed: true,
        };
        let submit_res = access.background_with(work, move |outcome| {
            let should_wake = {
                let mut guard = ready.lock().unwrap_or_else(PoisonError::into_inner);
                let scope = if seek_tolerant {
                    EventScope::MediaScoped
                } else {
                    EventScope::Exact
                };
                let gen_ok = scope.matches(generation, guard.generation);
                let grant_cancelled = subtitle_guard
                    .as_ref()
                    .is_some_and(|g| g.grant_cancel.is_cancelled());
                if guard.closed || !gen_ok || !binding.is_live() || grant_cancelled {
                    guard.finish_job(&job_key, job_id);
                    pending_guard.disarm();
                    false
                } else {
                    pending_guard.disarm();
                    guard.items.push_back(QueuedReady {
                        key: job_key,
                        job_id,
                        binding,
                        generation,
                        seek_tolerant,
                        subtitle_guard,
                        outcome,
                    });
                    true
                }
            };
            if should_wake {
                client_wake.notify();
            }
        });
        if let Err(err) = submit_res {
            let mut guard = self
                .enhance
                .ready
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if let Some(prev) = previous {
                guard.pending.insert(key, prev);
            } else {
                guard.finish_job(&key, job_id);
            }
            return Err(err);
        }
        Ok(())
    }
}

struct ClientWake(Option<Arc<dyn Fn() + Send + Sync>>);

impl ClientWake {
    fn from_client(client: &Client) -> Self {
        Self(client.waker())
    }

    fn notify(&self) {
        if let Some(wake) = &self.0 {
            wake();
        }
    }
}
