use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::thread;
use std::time::{Duration, Instant};

use crate::player::fixtures::{LoopbackAssetServer, TestStream, tiny_y4m};

use super::{ScopedAttachment, ScopedPlayback, ScopedStream, empty_scoped};
use crate::library::Kind;
use crate::media_uri::MediaUri;
use crate::player::machine::{
    FailedTransport, LoadedTransport, MediaIdentity, MediaSourceState, OpeningTransport,
};
use crate::player::{
    Chapter, Command, ExternalTrack, RemoteMediaRequest, Session, SessionEvent, SubtitleSlot,
    TrackKind, prepare,
};
use crate::settings::Settings;
use crate::test_util::TestDir;

struct StubExternalSub {
    url: String,
}

impl ExternalTrack for StubExternalSub {
    fn owner(&self) -> &str {
        "stub-plugin"
    }
    fn id(&self) -> &str {
        "sub-1"
    }
    fn label(&self) -> &str {
        "Stub Plugin Sub"
    }
    fn lang(&self) -> Option<&str> {
        Some("en")
    }
    fn is_audio(&self) -> bool {
        false
    }
    fn url(&self) -> &str {
        &self.url
    }
    fn is_live(&self) -> bool {
        true
    }
}

#[test]
fn release_scoped_preserves_local_and_idle_sources() {
    let mut session = Session::new().unwrap();
    session.release_scoped();
    assert!(matches!(session.machine.source, MediaSourceState::Idle));
    session.begin_test_video(1, "file:///local.mp4", false);
    session.release_scoped();
    session.release_scoped();
    assert!(matches!(
        session.machine.source,
        MediaSourceState::Opening {
            transport: OpeningTransport::Local,
            ..
        }
    ));
    session.shutdown();
}

#[test]
fn release_scoped_stops_plugin_stream_once_and_detaches_event_pump() {
    let mut session = Session::new().unwrap();
    let stream = TestStream::new("http://127.0.0.1/fixture");
    let playback = Arc::new(stream.clone().playback("Fixture"));
    session
        .event_pump
        .set_scoped(Arc::downgrade(&playback.stream));
    session.machine.begin_load(
        1,
        MediaIdentity {
            local_path: None,
            uri: "iris-plugin://stub/src/1".into(),
            title: Some("Fixture".into()),
            private_identity: false,
            kind: Kind::Video,
            photo: None,
        },
        false,
        OpeningTransport::PluginScoped {
            playback,
            pending_tracks: vec![ScopedAttachment {
                id: "subtitle".into(),
                url: "memory://WEBVTT\n".into(),
                label: "Subtitle".into(),
                lang: None,
                default: true,
                audio: false,
            }],
            pending_chapters: None,
        },
        false,
    );
    session.release_scoped();
    assert!(matches!(session.machine.source, MediaSourceState::Idle));
    assert!(session.scoped_stream().is_none());
    assert!(
        session
            .event_pump
            .set_scoped(empty_scoped())
            .upgrade()
            .is_none()
    );
    session.release_scoped();
    assert_eq!(stream.stops.load(Ordering::SeqCst), 1);
    session.shutdown();
}

