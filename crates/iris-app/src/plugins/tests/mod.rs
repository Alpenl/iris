// Borrow the fixture fields independently so the controller stays available.
macro_rules! test_context {
    ($rig:ident) => {
        $crate::plugins::PluginContext {
            player: &mut $rig.player,
            store: &mut $rig.store,
            settings: &$rig.settings,
            active_source: &mut $rig.active_source,
            ownership: None,
        }
    };
}

mod concurrency;
mod delivery;
mod github;
mod modal;
mod playback_group;
mod resolver_consent;
mod rig;
mod variant_handoff;

use crate::test_support::{command_reply, command_spec};
use std::collections::BTreeMap;
use std::time::Instant;

use iris_api::v2::{
    Capability, HostCommand, Id,
    source::{
        PlaylistEntry, ResolvedMedia, SourceDescriptor, SourceEntry, SourceFilter, SourcePage,
    },
    stream::{RemoteResource, StreamSource, StreamSpec},
};
use iris_api::{PluginModal, SidebarPanel, SourceEntryKind, StreamVariant, ViewTimer, Widget};
use iris_core::media_uri::MediaUri;

use super::{
    ActiveSource, PluginSideEffect, ResolveEntryParams, SOURCE_TIMEOUT, SourceBrowseParams,
};
use crate::test_support::{
    self as support, LoopbackMediaServer, RecordedOp, build_routed_wat, package_zip, source_entry,
    source_page, wait_until,
};
use rig::AppRig;

fn restart_before_refresh(owner: &mut AppRig, observer: &AppRig, pid: &str) {
    use iris_plugin_host::PluginStatus;

    for (enabled, status) in [
        (false, PluginStatus::Disabled),
        (true, PluginStatus::Dormant),
    ] {
        owner
            .ctrl
            .toggle_plugin_enabled(test_context!(owner), pid, enabled, Instant::now());
        owner.poll_until("enable transition", |owner| {
            owner
                .ctrl
                .list()
                .iter()
                .any(|p| p.id == pid && p.status == status)
        });
    }
    assert_eq!(
        observer.ctrl.plugin_identity(pid),
        owner.ctrl.plugin_identity(pid)
    );
    observer.ctrl.window().activate_plugin(pid).unwrap();
    wait_until("new attachment before poll", || {
        observer.ctrl.window().is_ready(pid)
    });
}

fn window_turns_after_wake(attached: bool, restart: bool) -> Vec<String> {
    let pid = "demo.window-turns";
    let wat = build_routed_wat(
        &[
            (
                b"w_opened",
                r#"{"ok":[{"command":"set_sidebar","panel":{"title":"Demo","sections":[{"heading":"Sample","widgets":[{"kind":"button","label":"Submit","action_id":"sailboat"}]}],"timer":{"interval_ms":1000,"action_id":"treefrog"}}}]}"#,
            ),
            (
                b"sailboat",
                r#"{"ok":[{"command":"show_toast","message":"click"}]}"#,
            ),
            (
                b"treefrog",
                r#"{"ok":[{"command":"show_toast","message":"timer"}]}"#,
            ),
            (
                b"election",
                r#"{"ok":[{"command":"show_toast","message":"grant"}]}"#,
            ),
            (
                b"sunlight",
                r#"{"ok":[{"command":"show_toast","message":"command"}]}"#,
            ),
            (
                b"starfish",
                r#"{"ok":[{"command":"show_toast","message":"fresh"}]}"#,
            ),
        ],
        r#"{"ok":[]}"#,
    );
    let zip = package_zip(
        pid,
        &[
            Capability::UiSidebar,
            Capability::Notifications,
            Capability::Annotations,
        ],
        &[command_spec("sunlight", "Sunlight")],
        &[],
        None,
        &wat,
    );
    let mut owner = AppRig::new("window-turns");
    owner.install_zip_dormant(pid, &zip);
    let mut observer = owner.sibling();
    observer.poll(Instant::now());
    let grant = |rig: &mut AppRig| {
        let uri = MediaUri::Local(rig.dir.0.join("synthetic.mp4"));
        rig.ctrl.window.grant_annotations(pid, vec![uri]).is_some()
    };
    if attached {
        owner.ctrl.window().activate_plugin(pid).unwrap();
        wait_until("controller ready in sibling", || {
            owner.ctrl.window().is_ready(pid)
        });
        observer.ctrl.window().activate_plugin(pid).unwrap();
        observer.poll_until("panel visible", |observer| {
            !observer.ctrl.sidebar_panel_timers().is_empty()
        });
    } else {
        assert!(grant(&mut observer));
        observer
            .ctrl
            .enqueue_pending_intent_for_plugin(
                pid,
                super::PendingIntentKind::Command {
                    command_id: "sunlight".into(),
                },
                Instant::now(),
            )
            .unwrap();
        wait_until("first attachment before poll", || {
            observer.ctrl.window().is_ready(pid)
        });
    }
    if restart {
        restart_before_refresh(&mut owner, &observer, pid);
    }
    // One window hasn't polled since before the other window disabled the plugin.
    if attached {
        let _ = grant(&mut observer);
    }
    let click = |rig: &mut AppRig, action: &str| {
        rig.ctrl
            .invoke_widget_action(test_context!(rig), pid, action, None, Instant::now());
    };
    click(&mut observer, "sailboat");
    observer
        .ctrl
        .fire_view_timer_tick(test_context!(observer), pid, "treefrog", Instant::now());
    let mut events = Vec::new();
    let mut poll = |rig: &mut AppRig| {
        for effect in rig.poll(Instant::now()).effects {
            if let PluginSideEffect::ShowToast {
                message,
                is_error: false,
            } = effect
            {
                events.push(message);
            }
        }
        events.iter().any(|message| message == "fresh")
    };
    poll(&mut observer);
    assert!(grant(&mut observer));
    click(&mut observer, "starfish");
    wait_until("fresh input received", || poll(&mut observer));
    events.sort_unstable();
    events
}

#[test]
fn window_turns_survive_first_attachment() {
    assert_eq!(
        window_turns_after_wake(false, false),
        ["click", "command", "fresh", "grant", "grant", "timer"]
    );
}

#[test]
fn window_turns_survive_attaching_to_a_running_controller() {
    assert_eq!(
        window_turns_after_wake(true, false),
        ["click", "fresh", "grant", "grant", "timer"]
    );
}

#[test]
fn window_turns_from_a_disabled_panel_cannot_reach_its_replacement() {
    assert_eq!(window_turns_after_wake(true, true), ["fresh", "grant"]);
}

#[test]
fn window_turns_queued_before_disable_cannot_reach_the_next_activation() {
    assert_eq!(window_turns_after_wake(false, true), ["fresh", "grant"]);
}

fn playback_model(
    dir: &support::TempDir,
    now: Instant,
) -> crate::model::AppModel<support::FakePlayer> {
    use crate::catalog::CatalogController;
    use crate::model::AppModel;
    use crate::playback::PlaybackOrchestrator;
    use crate::workbench::WorkbenchController;
    use iris_core::catalog::SidebarMode;
    use iris_core::library::{SortBy, SortOrder};

    let host = iris_plugin_host::PluginHost::open_in(
        &dir.0,
        iris_core::vault::CredentialVault::in_memory(),
        &[],
        false,
    )
    .unwrap();
    let (plugins, _rx) = super::PluginController::open_window(host, &[], "graphite", now);
    let catalog = CatalogController::with_stores(
        Default::default(),
        iris_core::store::Store::load_from_dir(&dir.0),
        SidebarMode::Browse,
        SortBy::Name,
        SortOrder::Asc,
    );
    AppModel::from_parts(
        PlaybackOrchestrator::new(support::FakePlayer::default(), now),
        catalog,
        plugins,
        WorkbenchController::new(Default::default(), Default::default()),
    )
}

fn pending_variant(now: Instant) -> super::PendingResolveRequest {
    super::PendingResolveRequest {
        req_id: Id(1),
        after_step: None,
        deadline: now + SOURCE_TIMEOUT,
        plugin_id: "demo.nas".into(),
        source_id: "nas".into(),
        entry_id: "ep1".into(),
        title: None,
        folder_id: None,
        intent: super::ResolveIntent {
            origin: super::PlaybackOrigin::Switch {
                handoff: None,
                previous: None,
            },
            ..Default::default()
        },
        variant: Some("720p".into()),
        binding: None,
    }
}

#[test]
fn pending_variant_keeps_controls_and_retires_before_the_single_eof_decision() {
    use crate::playback::EofOutcome;
    use iris_core::player::SessionEvent;
    use iris_core::settings::OnEof;

    let dir = support::TempDir::new("variant-eof");
    let now = Instant::now();
    let mut app = playback_model(&dir, now);
    for (mode, scrubbing, expected) in [
        (
            OnEof::Next,
            false,
            EofOutcome::SaveAndStepNext {
                wrap: false,
                shuffle: false,
            },
        ),
        (OnEof::Pause, false, EofOutcome::SaveAndSettle),
        (OnEof::Next, true, EofOutcome::SaveAndSettle),
    ] {
        app.set_playback_mode(mode);
        let state = &mut app.playback_mut().session_mut().state;
        state.ended = false;
        state.paused = false;
        app.plugins.browse.pending_resolve = Some(pending_variant(now));
        assert!(app.plugins().has_pending_resolve());
        assert!(!app.has_media_load_pending());
        let end = || vec![SessionEvent::Paused(true), SessionEvent::Ended(true)];
        let report = app.process_session_updates(end(), scrubbing, now);
        assert_eq!(report.eof_outcome, expected);
        assert!(!app.plugins().has_pending_resolve());
        assert!(!app.has_media_load_pending());
        assert_eq!(
            app.process_session_updates(end(), false, now).eof_outcome,
            EofOutcome::None
        );
    }
    // A real replacement owns the next load. The previous EOF cannot advance it.
    let mut replacement = pending_variant(now);
    replacement.intent = super::ResolveIntent::default();
    app.plugins.browse.pending_resolve = Some(replacement);
    app.playback_mut().session_mut().state.ended = false;
    assert!(app.has_media_load_pending());
    let report = app.process_session_updates(vec![SessionEvent::Ended(true)], false, now);
    assert_eq!(report.eof_outcome, EofOutcome::None);
    assert!(app.has_media_load_pending());
    app.shutdown_plugins();
}

