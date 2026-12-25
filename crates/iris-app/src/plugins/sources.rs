//! Single-owner source browsing, request correlation, URL resolver routing,
//! plugin playlists, and stream variant metadata for [`super::PluginController`].

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::{Duration, Instant};

use iris_api::StreamVariant;
use iris_api::v2::{
    Capability, ErrorCode, Id,
    enhance::{HeatRange, SkipRange},
    source::{
        BreadcrumbItem, MediaDetails, PlaybackStart, PlaylistEntry, SourceEntry, SourceFilter,
    },
};
use iris_base::net::http_client::validate_stream_url;
use iris_core::media_uri::MediaUri;
use iris_plugin_host::{
    AcceptedPage, Binding, BrowseTarget, PluginStatus, SourceError, WindowSession,
};

use super::ports::{
    OpenUrlOutcome, PlayerProgress, PluginBatchOutcome, PluginSideEffect, SessionPort,
};
use crate::state_util::ShufflePlan;

pub const SOURCE_TIMEOUT: Duration = Duration::from_secs(30);

/// An independent selection or queue row outlives its source page. Preserve the
/// same effective revision used by visit_cover before charging its summary.
/// Complete groups already carry their shared snapshot on the playlist.
pub(super) fn page_playlist_entry(
    row: &SourceEntry,
    source_id: &str,
    snapshot: Option<&str>,
) -> PlaylistEntry {
    let mut entry = row.as_playlist_entry(source_id);
    if let Some(details) = &mut entry.details
        && details.cover.is_some()
        && details.cover_revision.is_none()
    {
        details.cover_revision = snapshot.map(str::to_owned);
    }
    entry
}

/// Active plugin `MediaSource` browsing state inside [`ActiveSource::Plugin`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginSourceView {
    pub plugin_id: String,
    pub plugin_name: String,
    pub source_id: String,
    pub source_name: String,
    pub supports_search: bool,
    pub auth_command_id: Option<String>,
    pub folder_id: Option<String>,
    pub parent_id: Option<String>,
    pub title: String,
    pub breadcrumbs: Vec<BreadcrumbItem>,
    pub next_page: Option<String>,
    pub authenticated: bool,
    pub auth_hint: Option<String>,
    pub loading: bool,
    pub error: Option<SourceError>,
    /// True once at least one page loaded cleanly for this source view.
    pub has_loaded: bool,
    /// True when `error` is set and the displayed rows are preserved from the last-seen listing.
    pub stale_listing: bool,
    /// Trimmed remote search query that produced the current server-side page set, if any.
    pub remote_search_query: Option<String>,
}

impl PluginSourceView {
    /// Synchronizes live descriptor metadata onto an active view and reports whether any field changed.
    pub(super) fn sync_metadata(
        &mut self,
        plugin_name: &str,
        source_name: &str,
        supports_search: bool,
        auth_command_id: Option<&str>,
    ) -> bool {
        let mut updated = false;
        if self.plugin_name != plugin_name {
            self.plugin_name = plugin_name.to_owned();
            updated = true;
        }
        if self.source_name != source_name {
            if self.folder_id.is_none() || self.folder_id.as_deref() == Some("/") {
                self.title = source_name.to_owned();
            }
            self.source_name = source_name.to_owned();
            updated = true;
        }
        if self.supports_search != supports_search {
            self.supports_search = supports_search;
            updated = true;
        }
        if self.auth_command_id.as_deref() != auth_command_id {
            self.auth_command_id = auth_command_id.map(str::to_owned);
            updated = true;
        }
        updated
    }
}

/// Tracks which media source is currently browsed in the catalog Files view.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum ActiveSource {
    #[default]
    Local,
    Archive,
    Plugin(Box<PluginSourceView>),
}

impl ActiveSource {
    pub fn is_local(&self) -> bool {
        matches!(self, Self::Local)
    }

    pub fn is_archive(&self) -> bool {
        matches!(self, Self::Archive)
    }

    pub fn is_plugin(&self) -> bool {
        matches!(self, Self::Plugin(_))
    }

    pub fn display_badge(&self) -> Option<String> {
        match self {
            Self::Local | Self::Archive => None,
            Self::Plugin(ps) => Some(format!("{} · {}", ps.plugin_name, ps.source_name)),
        }
    }
}

