mod coalescing;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use anyhow::Result;

use crate::library::Kind;
use crate::media_uri::MediaUri;
use crate::settings::{
    AssOverride, AudioChannelsMode, AudioEqPreset, AudioPassthroughMode, DEFAULT_SUB_BORDER_SIZE,
    DEFAULT_SUB_SHADOW_OFFSET, DeinterlaceMode, Hwdec, MAX_SUB_BORDER_SIZE, MAX_SUB_SHADOW_OFFSET,
    MIN_SUB_BORDER_SIZE, MIN_SUB_SHADOW_OFFSET, OnEof, VideoEqProfile,
};

use super::{
    CommandReceipts, EnhancementView, FailedTransport, LoadedTransport, MediaIdentity,
    MediaSourceState, MpvOp, OpeningTransport, PlayerMachine, coalesce_updates,
};
use crate::player::model::{
    Command, PlayerActionError, RemoteMediaRequest, SessionEvent, SessionUpdate, SubtitleSlot,
};
use crate::player::relay::{PlaybackRelay, RelayWorkerBudget};
use crate::player::scoped::{ScopedAttachment, ScopedPlayback, ScopedStream};

#[derive(Default)]
struct FakeScopedStream {
    stops: AtomicUsize,
}

impl ScopedStream for FakeScopedStream {
    fn root_url(&self) -> Result<String> {
        Ok("http://127.0.0.1:9/root.mp4".into())
    }
    fn is_cancelled(&self) -> bool {
        self.stops.load(Ordering::SeqCst) > 0
    }
    fn advance_seek(&self) -> Result<()> {
        Ok(())
    }
    fn stop(&self) {
        self.stops.fetch_add(1, Ordering::SeqCst);
    }
}

fn identity(uri: &str, kind: Kind) -> MediaIdentity {
    MediaIdentity {
        local_path: None,
        uri: uri.into(),
        title: Some("Clip".into()),
        private_identity: false,
        kind,
        photo: None,
    }
}

fn scoped_playback(
    stream: Arc<FakeScopedStream>,
    attachments: Vec<ScopedAttachment>,
) -> Arc<ScopedPlayback> {
    Arc::new(ScopedPlayback {
        url: "http://127.0.0.1:9/root.mp4".into(),
        profile: None,
        kind: Kind::Video,
        title: "Scoped Clip".into(),
        is_live: false,
        photo: None,
        attachments,
        chapters: None,
        stream,
    })
}

#[test]
fn audio_selection_changes_even_when_a_batch_returns_to_the_same_aid() {
    let mut machine = PlayerMachine::new(CommandReceipts::new());
    let select = |aid: &str| SessionUpdate {
        playlist_entry_id: Some(7),
        event: SessionEvent::Audio(aid.into()),
    };
    machine.begin_load(
        7,
        identity("file:///clip.mp4", Kind::Video),
        false,
        OpeningTransport::Local,
        false,
    );
    let mut apply = |update: SessionUpdate| {
        machine
            .reduce_update(&update, EnhancementView::default())
            .unwrap();
        machine.state.audio_track_revision
    };
    let first = apply(select("1"));
    assert_eq!(apply(select("1")), first);
    for update in coalesce_updates(vec![select("2"), select("1")]) {
        apply(update);
    }
    assert_eq!(machine.state.audio, "1");
    assert_eq!(machine.state.audio_track_revision, first + 2);
}

#[test]
fn paused_track_keeps_its_parameters_until_its_own_reconfiguration_arrives() {
    let mut machine = PlayerMachine::new(CommandReceipts::new());
    machine.begin_load(
        7,
        identity("file:///clip.mka", Kind::Audio),
        false,
        OpeningTransport::Local,
        false,
    );
    let mut apply = |event| {
        let update = SessionUpdate {
            playlist_entry_id: Some(7),
            event,
        };
        machine
            .reduce_update(&update, EnhancementView::default())
            .unwrap();
        machine.state.audio_parameters.sample_rate
    };
    let params = |track: &str, rate| SessionEvent::AudioParameters {
        track: track.into(),
        parameters: Box::new(crate::player::AudioParameters {
            sample_rate: Some(rate),
            ..Default::default()
        }),
    };
    apply(SessionEvent::Paused(true));
    apply(SessionEvent::Audio("1".into()));
    assert_eq!(apply(params("1", 48000)), Some(48000));
    assert_eq!(apply(params("2", 44100)), Some(48000));
    assert_eq!(apply(SessionEvent::Audio("2".into())), None);
    assert_eq!(apply(params("1", 48000)), None);
    assert_eq!(apply(params("2", 44100)), Some(44100));
    assert_eq!(apply(SessionEvent::Audio("no".into())), None);
    assert_eq!(apply(params("2", 44100)), None);
}

#[test]
fn photo_load_waits_for_its_own_restart_before_reading_backend_properties() {
    let mut machine = PlayerMachine::new(CommandReceipts::new());
    let deliver = |machine: &mut PlayerMachine, id, event| {
        machine.reduce_update(
            &SessionUpdate {
                playlist_entry_id: id,
                event,
            },
            EnhancementView::default(),
        )
    };
    for id in [4, 5] {
        machine.begin_load(
            id,
            identity("file:///frame.jpg", Kind::Photo),
            false,
            OpeningTransport::Local,
            false,
        );
        for event in [SessionEvent::Loaded, SessionEvent::Reconfigured] {
            assert!(deliver(&mut machine, Some(id), event).is_none());
        }
        assert!(machine.opening_local_photo());
        assert!(!machine.is_loaded());
        assert!(machine.take_deferred_refresh_ops().is_empty());
    }
    for axis in [SessionEvent::Width(640), SessionEvent::Height(480)] {
        let (ops, _) = deliver(&mut machine, Some(5), axis).unwrap();
        assert!(ops.is_empty());
    }
    for id in [None, Some(4)] {
        assert!(deliver(&mut machine, id, SessionEvent::PlaybackRestart).is_none());
        assert!(!machine.is_loaded());
    }
    let (ops, _) = deliver(&mut machine, Some(5), SessionEvent::PlaybackRestart).unwrap();
    assert!(machine.is_loaded());
    assert!(!machine.opening_local_photo());
    assert!(ops.contains(&MpvOp::SyncVideoParams));
    assert!(ops.contains(&MpvOp::LogLoaded));
    assert_eq!(
        machine.take_deferred_refresh_ops(),
        [
            MpvOp::RefreshTracks,
            MpvOp::RefreshChapters,
            MpvOp::RefreshTags
        ]
    );
    assert!(deliver(&mut machine, Some(5), SessionEvent::PlaybackRestart).is_none());
    assert!(machine.take_deferred_refresh_ops().is_empty());
    let (ops, _) = deliver(&mut machine, Some(5), SessionEvent::Reconfigured).unwrap();
    assert_eq!(ops, [MpvOp::SyncVideoParams]);

    machine.begin_load(
        6,
        identity("file:///bad.png", Kind::Photo),
        false,
        OpeningTransport::Local,
        false,
    );
    let (ops, _) = deliver(&mut machine, Some(6), SessionEvent::Error(-13)).unwrap();
    assert_eq!(ops, [MpvOp::LogError(-13)]);
    assert!(!machine.opening_local_photo());
    assert!(deliver(&mut machine, Some(6), SessionEvent::PlaybackRestart).is_none());
    assert!(matches!(machine.source, MediaSourceState::Failed { .. }));
}

#[test]
fn reduce_update_fences_scoped_properties_and_effects_but_keeps_session_events() {
    let mut machine = PlayerMachine::new(CommandReceipts::new());
    let deliver = |machine: &mut PlayerMachine, playlist_entry_id, event| {
        machine.reduce_update(
            &SessionUpdate {
                playlist_entry_id,
                event,
            },
            EnhancementView::default(),
        )
    };
    assert!(deliver(&mut machine, Some(4), SessionEvent::Loaded).is_none());
    assert!(deliver(&mut machine, None, SessionEvent::Muted(true)).is_some());
    assert!(machine.state.muted);

    machine.begin_load(
        5,
        identity("file:///new.mp4", Kind::Video),
        false,
        OpeningTransport::Local,
        false,
    );
    assert!(deliver(&mut machine, Some(5), SessionEvent::Loaded).is_some());
    assert_eq!(
        machine.take_deferred_refresh_ops(),
        [
            MpvOp::RefreshTracks,
            MpvOp::RefreshChapters,
            MpvOp::RefreshTags
        ]
    );
    assert!(deliver(&mut machine, Some(5), SessionEvent::Position(8.)).is_some());
    for stale in [
        SessionEvent::Position(99.),
        SessionEvent::ChaptersChanged,
        SessionEvent::TracksChanged,
        SessionEvent::Reconfigured,
        SessionEvent::Error(-1),
    ] {
        assert!(deliver(&mut machine, Some(4), stale).is_none());
    }
    assert_eq!(machine.source.entry_id(), Some(5));
    assert!(machine.is_loaded());
    assert_eq!(machine.state.time_pos, 8.);
    assert!(machine.take_deferred_refresh_ops().is_empty());
    assert!(deliver(&mut machine, None, SessionEvent::Muted(false)).is_some());
    assert!(!machine.state.muted);
    let (ops, _) = deliver(&mut machine, Some(5), SessionEvent::Reconfigured).unwrap();
    assert_eq!(ops, [MpvOp::SyncVideoParams]);
    assert!(deliver(&mut machine, Some(5), SessionEvent::TracksChanged).is_some());
    assert_eq!(machine.take_deferred_refresh_ops(), [MpvOp::RefreshTracks]);
    assert!(machine.take_deferred_refresh_ops().is_empty());
}

#[test]
fn load_and_rapid_switch_fence_stale_events_and_promote_scoped_tracks() {
    let mut machine = PlayerMachine::new(CommandReceipts::new());
    let stream1 = Arc::new(FakeScopedStream::default());
    let pb1 = scoped_playback(
        stream1.clone(),
        vec![ScopedAttachment {
            id: "old-sub".into(),
            url: "http://127.0.0.1:9/old.vtt".into(),
            label: "Old".into(),
            lang: Some("en".into()),
            default: true,
            audio: false,
        }],
    );
    let init_ops = machine.begin_load(
        10,
        identity("iris-plugin://p/s/1", Kind::Video),
        false,
        OpeningTransport::PluginScoped {
            playback: pb1,
            pending_tracks: vec![ScopedAttachment {
                id: "old-sub".into(),
                url: "http://127.0.0.1:9/old.vtt".into(),
                label: "Old".into(),
                lang: Some("en".into()),
                default: true,
                audio: false,
            }],
            pending_chapters: None,
        },
        false,
    );
    assert!(init_ops.is_empty());
    assert_eq!(stream1.stops.load(Ordering::SeqCst), 0);

    // Rapid switch to entry 11 before entry 10 finishes loading must stop stream1 once.
    let stream2 = Arc::new(FakeScopedStream::default());
    let tracks2 = vec![
        ScopedAttachment {
            id: "sub".into(),
            url: "http://127.0.0.1:9/new.vtt".into(),
            label: "English".into(),
            lang: Some("en".into()),
            default: true,
            audio: false,
        },
        ScopedAttachment {
            id: "aud".into(),
            url: "http://127.0.0.1:9/new.m4a".into(),
            label: "Commentary".into(),
            lang: Some("ja".into()),
            default: false,
            audio: true,
        },
    ];
    let pb2 = scoped_playback(stream2.clone(), tracks2.clone());
    machine.begin_load(
        11,
        identity("iris-plugin://p/s/2", Kind::Video),
        false,
        OpeningTransport::PluginScoped {
            playback: pb2,
            pending_tracks: tracks2,
            pending_chapters: None,
        },
        false,
    );
    assert_eq!(stream1.stops.load(Ordering::SeqCst), 1);
    assert_eq!(stream2.stops.load(Ordering::SeqCst), 0);

    // Late events for superseded entry 10 are fenced out completely.
    for stale in [
        SessionEvent::Loaded,
        SessionEvent::Ended(true),
        SessionEvent::Error(-13),
    ] {
        assert!(
            machine
                .reduce_update(
                    &SessionUpdate {
                        playlist_entry_id: Some(10),
                        event: stale,
                    },
                    EnhancementView::default(),
                )
                .is_none()
        );
    }
    assert!(!machine.is_loaded());
    assert!(!machine.state.ended);

    // Entry 11 Loaded promotes Opening -> Loaded and emits RestoreAttachmentPolicy + 2 tracked adds.
    let (ops, reattach) = machine
        .reduce_update(
            &SessionUpdate {
                playlist_entry_id: Some(11),
                event: SessionEvent::Loaded,
            },
            EnhancementView::default(),
        )
        .expect("entry 11 accepted");
    assert!(reattach.is_empty());
    assert!(machine.is_loaded());
    assert!(ops.contains(&MpvOp::RestoreAttachmentPolicy));
    assert!(ops.contains(&MpvOp::cmd_reply(
        1,
        &[
            "sub-add",
            "http://127.0.0.1:9/new.vtt",
            "select",
            "English",
            "en",
        ],
    )));
    assert!(ops.contains(&MpvOp::cmd_reply(
        2,
        &[
            "audio-add",
            "http://127.0.0.1:9/new.m4a",
            "auto",
            "Commentary",
            "ja",
        ],
    )));
    assert!(machine.source.has_in_flight_scoped_adds());
}