#[test]
fn late_decode_cannot_claim_media_opened_during_the_next_prepare() {
    let dir = support::TempDir::new("late-decode");
    let now = Instant::now();
    let mut app = playback_model(&dir, now);
    let [a, b] = ["a.jpg", "b.jpg"].map(|name| dir.0.join(name));
    let player = app.playback_mut().session_mut();
    player.loaded = false;
    player.uri = Some(MediaUri::Local(a));
    assert!(app.advance_plugin_media().0);
    let generation = app.begin_local_open(Some(b.clone()));

    // A finishes after the plugin generation has advanced for B.
    app.playback_mut().session_mut().loaded = true;
    app.announce_plugin_media_if_loaded(now);
    assert!(app.plugins().last_state_snapshot.is_none());

    assert!(app.playback_mut().accept_prepared_load(generation));
    let target = MediaUri::Local(b);
    let target_uri = target.to_uri_string();
    app.playback_mut().session_mut().uri = Some(target);
    app.announce_plugin_media_if_loaded(now);
    let opened = app.plugins().last_state_snapshot.clone().unwrap();
    assert_eq!(opened.fields.uri.as_deref(), Some(target_uri.as_str()));
    app.playback_mut().session_mut().state.paused = !opened.fields.paused;
    app.announce_plugin_media_if_loaded(now);
    assert_eq!(app.plugins().last_state_snapshot.as_ref(), Some(&opened));

    // A failed prepare leaves the player on B. Its restored generation
    // can announce B once the pending path has been cleared.
    assert!(app.advance_plugin_media().0);
    let failed = app.begin_local_open(Some(dir.0.join("missing.jpg")));
    app.announce_plugin_media_if_loaded(now);
    assert!(app.plugins().last_state_snapshot.is_none());
    assert!(app.playback_mut().accept_prepared_load(failed));
    app.playback_mut().on_media_open_failed(now);
    app.announce_plugin_media_if_loaded(now);
    assert_eq!(
        app.plugins()
            .last_state_snapshot
            .as_ref()
            .and_then(|s| s.fields.uri.as_deref()),
        Some(target_uri.as_str())
    );
    app.shutdown_plugins();
}

#[test]
fn modal_submit_validation_failure_preserves_state_until_close_modal() {
    let open_modal_reply = command_reply(vec![
        HostCommand::OpenModal {
            modal: Box::new(PluginModal {
                id: "login".into(),
                title: "登录账号".into(),
                subtitle: None,
                widgets: vec![Widget::Input {
                    id: "secret".into(),
                    label: Some("口令".into()),
                    value: "seed".into(),
                    placeholder: String::new(),
                    secret: true,
                    action_id: None,
                    visible_when: None,
                }],
                submit_label: Some("登录".into()),
                cancel_label: None,
                secondary_actions: Vec::new(),
                status: None,
                timer: Some(ViewTimer {
                    interval_ms: 1_000,
                    action_id: "poll_qr".into(),
                }),
                width: None,
                max_height: None,
                hide_footer: false,
            }),
        },
        HostCommand::SetSidebar {
            panel: Some(Box::new(SidebarPanel {
                title: "面板".into(),
                sections: Vec::new(),
                timer: Some(ViewTimer {
                    interval_ms: 2_500,
                    action_id: "sb_tick".into(),
                }),
            })),
        },
    ]);
    let bad_pw_reply = command_reply(vec![HostCommand::ShowToast {
        message: "口令校验失败".into(),
    }]);
    let ok_pw_reply = command_reply(vec![HostCommand::CloseModal {
        id: Some("login".into()),
    }]);
    let empty_reply = command_reply(Vec::new());

    let wat = build_routed_wat(
        &[
            (b"open_mdl", &open_modal_reply),
            (b"bad-pass", &bad_pw_reply),
            (b"goodpass", &ok_pw_reply),
        ],
        &empty_reply,
    );
    let zip = package_zip(
        "demo.modal",
        &[
            Capability::UiModal,
            Capability::UiSidebar,
            Capability::Notifications,
        ],
        &[command_spec("open_mdl", "打开登录框")],
        &[],
        None,
        &wat,
    );

    // Invoking `open_mdl` while `demo.modal` is Dormant wakes it via ScopedPendingIntent and opens the modal!
    let mut rig = AppRig::new("modal-chain");
    rig.install_zip_dormant("demo.modal", &zip);
    let _ = rig
        .ctrl
        .invoke_command(test_context!(rig), "demo.modal", "open_mdl", Instant::now());

    rig.poll_until("deferred command opens modal", |rig| {
        rig.ctrl.window().active_modal().is_some()
    });
    assert!(rig.ctrl.modal_mut().take_focus_pending());
    let (pid, form, session) = rig.ctrl.window().active_modal_session().unwrap();
    assert_eq!((pid, form.id.as_str()), ("demo.modal", "login"));
    let timer = |session, action: &str, interval_ms| super::ViewTimerSlot {
        session,
        plugin_id: "demo.modal".into(),
        action_id: action.into(),
        interval_ms,
    };
    let (_, _, panel) = rig.ctrl.window().sidebar_panel_sessions().next().unwrap();
    assert_ne!(session, panel);
    assert_eq!(
        rig.ctrl.active_modal_timer(),
        Some(timer(session, "poll_qr", 1_000))
    );
    assert_eq!(
        rig.ctrl.sidebar_panel_timers(),
        vec![timer(panel, "sb_tick", 2_500)]
    );

    // 1. Submit invalid value -> `is_submitting` blocks duplicate submit; `ShowToast` converts into inline modal error!
    let mut user_fields = BTreeMap::from([("secret".to_owned(), "bad-pass".to_owned())]);
    let submit_out = rig.ctrl.submit_active_modal(
        test_context!(rig),
        None,
        |_, _| user_fields.clone(),
        Instant::now(),
    );
    assert!(submit_out.domain.modal_changed);
    assert!(rig.ctrl.modal().is_submitting(session));
    // Duplicate submit while in flight is a no-op.
    let dup = rig.ctrl.submit_active_modal(
        test_context!(rig),
        None,
        |_, _| user_fields.clone(),
        Instant::now(),
    );
    assert!(!dup.domain.modal_changed);

    let mut toast_leaked = false;
    wait_until("validation error routed to modal", || {
        let batch = rig.poll(Instant::now());
        toast_leaked |= batch
            .effects
            .iter()
            .any(|e| matches!(e, PluginSideEffect::ShowToast { .. }));
        rig.ctrl.modal().error() == Some("口令校验失败")
    });
    assert!(
        !toast_leaked,
        "modal validation failure must not emit global toast"
    );
    assert!(!rig.ctrl.modal().is_submitting(session));
    assert!(
        rig.ctrl.window().active_modal().is_some(),
        "modal must stay open on error"
    );
    assert_eq!(
        user_fields.get("secret").map(String::as_str),
        Some("bad-pass")
    );

    // 2. User edits field -> inline error clears -> valid submit closes modal!
    rig.ctrl.modal_mut().on_edit();
    assert_eq!(rig.ctrl.modal().error(), None);
    user_fields.insert("secret".into(), "goodpass".into());
    let _ = rig.ctrl.submit_active_modal(
        test_context!(rig),
        None,
        |_, _| user_fields.clone(),
        Instant::now(),
    );
    rig.poll_until("modal closed on valid submit", |rig| {
        rig.ctrl.window().active_modal().is_none()
    });
}

