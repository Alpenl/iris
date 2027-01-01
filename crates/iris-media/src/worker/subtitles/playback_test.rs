//! Real worker and coalesced command receipts with a reversible local clip.
use super::*;
use SubtitleSlot::Primary;
use iris_core::{Receipt, Session};
use std::{
    path::PathBuf,
    sync::mpsc::{Receiver, sync_channel},
    time::Instant,
};

fn start_clip(path: PathBuf) -> (Session, LoadId, Playback, Receiver<()>) {
    let mut session = Session::default();
    let id = session.begin().unwrap();
    let (tx, wake) = sync_channel(1);
    let playback = Playback::start(id, path, 0, move || {
        let _ = tx.try_send(());
    })
    .unwrap();
    (session, id, playback, wake)
}

#[test]
fn album_art_is_optional_and_its_frame_cannot_confirm_audio() {
    let mut obs = super::super::Observed {
        loaded: true,
        aid: Some(1),
        cover: Some(true),
        has_frame: true,
        ..Default::default()
    };
    assert!(!obs.ready() && !obs.can_step_frames());
    obs.has_frame = false;
    obs.audio_samples = true;
    obs.audio_output = true;
    assert!(obs.ready());
    obs.audio_output = false;
    let now = Instant::now();
    assert_eq!(
        obs.check_wait(false, &mut Some(now), now + Duration::from_secs(16)),
        Err(Error::Audio)
    );
    obs.cover = Some(false);
    obs.has_frame = true;
    assert!(obs.ready());
}

/// A generated silent WAV with ordinary RIFF INFO tags. Neither lyrics nor
/// album art are present. A same-name file outside the gesture is not read.
pub(in crate::worker) fn tagged_audio() -> Vec<u8> {
    fn chunk(out: &mut Vec<u8>, key: &[u8; 4], bytes: &[u8]) {
        out.extend_from_slice(key);
        out.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
        out.extend_from_slice(bytes);
        if !bytes.len().is_multiple_of(2) {
            out.push(0);
        }
    }
    let mut info = b"INFO".to_vec();
    chunk(&mut info, b"INAM", b"Fixture title\0");
    chunk(&mut info, b"IART", b"Fixture artist\0");
    chunk(&mut info, b"IPRD", b"Fixture album\0");
    let mut wav = b"RIFF\0\0\0\0WAVE".to_vec();
    let mut format = b"\x01\0\x01\0".to_vec();
    format.extend_from_slice(&8_000u32.to_le_bytes());
    format.extend_from_slice(&16_000u32.to_le_bytes());
    format.extend_from_slice(b"\x02\0\x10\0");
    chunk(&mut wav, b"fmt ", &format);
    chunk(&mut wav, b"LIST", &info);
    chunk(&mut wav, b"data", &[0; 32_000]);
    let size = (wav.len() - 8) as u32;
    wav[4..8].copy_from_slice(&size.to_le_bytes());
    wav
}

#[test]
fn audio_card_uses_only_observed_tags_and_explicit_lyrics() {
    let dir = tempfile::tempdir().unwrap();
    let clip = dir.path().join("test.wav");
    std::fs::write(&clip, tagged_audio()).unwrap();
    std::fs::write(dir.path().join("test.lrc"), "[00:00]unselected").unwrap();
    let (mut session, id, playback, wake) = start_clip(clip);
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut sent = None;
    loop {
        wake.recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .unwrap();
        let Some(delivery) = playback.take() else {
            continue;
        };
        let update = delivery.unwrap();
        assert!(session.observe(id, update.state) && update.frame.is_none());
        let Some(song) = &update.subtitles.song else {
            continue;
        };
        assert!(!song.cover && song.embedded.is_none());
        if let Some(command) = sent {
            if update.receipts.contains(&Receipt::Applied(command)) {
                assert_eq!(song.rows.len(), 2);
                assert_eq!(song.rows[0].primary.as_deref(), Some("explicit"));
                break;
            }
        } else if song.title.is_some() && song.artist.is_some() {
            assert_eq!(song.title.as_deref(), Some("Fixture title"));
            assert_eq!(song.artist.as_deref(), Some("Fixture artist"));
            assert!(song.rows.is_empty());
            let cmd = session
                .command(Action::Subtitle(SubtitleAction::Attach(Primary)))
                .unwrap();
            let text = SubtitleTrack::parse("lrc", "[00:00]explicit\n[00:01]next").unwrap();
            playback.send_subtitle(cmd, text).unwrap();
            sent = Some(cmd);
        }
        assert!(Instant::now() < deadline);
    }
    playback.shutdown().unwrap();
}

