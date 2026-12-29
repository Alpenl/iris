//! Read-only local community directory and author update previews. The directory
//! controls discovery only. Dropping an entry never alters a local installation.
pub mod bundled;
mod release;
mod revocations;
mod trust;
pub mod viewers;

use crate::install::{
    InstallError, InstallReview, InstallStore, InstalledPackage, ReleaseVerifier, SelectedRelease,
    VerifiedRelease, VerifiedSource, read_local, verified_release,
};
use iris_api::{
    ApiVersion, PLUGIN_API_VERSION, check_api_compatibility, is_reserved_official_id, is_valid_id,
    v2::{Capability, PluginDependency},
    validate_single_line,
};
use iris_base::{bounded_json, net::http_client::validate_stream_url};
use iris_core::ProfileMode;
use release::{Asset, version};
pub use revocations::Revocations;
use serde::{Deserialize, Serialize};
use std::{cmp::Ordering, collections::BTreeSet, fmt, path::Path, time::SystemTime};
pub use trust::{LocalApproval, LocalTrust};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CatalogError {
    InvalidDirectory,
    NotListed,
    InvalidChecksums,
    MinimumHost,
    IncompatibleApi,
    Mismatch,
    NotNewer,
    Install(InstallError),
}

impl From<InstallError> for CatalogError {
    fn from(error: InstallError) -> Self {
        Self::Install(error)
    }
}

impl fmt::Display for CatalogError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "local plugin catalog: {self:?}")
    }
}

impl std::error::Error for CatalogError {}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Theme,
    Source,
    Tool,
}

/// Schema 2 declarations. Author names and permission hints are display text.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Entry {
    pub id: String,
    pub name: String,
    pub name_en: Option<String>,
    pub summary: String,
    pub summary_en: Option<String>,
    pub kind: Kind,
    pub github_spec: String,
    pub author: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    pub homepage: Option<String>,
    pub min_iris_version: Option<String>,
    pub api_version: String,
    #[serde(default)]
    pub permissions_hint: Vec<Capability>,
    #[serde(default)]
    pub dependencies: Vec<PluginDependency>,
}

fn label(text: &str, limit: usize) -> bool {
    !text.trim().is_empty() && validate_single_line(text, limit).is_ok()
}

impl Entry {
    fn valid(&self) -> bool {
        is_valid_id(&self.id)
            && !is_reserved_official_id(&self.id)
            && release::repository(&self.github_spec)
            && label(&self.name, 80)
            && self.name_en.as_deref().is_none_or(|s| label(s, 80))
            && label(&self.summary, 280)
            && self.summary_en.as_deref().is_none_or(|s| label(s, 280))
            && self.author.as_deref().is_none_or(|s| label(s, 64))
            && self.tags.len() <= 8
            && self.tags.iter().all(|s| label(s, 32))
            && self.homepage.as_deref().is_none_or(|raw| {
                label(raw, 512)
                    && raw.starts_with("https://")
                    && validate_stream_url(raw).is_ok_and(|url| {
                        url.scheme() == "https"
                            && url.username().is_empty()
                            && url.password().is_none()
                    })
            })
            && self
                .min_iris_version
                .as_deref()
                .is_none_or(|raw| version(raw).is_some())
            && ApiVersion::parse(&self.api_version).is_some()
            && PluginDependency::validate_all(&self.id, &self.dependencies, Some(&self.api_version))
                .is_ok()
    }

    pub fn compatibility(&self, host: &str) -> Result<(), CatalogError> {
        let host = version(host).ok_or(CatalogError::MinimumHost)?;
        if let Some(min) = &self.min_iris_version
            && version(min).is_none_or(|required| host < required)
        {
            return Err(CatalogError::MinimumHost);
        }
        if !check_api_compatibility(Some(&self.api_version), PLUGIN_API_VERSION).is_compatible() {
            return Err(CatalogError::IncompatibleApi);
        }
        Ok(())
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Registry {
    schema_version: u32,
    updated_at: Option<String>,
    entries: Vec<Entry>,
}

pub struct Catalog(Registry);

const REGISTRY_LIMIT: usize = 512 * 1024;

impl Catalog {
    /// Load the user-selected local registry. No cache or automatic fallback.
    pub fn read(path: &Path, mode: ProfileMode) -> Result<Self, CatalogError> {
        if mode != ProfileMode::Normal {
            return Err(InstallError::ReadOnly.into());
        }
        Self::parse(&read_local(path, REGISTRY_LIMIT)?.0)
    }

    /// Decode a bounded local registry.json before replacing the last good view.
    pub fn parse(bytes: &[u8]) -> Result<Self, CatalogError> {
        let mut registry: Registry = bounded_json::decode_exact(bytes, REGISTRY_LIMIT)
            .map_err(|_| CatalogError::InvalidDirectory)?;
        let mut ids = BTreeSet::new();
        if registry.schema_version != 2
            || registry.entries.len() > 256
            || registry
                .updated_at
                .as_deref()
                .is_some_and(|s| !label(s, 64))
        {
            return Err(CatalogError::InvalidDirectory);
        }
        for entry in &mut registry.entries {
            if !entry.valid() || !ids.insert(entry.id.to_ascii_lowercase()) {
                return Err(CatalogError::InvalidDirectory);
            }
            let mut hints = BTreeSet::new();
            entry.permissions_hint.retain(|cap| hints.insert(*cap));
        }
        Ok(Self(registry))
    }

    /// The directory's claimed date, independent of release verification.
    pub fn updated_at(&self) -> Option<&str> {
        self.0.updated_at.as_deref()
    }

    pub fn entries(&self) -> &[Entry] {
        &self.0.entries
    }

    pub fn entry(&self, id: &str) -> Option<&Entry> {
        self.entries().iter().find(|entry| entry.id == id)
    }

    pub fn preview_file<'a>(
        &'a self,
        id: &str,
        sums: &Path,
        store: &'a InstallStore,
        trust: &impl ReleaseVerifier,
    ) -> Result<Preview<'a>, CatalogError> {
        self.preview(id, &read_local(sums, release::SUMS_LIMIT)?.0, store, trust)
    }

