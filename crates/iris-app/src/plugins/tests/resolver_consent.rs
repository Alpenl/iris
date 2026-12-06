//! URL resolver, consent expiry, timeline enhancement and thumbnail/view-timer primitive tests.

use std::time::{Duration, Instant};

use futures::{FutureExt, executor::block_on};
use iris_api::v2::{
    Capability, Generation, HostCommand, Id, Reply,
    enhance::{Chapter as ApiChapter, HeatRange, SkipRange},
    source::ResolvedMedia,
    stream::{RemoteResource, StreamSource, StreamSpec},
};
use iris_api::{CommandSpec, SourceEntryKind, UiThemeSpec};
use iris_plugin_host::{REMOTE_THUMB_LEASE_BYTES, REMOTE_THUMB_SCRATCH_BYTES};

use super::support::{
    AppRig, LoopbackMediaServer, RecordedOp, build_routed_wat, package_zip, wait_until,
};
use crate::plugins::{
    MAX_REMOTE_THUMB_CONCURRENT, OpenUrlOutcome, PluginContext, PluginSideEffect,
    QUOTA_RETRY_COOLDOWN, REVIEW_EXPIRY, SOURCE_TIMEOUT, ThumbnailCache, can_seek_skip_range,
    run_view_timer,
};

#[test]
fn url_resolver_validates_inputs_ambiguity_and_enforces_private_identity() {
    let server = LoopbackMediaServer::start(b"RESOLVERVIDEO".to_vec());
    let req_origin = serde_json::to_string(&Reply::Ok {
        ok: vec![HostCommand::RequestOrigin {
            request_id: Id(1),
            origin: server.url.clone(),
        }],
    })
    .unwrap();
    let resolve_url_reply = serde_json::to_string(&Reply::Ok {
        ok: vec![HostCommand::ResolveStream {
            request_id: Id(999_999_991),
            media: Box::new(ResolvedMedia {
                stream: StreamSpec {
                    source_id: None,
                    entry_id: None,
                    title: Some("Resolved Private".into()),
                    kind: Some(SourceEntryKind::Video),
                    is_live: false,
                    source: StreamSource::DirectHttp {
                        primary: RemoteResource {
                            url: format!("{}/clip.mp4", server.url),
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
    let empty_reply = serde_json::to_string(&Reply::Ok::<HostCommand> { ok: Vec::new() }).unwrap();

    let wat = build_routed_wat(
        &[
            (b"auth_org", &req_origin),
            (b"olve_url", &resolve_url_reply),
        ],
        &empty_reply,
    );
    let zip_a = package_zip(
        "demo.resa",
        &[
            Capability::UrlResolver,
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
        &["https://video.example/*"],
        None,
        &wat,
    );
    let zip_b = package_zip(
        "demo.resb",
        &[Capability::UrlResolver],
        &[],
        &["https://video.example/*"],
        None,
        &wat,
    );

    let mut rig = AppRig::new("url-resolver", Vec::new());
    rig.install_zip("demo.resa", &zip_a);
    rig.install_zip("demo.resb", &zip_b);

    // Ambiguous auto match (>1 plugins) fails cleanly.
    let (ambig, _) = rig.ctrl.open_user_url(
        PluginContext {
            player: &mut rig.player,
            store: &mut rig.store,
            settings: &rig.settings,
            active_source: &mut rig.active_source,
        },
        "https://video.example/watch/1",
        "auto",
        Instant::now(),
    );
    assert!(matches!(ambig, OpenUrlOutcome::ValidationError(msg) if msg.contains("多个插件")));

    // Embedded credentials in URL are rejected before reaching the plugin.
    let (creds, _) = rig.ctrl.open_user_url(
        PluginContext {
            player: &mut rig.player,
            store: &mut rig.store,
            settings: &rig.settings,
            active_source: &mut rig.active_source,
        },
        "https://user:secret@video.example/watch/1",
        "demo.resa",
        Instant::now(),
    );
    assert!(matches!(creds, OpenUrlOutcome::ValidationError(msg) if msg.contains("账号密码")));

    // Explicit `"direct"` bypasses resolvers.
    let (direct, _) = rig.ctrl.open_user_url(
        PluginContext {
            player: &mut rig.player,
            store: &mut rig.store,
            settings: &rig.settings,
            active_source: &mut rig.active_source,
        },
        "https://cdn.example/raw.mp4",
        "direct",
        Instant::now(),
    );
    assert_eq!(
        direct,
        OpenUrlOutcome::OpenDirect {
            url: "https://cdn.example/raw.mp4".into()
        }
    );

    // Authorize loopback origin on `demo.resa`, then resolve explicitly -> private identity!
    rig.authorize_loopback_origin("demo.resa", "auth_org");

    let (resolved, _) = rig.ctrl.open_user_url(
        PluginContext {
            player: &mut rig.player,
            store: &mut rig.store,
            settings: &rig.settings,
            active_source: &mut rig.active_source,
        },
        "https://video.example/watch/42",
        "demo.resa",
        Instant::now(),
    );
    assert_eq!(resolved, OpenUrlOutcome::ResolvedByPlugin);
    wait_until("private url stream opened", || {
        let _ = rig.poll(Instant::now());
        rig.player.ops.contains(&RecordedOp::SetPrivate(true))
    });
    assert!(!rig.player.share_identity);
}

#[test]
fn consent_expiry_and_timeline_enhancement_failure_and_revocation_chains() {
    let timeline_reply = serde_json::to_string(&Reply::Ok {
        ok: vec![HostCommand::SetTimelineMeta {
            media: Id(0),
            generation: Generation::default(),
            chapters: vec![ApiChapter {
                start_ms: 5_000.into(),
                title: "OP".into(),
            }],
            heat: vec![HeatRange {
                start_ms: 0.into(),
                end_ms: 10_000.into(),
                intensity: 80,
            }],
            skip: vec![SkipRange {
                start_ms: 5_000.into(),
                end_ms: 15_000.into(),
                label: "片头".into(),
            }],
        }],
    })
    .unwrap();
    let empty_reply = serde_json::to_string(&Reply::Ok::<HostCommand> { ok: Vec::new() }).unwrap();
    let wat = build_routed_wat(&[(b"set_time", &timeline_reply)], &empty_reply);
    let zip = package_zip(
        "demo.enhance",
        &[Capability::MediaEnhance, Capability::UiTheme],
        &[CommandSpec {
            id: "set_time".into(),
            title: "章节".into(),
            subtitle: None,
            shortcut_hint: None,
            context_menu: false,
        }],
        &[],
        Some(UiThemeSpec {
            name: Some("Custom".into()),
            accent: Some("#FF5B1F".into()),
            ..Default::default()
        }),
        &wat,
    );

    let mut rig = AppRig::new("enhance-consent", Vec::new());

    // Non-`.irisplugin` extension rejected immediately.
    let bad_ext = rig.ctrl.review_package_path(rig.dir.0.join("bad.zip"));
    assert!(bad_ext.effects.iter().any(|e| matches!(
        e,
        PluginSideEffect::ShowToast { message, .. } if message.contains(".irisplugin")
    )));

    // Start package review and verify 300s `REVIEW_EXPIRY` auto-dismisses without user action!
    let pkg_path = rig.dir.0.join("demo.enhance.irisplugin");
    std::fs::write(&pkg_path, &zip).unwrap();
    let t0 = Instant::now();
    let _ = rig.ctrl.review_package_path(pkg_path);
    wait_until("review arrives", || {
        let _ = rig.poll(t0);
        rig.ctrl.review_summary().is_some()
    });
    let expired_out = rig.ctrl.reconcile_lifetimes(
        PluginContext {
            player: &mut rig.player,
            store: &mut rig.store,
            settings: &rig.settings,
            active_source: &mut rig.active_source,
        },
        t0 + REVIEW_EXPIRY,
    );
    assert!(expired_out.domain.consent_changed);
    assert!(!rig.ctrl.has_host_consent());

    // Now install cleanly and test `SetTimelineMeta` failure -> no leak, then success -> revocation!
    rig.install_zip("demo.enhance", &zip);
    rig.player.fail_timeline = true;
    let _ = rig.ctrl.invoke_command(
        PluginContext {
            player: &mut rig.player,
            store: &mut rig.store,
            settings: &rig.settings,
            active_source: &mut rig.active_source,
        },
        "demo.enhance",
        "set_time",
        Instant::now(),
    );
    let mut saw_timeline_err = false;
    wait_until("failed timeline surfaces toast", || {
        let batch = rig.poll(Instant::now());
        saw_timeline_err |= batch.effects.iter().any(|e| {
            matches!(e, PluginSideEffect::ShowToast { message, .. } if message.contains("插件操作未完成"))
        });
        saw_timeline_err
    });
    assert!(rig.ctrl.timeline_ranges().is_none());

    rig.player.fail_timeline = false;
    let _ = rig.ctrl.invoke_command(
        PluginContext {
            player: &mut rig.player,
            store: &mut rig.store,
            settings: &rig.settings,
            active_source: &mut rig.active_source,
        },
        "demo.enhance",
        "set_time",
        Instant::now(),
    );
    wait_until("timeline ranges committed", || {
        let _ = rig.poll(Instant::now());
        rig.ctrl.timeline_ranges().is_some()
    });
    let cur_gen = rig.ctrl.generation();
    assert!(can_seek_skip_range(cur_gen, cur_gen, true));
    assert!(!can_seek_skip_range(
        cur_gen,
        Generation {
            media: Id(cur_gen.media.0 + 1),
            ..cur_gen
        },
        true
    ));

    // `reset_theme_plugins_and_modals` disables `UiTheme` plugin -> next reconcile revokes tracks & flushes timeline!
    let (disabled_theme_ids, _) = rig.ctrl.reset_theme_plugins_and_modals(
        &mut rig.player,
        &mut rig.store,
        &mut rig.settings,
        &mut rig.active_source,
        Instant::now(),
    );
    assert_eq!(disabled_theme_ids, vec!["demo.enhance".to_owned()]);
    let mut timeline_reconciled = false;
    wait_until("dead enhancement binding reconciled", || {
        let batch = rig.poll(Instant::now());
        timeline_reconciled |= batch.domain.timeline_changed;
        timeline_reconciled && rig.ctrl.timeline_ranges().is_none()
    });
    assert!(rig.player.ops.contains(&RecordedOp::FlushDeferred));
    assert!(
        rig.player
            .ops
            .iter()
            .any(|op| matches!(op, RecordedOp::RevokeTracks(_)))
    );

    // Official `iris.*` uninstall guard blocks deletion cleanly.
    let (blocked, guard_out) = rig.ctrl.uninstall_plugin(
        PluginContext {
            player: &mut rig.player,
            store: &mut rig.store,
            settings: &rig.settings,
            active_source: &mut rig.active_source,
        },
        "iris.guides",
        false,
        Instant::now(),
    );
    assert!(blocked);
    assert!(guard_out.effects.iter().any(|e| matches!(
        e,
        PluginSideEffect::ShowToast { message, .. } if message.contains("官方内置插件")
    )));
}

#[test]
fn thumbnail_cache_and_view_timer_primitives_enforce_bounds_and_drop_safety() {
    assert_eq!(REMOTE_THUMB_SCRATCH_BYTES, 4 << 20);
    assert_eq!(REMOTE_THUMB_LEASE_BYTES, 128 << 10);

    let now = Instant::now();
    let mut cache: ThumbnailCache<u32> = ThumbnailCache::default();
    let key = ("src".to_owned(), "item".to_owned());
    assert!(cache.can_start(&key, now));
    cache.record_cooldown(key.clone(), now);
    assert!(!cache.can_start(&key, now));
    assert!(cache.can_start(&key, now + QUOTA_RETRY_COOLDOWN));
    assert_eq!(MAX_REMOTE_THUMB_CONCURRENT, 3);
    assert_eq!(SOURCE_TIMEOUT, Duration::from_secs(30));

    let ticks = std::cell::Cell::new(0usize);
    block_on(run_view_timer(
        || std::future::ready(()),
        || {
            let next = ticks.get() + 1;
            ticks.set(next);
            next < 605
        },
    ));
    assert_eq!(ticks.get(), 605);

    let dropped_ticks = std::cell::Cell::new(0usize);
    let fut = run_view_timer(std::future::pending::<()>, || {
        dropped_ticks.set(dropped_ticks.get() + 1);
        true
    });
    assert!(fut.now_or_never().is_none());
    assert_eq!(dropped_ticks.get(), 0);
}
