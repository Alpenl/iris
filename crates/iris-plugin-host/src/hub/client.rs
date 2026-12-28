use super::{
    Catalog, Command, EventOrigin, Hub, Inbox, Installed, Notice, PluginInfo, PluginStatus,
};
use crate::{
    diagnostics::DiagnosticsStore,
    files::FileExecutor,
    instance::Blob,
    ledger::Ledger,
    requests::{BrowseTarget, RequestTarget, RequestTicket},
    runtime::WindowAccess,
    scope::GenerationExt,
    subtitle_transfer::SubtitleTransferRegistry,
};
use futures::channel::mpsc::{UnboundedReceiver, unbounded};
use iris_api::v2::{Capability, ErrorCode, Generation, HostEvent, Id, source::PlaybackSnapshot};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    sync::{Arc, Mutex, atomic::Ordering},
};

pub(super) enum ClientState {
    Connected {
        hub: Hub,
        inbox: Arc<Inbox>,
    },
    Unavailable {
        error: Mutex<Option<ErrorCode>>,
        catalog: Arc<Catalog>,
    },
}

pub(crate) struct Client {
    pub(super) state: ClientState,
}

impl Catalog {
    // Worker::publish preserves the plugin BTreeMap's key order.
    pub(crate) fn plugin(&self, id: &str) -> Option<&PluginInfo> {
        let index = self
            .plugins
            .binary_search_by(|p| p.id.as_str().cmp(id))
            .ok()?;
        Some(&self.plugins[index])
    }

    pub(crate) fn active_plugin(&self, plugin: &str) -> Result<&PluginInfo, ErrorCode> {
        let info = self
            .plugin(plugin)
            .filter(|p| p.enabled && !p.activation.0.is_cancelled())
            .ok_or(ErrorCode::StaleHandle)?;
        match info.status {
            PluginStatus::Dormant | PluginStatus::Loading | PluginStatus::Ready => Ok(info),
            PluginStatus::FaultSuspended => Err(ErrorCode::Denied),
            PluginStatus::Failed(_) | PluginStatus::Disabled | PluginStatus::Stopping => {
                Err(ErrorCode::StaleHandle)
            }
        }
    }

    /// A dormant plugin has an installation but no live control binding yet.
    pub(crate) fn active_installation(&self, plugin: &str) -> Result<&Installed, ErrorCode> {
        self.active_plugin(plugin)?
            .effective_installed()
            .ok_or(ErrorCode::StaleHandle)
    }
}

impl Client {
    pub(super) fn connected(hub: Hub, inbox: Arc<Inbox>) -> Self {
        Self {
            state: ClientState::Connected { hub, inbox },
        }
    }

    /// A lightweight error-only client with no workers, ledger, condvar, or disk access.
    pub(crate) fn unavailable(code: ErrorCode) -> (Self, UnboundedReceiver<()>) {
        Self::unavailable_with(Some(code))
    }

    /// A silent permanently disconnected client used by Safe Mode (emits no startup error toast).
    pub(crate) fn unavailable_silent() -> (Self, UnboundedReceiver<()>) {
        Self::unavailable_with(None)
    }

    fn unavailable_with(code: Option<ErrorCode>) -> (Self, UnboundedReceiver<()>) {
        let (wake, rx) = unbounded();
        if code.is_some() {
            let _ = wake.unbounded_send(());
        }
        let catalog = Arc::new(Catalog {
            revision: 0,
            plugins: Vec::new(),
        });
        (
            Self {
                state: ClientState::Unavailable {
                    error: Mutex::new(code),
                    catalog,
                },
            },
            rx,
        )
    }

    pub(super) fn connected_hub(&self) -> Option<&Hub> {
        match &self.state {
            ClientState::Connected { hub, .. } => Some(hub),
            ClientState::Unavailable { .. } => None,
        }
    }

    fn connected_inbox(&self) -> Option<&Arc<Inbox>> {
        match &self.state {
            ClientState::Connected { inbox, .. } => Some(inbox),
            ClientState::Unavailable { .. } => None,
        }
    }

    fn live_or(&self, err: ErrorCode) -> Result<(&Hub, &Arc<Inbox>), ErrorCode> {
        match &self.state {
            ClientState::Connected { hub, inbox } => Ok((hub, inbox)),
            ClientState::Unavailable { .. } => Err(err),
        }
    }

    pub(super) fn live(&self) -> Result<(&Hub, &Arc<Inbox>), ErrorCode> {
        self.live_or(ErrorCode::Cancelled)
    }

    pub(super) fn queue_window(&self, build: impl FnOnce(Id) -> Command) -> Result<(), ErrorCode> {
        let (_, inbox) = self.live()?;
        self.queue(build(inbox.id))
    }

    pub(super) fn queue_plugin_window(
        &self,
        plugin: &str,
        build: impl FnOnce(Id, String) -> Command,
    ) -> Result<(), ErrorCode> {
        let (_, inbox) = self.live()?;
        super::super::validation::identifier(plugin)?;
        self.queue(build(inbox.id, plugin.to_owned()))
    }

