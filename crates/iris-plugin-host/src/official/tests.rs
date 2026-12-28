use super::*;
use crate::ledger::Resource;
use crate::package::{Package, Provenance};
use crate::runtime::Resources;
use crate::storage::Storage;
use iris_api::v2::Capability;
use iris_base::net::http_client::HttpCancel;
use iris_core::vault::CredentialVault;
use serde_json::json;
use std::{
    collections::BTreeSet,
    io::{Cursor, Write},
    path::PathBuf,
    sync::Arc,
};

impl super::Bootstrap {
    pub(crate) fn entries(
        &self,
        installer: Installer,
        setup: &Setup,
    ) -> Result<Vec<InstallationEntry>, ErrorCode> {
        self.scan(installer, setup, &CancelToken::new())
            .map(|scan| scan.entries)
    }

    pub(crate) fn custom(packages: Vec<(String, String, Vec<u8>)>) -> Result<Self, ErrorCode> {
        let mut pins = BTreeMap::new();
        let mut entries = BTreeMap::new();
        for (id, version, bytes) in packages {
            let sha256: [u8; 32] = ring::digest::digest(&ring::digest::SHA256, &bytes)
                .as_ref()
                .try_into()
                .map_err(|_| ErrorCode::Internal)?;
            let package = Package::from_zip(&bytes, Provenance::ArchiveCheck)?;
            pins.insert(
                id.clone(),
                OfficialPin {
                    version,
                    archive: sha256,
                    content: package.digest,
                },
            );
            Package::from_zip(&bytes, Provenance::Bundled(&pins))?;
            entries.insert(
                id,
                Pin {
                    bytes: Cow::Owned(bytes),
                    verified: Arc::new(OnceLock::new()),
                },
            );
        }
        Ok(Self { pins, entries })
    }
}

fn official_package(id: &str, version: &str, permissions: &[Capability]) -> Vec<u8> {
    let wasm = wat::parse_str(
        r#"(module
        (memory (export "memory") 1 4)
        (func (export "iris_abi_version") (result i32) i32.const 2)
        (func (export "iris_alloc") (param i32) (result i32) i32.const 1024)
        (func (export "iris_dealloc") (param i32 i32))
        (func (export "iris_on_event") (param i32 i32) (result i64) i64.const 0))"#,
    )
    .unwrap();
    let manifest = json!({
        "id": id,
        "name": "Official Test",
        "version": version,
        "api_version": iris_api::PLUGIN_API_VERSION,
        "protocol": 2,
        "abi": 2,
        "entry": "plugin.wasm",
        "permissions": permissions,
    });
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for (name, bytes) in [
        ("plugin.json", serde_json::to_vec(&manifest).unwrap()),
        ("plugin.wasm", wasm),
    ] {
        zip.start_file(name, zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(&bytes).unwrap();
    }
    zip.finish().unwrap().into_inner()
}

struct Fixture {
    root: PathBuf,
    setup: Setup,
}
impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "iris-official-bootstrap-{}-{}",
            std::process::id(),
            super::super::instance::next_id().unwrap()
        ));
        let setup = Setup {
            resources: Resources::new().unwrap(),
            state_directory: root.join("state"),
            temporary_directory: root.join("temp"),
            vault: CredentialVault::in_memory(),
            wake: Arc::new(|| {}),
        };
        Self { root, setup }
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        assert!(self.root.starts_with(std::env::temp_dir()));
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

