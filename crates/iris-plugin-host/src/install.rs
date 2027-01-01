//! Offline package review and publication. Archives are immutable, never extracted
//! or executed. The profile's one writer changes a small selection record last.
//! Installation grants no capability and creates no enabled session.
mod archive;
mod bundled;
mod store;

use crate::manifest::{
    Installation, ManifestError, ManifestIndex, Registration, manifest_fingerprint,
};
use iris_api::v2::{ErrorCode, Manifest};
use iris_base::fs_util::FileStamp;
use iris_script::CompiledModule;
use ring::digest::{SHA256, digest};
use serde::{Deserialize, Serialize};
use std::{
    fmt, io,
    path::PathBuf,
    sync::{Arc, OnceLock},
    time::SystemTime,
};

pub(crate) use archive::read_zip_entry_exact;
pub(crate) use bundled::inspect_bundled_archive;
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
    archive::inspect(bytes).map(|checked| checked.manifest)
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

    /// Existing verifiers check data compatibility as part of verify. A
    /// narrower authority may additionally require recovery-specific consent.
    fn check_rollback(&self, id: &str, version: &str) -> Result<(), InstallError> {
        self.verify(id, version).map(drop)
    }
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

fn verify_source_release(
    trust: &impl ReleaseVerifier,
    id: &str,
    version: &str,
    sha256: [u8; 32],
    expected_source: &VerifiedSource,
) -> Result<(), InstallError> {
    if &verified_release(trust, id, version, sha256)?.source != expected_source {
        return Err(InstallError::SourceChanged);
    }
    Ok(())
}

struct Package {
    bytes: Vec<u8>,
    manifest: Manifest,
    raw_manifest: Vec<u8>,
    workspace: Option<Box<crate::WorkbenchViewDoc>>,
    compiled_script: Option<(CompiledModule, usize)>,
    manifest_fingerprint: OnceLock<Result<[u8; 32], ErrorCode>>,
    sha256: [u8; 32],
    source: VerifiedSource,
}

impl Package {
    fn check(
        bytes: Vec<u8>,
        trust: &impl ReleaseVerifier,
        expected: Option<[u8; 32]>,
    ) -> Result<Self, InstallError> {
        let sha256 = digest(&SHA256, &bytes)
            .as_ref()
            .try_into()
            .expect("SHA-256 digest");
        if expected.is_some_and(|approved| approved != sha256) {
            return Err(InstallError::Untrusted);
        }
        let archive::Inspected {
            manifest,
            raw_manifest,
            workspace,
            compiled_script,
        } = archive::inspect(&bytes)?;
        let source = verified_release(trust, &manifest.id, &manifest.version, sha256)?.source;
        Ok(Self {
            bytes,
            manifest,
            raw_manifest,
            workspace,
            compiled_script,
            manifest_fingerprint: OnceLock::new(),
            sha256,
            source,
        })
    }

    fn recheck(&self, trust: &impl ReleaseVerifier) -> Result<(), InstallError> {
        verify_source_release(
            trust,
            &self.manifest.id,
            &self.manifest.version,
            self.sha256,
            &self.source,
        )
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
    rollback: bool,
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
    fn recheck(&self, trust: &impl ReleaseVerifier) -> Result<(), InstallError> {
        self.package.recheck(trust)?;
        if self.rollback {
            trust.check_rollback(&self.manifest().id, &self.manifest().version)?;
        }
        Ok(())
    }
    pub(crate) fn matches_prior(&self, expected: Option<&SelectedRelease>) -> bool {
        // A removed selection still has a history stamp for commit-time checks.
        match expected {
            None => self.prior_version.is_none(),
            Some(prior) => {
                self.prior_version() == Some(prior.version())
                    && Arc::ptr_eq(&self.owner, &prior.owner)
                    && self.record_stamp == Some(prior.record_stamp)
            }
        }
    }
    pub(crate) fn replaces(&self, prior: &InstalledPackage) -> bool {
        self.manifest().id == prior.manifest().id
            && Arc::ptr_eq(&self.owner, &prior.owner)
            && self.record_stamp == Some(prior.record_stamp)
    }
}

/// A selection record for display and pin changes only. It remains readable
/// if the archive was revoked or damaged and conveys no right to use it.
#[derive(Clone)]
pub struct SelectedRelease {
    id: String,
    version: String,
    source: VerifiedSource,
    sha256: [u8; 32],
    pinned: bool,
    suspended: bool,
    owner: Arc<()>,
    record_stamp: FileStamp,
}

impl SelectedRelease {
    pub(crate) fn matches_registration(&self, registration: &Registration) -> bool {
        !self.suspended
            && self.id() == registration.id()
            && registration.installed(&self.owner, self.record_stamp, self.sha256)
    }

