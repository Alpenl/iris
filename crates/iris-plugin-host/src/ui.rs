//! Explicit [`WindowSession`] presentation and stream-lifecycle facade.
//! References keep the runtime's resource leases alive; polling is strictly
//! batch-bounded and never performs filesystem/network I/O or joins workers.
pub(crate) mod collections;
mod components;
mod content;
pub use components::{ComponentKey, ComponentView};
pub use content::ContentReceipt;
mod diagnostics;
mod effects;
mod enhance;
mod overlay_rt;
mod panels;
pub use panels::{PanelMount, PanelUpdate, TextSession};
mod slots;
#[cfg(test)]
pub(crate) use slots::has_opaque_cover_node_refs;
mod snapshot;
mod stream_gate;
mod timed_text;
use super::{
    hub::{Binding, Catalog, Client, Notice, PluginInfo, PluginStatus},
    package::ValidatedWorkbenchBundle,
    requests::BrowseTarget,
    scope::GenerationExt,
    subtitle_transfer::{
        BeginSubtitleTranslationParams, SubtitlePluginIdentity, SubtitleTransferGrant,
    },
};
pub use effects::{
    ActionKind, ActionOrigin, EnhancementOutcome, EnhancementRequest, OverlayStep,
    POLL_ACTION_LIMIT, POLL_EFFECT_LIMIT, POLL_NOTICE_LIMIT, REMOTE_THUMB_LEASE_BYTES,
    REMOTE_THUMB_SCRATCH_BYTES, ReadyAnnotations, ReadyAttachment, ReadyEffect, ReadyMonitorLut,
    ReadyOverlayUpdate, ReadyStreamUpdate, RetainedThumbnail, RevokedEnhancements, TimelineLease,
    WindowAction,
};
use iris_api::v2::{
    Capability, ComponentSlotSpec, ErrorCode, Generation, HostCommand, HostEvent, Id,
    SourceEntrySummary, SubtitleTransferSpec,
    enhance::Chapter as ApiChapter,
    source::{PlaybackSnapshot, SourceDescriptor},
};
use iris_api::{
    CommandSpec, DecorNode, OverlayNode, PluginModal, PresetSpec, SidebarPanel, SourceProviderSpec,
    StatusBadge, ToolbarButton, UiThemeSpec, WorkbenchSpec,
};
use iris_core::player::PlaybackSnapshotInput;
pub use overlay_rt::ThumbnailReceiver;
pub use slots::DirtySlots;
use snapshot::snapshot_from_input;
pub use timed_text::TimedTextFrame;
pub type Event = HostEvent<serde_json::Value>;
use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    sync::{Arc, Mutex, PoisonError},
    time::Instant,
};

#[derive(Default)]
pub struct PollReport {
    pub actions: Vec<WindowAction>,
    pub effects: Vec<ReadyEffect>,
    pub notices: Vec<Notice>,
    pub dirty: DirtySlots,
    /// The active submission was acknowledged or its form was replaced.
    /// Identical content can acknowledge a submission without changing the view.
    pub active_modal_replied: bool,
    pub status_changed: bool,
}
impl PollReport {
    pub fn should_notify_ui(&self, fullscreen: bool, chrome: bool, sidebar: bool) -> bool {
        self.status_changed
            || !self.actions.is_empty()
            || !self.effects.is_empty()
            || !self.notices.is_empty()
            || self.dirty.should_notify_ui(fullscreen, chrome, sidebar)
    }
}

type UiOverrides = Option<UiThemeSpec>;

/// Active plugin theme paired with the owning installation identity and
/// per-window reload generation so UI font registries isolate bundled font
/// assets per `(plugin_id, installation_id, content_digest, generation, slot)`.
#[derive(Clone, Debug, PartialEq)]
pub struct ActivePluginTheme {
    pub plugin_id: String,
    pub installation_id: String,
    pub content_digest: [u8; 32],
    pub generation: u64,
    pub spec: UiThemeSpec,
}

struct RegionUse {
    instance: Id,
    media: Id,
    cancel: iris_base::net::http_client::HttpCancel,
}

impl Drop for RegionUse {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

/// Unified window-scoped plugin facade owning declarative view slots, active
/// [`crate::stream::session::StreamSession`] registration, and bounded [`ReadyEffect`] delivery.
pub struct WindowSession {
    client: Client,
    catalog: Arc<Catalog>,
    catalog_synced: bool,
    ready: BTreeSet<String>,
    panels: RefCell<panels::Panels>,
    slots: BTreeMap<String, slots::Slots>,
    content: content::Content,
    components: BTreeMap<String, components::Use>,
    active_workbench_regions: BTreeMap<(String, String), RegionUse>,
    pub(super) subtitle_session_id: Id,
    pub(super) subtitle_track_revisions: BTreeMap<i64, u64>,
    pub(super) active_subtitle_track_id: Option<i64>,
    pub(super) alive_workbenches: BTreeSet<Id>,
    modal_order: u64,
    selected_theme: Option<String>,
    overrides: RefCell<Option<UiOverrides>>,
    theme_generations: BTreeMap<String, (String, [u8; 32], usize, u64)>,
    next_theme_generation: u64,
    active_stream: Mutex<Option<stream_gate::ActiveStream>>,
    enhance: enhance::EnhancementState,
}

impl WindowSession {
    pub(crate) fn new(client: Client, selected_theme: Option<String>) -> Self {
        let catalog = client.catalog();
        let generation = client.generation();
        let subtitle_session_id = client.window_id();
        let mut session = Self {
            client,
            catalog: catalog.clone(),
            catalog_synced: false,
            ready: BTreeSet::new(),
            panels: RefCell::default(),
            slots: BTreeMap::new(),
            content: Default::default(),
            components: Default::default(),
            active_workbench_regions: BTreeMap::new(),
            subtitle_session_id,
            subtitle_track_revisions: BTreeMap::new(),
            active_subtitle_track_id: None,
            alive_workbenches: BTreeSet::new(),
            modal_order: 0,
            selected_theme,
            overrides: RefCell::new(None),
            theme_generations: BTreeMap::new(),
            next_theme_generation: 1,
            active_stream: Mutex::new(None),
            enhance: enhance::EnhancementState::new(generation),
        };
        let _ = session.sync_theme_generations(&catalog);
        session
    }

    fn sync_theme_generations(&mut self, catalog: &Catalog) -> bool {
        let prev_selected = self
            .selected_theme
            .as_deref()
            .and_then(|id| self.theme_generations.get(id).cloned());
        let mut next = BTreeMap::new();
        for info in &catalog.plugins {
            if !self.is_info_available(info) {
                continue;
            }
            let Some(installed) = info.effective_installed() else {
                continue;
            };
            let binding_ptr = info
                .binding
                .as_ref()
                .filter(|b| b.is_live())
                .map_or(0usize, |b| Arc::as_ptr(b) as usize);
            let generation = match self.theme_generations.get(&info.id) {
                Some((prev_inst, prev_digest, prev_ptr, prev_gen))
                    if *prev_inst == installed.installation_id
                        && *prev_digest == installed.digest
                        && *prev_ptr == binding_ptr =>
                {
                    *prev_gen
                }
                _ => {
                    let g = self.next_theme_generation;
                    self.next_theme_generation = self.next_theme_generation.saturating_add(1);
                    g
                }
            };
            next.insert(
                info.id.clone(),
                (
                    installed.installation_id.clone(),
                    installed.digest,
                    binding_ptr,
                    generation,
                ),
            );
        }
        self.theme_generations = next;
        let now_selected = self
            .selected_theme
            .as_deref()
            .and_then(|id| self.theme_generations.get(id).cloned());
        prev_selected != now_selected
    }

    pub fn is_connected(&self) -> bool {
        self.client.window_id() != Id(0)
    }

    /// Returns a wakeup callback firing whenever the window's plugin inbox is notified.
    pub fn waker(&self) -> Option<Arc<dyn Fn() + Send + Sync>> {
        self.client.waker()
    }

    pub fn is_ready(&self, plugin: &str) -> bool {
        self.client.is_ready(plugin)
    }

    /// Returns `true` only after this window has polled at least once and observed
    /// `plugin` as attached + ready (meaning any replayed global commands such as
    /// `SetTheme` / `SetPreset` have already been applied to this window's slots).
    pub fn is_synced(&self, plugin: &str) -> bool {
        self.catalog_synced && self.enabled(plugin)
    }

