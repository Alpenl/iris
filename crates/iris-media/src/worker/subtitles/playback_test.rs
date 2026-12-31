//! Real worker and coalesced command receipts with a reversible local clip.
use super::*;
use iris_core::{Receipt, Session};
use std::{sync::mpsc::sync_channel, time::Instant};

#[test]
fn album_art_is_optional_and_its_frame_cannot_confirm_audio() {
    let mut observed = super::super::Observed {
        loaded: true,
        aid: Some(1),
        cover: Some(true),
        has_frame: true,
        ..Default::default()
    };
    assert!(!observed.ready());
    assert!(!observed.can_step_frames());
    observed.has_frame = false;
    observed.audio_samples = true;
    observed.audio_output = true;
    assert!(observed.ready());
    observed.audio_output = false;
    let now = Instant::now();
    let mut deadline = Some(now);
    assert_eq!(
        observed.check_wait(false, &mut deadline, now + Duration::from_secs(16)),
        Err(Error::Audio)
    );
    observed.cover = Some(false);
    observed.has_frame = true;
    assert!(observed.ready());
}

/// A generated silent WAV with ordinary RIFF INFO tags. Neither lyrics nor
/// album art are present. A same-name file outside the gesture is not read.
fn tagged_audio() -> Vec<u8> {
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
    let mut session = Session::default();
    let id = session.begin().unwrap();
    let (tx, wake) = sync_channel(1);
    let playback = Playback::start(id, clip, 0, move || {
        let _ = tx.try_send(());
    })
    .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut sent = None;
    loop {
        wake.recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .unwrap();
        let Some(delivery) = playback.take() else {
            continue;
        };
        let update = delivery.unwrap();
        assert!(session.observe(id, update.state));
        assert!(update.frame.is_none());
        let Some(song) = &update.subtitles.song else {
            continue;
        };
        assert!(!song.cover);
        assert!(song.embedded.is_none());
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
    let mut session = Session::default();
    let id = session.begin().unwrap();
    let (tx, wake) = sync_channel(1);
    let playback = Playback::start(id, clip, 0, move || {
        let _ = tx.try_send(());
    })
    .unwrap();
    let wait = |expected: Option<Command>, ready: fn(&crate::Update) -> bool| {
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut applied = expected.is_none();
        let mut last = None;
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
        panic!("missing state for {expected:?}, applied={applied}, last pause and time={last:?}");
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
    let main = r"[Script Info]
[Events]
Format: Layer, Start, End, Text
Dialogue: 0,0:00:00.00,0:00:02.00,{\b1}大厅, 东门";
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
    let song = shown.subtitles.song.unwrap();
    let row = song.rows.iter().find(|row| row.active).unwrap();
    assert_eq!(row.time, Duration::from_millis(250));
    assert_eq!(row.primary.as_deref(), Some("大厅, 东门"));
    assert_eq!(row.secondary.as_deref(), Some("Access check"));
    assert_eq!(row.seek, Duration::from_secs(1));
    let click = session.command(Action::Seek(row.seek)).unwrap();
    playback.send(click).unwrap();
    let landed = wait(Some(click), |u| {
        u.state.paused && u.state.position == Duration::from_secs(1)
    });
    assert_eq!(landed.subtitles.primary, row.primary);
    assert_eq!(landed.subtitles.secondary, row.secondary);
    playback.shutdown().unwrap();
}

#[test]
fn a_rejected_track_change_keeps_the_local_movie_and_previous_cue() {
    let dir = tempfile::tempdir().unwrap();
    let clip = dir.path().join("captions.mkv");
    std::fs::write(&clip, crate::timeline::CLIP).unwrap();
    let mut session = Session::default();
    let id = session.begin().unwrap();
    let (tx, wake) = sync_channel(1);
    let playback = Playback::start(id, clip, 0, move || {
        let _ = tx.try_send(());
    })
    .unwrap();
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
    assert_eq!(after.subtitles.primary, current.subtitles.primary);
    assert_eq!(after.subtitles.selected, current.subtitles.selected);
    let remove = send(SubtitleAction::Remove(1));
    playback.send(remove).unwrap();
    assert_eq!(
        wait(Some(Receipt::Applied(remove))).subtitles,
        SubtitleSnapshot {
            embedded: current.subtitles.embedded,
            ..SubtitleSnapshot::default()
        }
    );
    playback.shutdown().unwrap();
}
