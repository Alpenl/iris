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
    inspect_exe_install_target, preflight_zip_entries,
};
use super::manifest::{
    LatestManifestAsset, LatestManifestDoc, PlatformTarget, parse_trusted_update_url,
    select_asset_for_target,
};
use super::{
    MANIFEST_SIGNATURE_CONTEXT, SemVer, TargetAssetKind, UpdaterConfig, UpdaterEvent,
    UpdaterHandle, UpdaterState, is_safe_single_filename, parse_public_keys, parse_semver,
    verify_manifest_signature,
};

#[cfg(any(target_os = "macos", windows))]
mod handoff;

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
    super::delta::hex_encode(digest(&SHA256, bytes).as_ref())
}

enum ZipItem<'a> {
    File(&'a str, &'a [u8]),
    Link(&'a str, &'a str),
}

fn build_zip_bytes(method: zip::CompressionMethod, entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut buf = std::io::Cursor::new(Vec::new());
    {
        let mut w = zip::ZipWriter::new(&mut buf);
        let opts = SimpleFileOptions::default().compression_method(method);
        for &(name, body) in entries {
            w.start_file(name, opts).unwrap();
            w.write_all(body).unwrap();
        }
        w.finish().unwrap();
    }
    buf.into_inner()
}

fn write_test_zip(path: &std::path::Path, items: &[ZipItem<'_>]) {
    let mut w = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
    let opts = SimpleFileOptions::default();
    for item in items {
        match *item {
            ZipItem::File(name, body) => {
                w.start_file(name, opts).unwrap();
                w.write_all(body).unwrap();
            }
            ZipItem::Link(name, target) => w.add_symlink(name, target, opts).unwrap(),
        }
    }
    w.finish().unwrap();
}

struct LoopbackServer {
    addr: std::net::SocketAddr,
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl LoopbackServer {
    fn start(listener: TcpListener, routes: Vec<(String, Vec<u8>)>) -> Self {
        let addr = listener.local_addr().unwrap();
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = stop.clone();
        let handle = std::thread::spawn(move || {
            while let Ok((mut stream, _)) = listener.accept() {
                if flag.load(std::sync::atomic::Ordering::Acquire) {
                    break;
                }
                let _ = stream.set_read_timeout(Some(Duration::from_secs(15)));
                let mut req_buf = [0u8; 2048];
                let n = stream.read(&mut req_buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&req_buf[..n]);
                let path = req.split_whitespace().nth(1).unwrap_or("");
                let hit = routes.iter().find(|(r, _)| {
                    if r.ends_with('/') {
                        path.starts_with(r.as_str())
                    } else {
                        path == r
                    }
                });
                let (status, body): (&str, &[u8]) = match hit {
                    Some((_, b)) => ("200 OK", b),
                    None => ("404 Not Found", b"not found"),
                };
                let head = format!(
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream
                    .write_all(head.as_bytes())
                    .and_then(|()| stream.write_all(body));
            }
        });
        Self {
            addr,
            stop,
            handle: Some(handle),
        }
    }
}

impl Drop for LoopbackServer {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Release);
        let _ = std::net::TcpStream::connect(self.addr);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

#[cfg(not(windows))]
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

    handoff::build_probe(src_root, &macos_dir.join("iris"), "0.0.5");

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

#[cfg(not(any(target_os = "macos", windows)))]
fn build_mock_mac_zip(_dir: &TestDir) -> Vec<u8> {
    build_zip_bytes(
        zip::CompressionMethod::Deflated,
        &[
            (
                "Iris.app/Contents/MacOS/iris",
                &[0xCF, 0xFA, 0xED, 0xFE, 0x0C, 0x00, 0x00, 0x01],
            ),
            ("Iris.app/Contents/Info.plist", MOCK_INFO_PLIST.as_bytes()),
        ],
    )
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
    for (url, loop_ok, expected) in [
        (
            "https://github.com/Alpenl/iris/releases/latest/download/latest.json",
            false,
            true,
        ),
        ("http://github.com/Alpenl/iris", false, false),
        ("https://evil.example.com/latest.json", false, false),
        ("http://127.0.0.1:18080/latest.json", false, false),
        ("http://127.0.0.1:18080/latest.json", true, true),
        (
            "https://user:pass@github.com/Alpenl/iris/releases/latest/download/latest.json",
            false,
            false,
        ),
        ("http://user@127.0.0.1:18080/latest.json", true, false),
    ] {
        assert_eq!(
            parse_trusted_update_url(url, loop_ok).is_ok(),
            expected,
            "{url}"
        );
    }

    let make_asset = |(name, ch, size): (&str, &str, u64)| LatestManifestAsset {
        name: name.into(),
        url: format!("https://github.com/Alpenl/iris/releases/download/v0.0.7/{name}"),
        sha256: ch.repeat(64),
        size: Some(size),
    };
    let mut assets: Vec<_> = [
        ("Iris-0.0.7-macos-arm64.dmg", "9", 350),
        ("Iris-0.0.7-macos-arm64.zip", "1", 300),
        ("Iris-0.0.7-macos-x86_64.dmg", "8", 390),
        ("Iris-0.0.7-macos-x86_64.zip", "2", 335),
        ("Iris-0.0.7-windows-x86_64-setup.exe", "3", 250),
    ]
    .into_iter()
    .map(make_asset)
    .collect();

    let mac_target = InstallTargetKind::MacAppBundle {
        app_bundle: PathBuf::from("/Applications/Iris.app"),
    };
    let win_inno_target = InstallTargetKind::WindowsInnoInstaller {
        app_dir: PathBuf::from(r"C:\Users\u\AppData\Local\Programs\Iris"),
        exe_path: PathBuf::from(r"C:\Users\u\AppData\Local\Programs\Iris\iris.exe"),
    };
    let win_port_target = InstallTargetKind::WindowsPortableDir {
        app_dir: PathBuf::from(r"D:\Tools\Iris"),
        exe_path: PathBuf::from(r"D:\Tools\Iris\iris.exe"),
    };

    for (plat, tgt, name, kind, ch) in [
        (
            PlatformTarget::MacosArm64,
            &mac_target,
            "Iris-0.0.7-macos-arm64.zip",
            TargetAssetKind::MacAppZip,
            "1",
        ),
        (
            PlatformTarget::MacosX86_64,
            &mac_target,
            "Iris-0.0.7-macos-x86_64.zip",
            TargetAssetKind::MacAppZip,
            "2",
        ),
        (
            PlatformTarget::WindowsX86_64,
            &win_inno_target,
            "Iris-0.0.7-windows-x86_64-setup.exe",
            TargetAssetKind::WindowsSetupExe,
            "3",
        ),
    ] {
        let hit = select_asset_for_target("0.0.7", plat, tgt, &assets).unwrap();
        assert_eq!(
            (hit.name.as_str(), hit.kind, hit.sha256),
            (name, kind, ch.repeat(64))
        );
    }

    assert!(
        select_asset_for_target(
            "0.0.7",
            PlatformTarget::WindowsX86_64,
            &win_port_target,
            &assets
        )
        .is_none()
    );
    assets.push(make_asset(("Iris-0.0.7-windows-x86_64.zip", "6", 370)));
    let win_port = select_asset_for_target(
        "0.0.7",
        PlatformTarget::WindowsX86_64,
        &win_port_target,
        &assets,
    )
    .unwrap();
    assert_eq!(
        (win_port.name.as_str(), win_port.kind, win_port.sha256),
        (
            "Iris-0.0.7-windows-x86_64.zip",
            TargetAssetKind::WindowsPortableZip,
            "6".repeat(64)
        )
    );

    let non_canonical = [make_asset(("Iris-0.0.7-macos-arm64-release.zip", "4", 305))];
    assert!(
        select_asset_for_target(
            "0.0.7",
            PlatformTarget::MacosArm64,
            &mac_target,
            &non_canonical
        )
        .is_none()
    );
}

#[test]
fn zip_extractor_blocks_path_traversal_and_detects_install_target() {
    let dir = TestDir::new("updater-zip-guard");
    let bad_zip_path = dir.join("bad.zip");
    write_test_zip(&bad_zip_path, &[ZipItem::File("../escape.txt", b"nope")]);
    let out_dir = dir.join("out");
    std::fs::create_dir_all(&out_dir).unwrap();
    assert!(extract_zip_pure_rust(&bad_zip_path, &out_dir).is_err());
    assert!(!dir.join("escape.txt").exists());

    assert_eq!(
        iris_base::fs_util::enclosing_macos_app_bundle(std::path::Path::new(
            "/Applications/Iris.app/Contents/MacOS/iris"
        )),
        Some(std::path::Path::new("/Applications/Iris.app"))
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
    std::fs::write(updates_root.join("swap.log"), b"audit").unwrap();
    std::fs::write(updates_root.join(".iris-updater-42-deadbeef.exe"), b"MZ").unwrap();

    cleanup_stale_updates(&updates_root, "0.0.4");

    assert!(!updates_root.join("v0.0.3").exists());
    assert!(!updates_root.join("v0.0.4").exists());
    assert!(!updates_root.join(".iris-updater-42-deadbeef.exe").exists());
    assert!(updates_root.join("v0.0.5/Iris.zip.part").exists());
    assert!(updates_root.join("unrelated.part").exists());
    assert!(updates_root.join("swap.log").exists());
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

fn check_then_stage(
    handle: &UpdaterHandle,
    rx: &mut UnboundedReceiver<UpdaterEvent>,
) -> UpdaterState {
    let check_id = handle.start_check(true).expect("start release check");
    match wait_for_terminal_state(rx) {
        UpdaterState::Available { info, replacement } if replacement.can_replace_in_place() => {
            assert!(info.asset.is_some(), "only signed assets can be staged");
            let download_id = handle.start_download(info, false).expect("start download");
            assert!(download_id > check_id);
            wait_for_terminal_state(rx)
        }
        state => state,
    }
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

// A simulated archive can prove staging on other hosts, but never a native launch.
#[test]
fn outcome_handoff_signed_update_restarts_in_place_and_rechecks() {
    let _serial = APP_UPDATER_TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    wait_for_app_updater_idle();
    let dir = TestDir::new("updater-loopback-e2e");
    #[cfg(not(windows))]
    let zip_bytes = build_mock_mac_zip(&dir);
    #[cfg(windows)]
    let zip_bytes = handoff::build_windows_zip(&dir);
    let platform = crate::current_platform_target().unwrap_or(PlatformTarget::MacosArm64);
    let asset_name = format!("Iris-0.0.5-{}.zip", platform.slug());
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
                name: asset_name.clone(),
                url: format!("{base}/download/{asset_name}"),
                sha256: sha256.into(),
                size: Some(zip_bytes.len() as u64),
            }],
            deltas: Vec::new(),
        })
        .unwrap()
    };
    let good_json = manifest_with_sha(&valid_sha);
    let tampered_json = manifest_with_sha(&"f".repeat(64));
    let api_stub = serde_json::json!({
        "tag_name": "v0.0.5", "html_url": format!("{base}/releases/v0.0.5"),
        "draft": false, "prerelease": false
    });
    let api_signed = serde_json::json!({
        "tag_name": "v0.0.5", "html_url": format!("{base}/releases/v0.0.5"),
        "draft": false, "prerelease": false,
        "assets": [
            {"name": "latest.json", "browser_download_url": format!("{base}/latest.json")},
            {"name": "latest.json.sig", "browser_download_url": format!("{base}/latest.json.sig")}
        ]
    });
    let routes: Vec<(String, Vec<u8>)> = vec![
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
        ("/api/latest".into(), serde_json::to_vec(&api_stub).unwrap()),
        (
            "/api/signed-latest".into(),
            serde_json::to_vec(&api_signed).unwrap(),
        ),
    ];

    let _server = LoopbackServer::start(listener, routes);

    let target_app = dir
        .join("test install")
        .join(if cfg!(windows) { "Iris" } else { "Iris.app" });
    let relative_exe = if cfg!(windows) {
        "iris.exe"
    } else {
        "Contents/MacOS/iris"
    };
    let exe = target_app.join(relative_exe);
    std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
    #[cfg(any(target_os = "macos", windows))]
    handoff::build_probe(&dir, &exe, "0.0.4");
    #[cfg(not(any(target_os = "macos", windows)))]
    std::fs::write(&exe, b"old-bin").unwrap();
    let config = |manifest: &str, updates: &str| UpdaterConfig {
        current_version: "0.0.4".into(),
        latest_json_url: format!("{base}/{manifest}"),
        github_api_latest_url: format!("{base}/api/latest"),
        updates_root: Some(dir.join(updates)),
        install_target: if cfg!(windows) {
            InstallTargetKind::WindowsPortableDir {
                app_dir: target_app.clone(),
                exe_path: exe.clone(),
            }
        } else {
            InstallTargetKind::MacAppBundle {
                app_bundle: target_app.clone(),
            }
        },
        platform_target: Some(platform),
        allow_loopback_http: true,
        manifest_keys: vec![public_key(&key)],
    };
    let run = |config: UpdaterConfig| {
        wait_for_app_updater_idle();
        let (handle, mut rx) = UpdaterHandle::new(config);
        let state = check_then_stage(&handle, &mut rx);
        wait_for_app_updater_idle();
        state
    };

    // 1. Signed `latest.json` -> streaming download -> SHA-256 verified -> extracted application.
    let UpdaterState::ReadyToRestart { info, staged, .. } = run(config("latest.json", "ok")) else {
        panic!("signed manifest must stage the update");
    };
    assert_eq!(info.version, "0.0.5");
    assert!(staged.payload_path.join(relative_exe).is_file());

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
    let staged = {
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
        recovered
    };

    #[cfg(any(target_os = "macos", windows))]
    {
        let mut next = config("latest.json", "ok");
        next.current_version = handoff::install_and_restart(&dir, &exe, &staged);
        assert_eq!(inspect_exe_install_target(&exe), next.install_target);
        assert_eq!(
            run(next),
            UpdaterState::UpToDate {
                current_version: "0.0.5".into(),
                manual: true
            },
        );
        assert!(!staged.staging_dir.exists());
    }
}

#[cfg(unix)]
struct ChildGuard(std::process::Child);

#[cfg(unix)]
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
    let (target, stage) = (dir.join("Iris.app"), dir.join("updates/v1"));
    let payload = stage.join("extracted/Iris.app");
    std::fs::create_dir_all(&target).unwrap();
    std::fs::create_dir_all(&payload).unwrap();
    for (p, v) in [
        (target.join("sentinel"), "old"),
        (payload.join("sentinel"), "new"),
        (stage.join("ready.json"), "ready"),
    ] {
        std::fs::write(p, v).unwrap();
    }
    let child = ChildGuard(
        std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap(),
    );
    let output = super::apply::macos_swap_command(
        child.0.id(),
        &target,
        &payload,
        &stage,
        false,
        3,
        &"a".repeat(64),
        super::apply::MACOS_DEFAULT_SIGNING_REQUIREMENT,
    )
    .output()
    .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(2), "{stderr}");
    for s in [
        &child.0.id().to_string(),
        "0.3 seconds",
        &stage.to_string_lossy(),
    ] {
        assert!(stderr.contains(s), "{stderr}");
    }
    for (p, v) in [
        (target.join("sentinel"), "old"),
        (payload.join("sentinel"), "new"),
        (stage.join("ready.json"), "ready"),
    ] {
        assert_eq!(std::fs::read_to_string(p).unwrap(), v);
    }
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
        &"a".repeat(64),
        super::apply::MACOS_DEFAULT_SIGNING_REQUIREMENT,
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

    let (handle, mut rx) = UpdaterHandle::new(UpdaterConfig {
        latest_json_url: format!("http://{addr}/hang"),
        allow_loopback_http: true,
        ..stub_unsupported_cfg("0.0.4")
    });
    let job1 = handle.start_check(true).expect("job 1 started");
    accepted_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("worker connected");
    assert!(matches!(
        rx.try_recv(),
        Ok(UpdaterEvent::StateChanged { job_id, state: UpdaterState::Checking { manual: true } }) if job_id == job1
    ));

    handle.shutdown();
    if let Some(job2) = handle.start_check(true) {
        assert!(job2 > job1);
        handle.shutdown();
    } else {
        assert!(!handle.is_busy() && rx.try_recv().is_err());
    }
    let _ = release_tx.send(());
    let _ = server.join();
    wait_for_app_updater_idle();
}