#[test]
fn official_package_matches_current_api_version_and_identifies_which_side_must_upgrade() {
    use iris_api::{ApiCompatibility, PLUGIN_API_VERSION};
    use iris_core::locale::UiLocale;

    let fixture = Fixture::new();
    let bytes = official_package("iris.guides", "1.0.0", &[Capability::UiOverlay]);
    let bootstrap =
        Bootstrap::custom(vec![("iris.guides".into(), "1.0.0".into(), bytes.clone())]).unwrap();
    let installer = Installer::with_bundled(
        fixture.root.join("packages"),
        fixture.setup.state_directory.clone(),
        fixture.setup.resources.ledger.clone(),
        bootstrap.pins(),
    );
    let review = Review::from_bundled(
        bytes,
        &installer,
        &fixture.setup.resources,
        &CancelToken::new(),
    )
    .expect("official archive matching PLUGIN_API_VERSION should pass host review");
    let manifest = review.manifest();
    assert_eq!(manifest.id, "iris.guides");
    assert_eq!(manifest.api_version.as_deref(), Some(PLUGIN_API_VERSION));
    assert_eq!(
        manifest.check_api_compatibility(PLUGIN_API_VERSION),
        ApiCompatibility::Compatible
    );

    for host in ["0.0.1", "0.2.0", "1.0.0"] {
        let compat = manifest.check_api_compatibility(host);
        let (en, zh) = if host == "0.0.1" {
            assert!(matches!(compat, ApiCompatibility::HostTooOld { .. }));
            ("update Iris", "更新 Iris")
        } else {
            assert!(matches!(compat, ApiCompatibility::PluginTooOld { .. }));
            ("update the plugin", "更新该插件")
        };
        for (locale, action) in [(UiLocale::En, en), (UiLocale::ZhHans, zh)] {
            let message = crate::format_api_incompatibility(&compat, locale).unwrap();
            assert!(
                message.contains(PLUGIN_API_VERSION) && message.contains(host),
                "{message}"
            );
            assert!(message.contains(action), "{message}");
        }
    }
}

#[test]
fn bootstrap_preserves_identity_and_reconstructs_missing_object() {
    let fixture = Fixture::new();
    let guides_bytes = official_package("iris.guides", "1.0.0", &[Capability::UiOverlay]);
    let webdav_bytes = official_package("iris.webdav", "1.0.0", &[Capability::MediaSource]);
    let bootstrap = Bootstrap::custom(vec![
        ("iris.guides".into(), "1.0.0".into(), guides_bytes),
        ("iris.webdav".into(), "1.0.0".into(), webdav_bytes),
    ])
    .unwrap();
    let installer = Installer::with_bundled(
        fixture.root.join("packages"),
        fixture.setup.state_directory.clone(),
        fixture.setup.resources.ledger.clone(),
        bootstrap.pins(),
    );

    let entries = bootstrap
        .entries(installer.clone(), &fixture.setup)
        .unwrap();
    assert_eq!(entries.len(), 2);
    assert!(entries.iter().all(|e| e.record.is_ok()));

    let record = installer.record("iris.webdav").unwrap().unwrap();
    let guides_record = installer.record("iris.guides").unwrap().unwrap();
    let guides_storage = Storage::new(
        fixture.setup.state_directory.clone(),
        guides_record.installation_id.clone(),
        fixture.setup.vault.clone(),
        fixture.setup.resources.ledger.clone(),
    )
    .unwrap();
    guides_storage
        .write_state("mode", Some("off"), &HttpCancel::default())
        .unwrap();

    // A second bootstrap retains user state and installation identity.
    assert!(
        bootstrap
            .entries(installer.clone(), &fixture.setup)
            .unwrap()
            .iter()
            .all(|e| e.record.is_ok())
    );
    assert_eq!(installer.record("iris.webdav").unwrap().unwrap(), record);
    assert_eq!(
        guides_storage
            .read_state("mode", &HttpCancel::default())
            .unwrap()
            .0
            .as_deref(),
        Some("off")
    );

    // Missing distribution objects can be reconstructed without replacing identity.
    std::fs::remove_file(fixture.root.join("packages/objects").join(&record.object)).unwrap();
    assert!(
        bootstrap
            .entries(installer.clone(), &fixture.setup)
            .unwrap()
            .iter()
            .all(|e| e.record.is_ok())
    );
    assert_eq!(installer.record("iris.webdav").unwrap().unwrap(), record);
    assert_eq!(
        fixture
            .setup
            .resources
            .ledger
            .used(None, Resource::HostBytes),
        0
    );
}