fn nas_fixture() -> (LoopbackMediaServer, AppRig) {
    let server = LoopbackMediaServer::start(b"FAKEVIDEO".to_vec());
    let source = |id: &str| SourceDescriptor {
        id: id.into(),
        name: id.to_uppercase(),
        badge: Some("NASBadge".into()),
        icon: Some("server".into()),
        supports_search: true,
        removable: true,
        ..Default::default()
    };
    let set_sources = |sources| command_reply(vec![HostCommand::SetSources { sources }]);
    let init_sources = set_sources(vec![source("nas"), source("courses")]);
    let removed_courses = set_sources(vec![source("nas")]);
    let req_origin = command_reply(vec![HostCommand::RequestOrigin {
        request_id: Id(1),
        origin: server.url.clone(),
    }]);
    let page_reply = command_reply(vec![HostCommand::ProvideSourcePage {
        request_id: Id(1),
        page: Box::new(SourcePage {
            entries: vec![
                SourceEntry {
                    duration: Some(90.0),
                    variants: vec![
                        StreamVariant {
                            id: "1080p".into(),
                            label: "1080P".into(),
                        },
                        StreamVariant {
                            id: "720p".into(),
                            label: "720P".into(),
                        },
                    ],
                    badge: Some("4K".into()),
                    description: Some("Director cut".into()),
                    ..source_entry("ep1", "Episode One", SourceEntryKind::Video)
                },
                SourceEntry {
                    duration: Some(95.0),
                    ..source_entry("ep2", "Episode Two", SourceEntryKind::Video)
                },
            ],
            filters: vec![SourceFilter {
                id: "sort".into(),
                label: "排序".into(),
                options: vec![iris_api::SelectOption {
                    value: "new".into(),
                    label: "最新".into(),
                }],
                selected: Some("new".into()),
                required: false,
            }],
            breadcrumbs: vec![
                iris_api::v2::source::BreadcrumbItem {
                    folder_id: None,
                    label: "Root".into(),
                },
                iris_api::v2::source::BreadcrumbItem {
                    folder_id: Some("/season1".into()),
                    label: "Season 1".into(),
                },
            ],
            ..source_page("nas", "Root")
        }),
    }])
    .replace("\"request_id\":\"1\"", "\"request_id\":\"{{REQ}}\"");
    let make_resolve = |source_id: &str, entry_id: &str| {
        command_reply(vec![HostCommand::ResolveStream {
            request_id: Id(999_999_991),
            media: Box::new(ResolvedMedia {
                details: None,
                playlist_index: None,
                default_start: None,
                stream: StreamSpec {
                    source_id: Some(source_id.into()),
                    entry_id: Some(entry_id.into()),
                    title: Some(String::new()),
                    kind: Some(SourceEntryKind::Video),
                    is_live: false,
                    source: StreamSource::DirectHttp {
                        primary: RemoteResource {
                            url: format!("{}/{entry_id}.mp4", server.url),
                            headers: Vec::new(),
                            origin_grant: Some(Id(999_999_992)),
                        },
                        fallback_urls: Vec::new(),
                        identity: None,
                    },
                    variants: vec![
                        StreamVariant {
                            id: "1080p".into(),
                            label: "1080P".into(),
                        },
                        StreamVariant {
                            id: "720p".into(),
                            label: "720P".into(),
                        },
                        StreamVariant {
                            id: "480p".into(),
                            label: "480P".into(),
                        },
                    ],
                    active_variant: (entry_id == "ep1").then(|| "1080p".into()),
                    audio_tracks: Vec::new(),
                    subtitles: Vec::new(),
                },
                playlist: vec![
                    PlaylistEntry {
                        details: None,
                        variants: Vec::new(),
                        source_id: "nas".into(),
                        entry_id: "ep1".into(),
                        title: "Episode One".into(),
                        kind: None,
                        duration: None,
                        subtitle: None,
                    },
                    PlaylistEntry {
                        details: None,
                        variants: Vec::new(),
                        source_id: "nas".into(),
                        entry_id: "ep2".into(),
                        title: "Episode Two".into(),
                        kind: None,
                        duration: None,
                        subtitle: None,
                    },
                ],
                start_position_secs: None,
                chapters: vec![
                    iris_api::v2::enhance::Chapter {
                        start_ms: iris_api::v2::WireU64(0),
                        title: "Intro".into(),
                    },
                    iris_api::v2::enhance::Chapter {
                        start_ms: iris_api::v2::WireU64(30_000),
                        title: "Main".into(),
                    },
                ],
                heat: Vec::new(),
                skip: Vec::new(),
            }),
        }])
        .replace("999999991", "{{REQ}}")
        .replace("999999992", "{{GRANT}}")
    };
    let resolve_ep1 = make_resolve("nas", "ep1");
    let resolve_ep2 = make_resolve("nas", "ep2");
    let resolve_child = make_resolve("courses", "ep1");
    let empty_reply = command_reply(Vec::new());

    let wat = build_routed_wat(
        &[
            (b"w_opened", &init_sources),
            (b"e_manage", &removed_courses),
            (b"auth_org", &req_origin),
            (b"ce_brows", &page_reply),
            (b"id\":\"mix", &resolve_child),
            (b"t\":\"480p", &resolve_ep2),
            (b"id\":\"box", &resolve_ep1),
            (b"id\":\"box", &resolve_ep2),
            (b"id\":\"box", &resolve_ep1),
            (b"id\":\"ep1", &resolve_ep1),
            (b"id\":\"ep2", &resolve_ep2),
        ],
        &empty_reply,
    );
    let zip = package_zip(
        "demo.nas",
        &[
            Capability::MediaSource,
            Capability::NetHttp,
            Capability::UiModal,
        ],
        &[command_spec("auth_org", "授权地址")],
        &[],
        None,
        &wat,
    );

    let mut rig = AppRig::new("stream-chain");
    rig.install_zip("demo.nas", &zip);

    // Install a MediaClosed observer plugin (`subscribe_events: ["media_closed"]`) to verify
    // `cleanup_playback_ref` emits `HostEvent::MediaClosed` when stopping plugin playback.
    let closed_toast = command_reply(vec![HostCommand::ShowToast {
        message: "observer-saw-media-closed".into(),
    }]);
    let obs_wat = build_routed_wat(&[(b"a_closed", &closed_toast)], &empty_reply);
    let obs_wasm = wat::parse_str(&obs_wat).expect("valid WAT");
    let obs_manifest = serde_json::json!({
        "id": "demo.observer",
        "name": "Plugin demo.observer",
        "version": "0.1.0",
        "protocol": 2,
        "abi": 2,
        "api_version": iris_api::PLUGIN_API_VERSION,
        "entry": "plugin.wasm",
        "permissions": [Capability::ReadState, Capability::Notifications],
        "subscribe_events": ["media_closed"],
    });
    let obs_zip = {
        use std::io::{Cursor, Write};
        let mut z = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let opts = zip::write::SimpleFileOptions::default();
        z.start_file("plugin.json", opts).unwrap();
        z.write_all(&serde_json::to_vec(&obs_manifest).unwrap())
            .unwrap();
        z.start_file("plugin.wasm", opts).unwrap();
        z.write_all(&obs_wasm).unwrap();
        z.finish().unwrap().into_inner()
    };
    rig.install_zip("demo.observer", &obs_zip);
    rig.poll_until("sources registered", |rig| {
        !rig.ctrl.window().media_sources().is_empty()
    });
    assert_eq!(rig.ctrl.source_badge("demo.nas", "nas"), "NASBadge");

    // Authorize loopback origin and wait until guest processes `OriginGranted`.
    rig.authorize_loopback_origin("demo.nas", "auth_org");

    // Browse source (`request_id = Id(1)`).
    let (started, browse_out) = rig.ctrl.browse_source(
        &mut rig.active_source,
        SourceBrowseParams {
            plugin_id: "demo.nas",
            source_id: "nas",
            folder_id: None,
            page: None,
            query: None,
        },
        Instant::now(),
    );
    assert!(started && browse_out.domain.catalog_changed);
    rig.poll_until("browse page accepted", |rig| {
        rig.ctrl.source_entries("nas").count() == 2
    });
    // `breadcrumbs` are preserved on `PluginSourceView`, and `source_entry_for_plugin`
    // scopes lookups strictly to the owning plugin while exposing `badge` / `description`.
    let ActiveSource::Plugin(view) = &rig.active_source else {
        panic!("expected ActiveSource::Plugin");
    };
    assert_eq!(view.breadcrumbs.len(), 2);
    assert_eq!(view.breadcrumbs[0].label, "Root");
    assert_eq!(view.breadcrumbs[1].folder_id.as_deref(), Some("/season1"));
    let owned_ep1 = rig
        .ctrl
        .source_entry_for_plugin("demo.nas", "nas", "ep1")
        .expect("owning plugin lookup must find ep1");
    assert_eq!(owned_ep1.badge.as_deref(), Some("4K"));
    assert_eq!(owned_ep1.description.as_deref(), Some("Director cut"));
    assert!(
        rig.ctrl
            .source_entry_for_plugin("other.plugin", "nas", "ep1")
            .is_none(),
        "foreign plugin must not match demo.nas cached entries"
    );

    (server, rig)
}

#[test]
fn parent_ticket_resumes_only_the_resolved_child_on_a_fresh_open() {
    use iris_api::v2::source::PlaybackStart;
    let (_server, mut rig) = nas_fixture();
    rig.settings.resume_playback = true;
    let uri = |id: &str| MediaUri::Plugin {
        plugin_id: "demo.nas".into(),
        source_id: "nas".into(),
        entry_id: id.into(),
    };
    let parent = uri("box");
    // A favorite or a previous position on the parent cannot identify an episode.
    rig.store.remember(&parent, 75., 120., false);
    for (episode, start, expected, played) in [
        ("ep1", Some(PlaybackStart::Resume), 0., 33.),
        ("ep2", None, 0., 55.),
        ("ep1", Some(PlaybackStart::Resume), 33., 45.),
    ] {
        rig.ctrl.resolve_source_item(
            test_context!(rig),
            ResolveEntryParams {
                plugin_id: "demo.nas",
                source_id: "nas",
                entry_id: "box",
                title: None,
                variant: None,
            },
            None,
            start,
            Instant::now(),
        );
        rig.player.progress = None;
        rig.poll_until("parent admitted", |rig| rig.ctrl.stream.opening.is_some());
        assert!(rig.confirm_loaded());
        assert_eq!(rig.player.uri.as_ref(), Some(&parent));
        assert!(
            rig.player
                .ops
                .iter()
                .rev()
                .find_map(|op| match op {
                    RecordedOp::OpenScoped { uri, resume } => Some((uri, *resume)),
                    _ => None,
                })
                .is_some_and(|opened| opened == (&parent, expected)),
            "{episode}: {:?}",
            rig.player.ops
        );
        rig.player.progress = Some(super::PlayerProgress::Uri {
            uri: parent.clone(),
            pos: played,
            dur: 120.,
            eof: false,
        });
        assert!(matches!(rig.ctrl.player_progress(&rig.player),
            Some(super::PlayerProgress::Uri { uri: saved, .. }) if saved == uri(episode)));
    }
    assert_eq!(rig.store.resume(&uri("ep1")), 33.);
    assert_eq!(rig.store.resume(&uri("ep2")), 55.);
    assert_eq!(rig.store.resume(&parent), 75.);

    // The direct URL path closes the catalog before saving the outgoing media.
    let dir = support::TempDir::new("child-handoff");
    let mut app = playback_model(&dir, Instant::now());
    std::mem::swap(&mut app.plugins, &mut rig.ctrl);
    std::mem::swap(app.playback.session_mut(), &mut rig.player);
    app.prepare_direct_remote_entry();
    app.save_current_progress_sync();
    assert_eq!(app.catalog.store().resume(&uri("ep1")), 45.);
    assert_eq!(app.catalog.store().resume(&parent), 0.);
    app.plugins.clear_active_stream_meta();
    assert!(
        app.plugins
            .player_progress(app.playback.session())
            .is_none()
    );
    app.shutdown_plugins();
}

