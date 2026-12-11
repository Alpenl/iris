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
    installation::{Installed, Installer},
    instance::next_id,
    json_error,
    ledger::{Reservation, Resource},
    network::{NetworkGrant, consent::OriginStore},
    services::ControlServices,
    storage::Storage,
};
use iris_api::v2::{
    ErrorCode, Generation, HostEvent, Id, LogLevel, Manifest, Role, source::SourceDescriptor,
};
use iris_base::rt::CancelToken;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};
pub(super) use window::WindowState;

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
    module: Option<Arc<CompiledModule>>,
    setup: Setup,
    network: NetworkGrant,
    origins: OriginStore,
    services: Arc<ControlServices>,
    actor: Option<Actor>,
    windows: BTreeMap<Id, WindowState>,
    sources: Vec<SourceDescriptor>,
    log_limiter: LogRateLimiter,
    stopped: bool,
    quarantined: Option<ErrorCode>,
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
        let package = match installer.load(&installed) {
            Ok(package) => package,
            Err(ErrorCode::InvalidArgument) => {
                if let Some(prior) = installer.read_prior_manifest(&installed) {
                    let compat = prior.check_api_compatibility(iris_api::PLUGIN_API_VERSION);
                    if let Some(msg) =
                        crate::format_api_incompatibility(&compat, crate::github::error_locale())
                    {
                        setup.resources.diagnostics.record_error(
                            &installed.plugin_id,
                            super::diagnostics::DiagnosticSource::HostError,
                            ErrorCode::Unsupported,
                            &msg,
                        );
                        return Err(ErrorCode::Unsupported);
                    }
                }
                return Err(ErrorCode::InvalidArgument);
            }
            Err(err) => return Err(err),
        };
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
        let skipped_keys = package.skipped_keys;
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
        let storage = Arc::new(Storage::new(
            setup.state_directory.clone(),
            installed.installation_id.clone(),
            setup.vault.clone(),
            setup.resources.ledger.clone(),
        )?);
        let services = Arc::new(ControlServices::new(
            installed.installation_id.clone(),
            setup.resources.ledger.clone(),
            network.clone(),
            storage,
            installed.grants.clone(),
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
                features: BTreeSet::from([
                    "window_scope".into(),
                    "async_storage".into(),
                    "ui_shell_v1".into(),
                    "ui_widgets_v2".into(),
                    "ui_overlay_v2".into(),
                    "playback_v2".into(),
                    "queue_control".into(),
                    "workspace_events".into(),
                    "source_v2".into(),
                    "inline_subtitle_blob".into(),
                    "clipboard".into(),
                    "state_list".into(),
                    "subdomain_cookies".into(),
                    "settings_command".into(),
                    "preset_v1".into(),
                    "playback_modes_v1".into(),
                ]),
                snapshot: None,
            };
            actor.send(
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
        setup.resources.diagnostics.record_lifecycle(
            &installed.plugin_id,
            &format!("插件已加载 v{}", manifest.version),
        );
        if !skipped_keys.is_empty() {
            setup.resources.diagnostics.record_warning(
                &installed.plugin_id,
                &format!(
                    "清单中存在未识别的主题或预设扩展字段，已忽略: {}",
                    skipped_keys.join(", ")
                ),
            );
        }
        Ok(Self {
            control_id: Id(next_id()?),
            installed,
            manifest,
            module,
            setup,
            network,
            origins,
            services,
            actor,
            windows: BTreeMap::new(),
            sources,
            log_limiter: LogRateLimiter::new(),
            stopped: false,
            quarantined: None,
            _lease: lease,
        })
    }
    pub(crate) fn shared_manifest(&self) -> Arc<Manifest> {
        self.manifest.clone()
    }
    pub(crate) fn installed(&self) -> &Installed {
        &self.installed
    }
    pub(crate) fn sources(&self) -> &[SourceDescriptor] {
        &self.sources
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
