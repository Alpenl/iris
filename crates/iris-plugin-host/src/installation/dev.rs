//! Local plugin directory review and hot-reload with capability/network
//! escalation gating. Release builds reach it only through the user-enabled
//! developer mode (`Settings::plugin_developer_mode`, checked in `iris-app`).

use std::path::Path;

use iris_api::v2::{Capability, ErrorCode};
use iris_base::rt::CancelToken;

use super::{Installed, Installer, Review};
use crate::{
    instance::next_id,
    ledger::{Ledger, Reservation, Resource},
    package::{
        EXPANDED_LIMIT, PACKAGE_LIMIT, Package, Provenance, is_symlink_or_reparse,
        open_regular_nofollow, read_bounded,
    },
    services::Resources,
};

pub(crate) enum DevReloadDecision {
    Applied {
        installed: Box<Installed>,
        version: String,
    },
    Escalated {
        plugin_id: String,
        version: String,
        new_permissions: Vec<Capability>,
        network_changed: bool,
        local_files_changed: bool,
        subtitle_transfer_changed: bool,
        prior_manifest_unavailable: bool,
        review: Box<Review>,
    },
}

#[cfg(test)]
pub(crate) fn load_dev_candidate(
    path: &Path,
    ledger: &Ledger,
) -> Result<(Package, Vec<u8>, Reservation), ErrorCode> {
    load_dev_candidate_detailed(path, ledger).map_err(|(err, _)| err)
}

pub(crate) type LoadedDevCandidate = (Package, Vec<u8>, Reservation);
pub(crate) type DetailedLoadError = (ErrorCode, Option<String>);

pub(crate) fn load_dev_candidate_detailed(
    path: &Path,
    ledger: &Ledger,
) -> Result<LoadedDevCandidate, DetailedLoadError> {
    let meta = std::fs::symlink_metadata(path).map_err(|_| (ErrorCode::IoError, None))?;
    if is_symlink_or_reparse(&meta) {
        return Err((ErrorCode::Unsupported, None));
    }
    let owner = format!("dev-candidate-{}", next_id().map_err(|e| (e, None))?);
    let mut lease = ledger
        .reserve(
            &owner,
            &[(Resource::HostBytes, (EXPANDED_LIMIT + PACKAGE_LIMIT) as u64)],
        )
        .map_err(|e| (e, None))?;
    if meta.is_dir() {
        let package =
            Package::from_dev_dir_detailed(path).map_err(|err| (err.code, err.format_summary()))?;
        let bytes = package.to_stored_zip().map_err(|e| (e, None))?;
        lease
            .replace(&[(Resource::HostBytes, (bytes.capacity() as u64).max(4096))])
            .map_err(|e| (e, None))?;
        let package = package.account(ledger, &owner).map_err(|e| (e, None))?;
        Ok((package, bytes, lease))
    } else if meta.is_file() {
        let file = open_regular_nofollow(path).map_err(|e| (e, None))?;
        let bytes = read_bounded(file, PACKAGE_LIMIT).map_err(|e| (e, None))?;
        let package = Package::from_zip_detailed(&bytes, Provenance::User)
            .map_err(|err| (err.code, err.format_summary()))?;
        lease
            .replace(&[(Resource::HostBytes, (bytes.capacity() as u64).max(4096))])
            .map_err(|e| (e, None))?;
        let package = package.account(ledger, &owner).map_err(|e| (e, None))?;
        Ok((package, bytes, lease))
    } else {
        Err((ErrorCode::Unsupported, None))
    }
}

impl Installer {
    /// Validates, Wasm-compiles, and builds a standard Host Permission [`Review`]
    /// from a local dev plugin directory or `.irisplugin` file.
    #[cfg(test)]
    pub(crate) fn review_dev_path(
        &self,
        path: &Path,
        resources: &Resources,
        cancel: &CancelToken,
    ) -> Result<Review, ErrorCode> {
        self.review_dev_path_detailed(path, resources, cancel)
            .map_err(|(err, _)| err)
    }