fn push_ctrl_rec(ctrl: &mut Vec<u8>, extra_len: u32, add_len: u32, seek: i64) {
    ctrl.extend_from_slice(&extra_len.to_le_bytes());
    ctrl.extend_from_slice(&add_len.to_le_bytes());
    ctrl.extend_from_slice(&seek.to_le_bytes());
}

#[test]
fn binary_patch_applies_exact_roundtrip_and_rejects_corrupt_streams() {
    use super::apply_binary_patch;

    let old = b"MZ-HEADER-0123456789-OLD-PAYLOAD-ABCDEF";
    let (mut ctrl, mut diff, mut extra) = (Vec::new(), Vec::new(), Vec::new());

    extra.extend_from_slice(b"NEW");
    push_ctrl_rec(&mut ctrl, 3, 10, 10);
    diff.extend_from_slice(&[1u8; 10]);

    push_ctrl_rec(&mut ctrl, 0, 10, -20);
    diff.extend_from_slice(&[0u8; 10]);

    extra.extend_from_slice(b"-END");
    push_ctrl_rec(&mut ctrl, 4, 0, 0);

    let expected = b"NEW123456789:MZ-HEADER--END";
    let patched = apply_binary_patch(old, &ctrl, &diff, &extra, expected.len()).unwrap();
    assert_eq!(patched.as_slice(), expected);

    assert!(apply_binary_patch(old, &[0u8; 7], &diff, &extra, expected.len()).is_err());
    assert!(apply_binary_patch(old, &ctrl, &diff[..5], &extra, expected.len()).is_err());
    assert!(apply_binary_patch(old, &ctrl, &diff, &extra[..2], expected.len()).is_err());
    assert!(apply_binary_patch(old, &ctrl, &diff, &extra, expected.len() + 1).is_err());

    let mut bad_seek = Vec::new();
    push_ctrl_rec(&mut bad_seek, 0, 4, -5);
    assert!(apply_binary_patch(old, &bad_seek, &[0u8; 4], &[], 4).is_err());
}