#[test]
fn expanded_official_upgrade_surfaces_review_and_upgrades_in_place() {
    let fixture = Fixture::new();
    let v1_bytes = official_package("iris.expand", "1", &[Capability::UiOverlay]);
    let b1 = Bootstrap::custom(vec![("iris.expand".into(), "1".into(), v1_bytes)]).unwrap();
    let i1 = Installer::with_bundled(
        fixture.root.join("packages"),
        fixture.setup.state_directory.clone(),
        fixture.setup.resources.ledger.clone(),
        b1.pins(),
    );
    let scan1 = b1
        .scan(i1.clone(), &fixture.setup, &CancelToken::new())
        .unwrap();
    assert!(scan1.pending_reviews.is_empty());
    let installed_v1 = i1.record("iris.expand").unwrap().unwrap();
    let v1_obj = fixture
        .root
        .join("packages/objects")
        .join(&installed_v1.object);
    assert!(v1_obj.exists());

    // Upgrade with expanded capabilities must NOT silently enlarge grants or silently brick.
    let v2_bytes = official_package(
        "iris.expand",
        "2",
        &[Capability::UiOverlay, Capability::Notifications],
    );
    let b2 = Bootstrap::custom(vec![("iris.expand".into(), "2".into(), v2_bytes)]).unwrap();
    let mut i2 = Installer::with_bundled(
        fixture.root.join("packages"),
        fixture.setup.state_directory.clone(),
        fixture.setup.resources.ledger.clone(),
        b2.pins(),
    );
    let mut scan2 = b2
        .scan(i2.clone(), &fixture.setup, &CancelToken::new())
        .unwrap();
    assert_eq!(scan2.pending_reviews.len(), 1);
    assert!(
        scan2
            .entries
            .iter()
            .any(|e| e.plugin_id == "iris.expand" && e.record == Err(ErrorCode::Denied))
    );
    let upgrade = scan2.pending_reviews.pop().unwrap();
    assert_eq!(upgrade.plugin_id, "iris.expand");
    assert!(upgrade.review.is_bundled());
    assert_eq!(
        upgrade.review.previous().unwrap().installation_id,
        installed_v1.installation_id
    );

    // Explicit approval upgrades in-place preserving installation_id and pruning old object.
    let installed_v2 = upgrade
        .review
        .approve_with_cleanup(
            &mut i2,
            BTreeSet::from([Capability::UiOverlay, Capability::Notifications]),
            true,
            |_| panic!("unexpected purge"),
        )
        .unwrap();
    assert_eq!(installed_v2.installation_id, installed_v1.installation_id);
    assert_eq!(
        installed_v2.commit_state,
        crate::installation::UpdateCommitState::PendingFirstUse
    );
    assert!(v1_obj.exists(), "previous_good must stay until confirmed");
    let confirmed_v2 = i2.confirm_update(&installed_v2).unwrap();
    assert_eq!(
        confirmed_v2.commit_state,
        crate::installation::UpdateCommitState::Confirmed
    );
    assert!(!v1_obj.exists());

    let scan3 = b2.scan(i2, &fixture.setup, &CancelToken::new()).unwrap();
    assert!(scan3.pending_reviews.is_empty());
    assert!(
        scan3
            .entries
            .iter()
            .any(|e| e.plugin_id == "iris.expand" && e.record.is_ok())
    );
}