#[test]
fn eof_stop_toggle_and_subsequent_open_unpause_without_libmpv() {
    let mut machine = PlayerMachine::new(CommandReceipts::new());
    machine.state.paused = true;
    machine.begin_load(
        1,
        identity("file:///a.mp4", Kind::Video),
        false,
        OpeningTransport::Local,
        false,
    );
    machine.reduce_event(&SessionEvent::Loaded, EnhancementView::default());
    machine.reduce_event(&SessionEvent::Ended(true), EnhancementView::default());
    assert!(machine.state.ended);
    assert!(machine.eof_paused());

    // TogglePlayback at EOF seeks to 0 and unpauses.
    let toggle_ops = machine
        .reduce_pure_command(&Command::TogglePlayback)
        .unwrap()
        .unwrap();
    assert_eq!(
        toggle_ops,
        vec![
            MpvOp::cmd_async(&["seek", "0", "absolute+exact"]),
            MpvOp::cmd_async(&["set", "pause", "no"]),
        ]
    );

    // SetPaused(false) at EOF replays from 0; SetPaused(true) stays idempotently paused.
    let replay_ops = machine
        .reduce_pure_command(&Command::SetPaused(false))
        .unwrap()
        .unwrap();
    assert_eq!(
        replay_ops,
        vec![
            MpvOp::cmd_async(&["seek", "0", "absolute+exact"]),
            MpvOp::cmd_async(&["set", "pause", "no"]),
        ]
    );
    let stay_paused_ops = machine
        .reduce_pure_command(&Command::SetPaused(true))
        .unwrap()
        .unwrap();
    assert_eq!(
        stay_paused_ops,
        vec![MpvOp::cmd_async(&["set", "pause", "yes"])]
    );

    // During normal playback, SetPaused sets mpv pause explicitly without toggling.
    machine.state.ended = false;
    assert_eq!(
        machine
            .reduce_pure_command(&Command::SetPaused(false))
            .unwrap()
            .unwrap(),
        vec![MpvOp::cmd_async(&["set", "pause", "no"])]
    );
    assert_eq!(
        machine
            .reduce_pure_command(&Command::SetPaused(true))
            .unwrap()
            .unwrap(),
        vec![MpvOp::cmd_async(&["set", "pause", "yes"])]
    );

    // Explicit stop at EOF retains eof_paused on PlayerMachine so the next load unpauses.
    machine.transition_to_idle(false);
    assert!(matches!(machine.source, MediaSourceState::Idle));
    assert!(machine.eof_paused());

    let reopen_ops = machine.begin_load(
        2,
        identity("file:///b.mp4", Kind::Video),
        false,
        OpeningTransport::Local,
        machine.eof_paused(),
    );
    assert!(!machine.state.paused);
    assert!(!machine.eof_paused());
    assert_eq!(
        reopen_ops,
        vec![MpvOp::SetPropertyString {
            name: "pause".into(),
            value: "no".into(),
        }]
    );
}

#[cfg(unix)]
fn non_unicode_path() -> PathBuf {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;
    PathBuf::from(OsString::from_vec(vec![
        b'/', b't', b'm', b'p', b'/', 0xff, b'.', b's', b'r', b't',
    ]))
}

#[cfg(windows)]
fn non_unicode_path() -> PathBuf {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    PathBuf::from(OsString::from_wide(&[
        b'C' as u16,
        b':' as u16,
        b'\\' as u16,
        0xD800,
        b'.' as u16,
        b's' as u16,
        b'r' as u16,
        b't' as u16,
    ]))
}

#[test]
fn deferred_local_subtitles_reject_non_unicode_synchronously_and_flush_after_last_reply() {
    let mut machine = PlayerMachine::new(CommandReceipts::new());
    let stream = Arc::new(FakeScopedStream::default());
    let tracks = vec![ScopedAttachment {
        id: "s1".into(),
        url: "http://127.0.0.1:9/s1.vtt".into(),
        label: "Scoped 1".into(),
        lang: None,
        default: true,
        audio: false,
    }];
    let pb = scoped_playback(stream, tracks.clone());
    machine.begin_load(
        5,
        identity("iris-plugin://p/s/5", Kind::Video),
        false,
        OpeningTransport::PluginScoped {
            playback: pb,
            pending_tracks: tracks,
            pending_chapters: None,
        },
        false,
    );
    machine.reduce_event(&SessionEvent::Loaded, EnhancementView::default());
    assert!(machine.source.has_in_flight_scoped_adds());

    // Non-Unicode subtitle paths must fail immediately with NonUnicodePath even while
    // in-flight scoped additions would otherwise defer execution (PR #20 follow-up #4).
    let bad_err = machine
        .queue_or_emit_local_subtitle(&non_unicode_path(), SubtitleSlot::Primary, false, false)
        .unwrap_err();
    assert_eq!(
        bad_err.downcast_ref::<PlayerActionError>(),
        Some(&PlayerActionError::NonUnicodePath)
    );
    assert!(!machine.source.has_deferred_local_subs());

    // Valid UTF-8 path defers while receipt 1 is in flight.
    let deferred = machine
        .queue_or_emit_local_subtitle(
            Path::new("/subs/user.srt"),
            SubtitleSlot::Primary,
            false,
            false,
        )
        .unwrap();
    assert!(deferred.is_empty());
    assert!(machine.source.has_deferred_local_subs());

    // Unrelated receipt 999 does not flush.
    let (unrelated_ops, _) = machine.reduce_event(
        &SessionEvent::CommandReply { id: 999, error: 0 },
        EnhancementView::default(),
    );
    assert!(unrelated_ops.is_empty());
    assert!(machine.source.has_deferred_local_subs());

    // Completing receipt 1 flushes deferred_local_subs and restores scoped attachment policy.
    let (flush_ops, _) = machine.reduce_event(
        &SessionEvent::CommandReply { id: 1, error: 0 },
        EnhancementView::default(),
    );
    assert!(!machine.source.has_deferred_local_subs());
    assert_eq!(
        flush_ops,
        vec![
            MpvOp::DisableHlsPolicy,
            MpvOp::AddLocalSubtitle {
                path: "/subs/user.srt".into(),
                mode: "select"
            },
            MpvOp::RestoreAttachmentPolicy,
        ]
    );
    push_external_sub_track(&mut machine, 7, "/subs/user.srt", true);
    assert_eq!(
        machine.resolve_pending_external_subtitles(),
        vec![
            MpvOp::cmd_async(&["set", "sid", "7"]),
            MpvOp::cmd_async(&["set", "sub-visibility", "yes"]),
        ]
    );
}

#[test]
fn ab_loop_failure_snapshot_and_event_batch_coalescing_preserve_invariants() {
    let mut machine = PlayerMachine::new(CommandReceipts::new());
    machine.user_hwdec = Hwdec::AutoSafe;
    machine.on_eof = OnEof::Loop;
    assert_eq!(machine.loop_value(false), "inf");
    assert_eq!(machine.loop_value(true), "no");

    // Unloaded A-B loop is rejected with InvalidAbRange.
    let err = machine
        .reduce_pure_command(&Command::SetAbLoop {
            start: 1.0,
            end: 5.0,
        })
        .unwrap()
        .unwrap_err();
    assert_eq!(
        err.downcast_ref::<PlayerActionError>(),
        Some(&PlayerActionError::InvalidAbRange)
    );

    let stream = Arc::new(FakeScopedStream::default());
    let pb = scoped_playback(stream, Vec::new());
    machine.begin_load(
        9,
        identity("iris-plugin://p/s/9", Kind::Video),
        false,
        OpeningTransport::PluginScoped {
            playback: pb,
            pending_tracks: Vec::new(),
            pending_chapters: None,
        },
        false,
    );
    machine.reduce_event(&SessionEvent::Loaded, EnhancementView::default());
    machine.reduce_event(&SessionEvent::Duration(10.0), EnhancementView::default());

    let ab_ops = machine
        .reduce_pure_command(&Command::SetAbLoop {
            start: 2.0,
            end: 6.0,
        })
        .unwrap()
        .unwrap();
    assert_eq!(ab_ops.len(), 4);
    assert!(matches!(
        &machine.source,
        MediaSourceState::Loaded {
            transport: LoadedTransport::PluginScoped { .. },
            ..
        }
    ));

    // Refresh ops clear dirty flags atomically.
    let refresh = machine.take_deferred_refresh_ops();
    assert_eq!(
        refresh,
        vec![
            MpvOp::RefreshTracks,
            MpvOp::RefreshChapters,
            MpvOp::RefreshTags
        ]
    );
    assert!(machine.take_deferred_refresh_ops().is_empty());

    // Error event directly transitions PlayerMachine into Failed and emits LogError.
    let (err_ops, _) = machine.reduce_event(&SessionEvent::Error(-13), EnhancementView::default());
    assert_eq!(err_ops, vec![MpvOp::LogError(-13)]);
    assert!(!machine.is_loaded());
    assert!(matches!(
        &machine.source,
        MediaSourceState::Failed {
            transport: FailedTransport::PluginScoped { .. },
            ..
        }
    ));

    // VolumeBy updates volume optimistically and unmutes asynchronously without blocking mpv IPC.
    machine.state.volume = 50.0;
    machine.state.muted = true;
    let vol_ops = machine
        .reduce_pure_command(&Command::VolumeBy(15.0))
        .unwrap()
        .unwrap();
    assert_eq!(machine.state.volume, 65.0);
    assert!(!machine.state.muted);
    assert_eq!(
        vol_ops,
        vec![
            MpvOp::cmd_async(&["set", "mute", "no"]),
            MpvOp::SetPropertyF64Async {
                name: "volume".into(),
                value: crate::player::ui_volume_to_mpv(65.0),
            },
        ]
    );
    let vol_ops_2 = machine
        .reduce_pure_command(&Command::VolumeBy(50.0))
        .unwrap()
        .unwrap();
    assert_eq!(machine.state.volume, 100.0);
    assert_eq!(
        vol_ops_2,
        vec![MpvOp::SetPropertyF64Async {
            name: "volume".into(),
            value: 100.0,
        }]
    );
    assert!(
        machine
            .reduce_pure_command(&Command::VolumeBy(f64::NAN))
            .unwrap()
            .unwrap()
            .is_empty()
    );

    // Coalescing collapses intermediate Position updates within a segment while keeping Seek barrier order.
    let coalesced = coalesce_updates(vec![
        SessionUpdate {
            playlist_entry_id: Some(9),
            event: SessionEvent::Position(1.0),
        },
        SessionUpdate {
            playlist_entry_id: Some(9),
            event: SessionEvent::Duration(10.0),
        },
        SessionUpdate {
            playlist_entry_id: Some(9),
            event: SessionEvent::Position(1.2),
        },
        SessionUpdate {
            playlist_entry_id: Some(9),
            event: SessionEvent::Seek,
        },
        SessionUpdate {
            playlist_entry_id: Some(9),
            event: SessionEvent::Position(5.0),
        },
        SessionUpdate {
            playlist_entry_id: Some(9),
            event: SessionEvent::Position(5.1),
        },
    ]);
    assert_eq!(coalesced.len(), 4);
    assert!(matches!(coalesced[0].event, SessionEvent::Duration(10.0)));
    assert!(matches!(coalesced[1].event, SessionEvent::Position(1.2)));
    assert!(matches!(coalesced[2].event, SessionEvent::Seek));
    assert!(matches!(coalesced[3].event, SessionEvent::Position(5.1)));
}

#[test]
fn dual_subtitles_audio_delay_sub_pos_volume_boost_and_pitch_correction_reduce_cleanly() {
    let mut machine = PlayerMachine::new(CommandReceipts::new());

    // 1. Secondary subtitles select, clear, toggle, and backend events.
    let ops = machine
        .reduce_pure_command(&Command::SelectSecondarySubtitle(Some(3)))
        .unwrap()
        .unwrap();
    assert_eq!(machine.state.secondary_sub, "3");
    assert!(machine.state.secondary_subs_visible);
    assert_eq!(
        ops,
        vec![
            MpvOp::cmd_async(&["set", "secondary-sid", "3"]),
            MpvOp::cmd_async(&["set", "secondary-sub-visibility", "yes"]),
        ]
    );
    let toggle_ops = machine
        .reduce_pure_command(&Command::ToggleSecondarySubtitles)
        .unwrap()
        .unwrap();
    assert!(!machine.state.secondary_subs_visible);
    assert_eq!(
        toggle_ops,
        vec![MpvOp::cmd_async(&["set", "secondary-sub-visibility", "no"])]
    );
    machine.reduce_event(
        &SessionEvent::SecondarySubtitles(false),
        EnhancementView::default(),
    );
    assert!(!machine.state.secondary_subs_visible);
    machine.reduce_event(
        &SessionEvent::SecondarySubtitleTrack("no".into()),
        EnhancementView::default(),
    );
    assert!(machine.state.secondary_sub.is_empty());

    let clear_ops = machine
        .reduce_pure_command(&Command::SelectSecondarySubtitle(None))
        .unwrap()
        .unwrap();
    assert_eq!(
        clear_ops,
        vec![MpvOp::cmd_async(&["set", "secondary-sid", "no"])]
    );

    // 2. Audio delay rounding, clamping [-10, 10], and NaN handling.
    let ad_ops = machine
        .reduce_pure_command(&Command::AudioDelayBy(0.05))
        .unwrap()
        .unwrap();
    assert_eq!(machine.state.audio_delay, 0.05);
    assert_eq!(
        ad_ops,
        vec![MpvOp::SetPropertyF64Async {
            name: "audio-delay".into(),
            value: 0.05,
        }]
    );
    let ad_clamp = machine
        .reduce_pure_command(&Command::SetAudioDelay(25.0))
        .unwrap()
        .unwrap();
    assert_eq!(machine.state.audio_delay, 10.0);
    assert_eq!(
        ad_clamp,
        vec![MpvOp::SetPropertyF64Async {
            name: "audio-delay".into(),
            value: 10.0,
        }]
    );
    assert!(
        machine
            .reduce_pure_command(&Command::AudioDelayBy(f64::NAN))
            .unwrap()
            .unwrap()
            .is_empty()
    );

    // 3. Sub-pos clamping [0, 150], matching mpv's lower-letterbox range.
    let sp_ops = machine
        .reduce_pure_command(&Command::SetSubPos(140))
        .unwrap()
        .unwrap();
    assert_eq!(machine.state.sub_pos, 140);
    assert_eq!(sp_ops, vec![MpvOp::cmd_async(&["set", "sub-pos", "140"])]);
    let sp_ops_2 = machine
        .reduce_pure_command(&Command::SetSubPos(-5))
        .unwrap()
        .unwrap();
    assert_eq!(machine.state.sub_pos, 0);
    assert_eq!(sp_ops_2, vec![MpvOp::cmd_async(&["set", "sub-pos", "0"])]);

    // 3b. Secondary position keeps its own clamp and targets `secondary-sub-pos`.
    let ssp_ops = machine
        .reduce_pure_command(&Command::SetSecondarySubPos(25))
        .unwrap()
        .unwrap();
    assert_eq!(machine.state.secondary_sub_pos, 25);
    assert_eq!(
        ssp_ops,
        vec![MpvOp::cmd_async(&["set", "secondary-sub-pos", "25"])]
    );
    let ssp_ops_2 = machine
        .reduce_pure_command(&Command::SetSecondarySubPos(999))
        .unwrap()
        .unwrap();
    assert_eq!(machine.state.secondary_sub_pos, 150);
    assert_eq!(
        ssp_ops_2,
        vec![MpvOp::cmd_async(&["set", "secondary-sub-pos", "150"])]
    );

    // 4. Softvol volume boost expands max_volume to 200% and clamps back to 100% on disable.
    let boost_on = machine
        .reduce_pure_command(&Command::SetVolumeBoost(true))
        .unwrap()
        .unwrap();
    assert_eq!(machine.state.max_volume, crate::settings::BOOST_MAX_VOLUME);
    assert_eq!(
        boost_on,
        vec![MpvOp::cmd_async(&["set", "volume-max", "200"])]
    );
    machine.state.volume = 100.0;
    let boosted_vol = machine
        .reduce_pure_command(&Command::VolumeBy(85.0))
        .unwrap()
        .unwrap();
    assert_eq!(machine.state.volume, 185.0);
    assert_eq!(
        boosted_vol,
        vec![MpvOp::SetPropertyF64Async {
            name: "volume".into(),
            value: 185.0,
        }]
    );
    let clamped_boost = machine
        .reduce_pure_command(&Command::SetVolume(260.0))
        .unwrap()
        .unwrap();
    assert_eq!(machine.state.volume, 200.0);
    assert_eq!(
        clamped_boost,
        vec![MpvOp::SetPropertyF64Async {
            name: "volume".into(),
            value: 200.0,
        }]
    );
    // Resetting to 100% while muted and boosted clears mute and restores 100% cleanly.
    machine.state.muted = true;
    let reset_from_boost_muted = machine
        .reduce_pure_command(&Command::SetVolume(100.0))
        .unwrap()
        .unwrap();
    assert_eq!(machine.state.volume, 100.0);
    assert!(!machine.state.muted);
    assert_eq!(
        reset_from_boost_muted,
        vec![
            MpvOp::cmd_async(&["set", "mute", "no"]),
            MpvOp::SetPropertyF64Async {
                name: "volume".into(),
                value: 100.0,
            },
        ]
    );
    // Re-boost above 100% before disabling so disable clamps back down to 100%.
    machine.state.volume = 185.0;
    let boost_off = machine
        .reduce_pure_command(&Command::SetVolumeBoost(false))
        .unwrap()
        .unwrap();
    assert_eq!(machine.state.max_volume, 100.0);
    assert_eq!(machine.state.volume, 100.0);
    assert_eq!(
        boost_off,
        vec![
            MpvOp::cmd_async(&["set", "volume-max", "100"]),
            MpvOp::SetPropertyF64Async {
                name: "volume".into(),
                value: 100.0,
            },
        ]
    );

    // 5. Audio pitch correction toggle.
    let pitch_off = machine
        .reduce_pure_command(&Command::SetAudioPitchCorrection(false))
        .unwrap()
        .unwrap();
    assert_eq!(
        pitch_off,
        vec![MpvOp::cmd_async(&["set", "audio-pitch-correction", "no"])]
    );

    // 6. New load resets per-file audio_delay and secondary_sub while keeping
    // the session-wide video EQ tuple for restoration after mpv's loadfile.
    machine.state.eq_brightness = 12;
    machine.state.eq_contrast = -8;
    machine.state.eq_saturation = 25;
    machine.state.eq_gamma = -4;
    machine.state.secondary_sub = "2".into();
    machine.state.audio_delay = 0.5;
    machine.begin_load(
        1,
        identity("file:///next.mkv", Kind::Video),
        false,
        OpeningTransport::Local,
        false,
    );
    assert!(machine.state.secondary_sub.is_empty());
    assert_eq!(machine.state.audio_delay, 0.0);
    assert_eq!(
        (
            machine.state.eq_brightness,
            machine.state.eq_contrast,
            machine.state.eq_saturation,
            machine.state.eq_gamma,
        ),
        (12, -8, 25, -4)
    );
}

