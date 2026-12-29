//! Consent/modal submission, host annotations, command/widget/timer dispatch,
//! and plugin lifecycle management (`enable`, `uninstall`, `reload`, `manage_source`,
//! exit commands, and theme reset) on [`super::PluginController`].

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use iris_api::v2::{Capability, ErrorCode, Generation, HostEvent, Id, SourceErrorKind};
use iris_api::{PluginModal, SourceManageAction};
use iris_core::library::Kind;
use iris_core::media_uri::MediaUri;
use iris_core::settings::Settings;
use iris_core::store::{AnnotationEdit as StoreAnnotationEdit, AnnotationSnapshot, Store};
use iris_plugin_host::{
    BeginSubtitleTranslationParams, PluginInfo, PluginStatus, PollReport, SourceError,
    SubtitleTransferGrant,
};

use super::PluginController;
use super::commands::ResolveEntryParams;
use super::consent::HostConsentState;
use super::enhance::PendingHostAnnotation;
use super::ports::{PluginBatchOutcome, PluginContext, PluginSideEffect, SessionPort};
use super::sources::ActiveSource;

/// Parameters for [`PluginController::invoke_source_entry_action`].
#[derive(Clone, Debug)]
pub struct SourceEntryActionParams<'a> {
    pub plugin_id: &'a str,
    pub source_id: &'a str,
    pub folder_id: Option<String>,
    pub entry_id: &'a str,
    pub action_id: &'a str,
}

/// Maximum time a [`ScopedPendingIntent`] waits for a `Dormant`/`Loading` plugin to become `Ready`.
pub const PENDING_INTENT_TTL: Duration = Duration::from_secs(30);

/// Maximum number of queued [`ScopedPendingIntent`] entries retained per window.
pub const MAX_PENDING_INTENTS: usize = 32;

/// Typed payload carried by a [`ScopedPendingIntent`] while waiting for on-demand plugin activation.
#[derive(Debug)]
pub enum PendingIntentKind {
    Command {
        command_id: String,
    },
    CatalogVisit {
        visit_id: u64,
        generation: u64,
    },
    BrowseSource {
        source_id: String,
        folder_id: Option<String>,
        page: Option<String>,
        query: Option<String>,
    },
    ResolveUrl {
        url: String,
    },
    ResolveEntry {
        intent: Box<super::ResolveIntent>,
        source_id: String,
        folder_id: Option<String>,
        entry_id: String,
        title: Option<String>,
        variant: Option<String>,
    },
    SubtitleTranslate {
        params: BeginSubtitleTranslationParams,
    },
}

/// Scoped, generation- and digest-pinned user intent captured when clicking a static
/// entry of a `Dormant` or `Loading` plugin.
///
/// Revalidated against `(installation_id, content_digest, generation, capability, TTL)`
/// before at-most-once delivery on `Ready`; silently dropped on cancel, media change,
/// digest change, disable/uninstall, or capability revocation.
#[derive(Debug)]
pub struct ScopedPendingIntent {
    pub plugin_id: String,
    pub installation_id: String,
    pub content_digest: [u8; 32],
    pub generation: Generation,
    pub kind: PendingIntentKind,
    pub created_at: Instant,
}

impl ScopedPendingIntent {
    fn matches_media(&self, media: Id) -> bool {
        self.generation.media == media
            || matches!(
                self.kind,
                PendingIntentKind::BrowseSource { .. } | PendingIntentKind::CatalogVisit { .. }
            )
    }
}

enum PendingDropReason {
    Expired,
    StaleGeneration,
    PluginUnavailable(Option<ErrorCode>),
    Incompatible(String),
    Invalidated,
}

fn plugin_security_identity(info: &PluginInfo) -> Option<(&str, [u8; 32])> {
    let installed = info
        .binding
        .as_ref()
        .filter(|b| b.is_live())
        .map(|b| &b.installed)
        .or(info.installed.as_ref())?;
    Some((installed.installation_id.as_str(), installed.digest))
}

fn intent_replaces_existing(
    existing: &ScopedPendingIntent,
    incoming: &ScopedPendingIntent,
) -> bool {
    // A window has one sidebar listing, even when navigation switches providers.
    if matches!(existing.kind, PendingIntentKind::BrowseSource { .. }) {
        return matches!(incoming.kind, PendingIntentKind::BrowseSource { .. });
    }
    if existing.plugin_id != incoming.plugin_id {
        return false;
    }
    match (&existing.kind, &incoming.kind) {
        (
            PendingIntentKind::Command { command_id: a },
            PendingIntentKind::Command { command_id: b },
        ) => a == b,
        (
            PendingIntentKind::CatalogVisit { visit_id: a, .. },
            PendingIntentKind::CatalogVisit { visit_id: b, .. },
        ) => a == b,
        (
            PendingIntentKind::ResolveUrl { .. } | PendingIntentKind::ResolveEntry { .. },
            PendingIntentKind::ResolveUrl { .. } | PendingIntentKind::ResolveEntry { .. },
        ) => true,
        (
            PendingIntentKind::SubtitleTranslate { params: a },
            PendingIntentKind::SubtitleTranslate { params: b },
        ) => a.track_id == b.track_id,
        _ => false,
    }
}

impl PluginController {
    pub fn review_package_path(&mut self, path: PathBuf) -> PluginBatchOutcome {
        HostConsentState::review_package(&self.window, path, self.locale)
    }

    pub fn approve_host_consent(&mut self) -> PluginBatchOutcome {
        self.consent.approve_front(&self.window, self.locale)
    }

    pub fn cancel_host_consent(&mut self) -> PluginBatchOutcome {
        let has_modal = self.window.active_modal().is_some();
        self.consent
            .cancel_front(&self.window, has_modal, &mut self.modal)
    }

