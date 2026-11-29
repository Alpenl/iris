use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use ring::digest::{SHA256, digest};
use zip::write::SimpleFileOptions;

use super::apply::{
    InstallTargetKind, cleanup_stale_updates, extract_zip_pure_rust, find_enclosing_mac_app_bundle,
    inspect_exe_install_target,
};
use super::manifest::{
    LatestManifestAsset, LatestManifestDoc, PlatformTarget, parse_sha256sums,
    parse_trusted_update_url, select_asset_for_target,
};
use super::{
    SemVer, TargetAssetKind, UpdaterConfig, UpdaterEvent, UpdaterHandle, UpdaterState, parse_semver,
};
use crate::test_util::TestDir;

fn hex_sha256(bytes: &[u8]) -> String {
    digest(&SHA256, bytes)
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

const MOCK_INFO_PLIST: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleExecutable</key>
    <string>iris</string>
    <key>CFBundleIdentifier</key>
    <string>io.github.alpenl.iris</string>
    <key>CFBundleName</key>
    <string>Iris</string>
    <key>CFBundlePackageType</key>
    <string>APPL</string>
    <key>CFBundleShortVersionString</key>
    <string>0.0.5</string>
    <key>CFBundleVersion</key>
    <string>0.0.5</string>
</dict>
</plist>
"#;

#[cfg(target_os = "macos")]
fn build_mock_mac_zip(dir: &TestDir) -> Vec<u8> {
    use std::process::Command;

    let src_root = dir.join("mock-mac-bundle");
    let app_dir = src_root.join("Iris.app");
    let macos_dir = app_dir.join("Contents/MacOS");
    std::fs::create_dir_all(&macos_dir).unwrap();
    std::fs::write(app_dir.join("Contents/Info.plist"), MOCK_INFO_PLIST).unwrap();

    let c_src = src_root.join("stub.c");
    std::fs::write(&c_src, "int main(void) { return 0; }\n").unwrap();
    let bin_path = macos_dir.join("iris");

    let cc_ok = Command::new("/usr/bin/cc")
        .arg(&c_src)
        .arg("-o")
        .arg(&bin_path)
        .status()
        .unwrap();
    assert!(cc_ok.success(), "failed to compile mock Mach-O binary");

    let sign_ok = Command::new("/usr/bin/codesign")
        .args(["--force", "--sign", "-"])
        .arg(&app_dir)
        .status()
        .unwrap();
    assert!(sign_ok.success(), "failed to ad-hoc codesign mock Iris.app");

    let zip_out = src_root.join("Iris-mock.zip");
    let ditto_ok = Command::new("/usr/bin/ditto")
        .args(["-c", "-k", "--sequesterRsrc", "--keepParent"])
        .arg(&app_dir)
        .arg(&zip_out)
        .status()
        .unwrap();
    assert!(ditto_ok.success(), "failed to zip mock Iris.app with ditto");

    std::fs::read(&zip_out).unwrap()
}

#[cfg(not(target_os = "macos"))]
fn build_mock_mac_zip(_dir: &TestDir) -> Vec<u8> {
    let mut buf = std::io::Cursor::new(Vec::new());
    {
        let mut writer = zip::ZipWriter::new(&mut buf);
        let opts = SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated)
            .unix_permissions(0o755);
        writer
            .start_file("Iris.app/Contents/MacOS/iris", opts)
            .unwrap();
        // Valid 64-bit Mach-O little-endian magic (`MH_MAGIC_64`) + payload.
        writer
            .write_all(&[0xCF, 0xFA, 0xED, 0xFE, 0x0C, 0x00, 0x00, 0x01])
            .unwrap();
        writer
            .start_file(
                "Iris.app/Contents/Info.plist",
                SimpleFileOptions::default().unix_permissions(0o644),
            )
            .unwrap();
        writer.write_all(MOCK_INFO_PLIST.as_bytes()).unwrap();
        writer.finish().unwrap();
    }
    buf.into_inner()
}