/// Metadata for a currently playing plugin stream with switchable quality variants.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ActiveStreamMeta {
    pub details: Option<MediaDetails>,
    pub plugin_id: Option<String>,
    pub source_id: Option<String>,
    pub entry_id: Option<String>,
    pub folder_id: Option<String>,
    pub variants: Vec<StreamVariant>,
    pub active_variant: Option<String>,
    /// Actual source and entry if a stable parent ticket resolved to a different child.
    pub resolved_child: Option<(String, String)>,
}

impl ActiveStreamMeta {
    /// A source can decline a requested version or omit the resolved version.
    pub fn reported_variant_index(&self) -> Option<usize> {
        let id = self.active_variant.as_ref()?;
        self.variants.iter().position(|variant| variant.id == *id)
    }

    pub fn matches_source(&self, pid: Option<&str>, sid: Option<&str>) -> bool {
        pid.is_none_or(|p| self.plugin_id.as_deref() == Some(p))
            && sid.is_none_or(|s| self.source_id.as_deref() == Some(s))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingBrowseRequest {
    pub req_id: Id,
    pub deadline: Instant,
    pub plugin_id: String,
    pub source_id: String,
    pub append: bool,
}

/// A directory may contain several distinct occurrences of the same media.
pub(crate) struct SelectedSource {
    pub uri: MediaUri,
    pub row: Option<Box<MediaUri>>,
}

/// An explicit selection or Previous may restore a consumed row only after
/// its own stream loads, while that exact history and queue are still current.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct QueueReplay {
    pub(crate) revision: u64,
    pub(crate) index: usize,
    pub(crate) previous: bool,
}

/// A confirmed new item either selects a source or continues the explicit queue.
pub(crate) enum ConfirmedStreamItem {
    Source(SelectedSource),
    Queue {
        uri: MediaUri,
        entry: Option<super::QueuedSourceEntry>,
        replay: Option<QueueReplay>,
    },
}

#[derive(Default)]
pub(crate) enum PlaybackOrigin {
    #[default]
    Standalone,
    Selection {
        visit: Option<Box<super::CatalogEntryTarget>>,
        row: Option<Box<MediaUri>>,
        details: Option<Box<MediaDetails>>,
    },
    Group(Box<super::catalog_visits::PlaybackGroup>),
    Occurrence {
        revision: u64,
        index: usize,
        shuffle: ShufflePlan,
    },
    Queue {
        interrupted: bool,
        entry: Option<super::QueuedSourceEntry>,
        replay: Option<QueueReplay>,
    },
    Switch {
        previous: Option<Box<MediaDetails>>,
        // Set only when the old stream is handed off. A decoder retry
        // after that point no longer has the old session to consult.
        handoff: Option<iris_core::player::ScopedStart>,
    },
}

impl std::fmt::Debug for PlaybackOrigin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::mem::discriminant(self).fmt(f)
    }
}

/// Only an explicit host action can preserve an already loaded stream's position and pause.
#[derive(Debug, Default)]
pub struct ResolveIntent {
    pub start: Option<PlaybackStart>,
    pub(crate) origin: PlaybackOrigin,
    pub(crate) entry_variants: Vec<StreamVariant>,
    /// Once resolved, even a ticket that opened itself pins the actual item for retries.
    pub(crate) expected_entry: Option<(String, String)>,
}

impl ResolveIntent {
    pub(super) fn switching(&self) -> bool {
        matches!(self.origin, PlaybackOrigin::Switch { .. })
    }

    pub(super) fn awaiting_handoff(&self) -> bool {
        matches!(self.origin, PlaybackOrigin::Switch { handoff: None, .. })
    }

    pub fn new(start: Option<PlaybackStart>) -> Self {
        Self {
            start,
            ..Self::default()
        }
    }
}

pub struct PendingResolveRequest {
    pub req_id: Id,
    pub(super) after_step: Option<Box<super::dispatch::PlaybackNoticePayload>>,
    pub deadline: Instant,
    pub plugin_id: String,
    pub source_id: String,
    pub entry_id: String,
    pub title: Option<String>,
    pub folder_id: Option<String>,
    pub intent: ResolveIntent,
    pub variant: Option<String>,
    pub(super) binding: Option<Arc<Binding>>,
}

