//! Explicit [`WindowSession`] presentation and stream-lifecycle facade.
//! References keep the runtime's resource leases alive; polling is strictly
//! batch-bounded and never performs filesystem/network I/O or joins workers.
mod diagnostics;
mod effects;
mod enhance;
mod overlay_rt;
mod slots;
mod snapshot;
mod stream_gate;
use super::{
    hub::{Binding, Catalog, Client, Notice, PluginInfo, PluginStatus},
    requests::BrowseTarget,
};
pub use effects::{
    ActionKind, EnhancementOutcome, EnhancementRequest, OverlayStep, POLL_ACTION_LIMIT,
    POLL_EFFECT_LIMIT, POLL_NOTICE_LIMIT, REMOTE_THUMB_LEASE_BYTES, REMOTE_THUMB_SCRATCH_BYTES,
    ReadyAnnotations, ReadyAttachment, ReadyEffect, ReadyMonitorLut, ReadyOverlayUpdate,
    ReadyStreamUpdate, RetainedThumbnail, RevokedEnhancements, TimelineLease, WindowAction,
};
use iris_api::v2::{
    Capability, ErrorCode, Generation, HostCommand, HostEvent, Id,
    source::{PlaybackSnapshot, SourceDescriptor},
};
use iris_api::{
    CommandSpec, OverlayNode, PluginModal, PresetSpec, SidebarPanel, SourceProviderSpec,
    StatusBadge, ToolbarButton, UiThemeSpec,
};
use iris_core::player::PlaybackSnapshotInput;
pub use overlay_rt::ThumbnailReceiver;
pub use slots::DirtySlots;
pub use snapshot::snapshot_from_input;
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
    /// The active slot presented its form again. Identical content can complete
    /// a submission without invalidating the view or changing modal ordering.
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

/// Unified window-scoped plugin facade owning declarative view slots, active
/// [`crate::stream::session::StreamSession`] registration, and bounded [`ReadyEffect`] delivery.
pub struct WindowSession {
    client: Client,
    catalog: Arc<Catalog>,
    catalog_synced: bool,
    ready: BTreeSet<String>,
    slots: BTreeMap<String, slots::Slots>,
    modal_order: u64,
    selected_theme: Option<String>,
    overrides: RefCell<Option<UiOverrides>>,
    active_stream: Mutex<Option<stream_gate::ActiveStream>>,
    enhance: enhance::EnhancementState,
}