    pub(crate) fn verify(&self, trust: &impl ReleaseVerifier) -> Result<(), InstallError> {
        verify_source_release(trust, &self.id, &self.version, self.sha256, &self.source)
    }

    pub(crate) fn matches_parts(
        &self,
        owner: &Arc<()>,
        record_stamp: FileStamp,
        release: (&str, &str, &VerifiedSource, [u8; 32]),
        pinned: bool,
    ) -> bool {
        let (id, version, source, sha256) = release;
        Arc::ptr_eq(&self.owner, owner)
            && self.record_stamp == record_stamp
            && self.id == id
            && self.version == version
            && &self.source == source
            && self.sha256 == sha256
            && self.pinned == pinned
    }

    pub fn suspended(&self) -> bool {
        self.suspended
    }

    pub fn same_selection(&self, other: &Self) -> bool {
        self.suspended == other.suspended
            && self.matches_parts(
                &other.owner,
                other.record_stamp,
                (&other.id, &other.version, &other.source, other.sha256),
                other.pinned,
            )
    }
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
    pub(crate) fn installation(&self) -> Installation {
        Installation {
            store: self.owner.clone(),
            record: self.record_stamp,
            digest: self.sha256(),
        }
    }

    pub(crate) fn matches_registration(&self, registration: &Registration) -> bool {
        self.manifest().id == registration.id()
            && registration.installed(&self.owner, self.record_stamp, self.sha256())
    }

    /// Recheck the source before applying any asynchronous result.
    pub fn verify(&self, trust: &impl ReleaseVerifier) -> Result<(), InstallError> {
        self.package.recheck(trust)
    }

    pub fn matches_selection(&self, selection: &SelectedRelease) -> bool {
        !selection.suspended
            && selection.matches_parts(
                &self.owner,
                self.record_stamp,
                (
                    &self.manifest().id,
                    &self.manifest().version,
                    self.source(),
                    self.sha256(),
                ),
                self.pinned,
            )
    }

    /// Retain only verified declarations during a directory scan. Actual
    /// execution must reload and verify the selected archive separately.
    pub fn into_declaration(self) -> InstalledDeclaration {
        InstalledDeclaration {
            selected: SelectedRelease {
                id: self.package.manifest.id.clone(),
                version: self.package.manifest.version.clone(),
                source: self.package.source,
                sha256: self.package.sha256,
                pinned: self.pinned,
                suspended: false,
                owner: self.owner,
                record_stamp: self.record_stamp,
            },
            manifest: self.package.manifest,
            workspace: self.package.workspace,
        }
    }
    pub fn manifest(&self) -> &Manifest {
        &self.package.manifest
    }
    pub(crate) fn manifest_fingerprint(&self) -> Result<[u8; 32], ErrorCode> {
        *self
            .package
            .manifest_fingerprint
            .get_or_init(|| manifest_fingerprint(&self.package.manifest))
    }
    pub(crate) fn compiled_script(&self) -> Option<(&CompiledModule, usize)> {
        self.package
            .compiled_script
            .as_ref()
            .map(|(module, size)| (module, *size))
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

/// Inert metadata for an exact installed release. No archive payload or grants.
pub struct InstalledDeclaration {
    manifest: Manifest,
    workspace: Option<Box<crate::WorkbenchViewDoc>>,
    selected: SelectedRelease,
}

impl InstalledDeclaration {
    /// The exact primary tree validated with the package's locale and asset
    /// inventories. Auxiliary views and executable modules are not exposed.
    pub fn workspace_view(&self) -> Option<&crate::WorkbenchViewDoc> {
        self.workspace.as_deref()
    }

    pub fn manifest(&self) -> &Manifest {
        &self.manifest
    }
    pub fn matches_selection(&self, selection: &SelectedRelease) -> bool {
        self.selected.same_selection(selection)
    }
    pub fn verify(&self, trust: &impl ReleaseVerifier) -> Result<(), InstallError> {
        self.selected.verify(trust)
    }
    pub fn register(
        &self,
        index: &mut ManifestIndex,
        trust: &impl ReleaseVerifier,
    ) -> Result<Registration, InstallError> {
        self.verify(trust)?;
        index
            .insert(
                self.manifest.clone(),
                Some(Installation {
                    store: self.selected.owner.clone(),
                    record: self.selected.record_stamp,
                    digest: self.selected.sha256,
                }),
            )
            .map_err(InstallError::Manifest)
    }
}
