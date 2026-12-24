//! Host-embedded official archives and pins. No installation-directory file can
//! declare itself official. Bootstrap runs on the coordinator's disk worker.
pub(crate) mod smoke;
use super::{
    installation::{Approval, InstallationEntry, Installed, Installer, PackageMetadata, Review},
    json_error,
    package::{Package, Provenance},
    services::Setup,
};
use iris_api::v2::ErrorCode;
use iris_base::rt::CancelToken;
use iris_core::media_uri::WEBDAV_PLUGIN_ID;
use serde::Deserialize;
use std::{
    borrow::Cow,
    collections::BTreeMap,
    sync::{Arc, OnceLock},
};

const GUIDES: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../Resources/Plugins/iris.guides.irisplugin"
));
const WEBDAV: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../Resources/Plugins/iris.webdav.irisplugin"
));
const INDEX: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../Resources/Plugins/index.json"
));
#[derive(Deserialize)]
struct Index {
    schema: u32,
    packages: Vec<Entry>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    id: String,
    version: String,
    file: String,
    sha256: String,
    content_sha256: String,
}

#[derive(Clone)]
struct Pin {
    sha256: [u8; 32],
    content_sha256: [u8; 32],
    version: String,
    bytes: Cow<'static, [u8]>,
    verified: Arc<OnceLock<([u8; 32], PackageMetadata)>>,
}

enum Ensured {
    Ready(Box<Installed>, PackageMetadata),
    Upgrade(Box<OfficialUpgrade>),
}

pub(crate) struct OfficialUpgrade {
    pub plugin_id: String,
    pub review: Review,
}

pub(crate) struct BootstrapScan {
    pub entries: Vec<InstallationEntry>,
    pub pending_reviews: Vec<OfficialUpgrade>,
}