#[test]
fn pro_sub_style_deinterlace_audio_processing_and_video_eq_profiles_reduce_safely() {
    let mut machine = PlayerMachine::new(CommandReceipts::new());

    // 1. Deinterlace uses mpv's native property (never mutates vf / monitor_lut).
    for (mode, expected) in [
        (DeinterlaceMode::Auto, "auto"),
        (DeinterlaceMode::Yes, "yes"),
        (DeinterlaceMode::No, "no"),
    ] {
        let ops = machine
            .reduce_pure_command(&Command::SetDeinterlace(mode))
            .unwrap()
            .unwrap();
        assert_eq!(machine.state.deinterlace, mode);
        assert_eq!(
            ops,
            vec![MpvOp::cmd_async(&["set", "deinterlace", expected])]
        );
    }

    // 2. Audio channels downmix policy.
    for (mode, expected) in [
        (AudioChannelsMode::AutoSafe, "auto-safe"),
        (AudioChannelsMode::Stereo, "stereo"),
        (AudioChannelsMode::Mono, "mono"),
    ] {
        let ops = machine
            .reduce_pure_command(&Command::SetAudioChannels(mode))
            .unwrap()
            .unwrap();
        assert_eq!(machine.state.audio_channels, mode);
        assert_eq!(
            ops,
            vec![MpvOp::cmd_async(&["set", "audio-channels", expected])]
        );
    }

    // 3. Static lavfi audio EQ presets (zero runtime string interpolation).
    for preset in AudioEqPreset::ALL {
        let ops = machine
            .reduce_pure_command(&Command::SetAudioEqPreset(preset))
            .unwrap()
            .unwrap();
        assert_eq!(machine.state.audio_eq_preset, preset);
        assert_eq!(ops, vec![MpvOp::cmd_async(&["set", "af", preset.mpv_af()])]);
    }

    // 4. Video EQ one-click profiles update all 4 channels and emit 4 async property writes.
    for profile in VideoEqProfile::ALL {
        let (b, c, s, g) = profile.eq_values();
        let ops = machine
            .reduce_pure_command(&Command::ApplyVideoEqProfile(profile))
            .unwrap()
            .unwrap();
        assert_eq!(
            (
                machine.state.eq_brightness,
                machine.state.eq_contrast,
                machine.state.eq_saturation,
                machine.state.eq_gamma,
            ),
            (b, c, s, g)
        );
        assert_eq!(
            ops,
            vec![
                MpvOp::SetPropertyF64Async {
                    name: "brightness".into(),
                    value: b as f64,
                },
                MpvOp::SetPropertyF64Async {
                    name: "contrast".into(),
                    value: c as f64,
                },
                MpvOp::SetPropertyF64Async {
                    name: "saturation".into(),
                    value: s as f64,
                },
                MpvOp::SetPropertyF64Async {
                    name: "gamma".into(),
                    value: g as f64,
                },
            ]
        );
    }

    // 5. Subtitle styling sanitizes font (control + bidi), clamps numeric bounds, maps opacity to #AARRGGBB.
    let sub_ops = machine
        .reduce_pure_command(&Command::SetSubStyle {
            font: "  Noto\u{202E}Sans\n\0SC  ".into(),
            border_size: 99.0,
            shadow_offset: -5.0,
            back_opacity: 50,
            ass_override: AssOverride::Force,
        })
        .unwrap()
        .unwrap();
    assert_eq!(
        sub_ops,
        vec![
            MpvOp::cmd_async(&["set", "sub-font", "NotoSansSC"]),
            MpvOp::SetPropertyF64Async {
                name: "sub-border-size".into(),
                value: MAX_SUB_BORDER_SIZE,
            },
            MpvOp::SetPropertyF64Async {
                name: "sub-shadow-offset".into(),
                value: MIN_SUB_SHADOW_OFFSET,
            },
            MpvOp::cmd_async(&["set", "sub-back-color", "#80000000"]),
            MpvOp::cmd_async(&["set", "sub-ass-override", "force"]),
            MpvOp::cmd_async(&["set", "secondary-sub-ass-override", "force"]),
        ]
    );

    // Empty font falls back to mpv's built-in "sans-serif"; NaN falls back to defaults.
    let fallback_ops = machine
        .reduce_pure_command(&Command::SetSubStyle {
            font: "  \u{202E}\n\t  ".into(),
            border_size: f64::NAN,
            shadow_offset: f64::INFINITY,
            back_opacity: 200,
            ass_override: AssOverride::Strip,
        })
        .unwrap()
        .unwrap();
    assert_eq!(
        fallback_ops,
        vec![
            MpvOp::cmd_async(&["set", "sub-font", "sans-serif"]),
            MpvOp::SetPropertyF64Async {
                name: "sub-border-size".into(),
                value: DEFAULT_SUB_BORDER_SIZE,
            },
            MpvOp::SetPropertyF64Async {
                name: "sub-shadow-offset".into(),
                value: DEFAULT_SUB_SHADOW_OFFSET,
            },
            MpvOp::cmd_async(&["set", "sub-back-color", "#FF000000"]),
            MpvOp::cmd_async(&["set", "sub-ass-override", "strip"]),
            MpvOp::cmd_async(&["set", "secondary-sub-ass-override", "strip"]),
        ]
    );
    let original_ass_ops = machine
        .reduce_pure_command(&Command::SetSubStyle {
            font: "sans-serif".into(),
            border_size: DEFAULT_SUB_BORDER_SIZE,
            shadow_offset: DEFAULT_SUB_SHADOW_OFFSET,
            back_opacity: 0,
            ass_override: AssOverride::No,
        })
        .unwrap()
        .unwrap();
    assert!(
        original_ass_ops.contains(&MpvOp::cmd_async(&["set", "sub-ass-override", "no"]))
            && original_ass_ops.contains(&MpvOp::cmd_async(&[
                "set",
                "secondary-sub-ass-override",
                "scale",
            ]))
    );
    assert_eq!(MIN_SUB_BORDER_SIZE, 0.0);
    assert_eq!(MAX_SUB_SHADOW_OFFSET, 4.0);
}

#[test]
fn direct_remote_live_derivation_and_optimistic_volume_sub_delay_seek_reduce_cleanly() {
    let mut machine = PlayerMachine::new(CommandReceipts::new());
    machine.on_eof = OnEof::Loop;

    let make_direct = |kind: Kind, is_live: bool| {
        let url = url::Url::parse("https://example.invalid/live/index.m3u8").unwrap();
        let relay =
            PlaybackRelay::start_with_budget(url, BTreeMap::new(), &RelayWorkerBudget::default())
                .unwrap();
        let req = RemoteMediaRequest {
            uri: MediaUri::HttpUrl("https://example.invalid/live/index.m3u8".into()),
            title: "index.m3u8".into(),
            playback_url: "https://example.invalid/live/index.m3u8".into(),
            headers: BTreeMap::new(),
            kind,
            is_live,
            photo: None,
            subtitles: Vec::new(),
        };
        OpeningTransport::DirectRemote {
            relay,
            last_remote: Box::new(req),
            pending_subs: Vec::new(),
        }
    };

    // 1. DirectRemote stream starting with is_live=false transitions to live when unseekable with no duration.
    machine.begin_load(
        1,
        identity("https://example.invalid/live/index.m3u8", Kind::Video),
        false,
        make_direct(Kind::Video, false),
        false,
    );
    machine.reduce_event(&SessionEvent::Loaded, EnhancementView::default());
    let (live_ops, _) =
        machine.reduce_event(&SessionEvent::Seekable(false), EnhancementView::default());
    assert!(machine.state.is_live);
    assert_eq!(
        live_ops,
        vec![MpvOp::cmd_async(&["set", "loop-file", "no"])]
    );

    // Receiving finite duration clears is_live and restores OnEof::Loop.
    let (vod_ops, _) =
        machine.reduce_event(&SessionEvent::Duration(180.0), EnhancementView::default());
    assert!(!machine.state.is_live);
    assert_eq!(
        vod_ops,
        vec![MpvOp::cmd_async(&["set", "loop-file", "inf"])]
    );

    // 2. DirectRemote photo stays non-live even when unseekable with 0 duration.
    machine.begin_load(
        2,
        identity("https://example.invalid/pic.jpg", Kind::Photo),
        false,
        make_direct(Kind::Photo, false),
        false,
    );
    machine.reduce_event(&SessionEvent::Loaded, EnhancementView::default());
    machine.reduce_event(&SessionEvent::Seekable(false), EnhancementView::default());
    assert!(!machine.state.is_live);

    // 3. PluginScoped stream preserves explicit plugin-declared is_live even when seekable (DVR).
    let stream = Arc::new(FakeScopedStream::default());
    let pb = Arc::new(ScopedPlayback {
        url: "http://127.0.0.1:9/live.m3u8".into(),
        profile: None,
        kind: Kind::Video,
        title: "Plugin Live".into(),
        is_live: true,
        photo: None,
        attachments: Vec::new(),
        chapters: None,
        stream,
    });
    machine.begin_load(
        3,
        identity("iris-plugin://p/s/live", Kind::Video),
        true,
        OpeningTransport::PluginScoped {
            playback: pb,
            pending_tracks: Vec::new(),
            pending_chapters: None,
        },
        false,
    );
    machine.reduce_event(&SessionEvent::Loaded, EnhancementView::default());
    machine.reduce_event(&SessionEvent::Duration(30.0), EnhancementView::default());
    machine.reduce_event(&SessionEvent::Seekable(true), EnhancementView::default());
    assert!(machine.state.is_live);

    // 4. Command::SetVolume synchronously updates volume and clears mute.
    machine.state.muted = true;
    machine.state.volume = 0.0;
    let set_vol_ops = machine
        .reduce_pure_command(&Command::SetVolume(42.5))
        .unwrap()
        .unwrap();
    assert_eq!(machine.state.volume, 42.5);
    assert!(!machine.state.muted);
    assert_eq!(
        set_vol_ops,
        vec![
            MpvOp::cmd_async(&["set", "mute", "no"]),
            MpvOp::SetPropertyF64Async {
                name: "volume".into(),
                value: crate::player::ui_volume_to_mpv(42.5),
            },
        ]
    );
    // 4a. Volume curve maps 0..=100% linearly in amplitude (20% -> ~58.48 mpv volume -> -14 dB)
    //     and round-trips mpv property echoes back to UI volume without drift (#314).
    let mpv_20 = crate::player::ui_volume_to_mpv(20.0);
    assert!((mpv_20 - 58.480_354_764).abs() < 1e-6);
    assert!(((mpv_20 / 100.0).powi(3) - 0.20).abs() < 1e-12);
    assert_eq!(crate::player::mpv_volume_to_ui(mpv_20), 20.0);
    assert_eq!(crate::player::ui_volume_to_mpv(0.0), 0.0);
    assert_eq!(crate::player::mpv_volume_to_ui(0.0), 0.0);
    assert_eq!(crate::player::ui_volume_to_mpv(100.0), 100.0);
    assert_eq!(crate::player::mpv_volume_to_ui(100.0), 100.0);
    assert_eq!(crate::player::ui_volume_to_mpv(200.0), 200.0);
    assert_eq!(crate::player::mpv_volume_to_ui(200.0), 200.0);
    let _ = machine.reduce_event(
        &SessionEvent::Volume(crate::player::mpv_volume_to_ui(mpv_20)),
        EnhancementView::default(),
    );
    assert_eq!(machine.state.volume, 20.0);
    assert!(
        machine
            .reduce_pure_command(&Command::SetVolume(f64::NAN))
            .unwrap()
            .unwrap()
            .is_empty()
    );

    // A failed submission never exposes the requested speed to persistence.
    let before = machine.state.speed;
    for (speed, ops) in [
        (1.01, vec![MpvOp::SetSpeed(1.01)]),
        (9.5, vec![MpvOp::SetSpeed(4.0)]),
        (f64::NAN, vec![]),
    ] {
        assert_eq!(
            machine
                .reduce_pure_command(&Command::SetSpeed(speed))
                .unwrap()
                .unwrap(),
            ops
        );
        assert_eq!(machine.state.speed, before);
    }

    let audio_device = machine
        .reduce_pure_command(&Command::SetAudioDevice("BuiltIn\u{202e}Speaker".into()))
        .unwrap()
        .unwrap();
    assert_eq!(machine.state.audio_device, "auto");
    assert_eq!(
        audio_device,
        vec![MpvOp::cmd_async(&["set", "audio-device", "auto"])]
    );

    // 5. Command::SubDelayBy & SetSubDelay synchronously update, clamp [-60, 60], and reject NaN.
    let sub_ops_1 = machine
        .reduce_pure_command(&Command::SubDelayBy(0.1))
        .unwrap()
        .unwrap();
    let sub_ops_2 = machine
        .reduce_pure_command(&Command::SubDelayBy(0.1))
        .unwrap()
        .unwrap();
    assert_eq!(machine.state.sub_delay, 0.2);
    assert_eq!(
        sub_ops_1,
        vec![
            MpvOp::SetPropertyF64Async {
                name: "sub-delay".into(),
                value: 0.1,
            },
            MpvOp::SetPropertyF64Async {
                name: "secondary-sub-delay".into(),
                value: 0.1,
            },
        ]
    );
    assert_eq!(
        sub_ops_2,
        vec![
            MpvOp::SetPropertyF64Async {
                name: "sub-delay".into(),
                value: 0.2,
            },
            MpvOp::SetPropertyF64Async {
                name: "secondary-sub-delay".into(),
                value: 0.2,
            },
        ]
    );
    let _ = machine
        .reduce_pure_command(&Command::SetSubDelay(99.0))
        .unwrap()
        .unwrap();
    assert_eq!(machine.state.sub_delay, 60.0);
    assert!(
        machine
            .reduce_pure_command(&Command::SubDelayBy(f64::NAN))
            .unwrap()
            .unwrap()
            .is_empty()
    );

    // 6. Command::SeekRelative optimistically clamps time_pos on loaded VOD, skips live/NaN.
    machine.begin_load(
        4,
        identity("file:///vod.mp4", Kind::Video),
        false,
        OpeningTransport::Local,
        false,
    );
    machine.reduce_event(&SessionEvent::Loaded, EnhancementView::default());
    machine.reduce_event(&SessionEvent::Duration(30.0), EnhancementView::default());
    machine.reduce_event(&SessionEvent::Position(20.0), EnhancementView::default());
    let _ = machine
        .reduce_pure_command(&Command::SeekRelative(5.0))
        .unwrap()
        .unwrap();
    let _ = machine
        .reduce_pure_command(&Command::SeekRelative(10.0))
        .unwrap()
        .unwrap();
    assert_eq!(machine.state.time_pos, 30.0);
    let _ = machine
        .reduce_pure_command(&Command::SeekRelative(-50.0))
        .unwrap()
        .unwrap();
    assert_eq!(machine.state.time_pos, 0.0);
    assert!(
        machine
            .reduce_pure_command(&Command::SeekRelative(f64::NAN))
            .unwrap()
            .unwrap()
            .is_empty()
    );

    machine.state.duration = 0.;
    machine.state.time_pos = f64::MAX;
    assert!(
        machine
            .reduce_pure_command(&Command::SeekRelative(1e308))
            .unwrap()
            .unwrap()
            .is_empty()
    );
    assert_eq!(machine.state.time_pos, f64::MAX);

    // 7. MediaSourceState::is_failed() reflects Failed transition and clears on Idle.
    assert!(!machine.source.is_failed());
    machine.reduce_event(&SessionEvent::Error(-13), EnhancementView::default());
    assert!(machine.source.is_failed());
    machine.transition_to_idle(false);
    assert!(!machine.source.is_failed());
}