#[test]
fn official_upgrade_escalates_when_subtitle_transfer_changes() {
    let fixture = Fixture::new();
    let make_sub_official = |version: &str, transfer: serde_json::Value| {
        let manifest = json!({
            "id": "iris.subdemo",
            "name": "Official Sub Demo",
            "version": version,
            "api_version": iris_api::PLUGIN_API_VERSION,
            "protocol": 2,
            "abi": 2,
            "entry": null,
            "permissions": ["subtitle_translate"],
            "subtitle_transfer": transfer,
            "theme": {"name": "Official", "accent": "#4ea1ff"}
        });
        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        writer
            .start_file("plugin.json", zip::write::SimpleFileOptions::default())
            .unwrap();
        writer
            .write_all(&serde_json::to_vec(&manifest).unwrap())
            .unwrap();
        writer.finish().unwrap().into_inner()
    };

    // Fresh bootstrap installs LocalOnly cleanly via single-parse bundled package path.
    let v1_bytes = make_sub_official(
        "1.0.0",
        json!({ "mode": "local_only", "disclosure": "Local" }),
    );
    let b1 = Bootstrap::custom(vec![("iris.subdemo".into(), "1.0.0".into(), v1_bytes)]).unwrap();
    let i1 = Installer::with_bundled(
        fixture.root.join("packages"),
        fixture.setup.state_directory.clone(),
        fixture.setup.resources.ledger.clone(),
        b1.pins(),
    );
    let scan1 = b1
        .scan(i1.clone(), &fixture.setup, &CancelToken::new())
        .unwrap();
    assert!(scan1.pending_reviews.is_empty());
    let rec1 = i1.record("iris.subdemo").unwrap().unwrap();
    assert_eq!(
        rec1.subtitle_transfer.as_ref().map(|s| s.mode),
        Some(iris_api::v2::SubtitleTransferMode::LocalOnly)
    );

    // Bundled upgrade switching LocalOnly -> HostMediated must NOT auto-upgrade silently.
    let v2_bytes = make_sub_official(
        "2.0.0",
        json!({
            "mode": "host_mediated",
            "endpoints": ["https://translate.example.com/v1/sub"],
            "max_payload_bytes": 65536,
            "disclosure": "Remote"
        }),
    );
    let b2 = Bootstrap::custom(vec![("iris.subdemo".into(), "2.0.0".into(), v2_bytes)]).unwrap();
    let i2 = Installer::with_bundled(
        fixture.root.join("packages"),
        fixture.setup.state_directory.clone(),
        fixture.setup.resources.ledger.clone(),
        b2.pins(),
    );
    let scan2 = b2.scan(i2, &fixture.setup, &CancelToken::new()).unwrap();
    assert_eq!(
        scan2.pending_reviews.len(),
        1,
        "official upgrade changing subtitle_transfer must require explicit review"
    );
    assert_eq!(scan2.pending_reviews[0].plugin_id, "iris.subdemo");
}

#[test]
fn official_recovery_requires_the_release_archive_and_suspended_candidate_on_every_load() {
    use crate::installation::{FaultStore, InitFailureCause, UpdateCommitState};
    let fixture = Fixture::new();
    let id = "iris.guides";
    let distribution = |version: &str| {
        Bootstrap::custom(vec![(
            id.into(),
            version.into(),
            official_package(id, version, &[Capability::UiOverlay]),
        )])
        .unwrap()
    };
    let old = distribution("1");
    let candidate = distribution("2");
    let installer = |bootstrap: &Bootstrap| {
        Installer::with_bundled(
            fixture.root.join("packages"),
            fixture.setup.state_directory.clone(),
            fixture.setup.resources.ledger.clone(),
            bootstrap.pins(),
        )
    };
    let initial = installer(&old);
    old.entries(initial.clone(), &fixture.setup).unwrap();
    let confirmed = initial.record(id).unwrap().unwrap();
    let previous = &old.entries[id];
    let mut next = installer(&candidate);
    let key = (id.to_string(), confirmed.digest);
    next.recovery.insert(key.clone(), old.pins[id].clone());
    // A disk record alone can never authorize the former distribution.
    assert!(next.load(&confirmed).is_err());
    candidate.entries(next.clone(), &fixture.setup).unwrap();
    let pending = next.record(id).unwrap().unwrap();
    assert_eq!(pending.commit_state, UpdateCommitState::PendingFirstUse);
    assert_eq!(pending.installation_id, confirmed.installation_id);
    assert!(next.rollback_failed_update(&pending).unwrap().is_none());
    FaultStore::new(next.root())
        .record_init_failure(
            &pending.installation_id,
            Some("2"),
            pending.digest,
            InitFailureCause::WasmFault(ErrorCode::Timeout),
            true,
        )
        .unwrap();
    let path = next.root().join("objects").join(&confirmed.object);
    // ZIP comments change the archive hash without changing any extracted file.
    let mut repacked = previous.bytes.to_vec();
    let n = repacked.len();
    repacked[n - 2..].copy_from_slice(&1u16.to_le_bytes());
    repacked.push(b'!');
    assert_eq!(
        Package::from_zip(&repacked, Provenance::ArchiveCheck)
            .unwrap()
            .digest,
        confirmed.digest
    );
    std::fs::write(&path, &repacked).unwrap();
    assert!(next.rollback_failed_update(&pending).unwrap().is_none());
    assert_eq!(next.record(id).unwrap().unwrap(), pending);
    std::fs::write(&path, &previous.bytes).unwrap();
    let mut wrong_pin = next.clone();
    wrong_pin.recovery.get_mut(&key).unwrap().content = [0; 32];
    assert!(
        wrong_pin
            .rollback_failed_update(&pending)
            .unwrap()
            .is_none()
    );
    let restored = next.rollback_failed_update(&pending).unwrap().unwrap();
    assert_eq!(restored, confirmed);
    assert_eq!(next.load(&restored).unwrap().manifest.version, "1");
    let entries = candidate.entries(next.clone(), &fixture.setup).unwrap();
    assert_eq!(entries[0].manifest.as_ref().unwrap().version, "1");
    assert_eq!(next.record(id).unwrap().unwrap(), confirmed);
    std::fs::write(&path, repacked).unwrap();
    assert!(next.load(&restored).is_err());
    assert!(
        candidate.entries(next.clone(), &fixture.setup).unwrap()[0]
            .record
            .is_err()
    );
    std::fs::write(&path, &previous.bytes).unwrap();
    // Scan must still expose the verified identity if the recovered package
    // itself is suspended. Execution resumes only after an explicit retry.
    let faults = FaultStore::new(next.root());
    for _ in 0..crate::installation::NORMAL_INIT_FAILURE_THRESHOLD {
        faults
            .record_init_failure(
                &restored.installation_id,
                Some("1"),
                restored.digest,
                InitFailureCause::WasmFault(ErrorCode::Timeout),
                false,
            )
            .unwrap();
    }
    assert!(next.load(&restored).is_err());
    let scan = candidate.entries(next.clone(), &fixture.setup).unwrap();
    assert_eq!(scan[0].record.as_ref().unwrap(), &restored);
    assert_eq!(scan[0].manifest.as_ref().unwrap().version, "1");
    faults
        .prepare_manual_retry(&restored.installation_id, Some("1"), restored.digest)
        .unwrap();
    assert_eq!(next.load(&restored).unwrap().manifest.version, "1");
    assert!(
        next.candidate_suspended(id, &restored.installation_id)
            .unwrap()
    );
    let successor = distribution("3");
    let latest = installer(&successor);
    successor.entries(latest.clone(), &fixture.setup).unwrap();
    let updated = latest.record(id).unwrap().unwrap();
    assert_eq!(updated.installation_id, confirmed.installation_id);
    assert_eq!(latest.load(&updated).unwrap().manifest.version, "3");
}

