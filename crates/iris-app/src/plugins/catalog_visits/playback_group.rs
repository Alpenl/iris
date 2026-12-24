//! Finite source playback is a private browse view. Its request IDs fence late
//! replies independently of tab changes and its summaries outlive raw pages.
use std::time::{Duration, Instant};

use iris_api::v2::{
    ErrorCode, Id,
    source::{PlaybackStart, PlaylistEntry},
};
use iris_plugin_host::{AcceptedPage, Binding, PlaylistBudget};

use super::{
    CatalogEntryKey, PluginBatchOutcome, PluginController, PluginSideEffect, SOURCE_TIMEOUT,
};
use crate::plugins::PlaybackOrigin;
use crate::plugins::ports::{PluginContext, SessionPort};

const GROUP_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_PAGES: usize = 256;
const MAX_STAGNANT_PAGES: usize = 3;

/// Complete, verified group. Keep the reservation alive until the last retained
/// summary is released, including during target resolution.
pub(crate) struct PlaybackGroup {
    view: Id,
    pub(crate) plugin_id: String,
    pub(crate) selected: CatalogEntryKey,
    pub(crate) provider_digest: [u8; 32],
    pub(crate) folder_id: Option<String>,
    pub(crate) revision: Option<String>,
    pub(crate) start: Option<PlaybackStart>,
    pub(crate) index: usize,
    pub(crate) entries: Vec<PlaylistEntry>,
    pub(crate) budget: PlaylistBudget,
}

pub(crate) struct PendingPlaybackGroup {
    plugin_id: String,
    provider_digest: [u8; 32],
    selected: CatalogEntryKey,
    playback_id: String,
    folder_id: Option<String>,
    revision: Option<String>,
    start: Option<PlaybackStart>,
    context: Id,
    view: Id,
    pub(in crate::plugins) request: Id,
    deadline: Instant,
    page_deadline: Instant,
    pages: usize,
    stagnant: usize,
    index: Option<usize>,
    entries: Vec<PlaylistEntry>,
    budget: Option<PlaylistBudget>,
}

impl PendingPlaybackGroup {
    pub(super) fn matches(&self, plugin: &str, request: Id) -> bool {
        self.plugin_id == plugin && self.request == request
    }

    fn schedule(&self, now: Instant) -> PluginBatchOutcome {
        let mut out = PluginBatchOutcome::default();
        out.domain.workbench_region_changed = true;
        out.effects.push(PluginSideEffect::ScheduleBrowseTimeout {
            plugin_id: self.plugin_id.clone(),
            request_id: self.request,
            timeout: self.page_deadline.saturating_duration_since(now),
        });
        out
    }

    fn append(
        &mut self,
        binding: &Binding,
        accepted: &AcceptedPage,
        now: Instant,
    ) -> Result<(), ErrorCode> {
        let page = &accepted.page;
        if now >= self.page_deadline {
            return Err(ErrorCode::Timeout);
        }
        if !binding.is_live()
            || binding.installed.installation_id != self.selected.provider_installation_id
            || binding.installed.digest != self.provider_digest
            || self.view != accepted.view
            || accepted.append != (self.pages > 0)
            || page.source_id != self.selected.source_id
            || page.folder_id != self.folder_id
            || page.revision != self.revision
        {
            return Err(ErrorCode::StaleHandle);
        }
        if !page.authenticated {
            return Err(ErrorCode::AuthFailed);
        }
        if page.next_page.is_some() && self.revision.is_none() {
            return Err(ErrorCode::Unsupported);
        }
        self.pages += 1;
        if self.pages >= MAX_PAGES && page.next_page.is_some() {
            return Err(ErrorCode::QuotaExceeded);
        }

        let mut batch = Vec::new();
        for row in &page.entries {
            if row.id == self.selected.entry_id {
                if self.index.is_some()
                    || !row.is_playable()
                    || row.playback_id() != self.playback_id
                {
                    return Err(ErrorCode::StaleHandle);
                }
                self.index = Some(self.entries.len() + batch.len());
            }
            if row.is_playable() {
                batch.push(row.as_playlist_entry(&self.selected.source_id));
            }
        }
        if batch.is_empty() {
            self.stagnant += 1;
            if self.stagnant >= MAX_STAGNANT_PAGES && page.next_page.is_some() {
                return Err(ErrorCode::QuotaExceeded);
            }
        } else {
            self.stagnant = 0;
            if self.budget.is_none() {
                self.budget = Some(accepted.lease.playlist_budget()?);
            }
            self.budget
                .as_mut()
                .ok_or(ErrorCode::Internal)?
                .charge(&batch)?;
            self.entries.extend(batch);
        }
        Ok(())
    }

