//! Cross-layer end-to-end integration tests exercising `iris_core::player::Session`
//! together with `iris_app::PluginController` and the public `iris_plugin_host` facade.
//!
//! Uses strictly public facade entry points (`PluginHost`, `WindowSession`, `Notice`,
//! `ReadyEffect`) with zero imports of internal `iris_plugin_host` submodules.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use iris_api::CommandSpec;
use iris_api::v2::{
    Capability, Generation, HostCommand, Id, Reply,
    enhance::{EnhancementResource, SubtitleFormat},
    source::{SourceEntry, SourcePage},
    stream::{Attachment, RemoteResource},
};
use iris_core::{
    player::{Command, Session, SessionEvent, StreamProfile, TrackKind, prepare},
    settings::{Hwdec, Settings},
};
use ring::digest::{self, Context, SHA256};

mod ab_marker;
mod queue;
mod support;

use support::{
    FixtureServer, TempDir, build_cube_lut_wat, build_routed_wat, confirm_loopback_origin, drain,
    install_and_ready, package_zip, plugin_uri, prepare_attachment_effect,
    prepare_direct_http_via_facade, prepare_direct_http_with_chapters_via_facade,
    prepare_lut_effect, read_http_head, silent_wav, wait_until, y4m_video,
};

#[test]
fn native_receipts_hold_revoked_attachments_and_release_accounting() {
    let root = TempDir::new("enhance");
    let media_dir = TempDir::new("enhance-media");
    std::fs::write(
        media_dir.join("sub.vtt"),
        b"WEBVTT\n\n00:00.000 --> 00:03.000\nReceipt\n",
    )
    .unwrap();
    let server = FixtureServer::start(&media_dir);

    let req_origin = serde_json::to_string(&Reply::Ok {
        ok: vec![HostCommand::RequestOrigin {
            request_id: Id(1),
            origin: server.url.clone(),
        }],
    })
    .unwrap();
    let attach_1 = serde_json::to_string(&Reply::Ok {
        ok: vec![HostCommand::AttachSubtitle {
            media: Id(0),
            generation: Generation::default(),
            id: "subtitle".into(),
            label: "Receipt".into(),
            lang: None,
            format: SubtitleFormat::WebVtt,
            resource: EnhancementResource::Remote {
                request: RemoteResource {
                    url: format!("{}/sub.vtt", server.url),
                    headers: Vec::new(),
                    origin_grant: Some(Id(999_999_992)),
                },
            },
        }],
    })
    .unwrap()
    .replace("999999992", "{{GRANT}}");
    let attach_2 = serde_json::to_string(&Reply::Ok {
        ok: vec![HostCommand::AttachSubtitle {
            media: Id(0),
            generation: Generation::default(),
            id: "subtitle-en".into(),
            label: "English".into(),
            lang: Some("en".into()),
            format: SubtitleFormat::WebVtt,
            resource: EnhancementResource::Remote {
                request: RemoteResource {
                    url: format!("{}/sub.vtt", server.url),
                    headers: Vec::new(),
                    origin_grant: Some(Id(999_999_992)),
                },
            },
        }],
    })
    .unwrap()
    .replace("999999992", "{{GRANT}}");
    let empty_ok = serde_json::to_string(&Reply::Ok::<HostCommand> { ok: Vec::new() }).unwrap();
    let wat = build_routed_wat(
        &[
            (b"auth_org", &req_origin),
            (b"attach_1", &attach_1),
            (b"attach_2", &attach_2),
        ],
        &empty_ok,
    );
    let zip = package_zip(
        "demo.sub",
        &[
            Capability::MediaEnhance,
            Capability::NetHttp,
            Capability::UiModal,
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
                id: "attach_1".into(),
                title: "Sub 1".into(),
                subtitle: None,
                shortcut_hint: None,
                context_menu: false,
            },
            CommandSpec {
                id: "attach_2".into(),
                title: "Sub 2".into(),
                subtitle: None,
                shortcut_hint: None,
                context_menu: false,
            },
        ],
        &wat,
    );
    let (host, mut window) = install_and_ready(&root, "demo.sub", &zip);
    confirm_loopback_origin(&mut window, "demo.sub", "auth_org");

    let path = root.join("video.y4m");
    std::fs::write(&path, y4m_video(2, 2, 60)).unwrap();
    let mut player = Session::new_headless(true).unwrap();
    let mut events = player.events().unwrap();
    player.open(prepare(&path, None).unwrap(), 0.).unwrap();
    wait_until(Duration::from_secs(8), "media load", || {
        drain(&mut player, &mut events);
        player.is_loaded()
    });

    let track1 = prepare_attachment_effect(&mut window, "demo.sub", "attach_1");
    let weak1 = Arc::downgrade(&track1);
    let owner = track1.owner().to_owned();
    player.attach_plugin_track(track1).unwrap();
    wait_until(Duration::from_secs(8), "first plugin subtitle", || {
        drain(&mut player, &mut events);
        player.flush_deferred();
        player
            .selected_track(TrackKind::Sub)
            .is_some_and(|sub| sub.title == "Receipt")
    });
    let first_id = player.selected_track(TrackKind::Sub).unwrap().id;

    // Secondary plugin subtitle must not steal selection from the first.
    let track2 = prepare_attachment_effect(&mut window, "demo.sub", "attach_2");
    let weak2 = Arc::downgrade(&track2);
    player.attach_plugin_track(track2).unwrap();
    wait_until(Duration::from_secs(8), "second plugin subtitle", || {
        drain(&mut player, &mut events);
        player.flush_deferred();
        player.tracks_of(TrackKind::Sub).len() == 2
    });
    assert_eq!(
        player.selected_track(TrackKind::Sub).map(|s| s.id),
        Some(first_id)
    );

    player.revoke_plugin_tracks(&owner);
    wait_until(Duration::from_secs(8), "revoked tracks removed", || {
        drain(&mut player, &mut events);
        player.flush_deferred();
        weak1.strong_count() == 0
            && weak2.strong_count() == 0
            && player.tracks_of(TrackKind::Sub).is_empty()
    });

    // Revoke an addition before the asynchronous native acknowledgement arrives.
    let track3 = prepare_attachment_effect(&mut window, "demo.sub", "attach_1");
    let weak3 = Arc::downgrade(&track3);
    player.attach_plugin_track(track3).unwrap();
    player.revoke_plugin_tracks(&owner);
    assert_eq!(weak3.strong_count(), 1);
    assert!(!host.is_ledger_empty());
    wait_until(Duration::from_secs(8), "pending add revocation", || {
        drain(&mut player, &mut events);
        player.flush_deferred();
        weak3.strong_count() == 0 && player.tracks_of(TrackKind::Sub).is_empty()
    });
    player.shutdown();
    drop((player, events));
    window.shutdown();
    host.shutdown();
    drop(window);
    wait_until(Duration::from_secs(8), "ledger cleanup", || {
        host.is_ledger_empty()
    });
}