impl WindowSession {
    pub(crate) fn new(client: Client, selected_theme: Option<String>) -> Self {
        let catalog = client.catalog();
        let generation = client.generation();
        Self {
            client,
            catalog,
            catalog_synced: false,
            ready: BTreeSet::new(),
            slots: BTreeMap::new(),
            modal_order: 0,
            selected_theme,
            overrides: RefCell::new(None),
            active_stream: Mutex::new(None),
            enhance: enhance::EnhancementState::new(generation),
        }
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

    pub fn generation(&self) -> Generation {
        self.client.generation()
    }

    pub fn list(&self) -> &[PluginInfo] {
        &self.catalog.plugins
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
    pub fn set_current_local_file(&self, path: Option<PathBuf>) {
        let media = self.generation().media;
        for info in self.list() {
            if let Ok(access) = self.client.access(&info.id) {
                let _ = access
                    .files
                    .set_current_path(media, access.generation, path.clone());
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
    /// [`crate::stream::session::StreamSession`] and revoking prior-media enhancement state.
    pub fn advance_media(&mut self) -> Result<(), ErrorCode> {
        self.clear_active_stream();
        if !self.is_connected() {
            self.enhance.reset_for_media(self.generation());
            return Ok(());
        }
        let old = self.generation();
        let next_media = old.media.0.checked_add(1).ok_or(ErrorCode::QuotaExceeded)?;
        let next = Generation {
            media: Id(next_media),
            seek: Id(0),
            context: old.context,
        };
        self.client.advance(next)?;
        self.enhance.reset_for_media(self.generation());
        Ok(())
    }

    pub fn browse(&self, plugin: &str, target: BrowseTarget) -> Result<(Id, Id), ErrorCode> {
        self.client.browse(plugin, target)
    }

    pub fn next_page(&self, plugin: &str, view: Id, cursor: &str) -> Result<Id, ErrorCode> {
        self.client.next_page(plugin, view, cursor)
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
    ) -> Result<Id, ErrorCode> {
        self.client.resolve(plugin, source, folder, entry, variant)
    }

    pub fn resolve_url(&self, plugin: &str, url: &str) -> Result<Id, ErrorCode> {
        self.client.resolve_url(plugin, url)
    }

    pub fn cancel_request(&self, plugin: &str, request: Id) -> Result<(), ErrorCode> {
        self.client.cancel_request(plugin, request)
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
        github: super::github::GithubSourceRecord,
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

    fn is_info_enabled(&self, info: &PluginInfo) -> bool {
        info.enabled
            && info.status == PluginStatus::Ready
            && info
                .binding
                .as_ref()
                .is_some_and(|b| b.is_live() && self.ready.contains(&b.installed.installation_id))
    }

    fn enabled(&self, id: &str) -> bool {
        self.catalog
            .plugins
            .iter()
            .any(|p| p.id == id && self.is_info_enabled(p))
    }

    pub(super) fn binding(&self, id: &str) -> Option<&Arc<Binding>> {
        self.catalog
            .plugins
            .iter()
            .find(|p| p.id == id)
            .and_then(|p| p.binding.as_ref())
            .filter(|b| b.is_live())
    }

    /// Bounded, non-blocking poll draining at most [`POLL_NOTICE_LIMIT`] notices,
    /// [`POLL_ACTION_LIMIT`] guest commands, and [`POLL_EFFECT_LIMIT`] [`ReadyEffect`]s.
    pub fn poll(&mut self) -> PollReport {
        let mut report = PollReport::default();
        let prior_modal = self.modal_order_in_slots();
        let ready = self.client.ready_installations();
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
            let mut removed = Vec::new();
            for (id, slots) in &self.slots {
                let current = catalog.plugins.iter().find(|p| p.id == *id);
                if current.is_none_or(|p| {
                    !p.enabled
                        || p.status != PluginStatus::Ready
                        || p.binding
                            .as_ref()
                            .is_none_or(|b| !Arc::ptr_eq(&slots.binding, b) || !b.is_live())
                }) {
                    removed.push(id.clone());
                }
            }
            for id in removed {
                self.slots.remove(&id);
                self.clear_active_stream_for_plugin(&id);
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
            report.status_changed = true;
            report.dirty.sources = true;
            self.catalog = catalog;
        }
        let current_generation = self.generation();
        for notice in self
            .client
            .poll_bounded(POLL_NOTICE_LIMIT, POLL_ACTION_LIMIT)
        {
            let Notice::Commands(batch) = notice else {
                report.notices.push(notice);
                continue;
            };
            if !batch.binding.is_live() || batch.update.is_cancelled() {
                continue;
            }
            let id = &batch.binding.installed.plugin_id;
            let state = self
                .slots
                .entry(id.clone())
                .or_insert_with(|| slots::Slots::new(batch.binding.clone()));
            if !Arc::ptr_eq(&state.binding, &batch.binding) {
                continue;
            }
            let is_selected_theme = self.selected_theme.as_deref() == Some(id.as_str());
            for index in batch.indices {
                let command = &batch.update.commands[index];
                if let HostCommand::OpenModal { .. } = command {
                    // OpenModal also acknowledges submission. Identical replies from the
                    // active slot count, without promoting a duplicate background modal.
                    report.active_modal_replied |= prior_modal == Some(state.modal_order);
                    self.modal_order = self.modal_order.saturating_add(1);
                }
                if !state.apply(
                    &batch.update,
                    index,
                    self.modal_order,
                    is_selected_theme,
                    &mut report.dirty,
                ) && let Some(action) =
                    effects::classify_command(&batch.binding, &batch.update, index)
                    && action.is_live(current_generation)
                {
                    report.actions.push(action);
                }
            }
        }
        // Catalogue invalidations and closing a background modal do not change
        // the active form. Receipts are consumed separately by the submitter.
        report.dirty.modal = report.dirty.modal && prior_modal != self.modal_order_in_slots();
        report.effects = self.drain_ready_effects(current_generation);
        if report.dirty.theme {
            self.overrides.borrow_mut().take();
        }
        report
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

    pub fn send_to(&self, plugin: &str, event: HostEvent<serde_json::Value>) -> PollReport {
        Self::sent(Some(plugin), self.client.send(plugin, event))
    }

    /// Dispatches a user-initiated interactive event (`Command`, clicked `Action`,
    /// `ModalSubmit`, or `SourceEntryAction`) that permits `CopyToClipboard` / `ActivatePreset`.
    pub fn send_user_event(&self, plugin: &str, event: HostEvent<serde_json::Value>) -> PollReport {
        Self::sent(Some(plugin), self.client.send_user_event(plugin, event))
    }

    /// Dispatches `HostEvent::PresetActivated` exclusively to the owning plugin.
    /// Pure declarative plugins without `plugin.wasm` are silently skipped.
    pub fn send_preset_activated(&self, plugin: &str) -> PollReport {
        if self
            .binding(plugin)
            .is_none_or(|b| b.manifest.entry.is_none())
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

    pub fn broadcast(&self, event: &HostEvent<serde_json::Value>) -> PollReport {
        let mut report = PollReport::default();
        if let HostEvent::MediaOpened { snapshot, .. } | HostEvent::StateChanged { snapshot, .. } =
            event
        {
            report
                .notices
                .extend(Self::sent(None, self.client.update_snapshot(snapshot.clone())).notices);
        }
        for info in &self.catalog.plugins {
            if !self.is_info_enabled(info) {
                continue;
            }
            let Some(binding) = info.binding.as_ref() else {
                continue;
            };
            if binding.manifest.entry.is_none()
                || !crate::runtime::accepts_broadcast(
                    event,
                    &binding.installed.grants,
                    &binding.manifest.subscribe_events,
                )
            {
                continue;
            }
            report.notices.extend(
                Self::sent(Some(&info.id), self.client.send(&info.id, event.clone())).notices,
            );
        }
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
            .client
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
            self.client
                .update_snapshot(snapshot)
                .and_then(|_| self.client.reload_with_disabled(disabled)),
        )
    }

    pub fn shutdown(&self) {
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
            .filter(|p| self.enabled(&p.id))
            .filter_map(|p| {
                let binding = p.binding.as_ref()?;
                if !binding.installed.grants.contains(&Capability::MediaSource) {
                    return None;
                }
                binding
                    .manifest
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
            .filter(|p| self.enabled(&p.id))
            .flat_map(|p| {
                p.sources.iter().flat_map(|s| &s.sources).map(move |s| {
                    (
                        p.id.as_str(),
                        p.binding
                            .as_ref()
                            .map_or(p.id.as_str(), |b| b.manifest.name.as_str()),
                        s,
                    )
                })
            })
            .collect()
    }

    pub fn commands(&self) -> Vec<(&str, &str, &CommandSpec)> {
        self.catalog
            .plugins
            .iter()
            .filter(|p| self.enabled(&p.id))
            .flat_map(|p| {
                p.binding.iter().flat_map(move |b| {
                    b.manifest
                        .commands
                        .iter()
                        .map(move |c| (p.id.as_str(), b.manifest.name.as_str(), c))
                })
            })
            .collect()
    }

    /// Lists active presets contributed by enabled plugins (at most one per plugin; runtime
    /// `SetPreset` overrides static `Manifest.preset`; declarative-only packages work without `plugin.wasm`).
    pub fn presets(&self) -> Vec<(&str, &str, &PresetSpec)> {
        self.catalog
            .plugins
            .iter()
            .filter(|p| self.enabled(&p.id))
            .filter_map(|p| {
                let plugin_name = p
                    .binding
                    .as_ref()
                    .map_or(p.id.as_str(), |b| b.manifest.name.as_str());
                let spec = if let Some(slot) = self.slots.get(&p.id) {
                    slot.preset()
                } else if let Some(binding) = p.binding.as_ref() {
                    binding.manifest.preset.as_ref()
                } else {
                    None
                }?;
                Some((p.id.as_str(), plugin_name, spec))
            })
            .collect()
    }

    /// Returns the active preset contributed by `plugin`, if enabled and present.
    pub fn preset_for(&self, plugin: &str) -> Option<&PresetSpec> {
        let info = self
            .catalog
            .plugins
            .iter()
            .find(|p| p.id == plugin && self.is_info_enabled(p))?;
        if let Some(slot) = self.slots.get(&info.id) {
            slot.preset()
        } else {
            info.binding.as_ref()?.manifest.preset.as_ref()
        }
    }

    pub fn url_resolvers(&self, url: Option<&str>) -> Vec<(String, String)> {
        self.catalog
            .plugins
            .iter()
            .filter(|p| self.enabled(&p.id))
            .filter_map(|p| {
                let binding = p.binding.as_ref()?;
                if !binding.installed.grants.contains(&Capability::UrlResolver)
                    || url.is_some_and(|url| {
                        !binding
                            .manifest
                            .url_patterns
                            .iter()
                            .any(|pattern| super::url_resolver::matches(pattern, url))
                    })
                {
                    return None;
                }
                Some((p.id.clone(), binding.manifest.name.clone()))
            })
            .collect()
    }

    pub fn sidebar_panels(&self) -> Vec<(&str, &SidebarPanel)> {
        self.slots
            .iter()
            .filter(|(id, _)| self.enabled(id))
            .filter_map(|(id, s)| s.sidebar().map(|p| (id.as_str(), p)))
            .collect()
    }

    pub fn status_badges(&self) -> Vec<(&str, &StatusBadge)> {
        self.slots
            .iter()
            .filter(|(id, _)| self.enabled(id))
            .flat_map(|(id, s)| s.statuses().iter().map(move |p| (id.as_str(), p)))
            .collect()
    }

    pub fn toolbar_buttons(&self) -> Vec<(&str, &ToolbarButton)> {
        self.slots
            .iter()
            .filter(|(id, _)| self.enabled(id))
            .flat_map(|(id, s)| s.toolbar().iter().map(move |p| (id.as_str(), p)))
            .collect()
    }

    pub fn overlay_nodes(&self) -> impl Iterator<Item = (&str, &OverlayNode)> {
        self.slots
            .iter()
            .filter(|(id, _)| self.enabled(id))
            .flat_map(|(id, s)| s.overlay().iter().map(move |p| (id.as_str(), p)))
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
        cleared
    }

    /// Returns enabled plugin IDs holding an active large opaque viewport cover
    /// (aggregate effective opacity `> 0.75` over `> 65%` of the viewport across declarative
    /// `SetOverlay` nodes and resident `TimedOverlay` `CueContent::Vector` cues) for the
    /// `ResetAppearance` escape net.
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
            for owner in bank.vector_owners() {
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
                if bank.owner_has_opaque_vector_cover(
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
        self.slots
            .iter()
            .filter(|(id, _)| self.enabled(id))
            .filter_map(|(id, s)| s.modal().map(|m| (s.modal_order, id, m)))
            .max_by_key(|(order, _, _)| *order)
            .map(|(_, id, m)| (id.as_str(), m))
    }

    pub fn dismiss_modal(&mut self, id: &str) {
        if let Some(slot) = self.slots.get_mut(id) {
            slot.dismiss_modal();
        }
    }

    /// Submits a plugin modal form (`action: None` for the primary submit button,
    /// `Some(action_id)` for a `PluginModal::secondary_actions` button) as a
    /// user-initiated `HostEvent::ModalSubmit`.
    pub fn submit_modal(
        &self,
        plugin: &str,
        modal_id: &str,
        values: BTreeMap<String, String>,
        action: Option<String>,
    ) -> PollReport {
        if super::validation::identifier(modal_id).is_err()
            || action
                .as_deref()
                .is_some_and(|a| super::validation::identifier(a).is_err())
        {
            return Self::sent(Some(plugin), Err(ErrorCode::InvalidArgument));
        }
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

    pub fn active_theme(&self) -> Option<UiThemeSpec> {
        if self
            .selected_theme
            .as_ref()
            .is_none_or(|id| !self.enabled(id))
        {
            return None;
        }
        if let Some(cached) = self.overrides.borrow().as_ref() {
            return cached.clone();
        }
        let value = self
            .selected_theme
            .as_ref()
            .filter(|id| self.enabled(id))
            .and_then(|id| self.slots.get(id))
            .and_then(|s| s.theme().cloned());
        *self.overrides.borrow_mut() = Some(value.clone());
        value
    }
}

impl Drop for WindowSession {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(test)]
mod tests;
