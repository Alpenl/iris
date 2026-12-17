//! Explicit application-owned [`PluginHost`] context. Package discovery and
//! Wasm compilation run on background coordinator workers; an unavailable
//! plugin runtime never prevents native playback.
//!
//! In Safe Mode ([`PluginHost::open_safe_mode`]), ZERO `RuntimeEngine`, ZERO
//! `Hub`, ZERO `IoPool`, ZERO `PluginCoordinator` thread, and ZERO Wasm
//! instances are ever created.
use super::{
    diagnostics::{PluginLifecycleSnapshot, PluginLifecycleTelemetry},
    hub::{Client, Config, Hub},
    installation::{
        Installer, SafeModeInventory, read_safe_mode_inventory_in, safe_mode_uninstall_in,
    },
    ledger::{Ledger, Resource},
    runtime::{Resources, Setup},
    selection::HostAnnotationJob,
    ui::WindowSession,
};
use futures::channel::mpsc::UnboundedReceiver;
use iris_api::v2::{ErrorCode, Generation};
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

enum HostMode {
    Normal {
        resources: Result<Resources, ErrorCode>,
        hub: Mutex<Option<Hub>>,
        data_dir: Option<PathBuf>,
        plugins_dir: Option<PathBuf>,
        shutdown: AtomicBool,
    },
    SafeMode {
        data_dir: Option<PathBuf>,
        plugins_dir: Option<PathBuf>,
        use_system_vault: bool,
        ledger: Ledger,
    },
}

/// Explicit host runtime context owned by the application or an isolated test.
/// Dropping or calling [`PluginHost::shutdown`] tears down the coordinator and
/// drains temporary artifact cleanup without process-wide mutable statics.
pub struct PluginHost {
    mode: HostMode,
    telemetry: Arc<PluginLifecycleTelemetry>,
}

impl PluginHost {
    /// Initializes a host context backed by the application data directory and OS vault.
    pub fn open_default(disabled: &[String]) -> Self {
        let telemetry = Arc::new(PluginLifecycleTelemetry::default());
        let disabled_set: BTreeSet<String> = disabled.iter().cloned().collect();
        let data_dir = iris_core::fs_util::data_dir();
        let pkg_dir = plugins_dir();
        match Resources::with_telemetry(telemetry.clone()) {
            Ok(resources) => {
                let hub = make_hub(&resources, disabled_set).ok();
                Self {
                    mode: HostMode::Normal {
                        resources: Ok(resources),
                        hub: Mutex::new(hub),
                        data_dir,
                        plugins_dir: pkg_dir,
                        shutdown: AtomicBool::new(false),
                    },
                    telemetry,
                }
            }
            Err(error) => Self {
                mode: HostMode::Normal {
                    resources: Err(error),
                    hub: Mutex::new(None),
                    data_dir,
                    plugins_dir: pkg_dir,
                    shutdown: AtomicBool::new(false),
                },
                telemetry,
            },
        }
    }

    /// Initializes an isolated host context rooted at `data_dir` and `vault`
    /// (`include_bundled` controls whether embedded official plugins are unpacked).
    pub fn open_in(
        data_dir: &Path,
        vault: iris_core::vault::CredentialVault,
        disabled: &[String],
        include_bundled: bool,
    ) -> Result<Self, ErrorCode> {
        let telemetry = Arc::new(PluginLifecycleTelemetry::default());
        let resources = Resources::with_telemetry(telemetry.clone())?;
        let disabled_set: BTreeSet<String> = disabled.iter().cloned().collect();
        let pkg_dir = data_dir.join("plugins-v2");
        let hub = make_hub_in(
            &resources,
            data_dir.to_path_buf(),
            pkg_dir.clone(),
            vault,
            disabled_set,
            include_bundled,
        )?;
        Ok(Self {
            mode: HostMode::Normal {
                resources: Ok(resources),
                hub: Mutex::new(Some(hub)),
                data_dir: Some(data_dir.to_path_buf()),
                plugins_dir: Some(pkg_dir),
                shutdown: AtomicBool::new(false),
            },
            telemetry,
        })
    }

