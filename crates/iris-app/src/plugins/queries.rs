//! Read-only capability/UI/theme/modal/consent/browse/stream queries and
//! `PlaybackSnapshot` assembly for [`super::PluginController`].

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Instant;

use iris_api::UiThemeSpec;
use iris_api::v2::{
    Capability, ErrorCode, Id, MESSAGE_LIMIT, WireU64,
    enhance::{Chapter as ApiChapter, HeatRange, SkipRange},
    source::{
        PlaybackSnapshot, PlaylistEntry, SourceDescriptor, SourceEntry, SourceEntrySummary,
        SourceFilter,
    },
};
use iris_core::catalog::{QueueOrder, SidebarMode};
use iris_core::media_uri::MediaUri;
use iris_core::player::{AspectMode, Chapter, TrackKind};
use iris_core::settings::Settings;
use iris_core::store::Store;
use iris_plugin_host::{OriginSummary, OverlayFrame, ReviewSummary, WindowSession};

use super::directory::{
    PluginThemeOption, PluginThemeStatus, plugin_theme_display_name, plugin_theme_options,
    plugin_theme_status_for,
};
use super::enhance::timeline_ranges_view;
use super::modal::{PluginModalState, ViewTimerSlot, resolve_modal_timer, resolve_sidebar_timers};
use super::ports::SessionPort;
use super::presets;
use super::sources::ActiveStreamMeta;
use super::{PluginController, TICK_MIN_INTERVAL, WorkspaceSnapshotMeta};

/// Unified read-only view of a browsable plugin media source, merging live
/// [`SourceDescriptor`]s with persisted [`SourceEntrySummary`] entries for
/// `Dormant`/`Loading` plugins so default and custom UIs stay in sync.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PluginMediaSource<'a> {
    pub plugin_id: &'a str,
    pub plugin_name: &'a str,
    pub id: &'a str,
    pub name: &'a str,
    pub subtitle: Option<&'a str>,
    pub icon: Option<&'a str>,
    pub standalone: bool,
    pub configurable: bool,
    pub removable: bool,
}

impl<'a> PluginMediaSource<'a> {
    pub fn from_descriptor(
        plugin_id: &'a str,
        plugin_name: &'a str,
        desc: &'a SourceDescriptor,
    ) -> Self {
        Self {
            plugin_id,
            plugin_name,
            id: &desc.id,
            name: &desc.name,
            subtitle: desc.subtitle.as_deref(),
            icon: desc.icon.as_deref(),
            standalone: desc.configurable || desc.removable,
            configurable: desc.configurable,
            removable: desc.removable,
        }
    }
}

/// Audio stays unreadable in privacy mode, for private media and for external tracks.
pub(super) fn readable_audio_track<P: SessionPort>(player: &P, settings: &Settings) -> Option<i64> {
    if settings.privacy_mode || !player.may_share_current_identity() {
        return None;
    }
    player
        .selected_track(TrackKind::Audio)
        .filter(|track| !track.external)
        .map(|track| track.id)
}

/// Until this window observes SetSources, the persisted summaries can wake
/// a provider. An explicit publication, including an empty one, replaces them.
pub(super) fn fallback_source_summaries(
    window: &WindowSession,
) -> Vec<(&str, &str, &[SourceEntrySummary])> {
    let mut summaries = window.source_summaries();
    summaries.retain(|&(pid, _, _)| {
        !window.list().iter().any(|info| {
            info.id == pid
                && info.sources.as_ref().is_some_and(|sources| sources.dynamic)
                && window.is_synced(pid)
        })
    });
    summaries
}

