//! URL resolver, consent expiry, timeline enhancement and thumbnail/view-timer primitive tests.

use crate::test_support::{command_reply, command_spec};
use std::time::{Duration, Instant};

use futures::{FutureExt, executor::block_on};
use iris_api::v2::{
    Capability, Generation, HostCommand, Id,
    enhance::{Chapter as ApiChapter, HeatRange, SkipRange},
    source::ResolvedMedia,
    stream::{RemoteResource, StreamSource, StreamSpec},
};
use iris_api::{SourceEntryKind, UiThemeSpec};
use iris_plugin_host::{REMOTE_THUMB_LEASE_BYTES, REMOTE_THUMB_SCRATCH_BYTES};

use super::{AppRig, LoopbackMediaServer, RecordedOp, build_routed_wat, package_zip, wait_until};
use crate::plugins::{
    MAX_REMOTE_THUMB_CONCURRENT, OpenUrlOutcome, PluginSideEffect, QUOTA_RETRY_COOLDOWN,
    REVIEW_EXPIRY, SOURCE_TIMEOUT, ThumbnailCache, can_seek_skip_range, run_view_timer,
};

#[test]
fn url_resolver_validates_inputs_ambiguity_and_enforces_private_identity() {
    let server = LoopbackMediaServer::start(b"RESOLVERVIDEO".to_vec());
    let req_origin = command_reply(vec![HostCommand::RequestOrigin {
        request_id: Id(1),
        origin: server.url.clone(),
    }]);
    let resolve_url_reply = command_reply(vec![HostCommand::ResolveStream {
        request_id: Id(999_999_991),
        media: Box::new(ResolvedMedia {
            details: None,
            playlist_index: None,
            default_start: None,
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
                variants: vec![iris_api::StreamVariant {
                    id: "hd".into(),
                    label: "HD".into(),
                }],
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
    let empty_reply = command_reply(Vec::new());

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
        &[command_spec("auth_org", "Auth")],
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

    let mut rig = AppRig::new("url-resolver");
    rig.install_zip("demo.resa", &zip_a);
    rig.install_zip("demo.resb", &zip_b);

    // Ambiguous auto match (>1 plugins) fails cleanly.
    let (ambig, _) = rig.ctrl.open_user_url(
        test_context!(rig),
        "https://video.example/watch/1",
        "auto",
        Instant::now(),
    );
    assert!(matches!(ambig, OpenUrlOutcome::ValidationError(msg) if msg.contains("多个插件")));

    // Embedded credentials in URL are rejected before reaching the plugin.
    let (creds, _) = rig.ctrl.open_user_url(
        test_context!(rig),
        "https://user:secret@video.example/watch/1",
        "demo.resa",
        Instant::now(),
    );
    assert!(matches!(creds, OpenUrlOutcome::ValidationError(msg) if msg.contains("账号密码")));

    // Explicit `"direct"` bypasses resolvers.
    let (direct, _) = rig.ctrl.open_user_url(
        test_context!(rig),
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

    // Declining a plaintext origin must not preserve its credential switch for another request.
    rig.ctrl
        .invoke_command(test_context!(rig), "demo.resa", "auth_org", Instant::now());
    rig.poll_until("plaintext origin", |r| r.ctrl.origin_summary().is_some());
    let origin = rig.ctrl.origin_summary().unwrap();
    let id = origin.id;
    assert!(origin.plaintext);
    assert!(!rig.ctrl.insecure_auth());
    assert!(!rig.ctrl.toggle_insecure_auth(Id(id.0.wrapping_add(1))));
    assert!(rig.ctrl.toggle_insecure_auth(id));
    assert!(rig.ctrl.insecure_auth());
    rig.ctrl.cancel_host_consent();
    assert!(!rig.ctrl.insecure_auth());
    assert!(!rig.ctrl.toggle_insecure_auth(id));

    // Authorize loopback origin on `demo.resa`, then resolve explicitly -> private identity!
    rig.authorize_loopback_origin("demo.resa", "auth_org");

    let (resolved, _) = rig.ctrl.open_user_url(
        test_context!(rig),
        "https://video.example/watch/42",
        "demo.resa",
        Instant::now(),
    );
    assert_eq!(resolved, OpenUrlOutcome::ResolvedByPlugin);
    rig.poll_until("private url stream opened", |rig| {
        rig.player.ops.contains(&RecordedOp::SetPrivate(true))
    });
    assert!(!rig.player.share_identity);
    assert!(rig.confirm_loaded());
    assert_eq!(rig.ctrl.active_stream_meta().unwrap().variants.len(), 1);
    assert!(rig.ctrl.switchable_stream(&rig.player).is_none());
}

#[test]
fn consent_expiry_and_timeline_enhancement_failure_and_revocation_chains() {
    let timeline_reply = command_reply(vec![HostCommand::SetTimelineMeta {
        activity: Vec::new(),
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
    }]);
    let empty_reply = command_reply(Vec::new());
    let wat = build_routed_wat(&[(b"set_time", &timeline_reply)], &empty_reply);
    let zip = package_zip(
        "demo.enhance",
        &[Capability::MediaEnhance, Capability::UiTheme],
        &[command_spec("set_time", "章节")],
        &[],
        Some(UiThemeSpec {
            name: Some("Custom".into()),
            accent: Some("#FF5B1F".into()),
            ..Default::default()
        }),
        &wat,
    );

    let mut rig = AppRig::new("enhance-consent");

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
    let expired_out = rig
        .ctrl
        .reconcile_lifetimes(&mut test_context!(rig), t0 + REVIEW_EXPIRY);
    assert!(expired_out.domain.consent_changed);
    assert!(!rig.ctrl.has_host_consent());

    // Now install cleanly and test `SetTimelineMeta` failure -> no leak, then success -> revocation!
    rig.install_zip("demo.enhance", &zip);
    rig.player.fail_timeline = true;
    let _ = rig.ctrl.invoke_command(
        test_context!(rig),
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
        test_context!(rig),
        "demo.enhance",
        "set_time",
        Instant::now(),
    );
    rig.poll_until("timeline ranges committed", |rig| {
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
    let (blocked, guard_out) =
        rig.ctrl
            .uninstall_plugin(test_context!(rig), "iris.guides", false, Instant::now());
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

#[test]
fn reset_appearance_clears_overlays_and_disables_opaque_cover_while_keeping_benign_guide() {
    use iris_api::{Color, OverlayNode};

    let empty_reply = command_reply(Vec::new());
    let opaque_reply = command_reply(vec![HostCommand::SetOverlay {
        nodes: vec![OverlayNode::Box {
            x: 0.0,
            y: 0.0,
            w: 0.95,
            h: 0.95,
            fill: Some(Color::Dark),
            border: None,
            border_width: 0.0,
            radius: 0.0,
            opacity: 0.95,
        }],
    }]);
    let guide_reply = command_reply(vec![HostCommand::SetOverlay {
        nodes: vec![OverlayNode::Grid {
            cols: 3,
            rows: 3,
            color: Color::White,
            opacity: 0.8,
        }],
    }]);

    let opaque_wat = build_routed_wat(&[(b"cover_on", &opaque_reply)], &empty_reply);
    let guide_wat = build_routed_wat(&[(b"guide_on", &guide_reply)], &empty_reply);
    let opaque_zip = package_zip(
        "demo.opaque",
        &[Capability::UiOverlay],
        &[command_spec("cover_on", "Cover")],
        &[],
        None,
        &opaque_wat,
    );
    let guide_zip = package_zip(
        "demo.guide",
        &[Capability::UiOverlay],
        &[command_spec("guide_on", "Guide")],
        &[],
        None,
        &guide_wat,
    );

    let mut rig = AppRig::new("reset-opaque-escape");
    rig.install_zip("demo.opaque", &opaque_zip);
    rig.install_zip("demo.guide", &guide_zip);

    for (pid, cmd) in [("demo.opaque", "cover_on"), ("demo.guide", "guide_on")] {
        let _ = rig
            .ctrl
            .invoke_command(test_context!(rig), pid, cmd, Instant::now());
    }
    rig.poll_until("both overlays published", |rig| {
        rig.ctrl.window().overlay_nodes().count() == 2
    });

    let (disabled_ids, reset_out) = rig.ctrl.reset_theme_plugins_and_modals(
        &mut rig.player,
        &mut rig.store,
        &mut rig.settings,
        &mut rig.active_source,
        Instant::now(),
    );
    assert!(reset_out.domain.overlay_changed);
    assert_eq!(rig.ctrl.window().overlay_nodes().count(), 0);
    // Only the hijacking opaque cover plugin is disabled; benign guide stays enabled!
    assert_eq!(disabled_ids, vec!["demo.opaque".to_owned()]);
    assert!(
        rig.settings
            .disabled_plugins
            .iter()
            .any(|d| d == "demo.opaque")
    );
    assert!(
        !rig.settings
            .disabled_plugins
            .iter()
            .any(|d| d == "demo.guide")
    );
    rig.poll_until(
        "opaque plugin disabled while guide remains enabled",
        |rig| {
            rig.ctrl
                .list()
                .iter()
                .find(|p| p.id == "demo.opaque")
                .is_some_and(|p| !p.enabled)
                && rig
                    .ctrl
                    .list()
                    .iter()
                    .find(|p| p.id == "demo.guide")
                    .is_some_and(|p| p.enabled)
        },
    );
}

#[test]
fn p2_state_changed_dedup_source_ownership_and_fresh_stream_variants() {
    use iris_api::StreamVariant;
    use iris_api::v2::source::{PlaybackSnapshot, PlaylistEntry, SourceDescriptor};

    use crate::plugins::dispatch::{
        owned_queue_entries, owns_media_source, state_changed_meaningfully,
    };
    use crate::plugins::sources::prefer_fresh_stream_variants;

    // 1. StateChanged dedup ignores position & cache_duration ticks, fires on real state diffs.
    let base = PlaybackSnapshot {
        position: 10.0,
        cache_duration: 5.0,
        volume: 80.0,
        ..PlaybackSnapshot::default()
    };
    let mut only_pos_tick = base.clone();
    only_pos_tick.position = 12.5;
    only_pos_tick.cache_duration = 14.0;
    assert!(!state_changed_meaningfully(&base, &only_pos_tick));

    let mut volume_changed = only_pos_tick.clone();
    volume_changed.volume = 120.0;
    assert!(state_changed_meaningfully(&base, &volume_changed));

    let mut aspect_changed = base.clone();
    aspect_changed.aspect = Some("ratio16x9".into());
    assert!(state_changed_meaningfully(&base, &aspect_changed));

    // 2. OpenSourceEntry / QueueAdd caller-source ownership is strictly fail-closed.
    let owned_desc = SourceDescriptor {
        id: "main".into(),
        name: "Main".into(),
        ..SourceDescriptor::default()
    };
    let other_desc = SourceDescriptor {
        id: "secret".into(),
        name: "Secret".into(),
        ..SourceDescriptor::default()
    };
    let sources = vec![
        ("plugin.a", "Plugin A", &owned_desc),
        ("plugin.b", "Plugin B", &other_desc),
    ];
    assert!(owns_media_source(&sources, "plugin.a", "main"));
    assert!(!owns_media_source(&sources, "plugin.a", "secret"));

    let ok_items = owned_queue_entries(
        &sources,
        "plugin.a",
        vec![PlaylistEntry {
            details: None,
            variants: Vec::new(),
            source_id: "main".into(),
            entry_id: "ep1".into(),
            title: "EP 1".into(),
            kind: Some(SourceEntryKind::Video),
            duration: None,
            subtitle: None,
        }],
    );
    assert_eq!(ok_items.as_ref().map(Vec::len), Some(1));
    // Mixed list containing a foreign source_id fails closed completely.
    let cross_plugin = owned_queue_entries(
        &sources,
        "plugin.a",
        vec![
            PlaylistEntry {
                details: None,
                variants: Vec::new(),
                source_id: "main".into(),
                entry_id: "ep1".into(),
                title: "EP 1".into(),
                kind: None,
                duration: None,
                subtitle: None,
            },
            PlaylistEntry {
                details: None,
                variants: Vec::new(),
                source_id: "secret".into(),
                entry_id: "steal".into(),
                title: "Stolen".into(),
                kind: None,
                duration: None,
                subtitle: None,
            },
        ],
    );
    assert!(cross_plugin.is_none());
    let mut unavailable: PlaylistEntry = serde_json::from_value(serde_json::json!({
        "source_id":"main","entry_id":"ep2","title":"Unavailable"
    }))
    .unwrap();
    unavailable.details = Some(iris_api::v2::source::MediaDetails {
        unavailable_reason: Some("removed".into()),
        ..Default::default()
    });
    assert!(owned_queue_entries(&sources, "plugin.a", vec![unavailable]).is_none());

    // 3. Fresh stream_variants take precedence over stale browse-page entry_variants.
    let fresh = vec![StreamVariant {
        id: "4k".into(),
        label: "4K HDR".into(),
    }];
    let stale = vec![StreamVariant {
        id: "720p".into(),
        label: "720p".into(),
    }];
    assert_eq!(
        prefer_fresh_stream_variants(fresh.clone(), stale.clone()),
        fresh
    );
    assert_eq!(
        prefer_fresh_stream_variants(Vec::new(), stale.clone()),
        stale
    );
}

#[test]
fn on_installed_for_unrelated_plugin_or_digest_preserves_active_review() {
    use iris_core::locale::UiLocale;
    use iris_plugin_host::ReviewSummary;

    use crate::plugins::consent::HostConsentState;
    use crate::plugins::modal::PluginModalState;

    let mut rig = AppRig::new("consent-digest-match");
    let pkg_b = package_zip(
        "demo.review_b",
        &[],
        &[],
        &[],
        None,
        &build_routed_wat(&[], r#"{"ok":[]}"#),
    );
    let pkg_path = rig.dir.0.join("demo.review_b.irisplugin");
    std::fs::write(&pkg_path, &pkg_b).unwrap();
    let _ = rig.ctrl.review_package_path(pkg_path);
    rig.poll_until("review_b opens", |rig| rig.ctrl.review_summary().is_some());
    let review_b: std::sync::Arc<ReviewSummary> =
        std::sync::Arc::clone(rig.ctrl.review_summary().unwrap());
    let expected_digest = review_b.digest;
    let mut wrong_digest = expected_digest;
    wrong_digest[0] ^= 0xFF;

    let mut consent = HostConsentState {
        review: Some(crate::plugins::consent::ActiveReview {
            summary: review_b.clone(),
            created_at: Instant::now(),
            keep_identity: false,
            selected: Default::default(),
        }),
        ..Default::default()
    };
    consent.consent_busy.insert(review_b.id);
    let mut modal = PluginModalState::default();

    // 1. Sibling plugin finishes installing -> must NOT clear review_b.
    let out_other = consent.on_installed(
        "demo.other_a",
        expected_digest,
        "Plugin A",
        false,
        &mut modal,
        UiLocale::En,
    );
    assert!(!out_other.domain.consent_changed);
    assert!(consent.review.is_some());
    assert!(consent.is_busy(review_b.id));
    assert!(out_other.effects.iter().any(|e| matches!(
        e,
        PluginSideEffect::ShowToast { message, is_error: false } if message == "Installed Plugin A"
    )));

    // 2. Same plugin_id with a different digest -> must NOT clear review_b.
    let out_wrong_digest = consent.on_installed(
        "demo.review_b",
        wrong_digest,
        "Plugin B Old",
        false,
        &mut modal,
        UiLocale::En,
    );
    assert!(!out_wrong_digest.domain.consent_changed);
    assert!(consent.review.is_some());
    assert!(consent.is_busy(review_b.id));

    // 3. Matching (plugin_id, digest) clears review_b and consent_busy.
    let out_match = consent.on_installed(
        "demo.review_b",
        expected_digest,
        "Plugin B",
        false,
        &mut modal,
        UiLocale::En,
    );
    assert!(out_match.domain.consent_changed);
    assert!(consent.review.is_none());
    assert!(!consent.is_busy(review_b.id));
}

#[test]
fn a_local_upgrade_reviews_real_prior_scopes_and_cannot_reuse_an_old_choice() {
    use crate::test_support::wasm_zip;
    use serde_json::json;

    let mut rig = AppRig::new("consent-same-id");
    let pid = "demo.scopes";
    let wasm = build_routed_wat(&[], &command_reply(vec![]));
    let mut manifest = json!({
        "id":pid, "name":"Scopes", "version":"0.0.1", "protocol":2, "abi":2,
        "api_version":iris_api::PLUGIN_API_VERSION, "entry":"plugin.wasm",
        "permissions":["read_local_files","net_http"],
        "local_files":["~/.demo/one"],
        "network":{"net_hosts":[{"host":"example.com","schemes":["https"],"ports":[443]}]}
    });
    rig.install_zip_dormant(pid, &wasm_zip(manifest.clone(), &wasm));
    manifest["version"] = json!("0.0.2");
    manifest["local_files"] = json!(["~/.demo/one", "~/.demo/two"]);
    manifest["network"]["net_hosts"][0]["ports"] = json!([443, 8443]);
    let path = rig.dir.0.join("update.irisplugin");
    std::fs::write(&path, wasm_zip(manifest, &wasm)).unwrap();
    rig.ctrl.review_package_path(path.clone());
    rig.poll_until("update review", |r| r.ctrl.review_summary().is_some());
    let first = rig.ctrl.review_summary().unwrap();
    let old_id = first.id;
    assert_eq!(
        rig.ctrl.review_previous_manifest().unwrap().version,
        "0.0.1"
    );
    let previous = first.previous.as_ref().unwrap();
    assert_eq!(previous.local_files, ["~/.demo/one"]);
    assert_eq!(previous.network.net_hosts[0].ports, [443]);
    assert_eq!(first.manifest.local_files.len(), 2);
    assert_eq!(first.manifest.network.net_hosts[0].ports, [443, 8443]);
    assert!(!rig.ctrl.keep_identity());
    assert!(rig.ctrl.toggle_keep_identity(old_id));
    assert!(rig.ctrl.keep_identity());
    rig.ctrl.cancel_host_consent();
    rig.ctrl.review_package_path(path);
    rig.poll_until("replacement review", |r| r.ctrl.review_summary().is_some());
    let id = rig.ctrl.active_consent_id().unwrap();
    assert_ne!(id, old_id);
    assert!(!rig.ctrl.toggle_keep_identity(old_id));
    assert!(!rig.ctrl.keep_identity());
    assert!(rig.ctrl.toggle_keep_identity(id));
    assert!(rig.ctrl.approve_host_consent().domain.consent_changed);
    assert!(rig.ctrl.is_consent_busy(id));
    assert!(!rig.ctrl.toggle_keep_identity(id));
    assert!(!rig.ctrl.approve_host_consent().domain.consent_changed);
    rig.poll_until("approved upgrade", |r| {
        !r.ctrl.has_host_consent()
            && r.ctrl
                .list()
                .iter()
                .find(|p| p.id == pid)
                .and_then(|p| p.installed.as_ref())
                .is_some_and(|p| {
                    p.local_files.len() == 2 && p.network.net_hosts[0].ports.contains(&8443)
                })
    });
}

#[test]
fn expired_install_click_cannot_race_the_lifetime_sweep() {
    let mut rig = AppRig::new("expired-review-click");
    let path = rig.dir.0.join("fresh.irisplugin");
    std::fs::write(
        &path,
        package_zip(
            "demo.fresh",
            &[],
            &[],
            &[],
            None,
            &build_routed_wat(&[], &command_reply(vec![])),
        ),
    )
    .unwrap();
    rig.ctrl.review_package_path(path);
    rig.poll_until("new install", |r| r.ctrl.review_summary().is_some());
    let id = rig.ctrl.active_consent_id().unwrap();
    assert!(!rig.ctrl.toggle_keep_identity(id));
    rig.ctrl.consent.review.as_mut().unwrap().created_at = Instant::now() - REVIEW_EXPIRY;
    let out = rig.ctrl.approve_host_consent();
    assert!(out.domain.consent_changed);
    assert!(!rig.ctrl.is_consent_busy(id));
    assert!(!rig.ctrl.has_host_consent());
    assert!(
        out.effects
            .iter()
            .any(|effect| matches!(effect, PluginSideEffect::ShowToast { is_error: true, .. }))
    );
}
