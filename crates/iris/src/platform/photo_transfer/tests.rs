use super::*;
use image::codecs::png::PngEncoder;
use image::{ExtendedColorType, ImageDecoder, ImageEncoder, ImageFormat, Rgba};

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
        let thumb = crate::platform::decode_remote_thumbnail(&webp).unwrap();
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
