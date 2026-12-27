use super::*;
use std::{
    io::{Cursor, Read, Write},
    net::TcpListener,
    time::{Duration, Instant},
};

fn malformed_archive() -> Vec<u8> {
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    zip.start_file("plugin.json", zip::write::SimpleFileOptions::default())
        .unwrap();
    zip.write_all(br#"{"id":"test.example","name":"test","version":"2.0.0","api_version":"0.0.3","protocol":2,"abi":2,"entry":"plugin.wasm"}"#)
        .unwrap();
    zip.start_file("plugin.wasm", zip::write::SimpleFileOptions::default())
        .unwrap();
    zip.write_all(b"wasm").unwrap();
    let valid = zip.finish().unwrap().into_inner();
    assert!(Package::from_zip(&valid, Provenance::User).is_ok());
    // The ZIP reader repairs offsets for prepended data; preflight rejects them.
    let bytes = [b"x".as_slice(), &valid].concat();
    let mut archive = zip::ZipArchive::new(Cursor::new(&bytes)).unwrap();
    assert!(archive.by_name("plugin.json").is_ok());
    assert!(matches!(
        Package::from_zip(&bytes, Provenance::User),
        Err(ErrorCode::InvalidArgument)
    ));
    bytes
}

#[test]
fn prepended_archive_is_accepted_only_by_zip_decoder() {
    malformed_archive();
}

fn with_release(check: impl FnOnce(&PluginUpdaterConfig)) {
    with_release_bytes(malformed_archive(), check);
}

fn with_release_bytes(bytes: Vec<u8>, check: impl FnOnce(&PluginUpdaterConfig)) {
    with_dated_release(bytes, None, check)
}

fn with_dated_release(
    bytes: Vec<u8>,
    dates: Option<(&'static str, &'static str)>,
    check: impl FnOnce(&PluginUpdaterConfig),
) {
    let sha: String = ring::digest::digest(&ring::digest::SHA256, &bytes)
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let sums = format!("{sha}  test.example-v2.0.0.irisplugin\n");
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let url = format!("{base}/test.example-v2.0.0.irisplugin");
    let server = std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut requests = Vec::new();
        while requests.len() < if dates.is_some() { 4 } else { 2 } {
            assert!(Instant::now() < deadline, "missing download request");
            let (mut stream, _) = match listener.accept() {
                Ok(connection) => connection,
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(5));
                    continue;
                }
                Err(err) => panic!("{err}"),
            };
            stream.set_nonblocking(false).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                let mut byte = [0];
                stream.read_exact(&mut byte).unwrap();
                request.push(byte[0]);
                assert!(request.len() < 8192);
            }
            let request = String::from_utf8(request).unwrap();
            let path = request.split_whitespace().nth(1).unwrap().to_owned();
            let doc;
            let body = if path.starts_with("/repos/") {
                let (old, new) = dates.unwrap();
                let (tag, date, digest) = match path.as_str() {
                    "/repos/test/example/releases/latest" => ("v2.0.0", new, sha.clone()),
                    "/repos/test/example/releases/tags/v3.0.0" => ("v3.0.0", old, "0".repeat(64)),
                    _ => panic!("unexpected {path}"),
                };
                doc = serde_json::json!({"tag_name":tag,"published_at":date,
                    "assets":[{"name":"test.example.irisplugin","digest":format!("sha256:{digest}"),"browser_download_url":url}]}).to_string();
                doc.as_bytes()
            } else if path.ends_with("/SHA256SUMS") {
                sums.as_bytes()
            } else {
                assert!(path.ends_with("/test.example-v2.0.0.irisplugin"));
                bytes.as_slice()
            };
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            )
            .unwrap();
            stream.write_all(body).unwrap();
            requests.push(path);
        }
        requests
    });
    check(&PluginUpdaterConfig {
        github_web_base: base.clone(),
        github_api_base: base,
        allow_loopback_http: true,
        ..PluginUpdaterConfig::default()
    });
    let requests = server.join().unwrap();
    assert!(requests[0].ends_with("/SHA256SUMS"));
    assert!(requests[1].ends_with(".irisplugin"));
}

