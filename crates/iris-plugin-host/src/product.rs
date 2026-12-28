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
        Installer, SafeModeInventory, read_safe_mode_inventory_in, remove_installation_data,
    },
    ledger::{Ledger, Resource},
    runtime::{Resources, Setup},
    selection::HostAnnotationJob,
    ui::WindowSession,
};
use futures::channel::mpsc::UnboundedReceiver;
use iris_api::v2::ErrorCode;
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
};

enum HubOrigin {
    DefaultSystem,
    Custom {
        data_dir: PathBuf,
        plugins_dir: PathBuf,
        vault: iris_core::vault::CredentialVault,
        include_bundled: bool,
    },
    #[cfg(feature = "test-support")]
    External,
}

impl HubOrigin {
    fn spawn(&self, resources: &Resources, disabled: BTreeSet<String>) -> Result<Hub, ErrorCode> {
        match self {
            Self::DefaultSystem => make_hub(resources, disabled),
            Self::Custom {
                data_dir,
                plugins_dir,
                vault,
                include_bundled,
            } => make_hub_in(
                resources,
                data_dir.clone(),
                plugins_dir.clone(),
                vault.clone(),
                disabled,
                *include_bundled,
            ),
            #[cfg(feature = "test-support")]
            Self::External => Err(ErrorCode::Cancelled),
        }
    }
}