/// Removing either the source of the ticket or the actual playback source
/// retires the stream. Identity checks elsewhere still use the original ticket.
pub(super) fn uses_source(
    ticket: Option<&str>,
    actual: Option<&(String, String)>,
    removed: Option<&str>,
) -> bool {
    removed.is_none_or(|id| ticket == Some(id) || actual.is_some_and(|(source, _)| source == id))
}

impl PendingResolveRequest {
    pub(super) fn uses_source(&self, pid: Option<&str>, sid: Option<&str>) -> bool {
        pid.is_none_or(|id| id == self.plugin_id)
            && uses_source(
                Some(&self.source_id),
                self.intent.expected_entry.as_ref(),
                sid,
            )
    }

    /// Only a stable ticket can supply missing coordinates. A private URL has no
    /// independently addressable entry, even if its resolver reports variants.
    pub(super) fn accept_entry(&mut self, source: Option<&str>, entry: Option<&str>) -> bool {
        if self.source_id.is_empty() {
            return true;
        }
        let source = source.unwrap_or(&self.source_id);
        let entry = entry.unwrap_or(&self.entry_id);
        if let Some((expected_source, expected_entry)) = &self.intent.expected_entry {
            return expected_source == source && expected_entry == entry;
        }
        self.intent.expected_entry = Some((source.to_owned(), entry.to_owned()));
        true
    }
}

pub(super) enum PendingSourceErrorTarget {
    Browse { source_id: String, append: bool },
    Resolve(Box<PendingResolveRequest>),
}

const MAX_LAST_SEEN_SOURCES: usize = 8;

/// Last-seen connection status of a plugin media source in this window session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SourceHealth {
    Connected,
    Failed,
}

#[derive(Default)]
pub(super) struct BrowseState {
    pub view: Option<(String, Id)>,
    pub pages: Vec<Arc<AcceptedPage>>,
    /// Monotonic revision bumped whenever `pages` is cleared or appended, enabling O(1)
    /// catalog invalidation checks.
    pub pages_rev: u64,
    /// O(1) index from `(source_id, entry_id)` -> `(page_index, entry_index)` across `pages`,
    /// preserving first-match semantics of linear page scans.
    entry_index: HashMap<(String, String), (usize, usize)>,
    /// Bounded cache of the last successful page set per `(plugin_id, source_id, folder_id)`
    /// so failed loads can render that folder's last-seen directory dimmed underneath the
    /// inline error card without cross-contaminating sibling folders.
    last_seen_pages: HashMap<(String, String, Option<String>), Vec<Arc<AcceptedPage>>>,
    /// Per-source connection health observed in this window session.
    source_health: HashMap<(String, String), SourceHealth>,
    pub page_binding: Option<Arc<Binding>>,
    pub source_filters: Vec<SourceFilter>,
    pub filter_values: BTreeMap<String, String>,
    pub pending_browse: Option<PendingBrowseRequest>,
    pub pending_resolve: Option<PendingResolveRequest>,
}

impl BrowseState {
    pub fn cancel_browse(
        &mut self,
        active_source: &mut ActiveSource,
    ) -> Option<PendingBrowseRequest> {
        let pending = self.pending_browse.take()?;
        if let ActiveSource::Plugin(view) = active_source
            && view.plugin_id == pending.plugin_id
            && view.source_id == pending.source_id
        {
            view.loading = false;
        }
        Some(pending)
    }

    pub fn cancel_resolve(&mut self) -> Option<PendingResolveRequest> {
        self.pending_resolve.take()
    }

    pub fn take_error(
        &mut self,
        active_source: &mut ActiveSource,
        plugin_id: &str,
        req_id: Id,
    ) -> Option<PendingSourceErrorTarget> {
        if self
            .pending_resolve
            .as_ref()
            .is_some_and(|r| r.plugin_id == plugin_id && r.req_id == req_id)
        {
            return Some(PendingSourceErrorTarget::Resolve(Box::new(
                self.pending_resolve.take()?,
            )));
        }
        if self
            .pending_browse
            .as_ref()
            .is_some_and(|b| b.plugin_id == plugin_id && b.req_id == req_id)
        {
            let pending = self.cancel_browse(active_source)?;
            return Some(PendingSourceErrorTarget::Browse {
                source_id: pending.source_id,
                append: pending.append,
            });
        }
        None
    }

