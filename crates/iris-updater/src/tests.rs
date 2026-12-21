use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use futures::channel::mpsc::UnboundedReceiver;
use ring::digest::{SHA256, digest};
use ring::rand::SystemRandom;
use ring::signature::{Ed25519KeyPair, KeyPair};
use zip::write::SimpleFileOptions;

use super::apply::{
    InstallTargetKind, cleanup_stale_updates, download_and_stage_update, extract_zip_pure_rust,
    find_enclosing_mac_app_bundle, inspect_exe_install_target, preflight_zip_entries,
};
use super::manifest::{
    LatestManifestAsset, LatestManifestDoc, PlatformTarget, parse_trusted_update_url,
    select_asset_for_target,
};
use super::{
    MANIFEST_SIGNATURE_CONTEXT, SemVer, TargetAssetKind, UpdaterConfig, UpdaterEvent,
    UpdaterHandle, UpdaterState, parse_public_keys, parse_semver, verify_manifest_signature,
};
static NEXT_TEST_DIR: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

struct TestDir(PathBuf);

impl TestDir {
    fn new(label: &str) -> Self {
        let id = NEXT_TEST_DIR.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("iris-{label}-{}-{id}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create test temp dir");
        Self(dir)
    }
}

impl std::ops::Deref for TestDir {
    type Target = std::path::Path;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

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
fn sign_mock_mac_bundle(app_dir: &std::path::Path) {
    use std::process::Command;

    let src_root = app_dir.parent().unwrap();
    std::fs::create_dir_all(app_dir.join("Contents/Resources")).unwrap();
    std::fs::write(app_dir.join("Contents/Resources/version"), "new").unwrap();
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
        .arg(app_dir)
        .status()
        .unwrap();
    assert!(sign_ok.success(), "failed to ad-hoc codesign mock Iris.app");
}

#[cfg(target_os = "macos")]
fn build_mock_mac_zip(dir: &TestDir) -> Vec<u8> {
    use std::process::Command;

    let src_root = dir.join("mock-mac-bundle");
    let app_dir = src_root.join("Iris.app");
    sign_mock_mac_bundle(&app_dir);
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
fn trusted_url_policy_and_canonical_target_asset_selection() {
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
    assert!(
        parse_trusted_update_url(
            "https://user:pass@github.com/Alpenl/iris/releases/latest/download/latest.json",
            false
        )
        .is_err()
    );
    assert!(parse_trusted_update_url("http://user@127.0.0.1:18080/latest.json", true).is_err());

    let sha_clean_arm = "1".repeat(64);
    let sha_clean_x64 = "2".repeat(64);
    let sha_clean_setup = "3".repeat(64);
    let sha_clean_portable = "6".repeat(64);

    let assets = vec![
        LatestManifestAsset {
            name: "Iris-0.0.7-macos-arm64.dmg".into(),
            url: "https://github.com/Alpenl/iris/releases/download/v0.0.7/Iris-0.0.7-macos-arm64.dmg".into(),
            sha256: "9".repeat(64),
            size: Some(350),
        },
        LatestManifestAsset {
            name: "Iris-0.0.7-macos-arm64.zip".into(),
            url: "https://github.com/Alpenl/iris/releases/download/v0.0.7/Iris-0.0.7-macos-arm64.zip".into(),
            sha256: sha_clean_arm.clone(),
            size: Some(300),
        },
        LatestManifestAsset {
            name: "Iris-0.0.7-macos-x86_64.dmg".into(),
            url: "https://github.com/Alpenl/iris/releases/download/v0.0.7/Iris-0.0.7-macos-x86_64.dmg".into(),
            sha256: "8".repeat(64),
            size: Some(390),
        },
        LatestManifestAsset {
            name: "Iris-0.0.7-macos-x86_64.zip".into(),
            url: "https://github.com/Alpenl/iris/releases/download/v0.0.7/Iris-0.0.7-macos-x86_64.zip".into(),
            sha256: sha_clean_x64.clone(),
            size: Some(335),
        },
        LatestManifestAsset {
            name: "Iris-0.0.7-windows-x86_64-setup.exe".into(),
            url: "https://github.com/Alpenl/iris/releases/download/v0.0.7/Iris-0.0.7-windows-x86_64-setup.exe".into(),
            sha256: sha_clean_setup.clone(),
            size: Some(250),
        },
    ];

    // Canonical macOS ARM64 & Intel zip names match and ignore `.dmg`.
    let mac_arm = select_asset_for_target(
        "0.0.7",
        PlatformTarget::MacosArm64,
        &InstallTargetKind::MacAppBundle {
            app_bundle: PathBuf::from("/Applications/Iris.app"),
        },
        &assets,
    )
    .unwrap();
    assert_eq!(mac_arm.name, "Iris-0.0.7-macos-arm64.zip");
    assert_eq!(mac_arm.kind, TargetAssetKind::MacAppZip);
    assert_eq!(mac_arm.sha256, sha_clean_arm);

    let mac_x64 = select_asset_for_target(
        "0.0.7",
        PlatformTarget::MacosX86_64,
        &InstallTargetKind::MacAppBundle {
            app_bundle: PathBuf::from("/Applications/Iris.app"),
        },
        &assets,
    )
    .unwrap();
    assert_eq!(mac_x64.name, "Iris-0.0.7-macos-x86_64.zip");
    assert_eq!(mac_x64.kind, TargetAssetKind::MacAppZip);
    assert_eq!(mac_x64.sha256, sha_clean_x64);

    let win_inno = select_asset_for_target(
        "0.0.7",
        PlatformTarget::WindowsX86_64,
        &InstallTargetKind::WindowsInnoInstaller {
            app_dir: PathBuf::from(r"C:\Users\u\AppData\Local\Programs\Iris"),
            exe_path: PathBuf::from(r"C:\Users\u\AppData\Local\Programs\Iris\iris.exe"),
        },
        &assets,
    )
    .unwrap();
    assert_eq!(win_inno.name, "Iris-0.0.7-windows-x86_64-setup.exe");
    assert_eq!(win_inno.kind, TargetAssetKind::WindowsSetupExe);
    assert_eq!(win_inno.sha256, sha_clean_setup);

    // Windows portable installs MUST return `None` when no portable `.zip` exists
    // (never falling back to `WindowsSetupExe`, which `spawn_in_place_relaunch` rejects).
    let win_portable_missing = select_asset_for_target(
        "0.0.7",
        PlatformTarget::WindowsX86_64,
        &InstallTargetKind::WindowsPortableDir {
            app_dir: PathBuf::from(r"D:\Tools\Iris"),
            exe_path: PathBuf::from(r"D:\Tools\Iris\iris.exe"),
        },
        &assets,
    );
    assert!(win_portable_missing.is_none());

    // When a canonical Windows portable `.zip` IS listed, portable installs select it.
    let mut with_portable = assets;
    with_portable.push(LatestManifestAsset {
        name: "Iris-0.0.7-windows-x86_64.zip".into(),
        url:
            "https://github.com/Alpenl/iris/releases/download/v0.0.7/Iris-0.0.7-windows-x86_64.zip"
                .into(),
        sha256: sha_clean_portable.clone(),
        size: Some(370),
    });
    let win_portable_clean = select_asset_for_target(
        "0.0.7",
        PlatformTarget::WindowsX86_64,
        &InstallTargetKind::WindowsPortableDir {
            app_dir: PathBuf::from(r"D:\Tools\Iris"),
            exe_path: PathBuf::from(r"D:\Tools\Iris\iris.exe"),
        },
        &with_portable,
    )
    .unwrap();
    assert_eq!(win_portable_clean.name, "Iris-0.0.7-windows-x86_64.zip");
    assert_eq!(win_portable_clean.kind, TargetAssetKind::WindowsPortableZip);
    assert_eq!(win_portable_clean.sha256, sha_clean_portable);

    // Non-canonical suffixed filenames are not matched.
    let non_canonical = vec![LatestManifestAsset {
        name: "Iris-0.0.7-macos-arm64-release.zip".into(),
        url: "https://github.com/Alpenl/iris/releases/download/v0.0.7/Iris-0.0.7-macos-arm64-release.zip".into(),
        sha256: "4".repeat(64),
        size: Some(305),
    }];
    assert!(
        select_asset_for_target(
            "0.0.7",
            PlatformTarget::MacosArm64,
            &InstallTargetKind::MacAppBundle {
                app_bundle: PathBuf::from("/Applications/Iris.app"),
            },
            &non_canonical,
        )
        .is_none()
    );
}

#[test]
fn zip_extractor_blocks_path_traversal_and_detects_install_target() {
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
        assert!(!dmg.replacement_capability().can_replace_in_place());
    }
}

#[test]
fn cleanup_stale_updates_removes_only_current_and_older_version_dirs() {
    let dir = TestDir::new("updater-cleanup");
    let updates_root = dir.join("updates");
    std::fs::create_dir_all(updates_root.join("v0.0.3")).unwrap();
    std::fs::write(updates_root.join("v0.0.3/Iris.zip.part"), b"partial").unwrap();
    std::fs::create_dir_all(updates_root.join("v0.0.4")).unwrap();
    std::fs::create_dir_all(updates_root.join("v0.0.5")).unwrap();
    std::fs::write(updates_root.join("v0.0.5/Iris.zip.part"), b"in-flight").unwrap();
    std::fs::write(updates_root.join("unrelated.part"), b"keep").unwrap();

    cleanup_stale_updates(&updates_root, "0.0.4");

    assert!(!updates_root.join("v0.0.3").exists());
    assert!(!updates_root.join("v0.0.4").exists());
    assert!(updates_root.join("v0.0.5/Iris.zip.part").exists());
    assert!(updates_root.join("unrelated.part").exists());
}

fn test_signing_key() -> Ed25519KeyPair {
    let pkcs8 = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).unwrap();
    Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap()
}

pub(super) fn public_key(key: &Ed25519KeyPair) -> [u8; 32] {
    key.public_key().as_ref().try_into().unwrap()
}

pub(super) fn sign_manifest(key: &Ed25519KeyPair, manifest: &[u8]) -> Vec<u8> {
    let mut message = MANIFEST_SIGNATURE_CONTEXT.to_vec();
    message.extend_from_slice(manifest);
    STANDARD.encode(key.sign(&message).as_ref()).into_bytes()
}

