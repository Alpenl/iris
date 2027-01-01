//! Local, synthetic input. Assert delivered BGRA and acknowledgements over
//! the same Playback boundary used by the window, without a display server.
use iris_core::{Action, Receipt, Session};
use iris_media::{Error, Frame, Playback, Update};
use std::{
    borrow::Cow,
    fs,
    path::Path,
    sync::mpsc::{self, Receiver},
    time::{Duration, Instant},
};

const RED: [u8; 4] = [0, 0, 255, 255];
const BLUE: [u8; 4] = [255, 0, 0, 255];
const WAIT: Duration = Duration::from_secs(5);

fn gif(frames: usize) -> Vec<u8> {
    let mut out = Vec::new();
    {
        let mut writer = gif::Encoder::new(&mut out, 1, 1, &[255, 0, 0, 0, 0, 255]).unwrap();
        writer.set_repeat(gif::Repeat::Infinite).unwrap();
        for i in 0..frames {
            writer
                .write_frame(&gif::Frame {
                    width: 1,
                    height: 1,
                    delay: 15,
                    buffer: Cow::Owned(vec![(i % 2) as u8]),
                    ..Default::default()
                })
                .unwrap();
        }
    }
    out
}

fn apng(frames: u32, plays: u32) -> Vec<u8> {
    let mut bytes = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut bytes, 1, 1);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_animated(frames, plays).unwrap();
        encoder.set_sep_def_img(true).unwrap();
        encoder.set_frame_delay(15, 100).unwrap();
        let mut writer = encoder.write_header().unwrap();
        // The green poster is not a frame in the animation.
        writer.write_image_data(&[0, 255, 0, 255]).unwrap();
        writer.write_image_data(&[255, 0, 0, 255]).unwrap();
        if frames == 2 {
            writer.write_image_data(&[0, 0, 255, 255]).unwrap();
        }
        writer.finish().unwrap();
    }
    bytes
}

fn webp(frames: usize) -> Vec<u8> {
    let mut data =
        b"RIFF\0\0\0\0WEBPVP8X\x0a\0\0\0\x02\0\0\0\0\0\0\0\0\0ANIM\x06\0\0\0\0\0\0\0\0\0".to_vec();
    for rgb in [[255, 0, 0], [0, 0, 255]].iter().take(frames) {
        let mut layer = Vec::new();
        image_webp::WebPEncoder::new(&mut layer)
            .encode(rgb, 1, 1, image_webp::ColorType::Rgb8)
            .unwrap();
        let payload = &layer[12..];
        data.extend_from_slice(b"ANMF");
        data.extend_from_slice(&(16 + payload.len() as u32).to_le_bytes());
        data.extend_from_slice(&[0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 150, 0, 0, 0]);
        data.extend_from_slice(payload);
    }
    let length = (data.len() - 8) as u32;
    data[4..8].copy_from_slice(&length.to_le_bytes());
    data
}

struct Picture {
    playback: Playback,
    session: Session,
    signals: Receiver<()>,
}

impl Picture {
    fn open(path: &Path, bytes: &[u8]) -> Self {
        fs::write(path, bytes).unwrap();
        let mut session = Session::default();
        let id = session.begin().unwrap();
        let (tx, signals) = mpsc::sync_channel(1);
        let playback = Playback::start(id, path.to_owned(), 38, move || {
            let _ = tx.try_send(());
        })
        .unwrap();
        Self {
            playback,
            session,
            signals,
        }
    }

    fn receive(&mut self, timeout: Duration) -> Option<Result<Update, Error>> {
        let start = Instant::now();
        loop {
            if let Some(result) = self.playback.take() {
                if let Ok(update) = &result {
                    assert!(self.session.observe(update.id, update.state));
                    assert!(update.state.still_image);
                    assert!(!update.state.can_step_frames);
                    assert!(update.state.duration.is_none() && !update.state.ended);
                    assert_eq!(update.state.volume, 38);
                    assert!(update.video.is_none());
                }
                return Some(result);
            }
            self.signals
                .recv_timeout(timeout.checked_sub(start.elapsed())?)
                .ok()?;
        }
    }

    fn next(&mut self) -> Update {
        self.receive(WAIT)
            .expect("timed out waiting for picture")
            .unwrap()
    }

