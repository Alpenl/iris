//! Concurrency, cancellation, late-arriving reply, generation filtering, and
//! deterministic side-effect execution-order tests (Checkpoint Criterion C4).

use crate::test_support::{command_reply, command_spec, wat_bytes};
use std::time::{Duration, Instant};

use iris_api::v2::{
    Capability, Generation, HostCommand, Id,
    enhance::Chapter as ApiChapter,
    source::{SourceDescriptor, SourceEntry, SourcePage},
};

use super::{
    ActiveSource, AppRig, PluginSideEffect, RecordedOp, ResolveEntryParams, SOURCE_TIMEOUT,
    SourceBrowseParams, build_routed_wat, package_zip, wait_until,
};
use crate::test_support::{source_entry, source_page};

#[test]
fn activation_after_a_paused_seek_seeds_the_confirmed_position() {
    let mut rig = AppRig::new("late-reader");
    let pid = "demo.late-reader";
    let opened = command_reply(vec![HostCommand::SetSources {
        sources: vec![SourceDescriptor {
            id: "confirmed".into(),
            name: "Confirmed".into(),
            ..SourceDescriptor::default()
        }],
    }]);
    let wat = build_routed_wat(&[(b"5.291667", &opened)], r#"{"ok":[]}"#);
    let zip = package_zip(
        pid,
        &[Capability::ReadState, Capability::MediaSource],
        &[],
        &[],
        None,
        &wat,
    );
    rig.install_zip_dormant(pid, &zip);
    rig.player.state.paused = true;
    rig.player.state.time_pos = 0.291667;
    rig.ctrl
        .broadcast_state_changed(test_context!(rig), Instant::now());
    rig.player.state.time_pos = 5.291667;
    rig.ctrl.notify_seek_advanced();
    assert!(!rig.ctrl.window().is_ready(pid));
    rig.ctrl
        .activate_plugin(pid, &rig.player, &rig.store)
        .unwrap();
    rig.poll_until("WindowOpened includes the new paused position", |rig| {
        rig.ctrl
            .window()
            .media_sources()
            .iter()
            .any(|(id, _, s)| *id == pid && s.id == "confirmed")
    });
}

#[test]
fn origin_review_failure_and_guest_source_error_show_one_browse_error() {
    use iris_api::v2::ErrorCode;
    use iris_plugin_host::Notice;

    let mut rig = AppRig::new("origin-browse-error");
    let pid = "demo.dav";
    // WebDAV uses the browse ID for RequestOrigin and returns SourceError
    // when the host sends OriginGranted without a grant.
    let wat = build_routed_wat(
        &[
            // SourceError cancels this turn's request before the two origin
            // commands run. Only the independently numbered review can start.
            (
                b"source_b",
                r#"{"ok":[
                    {"command":"source_error","request_id":"{{REQ}}","message":"closed"},
                    {"command":"request_origin","request_id":"{{REQ}}","origin":"http://127.0.0.1:8083"},
                    {"command":"request_origin","request_id":"1","origin":"http://127.0.0.1:8084"}
                ]}"#,
            ),
            (b"0.1:8084", r#"{"ok":[]}"#),
            (
                b"source_b",
                r#"{{SAVE_REQ}}{"ok":[{"command":"request_origin","request_id":"{{REQ}}","origin":"http://127.0.0.1:8080"}]}"#,
            ),
            // After the first denial try a different server for the same
            // request. Following browses go directly to the second server.
            (
                b"0.1:8080",
                r#"{"ok":[{"command":"request_origin","request_id":"{{REQ}}","origin":"http://127.0.0.1:8082"}]}"#,
            ),
            (
                b"source_b",
                r#"{{SAVE_REQ}}{"ok":[{"command":"request_origin","request_id":"{{REQ}}","origin":"http://127.0.0.1:8082"}]}"#,
            ),
            (
                b"auth_org",
                r#"{"ok":[{"command":"request_origin","request_id":"{{SAVED_REQ}}","origin":"http://127.0.0.1:8081"}]}"#,
            ),
            (b"0.1:8081", r#"{"ok":[]}"#), // The unrelated command has no source reply.
            (
                b"origin_g",
                r#"{"ok":[{"command":"source_error","request_id":"{{REQ}}","message":"access denied"}]}"#,
            ),
        ],
        r#"{"ok":[]}"#,
    );
    let zip = super::support::package_zip_with_sources(
        pid,
        &[Capability::MediaSource, Capability::NetHttp],
        &[command_spec("auth_org", "Check server")],
        &[],
        &[SourceDescriptor {
            id: "nas".into(),
            name: "NAS".into(),
            ..Default::default()
        }],
        None,
        &wat,
    );
    rig.install_zip(pid, &zip);
    let browse = |rig: &mut AppRig| {
        let (started, _) = rig.ctrl.browse_source(
            &mut rig.active_source,
            SourceBrowseParams {
                plugin_id: pid,
                source_id: "nas",
                folder_id: None,
                page: None,
                query: None,
            },
            Instant::now(),
        );
        assert!(started);
    };
    browse(&mut rig);
    rig.poll_until("independent review after a terminal source error", |rig| {
        rig.ctrl.origin_summary().is_some()
    });
    assert_eq!(
        rig.ctrl.origin_summary().unwrap().origin,
        "http://127.0.0.1:8084"
    );
    assert!(!rig.ctrl.has_pending_browse());
    rig.ctrl.cancel_host_consent();
    rig.poll_until("independent review closed", |rig| {
        rig.ctrl.origin_summary().is_none()
    });

    for error in [
        ErrorCode::IoError,
        ErrorCode::Denied,
        ErrorCode::Backpressure,
    ] {
        browse(&mut rig);
        rig.poll_until("browse origin prompt", |rig| {
            rig.ctrl.origin_summary().is_some()
        });
        let prompt = rig.ctrl.origin_summary().unwrap().id;
        let expected = match error {
            ErrorCode::IoError => {
                // The same plugin reuses the browse ID from a different command.
                // Report the rejected probe and leave the original request live.
                let sent = rig.ctrl.window.send_user_event(
                    pid,
                    iris_api::v2::HostEvent::Command {
                        id: "auth_org".into(),
                        snapshot: None,
                    },
                );
                assert!(sent.notices.is_empty());
                let busy = crate::i18n::error_code_label(rig.ctrl.locale, ErrorCode::Backpressure);
                wait_until("independent probe rejected", || {
                    rig.poll(Instant::now()).effects.iter().any(|effect| {
                        matches!(effect, PluginSideEffect::ShowToast { message, .. } if message.contains(busy))
                    })
                });
                assert!(rig.ctrl.has_pending_browse());
                assert_eq!(rig.ctrl.origin_summary().unwrap().id, prompt);
                rig.ctrl.cancel_host_consent();
                rig.poll_until(
                    "guest requested another origin for the same browse",
                    |rig| {
                        rig.ctrl
                            .origin_summary()
                            .is_some_and(|origin| origin.origin == "http://127.0.0.1:8082")
                    },
                );
                assert!(rig.ctrl.has_pending_browse());
                // Force approval to fail before it can persist the grant.
                let (owner, _) = rig.ctrl.plugin_identity(pid).unwrap();
                std::fs::create_dir_all(
                    rig.dir
                        .0
                        .join("plugin-v2-state/origins")
                        .join(format!("{owner}.lock")),
                )
                .unwrap();
                rig.ctrl.approve_host_consent();
                crate::i18n::error_code_label(rig.ctrl.locale, error)
            }
            ErrorCode::Denied => {
                // Explicit denial produces only the guest error. It must still show.
                rig.ctrl.cancel_host_consent();
                "access denied"
            }
            ErrorCode::Backpressure => {
                // A second request from this installation is rejected before
                // review while the first prompt is still awaiting a decision.
                browse(&mut rig);
                crate::i18n::error_code_label(rig.ctrl.locale, error)
            }
            _ => unreachable!(),
        };
        let mut toasts = Vec::new();
        wait_until("guest received the denied origin", || {
            let report = rig.ctrl.window.poll();
            let replied = report
                .notices
                .iter()
                .any(|n| matches!(n, Notice::SourceError { .. }));
            let batch = rig
                .ctrl
                .apply_poll_report(&mut test_context!(rig), report, Instant::now());
            for effect in batch.effects {
                if let PluginSideEffect::ShowToast { message, .. } = effect {
                    toasts.push(message);
                }
            }
            replied
        });
        assert!(!rig.ctrl.has_pending_browse());
        assert_eq!(toasts.len(), 1, "{toasts:?}");
        assert!(toasts[0].contains(expected), "{toasts:?}");
        assert_eq!(
            rig.ctrl.origin_summary().map(|origin| origin.id),
            (error == ErrorCode::Backpressure).then_some(prompt)
        );
    }
}

#[test]
fn cancelled_and_timed_out_requests_discard_late_results_without_clobbering_siblings() {
    let init_sources = command_reply(vec![HostCommand::SetSources {
        sources: vec![SourceDescriptor {
            id: "src".into(),
            name: "Source".into(),
            ..Default::default()
        }],
    }]);
    // Save Browse #1 (`folder_1`)'s dynamic `request_id` without answering yet,
    // answer Browse #2 (`folder_2`) echoing `{{REQ}}`, and replay Browse #1's saved ID on `emit_old`!
    let save_browse_one = format!(
        "{{{{SAVE_REQ}}}}{}",
        init_sources.replace("Source", "Browse One Saved")
    );
    let page_two = command_reply(vec![HostCommand::ProvideSourcePage {
        request_id: Id(999_999_991),
        page: Box::new(SourcePage {
            folder_id: Some("folder_2".into()),
            entries: vec![source_entry(
                "v2",
                "Video Two",
                iris_api::SourceEntryKind::Video,
            )],
            ..source_page("src", "Folder Two")
        }),
    }])
    .replace("999999991", "{{REQ}}");
    let stale_page_one = command_reply(vec![HostCommand::ProvideSourcePage {
        request_id: Id(999_999_992),
        page: Box::new(SourcePage {
            folder_id: Some("folder_1".into()),
            ..source_page("src", "Stale Folder One")
        }),
    }])
    .replace("999999992", "{{SAVED_REQ}}");
    let empty_reply = command_reply(Vec::new());
    let wat = build_routed_wat(
        &[
            (b"w_opened", &init_sources),
            (b"folder_1", &save_browse_one),
            (b"folder_2", &page_two),
            (b"emit_old", &stale_page_one),
        ],
        &empty_reply,
    );
    let zip = package_zip(
        "demo.race",
        &[Capability::MediaSource],
        &[command_spec("emit_old", "Emit Stale")],
        &[],
        None,
        &wat,
    );

    let mut rig = AppRig::new("cancel-race");
    rig.install_zip("demo.race", &zip);
    rig.poll_until("source ready", |rig| {
        !rig.ctrl.window().media_sources().is_empty()
    });

    let t0 = Instant::now();
    // 1. Start Browse #1 (`folder_1`), then supersede it with Browse #2 (`folder_2`).
    let (ok1, out1) = rig.ctrl.browse_source(
        &mut rig.active_source,
        SourceBrowseParams {
            plugin_id: "demo.race",
            source_id: "src",
            folder_id: Some("folder_1".into()),
            page: None,
            query: None,
        },
        t0,
    );
    assert!(ok1 && rig.ctrl.has_pending_browse());
    let req1 = out1
        .effects
        .iter()
        .find_map(|e| match e {
            PluginSideEffect::ScheduleBrowseTimeout { request_id, .. } => Some(*request_id),
            _ => None,
        })
        .expect("browse #1 timeout scheduled");

    // Cancellation can discard Browse #1 before the guest executes SAVE_REQ.
    // Wait for the SetSources acknowledgement emitted after saving the ID;
    // otherwise emit_old constructs an invalid empty ID and faults the plugin.
    wait_until("browse #1 request ID saved", || {
        let _ = rig.poll(t0);
        rig.ctrl
            .window()
            .media_sources()
            .iter()
            .any(|(_, _, source)| source.name == "Browse One Saved")
    });

    // Supersede Browse #1 with Browse #2 (`folder_2`).
    let (ok2, _) = rig.ctrl.browse_source(
        &mut rig.active_source,
        SourceBrowseParams {
            plugin_id: "demo.race",
            source_id: "src",
            folder_id: Some("folder_2".into()),
            page: None,
            query: None,
        },
        t0,
    );
    assert!(ok2);
    wait_until("browse #2 accepted", || {
        let _ = rig.poll(t0 + Duration::from_millis(20));
        rig.ctrl.source_entries("src").count() == 1
    });

    // Late arrival or error for superseded Browse #1 (`req1`) must NOT clobber Folder Two!
    let (matched_old_err, _) = rig.ctrl.handle_source_error(
        &mut rig.active_source,
        "demo.race",
        req1,
        crate::SourceError {
            message: "late err".into(),
            kind: crate::SourceErrorKind::Network,
            focus_field: None,
        },
    );
    assert!(!matched_old_err);
    let _ = rig.ctrl.invoke_command(
        test_context!(rig),
        "demo.race",
        "emit_old",
        t0 + Duration::from_millis(30),
    );
    let _ = rig.poll(t0 + Duration::from_millis(40));
    match &rig.active_source {
        ActiveSource::Plugin(ps) => {
            assert_eq!(ps.title, "Folder Two");
            assert_eq!(ps.error, None);
        }
        ActiveSource::Local | ActiveSource::Archive => panic!("expected plugin active source"),
    }

    // 2. Start a Resolve request AND then close browse -> closing browse must NOT cancel in-flight Resolve!
    let resolve_out = rig.ctrl.resolve_entry(
        test_context!(rig),
        ResolveEntryParams {
            plugin_id: "demo.race",
            source_id: "src",
            entry_id: "v2",
            title: Some("Video Two".into()),
            variant: None,
        },
        t0 + Duration::from_millis(50),
    );
    let resolve_id = resolve_out
        .effects
        .iter()
        .find_map(|e| match e {
            PluginSideEffect::ScheduleResolveTimeout { request_id, .. } => Some(*request_id),
            _ => None,
        })
        .expect("scheduled resolve timeout");
    let _ = rig.ctrl.close_browse(&mut rig.active_source);
    assert!(
        rig.ctrl.has_pending_resolve(),
        "closing browse must never cancel an in-flight media resolve"
    );

    // 3. Firing `on_source_request_timeout` cancels the resolve, emits `MediaLoadCancelled` + timeout toast,
    // and ignores a second duplicate timeout!
    let timeout_out =
        rig.ctrl
            .on_source_request_timeout(&mut rig.active_source, "demo.race", resolve_id);
    assert!(!rig.ctrl.has_pending_resolve());
    assert!(
        timeout_out
            .effects
            .contains(&PluginSideEffect::MediaLoadCancelled)
    );
    assert!(timeout_out.effects.iter().any(|e| matches!(
        e,
        PluginSideEffect::ShowToast { message, .. } if message.contains("数据源请求超时")
    )));
    let dup_timeout =
        rig.ctrl
            .on_source_request_timeout(&mut rig.active_source, "demo.race", resolve_id);
    assert!(dup_timeout.effects.is_empty());
    assert_eq!(SOURCE_TIMEOUT, Duration::from_secs(30));
}

#[test]
fn media_generation_fencing_drops_stale_actions_and_effects_while_seek_preserves_control_work() {
    let burst_reply = command_reply(vec![
        HostCommand::TogglePlayback,
        HostCommand::SetTimelineMeta {
            activity: Vec::new(),
            media: Id(0),
            generation: Generation::default(),
            chapters: vec![ApiChapter {
                start_ms: 0.into(),
                title: "Stale Chapter".into(),
            }],
            heat: Vec::new(),
            skip: Vec::new(),
        },
    ]);
    let empty_reply = command_reply(Vec::new());
    let wat = build_routed_wat(&[(b"fire_old", &burst_reply)], &empty_reply);
    let zip = package_zip(
        "demo.fence",
        &[Capability::ControlPlayback, Capability::MediaEnhance],
        &[command_spec("fire_old", "Fire")],
        &[],
        None,
        &wat,
    );

    let mut rig = AppRig::new("gen-fence");
    rig.install_zip("demo.fence", &zip);
    rig.player.ops.clear();

    // Dispatch command in media generation 0, wait until wake_rx confirms the guest queued its
    // reply in Inbox, then advance media to generation 1 BEFORE calling `rig.poll(...)`!
    while rig.wake_rx.try_recv().is_ok() {}
    let _ = rig
        .ctrl
        .invoke_command(test_context!(rig), "demo.fence", "fire_old", Instant::now());
    wait_until("stale reply queued in inbox", || {
        rig.wake_rx.try_recv().is_ok()
    });
    let (advanced, _) = rig.ctrl.advance_media(&mut rig.player);
    assert!(advanced);
    assert_eq!(rig.ctrl.generation().media, Id(1));
    rig.player.ops.clear();

    let after_advance = rig.poll(Instant::now());
    assert!(
        !rig.player
            .ops
            .iter()
            .any(|op| matches!(op, RecordedOp::Execute(_) | RecordedOp::SetTimeline { .. })),
        "stale-generation player commands and timeline effects must never execute: {:?}",
        rig.player.ops
    );
    assert!(rig.ctrl.timeline_ranges().is_none());
    assert!(!after_advance.domain.timeline_changed);

    // Seeking advances inner overlay seek epoch and clears glyphs/wake without advancing media generation!
    let seek_before = rig.ctrl.window().overlay_generation();
    let seek_out = rig.ctrl.advance_seek(test_context!(rig), Instant::now());
    let seek_after = rig.ctrl.window().overlay_generation();
    assert_eq!(seek_after.media, seek_before.media);
    assert_eq!(seek_after.seek.0, seek_before.seek.0 + 1);
    assert_eq!(
        seek_out.effects,
        vec![
            PluginSideEffect::ClearAllGlyphs,
            PluginSideEffect::ClearOverlayWake,
        ]
    );
}

#[test]
fn poll_batch_executes_actions_and_effects_in_strict_deterministic_order() {
    // Emit an ordered multi-command batch:
    // 1. SetSpeed without an ownership context must be rejected, then SetVolume runs.
    // 2. StepQueue (+1)
    // 3. RefreshSource ("feed")
    // 4. ShowToast ("batch-done")
    // 5. SetTimelineMeta (immediate ReadyEffect::Timeline)
    let ordered_reply = command_reply(vec![
        HostCommand::SetSpeed { speed: 1.5 },
        HostCommand::SetVolume { volume: 50.0 },
        HostCommand::OpenNext,
        HostCommand::RefreshSource {
            source_id: "feed".into(),
        },
        HostCommand::ShowToast {
            message: "batch-done".into(),
        },
        HostCommand::SetTimelineMeta {
            activity: Vec::new(),
            media: Id(0),
            generation: Generation::default(),
            chapters: vec![ApiChapter {
                start_ms: 1_000.into(),
                title: "Ch1".into(),
            }],
            heat: Vec::new(),
            skip: Vec::new(),
        },
    ]);
    let empty_reply = command_reply(Vec::new());
    let wat = build_routed_wat(&[(b"run_ordr", &ordered_reply)], &empty_reply);
    let zip = package_zip(
        "demo.order",
        &[
            Capability::ControlPlayback,
            Capability::MediaSource,
            Capability::Notifications,
            Capability::MediaEnhance,
            Capability::ReadState,
        ],
        &[command_spec("run_ordr", "Run Ordered")],
        &[],
        None,
        &wat,
    );

    let mut rig = AppRig::new("batch-order");
    rig.install_zip("demo.order", &zip);
    rig.player.ops.clear();

    let t0 = Instant::now();
    // Verify 5Hz `maybe_tick` throttle (`< 200ms` skipped, `>= 200ms` dispatched).
    assert!(rig.ctrl.has_state_listeners());
    let early_tick = rig.ctrl.maybe_tick(test_context!(rig), t0);
    assert!(early_tick.effects.is_empty());
    let _ = rig
        .ctrl
        .maybe_tick(test_context!(rig), t0 + Duration::from_millis(250));

    let _ = rig.ctrl.invoke_command(
        test_context!(rig),
        "demo.order",
        "run_ordr",
        t0 + Duration::from_millis(260),
    );

    let mut captured_effects = Vec::new();
    wait_until("ordered batch drained", || {
        let batch = rig.poll(t0 + Duration::from_millis(280));
        if !batch.effects.is_empty() {
            captured_effects.extend(batch.effects);
        }
        rig.ctrl.timeline_ranges().is_some()
    });

    // Verify exact side-effect order: StepMedia -> RefreshSource -> ShowToast!
    assert_eq!(
        captured_effects,
        vec![
            PluginSideEffect::StepMedia {
                delta: 1,
                wrap: true,
            },
            PluginSideEffect::RefreshSource {
                plugin_id: "demo.order".into(),
                source_id: "feed".into(),
            },
            PluginSideEffect::ShowToast {
                message: "batch-done".into(),
                is_error: false,
            },
        ]
    );
    // And verify exact player operation order: SetVolume before SetTimeline, no untracked speed change.
    assert_eq!(rig.player.ops.len(), 2);
    assert!(matches!(&rig.player.ops[0], RecordedOp::Execute(s) if s.contains("SetVolume")));
    assert!(matches!(
        &rig.player.ops[1],
        RecordedOp::SetTimeline { count: 1, .. }
    ));
}

#[test]
fn monitor_lut_artifact_workflow_delivers_filter_and_rolls_back_on_failure() {
    let begin_json = r#"{"operation":"artifact_begin","format":"cube"}"#;
    let clear_json = r#"{"ok":[{"command":"set_monitor_lut","media":"0","generation":{"media":"0","seek":"0","context":"0"},"artifact":null}]}"#;
    let empty_ok = r#"{"ok":[]}"#;
    let cube1 = format!("LUT_3D_SIZE 2\n{}", "1 0 0\n".repeat(8));
    let write_prefix = r#"{"operation":"artifact_write","handle":""#;
    let write_mid = r#"","blob":""#;
    let write_suffix = r#"","finish":true}"#;
    let cmd_prefix = r#"{"ok":[{"command":"set_monitor_lut","media":"0","generation":{"media":"0","seek":"0","context":"0"},"artifact":""#;
    let cmd_suffix = r#""}]}"#;
    let wat = format!(
        r#"(module
            (import "iris_v2" "host_submit" (func $submit (param i32 i32) (result i64)))
            (import "iris_v2" "host_blob_new" (func $blob_new (param i32 i32) (result i64)))
            (memory (export "memory") 4 8)
            (data (i32.const 1024) "{begin}")
            (data (i32.const 1152) "{empty}")
            (data (i32.const 1280) "{c1}")
            (data (i32.const 1664) "{wp}")
            (data (i32.const 1792) "{wm}")
            (data (i32.const 1856) "{ws}")
            (data (i32.const 1920) "{cp}")
            (data (i32.const 2112) "{cs}")
            (data (i32.const 2240) "{clr}")
            (func (export "iris_abi_version") (result i32) i32.const 2)
            (func (export "iris_alloc") (param i32) (result i32) i32.const 32768)
            (func (export "iris_dealloc") (param i32 i32))
            (func $has8 (param $ptr i32) (param $len i32) (param $pat i64) (result i32)
                (local $i i32)
                (block $out (loop $lp
                    local.get $i i32.const 8 i32.add local.get $len i32.gt_u br_if $out
                    local.get $ptr local.get $i i32.add i64.load align=1 local.get $pat i64.eq
                    if local.get $i i32.const 8 i32.add return end
                    local.get $i i32.const 1 i32.add local.set $i br $lp))
                i32.const -1)
            (func $copy_until_quote (param $src i32) (param $dst i32) (result i32)
                (local $n i32) (local $ch i32)
                (block $done (loop $lp
                    local.get $src local.get $n i32.add i32.load8_u local.set $ch
                    local.get $ch i32.const 34 i32.eq br_if $done
                    local.get $dst local.get $n i32.add local.get $ch i32.store8
                    local.get $n i32.const 1 i32.add local.set $n br $lp))
                local.get $n)
            (func $u64_dec (param $val i64) (param $dst i32) (result i32)
                (local $tmp i32) (local $n i32)
                (local.set $tmp (i32.const 60000))
                (block $done (loop $lp
                    local.get $tmp local.get $n i32.add
                    local.get $val i64.const 10 i64.rem_u i32.wrap_i64 i32.const 48 i32.add
                    i32.store8
                    local.get $n i32.const 1 i32.add local.set $n
                    local.get $val i64.const 10 i64.div_u local.set $val
                    local.get $val i64.eqz br_if $done
                    br $lp))
                (local.set $tmp (i32.const 0))
                (block $rev (loop $rlp
                    local.get $tmp local.get $n i32.ge_u br_if $rev
                    local.get $dst local.get $tmp i32.add
                    i32.const 60000 local.get $n i32.add i32.const 1 i32.sub local.get $tmp i32.sub i32.load8_u
                    i32.store8
                    local.get $tmp i32.const 1 i32.add local.set $tmp br $rlp))
                local.get $n)
            (func (export "iris_on_event") (param $ptr i32) (param $len i32) (result i64)
                (local $pos i32) (local $cur i32) (local $blob i64)
                local.get $ptr local.get $len i64.const {pat_lut1} call $has8 i32.const 0 i32.ge_s
                if i32.const 1024 i32.const {begin_len} call $submit drop i64.const {empty_ret} return end
                local.get $ptr local.get $len i64.const {pat_clr} call $has8 i32.const 0 i32.ge_s
                if i64.const {clr_ret} return end
                local.get $ptr local.get $len i64.const {pat_writer} call $has8 local.set $pos
                local.get $pos i32.const 0 i32.ge_s
                if
                    i32.const 1280 i32.const {cube_len} call $blob_new local.set $blob
                    i32.const 8192 i32.const 1664 i32.const {wp_len} memory.copy
                    i32.const 8192 i32.const {wp_len} i32.add local.set $cur
                    local.get $ptr local.get $pos i32.add i32.const 1 i32.add local.get $cur call $copy_until_quote
                    local.get $cur i32.add local.set $cur
                    local.get $cur i32.const 1792 i32.const {wm_len} memory.copy
                    local.get $cur i32.const {wm_len} i32.add local.set $cur
                    local.get $blob local.get $cur call $u64_dec local.get $cur i32.add local.set $cur
                    local.get $cur i32.const 1856 i32.const {ws_len} memory.copy
                    local.get $cur i32.const {ws_len} i32.add i32.const 8192 i32.sub local.set $cur
                    i32.const 8192 local.get $cur call $submit drop
                    i64.const {empty_ret} return
                end
                local.get $ptr local.get $len i64.const {pat_artifact} call $has8 local.set $pos
                local.get $pos i32.const 0 i32.ge_s
                if
                    i32.const 12288 i32.const 1920 i32.const {cp_len} memory.copy
                    i32.const 12288 i32.const {cp_len} i32.add local.set $cur
                    local.get $ptr local.get $pos i32.add local.get $cur call $copy_until_quote
                    local.get $cur i32.add local.set $cur
                    local.get $cur i32.const 2112 i32.const {cs_len} memory.copy
                    local.get $cur i32.const {cs_len} i32.add i32.const 12288 i32.sub local.set $cur
                    i64.const 12288 i64.const 32 i64.shl local.get $cur i64.extend_i32_u i64.or return
                end
                i64.const {empty_ret})
        )"#,
        begin = wat_bytes(begin_json.as_bytes()),
        begin_len = begin_json.len(),
        empty = wat_bytes(empty_ok.as_bytes()),
        empty_ret = (1152_u64 << 32) | empty_ok.len() as u64,
        c1 = wat_bytes(cube1.as_bytes()),
        cube_len = cube1.len(),
        wp = wat_bytes(write_prefix.as_bytes()),
        wp_len = write_prefix.len(),
        wm = wat_bytes(write_mid.as_bytes()),
        wm_len = write_mid.len(),
        ws = wat_bytes(write_suffix.as_bytes()),
        ws_len = write_suffix.len(),
        cp = wat_bytes(cmd_prefix.as_bytes()),
        cp_len = cmd_prefix.len(),
        cs = wat_bytes(cmd_suffix.as_bytes()),
        cs_len = cmd_suffix.len(),
        clr = wat_bytes(clear_json.as_bytes()),
        clr_ret = (2240_u64 << 32) | clear_json.len() as u64,
        pat_lut1 = u64::from_le_bytes(*b"mk_lut_1"),
        pat_clr = u64::from_le_bytes(*b"clr_lut1"),
        pat_writer = u64::from_le_bytes(*b"writer\":"),
        pat_artifact = u64::from_le_bytes(*b"ifact\":\""),
    );
    let zip = package_zip(
        "demo.lutctrl",
        &[Capability::MediaEnhance],
        &[
            command_spec("mk_lut_1", "Set LUT"),
            command_spec("clr_lut1", "Clear LUT"),
        ],
        &[],
        None,
        &wat,
    );
    let mut rig = AppRig::new("lut-ctrl");
    rig.install_zip("demo.lutctrl", &zip);

    // 1. Failure path: `set_monitor_lut` error does not commit LUT owner.
    rig.player.fail_lut = true;
    let _ = rig.ctrl.invoke_command(
        test_context!(rig),
        "demo.lutctrl",
        "mk_lut_1",
        Instant::now(),
    );
    let mut saw_err = false;
    wait_until("lut failure surfaces toast", || {
        let batch = rig.poll(Instant::now());
        saw_err |= batch.effects.iter().any(|e| {
            matches!(
                e,
                PluginSideEffect::ShowToast { message, .. } if message.contains("LUT 未应用")
            )
        });
        saw_err
    });

    // 2. Success path: commits LUT owner and clears cleanly on `artifact: null`.
    rig.player.fail_lut = false;
    rig.player.ops.clear();
    let _ = rig.ctrl.invoke_command(
        test_context!(rig),
        "demo.lutctrl",
        "mk_lut_1",
        Instant::now(),
    );
    rig.poll_until("lut applied", |rig| {
        rig.player.ops.contains(&RecordedOp::SetLut(true))
    });

    let _ = rig.ctrl.invoke_command(
        test_context!(rig),
        "demo.lutctrl",
        "clr_lut1",
        Instant::now(),
    );
    rig.poll_until("lut cleared", |rig| {
        rig.player.ops.contains(&RecordedOp::SetLut(false))
    });
}