    pub fn submit_active_modal<P: SessionPort>(
        &mut self,
        mut ctx: PluginContext<'_, P>,
        action: Option<String>,
        collect_values: impl FnOnce(&str, &PluginModal) -> BTreeMap<String, String>,
        now: Instant,
    ) -> PluginBatchOutcome {
        let mut out = PluginBatchOutcome::default();
        if self.has_host_consent() {
            return out;
        }
        let Some((pid, modal, session)) = self.window.active_modal_session() else {
            return out;
        };
        let raw_values = collect_values(pid, modal);
        let Some(values) = self.modal.begin_submit(session, raw_values) else {
            return out;
        };
        out.domain.modal_changed = true;
        if iris_plugin_host::WindowSession::check_modal_submit(
            &modal.id,
            &values,
            action.as_deref(),
        )
        .is_err()
        {
            self.modal.fail_submission_for(
                session,
                Some(self.locale.pick(
                    "表单内容超过限制，请缩短后再提交。",
                    "Form input exceeds the size limit. Shorten it and try again.",
                )),
            );
            return out;
        }
        let report = self.window.submit_modal(pid, &modal.id, values, action);
        // A synchronous enqueue failure belongs to this call. Later failures
        // must identify the submission, not just the plugin.
        if report
            .notices
            .iter()
            .any(|notice| matches!(notice, iris_plugin_host::Notice::Error { .. }))
        {
            self.modal.fail_submission_for(session, None);
        }
        out.merge(self.apply_poll_report(&mut ctx, report, now));
        out
    }

    fn close_modal(&mut self, pid: &str, modal_id: String) -> PollReport {
        self.window.dismiss_modal(pid);
        self.window
            .send_to(pid, HostEvent::ModalCancel { id: modal_id })
    }

    pub fn cancel_active_modal<P: SessionPort>(
        &mut self,
        mut ctx: PluginContext<'_, P>,
        now: Instant,
    ) -> Option<PluginBatchOutcome> {
        let (pid, modal_id) = self
            .window
            .active_modal()
            .map(|(p, m)| (p.to_owned(), m.id.clone()))?;
        let report = self.close_modal(&pid, modal_id);
        self.modal.on_cancel();
        let mut out = self.apply_poll_report(&mut ctx, report, now);
        out.domain.modal_changed = true;
        Some(out)
    }

    /// Native photo marks and plugin selections have the same privacy rules.
    /// Turning privacy on does not change the identity of an already-open photo.
    pub(crate) fn annotation_selection_uri(
        player: &impl SessionPort,
        settings: &Settings,
    ) -> Option<MediaUri> {
        if (settings.privacy_mode && player.kind() == Some(Kind::Photo))
            || !player.may_share_current_identity()
        {
            return None;
        }
        player.current_media_uri().filter(|uri| !uri.is_archive())
    }

    pub(crate) fn on_privacy_changed(&mut self, player: &impl SessionPort, settings: &Settings) {
        self.cancel_host_annotations();
        if player.kind() == Some(Kind::Photo)
            && Self::annotation_selection_uri(player, settings).is_none()
        {
            self.window.revoke_annotation_grants();
        }
        self.bind_current_file(player, settings);
    }

    fn grant_current_annotations<P: SessionPort>(
        &mut self,
        ctx: &mut PluginContext<'_, P>,
        plugin_id: &str,
        now: Instant,
    ) -> PluginBatchOutcome {
        let Some(uri) = Self::annotation_selection_uri(ctx.player, ctx.settings) else {
            return PluginBatchOutcome::default();
        };
        let Some(report) = self.window.grant_annotations(plugin_id, vec![uri]) else {
            return PluginBatchOutcome::default();
        };
        self.apply_poll_report(ctx, report, now)
    }

    pub fn begin_host_annotation<P: SessionPort>(
        &mut self,
        player: &P,
        store: &Store,
        edit: Option<StoreAnnotationEdit>,
    ) -> Result<Option<PendingHostAnnotation>, PluginBatchOutcome> {
        self.annotations
            .begin(&self.host, player, store, edit, self.locale)
    }

    pub fn finish_host_annotation(
        &mut self,
        store: &mut Store,
        job_id: u64,
        saving: bool,
        result: Result<AnnotationSnapshot, ErrorCode>,
    ) -> (bool, PluginBatchOutcome) {
        self.annotations
            .finish(store, job_id, saving, result, self.locale)
    }

    pub fn invoke_command<P: SessionPort>(
        &mut self,
        mut ctx: PluginContext<'_, P>,
        plugin_id: &str,
        command_id: &str,
        now: Instant,
    ) -> PluginBatchOutcome {
        self.invoke_command_ref(&mut ctx, plugin_id, command_id, now)
    }

    pub(super) fn invoke_command_ref<P: SessionPort>(
        &mut self,
        ctx: &mut PluginContext<'_, P>,
        plugin_id: &str,
        command_id: &str,
        now: Instant,
    ) -> PluginBatchOutcome {
        if self.safe_mode {
            return PluginBatchOutcome::default();
        }
        if self.window.has_dynamic_components(plugin_id)
            && !self.window.component_active(plugin_id)
            && let Err(code) = self.window.set_component_native(plugin_id, true)
        {
            let mut out = PluginBatchOutcome::default();
            out.push_toast(
                crate::i18n::error_code_label(self.locale, code).to_owned(),
                true,
            );
            return out;
        }
        if !self.window.is_ready(plugin_id) {
            // Ready is shared by all windows. This window may still need to attach.
            let mut out = PluginBatchOutcome::default();
            if let Err(code) = self.enqueue_pending_intent_for_plugin(
                plugin_id,
                PendingIntentKind::Command {
                    command_id: command_id.to_owned(),
                },
                now,
            ) {
                out.push_toast(
                    crate::i18n::error_code_label(self.locale, code).to_owned(),
                    true,
                );
            }
            return out;
        }
        let mut out = self.grant_current_annotations(ctx, plugin_id, now);
        let snap = self.snapshot_for_plugin(plugin_id, ctx.player, ctx.store);
        let report = self.window.send_user_event(
            plugin_id,
            HostEvent::Command {
                id: command_id.to_owned(),
                snapshot: snap,
            },
        );
        out.merge(self.apply_poll_report(ctx, report, now));
        out
    }

    pub fn invoke_widget_action<P: SessionPort>(
        &mut self,
        mut ctx: PluginContext<'_, P>,
        plugin_id: &str,
        action_id: &str,
        value: Option<String>,
        now: Instant,
    ) -> PluginBatchOutcome {
        let mut out = self.grant_current_annotations(&mut ctx, plugin_id, now);
        let snap = self.snapshot_for_plugin(plugin_id, ctx.player, ctx.store);
        let report = self.window.send_user_event(
            plugin_id,
            HostEvent::Action {
                id: action_id.to_owned(),
                value,
                snapshot: snap,
            },
        );
        out.merge(self.apply_poll_report(&mut ctx, report, now));
        out
    }

