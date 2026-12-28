//! Bounded multi-window coordinator (up to [`crate::MAX_PLUGIN_WINDOWS`]) and single-lock [`Inbox`].
//! UI entry points only perform bounded validation/enqueue; compilation, disk and playback setup use workers.
mod client;
mod dev_ops;
mod dispatch;
mod github_ops;
mod jobs;
mod origin;
mod plugin_state;
mod review_slots;
mod worker;
use super::{
    actor::Update,
    diagnostics::{DiagnosticsStore, PluginDiagnosticsSnapshot},
    github::GithubSourceRecord,
    installation::{ArchivedIdentity, Installed, Installer},
    instance::Blob,
    ledger::{Reservation, Resource},
    package::{AssetStore, ValidatedWorkbenchBundle},
    requests::{AcceptedPage, RequestTicket, SourceRequests},
    runtime::{Control, Setup},
    stream::prepare::Playback,
    subtitle_transfer::SubtitleTransferRegistry,
};
pub(crate) use client::Client;
use futures::channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};
use iris_api::v2::{
    Capability, ErrorCode, Generation, HostEvent, Id, Manifest, SourceEntrySummary,
    enhance::{Chapter, HeatRange, SkipRange},
    source::{PlaybackSnapshot, PlaylistEntry, SourceDescriptor},
};
use iris_base::rt::CancelToken;
pub use origin::OriginSummary;
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    path::PathBuf,
    sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, Weak},
    time::Duration,
};

/// Host-controlled standby eviction timeout (never configurable by plugin authors).
pub const STANDBY_TTL: Duration = Duration::from_secs(30);

pub(crate) struct Config {
    pub installer: Installer,
    pub bootstrap: Option<super::official::Bootstrap>,
    pub runtime: Setup,
    pub disabled: BTreeSet<String>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PluginStatus {
    Dormant,
    Loading,
    Ready,
    Disabled,
    Stopping,
    FaultSuspended,
    Failed(ErrorCode),
}

/// Active runtime dependency reasons keeping a Wasm plugin instance alive.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RuntimeReason {
    ActiveUi(usize),
    Streaming(usize),
    InFlightRequests(usize),
    BackgroundTasks(usize),
}

/// Breakdown of live host-tracked dependencies for a running Wasm plugin.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RuntimeDependency {
    pub active_ui_windows: usize,
    pub active_streams: usize,
    pub in_flight_requests: usize,
    pub background_tasks: usize,
}

impl RuntimeDependency {
    pub const fn is_idle(self) -> bool {
        self.active_ui_windows == 0
            && self.active_streams == 0
            && self.in_flight_requests == 0
            && self.background_tasks == 0
    }

    pub fn reasons(self) -> Vec<RuntimeReason> {
        let mut out = Vec::new();
        if self.active_ui_windows > 0 {
            out.push(RuntimeReason::ActiveUi(self.active_ui_windows));
        }
        if self.active_streams > 0 {
            out.push(RuntimeReason::Streaming(self.active_streams));
        }
        if self.in_flight_requests > 0 {
            out.push(RuntimeReason::InFlightRequests(self.in_flight_requests));
        }
        if self.background_tasks > 0 {
            out.push(RuntimeReason::BackgroundTasks(self.background_tasks));
        }
        out
    }
}

/// Structured lifecycle state surfaced on [`PluginInfo`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RuntimeState {
    DeclarativeApplied,
    Dormant,
    Loading,
    Running {
        reasons: Vec<RuntimeReason>,
    },
    Standby {
        since_ms: u64,
    },
    FaultSuspended {
        consecutive_init_failures: u32,
        last_error: Option<i32>,
    },
    SecurityBlocked {
        code: ErrorCode,
    },
    Disabled,
}

/// Revocation is observable even after a batch left the coordinator/UI queue.
pub struct Binding {
    pub(crate) uploads: crate::selection::Uploads,
    pub installed: Installed,
    pub manifest: Arc<Manifest>,
    pub workbench: Option<Arc<ValidatedWorkbenchBundle>>,
    pub(crate) activation: Activation,
    _lease: Reservation,
}
impl Binding {
    /// A queue command has no source page. Charge its retained summaries to
    /// the same installation that owns this binding, never a caller-supplied ID.
    pub fn playlist_budget(&self) -> Result<crate::requests::PlaylistBudget, ErrorCode> {
        if !self.is_live() {
            return Err(ErrorCode::StaleHandle);
        }
        crate::requests::PlaylistBudget::from_owner(&self._lease)
    }