    pub(super) fn queue_path_review(
        &self,
        path: PathBuf,
        build: impl FnOnce(Id, Id, PathBuf) -> Command,
    ) -> Result<Id, ErrorCode> {
        let (_, inbox) = self.live()?;
        if path.as_os_str().len() > 32_768 {
            return Err(ErrorCode::QuotaExceeded);
        }
        let id = Id(super::super::instance::next_id()?);
        self.queue(build(inbox.id, id, path))?;
        Ok(id)
    }

    pub(crate) fn window_id(&self) -> Id {
        self.connected_inbox().map_or(Id(0), |inbox| inbox.id)
    }

    pub(crate) fn set_queue_revision(&self, revision: u64) {
        if let Some(inbox) = self.connected_inbox() {
            inbox.queue_revision.store(revision, Ordering::Relaxed);
        }
    }

    pub(crate) fn generation(&self) -> Generation {
        self.connected_inbox()
            .map_or_else(Generation::default, |inbox| inbox.generation())
    }

    pub(crate) fn update_snapshot(&self, snapshot: PlaybackSnapshot) -> Result<(), ErrorCode> {
        self.store_snapshot(self.generation(), snapshot)
    }

    fn store_snapshot(
        &self,
        generation: Generation,
        mut snapshot: PlaybackSnapshot,
    ) -> Result<(), ErrorCode> {
        crate::fit_chapters(&mut snapshot, iris_api::v2::MESSAGE_LIMIT - 1024, |s| {
            Some(&mut s.chapters)
        })?;
        self.queue_window(|window| Command::Snapshot {
            window,
            generation,
            snapshot: Box::new(snapshot),
        })
    }

    pub(crate) fn sync_chapters(
        &self,
        duration: f64,
        mut chapters: Vec<iris_api::v2::enhance::Chapter>,
    ) -> Result<(), ErrorCode> {
        let generation = self.generation();
        crate::fit_chapters(&mut chapters, iris_api::v2::MESSAGE_LIMIT - 2048, |rows| {
            Some(rows)
        })?;
        self.queue_window(|window| Command::SyncChapters {
            window,
            generation,
            duration,
            chapters,
        })
    }

    pub(crate) fn media_trigger(&self, info: &super::PluginInfo) -> Option<iris_api::MediaKind> {
        if !info.allows_media_trigger() {
            return None;
        }
        let installed = info.installed.as_ref()?;
        self.live()
            .ok()?
            .1
            .lock()
            .media_triggers
            .get(&info.id)
            .filter(|grant| grant.matches(installed))
            .map(|grant| grant.kind)
    }

    pub(crate) fn set_media_trigger(
        &self,
        plugin: &str,
        installation: &str,
        digest: [u8; 32],
        kind: Option<iris_api::MediaKind>,
    ) -> Result<(), ErrorCode> {
        let (_, inbox) = self.live()?;
        let mut state = inbox.lock();
        let catalog = self.catalog();
        let info = catalog
            .plugins
            .iter()
            .find(|p| p.id == plugin)
            .ok_or(ErrorCode::StaleHandle)?;
        if state.closed {
            return Err(ErrorCode::Cancelled);
        }
        if let Some(kind) = kind {
            let grant = super::MediaTrigger {
                installation: installation.to_owned(),
                digest,
                kind,
            };
            if !info.allows_media_trigger()
                || !info.installed.as_ref().is_some_and(|i| grant.matches(i))
            {
                return Err(ErrorCode::Denied);
            }
            state.media_triggers.insert(plugin.to_owned(), grant);
        } else {
            state.media_triggers.remove(plugin);
        }
        Ok(())
    }

    pub(crate) fn set_retained_session_owners(&self, owners: BTreeSet<String>) {
        let ClientState::Connected { hub, inbox } = &self.state else {
            return;
        };
        let changed = {
            let mut state = inbox.lock();
            if state.closed || state.retained_session_owners == owners {
                false
            } else {
                state.retained_session_owners = owners;
                true
            }
        };
        if changed {
            hub.0.0.signal();
        }
    }

    pub(crate) fn catalog(&self) -> Arc<Catalog> {
        match &self.state {
            ClientState::Connected { hub, .. } => hub.catalog(),
            ClientState::Unavailable { catalog, .. } => catalog.clone(),
        }
    }

    pub(crate) fn load_package_asset(
        &self,
        installation_id: &str,
        content_digest: [u8; 32],
        normalized_path: &str,
    ) -> Option<Arc<[u8]>> {
        self.connected_hub()?
            .load_package_asset(installation_id, content_digest, normalized_path)
    }

    pub(crate) fn subtitle_transfers(&self) -> Option<SubtitleTransferRegistry> {
        Some(self.connected_hub()?.subtitle_transfers())
    }

    pub(crate) fn panel_layout_path(&self, installation: &str, panel: &str) -> Option<PathBuf> {
        let hub = self.connected_hub()?;
        Some(
            crate::installation::panel_layout_dir(&hub.0.1, installation)
                .join(format!("{}.tsv", crate::hex_encode(panel.as_bytes()))),
        )
    }

    pub(crate) fn ledger(&self) -> Option<Ledger> {
        Some(self.connected_hub()?.0.0.ledger.clone())
    }

    pub(crate) fn diagnostics_store(&self) -> Option<DiagnosticsStore> {
        Some(
            self.connected_hub()?
                .0
                .0
                .gate
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .diagnostics
                .clone(),
        )
    }

