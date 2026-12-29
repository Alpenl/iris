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
    assert!(matches!(
        webp(data, &CancelToken::new()),
        Err(Error::ImageLimit)
    ));
}