#[test]
fn delta_selection_enforces_version_platform_inno_compat_and_size_savings() {
    use super::manifest::LatestManifestDelta;
    use super::{DeltaTargetKind, ReleaseAssetSpec, select_delta_for_target};

    let dir = TestDir::new("delta-select");
    let full = |name: &str, ch: &str, size: u64, kind| ReleaseAssetSpec {
        name: name.into(),
        url: format!("https://github.com/Alpenl/iris/releases/download/v0.0.18/{name}"),
        sha256: ch.repeat(64),
        size: Some(size),
        kind,
    };
    let full_mac = full(
        "Iris-0.0.18-macos-arm64.zip",
        "a",
        30_000_000,
        TargetAssetKind::MacAppZip,
    );
    let full_win = full(
        "Iris-0.0.18-windows-x86_64-setup.exe",
        "b",
        25_000_000,
        TargetAssetKind::WindowsSetupExe,
    );
    let make_delta = |plat: &str, kind, inno, size, full_sz, s1: &str, s2: &str| {
        LatestManifestDelta {
            from_version: "0.0.17".into(),
            platform: plat.into(),
            target_kind: kind,
            inno_compatible: inno,
            name: format!("Iris-0.0.17-to-0.0.18-{plat}.delta.zip"),
            url: format!(
                "https://github.com/Alpenl/iris/releases/download/v0.0.18/Iris-0.0.17-to-0.0.18-{plat}.delta.zip"
            ),
            sha256: s1.repeat(64),
            size,
            full_size: Some(full_sz),
            target_tree_sha256: s2.repeat(64),
        }
    };
    let deltas = vec![
        make_delta(
            "macos-arm64",
            DeltaTargetKind::MacAppZip,
            false,
            4_200_000,
            30_000_000,
            "1",
            "2",
        ),
        make_delta(
            "windows-x86_64",
            DeltaTargetKind::WindowsDir,
            true,
            3_900_000,
            25_000_000,
            "3",
            "4",
        ),
    ];

    let mac_tgt = InstallTargetKind::MacAppBundle {
        app_bundle: dir.join("Iris.app"),
    };
    let inno_tgt = InstallTargetKind::WindowsInnoInstaller {
        app_dir: dir.to_path_buf(),
        exe_path: dir.join("iris.exe"),
    };
    let port_tgt = InstallTargetKind::WindowsPortableDir {
        app_dir: dir.to_path_buf(),
        exe_path: dir.join("iris.exe"),
    };

    assert!(
        select_delta_for_target(
            "0.0.17",
            PlatformTarget::MacosArm64,
            &mac_tgt,
            &full_mac,
            &deltas
        )
        .is_some()
    );
    assert!(
        select_delta_for_target(
            "0.0.16",
            PlatformTarget::MacosArm64,
            &mac_tgt,
            &full_mac,
            &deltas
        )
        .is_none()
    );
    assert!(
        select_delta_for_target(
            "0.0.17",
            PlatformTarget::WindowsX86_64,
            &inno_tgt,
            &full_win,
            &deltas
        )
        .is_some()
    );

    let mut non_inno = deltas.clone();
    non_inno[1].inno_compatible = false;
    assert!(
        select_delta_for_target(
            "0.0.17",
            PlatformTarget::WindowsX86_64,
            &inno_tgt,
            &full_win,
            &non_inno
        )
        .is_none()
    );
    assert!(
        select_delta_for_target(
            "0.0.17",
            PlatformTarget::WindowsX86_64,
            &port_tgt,
            &full_win,
            &non_inno
        )
        .is_some()
    );

    let mut oversized = deltas;
    oversized[0].size = 30_000_000;
    assert!(
        select_delta_for_target(
            "0.0.17",
            PlatformTarget::MacosArm64,
            &mac_tgt,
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
    let full_zip_bytes = build_zip_bytes(
        zip::CompressionMethod::Stored,
        &[
            ("Iris/iris.exe", &new_exe),
            ("Iris/libmpv-2.dll", &unchanged_dll),
            ("Iris/compliance/notice.txt", new_notice),
        ],
    );

    // Build delta ZIP (v0.0.17 -> v0.0.18): copy libmpv-2.dll, patch iris.exe, replace notice.txt, delete obsolete.dll.
    let diff_bytes: Vec<u8> = old_exe
        .iter()
        .zip(new_exe.iter())
        .map(|(&o, &n)| n.wrapping_sub(o))
        .collect();
    let extra_bytes = &new_exe[old_exe.len()..];
    let mut ctrl_bytes = Vec::new();
    push_ctrl_rec(&mut ctrl_bytes, 0, old_exe.len() as u32, 0);
    push_ctrl_rec(&mut ctrl_bytes, extra_bytes.len() as u32, 0, 0);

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
    let delta_doc_raw = serde_json::to_vec(&delta_doc).unwrap();
    let delta_zip_bytes = build_zip_bytes(
        zip::CompressionMethod::Deflated,
        &[
            ("delta-manifest.json", &delta_doc_raw),
            ("patches/0.ctrl", &ctrl_bytes),
            ("patches/0.diff", &diff_bytes),
            ("patches/0.extra", extra_bytes),
            ("blobs/0", new_notice),
        ],
    );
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

    let _server = LoopbackServer::start(listener, routes);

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
    let UpdaterState::ReadyToRestart { staged, .. } = check_then_stage(&handle, &mut rx) else {
        panic!("expected ReadyToRestart from delta");
    };
    assert!(staged.used_delta && staged.kind == TargetAssetKind::WindowsDirDelta);
    assert_eq!(staged.deleted_rel_paths, ["obsolete.dll"]);
    for (rel, expected) in [
        ("iris.exe", new_exe.as_slice()),
        ("libmpv-2.dll", &unchanged_dll),
        ("compliance/notice.txt", new_notice),
    ] {
        assert_eq!(
            std::fs::read(staged.payload_path.join(rel)).unwrap(),
            expected
        );
    }
    assert_eq!(
        std::fs::read_to_string(staged.staging_dir.join("delete-list.txt"))
            .unwrap()
            .trim(),
        "obsolete.dll"
    );
    wait_for_app_updater_idle();

    // Subtest B: Tamper local installed base file -> delta fails SHA-256 and automatically falls back to full ZIP!
    std::fs::write(installed_dir.join("libmpv-2.dll"), b"tampered-by-user").unwrap();
    let (handle2, mut rx2) = UpdaterHandle::new(UpdaterConfig {
        updates_root: Some(dir.join("updates-fallback")),
        ..cfg
    });
    let UpdaterState::ReadyToRestart { staged: fb, .. } = check_then_stage(&handle2, &mut rx2)
    else {
        panic!("expected automatic fallback to ReadyToRestart");
    };
    assert!(!fb.used_delta && fb.kind == TargetAssetKind::WindowsPortableZip);
    assert_eq!(
        std::fs::read(fb.payload_path.join("iris.exe")).unwrap(),
        new_exe
    );
    assert_eq!(
        std::fs::read(fb.payload_path.join("libmpv-2.dll")).unwrap(),
        unchanged_dll
    );
    wait_for_app_updater_idle();
}

fn stub_info(version: &str) -> super::ReleaseUpdateInfo {
    super::ReleaseUpdateInfo {
        version: version.into(),
        tag: format!("v{version}"),
        html_url: String::new(),
        notes: String::new(),
        published_at: None,
        asset: None,
        delta: None,
    }
}

fn stub_unsupported_cfg(version: &str) -> UpdaterConfig {
    UpdaterConfig {
        current_version: version.into(),
        latest_json_url: String::new(),
        github_api_latest_url: String::new(),
        updates_root: None,
        install_target: InstallTargetKind::Unsupported {
            reason: crate::FallbackReason::UnsupportedPlatform,
        },
        platform_target: None,
        allow_loopback_http: false,
        manifest_keys: Vec::new(),
    }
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
        let raw = serde_json::to_vec(doc).unwrap();
        let mut items = vec![ZipItem::File("delta-manifest.json", &raw)];
        if let Some((bname, data)) = blob {
            items.push(ZipItem::File(bname, data));
        }
        write_test_zip(&path, &items);
        path
    };
    fn expect(tree: &str) -> DeltaReconstructExpectation<'_> {
        DeltaReconstructExpectation {
            from_version: "0.0.17",
            to_version: "0.0.18",
            platform: "windows-x86_64",
            root_dir: "Iris",
            target_tree_sha256: tree,
        }
    }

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
        reconstruct_from_delta_zip(&z1, &base_dir, &dir.join("out1"), &expect(&"0".repeat(64)))
            .is_err()
    );

    // 2. Deleting reserved Inno uninstaller rejected even with valid tree hash.
    let del_unins_doc = DeltaManifestDoc {
        entries: vec![DeltaEntry::Copy {
            path: "ok.bin".into(),
            sha256: hex_sha256(payload),
            size: payload.len() as u64,
            mode: None,
        }],
        deleted: vec!["unins000.exe".into()],
        ..bad_entry_doc
    };
    let tree = compute_canonical_tree_sha256(&del_unins_doc).unwrap();
    let z2 = make_zip("bad2.zip", &del_unins_doc, None);
    assert!(reconstruct_from_delta_zip(&z2, &base_dir, &dir.join("out2"), &expect(&tree)).is_err());

    // 3. Wrong target_tree_sha256 rejected fail-closed.
    let good_doc = DeltaManifestDoc {
        deleted: Vec::new(),
        ..del_unins_doc
    };
    let z3 = make_zip("bad3.zip", &good_doc, None);
    assert!(
        reconstruct_from_delta_zip(&z3, &base_dir, &dir.join("out3"), &expect(&"f".repeat(64)))
            .is_err()
    );
}

