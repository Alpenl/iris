use super::*;
use std::io::Cursor;

impl Installer {
    pub(crate) fn install(
        &mut self,
        bytes: &[u8],
        approval: Approval,
    ) -> Result<Installed, ErrorCode> {
        self.install_from(bytes, approval, Provenance::User, None, None, |_| Ok(()))
    }
}

fn archive(extra: &str) -> Vec<u8> {
    archive_id("test.install", extra)
}
fn archive_id(id: &str, extra: &str) -> Vec<u8> {
    let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let json = format!(
        r#"{{"id":"{id}","name":"test","version":"1","api_version":"{}","protocol":2,"abi":2,"entry":"plugin.wasm"{extra}}}"#,
        iris_api::PLUGIN_API_VERSION
    );
    for (name, bytes) in [("plugin.json", json.as_bytes()), ("plugin.wasm", b"wasm")] {
        writer
            .start_file(
                name,
                zip::write::SimpleFileOptions::default()
                    .compression_method(zip::CompressionMethod::Stored),
            )
            .unwrap();
        writer.write_all(bytes).unwrap();
    }
    writer.finish().unwrap().into_inner()
}

fn bundled_digest(bytes: &[u8]) -> [u8; 32] {
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes)).unwrap();
    let mut hash = ring::digest::Context::new(&ring::digest::SHA256);
    for path in ["plugin.json", "plugin.wasm"] {
        let mut bytes = Vec::new();
        archive
            .by_name(path)
            .unwrap()
            .read_to_end(&mut bytes)
            .unwrap();
        hash.update(&(path.len() as u64).to_le_bytes());
        hash.update(path.as_bytes());
        hash.update(&(bytes.len() as u64).to_le_bytes());
        hash.update(&bytes);
    }
    hash.finish().as_ref().try_into().unwrap()
}