    pub(crate) fn activate_plugin(&self, plugin: &str, hold_ui: bool) -> Result<(), ErrorCode> {
        self.queue_plugin_window(plugin, |window, plugin| Command::Activate {
            window,
            plugin,
            hold_ui,
        })
    }

    pub(crate) fn release_plugin_ui(&self, plugin: &str) -> Result<(), ErrorCode> {
        self.queue_plugin_window(plugin, |window, plugin| Command::ReleaseUi {
            window,
            plugin,
        })
    }

    pub(crate) fn retry_suspended_plugin(&self, plugin: &str) -> Result<(), ErrorCode> {
        self.queue_plugin_window(plugin, |window, plugin| Command::RetrySuspended {
            window,
            plugin,
        })
    }

    pub(crate) fn sync_subtitle_window(
        &self,
        session_id: Id,
        media_id: Id,
        track_id: Option<i64>,
        track_revisions: BTreeMap<i64, u64>,
        alive_workbenches: BTreeSet<Id>,
    ) {
        let Some(inbox) = self.connected_inbox() else {
            return;
        };
        let mut state = inbox.lock();
        if !state.closed {
            state.subtitle.session_id = session_id;
            state.subtitle.media_id = media_id;
            state.subtitle.track_id = track_id;
            state.subtitle.track_revisions = track_revisions;
            state.subtitle.alive_workbenches = alive_workbenches;
        }
    }

    pub(crate) fn access(&self, plugin: &str) -> Result<WindowAccess, ErrorCode> {
        self.copy_access(plugin, WindowAccess::clone)
    }

    pub(crate) fn file_access(&self, plugin: &str) -> Option<(FileExecutor, Generation)> {
        self.copy_access(plugin, |access| {
            access
                .capabilities
                .contains(&Capability::ReadState)
                .then(|| (access.files.clone(), access.generation))
        })
        .ok()
        .flatten()
    }

    // Validate and copy only this installation's handles under one lock.
    // File operations and cancellation must run after the guard is released.
    fn copy_access<T>(&self, plugin: &str, copy: fn(&WindowAccess) -> T) -> Result<T, ErrorCode> {
        let (_, inbox) = self.live_or(ErrorCode::StaleHandle)?;
        let catalog = self.catalog();
        let binding = catalog
            .active_plugin(plugin)
            .ok()
            .and_then(|p| p.binding.as_ref())
            .ok_or(ErrorCode::StaleHandle)?;
        let state = inbox.lock();
        if state.closed || !binding.is_live() {
            return Err(ErrorCode::StaleHandle);
        }
        let access = state
            .access
            .get(&binding.installed.installation_id)
            .ok_or(ErrorCode::Backpressure)?;
        if access.generation.media != state.generation.media
            || access.generation.context != state.generation.context
        {
            return Err(ErrorCode::StaleHandle);
        }
        Ok(copy(access))
    }

    pub(crate) fn is_ready(&self, plugin: &str) -> bool {
        let Some(inbox) = self.connected_inbox() else {
            return false;
        };
        self.catalog()
            .plugin(plugin)
            .filter(|p| p.status == PluginStatus::Ready)
            .and_then(|p| p.binding.as_ref())
            .is_some_and(|b| {
                if !b.is_live() {
                    return false;
                }
                let state = inbox.lock();
                !state.closed && state.ready.contains(&b.installed.installation_id)
            })
    }

    pub(crate) fn notify_wake(&self) {
        if let Some(inbox) = self.connected_inbox() {
            inbox.notify();
        }
    }

    pub(crate) fn waker(&self) -> Option<Arc<dyn Fn() + Send + Sync>> {
        let weak = Arc::downgrade(self.connected_inbox()?);
        Some(Arc::new(move || {
            if let Some(inbox) = weak.upgrade() {
                inbox.notify();
            }
        }))
    }