#[test]
fn macos_swap_script_includes_icon_cache_refresh_hooks() {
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
}

#[cfg(target_os = "macos")]
#[test]
fn macos_delta_cache_revalidates_the_signed_resources() {
    use super::{DeltaTargetKind, ReleaseDeltaSpec};
    use iris_base::rt::CancelToken;

    let dir = TestDir::new("delta-signature");
    let stage = dir.join("v0.0.5");
    let payload = stage.join("extracted/Iris.app");
    sign_mock_mac_bundle(&payload);
    let tree_sha =
        super::delta::compute_dir_canonical_tree_sha256_with_symlinks(&payload, true).unwrap();
    let info = stub_info("0.0.5");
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
        target_tree_sha256: tree_sha,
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
fn outcome_handoff_macos_swap_rejects_resource_damage_after_staging() {
    let dir = TestDir::new("swap-codesign");
    let target = dir.join("Iris.app");
    let stage = dir.join("updates/v2");
    let payload = stage.join("extracted/Iris.app");
    let exe = target.join("Contents/MacOS/iris");
    std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
    handoff::build_probe(&dir, &exe, "0.0.4");
    let original = std::fs::read(&exe).unwrap();
    sign_mock_mac_bundle(&payload);
    let tree_sha =
        super::delta::compute_dir_canonical_tree_sha256_with_symlinks(&payload, true).unwrap();
    std::fs::write(payload.join("Contents/Resources/version"), "corrupt").unwrap();
    let report = dir.join("relaunched");
    let output = handoff::mac_swap(
        &target,
        &payload,
        &stage,
        Some(&report),
        &tree_sha,
        super::apply::MACOS_DEFAULT_SIGNING_REQUIREMENT,
    );
    assert_eq!(output.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&output.stderr).contains("signature invalid"));
    assert!(!report.exists());
    assert_eq!(std::fs::read(&exe).unwrap(), original);
    assert_eq!(handoff::launch(&exe, &dir.join("after-failure")), "0.0.4");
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
    let tree_sha =
        super::delta::compute_dir_canonical_tree_sha256_with_symlinks(&payload, true).unwrap();

    let output = handoff::mac_swap(
        &target,
        &payload,
        &stage,
        None,
        &tree_sha,
        super::apply::MACOS_DEFAULT_SIGNING_REQUIREMENT,
    );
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
        .replace(
            "/usr/bin/codesign --verify --deep --strict -R \"=$SIGNING_REQ\"",
            "true",
        )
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
        let payload_sha =
            super::delta::compute_dir_canonical_tree_sha256_with_symlinks(&payload, true).unwrap();
        let output = Command::new("/bin/sh")
            .args(["-c", &script, "iris-swap-test", "999999999"])
            .arg(&target)
            .arg(&payload)
            .arg(&stage)
            .args([
                if relaunch { "open" } else { "none" },
                "3",
                &payload_sha,
                super::apply::MACOS_DEFAULT_SIGNING_REQUIREMENT,
            ])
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
            assert_eq!((backups.len(), version(&backups[0]).as_str()), (1, "old"));
            assert!(
                stderr.contains("Rollback incomplete")
                    && stderr.contains(&*backups[0].to_string_lossy())
            );
        } else {
            assert!(backups.is_empty());
        }
        if matches!(case, "replace" | "launch") {
            assert!(
                version(&target) == "old"
                    && version(&payload) == "new"
                    && stderr.contains("Rollback restored")
            );
        } else if case == "restore" {
            assert_eq!(version(&payload), "new");
        } else {
            assert_eq!(version(&target), "new");
        }
        if success {
            for rel in [
                "updates/v1",
                "updates/v0.9",
                "updates/old-package.zip.part",
                "updates/.old-swap.log",
            ] {
                assert!(!dir.join(rel).exists(), "{rel}");
            }
        } else if relaunch {
            assert!(stderr.contains("Update relaunch failed"));
        }
    }
}