#[test]
fn paused_bilingual_click_seeks_to_the_observed_pair_not_the_earlier_translation() {
    let dir = tempfile::tempdir().unwrap();
    let clip = dir.path().join("hall.wav");
    std::fs::write(&clip, tagged_audio()).unwrap();
    let (mut session, id, playback, wake) = start_clip(clip);
    let wait = |expected: Option<Command>, ready: fn(&crate::Update) -> bool| {
        let deadline = Instant::now() + Duration::from_secs(5);
        let (mut applied, mut last) = (expected.is_none(), None);
        while Instant::now() < deadline {
            if wake
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .is_err()
            {
                break;
            }
            let Some(delivery) = playback.take() else {
                continue;
            };
            let update = delivery.unwrap();
            assert_eq!(update.id, id);
            last = Some((update.state.paused, update.state.position));
            if let Some(command) = expected {
                assert!(!update.receipts.contains(&Receipt::Rejected(command)));
                applied |= update.receipts.contains(&Receipt::Applied(command));
            }
            if applied && ready(&update) {
                return update;
            }
        }
        panic!("missing state for {expected:?}, applied={applied}, last={last:?}");
    };
    let initial = wait(None, |u| {
        u.subtitles.song.is_some() && u.state.duration.is_some()
    });
    assert!(session.observe(id, initial.state));
    if !initial.state.paused {
        let pause = session.command(Action::Toggle).unwrap();
        playback.send(pause).unwrap();
        assert!(session.observe(id, wait(Some(pause), |u| u.state.paused).state));
    }
    let main = "[Script Info]\n[Events]\nFormat: Layer, Start, End, Text\nDialogue: 0,0:00:00.00,0:00:02.00,{\\b1}大厅, 东门";
    let other = "[offset:+500]\n[00:00.50]East door\n[00:01.25]Access check";
    for (slot, ext, words) in [(Primary, "ass", main), (Secondary, "lrc", other)] {
        let attach = session
            .command(Action::Subtitle(SubtitleAction::Attach(slot)))
            .unwrap();
        playback
            .send_subtitle(attach, SubtitleTrack::parse(ext, words).unwrap())
            .unwrap();
        assert!(session.observe(id, wait(Some(attach), |u| u.state.paused).state));
    }
    let delay = session
        .command(Action::Subtitle(SubtitleAction::DelayByMs(250)))
        .unwrap();
    playback.send(delay).unwrap();
    assert!(session.observe(id, wait(Some(delay), |u| u.subtitles.delay_ms == 250).state));
    let forward = session
        .command(Action::Seek(Duration::from_millis(1500)))
        .unwrap();
    playback.send(forward).unwrap();
    let shown = wait(Some(forward), |u| {
        u.state.paused && u.state.position == Duration::from_millis(1500)
    });
    assert!(session.observe(id, shown.state));
    let row = shown
        .subtitles
        .song
        .unwrap()
        .rows
        .into_iter()
        .find(|r| r.active)
        .unwrap();
    assert_eq!(
        (row.time, row.seek),
        (Duration::from_millis(250), Duration::from_secs(1))
    );
    assert_eq!(
        (row.primary.as_deref(), row.secondary.as_deref()),
        (Some("大厅, 东门"), Some("Access check"))
    );
    let click = session.command(Action::Seek(row.seek)).unwrap();
    playback.send(click).unwrap();
    let landed = wait(Some(click), |u| {
        u.state.paused && u.state.position == Duration::from_secs(1)
    });
    assert_eq!(
        (landed.subtitles.primary, landed.subtitles.secondary),
        (row.primary, row.secondary)
    );
    playback.shutdown().unwrap();
}

