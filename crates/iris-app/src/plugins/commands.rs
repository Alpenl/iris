//! Source browse/resolve, playlist & variant switching, URL resolution, and
//! stream playback cleanup on [`super::PluginController`].

use std::collections::BTreeMap;
use std::time::Instant;

use iris_api::v2::source::PlaybackStart;
use iris_api::v2::{Capability, ErrorCode, Id, SourceErrorKind};
use iris_core::media_uri::MediaUri;
use iris_core::player::{Command, ScopedStart, SeekStatus};
use iris_plugin_host::{PluginStatus, SourceError};

use super::lifecycle::PendingIntentKind;
use super::ports::{
    OpenUrlOutcome, PluginBatchOutcome, PluginContext, PluginPlaybackMutation, PluginSideEffect,
    SessionPort,
};
use super::sources::{
    ActiveSource, PendingBrowseRequest, PendingResolveRequest, PendingSourceErrorTarget,
    PluginSourceView, SOURCE_TIMEOUT, build_browse_target, find_plugin_playlist_index_any,
    remote_search_query, select_url_resolver, validate_resolve_args,
};
use super::{PluginController, ResolveIntent};
use crate::state_util::IndexedStep;

/// Parameters for [`PluginController::browse_source`].
#[derive(Clone, Debug)]
pub struct SourceBrowseParams<'a> {
    pub plugin_id: &'a str,
    pub source_id: &'a str,
    pub folder_id: Option<String>,
    pub page: Option<String>,
    pub query: Option<String>,
}

/// Parameters for [`PluginController::resolve_entry`].
#[derive(Clone, Debug)]
pub struct ResolveEntryParams<'a> {
    pub plugin_id: &'a str,
    pub source_id: &'a str,
    pub entry_id: &'a str,
    pub title: Option<String>,
    pub variant: Option<String>,
}

/// Outcome of stepping an active plugin-supplied `ResolvedMedia.playlist`.
#[derive(Debug)]
pub enum PluginPlaylistStep {
    Outcome(PluginBatchOutcome),
    /// Single-item wrapping loop: replay the active stream from `0` without re-resolving.
    ReplayCurrent,
}

pub(super) struct SourceMeta {
    plugin_id: String,
    plugin_name: String,
    source_id: String,
    source_name: String,
    supports_search: bool,
    auth_command_id: Option<String>,
}

impl SourceMeta {
    fn apply_to(self, ps: &mut PluginSourceView) {
        ps.sync_metadata(
            &self.plugin_name,
            &self.source_name,
            self.supports_search,
            self.auth_command_id.as_deref(),
        );
    }

    fn into_loading_view(
        self,
        folder_id: Option<String>,
        remote_search_query: Option<String>,
    ) -> PluginSourceView {
        PluginSourceView {
            plugin_id: self.plugin_id,
            plugin_name: self.plugin_name,
            source_id: self.source_id,
            title: self.source_name.clone(),
            source_name: self.source_name,
            supports_search: self.supports_search,
            auth_command_id: self.auth_command_id,
            folder_id,
            parent_id: None,
            breadcrumbs: Vec::new(),
            next_page: None,
            authenticated: true,
            auth_hint: None,
            loading: true,
            error: None,
            has_loaded: false,
            stale_listing: false,
            remote_search_query,
        }
    }
}

impl PluginController {
    pub(super) fn push_rejected_toast(
        &self,
        out: &mut PluginBatchOutcome,
        zh: &'static str,
        en: &'static str,
        error: ErrorCode,
    ) {
        out.push_toast(self.format_rejected(zh, en, error), true);
    }

    fn format_rejected(&self, zh: &'static str, en: &'static str, error: ErrorCode) -> String {
        let prefix = self.locale.pick(zh, en);
        format!(
            "{prefix} · {}",
            crate::i18n::error_code_label(self.locale, error)
        )
    }

    fn prepare_resolve_media<P: SessionPort>(
        &mut self,
        ctx: &mut PluginContext<'_, P>,
        out: &mut PluginBatchOutcome,
        switching: bool,
    ) -> bool {
        if self.cancel_resolve_load() {
            out.effects.push(PluginSideEffect::MediaLoadCancelled);
        }
        // A replacement must prove that it resolves to the same item before
        // advancing the generation and releasing the current media.
        if switching {
            return true;
        }
        self.save_player_progress_sync(ctx);
        let (advanced, adv_out) = self.advance_media(ctx.player);
        out.merge(adv_out);
        advanced
    }

    fn record_pending_resolve(
        &mut self,
        out: &mut PluginBatchOutcome,
        pending: PendingResolveRequest,
    ) {
        let plugin_id = pending.plugin_id.clone();
        let request_id = pending.req_id;
        if !pending.intent.awaiting_handoff() {
            out.effects.push(PluginSideEffect::MediaResolveStarted);
        }
        self.browse.pending_resolve = Some(pending);
        out.effects.push(PluginSideEffect::ScheduleResolveTimeout {
            plugin_id,
            request_id,
            timeout: SOURCE_TIMEOUT,
        });
        out.domain.playback_changed = true;
    }

    fn source_api_error(&self, plugin_id: &str) -> Option<String> {
        let info = self
            .window
            .list()
            .iter()
            .find(|p| p.id == plugin_id && p.enabled)?;
        iris_plugin_host::format_api_incompatibility(&info.api_compatibility(), self.locale)
    }

    fn can_lazy_wake_media_source(&self, plugin_id: &str) -> bool {
        self.window.list().iter().any(|info| {
            info.id == plugin_id
                && info.enabled
                && info.has_capability(Capability::MediaSource)
                && matches!(
                    info.status,
                    PluginStatus::Dormant | PluginStatus::Loading | PluginStatus::Ready
                )
        })
    }