#[test]
fn load_subtitle_works_under_plugin_scoped_and_plugin_track_restores_policy() {
    let video = tiny_y4m(60);
    let video_server = LoopbackAssetServer::start(video);
    let sub_server =
        LoopbackAssetServer::start(b"WEBVTT\n\n00:00.000 --> 00:03.000\nPlugin Sub\n".to_vec());

    let dir = TestDir::new("scoped-local-sub");
    let local_srt = dir.join("local.srt");
    std::fs::write(
        &local_srt,
        "1\n00:00:00,000 --> 00:00:05,000\nLocal Scoped Sub\n",
    )
    .unwrap();

    let stream = TestStream::new(&video_server.url);
    let playback = Arc::new(stream.playback("Scoped Local Sub Fixture"));
    let mut session = Session::new_headless(true).unwrap();
    let mut events = session.events().unwrap();
    assert!(
        session
            .execute(Command::LoadSubtitle {
                path: local_srt.clone(),
                slot: SubtitleSlot::Primary,
            })
            .is_err(),
        "unloaded session must reject LoadSubtitle before touching per-file options"
    );
    session
        .open_scoped(
            playback,
            MediaUri::Plugin {
                plugin_id: "stub".into(),
                source_id: "src".into(),
                entry_id: "vid".into(),
            },
            &Settings::default(),
            Default::default(),
        )
        .unwrap();
    assert!(
        session
            .execute(Command::LoadSubtitle {
                path: local_srt.clone(),
                slot: SubtitleSlot::Primary,
            })
            .is_err(),
        "pre-load PluginScoped session must reject LoadSubtitle until media is loaded"
    );

    let deadline = Instant::now() + Duration::from_secs(8);
    while !session.is_loaded() {
        session.drain_test_events(&mut events);
        assert!(Instant::now() < deadline, "scoped video never loaded");
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(session.mpv.get_property_string("demuxer").unwrap(), "lavf");

    session
        .execute(Command::LoadSubtitle {
            path: local_srt,
            slot: SubtitleSlot::Primary,
        })
        .expect("local subtitle command must succeed in PluginScoped mode");
    // Scoped lavf policy must already be restored immediately after LoadSubtitle,
    // without relying on a later attach_plugin_track call.
    assert_eq!(
        session
            .mpv
            .get_property_string("file-local-options/demuxer")
            .unwrap(),
        "lavf"
    );
    let immediate_lavf_o = session
        .mpv
        .get_property_string("file-local-options/demuxer-lavf-o")
        .unwrap();
    assert!(
        immediate_lavf_o.contains("protocol_whitelist=")
            && immediate_lavf_o.contains("http,tcp")
            && !immediate_lavf_o.contains("file"),
        "expected LoadSubtitle to immediately restore protocol_whitelist without file, got {immediate_lavf_o:?}"
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        session.drain_test_events(&mut events);
        session.flush_deferred();
        if !session.tracks_of(TrackKind::Sub).is_empty()
            && session.mpv.get_property_string("sub-text").ok().as_deref()
                == Some("Local Scoped Sub")
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "local subtitle did not load under PluginScoped: tracks={:?}, sub-text={:?}",
            session.tracks_of(TrackKind::Sub),
            session.mpv.get_property_string("sub-text").ok()
        );
        thread::sleep(Duration::from_millis(10));
    }

    // Subsequent plugin attachment restores the restricted lavf policy.
    session
        .attach_plugin_track(Arc::new(StubExternalSub {
            url: sub_server.url.clone(),
        }))
        .unwrap();
    assert_eq!(
        session
            .mpv
            .get_property_string("file-local-options/demuxer")
            .unwrap(),
        "lavf"
    );
    let lavf_o = session
        .mpv
        .get_property_string("file-local-options/demuxer-lavf-o")
        .unwrap();
    assert!(
        lavf_o.contains("protocol_whitelist=")
            && lavf_o.contains("http,tcp")
            && !lavf_o.contains("file"),
        "expected restricted protocol_whitelist without file, got {lavf_o:?}"
    );
    session.shutdown();
}