#[test]
fn clearing_a_plugin_playlist_discards_its_number_grid() {
    let mut rig = AppRig::new("playlist-grid");
    rig.ctrl.stream.playlist = (1..=35)
        .map(|n| PlaylistEntry {
            details: None,
            variants: Vec::new(),
            source_id: "nas".into(),
            entry_id: format!("ep{n}"),
            title: n.to_string(),
            kind: None,
            duration: None,
            subtitle: None,
        })
        .collect();
    assert!(rig.ctrl.playlist_episode_grid().is_some());
    rig.ctrl.stream.clear_playlist();
    assert!(rig.ctrl.playlist_episode_grid().is_none());
}

#[test]
fn stream_admission_rolls_back_on_open_failure_and_commits_playlist_on_success() {
    let (_server, mut rig) = nas_fixture();
    // 1. Failure path: `open_scoped` fails -> `admit_playback` rolls back active stream & cancels session!
    let target_uri = MediaUri::Plugin {
        plugin_id: "demo.nas".into(),
        source_id: "nas".into(),
        entry_id: "ep1".into(),
    };
    rig.store.remember(&target_uri, 33.0, 90.0, false);
    rig.player.fail_open_scoped = true;
    let _ = rig.ctrl.resolve_entry(
        test_context!(rig),
        ResolveEntryParams {
            plugin_id: "demo.nas",
            source_id: "nas",
            entry_id: "ep1",
            title: Some("Fallback Ep1".into()),
            variant: Some("1080p".into()),
        },
        Instant::now(),
    );
    let mut saw_fail_effect = false;
    wait_until("failed open_scoped settles", || {
        let batch = rig.poll(Instant::now());
        saw_fail_effect |= batch
            .effects
            .contains(&PluginSideEffect::MediaOpenFailed { show_toast: true });
        saw_fail_effect
    });
    assert!(!rig.ctrl.window().has_active_stream_for(None));
    assert!(rig.ctrl.active_stream_meta().is_none());
    assert!(rig.ctrl.playlist().is_empty());

    // A fresh resolve is required. Never retry the admitted URL or headers.
    assert!(rig.ctrl.can_retry_stream());
    rig.player.fail_open_scoped = false;
    assert!(rig.retry().is_some());
    assert!(!rig.ctrl.can_retry_stream());
    let mut saw_ok_effect = false;
    wait_until("successful open_scoped settles", || {
        let batch = rig.poll(Instant::now());
        saw_ok_effect |= batch
            .effects
            .contains(&PluginSideEffect::MediaOpenSucceeded);
        saw_ok_effect
    });
    assert!(rig.ctrl.window().has_active_stream_for(Some("demo.nas")));
    assert_eq!(rig.player.title.as_deref(), Some("Fallback Ep1"));
    assert!(rig.player.ops.contains(&RecordedOp::OpenScoped {
        uri: target_uri.clone(),
        resume: 33.0,
    }));
    // `open_scoped` starts in `Opening` (`loaded == false`) and carries chapters on `ScopedPlayback`
    // rather than prematurely calling `set_plugin_timeline` before `Loaded`.
    assert!(!rig.player.loaded);
    assert!(
        !rig.player
            .ops
            .iter()
            .any(|op| matches!(op, RecordedOp::SetTimeline { .. })),
        "ResolvedMedia.chapters must not be applied via premature set_plugin_timeline during Opening"
    );
    assert_eq!(
        rig.player
            .scoped
            .as_ref()
            .and_then(|s| s.chapters.as_ref())
            .map(|(_, c)| c.len()),
        Some(2)
    );
    assert!(rig.ctrl.active_stream_meta().is_none());
    assert!(rig.ctrl.playlist().is_empty());
    let mut reconfigured = crate::playback::PlaybackEventReport::default();
    reconfigured.changes.loaded_or_reconfigured = true;
    assert!(
        rig.ctrl
            .confirm_new_stream_item(&mut rig.player, &mut reconfigured)
            .is_none()
    );
    assert!(rig.confirm_loaded());
    assert!(
        !rig.confirm_loaded(),
        "repeated Loaded cannot commit the item twice"
    );
    assert!(rig.player.loaded);
    assert_eq!(rig.player.state.chapters.len(), 2);
    assert_eq!(rig.player.state.chapters[0].title, "Intro");
    assert_eq!(rig.player.state.chapters[1].title, "Main");
    assert_eq!(rig.player.state.chapters[1].time, 30.0);
    let meta = rig.ctrl.active_stream_meta().expect("active stream meta");
    assert_eq!(meta.variants.len(), 3);
    assert_eq!(meta.active_variant.as_deref(), Some("1080p"));
    assert_eq!(meta.reported_variant_index(), Some(0));
    assert!(rig.ctrl.can_step_playlist(Some(&target_uri), 1, false));

    assert_seek_and_variant_change(&mut rig, &target_uri);

    // Step playlist forward (`ep1` -> `ep2`).
    let step_out = match rig
        .ctrl
        .step_playlist(
            test_context!(rig),
            Some(&target_uri),
            1,
            false,
            false,
            Instant::now(),
        )
        .expect("step playlist")
    {
        super::PluginPlaylistStep::Outcome(out) => out,
        other => panic!("expected Outcome(resolve ep2), got {other:?}"),
    };
    assert!(
        step_out
            .effects
            .contains(&PluginSideEffect::MediaResolveStarted)
    );
    rig.poll_until("ep2 opened", |rig| {
        rig.player.uri
            == Some(MediaUri::Plugin {
                plugin_id: "demo.nas".into(),
                source_id: "nas".into(),
                entry_id: "ep2".into(),
            })
    });
    assert!(rig.confirm_loaded());

    let meta = rig.ctrl.active_stream_meta().unwrap();
    assert_eq!(meta.variants.len(), 3);
    assert!(meta.active_variant.is_none());
    assert_eq!(meta.reported_variant_index(), None);
    // Non-wrapping step past end of playlist emits end-of-playlist toast without resolving.
    let ep2_uri = rig.player.uri.clone();
    let end_out = match rig
        .ctrl
        .step_playlist(
            test_context!(rig),
            ep2_uri.as_ref(),
            1,
            false,
            false,
            Instant::now(),
        )
        .unwrap()
    {
        super::PluginPlaylistStep::Outcome(out) => out,
        other => panic!("expected Outcome(end toast), got {other:?}"),
    };
    assert!(end_out.effects.iter().any(|e| matches!(
        e,
        PluginSideEffect::ShowToast { message, .. } if message.contains("已播完插件播放列表")
    )));

    // Wrapping step (`RepeatAll`) at end of 2-item playlist wraps back to `ep1`.
    let wrap_out = match rig
        .ctrl
        .step_playlist(
            test_context!(rig),
            ep2_uri.as_ref(),
            1,
            true,
            false,
            Instant::now(),
        )
        .expect("wrapping step playlist")
    {
        super::PluginPlaylistStep::Outcome(out) => out,
        other => panic!("expected Outcome(wrap ep1), got {other:?}"),
    };
    assert!(
        wrap_out
            .effects
            .contains(&PluginSideEffect::MediaResolveStarted)
    );
    rig.poll_until("ep1 wrapped", |rig| {
        rig.player.uri == Some(target_uri.clone())
    });
    assert!(rig.confirm_loaded());

    // Shuffle-repeat step (`wrap = true, shuffle = true`) on 2-item playlist avoids immediate
    // back-to-back repeat (`ep1` -> `ep2` -> `ep1`).
    let shuf_out = match rig
        .ctrl
        .step_playlist(
            test_context!(rig),
            Some(&target_uri),
            1,
            true,
            true,
            Instant::now(),
        )
        .expect("shuffle step playlist")
    {
        super::PluginPlaylistStep::Outcome(out) => out,
        other => panic!("expected Outcome(shuffle ep2), got {other:?}"),
    };
    assert!(
        shuf_out
            .effects
            .contains(&PluginSideEffect::MediaResolveStarted)
    );
    rig.poll_until("shuffle resolved other episode", |rig| {
        rig.player.uri == ep2_uri
    });
    assert!(rig.confirm_loaded());
    let shuf_wrap_out = match rig
        .ctrl
        .step_playlist(
            test_context!(rig),
            ep2_uri.as_ref(),
            1,
            true,
            true,
            Instant::now(),
        )
        .expect("shuffle wrap step playlist")
    {
        super::PluginPlaylistStep::Outcome(out) => out,
        other => panic!("expected Outcome(shuffle wrap ep1), got {other:?}"),
    };
    assert!(
        shuf_wrap_out
            .effects
            .contains(&PluginSideEffect::MediaResolveStarted)
    );
    rig.poll_until("shuffle wrap resolved ep1 without repeat", |rig| {
        rig.player.uri == Some(target_uri.clone())
    });
    assert!(rig.confirm_loaded());

    // Single-item plugin playlist (`len == 1`) under RepeatAll / Shuffle replays in place
    // (`ReplayCurrent`) without calling `resolve_entry` or tearing down the active stream.
    rig.ctrl.stream.playlist.truncate(1);
    rig.ctrl.stream.playlist_shuffle.clear();
    assert!(!rig.ctrl.can_step_playlist(Some(&target_uri), 1, false));
    for shuffle in [false, true] {
        assert!(matches!(
            rig.ctrl.step_playlist(
                test_context!(rig),
                Some(&target_uri),
                1,
                true,
                shuffle,
                Instant::now(),
            ),
            Some(super::PluginPlaylistStep::ReplayCurrent)
        ));
        assert!(!rig.ctrl.has_pending_resolve());
    }
    let solo_end = match rig
        .ctrl
        .step_playlist(
            test_context!(rig),
            Some(&target_uri),
            1,
            false,
            false,
            Instant::now(),
        )
        .expect("single-item non-wrapping end")
    {
        super::PluginPlaylistStep::Outcome(out) => out,
        other => panic!("expected Outcome(end toast) for solo playlist, got {other:?}"),
    };
    assert!(
        !solo_end
            .effects
            .contains(&PluginSideEffect::MediaResolveStarted)
    );
    assert!(solo_end.effects.iter().any(|e| matches!(
        e,
        PluginSideEffect::ShowToast { message, .. } if message.contains("已播完插件播放列表")
    )));
    assert!(!rig.ctrl.has_pending_resolve());

    // A stable parent URI may resolve to a distinct child. Only that same child
    // may inherit the position, even when the provider chooses another quality.
    assert_parent_decode_retry(&mut rig, false);
    assert_parent_decode_retry(&mut rig, true);
    assert_eq!(
        rig.ctrl.active_stream_meta().unwrap().resolved_child,
        Some(("nas".into(), "ep1".into()))
    );
    assert_wrong_variant_keeps_stream(&mut rig, true);
    assert!(switch(&mut rig, "720p"));
    rig.poll_until("parent resolves same child for the new version", |rig| {
        rig.ctrl.stream.opening.is_some()
    });
    assert!(!rig.confirm_loaded());
    assert!(rig.player.state.paused);
    assert!(rig.player.ops.iter().any(|op| matches!(op,
        RecordedOp::OpenScoped { uri: MediaUri::Plugin {entry_id, ..}, resume: 80. } if entry_id == "box")));

    // Seed `last_state_snapshot` before disabling the streaming plugin.
    let _ = rig
        .ctrl
        .broadcast_state_changed(test_context!(rig), Instant::now());
    assert!(rig.ctrl.last_state_snapshot.is_some());

    // Disabling plugin cleans up active playback, stops player, clears `last_state_snapshot`,
    // broadcasts `HostEvent::MediaClosed`, and resets `active_source` to Local!
    let disable_out =
        rig.ctrl
            .toggle_plugin_enabled(test_context!(rig), "demo.nas", false, Instant::now());
    assert!(
        disable_out
            .effects
            .contains(&PluginSideEffect::PlaybackStopped)
    );
    assert!(rig.ctrl.last_state_snapshot.is_none());
    assert!(rig.active_source.is_local());
    assert!(!rig.ctrl.window().has_active_stream_for(None));
    let mut saw_media_closed = disable_out.effects.iter().any(|e| {
        matches!(
            e,
            PluginSideEffect::ShowToast { message, .. } if message == "observer-saw-media-closed"
        )
    });
    wait_until(
        "observer plugin receives MediaClosed from cleanup_playback_ref",
        || {
            let batch = rig.poll(Instant::now());
            saw_media_closed |= batch.effects.iter().any(|e| {
            matches!(
                e,
                PluginSideEffect::ShowToast { message, .. } if message == "observer-saw-media-closed"
            )
        });
            saw_media_closed
        },
    );
}

