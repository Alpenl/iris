//! Apply previously authenticated revocations independently of directory updates.
use crate::{
    install::{InstallError, InstalledPackage, ReleaseVerifier, VerifiedRelease, VerifiedSource},
    manifest::{ManifestIndex, Registration},
    session::Session,
};
use std::collections::{BTreeMap, BTreeSet};

/// A process-local, append-only view of the application's trusted revocation
/// records. Rebuild it from those records on startup, never from a catalog.
#[derive(Default)]
pub struct Revocations {
    publishers: BTreeSet<String>,
    repositories: BTreeSet<String>,
    versions: BTreeMap<String, BTreeSet<String>>,
}

impl Revocations {
    pub fn revoke_publisher(&mut self, publisher: &str) {
        self.publishers.insert(publisher.to_owned());
    }
    pub fn revoke_repository(&mut self, repository: &str) {
        self.repositories.insert(repository.to_ascii_lowercase());
    }
    pub fn revoke_version(&mut self, id: &str, version: &str) {
        self.versions
            .entry(id.to_ascii_lowercase())
            .or_default()
            .insert(version.to_owned());
    }

    pub(super) fn version_blocked(&self, id: &str, version: &str) -> bool {
        self.versions
            .get(&id.to_ascii_lowercase())
            .is_some_and(|versions| versions.contains(version))
    }
    pub(super) fn source_blocked(&self, source: &VerifiedSource) -> bool {
        self.publishers.contains(&source.publisher)
            || self
                .repositories
                .contains(&source.repository.to_ascii_lowercase())
    }

    /// Wrap every preview, installation, reload and rollback. A positive
    /// response from older offline material cannot clear a newer revocation.
    pub fn enforce<'a, V: ReleaseVerifier>(&'a self, trust: &'a V) -> impl ReleaseVerifier + 'a {
        Checked {
            revoked: self,
            trust,
        }
    }

    /// Called by the profile owner on receiving a revocation. Cancel all
    /// workers and grants for this registration before removing its index
    /// entry. Never delete the selection, the archive, or user work.
    pub fn stop_revoked(
        &self,
        package: &InstalledPackage,
        owner: &Registration,
        index: &mut ManifestIndex,
        sessions: &mut [Session],
    ) -> bool {
        self.blocks(package) && Self::retire(package, owner, index, sessions)
    }

    pub(super) fn blocks(&self, package: &InstalledPackage) -> bool {
        self.version_blocked(&package.manifest().id, &package.manifest().version)
            || self.source_blocked(package.source())
    }

    pub(super) fn retire(
        package: &InstalledPackage,
        owner: &Registration,
        index: &mut ManifestIndex,
        sessions: &mut [Session],
    ) -> bool {
        let manifest = package.manifest();
        if index.get(owner).is_none_or(|registered| {
            registered.id != manifest.id || registered.version != manifest.version
        }) {
            return false;
        }
        for session in sessions.iter_mut().filter(|s| s.is_enabled(owner)) {
            session.disable();
        }
        index.remove(owner)
    }
}

struct Checked<'a, V> {
    revoked: &'a Revocations,
    trust: &'a V,
}

impl<V: ReleaseVerifier> ReleaseVerifier for Checked<'_, V> {
    fn verify(&self, id: &str, version: &str) -> Result<VerifiedRelease, InstallError> {
        if self.revoked.version_blocked(id, version) {
            return Err(InstallError::Revoked);
        }
        let release = self.trust.verify(id, version)?;
        if self.revoked.source_blocked(&release.source) {
            return Err(InstallError::Revoked);
        }
        Ok(release)
    }

    fn check_rollback(&self, id: &str, version: &str) -> Result<(), InstallError> {
        self.verify(id, version)?;
        self.trust.check_rollback(id, version)
    }
}
