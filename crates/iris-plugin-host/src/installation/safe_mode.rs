//! Read-only inventory inspection and safe repair uninstall for Safe Mode.
//! Executes with ZERO `RuntimeEngine`, ZERO `Hub`, ZERO `IoPool`, ZERO threads,
//! and ZERO Wasm compilation or execution.
use super::{
    FaultStore, INSTALL_LOCK_TIMEOUT, Installed, SourceSummaryStore, UpdateCommitState, hex,
    valid_identity,
};
use crate::{
    json_error,
    package::{PACKAGE_LIMIT, Package, Provenance, read_bounded},
    storage::Storage,
};
use iris_api::v2::{ErrorCode, MESSAGE_LIMIT};
use iris_core::{bounded_json::decode, fs_util, vault::CredentialVault};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::{ErrorKind, Read},
    path::Path,
};

/// Read-only metadata entry for a single installed plugin inspected in Safe Mode.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SafeModePluginRecord {
    pub plugin_id: String,
    pub installation_id: Option<String>,
    pub name: Option<String>,
    pub version: Option<String>,
    pub bundled: bool,
    pub commit_state: Option<UpdateCommitState>,
    pub fault_suspended: bool,
    pub consecutive_init_failures: u32,
    pub record_error: Option<ErrorCode>,
}

/// Result of inspecting the plugin directory in Safe Mode without spawning any
/// execution runtime. Fail-Closed on directory corruption without overwriting disk.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SafeModeInventory {
    pub plugins: Vec<SafeModePluginRecord>,
    pub corrupt_error: Option<String>,
}

pub(crate) fn read_safe_mode_inventory_in(plugins_root: &Path) -> SafeModeInventory {
    match std::fs::symlink_metadata(plugins_root) {
        Ok(meta) if meta.is_dir() => {}
        Ok(_) => {
            return SafeModeInventory {
                plugins: Vec::new(),
                corrupt_error: Some(format!(
                    "plugin root `{}` is not a directory",
                    plugins_root.display()
                )),
            };
        }
        Err(err) if err.kind() == ErrorKind::NotFound => return SafeModeInventory::default(),
        Err(err) => {
            return SafeModeInventory {
                plugins: Vec::new(),
                corrupt_error: Some(format!("failed to inspect plugin root: {err}")),
            };
        }
    }

    let installed_dir = plugins_root.join("installed");
    match std::fs::symlink_metadata(&installed_dir) {
        Ok(meta) if meta.is_dir() => {}
        Ok(_) => {
            return SafeModeInventory {
                plugins: Vec::new(),
                corrupt_error: Some(format!(
                    "plugin installed directory `{}` is not a directory",
                    installed_dir.display()
                )),
            };
        }
        Err(err) if err.kind() == ErrorKind::NotFound => return SafeModeInventory::default(),
        Err(err) => {
            return SafeModeInventory {
                plugins: Vec::new(),
                corrupt_error: Some(format!("failed to inspect installed plugins: {err}")),
            };
        }
    }

    let entries = match std::fs::read_dir(&installed_dir) {
        Ok(entries) => entries,
        Err(err) => {
            return SafeModeInventory {
                plugins: Vec::new(),
                corrupt_error: Some(format!("failed to read installed plugins directory: {err}")),
            };
        }
    };

    let mut ids = BTreeSet::new();
    let mut corrupt_error = None;
    for (count, entry) in entries.enumerate() {
        if count >= 256 {
            corrupt_error = Some("installed plugin directory exceeds maximum entry limit".into());
            break;
        }
        let Ok(entry) = entry else {
            corrupt_error = Some("failed to read an entry in installed plugins directory".into());
            continue;
        };
        let name = entry.file_name();
        let Some(id) = name.to_str().and_then(|s| s.strip_suffix(".json")) else {
            continue;
        };
        if !iris_api::is_valid_id(id) {
            continue;
        }
        ids.insert(id.to_owned());
    }

    let fault_store = FaultStore::new(plugins_root);
    let mut plugins = Vec::with_capacity(ids.len());
    for plugin_id in ids {
        let bundled = plugin_id.to_ascii_lowercase().starts_with("iris.");
        let path = installed_dir.join(format!("{plugin_id}.json"));
        match read_installed_record_readonly(&path, &plugin_id) {
            Ok(record) => {
                let (name, version) = read_manifest_summary_readonly(plugins_root, &record);
                let (fault_suspended, consecutive_init_failures) =
                    match fault_store.read(&record.installation_id) {
                        Ok(f) => version
                            .as_deref()
                            .and_then(|v| f.entry(v, record.digest))
                            .or_else(|| f.entry_by_digest(record.digest))
                            .map(|e| (e.suspended, e.consecutive_init_failures))
                            .unwrap_or((false, 0)),
                        Err(code) => {
                            if corrupt_error.is_none() {
                                corrupt_error = Some(format!(
                                    "plugin fault record `{plugin_id}` is damaged ({code:?})"
                                ));
                            }
                            (true, super::NORMAL_INIT_FAILURE_THRESHOLD)
                        }
                    };
                plugins.push(SafeModePluginRecord {
                    plugin_id,
                    installation_id: Some(record.installation_id),
                    name,
                    version,
                    bundled,
                    commit_state: Some(record.commit_state),
                    fault_suspended,
                    consecutive_init_failures,
                    record_error: None,
                });
            }
            Err(code) => {
                if corrupt_error.is_none() {
                    corrupt_error =
                        Some(format!("plugin record `{plugin_id}` is damaged ({code:?})"));
                }
                plugins.push(SafeModePluginRecord {
                    plugin_id,
                    installation_id: None,
                    name: None,
                    version: None,
                    bundled,
                    commit_state: None,
                    fault_suspended: false,
                    consecutive_init_failures: 0,
                    record_error: Some(code),
                });
            }
        }
    }

    SafeModeInventory {
        plugins,
        corrupt_error,
    }
}

