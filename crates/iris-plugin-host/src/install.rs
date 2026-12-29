//! Offline package review and publication. Archives are immutable, never extracted
//! or executed. The profile's one writer changes a small selection record last.
//! Installation grants no capability and creates no enabled session.
mod archive;
mod store;

use crate::manifest::ManifestError;
use iris_api::v2::Manifest;
use iris_base::fs_util::FileStamp;
use ring::digest::{SHA256, digest};
use serde::{Deserialize, Serialize};
use std::{fmt, io, path::PathBuf, sync::Arc, time::SystemTime};

pub use store::InstallStore;
pub(crate) use store::read_local;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InstallError {
    ReadOnly,
    UnsafePath,
    Limit,
    Archive,
    Manifest(ManifestError),
    Asset,
    Untrusted,
    Expired,
    Revoked,
    SourceChanged,
    Pinned,
    Conflict,
    Stale,
    NoRollback,
    CorruptRecord,
    Io(io::ErrorKind),
}

impl From<io::Error> for InstallError {
    fn from(error: io::Error) -> Self {
        Self::Io(error.kind())
    }
}

impl fmt::Display for InstallError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // No archive names, external paths, raw manifest values or credentials.
        write!(f, "offline plugin installation: {self:?}")
    }
}

impl std::error::Error for InstallError {}

/// A static inspection is suitable for a preview, never for registration.
pub fn inspect_archive(bytes: &[u8]) -> Result<Manifest, InstallError> {
    archive::inspect(bytes).map(|(manifest, _)| manifest)
}

/// Opaque publisher and repository identities supplied by the release authority,
/// not an author label, download URL or a token from the package.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VerifiedSource {
    pub publisher: String,
    pub repository: String,
    pub official: bool,
}

impl VerifiedSource {
    fn valid(&self) -> bool {
        [&self.publisher, &self.repository].iter().all(|s| {
            !s.trim().is_empty()
                && s.trim() == s.as_str()
                && iris_api::validate_single_line(s, 512).is_ok()
        })
    }
}

/// Result of independently verifying the publisher's release material. This is
/// an in-process value, not a second signature format or a cached authorization.
#[derive(Clone)]
pub struct VerifiedRelease {
    pub source: VerifiedSource,
    pub plugin_id: String,
    pub version: String,
    pub sha256: [u8; 32],
    pub valid_until: SystemTime,
}

/// Supplied by the trusted application, outside the archive. Verify the signed
/// release and its host requirements offline. Consult current publisher, source
/// and version revocations on every call, including recovery. Unknown or stale
/// authority must fail. The installer deliberately has no permissive fallback.
pub trait ReleaseVerifier {
    fn verify(&self, id: &str, version: &str) -> Result<VerifiedRelease, InstallError>;
}

pub(crate) fn verified_release(
    trust: &impl ReleaseVerifier,
    id: &str,
    version: &str,
    sha256: [u8; 32],
) -> Result<VerifiedRelease, InstallError> {
    let release = trust.verify(id, version)?;
    if release.valid_until <= SystemTime::now() {
        return Err(InstallError::Expired);
    }
    if release.plugin_id != id
        || release.version != version
        || release.sha256 != sha256
        || !release.source.valid()
        || (iris_api::is_reserved_official_id(id) && !release.source.official)
    {
        return Err(InstallError::Untrusted);
    }
    Ok(release)
}

struct Package {
    bytes: Vec<u8>,
    manifest: Manifest,
    raw_manifest: Vec<u8>,
    sha256: [u8; 32],
    source: VerifiedSource,
}

impl Package {
    fn check(bytes: Vec<u8>, trust: &impl ReleaseVerifier) -> Result<Self, InstallError> {
        let (manifest, raw_manifest) = archive::inspect(&bytes)?;
        let sha256 = digest(&SHA256, &bytes)
            .as_ref()
            .try_into()
            .expect("SHA-256 digest");
        let source = verified_release(trust, &manifest.id, &manifest.version, sha256)?.source;
        Ok(Self {
            bytes,
            manifest,
            raw_manifest,
            sha256,
            source,
        })
    }

    fn recheck(&self, trust: &impl ReleaseVerifier) -> Result<(), InstallError> {
        let release = verified_release(
            trust,
            &self.manifest.id,
            &self.manifest.version,
            self.sha256,
        )?;
        if release.source != self.source {
            return Err(InstallError::SourceChanged);
        }
        Ok(())
    }
}

/// Review and confirmation are separate operations. Dropping a review refuses
/// the installation and writes nothing, including no lock or temporary file.
pub struct InstallReview {
    package: Package,
    owner: Arc<()>,
    input: PathBuf,
    input_stamp: FileStamp,
    record_stamp: Option<FileStamp>,
    prior_version: Option<String>,
}

impl InstallReview {
    pub fn manifest(&self) -> &Manifest {
        &self.package.manifest
    }
    pub fn source(&self) -> &VerifiedSource {
        &self.package.source
    }
    pub fn sha256(&self) -> [u8; 32] {
        self.package.sha256
    }
    pub fn size(&self) -> usize {
        self.package.bytes.len()
    }
    pub fn prior_version(&self) -> Option<&str> {
        self.prior_version.as_deref()
    }
    pub(crate) fn matches_prior(&self, expected: Option<&SelectedRelease>) -> bool {
        expected.is_none_or(|prior| Arc::ptr_eq(&self.owner, &prior.owner))
            && self.record_stamp == expected.map(|prior| prior.record_stamp)
    }
    pub(crate) fn replaces(&self, prior: &InstalledPackage) -> bool {
        self.manifest().id == prior.manifest().id
            && Arc::ptr_eq(&self.owner, &prior.owner)
            && self.record_stamp == Some(prior.record_stamp)
    }
}

/// A selection record for display and pin changes only. It remains readable
/// if the archive was revoked or damaged and conveys no right to use it.
pub struct SelectedRelease {
    id: String,
    version: String,
    source: VerifiedSource,
    sha256: [u8; 32],
    pinned: bool,
    owner: Arc<()>,
    record_stamp: FileStamp,
}

impl SelectedRelease {
    pub fn id(&self) -> &str {
        &self.id
    }
    pub fn version(&self) -> &str {
        &self.version
    }
    pub fn source(&self) -> &VerifiedSource {
        &self.source
    }
    pub fn sha256(&self) -> [u8; 32] {
        self.sha256
    }
    pub fn pinned(&self) -> bool {
        self.pinned
    }
}

/// Immutable bytes from the exact reviewed release. The declaration index can
/// register this package, but enabling it and granting access remain separate.
pub struct InstalledPackage {
    package: Package,
    owner: Arc<()>,
    record_stamp: FileStamp,
    pinned: bool,
}

impl InstalledPackage {
    pub fn manifest(&self) -> &Manifest {
        &self.package.manifest
    }
    pub fn manifest_bytes(&self) -> &[u8] {
        &self.package.raw_manifest
    }
    pub fn archive_bytes(&self) -> &[u8] {
        &self.package.bytes
    }
    pub fn source(&self) -> &VerifiedSource {
        &self.package.source
    }
    pub fn sha256(&self) -> [u8; 32] {
        self.package.sha256
    }
    pub fn pinned(&self) -> bool {
        self.pinned
    }
}
