use super::*;
use crate::ledger::Resource;
use crate::runtime::Resources;
use crate::storage::Storage;
use iris_api::v2::Capability;
use iris_base::net::http_client::HttpCancel;
use iris_core::vault::CredentialVault;
use serde_json::json;
use std::{
    collections::BTreeSet,
    io::{Cursor, Read, Write},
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
            let mut archive = zip::ZipArchive::new(Cursor::new(&bytes))
                .map_err(|_| ErrorCode::InvalidArgument)?;
            let mut names = Vec::new();
            for i in 0..archive.len() {
                let f = archive
                    .by_index(i)
                    .map_err(|_| ErrorCode::InvalidArgument)?;
                names.push(
                    f.name()
                        .map_err(|_| ErrorCode::InvalidArgument)?
                        .into_owned(),
                );
            }
            names.sort();
            let mut hash = ring::digest::Context::new(&ring::digest::SHA256);
            for name in names {
                let mut buf = Vec::new();
                archive
                    .by_name(&name)
                    .map_err(|_| ErrorCode::InvalidArgument)?
                    .read_to_end(&mut buf)
                    .map_err(|_| ErrorCode::IoError)?;
                hash.update(&(name.len() as u64).to_le_bytes());
                hash.update(name.as_bytes());
                hash.update(&(buf.len() as u64).to_le_bytes());
                hash.update(&buf);
            }
            let content_sha256: [u8; 32] = hash
                .finish()
                .as_ref()
                .try_into()
                .map_err(|_| ErrorCode::Internal)?;
            let single = BTreeMap::from([(id.clone(), content_sha256)]);
            Package::from_zip(&bytes, Provenance::Bundled(&single))?;
            pins.insert(id.clone(), content_sha256);
            entries.insert(
                id,
                Pin {
                    sha256,
                    content_sha256,
                    version,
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