    pub fn window_id(&self) -> Id {
        self.client.window_id()
    }

    /// Pin positional queue actions to the revision when their originating
    /// event was sent. The stamp stays on the host side of the Wasm boundary.
    pub fn set_queue_revision(&self, revision: u64) {
        self.client.set_queue_revision(revision);
    }

    pub fn generation(&self) -> Generation {
        self.client.generation()
    }

    pub fn list(&self) -> &[PluginInfo] {
        &self.catalog.plugins
    }

    /// Monotonic `HubWorker` catalog snapshot revision last observed by [`Self::poll`].
    pub fn catalog_revision(&self) -> u64 {
        self.catalog.revision
    }

    /// Constructs a privacy-filtered [`PlaybackSnapshot`] for the current window media generation.
    pub fn playback_snapshot(
        &self,
        input: &PlaybackSnapshotInput,
        favorite: bool,
    ) -> PlaybackSnapshot {
        snapshot_from_input(input, favorite, self.generation().media)
    }

    /// Synchronizes the currently playing local file path across attached `FileExecutor`s.
    /// `audio_track` is the selected embedded track that plugins may read, if any.
    pub fn set_current_local_file(&self, path: Option<PathBuf>, audio_track: Option<i64>) {
        let media = self.generation().media;
        for info in self.list() {
            if let Some((files, generation)) = self.client.file_access(&info.id) {
                let _ = files.set_current_path(media, generation, path.clone(), audio_track);
            }
        }
    }

    /// Prechecks whether `plugin_id` is enabled, ready, and granted `capability` before
    /// committing a media generation advance.
    pub fn precheck_capability(
        &self,
        plugin_id: &str,
        capability: Capability,
    ) -> Result<(), ErrorCode> {
        if self.generation().media.0.checked_add(1).is_none() {
            return Err(ErrorCode::QuotaExceeded);
        }
        if !self.is_connected() {
            return Err(ErrorCode::StaleHandle);
        }
        let Some(info) = self.list().iter().find(|p| p.id == plugin_id) else {
            return Err(ErrorCode::StaleHandle);
        };
        if !info.enabled {
            return Err(ErrorCode::StaleHandle);
        }
        match info.status {
            PluginStatus::Ready => {}
            PluginStatus::FaultSuspended => return Err(ErrorCode::Denied),
            PluginStatus::Failed(code) => return Err(code),
            PluginStatus::Loading | PluginStatus::Dormant => return Err(ErrorCode::Backpressure),
            PluginStatus::Disabled | PluginStatus::Stopping => return Err(ErrorCode::StaleHandle),
        }
        let Some(binding) = info.binding.as_ref().filter(|b| b.is_live()) else {
            return Err(ErrorCode::StaleHandle);
        };
        if !binding.installed.grants.contains(&capability) {
            return Err(ErrorCode::Denied);
        }
        if !self.client.is_ready(plugin_id) {
            return Err(ErrorCode::Backpressure);
        }
        Ok(())
    }

    /// Advances the window's media generation, atomically clearing any registered
    /// [`crate::stream::session::StreamSession`], dynamic workbench regions, and
    /// revoking prior-media enhancement and subtitle translation state.
    pub fn advance_media(&mut self) -> Result<(), ErrorCode> {
        self.clear_active_stream();
        self.active_subtitle_track_id = None;
        self.subtitle_track_revisions.clear();
        self.active_workbench_regions.clear();
        for slots in self.slots.values_mut() {
            slots.clear_workbench_regions();
        }
        if !self.is_connected() {
            self.enhance.reset_for_media(self.generation());
            return Ok(());
        }
        let next = self.generation().next_media()?;
        if let Some(transfers) = self.client.subtitle_transfers() {
            transfers.on_media_changed(self.subtitle_session_id, next.media);
        }
        self.client.advance(next)?;
        self.content.revoke_selections();
        for slots in self.slots.values() {
            slots.cancel_collection(Some(next));
        }
        self.enhance.reset_for_media(self.generation());
        self.sync_subtitle_window_to_hub();
        self.sync_retained_dependencies();
        Ok(())
    }

    /// Advances only the seek counter for the current media generation.
    /// Does NOT invalidate active subtitle translation grants or active streams,
    /// and synchronizes overlay/enhancement seek epochs cleanly.
    pub fn advance_seek(&mut self) -> Result<(), ErrorCode> {
        let old = self.overlay_generation();
        let next_seek = old.seek.0.checked_add(1).ok_or(ErrorCode::QuotaExceeded)?;
        let next = Generation {
            media: old.media,
            seek: Id(next_seek),
            context: old.context,
        };
        if self.is_connected() {
            self.client.advance(next)?;
        }
        self.enhance.on_seek(next);
        self.sync_retained_dependencies();
        Ok(())
    }

    /// Explicitly activates a dormant or standby plugin on demand for this window
    /// (coalescing concurrent multi-window activations into one compile/instantiate).
    pub fn activate_plugin(&self, plugin_id: &str) -> Result<(), ErrorCode> {
        self.client.activate_plugin(plugin_id, true)
    }

    /// Attach for a single pending request. Only live content, tasks and grants
    /// keep the instance running after delivery, so it can return to Standby.
    pub fn wake_for_request(&self, plugin_id: &str) -> Result<(), ErrorCode> {
        self.client.activate_plugin(plugin_id, false)
    }

    /// Releases this window's active UI dependency on `plugin_id` so the host
    /// can transition the plugin to `Standby` once all other dependencies end.
    pub fn release_plugin_ui(&self, plugin_id: &str) -> Result<(), ErrorCode> {
        self.client.release_plugin_ui(plugin_id)
    }

    /// Requests a single explicit manual retry for a `FaultSuspended` or
    /// `runtime_auto_paused` plugin in normal mode.
    pub fn retry_suspended_plugin(&self, plugin_id: &str) -> Result<(), ErrorCode> {
        self.client.retry_suspended_plugin(plugin_id)
    }

    /// Content-addressed immutable package asset lookup strictly keyed by
    /// `(installation_id, content_digest, normalized_path)`.
    pub fn load_package_asset(
        &self,
        installation_id: &str,
        content_digest: [u8; 32],
        normalized_path: &str,
    ) -> Option<Arc<[u8]>> {
        self.client
            .load_package_asset(installation_id, content_digest, normalized_path)
    }

    /// Requests decorative [`DecorNode`] primitives for a declared workbench `ViewNode::Region`.
    /// Enforces [`Capability::ReadChapters`] whenever `chapters` is non-empty.
    pub fn request_workbench_region(
        &mut self,
        instance: Id,
        plugin_id: &str,
        region_id: &str,
        canvas_size: [f32; 2],
        duration_secs: f64,
        chapters: &[ApiChapter],
    ) -> Result<(), ErrorCode> {
        super::validation::identifier(plugin_id)?;
        super::validation::identifier(region_id)?;
        if !self.alive_workbenches.contains(&instance) {
            return Err(ErrorCode::StaleHandle);
        }
        if !canvas_size[0].is_finite()
            || !canvas_size[1].is_finite()
            || canvas_size[0] <= 0.0
            || canvas_size[1] <= 0.0
            || !duration_secs.is_finite()
            || duration_secs < 0.0
        {
            return Err(ErrorCode::InvalidArgument);
        }
        let info = self
            .available_info(plugin_id)
            .ok_or(ErrorCode::StaleHandle)?;
        let has_chapters_cap = info.has_capability(Capability::ReadChapters);
        if !chapters.is_empty() && !has_chapters_cap {
            return Err(ErrorCode::Denied);
        }
        if !info
            .workbench
            .as_ref()
            .is_some_and(|bundle| bundle.has_region(region_id))
        {
            return Err(ErrorCode::InvalidArgument);
        }
        if has_chapters_cap {
            self.client
                .sync_chapters(duration_secs, chapters.to_vec())?;
        }
        let generation = self.generation();
        let installed = info.installed.as_ref().ok_or(ErrorCode::StaleHandle)?;
        let key = (plugin_id.to_owned(), region_id.to_owned());
        if self
            .active_workbench_regions
            .get(&key)
            .is_some_and(|r| r.instance != instance)
        {
            return Err(ErrorCode::BadState);
        }
        let usage = RegionUse {
            instance,
            media: generation.media,
            cancel: Default::default(),
        };
        self.client.send_workbench(
            plugin_id,
            HostEvent::WorkbenchRegionRequest {
                region_id: region_id.to_owned(),
                width: canvas_size[0],
                height: canvas_size[1],
                generation,
                position: 0.0,
                duration: duration_secs,
                paused: false,
            },
            crate::hub::EventOrigin::Bound {
                preset: None,
                installation: installed.installation_id.clone(),
                digest: installed.digest,
                request_scope: crate::scope::EventRequest::Work(usage.cancel.clone()),
            },
        )?;
        // Replace only on admission. Dropping the old use also fences a reply
        // already in the window inbox, including a same-media refresh.
        self.active_workbench_regions.insert(key, usage);
        self.sync_retained_dependencies();
        Ok(())
    }

