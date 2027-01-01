//! Static inventory of the distribution embedded in this build. No discovery
//! path, trust record, capability grant or registration can come from the index.
use super::{CatalogError, release};
use crate::{
    install::{
        InstallError, InstallReview, InstallStore, ReleaseVerifier, VerifiedRelease,
        inspect_bundled_archive, verified_manifest,
    },
    manifest::ManifestError,
};
use iris_api::{PACKAGE_LIMIT, is_reserved_official_id, v2::Manifest};
use iris_base::{bounded_json, text::hex_encode};
use iris_core::ProfileMode;
use ring::digest::{SHA256, digest};
use serde::{Deserialize, Serialize};
use std::path::Path;

const INDEX: &[u8] = include_bytes!("../../../../Resources/Plugins/index.json");
const INDEX_LIMIT: usize = 64 * 1024;
// The list of shipped assets is a build input. Never join a path from the
// index or scan an installation directory to populate this list.
const FILES: [(&str, &[u8]); 2] = [
    (
        "iris.guides.irisplugin",
        include_bytes!("../../../../Resources/Plugins/iris.guides.irisplugin"),
    ),
    (
        "iris.webdav.irisplugin",
        include_bytes!("../../../../Resources/Plugins/iris.webdav.irisplugin"),
    ),
];

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Index {
    schema: u32,
    source_sha256: String,
    packages: [Record; FILES.len()],
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Record {
    id: String,
    version: String,
    file: String,
    sha256: String,
    content_sha256: String,
}

/// Immutable metadata for display. A successful inspection is not a
/// publisher signature. A missing or inconsistent member rejects the set.
pub struct Bundled {
    source_sha256: String,
    packages: Vec<Package>,
}

impl Bundled {
    /// Inspect on a worker when the user requests package discovery.
    pub fn embedded(mode: ProfileMode) -> Result<Self, CatalogError> {
        if mode != ProfileMode::Normal {
            return Err(InstallError::ReadOnly.into());
        }
        inspect(INDEX, &FILES)
    }

    /// Declared build stamp. Only the release tooling has the complete source
    /// closure to recompute this value. It has no role in release verification.
    pub fn declared_source_sha256(&self) -> &str {
        &self.source_sha256
    }

    pub fn packages(&self) -> &[Package] {
        &self.packages
    }

    pub fn into_packages(self) -> impl ExactSizeIterator<Item = Package> {
        self.packages.into_iter()
    }
}

/// A fixed, inspected candidate. Does not expose paths or executable bytes.
pub struct Package {
    slot: usize,
    manifest: Manifest,
    sha256: [u8; 32],
    content_sha256: [u8; 32],
}

impl Package {
    pub fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    pub fn sha256(&self) -> [u8; 32] {
        self.sha256
    }

    pub fn content_sha256(&self) -> [u8; 32] {
        self.content_sha256
    }

    /// Consult the application's current independent release authority,
    /// including known revocations. Never cache this result as an approval.
    pub fn check_release(
        &self,
        trust: &impl ReleaseVerifier,
    ) -> Result<VerifiedRelease, InstallError> {
        verified_manifest(trust, &self.manifest, self.sha256)
    }

    /// A confirmed review will publish these exact embedded bytes. Never
    /// extract or stage an application-supplied archive in a writable directory.
    pub fn review_embedded(
        &self,
        store: &InstallStore,
        trust: &impl ReleaseVerifier,
    ) -> Result<InstallReview, InstallError> {
        let release = self.check_release(trust)?;
        let review = store.review_embedded(FILES[self.slot].1, trust, self.sha256)?;
        if review.source() != &release.source {
            return Err(InstallError::SourceChanged);
        }
        Ok(review)
    }

    /// Review a separately selected local copy of this exact distribution.
    /// Confirmation, publication and subsequent rechecks stay in InstallStore.
    pub fn review_copy(
        &self,
        store: &InstallStore,
        path: &Path,
        trust: &impl ReleaseVerifier,
    ) -> Result<InstallReview, InstallError> {
        let release = self.check_release(trust)?;
        let review = store.review_file(path, trust, Some(self.sha256))?;
        if review.source() != &release.source {
            return Err(InstallError::SourceChanged);
        }
        Ok(review)
    }
}

fn inspect(index: &[u8], files: &[(&str, &[u8]); FILES.len()]) -> Result<Bundled, CatalogError> {
    let index: Index = bounded_json::decode_exact(index, INDEX_LIMIT)
        .map_err(|_| CatalogError::InvalidDirectory)?;
    if index.schema != 1
        || index.source_sha256.len() != 64
        || !index
            .source_sha256
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
    {
        return Err(CatalogError::InvalidDirectory);
    }
    let mut packages = Vec::with_capacity(files.len());
    for (slot, &(file, bytes)) in files.iter().enumerate() {
        let record = index
            .packages
            .iter()
            .find(|row| row.file == file)
            .ok_or(CatalogError::InvalidDirectory)?;
        if !is_reserved_official_id(&record.id)
            || file.strip_suffix(".irisplugin") != Some(record.id.as_str())
            || release::version(&record.version).is_none()
        {
            return Err(CatalogError::Mismatch);
        }
        if bytes.len() > PACKAGE_LIMIT {
            return Err(InstallError::Limit.into());
        }
        let sha256: [u8; 32] = digest(&SHA256, bytes)
            .as_ref()
            .try_into()
            .expect("SHA-256 digest");
        if hex_encode(&sha256) != record.sha256 {
            return Err(CatalogError::InvalidChecksums);
        }
        let (manifest, content_sha256) =
            inspect_bundled_archive(bytes).map_err(|error| match error {
                InstallError::Manifest(ManifestError::IncompatibleApi) => {
                    CatalogError::IncompatibleApi
                }
                other => CatalogError::Install(other),
            })?;
        if hex_encode(&content_sha256) != record.content_sha256 {
            return Err(CatalogError::InvalidChecksums);
        }
        if manifest.id != record.id || manifest.version != record.version {
            return Err(CatalogError::Mismatch);
        }
        packages.push(Package {
            slot,
            manifest,
            sha256,
            content_sha256,
        });
    }
    Ok(Bundled {
        source_sha256: index.source_sha256,
        packages,
    })
}

#[cfg(test)]
mod tests;