    /// Initializes a Safe Mode host context with ZERO execution runtime:
    /// creates ZERO `RuntimeEngine`, ZERO `Hub`, ZERO `IoPool`, ZERO
    /// `PluginCoordinator` thread, and ZERO Wasm instances.
    pub fn open_safe_mode(data_dir: Option<PathBuf>) -> Self {
        let telemetry = Arc::new(PluginLifecycleTelemetry::default());
        telemetry.set_safe_mode_active(true);
        let use_system_vault = data_dir.is_none();
        let pkg_dir = data_dir
            .as_ref()
            .map(|dir| dir.join("plugins-v2"))
            .or_else(plugins_dir);
        let effective_data_dir = data_dir.or_else(iris_core::fs_util::data_dir);
        Self {
            mode: HostMode::SafeMode {
                data_dir: effective_data_dir,
                plugins_dir: pkg_dir,
                use_system_vault,
                ledger: Ledger::default(),
            },
            telemetry,
        }
    }

    /// Returns `true` when this host was started in Safe Mode (zero plugin runtime).
    pub fn is_safe_mode(&self) -> bool {
        matches!(self.mode, HostMode::SafeMode { .. })
    }

    /// Returns an immutable snapshot of atomic plugin lifecycle counters.
    pub fn telemetry(&self) -> PluginLifecycleSnapshot {
        self.telemetry.snapshot()
    }

    /// Wraps caller-provided `Resources` and `Hub` for deterministic isolated tests.
    #[cfg(feature = "test-support")]
    pub(crate) fn from_parts(resources: Resources, hub: Hub) -> Self {
        let telemetry = resources.telemetry.clone();
        Self {
            mode: HostMode::Normal {
                resources: Ok(resources),
                hub: Mutex::new(Some(hub)),
                data_dir: None,
                plugins_dir: None,
                shutdown: AtomicBool::new(false),
            },
            telemetry,
        }
    }

    #[cfg(test)]
    pub(crate) fn set_standby_ttl(&self, ttl: std::time::Duration) -> Result<(), ErrorCode> {
        let HostMode::Normal { hub, .. } = &self.mode else {
            return Err(ErrorCode::Denied);
        };
        let slot = hub.lock().unwrap_or_else(|e| e.into_inner());
        let hub = slot.as_ref().ok_or(ErrorCode::Cancelled)?;
        hub.set_standby_ttl(ttl)
    }

    #[cfg(test)]
    pub(crate) fn safe_mode_uses_system_vault(&self) -> bool {
        matches!(
            self.mode,
            HostMode::SafeMode {
                use_system_vault: true,
                ..
            }
        )
    }

    #[cfg(test)]
    pub(crate) fn resources(&self) -> Result<Resources, ErrorCode> {
        match &self.mode {
            HostMode::Normal { resources, .. } => resources.clone(),
            HostMode::SafeMode { .. } => Err(ErrorCode::Cancelled),
        }
    }

    /// Returns currently reserved `HostBytes` across this host instance.
    pub fn host_bytes_used(&self) -> u64 {
        match &self.mode {
            HostMode::Normal { resources, .. } => resources
                .as_ref()
                .map_or(0, |r| r.ledger.used(None, Resource::HostBytes)),
            HostMode::SafeMode { ledger, .. } => ledger.used(None, Resource::HostBytes),
        }
    }

    /// Returns currently active `ControlStore` reservations across this host instance.
    pub fn control_stores_used(&self) -> u64 {
        match &self.mode {
            HostMode::Normal { resources, .. } => resources
                .as_ref()
                .map_or(0, |r| r.ledger.used(None, Resource::ControlStore)),
            HostMode::SafeMode { .. } => 0,
        }
    }

    /// Returns currently reserved `WasmBytes` across this host instance.
    pub fn wasm_bytes_used(&self) -> u64 {
        match &self.mode {
            HostMode::Normal { resources, .. } => resources
                .as_ref()
                .map_or(0, |r| r.ledger.used(None, Resource::WasmBytes)),
            HostMode::SafeMode { .. } => 0,
        }
    }