    pub fn is_live(&self) -> bool {
        !self.activation.0.is_cancelled()
    }

    /// A restart can preserve the installation and package digest while
    /// invalidating every in-flight request of the previous control instance.
    /// Links are weak and expired children are pruned on each new link.
    pub(crate) fn link_request(&self, cancel: &CancelToken) -> Result<(), ErrorCode> {
        self.activation
            .0
            .link(cancel)
            .map_err(|_| ErrorCode::StaleHandle)
    }
}
/// A read-only handle to one controller lifetime, including its first wake.
/// The package ID and digest can both survive a disable / enable cycle.
#[derive(Clone, Debug, Default)]
pub struct Activation(CancelToken);

impl Activation {
    pub fn matches(&self, other: &Self) -> bool {
        self.0.same_token(&other.0) && !self.0.is_cancelled()
    }

    fn retire(&mut self) {
        std::mem::take(&mut self.0).cancel();
    }
}

#[derive(Clone)]
pub struct PluginInfo {
    pub id: String,
    pub activation: Activation,
    pub enabled: bool,
    pub status: PluginStatus,
    pub runtime_state: RuntimeState,
    pub runtime_auto_paused: bool,
    pub installed: Option<Installed>,
    pub manifest: Option<Arc<Manifest>>,
    pub workbench: Option<Arc<ValidatedWorkbenchBundle>>,
    pub binding: Option<Arc<Binding>>,
    pub sources: Option<Arc<SourceSnapshot>>,
    pub source_summaries: BTreeMap<String, Vec<SourceEntrySummary>>,
}
impl PluginInfo {
    pub(crate) fn same_activation(&self, current: &Self) -> bool {
        self.enabled
            && current.enabled
            && self.activation.matches(&current.activation)
            && self.effective_installed().is_some_and(|seen| {
                current
                    .effective_installed()
                    .is_some_and(|live| live.same_security_binding(seen))
            })
    }

    /// Static discovery can expose a source before its control actor is loaded.
    pub fn api_compatibility(&self) -> iris_api::ApiCompatibility {
        self.binding
            .as_ref()
            .map(|b| b.manifest.as_ref())
            .or(self.manifest.as_deref())
            .map_or(iris_api::ApiCompatibility::Compatible, |m| {
                m.check_api_compatibility(iris_api::PLUGIN_API_VERSION)
            })
    }

    /// Only explicit window-level opt-in may wake an approved automation on media open.
    pub fn allows_media_trigger(&self) -> bool {
        self.enabled
            && !self.runtime_auto_paused
            && matches!(
                self.status,
                PluginStatus::Dormant | PluginStatus::Loading | PluginStatus::Ready
            )
            && self.has_capability(Capability::ControlPlayback)
            && self.has_capability(Capability::ReadState)
            && self.manifest.as_ref().is_some_and(|m| {
                m.entry.is_some() && m.auto_rules.iter().any(|rule| rule.default_enabled)
            })
    }

    pub(crate) fn effective_installed(&self) -> Option<&Installed> {
        self.binding
            .as_ref()
            .filter(|b| b.is_live())
            .map(|b| &b.installed)
            .or(self.installed.as_ref())
    }

    /// Returns whether the installed or live binding for this plugin currently holds `capability`.
    pub fn has_capability(&self, capability: Capability) -> bool {
        self.effective_installed()
            .is_some_and(|installed| installed.grants.contains(&capability))
    }

    /// Returns whether this plugin has been granted [`Capability::UiTheme`].
    pub fn has_ui_theme_grant(&self) -> bool {
        self.has_capability(Capability::UiTheme)
    }
}
pub struct SourceSnapshot {
    pub sources: Vec<SourceDescriptor>,
    /// True once the live control instance has explicitly published dynamic sources via `SetSources`.
    pub dynamic: bool,
    _lease: Reservation,
}
pub(crate) struct Catalog {
    pub revision: u64,
    pub plugins: Vec<PluginInfo>,
}
pub struct ReviewSummary {
    pub bundled_upgrade: bool,
    pub id: Id,
    pub manifest: Manifest,
    pub digest: [u8; 32],
    pub previous: Option<Installed>,
    pub archived: Option<ArchivedIdentity>,
    pub github: Option<GithubSourceRecord>,
    _lease: Reservation,
}
#[derive(Clone)]
pub struct Commands {
    pub(crate) binding: Arc<Binding>,
    pub(crate) update: Arc<Update>,
    // A newly attached window is synced only after consuming its full replay.
    replay: bool,
    /// Source results are consumed by the coordinator; only these indices may
    /// be applied by the UI. The Arc retains all decoded-message reservations.
    pub(crate) indices: Vec<usize>,
}
/// Optional playback resume position and timeline annotations bundled with [`Notice::Playback`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ResolvedTimelineMeta {
    pub start_position_secs: Option<f64>,
    pub chapters: Vec<Chapter>,
    pub heat: Vec<HeatRange>,
    pub skip: Vec<SkipRange>,
}

