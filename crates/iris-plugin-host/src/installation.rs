//! Content-addressed packages plus a single atomic installation record. Grant
//! confirmation is supplied by trusted host interaction, never by a guest form.
mod dev;
mod faults;
mod github;
mod review;
mod safe_mode;
mod summaries;
pub(crate) use super::crypto::{random_identity, valid_identity};
use super::{
    diagnostics::PluginLifecycleTelemetry,
    github::GithubSourceRecord,
    json_error,
    ledger::{Ledger, Resource},
    package::{PACKAGE_LIMIT, Package, PackageAssetMap, Provenance, ValidatedWorkbenchBundle},
};
pub(crate) use dev::DevReloadDecision;
pub use faults::{FaultIsolationRecord, FaultVersionRecord};
pub(crate) use faults::{FaultStore, InitFailureCause};
pub(crate) use github::GithubUpgradeDecision;
use iris_api::v2::{Capability, ErrorCode, MESSAGE_LIMIT, Manifest, NetworkDeclaration};
use iris_core::bounded_json::decode;
pub(crate) use review::Review;
pub use safe_mode::{SafeModeInventory, SafeModePluginRecord};
pub(crate) use safe_mode::{read_safe_mode_inventory_in, safe_mode_uninstall_in};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::OpenOptions,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
pub(crate) use summaries::SourceSummaryStore;

const INSTALL_LOCK_TIMEOUT: Duration = Duration::from_secs(2);

/// Update verification state for an installed plugin package.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdateCommitState {
    #[default]
    Confirmed,
    PendingFirstUse,
}

/// Last known-good package metadata retained until an in-place Wasm update
/// succeeds its first activation (`UpdateCommitState::Confirmed`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PreviousGoodRecord {
    pub digest: [u8; 32],
    pub(crate) object: String,
    pub grants: BTreeSet<Capability>,
    pub network: NetworkDeclaration,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub github: Option<Box<GithubSourceRecord>>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Installed {
    pub plugin_id: String,
    pub installation_id: String,
    pub digest: [u8; 32],
    pub(crate) object: String,
    pub grants: BTreeSet<Capability>,
    pub network: NetworkDeclaration,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub github: Option<Box<GithubSourceRecord>>,
    #[serde(default)]
    pub commit_state: UpdateCommitState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_good: Option<Box<PreviousGoodRecord>>,
}

impl Installed {
    pub(crate) fn same_security_binding(&self, other: &Self) -> bool {
        self.plugin_id == other.plugin_id
            && self.installation_id == other.installation_id
            && self.digest == other.digest
            && self.object == other.object
            && self.grants == other.grants
            && self.network == other.network
    }
}

/// Optional identity preserved when a user uninstalls a plugin with credential/state
/// retention enabled. Reinstall only adopts it after explicit host consent.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ArchivedIdentity {
    pub plugin_id: String,
    pub installation_id: String,
    pub digest: [u8; 32],
}

/// Pin both records as a unit from permission review through commit.
#[derive(PartialEq, Eq)]
struct InstallationState {
    current: Option<Installed>,
    archived: Option<ArchivedIdentity>,
}
impl InstallationState {
    fn active(current: Installed) -> Self {
        Self {
            current: Some(current),
            archived: None,
        }
    }

    fn identity(&self) -> Option<(&str, [u8; 32])> {
        self.current
            .as_ref()
            .map(|p| (p.installation_id.as_str(), p.digest))
            .or_else(|| {
                self.archived
                    .as_ref()
                    .map(|a| (a.installation_id.as_str(), a.digest))
            })
    }
}

/// A host approval pins the exact reviewed contents and optional prior identity.
/// Reinstallation without an explicit previous identity always gets a fresh ID.
pub(crate) struct Approval {
    pub digest: [u8; 32],
    pub grants: BTreeSet<Capability>,
    pub network: NetworkDeclaration,
    pub previous: Option<(String, [u8; 32])>,
}

#[derive(Clone)]
pub(crate) struct Installer {
    root: PathBuf,
    ledger: Ledger,
    bundled: BTreeMap<String, [u8; 32]>,
}
pub(crate) struct PackageMetadata {
    pub manifest: Arc<Manifest>,
    pub workbench: Option<Arc<ValidatedWorkbenchBundle>>,
    pub assets: PackageAssetMap,
}