fn wait_for_terminal_state(rx: &mut UnboundedReceiver<UpdaterEvent>) -> UpdaterState {
    let deadline = Instant::now() + Duration::from_secs(45);
    let mut last_state = None;
    while Instant::now() < deadline {
        while let Ok(UpdaterEvent::StateChanged { state, .. }) = rx.try_recv() {
            if !matches!(
                state,
                UpdaterState::Checking { .. } | UpdaterState::Downloading { .. }
            ) {
                return state;
            }
            last_state = Some(state);
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("updater did not reach a terminal state (last_state={last_state:?})");
}

#[test]
fn manifest_signature_requires_trusted_key_and_context() {
    let key = test_signing_key();
    let other = test_signing_key();
    let manifest = br#"{"schema":1}"#;
    let sig = sign_manifest(&key, manifest);
    let keys = [public_key(&other), public_key(&key)];
    verify_manifest_signature(&keys, manifest, &sig).unwrap();
    assert!(verify_manifest_signature(&[public_key(&other)], manifest, &sig).is_err());
    assert!(verify_manifest_signature(&[], manifest, &sig).is_err());
    assert!(verify_manifest_signature(&keys, br#"{"schema":2}"#, &sig).is_err());
    let bare = STANDARD.encode(key.sign(manifest).as_ref());
    assert!(verify_manifest_signature(&keys, manifest, bare.as_bytes()).is_err());
    assert!(verify_manifest_signature(&keys, manifest, b"not base64").is_err());
}

#[test]
fn public_key_file_parsing_skips_comments_and_rejects_bad_lengths() {
    let key = public_key(&test_signing_key());
    let text = format!("# comment\n\n  {}  \n", STANDARD.encode(key));
    assert_eq!(parse_public_keys(&text).unwrap(), vec![key]);
    assert!(parse_public_keys(&STANDARD.encode([0u8; 31])).is_err());
    assert!(parse_public_keys("!!!").is_err());
    // The committed key file must parse and hold at least one active release public key.
    let committed = parse_public_keys(include_str!("../update-signing.pub")).unwrap();
    assert!(!committed.is_empty());
    assert_eq!(super::embedded_manifest_keys(), committed);
}

static APP_UPDATER_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn wait_for_app_updater_idle() {
    let deadline = Instant::now() + Duration::from_secs(15);
    while iris_base::rt::live_threads(iris_base::rt::ThreadRole::AppUpdater) > 0 {
        assert!(Instant::now() < deadline, "AppUpdater thread did not exit");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn loopback_end_to_end_requires_signed_manifest_for_auto_install() {
    let _serial = APP_UPDATER_TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    wait_for_app_updater_idle();
    let dir = TestDir::new("updater-loopback-e2e");
    let zip_bytes = build_mock_mac_zip(&dir);
    let valid_sha = hex_sha256(&zip_bytes);
    let key = test_signing_key();
    let wrong_key = test_signing_key();

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let base = format!("http://{addr}");

    let manifest_with_sha = |sha256: &str| {
        serde_json::to_vec(&LatestManifestDoc {
            schema: 1,
            version: "0.0.5".into(),
            tag: "v0.0.5".into(),
            html_url: format!("{base}/releases/v0.0.5"),
            published_at: Some("2026-11-29T08:00:00Z".into()),
            notes: "Signed auto-update".into(),
            assets: vec![LatestManifestAsset {
                name: "Iris-0.0.5-macos-arm64.zip".into(),
                url: format!("{base}/download/Iris-0.0.5-macos-arm64.zip"),
                sha256: sha256.into(),
                size: Some(zip_bytes.len() as u64),
            }],
            deltas: Vec::new(),
        })
        .unwrap()
    };
    let good_json = manifest_with_sha(&valid_sha);
    let tampered_json = manifest_with_sha(&"f".repeat(64));
    let mut routes: Vec<(String, Vec<u8>)> = vec![
        ("/latest.json.sig".into(), sign_manifest(&key, &good_json)),
        ("/latest.json".into(), good_json.clone()),
        (
            "/query.json.sig?channel=stable".into(),
            sign_manifest(&key, &good_json),
        ),
        ("/query.json?channel=stable".into(), good_json.clone()),
        (
            "/wrong-key.json.sig".into(),
            sign_manifest(&wrong_key, &good_json),
        ),
        ("/wrong-key.json".into(), good_json),
        (
            "/tampered.json.sig".into(),
            sign_manifest(&key, &tampered_json),
        ),
        ("/tampered.json".into(), tampered_json),
        ("/download/".into(), zip_bytes),
    ];
    routes.push((
        "/api/latest".into(),
        serde_json::to_vec(&serde_json::json!({
            "tag_name": "v0.0.5",
            "html_url": format!("{base}/releases/v0.0.5"),
            "draft": false,
            "prerelease": false
        }))
        .unwrap(),
    ));
    routes.push((
        "/api/signed-latest".into(),
        serde_json::to_vec(&serde_json::json!({
            "tag_name": "v0.0.5",
            "html_url": format!("{base}/releases/v0.0.5"),
            "draft": false,
            "prerelease": false,
            "assets": [
                {
                    "name": "latest.json",
                    "browser_download_url": format!("{base}/latest.json")
                },
                {
                    "name": "latest.json.sig",
                    "browser_download_url": format!("{base}/latest.json.sig")
                }
            ]
        }))
        .unwrap(),
    ));

    std::thread::spawn(move || {
        while let Ok((mut stream, _)) = listener.accept() {
            let mut req_buf = [0u8; 2048];
            let n = stream.read(&mut req_buf).unwrap_or(0);
            let req = String::from_utf8_lossy(&req_buf[..n]);
            let path = req.split_whitespace().nth(1).unwrap_or("");
            let hit = routes.iter().find(|(route, _)| {
                if route.ends_with('/') {
                    path.starts_with(route.as_str())
                } else {
                    path == route
                }
            });
            let (status, body): (&str, &[u8]) = match hit {
                Some((_, body)) => ("200 OK", body),
                None => ("404 Not Found", b"not found"),
            };
            let head = format!(
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(body);
            let _ = stream.flush();
        }
    });

    let target_app = dir.join("Applications/Iris.app");
    std::fs::create_dir_all(target_app.join("Contents/MacOS")).unwrap();
    std::fs::write(target_app.join("Contents/MacOS/iris"), b"old-bin").unwrap();
    let config = |manifest: &str, updates: &str| UpdaterConfig {
        current_version: "0.0.4".into(),
        latest_json_url: format!("{base}/{manifest}"),
        github_api_latest_url: format!("{base}/api/latest"),
        updates_root: Some(dir.join(updates)),
        install_target: InstallTargetKind::MacAppBundle {
            app_bundle: target_app.clone(),
        },
        platform_target: Some(PlatformTarget::MacosArm64),
        allow_loopback_http: true,
        manifest_keys: vec![public_key(&key)],
    };
    let run = |config: UpdaterConfig| {
        wait_for_app_updater_idle();
        let (handle, mut rx) = UpdaterHandle::new(config);
        assert!(handle.start_check(true, true).is_some());
        let state = wait_for_terminal_state(&mut rx);
        wait_for_app_updater_idle();
        state
    };

    // 1. Signed `latest.json` -> streaming download -> SHA-256 verified -> extracted `Iris.app`.
    let UpdaterState::ReadyToRestart { info, staged, .. } = run(config("latest.json", "ok")) else {
        panic!("signed manifest must stage the update");
    };
    assert_eq!(info.version, "0.0.5");
    assert!(staged.payload_path.join("Contents/MacOS/iris").is_file());

    // A cache/query suffix belongs to the URL, not the path. Signature lookup must
    // append `.sig` before the query string so signed updates remain installable.
    let UpdaterState::ReadyToRestart { info, .. } = run(UpdaterConfig {
        latest_json_url: format!("{base}/query.json?channel=stable#ignored"),
        ..config("latest.json", "query")
    }) else {
        panic!("signed manifest with query parameters must stage the update");
    };
    assert_eq!(info.version, "0.0.5");

    // 2. A signature from an untrusted key, a missing manifest (GitHub API fallback) and a
    //    build without keys all announce the release but never download it.
    let mut no_keys = config("latest.json", "no-keys");
    no_keys.manifest_keys.clear();
    let mut wrong_api_key = config("missing.json", "api-wrong-key");
    wrong_api_key.github_api_latest_url = format!("{base}/api/signed-latest");
    wrong_api_key.manifest_keys = vec![public_key(&wrong_key)];
    for cfg in [
        config("wrong-key.json", "wrong"),
        config("missing.json", "api"),
        no_keys,
        wrong_api_key,
    ] {
        let UpdaterState::Available { info, replacement } = run(cfg) else {
            panic!("untrusted release must be notify-only");
        };
        assert_eq!(info.version, "0.0.5");
        assert!(info.asset.is_none() && info.delta.is_none());
        assert!(!replacement.can_replace_in_place() && replacement.fallback_reason().is_some());
    }

    // 2b. When primary `latest.json` URL fails (404/CDN hiccup) but GitHub API fallback
    //     lists signed `latest.json` + `latest.json.sig` assets, Ed25519 verification
    //     still succeeds and stages the update seamlessly.
    let mut signed_api_fallback = config("missing.json", "api-signed");
    signed_api_fallback.github_api_latest_url = format!("{base}/api/signed-latest");
    let UpdaterState::ReadyToRestart { info: api_info, .. } = run(signed_api_fallback) else {
        panic!("signed GitHub API fallback must verify Ed25519 and stage the update");
    };
    assert_eq!(api_info.version, "0.0.5");

    // 3. A correctly signed manifest whose digest does not match the archive is rejected.
    let UpdaterState::Error {
        message,
        retry_info,
        ..
    } = run(config("tampered.json", "bad"))
    else {
        panic!("tampered archive must fail SHA-256 check");
    };
    assert!(message.contains("SHA-256"), "unexpected error: {message}");
    assert!(retry_info.is_some());

    // Only macOS has the native signing tools used by the replacement helper.
    #[cfg(target_os = "macos")]
    {
        let version = staged.payload_path.join("Contents/Resources/version");
        staged.verify_for_handoff().unwrap();
        std::fs::write(&version, "corrupt").unwrap();
        assert_eq!(
            staged.verify_for_handoff().unwrap_err().0,
            super::UpdaterErrorKind::CodeSignatureInvalid
        );
        let UpdaterState::ReadyToRestart {
            staged: recovered, ..
        } = run(config("latest.json", "ok"))
        else {
            panic!("corrupt cached app should be downloaded again");
        };
        assert_eq!(recovered.payload_path, staged.payload_path);
        assert_eq!(std::fs::read_to_string(&version).unwrap(), "new");
        let output = super::apply::macos_swap_command(
            999_999_999,
            &target_app,
            &staged.payload_path,
            &staged.staging_dir,
            false,
            3,
        )
        .output()
        .unwrap();
        assert_eq!(
            output.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let replaced = std::fs::read(target_app.join("Contents/MacOS/iris")).unwrap();
        assert_eq!(&replaced[..4], &[0xCF, 0xFA, 0xED, 0xFE]);
    }
}

#[cfg(any(unix, windows))]
struct ChildGuard(std::process::Child);

#[cfg(any(unix, windows))]
impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[cfg(unix)]
#[test]
fn macos_swap_aborts_without_touching_files_when_old_process_lives() {
    let dir = TestDir::new("swap-live");
    let target = dir.join("Iris.app");
    let stage = dir.join("updates/v1");
    let payload = stage.join("extracted/Iris.app");
    std::fs::create_dir_all(&target).unwrap();
    std::fs::create_dir_all(&payload).unwrap();
    std::fs::write(target.join("sentinel"), "old").unwrap();
    std::fs::write(payload.join("sentinel"), "new").unwrap();
    std::fs::write(stage.join("ready.json"), "ready").unwrap();
    let child = ChildGuard(
        std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap(),
    );
    let output =
        super::apply::macos_swap_command(child.0.id(), &target, &payload, &stage, false, 3)
            .output()
            .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(2), "{stderr}");
    assert!(stderr.contains(&child.0.id().to_string()), "{stderr}");
    assert!(stderr.contains("0.3 seconds"), "{stderr}");
    assert!(
        stderr.contains(&stage.to_string_lossy().to_string()),
        "{stderr}"
    );
    assert_eq!(
        std::fs::read_to_string(target.join("sentinel")).unwrap(),
        "old"
    );
    assert_eq!(
        std::fs::read_to_string(payload.join("sentinel")).unwrap(),
        "new"
    );
    assert_eq!(
        std::fs::read_to_string(stage.join("ready.json")).unwrap(),
        "ready"
    );
    for entry in std::fs::read_dir(&*dir).unwrap() {
        let name = entry.unwrap().file_name().to_string_lossy().into_owned();
        assert!(!name.contains(".old.") && !name.contains(".new."), "{name}");
    }
}

#[cfg(unix)]
#[test]
fn macos_swap_helper_writes_stderr_to_truncated_swap_log() {
    let dir = TestDir::new("swap-log");
    let stage = dir.join("v1");
    std::fs::create_dir_all(&stage).unwrap();
    let log_path = dir.join("swap.log");
    std::fs::write(&log_path, "previous log sentinel").unwrap();
    super::apply::spawn_macos_swap_helper(
        999_999_999,
        &dir.join("Iris.app"),
        &stage.join("missing.app"),
        &stage,
        false,
    )
    .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let log = std::fs::read_to_string(&log_path).unwrap();
        if log.contains("missing.app") {
            assert!(!log.contains("previous log sentinel"));
            break;
        }
        assert!(
            Instant::now() < deadline,
            "stderr missing from swap.log: {log}"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
}

// Serialize Windows PowerShell swap-helper tests: running them concurrently launches
// multiple `powershell.exe`, `Add-Type`/`csc.exe`, synchronous `SHChangeNotify` shell
// flushes, and `ie4uinit.exe` processes at once, contending with `UseShellExecute`
// `.cmd` launches and starving 10-second polling deadlines.
#[cfg(windows)]
static WINDOWS_SWAP_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(windows)]
fn lock_windows_swap_tests() -> std::sync::MutexGuard<'static, ()> {
    WINDOWS_SWAP_TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

#[cfg(windows)]
struct WindowsSwapFixture {
    _dir: TestDir,
    app: PathBuf,
    staged: super::StagedUpdate,
    relaunch: PathBuf,
    marker: PathBuf,
    args: PathBuf,
}

#[cfg(windows)]
impl WindowsSwapFixture {
    fn new(inno: bool) -> Self {
        Self::with_app_name(inno, "install with spaces")
    }

    fn with_app_name(inno: bool, app_name: &str) -> Self {
        let dir = TestDir::new("windows-swap");
        let app = dir.join(app_name);
        let stage = dir.join("updates/v1");
        std::fs::create_dir_all(&app).unwrap();
        std::fs::create_dir_all(&stage).unwrap();
        std::fs::write(stage.join("ready.json"), "ready").unwrap();
        let marker = dir.join("restarted");
        let relaunch = dir.join("relaunch.cmd");
        let args = dir.join("installer-args");
        std::fs::write(
            &relaunch,
            format!("@echo off\r\n>\"{}\" echo(ok\r\n", marker.display()),
        )
        .unwrap();
        let payload = if inno {
            stage.join("setup.cmd")
        } else {
            stage.join("extracted/Iris")
        };
        if !inno {
            std::fs::create_dir_all(&payload).unwrap();
        }
        let staged = super::StagedUpdate {
            version: "1.0.0".into(),
            kind: if inno {
                TargetAssetKind::WindowsSetupExe
            } else {
                TargetAssetKind::WindowsPortableZip
            },
            staging_dir: stage,
            payload_path: payload,
            payload_sha256: "0".repeat(64),
            used_delta: false,
            deleted_rel_paths: Vec::new(),
        };
        Self {
            _dir: dir,
            app,
            staged,
            relaunch,
            marker,
            args,
        }
    }

    fn run(&self, mode: &str, pid: u32) -> std::process::Output {
        super::apply::windows_swap_command(mode, &self.app, &self.relaunch, &self.staged, pid, 3)
            .unwrap()
            .output()
            .unwrap()
    }

    fn assert_restarted(&self, expected: bool) {
        if expected {
            let deadline = Instant::now() + Duration::from_secs(25);
            while !self.marker.exists() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(25));
            }
        } else {
            std::thread::sleep(Duration::from_secs(1));
        }
        assert_eq!(self.marker.exists(), expected);
    }
}

#[cfg(windows)]
#[test]
fn windows_portable_swap_aborts_when_old_process_lives() {
    let _serial = lock_windows_swap_tests();
    let fixture = WindowsSwapFixture::new(false);
    std::fs::write(fixture.app.join("keep.dll"), "keep").unwrap();
    std::fs::write(fixture.app.join("iris.exe"), "old").unwrap();
    std::fs::write(fixture.staged.payload_path.join("iris.exe"), "new").unwrap();
    let child = ChildGuard(
        std::process::Command::new("ping")
            .args(["-n", "60", "127.0.0.1"])
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap(),
    );
    let output = fixture.run("portable", child.0.id());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(2), "{stderr}");
    assert!(stderr.contains(&child.0.id().to_string()), "{stderr}");
    assert_eq!(
        std::fs::read_to_string(fixture.app.join("keep.dll")).unwrap(),
        "keep"
    );
    assert_eq!(
        std::fs::read_to_string(fixture.app.join("iris.exe")).unwrap(),
        "old"
    );
    assert!(fixture.staged.payload_path.join("iris.exe").is_file());
    assert!(fixture.staged.staging_dir.join("ready.json").is_file());
    fixture.assert_restarted(false);
}

#[cfg(windows)]
#[test]
fn windows_inno_failure_preserves_staging_and_does_not_restart() {
    let _serial = lock_windows_swap_tests();
    let fixture = WindowsSwapFixture::new(true);
    std::fs::write(&fixture.staged.payload_path, "@echo off\r\nexit 3\r\n").unwrap();
    let output = fixture.run("inno", 999_999_999);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(3), "{stderr}");
    assert!(stderr.contains("exit code 3"), "{stderr}");
    assert!(fixture.staged.staging_dir.is_dir());
    assert!(fixture.staged.payload_path.is_file());
    fixture.assert_restarted(false);
}

#[cfg(windows)]
#[test]
fn windows_inno_success_quotes_destination_cleans_staging_and_restarts() {
    let _serial = lock_windows_swap_tests();
    let fixture = WindowsSwapFixture::new(true);
    std::fs::write(
        &fixture.staged.payload_path,
        format!(
            "@echo off\r\n>\"{}\" echo(%*\r\nexit 0\r\n",
            fixture.args.display(),
        ),
    )
    .unwrap();
    let output = fixture.run("inno", 999_999_999);
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!fixture.staged.staging_dir.exists());
    fixture.assert_restarted(true);
    let args = std::fs::read_to_string(&fixture.args).unwrap();
    assert!(
        args.contains(&format!("/DIR=\"{}\"", fixture.app.display())),
        "{args}"
    );
}

#[cfg(windows)]
#[test]
fn windows_portable_success_replaces_files_cleans_staging_and_restarts() {
    let _serial = lock_windows_swap_tests();
    let fixture = WindowsSwapFixture::new(false);
    std::fs::write(fixture.app.join("iris.exe"), "old").unwrap();
    std::fs::write(fixture.app.join("old.dll"), "old dll").unwrap();
    std::fs::write(fixture.staged.payload_path.join("iris.exe"), "new").unwrap();
    std::fs::write(fixture.staged.payload_path.join("new.dll"), "new dll").unwrap();
    // A successful handoff retires every older update payload and partial
    // download while retaining the shared swap audit log.
    let updates_root = fixture.staged.staging_dir.parent().unwrap();
    std::fs::create_dir_all(updates_root.join("v0.9/extracted/Iris")).unwrap();
    std::fs::write(updates_root.join("v0.9/extracted/Iris/iris.exe"), "stale").unwrap();
    std::fs::write(updates_root.join("old-package.zip.part"), "stale").unwrap();
    std::fs::write(updates_root.join(".old-package.zip.part"), "stale").unwrap();
    std::fs::write(updates_root.join("swap.log"), "keep audit").unwrap();
    let output = fixture.run("portable", 999_999_999);
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        std::fs::read_to_string(fixture.app.join("iris.exe")).unwrap(),
        "new"
    );
    assert!(!fixture.app.join("old.dll").exists());
    assert!(fixture.app.join("new.dll").is_file());
    assert!(!fixture.staged.staging_dir.exists());
    assert!(!updates_root.join("v0.9").exists());
    assert!(!updates_root.join("old-package.zip.part").exists());
    assert!(!updates_root.join(".old-package.zip.part").exists());
    assert_eq!(
        std::fs::read_to_string(updates_root.join("swap.log")).unwrap(),
        "keep audit"
    );
    fixture.assert_restarted(true);
}

#[cfg(windows)]
#[test]
fn windows_portable_failure_restores_backup_and_preserves_staging() {
    let _serial = lock_windows_swap_tests();
    let fixture = WindowsSwapFixture::new(false);
    std::fs::write(fixture.app.join("iris.exe"), "old").unwrap();
    std::fs::write(fixture.app.join("old.dll"), "old dll").unwrap();
    // Remove staged payload dir so Copy-Item fails after `old.dll` removal, exercising rollback.
    std::fs::remove_dir_all(&fixture.staged.payload_path).unwrap();
    let output = fixture.run("portable", 999_999_999);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert_eq!(
        std::fs::read_to_string(fixture.app.join("iris.exe")).unwrap(),
        "old"
    );
    assert_eq!(
        std::fs::read_to_string(fixture.app.join("old.dll")).unwrap(),
        "old dll"
    );
    assert!(fixture.staged.staging_dir.join("ready.json").is_file());
    fixture.assert_restarted(false);
}

#[cfg(windows)]
#[test]
fn windows_portable_swap_handles_brackets_and_nested_dirs_on_apply_and_rollback() {
    let _serial = lock_windows_swap_tests();
    let fixture = WindowsSwapFixture::with_app_name(false, "install [Media] dir");
    std::fs::create_dir_all(fixture.app.join("Resources/Plugins")).unwrap();
    std::fs::write(fixture.app.join("iris.exe"), "old").unwrap();
    std::fs::write(fixture.app.join("old.dll"), "old dll").unwrap();
    std::fs::write(fixture.app.join("Resources/Plugins/guide.wasm"), "old wasm").unwrap();
    std::fs::create_dir_all(fixture.staged.payload_path.join("Resources/Plugins")).unwrap();
    std::fs::write(fixture.staged.payload_path.join("iris.exe"), "new").unwrap();
    std::fs::write(fixture.staged.payload_path.join("new.dll"), "new dll").unwrap();
    std::fs::write(
        fixture
            .staged
            .payload_path
            .join("Resources/Plugins/guide.wasm"),
        "new wasm",
    )
    .unwrap();

    let output = fixture.run("portable", 999_999_999);
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        std::fs::read_to_string(fixture.app.join("iris.exe")).unwrap(),
        "new"
    );
    assert!(!fixture.app.join("old.dll").exists());
    assert!(fixture.app.join("new.dll").is_file());
    assert_eq!(
        std::fs::read_to_string(fixture.app.join("Resources/Plugins/guide.wasm")).unwrap(),
        "new wasm"
    );
    assert!(!fixture.app.join("Resources/Resources").exists());
    assert!(!fixture.staged.staging_dir.exists());
    fixture.assert_restarted(true);

    // Also verify rollback when install path contains brackets and staged payload is missing.
    let rb = WindowsSwapFixture::with_app_name(false, "rollback [Media] dir");
    std::fs::create_dir_all(rb.app.join("Resources/Plugins")).unwrap();
    std::fs::write(rb.app.join("iris.exe"), "old").unwrap();
    std::fs::write(rb.app.join("old.dll"), "old dll").unwrap();
    std::fs::write(rb.app.join("Resources/Plugins/guide.wasm"), "old wasm").unwrap();
    std::fs::remove_dir_all(&rb.staged.payload_path).unwrap();

    let rb_out = rb.run("portable", 999_999_999);
    let rb_stderr = String::from_utf8_lossy(&rb_out.stderr);
    assert_eq!(rb_out.status.code(), Some(1), "{rb_stderr}");
    assert_eq!(
        std::fs::read_to_string(rb.app.join("iris.exe")).unwrap(),
        "old"
    );
    assert_eq!(
        std::fs::read_to_string(rb.app.join("old.dll")).unwrap(),
        "old dll"
    );
    assert_eq!(
        std::fs::read_to_string(rb.app.join("Resources/Plugins/guide.wasm")).unwrap(),
        "old wasm"
    );
    assert!(rb.staged.staging_dir.join("ready.json").is_file());
    rb.assert_restarted(false);
}

