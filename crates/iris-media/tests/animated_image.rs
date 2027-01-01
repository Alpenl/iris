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
    let mut writer = gif::Encoder::new(&mut out, 1, 1, &[255, 0, 0, 0, 0, 255]).unwrap();
    writer.set_repeat(gif::Repeat::Infinite).unwrap();
    for i in 0..frames {
        let frame = gif::Frame {
            width: 1,
            height: 1,
            delay: 15,
            buffer: Cow::Owned(vec![(i % 2) as u8]),
            ..Default::default()
        };
        writer.write_frame(&frame).unwrap();
    }
    drop(writer);
    out
}

fn apng(frames: u32, plays: u32) -> Vec<u8> {
    let mut bytes = Vec::new();
    let mut enc = png::Encoder::new(&mut bytes, 1, 1);
    enc.set_color(png::ColorType::Rgba);
    enc.set_animated(frames, plays).unwrap();
    enc.set_sep_def_img(true).unwrap();
    enc.set_frame_delay(15, 100).unwrap();
    let mut writer = enc.write_header().unwrap();
    writer.write_image_data(&[0, 255, 0, 255]).unwrap();
    writer.write_image_data(&[255, 0, 0, 255]).unwrap();
    if frames == 2 {
        writer.write_image_data(&[0, 0, 255, 255]).unwrap();
    }
    writer.finish().unwrap();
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
                if let Ok(u) = &result {
                    assert!(self.session.observe(u.id, u.state) && u.state.still_image);
                    assert!(!u.state.can_step_frames && u.state.duration.is_none());
                    assert!(!u.state.ended && u.state.volume == 38 && u.video.is_none());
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
        let cmd = self.session.command(Action::Toggle).unwrap();
        self.playback.send(cmd).unwrap();
        let start = Instant::now();
        loop {
            let u = self
                .receive(WAIT.saturating_sub(start.elapsed()))
                .unwrap()
                .unwrap();
            if !u.receipts.is_empty() {
                assert_eq!(u.receipts, [Receipt::Applied(cmd)]);
                assert!(u.state.can_toggle_animation() && u.state.paused == paused);
                return;
            }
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
fn gallery_uses_the_first_composited_frame_but_never_a_static_reference() {
    use iris_base::{fs_util::FileStamp, rt::CancelToken};
    use iris_media::thumbnail;
    let dir = tempfile::tempdir().unwrap();
    for (name, bytes) in [
        ("photo.GIF", gif(2)),
        ("photo.apng", apng(2, 0)),
        ("poster.png", apng(2, 1)),
        ("photo.webp", webp(2)),
    ] {
        let stop = CancelToken::new();
        let path = dir.path().join(name);
        fs::write(&path, &bytes).unwrap();
        let stamp = FileStamp::read(&path).unwrap().unwrap();
        let tile = thumbnail::load_indexed(&path, stamp, None, &stop)
            .unwrap()
            .unwrap();
        assert_eq!((tile.width, tile.height), (1, 1));
        // APNG has a separate green default image. The animation starts red.
        assert_eq!(tile.bgra, RED, "{name}");
        assert_eq!(tile.revision, stamp);
        assert!(
            thumbnail::load(&path, Some(stamp), &stop)
                .unwrap()
                .is_none()
        );
        assert!(matches!(
            thumbnail::reference(&path, &stop),
            Err(Error::Open)
        ));
        assert_eq!(
            thumbnail::decode_bytes(&bytes, &stop).unwrap(),
            (1, 1, RED.to_vec())
        );
        fs::rename(&path, dir.path().join(format!("prev-{name}"))).unwrap();
        fs::write(&path, &bytes).unwrap();
        assert!(matches!(
            thumbnail::load_indexed(&path, stamp, None, &stop),
            Err(Error::Open)
        ));
        stop.cancel();
        assert!(matches!(
            thumbnail::load(&path, None, &stop),
            Err(Error::Closed)
        ));
    }
}

#[test]
fn gallery_downscales_a_partial_gif_before_disposal_and_rejects_large_canvases() {
    use iris_base::rt::CancelToken;
    use iris_media::thumbnail;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("partial.gif");
    let stop = CancelToken::new();
    let mut bytes = Vec::new();
    let mut writer = gif::Encoder::new(&mut bytes, 320, 2, &[255, 0, 0, 0, 0, 255]).unwrap();
    let frame = gif::Frame {
        left: 160,
        width: 160,
        height: 2,
        dispose: gif::DisposalMethod::Background,
        buffer: Cow::Owned(vec![1; 320]),
        ..Default::default()
    };
    writer.write_frame(&frame).unwrap();
    drop(writer);
    fs::write(&path, &bytes).unwrap();
    let tile = thumbnail::load(&path, None, &stop).unwrap().unwrap();
    assert_eq!((tile.width, tile.height), (160, 1));
    assert_eq!(&tile.bgra[..320], &[0; 320]);
    assert_eq!(&tile.bgra[320..], BLUE.repeat(80));
    bytes[6..8].copy_from_slice(&4097u16.to_le_bytes());
    fs::write(&path, &bytes).unwrap();
    assert!(matches!(
        thumbnail::load(&path, None, &stop),
        Err(Error::ImageLimit)
    ));
    assert_eq!(
        thumbnail::decode_bytes(&bytes, &stop),
        Err(Error::ImageLimit)
    );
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
        let mut pic = Picture::open(&path, &bytes);
        let first = pic.next();
        assert_eq!(pixels(&first), RED, "{name}");
        assert!(first.state.can_toggle_animation() && !first.state.paused);
        let second = pic.next();
        assert_eq!(pixels(&second), BLUE, "{name}");
        assert_eq!(first.still_revision, second.still_revision);
        pic.toggle(true);
        fs::write(&path, b"another file").unwrap();
        assert!(pic.receive(Duration::from_millis(320)).is_none());
        pic.toggle(false);
        let third = pic.next();
        assert_eq!(pixels(&third), RED, "{name}");
        assert_eq!(first.still_revision, third.still_revision);
        pic.playback.shutdown().unwrap();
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
        let mut pic = Picture::open(&dir.path().join(name), &bytes);
        let u = pic.next();
        assert_eq!(pixels(&u), RED, "{name}");
        assert!(u.state.paused && !u.state.animated_image && !u.state.animation_failed);
        assert!(pic.session.command(Action::Toggle).is_none());
        pic.playback.shutdown().unwrap();
    }
}

#[test]
fn finite_picture_stops_on_the_last_frame_and_toggle_replays_without_eof() {
    let dir = tempfile::tempdir().unwrap();
    let mut pic = Picture::open(&dir.path().join("finite.png"), &apng(2, 1));
    assert_eq!(pixels(&pic.next()), RED);
    assert_eq!(pixels(&pic.next()), BLUE);
    let done = pic.next();
    assert!(done.state.paused && done.state.can_toggle_animation() && done.frame.is_none());
    let cmd = pic.session.command(Action::Toggle).unwrap();
    pic.playback.send(cmd).unwrap();
    let res = pic.next();
    assert!(res.receipts == [Receipt::Applied(cmd)] && !res.state.paused);
    let shown = if res.frame.is_some() { res } else { pic.next() };
    assert_eq!(pixels(&shown), RED);
    pic.playback.shutdown().unwrap();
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
    assert!(frame.state.paused && !frame.state.animated_image && pixels(&frame) == RED);
    fresh.playback.shutdown().unwrap();
}

#[test]
fn damaged_second_frame_retains_the_first_and_reports_interruption() {
    let dir = tempfile::tempdir().unwrap();
    let mut bytes = apng(2, 0);
    let offset = bytes.windows(4).rposition(|s| s == b"fdAT").unwrap();
    bytes[offset + 8] ^= 0xff;
    let mut pic = Picture::open(&dir.path().join("bad.png"), &bytes);
    assert_eq!(pixels(&pic.next()), RED);
    let broken = pic.next();
    assert!(broken.frame.is_none() && broken.state.animation_failed && broken.state.paused);
    assert!(!broken.state.can_toggle_animation() && pic.session.command(Action::Toggle).is_none());
    assert!(pic.receive(Duration::from_millis(220)).is_none());
    let rotate = pic
        .session
        .command(Action::Video(iris_core::VideoAction::RotateClockwise))
        .unwrap();
    pic.playback.send(rotate).unwrap();
    let rotated = pic.next();
    assert_eq!(rotated.receipts, [Receipt::Applied(rotate)]);
    assert_eq!(pixels(&rotated), RED);
    pic.playback.shutdown().unwrap();
}

#[test]
fn rejects_excess_frames_and_a_webp_subframe_larger_than_its_declared_surface() {
    let dir = tempfile::tempdir().unwrap();
    let mut hidden = webp(2);
    let offset = hidden.windows(4).position(|s| s == b"VP8L").unwrap();
    hidden[offset + 9..offset + 13].copy_from_slice(&4096_u32.to_le_bytes());
    for (name, bytes) in [("many.gif", gif(4097)), ("nested.webp", hidden)] {
        let mut pic = Picture::open(&dir.path().join(name), &bytes);
        assert_eq!(pic.receive(WAIT).unwrap().unwrap_err(), Error::ImageLimit);
        pic.playback.shutdown().unwrap();
    }
}

#[test]
fn gif_previous_and_background_disposals_apply_before_the_following_patch() {
    use gif::DisposalMethod::*;
    let dir = tempfile::tempdir().unwrap();
    let mut bytes = Vec::new();
    let mut enc = gif::Encoder::new(&mut bytes, 2, 1, &[255, 0, 0, 0, 0, 255]).unwrap();
    for (left, indices, dispose) in [
        (0, &[0, 0][..], Keep),
        (0, &[1][..], Previous),
        (1, &[1][..], Background),
        (0, &[0][..], Keep),
    ] {
        let frame = gif::Frame {
            left,
            width: indices.len() as u16,
            height: 1,
            delay: 12,
            dispose,
            buffer: Cow::Borrowed(indices),
            ..Default::default()
        };
        enc.write_frame(&frame).unwrap();
    }
    drop(enc);
    let mut pic = Picture::open(&dir.path().join("rect.gif"), &bytes);
    for expected in [[RED, RED], [BLUE, RED], [RED, BLUE], [RED, [0; 4]]] {
        assert_eq!(pixels(&pic.next()), expected.as_flattened());
    }
    pic.playback.shutdown().unwrap();
}

#[test]
fn apng_over_and_source_modes_keep_unpremultiplied_alpha_and_offsets() {
    let dir = tempfile::tempdir().unwrap();
    let mut bytes = Vec::new();
    let mut enc = png::Encoder::new(&mut bytes, 2, 1);
    enc.set_color(png::ColorType::Rgba);
    enc.set_animated(3, 1).unwrap();
    enc.set_frame_delay(12, 100).unwrap();
    let mut w = enc.write_header().unwrap();
    w.write_image_data(&[255, 0, 0, 255, 255, 0, 0, 128])
        .unwrap();
    w.set_frame_dimension(1, 1).unwrap();
    w.set_frame_position(1, 0).unwrap();
    w.set_blend_op(png::BlendOp::Over).unwrap();
    w.set_dispose_op(png::DisposeOp::Background).unwrap();
    w.write_image_data(&[0, 0, 255, 128]).unwrap();
    w.set_frame_position(0, 0).unwrap();
    w.set_blend_op(png::BlendOp::Source).unwrap();
    w.write_image_data(&[0, 255, 0, 37]).unwrap();
    w.finish().unwrap();
    let mut pic = Picture::open(&dir.path().join("blend.png"), &bytes);
    for expected in [
        [RED, [0, 0, 255, 128]],
        [RED, [170, 0, 85, 192]],
        [[0, 255, 0, 37], [0; 4]],
    ] {
        assert_eq!(pixels(&pic.next()), expected.as_flattened());
    }
    pic.playback.shutdown().unwrap();
}