    pub fn accept_stream(
        &mut self,
        plugin_id: &str,
        req_id: Option<Id>,
        now: Instant,
    ) -> Option<PendingResolveRequest> {
        let id = req_id?;
        let matches = self
            .pending_resolve
            .as_ref()
            .is_some_and(|r| r.plugin_id == plugin_id && r.req_id == id && now < r.deadline);
        if !matches {
            return None;
        }
        self.pending_resolve.take()
    }

    pub fn take_page(
        &mut self,
        active_source: &mut ActiveSource,
        plugin_id: &str,
        req_id: Id,
        source_id: &str,
        now: Instant,
    ) -> Option<bool> {
        let matches = self.pending_browse.as_ref().is_some_and(|b| {
            b.plugin_id == plugin_id
                && b.req_id == req_id
                && b.source_id == source_id
                && now < b.deadline
        });
        if !matches {
            return None;
        }
        let pending = self.cancel_browse(active_source)?;
        Some(pending.append)
    }

    pub fn has_browse_for(&self, pid: Option<&str>, sid: Option<&str>) -> bool {
        self.pending_browse.as_ref().is_some_and(|b| {
            pid.is_none_or(|p| p == b.plugin_id) && sid.is_none_or(|s| s == b.source_id)
        })
    }

    pub fn has_media_load_for(&self, pid: Option<&str>, sid: Option<&str>) -> bool {
        self.pending_resolve
            .as_ref()
            .is_some_and(|request| request.uses_source(pid, sid))
    }

    pub fn clear_pages(&mut self) {
        if !self.pages.is_empty() || !self.entry_index.is_empty() {
            self.pages.clear();
            self.entry_index.clear();
            self.pages_rev = self.pages_rev.wrapping_add(1);
        }
    }

    pub fn push_page(&mut self, page: Arc<AcceptedPage>) {
        let page_ix = self.pages.len();
        let src_id = &page.page.source_id;
        self.entry_index.reserve(page.page.entries.len());
        for (entry_ix, entry) in page.page.entries.iter().enumerate() {
            self.entry_index
                .entry((src_id.clone(), entry.id.clone()))
                .or_insert((page_ix, entry_ix));
        }
        self.pages.push(page);
        self.pages_rev = self.pages_rev.wrapping_add(1);
    }

    pub fn find_entry(&self, source_id: &str, entry_id: &str) -> Option<&SourceEntry> {
        let &(page_ix, entry_ix) = self
            .entry_index
            .get(&(source_id, entry_id) as &dyn PairKey)?;
        self.pages.get(page_ix)?.page.entries.get(entry_ix)
    }

    pub fn entries<'a>(&'a self, source_id: &'a str) -> impl Iterator<Item = &'a SourceEntry> {
        self.pages
            .iter()
            .filter(move |p| p.page.source_id == source_id)
            .flat_map(|p| &p.page.entries)
    }

    pub fn save_last_seen(&mut self, plugin_id: &str, source_id: &str, folder_id: Option<&str>) {
        self.source_health.insert(
            (plugin_id.to_owned(), source_id.to_owned()),
            SourceHealth::Connected,
        );
        if self.pages.is_empty() {
            return;
        }
        let key = (
            plugin_id.to_owned(),
            source_id.to_owned(),
            folder_id.map(str::to_owned),
        );
        if !self.last_seen_pages.contains_key(&key)
            && self.last_seen_pages.len() >= MAX_LAST_SEEN_SOURCES
            && let Some(evict_key) = self.last_seen_pages.keys().next().cloned()
        {
            self.last_seen_pages.remove(&evict_key);
        }
        self.last_seen_pages.insert(key, self.pages.clone());
    }

    pub fn mark_source_failed(&mut self, plugin_id: &str, source_id: &str) {
        self.source_health.insert(
            (plugin_id.to_owned(), source_id.to_owned()),
            SourceHealth::Failed,
        );
    }