    /// Returns the currently active decorative nodes for `(plugin_id, region_id)`,
    /// or an empty slice if unset, cleared on media change, or revoked.
    pub fn workbench_region_nodes(&self, plugin_id: &str, region_id: &str) -> &[DecorNode] {
        if !self.enabled(plugin_id) {
            return &[];
        }
        self.slots
            .get(plugin_id)
            .map_or(&[], |slots| slots.workbench_region(region_id))
    }

    /// Allocates and registers a live custom workbench instance identifier for
    /// subtitle transfer lifetime binding.
    pub fn open_workbench_instance(&mut self) -> Result<Id, ErrorCode> {
        let id = Id(super::instance::next_id()?);
        self.alive_workbenches.insert(id);
        self.sync_subtitle_window_to_hub();
        Ok(id)
    }

    /// Closes a custom workbench instance and immediately revokes any active
    /// subtitle translation grants bound to it.
    pub fn close_workbench_instance(&mut self, workbench_instance_id: Id) {
        self.alive_workbenches.remove(&workbench_instance_id);
        self.close_components(workbench_instance_id);
        self.active_workbench_regions
            .retain(|(plugin_id, region_id), usage| {
                if usage.instance != workbench_instance_id {
                    return true;
                }
                if let Some(slots) = self.slots.get_mut(plugin_id) {
                    slots.remove_workbench_region(region_id);
                }
                false
            });
        self.sync_retained_dependencies();
        if let Some(transfers) = self.client.subtitle_transfers() {
            transfers.revoke_workbench(workbench_instance_id);
        }
        self.sync_subtitle_window_to_hub();
    }

    /// Updates the current subtitle track revision; bumping the revision
    /// immediately revokes grants bound to older revisions of `track_id`.
    pub fn set_subtitle_track_revision(&mut self, track_id: i64, revision: u64) {
        self.active_subtitle_track_id = Some(track_id);
        self.subtitle_track_revisions.insert(track_id, revision);
        if let Some(transfers) = self.client.subtitle_transfers() {
            transfers.on_track_revision_changed(self.subtitle_session_id, track_id, revision);
        }
        self.sync_subtitle_window_to_hub();
    }

    /// Explicitly revokes an active subtitle translation grant.
    pub fn revoke_subtitle_translation(&self, grant_id: Id) -> bool {
        self.client
            .subtitle_transfers()
            .is_some_and(|t| t.revoke_grant(grant_id))
    }

    #[cfg(test)]
    pub(crate) fn set_test_subtitle_loopback_target(
        &self,
        approved_endpoint: &str,
        loopback_port: u16,
    ) {
        if let Some(transfers) = self.client.subtitle_transfers() {
            transfers.set_test_loopback_target(approved_endpoint, loopback_port);
        }
    }

    /// Starts a scoped, single-use subtitle translation request (`LocalOnly` or
    /// `HostMediated`), waking a dormant translator plugin on demand.
    pub fn begin_subtitle_translation(
        &mut self,
        mut params: BeginSubtitleTranslationParams,
    ) -> Result<SubtitleTransferGrant, ErrorCode> {
        if !self.is_connected() {
            return Err(ErrorCode::Cancelled);
        }
        let registry = self
            .client
            .subtitle_transfers()
            .ok_or(ErrorCode::Cancelled)?;
        let ledger = self.client.ledger().ok_or(ErrorCode::Cancelled)?;
        let diagnostics = self.client.diagnostics_store();
        let info = self
            .available_info(&params.plugin_id)
            .filter(|p| p.manifest.is_some())
            .ok_or(ErrorCode::StaleHandle)?;
        // Bind both the grant and its deferred delivery to the translator
        // observed by this window, even when a sibling restarts the same package.
        let (installed, origin) = self.client.observed_origin(info, true)?;

        // A delayed confirmation cannot rebind a grant to a different window,
        // media item, subtitle revision or a workbench which has already closed.
        let current = self.generation();
        if (params.session_id != Id(0) && params.session_id != self.subtitle_session_id)
            || params.generation.media != current.media
            || params.media_id != current.media
            || self.subtitle_track_revisions.get(&params.track_id) != Some(&params.track_revision)
            || params
                .workbench_instance_id
                .is_some_and(|id| !self.alive_workbenches.contains(&id))
        {
            return Err(ErrorCode::Denied);
        }
        params.session_id = self.subtitle_session_id;
        // Seeking within this item preserves a track-scoped authorization.
        params.generation = current;

        let issued = registry.begin(
            params,
            SubtitlePluginIdentity {
                installation_id: installed.installation_id.clone(),
                content_digest: installed.digest,
                grants: &installed.grants,
                transfer_spec: installed.subtitle_transfer.as_ref(),
            },
            &ledger,
            diagnostics.as_ref(),
        )?;
        if let Err(err) =
            self.client
                .send_with_options(&info.id, issued.event, origin, true, issued.attachment)
        {
            registry.revoke_request(issued.grant.request_id);
            return Err(err);
        }
        Ok(issued.grant)
    }

    fn sync_subtitle_window_to_hub(&self) {
        self.client.sync_subtitle_window(
            self.subtitle_session_id,
            self.generation().media,
            self.active_subtitle_track_id,
            self.subtitle_track_revisions.clone(),
            self.alive_workbenches.clone(),
        );
    }

    pub fn browse(&self, plugin: &str, target: BrowseTarget) -> Result<(Id, Id), ErrorCode> {
        self.client
            .browse(self.catalog.active_plugin(plugin)?, target)
    }

    pub fn next_page(&self, plugin: &str, view: Id, cursor: &str) -> Result<Id, ErrorCode> {
        self.client
            .next_page(self.catalog.active_plugin(plugin)?, view, cursor)
    }

    pub fn close_view(&self, plugin: &str, view: Id) -> Result<(), ErrorCode> {
        self.client.close_view(plugin, view)
    }

    pub fn resolve(
        &self,
        plugin: &str,
        source: &str,
        folder: Option<String>,
        entry: &str,
        variant: Option<String>,
        next_media: bool,
    ) -> Result<Id, ErrorCode> {
        let request = self.client.resolve(
            self.catalog.active_plugin(plugin)?,
            source,
            folder,
            entry,
            variant,
            next_media,
        )?;
        if let Some(active) = self.live_active_stream()
            && active.plugin_id == plugin
            && let Some(cache) = active.session.factory.video_preloads()
        {
            cache.yield_to_playback();
        }
        Ok(request)
    }

    pub fn resolve_url(&self, plugin: &str, url: &str) -> Result<Id, ErrorCode> {
        self.client
            .resolve_url(self.catalog.active_plugin(plugin)?, url)
    }

    pub fn cancel_request(&self, plugin: &str, request: Id) -> Result<(), ErrorCode> {
        self.client.cancel_request(plugin, request).map(drop)
    }

    /// False only when a live page is already queued and owns completion.
    /// A stale or missing ticket alone must never keep a window waiting.
    pub fn expire_source_request(&self, plugin: &str, request: Id) -> bool {
        self.client.cancel_request(plugin, request) != Ok(false)
    }

    pub fn review_package(&self, path: PathBuf) -> Result<Id, ErrorCode> {
        self.client.review(path)
    }

    pub fn dev_review_path(&self, path: PathBuf) -> Result<Id, ErrorCode> {
        self.client.dev_review_path(path)
    }

    pub fn dev_reload(&self, plugin: &str, path: Option<PathBuf>) -> Result<(), ErrorCode> {
        self.client.dev_reload(plugin, path)
    }

    pub fn dev_source_path(&self, plugin: &str) -> Option<PathBuf> {
        self.client.dev_source_path(plugin)
    }

    pub fn review_github_package(
        &self,
        bytes: Vec<u8>,
        github: Option<super::github::GithubSourceRecord>,
    ) -> Result<Id, ErrorCode> {
        self.client.review_github(bytes, github)
    }

