use super::enhance::EnhancementState;
use super::{
    ActionKind, EnhancementOutcome, POLL_ACTION_LIMIT, REMOTE_THUMB_LEASE_BYTES, ReadyEffect,
    RetainedThumbnail, WindowSession,
};
use crate::{
    hub::{Config, Hub},
    installation::{Approval, Installer},
    ledger::{Ledger, Resource},
    package::{Package, Provenance},
    runtime::{Resources, Setup},
};
use futures::StreamExt;
use iris_api::v2::{Capability, ErrorCode, Generation, HostEvent, Id};
use iris_core::vault::CredentialVault;
use std::{
    collections::BTreeSet,
    io::{Cursor, Write},
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

pub(super) struct TestDir(pub(super) PathBuf);

impl WindowSession {
    /// Simulate a reply arriving between reading inbox readiness and
    /// consuming component receipts in the same window poll.
    pub(crate) fn poll_before_attachment(&mut self, installation: &str) {
        self.ready.remove(installation);
        self.poll_components(&mut super::PollReport::default());
    }

    pub(crate) fn client(&self) -> &crate::hub::Client {
        &self.client
    }
}

impl TestDir {
    pub(super) fn new(label: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("iris-ws-test-{label}-{}-{id}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[track_caller]
pub(super) fn wait(mut check: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !check() {
        assert!(
            Instant::now() < deadline,
            "timed out waiting in WindowSession test"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

pub(super) fn activate_ws(ws: &mut WindowSession, id: &str) {
    wait(|| {
        ws.poll();
        ws.list().iter().any(|p| {
            p.id == id
                && p.enabled
                && matches!(
                    p.status,
                    crate::hub::PluginStatus::Dormant
                        | crate::hub::PluginStatus::Loading
                        | crate::hub::PluginStatus::Ready
                )
        })
    });
    ws.activate_plugin(id).unwrap();
}

fn build_plugin_zip(id: &str, perms: &[Capability], wat_src: &str) -> Vec<u8> {
    build_plugin_zip_with_events(id, perms, wat_src, &[])
}

pub(super) fn build_plugin_zip_with_events(
    id: &str,
    perms: &[Capability],
    wat_src: &str,
    events: &[&str],
) -> Vec<u8> {
    build_plugin_zip_with(
        id,
        perms,
        wat_src,
        serde_json::json!({"subscribe_events": events}),
    )
}

pub(super) fn build_plugin_zip_with(
    id: &str,
    perms: &[Capability],
    wat_src: &str,
    extra: serde_json::Value,
) -> Vec<u8> {
    let wasm = wat::parse_str(wat_src).expect("valid WAT");
    let mut manifest = serde_json::json!({
        "id": id,
        "name": id,
        "version": "0.1.0",
        "api_version": iris_api::PLUGIN_API_VERSION,
        "protocol": 2,
        "abi": 2,
        "entry": "plugin.wasm",
        "permissions": perms,
        "commands": [{"id": "go", "title": "Go"}]
    });
    for (key, value) in extra.as_object().unwrap() {
        manifest[key] = value.clone();
    }
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let opts = zip::write::SimpleFileOptions::default();
    zip.start_file("plugin.json", opts).unwrap();
    zip.write_all(&serde_json::to_vec(&manifest).unwrap())
        .unwrap();
    zip.start_file("plugin.wasm", opts).unwrap();
    zip.write_all(&wasm).unwrap();
    zip.finish().unwrap().into_inner()
}

pub(super) fn single_reply_wat(reply_json: &str) -> String {
    let data = reply_json
        .bytes()
        .map(|b| format!("\\{b:02x}"))
        .collect::<String>();
    format!(
        r#"(module
            (memory (export "memory") 4 8)
            (data (i32.const 2048) "{data}")
            (data (i32.const 16384) "\7b\22ok\22:[]\7d")
            (func (export "iris_abi_version") (result i32) i32.const 2)
            (func (export "iris_alloc") (param i32) (result i32) i32.const 32768)
            (func (export "iris_dealloc") (param i32 i32))
            (func $window (param $ptr i32) (param $len i32) (result i32)
                (local $i i32)
                (block $end (loop $scan
                    local.get $i i32.const 16 i32.add local.get $len i32.gt_u br_if $end
                    local.get $ptr local.get $i i32.add i64.load align=1 i64.const {first} i64.eq
                    local.get $ptr local.get $i i32.add i64.load offset=8 align=1 i64.const {second} i64.eq
                    i32.and if i32.const 1 return end
                    local.get $i i32.const 1 i32.add local.set $i br $scan))
                i32.const 0)
            (func (export "iris_on_event") (param $ptr i32) (param $len i32) (result i64)
                local.get $ptr local.get $len call $window
                if (result i64) i64.const {window_reply} else i64.const {empty_reply} end)
        )"#,
        window_reply = (2048_u64 << 32) | reply_json.len() as u64,
        empty_reply = (16384_u64 << 32) | 9,
        first = u64::from_le_bytes(*b"\"event\":"),
        second = u64::from_le_bytes(*b"\"window\"")
    )
}

#[test]
fn clearing_lut_rejects_late_preparation_with_or_without_an_applied_filter() {
    for applied_owner in [None, Some("plugin"), Some("other")] {
        let mut state = EnhancementState::new(Generation::default());
        state.lut_owner = applied_owner.map(str::to_owned);
        let key = ("plugin".into(), "lut".into());
        let other = ("other".into(), "lut".into());
        let track = ("plugin".into(), "track:subtitle".into());
        {
            let mut ready = state.ready.lock().unwrap();
            ready.insert_pending_for_test(key.clone(), Id(1), false);
            ready.insert_pending_for_test(other.clone(), Id(2), false);
            ready.insert_pending_for_test(track.clone(), Id(3), false);
        }

        assert_eq!(state.cancel_lut("plugin"), applied_owner == Some("plugin"));
        assert!(
            !state.ready.lock().unwrap().finish_job(&key, Id(1)),
            "cleared LUT must never apply"
        );
        // Keep native ownership until the caller successfully clears the filter.
        assert_eq!(state.lut_owner.as_deref(), applied_owner);
        assert!(state.ready.lock().unwrap().finish_job(&other, Id(2)));
        assert!(state.ready.lock().unwrap().finish_job(&track, Id(3)));
    }
}

#[test]
fn a_late_cleared_lut_cannot_consume_a_newer_preparation() {
    let mut state = EnhancementState::new(Generation::default());
    let key = ("plugin".into(), "lut".into());
    state
        .ready
        .lock()
        .unwrap()
        .insert_pending_for_test(key.clone(), Id(1), false);
    assert!(!state.cancel_lut("plugin"));
    state
        .ready
        .lock()
        .unwrap()
        .insert_pending_for_test(key.clone(), Id(2), false);
    assert!(!state.ready.lock().unwrap().finish_job(&key, Id(1)));
    assert!(state.ready.lock().unwrap().finish_job(&key, Id(2)));
    assert!(!state.ready.lock().unwrap().finish_job(&key, Id(2)));
}

#[test]
fn retained_thumbnail_releases_lease_on_none_and_holds_until_drop_on_some() {
    let ledger = Ledger::default();
    let lease_none = ledger
        .reserve("owner", &[(Resource::HostBytes, REMOTE_THUMB_LEASE_BYTES)])
        .unwrap();
    let neg: RetainedThumbnail<u32> = RetainedThumbnail::new(None, lease_none);
    assert!(neg.image.is_none());
    assert_eq!(ledger.used(Some("owner"), Resource::HostBytes), 0);

    let lease_some = ledger
        .reserve("owner", &[(Resource::HostBytes, REMOTE_THUMB_LEASE_BYTES)])
        .unwrap();
    let pos = RetainedThumbnail::new(Some(7u32), lease_some);
    assert_eq!(
        ledger.used(Some("owner"), Resource::HostBytes),
        REMOTE_THUMB_LEASE_BYTES
    );
    drop(pos);
    assert_eq!(ledger.used(Some("owner"), Resource::HostBytes), 0);
}

#[test]
fn bounded_poll_enforces_action_limits_rearms_wake_and_drops_stale_generations() {
    let dir = TestDir::new("bounded-poll");
    let resources = Resources::new().unwrap();
    let mut installer = Installer::for_test_dir(&dir.0, resources.ledger.clone());

    // Emit 40 `TogglePlayback` commands in one guest response (> POLL_ACTION_LIMIT = 32).
    let reply = serde_json::to_string(&iris_api::v2::Reply::Ok {
        ok: vec![iris_api::v2::HostCommand::TogglePlayback; 40],
    })
    .unwrap();
    let zip_bytes = build_plugin_zip(
        "test.burst",
        &[Capability::ControlPlayback],
        &single_reply_wat(&reply),
    );
    let pkg = Package::from_zip(&zip_bytes, Provenance::User).unwrap();
    installer
        .install(
            &zip_bytes,
            Approval {
                digest: pkg.digest,
                grants: pkg.manifest.permissions.into_iter().collect(),
                network: pkg.manifest.network,
                local_files: vec![],
                subtitle_transfer: None,
                previous: None,
            },
        )
        .unwrap();

    let hub = Hub::new(Config {
        installer,
        bootstrap: None,
        disabled: BTreeSet::new(),
        runtime: Setup {
            resources: resources.clone(),
            state_directory: dir.0.join("state"),
            temporary_directory: dir.0.join("temp"),
            vault: CredentialVault::in_memory(),
            wake: Arc::new(|| {}),
        },
    })
    .unwrap();
    let (client, mut wake_rx) = hub.open_window(Generation::default(), None).unwrap();
    let mut session = WindowSession::new(client, None);
    activate_ws(&mut session, "test.burst");

    // `WindowOpened` emits 40 `toggle_playback` commands (> POLL_ACTION_LIMIT = 32).
    wait(|| session.client.queued_commands() == 40);
    while wake_rx.try_recv().is_ok() {}
    let first = session.poll();
    assert_eq!(first.actions.len(), POLL_ACTION_LIMIT);
    drop(first);
    // Remaining 8 commands stayed in Inbox and re-armed `wake_rx`!
    assert!(
        futures::executor::block_on(async { futures::poll!(wake_rx.next()) }).is_ready(),
        "bounded poll must re-arm wake channel when unread commands remain"
    );
    let second = session.poll();
    assert_eq!(second.actions.len(), 40 - POLL_ACTION_LIMIT);
    assert!(second.actions.iter().all(|a| matches!(
        a.kind,
        ActionKind::Player(iris_core::player::Command::TogglePlayback)
    )));

    // Lifecycle and command notifications share a coalescing wake. Draining
    // the channel does not clear the inbox's wake_pending bit. Wait for the
    // actual batch before invalidating its generation.
    let sent = session.send_to(
        "test.burst",
        HostEvent::Command {
            id: "go".into(),
            snapshot: None,
        },
    );
    assert!(sent.notices.is_empty());
    wait(|| session.client.queued_commands() == 40);
    session.advance_media().unwrap();
    let after_advance = session.poll();
    assert!(
        after_advance.actions.is_empty(),
        "commands emitted for superseded media generation must be dropped"
    );

    drop((second, after_advance, session, hub));
    wait(|| resources.ledger.used(None, Resource::HostBytes) == 0);
}

#[test]
fn window_session_registers_and_clears_active_stream_on_open_failure_switch_stop_and_close() {
    let dir = TestDir::new("stream-lifecycle");
    let resources = Resources::new().unwrap();
    let mut installer = Installer::for_test_dir(&dir.0, resources.ledger.clone());

    let timeline_reply = serde_json::to_string(&iris_api::v2::Reply::Ok {
        ok: vec![iris_api::v2::HostCommand::SetTimelineMeta {
            activity: Vec::new(),
            media: Id(0),
            generation: Generation::default(),
            chapters: vec![iris_api::v2::enhance::Chapter {
                start_ms: 0.into(),
                title: "Intro".into(),
            }],
            heat: Vec::new(),
            skip: Vec::new(),
        }],
    })
    .unwrap();
    let noop_wat = single_reply_wat(&timeline_reply);
    let zip_bytes = build_plugin_zip(
        "test.stream",
        &[Capability::MediaSource, Capability::MediaEnhance],
        &noop_wat,
    );
    let pkg = Package::from_zip(&zip_bytes, Provenance::User).unwrap();
    installer
        .install(
            &zip_bytes,
            Approval {
                digest: pkg.digest,
                grants: pkg.manifest.permissions.into_iter().collect(),
                network: pkg.manifest.network,
                local_files: vec![],
                subtitle_transfer: None,
                previous: None,
            },
        )
        .unwrap();
    let record = installer.record("test.stream").unwrap().unwrap();
    let hub = Hub::new(Config {
        installer,
        bootstrap: None,
        disabled: BTreeSet::new(),
        runtime: Setup {
            resources: resources.clone(),
            state_directory: dir.0.join("state"),
            temporary_directory: dir.0.join("temp"),
            vault: CredentialVault::in_memory(),
            wake: Arc::new(|| {}),
        },
    })
    .unwrap();
    let (client, _) = hub.open_window(Generation::default(), None).unwrap();
    let mut ws = WindowSession::new(client, None);
    activate_ws(&mut ws, "test.stream");
    let mut timeline_req = None;
    wait(|| {
        let r = ws.poll();
        for act in r.actions {
            if let ActionKind::Enhancement(req) = act.kind {
                timeline_req = Some(req);
            }
        }
        ws.enabled("test.stream") && timeline_req.is_some()
    });

    // Execute timeline enhancement and verify ReadyEffect::Timeline ownership handle.
    let outcome = ws.execute_enhancement(timeline_req.unwrap(), true, 0, || {
        Err(iris_core::store::AnnotationError::Denied)
    });
    match outcome {
        EnhancementOutcome::Immediate(ReadyEffect::Timeline(lease)) => {
            assert_eq!(lease.chapters().len(), 1);
            ws.commit_timeline(lease);
            assert!(ws.timeline_ranges().is_some());
        }
        _ => panic!("expected Immediate(ReadyEffect::Timeline)"),
    }

    let make_playback = |generation: Generation| {
        // Dropping a prior Playback/ScopedPlayback wakes its BoundRelay listener thread
        // asynchronously; wait for that listener to exit before reserving a new session.
        wait(|| resources.ledger.used(None, Resource::PlaybackSession) == 0);
        let grant = crate::network::NetworkGrant::new(
            record.installation_id.clone(),
            BTreeSet::new(),
            Default::default(),
            &resources.ledger,
        )
        .unwrap();
        let factory =
            crate::stream::remote::RemoteFactory::new(grant, resources.ledger.clone()).unwrap();
        let bound = crate::stream::relay::BoundRelay::bind().unwrap();
        let stream_session = crate::stream::session::StreamSession::new(
            crate::stream::session::new_session_id().unwrap(),
            generation,
            bound.authority().unwrap(),
            factory,
            None,
        )
        .unwrap();
        let reader = Arc::new(
            crate::stream::reader::MemoryReader::new(
                vec![0u8; 32],
                &record.installation_id,
                &resources.ledger,
            )
            .unwrap(),
        );
        stream_session
            .commit(stream_session.prepare_reader(reader).unwrap())
            .unwrap();
        let url = stream_session.root_url().unwrap();
        crate::stream::prepare::Playback {
            relay: bound.start(stream_session).unwrap(),
            url,
            profile: None,
            kind: iris_core::library::Kind::Audio,
            title: "Clip".into(),
            source_id: Some("src".into()),
            entry_id: Some("ep".into()),
            is_live: false,
            photo: None,
            attachments: Vec::new(),
            chapters: Vec::new(),
            variants: Vec::new(),
            active_variant: None,
            notice_lease: None,
            details: None,
            default_start: None,
            playlist_index: None,
        }
    };

    // 1. Stale generation admission is rejected immediately.
    let stale_pb = make_playback(Generation {
        media: Id(99),
        seek: Id(0),
        context: Id(0),
    });
    assert!(matches!(
        ws.admit_playback(
            "test.stream",
            Generation {
                media: Id(99),
                seek: Id(0),
                context: Id(0),
            },
            stale_pb,
            |_| Ok::<_, &str>(())
        ),
        Err(ErrorCode::StaleHandle)
    ));
    assert!(!ws.has_active_stream_for(None));

    // A current notification cannot admit a relay prepared for another item.
    let wrong_relay = make_playback(Generation {
        media: Id(ws.generation().media.0 + 1),
        ..ws.generation()
    });
    assert!(matches!(
        ws.admit_playback(
            "test.stream",
            ws.generation(),
            wrong_relay,
            |_| Ok::<_, ()>(())
        ),
        Err(ErrorCode::StaleHandle)
    ));
    assert!(!ws.has_active_stream_for(None));

    // 2. Open failure clears active stream and cancels StreamSession immediately.
    let fail_pb = make_playback(ws.generation());
    let fail_res = ws
        .admit_playback("test.stream", ws.generation(), fail_pb, |_| {
            Err::<(), _>("open failed")
        })
        .unwrap();
    assert!(fail_res.is_err());
    assert!(!ws.has_active_stream_for(None));

    // 3. Successful admission registers active stream; explicit stop (`clear_active_stream`) clears it.
    let ok_pb = make_playback(ws.generation());
    let mut kept_scoped = None;
    ws.admit_playback("test.stream", ws.generation(), ok_pb, |scoped| {
        kept_scoped = Some(scoped);
        Ok::<_, &str>(())
    })
    .unwrap()
    .unwrap();
    assert!(ws.has_active_stream_for(None));
    assert!(ws.has_active_stream_for(Some("test.stream")));
    assert!(!ws.has_active_stream_for(Some("other.plugin")));
    ws.clear_active_stream();
    assert!(!ws.has_active_stream_for(None));
    drop(kept_scoped);

    // 4. Media switch (`advance_media`) clears active stream and resets timeline.
    let switch_pb = make_playback(ws.generation());
    let mut switch_scoped = None;
    ws.admit_playback("test.stream", ws.generation(), switch_pb, |scoped| {
        switch_scoped = Some(scoped);
        Ok::<_, &str>(())
    })
    .unwrap()
    .unwrap();
    assert!(ws.has_active_stream_for(Some("test.stream")));
    ws.advance_media().unwrap();
    assert!(!ws.has_active_stream_for(None));
    assert!(ws.timeline_ranges().is_none());
    drop(switch_scoped);

    // 5. Window close (`shutdown`) cancels & clears active stream.
    let close_pb = make_playback(ws.generation());
    let mut close_scoped = None;
    ws.admit_playback("test.stream", ws.generation(), close_pb, |scoped| {
        close_scoped = Some(scoped);
        Ok::<_, &str>(())
    })
    .unwrap()
    .unwrap();
    assert!(ws.has_active_stream_for(Some("test.stream")));
    ws.shutdown();
    assert!(!ws.has_active_stream_for(None));
    assert!(close_scoped.unwrap().stream.is_cancelled());

    drop((ws, hub));
    wait(|| {
        resources.ledger.used(None, Resource::HostBytes) == 0
            && resources.ledger.used(None, Resource::PlaybackSession) == 0
    });
    assert_eq!(resources.ledger.used(None, Resource::PlaybackSession), 0);
}

#[test]
fn attachment_preparation_enforces_format_owner_quota_and_holds_ledger_until_external_track_drop() {
    use crate::{
        actor::{Executor, Operation, TaskContext},
        enhancement::{AttachmentRegistry, AttachmentSpec},
        files::{FileExecutor, FileSetup},
        instance::Blob,
        network::NetworkGrant,
        runtime::WindowAccess,
    };
    use iris_api::v2::{
        NetworkDeclaration, Role,
        enhance::{EnhancementResource, SubtitleFormat},
        task::{ArtifactFormat, Task},
    };
    use iris_base::net::http_client::HttpCancel;
    use iris_core::player::ExternalTrack;
    use std::collections::BTreeMap;

    let root = TestDir::new("host-attach-contract");
    let resources = Resources::new().unwrap();
    let ledger = resources.ledger.clone();
    let caps = BTreeSet::from([Capability::MediaEnhance]);
    let network = NetworkGrant::new(
        "enhance-test".into(),
        caps.clone(),
        NetworkDeclaration::default(),
        &ledger,
    )
    .unwrap();
    let files = FileExecutor::new(FileSetup {
        network: network.clone(),
        ledger: ledger.clone(),
        capabilities: caps.clone(),
        temporary_directory: root.0.clone(),
    })
    .unwrap();
    let access = WindowAccess {
        instance: Id(1),
        generation: Generation::default(),
        owner: "enhance-test".into(),
        capabilities: caps,
        network,
        files,
        resources,
        cancel: HttpCancel::default(),
        attachments: Arc::new(AttachmentRegistry::default()),
        standby_gate: Arc::new(crate::runtime::StandbyGate::default()),
    };
    let run = |task, blobs: &BTreeMap<u64, Arc<Blob>>| {
        let context = TaskContext {
            instance_id: access.instance,
            window: Some(Id(2)),
            owner: access.owner.clone(),
            role: Role::Control,
            generation: access.generation,
            cancel: access.cancel.clone(),
            ledger: ledger.clone(),
        };
        match access.files.prepare(task, blobs, context).unwrap() {
            Operation::Blocking(job) => job().unwrap(),
            _ => panic!("expected blocking artifact job"),
        }
    };
    let created = run(
        Task::ArtifactBegin {
            format: ArtifactFormat::WebVtt,
        },
        &BTreeMap::new(),
    );
    let writer = Id(created.value["artifact_writer"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap());
    let vtt = b"WEBVTT\n\n00:00.000 --> 00:03.000\nReceipt\n".to_vec();
    let blobs = BTreeMap::from([(9, Arc::new(Blob::new(&ledger, &access.owner, vtt).unwrap()))]);
    let written = run(
        Task::ArtifactWrite {
            handle: writer,
            blob: Id(9),
            finish: true,
        },
        &blobs,
    );
    let artifact = Id(written.value["artifact"].as_str().unwrap().parse().unwrap());
    let spec = || AttachmentSpec {
        id: "subtitle".into(),
        label: "Receipt".into(),
        lang: None,
        subtitle: Some(SubtitleFormat::WebVtt),
        resource: EnhancementResource::Artifact { handle: artifact },
        inline_blob: None,
    };

    // 1. Format mismatch -> InvalidArgument.
    let mut wrong = spec();
    wrong.subtitle = Some(SubtitleFormat::Ass);
    assert!(matches!(
        access.prepare_attachment(wrong),
        Err(ErrorCode::InvalidArgument)
    ));

    // 2. Installation owner mismatch -> Denied.
    let mut unauthorized = access.clone();
    unauthorized.owner = "another-installation".into();
    assert!(matches!(
        unauthorized.prepare_attachment(spec()),
        Err(ErrorCode::Denied)
    ));
    drop(unauthorized);

    // 3. Per-plugin 8-track quota -> 9th rejected with QuotaExceeded.
    let track: Arc<dyn ExternalTrack> = access.prepare_attachment(spec()).unwrap();
    let extra: Vec<_> = (0..7)
        .map(|_| access.prepare_attachment(spec()).unwrap())
        .collect();
    assert!(matches!(
        access.prepare_attachment(spec()),
        Err(ErrorCode::QuotaExceeded)
    ));
    drop(extra);
    assert_eq!(
        ledger.used(Some(&access.owner), Resource::EnhancementTrack),
        1
    );

    // 4. Simulated native receipt queue holds EnhancementTrack reservation after revoke until dropped.
    let mut in_flight_receipts: Vec<Arc<dyn ExternalTrack>> = vec![track.clone()];
    drop(track);
    assert_eq!(ledger.used(None, Resource::EnhancementTrack), 1);
    in_flight_receipts.clear();
    assert_eq!(ledger.used(None, Resource::EnhancementTrack), 0);

    // 5. Inline subtitle Blob attaches cleanly, rejects ASS [Fonts], rejects > 1 MiB, and
    //    is unsupported for audio tracks.
    let vtt_blob = Arc::new(
        Blob::new(
            &ledger,
            &access.owner,
            b"WEBVTT\n\n00:00.000 --> 00:02.000\nInline\n".to_vec(),
        )
        .unwrap(),
    );
    let inline_track = access
        .prepare_attachment(AttachmentSpec {
            id: "inline-sub".into(),
            label: "Inline VTT".into(),
            lang: Some("en".into()),
            subtitle: Some(SubtitleFormat::WebVtt),
            resource: EnhancementResource::Blob { blob: Id(10) },
            inline_blob: Some(vtt_blob.clone()),
        })
        .unwrap();
    assert!(!inline_track.is_audio());
    drop(inline_track);

    let bad_ass_blob = Arc::new(
        Blob::new(
            &ledger,
            &access.owner,
            b"[Script Info]\nTitle: Bad\n[Fonts]\nfontname: evil\n[Events]\n".to_vec(),
        )
        .unwrap(),
    );
    assert!(matches!(
        access.prepare_attachment(AttachmentSpec {
            id: "bad-ass".into(),
            label: "Bad ASS".into(),
            lang: None,
            subtitle: Some(SubtitleFormat::Ass),
            resource: EnhancementResource::Blob { blob: Id(11) },
            inline_blob: Some(bad_ass_blob),
        }),
        Err(ErrorCode::Unsupported)
    ));
    assert!(matches!(
        Blob::new(&ledger, &access.owner, vec![b'a'; (1 << 20) + 1]),
        Err(ErrorCode::QuotaExceeded)
    ));
    assert!(matches!(
        access.prepare_attachment(AttachmentSpec {
            id: "missing-blob".into(),
            label: "Missing".into(),
            lang: None,
            subtitle: Some(SubtitleFormat::WebVtt),
            resource: EnhancementResource::Blob { blob: Id(12) },
            inline_blob: None,
        }),
        Err(ErrorCode::StaleHandle)
    ));
    let foreign_blob = Arc::new(
        Blob::new(
            &ledger,
            "other-plugin",
            b"WEBVTT\n\n00:00.000 --> 00:01.000\nForeign\n".to_vec(),
        )
        .unwrap(),
    );
    assert!(matches!(
        access.prepare_attachment(AttachmentSpec {
            id: "foreign-blob".into(),
            label: "Foreign".into(),
            lang: None,
            subtitle: Some(SubtitleFormat::WebVtt),
            resource: EnhancementResource::Blob { blob: Id(13) },
            inline_blob: Some(foreign_blob),
        }),
        Err(ErrorCode::Denied)
    ));
    assert!(matches!(
        access.prepare_attachment(AttachmentSpec {
            id: "inline-audio".into(),
            label: "Audio".into(),
            lang: None,
            subtitle: None,
            resource: EnhancementResource::Blob { blob: Id(10) },
            inline_blob: Some(vtt_blob),
        }),
        Err(ErrorCode::Unsupported)
    ));

    access.cancel.cancel();
    access.files.stop();
    drop((created, written, blobs));
    wait(|| access.files.is_quiescent());
    drop(access);
    wait(|| {
        ledger.used(None, Resource::HostBytes) == 0 && ledger.used(None, Resource::TempBytes) == 0
    });
}

#[test]
fn monitor_lut_and_scoped_stream_ports_hold_ledger_until_consumer_releases_handles() {
    use crate::{
        files::TempRoot,
        lut::MonitorLut,
        network::NetworkGrant,
        stream::{
            prepare::{AttachmentView, Playback},
            reader::MemoryReader,
            relay::BoundRelay,
            remote::RemoteFactory,
            session::{StreamSession, new_session_id},
        },
    };
    use iris_api::v2::NetworkDeclaration;
    use iris_base::net::http_client::HttpCancel;
    use iris_core::{
        library::Kind,
        player::{MonitorLutFilter, ScopedPlayback},
    };

    // 1. Rapid MonitorLut replacements held by a simulated native receipt queue keep TempBytes
    // reserved until all retired `Arc<dyn MonitorLutFilter>` handles drop.
    let lut_dir = TestDir::new("lut-[,;' port");
    let ledger = Ledger::default();
    let root = TempRoot::new(&lut_dir.0, "lut-port".into(), ledger.clone()).unwrap();
    let cancel = HttpCancel::default();
    let make_lut = |rgb: &str| -> Arc<dyn MonitorLutFilter> {
        let mut writer = root.writer("cube").unwrap();
        let cube = format!("LUT_3D_SIZE 2\n{}", format!("{rgb}\n").repeat(8));
        writer.write(cube.as_bytes(), &cancel).unwrap();
        MonitorLut::prepare(writer.finish(&cancel).unwrap(), &ledger, &cancel).unwrap()
    };
    let mut pending_native_replies = vec![make_lut("1 0 0"), make_lut("0 1 0"), make_lut("0 0 1")];
    assert!(ledger.used(None, Resource::TempBytes) > 0);
    pending_native_replies.clear();
    wait(|| {
        root.is_quiescent()
            && ledger.used(None, Resource::HostBytes) == 0
            && ledger.used(None, Resource::TempBytes) == 0
    });
    drop(root);

    // 2. `Playback::into_scoped` exercises the `ScopedStream` port without `Session`.
    let grant = NetworkGrant::new(
        "scoped-port".into(),
        BTreeSet::new(),
        NetworkDeclaration::default(),
        &ledger,
    )
    .unwrap();
    let factory = RemoteFactory::new(grant.clone(), ledger.clone()).unwrap();
    let bound = BoundRelay::bind().unwrap();
    let session = StreamSession::new(
        new_session_id().unwrap(),
        Generation::default(),
        bound.authority().unwrap(),
        factory,
        None,
    )
    .unwrap();
    let mem = |bytes: Vec<u8>| Arc::new(MemoryReader::new(bytes, "scoped-port", &ledger).unwrap());
    session
        .commit(session.prepare_reader(mem(vec![1u8; 64])).unwrap())
        .unwrap();
    let sub_url = session
        .add_attachment("sub", "vtt", mem(b"WEBVTT\n\n".to_vec()))
        .unwrap();
    let mut expected_photo = iris_core::photo::Photo::default();
    expected_photo.size = Some((1200, 800));
    expected_photo.rotate_cw = 90;
    let playback = Arc::new(Playback {
        relay: bound.start(session.clone()).unwrap(),
        url: session.root_url().unwrap(),
        profile: None,
        kind: Kind::Video,
        title: "PortClip".into(),
        source_id: Some("src".into()),
        entry_id: Some("ep".into()),
        is_live: false,
        photo: Some(Box::new(expected_photo)),
        attachments: vec![AttachmentView {
            id: "sub".into(),
            url: sub_url,
            label: "Sub".into(),
            lang: Some("en".into()),
            default: true,
            audio: false,
        }],
        chapters: Vec::new(),
        variants: Vec::new(),
        active_variant: None,
        notice_lease: None,
        details: None,
        default_start: None,
        playlist_index: None,
    });
    let scoped: Arc<ScopedPlayback> = playback.clone().into_scoped();
    assert_eq!(scoped.title, "PortClip");
    assert_eq!(scoped.attachments.len(), 1);
    assert_eq!(
        scoped.photo.as_ref().and_then(|p| p.size),
        Some((1200, 800))
    );
    assert_eq!(scoped.photo.as_ref().map(|p| p.rotate_cw), Some(90));
    scoped.stream.advance_seek().unwrap();
    assert_eq!(session.generation().seek, Id(1));
    scoped.stream.stop();
    wait(|| playback.relay.is_quiescent());
    drop((scoped, playback, session, grant));
    assert_eq!(ledger.used(None, Resource::HostBytes), 0);
    assert_eq!(ledger.used(None, Resource::RelayWorker), 0);
}

fn build_plugin_zip_with_theme(
    id: &str,
    perms: &[Capability],
    theme: Option<&iris_api::UiThemeSpec>,
    wat_src: &str,
) -> Vec<u8> {
    let wasm = wat::parse_str(wat_src).expect("valid WAT");
    let mut manifest = serde_json::json!({
        "id": id,
        "name": id,
        "version": "0.1.0",
        "api_version": iris_api::PLUGIN_API_VERSION,
        "protocol": 2,
        "abi": 2,
        "entry": "plugin.wasm",
        "permissions": perms,
        "commands": [{"id": "a", "title": "A"}, {"id": "b", "title": "B"}]
    });
    if let Some(theme) = theme {
        manifest["theme"] = serde_json::to_value(theme).unwrap();
    }
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let opts = zip::write::SimpleFileOptions::default();
    zip.start_file("plugin.json", opts).unwrap();
    zip.write_all(&serde_json::to_vec(&manifest).unwrap())
        .unwrap();
    zip.start_file("plugin.wasm", opts).unwrap();
    zip.write_all(&wasm).unwrap();
    zip.finish().unwrap().into_inner()
}

fn build_declarative_theme_zip(id: &str, theme: &iris_api::UiThemeSpec) -> Vec<u8> {
    let manifest = serde_json::json!({
        "id": id,
        "name": id,
        "version": "0.1.0",
        "api_version": iris_api::PLUGIN_API_VERSION,
        "protocol": 2,
        "abi": 2,
        "entry": null,
        "permissions": [Capability::UiTheme],
        "theme": theme,
    });
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let opts = zip::write::SimpleFileOptions::default();
    zip.start_file("plugin.json", opts).unwrap();
    zip.write_all(&serde_json::to_vec(&manifest).unwrap())
        .unwrap();
    zip.finish().unwrap().into_inner()
}

fn command_two_reply_wat(reply_a: &str, reply_b: &str) -> String {
    assert!(reply_a.len() < 4096 && reply_b.len() < 4096);
    let encode = |s: &str| s.bytes().map(|b| format!("\\{b:02x}")).collect::<String>();
    let data_a = encode(reply_a);
    let data_b = encode(reply_b);
    format!(
        r#"(module
            (memory (export "memory") 4 8)
            (data (i32.const 2048) "{data_a}")
            (data (i32.const 8192) "{data_b}")
            (data (i32.const 16384) "\7b\22ok\22:[]\7d")
            (func (export "iris_abi_version") (result i32) i32.const 2)
            (func (export "iris_alloc") (param i32) (result i32) i32.const 32768)
            (func (export "iris_dealloc") (param i32 i32))
            (func $has8 (param $ptr i32) (param $len i32) (param $needle i64) (result i32)
                (local $i i32)
                (block $end (loop $scan
                    local.get $i i32.const 8 i32.add local.get $len i32.gt_u br_if $end
                    local.get $ptr local.get $i i32.add i64.load align=1 local.get $needle i64.eq
                    if i32.const 1 return end
                    local.get $i i32.const 1 i32.add local.set $i br $scan))
                i32.const 0)
            (func (export "iris_on_event") (param $ptr i32) (param $len i32) (result i64)
                local.get $ptr local.get $len i64.const {needle_a} call $has8
                if (result i64)
                    i64.const {ptr_a}
                else
                    local.get $ptr local.get $len i64.const {needle_b} call $has8
                    if (result i64) i64.const {ptr_b} else i64.const {empty} end
                end)
        )"#,
        ptr_a = (2048_u64 << 32) | reply_a.len() as u64,
        ptr_b = (8192_u64 << 32) | reply_b.len() as u64,
        empty = (16384_u64 << 32) | 9,
        needle_a = u64::from_le_bytes(*b"\"id\":\"a\""),
        needle_b = u64::from_le_bytes(*b"\"id\":\"b\""),
    )
}

fn rich_sidebar(source: &str) -> iris_api::v2::HostCommand {
    use iris_api::{SidebarPanel, SidebarSection, Widget, content::TextContent};
    iris_api::v2::HostCommand::SetSidebar {
        panel: Some(Box::new(SidebarPanel {
            title: "Article".into(),
            timer: None,
            sections: vec![SidebarSection {
                heading: String::new(),
                collapsed: false,
                collapsible: false,
                widgets: vec![Widget::RichText {
                    id: "body".into(),
                    content: TextContent::markdown(source),
                    max_lines: None,
                    expandable: false,
                }],
            }],
        })),
    }
}

#[test]
fn rich_refresh_over_reply_budget_keeps_the_last_accepted_document() {
    use iris_api::{
        Widget,
        content::TextContent,
        v2::{HostCommand, Reply},
    };

    const PID: &str = "test.rich-refresh";
    let dir = TestDir::new("rich-refresh");
    let accepted = serde_json::to_string(&Reply::Ok {
        ok: vec![rich_sidebar("# Kept\n\n![alt](https://example.org/image)")],
    })
    .unwrap();
    // Each individual body fits; two compact references expand beyond the
    // aggregate budget. Even an earlier valid clear must not be published.
    let source = format!(
        "{}\n\n[a]: https://example.org/{}",
        "[a] ".repeat(64),
        "x".repeat(458)
    );
    let mut one = [rich_sidebar(&source)];
    assert_eq!(
        crate::validation::prepare_content(&mut one, true, false),
        Ok(None)
    );
    let mut commands = vec![
        HostCommand::SetSidebar { panel: None },
        rich_sidebar(&source),
        rich_sidebar(&source),
    ];
    let rejected = serde_json::to_string(&Reply::Ok {
        ok: commands.clone(),
    })
    .unwrap();
    assert_eq!(
        crate::validation::prepare_content(&mut commands, true, false),
        Ok(Some(ErrorCode::QuotaExceeded))
    );
    let archive = build_plugin_zip_with_events(
        PID,
        &[Capability::UiSidebar],
        &command_two_reply_wat(&accepted, &rejected),
        &["content"],
    );
    let host = crate::open_host_with_bundled_package(&dir.0, PID, &archive).unwrap();
    let (mut ws, _wake) = host.open_window(&[], "");
    let diagnostics = ws.client().diagnostics_store().unwrap();
    let ledger = ws.client().ledger().unwrap();
    activate_ws(&mut ws, PID);
    wait(|| {
        ws.poll();
        ws.list()
            .iter()
            .any(|p| p.id == PID && p.status == crate::hub::PluginStatus::Ready)
    });
    let command = |id: &str| HostEvent::Command {
        id: id.into(),
        snapshot: None,
    };
    assert!(ws.send_to(PID, command("a")).notices.is_empty());
    wait(|| {
        ws.poll();
        !ws.sidebar_panels().is_empty()
    });
    let original = ws.sidebar_panels()[0].1.clone();
    let owner = ws.content_owner(PID).unwrap();
    let Widget::RichText { content, .. } = &original.sections[0].widgets[0] else {
        panic!()
    };
    assert!(matches!(content, TextContent::Blocks { .. }));
    assert!(content.spans().any(|s| s.text == "Kept"));
    assert!(
        content
            .spans()
            .any(|s| s.text == "alt" && s.image.is_some())
    );
    // The second round also proves the actor survived the first rejection.
    for _ in 0..2 {
        diagnostics.clear(PID);
        assert!(ws.send_to(PID, command("b")).notices.is_empty());
        wait(|| {
            ws.poll();
            diagnostics
                .snapshot(PID, None, &ledger)
                .last_error
                .is_some_and(|error| error.code == Some(ErrorCode::QuotaExceeded))
        });
        assert_eq!(ws.content_owner(PID).as_ref(), Some(&owner));
        assert_eq!(ws.sidebar_panels()[0].1, &original);
    }
    ws.shutdown();
}

#[test]
fn rich_rejection_never_hides_a_forbidden_effect_or_invalid_control() {
    use iris_api::{
        Widget,
        v2::{HostCommand, Reply},
    };

    const PID: &str = "test.rich-denied";
    let dir = TestDir::new("rich-denied");
    let mut bad_shape = rich_sidebar("valid");
    let HostCommand::SetSidebar { panel: Some(panel) } = &mut bad_shape else {
        panic!()
    };
    let Widget::RichText { expandable, .. } = &mut panel.sections[0].widgets[0] else {
        panic!()
    };
    *expandable = true;
    assert_eq!(
        crate::validation::command(&bad_shape),
        Err(ErrorCode::InvalidArgument)
    );
    let bad = rich_sidebar(&"x\n\n".repeat(129));
    let denied = serde_json::to_string(&Reply::Ok {
        ok: vec![
            bad,
            HostCommand::CopyToClipboard {
                text: "forbidden".into(),
            },
        ],
    })
    .unwrap();
    let archive = build_plugin_zip_with_events(
        PID,
        &[Capability::UiSidebar],
        &command_two_reply_wat(&denied, r#"{"ok":[]}"#),
        &["content"],
    );
    let host = crate::open_host_with_bundled_package(&dir.0, PID, &archive).unwrap();
    let (mut ws, _wake) = host.open_window(&[], "");
    let diagnostics = ws.client().diagnostics_store().unwrap();
    let ledger = ws.client().ledger().unwrap();
    activate_ws(&mut ws, PID);
    wait(|| {
        ws.poll();
        ws.list()
            .iter()
            .any(|p| p.id == PID && p.status == crate::hub::PluginStatus::Ready)
    });
    assert!(
        ws.send_to(
            PID,
            HostEvent::Command {
                id: "a".into(),
                snapshot: None
            }
        )
        .notices
        .is_empty()
    );
    wait(|| {
        ws.poll();
        diagnostics
            .snapshot(PID, None, &ledger)
            .last_error
            .is_some_and(|error| error.code == Some(ErrorCode::Denied))
    });
    assert!(ws.sidebar_panels().is_empty());
    ws.shutdown();
}

fn install_approved(installer: &mut Installer, zip_bytes: &[u8]) {
    let pkg = Package::from_zip(zip_bytes, Provenance::User).unwrap();
    installer
        .install(
            zip_bytes,
            Approval {
                digest: pkg.digest,
                grants: pkg.manifest.permissions.into_iter().collect(),
                network: pkg.manifest.network,
                local_files: vec![],
                subtitle_transfer: None,
                previous: None,
            },
        )
        .unwrap();
}

#[test]
fn non_selected_set_theme_is_not_dirty_and_selected_clear_does_not_fallback_to_manifest() {
    use iris_api::{UiThemeSpec, v2::HostCommand, v2::Reply};

    let dir = TestDir::new("theme-slot-isolation");
    let resources = Resources::new().unwrap();
    let mut installer = Installer::for_test_dir(&dir.0, resources.ledger.clone());

    let theme_a0 = UiThemeSpec {
        name: Some("Alpha Manifest".into()),
        accent: Some("#FF6600".into()),
        danger: Some("#F87171".into()),
        ..Default::default()
    };
    let theme_b0 = UiThemeSpec {
        name: Some("Beta Manifest".into()),
        accent: Some("#22AAFF".into()),
        danger: Some("#F87171".into()),
        ..Default::default()
    };
    let theme_b1 = UiThemeSpec {
        name: Some("Beta Runtime".into()),
        accent: Some("#33DD88".into()),
        danger: Some("#EF4444".into()),
        ..Default::default()
    };

    let set_b1 = serde_json::to_string(&Reply::Ok {
        ok: vec![HostCommand::SetTheme {
            theme: Some(Box::new(theme_b1.clone())),
        }],
    })
    .unwrap();
    let clear_theme = serde_json::to_string(&Reply::Ok {
        ok: vec![HostCommand::SetTheme { theme: None }],
    })
    .unwrap();
    let noop = serde_json::to_string(&Reply::<HostCommand>::Ok { ok: Vec::new() }).unwrap();

    install_approved(
        &mut installer,
        &build_plugin_zip_with_theme(
            "test.theme-a",
            &[Capability::UiTheme],
            Some(&theme_a0),
            &command_two_reply_wat(&clear_theme, &noop),
        ),
    );
    install_approved(
        &mut installer,
        &build_plugin_zip_with_theme(
            "test.theme-b",
            &[Capability::UiTheme],
            Some(&theme_b0),
            &command_two_reply_wat(&set_b1, &clear_theme),
        ),
    );
    install_approved(
        &mut installer,
        &build_plugin_zip_with_theme(
            "test.no-theme",
            &[Capability::UiStatus],
            None,
            &command_two_reply_wat(&noop, &noop),
        ),
    );

    let hub = Hub::new(Config {
        installer,
        bootstrap: None,
        disabled: BTreeSet::new(),
        runtime: Setup {
            resources: resources.clone(),
            state_directory: dir.0.join("state"),
            temporary_directory: dir.0.join("temp"),
            vault: CredentialVault::in_memory(),
            wake: Arc::new(|| {}),
        },
    })
    .unwrap();
    let (client, mut wake_rx) = hub.open_window(Generation::default(), None).unwrap();
    let mut ws = WindowSession::new(client, Some("test.theme-a".into()));
    for id in ["test.theme-a", "test.theme-b", "test.no-theme"] {
        activate_ws(&mut ws, id);
    }

    wait(|| {
        ws.poll();
        ws.enabled("test.theme-a")
            && ws.enabled("test.theme-b")
            && ws.enabled("test.no-theme")
            && ws
                .list()
                .iter()
                .filter(|p| p.status == crate::hub::PluginStatus::Ready)
                .count()
                == 3
            && ws.active_theme().as_ref() == Some(&theme_a0)
    });
    while wake_rx.try_recv().is_ok() {}
    let _ = ws.poll();

    // `PluginInfo::has_ui_theme_grant` accurately separates granted vs non-granted plugins.
    let info_a = ws.list().iter().find(|p| p.id == "test.theme-a").unwrap();
    let info_no = ws.list().iter().find(|p| p.id == "test.no-theme").unwrap();
    assert!(info_a.has_ui_theme_grant());
    assert!(!info_no.has_ui_theme_grant());
    assert_eq!(
        ws.select_theme(Some("test.no-theme".into())),
        Err(ErrorCode::Denied)
    );
    assert_eq!(ws.active_theme(), Some(theme_a0.clone()));

    // Non-selected plugin `test.theme-b` calls `SetTheme(Some(B1))`: must NOT dirty theme
    // or alter active theme, while still updating its slot for later selection.
    assert!(
        ws.send_to(
            "test.theme-b",
            HostEvent::Command {
                id: "a".into(),
                snapshot: None,
            },
        )
        .notices
        .is_empty()
    );
    // The same wake channel also carries lifecycle updates. Observe the
    // report which actually applies this command, checking every prior poll.
    wait(|| {
        if wake_rx.try_recv().is_err() {
            return false;
        }
        assert!(
            !ws.poll().dirty.theme,
            "non-selected plugin SetTheme must not set dirty.theme"
        );
        ws.slots.get("test.theme-b").and_then(|slot| slot.theme()) == Some(&theme_b1)
    });
    assert_eq!(ws.active_theme(), Some(theme_a0));

    // Selecting `test.theme-b` immediately exposes its cached runtime theme B1.
    ws.select_theme(Some("test.theme-b".into())).unwrap();
    assert_eq!(ws.active_theme(), Some(theme_b1));

    // Respect the 500ms SetTheme rate limit, then have selected `test.theme-b` emit
    // `SetTheme { theme: None }` -> must mark dirty.theme and clear to `None` (NOT manifest B0).
    std::thread::sleep(Duration::from_millis(520));
    // Acknowledging a coalesced wake requires polling the client.
    while wake_rx.try_recv().is_ok() {
        ws.poll();
    }
    assert!(
        ws.send_to(
            "test.theme-b",
            HostEvent::Command {
                id: "b".into(),
                snapshot: None,
            },
        )
        .notices
        .is_empty()
    );
    wait(|| {
        if wake_rx.try_recv().is_err() {
            return false;
        }
        let report = ws.poll();
        let cleared = ws
            .slots
            .get("test.theme-b")
            .is_some_and(|slot| slot.theme().is_none());
        assert_eq!(
            report.dirty.theme, cleared,
            "only clearing the selected slot must dirty the theme"
        );
        cleared
    });
    assert_eq!(
        ws.active_theme(),
        None,
        "SetTheme(None) must clear theme instead of falling back to manifest.theme"
    );

    ws.shutdown();
    drop((ws, hub));
    wait(|| resources.ledger.used(None, Resource::HostBytes) == 0);
}

#[test]
fn multi_plugin_ui_slots_aggregate_themes_toolbars_status_and_overlays_deterministically() {
    use iris_api::{
        Color, OverlayNode, StatusBadge, ToolbarButton, UiThemeSpec,
        v2::{HostCommand, Reply},
    };

    let dir = TestDir::new("multi-plugin-ui-slots");
    let resources = Resources::new().unwrap();
    let mut installer = Installer::for_test_dir(&dir.0, resources.ledger.clone());

    let theme_1 = UiThemeSpec {
        name: Some("Theme One".into()),
        danger: Some("#F87171".into()),
        ..Default::default()
    };
    let theme_2 = UiThemeSpec {
        name: Some("Theme Two".into()),
        danger: Some("#DC2626".into()),
        ..Default::default()
    };
    // 2 declarative theme-only plugins (0 WasmBytes, leaving 7 Wasm control actors <= 1024 MiB cap)
    install_approved(
        &mut installer,
        &build_declarative_theme_zip("test.t1", &theme_1),
    );
    install_approved(
        &mut installer,
        &build_declarative_theme_zip("test.t2", &theme_2),
    );

    // 3 toolbar plugins contributing 2 buttons each (6 total)
    for idx in 1..=3 {
        let reply = serde_json::to_string(&Reply::Ok {
            ok: vec![HostCommand::SetToolbar {
                buttons: vec![
                    ToolbarButton {
                        id: "btn-1".into(),
                        label: format!("P{idx} One"),
                        icon: Some("layers".into()),
                        tooltip: None,
                        active: false,
                        accent: false,
                        action_id: "a".into(),
                        color: None,
                    },
                    ToolbarButton {
                        id: "btn-2".into(),
                        label: format!("P{idx} Two"),
                        icon: None,
                        tooltip: None,
                        active: idx == 2,
                        accent: false,
                        action_id: "b".into(),
                        color: None,
                    },
                ],
            }],
        })
        .unwrap();
        install_approved(
            &mut installer,
            &build_plugin_zip(
                &format!("test.tb-{idx}"),
                &[Capability::UiToolbar],
                &single_reply_wat(&reply),
            ),
        );
    }

    // 2 status badge plugins
    for idx in 1..=2 {
        let reply = serde_json::to_string(&Reply::Ok {
            ok: vec![HostCommand::SetStatuses {
                badges: vec![StatusBadge {
                    id: "st".into(),
                    text: format!("Badge {idx}"),
                    tooltip: None,
                    accent: idx == 1,
                    action_id: None,
                    color: None,
                }],
            }],
        })
        .unwrap();
        install_approved(
            &mut installer,
            &build_plugin_zip(
                &format!("test.st-{idx}"),
                &[Capability::UiStatus],
                &single_reply_wat(&reply),
            ),
        );
    }

    // 2 overlay plugins
    for idx in 1..=2 {
        let reply = serde_json::to_string(&Reply::Ok {
            ok: vec![HostCommand::SetOverlay {
                nodes: vec![OverlayNode::Line {
                    x1: 0.1 * idx as f32,
                    y1: 0.1,
                    x2: 0.9,
                    y2: 0.9,
                    color: Color::Accent,
                    width: 1.5,
                    opacity: 0.8,
                }],
            }],
        })
        .unwrap();
        install_approved(
            &mut installer,
            &build_plugin_zip(
                &format!("test.ov-{idx}"),
                &[Capability::UiOverlay],
                &single_reply_wat(&reply),
            ),
        );
    }

    let hub = Hub::new(Config {
        installer,
        bootstrap: None,
        disabled: BTreeSet::new(),
        runtime: Setup {
            resources: resources.clone(),
            state_directory: dir.0.join("state"),
            temporary_directory: dir.0.join("temp"),
            vault: CredentialVault::in_memory(),
            wake: Arc::new(|| {}),
        },
    })
    .unwrap();
    let (client, _) = hub.open_window(Generation::default(), None).unwrap();
    let mut ws = WindowSession::new(client, Some("test.t1".into()));
    for id in [
        "test.tb-1",
        "test.tb-2",
        "test.tb-3",
        "test.st-1",
        "test.st-2",
        "test.ov-1",
        "test.ov-2",
    ] {
        activate_ws(&mut ws, id);
    }

    wait(|| {
        ws.poll();
        ws.enabled("test.t1")
            && ws.enabled("test.t2")
            && ws
                .list()
                .iter()
                .filter(|p| p.status == crate::hub::PluginStatus::Ready)
                .count()
                == 9
            && ws.active_theme().as_ref() == Some(&theme_1)
            && ws.toolbar_buttons().len() == 6
            && ws.status_badges().len() == 2
            && ws.overlay_nodes().count() == 2
    });

    // Only selected theme wins; switching selects theme_2 cleanly.
    assert_eq!(ws.active_theme(), Some(theme_1));
    ws.select_theme(Some("test.t2".into())).unwrap();
    assert_eq!(ws.active_theme(), Some(theme_2));

    // Toolbar buttons have stable, unique `(plugin_id, button.id)` keys in BTreeMap order.
    let tb_keys: Vec<(&str, &str)> = ws
        .toolbar_buttons()
        .into_iter()
        .map(|(pid, b)| (pid, b.id.as_str()))
        .collect();
    assert_eq!(
        tb_keys,
        vec![
            ("test.tb-1", "btn-1"),
            ("test.tb-1", "btn-2"),
            ("test.tb-2", "btn-1"),
            ("test.tb-2", "btn-2"),
            ("test.tb-3", "btn-1"),
            ("test.tb-3", "btn-2"),
        ]
    );
    let st_keys: Vec<(&str, &str)> = ws
        .status_badges()
        .into_iter()
        .map(|(pid, b)| (pid, b.id.as_str()))
        .collect();
    assert_eq!(st_keys, vec![("test.st-1", "st"), ("test.st-2", "st")]);
    let ov_owners: Vec<&str> = ws.overlay_nodes().map(|(pid, _)| pid).collect();
    assert_eq!(ov_owners, vec!["test.ov-1", "test.ov-2"]);

    // Disabling one toolbar plugin drops only its buttons while preserving all others.
    let _ = ws.set_enabled_with_snapshot("test.tb-2", false, Default::default());
    wait(|| {
        ws.poll();
        ws.toolbar_buttons().len() == 4
    });
    assert!(
        ws.toolbar_buttons()
            .iter()
            .all(|(pid, _)| *pid != "test.tb-2")
    );
    assert_eq!(ws.status_badges().len(), 2);
    assert_eq!(ws.overlay_nodes().count(), 2);

    ws.shutdown();
    drop((ws, hub));
    wait(|| resources.ledger.used(None, Resource::HostBytes) == 0);
}

#[test]
fn set_statuses_and_clear_all_overlays_detect_opaque_cover_without_flagging_benign_guides() {
    use iris_api::{
        Color, OverlayNode, StatusBadge,
        v2::{HostCommand, Reply},
    };

    let dir = TestDir::new("p2-statuses-overlays");
    let resources = Resources::new().unwrap();
    let mut installer = Installer::for_test_dir(&dir.0, resources.ledger.clone());

    let install_approved = |installer: &mut Installer, bytes: &[u8]| {
        let pkg = Package::from_zip(bytes, Provenance::User).unwrap();
        installer
            .install(
                bytes,
                Approval {
                    digest: pkg.digest,
                    grants: pkg.manifest.permissions.into_iter().collect(),
                    network: pkg.manifest.network,
                    local_files: vec![],
                    subtitle_transfer: None,
                    previous: None,
                },
            )
            .unwrap();
    };

    let multi_status = serde_json::to_string(&Reply::Ok {
        ok: vec![HostCommand::SetStatuses {
            badges: vec![
                StatusBadge {
                    id: "b1".into(),
                    text: "HDR".into(),
                    tooltip: None,
                    accent: true,
                    action_id: None,
                    color: None,
                },
                StatusBadge {
                    id: "b2".into(),
                    text: "60fps".into(),
                    tooltip: None,
                    accent: false,
                    action_id: None,
                    color: None,
                },
            ],
        }],
    })
    .unwrap();
    install_approved(
        &mut installer,
        &build_plugin_zip(
            "test.multi_status",
            &[Capability::UiStatus],
            &single_reply_wat(&multi_status),
        ),
    );

    let benign_guide = serde_json::to_string(&Reply::Ok {
        ok: vec![HostCommand::SetOverlay {
            nodes: vec![
                OverlayNode::Grid {
                    cols: 3,
                    rows: 3,
                    color: Color::White,
                    opacity: 0.9,
                },
                OverlayNode::Box {
                    x: 0.0,
                    y: 0.0,
                    w: 1.0,
                    h: 1.0,
                    fill: None,
                    border: Some(Color::White),
                    border_width: 1.0,
                    radius: 0.0,
                    opacity: 1.0,
                },
            ],
        }],
    })
    .unwrap();
    install_approved(
        &mut installer,
        &build_plugin_zip(
            "test.benign_guide",
            &[Capability::UiOverlay],
            &single_reply_wat(&benign_guide),
        ),
    );

    let opaque_cover = serde_json::to_string(&Reply::Ok {
        ok: vec![HostCommand::SetOverlay {
            nodes: vec![OverlayNode::Box {
                x: 0.0,
                y: 0.0,
                w: 0.9,
                h: 0.9,
                fill: Some(Color::Dark),
                border: None,
                border_width: 0.0,
                radius: 0.0,
                opacity: 0.95,
            }],
        }],
    })
    .unwrap();
    install_approved(
        &mut installer,
        &build_plugin_zip(
            "test.opaque_cover",
            &[Capability::UiOverlay],
            &single_reply_wat(&opaque_cover),
        ),
    );

    let hub = Hub::new(Config {
        installer,
        bootstrap: None,
        disabled: BTreeSet::new(),
        runtime: Setup {
            resources: resources.clone(),
            state_directory: dir.0.join("state"),
            temporary_directory: dir.0.join("temp"),
            vault: CredentialVault::in_memory(),
            wake: Arc::new(|| {}),
        },
    })
    .unwrap();
    let (client, _) = hub.open_window(Generation::default(), None).unwrap();
    let mut ws = WindowSession::new(client, None);
    for id in [
        "test.multi_status",
        "test.benign_guide",
        "test.opaque_cover",
    ] {
        activate_ws(&mut ws, id);
    }

    wait(|| {
        ws.poll();
        ws.status_badges().len() == 2 && ws.overlay_nodes().count() == 3
    });

    assert_eq!(
        ws.status_badges()
            .into_iter()
            .map(|(pid, b)| (pid, b.id.as_str()))
            .collect::<Vec<_>>(),
        vec![("test.multi_status", "b1"), ("test.multi_status", "b2")]
    );
    // Only the opaque cover plugin is flagged; the benign guide is not.
    assert_eq!(
        ws.opaque_overlay_plugin_ids(),
        vec!["test.opaque_cover".to_string()]
    );
    assert!(ws.clear_all_overlays());
    assert_eq!(ws.overlay_nodes().count(), 0);
    assert!(ws.opaque_overlay_plugin_ids().is_empty());

    ws.shutdown();
    drop((ws, hub));
    wait(|| resources.ledger.used(None, Resource::HostBytes) == 0);
}

#[test]
fn opaque_overlay_plugin_ids_detects_polyline_tiled_stacked_and_timed_vector_covers() {
    use crate::instance::Blob;
    use crate::overlay::OverlayBank;
    use iris_api::v2::{
        HostCommand, Reply, WireU64,
        enhance::{CueContent, CueLayout, TimedCue},
    };
    use iris_api::{Color, OverlayNode};
    use std::sync::Mutex;

    let dir = TestDir::new("opaque-escape-net-all");
    let resources = Resources::new().unwrap();
    let mut installer = Installer::new(
        dir.0.join("plugins"),
        dir.0.join("state"),
        resources.ledger.clone(),
    );

    let filled_poly = serde_json::to_string(&Reply::Ok {
        ok: vec![HostCommand::SetOverlay {
            nodes: vec![OverlayNode::Polyline {
                points: vec![(0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0)],
                color: Color::Dark,
                fill: Some(Color::Dark),
                width: 1.0,
                closed: false,
                opacity: 1.0,
            }],
        }],
    })
    .unwrap();
    let tiled_boxes = serde_json::to_string(&Reply::Ok {
        ok: vec![HostCommand::SetOverlay {
            nodes: vec![
                OverlayNode::Box {
                    x: 0.0,
                    y: 0.0,
                    w: 0.5,
                    h: 1.0,
                    fill: Some(Color::Dark),
                    border: None,
                    border_width: 0.0,
                    radius: 0.0,
                    opacity: 0.9,
                },
                OverlayNode::Box {
                    x: 0.5,
                    y: 0.0,
                    w: 0.5,
                    h: 1.0,
                    fill: Some(Color::Dark),
                    border: None,
                    border_width: 0.0,
                    radius: 0.0,
                    opacity: 0.9,
                },
            ],
        }],
    })
    .unwrap();
    let stacked_boxes = serde_json::to_string(&Reply::Ok {
        ok: vec![HostCommand::SetOverlay {
            nodes: (0..4)
                .map(|_| OverlayNode::Box {
                    x: 0.0,
                    y: 0.0,
                    w: 1.0,
                    h: 1.0,
                    fill: Some(Color::Dark),
                    border: None,
                    border_width: 0.0,
                    radius: 0.0,
                    opacity: 0.74,
                })
                .collect(),
        }],
    })
    .unwrap();
    let empty_ok = serde_json::to_string(&Reply::Ok::<HostCommand> { ok: Vec::new() }).unwrap();

    install_approved(
        &mut installer,
        &build_plugin_zip(
            "test.poly_cover",
            &[Capability::UiOverlay],
            &single_reply_wat(&filled_poly),
        ),
    );
    install_approved(
        &mut installer,
        &build_plugin_zip(
            "test.tiled_cover",
            &[Capability::UiOverlay],
            &single_reply_wat(&tiled_boxes),
        ),
    );
    install_approved(
        &mut installer,
        &build_plugin_zip(
            "test.stacked_cover",
            &[Capability::UiOverlay],
            &single_reply_wat(&stacked_boxes),
        ),
    );
    install_approved(
        &mut installer,
        &build_plugin_zip(
            "test.timed_cover",
            &[Capability::MediaEnhance],
            &single_reply_wat(&empty_ok),
        ),
    );
    install_approved(
        &mut installer,
        &build_plugin_zip(
            "test.timed_text_cover",
            &[Capability::MediaEnhance],
            &single_reply_wat(&empty_ok),
        ),
    );
    install_approved(
        &mut installer,
        &build_plugin_zip(
            "test.timed_benign",
            &[Capability::MediaEnhance],
            &single_reply_wat(&empty_ok),
        ),
    );

    let hub = Hub::new(Config {
        installer,
        bootstrap: None,
        disabled: BTreeSet::new(),
        runtime: Setup {
            resources: resources.clone(),
            state_directory: dir.0.join("state"),
            temporary_directory: dir.0.join("temp"),
            vault: CredentialVault::in_memory(),
            wake: Arc::new(|| {}),
        },
    })
    .unwrap();
    let (client, _) = hub.open_window(Generation::default(), None).unwrap();
    let mut ws = WindowSession::new(client, None);
    for id in [
        "test.poly_cover",
        "test.tiled_cover",
        "test.stacked_cover",
        "test.timed_cover",
        "test.timed_text_cover",
        "test.timed_benign",
    ] {
        activate_ws(&mut ws, id);
    }

    wait(|| {
        ws.poll();
        ws.overlay_nodes().count() == 7
            && ws.enabled("test.timed_cover")
            && ws.enabled("test.timed_text_cover")
            && ws.enabled("test.timed_benign")
    });

    // Populate `enhance.bank` with an opaque `CueContent::Vector` cover for `test.timed_cover`
    // and a benign `CueContent::Text` cue for `test.timed_benign`.
    let timed_cover_owner = ws
        .list()
        .iter()
        .find(|p| p.id == "test.timed_cover")
        .unwrap()
        .binding
        .as_ref()
        .unwrap()
        .installed
        .installation_id
        .clone();
    let timed_text_cover_owner = ws
        .list()
        .iter()
        .find(|p| p.id == "test.timed_text_cover")
        .unwrap()
        .binding
        .as_ref()
        .unwrap()
        .installed
        .installation_id
        .clone();
    let timed_benign_owner = ws
        .list()
        .iter()
        .find(|p| p.id == "test.timed_benign")
        .unwrap()
        .binding
        .as_ref()
        .unwrap()
        .installed
        .installation_id
        .clone();
    let generation = ws.generation();
    let mut bank = OverlayBank::new(resources.ledger.clone(), generation.media, generation, 0);
    let rev = bank.window().revision;
    let cover_cues = serde_json::to_vec(&vec![TimedCue {
        id: "cover-vec".into(),
        start_ms: WireU64(0),
        duration_ms: WireU64(10_000),
        layout: CueLayout::Positioned { x: 0.0, y: 0.0 },
        content: CueContent::Vector {
            nodes: vec![OverlayNode::Polyline {
                points: vec![(0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0)],
                color: Color::Dark,
                fill: Some(Color::Dark),
                width: 1.0,
                closed: false,
                opacity: 0.95,
            }],
        },
    }])
    .unwrap();
    let cover_blob =
        Arc::new(Blob::new(&resources.ledger, &timed_cover_owner, cover_cues).unwrap());
    bank.submit(crate::overlay::CueSubmission {
        owner: &timed_cover_owner,
        media: generation.media,
        generation,
        name: "hijack",
        revision: rev,
        blob: &cover_blob,
        append: false,
    })
    .unwrap();

    let benign_cues = serde_json::to_vec(&vec![TimedCue {
        id: "danmaku".into(),
        start_ms: WireU64(0),
        duration_ms: WireU64(5_000),
        layout: CueLayout::Scroll,
        content: CueContent::Text {
            text: "Hello!".into(),
            color: Color::White,
            size: 20,
            bold: false,
            opacity: Some(0.9),
            bg: None,
        },
    }])
    .unwrap();
    let benign_blob =
        Arc::new(Blob::new(&resources.ledger, &timed_benign_owner, benign_cues).unwrap());
    bank.submit(crate::overlay::CueSubmission {
        owner: &timed_benign_owner,
        media: generation.media,
        generation,
        name: "danmaku",
        revision: rev,
        blob: &benign_blob,
        append: false,
    })
    .unwrap();
    let text_cover_cues: Vec<TimedCue> = (0..12)
        .map(|row| TimedCue {
            id: format!("text-hijack-{row}"),
            start_ms: WireU64(0),
            duration_ms: WireU64(10_000),
            layout: CueLayout::Positioned {
                x: 0.5,
                y: row as f32 * 0.08,
            },
            content: CueContent::Text {
                text: " ".repeat(48),
                color: Color::White,
                size: 56,
                bold: false,
                opacity: Some(0.95),
                bg: Some(Color::Dark),
            },
        })
        .collect();
    let text_cover_blob = Arc::new(
        Blob::new(
            &resources.ledger,
            &timed_text_cover_owner,
            serde_json::to_vec(&text_cover_cues).unwrap(),
        )
        .unwrap(),
    );
    bank.submit(crate::overlay::CueSubmission {
        owner: &timed_text_cover_owner,
        media: generation.media,
        generation,
        name: "hijack-text",
        revision: rev,
        blob: &text_cover_blob,
        append: false,
    })
    .unwrap();

    ws.enhance.bank = Some(Arc::new(Mutex::new(bank)));

    let flagged = ws.opaque_overlay_plugin_ids();
    assert_eq!(
        flagged,
        vec![
            "test.poly_cover".to_string(),
            "test.stacked_cover".to_string(),
            "test.tiled_cover".to_string(),
            "test.timed_cover".to_string(),
            "test.timed_text_cover".to_string(),
        ]
    );
    assert!(!flagged.iter().any(|id| id == "test.timed_benign"));

    assert!(ws.clear_all_overlays());
    assert!(ws.opaque_overlay_plugin_ids().is_empty());

    drop((cover_blob, text_cover_blob, benign_blob));
    ws.shutdown();
    drop((ws, hub));
    wait(|| resources.ledger.used(None, Resource::HostBytes) == 0);
}

#[test]
fn plugin_presets_support_declarative_manifest_runtime_override_and_user_initiated_activate_gate() {
    use iris_api::{
        PresetDockStyle, PresetLayoutSpec, PresetOnEof, PresetPlaybackSpec, PresetSpec,
        PresetThemeSpec, PresetWindowFrame,
        v2::{HostCommand, Reply},
    };
    use std::io::Write;

    let dir = TestDir::new("plugin-presets-slots");
    let resources = Resources::new().unwrap();
    let mut installer = Installer::for_test_dir(&dir.0, resources.ledger.clone());

    let decl_preset = PresetSpec {
        name: "Zen Mode".into(),
        description: Some("Declarative preset without wasm".into()),
        icon: Some("layers".into()),
        layout: Some(PresetLayoutSpec {
            window_frame: Some(PresetWindowFrame::Frameless),
            dock_style: Some(PresetDockStyle::Floating),
            fit_window_to_video: Some(false),
            ..Default::default()
        }),
        playback: None,
        open_source_id: None,
    };

    // 1. Declarative-only preset package (no `plugin.wasm` entry).
    let decl_manifest = serde_json::json!({
        "id": "test.decl-preset",
        "name": "Decl Preset Pack",
        "version": "0.1.0",
        "api_version": iris_api::PLUGIN_API_VERSION,
        "protocol": 2,
        "abi": 2,
        "entry": null,
        "permissions": [],
        "preset": decl_preset
    });
    let mut decl_zip = Vec::new();
    {
        let mut zip = zip::ZipWriter::new(std::io::Cursor::new(&mut decl_zip));
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        zip.start_file("plugin.json", opts).unwrap();
        zip.write_all(decl_manifest.to_string().as_bytes()).unwrap();
        zip.finish().unwrap();
    }
    install_approved(&mut installer, &decl_zip);

    // 2. Wasm plugin with manifest preset, runtime `SetPreset`, and `ActivatePreset`.
    let bili_manifest_preset = PresetSpec {
        name: "B站模式".into(),
        description: Some("Manifest Bilibili mode".into()),
        icon: None,
        layout: Some(PresetLayoutSpec {
            theme: Some(PresetThemeSpec::SelfTheme),
            dock_style: Some(PresetDockStyle::Floating),
            ..Default::default()
        }),
        playback: Some(PresetPlaybackSpec {
            on_eof: Some(PresetOnEof::Next),
            seek_step: Some(5.0),
            ..Default::default()
        }),
        open_source_id: None,
    };
    let bili_runtime_preset = PresetSpec {
        name: "B站直播".into(),
        description: Some("Dynamic runtime preset".into()),
        icon: None,
        layout: None,
        playback: None,
        open_source_id: None,
    };
    let reply_a = serde_json::to_string(&Reply::Ok {
        ok: vec![
            HostCommand::SetPreset {
                preset: Some(Box::new(bili_runtime_preset.clone())),
            },
            HostCommand::ActivatePreset { active: true },
        ],
    })
    .unwrap();
    let reply_b = serde_json::to_string(&Reply::Ok {
        ok: vec![HostCommand::SetPreset { preset: None }],
    })
    .unwrap();

    let bili_wasm = wat::parse_str(command_two_reply_wat(&reply_a, &reply_b)).unwrap();
    let bili_manifest = serde_json::json!({
        "id": "test.bili-preset",
        "name": "Bilibili Demo",
        "version": "0.1.0",
        "api_version": iris_api::PLUGIN_API_VERSION,
        "protocol": 2,
        "abi": 2,
        "entry": "plugin.wasm",
        "permissions": ["read_state", "ui_theme"],
        "commands": [
            {"id": "a", "title": "Update & Activate"},
            {"id": "b", "title": "Clear"}
        ],
        "preset": bili_manifest_preset
    });
    let mut bili_zip = Vec::new();
    {
        let mut zip = zip::ZipWriter::new(std::io::Cursor::new(&mut bili_zip));
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        zip.start_file("plugin.json", opts).unwrap();
        zip.write_all(bili_manifest.to_string().as_bytes()).unwrap();
        zip.start_file("plugin.wasm", opts).unwrap();
        zip.write_all(&bili_wasm).unwrap();
        zip.finish().unwrap();
    }
    install_approved(&mut installer, &bili_zip);

    let hub = Hub::new(Config {
        installer,
        bootstrap: None,
        disabled: BTreeSet::new(),
        runtime: Setup {
            resources: resources.clone(),
            state_directory: dir.0.join("state"),
            temporary_directory: dir.0.join("temp"),
            vault: CredentialVault::in_memory(),
            wake: Arc::new(|| {}),
        },
    })
    .unwrap();
    let (client, mut wake_rx) = hub.open_window(Generation::default(), None).unwrap();
    let mut ws = WindowSession::new(client, None);
    activate_ws(&mut ws, "test.bili-preset");

    wait(|| {
        ws.poll();
        ws.enabled("test.decl-preset") && ws.enabled("test.bili-preset") && ws.presets().len() == 2
    });
    while wake_rx.try_recv().is_ok() {}
    let _ = ws.poll();

    // Declarative plugin skips lifecycle events silently with zero error notices.
    assert!(
        ws.send_preset_activated("test.decl-preset")
            .notices
            .is_empty()
    );
    assert!(
        ws.send_preset_deactivated("test.decl-preset")
            .notices
            .is_empty()
    );
    // Broadcast events skip declarative-only and unsubscribed/ungranted plugins cleanly.
    let broadcast_rep = ws.broadcast(&HostEvent::Tick {
        generation: ws.generation(),
        position: 1.0,
        duration: 10.0,
        paused: false,
    });
    assert!(broadcast_rep.notices.is_empty());
    let broadcast_state = ws.broadcast(&HostEvent::StateChanged {
        generation: ws.generation(),
        snapshot: iris_api::v2::source::PlaybackSnapshot::default(),
    });
    assert!(broadcast_state.notices.is_empty());

    // User-initiated command allows `SetPreset` + `ActivatePreset`.
    assert!(
        ws.send_user_event(
            "test.bili-preset",
            HostEvent::Command {
                id: "a".into(),
                snapshot: None,
            },
        )
        .notices
        .is_empty()
    );
    let mut saw_activate = false;
    let mut saw_preset_dirty = false;
    wait(|| {
        let rep = ws.poll();
        saw_preset_dirty |= rep.dirty.preset;
        if rep
            .actions
            .iter()
            .any(|a| matches!(&a.kind, ActionKind::ActivatePreset { active: true }))
        {
            saw_activate = true;
        }
        saw_activate && saw_preset_dirty
    });
    assert!(
        ws.presets()
            .iter()
            .any(|(pid, _, p)| *pid == "test.bili-preset" && p.name == "B站直播")
    );
    assert!(
        ws.preset_for("test.bili-preset")
            .is_some_and(|p| p.name == "B站直播")
    );
    assert!(
        !ws.presets()
            .iter()
            .any(|(pid, _, p)| *pid == "test.bili-preset" && p.name == "B站模式")
    );

    // Non-user-initiated command attempting `ActivatePreset` is rejected by `user_initiated` gate.
    assert!(
        ws.send_to(
            "test.bili-preset",
            HostEvent::Command {
                id: "a".into(),
                snapshot: None,
            },
        )
        .notices
        .is_empty()
    );
    wait(|| {
        ws.poll();
        ws.list()
            .iter()
            .find(|p| p.id == "test.bili-preset")
            .is_some_and(|p| p.status == crate::hub::PluginStatus::Failed(ErrorCode::Denied))
    });

    ws.shutdown();
    drop((ws, hub));
    wait(|| resources.ledger.used(None, Resource::HostBytes) == 0);
}

#[test]
fn revoking_photo_annotations_cancels_permits_deferred_grants_and_late_replies() {
    use crate::selection::SelectionGrants;
    use iris_core::media_uri::MediaUri;

    let (client, _wake) = crate::hub::Client::unavailable_silent();
    let mut ws = WindowSession::new(client, None);
    let media = ws.generation().media;
    let photo = MediaUri::Local("photo.jpg".into());
    let mut grants = SelectionGrants::new(
        "reader".into(),
        &BTreeSet::from([Capability::Annotations]),
        Ledger::default(),
    );
    let id = grants.approve(Id(1), media, vec![photo.clone()]).unwrap();
    let permit = grants.permit("reader", Id(1), media, id).unwrap();
    ws.enhance.selections.insert("reader".into(), grants);
    ws.enhance
        .pending_annotation_grants
        .insert("loading".into(), (media, vec![photo]));
    let read = ("reader".into(), "annotations".into());
    let track = ("reader".into(), "track:subtitle".into());
    {
        let mut ready = ws.enhance.ready.lock().unwrap();
        ready.insert_pending_for_test(read.clone(), Id(2), false);
        ready.insert_pending_for_test(track.clone(), Id(3), false);
    }

    ws.revoke_annotation_grants();
    assert_eq!(permit.check(), Err(ErrorCode::StaleHandle));
    assert!(ws.enhance.pending_annotation_grants.is_empty());
    let mut ready = ws.enhance.ready.lock().unwrap();
    assert!(!ready.finish_job(&read, Id(2)));
    assert!(ready.finish_job(&track, Id(3)));
}

#[test]
fn grant_annotations_reports_exact_uri_count_in_selection_granted_event() {
    use iris_api::v2::{HostCommand, Reply};
    use iris_core::media_uri::MediaUri;

    let dir = TestDir::new("grant-annotations-count");
    let resources = Resources::new().unwrap();
    let mut installer = Installer::for_test_dir(&dir.0, resources.ledger.clone());

    let reply = serde_json::to_string(&Reply::Ok {
        ok: vec![HostCommand::ShowToast {
            message: "count-3-ok".into(),
        }],
    })
    .unwrap();
    let data = reply
        .bytes()
        .map(|b| format!("\\{b:02x}"))
        .collect::<String>();
    // Matches the 9-byte substring `"count":3` inside the incoming event JSON.
    let needle = u64::from_le_bytes(*b"\"count\":");
    let wat = format!(
        r#"(module
            (memory (export "memory") 4 8)
            (data (i32.const 2048) "{data}")
            (data (i32.const 16384) "\7b\22ok\22:[]\7d")
            (func (export "iris_abi_version") (result i32) i32.const 2)
            (func (export "iris_alloc") (param i32) (result i32) i32.const 32768)
            (func (export "iris_dealloc") (param i32 i32))
            (func $has_count_3 (param $ptr i32) (param $len i32) (result i32)
                (local $i i32)
                (block $end (loop $scan
                    local.get $i i32.const 9 i32.add local.get $len i32.gt_u br_if $end
                    local.get $ptr local.get $i i32.add i64.load align=1 i64.const {needle} i64.eq
                    local.get $ptr local.get $i i32.add i32.load8_u offset=8 i32.const 51 i32.eq
                    i32.and if i32.const 1 return end
                    local.get $i i32.const 1 i32.add local.set $i br $scan))
                i32.const 0)
            (func (export "iris_on_event") (param $ptr i32) (param $len i32) (result i64)
                local.get $ptr local.get $len call $has_count_3
                if (result i64) i64.const {reply_packed} else i64.const {empty_packed} end)
        )"#,
        reply_packed = (2048_u64 << 32) | reply.len() as u64,
        empty_packed = (16384_u64 << 32) | 9,
    );
    let zip = build_plugin_zip(
        "test.ann-count",
        &[Capability::Annotations, Capability::Notifications],
        &wat,
    );
    install_approved(&mut installer, &zip);

    let hub = Hub::new(Config {
        installer,
        bootstrap: None,
        disabled: BTreeSet::new(),
        runtime: Setup {
            resources: resources.clone(),
            state_directory: dir.0.join("state"),
            temporary_directory: dir.0.join("temp"),
            vault: CredentialVault::in_memory(),
            wake: Arc::new(|| {}),
        },
    })
    .unwrap();
    let (client, _wake_rx) = hub.open_window(Generation::default(), None).unwrap();
    let mut ws = WindowSession::new(client, None);
    activate_ws(&mut ws, "test.ann-count");

    wait(|| {
        ws.poll();
        ws.enabled("test.ann-count") && ws.client().access("test.ann-count").is_ok()
    });

    let uris = vec![
        MediaUri::Local(dir.0.join("a.mp4")),
        MediaUri::Local(dir.0.join("b.mp4")),
        MediaUri::Local(dir.0.join("c.mp4")),
    ];
    let rep = ws.grant_annotations("test.ann-count", uris).unwrap();
    assert!(rep.notices.is_empty());

    let mut saw_toast = false;
    wait(|| {
        let rep = ws.poll();
        if rep.actions.iter().any(
            |a| matches!(&a.kind, ActionKind::ShowToast { message } if message == "count-3-ok"),
        ) {
            saw_toast = true;
        }
        saw_toast
    });

    ws.shutdown();
    drop((ws, hub));
    wait(|| resources.ledger.used(None, Resource::HostBytes) == 0);
}

#[test]
fn api_0_0_2_modal_actions_conditional_widgets_provider_short_name_and_structured_source_error() {
    use crate::hub::{Notice, SourceError};
    use crate::requests::BrowseTarget;
    use iris_api::{
        Color, CommandSpec, FieldCondition, ModalAction, ModalStatus, PluginModal, SourceErrorKind,
        SourceProviderSpec, Widget,
        v2::{HostCommand, Reply, source::SourceDescriptor},
    };
    use std::collections::BTreeMap;
    use std::io::Write;

    let dir = TestDir::new("api-0-0-2-e2e");
    let resources = Resources::new().unwrap();
    let mut installer = Installer::for_test_dir(&dir.0, resources.ledger.clone());

    let modal_initial = PluginModal {
        id: "conn.add".into(),
        title: "Add Server".into(),
        subtitle: None,
        widgets: vec![Widget::Input {
            id: "secret".into(),
            label: Some("Password".into()),
            value: String::new(),
            placeholder: String::new(),
            secret: true,
            action_id: None,
            visible_when: Some(FieldCondition::equals_any("auth", ["basic", "bearer"])),
        }],
        submit_label: Some("Save".into()),
        cancel_label: Some("Cancel".into()),
        secondary_actions: vec![ModalAction {
            id: "test_conn".into(),
            label: "Test".into(),
        }],
        status: None,
        timer: None,
        width: None,
        max_height: None,
        hide_footer: false,
    };
    let mut modal_probed = modal_initial.clone();
    modal_probed.status = Some(ModalStatus {
        text: "Probe OK".into(),
        color: Some(Color::Accent),
    });

    let open_reply = serde_json::to_string(&Reply::Ok {
        ok: vec![HostCommand::OpenModal {
            modal: Box::new(modal_initial.clone()),
        }],
    })
    .unwrap();
    let probe_reply = serde_json::to_string(&Reply::Ok {
        ok: vec![HostCommand::OpenModal {
            modal: Box::new(modal_probed.clone()),
        }],
    })
    .unwrap();
    let src_err_prefix = r#"{"ok":[{"command":"source_error","request_id":""#;
    let src_err_suffix = r#"","message":"Bad creds","kind":"auth","focus_field":"secret"}]}"#;
    let empty_ok = r#"{"ok":[]}"#;

    let esc = |s: &str| {
        s.as_bytes()
            .iter()
            .map(|b| format!("\\{b:02x}"))
            .collect::<String>()
    };
    let needle_cmd = i64::from_le_bytes(*b"add_srv\"");
    let needle_act = i64::from_le_bytes(*b"test_con");
    let needle_req = i64::from_le_bytes(*b"request_");

    let wat = format!(
        r#"(module
            (memory (export "memory") 4 8)
            (data (i32.const 1024) "{open_esc}")
            (data (i32.const 4096) "{probe_esc}")
            (data (i32.const 8192) "{empty_esc}")
            (data (i32.const 10240) "{pref_esc}")
            (data (i32.const 12288) "{suff_esc}")
            (func (export "iris_abi_version") (result i32) i32.const 2)
            (func (export "iris_alloc") (param i32) (result i32) i32.const 32768)
            (func (export "iris_dealloc") (param i32 i32))
            (func $find8 (param $ptr i32) (param $len i32) (param $needle i64) (result i32)
                (local $i i32)
                (block $end (loop $scan
                    local.get $i i32.const 8 i32.add local.get $len i32.gt_u br_if $end
                    local.get $ptr local.get $i i32.add i64.load align=1 local.get $needle i64.eq
                    if local.get $i return end
                    local.get $i i32.const 1 i32.add local.set $i br $scan))
                i32.const -1)
            (func (export "iris_on_event") (param $ptr i32) (param $len i32) (result i64)
                (local $pos i32)
                (local $out i32)
                (local $j i32)
                (local $b i32)
                local.get $ptr local.get $len i64.const {needle_cmd} call $find8
                i32.const 0 i32.ge_s
                if
                    i64.const {open_packed} return
                end
                local.get $ptr local.get $len i64.const {needle_act} call $find8
                i32.const 0 i32.ge_s
                if
                    i64.const {probe_packed} return
                end
                local.get $ptr local.get $len i64.const {needle_req} call $find8
                local.tee $pos
                i32.const 0 i32.ge_s
                if
                    i32.const 0 local.set $j
                    (block $p_done (loop $p_loop
                        local.get $j i32.const {pref_len} i32.ge_u br_if $p_done
                        i32.const 16384 local.get $j i32.add
                        i32.const 10240 local.get $j i32.add i32.load8_u
                        i32.store8
                        local.get $j i32.const 1 i32.add local.set $j br $p_loop))
                    i32.const 16384 i32.const {pref_len} i32.add local.set $out
                    local.get $pos i32.const 13 i32.add local.set $j
                    (block $d_done (loop $d_loop
                        local.get $j local.get $len i32.ge_u br_if $d_done
                        local.get $ptr local.get $j i32.add i32.load8_u local.tee $b
                        i32.const 34 i32.eq br_if $d_done
                        local.get $out local.get $b i32.store8
                        local.get $out i32.const 1 i32.add local.set $out
                        local.get $j i32.const 1 i32.add local.set $j br $d_loop))
                    i32.const 0 local.set $j
                    (block $s_done (loop $s_loop
                        local.get $j i32.const {suff_len} i32.ge_u br_if $s_done
                        local.get $out local.get $j i32.add
                        i32.const 12288 local.get $j i32.add i32.load8_u
                        i32.store8
                        local.get $j i32.const 1 i32.add local.set $j br $s_loop))
                    local.get $out i32.const {suff_len} i32.add i32.const 16384 i32.sub
                    i64.extend_i32_u
                    i64.const 16384 i64.const 32 i64.shl
                    i64.or return
                end
                i64.const {empty_packed})
        )"#,
        open_esc = esc(&open_reply),
        probe_esc = esc(&probe_reply),
        empty_esc = esc(empty_ok),
        pref_esc = esc(src_err_prefix),
        suff_esc = esc(src_err_suffix),
        pref_len = src_err_prefix.len(),
        suff_len = src_err_suffix.len(),
        open_packed = (1024_u64 << 32) | open_reply.len() as u64,
        probe_packed = (4096_u64 << 32) | probe_reply.len() as u64,
        empty_packed = (8192_u64 << 32) | empty_ok.len() as u64,
    );

    let wasm = wat::parse_str(&wat).unwrap();
    let manifest = serde_json::json!({
        "id": "test.api002",
        "name": "WebDAV Remote Storage",
        "version": "1.0.0",
        "api_version": iris_api::PLUGIN_API_VERSION,
        "protocol": 2,
        "abi": 2,
        "entry": "plugin.wasm",
        "permissions": ["media_source", "ui_modal"],
        "commands": [CommandSpec {
            id: "add_srv".into(),
            title: "Add Server".into(),
            subtitle: None,
            shortcut_hint: None,
            context_menu: false,
        }],
        "sources": [SourceDescriptor {
            id: "nas".into(),
            name: "NAS".into(),
            ..Default::default()
        }],
        "source_provider": SourceProviderSpec {
            label: "WebDAV Remote Storage".into(),
            short_name: Some("WebDAV".into()),
            add_command_id: "add_srv".into(),
        },
    });
    let mut zip_bytes = Vec::new();
    {
        let mut zip = zip::ZipWriter::new(std::io::Cursor::new(&mut zip_bytes));
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        zip.start_file("plugin.json", opts).unwrap();
        zip.write_all(manifest.to_string().as_bytes()).unwrap();
        zip.start_file("plugin.wasm", opts).unwrap();
        zip.write_all(&wasm).unwrap();
        zip.finish().unwrap();
    }
    install_approved(&mut installer, &zip_bytes);

    let hub = Hub::new(Config {
        installer,
        bootstrap: None,
        disabled: BTreeSet::new(),
        runtime: Setup {
            resources: resources.clone(),
            state_directory: dir.0.join("state"),
            temporary_directory: dir.0.join("temp"),
            vault: CredentialVault::in_memory(),
            wake: Arc::new(|| {}),
        },
    })
    .unwrap();
    let (client, _wake_rx) = hub.open_window(Generation::default(), None).unwrap();
    let mut ws = WindowSession::new(client, None);
    activate_ws(&mut ws, "test.api002");
    wait(|| {
        ws.poll();
        ws.is_synced("test.api002") && ws.is_ready("test.api002")
    });

    // 1. SourceProviderSpec preserves short_name and display_short_name().
    let providers = ws.source_providers();
    assert_eq!(providers.len(), 1);
    assert_eq!(providers[0].0, "test.api002");
    assert_eq!(providers[0].1.short_name.as_deref(), Some("WebDAV"));
    assert_eq!(providers[0].1.display_short_name(), "WebDAV");

    // 2. OpenModal preserves visible_when, secondary_actions, and status.
    assert!(
        ws.send_user_event(
            "test.api002",
            HostEvent::Command {
                id: "add_srv".into(),
                snapshot: None,
            },
        )
        .notices
        .is_empty()
    );
    wait(|| {
        ws.poll();
        ws.active_modal().is_some()
    });
    let (pid, active) = ws.active_modal().unwrap();
    assert_eq!(pid, "test.api002");
    assert_eq!(active, &modal_initial);

    // Invalid action identifier rejected synchronously by submit_modal.
    let bad_submit = ws.submit_modal(
        "test.api002",
        "conn.add",
        BTreeMap::new(),
        Some("bad action!".into()),
    );
    assert!(matches!(
        bad_submit.notices.as_slice(),
        [Notice::Error {
            code: ErrorCode::InvalidArgument,
            ..
        }]
    ));

    // 3. submit_modal delivers action: Some("test_conn") and guest updates modal.status.
    assert!(
        ws.submit_modal(
            "test.api002",
            "conn.add",
            BTreeMap::from([("auth".into(), "basic".into())]),
            Some("test_conn".into()),
        )
        .notices
        .is_empty()
    );
    wait(|| {
        ws.poll();
        ws.active_modal()
            .and_then(|(_, m)| m.status.as_ref())
            .is_some_and(|s| s.text == "Probe OK" && s.color == Some(Color::Accent))
    });

    // 4. HostCommand::SourceError surfaces structured Notice::SourceError with kind + focus_field.
    let (_view, req_id) = ws
        .browse(
            "test.api002",
            BrowseTarget {
                source: "nas".into(),
                folder: None,
                query: None,
                filters: BTreeMap::new(),
            },
        )
        .unwrap();
    let mut got_error = None;
    wait(|| {
        for notice in ws.poll().notices {
            if let Notice::SourceError {
                plugin,
                request,
                error,
            } = notice
            {
                assert_eq!(plugin, "test.api002");
                assert_eq!(request, req_id);
                got_error = Some(error);
            }
        }
        got_error.is_some()
    });
    assert_eq!(
        got_error,
        Some(SourceError {
            message: "Bad creds".into(),
            kind: SourceErrorKind::Auth,
            focus_field: Some("secret".into()),
        })
    );

    ws.shutdown();
    drop((ws, hub));
    wait(|| resources.ledger.used(None, Resource::HostBytes) == 0);
}

#[test]
fn overlay_revocation_survives_bank_lock_contention_during_same_id_reload() {
    use iris_api::v2::{
        HostCommand, Reply,
        enhance::{CueContent, CueLayout, TimedCue},
    };

    let dir = TestDir::new("overlay-revocation-contention");
    let resources = Resources::new().unwrap();
    let mut installer = Installer::for_test_dir(&dir.0, resources.ledger.clone());
    let noop = serde_json::to_string(&Reply::<HostCommand>::Ok { ok: Vec::new() }).unwrap();
    let pkg = build_plugin_zip_with_theme(
        "test.ov_reload",
        &[Capability::UiOverlay],
        None,
        &command_two_reply_wat(&noop, &noop),
    );
    install_approved(&mut installer, &pkg);
    let rec = installer.record("test.ov_reload").unwrap().unwrap();
    let owner = rec.installation_id.clone();

    let hub = Hub::new(Config {
        installer,
        bootstrap: None,
        disabled: BTreeSet::new(),
        runtime: Setup {
            resources: resources.clone(),
            state_directory: dir.0.join("state"),
            temporary_directory: dir.0.join("temp"),
            vault: CredentialVault::in_memory(),
            wake: Arc::new(|| {}),
        },
    })
    .unwrap();
    let (client, _) = hub.open_window(Generation::default(), None).unwrap();
    let mut ws = WindowSession::new(client, None);
    activate_ws(&mut ws, "test.ov_reload");
    wait(|| {
        ws.poll();
        ws.list()
            .iter()
            .any(|p| p.id == "test.ov_reload" && p.status == crate::hub::PluginStatus::Ready)
    });

    let now = Instant::now();
    ws.update_overlay_clock(0.5, 1.0, false, false, 60.0, now);
    let _ = ws.reconcile_enhancements(true, 500, now);
    let bank = ws
        .enhance
        .bank
        .clone()
        .expect("reconcile_enhancements must allocate OverlayBank for ready UiOverlay plugin");

    // Seed an active cue owned by v1 binding into OverlayBank.
    let old_binding = ws.enhance.bindings.get(&owner).unwrap().clone();
    {
        let mut guard = bank.lock().unwrap();
        let revision = guard.window().revision;
        let cues = vec![TimedCue {
            id: "stale-cue-1".into(),
            start_ms: 0.into(),
            duration_ms: 10_000.into(),
            layout: CueLayout::Top,
            content: CueContent::Text {
                text: "STALE".into(),
                size: 16,
                color: iris_api::Color::Accent,
                bold: false,
                opacity: None,
                bg: None,
            },
        }];
        let blob_bytes = serde_json::to_vec(&cues).unwrap();
        let blob =
            Arc::new(crate::instance::Blob::new(&resources.ledger, &owner, blob_bytes).unwrap());
        guard
            .submit(crate::overlay::CueSubmission {
                owner: &owner,
                media: ws.generation().media,
                generation: ws.generation(),
                name: "danmaku",
                revision,
                blob: &blob,
                append: false,
            })
            .unwrap();
    }
    assert!(
        matches!(
            ws.step_overlay_frame(true, now),
            super::effects::OverlayStep::Updated {
                frame: Some(ref f),
                ..
            } if !f.cues.is_empty()
        ),
        "seeded cue must be visible before reload"
    );

    // Disable & re-enable `test.ov_reload` so the same `installation_id` gets a fresh live
    // Binding while `old_binding` (retained in `ws.enhance.bindings`) is now dead!
    ws.client.set_enabled("test.ov_reload", false).unwrap();
    wait(|| {
        ws.poll();
        !old_binding.is_live()
    });
    ws.client.set_enabled("test.ov_reload", true).unwrap();
    activate_ws(&mut ws, "test.ov_reload");
    wait(|| {
        ws.poll();
        ws.list().iter().any(|p| {
            p.id == "test.ov_reload"
                && p.status == crate::hub::PluginStatus::Ready
                && p.binding
                    .as_ref()
                    .is_some_and(|b| b.is_live() && !Arc::ptr_eq(b, &old_binding))
        })
    });

    // Simulate background worker holding `bank.lock()` right when `reconcile_enhancements` runs.
    let held_lock = bank.lock().unwrap();
    let (revoked, _) = ws.reconcile_enhancements(true, 500, now);
    assert!(revoked.revoked_owners.contains(&owner));
    assert!(
        ws.enhance.pending_overlay_revocations.contains(&owner),
        "contended revocation must be recorded in pending_overlay_revocations"
    );
    assert!(
        !ws.enhance.bindings.contains_key(&owner),
        "same-id reloaded binding must NOT be inserted while revocation is still pending"
    );
    drop(held_lock);

    // Once lock is released, reconciling drains pending revocation, removes stale cues,
    // and registers the reloaded live binding.
    let _ = ws.reconcile_enhancements(true, 500, now);
    assert!(ws.enhance.pending_overlay_revocations.is_empty());
    assert!(
        ws.enhance
            .bindings
            .get(&owner)
            .is_some_and(|b| b.is_live() && !Arc::ptr_eq(b, &old_binding))
    );
    let step = ws.step_overlay_frame(true, now);
    assert!(
        match step {
            super::effects::OverlayStep::Empty => true,
            super::effects::OverlayStep::Updated { frame, .. } => {
                frame.is_none_or(|f| f.cues.is_empty())
            }
            super::effects::OverlayStep::Busy { .. } => false,
        },
        "stale v1 overlay cues must be completely revoked before v2 renders"
    );

    drop(old_binding);
    ws.shutdown();
    drop((ws, hub));
    wait(|| resources.ledger.used(None, Resource::HostBytes) == 0);
}

#[test]
fn advance_seek_preserves_active_stream_syncs_overlay_generation_and_cleans_pending_jobs() {
    let dir = TestDir::new("seek-active-stream");
    let resources = Resources::new().unwrap();
    let mut installer = Installer::new(
        dir.0.join("plugins"),
        dir.0.join("state"),
        resources.ledger.clone(),
    );
    let empty_ok = r#"{"ok":[]}"#;
    install_approved(
        &mut installer,
        &build_plugin_zip(
            "test.seek_stream",
            &[Capability::MediaSource, Capability::MediaEnhance],
            &single_reply_wat(empty_ok),
        ),
    );
    let hub = Hub::new(Config {
        installer,
        bootstrap: None,
        disabled: BTreeSet::new(),
        runtime: Setup {
            resources: resources.clone(),
            state_directory: dir.0.join("state"),
            temporary_directory: dir.0.join("temp"),
            vault: CredentialVault::in_memory(),
            wake: Arc::new(|| {}),
        },
    })
    .unwrap();
    let (client, _rx) = hub.open_window(Generation::default(), None).unwrap();
    let mut ws = WindowSession::new(client, None);
    activate_ws(&mut ws, "test.seek_stream");
    wait(|| {
        ws.poll();
        ws.is_ready("test.seek_stream")
    });
    let binding = ws.binding("test.seek_stream").unwrap().clone();
    let owner = binding.installed.installation_id.clone();

    // Register a live ActiveStream at the current generation.
    let grant = crate::network::NetworkGrant::new(
        owner.clone(),
        BTreeSet::from([Capability::MediaSource]),
        iris_api::v2::NetworkDeclaration::default(),
        &resources.ledger,
    )
    .unwrap();
    let factory =
        crate::stream::remote::RemoteFactory::new(grant, resources.ledger.clone()).unwrap();
    let session = crate::stream::session::StreamSession::new(
        Id(77),
        ws.generation(),
        "127.0.0.1:43211".parse().unwrap(),
        factory,
        None,
    )
    .unwrap();
    {
        let mut slot = ws.active_stream.lock().unwrap();
        *slot = Some(super::stream_gate::ActiveStream {
            plugin_id: "test.seek_stream".into(),
            owner: owner.clone(),
            admitted_generation: ws.generation(),
            binding: binding.clone(),
            session: session.clone(),
        });
    }

    // Seed both a non-seek-tolerant pending job (`overlay:main`) and a seek-tolerant job (`stream-manifest`).
    {
        let mut ready = ws.enhance.ready.lock().unwrap();
        ready.insert_pending_for_test((owner.clone(), "overlay:main".into()), Id(10), false);
        ready.insert_pending_for_test((owner.clone(), "stream-manifest".into()), Id(11), true);
    }

    let before = ws.generation();
    assert_eq!(ws.overlay_generation(), before);

    // 1. advance_seek() must preserve ActiveStream, advance overlay_generation in lockstep,
    //    evict non-seek-tolerant pending jobs, and retain seek-tolerant jobs.
    ws.advance_seek().unwrap();
    let after_seek = ws.generation();
    assert_eq!(after_seek.seek.0, before.seek.0 + 1);
    assert_eq!(ws.overlay_generation(), after_seek);
    assert!(
        ws.has_active_stream_for(Some("test.seek_stream")),
        "ActiveStream must survive seek advances within the same media"
    );
    assert!(!session.cancellation().is_cancelled());
    {
        let ready = ws.enhance.ready.lock().unwrap();
        assert!(
            !ready
                .pending
                .contains_key(&(owner.clone(), "overlay:main".into())),
            "non-seek-tolerant pending key must be released on seek to avoid permanent Backpressure"
        );
        assert!(
            ready
                .pending
                .contains_key(&(owner.clone(), "stream-manifest".into())),
            "seek-tolerant pending key must survive seek"
        );
    }

    // 2. Calling advance_overlay_seek() immediately after advance_seek() must NOT double-increment.
    let _ = ws.advance_overlay_seek();
    assert_eq!(ws.overlay_generation(), after_seek);
    assert_eq!(ws.generation(), after_seek);

    // 3. Calling advance_overlay_seek() standalone advances the unified seek counter by +1.
    let _ = ws.advance_overlay_seek();
    let standalone = ws.generation();
    assert_eq!(standalone.seek.0, after_seek.seek.0 + 1);
    assert_eq!(ws.overlay_generation(), standalone);
    assert!(ws.has_active_stream_for(Some("test.seek_stream")));

    // 4. Advancing media DOES evict and cancel ActiveStream.
    ws.advance_media().unwrap();
    assert!(!ws.has_active_stream_for(Some("test.seek_stream")));
    assert!(session.cancellation().is_cancelled());

    ws.shutdown();
    drop((binding, session, ws, hub));
    wait(|| resources.ledger.used(None, Resource::HostBytes) == 0);
}

#[test]
fn active_theme_with_identity_tracks_generations_and_drops_on_disable_or_uninstall() {
    let dir = TestDir::new("theme-font-identity");
    let resources = Resources::new().unwrap();
    let mut installer = Installer::for_test_dir(&dir.0, resources.ledger.clone());
    let real_ttf = std::fs::read(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../Resources/Fonts/IBMPlexMono-Regular.ttf"),
    )
    .expect("bundled font fixture must exist");
    let manifest = serde_json::json!({
        "id": "test.font_theme",
        "name": "Font Theme",
        "version": "1.0.0",
        "api_version": iris_api::PLUGIN_API_VERSION,
        "protocol": 2,
        "abi": 2,
        "entry": null,
        "permissions": ["ui_theme"],
        "theme": {
            "name": "Font Theme",
            "direction": "rtl",
            "fonts": { "mono": "assets/mono.ttf" }
        }
    });
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let opts = zip::write::SimpleFileOptions::default();
    zip.start_file("plugin.json", opts).unwrap();
    zip.write_all(&serde_json::to_vec(&manifest).unwrap())
        .unwrap();
    zip.start_file("assets/mono.ttf", opts).unwrap();
    zip.write_all(&real_ttf).unwrap();
    let zip_bytes = zip.finish().unwrap().into_inner();
    let pkg = Package::from_zip(&zip_bytes, Provenance::User).unwrap();
    installer
        .install(
            &zip_bytes,
            Approval {
                local_files: Vec::new(),
                digest: pkg.digest,
                grants: pkg.manifest.permissions.into_iter().collect(),
                network: pkg.manifest.network,
                subtitle_transfer: None,
                previous: None,
            },
        )
        .unwrap();

    let hub = Hub::new(Config {
        installer,
        bootstrap: None,
        disabled: BTreeSet::new(),
        runtime: Setup {
            resources: resources.clone(),
            state_directory: dir.0.join("state"),
            temporary_directory: dir.0.join("temp"),
            vault: CredentialVault::in_memory(),
            wake: Arc::new(|| {}),
        },
    })
    .unwrap();
    let (client_a, _wake_a) = hub.open_window(Generation::default(), None).unwrap();
    let (client_b, _wake_b) = hub.open_window(Generation::default(), None).unwrap();
    let mut ws_a = WindowSession::new(client_a, Some("test.font_theme".into()));
    let mut ws_b = WindowSession::new(client_b, None);

    wait(|| {
        ws_a.poll();
        ws_b.poll();
        ws_a.active_theme_with_identity().is_some()
    });

    // Window A resolves scoped identity; Window B (Graphite) never sees plugin theme/fonts.
    let first = ws_a.active_theme_with_identity().expect("active theme");
    assert_eq!(first.plugin_id, "test.font_theme");
    assert_eq!(first.content_digest, pkg.digest);
    assert_eq!(first.spec.direction, Some(iris_api::LayoutDirection::Rtl));
    assert_eq!(
        first.spec.fonts.get("mono").map(String::as_str),
        Some("assets/mono.ttf")
    );
    assert!(
        ws_a.load_package_asset(
            &first.installation_id,
            first.content_digest,
            "assets/mono.ttf"
        )
        .is_some()
    );
    assert!(ws_b.active_theme_with_identity().is_none());

    // Disabling immediately drops active_theme_with_identity() (zero post-disable leak).
    let _ = ws_a.set_enabled_with_snapshot("test.font_theme", false, Default::default());
    wait(|| {
        ws_a.poll();
        ws_a.active_theme_with_identity().is_none()
    });

    // Re-enabling assigns a strictly newer generation -> fresh scoped internal family name!
    let _ = ws_a.set_enabled_with_snapshot("test.font_theme", true, Default::default());
    wait(|| {
        ws_a.poll();
        ws_a.active_theme_with_identity().is_some()
    });
    let second = ws_a.active_theme_with_identity().expect("re-enabled theme");
    assert!(second.generation > first.generation);
    assert_ne!(
        iris_api::scoped_font_family_name(
            &first.plugin_id,
            &first.content_digest,
            first.generation,
            "mono"
        ),
        iris_api::scoped_font_family_name(
            &second.plugin_id,
            &second.content_digest,
            second.generation,
            "mono"
        ),
    );

    // Uninstalling drops active_theme_with_identity() and invalidates package asset lookup.
    let _ = ws_a.uninstall("test.font_theme", false);
    wait(|| {
        ws_a.poll();
        ws_a.active_theme_with_identity().is_none()
    });
    assert!(
        ws_a.load_package_asset(
            &second.installation_id,
            second.content_digest,
            "assets/mono.ttf"
        )
        .is_none()
    );

    ws_a.shutdown();
    ws_b.shutdown();
    drop((ws_a, ws_b, hub));
    wait(|| resources.ledger.used(None, Resource::HostBytes) == 0);
}

#[test]
fn catalog_diff_ignores_ready_runtime_telemetry_churn_and_flags_real_surface_mutations() {
    use super::{catalog_sources_changed, catalog_status_changed};
    use crate::hub::{PluginInfo, PluginStatus, RuntimeReason, RuntimeState};
    use crate::installation::Installed;
    use iris_api::v2::{Manifest, NetworkDeclaration, SourceEntrySummary};

    let manifest: Arc<Manifest> = Arc::new(
        serde_json::from_value(serde_json::json!({
            "id": "community.feed",
            "name": "Feed",
            "version": "0.1.0",
            "api_version": iris_api::PLUGIN_API_VERSION,
            "protocol": 2,
            "abi": 2,
            "entry": "plugin.wasm",
            "permissions": ["media_source"],
            "sources": [{ "id": "recommend", "name": "Recommend" }]
        }))
        .expect("valid manifest"),
    );
    let installed = Installed {
        plugin_id: "community.feed".into(),
        installation_id: "inst_feed_01".into(),
        digest: [7u8; 32],
        object: "obj_feed_01".into(),
        grants: BTreeSet::from([Capability::MediaSource]),
        network: NetworkDeclaration::default(),
        local_files: Vec::new(),
        subtitle_transfer: None,
        github: None,
        commit_state: Default::default(),
        previous_good: None,
    };
    let base = PluginInfo {
        id: "community.feed".into(),
        enabled: true,
        status: PluginStatus::Ready,
        runtime_state: RuntimeState::Running {
            reasons: vec![
                RuntimeReason::InFlightRequests(1),
                RuntimeReason::BackgroundTasks(1),
            ],
        },
        runtime_auto_paused: false,
        installed: Some(installed),
        manifest: Some(manifest),
        workbench: None,
        binding: None,
        sources: None,
        source_summaries: Default::default(),
    };

    // 1. Pure `Ready` request/task teardown & standby transitions do NOT dirty sources or status.
    for state in [
        RuntimeState::Running {
            reasons: Vec::new(),
        },
        RuntimeState::Standby { since_ms: 12_345 },
        RuntimeState::Running {
            reasons: vec![RuntimeReason::InFlightRequests(2)],
        },
    ] {
        let mut next = base.clone();
        next.runtime_state = state;
        assert!(!catalog_sources_changed(
            std::slice::from_ref(&base),
            std::slice::from_ref(&next)
        ));
        assert!(!catalog_status_changed(
            std::slice::from_ref(&base),
            std::slice::from_ref(&next)
        ));
    }

    // 2. `source_summaries` update dirties `sources` without falsely marking `status_changed`.
    let mut with_summary = base.clone();
    with_summary.source_summaries.insert(
        "recommend".into(),
        vec![SourceEntrySummary {
            entry_id: "bv1".into(),
            display_name: "Clip".into(),
            icon: None,
        }],
    );
    assert!(catalog_sources_changed(
        std::slice::from_ref(&base),
        std::slice::from_ref(&with_summary)
    ));
    assert!(!catalog_status_changed(
        std::slice::from_ref(&base),
        std::slice::from_ref(&with_summary)
    ));

    // 3. `runtime_auto_paused` or non-ready fault counter increments mark `status_changed`.
    let mut paused = base.clone();
    paused.runtime_auto_paused = true;
    assert!(catalog_status_changed(
        std::slice::from_ref(&base),
        std::slice::from_ref(&paused)
    ));
    assert!(!catalog_sources_changed(
        std::slice::from_ref(&base),
        std::slice::from_ref(&paused)
    ));

    let mut fault_1 = base.clone();
    fault_1.status = PluginStatus::FaultSuspended;
    fault_1.runtime_state = RuntimeState::FaultSuspended {
        consecutive_init_failures: 1,
        last_error: Some(-1),
    };
    let mut fault_2 = fault_1.clone();
    fault_2.runtime_state = RuntimeState::FaultSuspended {
        consecutive_init_failures: 2,
        last_error: Some(-1),
    };
    assert!(catalog_status_changed(
        std::slice::from_ref(&fault_1),
        std::slice::from_ref(&fault_2)
    ));

    // 4. Standby eviction (`Ready -> Dormant`) marks both `status_changed` and `sources_changed`.
    let mut dormant = base.clone();
    dormant.status = PluginStatus::Dormant;
    dormant.runtime_state = RuntimeState::Dormant;
    assert!(catalog_status_changed(
        std::slice::from_ref(&base),
        std::slice::from_ref(&dormant)
    ));
    assert!(catalog_sources_changed(
        std::slice::from_ref(&base),
        std::slice::from_ref(&dormant)
    ));
}