#[test]
fn scoped_pending_chapters_promote_on_loaded_enforce_cap_and_survive_opening_error() {
    use crate::player::model::Chapter;

    let mut machine = PlayerMachine::new(CommandReceipts::new());
    let stream = Arc::new(FakeScopedStream::default());
    let chapters = vec![
        Chapter {
            title: "Intro".into(),
            time: 0.0,
        },
        Chapter {
            title: "Main".into(),
            time: 30.0,
        },
    ];
    let pb = scoped_playback(stream, Vec::new());
    machine.begin_load(
        20,
        identity("iris-plugin://p/s/ch", Kind::Video),
        false,
        OpeningTransport::PluginScoped {
            playback: pb.clone(),
            pending_tracks: Vec::new(),
            pending_chapters: Some(("inst-a".into(), chapters.clone())),
        },
        false,
    );
    assert!(!machine.is_loaded());
    assert!(machine.state.chapters.is_empty());

    let (ops, _) = machine.reduce_event(&SessionEvent::Loaded, EnhancementView::default());
    assert!(machine.is_loaded());
    assert_eq!(machine.state.chapters, chapters);
    assert_eq!(machine.state.current_chapter, 0);
    assert!(ops.contains(&MpvOp::InstallTimelineOwner("inst-a".into())));
    // Initial deferred refresh skips RefreshChapters so native chapter-list cannot clobber them.
    let refresh = machine.take_deferred_refresh_ops();
    assert_eq!(refresh, vec![MpvOp::RefreshTracks, MpvOp::RefreshTags]);

    // Opening-state Error preserves pending_chapters inside FailedEnhancements.timeline.
    machine.begin_load(
        21,
        identity("iris-plugin://p/s/ch2", Kind::Video),
        false,
        OpeningTransport::PluginScoped {
            playback: pb.clone(),
            pending_tracks: Vec::new(),
            pending_chapters: Some(("inst-b".into(), chapters.clone())),
        },
        false,
    );
    machine.reduce_event(&SessionEvent::Error(-13), EnhancementView::default());
    machine.restore_failed_enhancements(Default::default());
    assert!(matches!(
        &machine.source,
        MediaSourceState::Failed { enhancements, .. }
            if enhancements.timeline.as_ref().is_some_and(|(o, c)| o == "inst-b" && c.len() == 2)
    ));

    // >1000 chapters are ignored defensively even if passed directly to PlayerMachine.
    let too_many: Vec<Chapter> = (0..1001)
        .map(|i| Chapter {
            title: format!("Ch {i}"),
            time: i as f64,
        })
        .collect();
    machine.begin_load(
        22,
        identity("iris-plugin://p/s/ch3", Kind::Video),
        false,
        OpeningTransport::PluginScoped {
            playback: pb,
            pending_tracks: Vec::new(),
            pending_chapters: Some(("inst-c".into(), too_many)),
        },
        false,
    );
    let (ops_over, _) = machine.reduce_event(&SessionEvent::Loaded, EnhancementView::default());
    assert!(machine.state.chapters.is_empty());
    assert!(
        !ops_over
            .iter()
            .any(|op| matches!(op, MpvOp::InstallTimelineOwner(_)))
    );
}

#[test]
fn backend_property_events_keep_numeric_state_finite_and_bounded() {
    let mut machine = PlayerMachine::new(CommandReceipts::new());
    machine.state.volume = 42.0;
    machine.state.max_volume = crate::settings::BOOST_MAX_VOLUME;
    machine.state.speed = 1.0;
    machine.state.video_size = (640, 360);
    machine.state.sub_delay = 2.0;
    machine.state.audio_delay = 1.0;

    machine.reduce_event(&SessionEvent::Duration(-5.0), EnhancementView::default());
    assert_eq!(machine.state.duration, 0.0);
    machine.reduce_event(&SessionEvent::Volume(f64::NAN), EnhancementView::default());
    assert_eq!(machine.state.volume, 42.0);
    machine.reduce_event(&SessionEvent::Volume(999.0), EnhancementView::default());
    assert_eq!(machine.state.volume, crate::settings::BOOST_MAX_VOLUME);
    machine.reduce_event(
        &SessionEvent::Speed(f64::INFINITY),
        EnhancementView::default(),
    );
    assert_eq!(machine.state.speed, 1.0);
    machine.reduce_event(&SessionEvent::Speed(-1.0), EnhancementView::default());
    assert_eq!(machine.state.speed, 0.25);
    machine.reduce_event(&SessionEvent::Speed(99.0), EnhancementView::default());
    assert_eq!(machine.state.speed, 4.0);
    machine.reduce_event(&SessionEvent::Width(-1), EnhancementView::default());
    machine.reduce_event(&SessionEvent::Height(0), EnhancementView::default());
    assert_eq!(machine.state.video_size, (640, 360));
    machine.reduce_event(&SessionEvent::SubDelay(999.0), EnhancementView::default());
    machine.reduce_event(
        &SessionEvent::AudioDelay(-999.0),
        EnhancementView::default(),
    );
    assert_eq!(machine.state.sub_delay, 60.0);
    assert_eq!(machine.state.audio_delay, -10.0);
    machine.reduce_event(&SessionEvent::Chapter(-99), EnhancementView::default());
    assert_eq!(machine.state.current_chapter, -1);
}

#[test]
fn timeline_seeks_compose_with_relative_keys_once_duration_is_known() {
    let mut machine = PlayerMachine::new(CommandReceipts::new());
    machine.begin_load(
        1,
        identity("file:///seek.mp4", Kind::Video),
        false,
        OpeningTransport::Local,
        false,
    );
    let _ = machine.promote_opening_to_loaded();
    for (duration, live, cmd, value, flags) in [
        (
            16.,
            false,
            Command::SeekPercent(78.125),
            "12.5",
            "absolute+exact",
        ),
        (
            16.,
            false,
            Command::SeekPercentFast(50.),
            "8",
            "absolute+keyframes",
        ),
        (16., false, Command::SeekPercent(-2.), "0", "absolute+exact"),
        (
            16.,
            false,
            Command::SeekPercent(110.),
            "16",
            "absolute+exact",
        ),
        (
            0.,
            false,
            Command::SeekPercent(50.),
            "50",
            "absolute-percent+exact",
        ),
        (
            16.,
            true,
            Command::SeekPercentFast(50.),
            "50",
            "absolute-percent+keyframes",
        ),
        (
            f64::INFINITY,
            false,
            Command::SeekPercent(50.),
            "50",
            "absolute-percent+exact",
        ),
    ] {
        machine.state.duration = duration;
        machine.state.is_live = live;
        assert_eq!(
            machine.reduce_pure_command(&cmd).unwrap().unwrap(),
            vec![MpvOp::cmd_async(&["seek", value, flags])]
        );
    }
}

#[test]
fn non_finite_seek_commands_are_ignored_without_reaching_mpv() {
    let mut machine = PlayerMachine::new(CommandReceipts::new());
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        for cmd in [
            Command::SeekRelative(bad),
            Command::SeekAbsolute(bad),
            Command::SeekPercent(bad),
            Command::SeekPercentFast(bad),
        ] {
            let ops = machine.reduce_pure_command(&cmd).unwrap().unwrap();
            assert!(
                ops.is_empty(),
                "non-finite seek ({bad}) must produce zero mpv ops"
            );
        }
    }
}

#[test]
fn coalesce_updates_preserves_order_barriers_and_distinct_entry_ids() {
    use super::super::model::SessionUpdate;
    use super::coalesce_updates;

    let batch = vec![
        SessionUpdate {
            playlist_entry_id: Some(1),
            event: SessionEvent::Position(1.0),
        },
        SessionUpdate {
            playlist_entry_id: Some(2),
            event: SessionEvent::Position(10.0),
        },
        SessionUpdate {
            playlist_entry_id: Some(1),
            event: SessionEvent::Volume(50.0),
        },
        SessionUpdate {
            playlist_entry_id: Some(1),
            event: SessionEvent::Position(2.0),
        },
        // Barrier: never coalesce across Paused
        SessionUpdate {
            playlist_entry_id: Some(1),
            event: SessionEvent::Paused(true),
        },
        SessionUpdate {
            playlist_entry_id: Some(1),
            event: SessionEvent::Position(3.0),
        },
        SessionUpdate {
            playlist_entry_id: Some(1),
            event: SessionEvent::Position(4.0),
        },
    ];
    let out = coalesce_updates(batch);
    assert_eq!(out.len(), 5);
    assert_eq!(out[0].playlist_entry_id, Some(2));
    assert!(matches!(out[0].event, SessionEvent::Position(p) if p == 10.0));
    assert!(matches!(out[1].event, SessionEvent::Volume(v) if v == 50.0));
    assert!(matches!(out[2].event, SessionEvent::Position(p) if p == 2.0));
    assert!(matches!(out[3].event, SessionEvent::Paused(true)));
    assert!(matches!(out[4].event, SessionEvent::Position(p) if p == 4.0));
}

#[test]
fn on_eof_loop_file_property_and_optimistic_set_loop_across_all_five_modes() {
    use crate::settings::OnEof;

    let mut machine = PlayerMachine::new(CommandReceipts::new());
    for mode in OnEof::ALL {
        machine.on_eof = mode;
        assert_eq!(
            machine.loop_value(false),
            if mode == OnEof::Loop { "inf" } else { "no" }
        );
        assert_eq!(machine.loop_value(true), "no");
    }

    // `begin_load` syncs `state.loop_file` from `on_eof` for non-live streams and disables for live.
    machine.on_eof = OnEof::Loop;
    let _ = machine.begin_load(
        1,
        identity("file:///clip.mp4", Kind::Video),
        false,
        OpeningTransport::Local,
        false,
    );
    assert!(machine.state.loop_file);
    let _ = machine.begin_load(
        2,
        identity("https://live.example.com/stream.m3u8", Kind::Video),
        true,
        OpeningTransport::Local,
        false,
    );
    assert!(!machine.state.loop_file);

    // Live streams force `loop-file=no` even if `Command::SetLoop(true)` is issued.
    let live_ops = machine
        .reduce_pure_command(&Command::SetLoop(true))
        .unwrap()
        .unwrap();
    assert!(!machine.state.loop_file);
    assert_eq!(
        live_ops,
        vec![MpvOp::cmd_async(&["set", "loop-file", "no"])]
    );

    // Switching back to a non-live file allows `Command::SetLoop` to update `state.loop_file`
    // optimistically alongside emitting `MpvOp::cmd_async`.
    machine.on_eof = OnEof::Pause;
    let _ = machine.begin_load(
        3,
        identity("file:///clip2.mp4", Kind::Video),
        false,
        OpeningTransport::Local,
        false,
    );
    assert!(!machine.state.loop_file);
    let ops = machine
        .reduce_pure_command(&Command::SetLoop(true))
        .unwrap()
        .unwrap();
    assert!(machine.state.loop_file);
    assert_eq!(ops, vec![MpvOp::cmd_async(&["set", "loop-file", "inf"])]);
    let ops = machine
        .reduce_pure_command(&Command::SetLoop(false))
        .unwrap()
        .unwrap();
    assert!(!machine.state.loop_file);
    assert_eq!(ops, vec![MpvOp::cmd_async(&["set", "loop-file", "no"])]);
}

