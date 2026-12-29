//! The fixtures are the shipped bytes. All damaged copies stay in memory.
use super::*;
use crate::catalog::{LocalTrust, Revocations};
use serde_json::{Value, json};
use std::io::{Cursor, Read, Write};
use zip::{CompressionMethod, ZipArchive, ZipWriter, write::SimpleFileOptions};

fn index() -> Value {
    serde_json::from_slice(INDEX).unwrap()
}

fn inspect_index(value: &Value) -> Result<Bundled, CatalogError> {
    inspect(value.to_string().as_bytes(), &FILES)
}

#[test]
fn embedded_metadata_never_supplies_release_authority() {
    for mode in [ProfileMode::Safe, ProfileMode::Private] {
        assert_eq!(
            Bundled::embedded(mode).err(),
            Some(CatalogError::Install(InstallError::ReadOnly))
        );
    }
    let inventory = Bundled::embedded(ProfileMode::Normal).unwrap();
    let index = index();
    assert_eq!(inventory.declared_source_sha256(), index["source_sha256"]);
    assert_eq!(inventory.packages().len(), FILES.len());
    let trust = LocalTrust::default();
    let mut revoked = Revocations::default();
    for (package, (file, _)) in inventory.packages().iter().zip(FILES) {
        let manifest = package.manifest();
        let row = index["packages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["file"] == file)
            .unwrap();
        assert_eq!(manifest.id, row["id"]);
        assert_eq!(manifest.version, row["version"]);
        assert_eq!(hex_encode(&package.sha256()), row["sha256"]);
        assert_eq!(hex_encode(&package.content_sha256()), row["content_sha256"]);
        assert_eq!(manifest.api_version.as_deref(), Some("0.0.9"));
        assert!(manifest.check_api_compatibility("0.0.10").is_compatible());
        for host in ["0.0.8", "0.1.0"] {
            assert!(!manifest.check_api_compatibility(host).is_compatible());
        }
        assert_eq!(
            package.check_release(&trust).err(),
            Some(InstallError::Untrusted)
        );
        revoked.revoke_version(&manifest.id, &manifest.version);
        assert_eq!(
            package.check_release(&revoked.enforce(&trust)).err(),
            Some(InstallError::Revoked)
        );
    }
}

#[test]
fn missing_or_revoked_authority_stops_before_reading_a_selected_copy() {
    let path = std::env::temp_dir().join(format!("iris-bundle-review-{}", std::process::id()));
    std::fs::create_dir(&path).unwrap();
    let directory = path.canonicalize().unwrap();
    let store = InstallStore::open(&directory, ProfileMode::Normal).unwrap();
    let inventory = Bundled::embedded(ProfileMode::Normal).unwrap();
    let trust = LocalTrust::default();
    let mut revoked = Revocations::default();
    let missing = directory.join("missing.irisplugin");
    for package in inventory.packages() {
        assert_eq!(
            package.review_copy(&store, &missing, &trust).err(),
            Some(InstallError::Untrusted)
        );
        revoked.revoke_version(&package.manifest().id, &package.manifest().version);
        assert_eq!(
            package
                .review_copy(&store, &missing, &revoked.enforce(&trust))
                .err(),
            Some(InstallError::Revoked)
        );
    }
    assert!(store.selections().unwrap().is_empty());
    std::fs::remove_dir(path).unwrap();
}

#[test]
fn only_the_exact_set_of_fixed_assets_can_be_discovered() {
    use CatalogError::InvalidDirectory;
    let mut value = index();
    value["packages"].as_array_mut().unwrap().reverse();
    let reversed = inspect_index(&value).unwrap();
    assert_eq!(reversed.packages()[0].manifest().id, "iris.guides");
    value["packages"][1] = value["packages"][0].clone();
    assert_eq!(inspect_index(&value).err(), Some(InvalidDirectory));
    value["packages"].as_array_mut().unwrap().pop();
    assert_eq!(inspect_index(&value).err(), Some(InvalidDirectory));
    for file in [
        "../iris.guides.irisplugin",
        "IRIS.guides.irisplugin",
        "unknown.irisplugin",
    ] {
        let mut value = index();
        value["packages"][0]["file"] = json!(file);
        assert_eq!(inspect_index(&value).err(), Some(InvalidDirectory));
    }
    for (field, data) in [
        ("schema", json!(2)),
        ("source_sha256", json!("F".repeat(64))),
        ("trusted", json!(true)),
    ] {
        let mut value = index();
        value[field] = data;
        assert_eq!(inspect_index(&value).err(), Some(InvalidDirectory));
    }
    let duplicate = std::str::from_utf8(INDEX)
        .unwrap()
        .replacen('{', "{\"schema\":1,", 1);
    assert_eq!(
        inspect(duplicate.as_bytes(), &FILES).err(),
        Some(InvalidDirectory)
    );
    let mut padded = INDEX.to_vec();
    padded.resize(INDEX_LIMIT + 1, b' ');
    assert_eq!(inspect(&padded, &FILES).err(), Some(InvalidDirectory));
}

#[test]
fn each_identity_and_each_digest_is_required() {
    use CatalogError::{InvalidChecksums, InvalidDirectory, Mismatch};
    for (field, data, error) in [
        ("id", json!("community.guides"), Mismatch),
        ("id", index()["packages"][1]["id"].clone(), Mismatch),
        ("version", json!("0.0.007"), Mismatch),
        ("version", json!("0.0.999"), Mismatch),
        ("official", json!(true), InvalidDirectory),
        ("sha256", json!("a".repeat(64)), InvalidChecksums),
        ("content_sha256", json!("0".repeat(64)), InvalidChecksums),
    ] {
        let mut value = index();
        value["packages"][0][field] = data;
        assert_eq!(inspect_index(&value).err(), Some(error), "{field}");
    }
    let mut bytes = FILES[1].1.to_vec();
    bytes[0] ^= 1;
    let damaged = [FILES[0], (FILES[1].0, bytes.as_slice())];
    assert_eq!(inspect(INDEX, &damaged).err(), Some(InvalidChecksums));
}

// Repackage the original module with an edited manifest. Recompute both
// digests so the negative cases exercise the bounded decoder and API checks.
fn changed_package(api: &str, extra: bool) -> Result<Bundled, CatalogError> {
    let mut original = ZipArchive::new(Cursor::new(FILES[0].1)).unwrap();
    let mut manifest: Value =
        serde_json::from_reader(original.by_name("plugin.json").unwrap()).unwrap();
    manifest["api_version"] = json!(api);
    let mut wasm = Vec::new();
    original
        .by_name("plugin.wasm")
        .unwrap()
        .read_to_end(&mut wasm)
        .unwrap();
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
    let mut content = Vec::new();
    for (name, bytes) in [
        ("plugin.json", serde_json::to_vec(&manifest).unwrap()),
        ("plugin.wasm", wasm),
    ] {
        zip.start_file(name, options).unwrap();
        zip.write_all(&bytes).unwrap();
        for data in [name.as_bytes(), bytes.as_slice()] {
            content.extend_from_slice(&(data.len() as u64).to_le_bytes());
            content.extend_from_slice(data);
        }
    }
    if extra {
        zip.start_file("assets/extra.txt", options).unwrap();
    }
    let bytes = zip.finish().unwrap().into_inner();
    let mut value = index();
    let row = value["packages"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|row| row["file"] == FILES[0].0)
        .unwrap();
    row["sha256"] = json!(hex_encode(digest(&SHA256, &bytes).as_ref()));
    row["content_sha256"] = json!(hex_encode(digest(&SHA256, &content).as_ref()));
    let inputs = [(FILES[0].0, bytes.as_slice()), FILES[1]];
    inspect(value.to_string().as_bytes(), &inputs)
}

#[test]
fn valid_digests_still_require_exact_members_and_supported_api() {
    for api in ["0.1.8", iris_api::PLUGIN_API_VERSION] {
        let inventory = changed_package(api, false).unwrap();
        let first = &inventory.packages()[0];
        assert_eq!(first.manifest().api_version.as_deref(), Some(api));
        assert_eq!(
            first.check_release(&LocalTrust::default()).err(),
            Some(InstallError::Untrusted)
        );
    }
    for api in ["0.0.999", "0.1.9"] {
        assert_eq!(
            changed_package(api, false).err(),
            Some(CatalogError::IncompatibleApi)
        );
    }
    assert_eq!(
        changed_package("0.0.9", true).err(),
        Some(CatalogError::Install(InstallError::Archive))
    );
}