#[test]
fn semver_parses_stable_tags_and_rejects_prerelease_or_malformed_strings() {
    assert_eq!(
        parse_semver("v0.0.4"),
        Some(SemVer {
            major: 0,
            minor: 0,
            patch: 4
        })
    );
    assert_eq!(
        parse_semver("1.2.10"),
        Some(SemVer {
            major: 1,
            minor: 2,
            patch: 10
        })
    );
    assert!(parse_semver("0.0.5").unwrap() > parse_semver("0.0.4").unwrap());
    assert!(parse_semver("0.1.0").unwrap() > parse_semver("0.0.99").unwrap());

    for invalid in ["", "v0.0.5-rc1", "0.0.5+build1", "01.0.0", "0.0", "0.0.4.1"] {
        assert_eq!(parse_semver(invalid), None, "expected None for {invalid}");
    }
}

#[test]
fn trusted_url_policy_and_target_asset_selection_prefer_signed_packages() {
    assert!(
        parse_trusted_update_url(
            "https://github.com/Alpenl/iris/releases/latest/download/latest.json",
            false
        )
        .is_ok()
    );
    assert!(parse_trusted_update_url("http://github.com/Alpenl/iris", false).is_err());
    assert!(parse_trusted_update_url("https://evil.example.com/latest.json", false).is_err());
    assert!(parse_trusted_update_url("http://127.0.0.1:18080/latest.json", false).is_err());
    assert!(parse_trusted_update_url("http://127.0.0.1:18080/latest.json", true).is_ok());

    let sha_a = "a".repeat(64);
    let sha_b = "b".repeat(64);
    let sha_c = "c".repeat(64);
    let assets = vec![
        LatestManifestAsset {
            name: "Iris-0.0.5-macos-arm64-local.zip".into(),
            url: "https://github.com/Alpenl/iris/releases/download/v0.0.5/Iris-0.0.5-macos-arm64-local.zip".into(),
            sha256: sha_a.clone(),
            size: Some(100),
        },
        LatestManifestAsset {
            name: "Iris-0.0.5-macos-arm64-release.zip".into(),
            url: "https://github.com/Alpenl/iris/releases/download/v0.0.5/Iris-0.0.5-macos-arm64-release.zip".into(),
            sha256: sha_b.clone(),
            size: Some(120),
        },
        LatestManifestAsset {
            name: "Iris-0.0.5-windows-x86_64-local-setup.exe".into(),
            url: "https://github.com/Alpenl/iris/releases/download/v0.0.5/Iris-0.0.5-windows-x86_64-local-setup.exe".into(),
            sha256: sha_c.clone(),
            size: Some(200),
        },
        LatestManifestAsset {
            name: "Iris-0.0.5-windows-x86_64-local.zip".into(),
            url: "https://github.com/Alpenl/iris/releases/download/v0.0.5/Iris-0.0.5-windows-x86_64-local.zip".into(),
            sha256: sha_a.clone(),
            size: Some(180),
        },
    ];

    let mac_sel = select_asset_for_target(
        "0.0.5",
        PlatformTarget::MacosArm64,
        &InstallTargetKind::MacAppBundle {
            app_bundle: PathBuf::from("/Applications/Iris.app"),
        },
        &assets,
    )
    .unwrap();
    assert!(mac_sel.signed);
    assert_eq!(mac_sel.kind, TargetAssetKind::MacAppZip);
    assert_eq!(mac_sel.sha256, sha_b);

    let win_inno = select_asset_for_target(
        "0.0.5",
        PlatformTarget::WindowsX86_64,
        &InstallTargetKind::WindowsInnoInstaller {
            app_dir: PathBuf::from(r"C:\Users\u\AppData\Local\Programs\Iris"),
            exe_path: PathBuf::from(r"C:\Users\u\AppData\Local\Programs\Iris\iris.exe"),
        },
        &assets,
    )
    .unwrap();
    assert_eq!(win_inno.kind, TargetAssetKind::WindowsSetupExe);
    assert_eq!(win_inno.sha256, sha_c);

    let win_portable = select_asset_for_target(
        "0.0.5",
        PlatformTarget::WindowsX86_64,
        &InstallTargetKind::WindowsPortableDir {
            app_dir: PathBuf::from(r"D:\Tools\Iris"),
            exe_path: PathBuf::from(r"D:\Tools\Iris\iris.exe"),
        },
        &assets,
    )
    .unwrap();
    assert_eq!(win_portable.kind, TargetAssetKind::WindowsPortableZip);
    assert_eq!(win_portable.sha256, sha_a);

    let sums = parse_sha256sums(&format!(
        "{sha_a}  Iris-0.0.5-macos-arm64-local.zip\n{sha_c} *Iris-0.0.5-windows-x86_64-local-setup.exe\n"
    ));
    assert_eq!(sums.len(), 2);
}