#[test]
fn bundled_names_require_the_host_index_at_install_and_reload() {
    let root = std::env::temp_dir().join(format!("iris-v2-bundle-{}", random_identity().unwrap()));
    let bytes = archive_id("iris.fixture", "");
    let digest = bundled_digest(&bytes);
    let mut installer = Installer::with_bundled(
        root.clone(),
        Ledger::default(),
        BTreeMap::from([("iris.fixture".into(), digest)]),
    );
    let approve = || Approval {
        digest,
        grants: BTreeSet::new(),
        network: NetworkDeclaration::default(),
        previous: None,
    };
    assert!(
        installer.install(&bytes, approve()).is_err(),
        "user path must not adopt bundled provenance"
    );
    let installed = installer.install_bundled(&bytes, approve()).unwrap();
    assert!(installer.load(&installed).is_ok());
    assert!(
        Installer::new(root.clone(), Ledger::default())
            .load(&installed)
            .is_err()
    );
    let changed = archive_id("iris.fixture", r#", "description":"changed""#);
    assert!(installer.install_bundled(&changed, approve()).is_err());
    assert_eq!(
        installer.record("iris.fixture").unwrap().unwrap(),
        installed
    );
    std::fs::write(root.join("installed/broken.plugin.json"), b"broken").unwrap();
    let entries = installer.entries().unwrap();
    assert_eq!(entries.len(), 2);
    assert!(
        entries
            .iter()
            .any(|entry| entry.plugin_id == "broken.plugin" && entry.record.is_err())
    );
    assert!(
        entries
            .iter()
            .any(|entry| entry.plugin_id == "iris.fixture" && entry.record.is_ok())
    );
    assert!(
        root.canonicalize()
            .unwrap()
            .starts_with(std::env::temp_dir().canonicalize().unwrap())
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn locked_installation_does_not_replace_existing_record() {
    let root = std::env::temp_dir().join(format!(
        "iris-v2-install-lock-{}",
        random_identity().unwrap()
    ));
    let mut installer = Installer::new(root.clone(), Ledger::default());
    let bytes = archive("");
    let installed = installer.install(&bytes, approval(&bytes)).unwrap();
    let lock = iris_core::fs_util::lock_file_with_timeout(
        &root.join("install.lock"),
        std::time::Duration::from_millis(10),
    )
    .unwrap();
    assert_eq!(
        installer.install(&bytes, approval(&bytes)),
        Err(ErrorCode::Backpressure)
    );
    assert_eq!(
        installer.record("test.install").unwrap().unwrap(),
        installed
    );
    drop(lock);
    assert!(
        root.canonicalize()
            .unwrap()
            .starts_with(std::env::temp_dir().canonicalize().unwrap())
    );
    std::fs::remove_dir_all(root).unwrap();
}

fn approval(bytes: &[u8]) -> Approval {
    Approval {
        digest: Package::from_zip(bytes, Provenance::User).unwrap().digest,
        grants: BTreeSet::new(),
        network: NetworkDeclaration::default(),
        previous: None,
    }
}

#[test]
fn failed_update_retains_old_record_and_reinstall_has_new_identity() {
    let root = std::env::temp_dir().join(format!("iris-v2-install-{}", random_identity().unwrap()));
    let mut installer = Installer::new(root.clone(), Ledger::default());
    let original = archive("");
    let first = installer.install(&original, approval(&original)).unwrap();
    let changed = archive(r#", "permissions":["net_http"]"#);
    assert!(installer.install(&changed, approval(&original)).is_err());
    assert_eq!(
        installer.record("test.install").unwrap().unwrap().digest,
        first.digest
    );
    let second = installer.install(&original, approval(&original)).unwrap();
    assert_ne!(first.installation_id, second.installation_id);
    let mut approve = approval(&changed);
    approve.previous = Some((second.installation_id.clone(), second.digest));
    let third = installer.install(&changed, approve).unwrap();
    assert_eq!(second.installation_id, third.installation_id);
    assert!(third.grants.is_empty()); // Declaring a capability does not grant it.
    assert!(installer.load(&first).is_err());
    assert!(installer.load(&third).is_ok());
    assert!(
        root.canonicalize()
            .unwrap()
            .starts_with(std::env::temp_dir().canonicalize().unwrap())
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn uninstall_retains_retryable_identity_and_protects_corrupt_or_bundled_records() {
    let root =
        std::env::temp_dir().join(format!("iris-v2-uninstall-{}", random_identity().unwrap()));
    let bundled_bytes = archive_id("iris.fixture", "");
    let digest = bundled_digest(&bundled_bytes);
    let mut installer = Installer::with_bundled(
        root.clone(),
        Ledger::default(),
        BTreeMap::from([("iris.fixture".into(), digest)]),
    );
    installer
        .install_bundled(
            &bundled_bytes,
            Approval {
                digest,
                grants: BTreeSet::new(),
                network: NetworkDeclaration::default(),
                previous: None,
            },
        )
        .unwrap();
    let user_bytes = archive_id("community.removable", "");
    let user = installer
        .install(&user_bytes, approval(&user_bytes))
        .unwrap();
    let object_path = root.join("objects").join(&user.object);
    assert!(object_path.exists());

    // Bundled plugins cannot be uninstalled.
    let builtin = installer.record("iris.fixture").unwrap().unwrap();
    for keep in [true, false] {
        assert_eq!(
            installer.uninstall(&builtin, keep, |_| panic!("bundled cleanup")),
            Err(ErrorCode::Denied)
        );
    }
    assert!(installer.record("iris.fixture").unwrap().is_some());

    let lock = iris_core::fs_util::lock_file_with_timeout(
        &root.join("install.lock"),
        std::time::Duration::from_millis(10),
    )
    .unwrap();
    assert_eq!(
        installer.uninstall(&user, false, |_| panic!("locked cleanup")),
        Err(ErrorCode::Backpressure)
    );
    drop(lock);

    // Block creation of the archive directory. The installation still has to load after restart.
    std::fs::write(root.join("archived"), b"blocked").unwrap();
    assert_eq!(
        installer.uninstall(&user, true, |_| panic!("retained cleanup")),
        Err(ErrorCode::IoError)
    );
    let reopened = Installer::new(root.clone(), Ledger::default());
    assert_eq!(
        reopened.record("community.removable").unwrap().as_ref(),
        Some(&user)
    );
    assert!(reopened.load(&user).is_ok());
    std::fs::remove_file(root.join("archived")).unwrap();

    installer
        .uninstall(&user, true, |_| panic!("retained cleanup"))
        .unwrap();
    assert!(installer.record("community.removable").unwrap().is_none());
    assert!(!object_path.exists());
    let archived = installer.archived("community.removable").unwrap().unwrap();
    assert_eq!(archived.installation_id, user.installation_id);
    assert_eq!(archived.digest, user.digest);
    let mut restore = approval(&user_bytes);
    restore.previous = Some((archived.installation_id.clone(), archived.digest));
    let restored = installer.install(&user_bytes, restore).unwrap();
    assert_eq!(restored.installation_id, user.installation_id);
    assert!(installer.archived("community.removable").unwrap().is_none());

    assert_eq!(
        installer.uninstall(&restored, false, |_| Err(ErrorCode::IoError)),
        Err(ErrorCode::IoError)
    );
    assert_eq!(
        installer.record("community.removable").unwrap().as_ref(),
        Some(&restored)
    );
    assert!(object_path.exists());
    installer.uninstall(&restored, false, |_| Ok(())).unwrap();
    assert!(installer.archived("community.removable").unwrap().is_none());

    // Stale requests and damaged records must not authorize destructive cleanup.
    let fresh = installer
        .install(&user_bytes, approval(&user_bytes))
        .unwrap();
    assert_eq!(
        installer.uninstall(&restored, false, |_| panic!("stale cleanup")),
        Err(ErrorCode::StaleHandle)
    );
    assert_eq!(
        installer.record("community.removable").unwrap().as_ref(),
        Some(&fresh)
    );
    let path = root.join("installed/community.removable.json");
    std::fs::write(&path, b"not-json").unwrap();
    assert!(
        installer
            .uninstall(&fresh, false, |_| panic!("corrupt cleanup"))
            .is_err()
    );
    assert_eq!(std::fs::read(path).unwrap(), b"not-json");

    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn overwrite_purges_only_the_superseded_identity_and_upgrade_prunes_the_old_object() {
    let root =
        std::env::temp_dir().join(format!("iris-v2-supersede-{}", random_identity().unwrap()));
    let mut installer = Installer::new(root.clone(), Ledger::default());
    let v1_bytes = archive(r#", "description":"v1""#);
    let v1 = installer.install(&v1_bytes, approval(&v1_bytes)).unwrap();
    let v1_obj = root.join("objects").join(&v1.object);
    assert!(v1_obj.exists());

    // Overwrite active plugin with keep_identity=false (no archived):
    // must purge the original state and delete the obsolete object.
    let v2_bytes = archive(r#", "description":"v2""#);
    let mut purged = None;
    let v2 = installer
        .install_from(
            &v2_bytes,
            approval(&v2_bytes),
            Provenance::User,
            None,
            None,
            |id| {
                purged = Some(id.to_owned());
                Ok(())
            },
        )
        .unwrap();
    assert_ne!(v2.installation_id, v1.installation_id);
    assert_eq!(purged, Some(v1.installation_id));
    assert!(!v1_obj.exists(), "superseded object must be removed");
    let v2_obj = root.join("objects").join(&v2.object);
    assert!(v2_obj.exists());

    // Upgrade with keep_identity=true and new content digest:
    // preserves installation_id, no superseded id, deletes obsolete v2 object.
    let v3_bytes = archive(r#", "description":"v3""#);
    let mut keep_approval = approval(&v3_bytes);
    keep_approval.previous = Some((v2.installation_id.clone(), v2.digest));
    let v3 = installer
        .install_from(
            &v3_bytes,
            keep_approval,
            Provenance::User,
            None,
            None,
            |_| panic!("upgrade must not purge"),
        )
        .unwrap();
    assert_eq!(v3.installation_id, v2.installation_id);
    assert_eq!(v3.commit_state, UpdateCommitState::PendingFirstUse);
    assert!(
        v2_obj.exists(),
        "previous_good object must be retained until update is Confirmed"
    );
    assert!(root.join("objects").join(&v3.object).exists());
    let confirmed = installer.confirm_update(&v3).unwrap();
    assert_eq!(confirmed.commit_state, UpdateCommitState::Confirmed);
    assert!(
        !v2_obj.exists(),
        "previous object must be pruned once update is Confirmed"
    );

    std::fs::remove_dir_all(root).unwrap();
}