#[test]
fn gpu_reset_reopen_of_plugin_scoped_does_not_advance_seek_and_clears_cancelled() {
    let stream = TestStream::new("http://127.0.0.1:9/unloaded.mp4");
    let playback = Arc::new(stream.clone().playback("GPU Reset Fixture"));
    let uri = MediaUri::Plugin {
        plugin_id: "stub".into(),
        source_id: "src".into(),
        entry_id: "gpu".into(),
    };

    let mut session = Session::new_headless(true).unwrap();
    let settings = Settings::default();
    session
        .open_scoped(
            Arc::clone(&playback),
            uri.clone(),
            &settings,
            Default::default(),
        )
        .unwrap();
    assert_eq!(stream.seeks.load(Ordering::SeqCst), 0);

    // Explicit user open_scoped on the same stream advances seek.
    session
        .open_scoped(
            Arc::clone(&playback),
            uri,
            &settings,
            crate::player::ScopedStart {
                position: 5.,
                paused: false,
            },
        )
        .unwrap();
    assert_eq!(stream.seeks.load(Ordering::SeqCst), 1);

    // Simulate unloaded mpv state after a GPU device reset.
    session.mpv.command(&["stop"]).unwrap();
    let deadline = Instant::now() + Duration::from_secs(3);
    while session
        .mpv
        .get_property_string("path")
        .is_ok_and(|p| !p.is_empty())
    {
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(5));
    }

    session.recover_unloaded_after_gpu_reset(&settings, 0., [0., 0.]);
    assert_eq!(
        stream.seeks.load(Ordering::SeqCst),
        1,
        "GPU-reset reopen must not spuriously call advance_seek()"
    );
    assert!(session.machine.source.is_plugin_scoped());

    // When the scoped stream has expired/cancelled, GPU-reset recovery discards it cleanly.
    stream.stop();
    session.mpv.command(&["stop"]).unwrap();
    let deadline = Instant::now() + Duration::from_secs(3);
    while session
        .mpv
        .get_property_string("path")
        .is_ok_and(|p| !p.is_empty())
    {
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(5));
    }
    session.recover_unloaded_after_gpu_reset(&settings, 0., [0., 0.]);
    assert!(matches!(session.machine.source, MediaSourceState::Idle));
    assert!(!session.is_loaded());
    assert_eq!(stream.seeks.load(Ordering::SeqCst), 1);
    session.shutdown();
}

#[test]
fn idle_pause_updates_state_and_post_eof_open_resumes_playback() {
    let mut session = Session::new_headless(false).unwrap();
    let mut events = session.events().unwrap();
    assert!(!session.state().paused);

    session.mpv.set_property_string("pause", "yes").unwrap();
    let deadline = Instant::now() + Duration::from_secs(3);
    while !session.state().paused {
        session.drain_test_events(&mut events);
        assert!(Instant::now() < deadline, "idle pause=yes did not sync");
        thread::sleep(Duration::from_millis(5));
    }

    session.mpv.set_property_string("pause", "no").unwrap();
    let deadline = Instant::now() + Duration::from_secs(3);
    while session.state().paused {
        session.drain_test_events(&mut events);
        assert!(Instant::now() < deadline, "idle pause=no did not sync");
        thread::sleep(Duration::from_millis(5));
    }

    let dir = TestDir::new("post-eof-unpause");
    let clip1 = dir.join("clip1.y4m");
    let clip2 = dir.join("clip2.y4m");
    let short_y4m = tiny_y4m(3);
    let long_y4m = tiny_y4m(45);
    std::fs::write(&clip1, &short_y4m).unwrap();
    std::fs::write(&clip2, &long_y4m).unwrap();

    session.open(prepare(&clip1, None).unwrap(), 0.).unwrap();
    let deadline = Instant::now() + Duration::from_secs(8);
    while !(session.state().ended && session.state().paused) {
        session.drain_test_events(&mut events);
        assert!(
            Instant::now() < deadline,
            "clip1 never reached keep-open EOF: ended={} paused={}",
            session.state().ended,
            session.state().paused
        );
        thread::sleep(Duration::from_millis(10));
    }

    session.open(prepare(&clip2, None).unwrap(), 0.).unwrap();
    assert!(!session.state().paused);
    let deadline = Instant::now() + Duration::from_secs(8);
    while !(session.is_loaded() && session.state().time_pos >= 0.15 && !session.state().paused) {
        session.drain_test_events(&mut events);
        assert!(
            Instant::now() < deadline,
            "clip2 froze after EOF open: loaded={} paused={} pos={}",
            session.is_loaded(),
            session.state().paused,
            session.state().time_pos
        );
        thread::sleep(Duration::from_millis(10));
    }

    // Also verify open_scoped after natural EOF starts playing instead of freezing paused.
    session.open(prepare(&clip1, None).unwrap(), 0.).unwrap();
    let deadline = Instant::now() + Duration::from_secs(8);
    while !(session.state().ended && session.state().paused) {
        session.drain_test_events(&mut events);
        assert!(Instant::now() < deadline, "clip1 second EOF timed out");
        thread::sleep(Duration::from_millis(10));
    }

    let scoped_server = LoopbackAssetServer::start(long_y4m);
    let stream = TestStream::new(&scoped_server.url);
    let playback = Arc::new(stream.playback("Post-EOF Scoped"));
    session
        .open_scoped(
            playback,
            MediaUri::Plugin {
                plugin_id: "stub".into(),
                source_id: "src".into(),
                entry_id: "after-eof".into(),
            },
            &Settings::default(),
            Default::default(),
        )
        .unwrap();
    assert!(!session.state().paused);
    let deadline = Instant::now() + Duration::from_secs(8);
    while !(session.is_loaded() && session.state().time_pos >= 0.15 && !session.state().paused) {
        session.drain_test_events(&mut events);
        assert!(
            Instant::now() < deadline,
            "scoped clip froze after EOF: loaded={} paused={} pos={}",
            session.is_loaded(),
            session.state().paused,
            session.state().time_pos
        );
        thread::sleep(Duration::from_millis(10));
    }
    session.shutdown();
}