#[test]
fn embedded_line_seeks_follow_the_paused_primary_across_a_gap_and_reject_stale_input() {
    embedded_line_seeks(crate::timeline::CLIP, start_clip);
}

#[test]
fn one_video_thread_must_not_shorten_the_embedded_subtitle_search() {
    embedded_line_seeks(crate::timeline::CLIP, single_thread);
}

#[test]
fn interleaved_subtitles_beyond_the_paused_video_packet_queue() {
    embedded_line_seeks(&interleaved_movie(), single_thread);
}

// The same cue times and VFR gap as timeline.mkv, but with full I420
// frames. Reading the current frame need not demux the following line.
fn interleaved_movie() -> Vec<u8> {
    use crate::timeline::ebml_element as element;
    let info = [
        element(&[0x2a, 0xd7, 0xb1], &1_000_000_u32.to_be_bytes()),
        element(&[0x44, 0x89], &7500_f64.to_be_bytes()),
    ]
    .concat();
    let video = [
        element(&[0xb0], &320_u16.to_be_bytes()),
        element(&[0xba], &[192]),
        element(&[0x2e, 0xb5, 0x24], b"I420"),
    ]
    .concat();
    let video_track = [
        element(&[0xd7], &[1]),
        element(&[0x73, 0xc5], &[1]),
        element(&[0x83], &[1]),
        element(&[0x86], b"V_UNCOMPRESSED"),
        element(&[0x23, 0xe3, 0x83], &50_000_000_u32.to_be_bytes()),
        element(&[0xe0], &video),
    ]
    .concat();
    let subtitle_track = [
        element(&[0xd7], &[2]),
        element(&[0x73, 0xc5], &[2]),
        element(&[0x83], &[17]),
        element(&[0x88], &[0]),
        element(&[0x86], b"S_TEXT/UTF8"),
    ]
    .concat();
    let audio = [
        element(&[0xb5], &8000_f64.to_be_bytes()),
        element(&[0x9f], &[1]),
        element(&[0x62, 0x64], &[16]),
    ]
    .concat();
    let audio_track = [
        element(&[0xd7], &[3]),
        element(&[0x73, 0xc5], &[3]),
        element(&[0x83], &[2]),
        element(&[0x86], b"A_PCM/INT/LIT"),
        element(&[0xe1], &audio),
    ]
    .concat();
    let tracks = [
        element(&[0xae], &video_track),
        element(&[0xae], &subtitle_track),
        element(&[0xae], &audio_track),
    ]
    .concat();
    let mut segment = [
        element(&[0x15, 0x49, 0xa9, 0x66], &info),
        element(&[0x16, 0x54, 0xae, 0x6b], &tracks),
    ]
    .concat();
    for second in [0_u16, 1, 3, 4, 5] {
        for ms in (0_u16..1000).step_by(50) {
            let mut cluster = element(&[0xe7], &(1500 + second * 1000 + ms).to_be_bytes());
            let mut audio = [0; 804];
            audio[0] = 0x83;
            audio[3] = 0x80;
            cluster.extend(element(&[0xa3], &audio));
            if ms == 250 {
                let block = [&[0x82, 0, 0, 0][..], format!("TAG-{second}").as_bytes()].concat();
                let group = [
                    element(&[0xa1], &block),
                    element(&[0x9b], &500_u16.to_be_bytes()),
                ]
                .concat();
                cluster.extend(element(&[0xa0], &group));
            }
            if !matches!(second, 1 | 4) || ms.is_multiple_of(100) {
                let mut frame = vec![0x80; 4 + 320 * 192 * 3 / 2];
                frame[0] = 0x81;
                frame[1..3].copy_from_slice(&0_u16.to_be_bytes());
                cluster.extend(element(&[0xa3], &frame));
            }
            segment.extend(element(&[0x1f, 0x43, 0xb6, 0x75], &cluster));
        }
    }
    let mut file = crate::timeline::CLIP[..40].to_vec();
    file.extend(element(&[0x18, 0x53, 0x80, 0x67], &segment));
    file
}

