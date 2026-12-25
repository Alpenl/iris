//! Installation lifecycle shared by all host windows. Loading and window setup
//! run on the host coordinator worker; send/poll/stop never wait on I/O or join.
mod access;
mod control;
pub use access::BackgroundResult;
pub(crate) use access::WindowAccess;
mod events;
pub(crate) use events::accepts_broadcast;
mod playback;
mod window;
pub(crate) use super::services::{Resources, Setup};
use super::{
    actor::{Actor, Spawn},
    engine::CompiledModule,
    installation::{Installed, Installer, UpdateCommitState},
    instance::next_id,
    json_error,
    ledger::{Reservation, Resource},
    network::{NetworkGrant, consent::OriginStore},
    package::{PackageAssetMap, ValidatedWorkbenchBundle},
    services::ControlServices,
    storage::Storage,
};
use iris_api::v2::{
    ErrorCode, Generation, HostEvent, Id, LogLevel, Manifest, Role, source::SourceDescriptor,
};
use iris_base::rt::CancelToken;
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};
pub(super) use window::WindowState;

#[derive(Default)]
struct StandbyGateState {
    evicted: bool,
    in_flight_admissions: usize,
}

/// Shared mutex gate serializing standby eviction against concurrent UI/IoPool
/// admissions (`WindowAccess::background_with` and `PlaybackPermit::prepare`).
#[derive(Default)]
pub(crate) struct StandbyGate {
    inner: Mutex<StandbyGateState>,
}

pub(super) struct StandbyAdmissionGuard {
    gate: Arc<StandbyGate>,
}

impl Drop for StandbyAdmissionGuard {
    fn drop(&mut self) {
        let mut state = self.gate.inner.lock().unwrap_or_else(|e| e.into_inner());
        state.in_flight_admissions = state.in_flight_admissions.saturating_sub(1);
    }
}

impl StandbyGate {
    pub(super) fn try_begin_admission(
        self: &Arc<Self>,
    ) -> Result<StandbyAdmissionGuard, ErrorCode> {
        let mut state = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if state.evicted {
            return Err(ErrorCode::Cancelled);
        }
        state.in_flight_admissions = state.in_flight_admissions.saturating_add(1);
        Ok(StandbyAdmissionGuard { gate: self.clone() })
    }

    pub(crate) fn try_evict(&self, is_still_idle: impl FnOnce() -> bool) -> bool {
        let mut state = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if state.evicted {
            return true;
        }
        if state.in_flight_admissions > 0 || !is_still_idle() {
            return false;
        }
        state.evicted = true;
        true
    }

    pub(super) fn mark_stopped(&self) {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).evicted = true;
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum LogDecision {
    /// Emit to structured telemetry (with optional count of prior suppressed repeats) and diagnostics.
    Emit { suppressed: u32 },
    /// Identical `(level, message)` repeated within `REPEAT_COOLDOWN`; omit from `events.jsonl`
    /// while still allowing per-plugin diagnostic ring buffer recording.
    SuppressedRepeat,
    /// Exceeded per-second burst quota; drop completely.
    RateLimited,
}

struct LogRateLimiter {
    window_start: std::time::Instant,
    count: u32,
    last_emitted: Option<(LogLevel, String, std::time::Instant)>,
    suppressed_repeats: u32,
}
impl LogRateLimiter {
    const MAX_PER_SEC: u32 = 20;
    const REPEAT_COOLDOWN: std::time::Duration = std::time::Duration::from_secs(60);

    fn new() -> Self {
        Self {
            window_start: std::time::Instant::now(),
            count: 0,
            last_emitted: None,
            suppressed_repeats: 0,
        }
    }

