use super::*;
use iris_core::{Action, Session, State};
use std::{fs, sync::mpsc};

#[test]
fn replacing_the_file_and_revoking_visibility_prevent_preview() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("selected.mkv");
    fs::write(&file, b"Original").unwrap();
    let grant = Grant::capture(&file).unwrap();
    assert!(grant.valid());
    fs::write(&file, b"New").unwrap();
    assert!(!grant.valid());
    let shared = Shared::new(VideoOutput::Software);
    let token = CancelToken::new();
    assert!(!active(&shared, &token));
    shared.timed_video.store(true, Ordering::Release);
    assert!(active(&shared, &token));
    shared.visible.store(false, Ordering::Release);
    assert!(!active(&shared, &token));
    token.cancel();
    shared.visible.store(true, Ordering::Release);
    assert!(!active(&shared, &token));
    shared.stop.cancel();
    assert!(!active(&shared, &CancelToken::new()));
}

#[test]
fn real_preview_decodes_a_different_frame_without_moving_the_paused_player() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("video.mkv");
    fs::write(&path, crate::timeline::CLIP).unwrap();
    let mut session = Session::default();
    let id = session.begin().unwrap();
    let (send, wake) = mpsc::sync_channel(1);
    let mut playback = Playback::start(id, path, 50, move || {
        let _ = send.try_send(());
    })
    .unwrap();
    let until = Instant::now() + Duration::from_secs(8);
    let wait = |playback: &Playback, accept: fn(State) -> bool| loop {
        wake.recv_timeout(until.saturating_duration_since(Instant::now()))
            .unwrap();
        if let Some(next) = playback.take() {
            let update = next.unwrap();
            if accept(update.state) {
                return update.state;
            }
        }
    };
    assert!(session.observe(id, wait(&playback, |s| s.can_step_frames)));
    playback
        .send(session.command(Action::Toggle).unwrap())
        .unwrap();
    let paused = wait(&playback, |s| s.paused);
    assert!(session.observe(id, paused));
    let (tx, rx) = mpsc::sync_channel(1);
    let target = Duration::from_millis(3100);
    let token = CancelToken::new();
    playback
        .preview(target, token, move |result| {
            let _ = tx.try_send(result);
        })
        .unwrap();
    let preview = rx.recv_timeout(Duration::from_secs(4)).unwrap().unwrap();
    assert_eq!(preview.load, id);
    assert_eq!((preview.width, preview.height), SIZE);
    assert!(preview.at.abs_diff(target) <= Duration::from_millis(100));
    let center = ((SIZE.1 / 2 * SIZE.0 + SIZE.0 / 2) * 4) as usize;
    assert!(
        preview.bgra[center..center + 3]
            .iter()
            .all(|c| c.abs_diff(133) < 10)
    );
    playback
        .send(session.command(Action::Mute(true)).unwrap())
        .unwrap();
    let confirmed = wait(&playback, |s| s.muted);
    assert!(
        confirmed.paused
            && confirmed.position.abs_diff(paused.position) < Duration::from_millis(80)
    );
    playback.shutdown().unwrap();
}