#[test]
fn resolve_entry_lazy_wakes_dormant_source_and_emits_cancel_on_reject() {
    use iris_api::v2::{
        source::ResolvedMedia,
        stream::{RemoteResource, StreamSource, StreamSpec},
    };

    use super::support::{LoopbackMediaServer, package_zip_with_sources};

    let server = LoopbackMediaServer::start(b"DORMANTVIDEO".to_vec());
    let empty = command_reply(Vec::new());
    let req_origin = command_reply(vec![HostCommand::RequestOrigin {
        request_id: Id(1),
        origin: server.url.clone(),
    }]);
    let resolve_reply = command_reply(vec![HostCommand::ResolveStream {
        request_id: Id(999_999_991),
        media: Box::new(ResolvedMedia {
            details: None,
            playlist_index: None,
            default_start: None,
            stream: StreamSpec {
                source_id: Some("feed".into()),
                entry_id: Some("ep1".into()),
                title: Some("Dormant Ep 1".into()),
                kind: Some(iris_api::SourceEntryKind::Video),
                is_live: false,
                source: StreamSource::DirectHttp {
                    primary: RemoteResource {
                        url: format!("{}/ep1.mp4", server.url),
                        headers: Vec::new(),
                        origin_grant: Some(Id(999_999_992)),
                    },
                    fallback_urls: Vec::new(),
                    identity: None,
                },
                variants: Vec::new(),
                active_variant: None,
                audio_tracks: Vec::new(),
                subtitles: Vec::new(),
            },
            playlist: Vec::new(),
            start_position_secs: None,
            chapters: Vec::new(),
            heat: Vec::new(),
            skip: Vec::new(),
        }),
    }])
    .replace("999999991", "{{REQ}}")
    .replace("999999992", "{{GRANT}}");

    let wat = build_routed_wat(
        &[(b"auth_org", &req_origin), (b"ve_entry", &resolve_reply)],
        &empty,
    );
    let zip = package_zip_with_sources(
        "demo.lazy_src",
        &[
            Capability::MediaSource,
            Capability::NetHttp,
            Capability::UiModal,
        ],
        &[command_spec("auth_org", "Auth")],
        &[],
        &[SourceDescriptor {
            id: "feed".into(),
            name: "Feed".into(),
            ..SourceDescriptor::default()
        }],
        None,
        &wat,
    );

    let mut rig = AppRig::new("resolve-entry-lazy-wake");
    rig.install_zip_dormant("demo.lazy_src", &zip);
    assert!(!rig.ctrl.window().is_ready("demo.lazy_src"));

    // 1. Rejected resolve_entry (empty entry_id / unknown plugin) must emit MediaLoadCancelled.
    let bad_empty = rig.ctrl.resolve_entry(
        test_context!(rig),
        ResolveEntryParams {
            plugin_id: "demo.lazy_src",
            source_id: "feed",
            entry_id: "",
            title: None,
            variant: None,
        },
        Instant::now(),
    );
    assert!(
        bad_empty
            .effects
            .contains(&PluginSideEffect::MediaLoadCancelled)
    );

    let bad_unknown = rig.ctrl.resolve_entry(
        test_context!(rig),
        ResolveEntryParams {
            plugin_id: "demo.missing",
            source_id: "feed",
            entry_id: "ep1",
            title: None,
            variant: None,
        },
        Instant::now(),
    );
    assert!(
        bad_unknown
            .effects
            .contains(&PluginSideEffect::MediaLoadCancelled)
    );

    // 2. Calling resolve_entry on a Dormant enabled MediaSource plugin enqueues ResolveEntry,
    //    activates the plugin, and dispatches once Ready (no premature MediaLoadCancelled).
    let wake_out = rig.ctrl.resolve_entry(
        test_context!(rig),
        ResolveEntryParams {
            plugin_id: "demo.lazy_src",
            source_id: "feed",
            entry_id: "ep1",
            title: Some("Dormant Ep 1".into()),
            variant: None,
        },
        Instant::now(),
    );
    assert!(
        !wake_out
            .effects
            .contains(&PluginSideEffect::MediaLoadCancelled)
    );
    assert_eq!(rig.ctrl.pending_intents().len(), 1);

    rig.poll_until("dormant source wakes and dispatches ResolveEntry", |rig| {
        rig.ctrl.window().is_ready("demo.lazy_src") && rig.ctrl.pending_intents().is_empty()
    });
}