#[cfg(windows)]
#[test]
fn windows_dir_delta_swaps_subdirs_atomically_and_rolls_back_on_locked_file() {
    use std::os::windows::fs::OpenOptionsExt;

    let _serial = lock_windows_swap_tests();

    // 1. Happy path: dir_delta with a nested subdirectory and delete-list entry inside it.
    let mut fixture = WindowsSwapFixture::new(false);
    std::fs::create_dir_all(fixture.app.join("compliance/rust-licenses/old-crate")).unwrap();
    std::fs::create_dir_all(fixture.app.join("compliance/rust-licenses/keep-crate")).unwrap();
    std::fs::write(fixture.app.join("iris.exe"), "old-exe").unwrap();
    std::fs::write(fixture.app.join("unins000.exe"), "uninstaller").unwrap();
    std::fs::write(
        fixture
            .app
            .join("compliance/rust-licenses/old-crate/LICENSE"),
        "old-license",
    )
    .unwrap();
    std::fs::write(
        fixture
            .app
            .join("compliance/rust-licenses/keep-crate/LICENSE"),
        "old-keep",
    )
    .unwrap();

    std::fs::create_dir_all(
        fixture
            .staged
            .payload_path
            .join("compliance/rust-licenses/keep-crate"),
    )
    .unwrap();
    std::fs::create_dir_all(
        fixture
            .staged
            .payload_path
            .join("compliance/rust-licenses/new-crate"),
    )
    .unwrap();
    std::fs::write(fixture.staged.payload_path.join("iris.exe"), "new-exe").unwrap();
    std::fs::write(
        fixture
            .staged
            .payload_path
            .join("compliance/rust-licenses/keep-crate/LICENSE"),
        "new-keep",
    )
    .unwrap();
    std::fs::write(
        fixture
            .staged
            .payload_path
            .join("compliance/rust-licenses/new-crate/LICENSE"),
        "new-license",
    )
    .unwrap();
    fixture.staged.deleted_rel_paths = vec!["compliance/rust-licenses/old-crate/LICENSE".into()];
    std::fs::write(
        fixture.staged.staging_dir.join("delete-list.txt"),
        "compliance/rust-licenses/old-crate/LICENSE\n",
    )
    .unwrap();

    let output = fixture.run("dir_delta", 999_999_999);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        output.status.code(),
        Some(0),
        "stdout={stdout}\nstderr={stderr}"
    );
    assert!(stdout.contains("Payload swap completed"), "stdout={stdout}");
    assert_eq!(
        std::fs::read_to_string(fixture.app.join("iris.exe")).unwrap(),
        "new-exe"
    );
    assert_eq!(
        std::fs::read_to_string(fixture.app.join("unins000.exe")).unwrap(),
        "uninstaller"
    );
    assert!(
        !fixture
            .app
            .join("compliance/rust-licenses/old-crate/LICENSE")
            .exists()
    );
    assert_eq!(
        std::fs::read_to_string(
            fixture
                .app
                .join("compliance/rust-licenses/keep-crate/LICENSE")
        )
        .unwrap(),
        "new-keep"
    );
    assert_eq!(
        std::fs::read_to_string(
            fixture
                .app
                .join("compliance/rust-licenses/new-crate/LICENSE")
        )
        .unwrap(),
        "new-license"
    );
    assert!(!fixture.staged.staging_dir.exists());
    fixture.assert_restarted(true);

    // A leftover list must be ignored if this update has no deletions.
    let empty = WindowsSwapFixture::new(false);
    std::fs::write(
        empty.staged.staging_dir.join("delete-list.txt"),
        "keep.dll\n",
    )
    .unwrap();
    std::fs::write(empty.app.join("keep.dll"), "keep").unwrap();
    std::fs::write(empty.staged.payload_path.join("iris.exe"), "new").unwrap();
    let empty_out = empty.run("dir_delta", 999_999_999);
    assert!(
        empty_out.status.success(),
        "empty dir_delta swap failed (code={:?})\nstdout={}\nstderr={}",
        empty_out.status.code(),
        String::from_utf8_lossy(&empty_out.stdout),
        String::from_utf8_lossy(&empty_out.stderr),
    );
    assert!(empty.app.join("keep.dll").is_file());

    // A different list after handoff must abort before any file is swapped.
    let mut changed = WindowsSwapFixture::new(false);
    changed.staged.deleted_rel_paths = vec!["old.dll".into()];
    std::fs::write(changed.app.join("new.dll"), "keep").unwrap();
    std::fs::write(
        changed.staged.staging_dir.join("delete-list.txt"),
        "new.dll\n",
    )
    .unwrap();
    std::fs::write(changed.staged.payload_path.join("iris.exe"), "new").unwrap();
    assert!(!changed.run("dir_delta", 999_999_999).status.success());
    assert!(changed.app.join("new.dll").is_file());
    assert!(!changed.app.join("iris.exe").exists());

    // 2. Rollback path: lock target iris.exe exclusively so Apply-TreeFast moves `compliance/`
    // atomically first and then fails on `iris.exe`; both `dst` and staged `src` must roll back.
    let mut rb = WindowsSwapFixture::new(false);
    std::fs::create_dir_all(rb.app.join("compliance/rust-licenses/old-crate")).unwrap();
    std::fs::write(rb.app.join("iris.exe"), "old-exe").unwrap();
    std::fs::write(
        rb.app.join("compliance/rust-licenses/old-crate/LICENSE"),
        "old-license",
    )
    .unwrap();
    std::fs::create_dir_all(
        rb.staged
            .payload_path
            .join("compliance/rust-licenses/new-crate"),
    )
    .unwrap();
    std::fs::write(rb.staged.payload_path.join("iris.exe"), "new-exe").unwrap();
    std::fs::write(
        rb.staged
            .payload_path
            .join("compliance/rust-licenses/new-crate/LICENSE"),
        "new-license",
    )
    .unwrap();
    rb.staged.deleted_rel_paths = vec!["compliance/rust-licenses/old-crate/LICENSE".into()];
    std::fs::write(
        rb.staged.staging_dir.join("delete-list.txt"),
        "compliance/rust-licenses/old-crate/LICENSE\n",
    )
    .unwrap();

    let lock_handle = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .share_mode(0)
        .open(rb.app.join("iris.exe"))
        .unwrap();
    let rb_out = rb.run("dir_delta", 999_999_999);
    drop(lock_handle);

    let rb_stderr = String::from_utf8_lossy(&rb_out.stderr);
    assert_eq!(rb_out.status.code(), Some(1), "{rb_stderr}");
    assert_eq!(
        std::fs::read_to_string(rb.app.join("iris.exe")).unwrap(),
        "old-exe"
    );
    assert_eq!(
        std::fs::read_to_string(rb.app.join("compliance/rust-licenses/old-crate/LICENSE")).unwrap(),
        "old-license"
    );
    assert!(
        !rb.app
            .join("compliance/rust-licenses/new-crate/LICENSE")
            .exists()
    );
    assert_eq!(
        std::fs::read_to_string(rb.staged.payload_path.join("iris.exe")).unwrap(),
        "new-exe"
    );
    assert_eq!(
        std::fs::read_to_string(
            rb.staged
                .payload_path
                .join("compliance/rust-licenses/new-crate/LICENSE")
        )
        .unwrap(),
        "new-license"
    );
    assert!(rb.staged.staging_dir.join("ready.json").is_file());
    rb.assert_restarted(false);
}