    fn decide(&mut self, level: LogLevel, redacted: &str, now: std::time::Instant) -> LogDecision {
        if now.duration_since(self.window_start) >= std::time::Duration::from_secs(1) {
            self.window_start = now;
            self.count = 0;
        }
        if self.count >= Self::MAX_PER_SEC {
            return LogDecision::RateLimited;
        }
        self.count += 1;
        if let Some((last_level, last_msg, last_at)) = self.last_emitted.as_mut()
            && *last_level == level
            && last_msg == redacted
        {
            if now.duration_since(*last_at) < Self::REPEAT_COOLDOWN {
                self.suppressed_repeats = self.suppressed_repeats.saturating_add(1);
                return LogDecision::SuppressedRepeat;
            }
            let suppressed = std::mem::take(&mut self.suppressed_repeats);
            *last_at = now;
            return LogDecision::Emit { suppressed };
        }
        self.suppressed_repeats = 0;
        self.last_emitted = Some((level, redacted.to_owned(), now));
        LogDecision::Emit { suppressed: 0 }
    }
}
pub(crate) struct Control {
    control_id: Id,
    installed: Installed,
    manifest: Arc<Manifest>,
    workbench: Option<Arc<ValidatedWorkbenchBundle>>,
    assets: PackageAssetMap,
    module: Option<Arc<CompiledModule>>,
    setup: Setup,
    network: NetworkGrant,
    origins: OriginStore,
    storage: Arc<Storage>,
    services: Arc<ControlServices>,
    actor: Option<Actor>,
    telemetry_counted: bool,
    windows: BTreeMap<Id, WindowState>,
    sources: Vec<SourceDescriptor>,
    dynamic_sources: bool,
    log_limiter: LogRateLimiter,
    stopped: bool,
    quarantined: Option<ErrorCode>,
    standby_gate: Arc<StandbyGate>,
    _lease: Reservation,
}
impl Control {
    /// Reads the current approved record again, verifies its exact package, then
    /// compiles and starts one control actor. Call only on a background worker.
    pub(crate) fn load(
        installer: &Installer,
        installed: Installed,
        setup: Setup,
        cancel: &CancelToken,
    ) -> Result<Self, ErrorCode> {
        let package = installer.load(&installed)?;
        if cancel.is_cancelled() {
            return Err(ErrorCode::Cancelled);
        }
        let compat = package
            .manifest
            .check_api_compatibility(iris_api::PLUGIN_API_VERSION);
        if let Some(msg) = crate::format_api_incompatibility(&compat, crate::github::error_locale())
        {
            setup.resources.diagnostics.record_error(
                &installed.plugin_id,
                super::diagnostics::DiagnosticSource::HostError,
                ErrorCode::Unsupported,
                &msg,
            );
            return Err(ErrorCode::Unsupported);
        }
        iris_core::logging::register_sensitive_keys(&package.manifest.sensitive_keys);
        let module = package
            .wasm()
            .map(|bytes| setup.resources.engine.compile(bytes, cancel))
            .transpose()?;
        let assets = package.assets();
        let workbench = package.workbench;
        let manifest = Arc::new(package.manifest);
        let lease = setup.resources.ledger.reserve(
            &installed.installation_id,
            &[(Resource::HostBytes, 2 << 20)],
        )?;
        let network = NetworkGrant::new(
            installed.installation_id.clone(),
            installed.grants.clone(),
            installed.network.clone(),
            &setup.resources.ledger,
        )?;
        let origins = OriginStore::new(
            setup.state_directory.clone(),
            installed.installation_id.clone(),
            setup.resources.ledger.clone(),
        )?;
        if installed.grants.iter().any(|c| {
            matches!(
                c,
                iris_api::v2::Capability::NetHttp
                    | iris_api::v2::Capability::NetWs
                    | iris_api::v2::Capability::NetTcp
            )
        }) {
            origins.restore(&network, cancel)?;
        }
        let staged =
            installed.commit_state == UpdateCommitState::PendingFirstUse && module.is_some();
        let storage = Arc::new(Storage::new_with_staging(
            setup.state_directory.clone(),
            installed.installation_id.clone(),
            installed.digest,
            setup.vault.clone(),
            setup.resources.ledger.clone(),
            staged,
        )?);
        let services = Arc::new(ControlServices::new(
            installed.installation_id.clone(),
            setup.resources.ledger.clone(),
            network.clone(),
            storage.clone(),
            installed.grants.clone(),
            crate::files::LocalFiles::new(
                &installed.grants,
                installed.local_files.clone(),
                iris_base::fs_util::home_dir(),
            ),
            setup.temporary_directory.join(&installed.installation_id),
            setup.resources.cleaner.queue(),
        )?);
        let actor = module
            .as_ref()
            .map(|module| {
                Actor::spawn_with_diagnostics(
                    Spawn {
                        engine: setup.resources.engine.clone(),
                        module: module.clone(),
                        role: Role::Control,
                        owner: installed.installation_id.clone(),
                        grants: installed.grants.clone(),
                        ledger: setup.resources.ledger.clone(),
                        io: setup.resources.io.clone(),
                        executor: services.clone(),
                        generation: Generation::default(),
                        wake: setup.wake.clone(),
                    },
                    installed.plugin_id.clone(),
                    setup.resources.diagnostics.clone(),
                    manifest.supports_content(),
                )
            })
            .transpose()?;
        if let Some(actor) = &actor {
            let event = HostEvent::<serde_json::Value>::Init {
                protocol: iris_api::PROTOCOL_VERSION,
                abi: iris_api::v2::ABI_VERSION,
                api_version: iris_api::PLUGIN_API_VERSION.into(),
                host_version: env!("CARGO_PKG_VERSION").into(),
                role: Role::Control,
                generation: Generation::default(),
                capabilities: installed.grants.clone(),
                snapshot: None,
            };
            actor.send_init(
                iris_core::bounded_json::encode(&event, iris_api::v2::MESSAGE_LIMIT)
                    .map_err(json_error)?,
            )?;
        }
        if cancel.is_cancelled() {
            return Err(ErrorCode::Cancelled);
        }
        let sources = if installed
            .grants
            .contains(&iris_api::v2::Capability::MediaSource)
        {
            manifest.sources.clone()
        } else {
            Vec::new()
        };
        let telemetry_counted = actor.is_some();
        if telemetry_counted {
            setup.resources.telemetry.inc_active_control_instances();
        }
        setup.resources.diagnostics.record_lifecycle(
            &installed.plugin_id,
            &format!("Plugin loaded v{}", manifest.version),
        );
        Ok(Self {
            control_id: Id(next_id()?),
            installed,
            manifest,
            workbench,
            assets,
            module,
            setup,
            network,
            origins,
            storage,
            services,
            actor,
            telemetry_counted,
            windows: BTreeMap::new(),
            sources,
            dynamic_sources: false,
            log_limiter: LogRateLimiter::new(),
            stopped: false,
            quarantined: None,
            standby_gate: Arc::new(StandbyGate::default()),
            _lease: lease,
        })
    }
    pub(crate) fn shared_manifest(&self) -> Arc<Manifest> {
        self.manifest.clone()
    }
    pub(crate) fn shared_workbench(&self) -> Option<Arc<ValidatedWorkbenchBundle>> {
        self.workbench.clone()
    }
    pub(crate) fn assets(&self) -> PackageAssetMap {
        self.assets.clone()
    }
    pub(crate) fn has_wasm(&self) -> bool {
        self.actor.is_some()
    }
    pub(crate) fn is_actor_initialized(&self) -> bool {
        self.actor.as_ref().is_none_or(Actor::initialized)
    }
    pub(crate) fn pending_actor_work(&self) -> usize {
        self.actor.as_ref().map_or(0, Actor::pending_work_count)
    }
    pub(crate) fn active_streams_count(&self) -> usize {
        let owner = Some(self.installed.installation_id.as_str());
        let ledger = &self.setup.resources.ledger;
        (ledger.used(owner, Resource::PlaybackSession)
            + ledger.used(owner, Resource::EnhancementTrack)
            + ledger.used(owner, Resource::StreamStore)
            + ledger.used(owner, Resource::WebSocket)
            + ledger.used(owner, Resource::Tcp)
            + ledger.used(owner, Resource::Http)) as usize
    }
    pub(crate) fn active_tasks_count(&self) -> usize {
        let owner = Some(self.installed.installation_id.as_str());
        self.setup.resources.ledger.used(owner, Resource::Task) as usize
    }
    pub(crate) fn active_auth_count(&self) -> usize {
        let owner = Some(self.installed.installation_id.as_str());
        self.setup.resources.ledger.used(owner, Resource::Auth) as usize
    }
    pub(crate) fn standby_gate(&self) -> &Arc<StandbyGate> {
        &self.standby_gate
    }
    pub(crate) fn verify_staged_storage(&self) -> Result<(), ErrorCode> {
        self.storage.verify_staged()
    }
    pub(crate) fn commit_staged_storage(&self) -> Result<(), ErrorCode> {
        self.storage.commit_staged()
    }
    pub(crate) fn mark_confirmed(&mut self, updated: Installed) {
        self.installed = updated;
    }
    pub(crate) fn installed(&self) -> &Installed {
        &self.installed
    }
    pub(crate) fn sources(&self) -> &[SourceDescriptor] {
        &self.sources
    }
    pub(crate) fn has_dynamic_sources(&self) -> bool {
        self.dynamic_sources
    }
    pub(crate) fn uploads(&self) -> crate::selection::Uploads {
        self.services.uploads.clone()
    }

    pub(crate) fn network(&self) -> &NetworkGrant {
        &self.network
    }
    pub(crate) fn origins(&self) -> &OriginStore {
        &self.origins
    }
    pub(crate) fn new_window_id() -> Result<Id, ErrorCode> {
        next_id().map(Id)
    }
    fn live(&self) -> Result<(), ErrorCode> {
        if self.stopped {
            Err(self.quarantined.unwrap_or(ErrorCode::Cancelled))
        } else {
            Ok(())
        }
    }
}
impl Drop for Control {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests;
