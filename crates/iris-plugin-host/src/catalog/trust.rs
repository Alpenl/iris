//! Explicit in-process approvals for community and player-distributed packages. The existing author
//! SHA256SUMS is authenticated byte-for-byte, without a new on-disk envelope.
//! No update signing key, package-provided key or writable index is trusted.
use super::{Revocations, release};
use crate::{
    install::{
        InstallError, InstallReview, InstalledPackage, ReleaseVerifier, VerifiedRelease,
        VerifiedSource, read_local,
    },
    manifest::{ManifestIndex, Registration},
    session::Session,
};
use iris_base::{fs_util::FileStamp, text::hex_encode};
use ring::{
    digest::{SHA256, digest},
    signature::{ED25519, UnparsedPublicKey},
};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{Arc, PoisonError, RwLock},
    time::SystemTime,
};

/// A decision from an independent, trusted authority for this profile. The
/// caller owns the key-to-repository binding, host and data compatibility,
/// permitted lifetime, and the approval for exactly one archive. Never derive
/// these fields from directory hints, an untrusted key file or the archive.
#[derive(Clone)]
pub struct LocalApproval {
    pub public_key: [u8; 32],
    pub repository: String,
    pub plugin_id: String,
    pub version: String,
    pub sha256: [u8; 32],
    pub host_version: String,
    pub approved_at: SystemTime,
    pub valid_until: SystemTime,
    pub allow_rollback: bool,
}

#[derive(PartialEq, Eq)]
enum Approval {
    Author,
    Distribution(Vec<iris_api::v2::PluginDependency>),
}

struct Record {
    release: VerifiedRelease,
    approval: Approval,
    approved_at: SystemTime,
    allow_rollback: bool,
}

impl Record {
    fn verify_signature(
        &self,
        key: &[u8; 32],
        sums: &[u8],
        signature: &[u8],
    ) -> Result<(), InstallError> {
        if sums.len() > release::SUMS_LIMIT || signature.len() != 64 {
            return Err(InstallError::Untrusted);
        }
        UnparsedPublicKey::new(&ED25519, key)
            .verify(sums, signature)
            .map_err(|_| InstallError::Untrusted)?;
        let asset = release::asset(&self.release.plugin_id, sums).ok_or(InstallError::Untrusted)?;
        if asset.version.to_string() != self.release.version || asset.sha256 != self.release.sha256
        {
            return Err(InstallError::Untrusted);
        }
        Ok(())
    }
}

#[derive(Default)]
struct Records {
    approvals: BTreeMap<String, BTreeMap<String, Record>>,
    revoked: Revocations,
    revocations_path: Option<PathBuf>,
    revocations_unavailable: bool,
}

impl Records {
    fn check(&self, record: &Record) -> Result<(), InstallError> {
        let release = &record.release;
        if self
            .revoked
            .version_blocked(&release.plugin_id, &release.version)
            || self.revoked.source_blocked(&release.source)
        {
            return Err(InstallError::Revoked);
        }
        if self.revocations_unavailable {
            return Err(InstallError::Untrusted);
        }
        let now = SystemTime::now();
        if now < record.approved_at || now >= release.valid_until {
            return Err(InstallError::Expired);
        }
        Ok(())
    }

    fn lookup(&self, id: &str, version: &str) -> Result<&Record, InstallError> {
        if self.revoked.version_blocked(id, version) {
            return Err(InstallError::Revoked);
        }
        let lower;
        let key = if id.bytes().any(|b| b.is_ascii_uppercase()) {
            lower = id.to_ascii_lowercase();
            lower.as_str()
        } else {
            id
        };
        let record = self
            .approvals
            .get(key)
            .and_then(|versions| versions.get(version))
            .filter(|record| record.release.plugin_id == id)
            .ok_or(InstallError::Untrusted)?;
        self.check(record)?;
        Ok(record)
    }
}

/// Starts empty. All clones share approvals and revocations, including any
/// outstanding background scans. Restore trusted revocations before approvals
/// at startup. The caller must not replace this state from a catalog snapshot.
#[derive(Clone, Default)]
pub struct LocalTrust(Arc<RwLock<Records>>);

impl LocalTrust {
    /// The detached Ed25519 signature covers the exact unmodified checksum
    /// document. It authenticates no repository, host or policy on its own.
    pub fn approve(
        &self,
        scope: LocalApproval,
        sums: &[u8],
        signature: &[u8],
    ) -> Result<(), InstallError> {
        let key = scope.public_key;
        let record = self.pending(scope, Approval::Author)?;
        record.verify_signature(&key, sums, signature)?;
        self.publish(record)
    }

    /// Authenticate only the author's two fixed files. The application supplies
    /// the independent decision for this profile. No key, policy or approval
    /// file from the release directory can establish trust. The selected archive
    /// still needs its own InstallStore review and confirmation.
    pub fn approve_local(
        &self,
        scope: LocalApproval,
        directory: &Path,
    ) -> Result<(), InstallError> {
        let key = scope.public_key;
        let record = self.pending(scope, Approval::Author)?;
        let sums_path = directory.join("SHA256SUMS");
        let signature_path = directory.join("SHA256SUMS.sig");
        let (sums, sums_stamp) = read_local(&sums_path, release::SUMS_LIMIT)?;
        let (signature, signature_stamp) = read_local(&signature_path, 64)?;
        record.verify_signature(&key, &sums, &signature)?;
        FileStamp::verify(&sums_path, Some(&sums_stamp)).map_err(|_| InstallError::Stale)?;
        FileStamp::verify(&signature_path, Some(&signature_stamp))
            .map_err(|_| InstallError::Stale)?;
        self.publish(record)
    }