    fn finish(self) -> Result<PlaybackGroup, ErrorCode> {
        Ok(PlaybackGroup {
            view: self.view,
            plugin_id: self.plugin_id,
            selected: self.selected,
            provider_digest: self.provider_digest,
            folder_id: self.folder_id,
            revision: self.revision,
            start: self.start,
            index: self.index.ok_or(ErrorCode::StaleHandle)?,
            entries: self.entries,
            budget: self.budget.ok_or(ErrorCode::StaleHandle)?,
        })
    }
}

impl PluginController {
    /// A complete group remains a candidate until the backend confirms the load.
    fn resolving_group(&self) -> Option<&PlaybackGroup> {
        let request = self
            .browse
            .pending_resolve
            .as_ref()
            .or_else(|| self.stream.opening.as_ref().map(|opening| &opening.request))?;
        match &request.intent.origin {
            PlaybackOrigin::Group(group) => Some(group),
            _ => None,
        }
    }

    pub fn playback_group_view(&self) -> Option<Id> {
        self.pending_group
            .as_ref()
            .map(|group| group.view)
            .or_else(|| self.resolving_group().map(|group| group.view))
    }

    pub fn playback_group_progress(&self) -> Option<usize> {
        self.pending_group
            .as_ref()
            .map(|group| group.entries.len())
            .or_else(|| self.resolving_group().map(|group| group.entries.len()))
    }

    pub fn cancel_playback_group(&mut self) -> bool {
        if let Some(group) = self.pending_group.take() {
            let _ = self.window.close_view(&group.plugin_id, group.view);
            return true;
        }
        if self.resolving_group().is_none() {
            return false;
        }
        if let Some(request) = self.browse.cancel_resolve() {
            let _ = self
                .window
                .cancel_request(&request.plugin_id, request.req_id);
        } else {
            self.stream.opening = None;
            self.window.clear_active_stream();
            self.stream.stream_plugin = None;
        }
        true
    }

    pub(super) fn playback_group_error(&self, message: &str) -> PluginBatchOutcome {
        let mut out = PluginBatchOutcome::default();
        out.domain.workbench_region_changed = true;
        let prefix = self
            .locale
            .pick("无法加载播放列表", "Unable to load playlist");
        out.push_toast(format!("{prefix} · {message}"), true);
        out
    }

    fn group_failure(&self, code: ErrorCode) -> PluginBatchOutcome {
        self.playback_group_error(crate::i18n::error_code_label(self.locale, code))
    }

    pub(crate) fn group_provider_live(
        &self,
        plugin: &str,
        key: &CatalogEntryKey,
        digest: [u8; 32],
    ) -> bool {
        !self.safe_mode
            && self.plugin_identity(plugin) == Some((key.provider_installation_id.as_str(), digest))
            && self.window.is_ready(plugin)
            && self
                .window
                .precheck_capability(plugin, iris_api::v2::Capability::MediaSource)
                .is_ok()
            && self
                .window
                .media_sources()
                .iter()
                .any(|(pid, _, source)| *pid == plugin && source.id == key.source_id)
    }