#[cfg(windows)]
#[test]
fn windows_spawn_helper_executes_with_production_creation_flags_and_logs() {
    let _serial = lock_windows_swap_tests();
    let fixture = WindowsSwapFixture::new(true);
    std::fs::write(
        &fixture.staged.payload_path,
        format!(
            "@echo off\r\n>\"{}\" echo(%*\r\nexit 0\r\n",
            fixture.args.display(),
        ),
    )
    .unwrap();
    let (log_path, mut helper) = super::apply::spawn_windows_swap_helper_with_pid(
        "inno",
        &fixture.app,
        &fixture.relaunch,
        &fixture.staged,
        999_999_999,
        3,
    )
    .unwrap();
    let status = helper.wait().unwrap();
    let log = std::fs::read_to_string(&log_path).unwrap_or_default();
    assert_eq!(status.code(), Some(0), "swap.log={log:?}");
    fixture.assert_restarted(true);
    assert!(
        log.contains("Inno installer exited with code: 0")
            && log.contains("Relaunching updated application:")
            && !fixture.staged.staging_dir.exists(),
        "production swap helper did not complete cleanly; swap.log={log:?}"
    );
    let args = std::fs::read_to_string(&fixture.args).unwrap();
    assert!(
        args.contains(&format!("/DIR=\"{}\"", fixture.app.display())),
        "{args}"
    );
}

#[cfg(windows)]
#[test]
fn windows_spawn_helper_writes_stderr_to_truncated_swap_log_on_failure() {
    let _serial = lock_windows_swap_tests();
    let fixture = WindowsSwapFixture::new(true);
    let log_path = fixture
        .staged
        .staging_dir
        .parent()
        .unwrap()
        .join("swap.log");
    std::fs::write(&log_path, "previous log sentinel").unwrap();
    std::fs::write(&fixture.staged.payload_path, "@echo off\r\nexit 3\r\n").unwrap();
    let (returned_log, mut helper) = super::apply::spawn_windows_swap_helper_with_pid(
        "inno",
        &fixture.app,
        &fixture.relaunch,
        &fixture.staged,
        999_999_999,
        3,
    )
    .unwrap();
    assert_eq!(returned_log, log_path);
    let status = helper.wait().unwrap();
    let log = std::fs::read_to_string(&log_path).unwrap_or_default();
    assert_eq!(status.code(), Some(3), "swap.log={log:?}");
    assert!(
        log.contains("Inno installer failed with exit code 3"),
        "stderr missing from swap.log: {log:?}"
    );
    assert!(!log.contains("previous log sentinel"));
    assert!(fixture.staged.staging_dir.is_dir());
    assert!(fixture.staged.payload_path.is_file());
    fixture.assert_restarted(false);
}

#[test]
fn cancelled_updater_job_never_clobbers_newer_job_slot_or_sticks_on_would_block() {
    let _serial = APP_UPDATER_TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    wait_for_app_updater_idle();
    // Use an unresponsive loopback socket so a running job stays alive until cancelled.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let (accepted_tx, accepted_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let server = std::thread::spawn(move || {
        if let Ok((stream, _)) = listener.accept() {
            let _ = accepted_tx.send(());
            let _ = release_rx.recv_timeout(Duration::from_secs(5));
            drop(stream);
        }
    });

    let cfg = UpdaterConfig {
        current_version: "0.0.4".into(),
        latest_json_url: format!("http://{addr}/hang"),
        github_api_latest_url: String::new(),
        updates_root: None,
        install_target: InstallTargetKind::Unsupported {
            reason: "test".into(),
        },
        platform_target: None,
        allow_loopback_http: true,
        manifest_keys: Vec::new(),
    };
    let (handle, mut rx) = UpdaterHandle::new(cfg);
    let job1 = handle.start_check(true, false).expect("job 1 started");
    // Wait until the worker has connected so the AppUpdater thread slot is actively occupied.
    accepted_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("worker connected");
    // Drain the initial Checking event from job 1.
    assert!(matches!(
        rx.try_recv(),
        Ok(UpdaterEvent::StateChanged {
            job_id,
            state: UpdaterState::Checking { manual: true },
        }) if job_id == job1
    ));

    // Cancel job 1 and immediately try to start job 2 while the singleton thread slot may
    // still be winding down (`WouldBlock`): if `start_check` returns `None`, it must NOT emit
    // a spurious `Checking` event that wedges the UI.
    handle.shutdown();
    if let Some(job2) = handle.start_check(true, false) {
        assert!(job2 > job1);
        handle.shutdown();
    } else {
        assert!(!handle.is_busy());
        assert!(
            rx.try_recv().is_err(),
            "WouldBlock must not leave Checking stuck in channel"
        );
    }
    let _ = release_tx.send(());
    let _ = server.join();
    wait_for_app_updater_idle();
}

#[test]
fn binary_patch_applies_exact_roundtrip_and_rejects_corrupt_streams() {
    use super::apply_binary_patch;

    let old = b"MZ-HEADER-0123456789-OLD-PAYLOAD-ABCDEF";
    // Build a patch that:
    // 1. Inserts 3 literal bytes "NEW"
    // 2. Seeks to offset 10 ("0123456789") and adds +1 to each byte ("123456789:")
    // 3. Seeks backwards -20 to offset 0 ("MZ-HEADER-") and copies unchanged (diff = 0)
    // 4. Inserts trailing literal "-END"
    let mut ctrl = Vec::new();
    let mut diff = Vec::new();
    let mut extra = Vec::new();

    extra.extend_from_slice(b"NEW");
    ctrl.extend_from_slice(&3u32.to_le_bytes());
    ctrl.extend_from_slice(&10u32.to_le_bytes());
    ctrl.extend_from_slice(&10i64.to_le_bytes());
    diff.extend_from_slice(&[1u8; 10]);

    ctrl.extend_from_slice(&0u32.to_le_bytes());
    ctrl.extend_from_slice(&10u32.to_le_bytes());
    ctrl.extend_from_slice(&(-20i64).to_le_bytes());
    diff.extend_from_slice(&[0u8; 10]);

    extra.extend_from_slice(b"-END");
    ctrl.extend_from_slice(&4u32.to_le_bytes());
    ctrl.extend_from_slice(&0u32.to_le_bytes());
    ctrl.extend_from_slice(&0i64.to_le_bytes());

    let expected = b"NEW123456789:MZ-HEADER--END";
    let patched = apply_binary_patch(old, &ctrl, &diff, &extra, expected.len()).unwrap();
    assert_eq!(patched.as_slice(), expected);

    // Negative cases: misaligned ctrl, truncated diff/extra, wrong expected_size, OOB seek.
    assert!(apply_binary_patch(old, &[0u8; 7], &diff, &extra, expected.len()).is_err());
    assert!(apply_binary_patch(old, &ctrl, &diff[..5], &extra, expected.len()).is_err());
    assert!(apply_binary_patch(old, &ctrl, &diff, &extra[..2], expected.len()).is_err());
    assert!(apply_binary_patch(old, &ctrl, &diff, &extra, expected.len() + 1).is_err());

    let mut bad_seek = Vec::new();
    bad_seek.extend_from_slice(&0u32.to_le_bytes());
    bad_seek.extend_from_slice(&4u32.to_le_bytes());
    bad_seek.extend_from_slice(&(-5i64).to_le_bytes());
    assert!(apply_binary_patch(old, &bad_seek, &[0u8; 4], &[], 4).is_err());
}

#[test]
fn delta_selection_enforces_version_platform_inno_compat_and_size_savings() {
    use super::manifest::LatestManifestDelta;
    use super::{DeltaTargetKind, ReleaseAssetSpec, select_delta_for_target};

    let dir = TestDir::new("delta-select");
    let full_mac = ReleaseAssetSpec {
        name: "Iris-0.0.18-macos-arm64.zip".into(),
        url: "https://github.com/Alpenl/iris/releases/download/v0.0.18/Iris-0.0.18-macos-arm64.zip"
            .into(),
        sha256: "a".repeat(64),
        size: Some(30_000_000),
        kind: TargetAssetKind::MacAppZip,
    };
    let full_win = ReleaseAssetSpec {
        name: "Iris-0.0.18-windows-x86_64-setup.exe".into(),
        url: "https://github.com/Alpenl/iris/releases/download/v0.0.18/Iris-0.0.18-windows-x86_64-setup.exe".into(),
        sha256: "b".repeat(64),
        size: Some(25_000_000),
        kind: TargetAssetKind::WindowsSetupExe,
    };
    let deltas = vec![
        LatestManifestDelta {
            from_version: "0.0.17".into(),
            platform: "macos-arm64".into(),
            target_kind: DeltaTargetKind::MacAppZip,
            inno_compatible: false,
            name: "Iris-0.0.17-to-0.0.18-macos-arm64.delta.zip".into(),
            url: "https://github.com/Alpenl/iris/releases/download/v0.0.18/Iris-0.0.17-to-0.0.18-macos-arm64.delta.zip".into(),
            sha256: "1".repeat(64),
            size: 4_200_000,
            full_size: Some(30_000_000),
            target_tree_sha256: "2".repeat(64),
        },
        LatestManifestDelta {
            from_version: "0.0.17".into(),
            platform: "windows-x86_64".into(),
            target_kind: DeltaTargetKind::WindowsDir,
            inno_compatible: true,
            name: "Iris-0.0.17-to-0.0.18-windows-x86_64.delta.zip".into(),
            url: "https://github.com/Alpenl/iris/releases/download/v0.0.18/Iris-0.0.17-to-0.0.18-windows-x86_64.delta.zip".into(),
            sha256: "3".repeat(64),
            size: 3_900_000,
            full_size: Some(25_000_000),
            target_tree_sha256: "4".repeat(64),
        },
    ];

    let mac_target = InstallTargetKind::MacAppBundle {
        app_bundle: dir.join("Iris.app"),
    };
    // Matching base version selects delta.
    assert!(
        select_delta_for_target(
            "0.0.17",
            PlatformTarget::MacosArm64,
            &mac_target,
            &full_mac,
            &deltas
        )
        .is_some()
    );
    // Older base version skips delta cleanly.
    assert!(
        select_delta_for_target(
            "0.0.16",
            PlatformTarget::MacosArm64,
            &mac_target,
            &full_mac,
            &deltas
        )
        .is_none()
    );
    // Writable Inno install selects inno_compatible delta; incompatible delta is skipped.
    let inno_target = InstallTargetKind::WindowsInnoInstaller {
        app_dir: dir.to_path_buf(),
        exe_path: dir.join("iris.exe"),
    };
    assert!(
        select_delta_for_target(
            "0.0.17",
            PlatformTarget::WindowsX86_64,
            &inno_target,
            &full_win,
            &deltas
        )
        .is_some()
    );
    let mut non_inno_deltas = deltas.clone();
    non_inno_deltas[1].inno_compatible = false;
    assert!(
        select_delta_for_target(
            "0.0.17",
            PlatformTarget::WindowsX86_64,
            &inno_target,
            &full_win,
            &non_inno_deltas
        )
        .is_none()
    );
    // Portable dir still accepts inno_compatible=false WindowsDir delta.
    let portable_target = InstallTargetKind::WindowsPortableDir {
        app_dir: dir.to_path_buf(),
        exe_path: dir.join("iris.exe"),
    };
    assert!(
        select_delta_for_target(
            "0.0.17",
            PlatformTarget::WindowsX86_64,
            &portable_target,
            &full_win,
            &non_inno_deltas
        )
        .is_some()
    );
    // Delta not smaller than full package is rejected.
    let mut oversized = deltas;
    oversized[0].size = 30_000_000;
    assert!(
        select_delta_for_target(
            "0.0.17",
            PlatformTarget::MacosArm64,
            &mac_target,
            &full_mac,
            &oversized
        )
        .is_none()
    );
}