    pub fn source_health(&self, plugin_id: &str, source_id: &str) -> Option<SourceHealth> {
        self.source_health
            .get(&(plugin_id, source_id) as &dyn PairKey)
            .copied()
    }

    pub fn restore_last_seen(
        &mut self,
        plugin_id: &str,
        source_id: &str,
        folder_id: Option<&str>,
    ) -> bool {
        if !self.pages.is_empty() {
            return true;
        }
        let key = (
            plugin_id.to_owned(),
            source_id.to_owned(),
            folder_id.map(str::to_owned),
        );
        let Some(cached) = self.last_seen_pages.get(&key).cloned() else {
            return false;
        };
        if cached.is_empty() {
            return false;
        }
        for page in cached {
            self.push_page(page);
        }
        true
    }

    pub fn evict_last_seen(&mut self, pid: Option<&str>, sid: Option<&str>) {
        let keep = |p: &str, s: &str| !(pid.is_none_or(|x| p == x) && sid.is_none_or(|x| s == x));
        self.last_seen_pages.retain(|(p, s, _), _| keep(p, s));
        self.source_health.retain(|(p, s), _| keep(p, s));
    }

    pub fn retain_live_sources(&mut self, mut is_live: impl FnMut(&str, &str) -> bool) {
        self.last_seen_pages.retain(|(p, s, _), _| is_live(p, s));
        self.source_health.retain(|(p, s), _| is_live(p, s));
    }

    pub fn close_view(
        &mut self,
        window: &WindowSession,
        active_source: &mut ActiveSource,
    ) -> PluginBatchOutcome {
        self.close_view_inner(window, active_source, true)
    }

    pub fn close_view_keeping_pages(
        &mut self,
        window: &WindowSession,
        active_source: &mut ActiveSource,
    ) -> PluginBatchOutcome {
        self.close_view_inner(window, active_source, false)
    }

    fn close_view_inner(
        &mut self,
        window: &WindowSession,
        active_source: &mut ActiveSource,
        clear_pages: bool,
    ) -> PluginBatchOutcome {
        if let Some((plugin, view)) = self.view.take() {
            let _ = window.close_view(&plugin, view);
        }
        self.cancel_browse(active_source);
        if clear_pages {
            self.clear_pages();
            self.page_binding = None;
        }
        self.source_filters.clear();
        self.filter_values.clear();
        let mut out = PluginBatchOutcome::default();
        if clear_pages {
            out.effects.push(PluginSideEffect::ResetSourceThumbnails);
        }
        out
    }
}

/// Zero-allocation composite `(&str, &str)` lookup key over `HashMap<(String, String), _>`.
pub(super) trait PairKey {
    fn as_pair(&self) -> (&str, &str);
}

impl PairKey for (String, String) {
    fn as_pair(&self) -> (&str, &str) {
        (self.0.as_str(), self.1.as_str())
    }
}

impl PairKey for (&str, &str) {
    fn as_pair(&self) -> (&str, &str) {
        *self
    }
}

impl<'a> std::borrow::Borrow<dyn PairKey + 'a> for (String, String) {
    fn borrow(&self) -> &(dyn PairKey + 'a) {
        self
    }
}

impl PartialEq for dyn PairKey + '_ {
    fn eq(&self, other: &Self) -> bool {
        self.as_pair() == other.as_pair()
    }
}

impl Eq for dyn PairKey + '_ {}

impl std::hash::Hash for dyn PairKey + '_ {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.as_pair().hash(state);
    }
}

#[derive(Default)]
pub(super) struct StreamPlaybackState {
    pub opening: Option<Box<super::dispatch::AdmittedStreamMeta>>,
    pub retry: Option<Box<PendingResolveRequest>>,
    pub stream_plugin: Option<String>,
    pub scoped_released: bool,
    pub playlist: Vec<PlaylistEntry>,
    pub playlist_binding: Option<Arc<Binding>>,
    pub playlist_current: Option<usize>,
    pub playlist_revision: u64,
    pub playlist_folder: Option<String>,
    pub playlist_start: Option<PlaybackStart>,
    pub playlist_anchor: Option<MediaUri>,
    pub playlist_budget: Option<iris_plugin_host::PlaylistBudget>,
    pub playlist_snapshot: Option<String>,
    pub active_binding: Option<Arc<Binding>>,
    pub playlist_shuffle: ShufflePlan,
    pub active_stream_meta: Option<ActiveStreamMeta>,
    pub resolved_timeline: Option<(Arc<Binding>, Vec<HeatRange>, Vec<SkipRange>)>,
}

