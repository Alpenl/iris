use super::*;
use crate::{GithubInstall, Notice, PluginUpdaterConfig, PluginUpdaterHandle};
use iris_api::v2::Capability;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::thread;

const TEST_TOKEN: &str = "mock-app-token";

fn serve(responses: Vec<(u16, Vec<u8>)>) -> (String, thread::JoinHandle<Vec<String>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let worker = thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(8);
        let mut requests = Vec::new();
        for (status, body) in responses {
            let mut stream = loop {
                match listener.accept() {
                    Ok((stream, _)) => break stream,
                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(Instant::now() < deadline, "expected another request");
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(err) => panic!("{err}"),
                }
            };
            stream.set_nonblocking(false).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let mut reader = BufReader::new(&mut stream);
            let mut request = String::new();
            while !request.ends_with("\r\n\r\n") {
                assert!(reader.read_line(&mut request).unwrap() > 0);
            }
            assert!(request.contains(&format!("Authorization: Bearer {TEST_TOKEN}\r\n")));
            let redirect = if status == 302 {
                "Location: /other?token=example\r\n"
            } else {
                ""
            };
            write!(
                stream,
                "HTTP/1.1 {status} Test\r\n{redirect}Content-Length: {}\r\n\r\n",
                body.len()
            )
            .unwrap();
            stream.write_all(&body).unwrap();
            requests.push(request);
        }
        requests
    });
    (url, worker)
}

fn repo(owner: &str, name: &str, private: bool) -> Value {
    json!({"name":name, "private":private, "owner":{"login":owner,"type":"User"}})
}

fn organization_repo(owner: &str, name: &str) -> Value {
    json!({"name":name, "private":true, "owner":{"login":owner,"type":"Organization"},
           "permissions":{"pull":true,"push":false}})
}

fn asset(id: u64, name: &str, digest: &str) -> Value {
    json!({"id":id,"name":name,"state":"uploaded","size":2,"digest":format!("sha256:{digest}"),
           "url":"https://unauthorized.invalid/untrusted", "browser_download_url":"http://127.0.0.1:9999/"})
}

fn release(assets: Vec<Value>) -> Vec<u8> {
    serde_json::to_vec(
        &json!({"tag_name":"v2.3.4","draft":false,"prerelease":false,"assets":assets}),
    )
    .unwrap()
}

fn plugin_archive() -> Vec<u8> {
    let manifest = serde_json::to_vec(&json!({
        "id":"test.private", "name":"Private fixture", "version":"2.3.4",
        "api_version":iris_api::PLUGIN_API_VERSION, "protocol":2, "abi":2,
        "entry":"plugin.wasm", "permissions":[Capability::Notifications],
    }))
    .unwrap();
    let wasm = wat::parse_str(
        r#"(module
            (memory (export "memory") 1 4)
            (data (i32.const 1024) "\7b\22ok\22:[]\7d")
            (func (export "iris_abi_version") (result i32) i32.const 2)
            (func (export "iris_alloc") (param i32) (result i32) i32.const 2048)
            (func (export "iris_dealloc") (param i32 i32))
            (func (export "iris_on_event") (param i32 i32) (result i64)
                i64.const 4398046511113)
        )"#,
    )
    .unwrap();
    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    for (name, bytes) in [("plugin.json", manifest), ("plugin.wasm", wasm)] {
        zip.start_file(name, zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(&bytes).unwrap();
    }
    zip.finish().unwrap().into_inner()
}

