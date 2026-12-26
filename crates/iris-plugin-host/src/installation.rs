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
    package::{
        OfficialPins, PACKAGE_LIMIT, Package, PackageAssetMap, Provenance,
        ValidatedWorkbenchBundle, open_regular_nofollow,
    },
};
pub(crate) use dev::DevReloadDecision;
pub use faults::{FaultIsolationRecord, FaultVersionRecord};
pub(crate) use faults::{
    FaultStore, InitFailureCause, NORMAL_INIT_FAILURE_THRESHOLD, UPDATE_CANDIDATE_FAILURE_THRESHOLD,
};
pub(crate) use github::GithubUpgradeDecision;
use iris_api::v2::{
    Capability, ErrorCode, MESSAGE_LIMIT, Manifest, NetworkDeclaration, SubtitleTransferSpec,
};
use iris_core::bounded_json::decode;
pub(crate) use review::Review;
pub(crate) use safe_mode::read_safe_mode_inventory_in;
pub use safe_mode::{SafeModeInventory, SafeModePluginRecord};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::OpenOptions,
    io::Write,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
pub(crate) use summaries::SourceSummaryStore;

const INSTALL_LOCK_TIMEOUT: Duration = Duration::from_secs(2);

pub(crate) fn panel_layout_dir(state_dir: &Path, installation: &str) -> PathBuf {
    state_dir.join("panel-layout").join(installation)
}

/// Both normal and Safe Mode removal keep the installation record until
/// every requested cleanup has succeeded, so a partial wipe can be retried.
pub(crate) fn remove_installation_data(
    state_dir: &Path,
    temp_dir: &Path,
    vault: Option<&iris_core::vault::CredentialVault>,
    installation_id: &str,
) -> Result<(), ErrorCode> {
    if !valid_identity(installation_id) {
        return Err(ErrorCode::InvalidArgument);
    }
    fn removed(result: std::io::Result<()>) -> Result<(), ErrorCode> {
        match result {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(_) => Err(ErrorCode::IoError),
        }
    }
    let lock = |path: &Path| {
        iris_core::fs_util::lock_file(&path.with_extension("lock")).map_err(|e| {
            if e.kind() == std::io::ErrorKind::WouldBlock {
                ErrorCode::Backpressure
            } else {
                ErrorCode::IoError
            }
        })
    };
    // Take both locks in state -> origins order before the first deletion.
    let filename = format!("{installation_id}.json");
    let state = state_dir.join(&filename);
    let origins = state_dir.join("origins").join(&filename);
    let state_guard = lock(&state)?;
    let origins_guard = lock(&origins)?;
    crate::storage::remove_staged_files_locked(state_dir, installation_id)?;
    SourceSummaryStore::invalidate(state_dir, installation_id)?;
    removed(std::fs::remove_dir_all(panel_layout_dir(
        state_dir,
        installation_id,
    )))?;
    removed(std::fs::remove_file(&state))?;
    removed(std::fs::remove_file(&origins))?;
    drop((origins_guard, state_guard));
    removed(std::fs::remove_file(origins.with_extension("lock")))?;
    removed(std::fs::remove_file(state.with_extension("lock")))?;
    removed(std::fs::remove_dir_all(temp_dir.join(installation_id)))?;
    if let Some(vault) = vault {
        vault
            .delete_scope(&format!("plugin-v2.{installation_id}"))
            .map_err(|_| ErrorCode::IoError)?;
    }
    Ok(())
}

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
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub local_files: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtitle_transfer: Option<SubtitleTransferSpec>,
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
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub local_files: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtitle_transfer: Option<SubtitleTransferSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub github: Option<Box<GithubSourceRecord>>,
    #[serde(default)]
    pub commit_state: UpdateCommitState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_good: Option<Box<PreviousGoodRecord>>,
}

impl Installed {
    pub(crate) fn same_github_installation(&self, other: &Self) -> bool {
        self.plugin_id == other.plugin_id
            && self.installation_id == other.installation_id
            && matches!((&self.github, &other.github), (Some(a), Some(b))
                if a.owner.eq_ignore_ascii_case(&b.owner) && a.repo.eq_ignore_ascii_case(&b.repo))
    }

    pub(crate) fn same_security_binding(&self, other: &Self) -> bool {
        self.plugin_id == other.plugin_id
            && self.installation_id == other.installation_id
            && self.digest == other.digest
            && self.object == other.object
            && self.grants == other.grants
            && self.network == other.network
            && self.local_files == other.local_files
            && self.subtitle_transfer == other.subtitle_transfer
    }