fn dormant_search_source() -> (AppRig, SourceBrowseParams<'static>) {
    let pid = "demo.wake-rejected";
    let page = |title| {
        command_reply(vec![HostCommand::ProvideSourcePage {
            request_id: Id(999_999_991),
            page: Box::new(source_page("feed", title)),
        }])
        .replace("999999991", "{{REQ}}")
    };
    let zip = super::support::package_zip_with_sources(
        pid,
        &[
            Capability::MediaSource,
            Capability::Notifications,
            Capability::Annotations,
        ],
        &[],
        &[],
        &[SourceDescriptor {
            id: "feed".into(),
            name: "Feed".into(),
            supports_search: true,
            ..Default::default()
        }],
        None,
        &build_routed_wat(
            &[
                (b"toyplane", &page("Saw toyplane")),
                (
                    b"failpage",
                    r#"{"ok":[{"command":"source_error","request_id":"{{REQ}}","message":"Offline"}]}"#,
                ),
                (
                    b"sailboat",
                    r#"{"ok":[{"command":"show_toast","message":"Saw sailboat"}]}"#,
                ),
                (
                    b"starfish",
                    r#"{"ok":[{"command":"show_toast","message":"Saw starfish"}]}"#,
                ),
                (b"source_b", &page("Feed")),
            ],
            r#"{"ok":[]}"#,
        ),
    );
    let mut rig = AppRig::new("rejected-wake");
    rig.install_zip_dormant(pid, &zip);
    (
        rig,
        SourceBrowseParams {
            plugin_id: pid,
            source_id: "feed",
            folder_id: None,
            page: None,
            query: None,
        },
    )
}