impl StreamPlaybackState {
    pub fn current_binding(&self) -> Option<&Arc<Binding>> {
        self.active_binding.as_ref().filter(|b| b.is_live())
    }

    pub fn clear_meta_for(&mut self, pid: Option<&str>, sid: Option<&str>) -> bool {
        if self
            .active_stream_meta
            .as_ref()
            .is_some_and(|meta| meta.matches_source(pid, sid))
        {
            self.active_binding = None;
            self.active_stream_meta = None;
            return true;
        }
        false
    }

    pub fn clear_playlist(&mut self) {
        self.playlist_revision = self.playlist_revision.wrapping_add(1);
        self.playlist_budget = None;
        self.playlist_snapshot = None;
        self.playlist_start = None;
        self.playlist_folder = None;
        self.playlist_anchor = None;
        self.playlist = Vec::new();
        self.playlist_binding = None;
        self.playlist_current = None;
        self.playlist_shuffle.clear();
    }

    pub fn clear_resolved_timeline(&mut self) {
        self.resolved_timeline = None;
    }

    pub fn reconcile_live(&mut self, window: &WindowSession) -> bool {
        let mut meta_cleared = false;
        if self.active_binding.as_ref().is_some_and(|b| !b.is_live()) {
            self.active_binding = None;
            meta_cleared = self.active_stream_meta.take().is_some();
        }
        if self.playlist_binding.as_ref().is_some_and(|b| !b.is_live()) {
            self.clear_playlist();
        }
        if self
            .resolved_timeline
            .as_ref()
            .is_some_and(|(b, _, _)| !b.is_live())
        {
            self.resolved_timeline = None;
        }
        if let Some(pid) = self
            .active_stream_meta
            .as_ref()
            .and_then(|m| m.plugin_id.clone())
            && !window
                .list()
                .iter()
                .any(|p| p.id == pid && p.enabled && p.status == PluginStatus::Ready)
        {
            meta_cleared = self.clear_meta_for(Some(&pid), None);
        }
        meta_cleared
    }
}

/// Resolves active stream variant list giving priority to fresh stream-resolved variants
/// over cached browse-page entry variants.
pub(super) fn prefer_fresh_stream_variants(
    stream_variants: Vec<StreamVariant>,
    entry_variants: Vec<StreamVariant>,
) -> Vec<StreamVariant> {
    if !stream_variants.is_empty() {
        stream_variants
    } else {
        entry_variants
    }
}

pub fn resolve_playlist_current(
    playlist: &[PlaylistEntry],
    playback_source_id: Option<&str>,
    playback_entry_id: Option<&str>,
    requested: Option<(&str, &str)>,
) -> Option<usize> {
    // The resolver can override either coordinate independently.
    let source_id = playback_source_id.or(requested.map(|(source, _)| source));
    let entry_id = playback_entry_id.or(requested.map(|(_, entry)| entry))?;
    let mut matching = playlist
        .iter()
        .enumerate()
        .filter(|(_, p)| source_id.is_none_or(|sid| p.source_id == sid) && p.entry_id == entry_id);
    match matching.next() {
        Some((index, _)) if matching.next().is_none() => Some(index),
        // The existing parent-entry contract starts at the first child, but a
        // repeated explicit target cannot select an occurrence by identity.
        None if playback_entry_id.is_none() && !playlist.is_empty() => Some(0),
        _ => None,
    }
}

pub(super) fn find_plugin_playlist_index_any(
    playlist: &[PlaylistEntry],
    playlist_plugin_id: &str,
    stream_plugin_id: Option<&str>,
    playlist_current: Option<usize>,
    current_uri: Option<&MediaUri>,
) -> Option<usize> {
    if playlist.is_empty() {
        return None;
    }
    match current_uri {
        Some(MediaUri::Local(_) | MediaUri::Archive { .. }) => return None,
        Some(MediaUri::Plugin { plugin_id, .. }) if plugin_id != playlist_plugin_id => {
            return None;
        }
        Some(MediaUri::HttpUrl(_)) | None if stream_plugin_id != Some(playlist_plugin_id) => {
            return None;
        }
        _ => {}
    }
    playlist_current.filter(|&index| index < playlist.len())
}

