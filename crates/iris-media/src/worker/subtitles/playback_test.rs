//! Real worker and coalesced command receipts with a reversible local clip.
use super::*;
use iris_core::{Receipt, Session};
use std::{sync::mpsc::sync_channel, time::Instant};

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
        SubtitleSnapshot::default()
    );
    playback.shutdown().unwrap();
}
