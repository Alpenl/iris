use super::*;
use iris_base::net::http_client::{HttpClientError, connect_transport};
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::thread;

fn reply(listener: &TcpListener, response: &str) {
    let (mut socket, _) = listener.accept().unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut reader = BufReader::new(&mut socket);
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        if line == "\r\n" {
            break;
        }
        assert!(!line.is_empty());
    }
    socket.write_all(response.as_bytes()).unwrap();
}

fn fetch(url: &str, package: bool) -> Result<Vec<u8>, String> {
    if package {
        let sha: String = ring::digest::digest(&SHA256, b"ok")
            .as_ref()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        download_verified_plugin_bytes(url, &sha, true, &CancelToken::new())
    } else {
        fetch_small_bytes(url, true, true, &CancelToken::new()).map(|(status, bytes)| {
            assert_eq!(status, 200);
            bytes
        })
    }
}

fn rejects_redirect(package: bool) {
    let source = TcpListener::bind("127.0.0.1:0").unwrap();
    let destination = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/start", source.local_addr().unwrap());
    // HTTPS loopback is outside the GitHub allowlist, even with the HTTP test exception.
    let target = format!("https://{}/blocked", destination.local_addr().unwrap());
    let worker = thread::spawn(move || {
        reply(
            &source,
            &format!("HTTP/1.1 302 Found\r\nLocation: {target}\r\nContent-Length: 0\r\n\r\n"),
        )
    });
    let error = fetch(&url, package).unwrap_err();
    worker.join().unwrap();
    assert!(error.contains("HTTP destination denied"), "{error}");
    assert!(error.contains("trusted GitHub domain allowlist"), "{error}");
    destination.set_nonblocking(true).unwrap();
    assert_eq!(
        destination.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

fn allows_redirect(package: bool) {
    let source = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/start", source.local_addr().unwrap());
    let worker = thread::spawn(move || {
        reply(
            &source,
            "HTTP/1.1 302 Found\r\nLocation: /asset\r\nContent-Length: 0\r\n\r\n",
        );
        reply(&source, "HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok");
    });
    assert_eq!(fetch(&url, package).unwrap(), b"ok");
    worker.join().unwrap();
}

#[test]
fn package_redirect_outside_allowlist_never_connects() {
    rejects_redirect(true);
}
#[test]
fn metadata_redirect_outside_allowlist_never_connects() {
    rejects_redirect(false);
}
#[test]
fn package_allowed_redirect_succeeds() {
    allows_redirect(true);
}
#[test]
fn metadata_allowed_redirect_succeeds() {
    allows_redirect(false);
}

#[test]
fn github_scope_reuses_full_url_constraints_before_connecting() {
    let origin = Url::parse("https://github.com/start").unwrap();
    let scope = github_network_scope(origin, false);
    for raw in [
        "http://github.com/asset",
        "https://user:secret@github.com/asset",
        "https://example.invalid/asset",
    ] {
        let url = Url::parse(raw).unwrap();
        let error = connect_transport(&url, &scope, &CancelToken::new(), None)
            .err()
            .unwrap();
        assert_eq!(
            error.downcast_ref::<HttpClientError>(),
            Some(&HttpClientError::Denied)
        );
        assert!(format!("{error:#}").contains(&parse_trusted_github_url(raw, false).unwrap_err()));
    }
}

#[test]
fn latest_json_asset_url_enforces_same_repo_releases_prefix_on_github_com() {
    assert!(is_valid_latest_json_asset_url(
        "https://github.com/Alice/Plugin-Repo/releases/download/v1.0.0/alice.demo.irisplugin",
        "alice",
        "plugin-repo",
        false,
    ));
    assert!(is_valid_latest_json_asset_url(
        "https://objects.githubusercontent.com/github-production-release-asset/123",
        "alice",
        "plugin-repo",
        false,
    ));
    for rejected in [
        "https://github.com/evil/plugin-repo/releases/download/v1.0.0/alice.demo.irisplugin",
        "https://github.com/alice/other/releases/download/v1.0.0/alice.demo.irisplugin",
        "https://github.com/alice/plugin-repo/raw/main/alice.demo.irisplugin",
        "https://github.com/alice/plugin-repo/releases/",
        "https://github.com/alice/plugin-repo/releases/../../evil/repo/releases/download/v1/a.irisplugin",
        "http://github.com/alice/plugin-repo/releases/download/v1.0.0/a.irisplugin",
    ] {
        assert!(
            !is_valid_latest_json_asset_url(rejected, "alice", "plugin-repo", false),
            "must reject {rejected}"
        );
    }
}

#[test]
fn select_plugin_candidate_never_collides_prefix_plugin_ids() {
    let sha_dial = "11".repeat(32);
    let sha_marks = "22".repeat(32);
    let candidates = vec![
        CandidateEntry {
            name: "example.amber-dial.irisplugin".into(),
            url: "https://github.com/example/themes/releases/download/v0.1.0/example.amber-dial.irisplugin".into(),
            sha256: sha_dial.clone(),
        },
        CandidateEntry {
            name: "example.amber-dial-v0.1.0.irisplugin".into(),
            url: "https://github.com/example/themes/releases/download/v0.1.0/example.amber-dial-v0.1.0.irisplugin".into(),
            sha256: sha_dial.clone(),
        },
        CandidateEntry {
            name: "example.amber-dial-marks-v0.1.0.irisplugin".into(),
            url: "https://github.com/example/themes/releases/download/v0.1.0/example.amber-dial-marks-v0.1.0.irisplugin".into(),
            sha256: sha_marks.clone(),
        },
    ];

    let chosen_dial = select_plugin_candidate(
        &candidates,
        None,
        Some("example.amber-dial"),
        "example",
        "themes",
    )
    .expect("must resolve exact example.amber-dial without colliding with amber-dial-marks");
    assert_eq!(chosen_dial.name, "example.amber-dial-v0.1.0.irisplugin");
    assert_eq!(chosen_dial.sha256, sha_dial);

    let chosen_marks = select_plugin_candidate(
        &candidates,
        None,
        Some("example.amber-dial-marks"),
        "example",
        "themes",
    )
    .expect("must resolve example.amber-dial-marks");
    assert_eq!(
        chosen_marks.name,
        "example.amber-dial-marks-v0.1.0.irisplugin"
    );
    assert_eq!(chosen_marks.sha256, sha_marks);

    // When only `example.amber-dial-marks-v0.1.0.irisplugin` is present, querying
    // `example.amber-dial` must reject rather than silently matching the prefix!
    let marks_only = vec![candidates[2].clone()];
    assert!(
        select_plugin_candidate(
            &marks_only,
            None,
            Some("example.amber-dial"),
            "example",
            "themes",
        )
        .is_err()
    );
}