#[test]
fn promote_opening_to_loaded_is_noop_when_idle_or_failed() {
    let mut machine = PlayerMachine::new(CommandReceipts::new());
    let (idle_ops, idle_reattach) = machine.promote_opening_to_loaded();
    assert!(idle_ops.is_empty());
    assert!(idle_reattach.is_empty());
    assert!(!machine.is_loaded());
    assert!(matches!(machine.source, MediaSourceState::Idle));

    machine.begin_load(
        7,
        identity("file:///broken.mp4", Kind::Video),
        false,
        OpeningTransport::Local,
        false,
    );
    machine.transition_to_failed(Default::default(), 0);
    assert!(machine.source.is_failed());
    assert!(!machine.is_loaded());

    let (failed_ops, failed_reattach) = machine.promote_opening_to_loaded();
    assert!(failed_ops.is_empty());
    assert!(failed_reattach.is_empty());
    assert!(!machine.is_loaded());
    assert!(machine.source.is_failed());
}

#[test]
fn current_sub_text_updates_on_active_entry_and_clears_on_load_stop_and_error() {
    let mut machine = PlayerMachine::new(CommandReceipts::new());
    let deliver = |machine: &mut PlayerMachine, id, event| {
        machine.reduce_update(
            &SessionUpdate {
                playlist_entry_id: id,
                event,
            },
            EnhancementView::default(),
        )
    };

    machine.begin_load(
        10,
        identity("file:///ep01.mkv", Kind::Video),
        false,
        OpeningTransport::Local,
        false,
    );
    let _ = deliver(&mut machine, Some(10), SessionEvent::Loaded);
    assert_eq!(machine.state.current_sub_text, None);

    // Active entry updates current_sub_text; stale entry is ignored.
    let _ = deliver(
        &mut machine,
        Some(10),
        SessionEvent::SubTextChanged(Some("First cue".into())),
    );
    assert_eq!(machine.state.current_sub_text.as_deref(), Some("First cue"));
    assert!(
        deliver(
            &mut machine,
            Some(9),
            SessionEvent::SubTextChanged(Some("Stale cue".into())),
        )
        .is_none()
    );
    assert_eq!(machine.state.current_sub_text.as_deref(), Some("First cue"));
    let _ = deliver(
        &mut machine,
        Some(10),
        SessionEvent::SecondarySubTextChanged(Some("Translation".into())),
    );
    assert_eq!(
        machine.state.secondary_sub_text.as_deref(),
        Some("Translation")
    );

    // Loading new media clears both texts immediately.
    machine.begin_load(
        11,
        identity("file:///ep02.mkv", Kind::Video),
        false,
        OpeningTransport::Local,
        false,
    );
    assert_eq!(machine.state.current_sub_text, None);
    assert_eq!(machine.state.secondary_sub_text, None);

    // Transition to idle (stop) clears current_sub_text.
    let _ = deliver(
        &mut machine,
        Some(11),
        SessionEvent::SubTextChanged(Some("Second cue".into())),
    );
    assert_eq!(
        machine.state.current_sub_text.as_deref(),
        Some("Second cue")
    );
    machine.transition_to_idle(false);
    assert_eq!(machine.state.current_sub_text, None);

    // Error transition also clears current_sub_text.
    machine.begin_load(
        12,
        identity("file:///ep03.mkv", Kind::Video),
        false,
        OpeningTransport::Local,
        false,
    );
    let _ = deliver(
        &mut machine,
        Some(12),
        SessionEvent::SubTextChanged(Some("Third cue".into())),
    );
    let _ = deliver(&mut machine, Some(12), SessionEvent::Error(-13));
    assert_eq!(machine.state.current_sub_text, None);
}

#[test]
fn exit_transitions_reset_all_per_media_fields_symmetrically_and_capture_failed_recovery() {
    use crate::player::model::{AspectMode, Chapter, Track, TrackKind};

    let populate = |machine: &mut PlayerMachine, id: i64| {
        machine.begin_load(
            id,
            identity("file:///media.mkv", Kind::Video),
            true,
            OpeningTransport::Local,
            false,
        );
        let _ = machine.promote_opening_to_loaded();
        machine.state.time_pos = 42.5;
        machine.state.duration = 120.0;
        machine.state.loop_file = true;
        machine.state.buffering = true;
        machine.state.cache_end = Some(50.0);
        machine.state.ended = true;
        machine.state.ab_start = Some(10.0);
        machine.state.ab_end = Some(50.0);
        machine.state.hflip = true;
        machine.state.vflip = true;
        machine.state.aspect = AspectMode::Ratio16x9;
        machine.state.sub_delay = 1.25;
        machine.state.audio_delay = -0.5;
        machine.state.secondary_sub = "2".into();
        machine.state.current_sub_text = Some("Hello".into());
        machine.state.video_size = (1920, 1080);
        machine.state.rotation = 90;
        machine.state.tracks.push(Track {
            id: 1,
            kind: TrackKind::Sub,
            title: "EN".into(),
            lang: "en".into(),
            codec: "subrip".into(),
            selected: true,
            external: false,
            external_path: None,
            is_text_codec: true,
        });
        machine.state.chapters.push(Chapter {
            title: "Ch1".into(),
            time: 0.0,
        });
        machine.state.current_chapter = 0;
        machine.state.photo_colour = Some("Display P3");
        machine.reduce_event(&SessionEvent::Seekable(true), EnhancementView::default());
        // Session-wide settings that must survive exit transitions.
        machine.state.volume = 73.0;
        machine.state.speed = 1.5;
        machine.state.eq_brightness = 9;
    };

    let assert_clean_per_media = |machine: &PlayerMachine| {
        assert!(!machine.is_loaded());
        assert_eq!(machine.state.time_pos, 0.0);
        assert_eq!(machine.state.duration, 0.0);
        assert!(!machine.state.is_live);
        assert!(!machine.state.loop_file);
        assert!(!machine.state.buffering);
        assert_eq!(machine.state.cache_end, None);
        assert!(!machine.state.ended);
        assert_eq!(machine.seekable(), None);
        assert_eq!(machine.state.ab_start, None);
        assert_eq!(machine.state.ab_end, None);
        assert!(!machine.state.hflip);
        assert!(!machine.state.vflip);
        assert_eq!(machine.state.aspect, AspectMode::Original);
        assert_eq!(machine.state.sub_delay, 0.0);
        assert_eq!(machine.state.audio_delay, 0.0);
        assert!(machine.state.secondary_sub.is_empty());
        assert_eq!(machine.state.current_sub_text, None);
        assert_eq!(machine.state.video_size, (0, 0));
        assert_eq!(machine.state.rotation, 0);
        assert!(machine.state.tracks.is_empty());
        assert!(machine.state.chapters.is_empty());
        assert_eq!(machine.state.current_chapter, -1);
        assert_eq!(machine.state.photo_colour, None);
        assert_eq!(machine.state.photo_exif, None);
        // Session-wide settings preserved.
        assert_eq!(machine.state.volume, 73.0);
        assert_eq!(machine.state.speed, 1.5);
        assert_eq!(machine.state.eq_brightness, 9);
    };

    let mut idle_machine = PlayerMachine::new(CommandReceipts::new());
    populate(&mut idle_machine, 1);
    idle_machine.transition_to_idle(false);
    assert!(matches!(idle_machine.source, MediaSourceState::Idle));
    assert_clean_per_media(&idle_machine);

    let mut failed_machine = PlayerMachine::new(CommandReceipts::new());
    populate(&mut failed_machine, 2);
    failed_machine.transition_to_failed(Default::default(), 90);
    assert_clean_per_media(&failed_machine);
    match &failed_machine.source {
        MediaSourceState::Failed { recovery, .. } => {
            assert_eq!(recovery.time_pos, 42.5);
            assert!(recovery.is_live);
            assert!(recovery.loop_file);
            assert_eq!(recovery.ab_start, Some(10.0));
            assert_eq!(recovery.ab_end, Some(50.0));
            assert!(recovery.hflip);
            assert!(recovery.vflip);
            assert_eq!(recovery.extra_rotate, 90);
            assert_eq!(recovery.aspect, AspectMode::Ratio16x9);
            assert_eq!(recovery.sub_delay, 1.25);
            assert_eq!(recovery.audio_delay, -0.5);
        }
        _ => panic!("expected Failed variant"),
    }
}

#[test]
fn screenshot_command_tracks_receipt_completion_errors_and_overflow_barriers() {
    use crate::player::model::ScreenshotCompletion;

    let mut machine = PlayerMachine::new(CommandReceipts::new());
    machine.begin_load(
        1,
        identity("file:///clip.mkv", Kind::Video),
        false,
        OpeningTransport::Local,
        false,
    );
    let _ = machine.promote_opening_to_loaded();
    if let MediaSourceState::Loaded { dirty, .. } = &mut machine.source {
        dirty.tracks = false;
    }

    // 1. With subtitles (`subtitles` flag) and without subtitles (`video` flag) allocate distinct receipts.
    let path_a = PathBuf::from("/tmp/Iris-a.png");
    let ops_a = machine
        .reduce_pure_command(&Command::Screenshot {
            path: path_a.clone(),
            with_subs: true,
        })
        .unwrap()
        .unwrap();
    let receipt_a = machine.take_last_screenshot_receipt().unwrap();
    assert_eq!(
        ops_a,
        vec![MpvOp::ScreenshotWithReply {
            receipt: receipt_a,
            path: "/tmp/Iris-a.png".into(),
            flags: "subtitles",
        }]
    );

    let path_b = PathBuf::from("/tmp/Iris-b.jpg");
    let ops_b = machine
        .reduce_pure_command(&Command::Screenshot {
            path: path_b.clone(),
            with_subs: false,
        })
        .unwrap()
        .unwrap();
    let receipt_b = machine.take_last_screenshot_receipt().unwrap();
    assert_ne!(receipt_a, receipt_b);
    assert_eq!(
        ops_b,
        vec![MpvOp::ScreenshotWithReply {
            receipt: receipt_b,
            path: "/tmp/Iris-b.jpg".into(),
            flags: "video",
        }]
    );

    // 2. Successful CommandReply completes only its matching screenshot and leaves track dirty flag clean.
    let (ops, _) = machine.reduce_event(
        &SessionEvent::CommandReply {
            id: receipt_a,
            error: 0,
        },
        EnhancementView::default(),
    );
    assert!(ops.is_empty());
    if let MediaSourceState::Loaded { dirty, .. } = &machine.source {
        assert!(!dirty.tracks);
    } else {
        panic!("expected Loaded state");
    }
    assert_eq!(
        machine.take_completed_screenshots(),
        vec![ScreenshotCompletion {
            id: receipt_a,
            path: path_a,
            error: None,
        }]
    );
    assert!(machine.take_completed_screenshots().is_empty());

    // 3. Negative mpv CommandReply error surfaces verbatim on completion.
    let _ = machine.reduce_event(
        &SessionEvent::CommandReply {
            id: receipt_b,
            error: -13,
        },
        EnhancementView::default(),
    );
    assert_eq!(
        machine.take_completed_screenshots(),
        vec![ScreenshotCompletion {
            id: receipt_b,
            path: path_b,
            error: Some(-13),
        }]
    );
    assert!(!machine.has_pending_screenshots());

    // 4. Rollback removes a failed synchronous dispatch without completing it.
    let path_c = PathBuf::from("/tmp/Iris-c.png");
    let _ = machine
        .reduce_pure_command(&Command::Screenshot {
            path: path_c,
            with_subs: false,
        })
        .unwrap();
    let receipt_c = machine.last_screenshot_receipt.unwrap();
    machine.rollback_pending_screenshot(receipt_c);
    assert!(!machine.has_pending_screenshots());
    assert_eq!(machine.take_last_screenshot_receipt(), None);

    // 5. Overflow barrier rebinds pending screenshots so direct reply is ignored and barrier drains them.
    let path_d = PathBuf::from("/tmp/Iris-d.webp");
    let _ = machine
        .reduce_pure_command(&Command::Screenshot {
            path: path_d.clone(),
            with_subs: true,
        })
        .unwrap();
    let receipt_d = machine.take_last_screenshot_receipt().unwrap();
    machine.rebind_pending_screenshots_to_barrier(999);
    let _ = machine.reduce_event(
        &SessionEvent::CommandReply {
            id: receipt_d,
            error: 0,
        },
        EnhancementView::default(),
    );
    assert!(machine.take_completed_screenshots().is_empty());
    let drained = machine.take_barrier_screenshots(999);
    assert_eq!(drained.len(), 1);
    assert_eq!(drained[0].id, receipt_d);
    assert_eq!(drained[0].path, path_d);
    assert!(!machine.has_pending_screenshots());

    // 6. Fallback failure resolves all pending screenshots when barrier cannot be queued.
    let path_e = PathBuf::from("/tmp/Iris-e.png");
    let _ = machine
        .reduce_pure_command(&Command::Screenshot {
            path: path_e.clone(),
            with_subs: false,
        })
        .unwrap();
    let receipt_e = machine.take_last_screenshot_receipt().unwrap();
    machine.fail_all_pending_screenshots(-1);
    assert!(!machine.has_pending_screenshots());
    assert_eq!(
        machine.take_completed_screenshots(),
        vec![ScreenshotCompletion {
            id: receipt_e,
            path: path_e,
            error: Some(-1),
        }]
    );

    // 7. In-flight bound rejects bursts beyond MAX_PENDING_SCREENSHOTS.
    for i in 0..super::MAX_PENDING_SCREENSHOTS {
        machine
            .reduce_pure_command(&Command::Screenshot {
                path: PathBuf::from(format!("/tmp/Iris-{i}.png")),
                with_subs: false,
            })
            .unwrap()
            .unwrap();
    }
    assert!(
        machine
            .reduce_pure_command(&Command::Screenshot {
                path: PathBuf::from("/tmp/Iris-overflow.png"),
                with_subs: false,
            })
            .unwrap()
            .is_err()
    );
    machine.fail_all_pending_screenshots(-1);
    let _ = machine.take_completed_screenshots();

    // 8. NativePhoto rejects mpv screenshot commands.
    machine.source = MediaSourceState::NativePhoto {
        identity: identity("file:///photo.png", Kind::Photo),
    };
    assert!(
        machine
            .reduce_pure_command(&Command::Screenshot {
                path: PathBuf::from("/tmp/Iris-native.png"),
                with_subs: false,
            })
            .unwrap()
            .is_err()
    );
}