fn favorites_over_feed() -> (AppRig, crate::catalog::CatalogController) {
    use iris_core::catalog::MediaFilter;
    let (mut rig, params) = dormant_search_source();
    assert!(
        rig.ctrl
            .browse_source(&mut rig.active_source, params, Instant::now())
            .0
    );
    rig.poll_until("searchable feed", |rig| {
        !rig.ctrl.has_pending_browse()
            && rig
                .ctrl
                .pages()
                .first()
                .is_some_and(|p| p.page.title == "Feed")
    });
    let mut catalog = rig.catalog();
    catalog.with_plugin_parts(|_, source| *source = rig.active_source.clone());
    catalog.rebuild_rows(&rig.ctrl, None, None);
    catalog.set_filter(MediaFilter::FavoritesOnly, None);
    (rig, catalog)
}

#[test]
fn favorites_search_never_submits_local_text_to_the_underlying_feed() {
    use iris_core::catalog::MediaFilter;
    let (mut rig, mut catalog) = favorites_over_feed();
    catalog.set_search_query("toyplane", None);
    let finish = |rig: &mut AppRig, catalog: &mut crate::catalog::CatalogController| {
        rig.active_source = catalog.active_source().clone();
        rig.poll_until("search finished", |rig| !rig.ctrl.has_pending_browse());
        catalog.with_plugin_parts(|_, active| *active = rig.active_source.clone());
        catalog.rebuild_rows(&rig.ctrl, None, None);
    };
    let sent = catalog
        .submit_directory_search(&mut rig.ctrl, None, Instant::now())
        .is_some();
    if sent {
        finish(&mut rig, &mut catalog);
    }
    assert_eq!(rig.ctrl.pages()[0].page.title, "Feed");
    assert!(!sent);
    assert!(
        catalog
            .refresh_plugin_source(&mut rig.ctrl, "demo.wake-rejected", "feed", Instant::now())
            .is_none()
    );
    assert!(
        catalog
            .clear_directory_search(&mut rig.ctrl, None, Instant::now())
            .is_none()
    );
    let favorite_generation = catalog.dir_generation();
    assert!(catalog.visible_source().is_none());
    assert!(!catalog.supports_remote_search());
    assert!(catalog.begin_local_directory_refresh().is_none());
    assert!(catalog.pin_current_location().is_err());
    catalog.set_filter(MediaFilter::All, None);
    assert!(catalog.supports_remote_search());
    assert_ne!(catalog.dir_generation(), favorite_generation);
    let refresh = |rig: &mut AppRig, catalog: &mut crate::catalog::CatalogController| {
        assert!(
            catalog
                .refresh_plugin_source(&mut rig.ctrl, "demo.wake-rejected", "feed", Instant::now())
                .unwrap()
                .0
        );
        finish(rig, catalog);
    };
    catalog.set_search_query("toyplane", None);
    refresh(&mut rig, &mut catalog);
    assert_eq!(rig.ctrl.pages()[0].page.title, "Feed");
    assert_eq!(catalog.search_query(), "toyplane");
    assert!(
        catalog
            .submit_directory_search(&mut rig.ctrl, None, Instant::now())
            .unwrap()
            .0
    );
    finish(&mut rig, &mut catalog);
    assert_eq!(rig.ctrl.pages()[0].page.title, "Saw toyplane");
    // A provider may trigger a reload while the user types a different query.
    catalog.set_search_query("failpage", None);
    refresh(&mut rig, &mut catalog);
    assert_eq!(rig.ctrl.pages()[0].page.title, "Saw toyplane");
    assert_eq!(catalog.search_query(), "failpage");
    assert!(catalog.visible_plugin_source().unwrap().error.is_none());
    assert!(
        catalog
            .clear_directory_search(&mut rig.ctrl, None, Instant::now())
            .unwrap()
            .0
    );
    finish(&mut rig, &mut catalog);
    assert_eq!(rig.ctrl.pages()[0].page.title, "Feed");
}

#[test]
fn favorites_queue_uses_the_visible_rows_independent_of_the_underlying_feed() {
    use iris_core::{catalog::QueueItem, media_uri::MediaUri};
    let (rig, mut catalog) = favorites_over_feed();
    let path = rig.dir.0.join("local.mp4");
    std::fs::write(&path, b"sample").unwrap();
    for uri in [
        MediaUri::Local(path),
        MediaUri::HttpUrl("https://example.invalid/audio.ogg".into()),
        MediaUri::Plugin {
            plugin_id: "demo.other".into(),
            source_id: "library".into(),
            entry_id: "saved".into(),
        },
    ] {
        assert!(catalog.toggle_favorite(&uri, &rig.ctrl, None, None));
    }
    let scan = catalog.begin_favorite_scan().unwrap().run();
    assert!(catalog.finish_favorite_scan(scan, None));
    let expected: Vec<_> = catalog
        .items()
        .iter()
        .filter_map(QueueItem::from_catalog_item)
        .collect();
    assert_eq!(expected.len(), 3);
    assert_eq!(catalog.extend_queue_from_catalog(&rig.ctrl), expected.len());
    assert_eq!(catalog.extend_queue_from_catalog(&rig.ctrl), 0);
    assert_eq!(catalog.queue().items(), expected);
    catalog.clear_queue();
    let plugin = expected
        .iter()
        .find(|q| matches!(q.uri, MediaUri::Plugin { .. }))
        .unwrap();
    let mut stale = plugin.clone();
    stale.title = "untrusted label".into();
    assert_eq!(
        catalog.insert_catalog_queue_item(
            &rig.ctrl,
            stale.clone(),
            &MediaUri::Local("other".into()),
            None,
            false
        ),
        (0, None)
    );
    assert_eq!(
        catalog.insert_catalog_queue_item(&rig.ctrl, stale, &plugin.uri, None, true),
        (1, Some(plugin.clone()))
    );
    catalog.clear_queue();
    for q in &expected {
        assert_eq!(
            catalog.insert_catalog_queue_item(&rig.ctrl, q.clone(), &q.uri, None, false),
            (1, None)
        );
        assert!(catalog.queue_visit_metadata(&rig.ctrl, &q.uri).is_none());
    }
    assert_eq!(catalog.queue().items(), expected);

    // A drag started while the file existed, but the latest scan found it missing.
    let local = expected.iter().find(|q| q.uri.is_local()).unwrap();
    catalog.clear_queue();
    std::fs::remove_file(local.uri.as_local_path().unwrap()).unwrap();
    catalog.invalidate_favorite_items();
    let scan = catalog.begin_favorite_scan().unwrap().run();
    assert!(catalog.finish_favorite_scan(scan, None));
    assert_eq!(
        catalog.insert_catalog_queue_item(&rig.ctrl, local.clone(), &local.uri, None, true),
        (0, None)
    );
    assert!(catalog.queue().is_empty());
}