fn single_thread(path: PathBuf) -> (Session, LoadId, Playback, Receiver<()>) {
    use crate::{Shared, VideoOutput, worker};
    use iris_base::rt::{ThreadRole, spawn_thread};

    let mut session = Session::default();
    let id = session.begin().unwrap();
    let (tx, wake) = sync_channel(1);
    let shared = Arc::new(Shared::new(VideoOutput::Software));
    let inner = Arc::clone(&shared);
    let (commands, incoming) = sync_channel(crate::COMMAND_LIMIT);
    let thread = spawn_thread(ThreadRole::MpvEventPump, move || {
        let client = Arc::new(worker::open(0.into()).unwrap());
        client.command(&["set", "vd-lavc-threads", "1"]).unwrap();
        assert_eq!(client.get_property_f64("vd-lavc-threads").unwrap(), 1.0);
        let option = "demuxer-readahead-secs";
        let original = client.get_property_f64(option).unwrap();
        let cache = client
            .get_property_string("demuxer-seekable-cache")
            .unwrap();
        let bytes = client.get_property_f64("demuxer-max-bytes").unwrap();
        assert_eq!(
            client.get_property_f64("demuxer-max-back-bytes").unwrap(),
            0.0
        );
        let preroll = client.get_property_f64("hr-seek-demuxer-offset").unwrap();
        assert_eq!(cache, "yes");
        worker::pump(
            id,
            path.to_str().unwrap(),
            0.into(),
            &inner,
            incoming,
            |_| {
                let _ = tx.try_send(());
            },
            Arc::clone(&client),
        )
        .unwrap();
        // The scenario finishes with the internal track switched off.
        assert_eq!(client.get_property_f64(option).unwrap(), original);
        assert_eq!(
            client
                .get_property_string("demuxer-seekable-cache")
                .unwrap(),
            cache
        );
        assert_eq!(client.get_property_f64("demuxer-max-bytes").unwrap(), bytes);
        assert_eq!(
            client.get_property_f64("demuxer-max-back-bytes").unwrap(),
            0.0
        );
        assert_eq!(
            client.get_property_f64("hr-seek-demuxer-offset").unwrap(),
            preroll
        );
    })
    .unwrap();
    let playback = Playback {
        id,
        shared,
        commands,
        thread: Some(thread),
        preview_worker: None,
    };
    (session, id, playback, wake)
}