pub fn find_plugin_playlist_index(
    playlist: &[PlaylistEntry],
    playlist_plugin_id: &str,
    stream_plugin_id: Option<&str>,
    playlist_current: Option<usize>,
    current_uri: Option<&MediaUri>,
) -> Option<usize> {
    if playlist.len() <= 1 {
        return None;
    }
    find_plugin_playlist_index_any(
        playlist,
        playlist_plugin_id,
        stream_plugin_id,
        playlist_current,
        current_uri,
    )
}

pub fn remote_search_query(supports_search: bool, raw: &str) -> Option<String> {
    supports_search
        .then(|| raw.trim())
        .filter(|q| !q.is_empty())
        .map(str::to_owned)
}

pub const fn should_suppress_playback_error_toast(
    media_load_pending: bool,
    scoped_released: bool,
) -> bool {
    media_load_pending || scoped_released
}

pub const fn should_record_progress(resume_playback: bool, scoped_released: bool) -> bool {
    resume_playback && !scoped_released
}

/// A catalog ticket remains the target of favorites, queue actions and retries.
/// Only progress follows the actual playable item returned by that ticket.
pub(super) fn progress_uri(plugin_id: &str, (source, entry): &(String, String)) -> MediaUri {
    MediaUri::Plugin {
        plugin_id: plugin_id.to_owned(),
        source_id: source.clone(),
        entry_id: entry.clone(),
    }
}

impl super::PluginController {
    /// Map the active ticket to its actual episode for both saving and reset detection.
    pub(crate) fn playback_record_uri(&self, mut uri: MediaUri) -> Option<MediaUri> {
        if let MediaUri::Plugin {
            plugin_id,
            source_id,
            entry_id,
        } = &uri
        {
            let meta = self.active_stream_meta()?;
            if !meta.matches_source(Some(plugin_id), Some(source_id))
                || meta.entry_id.as_deref() != Some(entry_id.as_str())
            {
                return None;
            }
            if let Some(child) = &meta.resolved_child {
                uri = progress_uri(plugin_id, child);
            }
        }
        Some(uri)
    }

    pub(crate) fn player_progress(&self, player: &impl SessionPort) -> Option<PlayerProgress> {
        match player.progress()? {
            PlayerProgress::Uri { uri, pos, dur, eof } => Some(PlayerProgress::Uri {
                uri: self.playback_record_uri(uri)?,
                pos,
                dur,
                eof,
            }),
            local => Some(local),
        }
    }

    pub(super) fn save_player_progress_sync<P: SessionPort>(
        &self,
        ctx: &mut super::PluginContext<'_, P>,
    ) {
        if !ctx.settings.privacy_mode
            && should_record_progress(ctx.settings.resume_playback, self.stream.scoped_released)
            && let Some(progress) = self.player_progress(ctx.player)
        {
            progress.remember(ctx.store);
        }
        if ctx.store.is_dirty() {
            ctx.store.save();
        }
    }
}

pub(super) fn validate_resolve_args(
    source_id: &str,
    entry_id: &str,
    variant: Option<&str>,
) -> bool {
    iris_api::is_valid_id(source_id)
        && !entry_id.is_empty()
        && entry_id.len() <= 4096
        && !entry_id.chars().any(char::is_control)
        && variant
            .is_none_or(|v| !v.is_empty() && v.len() <= 256 && !v.chars().any(char::is_control))
}