    /// Returns `true` when all dynamic memory, task, temp-file, stream, relay, and track reservations are zero.
    pub fn is_ledger_empty(&self) -> bool {
        let ledger = match &self.mode {
            HostMode::Normal {
                resources: Ok(resources),
                ..
            } => &resources.ledger,
            HostMode::Normal {
                resources: Err(_), ..
            } => return true,
            HostMode::SafeMode { ledger, .. } => ledger,
        };
        [
            Resource::HostBytes,
            Resource::Task,
            Resource::TempBytes,
            Resource::PlaybackSession,
            Resource::RelayWorker,
            Resource::EnhancementTrack,
            Resource::Handle,
        ]
        .into_iter()
        .all(|res| ledger.used(None, res) == 0)
    }

    /// Loads an immutable package asset strictly addressed by
    /// `(installation_id, content_digest, normalized_path)`.
    /// Old or foreign addresses NEVER fall back to another package or digest.
    pub fn load_package_asset(
        &self,
        installation_id: &str,
        content_digest: [u8; 32],
        normalized_path: &str,
    ) -> Option<Arc<[u8]>> {
        let HostMode::Normal { hub, shutdown, .. } = &self.mode else {
            return None;
        };
        if shutdown.load(Ordering::Acquire) {
            return None;
        }
        let hub = {
            let slot = hub.lock().unwrap_or_else(|e| e.into_inner());
            slot.clone()?
        };
        hub.load_package_asset(installation_id, content_digest, normalized_path)
    }

    /// Inspects installed plugins and fault records read-only without spawning
    /// any `RuntimeEngine`, `Hub`, `IoPool`, or Wasm instance.
    /// Fail-Closed on directory corruption without overwriting on-disk files.
    pub fn read_safe_mode_inventory(&self) -> SafeModeInventory {
        let pkg_dir = match &self.mode {
            HostMode::Normal { plugins_dir, .. } | HostMode::SafeMode { plugins_dir, .. } => {
                plugins_dir.as_deref()
            }
        };
        match pkg_dir {
            Some(dir) => read_safe_mode_inventory_in(dir),
            None => SafeModeInventory {
                plugins: Vec::new(),
                corrupt_error: Some("plugin directory path is unavailable".to_owned()),
            },
        }
    }

    /// Safely uninstalls a user plugin record and its immutable archive object
    /// without spawning `Hub`, `RuntimeEngine`, or Wasm.
    pub fn safe_mode_uninstall(&self, plugin_id: &str, delete_data: bool) -> Result<(), ErrorCode> {
        let (data_dir, pkg_dir, use_system_vault) = match &self.mode {
            HostMode::SafeMode {
                data_dir,
                plugins_dir,
                use_system_vault,
                ..
            } => (
                data_dir.as_deref(),
                plugins_dir.as_deref(),
                *use_system_vault,
            ),
            HostMode::Normal {
                data_dir,
                plugins_dir,
                hub,
                ..
            } => {
                // Only allow direct safe-mode disk uninstall when Hub is not active.
                if hub.lock().unwrap_or_else(|e| e.into_inner()).is_some() {
                    return Err(ErrorCode::BadState);
                }
                (data_dir.as_deref(), plugins_dir.as_deref(), false)
            }
        };
        let pkg_dir = pkg_dir.ok_or(ErrorCode::IoError)?;
        let state_dir = data_dir
            .map(|d| d.join("plugin-v2-state"))
            .unwrap_or_else(|| pkg_dir.with_file_name("plugin-v2-state"));
        let vault =
            (delete_data && use_system_vault).then(iris_core::vault::CredentialVault::system);
        safe_mode_uninstall_in(pkg_dir, &state_dir, vault.as_ref(), plugin_id, delete_data)
    }