    pub(in crate::plugins) fn reconcile_playback_group(
        &mut self,
        now: Instant,
    ) -> Option<PluginBatchOutcome> {
        if let Some(group) = self.resolving_group()
            && !self.group_provider_live(&group.plugin_id, &group.selected, group.provider_digest)
        {
            self.cancel_playback_group();
            return Some(self.group_failure(ErrorCode::StaleHandle));
        }
        let group = self.pending_group.as_ref()?;
        let code = if now >= group.page_deadline {
            ErrorCode::Timeout
        } else if self.window.generation().context != group.context
            || !self.group_provider_live(&group.plugin_id, &group.selected, group.provider_digest)
        {
            ErrorCode::StaleHandle
        } else {
            return None;
        };
        self.cancel_playback_group();
        Some(self.group_failure(code))
    }

    pub fn begin_playback_group(
        &mut self,
        visit_id: u64,
        key: &CatalogEntryKey,
        start: Option<PlaybackStart>,
        now: Instant,
    ) -> PluginBatchOutcome {
        self.cancel_playback_group();
        match self.open_playback_group(visit_id, key, start, now) {
            Ok(group) => {
                self.stream.retry = None;
                let out = group.schedule(now);
                self.pending_group = Some(group);
                out
            }
            Err(code) => self.group_failure(code),
        }
    }

    fn open_playback_group(
        &mut self,
        visit_id: u64,
        key: &CatalogEntryKey,
        start: Option<PlaybackStart>,
        now: Instant,
    ) -> Result<PendingPlaybackGroup, ErrorCode> {
        let visit = self
            .catalog_visits
            .visit(visit_id)
            .ok_or(ErrorCode::StaleHandle)?;
        let provider_digest = visit.provider_digest.ok_or(ErrorCode::StaleHandle)?;
        let plugin_id = visit.plugin_id.clone();
        if visit.error().is_some()
            || visit.provider_installation_id != key.provider_installation_id
            || visit.source_id != key.source_id
            || !self.group_provider_live(&plugin_id, key, provider_digest)
        {
            return Err(ErrorCode::StaleHandle);
        }
        if visit.next_cursor().is_some() && visit.revision.is_none() {
            return Err(ErrorCode::Unsupported);
        }
        let playback_id = visit
            .entries
            .iter()
            .find(|row| &row.key == key && row.entry.is_playable())
            .ok_or(ErrorCode::StaleHandle)?
            .entry
            .playback_id()
            .to_owned();
        let revision = visit.revision.clone();
        let target = visit.browse_target()?;
        let folder_id = target.folder.clone();
        self.make_room_for_catalog_view()?;
        let (view, request) = self.window.browse(&plugin_id, target)?;
        Ok(PendingPlaybackGroup {
            plugin_id,
            provider_digest,
            selected: key.clone(),
            playback_id,
            folder_id,
            revision,
            start,
            context: self.window.generation().context,
            view,
            request,
            deadline: now + GROUP_TIMEOUT,
            page_deadline: now + SOURCE_TIMEOUT.min(GROUP_TIMEOUT),
            pages: 0,
            stagnant: 0,
            index: None,
            entries: Vec::new(),
            budget: None,
        })
    }

    pub(in crate::plugins) fn accept_group_page<P: SessionPort>(
        &mut self,
        ctx: &mut PluginContext<'_, P>,
        binding: &Binding,
        request: Id,
        page: &AcceptedPage,
        now: Instant,
    ) -> Option<PluginBatchOutcome> {
        let pid = &binding.installed.plugin_id;
        if !self.pending_group.as_ref()?.matches(pid, request) {
            return None;
        }
        let mut group = self.pending_group.take()?;
        let result = group.append(binding, page, now).and_then(|()| {
            page.page
                .next_page
                .as_ref()
                .map(|cursor| self.window.next_page(pid, group.view, cursor))
                .transpose()
        });
        if let Ok(Some(next)) = result {
            group.request = next;
            group.page_deadline = group.deadline.min(now + SOURCE_TIMEOUT);
            let out = group.schedule(now);
            self.pending_group = Some(group);
            return Some(out);
        }
        let _ = self.window.close_view(pid, group.view);
        let mut out = match result.and_then(|_| group.finish()) {
            Ok(group) => self.resolve_playback_group(ctx, group, now),
            Err(code) => self.group_failure(code),
        };
        out.domain.workbench_region_changed = true;
        Some(out)
    }
}
