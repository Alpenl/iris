use super::*;
use std::fs;

const JPEG: &[u8] = include_bytes!("../../tests/clockwise.jpg");

fn alpha_pair() -> Vec<u8> {
    let mut bytes = Vec::new();
    let mut encoder = png::Encoder::new(&mut bytes, 320, 2);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().unwrap();
    writer
        .write_image_data(&[255, 0, 0, 255, 0, 0, 255, 0].repeat(320))
        .unwrap();
    writer.finish().unwrap();
    bytes
}

#[test]
fn shared_probe_preserves_media_fallback_but_a_gallery_request_cannot_play_a_movie() {
    for ext in [
        "PNG", "jpg", "JPEG", "jpe", "JfIf", "WebP", "tif", "TIFF", "BmP",
    ] {
        assert_eq!(
            still_extension(OsStr::new(ext)).unwrap(),
            ext.to_ascii_lowercase()
        );
    }
    for ext in ["mp4", "mjpeg", "png.old", "dng", "gif", "apng", ""] {
        assert_eq!(still_extension(OsStr::new(ext)), None);
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("motion.jpg");
    let stop = CancelToken::new();
    for data in [b"abc".as_slice(), &[JPEG, JPEG].concat()] {
        fs::write(&path, data).unwrap();
        let mut file = File::open(&path).unwrap();
        let stamp = FileStamp::from_file(&file, &file.metadata().unwrap()).unwrap();
        assert!(
            read_pixels(&mut file, stamp, &stop, None)
                .unwrap()
                .is_none()
        );
        assert!(matches!(load(&path, None, &stop), Err(Error::Open)));
    }
}

#[test]
fn png_real_decode_preserves_straight_alpha_and_revalidates_cache_hits() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("tile.png");
    let stop = CancelToken::new();
    let encoded = alpha_pair();
    fs::write(&path, &encoded).unwrap();
    let tile = load(&path, None, &stop).unwrap().unwrap();
    assert_eq!((tile.width, tile.height), (160, 1));
    assert_eq!(tile.bgra, [0, 0, 255, 128].repeat(160));
    let original = reference(&path, &stop).unwrap();
    assert_eq!((original.width, original.height), (320, 2));
    assert_eq!(original.revision, tile.revision);
    assert_eq!(&original.bgra[..8], &[0, 0, 255, 255, 255, 0, 0, 0]);
    assert!(load(&path, Some(tile.revision), &stop).unwrap().is_none());

    // Even identical bytes in a replacement file have a different identity.
    fs::rename(&path, dir.path().join("old.png")).unwrap();
    fs::write(&path, encoded).unwrap();
    assert_eq!(verify(&path, tile.revision, &stop), Err(Error::Open));
    let fresh = load(&path, Some(tile.revision), &stop).unwrap().unwrap();
    assert_ne!(fresh.revision, tile.revision);
    stop.cancel();
    assert!(matches!(reference(&path, &stop), Err(Error::Closed)));
    assert!(matches!(
        load(&path, Some(fresh.revision), &stop),
        Err(Error::Closed)
    ));
}

#[test]
fn jpeg_orientation_and_webp_colors_follow_the_playback_decoder() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rotate.JPEG");
    fs::write(&path, JPEG).unwrap();
    let stop = CancelToken::new();
    let tile = load(&path, None, &stop).unwrap().unwrap();
    assert_eq!((tile.width, tile.height), (8, 16));
    let mut data = Vec::new();
    image_webp::WebPEncoder::new(&mut data)
        .encode(
            &[50, 89, 153].repeat(320 * 20),
            320,
            20,
            image_webp::ColorType::Rgb8,
        )
        .unwrap();
    let webp = dir.path().join("test.webp");
    fs::write(&webp, data).unwrap();
    let tile = load(&webp, None, &stop).unwrap().unwrap();
    assert_eq!((tile.width, tile.height), (160, 10));
    assert_eq!(tile.bgra, [153, 89, 50, 255].repeat(160 * 10));
}

#[test]
fn still_limits_apply_before_reduction_and_animation_never_becomes_a_still() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("tile.png");
    let stop = CancelToken::new();
    let mut data = Vec::new();
    let mut writer = png::Encoder::new(&mut data, 65_536, 1)
        .write_header()
        .unwrap();
    writer.write_image_data(&[12; 65_536]).unwrap();
    writer.finish().unwrap();
    fs::write(&path, &data).unwrap();
    assert!(matches!(load(&path, None, &stop), Err(Error::ImageLimit)));
    assert!(matches!(reference(&path, &stop), Err(Error::ImageLimit)));

    data.clear();
    let mut animated = png::Encoder::new(&mut data, 1, 1);
    animated.set_animated(2, 0).unwrap();
    let mut writer = animated.write_header().unwrap();
    writer.write_image_data(&[1]).unwrap();
    writer.write_image_data(&[254]).unwrap();
    writer.finish().unwrap();
    fs::write(&path, data).unwrap();
    assert!(matches!(load(&path, None, &stop), Err(Error::Open)));
    assert!(matches!(reference(&path, &stop), Err(Error::Open)));

    let movie = dir.path().join("frame.mjpeg");
    fs::write(&movie, JPEG).unwrap();
    assert!(matches!(load(&movie, None, &stop), Err(Error::Open)));
}

#[test]
fn oversized_invalid_and_redirected_inputs_have_no_preview() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("test.png");
    let stop = CancelToken::new();
    fs::File::create(&path)
        .unwrap()
        .set_len(MAX_INPUT as u64 + 1)
        .unwrap();
    assert!(matches!(load(&path, None, &stop), Err(Error::ImageLimit)));
    fs::write(&path, b"not an image").unwrap();
    assert!(matches!(load(&path, None, &stop), Err(Error::Open)));
    fs::write(&path, [JPEG, JPEG].concat()).unwrap();
    assert!(matches!(load(&path, None, &stop), Err(Error::Open)));
    #[cfg(unix)]
    {
        fs::write(&path, alpha_pair()).unwrap();
        let link = dir.path().join("moved.png");
        std::os::unix::fs::symlink(path, &link).unwrap();
        assert!(matches!(load(&link, None, &stop), Err(Error::Open)));
    }
}

#[test]
fn decode_bytes_bounds_and_reduces_in_memory_stills_without_filesystem_io() {
    let stop = CancelToken::new();
    let (w, h, bgra) = decode_bytes(&alpha_pair(), &stop).unwrap();
    assert_eq!((w, h), (160, 1));
    assert_eq!(bgra, [0, 0, 255, 128].repeat(160));
    assert_eq!(
        decode_bytes(b"\xff\x0a\x00\x00", &stop),
        Err(Error::ImageUnsupported)
    );
    assert_eq!(decode_bytes(b"not an image", &stop), Err(Error::Open));
    stop.cancel();
    assert_eq!(decode_bytes(&alpha_pair(), &stop), Err(Error::Closed));
}