#[test]
fn install_fetch_rejects_zip_accepted_by_decoder_but_not_preflight() {
    with_release(|config| {
        let spec = GithubPluginSpec {
            owner: "test".into(),
            repo: "example".into(),
            target: GithubPluginTarget::Latest,
            asset_hint: None,
        };
        assert_eq!(
            execute_install_fetch(&spec, config, &CancelToken::new()).unwrap_err(),
            package_error(ErrorCode::InvalidArgument)
        );
    });
}

#[test]
fn update_check_rejects_zip_accepted_by_decoder_but_not_preflight() {
    with_release(|config| {
        let target = GithubCheckTarget {
            plugin_id: "test.example".into(),
            plugin_name: "test".into(),
            current_version: Some("1.0.0".into()),
            source: GithubSourceRecord {
                owner: "test".into(),
                repo: "example".into(),
                pinned_tag: None,
                published_after_archive: None,
                release_tag: Some("v1.0.0".into()),
                archive_sha256: Some("0".repeat(64)),
                auto_update: true,
            },
        };
        assert_eq!(
            execute_single_update_check(&target, true, config, &CancelToken::new()).unwrap_err(),
            package_error(ErrorCode::InvalidArgument)
        );
    });
}

#[test]
fn api_incompatibility_skips_background_update_and_errors_on_manual_and_install() {
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let opts = zip::write::SimpleFileOptions::default();
    zip.start_file("plugin.json", opts).unwrap();
    zip.write_all(br#"{"id":"test.example","name":"test","version":"2.0.0","api_version":"9.0.0","protocol":2,"abi":2,"entry":"plugin.wasm"}"#)
        .unwrap();
    zip.start_file("plugin.wasm", opts).unwrap();
    zip.write_all(b"wasm").unwrap();
    let archive_bytes = zip.finish().unwrap().into_inner();

    let make_target = || GithubCheckTarget {
        plugin_id: "test.example".into(),
        plugin_name: "test".into(),
        current_version: Some("1.0.0".into()),
        source: GithubSourceRecord {
            owner: "test".into(),
            repo: "example".into(),
            pinned_tag: None,
            published_after_archive: None,
            release_tag: Some("v1.0.0".into()),
            archive_sha256: Some("0".repeat(64)),
            auto_update: true,
        },
    };

    // 1. Fresh install rejects incompatible api_version with localized diagnostic message.
    with_release_bytes(archive_bytes.clone(), |config| {
        let spec = GithubPluginSpec {
            owner: "test".into(),
            repo: "example".into(),
            target: GithubPluginTarget::Latest,
            asset_hint: None,
        };
        let err = execute_install_fetch(&spec, config, &CancelToken::new()).unwrap_err();
        assert!(err.contains("9.0.0") && err.contains(iris_api::PLUGIN_API_VERSION));
    });

    // 2. Background check (!manual) skips incompatible api_version cleanly (`Ok(None)`).
    with_release_bytes(archive_bytes.clone(), |config| {
        let res = execute_single_update_check(&make_target(), false, config, &CancelToken::new())
            .expect("background check should not fail on incompatible api_version");
        assert!(res.is_none());
    });

    // 3. Manual check surfaces localized incompatibility error.
    with_release_bytes(archive_bytes, |config| {
        let err = execute_single_update_check(&make_target(), true, config, &CancelToken::new())
            .unwrap_err();
        assert!(err.contains("9.0.0") && err.contains(iris_api::PLUGIN_API_VERSION));
    });

    // 4. Archive missing `api_version` reports clear incompatibility via `check_api_compatibility`
    //    and skips cleanly on background checks.
    let mut missing_api_zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let opts = zip::write::SimpleFileOptions::default();
    missing_api_zip.start_file("plugin.json", opts).unwrap();
    missing_api_zip
        .write_all(br#"{"id":"test.example","name":"test","version":"2.0.0","protocol":2,"abi":2,"entry":"plugin.wasm"}"#)
        .unwrap();
    missing_api_zip.start_file("plugin.wasm", opts).unwrap();
    missing_api_zip.write_all(b"wasm").unwrap();
    let missing_api_bytes = missing_api_zip.finish().unwrap().into_inner();

    with_release_bytes(missing_api_bytes.clone(), |config| {
        let spec = GithubPluginSpec {
            owner: "test".into(),
            repo: "example".into(),
            target: GithubPluginTarget::Latest,
            asset_hint: None,
        };
        let err = execute_install_fetch(&spec, config, &CancelToken::new()).unwrap_err();
        assert!(
            err.contains("api_version") && err.contains(iris_api::PLUGIN_API_VERSION),
            "unexpected missing api_version install error: {err}"
        );
    });
    with_release_bytes(missing_api_bytes.clone(), |config| {
        let res = execute_single_update_check(&make_target(), false, config, &CancelToken::new())
            .expect("background check should skip missing api_version archive cleanly");
        assert!(res.is_none());
    });
    with_release_bytes(missing_api_bytes, |config| {
        let err = execute_single_update_check(&make_target(), true, config, &CancelToken::new())
            .unwrap_err();
        assert!(
            err.contains("api_version") && err.contains(iris_api::PLUGIN_API_VERSION),
            "unexpected missing api_version manual update error: {err}"
        );
    });
}

#[test]
fn github_spec_matches_same_package_distinguishes_asset_hints() {
    use super::super::spec::parse_github_plugin_spec;

    let a1 = parse_github_plugin_spec(
        "https://github.com/Alpenl/iris/releases/download/example-plugins-v1/example.daylight-studio.irisplugin",
    )
    .unwrap();
    let a2 = parse_github_plugin_spec(
        "https://github.com/alpenl/IRIS/releases/download/example-plugins-v1/example.daylight-studio.irisplugin",
    )
    .unwrap();
    let b = parse_github_plugin_spec(
        "https://github.com/Alpenl/iris/releases/download/example-plugins-v1/example.nordic-glass.irisplugin",
    )
    .unwrap();

    assert!(a1.matches_same_package(&a2));
    assert!(!a1.matches_same_package(&b));
}

#[test]
fn cancelled_queued_download_releases_its_slot_before_the_worker_resumes() {
    let handle = PluginUpdaterHandle::new(PluginUpdaterConfig::default(), None);
    handle.queue.lock().unwrap().worker_running = true;
    let spec = GithubPluginSpec {
        owner: "Owner".into(),
        repo: "iris".into(),
        target: GithubPluginTarget::Tag("v1".into()),
        asset_hint: None,
    };
    let start = || {
        handle
            .start_install(GithubInstall::Public(spec.clone()))
            .unwrap()
    };
    for _ in 0..10 {
        let download = start();
        assert!(handle.is_install_in_flight(&spec));
        drop(download);
        assert!(handle.installing_spec().is_none());
        assert!(!handle.is_install_in_flight(&spec));
    }
    assert!(handle.queue.lock().unwrap().jobs.is_empty());
}

#[test]
fn start_install_rejects_duplicate_in_flight_and_queued_specs() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let (accepted_tx, accepted_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let server = std::thread::spawn(move || {
        if let Ok((stream, _)) = listener.accept() {
            let _ = accepted_tx.send(());
            let _ = release_rx.recv_timeout(Duration::from_secs(5));
            drop(stream);
        }
    });

    let handle = PluginUpdaterHandle::new(
        PluginUpdaterConfig {
            github_web_base: base.clone(),
            github_api_base: base,
            allow_loopback_http: true,
            ..PluginUpdaterConfig::default()
        },
        None,
    );

    let spec_a = GithubPluginSpec {
        owner: "Alpenl".into(),
        repo: "iris".into(),
        target: GithubPluginTarget::Tag("example-plugins-v1".into()),
        asset_hint: Some("example.daylight-studio.irisplugin".into()),
    };
    let spec_a_case = GithubPluginSpec {
        owner: "alpenl".into(),
        repo: "IRIS".into(),
        target: GithubPluginTarget::Tag("example-plugins-v1".into()),
        asset_hint: Some("example.daylight-studio.irisplugin".into()),
    };
    let spec_b = GithubPluginSpec {
        owner: "Alpenl".into(),
        repo: "iris".into(),
        target: GithubPluginTarget::Tag("example-plugins-v1".into()),
        asset_hint: Some("example.nordic-glass.irisplugin".into()),
    };

    let _a = handle
        .start_install(GithubInstall::Public(spec_a.clone()))
        .unwrap();
    assert!(handle.is_install_in_flight(&spec_a));
    // Wait until worker has popped spec_a into `active_install` and connected to server.
    accepted_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("worker should start fetching spec_a");
    assert!(handle.is_install_in_flight(&spec_a_case));
    assert!(
        handle
            .start_install(GithubInstall::Public(spec_a_case))
            .is_err()
    );

    // A distinct sibling asset on the same tag can still be queued once, but not duplicated.
    assert!(!handle.is_install_in_flight(&spec_b));
    let _b = handle
        .start_install(GithubInstall::Public(spec_b.clone()))
        .unwrap();
    assert!(handle.is_install_in_flight(&spec_b));
    assert!(handle.start_install(GithubInstall::Public(spec_b)).is_err());

    handle.shutdown();
    let _ = release_tx.send(());
    server.join().unwrap();
    assert!(!handle.is_install_in_flight(&spec_a));
}

#[test]
fn manual_update_check_upgrades_queued_background_check_and_merges_targets() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let (accepted_tx, accepted_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let server = std::thread::spawn(move || {
        if let Ok((stream, _)) = listener.accept() {
            let _ = accepted_tx.send(());
            let _ = release_rx.recv_timeout(Duration::from_secs(5));
            drop(stream);
        }
    });

    let handle = PluginUpdaterHandle::new(
        PluginUpdaterConfig {
            github_web_base: base.clone(),
            github_api_base: base,
            allow_loopback_http: true,
            ..PluginUpdaterConfig::default()
        },
        None,
    );

    // Block worker on an in-flight install so subsequent Check jobs stay queued.
    let _install = handle
        .start_install(GithubInstall::Public(GithubPluginSpec {
            owner: "owner".into(),
            repo: "blocker".into(),
            target: GithubPluginTarget::Latest,
            asset_hint: None,
        }))
        .unwrap();
    accepted_rx.recv_timeout(Duration::from_secs(5)).unwrap();

    let make_target = |id: &str, ver: &str| GithubCheckTarget {
        plugin_id: id.into(),
        plugin_name: id.into(),
        current_version: Some(ver.into()),
        source: GithubSourceRecord {
            owner: "owner".into(),
            repo: "repo".into(),
            pinned_tag: None,
            published_after_archive: None,
            release_tag: Some(format!("v{ver}")),
            archive_sha256: Some("0".repeat(64)),
            auto_update: true,
        },
    };

    assert!(handle.start_update_check(false, vec![make_target("p.one", "1.0.0")]));
    // A second background check is still coalesced/rejected.
    assert!(!handle.start_update_check(false, vec![make_target("p.two", "1.0.0")]));
    // A manual check upgrades the queued background check and merges targets.
    assert!(handle.start_update_check(
        true,
        vec![make_target("p.one", "1.0.1"), make_target("p.two", "2.0.0")],
    ));
    // A second manual check while a manual check is already queued is coalesced.
    assert!(!handle.start_update_check(true, vec![make_target("p.three", "1.0.0")]));

    {
        let q = handle.queue.lock().unwrap();
        let check = q
            .jobs
            .iter()
            .find_map(|j| match j {
                PendingJob::Check { manual, targets } => Some((*manual, targets)),
                _ => None,
            })
            .expect("queued check job must exist");
        assert!(check.0, "queued check must be upgraded to manual: true");
        assert_eq!(check.1.len(), 2);
        assert_eq!(check.1[0].plugin_id, "p.one");
        assert_eq!(check.1[0].current_version.as_deref(), Some("1.0.1"));
        assert_eq!(check.1[1].plugin_id, "p.two");
    }

    handle.shutdown();
    let _ = release_tx.send(());
    server.join().unwrap();
}

#[test]
fn exiting_worker_cannot_clear_the_next_workers_active_job() {
    let handle = PluginUpdaterHandle::new(PluginUpdaterConfig::default(), None);
    handle.queue.lock().unwrap().worker_running = true;
    let mut guard = WorkerRunningGuard(Some(&handle.queue));
    assert!(guard.pop_next_job(&handle.cancel).is_none());
    {
        let mut queue = handle.queue.lock().unwrap();
        assert!(!queue.worker_running);
        queue.worker_running = true;
        queue.active_job = Some(ActiveJob::FetchRegistry);
    }
    drop(guard);
    let queue = handle.queue.lock().unwrap();
    assert!(queue.worker_running);
    assert!(matches!(queue.active_job, Some(ActiveJob::FetchRegistry)));
}

#[test]
fn updater_deduplicates_active_registry_review_and_check_jobs() {
    let disabled = PluginUpdaterHandle::disabled();
    assert!(!disabled.is_enabled());
    assert!(!disabled.start_registry_fetch());

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let (accepted_tx, accepted_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let server = std::thread::spawn(move || {
        if let Ok((stream, _)) = listener.accept() {
            let _ = accepted_tx.send(());
            let _ = release_rx.recv_timeout(Duration::from_secs(5));
            drop(stream);
        }
    });

    let handle = PluginUpdaterHandle::new(
        PluginUpdaterConfig {
            github_web_base: base.clone(),
            github_api_base: base.clone(),
            registry_url: format!("{base}/registry.json"),
            allow_loopback_http: true,
        },
        None,
    );

    // First registry fetch starts and blocks on the mock server; a duplicate active fetch is coalesced.
    assert!(handle.start_registry_fetch());
    accepted_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(!handle.start_registry_fetch());

    // ReviewFetch deduplicates identical queued (plugin_id, version) while allowing distinct versions.
    let src = GithubSourceRecord {
        owner: "owner".into(),
        repo: "repo".into(),
        pinned_tag: None,
        published_after_archive: None,
        release_tag: Some("v2.0.0".into()),
        archive_sha256: Some("a".repeat(64)),
        auto_update: true,
    };
    let _review = handle
        .start_review_fetch(
            "p.demo".into(),
            "2.0.0".into(),
            format!("{base}/pkg.irisplugin"),
            src.clone(),
        )
        .unwrap();
    assert!(
        handle
            .start_review_fetch(
                "p.demo".into(),
                "2.0.0".into(),
                format!("{base}/pkg.irisplugin"),
                src,
            )
            .is_err()
    );

    handle.shutdown();
    assert!(!handle.is_enabled());
    let _ = release_tx.send(());
    server.join().unwrap();
}

#[test]
fn github_newer_publication_can_reset_versions_but_requires_two_valid_dates() {
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    zip.start_file("plugin.json", zip::write::SimpleFileOptions::default())
        .unwrap();
    zip.write_all(br#"{"id":"test.example","name":"test","version":"2.0.0","api_version":"0.0.9","protocol":2,"abi":2,"entry":null,"permissions":[],"theme":{"name":"test"}}"#).unwrap();
    let bytes = zip.finish().unwrap().into_inner();
    let old = "2026-12-20T12:00:00Z";
    for (old, new, version, expected) in [
        (old, "2026-12-21T12:00:00Z", "3.0.0", true),
        (old, "2026-12-21T12:00:00Z", "2.0.0", true),
        (old, old, "3.0.0", false),
        (old, "2026-12-20T11:59:59Z", "3.0.0", false),
        ("invalid", old, "3.0.0", false),
    ] {
        let target = GithubCheckTarget {
            plugin_id: "test.example".into(),
            plugin_name: "Test".into(),
            current_version: Some(version.into()),
            source: GithubSourceRecord {
                owner: "test".into(),
                repo: "example".into(),
                pinned_tag: None,
                auto_update: true,
                release_tag: Some("v3.0.0".into()),
                archive_sha256: Some("0".repeat(64)),
                published_after_archive: None,
            },
        };
        with_dated_release(bytes.clone(), Some((old, new)), |config| {
            let update =
                execute_single_update_check(&target, false, config, &CancelToken::new()).unwrap();
            assert_eq!(update.is_some(), expected);
            if let Some(update) = update {
                assert!(
                    update
                        .source
                        .is_update_for(&target.source, &update.version, version)
                );
                assert!(
                    !serde_json::to_string(&update.source)
                        .unwrap()
                        .contains("published_after_archive")
                );
            }
        });
    }
}