pub(crate) fn safe_mode_uninstall_in(
    plugins_root: &Path,
    state_root: &Path,
    vault: Option<&CredentialVault>,
    plugin_id: &str,
    delete_data: bool,
) -> Result<(), ErrorCode> {
    if !iris_api::is_valid_id(plugin_id) {
        return Err(ErrorCode::InvalidArgument);
    }
    if plugin_id.to_ascii_lowercase().starts_with("iris.") {
        return Err(ErrorCode::Denied);
    }
    let root_meta = std::fs::symlink_metadata(plugins_root).map_err(|_| ErrorCode::IoError)?;
    if !root_meta.is_dir() {
        return Err(ErrorCode::IoError);
    }
    let installed_dir = plugins_root.join("installed");
    let installed_meta =
        std::fs::symlink_metadata(&installed_dir).map_err(|_| ErrorCode::IoError)?;
    if !installed_meta.is_dir() {
        return Err(ErrorCode::IoError);
    }
    let _lock =
        fs_util::lock_file_with_timeout(&plugins_root.join("install.lock"), INSTALL_LOCK_TIMEOUT)
            .map_err(|e| {
            if e.kind() == ErrorKind::WouldBlock {
                ErrorCode::Backpressure
            } else {
                ErrorCode::IoError
            }
        })?;
    let record_path = installed_dir.join(format!("{plugin_id}.json"));
    if !record_path.try_exists().map_err(|_| ErrorCode::IoError)? {
        return Err(ErrorCode::StaleHandle);
    }
    if let Ok(record) = read_installed_record_readonly(&record_path, plugin_id) {
        let objects_dir = plugins_root.join("objects");
        remove_if_exists(&objects_dir.join(&record.object))?;
        if let Some(prev) = &record.previous_good
            && prev.object != record.object
        {
            remove_if_exists(&objects_dir.join(&prev.object))?;
        }
        let fault_store = FaultStore::new(plugins_root);
        let _ = fault_store.remove_installation(&record.installation_id);
        let _ = Storage::discard_staged_files(state_root, &record.installation_id);
        let _ = SourceSummaryStore::invalidate(state_root, &record.installation_id);
        if delete_data {
            remove_if_exists(&state_root.join(format!("{}.json", record.installation_id)))?;
            remove_if_exists(&state_root.join(format!("{}.lock", record.installation_id)))?;
            let origins = state_root.join("origins");
            remove_if_exists(&origins.join(format!("{}.json", record.installation_id)))?;
            remove_if_exists(&origins.join(format!("{}.lock", record.installation_id)))?;
            remove_if_exists(
                &plugins_root
                    .join("archived")
                    .join(format!("{plugin_id}.json")),
            )?;
            if let Some(vault) = vault {
                let scope = format!("plugin-v2.{}", record.installation_id);
                let _ = vault.delete_scope(&scope);
            }
        }
    }
    std::fs::remove_file(&record_path).map_err(|_| ErrorCode::IoError)
}

