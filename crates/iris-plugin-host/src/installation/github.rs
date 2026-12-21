//! Same-origin GitHub plugin upgrade evaluation, capability/network escalation
//! gating, and persistent GitHub update policy mutations.

use std::collections::BTreeSet;

use iris_api::v2::{Capability, ErrorCode, MESSAGE_LIMIT};
use iris_base::rt::CancelToken;

use super::{Approval, INSTALL_LOCK_TIMEOUT, Installed, Installer, Review};
use crate::{
    github::{GithubSourceRecord, is_strictly_newer_version},
    package::{Package, Provenance},
    services::Resources,
};

pub(crate) enum GithubUpgradeDecision {
    Applied {
        installed: Box<Installed>,
        version: String,
    },
    Escalated {
        plugin_id: String,
        version: String,
        new_permissions: Vec<Capability>,
        network_changed: bool,
        prior_manifest_unavailable: bool,
        review: Option<Box<Review>>,
    },
    UpToDate,
}

impl Installer {
    pub(crate) fn update_github_policy(
        &self,
        id: &str,
        auto_update: bool,
        unpin: bool,
    ) -> Result<Installed, ErrorCode> {
        if !iris_api::is_valid_id(id) {
            return Err(ErrorCode::InvalidArgument);
        }
        if self.is_bundled(id) {
            return Err(ErrorCode::Denied);
        }
        let _lock = iris_core::fs_util::lock_file_with_timeout(
            &self.root.join("install.lock"),
            INSTALL_LOCK_TIMEOUT,
        )
        .map_err(|e| {
            if e.kind() == std::io::ErrorKind::WouldBlock {
                ErrorCode::Backpressure
            } else {
                ErrorCode::IoError
            }
        })?;
        let mut record = self.record(id)?.ok_or(ErrorCode::StaleHandle)?;
        let Some(gh) = record.github.as_mut() else {
            return Err(ErrorCode::InvalidArgument);
        };
        if unpin {
            gh.pinned_tag = None;
        }
        gh.auto_update = auto_update;
        let json = serde_json::to_vec(&record).map_err(|_| ErrorCode::Internal)?;
        if json.len() > MESSAGE_LIMIT {
            return Err(ErrorCode::QuotaExceeded);
        }
        iris_core::fs_util::atomic_write_private(
            &self.root.join("installed").join(format!("{id}.json")),
            &json,
        )
        .map_err(|_| ErrorCode::IoError)?;
        Ok(record)
    }

    /// Validates, Wasm-compiles, and applies a same-origin GitHub plugin update if
    /// capabilities and static network rules have not expanded; otherwise returns
    /// [`GithubUpgradeDecision::Escalated`] holding a pre-compiled [`Review`].
    #[cfg(test)]
    pub(crate) fn apply_or_review_github_upgrade(
        &self,
        bytes: Vec<u8>,
        github: GithubSourceRecord,
        manual: bool,
        resources: &Resources,
        cancel: &CancelToken,
    ) -> Result<GithubUpgradeDecision, ErrorCode> {
        self.apply_or_review_github_upgrade_detailed(bytes, github, manual, resources, cancel)
            .map_err(|(err, _)| err)
    }

