use super::*;
use std::io::Write;
use zip::write::SimpleFileOptions;

fn archive(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for (name, bytes) in entries {
        zip.start_file(
            *name,
            SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored),
        )
        .unwrap();
        zip.write_all(bytes).unwrap();
    }
    zip.finish().unwrap().into_inner()
}

const MANIFEST: &[u8] = br#"{"id":"test.example","name":"test","version":"1","api_version":"0.0.1","protocol":2,"abi":2,"entry":"plugin.wasm"}"#;

#[test]
fn validates_whole_package_and_rejects_ambiguous_paths() {
    let bytes = archive(&[("plugin.json", MANIFEST), ("plugin.wasm", b"wasm")]);
    assert!(Package::from_zip(&bytes, Provenance::User).is_ok());
    for name in [
        "../evil",
        "/absolute",
        "C:/evil",
        "assets/../evil",
        "assets\\evil",
        "assets/CON.txt",
        "assets/foo.",
    ] {
        assert!(validate_path(name).is_err(), "{name}");
    }
    for name in ["PLUGIN.JSON", "assets/../plugin.json"] {
        let bytes = archive(&[
            ("plugin.json", MANIFEST),
            ("plugin.wasm", b"x"),
            (name, b"x"),
        ]);
        assert!(Package::from_zip(&bytes, Provenance::User).is_err());
    }
    let bytes = archive(&[
        ("plugin.json", MANIFEST),
        ("plugin.wasm", b"x"),
        ("assets/a", b"x"),
        ("assets/a/b", b"x"),
    ]);
    assert!(Package::from_zip(&bytes, Provenance::User).is_err());
}

#[test]
fn reserved_identity_requires_the_host_digest() {
    let official = String::from_utf8(MANIFEST.to_vec())
        .unwrap()
        .replace("test.example", "iris.guides");
    let bytes = archive(&[("plugin.json", official.as_bytes()), ("plugin.wasm", b"x")]);
    assert!(matches!(
        Package::from_zip(&bytes, Provenance::User),
        Err(ErrorCode::Denied)
    ));
    assert!(Package::from_zip(&bytes, Provenance::Bundled(&BTreeMap::new())).is_err());
}

#[test]
fn rejects_size_bombs_and_duplicate_manifest_keys_before_execution() {
    let bad = br#"{"id":"first","id":"second"}"#;
    let bytes = archive(&[("plugin.json", bad), ("plugin.wasm", b"x")]);
    assert!(Package::from_zip(&bytes, Provenance::User).is_err());
    let bytes = archive(&[
        ("plugin.json", &vec![b' '; MESSAGE_LIMIT + 1]),
        ("plugin.wasm", b"x"),
    ]);
    assert!(matches!(
        Package::from_zip(&bytes, Provenance::User),
        Err(ErrorCode::QuotaExceeded)
    ));
}

#[test]
fn preview_and_rejected_reserved_package_do_not_register_redaction() {
    for (id, field) in [
        ("test.preview", "PreviewCedar85"),
        ("iris.rejected", "RejectedBirch85"),
    ] {
        let sample = format!("{field}=plainvalue");
        assert_eq!(iris_core::logging::redact_text(&sample), sample);
        let mut manifest: serde_json::Value = serde_json::from_slice(MANIFEST).unwrap();
        manifest["id"] = id.into();
        manifest["sensitive_keys"] = serde_json::json!([field]);
        let bytes = archive(&[
            ("plugin.json", &serde_json::to_vec(&manifest).unwrap()),
            ("plugin.wasm", b"wasm"),
        ]);
        let result = Package::from_zip(&bytes, Provenance::User);
        if id.starts_with("iris.") {
            assert!(matches!(result, Err(ErrorCode::Denied)));
        } else {
            assert!(result.is_ok());
        }
        assert_eq!(iris_core::logging::redact_text(&sample), sample);
    }
}

#[test]
fn manifest_ignores_unknown_theme_cosmetic_keys_with_warning_while_rejecting_chrome_and_smuggling()
{
    let future_theme = br##"{
        "id": "test.future_theme",
        "name": "Future Theme",
        "version": "1.0.0",
        "api_version": "0.0.1",
        "protocol": 2,
        "abi": 2,
        "entry": null,
        "permissions": ["ui_theme"],
        "theme": {
            "name": "Future",
            "future_palette_hint": "#112233",
            "shell": {
                "titlebar": "hidden",
                "future_shell_flag": true
            }
        }
    }"##;
    let bytes = archive(&[("plugin.json", future_theme)]);
    let pkg = Package::from_zip(&bytes, Provenance::User).unwrap();
    assert!(!pkg.skipped_keys.is_empty());
    assert!(
        pkg.skipped_keys
            .iter()
            .any(|k| k.contains("future_palette_hint"))
    );
    assert!(
        pkg.skipped_keys
            .iter()
            .any(|k| k.contains("future_shell_flag"))
    );

    // Removed top-level `chrome` field and arbitrary unknown security fields stay strictly rejected.
    let legacy_chrome = br#"{
        "id": "test.legacy_chrome",
        "name": "Legacy",
        "version": "1.0.0",
        "api_version": "0.0.1",
        "protocol": 2,
        "abi": 2,
        "entry": "plugin.wasm",
        "chrome": { "floating_dock": true }
    }"#;
    let bytes = archive(&[("plugin.json", legacy_chrome), ("plugin.wasm", b"wasm")]);
    assert!(Package::from_zip(&bytes, Provenance::User).is_err());

    let unknown_top = br#"{
        "id": "test.unknown_top",
        "name": "Unknown",
        "version": "1.0.0",
        "api_version": "0.0.1",
        "protocol": 2,
        "abi": 2,
        "entry": "plugin.wasm",
        "extra_security_field": true
    }"#;
    let bytes = archive(&[("plugin.json", unknown_top), ("plugin.wasm", b"wasm")]);
    assert!(Package::from_zip(&bytes, Provenance::User).is_err());
}

