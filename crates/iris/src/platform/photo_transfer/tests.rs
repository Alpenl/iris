use super::*;
use image::codecs::png::PngEncoder;
use image::{ExtendedColorType, ImageDecoder, ImageEncoder, ImageFormat, Rgba};

#[test]
fn desktop_background_checks_the_original_at_handoff_and_holds_it_during_the_call() {
    use std::fs;

    let dir = std::env::temp_dir().join(format!("iris-wallpaper-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let path = dir.join("photo.png");
    let replacement = dir.join("other.png");
    let image = RgbaImage::from_pixel(2, 2, Rgba([1, 2, 3, 255]));
    let bytes = encode(&image, ScreenshotFormat::Png).unwrap();
    fs::write(&path, &bytes).unwrap();
    let source = LocalPhoto::capture(path.clone(), None).unwrap();
    let cancelled = AtomicBool::new(false);
    let mut calls = 0;
    assert!(with_desktop_photo(&source, &cancelled, || {
        calls += 1;
        assert_eq!(source.path(), path);
        #[cfg(windows)]
        assert!(fs::File::options().write(true).open(&path).is_err());
        true
    }));
    assert_eq!(calls, 1);
    cancelled.store(true, Ordering::Release);
    assert!(!with_desktop_photo(&source, &cancelled, || panic!(
        "cancelled job ran"
    )));

    // Replace the file between capture and publication without changing length or mtime.
    let modified = fs::metadata(&path).unwrap().modified().unwrap();
    fs::write(&replacement, &bytes).unwrap();
    fs::File::options()
        .write(true)
        .open(&replacement)
        .unwrap()
        .set_modified(modified)
        .unwrap();
    fs::remove_file(&path).unwrap();
    fs::rename(&replacement, &path).unwrap();
    assert_eq!(fs::metadata(&path).unwrap().modified().unwrap(), modified);
    assert!(!with_desktop_photo(
        &source,
        &AtomicBool::new(false),
        || panic!("replacement published")
    ));
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn photo_transfer_profile_accepts_only_a_disposable_nonce() {
    let nonce = "A263F04A-95CC-4C7E-880D-50EA48A24565";
    assert_eq!(
        profile_nonce(&format!("iris-transfer-{nonce}-rand")),
        Some(nonce)
    );
    for invalid in [
        "NSGeneralPboard",
        "iris-transfer-NSGeneralPboard-foo",
        "iris-transfer-A263F04A-95CC-4C7E-880D-50EA48A24565",
        "iris-transfer-A263F04A095CC-4C7E-880D-50EA48A24565-fake",
    ] {
        assert!(profile_nonce(invalid).is_none());
    }
}

#[test]
fn photo_transfer_and_remote_thumbnail_apply_webp_orientation_after_odd_icc_chunk() {
    let tiff = b"II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0\x06\0\0\0\0\0\0\0";
    for prefix in [&b""[..], &b"Exif\0\0"[..]] {
        let mut webp = Vec::new();
        let mut encoder = image::codecs::webp::WebPEncoder::new_lossless(&mut webp);
        encoder.set_icc_profile(vec![1, 2, 3]).unwrap();
        encoder.set_exif_metadata([prefix, tiff].concat()).unwrap();
        encoder
            .write_image(
                &[255, 0, 0, 255, 0, 0, 255, 255],
                2,
                1,
                ExtendedColorType::Rgba8,
            )
            .unwrap();
        let pixels = decode_rgba(&webp, ImageFormat::WebP).unwrap().into_rgba8();
        assert_eq!(pixels.dimensions(), (1, 2));
        assert_eq!(pixels[(0, 0)], Rgba([255, 0, 0, 255]));
        assert_eq!(pixels[(0, 1)], Rgba([0, 0, 255, 255]));
        let thumb = crate::platform::decode_remote_thumbnail(&webp, &mut |_| true).unwrap();
        let size = thumb.size(0);
        assert_eq!(i32::from(size.height), 2 * i32::from(size.width));
    }
}

#[test]
fn photo_transfer_reencodes_pixels_with_exif_applied_once_and_no_private_tags() {
    let sentinel = b"synthetic private artist";
    let mut exif =
        b"II\x2a\0\x08\0\0\0\x02\0\x12\x01\x03\0\x01\0\0\0\x06\0\0\0\x3b\x01\x02\0".to_vec();
    exif.extend(((sentinel.len() + 1) as u32).to_le_bytes());
    exif.extend(38u32.to_le_bytes());
    exif.extend(0u32.to_le_bytes());
    exif.extend(sentinel);
    exif.push(0);
    let mut png = Vec::new();
    let mut writer = PngEncoder::new(&mut png);
    writer.set_exif_metadata(exif).unwrap();
    let src = [255, 0, 0, 255, 0, 255, 0, 255, 255, 255, 0, 128, 0, 0, 0, 0];
    writer
        .write_image(&src, 2, 2, ExtendedColorType::Rgba8)
        .unwrap();
    assert!(png.windows(sentinel.len()).any(|w| w == sentinel));
    let image = decode_rgba(&png, ImageFormat::Png).unwrap().into_rgba8();
    assert_eq!(image[(0, 0)], Rgba([255, 255, 0, 128]));
    assert_eq!(image[(1, 0)], Rgba([255, 0, 0, 255]));
    assert_eq!(image[(0, 1)], Rgba([0, 0, 0, 0]));
    assert_eq!(image[(1, 1)], Rgba([0, 255, 0, 255]));
    #[cfg(target_os = "macos")]
    assert_eq!(native::decode_rgba(&png).unwrap().into_rgba8(), image);
    for (setting, format) in [
        (ScreenshotFormat::Png, ImageFormat::Png),
        (ScreenshotFormat::Webp, ImageFormat::WebP),
        (ScreenshotFormat::Jpg, ImageFormat::Jpeg),
    ] {
        let encoded = encode(&image, setting).unwrap();
        assert_eq!(image::guess_format(&encoded).unwrap(), format);
        assert!(!encoded.windows(sentinel.len()).any(|w| w == sentinel));
        let reader = image::ImageReader::with_format(std::io::Cursor::new(&encoded), format);
        assert!(
            reader
                .into_decoder()
                .unwrap()
                .exif_metadata()
                .unwrap()
                .is_none()
        );
        if format != ImageFormat::Jpeg {
            assert_eq!(
                image::load_from_memory(&encoded).unwrap().into_rgba8(),
                image
            );
        }
    }
}

#[test]
fn decode_saved_screenshot_reads_supported_formats_and_rejects_cancelled_or_invalid() {
    let dir = std::env::temp_dir().join(format!("iris-decode-saved-shot-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let source = RgbaImage::from_raw(
        2,
        2,
        vec![
            255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 255, 255,
        ],
    )
    .unwrap();
    let cancelled = AtomicBool::new(false);

    for (fmt, name) in [
        (ScreenshotFormat::Png, "shot.png"),
        (ScreenshotFormat::Webp, "shot.webp"),
        (ScreenshotFormat::Jpg, "shot.jpg"),
    ] {
        let path = dir.join(name);
        std::fs::write(&path, encode(&source, fmt).unwrap()).unwrap();
        let decoded = decode_saved_screenshot(&path, &cancelled).unwrap();
        assert_eq!(decoded.dimensions(), (2, 2));
        if fmt != ScreenshotFormat::Jpg {
            assert_eq!(decoded, source);
        }
        assert!(ClipboardData::image(&decoded).is_some());
    }

    // Cancelled flag, relative path, empty file, and corrupt payload fail safely.
    let png_path = dir.join("shot.png");
    let tripped = AtomicBool::new(true);
    assert!(decode_saved_screenshot(&png_path, &tripped).is_none());
    assert!(decode_saved_screenshot(Path::new("shot.png"), &cancelled).is_none());

    let empty_path = dir.join("empty.png");
    std::fs::write(&empty_path, b"").unwrap();
    assert!(decode_saved_screenshot(&empty_path, &cancelled).is_none());

    let corrupt_path = dir.join("corrupt.png");
    std::fs::write(&corrupt_path, b"not an image").unwrap();
    assert!(decode_saved_screenshot(&corrupt_path, &cancelled).is_none());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn screenshot_directory_honors_isolation_before_using_a_desktop_destination() {
    let custom = std::env::temp_dir().join("用户截图");
    let path = custom.to_str().unwrap();
    assert_eq!(screenshot_directory(None, ""), None);
    assert_eq!(screenshot_directory(None, path), None);
    assert_eq!(
        screenshot_directory(Some(Target::Desktop), "relative"),
        None
    );
    assert_eq!(
        screenshot_directory(Some(Target::Desktop), path).as_ref(),
        Some(&custom)
    );

    #[cfg(feature = "devtools")]
    for setting in ["", path] {
        let profile = std::env::temp_dir().join("isolated-profile");
        let target = Target::Isolated {
            profile: profile.clone(),
            #[cfg(target_os = "macos")]
            name: String::new(),
        };
        assert_eq!(
            screenshot_directory(Some(target), setting),
            Some(profile.join("Screenshots"))
        );
    }
}