    /// Drains up to `max_notices` live notices and `max_commands` live guest commands,
    /// returning the installations synced after this batch. Acknowledge the wake
    /// and snapshot readiness under one lock so a new attachment cannot lose its wake.
    pub(crate) fn poll_bounded(
        &self,
        max_notices: usize,
        max_commands: usize,
    ) -> (Vec<Notice>, BTreeSet<String>) {
        let (hub, inbox) = match &self.state {
            ClientState::Connected { hub, inbox } => (hub, inbox),
            ClientState::Unavailable { error, .. } => {
                if max_notices == 0 {
                    return Default::default();
                }
                let notices = error
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .take()
                    .map(|code| Notice::Error {
                        plugin: None,
                        request: None,
                        code,
                        message: None,
                    })
                    .into_iter()
                    .collect();
                return (notices, BTreeSet::new());
            }
        };
        let mut state = inbox.lock();
        let queued = state.notices.len();
        state.wake_pending = false;
        if std::mem::take(&mut state.lifecycle_overflow) {
            log::warn!(
                "plugin window inbox overflowed while delivering lifecycle notices (cap={}); some lifecycle notices were dropped",
                super::INBOX_TOTAL_LIMIT
            );
        }
        let generation = state.generation;
        let mut out = Vec::new();
        let mut command_count = 0usize;
        while out.len() < max_notices
            && let Some(mut notice) = state.notices.pop_front()
        {
            let keep = match &mut notice {
                Notice::Commands(batch) => {
                    if !batch.binding.is_live() || batch.update.is_cancelled() {
                        false
                    } else if batch.update.window.is_none() || batch.update.generation == generation
                    {
                        true
                    } else if batch.update.generation.context == generation.context {
                        let same_media = batch.update.generation.media == generation.media;
                        batch.indices.retain(|&index| {
                            let cmd = &batch.update.commands[index];
                            crate::scope::is_slot_command(cmd)
                                || (same_media
                                    && (crate::scope::media_update(cmd)
                                        || matches!(
                                            cmd,
                                            iris_api::v2::HostCommand::SetWorkbenchRegion { .. }
                                        )))
                        });
                        !batch.indices.is_empty()
                    } else {
                        false
                    }
                }
                Notice::Page { generation: g, .. } if g.context != generation.context => false,
                Notice::Playback { generation: g, .. } if *g != generation => false,
                Notice::Page { .. } | Notice::Playback { .. } => notice
                    .check_source_reply(&mut state.requests, |binding| {
                        (!binding.is_live()).then_some(ErrorCode::Cancelled)
                    }),
                Notice::Browser {
                    binding,
                    generation: g,
                    ..
                } => binding.is_live() && g.context == generation.context,
                Notice::Origin(review) => {
                    review.binding.is_live() && review.generation.context == generation.context
                }
                _ => true,
            };
            if !keep {
                continue;
            }
            if let Notice::Commands(batch) = &mut notice {
                let remaining = max_commands.saturating_sub(command_count);
                if remaining == 0 {
                    state.notices.push_front(notice);
                    break;
                }
                if batch.indices.len() > remaining {
                    let rest = batch.indices.split_off(remaining);
                    let head = Notice::Commands(super::Commands {
                        binding: batch.binding.clone(),
                        update: batch.update.clone(),
                        replay: batch.replay,
                        indices: std::mem::take(&mut batch.indices),
                    });
                    batch.indices = rest;
                    state.notices.push_front(notice);
                    out.push(head);
                    break;
                }
                command_count += batch.indices.len();
            }
            out.push(notice);
        }
        let remaining = state.notices.len();
        let rearm = remaining > 0 && !state.closed;
        // Partial polls matter to the coordinator only when they can unblock
        // a replay. Draining the last notice also lets it re-evaluate standby.
        let can_unblock_replay = queued + super::GLOBAL_REPLAY_LIMIT > super::INBOX_NORMAL_LIMIT
            && remaining < super::INBOX_NORMAL_LIMIT;
        let freed_capacity =
            remaining < queued && !state.closed && (remaining == 0 || can_unblock_replay);
        let mut synced = state.ready.clone();
        if rearm {
            state.wake_pending = true;
            for notice in &state.notices {
                if let Notice::Commands(batch) = notice
                    && batch.replay
                {
                    synced.remove(&batch.binding.installed.installation_id);
                }
            }
        }
        drop(state);
        if freed_capacity {
            hub.0.0.signal();
        }
        // A slow window can drain an old uninstall after a sibling already
        // reinstalled the same plugin. Never tear down that new installation.
        out.retain(|notice| match notice {
            Notice::Uninstalled(id) => !self.catalog().plugins.iter().any(|p| p.id == *id),
            _ => true,
        });
        if rearm {
            let _ = inbox.wake.unbounded_send(());
        }
        (out, synced)
    }

    pub(crate) fn send(
        &self,
        plugin: &str,
        event: HostEvent<serde_json::Value>,
    ) -> Result<(), ErrorCode> {
        let wake = is_wake_event(&event);
        self.send_with_options(
            plugin,
            event,
            EventOrigin::Ordinary {
                user_initiated: false,
            },
            wake,
            None,
        )
    }

    pub(crate) fn send_from_window(
        &self,
        catalog: &Catalog,
        plugin: &str,
        event: HostEvent<serde_json::Value>,
        user: bool,
    ) -> Result<(), ErrorCode> {
        if !user && !is_wake_event(&event) {
            return self.send(plugin, event);
        }
        let user_initiated = user
            && matches!(
                event,
                HostEvent::Command { .. }
                    | HostEvent::DockPanelAction { .. }
                    | HostEvent::Action { .. }
            );
        let (_, origin) = self.observed_origin(catalog.active_plugin(plugin)?, user_initiated)?;
        self.send_with_options(plugin, event, origin, true, None)
    }

    pub(crate) fn send_with_options(
        &self,
        plugin: &str,
        event: HostEvent<serde_json::Value>,
        origin: EventOrigin,
        wake_if_dormant: bool,
        attachment: Option<(Id, Arc<Blob>)>,
    ) -> Result<(), ErrorCode> {
        Self::ordinary_event(&event)?;
        self.send_request(plugin, event, None, origin, wake_if_dormant, attachment)
    }

    fn ordinary_event(event: &HostEvent<serde_json::Value>) -> Result<(), ErrorCode> {
        if matches!(
            event,
            HostEvent::DependencyAvailability { .. }
                | HostEvent::ReceiveText { .. }
                | HostEvent::DeliveryResult { .. }
                | HostEvent::ContentAction { .. }
                | HostEvent::ModalSubmit { .. }
                | HostEvent::SourceEntryAction { .. }
                | HostEvent::CollectionRead { .. }
                | HostEvent::ComponentUse { .. }
                | HostEvent::ComponentCommand { .. }
                | HostEvent::SourceBrowse { .. }
                | HostEvent::SourceResolve { .. }
                | HostEvent::ResolveUrl { .. }
                | HostEvent::RequestCancelled { .. }
        ) {
            return Err(ErrorCode::Denied);
        }
        Ok(())
    }