    pub(crate) fn review_dev_path_detailed(
        &self,
        path: &Path,
        resources: &Resources,
        cancel: &CancelToken,
    ) -> Result<Review, (ErrorCode, Option<String>)> {
        if cancel.is_cancelled() {
            return Err((ErrorCode::Cancelled, None));
        }
        let (package, bytes, _lease) = load_dev_candidate_detailed(path, &resources.ledger)?;
        super::review::check_manifest_api_compat(&package.manifest)?;
        drop(package);
        Review::from_bytes_detailed(bytes, None, self, resources, cancel, false)
    }

    /// Validates, Wasm-compiles, and hot-reloads an already-installed user plugin
    /// from a local dev directory (or `.irisplugin` file) when permissions and
    /// static network rules have not expanded; otherwise returns
    /// [`DevReloadDecision::Escalated`] holding a pre-compiled [`Review`].
    #[cfg(test)]
    pub(crate) fn apply_or_review_dev_reload(
        &self,
        expected_plugin_id: &str,
        path: &Path,
        resources: &Resources,
        cancel: &CancelToken,
    ) -> Result<DevReloadDecision, ErrorCode> {
        self.apply_or_review_dev_reload_detailed(expected_plugin_id, path, resources, cancel)
            .map_err(|(err, _)| err)
    }