    pub fn apply_github_update(
        &self,
        bytes: Vec<u8>,
        github: super::github::GithubSourceRecord,
        manual: bool,
    ) -> Result<(), ErrorCode> {
        self.client.apply_github_update(bytes, github, manual)
    }

    pub fn set_github_policy(
        &self,
        plugin: &str,
        auto_update: bool,
        unpin: bool,
    ) -> Result<(), ErrorCode> {
        self.client.set_github_policy(plugin, auto_update, unpin)
    }

    pub fn approve_review(
        &self,
        id: Id,
        grants: BTreeSet<Capability>,
        keep_identity: bool,
    ) -> Result<(), ErrorCode> {
        self.client.approve(id, grants, keep_identity)
    }

    pub fn dismiss_review(&self, id: Id) -> Result<(), ErrorCode> {
        self.client.dismiss_review(id)
    }

    pub fn confirm_origin(
        &self,
        id: Id,
        allow: bool,
        insecure_auth: bool,
    ) -> Result<(), ErrorCode> {
        self.client.confirm_origin(id, allow, insecure_auth)
    }

    pub(super) fn is_info_available(&self, info: &PluginInfo) -> bool {
        info.enabled
            && matches!(
                info.status,
                PluginStatus::Dormant | PluginStatus::Loading | PluginStatus::Ready
            )
    }

    pub(super) fn available_info(&self, id: &str) -> Option<&PluginInfo> {
        self.catalog
            .plugins
            .iter()
            .find(|p| p.id == id && self.is_info_available(p))
    }

    fn binding_ready(ready: &BTreeSet<String>, binding: &Binding) -> bool {
        binding.is_live() && ready.contains(&binding.installed.installation_id)
    }

    fn is_info_enabled(&self, info: &PluginInfo) -> bool {
        info.enabled
            && info.status == PluginStatus::Ready
            && info
                .binding
                .as_ref()
                .is_some_and(|b| Self::binding_ready(&self.ready, b))
    }

    pub(super) fn enabled(&self, id: &str) -> bool {
        self.catalog
            .plugins
            .iter()
            .any(|p| p.id == id && self.is_info_enabled(p))
    }

    fn enabled_slots(&self) -> impl Iterator<Item = (&str, &slots::Slots)> {
        self.slots
            .iter()
            .filter(|(id, _)| self.enabled(id))
            .map(|(id, s)| (id.as_str(), s))
    }

    pub(super) fn binding(&self, id: &str) -> Option<&Arc<Binding>> {
        self.catalog
            .plugins
            .iter()
            .find(|p| p.id == id)
            .and_then(|p| p.binding.as_ref())
            .filter(|b| b.is_live())
    }

    /// The last committed vertical gesture is a scheduling hint only.
    pub fn note_video_swipe(&self, gesture: iris_api::v2::ViewportGesture) {
        if let Some(active) = self.live_active_stream()
            && let Some(cache) = active.session.factory.video_preloads()
        {
            cache.note_swipe(gesture);
        }
    }

    /// Wake for the second preview even if no other plugin events arrive.
    pub fn video_preload_deadline(&self) -> Option<Instant> {
        self.live_active_stream()?
            .session
            .factory
            .video_preloads()?
            .notification_deadline(self.generation())
    }

    /// A cached first frame belonging to this window and the current media.
    pub fn swipe_frame(
        &self,
        gesture: iris_api::v2::ViewportGesture,
    ) -> Option<(Id, Arc<iris_core::player::PreviewFrame>)> {
        let active = self.live_active_stream()?;
        let cache = active.session.factory.video_preloads()?;
        let generation = self.generation();
        if cache.expedite(generation, gesture)
            && let Some(wake) = self.waker()
        {
            wake();
        }
        cache.frame(generation, gesture)
    }

    /// Bounded, non-blocking poll draining at most [`POLL_NOTICE_LIMIT`] notices,
    /// [`POLL_ACTION_LIMIT`] guest commands, and [`POLL_EFFECT_LIMIT`] [`ReadyEffect`]s.
    pub fn poll(&mut self) -> PollReport {
        self.poll_with_retirements(&mut |_| {})
    }