#[test]
fn macos_swap_script_enforces_safety_invariants() {
    let mac = super::apply::MACOS_SWAP_SCRIPT;
    let pos = |needle: &str| {
        mac.find(needle)
            .unwrap_or_else(|| panic!("missing: {needle}"))
    };
    let ditto_pos = pos("/usr/bin/ditto \"$STAGED_APP\" \"$STAGE_LOCAL\"");
    let cp_pos = pos("cp -Rp \"$STAGED_APP\" \"$STAGE_LOCAL\"");
    let exec_check_pos = pos("[ -x \"$STAGE_LOCAL/Contents/MacOS/iris\" ]");
    let signature_check_pos =
        pos("/usr/bin/codesign --verify --deep --strict -R \"=$SIGNING_REQ\" \"$STAGE_LOCAL\"");
    let sha_check_pos = pos("verify_payload_tree_sha256 \"$STAGE_LOCAL\" \"$PAYLOAD_SHA256\"");
    let backup_move_pos = pos("mv \"$TARGET_APP\" \"$BACKUP_APP\"");
    let swap_move_pos = pos("if mv \"$STAGE_LOCAL\" \"$TARGET_APP\"");

    assert!(mac[..ditto_pos].contains("rm -rf \"$STAGE_LOCAL\" && "));
    assert!(mac[ditto_pos..cp_pos].contains("rm -rf \"$STAGE_LOCAL\""));
    assert!(
        cp_pos < exec_check_pos
            && exec_check_pos < signature_check_pos
            && signature_check_pos < sha_check_pos
            && sha_check_pos < backup_move_pos
    );
    assert!(
        mac[backup_move_pos..swap_move_pos].contains("rollback")
            && mac.contains("mv \"$STAGE_LOCAL\" \"$STAGED_APP\"")
    );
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

    let output = super::apply::macos_swap_command(
        999_999_999,
        &target,
        &payload,
        &stage,
        false,
        3,
        &"a".repeat(64),
        super::apply::MACOS_DEFAULT_SIGNING_REQUIREMENT,
    )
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
    for (name, items) in [
        (
            "escape-link.zip",
            &[ZipItem::Link("Iris.app/link", "../../etc/passwd")][..],
        ),
        (
            "ancestor-link.zip",
            &[
                ZipItem::Link("Iris.app/a/b", ".."),
                ZipItem::File("Iris.app/a/b/evil.txt", b"evil"),
            ],
        ),
        (
            "chain-link.zip",
            &[
                ZipItem::Link("Iris.app/a/up", "../.."),
                ZipItem::Link("Iris.app/a/esc", "up/.."),
            ],
        ),
        (
            "dup.zip",
            &[
                ZipItem::File("Iris.app/file.txt", b"first"),
                ZipItem::File("Iris.app/./file.txt", b"second"),
            ],
        ),
    ] {
        let z = dir.join(name);
        write_test_zip(&z, items);
        let out = dir.join(format!("out-{name}"));
        std::fs::create_dir_all(&out).unwrap();
        assert!(preflight_zip_entries(&z, true).is_err(), "{name}");
        assert!(extract_zip_pure_rust(&z, &out).is_err(), "{name}");
        assert!(!out.join("Iris.app/a/evil.txt").exists());
    }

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
    let delta_doc_bytes = serde_json::to_vec(&delta_doc).unwrap();
    write_test_zip(
        &delta_zip,
        &[
            ZipItem::File("delta-manifest.json", &delta_doc_bytes),
            ZipItem::File("blobs/0", payload),
        ],
    );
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
    write_test_zip(
        &good_zip,
        &[
            ZipItem::Link(
                "Iris.app/Contents/Frameworks/F.framework/F",
                "Versions/Current/F",
            ),
            ZipItem::Link(
                "Iris.app/Contents/Frameworks/F.framework/Versions/Current",
                "A",
            ),
            ZipItem::File(
                "Iris.app/Contents/Frameworks/F.framework/Versions/A/F",
                b"dylib",
            ),
        ],
    );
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

    let info = stub_info("0.0.18");
    let delta = super::ReleaseDeltaSpec {
        from_version: "0.0.17".into(),
        platform: "windows-x86_64".into(),
        target_kind: super::DeltaTargetKind::WindowsDir,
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
    let cancel = iris_base::rt::CancelToken::new();
    let req = super::apply::DeltaStageRequest {
        updates_root: &updates_root,
        install_target: &target,
        current_version: "0.0.17",
        info: &info,
        delta: &delta,
        allow_loopback_http: true,
    };
    let staged = super::apply::download_and_stage_delta_update(&req, &cancel, &mut |_, _| {})
        .expect("valid cache with delete-list.txt should hit without network");
    assert_eq!(staged.deleted_rel_paths, ["obsolete.dll", "sub/old.txt"]);
    assert_eq!(
        std::fs::read_to_string(&list).unwrap(),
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
    let mut empty = staged.clone();
    empty.deleted_rel_paths.clear();
    assert!(empty.verify_for_handoff().is_ok());

    let helper_exe = dir.join("updates/.iris-updater-test.exe");
    for (update, expected) in [(&staged, "obsolete.dll\nsub/old.txt\n"), (&empty, "")] {
        let cmd = super::apply::windows_swap_command(
            &helper_exe,
            "dir_delta",
            &dir.join("app"),
            &dir.join("app/iris.exe"),
            update,
            0,
            1,
        )
        .unwrap();
        assert_eq!(cmd.get_program(), helper_exe.as_os_str());
        assert_eq!(
            cmd.get_args().collect::<Vec<_>>(),
            vec![std::ffi::OsStr::new(super::WINDOWS_SWAP_APPLY_ARG)]
        );
        let env: std::collections::BTreeMap<_, _> = cmd
            .get_envs()
            .map(|(k, v)| (k.to_str().unwrap(), v.unwrap().to_str().unwrap()))
            .collect();
        assert_eq!(env["IRIS_UPD_DELETE_BYTES"], expected.len().to_string());
        assert_eq!(
            env["IRIS_UPD_DELETE_SHA256"],
            hex_sha256(expected.as_bytes())
        );
    }

    std::fs::remove_file(&list).unwrap();
    assert!(super::apply::download_and_stage_delta_update(&req, &cancel, &mut |_, _| {}).is_err());
}

#[test]
fn preflight_rejects_case_colliding_entries_and_case_insensitive_symlink_chains() {
    let dir = TestDir::new("case-collision-and-chain");
    for (name, mac, items) in [
        (
            "case-chain.zip",
            true,
            &[
                ZipItem::Link("Iris.app/a/L1", "../.."),
                ZipItem::Link("Iris.app/a/L2", "l1/../victim.txt"),
            ][..],
        ),
        (
            "case-collide.zip",
            false,
            &[
                ZipItem::File("Iris/iris.exe", b"MZ1"),
                ZipItem::File("Iris/IRIS.EXE", b"MZ2"),
            ],
        ),
        (
            "case-anc.zip",
            true,
            &[
                ZipItem::Link("Iris.app/a/L1", ".."),
                ZipItem::File("Iris.app/a/l1/payload.txt", b"hi"),
            ],
        ),
    ] {
        let z = dir.join(name);
        write_test_zip(&z, items);
        assert!(preflight_zip_entries(&z, mac).is_err(), "{name}");
        assert!(extract_zip_pure_rust(&z, &dir.join(format!("out-{name}"))).is_err());
    }
}

#[test]
fn zip_path_validation_rejects_trailing_dot_space_and_colon_uninstaller_bypass() {
    for bad in [
        ".",
        "./.",
        "./",
        "unins000.exe.",
        "unins000.exe ",
        "unins000.exe::$DATA",
        "Iris/unins000.exe.",
        "Iris/sub /file.dll",
        "Iris/sub./file.dll",
        "C:iris.exe",
    ] {
        assert!(super::validate_relative_zip_path(bad).is_err(), "{bad:?}");
        assert!(
            super::delta::sanitize_delete_rel_path(bad).is_none(),
            "{bad:?}"
        );
    }
    assert!(super::validate_relative_zip_path("Iris.app/Contents/.hidden").is_ok());
    assert!(super::delta::sanitize_delete_rel_path("sub/old.dll").is_some());
    assert!(super::delta::sanitize_delete_rel_path("sub/old.dll\nother.dll").is_none());
    assert!(super::delta::sanitize_delete_rel_path("unins000.exe").is_none());
}

#[test]
fn macos_zip_staging_uses_pure_rust_extractor_and_ignores_lfh_path_divergence() {
    let dir = TestDir::new("lfh-cd-split");
    let zip_path = dir.join("lfh-split.zip");
    let cd_name = "Iris.app/aaaa.txt";
    write_test_zip(&zip_path, &[ZipItem::File(cd_name, b"payload")]);

    let mut raw = std::fs::read(&zip_path).unwrap();
    assert_eq!(&raw[0..4], b"PK\x03\x04");
    let lfh_name_len = u16::from_le_bytes([raw[26], raw[27]]) as usize;
    assert_eq!(&raw[30..30 + lfh_name_len], cd_name.as_bytes());
    raw[30..30 + lfh_name_len].copy_from_slice(b"../pwned_lfh.txt!");
    std::fs::write(&zip_path, &raw).unwrap();

    let extract_dir = dir.join("extract");
    std::fs::create_dir_all(&extract_dir).unwrap();
    extract_zip_pure_rust(&zip_path, &extract_dir).unwrap();
    assert!(!dir.join("pwned_lfh.txt!").exists());
    assert_eq!(
        std::fs::read(extract_dir.join(cd_name)).unwrap(),
        b"payload"
    );
}

#[test]
fn non_would_block_spawn_failure_emits_tagged_error_while_would_block_is_silent() {
    let (handle, mut rx) = UpdaterHandle::new(stub_unsupported_cfg("0.0.4"));

    let would_block = handle.start_job_with_spawner(
        UpdaterState::Checking { manual: true },
        super::UpdaterErrorKind::SpawnCheckThread,
        None,
        true,
        |_, _, _| unreachable!(),
        |_| Err(std::io::Error::new(std::io::ErrorKind::WouldBlock, "busy")),
    );
    assert_eq!(would_block, None);
    assert!(!handle.is_busy() && rx.try_recv().is_err());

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
    let info = stub_info("1/../../outside");
    let asset = super::ReleaseAssetSpec {
        name: "Iris-0.0.5-macos-arm64.zip".into(),
        url: "http://127.0.0.1:1/unreachable.zip".into(),
        sha256: "a".repeat(64),
        size: Some(1),
        kind: TargetAssetKind::MacAppZip,
    };
    let err = download_and_stage_update(
        &updates_root,
        &InstallTargetKind::MacAppBundle {
            app_bundle: dir.join("Iris.app"),
        },
        &info,
        &asset,
        true,
        &iris_base::rt::CancelToken::new(),
        &mut |_, _| {},
    )
    .expect_err("noncanonical release version must be rejected before filesystem staging");
    assert!(err.to_string().contains("canonical semver"));
    assert!(!dir.join("outside").exists() && !updates_root.exists());
}

#[test]
fn cancelled_worker_accepts_one_successor_before_staging_returns() {
    use iris_base::rt::{ThreadRole, live_threads};
    use std::sync::mpsc;

    let _serial = APP_UPDATER_TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    wait_for_app_updater_idle();
    let (handle, mut events) = UpdaterHandle::new(stub_unsupported_cfg("invalid"));
    let (entered, started) = mpsc::channel();
    let (release, blocked) = mpsc::channel();
    let (done, finished) = mpsc::channel();
    let timeout = Duration::from_secs(5);
    let first = handle
        .start_job(
            UpdaterState::Checking { manual: false },
            super::UpdaterErrorKind::SpawnCheckThread,
            None,
            false,
            move |_, cancel, _| {
                entered.send(()).unwrap();
                let released = blocked.recv_timeout(timeout).is_ok();
                done.send((released, cancel.is_cancelled())).unwrap();
                UpdaterState::Idle
            },
        )
        .unwrap();
    started.recv_timeout(timeout).unwrap();
    assert!(
        matches!(events.try_recv(), Ok(UpdaterEvent::StateChanged { job_id, .. }) if job_id == first)
    );

    handle.cancel();
    assert!(!handle.is_busy());
    let second = handle.start_check(true).unwrap();
    assert!(handle.is_busy() && handle.start_check(true).is_none());
    handle.cancel();
    let third = handle.start_check(true).unwrap();
    assert!(first < second && second < third);
    assert_eq!(live_threads(ThreadRole::AppUpdater), 1);
    assert!(finished.try_recv().is_err() && events.try_recv().is_err());

    release.send(()).unwrap();
    assert_eq!(finished.recv_timeout(timeout).unwrap(), (true, true));
    wait_for_app_updater_idle();
    assert!(matches!(events.try_recv(), Ok(UpdaterEvent::StateChanged {
        job_id, state: UpdaterState::Checking { manual: true },
    }) if job_id == third));
    assert!(matches!(events.try_recv(), Ok(UpdaterEvent::StateChanged {
        job_id, state: UpdaterState::Error { kind: super::UpdaterErrorKind::InvalidCurrentVersion, manual: true, .. },
    }) if job_id == third));
    assert!(events.try_recv().is_err() && !handle.is_busy());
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

    let spawn_app_updater = |task: Box<dyn FnOnce() + Send>| {
        Ok(Some(iris_base::rt::spawn_thread(
            iris_base::rt::ThreadRole::AppUpdater,
            task,
        )?))
    };
    let job1 = handle
        .start_job_with_spawner(
            UpdaterState::Checking { manual: true },
            super::UpdaterErrorKind::SpawnCheckThread,
            None,
            true,
            |_, _, _| panic!("simulated worker panic"),
            spawn_app_updater,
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
    assert!(
        matches!(rx.try_recv(), Ok(UpdaterEvent::StateChanged { job_id, .. }) if job_id == job1)
    );
    wait_for_app_updater_idle();
    assert!(matches!(
        rx.try_recv(),
        Ok(UpdaterEvent::StateChanged {
            job_id,
            state: UpdaterState::Error { kind: super::UpdaterErrorKind::CheckFailed, manual: true, .. },
        }) if job_id == job1
    ));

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
            spawn_app_updater,
        )
        .expect("second job after panic must start");
    assert_ne!(job1, job2);
    entered_rx.recv_timeout(Duration::from_secs(5)).unwrap();

    handle.shutdown();
    assert!(
        !handle.is_busy()
            && iris_base::rt::live_threads(iris_base::rt::ThreadRole::AppUpdater) == 0
    );

    // 3. Immediate download with missing asset on a valid install target yields Manual(NoPlatformAsset).
    let job3 = handle
        .start_download(stub_info("0.0.5"), true)
        .expect("immediate respawn right after shutdown must not hit WouldBlock");
    assert!(job3 > job2);
    assert!(matches!(
        wait_for_terminal_state(&mut rx),
        UpdaterState::Available {
            replacement: super::ReplacementCapability::Manual(
                super::FallbackReason::NoPlatformAsset
            ),
            ..
        }
    ));
    handle.shutdown();
}

#[test]
fn safe_single_filename_mac_bundle_symlink_containment_and_probe_seq_avoid_collisions() {
    assert!(is_safe_single_filename(
        "Iris-1.2.3-windows-x86_64-setup.exe"
    ));
    assert!(is_safe_single_filename("Iris-1.2.3-macos-arm64.zip"));
    for unsafe_name in [
        "",
        ".",
        "..",
        "a..b",
        "D:setup.exe",
        "setup.exe:Zone.Identifier",
        "setup.exe ",
        "setup.exe.",
        "sub/setup.exe",
        "sub\\setup.exe",
        "setup\0.exe",
        "setup\x7f.exe",
        "setup\u{202e}exe.txt",
    ] {
        assert!(!is_safe_single_filename(unsafe_name), "{unsafe_name:?}");
    }

    let dir = TestDir::new("mac-bundle-symlink-escape");
    for (name, check_extract, items) in [
        (
            "direct-bundle-escape.zip",
            true,
            &[ZipItem::Link("Iris.app/Contents/link", "../..")][..],
        ),
        (
            "chain-bundle-escape.zip",
            true,
            &[
                ZipItem::Link("Iris.app/Contents/L1", ".."),
                ZipItem::Link("Iris.app/Contents/L2", "L1/.."),
            ],
        ),
        (
            "root-bundle-link.zip",
            false,
            &[ZipItem::Link("Iris.app", ".")],
        ),
    ] {
        let z = dir.join(name);
        write_test_zip(&z, items);
        assert!(preflight_zip_entries(&z, true).is_err(), "{name}");
        if check_extract {
            assert!(extract_zip_pure_rust(&z, &dir.join(format!("out-{name}"))).is_err());
        }
    }

    let probe_dir = dir.join("writable-probe");
    std::fs::create_dir_all(&probe_dir).unwrap();
    let (pid, base_seq) = (std::process::id(), super::current_probe_seq());
    for seq in base_seq..base_seq + 4 {
        std::fs::write(
            probe_dir.join(format!(".iris-upd-probe-{pid}-{seq}")),
            b"stale",
        )
        .unwrap();
    }
    let workers: Vec<_> = (0..4)
        .map(|_| {
            let d = probe_dir.clone();
            iris_base::rt::spawn_thread(iris_base::rt::ThreadRole::PluginUpdater, move || {
                assert!(super::probe_dir_writable(&d));
            })
            .unwrap()
        })
        .collect();
    for worker in workers {
        worker.join().unwrap();
    }
}

#[test]
fn streaming_delta_patch_reconstructs_multi_chunk_payload_and_cleans_up_on_stream_mismatch() {
    use super::delta::{DeltaReconstructExpectation, reconstruct_from_delta_zip};
    use super::{
        DELTA_MANIFEST_SCHEMA, DeltaEntry, DeltaManifestDoc, compute_canonical_tree_sha256,
    };

    let dir = TestDir::new("streaming-delta-patch");
    let base_dir = dir.join("base/Iris");
    std::fs::create_dir_all(&base_dir).unwrap();

    // 320 KiB base binary (> 128 KiB streaming chunk window) so multi-chunk streaming is exercised.
    let old_bytes: Vec<u8> = (0..320 * 1024).map(|i| (i % 251) as u8).collect();
    std::fs::write(base_dir.join("iris.exe"), &old_bytes).unwrap();
    let base_sha = hex_sha256(&old_bytes);

    let extra_head = b"MZ-STREAMED-HEAD";
    let mut diff_bytes = vec![0u8; old_bytes.len()];
    for b in &mut diff_bytes[..1024] {
        *b = 3;
    }
    let mut expected_new = Vec::with_capacity(extra_head.len() + old_bytes.len());
    expected_new.extend_from_slice(extra_head);
    for (&o, &d) in old_bytes.iter().zip(&diff_bytes) {
        expected_new.push(o.wrapping_add(d));
    }
    let target_sha = hex_sha256(&expected_new);

    let mut ctrl = Vec::with_capacity(16);
    push_ctrl_rec(
        &mut ctrl,
        extra_head.len() as u32,
        old_bytes.len() as u32,
        0,
    );

    let doc = DeltaManifestDoc {
        schema: DELTA_MANIFEST_SCHEMA,
        from_version: "0.0.1".into(),
        to_version: "0.0.2".into(),
        platform: "windows-x86_64".into(),
        root_dir: "Iris".into(),
        entries: vec![DeltaEntry::Patch {
            path: "iris.exe".into(),
            base_sha256: base_sha,
            target_sha256: target_sha,
            target_size: expected_new.len() as u64,
            mode: None,
            patch_id: "p0".into(),
        }],
        deleted: Vec::new(),
    };
    let tree_sha = compute_canonical_tree_sha256(&doc).unwrap();
    let expect = DeltaReconstructExpectation {
        from_version: "0.0.1",
        to_version: "0.0.2",
        platform: "windows-x86_64",
        root_dir: "Iris",
        target_tree_sha256: &tree_sha,
    };

    let doc_bytes = serde_json::to_vec(&doc).unwrap();
    let build_zip = |name: &str, diff_slice: &[u8]| -> PathBuf {
        let path = dir.join(name);
        write_test_zip(
            &path,
            &[
                ZipItem::File("delta-manifest.json", &doc_bytes),
                ZipItem::File("patches/p0.ctrl", &ctrl),
                ZipItem::File("patches/p0.diff", diff_slice),
                ZipItem::File("patches/p0.extra", extra_head),
            ],
        );
        path
    };

    let (ok_zip, out_ok) = (build_zip("ok.delta.zip", &diff_bytes), dir.join("out-ok"));
    reconstruct_from_delta_zip(&ok_zip, &base_dir, &out_ok, &expect).unwrap();
    assert_eq!(
        std::fs::read(out_ok.join("Iris/iris.exe")).unwrap(),
        expected_new
    );

    let mut trailing_diff = diff_bytes;
    trailing_diff.push(0xAA);
    let (bad_zip, out_bad) = (
        build_zip("trailing.delta.zip", &trailing_diff),
        dir.join("out-bad"),
    );
    assert!(reconstruct_from_delta_zip(&bad_zip, &base_dir, &out_bad, &expect).is_err());
    assert!(!out_bad.join("Iris/iris.exe").exists());
}

#[cfg(target_os = "macos")]
#[test]
fn ir025_counterexample_macos_cache_handoff_and_swap_reject_adhoc_resigned_tampering_and_wrong_id()
{
    use super::{DeltaTargetKind, ReleaseDeltaSpec, StagedUpdate, UpdaterErrorKind};
    use iris_base::rt::CancelToken;
    use std::process::Command;

    let dir = TestDir::new("ir025-repro");
    let stage = dir.join("v0.0.5");
    let payload = stage.join("extracted/Iris.app");
    sign_mock_mac_bundle(&payload);
    let real_tree_sha =
        super::delta::compute_dir_canonical_tree_sha256_with_symlinks(&payload, true).unwrap();

    // 1. Bogus payload_sha256 in ready.json must NOT hit cache.
    let info = stub_info("0.0.5");
    let bogus_sha = "a".repeat(64);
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
        target_tree_sha256: bogus_sha.clone(),
    };
    let marker = serde_json::json!({
        "version": info.version,
        "kind": TargetAssetKind::MacAppZip,
        "used_delta": true,
        "sha256": bogus_sha,
        "payload_sha256": bogus_sha,
        "payload_rel": "extracted/Iris.app",
    });
    std::fs::write(
        stage.join("ready.json"),
        serde_json::to_vec(&marker).unwrap(),
    )
    .unwrap();
    let cache_res = super::apply::download_and_stage_delta_update(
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
    );
    assert!(
        cache_res.is_err(),
        "IR-025: cache hit accepted bogus payload_sha256"
    );

    // 2. Tampering a resource and ad-hoc re-signing must be rejected by cache hit, handoff, AND swap script.
    let stage2 = dir.join("v0.0.6");
    let payload2 = stage2.join("extracted/Iris.app");
    sign_mock_mac_bundle(&payload2);
    let good_tree_sha2 =
        super::delta::compute_dir_canonical_tree_sha256_with_symlinks(&payload2, true).unwrap();
    let staged_good2 = StagedUpdate {
        version: "0.0.6".into(),
        kind: TargetAssetKind::MacAppZip,
        staging_dir: stage2.clone(),
        payload_path: payload2.clone(),
        payload_sha256: good_tree_sha2.clone(),
        used_delta: true,
        deleted_rel_paths: Vec::new(),
        macos_signing_requirement: Some(super::apply::MACOS_DEFAULT_SIGNING_REQUIREMENT.into()),
    };
    // Valid control passes before tampering.
    staged_good2.verify_for_handoff().unwrap();

    std::fs::write(payload2.join("Contents/Resources/version"), "tampered").unwrap();
    let resign = Command::new("/usr/bin/codesign")
        .args(["--force", "--deep", "--sign", "-"])
        .arg(&payload2)
        .status()
        .unwrap();
    assert!(resign.success());
    assert_eq!(
        staged_good2.verify_for_handoff().unwrap_err().0,
        UpdaterErrorKind::Sha256Mismatch,
        "IR-025: verify_for_handoff accepted ad-hoc re-signed tampered bundle"
    );

    // MACOS_SWAP_SCRIPT must also reject the ad-hoc re-signed tampered bundle and preserve the target app.
    let target = dir.join("Target.app");
    let target_exe = target.join("Contents/MacOS/iris");
    std::fs::create_dir_all(target_exe.parent().unwrap()).unwrap();
    handoff::build_probe(&dir, &target_exe, "0.0.4");
    let report = dir.join("tampered-relaunch");
    let swap_out = handoff::mac_swap(
        &target,
        &payload2,
        &stage2,
        Some(&report),
        &good_tree_sha2,
        super::apply::MACOS_DEFAULT_SIGNING_REQUIREMENT,
    );
    assert_eq!(swap_out.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&swap_out.stderr).contains("SHA-256 mismatch"),
        "stderr={}",
        String::from_utf8_lossy(&swap_out.stderr)
    );
    assert!(!report.exists());
    assert_eq!(
        handoff::launch(&target_exe, &dir.join("still-old")),
        "0.0.4"
    );

    // 3. Wrong CFBundleIdentifier bundle (ad-hoc signed, even with matching tree sha256!) must be rejected.
    let stage3 = dir.join("v0.0.7");
    let payload3 = stage3.join("extracted/Iris.app");
    sign_mock_mac_bundle(&payload3);
    let evil_plist = MOCK_INFO_PLIST.replace("io.github.alpenl.iris", "com.attacker.other");
    std::fs::write(payload3.join("Contents/Info.plist"), evil_plist).unwrap();
    let resign_evil = Command::new("/usr/bin/codesign")
        .args(["--force", "--deep", "--sign", "-"])
        .arg(&payload3)
        .status()
        .unwrap();
    assert!(resign_evil.success());
    let evil_tree_sha =
        super::delta::compute_dir_canonical_tree_sha256_with_symlinks(&payload3, true).unwrap();
    let staged_wrong_id = StagedUpdate {
        version: "0.0.7".into(),
        kind: TargetAssetKind::MacAppZip,
        staging_dir: stage3.clone(),
        payload_path: payload3.clone(),
        payload_sha256: evil_tree_sha.clone(),
        used_delta: false,
        deleted_rel_paths: Vec::new(),
        macos_signing_requirement: Some(super::apply::MACOS_DEFAULT_SIGNING_REQUIREMENT.into()),
    };
    assert_eq!(
        staged_wrong_id.verify_for_handoff().unwrap_err().0,
        UpdaterErrorKind::CodeSignatureInvalid,
        "IR-025: verify_for_handoff accepted wrong CFBundleIdentifier bundle"
    );
    let wrong_id_swap = handoff::mac_swap(
        &target,
        &payload3,
        &stage3,
        Some(&dir.join("wrong-id-relaunch")),
        &evil_tree_sha,
        super::apply::MACOS_DEFAULT_SIGNING_REQUIREMENT,
    );
    assert_eq!(wrong_id_swap.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&wrong_id_swap.stderr).contains("signature invalid"),
        "stderr={}",
        String::from_utf8_lossy(&wrong_id_swap.stderr)
    );
    assert_ne!(real_tree_sha, evil_tree_sha);
}

