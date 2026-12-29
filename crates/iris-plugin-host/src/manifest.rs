//! Process-wide, inert plugin declarations. No user grants, file reads or module loading.
pub use iris_api::v2::Manifest;
use iris_api::{
    PLUGIN_API_VERSION,
    v2::{Capability, MESSAGE_LIMIT},
};
use iris_base::bounded_json::{self, BoundedJsonError};
use iris_base::fs_util::FileStamp;
use std::{collections::BTreeMap, fmt, sync::Arc};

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

/// Strictly decode a published plugin.json. The installer verifies archive
/// contents and provenance separately. A declaration never grants access.
pub fn parse_manifest(bytes: &[u8]) -> Result<Manifest, ManifestError> {
    let manifest: Manifest =
        bounded_json::decode_exact(bytes, MESSAGE_LIMIT).map_err(ManifestError::Json)?;
    manifest
        .validate_extended()
        .map_err(ManifestError::Invalid)?;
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
pub struct Registration(Arc<str>, Option<Arc<Installation>>);

/// The inert declaration path has no installation identity. An executable
/// command must originate from this store and this reviewed revision.
pub(crate) struct Installation {
    pub(crate) store: Arc<()>,
    pub(crate) record: FileStamp,
    pub(crate) digest: [u8; 32],
}

impl fmt::Debug for Registration {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Registration").field(&self.0).finish()
    }
}

impl Registration {
    pub(crate) fn installed(&self, owner: &Arc<()>, record: FileStamp, digest: [u8; 32]) -> bool {
        self.1.as_ref().is_some_and(|identity| {
            Arc::ptr_eq(&identity.store, owner)
                && identity.record == record
                && identity.digest == digest
        })
    }

    pub fn id(&self) -> &str {
        &self.0
    }
}

impl PartialEq for Registration {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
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
}

#[derive(Default)]
pub struct ManifestIndex {
    entries: BTreeMap<String, Entry>,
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
        let key = manifest.id.to_ascii_lowercase();
        let std::collections::btree_map::Entry::Vacant(slot) = self.entries.entry(key) else {
            return Err(ManifestError::DuplicateId);
        };
        let registration =
            Registration(Arc::from(manifest.id.as_str()), installation.map(Arc::new));
        slot.insert(Entry {
            registration: registration.clone(),
            manifest,
        });
        Ok(registration)
    }

    pub fn get(&self, registration: &Registration) -> Option<&Manifest> {
        let entry = self.entries.get(&registration.id().to_ascii_lowercase())?;
        (&entry.registration == registration).then_some(&entry.manifest)
    }

    /// Removal is conditional on identity so a stale uninstall cannot remove a replacement.
    pub fn remove(&mut self, registration: &Registration) -> bool {
        let key = registration.id().to_ascii_lowercase();
        if let std::collections::btree_map::Entry::Occupied(slot) = self.entries.entry(key)
            && &slot.get().registration == registration
        {
            slot.remove();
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