    /// Retire cached data before processing replies from a replacement. An
    /// uninstall and reinstall can occur entirely between two window polls.
    pub fn poll_with_retirements(&mut self, retire: &mut dyn FnMut(&str)) -> PollReport {
        let mut report = PollReport::default();
        let prior_modal = self.modal_order_in_slots();
        let (notices, ready) = self
            .client
            .poll_bounded(POLL_NOTICE_LIMIT, POLL_ACTION_LIMIT);
        if ready != self.ready {
            self.ready = ready;
            report.status_changed = true;
            report.dirty.merge(DirtySlots::all());
        }
        let catalog = self.client.catalog();
        let needs_initial_seed = !self.catalog_synced
            && catalog
                .plugins
                .iter()
                .any(|p| p.status == PluginStatus::Ready);
        self.catalog_synced = true;
        if catalog.revision != self.catalog.revision || needs_initial_seed {
            let sources_changed = needs_initial_seed
                || catalog_sources_changed(&self.catalog.plugins, &catalog.plugins);
            let status_changed = needs_initial_seed
                || catalog_status_changed(&self.catalog.plugins, &catalog.plugins);
            let mut removed = Vec::new();
            for (id, slots) in &self.slots {
                let current = catalog.plugin(id);
                if current.is_none_or(|p| {
                    !p.enabled
                        || p.status != PluginStatus::Ready
                        || p.binding
                            .as_ref()
                            .is_none_or(|b| !Arc::ptr_eq(&slots.binding, b) || !b.is_live())
                }) {
                    let revoke_stream = current.is_none_or(|p| {
                        !p.enabled
                            || p.binding
                                .as_ref()
                                .is_none_or(|b| !Arc::ptr_eq(&slots.binding, b) || !b.is_live())
                    });
                    removed.push((id.clone(), revoke_stream));
                }
            }
            for (id, revoke_stream) in removed {
                self.content.detach(&id);
                self.slots.remove(&id);
                self.active_workbench_regions
                    .retain(|(plugin_id, _), _| plugin_id != &id);
                if revoke_stream {
                    self.clear_active_stream_for_plugin(&id);
                }
                report.dirty.merge(DirtySlots::all());
            }
            for info in &catalog.plugins {
                if info.status == PluginStatus::Ready
                    && let Some(binding) = &info.binding
                    && binding.is_live()
                    && !self.slots.contains_key(&info.id)
                {
                    self.slots
                        .insert(info.id.clone(), slots::Slots::new(binding.clone()));
                    report.dirty.merge(DirtySlots::all());
                }
            }
            if status_changed {
                for info in &self.catalog.plugins {
                    if !info.enabled || info.installed.is_none() {
                        continue;
                    }
                    let current = catalog.plugin(&info.id);
                    if current.is_some_and(|p| info.same_activation(p)) {
                        continue;
                    }
                    self.enhance.pending_annotation_grants.remove(&info.id);
                    report.dirty.panels = true;
                    // A failed load must still report its own error to pending callers.
                    if !matches!(
                        current.map(|p| &p.status),
                        Some(PluginStatus::Failed(_) | PluginStatus::FaultSuspended)
                    ) {
                        retire(&info.id);
                    }
                }
                report.status_changed = true;
            }
            if sources_changed {
                report.dirty.sources = true;
            }
            if self.sync_theme_generations(&catalog) {
                report.dirty.theme = true;
            }
            if status_changed || report.dirty.theme {
                self.overrides.borrow_mut().take();
            }
            self.catalog = catalog;
        }
        let current_generation = self.generation();
        self.flush_pending_annotation_grants(current_generation.media, &mut report);
        for notice in notices {
            let Notice::Commands(batch) = notice else {
                report.notices.push(notice);
                continue;
            };
            if !batch.binding.is_live() || batch.update.is_cancelled() {
                continue;
            }
            let id = &batch.binding.installed.plugin_id;
            // Only the admitted source can spend this window's read-ahead budget.
            // A stale batch cannot start work after playback has moved on.
            if batch.update.generation == current_generation
                && let Some(videos) = batch.indices.iter().rev().find_map(|&index| {
                    match &batch.update.commands[index] {
                        HostCommand::PreloadVideos {
                            videos,
                            swipe_targets,
                        } => Some((videos.as_slice(), swipe_targets)),
                        _ => None,
                    }
                })
                && let Some(active) = self.live_active_stream()
                && Arc::ptr_eq(&active.binding, &batch.binding)
            {
                active.session.factory.preload_videos(
                    videos,
                    current_generation,
                    active.session.cancellation(),
                    self.client.waker(),
                );
            }
            let submission = batch.update.modal_submission();
            let foreground = submission.and_then(|_| self.modal_order_in_slots());
            let state = self
                .slots
                .entry(id.clone())
                .or_insert_with(|| slots::Slots::new(batch.binding.clone()));
            if !Arc::ptr_eq(&state.binding, &batch.binding) {
                continue;
            }
            let is_selected_theme = self.selected_theme.as_deref() == Some(id.as_str());
            // Judge the entire reply before CloseModal releases its own form.
            // Other contributions in a late reply (status, sidebar, etc.) remain independent.
            let stale_form = submission.is_some_and(|owner| owner.strong_count() == 0);
            for index in batch.indices {
                let command = &batch.update.commands[index];
                if stale_form
                    && matches!(
                        command,
                        HostCommand::OpenModal { .. }
                            | HostCommand::CloseModal { .. }
                            | HostCommand::ShowToast { .. }
                    )
                {
                    continue;
                }
                if self
                    .panels
                    .get_mut()
                    .apply(&self.client, &batch.binding, &batch.update, command)
                {
                    if let HostCommand::SetDockPanel {
                        mount_id, widgets, ..
                    } = command
                    {
                        state.adopt_panel(*mount_id, widgets, batch.update.generation);
                    }
                    report.dirty.panels = true;
                    continue;
                }
                if self.content.receive(&batch.binding, command) {
                    report.dirty.sidebar = true;
                    report.dirty.panels = true;
                    report.dirty.component = true;
                    continue;
                }
                if state.receive_collection(current_generation, command, &mut report.dirty) {
                    continue;
                }
                let mut order = self.modal_order;
                if let HostCommand::OpenModal { .. } = command {
                    if submission.is_some() && foreground != Some(state.modal_order) {
                        // A different form opened while this one was submitting.
                        // Update the covered form in place, without taking focus.
                        order = state.modal_order;
                    } else {
                        report.active_modal_replied |= submission.is_some();
                        self.modal_order = self.modal_order.saturating_add(1);
                        order = self.modal_order;
                    }
                }
                if !state.apply(
                    &batch.update,
                    index,
                    order,
                    is_selected_theme,
                    &mut report.dirty,
                    |region_id, media_gen| {
                        self.active_workbench_regions
                            .get(&(id.clone(), region_id.to_owned()))
                            .is_some_and(|usage| usage.media == media_gen)
                            && media_gen == current_generation.media
                    },
                ) && let Some(action) =
                    effects::classify_command(&batch.binding, &batch.update, index)
                    && action.is_live(current_generation)
                {
                    report.actions.push(action);
                }
            }
        }
        if let Some(active) = self.live_active_stream()
            && active
                .binding
                .manifest
                .api_version
                .as_deref()
                .and_then(iris_api::ApiVersion::parse)
                .is_some_and(|v| v.supports(iris_api::PORTRAIT_PLAYBACK_API))
            && active.binding.manifest.viewport_gestures.keys().any(|g| {
                use iris_api::v2::ViewportGesture;
                matches!(g, ViewportGesture::SwipeUp | ViewportGesture::SwipeDown)
            })
            && let Some(cache) = active.session.factory.video_preloads()
        {
            for (preload_id, resource) in cache.notifications(current_generation, Instant::now()) {
                let _ = self.client.send(
                    &active.plugin_id,
                    HostEvent::VideoPreloaded {
                        preload_id,
                        resource,
                    },
                );
            }
        }
        self.reconcile_panels(&mut report.dirty);
        self.poll_components(&mut report);
        self.reconcile_collections(&mut report.dirty);
        // Catalogue invalidations and closing a background modal do not change
        // the active form. Receipts are consumed separately by the submitter.
        report.dirty.modal = report.dirty.modal && prior_modal != self.modal_order_in_slots();
        report.effects = self.drain_ready_effects(current_generation);
        if report.dirty.theme {
            self.overrides.borrow_mut().take();
        }
        self.sync_retained_dependencies();
        report
    }

    pub(super) fn sync_retained_dependencies(&self) {
        let mut owners = BTreeSet::new();
        let resolve_owner = |plugin_id: &str| -> Option<String> {
            self.catalog
                .plugins
                .iter()
                .find(|p| p.id == plugin_id)
                .and_then(|p| {
                    p.binding
                        .as_ref()
                        .map(|b| b.installed.installation_id.clone())
                        .or_else(|| p.installed.as_ref().map(|i| i.installation_id.clone()))
                })
        };
        for slots in self.slots.values() {
            if slots.has_active_content() {
                owners.insert(slots.binding.installed.installation_id.clone());
            }
        }
        owners.extend(self.panels.borrow().owners());
        owners.extend(self.components.values().map(|u| u.session.owner.clone()));
        for (plugin_id, _) in self.active_workbench_regions.keys() {
            if let Some(owner) = resolve_owner(plugin_id) {
                owners.insert(owner);
            }
        }
        for (owner, grants) in &self.enhance.selections {
            if grants.has_live_grants() {
                owners.insert(owner.clone());
            }
        }
        for plugin_id in self.enhance.pending_annotation_grants.keys() {
            if let Some(owner) = resolve_owner(plugin_id) {
                owners.insert(owner);
            }
        }
        if let Some(owner) = &self.enhance.lut_owner {
            owners.insert(owner.clone());
        }
        if let Some(lease) = &self.enhance.timeline {
            owners.insert(lease.owner().to_owned());
        }
        owners.extend(self.enhance.text.tracks.iter().map(|t| t.owner.clone()));
        if let Some(bank) = &self.enhance.bank {
            if let Ok(guard) = bank.try_lock() {
                owners.extend(guard.active_owners());
            } else {
                owners.extend(self.enhance.bindings.keys().cloned());
                owners.extend(self.enhance.pending_overlay_revocations.iter().cloned());
            }
        }
        {
            let ready = self
                .enhance
                .ready
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            for (owner, _) in ready.pending.keys() {
                owners.insert(owner.clone());
            }
            for item in &ready.items {
                owners.insert(item.owner().to_owned());
            }
        }
        self.client.set_retained_session_owners(owners);
    }

    fn sent(plugin: Option<&str>, result: Result<(), ErrorCode>) -> PollReport {
        let mut report = PollReport::default();
        if let Err(code) = result {
            report.notices.push(Notice::Error {
                plugin: plugin.map(str::to_owned),
                request: None,
                code,
                message: None,
            });
        }
        report
    }

    /// Neither text nor a receipt carries click authority. Bind both ends before enqueueing.
    pub fn send_delivery(
        &self,
        sender: &ActionOrigin,
        recipient: &crate::Installed,
        event: HostEvent<serde_json::Value>,
    ) -> Result<iris_base::rt::CancelToken, ErrorCode> {
        use crate::scope::EventRequest;
        let cancel = iris_base::rt::CancelToken::default();
        let request_scope = match &event {
            HostEvent::DependencyAvailability { .. } | HostEvent::DeliveryResult { .. }
                if recipient == &sender.binding.installed =>
            {
                match &sender.submission {
                    Some(submission) => EventRequest::Modal {
                        submission: submission.clone(),
                        cancel: Some(cancel.clone()),
                    },
                    None => EventRequest::Work(cancel.clone()),
                }
            }
            // Only the sending plugin can acknowledge its own submission.
            HostEvent::ReceiveText { .. } => EventRequest::Work(cancel.clone()),
            _ => return Err(ErrorCode::Denied),
        };
        sender.binding.link_request(&cancel)?;
        if let Some(binding) = self.binding(&recipient.plugin_id) {
            binding.link_request(&cancel)?;
        }
        self.client.send_workbench(
            &recipient.plugin_id,
            event,
            crate::hub::EventOrigin::Bound {
                preset: None,
                installation: recipient.installation_id.clone(),
                digest: recipient.digest,
                request_scope,
            },
        )?;
        Ok(cancel)
    }

    pub fn send_to(&self, plugin: &str, event: HostEvent<serde_json::Value>) -> PollReport {
        Self::sent(Some(plugin), self.send_event(plugin, event, false))
    }