#[test]
fn deferred_local_subtitle_waits_for_scoped_track_preserves_policy_and_wins_selection() {
    let video = tiny_y4m(60);
    let video_server = LoopbackAssetServer::start(video.clone());
    let scoped_sub_server = LoopbackAssetServer::start(
        b"WEBVTT\n\n00:00.000 --> 00:05.000\nDefault Scoped Sub\n".to_vec(),
    );
    let plugin_sub_server = LoopbackAssetServer::start(
        b"WEBVTT\n\n00:00.000 --> 00:05.000\nPlugin External Sub\n".to_vec(),
    );

    let dir = TestDir::new("deferred-local-sub");
    let local_srt = dir.join("user.srt");
    std::fs::write(
        &local_srt,
        "1\n00:00:00,000 --> 00:00:05,000\nUser Local Sub\n",
    )
    .unwrap();
    let local_video = dir.join("local.y4m");
    std::fs::write(&local_video, &video).unwrap();

    let stream = TestStream::new(&video_server.url);
    let playback = Arc::new(ScopedPlayback {
        attachments: vec![ScopedAttachment {
            id: "default-sub".into(),
            url: scoped_sub_server.url.clone(),
            label: "Scoped Default".into(),
            lang: Some("en".into()),
            default: true,
            audio: false,
        }],
        ..stream.playback("Deferred Sub Fixture")
    });

    let mut session = Session::new_headless(true).unwrap();
    let mut events = session.events().unwrap();
    session
        .open_scoped(
            playback,
            MediaUri::Plugin {
                plugin_id: "stub".into(),
                source_id: "src".into(),
                entry_id: "vid".into(),
            },
            &Settings::default(),
            Default::default(),
        )
        .unwrap();

    let deadline = Instant::now() + Duration::from_secs(8);
    while !session.is_loaded() {
        if let Ok(update) = events.try_recv() {
            session.apply_update(&update);
            if session.is_loaded() {
                break;
            }
        } else {
            thread::sleep(Duration::from_millis(5));
        }
        assert!(Instant::now() < deadline, "scoped video never loaded");
    }

    // Queue LoadSubtitle immediately after Loaded while scoped `sub-add` is still in flight.
    session
        .execute(Command::LoadSubtitle {
            path: local_srt.clone(),
            slot: SubtitleSlot::Primary,
        })
        .unwrap();
    let lavf_during = session
        .mpv
        .get_property_string("file-local-options/demuxer-lavf-o")
        .unwrap();
    assert!(
        lavf_during.contains("protocol_whitelist=")
            && lavf_during.contains("http,tcp")
            && !lavf_during.contains("file"),
        "in-flight scoped sub-add must keep restricted protocol_whitelist, got {lavf_during:?}"
    );

    let deadline = Instant::now() + Duration::from_secs(6);
    loop {
        session.drain_test_events(&mut events);
        session.flush_deferred();
        if session.tracks_of(TrackKind::Sub).len() == 2
            && session.mpv.get_property_string("sub-text").ok().as_deref() == Some("User Local Sub")
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "expected both subs loaded and user local sub selected, tracks={:?}, sub-text={:?}",
            session.tracks_of(TrackKind::Sub),
            session.mpv.get_property_string("sub-text").ok()
        );
        thread::sleep(Duration::from_millis(10));
    }
    let lavf_after = session
        .mpv
        .get_property_string("file-local-options/demuxer-lavf-o")
        .unwrap();
    assert!(
        lavf_after.contains("protocol_whitelist=")
            && lavf_after.contains("http,tcp")
            && !lavf_after.contains("file")
    );

    // Local media with an external plugin track must also preserve restricted attachment policy.
    session
        .open(prepare(&local_video, None).unwrap(), 0.)
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(8);
    while !session.is_loaded() {
        session.drain_test_events(&mut events);
        assert!(Instant::now() < deadline, "local video never loaded");
        thread::sleep(Duration::from_millis(5));
    }
    session
        .attach_plugin_track(Arc::new(StubExternalSub {
            url: plugin_sub_server.url.clone(),
        }))
        .unwrap();
    session
        .execute(Command::LoadSubtitle {
            path: local_srt,
            slot: SubtitleSlot::Primary,
        })
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(6);
    loop {
        session.drain_test_events(&mut events);
        session.flush_deferred();
        if session.tracks_of(TrackKind::Sub).len() == 2 {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "local+plugin subs did not both load: {:?}",
            session.tracks_of(TrackKind::Sub)
        );
        thread::sleep(Duration::from_millis(10));
    }
    let local_lavf = session
        .mpv
        .get_property_string("file-local-options/demuxer-lavf-o")
        .unwrap();
    assert!(
        local_lavf.contains("protocol_whitelist=")
            && local_lavf.contains("http,tcp")
            && !local_lavf.contains("file"),
        "LoadSubtitle on Local media with plugin tracks must restore policy, got {local_lavf:?}"
    );
    session.shutdown();
}