    pub fn invoke_source_entry_action<P: SessionPort>(
        &mut self,
        mut ctx: PluginContext<'_, P>,
        params: SourceEntryActionParams<'_>,
        now: Instant,
    ) -> PluginBatchOutcome {
        let SourceEntryActionParams {
            plugin_id,
            source_id,
            folder_id,
            entry_id,
            action_id,
        } = params;
        let owns_source = self
            .window
            .media_sources()
            .iter()
            .any(|(pid, _, src)| *pid == plugin_id && src.id == source_id);
        if !owns_source {
            log::warn!(
                "ignoring source entry action `{action_id}` for unowned source `{source_id}` on plugin `{plugin_id}`"
            );
            return PluginBatchOutcome::default();
        }
        let mut out = self.grant_current_annotations(&mut ctx, plugin_id, now);
        let report = self.window.send_user_event(
            plugin_id,
            HostEvent::SourceEntryAction {
                source_id: source_id.to_owned(),
                folder_id,
                entry_id: entry_id.to_owned(),
                action_id: action_id.to_owned(),
            },
        );
        out.merge(self.apply_poll_report(&mut ctx, report, now));
        out
    }

    pub fn fire_view_timer_tick<P: SessionPort>(
        &mut self,
        mut ctx: PluginContext<'_, P>,
        plugin_id: &str,
        action_id: &str,
        now: Instant,
    ) -> PluginBatchOutcome {
        let snap = self.snapshot_for_plugin(plugin_id, ctx.player, ctx.store);
        let report = self.window.send_to(
            plugin_id,
            HostEvent::Action {
                id: action_id.to_owned(),
                value: None,
                snapshot: snap,
            },
        );
        self.apply_poll_report(&mut ctx, report, now)
    }

    /// Returns the currently queued [`ScopedPendingIntent`] entries awaiting plugin activation.
    pub fn pending_intents(&self) -> &[ScopedPendingIntent] {
        &self.pending_intents
    }

    /// Share one window timer with component acknowledgements. A quiet provider
    /// may never send another event after a pending activation.
    pub fn poll_deadline(&self) -> Option<Instant> {
        self.pending_intents
            .iter()
            .map(|intent| intent.created_at + PENDING_INTENT_TTL)
            .chain(self.window.component_deadline())
            .min()
    }

    /// Enqueues an explicit [`ScopedPendingIntent`] bounded by [`MAX_PENDING_INTENTS`].
    pub fn enqueue_pending_intent(&mut self, intent: ScopedPendingIntent) {
        let _ = self.queue_intent(intent, false);
    }

    fn queue_intent(&mut self, intent: ScopedPendingIntent, wake: bool) -> Result<(), ErrorCode> {
        if self.safe_mode {
            return Err(ErrorCode::Denied);
        }
        let replaced = self
            .pending_intents
            .iter()
            .position(|existing| intent_replaces_existing(existing, &intent));
        if replaced.is_none() && self.pending_intents.len() >= MAX_PENDING_INTENTS {
            return Err(ErrorCode::Backpressure);
        }
        // Neither overflow nor a failed activation may abandon a previously accepted request.
        if wake {
            self.window.wake_for_request(&intent.plugin_id)?;
        }
        let arm_timer = self
            .pending_intents
            .iter()
            .all(|p| intent.created_at < p.created_at);
        if let Some(index) = replaced {
            self.pending_intents.remove(index);
        }
        self.pending_intents.push(intent);
        if arm_timer && let Some(waker) = self.window.waker() {
            waker();
        }
        Ok(())
    }

    /// Captures the plugin's current `(installation_id, content_digest, generation)` and enqueues
    /// a [`ScopedPendingIntent`] for at-most-once delivery once the plugin becomes `Ready`.
    pub fn enqueue_pending_intent_for_plugin(
        &mut self,
        plugin_id: &str,
        kind: PendingIntentKind,
        now: Instant,
    ) -> Result<(), ErrorCode> {
        if self.safe_mode {
            return Err(ErrorCode::Denied);
        }
        let info = self
            .window
            .list()
            .iter()
            .find(|p| p.id == plugin_id)
            .ok_or(ErrorCode::StaleHandle)?;
        if !info.enabled
            || !matches!(
                info.status,
                PluginStatus::Dormant | PluginStatus::Loading | PluginStatus::Ready
            )
        {
            return Err(ErrorCode::Denied);
        }
        if let PendingIntentKind::Command { command_id } = &kind
            && !info
                .manifest
                .as_ref()
                .is_some_and(|m| m.commands.iter().any(|c| c.id == *command_id))
        {
            return Err(ErrorCode::Denied);
        }
        let (installation_id, content_digest) =
            plugin_security_identity(info).ok_or(ErrorCode::StaleHandle)?;
        let intent = ScopedPendingIntent {
            plugin_id: plugin_id.to_owned(),
            installation_id: installation_id.to_owned(),
            content_digest,
            generation: self.window.generation(),
            kind,
            created_at: now,
        };
        self.queue_intent(intent, true)
    }

