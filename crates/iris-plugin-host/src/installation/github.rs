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
        review: Box<Review>,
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
    pub(crate) fn apply_or_review_github_upgrade(
        &self,
        bytes: Vec<u8>,
        github: GithubSourceRecord,
        resources: &Resources,
        cancel: &CancelToken,
    ) -> Result<GithubUpgradeDecision, ErrorCode> {
        if !github.validate() {
            return Err(ErrorCode::InvalidArgument);
        }
        let package = Package::from_zip(&bytes, Provenance::User)?;
        let plugin_id = package.manifest.id.clone();
        if self.is_bundled(&plugin_id) {
            return Err(ErrorCode::Denied);
        }
        let prior = self.record(&plugin_id)?.ok_or(ErrorCode::StaleHandle)?;
        let prior_gh = prior.github.as_ref().ok_or(ErrorCode::Denied)?;
        if !prior_gh.owner.eq_ignore_ascii_case(&github.owner)
            || !prior_gh.repo.eq_ignore_ascii_case(&github.repo)
        {
            return Err(ErrorCode::Denied);
        }
        let prior_manifest = self.read_prior_manifest(&prior);
        if let Some(pm) = &prior_manifest
            && !is_strictly_newer_version(&package.manifest.version, &pm.version)
        {
            return Ok(GithubUpgradeDecision::UpToDate);
        }
        if prior.digest == package.digest {
            return Ok(GithubUpgradeDecision::UpToDate);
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

        if !new_permissions.is_empty() || network_changed {
            let version = package.manifest.version.clone();
            drop(package);
            let review = Review::from_github(bytes, github, self, resources, cancel)?;
            return Ok(GithubUpgradeDecision::Escalated {
                plugin_id,
                version,
                new_permissions,
                network_changed,
                review: Box::new(review),
            });
        }

        // Compile and verify Wasm bytecode BEFORE modifying installation state on disk.
        if let Some(wasm) = package.wasm() {
            let _ = resources.engine.compile(wasm, cancel)?;
        }
        if cancel.is_cancelled() {
            return Err(ErrorCode::Cancelled);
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
        let prev_pin = Some((prior.installation_id.clone(), prior.digest));
        drop(package);

        let (installed, _) = self.install_reviewed_with_github(
            &bytes,
            Approval {
                digest,
                grants,
                network,
                previous: prev_pin,
            },
            false,
            Some(github),
            Some(&Some(prior)),
            None,
        )?;
        Ok(GithubUpgradeDecision::Applied {
            installed: Box::new(installed),
            version,
        })
    }
}