#[test]
fn toggle_playback_at_eof_advances_scoped_seek_and_error_preserves_gpu_reset_recovery() {
    let _hls_guard = crate::player::backend::HLS_PROBE_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let video = tiny_y4m(40);
    let video_server = LoopbackAssetServer::start(video);
    let sub_server =
        LoopbackAssetServer::start(b"WEBVTT\n\n00:00.000 --> 00:03.000\nRecovered Sub\n".to_vec());

    let stream = TestStream::new(&video_server.url);
    let playback = Arc::new(stream.clone().playback("Recovery Fixture"));
    let uri = MediaUri::Plugin {
        plugin_id: "stub".into(),
        source_id: "src".into(),
        entry_id: "rec".into(),
    };
    let settings = Settings::default();
    let mut session = Session::new_headless(true).unwrap();
    let mut events = session.events().unwrap();
    session
        .open_scoped(playback, uri, &settings, Default::default())
        .unwrap();

    let deadline = Instant::now() + Duration::from_secs(8);
    while !session.is_loaded() {
        session.drain_test_events(&mut events);
        assert!(Instant::now() < deadline, "scoped video never loaded");
        thread::sleep(Duration::from_millis(5));
    }

    // TogglePlayback from EOF must advance ScopedStream seek generation before seeking to 0.
    session.apply(&SessionEvent::Ended(true));
    assert_eq!(stream.seeks.load(Ordering::SeqCst), 0);
    session.execute(Command::TogglePlayback).unwrap();
    assert_eq!(stream.seeks.load(Ordering::SeqCst), 1);

    let held_track: Arc<dyn ExternalTrack> = Arc::new(StubExternalSub {
        url: sub_server.url.clone(),
    });
    session
        .attach_plugin_track(Arc::clone(&held_track))
        .unwrap();
    session
        .set_plugin_timeline(
            "stub-plugin".into(),
            &[
                Chapter {
                    title: "Intro".into(),
                    time: 0.,
                },
                Chapter {
                    title: "Main".into(),
                    time: 2.,
                },
            ],
        )
        .unwrap();

    // Simulate GPU-reset EndReason::Error arriving before recover_unloaded_after_gpu_reset.
    session.execute(Command::ToggleHFlip).unwrap();
    session.execute(Command::SetSubDelay(1.5)).unwrap();
    assert!(session.state().hflip);
    assert_eq!(session.state().sub_delay, 1.5);
    session.mpv.command(&["stop"]).unwrap();
    session.apply(&SessionEvent::Error(-13));
    assert!(!session.is_loaded());
    assert!(session.state().chapters.is_empty());
    assert!(!session.state().hflip);
    assert_eq!(session.state().sub_delay, 0.0);
    assert!(matches!(
        session.machine.source,
        MediaSourceState::Failed {
            transport: FailedTransport::PluginScoped { .. },
            ..
        }
    ));

    let deadline = Instant::now() + Duration::from_secs(3);
    while session
        .mpv
        .get_property_string("path")
        .is_ok_and(|p| !p.is_empty())
    {
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(5));
    }

    session.recover_unloaded_after_gpu_reset(&settings, 0., [0., 0.]);
    assert!(session.state().hflip);
    assert_eq!(session.state().sub_delay, 1.5);
    assert_eq!(
        stream.seeks.load(Ordering::SeqCst),
        1,
        "GPU-reset reload must not advance seek"
    );
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        session.drain_test_events(&mut events);
        session.flush_deferred();
        if session.is_loaded() && !session.tracks_of(TrackKind::Sub).is_empty() {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "recovered scoped playback did not reload + reattach sub: loaded={}, subs={:?}",
            session.is_loaded(),
            session.tracks_of(TrackKind::Sub)
        );
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        session.enhancements.timeline_owner.as_deref(),
        Some("stub-plugin")
    );
    assert_eq!(session.state().chapters.len(), 2);
    drop(held_track);

    // Also verify DirectRemote transitions to StoppedRemote on Error and recovers on GPU reset.
    session
        .open_remote(
            RemoteMediaRequest {
                uri: MediaUri::HttpUrl(video_server.url.clone()),
                playback_url: video_server.url.clone(),
                title: "Remote Recovery".into(),
                kind: Kind::Video,
                headers: BTreeMap::new(),
                subtitles: Vec::new(),
                is_live: false,
                photo: None,
            },
            &settings,
            0.,
        )
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(8);
    while !session.is_loaded() {
        session.drain_test_events(&mut events);
        assert!(
            Instant::now() < deadline,
            "direct remote video never loaded"
        );
        thread::sleep(Duration::from_millis(5));
    }
    session.mpv.command(&["stop"]).unwrap();
    session.apply(&SessionEvent::Error(-13));
    assert!(matches!(
        session.machine.source,
        MediaSourceState::Failed {
            transport: FailedTransport::StoppedRemote { .. },
            ..
        }
    ));
    let deadline = Instant::now() + Duration::from_secs(3);
    while session
        .mpv
        .get_property_string("path")
        .is_ok_and(|p| !p.is_empty())
    {
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(5));
    }
    session.recover_unloaded_after_gpu_reset(&settings, 0., [0., 0.]);
    assert!(matches!(
        session.machine.source,
        MediaSourceState::Opening {
            transport: OpeningTransport::DirectRemote { .. },
            ..
        } | MediaSourceState::Loaded {
            transport: LoadedTransport::DirectRemote { .. },
            ..
        }
    ));
    let deadline = Instant::now() + Duration::from_secs(8);
    while !session.is_loaded() {
        session.drain_test_events(&mut events);
        assert!(
            Instant::now() < deadline,
            "direct remote did not reload after GPU reset"
        );
        thread::sleep(Duration::from_millis(10));
    }
    session.shutdown();
}