pub(crate) struct InstallationEntry {
    pub plugin_id: String,
    pub record: Result<Installed, ErrorCode>,
    pub manifest: Option<Arc<Manifest>>,
    pub workbench: Option<Arc<ValidatedWorkbenchBundle>>,
    pub assets: Option<PackageAssetMap>,
}
impl Installer {
    pub(crate) fn new(root: PathBuf, ledger: Ledger) -> Self {
        Self {
            root,
            ledger,
            bundled: BTreeMap::new(),
        }
    }
    /// The index is embedded by the host distribution, never read from a user
    /// package or installation record. User installation still uses User provenance.
    pub(crate) fn with_bundled(
        root: PathBuf,
        ledger: Ledger,
        bundled: BTreeMap<String, [u8; 32]>,
    ) -> Self {
        Self {
            root,
            ledger,
            bundled,
        }
    }

    pub(crate) fn install_bundled(
        &mut self,
        bytes: &[u8],
        approval: Approval,
    ) -> Result<Installed, ErrorCode> {
        self.install_from(
            bytes,
            approval,
            Provenance::Bundled(&self.bundled),
            None,
            None,
            |_| Err(ErrorCode::StaleHandle),
        )
    }

    pub(crate) fn bundled_pins(&self) -> &BTreeMap<String, [u8; 32]> {
        &self.bundled
    }

    fn installation_state(&self, id: &str) -> Result<InstallationState, ErrorCode> {
        let current = self.record(id)?;
        let archived = self.archived(id)?;
        // Both records may exist after an interrupted retention request.
        // Only the same identity can be treated as a retry of that request.
        if let (Some(active), Some(marker)) = (&current, &archived)
            && (active.installation_id != marker.installation_id || active.digest != marker.digest)
        {
            return Err(ErrorCode::StaleHandle);
        }
        Ok(InstallationState { current, archived })
    }

    pub(crate) fn is_bundled(&self, id: &str) -> bool {
        self.bundled.contains_key(id) || id.to_ascii_lowercase().starts_with("iris.")
    }

    pub(crate) fn archived(&self, id: &str) -> Result<Option<ArchivedIdentity>, ErrorCode> {
        if !iris_api::is_valid_id(id) {
            return Err(ErrorCode::InvalidArgument);
        }
        let path = self.root.join("archived").join(format!("{id}.json"));
        let file = match iris_core::fs_util::retry_sharing_violation(|| std::fs::File::open(&path))
        {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err(ErrorCode::IoError),
        };
        let mut bytes = Vec::new();
        file.take(MESSAGE_LIMIT as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| ErrorCode::IoError)?;
        let record: ArchivedIdentity = decode(&bytes, MESSAGE_LIMIT).map_err(json_error)?;
        if record.plugin_id != id || !valid_identity(&record.installation_id) {
            return Err(ErrorCode::InvalidArgument);
        }
        Ok(Some(record))
    }