fn reinstall_before_poll(owner: &mut AppRig, observer: &mut AppRig, pid: &str) {
    observer.poll_until("observer sees original install", |observer| {
        observer.ctrl.plugin_identity(pid).is_some()
    });
    let old_id = observer.ctrl.plugin_identity(pid).unwrap().0.to_owned();
    let zip = std::fs::read(owner.dir.0.join(format!("{pid}.irisplugin"))).unwrap();
    let _ = owner
        .ctrl
        .uninstall_plugin(test_context!(owner), pid, false, Instant::now());
    owner.poll_until("old installation removed", |owner| {
        owner.ctrl.list().iter().all(|p| p.id != pid)
    });
    owner.install_zip(pid, &zip);
    let new_id = owner.ctrl.plugin_identity(pid).unwrap().0;
    assert_ne!(old_id, new_id);
    // Attachment can finish in the hub before this window consumes its lifecycle events.
    observer
        .ctrl
        .activate_plugin(pid, &observer.player, &observer.store)
        .unwrap();
    wait_until("replacement attached", || {
        observer.ctrl.window().is_ready(pid)
    });
    assert_eq!(observer.ctrl.plugin_identity(pid).unwrap().0, old_id);
}

#[test]
fn stale_window_cannot_send_first_search_to_reinstalled_provider() {
    let (mut owner, mut params) = dormant_search_source();
    let pid = params.plugin_id;
    params.query = Some("toyplane".into());
    let mut observer = owner.sibling();
    reinstall_before_poll(&mut owner, &mut observer, pid);
    let search = |rig: &mut AppRig| {
        rig.ctrl
            .browse_source(&mut rig.active_source, params.clone(), Instant::now())
            .0
    };
    let started = search(&mut observer);
    if started {
        observer.poll_until("stale request result", |observer| {
            !observer.ctrl.has_pending_browse()
        });
        assert_ne!(
            observer.ctrl.pages().first().map(|p| p.page.title.as_str()),
            Some("Saw toyplane"),
            "new Wasm instance received the old window's search"
        );
    }
    assert!(!started);
    let stale = Err(iris_api::v2::ErrorCode::StaleHandle);
    assert_eq!(
        observer
            .ctrl
            .window()
            .resolve(pid, "feed", None, "toyplane", None, false),
        stale
    );
    assert_eq!(
        observer
            .ctrl
            .window()
            .resolve_url(pid, "https://example.invalid/toyplane"),
        stale
    );
    observer.poll(Instant::now());
    assert_eq!(
        observer.ctrl.plugin_identity(pid),
        owner.ctrl.plugin_identity(pid)
    );
    assert!(search(&mut observer));
    observer.poll_until("refreshed search reaches replacement", |observer| {
        observer
            .ctrl
            .pages()
            .first()
            .is_some_and(|p| p.page.title == "Saw toyplane")
    });
}

#[test]
fn stale_window_cannot_send_widget_input_to_reinstalled_provider() {
    let (mut owner, params) = dormant_search_source();
    let pid = params.plugin_id;
    let mut observer = owner.sibling();
    reinstall_before_poll(&mut owner, &mut observer, pid);
    let submit = |rig: &mut AppRig, value: &str| {
        rig.ctrl.invoke_widget_action(
            test_context!(rig),
            pid,
            "send",
            Some(value.into()),
            Instant::now(),
        );
    };
    submit(&mut observer, "sailboat");
    observer
        .ctrl
        .invoke_command(test_context!(observer), pid, "sailboat", Instant::now());
    observer
        .ctrl
        .fire_view_timer_tick(test_context!(observer), pid, "sailboat", Instant::now());
    let grant = |rig: &mut AppRig| {
        let uri = iris_core::media_uri::MediaUri::Local(rig.dir.0.join("synthetic.mp4"));
        rig.ctrl.window.grant_annotations(pid, vec![uri]).is_some()
    };
    assert!(!grant(&mut observer));
    let poll = |rig: &mut AppRig| {
        let out = rig.poll(Instant::now());
        let saw = |text: &str| {
            out.effects.iter().any(|effect| {
                matches!(effect, PluginSideEffect::ShowToast { message, .. } if message.contains(text))
            })
        };
        assert!(
            !saw("Saw sailboat"),
            "replacement received the old window's widget input"
        );
        saw("Saw starfish")
    };
    poll(&mut observer);
    assert!(grant(&mut observer));
    submit(&mut observer, "starfish");
    wait_until("fresh widget input reaches the replacement", || {
        poll(&mut observer)
    });
}

#[test]
fn reinstalled_provider_does_not_restore_previous_directories() {
    let (mut owner, params) = dormant_search_source();
    let pid = params.plugin_id;
    let mut observer = owner.sibling();
    observer.poll(Instant::now());
    let browse = |rig: &mut AppRig, query| {
        let params = SourceBrowseParams {
            query,
            ..params.clone()
        };
        assert!(
            rig.ctrl
                .browse_source(&mut rig.active_source, params, Instant::now())
                .0
        );
        rig.poll_until("browse completed", |rig| !rig.ctrl.has_pending_browse());
    };
    browse(&mut observer, None);
    let old = std::sync::Arc::downgrade(&observer.ctrl.pages()[0]);
    let leave = |rig: &mut AppRig| {
        rig.ctrl.close_browse(&mut rig.active_source);
        rig.active_source = ActiveSource::Local;
    };
    leave(&mut observer);
    assert!(old.upgrade().is_some());
    browse(&mut observer, Some("failpage".into()));
    assert!(
        matches!(&observer.active_source, ActiveSource::Plugin(ps) if ps.error.is_some() && ps.stale_listing)
    );
    assert_eq!(observer.ctrl.pages()[0].page.title, "Feed");
    leave(&mut observer);
    reinstall_before_poll(&mut owner, &mut observer, pid);
    observer.poll(Instant::now());
    let health = observer.ctrl.source_health(pid, "feed");
    browse(&mut observer, Some("failpage".into()));
    assert!(matches!(&observer.active_source, ActiveSource::Plugin(ps) if ps.error.is_some()));
    assert_eq!(
        observer.ctrl.pages().first().map(|p| p.page.title.as_str()),
        None
    );
    assert!(old.upgrade().is_none());
    assert_eq!(health, None);
}

#[test]
fn rejected_browse_after_wake_releases_loading_and_allows_retry() {
    let (mut rig, params) = dormant_search_source();
    let browse = |rig: &mut AppRig, query| {
        let (started, _) = rig.ctrl.browse_source(
            &mut rig.active_source,
            SourceBrowseParams {
                query,
                ..params.clone()
            },
            Instant::now(),
        );
        assert!(started && rig.ctrl.has_pending_browse());
    };
    // Activation succeeds, then the host rejects the oversized query before issuing a ticket.
    browse(&mut rig, Some("x".repeat(4097)));
    assert!(matches!(&rig.active_source, ActiveSource::Plugin(ps) if ps.loading));
    wait_until("deferred browse rejected", || {
        let out = rig.poll(Instant::now());
        if rig.ctrl.has_pending_browse() {
            return false;
        }
        assert!(
            out.effects
                .iter()
                .any(|e| matches!(e, PluginSideEffect::ShowToast { is_error: true, .. }))
        );
        assert!(matches!(&rig.active_source, ActiveSource::Plugin(ps)
                if !ps.loading && !ps.has_loaded && ps.error.is_some()));
        assert!(out.domain.catalog_changed);
        true
    });
    browse(&mut rig, None);
    rig.poll_until("retry loads the first page", |rig| matches!(&rig.active_source, ActiveSource::Plugin(ps) if ps.has_loaded && !ps.loading && ps.error.is_none()));
}

#[test]
fn ready_search_supersedes_a_same_directory_wake_before_poll() {
    let (mut rig, mut params) = dormant_search_source();
    params.query = Some("old".into());
    let issue = |rig: &mut AppRig, params| {
        let (started, _) = rig
            .ctrl
            .browse_source(&mut rig.active_source, params, Instant::now());
        assert!(started);
    };
    issue(&mut rig, params.clone());
    assert!(rig.ctrl.poll_deadline().is_some());
    wait_until("host attached before the first window poll", || {
        rig.ctrl.window().is_ready(params.plugin_id)
    });
    params.query = Some("new".into());
    issue(&mut rig, params);
    assert!(rig.ctrl.pending_intents().is_empty());
    assert_eq!(rig.ctrl.poll_deadline(), None);
    rig.poll_until("new search delivered", |rig| !rig.ctrl.has_pending_browse());
    assert!(matches!(&rig.active_source, ActiveSource::Plugin(ps)
        if ps.has_loaded && !ps.loading && ps.remote_search_query.as_deref() == Some("new")));
}

#[test]
fn full_intent_queue_protects_the_waiting_browse_and_allows_replacement() {
    use crate::plugins::{MAX_PENDING_INTENTS, PendingIntentKind, ScopedPendingIntent};
    let (mut rig, params) = dormant_search_source();
    let pid = params.plugin_id;
    let now = Instant::now();
    assert!(
        rig.ctrl
            .browse_source(&mut rig.active_source, params, now)
            .0
    );
    let visit = |visit_id| PendingIntentKind::CatalogVisit {
        visit_id,
        generation: 1,
    };
    for id in 1..MAX_PENDING_INTENTS {
        let first = &rig.ctrl.pending_intents()[0];
        rig.ctrl.enqueue_pending_intent(ScopedPendingIntent {
            plugin_id: pid.into(),
            installation_id: first.installation_id.clone(),
            content_digest: first.content_digest,
            generation: first.generation,
            kind: visit(id as u64),
            created_at: now,
        });
    }
    assert_eq!(
        rig.ctrl
            .enqueue_pending_intent_for_plugin(pid, visit(MAX_PENDING_INTENTS as u64), now),
        Err(iris_api::v2::ErrorCode::Backpressure)
    );
    assert!(rig.ctrl.has_pending_browse());
    let renewed = now + Duration::from_secs(2);
    rig.ctrl
        .enqueue_pending_intent_for_plugin(
            pid,
            PendingIntentKind::BrowseSource {
                source_id: "feed".into(),
                folder_id: None,
                page: None,
                query: Some("retry".into()),
            },
            renewed,
        )
        .unwrap();
    assert_eq!(rig.ctrl.pending_intents().len(), MAX_PENDING_INTENTS);
    assert_eq!(
        rig.ctrl.pending_intents().last().unwrap().created_at,
        renewed
    );
    let _ = rig.ctrl.close_browse(&mut rig.active_source);
    assert!(!rig.ctrl.has_pending_browse());
    assert_eq!(rig.ctrl.pending_intents().len(), MAX_PENDING_INTENTS - 1);
    assert!(matches!(&rig.active_source, ActiveSource::Plugin(ps) if !ps.loading));
}

