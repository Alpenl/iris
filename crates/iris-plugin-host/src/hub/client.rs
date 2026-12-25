use super::{Binding, Catalog, Command, Hub, Inbox, Notice, PluginStatus};
use crate::{
    diagnostics::DiagnosticsStore,
    instance::Blob,
    ledger::Ledger,
    requests::{BrowseTarget, RequestTarget, RequestTicket},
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

impl Client {
    pub(super) fn connected(hub: Hub, inbox: Arc<Inbox>) -> Self {
        Self {
            state: ClientState::Connected { hub, inbox },
        }
    }

    /// A lightweight error-only client with no workers, ledger, condvar, or disk access.
    pub(crate) fn unavailable(code: ErrorCode) -> (Self, UnboundedReceiver<()>) {
        let (wake, rx) = unbounded();
        let _ = wake.unbounded_send(());
        let catalog = Arc::new(Catalog {
            revision: 0,
            plugins: Vec::new(),
        });
        (
            Self {
                state: ClientState::Unavailable {
                    error: Mutex::new(Some(code)),
                    catalog,
                },
            },
            rx,
        )
    }

    /// A silent permanently disconnected client used by Safe Mode (emits no startup error toast).
    pub(crate) fn unavailable_silent() -> (Self, UnboundedReceiver<()>) {
        let (_wake, rx) = unbounded();
        let catalog = Arc::new(Catalog {
            revision: 0,
            plugins: Vec::new(),
        });
        (
            Self {
                state: ClientState::Unavailable {
                    error: Mutex::new(None),
                    catalog,
                },
            },
            rx,
        )
    }

    pub(super) fn live(&self) -> Result<(&Hub, &Arc<Inbox>), ErrorCode> {
        match &self.state {
            ClientState::Connected { hub, inbox } => Ok((hub, inbox)),
            ClientState::Unavailable { .. } => Err(ErrorCode::Cancelled),
        }
    }

    pub(crate) fn window_id(&self) -> Id {
        match &self.state {
            ClientState::Connected { inbox, .. } => inbox.id,
            ClientState::Unavailable { .. } => Id(0),
        }
    }

    pub(crate) fn set_queue_revision(&self, revision: u64) {
        if let Ok((_, inbox)) = self.live() {
            inbox.queue_revision.store(revision, Ordering::Relaxed);
        }
    }

    pub(crate) fn generation(&self) -> Generation {
        match &self.state {
            ClientState::Connected { inbox, .. } => inbox.generation(),
            ClientState::Unavailable { .. } => Generation::default(),
        }
    }

    pub(crate) fn update_snapshot(&self, snapshot: PlaybackSnapshot) -> Result<(), ErrorCode> {
        let (_, inbox) = self.live()?;
        crate::json_fits(&snapshot, iris_api::v2::MESSAGE_LIMIT - 1024)?;
        self.queue(Command::Snapshot {
            window: inbox.id,
            snapshot,
        })
    }

    pub(crate) fn sync_chapters(
        &self,
        duration: f64,
        chapters: Vec<iris_api::v2::enhance::Chapter>,
    ) -> Result<(), ErrorCode> {
        let (_, inbox) = self.live()?;
        crate::json_fits(&chapters, iris_api::v2::MESSAGE_LIMIT - 2048)?;
        self.queue(Command::SyncChapters {
            window: inbox.id,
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
        let ClientState::Connected { hub, .. } = &self.state else {
            return None;
        };
        hub.load_package_asset(installation_id, content_digest, normalized_path)
    }

    pub(crate) fn subtitle_transfers(&self) -> Option<SubtitleTransferRegistry> {
        let ClientState::Connected { hub, .. } = &self.state else {
            return None;
        };
        Some(hub.subtitle_transfers())
    }

    pub(crate) fn panel_layout_path(&self, installation: &str, panel: &str) -> Option<PathBuf> {
        let ClientState::Connected { hub, .. } = &self.state else {
            return None;
        };
        Some(
            crate::installation::panel_layout_dir(&hub.0.1, installation).join(format!(
                "{}.tsv",
                crate::installation::hex(panel.as_bytes())
            )),
        )
    }

    pub(crate) fn ledger(&self) -> Option<Ledger> {
        let ClientState::Connected { hub, .. } = &self.state else {
            return None;
        };
        Some(hub.0.0.ledger.clone())
    }

    pub(crate) fn diagnostics_store(&self) -> Option<DiagnosticsStore> {
        let ClientState::Connected { hub, .. } = &self.state else {
            return None;
        };
        Some(
            hub.0
                .0
                .gate
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .diagnostics
                .clone(),
        )
    }

    pub(crate) fn activate_plugin(&self, plugin: &str, hold_ui: bool) -> Result<(), ErrorCode> {
        let (_, inbox) = self.live()?;
        super::super::validation::identifier(plugin)?;
        self.queue(Command::Activate {
            window: inbox.id,
            plugin: plugin.into(),
            hold_ui,
        })
    }

    pub(crate) fn release_plugin_ui(&self, plugin: &str) -> Result<(), ErrorCode> {
        let (_, inbox) = self.live()?;
        super::super::validation::identifier(plugin)?;
        self.queue(Command::ReleaseUi {
            window: inbox.id,
            plugin: plugin.into(),
        })
    }

    pub(crate) fn retry_suspended_plugin(&self, plugin: &str) -> Result<(), ErrorCode> {
        let (_, inbox) = self.live()?;
        super::super::validation::identifier(plugin)?;
        self.queue(Command::RetrySuspended {
            window: inbox.id,
            plugin: plugin.into(),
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
        let ClientState::Connected { inbox, .. } = &self.state else {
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

    pub(crate) fn access(
        &self,
        plugin: &str,
    ) -> Result<super::super::runtime::WindowAccess, ErrorCode> {
        let (_, inbox) = match &self.state {
            ClientState::Connected { hub, inbox } => (hub, inbox),
            ClientState::Unavailable { .. } => return Err(ErrorCode::StaleHandle),
        };
        let binding = self.binding(plugin)?;
        let snap = inbox.snapshot();
        if snap.closed {
            return Err(ErrorCode::StaleHandle);
        }
        let access = snap
            .access
            .get(&binding.installed.installation_id)
            .cloned()
            .ok_or(ErrorCode::Backpressure)?;
        if access.generation.media != snap.generation.media
            || access.generation.context != snap.generation.context
        {
            return Err(ErrorCode::StaleHandle);
        }
        Ok(access)
    }

    pub(crate) fn is_ready(&self, plugin: &str) -> bool {
        let ClientState::Connected { inbox, .. } = &self.state else {
            return false;
        };
        self.catalog()
            .plugins
            .iter()
            .find(|p| p.id == plugin && p.status == PluginStatus::Ready)
            .and_then(|p| p.binding.as_ref())
            .is_some_and(|b| {
                if !b.is_live() {
                    return false;
                }
                let state = inbox.lock();
                !state.closed && state.ready.contains(&b.installed.installation_id)
            })
    }

    pub(crate) fn ready_installations(&self) -> BTreeSet<String> {
        match &self.state {
            ClientState::Connected { inbox, .. } => inbox.lock().ready.clone(),
            ClientState::Unavailable { .. } => BTreeSet::new(),
        }
    }

    pub(crate) fn notify_wake(&self) {
        if let ClientState::Connected { inbox, .. } = &self.state {
            inbox.notify();
        }
    }

    pub(crate) fn waker(&self) -> Option<Arc<dyn Fn() + Send + Sync>> {
        match &self.state {
            ClientState::Connected { inbox, .. } => {
                let weak = Arc::downgrade(inbox);
                Some(Arc::new(move || {
                    if let Some(inbox) = weak.upgrade() {
                        inbox.notify();
                    }
                }))
            }
            ClientState::Unavailable { .. } => None,
        }
    }

    /// Drains up to `max_notices` live notices and `max_commands` live guest commands,
    /// discarding stale-generation entries immediately while leaving unread notices in
    /// [`Inbox`] so backpressure (`notices.len() >= 32`) remains enforced.
    pub(crate) fn poll_bounded(&self, max_notices: usize, max_commands: usize) -> Vec<Notice> {
        let (hub, inbox) = match &self.state {
            ClientState::Connected { hub, inbox } => (hub, inbox),
            ClientState::Unavailable { error, .. } => {
                if max_notices == 0 {
                    return Vec::new();
                }
                return error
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
            }
        };
        let mut state = inbox.lock();
        let had_notices = !state.notices.is_empty();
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
                            super::dispatch::is_slot_command(cmd)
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
                Notice::Page {
                    binding,
                    generation: g,
                    page,
                    ..
                } => {
                    binding.is_live()
                        && g.context == generation.context
                        && state
                            .requests
                            .target(&binding.installed.installation_id, page.view)
                            .is_ok()
                }
                Notice::Playback {
                    binding,
                    generation: g,
                    ticket,
                    ..
                } => binding.is_live() && *g == generation && !ticket.cancel.is_cancelled(),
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
        let rearm = !state.notices.is_empty() && !state.closed;
        let drained_empty = had_notices && state.notices.is_empty() && !state.closed;
        if rearm {
            state.wake_pending = true;
        }
        drop(state);
        if drained_empty {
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
        out
    }

    pub(crate) fn send(
        &self,
        plugin: &str,
        event: HostEvent<serde_json::Value>,
    ) -> Result<(), ErrorCode> {
        let wake = is_wake_event(&event);
        self.send_with_options(plugin, event, false, wake, None)
    }

    pub(crate) fn send_user_event(
        &self,
        plugin: &str,
        event: HostEvent<serde_json::Value>,
    ) -> Result<(), ErrorCode> {
        let user_initiated = matches!(
            event,
            HostEvent::Command { .. }
                | HostEvent::DockPanelAction { .. }
                | HostEvent::Action { .. }
                | HostEvent::ModalSubmit { .. }
                | HostEvent::SourceEntryAction { .. }
        );
        self.send_with_options(plugin, event, user_initiated, true, None)
    }

    pub(crate) fn send_wake_with_blob(
        &self,
        plugin: &str,
        event: HostEvent<serde_json::Value>,
        user_initiated: bool,
        attachment: Option<(Id, Arc<Blob>)>,
    ) -> Result<(), ErrorCode> {
        self.send_with_options(plugin, event, user_initiated, true, attachment)
    }

    fn send_with_options(
        &self,
        plugin: &str,
        event: HostEvent<serde_json::Value>,
        user_initiated: bool,
        wake_if_dormant: bool,
        attachment: Option<(Id, Arc<Blob>)>,
    ) -> Result<(), ErrorCode> {
        if matches!(
            event,
            HostEvent::ContentAction { .. }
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
        self.send_request(
            plugin,
            event,
            None,
            crate::hub::EventOrigin::Ordinary { user_initiated },
            wake_if_dormant,
            attachment,
        )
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

    fn send_request(
        &self,
        plugin: &str,
        event: HostEvent<serde_json::Value>,
        request: Option<Arc<RequestTicket>>,
        origin: crate::hub::EventOrigin,
        wake_if_dormant: bool,
        attachment: Option<(Id, Arc<Blob>)>,
    ) -> Result<(), ErrorCode> {
        let (_, inbox) = self.live()?;
        super::super::validation::identifier(plugin)?;
        crate::json_fits(&event, iris_api::v2::MESSAGE_LIMIT - 1024)?;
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
            event: Box::new(event),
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

    fn binding(&self, plugin: &str) -> Result<Arc<Binding>, ErrorCode> {
        self.catalog()
            .plugins
            .iter()
            .find(|p| {
                p.id == plugin
                    && p.enabled
                    && !matches!(
                        p.status,
                        PluginStatus::Failed(_)
                            | PluginStatus::FaultSuspended
                            | PluginStatus::Stopping
                            | PluginStatus::Disabled
                    )
            })
            .and_then(|p| p.binding.clone())
            .filter(|b| b.is_live())
            .ok_or(ErrorCode::StaleHandle)
    }

    /// Resolves an enabled plugin's installation ID even while `Dormant` or `Loading`
    /// so user-driven requests (`browse`/`resolve`/`resolve_url`) can trigger lazy activation.
    fn target_installation(&self, plugin: &str) -> Result<String, ErrorCode> {
        let catalog = self.catalog();
        let info = catalog
            .plugins
            .iter()
            .find(|p| p.id == plugin && p.enabled)
            .ok_or(ErrorCode::StaleHandle)?;
        match info.status {
            PluginStatus::Dormant | PluginStatus::Loading | PluginStatus::Ready => info
                .binding
                .as_ref()
                .filter(|b| b.is_live())
                .map(|b| b.installed.installation_id.clone())
                .or_else(|| info.installed.as_ref().map(|i| i.installation_id.clone()))
                .ok_or(ErrorCode::StaleHandle),
            PluginStatus::FaultSuspended => Err(ErrorCode::Denied),
            PluginStatus::Failed(_) | PluginStatus::Disabled | PluginStatus::Stopping => {
                Err(ErrorCode::StaleHandle)
            }
        }
    }

    pub(crate) fn browse(&self, plugin: &str, target: BrowseTarget) -> Result<(Id, Id), ErrorCode> {
        let (_, inbox) = match &self.state {
            ClientState::Connected { hub, inbox } => (hub, inbox),
            ClientState::Unavailable { .. } => return Err(ErrorCode::StaleHandle),
        };
        let owner = self.target_installation(plugin)?;
        let (view, ticket) = {
            let mut state = inbox.lock();
            if state.closed {
                return Err(ErrorCode::Cancelled);
            }
            let context_gen = state.generation.context;
            state
                .requests
                .open_view(&owner, context_gen, target.clone())?
        };
        let event = HostEvent::SourceBrowse {
            request_id: ticket.id,
            source_id: target.source,
            folder_id: target.folder,
            page: None,
            query: target.query,
            filters: target.filters,
        };
        let id = ticket.id;
        if let Err(error) = self.send_request(
            plugin,
            event,
            Some(ticket),
            crate::hub::EventOrigin::Ordinary {
                user_initiated: false,
            },
            true,
            None,
        ) {
            let _ = inbox.lock().requests.close_view(&owner, view);
            return Err(error);
        }
        Ok((view, id))
    }

    pub(crate) fn next_page(&self, plugin: &str, view: Id, cursor: &str) -> Result<Id, ErrorCode> {
        let (_, inbox) = match &self.state {
            ClientState::Connected { hub, inbox } => (hub, inbox),
            ClientState::Unavailable { .. } => return Err(ErrorCode::StaleHandle),
        };
        let owner = self.target_installation(plugin)?;
        let (ticket, target) = {
            let mut state = inbox.lock();
            if state.closed {
                return Err(ErrorCode::Cancelled);
            }
            let target = state.requests.target(&owner, view)?.clone();
            (state.requests.next_page(&owner, view, cursor)?, target)
        };
        let id = ticket.id;
        let result = self.send_request(
            plugin,
            HostEvent::SourceBrowse {
                request_id: id,
                source_id: target.source,
                folder_id: target.folder,
                page: Some(cursor.into()),
                query: target.query,
                filters: target.filters,
            },
            Some(ticket),
            crate::hub::EventOrigin::Ordinary {
                user_initiated: false,
            },
            true,
            None,
        );
        self.finish_send(inbox, &owner, id, result)?;
        Ok(id)
    }

    pub(crate) fn resolve(
        &self,
        plugin: &str,
        source: &str,
        folder: Option<String>,
        entry: &str,
        variant: Option<String>,
        next_media: bool,
    ) -> Result<Id, ErrorCode> {
        self.issue(
            plugin,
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

    pub(crate) fn resolve_url(&self, plugin: &str, url: &str) -> Result<Id, ErrorCode> {
        self.issue(plugin, RequestTarget::Url { url: url.into() }, |id| {
            HostEvent::ResolveUrl {
                request_id: id,
                url: url.into(),
            }
        })
    }

    fn issue(
        &self,
        plugin: &str,
        target: RequestTarget,
        event: impl FnOnce(Id) -> HostEvent<serde_json::Value>,
    ) -> Result<Id, ErrorCode> {
        let (_, inbox) = match &self.state {
            ClientState::Connected { hub, inbox } => (hub, inbox),
            ClientState::Unavailable { .. } => return Err(ErrorCode::StaleHandle),
        };
        let owner = self.target_installation(plugin)?;
        let ticket = {
            let mut state = inbox.lock();
            if state.closed {
                return Err(ErrorCode::Cancelled);
            }
            let context_gen = state.generation.context;
            state.requests.issue(&owner, context_gen, target)?
        };
        let id = ticket.id;
        let result = self.send_request(
            plugin,
            event(id),
            Some(ticket),
            crate::hub::EventOrigin::Ordinary {
                user_initiated: false,
            },
            true,
            None,
        );
        self.finish_send(inbox, &owner, id, result)?;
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
        let (hub, inbox) = match &self.state {
            ClientState::Connected { hub, inbox } => (hub, inbox),
            ClientState::Unavailable { .. } => return Err(ErrorCode::StaleHandle),
        };
        let owner = self.target_installation(plugin)?;
        let ids = inbox.lock().requests.close_view(&owner, view)?;
        Self::cancel_notices(hub, inbox, plugin, ids);
        Ok(())
    }

    pub(crate) fn cancel_request(&self, plugin: &str, request: Id) -> Result<(), ErrorCode> {
        let (hub, inbox) = match &self.state {
            ClientState::Connected { hub, inbox } => (hub, inbox),
            ClientState::Unavailable { .. } => return Err(ErrorCode::StaleHandle),
        };
        let owner = self.target_installation(plugin)?;
        let cancelled = inbox.lock().requests.cancel_request(&owner, request)?;
        if cancelled {
            Self::cancel_notices(hub, inbox, plugin, vec![request]);
        }
        Ok(())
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
        let (_, inbox) = self.live()?;
        super::super::validation::identifier(plugin)?;
        self.queue(Command::Uninstall {
            window: inbox.id,
            plugin: plugin.into(),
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
        let (_, inbox) = self.live()?;
        if path.as_os_str().len() > 32_768 {
            return Err(ErrorCode::QuotaExceeded);
        }
        let id = Id(super::super::instance::next_id()?);
        self.queue(Command::Review {
            window: inbox.id,
            id,
            path,
        })?;
        Ok(id)
    }

    pub(crate) fn review_github(
        &self,
        bytes: Vec<u8>,
        github: crate::github::GithubSourceRecord,
    ) -> Result<Id, ErrorCode> {
        let (_, inbox) = self.live()?;
        if bytes.len() > crate::package::PACKAGE_LIMIT {
            return Err(ErrorCode::QuotaExceeded);
        }
        let id = Id(super::super::instance::next_id()?);
        self.queue(Command::ReviewGithub {
            window: inbox.id,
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
        let (_, inbox) = self.live()?;
        if bytes.len() > crate::package::PACKAGE_LIMIT {
            return Err(ErrorCode::QuotaExceeded);
        }
        self.queue(Command::ApplyGithubUpdate {
            window: inbox.id,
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
        let (_, inbox) = self.live()?;
        super::super::validation::identifier(plugin)?;
        self.queue(Command::SetGithubPolicy {
            window: inbox.id,
            plugin: plugin.into(),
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
        let (_, inbox) = self.live()?;
        self.queue(Command::Approve {
            window: inbox.id,
            id,
            grants,
            keep_identity,
        })
    }

    pub(crate) fn dismiss_review(&self, id: Id) -> Result<(), ErrorCode> {
        let (_, inbox) = self.live()?;
        self.queue(Command::DismissReview {
            window: inbox.id,
            id,
        })
    }

    /// Called by the host consent sheet, never by a plugin-defined widget.
    pub(crate) fn confirm_origin(
        &self,
        id: Id,
        allow: bool,
        insecure_auth: bool,
    ) -> Result<(), ErrorCode> {
        let (_, inbox) = self.live()?;
        self.queue(Command::ConfirmOrigin {
            window: inbox.id,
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

fn is_wake_event(event: &HostEvent<serde_json::Value>) -> bool {
    matches!(
        event,
        HostEvent::DockPanelOpened { .. }
            | HostEvent::DockPanelAction { .. }
            | HostEvent::Command { .. }
            | HostEvent::Action { .. }
            | HostEvent::ModalSubmit { .. }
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

    impl Client {
        pub(crate) fn poll(&self) -> Vec<Notice> {
            self.poll_bounded(usize::MAX, usize::MAX)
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
