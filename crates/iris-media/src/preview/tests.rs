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

    let original = dir.path().join("video.mkv");
    assert!(
        playback
            .software_probe(&dir.path().join("other.mkv"), target)
            .is_none()
    );
    let candidate = playback.software_probe(&original, target).unwrap();
    let stale = playback.software_probe(&original, target).unwrap();
    playback.shutdown().unwrap();
    let checked = candidate.check(&CancelToken::new()).unwrap();
    let next = session.begin().unwrap();
    let (tx, rx) = mpsc::sync_channel(1);
    let resumed = checked
        .start(
            next,
            original.clone(),
            50.into(),
            Default::default(),
            move || {
                let _ = tx.try_send(());
            },
        )
        .unwrap();
    rx.recv_timeout(Duration::from_secs(4)).unwrap();
    let first = resumed.take().unwrap().unwrap();
    assert_eq!(first.id, next);
    assert!(first.state.paused && first.state.can_step_frames);
    assert_eq!(first.state.hwdec, Some(iris_core::Hwdec::Off));
    assert_eq!(first.state.hwdec_active, Some(false));
    assert!(first.state.position.abs_diff(target) <= Duration::from_millis(100));
    assert!(matches!(first.frame, Some(Frame::Bgra { .. })));
    resumed.shutdown().unwrap();

    fs::write(&original, b"not the selected revision").unwrap();
    assert!(stale.check(&CancelToken::new()).is_none());
}

#[test]
fn recovery_cannot_start_a_replaced_original_or_reuse_its_load() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("original.mkv");
    fs::write(&path, crate::timeline::CLIP).unwrap();
    let source = Grant::capture(&path).unwrap();
    let mut session = Session::default();
    let id = session.begin().unwrap();
    let offer = || {
        SoftwareResume(SoftwareProbe {
            source: source.clone(),
            load: id,
            position: Duration::from_millis(3100),
        })
    };
    assert!(
        offer()
            .start(id, path.clone(), 50.into(), Default::default(), || {})
            .is_err()
    );
    let next = session.begin().unwrap();
    assert!(
        offer()
            .start(
                next,
                dir.path().join("other.mkv"),
                50.into(),
                Default::default(),
                || {}
            )
            .is_err()
    );
    fs::write(&path, b"changed").unwrap();
    let (send, wake) = mpsc::sync_channel(1);
    let playback = offer()
        .start(next, path, 50.into(), Default::default(), move || {
            let _ = send.try_send(());
        })
        .unwrap();
    wake.recv_timeout(Duration::from_secs(4)).unwrap();
    assert!(matches!(playback.take(), Some(Err(Error::Open))));
    playback.shutdown().unwrap();
}

#[test]
fn a_poster_needs_no_player_and_respects_the_observed_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("video.mkv");
    fs::write(&path, crate::timeline::CLIP).unwrap();
    let stamp = FileStamp::read(&path).unwrap();
    let stop = CancelToken::new();
    let tile = poster(&path, stamp, None, &stop).unwrap().unwrap();
    assert_eq!(Some(tile.revision), stamp);
    assert_eq!(tile.bgra.len(), (tile.width * tile.height * 4) as usize);
    assert!(poster(&path, stamp, stamp, &stop).unwrap().is_none());
    fs::write(&path, b"not a video").unwrap();
    assert!(matches!(
        poster(&path, stamp, None, &stop),
        Err(Error::Open)
    ));
    assert!(matches!(poster(&path, None, None, &stop), Err(Error::Open)));
    stop.cancel();
    assert!(matches!(
        poster(&path, None, None, &stop),
        Err(Error::Closed)
    ));
    assert_eq!(
        resume_frame(&path, Duration::from_secs(1), (128, 72), &stop).err(),
        Some(Error::Closed)
    );
    let live = CancelToken::new();
    for bad_size in [
        (0, 72),
        (128, 0),
        (4097, 16),
        (1920, 1081),
        (u32::MAX, u32::MAX),
    ] {
        assert_eq!(
            resume_frame(&path, Duration::from_secs(1), bad_size, &live).err(),
            Some(Error::ImageLimit)
        );
    }
}

#[test]
fn ir054_preview_gate_aborts_and_waits_for_active_decoders_on_drain() {
    let gate = Arc::new(PreviewGate::new());
    let guard = gate.enter().expect("fresh gate admits decoder");
    assert!(!gate.is_shutting_down());

    let drainer = Arc::clone(&gate);
    let drained = Arc::new(AtomicBool::new(false));
    let drained_flag = Arc::clone(&drained);
    let handle = std::thread::spawn(move || {
        drainer.drain();
        drained_flag.store(true, Ordering::Release);
    });

    // Wait until drain() has flipped shutting_down, while our guard is still held.
    let deadline = Instant::now() + Duration::from_secs(2);
    while !gate.is_shutting_down() {
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(2));
    }
    // New decoders must be rejected immediately once shutdown begins, and
    // drain() must remain blocked until the active guard drops.
    assert!(gate.enter().is_none());
    thread::sleep(Duration::from_millis(15));
    assert!(!drained.load(Ordering::Acquire));

    drop(guard);
    handle.join().unwrap();
    assert!(drained.load(Ordering::Acquire));
    assert!(gate.enter().is_none());
}
