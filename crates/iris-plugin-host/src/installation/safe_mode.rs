//! Read-only inventory inspection and safe repair uninstall for Safe Mode.
//! Executes with ZERO `RuntimeEngine`, ZERO `Hub`, ZERO `IoPool`, ZERO threads,
//! and ZERO Wasm compilation or execution.
use super::{FaultStore, Installed, Installer, UpdateCommitState};
use crate::package::{Package, Provenance};
use iris_api::v2::ErrorCode;
use std::{collections::BTreeSet, io::ErrorKind, path::Path};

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
        Ok(meta) if meta.is_dir() && !crate::package::is_symlink_or_reparse(&meta) => {}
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
        Ok(meta) if meta.is_dir() && !crate::package::is_symlink_or_reparse(&meta) => {}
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
        let bundled = iris_api::is_reserved_official_id(&plugin_id);
        match Installer::read_record_in(plugins_root, &plugin_id, bundled)
            .and_then(|record| record.ok_or(ErrorCode::StaleHandle))
        {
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

fn read_manifest_summary_readonly(
    plugins_root: &Path,
    record: &Installed,
) -> (Option<String>, Option<String>) {
    let object_path = plugins_root.join("objects").join(&record.object);
    // Inventory labels only, never authorize execution from a disk record.
    let provenance = if iris_api::is_reserved_official_id(&record.plugin_id) {
        Provenance::AssetLookup(record.digest)
    } else {
        Provenance::User
    };
    let Ok(pkg) = Package::read_zip(&object_path, provenance) else {
        return (None, None);
    };
    if pkg.digest != record.digest || pkg.manifest.id != record.plugin_id {
        return (None, None);
    }
    (Some(pkg.manifest.name), Some(pkg.manifest.version))
}