    pub(crate) fn broadcast(
        &self,
        event: HostEvent<serde_json::Value>,
        recipients: &[(&str, bool)],
        mut record: impl FnMut(Option<&str>, Result<(), ErrorCode>),
    ) {
        let generation = self.generation();
        if crate::scope::event_generation_stale(&event, generation) {
            return;
        }
        // Dormant plugins need a snapshot for their next attachment, not a
        // notification. Move the chapter list when no other owner needs it.
        if recipients.is_empty() {
            if let HostEvent::MediaOpened { snapshot, .. }
            | HostEvent::StateChanged { snapshot, .. } = event
            {
                record(None, self.store_snapshot(generation, snapshot));
            }
            return;
        }
        let event = match Self::ordinary_event(&event).and_then(|_| Self::prepare_event(event)) {
            Ok(event) => event,
            Err(error) => {
                for &(plugin, _) in recipients {
                    record(Some(plugin), Err(error));
                }
                return;
            }
        };
        if let HostEvent::MediaOpened { snapshot, .. } | HostEvent::StateChanged { snapshot, .. } =
            event.as_ref()
        {
            // This envelope was already measured with its snapshot included.
            record(
                None,
                self.queue_window(|window| Command::Snapshot {
                    window,
                    generation,
                    snapshot: Box::new(snapshot.clone()),
                }),
            );
        }
        let wake = is_wake_event(&event);
        for &(plugin, trigger) in recipients {
            let result = self.queue_event(
                plugin,
                event.clone(),
                None,
                EventOrigin::Ordinary {
                    user_initiated: false,
                },
                wake || trigger,
                None,
            );
            record(Some(plugin), result);
        }
    }

    pub(crate) fn send_panel(
        &self,
        plugin: &str,
        event: HostEvent<serde_json::Value>,
        origin: crate::hub::EventOrigin,
        attachment: Option<(Id, Arc<Blob>)>,
    ) -> Result<(), ErrorCode> {
        let wake = matches!(event, HostEvent::DockPanelOpened { .. });
        self.send_request(plugin, event, None, origin, wake, attachment)
    }
    pub(crate) fn send_workbench(
        &self,
        plugin: &str,
        event: HostEvent<serde_json::Value>,
        origin: crate::hub::EventOrigin,
    ) -> Result<(), ErrorCode> {
        let wake = !matches!(
            event,
            HostEvent::ComponentUse {
                change: iris_api::v2::ComponentChange::End,
                ..
            }
        );
        self.send_request(plugin, event, None, origin, wake, None)
    }

    fn prepare_event(
        mut event: HostEvent<serde_json::Value>,
    ) -> Result<Arc<HostEvent<serde_json::Value>>, ErrorCode> {
        crate::fit_chapters(
            &mut event,
            iris_api::v2::MESSAGE_LIMIT - 1024,
            crate::event_chapters,
        )?;
        Ok(Arc::new(event))
    }

    fn send_request(
        &self,
        plugin: &str,
        event: HostEvent<serde_json::Value>,
        request: Option<Arc<RequestTicket>>,
        origin: crate::hub::EventOrigin,
        wake_if_dormant: bool,
        attachment: Option<(Id, Arc<Blob>)>,
    ) -> Result<(), ErrorCode> {
        self.queue_event(
            plugin,
            Self::prepare_event(event)?,
            request,
            origin,
            wake_if_dormant,
            attachment,
        )
    }

    fn queue_event(
        &self,
        plugin: &str,
        event: Arc<HostEvent<serde_json::Value>>,
        request: Option<Arc<RequestTicket>>,
        origin: crate::hub::EventOrigin,
        wake_if_dormant: bool,
        attachment: Option<(Id, Arc<Blob>)>,
    ) -> Result<(), ErrorCode> {
        let (_, inbox) = self.live()?;
        super::super::validation::identifier(plugin)?;
        let (generation, queue_revision) = {
            let state = inbox.lock();
            if state.closed {
                return Err(ErrorCode::Cancelled);
            }
            (
                state.generation,
                inbox.queue_revision.load(Ordering::Relaxed),
            )
        };
        self.queue(Command::Send {
            queue_revision,
            window: inbox.id,
            plugin: plugin.into(),
            event,
            generation,
            request,
            origin,
            wake_if_dormant,
            attachment,
        })
    }