#[test]
fn zip_extractor_blocks_path_traversal_and_cleanup_removes_old_staging() {
    let dir = TestDir::new("updater-zip-guard");
    let bad_zip_path = dir.join("bad.zip");
    {
        let f = std::fs::File::create(&bad_zip_path).unwrap();
        let mut writer = zip::ZipWriter::new(f);
        writer
            .start_file("../escape.txt", SimpleFileOptions::default())
            .unwrap();
        writer.write_all(b"nope").unwrap();
        writer.finish().unwrap();
    }
    let out_dir = dir.join("out");
    std::fs::create_dir_all(&out_dir).unwrap();
    assert!(extract_zip_pure_rust(&bad_zip_path, &out_dir).is_err());
    assert!(!dir.join("escape.txt").exists());

    let updates_root = dir.join("updates");
    std::fs::create_dir_all(updates_root.join("v0.0.3")).unwrap();
    std::fs::create_dir_all(updates_root.join("v0.0.4")).unwrap();
    std::fs::create_dir_all(updates_root.join("v0.0.5")).unwrap();
    std::fs::write(updates_root.join("orphan.zip.part"), b"partial").unwrap();
    cleanup_stale_updates(&updates_root, "0.0.4");
    assert!(!updates_root.join("v0.0.3").exists());
    assert!(!updates_root.join("v0.0.4").exists());
    assert!(updates_root.join("v0.0.5").exists());
    assert!(!updates_root.join("orphan.zip.part").exists());

    assert_eq!(
        find_enclosing_mac_app_bundle(std::path::Path::new(
            "/Applications/Iris.app/Contents/MacOS/iris"
        )),
        Some(PathBuf::from("/Applications/Iris.app"))
    );
    if cfg!(target_os = "macos") {
        let dmg = inspect_exe_install_target(std::path::Path::new(
            "/Volumes/Iris/Iris.app/Contents/MacOS/iris",
        ));
        assert!(!dmg.replacement_capability().0);
    }
}