/// Structured plugin-reported source failure propagated from `HostCommand::SourceError`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceError {
    pub message: String,
    pub kind: iris_api::SourceErrorKind,
    pub focus_field: Option<String>,
}

pub enum Notice {
    Commands(Commands),
    Page {
        binding: Arc<Binding>,
        generation: Generation,
        request: Id,
        page: Arc<AcceptedPage>,
    },
    Playback {
        binding: Arc<Binding>,
        generation: Generation,
        ticket: Arc<RequestTicket>,
        playback: Playback,
        playlist: Vec<PlaylistEntry>,
        timeline: Option<Box<ResolvedTimelineMeta>>,
    },
    SourceError {
        plugin: String,
        request: Id,
        error: SourceError,
    },
    ModalError {
        plugin: String,
        submission: std::sync::Weak<()>,
        code: ErrorCode,
    },
    Error {
        plugin: Option<String>,
        request: Option<Id>,
        code: ErrorCode,
        message: Option<String>,
    },
    Review(Arc<ReviewSummary>),
    Origin(Arc<OriginSummary>),
    OriginClosed(Id),
    Installed(Installed),
    Uninstalled(String),
    UninstallFailed {
        plugin: String,
        keep_data: bool,
        code: ErrorCode,
    },
    GithubUpdated {
        installed: Installed,
        version: String,
        manual: bool,
    },
    GithubEscalated {
        plugin_id: String,
        version: String,
        new_permissions: Vec<Capability>,
        network_changed: bool,
        prior_manifest_unavailable: bool,
    },
    GithubPolicyUpdated(Installed),
    Browser {
        binding: Arc<Binding>,
        generation: Generation,
        transaction: Id,
        url: String,
    },
}

/// Normal notices (UI commands, browse pages, playback, browser opens) cap at 24
/// slots so the remaining 8 slots (24..32) stay reserved for lifecycle/status
/// notices (`Installed`, `Uninstalled`, `Review`, `Origin*`, `Github*`, `Error`).
const INBOX_NORMAL_LIMIT: usize = 24;
const INBOX_TOTAL_LIMIT: usize = 32;
const GLOBAL_REPLAY_LIMIT: usize = 8;

impl Notice {
    fn source_reply(&self, requests: &SourceRequests) -> Option<(&Binding, Id)> {
        match self {
            Self::Page {
                binding,
                request,
                page,
                ..
            } if requests
                .target(&binding.installed.installation_id, page.view)
                .is_ok() =>
            {
                Some((binding, *request))
            }
            Self::Playback {
                binding, ticket, ..
            } if !ticket.cancel.is_cancelled() => Some((binding, ticket.id)),
            _ => None,
        }
    }

    /// A window may poll after revocation but before the coordinator cleans
    /// up this installation. Whichever sees the unread reply first must finish
    /// it under the inbox lock. Closed views and cancelled requests stay silent.
    fn check_source_reply(
        &mut self,
        requests: &mut SourceRequests,
        failure: impl FnOnce(&Binding) -> Option<ErrorCode>,
    ) -> bool {
        let Some((binding, request)) = self.source_reply(requests) else {
            return false;
        };
        if let Some(code) = failure(binding) {
            // Accepted pages normally no longer hold a ticket. A playback
            // worker can still hold one after the window drains this notice.
            let _ = requests.cancel_request(&binding.installed.installation_id, request);
            *self = Self::Error {
                plugin: Some(binding.installed.plugin_id.clone()),
                request: Some(request),
                code,
                message: None,
            };
        }
        true
    }