#[test]
fn withheld_subtitles_stay_out_of_the_picture_without_losing_the_users_choice() {
    let mut machine = PlayerMachine::new(CommandReceipts::new());
    let yes = MpvOp::cmd_async(&["set", "sub-visibility", "yes"]);
    let no = MpvOp::cmd_async(&["set", "sub-visibility", "no"]);
    let sec_yes = MpvOp::cmd_async(&["set", "secondary-sub-visibility", "yes"]);
    let sec_no = MpvOp::cmd_async(&["set", "secondary-sub-visibility", "no"]);
    let run = |machine: &mut PlayerMachine, command: Command| {
        machine.reduce_pure_command(&command).unwrap().unwrap()
    };

    assert_eq!(machine.withhold_subtitles(false), Vec::<MpvOp>::new());
    assert_eq!(
        machine.withhold_subtitles(true),
        vec![no.clone(), sec_no.clone()]
    );
    assert_eq!(machine.withhold_subtitles(true), Vec::<MpvOp>::new());
    assert!(machine.state.subs_visible);

    // mpv echoes the withheld value; it is not a choice the user made.
    machine.reduce_event(&SessionEvent::Subtitles(false), EnhancementView::default());
    assert!(machine.state.subs_visible);

    assert!(run(&mut machine, Command::SelectSubtitle(Some(2))).contains(&no));
    assert!(machine.state.subs_visible);
    assert_eq!(
        run(&mut machine, Command::SetSubVisibility(false)),
        vec![no.clone()]
    );
    assert!(!machine.state.subs_visible);
    let next = run(&mut machine, Command::NextSubtitle);
    assert!(next.contains(&no) && !next.contains(&yes));
    assert!(machine.state.subs_visible);

    assert_eq!(
        machine.withhold_subtitles(false),
        vec![yes, sec_yes.clone()]
    );
    run(&mut machine, Command::SetSubVisibility(false));
    machine.withhold_subtitles(true);
    assert_eq!(machine.withhold_subtitles(false), vec![no, sec_yes]);
}

#[test]
fn mute_and_subtitle_visibility_commands_update_state_optimistically() {
    let mut machine = PlayerMachine::new(CommandReceipts::new());
    assert!(!machine.state.muted);
    assert!(machine.state.subs_visible);

    let ops = machine
        .reduce_pure_command(&Command::SetMute(true))
        .unwrap()
        .unwrap();
    assert!(machine.state.muted);
    assert_eq!(ops, vec![MpvOp::cmd_async(&["set", "mute", "yes"])]);

    let ops = machine
        .reduce_pure_command(&Command::ToggleMute)
        .unwrap()
        .unwrap();
    assert!(!machine.state.muted);
    assert_eq!(ops, vec![MpvOp::cmd_async(&["set", "mute", "no"])]);

    let _ = machine
        .reduce_pure_command(&Command::SetMute(true))
        .unwrap()
        .unwrap();
    assert!(machine.state.muted);
    let _ = machine
        .reduce_pure_command(&Command::SetVolume(50.0))
        .unwrap()
        .unwrap();
    assert!(!machine.state.muted);

    let ops = machine
        .reduce_pure_command(&Command::SetSubVisibility(false))
        .unwrap()
        .unwrap();
    assert!(!machine.state.subs_visible);
    assert_eq!(
        ops,
        vec![MpvOp::cmd_async(&["set", "sub-visibility", "no"])]
    );

    let ops = machine
        .reduce_pure_command(&Command::ToggleSubtitles)
        .unwrap()
        .unwrap();
    assert!(machine.state.subs_visible);
    assert_eq!(
        ops,
        vec![
            MpvOp::cmd_async(&["set", "sub-visibility", "yes"]),
            MpvOp::cmd_async(&["set", "secondary-sub-visibility", "yes"]),
        ]
    );

    let ops = machine
        .reduce_pure_command(&Command::SelectSubtitle(None))
        .unwrap()
        .unwrap();
    assert!(machine.state.subs_visible);
    assert_eq!(ops, vec![MpvOp::cmd_async(&["set", "sid", "no"])]);

    let ops = machine
        .reduce_pure_command(&Command::SelectSubtitle(Some(3)))
        .unwrap()
        .unwrap();
    assert!(machine.state.subs_visible);
    assert_eq!(
        ops,
        vec![
            MpvOp::cmd_async(&["set", "sid", "3"]),
            MpvOp::cmd_async(&["set", "sub-visibility", "yes"]),
        ]
    );

    let _ = machine
        .reduce_pure_command(&Command::SetSubVisibility(false))
        .unwrap()
        .unwrap();
    let ops = machine
        .reduce_pure_command(&Command::NextSubtitle)
        .unwrap()
        .unwrap();
    assert!(machine.state.subs_visible);
    assert_eq!(
        ops,
        vec![
            MpvOp::cmd_async(&["set", "sub-visibility", "yes"]),
            MpvOp::cmd_async(&["cycle", "sub"]),
        ]
    );
}

fn push_sub_track(machine: &mut PlayerMachine, id: i64, selected: bool) {
    use crate::player::model::{Track, TrackKind};
    machine.state.tracks.push(Track {
        id,
        kind: TrackKind::Sub,
        title: format!("Sub {id}"),
        lang: String::new(),
        codec: "subrip".into(),
        selected,
        external: true,
        external_path: None,
        is_text_codec: true,
    });
}

fn push_external_sub_track(machine: &mut PlayerMachine, id: i64, path: &str, selected: bool) {
    use crate::player::model::{Track, TrackKind};
    machine.state.tracks.push(Track {
        id,
        kind: TrackKind::Sub,
        title: path.into(),
        lang: String::new(),
        codec: "subrip".into(),
        selected,
        external: true,
        external_path: Some(path.into()),
        is_text_codec: true,
    });
}

fn loaded_local_machine() -> PlayerMachine {
    let mut machine = PlayerMachine::new(CommandReceipts::new());
    machine.begin_load(
        1,
        identity("file:///movie.mkv", Kind::Video),
        false,
        OpeningTransport::Local,
        false,
    );
    let _ = machine.promote_opening_to_loaded();
    assert!(machine.is_loaded());
    machine
}

fn paused_audio() -> PlayerMachine {
    let mut machine = PlayerMachine::new(CommandReceipts::new());
    machine.begin_load(
        1,
        identity("file:///test.wav", Kind::Audio),
        false,
        OpeningTransport::Local,
        false,
    );
    let _ = machine.promote_opening_to_loaded();
    machine.state.paused = true;
    machine.state.duration = 3.;
    machine
}

fn transport(machine: &mut PlayerMachine, event: SessionEvent) {
    machine.state.observe_transport(&event);
    let _ = machine.reduce_event(&event, EnhancementView::default());
}

fn land(machine: &mut PlayerMachine, command: Command, position: f64) {
    machine.state.track_submission(&command, 2);
    transport(machine, SessionEvent::CommandReply { id: 2, error: 0 });
    transport(machine, SessionEvent::Seek);
    transport(machine, SessionEvent::Position(position));
}

#[test]
fn paused_audio_seek_uses_only_the_latest_confirmed_target_until_resume() {
    let mut m = paused_audio();
    m.state.track_submission(&Command::SeekAbsolute(1.4), 1);
    m.state.track_submission(&Command::SeekAbsolute(1.5), 2);
    transport(&mut m, SessionEvent::CommandReply { id: 1, error: 0 });
    transport(&mut m, SessionEvent::Seek);
    transport(&mut m, SessionEvent::Position(1.4));
    assert_eq!(m.state.time_pos, 1.4);
    transport(&mut m, SessionEvent::CommandReply { id: 2, error: 0 });
    transport(&mut m, SessionEvent::Position(1.41));
    assert_eq!(m.state.time_pos, 1.41);
    transport(&mut m, SessionEvent::Seek);
    transport(&mut m, SessionEvent::Position(1.499_982));
    assert_eq!(m.state.time_pos, 1.5);
    transport(&mut m, SessionEvent::Speed(1.01));
    transport(&mut m, SessionEvent::Position(1.497_951));
    assert_eq!(m.state.time_pos, 1.5);
    // The null output can report more than half a second of drift at 2x.
    transport(&mut m, SessionEvent::Speed(2.));
    transport(&mut m, SessionEvent::Position(0.935529));
    assert_eq!(m.state.time_pos, 1.5);
    transport(&mut m, SessionEvent::Paused(false));
    transport(&mut m, SessionEvent::Position(1.51));
    assert_eq!(m.state.time_pos, 1.51);
}

#[test]
fn paused_audio_seek_releases_on_discontinuities_and_never_overrides_video() {
    for event in [
        SessionEvent::Seek,
        SessionEvent::Audio("2".into()),
        SessionEvent::Ended(true),
        SessionEvent::QueueOverflow,
        SessionEvent::Error(-1),
    ] {
        let mut m = paused_audio();
        land(&mut m, Command::SeekPercent(50.), 1.33);
        assert_eq!(m.state.time_pos, 1.5);
        transport(&mut m, event);
        transport(&mut m, SessionEvent::Position(1.49));
        assert_eq!(m.state.time_pos, 1.49);
    }
    let mut m = loaded_local_machine();
    m.state.paused = true;
    m.state.duration = 3.;
    land(&mut m, Command::SeekAbsolute(1.5), 1.48);
    assert_eq!(m.state.time_pos, 1.48);
}

#[test]
fn paused_audio_seek_respects_rejection_other_landings_and_new_commands() {
    let mut m = paused_audio();
    m.state.track_submission(&Command::SeekAbsolute(1.5), 1);
    transport(&mut m, SessionEvent::CommandReply { id: 1, error: -1 });
    transport(&mut m, SessionEvent::Position(1.49));
    assert_eq!(m.state.time_pos, 1.49);
    land(&mut m, Command::SeekAbsolute(1.5), 0.5);
    assert_eq!(m.state.time_pos, 0.5);
    transport(&mut m, SessionEvent::Position(1.499));
    assert_eq!(m.state.time_pos, 1.499);
    land(&mut m, Command::SeekAbsolute(1.5), 1.499);
    land(&mut m, Command::SeekPercentFast(50.), 1.46);
    assert_eq!(m.state.time_pos, 1.46);
    land(&mut m, Command::SeekAbsolute(1.5), 1.499);
    m.begin_load(
        2,
        identity("file:///next.wav", Kind::Audio),
        false,
        OpeningTransport::Local,
        false,
    );
    assert_eq!(m.state.paused_seek_target, None);
}

#[test]
fn subtitle_slots_are_exclusive_and_swap_when_cross_selected() {
    let mut machine = PlayerMachine::new(CommandReceipts::new());
    for id in [1, 2, 3] {
        push_sub_track(&mut machine, id, false);
    }

    let _ = machine
        .reduce_pure_command(&Command::SelectSubtitle(Some(1)))
        .unwrap()
        .unwrap();
    assert!(machine.state.subs_visible);
    assert!(machine.state.tracks[0].selected);

    let ops = machine
        .reduce_pure_command(&Command::SelectSecondarySubtitle(Some(2)))
        .unwrap()
        .unwrap();
    assert_eq!(
        ops,
        vec![
            MpvOp::cmd_async(&["set", "secondary-sid", "2"]),
            MpvOp::cmd_async(&["set", "secondary-sub-visibility", "yes"]),
        ]
    );
    assert_eq!(machine.state.secondary_sub, "2");
    assert!(machine.state.tracks[0].selected);

    // Selecting the primary track into the secondary slot swaps both slots.
    let ops = machine
        .reduce_pure_command(&Command::SelectSecondarySubtitle(Some(1)))
        .unwrap()
        .unwrap();
    assert_eq!(
        ops,
        vec![
            MpvOp::cmd_async(&["set", "secondary-sid", "1"]),
            MpvOp::cmd_async(&["set", "secondary-sub-visibility", "yes"]),
            MpvOp::cmd_async(&["set", "sid", "2"]),
            MpvOp::cmd_async(&["set", "sub-visibility", "yes"]),
        ]
    );
    assert_eq!(machine.state.secondary_sub, "1");
    assert!(machine.state.tracks[1].selected);
    assert!(!machine.state.tracks[0].selected);

    // Selecting the secondary track back into the primary slot swaps them again.
    let ops = machine
        .reduce_pure_command(&Command::SelectSubtitle(Some(1)))
        .unwrap()
        .unwrap();
    assert_eq!(
        ops,
        vec![
            MpvOp::cmd_async(&["set", "sid", "1"]),
            MpvOp::cmd_async(&["set", "sub-visibility", "yes"]),
            MpvOp::cmd_async(&["set", "secondary-sid", "2"]),
            MpvOp::cmd_async(&["set", "secondary-sub-visibility", "yes"]),
        ]
    );
    assert_eq!(machine.state.secondary_sub, "2");
    assert!(machine.state.tracks[0].selected);
    assert!(!machine.state.tracks[1].selected);

    // Clearing the secondary slot leaves the primary selection untouched.
    let ops = machine
        .reduce_pure_command(&Command::SelectSecondarySubtitle(None))
        .unwrap()
        .unwrap();
    assert_eq!(ops, vec![MpvOp::cmd_async(&["set", "secondary-sid", "no"])]);
    assert!(machine.state.secondary_sub.is_empty());
    assert!(machine.state.tracks[0].selected);
    assert!(machine.state.subs_visible);
}

#[test]
fn moving_the_only_track_between_slots_clears_the_vacated_slot() {
    let mut machine = PlayerMachine::new(CommandReceipts::new());
    push_sub_track(&mut machine, 1, false);
    let _ = machine
        .reduce_pure_command(&Command::SelectSubtitle(Some(1)))
        .unwrap()
        .unwrap();

    let ops = machine
        .reduce_pure_command(&Command::SelectSecondarySubtitle(Some(1)))
        .unwrap()
        .unwrap();
    assert_eq!(
        ops,
        vec![
            MpvOp::cmd_async(&["set", "secondary-sid", "1"]),
            MpvOp::cmd_async(&["set", "secondary-sub-visibility", "yes"]),
            MpvOp::cmd_async(&["set", "sid", "no"]),
        ]
    );
    assert!(machine.state.secondary_sub == "1");
    assert!(machine.state.subs_visible);
    assert!(!machine.state.tracks[0].selected);

    let ops = machine
        .reduce_pure_command(&Command::SelectSubtitle(Some(1)))
        .unwrap()
        .unwrap();
    assert_eq!(
        ops,
        vec![
            MpvOp::cmd_async(&["set", "sid", "1"]),
            MpvOp::cmd_async(&["set", "sub-visibility", "yes"]),
            MpvOp::cmd_async(&["set", "secondary-sid", "no"]),
        ]
    );
    assert!(machine.state.secondary_sub.is_empty());
    assert!(machine.state.subs_visible);
}

