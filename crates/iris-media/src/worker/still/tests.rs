use super::*;
use crate::VideoOutput;
use iris_core::Session;

const JPEG: &[u8] = include_bytes!("../../../tests/clockwise.jpg");

#[test]
fn all_eight_exif_transforms_match_a_nonsquare_grid() {
    for (tag, expected) in [
        (1, [1, 2, 3, 4, 5, 6]),
        (2, [3, 2, 1, 6, 5, 4]),
        (3, [6, 5, 4, 3, 2, 1]),
        (4, [4, 5, 6, 1, 2, 3]),
        (5, [1, 4, 2, 5, 3, 6]),
        (6, [4, 1, 5, 2, 6, 3]),
        (7, [6, 3, 5, 2, 4, 1]),
        (8, [3, 6, 2, 5, 1, 4]),
    ] {
        let mut exif =
            b"Exif\0\0II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0\x01\0\0\0\0\0\0\0".to_vec();
        exif[24] = tag;
        let pixels = Pixels {
            reduced_from: None,
            size: (3, 2),
            orientation: orientation::read(Some(&exif)),
            raw: vec![1, 2, 3, 4, 5, 6],
        };
        let frame = pixels.into_frame(&CancelToken::new()).unwrap();
        match frame {
            Frame::Bgra {
                width,
                height,
                bgra,
            } => {
                assert_eq!((width, height), if tag < 5 { (3, 2) } else { (2, 3) });
                assert_eq!(
                    bgra,
                    expected.map(|v| [v, v, v, 255]).as_flattened(),
                    "tag={tag}"
                );
            }
            #[cfg(target_os = "macos")]
            Frame::Surface(_) => panic!("unexpected surface"),
        }
    }
}

#[test]
fn invalid_exif_is_ignored_without_following_offsets_or_thumbnails() {
    for data in [
        &b"II*\0\xff\xff\xff\xff"[..],
        b"MM\0*\0\0\0\x08\xff\xff",
        b"Exif\0\0II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0\x07",
        b"II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0\xff\0\0\0",
        b"II*\0\x08\0\0\0\x01\0\x12\x01\x04\0\x01\0\0\0\x06\0\0\0",
        b"II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x02\0\0\0\x06\0\0\0",
    ] {
        assert_eq!(orientation::read(Some(data)), 1);
    }
}

fn animated_webp() -> Vec<u8> {
    let mut data =
        b"RIFF\0\0\0\0WEBPVP8X\x0a\0\0\0\x02\0\0\0\0\0\0\0\0\0ANIM\x06\0\0\0\0\0\0\0\0\0".to_vec();
    for color in [[0, 0, 255], [255, 0, 0]] {
        let mut frame = Vec::new();
        image_webp::WebPEncoder::new(&mut frame)
            .encode(&color, 1, 1, image_webp::ColorType::Rgb8)
            .unwrap();
        let payload = &frame[12..];
        data.extend_from_slice(b"ANMF");
        data.extend_from_slice(&(16 + payload.len() as u32).to_le_bytes());
        data.extend_from_slice(&[0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 50, 0, 0, 0]);
        data.extend_from_slice(payload);
    }
    let size = (data.len() - 8) as u32;
    data[4..8].copy_from_slice(&size.to_le_bytes());
    data
}

#[test]
fn no_still_cover_for_animated_inputs_or_disguised_movies() {
    let mut apng = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut apng, 1, 1);
        encoder.set_animated(2, 0).unwrap();
        let mut writer = encoder.write_header().unwrap();
        writer.write_image_data(&[0]).unwrap();
        writer.write_image_data(&[255]).unwrap();
        writer.finish().unwrap();
    }
    let webp = animated_webp();
    assert_eq!(
        image_webp::WebPDecoder::new(Cursor::new(&webp))
            .unwrap()
            .num_frames(),
        2
    );
    let dir = tempfile::tempdir().unwrap();
    assert!(png(&apng, &CancelToken::new()).unwrap().is_none());
    assert!(super::webp(&webp, &CancelToken::new()).unwrap().is_none());
    for (name, bytes) in [("animated.png", apng.as_slice()), ("animated.webp", &webp)] {
        let path = dir.path().join(name);
        std::fs::write(&path, bytes).unwrap();
        assert!(matches!(
            load(&path, &CancelToken::new()),
            Ok(Some(Still {
                image: Image::Sequence(..),
                ..
            }))
        ));
    }
    let truncated = dir.path().join("animated.gif");
    std::fs::write(&truncated, b"GIF89a").unwrap();
    assert!(matches!(
        load(&truncated, &CancelToken::new()),
        Err(Error::Open)
    ));
    for (name, payload) in [
        ("movie.mjpeg", JPEG),
        ("sequence.jpg", &[JPEG, JPEG].concat()),
        ("film.png", b"YUV4MPEG2 W80 H48 F15:1 Ip A1:1 C420jpeg\n"),
    ] {
        let path = dir.path().join(name);
        std::fs::write(&path, payload).unwrap();
        assert!(
            load(&path, &CancelToken::new()).unwrap().is_none(),
            "{name}"
        );
    }
}