    /// Starts a scoped subtitle translation request immediately if the translator plugin is `Ready`,
    /// or wakes a `Dormant`/`Loading` translator plugin via a [`ScopedPendingIntent`] that validates
    /// digest, media generation, track revision, workbench liveness, and capability before delivery.
    pub fn request_subtitle_translation(
        &mut self,
        params: BeginSubtitleTranslationParams,
        now: Instant,
    ) -> Result<Option<SubtitleTransferGrant>, ErrorCode> {
        if self.safe_mode {
            return Err(ErrorCode::Denied);
        }
        let plugin_id = params.plugin_id.clone();
        let info = self
            .window
            .list()
            .iter()
            .find(|p| p.id == plugin_id)
            .ok_or(ErrorCode::StaleHandle)?;
        if !info.enabled {
            return Err(ErrorCode::StaleHandle);
        }
        if !info.has_capability(Capability::SubtitleTranslate)
            || info.has_capability(Capability::NetHttp)
            || info.has_capability(Capability::NetWs)
            || info.has_capability(Capability::NetTcp)
        {
            return Err(ErrorCode::Denied);
        }
        if let Some(wb_id) = params.workbench_instance_id
            && !self.alive_workbench_ids.contains(&wb_id)
        {
            return Err(ErrorCode::Denied);
        }
        if params.generation.media != self.generation().media
            || params.media_id != self.generation().media
            || self.subtitle_track_revisions.get(&params.track_id) != Some(&params.track_revision)
        {
            return Err(ErrorCode::StaleHandle);
        }
        if self.window.is_ready(&plugin_id) {
            return self.begin_subtitle_translation(params).map(Some);
        }
        match info.status {
            PluginStatus::Dormant | PluginStatus::Loading | PluginStatus::Ready => {
                self.enqueue_pending_intent_for_plugin(
                    &plugin_id,
                    PendingIntentKind::SubtitleTranslate { params },
                    now,
                )?;
                Ok(None)
            }
            PluginStatus::FaultSuspended => Err(ErrorCode::Denied),
            PluginStatus::Failed(code) => Err(code),
            _ => Err(ErrorCode::StaleHandle),
        }
    }

    /// Consent and deferred activation must refer to the same installed package.
    pub fn plugin_identity(&self, plugin_id: &str) -> Option<(&str, [u8; 32])> {
        let info = self
            .window
            .list()
            .iter()
            .find(|p| p.id == plugin_id && p.enabled)?;
        plugin_security_identity(info)
    }

    /// Cancels queued pending intents for `plugin_id` (or all plugins when `None`).
    pub fn cancel_pending_intents(&mut self, plugin_id: Option<&str>) -> usize {
        let before = self.pending_intents.len();
        self.pending_intents
            .retain(|intent| plugin_id.is_some_and(|pid| intent.plugin_id != pid));
        before - self.pending_intents.len()
    }

    pub(super) fn cancel_pending_browse_intents(
        &mut self,
        pid: Option<&str>,
        sid: Option<&str>,
    ) -> bool {
        let before = self.pending_intents.len();
        self.pending_intents.retain(|intent| {
            !matches!(
                &intent.kind,
                PendingIntentKind::BrowseSource { source_id, .. }
                    if pid.is_none_or(|p| p == intent.plugin_id)
                        && sid.is_none_or(|s| s == source_id)
            )
        });
        self.pending_intents.len() != before
    }

    pub(super) fn cancel_pending_resolve_intents(
        &mut self,
        pid: Option<&str>,
        sid: Option<&str>,
    ) -> bool {
        let before = self.pending_intents.len();
        self.pending_intents.retain(|intent| match &intent.kind {
            PendingIntentKind::ResolveUrl { .. } => {
                !(sid.is_none() && pid.is_none_or(|p| p == intent.plugin_id))
            }
            PendingIntentKind::ResolveEntry {
                source_id,
                intent: request,
                ..
            } => {
                !(pid.is_none_or(|p| p == intent.plugin_id)
                    && super::sources::uses_source(
                        Some(source_id),
                        request.expected_entry.as_ref(),
                        sid,
                    ))
            }
            _ => true,
        });
        self.pending_intents.len() != before
    }

    pub(super) fn cancel_pending_intents_for_workbench(&mut self, workbench_instance_id: Id) {
        self.pending_intents.retain(|intent| {
            !matches!(
                &intent.kind,
                PendingIntentKind::SubtitleTranslate { params }
                    if params.workbench_instance_id == Some(workbench_instance_id)
            )
        });
    }

    pub(super) fn drop_stale_subtitle_translation_intents(&mut self, track_id: i64, revision: u64) {
        self.pending_intents.retain(|intent| {
            !matches!(
                &intent.kind,
                PendingIntentKind::SubtitleTranslate { params }
                    if params.track_id == track_id && params.track_revision != revision
            )
        });
    }

    pub(super) fn drop_stale_subtitle_translation_intents_against_map(&mut self) {
        let revisions = &self.subtitle_track_revisions;
        self.pending_intents.retain(|intent| {
            !matches!(
                &intent.kind,
                PendingIntentKind::SubtitleTranslate { params }
                    if revisions.get(&params.track_id) != Some(&params.track_revision)
            )
        });
    }

    pub(super) fn drop_stale_pending_intents_on_media_change(&mut self) {
        let cur_media = self.window.generation().media;
        self.pending_intents
            .retain(|intent| intent.matches_media(cur_media));
    }

    /// The same intent travels from lazy activation to the actual resolver. Its
    /// cancellation, timeout or reply also ends duplicate suppression.
    pub(crate) fn resolving_visit_entry(
        &self,
        target: &super::CatalogEntryTarget,
        start: Option<iris_api::v2::source::PlaybackStart>,
    ) -> bool {
        self.pending_entry().is_some_and(|(_, _, _, intent)| {
            intent.start == start
                && matches!(&intent.origin,
                super::PlaybackOrigin::Selection { visit: Some(v), .. } if v.as_ref() == target)
        })
    }

    pub(crate) fn pending_manual_queue_uri(&self) -> Option<MediaUri> {
        let (plugin_id, source_id, entry_id, intent) = self.pending_entry()?;
        matches!(
            intent.origin,
            super::PlaybackOrigin::Queue {
                interrupted: false,
                replay: None,
                ..
            }
        )
        .then(|| MediaUri::Plugin {
            plugin_id: plugin_id.to_owned(),
            source_id: source_id.to_owned(),
            entry_id: entry_id.to_owned(),
        })
    }

    /// A playlist ticket can resolve to a child with a different URI. Its
    /// revision and row identify the return throughout resolve and admission.
    pub(crate) fn opening_source(&self, uri: &MediaUri, occurrence: Option<(u64, usize)>) -> bool {
        use super::PlaybackOrigin;
        let (origin, same_uri) = if let Some((plugin, source, entry, intent)) = self.pending_entry()
        {
            let same = matches!(uri, MediaUri::Plugin { plugin_id, source_id, entry_id }
                if plugin == plugin_id && source == source_id && entry == entry_id);
            (&intent.origin, same)
        } else if let Some((target, origin)) = self.current_opening() {
            (origin, target == uri)
        } else {
            return false;
        };
        match origin {
            PlaybackOrigin::Occurrence {
                revision, index, ..
            } => occurrence == Some((*revision, *index)) && self.playlist_revision() == *revision,
            PlaybackOrigin::Selection { .. } => occurrence.is_none() && same_uri,
            _ => false,
        }
    }