#[test]
fn signed_incremental_update_reconstructs_and_falls_back_to_full_on_base_mismatch() {
    use super::manifest::LatestManifestDelta;
    use super::{
        DELTA_MANIFEST_SCHEMA, DeltaEntry, DeltaManifestDoc, DeltaTargetKind,
        compute_canonical_tree_sha256,
    };

    let _serial = APP_UPDATER_TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    wait_for_app_updater_idle();

    let dir = TestDir::new("delta-e2e");
    let installed_dir = dir.join("installed");
    std::fs::create_dir_all(installed_dir.join("compliance")).unwrap();

    // Base v0.0.17 files on disk (large unchanged DLL so full ZIP > delta ZIP).
    let unchanged_dll: Vec<u8> = (0..65_536u32)
        .map(|i| ((i * 73 + 19) & 0xFF) as u8)
        .collect();
    let old_exe: Vec<u8> = {
        let mut v = b"MZ\x90\x00".to_vec();
        v.extend((0..4096u32).map(|i| ((i * 31 + 7) & 0xFF) as u8));
        v
    };
    let mut new_exe = old_exe.clone();
    new_exe[100] = new_exe[100].wrapping_add(17);
    new_exe[512] = new_exe[512].wrapping_add(42);
    new_exe.extend_from_slice(b"-v0.0.18-tail");
    let new_notice = b"Iris 0.0.18 compliance notice\n";

    std::fs::write(installed_dir.join("iris.exe"), &old_exe).unwrap();
    std::fs::write(installed_dir.join("libmpv-2.dll"), &unchanged_dll).unwrap();
    std::fs::write(installed_dir.join("obsolete.dll"), b"old-dll").unwrap();
    std::fs::write(installed_dir.join("compliance/notice.txt"), b"old notice").unwrap();

    // Build full portable ZIP (v0.0.18).
    let full_zip_bytes = {
        let mut buf = std::io::Cursor::new(Vec::new());
        {
            let mut w = zip::ZipWriter::new(&mut buf);
            let opts =
                SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
            w.start_file("Iris/iris.exe", opts).unwrap();
            w.write_all(&new_exe).unwrap();
            w.start_file("Iris/libmpv-2.dll", opts).unwrap();
            w.write_all(&unchanged_dll).unwrap();
            w.start_file("Iris/compliance/notice.txt", opts).unwrap();
            w.write_all(new_notice).unwrap();
            w.finish().unwrap();
        }
        buf.into_inner()
    };

    // Build delta ZIP (v0.0.17 -> v0.0.18): copy libmpv-2.dll, patch iris.exe, replace notice.txt, delete obsolete.dll.
    let diff_bytes: Vec<u8> = old_exe
        .iter()
        .zip(new_exe.iter())
        .map(|(&o, &n)| n.wrapping_sub(o))
        .collect();
    let extra_bytes = &new_exe[old_exe.len()..];
    let mut ctrl_bytes = Vec::new();
    ctrl_bytes.extend_from_slice(&0u32.to_le_bytes());
    ctrl_bytes.extend_from_slice(&(old_exe.len() as u32).to_le_bytes());
    ctrl_bytes.extend_from_slice(&0i64.to_le_bytes());
    ctrl_bytes.extend_from_slice(&(extra_bytes.len() as u32).to_le_bytes());
    ctrl_bytes.extend_from_slice(&0u32.to_le_bytes());
    ctrl_bytes.extend_from_slice(&0i64.to_le_bytes());

    let delta_doc = DeltaManifestDoc {
        schema: DELTA_MANIFEST_SCHEMA,
        from_version: "0.0.17".into(),
        to_version: "0.0.18".into(),
        platform: "windows-x86_64".into(),
        root_dir: "Iris".into(),
        entries: vec![
            DeltaEntry::Copy {
                path: "libmpv-2.dll".into(),
                sha256: hex_sha256(&unchanged_dll),
                size: unchanged_dll.len() as u64,
                mode: None,
            },
            DeltaEntry::Patch {
                path: "iris.exe".into(),
                base_sha256: hex_sha256(&old_exe),
                target_sha256: hex_sha256(&new_exe),
                target_size: new_exe.len() as u64,
                mode: None,
                patch_id: "0".into(),
            },
            DeltaEntry::Replace {
                path: "compliance/notice.txt".into(),
                sha256: hex_sha256(new_notice),
                size: new_notice.len() as u64,
                mode: None,
                blob_id: "0".into(),
            },
        ],
        deleted: vec!["obsolete.dll".into()],
    };
    let tree_sha = compute_canonical_tree_sha256(&delta_doc).unwrap();
    let delta_zip_bytes = {
        let mut buf = std::io::Cursor::new(Vec::new());
        {
            let mut w = zip::ZipWriter::new(&mut buf);
            let opts =
                SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
            w.start_file("delta-manifest.json", opts).unwrap();
            w.write_all(&serde_json::to_vec(&delta_doc).unwrap())
                .unwrap();
            w.start_file("patches/0.ctrl", opts).unwrap();
            w.write_all(&ctrl_bytes).unwrap();
            w.start_file("patches/0.diff", opts).unwrap();
            w.write_all(&diff_bytes).unwrap();
            w.start_file("patches/0.extra", opts).unwrap();
            w.write_all(extra_bytes).unwrap();
            w.start_file("blobs/0", opts).unwrap();
            w.write_all(new_notice).unwrap();
            w.finish().unwrap();
        }
        buf.into_inner()
    };
    assert!(delta_zip_bytes.len() < full_zip_bytes.len());

    let key = test_signing_key();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let base = format!("http://{addr}");

    let manifest_bytes = serde_json::to_vec(&LatestManifestDoc {
        schema: 1,
        version: "0.0.18".into(),
        tag: "v0.0.18".into(),
        html_url: format!("{base}/releases/v0.0.18"),
        published_at: Some("2026-12-07T04:00:00Z".into()),
        notes: "Delta test".into(),
        assets: vec![LatestManifestAsset {
            name: "Iris-0.0.18-windows-x86_64.zip".into(),
            url: format!("{base}/download/Iris-0.0.18-windows-x86_64.zip"),
            sha256: hex_sha256(&full_zip_bytes),
            size: Some(full_zip_bytes.len() as u64),
        }],
        deltas: vec![LatestManifestDelta {
            from_version: "0.0.17".into(),
            platform: "windows-x86_64".into(),
            target_kind: DeltaTargetKind::WindowsDir,
            inno_compatible: true,
            name: "Iris-0.0.17-to-0.0.18-windows-x86_64.delta.zip".into(),
            url: format!("{base}/download/Iris-0.0.17-to-0.0.18-windows-x86_64.delta.zip"),
            sha256: hex_sha256(&delta_zip_bytes),
            size: delta_zip_bytes.len() as u64,
            full_size: Some(full_zip_bytes.len() as u64),
            target_tree_sha256: tree_sha,
        }],
    })
    .unwrap();
    let sig_bytes = sign_manifest(&key, &manifest_bytes);

    let routes: Vec<(String, Vec<u8>)> = vec![
        ("/latest.json.sig".into(), sig_bytes),
        ("/latest.json".into(), manifest_bytes),
        (
            "/download/Iris-0.0.17-to-0.0.18-windows-x86_64.delta.zip".into(),
            delta_zip_bytes,
        ),
        (
            "/download/Iris-0.0.18-windows-x86_64.zip".into(),
            full_zip_bytes,
        ),
    ];

    let stop_server = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let stop_flag = stop_server.clone();
    let server = std::thread::spawn(move || {
        while let Ok((mut stream, _)) = listener.accept() {
            if stop_flag.load(std::sync::atomic::Ordering::Acquire) {
                break;
            }
            let _ = stream.set_read_timeout(Some(Duration::from_secs(15)));
            let mut req_buf = [0u8; 2048];
            let Ok(n) = stream.read(&mut req_buf) else {
                continue;
            };
            let req = String::from_utf8_lossy(&req_buf[..n]);
            let path = req
                .lines()
                .next()
                .and_then(|l| l.split_whitespace().nth(1))
                .unwrap_or("/");
            if let Some((_, body)) = routes.iter().find(|(p, _)| p == path) {
                let header = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(header.as_bytes());
                let _ = stream.write_all(body);
            } else {
                let _ = stream.write_all(
                    b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                );
            }
        }
    });

    // Subtest A: Happy-path incremental reconstruction.
    let updates_delta = dir.join("updates-delta");
    let cfg = UpdaterConfig {
        current_version: "0.0.17".into(),
        latest_json_url: format!("{base}/latest.json"),
        github_api_latest_url: String::new(),
        updates_root: Some(updates_delta.clone()),
        install_target: InstallTargetKind::WindowsPortableDir {
            app_dir: installed_dir.clone(),
            exe_path: installed_dir.join("iris.exe"),
        },
        platform_target: Some(PlatformTarget::WindowsX86_64),
        allow_loopback_http: true,
        manifest_keys: vec![public_key(&key)],
    };
    let (handle, mut rx) = UpdaterHandle::new(cfg.clone());
    assert!(handle.start_check(true, true).is_some());
    let state = wait_for_terminal_state(&mut rx);
    match state {
        UpdaterState::ReadyToRestart { staged, .. } => {
            assert!(staged.used_delta);
            assert_eq!(staged.kind, TargetAssetKind::WindowsDirDelta);
            assert_eq!(staged.deleted_rel_paths, vec!["obsolete.dll"]);
            assert_eq!(
                std::fs::read(staged.payload_path.join("iris.exe")).unwrap(),
                new_exe
            );
            assert_eq!(
                std::fs::read(staged.payload_path.join("libmpv-2.dll")).unwrap(),
                unchanged_dll
            );
            assert_eq!(
                std::fs::read(staged.payload_path.join("compliance/notice.txt")).unwrap(),
                new_notice
            );
            assert_eq!(
                std::fs::read_to_string(staged.staging_dir.join("delete-list.txt"))
                    .unwrap()
                    .trim(),
                "obsolete.dll"
            );
        }
        other => panic!("expected ReadyToRestart from delta, got {other:?}"),
    }
    wait_for_app_updater_idle();

    // Subtest B: Tamper local installed base file -> delta fails SHA-256 and automatically falls back to full ZIP!
    std::fs::write(installed_dir.join("libmpv-2.dll"), b"tampered-by-user").unwrap();
    let updates_fallback = dir.join("updates-fallback");
    let mut cfg_fallback = cfg;
    cfg_fallback.updates_root = Some(updates_fallback);
    let (handle2, mut rx2) = UpdaterHandle::new(cfg_fallback);
    assert!(handle2.start_check(true, true).is_some());
    let state2 = wait_for_terminal_state(&mut rx2);
    match state2 {
        UpdaterState::ReadyToRestart { staged, .. } => {
            assert!(
                !staged.used_delta,
                "tampered base must fall back to full archive"
            );
            assert_eq!(staged.kind, TargetAssetKind::WindowsPortableZip);
            assert_eq!(
                std::fs::read(staged.payload_path.join("iris.exe")).unwrap(),
                new_exe
            );
            assert_eq!(
                std::fs::read(staged.payload_path.join("libmpv-2.dll")).unwrap(),
                unchanged_dll
            );
        }
        other => panic!("expected automatic fallback to ReadyToRestart, got {other:?}"),
    }
    wait_for_app_updater_idle();
    stop_server.store(true, std::sync::atomic::Ordering::Release);
    let _ = std::net::TcpStream::connect(addr);
    let _ = server.join();
}

#[test]
fn delta_reconstruction_rejects_traversal_uninstaller_overwrite_and_tree_mismatch() {
    use super::delta::{DeltaReconstructExpectation, reconstruct_from_delta_zip};
    use super::{
        DELTA_MANIFEST_SCHEMA, DeltaEntry, DeltaManifestDoc, compute_canonical_tree_sha256,
    };

    let dir = TestDir::new("delta-sec");
    let base_dir = dir.join("base");
    std::fs::create_dir_all(&base_dir).unwrap();
    let payload = b"hello";
    std::fs::write(base_dir.join("ok.bin"), payload).unwrap();

    let make_zip = |name: &str, doc: &DeltaManifestDoc, blob: Option<(&str, &[u8])>| {
        let path = dir.join(name);
        let file = std::fs::File::create(&path).unwrap();
        let mut w = zip::ZipWriter::new(file);
        let opts = SimpleFileOptions::default();
        w.start_file("delta-manifest.json", opts).unwrap();
        w.write_all(&serde_json::to_vec(doc).unwrap()).unwrap();
        if let Some((bname, data)) = blob {
            w.start_file(bname, opts).unwrap();
            w.write_all(data).unwrap();
        }
        w.finish().unwrap();
        path
    };

    // 1. Traversal path in entries rejected.
    let bad_entry_doc = DeltaManifestDoc {
        schema: DELTA_MANIFEST_SCHEMA,
        from_version: "0.0.17".into(),
        to_version: "0.0.18".into(),
        platform: "windows-x86_64".into(),
        root_dir: "Iris".into(),
        entries: vec![DeltaEntry::Replace {
            path: "../escape.exe".into(),
            sha256: hex_sha256(payload),
            size: payload.len() as u64,
            mode: None,
            blob_id: "0".into(),
        }],
        deleted: Vec::new(),
    };
    let z1 = make_zip("bad1.zip", &bad_entry_doc, Some(("blobs/0", payload)));
    assert!(
        reconstruct_from_delta_zip(
            &z1,
            &base_dir,
            &dir.join("out1"),
            &DeltaReconstructExpectation {
                from_version: "0.0.17",
                to_version: "0.0.18",
                platform: "windows-x86_64",
                root_dir: "Iris",
                target_tree_sha256: &"0".repeat(64),
            }
        )
        .is_err()
    );

    // 2. Deleting reserved Inno uninstaller rejected even with valid tree hash.
    let del_unins_doc = DeltaManifestDoc {
        schema: DELTA_MANIFEST_SCHEMA,
        from_version: "0.0.17".into(),
        to_version: "0.0.18".into(),
        platform: "windows-x86_64".into(),
        root_dir: "Iris".into(),
        entries: vec![DeltaEntry::Copy {
            path: "ok.bin".into(),
            sha256: hex_sha256(payload),
            size: payload.len() as u64,
            mode: None,
        }],
        deleted: vec!["unins000.exe".into()],
    };
    let tree = compute_canonical_tree_sha256(&del_unins_doc).unwrap();
    let z2 = make_zip("bad2.zip", &del_unins_doc, None);
    assert!(
        reconstruct_from_delta_zip(
            &z2,
            &base_dir,
            &dir.join("out2"),
            &DeltaReconstructExpectation {
                from_version: "0.0.17",
                to_version: "0.0.18",
                platform: "windows-x86_64",
                root_dir: "Iris",
                target_tree_sha256: &tree,
            }
        )
        .is_err()
    );

    // 3. Wrong target_tree_sha256 rejected fail-closed.
    let good_doc = DeltaManifestDoc {
        deleted: Vec::new(),
        ..del_unins_doc
    };
    let z3 = make_zip("bad3.zip", &good_doc, None);
    assert!(
        reconstruct_from_delta_zip(
            &z3,
            &base_dir,
            &dir.join("out3"),
            &DeltaReconstructExpectation {
                from_version: "0.0.17",
                to_version: "0.0.18",
                platform: "windows-x86_64",
                root_dir: "Iris",
                target_tree_sha256: &"f".repeat(64),
            }
        )
        .is_err()
    );
}

