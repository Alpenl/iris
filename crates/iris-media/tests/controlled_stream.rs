//! Run with the synthetic fixtures from scripts/probe_source_samples.py.
//! Real decoder, video frames and output clock at zero volume.
use iris_core::{Action, Receipt, Session};
use iris_media::{LiveStream, Playback, PlaybackInput, PlaybackOptions, Push, VideoOutput};
use std::{
    fs,
    path::PathBuf,
    sync::mpsc,
    time::{Duration, Instant},
};

fn fixtures() -> PathBuf {
    PathBuf::from(std::env::var_os("IRIS_MEDIA_TEST_SAMPLES").expect("set IRIS_MEDIA_TEST_SAMPLES"))
        .canonicalize()
        .unwrap()
}

#[test]
#[ignore = "requires generated video, audio and a local audio output"]
fn two_files_share_a_clock_before_and_after_an_exact_seek() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("sample, [audio] with spaces");
    fs::copy(fixtures().join("voice.m4a"), &path).unwrap();
    let mut session = Session::default();
    let id = session.begin().unwrap();
    let (tx, rx) = mpsc::sync_channel(1);
    let mut options = PlaybackOptions::new(VideoOutput::Software);
    options.input = PlaybackInput::Split(path);
    let media = Playback::start_with_output(
        id,
        fixtures().join("bare.mp4"),
        0.into(),
        options,
        move || {
            let _ = tx.try_send(());
        },
    )
    .unwrap();
    let deadline = Instant::now() + Duration::from_secs(16);
    let mut seek = None;
    let mut applied = false;
    let mut frames = 0;
    loop {
        rx.recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .expect("no more frames");
        assert!(Instant::now() < deadline, "timed out after {frames} frames");
        if let Some(result) = media.take() {
            let u = result.unwrap();
            assert!(session.observe(id, u.state));
            if let Some(cmd) = seek {
                for receipt in &u.receipts {
                    if receipt.command() == cmd {
                        assert_eq!(receipt, &Receipt::Applied(cmd));
                        applied = true;
                    }
                }
            }
            if u.frame.is_none() {
                continue;
            }
            frames += 1;
            if frames % 10 == 1 {
                println!(
                    "split {frames} at {:?}, active {}, skew {:?}",
                    u.state.position, u.stats.audio_active, u.stats.av_sync_ms
                );
            }
            if !u.stats.audio_active
                || !u.stats.av_sync_ms.is_some_and(|ms| ms.unsigned_abs() < 100)
            {
                continue;
            }
            if seek.is_none() && frames >= 5 && u.state.position >= Duration::from_millis(600) {
                let cmd = session
                    .command(Action::Seek(Duration::from_secs(8)))
                    .unwrap();
                media.send(cmd).unwrap();
                seek = Some(cmd);
            } else if applied
                && (Duration::from_millis(8500)..Duration::from_secs(10))
                    .contains(&u.state.position)
            {
                println!(
                    "split seek applied + A/V active at {:?}, skew {:?} ms",
                    u.state.position, u.stats.av_sync_ms
                );
                break;
            }
        }
    }
    media.shutdown().unwrap();
}

#[test]
#[ignore = "requires generated transport stream and a local audio output"]
fn live_crosses_the_initial_window_and_shutdown_interrupts_a_waiting_reader() {
    let segment = |n: usize| fs::read(fixtures().join(format!("clip-{n}.ts"))).unwrap();
    let (stream, writer) = LiveStream::channel([segment(0), segment(1)].concat());
    let (tx, rx) = mpsc::sync_channel(1);
    let mut options = PlaybackOptions::new(VideoOutput::Software);
    options.input = PlaybackInput::Live(stream);
    let id = Session::default().begin().unwrap();
    let start = Instant::now();
    let media = Playback::start_with_output(
        id,
        fixtures().join("clip-0.ts"),
        0.into(),
        options,
        move || {
            let _ = tx.try_send(());
        },
    )
    .unwrap();
    let mut sent = 2;
    let mut frames = 0;
    loop {
        let _ = rx.recv_timeout(Duration::from_millis(100));
        if start.elapsed() >= Duration::from_secs(2 * (sent - 1) as u64) && sent <= 3 {
            match writer.push(segment(sent)) {
                Push::Full(_) => {}
                Push::Queued => {
                    sent += 1;
                    println!("live extended to {sent} segments");
                }
                Push::Closed => panic!("live stream closed"),
            }
        }
        assert!(
            start.elapsed() < Duration::from_secs(16),
            "timed out after {frames} frames"
        );
        if let Some(result) = media.take() {
            let u = result.unwrap();
            if u.frame.is_none() {
                continue;
            }
            frames += 1;
            if frames % 15 == 1 {
                println!(
                    "live {frames} at {:?}, active {}, skew {:?}",
                    u.state.position, u.stats.audio_active, u.stats.av_sync_ms
                );
            }
            if u.state.position >= Duration::from_millis(5500)
                && u.stats.audio_active
                && u.stats.av_sync_ms.is_some_and(|ms| ms.unsigned_abs() < 120)
            {
                assert!(frames >= 12 && sent == 4);
                break;
            }
        }
    }
    let before = Instant::now();
    media.shutdown().unwrap();
    assert!(before.elapsed() < Duration::from_secs(3));
    assert!(matches!(writer.push(segment(4)), Push::Closed));
}