#[test]
fn monitor_lut_artifact_loads_through_session_and_releases_ledger() {
    let parent = TempDir::new("lut-[,;' space");
    let wat = build_cube_lut_wat();
    let zip = package_zip(
        "demo.lut",
        &[Capability::MediaEnhance],
        &[CommandSpec {
            id: "mk_lut_1".into(),
            title: "LUT 1".into(),
            subtitle: None,
            shortcut_hint: None,
            context_menu: false,
        }],
        &wat,
    );
    let (host, mut window) = install_and_ready(&parent, "demo.lut", &zip);
    let (owner, lut) = prepare_lut_effect(&mut window, "demo.lut", "mk_lut_1");
    window.commit_lut_owner(owner);

    let clip_path = parent.join("clip.y4m");
    std::fs::write(&clip_path, y4m_video(16, 16, 30)).unwrap();
    let mut session = Session::new_headless(true).unwrap();
    let mut events = session.events().unwrap();
    session
        .open(prepare(&clip_path, None).unwrap(), 0.)
        .unwrap();
    wait_until(Duration::from_secs(5), "lut video load", || {
        drain(&mut session, &mut events);
        session.is_loaded()
    });

    session.set_monitor_lut(Some(lut)).unwrap();
    wait_until(Duration::from_secs(5), "native monitor LUT filter", || {
        let d = session.backend_diagnostics();
        d.vf.contains("iris-monitor-lut") && d.out_pixel_format.starts_with("rgb")
    });
    session.stop().unwrap();
    session.shutdown();
    drop((session, events));
    window.shutdown();
    host.shutdown();
    drop(window);
    wait_until(Duration::from_secs(5), "lut ledger cleanup", || {
        host.is_ledger_empty()
    });
}