#[test]
fn swap_scripts_include_platform_icon_cache_refresh_hooks() {
    let mac = super::apply::MACOS_SWAP_SCRIPT;
    let touch_pos = mac
        .find("/usr/bin/touch \"$TARGET_APP\"")
        .expect("macOS swap script must touch replaced bundle");
    let open_pos = mac
        .find("/usr/bin/open -n \"$TARGET_APP\"")
        .expect("macOS swap script must relaunch via open");
    let lsreg_pos = mac
        .find("\"$LSREGISTER\" -f \"$TARGET_APP\"")
        .expect("macOS swap script must force-register replaced bundle with LaunchServices");
    assert!(
        touch_pos < open_pos && open_pos < lsreg_pos,
        "macOS swap script must touch immediately, relaunch first, then run lsregister asynchronously after open"
    );

    let win = super::apply::WINDOWS_SWAP_PS1;
    let apply_pos = win
        .find("Apply-TreeFast $env:IRIS_UPD_SRC $env:IRIS_UPD_DST")
        .expect("Windows swap script must apply staged payload");
    let relaunch_pos = win
        .find("Relaunching updated application:")
        .expect("Windows swap script must relaunch application");
    let touch_lnk_pos = win
        .find("SetLastWriteTimeUtc")
        .expect("Windows swap script must bump existing .lnk timestamps");
    let add_type_pos = win
        .find("Add-Type")
        .expect("Windows swap script must bind SHChangeNotify via Add-Type");
    let notify_pos = win
        .find("$shellType::SHChangeNotify(")
        .expect("Windows swap script must invoke SHChangeNotify");
    let ie4_pos = win
        .find("ie4uinit.exe")
        .expect("Windows swap script must invoke ie4uinit.exe -show");
    assert!(!win.contains('"'));
    assert!(win.contains("[System.IO.File]::Move"));
    assert!(win.contains(".WaitForExit($waitMs)"));
    assert!(apply_pos < relaunch_pos);
    assert!(relaunch_pos < touch_lnk_pos && touch_lnk_pos < add_type_pos);
    assert!(add_type_pos < notify_pos && relaunch_pos < ie4_pos);
    assert!(win.contains("0x00002000"));
    assert!(win.contains("0x08000000"));
    assert!(win.contains("0x1005"));
    assert!(win.contains("0x1000"));
    assert!(win.contains("Iris\\Iris.lnk"));
    assert!(win.contains("DesktopDirectory"));
    assert!(win.contains("User Pinned\\TaskBar\\Iris.lnk"));
    assert!(win.contains("-show"));
}

#[cfg(target_os = "macos")]
#[test]
fn macos_delta_cache_revalidates_the_signed_resources() {
    use super::{DeltaTargetKind, ReleaseDeltaSpec, ReleaseUpdateInfo};
    use iris_base::rt::CancelToken;

    let dir = TestDir::new("delta-signature");
    let stage = dir.join("v0.0.5");
    let payload = stage.join("extracted/Iris.app");
    sign_mock_mac_bundle(&payload);
    let info = ReleaseUpdateInfo {
        version: "0.0.5".into(),
        tag: "v0.0.5".into(),
        html_url: String::new(),
        notes: String::new(),
        published_at: None,
        asset: None,
        delta: None,
    };
    let delta = ReleaseDeltaSpec {
        from_version: "0.0.4".into(),
        platform: "macos-arm64".into(),
        target_kind: DeltaTargetKind::MacAppZip,
        inno_compatible: false,
        name: "macos.delta.zip".into(),
        url: "http://127.0.0.1:1/unreachable.delta.zip".into(),
        sha256: "b".repeat(64),
        size: 256,
        full_size: Some(2048),
        target_tree_sha256: "a".repeat(64),
    };
    let marker = serde_json::json!({
        "version": info.version, "kind": TargetAssetKind::MacAppZip, "used_delta": true,
        "sha256": delta.target_tree_sha256, "payload_sha256": delta.target_tree_sha256,
        "payload_rel": "extracted/Iris.app"
    });
    std::fs::write(
        stage.join("ready.json"),
        serde_json::to_vec(&marker).unwrap(),
    )
    .unwrap();
    let load = || {
        super::apply::download_and_stage_delta_update(
            &super::apply::DeltaStageRequest {
                updates_root: &dir,
                install_target: &InstallTargetKind::MacAppBundle {
                    app_bundle: dir.join("Installed.app"),
                },
                current_version: "0.0.4",
                info: &info,
                delta: &delta,
                allow_loopback_http: true,
            },
            &CancelToken::new(),
            &mut |_, _| {},
        )
    };
    let staged = load().expect("valid cache hit");
    assert_eq!(staged.payload_path, payload);
    staged.verify_for_handoff().unwrap();
    std::fs::write(payload.join("Contents/Resources/version"), "damaged").unwrap();
    assert_eq!(
        staged.verify_for_handoff().unwrap_err().0,
        super::UpdaterErrorKind::CodeSignatureInvalid
    );
    assert!(
        load().is_err(),
        "invalid cached bundle must require a fresh download"
    );
    assert!(!stage.join("ready.json").exists());
}

#[cfg(target_os = "macos")]
#[test]
fn macos_swap_rejects_resource_damage_after_staging() {
    let dir = TestDir::new("swap-codesign");
    let target = dir.join("Iris.app");
    let stage = dir.join("updates/v2");
    let payload = stage.join("extracted/Iris.app");
    std::fs::create_dir_all(&target).unwrap();
    std::fs::write(target.join("version"), "old").unwrap();
    sign_mock_mac_bundle(&payload);
    std::fs::write(payload.join("Contents/Resources/version"), "corrupt").unwrap();
    let output = super::apply::macos_swap_command(999_999_999, &target, &payload, &stage, false, 3)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&output.stderr).contains("signature invalid"));
    assert_eq!(
        std::fs::read_to_string(target.join("version")).unwrap(),
        "old"
    );
    assert!(payload.exists());
}

#[cfg(target_os = "macos")]
#[test]
fn macos_swap_helper_bumps_replaced_bundle_mtime() {
    use std::process::Command;

    let dir = TestDir::new("swap-mtime");
    let target = dir.join("Iris.app");
    let stage = dir.join("updates/v2");
    let payload = stage.join("extracted/Iris.app");
    std::fs::create_dir_all(&target).unwrap();
    std::fs::write(target.join("ver"), "old").unwrap();
    sign_mock_mac_bundle(&payload);

    // Backdate staged bundle mtime (simulating ditto -x -k preserving older CI zip mtime).
    if std::path::Path::new("/usr/bin/touch").is_file() {
        let status = Command::new("/usr/bin/touch")
            .args(["-t", "202001010000"])
            .arg(&payload)
            .status()
            .unwrap();
        assert!(status.success());
    }
    let staged_mtime = std::fs::metadata(&payload).unwrap().modified().unwrap();

    let output = super::apply::macos_swap_command(999_999_999, &target, &payload, &stage, false, 3)
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        std::fs::read_to_string(target.join("Contents/Resources/version")).unwrap(),
        "new"
    );
    if std::path::Path::new("/usr/bin/touch").is_file() {
        let replaced_mtime = std::fs::metadata(&target).unwrap().modified().unwrap();
        assert!(
            replaced_mtime > staged_mtime,
            "expected replaced bundle mtime ({replaced_mtime:?}) > backdated staged mtime ({staged_mtime:?})"
        );
    }
}

#[cfg(unix)]
#[test]
fn macos_swap_preserves_recoverable_bundles_on_replacement_relaunch_and_rollback_failures() {
    use std::os::unix::fs::PermissionsExt;
    use std::process::Command;

    let executable = |path: &std::path::Path, body: &str| {
        std::fs::write(path, body).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
    };
    // These file-move fault fixtures use shell stubs. Real signed bundles are exercised separately.
    let script = super::apply::MACOS_SWAP_SCRIPT
        .replace("/usr/bin/codesign --verify --deep --strict", "true")
        .replace("/usr/bin/open -n ", "open -n ")
        .replace("if [ -x \"$LSREGISTER\" ]; then", "if false; then");
    assert!(!script.contains("/usr/bin/open"));
    for case in [
        "replace",
        "launch",
        "restore",
        "aside",
        "no-backup",
        "no-relaunch",
        "success",
    ] {
        let dir = TestDir::new("swap-recovery");
        let target = dir.join("Iris Test.app");
        let stage = dir.join("updates/v1");
        let payload = stage.join("extracted/Iris Test.app");
        if matches!(case, "no-relaunch" | "success") {
            // A successful install must retire every prior update cache entry,
            // including partial downloads and dot-files left by a failed run.
            std::fs::create_dir_all(dir.join("updates/v0.9")).unwrap();
            std::fs::write(dir.join("updates/old-package.zip.part"), b"stale").unwrap();
            std::fs::write(dir.join("updates/.old-swap.log"), b"stale").unwrap();
        }
        for (app, version) in [(&target, "old"), (&payload, "new")] {
            if case == "no-backup" && version == "old" {
                continue;
            }
            std::fs::create_dir_all(app.join("Contents/MacOS")).unwrap();
            executable(&app.join("Contents/MacOS/iris"), "#!/bin/sh\nexit 0\n");
            std::fs::write(app.join("version"), version).unwrap();
        }
        let marker = dir.join("launch");
        executable(
            &dir.join("open"),
            r#"#!/bin/sh
[ "$1" = "-n" ] && [ "$2" = "$TEST_TARGET" ] || exit 5
echo launch > "$TEST_MARKER"
[ "$TEST_CASE" = success ] || exit 6
"#,
        );
        executable(
            &dir.join("mv"),
            r#"#!/bin/sh
case "$TEST_CASE:$1" in
  replace:*.new.*|restore:*.old.*) if [ "$2" = "$TEST_TARGET" ]; then exit 3; fi ;;
  aside:*) if [ "$1" = "$TEST_TARGET" ] && [ -e "$TEST_MARKER" ]; then exit 4; fi ;;
esac
exec /bin/mv "$@"
"#,
        );
        let relaunch = !matches!(case, "replace" | "no-relaunch");
        let output = Command::new("/bin/sh")
            .args(["-c", &script, "iris-swap-test", "999999999"])
            .arg(&target)
            .arg(&payload)
            .arg(&stage)
            .args([if relaunch { "open" } else { "none" }, "3"])
            .env(
                "PATH",
                std::env::join_paths([&*dir, std::path::Path::new("/bin")]).unwrap(),
            )
            .env("TEST_TARGET", &target)
            .env("TEST_MARKER", &marker)
            .env("TEST_CASE", case)
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        let success = matches!(case, "no-relaunch" | "success");
        assert_eq!(
            output.status.code(),
            Some(if success { 0 } else { 1 }),
            "{case}: {stderr}"
        );
        assert_eq!(marker.exists(), relaunch, "{case}: {stderr}");
        let version =
            |path: &std::path::Path| std::fs::read_to_string(path.join("version")).unwrap();
        let backups: Vec<_> = std::fs::read_dir(&*dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.to_string_lossy().contains(".old."))
            .collect();
        if matches!(case, "restore" | "aside") {
            assert_eq!(backups.len(), 1);
            assert_eq!(version(&backups[0]), "old");
            assert!(
                stderr.contains("Rollback incomplete")
                    && stderr.contains(&*backups[0].to_string_lossy())
            );
        } else {
            assert!(backups.is_empty());
        }
        if matches!(case, "replace" | "launch") {
            assert_eq!(version(&target), "old");
            assert_eq!(version(&payload), "new");
            assert!(stderr.contains("Rollback restored"));
        } else if case == "restore" {
            assert_eq!(version(&payload), "new");
        } else {
            assert_eq!(version(&target), "new");
        }
        if success {
            assert!(!stage.exists());
            assert!(!dir.join("updates/v0.9").exists());
            assert!(!dir.join("updates/old-package.zip.part").exists());
            assert!(!dir.join("updates/.old-swap.log").exists());
        } else if relaunch {
            assert!(stderr.contains("Update relaunch failed"));
        }
    }
}