#[test]
fn current_official_archive_must_match_on_scan_install_and_every_load() {
    let fixture = Fixture::new();
    let boot = Bootstrap::embedded().unwrap();
    let mut installer = Installer::with_bundled(
        fixture.root.join("packages"),
        fixture.setup.state_directory.clone(),
        fixture.setup.resources.ledger.clone(),
        boot.pins(),
    );
    boot.entries(installer.clone(), &fixture.setup).unwrap();
    for (id, pin) in &boot.entries {
        let rec = installer.record(id).unwrap().unwrap();
        let path = installer.root().join("objects").join(&rec.object);
        let mut bytes = pin.bytes.to_vec();
        let n = bytes.len();
        bytes[n - 2..].copy_from_slice(&1u16.to_le_bytes());
        bytes.push(b'!');
        assert_eq!(
            Package::from_zip(&bytes, Provenance::ArchiveCheck)
                .unwrap()
                .digest,
            rec.digest
        );
        let approval = || Approval {
            digest: rec.digest,
            grants: rec.grants.clone(),
            network: rec.network.clone(),
            local_files: rec.local_files.clone(),
            subtitle_transfer: rec.subtitle_transfer.clone(),
            previous: Some((rec.installation_id.clone(), rec.digest)),
        };
        assert!(installer.install_bundled(&bytes, approval()).is_err());
        std::fs::write(&path, &bytes).unwrap();
        assert!(installer.load(&rec).is_err());
        assert!(installer.install_bundled(&pin.bytes, approval()).is_err());
        let scan = boot.entries(installer.clone(), &fixture.setup).unwrap();
        assert_eq!(
            scan.iter().find(|e| e.plugin_id == *id).unwrap().record,
            Err(ErrorCode::Denied)
        );
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
    }
}

