//! Source browse/resolve, playlist & variant switching, URL resolution, and
//! stream playback cleanup on [`super::PluginController`].

use std::collections::BTreeMap;
use std::time::Instant;

use iris_api::v2::{Capability, ErrorCode, Id, SourceErrorKind};
use iris_core::media_uri::MediaUri;
use iris_plugin_host::{PluginStatus, SourceError};

use super::PluginController;
use super::lifecycle::PendingIntentKind;
use super::ports::{
    OpenUrlOutcome, PluginBatchOutcome, PluginContext, PluginPlaybackMutation, PluginSideEffect,
    SessionPort,
};
use super::sources::{
    ActiveSource, PendingBrowseRequest, PendingResolveRequest, PendingSourceErrorTarget,
    PluginSourceView, SOURCE_TIMEOUT, build_browse_target, find_plugin_playlist_index,
    find_plugin_playlist_index_any, remote_search_query, save_player_progress_sync,
    select_url_resolver, validate_resolve_args,
};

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

struct SourceMeta {
    plugin_id: String,
    plugin_name: String,
    source_id: String,
    source_name: String,
    supports_search: bool,
    auth_command_id: Option<String>,
}

impl SourceMeta {
    fn apply_to(self, ps: &mut PluginSourceView) {
        ps.plugin_name = self.plugin_name;
        if ps.source_name != self.source_name {
            if ps.folder_id.is_none() || ps.folder_id.as_deref() == Some("/") {
                ps.title = self.source_name.clone();
            }
            ps.source_name = self.source_name;
        }
        ps.supports_search = self.supports_search;
        ps.auth_command_id = self.auth_command_id;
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
    ) -> bool {
        if self.cancel_resolve_load() {
            out.effects.push(PluginSideEffect::MediaLoadCancelled);
        }
        save_player_progress_sync(
            ctx.player,
            ctx.store,
            ctx.settings.resume_playback,
            self.stream.scoped_released,
            ctx.settings.privacy_mode,
        );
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
        self.browse.pending_resolve = Some(pending);
        out.effects.push(PluginSideEffect::MediaResolveStarted);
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
        let Some(target) = self.browse.take_error(active_source, plugin_id, request_id) else {
            return (false, out);
        };
        let toast_message = error.message.clone();
        match target {
            PendingSourceErrorTarget::Resolve => {
                out.effects.push(PluginSideEffect::MediaLoadCancelled);
                out.domain.playback_changed = true;
            }
            PendingSourceErrorTarget::Browse { source_id, append } => {
                self.browse.mark_source_failed(plugin_id, &source_id);
                if let ActiveSource::Plugin(ps) = active_source
                    && ps.plugin_id == plugin_id
                    && ps.source_id == source_id
                {
                    ps.error = Some(error);
                    ps.next_page = None;
                    let has_last_seen = self.browse.restore_last_seen(
                        plugin_id,
                        &source_id,
                        ps.folder_id.as_deref(),
                    );
                    ps.stale_listing = has_last_seen;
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
        let _ = self.window.cancel_request(plugin_id, request_id);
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
        let media_source = self
            .window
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
            });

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
            let same_location = matches!(
                &*active_source,
                ActiveSource::Plugin(ps)
                    if ps.plugin_id == meta.plugin_id
                        && ps.source_id == source_id
                        && ps.folder_id == folder_id
            );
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
                self.retain_only_browse_intent_for(&meta.plugin_id);
                out.merge(self.browse.close_view(&self.window, active_source));
            }
            out.domain.catalog_changed = true;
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
        let pid = meta.plugin_id.clone();
        let same_location = matches!(
            &*active_source,
            ActiveSource::Plugin(ps)
                if ps.plugin_id == pid && ps.source_id == source_id && ps.folder_id == folder_id
        );
        let append = page.is_some() && same_location;
        let (preserved_filters, filters) = if same_location {
            (
                self.browse.source_filters.clone(),
                self.browse.filter_values.clone(),
            )
        } else {
            (Vec::new(), BTreeMap::new())
        };
        let query = query.and_then(|q| remote_search_query(meta.supports_search, &q));
        let issued = if append {
            self.browse
                .view
                .as_ref()
                .filter(|(owner, _)| owner == &pid)
                .ok_or(ErrorCode::StaleHandle)
                .and_then(|(_, view)| {
                    self.window
                        .next_page(&pid, *view, page.as_deref().unwrap_or(""))
                })
                .map(|req| (None, req))
        } else {
            self.window
                .browse(
                    &pid,
                    build_browse_target(
                        source_id,
                        folder_id.clone(),
                        query.clone(),
                        filters.clone(),
                    ),
                )
                .map(|(view, req)| (Some(view), req))
        };
        let (new_view, req_id) = match issued {
            Ok(pair) => pair,
            Err(error) => {
                log::warn!("browse request rejected for {pid}: {error:?}");
                self.push_rejected_toast(
                    &mut out,
                    "目录请求未能提交",
                    "Browse request rejected",
                    error,
                );
                return (false, out);
            }
        };
        if let Some(view) = new_view {
            let close_out = if same_location {
                self.browse
                    .close_view_keeping_pages(&self.window, active_source)
            } else {
                self.close_browse(active_source)
            };
            out.merge(close_out);
            self.browse.view = Some((pid.clone(), view));
            self.browse.source_filters = preserved_filters;
            self.browse.filter_values = filters;
        }
        out.domain.catalog_changed = true;
        out.domain.catalog_pagination = append;
        self.browse.cancel_browse(active_source);
        self.browse.pending_browse = Some(PendingBrowseRequest {
            req_id,
            deadline: now + SOURCE_TIMEOUT,
            plugin_id: pid.clone(),
            source_id: source_id.to_owned(),
            append,
        });
        out.effects.push(PluginSideEffect::ScheduleBrowseTimeout {
            plugin_id: pid.clone(),
            request_id: req_id,
            timeout: SOURCE_TIMEOUT,
        });
        if (append || same_location)
            && let ActiveSource::Plugin(ps) = active_source
        {
            meta.apply_to(ps);
            ps.loading = true;
            ps.error = None;
            if !append {
                ps.remote_search_query = query;
            }
        } else {
            *active_source =
                ActiveSource::Plugin(Box::new(meta.into_loading_view(folder_id, query)));
        }
        (true, out)
    }