    /// Removes a user-installed plugin record and its immutable archive object.
    /// Bundled official plugins (`iris.*`) cannot be uninstalled.
    /// When `keep_identity` is true, archives `(plugin_id, installation_id, digest)`
    /// so a future reinstall can explicitly opt in to restore preserved state/secrets.
    pub(crate) fn uninstall(
        &self,
        expected: &Installed,
        keep_identity: bool,
        remove_data: impl FnOnce(&str) -> Result<(), ErrorCode>,
    ) -> Result<(), ErrorCode> {
        let id = &expected.plugin_id;
        if !iris_api::is_valid_id(id) {
            return Err(ErrorCode::InvalidArgument);
        }
        if self.is_bundled(id) {
            return Err(ErrorCode::Denied);
        }
        let _lock = iris_core::fs_util::lock_file_with_timeout(
            &self.root.join("install.lock"),
            INSTALL_LOCK_TIMEOUT,
        )
        .map_err(|e| {
            if e.kind() == std::io::ErrorKind::WouldBlock {
                ErrorCode::Backpressure
            } else {
                ErrorCode::IoError
            }
        })?;
        // Keep the verified record as the retry handle until every requested
        // operation has succeeded. Never delete a replacement installation.
        let state = self.installation_state(id)?;
        let current = state.current.ok_or(ErrorCode::StaleHandle)?;
        if &current != expected {
            return Err(ErrorCode::StaleHandle);
        }
        let archived = state.archived;
        let marker = ArchivedIdentity {
            plugin_id: current.plugin_id,
            installation_id: current.installation_id,
            digest: current.digest,
        };
        let archived_path = self.root.join("archived").join(format!("{id}.json"));
        if keep_identity {
            if archived.is_none() {
                let json = serde_json::to_vec(&marker).map_err(|_| ErrorCode::Internal)?;
                iris_core::fs_util::atomic_write_private(&archived_path, &json)
                    .map_err(|_| ErrorCode::IoError)?;
            }
        } else {
            remove_data(&marker.installation_id)?;
            let _ = FaultStore::new(&self.root).remove_installation(&marker.installation_id);
            if archived.is_some() {
                std::fs::remove_file(&archived_path).map_err(|_| ErrorCode::IoError)?;
            }
        }
        // A previous interrupted removal may already have removed the object.
        if let Err(error) = std::fs::remove_file(self.root.join("objects").join(&current.object))
            && error.kind() != std::io::ErrorKind::NotFound
        {
            return Err(ErrorCode::IoError);
        }
        if let Some(prev) = &current.previous_good
            && prev.object != current.object
            && let Err(error) = std::fs::remove_file(self.root.join("objects").join(&prev.object))
            && error.kind() != std::io::ErrorKind::NotFound
        {
            return Err(ErrorCode::IoError);
        }
        std::fs::remove_file(self.root.join("installed").join(format!("{id}.json")))
            .map_err(|_| ErrorCode::IoError)
    }
    fn install_from(
        &self,
        bytes: &[u8],
        approval: Approval,
        provenance: Provenance<'_>,
        github: Option<GithubSourceRecord>,
        expected: Option<InstallationState>,
        remove_data: impl FnOnce(&str) -> Result<(), ErrorCode>,
    ) -> Result<Installed, ErrorCode> {
        if github.as_ref().is_some_and(|gh| !gh.validate()) {
            return Err(ErrorCode::InvalidArgument);
        }
        let scratch = (bytes.len() as u64)
            .min(PACKAGE_LIMIT as u64)
            .saturating_mul(2)
            .max(2 << 20);
        let _memory = self
            .ledger
            .reserve("package-installer", &[(Resource::HostBytes, scratch)])?;
        let package = Package::from_zip(bytes, provenance)?;
        if github.is_some() && self.is_bundled(&package.manifest.id) {
            return Err(ErrorCode::Denied);
        }
        validate_approval(&package.manifest, &approval)?;
        if package.digest != approval.digest {
            return Err(ErrorCode::Denied);
        }
        let _lock = iris_core::fs_util::lock_file_with_timeout(
            &self.root.join("install.lock"),
            INSTALL_LOCK_TIMEOUT,
        )
        .map_err(|e| {
            if e.kind() == std::io::ErrorKind::WouldBlock {
                ErrorCode::Backpressure
            } else {
                ErrorCode::IoError
            }
        })?;
        let state = self.installation_state(&package.manifest.id)?;
        if expected.is_some_and(|prior| prior != state) {
            return Err(ErrorCode::StaleHandle);
        }
        let (installation_id, obsolete) = match (approval.previous, state.identity()) {
            (Some((identity, digest)), Some((id, prior_digest)))
                if identity == id && digest == prior_digest =>
            {
                (identity, None)
            }
            (Some(_), _) => return Err(ErrorCode::StaleHandle),
            (None, prior) => (random_identity()?, prior.map(|(id, _)| id)),
        };
        let object = format!("{}-{}.irisplugin", installation_id, hex(&package.digest));
        let objects = self.root.join("objects");
        let records = self.root.join("installed");
        std::fs::create_dir_all(&objects).map_err(|_| ErrorCode::IoError)?;
        std::fs::create_dir_all(&records).map_err(|_| ErrorCode::IoError)?;
        let destination = objects.join(&object);
        // Immutable object name; collisions are verified rather than overwritten.
        let existing_object = destination.try_exists().map_err(|_| ErrorCode::IoError)?;
        if existing_object {
            let existing = Package::read_zip(&destination, provenance)?;
            if existing.digest != package.digest {
                return Err(ErrorCode::Denied);
            }
        } else {
            let staging = objects.join(format!("{}.staging", random_identity()?));
            let mut options = OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            let written = (|| -> std::io::Result<()> {
                let mut file = options.open(&staging)?;
                file.write_all(bytes)?;
                file.sync_all()?;
                drop(file);
                std::fs::rename(&staging, &destination)
            })();
            if written.is_err() {
                let _ = std::fs::remove_file(&staging);
                return Err(ErrorCode::IoError);
            }
        }
        let has_wasm = package.wasm().is_some();
        let (commit_state, previous_good) = match &state.current {
            Some(prior)
                if has_wasm
                    && prior.installation_id == installation_id
                    && prior.digest != package.digest =>
            {
                let retained = if prior.commit_state == UpdateCommitState::Confirmed {
                    Some(Box::new(PreviousGoodRecord {
                        digest: prior.digest,
                        object: prior.object.clone(),
                        grants: prior.grants.clone(),
                        network: prior.network.clone(),
                        github: prior.github.clone(),
                    }))
                } else {
                    prior.previous_good.clone()
                };
                (UpdateCommitState::PendingFirstUse, retained)
            }
            _ => (UpdateCommitState::Confirmed, None),
        };
        let record = Installed {
            plugin_id: package.manifest.id,
            installation_id,
            digest: package.digest,
            object,
            grants: approval.grants,
            network: approval.network,
            github: github.map(Box::new),
            commit_state,
            previous_good,
        };
        let json = serde_json::to_vec(&record).map_err(|_| ErrorCode::Internal)?;
        if json.len() > MESSAGE_LIMIT {
            return Err(ErrorCode::QuotaExceeded);
        }
        let record_path = records.join(format!("{}.json", record.plugin_id));
        let archive_path = self
            .root
            .join("archived")
            .join(format!("{}.json", record.plugin_id));
        let commit = || {
            // An interrupted retention may have left a second copy. The active
            // record still protects the identity if the subsequent write fails.
            if state.current.is_some() && state.archived.is_some() {
                std::fs::remove_file(&archive_path).map_err(|_| ErrorCode::IoError)?;
            }
            // Keep the old identity available for retry if a requested purge
            // fails. Do this only after staging and syncing the new record.
            let mut cleanup = obsolete.map(|id| (id, remove_data));
            let mut cleanup_error = None;
            iris_core::fs_util::atomic_write_private_checked(&record_path, &json, || {
                if let Some((id, purge)) = cleanup.take()
                    && let Err(error) = purge(id)
                {
                    cleanup_error = Some(error);
                    return Err(std::io::Error::other("plugin data removal failed"));
                }
                Ok(())
            })
            .map_err(|_| cleanup_error.unwrap_or(ErrorCode::IoError))?;
            if state.current.is_none()
                && state.archived.is_some()
                && std::fs::remove_file(&archive_path).is_err()
            {
                // This was a reinstall. The old archive remains authoritative.
                std::fs::remove_file(&record_path).map_err(|_| ErrorCode::IoError)?;
                return Err(ErrorCode::IoError);
            }
            Ok(())
        };
        if let Err(error) = commit() {
            if !existing_object
                && self
                    .record(&record.plugin_id)
                    .is_ok_and(|r| r.as_ref() != Some(&record))
            {
                let _ = std::fs::remove_file(destination);
            }
            return Err(error);
        }
        if let Some(prior) = &state.current
            && prior.object != record.object
            && record.previous_good.as_ref().map(|p| p.object.as_str())
                != Some(prior.object.as_str())
        {
            let _ = std::fs::remove_file(objects.join(&prior.object));
        }
        Ok(record)
    }

