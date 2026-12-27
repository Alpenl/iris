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

const MANIFEST: &[u8] = br#"{"id":"test.example","name":"test","version":"1","api_version":"0.0.3","protocol":2,"abi":2,"entry":"plugin.wasm"}"#;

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

#[cfg(unix)]
#[test]
fn read_zip_rejects_symlinked_archives() {
    use std::os::unix::fs::symlink;

    let root = std::env::temp_dir().join(format!("iris-package-symlink-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let target = root.join("target.irisplugin");
    let alias = root.join("alias.irisplugin");
    std::fs::write(
        &target,
        archive(&[("plugin.json", MANIFEST), ("plugin.wasm", b"wasm")]),
    )
    .unwrap();
    symlink(&target, &alias).unwrap();

    assert!(matches!(
        Package::read_zip(&alias, Provenance::User),
        Err(ErrorCode::Unsupported)
    ));
    std::fs::remove_dir_all(root).unwrap();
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
fn manifest_strictly_rejects_unknown_and_removed_theme_preset_and_top_level_keys() {
    for rejected_theme in [
        br##"{
            "id": "test.unknown_theme_key",
            "name": "Unknown Theme",
            "version": "1.0.0",
            "api_version": "0.0.3",
            "protocol": 2,
            "abi": 2,
            "entry": null,
            "permissions": ["ui_theme"],
            "theme": { "name": "Future", "future_palette_hint": "#112233" }
        }"##
        .as_slice(),
        br##"{
            "id": "test.legacy_density",
            "name": "Legacy Density",
            "version": "1.0.0",
            "api_version": "0.0.3",
            "protocol": 2,
            "abi": 2,
            "entry": null,
            "permissions": ["ui_theme"],
            "theme": { "name": "Legacy", "density": "compact" }
        }"##,
        br##"{
            "id": "test.legacy_shell",
            "name": "Legacy Shell",
            "version": "1.0.0",
            "api_version": "0.0.3",
            "protocol": 2,
            "abi": 2,
            "entry": null,
            "permissions": ["ui_theme"],
            "theme": { "name": "Legacy", "shell": { "titlebar": "hidden" } }
        }"##,
        br##"{
            "id": "test.legacy_preset_chrome",
            "name": "Legacy Preset",
            "version": "1.0.0",
            "api_version": "0.0.3",
            "protocol": 2,
            "abi": 2,
            "entry": null,
            "preset": { "name": "Old", "layout": { "chrome_style": "floating" } }
        }"##,
    ] {
        let bytes = archive(&[("plugin.json", rejected_theme)]);
        assert!(Package::from_zip(&bytes, Provenance::User).is_err());
    }

    // Valid theme + orthogonal preset layout strictly passes.
    let valid_decl = br##"{
        "id": "test.valid_decl",
        "name": "Valid Decl",
        "version": "1.0.0",
        "api_version": "0.0.3",
        "protocol": 2,
        "abi": 2,
        "entry": null,
        "permissions": ["ui_theme"],
        "theme": {
            "name": "Clean",
            "mode": "dark",
            "shell": { "hide_dividers": true, "floating_dock_max_width": 840.0, "dock_margin": 12.0 }
        },
        "preset": {
            "name": "Cinema",
            "layout": {
                "theme": "glacier",
                "window_frame": "frameless",
                "dock_style": "floating",
                "fit_window_to_video": false,
                "sidebar_mode": "browse"
            }
        }
    }"##;
    let bytes = archive(&[("plugin.json", valid_decl)]);
    assert!(Package::from_zip(&bytes, Provenance::User).is_ok());

    // Removed top-level `chrome`, `presets`, and unknown fields stay strictly rejected.
    for rejected_wasm in [
        br#"{
            "id": "test.legacy_chrome",
            "name": "Legacy",
            "version": "1.0.0",
            "api_version": "0.0.3",
            "protocol": 2,
            "abi": 2,
            "entry": "plugin.wasm",
            "chrome": { "floating_dock": true }
        }"#
        .as_slice(),
        br#"{
            "id": "test.legacy_presets",
            "name": "Legacy",
            "version": "1.0.0",
            "protocol": 2,
            "abi": 2,
            "entry": "plugin.wasm",
            "presets": [{"id": "mode1", "name": "Mode 1"}]
        }"#,
        br#"{
            "id": "test.unknown_top",
            "name": "Unknown",
            "version": "1.0.0",
            "api_version": "0.0.3",
            "protocol": 2,
            "abi": 2,
            "entry": "plugin.wasm",
            "extra_security_field": true
        }"#,
    ] {
        let bytes = archive(&[("plugin.json", rejected_wasm), ("plugin.wasm", b"wasm")]);
        assert!(Package::from_zip(&bytes, Provenance::User).is_err());
    }
}