    /// Transitions a `PendingFirstUse` installation record to `Confirmed` and
    /// detaches any `previous_good` rollback snapshot atomically so the illegal
    /// `(Confirmed, Some(previous_good))` state is never constructed.
    pub(crate) fn mark_confirmed(&mut self) -> Option<Box<PreviousGoodRecord>> {
        self.commit_state = UpdateCommitState::Confirmed;
        self.previous_good.take()
    }
}

pub(super) struct UpgradeEscalation {
    pub new_permissions: Vec<Capability>,
    pub network_changed: bool,
    pub local_files_changed: bool,
    pub subtitle_transfer_changed: bool,
    pub prior_manifest_unavailable: bool,
}

impl UpgradeEscalation {
    pub(super) fn requires_review(&self) -> bool {
        self.prior_manifest_unavailable
            || !self.new_permissions.is_empty()
            || self.network_changed
            || self.local_files_changed
            || self.subtitle_transfer_changed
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
    pub local_files: Vec<String>,
    pub subtitle_transfer: Option<SubtitleTransferSpec>,
    pub previous: Option<(String, [u8; 32])>,
}

struct InstallPackageOptions<'a> {
    unattended_upgrade: bool,
    approval: Approval,
    provenance: Provenance<'a>,
    github: Option<GithubSourceRecord>,
    expected: Option<InstallationState>,
}

pub(crate) type RecoveryPins = BTreeMap<(String, [u8; 32]), super::package::OfficialPin>;

#[derive(Clone)]
pub(crate) struct Installer {
    root: PathBuf,
    state_directory: PathBuf,
    ledger: Ledger,
    faults: FaultStore,
    bundled: OfficialPins,
    pub(crate) recovery: RecoveryPins,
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
    pub(crate) fn new(root: PathBuf, state_directory: PathBuf, ledger: Ledger) -> Self {
        Self::with_bundled(root, state_directory, ledger, BTreeMap::new())
    }
    /// The index is embedded by the host distribution, never read from a user
    /// package or installation record. User installation still uses User provenance.
    pub(crate) fn with_bundled(
        root: PathBuf,
        state_directory: PathBuf,
        ledger: Ledger,
        bundled: OfficialPins,
    ) -> Self {
        let faults = FaultStore::new(&root);
        Self {
            root,
            state_directory,
            ledger,
            faults,
            bundled,
            recovery: BTreeMap::new(),
        }
    }