#[test]
fn rapid_lut_replacements_and_stop_hold_artifacts_until_native_receipts() {
    let parent = TempDir::new("lut-rapid");
    let wat = build_cube_lut_wat();
    let zip = package_zip(
        "demo.lutrapid",
        &[Capability::MediaEnhance],
        &[
            CommandSpec {
                id: "mk_lut_1".into(),
                title: "LUT 1".into(),
                subtitle: None,
                shortcut_hint: None,
                context_menu: false,
            },
            CommandSpec {
                id: "mk_lut_2".into(),
                title: "LUT 2".into(),
                subtitle: None,
                shortcut_hint: None,
                context_menu: false,
            },
            CommandSpec {
                id: "mk_lut_3".into(),
                title: "LUT 3".into(),
                subtitle: None,
                shortcut_hint: None,
                context_menu: false,
            },
        ],
        &wat,
    );
    let (host, mut window) = install_and_ready(&parent, "demo.lutrapid", &zip);
    let (_, lut1) = prepare_lut_effect(&mut window, "demo.lutrapid", "mk_lut_1");
    let (_, lut2) = prepare_lut_effect(&mut window, "demo.lutrapid", "mk_lut_2");
    let (_, lut3) = prepare_lut_effect(&mut window, "demo.lutrapid", "mk_lut_3");

    let clip_path = parent.join("clip.y4m");
    std::fs::write(&clip_path, y4m_video(16, 16, 30)).unwrap();
    let mut session = Session::new_headless(true).unwrap();
    let mut events = session.events().unwrap();
    session
        .open(prepare(&clip_path, None).unwrap(), 0.)
        .unwrap();
    wait_until(Duration::from_secs(5), "rapid lut video load", || {
        drain(&mut session, &mut events);
        session.is_loaded()
    });

    session.set_monitor_lut(Some(lut1)).unwrap();
    session.set_monitor_lut(Some(lut2)).unwrap();
    session.set_monitor_lut(Some(lut3)).unwrap();
    session.stop().unwrap();

    // Shut down the plugin runtime first so only `session`'s in-flight native LUT
    // receipts keep temporary `.cube` bytes alive until `drain` retires them.
    window.shutdown();
    host.shutdown();
    drop(window);
    wait_until(
        Duration::from_secs(5),
        "retired LUT native receipt cleanup",
        || {
            drain(&mut session, &mut events);
            host.is_ledger_empty()
        },
    );
    session.shutdown();
}

