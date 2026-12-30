//! The quadrants have independent luma levels. Uniform color bars cannot
//! distinguish a changed rotation tag from a changed video image.
use iris_core::{Action, Session, VideoAction::*};
use iris_media::{Frame, Playback, Update, VideoAspect::*};
use std::{
    sync::mpsc,
    time::{Duration, Instant},
};

fn quadrants(frame: &Frame) -> ((u32, u32), [u8; 4]) {
    let (w, h, pixels) = match frame {
        Frame::Bgra {
            width,
            height,
            bgra,
        } => (*width, *height, bgra),
        #[cfg(target_os = "macos")]
        Frame::Surface(_) => panic!("expected software rendering"),
    };
    let levels = [(1, 1), (3, 1), (1, 3), (3, 3)].map(|(x, y)| {
        let index = ((y * h / 4 * w + x * w / 4) * 4) as usize;
        assert_eq!(pixels[index + 3], 255);
        // Grayscale 45,95,145,195 in video range or full range.
        match pixels[index] {
            25..=55 => 1,
            80..=110 => 2,
            135..=165 => 3,
            185..=220 => 4,
            value => panic!("unexpected quadrant luma {value}"),
        }
    });
    ((w, h), levels)
}

#[test]
fn paused_transforms_redraw_real_pixels_without_moving_the_clock() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("corners.y4m");
    let mut bytes = b"YUV4MPEG2 W80 H48 F1:1 Ip A1:1 C420jpeg\n".to_vec();
    for _ in 0..6 {
        bytes.extend_from_slice(b"FRAME\n");
        for (left, right) in [(45, 95), (145, 195)] {
            for _ in 0..24 {
                bytes.extend_from_slice(&[left; 40]);
                bytes.extend_from_slice(&[right; 40]);
            }
        }
        bytes.extend_from_slice(&[128; 80 * 24]);
    }
    std::fs::write(&file, bytes).unwrap();
    let mut session = Session::default();
    let id = session.begin().unwrap();
    let (tx, rx) = mpsc::sync_channel(1);
    let player = Playback::start(id, file, 0, move || {
        let _ = tx.try_send(());
    })
    .unwrap();
    let deadline = Instant::now() + Duration::from_secs(8);
    let wait = |check: &dyn Fn(&Update) -> bool| loop {
        assert!(Instant::now() < deadline, "missing transformed frame");
        rx.recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .unwrap();
        if let Some(delivery) = player.take() {
            let update = delivery.unwrap();
            assert!(
                update
                    .receipts
                    .iter()
                    .all(|r| matches!(r, iris_core::Receipt::Applied(_)))
            );
            if check(&update) {
                break update;
            }
        }
    };
    let first = wait(&|u| u.video.is_some() && u.frame.is_some());
    assert_eq!(
        quadrants(first.frame.as_ref().unwrap()),
        ((80, 48), [1, 2, 3, 4])
    );
    assert!(session.observe(id, first.state));
    let send = |action| player.send(session.command(action).unwrap()).unwrap();
    send(Action::Toggle);
    let paused = wait(&|u| u.state.paused);
    for (action, size, corners) in [
        (RotateClockwise, (48, 80), [3, 1, 4, 2]),
        (FlipHorizontal, (48, 80), [1, 3, 2, 4]),
        (RotateCounterclockwise, (80, 48), [3, 4, 1, 2]),
        (FlipVertical, (80, 48), [1, 2, 3, 4]),
    ] {
        send(Action::Video(action));
        let frame = wait(&|u| {
            u.frame
                .as_ref()
                .is_some_and(|f| quadrants(f) == (size, corners))
        });
        assert!(frame.state.paused);
        assert_eq!(frame.state.position, paused.state.position);
    }
    for (mode, expected) in [
        (Ratio16x9, (160., 90.)),
        (Ratio4x3, (120., 90.)),
        (Ratio21x9, (160., 480. / 7.)),
        (FillCrop, (160., 96.)),
        (Original, (150., 90.)),
    ] {
        send(Action::Video(CycleAspect));
        let frame = wait(&|u| u.frame.is_some() && u.video.is_some_and(|v| v.aspect() == mode));
        let (w, h) = frame.video.unwrap().fit(160., 90.).unwrap();
        assert!((w - expected.0).abs() < 0.01 && (h - expected.1).abs() < 0.01);
        assert!(frame.state.paused);
        assert_eq!(frame.state.position, paused.state.position);
    }
    send(Action::Video(ZoomIn));
    let zoomed = wait(&|u| u.frame.is_some() && u.video.is_some_and(|v| v.zoom() > 1.));
    let z = zoomed.video.unwrap();
    assert_eq!(z.aspect(), Original);
    assert!(z.adjusted());
    let (zw, zh) = z.fit(160., 90.).unwrap();
    assert!((zw - 150. * z.zoom()).abs() < 0.01 && (zh - 90. * z.zoom()).abs() < 0.01);
    assert!(zoomed.state.paused);
    assert_eq!(zoomed.state.position, paused.state.position);

    send(Action::Video(ZoomOut));
    let reset = wait(&|u| u.frame.is_some() && u.video.is_some_and(|v| !v.adjusted()));
    assert_eq!(reset.video.unwrap().zoom(), 1.);
    assert!(reset.state.paused);
    assert_eq!(reset.state.position, paused.state.position);
    player.shutdown().unwrap();
    dir.close().unwrap();
}