    pub(crate) fn fault_store(&self) -> &FaultStore {
        &self.faults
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

    pub(crate) fn install_bundled_package(
        &mut self,
        bytes: &[u8],
        package: Package,
        approval: Approval,
    ) -> Result<Installed, ErrorCode> {
        let pin = self
            .bundled
            .get(&package.manifest.id)
            .ok_or(ErrorCode::Denied)?;
        if package.digest != pin.content
            || package.manifest.version != pin.version
            || ring::digest::digest(&ring::digest::SHA256, bytes).as_ref() != pin.archive
        {
            return Err(ErrorCode::Denied);
        }
        self.install_package(
            bytes,
            package,
            InstallPackageOptions {
                unattended_upgrade: false,
                approval,
                provenance: Provenance::Bundled(&self.bundled),
                github: None,
                expected: None,
            },
            |_| Err(ErrorCode::StaleHandle),
        )
    }

    pub(crate) fn bundled_pins(&self) -> &OfficialPins {
        &self.bundled
    }

    fn lock_installation(&self) -> Result<std::fs::File, ErrorCode> {
        iris_core::fs_util::lock_file_with_timeout(
            &self.root.join("install.lock"),
            INSTALL_LOCK_TIMEOUT,
        )
        .map_err(|e| {
            if e.kind() == std::io::ErrorKind::WouldBlock {
                ErrorCode::Backpressure
            } else {
                ErrorCode::IoError
            }
        })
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
        self.bundled.contains_key(id) || iris_api::is_reserved_official_id(id)
    }

    /// Call under install.lock, while the verified record can still authorize
    /// the last init. A replacement or archive may no longer carry its digest.
    fn recover_init_state(&self, current: &Installed) -> Result<(), ErrorCode> {
        crate::storage::Storage::recover_staged_file(
            &self.state_directory,
            &current.installation_id,
            current.digest,
            current.commit_state == UpdateCommitState::Confirmed,
        )
    }

    pub(crate) fn archived(&self, id: &str) -> Result<Option<ArchivedIdentity>, ErrorCode> {
        if !iris_api::is_valid_id(id) {
            return Err(ErrorCode::InvalidArgument);
        }
        let path = self.root.join("archived").join(format!("{id}.json"));
        let Some(bytes) = crate::storage::read_state_bytes(&path, MESSAGE_LIMIT)? else {
            return Ok(None);
        };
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
        let _lock = self.lock_installation()?;
        // Keep the verified record as the retry handle until every requested
        // operation has succeeded. Never delete a replacement installation.
        let state = self.installation_state(id)?;
        let current = state.current.ok_or(ErrorCode::StaleHandle)?;
        if &current != expected {
            return Err(ErrorCode::StaleHandle);
        }
        let archived = state.archived;
        let archived_path = self.root.join("archived").join(format!("{id}.json"));
        if keep_identity {
            self.recover_init_state(&current)?;
            if archived.is_none() {
                let marker = ArchivedIdentity {
                    plugin_id: current.plugin_id,
                    installation_id: current.installation_id,
                    digest: current.digest,
                };
                let json = serde_json::to_vec(&marker).map_err(|_| ErrorCode::Internal)?;
                iris_core::fs_util::atomic_write_private(&archived_path, &json)
                    .map_err(|_| ErrorCode::IoError)?;
            }
        } else {
            remove_data(&current.installation_id)?;
            self.faults.remove_installation(&current.installation_id)?;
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
        self.install_package(
            bytes,
            package,
            InstallPackageOptions {
                unattended_upgrade: false,
                approval,
                provenance,
                github,
                expected,
            },
            remove_data,
        )
    }

    fn install_package(
        &self,
        bytes: &[u8],
        package: Package,
        options: InstallPackageOptions<'_>,
        remove_data: impl FnOnce(&str) -> Result<(), ErrorCode>,
    ) -> Result<Installed, ErrorCode> {
        let InstallPackageOptions {
            unattended_upgrade,
            approval,
            provenance,
            github,
            expected,
        } = options;
        if github.as_ref().is_some_and(|gh| !gh.validate()) {
            return Err(ErrorCode::InvalidArgument);
        }
        if github.is_some() && self.is_bundled(&package.manifest.id) {
            return Err(ErrorCode::Denied);
        }
        validate_approval(&package.manifest, &approval)?;
        if package.digest != approval.digest {
            return Err(ErrorCode::Denied);
        }
        let _lock = self.lock_installation()?;
        let state = self.installation_state(&package.manifest.id)?;
        if expected.is_some_and(|prior| prior != state) {
            return Err(ErrorCode::StaleHandle);
        }
        let keep_identity = approval.previous.is_some();
        let (installation_id, obsolete) = match (approval.previous, state.identity()) {
            (Some((identity, digest)), Some((id, prior_digest)))
                if identity == id && digest == prior_digest =>
            {
                (identity, None)
            }
            (Some(_), _) => return Err(ErrorCode::StaleHandle),
            (None, prior) => (random_identity()?, prior.map(|(id, _)| id)),
        };
        // Recheck under the installation lock after compilation. An explicit
        // review may install a suspended build but cannot authorize execution.
        let suspended = keep_identity
            && !self.is_bundled(&package.manifest.id)
            && self.suspended(&installation_id, package.digest)?;
        if unattended_upgrade && suspended {
            return Err(ErrorCode::Cancelled);
        }
        let object = format!(
            "{}-{}.irisplugin",
            installation_id,
            crate::hex_encode(&package.digest)
        );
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
        // First use is relative to the last confirmed object, even across
        // multiple untried versions. Returning to those exact verified bytes
        // must not create a pending candidate whose fallback is itself.
        let previous_good = state
            .current
            .as_ref()
            .filter(|_| keep_identity)
            .and_then(|prior| {
                if prior.commit_state == UpdateCommitState::Confirmed {
                    Some(Box::new(PreviousGoodRecord {
                        digest: prior.digest,
                        object: prior.object.clone(),
                        grants: prior.grants.clone(),
                        network: prior.network.clone(),
                        local_files: prior.local_files.clone(),
                        subtitle_transfer: prior.subtitle_transfer.clone(),
                        github: prior.github.clone(),
                    }))
                } else {
                    prior.previous_good.clone()
                }
            });
        // An archived identity carries data but no confirmed executable.
        let (commit_state, previous_good) = if !keep_identity
            || package.wasm().is_none()
            || previous_good
                .as_ref()
                .is_some_and(|good| good.digest == package.digest)
        {
            (UpdateCommitState::Confirmed, None)
        } else {
            (UpdateCommitState::PendingFirstUse, previous_good)
        };
        let record = Installed {
            plugin_id: package.manifest.id,
            installation_id,
            digest: package.digest,
            object,
            grants: approval.grants,
            network: approval.network,
            local_files: approval.local_files,
            subtitle_transfer: approval.subtitle_transfer,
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
            // Resolve the prior identity only after syncing the new package
            // and record. A staging failure must leave a live init untouched.
            let mut cleanup = Some(|| {
                self.faults.allow_installation(&record.installation_id);
                // The approval starts a new first-use attempt, not a new
                // installation identity. It cannot clear a version suspension.
                if suspended
                    && record.commit_state == UpdateCommitState::PendingFirstUse
                    && record.previous_good.is_some()
                {
                    self.faults
                        .begin_reviewed_attempt(&record.installation_id, record.digest)?;
                }
                match (obsolete, &state.current) {
                    (Some(id), _) => {
                        remove_data(id)?;
                        self.faults.remove_installation(id)
                    }
                    (None, Some(current)) if current.digest != record.digest => {
                        self.recover_init_state(current)
                    }
                    _ => Ok(()),
                }
            });
            let mut cleanup_error = None;
            iris_core::fs_util::atomic_write_private_checked(&record_path, &json, || {
                if let Some(cleanup) = cleanup.take()
                    && let Err(error) = cleanup()
                {
                    cleanup_error = Some(error);
                    return Err(std::io::Error::other("plugin state transition failed"));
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
        if let Some(prior) = &state.current {
            // A superseding update may still reference the last confirmed archive.
            // Retire only objects unreachable from the newly committed record.
            let retained = [
                record.object.as_str(),
                record
                    .previous_good
                    .as_ref()
                    .map(|p| p.object.as_str())
                    .unwrap_or_default(),
            ];
            let obsolete = [
                prior.object.as_str(),
                prior
                    .previous_good
                    .as_ref()
                    .map(|p| p.object.as_str())
                    .unwrap_or_default(),
            ];
            for object in obsolete {
                if !object.is_empty() && !retained.contains(&object) {
                    let _ = std::fs::remove_file(objects.join(object));
                }
            }
        }
        Ok(record)
    }

    fn write_record(&self, current: &Installed) -> Result<(), ErrorCode> {
        let json = serde_json::to_vec(current).map_err(|_| ErrorCode::Internal)?;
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
        .map_err(|_| ErrorCode::IoError)
    }

    pub(crate) fn prepare_manual_retry(
        &self,
        expected: &Installed,
        version: Option<&str>,
    ) -> Result<Installed, ErrorCode> {
        let _lock = self.lock_installation()?;
        let current = self
            .record(&expected.plugin_id)?
            .ok_or(ErrorCode::StaleHandle)?;
        if !current.same_security_binding(expected) || current.commit_state != expected.commit_state
        {
            return Err(ErrorCode::StaleHandle);
        }
        self.faults
            .prepare_manual_retry(&current.installation_id, version, current.digest)?;
        Ok(current)
    }

    /// Promotes a `PendingFirstUse` update to `Confirmed` after its first
    /// successful Wasm initialization and removes the retired `previous_good` archive.
    pub(crate) fn confirm_update(&self, expected: &Installed) -> Result<Installed, ErrorCode> {
        let _lock = self.lock_installation()?;
        let mut current = self
            .record(&expected.plugin_id)?
            .ok_or(ErrorCode::StaleHandle)?;
        if !current.same_security_binding(expected) {
            return Err(ErrorCode::StaleHandle);
        }
        if current.commit_state == UpdateCommitState::Confirmed {
            return Ok(current);
        }
        if self.suspended(&current.installation_id, current.digest)? {
            return Err(ErrorCode::Denied);
        }
        let retired = current.mark_confirmed();
        self.write_record(&current)?;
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
        let _lock = self.lock_installation()?;
        let current = self
            .record(&expected.plugin_id)?
            .ok_or(ErrorCode::StaleHandle)?;
        if !current.same_security_binding(expected) {
            return Err(ErrorCode::StaleHandle);
        }
        if current.commit_state != UpdateCommitState::PendingFirstUse {
            return Ok(None);
        }
        self.rollback_locked(&current)
    }

    fn rollback_locked(&self, current: &Installed) -> Result<Option<Installed>, ErrorCode> {
        // A late failure notification must never discard another update's writes.
        self.recover_init_state(current)?;
        let Some(prev) = current.previous_good.as_deref() else {
            return Ok(None);
        };
        let expected_obj = format!(
            "{}-{}.irisplugin",
            current.installation_id,
            crate::hex_encode(&prev.digest)
        );
        if prev.object != expected_obj {
            return Ok(None);
        }
        let objects = self.root.join("objects");
        if iris_api::is_reserved_official_id(&current.plugin_id)
            && !self.candidate_suspended(&current.plugin_id, &current.installation_id)?
        {
            return Ok(None);
        }
        let Ok(prev_pkg) = self.read_verified_object(current, &prev.object, prev.digest) else {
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
        match self.faults.version_state(
            &current.installation_id,
            Some(&prev_pkg.manifest.version),
            prev.digest,
        ) {
            // A trusted official record remains discoverable for explicit
            // retry. Only load() authorizes execution, including after rollback.
            Ok(Some(entry)) if entry.suspended && !self.is_bundled(&current.plugin_id) => {
                return Ok(None);
            }
            Ok(_) => {}
            Err(_) => return Ok(None),
        }
        // Never resurrect permissions that were revoked or dropped in the current installation.
        let safe_grants: BTreeSet<Capability> = prev
            .grants
            .intersection(&current.grants)
            .copied()
            .filter(|cap| prev_pkg.manifest.permissions.contains(cap))
            .collect();
        // Never resurrect network destinations, ports, schemes, public access, or TCP targets
        // that were narrowed or revoked in `current.network`.
        if safe_grants.iter().any(|cap| {
            matches!(
                cap,
                Capability::NetHttp | Capability::NetWs | Capability::NetTcp
            )
        }) && !network_is_subset(&prev.network, &current.network)
        {
            return Ok(None);
        }
        if prev
            .local_files
            .iter()
            .any(|path| !current.local_files.contains(path))
        {
            return Ok(None);
        }
        if (safe_grants.contains(&Capability::SubtitleTranslate)
            || prev.subtitle_transfer.is_some())
            && !crate::url_resolver::subtitle_transfer_is_subset(
                prev.subtitle_transfer.as_ref(),
                current.subtitle_transfer.as_ref(),
            )
        {
            return Ok(None);
        }
        if validate_approval_parts(
            &prev_pkg.manifest,
            &safe_grants,
            &prev.network,
            &prev.local_files,
            &prev.subtitle_transfer,
        )
        .is_err()
        {
            return Ok(None);
        }
        // Release metadata belongs to the recovered bytes. Update preferences
        // belong to the installation, and can change while first use is pending.
        let mut github = prev.github.clone();
        if let (Some(old), Some(active)) = (&mut github, &current.github)
            && old.owner.eq_ignore_ascii_case(&active.owner)
            && old.repo.eq_ignore_ascii_case(&active.repo)
        {
            old.auto_update = active.auto_update;
            old.pinned_tag.clone_from(&active.pinned_tag);
        }
        let restored = Installed {
            plugin_id: current.plugin_id.clone(),
            installation_id: current.installation_id.clone(),
            digest: prev.digest,
            object: prev.object.clone(),
            grants: safe_grants,
            network: prev.network.clone(),
            local_files: prev.local_files.clone(),
            subtitle_transfer: prev.subtitle_transfer.clone(),
            github,
            commit_state: UpdateCommitState::Confirmed,
            previous_good: None,
        };
        self.write_record(&restored)?;
        if current.object != restored.object {
            let _ = std::fs::remove_file(objects.join(&current.object));
        }
        Ok(Some(restored))
    }

    pub(crate) fn root(&self) -> &Path {
        &self.root
    }

    pub(crate) fn record(&self, id: &str) -> Result<Option<Installed>, ErrorCode> {
        Self::read_record_in(&self.root, id, self.is_bundled(id))
    }

    fn read_record_in(
        root: &Path,
        id: &str,
        bundled: bool,
    ) -> Result<Option<Installed>, ErrorCode> {
        if !iris_api::is_valid_id(id) {
            return Err(ErrorCode::InvalidArgument);
        }
        let path = root.join("installed").join(format!("{id}.json"));
        let Some(bytes) = crate::storage::read_state_bytes(&path, MESSAGE_LIMIT)? else {
            return Ok(None);
        };
        let record: Installed = decode(&bytes, MESSAGE_LIMIT).map_err(json_error)?;
        if record.plugin_id != id
            || !valid_identity(&record.installation_id)
            || (record.commit_state == UpdateCommitState::Confirmed
                && record.previous_good.is_some())
            || record.object
                != format!(
                    "{}-{}.irisplugin",
                    record.installation_id,
                    crate::hex_encode(&record.digest)
                )
            || record.previous_good.as_ref().is_some_and(|prev| {
                prev.object
                    != format!(
                        "{}-{}.irisplugin",
                        record.installation_id,
                        crate::hex_encode(&prev.digest)
                    )
                    || prev
                        .github
                        .as_ref()
                        .is_some_and(|gh| !gh.validate() || bundled)
                    || prev.subtitle_transfer.as_ref().is_some_and(|st| {
                        crate::url_resolver::canonicalize_subtitle_transfer_spec(st).is_err()
                    })
            })
            || record
                .github
                .as_ref()
                .is_some_and(|gh| !gh.validate() || bundled)
            || record.subtitle_transfer.as_ref().is_some_and(|st| {
                crate::url_resolver::canonicalize_subtitle_transfer_spec(st).is_err()
            })
        {
            return Err(ErrorCode::InvalidArgument);
        }
        Ok(Some(record))
    }

    pub(crate) fn candidate_suspended(
        &self,
        id: &str,
        installation: &str,
    ) -> Result<bool, ErrorCode> {
        let Some(pin) = self.bundled.get(id) else {
            return Ok(false);
        };
        self.suspended(installation, pin.content)
    }

    fn suspended(&self, installation: &str, digest: [u8; 32]) -> Result<bool, ErrorCode> {
        Ok(self
            .faults
            .version_state(installation, None, digest)?
            .is_some_and(|f| f.suspended))
    }

    /// The current distribution is the only normal trust root. A suspended
    /// candidate may recover exactly the pinned prior archive, never arbitrary
    /// bytes named by previous_good. Recheck both hashes on every load.
    fn read_verified_object(
        &self,
        record: &Installed,
        object: &str,
        digest: [u8; 32],
    ) -> Result<Package, ErrorCode> {
        let id = &record.plugin_id;
        let path = self.root.join("objects").join(object);
        let file = open_regular_nofollow(&path)?;
        let file_len = file.metadata().map_err(|_| ErrorCode::IoError)?.len();
        if file_len > PACKAGE_LIMIT as u64 {
            return Err(ErrorCode::QuotaExceeded);
        }
        let scratch_bytes = file_len
            .saturating_mul(3)
            .saturating_add(128 << 10)
            .min((PACKAGE_LIMIT + super::package::EXPANDED_LIMIT) as u64);
        let _scratch = self.ledger.reserve(
            &record.installation_id,
            &[(Resource::HostBytes, scratch_bytes)],
        )?;
        let bytes = super::package::read_bounded(file, PACKAGE_LIMIT)?;
        if !iris_api::is_reserved_official_id(id) {
            return Package::from_zip(&bytes, Provenance::User);
        }
        if self
            .bundled
            .get(id)
            .is_some_and(|pin| pin.content == digest)
        {
            return Package::from_zip(&bytes, Provenance::Bundled(&self.bundled));
        }
        let pin = self
            .recovery
            .get(&(id.clone(), digest))
            .ok_or(ErrorCode::Denied)?;
        if !self.candidate_suspended(id, &record.installation_id)? {
            return Err(ErrorCode::Denied);
        }
        let pins = BTreeMap::from([(id.clone(), pin.clone())]);
        let package = Package::from_zip(&bytes, Provenance::Bundled(&pins))?;
        if !package
            .manifest
            .check_api_compatibility(iris_api::PLUGIN_API_VERSION)
            .is_compatible()
        {
            return Err(ErrorCode::Unsupported);
        }
        Ok(package)
    }

    pub(crate) fn load(&self, record: &Installed) -> Result<Package, ErrorCode> {
        let package = self.verified_package(record)?;
        if self.suspended(&record.installation_id, record.digest)? {
            return Err(ErrorCode::Denied);
        }
        Ok(package)
    }

    // Discovery can describe a verified but suspended package for manual
    // retry. Only load() authorizes opening a runtime.
    pub(crate) fn verified_package(&self, record: &Installed) -> Result<Package, ErrorCode> {
        let current = self
            .record(&record.plugin_id)?
            .ok_or(ErrorCode::StaleHandle)?;
        // Control::load chooses the storage mode from this snapshot. A queued
        // pending load must never reopen a now-confirmed init as speculative.
        if !current.same_security_binding(record) || current.commit_state != record.commit_state {
            return Err(ErrorCode::StaleHandle);
        }
        // Only confirmed installations may execute a recovery pin. A pending
        // intermediate distribution must first unwind to its previous_good.
        if current.commit_state != UpdateCommitState::Confirmed
            && self
                .bundled
                .get(&current.plugin_id)
                .is_some_and(|p| p.content != current.digest)
        {
            return Err(ErrorCode::Denied);
        }
        let package = self.read_verified_object(&current, &current.object, current.digest)?;
        if package.digest != current.digest || package.manifest.id != current.plugin_id {
            return Err(ErrorCode::Denied);
        }
        validate_approval(
            &package.manifest,
            &Approval {
                digest: current.digest,
                grants: current.grants,
                network: current.network,
                local_files: current.local_files,
                subtitle_transfer: current.subtitle_transfer,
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
        validate_approval_parts(
            manifest,
            &record.grants,
            &record.network,
            &record.local_files,
            &record.subtitle_transfer,
        )?;
        let path = self.root.join("objects").join(&record.object);
        let file = open_regular_nofollow(&path)?;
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

    fn scan_record(&self, id: &str) -> Result<Installed, ErrorCode> {
        let read = || self.record(id)?.ok_or(ErrorCode::StaleHandle);
        let record = read()?;
        // Official recovery is controlled by the distribution's own pin.
        // Community failures may have been persisted just before a crash.
        if self.is_bundled(id)
            || record.commit_state != UpdateCommitState::PendingFirstUse
            || record.previous_good.is_none()
        {
            return Ok(record);
        }
        let _lock = self.lock_installation()?;
        let current = read()?;
        if current.commit_state == UpdateCommitState::PendingFirstUse
            && current.previous_good.is_some()
            && self
                .faults
                .version_state(&current.installation_id, None, current.digest)?
                .is_some_and(|f| {
                    f.suspended && f.consecutive_init_failures >= UPDATE_CANDIDATE_FAILURE_THRESHOLD
                })
            && let Some(restored) = self.rollback_locked(&current)?
        {
            return Ok(restored);
        }
        Ok(current)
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
                let record = self.scan_record(&plugin_id);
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
        let package = self
            .read_verified_object(record, &record.object, record.digest)
            .ok()?;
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
        // A proven prior manifest can establish what was already declared
        // during review, even before the new candidate has ever run.
        if let Some(pin) = self
            .recovery
            .get(&(record.plugin_id.clone(), record.digest))
        {
            let pins = BTreeMap::from([(record.plugin_id.clone(), pin.clone())]);
            let package = Package::read_zip(
                &self.root.join("objects").join(&record.object),
                Provenance::Bundled(&pins),
            )
            .ok()?;
            return Some(package.manifest.permissions.into_iter().collect());
        }
        self.read_manifest(record)
            .map(|m| m.permissions.into_iter().collect())
    }

    pub(crate) fn read_candidate(path: &Path) -> Result<Vec<u8>, ErrorCode> {
        let file = open_regular_nofollow(path)?;
        super::package::read_bounded(file, PACKAGE_LIMIT)
    }

    /// Evaluates whether upgrading `prior` to `next` requires interactive user
    /// review (permission expansion beyond already-declared/granted capabilities,
    /// static network/local-file/subtitle-transfer rule changes, or unreadable prior manifest).
    pub(super) fn evaluate_upgrade_escalation(
        prior: &Installed,
        prior_manifest: Option<&Manifest>,
        next: &Manifest,
    ) -> Result<UpgradeEscalation, ErrorCode> {
        let prior_declared: BTreeSet<Capability> = prior_manifest
            .map(|m| m.permissions.iter().copied().collect())
            .unwrap_or_else(|| prior.grants.clone());
        let new_permissions: Vec<Capability> = next
            .permissions
            .iter()
            .copied()
            .filter(|cap| !prior.grants.contains(cap) && !prior_declared.contains(cap))
            .collect();
        let network_changed = prior.network != next.network;
        let manifest_subtitle_transfer =
            crate::url_resolver::canonicalize_optional_subtitle_transfer(
                next.subtitle_transfer.as_ref(),
            )?;
        let subtitle_transfer_changed = prior.subtitle_transfer != manifest_subtitle_transfer;
        Ok(UpgradeEscalation {
            new_permissions,
            network_changed,
            local_files_changed: prior.local_files != next.local_files,
            subtitle_transfer_changed,
            prior_manifest_unavailable: prior_manifest.is_none(),
        })
    }

    /// Compiles and commits an in-place upgrade that did not escalate capabilities
    /// or static network/local-file/subtitle-transfer declarations, intersecting `prior.grants`
    /// with the new manifest's permissions and pinning `expected` to `prior`.
    pub(super) fn commit_in_place_upgrade(
        &self,
        bytes: &[u8],
        package: Package,
        prior: Installed,
        github: Option<GithubSourceRecord>,
        resources: &crate::services::Resources,
        cancel: &iris_base::rt::CancelToken,
    ) -> Result<Installed, ErrorCode> {
        // Compile and verify Wasm bytecode BEFORE modifying installation state on disk.
        if let Some(wasm) = package.wasm() {
            let _ = resources.engine.compile(wasm, cancel)?;
        }
        if cancel.is_cancelled() {
            return Err(ErrorCode::Cancelled);
        }
        let grants: BTreeSet<Capability> = prior
            .grants
            .iter()
            .copied()
            .filter(|cap| package.manifest.permissions.contains(cap))
            .collect();
        let digest = package.digest;
        let network = prior.network.clone();
        let local_files = prior.local_files.clone();
        let subtitle_transfer = prior.subtitle_transfer.clone();
        let prev_pin = Some((prior.installation_id.clone(), prior.digest));
        self.install_package(
            bytes,
            package,
            InstallPackageOptions {
                unattended_upgrade: true,
                approval: Approval {
                    digest,
                    grants,
                    network,
                    local_files,
                    subtitle_transfer,
                    previous: prev_pin,
                },
                provenance: Provenance::User,
                github,
                expected: Some(InstallationState::active(prior)),
            },
            |_| Err(ErrorCode::StaleHandle),
        )
    }
}

fn validate_approval(manifest: &Manifest, approval: &Approval) -> Result<(), ErrorCode> {
    validate_approval_parts(
        manifest,
        &approval.grants,
        &approval.network,
        &approval.local_files,
        &approval.subtitle_transfer,
    )
}

fn validate_approval_parts(
    manifest: &Manifest,
    grants: &BTreeSet<Capability>,
    network: &NetworkDeclaration,
    local_files: &[String],
    subtitle_transfer: &Option<SubtitleTransferSpec>,
) -> Result<(), ErrorCode> {
    let expected_transfer = crate::url_resolver::canonicalize_optional_subtitle_transfer(
        manifest.subtitle_transfer.as_ref(),
    )?;
    if grants.iter().any(|cap| !manifest.permissions.contains(cap))
        || *network != manifest.network
        || local_files != manifest.local_files
        || *subtitle_transfer != expected_transfer
        || (grants.contains(&Capability::SubtitleTranslate) && subtitle_transfer.is_none())
    {
        return Err(ErrorCode::Denied);
    }
    Ok(())
}

fn host_rule_covers(superset: &str, subset: &str) -> bool {
    if superset == subset {
        return true;
    }
    if let Some(sup_base) = superset.strip_prefix("*.") {
        if let Some(sub_base) = subset.strip_prefix("*.") {
            sub_base == sup_base || crate::url_resolver::matches_host(superset, sub_base)
        } else {
            crate::url_resolver::matches_host(superset, subset)
        }
    } else {
        false
    }
}

/// Returns `true` iff every destination/scheme/port/public/TCP target permitted by `prev`
/// is also permitted by `current` (so rolling back never widens network authority).
pub(crate) fn network_is_subset(prev: &NetworkDeclaration, current: &NetworkDeclaration) -> bool {
    let mut prev = prev.clone();
    let mut current = current.clone();
    if crate::url_resolver::validate_declaration(&mut prev).is_err()
        || crate::url_resolver::validate_declaration(&mut current).is_err()
    {
        return false;
    }
    if prev.net_public {
        if !current.net_public {
            return false;
        }
        if prev
            .public_ports
            .iter()
            .any(|p| !matches!(p, 80 | 443) && !current.public_ports.contains(p))
        {
            return false;
        }
    }
    for prev_rule in &prev.net_hosts {
        let public_host = crate::url_resolver::is_public_host_str(&prev_rule.host);
        for scheme in &prev_rule.schemes {
            for &port in &prev_rule.ports {
                let covered_by_public = current.net_public
                    && public_host
                    && (matches!(port, 80 | 443) || current.public_ports.contains(&port));
                let covered_by_host = current.net_hosts.iter().any(|cur_rule| {
                    host_rule_covers(&cur_rule.host, &prev_rule.host)
                        && cur_rule.schemes.contains(scheme)
                        && cur_rule.ports.contains(&port)
                });
                if !covered_by_public && !covered_by_host {
                    return false;
                }
            }
        }
    }
    for prev_rule in &prev.tcp_targets {
        for scheme in &prev_rule.schemes {
            for &port in &prev_rule.ports {
                let covered = current.tcp_targets.iter().any(|cur_rule| {
                    cur_rule.host == prev_rule.host
                        && cur_rule.schemes.contains(scheme)
                        && cur_rule.ports.contains(&port)
                });
                if !covered {
                    return false;
                }
            }
        }
    }
    true
}

#[cfg(test)]
mod tests;