#[derive(Clone)]
pub(crate) struct Bootstrap {
    pins: BTreeMap<String, [u8; 32]>,
    entries: BTreeMap<String, Pin>,
}
impl Bootstrap {
    /// Only parses a small embedded index; no filesystem, hashing, or compilation.
    pub(crate) fn embedded() -> Result<Self, ErrorCode> {
        let index: Index = iris_core::bounded_json::decode(INDEX, 16 * 1024).map_err(json_error)?;
        if index.schema != 1 || index.packages.len() != 2 {
            return Err(ErrorCode::InvalidArgument);
        }
        let mut pins = BTreeMap::new();
        let mut entries = BTreeMap::new();
        for entry in index.packages {
            let raw: &[u8] = match entry.id.as_str() {
                "iris.guides" => GUIDES,
                WEBDAV_PLUGIN_ID => WEBDAV,
                _ => return Err(ErrorCode::InvalidArgument),
            };
            if entry.file != format!("{}.irisplugin", entry.id) || entry.version.is_empty() {
                return Err(ErrorCode::InvalidArgument);
            }
            let sha256 = hex(&entry.sha256)?;
            let content_sha256 = hex(&entry.content_sha256)?;
            if pins.insert(entry.id.clone(), content_sha256).is_some() {
                return Err(ErrorCode::InvalidArgument);
            }
            entries.insert(
                entry.id,
                Pin {
                    sha256,
                    content_sha256,
                    version: entry.version,
                    bytes: Cow::Borrowed(raw),
                    verified: Arc::new(OnceLock::new()),
                },
            );
        }
        Ok(Self { pins, entries })
    }
    pub(crate) fn pins(&self) -> BTreeMap<String, [u8; 32]> {
        self.pins.clone()
    }
    pub(crate) fn scan(
        &self,
        mut installer: Installer,
        setup: &Setup,
        cancel: &CancelToken,
    ) -> Result<BootstrapScan, ErrorCode> {
        let mut failures = BTreeMap::new();
        let mut verified = BTreeMap::new();
        let mut pending_reviews = Vec::new();
        for (id, pin) in &self.entries {
            match self.ensure(&mut installer, setup, id, pin, cancel) {
                Ok(Ensured::Ready(installed, meta)) => {
                    verified.insert(id.clone(), (*installed, meta));
                }
                Ok(Ensured::Upgrade(upgrade)) => {
                    // Hold the expanded official upgrade behind explicit user review
                    // rather than silently enlarging grants or silently bricking it.
                    failures.insert(id.clone(), ErrorCode::Denied);
                    pending_reviews.push(*upgrade);
                }
                Err(error) => {
                    failures.insert(id.clone(), error);
                }
            }
        }
        let mut entries =
            installer.entries_with_verified(&verified, Some(&setup.resources.telemetry))?;
        for (id, error) in failures {
            if let Some(entry) = entries.iter_mut().find(|e| e.plugin_id == id) {
                entry.record = Err(error);
                entry.manifest = None;
                entry.workbench = None;
                entry.assets = None;
            } else {
                entries.push(InstallationEntry {
                    plugin_id: id,
                    record: Err(error),
                    manifest: None,
                    workbench: None,
                    assets: None,
                });
            }
        }
        Ok(BootstrapScan {
            entries,
            pending_reviews,
        })
    }
    fn ensure(
        &self,
        installer: &mut Installer,
        setup: &Setup,
        id: &str,
        pin: &Pin,
        cancel: &CancelToken,
    ) -> Result<Ensured, ErrorCode> {
        let _memory = setup.resources.ledger.reserve(
            "official-bootstrap",
            &[(super::ledger::Resource::HostBytes, 64 << 20)],
        )?;
        let bytes = pin.bytes.as_ref();
        let (digest, meta, parsed_package) = if let Some((digest, meta)) = pin.verified.get() {
            (
                *digest,
                PackageMetadata {
                    manifest: meta.manifest.clone(),
                    workbench: meta.workbench.clone(),
                    assets: meta.assets.clone(),
                },
                None,
            )
        } else {
            if ring::digest::digest(&ring::digest::SHA256, bytes).as_ref() != pin.sha256 {
                return Err(ErrorCode::Denied);
            }
            let package = Package::from_zip(bytes, Provenance::Bundled(&self.pins))?;
            if package.manifest.id != id
                || package.digest != pin.content_sha256
                || package.manifest.version != pin.version
            {
                return Err(ErrorCode::Denied);
            }
            let digest = package.digest;
            let assets = package.assets();
            let meta = PackageMetadata {
                manifest: Arc::new(package.manifest.clone()),
                workbench: package.workbench.clone(),
                assets,
            };
            let _ = pin.verified.set((
                digest,
                PackageMetadata {
                    manifest: meta.manifest.clone(),
                    workbench: meta.workbench.clone(),
                    assets: meta.assets.clone(),
                },
            ));
            (digest, meta, Some(package))
        };
        let manifest = &meta.manifest;
        let manifest_subtitle_transfer =
            crate::url_resolver::canonicalize_optional_subtitle_transfer(
                manifest.subtitle_transfer.as_ref(),
            )?;
        setup.resources.telemetry.inc_manifest_reads();
        let previous = installer.record(id)?;
        // An application update does not silently enlarge an existing grant.
        // Expanded official manifests route through explicit host review/approval.
        if let Some(p) = previous.as_ref()
            && p.digest != digest
        {
            let prior_declared = installer
                .read_prior_permissions(p)
                .unwrap_or_else(|| p.grants.clone());
            if p.network != manifest.network
                || p.subtitle_transfer != manifest_subtitle_transfer
                || manifest
                    .permissions
                    .iter()
                    .any(|cap| !p.grants.contains(cap) && !prior_declared.contains(cap))
            {
                let review =
                    Review::from_bundled(bytes.to_vec(), installer, &setup.resources, cancel)?;
                return Ok(Ensured::Upgrade(Box::new(OfficialUpgrade {
                    plugin_id: id.to_owned(),
                    review,
                })));
            }
        }
        let approval = || Approval {
            digest,
            grants: previous.as_ref().map_or_else(
                || manifest.permissions.iter().copied().collect(),
                |p| {
                    p.grants
                        .iter()
                        .copied()
                        .filter(|c| manifest.permissions.contains(c))
                        .collect()
                },
            ),
            network: manifest.network.clone(),
            subtitle_transfer: manifest_subtitle_transfer.clone(),
            previous: previous
                .as_ref()
                .map(|p| (p.installation_id.clone(), p.digest)),
        };
        let install_now = |installer: &mut Installer, parsed: Option<Package>| match parsed {
            Some(pkg) => installer.install_bundled_package(bytes, pkg, approval()),
            None => installer.install_bundled(bytes, approval()),
        };
        let installed = match previous.as_ref() {
            Some(record) if record.digest == digest => {
                // Verify the persisted object too; a missing/tampered package is
                // surfaced, never silently trusted because the record matched.
                if installer
                    .verify_bundled_object(record, bytes, manifest)
                    .is_ok()
                {
                    record.clone()
                } else if installer.load(record).is_err() {
                    // Reconstruct a missing immutable object. Existing corrupt
                    // objects still fail Installer's collision verification.
                    install_now(installer, parsed_package)?
                } else {
                    record.clone()
                }
            }
            _ => install_now(installer, parsed_package)?,
        };
        Ok(Ensured::Ready(Box::new(installed), meta))
    }
}
fn hex(value: &str) -> Result<[u8; 32], ErrorCode> {
    if value.len() != 64
        || !value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(ErrorCode::InvalidArgument);
    }
    let mut out = [0; 32];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&value[i * 2..i * 2 + 2], 16)
            .map_err(|_| ErrorCode::InvalidArgument)?;
    }
    Ok(out)
}

#[cfg(test)]
mod tests;