    /// Dispatches a user-initiated interactive event (`Command`, clicked `Action`,
    /// `ModalSubmit`, or `SourceEntryAction`) that permits `CopyToClipboard` / `ActivatePreset`.
    pub fn send_user_event(&self, plugin: &str, event: HostEvent<serde_json::Value>) -> PollReport {
        if let HostEvent::Command { id, .. } | HostEvent::Action { id, .. } = &event
            && self.component_command_busy(plugin, id)
        {
            return Self::sent(Some(plugin), Err(ErrorCode::Backpressure));
        }
        Self::sent(Some(plugin), self.send_event(plugin, event, true))
    }

    /// Dispatches `HostEvent::PresetActivated` exclusively to the owning plugin.
    /// Pure declarative plugins without `plugin.wasm` are silently skipped.
    pub fn send_preset_activated(&self, plugin: &str) -> PollReport {
        if !self
            .available_info(plugin)
            .and_then(|p| p.manifest.as_ref())
            .is_some_and(|m| m.entry.is_some())
        {
            return PollReport::default();
        }
        self.send_to(plugin, HostEvent::PresetActivated)
    }

    /// Dispatches `HostEvent::PresetDeactivated` exclusively to the owning plugin.
    /// Pure declarative plugins without `plugin.wasm` are silently skipped.
    pub fn send_preset_deactivated(&self, plugin: &str) -> PollReport {
        if self
            .binding(plugin)
            .is_none_or(|b| b.manifest.entry.is_none())
        {
            return PollReport::default();
        }
        self.send_to(plugin, HostEvent::PresetDeactivated)
    }

    /// Media-open authorizations are window-local, opt-in and bound to installed bytes.
    pub fn media_trigger(&self, info: &PluginInfo) -> Option<iris_api::MediaKind> {
        self.client.media_trigger(info)
    }

    pub fn set_media_trigger(
        &self,
        plugin: &str,
        installation: &str,
        digest: [u8; 32],
        kind: Option<iris_api::MediaKind>,
    ) -> Result<(), ErrorCode> {
        self.client
            .set_media_trigger(plugin, installation, digest, kind)
    }

    /// Refresh the window's snapshot without sending an event to already active plugins.
    pub fn update_snapshot(&self, snapshot: PlaybackSnapshot) -> Result<(), ErrorCode> {
        self.client.update_snapshot(snapshot)
    }

    pub fn broadcast(&self, event: Event) -> PollReport {
        let mut report = PollReport::default();
        let recipients = self
            .catalog
            .plugins
            .iter()
            .filter_map(|info| {
                // A media trigger can wake a dormant plugin. An attached plugin
                // with a trigger must still get a single, non-interactive event.
                if let HostEvent::MediaOpened { snapshot, .. } = &event
                    && let Some(kind) = snapshot.kind
                    && self.client.media_trigger(info) == Some(kind)
                {
                    return Some((info.id.as_str(), true));
                }
                let binding = info.binding.as_ref()?;
                (self.is_info_enabled(info)
                    && binding.manifest.entry.is_some()
                    && crate::runtime::accepts_broadcast(
                        &event,
                        &binding.installed.grants,
                        &binding.manifest.subscribe_events,
                    ))
                .then_some((info.id.as_str(), false))
            })
            .collect::<Vec<_>>();
        self.client.broadcast(event, &recipients, |plugin, result| {
            report.notices.extend(Self::sent(plugin, result).notices);
        });
        report
    }

    pub fn set_enabled_with_snapshot(
        &self,
        id: &str,
        enabled: bool,
        snapshot: PlaybackSnapshot,
    ) -> PollReport {
        if !enabled {
            self.clear_active_stream_for_plugin(id);
        }
        let result = self
            .update_snapshot(snapshot)
            .and_then(|_| self.client.set_enabled(id, enabled));
        Self::sent(Some(id), result)
    }

    pub fn uninstall(&self, id: &str, keep_data: bool) -> PollReport {
        // Pin what this window displayed, even if a sibling already replaced it.
        let result = self
            .list()
            .iter()
            .find(|info| info.id == id)
            .and_then(|info| info.installed.as_ref())
            .ok_or(ErrorCode::StaleHandle)
            .and_then(|record| {
                self.client
                    .uninstall(id, &record.installation_id, keep_data)
            });
        Self::sent(Some(id), result)
    }

    pub fn reload_with_snapshot(
        &self,
        disabled: &[String],
        snapshot: PlaybackSnapshot,
    ) -> PollReport {
        self.clear_active_stream();
        let disabled: BTreeSet<String> = disabled.iter().cloned().collect();
        Self::sent(
            None,
            self.update_snapshot(snapshot)
                .and_then(|_| self.client.reload_with_disabled(disabled)),
        )
    }

    pub fn shutdown(&self) {
        for slots in self.slots.values() {
            slots.cancel_collection(None);
        }
        if let Some(transfers) = self.client.subtitle_transfers() {
            transfers.revoke_session(self.subtitle_session_id);
            for &wb_id in &self.alive_workbenches {
                transfers.revoke_workbench(wb_id);
            }
        }
        if let Some(active) = self
            .active_stream
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
        {
            active.session.cancel();
        }
        self.enhance
            .ready
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .shutdown();
        self.client.set_retained_session_owners(BTreeSet::new());
        self.client.shutdown();
    }

    pub fn has_state_listeners(&self) -> bool {
        self.catalog
            .plugins
            .iter()
            .filter(|p| self.is_info_enabled(p))
            .any(|p| {
                p.binding.as_ref().is_some_and(|b| {
                    b.manifest.entry.is_some()
                        && [
                            Capability::ReadState,
                            Capability::ReadChapters,
                            Capability::UiOverlay,
                            Capability::MediaEnhance,
                        ]
                        .iter()
                        .any(|cap| b.installed.grants.contains(cap))
                })
            })
    }

    pub fn source_providers(&self) -> Vec<(String, SourceProviderSpec)> {
        self.catalog
            .plugins
            .iter()
            .filter(|p| self.is_info_available(p) && p.has_capability(Capability::MediaSource))
            .filter_map(|p| {
                let manifest = p.manifest.as_ref()?;
                manifest
                    .source_provider
                    .clone()
                    .map(|provider| (p.id.clone(), provider))
            })
            .collect()
    }

    pub fn media_sources(&self) -> Vec<(&str, &str, &SourceDescriptor)> {
        self.catalog
            .plugins
            .iter()
            .filter(|p| self.is_info_available(p) && p.has_capability(Capability::MediaSource))
            .flat_map(|p| {
                let name = p
                    .manifest
                    .as_ref()
                    .map_or(p.id.as_str(), |m| m.name.as_str());
                let slice: &[SourceDescriptor] = if self.is_info_enabled(p)
                    && let Some(dynamic) = p.sources.as_ref()
                {
                    &dynamic.sources
                } else if let Some(manifest) = p.manifest.as_ref() {
                    &manifest.sources
                } else {
                    &[]
                };
                slice.iter().map(move |s| (p.id.as_str(), name, s))
            })
            .collect()
    }

    /// Returns persisted or live [`SourceEntrySummary`] collections for enabled
    /// `MediaSource` plugins without waking dormant Wasm modules.
    pub fn source_summaries(&self) -> Vec<(&str, &str, &[SourceEntrySummary])> {
        self.catalog
            .plugins
            .iter()
            .filter(|p| self.is_info_available(p) && p.has_capability(Capability::MediaSource))
            .flat_map(|p| {
                p.source_summaries.iter().map(move |(source_id, entries)| {
                    (p.id.as_str(), source_id.as_str(), entries.as_slice())
                })
            })
            .collect()
    }

    pub fn viewport_gestures(
        &self,
        owner: &str,
    ) -> Option<&std::collections::BTreeMap<iris_api::v2::ViewportGesture, String>> {
        let info = self
            .catalog
            .plugins
            .iter()
            .find(|p| p.id == owner && self.is_info_enabled(p))?;
        let bindings = &info.manifest.as_ref()?.viewport_gestures;
        (!bindings.is_empty()).then_some(bindings)
    }

    pub fn commands(&self) -> Vec<(&str, &str, &CommandSpec)> {
        self.catalog
            .plugins
            .iter()
            .filter(|p| self.is_info_available(p))
            .flat_map(|p| {
                p.manifest.iter().flat_map(move |m| {
                    m.commands
                        .iter()
                        .map(move |c| (p.id.as_str(), m.name.as_str(), c))
                })
            })
            .collect()
    }