    /// Read SHA256SUMS supplied for the selected author. No archive is touched
    /// until the user requests review. Identity comes from independent material.
    pub fn preview<'a>(
        &'a self,
        id: &str,
        sums: &[u8],
        store: &'a InstallStore,
        trust: &impl ReleaseVerifier,
    ) -> Result<Preview<'a>, CatalogError> {
        let entry = self.entry(id).ok_or(CatalogError::NotListed)?;
        let asset = release::asset(id, sums).ok_or(CatalogError::InvalidChecksums)?;
        let selected = store.selected(id)?;
        let version = asset.version.to_string();
        let release = verified_release(trust, id, &version, asset.sha256);
        let status = match &release {
            Err(error) => Status::Blocked((*error).into()),
            Ok(release) => classify(entry, &asset, &release.source, selected.as_ref())
                .unwrap_or_else(Status::Blocked),
        };
        Ok(Preview {
            store,
            entry,
            selected,
            version,
            sha256: asset.sha256,
            release: release.ok(),
            status,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    New,
    Update,
    Current,
    Older,
    Blocked(CatalogError),
}

fn classify(
    entry: &Entry,
    asset: &Asset,
    source: &VerifiedSource,
    prior: Option<&SelectedRelease>,
) -> Result<Status, CatalogError> {
    if !source.repository.eq_ignore_ascii_case(&entry.github_spec)
        || prior.is_some_and(|old| old.source() != source)
    {
        return Err(InstallError::SourceChanged.into());
    }
    entry.compatibility(env!("CARGO_PKG_VERSION"))?;
    let Some(prior) = prior else {
        return Ok(Status::New);
    };
    let old = version(prior.version()).ok_or(CatalogError::NotNewer)?;
    match asset.version.cmp(&old) {
        Ordering::Equal if asset.sha256 != prior.sha256() => Err(InstallError::Conflict.into()),
        Ordering::Equal => Ok(Status::Current),
        Ordering::Less => Ok(Status::Older),
        Ordering::Greater if prior.pinned() => Err(InstallError::Pinned.into()),
        Ordering::Greater => Ok(Status::Update),
    }
}

pub struct Preview<'a> {
    store: &'a InstallStore,
    entry: &'a Entry,
    selected: Option<SelectedRelease>,
    version: String,
    sha256: [u8; 32],
    release: Option<VerifiedRelease>,
    status: Status,
}

impl Preview<'_> {
    pub fn entry(&self) -> &Entry {
        self.entry
    }
    pub fn selected(&self) -> Option<&SelectedRelease> {
        self.selected.as_ref()
    }
    pub fn version(&self) -> &str {
        &self.version
    }
    pub fn sha256(&self) -> [u8; 32] {
        self.sha256
    }
    pub fn status(&self) -> Status {
        self.status
    }
    pub fn source(&self) -> Option<&VerifiedSource> {
        self.release.as_ref().map(|release| &release.source)
    }
    pub fn valid_until(&self) -> Option<SystemTime> {
        self.release.as_ref().map(|release| release.valid_until)
    }

    /// Only the installer can produce a review. Require the same release,
    /// repository, profile selection and actual declarations. An approval
    /// then goes through InstallStore::install and its fresh authority check.
    pub fn review(
        self,
        path: &Path,
        trust: &impl ReleaseVerifier,
    ) -> Result<InstallReview, CatalogError> {
        match self.status {
            Status::New | Status::Update => {}
            Status::Current | Status::Older => return Err(CatalogError::NotNewer),
            Status::Blocked(error) => return Err(error),
        }
        let review = self.store.review_file(path, trust, Some(self.sha256))?;
        let manifest = review.manifest();
        if manifest.id != self.entry.id
            || manifest.version != self.version
            || review.sha256() != self.sha256
            || manifest.api_version.as_deref() != Some(self.entry.api_version.as_str())
            || manifest.dependencies != self.entry.dependencies
        {
            return Err(CatalogError::Mismatch);
        }
        if self.source() != Some(review.source()) {
            return Err(InstallError::SourceChanged.into());
        }
        if !review.matches_prior(self.selected.as_ref()) {
            return Err(InstallError::Stale.into());
        }
        Ok(review)
    }
}

/// Additional review prompts derived from the two actual packages. Always
/// display the full manifest and require explicit confirmation regardless.
pub struct Changes {
    pub added_permissions: Vec<Capability>,
    pub dependencies_changed: bool,
    pub network_changed: bool,
    pub local_files_changed: bool,
    pub subtitle_transfer_changed: bool,
}

pub fn changes(review: &InstallReview, prior: &InstalledPackage) -> Result<Changes, InstallError> {
    if !review.replaces(prior) {
        return Err(InstallError::Stale);
    }
    let old = prior.manifest();
    let new = review.manifest();
    Ok(Changes {
        added_permissions: new
            .permissions
            .iter()
            .copied()
            .filter(|cap| !old.permissions.contains(cap))
            .collect(),
        dependencies_changed: new.dependencies != old.dependencies,
        network_changed: new.network != old.network,
        local_files_changed: new.local_files != old.local_files,
        subtitle_transfer_changed: new.subtitle_transfer != old.subtitle_transfer,
    })
}