#[test]
fn interrupted_rollback_uses_the_exact_build_even_with_repeated_versions() {
    use crate::installation::{FaultStore, InitFailureCause};
    let fixture = Fixture::new();
    let id = "iris.guides";
    let distribution = |version: &str, perms: &[Capability]| {
        Bootstrap::custom(vec![(
            id.into(),
            version.into(),
            official_package(id, version, perms),
        )])
        .unwrap()
    };
    let old = distribution("1", &[Capability::UiOverlay]);
    let other = distribution("1", &[]);
    let current = distribution("2", &[Capability::UiOverlay]);
    let installer = |b: &Bootstrap| {
        Installer::with_bundled(
            fixture.root.join("packages"),
            fixture.setup.state_directory.clone(),
            fixture.setup.resources.ledger.clone(),
            b.pins(),
        )
    };
    let initial = installer(&old);
    old.entries(initial.clone(), &fixture.setup).unwrap();
    let confirmed = initial.record(id).unwrap().unwrap();
    let mut next = installer(&current);
    for b in [&old, &other] {
        let pin = b.pins[id].clone();
        next.recovery.insert((id.into(), pin.content), pin);
    }
    assert_eq!(next.recovery.len(), 2);
    current.entries(next.clone(), &fixture.setup).unwrap();
    let pending = next.record(id).unwrap().unwrap();
    FaultStore::new(next.root())
        .record_init_failure(
            &pending.installation_id,
            Some("2"),
            pending.digest,
            InitFailureCause::WasmFault(ErrorCode::Timeout),
            true,
        )
        .unwrap();
    assert_eq!(
        current.entries(next.clone(), &fixture.setup).unwrap()[0]
            .record
            .as_ref()
            .unwrap(),
        &confirmed
    );
    assert_eq!(next.load(&confirmed).unwrap().digest, confirmed.digest);
}

#[test]
fn suspended_distribution_unwinds_an_unconfirmed_intermediate_before_loading() {
    use crate::installation::{FaultStore, InitFailureCause, UpdateCommitState};
    let fixture = Fixture::new();
    let id = "iris.webdav";
    let distribution = |v: &str| {
        Bootstrap::custom(vec![(id.into(), v.into(), official_package(id, v, &[]))]).unwrap()
    };
    let (a, b, c) = (distribution("1"), distribution("2"), distribution("3"));
    let installer = |dist: &Bootstrap| {
        let mut i = Installer::with_bundled(
            fixture.root.join("packages"),
            fixture.setup.state_directory.clone(),
            fixture.setup.resources.ledger.clone(),
            dist.pins(),
        );
        for d in [&a, &b, &c] {
            let pin = d.pins[id].clone();
            i.recovery.insert((id.to_owned(), pin.content), pin);
        }
        i
    };
    let scan = |d: &Bootstrap| {
        d.entries(installer(d), &fixture.setup)
            .unwrap()
            .remove(0)
            .record
    };
    let good = scan(&a).unwrap();
    let bad = scan(&b).unwrap();
    let i = installer(&b);
    FaultStore::new(i.root())
        .record_init_failure(
            &bad.installation_id,
            Some("2"),
            bad.digest,
            InitFailureCause::WasmFault(ErrorCode::Timeout),
            true,
        )
        .unwrap();
    assert_eq!(scan(&b).unwrap(), good);
    let pending = scan(&c).unwrap();
    assert_eq!(pending.commit_state, UpdateCommitState::PendingFirstUse);
    assert!(i.load(&pending).is_err());
    let mut untrusted = i.clone();
    untrusted.recovery.remove(&(id.to_owned(), good.digest));
    assert!(
        b.entries(untrusted, &fixture.setup).unwrap()[0]
            .record
            .is_err()
    );
    assert_eq!(i.record(id).unwrap().unwrap(), pending);
    assert_eq!(scan(&b).unwrap(), good);
    assert_eq!(scan(&b).unwrap(), good);
    assert_eq!(i.load(&good).unwrap().digest, good.digest);
    assert_eq!(scan(&c).unwrap().digest, pending.digest);
}