    fn pending(&self, scope: LocalApproval, approval: Approval) -> Result<Record, InstallError> {
        let official = matches!(approval, Approval::Distribution(_));
        if !iris_api::is_valid_id(&scope.plugin_id)
            || iris_api::is_reserved_official_id(&scope.plugin_id) != official
            || !release::repository(&scope.repository)
            || scope.host_version != env!("CARGO_PKG_VERSION")
            || release::version(&scope.version).is_none()
        {
            return Err(InstallError::Untrusted);
        }
        let source = VerifiedSource {
            publisher: hex_encode(digest(&SHA256, &scope.public_key).as_ref()),
            repository: scope.repository.to_ascii_lowercase(),
            official,
        };
        let record = Record {
            approval,
            release: VerifiedRelease {
                source,
                plugin_id: scope.plugin_id,
                version: scope.version,
                sha256: scope.sha256,
                valid_until: scope.valid_until,
            },
            approved_at: scope.approved_at,
            allow_rollback: scope.allow_rollback,
        };
        self.0
            .read()
            .map_err(|_| InstallError::Untrusted)?
            .check(&record)?;
        Ok(record)
    }

    fn publish(&self, record: Record) -> Result<(), InstallError> {
        let mut state = self.0.write().map_err(|_| InstallError::Untrusted)?;
        state.check(&record)?;
        let release = &record.release;
        let versions = state
            .approvals
            .entry(release.plugin_id.to_ascii_lowercase())
            .or_default();
        if let Some(first) = versions.values().next()
            && (first.release.plugin_id != release.plugin_id
                || first.release.source != release.source)
        {
            return Err(InstallError::SourceChanged);
        }
        if let Some(prior) = versions.get(&release.version) {
            if prior.release.sha256 != release.sha256 || prior.approval != record.approval {
                return Err(InstallError::Conflict);
            }
            if record.approved_at < prior.approved_at
                || (record.approved_at == prior.approved_at
                    && (record.allow_rollback != prior.allow_rollback
                        || release.valid_until != prior.release.valid_until))
            {
                return Err(InstallError::Stale);
            }
        }
        versions.insert(release.version.clone(), record);
        Ok(())
    }

    pub fn approved_at(&self, id: &str, version: &str) -> Result<SystemTime, InstallError> {
        let state = self.0.read().map_err(|_| InstallError::Untrusted)?;
        Ok(state.lookup(id, version)?.approved_at)
    }

    /// The displayed decision and deadline must belong to the reviewed bytes
    /// and publisher. Resolve both under one lock and recheck on confirmation.
    pub fn review_window(
        &self,
        review: &InstallReview,
    ) -> Result<(SystemTime, SystemTime), InstallError> {
        let state = self.0.read().map_err(|_| InstallError::Untrusted)?;
        let manifest = review.manifest();
        let record = state.lookup(&manifest.id, &manifest.version)?;
        if &record.release.source != review.source() {
            return Err(InstallError::SourceChanged);
        }
        if record.release.sha256 != review.sha256() {
            return Err(InstallError::Untrusted);
        }
        Ok((record.approved_at, record.release.valid_until))
    }

    pub fn revoke_version(&self, id: &str, version: &str) {
        self.0
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .revoked
            .revoke_version(id, version);
    }
    pub fn revoke_repository(&self, repository: &str) {
        self.0
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .revoked
            .revoke_repository(repository);
    }
    pub fn revoke_publisher(&self, publisher: &str) {
        self.0
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .revoked
            .revoke_publisher(publisher);
    }

    pub fn stop_revoked(
        &self,
        package: &InstalledPackage,
        owner: &Registration,
        index: &mut ManifestIndex,
        sessions: &mut [Session],
    ) -> bool {
        // Worker cancellation can synchronously invoke callbacks. Do not
        // keep a trust lock across code that may report further revocations.
        let blocked = self.0.read().map_or(true, |records| {
            records.revocations_unavailable || records.revoked.blocks(package)
        });
        blocked && Revocations::retire(package, owner, index, sessions)
    }
}

impl ReleaseVerifier for LocalTrust {
    fn verify(&self, id: &str, version: &str) -> Result<VerifiedRelease, InstallError> {
        let state = self.0.read().map_err(|_| InstallError::Untrusted)?;
        Ok(state.lookup(id, version)?.release.clone())
    }

    fn verify_manifest(
        &self,
        manifest: &iris_api::v2::Manifest,
    ) -> Result<VerifiedRelease, InstallError> {
        let state = self.0.read().map_err(|_| InstallError::Untrusted)?;
        let record = state.lookup(&manifest.id, &manifest.version)?;
        if let Approval::Distribution(dependencies) = &record.approval
            && *dependencies != manifest.dependencies
        {
            return Err(InstallError::Untrusted);
        }
        Ok(record.release.clone())
    }

    fn check_rollback(&self, id: &str, version: &str) -> Result<(), InstallError> {
        let state = self.0.read().map_err(|_| InstallError::Untrusted)?;
        if !state.lookup(id, version)?.allow_rollback {
            return Err(InstallError::NoRollback);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;

mod distribution;
mod persistence;