fn embedded_line_seeks(
    source: &[u8],
    start: impl FnOnce(PathBuf) -> (Session, LoadId, Playback, Receiver<()>),
) {
    let dir = tempfile::tempdir().unwrap();
    let clip = dir.path().join("embedded.mkv");
    std::fs::write(&clip, source).unwrap();
    let (mut session, id, playback, wake) = start(clip);
    let wait = |expected: &[Receipt], ready: fn(&crate::Update) -> bool| {
        let until = Instant::now() + Duration::from_secs(5);
        let mut seen = Vec::new();
        let mut last = None;
        while let Some(left) = until.checked_duration_since(Instant::now()) {
            if wake.recv_timeout(left).is_err() {
                break;
            }
            let Some(delivery) = playback.take() else {
                continue;
            };
            let update = delivery.unwrap();
            assert_eq!(update.id, id);
            last = Some((
                update.state.position,
                update.state.paused,
                update.subtitles.embedded_selected,
            ));
            seen.extend_from_slice(&update.receipts);
            assert!(
                expected.starts_with(&seen),
                "expected={expected:?}, seen={seen:?}, last={last:?}"
            );
            if seen == expected && ready(&update) {
                return update;
            }
        }
        panic!("expected={expected:?}, seen={seen:?}, last={last:?}");
    };
    let initial = wait(&[], |u| {
        u.subtitles.embedded.len() == 1 && u.state.duration.is_some()
    });
    assert!(session.observe(id, initial.state));
    let send = |action| {
        let cmd = session.command(action).unwrap();
        playback.send(cmd).unwrap();
        cmd
    };
    if !initial.state.paused {
        wait(&[Receipt::Applied(send(Action::Toggle))], |u| {
            u.state.paused
        });
    }
    let select = |id| Action::Subtitle(initial.subtitles.select_embedded(id));
    let on = select(Some(initial.subtitles.embedded[0].id));
    let start = [
        send(on),
        send(Action::Seek(Duration::from_millis(450))),
        send(Action::Subtitle(SubtitleAction::DelayByMs(100))),
    ];
    wait(&start.map(Receipt::Applied), |u| {
        u.state.paused && u.subtitles.embedded_text.as_deref() == Some("TAG-0")
    });
    // This file has a deliberately different cue schedule from the MKV.
    let attach = session
        .command(Action::Subtitle(SubtitleAction::Attach(Secondary)))
        .unwrap();
    let other = SubtitleTrack::parse(
        "lrc",
        "[00:00]one\n[00:00.80]two\n[00:02]three\n[00:02.50]four\n[00:03.50]five",
    )
    .unwrap();
    playback.send_subtitle(attach, other).unwrap();
    let shown = wait(&[Receipt::Applied(attach)], |u| {
        u.subtitles.secondary.is_some()
    });
    let line = |forward| {
        Action::Subtitle(
            shown
                .subtitles
                .seek_line(forward, shown.state.duration)
                .unwrap(),
        )
    };
    let next = line(true);
    let previous = line(false);
    // The first two presses must advance two *different* lines, past the 2–3 s gap.
    let pair = [send(next), send(next)];
    let advanced = wait(&pair.map(Receipt::Applied), |u| {
        u.subtitles.embedded_text.as_deref() == Some("TAG-3")
    });
    assert!(advanced.state.paused);
    assert_eq!(advanced.state.position, Duration::from_millis(3400));
    assert_eq!(advanced.subtitles.secondary.as_deref(), Some("four"));
    let back = wait(&[Receipt::Applied(send(previous))], |u| {
        u.subtitles.embedded_text.as_deref() == Some("TAG-1")
    });
    assert!(back.state.paused);
    assert_eq!(back.state.position, Duration::from_millis(1400));
    let first = wait(&[Receipt::Applied(send(previous))], |u| {
        u.subtitles.embedded_text.as_deref() == Some("TAG-0")
    });
    assert!(first.state.paused);
    assert_eq!(first.state.position, Duration::from_millis(400));
    let edge = [
        Receipt::Rejected(send(previous)),
        Receipt::Rejected(send(previous)),
        Receipt::Applied(send(next)),
    ];
    let after = wait(&edge, |u| {
        u.subtitles.embedded_text.as_deref() == Some("TAG-1")
    });
    let stale = [
        Receipt::Applied(send(select(None))),
        Receipt::Applied(send(on)),
        Receipt::Rejected(send(next)),
    ];
    let restored = wait(&stale, |u| u.subtitles.embedded_selected.is_some());
    assert!(restored.state.paused && restored.state.position == after.state.position);
    let step = |forward| {
        Action::Subtitle(
            restored
                .subtitles
                .seek_line(forward, restored.state.duration)
                .unwrap(),
        )
    };
    let steps = [send(step(true)), send(step(true)), send(step(true))];
    let last = wait(&steps.map(Receipt::Applied), |u| {
        u.subtitles.embedded_text.as_deref() == Some("TAG-5")
    });
    assert!(last.state.paused);
    assert_eq!(last.state.position, Duration::from_millis(5400));
    let end = [
        Receipt::Rejected(send(step(true))),
        Receipt::Rejected(send(step(true))),
        Receipt::Applied(send(step(false))),
    ];
    let previous = wait(&end, |u| {
        u.subtitles.embedded_text.as_deref() == Some("TAG-4")
    });
    assert!(previous.state.paused);
    assert_eq!(previous.state.position, Duration::from_millis(4400));
    // Check each landing after a fresh sid selection as well as the
    // uninterrupted three-command burst above.
    let reselect = [
        Receipt::Applied(send(select(None))),
        Receipt::Applied(send(Action::Seek(Duration::from_millis(1400)))),
        Receipt::Applied(send(on)),
    ];
    let reselected = wait(&reselect, |u| u.subtitles.embedded_selected.is_some());
    assert_eq!(reselected.state.position, Duration::from_millis(1400));
    let step = Action::Subtitle(
        reselected
            .subtitles
            .seek_line(true, reselected.state.duration)
            .unwrap(),
    );
    let forward = |target, ready| {
        let moved = wait(&[Receipt::Applied(send(step))], ready);
        assert_eq!(moved.state.position, Duration::from_millis(target));
        assert!(moved.state.paused);
    };
    forward(3400, |u| {
        u.subtitles.embedded_text.as_deref() == Some("TAG-3")
    });
    forward(4400, |u| {
        u.subtitles.embedded_text.as_deref() == Some("TAG-4")
    });
    forward(5400, |u| {
        u.subtitles.embedded_text.as_deref() == Some("TAG-5")
    });
    // A fresh sid can also be followed immediately by a normal seek.
    // Wait for the cue on the decoded frame, not just the requested PTS.
    let rewind = [
        send(select(None)),
        send(Action::Seek(Duration::from_millis(400))),
    ];
    wait(&rewind.map(Receipt::Applied), |u| {
        u.subtitles.embedded_selected.is_none() && u.state.position == Duration::from_millis(400)
    });
    let seek = [send(on), send(Action::Seek(Duration::from_millis(4400)))];
    let landed = wait(&seek.map(Receipt::Applied), |u| {
        u.subtitles.embedded_text.as_deref() == Some("TAG-4")
    });
    assert!(landed.state.paused);
    assert_eq!(landed.state.position, Duration::from_millis(4400));
    let reset = [
        send(select(None)),
        send(Action::Seek(Duration::from_millis(150))),
    ];
    let secondary = wait(&reset.map(Receipt::Applied), |u| {
        u.subtitles.embedded_selected.is_none() && u.subtitles.secondary.as_deref() == Some("one")
    });
    let external = Action::Subtitle(
        secondary
            .subtitles
            .seek_line(true, secondary.state.duration)
            .unwrap(),
    );
    // 2.1 s lands on the 3.0 s frame. The next request must skip 2.6 s,
    // which is in the same missing interval, and continue to 3.6 s.
    let advanced = wait(
        &[send(external), send(external), send(external)].map(Receipt::Applied),
        |u| u.subtitles.secondary.as_deref() == Some("five"),
    );
    assert!(advanced.state.paused);
    assert_eq!(advanced.state.position, Duration::from_millis(3600));
    playback.shutdown().unwrap();
}

