//! Real interlaced raw video. There is no compressed bitstream to
//! accelerate. An accepted automatic policy must still report software.
use iris_core::{Action, DeinterlaceMode, Hwdec, LoadId, Receipt, Session, State};
use iris_media::{Frame, Playback};
use std::{
    sync::mpsc,
    time::{Duration, Instant},
};

fn fields() -> Vec<u8> {
    let mut data = b"YUV4MPEG2 W80 H48 F25:1 It A1:1 C420jpeg\n".to_vec();
    for frame in 0..200 {
        data.extend_from_slice(b"FRAME\n");
        for row in 0..48 {
            // The right edge moves once per field. The left marker
            // changes at exactly four seconds in both fields.
            let edge = (2 * frame + row % 2) % 40;
            data.extend_from_slice(&[if frame < 100 { 45 } else { 205 }; 40]);
            data.extend((0..40).map(|x| if x < edge { 210 } else { 25 }));
        }
        data.extend_from_slice(&[128; 40 * 24 * 2]);
    }
    data
}

fn marker(frame: &Frame, bright: bool) -> bool {
    match frame {
        Frame::Bgra {
            width,
            height,
            bgra,
        } => {
            assert_eq!((*width, *height), (80, 48));
            let offset = 4 * (80 * 24 + 20);
            let sample = &bgra[offset..offset + 3];
            sample
                .iter()
                .all(|&v| if bright { v > 170 } else { v < 75 })
        }
        #[cfg(target_os = "macos")]
        Frame::Surface(_) => panic!("software output requested"),
    }
}

fn start(dir: &tempfile::TempDir, id: LoadId) -> (Playback, mpsc::Receiver<()>) {
    let path = dir.path().join("fields.y4m");
    std::fs::write(&path, fields()).unwrap();
    let (tx, wake) = mpsc::sync_channel(1);
    let player = Playback::start(id, path, 0, move || {
        let _ = tx.try_send(());
    })
    .unwrap();
    (player, wake)
}

fn wait(
    player: &Playback,
    wake: &mpsc::Receiver<()>,
    id: LoadId,
    expected: Option<Receipt>,
    bright: Option<bool>,
    accept: impl Fn(State) -> bool,
) -> State {
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut received = expected.is_none();
    let mut seen = bright.is_none();
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        assert!(!remaining.is_zero(), "timeout for {expected:?}");
        wake.recv_timeout(remaining).unwrap();
        let Some(update) = player.take() else {
            continue;
        };
        let update = update.expect("keep the original decoder alive");
        assert_eq!(update.id, id);
        for receipt in update.receipts {
            assert!(!received, "duplicate or unsolicited receipt");
            assert_eq!(Some(receipt), expected);
            received = true;
        }
        if let (Some(bright), Some(frame)) = (bright, update.frame.as_ref()) {
            seen = marker(frame, bright);
        }
        if received && seen && accept(update.state) {
            return update.state;
        }
    }
}

#[test]
fn interlaced_raw_video_keeps_the_same_paused_load_through_software_fallback() {
    let dir = tempfile::tempdir().unwrap();
    let mut session = Session::default();
    let id = session.begin().unwrap();
    let (player, wake) = start(&dir, id);
    let first = wait(&player, &wake, id, None, Some(false), |state| {
        state.can_step_frames
            && state.duration.is_some()
            && state.hwdec == Some(Hwdec::Off)
            && state.hwdec_active == Some(false)
            && state.deinterlace.is_some()
    });
    assert!(session.observe(id, first));
    let mut apply = |action, bright| {
        let command = session.command(action).unwrap();
        player.send(command).unwrap();
        let next = wait(
            &player,
            &wake,
            id,
            Some(Receipt::Applied(command)),
            bright,
            |state| {
                state.paused
                    && !state.ended
                    && match action {
                        Action::Seek(target) => {
                            state.position.abs_diff(target) <= Duration::from_millis(40)
                        }
                        Action::Hwdec(mode) => {
                            state.hwdec == Some(mode) && state.hwdec_active == Some(false)
                        }
                        Action::Deinterlace(mode) => state.deinterlace == Some(mode),
                        Action::Toggle => true,
                        _ => unreachable!(),
                    }
            },
        );
        assert!(session.observe(id, next));
    };
    apply(Action::Toggle, None);
    apply(Action::Hwdec(Hwdec::AutoSafe), None);
    apply(Action::Deinterlace(DeinterlaceMode::Yes), None);
    apply(Action::Seek(Duration::from_secs(5)), Some(true));
    apply(Action::Hwdec(Hwdec::Off), None);
    apply(Action::Deinterlace(DeinterlaceMode::No), None);
    apply(Action::Seek(Duration::from_secs(1)), Some(false));
    player.shutdown().unwrap();
    dir.close().unwrap();
}

#[test]
fn auto_deinterlace_follows_the_linked_decoder_and_preserves_the_paused_video() {
    // Ask the linked option parser independently. Some system versions
    // support only yes/no. Do not silently map "auto" to either of them.
    let supports_auto = {
        let mut native = iris_mpv::Mpv::create().unwrap();
        native.set_option("deinterlace", "no").unwrap();
        native.set_option("deinterlace", "auto").is_ok()
    };
    let dir = tempfile::tempdir().unwrap();
    let mut session = Session::default();
    let id = session.begin().unwrap();
    let (player, wake) = start(&dir, id);
    let first = wait(&player, &wake, id, None, Some(false), |s| {
        s.can_step_frames && s.duration.is_some() && s.deinterlace.is_some()
    });
    assert!(session.observe(id, first));
    let pause = session.command(Action::Toggle).unwrap();
    player.send(pause).unwrap();
    let paused = wait(
        &player,
        &wake,
        id,
        Some(Receipt::Applied(pause)),
        None,
        |s| s.paused,
    );
    assert!(session.observe(id, paused));
    let auto = session
        .command(Action::Deinterlace(DeinterlaceMode::Auto))
        .unwrap();
    player.send(auto).unwrap();
    let (receipt, mode) = if supports_auto {
        (Receipt::Applied(auto), Some(DeinterlaceMode::Auto))
    } else {
        (Receipt::Rejected(auto), paused.deinterlace)
    };
    let next = wait(&player, &wake, id, Some(receipt), None, |_| true);
    assert!(next.paused && !next.ended);
    assert_eq!(next.deinterlace, mode);
    assert!(session.observe(id, next));
    let target = Duration::from_secs(5);
    let seek = session.command(Action::Seek(target)).unwrap();
    player.send(seek).unwrap();
    wait(
        &player,
        &wake,
        id,
        Some(Receipt::Applied(seek)),
        Some(true),
        |s| s.paused && !s.ended && s.position.abs_diff(target) <= Duration::from_millis(40),
    );
    player.shutdown().unwrap();
    dir.close().unwrap();
}