fn assert_parent_decode_retry(rig: &mut AppRig, same_episode: bool) {
    rig.ctrl.resolve_source_item(
        test_context!(rig),
        ResolveEntryParams {
            plugin_id: "demo.nas",
            source_id: "nas",
            entry_id: "box",
            title: None,
            variant: None,
        },
        None,
        Some(iris_api::v2::source::PlaybackStart::At { seconds: 80. }),
        Instant::now(),
    );
    rig.poll_until("parent resolves first episode", |rig| {
        rig.ctrl.stream.opening.is_some()
    });
    let mut failure = crate::playback::PlaybackEventReport {
        error_code: Some(-1),
        ..Default::default()
    };
    rig.ctrl
        .confirm_new_stream_item(&mut rig.player, &mut failure);
    let before = rig.player.ops.len();
    assert!(rig.retry().is_some());
    let pending = rig.ctrl.browse.pending_resolve.as_mut().unwrap();
    assert!(!pending.accept_entry(Some("other"), Some("ep1")));
    assert!(!pending.accept_entry(None, None));
    rig.poll_until("parent retry settled", |rig| {
        !rig.ctrl.has_pending_resolve()
    });
    let opened = rig.player.ops[before..]
        .iter()
        .find(|op| matches!(op, RecordedOp::OpenScoped { .. }));
    if same_episode {
        assert!(matches!(
            opened,
            Some(RecordedOp::OpenScoped { resume: 80., .. })
        ));
        assert!(rig.confirm_loaded());
    } else {
        assert!(
            opened.is_none(),
            "a changed episode must never inherit the failed start"
        );
        assert!(rig.ctrl.stream.opening.is_none());
        assert!(!rig.ctrl.can_retry_stream());
    }
}

fn switch(rig: &mut AppRig, id: &str) -> bool {
    rig.ctrl
        .switch_stream_variant(test_context!(rig), id, Instant::now())
        .is_some()
}

fn assert_wrong_variant_keeps_stream(rig: &mut AppRig, retry: bool) {
    let generation = rig.ctrl.generation();
    let before = rig.player.ops.len();
    let meta = rig.ctrl.active_stream_meta().unwrap().clone();
    let playlist = rig.ctrl.stream.playlist_revision;
    let relay = rig.player.scoped.clone().unwrap();
    rig.player.state.time_pos = 80.;
    rig.player.state.paused = true;
    assert!(switch(rig, "480p"));
    if retry {
        let id = rig.ctrl.browse.pending_resolve.as_ref().unwrap().req_id;
        rig.ctrl
            .on_source_request_timeout(&mut rig.active_source, "demo.nas", id);
        assert!(rig.retry().is_some());
    }
    let mut cancelled = false;
    wait_until("reject cross-media replacement", || {
        let batch = rig.poll(Instant::now());
        cancelled |= batch
            .effects
            .contains(&PluginSideEffect::MediaLoadCancelled);
        !rig.ctrl.has_pending_resolve()
    });
    assert!(cancelled);
    assert_eq!(rig.ctrl.generation(), generation);
    assert_eq!(rig.ctrl.active_stream_meta(), Some(&meta));
    assert_eq!(rig.ctrl.stream.playlist_revision, playlist);
    assert!(rig.ctrl.window().has_active_stream_for(Some("demo.nas")));
    assert!(!relay.stream.is_cancelled());
    assert!(!rig.player.ops[before..].iter().any(|op| matches!(
        op,
        RecordedOp::ReleaseScoped | RecordedOp::OpenScoped { .. }
    )));
}

fn assert_seek_and_variant_change(rig: &mut AppRig, uri: &MediaUri) {
    use iris_api::v2::source::PlaybackStart;

    let seek = |rig: &mut AppRig, seconds| {
        rig.ctrl.resolve_in_folder_with_intent(
            &mut test_context!(rig),
            ResolveEntryParams {
                plugin_id: "demo.nas",
                source_id: "nas",
                entry_id: "ep1",
                title: None,
                variant: None,
            },
            None,
            super::ResolveIntent::new(Some(PlaybackStart::At { seconds })),
            Instant::now(),
        )
    };
    let initial_gen = rig.ctrl.generation().media;
    let before = rig.player.ops.len();
    rig.settings.resume_playback = false;
    assert!(seek(rig, 0.).domain.playback_changed);
    assert!(!seek(rig, 180.).domain.playback_changed);
    rig.player.seekable = Some(false);
    assert!(!seek(rig, 1.).domain.playback_changed);
    rig.player.seekable = Some(true);
    assert_eq!(
        &rig.player.ops[before..],
        &[RecordedOp::Execute("SeekAbsolute(0)".into())]
    );
    use crate::playback::SessionPort;
    use iris_core::player::SessionEvent;
    assert!(!switch(rig, "720p"));
    rig.player.apply_update(&SessionEvent::Seek);
    assert!(!switch(rig, "720p"));
    rig.player.apply_update(&SessionEvent::Position(0.));
    assert!(!switch(rig, "unknown"));
    assert!(!switch(rig, "1080p"));
    assert!(switch(rig, "720p"));
    assert!(rig.ctrl.has_pending_resolve());
    assert!(!rig.ctrl.has_pending_media_load());
    assert!(!switch(rig, "480p"));
    assert!(rig.ctrl.notify_seek_advanced());
    assert!(!rig.ctrl.has_pending_resolve());
    assert!(rig.ctrl.window().has_active_stream_for(Some("demo.nas")));
    assert!(!rig.player.scoped.as_ref().unwrap().stream.is_cancelled());
    assert_wrong_variant_keeps_stream(rig, false);
    assert_eq!(initial_gen, rig.ctrl.generation().media);

    // Once the user has sought in the still-live stream, the timeout retry is stale.
    assert!(switch(rig, "720p"));
    let id = rig.ctrl.browse.pending_resolve.as_ref().unwrap().req_id;
    rig.ctrl
        .on_source_request_timeout(&mut rig.active_source, "demo.nas", id);
    assert!(rig.ctrl.can_retry_stream());
    rig.player.state.time_pos = 15.;
    assert!(!rig.ctrl.notify_seek_advanced());
    assert!(!rig.ctrl.can_retry_stream());
    assert!(rig.retry().is_none());

    // A timeout must not let a later retry reopen a stream that has since ended.
    assert!(switch(rig, "720p"));
    let request = rig.ctrl.browse.pending_resolve.as_ref().unwrap().req_id;
    rig.ctrl
        .on_source_request_timeout(&mut rig.active_source, "demo.nas", request);
    assert!(rig.ctrl.can_retry_stream());
    rig.player.state.ended = true;
    rig.ctrl
        .confirm_new_stream_item(&mut rig.player, &mut Default::default());
    assert!(!rig.ctrl.can_retry_stream());
    assert!(!switch(rig, "720p"));
    rig.player.state.ended = false;

    // The old stream can progress and be paused while the slow variant resolves.
    // Capture at handoff, then keep that exact position even after decoder failure.
    let original_playlist = rig.ctrl.stream.playlist_revision;
    rig.player.state.time_pos = 0.1;
    rig.player.state.paused = false;
    let old = rig.player.scoped.clone().unwrap();
    let before = rig.player.ops.len();
    assert!(switch(rig, "720p"));
    assert!(!old.stream.is_cancelled());
    rig.player.state.time_pos = 0.25;
    rig.player.state.paused = true;
    rig.poll_until("variant admitted", |rig| rig.ctrl.stream.opening.is_some());
    assert!(old.stream.is_cancelled());
    assert!(rig.player.state.paused);
    assert!(
        !rig.player.ops[before..]
            .iter()
            .any(|op| matches!(op, RecordedOp::ReleaseScoped | RecordedOp::Stop)),
        "a queued stop can overtake the replacement"
    );
    assert_ne!(initial_gen, rig.ctrl.generation().media);
    let mut failure = crate::playback::PlaybackEventReport {
        error_code: Some(-1),
        ..Default::default()
    };
    assert!(
        rig.ctrl
            .confirm_new_stream_item(&mut rig.player, &mut failure)
            .is_none()
    );
    assert!(failure.osd_messages.is_empty());
    assert!(rig.ctrl.active_stream_meta().is_none());
    assert!(!rig.ctrl.window().has_active_stream_for(None));
    assert!(rig.ctrl.can_retry_stream());
    assert!(!rig.ctrl.notify_seek_advanced());
    assert!(rig.ctrl.can_retry_stream());
    rig.player.state.time_pos = 0.;
    rig.player.state.paused = false;
    assert!(rig.retry().is_some());
    assert!(rig.ctrl.has_pending_media_load());
    rig.poll_until("variant retry admitted", |rig| {
        rig.ctrl.stream.opening.is_some()
    });
    let mut loaded = crate::playback::PlaybackEventReport::default();
    rig.player.simulate_loaded();
    loaded.changes.loaded = true;
    assert!(
        rig.ctrl
            .confirm_new_stream_item(&mut rig.player, &mut loaded)
            .is_none(),
        "switches are not new history entries"
    );
    assert_eq!(loaded.osd_messages, ["清晰度 · 1080P"]);
    assert_eq!(rig.ctrl.stream.playlist_revision, original_playlist);
    assert_eq!(rig.ctrl.playlist_position(Some(uri)), Some(("demo.nas", 0)));
    assert!(rig.player.state.paused);
    assert_eq!(
        rig.player
            .ops
            .iter()
            .filter(|op| matches!(op,
        RecordedOp::OpenScoped { uri: actual, resume: 0.25 } if actual == uri))
            .count(),
        2
    );
    assert_eq!(
        rig.ctrl
            .active_stream_meta()
            .unwrap()
            .active_variant
            .as_deref(),
        Some("1080p")
    );
    rig.settings.resume_playback = true;
}