#[test]
fn returning_to_confirmed_distribution_before_first_use_preserves_confirmation() {
    use crate::installation::{FaultStore, InitFailureCause, UpdateCommitState};
    let f = Fixture::new();
    let id = "iris.webdav";
    let distro = |version: &str| {
        Bootstrap::custom(vec![(
            id.into(),
            version.into(),
            official_package(id, version, &[]),
        )])
        .unwrap()
    };
    let a = distro("1");
    let b = distro("2");
    let installer = |d: &Bootstrap| {
        Installer::with_bundled(
            f.root.join("packages"),
            f.setup.state_directory.clone(),
            f.setup.resources.ledger.clone(),
            d.pins(),
        )
    };
    let scan = |d: &Bootstrap| d.entries(installer(d), &f.setup).unwrap().remove(0).record;
    let good = scan(&a).unwrap();
    let pending = scan(&b).unwrap();
    assert_eq!(pending.commit_state, UpdateCommitState::PendingFirstUse);
    let i = installer(&a);
    let obj = i.root().join("objects").join(&good.object);
    let bytes = std::fs::read(&obj).unwrap();
    // Reusing a known content digest must still verify the exact archive.
    let mut repacked = bytes.clone();
    repacked.extend_from_slice(b"changed");
    std::fs::write(&obj, repacked).unwrap();
    assert!(scan(&a).is_err());
    assert_eq!(i.record(id).unwrap().unwrap(), pending);
    std::fs::write(&obj, bytes).unwrap();
    assert_eq!(scan(&a).unwrap(), good);
    let restored = scan(&a).unwrap();
    assert_eq!(restored, good);
    assert!(!i.root().join("objects").join(&pending.object).exists());
    assert_eq!(i.load(&restored).unwrap().digest, good.digest);
    let failure = FaultStore::new(i.root())
        .record_init_failure(
            &restored.installation_id,
            Some("1"),
            restored.digest,
            InitFailureCause::WasmFault(ErrorCode::Timeout),
            restored.commit_state == UpdateCommitState::PendingFirstUse,
        )
        .unwrap();
    assert!(!failure.suspended);
}

#[test]
fn suspended_confirmed_distribution_can_be_identified_but_not_run_after_downgrade() {
    use crate::installation::{
        FaultStore, InitFailureCause, NORMAL_INIT_FAILURE_THRESHOLD, UpdateCommitState,
    };
    let f = Fixture::new();
    let id = "iris.webdav";
    let dist = |v: &str| {
        Bootstrap::custom(vec![(id.into(), v.into(), official_package(id, v, &[]))]).unwrap()
    };
    let a = dist("1");
    let b = dist("2");
    let installer = |d: &Bootstrap| {
        Installer::with_bundled(
            f.root.join("packages"),
            f.setup.state_directory.clone(),
            f.setup.resources.ledger.clone(),
            d.pins(),
        )
    };
    let scan = |d: &Bootstrap| d.entries(installer(d), &f.setup).unwrap().remove(0);
    let good = scan(&a).record.unwrap();
    let i = installer(&a);
    let faults = FaultStore::new(i.root());
    for _ in 0..NORMAL_INIT_FAILURE_THRESHOLD {
        faults
            .record_init_failure(
                &good.installation_id,
                Some("1"),
                good.digest,
                InitFailureCause::WasmFault(ErrorCode::Timeout),
                false,
            )
            .unwrap();
    }
    let pending = scan(&b).record.unwrap();
    assert_eq!(pending.commit_state, UpdateCommitState::PendingFirstUse);
    let path = i.root().join("objects").join(&good.object);
    let mut repacked = a.entries[id].bytes.to_vec();
    let n = repacked.len();
    repacked[n - 2..].copy_from_slice(&1u16.to_le_bytes());
    repacked.push(b'!');
    assert_eq!(
        Package::from_zip(&repacked, Provenance::ArchiveCheck)
            .unwrap()
            .digest,
        good.digest
    );
    std::fs::write(&path, repacked).unwrap();
    assert!(scan(&a).record.is_err());
    assert_eq!(i.record(id).unwrap().unwrap(), pending);
    std::fs::write(&path, &a.entries[id].bytes).unwrap();
    for _ in 0..2 {
        let entry = scan(&a);
        assert_eq!(entry.record.unwrap(), good);
        assert_eq!(entry.manifest.unwrap().version, "1");
        assert!(matches!(i.load(&good), Err(ErrorCode::Denied)));
    }
    let active = i.prepare_manual_retry(&good, Some("1")).unwrap();
    assert_eq!(i.load(&active).unwrap().digest, good.digest);
}
