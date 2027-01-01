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
        write!(f, "offline plugin installation: {self:?}")
    }
}

impl std::error::Error for InstallError {}

pub fn inspect_archive(bytes: &[u8]) -> Result<Manifest, InstallError> {
    archive::inspect(bytes).map(|checked| checked.manifest)
}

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

#[derive(Clone)]
pub struct VerifiedRelease {
    pub source: VerifiedSource,
    pub plugin_id: String,
    pub version: String,
    pub sha256: [u8; 32],
    pub valid_until: SystemTime,
}

pub trait ReleaseVerifier {
    fn verify(&self, id: &str, version: &str) -> Result<VerifiedRelease, InstallError>;

    /// Also compare any independently signed declarations to the inspected archive.
    fn verify_manifest(&self, manifest: &Manifest) -> Result<VerifiedRelease, InstallError> {
        self.verify(&manifest.id, &manifest.version)
    }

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
    match_release(trust.verify(id, version)?, id, version, sha256)
}

pub(crate) fn verified_manifest(
    trust: &impl ReleaseVerifier,
    manifest: &Manifest,
    sha256: [u8; 32],
) -> Result<VerifiedRelease, InstallError> {
    match_release(
        trust.verify_manifest(manifest)?,
        &manifest.id,
        &manifest.version,
        sha256,
    )
}

fn match_release(
    release: VerifiedRelease,
    id: &str,
    version: &str,
    sha256: [u8; 32],
) -> Result<VerifiedRelease, InstallError> {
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

fn verify_manifest_source(
    trust: &impl ReleaseVerifier,
    manifest: &Manifest,
    sha256: [u8; 32],
    expected_source: &VerifiedSource,
) -> Result<(), InstallError> {
    (&verified_manifest(trust, manifest, sha256)?.source == expected_source)
        .then_some(())
        .ok_or(InstallError::SourceChanged)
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
        let source = verified_manifest(trust, &manifest, sha256)?.source;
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
        verify_manifest_source(trust, &self.manifest, self.sha256, &self.source)
    }
}

enum Input {
    File(PathBuf, FileStamp),
    Embedded,
}

pub struct InstallReview {
    package: Package,
    owner: Arc<()>,
    input: Input,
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
        (verified_release(trust, &self.id, &self.version, self.sha256)?.source == self.source)
            .then_some(())
            .ok_or(InstallError::SourceChanged)
    }

    pub(crate) fn verify_manifest(
        &self,
        manifest: &Manifest,
        trust: &impl ReleaseVerifier,
    ) -> Result<(), InstallError> {
        if manifest.id != self.id || manifest.version != self.version {
            return Err(InstallError::Stale);
        }
        verify_manifest_source(trust, manifest, self.sha256, &self.source)
    }

    pub(crate) fn matches_parts(
        &self,
        owner: &Arc<()>,
        record_stamp: FileStamp,
        (id, version, source, sha256): (&str, &str, &VerifiedSource, [u8; 32]),
        pinned: bool,
    ) -> bool {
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
        self.package.compiled_script.as_ref().map(|(m, s)| (m, *s))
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

pub struct InstalledDeclaration {
    manifest: Manifest,
    workspace: Option<Box<crate::WorkbenchViewDoc>>,
    selected: SelectedRelease,
}

impl InstalledDeclaration {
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
        self.selected.verify_manifest(&self.manifest, trust)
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
