use super::*;
use iris_app::Player;
use std::fs;

fn sample() -> Raster {
    Raster {
        width: 16,
        height: 8,
        bgra: [0, 0, 240, 255].repeat(16 * 8),
    }
}

fn cues() -> Cues {
    Cues {
        owner: Player::default().open("sample.mp4".into()).unwrap().id(),
        primary: Some("A".into()),
        secondary: Some("B".into()),
        follow: false,
        gap: 0.,
        scale: 1.,
        top: 16.,
        font: ".SystemUIFont",
    }
}

fn bytes(capture: Capture) -> Vec<u8> {
    assert_eq!((capture.width, capture.height), (16, 8));
    let Content::File(bytes) = capture.content else {
        panic!("unexpected clipboard request")
    };
    bytes
}

#[test]
fn caption_switch_changes_only_the_requested_pixels_before_encoding() {
    let token = CancelToken::new();
    let cues = cues();
    let bare = encode_frame(sample(), &cues, false, Some(Format::Png), &token, |_| {
        panic!("disabled captions must not consult the font system")
    })
    .unwrap();
    assert!(!bare.captions);
    let plain = bytes(bare);
    let with = encode_frame(sample(), &cues, true, Some(Format::Png), &token, |image| {
        let bounds = blend::Band {
            left: 1,
            top: 2,
            width: 3,
            height: 1,
        };
        bounds.background(image);
        assert!(bounds.glyph(image, [2, 2], [1, 1], &[255], Some([255; 3]))?);
        Ok(())
    })
    .unwrap();
    assert!(with.captions);
    let a = image::load_from_memory(&plain).unwrap().to_rgba8();
    let b = image::load_from_memory(&bytes(with)).unwrap().to_rgba8();
    for (x, y, pixel) in a.enumerate_pixels() {
        assert_eq!(pixel.0, [240, 0, 0, 255]);
        if y == 2 && (1..=3).contains(&x) {
            assert_ne!(pixel, b.get_pixel(x, y));
        } else {
            assert_eq!(pixel, b.get_pixel(x, y));
        }
    }
    assert_eq!(b.get_pixel(2, 2).0, [255; 4]);
    let hidden = Cues {
        primary: None,
        secondary: None,
        ..cues
    };
    let none = encode_frame(sample(), &hidden, true, Some(Format::Png), &token, |_| {
        panic!("hidden cue")
    })
    .unwrap();
    assert_eq!(bytes(none), plain);
}

#[test]
fn missing_rasterizer_and_cancelled_tasks_cannot_publish_partial_capture() {
    let token = CancelToken::new();
    let cues = cues();
    let result = encode_frame(sample(), &cues, true, Some(Format::Png), &token, |_| {
        Err(ErrorKind::Unsupported.into())
    });
    assert!(matches!(result,Err(e) if e.kind()==ErrorKind::Unsupported));
    let result = encode_frame(sample(), &cues, true, Some(Format::Png), &token, |_| {
        token.cancel();
        Ok(())
    });
    assert!(matches!(result,Err(e) if e.kind()==ErrorKind::Interrupted));
}

#[test]
fn jpeg_has_correct_color_and_picker_conflicts_do_not_overwrite() {
    let folder = tempfile::tempdir().unwrap();
    let dir = folder.path().canonicalize().unwrap();
    let token = CancelToken::new();
    let image = encode_frame(
        sample(),
        &cues(),
        false,
        Some(Format::Jpeg),
        &token,
        |_| unreachable!(),
    )
    .unwrap();
    let bytes = bytes(image);
    assert_eq!(
        image::guess_format(&bytes).unwrap(),
        image::ImageFormat::Jpeg
    );
    let image = image::load_from_memory(&bytes).unwrap().to_rgb8();
    assert_eq!(image.dimensions(), (16, 8));
    let [red, green, blue] = image.get_pixel(1, 1).0;
    assert!(red > 225 && green < 8 && blue < 8);
    let path = dir.join(Format::Jpeg.filename());
    save(NewFile::selected(&path).unwrap(), &bytes, &token).unwrap();
    assert_eq!(fs::read(&path).unwrap(), bytes);
    assert!(NewFile::selected(&path).is_err());
    let conflict = dir.join("existing.jpg");
    let chosen = NewFile::selected(&conflict).unwrap();
    fs::write(&conflict, b"occupied").unwrap();
    assert!(save(chosen, &bytes, &token).is_err());
    assert_eq!(fs::read(conflict).unwrap(), b"occupied");
    let late = dir.join("retired.jpg");
    let chosen = NewFile::selected(&late).unwrap();
    token.cancel();
    assert!(save(chosen, &bytes, &token).is_err());
    assert!(!late.exists());
}