    fn pending_entry(&self) -> Option<(&str, &str, &str, &super::ResolveIntent)> {
        self.browse
            .pending_resolve
            .as_ref()
            .map(|r| {
                (
                    r.plugin_id.as_str(),
                    r.source_id.as_str(),
                    r.entry_id.as_str(),
                    &r.intent,
                )
            })
            .or_else(|| {
                self.pending_intents.iter().find_map(|p| match &p.kind {
                    PendingIntentKind::ResolveEntry {
                        source_id,
                        entry_id,
                        intent,
                        ..
                    } => Some((
                        p.plugin_id.as_str(),
                        source_id.as_str(),
                        entry_id.as_str(),
                        intent.as_ref(),
                    )),
                    _ => None,
                })
            })
    }

    pub(super) fn awaiting_variant_handoff(&self) -> bool {
        self.pending_entry()
            .is_some_and(|(_, _, _, intent)| intent.awaiting_handoff())
    }

    pub(super) fn has_pending_resolve_intent(&self) -> bool {
        self.pending_intents.iter().any(|intent| {
            matches!(
                intent.kind,
                PendingIntentKind::ResolveUrl { .. } | PendingIntentKind::ResolveEntry { .. }
            )
        })
    }

    pub(super) fn has_pending_browse_intent(&self) -> bool {
        self.pending_intents
            .iter()
            .any(|intent| matches!(intent.kind, PendingIntentKind::BrowseSource { .. }))
    }

    pub(super) fn has_pending_browse_intent_for(&self, pid: &str, sid: &str) -> bool {
        self.pending_intents.iter().any(|intent| {
            intent.plugin_id == pid
                && matches!(
                    &intent.kind,
                    PendingIntentKind::BrowseSource { source_id, .. } if source_id == sid
                )
        })
    }

    pub(crate) fn clear_deferred_preset_activation(&mut self) {
        self.deferred_preset_activation = None;
    }

    pub(crate) fn is_plugin_preset_authorized_for_programmatic_activation(
        &self,
        plugin_id: &str,
        preset: &iris_core::preset::WorkspacePreset,
    ) -> bool {
        let info = self.window.list().iter().find(|p| p.id == plugin_id);
        super::presets::plugin_preset_authorized_for_programmatic_activation(info, preset)
    }

    pub fn send_preset_activated<P: SessionPort>(
        &mut self,
        mut ctx: PluginContext<'_, P>,
        plugin_id: &str,
        now: Instant,
    ) -> PluginBatchOutcome {
        if self.safe_mode {
            return PluginBatchOutcome::default();
        }
        if self.window.has_dynamic_components(plugin_id) {
            let mut out = PluginBatchOutcome::default();
            if let Err(code) = self.window.set_component_preset(plugin_id, true) {
                out.push_toast(
                    crate::i18n::error_code_label(self.locale, code).to_owned(),
                    true,
                );
            }
            return out;
        }
        if self.window.is_ready(plugin_id) {
            self.deferred_preset_activation = None;
            let report = self.window.send_preset_activated(plugin_id);
            self.apply_poll_report(&mut ctx, report, now)
        } else {
            let _ = self.activate_plugin(plugin_id, ctx.player, ctx.store);
            self.deferred_preset_activation = Some(plugin_id.to_owned());
            PluginBatchOutcome::default()
        }
    }

    pub fn send_preset_deactivated<P: SessionPort>(
        &mut self,
        mut ctx: PluginContext<'_, P>,
        plugin_id: &str,
        now: Instant,
    ) -> PluginBatchOutcome {
        if !self.safe_mode && self.window.has_dynamic_components(plugin_id) {
            let mut out = PluginBatchOutcome::default();
            if let Err(code) = self.window.set_component_preset(plugin_id, false) {
                out.push_toast(
                    crate::i18n::error_code_label(self.locale, code).to_owned(),
                    true,
                );
            }
            return out;
        }
        if self.deferred_preset_activation.as_deref() == Some(plugin_id) {
            self.deferred_preset_activation = None;
            return PluginBatchOutcome::default();
        }
        let report = self.window.send_preset_deactivated(plugin_id);
        self.apply_poll_report(&mut ctx, report, now)
    }

