use super::{Approval, ArchivedIdentity, InstallationState, Installed, Installer};
use crate::{
    engine::CompiledModule,
    github::GithubSourceRecord,
    instance::next_id,
    ledger::{Reservation, Resource},
    package::{Package, Provenance},
    services::Resources,
};
use iris_api::v2::{Capability, ErrorCode, Manifest};
use iris_base::rt::{CancelToken, Deadline};
use std::{collections::BTreeSet, path::Path, sync::Arc, time::Duration};

/// A reviewed archive is immutable in memory. Compilation checks the module
/// without executing start/init before the user authorizes installation.
pub(crate) struct Review {
    manifest: Manifest,
    digest: [u8; 32],
    state: InstallationState,
    github: Option<GithubSourceRecord>,
    bytes: Vec<u8>,
    bundled: bool,
    _module: Option<Arc<CompiledModule>>,
    expires: Deadline,
    _lease: Reservation,
}
pub(super) fn check_manifest_api_compat(
    manifest: &Manifest,
) -> Result<(), (ErrorCode, Option<String>)> {
    let compat = manifest.check_api_compatibility(iris_api::PLUGIN_API_VERSION);
    if compat.is_compatible() {
        Ok(())
    } else {
        let msg = crate::format_api_incompatibility(&compat, crate::github::error_locale());
        Err((ErrorCode::Unsupported, msg))
    }
}