#[test]
fn explicit_null_preset_and_api_version_parse_cleanly() {
    let explicit_null_preset = br#"{
        "id": "test.null_preset",
        "name": "Null Preset",
        "version": "1.0.0",
        "api_version": "0.0.3",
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
}

#[test]
fn theme_and_workbench_font_assets_validate_sfnt_and_api_floor() {
    let real_ttf = std::fs::read(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../Resources/Fonts/IBMPlexMono-Regular.ttf"),
    )
    .expect("bundled font fixture must exist");

    // Theme-only package (no workbench section) declaring valid bundled TTF + RTL on API 0.1.5 passes.
    let valid_theme_manifest = br##"{
        "id": "test.custom_font_theme",
        "name": "Custom Font Theme",
        "version": "1.0.0",
        "api_version": "0.1.5",
        "protocol": 2,
        "abi": 2,
        "entry": null,
        "permissions": ["ui_theme"],
        "theme": {
            "name": "Arabic Mono",
            "direction": "rtl",
            "fonts": { "mono": "assets/mono.ttf" }
        }
    }"##;
    let valid_bytes = archive(&[
        ("plugin.json", valid_theme_manifest),
        ("assets/mono.ttf", &real_ttf),
    ]);
    assert!(Package::from_zip(&valid_bytes, Provenance::User).is_ok());

    // Missing font asset is rejected.
    let missing_font = archive(&[("plugin.json", valid_theme_manifest)]);
    let missing_err = Package::from_zip_detailed(&missing_font, Provenance::User)
        .err()
        .expect("missing theme font must fail");
    assert!(
        missing_err
            .diagnostics
            .iter()
            .any(|d| d.code == "missing_font_asset")
    );

    // Malformed / TTC / truncated font payloads are rejected before installation.
    for bad_font in [
        b"ttcf\0\x01\0\0\0\0\0\x01\0\0\0\x10".as_slice(),
        b"wOFF\0\x01\0\0\0\0\0\x20",
        &real_ttf[..64],
    ] {
        let bad_bytes = archive(&[
            ("plugin.json", valid_theme_manifest),
            ("assets/mono.ttf", bad_font),
        ]);
        let err = Package::from_zip_detailed(&bad_bytes, Provenance::User)
            .err()
            .expect("invalid font must fail");
        assert!(
            err.diagnostics
                .iter()
                .any(|d| d.code == "invalid_font_asset")
        );
    }

    // Older API version (0.1.4) declaring theme.fonts or direction is rejected.
    let old_api_manifest = br##"{
        "id": "test.old_api_font",
        "name": "Old API Font",
        "version": "1.0.0",
        "api_version": "0.1.4",
        "protocol": 2,
        "abi": 2,
        "entry": null,
        "permissions": ["ui_theme"],
        "theme": {
            "name": "Too Old",
            "direction": "rtl",
            "fonts": { "mono": "assets/mono.ttf" }
        }
    }"##;
    let old_bytes = archive(&[
        ("plugin.json", old_api_manifest),
        ("assets/mono.ttf", &real_ttf),
    ]);
    assert!(Package::from_zip(&old_bytes, Provenance::User).is_err());

    // Workbench package with RTL Flow + bundled workbench.fonts on API 0.1.5 validates and stores font_assets.
    let wb_manifest = br##"{
        "id": "test.rtl_wb",
        "name": "RTL Workbench",
        "version": "1.0.0",
        "api_version": "0.1.5",
        "protocol": 2,
        "abi": 2,
        "entry": null,
        "workbench": {
            "view": "assets/view.json",
            "direction": "rtl",
            "fonts": { "ui": "assets/ui.ttf" }
        }
    }"##;
    let rtl_view = r##"{
        "kind": "flow",
        "direction": "row",
        "layout_direction": "rtl",
        "align": "start",
        "padding_start": 16.0,
        "padding_end": 8.0,
        "children": [
            { "kind": "text", "value": "مرحبا بالعالم" }
        ]
    }"##
    .as_bytes();
    let wb_bytes = archive(&[
        ("plugin.json", wb_manifest),
        ("assets/view.json", rtl_view),
        ("assets/ui.ttf", &real_ttf),
    ]);
    let pkg = Package::from_zip(&wb_bytes, Provenance::User).expect("valid RTL workbench");
    let assets = pkg.assets();
    let bundle = pkg.workbench.expect("bundle present");
    assert!(bundle.font_assets.contains_key("ui"));
    assert!(
        std::sync::Arc::ptr_eq(
            assets.get("assets/ui.ttf").expect("font in package assets"),
            bundle.font_assets.get("ui").expect("font in bundle"),
        ),
        "Package.assets and ValidatedWorkbenchBundle.font_assets must share zero-copy Arc<[u8]> buffer"
    );
    assert!(bundle.derived_scope.uses_workbench_ext);
}