#[test]
fn open_scoped_rejects_oversized_chapters_and_preserves_valid_chapters_across_loaded() {
    let video = tiny_y4m(40);
    let video_server = LoopbackAssetServer::start(video);
    let stream = TestStream::new(&video_server.url);
    let settings = Settings::default();
    let uri = MediaUri::Plugin {
        plugin_id: "stub".into(),
        source_id: "src".into(),
        entry_id: "ch".into(),
    };
    let mut session = Session::new_headless(true).unwrap();
    let mut events = session.events().unwrap();

    // >1000 chapters must be rejected up front before touching mpv.
    let too_many: Arc<[Chapter]> = (0..1001)
        .map(|i| Chapter {
            title: format!("Ch {i}"),
            time: i as f64,
        })
        .collect();
    let oversized = Arc::new(ScopedPlayback {
        chapters: Some(("stub-inst".into(), too_many)),
        ..stream.clone().playback("Too Many Chapters")
    });
    assert!(
        session
            .open_scoped(oversized, uri.clone(), &settings, Default::default())
            .is_err()
    );

    // Valid chapters survive open_scoped -> Loaded -> flush_deferred -> ChaptersChanged.
    let valid = Arc::new(ScopedPlayback {
        chapters: Some((
            "stub-inst".into(),
            Arc::from([
                Chapter {
                    title: "Intro".into(),
                    time: 0.,
                },
                Chapter {
                    title: "Body".into(),
                    time: 1.5,
                },
            ]),
        )),
        ..stream.playback("Chaptered Scoped")
    });
    session
        .open_scoped(valid, uri, &settings, Default::default())
        .unwrap();
    assert!(!session.is_loaded());

    let deadline = Instant::now() + Duration::from_secs(8);
    while !session.is_loaded() {
        session.drain_test_events(&mut events);
        assert!(
            Instant::now() < deadline,
            "chaptered scoped video never loaded"
        );
        thread::sleep(Duration::from_millis(5));
    }
    session.flush_deferred();
    session.apply(&SessionEvent::ChaptersChanged);
    session.flush_deferred();
    assert_eq!(
        session.enhancements.timeline_owner.as_deref(),
        Some("stub-inst")
    );
    assert_eq!(session.state().chapters.len(), 2);
    assert_eq!(session.state().chapters[0].title, "Intro");
    assert_eq!(session.state().chapters[1].title, "Body");
    assert_eq!(session.state().current_chapter, 0);

    // Revoking owner drops plugin timeline ownership and reloads native chapters on flush.
    session.revoke_plugin_tracks("stub-inst");
    session.flush_deferred();
    assert!(session.enhancements.timeline_owner.is_none());
    assert!(session.state().chapters.is_empty());
    assert_eq!(session.state().current_chapter, -1);
    session.shutdown();
}