impl PluginController {
    /// Returns the unified catalog of browsable plugin media sources in stable plugin
    /// catalog order, combining live `media_sources()` with persisted `source_summaries()`
    /// for `Dormant`/`Loading` plugins without duplicating entries already published live.
    pub fn browsable_media_sources(&self) -> Vec<PluginMediaSource<'_>> {
        if self.safe_mode {
            return Vec::new();
        }
        // Both lists follow window catalog order. Live IDs are unique within
        // each plugin, so only build a set when merging fallback summaries.
        let mut live = self.window.media_sources().into_iter().peekable();
        let mut summaries = fallback_source_summaries(&self.window)
            .into_iter()
            .peekable();
        let mut out = Vec::with_capacity(live.len());
        let mut seen = BTreeSet::new();
        for info in self.window.list() {
            let pid = info.id.as_str();
            let merging = summaries.peek().is_some_and(|&(owner, _, _)| owner == pid);
            while let Some((_, name, desc)) = live.next_if(|&(owner, _, _)| owner == pid) {
                if !merging || seen.insert((pid, desc.id.as_str())) {
                    out.push(PluginMediaSource::from_descriptor(pid, name, desc));
                }
            }
            let manifest = info
                .binding
                .as_ref()
                .map(|b| b.manifest.as_ref())
                .or(info.manifest.as_deref());
            let pname = manifest.map_or(pid, |m| m.name.as_str());
            let is_provider = manifest.is_some_and(|m| m.source_provider.is_some());
            while let Some((_, _, entries)) = summaries.next_if(|&(owner, _, _)| owner == pid) {
                for summary in entries {
                    if seen.insert((pid, summary.entry_id.as_str())) {
                        out.push(PluginMediaSource {
                            plugin_id: pid,
                            plugin_name: pname,
                            id: &summary.entry_id,
                            name: &summary.display_name,
                            subtitle: None,
                            icon: summary.icon.as_deref(),
                            standalone: is_provider,
                            configurable: is_provider,
                            removable: is_provider,
                        });
                    }
                }
            }
        }
        out
    }

    /// Requests on-demand activation of a `Dormant` enabled plugin for this window.
    pub fn activate_plugin<P: SessionPort>(
        &self,
        plugin_id: &str,
        player: &P,
        store: &Store,
    ) -> Result<(), ErrorCode> {
        if self.safe_mode {
            return Err(ErrorCode::Denied);
        }
        // StateChanged deliberately ignores position-only changes. Seed WindowOpened
        // from the confirmed player position even if the last seek happened while paused.
        let (read_state, read_chapters) = self.plugin_snapshot_caps(plugin_id);
        if read_state || read_chapters {
            self.window
                .update_snapshot(self.playback_snapshot(player, store))?;
        }
        self.window.activate_plugin(plugin_id)
    }

    /// Releases this window's active UI dependency on `plugin_id` so it may transition to `Standby`.
    pub fn release_plugin_ui(&self, plugin_id: &str) -> Result<(), ErrorCode> {
        if self.safe_mode {
            return Err(ErrorCode::Denied);
        }
        self.window.release_plugin_ui(plugin_id)
    }

    /// Requests a single explicit manual retry for a `FaultSuspended` or auto-paused plugin.
    pub fn retry_suspended_plugin(&self, plugin_id: &str) -> Result<(), ErrorCode> {
        if self.safe_mode {
            return Err(ErrorCode::Denied);
        }
        self.window.retry_suspended_plugin(plugin_id)
    }

    /// Content-addressed immutable package asset lookup strictly keyed by
    /// `(installation_id, content_digest, normalized_path)`.
    pub fn load_plugin_asset(
        &self,
        installation_id: &str,
        content_digest: [u8; 32],
        normalized_path: &str,
    ) -> Option<Arc<[u8]>> {
        if self.safe_mode {
            return None;
        }
        self.window
            .load_package_asset(installation_id, content_digest, normalized_path)
            .or_else(|| {
                self.host
                    .load_package_asset(installation_id, content_digest, normalized_path)
            })
    }

    pub fn viewport_gestures(
        &self,
    ) -> Option<(
        &str,
        &std::collections::BTreeMap<iris_api::v2::ViewportGesture, String>,
    )> {
        if self.safe_mode {
            return None;
        }
        let owner = self.active_stream_meta()?.plugin_id.as_deref()?;
        if self.stream.current_binding()?.installed.plugin_id != owner {
            return None;
        }
        Some((owner, self.window.viewport_gestures(owner)?))
    }

    pub fn gesture_neighbor(&self, next: bool) -> Option<usize> {
        let i = self.stream.playlist_current?;
        if !Arc::ptr_eq(
            self.stream.current_binding()?,
            self.stream.playlist_binding.as_ref()?,
        ) {
            return None;
        }
        let index = if next {
            i.checked_add(1)?
        } else {
            i.checked_sub(1)?
        };
        (index < self.stream.playlist.len()).then_some(index)
    }

    /// Returns all sanitized, capability-enforced workspace presets contributed by enabled plugins.
    pub fn plugin_presets(&self) -> Vec<iris_core::preset::WorkspacePreset> {
        presets::plugin_presets_as_workspace(&self.window)
    }

    pub(crate) fn find_plugin_preset(
        &self,
        full_id: &str,
    ) -> Option<iris_core::preset::WorkspacePreset> {
        presets::find_plugin_preset(&self.window, full_id)
    }

    pub(crate) fn find_plugin_preset_name(&self, full_id: &str) -> Option<String> {
        presets::find_plugin_preset_name(&self.window, full_id)
    }

    pub(crate) fn preset_claims_sidebar(&self, plugin_id: &str) -> bool {
        presets::preset_claims_sidebar(&self.window, plugin_id)
    }

    pub(crate) fn plugin_preset_ids(&self) -> Vec<String> {
        presets::plugin_preset_ids(&self.window)
    }

    /// Whether `plugin_id`'s control-bar contributions (toolbar buttons, status badges)
    /// belong on screen now. A media-source or URL-resolver plugin's controls act on its
    /// own streams, so they show only while that plugin's stream is playing; other
    /// plugins' controls always show.
    pub fn playback_controls_visible(&self, plugin_id: &str) -> bool {
        let provides_media = self.window.list().iter().any(|p| {
            p.id == plugin_id
                && (p.has_capability(Capability::MediaSource)
                    || p.has_capability(Capability::UrlResolver))
        });
        !provides_media || self.window.has_active_stream_for(Some(plugin_id))
    }

    pub fn select_theme(&mut self, theme_id: &str) -> Result<Option<UiThemeSpec>, ErrorCode> {
        let desired = theme_id.strip_prefix("plugin:").map(str::to_owned);
        if self.safe_mode {
            if desired.is_some() {
                return Err(ErrorCode::Denied);
            }
            self.selected_theme_plugin = None;
            self.cached_theme_summary = None;
            return Ok(None);
        }
        self.window.select_theme(desired.clone())?;
        self.selected_theme_plugin = desired;
        let active = self.window.active_theme();
        self.refresh_theme_summary_with(active.as_ref());
        Ok(active)
    }

    pub fn selectable_plugin_themes(&self) -> Vec<PluginThemeOption> {
        plugin_theme_options(self.window.list())
    }

    pub fn plugin_theme_status(&self, plugin_id: &str, active_theme_id: &str) -> PluginThemeStatus {
        self.window
            .list()
            .iter()
            .find(|p| p.id == plugin_id)
            .map_or(PluginThemeStatus::None, |info| {
                plugin_theme_status_for(info, active_theme_id)
            })
    }

    pub(crate) fn active_theme_display_name(&self, active_theme_id: &str) -> Option<String> {
        let active_spec = self.window.active_theme()?;
        let pid = active_theme_id.strip_prefix("plugin:")?;
        Some(plugin_theme_display_name(
            self.window.list(),
            pid,
            Some(&active_spec),
        ))
    }

    pub fn modal(&self) -> &PluginModalState {
        &self.modal
    }

    pub fn modal_mut(&mut self) -> &mut PluginModalState {
        &mut self.modal
    }

    pub fn has_host_consent(&self) -> bool {
        self.consent.has_active()
    }

    pub fn review_summary(&self) -> Option<&Arc<ReviewSummary>> {
        self.consent.review.as_ref().map(|r| &r.summary)
    }

    /// Never compare a candidate with a manifest from another installation or revision.
    pub fn review_previous_manifest(&self) -> Option<&iris_api::v2::Manifest> {
        let prior = self.review_summary()?.previous.as_ref()?;
        let info = self.list().iter().find(|info| info.id == prior.plugin_id)?;
        let (installed, manifest) =
            if let Some(binding) = info.binding.as_ref().filter(|b| b.is_live()) {
                (&binding.installed, binding.manifest.as_ref())
            } else {
                (info.installed.as_ref()?, info.manifest.as_deref()?)
            };
        (manifest.id == prior.plugin_id
            && installed.installation_id == prior.installation_id
            && installed.digest == prior.digest)
            .then_some(manifest)
    }

    pub fn origin_summary(&self) -> Option<&Arc<OriginSummary>> {
        self.consent.origin.as_ref().map(|o| &o.summary)
    }

    pub fn active_consent_id(&self) -> Option<Id> {
        self.consent.active_id()
    }

    pub fn is_consent_busy(&self, id: Id) -> bool {
        self.consent.is_busy(id)
    }

    pub fn insecure_auth(&self) -> bool {
        self.consent.insecure_auth()
    }

    pub fn toggle_insecure_auth(&mut self, origin_id: Id) -> bool {
        self.consent.toggle_insecure_auth(origin_id)
    }

    pub fn keep_identity(&self) -> bool {
        self.consent.keep_identity()
    }

    pub fn toggle_keep_identity(&mut self, review_id: Id) -> bool {
        self.consent.toggle_keep_identity(review_id)
    }

    pub fn active_modal_timer(&self) -> Option<ViewTimerSlot> {
        resolve_modal_timer(self.has_host_consent(), self.window.active_modal_session())
    }

    pub fn sidebar_panel_timers(&self) -> Vec<ViewTimerSlot> {
        resolve_sidebar_timers(
            self.has_host_consent(),
            self.window.active_modal(),
            self.window.sidebar_panel_sessions(),
        )
    }

    pub fn source_entries<'a>(
        &'a self,
        source_id: &'a str,
    ) -> impl Iterator<Item = &'a SourceEntry> {
        self.browse.entries(source_id)
    }

    pub(crate) fn browse_pages_rev(&self) -> u64 {
        self.browse.pages_rev
    }

    /// Looks up a cached `SourceEntry` strictly scoped to `plugin_id`'s active browse view
    /// so cross-plugin entries sharing `source_id`/`entry_id` never bleed metadata or actions.
    pub fn source_entry_for_plugin(
        &self,
        plugin_id: &str,
        source_id: &str,
        entry_id: &str,
    ) -> Option<&SourceEntry> {
        if !self
            .browse
            .view
            .as_ref()
            .is_some_and(|(owner, _)| owner == plugin_id)
        {
            return None;
        }
        self.browse.find_entry(source_id, entry_id)
    }

    /// A favorite can share a URI with a row that now plays a different item.
    pub fn source_entry_for_target(
        &self,
        row: &MediaUri,
        target: &MediaUri,
    ) -> Option<&SourceEntry> {
        let MediaUri::Plugin {
            plugin_id,
            source_id,
            entry_id,
        } = row
        else {
            return None;
        };
        self.source_entry_for_plugin(plugin_id, source_id, entry_id)
            .filter(|entry| {
                matches!(target, MediaUri::Plugin { plugin_id: pid, source_id: sid, entry_id: id }
                if pid == plugin_id && sid == source_id && id == entry.playback_id())
            })
    }

    /// First-page replacements get a new view ID. Appending to a view keeps
    /// existing rows actionable, but retained previews belong to the old view.
    pub fn live_browse_view(&self, active: &super::ActiveSource) -> Option<Id> {
        let super::ActiveSource::Plugin(source) = active else {
            return None;
        };
        let (owner, view) = self.active_browse_view()?;
        let first = self.pages().first()?;
        let binding = self.page_binding()?;
        (first.view == *view
            && owner == &source.plugin_id
            && first.page.source_id == source.source_id
            && first.page.folder_id == source.folder_id
            && binding.installed.plugin_id == *owner
            && binding.is_live())
        .then_some(*view)
    }

    pub fn source_filters(&self) -> &[SourceFilter] {
        &self.browse.source_filters
    }

    pub fn set_source_filter_value(&mut self, filter_id: &str, value: Option<String>) {
        if let Some(f) = self
            .browse
            .source_filters
            .iter_mut()
            .find(|f| f.id == filter_id)
        {
            f.selected = value.clone();
        }
        if let Some(val) = value {
            self.browse.filter_values.insert(filter_id.to_owned(), val);
        } else {
            self.browse.filter_values.remove(filter_id);
        }
    }

    pub fn active_browse_view(&self) -> Option<&(String, Id)> {
        self.browse.view.as_ref()
    }

    pub fn page_binding(&self) -> Option<&Arc<iris_plugin_host::Binding>> {
        self.browse.page_binding.as_ref()
    }

    pub fn pages(&self) -> &[Arc<iris_plugin_host::AcceptedPage>] {
        &self.browse.pages
    }

    pub fn has_pending_resolve(&self) -> bool {
        self.browse.pending_resolve.is_some() || self.has_pending_resolve_intent()
    }

    /// A candidate variant is still resolving, but the current stream owns playback
    /// and its controls and natural end remain live until handoff.
    pub(crate) fn has_pending_media_load(&self) -> bool {
        self.has_pending_resolve() && !self.awaiting_variant_handoff()
    }

    pub fn is_browse_pending(&self, id: iris_api::v2::Id) -> bool {
        self.browse
            .pending_browse
            .as_ref()
            .is_some_and(|p| p.req_id == id)
            || self.catalog_visits.has_request(id)
            || self.pending_group.as_ref().is_some_and(|g| g.request == id)
    }
    pub fn has_pending_browse(&self) -> bool {
        self.browse.pending_browse.is_some() || self.has_pending_browse_intent()
    }

    pub fn has_pending_pagination(&self) -> bool {
        self.browse
            .pending_browse
            .as_ref()
            .is_some_and(|r| r.append)
    }

    pub(crate) fn change_timed_text(&mut self, key: u64, delta_ms: Option<i64>) -> bool {
        self.window.change_timed_text(key, delta_ms)
    }

    pub(crate) fn opening_variant(&self) -> bool {
        self.stream
            .opening
            .as_ref()
            .is_some_and(|opening| opening.request.intent.switching())
    }

    pub fn active_stream_meta(&self) -> Option<&ActiveStreamMeta> {
        self.stream.active_stream_meta.as_ref()
    }

    pub fn clear_active_stream_meta(&mut self) {
        self.stream.active_binding = None;
        self.stream.active_stream_meta = None;
    }

    pub fn scoped_released(&self) -> bool {
        self.stream.scoped_released
    }

    pub fn playlist(&self) -> &[PlaylistEntry] {
        &self.stream.playlist
    }

    pub(crate) fn playlist_episode_grid(&self) -> Option<&crate::state_util::EpisodeGridLayout> {
        let entries = &self.stream.playlist;
        self.stream
            .episode_grid
            .get_or_init(|| {
                crate::state_util::EpisodeGridLayout::new(entries.iter().map(|e| e.title.as_str()))
            })
            .as_ref()
            .filter(|grid| grid.slot_len() == entries.len())
    }

    pub fn overlay_frame(&self) -> Option<&Arc<OverlayFrame>> {
        self.overlay_frame.as_ref()
    }

    pub fn timeline_ranges(&self) -> Option<(&[HeatRange], &[SkipRange])> {
        timeline_ranges_view(&self.window).or_else(|| {
            let (binding, heat, skip) = self.stream.resolved_timeline.as_ref()?;
            binding
                .is_live()
                .then_some((heat.as_slice(), skip.as_slice()))
        })
    }

    pub fn set_window_fullscreen(&mut self, fullscreen: bool) {
        self.workspace_meta.fullscreen = fullscreen;
    }

    pub(crate) fn workspace_meta_mut(&mut self) -> &mut WorkspaceSnapshotMeta {
        &mut self.workspace_meta
    }

    pub(crate) fn is_tick_due(&self, now: Instant) -> bool {
        self.has_state_listeners()
            && now.saturating_duration_since(self.last_tick) >= TICK_MIN_INTERVAL
    }

    pub(crate) fn is_workspace_event_dirty(&self) -> bool {
        self.last_workspace_event.as_ref().is_none_or(|prev| {
            prev.fullscreen != self.workspace_meta.fullscreen
                || prev.always_on_top != self.workspace_meta.always_on_top
                || prev.sidebar_open != self.workspace_meta.sidebar_open
                || prev.sidebar_mode != self.workspace_meta.sidebar_mode
                || prev.locale != self.workspace_meta.locale
                || prev.theme_mode != self.workspace_meta.theme_mode
                || prev.active_theme_id != self.workspace_meta.active_theme_id
        })
    }

    pub(crate) fn is_queue_event_dirty(&self) -> bool {
        self.last_queue_event != Some(self.workspace_meta.queue_digest())
    }

    pub(super) fn clear_last_state_snapshot(&mut self) {
        self.last_state_snapshot = None;
    }

    pub(super) fn plugin_snapshot_caps(&self, plugin_id: &str) -> (bool, bool) {
        let Some(info) = self
            .window
            .list()
            .iter()
            .find(|p| p.id == plugin_id && p.enabled)
        else {
            return (false, false);
        };
        (
            info.has_capability(Capability::ReadState),
            info.has_capability(Capability::ReadChapters),
        )
    }

    pub(super) fn any_enabled_snapshot_caps(&self) -> (bool, bool) {
        let mut read_state = false;
        let mut read_chapters = false;
        for info in self.window.list() {
            if info.enabled {
                read_state |= info.has_capability(Capability::ReadState);
                read_chapters |= info.has_capability(Capability::ReadChapters);
                if read_state && read_chapters {
                    break;
                }
            }
        }
        (read_state, read_chapters)
    }

    /// Even without escapes or separators a row needs these JSON fields.
    /// Include the first excess row so the host can size the actual message.
    fn chapter_prefix(chapters: &[Chapter]) -> &[Chapter] {
        const MIN_ROW: usize = br#"{"start_ms":"0","title":""}"#.len();
        let mut bytes = 0;
        for (i, chapter) in chapters.iter().enumerate() {
            bytes += MIN_ROW + chapter.title.len();
            if bytes > MESSAGE_LIMIT {
                return &chapters[..=i];
            }
        }
        chapters
    }

    fn chapter_ms(time: f64) -> u64 {
        (time.max(0.) * 1000.).round() as u64
    }

    pub fn api_chapters(chapters: &[Chapter]) -> Vec<ApiChapter> {
        Self::chapter_prefix(chapters)
            .iter()
            .map(|chapter| ApiChapter {
                start_ms: WireU64(Self::chapter_ms(chapter.time)),
                title: chapter.title.clone(),
            })
            .collect()
    }

    pub(super) fn broadcast_state<P: SessionPort>(
        &self,
        player: &P,
        store: &Store,
    ) -> super::BroadcastState {
        super::BroadcastState {
            fields: self.build_playback_snapshot(player, store, false),
            chapters: Arc::clone(&player.state().chapters),
        }
    }

    pub(super) fn snapshot_for_plugin<P: SessionPort>(
        &self,
        plugin_id: &str,
        player: &P,
        store: &Store,
    ) -> Option<PlaybackSnapshot> {
        let (read_state, read_chapters) = self.plugin_snapshot_caps(plugin_id);
        if !read_state && !read_chapters {
            return None;
        }
        if !read_state {
            return Some(PlaybackSnapshot {
                duration: player.state().duration,
                chapters: Self::api_chapters(&player.state().chapters),
                ..PlaybackSnapshot::default()
            });
        }
        Some(self.build_playback_snapshot(player, store, read_chapters))
    }

    pub(super) fn build_playback_snapshot<P: SessionPort>(
        &self,
        player: &P,
        store: &Store,
        include_chapters: bool,
    ) -> PlaybackSnapshot {
        let input = player.playback_snapshot_input();
        let fav = input
            .media_uri
            .as_ref()
            .is_some_and(|u| store.is_favorite(u));
        let st = player.state();
        let mut snap = self.window.playback_snapshot(&input, fav);
        if include_chapters {
            snap.chapters = Self::api_chapters(&player.state().chapters);
        }
        snap.loop_file = st.loop_file;
        snap.on_eof = Some(self.workspace_meta.on_eof.wire_name().to_owned());
        snap.aspect = Some(aspect_wire_name(st.aspect).to_owned());
        snap.rotation = st.rotation as i32;
        snap.hflip = st.hflip;
        snap.vflip = st.vflip;
        snap.audio_delay = st.audio_delay;
        snap.sub_pos = st.sub_pos;
        snap.secondary_subs_visible = st.secondary_subs_visible;
        snap.secondary_sub_track = st.secondary_sub.parse::<i64>().ok();
        snap.ended = st.ended;
        snap.cache_duration = st.cache_duration();
        snap.max_volume = st.max_volume;
        snap.video_fps = self.workspace_meta.video_fps;
        snap.video_codec = self.workspace_meta.video_codec.clone();
        snap.audio_codec = self.workspace_meta.audio_codec.clone();
        snap.fullscreen = self.workspace_meta.fullscreen;
        snap.always_on_top = self.workspace_meta.always_on_top;
        snap.sidebar_open = self.workspace_meta.sidebar_open;
        snap.sidebar_mode = Some(sidebar_wire_name(self.workspace_meta.sidebar_mode).to_owned());
        snap.locale =
            (!self.workspace_meta.locale.is_empty()).then(|| self.workspace_meta.locale.clone());
        snap.theme_mode = (!self.workspace_meta.theme_mode.is_empty())
            .then(|| self.workspace_meta.theme_mode.clone());
        snap.queue_len = self.workspace_meta.queue_len;
        snap.queue_index = self.workspace_meta.queue_index;
        snap.queue_order = Some(queue_order_wire_name(self.workspace_meta.queue_order).to_owned());
        snap
    }

    pub fn playback_snapshot<P: SessionPort>(&self, player: &P, store: &Store) -> PlaybackSnapshot {
        self.build_playback_snapshot(player, store, true)
    }

    pub fn bind_current_file<P: SessionPort>(&self, player: &P, settings: &Settings) {
        let path = player.current().map(std::path::Path::to_owned);
        let track = readable_audio_track(player, settings);
        self.window.set_current_local_file(path, track);
    }

    pub fn source_badge(&self, plugin_id: &str, source_id: &str) -> String {
        let sources = self.window.media_sources();
        let found = sources
            .iter()
            .copied()
            .find(|(pid, _, desc)| *pid == plugin_id && desc.id == source_id)
            .or_else(|| {
                sources
                    .iter()
                    .copied()
                    .find(|(pid, _, _)| *pid == plugin_id)
            });
        if let Some((_, pname, desc)) = found {
            if let Some(badge) = desc
                .badge
                .as_deref()
                .map(str::trim)
                .filter(|b| !b.is_empty())
            {
                return badge.to_owned();
            }
            if !pname.trim().is_empty() {
                return pname.to_owned();
            }
        }
        if let Some(entry) = self.find_source_summary(plugin_id, source_id)
            && !entry.display_name.trim().is_empty()
        {
            return entry.display_name.clone();
        }
        self.locale.pick("插件源", "Plugin Source").into()
    }

    pub fn source_icon_name(&self, plugin_id: &str, source_id: &str) -> Option<String> {
        let sources = self.window.media_sources();
        sources
            .iter()
            .find(|(pid, _, desc)| *pid == plugin_id && desc.id == source_id)
            .or_else(|| sources.iter().find(|(pid, _, _)| *pid == plugin_id))
            .and_then(|(_, _, desc)| desc.icon.clone())
            .or_else(|| {
                self.find_source_summary(plugin_id, source_id)
                    .and_then(|entry| entry.icon.clone())
            })
    }

    pub(super) fn find_source_summary(
        &self,
        plugin_id: &str,
        source_id: &str,
    ) -> Option<&SourceEntrySummary> {
        fallback_source_summaries(&self.window)
            .into_iter()
            .filter(|(pid, _, _)| *pid == plugin_id)
            .flat_map(|(_, _, entries)| entries.iter())
            .find(|entry| entry.entry_id == source_id)
    }
}