impl Review {
    /// Background worker only. The coordinator bounds pending reviews to two.
    #[cfg(test)]
    pub(crate) fn read(
        path: &Path,
        installer: &Installer,
        resources: &Resources,
        cancel: &CancelToken,
    ) -> Result<Self, ErrorCode> {
        Self::read_detailed(path, installer, resources, cancel).map_err(|(err, _)| err)
    }
    pub(crate) fn read_detailed(
        path: &Path,
        installer: &Installer,
        resources: &Resources,
        cancel: &CancelToken,
    ) -> Result<Self, (ErrorCode, Option<String>)> {
        if cancel.is_cancelled() {
            return Err((ErrorCode::Cancelled, None));
        }
        let bytes = Installer::read_candidate(path).map_err(|err| (err, None))?;
        Self::from_bytes_detailed(bytes, None, installer, resources, cancel, false)
    }
    pub(crate) fn from_bundled(
        bytes: Vec<u8>,
        installer: &Installer,
        resources: &Resources,
        cancel: &CancelToken,
    ) -> Result<Self, ErrorCode> {
        Self::from_bytes_detailed(bytes, None, installer, resources, cancel, true)
            .map_err(|(err, _)| err)
    }
    #[cfg(test)]
    pub(crate) fn from_github(
        bytes: Vec<u8>,
        github: GithubSourceRecord,
        installer: &Installer,
        resources: &Resources,
        cancel: &CancelToken,
    ) -> Result<Self, ErrorCode> {
        Self::from_github_detailed(bytes, Some(github), installer, resources, cancel)
            .map_err(|(err, _)| err)
    }
    pub(crate) fn from_github_detailed(
        bytes: Vec<u8>,
        github: Option<GithubSourceRecord>,
        installer: &Installer,
        resources: &Resources,
        cancel: &CancelToken,
    ) -> Result<Self, (ErrorCode, Option<String>)> {
        if github.as_ref().is_some_and(|source| !source.validate()) {
            return Err((ErrorCode::InvalidArgument, None));
        }
        Self::from_bytes_detailed(bytes, github, installer, resources, cancel, false)
    }
    pub(super) fn from_bytes_detailed(
        bytes: Vec<u8>,
        github: Option<GithubSourceRecord>,
        installer: &Installer,
        resources: &Resources,
        cancel: &CancelToken,
        bundled: bool,
    ) -> Result<Self, (ErrorCode, Option<String>)> {
        if cancel.is_cancelled() {
            return Err((ErrorCode::Cancelled, None));
        }
        let owner = format!("package-review-{}", next_id().map_err(|err| (err, None))?);
        let scratch = (bytes.len() as u64)
            .min(super::PACKAGE_LIMIT as u64)
            .saturating_mul(2)
            .max(2 << 20);
        let mut lease = resources
            .ledger
            .reserve(&owner, &[(Resource::HostBytes, scratch)])
            .map_err(|err| (err, None))?;
        let provenance = if bundled {
            Provenance::Bundled(installer.bundled_pins())
        } else {
            Provenance::User
        };
        let package = Package::from_zip_detailed(&bytes, provenance)
            .map_err(|err| (err.code, err.format_summary()))?;
        check_manifest_api_compat(&package.manifest)?;
        let module = package
            .wasm()
            .map(|wasm| resources.engine.compile(wasm, cancel))
            .transpose()
            .map_err(|err| (err, None))?;
        if cancel.is_cancelled() {
            return Err((ErrorCode::Cancelled, None));
        }
        let state = installer
            .installation_state(&package.manifest.id)
            .map_err(|err| (err, None))?;
        let manifest = package.manifest.clone();
        let digest = package.digest;
        drop(package);
        lease
            .replace(&[(Resource::HostBytes, bytes.capacity() as u64 + (2 << 20))])
            .map_err(|err| (err, None))?;
        Ok(Self {
            manifest,
            digest,
            state,
            github,
            bytes,
            bundled,
            _module: module,
            expires: Deadline::after(Duration::from_secs(300)),
            _lease: lease,
        })
    }
    pub(crate) fn bind_upgrade_previous(&mut self, previous: Installed) {
        self.state.current = Some(previous);
    }
    pub(crate) fn manifest(&self) -> &Manifest {
        &self.manifest
    }
    pub(crate) fn digest(&self) -> [u8; 32] {
        self.digest
    }
    pub(crate) fn previous(&self) -> Option<&Installed> {
        self.state.current.as_ref()
    }
    pub(crate) fn archived(&self) -> Option<&ArchivedIdentity> {
        self.state.archived.as_ref()
    }
    pub(crate) fn github(&self) -> Option<&GithubSourceRecord> {
        self.github.as_ref()
    }
    pub(crate) fn is_bundled(&self) -> bool {
        self.bundled
    }
    pub(crate) fn is_bundled_upgrade(&self) -> bool {
        self.bundled && self.previous().is_some()
    }
    pub(crate) fn refresh_expiry(&mut self) {
        self.expires = Deadline::after(Duration::from_secs(300));
    }
    /// Bundled upgrades authorize changes to the existing installation. They
    /// never replace its identity. Restoring an archive still requires opt-in.
    pub(crate) fn approve_with_cleanup(
        self,
        installer: &mut Installer,
        grants: BTreeSet<Capability>,
        keep_identity: bool,
        remove_data: impl FnOnce(&str) -> Result<(), ErrorCode>,
    ) -> Result<Installed, ErrorCode> {
        if self.expires.is_expired() {
            return Err(ErrorCode::StaleHandle);
        }
        let previous = if self.is_bundled_upgrade() || keep_identity {
            let (id, digest) = self.state.identity().ok_or(ErrorCode::StaleHandle)?;
            Some((id.to_owned(), digest))
        } else {
            None
        };
        let provenance = if self.bundled {
            Provenance::Bundled(installer.bundled_pins())
        } else {
            Provenance::User
        };
        let subtitle_transfer = crate::url_resolver::canonicalize_optional_subtitle_transfer(
            self.manifest.subtitle_transfer.as_ref(),
        )?;
        installer.install_from(
            &self.bytes,
            Approval {
                digest: self.digest,
                grants,
                network: self.manifest.network,
                local_files: self.manifest.local_files,
                subtitle_transfer,
                previous,
            },
            provenance,
            self.github,
            Some(self.state),
            remove_data,
        )
    }
}

#[cfg(test)]
mod tests;