    pub(crate) fn apply_or_review_github_upgrade_detailed(
        &self,
        bytes: Vec<u8>,
        github: GithubSourceRecord,
        manual: bool,
        resources: &Resources,
        cancel: &CancelToken,
    ) -> Result<GithubUpgradeDecision, (ErrorCode, Option<String>)> {
        if !github.validate() {
            return Err((ErrorCode::InvalidArgument, None));
        }
        let package = Package::from_zip_detailed(&bytes, Provenance::User)
            .map_err(|err| (err.code, err.format_summary()))?;
        let plugin_id = package.manifest.id.clone();
        if self.is_bundled(&plugin_id) {
            return Err((ErrorCode::Denied, None));
        }
        let prior = self
            .record(&plugin_id)
            .map_err(|err| (err, None))?
            .ok_or((ErrorCode::StaleHandle, None))?;
        let prior_gh = prior.github.as_ref().ok_or((ErrorCode::Denied, None))?;
        if !prior_gh.owner.eq_ignore_ascii_case(&github.owner)
            || !prior_gh.repo.eq_ignore_ascii_case(&github.repo)
        {
            return Err((ErrorCode::Denied, None));
        }
        if prior.digest == package.digest {
            return Ok(GithubUpgradeDecision::UpToDate);
        }
        if !manual && (!prior_gh.auto_update || prior_gh.is_pinned()) {
            log::info!("Automatic update cancelled (policy changed): {plugin_id}");
            return Err((ErrorCode::Cancelled, None));
        }
        let mut updated_github = prior_gh.as_ref().clone();
        updated_github.release_tag = github.release_tag;
        updated_github.archive_sha256 = github.archive_sha256;
        let prior_manifest = self.read_manifest(&prior);
        if let Some(pm) = &prior_manifest
            && !is_strictly_newer_version(&package.manifest.version, &pm.version)
        {
            return Ok(GithubUpgradeDecision::UpToDate);
        }
        let compat = package
            .manifest
            .check_api_compatibility(iris_api::PLUGIN_API_VERSION);
        if !compat.is_compatible() {
            if !manual {
                log::info!(
                    "Skipping automatic GitHub upgrade for {plugin_id}: incompatible plugin API version"
                );
                return Ok(GithubUpgradeDecision::UpToDate);
            }
            let msg = crate::format_api_incompatibility(&compat, crate::github::error_locale());
            return Err((ErrorCode::Unsupported, msg));
        }

        let prior_declared: BTreeSet<Capability> = prior_manifest
            .as_ref()
            .map(|m| m.permissions.iter().copied().collect())
            .unwrap_or_else(|| prior.grants.clone());
        let new_permissions: Vec<Capability> = package
            .manifest
            .permissions
            .iter()
            .copied()
            .filter(|cap| !prior.grants.contains(cap) && !prior_declared.contains(cap))
            .collect();
        let network_changed = prior.network != package.manifest.network;
        let manifest_subtitle_transfer =
            crate::url_resolver::canonicalize_optional_subtitle_transfer(
                package.manifest.subtitle_transfer.as_ref(),
            )
            .map_err(|err| (err, None))?;
        let subtitle_transfer_changed = prior.subtitle_transfer != manifest_subtitle_transfer;
        let network_or_transfer_changed = network_changed || subtitle_transfer_changed;

        let prior_manifest_unavailable = prior_manifest.is_none();
        if prior_manifest_unavailable || !new_permissions.is_empty() || network_or_transfer_changed
        {
            let version = package.manifest.version.clone();
            drop(package);
            // Only build and retain a compiled Review when the user explicitly opened
            // the upgrade (manual=true). Background checks emit lightweight metadata and
            // re-download + verify SHA-256 on demand so unopened upgrades hold zero bytes.
            let review = if manual {
                let mut review =
                    Review::from_github_detailed(bytes, updated_github, self, resources, cancel)?;
                // Bind the synthesized policy to the same snapshot checked at commit.
                review.bind_github_upgrade_previous(prior);
                Some(Box::new(review))
            } else {
                None
            };
            return Ok(GithubUpgradeDecision::Escalated {
                plugin_id,
                version,
                new_permissions,
                network_changed: network_or_transfer_changed,
                prior_manifest_unavailable,
                review,
            });
        }

        // Compile and verify Wasm bytecode BEFORE modifying installation state on disk.
        if let Some(wasm) = package.wasm() {
            let _ = resources
                .engine
                .compile(wasm, cancel)
                .map_err(|err| (err, None))?;
        }
        if cancel.is_cancelled() {
            return Err((ErrorCode::Cancelled, None));
        }

        let grants: BTreeSet<Capability> = prior
            .grants
            .iter()
            .copied()
            .filter(|cap| package.manifest.permissions.contains(cap))
            .collect();
        let version = package.manifest.version.clone();
        let digest = package.digest;
        let network = prior.network.clone();
        let subtitle_transfer = prior.subtitle_transfer.clone();
        let prev_pin = Some((prior.installation_id.clone(), prior.digest));

        let installed = self
            .install_package(
                &bytes,
                package,
                super::InstallPackageOptions {
                    approval: Approval {
                        digest,
                        grants,
                        network,
                        subtitle_transfer,
                        previous: prev_pin,
                    },
                    provenance: Provenance::User,
                    github: Some(updated_github),
                    expected: Some(super::InstallationState::active(prior)),
                },
                |_| Err(ErrorCode::StaleHandle),
            )
            .map_err(|error| {
                // The locked commit detected a changed record; report Cancelled if policy now blocks automatic updates.
                let err = if !manual
                    && error == ErrorCode::StaleHandle
                    && self
                        .record(&plugin_id)
                        .ok()
                        .flatten()
                        .and_then(|record| record.github)
                        .is_some_and(|gh| !gh.auto_update || gh.is_pinned())
                {
                    log::info!("Automatic update cancelled (policy changed): {plugin_id}");
                    ErrorCode::Cancelled
                } else {
                    error
                };
                (err, None)
            })?;
        Ok(GithubUpgradeDecision::Applied {
            installed: Box::new(installed),
            version,
        })
    }
}

#[cfg(test)]
mod tests;