    /// Cleans up loading/resolve UI state and surfaces timeout/failure errors when a queued
    /// `BrowseSource`, `ResolveUrl`, or `ResolveEntry` intent is dropped before delivery.
    /// Returns `true` when a `BrowseSource` intent was pruned so the caller reconciles
    /// `active_source` afterwards.
    fn handle_dropped_pending_intent(
        &mut self,
        active_source: &mut ActiveSource,
        intent: ScopedPendingIntent,
        reason: PendingDropReason,
        out: &mut PluginBatchOutcome,
    ) -> bool {
        match intent.kind {
            PendingIntentKind::ResolveUrl { .. } | PendingIntentKind::ResolveEntry { .. } => {
                if !matches!(reason, PendingDropReason::StaleGeneration) {
                    out.effects.push(PluginSideEffect::MediaLoadCancelled);
                    out.domain.playback_changed = true;
                }
                match reason {
                    PendingDropReason::Expired => {
                        let prefix = self
                            .locale
                            .pick("解析请求未能提交", "Resolve request rejected");
                        let detail = self
                            .locale
                            .pick("数据源请求超时", "Source request timed out");
                        out.push_toast(format!("{prefix} · {detail}"), true);
                    }
                    PendingDropReason::Incompatible(message) => out.push_toast(message, true),
                    PendingDropReason::PluginUnavailable(Some(code)) => {
                        self.push_rejected_toast(
                            out,
                            "解析请求未能提交",
                            "Resolve request rejected",
                            code,
                        );
                    }
                    PendingDropReason::PluginUnavailable(None)
                    | PendingDropReason::StaleGeneration
                    | PendingDropReason::Invalidated => {}
                }
                false
            }
            PendingIntentKind::CatalogVisit {
                visit_id,
                generation,
            } => {
                if self
                    .catalog_visits
                    .visit(visit_id)
                    .is_some_and(|v| v.page_generation() == generation)
                {
                    self.catalog_visits.record_visit_error(
                        visit_id,
                        self.locale
                            .pick("目录加载已中断", "Catalog request interrupted"),
                    );
                    out.domain.workbench_region_changed = true;
                }
                false
            }
            PendingIntentKind::BrowseSource {
                source_id,
                folder_id,
                page,
                ..
            } => {
                if let ActiveSource::Plugin(ps) = active_source
                    && ps.matches_browse(
                        &intent.plugin_id,
                        &source_id,
                        folder_id.as_deref(),
                        page.as_deref(),
                    )
                {
                    ps.loading = false;
                    out.domain.catalog_changed = true;
                    out.domain.catalog_pagination = page.is_some();
                    let error_detail = match reason {
                        PendingDropReason::Expired => Some((
                            self.locale
                                .pick("数据源请求超时", "Source request timed out")
                                .to_owned(),
                            SourceErrorKind::Network,
                        )),
                        PendingDropReason::Incompatible(message) => {
                            Some((message, SourceErrorKind::Config))
                        }
                        PendingDropReason::PluginUnavailable(Some(code)) => Some((
                            crate::i18n::error_code_label(self.locale, code).to_owned(),
                            SourceErrorKind::Network,
                        )),
                        PendingDropReason::PluginUnavailable(None)
                        | PendingDropReason::StaleGeneration
                        | PendingDropReason::Invalidated => None,
                    };
                    if let Some((msg, kind)) = error_detail {
                        self.browse.fail_listing(
                            ps,
                            SourceError {
                                message: msg.clone(),
                                kind,
                                focus_field: None,
                            },
                            page.is_some(),
                        );
                        let prefix = self.locale.pick("数据源错误", "Source Error");
                        out.push_toast(format!("{prefix} · {msg}"), true);
                    }
                }
                true
            }
            PendingIntentKind::Command { .. } | PendingIntentKind::SubtitleTranslate { .. } => {
                false
            }
        }
    }

    /// Revalidates every queued [`ScopedPendingIntent`] against TTL, generation, digest,
    /// installation identity, and live capabilities, delivering ready intents AT MOST ONCE
    /// and cleaning up stale, failed, expired, or revoked intents.
    pub(super) fn drain_pending_intents_ref<P: SessionPort>(
        &mut self,
        ctx: &mut PluginContext<'_, P>,
        now: Instant,
    ) -> PluginBatchOutcome {
        let mut out = PluginBatchOutcome::default();
        if self.safe_mode {
            self.deferred_preset_activation = None;
            self.pending_intents.clear();
            return out;
        }
        self.drain_deferred_preset_activation(ctx, now, &mut out);

        let pending = std::mem::take(&mut self.pending_intents);
        let mut pruned_browse_intent = false;
        for intent in pending {
            if let Err(reason) = self.validate_pending_intent(ctx.active_source, &intent, now) {
                pruned_browse_intent |=
                    self.handle_dropped_pending_intent(ctx.active_source, intent, reason, &mut out);
                continue;
            }
            if !self.window.is_ready(&intent.plugin_id) {
                self.pending_intents.push(intent);
                continue;
            }
            pruned_browse_intent |= self.dispatch_ready_pending_intent(ctx, intent, now, &mut out);
        }
        if pruned_browse_intent {
            out.merge(self.reconcile_active_source(ctx.active_source));
        }
        out
    }

    fn drain_deferred_preset_activation<P: SessionPort>(
        &mut self,
        ctx: &mut PluginContext<'_, P>,
        now: Instant,
        out: &mut PluginBatchOutcome,
    ) {
        let Some(plugin) = self.deferred_preset_activation.take() else {
            return;
        };
        if self.window.is_ready(&plugin) {
            let report = self.window.send_preset_activated(&plugin);
            out.merge(self.apply_poll_report(ctx, report, now));
        } else if self
            .window
            .list()
            .iter()
            .find(|p| p.id == plugin)
            .is_none_or(|p| {
                p.enabled
                    && !matches!(
                        p.status,
                        PluginStatus::Failed(_) | PluginStatus::FaultSuspended
                    )
            })
        {
            self.deferred_preset_activation = Some(plugin);
        }
    }

    fn validate_pending_intent(
        &self,
        active_source: &ActiveSource,
        intent: &ScopedPendingIntent,
        now: Instant,
    ) -> Result<(), PendingDropReason> {
        // A seek on the playing track doesn't replace the requested media.
        // Check ownership before expiry so an old timeout can't cancel a new load.
        let current = self.window.generation();
        if intent.generation.context != current.context || !intent.matches_media(current.media) {
            return Err(PendingDropReason::StaleGeneration);
        }
        if now.saturating_duration_since(intent.created_at) >= PENDING_INTENT_TTL {
            return Err(PendingDropReason::Expired);
        }
        let Some(info) = self.window.list().iter().find(|p| p.id == intent.plugin_id) else {
            return Err(PendingDropReason::PluginUnavailable(None));
        };
        if !info.enabled || info.status == PluginStatus::Disabled {
            return Err(PendingDropReason::PluginUnavailable(None));
        }
        if let Some(message) =
            iris_plugin_host::format_api_incompatibility(&info.api_compatibility(), self.locale)
        {
            return Err(PendingDropReason::Incompatible(message));
        }
        if let PluginStatus::Failed(code) = info.status {
            return Err(PendingDropReason::PluginUnavailable(Some(code)));
        }
        if info.status == PluginStatus::FaultSuspended {
            return Err(PendingDropReason::PluginUnavailable(Some(
                ErrorCode::Denied,
            )));
        }
        let Some((cur_install_id, cur_digest)) = plugin_security_identity(info) else {
            return Err(PendingDropReason::Invalidated);
        };
        if cur_install_id != intent.installation_id || cur_digest != intent.content_digest {
            return Err(PendingDropReason::Invalidated);
        }
        if !self.pending_intent_capability_ok(info, active_source, intent) {
            return Err(PendingDropReason::Invalidated);
        }
        Ok(())
    }