#[test]
fn toggle_subtitles_hides_and_shows_both_slots_together() {
    let mut machine = PlayerMachine::new(CommandReceipts::new());
    machine.state.subs_visible = false;
    machine.state.secondary_sub = "2".into();
    machine.state.secondary_subs_visible = true;

    let ops = machine
        .reduce_pure_command(&Command::ToggleSubtitles)
        .unwrap()
        .unwrap();
    assert_eq!(
        ops,
        vec![
            MpvOp::cmd_async(&["set", "sub-visibility", "no"]),
            MpvOp::cmd_async(&["set", "secondary-sub-visibility", "no"]),
        ]
    );
    assert!(!machine.state.subs_visible);
    assert!(!machine.state.secondary_subs_visible);

    let ops = machine
        .reduce_pure_command(&Command::ToggleSubtitles)
        .unwrap()
        .unwrap();
    assert_eq!(
        ops,
        vec![
            MpvOp::cmd_async(&["set", "sub-visibility", "yes"]),
            MpvOp::cmd_async(&["set", "secondary-sub-visibility", "yes"]),
        ]
    );
    assert!(machine.state.subs_visible);
    assert!(machine.state.secondary_subs_visible);
}

#[test]
fn secondary_external_subtitle_resolves_from_track_list_and_reuses_existing_track() {
    let mut machine = loaded_local_machine();
    machine.state.subs_visible = false;
    use crate::player::model::{Track, TrackKind};

    let ops = machine
        .queue_or_emit_local_subtitle(
            Path::new("/subs/en.srt"),
            SubtitleSlot::Secondary,
            false,
            false,
        )
        .unwrap();
    assert_eq!(
        ops,
        vec![
            MpvOp::DisableHlsPolicy,
            MpvOp::AddLocalSubtitle {
                path: "/subs/en.srt".into(),
                mode: "auto"
            },
        ]
    );
    assert!(!machine.state.subs_visible);
    assert_eq!(
        machine
            .pending_external_subtitles
            .iter()
            .map(|pending| (pending.utf8_path.as_str(), pending.slot))
            .collect::<Vec<_>>(),
        vec![("/subs/en.srt", Some(SubtitleSlot::Secondary))]
    );

    machine.state.tracks.push(Track {
        id: 7,
        kind: TrackKind::Sub,
        title: "English".into(),
        lang: "en".into(),
        codec: "subrip".into(),
        selected: false,
        external: true,
        external_path: Some("/subs/en.srt".into()),
        is_text_codec: true,
    });
    let ops = machine.resolve_pending_external_subtitles();
    assert_eq!(
        ops,
        vec![
            MpvOp::cmd_async(&["set", "secondary-sid", "7"]),
            MpvOp::cmd_async(&["set", "secondary-sub-visibility", "yes"]),
        ]
    );
    assert_eq!(machine.state.secondary_sub, "7");
    assert!(machine.pending_external_subtitles.is_empty());

    // Dropping the same already-attached file again re-assigns the track without sub-add.
    let ops = machine
        .queue_or_emit_local_subtitle(
            Path::new("/subs/en.srt"),
            SubtitleSlot::Primary,
            false,
            false,
        )
        .unwrap();
    assert_eq!(
        ops,
        vec![
            MpvOp::cmd_async(&["set", "sid", "7"]),
            MpvOp::cmd_async(&["set", "sub-visibility", "yes"]),
            MpvOp::cmd_async(&["set", "secondary-sid", "no"]),
        ]
    );
    assert!(machine.state.subs_visible);
    assert!(machine.state.secondary_sub.is_empty());
}

#[test]
fn deferred_secondary_subtitle_keeps_its_slot_until_plugin_adds_settle() {
    let mut machine = loaded_local_machine();
    let ops = machine
        .queue_or_emit_local_subtitle(
            Path::new("/subs/top.ass"),
            SubtitleSlot::Secondary,
            true,
            true,
        )
        .unwrap();
    assert!(ops.is_empty());
    assert!(machine.source.has_deferred_local_subs());

    let ops = machine.drain_deferred_local_subs(false, true);
    assert_eq!(
        ops,
        vec![
            MpvOp::DisableHlsPolicy,
            MpvOp::AddLocalSubtitle {
                path: "/subs/top.ass".into(),
                mode: "auto"
            },
            MpvOp::RestoreAttachmentPolicy,
        ]
    );
    assert_eq!(
        machine
            .pending_external_subtitles
            .iter()
            .map(|pending| pending.slot)
            .collect::<Vec<_>>(),
        vec![Some(SubtitleSlot::Secondary)]
    );
}

#[test]
fn pending_external_subtitles_resolve_both_slots_without_overwriting() {
    let mut machine = loaded_local_machine();
    machine
        .queue_or_emit_local_subtitle(
            Path::new("/subs/a.srt"),
            SubtitleSlot::Primary,
            false,
            false,
        )
        .unwrap();
    machine
        .queue_or_emit_local_subtitle(
            Path::new("/subs/b.srt"),
            SubtitleSlot::Secondary,
            false,
            false,
        )
        .unwrap();
    assert_eq!(
        machine
            .pending_external_subtitles
            .iter()
            .map(|pending| (pending.utf8_path.as_str(), pending.slot))
            .collect::<Vec<_>>(),
        vec![
            ("/subs/a.srt", Some(SubtitleSlot::Primary)),
            ("/subs/b.srt", Some(SubtitleSlot::Secondary)),
        ]
    );

    push_external_sub_track(&mut machine, 4, "/subs/a.srt", true);
    push_external_sub_track(&mut machine, 5, "/subs/b.srt", false);
    let ops = machine.resolve_pending_external_subtitles();
    assert_eq!(
        ops,
        vec![
            MpvOp::cmd_async(&["set", "sid", "4"]),
            MpvOp::cmd_async(&["set", "sub-visibility", "yes"]),
            MpvOp::cmd_async(&["set", "secondary-sid", "5"]),
            MpvOp::cmd_async(&["set", "secondary-sub-visibility", "yes"]),
        ]
    );
    assert!(machine.state.tracks[0].selected);
    assert_eq!(machine.state.secondary_sub, "5");
    assert!(machine.pending_external_subtitles.is_empty());
}

#[test]
fn pending_secondary_then_primary_subtitles_both_resolve() {
    let mut machine = loaded_local_machine();
    machine
        .queue_or_emit_local_subtitle(
            Path::new("/subs/b.srt"),
            SubtitleSlot::Secondary,
            false,
            false,
        )
        .unwrap();
    machine
        .queue_or_emit_local_subtitle(
            Path::new("/subs/a.srt"),
            SubtitleSlot::Primary,
            false,
            false,
        )
        .unwrap();

    push_external_sub_track(&mut machine, 4, "/subs/a.srt", true);
    push_external_sub_track(&mut machine, 5, "/subs/b.srt", false);
    let ops = machine.resolve_pending_external_subtitles();
    assert_eq!(
        ops,
        vec![
            MpvOp::cmd_async(&["set", "secondary-sid", "5"]),
            MpvOp::cmd_async(&["set", "secondary-sub-visibility", "yes"]),
            MpvOp::cmd_async(&["set", "sid", "4"]),
            MpvOp::cmd_async(&["set", "sub-visibility", "yes"]),
        ]
    );
    assert!(machine.state.tracks[0].selected);
    assert_eq!(machine.state.secondary_sub, "5");
    assert!(machine.pending_external_subtitles.is_empty());
}

#[test]
fn newer_pending_subtitle_in_same_slot_supersedes_the_older_file() {
    let mut machine = loaded_local_machine();
    machine
        .queue_or_emit_local_subtitle(
            Path::new("/subs/a.srt"),
            SubtitleSlot::Primary,
            false,
            false,
        )
        .unwrap();
    machine
        .queue_or_emit_local_subtitle(
            Path::new("/subs/c.srt"),
            SubtitleSlot::Primary,
            false,
            false,
        )
        .unwrap();
    assert_eq!(
        machine
            .pending_external_subtitles
            .iter()
            .map(|pending| (pending.utf8_path.as_str(), pending.slot))
            .collect::<Vec<_>>(),
        vec![
            ("/subs/a.srt", None),
            ("/subs/c.srt", Some(SubtitleSlot::Primary))
        ]
    );

    push_external_sub_track(&mut machine, 4, "/subs/a.srt", false);
    push_external_sub_track(&mut machine, 7, "/subs/c.srt", true);
    let ops = machine.resolve_pending_external_subtitles();
    assert_eq!(
        ops,
        vec![
            MpvOp::cmd_async(&["set", "sid", "7"]),
            MpvOp::cmd_async(&["set", "sub-visibility", "yes"]),
        ]
    );
    assert!(machine.state.tracks[1].selected);
    assert!(!machine.state.tracks[0].selected);
}

#[test]
fn reusing_a_subtitle_in_a_batch_supersedes_unresolved_selections() {
    for deferred in [false, true] {
        let mut machine = loaded_local_machine();
        push_external_sub_track(&mut machine, 1, "/subs/old.srt", false);
        for name in ["/subs/old.srt", "/subs/new.srt", "/subs/old.srt"] {
            machine
                .queue_or_emit_local_subtitle(
                    Path::new(name),
                    SubtitleSlot::Primary,
                    deferred,
                    false,
                )
                .unwrap();
        }
        machine.drain_deferred_local_subs(false, false);
        push_external_sub_track(&mut machine, 2, "/subs/new.srt", false);
        assert!(machine.resolve_pending_external_subtitles().is_empty());
        assert_eq!(machine.selected_primary_subtitle_id(), Some(1));
    }
}

#[test]
fn reselecting_an_unresolved_file_submits_it_only_once() {
    for deferred in [false, true] {
        let mut machine = loaded_local_machine();
        let mut ops = Vec::new();
        let repeated = if cfg!(windows) {
            r"\SUBS\A.srt"
        } else {
            "/subs/a.srt"
        };
        for path in ["/subs/a.srt", "/subs/b.srt", repeated] {
            ops.extend(
                machine
                    .queue_or_emit_local_subtitle(
                        Path::new(path),
                        SubtitleSlot::Primary,
                        deferred,
                        false,
                    )
                    .unwrap(),
            );
        }
        ops.extend(machine.drain_deferred_local_subs(false, false));
        let adds: Vec<_> = ops
            .into_iter()
            .filter_map(|op| match op {
                MpvOp::AddLocalSubtitle { path, mode } => Some((path, mode)),
                _ => None,
            })
            .collect();
        let expected = if deferred {
            vec![
                ("/subs/b.srt".to_owned(), "auto"),
                (repeated.to_owned(), "select"),
            ]
        } else {
            vec![
                ("/subs/a.srt".to_owned(), "select"),
                ("/subs/b.srt".to_owned(), "select"),
            ]
        };
        assert_eq!(adds, expected);
        push_external_sub_track(&mut machine, 1, "/subs/a.srt", deferred);
        push_external_sub_track(&mut machine, 2, "/subs/b.srt", !deferred);
        assert_eq!(
            machine.resolve_pending_external_subtitles(),
            vec![
                MpvOp::cmd_async(&["set", "sid", "1"]),
                MpvOp::cmd_async(&["set", "sub-visibility", "yes"])
            ]
        );
        assert!(machine.pending_external_subtitles.is_empty());
    }
}

#[test]
fn failed_primary_add_keeps_hidden_subtitles_hidden_and_resolves_the_secondary() {
    let mut machine = loaded_local_machine();
    push_sub_track(&mut machine, 1, true);
    machine
        .reduce_pure_command(&Command::ToggleSubtitles)
        .unwrap()
        .unwrap();
    for (path, slot) in [
        ("/subs/broken.srt", SubtitleSlot::Primary),
        ("/subs/other.srt", SubtitleSlot::Secondary),
    ] {
        machine
            .queue_or_emit_local_subtitle(Path::new(path), slot, true, true)
            .unwrap();
    }
    let ops = machine.drain_deferred_local_subs(false, true);
    assert!(!ops.contains(&MpvOp::cmd_async(&["set", "sub-visibility", "yes"])));
    machine.rollback_pending_external_subtitle("/subs/broken.srt");
    push_external_sub_track(&mut machine, 2, "/subs/other.srt", false);
    assert_eq!(
        machine.resolve_pending_external_subtitles(),
        vec![
            MpvOp::cmd_async(&["set", "secondary-sid", "2"]),
            MpvOp::cmd_async(&["set", "secondary-sub-visibility", "yes"]),
        ]
    );
    assert_eq!(machine.selected_primary_subtitle_id(), Some(1));
    assert!(!machine.state.subs_visible);
    assert!(machine.state.secondary_subs_visible);
}

#[test]
fn hiding_subtitles_while_loading_preserves_both_pending_track_choices() {
    let mut machine = loaded_local_machine();
    push_sub_track(&mut machine, 1, true);
    machine
        .queue_or_emit_local_subtitle(
            Path::new("/subs/a.srt"),
            SubtitleSlot::Primary,
            false,
            false,
        )
        .unwrap();
    machine
        .queue_or_emit_local_subtitle(
            Path::new("/subs/b.srt"),
            SubtitleSlot::Secondary,
            true,
            true,
        )
        .unwrap();
    machine
        .reduce_pure_command(&Command::ToggleSubtitles)
        .unwrap()
        .unwrap();
    machine.drain_deferred_local_subs(false, true);
    push_external_sub_track(&mut machine, 2, "/subs/a.srt", false);
    push_external_sub_track(&mut machine, 3, "/subs/b.srt", false);
    assert_eq!(
        machine.resolve_pending_external_subtitles(),
        vec![
            MpvOp::cmd_async(&["set", "sid", "2"]),
            MpvOp::cmd_async(&["set", "secondary-sid", "3"]),
        ]
    );
    assert!(!machine.state.subs_visible);
    assert!(!machine.state.secondary_subs_visible);
}