enum HostMode {
    Normal {
        resources: Result<Resources, ErrorCode>,
        hub: Mutex<Option<Hub>>,
        origin: HubOrigin,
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
        let pkg_dir = plugins_dir();
        match Resources::with_telemetry(telemetry.clone()) {
            Ok(resources) => {
                let hub = make_hub(&resources, disabled_set).ok();
                Self {
                    mode: HostMode::Normal {
                        resources: Ok(resources),
                        hub: Mutex::new(hub),
                        origin: HubOrigin::DefaultSystem,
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
                    origin: HubOrigin::DefaultSystem,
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
            vault.clone(),
            disabled_set,
            include_bundled,
        )?;
        Ok(Self {
            mode: HostMode::Normal {
                resources: Ok(resources),
                hub: Mutex::new(Some(hub)),
                origin: HubOrigin::Custom {
                    data_dir: data_dir.to_path_buf(),
                    plugins_dir: pkg_dir.clone(),
                    vault,
                    include_bundled,
                },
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
                origin: HubOrigin::External,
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

    /// Checks every resource in a single snapshot, including control and stream stores.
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
        ledger.is_empty()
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
    pub fn safe_mode_uninstall(
        &self,
        plugin_id: &str,
        installation_id: &str,
        delete_data: bool,
    ) -> Result<(), ErrorCode> {
        let HostMode::SafeMode {
            data_dir,
            plugins_dir,
            use_system_vault,
            ledger,
        } = &self.mode
        else {
            return Err(ErrorCode::BadState);
        };
        let root = plugins_dir.as_ref().ok_or(ErrorCode::IoError)?;
        let data = data_dir.as_ref().ok_or(ErrorCode::IoError)?;
        let state_dir = data.join("plugin-v2-state");
        let installer = Installer::new(root.clone(), state_dir.clone(), ledger.clone());
        if installer.is_bundled(plugin_id) {
            return Err(ErrorCode::Denied);
        }
        for dir in [root.clone(), root.join("installed")] {
            if !std::fs::symlink_metadata(dir)
                .is_ok_and(|meta| meta.is_dir() && !super::package::is_symlink_or_reparse(&meta))
            {
                return Err(ErrorCode::IoError);
            }
        }
        // As in normal mode, pin a validated record and recheck it under the
        // install lock before touching the archive, state or credentials.
        let record = installer
            .record(plugin_id)?
            .filter(|current| current.installation_id == installation_id)
            .ok_or(ErrorCode::StaleHandle)?;
        installer.uninstall(&record, !delete_data, |id| {
            let vault = use_system_vault.then(iris_core::vault::CredentialVault::system);
            remove_installation_data(&state_dir, &data.join("plugin-v2-temp"), vault.as_ref(), id)
        })
    }

    /// Creates a permanently disconnected [`WindowSession`] with zero background
    /// runtime or coordinator threads.
    pub fn disconnected_window() -> (WindowSession, UnboundedReceiver<()>) {
        let (client, wake) = Client::unavailable_silent();
        (WindowSession::new(client, None), wake)
    }

    pub fn open_window(
        &self,
        disabled: &[String],
        theme: &str,
    ) -> (WindowSession, UnboundedReceiver<()>) {
        let HostMode::Normal {
            resources,
            hub,
            origin,
            shutdown,
            ..
        } = &self.mode
        else {
            // Safe Mode: permanently disconnected WindowSession; NEVER lazily spawns Hub!
            return Self::disconnected_window();
        };
        if shutdown.load(Ordering::Acquire) {
            let (client, wake) = Client::unavailable(ErrorCode::Cancelled);
            return (WindowSession::new(client, None), wake);
        }
        let disabled_set: BTreeSet<String> = disabled.iter().cloned().collect();
        let opened = match resources {
            Ok(resources) => {
                let mut slot = hub.lock().unwrap_or_else(PoisonError::into_inner);
                if shutdown.load(Ordering::Acquire) {
                    Err(ErrorCode::Cancelled)
                } else {
                    let mut attempt = slot.as_ref().map(|hub| {
                        let _ = hub.sync_disabled(disabled_set.clone());
                        hub.open_window()
                    });
                    if matches!(attempt, Some(Err(ErrorCode::Cancelled))) {
                        *slot = None;
                        attempt = None;
                    }
                    match attempt {
                        Some(result) => result,
                        None if !shutdown.load(Ordering::Acquire) => {
                            match origin.spawn(resources, disabled_set) {
                                Ok(new_hub) => {
                                    let opened = new_hub.open_window();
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
    let state_directory = root.join("plugin-v2-state");
    let bootstrap = include_bundled
        .then(super::official::Bootstrap::embedded)
        .transpose()?;
    let mut installer = Installer::with_bundled(
        packages,
        state_directory.clone(),
        resources.ledger.clone(),
        bootstrap.as_ref().map(|b| b.pins()).unwrap_or_default(),
    );
    if include_bundled {
        installer.recovery = super::official::recovery_pins()?;
    }
    Hub::new(Config {
        installer,
        bootstrap,
        runtime: Setup {
            resources: resources.clone(),
            state_directory,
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        installation::Approval,
        package::{Package, Provenance},
    };
    use iris_core::vault::CredentialVault;
    use std::{
        io::{Cursor, Write},
        time::{Duration, Instant},
    };

    fn minimal_plugin_archive(id: &str) -> Vec<u8> {
        let manifest = serde_json::json!({
            "id": id,
            "name": "Isolated Respawn Fixture",
            "version": "1.0.0",
            "api_version": iris_api::PLUGIN_API_VERSION,
            "protocol": 2,
            "abi": 2,
            "entry": null,
            "permissions": [],
            "preset": { "name": "Isolated" },
        });
        let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
        zip.start_file("plugin.json", zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(&serde_json::to_vec(&manifest).unwrap())
            .unwrap();
        zip.finish().unwrap().into_inner()
    }

    #[test]
    fn open_in_respawn_preserves_custom_data_dir_vault_and_bundled_exclusion() {
        let root = std::env::temp_dir().join(format!(
            "iris-open-in-respawn-{}-{}",
            std::process::id(),
            crate::instance::next_id().unwrap()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();

        let archive = minimal_plugin_archive("vendor.isolated-respawn");
        let pkg = Package::from_zip(&archive, Provenance::User).unwrap();
        let mut installer = Installer::new(
            root.join("plugins-v2"),
            root.join("plugin-v2-state"),
            Ledger::default(),
        );
        installer
            .install(
                &archive,
                Approval {
                    digest: pkg.digest,
                    grants: BTreeSet::new(),
                    network: Default::default(),
                    local_files: Vec::new(),
                    subtitle_transfer: None,
                    previous: None,
                },
            )
            .unwrap();

        let vault = CredentialVault::in_memory();
        let host = PluginHost::open_in(&root, vault, &[], false).unwrap();

        // Simulate a dropped/cancelled Hub inside `HostMode::Normal` while `shutdown == false`
        // to trigger the fallback respawn branch in `PluginHost::open_window`.
        if let HostMode::Normal { hub, .. } = &host.mode {
            let _ = hub.lock().unwrap_or_else(PoisonError::into_inner).take();
        }
        let (mut ws, _) = host.open_window(&[], "dark");
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            ws.poll();
            if ws.list().iter().any(|p| p.id == "vendor.isolated-respawn") {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "respawned Hub must load isolated data_dir plugins"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            !ws.list().iter().any(|p| p.id.starts_with("iris.")),
            "respawned Hub must preserve include_bundled=false and never escape to OS data_dir"
        );

        ws.shutdown();
        host.shutdown();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn safe_mode_rejects_directory_symlinks_and_ntfs_junctions() {
        let root = std::env::temp_dir().join(format!(
            "iris-safe-mode-junc-{}-{}",
            std::process::id(),
            crate::instance::next_id().unwrap()
        ));
        let outside = std::env::temp_dir().join(format!(
            "iris-safe-mode-outside-{}-{}",
            std::process::id(),
            crate::instance::next_id().unwrap()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&outside);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(outside.join("installed")).unwrap();

        let plugins_link = root.join("plugins-v2");
        #[cfg(unix)]
        let linked = std::os::unix::fs::symlink(&outside, &plugins_link).is_ok();
        #[cfg(windows)]
        let linked = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&plugins_link)
            .arg(&outside)
            .status()
            .is_ok_and(|s| s.success());
        #[cfg(not(any(unix, windows)))]
        let linked = false;

        if linked {
            let safe_host = PluginHost::open_safe_mode(Some(root.clone()));
            let inv = safe_host.read_safe_mode_inventory();
            assert!(
                inv.corrupt_error.is_some(),
                "Safe Mode inventory must reject symlink/junction plugins-v2 root"
            );
            assert_eq!(
                safe_host.safe_mode_uninstall("vendor.any", "missing", true),
                Err(ErrorCode::IoError),
                "Safe Mode uninstall must reject symlink/junction plugins-v2 root"
            );
        }

        let _ = std::fs::remove_dir(&plugins_link);
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&outside);
    }
}