    fn pending_intent_capability_ok(
        &self,
        info: &PluginInfo,
        active_source: &ActiveSource,
        intent: &ScopedPendingIntent,
    ) -> bool {
        match &intent.kind {
            PendingIntentKind::Command { command_id } => info
                .manifest
                .as_deref()
                .is_none_or(|m| m.commands.iter().any(|c| c.id == *command_id)),
            PendingIntentKind::CatalogVisit {
                visit_id,
                generation,
            } => {
                info.has_capability(Capability::MediaSource)
                    && self.catalog_visits.visit(*visit_id).is_some_and(|v| {
                        v.page_generation() == *generation && v.plugin_id == intent.plugin_id
                    })
            }
            PendingIntentKind::BrowseSource {
                source_id,
                folder_id,
                page,
                ..
            } => {
                info.has_capability(Capability::MediaSource)
                    && matches!(
                        active_source,
                        ActiveSource::Plugin(ps)
                            if ps.matches_browse(&intent.plugin_id, source_id, folder_id.as_deref(), page.as_deref())
                    )
            }
            PendingIntentKind::ResolveUrl { .. } => info.has_capability(Capability::UrlResolver),
            PendingIntentKind::ResolveEntry { .. } => info.has_capability(Capability::MediaSource),
            PendingIntentKind::SubtitleTranslate { params } => {
                info.has_capability(Capability::SubtitleTranslate)
                    && !info.has_capability(Capability::NetHttp)
                    && !info.has_capability(Capability::NetWs)
                    && !info.has_capability(Capability::NetTcp)
                    && params
                        .workbench_instance_id
                        .is_none_or(|wb_id| self.alive_workbench_ids.contains(&wb_id))
                    && self
                        .subtitle_track_revisions
                        .get(&params.track_id)
                        .is_some_and(|&rev| rev == params.track_revision)
            }
        }
    }

    fn dispatch_ready_pending_intent<P: SessionPort>(
        &mut self,
        ctx: &mut PluginContext<'_, P>,
        intent: ScopedPendingIntent,
        now: Instant,
        out: &mut PluginBatchOutcome,
    ) -> bool {
        match intent.kind {
            PendingIntentKind::Command { command_id } => {
                out.merge(self.invoke_command_ref(ctx, &intent.plugin_id, &command_id, now));
                false
            }
            PendingIntentKind::CatalogVisit { visit_id, .. } => {
                if self.catalog_visits.visit(visit_id).is_some_and(|v| {
                    !self
                        .window
                        .media_sources()
                        .iter()
                        .any(|(pid, _, s)| *pid == v.plugin_id && s.id == v.source_id)
                }) && (!self.window.is_synced(&intent.plugin_id)
                    || self.catalog_visits.visit(visit_id).is_some_and(|v| {
                        self.find_source_summary(&intent.plugin_id, &v.source_id)
                            .is_some()
                    }))
                {
                    self.pending_intents.push(intent);
                } else {
                    out.merge(self.browse_visit(visit_id, None, now));
                }
                false
            }
            PendingIntentKind::BrowseSource { .. } => {
                self.dispatch_ready_browse_intent(ctx.active_source, intent, out)
            }
            PendingIntentKind::ResolveUrl { url } => {
                out.merge(self.dispatch_ready_resolve_url(&intent.plugin_id, &url, now));
                false
            }
            PendingIntentKind::ResolveEntry {
                intent: resolve_intent,
                source_id,
                folder_id,
                entry_id,
                title,
                variant,
            } => {
                out.merge(self.dispatch_ready_resolve_entry(
                    ResolveEntryParams {
                        plugin_id: &intent.plugin_id,
                        source_id: &source_id,
                        entry_id: &entry_id,
                        title,
                        variant,
                    },
                    folder_id,
                    *resolve_intent,
                    now,
                ));
                false
            }
            PendingIntentKind::SubtitleTranslate { params } => {
                if let Ok(grant) = self.begin_subtitle_translation(params) {
                    out.effects
                        .push(PluginSideEffect::SubtitleTranslationStarted {
                            grant_id: grant.grant_id,
                            request_id: grant.request_id,
                            track_id: grant.track_id,
                            track_revision: grant.track_revision,
                        });
                }
                false
            }
        }
    }

    fn dispatch_ready_browse_intent(
        &mut self,
        active_source: &mut ActiveSource,
        intent: ScopedPendingIntent,
        out: &mut PluginBatchOutcome,
    ) -> bool {
        let PendingIntentKind::BrowseSource {
            source_id,
            folder_id,
            page,
            query,
        } = &intent.kind
        else {
            return false;
        };
        let Some(meta) = self.source_meta(&intent.plugin_id, source_id) else {
            if !self.window.is_synced(&intent.plugin_id)
                || self
                    .find_source_summary(&intent.plugin_id, source_id)
                    .is_some()
            {
                self.pending_intents.push(intent);
                return false;
            }
            return self.handle_dropped_pending_intent(
                active_source,
                intent,
                PendingDropReason::Invalidated,
                out,
            );
        };
        match self.issue_browse(
            active_source,
            meta,
            true,
            folder_id.as_deref(),
            page.as_deref(),
            query.as_deref(),
        ) {
            Ok(issued) => {
                out.merge(issued);
                false
            }
            Err(code) => self.handle_dropped_pending_intent(
                active_source,
                intent,
                PendingDropReason::PluginUnavailable(Some(code)),
                out,
            ),
        }
    }

    pub(super) fn retire_provider(&mut self, id: &str) {
        self.close_provider_visits(id);
        self.cancel_pending_intents(Some(id));
        if self.deferred_preset_activation.as_deref() == Some(id) {
            self.deferred_preset_activation = None;
        }
    }

    pub fn toggle_plugin_enabled<P: SessionPort>(
        &mut self,
        mut ctx: PluginContext<'_, P>,
        id: &str,
        enabled: bool,
        now: Instant,
    ) -> PluginBatchOutcome {
        let mut out = PluginBatchOutcome::default();
        if !enabled {
            out = self.cleanup_playback(&mut ctx, Some(id), None, now);
            self.retire_provider(id);
            push_reset_thumbnails(&mut out);
        }
        let snap = self.playback_snapshot(ctx.player, ctx.store);
        let report = self.window.set_enabled_with_snapshot(id, enabled, snap);
        out.merge(self.apply_poll_report(&mut ctx, report, now));
        self.refresh_window_slot_cache();
        out.merge(self.reconcile_active_source(ctx.active_source));
        out
    }