#[test]
fn webp_has_exact_lossless_color_and_picker_conflicts_do_not_overwrite() {
    let folder = tempfile::tempdir().unwrap();
    let dir = folder.path().canonicalize().unwrap();
    let token = CancelToken::new();
    let image = encode_frame(
        sample(),
        &cues(),
        false,
        Some(Format::Webp),
        &token,
        |_| unreachable!(),
    )
    .unwrap();
    let bytes = bytes(image);
    assert_eq!(
        image::guess_format(&bytes).unwrap(),
        image::ImageFormat::WebP
    );
    let decoded = image::load_from_memory(&bytes).unwrap().to_rgba8();
    assert_eq!(decoded.dimensions(), (16, 8));
    assert_eq!(decoded.get_pixel(1, 1).0, [240, 0, 0, 255]);
    let path = dir.join(Format::Webp.filename());
    save(NewFile::selected(&path).unwrap(), &bytes, &token).unwrap();
    assert_eq!(fs::read(&path).unwrap(), bytes);
    assert!(NewFile::selected(&path).is_err());
    let conflict = dir.join("existing.webp");
    let chosen = NewFile::selected(&conflict).unwrap();
    fs::write(&conflict, b"occupied").unwrap();
    assert!(save(chosen, &bytes, &token).is_err());
    assert_eq!(fs::read(conflict).unwrap(), b"occupied");
    let late = dir.join("retired.webp");
    let chosen = NewFile::selected(&late).unwrap();
    token.cancel();
    assert!(save(chosen, &bytes, &token).is_err());
    assert!(!late.exists());
}

#[test]
fn viewport_zoom_does_not_distort_non_original_aspect_screenshot_geometry() {
    use iris_app::{Action, Player, VideoAction};
    use std::{
        sync::mpsc,
        time::{Duration, Instant},
    };

    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("aspect-zoom.y4m");
    let mut y4m = b"YUV4MPEG2 W32 H32 F1:1 Ip A1:1 C420jpeg\n".to_vec();
    for _ in 0..2 {
        y4m.extend_from_slice(b"FRAME\n");
        y4m.extend_from_slice(&[128; 32 * 32 + 32 * 32 / 2]);
    }
    fs::write(&file, y4m).unwrap();
    let mut player = Player::default();
    let id = player.open(file.clone()).unwrap().id();
    let (tx, rx) = mpsc::sync_channel(1);
    let media = iris_media::Playback::start(id, file, 0, move || {
        let _ = tx.try_send(());
    })
    .unwrap();
    let deadline = Instant::now() + Duration::from_secs(6);
    let wait = |accept: &dyn Fn(&iris_media::Update) -> bool| loop {
        assert!(Instant::now() < deadline);
        rx.recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .unwrap();
        if let Some(delivery) = media.take() {
            let update = delivery.unwrap();
            if accept(&update) {
                break update;
            }
        }
    };
    let first = wait(&|u| u.video.is_some());
    assert!(player.observe(id, first.state));
    media
        .send(
            player
                .command(Action::Video(VideoAction::CycleAspect))
                .unwrap(),
        )
        .unwrap();
    for _ in 0..4 {
        media
            .send(player.command(Action::Video(VideoAction::ZoomIn)).unwrap())
            .unwrap();
    }
    let layout = wait(&|u| {
        u.video
            .is_some_and(|v| v.aspect() == VideoAspect::Ratio16x9 && v.zoom() >= 2.)
    })
    .video
    .unwrap();
    media.shutdown().unwrap();

    // A 32x32 square raster forced to 16:9 must capture as 32x18 even at 200% zoom.
    let square = Raster {
        width: 32,
        height: 32,
        bgra: [0, 0, 240, 255].repeat(32 * 32),
    };
    let captured = frame_geometry(square, layout, [320., 180.]).unwrap();
    assert_eq!((captured.width, captured.height), (32, 18));
}