    fn info_preset<'a>(&'a self, info: &'a PluginInfo) -> Option<&'a PresetSpec> {
        if self.is_info_enabled(info)
            && let Some(slot) = self.slots.get(&info.id)
        {
            slot.preset()
        } else {
            info.manifest.as_ref()?.preset.as_ref()
        }
    }

    /// Lists active presets contributed by enabled plugins (visible while
    /// `Dormant | Loading | Ready`; dynamic `Ready` `SetPreset` overrides static `Manifest.preset`).
    pub fn presets(&self) -> Vec<(&str, &str, &PresetSpec)> {
        self.catalog
            .plugins
            .iter()
            .filter(|p| self.is_info_available(p))
            .filter_map(|p| {
                let plugin_name = p
                    .manifest
                    .as_ref()
                    .map_or(p.id.as_str(), |m| m.name.as_str());
                Some((p.id.as_str(), plugin_name, self.info_preset(p)?))
            })
            .collect()
    }

    /// Returns the active preset contributed by `plugin`, if enabled and present.
    pub fn preset_for(&self, plugin: &str) -> Option<&PresetSpec> {
        self.info_preset(self.available_info(plugin)?)
    }

    /// Lists custom declarative workbenches contributed by available plugins
    /// (`Dormant | Loading | Ready`) without instantiating Wasm.
    pub fn workbenches(&self) -> Vec<(&str, &str, &WorkbenchSpec)> {
        self.catalog
            .plugins
            .iter()
            .filter(|p| self.is_info_available(p))
            .filter_map(|p| {
                let manifest = p.manifest.as_ref()?;
                Some((
                    p.id.as_str(),
                    manifest.name.as_str(),
                    manifest.workbench.as_ref()?,
                ))
            })
            .collect()
    }

    /// Returns the pre-validated immutable [`ValidatedWorkbenchBundle`] for `plugin`.
    pub fn workbench_bundle(&self, plugin: &str) -> Option<Arc<ValidatedWorkbenchBundle>> {
        self.available_info(plugin)?.workbench.clone()
    }

    /// Lists enabled plugins capable of scoped subtitle translation (`SubtitleTranslate`
    /// granted, zero raw network capabilities, persisted approved `subtitle_transfer`).
    pub fn subtitle_translators(&self) -> Vec<(&str, &str, &SubtitleTransferSpec)> {
        self.catalog
            .plugins
            .iter()
            .filter(|p| {
                self.is_info_available(p)
                    && p.has_capability(Capability::SubtitleTranslate)
                    && !p.has_capability(Capability::NetHttp)
                    && !p.has_capability(Capability::NetWs)
                    && !p.has_capability(Capability::NetTcp)
            })
            .filter_map(|p| {
                let manifest = p.manifest.as_ref()?;
                let transfer = p.effective_installed()?.subtitle_transfer.as_ref()?;
                Some((p.id.as_str(), manifest.name.as_str(), transfer))
            })
            .collect()
    }

    /// Lists declarative component-slot contributions (optionally filtered by `slot_kind`).
    pub fn component_slots(
        &self,
        slot_kind: Option<&str>,
    ) -> Vec<(&str, &ComponentSlotSpec, Arc<ValidatedWorkbenchBundle>)> {
        self.catalog
            .plugins
            .iter()
            .filter(|p| self.is_info_available(p))
            .flat_map(|p| {
                let bundle = p.workbench.clone();
                p.manifest.iter().flat_map(move |m| {
                    let bundle = bundle.clone();
                    m.component_slots.iter().filter_map(move |slot| {
                        if slot_kind.is_some_and(|kind| slot.slot_kind != kind) {
                            return None;
                        }
                        Some((p.id.as_str(), slot, bundle.clone()?))
                    })
                })
            })
            .collect()
    }

    pub fn url_resolvers(&self, url: Option<&str>) -> Vec<(String, String)> {
        self.catalog
            .plugins
            .iter()
            .filter(|p| self.is_info_available(p) && p.has_capability(Capability::UrlResolver))
            .filter_map(|p| {
                let manifest = p.manifest.as_ref()?;
                if url.is_some_and(|url| {
                    !manifest
                        .url_patterns
                        .iter()
                        .any(|pattern| super::url_resolver::matches(pattern, url))
                }) {
                    return None;
                }
                Some((p.id.clone(), manifest.name.clone()))
            })
            .collect()
    }

    pub fn sidebar_panels(&self) -> Vec<(&str, &SidebarPanel)> {
        self.sidebar_panel_sessions()
            .map(|(id, panel, _)| (id, panel))
            .collect()
    }

    pub fn sidebar_panel_sessions(&self) -> impl Iterator<Item = (&str, &SidebarPanel, u64)> {
        self.enabled_slots()
            .filter_map(|(id, s)| Some((id, s.sidebar()?, s.session?)))
    }

    pub fn status_badges(&self) -> Vec<(&str, &StatusBadge)> {
        self.enabled_slots()
            .flat_map(|(id, s)| s.statuses().iter().map(move |p| (id, p)))
            .collect()
    }

    pub fn toolbar_buttons(&self) -> Vec<(&str, &ToolbarButton)> {
        self.enabled_slots()
            .flat_map(|(id, s)| s.toolbar().iter().map(move |p| (id, p)))
            .collect()
    }

    pub fn overlay_nodes(&self) -> impl Iterator<Item = (&str, &OverlayNode)> {
        self.enabled_slots()
            .flat_map(|(id, s)| s.overlay().iter().map(move |p| (id, p)))
    }

    /// Clears all active declarative and timed viewport overlays across all plugins.
    pub fn clear_all_overlays(&mut self) -> bool {
        let mut cleared = false;
        for slots in self.slots.values_mut() {
            cleared |= slots.clear_overlay();
        }
        if self.enhance.bank.is_some() {
            cleared = true;
        }
        self.enhance.reset_overlays();
        self.sync_retained_dependencies();
        cleared
    }

    /// Returns enabled plugin IDs holding an active large opaque viewport cover
    /// (aggregate effective opacity `> 0.75` over `> 65%` of the viewport across declarative
    /// `SetOverlay` nodes and resident `TimedOverlay` `CueContent::Vector` / `CueContent::Text`
    /// cues) for the `ResetAppearance` escape net.
    pub fn opaque_overlay_plugin_ids(&self) -> Vec<String> {
        let mut ids = std::collections::BTreeSet::new();
        for (id, slots) in &self.slots {
            if self.enabled(id) && slots.has_opaque_cover() {
                ids.insert(id.clone());
            }
        }
        if let Some(bank) = &self.enhance.bank {
            let pos_ms = self.enhance.clock.position_ms(Instant::now());
            let bank = bank.lock().unwrap_or_else(PoisonError::into_inner);
            for owner in bank.active_owners() {
                let plugin_id = self
                    .enhance
                    .bindings
                    .get(&owner)
                    .map(|b| b.installed.plugin_id.as_str())
                    .or_else(|| {
                        self.catalog.plugins.iter().find_map(|p| {
                            p.binding
                                .as_ref()
                                .filter(|b| b.installed.installation_id == owner)
                                .map(|_| p.id.as_str())
                        })
                    });
                let Some(pid) = plugin_id else {
                    continue;
                };
                if !self.enabled(pid) || ids.contains(pid) {
                    continue;
                }
                let static_nodes = self.slots.get(pid).map_or(&[][..], |s| s.overlay());
                if bank.owner_has_opaque_cover(
                    &owner,
                    pos_ms,
                    static_nodes,
                    slots::has_opaque_cover_node_refs,
                ) {
                    ids.insert(pid.to_owned());
                }
            }
        }
        ids.into_iter().collect()
    }

    // Compare slot ownership across a poll before filtering by binding liveness.
    // A plugin can be invalidated by the worker before its removal is polled.
    fn modal_order_in_slots(&self) -> Option<u64> {
        if self.modal_order == 0 {
            return None;
        }
        self.slots
            .values()
            .filter_map(|s| s.modal().map(|_| s.modal_order))
            .max()
    }

    pub fn active_modal(&self) -> Option<(&str, &PluginModal)> {
        self.active_modal_session()
            .map(|(id, modal, _)| (id, modal))
    }