    /// Promotes a `PendingFirstUse` update to `Confirmed` after its first
    /// successful Wasm initialization and removes the retired `previous_good` archive.
    pub(crate) fn confirm_update(&self, expected: &Installed) -> Result<Installed, ErrorCode> {
        let _lock = iris_core::fs_util::lock_file_with_timeout(
            &self.root.join("install.lock"),
            INSTALL_LOCK_TIMEOUT,
        )
        .map_err(|e| {
            if e.kind() == std::io::ErrorKind::WouldBlock {
                ErrorCode::Backpressure
            } else {
                ErrorCode::IoError
            }
        })?;
        let mut current = self
            .record(&expected.plugin_id)?
            .ok_or(ErrorCode::StaleHandle)?;
        if !current.same_security_binding(expected) {
            return Err(ErrorCode::StaleHandle);
        }
        if current.commit_state == UpdateCommitState::Confirmed {
            return Ok(current);
        }
        let retired = current.previous_good.take();
        current.commit_state = UpdateCommitState::Confirmed;
        let json = serde_json::to_vec(&current).map_err(|_| ErrorCode::Internal)?;
        if json.len() > MESSAGE_LIMIT {
            return Err(ErrorCode::QuotaExceeded);
        }
        iris_core::fs_util::atomic_write_private(
            &self
                .root
                .join("installed")
                .join(format!("{}.json", current.plugin_id)),
            &json,
        )
        .map_err(|_| ErrorCode::IoError)?;
        if let Some(prev) = retired
            && prev.object != current.object
        {
            let _ = std::fs::remove_file(self.root.join("objects").join(prev.object));
        }
        Ok(current)
    }

