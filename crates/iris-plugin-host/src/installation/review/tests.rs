use super::*;
use crate::installation::random_identity;
use std::io::{Cursor, Write};
fn package_with_api(wasm: &[u8], name: &str, api_version: Option<&str>) -> Vec<u8> {
    let mut manifest = serde_json::json!({
        "id": "test.review",
        "name": name,
        "version": "1",
        "protocol": 2,
        "abi": 2,
        "entry": "plugin.wasm"
    });
    if let Some(api) = api_version {
        manifest["api_version"] = serde_json::json!(api);
    }
    let manifest_bytes = serde_json::to_vec(&manifest).unwrap();
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for (name, bytes) in [
        ("plugin.json", manifest_bytes.as_slice()),
        ("plugin.wasm", wasm),
    ] {
        zip.start_file(name, zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(bytes).unwrap();
    }
    zip.finish().unwrap().into_inner()
}
fn package(wasm: &[u8], name: &str) -> Vec<u8> {
    package_with_api(wasm, name, Some(iris_api::PLUGIN_API_VERSION))
}
#[test]
fn review_compiles_without_executing_and_approval_uses_the_reviewed_bytes() {
    let root = std::env::temp_dir().join(format!("iris-v2-review-{}", random_identity().unwrap()));
    std::fs::create_dir_all(&root).unwrap();
    let resources = Resources::new().unwrap();
    let mut installer = Installer::for_test_dir(&root, resources.ledger.clone());
    let path = root.join("candidate.irisplugin");
    std::fs::write(&path, package(b"invalid-module", "Invalid")).unwrap();
    assert!(Review::read(&path, &installer, &resources, &CancelToken::new()).is_err());
    assert!(installer.entries().unwrap().is_empty());
    // The start trap proves review never instantiates or executes unapproved code.
    let wasm = wat::parse_str(r#"(module (memory (export "memory") 1) (func $start unreachable) (start $start) (func (export "iris_abi_version") (result i32) i32.const 2) (func (export "iris_alloc") (param i32) (result i32) i32.const 1) (func (export "iris_dealloc") (param i32 i32)) (func (export "iris_on_event") (param i32 i32) (result i64) i64.const 0))"#).unwrap();
    std::fs::write(&path, package(&wasm, "Reviewed")).unwrap();
    let review = Review::read(&path, &installer, &resources, &CancelToken::new()).unwrap();
    let digest = review.digest();
    std::fs::write(&path, package(&wasm, "Replaced after review")).unwrap();
    let installed = review
        .approve_with_cleanup(&mut installer, BTreeSet::new(), false, |_| Ok(()))
        .unwrap();
    assert_eq!(installed.digest, digest);
    assert_eq!(
        installer.load(&installed).unwrap().manifest.name,
        "Reviewed"
    );
    let review = Review::read(&path, &installer, &resources, &CancelToken::new()).unwrap();
    let other = Review::read(&path, &installer, &resources, &CancelToken::new()).unwrap();
    other
        .approve_with_cleanup(&mut installer, BTreeSet::new(), false, |_| Ok(()))
        .unwrap();
    assert_eq!(
        review.approve_with_cleanup(&mut installer, BTreeSet::new(), true, |_| Ok(())),
        Err(ErrorCode::StaleHandle)
    );
    let mut expired = Review::read(&path, &installer, &resources, &CancelToken::new()).unwrap();
    expired.expires = Deadline::at(std::time::Instant::now() - Duration::from_secs(1));
    assert_eq!(
        expired.approve_with_cleanup(&mut installer, BTreeSet::new(), false, |_| Ok(())),
        Err(ErrorCode::StaleHandle)
    );
    let mut refreshed = Review::read(&path, &installer, &resources, &CancelToken::new()).unwrap();
    refreshed.expires = Deadline::at(std::time::Instant::now() - Duration::from_secs(1));
    refreshed.refresh_expiry();
    assert!(
        refreshed
            .approve_with_cleanup(&mut installer, BTreeSet::new(), false, |_| Ok(()))
            .is_ok()
    );
    assert_eq!(resources.ledger.used(None, Resource::HostBytes), 0);
    assert!(
        root.canonicalize()
            .unwrap()
            .starts_with(std::env::temp_dir().canonicalize().unwrap())
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn review_rejects_missing_and_incompatible_api_version_while_preserving_prior_manifest() {
    use crate::package::{Package, Provenance};

    let root =
        std::env::temp_dir().join(format!("iris-v2-review-api-{}", random_identity().unwrap()));
    std::fs::create_dir_all(&root).unwrap();
    let resources = Resources::new().unwrap();
    let mut installer = Installer::for_test_dir(&root, resources.ledger.clone());
    let path = root.join("candidate.irisplugin");

    // Wasm that traps if compiled/executed is not needed; use a small valid module so
    // only the API compatibility gate rejects it.
    let wasm = wat::parse_str(r#"(module (memory (export "memory") 1) (func (export "iris_abi_version") (result i32) i32.const 2) (func (export "iris_alloc") (param i32) (result i32) i32.const 1) (func (export "iris_dealloc") (param i32 i32)) (func (export "iris_on_event") (param i32 i32) (result i64) i64.const 0))"#).unwrap();

    for api_ver in [None, Some("0.0.0"), Some("9.0.0")] {
        let bytes = package_with_api(&wasm, "ApiGate", api_ver);
        std::fs::write(&path, &bytes).unwrap();
        let err = match Review::read_detailed(&path, &installer, &resources, &CancelToken::new()) {
            Ok(_) => panic!("expected review to reject api_version={api_ver:?}"),
            Err(err) => err,
        };
        assert_eq!(err.0, ErrorCode::Unsupported);
        assert!(
            err.1.as_ref().is_some_and(|msg| !msg.is_empty()),
            "expected diagnostic message for api_version={api_ver:?}"
        );
    }

    // Install a legacy package without `api_version` directly and verify `read_prior_manifest`
    // continues to read it cleanly so upgrades/escalation checks remain intact.
    let legacy_bytes = package_with_api(&wasm, "Legacy", None);
    let digest = Package::from_zip(&legacy_bytes, Provenance::User)
        .unwrap()
        .digest;
    let installed = installer
        .install(
            &legacy_bytes,
            Approval {
                digest,
                grants: BTreeSet::new(),
                network: iris_api::v2::NetworkDeclaration::default(),
                local_files: vec![],
                subtitle_transfer: None,
                previous: None,
            },
        )
        .unwrap();
    let prior = installer
        .read_manifest(&installed)
        .expect("read_manifest must still succeed without api_version");
    assert_eq!(prior.api_version, None);

    std::fs::remove_dir_all(root).unwrap();
}