#[test]
fn cancelled_or_replaced_file_cannot_publish_a_late_frame() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("image.jpg");
    std::fs::write(&file, JPEG).unwrap();
    let id = Session::default().begin().unwrap();
    let shared = Shared::new(VideoOutput::Software);
    let image = load(&file, &shared.stop).unwrap().unwrap();
    std::fs::rename(&file, dir.path().join("older.jpg")).unwrap();
    std::fs::write(&file, JPEG).unwrap();
    let unexpected = || panic!("stale notification");
    assert_eq!(
        image.present(
            id,
            &file,
            0u8.into(),
            &shared,
            std::sync::mpsc::sync_channel(1).1,
            &unexpected
        ),
        Err(Error::Open)
    );
    let image = load(&file, &shared.stop).unwrap().unwrap();
    shared.visible.store(false, Ordering::Relaxed);
    shared.stop.cancel();
    image
        .present(
            id,
            &file,
            0u8.into(),
            &shared,
            std::sync::mpsc::sync_channel(1).1,
            &unexpected,
        )
        .unwrap();
    assert!(shared.latest.lock().unwrap().is_none());
}

#[test]
fn extended_webp_cannot_hide_an_oversized_lossy_frame() {
    // One-pixel VP8X canvas hiding an inconsistent 8193x1 VP8 frame.
    let data = b"RIFF\x28\0\0\0WEBPVP8X\x0a\0\0\0\0\0\0\0\0\0\0\0\0\0VP8 \x0a\0\0\0\x10\0\0\x9d\x01\x2a\x01\x20\x01\0";
    assert!(matches!(webp(data, &CancelToken::new()), Err(Error::Open)));
}

#[test]
fn unsupported_image_formats_and_non_preview_dng_fail_closed_without_mpv_fallback() {
    let dir = tempfile::tempdir().unwrap();
    let stop = CancelToken::new();
    for (name, bytes) in [
        ("photo.jxl", b"\xff\x0a\x00\x00".as_slice()),
        (
            "container.jxl",
            b"\x00\x00\x00\x0cJXL \x0d\x0a\x87\x0a\x00\x00".as_slice(),
        ),
        ("extensionless_jxl", b"\xff\x0a\x10\x20".as_slice()),
        ("raw.cr2", b"II*\0\x10\0\0\0CR\x02\0".as_slice()),
        ("raw.nef", b"MM\0*\0\0\0\x08".as_slice()),
        ("raw.arw", b"II*\0\x08\0\0\0".as_slice()),
        ("photo.avif", b"\0\0\0\x1cftypavif".as_slice()),
        ("photo.heic", b"\0\0\0\x18ftypheic".as_slice()),
        ("photo.heif", b"\0\0\0\x18ftypmif1".as_slice()),
        ("photo.bmp", b"BM\x36\0\0\0\0\0\0\0".as_slice()),
        ("big.tiff", b"II+\0\x08\0\0\0".as_slice()),
        ("nopreview.dng", b"II*\0\x08\0\0\0\x01\0".as_slice()),
    ] {
        let path = dir.path().join(name);
        std::fs::write(&path, bytes).unwrap();
        assert_eq!(
            load(&path, &stop).err(),
            Some(Error::ImageUnsupported),
            "{name} must return ImageUnsupported instead of falling through to libmpv"
        );
    }
    let missing = dir.path().join("missing.jxl");
    assert_eq!(load(&missing, &stop).err(), Some(Error::Open));
}