    pub fn resolve_entry<P: SessionPort>(
        &mut self,
        mut ctx: PluginContext<'_, P>,
        params: ResolveEntryParams<'_>,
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
        if let Some(message) = self.source_api_error(plugin_id) {
            out.push_toast(message, true);
            out.effects.push(PluginSideEffect::MediaLoadCancelled);
            return out;
        }
        if !validate_resolve_args(source_id, entry_id, variant.as_deref()) {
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
        let folder_id = match &*ctx.active_source {
            ActiveSource::Plugin(ps) if ps.plugin_id == plugin_id && ps.source_id == source_id => {
                ps.folder_id.clone()
            }
            _ => None,
        };
        if !self.window.is_ready(plugin_id) && self.can_lazy_wake_media_source(plugin_id) {
            if !self.prepare_resolve_media(&mut ctx, &mut out) {
                out.effects.push(PluginSideEffect::MediaLoadCancelled);
                return out;
            }
            if let Err(error) = self.enqueue_pending_intent_for_plugin(
                plugin_id,
                PendingIntentKind::ResolveEntry {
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
            out.effects.push(PluginSideEffect::MediaResolveStarted);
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
        if !self.prepare_resolve_media(&mut ctx, &mut out) {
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
            now,
        ));
        out
    }

    pub(super) fn dispatch_ready_resolve_entry(
        &mut self,
        params: ResolveEntryParams<'_>,
        folder_id: Option<String>,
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
        match self
            .window
            .resolve(plugin_id, source_id, folder_id, entry_id, variant)
        {
            Ok(req_id) => {
                self.record_pending_resolve(
                    &mut out,
                    PendingResolveRequest {
                        req_id,
                        deadline: now + SOURCE_TIMEOUT,
                        plugin_id: plugin_id.to_owned(),
                        source_id: source_id.to_owned(),
                        entry_id: entry_id.to_owned(),
                        title,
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

    pub fn switch_stream_variant<P: SessionPort>(
        &mut self,
        ctx: PluginContext<'_, P>,
        variant_id: &str,
        now: Instant,
    ) -> Option<PluginBatchOutcome> {
        let meta = self.stream.active_stream_meta.clone()?;
        let (pid, sid, eid) = (meta.plugin_id?, meta.source_id?, meta.entry_id?);
        let title = ctx.player.current_title().map(str::to_owned);
        Some(self.resolve_entry(
            ctx,
            ResolveEntryParams {
                plugin_id: &pid,
                source_id: &sid,
                entry_id: &eid,
                title,
                variant: Some(variant_id.to_owned()),
            },
            now,
        ))
    }

    /// Owning plugin id and index of `current` in the live plugin playlist.
    pub fn playlist_position(&self, current: Option<&MediaUri>) -> Option<(&str, usize)> {
        let binding = self
            .stream
            .playlist_binding
            .as_ref()
            .filter(|b| b.is_live())?;
        let pid = binding.installed.plugin_id.as_str();
        let index = find_plugin_playlist_index_any(
            &self.stream.playlist,
            pid,
            self.stream.stream_plugin.as_deref(),
            self.stream.playlist_current.as_ref(),
            current,
        )?;
        Some((pid, index))
    }

    pub fn can_step_playlist(&self, current: Option<&MediaUri>, delta: isize) -> bool {
        let Some(binding) = &self.stream.playlist_binding else {
            return false;
        };
        if !binding.is_live() {
            return false;
        }
        let pid = &binding.installed.plugin_id;
        if self
            .window
            .precheck_capability(pid, Capability::MediaSource)
            .is_err()
        {
            return false;
        }
        let Some(index) = find_plugin_playlist_index(
            &self.stream.playlist,
            pid,
            self.stream.stream_plugin.as_deref(),
            self.stream.playlist_current.as_ref(),
            current,
        ) else {
            return false;
        };
        let len = self.stream.playlist.len() as isize;
        let target = &self.stream.playlist[(index as isize + delta).rem_euclid(len) as usize];
        validate_resolve_args(&target.source_id, &target.entry_id, None)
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
        let binding = self.stream.playlist_binding.as_ref()?;
        if !binding.is_live() {
            return None;
        }
        let plugin = binding.installed.plugin_id.clone();
        let index = find_plugin_playlist_index_any(
            &self.stream.playlist,
            &plugin,
            self.stream.stream_plugin.as_deref(),
            self.stream.playlist_current.as_ref(),
            current,
        )?;
        let len = self.stream.playlist.len();
        let end_of_playlist_outcome = |locale: iris_core::locale::UiLocale| {
            let mut out = PluginBatchOutcome::default();
            out.push_toast(
                locale.pick("已播完插件播放列表", "Reached end of plugin playlist"),
                false,
            );
            Some(PluginPlaylistStep::Outcome(out))
        };
        if len == 1 {
            return if wrap {
                Some(PluginPlaylistStep::ReplayCurrent)
            } else {
                end_of_playlist_outcome(self.locale)
            };
        }
        let target_idx = if shuffle {
            if self.stream.playlist_shuffle_plan.len() != len {
                self.stream.playlist_shuffle_plan =
                    iris_core::catalog::build_shuffle_plan(len, self.stream.playlist_shuffle_seed);
            }
            let cur_slot = self
                .stream
                .playlist_shuffle_plan
                .iter()
                .position(|&ix| ix == index)
                .unwrap_or(0);
            let next_slot = cur_slot as isize + delta;
            if (0..len as isize).contains(&next_slot) {
                self.stream.playlist_shuffle_plan[next_slot as usize]
            } else if !wrap {
                return end_of_playlist_outcome(self.locale);
            } else {
                self.stream.playlist_shuffle_seed =
                    self.stream.playlist_shuffle_seed.wrapping_add(1);
                self.stream.playlist_shuffle_plan = if delta < 0 {
                    iris_core::catalog::build_shuffle_plan_avoiding_last(
                        len,
                        self.stream.playlist_shuffle_seed,
                        Some(index),
                    )
                } else {
                    iris_core::catalog::build_shuffle_plan_avoiding_first(
                        len,
                        self.stream.playlist_shuffle_seed,
                        Some(index),
                    )
                };
                if delta < 0 {
                    *self.stream.playlist_shuffle_plan.last()?
                } else {
                    *self.stream.playlist_shuffle_plan.first()?
                }
            }
        } else {
            let next = index as isize + delta;
            if !wrap && !(0..len as isize).contains(&next) {
                return end_of_playlist_outcome(self.locale);
            }
            next.rem_euclid(len as isize) as usize
        };
        if target_idx == index && wrap {
            return Some(PluginPlaylistStep::ReplayCurrent);
        }
        let item = self.stream.playlist[target_idx].clone();
        Some(PluginPlaylistStep::Outcome(self.resolve_entry(
            ctx,
            ResolveEntryParams {
                plugin_id: &plugin,
                source_id: &item.source_id,
                entry_id: &item.entry_id,
                title: Some(item.title),
                variant: None,
            },
            now,
        )))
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
        if !self.prepare_resolve_media(&mut ctx, &mut out) {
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
                        deadline: now + SOURCE_TIMEOUT,
                        plugin_id: plugin.to_owned(),
                        source_id: String::new(),
                        entry_id: String::new(),
                        title: None,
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
        if self.cancel_resolve_load() {
            out.effects.push(PluginSideEffect::MediaLoadCancelled);
        }
        save_player_progress_sync(
            ctx.player,
            ctx.store,
            ctx.settings.resume_playback,
            self.stream.scoped_released,
            ctx.settings.privacy_mode,
        );
        if let Err(err) = ctx.player.stop() {
            log::warn!("stop playback command failed: {err:#}");
        }
        let (advanced, adv_out) = self.advance_media(ctx.player);
        out.merge(adv_out);
        if !advanced {
            self.drop_stale_pending_intents_on_media_change();
            self.stream.stream_plugin = None;
            self.stream.active_stream_meta = None;
            self.stream.clear_playlist();
            self.stream.clear_resolved_timeline();
            out.merge(self.reset_timed_overlays());
        }
        self.window.clear_active_stream();
        self.stream.scoped_released = false;
        self.bind_current_file(ctx.player);
        out.domain.stream_meta_cleared = true;
        out.domain.playback_changed = true;
        out.playback_mutation = Some(PluginPlaybackMutation::Stopped);
        out.claimed_playback = false;
        out.effects.push(PluginSideEffect::PlaybackStopped);
        let closed = self
            .window
            .broadcast(&iris_api::v2::HostEvent::MediaClosed {
                generation: self.window.generation(),
            });
        out.merge(self.apply_poll_report_ref(ctx, closed, now));
        out
    }

    pub fn cleanup_playback<P: SessionPort>(
        &mut self,
        mut ctx: PluginContext<'_, P>,
        pid: Option<&str>,
        sid: Option<&str>,
    ) -> PluginBatchOutcome {
        self.cleanup_playback_ref(&mut ctx, pid, sid, Instant::now())
    }

    pub(super) fn cleanup_playback_ref<P: SessionPort>(
        &mut self,
        ctx: &mut PluginContext<'_, P>,
        pid: Option<&str>,
        sid: Option<&str>,
        now: Instant,
    ) -> PluginBatchOutcome {
        let mut out = self.cancel_requests_for(ctx.active_source, pid, sid);
        self.browse.evict_last_seen(pid, sid);
        if matches!(
            &*ctx.active_source,
            ActiveSource::Plugin(ps)
                if pid.is_none_or(|p| p == ps.plugin_id) && sid.is_none_or(|s| s == ps.source_id)
        ) {
            *ctx.active_source = ActiveSource::Local;
            out.domain.catalog_changed = true;
        }
        let uri_matches = matches!(
            ctx.player.current_media_uri(),
            Some(MediaUri::Plugin {
                plugin_id,
                source_id,
                ..
            }) if pid.is_none_or(|p| p == plugin_id) && sid.is_none_or(|s| s == source_id)
        );
        let meta_matches = self
            .stream
            .active_stream_meta
            .as_ref()
            .is_some_and(|m| m.matches_source(pid, sid));
        let owner_matches = sid.is_none()
            && (self.window.has_active_stream_for(pid)
                || (self.window.has_active_stream_for(None)
                    && pid.is_some_and(|target| {
                        self.stream.stream_plugin.as_deref() == Some(target)
                            || self
                                .stream
                                .playlist_binding
                                .as_ref()
                                .is_some_and(|b| b.installed.plugin_id == target)
                    })));
        let playlist_matches = sid.is_some_and(|target_sid| {
            self.stream
                .playlist_binding
                .as_ref()
                .is_some_and(|b| pid.is_none_or(|p| b.installed.plugin_id == p))
                && self
                    .stream
                    .playlist_current
                    .as_ref()
                    .is_some_and(|(cur_sid, _)| cur_sid == target_sid)
        });
        if uri_matches || meta_matches || owner_matches || playlist_matches {
            out.merge(self.stop_active_playback_ref(ctx, now));
        } else if self.stream.clear_meta_for(pid, sid) {
            out.domain.stream_meta_cleared = true;
        }
        if self
            .stream
            .playlist_binding
            .as_ref()
            .is_some_and(|b| pid.is_none_or(|p| b.installed.plugin_id == p))
        {
            if let Some(target_sid) = sid {
                self.stream
                    .playlist
                    .retain(|entry| entry.source_id != target_sid);
                self.stream.playlist_shuffle_plan.clear();
                if self
                    .stream
                    .playlist_current
                    .as_ref()
                    .is_some_and(|(cur_sid, _)| cur_sid == target_sid)
                {
                    self.stream.playlist_current = None;
                }
                if self.stream.playlist.is_empty() {
                    self.stream.playlist_binding = None;
                    self.stream.playlist_current = None;
                }
            } else {
                self.stream.clear_playlist();
            }
        }
        out
    }
}