    fn toggle(&mut self, paused: bool) {
        let command = self.session.command(Action::Toggle).unwrap();
        self.playback.send(command).unwrap();
        let start = Instant::now();
        loop {
            let update = self
                .receive(WAIT.saturating_sub(start.elapsed()))
                .unwrap()
                .unwrap();
            if update.receipts.is_empty() {
                continue;
            }
            assert_eq!(update.receipts, [Receipt::Applied(command)]);
            assert!(update.state.can_toggle_animation());
            assert_eq!(update.state.paused, paused);
            return;
        }
    }
}

fn pixels(update: &Update) -> &[u8] {
    let Some(Frame::Bgra {
        width,
        height,
        bgra,
    }) = &update.frame
    else {
        panic!("missing native BGRA frame")
    };
    assert_eq!(bgra.len(), *width as usize * *height as usize * 4);
    assert!(update.still_revision.is_some());
    bgra
}

#[test]
fn three_formats_advance_pause_resume_and_loop_from_the_opened_bytes() {
    let dir = tempfile::tempdir().unwrap();
    for (name, bytes) in [
        ("photo.gif", gif(2)),
        ("photo.apng", apng(2, 0)),
        ("photo.webp", webp(2)),
    ] {
        let path = dir.path().join(name);
        let mut picture = Picture::open(&path, &bytes);
        let first = picture.next();
        assert_eq!(pixels(&first), RED, "{name}");
        assert!(first.state.can_toggle_animation() && !first.state.paused);
        let second = picture.next();
        assert_eq!(pixels(&second), BLUE, "{name}");
        assert_eq!(first.still_revision, second.still_revision);
        picture.toggle(true);
        fs::write(&path, b"another file").unwrap();
        assert!(picture.receive(Duration::from_millis(320)).is_none());
        picture.toggle(false);
        let third = picture.next();
        assert_eq!(pixels(&third), RED, "{name}");
        assert_eq!(first.still_revision, third.still_revision);
        picture.playback.shutdown().unwrap();
    }
}

#[test]
fn one_frame_is_a_still_even_with_loop_metadata() {
    let dir = tempfile::tempdir().unwrap();
    for (name, bytes) in [
        ("one.gif", gif(1)),
        ("one.png", apng(1, 0)),
        ("one.webp", webp(1)),
    ] {
        let mut picture = Picture::open(&dir.path().join(name), &bytes);
        let update = picture.next();
        assert_eq!(pixels(&update), RED, "{name}");
        assert!(update.state.paused);
        assert!(!update.state.animated_image && !update.state.animation_failed);
        assert!(picture.session.command(Action::Toggle).is_none());
        picture.playback.shutdown().unwrap();
    }
}

#[test]
fn finite_picture_stops_on_the_last_frame_and_toggle_replays_without_eof() {
    let dir = tempfile::tempdir().unwrap();
    let mut picture = Picture::open(&dir.path().join("finite.png"), &apng(2, 1));
    assert_eq!(pixels(&picture.next()), RED);
    assert_eq!(pixels(&picture.next()), BLUE);
    let done = picture.next();
    assert!(done.state.paused && done.state.can_toggle_animation());
    assert!(done.frame.is_none());
    let command = picture.session.command(Action::Toggle).unwrap();
    picture.playback.send(command).unwrap();
    let result = picture.next();
    assert_eq!(result.receipts, [Receipt::Applied(command)]);
    assert!(!result.state.paused);
    if result.frame.is_some() {
        assert_eq!(pixels(&result), RED);
    } else {
        assert_eq!(pixels(&picture.next()), RED);
    }
    picture.playback.shutdown().unwrap();
}

#[test]
fn hidden_and_paused_clocks_cancel_without_reusing_their_command_or_pixels() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("swap.gif");
    let mut old = Picture::open(&path, &gif(2));
    assert_eq!(pixels(&old.next()), RED);
    let stale = old.session.command(Action::Toggle).unwrap();
    old.playback.set_visible(false);
    assert!(old.receive(Duration::from_millis(310)).is_none());
    old.toggle(true);
    old.playback.cancel();
    assert_eq!(old.playback.send(stale), Err(Error::Closed));
    old.playback.shutdown().unwrap();
    let mut fresh = Picture::open(&path, &gif(1));
    let frame = fresh.next();
    assert_ne!(frame.id, stale.id());
    assert_eq!(fresh.playback.send(stale), Err(Error::Closed));
    assert!(frame.state.paused && !frame.state.animated_image);
    assert_eq!(pixels(&frame), RED);
    fresh.playback.shutdown().unwrap();
}

