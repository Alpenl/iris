use super::*;
use crate::actor::Status;
use crate::installation::Approval;
use crate::package::{Package, Provenance};
use iris_api::v2::{Capability, NetworkDeclaration, source::PlaybackSnapshot};
use iris_core::vault::CredentialVault;
use std::{
    collections::{BTreeMap, BTreeSet},
    io::{Cursor, Write},
    path::PathBuf,
    time::{Duration, Instant},
};
use zip::{ZipWriter, write::SimpleFileOptions};

fn package(reply: &str, permissions: Vec<Capability>, fields: &[&str]) -> Vec<u8> {
    let data = reply
        .as_bytes()
        .iter()
        .map(|b| format!("\\{b:02x}"))
        .collect::<String>();
    let output = (2048_u64 << 32) | reply.len() as u64;
    let wasm = wat::parse_str(format!(
        r#"(module
        (memory (export "memory") 4 8)
        (data (i32.const 2048) "{data}")
        (func (export "iris_abi_version") (result i32) i32.const 2)
        (func (export "iris_alloc") (param i32) (result i32) i32.const 32768)
        (func (export "iris_dealloc") (param i32 i32))
        (func (export "iris_on_event") (param i32 i32) (result i64) i64.const {output}))"#
    ))
    .unwrap();
    let mut manifest = serde_json::json!({"id":"fixture.runtime","name":"Runtime","version":"1","api_version":iris_api::PLUGIN_API_VERSION,"protocol":2,"abi":2,"entry":"plugin.wasm","permissions":permissions});
    if !fields.is_empty() {
        manifest["sensitive_keys"] = serde_json::json!(fields);
    }
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    for (name, bytes) in [
        ("plugin.json", serde_json::to_vec(&manifest).unwrap()),
        ("plugin.wasm", wasm),
    ] {
        zip.start_file(name, SimpleFileOptions::default()).unwrap();
        zip.write_all(&bytes).unwrap();
    }
    zip.finish().unwrap().into_inner()
}
struct Fixture {
    root: PathBuf,
    installer: Installer,
    installed: Installed,
    setup: Setup,
}
impl Fixture {
    fn new(reply: &str, grants: Vec<Capability>) -> Self {
        Self::with_fields(reply, grants, &[])
    }
    fn with_fields(reply: &str, grants: Vec<Capability>, fields: &[&str]) -> Self {
        let root = std::env::temp_dir().join(format!(
            "iris-v2-runtime-{}-{}",
            std::process::id(),
            next_id().unwrap()
        ));
        let resources = Resources::new().unwrap();
        let setup = Setup {
            resources: resources.clone(),
            state_directory: root.join("state"),
            temporary_directory: root.join("temp"),
            vault: CredentialVault::in_memory(),
            wake: Arc::new(|| {}),
        };
        let mut installer = Installer::for_test_dir(&root, resources.ledger.clone());
        let bytes = package(reply, grants.clone(), fields);
        let digest = Package::from_zip(&bytes, Provenance::User).unwrap().digest;
        let installed = installer
            .install(
                &bytes,
                Approval {
                    digest,
                    grants: grants.into_iter().collect(),
                    network: NetworkDeclaration::default(),
                    local_files: vec![],
                    subtitle_transfer: None,
                    previous: None,
                },
            )
            .unwrap();
        Self {
            root,
            installer,
            installed,
            setup,
        }
    }
    fn load(&self) -> Control {
        Control::load(
            &self.installer,
            self.installed.clone(),
            self.setup.clone(),
            &CancelToken::new(),
        )
        .unwrap()
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}
fn wait(mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(4);
    while !ready() {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn controls_share_global_budget_and_multi_window_media_lifetime_tracks_concurrent_windows() {
    let f = Fixture::new(r#"{"ok":[]}"#, vec![Capability::MediaSource]);
    let mut control = f.load();
    wait(|| control.status() == Status::Ready);
    assert!(
        Control::load(
            &f.installer,
            f.installed.clone(),
            f.setup.clone(),
            &CancelToken::new()
        )
        .is_err()
    );
    let a = Control::new_window_id().unwrap();
    let b = Control::new_window_id().unwrap();
    let c = Control::new_window_id().unwrap();
    let d = Control::new_window_id().unwrap();
    let e = Control::new_window_id().unwrap();
    let gen_a = Generation {
        media: Id(1),
        ..Generation::default()
    };
    let browser: crate::auth::BrowserOpen = Arc::new(|_, _, _| Err(ErrorCode::Denied));
    for win in [a, b, c, d] {
        control
            .attach_window(win, gen_a, None, Default::default(), browser.clone())
            .unwrap();
    }
    assert_eq!(
        control
            .attach_window(e, gen_a, None, Default::default(), browser.clone())
            .err(),
        Some(ErrorCode::QuotaExceeded)
    );
    let media_a = control.windows[&a].media.clone();
    let media_b = control.windows[&b].media.clone();
    let candidate = |control: &Control, window| {
        let generation = control.windows[&window].generation;
        control.playback_permit(window, generation, true).unwrap();
        control.windows[&window].next_media.get().unwrap().clone()
    };
    let before_seek = candidate(&control, a);
    control
        .advance_window(
            a,
            Generation {
                seek: Id(1),
                ..gen_a
            },
        )
        .unwrap();
    assert!(
        !media_a.is_cancelled(),
        "seeking must not stop the admitted relay"
    );
    assert!(before_seek.is_cancelled());
    let admitted = candidate(&control, a);
    control
        .advance_window(
            a,
            Generation {
                media: Id(2),
                ..Generation::default()
            },
        )
        .unwrap();
    assert!(media_a.is_cancelled());
    assert!(!admitted.is_cancelled());
    let skipped = candidate(&control, c);
    control
        .advance_window(
            c,
            Generation {
                media: Id(3),
                ..gen_a
            },
        )
        .unwrap();
    assert!(skipped.is_cancelled());
    assert!(
        !media_b.is_cancelled(),
        "advancing window A must not cancel window B's media relay"
    );
    control.close_window(a).unwrap();
    assert!(admitted.is_cancelled());
    assert!(!media_b.is_cancelled());

    control
        .attach_window(e, gen_a, None, Default::default(), browser)
        .unwrap();
    let media_e = control.windows[&e].media.clone();
    assert!(control.playback_permit(b, gen_a, false).is_ok());
    let pending = candidate(&control, e);
    control.stop();
    assert!(pending.is_cancelled());
    assert!(media_b.is_cancelled());
    assert!(media_e.is_cancelled());
    wait(|| control.is_quiescent());
    drop(control);
    wait(|| f.setup.resources.ledger.used(None, Resource::HostBytes) == 0);
    assert_eq!(f.setup.resources.ledger.used(None, Resource::WasmBytes), 0);
}

#[test]
fn global_callback_cannot_issue_window_playback_commands() {
    let f = Fixture::new(
        r#"{"ok":[{"command":"seek_absolute","seconds":5.0}]}"#,
        vec![Capability::ControlPlayback],
    );
    let mut control = f.load();
    wait(|| {
        control.poll();
        matches!(control.status(), Status::Failed(ErrorCode::Denied))
    });
    assert!(control.stopped);
    let diag = f.setup.resources.diagnostics.snapshot(
        &f.installed.plugin_id,
        None,
        &f.setup.resources.ledger,
    );
    let last_err = diag
        .last_error
        .expect("quarantine must record a diagnostic error");
    assert_eq!(last_err.code, Some(ErrorCode::Denied));
    assert!(
        last_err.message.contains("SeekAbsolute"),
        "expected violating command name in quarantine diagnostic, got: {}",
        last_err.message
    );
    wait(|| control.is_quiescent());
}

#[test]
fn read_state_filter_never_leaks_local_snapshot_through_other_events() {
    let snapshot = PlaybackSnapshot {
        uri: Some("file:///private.mov".into()),
        title: Some("private-title".into()),
        ..PlaybackSnapshot::default()
    };
    let caps = BTreeSet::from([Capability::UiOverlay]);
    let event = HostEvent::Command {
        id: "test".into(),
        snapshot: Some(snapshot.clone()),
    };
    let Some(HostEvent::Command { snapshot, .. }) = events::filter(event, &caps, &[], &[]).unwrap()
    else {
        panic!();
    };
    assert!(snapshot.is_none());
    assert!(
        events::filter(
            HostEvent::StateChanged {
                generation: Generation::default(),
                snapshot: PlaybackSnapshot {
                    uri: Some("file:///private.mov".into()),
                    ..PlaybackSnapshot::default()
                }
            },
            &caps,
            &[],
            &[],
        )
        .unwrap()
        .is_none()
    );
    assert!(
        events::filter(
            HostEvent::Tick {
                generation: Generation::default(),
                position: 2.0,
                duration: 4.0,
                paused: false
            },
            &caps,
            &[],
            &[],
        )
        .unwrap()
        .is_some()
    );
    assert!(
        events::filter(
            HostEvent::SourceBrowse {
                request_id: Id(1),
                source_id: "other-plugin-source".into(),
                folder_id: None,
                page: None,
                query: None,
                filters: BTreeMap::new()
            },
            &BTreeSet::from([Capability::MediaSource]),
            &[],
            &[],
        )
        .is_err()
    );
}

#[test]
fn opt_in_events_require_manifest_subscription_and_source_entry_action_checks_source_ownership() {
    let read_caps = BTreeSet::from([Capability::ReadState]);
    let opt_in_cases = [
        (
            "media_closed",
            HostEvent::MediaClosed {
                generation: Generation::default(),
            },
        ),
        (
            "media_ended",
            HostEvent::MediaEnded {
                generation: Generation::default(),
            },
        ),
        (
            "seeked",
            HostEvent::Seeked {
                generation: Generation::default(),
                position: 12.5,
            },
        ),
        (
            "workspace_changed",
            HostEvent::WorkspaceChanged {
                locale: "en".into(),
                theme_mode: "dark".into(),
                active_theme_id: "graphite".into(),
                fullscreen: false,
                always_on_top: false,
                sidebar_open: true,
                sidebar_mode: iris_api::v2::SidebarTab::Browse,
            },
        ),
        (
            "queue_changed",
            HostEvent::QueueChanged {
                len: 3,
                current_index: Some(1),
                order: iris_api::v2::QueueOrder::Sequential,
            },
        ),
    ];

    for (name, ev) in opt_in_cases {
        // Pre-existing v2 plugins with empty subscribe_events never receive additive events.
        assert!(
            events::filter(ev.clone(), &read_caps, &[], &[])
                .unwrap()
                .is_none(),
            "{name} must stay suppressed without opt-in"
        );
        // Opted-in without ReadState still suppressed.
        let sub = vec![name.to_owned()];
        assert!(
            events::filter(ev.clone(), &BTreeSet::new(), &[], &sub)
                .unwrap()
                .is_none(),
            "{name} requires ReadState"
        );
        // Opted-in with ReadState delivered.
        assert!(
            events::filter(ev, &read_caps, &[], &sub).unwrap().is_some(),
            "{name} should deliver when opted in"
        );
    }

    let own_sources = vec![SourceDescriptor {
        id: "own.src".into(),
        name: "Own".into(),
        ..Default::default()
    }];
    let action_event = |sid: &str| HostEvent::SourceEntryAction {
        source_id: sid.into(),
        folder_id: None,
        entry_id: "item-1".into(),
        action_id: "copy_url".into(),
    };
    let media_caps = BTreeSet::from([Capability::MediaSource]);
    assert!(
        events::filter(action_event("own.src"), &media_caps, &own_sources, &[])
            .unwrap()
            .is_some()
    );
    assert_eq!(
        events::filter(action_event("other.src"), &media_caps, &own_sources, &[]).err(),
        Some(ErrorCode::StaleHandle)
    );
    assert_eq!(
        events::filter(action_event("own.src"), &BTreeSet::new(), &own_sources, &[]).err(),
        Some(ErrorCode::Denied)
    );
}

#[test]
fn altered_approval_cannot_be_loaded_against_an_existing_record() {
    let f = Fixture::new(r#"{"ok":[]}"#, vec![Capability::MediaSource]);
    let mut changed = f.installed.clone();
    changed.grants.insert(Capability::Secrets);
    assert!(matches!(
        f.installer.load(&changed),
        Err(ErrorCode::StaleHandle)
    ));
    let record = f.root.join("packages/installed/fixture.runtime.json");
    std::fs::write(&record, serde_json::to_vec(&changed).unwrap()).unwrap();
    assert!(matches!(f.installer.load(&changed), Err(ErrorCode::Denied)));
}

#[test]
fn origin_granted_filter_accepts_net_transport_without_ui_modal() {
    let event = || HostEvent::OriginGranted {
        request_id: Id(1),
        origin: "http://192.168.1.61:9000".into(),
        grant: Some(Id(7)),
        insecure_auth: false,
    };
    assert!(
        events::filter(event(), &BTreeSet::from([Capability::NetTcp]), &[], &[])
            .unwrap()
            .is_some()
    );
    assert!(
        events::filter(
            event(),
            &BTreeSet::from([Capability::UiModal, Capability::NetTcp]),
            &[],
            &[],
        )
        .unwrap()
        .is_some()
    );
    assert_eq!(
        events::filter(event(), &BTreeSet::from([Capability::UiModal]), &[], &[]).err(),
        Some(ErrorCode::Denied)
    );
}

#[test]
fn attach_window_rollback_on_saturated_actor_allows_clean_retry_with_same_window_id() {
    let f = Fixture::new(r#"{"ok":[]}"#, vec![Capability::Notifications]);
    let mut control = f.load();
    wait(|| control.status() == Status::Ready);

    let gen0 = Generation::default();
    let browser: crate::auth::BrowserOpen = Arc::new(|_, _, _| Err(ErrorCode::Denied));

    // Exhaust all but 1 Handle for this owner so `services.open_window` succeeds while
    // `actor.open_window_with_event` fails inside `attach_window`, then verify retrying
    // the exact same `second` window Id succeeds cleanly without leaking retired scopes.
    let base_used = f
        .setup
        .resources
        .ledger
        .used(Some(&f.installed.installation_id), Resource::Handle);
    let hold = f
        .setup
        .resources
        .ledger
        .reserve(
            &f.installed.installation_id,
            &[(Resource::Handle, 128 - base_used - 1)],
        )
        .unwrap();

    let second = Control::new_window_id().unwrap();
    for _ in 0..9 {
        assert_eq!(
            control.attach_window(second, gen0, None, Default::default(), browser.clone()),
            Err(ErrorCode::QuotaExceeded)
        );
    }
    drop(hold);

    control
        .attach_window(second, gen0, None, Default::default(), browser)
        .unwrap();

    control.stop();
    wait(|| control.is_quiescent());
    drop(control);
    wait(|| f.setup.resources.ledger.used(None, Resource::HostBytes) == 0);
}

#[test]
fn only_control_load_registers_package_redaction() {
    let sample = "RuntimeMaple85=plainvalue";
    assert_eq!(iris_core::logging::redact_text(sample), sample);
    let f = Fixture::with_fields(r#"{"ok":[]}"#, vec![], &["RuntimeMaple85"]);
    assert_eq!(iris_core::logging::redact_text(sample), sample);
    drop(f.installer.load(&f.installed).unwrap());
    assert_eq!(iris_core::logging::redact_text(sample), sample);
    let cancel = CancelToken::new();
    cancel.cancel();
    assert!(matches!(
        Control::load(&f.installer, f.installed.clone(), f.setup.clone(), &cancel),
        Err(ErrorCode::Cancelled)
    ));
    assert_eq!(iris_core::logging::redact_text(sample), sample);
    let mut control = f.load();
    wait(|| control.status() == Status::Ready);
    assert_eq!(
        iris_core::logging::redact_text(sample),
        "RuntimeMaple85=<redacted>"
    );
    control.stop();
    wait(|| control.is_quiescent());
}

#[test]
fn control_load_rejects_incompatible_api_version_with_diagnostic() {
    let wasm = wat::parse_str(
        r#"(module
        (memory (export "memory") 1 2)
        (func (export "iris_abi_version") (result i32) i32.const 2)
        (func (export "iris_alloc") (param i32) (result i32) i32.const 1024)
        (func (export "iris_dealloc") (param i32 i32))
        (func (export "iris_on_event") (param i32 i32) (result i64) i64.const 0))"#,
    )
    .unwrap();

    // A malformed section after a valid Wasm header would fail compilation with
    // InvalidArgument. The API diagnosis must win before compilation or Init.
    let malformed = b"\0asm\x01\0\0\0\xff";
    for (suffix, api_ver, module) in [
        ("missing", None, wasm.as_slice()),
        ("future", Some("9.0.0"), wasm.as_slice()),
        ("old", Some("0.0.0"), malformed.as_slice()),
    ] {
        let root = std::env::temp_dir().join(format!(
            "iris-v2-runtime-api-{suffix}-{}-{}",
            std::process::id(),
            next_id().unwrap()
        ));
        let resources = Resources::new().unwrap();
        let setup = Setup {
            resources: resources.clone(),
            state_directory: root.join("state"),
            temporary_directory: root.join("temp"),
            vault: CredentialVault::in_memory(),
            wake: Arc::new(|| {}),
        };
        let mut installer = Installer::for_test_dir(&root, resources.ledger.clone());
        let mut manifest = serde_json::json!({
            "id": format!("fixture.api_{suffix}"),
            "name": "ApiGate",
            "version": "1.0.0",
            "protocol": 2,
            "abi": 2,
            "entry": "plugin.wasm",
            "permissions": []
        });
        if let Some(ver) = api_ver {
            manifest["api_version"] = serde_json::json!(ver);
        }
        let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
        for (name, bytes) in [
            ("plugin.json", serde_json::to_vec(&manifest).unwrap()),
            ("plugin.wasm", module.to_vec()),
        ] {
            zip.start_file(name, SimpleFileOptions::default()).unwrap();
            zip.write_all(&bytes).unwrap();
        }
        let bytes = zip.finish().unwrap().into_inner();
        let digest = Package::from_zip(&bytes, Provenance::User).unwrap().digest;
        let installed = installer
            .install(
                &bytes,
                Approval {
                    digest,
                    grants: BTreeSet::new(),
                    network: NetworkDeclaration::default(),
                    local_files: vec![],
                    subtitle_transfer: None,
                    previous: None,
                },
            )
            .unwrap();

        assert!(installer.read_manifest(&installed).is_some());
        let err = match Control::load(
            &installer,
            installed.clone(),
            setup.clone(),
            &CancelToken::new(),
        ) {
            Ok(_) => panic!("expected Control::load to fail for api_version={api_ver:?}"),
            Err(err) => err,
        };
        assert_eq!(err, ErrorCode::Unsupported);

        let snap = resources.diagnostics.snapshot(
            &installed.plugin_id,
            Some(&installed.installation_id),
            &resources.ledger,
        );
        let last_err = snap
            .last_error
            .expect("Control::load should record HostError diagnostic");
        assert_eq!(last_err.source, crate::DiagnosticSource::HostError);
        assert_eq!(last_err.code, Some(ErrorCode::Unsupported));
        if let Some(version) = api_ver {
            assert!(last_err.message.contains(version), "{}", last_err.message);
        }
        assert!(
            last_err.message.contains(iris_api::PLUGIN_API_VERSION),
            "expected diagnostic `{}` to include host PLUGIN_API_VERSION",
            last_err.message
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    // Simulate a pre-0.0.1 installed archive containing retired `"presets": [...]` and no `api_version`.
    let root = std::env::temp_dir().join(format!(
        "iris-v2-runtime-legacy-presets-{}-{}",
        std::process::id(),
        next_id().unwrap()
    ));
    let resources = Resources::new().unwrap();
    let setup = Setup {
        resources: resources.clone(),
        state_directory: root.join("state"),
        temporary_directory: root.join("temp"),
        vault: CredentialVault::in_memory(),
        wake: Arc::new(|| {}),
    };
    let installer = Installer::for_test_dir(&root, resources.ledger.clone());
    let legacy_manifest = serde_json::json!({
        "id": "fixture.legacy_presets",
        "name": "Legacy Preset Plugin",
        "version": "0.1.0",
        "protocol": 2,
        "abi": 2,
        "entry": "plugin.wasm",
        "permissions": [],
        "presets": [{"id": "cinema", "name": "Cinema"}]
    });
    let manifest_bytes = serde_json::to_vec(&legacy_manifest).unwrap();
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    for (name, bytes) in [
        ("plugin.json", manifest_bytes.as_slice()),
        ("plugin.wasm", wasm.as_slice()),
    ] {
        zip.start_file(name, SimpleFileOptions::default()).unwrap();
        zip.write_all(bytes).unwrap();
    }
    let archive_bytes = zip.finish().unwrap().into_inner();
    let mut hash = ring::digest::Context::new(&ring::digest::SHA256);
    for (path, bytes) in [
        ("plugin.json", manifest_bytes.as_slice()),
        ("plugin.wasm", wasm.as_slice()),
    ] {
        hash.update(&(path.len() as u64).to_le_bytes());
        hash.update(path.as_bytes());
        hash.update(&(bytes.len() as u64).to_le_bytes());
        hash.update(bytes);
    }
    let digest: [u8; 32] = hash.finish().as_ref().try_into().unwrap();
    let installation_id = "0123456789abcdef0123456789abcdef".to_owned();
    let digest_hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    let object = format!("{installation_id}-{digest_hex}.irisplugin");
    std::fs::create_dir_all(root.join("packages/objects")).unwrap();
    std::fs::create_dir_all(root.join("packages/installed")).unwrap();
    std::fs::write(root.join("packages/objects").join(&object), &archive_bytes).unwrap();
    let installed = crate::installation::Installed {
        plugin_id: "fixture.legacy_presets".into(),
        installation_id,
        digest,
        object,
        grants: BTreeSet::new(),
        network: NetworkDeclaration::default(),
        local_files: vec![],
        subtitle_transfer: None,
        github: None,
        commit_state: crate::installation::UpdateCommitState::Confirmed,
        previous_good: None,
    };
    std::fs::write(
        root.join("packages/installed/fixture.legacy_presets.json"),
        serde_json::to_vec(&installed).unwrap(),
    )
    .unwrap();

    assert!(
        installer.read_manifest(&installed).is_none(),
        "retired presets archive must be strictly rejected by read_manifest"
    );

    let err = match Control::load(
        &installer,
        installed.clone(),
        setup.clone(),
        &CancelToken::new(),
    ) {
        Ok(_) => panic!("Control::load must reject retired presets archive"),
        Err(err) => err,
    };
    assert_eq!(err, ErrorCode::InvalidArgument);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn log_rate_limiter_deduplicates_identical_repeats_within_cooldown_and_enforces_burst_cap() {
    use super::{LogDecision, LogRateLimiter};
    use iris_api::v2::LogLevel;
    use std::time::{Duration, Instant};

    let mut limiter = LogRateLimiter::new();
    let t0 = Instant::now();

    assert_eq!(
        limiter.decide(LogLevel::Warn, "cloud error 100103", t0),
        LogDecision::Emit { suppressed: 0 }
    );
    // Identical messages every 10s inside the 60s cooldown must be suppressed from events.jsonl.
    for step in 1..=5 {
        assert_eq!(
            limiter.decide(
                LogLevel::Warn,
                "cloud error 100103",
                t0 + Duration::from_secs(step * 10),
            ),
            LogDecision::SuppressedRepeat
        );
    }
    // Once cooldown expires, emit again with suppressed_since_last == 5.
    assert_eq!(
        limiter.decide(
            LogLevel::Warn,
            "cloud error 100103",
            t0 + Duration::from_secs(60),
        ),
        LogDecision::Emit { suppressed: 5 }
    );
    // A different message or level emits immediately with suppressed == 0.
    assert_eq!(
        limiter.decide(
            LogLevel::Error,
            "cloud error 100103",
            t0 + Duration::from_secs(61),
        ),
        LogDecision::Emit { suppressed: 0 }
    );
    assert_eq!(
        limiter.decide(
            LogLevel::Error,
            "different failure",
            t0 + Duration::from_secs(61),
        ),
        LogDecision::Emit { suppressed: 0 }
    );
    // Burst limit still caps > MAX_PER_SEC messages in the same 1s window.
    let burst_t = t0 + Duration::from_secs(120);
    for i in 0..LogRateLimiter::MAX_PER_SEC {
        assert_eq!(
            limiter.decide(LogLevel::Info, &format!("msg-{i}"), burst_t),
            LogDecision::Emit { suppressed: 0 }
        );
    }
    assert_eq!(
        limiter.decide(LogLevel::Info, "msg-overflow", burst_t),
        LogDecision::RateLimited
    );
}

#[test]
fn active_streams_count_includes_websocket_tcp_and_http_ledger_handles() {
    let root = std::env::temp_dir().join(format!("iris-v2-active-handles-{}", next_id().unwrap()));
    std::fs::create_dir_all(&root).unwrap();
    let resources = Resources::new().unwrap();
    let installer = Installer::for_test_dir(&root, resources.ledger.clone());
    let setup = Setup {
        resources: resources.clone(),
        state_directory: root.join("state"),
        temporary_directory: root.join("temp"),
        vault: CredentialVault::in_memory(),
        wake: Arc::new(|| {}),
    };
    let wat = r#"(module
        (memory (export "memory") 1 4)
        (func (export "iris_abi_version") (result i32) i32.const 2)
        (func (export "iris_alloc") (param i32) (result i32) i32.const 1024)
        (func (export "iris_dealloc") (param i32 i32))
        (func (export "iris_on_event") (param i32 i32) (result i64) i64.const 0)
    )"#;
    let wasm = wat::parse_str(wat).unwrap();
    let manifest = serde_json::json!({
        "id": "fixture.handles",
        "name": "Handles",
        "version": "1.0.0",
        "api_version": iris_api::PLUGIN_API_VERSION,
        "protocol": 2,
        "abi": 2,
        "entry": "plugin.wasm",
        "permissions": []
    });
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    for (name, bytes) in [
        ("plugin.json", serde_json::to_vec(&manifest).unwrap()),
        ("plugin.wasm", wasm),
    ] {
        zip.start_file(name, SimpleFileOptions::default()).unwrap();
        zip.write_all(&bytes).unwrap();
    }
    let bytes = zip.finish().unwrap().into_inner();
    let pkg = crate::package::Package::from_zip(&bytes, crate::package::Provenance::User).unwrap();
    let mut installer_mut = installer.clone();
    let installed = installer_mut
        .install(
            &bytes,
            Approval {
                digest: pkg.digest,
                grants: BTreeSet::new(),
                network: NetworkDeclaration::default(),
                local_files: vec![],
                subtitle_transfer: None,
                previous: None,
            },
        )
        .unwrap();
    let control = Control::load(&installer, installed.clone(), setup, &CancelToken::new()).unwrap();
    let owner = &installed.installation_id;
    assert_eq!(control.active_streams_count(), 0);

    let ws = resources
        .ledger
        .reserve(owner, &[(Resource::WebSocket, 1)])
        .unwrap();
    assert_eq!(control.active_streams_count(), 1);
    let tcp = resources
        .ledger
        .reserve(owner, &[(Resource::Tcp, 2)])
        .unwrap();
    assert_eq!(control.active_streams_count(), 3);
    let http = resources
        .ledger
        .reserve(owner, &[(Resource::Http, 1)])
        .unwrap();
    assert_eq!(control.active_streams_count(), 4);

    drop(http);
    assert_eq!(control.active_streams_count(), 3);
    drop(tcp);
    assert_eq!(control.active_streams_count(), 1);
    drop(ws);
    assert_eq!(control.active_streams_count(), 0);

    drop(control);
    let _ = std::fs::remove_dir_all(&root);
}