pub(super) fn select_url_resolver(
    window: &WindowSession,
    url: &str,
    selected: &str,
    locale: iris_core::locale::UiLocale,
) -> Result<Option<(String, String)>, OpenUrlOutcome> {
    let matches = window.url_resolvers(Some(url));
    let plugin = match selected {
        "direct" => None,
        "auto" | "" if matches.len() > 1 => {
            return Err(OpenUrlOutcome::ValidationError(
                locale
                    .pick(
                        "多个插件匹配此地址，请选择打开方式",
                        "Multiple plugins match this URL; choose how to open it",
                    )
                    .into(),
            ));
        }
        "auto" | "" => matches.first().map(|(id, _)| id.clone()),
        id if window.url_resolvers(None).iter().any(|(p, _)| p == id) => Some(id.into()),
        _ => {
            return Err(OpenUrlOutcome::ValidationError(
                locale
                    .pick(
                        "所选解析插件已不可用",
                        "Selected resolver plugin is unavailable",
                    )
                    .into(),
            ));
        }
    };
    if let Some(plugin) = plugin {
        let Ok(parsed) = validate_stream_url(url) else {
            return Err(OpenUrlOutcome::ValidationError(
                locale
                    .pick(
                        "请输入合法的 HTTP/HTTPS 地址",
                        "Enter a valid HTTP/HTTPS URL",
                    )
                    .into(),
            ));
        };
        if !parsed.username().is_empty() || parsed.password().is_some() {
            return Err(OpenUrlOutcome::ValidationError(
                locale
                    .pick(
                        "解析地址不能内嵌账号密码，请通过插件登录",
                        "URL cannot embed credentials; sign in through the plugin",
                    )
                    .into(),
            ));
        }
        if let Err(error) = window.precheck_capability(&plugin, Capability::UrlResolver) {
            let can_lazy_activate = error == ErrorCode::Backpressure
                && window.list().iter().any(|info| {
                    info.id == plugin
                        && info.enabled
                        && matches!(
                            info.status,
                            PluginStatus::Dormant | PluginStatus::Loading | PluginStatus::Ready
                        )
                        && info.has_capability(Capability::UrlResolver)
                });
            if !can_lazy_activate {
                let prefix = locale.pick("解析请求未能提交", "Resolve request rejected");
                return Err(OpenUrlOutcome::ValidationError(format!(
                    "{prefix} · {}",
                    crate::i18n::error_code_label(locale, error)
                )));
            }
        }
        Ok(Some((plugin, parsed.to_string())))
    } else {
        let trimmed = url.trim();
        if trimmed.contains("://") && validate_stream_url(trimmed).is_err() {
            return Err(OpenUrlOutcome::ValidationError(
                locale
                    .pick(
                        "仅支持合法的 http:// 或 https:// 媒体地址",
                        "Only valid http:// or https:// media URLs are supported",
                    )
                    .into(),
            ));
        }
        Ok(None)
    }
}

pub(super) fn build_browse_target(
    source_id: &str,
    folder_id: Option<String>,
    query: Option<String>,
    filters: BTreeMap<String, String>,
) -> BrowseTarget {
    BrowseTarget {
        source: source_id.to_owned(),
        folder: folder_id,
        query,
        filters,
    }
}

pub(super) fn should_fallback_error_toast(matched_source: bool, code: ErrorCode) -> bool {
    !matched_source && code != ErrorCode::Cancelled
}

#[cfg(test)]
mod tests {
    use super::{BrowseState, SourceHealth};

    #[test]
    fn browse_state_tracks_source_health_and_eviction() {
        let mut browse = BrowseState::default();
        assert_eq!(browse.source_health("iris.webdav", "nas"), None);

        browse.save_last_seen("iris.webdav", "nas", None);
        assert_eq!(
            browse.source_health("iris.webdav", "nas"),
            Some(SourceHealth::Connected)
        );

        browse.mark_source_failed("iris.webdav", "nas");
        assert_eq!(
            browse.source_health("iris.webdav", "nas"),
            Some(SourceHealth::Failed)
        );
        // Without cached pages, restore_last_seen cleanly reports false.
        assert!(!browse.restore_last_seen("iris.webdav", "nas", Some("/Movies")));

        // Retaining live sources prunes removed non-active sources.
        browse.retain_live_sources(|p, s| !(p == "iris.webdav" && s == "nas"));
        assert_eq!(browse.source_health("iris.webdav", "nas"), None);

        // Evicting a removed source drops health state too.
        browse.mark_source_failed("iris.webdav", "nas-2");
        browse.evict_last_seen(Some("iris.webdav"), Some("nas-2"));
        assert_eq!(browse.source_health("iris.webdav", "nas-2"), None);
    }
}