#[test]
fn damaged_second_frame_retains_the_first_and_reports_interruption() {
    let dir = tempfile::tempdir().unwrap();
    let mut bytes = apng(2, 0);
    let offset = bytes.windows(4).rposition(|s| s == b"fdAT").unwrap();
    bytes[offset + 8] ^= 0xff;
    let mut picture = Picture::open(&dir.path().join("bad.png"), &bytes);
    assert_eq!(pixels(&picture.next()), RED);
    let broken = picture.next();
    assert!(broken.frame.is_none());
    assert!(broken.state.animation_failed && broken.state.paused);
    assert!(!broken.state.can_toggle_animation());
    assert!(picture.session.command(Action::Toggle).is_none());
    assert!(picture.receive(Duration::from_millis(220)).is_none());
    // Still commands (e.g. rotate) keep working on the retained frame after interruption.
    let rotate = picture
        .session
        .command(Action::Video(iris_core::VideoAction::RotateClockwise))
        .unwrap();
    picture.playback.send(rotate).unwrap();
    let rotated = picture.next();
    assert_eq!(rotated.receipts, [Receipt::Applied(rotate)]);
    assert_eq!(pixels(&rotated), RED);
    picture.playback.shutdown().unwrap();
}

#[test]
fn rejects_excess_frames_and_a_webp_subframe_larger_than_its_declared_surface() {
    let dir = tempfile::tempdir().unwrap();
    let mut hidden = webp(2);
    let offset = hidden.windows(4).position(|s| s == b"VP8L").unwrap();
    hidden[offset + 9..offset + 13].copy_from_slice(&4096_u32.to_le_bytes());
    for (name, bytes) in [("many.gif", gif(4097)), ("nested.webp", hidden)] {
        let mut picture = Picture::open(&dir.path().join(name), &bytes);
        assert_eq!(
            picture.receive(WAIT).unwrap().unwrap_err(),
            Error::ImageLimit
        );
        picture.playback.shutdown().unwrap();
    }
}

#[test]
fn gif_previous_and_background_disposals_apply_before_the_following_patch() {
    let dir = tempfile::tempdir().unwrap();
    let mut bytes = Vec::new();
    {
        use gif::DisposalMethod::*;
        let mut encoder = gif::Encoder::new(&mut bytes, 2, 1, &[255, 0, 0, 0, 0, 255]).unwrap();
        for (left, indices, dispose) in [
            (0, &[0, 0][..], Keep),
            (0, &[1][..], Previous),
            (1, &[1][..], Background),
            (0, &[0][..], Keep),
        ] {
            encoder
                .write_frame(&gif::Frame {
                    left,
                    width: indices.len() as u16,
                    height: 1,
                    delay: 12,
                    dispose,
                    buffer: Cow::Borrowed(indices),
                    ..Default::default()
                })
                .unwrap();
        }
    }
    let mut picture = Picture::open(&dir.path().join("rect.gif"), &bytes);
    for expected in [[RED, RED], [BLUE, RED], [RED, BLUE], [RED, [0; 4]]] {
        assert_eq!(pixels(&picture.next()), expected.as_flattened());
    }
    picture.playback.shutdown().unwrap();
}

#[test]
fn apng_over_and_source_modes_keep_unpremultiplied_alpha_and_offsets() {
    let dir = tempfile::tempdir().unwrap();
    let mut bytes = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut bytes, 2, 1);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_animated(3, 1).unwrap();
        encoder.set_frame_delay(12, 100).unwrap();
        let mut writer = encoder.write_header().unwrap();
        writer
            .write_image_data(&[255, 0, 0, 255, 255, 0, 0, 128])
            .unwrap();
        writer.set_frame_dimension(1, 1).unwrap();
        writer.set_frame_position(1, 0).unwrap();
        writer.set_blend_op(png::BlendOp::Over).unwrap();
        writer.set_dispose_op(png::DisposeOp::Background).unwrap();
        writer.write_image_data(&[0, 0, 255, 128]).unwrap();
        writer.set_frame_position(0, 0).unwrap();
        writer.set_blend_op(png::BlendOp::Source).unwrap();
        writer.write_image_data(&[0, 255, 0, 37]).unwrap();
        writer.finish().unwrap();
    }
    let mut picture = Picture::open(&dir.path().join("blend.png"), &bytes);
    for expected in [
        [RED, [0, 0, 255, 128]],
        [RED, [170, 0, 85, 192]],
        [[0, 255, 0, 37], [0; 4]],
    ] {
        assert_eq!(pixels(&picture.next()), expected.as_flattened());
    }
    picture.playback.shutdown().unwrap();
}