    /// Refreshes of an open form keep its session. Closing it, changing
    /// the form ID or replacing the controller starts a different session.
    pub fn active_modal_session(&self) -> Option<(&str, &PluginModal, u64)> {
        self.enabled_slots()
            .filter_map(|(id, s)| {
                s.modal_session()
                    .map(|(m, session)| (s.modal_order, id, m, session))
            })
            .max_by_key(|(order, ..)| *order)
            .map(|(_, id, modal, session)| (id, modal, session))
    }

    pub fn dismiss_modal(&mut self, id: &str) {
        if let Some(slot) = self.slots.get_mut(id) {
            slot.dismiss_modal();
        }
        self.sync_retained_dependencies();
    }

    /// Submits a plugin modal form (`action: None` for the primary submit button,
    /// `Some(action_id)` for a `PluginModal::secondary_actions` button) as a
    /// user-initiated `HostEvent::ModalSubmit`.
    /// Check the actual encoded event, including escaping and envelope headroom,
    /// before marking a modal busy. Keep the draft editable on rejection.
    pub fn check_modal_submit(
        modal_id: &str,
        values: &BTreeMap<String, String>,
        action: Option<&str>,
    ) -> Result<(), ErrorCode> {
        if values.values().any(|v| v.len() > iris_api::TEXT_FORM_BYTES) {
            return Err(ErrorCode::QuotaExceeded);
        }
        crate::json_fits(
            &Event::ModalSubmit {
                id: modal_id.to_owned(),
                values: values.clone(),
                action: action.map(str::to_owned),
            },
            iris_api::v2::MESSAGE_LIMIT - 1024,
        )
    }
    fn send_event(
        &self,
        plugin: &str,
        event: Event,
        user_initiated: bool,
    ) -> Result<(), ErrorCode> {
        let (binding, modal) = match &event {
            HostEvent::ModalSubmit { id, action, .. } => {
                super::validation::identifier(id)?;
                if let Some(action) = action {
                    super::validation::identifier(action)?;
                }
                if self
                    .active_modal()
                    .is_none_or(|(pid, m)| pid != plugin || m.id != *id)
                {
                    return Err(ErrorCode::StaleHandle);
                }
                let slot = self.slots.get(plugin).ok_or(ErrorCode::StaleHandle)?;
                (&slot.binding, Some((slot, Arc::new(()))))
            }
            HostEvent::SourceEntryAction { .. } => {
                (self.binding(plugin).ok_or(ErrorCode::StaleHandle)?, None)
            }
            _ => {
                return self
                    .client
                    .send_from_window(&self.catalog, plugin, event, user_initiated);
            }
        };
        self.client.send_workbench(
            plugin,
            event,
            crate::hub::EventOrigin::Interaction {
                binding: Arc::downgrade(binding),
                submission: modal.as_ref().map(|(_, token)| Arc::downgrade(token)),
                user_initiated,
            },
        )?;
        if let Some((slot, token)) = modal {
            slot.begin_submission(token);
        }
        Ok(())
    }

    pub fn submit_modal(
        &self,
        plugin: &str,
        modal_id: &str,
        values: BTreeMap<String, String>,
        action: Option<String>,
    ) -> PollReport {
        self.send_user_event(
            plugin,
            HostEvent::ModalSubmit {
                id: modal_id.to_owned(),
                values,
                action,
            },
        )
    }

    /// One explicit host selection controls the active plugin theme. Disabled or failed
    /// plugins immediately fall back to native host appearance and escape keys.
    pub fn select_theme(&mut self, id: Option<String>) -> Result<(), ErrorCode> {
        if let Some(id) = &id {
            super::validation::identifier(id)?;
            if let Some(info) = self.catalog.plugins.iter().find(|p| p.id == *id)
                && !info.has_ui_theme_grant()
            {
                return Err(ErrorCode::Denied);
            }
        }
        if self.selected_theme != id {
            self.selected_theme = id;
            self.overrides.borrow_mut().take();
        }
        Ok(())
    }

    fn selected_theme_info(&self) -> Option<(&str, &PluginInfo)> {
        let selected_id = self.selected_theme.as_deref()?;
        let info = self.available_info(selected_id)?;
        info.has_ui_theme_grant().then_some((selected_id, info))
    }

    pub fn active_theme(&self) -> Option<UiThemeSpec> {
        let (selected_id, info) = self.selected_theme_info()?;
        if let Some(cached) = self.overrides.borrow().as_ref() {
            return cached.clone();
        }
        let value = if self.is_info_enabled(info)
            && let Some(slot) = self.slots.get(selected_id)
        {
            slot.theme().cloned()
        } else {
            info.manifest.as_ref().and_then(|m| m.theme.clone())
        };
        *self.overrides.borrow_mut() = Some(value.clone());
        value
    }

    /// Returns the active plugin theme paired with its owning installation identity
    /// and reload generation for per-window scoped font isolation.
    pub fn active_theme_with_identity(&self) -> Option<ActivePluginTheme> {
        let (selected_id, info) = self.selected_theme_info()?;
        let installed = info.effective_installed()?;
        let spec = self.active_theme()?;
        let generation = self
            .theme_generations
            .get(selected_id)
            .map_or(0, |(_, _, _, g)| *g);
        Some(ActivePluginTheme {
            plugin_id: selected_id.to_owned(),
            installation_id: installed.installation_id.clone(),
            content_digest: installed.digest,
            generation,
            spec,
        })
    }
}

impl Drop for WindowSession {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn opt_arc_ptr_eq<T>(a: &Option<Arc<T>>, b: &Option<Arc<T>>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => Arc::ptr_eq(a, b),
        (None, None) => true,
        _ => false,
    }
}

fn binding_same(a: &Option<Arc<Binding>>, b: &Option<Arc<Binding>>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => Arc::ptr_eq(a, b) && a.is_live() == b.is_live(),
        (None, None) => true,
        _ => false,
    }
}

fn sources_snapshot_same(
    a: &Option<Arc<super::hub::SourceSnapshot>>,
    b: &Option<Arc<super::hub::SourceSnapshot>>,
) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => {
            Arc::ptr_eq(a, b) || (a.dynamic == b.dynamic && a.sources == b.sources)
        }
        (None, None) => true,
        _ => false,
    }
}

/// While a `Ready` Wasm actor handles requests or enters idle standby, `RuntimeState`
/// cycles through `Running { reasons }` and `Standby { since_ms }` without altering
/// plugin availability, bindings, grants, or contributed surfaces.
fn is_ready_runtime_telemetry_churn(
    a: &super::hub::RuntimeState,
    b: &super::hub::RuntimeState,
) -> bool {
    use super::hub::RuntimeState;
    matches!(
        (a, b),
        (
            RuntimeState::Running { .. } | RuntimeState::Standby { .. },
            RuntimeState::Running { .. } | RuntimeState::Standby { .. }
        )
    )
}

fn plugin_sources_surface_same(a: &PluginInfo, b: &PluginInfo) -> bool {
    a.id == b.id
        && a.enabled == b.enabled
        && a.status == b.status
        && a.has_capability(Capability::MediaSource) == b.has_capability(Capability::MediaSource)
        && opt_arc_ptr_eq(&a.manifest, &b.manifest)
        && sources_snapshot_same(&a.sources, &b.sources)
        && a.source_summaries == b.source_summaries
}

fn plugin_status_surface_same(a: &PluginInfo, b: &PluginInfo) -> bool {
    a.id == b.id
        && a.activation.matches(&b.activation)
        && a.enabled == b.enabled
        && a.status == b.status
        && (a.runtime_state == b.runtime_state
            || is_ready_runtime_telemetry_churn(&a.runtime_state, &b.runtime_state))
        && a.runtime_auto_paused == b.runtime_auto_paused
        && a.installed == b.installed
        && opt_arc_ptr_eq(&a.manifest, &b.manifest)
        && opt_arc_ptr_eq(&a.workbench, &b.workbench)
        && binding_same(&a.binding, &b.binding)
}

fn catalog_sources_changed(prev: &[PluginInfo], next: &[PluginInfo]) -> bool {
    prev.len() != next.len()
        || prev
            .iter()
            .zip(next.iter())
            .any(|(a, b)| !plugin_sources_surface_same(a, b))
}

fn catalog_status_changed(prev: &[PluginInfo], next: &[PluginInfo]) -> bool {
    prev.len() != next.len()
        || prev
            .iter()
            .zip(next.iter())
            .any(|(a, b)| !plugin_status_surface_same(a, b))
}

#[cfg(test)]
mod tests;