#[test]
fn loopback_end_to_end_auto_download_verifies_sha256_and_falls_back_to_github_api() {
    let dir = TestDir::new("updater-loopback-e2e");
    let zip_bytes = build_mock_mac_zip(&dir);
    let valid_sha = hex_sha256(&zip_bytes);

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let base = format!("http://{addr}");

    let manifest_doc = LatestManifestDoc {
        schema: 1,
        version: "0.0.5".into(),
        tag: "v0.0.5".into(),
        html_url: format!("{base}/releases/v0.0.5"),
        published_at: Some("2026-11-29T08:00:00Z".into()),
        notes: "Zero-config auto-update".into(),
        assets: vec![LatestManifestAsset {
            name: "Iris-0.0.5-macos-arm64-local.zip".into(),
            url: format!("{base}/download/Iris-0.0.5-macos-arm64-local.zip"),
            sha256: valid_sha.clone(),
            size: Some(zip_bytes.len() as u64),
        }],
    };
    let manifest_json = serde_json::to_vec(&manifest_doc).unwrap();

    let api_json = serde_json::to_vec(&serde_json::json!({
        "tag_name": "v0.0.5",
        "html_url": format!("{base}/releases/v0.0.5"),
        "draft": false,
        "prerelease": false,
        "assets": [{
            "name": "Iris-0.0.5-macos-arm64-local.zip",
            "browser_download_url": format!("{base}/download/bad-Iris-0.0.5-macos-arm64-local.zip"),
            "size": zip_bytes.len(),
            "digest": format!("sha256:{}", "f".repeat(64))
        }]
    }))
    .unwrap();

    let server = std::thread::spawn(move || {
        for _ in 0..5 {
            let Ok((mut stream, _)) = listener.accept() else {
                break;
            };
            let mut req_buf = [0u8; 2048];
            let n = stream.read(&mut req_buf).unwrap_or(0);
            let req = String::from_utf8_lossy(&req_buf[..n]);
            let first_line = req.lines().next().unwrap_or("");
            let (status, content_type, body): (&str, &str, &[u8]) =
                if first_line.starts_with("GET /latest.json ") {
                    ("200 OK", "application/json", &manifest_json)
                } else if first_line.starts_with("GET /missing-latest.json ") {
                    ("404 Not Found", "text/plain", b"not found")
                } else if first_line.starts_with("GET /api/latest ") {
                    ("200 OK", "application/json", &api_json)
                } else if first_line.starts_with("GET /download/") {
                    ("200 OK", "application/zip", &zip_bytes)
                } else {
                    ("404 Not Found", "text/plain", b"unknown")
                };
            let head = format!(
                "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(body);
            let _ = stream.flush();
        }
    });

    // 1. Happy path: `latest.json` -> streaming download -> SHA-256 verified -> extracted `Iris.app` -> `ReadyToRestart`.
    let target_app = dir.join("Applications/Iris.app");
    std::fs::create_dir_all(target_app.join("Contents/MacOS")).unwrap();
    std::fs::write(target_app.join("Contents/MacOS/iris"), b"old-bin").unwrap();

    let (handle, mut rx) = UpdaterHandle::new(UpdaterConfig {
        current_version: "0.0.4".into(),
        latest_json_url: format!("{base}/latest.json"),
        github_api_latest_url: format!("{base}/api/latest"),
        updates_root: Some(dir.join("updates-ok")),
        install_target: InstallTargetKind::MacAppBundle {
            app_bundle: target_app.clone(),
        },
        platform_target: Some(PlatformTarget::MacosArm64),
        allow_loopback_http: true,
    });
    assert!(handle.start_check(false, true));

    let deadline = Instant::now() + Duration::from_secs(10);
    let mut final_ready = None;
    while Instant::now() < deadline {
        if let Ok(UpdaterEvent::StateChanged(state)) = rx.try_recv() {
            match state {
                UpdaterState::ReadyToRestart { staged, info, .. } => {
                    final_ready = Some((info, staged));
                    break;
                }
                UpdaterState::Error { message, .. } => panic!("unexpected error: {message}"),
                _ => {}
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let (info, staged) = final_ready.expect("expected ReadyToRestart");
    assert_eq!(info.version, "0.0.5");
    assert!(staged.payload_path.join("Contents/MacOS/iris").is_file());

    // Verify the POSIX atomic bundle swap helper replaces `target_app` cleanly on Unix!
    #[cfg(unix)]
    {
        super::apply::spawn_macos_swap_helper(
            999_999_999,
            &target_app,
            &staged.payload_path,
            &staged.staging_dir,
            false,
        )
        .unwrap();
        let swap_deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < swap_deadline {
            if let Ok(bytes) = std::fs::read(target_app.join("Contents/MacOS/iris"))
                && bytes.starts_with(&[0xCF, 0xFA, 0xED, 0xFE])
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        let replaced = std::fs::read(target_app.join("Contents/MacOS/iris")).unwrap();
        assert_eq!(&replaced[..4], &[0xCF, 0xFA, 0xED, 0xFE]);
    }

    // 2. Fallback + Tampered SHA-256 rejection: `missing-latest.json` (404) -> `/api/latest` -> tampered digest rejected!
    let (bad_handle, mut bad_rx) = UpdaterHandle::new(UpdaterConfig {
        current_version: "0.0.4".into(),
        latest_json_url: format!("{base}/missing-latest.json"),
        github_api_latest_url: format!("{base}/api/latest"),
        updates_root: Some(dir.join("updates-bad")),
        install_target: InstallTargetKind::MacAppBundle {
            app_bundle: target_app,
        },
        platform_target: Some(PlatformTarget::MacosArm64),
        allow_loopback_http: true,
    });
    assert!(bad_handle.start_check(true, true));
    let mut got_sha_err = false;
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if let Ok(UpdaterEvent::StateChanged(UpdaterState::Error {
            message,
            retry_info,
            ..
        })) = bad_rx.try_recv()
        {
            assert!(message.contains("SHA-256"), "unexpected error: {message}");
            assert!(retry_info.is_some());
            got_sha_err = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(got_sha_err, "tampered archive must fail SHA-256 check");
    let _ = server.join();
}