    /// Reverts a failed `PendingFirstUse` update candidate back to `previous_good`
    /// ONLY if the previous package still exists, validates cleanly, is API-compatible,
    /// and never resurrects revoked permissions. Returns `Ok(None)` when rollback is
    /// unavailable or unsafe.
    pub(crate) fn rollback_failed_update(
        &self,
        expected: &Installed,
    ) -> Result<Option<Installed>, ErrorCode> {
        let _lock = iris_core::fs_util::lock_file_with_timeout(
            &self.root.join("install.lock"),
            INSTALL_LOCK_TIMEOUT,
        )
        .map_err(|e| {
            if e.kind() == std::io::ErrorKind::WouldBlock {
                ErrorCode::Backpressure
            } else {
                ErrorCode::IoError
            }
        })?;
        let current = self
            .record(&expected.plugin_id)?
            .ok_or(ErrorCode::StaleHandle)?;
        if !current.same_security_binding(expected) {
            return Err(ErrorCode::StaleHandle);
        }
        if current.commit_state != UpdateCommitState::PendingFirstUse {
            return Ok(None);
        }
        let Some(prev) = current.previous_good.as_deref() else {
            return Ok(None);
        };
        let expected_obj = format!(
            "{}-{}.irisplugin",
            current.installation_id,
            hex(&prev.digest)
        );
        if prev.object != expected_obj {
            return Ok(None);
        }
        let objects = self.root.join("objects");
        let prev_path = objects.join(&prev.object);
        let provenance = if current.plugin_id.to_ascii_lowercase().starts_with("iris.") {
            Provenance::Bundled(&self.bundled)
        } else {
            Provenance::User
        };
        let Ok(prev_pkg) = Package::read_zip(&prev_path, provenance) else {
            return Ok(None);
        };
        if prev_pkg.digest != prev.digest
            || prev_pkg.manifest.id != current.plugin_id
            || !prev_pkg
                .manifest
                .check_api_compatibility(iris_api::PLUGIN_API_VERSION)
                .is_compatible()
        {
            return Ok(None);
        }
        if FaultStore::new(&self.root)
            .version_state(
                &current.installation_id,
                &prev_pkg.manifest.version,
                prev.digest,
            )
            .ok()
            .flatten()
            .is_some_and(|entry| entry.suspended)
        {
            return Ok(None);
        }
        // Never resurrect permissions that were revoked or dropped in the current installation.
        let safe_grants: BTreeSet<Capability> = prev
            .grants
            .intersection(&current.grants)
            .copied()
            .filter(|cap| prev_pkg.manifest.permissions.contains(cap))
            .collect();
        if validate_approval_parts(&prev_pkg.manifest, &safe_grants, &prev.network).is_err() {
            return Ok(None);
        }
        let restored = Installed {
            plugin_id: current.plugin_id.clone(),
            installation_id: current.installation_id.clone(),
            digest: prev.digest,
            object: prev.object.clone(),
            grants: safe_grants,
            network: prev.network.clone(),
            github: prev.github.clone(),
            commit_state: UpdateCommitState::Confirmed,
            previous_good: None,
        };
        let json = serde_json::to_vec(&restored).map_err(|_| ErrorCode::Internal)?;
        if json.len() > MESSAGE_LIMIT {
            return Err(ErrorCode::QuotaExceeded);
        }
        iris_core::fs_util::atomic_write_private(
            &self
                .root
                .join("installed")
                .join(format!("{}.json", restored.plugin_id)),
            &json,
        )
        .map_err(|_| ErrorCode::IoError)?;
        if current.object != restored.object {
            let _ = std::fs::remove_file(objects.join(&current.object));
        }
        Ok(Some(restored))
    }