#[test]
fn animated_apng_gif_and_webp_reject_stale_cancelled_or_replaced_frames() {
    let dir = tempfile::tempdir().unwrap();
    let mut apng = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut apng, 2, 1);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_animated(2, 0).unwrap();
        let mut writer = encoder.write_header().unwrap();
        writer
            .write_image_data(&[255, 0, 0, 255, 0, 255, 0, 255])
            .unwrap();
        writer
            .write_image_data(&[0, 0, 255, 255, 255, 255, 0, 255])
            .unwrap();
        writer.finish().unwrap();
    }
    let mut gif = Vec::new();
    {
        let mut encoder = ::gif::Encoder::new(&mut gif, 1, 1, &[255, 0, 0, 0, 0, 255]).unwrap();
        encoder.set_repeat(::gif::Repeat::Infinite).unwrap();
        for color in [0u8, 1u8] {
            let mut frame = ::gif::Frame::from_indexed_pixels(1, 1, vec![color], None);
            frame.delay = 5;
            encoder.write_frame(&frame).unwrap();
        }
    }
    let webp = animated_webp();
    for (name, bytes) in [
        ("anim.apng", apng.as_slice()),
        ("anim.gif", gif.as_slice()),
        ("anim.webp", webp.as_slice()),
    ] {
        let path = dir.path().join(name);
        std::fs::write(&path, bytes).unwrap();
        let id = Session::default().begin().unwrap();
        let shared = Shared::new(VideoOutput::Software);
        let still = load(&path, &shared.stop).unwrap().unwrap();
        // Replace on disk before first frame publishes -> stale stamp rejected.
        std::fs::rename(&path, dir.path().join(format!("old-{name}"))).unwrap();
        std::fs::write(&path, bytes).unwrap();
        let unexpected = || panic!("stale animated frame published for {name}");
        assert_eq!(
            still.present(
                id,
                &path,
                0u8.into(),
                &shared,
                std::sync::mpsc::sync_channel(1).1,
                &unexpected,
            ),
            Err(Error::Open),
            "{name} replaced file must be rejected"
        );
        // Cancel before presenting -> zero late frames published.
        let still = load(&path, &shared.stop).unwrap().unwrap();
        shared.stop.cancel();
        still
            .present(
                id,
                &path,
                0u8.into(),
                &shared,
                std::sync::mpsc::sync_channel(1).1,
                &unexpected,
            )
            .unwrap();
        assert!(shared.latest.lock().unwrap().is_none(), "{name}");
    }
}

#[test]
fn still_commands_rotate_and_flip_pixels_and_reset_on_new_load() {
    use iris_core::VideoAction;

    let mut session = Session::default();
    let id = session.begin().unwrap();
    let state = State {
        still_image: true,
        paused: true,
        ..State::default()
    };
    assert!(session.observe(id, state));
    let shared = Shared::new(VideoOutput::Software);
    let tmp = tempfile::tempfile().unwrap();
    let stamp = FileStamp::from_file(&tmp, &tmp.metadata().unwrap()).unwrap();
    let noop = || {};
    let mut viewer = Viewer {
        embedded_sensor: None,
        full_size: Some((30, 20)),
        id,
        revision: stamp,
        shared: &shared,
        notify: &noop,
        state,
        transform: Transform::default(),
    };
    let mut current = Frame::Bgra {
        width: 3,
        height: 2,
        bgra: (1u8..=6).flat_map(|v| [v, 0, 0, 255]).collect(),
    };

    let pixels = |frame: &Frame| match frame {
        Frame::Bgra {
            width,
            height,
            bgra,
        } => (
            *width,
            *height,
            bgra.as_chunks::<4>()
                .0
                .iter()
                .map(|p| p[0])
                .collect::<Vec<_>>(),
        ),
        #[cfg(target_os = "macos")]
        Frame::Surface(_) => panic!("unexpected surface"),
    };

    for (action, expected) in [
        (VideoAction::RotateClockwise, (2, 3, vec![4, 1, 5, 2, 6, 3])),
        (VideoAction::FlipHorizontal, (2, 3, vec![1, 4, 2, 5, 3, 6])),
        (
            VideoAction::RotateCounterclockwise,
            (3, 2, vec![4, 5, 6, 1, 2, 3]),
        ),
        (VideoAction::FlipVertical, (3, 2, vec![1, 2, 3, 4, 5, 6])),
    ] {
        let cmd = session.command(Action::Video(action)).unwrap();
        assert!(apply_still_command(&mut viewer, &mut current, cmd));
        assert_eq!(pixels(&current), expected);
    }

    // Publishing sends a transformed copy with video: None and Applied receipt.
    let cw = session
        .command(Action::Video(VideoAction::RotateClockwise))
        .unwrap();
    assert!(apply_still_command(&mut viewer, &mut current, cw));
    publish_batch(&viewer, &current, true, vec![Receipt::Applied(cw)]);
    let update = shared.latest.lock().unwrap().take().unwrap().unwrap();
    assert!(update.video.is_none());
    assert_eq!(update.full_size, Some((20, 30)));
    assert_eq!(update.receipts, vec![Receipt::Applied(cw)]);
    assert_eq!(
        pixels(update.frame.as_ref().unwrap()),
        (2, 3, vec![4, 1, 5, 2, 6, 3])
    );

    // A stale command from an earlier load is rejected.
    let next_id = session.begin().unwrap();
    assert!(session.observe(next_id, state));
    let mut fresh = Viewer {
        embedded_sensor: None,
        full_size: None,
        id: next_id,
        revision: stamp,
        shared: &shared,
        notify: &noop,
        state,
        transform: Transform::default(),
    };
    assert_eq!(fresh.transform, Transform::default());
    assert!(!apply_still_command(&mut fresh, &mut current, cw));
}