fn aspect_wire_name(aspect: AspectMode) -> &'static str {
    match aspect {
        AspectMode::Original => "original",
        AspectMode::Ratio16x9 => "ratio16x9",
        AspectMode::Ratio4x3 => "ratio4x3",
        AspectMode::Ratio21x9 => "ratio21x9",
        AspectMode::FillCrop => "fill_crop",
    }
}

fn sidebar_wire_name(mode: SidebarMode) -> &'static str {
    match mode {
        SidebarMode::Browse => "browse",
        SidebarMode::Playlist => "playlist",
    }
}

fn queue_order_wire_name(order: QueueOrder) -> &'static str {
    match order {
        QueueOrder::Sequential => "sequential",
        QueueOrder::RepeatAll => "repeat_all",
        QueueOrder::Shuffle => "shuffle",
    }
}

impl super::BroadcastState {
    pub(super) fn message(&self, include_chapters: bool) -> PlaybackSnapshot {
        let mut snapshot = self.fields.clone();
        if include_chapters {
            snapshot.chapters = PluginController::api_chapters(&self.chapters);
        }
        snapshot
    }
    pub(super) fn changed(&self, next: &Self) -> bool {
        super::dispatch::state_changed_meaningfully(&self.fields, &next.fields)
            || (!Arc::ptr_eq(&self.chapters, &next.chapters)
                && !Self::chapter_keys(&self.chapters).eq(Self::chapter_keys(&next.chapters)))
    }
    fn chapter_keys(chapters: &[Chapter]) -> impl Iterator<Item = (u64, &str)> {
        PluginController::chapter_prefix(chapters)
            .iter()
            .map(|c| (PluginController::chapter_ms(c.time), c.title.as_str()))
    }
}