    /// Offer a settings action only for a known installation problem. A disconnected
    /// host or a plugin still attaching should not send users to reinstall it.
    pub fn source_setup_action(&self, plugin_id: &str) -> Option<&'static str> {
        if !self.window.is_connected() {
            return None;
        }
        match self.list().iter().find(|info| info.id == plugin_id) {
            None => Some(self.locale.pick("安装插件", "Install plugin")),
            Some(info) if !info.enabled => Some(self.locale.pick("启用插件", "Enable plugin")),
            Some(info)
                if matches!(
                    info.status,
                    PluginStatus::Failed(_) | PluginStatus::FaultSuspended
                ) =>
            {
                Some(self.locale.pick("检查插件", "Check plugin"))
            }
            _ => None,
        }
    }

    pub fn handle_source_error(
        &mut self,
        active_source: &mut ActiveSource,
        plugin_id: &str,
        request_id: Id,
        error: SourceError,
    ) -> (bool, PluginBatchOutcome) {
        let mut out = PluginBatchOutcome::default();
        if let Some(out) = self.visit_error(plugin_id, request_id, &error) {
            return (true, out);
        }
        let Some(target) = self.browse.take_error(plugin_id, request_id) else {
            return (false, out);
        };
        let toast_message = error.message.clone();
        match target {
            PendingSourceErrorTarget::Resolve(request) => {
                self.remember_failed_resolve(*request);
                out.effects.push(PluginSideEffect::MediaLoadCancelled);
                out.domain.playback_changed = true;
            }
            PendingSourceErrorTarget::Browse { source_id, append } => {
                if let ActiveSource::Plugin(ps) = active_source
                    && ps.plugin_id == plugin_id
                    && ps.source_id == source_id
                {
                    ps.loading = false;
                    self.browse.fail_listing(ps, error, append);
                    out.domain.catalog_changed = true;
                    out.domain.catalog_pagination = append;
                }
            }
        }
        let prefix = self.locale.pick("数据源错误", "Source Error");
        out.push_toast(format!("{prefix} · {toast_message}"), false);
        (true, out)
    }

    pub fn on_source_request_timeout(
        &mut self,
        active_source: &mut ActiveSource,
        plugin_id: &str,
        request_id: Id,
    ) -> PluginBatchOutcome {
        if !self.window.expire_source_request(plugin_id, request_id) {
            return PluginBatchOutcome::default();
        }
        let msg = self
            .locale
            .pick("数据源请求超时", "Source request timed out")
            .into();
        let (_, out) = self.handle_source_error(
            active_source,
            plugin_id,
            request_id,
            SourceError {
                message: msg,
                kind: SourceErrorKind::Network,
                focus_field: None,
            },
        );
        out
    }

    pub fn browse_source(
        &mut self,
        active_source: &mut ActiveSource,
        params: SourceBrowseParams<'_>,
        now: Instant,
    ) -> (bool, PluginBatchOutcome) {
        let SourceBrowseParams {
            plugin_id,
            source_id,
            folder_id,
            page,
            query,
        } = params;
        let mut out = PluginBatchOutcome::default();
        let same_location = matches!(&*active_source, ActiveSource::Plugin(ps)
            if ps.matches_browse(plugin_id, source_id, folder_id.as_deref(), page.as_deref()));
        let append = page.is_some();
        if append && !same_location {
            return (false, out);
        }
        if self.safe_mode {
            out.push_toast(
                self.locale.pick(
                    "安全模式下插件数据源不可用",
                    "Plugin media sources are unavailable in Safe Mode",
                ),
                false,
            );
            return (false, out);
        }
        if let Some(message) = self.source_api_error(plugin_id) {
            out.push_toast(message, true);
            return (false, out);
        }
        let media_source = self.source_meta(plugin_id, source_id);

        // Clicking a static summary entry (or manifest-declared source) of a Dormant/Loading
        // plugin wakes it on demand via `activate_plugin` + `ScopedPendingIntent`.
        let summary_fallback = if media_source.is_none() {
            self.find_source_summary(plugin_id, source_id)
                .map(|summary| summary.display_name.clone())
        } else {
            None
        };
        let needs_lazy_wake = !self.window.is_ready(plugin_id)
            || (media_source.is_none() && summary_fallback.is_some());
        if needs_lazy_wake
            && self.can_lazy_wake_media_source(plugin_id)
            && (media_source.is_some() || summary_fallback.is_some())
        {
            let has_live_descriptor = media_source.is_some();
            let meta = media_source.unwrap_or_else(|| SourceMeta {
                plugin_id: plugin_id.to_owned(),
                plugin_name: self.display_name(plugin_id),
                source_id: source_id.to_owned(),
                source_name: summary_fallback.unwrap_or_else(|| source_id.to_owned()),
                supports_search: false,
                auth_command_id: None,
            });
            if let Err(error) = self.enqueue_pending_intent_for_plugin(
                &meta.plugin_id,
                PendingIntentKind::BrowseSource {
                    source_id: source_id.to_owned(),
                    folder_id: folder_id.clone(),
                    page,
                    query: query.clone(),
                },
                now,
            ) {
                self.push_rejected_toast(
                    &mut out,
                    "目录请求未能提交",
                    "Browse request rejected",
                    error,
                );
                return (false, out);
            }
            if !same_location {
                out.merge(self.browse.close_view(&self.window, active_source));
            }
            out.domain.catalog_changed = true;
            out.domain.catalog_pagination = append;
            if same_location && let ActiveSource::Plugin(ps) = active_source {
                if has_live_descriptor {
                    meta.apply_to(ps);
                }
                ps.loading = true;
                ps.error = None;
            } else {
                *active_source =
                    ActiveSource::Plugin(Box::new(meta.into_loading_view(folder_id, query)));
            }
            return (true, out);
        }

        let Some(meta) = media_source else {
            out.merge(self.cancel_requests_for(active_source, Some(plugin_id), Some(source_id)));
            out.push_toast(
                self.locale.pick(
                    "该插件数据源未启用或不可用",
                    "This plugin source is disabled or unavailable",
                ),
                false,
            );
            return (false, out);
        };
        match self.issue_browse(
            active_source,
            meta,
            same_location,
            folder_id.as_deref(),
            page.as_deref(),
            query.as_deref(),
        ) {
            Ok(issued) => (true, issued),
            Err(error) => {
                log::warn!("browse request rejected for {plugin_id}: {error:?}");
                self.push_rejected_toast(
                    &mut out,
                    "目录请求未能提交",
                    "Browse request rejected",
                    error,
                );
                (false, out)
            }
        }
    }

    pub(super) fn source_meta(&self, plugin_id: &str, source_id: &str) -> Option<SourceMeta> {
        self.window
            .media_sources()
            .into_iter()
            .find(|(pid, _, s)| *pid == plugin_id && s.id == source_id)
            .map(|(pid, pname, s)| SourceMeta {
                plugin_id: pid.to_owned(),
                plugin_name: pname.to_owned(),
                source_id: source_id.to_owned(),
                source_name: s.name.clone(),
                supports_search: s.supports_search,
                auth_command_id: s.auth_command_id.clone(),
            })
    }

    /// The host must accept the new request before it can replace an existing listing.
    pub(super) fn issue_browse(
        &mut self,
        active_source: &mut ActiveSource,
        meta: SourceMeta,
        same_location: bool,
        folder_id: Option<&str>,
        page: Option<&str>,
        query: Option<&str>,
    ) -> Result<PluginBatchOutcome, ErrorCode> {
        let pid = &meta.plugin_id;
        let mut out = PluginBatchOutcome::default();
        let append = page.is_some();
        let query = query.and_then(|q| remote_search_query(meta.supports_search, q));
        let req_id = if let Some(cursor) = page {
            let (_, view) = self
                .browse
                .view
                .as_ref()
                .filter(|(owner, _)| owner == pid)
                .ok_or(ErrorCode::StaleHandle)?;
            self.window.next_page(pid, *view, cursor)?
        } else {
            let filters = if same_location {
                self.browse.filter_values.clone()
            } else {
                BTreeMap::new()
            };
            let target = build_browse_target(
                &meta.source_id,
                folder_id.map(str::to_owned),
                query.clone(),
                filters,
            );
            let (view, req_id) = self.window.browse(pid, target)?;
            out = if same_location {
                self.browse
                    .close_view_keeping_pages(&self.window, active_source)
            } else {
                self.browse.close_view(&self.window, active_source)
            };
            self.browse.view = Some((pid.clone(), view));
            req_id
        };
        self.cancel_pending_browse_intents(None, None);
        out.domain.catalog_changed = true;
        out.domain.catalog_pagination = append;
        self.browse.pending_browse = Some(PendingBrowseRequest {
            req_id,
            plugin_id: pid.clone(),
            source_id: meta.source_id.clone(),
            append,
        });
        out.effects.push(PluginSideEffect::ScheduleBrowseTimeout {
            plugin_id: pid.clone(),
            request_id: req_id,
            timeout: SOURCE_TIMEOUT,
        });
        if same_location && let ActiveSource::Plugin(ps) = active_source {
            meta.apply_to(ps);
            ps.loading = true;
            ps.error = None;
            if !append {
                ps.remote_search_query = query;
            }
        } else {
            *active_source = ActiveSource::Plugin(Box::new(
                meta.into_loading_view(folder_id.map(str::to_owned), query),
            ));
        }
        Ok(out)
    }

    pub fn resolve_entry<P: SessionPort>(
        &mut self,
        ctx: PluginContext<'_, P>,
        params: ResolveEntryParams<'_>,
        now: Instant,
    ) -> PluginBatchOutcome {
        self.resolve_source_item(ctx, params, None, None, now)
    }

    pub(crate) fn resolve_source_item<P: SessionPort>(
        &mut self,
        mut ctx: PluginContext<'_, P>,
        params: ResolveEntryParams<'_>,
        row: Option<Box<MediaUri>>,
        start: Option<PlaybackStart>,
        now: Instant,
    ) -> PluginBatchOutcome {
        let mut intent = ResolveIntent::new(start);
        let sid = params.source_id;
        let row_id = match row.as_deref() {
            Some(MediaUri::Plugin {
                plugin_id,
                source_id,
                entry_id,
            }) if plugin_id == params.plugin_id && source_id == sid => entry_id.as_str(),
            Some(_) => return PluginBatchOutcome::default(),
            None => params.entry_id,
        };
        let mut folder = None;
        let mut details = None;
        if let ActiveSource::Plugin(ps) = &*ctx.active_source
            && ps.plugin_id == params.plugin_id
            && ps.source_id == sid
        {
            folder = ps.folder_id.clone();
            if let Some(entry) = self.source_entry_for_plugin(params.plugin_id, sid, row_id) {
                // A directory row is never authority to redirect a stable media URI.
                if !entry.is_playable() || entry.playback_id() != params.entry_id {
                    let mut out = PluginBatchOutcome::default();
                    out.push_toast(
                        self.locale
                            .pick("播放项不可用", "Playback item unavailable"),
                        true,
                    );
                    return out;
                }
                let snapshot = self
                    .pages()
                    .first()
                    .and_then(|page| page.page.revision.as_deref());
                let item = super::sources::page_playlist_entry(entry, sid, snapshot);
                intent.entry_variants = item.variants;
                details = item.details.map(Box::new);
            }
        }
        intent.origin = super::PlaybackOrigin::Selection {
            visit: None,
            row,
            details,
        };
        self.resolve_in_folder_with_intent(&mut ctx, params, folder, intent, now)
    }

    pub(crate) fn resolve_in_folder_with_intent<P: SessionPort>(
        &mut self,
        ctx: &mut PluginContext<'_, P>,
        params: ResolveEntryParams<'_>,
        folder_id: Option<String>,
        mut intent: ResolveIntent,
        now: Instant,
    ) -> PluginBatchOutcome {
        let _ = self.cancel_playback_group_with_player(ctx.player);
        let ResolveEntryParams {
            plugin_id,
            source_id,
            entry_id,
            title,
            variant,
        } = params;
        let mut out = PluginBatchOutcome::default();
        if let Some(message) = self.source_api_error(plugin_id) {
            out.push_toast(message, true);
            out.effects.push(PluginSideEffect::MediaLoadCancelled);
            return out;
        }
        if !validate_resolve_args(source_id, entry_id, variant.as_deref())
            || matches!(intent.start, Some(PlaybackStart::At { seconds }) if !ScopedStart::valid_position(seconds))
        {
            log::warn!("resolve precheck rejected for {plugin_id}: InvalidArgument");
            self.push_rejected_toast(
                &mut out,
                "解析请求未能提交",
                "Resolve request rejected",
                ErrorCode::InvalidArgument,
            );
            out.effects.push(PluginSideEffect::MediaLoadCancelled);
            return out;
        }
        if let Some(PlaybackStart::At { seconds }) = intent.start
            && intent.expected_entry.is_none()
            && matches!(
                intent.origin,
                super::PlaybackOrigin::Standalone
                    | super::PlaybackOrigin::Selection { row: None, .. }
            )
            && ctx.player.is_loaded()
            && ctx.player.has_scoped_stream()
            && matches!(ctx.player.current_media_uri(), Some(MediaUri::Plugin { plugin_id: ref p, source_id: ref s, entry_id: ref e })
                if p == plugin_id && s == source_id && e == entry_id)
        {
            let state = ctx.player.state();
            if !self.current_stream_owned_by(plugin_id, source_id)
                || state.is_live
                || ctx.player.seekable() != Some(true)
                || (state.duration > 0. && seconds > state.duration)
                || ctx.player.execute(Command::SeekAbsolute(seconds)).is_err()
            {
                out.push_toast(
                    self.locale
                        .pick("无法定位到指定时间", "Cannot seek to that position"),
                    true,
                );
            } else {
                if self.notify_seek_advanced() {
                    out.effects.push(PluginSideEffect::MediaLoadCancelled);
                }
                out.domain.playback_changed = true;
            }
            return out;
        }
        if matches!(intent.origin, super::PlaybackOrigin::Standalone)
            && intent.entry_variants.is_empty()
            && matches!(&*ctx.active_source, ActiveSource::Plugin(ps)
                if ps.plugin_id == plugin_id && ps.source_id == source_id && ps.folder_id == folder_id)
            && let Some(entry) = self.source_entry_for_plugin(plugin_id, source_id, entry_id)
        {
            intent.entry_variants.clone_from(&entry.variants);
        }
        if !self.window.is_ready(plugin_id) && self.can_lazy_wake_media_source(plugin_id) {
            if !self.prepare_resolve_media(ctx, &mut out, intent.switching()) {
                out.effects.push(PluginSideEffect::MediaLoadCancelled);
                return out;
            }
            let awaiting_handoff = intent.awaiting_handoff();
            if let Err(error) = self.enqueue_pending_intent_for_plugin(
                plugin_id,
                PendingIntentKind::ResolveEntry {
                    intent: Box::new(intent),
                    source_id: source_id.to_owned(),
                    folder_id,
                    entry_id: entry_id.to_owned(),
                    title,
                    variant,
                },
                now,
            ) {
                self.push_rejected_toast(
                    &mut out,
                    "解析请求未能提交",
                    "Resolve request rejected",
                    error,
                );
                out.effects.push(PluginSideEffect::MediaLoadCancelled);
                out.domain.playback_changed = true;
                return out;
            }
            if !awaiting_handoff {
                out.effects.push(PluginSideEffect::MediaResolveStarted);
            }
            out.domain.playback_changed = true;
            return out;
        }
        if let Err(error) = self
            .window
            .precheck_capability(plugin_id, Capability::MediaSource)
        {
            if let Some(action) = self.source_setup_action(plugin_id) {
                let name = self.display_name(plugin_id);
                let settings = self.locale.pick("设置 → 插件", "Settings → Plugins");
                out.push_toast(format!("{action} · {name} · {settings}"), true);
            } else {
                log::warn!("resolve precheck rejected for {plugin_id}: {error:?}");
                self.push_rejected_toast(
                    &mut out,
                    "解析请求未能提交",
                    "Resolve request rejected",
                    error,
                );
            }
            out.effects.push(PluginSideEffect::MediaLoadCancelled);
            return out;
        }
        if !self.prepare_resolve_media(ctx, &mut out, intent.switching()) {
            out.effects.push(PluginSideEffect::MediaLoadCancelled);
            return out;
        }
        out.merge(self.dispatch_ready_resolve_entry(
            ResolveEntryParams {
                plugin_id,
                source_id,
                entry_id,
                title,
                variant,
            },
            folder_id,
            intent,
            now,
        ));
        out
    }

    pub(super) fn dispatch_ready_resolve_entry(
        &mut self,
        params: ResolveEntryParams<'_>,
        folder_id: Option<String>,
        intent: ResolveIntent,
        now: Instant,
    ) -> PluginBatchOutcome {
        let ResolveEntryParams {
            plugin_id,
            source_id,
            entry_id,
            title,
            variant,
        } = params;
        let mut out = PluginBatchOutcome::default();
        match self.window.resolve(
            plugin_id,
            source_id,
            folder_id.clone(),
            entry_id,
            variant.clone(),
            intent.switching(),
        ) {
            Ok(req_id) => {
                self.record_pending_resolve(
                    &mut out,
                    PendingResolveRequest {
                        req_id,
                        after_step: None,
                        deadline: now + SOURCE_TIMEOUT,
                        plugin_id: plugin_id.to_owned(),
                        source_id: source_id.to_owned(),
                        entry_id: entry_id.to_owned(),
                        title,
                        folder_id,
                        intent,
                        variant,
                        binding: self
                            .list()
                            .iter()
                            .find(|p| p.id == plugin_id)
                            .and_then(|p| p.binding.clone()),
                    },
                );
            }
            Err(error) => {
                log::warn!("resolve request rejected for {plugin_id}: {error:?}");
                self.push_rejected_toast(
                    &mut out,
                    "解析请求未能提交",
                    "Resolve request rejected",
                    error,
                );
                out.effects.push(PluginSideEffect::MediaLoadCancelled);
                out.domain.playback_changed = true;
            }
        }
        out
    }

    fn current_stream_owned_by(&self, plugin_id: &str, source_id: &str) -> bool {
        self.stream.current_binding().is_some_and(|binding| {
            self.stream_sources_authorized(
                binding,
                plugin_id,
                source_id,
                self.active_stream_meta()
                    .and_then(|meta| meta.resolved_child.as_ref()),
            )
        })
    }

    pub(super) fn resolve_sources_authorized(&self, request: &PendingResolveRequest) -> bool {
        request.binding.as_ref().is_some_and(|binding| {
            self.stream_sources_authorized(
                binding,
                &request.plugin_id,
                &request.source_id,
                request.intent.expected_entry.as_ref(),
            )
        })
    }

    pub(super) fn source_authorized(
        &self,
        binding: &iris_plugin_host::Binding,
        plugin_id: &str,
        source_id: &str,
    ) -> bool {
        self.stream_sources_authorized(binding, plugin_id, source_id, None)
    }

    fn stream_sources_authorized(
        &self,
        binding: &iris_plugin_host::Binding,
        plugin_id: &str,
        source_id: &str,
        actual: Option<&(String, String)>,
    ) -> bool {
        use super::dispatch::owns_media_source;

        if !binding.is_live()
            || binding.installed.plugin_id != plugin_id
            || self.plugin_identity(plugin_id)
                != Some((&binding.installed.installation_id, binding.installed.digest))
            || self
                .window
                .precheck_capability(plugin_id, Capability::MediaSource)
                .is_err()
        {
            return false;
        }
        let sources = self.window.media_sources();
        owns_media_source(&sources, plugin_id, source_id)
            && actual.is_none_or(|(source, _)| {
                source == source_id || owns_media_source(&sources, plugin_id, source)
            })
    }

    pub(super) fn reconcile_playback_sources<P: SessionPort>(
        &mut self,
        ctx: &mut PluginContext<'_, P>,
        now: Instant,
    ) -> PluginBatchOutcome {
        // New tickets can still be waiting for a lazy provider's first SetSources.
        // Admission checks those once resolved. Recheck every known stable target
        // here, including a child discovered after its source removal was requested.
        let withdrawn = |request: &PendingResolveRequest| {
            request.intent.expected_entry.is_some() && !self.resolve_sources_authorized(request)
        };
        if self
            .stream
            .opening
            .as_ref()
            .is_some_and(|opening| withdrawn(&opening.request))
            || (self.active_stream_meta().is_some()
                && matches!(ctx.player.current_media_uri(), Some(MediaUri::Plugin { plugin_id, source_id, .. })
                    if !self.current_stream_owned_by(&plugin_id, &source_id)))
        {
            return self.stop_active_playback_ref(ctx, now);
        }
        let mut out = PluginBatchOutcome::default();
        if self.browse.pending_resolve.as_ref().is_some_and(withdrawn) && self.cancel_resolve_load()
        {
            out.effects.push(PluginSideEffect::MediaLoadCancelled);
            out.domain.playback_changed = true;
        }
        out
    }

    pub(crate) fn switchable_stream<P: SessionPort>(
        &self,
        player: &P,
    ) -> Option<&super::ActiveStreamMeta> {
        let meta = self.stream.active_stream_meta.as_ref()?;
        let MediaUri::Plugin {
            plugin_id,
            source_id,
            entry_id,
        } = player.current_media_uri()?
        else {
            return None;
        };
        let state = player.state();
        (!self.has_pending_resolve()
            && !state.ended
            && state.seek_status == SeekStatus::Settled
            && player.is_loaded()
            && player.has_scoped_stream()
            && (state.is_live || ScopedStart::valid_position(state.time_pos))
            && meta.matches_source(Some(&plugin_id), Some(&source_id))
            && meta.entry_id.as_ref() == Some(&entry_id)
            && meta
                .variants
                .iter()
                .any(|variant| Some(&variant.id) != meta.active_variant.as_ref())
            && self.current_stream_owned_by(&plugin_id, &source_id))
        .then_some(meta)
    }

    pub fn switch_stream_variant<P: SessionPort>(
        &mut self,
        mut ctx: PluginContext<'_, P>,
        variant_id: &str,
        now: Instant,
    ) -> Option<PluginBatchOutcome> {
        let meta = self.switchable_stream(ctx.player)?;
        if meta.active_variant.as_deref() == Some(variant_id)
            || !meta.variants.iter().any(|variant| variant.id == variant_id)
        {
            return None;
        }
        let plugin_id = meta.plugin_id.clone()?;
        let source_id = meta.source_id.clone()?;
        let entry_id = meta.entry_id.clone()?;
        let intent = ResolveIntent {
            origin: super::PlaybackOrigin::Switch {
                previous: meta.details.clone().map(Box::new),
                handoff: None,
            },
            expected_entry: Some(
                meta.resolved_child
                    .clone()
                    .unwrap_or_else(|| (source_id.clone(), entry_id.clone())),
            ),
            entry_variants: meta.variants.clone(),
            start: None,
        };
        let title = ctx.player.current_title().map(str::to_owned);
        Some(self.resolve_in_folder_with_intent(
            &mut ctx,
            ResolveEntryParams {
                plugin_id: &plugin_id,
                source_id: &source_id,
                entry_id: &entry_id,
                title,
                variant: Some(variant_id.to_owned()),
            },
            meta.folder_id.clone(),
            intent,
            now,
        ))
    }

    pub(super) fn remember_failed_resolve(&mut self, mut request: PendingResolveRequest) {
        // A retry re-resolves the original ticket, never a retained stream.
        request.after_step = None;
        // A private URL has no stable, independently authorized source/entry to re-resolve.
        self.stream.retry = self
            .resolve_sources_authorized(&request)
            .then(|| Box::new(request));
    }

    pub fn retry_stream_request(&self) -> Option<Id> {
        self.stream.retry.as_ref().map(|request| request.req_id)
    }

    pub fn can_retry_stream(&self) -> bool {
        self.stream
            .retry
            .as_ref()
            .is_some_and(|request| self.resolve_sources_authorized(request))
    }

    pub(crate) fn retry_stream<P: SessionPort>(
        &mut self,
        mut ctx: PluginContext<'_, P>,
        now: Instant,
    ) -> Option<PluginBatchOutcome> {
        if !self.can_retry_stream() {
            self.stream.retry = None;
            return None;
        }
        let request = self.stream.retry.take()?;
        Some(self.resolve_in_folder_with_intent(
            &mut ctx,
            ResolveEntryParams {
                plugin_id: &request.plugin_id,
                source_id: &request.source_id,
                entry_id: &request.entry_id,
                title: request.title,
                variant: request.variant,
            },
            request.folder_id,
            request.intent,
            now,
        ))
    }

    pub fn playlist_revision(&self) -> u64 {
        self.stream.playlist_revision
    }

    pub(crate) fn playlist_shuffle(&self) -> &crate::state_util::ShufflePlan {
        &self.stream.playlist_shuffle
    }

    /// A queue interruption retains the exact anchor, including the occurrence
    /// when two rows refer to the same movie or episode.
    pub fn playlist_position(&self, current: Option<&MediaUri>) -> Option<(&str, usize)> {
        let binding = self
            .stream
            .playlist_binding
            .as_ref()
            .filter(|b| b.is_live())?;
        let pid = binding.installed.plugin_id.as_str();
        if current.is_some() && current != self.stream.playlist_anchor.as_ref() {
            return None;
        }
        let index = find_plugin_playlist_index_any(
            &self.stream.playlist,
            pid,
            if current.is_some() {
                Some(pid)
            } else {
                self.stream.stream_plugin.as_deref()
            },
            self.stream.playlist_current,
            current,
        )?;
        Some((pid, index))
    }

    fn playable_occurrence(&self, index: usize) -> Option<&iris_api::v2::source::PlaylistEntry> {
        let binding = self.stream.playlist_binding.as_ref()?;
        let item = self.stream.playlist.get(index)?;
        (self.source_authorized(binding, &binding.installed.plugin_id, &item.source_id)
            && item
                .details
                .as_ref()
                .is_none_or(|d| d.unavailable_reason.is_none())
            && validate_resolve_args(&item.source_id, &item.entry_id, None))
        .then_some(item)
    }

    fn playlist_step(
        &self,
        current: Option<&MediaUri>,
        delta: isize,
        wrap: bool,
        shuffle: bool,
    ) -> Option<(IndexedStep, crate::state_util::ShufflePlan)> {
        let (_, index) = self.playlist_position(current)?;
        let mut plan = self.stream.playlist_shuffle.clone();
        let step = plan.step(
            self.stream.playlist.len(),
            Some(index),
            delta,
            wrap,
            shuffle,
        );
        Some((step, plan))
    }

    pub fn can_step_playlist(
        &self,
        current: Option<&MediaUri>,
        delta: isize,
        shuffle: bool,
    ) -> bool {
        self.playlist_step_target(current, delta, shuffle, None)
            .is_some()
    }

    // Manual navigation wraps. A replay opens a row only when returning
    // from a cut-in, where the playing item is no longer the anchor.
    pub(crate) fn playlist_step_target(
        &self,
        current: Option<&MediaUri>,
        delta: isize,
        shuffle: bool,
        return_index: Option<usize>,
    ) -> Option<usize> {
        let (step, _) = self.playlist_step(current, delta, true, shuffle)?;
        let target = match step {
            IndexedStep::Open(target) => target,
            IndexedStep::Replay => return_index?,
            IndexedStep::End => return None,
        };
        self.playable_occurrence(target).map(|_| target)
    }

    pub(crate) fn resolve_playlist_occurrence<P: SessionPort>(
        &mut self,
        ctx: PluginContext<'_, P>,
        index: usize,
        now: Instant,
    ) -> PluginBatchOutcome {
        self.resolve_occurrence(ctx, index, self.stream.playlist_shuffle.clone(), now)
    }

    fn resolve_occurrence<P: SessionPort>(
        &mut self,
        mut ctx: PluginContext<'_, P>,
        index: usize,
        shuffle: crate::state_util::ShufflePlan,
        now: Instant,
    ) -> PluginBatchOutcome {
        let Some(item) = self.playable_occurrence(index).cloned() else {
            let mut out = PluginBatchOutcome::default();
            out.push_toast(
                self.locale
                    .pick("播放项不可用", "Playback item unavailable"),
                true,
            );
            return out;
        };
        let Some(binding) = self.stream.playlist_binding.clone() else {
            return PluginBatchOutcome::default();
        };
        let intent = ResolveIntent {
            origin: super::PlaybackOrigin::Occurrence {
                revision: self.playlist_revision(),
                index,
                shuffle,
            },
            start: self.stream.playlist_start,
            entry_variants: item.variants,
            ..Default::default()
        };
        self.resolve_in_folder_with_intent(
            &mut ctx,
            ResolveEntryParams {
                plugin_id: &binding.installed.plugin_id,
                source_id: &item.source_id,
                entry_id: &item.entry_id,
                title: Some(item.title),
                variant: None,
            },
            self.stream.playlist_folder.clone(),
            intent,
            now,
        )
    }

    pub(super) fn resolve_playback_group<P: SessionPort>(
        &mut self,
        ctx: &mut PluginContext<'_, P>,
        group: super::catalog_visits::PlaybackGroup,
        now: Instant,
    ) -> PluginBatchOutcome {
        let Some(item) = group.entries.get(group.index).cloned() else {
            return PluginBatchOutcome::default();
        };
        if !self.group_provider_live(&group.plugin_id, &group.selected, group.provider_digest)
            || item.source_id != group.selected.source_id
            || item
                .details
                .as_ref()
                .is_some_and(|d| d.unavailable_reason.is_some())
        {
            let mut out = PluginBatchOutcome::default();
            out.push_toast(
                self.locale
                    .pick("播放来源已更改", "Playback source has changed"),
                true,
            );
            return out;
        }
        let plugin = group.plugin_id.clone();
        let folder = group.folder_id.clone();
        let intent = ResolveIntent {
            start: group.start,
            entry_variants: item.variants,
            origin: super::PlaybackOrigin::Group(Box::new(group)),
            ..Default::default()
        };
        self.resolve_in_folder_with_intent(
            ctx,
            ResolveEntryParams {
                plugin_id: &plugin,
                source_id: &item.source_id,
                entry_id: &item.entry_id,
                title: Some(item.title),
                variant: None,
            },
            folder,
            intent,
            now,
        )
    }

    pub fn step_playlist<P: SessionPort>(
        &mut self,
        ctx: PluginContext<'_, P>,
        current: Option<&MediaUri>,
        delta: isize,
        wrap: bool,
        shuffle: bool,
        now: Instant,
    ) -> Option<PluginPlaylistStep> {
        let (step, plan) = self.playlist_step(current, delta, wrap, shuffle)?;
        let out = match step {
            IndexedStep::Replay => return Some(PluginPlaylistStep::ReplayCurrent),
            IndexedStep::End => {
                let mut out = PluginBatchOutcome::default();
                out.push_toast(
                    self.locale
                        .pick("已播完插件播放列表", "Reached end of plugin playlist"),
                    false,
                );
                out
            }
            IndexedStep::Open(target) => self.resolve_occurrence(ctx, target, plan, now),
        };
        Some(PluginPlaylistStep::Outcome(out))
    }

    pub fn open_user_url<P: SessionPort>(
        &mut self,
        mut ctx: PluginContext<'_, P>,
        url: &str,
        selected: &str,
        now: Instant,
    ) -> (OpenUrlOutcome, PluginBatchOutcome) {
        let mut out = PluginBatchOutcome::default();
        let chosen = match select_url_resolver(&self.window, url, selected, self.locale) {
            Ok(chosen) => chosen,
            Err(validation) => return (validation, out),
        };
        let Some((plugin, parsed_url)) = chosen else {
            return (
                OpenUrlOutcome::OpenDirect {
                    url: url.to_owned(),
                },
                out,
            );
        };
        if !self.prepare_resolve_media(&mut ctx, &mut out, false) {
            return (
                OpenUrlOutcome::ValidationError(
                    self.locale
                        .pick("媒体切换暂未完成", "Media switch incomplete")
                        .into(),
                ),
                out,
            );
        }
        if !self.window.is_ready(&plugin) {
            if let Err(error) = self.enqueue_pending_intent_for_plugin(
                &plugin,
                PendingIntentKind::ResolveUrl { url: parsed_url },
                now,
            ) {
                return (
                    OpenUrlOutcome::ValidationError(self.format_rejected(
                        "解析请求未能提交",
                        "Resolve request rejected",
                        error,
                    )),
                    out,
                );
            }
            out.effects.push(PluginSideEffect::MediaResolveStarted);
            out.domain.playback_changed = true;
            return (OpenUrlOutcome::ResolvedByPlugin, out);
        }
        match self.dispatch_ready_resolve_url_checked(&plugin, &parsed_url, now) {
            Ok(dispatch_out) => {
                out.merge(dispatch_out);
                (OpenUrlOutcome::ResolvedByPlugin, out)
            }
            Err(error) => (
                OpenUrlOutcome::ValidationError(self.format_rejected(
                    "解析请求未能提交",
                    "Resolve request rejected",
                    error,
                )),
                out,
            ),
        }
    }

    pub(super) fn dispatch_ready_resolve_url(
        &mut self,
        plugin: &str,
        parsed_url: &str,
        now: Instant,
    ) -> PluginBatchOutcome {
        match self.dispatch_ready_resolve_url_checked(plugin, parsed_url, now) {
            Ok(out) => out,
            Err(error) => {
                let mut out = PluginBatchOutcome::default();
                self.push_rejected_toast(
                    &mut out,
                    "解析请求未能提交",
                    "Resolve request rejected",
                    error,
                );
                out.effects.push(PluginSideEffect::MediaLoadCancelled);
                out.domain.playback_changed = true;
                out
            }
        }
    }

    fn dispatch_ready_resolve_url_checked(
        &mut self,
        plugin: &str,
        parsed_url: &str,
        now: Instant,
    ) -> Result<PluginBatchOutcome, ErrorCode> {
        let mut out = PluginBatchOutcome::default();
        match self.window.resolve_url(plugin, parsed_url) {
            Ok(req_id) => {
                self.record_pending_resolve(
                    &mut out,
                    PendingResolveRequest {
                        req_id,
                        after_step: None,
                        deadline: now + SOURCE_TIMEOUT,
                        plugin_id: plugin.to_owned(),
                        source_id: String::new(),
                        entry_id: String::new(),
                        title: None,
                        folder_id: None,
                        variant: None,
                        binding: None,
                        intent: ResolveIntent::default(),
                    },
                );
                Ok(out)
            }
            Err(error) => {
                log::warn!("resolve_url failed for {plugin}: {error:?}");
                Err(error)
            }
        }
    }

    pub(super) fn stop_active_playback_ref<P: SessionPort>(
        &mut self,
        ctx: &mut PluginContext<'_, P>,
        now: Instant,
    ) -> PluginBatchOutcome {
        let mut out = PluginBatchOutcome::default();
        let _ = self.cancel_playback_group_with_player(ctx.player);
        self.stream.clear_playlist();
        if self.cancel_resolve_load() {
            out.effects.push(PluginSideEffect::MediaLoadCancelled);
        }
        self.save_player_progress_sync(ctx);
        if let Err(err) = ctx.player.stop() {
            log::warn!("stop playback command failed: {err:#}");
        }
        let (_, adv_out) = self.advance_media(ctx.player);
        out.merge(adv_out);
        self.window.clear_active_stream();
        self.stream.scoped_released = false;
        self.bind_current_file(ctx.player, ctx.settings);
        out.domain.stream_meta_cleared = true;
        out.domain.playback_changed = true;
        out.playback_mutation = Some(PluginPlaybackMutation::Stopped);
        out.claimed_playback = false;
        out.effects.push(PluginSideEffect::PlaybackStopped);
        let closed = self.window.broadcast(iris_api::v2::HostEvent::MediaClosed {
            generation: self.window.generation(),
        });
        out.merge(self.apply_poll_report(ctx, closed, now));
        out
    }

    // Retiring a provider invalidates its directory and pending requests.
    // Only an explicit stop (including a validated peer receipt) owns playback.
    pub(super) fn retire_source(
        &mut self,
        active_source: &mut ActiveSource,
        pid: Option<&str>,
        sid: Option<&str>,
    ) -> PluginBatchOutcome {
        let mut out = self.cancel_requests_for(active_source, pid, sid);
        self.browse.evict_last_seen(pid, sid);
        if matches!(
            &*active_source,
            ActiveSource::Plugin(ps)
                if pid.is_none_or(|p| p == ps.plugin_id) && sid.is_none_or(|s| s == ps.source_id)
        ) {
            *active_source = ActiveSource::Local;
            out.domain.catalog_changed = true;
        }
        out
    }

    pub fn cleanup_playback<P: SessionPort>(
        &mut self,
        ctx: &mut PluginContext<'_, P>,
        pid: Option<&str>,
        sid: Option<&str>,
        now: Instant,
    ) -> PluginBatchOutcome {
        let mut out = self.retire_source(ctx.active_source, pid, sid);
        let uri_matches = matches!(
            ctx.player.current_media_uri(),
            Some(MediaUri::Plugin {
                plugin_id,
                source_id,
                ..
            }) if pid.is_none_or(|p| p == plugin_id) && sid.is_none_or(|s| s == source_id)
        );
        let meta_matches = self.stream.active_stream_meta.as_ref().is_some_and(|meta| {
            meta.matches_source(pid, None)
                && super::sources::uses_source(
                    meta.source_id.as_deref(),
                    meta.resolved_child.as_ref(),
                    sid,
                )
        });
        let opening_matches = self
            .stream
            .opening
            .as_ref()
            .is_some_and(|opening| opening.request.uses_source(pid, sid));
        // A disabled URL resolver may already have lost its host admission
        // and metadata while the player still holds its scoped transport.
        // A retained playlist alone never owns a different, local cut-in.
        let owner_matches = sid.is_none()
            && (self.window.has_active_stream_for(pid)
                || (ctx.player.has_scoped_stream()
                    && self
                        .stream
                        .stream_plugin
                        .as_deref()
                        .is_some_and(|owner| pid.is_none_or(|id| id == owner))));
        if uri_matches || meta_matches || opening_matches || owner_matches {
            out.merge(self.stop_active_playback_ref(ctx, now));
        }
        if self
            .stream
            .playlist_binding
            .as_ref()
            .is_some_and(|b| pid.is_none_or(|p| b.installed.plugin_id == p))
            && sid.is_none_or(|id| self.stream.playlist.iter().any(|item| item.source_id == id))
        {
            self.stream.clear_playlist();
        }
        out
    }
}