    pub(crate) fn apply_or_review_dev_reload_detailed(
        &self,
        expected_plugin_id: &str,
        path: &Path,
        resources: &Resources,
        cancel: &CancelToken,
    ) -> Result<DevReloadDecision, (ErrorCode, Option<String>)> {
        if cancel.is_cancelled() {
            return Err((ErrorCode::Cancelled, None));
        }
        if !iris_api::is_valid_id(expected_plugin_id) {
            return Err((ErrorCode::InvalidArgument, None));
        }
        if self.is_bundled(expected_plugin_id) {
            return Err((ErrorCode::Denied, None));
        }
        let (package, bytes, _lease) = load_dev_candidate_detailed(path, &resources.ledger)?;
        let plugin_id = package.manifest.id.clone();
        if plugin_id != expected_plugin_id {
            return Err((ErrorCode::InvalidArgument, None));
        }
        if self.is_bundled(&plugin_id) {
            return Err((ErrorCode::Denied, None));
        }
        super::review::check_manifest_api_compat(&package.manifest)?;
        let prior = self
            .record(&plugin_id)
            .map_err(|err| (err, None))?
            .ok_or((ErrorCode::StaleHandle, None))?;
        let prior_manifest = self.read_manifest(&prior);
        let escalation =
            Self::evaluate_upgrade_escalation(&prior, prior_manifest.as_ref(), &package.manifest)
                .map_err(|err| (err, None))?;

        if escalation.requires_review() {
            let version = package.manifest.version.clone();
            drop(package);
            let mut review =
                Review::from_bytes_detailed(bytes, None, self, resources, cancel, false)?;
            review.bind_upgrade_previous(prior);
            return Ok(DevReloadDecision::Escalated {
                plugin_id,
                version,
                new_permissions: escalation.new_permissions,
                network_changed: escalation.network_changed,
                local_files_changed: escalation.local_files_changed,
                subtitle_transfer_changed: escalation.subtitle_transfer_changed,
                prior_manifest_unavailable: escalation.prior_manifest_unavailable,
                review: Box::new(review),
            });
        }

        let version = package.manifest.version.clone();
        let installed = self
            .commit_in_place_upgrade(&bytes, package, prior, None, resources, cancel)
            .map_err(|err| (err, None))?;
        Ok(DevReloadDecision::Applied {
            installed: Box::new(installed),
            version,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::super::random_identity;
    use super::*;
    use iris_api::v2::{HostRule, MESSAGE_LIMIT, NetworkDeclaration};
    use std::{collections::BTreeSet, path::PathBuf};

    struct DevRig {
        installer: Installer,
        resources: Resources,
        root: PathBuf,
    }

    impl DevRig {
        fn new() -> Self {
            let root = std::env::temp_dir()
                .join(format!("iris-dev-sideload-{}", random_identity().unwrap()));
            std::fs::create_dir_all(&root).unwrap();
            let resources = Resources::new().unwrap();
            let installer = Installer::new(
                root.join("plugins"),
                root.join("state"),
                resources.ledger.clone(),
            );
            Self {
                installer,
                resources,
                root,
            }
        }

        fn dir(&self, name: &str) -> PathBuf {
            let p = self.root.join(name);
            let _ = std::fs::remove_dir_all(&p);
            std::fs::create_dir_all(&p).unwrap();
            p
        }
    }

    impl Drop for DevRig {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    fn minimal_wasm(marker: i32) -> Vec<u8> {
        wat::parse_str(format!(
            r#"(module
                (memory (export "memory") 1 4)
                (func (export "iris_abi_version") (result i32) i32.const 2)
                (func (export "iris_alloc") (param i32) (result i32) i32.const 1024)
                (func (export "iris_dealloc") (param i32 i32))
                (func (export "iris_on_event") (param i32 i32) (result i64)
                    (drop (i32.const {marker}))
                    i64.const 0)
            )"#
        ))
        .unwrap()
    }

    fn write_dev_plugin(
        dir: &Path,
        id: &str,
        version: &str,
        permissions: &[&str],
        network: Option<NetworkDeclaration>,
        wasm_marker: i32,
    ) {
        let mut manifest = serde_json::json!({
            "id": id,
            "name": "Dev Test Plugin",
            "version": version,
            "api_version": iris_api::PLUGIN_API_VERSION,
            "protocol": 2,
            "abi": 2,
            "entry": "plugin.wasm",
            "permissions": permissions,
        });
        if let Some(net) = network {
            manifest["network"] = serde_json::to_value(net).unwrap();
        }
        std::fs::write(
            dir.join("plugin.json"),
            serde_json::to_vec(&manifest).unwrap(),
        )
        .unwrap();
        std::fs::write(dir.join("plugin.wasm"), minimal_wasm(wasm_marker)).unwrap();
    }

    #[test]
    fn from_dev_dir_rejects_symlinks_reserved_ids_stray_files_and_oversized_entries() {
        let rig = DevRig::new();

        // Valid dev dir with assets roundtrips digest identically with stored zip.
        let good = rig.dir("good");
        write_dev_plugin(&good, "vendor.demo", "0.1.0", &["ui_status"], None, 1);
        std::fs::create_dir_all(good.join("assets")).unwrap();
        std::fs::write(good.join("assets/readme.txt"), b"hello").unwrap();
        let pkg = Package::from_dev_dir(&good).unwrap();
        let zipped = pkg.to_stored_zip().unwrap();
        let from_zip = Package::from_zip(&zipped, Provenance::User).unwrap();
        assert_eq!(pkg.digest, from_zip.digest);

        // Reserved iris.* ID is rejected under User provenance.
        let official = rig.dir("official");
        write_dev_plugin(&official, "iris.fake", "0.1.0", &[], None, 1);
        assert!(matches!(
            Package::from_dev_dir(&official),
            Err(ErrorCode::Denied)
        ));

        // Stray non-package file is rejected.
        let stray = rig.dir("stray");
        write_dev_plugin(&stray, "vendor.stray", "0.1.0", &[], None, 1);
        std::fs::write(stray.join("Cargo.toml"), b"[package]\n").unwrap();
        assert!(matches!(
            Package::from_dev_dir(&stray),
            Err(ErrorCode::Unsupported)
        ));

        // Reserved Windows stem in assets is rejected by validate_path.
        let bad_path = rig.dir("bad-path");
        write_dev_plugin(&bad_path, "vendor.badpath", "0.1.0", &[], None, 1);
        // On Windows 10 an ordinary CON.txt path can write to the console
        // without creating a directory entry. Canonicalize the existing
        // parent to obtain a verbatim path before appending the reserved name.
        let assets = bad_path.join("assets");
        std::fs::create_dir_all(&assets).unwrap();
        let reserved = assets.canonicalize().unwrap().join("CON.txt");
        std::fs::write(&reserved, b"x").unwrap();
        assert!(reserved.is_file());
        assert!(matches!(
            Package::from_dev_dir(&bad_path),
            Err(ErrorCode::InvalidArgument)
        ));

        // Oversized manifest exceeds MESSAGE_LIMIT.
        let huge = rig.dir("huge");
        std::fs::write(huge.join("plugin.json"), vec![b' '; MESSAGE_LIMIT + 1]).unwrap();
        std::fs::write(huge.join("plugin.wasm"), minimal_wasm(1)).unwrap();
        assert!(matches!(
            Package::from_dev_dir(&huge),
            Err(ErrorCode::QuotaExceeded)
        ));

        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;

            // Symlink inside assets/ is rejected.
            let linked_asset = rig.dir("linked-asset");
            write_dev_plugin(&linked_asset, "vendor.sym1", "0.1.0", &[], None, 1);
            std::fs::create_dir_all(linked_asset.join("assets")).unwrap();
            let outside = rig.root.join("outside.txt");
            std::fs::write(&outside, b"secret").unwrap();
            symlink(&outside, linked_asset.join("assets/escape.txt")).unwrap();
            assert!(matches!(
                Package::from_dev_dir(&linked_asset),
                Err(ErrorCode::Unsupported)
            ));

            // Symlink as plugin.wasm is rejected.
            let linked_wasm = rig.dir("linked-wasm");
            write_dev_plugin(&linked_wasm, "vendor.sym2", "0.1.0", &[], None, 1);
            std::fs::remove_file(linked_wasm.join("plugin.wasm")).unwrap();
            symlink(&outside, linked_wasm.join("plugin.wasm")).unwrap();
            assert!(matches!(
                Package::from_dev_dir(&linked_wasm),
                Err(ErrorCode::Unsupported)
            ));

            // Symlink as root dev dir is rejected.
            let linked_root = rig.root.join("linked-root");
            symlink(&good, &linked_root).unwrap();
            assert!(matches!(
                Package::from_dev_dir(&linked_root),
                Err(ErrorCode::Unsupported)
            ));
        }
    }

    #[test]
    fn dev_reload_preserves_installation_id_on_same_or_shrunk_grants() {
        let mut rig = DevRig::new();
        let dev = rig.dir("dev-plugin");
        write_dev_plugin(
            &dev,
            "vendor.hot",
            "0.1.0",
            &["read_state", "ui_status"],
            None,
            1,
        );

        // Uninstalled plugin cannot bypass first-install Host Permission Review.
        assert!(matches!(
            rig.installer.apply_or_review_dev_reload(
                "vendor.hot",
                &dev,
                &rig.resources,
                &CancelToken::new(),
            ),
            Err(ErrorCode::StaleHandle)
        ));

        // First install through standard Review.
        let review = rig
            .installer
            .review_dev_path(&dev, &rig.resources, &CancelToken::new())
            .unwrap();
        let grants = BTreeSet::from([Capability::ReadState, Capability::UiStatus]);
        let first = review
            .approve_with_cleanup(&mut rig.installer, grants, false, |_| {
                panic!("unexpected purge")
            })
            .unwrap();
        assert!(first.github.is_none());

        // Hot-reload updated Wasm with identical grants -> preserves installation_id!
        write_dev_plugin(
            &dev,
            "vendor.hot",
            "0.1.0",
            &["read_state", "ui_status"],
            None,
            2,
        );
        let DevReloadDecision::Applied { installed, version } = rig
            .installer
            .apply_or_review_dev_reload("vendor.hot", &dev, &rig.resources, &CancelToken::new())
            .unwrap()
        else {
            panic!("expected hot-swap Applied decision");
        };
        assert_eq!(version, "0.1.0");
        assert_eq!(installed.installation_id, first.installation_id);
        assert_ne!(installed.digest, first.digest);
        assert_eq!(
            installed.grants,
            BTreeSet::from([Capability::ReadState, Capability::UiStatus])
        );

        // Dropping a permission still hot-swaps and shrinks grants while keeping identity.
        write_dev_plugin(&dev, "vendor.hot", "0.1.1", &["ui_status"], None, 3);
        let DevReloadDecision::Applied {
            installed: shrunk, ..
        } = rig
            .installer
            .apply_or_review_dev_reload("vendor.hot", &dev, &rig.resources, &CancelToken::new())
            .unwrap()
        else {
            panic!("expected hot-swap on shrunk grants");
        };
        assert_eq!(shrunk.installation_id, first.installation_id);
        assert_eq!(shrunk.grants, BTreeSet::from([Capability::UiStatus]));
    }

    #[test]
    fn content_updates_preserve_frozen_installs_and_require_new_upload_consent() {
        const PID: &str = "vendor.reader";
        let cancel = CancelToken::new();
        for api in ["0.0.3", "0.1.0", "0.1.1", "0.1.2"] {
            let mut rig = DevRig::new();
            let dev = rig.dir("reader");
            let path = dev.join("plugin.json");
            write_dev_plugin(&dev, PID, "1", &["ui_sidebar"], None, 1);
            let mut manifest: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            manifest["api_version"] = api.into();
            let write = |m: &serde_json::Value| {
                std::fs::write(&path, serde_json::to_vec(m).unwrap()).unwrap()
            };
            write(&manifest);
            let review = rig
                .installer
                .review_dev_path(&dev, &rig.resources, &cancel)
                .unwrap();
            assert!(!review.manifest().supports_content());
            let prior = review
                .approve_with_cleanup(
                    &mut rig.installer,
                    BTreeSet::from([Capability::UiSidebar]),
                    false,
                    |_| panic!("unexpected purge"),
                )
                .unwrap();

            manifest["version"] = "2".into();
            manifest["subscribe_events"] = serde_json::json!(["content"]);
            write(&manifest);
            assert!(
                rig.installer
                    .apply_or_review_dev_reload(PID, &dev, &rig.resources, &cancel)
                    .is_err()
            );
            assert_eq!(rig.installer.record(PID).unwrap().as_ref(), Some(&prior));
            manifest["api_version"] = "0.1.3".into();
            write(&manifest);
            let DevReloadDecision::Applied { installed, .. } = rig
                .installer
                .apply_or_review_dev_reload(PID, &dev, &rig.resources, &cancel)
                .unwrap()
            else {
                panic!("no new grants were requested")
            };
            assert_eq!(installed.installation_id, prior.installation_id);
            assert_eq!(installed.grants, prior.grants);
            let updated = rig.installer.load(&installed).unwrap();
            assert!(updated.manifest.supports_content());
            assert!(
                !updated
                    .manifest
                    .check_api_compatibility("0.1.2")
                    .is_compatible()
            );
            let confirmed = rig.installer.confirm_update(&installed).unwrap();

            manifest["version"] = "3".into();
            manifest["permissions"] =
                serde_json::json!(["ui_sidebar", "net_http", "upload_selection"]);
            write(&manifest);
            let DevReloadDecision::Escalated {
                new_permissions, ..
            } = rig
                .installer
                .apply_or_review_dev_reload(PID, &dev, &rig.resources, &cancel)
                .unwrap()
            else {
                panic!("file upload requires separate approval")
            };
            assert!(new_permissions.contains(&Capability::UploadSelection));
            assert!(new_permissions.contains(&Capability::NetHttp));
            assert_eq!(rig.installer.record(PID).unwrap(), Some(confirmed));
        }
    }

    #[test]
    fn dev_reload_escalates_when_the_local_file_list_changes() {
        let mut rig = DevRig::new();
        let dev = rig.dir("dev-files");
        let write = |files: &[&str], marker| {
            let manifest = serde_json::json!({
                "id": "vendor.files",
                "name": "Dev Files",
                "version": "0.1.0",
                "api_version": iris_api::PLUGIN_API_VERSION,
                "protocol": 2,
                "abi": 2,
                "entry": "plugin.wasm",
                "permissions": ["read_local_files"],
                "local_files": files,
            });
            std::fs::write(
                dev.join("plugin.json"),
                serde_json::to_vec(&manifest).unwrap(),
            )
            .unwrap();
            std::fs::write(dev.join("plugin.wasm"), minimal_wasm(marker)).unwrap();
        };
        write(&["~/.a/auth.json"], 1);
        let prior = rig
            .installer
            .review_dev_path(&dev, &rig.resources, &CancelToken::new())
            .unwrap()
            .approve_with_cleanup(
                &mut rig.installer,
                BTreeSet::from([Capability::ReadLocalFiles]),
                false,
                |_| Ok(()),
            )
            .unwrap();
        assert_eq!(prior.local_files, ["~/.a/auth.json"]);

        write(&["~/.a/auth.json", "~/.b/auth.json"], 2);
        let DevReloadDecision::Escalated {
            local_files_changed,
            network_changed,
            new_permissions,
            ..
        } = rig
            .installer
            .apply_or_review_dev_reload("vendor.files", &dev, &rig.resources, &CancelToken::new())
            .unwrap()
        else {
            panic!("a longer file list must be reviewed");
        };
        assert!(local_files_changed && !network_changed && new_permissions.is_empty());
        assert_eq!(rig.installer.record("vendor.files").unwrap(), Some(prior));
    }

    #[test]
    fn dev_reload_escalates_on_permission_expansion_network_change_or_corrupt_prior() {
        let mut rig = DevRig::new();
        let dev = rig.dir("dev-escalate");
        write_dev_plugin(&dev, "vendor.esc", "0.1.0", &["ui_status"], None, 1);
        let review = rig
            .installer
            .review_dev_path(&dev, &rig.resources, &CancelToken::new())
            .unwrap();
        let prior = review
            .approve_with_cleanup(
                &mut rig.installer,
                BTreeSet::from([Capability::UiStatus]),
                false,
                |_| panic!("unexpected purge"),
            )
            .unwrap();

        // 1. Added permission escalates to Review without mutating installed record.
        write_dev_plugin(
            &dev,
            "vendor.esc",
            "0.2.0",
            &["ui_status", "secrets"],
            None,
            2,
        );
        let DevReloadDecision::Escalated {
            plugin_id,
            new_permissions,
            network_changed,
            prior_manifest_unavailable,
            review,
            ..
        } = rig
            .installer
            .apply_or_review_dev_reload("vendor.esc", &dev, &rig.resources, &CancelToken::new())
            .unwrap()
        else {
            panic!("expected permission expansion to escalate");
        };
        assert_eq!(plugin_id, "vendor.esc");
        assert_eq!(new_permissions, vec![Capability::Secrets]);
        assert!(!network_changed);
        assert!(!prior_manifest_unavailable);
        assert_eq!(review.previous(), Some(&prior));
        assert_eq!(
            rig.installer.record("vendor.esc").unwrap(),
            Some(prior.clone())
        );

        // 2. Network rule change escalates to Review.
        let net = NetworkDeclaration {
            net_hosts: vec![HostRule {
                host: "example.com".into(),
                schemes: vec!["https".into()],
                ports: vec![443],
            }],
            ..Default::default()
        };
        write_dev_plugin(&dev, "vendor.esc", "0.2.0", &["ui_status"], Some(net), 3);
        let DevReloadDecision::Escalated {
            new_permissions,
            network_changed,
            ..
        } = rig
            .installer
            .apply_or_review_dev_reload("vendor.esc", &dev, &rig.resources, &CancelToken::new())
            .unwrap()
        else {
            panic!("expected network change to escalate");
        };
        assert!(new_permissions.is_empty());
        assert!(network_changed);
        assert_eq!(
            rig.installer.record("vendor.esc").unwrap(),
            Some(prior.clone())
        );

        // 3. Mismatched manifest ID and invalid Wasm fail before modifying disk.
        write_dev_plugin(&dev, "vendor.other", "0.2.0", &["ui_status"], None, 4);
        assert!(matches!(
            rig.installer.apply_or_review_dev_reload(
                "vendor.esc",
                &dev,
                &rig.resources,
                &CancelToken::new(),
            ),
            Err(ErrorCode::InvalidArgument)
        ));
        write_dev_plugin(&dev, "vendor.esc", "0.2.0", &["ui_status"], None, 4);
        std::fs::write(dev.join("plugin.wasm"), b"not-wasm").unwrap();
        assert!(
            rig.installer
                .apply_or_review_dev_reload(
                    "vendor.esc",
                    &dev,
                    &rig.resources,
                    &CancelToken::new(),
                )
                .is_err()
        );
        assert_eq!(
            rig.installer.record("vendor.esc").unwrap(),
            Some(prior.clone())
        );

        // 4. Corrupt prior archive forces escalation (fail-closed).
        write_dev_plugin(&dev, "vendor.esc", "0.2.0", &["ui_status"], None, 5);
        std::fs::write(
            rig.root.join("plugins/objects").join(&prior.object),
            b"corrupted",
        )
        .unwrap();
        let DevReloadDecision::Escalated {
            prior_manifest_unavailable,
            ..
        } = rig
            .installer
            .apply_or_review_dev_reload("vendor.esc", &dev, &rig.resources, &CancelToken::new())
            .unwrap()
        else {
            panic!("expected corrupt prior to escalate");
        };
        assert!(prior_manifest_unavailable);
    }

    #[test]
    fn dev_candidate_accounts_host_bytes_and_skips_staging_files() {
        let rig = DevRig::new();
        let dev = rig.dir("dev-ledger");
        write_dev_plugin(&dev, "vendor.ledger", "0.1.0", &["ui_status"], None, 1);

        let before = rig.resources.ledger.used(None, Resource::HostBytes);
        let (pkg, bytes, lease) = load_dev_candidate(&dev, &rig.resources.ledger).unwrap();
        assert!(!bytes.is_empty());
        assert!(
            rig.resources.ledger.used(None, Resource::HostBytes) > before,
            "load_dev_candidate must account memory in Ledger HostBytes"
        );
        drop(pkg);
        drop(lease);
        assert_eq!(rig.resources.ledger.used(None, Resource::HostBytes), before);

        let review = rig
            .installer
            .review_dev_path(&dev, &rig.resources, &CancelToken::new())
            .unwrap();
        assert!(
            !rig.root.join("plugins/dev-staging").exists(),
            "review_dev_path must feed bytes directly to Review without dev-staging/ files"
        );
        drop(review);
        assert_eq!(rig.resources.ledger.used(None, Resource::HostBytes), before);
    }

    #[test]
    fn dev_reload_escalates_when_subtitle_transfer_changes() {
        let mut rig = DevRig::new();
        let dev = rig.dir("dev-sub");
        let write_sub = |version: &str, transfer: serde_json::Value, marker: i32| {
            let manifest = serde_json::json!({
                "id": "vendor.sub",
                "name": "Dev Subtitle",
                "version": version,
                "api_version": iris_api::PLUGIN_API_VERSION,
                "protocol": 2,
                "abi": 2,
                "entry": "plugin.wasm",
                "permissions": ["subtitle_translate"],
                "subtitle_transfer": transfer,
            });
            std::fs::write(
                dev.join("plugin.json"),
                serde_json::to_vec_pretty(&manifest).unwrap(),
            )
            .unwrap();
            std::fs::write(dev.join("plugin.wasm"), minimal_wasm(marker)).unwrap();
        };

        write_sub(
            "0.1.0",
            serde_json::json!({ "mode": "local_only", "disclosure": "Local" }),
            1,
        );
        let prior = rig
            .installer
            .review_dev_path(&dev, &rig.resources, &CancelToken::new())
            .unwrap()
            .approve_with_cleanup(
                &mut rig.installer,
                BTreeSet::from([Capability::SubtitleTranslate]),
                false,
                |_| Ok(()),
            )
            .unwrap();

        // Changing LocalOnly -> HostMediated must escalate with subtitle_transfer_changed = true.
        write_sub(
            "0.2.0",
            serde_json::json!({
                "mode": "host_mediated",
                "endpoints": ["https://translate.example.com/v1/sub"],
                "max_payload_bytes": 65536,
                "disclosure": "Remote"
            }),
            2,
        );
        let DevReloadDecision::Escalated {
            subtitle_transfer_changed,
            new_permissions,
            network_changed,
            review,
            ..
        } = rig
            .installer
            .apply_or_review_dev_reload("vendor.sub", &dev, &rig.resources, &CancelToken::new())
            .unwrap()
        else {
            panic!("dev reload changing subtitle_transfer must escalate");
        };
        assert!(subtitle_transfer_changed);
        assert!(new_permissions.is_empty());
        assert!(!network_changed);
        assert_eq!(rig.installer.record("vendor.sub").unwrap(), Some(prior));

        // Approving review persists the canonical HostMediated spec.
        let v2 = review
            .approve_with_cleanup(
                &mut rig.installer,
                BTreeSet::from([Capability::SubtitleTranslate]),
                true,
                |_| Ok(()),
            )
            .unwrap();
        assert_eq!(
            v2.subtitle_transfer.as_ref().unwrap().endpoints,
            vec!["https://translate.example.com/v1/sub"]
        );

        // Hot-reloading Wasm with unchanged canonical subtitle_transfer succeeds silently.
        write_sub(
            "0.2.1",
            serde_json::json!({
                "mode": "host_mediated",
                "endpoints": ["https://TRANSLATE.EXAMPLE.COM:443/v1/sub"],
                "max_payload_bytes": 65536,
                "disclosure": "Remote"
            }),
            3,
        );
        let DevReloadDecision::Applied { installed: v3, .. } = rig
            .installer
            .apply_or_review_dev_reload("vendor.sub", &dev, &rig.resources, &CancelToken::new())
            .unwrap()
        else {
            panic!("unchanged canonical subtitle_transfer should hot-reload silently");
        };
        assert_eq!(v3.subtitle_transfer, v2.subtitle_transfer);
    }

    #[test]
    fn dev_windows_junction_rejected_when_applicable() {
        let rig = DevRig::new();
        let dev = rig.dir("dev-junc-base");
        write_dev_plugin(&dev, "vendor.jbase", "0.1.0", &["ui_status"], None, 1);

        #[cfg(windows)]
        {
            let outside = rig.dir("outside-target");
            std::fs::write(outside.join("secret.txt"), b"secret").unwrap();
            let junction_root = rig.root.join("junction-root");
            let status = std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .arg(&junction_root)
                .arg(&dev)
                .status();
            if status.is_ok_and(|s| s.success()) {
                assert!(matches!(
                    Package::from_dev_dir(&junction_root),
                    Err(ErrorCode::Unsupported)
                ));
                assert!(matches!(
                    load_dev_candidate(&junction_root, &rig.resources.ledger),
                    Err(ErrorCode::Unsupported)
                ));
            }
            let with_junction = rig.dir("with-junction");
            write_dev_plugin(&with_junction, "vendor.junc", "0.1.0", &[], None, 1);
            let assets_junc = with_junction.join("assets");
            let status2 = std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .arg(&assets_junc)
                .arg(&outside)
                .status();
            if status2.is_ok_and(|s| s.success()) {
                assert!(matches!(
                    Package::from_dev_dir(&with_junction),
                    Err(ErrorCode::Unsupported)
                ));
            }
        }
    }
}
