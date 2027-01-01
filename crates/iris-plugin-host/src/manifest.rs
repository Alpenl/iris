//! Process-wide, inert plugin declarations. No user grants, file reads or module loading.
pub use iris_api::v2::Manifest;
use iris_api::{
    ApiVersion, PLUGIN_API_VERSION, VIEWER_API,
    v2::{Capability, ErrorCode, MESSAGE_LIMIT},
};
use iris_base::{
    bounded_json::{self, BoundedJsonError},
    fs_util::FileStamp,
    semver::parse_semver,
};
use ring::digest::{SHA256, digest};
use std::{
    collections::BTreeMap,
    fmt,
    sync::{Arc, OnceLock},
};

/// Wasm module entry path for V2 packages.
pub const WASM_ENTRY: &str = "plugin.wasm";
/// Sandboxed ES JavaScript entry path for V2 script packages.
pub const SCRIPT_ENTRY: &str = "plugin.js";

/// Unified package entry kind declared by a validated V2 manifest.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PackageEntry {
    Declarative,
    Wasm,
    Script,
}

impl PackageEntry {
    pub fn from_manifest(manifest: &Manifest) -> Result<Self, ManifestError> {
        match manifest.entry.as_deref() {
            None => Ok(Self::Declarative),
            Some(WASM_ENTRY) => Ok(Self::Wasm),
            Some(SCRIPT_ENTRY) => Ok(Self::Script),
            Some(_) => Err(ManifestError::Invalid(
                "entry must be plugin.wasm or plugin.js",
            )),
        }
    }

    pub const fn file_name(self) -> Option<&'static str> {
        match self {
            Self::Declarative => None,
            Self::Wasm => Some(WASM_ENTRY),
            Self::Script => Some(SCRIPT_ENTRY),
        }
    }

    pub const fn is_executable(self) -> bool {
        !matches!(self, Self::Declarative)
    }

    pub const fn is_wasm(self) -> bool {
        matches!(self, Self::Wasm)
    }

    pub const fn is_script(self) -> bool {
        matches!(self, Self::Script)
    }
}

/// Static viewer eligibility across both Wasm and script packages.
/// A match here never grants file read access or starts a runtime.
pub fn supports_viewer(manifest: &Manifest) -> bool {
    let Ok(entry) = PackageEntry::from_manifest(manifest) else {
        return false;
    };
    match entry {
        PackageEntry::Declarative => false,
        PackageEntry::Wasm => manifest.supports_viewer(),
        PackageEntry::Script => {
            let Some(spec) = &manifest.viewer else {
                return false;
            };
            manifest
                .permissions
                .contains(&Capability::ReadSelectedResource)
                && manifest
                    .api_version
                    .as_deref()
                    .and_then(ApiVersion::parse)
                    .is_some_and(|v| v.supports(VIEWER_API))
                && spec.validate().is_ok()
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ManifestError {
    Json(BoundedJsonError),
    Invalid(&'static str),
    IncompatibleApi,
    ReservedId,
    DuplicateId,
}

impl fmt::Display for ManifestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Json(error) => error.fmt(f),
            Self::Invalid(reason) => f.write_str(reason),
            Self::IncompatibleApi => f.write_str("missing or incompatible plugin API"),
            Self::ReservedId => f.write_str("reserved ID requires a verified installation"),
            Self::DuplicateId => f.write_str("plugin ID already registered"),
        }
    }
}

impl std::error::Error for ManifestError {}

/// Canonical SHA-256 fingerprint of a validated manifest for declaration-stability checks.
pub(crate) fn manifest_fingerprint(manifest: &Manifest) -> Result<[u8; 32], ErrorCode> {
    let bytes =
        bounded_json::encode(manifest, MESSAGE_LIMIT).map_err(|_| ErrorCode::QuotaExceeded)?;
    let hash = digest(&SHA256, &bytes);
    let mut out = [0u8; 32];
    out.copy_from_slice(hash.as_ref());
    Ok(out)
}

fn validate_script_manifest(manifest: &mut Manifest) -> Result<(), ManifestError> {
    // Reuse the canonical frozen iris-api V2 validator without altering crates/iris-api
    // or cloning the full manifest. Always restore `"entry": "plugin.js"`.
    let prev = manifest.entry.replace(WASM_ENTRY.to_owned());
    let valid = manifest.validate_extended();
    manifest.entry = prev;
    valid.map_err(ManifestError::Invalid)?;
    let Some(api) = manifest.api_version.as_deref().and_then(ApiVersion::parse) else {
        return Err(ManifestError::IncompatibleApi);
    };
    if !api.supports(VIEWER_API) {
        return Err(ManifestError::IncompatibleApi);
    }
    if parse_semver(&manifest.version)
        .is_none_or(|ver| ver.to_string() != manifest.version || ver.major != 0 || ver.minor != 0)
    {
        return Err(ManifestError::Invalid(
            "script plugin version must use 0.0.x",
        ));
    }
    Ok(())
}

/// Strictly decode a published plugin.json. The installer verifies archive
/// contents and provenance separately. A declaration never grants access.
pub fn parse_manifest(bytes: &[u8]) -> Result<Manifest, ManifestError> {
    let mut manifest: Manifest =
        bounded_json::decode_exact(bytes, MESSAGE_LIMIT).map_err(ManifestError::Json)?;
    match PackageEntry::from_manifest(&manifest)? {
        PackageEntry::Declarative | PackageEntry::Wasm => {
            manifest
                .validate_extended()
                .map_err(ManifestError::Invalid)?;
        }
        PackageEntry::Script => {
            validate_script_manifest(&mut manifest)?;
        }
    }
    if !manifest
        .check_api_compatibility(PLUGIN_API_VERSION)
        .is_compatible()
    {
        return Err(ManifestError::IncompatibleApi);
    }
    Ok(manifest)
}

/// A handle to exactly one registration. Reinstalling the same ID and version,
/// or looking them up in a different index, cannot resurrect earlier grants.
#[derive(Clone)]
pub struct Registration {
    id: Arc<str>,
    lower_id: Arc<str>,
    installation: Option<Arc<Installation>>,
}

/// The inert declaration path has no installation identity. An executable
/// command must originate from this store and this reviewed revision.
pub(crate) struct Installation {
    pub(crate) store: Arc<()>,
    pub(crate) record: FileStamp,
    pub(crate) digest: [u8; 32],
}

impl fmt::Debug for Registration {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Registration").field(&self.id).finish()
    }
}