#[cfg(target_os = "macos")]
#[test]
fn macos_continuity_cert_rejects_adhoc_resign_and_accepts_same_identity_update() {
    use super::{DeltaTargetKind, ReleaseDeltaSpec, StagedUpdate, UpdaterErrorKind};
    use iris_base::rt::CancelToken;
    use std::process::Command;

    let dir = TestDir::new("ir025-continuity-cert");
    let cert_cfg = dir.join("cert.cnf");
    std::fs::write(
        &cert_cfg,
        "[req]\ndistinguished_name = dn\nx509_extensions = v3_ext\nprompt = no\n\
         [dn]\nCN = Iris Updater Continuity Test\n\
         [v3_ext]\nbasicConstraints = critical,CA:FALSE\n\
         keyUsage = critical,digitalSignature\n\
         extendedKeyUsage = critical,codeSigning\n",
    )
    .unwrap();
    let key_pem = dir.join("key.pem");
    let cert_pem = dir.join("cert.pem");
    let p12 = dir.join("id.p12");
    let status = Command::new("/usr/bin/openssl")
        .args([
            "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "1", "-keyout",
        ])
        .arg(&key_pem)
        .arg("-out")
        .arg(&cert_pem)
        .arg("-config")
        .arg(&cert_cfg)
        .output()
        .unwrap();
    assert!(status.status.success(), "openssl req failed");
    let status = Command::new("/usr/bin/openssl")
        .args(["pkcs12", "-export", "-passout", "pass:testpass", "-out"])
        .arg(&p12)
        .arg("-inkey")
        .arg(&key_pem)
        .arg("-in")
        .arg(&cert_pem)
        .output()
        .unwrap();
    assert!(status.status.success(), "openssl pkcs12 failed");
    let der = Command::new("/usr/bin/openssl")
        .args(["x509", "-outform", "DER", "-in"])
        .arg(&cert_pem)
        .output()
        .unwrap();
    assert!(der.status.success());
    let sha1_out = Command::new("/usr/bin/openssl")
        .args(["x509", "-noout", "-fingerprint", "-sha1", "-in"])
        .arg(&cert_pem)
        .output()
        .unwrap();
    assert!(sha1_out.status.success());
    let sha1_str = String::from_utf8_lossy(&sha1_out.stdout)
        .split('=')
        .nth(1)
        .unwrap()
        .trim()
        .replace(':', "")
        .to_ascii_lowercase();
    assert_eq!(sha1_str.len(), 40);

    struct KeychainGuard(PathBuf);
    impl Drop for KeychainGuard {
        fn drop(&mut self) {
            let _ = Command::new("/usr/bin/security")
                .args(["delete-keychain"])
                .arg(&self.0)
                .output();
        }
    }
    let kc = KeychainGuard(dir.join("continuity.keychain-db"));
    assert!(
        Command::new("/usr/bin/security")
            .args(["create-keychain", "-p", "kcpw"])
            .arg(&kc.0)
            .status()
            .unwrap()
            .success()
    );
    assert!(
        Command::new("/usr/bin/security")
            .args([
                "import",
                p12.to_str().unwrap(),
                "-k",
                kc.0.to_str().unwrap(),
                "-P",
                "testpass",
                "-T",
                "/usr/bin/codesign",
                "-f",
                "pkcs12",
            ])
            .output()
            .unwrap()
            .status
            .success()
    );
    assert!(
        Command::new("/usr/bin/security")
            .args([
                "set-key-partition-list",
                "-S",
                "apple-tool:,apple:,codesign:",
                "-s",
                "-k",
                "kcpw",
            ])
            .arg(&kc.0)
            .output()
            .unwrap()
            .status
            .success()
    );
    let current_kcs = Command::new("/usr/bin/security")
        .args(["list-keychains", "-d", "user"])
        .output()
        .unwrap();
    assert!(current_kcs.status.success());
    let mut kc_args: Vec<String> = String::from_utf8_lossy(&current_kcs.stdout)
        .lines()
        .map(|l| l.trim().trim_matches('"').to_owned())
        .filter(|l| !l.is_empty())
        .collect();
    kc_args.push(kc.0.to_string_lossy().into_owned());
    assert!(
        Command::new("/usr/bin/security")
            .args(["list-keychains", "-d", "user", "-s"])
            .args(&kc_args)
            .status()
            .unwrap()
            .success()
    );

    let build_bundle = |app: &std::path::Path, version: &str, cert_sha1: Option<&str>| {
        let src_root = app.parent().unwrap();
        std::fs::create_dir_all(app.join("Contents/Resources")).unwrap();
        std::fs::create_dir_all(app.join("Contents/MacOS")).unwrap();
        std::fs::write(app.join("Contents/Resources/version"), version).unwrap();
        std::fs::write(
            app.join("Contents/Info.plist"),
            MOCK_INFO_PLIST.replace("0.0.5", version),
        )
        .unwrap();
        handoff::build_probe(src_root, &app.join("Contents/MacOS/iris"), version);
        let mut cmd = Command::new("/usr/bin/codesign");
        cmd.arg("--force");
        if let Some(id) = cert_sha1 {
            cmd.args(["--keychain"])
                .arg(&kc.0)
                .args(["--timestamp=none", "-s", id]);
        } else {
            cmd.args(["--sign", "-"]);
        }
        let out = cmd.arg(app).output().unwrap();
        assert!(
            out.status.success(),
            "codesign failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    };

    let installed = dir.join("Installed.app");
    build_bundle(&installed, "0.0.4", Some(&sha1_str));

    let install_target = InstallTargetKind::MacAppBundle {
        app_bundle: installed.clone(),
    };
    let expected_req = super::apply::resolve_macos_signing_requirement(&install_target).unwrap();
    assert_eq!(
        expected_req,
        format!("identifier \"io.github.alpenl.iris\" and certificate leaf = H\"{sha1_str}\"")
    );

    // Counterexample: ad-hoc re-signed bundle (even with matching ready.json payload_sha256!)
    // MUST be rejected on cache hit, handoff, AND swap script against the cert-signed install.
    let adhoc_root = dir.join("updates-adhoc");
    let adhoc_stage = adhoc_root.join("v0.0.5");
    let adhoc_payload = adhoc_stage.join("extracted/Iris.app");
    build_bundle(&adhoc_payload, "0.0.5", None);
    let adhoc_tree =
        super::delta::compute_dir_canonical_tree_sha256_with_symlinks(&adhoc_payload, true)
            .unwrap();
    let adhoc_marker = serde_json::json!({
        "version": "0.0.5",
        "kind": TargetAssetKind::MacAppZip,
        "used_delta": true,
        "sha256": adhoc_tree,
        "payload_sha256": adhoc_tree,
        "payload_rel": "extracted/Iris.app",
    });
    std::fs::write(
        adhoc_stage.join("ready.json"),
        serde_json::to_vec(&adhoc_marker).unwrap(),
    )
    .unwrap();
    let adhoc_delta = ReleaseDeltaSpec {
        from_version: "0.0.4".into(),
        platform: "macos-arm64".into(),
        target_kind: DeltaTargetKind::MacAppZip,
        inno_compatible: false,
        name: "macos.delta.zip".into(),
        url: "http://127.0.0.1:1/unreachable.delta.zip".into(),
        sha256: "b".repeat(64),
        size: 256,
        full_size: Some(2048),
        target_tree_sha256: adhoc_tree.clone(),
    };
    let staged_adhoc = StagedUpdate {
        version: "0.0.5".into(),
        kind: TargetAssetKind::MacAppZip,
        staging_dir: adhoc_stage.clone(),
        payload_path: adhoc_payload.clone(),
        payload_sha256: adhoc_tree.clone(),
        used_delta: true,
        deleted_rel_paths: Vec::new(),
        macos_signing_requirement: Some(expected_req.clone()),
    };
    assert_eq!(
        staged_adhoc.verify_for_handoff().unwrap_err().0,
        UpdaterErrorKind::CodeSignatureInvalid
    );
    let info = stub_info("0.0.5");
    assert!(
        super::apply::download_and_stage_delta_update(
            &super::apply::DeltaStageRequest {
                updates_root: &adhoc_root,
                install_target: &install_target,
                current_version: "0.0.4",
                info: &info,
                delta: &adhoc_delta,
                allow_loopback_http: true,
            },
            &CancelToken::new(),
            &mut |_, _| {},
        )
        .is_err(),
        "ad-hoc re-signed bundle must be rejected on cache hit against continuity-cert install"
    );
    // Rebuild adhoc_payload (cache-miss cleanup deleted adhoc_stage) and verify swap script rejects it.
    std::fs::create_dir_all(&adhoc_stage).unwrap();
    build_bundle(&adhoc_payload, "0.0.5", None);
    let adhoc_tree2 =
        super::delta::compute_dir_canonical_tree_sha256_with_symlinks(&adhoc_payload, true)
            .unwrap();
    let adhoc_swap = handoff::mac_swap(
        &installed,
        &adhoc_payload,
        &adhoc_stage,
        Some(&dir.join("adhoc-relaunch")),
        &adhoc_tree2,
        &expected_req,
    );
    assert_eq!(adhoc_swap.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&adhoc_swap.stderr).contains("signature invalid"),
        "stderr={}",
        String::from_utf8_lossy(&adhoc_swap.stderr)
    );
    assert_eq!(
        std::fs::read_to_string(installed.join("Contents/Resources/version")).unwrap(),
        "0.0.4"
    );

    // Valid control: new v0.0.5 bundle signed by the SAME continuity cert passes cache hit,
    // handoff, and full swap script replacement!
    let good_root = dir.join("updates-good");
    let good_stage = good_root.join("v0.0.5");
    let good_payload = good_stage.join("extracted/Iris.app");
    build_bundle(&good_payload, "0.0.5", Some(&sha1_str));
    let good_tree =
        super::delta::compute_dir_canonical_tree_sha256_with_symlinks(&good_payload, true).unwrap();
    let good_marker = serde_json::json!({
        "version": "0.0.5",
        "kind": TargetAssetKind::MacAppZip,
        "used_delta": true,
        "sha256": good_tree,
        "payload_sha256": good_tree,
        "payload_rel": "extracted/Iris.app",
    });
    std::fs::write(
        good_stage.join("ready.json"),
        serde_json::to_vec(&good_marker).unwrap(),
    )
    .unwrap();
    let good_delta = ReleaseDeltaSpec {
        target_tree_sha256: good_tree.clone(),
        ..adhoc_delta
    };
    let staged_good = super::apply::download_and_stage_delta_update(
        &super::apply::DeltaStageRequest {
            updates_root: &good_root,
            install_target: &install_target,
            current_version: "0.0.4",
            info: &info,
            delta: &good_delta,
            allow_loopback_http: true,
        },
        &CancelToken::new(),
        &mut |_, _| {},
    )
    .expect("same continuity cert must hit cache");
    assert_eq!(
        staged_good.macos_signing_requirement.as_deref(),
        Some(expected_req.as_str())
    );
    staged_good.verify_for_handoff().unwrap();
    let good_report = dir.join("good-relaunch");
    let good_swap = handoff::mac_swap(
        &installed,
        &staged_good.payload_path,
        &staged_good.staging_dir,
        Some(&good_report),
        &staged_good.payload_sha256,
        &expected_req,
    );
    assert_eq!(
        good_swap.status.code(),
        Some(0),
        "stderr={}",
        String::from_utf8_lossy(&good_swap.stderr)
    );
    assert_eq!(
        std::fs::read_to_string(installed.join("Contents/Resources/version")).unwrap(),
        "0.0.5"
    );
}
