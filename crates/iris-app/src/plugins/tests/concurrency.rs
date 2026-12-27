//! Concurrency, cancellation, late-arriving reply, generation filtering, and
//! deterministic side-effect execution-order tests (Checkpoint Criterion C4).

use std::time::{Duration, Instant};

use iris_api::CommandSpec;
use iris_api::v2::{
    Capability, Generation, HostCommand, Id, Reply,
    enhance::Chapter as ApiChapter,
    source::{SourceDescriptor, SourceEntry, SourcePage},
};

use super::{
    ActiveSource, AppRig, PluginContext, PluginSideEffect, RecordedOp, ResolveEntryParams,
    SOURCE_TIMEOUT, SourceBrowseParams, build_routed_wat, package_zip, wait_until,
};

#[test]
fn activation_after_a_paused_seek_seeds_the_confirmed_position() {
    let mut rig = AppRig::new("late-reader");
    let pid = "demo.late-reader";
    let opened = serde_json::to_string(&Reply::Ok {
        ok: vec![HostCommand::SetSources {
            sources: vec![SourceDescriptor {
                id: "confirmed".into(),
                name: "Confirmed".into(),
                ..SourceDescriptor::default()
            }],
        }],
    })
    .unwrap();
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
    rig.ctrl.broadcast_state_changed(
        PluginContext {
            player: &mut rig.player,
            store: &mut rig.store,
            settings: &rig.settings,
            active_source: &mut rig.active_source,
            ownership: None,
        },
        Instant::now(),
    );
    rig.player.state.time_pos = 5.291667;
    rig.ctrl.notify_seek_advanced();
    assert!(!rig.ctrl.window().is_ready(pid));
    rig.ctrl
        .activate_plugin(pid, &rig.player, &rig.store)
        .unwrap();
    wait_until("WindowOpened includes the new paused position", || {
        rig.poll(Instant::now());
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
        &[CommandSpec {
            id: "auth_org".into(),
            title: "Check server".into(),
            subtitle: None,
            shortcut_hint: None,
            context_menu: false,
        }],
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
    wait_until("independent review after a terminal source error", || {
        rig.poll(Instant::now());
        rig.ctrl.origin_summary().is_some()
    });
    assert_eq!(
        rig.ctrl.origin_summary().unwrap().origin,
        "http://127.0.0.1:8084"
    );
    assert!(!rig.ctrl.has_pending_browse());
    rig.ctrl.cancel_host_consent();
    wait_until("independent review closed", || {
        rig.poll(Instant::now());
        rig.ctrl.origin_summary().is_none()
    });

    for error in [
        ErrorCode::IoError,
        ErrorCode::Denied,
        ErrorCode::Backpressure,
    ] {
        browse(&mut rig);
        wait_until("browse origin prompt", || {
            rig.poll(Instant::now());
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
                wait_until("guest requested another origin for the same browse", || {
                    rig.poll(Instant::now());
                    rig.ctrl
                        .origin_summary()
                        .is_some_and(|origin| origin.origin == "http://127.0.0.1:8082")
                });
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
            let batch = rig.ctrl.apply_poll_report(
                &mut PluginContext {
                    player: &mut rig.player,
                    store: &mut rig.store,
                    settings: &rig.settings,
                    active_source: &mut rig.active_source,
                    ownership: None,
                },
                report,
                Instant::now(),
            );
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
    let init_sources = serde_json::to_string(&Reply::Ok {
        ok: vec![HostCommand::SetSources {
            sources: vec![SourceDescriptor {
                id: "src".into(),
                name: "Source".into(),
                subtitle: None,
                badge: None,
                icon: None,
                supports_search: false,
                requires_auth: false,
                auth_command_id: None,
                configurable: false,
                removable: false,
            }],
        }],
    })
    .unwrap();
    // Save Browse #1 (`folder_1`)'s dynamic `request_id` without answering yet,
    // answer Browse #2 (`folder_2`) echoing `{{REQ}}`, and replay Browse #1's saved ID on `emit_old`!
    let save_browse_one = format!(
        "{{{{SAVE_REQ}}}}{}",
        init_sources.replace("Source", "Browse One Saved")
    );
    let page_two = serde_json::to_string(&Reply::Ok {
        ok: vec![HostCommand::ProvideSourcePage {
            request_id: Id(999_999_991),
            page: Box::new(SourcePage {
                siblings: Vec::new(),
                revision: None,
                source_id: "src".into(),
                folder_id: Some("folder_2".into()),
                parent_id: None,
                title: "Folder Two".into(),
                entries: vec![SourceEntry {
                    playback_id: None,
                    details: None,
                    id: "v2".into(),
                    name: "Video Two".into(),
                    kind: iris_api::SourceEntryKind::Video,
                    size: None,
                    modified_secs: None,
                    duration: None,
                    subtitle: None,
                    variants: Vec::new(),
                    thumbnail: None,
                    badge: None,
                    description: None,
                    watched_ratio: None,
                    actions: Vec::new(),
                    playable_folder: false,
                }],
                next_page: None,
                authenticated: true,
                auth_hint: None,
                filters: Vec::new(),
                breadcrumbs: Vec::new(),
            }),
        }],
    })
    .unwrap()
    .replace("999999991", "{{REQ}}");
    let stale_page_one = serde_json::to_string(&Reply::Ok {
        ok: vec![HostCommand::ProvideSourcePage {
            request_id: Id(999_999_992),
            page: Box::new(SourcePage {
                siblings: Vec::new(),
                revision: None,
                source_id: "src".into(),
                folder_id: Some("folder_1".into()),
                parent_id: None,
                title: "Stale Folder One".into(),
                entries: Vec::new(),
                next_page: None,
                authenticated: true,
                auth_hint: None,
                filters: Vec::new(),
                breadcrumbs: Vec::new(),
            }),
        }],
    })
    .unwrap()
    .replace("999999992", "{{SAVED_REQ}}");
    let empty_reply = serde_json::to_string(&Reply::Ok::<HostCommand> { ok: Vec::new() }).unwrap();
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
        &[CommandSpec {
            id: "emit_old".into(),
            title: "Emit Stale".into(),
            subtitle: None,
            shortcut_hint: None,
            context_menu: false,
        }],
        &[],
        None,
        &wat,
    );

    let mut rig = AppRig::new("cancel-race");
    rig.install_zip("demo.race", &zip);
    wait_until("source ready", || {
        let _ = rig.poll(Instant::now());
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
        PluginContext {
            player: &mut rig.player,
            store: &mut rig.store,
            settings: &rig.settings,
            active_source: &mut rig.active_source,
            ownership: None,
        },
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
        PluginContext {
            player: &mut rig.player,
            store: &mut rig.store,
            settings: &rig.settings,
            active_source: &mut rig.active_source,
            ownership: None,
        },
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
    let burst_reply = serde_json::to_string(&Reply::Ok {
        ok: vec![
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
        ],
    })
    .unwrap();
    let empty_reply = serde_json::to_string(&Reply::Ok::<HostCommand> { ok: Vec::new() }).unwrap();
    let wat = build_routed_wat(&[(b"fire_old", &burst_reply)], &empty_reply);
    let zip = package_zip(
        "demo.fence",
        &[Capability::ControlPlayback, Capability::MediaEnhance],
        &[CommandSpec {
            id: "fire_old".into(),
            title: "Fire".into(),
            subtitle: None,
            shortcut_hint: None,
            context_menu: false,
        }],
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
    let _ = rig.ctrl.invoke_command(
        PluginContext {
            player: &mut rig.player,
            store: &mut rig.store,
            settings: &rig.settings,
            active_source: &mut rig.active_source,
            ownership: None,
        },
        "demo.fence",
        "fire_old",
        Instant::now(),
    );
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
    let seek_out = rig.ctrl.advance_seek(
        PluginContext {
            player: &mut rig.player,
            store: &mut rig.store,
            settings: &rig.settings,
            active_source: &mut rig.active_source,
            ownership: None,
        },
        Instant::now(),
    );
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
    let ordered_reply = serde_json::to_string(&Reply::Ok {
        ok: vec![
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
        ],
    })
    .unwrap();
    let empty_reply = serde_json::to_string(&Reply::Ok::<HostCommand> { ok: Vec::new() }).unwrap();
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
        &[CommandSpec {
            id: "run_ordr".into(),
            title: "Run Ordered".into(),
            subtitle: None,
            shortcut_hint: None,
            context_menu: false,
        }],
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
    let early_tick = rig.ctrl.maybe_tick(
        PluginContext {
            player: &mut rig.player,
            store: &mut rig.store,
            settings: &rig.settings,
            active_source: &mut rig.active_source,
            ownership: None,
        },
        t0,
    );
    assert!(early_tick.effects.is_empty());
    let _ = rig.ctrl.maybe_tick(
        PluginContext {
            player: &mut rig.player,
            store: &mut rig.store,
            settings: &rig.settings,
            active_source: &mut rig.active_source,
            ownership: None,
        },
        t0 + Duration::from_millis(250),
    );

    let _ = rig.ctrl.invoke_command(
        PluginContext {
            player: &mut rig.player,
            store: &mut rig.store,
            settings: &rig.settings,
            active_source: &mut rig.active_source,
            ownership: None,
        },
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
    let encode = |s: &str| s.bytes().map(|b| format!("\\{b:02x}")).collect::<String>();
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
        begin = encode(begin_json),
        begin_len = begin_json.len(),
        empty = encode(empty_ok),
        empty_ret = (1152_u64 << 32) | empty_ok.len() as u64,
        c1 = encode(&cube1),
        cube_len = cube1.len(),
        wp = encode(write_prefix),
        wp_len = write_prefix.len(),
        wm = encode(write_mid),
        wm_len = write_mid.len(),
        ws = encode(write_suffix),
        ws_len = write_suffix.len(),
        cp = encode(cmd_prefix),
        cp_len = cmd_prefix.len(),
        cs = encode(cmd_suffix),
        cs_len = cmd_suffix.len(),
        clr = encode(clear_json),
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
            CommandSpec {
                id: "mk_lut_1".into(),
                title: "Set LUT".into(),
                subtitle: None,
                shortcut_hint: None,
                context_menu: false,
            },
            CommandSpec {
                id: "clr_lut1".into(),
                title: "Clear LUT".into(),
                subtitle: None,
                shortcut_hint: None,
                context_menu: false,
            },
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
        PluginContext {
            player: &mut rig.player,
            store: &mut rig.store,
            settings: &rig.settings,
            active_source: &mut rig.active_source,
            ownership: None,
        },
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
        PluginContext {
            player: &mut rig.player,
            store: &mut rig.store,
            settings: &rig.settings,
            active_source: &mut rig.active_source,
            ownership: None,
        },
        "demo.lutctrl",
        "mk_lut_1",
        Instant::now(),
    );
    wait_until("lut applied", || {
        let _ = rig.poll(Instant::now());
        rig.player.ops.contains(&RecordedOp::SetLut(true))
    });

    let _ = rig.ctrl.invoke_command(
        PluginContext {
            player: &mut rig.player,
            store: &mut rig.store,
            settings: &rig.settings,
            active_source: &mut rig.active_source,
            ownership: None,
        },
        "demo.lutctrl",
        "clr_lut1",
        Instant::now(),
    );
    wait_until("lut cleared", || {
        let _ = rig.poll(Instant::now());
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
    let empty = serde_json::to_string(&Reply::Ok::<HostCommand> { ok: Vec::new() }).unwrap();
    let req_origin = serde_json::to_string(&Reply::Ok {
        ok: vec![HostCommand::RequestOrigin {
            request_id: Id(1),
            origin: server.url.clone(),
        }],
    })
    .unwrap();
    let resolve_reply = serde_json::to_string(&Reply::Ok {
        ok: vec![HostCommand::ResolveStream {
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
        }],
    })
    .unwrap()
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
        &[CommandSpec {
            id: "auth_org".into(),
            title: "Auth".into(),
            subtitle: None,
            shortcut_hint: None,
            context_menu: false,
        }],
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
        PluginContext {
            player: &mut rig.player,
            store: &mut rig.store,
            settings: &rig.settings,
            active_source: &mut rig.active_source,
            ownership: None,
        },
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
        PluginContext {
            player: &mut rig.player,
            store: &mut rig.store,
            settings: &rig.settings,
            active_source: &mut rig.active_source,
            ownership: None,
        },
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
        PluginContext {
            player: &mut rig.player,
            store: &mut rig.store,
            settings: &rig.settings,
            active_source: &mut rig.active_source,
            ownership: None,
        },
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

    wait_until("dormant source wakes and dispatches ResolveEntry", || {
        let _ = rig.poll(Instant::now());
        rig.ctrl.window().is_ready("demo.lazy_src") && rig.ctrl.pending_intents().is_empty()
    });
}

#[test]
fn dropped_pending_resolve_and_browse_intents_cancel_loading_and_reconcile_source() {
    use super::support::package_zip_with_sources;
    use crate::plugins::{
        PENDING_INTENT_TTL, PendingIntentKind, PluginSourceView, ScopedPendingIntent,
    };

    let empty = serde_json::to_string(&Reply::Ok::<HostCommand> { ok: Vec::new() }).unwrap();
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

    // 1. TTL-expired ResolveUrl emits MediaLoadCancelled + error toast + playback_changed.
    let cur_gen = rig.ctrl.generation();
    rig.ctrl.enqueue_pending_intent(ScopedPendingIntent {
        plugin_id: "demo.drop_pending".into(),
        installation_id: installed.installation_id.clone(),
        content_digest: installed.digest,
        generation: cur_gen,
        kind: PendingIntentKind::ResolveUrl {
            url: "https://example.com/watch/1".into(),
        },
        created_at: now,
    });
    let out_url = rig.poll(now + PENDING_INTENT_TTL);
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

    // 2. TTL-expired BrowseSource clears `ps.loading`, populates `ps.error`, and emits error toast.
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
        created_at: now,
    });
    let out_browse = rig.poll(now + PENDING_INTENT_TTL);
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
    let toggle_out = rig.ctrl.toggle_plugin_enabled(
        PluginContext {
            player: &mut rig.player,
            store: &mut rig.store,
            settings: &rig.settings,
            active_source: &mut rig.active_source,
            ownership: None,
        },
        "demo.drop_pending",
        false,
        now,
    );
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

    let init_sources = serde_json::to_string(&Reply::Ok {
        ok: vec![HostCommand::SetSources {
            sources: vec![SourceDescriptor {
                id: "feed".into(),
                name: "Fresh Feed".into(),
                subtitle: None,
                badge: None,
                icon: None,
                supports_search: true,
                requires_auth: true,
                auth_command_id: Some("do_login".into()),
                configurable: false,
                removable: false,
            }],
        }],
    })
    .unwrap();
    let root_page = serde_json::to_string(&Reply::Ok {
        ok: vec![HostCommand::ProvideSourcePage {
            request_id: Id(999_999_991),
            page: Box::new(SourcePage {
                siblings: Vec::new(),
                revision: None,
                source_id: "feed".into(),
                folder_id: Some("folder_a".into()),
                parent_id: None,
                title: "Folder A".into(),
                entries: vec![SourceEntry {
                    playback_id: None,
                    details: None,
                    id: "vid_a".into(),
                    name: "Video A".into(),
                    kind: iris_api::SourceEntryKind::Video,
                    size: None,
                    modified_secs: None,
                    duration: None,
                    subtitle: None,
                    variants: Vec::new(),
                    thumbnail: None,
                    badge: None,
                    description: None,
                    watched_ratio: None,
                    actions: Vec::new(),
                    playable_folder: false,
                }],
                next_page: None,
                authenticated: true,
                auth_hint: None,
                filters: Vec::new(),
                breadcrumbs: Vec::new(),
            }),
        }],
    })
    .unwrap()
    .replace("999999991", "{{REQ}}");

    let wat = build_routed_wat(&[(b"source_b", &root_page)], &init_sources);
    let zip = package_zip_with_sources(
        "demo.dynmeta",
        &[Capability::MediaSource],
        &[CommandSpec {
            id: "do_login".into(),
            title: "Login".into(),
            subtitle: None,
            shortcut_hint: None,
            context_menu: false,
        }],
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
    wait_until(
        "dynamic source metadata refreshed and folder_a loaded",
        || {
            let _ = rig.poll(Instant::now());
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
    let empty = serde_json::to_string(&Reply::Ok::<HostCommand> { ok: Vec::new() }).unwrap();
    let req_origin = serde_json::to_string(&Reply::Ok {
        ok: vec![HostCommand::RequestOrigin {
            request_id: Id(1),
            origin: server.url.clone(),
        }],
    })
    .unwrap();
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
            CommandSpec {
                id: "auth_org".into(),
                title: "Auth".into(),
                subtitle: None,
                shortcut_hint: None,
                context_menu: false,
            },
            CommandSpec {
                id: "get_grnt".into(),
                title: "Grant".into(),
                subtitle: None,
                shortcut_hint: None,
                context_menu: false,
            },
        ],
        &[],
        None,
        &wat,
    );
    let mut rig = AppRig::new("thumb-binding-fence");
    rig.install_zip("demo.thumb", &zip);
    rig.authorize_loopback_origin("demo.thumb", "auth_org");

    let _ = rig.ctrl.invoke_command(
        PluginContext {
            player: &mut rig.player,
            store: &mut rig.store,
            settings: &rig.settings,
            active_source: &mut rig.active_source,
            ownership: None,
        },
        "demo.thumb",
        "get_grnt",
        Instant::now(),
    );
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
    assert!(cache.needs_widget_fetch(&rig.ctrl, "demo.thumb", &resource, now));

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
        !cache.finish_widget_fetch(&rig.ctrl, &f1.binding, f1.generation, f1.key, res1, now),
        "stale fetch #1 must be rejected after reset + replacement fetch #2"
    );
    assert!(
        cache
            .cached_widget(&rig.ctrl, "demo.thumb", &resource)
            .is_none()
    );

    let res2 = futures::executor::block_on(f2.rx);
    assert!(cache.finish_widget_fetch(&rig.ctrl, &f2.binding, f2.generation, f2.key, res2, now));
    assert_eq!(
        cache.cached_widget(&rig.ctrl, "demo.thumb", &resource),
        Some(&b"PNGDATA".to_vec())
    );
    assert!(!cache.needs_widget_fetch(&rig.ctrl, "demo.thumb", &resource, now));

    // 2. CORE-18: disabling & re-enabling the plugin replaces its Binding (old binding is dead).
    //    Without pruning, `needs_widget_fetch` must recognize the stale binding and return `true`!
    let _ = rig.ctrl.toggle_plugin_enabled(
        PluginContext {
            player: &mut rig.player,
            store: &mut rig.store,
            settings: &rig.settings,
            active_source: &mut rig.active_source,
            ownership: None,
        },
        "demo.thumb",
        false,
        Instant::now(),
    );
    wait_until("thumb plugin disabled", || {
        let _ = rig.poll(Instant::now());
        rig.ctrl
            .list()
            .iter()
            .find(|p| p.id == "demo.thumb")
            .is_some_and(|p| !p.enabled)
    });
    let _ = rig.ctrl.toggle_plugin_enabled(
        PluginContext {
            player: &mut rig.player,
            store: &mut rig.store,
            settings: &rig.settings,
            active_source: &mut rig.active_source,
            ownership: None,
        },
        "demo.thumb",
        true,
        Instant::now(),
    );
    let _ = rig
        .ctrl
        .activate_plugin("demo.thumb", &rig.player, &rig.store);
    wait_until("thumb plugin re-activated with fresh binding", || {
        let _ = rig.poll(Instant::now());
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
    assert!(
        cache
            .cached_widget(&rig.ctrl, "demo.thumb", &resource)
            .is_none()
    );
    assert!(
        cache.needs_widget_fetch(&rig.ctrl, "demo.thumb", &resource, Instant::now()),
        "needs_widget_fetch must return true when cached entry belongs to a dead/replaced binding"
    );
}

#[test]
fn dormant_source_summaries_surface_in_browsable_sources_browse_locations_and_wake_on_browse() {
    use std::io::{Cursor, Write};

    use iris_api::v2::source::SourceEntrySummary;
    use iris_core::vault::CredentialVault;
    use iris_plugin_host::{PluginHost, PluginStatus};

    use crate::plugins::PluginController;
    use crate::sidebar_pages::{BrowseLocation, browse_locations};

    let init_reply = serde_json::to_string(&Reply::Ok {
        ok: vec![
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
        ],
    })
    .unwrap();
    let browse_reply = serde_json::to_string(&Reply::Ok {
        ok: vec![HostCommand::ProvideSourcePage {
            request_id: Id(999_999_991),
            page: Box::new(SourcePage {
                siblings: Vec::new(),
                revision: None,
                source_id: "6pan".into(),
                folder_id: None,
                parent_id: None,
                title: "6盘".into(),
                entries: vec![SourceEntry {
                    playback_id: None,
                    details: None,
                    id: "/movie.mp4".into(),
                    name: "movie.mp4".into(),
                    kind: iris_api::SourceEntryKind::Video,
                    size: None,
                    modified_secs: None,
                    duration: None,
                    subtitle: None,
                    variants: Vec::new(),
                    thumbnail: None,
                    badge: None,
                    description: None,
                    watched_ratio: None,
                    actions: Vec::new(),
                    playable_folder: false,
                }],
                next_page: None,
                authenticated: true,
                auth_hint: None,
                filters: Vec::new(),
                breadcrumbs: Vec::new(),
            }),
        }],
    })
    .unwrap()
    .replace("999999991", "{{REQ}}");
    let clear_sources_reply = serde_json::to_string(&Reply::Ok {
        ok: vec![HostCommand::SetSources {
            sources: Vec::new(),
        }],
    })
    .unwrap();

    let wat = build_routed_wat(
        &[
            (b"source_b", &browse_reply),
            (b"clear_sr", &clear_sources_reply),
        ],
        &init_reply,
    );
    let wasm = wat::parse_str(&wat).expect("valid WAT");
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
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let opts = zip::write::SimpleFileOptions::default();
    zip.start_file("plugin.json", opts).unwrap();
    zip.write_all(&serde_json::to_vec(&manifest).unwrap())
        .unwrap();
    zip.start_file("plugin.wasm", opts).unwrap();
    zip.write_all(&wasm).unwrap();
    let pkg_bytes = zip.finish().unwrap().into_inner();

    let dir = super::support::TempDir::new("dormant-webdav-summaries");
    // Session 1: install and activate so `PublishSourceSummaries` persists to disk.
    {
        let host =
            PluginHost::open_in(&dir.0, CredentialVault::in_memory(), &[], false).expect("host 1");
        let (mut ctrl, _wake) =
            PluginController::open_window(host, &[], "graphite", Instant::now());
        let mut player = super::support::FakePlayer::default();
        let mut store = iris_core::store::Store::load_from_dir(&dir.0);
        let settings = iris_core::settings::Settings::default();
        let mut active_source = ActiveSource::Local;

        let pkg_path = dir.0.join("demo.dav_dormant.irisplugin");
        std::fs::write(&pkg_path, &pkg_bytes).unwrap();
        let _ = ctrl.review_package_path(pkg_path);
        wait_until("review summary ready", || {
            let _ = ctrl.poll(
                PluginContext {
                    player: &mut player,
                    store: &mut store,
                    settings: &settings,
                    active_source: &mut active_source,
                    ownership: None,
                },
                Instant::now(),
            );
            ctrl.review_summary().is_some()
        });
        let _ = ctrl.approve_host_consent();
        wait_until("installed dormant", || {
            let _ = ctrl.poll(
                PluginContext {
                    player: &mut player,
                    store: &mut store,
                    settings: &settings,
                    active_source: &mut active_source,
                    ownership: None,
                },
                Instant::now(),
            );
            ctrl.list().iter().any(|p| p.id == "demo.dav_dormant")
        });
        ctrl.activate_plugin("demo.dav_dormant", &player, &store)
            .unwrap();
        wait_until("live sources and summaries persisted", || {
            let _ = ctrl.poll(
                PluginContext {
                    player: &mut player,
                    store: &mut store,
                    settings: &settings,
                    active_source: &mut active_source,
                    ownership: None,
                },
                Instant::now(),
            );
            !ctrl.window().media_sources().is_empty()
                && !ctrl.window().source_summaries().is_empty()
        });
        ctrl.shutdown();
    }

    // Session 2 (restart): `demo.dav_dormant` starts Dormant with 0 Wasm instantiations.
    let host2 =
        PluginHost::open_in(&dir.0, CredentialVault::in_memory(), &[], false).expect("host 2");
    let (mut ctrl2, _wake2) = PluginController::open_window(host2, &[], "graphite", Instant::now());
    let mut player2 = super::support::FakePlayer::default();
    let mut store2 = iris_core::store::Store::load_from_dir(&dir.0);
    let settings2 = iris_core::settings::Settings::default();
    let mut active_source2 = ActiveSource::Local;
    wait_until("dormant plugin discovered with persisted summaries", || {
        let _ = ctrl2.poll(
            PluginContext {
                player: &mut player2,
                store: &mut store2,
                settings: &settings2,
                active_source: &mut active_source2,
                ownership: None,
            },
            Instant::now(),
        );
        ctrl2
            .list()
            .iter()
            .any(|p| p.id == "demo.dav_dormant" && p.status == PluginStatus::Dormant)
            && !ctrl2.window().source_summaries().is_empty()
    });

    assert_eq!(ctrl2.telemetry().wasm_instantiations, 0);
    assert!(
        ctrl2
            .window()
            .media_sources()
            .iter()
            .all(|(pid, _, _)| *pid != "demo.dav_dormant"),
        "dormant plugin with dynamic servers has no live media_sources before wake"
    );

    // Unified browsable catalog surfaces the dormant summary immediately as a standalone location.
    let browsable = ctrl2.browsable_media_sources();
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
    let (started, _) = ctrl2.browse_source(
        &mut active_source2,
        SourceBrowseParams {
            plugin_id: "demo.dav_dormant",
            source_id: "6pan",
            folder_id: None,
            page: None,
            query: None,
        },
        Instant::now(),
    );
    assert!(started);
    wait_until("dormant plugin woke and delivered browse page", || {
        let _ = ctrl2.poll(
            PluginContext {
                player: &mut player2,
                store: &mut store2,
                settings: &settings2,
                active_source: &mut active_source2,
                ownership: None,
            },
            Instant::now(),
        );
        matches!(
            &active_source2,
            ActiveSource::Plugin(ps)
                if ps.plugin_id == "demo.dav_dormant"
                    && ps.source_id == "6pan"
                    && !ps.loading
                    && ps.has_loaded
        )
    });
    assert!(ctrl2.telemetry().wasm_instantiations >= 1);

    // Once awake, live `SourceDescriptor` replaces the dormant summary without duplication.
    let live_browsable = ctrl2.browsable_media_sources();
    let dav_live: Vec<_> = live_browsable
        .iter()
        .filter(|s| s.plugin_id == "demo.dav_dormant")
        .collect();
    assert_eq!(dav_live.len(), 1);
    assert_eq!(dav_live[0].id, "6pan");
    assert_eq!(dav_live[0].subtitle, Some("https://dav.example/6pan"));
    assert_eq!(
        ctrl2
            .source_entries("6pan")
            .map(|e| e.name.as_str())
            .collect::<Vec<_>>(),
        vec!["movie.mp4"]
    );

    // Live `SetSources { sources: [] }` becomes the single source of truth once published,
    // hiding stale persisted `source_summaries` even if the plugin has not re-published summaries.
    let _ = ctrl2.invoke_command(
        PluginContext {
            player: &mut player2,
            store: &mut store2,
            settings: &settings2,
            active_source: &mut active_source2,
            ownership: None,
        },
        "demo.dav_dormant",
        "clear_sr",
        Instant::now(),
    );
    wait_until("live empty SetSources hides stale summaries", || {
        let _ = ctrl2.poll(
            PluginContext {
                player: &mut player2,
                store: &mut store2,
                settings: &settings2,
                active_source: &mut active_source2,
                ownership: None,
            },
            Instant::now(),
        );
        ctrl2
            .window()
            .media_sources()
            .iter()
            .all(|(pid, _, _)| *pid != "demo.dav_dormant")
    });
    assert!(
        ctrl2
            .window()
            .source_summaries()
            .iter()
            .any(|(pid, _, entries)| *pid == "demo.dav_dormant" && !entries.is_empty()),
        "stale persisted summaries are still present in store"
    );
    let after_clear = ctrl2.browsable_media_sources();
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

    ctrl2.shutdown();
}

#[test]
fn workbench_replies_and_continuations_belong_to_the_issuing_visit() {
    let pid = "demo.visit";
    let descriptor = SourceDescriptor {
        id: "src".into(),
        name: "Movies".into(),
        ..Default::default()
    };
    let opened = serde_json::to_string(&Reply::Ok {
        ok: vec![HostCommand::SetSources {
            sources: vec![descriptor.clone()],
        }],
    })
    .unwrap();
    let page = |folder: &str, entry: &str, next: Option<&str>| {
        let value = serde_json::json!({"source_id":"src","folder_id":folder,"title":folder,
            "entries":[{"id":entry,"name":entry,"kind":"video"}],"next_page":next});
        serde_json::to_string(&Reply::Ok {
            ok: vec![HostCommand::ProvideSourcePage {
                request_id: Id(999_999_991),
                page: Box::new(serde_json::from_value(value).unwrap()),
            }],
        })
        .unwrap()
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
    wait_until("both visits received their own initial pages", || {
        rig.poll(Instant::now());
        ids(&rig, a) == ["a1"] && ids(&rig, b) == ["b1"]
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
    wait_until("inactive tab paginated using its original view", || {
        rig.poll(Instant::now());
        ids(&rig, a) == ["a1", "a2"]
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
    let matched_reply = serde_json::to_string(&iris_api::v2::Reply::Ok {
        ok: vec![iris_api::v2::HostCommand::SetStatuses {
            badges: vec![iris_api::StatusBadge {
                id: "pos".into(),
                text: "matched-15.5".into(),
                tooltip: None,
                accent: false,
                color: None,
                action_id: None,
            }],
        }],
    })
    .unwrap();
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
    let _ = rig.ctrl.announce_media_if_loaded(
        PluginContext {
            player: &mut rig.player,
            store: &mut rig.store,
            settings: &rig.settings,
            active_source: &mut rig.active_source,
            ownership: None,
        },
        now,
    );

    // Seek while paused to 15.5s (no StateChanged, no Tick) before activating the plugin.
    rig.player.state.time_pos = 15.5;
    let _ = rig.ctrl.broadcast_seeked(
        PluginContext {
            player: &mut rig.player,
            store: &mut rig.store,
            settings: &rig.settings,
            active_source: &mut rig.active_source,
            ownership: None,
        },
        15.5,
        now,
    );

    // Now activate the dormant plugin; WindowOpened must carry the post-seek 15.5s position.
    rig.ctrl
        .activate_plugin(pid, &rig.player, &rig.store)
        .unwrap();
    wait_until("newly activated plugin observed post-seek snapshot", || {
        rig.poll(Instant::now());
        rig.ctrl
            .window()
            .status_badges()
            .into_iter()
            .any(|(owner, item)| owner == pid && item.text == "matched-15.5")
    });
}
