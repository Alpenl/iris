//! Host-embedded official archives and pins. No installation-directory file can
//! declare itself official. Bootstrap runs on the coordinator's disk worker.
pub(crate) mod smoke;
use super::{
    installation::{
        Approval, InstallationEntry, Installed, Installer, PackageMetadata, RecoveryPins, Review,
    },
    json_error,
    package::{OfficialPin, OfficialPins, Package, Provenance},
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
// Only the host build can authorize recovery archives. The release gate
// regenerates this set from immutable, API-compatible distribution tags.
const ROLLBACK_INDEX: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../Resources/PluginRollback.json"
));

pub(crate) fn recovery_pins() -> Result<RecoveryPins, ErrorCode> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct RecoveryIndex {
        schema: u32,
        packages: Vec<Entry>,
    }
    let index: RecoveryIndex =
        iris_core::bounded_json::decode(ROLLBACK_INDEX, 256 * 1024).map_err(json_error)?;
    if index.schema != 1 {
        return Err(ErrorCode::InvalidArgument);
    }
    let mut pins = BTreeMap::new();
    for entry in index.packages {
        let pin = entry.pin()?;
        if pins.insert((entry.id, pin.content), pin).is_some() {
            return Err(ErrorCode::InvalidArgument);
        }
    }
    if !["iris.guides", WEBDAV_PLUGIN_ID]
        .iter()
        .all(|id| pins.keys().any(|(key, _)| key == id))
    {
        return Err(ErrorCode::InvalidArgument);
    }
    Ok(pins)
}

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

impl Entry {
    fn pin(&self) -> Result<OfficialPin, ErrorCode> {
        if !matches!(self.id.as_str(), "iris.guides" | WEBDAV_PLUGIN_ID)
            || self.file != format!("{}.irisplugin", self.id)
            || self.version.is_empty()
        {
            return Err(ErrorCode::InvalidArgument);
        }
        Ok(OfficialPin {
            version: self.version.clone(),
            archive: hex(&self.sha256)?,
            content: hex(&self.content_sha256)?,
        })
    }
}

#[derive(Clone)]
struct Pin {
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
    pins: OfficialPins,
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
            if pins.insert(entry.id.clone(), entry.pin()?).is_some() {
                return Err(ErrorCode::InvalidArgument);
            }
            entries.insert(
                entry.id,
                Pin {
                    bytes: Cow::Borrowed(raw),
                    verified: Arc::new(OnceLock::new()),
                },
            );
        }
        Ok(Self { pins, entries })
    }
    pub(crate) fn pins(&self) -> OfficialPins {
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
            let package = Package::from_zip(bytes, Provenance::Bundled(&self.pins))?;
            if package.manifest.id != id {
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
        // A failed candidate stays suspended across rescans and restarts. Resume
        // the rollback if the process stopped between failure and record commit.
        if let Some(record) = previous.as_ref()
            && installer.candidate_suspended(id, &record.installation_id)?
        {
            let recovered =
                if record.commit_state == crate::installation::UpdateCommitState::PendingFirstUse {
                    let restored = installer.rollback_failed_update(record)?;
                    if restored.is_none() && record.digest != digest {
                        return Err(ErrorCode::Denied);
                    }
                    restored
                } else if record.digest != digest {
                    Some(record.clone())
                } else {
                    None
                };
            if let Some(restored) = recovered {
                let package = installer.verified_package(&restored)?;
                let assets = package.assets();
                return Ok(Ensured::Ready(
                    Box::new(restored),
                    PackageMetadata {
                        manifest: Arc::new(package.manifest),
                        workbench: package.workbench,
                        assets,
                    },
                ));
            }
        }
        // An application update does not silently enlarge an existing grant.
        // Expanded official manifests route through explicit host review/approval.
        if let Some(p) = previous.as_ref()
            && p.digest != digest
        {
            let prior_declared = installer
                .read_prior_permissions(p)
                .unwrap_or_else(|| p.grants.clone());
            if p.network != manifest.network
                || p.local_files != manifest.local_files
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
            local_files: manifest.local_files.clone(),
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
                    .root()
                    .join("objects")
                    .join(&record.object)
                    .try_exists()
                    .map_err(|_| ErrorCode::IoError)?
                {
                    installer.verify_bundled_object(record, bytes, manifest)?;
                    record.clone()
                } else {
                    install_now(installer, parsed_package)?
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