fn read_installed_record_readonly(path: &Path, id: &str) -> Result<Installed, ErrorCode> {
    let file = fs_util::retry_sharing_violation(|| std::fs::File::open(path))
        .map_err(|_| ErrorCode::IoError)?;
    let mut bytes = Vec::new();
    file.take(MESSAGE_LIMIT as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| ErrorCode::IoError)?;
    let record: Installed = decode(&bytes, MESSAGE_LIMIT).map_err(json_error)?;
    let is_bundled = id.to_ascii_lowercase().starts_with("iris.");
    if record.plugin_id != id
        || !valid_identity(&record.installation_id)
        || record.object
            != format!(
                "{}-{}.irisplugin",
                record.installation_id,
                hex(&record.digest)
            )
        || record.previous_good.as_ref().is_some_and(|prev| {
            prev.object
                != format!(
                    "{}-{}.irisplugin",
                    record.installation_id,
                    hex(&prev.digest)
                )
                || prev
                    .github
                    .as_ref()
                    .is_some_and(|gh| !gh.validate() || is_bundled)
                || prev.subtitle_transfer.as_ref().is_some_and(|st| {
                    crate::url_resolver::canonicalize_subtitle_transfer_spec(st).is_err()
                })
        })
        || record
            .github
            .as_ref()
            .is_some_and(|gh| !gh.validate() || is_bundled)
        || record
            .subtitle_transfer
            .as_ref()
            .is_some_and(|st| crate::url_resolver::canonicalize_subtitle_transfer_spec(st).is_err())
    {
        return Err(ErrorCode::InvalidArgument);
    }
    Ok(record)
}

fn read_manifest_summary_readonly(
    plugins_root: &Path,
    record: &Installed,
) -> (Option<String>, Option<String>) {
    let object_path = plugins_root.join("objects").join(&record.object);
    let Ok(file) = fs_util::retry_sharing_violation(|| std::fs::File::open(&object_path)) else {
        return (None, None);
    };
    let Ok(bytes) = read_bounded(file, PACKAGE_LIMIT) else {
        return (None, None);
    };
    let mut pins = BTreeMap::new();
    pins.insert(record.plugin_id.clone(), record.digest);
    let provenance = if record.plugin_id.to_ascii_lowercase().starts_with("iris.") {
        Provenance::Bundled(&pins)
    } else {
        Provenance::User
    };
    let Ok(pkg) = Package::from_zip(&bytes, provenance) else {
        return (None, None);
    };
    if pkg.digest != record.digest || pkg.manifest.id != record.plugin_id {
        return (None, None);
    }
    (Some(pkg.manifest.name), Some(pkg.manifest.version))
}

fn remove_if_exists(path: &Path) -> Result<(), ErrorCode> {
    if let Err(err) = std::fs::remove_file(path)
        && err.kind() != ErrorKind::NotFound
    {
        return Err(ErrorCode::IoError);
    }
    Ok(())
}