    pub(super) fn is_lifecycle(&self) -> bool {
        match self {
            Self::Review(_)
            | Self::Origin(_)
            | Self::OriginClosed(_)
            | Self::Installed(_)
            | Self::Uninstalled(_)
            | Self::UninstallFailed { .. }
            | Self::GithubUpdated { .. }
            | Self::GithubEscalated { .. }
            | Self::GithubPolicyUpdated(_)
            | Self::SourceError { .. }
            | Self::ModalError { .. }
            | Self::Error { .. } => true,
            Self::Commands(_)
            | Self::Page { .. }
            | Self::Playback { .. }
            | Self::Browser { .. } => false,
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
struct MediaTrigger {
    installation: String,
    digest: [u8; 32],
    kind: iris_api::MediaKind,
}

impl MediaTrigger {
    fn matches(&self, installed: &Installed) -> bool {
        self.installation == installed.installation_id
            && self.digest == installed.digest
            && installed.grants.contains(&Capability::ControlPlayback)
            && installed.grants.contains(&Capability::ReadState)
    }
}

pub(super) struct SubtitleWindowState {
    pub session_id: Id,
    pub media_id: Id,
    pub track_id: Option<i64>,
    pub track_revisions: BTreeMap<i64, u64>,
    pub alive_workbenches: BTreeSet<Id>,
}

pub(super) struct InboxState {
    media_triggers: BTreeMap<String, MediaTrigger>,
    pub generation: Generation,
    pub subtitle: SubtitleWindowState,
    pub ready: BTreeSet<String>,
    pub retained_session_owners: BTreeSet<String>,
    pub access: BTreeMap<String, super::runtime::WindowAccess>,
    pub requests: SourceRequests,
    pub cancelled: BTreeMap<String, BTreeSet<Id>>,
    pub faults: BTreeMap<String, ErrorCode>,
    pub notices: VecDeque<Notice>,
    // The coordinator releases the inbox lock while attaching to the actor.
    // Concurrent replies must leave room for the entire global replay.
    reserved_replay: usize,
    pub lifecycle_overflow: bool,
    pub closed: bool,
    pub wake_pending: bool,
}

impl InboxState {
    fn occupied(&self) -> usize {
        self.notices.len() + self.reserved_replay
    }

    pub(super) fn pending_notices_for(&self, installation_id: &str) -> usize {
        self.notices
            .iter()
            .filter(|notice| match notice {
                Notice::Commands(c) => c.binding.installed.installation_id == installation_id,
                Notice::Page { binding, .. }
                | Notice::Playback { binding, .. }
                | Notice::Browser { binding, .. } => {
                    binding.installed.installation_id == installation_id
                }
                Notice::Origin(o) => o.binding.installed.installation_id == installation_id,
                _ => false,
            })
            .count()
    }
}

struct Inbox {
    id: Id,
    // Runtime-generated events and UI requests share the same window revision.
    queue_revision: Arc<std::sync::atomic::AtomicU64>,
    state: Mutex<InboxState>,
    wake: UnboundedSender<()>,
    _lease: Reservation,
}

impl Inbox {
    fn lock(&self) -> MutexGuard<'_, InboxState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn is_closed(&self) -> bool {
        self.lock().closed
    }

    fn notify(&self) {
        let should_wake = {
            let mut state = self.lock();
            if state.closed || state.wake_pending {
                false
            } else {
                state.wake_pending = true;
                true
            }
        };
        if should_wake {
            let _ = self.wake.unbounded_send(());
        }
    }

    fn push(&self, notice: Notice) -> Result<(), ErrorCode> {
        self.push_locked(self.lock(), notice)
    }

    fn finish_playback(
        &self,
        binding: &Binding,
        generation: Generation,
        ticket: &RequestTicket,
        result: Result<Notice, ErrorCode>,
    ) -> Result<(), ErrorCode> {
        // Cancellation and plugin cleanup must see either the running job or
        // its queued reply. An error notice does not retain the ticket.
        let state = self.lock();
        if state.closed || generation != state.generation || ticket.cancel.is_cancelled() {
            return Ok(());
        }
        let (code, overflow) = match result {
            _ if !binding.is_live() => (ErrorCode::Cancelled, false),
            Ok(notice) if state.occupied() < INBOX_NORMAL_LIMIT => {
                return self.push_locked(state, notice);
            }
            // The prepared relay cannot fit. Use a reserved lifecycle slot for
            // the request error and still signal the plugin's backpressure fault.
            Ok(_) => (ErrorCode::Backpressure, true),
            Err(code) => (code, false),
        };
        ticket.cancel.cancel();
        self.push_locked(
            state,
            Notice::Error {
                plugin: Some(binding.installed.plugin_id.clone()),
                request: Some(ticket.id),
                code,
                message: None,
            },
        )?;
        if overflow { Err(code) } else { Ok(()) }
    }

    fn push_locked(
        &self,
        mut state: MutexGuard<'_, InboxState>,
        notice: Notice,
    ) -> Result<(), ErrorCode> {
        if state.closed {
            return Err(ErrorCode::Cancelled);
        }
        let lifecycle = notice.is_lifecycle();
        let limit = if lifecycle {
            INBOX_TOTAL_LIMIT
        } else {
            INBOX_NORMAL_LIMIT
        };
        if state.occupied() >= limit {
            if lifecycle {
                state.lifecycle_overflow = true;
            }
            return Err(ErrorCode::Backpressure);
        }
        state.notices.push_back(notice);
        if !state.wake_pending {
            state.wake_pending = true;
            drop(state);
            let _ = self.wake.unbounded_send(());
        }
        Ok(())
    }

    fn generation(&self) -> Generation {
        self.lock().generation
    }
}

enum Command {
    Snapshot {
        window: Id,
        generation: Generation,
        snapshot: Box<PlaybackSnapshot>,
    },
    SyncChapters {
        window: Id,
        generation: Generation,
        duration: f64,
        chapters: Vec<Chapter>,
    },
    Open(Arc<Inbox>),
    Advance {
        window: Id,
        generation: Generation,
    },
    Send {
        queue_revision: u64,
        window: Id,
        plugin: String,
        event: Arc<HostEvent<serde_json::Value>>,
        generation: Generation,
        request: Option<Arc<RequestTicket>>,
        origin: crate::hub::EventOrigin,
        wake_if_dormant: bool,
        attachment: Option<(Id, Arc<Blob>)>,
    },
    Activate {
        window: Id,
        plugin: String,
        hold_ui: bool,
    },
    ReleaseUi {
        window: Id,
        plugin: String,
    },
    RetrySuspended {
        window: Id,
        plugin: String,
    },
    #[cfg(test)]
    SetStandbyTtl(Duration),
    Enabled {
        plugin: String,
        enabled: bool,
    },
    Uninstall {
        window: Id,
        plugin: String,
        installation_id: String,
        keep_data: bool,
    },
    Reload {
        disabled: Option<BTreeSet<String>>,
    },
    SyncDisabled {
        disabled: BTreeSet<String>,
    },
    Review {
        window: Id,
        id: Id,
        path: PathBuf,
    },
    ReviewGithub {
        window: Id,
        id: Id,
        bytes: Vec<u8>,
        github: Option<GithubSourceRecord>,
    },
    ApplyGithubUpdate {
        window: Id,
        bytes: Vec<u8>,
        github: GithubSourceRecord,
        manual: bool,
    },
    SetGithubPolicy {
        window: Id,
        plugin: String,
        auto_update: bool,
        unpin: bool,
    },
    Approve {
        window: Id,
        id: Id,
        grants: BTreeSet<Capability>,
        keep_identity: bool,
    },
    DismissReview {
        window: Id,
        id: Id,
    },
    ConfirmOrigin {
        window: Id,
        id: Id,
        allow: bool,
        insecure_auth: bool,
    },
    DevReview {
        window: Id,
        id: Id,
        path: PathBuf,
    },
    DevReload {
        window: Id,
        plugin: String,
        path: Option<PathBuf>,
    },
}

#[derive(Default)]
struct Gate {
    wake: bool,
    shutdown: bool,
    commands: VecDeque<Command>,
    completed: VecDeque<jobs::Completed>,
    windows: BTreeMap<Id, Weak<Inbox>>,
    diagnostics: DiagnosticsStore,
    dev_sources: BTreeMap<String, PathBuf>,
}

struct Shared {
    gate: Mutex<Gate>,
    changed: Condvar,
    catalog: Mutex<Arc<Catalog>>,
    ledger: super::ledger::Ledger,
    assets: AssetStore,
    subtitle_transfers: SubtitleTransferRegistry,
    _lease: Reservation,
}

impl Shared {
    fn signal(&self) {
        let mut gate = self.gate.lock().unwrap_or_else(|e| e.into_inner());
        gate.wake = true;
        self.changed.notify_one();
    }

    fn enqueue(&self, command: Command) -> Result<(), ErrorCode> {
        let mut gate = self.gate.lock().unwrap_or_else(|e| e.into_inner());
        if gate.shutdown {
            return Err(ErrorCode::Cancelled);
        }
        if gate.commands.len() >= 64 {
            return Err(ErrorCode::Backpressure);
        }
        gate.commands.push_back(command);
        gate.wake = true;
        self.changed.notify_one();
        Ok(())
    }
}

struct Connection(Arc<Shared>, std::path::PathBuf);
impl Drop for Connection {
    fn drop(&mut self) {
        let mut gate = self.0.gate.lock().unwrap_or_else(|e| e.into_inner());
        gate.shutdown = true;
        gate.wake = true;
        self.0.changed.notify_one();
    }
}

#[derive(Clone)]
pub(crate) struct Hub(Arc<Connection>);
impl Hub {
    pub(crate) fn new(mut config: Config) -> Result<Self, ErrorCode> {
        let ledger = config.runtime.resources.ledger.clone();
        let diagnostics = config.runtime.resources.diagnostics.clone();
        let assets = AssetStore::new(Some(config.installer.root().join("objects")));
        let lease = ledger.reserve("host-coordinator", &[(Resource::HostBytes, 32 << 20)])?;
        let shared = Arc::new(Shared {
            gate: Mutex::new(Gate {
                diagnostics,
                ..Gate::default()
            }),
            changed: Condvar::new(),
            catalog: Mutex::new(Arc::new(Catalog {
                revision: 0,
                plugins: Vec::new(),
            })),
            ledger,
            assets,
            subtitle_transfers: SubtitleTransferRegistry::default(),
            _lease: lease,
        });
        let weak = Arc::downgrade(&shared);
        config.runtime.wake = Arc::new(move || {
            if let Some(shared) = weak.upgrade() {
                shared.signal();
            }
        });
        let state_directory = config.runtime.state_directory.clone();
        let worker = worker::Worker::new(shared.clone(), config)?;
        iris_base::rt::spawn_thread(iris_base::rt::ThreadRole::PluginCoordinator, move || {
            worker.run()
        })
        .map_err(|_| ErrorCode::Internal)?;
        Ok(Self(Arc::new(Connection(shared, state_directory))))
    }

    pub(crate) fn open_window(&self) -> Result<(Client, UnboundedReceiver<()>), ErrorCode> {
        let generation = Generation::default();
        let shared = &self.0.0;
        let id = Control::new_window_id()?;
        let lease = shared
            .ledger
            .reserve("host-coordinator", &[(Resource::HostBytes, 4 << 20)])?;
        let (wake, rx) = unbounded();
        let inbox = Arc::new(Inbox {
            id,
            queue_revision: Default::default(),
            state: Mutex::new(InboxState {
                media_triggers: BTreeMap::new(),
                generation,
                subtitle: SubtitleWindowState {
                    session_id: id,
                    media_id: generation.media,
                    track_id: None,
                    track_revisions: BTreeMap::new(),
                    alive_workbenches: BTreeSet::new(),
                },
                ready: BTreeSet::new(),
                retained_session_owners: BTreeSet::new(),
                access: BTreeMap::new(),
                requests: SourceRequests::new(shared.ledger.clone()),
                cancelled: BTreeMap::new(),
                faults: BTreeMap::new(),
                notices: VecDeque::new(),
                reserved_replay: 0,
                lifecycle_overflow: false,
                closed: false,
                wake_pending: false,
            }),
            wake,
            _lease: lease,
        });
        let mut gate = shared.gate.lock().unwrap_or_else(|e| e.into_inner());
        gate.windows
            .retain(|_, w| w.upgrade().is_some_and(|w| !w.is_closed()));
        if gate.shutdown {
            return Err(ErrorCode::Cancelled);
        }
        if gate.windows.len() >= crate::MAX_PLUGIN_WINDOWS {
            return Err(ErrorCode::QuotaExceeded);
        }
        if gate.commands.len() >= 64 {
            return Err(ErrorCode::Backpressure);
        }
        gate.windows.insert(id, Arc::downgrade(&inbox));
        gate.commands.push_back(Command::Open(inbox.clone()));
        gate.wake = true;
        shared.changed.notify_one();
        Ok((Client::connected(self.clone(), inbox), rx))
    }

    pub(crate) fn sync_disabled(&self, disabled: BTreeSet<String>) -> Result<(), ErrorCode> {
        self.0.0.enqueue(Command::SyncDisabled { disabled })
    }

    pub(crate) fn catalog(&self) -> Arc<Catalog> {
        self.0
            .0
            .catalog
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub(crate) fn load_package_asset(
        &self,
        installation_id: &str,
        content_digest: [u8; 32],
        normalized_path: &str,
    ) -> Option<Arc<[u8]>> {
        let is_active = || {
            self.catalog().plugins.iter().any(|p| {
                p.status != PluginStatus::Stopping
                    && p.manifest.is_some()
                    && p.installed.as_ref().is_some_and(|r| {
                        r.installation_id == installation_id && r.digest == content_digest
                    })
            })
        };
        self.0.0.assets.load(
            installation_id,
            content_digest,
            normalized_path,
            &self.0.0.ledger,
            is_active,
        )
    }

    pub(crate) fn subtitle_transfers(&self) -> SubtitleTransferRegistry {
        self.0.0.subtitle_transfers.clone()
    }

    #[cfg(test)]
    pub(crate) fn set_standby_ttl(&self, ttl: Duration) -> Result<(), ErrorCode> {
        self.0.0.enqueue(Command::SetStandbyTtl(ttl))
    }
}

impl Client {
    pub(crate) fn plugin_diagnostics(&self, plugin_id: &str) -> PluginDiagnosticsSnapshot {
        let client::ClientState::Connected { hub, .. } = &self.state else {
            return PluginDiagnosticsSnapshot {
                plugin_id: plugin_id.to_owned(),
                ..Default::default()
            };
        };
        let installation_id = hub
            .catalog()
            .plugins
            .iter()
            .find(|p| p.id == plugin_id)
            .and_then(|p| {
                p.binding
                    .as_ref()
                    .map(|b| b.installed.installation_id.clone())
                    .or_else(|| p.installed.as_ref().map(|i| i.installation_id.clone()))
            });
        let diagnostics = hub
            .0
            .0
            .gate
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .diagnostics
            .clone();
        diagnostics.snapshot(plugin_id, installation_id.as_deref(), &hub.0.0.ledger)
    }

    pub(crate) fn clear_plugin_diagnostics(&self, plugin_id: &str) {
        if let client::ClientState::Connected { hub, .. } = &self.state {
            let diagnostics = hub
                .0
                .0
                .gate
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .diagnostics
                .clone();
            diagnostics.clear(plugin_id);
        }
    }
}

#[cfg(test)]
mod tests;

/// Host-only origin survives a wake and a deferred window attachment.
pub(crate) enum EventOrigin {
    Interaction {
        binding: std::sync::Weak<Binding>,
        submission: Option<std::sync::Weak<()>>,
        user_initiated: bool,
    },
    Installed {
        installation: String,
        digest: [u8; 32],
        activation: Activation,
        user_initiated: bool,
    },
    Component(crate::actor::component::Turn),
    Ordinary {
        user_initiated: bool,
    },
    Bound {
        preset: Option<crate::actor::component::PresetDispatch>,
        installation: String,
        digest: [u8; 32],
        request_scope: crate::scope::EventRequest,
    },
}

impl EventOrigin {
    fn accepts_installation(&self, current: Option<&Installed>) -> bool {
        match self {
            Self::Installed {
                installation,
                digest,
                ..
            } => current.is_some_and(|live| {
                live.installation_id == *installation && live.digest == *digest
            }),
            _ => true,
        }
    }

    fn accepts_binding(&self, current: Option<&Arc<Binding>>) -> bool {
        match self {
            Self::Interaction { binding, .. } => {
                current.is_some_and(|live| live.is_live() && binding.ptr_eq(&Arc::downgrade(live)))
            }
            Self::Installed { activation, .. } => {
                !activation.0.is_cancelled()
                    && current.is_none_or(|binding| activation.matches(&binding.activation))
            }
            _ => true,
        }
    }

    fn modal_submission(&self) -> Option<std::sync::Weak<()>> {
        match self {
            Self::Interaction { submission, .. } => submission.clone(),
            Self::Bound { request_scope, .. } => request_scope.modal_submission().cloned(),
            _ => None,
        }
    }
}