impl Registration {
    pub(crate) fn installed(&self, owner: &Arc<()>, record: FileStamp, digest: [u8; 32]) -> bool {
        self.installation.as_ref().is_some_and(|identity| {
            Arc::ptr_eq(&identity.store, owner)
                && identity.record == record
                && identity.digest == digest
        })
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    #[inline]
    fn lower_id(&self) -> &str {
        &self.lower_id
    }
}

impl PartialEq for Registration {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.id, &other.id)
    }
}

impl Eq for Registration {}

/// Only the published content subscription and its presentation surfaces are
/// known here. They imply neither file-format support nor a default opener.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ViewerSurface {
    Sidebar,
    Dock,
    Modal,
}

impl ViewerSurface {
    pub(crate) fn supports(self, manifest: &Manifest) -> bool {
        // A manifest with both a sidebar and a dock can satisfy the content
        // subscription via the sidebar alone. Dock content first shipped with
        // the same protocol revision as the workbench extensions.
        manifest.supports_content() && (self != Self::Dock || manifest.supports_workbench_ext())
    }

    pub(crate) fn capability(self) -> Capability {
        match self {
            Self::Sidebar => Capability::UiSidebar,
            Self::Dock => Capability::UiDockPanel,
            Self::Modal => Capability::UiModal,
        }
    }
}

struct Entry {
    registration: Registration,
    manifest: Manifest,
    fingerprint: OnceLock<Result<[u8; 32], ErrorCode>>,
}

impl Entry {
    fn fingerprint(&self) -> Result<[u8; 32], ErrorCode> {
        *self
            .fingerprint
            .get_or_init(|| manifest_fingerprint(&self.manifest))
    }
}

#[derive(Default)]
pub struct ManifestIndex {
    entries: BTreeMap<Arc<str>, Entry>,
}

impl ManifestIndex {
    /// Scan metadata without opening the entry point, loading assets, enabling
    /// a package, or replacing an existing registration.
    pub fn register(&mut self, bytes: &[u8]) -> Result<Registration, ManifestError> {
        let manifest = parse_manifest(bytes)?;
        if iris_api::is_reserved_official_id(&manifest.id) {
            return Err(ManifestError::ReservedId);
        }
        self.insert(manifest, None)
    }

    pub(crate) fn insert(
        &mut self,
        manifest: Manifest,
        installation: Option<Installation>,
    ) -> Result<Registration, ManifestError> {
        // Package names can collide on a case-insensitive installation volume.
        // Preserve the exact declared ID in every outward-facing handle.
        let id: Arc<str> = Arc::from(manifest.id.as_str());
        let lower_id: Arc<str> = if id.bytes().any(|b| b.is_ascii_uppercase()) {
            Arc::from(id.to_ascii_lowercase())
        } else {
            Arc::clone(&id)
        };
        let std::collections::btree_map::Entry::Vacant(slot) = self.entries.entry(lower_id.clone())
        else {
            return Err(ManifestError::DuplicateId);
        };
        let registration = Registration {
            id,
            lower_id,
            installation: installation.map(Arc::new),
        };
        slot.insert(Entry {
            registration: registration.clone(),
            manifest,
            fingerprint: OnceLock::new(),
        });
        Ok(registration)
    }

    pub fn get(&self, registration: &Registration) -> Option<&Manifest> {
        let entry = self.entries.get(registration.lower_id())?;
        (&entry.registration == registration).then_some(&entry.manifest)
    }

    pub(crate) fn get_with_fingerprint(
        &self,
        registration: &Registration,
    ) -> Option<(&Manifest, Result<[u8; 32], ErrorCode>)> {
        let entry = self.entries.get(registration.lower_id())?;
        (&entry.registration == registration).then(|| (&entry.manifest, entry.fingerprint()))
    }

    pub(crate) fn fingerprint(&self, registration: &Registration) -> Result<[u8; 32], ErrorCode> {
        let entry = self
            .entries
            .get(registration.lower_id())
            .filter(|e| &e.registration == registration)
            .ok_or(ErrorCode::StaleHandle)?;
        entry.fingerprint()
    }

    /// Removal is conditional on identity so a stale uninstall cannot remove a replacement.
    pub fn remove(&mut self, registration: &Registration) -> bool {
        let key = registration.lower_id();
        if self
            .entries
            .get(key)
            .is_some_and(|entry| &entry.registration == registration)
        {
            self.entries.remove(key);
            return true;
        }
        false
    }

    /// Management and discovery may inspect disabled packages. Before use,
    /// resolve the contribution in its profile and session.
    pub fn declarations(&self) -> impl ExactSizeIterator<Item = (&Registration, &Manifest)> {
        self.entries
            .values()
            .map(|e| (&e.registration, &e.manifest))
    }

    pub fn content_viewers(&self, surface: ViewerSurface) -> impl Iterator<Item = &Registration> {
        self.declarations()
            .filter_map(move |(registration, manifest)| {
                (surface.supports(manifest) && manifest.permissions.contains(&surface.capability()))
                    .then_some(registration)
            })
    }
}