fn wait_for_notice<T>(
    window: &mut crate::WindowSession,
    mut select: impl FnMut(Notice) -> Option<T>,
) -> T {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        for notice in window.poll().notices {
            if let Notice::Error { code, .. } = &notice {
                panic!("unexpected plugin host error: {code:?}");
            }
            if let Some(result) = select(notice) {
                return result;
            }
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for plugin host"
        );
        thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn private_release_download_requires_review_and_installs_without_credentials_or_update_source() {
    let archive = plugin_archive();
    let sha =
        crate::installation::hex(ring::digest::digest(&ring::digest::SHA256, &archive).as_ref());
    let mut candidate = asset(42, "my-release.irisplugin", &sha);
    candidate["size"] = json!(archive.len());
    let (url, worker) = serve(vec![
        (
            200,
            serde_json::to_vec(&[organization_repo("iris-plugins", "secret-demo")]).unwrap(),
        ),
        (200, release(vec![candidate])),
        (200, archive.clone()),
    ]);
    let cancel = CancelToken::new();
    let api = GithubApi {
        token: TEST_TOKEN,
        base: &url,
        cancel: &cancel,
    };
    let [plugin]: [PrivatePlugin; 1] = api.list("alice").unwrap().try_into().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let handle = PluginUpdaterHandle::new(
        PluginUpdaterConfig::default(),
        Some(std::sync::Arc::new(move || {
            let _ = tx.send(());
        })),
    );
    let receipt = handle
        .start_install(GithubInstall::Private {
            plugin,
            token: TEST_TOKEN.into(),
            session_cancel: cancel,
        })
        .unwrap();
    rx.recv_timeout(Duration::from_secs(10)).unwrap();
    let (bytes, source) = receipt.take_result().unwrap().unwrap();
    assert_eq!(bytes, archive);
    assert!(source.is_none());
    assert!(handle.drain_events(32).is_empty());
    handle.shutdown();
    let requests = worker.join().unwrap();
    assert!(requests[1].starts_with("GET /repos/iris-plugins/secret-demo/releases/latest "));
    assert!(requests[2].starts_with("GET /repos/iris-plugins/secret-demo/releases/assets/42 "));

    let root = std::env::temp_dir().join(format!(
        "iris-private-release-{}",
        crate::installation::random_identity().unwrap()
    ));
    std::fs::create_dir_all(&root).unwrap();
    let host = crate::PluginHost::open_in(
        &root,
        iris_core::vault::CredentialVault::in_memory(),
        &[],
        false,
    )
    .unwrap();
    let (mut window, _wake) = host.open_window(&[], "graphite");
    let id = window.review_github_package(bytes, source).unwrap();
    let review = wait_for_notice(&mut window, |notice| match notice {
        Notice::Review(review) if review.id == id => Some(review),
        _ => None,
    });
    assert_eq!(review.manifest.id, "test.private");
    assert!(
        review
            .manifest
            .permissions
            .contains(&Capability::Notifications)
    );
    assert!(review.github.is_none());
    assert_eq!(host.telemetry().wasm_instantiations, 0);
    assert_eq!(host.telemetry().guest_entry_calls, 0);
    let file = root.join("plugins-v2/installed/test.private.json");
    assert!(!file.exists());

    let grants = BTreeSet::from([Capability::Notifications]);
    window.approve_review(id, grants.clone(), false).unwrap();
    let installed = wait_for_notice(&mut window, |notice| match notice {
        Notice::Installed(installed) => Some(installed),
        _ => None,
    });
    assert_eq!(installed.digest, review.digest);
    assert!(installed.github.is_none());
    assert_eq!(installed.grants, grants);
    let persisted = std::fs::read_to_string(file).unwrap();
    assert_eq!(
        serde_json::from_str::<crate::Installed>(&persisted).unwrap(),
        installed
    );
    for secret in [
        TEST_TOKEN,
        "alice",
        "iris-plugins",
        "secret-demo",
        "my-release.irisplugin",
        url.as_str(),
    ] {
        assert!(!persisted.contains(secret));
    }
    assert_eq!(
        std::fs::read(root.join("plugins-v2/objects").join(&installed.object)).unwrap(),
        archive
    );
    window.shutdown();
    host.shutdown();
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn discovery_scopes_private_releases_by_owner_and_downloads_the_selected_verified_asset() {
    let mut first = vec![repo("Alice", "public", false); PAGE_SIZE];
    first[0] = repo("Bob", "other-owner", true);
    first[1] = repo("Alice", "../traveler", true);
    first[2] = repo("Alice", "no-release", true);
    first[3] = organization_repo("../other", "invalid-owner");
    first[4] = organization_repo("iris-plugins", "public");
    first[4]["private"] = json!(false);
    first[5] = repo("alice", "invalid-type", true);
    first[5]["owner"]["type"] = json!("Bot");
    let second = vec![
        repo("Alice", "private-plugin", true),
        repo("ALICE", "PRIVATE-PLUGIN", true),
        organization_repo("iris-plugins", "private-plugin"),
        organization_repo("IRIS-PLUGINS", "PRIVATE-PLUGIN"),
    ];
    let sha = "2689367b205c16ce32ed4200942b8b8b1e262dfc70d9bc9fbc77c49699a4f1df";
    let (url, worker) = serve(vec![
        (200, serde_json::to_vec(&first).unwrap()),
        (404, "".into()),
        (200, serde_json::to_vec(&second).unwrap()),
        (
            200,
            release(vec![
                asset(42, "ok.irisplugin", sha),
                asset(43, "alias.irisplugin", sha),
                asset(44, "second.irisplugin", &"a".repeat(64)),
                asset(45, "other.zip", &"b".repeat(64)),
                asset(46, "../bad.irisplugin", &"c".repeat(64)),
                asset(47, "empty.irisplugin", ""),
            ]),
        ),
        (200, release(vec![asset(47, "org.irisplugin", sha)])),
        (200, "ok".into()),
        (200, "ok".into()),
        (302, "".into()),
    ]);
    let cancel = CancelToken::new();
    let api = GithubApi {
        token: TEST_TOKEN,
        base: &url,
        cancel: &cancel,
    };
    let plugins = api.list("alice").unwrap();
    assert_eq!(plugins.len(), 3);
    assert_eq!(plugins[0].owner(), "alice");
    assert_eq!(plugins[0].repo(), "private-plugin");
    assert_eq!(plugins[0].tag(), "v2.3.4");
    assert_eq!(plugins[0].filename(), "ok.irisplugin");
    assert_eq!(plugins[1].filename(), "second.irisplugin");
    assert_eq!(plugins[2].owner(), "iris-plugins");
    assert_eq!(plugins[2].repo(), "private-plugin");
    assert_eq!(plugins[2].filename(), "org.irisplugin");
    assert!(!format!("{plugins:?}").contains(TEST_TOKEN));
    assert_eq!(api.download(&plugins[0]).unwrap(), b"ok");
    let mismatch = api.download(&plugins[1]).unwrap_err();
    assert!(mismatch.contains("SHA-256"));
    let denied = api.download(&plugins[0]).unwrap_err();
    assert!(!denied.contains("example"));
    assert!(!denied.contains(TEST_TOKEN));
    let requests = worker.join().unwrap();
    assert!(
        requests[0].starts_with(
            "GET /user/repos?visibility=private&affiliation=owner,organization_member&per_page=30&page=1 "
        )
    );
    assert!(requests[1].starts_with("GET /repos/alice/no-release/releases/latest "));
    assert!(
        requests[2].starts_with(
            "GET /user/repos?visibility=private&affiliation=owner,organization_member&per_page=30&page=2 "
        )
    );
    assert!(requests[3].starts_with("GET /repos/alice/private-plugin/releases/latest "));
    assert!(requests[4].starts_with("GET /repos/iris-plugins/private-plugin/releases/latest "));
    assert!(requests[5].starts_with("GET /repos/alice/private-plugin/releases/assets/42 "));
    assert!(requests[6].starts_with("GET /repos/alice/private-plugin/releases/assets/44 "));
    assert!(requests[5].contains("Accept: application/octet-stream\r\n"));
    assert!(requests[3].contains("Accept: application/vnd.github+json\r\n"));

    let session_cancel = CancelToken::new();
    session_cancel.cancel();
    let handle = PluginUpdaterHandle::new(PluginUpdaterConfig::default(), None);
    assert!(
        handle
            .start_install(GithubInstall::Private {
                plugin: plugins[0].clone(),
                token: TEST_TOKEN.into(),
                session_cancel,
            })
            .is_err()
    );
    assert!(!handle.is_busy());
}

#[test]
fn private_discovery_rejects_redirects_bad_data_and_overflow_and_classifies_logout() {
    use PrivatePluginError::*;
    let (url, worker) = serve(vec![
        (401, "".into()),
        (302, "".into()),
        (200, "{".into()),
        (
            200,
            serde_json::to_vec(&vec![repo("alice", "overflow", true); PAGE_SIZE + 1]).unwrap(),
        ),
    ]);
    let cancel = CancelToken::new();
    let api = GithubApi {
        token: TEST_TOKEN,
        base: &url,
        cancel: &cancel,
    };
    assert_eq!(api.list("alice"), Err(Unauthorized));
    assert_eq!(api.list("alice"), Err(Unavailable));
    assert_eq!(api.list("alice"), Err(Unavailable));
    assert_eq!(api.list("alice"), Err(Limit));
    worker.join().unwrap();
    cancel.cancel();
    assert_eq!(
        list_private_plugins(TEST_TOKEN, "alice", &cancel),
        Err(Cancelled)
    );
}

#[test]
fn logout_removes_queued_private_download_and_wakes_owner_while_worker_is_busy() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let handle = PluginUpdaterHandle::new(
        PluginUpdaterConfig {
            registry_url: format!("http://{}/registry.json", listener.local_addr().unwrap()),
            allow_loopback_http: true,
            ..PluginUpdaterConfig::default()
        },
        Some(std::sync::Arc::new(move || {
            let _ = tx.send(());
        })),
    );
    assert!(handle.start_registry_fetch());
    let deadline = Instant::now() + Duration::from_secs(5);
    let (_blocked_registry, _) = loop {
        if let Ok(pair) = listener.accept() {
            break pair;
        }
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(5));
    };
    let session_cancel = CancelToken::new();
    let receipt = handle
        .start_install(GithubInstall::Private {
            plugin: PrivatePlugin {
                owner: "alice".into(),
                repo: "my-plugin".into(),
                tag: "v1".into(),
                filename: "sample.irisplugin".into(),
                asset_id: 1,
                sha256: "a".repeat(64),
                test_api_base: "http://127.0.0.1:1".into(),
            },
            token: TEST_TOKEN.into(),
            session_cancel: session_cancel.clone(),
        })
        .unwrap();
    assert!(handle.installing_spec().is_some());
    session_cancel.cancel();
    rx.recv_timeout(Duration::from_secs(1)).unwrap();
    assert!(matches!(receipt.take_result(), Some(Err(_))));
    assert!(handle.installing_spec().is_none());
    assert!(handle.is_busy(), "registry must still be active");
    handle.shutdown();
}