    pub(crate) fn advance(&self, generation: Generation) -> Result<(), ErrorCode> {
        let (hub, inbox) = self.live()?;
        let owners: Vec<_> = self
            .catalog()
            .plugins
            .iter()
            .filter_map(|p| {
                p.binding
                    .as_ref()
                    .map(|b| b.installed.installation_id.clone())
                    .or_else(|| p.installed.as_ref().map(|i| i.installation_id.clone()))
            })
            .collect();
        let mut gate = hub.0.0.gate.lock().unwrap_or_else(|e| e.into_inner());
        if gate.shutdown {
            return Err(ErrorCode::Cancelled);
        }
        let accesses_to_cancel = {
            let mut state = inbox.lock();
            if state.closed {
                return Err(ErrorCode::Cancelled);
            }
            let old = state.generation;
            if !old.can_stay_or_advance_to(generation) {
                return Err(ErrorCode::StaleHandle);
            }
            if generation == old {
                return Ok(());
            }
            // One reserved, coalescing lifecycle command per admitted window. A
            // flooded ordinary queue must not stop native playback or seek cleanup.
            gate.commands
                .retain(|c| !matches!(c, Command::Advance { window, .. } if *window == inbox.id));
            gate.commands.push_back(Command::Advance {
                window: inbox.id,
                generation,
            });
            state.generation = generation;
            if generation.media != old.media {
                state.subtitle.media_id = generation.media;
                state.subtitle.track_id = None;
                state.subtitle.track_revisions.clear();
            }
            for owner in &owners {
                if generation.context != old.context {
                    state.requests.cancel_owner(owner);
                } else if generation.media != old.media {
                    state.requests.cancel_resolves(owner);
                }
            }
            if generation.media != old.media {
                state
                    .access
                    .values()
                    .map(|access| access.cancel.clone())
                    .collect::<Vec<_>>()
            } else {
                Vec::new()
            }
        };
        gate.wake = true;
        hub.0.0.changed.notify_one();
        drop(gate);
        for cancel in accesses_to_cancel {
            cancel.cancel();
        }
        Ok(())
    }