#[test]
fn release_scoped_stops_active_mpv_playback_immediately() {
    let long_y4m = tiny_y4m(120);
    let server = LoopbackAssetServer::start(long_y4m);
    let stream = TestStream::new(&server.url);
    let playback = Arc::new(stream.clone().playback("Active Scoped"));
    let mut session = Session::new_headless(false).unwrap();
    let mut events = session.events().unwrap();
    session
        .open_scoped(
            playback,
            MediaUri::Plugin {
                plugin_id: "stub".into(),
                source_id: "src".into(),
                entry_id: "active".into(),
            },
            &Settings::default(),
            Default::default(),
        )
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(8);
    while !(session.is_loaded() && session.state().time_pos >= 0.1) {
        session.drain_test_events(&mut events);
        assert!(
            Instant::now() < deadline,
            "active scoped video never played"
        );
        thread::sleep(Duration::from_millis(10));
    }

    session.release_scoped();
    assert!(matches!(session.machine.source, MediaSourceState::Idle));
    assert!(!session.is_loaded());
    assert!(session.scoped_stream().is_none());
    assert_eq!(stream.stops.load(Ordering::SeqCst), 1);

    // mpv itself must transition to idle immediately rather than draining buffered audio.
    let deadline = Instant::now() + Duration::from_secs(3);
    while session
        .mpv
        .get_property_string("idle-active")
        .ok()
        .as_deref()
        != Some("yes")
    {
        assert!(
            Instant::now() < deadline,
            "mpv did not stop after release_scoped: path={:?} idle-active={:?}",
            session.mpv.get_property_string("path").ok(),
            session.mpv.get_property_string("idle-active").ok()
        );
        thread::sleep(Duration::from_millis(10));
    }
    session.shutdown();
}