#[test]
fn macos_and_windows_swap_scripts_enforce_safety_invariants() {
    let mac = super::apply::MACOS_SWAP_SCRIPT;
    let ditto_pos = mac
        .find("/usr/bin/ditto \"$STAGED_APP\" \"$STAGE_LOCAL\"")
        .expect("macOS swap script must have ditto cross-FS fallback");
    let cp_pos = mac
        .find("cp -Rp \"$STAGED_APP\" \"$STAGE_LOCAL\"")
        .expect("macOS swap script must have cp -Rp cross-FS fallback");
    let exec_check_pos = mac
        .find("[ -x \"$STAGE_LOCAL/Contents/MacOS/iris\" ]")
        .expect("macOS swap script must assert executable binary before swapping TARGET_APP");
    let signature_check_pos = mac
        .find("/usr/bin/codesign --verify --deep --strict")
        .expect("verify the final bundle before moving the original");
    let backup_move_pos = mac
        .find("mv \"$TARGET_APP\" \"$BACKUP_APP\"")
        .expect("macOS swap script must move TARGET_APP to BACKUP_APP");

    // Both ditto and cp -Rp fallbacks must clean STAGE_LOCAL first to prevent nested Iris.app/Iris.app.
    assert!(
        mac[..ditto_pos].contains("rm -rf \"$STAGE_LOCAL\" && "),
        "rm -rf \"$STAGE_LOCAL\" must precede ditto fallback"
    );
    assert!(
        mac[ditto_pos..cp_pos].contains("rm -rf \"$STAGE_LOCAL\""),
        "rm -rf \"$STAGE_LOCAL\" must precede cp -Rp fallback"
    );
    assert!(
        cp_pos < exec_check_pos
            && exec_check_pos < signature_check_pos
            && signature_check_pos < backup_move_pos,
        "executable check must run after staging and before moving TARGET_APP to BACKUP_APP"
    );
    let swap_move_pos = mac
        .find("if mv \"$STAGE_LOCAL\" \"$TARGET_APP\"")
        .expect("macOS swap script must move STAGE_LOCAL into TARGET_APP");
    assert!(
        mac[backup_move_pos..swap_move_pos].contains("rollback")
            && mac.contains("mv \"$STAGE_LOCAL\" \"$STAGED_APP\""),
        "failed TARGET_APP backup must return the replacement to staging"
    );

    let win = super::apply::WINDOWS_SWAP_PS1;
    assert!(
        !win.contains('"'),
        "WINDOWS_SWAP_PS1 must contain zero literal double quotes"
    );
    assert!(
        win.contains("$rollbackOk = $true"),
        "WINDOWS_SWAP_PS1 must track rollback completeness"
    );
    assert!(
        win.contains("function Move-DirWithRetry"),
        "WINDOWS_SWAP_PS1 must retry rollback directory moves"
    );
    assert!(
        win.contains("function Remove-EmptyDirs"),
        "WINDOWS_SWAP_PS1 must clear empty leftover dirs before restoring dir_bak"
    );
    assert!(
        win.contains("if ($rollbackOk)")
            && win.contains("Rollback incomplete; original backup preserved at:"),
        "WINDOWS_SWAP_PS1 must preserve backupDir and log its path when rollback is incomplete"
    );
    assert!(
        win.contains("($_.Exception.HResult -band 0xFFFF) -eq 17")
            && win.contains(".iris-vol-probe-"),
        "WINDOWS_SWAP_PS1 must probe same-volume moves and fall back on ERROR_NOT_SAME_DEVICE"
    );
    let inno_gate_pos = win
        .find("$isInnoDir = [System.IO.File]::Exists([System.IO.Path]::Combine($env:IRIS_UPD_DST, 'unins000.exe'))")
        .expect("WINDOWS_SWAP_PS1 must gate Inno Uninstall registry update on unins000.exe/unins001.exe");
    let reg_update_pos = win
        .find("Set-ItemProperty -LiteralPath $uninstKey -Name 'DisplayVersion'")
        .expect("WINDOWS_SWAP_PS1 must update DisplayVersion for Inno dir_delta");
    assert!(inno_gate_pos < reg_update_pos);
    assert!(win.contains("unins001.exe"));
    assert!(win.contains("InstallLocation"));
}

#[cfg(unix)]
#[test]
fn macos_swap_aborts_before_touching_target_when_staged_binary_missing() {
    let dir = TestDir::new("swap-missing-bin");
    let target = dir.join("Iris.app");
    let stage = dir.join("updates/v2");
    let payload = stage.join("extracted/Iris.app");
    std::fs::create_dir_all(&target).unwrap();
    std::fs::create_dir_all(&payload).unwrap();
    std::fs::write(target.join("ver"), "old").unwrap();
    std::fs::write(payload.join("ver"), "broken").unwrap();

    let output = super::apply::macos_swap_command(999_999_999, &target, &payload, &stage, false, 3)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(std::fs::read_to_string(target.join("ver")).unwrap(), "old");
    for entry in std::fs::read_dir(&*dir).unwrap() {
        let name = entry.unwrap().file_name().to_string_lossy().into_owned();
        assert!(!name.contains(".new.") && !name.contains(".old."), "{name}");
    }
}

#[test]
fn zip_preflight_extraction_and_delta_reject_malicious_symlinks_and_duplicates() {
    use super::delta::{DeltaReconstructExpectation, reconstruct_from_delta_zip};
    use super::{
        DELTA_MANIFEST_SCHEMA, DeltaEntry, DeltaManifestDoc, compute_canonical_tree_sha256,
    };

    let dir = TestDir::new("symlink-sec");

    // 1. Escaping symlink inside ZIP rejected by preflight_zip_entries AND extract_zip_pure_rust.
    let escape_zip = dir.join("escape-link.zip");
    {
        let f = std::fs::File::create(&escape_zip).unwrap();
        let mut w = zip::ZipWriter::new(f);
        w.add_symlink(
            "Iris.app/link",
            "../../etc/passwd",
            SimpleFileOptions::default(),
        )
        .unwrap();
        w.finish().unwrap();
    }
    assert!(preflight_zip_entries(&escape_zip, true).is_err());
    assert!(extract_zip_pure_rust(&escape_zip, &dir.join("out-escape")).is_err());

    // 2. Symlink directory followed by child entry through that symlink rejected before creating files.
    let ancestor_zip = dir.join("ancestor-link.zip");
    {
        let f = std::fs::File::create(&ancestor_zip).unwrap();
        let mut w = zip::ZipWriter::new(f);
        w.add_symlink("Iris.app/a/b", "..", SimpleFileOptions::default())
            .unwrap();
        w.start_file("Iris.app/a/b/evil.txt", SimpleFileOptions::default())
            .unwrap();
        w.write_all(b"evil").unwrap();
        w.finish().unwrap();
    }
    let out_anc = dir.join("out-anc");
    std::fs::create_dir_all(&out_anc).unwrap();
    assert!(preflight_zip_entries(&ancestor_zip, true).is_err());
    assert!(extract_zip_pure_rust(&ancestor_zip, &out_anc).is_err());
    assert!(!out_anc.join("Iris.app/a/evil.txt").exists());

    // 3. Chained symlinks escaping extraction root rejected.
    let chain_zip = dir.join("chain-link.zip");
    {
        let f = std::fs::File::create(&chain_zip).unwrap();
        let mut w = zip::ZipWriter::new(f);
        w.add_symlink("Iris.app/a/up", "../..", SimpleFileOptions::default())
            .unwrap();
        w.add_symlink("Iris.app/a/esc", "up/..", SimpleFileOptions::default())
            .unwrap();
        w.finish().unwrap();
    }
    assert!(preflight_zip_entries(&chain_zip, true).is_err());
    assert!(extract_zip_pure_rust(&chain_zip, &dir.join("out-chain")).is_err());

    // 4. Duplicate normalized entry paths in ZIP rejected.
    let dup_zip = dir.join("dup.zip");
    {
        let f = std::fs::File::create(&dup_zip).unwrap();
        let mut w = zip::ZipWriter::new(f);
        w.start_file("Iris.app/file.txt", SimpleFileOptions::default())
            .unwrap();
        w.write_all(b"first").unwrap();
        w.start_file("Iris.app/./file.txt", SimpleFileOptions::default())
            .unwrap();
        w.write_all(b"second").unwrap();
        w.finish().unwrap();
    }
    assert!(preflight_zip_entries(&dup_zip, true).is_err());
    assert!(extract_zip_pure_rust(&dup_zip, &dir.join("out-dup")).is_err());

    // 5. Delta reconstruction rejects symlink-as-ancestor entry before creating any files.
    let payload = b"evil";
    let delta_doc = DeltaManifestDoc {
        schema: DELTA_MANIFEST_SCHEMA,
        from_version: "0.0.17".into(),
        to_version: "0.0.18".into(),
        platform: "macos-arm64".into(),
        root_dir: "Iris.app".into(),
        entries: vec![
            DeltaEntry::Symlink {
                path: "a/b".into(),
                link_target: "..".into(),
            },
            DeltaEntry::Replace {
                path: "a/b/evil.txt".into(),
                sha256: hex_sha256(payload),
                size: payload.len() as u64,
                mode: None,
                blob_id: "0".into(),
            },
        ],
        deleted: Vec::new(),
    };
    let tree = compute_canonical_tree_sha256(&delta_doc).unwrap();
    let delta_zip = dir.join("bad-delta-link.zip");
    {
        let f = std::fs::File::create(&delta_zip).unwrap();
        let mut w = zip::ZipWriter::new(f);
        w.start_file("delta-manifest.json", SimpleFileOptions::default())
            .unwrap();
        w.write_all(&serde_json::to_vec(&delta_doc).unwrap())
            .unwrap();
        w.start_file("blobs/0", SimpleFileOptions::default())
            .unwrap();
        w.write_all(payload).unwrap();
        w.finish().unwrap();
    }
    let out_delta = dir.join("out-delta");
    assert!(
        reconstruct_from_delta_zip(
            &delta_zip,
            &dir,
            &out_delta,
            &DeltaReconstructExpectation {
                from_version: "0.0.17",
                to_version: "0.0.18",
                platform: "macos-arm64",
                root_dir: "Iris.app",
                target_tree_sha256: &tree,
            }
        )
        .is_err()
    );
    assert!(!out_delta.join("Iris.app/a/evil.txt").exists());

    // 6. Legitimate macOS framework symlink structure passes preflight (and extraction on Unix).
    let good_zip = dir.join("good-framework.zip");
    {
        let f = std::fs::File::create(&good_zip).unwrap();
        let mut w = zip::ZipWriter::new(f);
        w.add_symlink(
            "Iris.app/Contents/Frameworks/F.framework/F",
            "Versions/Current/F",
            SimpleFileOptions::default(),
        )
        .unwrap();
        w.add_symlink(
            "Iris.app/Contents/Frameworks/F.framework/Versions/Current",
            "A",
            SimpleFileOptions::default(),
        )
        .unwrap();
        w.start_file(
            "Iris.app/Contents/Frameworks/F.framework/Versions/A/F",
            SimpleFileOptions::default(),
        )
        .unwrap();
        w.write_all(b"dylib").unwrap();
        w.finish().unwrap();
    }
    preflight_zip_entries(&good_zip, true).unwrap();
    #[cfg(unix)]
    {
        let out_good = dir.join("out-good");
        std::fs::create_dir_all(&out_good).unwrap();
        extract_zip_pure_rust(&good_zip, &out_good).unwrap();
        assert_eq!(
            std::fs::read(out_good.join("Iris.app/Contents/Frameworks/F.framework/F")).unwrap(),
            b"dylib"
        );
    }
}

#[test]
fn windows_dir_delta_cache_and_handoff_require_exact_delete_list() {
    use super::apply::{DeltaStageRequest, download_and_stage_delta_update};
    use super::{DeltaTargetKind, ReleaseDeltaSpec, ReleaseUpdateInfo};
    use iris_base::rt::CancelToken;

    let dir = TestDir::new("delta-cache-delete-list");
    let updates_root = dir.join("updates");
    let stage_dir = updates_root.join("v0.0.18");
    let payload_dir = stage_dir.join("extracted/Iris");
    std::fs::create_dir_all(&payload_dir).unwrap();
    std::fs::write(payload_dir.join("iris.exe"), b"MZ-test").unwrap();

    let tree_sha = super::delta::compute_dir_canonical_tree_sha256(&payload_dir).unwrap();
    let ready_json = serde_json::json!({
        "version": "0.0.18",
        "sha256": tree_sha,
        "payload_sha256": tree_sha,
        "kind": "windows_dir_delta",
        "payload_rel": "extracted/Iris",
        "used_delta": true,
        "deleted_rel_paths": ["obsolete.dll", "sub/old.txt"]
    });
    std::fs::write(
        stage_dir.join("ready.json"),
        serde_json::to_vec_pretty(&ready_json).unwrap(),
    )
    .unwrap();
    let list = stage_dir.join("delete-list.txt");
    std::fs::write(&list, "obsolete.dll\nsub/old.txt\n").unwrap();

    let info = ReleaseUpdateInfo {
        version: "0.0.18".into(),
        tag: "v0.0.18".into(),
        html_url: String::new(),
        notes: String::new(),
        published_at: None,
        asset: None,
        delta: None,
    };
    let delta = ReleaseDeltaSpec {
        from_version: "0.0.17".into(),
        platform: "windows-x86_64".into(),
        target_kind: DeltaTargetKind::WindowsDir,
        inno_compatible: true,
        name: "Iris-0.0.17-to-0.0.18-windows-x86_64.delta.zip".into(),
        url: "http://127.0.0.1:1/unreachable.delta.zip".into(),
        sha256: "b".repeat(64),
        size: 128,
        full_size: Some(1024),
        target_tree_sha256: tree_sha,
    };
    let target = InstallTargetKind::WindowsPortableDir {
        app_dir: dir.join("app"),
        exe_path: dir.join("app/iris.exe"),
    };
    let cancel = CancelToken::new();
    let req = DeltaStageRequest {
        updates_root: &updates_root,
        install_target: &target,
        current_version: "0.0.17",
        info: &info,
        delta: &delta,
        allow_loopback_http: true,
    };
    let staged = download_and_stage_delta_update(&req, &cancel, &mut |_, _| {})
        .expect("valid cache with delete-list.txt should hit without network");
    assert_eq!(
        staged.deleted_rel_paths,
        vec!["obsolete.dll", "sub/old.txt"]
    );
    assert_eq!(
        std::fs::read_to_string(stage_dir.join("delete-list.txt")).unwrap(),
        "obsolete.dll\nsub/old.txt\n"
    );

    assert!(staged.verify_for_handoff().is_ok());
    for changed in [
        "",
        "obsolete.dll\n",
        "obsolete.dll\nsub/new.txt\n",
        "obsolete.dll\nsub/old.txt\nextra.dll\n",
    ] {
        std::fs::write(&list, changed).unwrap();
        assert!(staged.verify_for_handoff().is_err(), "{changed:?}");
    }
    // A stale file is never a deletion source when the marker specifies no removals.
    let mut empty = staged.clone();
    empty.deleted_rel_paths.clear();
    assert!(empty.verify_for_handoff().is_ok());

    // The helper must get its length and digest from the staged transaction,
    // even though the file now contains an extra entry.
    for (update, expected) in [(&staged, "obsolete.dll\nsub/old.txt\n"), (&empty, "")] {
        let cmd = super::apply::windows_swap_command(
            "dir_delta",
            &dir.join("app"),
            &dir.join("app/iris.exe"),
            update,
            0,
            1,
        )
        .unwrap();
        let env: std::collections::BTreeMap<_, _> = cmd
            .get_envs()
            .map(|(k, v)| (k.to_str().unwrap(), v.unwrap().to_str().unwrap()))
            .collect();
        assert_eq!(env["IRIS_UPD_DELETE_BYTES"], expected.len().to_string());
        let hash = ring::digest::digest(&ring::digest::SHA256, expected.as_bytes());
        assert_eq!(
            env["IRIS_UPD_DELETE_SHA256"],
            super::delta::hex_encode(hash.as_ref())
        );
    }

    // Removing delete-list.txt invalidates the cache hit (so download is attempted and fails on unreachable URL).
    std::fs::remove_file(stage_dir.join("delete-list.txt")).unwrap();
    assert!(download_and_stage_delta_update(&req, &cancel, &mut |_, _| {}).is_err());
}