    /// User input belongs to the package the window observed, even when it
    /// has no live binding yet and the event itself will start its control.
    pub(crate) fn observed_origin<'a>(
        &self,
        info: &'a PluginInfo,
        user_initiated: bool,
    ) -> Result<(&'a Installed, EventOrigin), ErrorCode> {
        if !info.same_activation(self.catalog().active_plugin(&info.id)?) {
            return Err(ErrorCode::StaleHandle);
        }
        let seen = info.effective_installed().ok_or(ErrorCode::StaleHandle)?;
        Ok((
            seen,
            EventOrigin::Installed {
                installation: seen.installation_id.clone(),
                digest: seen.digest,
                activation: info.activation.clone(),
                user_initiated,
            },
        ))
    }

    pub(crate) fn browse(
        &self,
        seen: &PluginInfo,
        target: BrowseTarget,
    ) -> Result<(Id, Id), ErrorCode> {
        let (_, inbox) = self.live_or(ErrorCode::StaleHandle)?;
        let (seen, origin) = self.observed_origin(seen, false)?;
        let owner = &seen.installation_id;
        let (view, ticket) = {
            let mut state = inbox.lock();
            if state.closed {
                return Err(ErrorCode::Cancelled);
            }
            let context_gen = state.generation.context;
            state
                .requests
                .open_view(owner, context_gen, target.clone())?
        };
        let id = ticket.id;
        if let Err(error) = self.send_request(
            &seen.plugin_id,
            source_browse_event(id, target, None),
            Some(ticket),
            origin,
            true,
            None,
        ) {
            let _ = inbox.lock().requests.close_view(owner, view);
            return Err(error);
        }
        Ok((view, id))
    }

    pub(crate) fn next_page(
        &self,
        seen: &PluginInfo,
        view: Id,
        cursor: &str,
    ) -> Result<Id, ErrorCode> {
        let (_, inbox) = self.live_or(ErrorCode::StaleHandle)?;
        let (seen, origin) = self.observed_origin(seen, false)?;
        let owner = &seen.installation_id;
        let (ticket, target) = {
            let mut state = inbox.lock();
            if state.closed {
                return Err(ErrorCode::Cancelled);
            }
            let target = state.requests.target(owner, view)?.clone();
            (state.requests.next_page(owner, view, cursor)?, target)
        };
        let id = ticket.id;
        let result = self.send_request(
            &seen.plugin_id,
            source_browse_event(id, target, Some(cursor.into())),
            Some(ticket),
            origin,
            true,
            None,
        );
        self.finish_send(inbox, owner, id, result)?;
        Ok(id)
    }

    pub(crate) fn resolve(
        &self,
        seen: &PluginInfo,
        source: &str,
        folder: Option<String>,
        entry: &str,
        variant: Option<String>,
        next_media: bool,
    ) -> Result<Id, ErrorCode> {
        self.issue(
            seen,
            RequestTarget::Resolve {
                source: source.into(),
                entry: entry.into(),
                variant: variant.clone(),
                next_media,
            },
            |id| HostEvent::SourceResolve {
                request_id: id,
                source_id: source.into(),
                folder_id: folder,
                entry_id: entry.into(),
                variant,
            },
        )
    }

    pub(crate) fn resolve_url(&self, seen: &PluginInfo, url: &str) -> Result<Id, ErrorCode> {
        self.issue(seen, RequestTarget::Url { url: url.into() }, |id| {
            HostEvent::ResolveUrl {
                request_id: id,
                url: url.into(),
            }
        })
    }

    fn issue(
        &self,
        seen: &PluginInfo,
        target: RequestTarget,
        event: impl FnOnce(Id) -> HostEvent<serde_json::Value>,
    ) -> Result<Id, ErrorCode> {
        let (_, inbox) = self.live_or(ErrorCode::StaleHandle)?;
        let (seen, origin) = self.observed_origin(seen, false)?;
        let owner = &seen.installation_id;
        let ticket = {
            let mut state = inbox.lock();
            if state.closed {
                return Err(ErrorCode::Cancelled);
            }
            let context_gen = state.generation.context;
            state.requests.issue(owner, context_gen, target)?
        };
        let id = ticket.id;
        let result =
            self.send_request(&seen.plugin_id, event(id), Some(ticket), origin, true, None);
        self.finish_send(inbox, owner, id, result)?;
        Ok(id)
    }

    fn finish_send(
        &self,
        inbox: &Arc<Inbox>,
        owner: &str,
        id: Id,
        result: Result<(), ErrorCode>,
    ) -> Result<(), ErrorCode> {
        if result.is_err() {
            let mut state = inbox.lock();
            let context_gen = state.generation.context;
            let _ = state.requests.fail(owner, id, context_gen);
        }
        result
    }

    pub(crate) fn close_view(&self, plugin: &str, view: Id) -> Result<(), ErrorCode> {
        let (hub, inbox) = self.live_or(ErrorCode::StaleHandle)?;
        let catalog = self.catalog();
        let owner = &catalog.active_installation(plugin)?.installation_id;
        let ids = inbox.lock().requests.close_view(owner, view)?;
        Self::cancel_notices(hub, inbox, plugin, ids);
        Ok(())
    }

    pub(crate) fn cancel_request(&self, plugin: &str, request: Id) -> Result<bool, ErrorCode> {
        let (hub, inbox) = self.live_or(ErrorCode::StaleHandle)?;
        let catalog = self.catalog();
        let owner = &catalog.active_installation(plugin)?.installation_id;
        let cancelled = {
            let mut state = inbox.lock();
            // A committed page has left the pending table, but its worker may
            // still own the ticket. Consult the same live reply as poll_bounded.
            if !state.closed
                && state.notices.iter().any(|notice| {
                    matches!(notice, Notice::Page { generation, request: id, .. }
                    if *id == request && generation.context == state.generation.context)
                        && notice
                            .source_reply(&state.requests)
                            .is_some_and(|(binding, _)| {
                                &binding.installed.installation_id == owner && binding.is_live()
                            })
                })
            {
                return Ok(false);
            }
            state.requests.cancel_request(owner, request)?
        };
        if cancelled {
            Self::cancel_notices(hub, inbox, plugin, vec![request]);
        }
        Ok(true)
    }

    fn cancel_notices(hub: &Hub, inbox: &Arc<Inbox>, plugin: &str, ids: Vec<Id>) {
        {
            let mut state = inbox.lock();
            let entry = state.cancelled.entry(plugin.into()).or_default();
            // A plugin is stopped if cancellations outpace its callback queue.
            // Id(0), which is never issued as a request, is the overflow marker.
            if entry.len() + ids.len() > 128 {
                entry.clear();
                entry.insert(Id(0));
            } else if !entry.contains(&Id(0)) {
                entry.extend(ids);
            }
        }
        hub.0.0.signal();
    }

    pub(crate) fn set_enabled(&self, plugin: &str, enabled: bool) -> Result<(), ErrorCode> {
        super::super::validation::identifier(plugin)?;
        self.queue(Command::Enabled {
            plugin: plugin.into(),
            enabled,
        })
    }

    pub(crate) fn uninstall(
        &self,
        plugin: &str,
        installation_id: &str,
        keep_data: bool,
    ) -> Result<(), ErrorCode> {
        self.queue_plugin_window(plugin, |window, plugin| Command::Uninstall {
            window,
            plugin,
            installation_id: installation_id.to_owned(),
            keep_data,
        })
    }

    pub(crate) fn reload_with_disabled(&self, disabled: BTreeSet<String>) -> Result<(), ErrorCode> {
        self.queue(Command::Reload {
            disabled: Some(disabled),
        })
    }

    pub(crate) fn review(&self, path: PathBuf) -> Result<Id, ErrorCode> {
        self.queue_path_review(path, |window, id, path| Command::Review {
            window,
            id,
            path,
        })
    }

    pub(crate) fn review_github(
        &self,
        bytes: Vec<u8>,
        github: Option<crate::github::GithubSourceRecord>,
    ) -> Result<Id, ErrorCode> {
        if bytes.len() > crate::package::PACKAGE_LIMIT {
            return Err(ErrorCode::QuotaExceeded);
        }
        let id = Id(super::super::instance::next_id()?);
        self.queue_window(|window| Command::ReviewGithub {
            window,
            id,
            bytes,
            github,
        })?;
        Ok(id)
    }

    pub(crate) fn apply_github_update(
        &self,
        bytes: Vec<u8>,
        github: crate::github::GithubSourceRecord,
        manual: bool,
    ) -> Result<(), ErrorCode> {
        if bytes.len() > crate::package::PACKAGE_LIMIT {
            return Err(ErrorCode::QuotaExceeded);
        }
        self.queue_window(|window| Command::ApplyGithubUpdate {
            window,
            bytes,
            github,
            manual,
        })
    }

    pub(crate) fn set_github_policy(
        &self,
        plugin: &str,
        auto_update: bool,
        unpin: bool,
    ) -> Result<(), ErrorCode> {
        self.queue_plugin_window(plugin, |window, plugin| Command::SetGithubPolicy {
            window,
            plugin,
            auto_update,
            unpin,
        })
    }

    pub(crate) fn approve(
        &self,
        id: Id,
        grants: BTreeSet<Capability>,
        keep_identity: bool,
    ) -> Result<(), ErrorCode> {
        self.queue_window(|window| Command::Approve {
            window,
            id,
            grants,
            keep_identity,
        })
    }

    pub(crate) fn dismiss_review(&self, id: Id) -> Result<(), ErrorCode> {
        self.queue_window(|window| Command::DismissReview { window, id })
    }

    /// Called by the host consent sheet, never by a plugin-defined widget.
    pub(crate) fn confirm_origin(
        &self,
        id: Id,
        allow: bool,
        insecure_auth: bool,
    ) -> Result<(), ErrorCode> {
        self.queue_window(|window| Command::ConfirmOrigin {
            window,
            id,
            allow,
            insecure_auth,
        })
    }

    pub(super) fn queue(&self, command: Command) -> Result<(), ErrorCode> {
        let (hub, inbox) = self.live()?;
        if inbox.is_closed() {
            return Err(ErrorCode::Cancelled);
        }
        hub.0.0.enqueue(command)
    }

    pub(crate) fn shutdown(&self) {
        match &self.state {
            ClientState::Connected { hub, inbox } => {
                let first_close = {
                    let mut state = inbox.lock();
                    if state.closed {
                        false
                    } else {
                        state.closed = true;
                        state.notices.clear();
                        state.ready.clear();
                        state.access.clear();
                        state.retained_session_owners.clear();
                        true
                    }
                };
                if first_close {
                    // Lifecycle cancellation has its own slot; a full ordinary queue
                    // cannot prevent closing a window or release admission prematurely.
                    hub.0.0.signal();
                }
            }
            ClientState::Unavailable { error, .. } => {
                error.lock().unwrap_or_else(|e| e.into_inner()).take();
            }
        }
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn source_browse_event(
    request_id: Id,
    target: BrowseTarget,
    page: Option<String>,
) -> HostEvent<serde_json::Value> {
    HostEvent::SourceBrowse {
        request_id,
        source_id: target.source,
        folder_id: target.folder,
        page,
        query: target.query,
        filters: target.filters,
    }
}

fn is_wake_event(event: &HostEvent<serde_json::Value>) -> bool {
    matches!(
        event,
        HostEvent::DockPanelOpened { .. }
            | HostEvent::DockPanelAction { .. }
            | HostEvent::Command { .. }
            | HostEvent::Action { .. }
            | HostEvent::SourceEntryAction { .. }
            | HostEvent::SourceManage { .. }
            | HostEvent::PresetActivated
            | HostEvent::SelectionGranted { .. }
            | HostEvent::WorkbenchRegionRequest { .. }
            | HostEvent::SubtitleTranslateRequest { .. }
    )
}

#[cfg(test)]
mod tests {
    use super::{Client, Command, ErrorCode, Notice};

    #[test]
    fn chapter_prefix_accounts_for_the_complete_action_and_json_escaping() {
        use iris_api::v2::{HostEvent, Id, WireU64, enhance::Chapter, source::PlaybackSnapshot};

        let action = |count: u64| HostEvent::<serde_json::Value>::DockPanelAction {
            mount_id: Id(7),
            revision: WireU64(1),
            id: "pick".into(),
            value: Some("quoted \"value\"".into()),
            editor: None,
            snapshot: Some(PlaybackSnapshot {
                chapter: Some(2),
                chapters: (0..count)
                    .map(|i| Chapter {
                        start_ms: WireU64(u64::MAX - 2 + i),
                        title: format!("章節 \"{i}\" \\"),
                    })
                    .collect(),
                ..Default::default()
            }),
        };
        for keep in 0..=3 {
            let expected = serde_json::to_vec(&action(keep)).unwrap();
            let mut event = action(3);
            crate::fit_chapters(&mut event, expected.len(), crate::event_chapters).unwrap();
            assert_eq!(serde_json::to_vec(&event).unwrap(), expected);
        }
        let limit = serde_json::to_vec(&action(0)).unwrap().len() - 1;
        for mut event in [action(0), action(3)] {
            let before = serde_json::to_vec(&event).unwrap();
            assert_eq!(
                crate::fit_chapters(&mut event, limit, crate::event_chapters),
                Err(ErrorCode::QuotaExceeded)
            );
            assert_eq!(serde_json::to_vec(&event).unwrap(), before);
        }
    }

    impl Client {
        pub(crate) fn poll(&self) -> Vec<Notice> {
            self.poll_bounded(usize::MAX, usize::MAX).0
        }

        pub(crate) fn queued_commands(&self) -> usize {
            let (_, inbox) = self.live().unwrap();
            inbox
                .lock()
                .notices
                .iter()
                .filter_map(|notice| match notice {
                    Notice::Commands(batch) => Some(batch.indices.len()),
                    _ => None,
                })
                .sum()
        }

        pub(crate) fn reload(&self) -> Result<(), ErrorCode> {
            self.queue(Command::Reload { disabled: None })
        }
    }
}