#[test]
fn actual_mpv_opens_scoped_video_audio_and_subtitles_then_restores_reference_policy() {
    let root = TempDir::new("mpv-scoped");
    let media_dir = TempDir::new("mpv-scoped-media");
    std::fs::write(media_dir.join("video.y4m"), y4m_video(2, 2, 60)).unwrap();
    std::fs::write(media_dir.join("audio.wav"), silent_wav()).unwrap();
    std::fs::write(
        media_dir.join("sub.vtt"),
        b"WEBVTT\n\n00:00.000 --> 00:02.000\nScoped subtitle\n",
    )
    .unwrap();
    let server = FixtureServer::start(&media_dir);

    let (host, window, scoped) = prepare_direct_http_via_facade(
        &root,
        &server.url,
        "demo.mpvscoped",
        "video.y4m",
        Some("Fixture".into()),
        vec![Attachment {
            id: "audio".into(),
            label: "Audio".into(),
            lang: Some("en".into()),
            default: true,
            resource: RemoteResource {
                url: format!("{}/audio.wav", server.url),
                headers: Vec::new(),
                origin_grant: Some(Id(999_999_992)),
            },
        }],
        vec![Attachment {
            id: "subtitle".into(),
            label: "Subtitle".into(),
            lang: Some("en".into()),
            default: true,
            resource: RemoteResource {
                url: format!("{}/sub.vtt", server.url),
                headers: Vec::new(),
                origin_grant: Some(Id(999_999_992)),
            },
        }],
    );

    let mut player = Session::new_headless(true).unwrap();
    let mut events = player.events().unwrap();
    let uri = plugin_uri("demo.mpvscoped", "fixture", "video.y4m");
    player
        .open_scoped(
            scoped.clone(),
            uri,
            &Settings::default(),
            Default::default(),
        )
        .unwrap();
    wait_until(
        Duration::from_secs(8),
        "scoped video/audio/sub load",
        || {
            drain(&mut player, &mut events);
            player.is_loaded() && player.backend_diagnostics().track_count >= 3
        },
    );
    let diag = player.backend_diagnostics();
    assert_eq!(diag.access_references, "no");
    assert_eq!(diag.demuxer, "lavf");
    assert!(diag.paused);
    assert!(
        player
            .execute(Command::SetAbLoop {
                start: f64::NAN,
                end: 1.
            })
            .is_err()
    );
    player
        .execute(Command::SetAbLoop {
            start: 0.2,
            end: 0.6,
        })
        .unwrap();
    player.execute(Command::TogglePlayback).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    let (mut previous, mut loops) = (0., 0);
    while loops < 3 {
        drain(&mut player, &mut events);
        let position = player.state().time_pos;
        if previous > position + 0.15 {
            loops += 1;
        }
        previous = position;
        assert!(
            Instant::now() < deadline,
            "native A-B did not repeat: loops={loops}, position={position}"
        );
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(player.state().ab_start, Some(0.2));
    assert_eq!(player.state().ab_end, Some(0.6));
    player.execute(Command::ClearAbLoop).unwrap();
    let mut cleared = false;
    wait_until(Duration::from_secs(2), "A-B loop clear", || {
        while let Ok(update) = events.try_recv() {
            if matches!(
                player.apply_update(&update),
                Some(SessionEvent::AbEnd(None))
            ) {
                cleared = true;
            }
        }
        cleared
    });
    player.execute(Command::SeekAbsolute(1.)).unwrap();
    player.stop().unwrap();
    player.release_scoped();
    player.shutdown();
    window.shutdown();
    host.shutdown();
    drop((player, events, scoped, window));
    wait_until(Duration::from_secs(5), "scoped host ledger empty", || {
        host.is_ledger_empty()
    });
}

#[test]
#[ignore = "run scripts/test-plugin-v2-playback.py with a real FFmpeg fixture generator"]
fn real_hls_decode_through_scoped_rewritten_manifest() {
    let directory = std::env::var_os("IRIS_V2_ADAPTIVE_FIXTURE").expect("native fixture directory");
    let server = FixtureServer::start(Path::new(&directory));
    let root = TempDir::new("adaptive-host");
    let name = "hls.m3u8";
    {
        let (host, window, scoped) = prepare_direct_http_via_facade(
            &root,
            &server.url,
            "demo.adaptive",
            name,
            Some(name.into()),
            Vec::new(),
            Vec::new(),
        );
        assert_eq!(scoped.profile, Some(StreamProfile::Hls));
        let mut player = Session::new_headless(false).unwrap();
        player.set_hwdec(Hwdec::Off);
        let init_diag = player.backend_diagnostics();
        println!(
            "{name}: mpv={} ffmpeg={}",
            init_diag.mpv_version, init_diag.ffmpeg_version
        );
        let mut events = player.events().unwrap();
        let uri = plugin_uri("demo.adaptive", "fixture", name);
        player
            .open_scoped(
                scoped.clone(),
                uri,
                &Settings::default(),
                Default::default(),
            )
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(15);
        let (mut samples, mut sought) = (Vec::<f64>::new(), false);
        loop {
            drain(&mut player, &mut events);
            if player.is_loaded() && player.state().time_pos > 0.5 {
                let sync = player.backend_diagnostics().avsync.expect("finite avsync");
                samples.push(sync.abs());
                assert_eq!(player.state().video_size.0, 160);
                assert_eq!(player.media_stats().audio_sample_rate, Some(48_000));
                if !sought && player.state().time_pos > 1.0 {
                    player.execute(Command::SeekAbsolute(3.)).unwrap();
                    sought = true;
                }
                if sought && player.state().time_pos > 4.5 {
                    break;
                }
            }
            assert!(
                Instant::now() < deadline,
                "{name} stalled: loaded={} position={} format={:?}",
                player.is_loaded(),
                player.state().time_pos,
                player.backend_diagnostics().file_format
            );
            thread::sleep(Duration::from_millis(20));
        }
        samples.sort_by(f64::total_cmp);
        let p95 = samples[samples.len() * 95 / 100];
        assert!(
            samples.len() >= 20 && p95 < 0.15,
            "{name} avsync p95 {p95}, n={}",
            samples.len()
        );
        println!(
            "{name}: native decode/seek passed; null output |avsync| p95={p95:.6}s n={}",
            samples.len()
        );
        assert_eq!(player.backend_diagnostics().access_references, "no");
        player.stop().unwrap();
        player.release_scoped();
        player.shutdown();
        window.shutdown();
        host.shutdown();
        drop((player, events, scoped, window));
        wait_until(Duration::from_secs(5), "adaptive quiescence", || {
            host.is_ledger_empty()
        });
    }
    let requests = server.requests.lock().unwrap();
    assert!(requests.iter().any(|p| p.starts_with("/hls-")));
}

#[test]
#[ignore = "run scripts/test-plugin-v2-transport.py; takes ten minutes"]
fn sustained_4k_scoped_transport() {
    let directory = std::env::var_os("IRIS_V2_TRANSPORT_FIXTURE").expect("4K fixture directory");
    let directory = Path::new(&directory);
    let metadata: serde_json::Value =
        serde_json::from_slice(&std::fs::read(directory.join("fixture.json")).unwrap()).unwrap();
    let reference = std::fs::read(directory.join("reference.mp4")).unwrap();
    assert!(reference.len() <= 32 << 20);
    let digest = digest::digest(&SHA256, &reference);
    let peak = metadata["peak_one_second_bytes"].as_u64().unwrap();
    assert!(peak > 0 && metadata["width"] == 3840 && metadata["height"] == 2160);
    let budget = Duration::from_secs_f64(reference.len() as f64 / (peak as f64 * 1.25));
    drop(reference);

    let root = TempDir::new("transport-host");
    let server = FixtureServer::start(directory);
    let (host, window, scoped) = prepare_direct_http_via_facade(
        &root,
        &server.url,
        "demo.transport",
        "reference.mp4",
        None,
        Vec::new(),
        Vec::new(),
    );
    let url = url::Url::parse(&scoped.url).unwrap();
    let authority = format!("{}:{}", url.host_str().unwrap(), url.port().unwrap());
    let started = Instant::now();
    let (mut samples, mut total, mut misses, mut peak_host) = (Vec::new(), 0_u64, 0, 0);
    let mut next_progress = Duration::from_secs(60);
    while started.elapsed() < Duration::from_secs(600) {
        let start = Instant::now();
        let mut socket = TcpStream::connect(&authority).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(30)))
            .unwrap();
        write!(
            socket,
            "GET {} HTTP/1.1\r\nHost: {authority}\r\nConnection: close\r\n\r\n",
            url.path()
        )
        .unwrap();
        assert!(
            read_http_head(&mut socket)
                .unwrap()
                .starts_with(b"HTTP/1.1 200")
        );
        let (mut hash, mut bytes, mut buffer) = (Context::new(&SHA256), 0_u64, [0_u8; 65536]);
        loop {
            let length = socket.read(&mut buffer).unwrap();
            if length == 0 {
                break;
            }
            hash.update(&buffer[..length]);
            bytes += length as u64;
            assert!(bytes <= 32 << 20);
            peak_host = peak_host.max(host.host_bytes_used());
        }
        assert_eq!(hash.finish().as_ref(), digest.as_ref());
        let elapsed = start.elapsed();
        misses += usize::from(elapsed > budget);
        total += bytes;
        samples.push(serde_json::json!({
            "bytes": bytes,
            "fetch_ms": elapsed.as_secs_f64() * 1000.,
            "bytes_per_second": bytes as f64 / elapsed.as_secs_f64(),
            "deadline_missed": elapsed > budget
        }));
        if started.elapsed() >= next_progress {
            println!(
                "transport: {:.0}s, {} reads, {misses} deadline misses",
                started.elapsed().as_secs_f64(),
                samples.len()
            );
            next_progress += Duration::from_secs(60);
        }
        thread::sleep(
            budget
                .saturating_sub(start.elapsed())
                .min(Duration::from_secs(600).saturating_sub(started.elapsed())),
        );
    }
    let elapsed = started.elapsed().as_secs_f64();
    let cleanup = Instant::now();
    scoped.stream.stop();
    window.shutdown();
    host.shutdown();
    drop((scoped, window));
    wait_until(Duration::from_secs(5), "transport quiescence", || {
        host.is_ledger_empty()
    });
    let receipt = serde_json::json!({
        "elapsed_seconds": elapsed,
        "total_bytes": total,
        "target_bytes_per_second": peak as f64 * 1.25,
        "paced_bytes_per_second": total as f64 / elapsed,
        "deadline_misses": misses,
        "samples": samples,
        "sampled_host_ledger_bytes": peak_host,
        "cleanup_ms": cleanup.elapsed().as_secs_f64() * 1000.,
        "debug": cfg!(debug_assertions),
        "scope": "DirectHttp local RAM origin + authorized relay; repeated complete 4K sample; no decoder, display, Wasm transformation or WAN; deadline misses are transport-budget misses, not player underruns"
    });
    println!("IRIS_V2_TRANSPORT_RECEIPT={receipt}");
    assert_eq!(misses, 0, "transport failed 1.25x peak-one-second budget");
}