#[test]
fn dropped_pending_resolve_and_browse_intents_cancel_loading_and_reconcile_source() {
    use super::support::package_zip_with_sources;
    use crate::plugins::{
        PENDING_INTENT_TTL, PendingIntentKind, PluginSourceView, ScopedPendingIntent,
    };

    let empty = command_reply(Vec::new());
    let wat = build_routed_wat(&[], &empty);
    let zip = package_zip_with_sources(
        "demo.drop_pending",
        &[Capability::MediaSource, Capability::UrlResolver],
        &[],
        &["https://example.com/*"],
        &[SourceDescriptor {
            id: "feed".into(),
            name: "Feed".into(),
            ..SourceDescriptor::default()
        }],
        None,
        &wat,
    );
    let mut rig = AppRig::new("pending-drop-cleanup");
    rig.install_zip_dormant("demo.drop_pending", &zip);
    let installed = rig
        .ctrl
        .list()
        .iter()
        .find(|p| p.id == "demo.drop_pending")
        .unwrap()
        .installed
        .clone()
        .unwrap();
    let now = Instant::now();

    // A dormant provider sends no events. Queue the later deadline first to exercise
    // rearming and ensure the first timeout does not cancel the other request.
    let later = now + Duration::from_secs(2);
    assert_eq!(rig.ctrl.poll_deadline(), None);
    rig.active_source = ActiveSource::Plugin(Box::new(PluginSourceView {
        plugin_id: "demo.drop_pending".into(),
        plugin_name: "Plugin demo.drop_pending".into(),
        source_id: "feed".into(),
        source_name: "Feed".into(),
        supports_search: false,
        auth_command_id: None,
        folder_id: None,
        parent_id: None,
        title: "Feed".into(),
        breadcrumbs: Vec::new(),
        next_page: None,
        authenticated: true,
        auth_hint: None,
        loading: true,
        error: None,
        has_loaded: false,
        stale_listing: false,
        remote_search_query: None,
    }));
    rig.ctrl.enqueue_pending_intent(ScopedPendingIntent {
        plugin_id: "demo.drop_pending".into(),
        installation_id: installed.installation_id.clone(),
        content_digest: installed.digest,
        generation: rig.ctrl.generation(),
        kind: PendingIntentKind::BrowseSource {
            source_id: "feed".into(),
            folder_id: None,
            page: None,
            query: None,
        },
        created_at: later,
    });
    assert_eq!(rig.ctrl.poll_deadline(), Some(later + PENDING_INTENT_TTL));
    rig.poll(now);
    while rig.wake_rx.try_recv().is_ok() {}

    // 1. TTL-expired ResolveUrl emits MediaLoadCancelled + error toast + playback_changed.
    let cur_gen = rig.ctrl.generation();
    let resolve_url = |generation| ScopedPendingIntent {
        plugin_id: "demo.drop_pending".into(),
        installation_id: installed.installation_id.clone(),
        content_digest: installed.digest,
        generation,
        kind: PendingIntentKind::ResolveUrl {
            url: "https://example.com/watch/1".into(),
        },
        created_at: now,
    };
    rig.ctrl.enqueue_pending_intent(resolve_url(cur_gen));
    assert!(
        rig.wake_rx.try_recv().is_ok(),
        "earlier deadline must rearm the window timer"
    );
    assert_eq!(rig.ctrl.poll_deadline(), Some(now + PENDING_INTENT_TTL));
    let out_url = rig.poll(rig.ctrl.poll_deadline().unwrap());
    assert!(out_url.domain.playback_changed);
    assert!(
        out_url
            .effects
            .contains(&PluginSideEffect::MediaLoadCancelled)
    );
    assert!(
        out_url
            .effects
            .iter()
            .any(|e| matches!(e, PluginSideEffect::ShowToast { is_error: true, .. }))
    );

    assert!(
        matches!(&rig.active_source, ActiveSource::Plugin(ps) if ps.loading && ps.error.is_none())
    );
    assert_eq!(rig.ctrl.poll_deadline(), Some(later + PENDING_INTENT_TTL));
    assert!(
        rig.wake_rx.try_recv().is_err(),
        "waiting must not schedule a busy poll"
    );

    // 2. TTL-expired BrowseSource clears `ps.loading`, populates `ps.error`, and emits error toast.
    let out_browse = rig.poll(rig.ctrl.poll_deadline().unwrap());
    assert_eq!(rig.ctrl.poll_deadline(), None);
    assert!(out_browse.domain.catalog_changed);
    assert!(
        out_browse
            .effects
            .iter()
            .any(|e| matches!(e, PluginSideEffect::ShowToast { is_error: true, .. }))
    );
    match &rig.active_source {
        ActiveSource::Plugin(ps) => {
            assert!(!ps.loading);
            assert!(ps.error.is_some());
        }
        ActiveSource::Local | ActiveSource::Archive => {
            panic!("plugin is still enabled, source should remain with error")
        }
    }

    // An expired request from a different media or profile cannot cancel the current load.
    for generation in [
        Generation {
            media: Id(cur_gen.media.0 + 1),
            ..cur_gen
        },
        Generation {
            context: Id(cur_gen.context.0 + 1),
            ..cur_gen
        },
    ] {
        rig.ctrl.enqueue_pending_intent(resolve_url(generation));
        let stale = rig.poll(later + PENDING_INTENT_TTL);
        assert!(rig.ctrl.pending_intents().is_empty());
        assert!(
            !stale
                .effects
                .contains(&PluginSideEffect::MediaLoadCancelled)
        );
    }

    // 3. Disabling the plugin while ResolveEntry + BrowseSource intents are queued drops both,
    //    emits MediaLoadCancelled, and reconciles `active_source` back to Local.
    rig.ctrl.enqueue_pending_intent(ScopedPendingIntent {
        plugin_id: "demo.drop_pending".into(),
        installation_id: installed.installation_id.clone(),
        content_digest: installed.digest,
        generation: rig.ctrl.generation(),
        kind: PendingIntentKind::ResolveEntry {
            intent: Default::default(),
            source_id: "feed".into(),
            folder_id: None,
            entry_id: "ep9".into(),
            title: None,
            variant: None,
        },
        created_at: now,
    });
    rig.ctrl.enqueue_pending_intent(ScopedPendingIntent {
        plugin_id: "demo.drop_pending".into(),
        installation_id: installed.installation_id,
        content_digest: installed.digest,
        generation: rig.ctrl.generation(),
        kind: PendingIntentKind::BrowseSource {
            source_id: "feed".into(),
            folder_id: None,
            page: None,
            query: None,
        },
        created_at: now,
    });
    let toggle_out =
        rig.ctrl
            .toggle_plugin_enabled(test_context!(rig), "demo.drop_pending", false, now);
    let mut saw_cancel = toggle_out
        .effects
        .contains(&PluginSideEffect::MediaLoadCancelled);
    wait_until(
        "disable drops intents and reconciles active_source to Local",
        || {
            let out = rig.poll(Instant::now());
            saw_cancel |= out.effects.contains(&PluginSideEffect::MediaLoadCancelled);
            rig.ctrl.pending_intents().is_empty() && rig.active_source.is_local()
        },
    );
    assert!(saw_cancel);
}

#[test]
fn browse_and_reconcile_refresh_dynamic_source_metadata_and_preserve_view_on_error() {
    use super::support::package_zip_with_sources;

    let init_sources = command_reply(vec![HostCommand::SetSources {
        sources: vec![SourceDescriptor {
            id: "feed".into(),
            name: "Fresh Feed".into(),
            supports_search: true,
            requires_auth: true,
            auth_command_id: Some("do_login".into()),
            ..Default::default()
        }],
    }]);
    let root_page = command_reply(vec![HostCommand::ProvideSourcePage {
        request_id: Id(999_999_991),
        page: Box::new(SourcePage {
            folder_id: Some("folder_a".into()),
            entries: vec![source_entry(
                "vid_a",
                "Video A",
                iris_api::SourceEntryKind::Video,
            )],
            ..source_page("feed", "Folder A")
        }),
    }])
    .replace("999999991", "{{REQ}}");

    let wat = build_routed_wat(&[(b"source_b", &root_page)], &init_sources);
    let zip = package_zip_with_sources(
        "demo.dynmeta",
        &[Capability::MediaSource],
        &[command_spec("do_login", "Login")],
        &[],
        &[SourceDescriptor {
            id: "feed".into(),
            name: "Manifest Feed".into(),
            ..SourceDescriptor::default()
        }],
        None,
        &wat,
    );

    let mut rig = AppRig::new("dyn-source-meta-and-view-guard");
    rig.install_zip_dormant("demo.dynmeta", &zip);

    // 1. CORE-20: browse while Dormant seeds ActiveSource from manifest descriptor
    //    (`supports_search = false`, `auth_command_id = None`).
    let _ = rig.ctrl.browse_source(
        &mut rig.active_source,
        SourceBrowseParams {
            plugin_id: "demo.dynmeta",
            source_id: "feed",
            folder_id: Some("folder_a".into()),
            page: None,
            query: None,
        },
        Instant::now(),
    );
    match &rig.active_source {
        ActiveSource::Plugin(ps) => {
            assert!(!ps.supports_search);
            assert_eq!(ps.auth_command_id, None);
        }
        ActiveSource::Local | ActiveSource::Archive => panic!("expected plugin source"),
    }

    // After waking, SetSources + ProvideSourcePage must refresh `source_name`, `supports_search`,
    // and `auth_command_id` on the active PluginSourceView.
    rig.poll_until(
        "dynamic source metadata refreshed and folder_a loaded",
        |rig| {
            matches!(
                &rig.active_source,
                ActiveSource::Plugin(ps)
                    if !ps.loading
                        && ps.source_name == "Fresh Feed"
                        && ps.supports_search
                        && ps.auth_command_id.as_deref() == Some("do_login")
            ) && rig.ctrl.source_entries("feed").next().is_some()
        },
    );

    // 2. CORE-34: failing browse (oversized folder_id > 4096 bytes -> InvalidArgument)
    //    must preserve the existing open browse view and loaded entries!
    let prev_view = rig
        .ctrl
        .active_browse_view()
        .map(|(p, id)| (p.to_owned(), *id));
    assert!(prev_view.is_some());
    let oversized_folder = "x".repeat(5000);
    let (_, err_out) = rig.ctrl.browse_source(
        &mut rig.active_source,
        SourceBrowseParams {
            plugin_id: "demo.dynmeta",
            source_id: "feed",
            folder_id: Some(oversized_folder),
            page: None,
            query: None,
        },
        Instant::now(),
    );
    assert!(
        err_out
            .effects
            .iter()
            .any(|e| matches!(e, PluginSideEffect::ShowToast { is_error: true, .. }))
    );
    assert_eq!(
        rig.ctrl
            .active_browse_view()
            .map(|(p, id)| (p.to_owned(), *id)),
        prev_view,
        "failed browse must not close the previous view"
    );
    let entries: Vec<&SourceEntry> = rig.ctrl.source_entries("feed").collect();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].id, "vid_a");
    assert!(matches!(
        &rig.active_source,
        ActiveSource::Plugin(ps) if ps.folder_id.as_deref() == Some("folder_a") && !ps.loading
    ));
}