#[test]
fn preflight_rejects_case_colliding_entries_and_case_insensitive_symlink_chains() {
    use std::io::Write;
    use zip::write::SimpleFileOptions;

    let dir = TestDir::new("case-collision-and-chain");

    // 1. Mixed-case symlink chain escape: L1 -> ../.., L2 -> l1/../victim.txt.
    let chain_zip = dir.join("case-chain.zip");
    {
        let mut w = zip::ZipWriter::new(std::fs::File::create(&chain_zip).unwrap());
        w.add_symlink("Iris.app/a/L1", "../..", SimpleFileOptions::default())
            .unwrap();
        w.add_symlink(
            "Iris.app/a/L2",
            "l1/../victim.txt",
            SimpleFileOptions::default(),
        )
        .unwrap();
        w.finish().unwrap();
    }
    assert!(preflight_zip_entries(&chain_zip, true).is_err());
    assert!(extract_zip_pure_rust(&chain_zip, &dir.join("out-chain")).is_err());

    // 2. Case-colliding file entries (Iris/iris.exe + Iris/IRIS.EXE).
    let collide_zip = dir.join("case-collide.zip");
    {
        let mut w = zip::ZipWriter::new(std::fs::File::create(&collide_zip).unwrap());
        w.start_file("Iris/iris.exe", SimpleFileOptions::default())
            .unwrap();
        w.write_all(b"MZ1").unwrap();
        w.start_file("Iris/IRIS.EXE", SimpleFileOptions::default())
            .unwrap();
        w.write_all(b"MZ2").unwrap();
        w.finish().unwrap();
    }
    assert!(preflight_zip_entries(&collide_zip, false).is_err());
    assert!(extract_zip_pure_rust(&collide_zip, &dir.join("out-collide")).is_err());

    // 3. Case-colliding symlink ancestor (Iris.app/a/L1 symlink + Iris.app/a/l1/payload).
    let anc_zip = dir.join("case-anc.zip");
    {
        let mut w = zip::ZipWriter::new(std::fs::File::create(&anc_zip).unwrap());
        w.add_symlink("Iris.app/a/L1", "..", SimpleFileOptions::default())
            .unwrap();
        w.start_file("Iris.app/a/l1/payload.txt", SimpleFileOptions::default())
            .unwrap();
        w.write_all(b"hi").unwrap();
        w.finish().unwrap();
    }
    assert!(preflight_zip_entries(&anc_zip, true).is_err());
}

#[test]
fn zip_path_validation_rejects_trailing_dot_space_and_colon_uninstaller_bypass() {
    for bad in [
        "unins000.exe.",
        "unins000.exe ",
        "unins000.exe::$DATA",
        "Iris/unins000.exe.",
        "Iris/sub /file.dll",
        "Iris/sub./file.dll",
        "C:iris.exe",
    ] {
        assert!(
            super::validate_relative_zip_path(bad).is_err(),
            "expected unsafe ZIP path to fail: {bad:?}"
        );
        assert!(
            super::delta::sanitize_delete_rel_path(bad).is_none(),
            "expected unsafe delete path to fail: {bad:?}"
        );
    }
    // Leading dotfiles and normal relative paths remain valid.
    assert!(super::validate_relative_zip_path("Iris.app/Contents/.hidden").is_ok());
    assert!(super::delta::sanitize_delete_rel_path("sub/old.dll").is_some());
    assert!(super::delta::sanitize_delete_rel_path("sub/old.dll\nother.dll").is_none());
    assert!(super::delta::sanitize_delete_rel_path("unins000.exe").is_none());
}

#[test]
fn macos_zip_staging_uses_pure_rust_extractor_and_ignores_lfh_path_divergence() {
    use std::io::Write;
    use zip::write::SimpleFileOptions;

    let dir = TestDir::new("lfh-cd-split");
    let zip_path = dir.join("lfh-split.zip");
    let cd_name = "Iris.app/aaaa.txt";
    {
        let mut w = zip::ZipWriter::new(std::fs::File::create(&zip_path).unwrap());
        w.start_file(cd_name, SimpleFileOptions::default()).unwrap();
        w.write_all(b"payload").unwrap();
        w.finish().unwrap();
    }
    // Mutate ONLY the Local File Header filename (offset 30) to a traversal path of identical length,
    // leaving the Central Directory filename intact — ditto extracts the LFH traversal, whereas
    // pure-Rust extraction extracts strictly to the validated CD path.
    let mut raw = std::fs::read(&zip_path).unwrap();
    assert_eq!(&raw[0..4], b"PK\x03\x04");
    let lfh_name_len = u16::from_le_bytes([raw[26], raw[27]]) as usize;
    assert_eq!(lfh_name_len, cd_name.len());
    assert_eq!(&raw[30..30 + lfh_name_len], cd_name.as_bytes());
    let evil_lfh = b"../pwned_lfh.txt!";
    assert_eq!(evil_lfh.len(), lfh_name_len);
    raw[30..30 + lfh_name_len].copy_from_slice(evil_lfh);
    std::fs::write(&zip_path, &raw).unwrap();

    let extract_dir = dir.join("extract");
    std::fs::create_dir_all(&extract_dir).unwrap();
    extract_zip_pure_rust(&zip_path, &extract_dir).unwrap();
    assert!(
        !dir.join("pwned_lfh.txt!").exists(),
        "LFH-renamed traversal path must never be written"
    );
    assert_eq!(
        std::fs::read(extract_dir.join(cd_name)).unwrap(),
        b"payload"
    );
}

#[test]
fn non_would_block_spawn_failure_emits_tagged_error_while_would_block_is_silent() {
    let cfg = UpdaterConfig {
        current_version: "0.0.4".into(),
        latest_json_url: String::new(),
        github_api_latest_url: String::new(),
        updates_root: None,
        install_target: InstallTargetKind::Unsupported {
            reason: "test".into(),
        },
        platform_target: None,
        allow_loopback_http: false,
        manifest_keys: Vec::new(),
    };
    let (handle, mut rx) = UpdaterHandle::new(cfg);

    // 1. WouldBlock returns None, releases busy slot, and emits nothing.
    let would_block = handle.start_job_with_spawner(
        UpdaterState::Checking { manual: true },
        super::UpdaterErrorKind::SpawnCheckThread,
        None,
        true,
        |_, _, _| unreachable!(),
        |_| Err(std::io::Error::new(std::io::ErrorKind::WouldBlock, "busy")),
    );
    assert_eq!(would_block, None);
    assert!(!handle.is_busy());
    assert!(rx.try_recv().is_err());

    // 2. Non-WouldBlock OS spawn error returns Some(job_id), releases busy slot, and emits
    //    a matching StateChanged { job_id, state: Error { SpawnCheckThread, .. } } so callers
    //    fencing on job_id never swallow the spawn failure.
    let failed_job = handle
        .start_job_with_spawner(
            UpdaterState::Checking { manual: true },
            super::UpdaterErrorKind::SpawnCheckThread,
            None,
            true,
            |_, _, _| unreachable!(),
            |_| Err(std::io::Error::other("os thread exhaustion")),
        )
        .expect("non-WouldBlock spawn failure must return assigned job_id");
    assert!(!handle.is_busy());
    let event = rx.try_recv().expect("spawn failure event emitted");
    assert!(matches!(
        event,
        UpdaterEvent::StateChanged {
            job_id,
            state: UpdaterState::Error {
                kind: super::UpdaterErrorKind::SpawnCheckThread,
                ref message,
                retry_info: None,
                manual: true,
            },
        } if job_id == failed_job && message.contains("os thread exhaustion")
    ));
    assert!(rx.try_recv().is_err());
}

#[test]
fn direct_download_rejects_noncanonical_release_versions_before_staging() {
    let dir = TestDir::new("updater-version-path");
    let updates_root = dir.join("updates");
    let info = super::ReleaseUpdateInfo {
        version: "1/../../outside".into(),
        tag: "v0.0.5".into(),
        html_url: "https://github.com/Alpenl/iris/releases/tag/v0.0.5".into(),
        notes: String::new(),
        published_at: None,
        asset: None,
        delta: None,
    };
    let asset = super::ReleaseAssetSpec {
        name: "Iris-0.0.5-macos-arm64.zip".into(),
        url: "http://127.0.0.1:1/unreachable.zip".into(),
        sha256: "a".repeat(64),
        size: Some(1),
        kind: TargetAssetKind::MacAppZip,
    };
    let err = download_and_stage_update(
        &updates_root,
        &info,
        &asset,
        true,
        &iris_base::rt::CancelToken::new(),
        &mut |_, _| {},
    )
    .expect_err("noncanonical release version must be rejected before filesystem staging");
    assert!(err.to_string().contains("canonical semver"));
    assert!(!dir.join("outside").exists());
    assert!(!updates_root.exists());
}

#[test]
fn updater_handle_recovers_after_worker_panic_and_respawns_after_shutdown() {
    let _serial = APP_UPDATER_TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    wait_for_app_updater_idle();

    let dir = TestDir::new("updater-panic-shutdown");
    let target_app = dir.join("Iris.app");
    let cfg = UpdaterConfig {
        current_version: "0.0.4".into(),
        latest_json_url: String::new(),
        github_api_latest_url: String::new(),
        updates_root: Some(dir.join("updates")),
        install_target: InstallTargetKind::MacAppBundle {
            app_bundle: target_app,
        },
        platform_target: Some(PlatformTarget::MacosArm64),
        allow_loopback_http: true,
        manifest_keys: Vec::new(),
    };
    let (handle, mut rx) = UpdaterHandle::new(cfg);

    // 1. Worker panic must clear `active` via Drop guard instead of deadlocking future jobs.
    let job1 = handle
        .start_job_with_spawner(
            UpdaterState::Checking { manual: true },
            super::UpdaterErrorKind::SpawnCheckThread,
            None,
            true,
            |_, _, _| panic!("simulated worker panic"),
            |task| {
                Ok(Some(iris_base::rt::spawn_thread(
                    iris_base::rt::ThreadRole::AppUpdater,
                    task,
                )?))
            },
        )
        .expect("panicking job should start");
    let deadline = Instant::now() + Duration::from_secs(5);
    while handle.is_busy() {
        assert!(
            Instant::now() < deadline,
            "panic must release busy slot promptly"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(!handle.is_busy());
    // Drain initial Checking event from job1.
    assert!(matches!(
        rx.try_recv(),
        Ok(UpdaterEvent::StateChanged { job_id, .. }) if job_id == job1
    ));

    // 2. Subsequent job starts cleanly, and immediate shutdown -> respawn never hits WouldBlock.
    let (entered_tx, entered_rx) = std::sync::mpsc::channel::<()>();
    let job2 = handle
        .start_job_with_spawner(
            UpdaterState::Checking { manual: true },
            super::UpdaterErrorKind::SpawnCheckThread,
            None,
            true,
            move |_, cancel, _| {
                let _ = entered_tx.send(());
                let _ = cancel.sleep_until(iris_base::rt::Deadline::after(Duration::from_secs(5)));
                UpdaterState::Idle
            },
            |task| {
                Ok(Some(iris_base::rt::spawn_thread(
                    iris_base::rt::ThreadRole::AppUpdater,
                    task,
                )?))
            },
        )
        .expect("second job after panic must start");
    assert_ne!(job1, job2);
    entered_rx.recv_timeout(Duration::from_secs(5)).unwrap();

    handle.shutdown();
    assert!(!handle.is_busy());
    assert_eq!(
        iris_base::rt::live_threads(iris_base::rt::ThreadRole::AppUpdater),
        0
    );

    // 3. Immediate download with missing asset on a valid install target yields non-contradictory
    //    `ReplacementCapability::Manual(FallbackReason::NoPlatformAsset)`.
    let missing_asset_info = super::ReleaseUpdateInfo {
        version: "0.0.5".into(),
        tag: "v0.0.5".into(),
        html_url: "https://github.com/Alpenl/iris/releases/tag/v0.0.5".into(),
        notes: String::new(),
        published_at: None,
        asset: None,
        delta: None,
    };
    let job3 = handle
        .start_download(missing_asset_info)
        .expect("immediate respawn right after shutdown must not hit WouldBlock");
    assert!(job3 > job2);
    let state = wait_for_terminal_state(&mut rx);
    assert!(matches!(
        state,
        UpdaterState::Available {
            replacement: super::ReplacementCapability::Manual(
                super::FallbackReason::NoPlatformAsset
            ),
            ..
        }
    ));
    handle.shutdown();
}