#[test]
fn explicit_null_preset_and_legacy_prior_presets_manifest_behave_correctly() {
    // Explicit `"preset": null` and `"api_version": null` must pass `decode_exact_with_open_keys`.
    let explicit_null_preset = br#"{
        "id": "test.null_preset",
        "name": "Null Preset",
        "version": "1.0.0",
        "api_version": "0.0.1",
        "protocol": 2,
        "abi": 2,
        "entry": "plugin.wasm",
        "preset": null
    }"#;
    let bytes = archive(&[
        ("plugin.json", explicit_null_preset),
        ("plugin.wasm", b"wasm"),
    ]);
    let pkg = Package::from_zip(&bytes, Provenance::User).expect("explicit preset:null must parse");
    assert_eq!(pkg.manifest.preset, None);

    let explicit_null_api = br#"{
        "id": "test.null_api",
        "name": "Null Api",
        "version": "1.0.0",
        "api_version": null,
        "protocol": 2,
        "abi": 2,
        "entry": "plugin.wasm"
    }"#;
    let bytes = archive(&[("plugin.json", explicit_null_api), ("plugin.wasm", b"wasm")]);
    let pkg =
        Package::from_zip(&bytes, Provenance::User).expect("explicit api_version:null must parse");
    assert_eq!(pkg.manifest.api_version, None);

    // Pre-0.0.1 archive with retired `"presets": [...]` and no `"api_version"`:
    // rejected by `Package::from_zip`, but readable by digest-pinned `read_prior_manifest_from_zip`.
    let legacy_presets = br#"{
        "id": "community.legacy",
        "name": "Legacy Community Plugin",
        "version": "0.1.0",
        "protocol": 2,
        "abi": 2,
        "entry": "plugin.wasm",
        "permissions": ["media_source"],
        "presets": [{"id": "mode1", "name": "Mode 1"}]
    }"#;
    let legacy_bytes = archive(&[("plugin.json", legacy_presets), ("plugin.wasm", b"wasm")]);
    assert!(Package::from_zip(&legacy_bytes, Provenance::User).is_err());

    let files = Package::extract_zip_files(&legacy_bytes).unwrap();
    let digest = Package::content_digest(&files).unwrap();
    let prior = Package::read_prior_manifest_from_zip(
        &legacy_bytes,
        digest,
        "community.legacy",
        Provenance::User,
    )
    .expect("legacy installed archive with presets should yield metadata");
    assert_eq!(prior.name, "Legacy Community Plugin");
    assert_eq!(prior.version, "0.1.0");
    assert_eq!(prior.api_version, None);
    assert_eq!(prior.permissions.len(), 1);

    // Tampered digest or mismatched plugin_id must return None.
    assert!(
        Package::read_prior_manifest_from_zip(
            &legacy_bytes,
            [0u8; 32],
            "community.legacy",
            Provenance::User
        )
        .is_none()
    );
    assert!(
        Package::read_prior_manifest_from_zip(
            &legacy_bytes,
            digest,
            "other.plugin",
            Provenance::User
        )
        .is_none()
    );

    // Compatible api_version + retired `"presets"` must NOT bypass schema validation.
    let mixed = br#"{
        "id": "community.mixed",
        "name": "Mixed",
        "version": "0.2.0",
        "api_version": "0.0.1",
        "protocol": 2,
        "abi": 2,
        "entry": "plugin.wasm",
        "presets": [{"id": "mode1", "name": "Mode 1"}]
    }"#;
    let mixed_bytes = archive(&[("plugin.json", mixed), ("plugin.wasm", b"wasm")]);
    let mixed_digest =
        Package::content_digest(&Package::extract_zip_files(&mixed_bytes).unwrap()).unwrap();
    assert!(
        Package::read_prior_manifest_from_zip(
            &mixed_bytes,
            mixed_digest,
            "community.mixed",
            Provenance::User
        )
        .is_none()
    );
}