    pub(crate) fn root(&self) -> &Path {
        &self.root
    }

    pub(crate) fn record(&self, id: &str) -> Result<Option<Installed>, ErrorCode> {
        if !iris_api::is_valid_id(id) {
            return Err(ErrorCode::InvalidArgument);
        }
        let path = self.root.join("installed").join(format!("{id}.json"));
        let file = match iris_core::fs_util::retry_sharing_violation(|| std::fs::File::open(&path))
        {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err(ErrorCode::IoError),
        };
        let mut bytes = Vec::new();
        file.take(MESSAGE_LIMIT as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| ErrorCode::IoError)?;
        let record: Installed = decode(&bytes, MESSAGE_LIMIT).map_err(json_error)?;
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
                        .is_some_and(|gh| !gh.validate() || self.is_bundled(id))
            })
            || record
                .github
                .as_ref()
                .is_some_and(|gh| !gh.validate() || self.is_bundled(id))
        {
            return Err(ErrorCode::InvalidArgument);
        }
        Ok(Some(record))
    }

    pub(crate) fn load(&self, record: &Installed) -> Result<Package, ErrorCode> {
        let current = self
            .record(&record.plugin_id)?
            .ok_or(ErrorCode::StaleHandle)?;
        if !current.same_security_binding(record) {
            return Err(ErrorCode::StaleHandle);
        }
        let _memory = self.ledger.reserve(
            &format!("package-read-{}", record.installation_id),
            &[(
                Resource::HostBytes,
                (PACKAGE_LIMIT as u64).saturating_mul(2),
            )],
        )?;
        let package = Package::read_zip(
            &self.root.join("objects").join(current.object),
            if current.plugin_id.to_ascii_lowercase().starts_with("iris.") {
                Provenance::Bundled(&self.bundled)
            } else {
                Provenance::User
            },
        )?;
        if package.digest != current.digest {
            return Err(ErrorCode::Denied);
        }
        validate_approval(
            &package.manifest,
            &Approval {
                digest: current.digest,
                grants: current.grants,
                network: current.network,
                previous: None,
            },
        )?;
        package.account(&self.ledger, &current.installation_id)
    }

    /// Fast-path integrity check for an already-verified bundled archive: checks
    /// approval constraints against `manifest` and confirms the persisted immutable
    /// object matches `bundled_bytes` byte-for-byte without re-inflating the ZIP.
    pub(crate) fn verify_bundled_object(
        &self,
        record: &Installed,
        bundled_bytes: &[u8],
        manifest: &Manifest,
    ) -> Result<(), ErrorCode> {
        validate_approval_parts(manifest, &record.grants, &record.network)?;
        let path = self.root.join("objects").join(&record.object);
        let file = iris_core::fs_util::retry_sharing_violation(|| std::fs::File::open(&path))
            .map_err(|_| ErrorCode::IoError)?;
        if file
            .metadata()
            .is_ok_and(|meta| meta.len() != bundled_bytes.len() as u64)
        {
            return Err(ErrorCode::Denied);
        }
        let disk_bytes = super::package::read_bounded(file, PACKAGE_LIMIT)?;
        if disk_bytes != bundled_bytes {
            return Err(ErrorCode::Denied);
        }
        Ok(())
    }

    /// Managed installation records only. One damaged record is reported on its
    /// own row and never interpreted as authorization to execute a package.
    #[cfg(test)]
    pub(crate) fn entries(&self) -> Result<Vec<InstallationEntry>, ErrorCode> {
        self.entries_with_verified(&BTreeMap::new(), None)
    }

    pub(crate) fn entries_with_verified(
        &self,
        verified: &BTreeMap<String, (Installed, PackageMetadata)>,
        telemetry: Option<&PluginLifecycleTelemetry>,
    ) -> Result<Vec<InstallationEntry>, ErrorCode> {
        let entries = match std::fs::read_dir(self.root.join("installed")) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(_) => return Err(ErrorCode::IoError),
        };
        let mut names = BTreeSet::new();
        for (count, entry) in entries.enumerate() {
            if count >= 256 {
                return Err(ErrorCode::QuotaExceeded);
            }
            let entry = entry.map_err(|_| ErrorCode::IoError)?;
            let name = entry.file_name();
            let Some(id) = name.to_str().and_then(|name| name.strip_suffix(".json")) else {
                continue;
            };
            if !iris_api::is_valid_id(id) {
                continue;
            }
            if names.len() >= 64 {
                return Err(ErrorCode::QuotaExceeded);
            }
            names.insert(id.to_owned());
        }
        Ok(names
            .into_iter()
            .map(|plugin_id| {
                let record = self
                    .record(&plugin_id)
                    .and_then(|record| record.ok_or(ErrorCode::StaleHandle));
                let meta = record.as_ref().ok().and_then(|r| {
                    if let Some((verified_record, meta)) = verified.get(&plugin_id)
                        && verified_record == r
                    {
                        return Some(PackageMetadata {
                            manifest: meta.manifest.clone(),
                            workbench: meta.workbench.clone(),
                            assets: meta.assets.clone(),
                        });
                    }
                    self.read_package_meta(r, telemetry)
                });
                let (manifest, workbench, assets) = match meta {
                    Some(m) => (Some(m.manifest), m.workbench, Some(m.assets)),
                    None => (None, None, None),
                };
                InstallationEntry {
                    plugin_id,
                    record,
                    manifest,
                    workbench,
                    assets,
                }
            })
            .collect())
    }

    pub(crate) fn read_package_meta(
        &self,
        record: &Installed,
        telemetry: Option<&PluginLifecycleTelemetry>,
    ) -> Option<PackageMetadata> {
        if let Some(telemetry) = telemetry {
            telemetry.inc_manifest_reads();
        }
        let path = self.root.join("objects").join(&record.object);
        let file =
            iris_core::fs_util::retry_sharing_violation(|| std::fs::File::open(&path)).ok()?;
        let bytes = super::package::read_bounded(file, PACKAGE_LIMIT).ok()?;
        let mut pins = BTreeMap::new();
        pins.insert(record.plugin_id.clone(), record.digest);
        let provenance = if record.plugin_id.to_ascii_lowercase().starts_with("iris.") {
            Provenance::Bundled(&pins)
        } else {
            Provenance::User
        };
        let package = Package::from_zip(&bytes, provenance).ok()?;
        if package.digest != record.digest || package.manifest.id != record.plugin_id {
            return None;
        }
        let assets = package.assets();
        Some(PackageMetadata {
            manifest: Arc::new(package.manifest),
            workbench: package.workbench,
            assets,
        })
    }

    pub(crate) fn read_manifest(&self, record: &Installed) -> Option<Manifest> {
        self.read_package_meta(record, None)
            .map(|meta| (*meta.manifest).clone())
    }

    pub(crate) fn read_prior_permissions(
        &self,
        record: &Installed,
    ) -> Option<BTreeSet<Capability>> {
        self.read_manifest(record)
            .map(|m| m.permissions.into_iter().collect())
    }

    pub(crate) fn read_candidate(path: &Path) -> Result<Vec<u8>, ErrorCode> {
        let file = std::fs::File::open(path).map_err(|_| ErrorCode::IoError)?;
        super::package::read_bounded(file, PACKAGE_LIMIT)
    }
}

fn validate_approval(manifest: &Manifest, approval: &Approval) -> Result<(), ErrorCode> {
    validate_approval_parts(manifest, &approval.grants, &approval.network)
}

fn validate_approval_parts(
    manifest: &Manifest,
    grants: &BTreeSet<Capability>,
    network: &NetworkDeclaration,
) -> Result<(), ErrorCode> {
    if grants.iter().any(|cap| !manifest.permissions.contains(cap)) || *network != manifest.network
    {
        return Err(ErrorCode::Denied);
    }
    Ok(())
}
fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests;
