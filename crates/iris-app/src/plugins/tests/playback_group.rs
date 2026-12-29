//! A multi-page Wasm source and authorized loopback stream, with no external media.
use crate::test_support::{command_reply, command_spec};
use std::sync::Arc;
use std::time::Instant;

use iris_api::v2::{
    Capability, HostCommand, Id,
    source::{PlaybackStart, SourceDescriptor},
};
use serde_json::json;

use super::{
    AppRig, LoopbackMediaServer, PluginSideEffect, SOURCE_TIMEOUT, build_routed_wat, package_zip,
    wait_until,
};

const PLUGIN: &str = "demo.multi";

fn reply(cmd: HostCommand) -> String {
    command_reply(vec![cmd])
        .replace("999999991", "{{REQ}}")
        .replace("999999992", "{{GRANT}}")
}

fn page(entries: serde_json::Value, next: Option<&str>) -> String {
    reply(HostCommand::ProvideSourcePage {
        request_id: Id(999_999_991),
        page: Box::new(
            serde_json::from_value(json!({
                "source_id":"album", "folder_id":"disc", "revision":"snapshot-1", "title":"Album",
                "entries":entries,"next_page":next
            }))
            .unwrap(),
        ),
    })
}

fn first_page(
    server: &LoopbackMediaServer,
    first: &str,
    more: &[(&[u8; 8], &str)],
) -> (AppRig, u64) {
    let opened = reply(HostCommand::SetSources {
        sources: vec![SourceDescriptor {
            id: "album".into(),
            name: "Album".into(),
            ..Default::default()
        }],
    });
    let auth = reply(HostCommand::RequestOrigin {
        request_id: Id(1),
        origin: server.url.clone(),
    });
    let resolve = |entry: &str, title: &str| {
        reply(HostCommand::ResolveStream {
            request_id: Id(999_999_991),
            media: Box::new(
                serde_json::from_value(json!({
                    "stream":{"source_id":"album","entry_id":entry,"title":title,"kind":"audio",
                        "source":{"mode":"direct_http","primary":{
                            "url":format!("{}/song",server.url),"origin_grant":"999999992"
                        }}},
                    "details":{"collection":"Collection"}
                }))
                .unwrap(),
            ),
        })
    };
    let a = resolve("song-A", "Resolved A");
    let b = resolve("song-B", "Resolved B");
    let queue = reply(HostCommand::QueueAdd {
        items: serde_json::from_value(json!([
            {"source_id":"album","entry_id":"song-B","title":"B","kind":"audio",
             "details":{"creator":"Queue artist","collection":"Queue album",
                "cover":{"url":format!("{}/cover",server.url),"origin_grant":"999999992"},
                "cover_revision":"q-cover"},
             "variants":[{"id":"alternate","label":"Alternate"}]},
            {"source_id":"album","entry_id":"song-A","title":"A","kind":"audio"}
        ]))
        .unwrap(),
        play_next: true,
    });
    let mut rules = more.to_vec();
    rules.extend([
        (b"w_opened", opened.as_str()),
        (b"auth_org", auth.as_str()),
        (b"add_demo", queue.as_str()),
        (b"ce_brows", first),
        (b"\"song-B\"", b.as_str()),
        (b"ce_resol", a.as_str()),
    ]);
    let wat = build_routed_wat(&rules, r#"{"ok":[]}"#);
    let zip = package_zip(
        PLUGIN,
        &[
            Capability::MediaSource,
            Capability::ControlPlayback,
            Capability::NetHttp,
            Capability::UiModal,
        ],
        &["auth_org", "add_demo"].map(|id| command_spec(id, id)),
        &[],
        None,
        &wat,
    );
    let mut rig = AppRig::new("playback-group");
    rig.install_zip(PLUGIN, &zip);
    rig.authorize_loopback_origin(PLUGIN, "auth_org");
    let visit = rig.ctrl.catalog_visits.open_visit(crate::NewCatalogVisit {
        plugin_id: PLUGIN.into(),
        provider_installation_id: rig.ctrl.plugin_identity(PLUGIN).unwrap().0.into(),
        source_id: "album".into(),
        folder_id: Some("disc".into()),
        sort: Some("order".into()),
        ..Default::default()
    });
    rig.ctrl.browse_visit(visit, None, Instant::now());
    rig.poll_until("first album page", |rig| {
        rig.ctrl.catalog_visits.visit(visit).unwrap().next_cursor() == Some("cursor02")
    });
    (rig, visit)
}

fn group_visit() -> (LoopbackMediaServer, AppRig, u64, crate::CatalogEntryKey) {
    let server = LoopbackMediaServer::start(b"media-fixture".to_vec());
    let first = page(
        json!([
            {"kind":"folder","id":"folder","name":"Folder"},
            {"kind":"audio","id":"row-1","name":"A1","playback_id":"song-A"},
            {"kind":"audio","id":"row-2","name":"B","playback_id":"song-B"},
            {"kind":"audio","id":"hidden","name":"Hidden","details":{"unavailable_reason":"missing"}}
        ]),
        Some("cursor02"),
    );
    let last = page(
        json!([
            {"kind":"audio","id":"row-2","name":"B","playback_id":"song-B"},
            {"kind":"audio","id":"row-3","name":"A2","playback_id":"song-A","details":{
                "creator":"Creator","cover":{"url":format!("{}/cover",server.url),"origin_grant":"999999992"},
                "cover_revision":"cover-1"
            }}
        ]),
        None,
    );
    let (mut rig, visit) = first_page(&server, &first, &[(b"cursor02", &last)]);
    rig.ctrl
        .browse_visit(visit, Some("cursor02".into()), Instant::now());
    rig.poll_until("last album page", |rig| {
        rig.ctrl.catalog_visits.visit(visit).unwrap().is_exhausted()
    });
    let key = rig
        .ctrl
        .catalog_visits
        .visit(visit)
        .unwrap()
        .entries
        .last()
        .unwrap()
        .key
        .clone();
    assert_eq!(key.entry_id, "row-3");
    (server, rig, visit, key)
}

fn loaded_group() -> (LoopbackMediaServer, AppRig) {
    let (server, mut rig, visit, key) = group_visit();
    let before = rig.ctrl.playlist_revision();
    rig.ctrl.begin_playback_group(
        &mut rig.player,
        visit,
        &key,
        Some(PlaybackStart::Beginning),
        Instant::now(),
    );
    assert_eq!(rig.ctrl.playback_group_progress(), Some(0));
    rig.ctrl.catalog_visits.close_visit(visit);
    rig.poll_until(
        "complete album starts resolving independently of the closed tab",
        |rig| rig.ctrl.stream.opening.is_some(),
    );
    assert_eq!(rig.ctrl.playback_group_progress(), Some(3));
    assert_eq!(rig.ctrl.playlist_revision(), before);
    assert!(rig.ctrl.stream.group_source.is_none());
    assert!(rig.confirm_loaded());
    assert_eq!(rig.ctrl.playback_group_progress(), None);
    let source = rig.ctrl.stream.group_source.as_ref().unwrap();
    assert_eq!(source.revision.as_deref(), Some("snapshot-1"));
    assert_ne!(rig.ctrl.playlist_revision(), before);
    (server, rig)
}

#[test]
fn visit_page_timeout_cannot_discard_a_committed_continuation() {
    let server = LoopbackMediaServer::start(vec![]);
    let first = page(json!([]), Some("cursor02"));
    let last = page(json!([{"kind":"audio","id":"song-A","name":"A"}]), None);
    let (mut rig, id) = first_page(&server, &first, &[(b"cursor02", &last)]);
    let view = rig
        .ctrl
        .catalog_visits
        .visit(id)
        .unwrap()
        .page_view()
        .unwrap();
    let now = Instant::now();
    let out = rig.ctrl.browse_visit(id, Some("cursor02".into()), now);
    let [
        PluginSideEffect::ScheduleBrowseTimeout {
            request_id,
            timeout,
            ..
        },
    ] = out.effects.as_slice()
    else {
        panic!("expected a continuation timeout")
    };
    wait_until("host accepted the visit page", || {
        rig.ctrl.window().next_page(PLUGIN, view, "never-issued")
            == Err(iris_api::v2::ErrorCode::StaleHandle)
    });
    let timer = rig
        .ctrl
        .on_source_request_timeout(&mut rig.active_source, PLUGIN, *request_id);
    assert!(!timer.domain.workbench_region_changed);
    let _ = rig.poll(now + *timeout);
    let visit = rig.ctrl.catalog_visits.visit(id).unwrap();
    assert!(visit.is_exhausted() && !visit.loading());
    assert_eq!(visit.entries[0].entry.id, "song-A");
    assert!(visit.page_view().is_none());
}

#[test]
fn visit_retains_directory_metadata_once_and_only_pages_adding_rows() {
    let server = LoopbackMediaServer::start(vec![]);
    let metadata = |cursor: &str, title: &str| {
        let page = json!({
            "source_id":"album", "folder_id":"disc", "revision":"snapshot-1", "title":"Album",
            "entries":[], "next_page":cursor,
            "siblings":[{"kind":"folder", "id":"disc", "name":title}]
        });
        reply(HostCommand::ProvideSourcePage {
            request_id: Id(999_999_991),
            page: Box::new(serde_json::from_value(page).unwrap()),
        })
    };
    let first = metadata("cursor02", "Season");
    let repeated = metadata("cursor03", "Other");
    let last = page(json!([{"kind":"audio","id":"song-A","name":"A"}]), None);
    let (mut rig, id) = first_page(
        &server,
        &first,
        &[(b"cursor02", &repeated), (b"cursor03", &last)],
    );
    let preview = rig.ctrl.catalog_visits.visit(id).unwrap().clone();
    for (cursor, expected) in [("cursor02", 1), ("cursor03", 2)] {
        rig.ctrl
            .browse_visit(id, Some(cursor.into()), Instant::now());
        rig.poll_until("continuation accepted", |rig| {
            let v = rig.ctrl.catalog_visits.visit(id).unwrap();
            !v.loading() && v.error().is_none() && v.next_cursor() != Some(cursor)
        });
        let v = rig.ctrl.catalog_visits.visit(id).unwrap();
        assert_eq!(v.siblings[0].name, "Season");
        assert_eq!(v.retained_page_count(), expected);
    }
    assert!(rig.ctrl.catalog_visits.close_visit(id));
    assert_eq!(preview.retained_page_count(), 1);
    assert!(preview.binding(&rig.ctrl).is_some());
}

#[test]
fn playlist_buttons_preview_the_committed_shuffle_round_without_advancing_it() {
    let (_server, mut rig) = loaded_group();
    let current = rig.player.uri.as_ref();
    let plan = rig.ctrl.stream.playlist_shuffle.clone();
    assert_eq!(&plan.order()[..], &[0, 2, 1]);
    let unavailable =
        Some(serde_json::from_value(json!({"unavailable_reason":"missing"})).unwrap());
    rig.ctrl.stream.playlist[1].details = unavailable;
    rig.ctrl.stream.playlist_current = Some(0);
    assert!(!rig.ctrl.can_step_playlist(current, 1, false));
    assert!(rig.ctrl.can_step_playlist(current, 1, true));
    rig.ctrl.stream.playlist_current = Some(2);
    assert!(rig.ctrl.can_step_playlist(current, 1, false));
    assert!(!rig.ctrl.can_step_playlist(current, 1, true));
    assert!(!rig.ctrl.can_step_playlist(current, -1, false));
    assert!(rig.ctrl.can_step_playlist(current, -1, true));
    assert_eq!(rig.ctrl.stream.playlist_shuffle, plan);
}

#[test]
fn manual_next_returns_from_a_cut_in_to_a_single_occurrence() {
    use crate::catalog::{StepAction, StepOptions};
    use iris_core::{catalog::QueueItem, library::Kind, media_uri::MediaUri};

    let server = LoopbackMediaServer::start(b"media-fixture".to_vec());
    let first = page(
        json!([{"kind":"audio","id":"row-1","name":"A1","playback_id":"song-A"}]),
        Some("cursor02"),
    );
    let last = page(json!([]), None);
    let (mut rig, id) = first_page(&server, &first, &[(b"cursor02", &last)]);
    let key = rig.ctrl.catalog_visits.visit(id).unwrap().entries[0]
        .key
        .clone();
    rig.ctrl
        .begin_playback_group(&mut rig.player, id, &key, None, Instant::now());
    rig.poll_until("solo album", |rig| rig.ctrl.stream.opening.is_some());
    assert!(rig.confirm_loaded());
    assert_eq!(rig.ctrl.playlist().len(), 1);
    let mut catalog = rig.catalog();
    let anchor = rig.player.uri.clone().unwrap();
    let cut = MediaUri::Local("interlude.mp3".into());
    let next =
        |catalog: &mut crate::catalog::CatalogController, rig: &mut AppRig, current: &MediaUri| {
            catalog.step(
                &mut rig.ctrl,
                &mut rig.player,
                &rig.settings,
                Some(current),
                StepOptions {
                    delta: 1,
                    wrap: true,
                    shuffle: true,
                },
                Instant::now(),
            )
        };
    assert!(!catalog.can_step_media(&rig.ctrl, Some(&anchor), 1, true));
    assert!(catalog.push_queue_item(QueueItem::new(cut.clone(), "Cut", Kind::Audio)));
    assert!(
        matches!(next(&mut catalog, &mut rig, &anchor), StepAction::OpenMediaUri {uri, ..} if uri == cut)
    );
    rig.player.uri = Some(cut.clone());
    catalog.record_media_opened(Some(cut.clone()), false, None);
    assert!(catalog.can_step_media(&rig.ctrl, Some(&cut), 1, true));
    assert!(matches!(
        next(&mut catalog, &mut rig, &cut),
        StepAction::PluginPlaylist(_)
    ));
    rig.poll_until("return to solo album", |rig| {
        rig.ctrl.stream.opening.is_some()
    });
    assert!(rig.confirm_loaded());
    assert_eq!(rig.player.uri.as_ref(), Some(&anchor));
    assert!(!catalog.can_step_media(&rig.ctrl, Some(&anchor), 1, true));
}

#[test]
fn playback_group_keeps_occurrences_and_transfers_summary_budget_only_on_loaded() {
    let (_server, mut rig) = loaded_group();
    assert_eq!(rig.ctrl.stream.playlist_current, Some(2));
    assert_eq!(
        rig.ctrl.stream.playlist_start,
        Some(PlaybackStart::Beginning)
    );
    let entries: Vec<_> = rig
        .ctrl
        .playlist()
        .iter()
        .map(|row| row.entry_id.as_str())
        .collect();
    assert_eq!(entries, ["song-A", "song-B", "song-A"]);
    let details = rig
        .ctrl
        .active_stream_meta()
        .unwrap()
        .details
        .as_ref()
        .unwrap();
    assert_eq!(details.creator.as_deref(), Some("Creator"));
    assert_eq!(details.collection.as_deref(), Some("Collection"));
    check_live_cover(&mut rig);
    rig.ctrl.stream.clear_playlist();
    assert!(rig.ctrl.stream.group_source.is_none());
}

#[test]
fn playback_group_replacement_timeout_and_manual_cancel_discard_late_pages() {
    let (_server, mut rig, visit, key) = group_visit();
    let begin = |rig: &mut AppRig| {
        let out = rig
            .ctrl
            .begin_playback_group(&mut rig.player, visit, &key, None, Instant::now());
        let [PluginSideEffect::ScheduleBrowseTimeout { request_id, .. }] = out.effects.as_slice()
        else {
            panic!("no private browse request")
        };
        *request_id
    };
    let old = begin(&mut rig);
    let current = begin(&mut rig);
    assert_ne!(old, current);
    assert!(!rig.ctrl.is_browse_pending(old));
    assert!(rig.ctrl.is_browse_pending(current));
    assert!(rig.ctrl.cancel_playback_group(&mut rig.player));
    assert!(!rig.ctrl.cancel_playback_group(&mut rig.player));
    let timed = begin(&mut rig);
    let result = rig.poll(Instant::now() + SOURCE_TIMEOUT);
    assert!(
        result
            .effects
            .iter()
            .any(|e| matches!(e, PluginSideEffect::ShowToast { is_error: true, .. }))
    );
    assert!(!rig.ctrl.is_browse_pending(timed));
    assert!(rig.ctrl.playback_group_progress().is_none());
    assert!(rig.ctrl.stream.opening.is_none());
    assert!(rig.ctrl.stream.group_source.is_none());
    assert!(!rig.ctrl.has_pending_resolve());
    assert!(rig.ctrl.catalog_visits.visit(visit).unwrap().is_exhausted());
}

#[test]
fn cancelling_or_superseding_a_group_before_loaded_releases_the_candidate() {
    let (_server, mut rig, visit, key) = group_visit();
    let open = |rig: &mut AppRig| {
        rig.ctrl
            .begin_playback_group(&mut rig.player, visit, &key, None, Instant::now());
        let view = rig.ctrl.playback_group_view().unwrap();
        rig.poll_until("candidate stream admitted", |rig| {
            rig.ctrl.stream.opening.is_some()
        });
        assert_eq!(rig.ctrl.playback_group_view(), Some(view));
        view
    };
    let old = open(&mut rig);
    let before = rig.ctrl.playlist_revision();
    rig.ctrl
        .begin_playback_group(&mut rig.player, visit, &key, None, Instant::now());
    assert_ne!(rig.ctrl.playback_group_view(), Some(old));
    assert!(!rig.confirm_loaded());
    assert_eq!(rig.ctrl.playlist_revision(), before);
    assert!(rig.ctrl.cancel_playback_group(&mut rig.player));
    open(&mut rig);
    assert!(rig.ctrl.cancel_playback_group(&mut rig.player));
    assert!(rig.ctrl.stream.opening.is_none());
    assert!(!rig.ctrl.window().has_active_stream_for(None));
    assert!(!rig.confirm_loaded());
    assert!(rig.ctrl.playlist().is_empty());
    assert_eq!(rig.ctrl.playlist_revision(), before);
    assert!(rig.ctrl.playback_group_view().is_none());
}

#[test]
fn peer_retirement_revokes_stream_access_without_consuming_a_playback_stop() {
    for uninstall in [false, true] {
        let (_server, mut rig) = loaded_group();
        let mut peer = attached_sibling(&rig);
        let media = rig.ctrl.window().generation().media;
        let stream = rig.player.scoped.as_ref().unwrap().stream.clone();
        assert!(!stream.is_cancelled());
        assert!(rig.ctrl.active_stream_meta().is_some());
        if uninstall {
            let _ = peer
                .ctrl
                .uninstall_plugin(test_context!(peer), PLUGIN, false, Instant::now());
        } else {
            let _ =
                peer.ctrl
                    .toggle_plugin_enabled(test_context!(peer), PLUGIN, false, Instant::now());
        }
        wait_until("retired provider no longer offers playback", || {
            let out = rig.poll(Instant::now());
            assert!(!out.effects.contains(&PluginSideEffect::PlaybackStopped));
            rig.ctrl
                .list()
                .iter()
                .find(|p| p.id == PLUGIN)
                .map(|p| p.enabled)
                == (!uninstall).then_some(false)
        });
        assert!(stream.is_cancelled());
        assert!(!rig.ctrl.window().has_active_stream_for(Some(PLUGIN)));
        assert!(rig.ctrl.active_stream_meta().is_none());
        assert!(rig.ctrl.playlist().is_empty());
        assert_eq!(rig.ctrl.window().generation().media, media);
        assert!(rig.player.loaded);
    }
}

#[test]
fn preset_disable_releases_a_scoped_url_after_its_host_admission_has_gone() {
    let (_server, mut rig) = loaded_group();
    // URL-resolver playback can have neither a plugin URI nor stream metadata.
    rig.player.uri = Some(iris_core::media_uri::MediaUri::HttpUrl(
        "https://example.test/track".into(),
    ));
    rig.ctrl.window().clear_active_stream();
    rig.ctrl.clear_active_stream_meta();
    assert!(rig.player.scoped.is_some());
    assert!(
        rig.ctrl
            .active_playing_plugin_ids(&rig.player)
            .contains(PLUGIN)
    );
    for pid in ["another.provider", PLUGIN] {
        let out =
            rig.ctrl
                .cleanup_playback(&mut test_context!(rig), Some(pid), None, Instant::now());
        assert_eq!(
            out.effects.contains(&PluginSideEffect::PlaybackStopped),
            pid == PLUGIN
        );
        assert_eq!(rig.player.scoped.is_some(), pid != PLUGIN);
    }
    assert!(rig.ctrl.active_playing_plugin_ids(&rig.player).is_empty());
}

#[test]
fn withdrawing_interrupted_source_keeps_the_local_cut_in_playing() {
    let (_server, mut rig) = loaded_group();
    rig.ctrl.advance_media(&mut rig.player);
    rig.player.uri = Some(iris_core::media_uri::MediaUri::Local("local.mp3".into()));
    rig.player.loaded = true;
    rig.ctrl.sync_media_open_state(&rig.player, true);
    assert_eq!(rig.ctrl.playlist().len(), 3);
    let out = rig.ctrl.cleanup_playback(
        &mut test_context!(rig),
        Some(PLUGIN),
        Some("album"),
        Instant::now(),
    );
    assert!(!out.effects.contains(&PluginSideEffect::PlaybackStopped));
    assert!(rig.player.loaded);
    assert!(rig.ctrl.playlist().is_empty());
    assert!(rig.ctrl.stream.group_source.is_none());
}

fn check_live_cover(rig: &mut AppRig) {
    use futures::executor::block_on;
    let mut cache = crate::ThumbnailCache::<Vec<u8>>::default();
    let now = Instant::now();
    let current = cache.playback_cover(&rig.ctrl, None, 7).unwrap();
    let row = cache.playback_cover(&rig.ctrl, Some(2), 7).unwrap();
    let queued = cache
        .queue_cover(
            &rig.ctrl,
            rig.player.uri.as_ref().unwrap(),
            &rig.ctrl.playlist()[2],
            7,
        )
        .unwrap();
    assert_eq!(current.key(), row.key());
    assert_eq!(current.key(), queued.key());
    assert!(!current.key().1.contains("http"));
    assert!(cache.playback_cover(&rig.ctrl, Some(0), 7).is_none());
    let fetch = cache
        .begin_cover_fetch(&rig.ctrl, current, now, |bytes, reserve| {
            reserve(160 * 160 * 4).then(|| bytes.to_vec())
        })
        .unwrap();
    assert!(
        cache
            .begin_cover_fetch(&rig.ctrl, row, now, |_, _| None)
            .is_none()
    );
    let result = block_on(fetch.rx);
    cache.reset_source_entries();
    assert!(cache.finish_cover_fetch(Some(&queued), &fetch.binding, fetch.key, result, now));
    assert_eq!(cache.cached_cover(&queued).unwrap(), b"media-fixture");
    let private = cache.playback_cover(&rig.ctrl, None, 8).unwrap();
    assert_ne!(private.key(), queued.key());
    assert!(cache.cached_cover(&private).is_none());
    let private_fetch = cache
        .begin_cover_fetch(&rig.ctrl, private, now, |bytes, reserve| {
            reserve(160 * 160 * 4).then(|| bytes.to_vec())
        })
        .unwrap();
    let result = block_on(private_fetch.rx);
    cache.select_visible_covers(Vec::new());
    let visible = cache.playback_cover(&rig.ctrl, None, 8).unwrap();
    assert!(!cache.finish_cover_fetch(
        Some(&visible),
        &private_fetch.binding,
        private_fetch.key,
        result,
        now
    ));
    assert!(cache.cached_cover(&queued).is_none());
    let fetch = cache
        .begin_cover_fetch(&rig.ctrl, visible, now, |bytes, reserve| {
            reserve(160 * 160 * 4).then(|| bytes.to_vec())
        })
        .unwrap();
    let result = block_on(fetch.rx);
    rig.ctrl
        .stream
        .active_stream_meta
        .as_mut()
        .unwrap()
        .details
        .as_mut()
        .unwrap()
        .cover_revision = Some("another-account".into());
    let changed = cache.playback_cover(&rig.ctrl, None, 8).unwrap();
    assert_ne!(changed.key(), fetch.key.thumb_key());
    assert!(!cache.finish_cover_fetch(Some(&changed), &fetch.binding, fetch.key, result, now));
    rig.ctrl.clear_active_stream_meta();
    assert!(cache.playback_cover(&rig.ctrl, None, 8).is_none());
}

fn replace_last_target(
    visits: &mut crate::CatalogVisitManager,
    id: u64,
    target: &str,
) -> crate::CatalogEntryKey {
    let visit = visits.visit(id).unwrap();
    let mut rows: Vec<_> = visit.entries.iter().map(|row| row.entry.clone()).collect();
    rows.last_mut().unwrap().playback_id = Some(target.into());
    visits.apply_page(id, visit.page_generation(), None, rows, None);
    visits
        .visit(id)
        .unwrap()
        .entries
        .last()
        .unwrap()
        .key
        .clone()
}

#[test]
fn playback_group_rejects_a_changed_target_and_a_revoked_provider() {
    let (_server, mut rig, visit, _) = group_visit();
    let before = rig.ctrl.playlist_revision();
    let previous = rig.ctrl.catalog_visits.visit(visit).unwrap().entries[1]
        .entry
        .as_playlist_entry("album");
    rig.ctrl.stream.playlist = vec![previous.clone()];
    // The selection came from a different snapshot than the refreshed row.
    let key = replace_last_target(&mut rig.ctrl.catalog_visits, visit, "earlier-target");
    rig.ctrl
        .begin_playback_group(&mut rig.player, visit, &key, None, Instant::now());
    wait_until("changed target discarded before resolve", || {
        let out = rig.poll(Instant::now());
        out.effects
            .iter()
            .any(|e| matches!(e, PluginSideEffect::ShowToast { is_error: true, .. }))
    });
    assert!(rig.ctrl.playback_group_progress().is_none());
    assert!(!rig.ctrl.has_pending_resolve());
    assert_eq!(rig.ctrl.playlist(), &[previous]);
    assert_eq!(rig.ctrl.playlist_revision(), before);

    rig.ctrl
        .begin_playback_group(&mut rig.player, visit, &key, None, Instant::now());
    assert!(rig.ctrl.playback_group_progress().is_some());
    let _ = rig
        .ctrl
        .toggle_plugin_enabled(test_context!(rig), PLUGIN, false, Instant::now());
    rig.poll_until(
        "revocation releases collection and prevents late resolve",
        |rig| {
            rig.ctrl.plugin_identity(PLUGIN).is_none()
                && rig.ctrl.playback_group_progress().is_none()
        },
    );
    assert!(!rig.ctrl.has_pending_resolve());
}

fn browse_native_album(rig: &mut AppRig) {
    for (cursor, expected) in [(None, 4), (Some("cursor02".into()), 5)] {
        let prior = rig.ctrl.live_browse_view(&rig.active_source);
        let append = cursor.is_some();
        let (started, _) = rig.ctrl.browse_source(
            &mut rig.active_source,
            crate::plugins::SourceBrowseParams {
                plugin_id: PLUGIN,
                source_id: "album",
                folder_id: Some("disc".into()),
                page: cursor,
                query: None,
            },
            Instant::now(),
        );
        assert!(started);
        assert_eq!(
            rig.ctrl.live_browse_view(&rig.active_source),
            prior.filter(|_| append)
        );
        rig.poll_until("native album page", |rig| {
            rig.ctrl.source_entries("album").count() == expected
        });
        let current = rig.ctrl.live_browse_view(&rig.active_source).unwrap();
        assert_eq!(prior == Some(current), append);
    }
}

fn native_album_model(rig: &mut AppRig) -> crate::model::AppModel<super::support::FakePlayer> {
    browse_native_album(rig);
    let mut app = queue_model(rig);
    app.catalog
        .with_plugin_parts(|_, source| *source = rig.active_source.clone());
    app.catalog.rebuild_rows(&app.plugins, None, None);
    app
}

#[test]
fn group_occurrences_retain_their_directory_rows_across_aliases_and_pages() {
    use crate::playback::SessionPort;
    use iris_core::media_uri::MediaUri;

    let (_server, mut rig, visit, key) = group_visit();
    let mut app = native_album_model(&mut rig);
    let v = app.plugins.catalog_visits.visit(visit).unwrap();
    assert_eq!(v.playing_index("song-A", None), None);
    assert_eq!(v.playing_index("song-B", None), Some(2));
    app.begin_playback_group(visit, &key, None, Instant::now());
    for (step, (index, expected)) in [(2, "row-3"), (1, "row-2"), (0, "row-1"), (2, "row-3")]
        .into_iter()
        .enumerate()
    {
        if step > 0 {
            app.play_playlist_occurrence(index, Instant::now());
        }
        wait_for_queued_open(&mut app);
        confirm_queued_open(&mut app);
        let uri = app.playback.session().current_media_uri().unwrap();
        let slot = app.catalog.current_row_index(Some(&uri)).unwrap();
        let Some(crate::DirRow::Item(item)) = app.catalog.row_at(slot) else {
            panic!("missing native album row")
        };
        assert!(
            matches!(item.row_uri(), MediaUri::Plugin { entry_id, .. } if entry_id == expected)
        );
        let v = app.plugins.catalog_visits.visit(visit).unwrap();
        let playing = app.playing_visit_entry_index(v).unwrap();
        assert_eq!(v.entries[playing].entry.id, expected);
    }
    // The refreshed row now points elsewhere. The first alias still plays
    // song-A but it did not originate this occurrence.
    replace_last_target(&mut app.plugins.catalog_visits, visit, "song-B");
    let v = app.plugins.catalog_visits.visit(visit).unwrap();
    assert!(v.find_entry(&key).is_none());
    assert_eq!(app.playing_visit_entry_index(v), None);
}

#[test]
fn native_directory_uses_row_identity_for_navigation_and_target_identity_for_queue_and_history() {
    use crate::plugins::ResolveEntryParams;
    use iris_core::catalog::{QueueItem, QueueOrder};
    use iris_core::media_uri::MediaUri;

    let (_server, mut rig, visit, key) = group_visit();
    let mut catalog = rig.catalog();
    browse_native_album(&mut rig);
    catalog.with_plugin_parts(|_, source| *source = rig.active_source.clone());
    catalog.rebuild_rows(&rig.ctrl, None, None);
    let find = |title: &str| {
        catalog
            .items()
            .iter()
            .find(|item| item.name == title)
            .unwrap()
            .clone()
    };
    let (first, second, hidden) = (find("A1"), find("A2"), find("Hidden"));
    assert_ne!(first.row_uri(), second.row_uri());
    assert_eq!(first.uri, second.uri);
    assert!(
        rig.ctrl
            .source_entry_for_target(second.row_uri(), &second.uri)
            .is_some()
    );
    assert!(
        rig.ctrl
            .source_entry_for_target(second.row_uri(), &hidden.uri)
            .is_none()
    );
    assert!(QueueItem::from_catalog_item(&hidden).is_none());
    catalog.set_queue_order(QueueOrder::Shuffle);
    let mut expected = catalog.queue().clone();
    expected.extend(
        catalog
            .items()
            .iter()
            .filter_map(QueueItem::from_catalog_item),
    );
    assert_eq!(catalog.extend_queue_from_catalog(&rig.ctrl), 2);
    assert_eq!(catalog.queue(), &expected);
    assert_eq!(catalog.extend_queue_from_catalog(&rig.ctrl), 0);
    assert_eq!(catalog.queue().revision(), expected.revision());
    catalog.set_queue_order(QueueOrder::Sequential);
    assert!(catalog.queue().contains(&second.uri));
    assert!(!catalog.queue().contains(second.row_uri()));
    let (queued, folder) = catalog.queue_visit_metadata(&rig.ctrl, &first.uri).unwrap();
    assert_eq!(folder, Some("disc"));
    assert_eq!(queued.title, "A1");
    assert!(
        crate::plugins::QueuedSourceEntry::from_native(&rig.ctrl, hidden.row_uri(), &first.uri)
            .is_err()
    );
    assert!(catalog.remove_queue_uri(&first.uri));
    assert!(
        catalog
            .queue_visit_metadata(&rig.ctrl, &first.uri)
            .is_none()
    );
    let before = catalog.queue().get(0).unwrap().uri.clone();
    let (added, auto_open) = catalog.insert_catalog_queue_item(
        &rig.ctrl,
        QueueItem::from_catalog_item(&second).unwrap(),
        second.row_uri(),
        Some(&before),
        true,
    );
    assert_eq!(added, 1);
    assert_eq!(auto_open.unwrap().uri, second.uri);
    assert_eq!(catalog.extend_queue_from_catalog(&rig.ctrl), 0);
    let (queued, _) = catalog
        .queue_visit_metadata(&rig.ctrl, &second.uri)
        .unwrap();
    assert_eq!(
        queued.details.as_ref().unwrap().creator.as_deref(),
        Some("Creator")
    );
    // The same target and resource can share work across surfaces, but the
    // native page alone cannot keep a closed visit's row authorized.
    let cache = crate::ThumbnailCache::<Vec<u8>>::default();
    let artwork = cache
        .queue_cover(&rig.ctrl, &second.uri, queued, 0)
        .unwrap();
    assert_eq!(
        cache.visit_cover(&rig.ctrl, visit, &key, 0).unwrap().key(),
        artwork.key()
    );
    assert!(rig.ctrl.catalog_visits.close_visit(visit));
    assert!(rig.ctrl.page_binding().is_some());
    assert!(cache.visit_cover(&rig.ctrl, visit, &key, 0).is_none());
    assert!(!catalog.push_queue_item(QueueItem::from_catalog_item(&second).unwrap()));
    catalog.save_queue().unwrap();
    let persisted = std::fs::read_to_string(rig.dir.0.join("queue.json")).unwrap();
    assert!(persisted.contains("song-A"));
    assert!(!persisted.contains("row-3"));
    assert!(!persisted.contains("cover"));
    assert!(!persisted.contains("Creator"));
    let MediaUri::Plugin {
        plugin_id,
        source_id,
        entry_id,
    } = &second.uri
    else {
        panic!("native plugin target");
    };
    let _ = rig.ctrl.resolve_source_item(
        test_context!(rig),
        ResolveEntryParams {
            plugin_id,
            source_id,
            entry_id,
            title: None,
            variant: None,
        },
        second.source_row.clone(),
        None,
        Instant::now(),
    );
    rig.poll_until("native alias opened", |rig| {
        rig.ctrl.stream.opening.is_some()
    });
    rig.player.simulate_loaded();
    let mut report = crate::playback::PlaybackEventReport::default();
    report.changes.loaded = true;
    let item = rig
        .ctrl
        .confirm_new_stream_item(&mut rig.player, &mut report)
        .unwrap();
    catalog.confirm_stream_item(&rig.ctrl, item);
    assert_eq!(
        rig.ctrl
            .active_stream_meta()
            .unwrap()
            .details
            .as_ref()
            .unwrap()
            .creator
            .as_deref(),
        Some("Creator")
    );
    catalog.record_media_opened(Some(second.uri.clone()), true, Some("A2"));
    catalog.rebuild_rows(&rig.ctrl, Some(&second.uri), None);
    let row_index = catalog.current_row_index(Some(&second.uri)).unwrap();
    assert!(
        matches!(catalog.row_at(row_index), Some(crate::DirRow::Item(item)) if item.row_uri() == second.row_uri())
    );
    let (_, source, position) = catalog.play_source_view(Some(&second.uri)).unwrap();
    assert_eq!(source.len(), 3);
    assert_eq!(source[position.unwrap()].row_uri(), second.row_uri());
    // Browsing a different folder may reuse the captured playlist's row ID.
    // The old occurrence must not inherit the new target's watch progress.
    let original = rig.ctrl.pages().last().unwrap().clone();
    for (target, expected) in [("song-A", Some(0.5)), ("song-B", None)] {
        let mut page = original.page.clone();
        let row = page.entries.last_mut().unwrap();
        assert_eq!(row.id, "row-3");
        row.playback_id = Some(target.into());
        row.watched_ratio = Some(0.5);
        *rig.ctrl.browse.pages.last_mut().unwrap() = Arc::new(iris_plugin_host::AcceptedPage {
            view: original.view,
            append: original.append,
            page,
            lease: original.lease.clone(),
        });
        let view = crate::sidebar_pages::PlaylistView::new(&catalog, &rig.ctrl, Some(&second.uri));
        assert_eq!(
            view.source_row(position.unwrap()).unwrap().watched_ratio,
            expected
        );
    }
    *rig.ctrl.browse.pages.last_mut().unwrap() = original;
    assert!(!catalog.is_queue_active(Some(&second.uri)));
    catalog.begin_queue_cut_in(&rig.ctrl, &second.uri);
    assert!(catalog.is_queue_active(Some(&second.uri)));
    catalog.record_media_opened(Some(second.uri.clone()), true, Some("queued"));
    let prev = catalog.step(
        &mut rig.ctrl,
        &mut rig.player,
        &rig.settings,
        Some(&second.uri),
        crate::catalog::StepOptions {
            delta: -1,
            wrap: false,
            shuffle: false,
        },
        Instant::now(),
    );
    assert!(
        matches!(prev, crate::catalog::StepAction::OpenCatalogItem(item) if item.row_uri() == second.row_uri())
    );
    // A same-folder refresh keeps the old rows visible, but only the new
    // view may submit actions after the first page replaces them.
    let original = rig.ctrl.live_browse_view(&rig.active_source).unwrap();
    browse_native_album(&mut rig);
    assert_ne!(
        rig.ctrl.live_browse_view(&rig.active_source),
        Some(original)
    );
}

#[test]
fn confirmed_group_takes_ownership_from_cut_in_after_retry_even_with_the_same_uri() {
    use crate::playback::PlaybackEventReport;
    use iris_core::media_uri::MediaUri;

    let (_server, mut rig, visit, key) = group_visit();
    let mut catalog = rig.catalog();
    catalog
        .queue_visit_entry(&rig.ctrl, visit, &key, false, None)
        .unwrap();
    let queued = catalog.queue().get(0).unwrap().uri.clone();
    let old = MediaUri::Local("old.mp4".into());
    catalog.begin_queue_cut_in(&rig.ctrl, &old);
    rig.ctrl
        .begin_playback_group(&mut rig.player, visit, &key, None, Instant::now());
    let opened = |rig: &mut AppRig| {
        rig.poll_until("selected group starts load", |rig| {
            rig.ctrl.stream.opening.is_some()
        });
    };
    opened(&mut rig);
    let mut failure = PlaybackEventReport {
        error_code: Some(-1),
        ..Default::default()
    };
    assert!(
        rig.ctrl
            .confirm_new_stream_item(&mut rig.player, &mut failure)
            .is_none()
    );
    assert_eq!(catalog.queue_return_anchor(), Some(&old));
    assert!(catalog.is_queue_interruption(&queued));
    assert!(rig.retry().is_some());
    opened(&mut rig);
    assert!(catalog.is_queue_interruption(&queued));
    rig.player.simulate_loaded();
    let mut report = PlaybackEventReport::default();
    report.changes.loaded = true;
    let item = rig
        .ctrl
        .confirm_new_stream_item(&mut rig.player, &mut report)
        .unwrap();
    catalog.confirm_stream_item(&rig.ctrl, item);
    assert!(catalog.queue_return_anchor().is_none());
    assert!(!catalog.is_queue_active(Some(&queued)));
    assert_eq!(rig.ctrl.playlist_position(Some(&queued)), Some((PLUGIN, 2)));
    assert_eq!(catalog.queue().len(), 1);

    // The two occurrences share their URI with the retained manual row.
    // Following the group must resolve the other occurrence, not consume it.
    let saved = catalog.queue_items_snapshot();
    let action = catalog.step(
        &mut rig.ctrl,
        &mut rig.player,
        &rig.settings,
        Some(&queued),
        crate::StepOptions {
            delta: 1,
            wrap: true,
            shuffle: false,
        },
        Instant::now(),
    );
    assert!(matches!(action, crate::StepAction::PluginPlaylist(_)));
    opened(&mut rig);
    assert!(rig.confirm_loaded());
    assert_eq!(rig.player.uri.as_ref(), Some(&queued));
    assert_eq!(rig.ctrl.playlist_position(Some(&queued)), Some((PLUGIN, 0)));
    assert_eq!(catalog.queue().items(), saved);
    assert!(catalog.queue_return_anchor().is_none());
}

#[test]
fn wasm_queue_add_preserves_scoped_metadata_order_and_revocation_without_persisting_grants() {
    let (_server, mut rig, visit, key) = group_visit();
    let mut catalog = rig.catalog();
    catalog
        .queue_visit_entry(&rig.ctrl, visit, &key, false, None)
        .unwrap();
    let _ = rig
        .ctrl
        .invoke_command(test_context!(rig), PLUGIN, "add_demo", Instant::now());
    let mut effect = None;
    wait_until("authorized Wasm QueueAdd", || {
        effect = rig
            .poll(Instant::now())
            .effects
            .into_iter()
            .find_map(|effect| match effect {
                PluginSideEffect::QueueAdd { items, play_next } => Some((items, play_next)),
                _ => None,
            });
        effect.is_some()
    });
    let (items, play_next) = effect.unwrap();
    assert!(play_next);
    assert_eq!(items.len(), 2);
    assert!(!format!("{items:?}").contains("cover"));
    let sibling = attached_sibling(&rig);
    assert!(!catalog.apply_plugin_queue_add(&sibling.ctrl, items.clone(), play_next, None));
    assert_eq!(catalog.queue().len(), 1);
    assert!(catalog.apply_plugin_queue_add(&rig.ctrl, items.clone(), play_next, None));
    assert_eq!(catalog.queue().len(), 2);
    let first = &catalog.queue().items()[0];
    assert_eq!(first.title, "B");
    // The command's plain "A" alias only moves the visit's existing "A2".
    let second = &catalog.queue().items()[1];
    let (alias, folder) = catalog
        .queue_visit_metadata(&rig.ctrl, &second.uri)
        .unwrap();
    assert_eq!(second.title, "A2");
    assert_eq!(alias.title, second.title);
    assert_eq!(folder, Some("disc"));
    assert_eq!(
        alias.details.as_ref().unwrap().creator.as_deref(),
        Some("Creator")
    );
    let uri = first.uri.clone();
    let (entry, folder) = catalog.queue_visit_metadata(&rig.ctrl, &uri).unwrap();
    assert_eq!(folder, None);
    let details = entry.details.as_ref().unwrap();
    assert_eq!(details.creator.as_deref(), Some("Queue artist"));
    assert_eq!(details.collection.as_deref(), Some("Queue album"));
    assert_eq!(entry.variants[0].id, "alternate");
    assert!(catalog.queue_visit_metadata(&sibling.ctrl, &uri).is_none());
    drop(sibling);
    assert!(
        crate::ThumbnailCache::<Vec<u8>>::default()
            .queue_cover(&rig.ctrl, &uri, entry, 0)
            .is_some()
    );
    catalog.save_queue().unwrap();
    let saved = std::fs::read_to_string(rig.dir.0.join("queue.json")).unwrap();
    assert!(saved.contains("song-B"));
    for field in [
        "Queue artist",
        "Queue album",
        "alternate",
        "cover",
        "origin_grant",
    ] {
        assert!(!saved.contains(field));
    }
    assert!(catalog.remove_queue_uri(&uri));
    assert!(catalog.queue_visit_metadata(&rig.ctrl, &uri).is_none());
    assert!(catalog.apply_plugin_queue_add(&rig.ctrl, items.clone(), false, None));
    assert_eq!(catalog.queue().get(1).unwrap().uri, uri);
    rig.authorize_loopback_origin(PLUGIN, "auth_org");
    let (entry, _) = catalog.queue_visit_metadata(&rig.ctrl, &uri).unwrap();
    assert!(
        crate::ThumbnailCache::<Vec<u8>>::default()
            .queue_cover(&rig.ctrl, &uri, entry, 0)
            .is_none()
    );
    let _ = rig
        .ctrl
        .toggle_plugin_enabled(test_context!(rig), PLUGIN, false, Instant::now());
    rig.poll_until("disabled queue provider", |rig| {
        rig.ctrl.plugin_identity(PLUGIN).is_none()
    });
    assert!(catalog.queue_visit_metadata(&rig.ctrl, &uri).is_none());
    let revision = catalog.queue().revision();
    assert!(!catalog.apply_plugin_queue_add(&rig.ctrl, items, true, None));
    assert_eq!(catalog.queue().revision(), revision);
    catalog.reconcile_queue_metadata(&rig.ctrl);
    assert_ne!(catalog.queue().revision(), revision);
}

#[test]
fn explicit_queue_from_completed_visit_deduplicates_and_keeps_authorized_metadata_in_memory_only() {
    use iris_core::library::Kind;

    let (_server, mut rig, visit, key) = group_visit();
    let mut catalog = rig.catalog();
    let revision = catalog.queue().revision();
    assert_eq!(
        catalog.replace_queue_from_visit(&rig.ctrl, visit, revision),
        Ok(2)
    );
    assert_eq!(
        catalog
            .queue()
            .items()
            .iter()
            .map(|q| q.title.as_str())
            .collect::<Vec<_>>(),
        ["A1", "B"]
    );
    assert_eq!(catalog.queue().get(0).unwrap().kind, Kind::Audio);
    assert!(catalog.move_queue_slot(0, 1));
    catalog
        .queue_visit_entry(&rig.ctrl, visit, &key, true, None)
        .unwrap();
    assert_eq!(catalog.queue().len(), 2);
    let first = catalog.queue().get(0).unwrap();
    let (alias, _) = catalog.queue_visit_metadata(&rig.ctrl, &first.uri).unwrap();
    assert_eq!(first.title, "A1");
    assert_eq!(alias.title, first.title);
    assert!(alias.details.is_none());
    assert!(
        catalog
            .replace_queue_from_visit(&rig.ctrl, visit, revision)
            .is_err()
    );
    catalog.clear_queue();
    catalog
        .queue_visit_entry(&rig.ctrl, visit, &key, false, None)
        .unwrap();
    catalog.save_queue().unwrap();
    let uri = catalog.queue().get(0).unwrap().uri.clone();
    let saved = std::fs::read_to_string(rig.dir.0.join("queue.json")).unwrap();
    assert!(saved.contains("song-A"));
    for field in ["Creator", "cover", "row-3", "origin_grant"] {
        assert!(!saved.contains(field));
    }
    let rev = catalog.queue().revision();
    rig.ctrl.browse_visit(visit, None, Instant::now());
    assert!(
        catalog
            .replace_queue_from_visit(&rig.ctrl, visit, rev)
            .is_err()
    );
    assert_eq!(catalog.queue().revision(), rev);
    // Settle page allocations before measuring the queue's own reservation.
    rig.poll_until("refreshed album page", |rig| {
        rig.ctrl.catalog_visits.visit(visit).unwrap().next_cursor() == Some("cursor02")
    });
    rig.ctrl.catalog_visits.close_visit(visit);
    let (row, folder) = catalog.queue_visit_metadata(&rig.ctrl, &uri).unwrap();
    assert_eq!(folder, Some("disc"));
    assert_eq!(
        row.details.as_ref().unwrap().creator.as_deref(),
        Some("Creator")
    );
    assert_eq!(row.entry_id, "song-A");
    let before_privacy = rig.ctrl.host().host_bytes_used();
    catalog.sync_queue_privacy(true);
    assert!(catalog.queue_visit_metadata(&rig.ctrl, &uri).is_none());
    assert!(rig.ctrl.host().host_bytes_used() < before_privacy);
    catalog.sync_queue_privacy(false);
    assert!(catalog.queue_visit_metadata(&rig.ctrl, &uri).is_none());
}

fn select_occurrence(rig: &mut AppRig, index: usize) {
    let _ = rig
        .ctrl
        .resolve_playlist_occurrence(test_context!(rig), index, Instant::now());
    rig.poll_until("target occurrence opened", |rig| {
        rig.ctrl.stream.opening.is_some()
    });
    assert!(rig.confirm_loaded());
    assert_eq!(rig.ctrl.stream.playlist_current, Some(index));
}

#[test]
fn delayed_cover_does_not_replace_another_item_or_a_new_revision_of_the_same_item() {
    use futures::executor::block_on;
    use std::sync::mpsc;
    use std::time::Duration;
    let (_server, mut rig) = loaded_group();
    let mut cache = crate::ThumbnailCache::<Arc<Vec<u8>>>::default();
    let now = Instant::now();
    let (started, reached) = mpsc::channel();
    let (resume, gate) = mpsc::channel();
    let a = cache.playback_cover(&rig.ctrl, None, 1).unwrap();
    let fetch = cache
        .begin_cover_fetch(&rig.ctrl, a, now, move |bytes, reserve| {
            started.send(()).ok()?;
            gate.recv_timeout(Duration::from_secs(10)).ok()?;
            reserve(1024).then(|| Arc::new(bytes.to_vec()))
        })
        .unwrap();
    reached.recv_timeout(Duration::from_secs(10)).unwrap();
    select_occurrence(&mut rig, 1);
    assert_eq!(rig.player.title.as_deref(), Some("Resolved B"));
    assert!(cache.playback_cover(&rig.ctrl, None, 1).is_none());
    cache.select_visible_covers(Vec::new());
    select_occurrence(&mut rig, 2);
    assert_eq!(rig.player.title.as_deref(), Some("Resolved A"));
    let details = rig
        .ctrl
        .stream
        .active_stream_meta
        .as_mut()
        .unwrap()
        .details
        .as_mut()
        .unwrap();
    details.cover_revision = Some("cover-2".into());
    let cover = details.cover.as_mut().unwrap();
    cover.url.push_str("?token=fixture-private-token");
    cover
        .headers
        .push(("X-Account".into(), "fixture-header-value".into()));
    let revised = cache.playback_cover(&rig.ctrl, None, 1).unwrap();
    assert_ne!(revised.key(), fetch.key.thumb_key());
    resume.send(()).unwrap();
    assert!(!cache.finish_cover_fetch(
        Some(&revised),
        &fetch.binding,
        fetch.key,
        block_on(fetch.rx),
        now
    ));
    assert!(cache.cached_cover(&revised).is_none());
    let fresh = cache
        .begin_cover_fetch(&rig.ctrl, revised, now, |bytes, reserve| {
            reserve(1024).then(|| Arc::new(bytes.to_vec()))
        })
        .unwrap();
    let current = cache.playback_cover(&rig.ctrl, None, 1).unwrap();
    assert!(cache.finish_cover_fetch(
        Some(&current),
        &fresh.binding,
        fresh.key,
        block_on(fresh.rx),
        now
    ));
    let weak = Arc::downgrade(cache.cached_cover(&current).unwrap());
    rig.player.share_identity = false;
    let snapshot = rig.ctrl.playback_snapshot(&rig.player, &rig.store);
    assert_eq!(
        (snapshot.title.as_deref(), snapshot.uri.as_deref()),
        (None, None)
    );
    for secret in [
        "fixture-private-token",
        "fixture-header-value",
        "cover-2",
        "origin_grant",
    ] {
        assert!(!format!("{:?}", current.key()).contains(secret));
        assert!(!serde_json::to_string(&snapshot).unwrap().contains(secret));
        assert!(
            !rig.ctrl
                .window()
                .format_plugin_diagnostics(PLUGIN)
                .contains(secret)
        );
    }
    let bytes = rig.ctrl.host().host_bytes_used();
    cache.select_visible_covers(Vec::new());
    assert!(weak.upgrade().is_none());
    assert!(
        rig.ctrl.host().host_bytes_used() + iris_plugin_host::REMOTE_THUMB_LEASE_BYTES <= bytes
    );
}

fn attached_sibling(rig: &AppRig) -> AppRig {
    let mut sibling = rig.sibling();
    let _ = sibling
        .ctrl
        .activate_plugin(PLUGIN, &sibling.player, &sibling.store);
    sibling.poll_until(
        "second window attached to the same installation",
        |sibling| {
            sibling
                .ctrl
                .window()
                .media_sources()
                .iter()
                .any(|(pid, _, _)| *pid == PLUGIN)
        },
    );
    sibling
}

#[test]
fn cover_demand_is_window_scoped_and_reauthorization_retires_the_previous_grant() {
    use futures::executor::block_on;
    let (_server, mut rig) = loaded_group();
    let sibling = attached_sibling(&rig);
    let uri = rig.player.uri.as_ref().unwrap().clone();
    let item = rig.ctrl.playlist()[2].clone();
    let mut cache = crate::ThumbnailCache::<usize>::default();
    let first = cache.playback_cover(&rig.ctrl, None, 0).unwrap();
    let other = cache.queue_cover(&sibling.ctrl, &uri, &item, 0).unwrap();
    assert_ne!(first.key(), other.key());
    assert!(
        cache
            .begin_cover_fetch(&rig.ctrl, other, Instant::now(), |_, _| Some(0))
            .is_none()
    );
    let pending = cache
        .begin_cover_fetch(&rig.ctrl, first, Instant::now(), |b, _| Some(b.len()))
        .unwrap();
    let result = block_on(pending.rx);
    drop(sibling);
    assert!(cache.playback_cover(&rig.ctrl, None, 0).is_some());
    rig.authorize_loopback_origin(PLUGIN, "auth_org");
    let expired = cache.playback_cover(&rig.ctrl, None, 0);
    assert!(expired.is_none());
    assert!(cache.queue_cover(&rig.ctrl, &uri, &item, 0).is_none());
    assert!(!cache.finish_cover_fetch(
        expired.as_ref(),
        &pending.binding,
        pending.key,
        result,
        Instant::now()
    ));
}

#[test]
fn reinstalling_the_same_package_cannot_adopt_old_cover_grants_or_late_completions() {
    use futures::executor::block_on;
    let (_server, mut rig) = loaded_group();
    let zip = std::fs::read(rig.dir.0.join(format!("{PLUGIN}.irisplugin"))).unwrap();
    let uri = rig.player.uri.as_ref().unwrap().clone();
    let item = rig.ctrl.playlist()[2].clone();
    let mut cache = crate::ThumbnailCache::<usize>::default();
    let first = cache.playback_cover(&rig.ctrl, None, 0).unwrap();
    let pending = cache
        .begin_cover_fetch(&rig.ctrl, first, Instant::now(), |b, _| Some(b.len()))
        .unwrap();
    let result = block_on(pending.rx);
    let _ = rig
        .ctrl
        .uninstall_plugin(test_context!(rig), PLUGIN, false, Instant::now());
    rig.poll_until("old installation removed", |rig| {
        rig.ctrl.list().iter().all(|p| p.id != PLUGIN)
    });
    assert!(!pending.binding.is_live());
    rig.install_zip(PLUGIN, &zip);
    assert_ne!(
        rig.ctrl.plugin_identity(PLUGIN).unwrap().0,
        pending.binding.installed.installation_id
    );
    assert!(cache.queue_cover(&rig.ctrl, &uri, &item, 0).is_none());
    assert!(!cache.finish_cover_fetch(None, &pending.binding, pending.key, result, Instant::now()));
}

#[test]
fn playback_group_collects_more_than_one_wire_message_before_resolving_and_crosses_pages() {
    let server = LoopbackMediaServer::start(b"media-fixture".to_vec());
    let batch =
        |start: usize, next| {
            let entries=(start..start+32).map(|n|json!({
            "kind":"audio","id":format!("row-{n}"),"name":format!("Track {n}"),
            "playback_id": if n%2==0 {"song-A"} else {"song-B"}, "subtitle":"x".repeat(640)
        })).collect();
            page(serde_json::Value::Array(entries), next)
        };
    let first = batch(0, Some("cursor02"));
    let second = batch(32, Some("cursor03"));
    let third = batch(64, None);
    let sizes = [first.len(), second.len(), third.len()];
    assert!(
        sizes
            .into_iter()
            .all(|len| len < iris_api::v2::MESSAGE_LIMIT)
    );
    assert!(sizes.into_iter().sum::<usize>() > iris_api::v2::MESSAGE_LIMIT);
    let (mut rig, visit) = first_page(
        &server,
        &first,
        &[(b"cursor02", &second), (b"cursor03", &third)],
    );
    let key = rig.ctrl.catalog_visits.visit(visit).unwrap().entries[31]
        .key
        .clone();
    rig.ctrl
        .begin_playback_group(&mut rig.player, visit, &key, None, Instant::now());
    rig.poll_until("full three-page snapshot resolved", |rig| {
        if rig.ctrl.playback_group_progress().is_some_and(|n| n < 96) {
            assert!(!rig.ctrl.has_pending_resolve());
        }
        assert!(rig.ctrl.playlist().is_empty());
        rig.ctrl.stream.opening.is_some()
    });
    assert!(rig.confirm_loaded());
    assert_eq!(rig.ctrl.stream.playlist_current, Some(31));
    assert_eq!(rig.ctrl.playlist().len(), 96);
    assert_eq!(rig.player.title.as_deref(), Some("Resolved B"));
    assert_eq!(
        rig.player
            .ops
            .iter()
            .filter(|op| matches!(op, super::RecordedOp::OpenScoped { .. }))
            .count(),
        1
    );
    select_occurrence(&mut rig, 32);
    assert_eq!(rig.player.title.as_deref(), Some("Resolved A"));
    assert_eq!(rig.ctrl.playlist().len(), 96);
}

#[test]
fn playback_group_stops_on_last_page_failure_or_stagnation_without_committing() {
    let server = LoopbackMediaServer::start(b"media-fixture".to_vec());
    let entries = json!([{"kind":"audio","id":"row","name":"A","playback_id":"song-A"}]);
    let first = page(entries.clone(), Some("cursor02"));
    let failed = reply(HostCommand::SourceError {
        request_id: Id(999_999_991),
        message: "page rejected".into(),
        kind: iris_api::SourceErrorKind::Network,
        focus_field: None,
    });
    let empty = page(json!([]), Some("cursor03"));
    let overlap = page(entries, Some("cursor04"));
    let still_empty = page(json!([]), Some("cursor05"));
    let changed_revision = page(json!([]), None).replace("snapshot-1", "snapshot-2");
    let cases: &[&[(&[u8; 8], &str)]] = &[
        &[(b"cursor02", &failed)],
        &[(b"cursor02", &changed_revision)],
        &[
            (b"cursor02", &empty),
            (b"cursor03", &overlap),
            (b"cursor04", &still_empty),
        ],
    ];
    for more in cases {
        let (mut rig, visit) = first_page(&server, &first, more);
        let row = &rig.ctrl.catalog_visits.visit(visit).unwrap().entries[0];
        let key = row.key.clone();
        rig.ctrl.stream.playlist = vec![row.entry.as_playlist_entry("album")];
        let before = rig.ctrl.playlist_revision();
        rig.ctrl
            .begin_playback_group(&mut rig.player, visit, &key, None, Instant::now());
        wait_until("no partial playlist on a broken continuation", || {
            let batch = rig.poll(Instant::now());
            batch
                .effects
                .iter()
                .any(|e| matches!(e, PluginSideEffect::ShowToast { is_error: true, .. }))
        });
        assert_eq!(rig.ctrl.playlist_revision(), before);
        assert_eq!(rig.ctrl.playlist().len(), 1);
        assert!(rig.ctrl.playback_group_progress().is_none());
        assert!(!rig.ctrl.has_pending_resolve());
        assert!(rig.ctrl.stream.opening.is_none());
    }
}

#[test]
fn refresh_retires_a_pressed_target_even_when_the_new_page_reuses_its_row_id() {
    let (_server, mut rig, id, _) = group_visit();
    let original = rig.ctrl.catalog_visits.visit_mut(id).unwrap();
    original.revision = Some("snapshot-0".into());
    rig.ctrl.catalog_visits.record_visit_error(id, "retry");
    assert!(rig.ctrl.catalog_visits.retry_visit(id));
    rig.ctrl.browse_visit(id, None, Instant::now());
    let button = |rig: &AppRig| {
        let visit = rig.ctrl.catalog_visits.visit(id).unwrap();
        crate::ButtonMeaning {
            node_id: "add".into(),
            action: iris_api::ViewAction::QueueNext,
            target: None,
            entry: Some(visit.entry_target(visit.entries[1].key.clone())),
            semantic_token: "same-queue".into(),
        }
    };
    let old = button(&rig);
    let mut state = crate::WorkbenchButtonState::default();
    state.press(old.clone());
    rig.poll_until("new album snapshot", |rig| {
        rig.ctrl
            .catalog_visits
            .visit(id)
            .unwrap()
            .revision
            .as_deref()
            == Some("snapshot-1")
    });
    let fresh = button(&rig);
    assert_eq!(old.entry.unwrap().key, fresh.entry.as_ref().unwrap().key);
    assert_eq!(
        rig.ctrl.catalog_visits.visit(id).unwrap().entries[1]
            .entry
            .playback_id(),
        "song-A"
    );
    assert_eq!(
        state.release(&fresh, true),
        crate::ButtonReleaseOutcome::CancelledMeaningChanged
    );
    state.press(fresh.clone());
    rig.ctrl
        .browse_visit(id, Some("cursor02".into()), Instant::now());
    rig.poll_until("continued album snapshot", |rig| {
        rig.ctrl.catalog_visits.visit(id).unwrap().is_exhausted()
    });
    assert_eq!(
        state.release(&button(&rig), true),
        crate::ButtonReleaseOutcome::Execute(fresh)
    );
}

fn queue_model(rig: &mut AppRig) -> crate::model::AppModel<super::support::FakePlayer> {
    let now = Instant::now();
    let (idle, _) = crate::PluginController::open_shared_window(
        rig.ctrl.shared_host(),
        Arc::new(iris_plugin_host::PluginUpdaterHandle::disabled()),
        &[],
        "graphite",
        now,
    );
    crate::model::AppModel::from_parts(
        crate::playback::PlaybackOrchestrator::new(std::mem::take(&mut rig.player), now),
        rig.catalog(),
        std::mem::replace(&mut rig.ctrl, idle),
        crate::workbench::WorkbenchController::new(rig.settings.clone(), Default::default()),
    )
}

fn start_queued_plugin_row(
    app: &mut crate::model::AppModel<super::support::FakePlayer>,
    row: crate::sidebar_pages::PlaylistVirtualRow,
    manual: bool,
) {
    use crate::sidebar_pages::PlaylistVirtualRow;

    let key = app.playlist_view().row_key(row).unwrap();
    match row {
        PlaylistVirtualRow::PlayedQueue { .. } => {
            assert!(matches!(
                app.replay_queue_item(&key, Instant::now()),
                Some(crate::catalog::StepAction::PluginPlaylist(_))
            ));
        }
        PlaylistVirtualRow::Queue { queue_index } => {
            let item = app.catalog.queue().get(queue_index).unwrap().clone();
            let iris_core::media_uri::MediaUri::Plugin {
                plugin_id,
                source_id,
                entry_id,
            } = &item.uri
            else {
                panic!("expected a plugin row")
            };
            let out = app.resolve_plugin_uri(
                plugin_id,
                source_id,
                entry_id,
                Some(item.title),
                if manual {
                    crate::MediaOpenIntent::ManualQueue
                } else {
                    crate::MediaOpenIntent::Select
                },
                Instant::now(),
            );
            for effect in &out.effects {
                app.apply_plugin_media_side_effect(effect, Instant::now());
            }
        }
        _ => unreachable!(),
    }
}

fn wait_for_queued_open(app: &mut crate::model::AppModel<super::support::FakePlayer>) {
    wait_until("queued plugin row starts loading", || {
        let now = Instant::now();
        let (out, _) = app.poll_plugins(now);
        for effect in &out.effects {
            app.apply_plugin_media_side_effect(effect, now);
        }
        app.plugins.stream.opening.is_some()
    });
}

fn confirm_queued_open(app: &mut crate::model::AppModel<super::support::FakePlayer>) {
    use iris_core::player::SessionEvent;

    app.playback.session_mut().simulate_loaded();
    app.process_session_updates(vec![SessionEvent::Loaded], false, Instant::now());
    assert!(app.plugins.stream.opening.is_none());
}

fn play_queued_plugin_row(
    app: &mut crate::model::AppModel<super::support::FakePlayer>,
    row: crate::sidebar_pages::PlaylistVirtualRow,
) {
    start_queued_plugin_row(app, row, false);
    wait_for_queued_open(app);
    confirm_queued_open(app);
}

fn native_queue_open(
    app: &mut crate::model::AppModel<super::support::FakePlayer>,
    delta: isize,
) -> (iris_core::media_uri::MediaUri, Option<crate::QueueReplay>) {
    let crate::StepAction::OpenMediaUri { uri, intent, .. } =
        app.step_media(delta, true, Instant::now())
    else {
        panic!("expected native queue step")
    };
    (uri, intent.replay())
}

fn start_http_probe(
    app: &mut crate::model::AppModel<super::support::FakePlayer>,
    uri: &iris_core::media_uri::MediaUri,
    intent: crate::MediaOpenIntent,
) {
    let _ = app.prepare_direct_remote_entry();
    app.cancel_in_flight_media_loads();
    app.save_current_progress_sync();
    assert!(app.advance_plugin_media().0);
    let _probe = app.begin_remote_stream_open(uri, intent);
}

#[test]
fn native_cut_in_can_only_consume_an_item_after_it_loaded() {
    use iris_core::{catalog::QueueItem, library::Kind, media_uri::MediaUri, player::SessionEvent};

    let (_server, mut rig, _, _) = group_visit();
    let mut app = queue_model(&mut rig);
    let a = MediaUri::Local("A.mp3".into());
    let b = MediaUri::HttpUrl("https://example.org/pending".into());
    let c = MediaUri::Local("C.mp3".into());
    for (uri, title) in [(&a, "A"), (&b, "B"), (&c, "C")] {
        assert!(app.push_queue_item(QueueItem::new(uri.clone(), title, Kind::Audio)));
    }
    app.playback.session_mut().uri = Some(MediaUri::Local("source.mp3".into()));
    assert_eq!(native_queue_open(&mut app, 1), (a.clone(), None));
    app.playback.session_mut().uri = Some(a.clone());
    app.finish_media_open();
    assert_eq!(native_queue_open(&mut app, 1), (b.clone(), None));
    start_http_probe(&mut app, &b, crate::MediaOpenIntent::Select);
    let path = rig.dir.0.join("queue.json");
    let saved = std::fs::read(&path).unwrap();
    assert_eq!(app.playback.session_mut().uri, Some(a));
    assert_eq!(native_queue_open(&mut app, 1), (b.clone(), None));
    assert!(app.cancel_in_flight_media_loads());

    // Admission and even a subsequent decoder failure are not confirmation.
    app.playback.session_mut().uri = Some(b.clone());
    app.playback.session_mut().loaded = false;
    app.finish_media_open();
    assert_eq!(app.playlist_view().current_queue_index(), None);
    app.process_session_updates(vec![SessionEvent::Error(-13)], false, Instant::now());
    assert_eq!(native_queue_open(&mut app, 1), (b.clone(), None));
    assert_eq!(app.catalog.queue_played().len(), 1);
    assert_eq!(app.catalog.queue().get(0).unwrap().uri, b);
    assert_eq!(std::fs::read(&path).unwrap(), saved);

    app.finish_media_open();
    app.playback.session_mut().simulate_loaded();
    app.process_session_updates(vec![SessionEvent::Loaded], false, Instant::now());
    assert_eq!(app.playlist_view().current_queue_index(), Some(0));
    assert_eq!(native_queue_open(&mut app, 1), (c, None));
    assert_eq!(app.catalog.queue_played()[1].item.uri, b);
    assert_ne!(std::fs::read(&path).unwrap(), saved);
    app.shutdown_plugins();
}

#[test]
fn previous_cut_in_return_plugin_source_keeps_its_identity_when_queued() {
    use crate::{MediaOpenIntent, StepAction};
    use iris_core::{catalog::QueueItem, library::Kind, media_uri::MediaUri};

    let (_server, mut rig, _, _) = group_visit();
    let mut app = queue_model(&mut rig);
    let resolve = |app: &mut crate::model::AppModel<super::support::FakePlayer>, intent| {
        let now = Instant::now();
        let out = app.resolve_plugin_uri(PLUGIN, "album", "song-A", None, intent, now);
        for effect in &out.effects {
            app.apply_plugin_media_side_effect(effect, now);
        }
    };
    resolve(&mut app, MediaOpenIntent::Select);
    wait_for_queued_open(&mut app);
    confirm_queued_open(&mut app);
    let source = app.playback.session().uri.clone().unwrap();
    assert!(app.plugins.playlist_position(Some(&source)).is_none());
    let a = MediaUri::Local("cut.mp3".into());
    assert!(app.push_queue_item(QueueItem::new(a.clone(), "A", Kind::Audio)));
    assert_eq!(native_queue_open(&mut app, 1), (a.clone(), None));
    assert!(app.advance_plugin_media().0);
    app.playback.session_mut().uri = Some(a.clone());
    app.finish_media_open();
    assert!(app.push_queue_item(QueueItem::new(source.clone(), "Later", Kind::Audio)));
    for cancel in [true, false] {
        let StepAction::OpenMediaUri { uri, intent, .. } = app.step_media(-1, true, Instant::now())
        else {
            panic!("Previous should resolve the standalone plugin source");
        };
        assert_eq!(uri, source);
        assert_eq!(intent, MediaOpenIntent::ReturnSource);
        resolve(&mut app, intent);
        if !cancel {
            wait_for_queued_open(&mut app);
        }
        assert!(app.can_step_media(1));
        let turn = app.step_media(1, true, Instant::now());
        assert!(
            matches!(&turn,
            StepAction::OpenMediaUri { uri, intent: MediaOpenIntent::Select, .. } if uri == &a),
            "{turn:?}"
        );
        assert_eq!(app.catalog.queue().len(), 2);
        assert!(app.catalog.queue_played().is_empty());
        if cancel {
            assert!(app.cancel_in_flight_media_loads());
        }
        assert_eq!(app.catalog.queue_return_anchor(), Some(&source));
        assert_eq!(app.catalog.queue().cursor(), Some(&a));
    }
    confirm_queued_open(&mut app);
    assert!(app.catalog.queue_return_anchor().is_none());
    assert_eq!(app.playlist_view().current_queue_index(), None);
    assert_eq!(native_queue_open(&mut app, 1), (a, None));
    assert_eq!(app.catalog.queue_return_anchor(), Some(&source));
    assert!(app.catalog.queue_played().is_empty());
    app.shutdown_plugins();
}

#[test]
fn native_previous_returns_to_the_plugin_group_after_the_removal_gap_expires() {
    use iris_core::{catalog::QueueItem, library::Kind, media_uri::MediaUri, player::SessionEvent};

    let (_server, mut rig) = loaded_group();
    let source = rig.player.uri.clone().unwrap();
    let mut app = queue_model(&mut rig);
    let local = |i: usize| MediaUri::Local(format!("cut-{i}.mp3").into());
    let items = (0..18)
        .map(|i| QueueItem::new(local(i), "Cut", Kind::Audio))
        .collect();
    assert_eq!(app.insert_queue_items(items, None, false).0, 18);
    for i in 0..2 {
        assert_eq!(native_queue_open(&mut app, 1), (local(i), None));
        assert!(app.advance_plugin_media().0);
        app.playback.session_mut().uri = Some(local(i));
        app.finish_media_open();
    }

    // Keep the current row and evict the previous row's removal gap.
    for _ in 0..16 {
        app.remove_queue_at(1).unwrap();
    }
    let (first, stale) = native_queue_open(&mut app, -1);
    assert_eq!(first, local(0));
    assert!(!app.catalog.queue().owns_or_anchored(&first));
    assert!(!app.catalog.retains_interrupted_source(&first, None));
    assert!(app.push_queue_item(QueueItem::new(local(18), "Later", Kind::Audio)));
    assert!(!app.catalog.retains_interrupted_source(&first, stale));

    // A stale replay and a manual selection of the same file cannot claim
    // the cut-in. A current Previous keeps the cursor through preparation.
    for intent in [
        crate::MediaOpenIntent::Replay(stale.unwrap()),
        crate::MediaOpenIntent::Select,
    ] {
        app.begin_local_uri_open(first.clone(), intent);
        assert!(!app.can_step_media(-1));
        assert!(app.cancel_in_flight_media_loads());
    }
    let (uri, replay) = native_queue_open(&mut app, -1);
    assert_eq!(uri, first);
    let generation =
        app.begin_local_uri_open(uri.clone(), crate::MediaOpenIntent::Replay(replay.unwrap()));
    assert!(app.can_step_media(-1));
    assert_eq!(native_queue_open(&mut app, -1), (first.clone(), replay));
    let intent = app.playback.accept_prepared_local_load(generation).unwrap();
    app.playback.session_mut().uri = Some(uri);
    app.playback.session_mut().loaded = false;
    app.finish_native_open(intent.replay());
    assert_eq!(app.catalog.queue_played().len(), 1);
    assert!(app.can_step_media(-1));
    assert_eq!(native_queue_open(&mut app, -1), (first.clone(), replay));
    app.playback.session_mut().simulate_loaded();
    app.process_session_updates(vec![SessionEvent::Loaded], false, Instant::now());
    assert!(app.catalog.queue_played().is_empty());
    assert!(app.can_step_media(-1));
    assert!(matches!(
        app.step_media(-1, true, Instant::now()),
        crate::StepAction::PluginPlaylist(_)
    ));
    assert_eq!(native_queue_open(&mut app, 1), (first.clone(), None));
    wait_for_queued_open(&mut app);
    assert_eq!(native_queue_open(&mut app, 1), (first.clone(), None));
    assert_eq!(app.catalog.queue_return_anchor(), Some(&source));
    assert_eq!(app.catalog.queue().cursor(), Some(&first));
    confirm_queued_open(&mut app);
    assert!(app.catalog.queue_return_anchor().is_none());
    assert!(app.catalog.queue().cursor().is_none());
    assert_eq!(
        app.plugins.playlist_position(Some(&source)),
        Some((PLUGIN, 2))
    );
    assert_eq!(native_queue_open(&mut app, 1), (first, None));
    app.shutdown_plugins();
}

#[test]
fn native_previous_restores_only_the_confirmed_current_history_occurrence() {
    use iris_core::{catalog::QueueItem, library::Kind, media_uri::MediaUri, player::SessionEvent};

    enum Case {
        Confirm,
        Edit,
        CancelNextProbe,
        Supersede,
        Fail,
    }
    use Case::*;
    for case in [Confirm, Edit, CancelNextProbe, Supersede, Fail] {
        let (_server, mut rig, _, _) = group_visit();
        let mut app = queue_model(&mut rig);
        let a = MediaUri::HttpUrl("https://example.org/pending".into());
        let b = MediaUri::Local("B.mp3".into());
        for (uri, title) in [(&a, "A"), (&b, "B")] {
            assert!(app.push_queue_item(QueueItem::new(uri.clone(), title, Kind::Audio)));
        }
        app.playback.session_mut().uri = Some(MediaUri::Local("source.mp3".into()));
        for target in [&a, &b] {
            assert_eq!(native_queue_open(&mut app, 1), (target.clone(), None));
            app.playback.session_mut().uri = Some(target.clone());
            app.finish_media_open();
        }
        let path = rig.dir.0.join("queue.json");
        let saved = std::fs::read(&path).unwrap();
        let (uri, replay) = native_queue_open(&mut app, -1);
        assert_eq!(uri, a);
        assert!(replay.is_some());
        start_http_probe(&mut app, &a, crate::MediaOpenIntent::Select);
        assert!(app.cancel_in_flight_media_loads());
        assert_eq!(app.playlist_view().current_queue_index(), Some(0));
        assert_eq!(app.catalog.queue_played()[0].item.uri, a);
        assert_eq!(std::fs::read(&path).unwrap(), saved);

        let (uri, replay) = native_queue_open(&mut app, -1);
        app.playback.session_mut().uri = Some(uri);
        app.playback.session_mut().loaded = false;
        app.finish_native_open(replay);
        assert_eq!(std::fs::read(&path).unwrap(), saved);
        match case {
            Confirm => {}
            Edit => assert!(app.push_queue_item(QueueItem::new(
                MediaUri::Local("C.mp3".into()),
                "C",
                Kind::Audio
            ))),
            CancelNextProbe => {
                start_http_probe(&mut app, &a, crate::MediaOpenIntent::Select);
                assert!(app.cancel_in_flight_media_loads());
            }
            Supersede => {
                // Reopening the same URI replaces the session, whereas merely
                // probing and cancelling a second request leaves it intact.
                start_http_probe(&mut app, &a, crate::MediaOpenIntent::Select);
                app.catalog.cancel_remote_load();
                app.playback.commit_media_open_generation();
                app.finish_media_open();
            }
            Fail => {
                app.process_session_updates(vec![SessionEvent::Error(-13)], false, Instant::now());
            }
        }
        let before_load = std::fs::read(&path).unwrap();
        app.playback.session_mut().simulate_loaded();
        app.process_session_updates(vec![SessionEvent::Loaded], false, Instant::now());
        if !matches!(case, Confirm | CancelNextProbe) {
            assert_eq!(app.catalog.queue_played()[0].item.uri, a);
            assert_eq!(app.catalog.queue().get(0).unwrap().uri, b);
            assert_eq!(std::fs::read(&path).unwrap(), before_load);
        } else {
            assert!(app.catalog.queue_played().is_empty());
            assert_eq!(app.catalog.queue().get(0).unwrap().uri, a);
            assert_eq!(app.catalog.queue().get(1).unwrap().uri, b);
            assert_ne!(std::fs::read(&path).unwrap(), before_load);
        }
        app.shutdown_plugins();
    }
}

#[test]
fn native_queue_only_highlights_the_confirmed_occurrence() {
    use crate::sidebar_pages::PlaylistVirtualRow;
    use iris_core::{catalog::QueueItem, library::Kind, media_uri::MediaUri, player::SessionEvent};

    for history in [false, true] {
        let (_server, mut rig, _, _) = group_visit();
        let mut app = queue_model(&mut rig);
        let source = MediaUri::Local("source.mp3".into());
        let a = MediaUri::HttpUrl("https://example.org/stream".into());
        let item = |title| QueueItem::new(a.clone(), title, Kind::Audio);
        app.playback.session_mut().uri = Some(source.clone());
        assert!(app.push_queue_item(item("A2")));
        let replay = if history {
            assert_eq!(native_queue_open(&mut app, 1), (a.clone(), None));
            app.playback.session_mut().uri = Some(a.clone());
            app.finish_media_open();
            app.step_media(1, true, Instant::now());
            assert!(app.catalog.queue().is_empty());
            app.playback.session_mut().uri = Some(source);
            assert!(app.push_queue_item(item("A1")));
            let key = app
                .playlist_view()
                .row_key(PlaylistVirtualRow::PlayedQueue { played_index: 0 })
                .unwrap();
            let Some(crate::StepAction::OpenMediaUri {
                intent: crate::MediaOpenIntent::Replay(target),
                ..
            }) = app.replay_queue_item(&key, Instant::now())
            else {
                panic!("expected native history")
            };
            Some(target)
        } else {
            app.catalog.prepare_native_queue_item(Some(&a), true);
            None
        };
        app.playback.session_mut().uri = Some(a.clone());
        app.playback.session_mut().loaded = false;
        app.finish_native_open(replay);
        if !history {
            assert_eq!(app.remove_queue_at(0).unwrap().title, "A2");
            assert!(app.push_queue_item(item("A1")));
        }
        app.broadcast_plugin_queue_changed(Instant::now());
        assert_eq!(
            app.playlist_view().current_queue_index(),
            None,
            "history={history}"
        );
        assert_eq!(app.plugins.workspace_meta_mut().queue_index, None);

        app.playback.session_mut().simulate_loaded();
        app.process_session_updates(vec![SessionEvent::Loaded], false, Instant::now());
        app.broadcast_plugin_queue_changed(Instant::now());
        assert_eq!(
            app.playlist_view().current_queue_index(),
            history.then_some(0)
        );
        assert_eq!(
            app.plugins.workspace_meta_mut().queue_index,
            history.then_some(0)
        );
        assert_eq!(
            app.catalog.queue().get(0).unwrap().title,
            if history { "A2" } else { "A1" }
        );
        app.shutdown_plugins();
    }
}

#[test]
fn expiring_queued_plugin_after_seeking_the_previous_track_releases_its_position() {
    use super::support::package_zip_with_sources;
    use crate::{plugins::PENDING_INTENT_TTL, sidebar_pages::PlaylistVirtualRow};
    use iris_core::{catalog::QueueItem, library::Kind, media_uri::MediaUri};

    let mut rig = AppRig::new("queue-expire-seek");
    let zip = package_zip_with_sources(
        PLUGIN,
        &[Capability::MediaSource],
        &[],
        &[],
        &[SourceDescriptor {
            id: "album".into(),
            name: "Album".into(),
            ..Default::default()
        }],
        None,
        &build_routed_wat(&[], &command_reply(Vec::new())),
    );
    rig.install_zip_dormant(PLUGIN, &zip);
    let mut app = queue_model(&mut rig);
    let source = MediaUri::Local("S.mp3".into());
    app.playback.session_mut().uri = Some(source.clone());
    app.finish_media_open();
    let selected = MediaUri::Plugin {
        plugin_id: PLUGIN.into(),
        source_id: "album".into(),
        entry_id: "B".into(),
    };
    assert!(app.push_queue_item(QueueItem::new(selected.clone(), "B", Kind::Audio)));
    assert!(app.push_queue_item(QueueItem::new(
        MediaUri::Local("C.mp3".into()),
        "C",
        Kind::Audio
    )));
    start_queued_plugin_row(&mut app, PlaylistVirtualRow::Queue { queue_index: 0 }, true);
    assert_eq!(app.catalog.preparing_manual_queue(), Some(&selected));
    let expiry = app.plugins.pending_intents()[0].created_at + PENDING_INTENT_TTL;
    let before = app.plugins.generation();
    assert!(app.seek_absolute(39.0).repositioned);
    assert_ne!(app.plugins.generation().seek, before.seek);
    let (expired, _) = app.poll_plugins(expiry);
    for effect in &expired.effects {
        app.apply_plugin_media_side_effect(effect, expiry);
    }
    assert!(!app.has_media_load_pending());
    assert_eq!(app.catalog.preparing_manual_queue(), None);
    assert_eq!(app.playback.session().uri, Some(source));
    assert_eq!(app.catalog.queue().len(), 2);
    assert!(matches!(
        app.step_media(1, true, expiry),
        crate::StepAction::OpenMediaUri { uri, .. } if uri == selected
    ));
    app.shutdown_plugins();
}

#[test]
fn pending_manual_turn_cannot_replay_the_previous_track_for_a_single_row() {
    use crate::{MediaOpenIntent, StepAction, sidebar_pages::PlaylistVirtualRow};
    use iris_core::{catalog::QueueItem, library::Kind, media_uri::MediaUri};

    for plugin in [false, true] {
        let (_server, mut rig, visit, first) = group_visit();
        let mut app = queue_model(&mut rig);
        let source = MediaUri::Local("source.mp3".into());
        app.playback.session_mut().uri = Some(source.clone());
        app.finish_media_open();
        if plugin {
            app.queue_visit_entry(visit, &first, false);
            start_queued_plugin_row(&mut app, PlaylistVirtualRow::Queue { queue_index: 0 }, true);
        } else {
            let http = MediaUri::HttpUrl("https://example.org/probe".into());
            assert!(app.push_queue_item(QueueItem::new(http.clone(), "B", Kind::Audio)));
            start_http_probe(&mut app, &http, MediaOpenIntent::ManualQueue);
        }
        assert_eq!(app.playback.session().uri.as_ref(), Some(&source));
        // Hardware keys can bypass the disabled Previous/Next buttons.
        for delta in [-1, 1] {
            assert!(!app.can_step_media(delta));
            let action = app.step_media(delta, true, Instant::now());
            assert!(
                matches!(action, StepAction::Noop),
                "plugin={plugin}: {action:?}"
            );
        }
        if plugin {
            wait_for_queued_open(&mut app);
        } else {
            app.catalog.cancel_remote_load();
            app.playback.commit_media_open_generation();
            app.playback.session_mut().uri = Some(app.catalog.queue().get(0).unwrap().uri.clone());
            app.playback.session_mut().loaded = false;
            app.finish_media_open();
        }
        assert!(matches!(
            app.step_media(1, true, Instant::now()),
            StepAction::Noop
        ));
        confirm_queued_open(&mut app);
        for delta in [-1, 1] {
            assert!(matches!(
                app.step_media(delta, true, Instant::now()),
                StepAction::ReplayCurrent
            ));
        }
        app.shutdown_plugins();
    }
}

#[test]
fn pending_manual_turn_follows_plugin_and_http_selections_without_consuming_the_cut_in() {
    use crate::{MediaOpenIntent, StepAction, sidebar_pages::PlaylistVirtualRow};
    use iris_core::{catalog::QueueItem, library::Kind, media_uri::MediaUri};

    let (_server, mut rig, visit, first) = group_visit();
    let (mut app, _) = start_cut_in(&mut rig, visit, &first);
    let http = MediaUri::HttpUrl("https://example.org/probe".into());
    let local = MediaUri::Local("D.mp3".into());
    for uri in [&http, &local] {
        assert!(app.push_queue_item(QueueItem::new(uri.clone(), "Same", Kind::Audio)));
    }
    let cursor = app.catalog.queue().cursor().cloned();
    start_queued_plugin_row(&mut app, PlaylistVirtualRow::Queue { queue_index: 1 }, true);
    for admitted in [false, true] {
        if admitted {
            wait_for_queued_open(&mut app);
        }
        assert!(app.can_step_media(1));
        assert!(matches!(app.step_media(1, true, Instant::now()),
            StepAction::OpenMediaUri { uri, intent: MediaOpenIntent::ManualQueue, .. } if uri == http));
    }
    start_http_probe(&mut app, &http, MediaOpenIntent::ManualQueue);
    assert!(matches!(app.step_media(1, true, Instant::now()),
        StepAction::OpenMediaUri { uri, intent: MediaOpenIntent::ManualQueue, .. } if uri == local));
    assert!(app.cancel_in_flight_media_loads());
    assert_eq!(app.catalog.queue().cursor(), cursor.as_ref());
    assert_eq!(app.catalog.queue().len(), 4);
    assert!(app.catalog.queue_played().is_empty());
    app.shutdown_plugins();
}

#[test]
fn failed_manual_plugin_click_keeps_the_cut_in_after_the_target_was_removed() {
    use crate::sidebar_pages::PlaylistVirtualRow;
    use iris_core::{catalog::QueueItem, library::Kind, media_uri::MediaUri, player::SessionEvent};

    let (_server, mut rig, visit, first) = group_visit();
    let (mut app, _) = start_cut_in(&mut rig, visit, &first);
    let next = MediaUri::Local("C.mp3".into());
    assert!(app.push_queue_item(QueueItem::new(next.clone(), "C", Kind::Audio)));
    start_queued_plugin_row(&mut app, PlaylistVirtualRow::Queue { queue_index: 1 }, true);
    wait_for_queued_open(&mut app);
    assert_eq!(app.remove_queue_at(1).unwrap().title, "B");
    app.process_session_updates(vec![SessionEvent::Error(-13)], false, Instant::now());
    assert_eq!(native_queue_open(&mut app, 1), (next, None));
    assert_eq!(app.catalog.queue_played().len(), 1);
    assert_eq!(app.catalog.queue_played()[0].item.title, "A2");
    assert_eq!(app.catalog.queue().get(0).unwrap().title, "C");
    app.shutdown_plugins();
}

#[test]
fn manual_plugin_click_only_ends_a_cut_in_on_confirmation() {
    use crate::sidebar_pages::PlaylistVirtualRow;
    use iris_core::media_uri::MediaUri;

    let (_server, mut rig, visit, first) = group_visit();
    let mut app = queue_model(&mut rig);
    let source = MediaUri::Local("source.mp3".into());
    app.playback.session_mut().uri = Some(source.clone());
    app.queue_visit_entry(visit, &first, false);
    app.step_media(1, true, Instant::now());
    play_queued_plugin_row(&mut app, PlaylistVirtualRow::Queue { queue_index: 0 });
    assert_eq!(app.catalog.queue_return_anchor(), Some(&source));
    let item = app.catalog.queue().get(0).unwrap().clone();
    for cancel in [true, false] {
        start_queued_plugin_row(&mut app, PlaylistVirtualRow::Queue { queue_index: 0 }, true);
        if cancel {
            assert!(app.cancel_in_flight_media_loads());
            assert_eq!(app.catalog.queue_return_anchor(), Some(&source));
        } else {
            wait_for_queued_open(&mut app);
            assert_eq!(app.catalog.queue_return_anchor(), Some(&source));
            confirm_queued_open(&mut app);
        }
    }
    assert!(app.catalog.queue_return_anchor().is_none());
    assert_eq!(app.playlist_view().current_queue_index(), Some(0));
    assert_eq!(app.catalog.queue().items(), [item]);
    app.shutdown_plugins();
}

#[test]
fn manual_open_cannot_select_a_reinserted_alias_or_displace_a_playing_row_on_cancel() {
    use crate::sidebar_pages::PlaylistVirtualRow;
    for cancel in [false, true] {
        let (_server, mut rig, visit, first) = group_visit();
        let rows = &rig.ctrl.catalog_visits.visit(visit).unwrap().entries;
        let alias = rows[1].key.clone();
        let other = rows[2].key.clone();
        let mut app = queue_model(&mut rig);
        for key in [&first, &other] {
            app.queue_visit_entry(visit, key, false);
        }
        let a = PlaylistVirtualRow::Queue { queue_index: 0 };
        if cancel {
            play_queued_plugin_row(&mut app, a);
            start_queued_plugin_row(&mut app, PlaylistVirtualRow::Queue { queue_index: 1 }, true);
            assert!(app.cancel_in_flight_media_loads());
            assert_eq!(app.playlist_view().current_queue_index(), Some(0));
        } else {
            start_queued_plugin_row(&mut app, a, true);
            wait_for_queued_open(&mut app);
            assert_eq!(app.remove_queue_at(0).unwrap().title, "A2");
            app.queue_visit_entry(visit, &alias, true);
            confirm_queued_open(&mut app);
            assert_eq!(app.catalog.queue().get(0).unwrap().title, "A1");
            assert_eq!(app.playlist_view().current_queue_index(), None);
        }
        app.shutdown_plugins();
    }
}

#[test]
fn manual_and_history_queue_selection_never_report_an_unconfirmed_alias() {
    use crate::sidebar_pages::PlaylistVirtualRow;
    use iris_core::media_uri::MediaUri;

    for manual in [true, false] {
        let (_server, mut rig, visit, first) = group_visit();
        let rows = &rig.ctrl.catalog_visits.visit(visit).unwrap().entries;
        let alias = rows[1].key.clone();
        let other = rows[2].key.clone();
        let mut app = queue_model(&mut rig);
        for key in [&first, &other] {
            app.queue_visit_entry(visit, key, false);
        }
        let live = PlaylistVirtualRow::Queue { queue_index: 0 };
        if manual {
            start_queued_plugin_row(&mut app, live, true);
            wait_for_queued_open(&mut app);
            confirm_queued_open(&mut app);
            assert_eq!(app.playlist_view().current_queue_index(), Some(0));
            assert_eq!(app.remove_queue_at(0).unwrap().title, "A2");
        } else {
            let source = MediaUri::Local("source.mp3".into());
            app.playback.session_mut().uri = Some(source.clone());
            for _ in 0..2 {
                app.step_media(1, true, Instant::now());
                play_queued_plugin_row(&mut app, live);
            }
            app.step_media(1, true, Instant::now());
            assert!(app.catalog.queue().is_empty());
            app.playback.session_mut().uri = Some(source);
        }
        app.queue_visit_entry(visit, &alias, true);
        assert!(app.catalog.queue_return_anchor().is_none());
        if !manual {
            start_queued_plugin_row(
                &mut app,
                PlaylistVirtualRow::PlayedQueue { played_index: 0 },
                false,
            );
            wait_for_queued_open(&mut app);
        }
        app.broadcast_plugin_queue_changed(Instant::now());
        assert_eq!(app.catalog.queue().get(0).unwrap().title, "A1");
        assert_eq!(app.playlist_view().current_queue_index(), None);
        assert_eq!(app.plugins.workspace_meta_mut().queue_index, None);
        if manual {
            assert!(app.can_step_media(1));
            assert!(matches!(app.step_media(1, true, Instant::now()),
                crate::StepAction::OpenMediaUri { title: Some(title), .. } if title == "A1"));
            play_queued_plugin_row(&mut app, live);
        } else {
            confirm_queued_open(&mut app);
            assert_eq!(app.catalog.queue().get(0).unwrap().title, "A2");
        }
        app.broadcast_plugin_queue_changed(Instant::now());
        assert_eq!(app.playlist_view().current_queue_index(), Some(0));
        assert_eq!(app.plugins.workspace_meta_mut().queue_index, Some(0));
        app.shutdown_plugins();
    }
}

#[test]
fn previous_restores_the_predecessor_before_the_gap_even_if_the_alias_is_next() {
    use crate::{StepAction, sidebar_pages::PlaylistVirtualRow};
    use iris_core::{catalog::QueueItem, library::Kind, media_uri::MediaUri};

    let (_server, mut rig, visit, first) = group_visit();
    let rows = &rig.ctrl.catalog_visits.visit(visit).unwrap().entries;
    let alias = rows[1].key.clone();
    let other = rows[2].key.clone();
    let mut app = queue_model(&mut rig);
    for key in [&other, &first] {
        app.queue_visit_entry(visit, key, false);
    }
    assert!(app.push_queue_item(QueueItem::new(
        MediaUri::Local("C.mp3".into()),
        "C",
        Kind::Audio
    )));
    let source = MediaUri::Local("source.mp3".into());
    app.playback.session_mut().uri = Some(source.clone());
    for expected in ["B", "A2"] {
        assert!(matches!(app.step_media(1, true, Instant::now()),
            StepAction::OpenMediaUri { title: Some(title), .. } if title == expected));
        play_queued_plugin_row(&mut app, PlaylistVirtualRow::Queue { queue_index: 0 });
    }
    assert_eq!(app.remove_queue_at(0).unwrap().title, "A2");
    app.queue_visit_entry(visit, &alias, true);
    assert_eq!(app.playlist_view().current_queue_index(), None);
    assert!(matches!(
        app.step_media(-1, true, Instant::now()),
        StepAction::PluginPlaylist(_)
    ));
    wait_for_queued_open(&mut app);
    confirm_queued_open(&mut app);
    assert!(app.catalog.queue_played().is_empty());
    assert_eq!(
        app.catalog
            .queue()
            .items()
            .iter()
            .map(|row| row.title.as_str())
            .collect::<Vec<_>>(),
        ["B", "A1", "C"]
    );
    assert!(
        matches!(app.step_media(-1, true, Instant::now()), StepAction::OpenMediaUri { uri, .. } if uri == source)
    );
    app.shutdown_plugins();
}

#[test]
fn previous_restores_the_consumed_source_row_even_if_its_uri_was_queued_again() {
    use crate::catalog::StepAction;
    use crate::sidebar_pages::PlaylistVirtualRow;
    use iris_core::media_uri::MediaUri;

    enum Case {
        KeepAlias,
        RemoveAlias,
        EnterPrivacy,
        DisableSource,
        ClickAlias,
        ClickHistory,
        ClickAfterReturn,
    }
    use Case::*;
    for case in [
        KeepAlias,
        RemoveAlias,
        EnterPrivacy,
        DisableSource,
        ClickAlias,
        ClickHistory,
        ClickAfterReturn,
    ] {
        let (_server, mut rig, visit, key) = group_visit();
        let rows = &rig.ctrl.catalog_visits.visit(visit).unwrap().entries;
        let alias = rows[1].key.clone();
        let other = rows[2].key.clone();
        let mut app = queue_model(&mut rig);
        for k in [&key, &other] {
            app.queue_visit_entry(visit, k, false);
        }
        let a = app.catalog.queue().get(0).unwrap().uri.clone();
        let b = app.catalog.queue().get(1).unwrap().uri.clone();
        app.catalog
            .begin_queue_cut_in(&app.plugins, &MediaUri::Local("anchor.mp3".into()));
        let current = PlaylistVirtualRow::Queue { queue_index: 0 };
        play_queued_plugin_row(&mut app, current);
        assert!(
            matches!(app.step_media(1, true, Instant::now()), StepAction::OpenMediaUri { uri, .. } if uri == b)
        );
        play_queued_plugin_row(&mut app, current);
        if matches!(case, ClickAfterReturn) {
            app.step_media(1, true, Instant::now());
            assert!(app.catalog.queue().is_empty());
            app.playback.session_mut().uri = Some(MediaUri::Local("anchor.mp3".into()));
        } else if !matches!(case, ClickHistory) {
            app.queue_visit_entry(visit, &alias, true);
            assert_eq!(app.queue_visit_metadata(&a).unwrap().title, "A1");
        }
        let history = PlaylistVirtualRow::PlayedQueue { played_index: 0 };
        let pressed = app.playlist_view().row_key(history).unwrap();
        match case {
            KeepAlias => {}
            RemoveAlias => assert!(app.remove_queue_uri(&a)),
            EnterPrivacy => {
                app.catalog.sync_queue_privacy(true);
            }
            DisableSource => {
                app.toggle_plugin_enabled(PLUGIN, false, Instant::now());
                app.poll_plugins_until("disabled queue provider", |app| {
                    app.plugins.plugin_identity(PLUGIN).is_none()
                });
            }
            ClickAlias | ClickHistory | ClickAfterReturn => {
                let revision = app.catalog.queue().revision();
                play_queued_plugin_row(&mut app, history);
                let details = app
                    .plugins
                    .active_stream_meta()
                    .unwrap()
                    .details
                    .as_ref()
                    .unwrap();
                assert_eq!(details.creator.as_deref(), Some("Creator"));
                let view = app.playlist_view();
                if matches!(case, ClickAlias) {
                    assert_eq!(view.current_queue_index(), Some(1));
                    assert_eq!(view.queue_item_by_index(1).unwrap().title, "A2");
                    assert_eq!(app.queue_visit_metadata(&a).unwrap().title, "A2");
                    assert!(app.replay_queue_item(&pressed, Instant::now()).is_none());
                    assert!(
                        matches!(app.step_media(1,true,Instant::now()),StepAction::OpenMediaUri {uri,..} if uri == b)
                    );
                    assert_eq!(app.catalog.queue_played().last().unwrap().item.title, "A2");
                } else {
                    assert_eq!(view.current_queue_index(), None);
                    assert_eq!(app.catalog.queue().revision(), revision);
                    assert_eq!(
                        app.catalog.queue().len(),
                        usize::from(matches!(case, ClickHistory))
                    );
                }
                app.shutdown_plugins();
                continue;
            }
        }
        let revoked = matches!(case, EnterPrivacy | DisableSource);
        if revoked {
            assert!(!app.playlist_view().matches_row(&pressed));
            assert!(app.replay_queue_item(&pressed, Instant::now()).is_none());
        }
        let revision = app.catalog.queue().revision();
        let StepAction::PluginPlaylist(out) = app.step_media(-1, true, Instant::now()) else {
            panic!("expected a request to restore A2")
        };
        assert_eq!(app.catalog.queue().revision(), revision);
        assert_eq!(app.catalog.queue_played().len(), 1);
        if matches!(case, DisableSource) {
            assert!(out.effects.contains(&PluginSideEffect::MediaLoadCancelled));
            assert!(!app.plugins.has_pending_resolve());
            assert!(app.queue_visit_metadata(&a).is_none());
            assert_eq!(app.catalog.queue().get(1).unwrap().title, "A1");
            app.shutdown_plugins();
            continue;
        }
        wait_for_queued_open(&mut app);
        assert_eq!(app.catalog.queue().revision(), revision);
        confirm_queued_open(&mut app);
        assert_ne!(app.catalog.queue().revision(), revision);
        assert_eq!(app.playback.session_mut().uri.as_ref(), Some(&a));
        assert_eq!(app.catalog.queue().len(), 2);
        assert_eq!(app.catalog.queue().get(0).unwrap().title, "A2");
        assert_eq!(app.catalog.queue().get(1).unwrap().uri, b);
        assert!(app.catalog.queue_played().is_empty());
        let metadata = app.catalog.queue_visit_metadata(&app.plugins, &a);
        if revoked {
            assert!(metadata.is_none());
        } else {
            let (row, folder) = metadata.unwrap();
            assert_eq!(row.title, "A2");
            assert_eq!(folder, Some("disc"));
            assert_eq!(
                row.details.as_ref().unwrap().cover_revision.as_deref(),
                Some("cover-1")
            );
        }
        assert!(!app.playlist_view().matches_row(&pressed));
        assert!(app.replay_queue_item(&pressed, Instant::now()).is_none());
        assert!(!app.plugins.has_pending_resolve());
        app.shutdown_plugins();
    }
}

/// The source offers A2 with a cover and creator, A1 without them (same
/// playback URI), and B. Start an actual cut-in and confirm A2.
fn start_cut_in(
    rig: &mut AppRig,
    visit: u64,
    first: &crate::CatalogEntryKey,
) -> (
    crate::model::AppModel<super::support::FakePlayer>,
    crate::CatalogEntryKey,
) {
    use crate::sidebar_pages::PlaylistVirtualRow;
    use iris_core::media_uri::MediaUri;

    let rows = &rig.ctrl.catalog_visits.visit(visit).unwrap().entries;
    let alias = rows[1].key.clone();
    let other = rows[2].key.clone();
    let mut app = queue_model(rig);
    for key in [first, &other] {
        app.queue_visit_entry(visit, key, false);
    }
    let source = MediaUri::Local("source.mp3".into());
    app.playback.session_mut().uri = Some(source.clone());
    assert!(matches!(
        app.step_media(1, true, Instant::now()),
        crate::catalog::StepAction::OpenMediaUri { title: Some(title), .. } if title == "A2"
    ));
    play_queued_plugin_row(&mut app, PlaylistVirtualRow::Queue { queue_index: 0 });
    assert_eq!(app.catalog.queue_return_anchor(), Some(&source));
    (app, alias)
}

#[test]
fn queue_replay_commits_only_a_current_successful_load_and_preserves_the_file_on_failure() {
    use crate::catalog::StepAction;
    use crate::sidebar_pages::PlaylistVirtualRow;
    use iris_core::player::SessionEvent;

    #[derive(Clone, Copy)]
    enum Case {
        RejectOpen,
        Cancel,
        Reorder,
        RetryPrevious,
        Supersede,
        Advance,
    }
    use Case::*;

    for case in [
        RejectOpen,
        Cancel,
        Reorder,
        RetryPrevious,
        Supersede,
        Advance,
    ] {
        let (_server, mut rig, visit, first) = group_visit();
        let (mut app, alias) = start_cut_in(&mut rig, visit, &first);
        let a = app.catalog.queue().get(0).unwrap().uri.clone();
        assert!(matches!(
            app.step_media(1, true, Instant::now()),
            StepAction::OpenMediaUri { .. }
        ));
        let live = PlaylistVirtualRow::Queue { queue_index: 0 };
        play_queued_plugin_row(&mut app, live);
        app.queue_visit_entry(visit, &alias, true);
        assert_eq!(app.queue_visit_metadata(&a).unwrap().title, "A1");
        let read = || std::fs::read(rig.dir.0.join("queue.json")).unwrap();
        let mut saved = read();
        let revision = app.catalog.queue().revision();
        app.playback.session_mut().fail_open_scoped = matches!(case, RejectOpen);
        if matches!(case, RetryPrevious) {
            assert!(matches!(
                app.step_media(-1, true, Instant::now()),
                StepAction::PluginPlaylist(_)
            ));
        } else {
            start_queued_plugin_row(
                &mut app,
                PlaylistVirtualRow::PlayedQueue { played_index: 0 },
                false,
            );
        }
        assert_eq!(read(), saved);
        assert_eq!(app.catalog.queue().revision(), revision);
        assert_eq!(app.catalog.queue_played()[0].item.title, "A2");
        match case {
            RejectOpen => wait_until("history open rejected", || {
                let (out, _) = app.poll_plugins(Instant::now());
                out.effects
                    .contains(&PluginSideEffect::MediaOpenFailed { show_toast: true })
            }),
            Cancel => {
                assert!(app.cancel_in_flight_media_loads());
                assert!(!app.plugins.has_pending_resolve());
            }
            Reorder => {
                wait_for_queued_open(&mut app);
                assert_eq!(read(), saved);
                assert!(app.move_queue_slot(0, 1));
                saved = read();
                confirm_queued_open(&mut app);
                assert_eq!(app.playlist_view().current_queue_index(), None);
            }
            RetryPrevious => {
                wait_for_queued_open(&mut app);
                app.process_session_updates(vec![SessionEvent::Error(-13)], false, Instant::now());
                assert_eq!(read(), saved);
                assert_eq!(app.catalog.queue_played()[0].item.title, "A2");
                assert_eq!(app.queue_visit_metadata(&a).unwrap().title, "A1");
                app.retry_stream(Instant::now()).unwrap();
                wait_for_queued_open(&mut app);
                assert_eq!(read(), saved);
                confirm_queued_open(&mut app);
                assert_ne!(read(), saved);
                assert!(app.catalog.queue_played().is_empty());
                assert_eq!(app.catalog.queue().get(0).unwrap().title, "A2");
                assert_eq!(app.queue_visit_metadata(&a).unwrap().title, "A2");
                app.shutdown_plugins();
                continue;
            }
            Advance => {
                wait_for_queued_open(&mut app);
                assert_eq!(app.playlist_view().current_queue_index(), None);
                assert!(app.can_step_media(1));
                assert!(
                    matches!(app.step_media(1, true, Instant::now()), StepAction::OpenMediaUri { title: Some(title), .. } if title == "A1")
                );
                assert_eq!(app.catalog.queue_played().last().unwrap().item.title, "B");
                assert_eq!(app.queue_visit_metadata(&a).unwrap().title, "A1");
                play_queued_plugin_row(&mut app, live);
                assert_eq!(app.catalog.queue_played()[0].item.title, "A2");
                app.shutdown_plugins();
                continue;
            }
            Supersede => {
                wait_for_queued_open(&mut app);
                play_queued_plugin_row(&mut app, live);
                assert_eq!(app.playlist_view().current_queue_index(), Some(0));
            }
        }
        assert_eq!(read(), saved);
        assert_eq!(app.queue_visit_metadata(&a).unwrap().title, "A1");
        assert_eq!(app.catalog.queue_played()[0].item.title, "A2");
        app.shutdown_plugins();
    }
}

#[test]
fn previous_keeps_cut_in_history_while_the_scoped_player_is_idle() {
    use crate::catalog::StepAction;
    use crate::sidebar_pages::PlaylistVirtualRow;
    use iris_core::{catalog::QueueItem, library::Kind, media_uri::MediaUri};

    let (_server, mut rig, visit, first) = group_visit();
    let (mut app, _) = start_cut_in(&mut rig, visit, &first);
    let source = app.catalog.queue_return_anchor().unwrap().clone();
    assert!(app.push_queue_item(QueueItem::new(
        MediaUri::Local("C.mp3".into()),
        "C",
        Kind::Audio,
    )));
    assert!(matches!(app.step_media(1, true, Instant::now()),
        StepAction::OpenMediaUri { title: Some(title), .. } if title == "B"));
    // Expire A's removal gap before Previous starts. Once A is admitted,
    // neither an idle player nor a recent gap can identify the cut-in.
    let extra = (0..16)
        .map(|i| {
            QueueItem::new(
                MediaUri::Local(format!("extra-{i}.mp3").into()),
                "Extra",
                Kind::Audio,
            )
        })
        .collect();
    assert_eq!(app.insert_queue_items(extra, None, false).0, 16);
    for _ in 0..16 {
        app.remove_queue_at(2).unwrap();
    }
    start_queued_plugin_row(
        &mut app,
        PlaylistVirtualRow::Queue { queue_index: 0 },
        false,
    );
    assert!(app.plugins.scoped_released());
    // Session::release_scoped stops A before B resolves.
    app.playback.session_mut().uri = None;
    app.playback.session_mut().loaded = false;

    for cancel in [true, false] {
        assert!(app.can_step_media(-1));
        let now = Instant::now();
        let StepAction::PluginPlaylist(out) = app.step_media(-1, true, now) else {
            panic!("expected A2 from the cut-in history");
        };
        for effect in &out.effects {
            app.apply_plugin_media_side_effect(effect, now);
        }
        assert!(app.plugins.has_pending_resolve());
        assert_eq!(app.catalog.queue_played()[0].item.title, "A2");
        assert_eq!(app.catalog.queue().get(0).unwrap().title, "B");
        if cancel {
            assert!(app.cancel_in_flight_media_loads());
        }
    }
    wait_for_queued_open(&mut app);
    let admitted = app.playback.session().uri.as_ref().unwrap();
    assert!(!app.catalog.queue().owns_or_anchored(admitted));
    assert!(app.can_step_media(-1));
    confirm_queued_open(&mut app);
    assert!(app.catalog.queue_played().is_empty());
    assert_eq!(app.catalog.queue().get(0).unwrap().title, "A2");
    assert_eq!(app.catalog.queue().get(1).unwrap().title, "B");
    assert_eq!(native_queue_open(&mut app, -1), (source, None));
    app.shutdown_plugins();
}

#[test]
fn cut_in_next_does_not_consume_a_resolving_or_failed_successor() {
    use crate::catalog::StepAction;
    use crate::sidebar_pages::PlaylistVirtualRow;
    use iris_core::{catalog::QueueItem, library::Kind, media_uri::MediaUri, player::SessionEvent};

    #[derive(Clone, Copy, Debug)]
    enum Case {
        Resolving,
        Loading,
        Rejected,
        DecodeFailed,
        RemovedBeforeLoad,
    }
    use Case::*;
    for case in [
        Resolving,
        Loading,
        Rejected,
        DecodeFailed,
        RemovedBeforeLoad,
    ] {
        let (_server, mut rig, visit, first) = group_visit();
        let (mut app, _) = start_cut_in(&mut rig, visit, &first);
        assert!(app.push_queue_item(QueueItem::new(
            MediaUri::Local("C.mp3".into()),
            "C",
            Kind::Audio
        )));
        assert!(matches!(app.step_media(1, true, Instant::now()),
            StepAction::OpenMediaUri { title: Some(title), .. } if title == "B"));
        app.playback.session_mut().fail_open_scoped = matches!(case, Rejected);
        start_queued_plugin_row(
            &mut app,
            PlaylistVirtualRow::Queue { queue_index: 0 },
            false,
        );
        match case {
            Resolving => {}
            Rejected => wait_until("B rejected", || {
                app.poll_plugins(Instant::now())
                    .0
                    .effects
                    .contains(&PluginSideEffect::MediaOpenFailed { show_toast: true })
            }),
            Loading | DecodeFailed | RemovedBeforeLoad => {
                wait_for_queued_open(&mut app);
                if matches!(case, DecodeFailed) {
                    app.process_session_updates(
                        vec![SessionEvent::Error(-13)],
                        false,
                        Instant::now(),
                    );
                }
                if matches!(case, RemovedBeforeLoad) {
                    assert_eq!(app.remove_queue_at(0).unwrap().title, "B");
                }
            }
        }
        let path = rig.dir.0.join("queue.json");
        let saved = std::fs::read(&path).unwrap();
        let expected = if matches!(case, RemovedBeforeLoad) {
            "C"
        } else {
            "B"
        };
        assert!(app.can_step_media(1), "{case:?}");
        let action = app.step_media(1, true, Instant::now());
        assert!(
            matches!(&action, StepAction::OpenMediaUri { title: Some(title), .. } if title == expected),
            "{case:?}: {action:?}"
        );
        assert_eq!(app.catalog.queue_played().len(), 1, "{case:?}");
        assert_eq!(app.catalog.queue_played()[0].item.title, "A2");
        assert_eq!(app.catalog.queue().get(0).unwrap().title, expected);
        assert_eq!(std::fs::read(&path).unwrap(), saved);
        app.shutdown_plugins();
    }
}

#[test]
fn pending_manual_turn_distinguishes_the_clicked_alias_from_the_removed_track() {
    use crate::{MediaOpenIntent, StepAction, sidebar_pages::PlaylistVirtualRow};
    use iris_core::{catalog::QueueItem, library::Kind, media_uri::MediaUri};

    for admitted in [false, true] {
        let (_server, mut rig, visit, first) = group_visit();
        let (mut app, alias) = start_cut_in(&mut rig, visit, &first);
        assert_eq!(app.remove_queue_at(0).unwrap().title, "A2");
        app.queue_visit_entry(visit, &alias, true);
        assert!(app.push_queue_item(QueueItem::new(
            MediaUri::Local("C.mp3".into()),
            "C",
            Kind::Audio
        )));
        assert_eq!(app.catalog.queue().get(0).unwrap().title, "A1");
        start_queued_plugin_row(&mut app, PlaylistVirtualRow::Queue { queue_index: 0 }, true);
        if admitted {
            wait_for_queued_open(&mut app);
        }
        for removed in [false, true] {
            if removed {
                // B | C A2. Neither the original A2 gap at zero nor the new
                // alias at the tail is where the clicked A1 was removed.
                assert!(app.move_queue_slot(0, 1));
                assert_eq!(app.remove_queue_at(1).unwrap().title, "A1");
                app.queue_visit_entry(visit, &first, false);
                assert_eq!(app.catalog.queue().get(2).unwrap().title, "A2");
            }
            let neighbors = if removed { ["C", "B"] } else { ["B", "C"] };
            for (delta, expected) in [1, -1].into_iter().zip(neighbors) {
                assert!(app.can_step_media(delta));
                let action = app.step_media(delta, true, Instant::now());
                assert!(
                    matches!(&action, StepAction::OpenMediaUri {
                    title: Some(title), intent: MediaOpenIntent::ManualQueue, ..
                } if title == expected),
                    "admitted={admitted} removed={removed} delta={delta}: {action:?}"
                );
            }
        }
        assert!(app.catalog.queue_played().is_empty());
        assert_eq!(app.catalog.queue().len(), 3);
        // Starting C releases the plugin decoder. Cancelling C must return
        // to the original cut-in at gap zero, not the dropped A1 at gap one.
        app.cancel_in_flight_media_loads();
        assert!(app.advance_plugin_media().0);
        app.begin_local_uri_open(
            MediaUri::Local("C.mp3".into()),
            MediaOpenIntent::ManualQueue,
        );
        assert!(app.cancel_in_flight_media_loads());
        assert!(matches!(app.step_media(1, true, Instant::now()),
            StepAction::OpenMediaUri { title: Some(title), .. } if title == "B"));
        assert_eq!(app.catalog.queue_played()[0].item.title, "A2");
        app.shutdown_plugins();
    }
}

#[test]
fn explicit_play_next_after_removal_opens_the_requested_alias_before_the_successor() {
    use crate::catalog::StepAction;
    use crate::sidebar_pages::PlaylistVirtualRow;

    let (_server, mut rig, visit, first) = group_visit();
    let (mut app, alias) = start_cut_in(&mut rig, visit, &first);
    let a = app.remove_queue_at(0).unwrap().uri;
    app.queue_visit_entry(visit, &alias, true);
    assert_eq!(app.catalog.queue().get(1).unwrap().title, "B");
    assert_eq!(app.playlist_view().current_queue_index(), None);
    assert!(app.can_step_media(1));
    assert!(matches!(app.step_media(1, true, Instant::now()),
        StepAction::OpenMediaUri { title: Some(title), .. } if title == "A1"));
    assert_eq!(app.catalog.queue_played()[0].item.title, "A2");
    assert_eq!(app.queue_visit_metadata(&a).unwrap().title, "A1");
    play_queued_plugin_row(&mut app, PlaylistVirtualRow::Queue { queue_index: 0 });
    assert_eq!(app.playlist_view().current_queue_index(), Some(0));
    assert_eq!(
        app.plugins
            .active_stream_meta()
            .unwrap()
            .details
            .as_ref()
            .unwrap()
            .creator,
        None
    );
    app.shutdown_plugins();
}

#[test]
fn appending_an_alias_of_the_removed_cut_in_preserves_the_successor() {
    use crate::catalog::StepAction;
    use crate::sidebar_pages::PlaylistVirtualRow;

    let (_server, mut rig, visit, first) = group_visit();
    let (mut app, alias) = start_cut_in(&mut rig, visit, &first);
    let a = app.remove_queue_at(0).unwrap().uri;
    app.queue_visit_entry(visit, &alias, false);
    assert_eq!(app.playlist_view().current_queue_index(), None);
    app.broadcast_plugin_queue_changed(Instant::now());
    assert_eq!(app.plugins.workspace_meta_mut().queue_index, None);
    assert_eq!(app.queue_visit_metadata(&a).unwrap().title, "A1");
    assert!(matches!(app.step_media(1, true, Instant::now()),
        StepAction::OpenMediaUri { title: Some(title), .. } if title == "B"));
    assert_eq!(app.catalog.queue_played()[0].item.title, "A2");
    assert_eq!(app.queue_visit_metadata(&a).unwrap().title, "A1");
    let queue_index = app
        .catalog
        .queue()
        .items()
        .iter()
        .position(|row| row.title == "B")
        .unwrap();
    play_queued_plugin_row(&mut app, PlaylistVirtualRow::Queue { queue_index });
    assert!(matches!(
        app.step_media(-1, true, Instant::now()),
        StepAction::PluginPlaylist(_)
    ));
    wait_for_queued_open(&mut app);
    confirm_queued_open(&mut app);
    assert_eq!(app.queue_visit_metadata(&a).unwrap().title, "A2");
    assert_eq!(
        app.plugins
            .active_stream_meta()
            .unwrap()
            .details
            .as_ref()
            .unwrap()
            .creator
            .as_deref(),
        Some("Creator")
    );
    app.shutdown_plugins();
}

#[test]
fn removing_a_resolving_or_loading_cut_in_keeps_its_predecessor() {
    use crate::catalog::StepAction;
    use crate::sidebar_pages::PlaylistVirtualRow;
    use iris_core::{catalog::QueueItem, library::Kind, media_uri::MediaUri};

    for during_resolve in [true, false] {
        let (_server, mut rig, visit, first) = group_visit();
        let (mut app, _) = start_cut_in(&mut rig, visit, &first);
        assert!(app.push_queue_item(QueueItem::new(
            MediaUri::Local("C.mp3".into()),
            "C",
            Kind::Audio
        )));
        assert!(matches!(
            app.step_media(1, true, Instant::now()),
            StepAction::OpenMediaUri { .. }
        ));
        start_queued_plugin_row(
            &mut app,
            PlaylistVirtualRow::Queue { queue_index: 0 },
            false,
        );
        if !during_resolve {
            wait_for_queued_open(&mut app);
        }
        assert_eq!(app.remove_queue_at(0).unwrap().title, "B");
        if during_resolve {
            wait_for_queued_open(&mut app);
        }
        confirm_queued_open(&mut app);
        assert_eq!(
            app.catalog.queue_return_anchor(),
            Some(&MediaUri::Local("source.mp3".into()))
        );
        assert!(app.can_step_media(-1));
        assert!(matches!(
            app.step_media(-1, true, Instant::now()),
            StepAction::PluginPlaylist(_)
        ));
        wait_for_queued_open(&mut app);
        confirm_queued_open(&mut app);
        assert_eq!(app.catalog.queue().get(0).unwrap().title, "A2");
        assert_eq!(app.catalog.queue().get(1).unwrap().title, "C");
        app.shutdown_plugins();
    }
}

#[test]
fn previous_after_removing_the_first_cut_in_and_shuffling_returns_to_source() {
    use crate::catalog::StepAction;
    use iris_core::{media_uri::MediaUri, settings::OnEof};

    let (_server, mut rig, visit, first) = group_visit();
    let (mut app, _) = start_cut_in(&mut rig, visit, &first);
    assert_eq!(app.remove_queue_at(0).unwrap().title, "A2");
    assert!(app.set_playback_mode(OnEof::Shuffle).1);
    assert!(app.can_step_media(-1));
    assert!(
        matches!(app.step_media(-1, true, Instant::now()), StepAction::OpenMediaUri { uri, .. }
        if uri == MediaUri::Local("source.mp3".into()))
    );
    assert_eq!(app.catalog.queue().get(0).unwrap().title, "B");
    app.shutdown_plugins();
}

fn loaded_child(
    queued: bool,
    index: Option<usize>,
) -> (
    LoopbackMediaServer,
    AppRig,
    crate::model::AppModel<super::support::FakePlayer>,
) {
    let server = LoopbackMediaServer::start(b"media-fixture".to_vec());
    let first = page(
        json!([{"kind":"audio","id":"row-1","name":"Parent","playback_id":"song-A",
        "details":{"creator":"Parent artist","collection":"Parent collection"}}]),
        Some("cursor02"),
    );
    let resolve = reply(HostCommand::ResolveStream {
        request_id: Id(999_999_991),
        media: Box::new(serde_json::from_value(json!({
            "stream":{"source_id":"album","entry_id":"episode-1","title":"Child","kind":"audio",
                "source":{"mode":"direct_http","primary":{
                    "url":format!("{}/song",server.url),"origin_grant":"999999992"
                }}},
            "playlist_index":index,
            "playlist":[
                {"source_id":"album","entry_id":"episode-1","title":"Other occurrence","kind":"audio",
                    "details":{"creator":"Other artist","collection":"Other collection"}},
                {"source_id":"album","entry_id":"episode-1","title":"Current","kind":"audio",
                    "details":{"creator":"Artist", "cover":{"url":format!("{}/cover",server.url),"origin_grant":"999999992"}}}
            ]
        })).unwrap()),
    });
    let (mut rig, id) = first_page(
        &server,
        &first,
        &[(br#""song-A""#, &resolve), (b"episode-", &resolve)],
    );
    let visit = rig.ctrl.catalog_visits.visit(id).unwrap();
    let key = visit.entries[0].key.clone();
    let target = visit.entry_target(key.clone());
    let mut app = queue_model(&mut rig);
    if queued {
        app.queue_visit_entry(id, &key, false);
        play_queued_plugin_row(
            &mut app,
            crate::sidebar_pages::PlaylistVirtualRow::Queue { queue_index: 0 },
        );
    } else {
        app.resolve_visit_entry(&target, None, Instant::now())
            .unwrap();
        wait_for_queued_open(&mut app);
        confirm_queued_open(&mut app);
    }
    (server, rig, app)
}

fn play_native_cut_in(
    app: &mut crate::model::AppModel<super::support::FakePlayer>,
) -> iris_core::media_uri::MediaUri {
    use iris_core::{catalog::QueueItem, library::Kind, media_uri::MediaUri};

    let cut = MediaUri::Local("cut.mp3".into());
    assert!(app.push_queue_item(QueueItem::new(cut.clone(), "Cut", Kind::Audio)));
    assert_eq!(native_queue_open(app, 1), (cut.clone(), None));
    assert!(app.advance_plugin_media().0);
    app.playback.session_mut().uri = Some(cut.clone());
    app.playback.session_mut().simulate_loaded();
    app.finish_media_open();
    cut
}

fn request_previous_occurrence(app: &mut crate::model::AppModel<super::support::FakePlayer>) {
    let crate::StepAction::PluginPlaylist(out) = app.step_media(-1, true, Instant::now()) else {
        panic!("Previous must resolve a plugin playlist occurrence");
    };
    for effect in &out.effects {
        app.apply_plugin_media_side_effect(effect, Instant::now());
    }
    assert!(app.plugins.has_pending_resolve());
}

#[test]
fn previous_during_cut_in_return_uses_plugin_group_despite_directory_filter() {
    let (_server, mut rig, visit, key) = group_visit();
    let mut app = native_album_model(&mut rig);
    app.begin_playback_group(visit, &key, None, Instant::now());
    wait_for_queued_open(&mut app);
    confirm_queued_open(&mut app);
    let source = app.playback.session().uri.clone().unwrap();
    assert_eq!(app.plugins.stream.playlist_current, Some(2));
    let cut = play_native_cut_in(&mut app);
    app.catalog.set_search_query("A2", Some(&cut));
    assert_eq!(app.catalog.playable_count(), 1);
    assert!(app.catalog.current_row_index(Some(&source)).is_some());

    // The directory only shows A2, but the playing group still contains A1, B, A2.
    request_previous_occurrence(&mut app);
    assert!(app.can_step_media(-1));
    wait_for_queued_open(&mut app);
    assert!(app.can_step_media(-1));
    request_previous_occurrence(&mut app);
    wait_for_queued_open(&mut app);
    confirm_queued_open(&mut app);
    assert_eq!(app.plugins.stream.playlist_current, Some(1));
    assert_eq!(app.catalog.queue().get(0).unwrap().uri, cut);
    app.shutdown_plugins();
}

#[test]
fn previous_cut_in_return_tracks_child_occurrence_of_parent_ticket() {
    use iris_core::media_uri::MediaUri;

    let (_server, _rig, mut app) = loaded_child(false, Some(1));
    let parent = app.playback.session().uri.clone().unwrap();
    assert!(matches!(&parent, MediaUri::Plugin { entry_id, .. } if entry_id == "song-A"));
    assert_eq!(
        app.plugins.playlist_position(Some(&parent)),
        Some((PLUGIN, 1))
    );

    let cut = play_native_cut_in(&mut app);
    request_previous_occurrence(&mut app);
    // Previous requests the child directly. Next must still re-enter the cut-in
    // both while the plugin resolves it and after admission but before Loaded.
    for admitted in [false, true] {
        if admitted {
            wait_for_queued_open(&mut app);
            assert!(matches!(app.playback.session().uri.as_ref(),
                Some(MediaUri::Plugin { entry_id, .. }) if entry_id == "episode-1"));
        }
        assert!(app.can_step_media(1));
        assert_eq!(native_queue_open(&mut app, 1), (cut.clone(), None));
        assert_eq!(app.catalog.queue_return_anchor(), Some(&parent));
        assert_eq!(app.catalog.queue().cursor(), Some(&cut));
        assert_eq!(app.catalog.queue().len(), 1);
        assert!(app.catalog.queue_played().is_empty());
    }
    confirm_queued_open(&mut app);
    assert!(app.catalog.queue_return_anchor().is_none());
    assert_eq!(app.plugins.stream.playlist_current, Some(1));
    assert_eq!(native_queue_open(&mut app, 1), (cut, None));
    app.shutdown_plugins();
}

#[test]
fn resolved_child_inherits_only_its_current_playlist_occurrence() {
    for (queued, index) in [(false, Some(1)), (true, Some(1)), (true, None)] {
        let (_server, _rig, app) = loaded_child(queued, index);
        let meta = app.plugins.active_stream_meta().unwrap();
        assert_eq!(
            meta.resolved_child,
            Some(("album".into(), "episode-1".into()))
        );
        assert_eq!(app.plugins.stream.playlist_current, (!queued).then_some(1));
        let cache = crate::ThumbnailCache::<Vec<u8>>::default();
        assert_eq!(
            cache.playback_cover(&app.plugins, None, 1).is_some(),
            index.is_some()
        );
        if index.is_some() {
            let details = meta.details.as_ref().expect("current child summary");
            assert_eq!(details.creator.as_deref(), Some("Artist"));
            assert_eq!(details.collection, None);
        } else {
            // Repeated identities cannot select an occurrence without an index.
            assert!(meta.details.is_none());
        }
        app.shutdown_plugins();
    }
}

#[test]
fn resolved_queue_cover_keeps_the_matching_visit_snapshot_and_rejects_a_late_image() {
    check_resolved_cover(true, false);
    check_resolved_cover(true, true);
}

#[test]
fn partial_playlist_row_preserves_the_selected_cover_revision_and_rejects_a_late_image() {
    check_resolved_cover(false, false);
    check_resolved_cover(false, true);
}

fn check_resolved_cover(queued: bool, different_row_cover: bool) {
    use crate::sidebar_pages::PlaylistVirtualRow;
    use futures::executor::block_on;

    let server = LoopbackMediaServer::start(b"media-fixture".to_vec());
    let cover = json!({"url":format!("{}/cover",server.url),"origin_grant":"999999992"});
    let first = page(
        json!([{"kind":"audio","id":"row-1","name":"A1","playback_id":"song-A","details":{"creator":"Directory author","cover":cover}}]),
        Some("cursor02"),
    );
    let mut row_details = json!({"creator":"Artist"});
    if different_row_cover {
        row_details["cover"] =
            json!({"url":format!("{}/other",server.url),"origin_grant":"999999992"});
    }
    let resolve = reply(HostCommand::ResolveStream {
        request_id: Id(999_999_991),
        media: Box::new(serde_json::from_value(json!({
            "stream":{"source_id":"album","entry_id":"song-A","title":"Resolved A","kind":"audio",
                "source":{"mode":"direct_http","primary":{
                    "url":format!("{}/song",server.url),"origin_grant":"999999992"
                }}},
            "details":{"cover":cover},
            "playlist_index":0,
            "playlist":[{"source_id":"album","entry_id":"song-A","title":"Current A","kind":"audio",
                "details":row_details},
                {"source_id":"album","entry_id":"song-B","title":"Current B","kind":"audio"}]
        })).unwrap()),
    });
    let second = first.replace("snapshot-1", "snapshot-2");
    let (mut rig, id) = first_page(
        &server,
        &first,
        &[(b"nextlist", &second), (br#""song-A""#, &resolve)],
    );
    let key = rig.ctrl.catalog_visits.visit(id).unwrap().entries[0]
        .key
        .clone();
    let mut app = queue_model(&mut rig);
    let mut cache = crate::ThumbnailCache::<Vec<u8>>::default();
    let play = |app: &mut crate::model::AppModel<super::support::FakePlayer>,
                id,
                cache: &crate::ThumbnailCache<Vec<u8>>| {
        if queued {
            app.queue_visit_entry(id, &key, false);
            play_queued_plugin_row(app, PlaylistVirtualRow::Queue { queue_index: 0 });
            let details = app
                .plugins
                .active_stream_meta()
                .unwrap()
                .details
                .as_ref()
                .unwrap();
            assert_eq!(details.creator.as_deref(), Some("Artist"));
            assert!(app.plugins.stream.playlist.is_empty());
        } else {
            let target = app
                .plugins
                .catalog_visits
                .visit(id)
                .unwrap()
                .entry_target(key.clone());
            app.resolve_visit_entry(&target, None, Instant::now())
                .unwrap();
            wait_for_queued_open(app);
            confirm_queued_open(app);
            let details = app
                .plugins
                .active_stream_meta()
                .unwrap()
                .details
                .as_ref()
                .unwrap();
            assert_eq!(details.creator.as_deref(), Some("Artist"));
            assert_eq!(
                cache.playback_cover(&app.plugins, None, 1).unwrap().key(),
                cache.visit_cover(&app.plugins, id, &key, 1).unwrap().key()
            );
            app.cancel_in_flight_media_loads();
            assert!(matches!(
                app.step_media(1, true, Instant::now()),
                crate::catalog::StepAction::PluginPlaylist(_)
            ));
            wait_for_queued_open(app);
            confirm_queued_open(app);
            assert!(app.playlist_view().played_slots().contains(&0));
            assert!(app.playlist_view().source_row(0).unwrap().watched);
            assert_eq!(
                app.playlist_view().source_row(0).unwrap().watched_ratio,
                Some(1.0)
            );
            assert_eq!(
                cache
                    .playback_cover(&app.plugins, Some(0), 1)
                    .unwrap()
                    .key(),
                cache.visit_cover(&app.plugins, id, &key, 1).unwrap().key()
            );
            app.cancel_in_flight_media_loads();
            app.play_playlist_occurrence(0, Instant::now());
            wait_for_queued_open(app);
            confirm_queued_open(app);
            assert_eq!(app.playlist_view().anchor(), Some(0));
        }
    };
    play(&mut app, id, &cache);
    let first_cover = cache.playback_cover(&app.plugins, None, 1).unwrap();
    assert_eq!(
        first_cover.key(),
        cache.visit_cover(&app.plugins, id, &key, 1).unwrap().key()
    );
    let fetch = cache
        .begin_cover_fetch(
            &app.plugins,
            first_cover,
            Instant::now(),
            |bytes, reserve| reserve(160 * 160 * 4).then(|| bytes.to_vec()),
        )
        .unwrap();
    let result = block_on(fetch.rx);
    app.plugins.catalog_visits.close_visit(id);
    let id = app
        .plugins
        .catalog_visits
        .open_visit(crate::NewCatalogVisit {
            plugin_id: PLUGIN.into(),
            provider_installation_id: app.plugins.plugin_identity(PLUGIN).unwrap().0.into(),
            source_id: "album".into(),
            folder_id: Some("disc".into()),
            query: Some("nextlist".into()),
            ..Default::default()
        });
    app.plugins.browse_visit(id, None, Instant::now());
    app.poll_plugins_until("revised album", |app| {
        app.plugins
            .catalog_visits
            .visit(id)
            .unwrap()
            .revision
            .as_deref()
            == Some("snapshot-2")
    });
    app.clear_queue();
    play(&mut app, id, &cache);
    let current = cache.playback_cover(&app.plugins, None, 1).unwrap();
    assert_eq!(
        current.key(),
        cache.visit_cover(&app.plugins, id, &key, 1).unwrap().key()
    );
    assert_ne!(current.key(), fetch.key.thumb_key());
    assert!(!cache.finish_cover_fetch(
        Some(&current),
        &fetch.binding,
        fetch.key,
        result,
        Instant::now()
    ));
    if !queued {
        let set_child = |app: &mut crate::model::AppModel<super::support::FakePlayer>, id: &str| {
            app.plugins
                .stream
                .active_stream_meta
                .as_mut()
                .unwrap()
                .resolved_child = Some(("album".into(), id.into()));
        };
        set_child(&mut app, "ep1");
        let first = cache
            .playback_cover(&app.plugins, None, 1)
            .unwrap()
            .key()
            .clone();
        set_child(&mut app, "ep2");
        assert_ne!(
            &first,
            cache.playback_cover(&app.plugins, None, 1).unwrap().key()
        );
    }
    app.shutdown_plugins();
}

#[test]
fn queue_cover_shares_the_visit_snapshot_and_drops_late_replies_after_replacement() {
    use futures::executor::block_on;

    let (_server, mut rig, id, _) = group_visit();
    let mut catalog = rig.catalog();
    let mut cache = crate::ThumbnailCache::<Vec<u8>>::default();
    let rows = Arc::make_mut(&mut rig.ctrl.catalog_visits.visit_mut(id).unwrap().entries);
    let key = rows[1].key.clone();
    let mut details = rows.last().unwrap().entry.details.clone().unwrap();
    details.cover_revision = None;
    rows[1].entry.details = Some(details);
    catalog
        .queue_visit_entry(&rig.ctrl, id, &key, false, None)
        .unwrap();
    let uri = catalog.queue().get(0).unwrap().uri.clone();
    let (row, _) = catalog.queue_visit_metadata(&rig.ctrl, &uri).unwrap();
    let visit = cache.visit_cover(&rig.ctrl, id, &key, 1).unwrap();
    let queued = cache.queue_cover(&rig.ctrl, &uri, row, 1).unwrap();
    assert_eq!(visit.key(), queued.key());
    let decode = |bytes: &[u8], reserve: &mut dyn FnMut(u64) -> bool| {
        reserve(160 * 160 * 4).then(|| bytes.to_vec())
    };
    let now = Instant::now();
    let fetch = cache
        .begin_cover_fetch(&rig.ctrl, queued, now, decode)
        .unwrap();
    assert!(
        cache
            .begin_cover_fetch(&rig.ctrl, visit, now, decode)
            .is_none()
    );
    let delayed = block_on(fetch.rx);

    let visit = rig.ctrl.catalog_visits.visit_mut(id).unwrap();
    visit.revision = Some("snapshot-2".into());
    catalog
        .replace_queue_from_visit(&rig.ctrl, id, catalog.queue().revision())
        .unwrap();
    let (row, _) = catalog.queue_visit_metadata(&rig.ctrl, &uri).unwrap();
    let replaced = cache.queue_cover(&rig.ctrl, &uri, row, 1).unwrap();
    assert_eq!(
        replaced.key(),
        cache.visit_cover(&rig.ctrl, id, &key, 1).unwrap().key()
    );
    assert_ne!(replaced.key(), fetch.key.thumb_key());
    assert!(!cache.finish_cover_fetch(Some(&replaced), &fetch.binding, fetch.key, delayed, now));
    assert!(cache.cached_cover(&replaced).is_none());
}

#[test]
fn source_thumbnail_rejects_a_previous_view_of_the_same_row() {
    use futures::executor::block_on;
    use iris_core::media_uri::MediaUri;

    let server = LoopbackMediaServer::start(b"media-fixture".to_vec());
    let first = page(
        json!([
            {"kind":"audio","id":"track","name":"A",
             "thumbnail":{"url":format!("{}/thumbnail",server.url),"origin_grant":"999999992"}},
            {"kind":"audio","id":"b","name":"B"},
            {"kind":"audio","id":"c","name":"C"},
            {"kind":"audio","id":"d","name":"D"}
        ]),
        Some("cursor02"),
    );
    let last = page(json!([{"kind":"audio","id":"e","name":"E"}]), None);
    let (mut rig, _) = first_page(&server, &first, &[(b"cursor02", &last)]);
    let uri = MediaUri::Plugin {
        plugin_id: PLUGIN.into(),
        source_id: "album".into(),
        entry_id: "track".into(),
    };
    let mut cache = crate::ThumbnailCache::default();
    browse_native_album(&mut rig);
    for refresh in [true, false] {
        assert_eq!(cache.lookup_source(&rig.ctrl, &uri), (None, true));
        let fetch = cache
            .begin_fetch(&rig.ctrl, &uri, Instant::now(), |bytes, reserve| {
                reserve(160 * 160 * 4).then(|| bytes.to_vec())
            })
            .unwrap();
        assert_eq!(cache.lookup_source(&rig.ctrl, &uri), (None, false));
        let result = block_on(fetch.rx);
        assert!(matches!(result, Ok(Ok(_))));
        if refresh {
            browse_native_album(&mut rig);
        }
        assert_eq!(
            cache.finish_fetch(
                &rig.ctrl,
                &fetch.binding,
                fetch.generation,
                fetch.key,
                result,
                Instant::now(),
            ),
            !refresh
        );
    }
    let (image, fetch) = cache.lookup_source(&rig.ctrl, &uri);
    assert_eq!(image.unwrap(), b"media-fixture");
    assert!(!fetch);
}

#[test]
fn visit_thumbnail_resolves_without_a_native_page_and_rechecks_the_live_row_on_completion() {
    use futures::executor::block_on;

    let server = LoopbackMediaServer::start(b"media-fixture".to_vec());
    let first = page(
        json!([
            {"kind":"audio","id":"row-1","name":"A1","playback_id":"song-A",
             "thumbnail":{"url":format!("{}/thumbnail",server.url),"origin_grant":"999999992"}},
            {"kind":"audio","id":"row-2","name":"A2","playback_id":"song-A","details":{
                "cover":{"url":format!("{}/cover",server.url),"origin_grant":"999999992"},
                "cover_revision":"v1"
            }}
        ]),
        Some("cursor02"),
    );
    let (mut rig, id) = first_page(&server, &first, &[]);
    assert!(rig.ctrl.page_binding().is_none());
    let visit = rig.ctrl.catalog_visits.visit(id).unwrap();
    let key = visit.entries[0].key.clone();
    let alias = visit.entries[1].key.clone();
    let mut cache = crate::ThumbnailCache::<Vec<u8>>::default();
    let now = Instant::now();
    let thumb = cache.visit_cover(&rig.ctrl, id, &key, 1).unwrap();
    let cover = cache.visit_cover(&rig.ctrl, id, &alias, 1).unwrap();
    assert_ne!(thumb.key(), cover.key());
    assert!(!thumb.key().1.contains("http"));
    let decode = |bytes: &[u8], reserve: &mut dyn FnMut(u64) -> bool| {
        reserve(160 * 160 * 4).then(|| bytes.to_vec())
    };
    let fetch = cache
        .begin_cover_fetch(&rig.ctrl, thumb, now, decode)
        .unwrap();
    let current = cache.visit_cover(&rig.ctrl, id, &key, 1).unwrap();
    assert!(cache.finish_cover_fetch(
        Some(&current),
        &fetch.binding,
        fetch.key,
        block_on(fetch.rx),
        now
    ));
    assert_eq!(cache.cached_cover(&current).unwrap(), b"media-fixture");
    assert!(cache.cached_cover(&cover).is_none());

    let fetch = cache
        .begin_cover_fetch(&rig.ctrl, cover, now, decode)
        .unwrap();
    let result = block_on(fetch.rx);
    let row =
        &mut Arc::make_mut(&mut rig.ctrl.catalog_visits.visit_mut(id).unwrap().entries)[1].entry;
    row.details.as_mut().unwrap().cover_revision = Some("v2".into());
    let changed = cache.visit_cover(&rig.ctrl, id, &alias, 1).unwrap();
    assert_ne!(changed.key(), fetch.key.thumb_key());
    assert!(!cache.finish_cover_fetch(Some(&changed), &fetch.binding, fetch.key, result, now));
    assert!(cache.cached_cover(&changed).is_none());

    rig.authorize_loopback_origin(PLUGIN, "auth_org");
    assert!(cache.visit_cover(&rig.ctrl, id, &key, 1).is_none());
    assert!(cache.visit_cover(&rig.ctrl, id, &alias, 1).is_none());
}

#[test]
fn dense_grid_selects_distinct_covers_in_priority_order_within_the_shared_lru() {
    use crate::plugins::thumbnails::MAX_CACHED_REMOTE_THUMBS;

    let (_server, rig) = loaded_group();
    let mut cache = crate::ThumbnailCache::<usize>::default();
    let grid = iris_api::GridMetrics::compute(1200., 72., 4., 7, 0);
    assert!(grid.materialized_slots as usize > MAX_CACHED_REMOTE_THUMBS);
    let rows: Vec<_> = (0..grid.materialized_slots)
        .map(|i| {
            let mut row = rig.ctrl.playlist()[2].clone();
            row.details.as_mut().unwrap().cover_revision = Some(format!("poster-{i}"));
            row
        })
        .collect();
    let current = cache.playback_cover(&rig.ctrl, None, 0).unwrap();
    let playing = current.key().clone();
    let mut requests = vec![
        current,
        cache.playback_cover(&rig.ctrl, Some(2), 0).unwrap(),
    ];
    let uri = rig.player.uri.as_ref().unwrap();
    requests.extend(
        rows.iter()
            .map(|row| cache.queue_cover(&rig.ctrl, uri, row, 0).unwrap()),
    );
    let selected = cache.select_visible_covers(requests);
    assert_eq!(selected.len(), MAX_CACHED_REMOTE_THUMBS);
    assert_eq!(selected[0].key(), &playing);
    assert_ne!(selected[1].key(), &playing);
}

#[test]
fn manual_http_probe_keeps_the_selected_occurrence_across_queue_edits() {
    use iris_core::{catalog::QueueItem, library::Kind, media_uri::MediaUri};
    for removed in [false, true] {
        let (_server, mut rig, _, _) = group_visit();
        let mut app = queue_model(&mut rig);
        let a = MediaUri::HttpUrl("https://example.org/probe".into());
        let item = |title| QueueItem::new(a.clone(), title, Kind::Audio);
        app.push_queue_item(item("A2"));
        app.push_queue_item(QueueItem::new(
            MediaUri::Local("B.wav".into()),
            "B",
            Kind::Audio,
        ));
        start_http_probe(&mut app, &a, crate::MediaOpenIntent::ManualQueue);
        assert!(app.move_queue_slot(0, 1));
        if removed {
            assert_eq!(app.remove_queue_at(1).unwrap().title, "A2");
            app.push_queue_item(item("A1"));
        }
        assert_eq!(app.remove_queue_at(0).unwrap().title, "B");
        app.catalog.cancel_remote_load();
        app.playback.commit_media_open_generation();
        app.playback.session_mut().uri = Some(a);
        app.playback.session_mut().loaded = false;
        app.finish_media_open();
        confirm_queued_open(&mut app);
        app.broadcast_plugin_queue_changed(Instant::now());
        assert_eq!(
            app.playlist_view().current_queue_index(),
            (!removed).then_some(0)
        );
        assert_eq!(
            app.plugins.workspace_meta_mut().queue_index,
            (!removed).then_some(0)
        );
        assert_eq!(app.can_step_media(1), removed);
        app.shutdown_plugins();
    }
}

#[test]
fn history_replay_without_a_live_row_does_not_claim_an_alias_added_later() {
    use crate::sidebar_pages::PlaylistVirtualRow;
    use iris_core::{catalog::QueueItem, library::Kind, media_uri::MediaUri};
    let history = PlaylistVirtualRow::PlayedQueue { played_index: 0 };
    for plugin in [false, true] {
        let (_server, mut rig, visit, first) = group_visit();
        let alias = rig.ctrl.catalog_visits.visit(visit).unwrap().entries[1]
            .key
            .clone();
        let mut app = queue_model(&mut rig);
        let source = MediaUri::Local("source.mp3".into());
        let http = MediaUri::HttpUrl("https://example.org/song".into());
        let item = |title| QueueItem::new(http.clone(), title, Kind::Audio);
        app.playback.session_mut().uri = Some(source.clone());
        if plugin {
            app.queue_visit_entry(visit, &first, false);
            app.step_media(1, true, Instant::now());
            play_queued_plugin_row(&mut app, PlaylistVirtualRow::Queue { queue_index: 0 });
        } else {
            app.push_queue_item(item("A2"));
            assert_eq!(native_queue_open(&mut app, 1), (http.clone(), None));
            app.playback.session_mut().uri = Some(http.clone());
            app.finish_media_open();
        }
        app.step_media(1, true, Instant::now());
        assert!(app.catalog.queue().is_empty());
        app.playback.session_mut().uri = Some(source);
        app.finish_media_open();
        if plugin {
            play_queued_plugin_row(&mut app, history);
            app.queue_visit_entry(visit, &alias, true);
        } else {
            let key = app.playlist_view().row_key(history).unwrap();
            let Some(crate::StepAction::OpenMediaUri {
                uri,
                intent: crate::MediaOpenIntent::Replay(target),
                ..
            }) = app.replay_queue_item(&key, Instant::now())
            else {
                panic!("expected native history")
            };
            app.playback.session_mut().uri = Some(uri);
            app.finish_native_open(Some(target));
            app.push_queue_item(item("A1"));
        }
        let path = rig.dir.0.join("queue.json");
        let saved = std::fs::read(&path).unwrap();
        app.broadcast_plugin_queue_changed(Instant::now());
        assert_eq!(app.playlist_view().current_queue_index(), None);
        assert_eq!(app.plugins.workspace_meta_mut().queue_index, None);
        assert!(app.can_step_media(1));
        assert!(
            matches!(app.step_media(1, true, Instant::now()), crate::StepAction::OpenMediaUri { title: Some(title), .. } if title == "A1")
        );
        assert_eq!(app.catalog.queue_played()[0].item.title, "A2");
        assert_eq!(app.catalog.queue().get(0).unwrap().title, "A1");
        assert_eq!(std::fs::read(path).unwrap(), saved);
        app.shutdown_plugins();
    }
}

#[test]
fn loaded_uses_admission_privacy_for_plugin_and_http_history_and_progress() {
    use crate::sidebar_pages::PlaylistVirtualRow;
    use iris_core::{
        catalog::QueueItem, library::Kind, media_uri::MediaUri, player::SessionEvent, store::Store,
    };
    for plugin in [false, true] {
        for (private, toggle, fail) in [
            (true, true, false),
            (false, true, false),
            (false, false, false),
            (true, true, true),
        ] {
            let (_server, mut rig, visit, key) = group_visit();
            let mut app = queue_model(&mut rig);
            app.set_privacy_mode(private);
            if plugin {
                app.queue_visit_entry(visit, &key, false);
            } else {
                app.push_queue_item(QueueItem::new(
                    MediaUri::HttpUrl("https://example.org/talk".into()),
                    "A",
                    Kind::Audio,
                ));
            }
            let uri = app.catalog.queue().get(0).unwrap().uri.clone();
            if plugin {
                start_queued_plugin_row(
                    &mut app,
                    PlaylistVirtualRow::Queue { queue_index: 0 },
                    true,
                );
                wait_for_queued_open(&mut app);
            } else {
                start_http_probe(&mut app, &uri, crate::MediaOpenIntent::ManualQueue);
                app.catalog.cancel_remote_load();
                app.playback.commit_media_open_generation();
                app.playback.session_mut().uri = Some(uri.clone());
                app.playback.session_mut().loaded = false;
                app.finish_media_open();
            }
            assert!(app.catalog.store().recent().is_empty());
            if toggle {
                app.set_privacy_mode(!private);
            }
            let suppressed = private || toggle;
            assert_eq!(
                app.catalog.store().playback_progress_suppressed(),
                suppressed
            );
            if fail {
                app.process_session_updates(vec![SessionEvent::Error(-13)], false, Instant::now());
            } else {
                confirm_queued_open(&mut app);
            }
            app.playback.session_mut().progress = Some(crate::PlayerProgress::Uri {
                uri: uri.clone(),
                pos: 32.,
                dur: 120.,
                eof: false,
            });
            app.save_current_progress_sync();
            let disk = Store::load_from_dir(&rig.dir.0);
            for store in [app.catalog.store(), &disk] {
                assert_eq!(store.recent().contains(&uri), !suppressed);
                assert_eq!(store.resume(&uri), if suppressed { 0. } else { 32. });
            }
            app.set_privacy_mode(false);
            assert_eq!(app.catalog.store().playback_progress_suppressed(), private);
            app.shutdown_plugins();
        }
    }
}

#[test]
fn pending_playback_group_rejects_cursor_cycles_and_deduplicates_seen_entry_ids() {
    use iris_api::v2::ErrorCode;
    use iris_plugin_host::Notice;

    let server = LoopbackMediaServer::start(b"media-fixture".to_vec());
    let first = page(
        json!([
            {"kind":"audio","id":"row-1","name":"A1","playback_id":"song-A"},
            {"kind":"audio","id":"row-2","name":"B","playback_id":"song-B"}
        ]),
        Some("cursor02"),
    );

    // 1. Direct unit verification of `PendingPlaybackGroup::append` on cursor self-loop,
    //    multi-hop cursor cycle, and `seen_ids` cross-page deduplication.
    let (mut rig, visit) = first_page(&server, &first, &[]);
    let key = rig.ctrl.catalog_visits.visit(visit).unwrap().entries[0]
        .key
        .clone();
    rig.ctrl
        .begin_playback_group(&mut rig.player, visit, &key, None, Instant::now());
    let mut polled = None;
    wait_until("group first page notice arrives", || {
        for notice in rig.ctrl.window.poll().notices {
            if let Notice::Page { binding, page, .. } = notice {
                polled = Some((binding, page));
            }
        }
        polled.is_some()
    });
    let (binding, base_page) = polled.unwrap();
    let mut group = rig.ctrl.pending_group.take().unwrap();
    let now = Instant::now();

    group.append(&binding, &base_page, now).unwrap();
    assert_eq!(group.entries.len(), 2);
    assert_eq!(group.index, Some(0));

    // Requesting `cursor02` and receiving `next_page: Some("cursor02")` halts with `BadState`.
    group.requested_cursor = Some("cursor02".into());
    let mut self_loop = iris_plugin_host::AcceptedPage {
        view: base_page.view,
        append: true,
        page: base_page.page.clone(),
        lease: base_page.lease.clone(),
    };
    self_loop.page.next_page = Some("cursor02".into());
    assert_eq!(
        group.append(&binding, &self_loop, now),
        Err(ErrorCode::BadState)
    );

    // Advancing `cursor02 -> cursor03` deduplicates repeated `row-2` while accepting new `row-3`,
    // and then cycling `cursor03 -> cursor02` halts with `BadState` via `seen_cursors`.
    let mut page_two = iris_plugin_host::AcceptedPage {
        view: base_page.view,
        append: true,
        page: serde_json::from_value(json!({
            "source_id":"album",
            "folder_id":"disc",
            "revision":"snapshot-1",
            "title":"Album",
            "entries":[
                {"kind":"audio","id":"row-2","name":"B","playback_id":"song-B"},
                {"kind":"audio","id":"row-3","name":"A2","playback_id":"song-A"}
            ],
            "next_page":"cursor03"
        }))
        .unwrap(),
        lease: base_page.lease.clone(),
    };
    group.append(&binding, &page_two, now).unwrap();
    assert_eq!(
        group
            .entries
            .iter()
            .map(|e| e.entry_id.as_str())
            .collect::<Vec<_>>(),
        vec!["song-A", "song-B", "song-A"],
        "duplicate row-2 must be skipped while distinct row-3 sharing song-A is kept"
    );

    group.requested_cursor = Some("cursor03".into());
    page_two.page.entries.clear();
    page_two.page.next_page = Some("cursor02".into());
    assert_eq!(
        group.append(&binding, &page_two, now),
        Err(ErrorCode::BadState)
    );

    // 2. End-to-end Wasm pagination: both self-loop (`cursor02 -> cursor02`) and 2-hop cycle
    //    (`cursor02 -> cursor03 -> cursor02`) abort with an error toast and commit nothing.
    let loop_self = page(
        json!([{"kind":"audio","id":"row-3","name":"A2","playback_id":"song-A"}]),
        Some("cursor02"),
    );
    let hop_to_3 = page(
        json!([{"kind":"audio","id":"row-3","name":"A2","playback_id":"song-A"}]),
        Some("cursor03"),
    );
    let hop_back_2 = page(
        json!([{"kind":"audio","id":"row-4","name":"B2","playback_id":"song-B"}]),
        Some("cursor02"),
    );
    let cycle_cases: &[&[(&[u8; 8], &str)]] = &[
        &[(b"cursor02", &loop_self)],
        &[(b"cursor02", &hop_to_3), (b"cursor03", &hop_back_2)],
    ];
    for more in cycle_cases {
        let (mut rig, visit) = first_page(&server, &first, more);
        let key = rig.ctrl.catalog_visits.visit(visit).unwrap().entries[0]
            .key
            .clone();
        let before = rig.ctrl.playlist_revision();
        rig.ctrl
            .begin_playback_group(&mut rig.player, visit, &key, None, Instant::now());
        wait_until("cursor cycle aborted with error toast", || {
            let batch = rig.poll(Instant::now());
            batch
                .effects
                .iter()
                .any(|e| matches!(e, PluginSideEffect::ShowToast { is_error: true, .. }))
        });
        assert_eq!(rig.ctrl.playlist_revision(), before);
        assert!(rig.ctrl.playlist().is_empty());
        assert!(rig.ctrl.playback_group_progress().is_none());
        assert!(rig.ctrl.stream.opening.is_none());
    }
}

#[test]
fn cancel_playback_group_during_opening_stream_stops_player_and_active_playing_tracks_opening() {
    use super::support::RecordedOp;
    use crate::playback::SessionPort;
    use std::collections::BTreeSet;

    let (_server, mut rig, visit, key) = group_visit();
    let mut app = queue_model(&mut rig);
    app.begin_playback_group(visit, &key, None, Instant::now());
    app.poll_plugins_until("group stream admitted and opening", |app| {
        app.plugins.stream.opening.is_some()
    });

    // A5: While admitted and opening (`!is_loaded()`, `has_scoped_stream() == true`),
    // the plugin MUST be treated as actively playing so hot-reload / preset switch guards fire!
    assert!(!app.playback.session().is_loaded());
    assert!(app.playback.session().has_scoped_stream());
    assert_eq!(
        app.active_playing_plugin_ids(),
        BTreeSet::from([PLUGIN.to_owned()])
    );
    assert!(
        app.plugins
            .is_plugin_actively_playing(app.playback.session(), PLUGIN)
    );

    let scoped = app.playback.session().scoped.clone().unwrap();
    assert!(!scoped.stream.is_cancelled());
    let ops_before = app.playback.session().ops.len();

    // A4: Cancelling the playback group while its candidate stream is already opening
    // must tear down the scoped relay AND stop the player session cleanly.
    assert!(app.cancel_playback_group());
    assert!(scoped.stream.is_cancelled());
    assert!(!app.playback.session().has_scoped_stream());
    assert!(!app.plugins.window().has_active_stream_for(None));
    assert!(app.plugins.stream.opening.is_none());
    assert_eq!(
        &app.playback.session().ops[ops_before..],
        &[RecordedOp::ReleaseScoped, RecordedOp::Stop]
    );
    assert!(app.active_playing_plugin_ids().is_empty());
    assert!(
        !app.plugins
            .is_plugin_actively_playing(app.playback.session(), PLUGIN)
    );

    // Re-opening and confirming `Loaded` normally must NOT tear down the newly confirmed stream.
    app.begin_playback_group(visit, &key, None, Instant::now());
    app.poll_plugins_until("second group stream admitted", |app| {
        app.plugins.stream.opening.is_some()
    });
    app.playback.session_mut().simulate_loaded();
    let mut report = crate::playback::PlaybackEventReport::default();
    report.changes.loaded = true;
    report.changes.loaded_or_reconfigured = true;
    assert!(
        app.plugins
            .confirm_new_stream_item(app.playback.session_mut(), &mut report)
            .is_some()
    );
    assert!(app.playback.session().has_scoped_stream());
    assert_eq!(
        app.active_playing_plugin_ids(),
        BTreeSet::from([PLUGIN.to_owned()])
    );

    // Once ended, the plugin is no longer reported as actively playing.
    app.playback.session_mut().state.ended = true;
    assert!(app.active_playing_plugin_ids().is_empty());
    app.shutdown_plugins();
}