#[test]
fn a_rejected_track_change_keeps_the_local_movie_and_previous_cue() {
    let dir = tempfile::tempdir().unwrap();
    let clip = dir.path().join("captions.mkv");
    std::fs::write(&clip, crate::timeline::CLIP).unwrap();
    let (mut session, id, playback, wake) = start_clip(clip);
    let wait = |receipt: Option<Receipt>| {
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            wake.recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .unwrap();
            if let Some(update) = playback.take() {
                let update = update.unwrap();
                assert_eq!(update.id, id);
                if receipt.is_none_or(|expected| update.receipts.contains(&expected)) {
                    return update;
                }
            }
        }
        panic!("missing subtitle receipt");
    };
    assert!(session.observe(id, wait(None).state));
    let send = |action| session.command(Action::Subtitle(action)).unwrap();
    let attach = send(SubtitleAction::Attach(Primary));
    let track =
        SubtitleTrack::parse("srt", "1\n00:00:00,000 --> 00:00:30,000\nlocal cue\n").unwrap();
    playback.send_subtitle(attach, track).unwrap();
    let current = wait(Some(Receipt::Applied(attach)));
    assert_eq!(current.subtitles.primary.as_deref(), Some("local cue"));
    let stale = send(SubtitleAction::Select(Secondary, Some(998)));
    playback.send(stale).unwrap();
    let after = wait(Some(Receipt::Rejected(stale)));
    assert_eq!(
        (after.subtitles.primary, after.subtitles.selected),
        (current.subtitles.primary, current.subtitles.selected)
    );
    let remove = send(SubtitleAction::Remove(1));
    playback.send(remove).unwrap();
    assert_eq!(
        wait(Some(Receipt::Applied(remove))).subtitles,
        SubtitleSnapshot {
            embedded: current.subtitles.embedded,
            embedded_revision: current.subtitles.embedded_revision,
            ..SubtitleSnapshot::default()
        }
    );
    playback.shutdown().unwrap();
}