#[test]
fn user_open_unpauses_after_manual_pause() {
    let long_y4m = tiny_y4m(60);
    let server = LoopbackAssetServer::start(long_y4m.clone());
    let dir = TestDir::new("manual-pause-open");
    let local_clip = dir.join("clip.y4m");
    std::fs::write(&local_clip, &long_y4m).unwrap();

    let mut session = Session::new_headless(false).unwrap();
    let mut events = session.events().unwrap();

    // Pause globally before opening a scoped plugin video; user open must start playing.
    session.mpv.set_property_string("pause", "yes").unwrap();
    let deadline = Instant::now() + Duration::from_secs(3);
    while !session.state().paused {
        session.drain_test_events(&mut events);
        assert!(Instant::now() < deadline, "manual pause=yes did not sync");
        thread::sleep(Duration::from_millis(5));
    }

    let stream = TestStream::new(&server.url);
    let playback = Arc::new(stream.playback("Auto-play Scoped"));
    session
        .open_scoped(
            playback,
            MediaUri::Plugin {
                plugin_id: "stub".into(),
                source_id: "src".into(),
                entry_id: "autoplay".into(),
            },
            &Settings::default(),
            Default::default(),
        )
        .unwrap();
    assert!(!session.state().paused);
    let deadline = Instant::now() + Duration::from_secs(8);
    while !(session.is_loaded() && !session.state().paused && session.state().time_pos >= 0.15) {
        session.drain_test_events(&mut events);
        assert!(
            Instant::now() < deadline,
            "scoped video stayed paused on open: loaded={} paused={} pos={}",
            session.is_loaded(),
            session.state().paused,
            session.state().time_pos
        );
        thread::sleep(Duration::from_millis(10));
    }

    // Pause again and verify user local open also starts playing by default.
    session.execute(Command::SetPaused(true)).unwrap();
    let deadline = Instant::now() + Duration::from_secs(3);
    while !session.state().paused {
        session.drain_test_events(&mut events);
        assert!(Instant::now() < deadline, "SetPaused(true) did not sync");
        thread::sleep(Duration::from_millis(5));
    }
    session
        .open(prepare(&local_clip, None).unwrap(), 0.)
        .unwrap();
    assert!(!session.state().paused);
    let deadline = Instant::now() + Duration::from_secs(8);
    while !(session.is_loaded() && !session.state().paused && session.state().time_pos >= 0.15) {
        session.drain_test_events(&mut events);
        assert!(
            Instant::now() < deadline,
            "local video stayed paused on open: loaded={} paused={} pos={}",
            session.is_loaded(),
            session.state().paused,
            session.state().time_pos
        );
        thread::sleep(Duration::from_millis(10));
    }
    session.shutdown();
}

#[test]
fn discard_scoped_resets_per_media_state_and_enhancements_symmetrically() {
    let stream = TestStream::new("http://127.0.0.1/fixture");
    let playback = Arc::new(ScopedPlayback {
        is_live: true,
        ..stream.clone().playback("Discard Scoped")
    });
    let mut session = Session::new_headless(true).unwrap();
    session.machine.begin_load(
        99,
        MediaIdentity {
            local_path: None,
            uri: "iris-plugin://stub/src/discard".into(),
            title: Some("Discard Scoped".into()),
            private_identity: false,
            kind: Kind::Video,
            photo: None,
        },
        true,
        OpeningTransport::PluginScoped {
            playback,
            pending_tracks: Vec::new(),
            pending_chapters: None,
        },
        false,
    );
    let _ = session.machine.promote_opening_to_loaded();
    session.machine.state.buffering = true;
    session.machine.state.ab_start = Some(1.0);
    session.machine.state.ab_end = Some(5.0);
    session.machine.state.current_sub_text = Some("stale cue".into());
    session.machine.state.hflip = true;
    session.enhancements.timeline_owner = Some("stub".into());
    session.visual.extra_rotate = 90;

    session.discard_scoped();
    assert!(matches!(session.machine.source, MediaSourceState::Idle));
    assert!(!session.is_loaded());
    assert!(!session.state().buffering);
    assert!(!session.state().is_live);
    assert_eq!(session.state().ab_start, None);
    assert_eq!(session.state().ab_end, None);
    assert_eq!(session.state().current_sub_text, None);
    assert!(!session.state().hflip);
    assert!(session.enhancements.timeline_owner.is_none());
    assert_eq!(session.visual.extra_rotate, 0);
    assert_eq!(stream.stops.load(Ordering::SeqCst), 1);
    session.shutdown();
}