    pub fn open_window(
        &self,
        disabled: &[String],
        theme: &str,
    ) -> (WindowSession, UnboundedReceiver<()>) {
        let HostMode::Normal {
            resources,
            hub,
            shutdown,
            ..
        } = &self.mode
        else {
            // Safe Mode: permanently disconnected WindowSession; NEVER lazily spawns Hub!
            let (client, wake) = Client::unavailable_silent();
            return (WindowSession::new(client, None), wake);
        };
        if shutdown.load(Ordering::Acquire) {
            let (client, wake) = Client::unavailable(ErrorCode::Cancelled);
            return (WindowSession::new(client, None), wake);
        }
        let disabled_set: BTreeSet<String> = disabled.iter().cloned().collect();
        let opened = match resources {
            Ok(resources) => {
                let mut slot = hub.lock().unwrap_or_else(|e| e.into_inner());
                if shutdown.load(Ordering::Acquire) {
                    Err(ErrorCode::Cancelled)
                } else {
                    let mut attempt = slot.as_ref().map(|hub| {
                        let _ = hub.sync_disabled(disabled_set.clone());
                        hub.open_window(Generation::default(), None)
                    });
                    if matches!(attempt, Some(Err(ErrorCode::Cancelled))) {
                        *slot = None;
                        attempt = None;
                    }
                    match attempt {
                        Some(result) => result,
                        None if !shutdown.load(Ordering::Acquire) => {
                            match make_hub(resources, disabled_set) {
                                Ok(new_hub) => {
                                    let opened = new_hub.open_window(Generation::default(), None);
                                    *slot = Some(new_hub);
                                    opened
                                }
                                Err(error) => Err(error),
                            }
                        }
                        None => Err(ErrorCode::Cancelled),
                    }
                }
            }
            Err(error) => Err(*error),
        };
        let (client, wake) = opened.unwrap_or_else(Client::unavailable);
        (
            WindowSession::new(client, theme.strip_prefix("plugin:").map(str::to_owned)),
            wake,
        )
    }

    /// Reserves a bounded host annotation task against this host's `Ledger`.
    /// Works safely in Safe Mode without spawning `Resources` or `Hub`.
    pub fn begin_host_annotation(&self) -> Result<HostAnnotationJob, ErrorCode> {
        match &self.mode {
            HostMode::SafeMode { ledger, .. } => HostAnnotationJob::new(ledger.clone()),
            HostMode::Normal { resources, .. } => {
                let resources = resources.clone()?;
                HostAnnotationJob::new(resources.ledger)
            }
        }
    }

    /// Signals coordinator shutdown, drains pending artifact deletions within
    /// bounded timeouts, and permanently prevents late `Hub` recreation.
    pub fn shutdown(&self) {
        if let HostMode::Normal {
            resources,
            hub,
            shutdown,
            ..
        } = &self.mode
        {
            shutdown.store(true, Ordering::Release);
            let _ = hub.lock().unwrap_or_else(|e| e.into_inner()).take();
            if let Ok(resources) = resources {
                resources.shutdown();
            }
        }
    }
}

impl Drop for PluginHost {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn make_hub(resources: &Resources, disabled: BTreeSet<String>) -> Result<Hub, ErrorCode> {
    let root = iris_core::fs_util::data_dir().ok_or(ErrorCode::IoError)?;
    let packages = plugins_dir().ok_or(ErrorCode::IoError)?;
    make_hub_in(
        resources,
        root,
        packages,
        iris_core::vault::CredentialVault::system(),
        disabled,
        true,
    )
}

fn make_hub_in(
    resources: &Resources,
    root: PathBuf,
    packages: PathBuf,
    vault: iris_core::vault::CredentialVault,
    disabled: BTreeSet<String>,
    include_bundled: bool,
) -> Result<Hub, ErrorCode> {
    let (installer, bootstrap) = if include_bundled {
        let bootstrap = super::official::Bootstrap::embedded()?;
        let installer =
            Installer::with_bundled(packages, resources.ledger.clone(), bootstrap.pins());
        (installer, Some(bootstrap))
    } else {
        (Installer::new(packages, resources.ledger.clone()), None)
    };
    Hub::new(Config {
        installer,
        bootstrap,
        runtime: Setup {
            resources: resources.clone(),
            state_directory: root.join("plugin-v2-state"),
            temporary_directory: root.join("plugin-v2-temp"),
            vault,
            wake: Arc::new(|| {}),
        },
        disabled,
    })
}

pub fn plugins_dir() -> Option<PathBuf> {
    std::env::var_os("IRIS_PLUGINS_V2")
        .map(PathBuf::from)
        .or_else(|| iris_core::fs_util::data_dir().map(|root| root.join("plugins-v2")))
}