#[test]
fn explicit_track_choices_supersede_pending_and_deferred_files() {
    let mut machine = loaded_local_machine();
    push_sub_track(&mut machine, 1, false);
    machine
        .queue_or_emit_local_subtitle(
            Path::new("/subs/a.srt"),
            SubtitleSlot::Secondary,
            false,
            false,
        )
        .unwrap();
    machine
        .queue_or_emit_local_subtitle(Path::new("/subs/b.srt"), SubtitleSlot::Primary, true, true)
        .unwrap();
    machine
        .reduce_pure_command(&Command::SelectSecondarySubtitle(None))
        .unwrap()
        .unwrap();
    machine
        .reduce_pure_command(&Command::SelectSubtitle(Some(1)))
        .unwrap()
        .unwrap();
    let (ops, _) = machine.reduce_event(
        &SessionEvent::CommandReply { id: 1, error: 0 },
        EnhancementView {
            plugin_reply_done: true,
            has_any_plugin_tracks: true,
            ..Default::default()
        },
    );
    assert_eq!(
        ops,
        vec![
            MpvOp::DisableHlsPolicy,
            MpvOp::AddLocalSubtitle {
                path: "/subs/b.srt".into(),
                mode: "auto"
            },
            MpvOp::RestoreAttachmentPolicy,
        ]
    );
    push_external_sub_track(&mut machine, 2, "/subs/a.srt", false);
    push_external_sub_track(&mut machine, 3, "/subs/b.srt", false);
    assert!(machine.resolve_pending_external_subtitles().is_empty());
    assert!(machine.pending_external_subtitles.is_empty());
    assert_eq!(machine.selected_primary_subtitle_id(), Some(1));
    assert!(machine.state.secondary_sub.is_empty());
}

#[cfg(unix)]
#[test]
fn literal_backslash_in_a_subtitle_filename_does_not_reuse_a_nested_file() {
    let mut machine = loaded_local_machine();
    push_external_sub_track(&mut machine, 1, "/subs/cut/en.srt", true);
    let path = r"/subs/cut\en.srt";
    machine
        .queue_or_emit_local_subtitle(Path::new(path), SubtitleSlot::Secondary, false, false)
        .unwrap();
    push_external_sub_track(&mut machine, 2, path, false);
    machine.resolve_pending_external_subtitles();
    assert_eq!(machine.selected_primary_subtitle_id(), Some(1));
    assert_eq!(machine.state.secondary_sub, "2");
}

#[test]
fn retargeting_the_same_pending_file_moves_it_between_slots_once() {
    let mut machine = loaded_local_machine();
    machine
        .queue_or_emit_local_subtitle(
            Path::new("/subs/a.srt"),
            SubtitleSlot::Primary,
            false,
            false,
        )
        .unwrap();
    machine
        .queue_or_emit_local_subtitle(
            Path::new("/subs/b.srt"),
            SubtitleSlot::Secondary,
            false,
            false,
        )
        .unwrap();
    let ops = machine
        .queue_or_emit_local_subtitle(
            Path::new("/subs/a.srt"),
            SubtitleSlot::Secondary,
            false,
            false,
        )
        .unwrap();
    assert!(ops.is_empty());
    assert_eq!(
        machine
            .pending_external_subtitles
            .iter()
            .map(|pending| (pending.utf8_path.as_str(), pending.slot))
            .collect::<Vec<_>>(),
        vec![
            ("/subs/a.srt", Some(SubtitleSlot::Secondary)),
            ("/subs/b.srt", None)
        ]
    );

    push_external_sub_track(&mut machine, 4, "/subs/a.srt", true);
    let ops = machine.resolve_pending_external_subtitles();
    assert_eq!(
        ops,
        vec![
            MpvOp::cmd_async(&["set", "secondary-sid", "4"]),
            MpvOp::cmd_async(&["set", "secondary-sub-visibility", "yes"]),
            MpvOp::cmd_async(&["set", "sid", "no"]),
        ]
    );
    assert_eq!(machine.state.secondary_sub, "4");
    assert!(machine.state.subs_visible);
    assert!(!machine.state.tracks[0].selected);
}

#[test]
fn withhold_subtitles_suppresses_and_restores_both_slots_and_rollback_clears_failed_pending() {
    let mut machine = loaded_local_machine();
    push_sub_track(&mut machine, 1, true);
    push_sub_track(&mut machine, 2, false);
    machine.state.subs_visible = true;
    machine.state.secondary_sub = "2".into();
    machine.state.secondary_subs_visible = true;

    assert_eq!(
        machine.withhold_subtitles(true),
        vec![
            MpvOp::cmd_async(&["set", "sub-visibility", "no"]),
            MpvOp::cmd_async(&["set", "secondary-sub-visibility", "no"]),
        ]
    );
    // mpv's property echoes while withheld must not erase the user's slot visibility.
    let _ = machine.reduce_event(&SessionEvent::Subtitles(false), EnhancementView::default());
    let _ = machine.reduce_event(
        &SessionEvent::SecondarySubtitles(false),
        EnhancementView::default(),
    );
    assert!(machine.state.subs_visible);
    assert!(machine.state.secondary_subs_visible);

    // Slot selections while withheld keep both visibilities suppressed in mpv.
    assert_eq!(
        machine
            .reduce_pure_command(&Command::SelectSubtitle(Some(1)))
            .unwrap()
            .unwrap(),
        vec![
            MpvOp::cmd_async(&["set", "sid", "1"]),
            MpvOp::cmd_async(&["set", "sub-visibility", "no"]),
        ]
    );
    assert_eq!(
        machine
            .reduce_pure_command(&Command::SelectSecondarySubtitle(Some(2)))
            .unwrap()
            .unwrap(),
        vec![
            MpvOp::cmd_async(&["set", "secondary-sid", "2"]),
            MpvOp::cmd_async(&["set", "secondary-sub-visibility", "no"]),
        ]
    );

    assert_eq!(
        machine.withhold_subtitles(false),
        vec![
            MpvOp::cmd_async(&["set", "sub-visibility", "yes"]),
            MpvOp::cmd_async(&["set", "secondary-sub-visibility", "yes"]),
        ]
    );

    // Failed sub-add rolls back its pending slot entry cleanly.
    let _ = machine
        .queue_or_emit_local_subtitle(
            Path::new("/subs/broken.srt"),
            SubtitleSlot::Secondary,
            false,
            false,
        )
        .unwrap();
    machine
        .queue_or_emit_local_subtitle(
            Path::new("/subs/other.srt"),
            SubtitleSlot::Primary,
            false,
            false,
        )
        .unwrap();
    machine.rollback_pending_external_subtitle("/subs/broken.srt");
    assert_eq!(machine.pending_external_subtitles.len(), 1);
    assert_eq!(
        machine.pending_external_subtitles[0].utf8_path,
        "/subs/other.srt"
    );
}

#[test]
fn effective_hwdec_uses_auto_copy_for_mpv_photos_under_auto_safe() {
    let mut machine = PlayerMachine::new(CommandReceipts::new());
    machine.user_hwdec = Hwdec::AutoSafe;
    assert_eq!(machine.effective_hwdec_str(false), "auto-safe");

    machine.begin_load(
        1,
        identity("file:///o1.avif", Kind::Photo),
        false,
        OpeningTransport::Local,
        false,
    );
    assert_eq!(machine.effective_hwdec_str(false), "auto-copy");
    assert_eq!(machine.effective_hwdec_str(true), "auto-copy");

    machine.user_hwdec = Hwdec::Off;
    assert_eq!(machine.effective_hwdec_str(false), "no");
    assert_eq!(machine.effective_hwdec_str(true), "no");

    machine.user_hwdec = Hwdec::AutoSafe;
    machine.begin_load(
        2,
        identity("file:///clip.mp4", Kind::Video),
        false,
        OpeningTransport::Local,
        false,
    );
    assert_eq!(machine.effective_hwdec_str(false), "auto-safe");
    machine.state.hflip = true;
    assert_eq!(machine.effective_hwdec_str(false), "auto-copy");
    machine.state.hflip = false;
    assert_eq!(machine.effective_hwdec_str(false), "auto-safe");
    assert_eq!(machine.effective_hwdec_str(true), "auto-copy");
}

#[test]
fn audio_channel_expansion_passthrough_downmix_and_gain_reduce_cleanly() {
    let mut machine = PlayerMachine::new(CommandReceipts::new());

    for (mode, expected) in [
        (AudioChannelsMode::AutoSafe, "auto-safe"),
        (AudioChannelsMode::Stereo, "stereo"),
        (AudioChannelsMode::Mono, "mono"),
        (AudioChannelsMode::Surround51, "5.1"),
        (AudioChannelsMode::Surround71, "7.1"),
    ] {
        let ops = machine
            .reduce_pure_command(&Command::SetAudioChannels(mode))
            .unwrap()
            .unwrap();
        assert_eq!(machine.state.audio_channels, mode);
        assert_eq!(
            ops,
            vec![MpvOp::cmd_async(&["set", "audio-channels", expected])]
        );
    }

    for (mode, expected) in [
        (AudioPassthroughMode::Ac3Dts, "ac3,dts"),
        (AudioPassthroughMode::All, "ac3,eac3,dts,dts-hd,truehd"),
        (AudioPassthroughMode::Off, ""),
    ] {
        let ops = machine
            .reduce_pure_command(&Command::SetAudioPassthrough(mode))
            .unwrap()
            .unwrap();
        assert_eq!(machine.state.audio_passthrough, mode);
        assert_eq!(
            ops,
            vec![MpvOp::cmd_async(&["set", "audio-spdif", expected])]
        );
    }

    let norm_on = machine
        .reduce_pure_command(&Command::SetAudioNormalizeDownmix(true))
        .unwrap()
        .unwrap();
    assert!(machine.state.audio_normalize_downmix);
    assert_eq!(
        norm_on,
        vec![MpvOp::cmd_async(&["set", "audio-normalize-downmix", "yes"])]
    );
    let norm_off = machine
        .reduce_pure_command(&Command::SetAudioNormalizeDownmix(false))
        .unwrap()
        .unwrap();
    assert!(!machine.state.audio_normalize_downmix);
    assert_eq!(
        norm_off,
        vec![MpvOp::cmd_async(&["set", "audio-normalize-downmix", "no"])]
    );

    let swr_ops = machine
        .reduce_pure_command(&Command::SetAudioDownmixLevels {
            center_db: 20.0,
            surround_db: -20.0,
            lfe_downmix: true,
        })
        .unwrap()
        .unwrap();
    assert_eq!(machine.state.audio_center_mix_db, 12.0);
    assert_eq!(machine.state.audio_surround_mix_db, -12.0);
    assert!(machine.state.audio_lfe_downmix);
    assert_eq!(swr_ops.len(), 1);
    match &swr_ops[0] {
        MpvOp::CommandAsync(args) => {
            assert_eq!(args[0], "set");
            assert_eq!(args[1], "audio-swresample-o");
            assert!(args[2].contains("center_mix_level="));
            assert!(args[2].contains("surround_mix_level="));
            assert!(args[2].contains("lfe_mix_level=0.7071"));
        }
        other => panic!("unexpected op: {other:?}"),
    }
    let swr_reset = machine
        .reduce_pure_command(&Command::SetAudioDownmixLevels {
            center_db: f64::NAN,
            surround_db: -0.01,
            lfe_downmix: false,
        })
        .unwrap()
        .unwrap();
    assert_eq!(machine.state.audio_center_mix_db, 0.0);
    assert_eq!(machine.state.audio_surround_mix_db, 0.0);
    assert!(!machine.state.audio_lfe_downmix);
    assert_eq!(
        swr_reset,
        vec![MpvOp::cmd_async(&["set", "audio-swresample-o", ""])]
    );

    let gain_ops = machine
        .reduce_pure_command(&Command::SetAudioGainDb(4.5))
        .unwrap()
        .unwrap();
    assert_eq!(machine.state.audio_gain_db, 4.5);
    assert_eq!(
        gain_ops,
        vec![MpvOp::cmd_async(&["set", "af", "lavfi=[volume=4.5dB]"])]
    );
    let eq_with_gain = machine
        .reduce_pure_command(&Command::SetAudioEqPreset(AudioEqPreset::Voice))
        .unwrap()
        .unwrap();
    assert_eq!(
        eq_with_gain,
        vec![MpvOp::cmd_async(&[
            "set",
            "af",
            &format!("{},lavfi=[volume=4.5dB]", AudioEqPreset::Voice.mpv_af()),
        ])]
    );
    let gain_cleared = machine
        .reduce_pure_command(&Command::SetAudioGainDb(f64::NAN))
        .unwrap()
        .unwrap();
    assert_eq!(machine.state.audio_gain_db, 0.0);
    assert_eq!(
        gain_cleared,
        vec![MpvOp::cmd_async(&[
            "set",
            "af",
            AudioEqPreset::Voice.mpv_af()
        ])]
    );
}

#[test]
fn cache_end_sanitizes_invalid_values_derives_ahead_duration_and_clears_on_none() {
    let mut machine = PlayerMachine::new(CommandReceipts::new());
    machine.reduce_event(&SessionEvent::Position(10.0), EnhancementView::default());
    machine.reduce_event(
        &SessionEvent::CacheEnd(Some(32.5)),
        EnhancementView::default(),
    );
    assert_eq!(machine.state.cache_end, Some(32.5));
    assert!((machine.state.cache_duration() - 22.5).abs() < 1e-9);

    // When `time_pos` catches up to or passes `cache_end`, derived ahead duration clamps to 0.
    machine.reduce_event(&SessionEvent::Position(35.0), EnhancementView::default());
    assert_eq!(machine.state.cache_end, Some(32.5));
    assert_eq!(machine.state.cache_duration(), 0.0);

    // Zero / negative / non-finite values clear `cache_end` instead of leaking garbage.
    for invalid in [
        Some(0.0),
        Some(-1.0),
        Some(f64::NAN),
        Some(f64::INFINITY),
        None,
    ] {
        machine.reduce_event(
            &SessionEvent::CacheEnd(Some(40.0)),
            EnhancementView::default(),
        );
        assert_eq!(machine.state.cache_end, Some(40.0));
        machine.reduce_event(&SessionEvent::CacheEnd(invalid), EnhancementView::default());
        assert_eq!(machine.state.cache_end, None, "invalid={invalid:?}");
        assert_eq!(machine.state.cache_duration(), 0.0);
    }
}

#[test]
fn separate_size_notifications_only_request_complete_snapshots() {
    let mut machine = loaded_local_machine();
    machine.state.video_size = (1920, 1080);
    for axis in [SessionEvent::Width(1280), SessionEvent::Height(720)] {
        let (ops, _) = machine.reduce_event(&axis, EnhancementView::default());
        assert_eq!(ops, [MpvOp::SyncVideoSize]);
        assert_eq!(machine.state.video_size, (1920, 1080));
    }
}
