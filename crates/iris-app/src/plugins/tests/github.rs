use std::collections::BTreeSet;
use std::io::{Cursor, Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use iris_api::v2::Capability;
use iris_core::media_uri::MediaUri;
use iris_plugin_host::{PluginStatus, PluginUpdaterConfig};
use ring::digest::{SHA256, digest};
use zip::write::SimpleFileOptions;

use super::{AppRig, PluginContext, PluginSideEffect, wait_until};
use crate::plugins::{PLUGIN_AUTO_CHECK_INTERVAL, PluginGithubCardState};

fn hex_sha256(bytes: &[u8]) -> String {
    digest(&SHA256, bytes)
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn declarative_plugin_zip(id: &str, version: &str, permissions_json: &str) -> Vec<u8> {
    let mut buf = Cursor::new(Vec::new());
    {
        let mut writer = zip::ZipWriter::new(&mut buf);
        let api_version = iris_api::PLUGIN_API_VERSION;
        let manifest = format!(
            r##"{{"id":"{id}","name":"GitHub Demo","version":"{version}","protocol":2,"abi":2,"api_version":"{api_version}","entry":null,"permissions":{permissions_json},"theme":{{"name":"GitHub Demo","accent":"#4ea1ff"}}}}"##
        );
        writer
            .start_file("plugin.json", SimpleFileOptions::default())
            .unwrap();
        writer.write_all(manifest.as_bytes()).unwrap();
        writer.finish().unwrap();
    }
    buf.into_inner()
}

#[derive(Clone)]
struct MockReleaseState {
    serve_cdn_sums: bool,
    tag: String,
    asset_name: String,
    versioned_asset_name: String,
    zip_bytes: Vec<u8>,
    override_sha: Option<String>,
}

struct DemoRelease {
    state: Arc<Mutex<MockReleaseState>>,
    config: PluginUpdaterConfig,
    addr: std::net::SocketAddr,
    server: Option<std::thread::JoinHandle<()>>,
}

impl Drop for DemoRelease {
    fn drop(&mut self) {
        let _ = std::net::TcpStream::connect(self.addr)
            .and_then(|mut s| s.write_all(b"GET /__stop HTTP/1.1\r\n\r\n"));
        self.server.take().unwrap().join().unwrap();
    }
}

fn demo_release() -> DemoRelease {
    let zip_v1 = declarative_plugin_zip("demo.github", "0.0.1", r#"["ui_theme"]"#);

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let base = format!("http://{addr}");

    let state = Arc::new(Mutex::new(MockReleaseState {
        serve_cdn_sums: true,
        tag: "v0.0.1".into(),
        asset_name: "demo.github.irisplugin".into(),
        versioned_asset_name: "demo.github-v0.0.1.irisplugin".into(),
        zip_bytes: zip_v1,
        override_sha: None,
    }));
    let server_state = state.clone();
    let server_base = base.clone();

    let server = std::thread::spawn(move || {
        for _ in 0..32 {
            let Ok((mut stream, _)) = listener.accept() else {
                break;
            };
            let mut buf = [0u8; 2048];
            let n = stream.read(&mut buf).unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]);
            let first = req.lines().next().unwrap_or("");
            if first.starts_with("GET /__stop ") {
                break;
            }
            let st = server_state.lock().unwrap().clone();
            let sha = st
                .override_sha
                .clone()
                .unwrap_or_else(|| hex_sha256(&st.zip_bytes));

            let (status, content_type, body): (&str, &str, Vec<u8>) = if first
                .contains("/releases/latest/download/SHA256SUMS ")
            {
                if st.serve_cdn_sums {
                    let sums = format!(
                        "{sha}  {}\n{sha}  {}\n",
                        st.versioned_asset_name, st.asset_name
                    );
                    ("200 OK", "text/plain", sums.into_bytes())
                } else {
                    ("404 Not Found", "text/plain", b"no sums".to_vec())
                }
            } else if first.contains("/releases/latest/download/SHA256SUMS.txt ")
                || first.contains("/releases/latest/download/latest.json ")
            {
                ("404 Not Found", "text/plain", b"not found".to_vec())
            } else if first.starts_with("GET /repos/Alpenl/iris-plugin-demo/releases/latest ") {
                let api_doc = serde_json::json!({
                    "tag_name": st.tag,
                    "draft": false,
                    "prerelease": false,
                    "assets": [{
                        "name": st.versioned_asset_name,
                        "browser_download_url": format!("{server_base}/Alpenl/iris-plugin-demo/releases/download/{}/{}", st.tag, st.versioned_asset_name),
                        "digest": format!("sha256:{sha}")
                    }]
                });
                (
                    "200 OK",
                    "application/json",
                    serde_json::to_vec(&api_doc).unwrap(),
                )
            } else if first.contains(".irisplugin ") {
                ("200 OK", "application/octet-stream", st.zip_bytes.clone())
            } else {
                ("404 Not Found", "text/plain", b"unknown".to_vec())
            };

            let header = format!(
                "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(header.as_bytes());
            let _ = stream.write_all(&body);
            let _ = stream.flush();
        }
    });

    let config = PluginUpdaterConfig {
        github_web_base: base.clone(),
        github_api_base: base,
        allow_loopback_http: true,
        ..PluginUpdaterConfig::default()
    };
    DemoRelease {
        state,
        config,
        addr,
        server: Some(server),
    }
}

fn installed_github_demo_with_available_update() -> (AppRig, DemoRelease) {
    let release = demo_release();
    let mut rig = AppRig::new("github-e2e");
    rig.ctrl
        .enable_github_updater_with_config(release.config.clone());

    // 1. npm-style shorthand install (`Alpenl/iris-plugin-demo`) -> Permission Review -> Ready v0.0.1.
    let start_out = rig
        .ctrl
        .install_plugin_from_github("Alpenl/iris-plugin-demo")
        .unwrap();
    assert!(start_out.effects.iter().any(|e| matches!(
        e,
        PluginSideEffect::ShowToast { message, is_error: false } if message.contains("github:Alpenl/iris-plugin-demo")
    )));

    wait_until("github review summary arrives", || {
        let out = rig.poll(Instant::now());
        for eff in &out.effects {
            if let PluginSideEffect::ShowToast {
                message,
                is_error: true,
            } = eff
            {
                panic!("unexpected error toast while installing from github: {message}");
            }
        }
        rig.ctrl.review_summary().is_some()
    });
    {
        let rev = rig.ctrl.review_summary().unwrap();
        assert_eq!(rev.manifest.id, "demo.github");
        assert_eq!(rev.manifest.version, "0.0.1");
        assert_eq!(
            rev.github.as_ref().unwrap().spec_label(),
            "github:Alpenl/iris-plugin-demo"
        );
    }
    let _ = rig.ctrl.approve_host_consent();
    wait_until("github plugin v0.0.1 ready", || {
        let _ = rig.poll(Instant::now());
        rig.ctrl
            .list()
            .iter()
            .any(|p| p.id == "demo.github" && p.status == PluginStatus::Ready)
    });

    {
        let mut st = release.state.lock().unwrap();
        st.tag = "v0.0.2".into();
        st.versioned_asset_name = "demo.github-v0.0.2.irisplugin".into();
        st.zip_bytes = declarative_plugin_zip("demo.github", "0.0.2", r#"["ui_theme"]"#);
    }
    (rig, release)
}

#[test]
fn dependency_chain_survives_bad_download_cancel_and_window_close() {
    use super::{build_routed_wat, support::wasm_zip};
    use serde_json::json;

    for decision in ["approve", "cancel", "close"] {
        let release = demo_release();
        let mut rig = AppRig::new("companion-install");
        rig.ctrl
            .enable_github_updater_with_config(release.config.clone());
        let deps = ["demo.unavailable", "demo.github"].map(|id| {
            json!({
                "id":id, "github_spec":format!("Alpenl/{id}"), "min_version":"0.0.1", "feature": id
            })
        });
        let main = json!({"id":"demo.main","name":"Main","version":"0.1.0",
            "api_version":iris_api::PLUGIN_API_VERSION,"protocol":2,"abi":2,
            "entry":"plugin.wasm","permissions":[],"dependencies":deps});
        rig.install_zip_dormant(
            "demo.main",
            &wasm_zip(main, &build_routed_wat(&[], r#"{"ok":[]}"#)),
        );

        // A corrupt first download must not open review or discard its successor.
        release.state.lock().unwrap().override_sha = Some("0".repeat(64));
        let first = rig.ctrl.next_dependency().unwrap();
        assert_eq!(first.id, "demo.unavailable");
        rig.ctrl.download_dependency(first).unwrap();
        assert!(rig.ctrl.next_dependency().is_none());
        wait_until("download error", || {
            let out = rig.poll(Instant::now());
            assert!(!rig.ctrl.has_host_consent());
            out.effects
                .iter()
                .any(|effect| matches!(effect, PluginSideEffect::ShowToast { is_error: true, .. }))
        });
        // The companion points back to the already installed main plugin
        // and also suggests another missing plugin. Neither may be implicitly
        // queued as a result of approving this second, independent review.
        {
            let mut state = release.state.lock().unwrap();
            state.override_sha = None;
            let nested = ["demo.main", "demo.other"].map(|id| {
                json!({
                    "id":id,"github_spec":format!("Alpenl/{id}"), "min_version":"0.0.1","feature":id
                })
            });
            let companion = json!({
                "id":"demo.github", "name":"Companion", "version":"0.0.1",
                "api_version":iris_api::PLUGIN_API_VERSION, "protocol":2, "abi":2,
                "entry":"plugin.wasm","permissions":[],
                "dependencies":nested
            });
            state.zip_bytes = wasm_zip(companion, &build_routed_wat(&[], r#"{"ok":[]}"#));
        }
        let second = rig.ctrl.next_dependency().unwrap();
        assert_eq!(second.id, "demo.github");
        rig.ctrl.download_dependency(second).unwrap();
        wait_until("separate companion review", || {
            rig.poll(Instant::now());
            rig.ctrl
                .review_summary()
                .is_some_and(|r| r.manifest.id == "demo.github")
        });
        assert!(!rig.ctrl.list().iter().any(|p| p.id == "demo.github"));
        for id in ["demo.main", "demo.other"] {
            assert!(!rig.ctrl.dependency_selected(id));
        }
        match decision {
            "approve" => {
                rig.ctrl.approve_host_consent();
            }
            "cancel" => {
                rig.ctrl.cancel_host_consent();
            }
            _ => {
                rig.ctrl.shutdown();
                let host = iris_plugin_host::PluginHost::open_in(
                    &rig.dir.0,
                    iris_core::vault::CredentialVault::in_memory(),
                    &[],
                    false,
                )
                .unwrap();
                (rig.ctrl, rig.wake_rx) = crate::plugins::PluginController::open_window(
                    host,
                    &[],
                    "graphite",
                    Instant::now(),
                );
            }
        }
        wait_until("main still usable", || {
            rig.poll(Instant::now());
            !rig.ctrl.has_host_consent()
                && rig.ctrl.list().iter().any(|p| {
                    p.id == "demo.main"
                        && p.enabled
                        && matches!(p.status, PluginStatus::Dormant | PluginStatus::Ready)
                })
        });
        assert_eq!(
            rig.ctrl.list().iter().any(|p| p.id == "demo.github"),
            decision == "approve"
        );
        assert!(rig.ctrl.next_dependency().is_none());
    }
}

fn drain_shared(rig: &mut AppRig) {
    rig.ctrl.drain_shared_github_updater_events(
        &mut PluginContext {
            player: &mut rig.player,
            store: &mut rig.store,
            settings: &rig.settings,
            active_source: &mut rig.active_source,
            ownership: None,
        },
        &BTreeSet::new(),
    );
}

fn companion(id: &str) -> iris_api::v2::PluginDependency {
    iris_api::v2::PluginDependency {
        id: id.to_owned(),
        github_spec: Some("Alpenl/iris-plugin-demo".into()),
        min_version: "0.0.1".into(),
        feature: "Notes".into(),
        feature_en: None,
        contract: None,
    }
}

#[test]
fn companion_fetch_can_only_be_reviewed_by_its_initiating_window() {
    let release = demo_release();
    let mut other = AppRig::new("github-owner");
    other
        .ctrl
        .enable_github_updater_with_config(release.config.clone());
    let mut owner = other.sibling();
    owner
        .ctrl
        .download_dependency(companion("other.expected"))
        .unwrap();
    let updater = owner.ctrl.github_updater_handle().unwrap().clone();
    wait_until("download completed", || !updater.is_busy());
    // A directory refresh or automatic check can select a different global drain window.
    drain_shared(&mut other);
    owner
        .ctrl
        .poll_window_github_updates(&owner.player, &BTreeSet::new());
    let mut rejected = false;
    wait_until("companion identity checked", || {
        other.poll(Instant::now());
        assert!(
            other.ctrl.review_summary().is_none(),
            "sibling opened an unbound companion review"
        );
        let out = owner.poll(Instant::now());
        rejected |= out
            .effects
            .iter()
            .any(|effect| matches!(effect, PluginSideEffect::ShowToast { is_error: true, .. }));
        rejected
    });
    assert!(owner.ctrl.review_summary().is_none());
    owner
        .ctrl
        .download_dependency(companion("demo.github"))
        .unwrap();
    wait_until("second download completed", || !updater.is_busy());
    drain_shared(&mut other);
    owner
        .ctrl
        .poll_window_github_updates(&owner.player, &BTreeSet::new());
    wait_until("valid companion reaches original window", || {
        other.poll(Instant::now());
        owner.poll(Instant::now());
        owner.ctrl.review_summary().is_some()
    });
    assert!(other.ctrl.review_summary().is_none());
}

#[test]
fn closing_a_companion_owner_discards_the_result_before_a_same_spec_retry() {
    let release = demo_release();
    let mut primary = AppRig::new("github-primary");
    primary
        .ctrl
        .enable_github_updater_with_config(release.config.clone());
    let mut departing = primary.sibling();
    departing
        .ctrl
        .download_dependency(companion("other.expected"))
        .unwrap();
    let updater = primary.ctrl.github_updater_handle().unwrap().clone();
    wait_until("download completed", || !updater.is_busy());
    drop(departing);
    drain_shared(&mut primary);
    release.state.lock().unwrap().zip_bytes =
        declarative_plugin_zip("demo.github", "0.0.2", r#"["ui_theme"]"#);
    assert!(
        primary
            .ctrl
            .install_plugin_from_github("Alpenl/iris-plugin-demo")
            .is_ok()
    );
    wait_until("new download completed", || !updater.is_busy());
    wait_until("new review only", || {
        primary.poll(Instant::now());
        primary.ctrl.review_summary().is_some()
    });
    let summary = primary.ctrl.review_summary().unwrap();
    assert_eq!(summary.manifest.id, "demo.github");
    assert_eq!(summary.manifest.version, "0.0.2");
}

#[test]
fn github_npm_install_silent_auto_update_playback_deferral_and_escalation_gate() {
    let (mut rig, release) = installed_github_demo_with_available_update();
    let state = &release.state;
    let zip_v3_escalated =
        declarative_plugin_zip("demo.github", "0.0.3", r#"["ui_theme","secrets"]"#);
    let orig_install_id = rig
        .ctrl
        .list()
        .iter()
        .find(|p| p.id == "demo.github")
        .unwrap()
        .installed
        .as_ref()
        .unwrap()
        .installation_id
        .clone();

    // 2. v0.0.2 has unchanged capabilities. Keep v0.0.1 live while playing.
    rig.player.loaded = true;
    rig.player.state.ended = false;
    rig.player.uri = Some(MediaUri::Plugin {
        plugin_id: "demo.github".into(),
        source_id: "feed".into(),
        entry_id: "vid-1".into(),
    });

    let t1 = Instant::now() + PLUGIN_AUTO_CHECK_INTERVAL + Duration::from_secs(10);
    assert_eq!(rig.ctrl.check_github_updates(false, None, t1), (true, 1));

    wait_until("v0.0.2 staged pending playback idle", || {
        let _ = rig.poll(t1);
        rig.ctrl.github_card_state("demo.github")
            == Some(PluginGithubCardState::PendingPlaybackIdle {
                version: "0.0.2".into(),
            })
    });
    // Still running v0.0.1 while active playback continues undisturbed!
    assert_eq!(
        rig.ctrl
            .list()
            .iter()
            .find(|p| p.id == "demo.github")
            .unwrap()
            .manifest
            .as_ref()
            .unwrap()
            .version,
        "0.0.1"
    );

    // Finish playback -> deferred update flushes automatically and hot-reloads to v0.0.2!
    rig.player.state.ended = true;
    wait_until("v0.0.2 applied after playback ends", || {
        let _ = rig.poll(Instant::now());
        rig.ctrl
            .list()
            .iter()
            .find(|p| p.id == "demo.github")
            .is_some_and(|p| {
                p.status == PluginStatus::Ready
                    && p.manifest.as_ref().is_some_and(|m| m.version == "0.0.2")
            })
    });
    assert_eq!(rig.ctrl.github_card_state("demo.github"), None);
    let after_v2_id = rig
        .ctrl
        .list()
        .iter()
        .find(|p| p.id == "demo.github")
        .unwrap()
        .installed
        .as_ref()
        .unwrap()
        .installation_id
        .clone();
    assert_eq!(
        after_v2_id, orig_install_id,
        "silent same-origin update must preserve installation_id (credentials/cookies/state)"
    );

    // 3. Publish v0.0.3 via GitHub REST API fallback requesting NEW `Capability::Secrets`!
    {
        let mut st = state.lock().unwrap();
        st.serve_cdn_sums = false;
        st.tag = "v0.0.3".into();
        st.versioned_asset_name = "demo.github-v0.0.3.irisplugin".into();
        st.zip_bytes = zip_v3_escalated;
    }
    rig.player.loaded = false;
    rig.player.uri = None;
    let t2 = t1 + PLUGIN_AUTO_CHECK_INTERVAL + Duration::from_secs(10);
    assert_eq!(rig.ctrl.check_github_updates(false, None, t2), (true, 1));

    wait_until("v0.0.3 held behind permission escalation gate", || {
        let _ = rig.poll(t2);
        matches!(
            rig.ctrl.github_card_state("demo.github"),
            Some(PluginGithubCardState::PendingPermissionReview { ref version, ref new_permissions, .. })
                if version == "0.0.3" && new_permissions == &[Capability::Secrets]
        )
    });
    // Must NOT open unsolicited modal during background check, and must stay on v0.0.2 until approved!
    assert!(!rig.ctrl.has_host_consent());
    assert_eq!(
        rig.ctrl
            .list()
            .iter()
            .find(|p| p.id == "demo.github")
            .unwrap()
            .manifest
            .as_ref()
            .unwrap()
            .version,
        "0.0.2"
    );

    // Starting playback after escalation must also protect the review re-fetch.
    rig.player.loaded = true;
    rig.player.state.ended = false;
    rig.player.uri = Some(MediaUri::Plugin {
        plugin_id: "demo.github".into(),
        source_id: "feed".into(),
        entry_id: "vid-2".into(),
    });
    let _ = rig.ctrl.open_plugin_github_review("demo.github");
    wait_until("review download also waits for idle", || {
        let _ = rig.poll(Instant::now());
        matches!(rig.ctrl.github_card_state("demo.github"),
            Some(PluginGithubCardState::PendingPlaybackIdle { version }) if version == "0.0.3")
    });
    assert!(!rig.ctrl.has_host_consent());
    rig.player.loaded = false;
    rig.player.uri = None;
    wait_until("escalated review sheet opens", || {
        let _ = rig.poll(Instant::now());
        rig.ctrl.review_summary().is_some()
    });
    assert!(
        rig.ctrl.keep_identity(),
        "same-origin GitHub upgrade review should pre-check keep_identity"
    );
    let _ = rig.ctrl.approve_host_consent();
    wait_until(
        "v0.0.3 ready with preserved identity and expanded grant",
        || {
            let _ = rig.poll(Instant::now());
            rig.ctrl
                .list()
                .iter()
                .find(|p| p.id == "demo.github")
                .is_some_and(|p| {
                    p.status == PluginStatus::Ready
                        && p.manifest.as_ref().is_some_and(|m| m.version == "0.0.3")
                        && p.installed.as_ref().is_some_and(|ins| {
                            ins.installation_id == orig_install_id
                                && ins.grants.contains(&Capability::Secrets)
                        })
                })
        },
    );

    // 4. Tampered SHA-256 on install is rejected before review!
    {
        let mut st = state.lock().unwrap();
        st.override_sha = Some("f".repeat(64));
    }
    let _ = rig
        .ctrl
        .install_plugin_from_github("github:Alpenl/iris-plugin-demo#v0.0.3")
        .unwrap();
    let mut saw_sha_err = false;
    wait_until("tampered sha256 rejected toast", || {
        let out = rig.poll(Instant::now());
        if out.effects.iter().any(|e| matches!(
            e,
            PluginSideEffect::ShowToast { message, is_error: true } if message.contains("SHA-256")
        )) {
            saw_sha_err = true;
        }
        saw_sha_err
    });
    assert!(!rig.ctrl.has_host_consent());
}

#[test]
fn manual_update_waits_for_every_window_and_remains_manual_after_idle() {
    let (mut rig, _release) = installed_github_demo_with_available_update();
    let id = "demo.github";
    rig.ctrl.set_plugin_github_policy(id, false, false);
    wait_until("automatic updates disabled", || {
        rig.poll(Instant::now());
        rig.ctrl.list()[0]
            .installed
            .as_ref()
            .unwrap()
            .github
            .as_ref()
            .is_some_and(|gh| !gh.auto_update)
    });
    let before = rig.ctrl.list()[0].installed.clone();
    let playing = BTreeSet::from([id.to_owned()]);
    assert_eq!(
        rig.ctrl
            .check_github_updates(true, Some(id), Instant::now()),
        (true, 1)
    );
    wait_until("manual update deferred by sibling playback", || {
        rig.ctrl.drain_shared_github_updater_events(
            &mut PluginContext {
                player: &mut rig.player,
                store: &mut rig.store,
                settings: &rig.settings,
                active_source: &mut rig.active_source,
                ownership: None,
            },
            &playing,
        );
        matches!(
            rig.ctrl.github_card_state(id),
            Some(PluginGithubCardState::PendingPlaybackIdle { .. })
        )
    });
    assert!(
        !rig.ctrl
            .poll_window_github_updates(&rig.player, &playing)
            .status_changed
    );

    // Playback transfers from the other window to this one.
    rig.player.loaded = true;
    rig.player.state.ended = false;
    rig.player.uri = Some(MediaUri::Plugin {
        plugin_id: id.into(),
        source_id: "feed".into(),
        entry_id: "video".into(),
    });
    rig.poll(Instant::now());
    assert_eq!(rig.ctrl.list()[0].installed, before);
    assert!(rig.ctrl.github_card_state(id).is_some());
    rig.player.state.ended = true;
    wait_until(
        "explicit check applied with automatic updates still off",
        || {
            rig.poll(Instant::now());
            let plugin = &rig.ctrl.list()[0];
            plugin.status == PluginStatus::Ready
                && plugin
                    .manifest
                    .as_ref()
                    .is_some_and(|m| m.version == "0.0.2")
                && plugin
                    .installed
                    .as_ref()
                    .unwrap()
                    .github
                    .as_ref()
                    .is_some_and(|gh| !gh.auto_update)
        },
    );
}

#[test]
fn unparseable_installation_can_fetch_a_verified_update_but_only_recover_by_review() {
    let (mut rig, release) = installed_github_demo_with_available_update();
    let prior = rig.ctrl.list()[0].installed.clone().unwrap();
    rig.ctrl.shutdown();
    let object = serde_json::to_value(&prior).unwrap()["object"]
        .as_str()
        .unwrap()
        .to_owned();
    std::fs::write(
        rig.dir.0.join("plugins-v2/objects").join(object),
        b"invalid",
    )
    .unwrap();
    let host = iris_plugin_host::PluginHost::open_in(
        &rig.dir.0,
        iris_core::vault::CredentialVault::in_memory(),
        &[],
        false,
    )
    .unwrap();
    (rig.ctrl, rig.wake_rx) =
        crate::plugins::PluginController::open_window(host, &[], "graphite", Instant::now());
    rig.ctrl
        .enable_github_updater_with_config(release.config.clone());
    wait_until("broken package quarantined", || {
        rig.poll(Instant::now());
        rig.ctrl.list().first().is_some_and(|p| {
            matches!(p.status, PluginStatus::Failed(_))
                && p.manifest.is_none()
                && p.binding.is_none()
        })
    });
    let now = Instant::now() + PLUGIN_AUTO_CHECK_INTERVAL;
    assert_eq!(rig.ctrl.check_github_updates(false, None, now), (true, 1));
    wait_until("unknown installed version requires review", || {
        rig.poll(now);
        matches!(
            rig.ctrl.github_card_state(&prior.plugin_id),
            Some(PluginGithubCardState::PendingPermissionReview { .. })
        )
    });
    assert!(!rig.ctrl.has_host_consent());
    assert_eq!(rig.ctrl.list()[0].installed.as_ref(), Some(&prior));
    assert_eq!(
        rig.ctrl
            .check_github_updates(true, Some(&prior.plugin_id), now),
        (true, 1)
    );
    wait_until("manual recovery prompts for consent", || {
        rig.poll(now);
        rig.ctrl.review_summary().is_some()
    });
    let review = rig.ctrl.review_summary().unwrap();
    assert_eq!(review.previous.as_ref(), Some(&prior));
    assert_eq!(review.manifest.version, "0.0.2");
    assert!(rig.ctrl.list()[0].binding.is_none());
    rig.ctrl.approve_host_consent();
    wait_until("reviewed candidate restored the same installation", || {
        rig.poll(now);
        let plugin = &rig.ctrl.list()[0];
        plugin.status == PluginStatus::Ready
            && plugin.installed.as_ref().is_some_and(|i| {
                i.installation_id == prior.installation_id && i.digest != prior.digest
            })
    });
}

#[test]
fn github_tag_pinning_skips_auto_update_until_unpinned_and_persists_policy() {
    let zip_v1 = declarative_plugin_zip("demo.pinned", "0.0.1", r#"["ui_theme"]"#);
    let zip_v2 = declarative_plugin_zip("demo.pinned", "0.0.2", r#"["ui_theme"]"#);
    let sha_v1 = hex_sha256(&zip_v1);
    let sha_v2 = hex_sha256(&zip_v2);

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let base = format!("http://{addr}");

    let server = std::thread::spawn(move || {
        for _ in 0..32 {
            let Ok((mut stream, _)) = listener.accept() else {
                break;
            };
            let mut buf = [0u8; 2048];
            let n = stream.read(&mut buf).unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]);
            let first = req.lines().next().unwrap_or("");
            if first.starts_with("GET /__stop ") {
                break;
            }
            let (status, body): (&str, Vec<u8>) = if first
                .contains("/releases/download/v0.0.1/SHA256SUMS ")
            {
                (
                    "200 OK",
                    format!("{sha_v1}  demo.pinned-v0.0.1.irisplugin\n").into_bytes(),
                )
            } else if first.contains("/releases/download/v0.0.1/demo.pinned-v0.0.1.irisplugin ") {
                ("200 OK", zip_v1.clone())
            } else if first.contains("/releases/latest/download/SHA256SUMS ") {
                (
                    "200 OK",
                    format!("{sha_v2}  demo.pinned-v0.0.2.irisplugin\n").into_bytes(),
                )
            } else if first.contains("/releases/latest/download/demo.pinned-v0.0.2.irisplugin ") {
                ("200 OK", zip_v2.clone())
            } else {
                ("404 Not Found", b"not found".to_vec())
            };
            let header = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(header.as_bytes());
            let _ = stream.write_all(&body);
            let _ = stream.flush();
        }
    });

    let mut rig = AppRig::new("github-pinning");
    rig.ctrl
        .enable_github_updater_with_config(PluginUpdaterConfig {
            github_web_base: base.clone(),
            github_api_base: base,
            allow_loopback_http: true,
            ..PluginUpdaterConfig::default()
        });

    // Install pinned `@0.0.1` (`build_tag_candidates` automatically probes `v0.0.1`).
    let _ = rig
        .ctrl
        .install_plugin_from_github("Alpenl/iris-plugin-pinned@0.0.1")
        .unwrap();
    wait_until("pinned review summary arrives", || {
        let out = rig.poll(Instant::now());
        for eff in &out.effects {
            if let PluginSideEffect::ShowToast {
                message,
                is_error: true,
            } = eff
            {
                panic!("unexpected error toast while installing pinned plugin: {message}");
            }
        }
        rig.ctrl.review_summary().is_some()
    });
    let _ = rig.ctrl.approve_host_consent();
    wait_until("pinned v0.0.1 ready", || {
        let _ = rig.poll(Instant::now());
        rig.ctrl
            .list()
            .iter()
            .any(|p| p.id == "demo.pinned" && p.status == PluginStatus::Ready)
    });

    {
        let gh = rig
            .ctrl
            .list()
            .iter()
            .find(|p| p.id == "demo.pinned")
            .unwrap()
            .installed
            .as_ref()
            .unwrap()
            .github
            .as_ref()
            .unwrap()
            .clone();
        assert!(gh.is_pinned());
        assert_eq!(gh.pinned_tag.as_deref(), Some("0.0.1"));
    }

    // Automatic check skips tag-pinned plugin even though `latest` is already v0.0.2!
    let t1 = Instant::now() + PLUGIN_AUTO_CHECK_INTERVAL + Duration::from_secs(10);
    assert_eq!(rig.ctrl.check_github_updates(false, None, t1), (false, 0));

    // Unpin (`clear_pin = true`) while toggling `auto_update = false` -> still skipped when auto_update is off!
    rig.ctrl
        .set_plugin_github_policy("demo.pinned", false, true);
    wait_until("policy updated to unpinned + auto_update=false", || {
        let _ = rig.poll(Instant::now());
        rig.ctrl
            .list()
            .iter()
            .find(|p| p.id == "demo.pinned")
            .and_then(|p| p.installed.as_ref()?.github.as_ref())
            .is_some_and(|gh| !gh.is_pinned() && !gh.auto_update)
    });
    let t2 = t1 + PLUGIN_AUTO_CHECK_INTERVAL + Duration::from_secs(10);
    assert_eq!(rig.ctrl.check_github_updates(false, None, t2), (false, 0));

    // Re-enable `auto_update = true` -> next check automatically upgrades to v0.0.2!
    rig.ctrl
        .set_plugin_github_policy("demo.pinned", true, false);
    wait_until("policy updated to auto_update=true", || {
        let _ = rig.poll(Instant::now());
        rig.ctrl
            .list()
            .iter()
            .find(|p| p.id == "demo.pinned")
            .and_then(|p| p.installed.as_ref()?.github.as_ref())
            .is_some_and(|gh| !gh.is_pinned() && gh.auto_update)
    });
    let t3 = t2 + PLUGIN_AUTO_CHECK_INTERVAL + Duration::from_secs(10);
    assert_eq!(rig.ctrl.check_github_updates(false, None, t3), (true, 1));
    wait_until("upgraded to v0.0.2 after unpinning", || {
        let _ = rig.poll(Instant::now());
        rig.ctrl
            .list()
            .iter()
            .find(|p| p.id == "demo.pinned")
            .and_then(|p| p.manifest.as_ref())
            .is_some_and(|m| m.version == "0.0.2")
    });

    let _ = std::net::TcpStream::connect(addr)
        .and_then(|mut s| s.write_all(b"GET /__stop HTTP/1.1\r\n\r\n"));
    let _ = server.join();
}

#[test]
fn github_install_single_flight_and_uninstalled_update_drop() {
    use std::sync::atomic::{AtomicBool, Ordering};

    let zip_v1 = declarative_plugin_zip("demo.ghguard", "0.0.1", r#"["ui_theme"]"#);
    let zip_v2 = declarative_plugin_zip("demo.ghguard", "0.0.2", r#"["ui_theme"]"#);
    let sha_v1 = hex_sha256(&zip_v1);
    let sha_v2 = hex_sha256(&zip_v2);

    let gate_release = Arc::new(AtomicBool::new(false));
    let gate_hit = Arc::new(AtomicBool::new(false));
    let serve_v2 = Arc::new(AtomicBool::new(false));

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let base = format!("http://{addr}");

    let gate_release_srv = gate_release.clone();
    let gate_hit_srv = gate_hit.clone();
    let serve_v2_srv = serve_v2.clone();
    let server = std::thread::spawn(move || {
        for _ in 0..32 {
            let Ok((mut stream, _)) = listener.accept() else {
                break;
            };
            let mut buf = [0u8; 2048];
            let n = stream.read(&mut buf).unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]);
            let first = req.lines().next().unwrap_or("");
            if first.starts_with("GET /__stop ") {
                break;
            }
            if first.contains("/iris-plugin-gated/") || serve_v2_srv.load(Ordering::Acquire) {
                gate_hit_srv.store(true, Ordering::Release);
                while !gate_release_srv.load(Ordering::Acquire) {
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
            let (status, body): (&str, Vec<u8>) = if first.contains("/SHA256SUMS ") {
                if serve_v2_srv.load(Ordering::Acquire) {
                    (
                        "200 OK",
                        format!("{sha_v2}  demo.ghguard-v0.0.2.irisplugin\n").into_bytes(),
                    )
                } else {
                    (
                        "200 OK",
                        format!("{sha_v1}  demo.ghguard-v0.0.1.irisplugin\n").into_bytes(),
                    )
                }
            } else if first.contains("demo.ghguard-v0.0.1.irisplugin ") {
                ("200 OK", zip_v1.clone())
            } else if first.contains("demo.ghguard-v0.0.2.irisplugin ") {
                ("200 OK", zip_v2.clone())
            } else {
                ("404 Not Found", b"not found".to_vec())
            };
            let header = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(header.as_bytes());
            let _ = stream.write_all(&body);
            let _ = stream.flush();
        }
    });

    let mut rig = AppRig::new("github-single-flight-uninstall");
    rig.ctrl
        .enable_github_updater_with_config(PluginUpdaterConfig {
            github_web_base: base.clone(),
            github_api_base: base,
            allow_loopback_http: true,
            ..PluginUpdaterConfig::default()
        });

    // 1. CORE-33: while one GitHub install is in flight, a second concurrent install is rejected
    //    without clobbering `installing_spec`.
    assert!(
        rig.ctrl
            .install_plugin_from_github("Alpenl/iris-plugin-gated")
            .is_ok()
    );
    assert_eq!(
        rig.ctrl.is_github_installing(),
        Some("github:Alpenl/iris-plugin-gated")
    );
    assert!(
        rig.ctrl
            .install_plugin_from_github("Alpenl/iris-plugin-other")
            .is_err()
    );
    assert_eq!(
        rig.ctrl.is_github_installing(),
        Some("github:Alpenl/iris-plugin-gated")
    );
    gate_release.store(true, Ordering::Release);
    wait_until("first gated install completes review", || {
        let _ = rig.poll(Instant::now());
        rig.ctrl.review_summary().is_some()
    });
    let _ = rig.ctrl.approve_host_consent();
    wait_until("demo.ghguard v0.0.1 installed", || {
        let _ = rig.poll(Instant::now());
        rig.ctrl
            .list()
            .iter()
            .any(|p| p.id == "demo.ghguard" && p.status == PluginStatus::Ready)
    });

    // 2. CORE-35: start update check for v0.0.2, pause fetch at server gate, uninstall the plugin,
    //    then release server so `PluginUpdateFetched` arrives AFTER uninstall -> dropped cleanly!
    gate_release.store(false, Ordering::Release);
    gate_hit.store(false, Ordering::Release);
    serve_v2.store(true, Ordering::Release);
    let t1 = Instant::now() + PLUGIN_AUTO_CHECK_INTERVAL + Duration::from_secs(10);
    assert_eq!(
        rig.ctrl
            .check_github_updates(true, Some("demo.ghguard"), t1),
        (true, 1)
    );
    wait_until("update worker hits server gate", || {
        gate_hit.load(Ordering::Acquire)
    });

    let _ = rig.ctrl.uninstall_plugin(
        PluginContext {
            player: &mut rig.player,
            store: &mut rig.store,
            settings: &rig.settings,
            active_source: &mut rig.active_source,
            ownership: None,
        },
        "demo.ghguard",
        false,
        Instant::now(),
    );
    wait_until("demo.ghguard uninstalled before update finishes", || {
        let _ = rig.poll(Instant::now());
        rig.ctrl.list().iter().all(|p| p.id != "demo.ghguard")
    });

    // Release server so `PluginUpdateFetched` delivers for the already-uninstalled plugin.
    gate_release.store(true, Ordering::Release);
    let mut saw_error_toast = false;
    wait_until(
        "update batch finishes after dropping uninstalled update",
        || {
            let out = rig.poll(Instant::now());
            saw_error_toast |= out
                .effects
                .iter()
                .any(|e| matches!(e, PluginSideEffect::ShowToast { is_error: true, .. }));
            !rig.ctrl.is_checking_github_updates()
        },
    );
    assert!(!saw_error_toast);
    assert!(rig.ctrl.list().iter().all(|p| p.id != "demo.ghguard"));
    assert!(rig.ctrl.github_card_state("demo.ghguard").is_none());
    assert!(rig.ctrl.review_summary().is_none());

    let _ = std::net::TcpStream::connect(addr)
        .and_then(|mut s| s.write_all(b"GET /__stop HTTP/1.1\r\n\r\n"));
    let _ = server.join();
}

#[test]
fn approved_permission_update_keeps_a_disabled_plugin_disabled() {
    let (mut rig, release) = installed_github_demo_with_available_update();
    let prior = rig.ctrl.list()[0].installed.clone().unwrap();
    release.state.lock().unwrap().zip_bytes =
        declarative_plugin_zip("demo.github", "0.0.2", r#"["ui_theme","secrets"]"#);
    rig.ctrl.toggle_plugin_enabled(
        PluginContext {
            player: &mut rig.player,
            store: &mut rig.store,
            settings: &rig.settings,
            active_source: &mut rig.active_source,
            ownership: None,
        },
        &prior.plugin_id,
        false,
        Instant::now(),
    );
    wait_until("disabled before review", || {
        rig.poll(Instant::now());
        !rig.ctrl.list()[0].enabled
    });
    assert_eq!(
        rig.ctrl
            .check_github_updates(true, Some(&prior.plugin_id), Instant::now()),
        (true, 1)
    );
    wait_until("review for disabled plugin", || {
        rig.poll(Instant::now());
        rig.ctrl.review_summary().is_some()
    });
    assert!(!rig.ctrl.review_summary().unwrap().bundled_upgrade);
    assert!(rig.ctrl.keep_identity());
    rig.ctrl.approve_host_consent();
    wait_until("reviewed version installed", || {
        rig.poll(Instant::now());
        rig.ctrl.list()[0]
            .installed
            .as_ref()
            .is_some_and(|i| i.digest != prior.digest)
    });
    let plugin = &rig.ctrl.list()[0];
    let updated = plugin.installed.as_ref().unwrap();
    assert_eq!(updated.installation_id, prior.installation_id);
    assert!(updated.grants.contains(&Capability::Secrets));
    assert!(!plugin.enabled);
    assert_eq!(plugin.status, PluginStatus::Disabled);
    assert!(plugin.binding.is_none());
}