#[test]
fn chapter_projection_stops_only_after_the_message_cannot_fit() {
    use iris_core::player::Chapter;

    for (n, width) in [(128, 20), (1000, 20), (3000, 0), (24, 4096)] {
        let chapters: Vec<_> = (0..n)
            .map(|i| Chapter {
                time: i as f64 / 8.,
                title: "a".repeat(width),
            })
            .collect();
        let rows = super::PluginController::api_chapters(&chapters);
        if width == 20 {
            assert_eq!(rows.len(), n);
        } else {
            assert!(rows.len() < n);
            assert!(serde_json::to_vec(&rows).unwrap().len() > iris_api::v2::MESSAGE_LIMIT);
        }
        for (i, row) in rows.iter().enumerate() {
            assert_eq!(row.start_ms.0, i as u64 * 125);
            assert_eq!(row.title, chapters[i].title);
        }
    }
}

#[test]
fn state_changed_tracks_listeners_and_meaningful_fields_without_copying_chapters() {
    use iris_core::player::{Chapter, Track, TrackKind};

    let mut rig = AppRig::new("state-fast-path");
    let now = Instant::now();
    let local_path = rig.dir.0.join("sample.mkv");
    rig.player.local_path = Some(local_path.clone());
    rig.player.uri = Some(MediaUri::Local(local_path));
    rig.player.loaded = true;
    rig.player.state.duration = 600.0;
    rig.player.state.time_pos = 10.0;
    rig.player.state.cache_end = Some(15.0);
    rig.player.state.volume = 80.0;
    rig.player.state.tracks = vec![Track {
        id: 1,
        kind: TrackKind::Sub,
        title: "External Sub".into(),
        lang: "en".into(),
        codec: "srt".into(),
        selected: true,
        external: true,
        external_path: None,
        is_text_codec: true,
    }];
    rig.player.state.chapters = [Chapter {
        time: 0.0,
        title: "Intro".into(),
    }]
    .into();

    let _ = rig.ctrl.broadcast_state_changed(test_context!(rig), now);
    assert!(rig.ctrl.last_state_snapshot.is_none());
    let zip = package_zip(
        "demo.watch",
        &[Capability::ReadState, Capability::ReadChapters],
        &[],
        &[],
        None,
        &build_routed_wat(&[], r#"{"ok":[]}"#),
    );
    rig.install_zip_dormant("demo.watch", &zip);
    let _ = rig.ctrl.broadcast_state_changed(test_context!(rig), now);
    let seeded = rig.ctrl.last_state_snapshot.clone().unwrap();
    assert!(seeded.fields.uri.is_some());
    assert!(std::sync::Arc::ptr_eq(
        &rig.player.state.chapters,
        &seeded.chapters
    ));
    assert!(seeded.fields.chapters.is_empty());
    assert!(seeded.message(false).chapters.is_empty());
    assert_eq!(seeded.message(true).chapters[0].title, "Intro");

    // Position and cache_duration jitter must keep `last_state_snapshot` unchanged.
    rig.player.state.time_pos = 123.45;
    rig.player.state.cache_end = Some(222.45);
    let _ = rig.ctrl.broadcast_state_changed(test_context!(rig), now);
    assert_eq!(rig.ctrl.last_state_snapshot.as_ref(), Some(&seeded));

    // Mutating each meaningful field must invalidate the fast path and update `last_state_snapshot`.
    fn assert_detects_change(
        rig: &mut AppRig,
        now: Instant,
        label: &str,
        mutate: impl FnOnce(&mut AppRig),
    ) {
        let before = rig.ctrl.last_state_snapshot.clone().unwrap();
        mutate(rig);
        let _ = rig.ctrl.broadcast_state_changed(test_context!(rig), now);
        let after = rig.ctrl.last_state_snapshot.clone().unwrap();
        assert!(
            before.changed(&after),
            "fast path missed meaningful change: {label}"
        );
    }

    assert_detects_change(&mut rig, now, "paused", |r| r.player.state.paused = true);
    assert_detects_change(&mut rig, now, "favorite", |r| {
        let u = r.player.uri.clone().unwrap();
        r.store.toggle_favorite(&u);
    });
    assert_detects_change(&mut rig, now, "track selected", |r| {
        r.player.state.tracks[0].selected = false
    });
    assert_eq!(
        rig.ctrl.last_state_snapshot.as_ref().unwrap().fields.tracks[0].title,
        "External Sub",
        "track update while identity is reused must preserve external track titles on public files"
    );
    assert_detects_change(&mut rig, now, "chapter title", |r| {
        std::sync::Arc::make_mut(&mut r.player.state.chapters)[0].title = "Opening".into();
    });
    assert_detects_change(&mut rig, now, "private identity", |r| {
        r.player.share_identity = false
    });
    assert_detects_change(&mut rig, now, "fullscreen", |r| {
        r.ctrl.set_window_fullscreen(true)
    });
    assert_detects_change(&mut rig, now, "queue_len", |r| {
        r.ctrl.workspace_meta_mut().queue_len = 3
    });
    assert_detects_change(&mut rig, now, "video_fps", |r| {
        r.ctrl.workspace_meta_mut().video_fps = Some(23.976);
    });
    assert_detects_change(&mut rig, now, "on_eof", |r| {
        r.ctrl.workspace_meta_mut().on_eof = iris_core::settings::OnEof::RepeatAll;
    });

    // Clearing via broadcast_media_closed clears cached `last_state_snapshot`.
    let _ = rig.ctrl.broadcast_media_closed(test_context!(rig), now);
    assert!(rig.ctrl.last_state_snapshot.is_none());

    // Notice::Uninstalled marks presets_changed = true and respects English locale toast.
    rig.ctrl.set_locale(iris_core::locale::UiLocale::En);
    let uninstall_report = iris_plugin_host::PollReport {
        notices: vec![iris_plugin_host::Notice::Uninstalled("vendor.gone".into())],
        ..Default::default()
    };
    let out = rig
        .ctrl
        .apply_poll_report(&mut test_context!(rig), uninstall_report, now);
    assert!(out.domain.presets_changed);
    assert!(out.effects.iter().any(|e| matches!(
        e,
        PluginSideEffect::ShowToast { message, .. } if message == "Removed plugin vendor.gone"
    )));
}

#[test]
fn stop_playback_advances_media_cancels_pending_resolve_and_clears_stream_meta() {
    use crate::plugins::{ActiveStreamMeta, PendingIntentKind, ScopedPendingIntent};

    let empty = command_reply(Vec::new());
    let stop_reply = command_reply(vec![HostCommand::StopPlayback]);
    let wat = build_routed_wat(&[(b"stop_now", &stop_reply)], &empty);
    let zip = package_zip(
        "demo.stopper",
        &[Capability::ControlPlayback],
        &[command_spec("stop_now", "Stop")],
        &[],
        None,
        &wat,
    );
    let mut rig = AppRig::new("stop-playback-cleanup");
    rig.install_zip("demo.stopper", &zip);
    let stopped_clip = rig.dir.0.join("stopped_clip.mkv");
    std::fs::write(&stopped_clip, b"video").unwrap();
    rig.player.progress = Some(crate::plugins::PlayerProgress::Local {
        path: stopped_clip.clone(),
        pos: 77.0,
        dur: 200.0,
        eof: false,
    });

    let now = Instant::now();
    let installed = rig
        .ctrl
        .list()
        .iter()
        .find(|p| p.id == "demo.stopper")
        .unwrap()
        .installed
        .clone()
        .unwrap();
    let gen_before = rig.ctrl.generation();
    rig.ctrl.stream.active_stream_meta = Some(ActiveStreamMeta {
        resolved_child: None,
        folder_id: None,
        details: None,
        plugin_id: Some("demo.stopper".into()),
        source_id: Some("feed".into()),
        entry_id: Some("ep1".into()),
        variants: Vec::new(),
        active_variant: None,
    });
    rig.ctrl.enqueue_pending_intent(ScopedPendingIntent {
        plugin_id: "demo.stopper".into(),
        installation_id: installed.installation_id.clone(),
        content_digest: installed.digest,
        generation: gen_before,
        kind: PendingIntentKind::ResolveUrl {
            url: "https://example.com/v/1".into(),
        },
        created_at: now,
    });
    assert!(!rig.ctrl.pending_intents().is_empty());

    let _ = rig
        .ctrl
        .invoke_command(test_context!(rig), "demo.stopper", "stop_now", now);
    let mut saw_stopped = false;
    let mut saw_cancelled = false;
    let mut saw_stream_meta_cleared = false;
    wait_until("StopPlayback advances media and cleans up", || {
        let out = rig.poll(Instant::now());
        saw_stopped |= out.effects.contains(&PluginSideEffect::PlaybackStopped);
        saw_cancelled |= out.effects.contains(&PluginSideEffect::MediaLoadCancelled);
        saw_stream_meta_cleared |= out.domain.stream_meta_cleared;
        saw_stopped
    });
    assert!(saw_cancelled);
    assert!(saw_stream_meta_cleared);
    assert!(rig.ctrl.generation().media.0 > gen_before.media.0);
    assert!(rig.ctrl.pending_intents().is_empty());
    assert!(rig.ctrl.active_stream_meta().is_none());
    assert!(rig.player.ops.contains(&RecordedOp::Stop));
    assert_eq!(
        iris_core::store::Store::load_from_dir(&rig.dir.0).resume_path(&stopped_clip),
        77.0,
        "StopPlayback must flush playback progress to records.tsv before stopping"
    );

    // CORE-31: `sync_media_open_state` also clears stale `active_stream_meta` when no scoped stream exists.
    rig.ctrl.stream.active_stream_meta = Some(ActiveStreamMeta {
        resolved_child: None,
        folder_id: None,
        details: None,
        plugin_id: Some("demo.stopper".into()),
        source_id: None,
        entry_id: None,
        variants: Vec::new(),
        active_variant: None,
    });
    rig.ctrl.sync_media_open_state(&rig.player, false);
    assert!(rig.ctrl.active_stream_meta().is_none());

    // CORE-31: `advance_media` clears `active_stream_meta` and flags `stream_meta_cleared`.
    rig.ctrl.stream.active_stream_meta = Some(ActiveStreamMeta {
        resolved_child: None,
        folder_id: None,
        details: None,
        plugin_id: Some("demo.stopper".into()),
        source_id: None,
        entry_id: None,
        variants: Vec::new(),
        active_variant: None,
    });
    let (_, adv_out) = rig.ctrl.advance_media(&mut rig.player);
    assert!(adv_out.domain.stream_meta_cleared);
    assert!(rig.ctrl.active_stream_meta().is_none());
}

#[test]
fn dormant_wasm_manifest_theme_preserves_mode_and_shell_hints_until_disabled() {
    use iris_api::{ThemeMode, UiShellSpec, UiThemeSpec};
    use iris_plugin_host::PluginStatus;

    let empty = command_reply(Vec::new());
    let wat = build_routed_wat(&[], &empty);
    let theme = UiThemeSpec {
        name: Some("Paper Light".into()),
        mode: Some(ThemeMode::Light),
        accent: Some("#2563eb".into()),
        shell: Some(UiShellSpec {
            hide_dividers: Some(true),
            floating_dock_max_width: Some(640.0),
            dock_margin: Some(14.0),
        }),
        ..UiThemeSpec::default()
    };
    let zip = package_zip(
        "demo.dormant_theme",
        &[Capability::UiTheme],
        &[],
        &[],
        Some(theme),
        &wat,
    );

    let mut rig = AppRig::new("dormant-theme-hints");
    rig.install_zip_dormant("demo.dormant_theme", &zip);

    // Confirm the Wasm plugin is genuinely Dormant with `binding == None`.
    let info = rig
        .ctrl
        .list()
        .iter()
        .find(|p| p.id == "demo.dormant_theme")
        .unwrap();
    assert_eq!(info.status, PluginStatus::Dormant);
    assert!(info.binding.is_none());

    let _ = rig.ctrl.select_theme("plugin:demo.dormant_theme");
    let summary = rig
        .ctrl
        .active_theme_summary()
        .expect("dormant manifest theme must populate active_theme_summary");
    assert_eq!(summary.mode, Some(ThemeMode::Light));
    let shell = summary.shell.as_ref().expect("shell hints preserved");
    assert_eq!(shell.hide_dividers, Some(true));
    assert_eq!(shell.floating_dock_max_width, Some(640.0));
    assert_eq!(shell.dock_margin, Some(14.0));

    // Disabling the plugin must immediately invalidate the cached manifest theme summary.
    let _ = rig.ctrl.toggle_plugin_enabled(
        test_context!(rig),
        "demo.dormant_theme",
        false,
        Instant::now(),
    );
    rig.poll_until("dormant theme disabled invalidates summary", |rig| {
        rig.ctrl.active_theme_summary().is_none()
    });
}

#[test]
fn consent_error_propagates_modal_changed_busy_review_never_expires_and_reset_cancels_modal() {
    use iris_plugin_host::ReviewSummary;
    use std::sync::Arc;
    use std::time::Duration;

    use crate::plugins::consent::{ActiveReview, HostConsentState, REVIEW_EXPIRY};
    use crate::plugins::modal::PluginModalState;

    // 1. Busy review must NOT expire while `consent_busy` holds its id, and `on_request_error`
    //    must report `modal_changed = true` when closing the active review sheet.
    let mut rig = AppRig::new("consent-busy-and-modal-reset");
    let empty = command_reply(Vec::new());
    let wat = build_routed_wat(&[], &empty);
    let zip = package_zip(
        "demo.consent_guard",
        &[Capability::UiTheme],
        &[],
        &[],
        None,
        &wat,
    );
    let pkg_path = rig.dir.0.join("demo.consent_guard.irisplugin");
    std::fs::write(&pkg_path, &zip).unwrap();
    let _ = rig.ctrl.review_package_path(pkg_path);
    rig.poll_until("review summary arrives", |rig| {
        rig.ctrl.review_summary().is_some()
    });
    let summary: Arc<ReviewSummary> = Arc::clone(rig.ctrl.review_summary().unwrap());

    // Even a plugin failure with the same numeric ID is not a review failure.
    // Only the host's own failure can dismiss this review or clear its busy flag.
    rig.ctrl.consent.consent_busy.insert(summary.id);
    for plugin in [Some("demo.other"), None] {
        let out = rig.ctrl.apply_poll_report(
            &mut test_context!(rig),
            iris_plugin_host::PollReport {
                notices: vec![iris_plugin_host::Notice::Error {
                    plugin: plugin.map(str::to_owned),
                    request: Some(summary.id),
                    code: iris_api::v2::ErrorCode::IoError,
                    message: None,
                }],
                ..Default::default()
            },
            Instant::now(),
        );
        assert_eq!(out.domain.consent_changed, plugin.is_none());
        assert_eq!(rig.ctrl.is_consent_busy(summary.id), plugin.is_some());
        assert_eq!(rig.ctrl.review_summary().is_some(), plugin.is_some());
    }

    let created = Instant::now();
    let mut consent = HostConsentState {
        review: Some(ActiveReview {
            summary: summary.clone(),
            created_at: created,
            keep_identity: false,
            selected: Default::default(),
        }),
        ..Default::default()
    };
    consent.consent_busy.insert(summary.id);
    let mut modal = PluginModalState::default();

    // Even well past `REVIEW_EXPIRY`, busy approval must NOT auto-dismiss the review.
    let reconcile_out = consent.reconcile(
        rig.ctrl.window(),
        rig.ctrl.generation(),
        false,
        &mut modal,
        created + REVIEW_EXPIRY + Duration::from_secs(30),
    );
    assert!(!reconcile_out.domain.consent_changed && !reconcile_out.domain.modal_changed);
    assert!(consent.review.is_some());

    // RequestError for that review clears it and signals BOTH `consent_changed` and `modal_changed`.
    let (err_consent, err_modal) = consent.on_request_error(
        summary.id,
        iris_api::v2::ErrorCode::Internal,
        true,
        &mut modal,
    );
    assert!(err_consent && err_modal);
    assert!(consent.review.is_none());
    assert!(modal.take_focus_pending());

    // 2. `reset_theme_plugins_and_modals` resets `modal` via `on_cancel()` (clearing owner/submitting/feedback).
    let _ = rig.ctrl.modal.begin_submit(1, BTreeMap::new());
    assert!(rig.ctrl.modal.is_submitting(1));
    assert!(rig.ctrl.modal.fail_submission_for(1, Some("failed")));
    assert_eq!(rig.ctrl.modal.error(), Some("failed"));
    let _ = rig.ctrl.reset_theme_plugins_and_modals(
        &mut rig.player,
        &mut rig.store,
        &mut rig.settings,
        &mut rig.active_source,
        Instant::now(),
    );
    assert!(!rig.ctrl.modal.is_submitting(1));
    assert!(rig.ctrl.modal.error().is_none());
    assert!(rig.ctrl.modal.take_focus_pending());
}

#[test]
fn annotation_media_changed_detaches_cancelled_read_so_next_media_edit_succeeds() {
    use iris_core::store::AnnotationEdit;

    let mut rig = AppRig::new("annotation-detach-read");
    let photo_a = rig.dir.0.join("a.jpg");
    let photo_b = rig.dir.0.join("b.jpg");
    std::fs::write(&photo_a, b"a").unwrap();
    std::fs::write(&photo_b, b"b").unwrap();

    rig.player.local_path = Some(photo_a.clone());
    rig.player.uri = Some(MediaUri::Local(photo_a));
    rig.player.loaded = true;

    // Start a read job on photo A.
    let read_job = rig
        .ctrl
        .begin_host_annotation(&rig.player, &rig.store, None)
        .expect("read starts")
        .expect("pending read job");
    let read_id = read_job.job_id;
    assert!(!read_job.cancel.is_cancelled());

    // Switch media -> `advance_media()` cancels AND detaches the in-flight read immediately.
    let (ok, _) = rig.ctrl.advance_media(&mut rig.player);
    assert!(ok);
    assert!(read_job.cancel.is_cancelled());

    // Immediate edit on photo B MUST succeed without failing as "Annotations are saving".
    rig.player.local_path = Some(photo_b.clone());
    rig.player.uri = Some(MediaUri::Local(photo_b));
    let edit_job = rig
        .ctrl
        .begin_host_annotation(
            &rig.player,
            &rig.store,
            Some(AnnotationEdit::Rating { rating: 5 }),
        )
        .expect("edit on next media must not be blocked by detached read")
        .expect("pending edit job");
    let edit_id = edit_job.job_id;
    assert_ne!(read_id, edit_id);

    // Late completion of the detached read's `read_id` is fenced out and does NOT clear `edit_job`.
    let (stale_refresh, stale_out) = rig.ctrl.finish_host_annotation(
        &mut rig.store,
        read_id,
        false,
        Err(iris_api::v2::ErrorCode::Cancelled),
    );
    assert!(!stale_refresh);
    assert!(stale_out.effects.is_empty());
    // Edit slot is still occupied (`edit_job` protected from overlapping saves).
    assert!(
        rig.ctrl
            .begin_host_annotation(
                &rig.player,
                &rig.store,
                Some(AnnotationEdit::Rating { rating: 3 }),
            )
            .is_err()
    );

    // Completing the active edit settles cleanly.
    let (res, _lease) = edit_job.host_job.run(
        &edit_job.target,
        &edit_job.uri,
        edit_job.edit.as_ref(),
        &edit_job.cancel,
    );
    let (_refresh, _out) = rig
        .ctrl
        .finish_host_annotation(&mut rig.store, edit_id, true, res);
    assert!(
        rig.ctrl
            .begin_host_annotation(&rig.player, &rig.store, None)
            .is_ok()
    );
}

#[test]
fn plugins_cannot_read_private_or_external_audio() {
    use super::queries::readable_audio_track;
    use iris_core::player::{Track, TrackKind};
    let mut player = support::FakePlayer::default();
    player.state.tracks = vec![Track {
        id: 2,
        kind: TrackKind::Audio,
        title: String::new(),
        lang: String::new(),
        codec: String::new(),
        selected: true,
        external: false,
        external_path: None,
        is_text_codec: false,
    }];
    let mut settings = iris_core::settings::Settings::default();
    assert_eq!(readable_audio_track(&player, &settings), Some(2));
    player.state.tracks[0].external = true;
    assert_eq!(readable_audio_track(&player, &settings), None);
    player.state.tracks[0].external = false;
    player.share_identity = false;
    assert_eq!(readable_audio_track(&player, &settings), None);
    player.share_identity = true;
    settings.privacy_mode = true;
    assert_eq!(readable_audio_track(&player, &settings), None);
}

#[test]
fn plugin_screenshots_allow_clipboard_only_for_user_initiated_events() {
    let mut rig = AppRig::new("screenshot-gesture");
    let response = command_reply(vec![HostCommand::TakeScreenshot]);
    let wat = build_routed_wat(&[(b"shot_now", &response)], r#"{"ok":[]}"#);
    let pid = "demo.screenshot";
    let zip = package_zip(
        pid,
        &[Capability::ControlPlayback, Capability::UiSidebar],
        &[],
        &[],
        None,
        &wat,
    );
    rig.install_zip(pid, &zip);

    // A view timer and a widget click send the same Action to the guest.
    // Both can save the screenshot, but only a click can copy the pixels.
    for clicked in [false, true] {
        let ctx = test_context!(rig);
        if clicked {
            rig.ctrl
                .invoke_widget_action(ctx, pid, "shot_now", None, Instant::now());
        } else {
            rig.ctrl
                .fire_view_timer_tick(ctx, pid, "shot_now", Instant::now());
        }
        wait_until("screenshot effect", || {
            rig.poll(Instant::now()).effects.iter().any(|effect| {
                let PluginSideEffect::TakeScreenshot { allow_clipboard } = effect else {
                    return false;
                };
                assert_eq!(*allow_clipboard, clicked);
                true
            })
        });
    }
}

#[test]
fn wasm_queue_indices_cannot_follow_a_reordered_row() {
    use iris_core::catalog::QueueItem;
    use iris_core::library::Kind;

    let now = Instant::now();
    let mut rig = AppRig::new("wasm-queue");
    let response = command_reply(vec![
        HostCommand::QueuePlayIndex { index: 1 },
        HostCommand::QueueRemove { index: 1 },
    ]);
    let fallback = command_reply(vec![]);
    let wat = build_routed_wat(&[(b"queuecmd", &response)], &fallback);
    let pid = "demo.queue";
    let zip = package_zip(
        pid,
        &[Capability::ControlPlayback],
        &[command_spec("queuecmd", "Queue")],
        &[],
        None,
        &wat,
    );
    rig.install_zip(pid, &zip);
    let dir = support::TempDir::new("model-queue");
    let mut app = playback_model(&dir, now);
    std::mem::swap(&mut app.plugins, &mut rig.ctrl);
    let [a, b, c] = ["A", "B", "C"].map(|title| {
        let path = dir.0.join(format!("{title}.mp4"));
        std::fs::write(&path, b"stub").unwrap();
        QueueItem::new(MediaUri::Local(path), title, Kind::Video)
    });
    app.playback_mut().session_mut().uri = Some(a.uri.clone());
    app.insert_queue_items(vec![a.clone(), b.clone(), c.clone()], None, false);
    app.select_manual_queue();
    let _ = app.broadcast_plugin_queue_changed(Instant::now());
    let before = app.plugins().last_queue_event.unwrap();

    assert_eq!(before.current_index, Some(0));
    let original = app
        .playlist_view()
        .queue_target(before.revision, 1)
        .unwrap();
    assert_eq!(original.uri(), &b.uri);
    let mut effects = app.invoke_plugin_command(pid, "queuecmd", now).effects;
    // Swap B and C before polling the actual Wasm reply. No snapshot
    // field visible to the plugin has changed.
    assert!(app.move_queue_item(1, 2));
    app.broadcast_plugin_queue_changed(Instant::now());
    let after = app.plugins().last_queue_event.unwrap();
    assert_eq!(
        before,
        super::QueueEventDigest {
            revision: before.revision,
            ..after
        }
    );
    assert_ne!(before.revision, after.revision);
    assert!(!app.playlist_view().matches_row(&original));
    for (expected, current) in [(before, false), (after, true)] {
        wait_until("Wasm queue commands", || {
            effects.extend(app.poll_plugins(Instant::now()).0.effects);
            effects
                .iter()
                .any(|e| matches!(e, PluginSideEffect::QueueRemove { .. }))
        });
        let mut seen = 0;
        for effect in effects.drain(..) {
            if let PluginSideEffect::QueuePlayIndex { revision, index }
            | PluginSideEffect::QueueRemove { revision, index } = effect
            {
                assert_eq!((revision, index), (expected.revision, 1));
                let key = app.playlist_view().queue_target(revision, index);
                assert_eq!(key.as_ref().map(|k| k.uri()), current.then_some(&c.uri));
                seen += 1;
            }
        }
        assert_eq!(seen, 2);
        if !current {
            effects = app
                .invoke_plugin_command(pid, "queuecmd", Instant::now())
                .effects;
        }
    }
    app.shutdown_plugins();
}

#[test]
fn dirty_sources_preserves_active_plugin_catalog_unless_descriptor_or_availability_changes() {
    let (_server, mut rig) = nas_fixture();
    rig.poll_until("sources registered", |rig| {
        !rig.ctrl.window().media_sources().is_empty()
    });
    let now = Instant::now();
    let (started, _) = rig.ctrl.browse_source(
        &mut rig.active_source,
        SourceBrowseParams {
            plugin_id: "demo.nas",
            source_id: "nas",
            folder_id: None,
            page: None,
            query: None,
        },
        now,
    );
    assert!(started);
    rig.poll_until(
        "initial source page",
        |rig| matches!(&rig.active_source, ActiveSource::Plugin(ps) if !ps.loading),
    );

    // 1. A `dirty.sources` report while the active plugin source descriptor is unchanged
    //    must NOT falsely mark `domain.catalog_changed`.
    let dirty = iris_plugin_host::DirtySlots {
        sources: true,
        ..Default::default()
    };
    let noop_out = rig.ctrl.apply_poll_report(
        &mut test_context!(rig),
        iris_plugin_host::PollReport {
            dirty,
            ..Default::default()
        },
        now,
    );
    assert!(!noop_out.domain.catalog_changed);
    assert!(!noop_out.domain.locations_reloaded);

    // 2. When the active source's descriptor metadata actually drifted, `reconcile_active_source`
    //    marks `domain.catalog_changed = true` and resyncs it.
    if let ActiveSource::Plugin(ps) = &mut rig.active_source {
        ps.source_name = "Stale Title".into();
    }
    let meta_out = rig.ctrl.apply_poll_report(
        &mut test_context!(rig),
        iris_plugin_host::PollReport {
            dirty,
            ..Default::default()
        },
        now,
    );
    assert!(meta_out.domain.catalog_changed);
    assert!(matches!(&rig.active_source, ActiveSource::Plugin(ps) if ps.source_name == "NAS"));
}
