//! Black-box end-to-end integration tests running the real compiled
//! `iris_community_gdrive.wasm` (`community.gdrive` `.irisplugin` archive)
//! inside `iris_plugin_host::{PluginHost, WindowSession}`.

use std::{
    collections::{BTreeMap, BTreeSet},
    io::{Cursor, Read, Write},
    net::TcpStream,
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant},
};

use iris_api::{
    SourceEntryKind, SourceManageAction, Widget,
    v2::{Capability, ErrorCode, HostEvent, Id, Manifest, source::SourcePage},
};
use iris_core::vault::CredentialVault;
use iris_plugin_host::{
    ActionKind, BrowseTarget, Notice, PluginHost, PluginStatus, PollReport, WindowSession,
};
use serde_json::json;
use url::Url;
use zip::{CompressionMethod, ZipArchive, ZipWriter, write::SimpleFileOptions};

const PLUGIN_ID: &str = "community.gdrive";
const WASM_MAGIC: &[u8; 8] = b"\0asm\x01\0\0\0";

static NEXT_DIR: AtomicU64 = AtomicU64::new(1);

#[track_caller]
fn wait(mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(60);
    while !ready() {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for Wasmtime PluginHost condition"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

struct TestDir(PathBuf);

impl TestDir {
    fn new(tag: &str) -> Self {
        let seq = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock after UNIX_EPOCH")
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "iris-gdrive-e2e-{}-{tag}-{nanos}-{seq}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("create isolated test dir");
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        if self.0.starts_with(std::env::temp_dir()) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}

fn plugin_crate_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn workspace_root() -> PathBuf {
    plugin_crate_dir()
        .parent()
        .and_then(Path::parent)
        .expect("plugins/google-drive inside workspace root")
        .to_path_buf()
}

fn workspace_target_dir() -> PathBuf {
    if let Some(custom) = std::env::var_os("CARGO_TARGET_DIR") {
        let p = PathBuf::from(custom);
        if p.is_absolute() {
            return p;
        }
        return workspace_root().join(p);
    }
    workspace_root().join("target")
}

fn write_stored_plugin_zip(dest: &Path, manifest_bytes: &[u8], wasm_bytes: &[u8]) {
    assert!(
        wasm_bytes.starts_with(WASM_MAGIC),
        "compiled Wasm binary must start with valid Wasm v1 magic header"
    );
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
    zip.start_file("plugin.json", opts)
        .expect("start plugin.json");
    zip.write_all(manifest_bytes).expect("write plugin.json");
    zip.start_file("plugin.wasm", opts)
        .expect("start plugin.wasm");
    zip.write_all(wasm_bytes).expect("write plugin.wasm");
    let bytes = zip.finish().expect("finish zip").into_inner();
    std::fs::write(dest, bytes).expect("write .irisplugin archive");
}

fn verify_packaged_zip_integrity(pkg_path: &Path, expected_wasm: Option<&[u8]>) -> bool {
    let Ok(bytes) = std::fs::read(pkg_path) else {
        return false;
    };
    let Ok(mut archive) = ZipArchive::new(Cursor::new(bytes)) else {
        return false;
    };
    let mut manifest_raw = Vec::new();
    {
        let Ok(mut entry) = archive.by_name("plugin.json") else {
            return false;
        };
        if entry.read_to_end(&mut manifest_raw).is_err() {
            return false;
        }
    }
    let Ok(manifest) = serde_json::from_slice::<Manifest>(&manifest_raw) else {
        return false;
    };
    if manifest.validate().is_err() || manifest.id != PLUGIN_ID {
        return false;
    }
    let mut wasm_raw = Vec::new();
    {
        let Ok(mut entry) = archive.by_name("plugin.wasm") else {
            return false;
        };
        if entry.read_to_end(&mut wasm_raw).is_err() {
            return false;
        }
    }
    if !wasm_raw.starts_with(WASM_MAGIC) {
        return false;
    }
    if let Some(expected) = expected_wasm
        && wasm_raw != expected
    {
        return false;
    }
    true
}

/// Resolves the real packaged `community.gdrive` `.irisplugin` archive (or packages the
/// compiled `iris_community_gdrive.wasm` artifact; builds via an isolated target dir only
/// on cold CI checkouts where `wasm32-unknown-unknown` has not yet been compiled).
fn locate_or_pack_real_archive(scratch: &TestDir) -> PathBuf {
    let crate_dir = plugin_crate_dir();
    let manifest_bytes = std::fs::read(crate_dir.join("plugin.json"))
        .expect("read plugins/google-drive/plugin.json");
    let manifest: Manifest =
        serde_json::from_slice(&manifest_bytes).expect("parse plugins/google-drive/plugin.json");
    manifest.validate().expect("plugin.json must validate");

    if let Some(explicit) = std::env::var_os("IRIS_GDRIVE_PACKAGE") {
        let p = PathBuf::from(explicit);
        assert!(
            verify_packaged_zip_integrity(&p, None),
            "IRIS_GDRIVE_PACKAGE does not point to a valid community.gdrive .irisplugin archive: {}",
            p.display()
        );
        return p;
    }

    let target_dir = workspace_target_dir();
    let release_wasm_path = target_dir
        .join("wasm32-unknown-unknown")
        .join("release")
        .join("iris_community_gdrive.wasm");
    let release_wasm = std::fs::read(&release_wasm_path).ok();

    let packaged_candidates = [
        target_dir
            .join("plugin-v2")
            .join("google-drive")
            .join(format!("{PLUGIN_ID}-v{}.irisplugin", manifest.version)),
        target_dir
            .join("plugin-v2")
            .join("google-drive")
            .join(format!("{PLUGIN_ID}.irisplugin")),
    ];
    for candidate in &packaged_candidates {
        if verify_packaged_zip_integrity(candidate, release_wasm.as_deref()) {
            return candidate.clone();
        }
    }

    let wasm_bytes = match release_wasm {
        Some(bytes) => bytes,
        None => {
            let cold_target = scratch.path().join("cold-wasm-target");
            let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
            let status = Command::new(cargo)
                .current_dir(workspace_root())
                .arg("build")
                .arg("--locked")
                .arg("--release")
                .arg("--target")
                .arg("wasm32-unknown-unknown")
                .arg("-p")
                .arg("iris-community-gdrive")
                .arg("--target-dir")
                .arg(&cold_target)
                .status()
                .expect("spawn cargo build --target wasm32-unknown-unknown");
            assert!(
                status.success(),
                "cargo build --target wasm32-unknown-unknown -p iris-community-gdrive failed"
            );
            std::fs::read(
                cold_target
                    .join("wasm32-unknown-unknown")
                    .join("release")
                    .join("iris_community_gdrive.wasm"),
            )
            .expect("read freshly compiled iris_community_gdrive.wasm")
        }
    };

    let out_pkg = scratch
        .path()
        .join(format!("{PLUGIN_ID}-v{}.irisplugin", manifest.version));
    write_stored_plugin_zip(&out_pkg, &manifest_bytes, &wasm_bytes);
    assert!(verify_packaged_zip_integrity(&out_pkg, Some(&wasm_bytes)));
    out_pkg
}

#[track_caller]
fn poll_clean(session: &mut WindowSession) -> PollReport {
    let report = session.poll();
    for info in session.list() {
        assert!(
            !matches!(info.status, PluginStatus::Failed(_)),
            "unexpected plugin failure status: {:?}",
            info.status
        );
    }
    for notice in &report.notices {
        if let Notice::Error {
            plugin,
            code,
            message,
            ..
        } = notice
        {
            panic!("unexpected host Notice::Error from {plugin:?}: {code:?} ({message:?})");
        }
    }
    report
}

fn install_gdrive_package(session: &mut WindowSession, pkg_path: PathBuf) -> String {
    let review_id = session
        .review_package(pkg_path)
        .expect("start package review");
    let mut summary = None;
    wait(|| {
        for notice in session.poll().notices {
            match notice {
                Notice::Review(r) if r.id == review_id => summary = Some(r),
                Notice::Error { code, message, .. } => {
                    panic!("package review failed: {code:?} ({message:?})");
                }
                _ => {}
            }
        }
        summary.is_some()
    });
    let summary = summary.expect("review summary");
    assert_eq!(summary.manifest.id, PLUGIN_ID);
    let grants: BTreeSet<Capability> = summary.manifest.permissions.iter().copied().collect();
    session
        .approve_review(review_id, grants, false)
        .expect("approve package review");

    let mut installation_id = None;
    wait(|| {
        let ready = session.is_ready(PLUGIN_ID);
        let _ = poll_clean(session);
        if ready
            && let Some(info) = session
                .list()
                .iter()
                .find(|p| p.id == PLUGIN_ID && p.status == PluginStatus::Ready)
            && let Some(inst) = &info.installed
        {
            installation_id = Some(inst.installation_id.clone());
        }
        installation_id.is_some()
    });
    installation_id.expect("installed community.gdrive installation_id")
}

fn await_page(session: &mut WindowSession, request_id: Id) -> SourcePage {
    let mut found = None;
    wait(|| {
        let report = poll_clean(session);
        for notice in report.notices {
            if let Notice::Page { request, page, .. } = notice
                && request == request_id
            {
                found = Some(page.page.clone());
            }
        }
        found.is_some()
    });
    found.expect("expected Notice::Page")
}

fn widgets_contain_input(widgets: &[Widget], target_id: &str) -> bool {
    widgets.iter().any(|w| match w {
        Widget::Input { id, .. } => id == target_id,
        Widget::Row { children, .. }
        | Widget::Column { children, .. }
        | Widget::Card { children, .. } => widgets_contain_input(children, target_id),
        _ => false,
    })
}

fn widgets_contain_select(widgets: &[Widget], target_id: &str) -> bool {
    widgets.iter().any(|w| match w {
        Widget::Select { id, .. } => id == target_id,
        Widget::Row { children, .. }
        | Widget::Column { children, .. }
        | Widget::Card { children, .. } => widgets_contain_select(children, target_id),
        _ => false,
    })
}

fn widgets_find_link_url(widgets: &[Widget]) -> Option<String> {
    for w in widgets {
        match w {
            Widget::Link { url, .. } => return Some(url.clone()),
            Widget::Row { children, .. }
            | Widget::Column { children, .. }
            | Widget::Card { children, .. } => {
                if let Some(found) = widgets_find_link_url(children) {
                    return Some(found);
                }
            }
            _ => {}
        }
    }
    None
}

fn widgets_contain_text(widgets: &[Widget], needle: &str) -> bool {
    widgets.iter().any(|w| match w {
        Widget::Label { text, .. } => text.contains(needle),
        Widget::Stat { label, value, .. } => label.contains(needle) || value.contains(needle),
        Widget::ListItem {
            title,
            subtitle,
            badge,
            ..
        } => {
            title.contains(needle)
                || subtitle.as_deref().is_some_and(|s| s.contains(needle))
                || badge.as_deref().is_some_and(|b| b.contains(needle))
        }
        Widget::ButtonGroup { buttons } => buttons.iter().any(|b| b.label.contains(needle)),
        Widget::Button { label, .. } => label.contains(needle),
        Widget::Row { children, .. } | Widget::Column { children, .. } => {
            widgets_contain_text(children, needle)
        }
        Widget::Card {
            title, children, ..
        } => {
            title.as_deref().is_some_and(|t| t.contains(needle))
                || widgets_contain_text(children, needle)
        }
        _ => false,
    })
}

fn send_loopback_oauth_callback(redirect_uri: &str, query: &str) -> String {
    let parsed = Url::parse(redirect_uri).expect("parse loopback redirect_uri");
    let port = parsed.port().expect("loopback redirect_uri port");
    let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("connect loopback callback");
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .expect("set_read_timeout");
    write!(
        stream,
        "GET {}?{query} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n",
        parsed.path()
    )
    .expect("write loopback HTTP GET");
    let mut response = String::new();
    stream
        .read_to_string(&mut response)
        .expect("read loopback HTTP response");
    response
}

fn write_host_state_record(host_root: &Path, installation_id: &str, accounts_value: &str) {
    let state_dir = host_root.join("plugin-v2-state");
    std::fs::create_dir_all(&state_dir).expect("create plugin-v2-state dir");
    let record = json!({
        "schema": 1,
        "installation": installation_id,
        "revision": "1",
        "entries": {
            "accounts": accounts_value,
        }
    });
    let encoded = serde_json::to_vec(&record).expect("serialize host Storage Record");
    std::fs::write(state_dir.join(format!("{installation_id}.json")), encoded)
        .expect("write plugin-v2-state/<installation>.json");
}

#[test]
fn packaged_archive_passes_host_review_and_validates_all_login_modals_and_loopback_pkce() {
    let dir = TestDir::new("modals-loopback");
    let pkg_path = locate_or_pack_real_archive(&dir);

    let manifest_raw =
        std::fs::read(plugin_crate_dir().join("plugin.json")).expect("read plugin.json");
    let manifest: Manifest = serde_json::from_slice(&manifest_raw).expect("parse plugin.json");
    manifest.validate().expect("manifest.validate()");
    assert_eq!(manifest.id, PLUGIN_ID);
    assert_eq!(
        manifest.settings_command_id.as_deref(),
        Some("manage_accounts")
    );
    assert!(manifest.permissions.contains(&Capability::MediaSource));
    assert!(manifest.permissions.contains(&Capability::NetHttp));
    assert!(manifest.permissions.contains(&Capability::Secrets));
    assert!(manifest.permissions.contains(&Capability::UiModal));
    assert!(manifest.permissions.contains(&Capability::Notifications));
    assert!(!manifest.network.net_public);
    for required_host in [
        "accounts.google.com",
        "oauth2.googleapis.com",
        "www.googleapis.com",
        "*.googleusercontent.com",
        "drive.usercontent.google.com",
        "www.google.com",
    ] {
        assert!(
            manifest
                .network
                .net_hosts
                .iter()
                .any(|r| r.host == required_host && r.schemes == ["https"] && r.ports == [443]),
            "manifest.network.net_hosts missing required HTTPS rule for {required_host}"
        );
    }

    let host_dir = dir.path().join("host");
    std::fs::create_dir_all(&host_dir).expect("create host dir");
    let host =
        PluginHost::open_in(&host_dir, CredentialVault::in_memory(), &[], false).expect("open_in");
    let (mut session, _) = host.open_window(&[], "dark");
    let _installation_id = install_gdrive_package(&mut session, pkg_path);

    assert_eq!(host.control_stores_used(), 1);
    assert!(session.source_providers().iter().any(|(pid, spec)| {
        pid == PLUGIN_ID && spec.label == "Google Drive" && spec.add_command_id == "add_account"
    }));
    let cmd_ids: Vec<&str> = session
        .commands()
        .into_iter()
        .filter(|(pid, _, _)| *pid == PLUGIN_ID)
        .map(|(_, _, c)| c.id.as_str())
        .collect();
    assert_eq!(cmd_ids, vec!["add_account", "manage_accounts"]);

    // 1. Open `manage_accounts` when 0 accounts exist -> validates `gdrive.manage` widget tree.
    assert!(
        session
            .send_user_event(
                PLUGIN_ID,
                HostEvent::Command {
                    id: "manage_accounts".into(),
                    snapshot: None,
                },
            )
            .notices
            .is_empty()
    );
    wait(|| {
        let _ = poll_clean(&mut session);
        session
            .active_modal()
            .is_some_and(|(pid, m)| pid == PLUGIN_ID && m.id == "gdrive.manage")
    });
    {
        let (_, manage_modal) = session.active_modal().expect("gdrive.manage modal");
        assert_eq!(manage_modal.width, Some(560.0));
        assert!(manage_modal.hide_footer);
        assert!(widgets_contain_text(&manage_modal.widgets, "0 / 24"));
        assert!(widgets_contain_text(
            &manage_modal.widgets,
            "添加新 Google 账号…"
        ));
    }

    // 2. Click `open_add_account` inside `gdrive.manage` -> transitions to `gdrive.account`.
    assert!(
        session
            .send_user_event(
                PLUGIN_ID,
                HostEvent::Action {
                    id: "open_add_account".into(),
                    value: None,
                    snapshot: None,
                },
            )
            .notices
            .is_empty()
    );
    wait(|| {
        let _ = poll_clean(&mut session);
        session
            .active_modal()
            .is_some_and(|(pid, m)| pid == PLUGIN_ID && m.id == "gdrive.account")
    });
    {
        let (_, modal) = session
            .active_modal()
            .expect("gdrive.account loopback modal");
        assert!(widgets_contain_select(&modal.widgets, "mode"));
        assert!(widgets_contain_input(&modal.widgets, "display_name"));
        assert!(widgets_contain_select(&modal.widgets, "default_root"));
        assert!(widgets_contain_input(&modal.widgets, "client_id"));
        assert!(widgets_contain_input(&modal.widgets, "client_secret"));
    }

    // 3. Validate `device_code` and `token_import` (`refresh_token` & `access_token`) widget trees.
    let _ = session.send_user_event(
        PLUGIN_ID,
        HostEvent::Action {
            id: "switch_mode".into(),
            value: Some("device_code".into()),
            snapshot: None,
        },
    );
    wait(|| {
        let _ = poll_clean(&mut session);
        session.active_modal().is_some_and(|(_, m)| {
            m.id == "gdrive.account"
                && widgets_contain_input(&m.widgets, "device_scope")
                && widgets_contain_text(&m.widgets, "https://www.googleapis.com/auth/drive.file")
        })
    });

    let _ = session.send_user_event(
        PLUGIN_ID,
        HostEvent::Action {
            id: "switch_mode".into(),
            value: Some("token_import".into()),
            snapshot: None,
        },
    );
    wait(|| {
        let _ = poll_clean(&mut session);
        session.active_modal().is_some_and(|(_, m)| {
            m.id == "gdrive.account"
                && widgets_contain_select(&m.widgets, "token_kind")
                && widgets_contain_input(&m.widgets, "token_payload")
                && widgets_contain_input(&m.widgets, "client_id")
        })
    });

    let _ = session.send_user_event(
        PLUGIN_ID,
        HostEvent::Action {
            id: "switch_token_kind".into(),
            value: Some("access_token".into()),
            snapshot: None,
        },
    );
    wait(|| {
        let _ = poll_clean(&mut session);
        session.active_modal().is_some_and(|(_, m)| {
            m.id == "gdrive.account"
                && widgets_contain_input(&m.widgets, "token_payload")
                && !widgets_contain_input(&m.widgets, "client_id")
        })
    });

    // 4. Exercise `desktop_paste` guest PKCE generation + user-initiated `CopyToClipboard` + CSRF check.
    let _ = session.send_user_event(
        PLUGIN_ID,
        HostEvent::Action {
            id: "switch_mode".into(),
            value: Some("desktop_paste".into()),
            snapshot: None,
        },
    );
    wait(|| {
        let _ = poll_clean(&mut session);
        session.active_modal().is_some_and(|(_, m)| {
            m.id == "gdrive.account" && widgets_contain_input(&m.widgets, "pasted_callback")
        })
    });
    let _ = session.send_user_event(
        PLUGIN_ID,
        HostEvent::ModalSubmit {
            id: "gdrive.account".into(),
            values: BTreeMap::from([
                ("mode".into(), "desktop_paste".into()),
                (
                    "client_id".into(),
                    "paste-client-123.apps.googleusercontent.com".into(),
                ),
                ("client_secret".into(), "GOCSPX-paste-secret".into()),
                ("pasted_callback".into(), String::new()),
            ]),
        },
    );
    let mut paste_auth_url = None;
    wait(|| {
        let _ = poll_clean(&mut session);
        if let Some((_, m)) = session.active_modal() {
            paste_auth_url = widgets_find_link_url(&m.widgets);
        }
        paste_auth_url.is_some()
    });
    let paste_auth_url = paste_auth_url.expect("generated guest PKCE URL");
    let parsed_paste = Url::parse(&paste_auth_url).expect("valid paste auth URL");
    let paste_qp: BTreeMap<String, String> = parsed_paste.query_pairs().into_owned().collect();
    assert_eq!(parsed_paste.host_str(), Some("accounts.google.com"));
    assert_eq!(
        paste_qp.get("redirect_uri").map(String::as_str),
        Some("http://127.0.0.1")
    );
    assert_eq!(
        paste_qp.get("code_challenge_method").map(String::as_str),
        Some("S256")
    );
    assert_eq!(
        paste_qp.get("prompt").map(String::as_str),
        Some("consent select_account")
    );
    assert_eq!(
        paste_qp.get("access_type").map(String::as_str),
        Some("offline")
    );

    let _ = session.send_user_event(
        PLUGIN_ID,
        HostEvent::Action {
            id: "copy_paste_url".into(),
            value: None,
            snapshot: None,
        },
    );
    let mut copied_paste = None;
    wait(|| {
        for act in poll_clean(&mut session).actions {
            if let ActionKind::CopyToClipboard { text } = act.kind {
                copied_paste = Some(text);
            }
        }
        copied_paste.is_some()
    });
    assert_eq!(copied_paste.as_deref(), Some(paste_auth_url.as_str()));

    // Submitting a callback URL with wrong `state` must be rejected locally before any HTTP call.
    let _ = session.send_user_event(
        PLUGIN_ID,
        HostEvent::ModalSubmit {
            id: "gdrive.account".into(),
            values: BTreeMap::from([
                ("mode".into(), "desktop_paste".into()),
                (
                    "client_id".into(),
                    "paste-client-123.apps.googleusercontent.com".into(),
                ),
                (
                    "pasted_callback".into(),
                    "http://127.0.0.1/?state=wrong_csrf_state&code=4/0Atest".into(),
                ),
            ]),
        },
    );
    let mut saw_state_mismatch_toast = false;
    wait(|| {
        for act in poll_clean(&mut session).actions {
            if let ActionKind::ShowToast { message } = act.kind
                && message.contains("state")
            {
                saw_state_mismatch_toast = true;
            }
        }
        saw_state_mismatch_toast
    });

    // 5. Exercise REAL host loopback OAuth 2.0 + S256 PKCE (`BeginAuth` + `OpenAuth` + TCP callback)!
    let _ = session.send_user_event(
        PLUGIN_ID,
        HostEvent::Command {
            id: "add_account".into(),
            snapshot: None,
        },
    );
    wait(|| {
        let _ = poll_clean(&mut session);
        session.active_modal().is_some_and(|(_, m)| {
            m.id == "gdrive.account" && widgets_find_link_url(&m.widgets).is_none()
        })
    });

    let _ = session.send_user_event(
        PLUGIN_ID,
        HostEvent::ModalSubmit {
            id: "gdrive.account".into(),
            values: BTreeMap::from([
                ("mode".into(), "desktop_loopback".into()),
                (
                    "client_id".into(),
                    "loopback-client-999.apps.googleusercontent.com".into(),
                ),
                ("client_secret".into(), "GOCSPX-loopback-secret".into()),
            ]),
        },
    );

    let mut browser_url = None;
    let mut saw_background_clipboard = false;
    wait(|| {
        let report = poll_clean(&mut session);
        for act in &report.actions {
            if matches!(act.kind, ActionKind::CopyToClipboard { .. }) {
                saw_background_clipboard = true;
            }
        }
        for notice in report.notices {
            if let Notice::Browser { url, .. } = notice {
                browser_url = Some(url);
            }
        }
        browser_url.is_some()
            && session
                .active_modal()
                .and_then(|(_, m)| widgets_find_link_url(&m.widgets))
                .is_some()
    });
    assert!(
        !saw_background_clipboard,
        "Completed turns must never emit CopyToClipboard"
    );

    let browser_url = browser_url.expect("Notice::Browser from OpenAuth");
    let parsed_auth = Url::parse(&browser_url).expect("parse OpenAuth URL");
    assert_eq!(parsed_auth.scheme(), "https");
    assert_eq!(parsed_auth.host_str(), Some("accounts.google.com"));
    assert_eq!(parsed_auth.path(), "/o/oauth2/v2/auth");
    let qp: BTreeMap<String, String> = parsed_auth.query_pairs().into_owned().collect();
    assert_eq!(
        qp.get("client_id").map(String::as_str),
        Some("loopback-client-999.apps.googleusercontent.com")
    );
    assert_eq!(qp.get("response_type").map(String::as_str), Some("code"));
    assert_eq!(
        qp.get("scope").map(String::as_str),
        Some("https://www.googleapis.com/auth/drive.readonly")
    );
    assert_eq!(
        qp.get("code_challenge_method").map(String::as_str),
        Some("S256")
    );
    assert!(qp.get("code_challenge").is_some_and(|c| c.len() >= 43));
    assert_eq!(qp.get("access_type").map(String::as_str), Some("offline"));
    assert_eq!(
        qp.get("prompt").map(String::as_str),
        Some("consent select_account")
    );
    let redirect_uri = qp.get("redirect_uri").expect("redirect_uri").clone();
    let expected_state = qp.get("state").expect("state").clone();
    assert!(
        redirect_uri.starts_with("http://127.0.0.1:") && redirect_uri.ends_with("/oauth/callback"),
        "unexpected loopback redirect_uri: {redirect_uri}"
    );

    // User-initiated `copy_loopback_url` button copies the exact active `OpenAuth` URL.
    let _ = session.send_user_event(
        PLUGIN_ID,
        HostEvent::Action {
            id: "copy_loopback_url".into(),
            value: None,
            snapshot: None,
        },
    );
    let mut copied_loopback = None;
    wait(|| {
        for act in poll_clean(&mut session).actions {
            if let ActionKind::CopyToClipboard { text } = act.kind {
                copied_loopback = Some(text);
            }
        }
        copied_loopback.is_some()
    });
    assert_eq!(copied_loopback.as_deref(), Some(browser_url.as_str()));

    // Wrong `state` on the live `127.0.0.1:<port>/oauth/callback` socket is rejected with 400.
    let bad_resp = send_loopback_oauth_callback(&redirect_uri, "state=forged_state&code=forged");
    assert!(
        bad_resp.starts_with("HTTP/1.1 400"),
        "expected 400 on CSRF state mismatch, got: {bad_resp}"
    );

    // Valid `state` with `error=access_denied` completes the 1-shot loopback listener cleanly
    // and surfaces a user-friendly status update & toast in the Wasm guest.
    let ok_resp = send_loopback_oauth_callback(
        &redirect_uri,
        &format!("state={expected_state}&error=access_denied"),
    );
    assert!(
        ok_resp.starts_with("HTTP/1.1 200"),
        "expected 200 on valid loopback callback, got: {ok_resp}"
    );
    assert!(!ok_resp.contains(&expected_state));

    let mut saw_denied_toast = false;
    wait(|| {
        for act in poll_clean(&mut session).actions {
            if let ActionKind::ShowToast { message } = act.kind
                && (message.contains("拒绝") || message.contains("access_denied"))
            {
                saw_denied_toast = true;
            }
        }
        saw_denied_toast
            && session
                .active_modal()
                .is_some_and(|(_, m)| widgets_find_link_url(&m.widgets).is_none())
    });

    session.shutdown();
    drop(session);
    host.shutdown();
    wait(|| host.host_bytes_used() == 0);
    assert_eq!(host.wasm_bytes_used(), 0);
}

#[test]
fn multi_account_persistence_virtual_hub_configure_remove_and_isolation_e2e() {
    let dir = TestDir::new("multi-account");
    let pkg_path = locate_or_pack_real_archive(&dir);
    let host_dir = dir.path().join("host");
    std::fs::create_dir_all(&host_dir).expect("create host dir");

    let vault = CredentialVault::in_memory();
    let host = PluginHost::open_in(&host_dir, vault.clone(), &[], false).expect("open_in");
    let (mut initial_session, _) = host.open_window(&[], "dark");
    let installation_id = install_gdrive_package(&mut initial_session, pkg_path);

    // Tear down initial window so we can seed 3 simultaneous Google accounts in persisted
    // state & `CredentialVault`, then verify cold-start multi-account restoration in Wasmtime.
    drop(initial_session);
    wait(|| host.control_stores_used() == 0);

    let alice_id = "gdrive-a11ce0000001";
    let alice_cred = "cred.000102030405060708090a0b0c0d0e0f";
    let bob_id = "gdrive-b0b000000002";
    let bob_cred = "cred.101112131415161718191a1b1c1d1e1f";
    let carol_id = "gdrive-ca2010000003";
    let carol_cred = "cred.202122232425262728292a2b2c2d2e2f";

    let accounts_state = json!({
        "schema": 1,
        "accounts": [
            {
                "account_id": alice_id,
                "email": "alice@gmail.com",
                "display_name": "Alice Personal",
                "permission_id": "perm-alice",
                "client_id": "alice-client.apps.googleusercontent.com",
                "auth_mode": "desktop_loopback",
                "default_root": { "kind": "hub" },
                "acknowledge_abuse": false,
                "credential_key": alice_cred,
                "needs_reauth": false
            },
            {
                "account_id": bob_id,
                "email": "bob@workspace.example",
                "display_name": "Bob Team Drive",
                "permission_id": "perm-bob",
                "client_id": "bob-client.apps.googleusercontent.com",
                "auth_mode": "refresh_token",
                "default_root": { "kind": "hub" },
                "acknowledge_abuse": true,
                "credential_key": bob_cred,
                "needs_reauth": false
            },
            {
                "account_id": carol_id,
                "email": "carol@temp.example",
                "display_name": "Carol Temp Token",
                "permission_id": "perm-carol",
                "client_id": "",
                "auth_mode": "access_token",
                "default_root": { "kind": "hub" },
                "acknowledge_abuse": false,
                "credential_key": carol_cred,
                "needs_reauth": false
            }
        ]
    });
    write_host_state_record(&host_dir, &installation_id, &accounts_state.to_string());

    let vault_scope = format!("plugin-v2.{installation_id}");
    vault
        .set_secret(
            &vault_scope,
            &format!("p.{alice_cred}"),
            Some(
                &json!({
                    "client_secret": "GOCSPX-alice",
                    "refresh_token": "1//alice-refresh",
                    "access_token": "ya29.alice-live",
                    "expires_at_epoch": 4_102_444_800u64
                })
                .to_string(),
            ),
        )
        .expect("seed Alice secret");
    vault
        .set_secret(
            &vault_scope,
            &format!("p.{bob_cred}"),
            Some(
                &json!({
                    "client_secret": "GOCSPX-bob",
                    "refresh_token": "1//bob-refresh",
                    "access_token": "ya29.bob-live",
                    "expires_at_epoch": 4_102_444_800u64
                })
                .to_string(),
            ),
        )
        .expect("seed Bob secret");
    // Carol holds an expired raw AccessToken (`expires_at_epoch: 1`, no `refresh_token`).
    vault
        .set_secret(
            &vault_scope,
            &format!("p.{carol_cred}"),
            Some(
                &json!({
                    "access_token": "ya29.carol-expired",
                    "expires_at_epoch": 1u64
                })
                .to_string(),
            ),
        )
        .expect("seed Carol secret");

    // Reopen window -> real Wasm guest loads all 3 accounts sequentially and publishes `SetSources`.
    let (mut session, _) = host.open_window(&[], "dark");
    wait(|| {
        let ready = session.is_ready(PLUGIN_ID);
        let _ = poll_clean(&mut session);
        ready && session.media_sources().len() == 3
    });

    {
        let sources: Vec<_> = session
            .media_sources()
            .into_iter()
            .map(|(pid, _, s)| {
                assert_eq!(pid, PLUGIN_ID);
                s.clone()
            })
            .collect();
        assert_eq!(sources[0].id, alice_id);
        assert_eq!(sources[0].name, "Alice Personal");
        assert_eq!(sources[0].subtitle.as_deref(), Some("alice@gmail.com"));
        assert_eq!(sources[0].icon.as_deref(), Some("globe"));
        assert_eq!(sources[0].badge.as_deref(), Some("GDrive"));
        assert!(sources[0].supports_search);
        assert!(!sources[0].requires_auth);
        assert!(sources[0].configurable);
        assert!(sources[0].removable);

        assert_eq!(sources[1].id, bob_id);
        assert_eq!(sources[1].name, "Bob Team Drive");
        assert_eq!(
            sources[1].subtitle.as_deref(),
            Some("bob@workspace.example")
        );
        assert_eq!(sources[1].badge.as_deref(), Some("GDrive"));

        assert_eq!(sources[2].id, carol_id);
        assert_eq!(sources[2].name, "Carol Temp Token");
    }

    // 1. Virtual hub (`v:hub`) browsing across Alice (`folder: None`) and Bob (`folder: Some("v:hub")`).
    let (_, req_alice_hub) = session
        .browse(
            PLUGIN_ID,
            BrowseTarget {
                source: alice_id.into(),
                folder: None,
                query: None,
                filters: BTreeMap::new(),
            },
        )
        .expect("browse Alice implicit hub");
    let page_alice = await_page(&mut session, req_alice_hub);
    assert_eq!(page_alice.source_id, alice_id);
    assert_eq!(page_alice.folder_id, None);
    assert!(page_alice.authenticated);
    let hub_ids: Vec<&str> = page_alice.entries.iter().map(|e| e.id.as_str()).collect();
    assert_eq!(
        hub_ids,
        vec!["v:mydrive", "v:shared", "v:starred", "v:drives"]
    );
    assert!(
        page_alice
            .entries
            .iter()
            .all(|e| e.kind == SourceEntryKind::Folder)
    );

    let (_, req_bob_hub) = session
        .browse(
            PLUGIN_ID,
            BrowseTarget {
                source: bob_id.into(),
                folder: Some("v:hub".into()),
                query: None,
                filters: BTreeMap::new(),
            },
        )
        .expect("browse Bob explicit v:hub");
    let page_bob = await_page(&mut session, req_bob_hub);
    assert_eq!(page_bob.source_id, bob_id);
    assert_eq!(page_bob.folder_id.as_deref(), Some("v:hub"));
    assert_eq!(page_bob.entries.len(), 4);

    // 2. Browsing `v:mydrive` on Carol's expired raw AccessToken account reads `CredentialVault`,
    // checks `host_clock`, returns an unauthenticated `SourcePage`, and flags ONLY Carol `requires_auth`.
    let (_, req_carol_mydrive) = session
        .browse(
            PLUGIN_ID,
            BrowseTarget {
                source: carol_id.into(),
                folder: Some("v:mydrive".into()),
                query: None,
                filters: BTreeMap::new(),
            },
        )
        .expect("browse Carol v:mydrive");
    let page_carol = await_page(&mut session, req_carol_mydrive);
    assert_eq!(page_carol.source_id, carol_id);
    assert_eq!(page_carol.folder_id.as_deref(), Some("v:mydrive"));
    assert!(!page_carol.authenticated);
    assert!(
        page_carol
            .auth_hint
            .as_deref()
            .is_some_and(|h| h.contains("Access Token"))
    );

    wait(|| {
        let _ = poll_clean(&mut session);
        session
            .media_sources()
            .iter()
            .any(|(_, _, s)| s.id == carol_id && s.requires_auth)
    });
    // Alice and Bob remain healthy and isolated!
    for healthy_id in [alice_id, bob_id] {
        assert!(
            session
                .media_sources()
                .iter()
                .any(|(_, _, s)| s.id == healthy_id && !s.requires_auth)
        );
    }

    // 3. `manage_accounts` modal lists all 3 accounts with accurate status badges.
    let _ = session.send_user_event(
        PLUGIN_ID,
        HostEvent::Command {
            id: "manage_accounts".into(),
            snapshot: None,
        },
    );
    wait(|| {
        let _ = poll_clean(&mut session);
        session
            .active_modal()
            .is_some_and(|(pid, m)| pid == PLUGIN_ID && m.id == "gdrive.manage")
    });
    {
        let (_, manage) = session.active_modal().expect("gdrive.manage");
        assert!(widgets_contain_text(&manage.widgets, "3 / 24"));
        assert!(widgets_contain_text(&manage.widgets, "Alice Personal"));
        assert!(widgets_contain_text(&manage.widgets, "PKCE 一键"));
        assert!(widgets_contain_text(&manage.widgets, "Bob Team Drive"));
        assert!(widgets_contain_text(&manage.widgets, "允许风险文件"));
        assert!(widgets_contain_text(&manage.widgets, "Carol Temp Token"));
        assert!(widgets_contain_text(&manage.widgets, "需重新登录"));
    }

    // 4. Configure Alice (`SourceManageAction::Configure` -> `settings_only` `ModalSubmit`)
    // without disturbing Bob or Carol.
    let _ = session.send_user_event(
        PLUGIN_ID,
        HostEvent::SourceManage {
            source_id: alice_id.into(),
            action: SourceManageAction::Configure,
        },
    );
    wait(|| {
        let _ = poll_clean(&mut session);
        session
            .active_modal()
            .is_some_and(|(_, m)| m.id == "gdrive.account" && m.title.contains("Alice Personal"))
    });
    let _ = session.send_user_event(
        PLUGIN_ID,
        HostEvent::ModalSubmit {
            id: "gdrive.account".into(),
            values: BTreeMap::from([
                ("mode".into(), "settings_only".into()),
                ("display_name".into(), "Alice Media Library".into()),
                ("default_root".into(), "hub".into()),
                ("acknowledge_abuse".into(), "true".into()),
            ]),
        },
    );
    let mut saw_prefs_toast = false;
    wait(|| {
        for act in poll_clean(&mut session).actions {
            if let ActionKind::ShowToast { message } = act.kind
                && message.contains("已保存")
            {
                saw_prefs_toast = true;
            }
        }
        saw_prefs_toast
            && session.active_modal().is_none()
            && session
                .media_sources()
                .iter()
                .any(|(_, _, s)| s.id == alice_id && s.name == "Alice Media Library")
    });

    // 5. Open Configure on Alice (`editing = Some(alice_id)`), then dispatch `SourceManageAction::Remove`:
    // verifies serialized state write + vault secret deletion + stale modal edit protection.
    let _ = session.send_user_event(
        PLUGIN_ID,
        HostEvent::SourceManage {
            source_id: alice_id.into(),
            action: SourceManageAction::Configure,
        },
    );
    wait(|| {
        let _ = poll_clean(&mut session);
        session
            .active_modal()
            .is_some_and(|(_, m)| m.id == "gdrive.account")
    });

    let _ = session.send_user_event(
        PLUGIN_ID,
        HostEvent::SourceManage {
            source_id: alice_id.into(),
            action: SourceManageAction::Remove,
        },
    );
    wait(|| {
        let _ = poll_clean(&mut session);
        session.media_sources().len() == 2
            && vault
                .try_get_secret(&vault_scope, &format!("p.{alice_cred}"))
                .expect("query Alice vault key")
                .is_none()
    });
    // Bob's and Carol's vault keys must remain completely untouched!
    assert!(
        vault
            .try_get_secret(&vault_scope, &format!("p.{bob_cred}"))
            .expect("query Bob vault key")
            .is_some()
    );
    assert!(
        vault
            .try_get_secret(&vault_scope, &format!("p.{carol_cred}"))
            .expect("query Carol vault key")
            .is_some()
    );

    // Submitting a stale `settings_only` form after Alice was removed must NOT resurrect Alice.
    let _ = session.send_user_event(
        PLUGIN_ID,
        HostEvent::ModalSubmit {
            id: "gdrive.account".into(),
            values: BTreeMap::from([
                ("mode".into(), "settings_only".into()),
                ("display_name".into(), "Resurrected Alice".into()),
            ]),
        },
    );
    let mut saw_missing_edit_toast = false;
    wait(|| {
        for act in poll_clean(&mut session).actions {
            if let ActionKind::ShowToast { message } = act.kind
                && message.contains("未找到")
            {
                saw_missing_edit_toast = true;
            }
        }
        saw_missing_edit_toast
    });
    assert_eq!(session.media_sources().len(), 2);

    // 6. Remove Carol via the `gdrive.manage` dashboard button (`remove.<carol_id>`),
    // verifying `gdrive.manage` refreshes in-place (`1 / 24`) and wipes Carol's vault key.
    let _ = session.send_user_event(
        PLUGIN_ID,
        HostEvent::Command {
            id: "manage_accounts".into(),
            snapshot: None,
        },
    );
    wait(|| {
        let _ = poll_clean(&mut session);
        session.active_modal().is_some_and(|(_, m)| {
            m.id == "gdrive.manage" && widgets_contain_text(&m.widgets, "2 / 24")
        })
    });
    let _ = session.send_user_event(
        PLUGIN_ID,
        HostEvent::Action {
            id: format!("remove.{carol_id}"),
            value: None,
            snapshot: None,
        },
    );
    wait(|| {
        let _ = poll_clean(&mut session);
        session.media_sources().len() == 1
            && vault
                .try_get_secret(&vault_scope, &format!("p.{carol_cred}"))
                .expect("query Carol vault key")
                .is_none()
            && session.active_modal().is_some_and(|(_, m)| {
                m.id == "gdrive.manage" && widgets_contain_text(&m.widgets, "1 / 24")
            })
    });
    assert!(
        vault
            .try_get_secret(&vault_scope, &format!("p.{bob_cred}"))
            .expect("query Bob vault key after Carol removal")
            .is_some()
    );

    // 7. Close and reopen `WindowSession` -> verifies persisted disk state restores only Bob.
    drop(session);
    wait(|| host.control_stores_used() == 0);

    let (mut reopened, _) = host.open_window(&[], "dark");
    wait(|| {
        let ready = reopened.is_ready(PLUGIN_ID);
        let _ = poll_clean(&mut reopened);
        ready && reopened.media_sources().len() == 1
    });
    let remaining_ids: Vec<String> = reopened
        .media_sources()
        .into_iter()
        .map(|(_, _, s)| s.id.clone())
        .collect();
    assert_eq!(remaining_ids, vec![bob_id.to_string()]);

    reopened.shutdown();
    drop(reopened);
    host.shutdown();
    wait(|| host.host_bytes_used() == 0);
}

#[test]
fn corrupt_persisted_state_fails_closed_without_overwriting_disk_file() {
    let dir = TestDir::new("fail-closed");
    let pkg_path = locate_or_pack_real_archive(&dir);
    let host_dir = dir.path().join("host");
    std::fs::create_dir_all(&host_dir).expect("create host dir");

    let host =
        PluginHost::open_in(&host_dir, CredentialVault::in_memory(), &[], false).expect("open_in");
    let (mut initial, _) = host.open_window(&[], "dark");
    let installation_id = install_gdrive_package(&mut initial, pkg_path);
    drop(initial);
    wait(|| host.control_stores_used() == 0);

    let corrupt_payload = "{\"schema\":999,\"accounts\":\"corrupted-do-not-overwrite\"}";
    write_host_state_record(&host_dir, &installation_id, corrupt_payload);
    let state_file = host_dir
        .join("plugin-v2-state")
        .join(format!("{installation_id}.json"));
    let original_bytes = std::fs::read(&state_file).expect("read seeded corrupt state file");

    let (mut session, _) = host.open_window(&[], "dark");
    let mut saw_invalid_arg = false;
    wait(|| {
        for notice in session.poll().notices {
            if let Notice::Error {
                plugin,
                code: ErrorCode::InvalidArgument,
                ..
            } = notice
                && plugin.as_deref() == Some(PLUGIN_ID)
            {
                saw_invalid_arg = true;
            }
        }
        saw_invalid_arg
            || session.list().iter().any(|p| {
                p.id == PLUGIN_ID && p.status == PluginStatus::Failed(ErrorCode::InvalidArgument)
            })
    });

    // Subsequent user events must never overwrite the corrupt file on disk.
    let _ = session.send_user_event(
        PLUGIN_ID,
        HostEvent::Command {
            id: "add_account".into(),
            snapshot: None,
        },
    );
    let _ = session.poll();

    session.shutdown();
    drop(session);
    host.shutdown();
    wait(|| host.host_bytes_used() == 0);

    let after_bytes = std::fs::read(&state_file).expect("read state file after shutdown");
    assert_eq!(
        after_bytes, original_bytes,
        "fail-closed invariant violated: corrupt state file was modified"
    );
}
