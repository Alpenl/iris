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

pub const WASM_ENTRY: &str = "plugin.wasm";
pub const SCRIPT_ENTRY: &str = "plugin.js";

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

pub fn supports_viewer(manifest: &Manifest) -> bool {
    match PackageEntry::from_manifest(manifest) {
        Ok(PackageEntry::Wasm) => manifest.supports_viewer(),
        Ok(PackageEntry::Script) => {
            manifest
                .viewer
                .as_ref()
                .is_some_and(|spec| spec.validate().is_ok())
                && manifest
                    .permissions
                    .contains(&Capability::ReadSelectedResource)
                && manifest
                    .api_version
                    .as_deref()
                    .and_then(ApiVersion::parse)
                    .is_some_and(|v| v.supports(VIEWER_API))
        }
        _ => false,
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

pub(crate) fn manifest_fingerprint(manifest: &Manifest) -> Result<[u8; 32], ErrorCode> {
    let bytes =
        bounded_json::encode(manifest, MESSAGE_LIMIT).map_err(|_| ErrorCode::QuotaExceeded)?;
    Ok(digest(&SHA256, &bytes)
        .as_ref()
        .try_into()
        .expect("SHA-256"))
}

fn validate_script_manifest(manifest: &mut Manifest) -> Result<(), ManifestError> {
    let prev = manifest.entry.replace(WASM_ENTRY.to_owned());
    let valid = manifest.validate_extended();
    manifest.entry = prev;
    valid.map_err(ManifestError::Invalid)?;
    if !manifest
        .api_version
        .as_deref()
        .and_then(ApiVersion::parse)
        .is_some_and(|api| api.supports(VIEWER_API))
    {
        return Err(ManifestError::IncompatibleApi);
    }
    if parse_semver(&manifest.version)
        .is_none_or(|v| v.to_string() != manifest.version || v.major != 0 || v.minor != 0)
    {
        return Err(ManifestError::Invalid(
            "script plugin version must use 0.0.x",
        ));
    }
    Ok(())
}

pub fn parse_manifest(bytes: &[u8]) -> Result<Manifest, ManifestError> {
    let mut manifest: Manifest =
        bounded_json::decode_exact(bytes, MESSAGE_LIMIT).map_err(ManifestError::Json)?;
    match PackageEntry::from_manifest(&manifest)? {
        PackageEntry::Declarative | PackageEntry::Wasm => manifest
            .validate_extended()
            .map_err(ManifestError::Invalid)?,
        PackageEntry::Script => validate_script_manifest(&mut manifest)?,
    }
    manifest
        .check_api_compatibility(PLUGIN_API_VERSION)
        .is_compatible()
        .then_some(manifest)
        .ok_or(ManifestError::IncompatibleApi)
}

#[derive(Clone)]
pub struct Registration {
    id: Arc<str>,
    lower_id: Arc<str>,
    installation: Option<Arc<Installation>>,
}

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
        self.installation.as_ref().is_some_and(|i| {
            Arc::ptr_eq(&i.store, owner) && i.record == record && i.digest == digest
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ViewerSurface {
    Sidebar,
    Dock,
    Modal,
}

impl ViewerSurface {
    pub(crate) fn supports(self, manifest: &Manifest) -> bool {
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
        let id: Arc<str> = Arc::from(manifest.id.as_str());
        let lower_id = if id.bytes().any(|b| b.is_ascii_uppercase()) {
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

    fn entry(&self, registration: &Registration) -> Option<&Entry> {
        self.entries
            .get(registration.lower_id())
            .filter(|e| &e.registration == registration)
    }

    pub fn get(&self, registration: &Registration) -> Option<&Manifest> {
        self.entry(registration).map(|e| &e.manifest)
    }

    pub(crate) fn get_with_fingerprint(
        &self,
        registration: &Registration,
    ) -> Option<(&Manifest, Result<[u8; 32], ErrorCode>)> {
        self.entry(registration)
            .map(|e| (&e.manifest, e.fingerprint()))
    }

    pub(crate) fn fingerprint(&self, registration: &Registration) -> Result<[u8; 32], ErrorCode> {
        self.entry(registration)
            .ok_or(ErrorCode::StaleHandle)?
            .fingerprint()
    }

    pub fn remove(&mut self, registration: &Registration) -> bool {
        let matched = self.entry(registration).is_some();
        if matched {
            self.entries.remove(registration.lower_id());
        }
        matched
    }

    pub fn declarations(&self) -> impl ExactSizeIterator<Item = (&Registration, &Manifest)> {
        self.entries
            .values()
            .map(|e| (&e.registration, &e.manifest))
    }

    pub fn content_viewers(&self, surface: ViewerSurface) -> impl Iterator<Item = &Registration> {
        self.declarations().filter_map(move |(reg, m)| {
            (surface.supports(m) && m.permissions.contains(&surface.capability())).then_some(reg)
        })
    }
}