#[test]
fn thumbnail_cache_refetches_when_cached_binding_dies_and_fences_stale_fetch() {
    use iris_api::RemoteResource;

    use super::support::LoopbackMediaServer;
    use crate::plugins::ThumbnailCache;

    let server = LoopbackMediaServer::start(b"PNGDATA".to_vec());
    let empty = command_reply(Vec::new());
    let req_origin = command_reply(vec![HostCommand::RequestOrigin {
        request_id: Id(1),
        origin: server.url.clone(),
    }]);
    let echo_grant = r#"{"ok":[{"command":"show_toast","message":"grant:{{GRANT}}"}]}"#;
    let wat = build_routed_wat(
        &[(b"auth_org", &req_origin), (b"get_grnt", echo_grant)],
        &empty,
    );
    let zip = package_zip(
        "demo.thumb",
        &[
            Capability::NetHttp,
            Capability::UiSidebar,
            Capability::UiModal,
            Capability::Notifications,
        ],
        &[
            command_spec("auth_org", "Auth"),
            command_spec("get_grnt", "Grant"),
        ],
        &[],
        None,
        &wat,
    );
    let mut rig = AppRig::new("thumb-binding-fence");
    rig.install_zip("demo.thumb", &zip);
    rig.authorize_loopback_origin("demo.thumb", "auth_org");

    let _ = rig
        .ctrl
        .invoke_command(test_context!(rig), "demo.thumb", "get_grnt", Instant::now());
    let mut grant_id: Option<Id> = None;
    wait_until("echoed origin grant id", || {
        let out = rig.poll(Instant::now());
        for eff in &out.effects {
            if let PluginSideEffect::ShowToast { message, .. } = eff
                && let Some(raw) = message.strip_prefix("grant:")
                && let Ok(num) = raw.parse::<u64>()
            {
                grant_id = Some(Id(num));
            }
        }
        grant_id.is_some()
    });
    let resource = RemoteResource {
        url: format!("{}/thumb.png", server.url),
        headers: Vec::new(),
        origin_grant: grant_id,
    };

    let now = Instant::now();
    let mut cache: ThumbnailCache<Vec<u8>> = ThumbnailCache::default();
    assert_eq!(
        cache.lookup_widget(&rig.ctrl, "demo.thumb", &resource, true),
        (None, true)
    );
    assert_eq!(
        cache.lookup_widget(&rig.ctrl, "demo.thumb", &resource, false),
        (None, false)
    );

    // 1. CORE-17: start fetch #1, reset cache, start fetch #2 -> stale fetch #1 completion
    //    must be ignored and must not disturb fetch #2.
    let f1 = cache
        .begin_widget_fetch(&rig.ctrl, "demo.thumb", resource.clone(), now, |b, _| {
            Some(b.to_vec())
        })
        .expect("start fetch 1");
    let res1 = futures::executor::block_on(f1.rx);
    cache.reset();
    let f2 = cache
        .begin_widget_fetch(&rig.ctrl, "demo.thumb", resource.clone(), now, |b, _| {
            Some(b.to_vec())
        })
        .expect("start fetch 2 after reset");
    assert!(f2.key.fetch_id() > f1.key.fetch_id());
    assert!(
        !cache.finish_fetch(&rig.ctrl, &f1.binding, f1.generation, f1.key, res1, now),
        "stale fetch #1 must be rejected after reset + replacement fetch #2"
    );
    assert_eq!(
        cache.lookup_widget(&rig.ctrl, "demo.thumb", &resource, true),
        (None, false)
    );

    let res2 = futures::executor::block_on(f2.rx);
    assert!(cache.finish_fetch(&rig.ctrl, &f2.binding, f2.generation, f2.key, res2, now));
    for allow_fetch in [true, false] {
        assert_eq!(
            cache.lookup_widget(&rig.ctrl, "demo.thumb", &resource, allow_fetch),
            (Some(&b"PNGDATA".to_vec()), false)
        );
    }

    // A completed negative decode should neither repaint nor request the image again.
    let broken = RemoteResource {
        url: format!("{}/broken.png", server.url),
        ..resource.clone()
    };
    let failed = cache
        .begin_widget_fetch(&rig.ctrl, "demo.thumb", broken.clone(), now, |_, _| None)
        .expect("start negative decode");
    let result = futures::executor::block_on(failed.rx);
    assert!(!cache.finish_fetch(
        &rig.ctrl,
        &failed.binding,
        failed.generation,
        failed.key,
        result,
        now
    ));
    assert_eq!(
        cache.lookup_widget(&rig.ctrl, "demo.thumb", &broken, true),
        (None, false)
    );

    // 2. CORE-18: disabling & re-enabling the plugin replaces its Binding (old binding is dead).
    //    A cold lookup must recognize the stale binding without pruning first.
    let _ = rig
        .ctrl
        .toggle_plugin_enabled(test_context!(rig), "demo.thumb", false, Instant::now());
    rig.poll_until("thumb plugin disabled", |rig| {
        rig.ctrl
            .list()
            .iter()
            .find(|p| p.id == "demo.thumb")
            .is_some_and(|p| !p.enabled)
    });
    let _ = rig
        .ctrl
        .toggle_plugin_enabled(test_context!(rig), "demo.thumb", true, Instant::now());
    let _ = rig
        .ctrl
        .activate_plugin("demo.thumb", &rig.player, &rig.store);
    rig.poll_until("thumb plugin re-activated with fresh binding", |rig| {
        // The hub can become ready just after poll. Widget lookups also
        // require this window's catalog to have observed Ready.
        rig.ctrl.window().is_ready("demo.thumb")
            && rig.ctrl.window().is_synced("demo.thumb")
            && rig
                .ctrl
                .list()
                .iter()
                .find(|p| p.id == "demo.thumb")
                .and_then(|p| p.binding.as_ref())
                .is_some_and(|b| b.is_live() && !std::sync::Arc::ptr_eq(b, &f2.binding))
    });
    assert_eq!(
        cache.lookup_widget(&rig.ctrl, "demo.thumb", &resource, true),
        (None, true),
        "a replaced binding must not return old pixels or block a fresh request"
    );
}