#[test]
fn resolved_media_chapters_survive_real_session_open_scoped_to_loaded() {
    use iris_api::v2::{WireU64, enhance::Chapter as ApiChapter};

    let root = TempDir::new("resolved-chapters-host");
    let media_dir = TempDir::new("resolved-chapters-media");
    std::fs::write(media_dir.join("clip.y4m"), y4m_video(16, 16, 60)).unwrap();
    let server = FixtureServer::start(&media_dir);
    let api_chapters = vec![
        ApiChapter {
            start_ms: WireU64(0),
            title: "Opening".into(),
        },
        ApiChapter {
            start_ms: WireU64(1_500),
            title: "Main Act".into(),
        },
        ApiChapter {
            start_ms: WireU64(3_500),
            title: "Credits".into(),
        },
    ];
    let (host, window, scoped) = prepare_direct_http_with_chapters_via_facade(
        &root,
        &server.url,
        "demo.chapters",
        "clip.y4m",
        Some("Chaptered Clip".into()),
        Vec::new(),
        Vec::new(),
        api_chapters,
    );
    assert_eq!(
        scoped.chapters.as_ref().map(|(_, c)| c.len()),
        Some(3),
        "ScopedPlayback must carry ResolvedMedia.chapters"
    );

    let mut player = Session::new_headless(true).unwrap();
    let mut events = player.events().unwrap();
    player
        .open_scoped(
            Arc::clone(&scoped),
            plugin_uri("demo.chapters", "fixture", "clip.y4m"),
            &Settings::default(),
            Default::default(),
        )
        .unwrap();
    assert!(
        !player.is_loaded(),
        "open_scoped starts in Opening state before mpv emits Loaded"
    );
    wait_until(Duration::from_secs(8), "chaptered clip load", || {
        drain(&mut player, &mut events);
        player.flush_deferred();
        player.is_loaded()
    });
    // Subsequent ChaptersChanged + flush_deferred must not overwrite plugin chapters with empty mpv list.
    player.apply(&SessionEvent::ChaptersChanged);
    player.flush_deferred();
    assert_eq!(player.state().chapters.len(), 3);
    assert_eq!(player.state().chapters[0].title, "Opening");
    assert_eq!(player.state().chapters[1].title, "Main Act");
    assert_eq!(player.state().chapters[1].time, 1.5);
    assert_eq!(player.state().chapters[2].title, "Credits");
    assert_eq!(player.state().current_chapter, 0);

    player.apply(&SessionEvent::Position(2.0));
    assert_eq!(player.state().current_chapter, 1);

    player.stop().unwrap();
    player.release_scoped();
    player.shutdown();
    window.shutdown();
    host.shutdown();
    drop((player, events, scoped, window));
    wait_until(Duration::from_secs(5), "chapters ledger cleanup", || {
        host.is_ledger_empty()
    });
}

#[allow(dead_code)]
fn _keep_source_page_types(_: SourcePage, _: SourceEntry) {}