    pub fn uninstall_plugin<P: SessionPort>(
        &mut self,
        mut ctx: PluginContext<'_, P>,
        id: &str,
        keep_data: bool,
        now: Instant,
    ) -> (bool, PluginBatchOutcome) {
        let mut out = PluginBatchOutcome::default();
        if id.to_ascii_lowercase().starts_with("iris.") {
            out.push_toast(
                self.locale.pick(
                    "官方内置插件不可删除",
                    "Built-in official plugins cannot be removed",
                ),
                false,
            );
            return (true, out);
        }
        let report = self.window.uninstall(id, keep_data);
        out.merge(self.apply_poll_report(&mut ctx, report, now));
        (false, out)
    }

    pub fn reload_plugins<P: SessionPort>(
        &mut self,
        mut ctx: PluginContext<'_, P>,
        disabled_plugins: &[String],
        now: Instant,
    ) -> (Vec<String>, PluginBatchOutcome) {
        let mut out = self.cleanup_playback(&mut ctx, None, None, now);
        self.cancel_pending_intents(None);
        push_reset_thumbnails(&mut out);
        let snap = self.playback_snapshot(ctx.player, ctx.store);
        let report = self.window.reload_with_snapshot(disabled_plugins, snap);
        out.merge(self.apply_poll_report(&mut ctx, report, now));
        self.refresh_window_slot_cache();
        let enabled_ids: Vec<String> = self
            .window
            .list()
            .iter()
            .filter(|p| p.enabled)
            .map(|p| p.id.clone())
            .collect();
        out.merge(self.reconcile_active_source(ctx.active_source));
        out.push_toast(
            self.locale
                .pick("插件列表已重新扫描", "Plugin list rescanned"),
            false,
        );
        (enabled_ids, out)
    }

    pub fn manage_source<P: SessionPort>(
        &mut self,
        mut ctx: PluginContext<'_, P>,
        plugin_id: &str,
        source_id: &str,
        action: SourceManageAction,
        now: Instant,
    ) -> PluginBatchOutcome {
        let mut out = PluginBatchOutcome::default();
        if action == SourceManageAction::Remove {
            out.merge(self.cleanup_playback(&mut ctx, Some(plugin_id), Some(source_id), now));
            if matches!(
                &*ctx.active_source,
                ActiveSource::Plugin(ps) if ps.plugin_id == plugin_id && ps.source_id == source_id
            ) {
                *ctx.active_source = ActiveSource::Local;
                out.domain.catalog_changed = true;
            }
        }
        let report = self.window.send_to(
            plugin_id,
            HostEvent::SourceManage {
                source_id: source_id.to_owned(),
                action,
            },
        );
        out.merge(self.apply_poll_report(&mut ctx, report, now));
        out
    }

    /// Disables all active `UiTheme` plugins, clears all declarative and timed viewport
    /// overlays, disables any non-`UiTheme` plugin holding an active large opaque viewport
    /// cover (`w * h > 0.65 && fill && opacity > 0.75`) so a redraw loop cannot re-brick
    /// the window (leaving benign guides enabled), dismisses all plugin modals, clears
    /// active plugin theme selection, and updates `settings.disabled_plugins`.
    pub fn reset_theme_plugins_and_modals<P: SessionPort>(
        &mut self,
        player: &mut P,
        store: &mut Store,
        settings: &mut Settings,
        active_source: &mut ActiveSource,
        now: Instant,
    ) -> (Vec<String>, PluginBatchOutcome) {
        let mut out = PluginBatchOutcome::default();
        // Inspect opaque-cover plugins BEFORE clearing overlays.
        let opaque_overlay_ids = self.window.opaque_overlay_plugin_ids();
        let cleared_overlays = self.window.clear_all_overlays();
        out.merge(self.reset_timed_overlays());
        if cleared_overlays {
            out.dirty_slots.overlay = true;
            out.domain.overlay_changed = true;
        }
        let mut disable_plugin_ids: Vec<String> = self
            .window
            .list()
            .iter()
            .filter(|p| p.enabled && p.has_ui_theme_grant())
            .map(|p| p.id.clone())
            .collect();
        for pid in opaque_overlay_ids {
            if !disable_plugin_ids.iter().any(|existing| existing == &pid) {
                disable_plugin_ids.push(pid);
            }
        }
        for pid in &disable_plugin_ids {
            if !settings.disabled_plugins.iter().any(|d| d == pid) {
                settings.disabled_plugins.push(pid.clone());
            }
            {
                let mut ctx = PluginContext {
                    player,
                    store,
                    settings,
                    active_source,
                    ownership: None,
                };
                out.merge(self.cleanup_playback(&mut ctx, Some(pid), None, now));
                self.cancel_pending_intents(Some(pid));
                let snap = self.playback_snapshot(ctx.player, ctx.store);
                let report = self.window.set_enabled_with_snapshot(pid, false, snap);
                out.merge(self.apply_poll_report(&mut ctx, report, now));
            }
        }
        if !disable_plugin_ids.is_empty() {
            push_reset_thumbnails(&mut out);
        }
        while let Some((plugin, modal)) = self.window.active_modal() {
            let plugin = plugin.to_owned();
            let modal_id = modal.id.clone();
            let report = self.close_modal(&plugin, modal_id);
            let mut ctx = PluginContext {
                player,
                store,
                settings,
                active_source,
                ownership: None,
            };
            out.merge(self.apply_poll_report(&mut ctx, report, now));
        }
        let _ = self.window.select_theme(None);
        self.selected_theme_plugin = None;
        self.refresh_window_slot_cache();
        out.merge(self.reconcile_active_source(active_source));
        self.modal.on_cancel();
        out.domain.modal_changed = true;
        out.domain.theme_changed = true;
        (disable_plugin_ids, out)
    }
}

fn push_reset_thumbnails(out: &mut PluginBatchOutcome) {
    if !out.effects.contains(&PluginSideEffect::ResetThumbnails) {
        out.effects.push(PluginSideEffect::ResetThumbnails);
    }
}