#[test]
fn dormant_source_summaries_surface_in_browsable_sources_browse_locations_and_wake_on_browse() {
    use crate::sidebar_pages::{BrowseLocation, browse_locations};
    use iris_api::v2::source::SourceEntrySummary;
    use iris_plugin_host::PluginStatus;

    let init_reply = command_reply(vec![
        HostCommand::SetSources {
            sources: vec![SourceDescriptor {
                id: "6pan".into(),
                name: "6盘".into(),
                subtitle: Some("https://dav.example/6pan".into()),
                badge: Some("WebDAV".into()),
                icon: Some("globe".into()),
                supports_search: true,
                requires_auth: false,
                auth_command_id: None,
                configurable: true,
                removable: true,
            }],
        },
        HostCommand::PublishSourceSummaries {
            source_id: "webdav".into(),
            folder_id: None,
            entries: vec![SourceEntrySummary {
                entry_id: "6pan".into(),
                display_name: "6盘".into(),
                icon: Some("globe".into()),
            }],
        },
    ]);
    let browse_reply = command_reply(vec![HostCommand::ProvideSourcePage {
        request_id: Id(999_999_991),
        page: Box::new(SourcePage {
            entries: vec![source_entry(
                "/movie.mp4",
                "movie.mp4",
                iris_api::SourceEntryKind::Video,
            )],
            ..source_page("6pan", "6盘")
        }),
    }])
    .replace("999999991", "{{REQ}}");
    let clear_sources_reply = command_reply(vec![HostCommand::SetSources {
        sources: Vec::new(),
    }]);

    let wat = build_routed_wat(
        &[
            (b"source_b", &browse_reply),
            (b"clear_sr", &clear_sources_reply),
        ],
        &init_reply,
    );
    let manifest = serde_json::json!({
        "id": "demo.dav_dormant",
        "name": "Demo WebDAV",
        "version": "0.1.0",
        "protocol": 2,
        "abi": 2,
        "api_version": iris_api::PLUGIN_API_VERSION,
        "entry": "plugin.wasm",
        "permissions": ["media_source"],
        "source_provider": {
            "label": "Demo WebDAV",
            "short_name": "WebDAV",
            "add_command_id": "add_server"
        },
        "commands": [
            {"id": "add_server", "title": "Add WebDAV"},
            {"id": "clear_sr", "title": "Clear Dynamic Sources"}
        ],
    });
    let pkg = super::support::wasm_zip(manifest, &wat);

    let mut rig = AppRig::new("dormant-webdav-summaries");
    rig.install_zip_dormant("demo.dav_dormant", &pkg);
    rig.ctrl
        .activate_plugin("demo.dav_dormant", &rig.player, &rig.store)
        .unwrap();
    rig.poll_until("live sources and summaries persisted", |rig| {
        !rig.ctrl.window().media_sources().is_empty()
            && !rig.ctrl.window().source_summaries().is_empty()
    });

    let mut rig = rig.restart();
    rig.poll_until(
        "dormant plugin discovered with persisted summaries",
        |rig| {
            rig.ctrl
                .list()
                .iter()
                .any(|p| p.id == "demo.dav_dormant" && p.status == PluginStatus::Dormant)
                && !rig.ctrl.window().source_summaries().is_empty()
        },
    );

    assert_eq!(rig.ctrl.telemetry().wasm_instantiations, 0);
    assert!(
        rig.ctrl
            .window()
            .media_sources()
            .iter()
            .all(|(pid, _, _)| *pid != "demo.dav_dormant"),
        "dormant plugin with dynamic servers has no live media_sources before wake"
    );

    // Unified browsable catalog surfaces the dormant summary immediately as a standalone location.
    let browsable = rig.ctrl.browsable_media_sources();
    let dav_entries: Vec<_> = browsable
        .iter()
        .filter(|s| s.plugin_id == "demo.dav_dormant")
        .collect();
    assert_eq!(dav_entries.len(), 1);
    assert_eq!(dav_entries[0].id, "6pan");
    assert_eq!(dav_entries[0].name, "6盘");
    assert_eq!(dav_entries[0].plugin_name, "Demo WebDAV");
    assert_eq!(dav_entries[0].icon, Some("globe"));
    assert!(dav_entries[0].standalone);
    assert!(dav_entries[0].configurable);
    assert!(dav_entries[0].removable);

    let locations = browse_locations(&browsable);
    assert!(
        locations.iter().any(|loc| matches!(
            loc,
            BrowseLocation::Standalone(s)
                if s.plugin_id == "demo.dav_dormant" && s.id == "6pan" && s.name == "6盘"
        )),
        "Browse Home locations must expose dormant WebDAV summary as standalone row: {locations:?}"
    );

    // Clicking/browsing the dormant summary wakes the plugin on demand and loads entries.
    let location = SourceBrowseParams {
        plugin_id: "demo.dav_dormant",
        source_id: "6pan",
        folder_id: None,
        page: None,
        query: None,
    };
    let (started, _) =
        rig.ctrl
            .browse_source(&mut rig.active_source, location.clone(), Instant::now());
    assert!(started);
    rig.poll_until("dormant plugin woke and delivered browse page", |rig| {
        matches!(
            &rig.active_source,
            ActiveSource::Plugin(ps)
                if ps.plugin_id == "demo.dav_dormant"
                    && ps.source_id == "6pan"
                    && !ps.loading
                    && ps.has_loaded
        )
    });
    assert!(rig.ctrl.telemetry().wasm_instantiations >= 1);

    // Once awake, live `SourceDescriptor` replaces the dormant summary without duplication.
    let live_browsable = rig.ctrl.browsable_media_sources();
    let dav_live: Vec<_> = live_browsable
        .iter()
        .filter(|s| s.plugin_id == "demo.dav_dormant")
        .collect();
    assert_eq!(dav_live.len(), 1);
    assert_eq!(dav_live[0].id, "6pan");
    assert_eq!(dav_live[0].subtitle, Some("https://dav.example/6pan"));
    assert_eq!(
        rig.ctrl
            .source_entries("6pan")
            .map(|e| e.name.as_str())
            .collect::<Vec<_>>(),
        vec!["movie.mp4"]
    );

    // Live `SetSources { sources: [] }` becomes the single source of truth once published,
    // hiding stale persisted `source_summaries` even if the plugin has not re-published summaries.
    let _ = rig.ctrl.invoke_command(
        test_context!(rig),
        "demo.dav_dormant",
        "clear_sr",
        Instant::now(),
    );
    rig.poll_until("live empty SetSources hides stale summaries", |rig| {
        rig.ctrl
            .window()
            .media_sources()
            .iter()
            .all(|(pid, _, _)| *pid != "demo.dav_dormant")
    });
    assert!(
        rig.ctrl
            .window()
            .source_summaries()
            .iter()
            .any(|(pid, _, entries)| *pid == "demo.dav_dormant" && !entries.is_empty()),
        "stale persisted summaries are still present in store"
    );
    let after_clear = rig.ctrl.browsable_media_sources();
    assert!(
        after_clear
            .iter()
            .all(|s| s.plugin_id != "demo.dav_dormant"),
        "live SetSources {{ sources: [] }} must hide stale summaries: {after_clear:?}"
    );
    assert!(
        browse_locations(&after_clear)
            .iter()
            .all(|loc| loc.plugin_id() != "demo.dav_dormant")
    );
    let (started, _) = rig
        .ctrl
        .browse_source(&mut rig.active_source, location, Instant::now());
    assert!(
        !started,
        "a stale click must not requeue a withdrawn source"
    );
    assert!(!rig.ctrl.has_pending_browse());
    assert!(rig.active_source.is_local());
    assert!(rig.ctrl.pages().is_empty());
}

#[test]
fn workbench_replies_and_continuations_belong_to_the_issuing_visit() {
    let pid = "demo.visit";
    let descriptor = SourceDescriptor {
        id: "src".into(),
        name: "Movies".into(),
        ..Default::default()
    };
    let opened = command_reply(vec![HostCommand::SetSources {
        sources: vec![descriptor.clone()],
    }]);
    let page = |folder: &str, entry: &str, next: Option<&str>| {
        let value = serde_json::json!({"source_id":"src","folder_id":folder,"title":folder,
            "entries":[{"id":entry,"name":entry,"kind":"video"}],"next_page":next});
        command_reply(vec![HostCommand::ProvideSourcePage {
            request_id: Id(999_999_991),
            page: Box::new(serde_json::from_value(value).unwrap()),
        }])
        .replace("999999991", "{{REQ}}")
    };
    let wat = build_routed_wat(
        &[
            (b"w_opened", &opened),
            (b"cursor_a", &page("folder_a", "a2", None)),
            (b"folder_a", &page("folder_a", "a1", Some(" cursor_a "))),
            (b"folder_b", &page("folder_b", "b1", None)),
        ],
        r#"{"ok":[]}"#,
    );
    let zip = super::support::package_zip_with_sources(
        pid,
        &[Capability::MediaSource],
        &[],
        &[],
        &[descriptor],
        None,
        &wat,
    );
    let mut rig = AppRig::new("workbench-visit-fencing");
    rig.install_zip_dormant(pid, &zip);
    let installation = rig.ctrl.plugin_identity(pid).unwrap().0.to_owned();
    let spec = |folder: &str| crate::NewCatalogVisit {
        plugin_id: pid.into(),
        provider_installation_id: installation.clone(),
        source_id: "src".into(),
        folder_id: Some(folder.into()),
        ..Default::default()
    };
    let a = rig.ctrl.catalog_visits.open_visit(spec("folder_a"));
    rig.ctrl.browse_visit(a, None, Instant::now());
    let b = rig.ctrl.catalog_visits.open_visit(spec("folder_b"));
    rig.ctrl.browse_visit(b, None, Instant::now());
    let ids = |rig: &AppRig, id| {
        rig.ctrl
            .catalog_visits
            .visit(id)
            .unwrap()
            .entries
            .iter()
            .map(|e| e.entry.id.clone())
            .collect::<Vec<_>>()
    };
    rig.poll_until("both visits received their own initial pages", |rig| {
        ids(rig, a) == ["a1"] && ids(rig, b) == ["b1"]
    });
    assert_eq!(rig.ctrl.catalog_visits.active_visit_id(), Some(b));
    assert_eq!(
        rig.ctrl.catalog_visits.visit(a).unwrap().next_cursor(),
        Some(" cursor_a ")
    );
    assert!(
        rig.ctrl
            .browse_visit(a, Some("wrong".into()), Instant::now())
            .effects
            .is_empty()
    );
    let out = rig
        .ctrl
        .browse_visit(a, Some(" cursor_a ".into()), Instant::now());
    let [PluginSideEffect::ScheduleBrowseTimeout { request_id, .. }] = out.effects.as_slice()
    else {
        panic!("no pagination request")
    };
    assert!(rig.ctrl.is_browse_pending(*request_id));
    rig.poll_until("inactive tab paginated using its original view", |rig| {
        ids(rig, a) == ["a1", "a2"]
    });
    assert!(!rig.ctrl.is_browse_pending(*request_id));
    assert_eq!(ids(&rig, b), ["b1"]);
    assert_eq!(rig.ctrl.catalog_visits.active_visit_id(), Some(b));
    assert!(matches!(rig.active_source, ActiveSource::Local));
    let c = rig.ctrl.catalog_visits.open_visit(spec("folder_b"));
    rig.ctrl.browse_visit(c, None, Instant::now());
    rig.ctrl.catalog_visits.retry_visit(c);
    rig.ctrl.browse_visit(c, None, Instant::now());
    rig.ctrl.catalog_visits.close_visit(c);
    rig.poll(Instant::now());
    assert_eq!(ids(&rig, b), ["b1"]);
}

#[test]
fn paused_seek_updates_window_snapshot_for_newly_activated_plugin() {
    let pid = "demo.seek_snapshot";
    let matched_reply = command_reply(vec![iris_api::v2::HostCommand::SetStatuses {
        badges: vec![iris_api::StatusBadge {
            id: "pos".into(),
            text: "matched-15.5".into(),
            tooltip: None,
            accent: false,
            color: None,
            action_id: None,
        }],
    }]);
    let wat = build_routed_wat(&[(b"ion\":15.", &matched_reply)], r#"{"ok":[]}"#);
    let zip = super::support::package_zip(
        pid,
        &[Capability::ReadState, Capability::UiStatus],
        &[],
        &[],
        None,
        &wat,
    );
    let mut rig = AppRig::new("paused-seek-snapshot");
    rig.player.state.paused = true;
    rig.player.state.time_pos = 0.25;
    rig.player.state.duration = 60.0;
    rig.install_zip_dormant(pid, &zip);

    // Announce initial paused media at 0.25s while the plugin is still dormant.
    let now = Instant::now();
    let _ = rig.ctrl.announce_media_if_loaded(test_context!(rig), now);

    // Seek while paused to 15.5s (no StateChanged, no Tick) before activating the plugin.
    rig.player.state.time_pos = 15.5;
    let _ = rig.ctrl.broadcast_seeked(test_context!(rig), 15.5, now);

    // Now activate the dormant plugin; WindowOpened must carry the post-seek 15.5s position.
    rig.ctrl
        .activate_plugin(pid, &rig.player, &rig.store)
        .unwrap();
    rig.poll_until(
        "newly activated plugin observed post-seek snapshot",
        |rig| {
            rig.ctrl
                .window()
                .status_badges()
                .into_iter()
                .any(|(owner, item)| owner == pid && item.text == "matched-15.5")
        },
    );
}
