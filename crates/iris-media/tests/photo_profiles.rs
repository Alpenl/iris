//! Check the normal worker and the gallery against fixed, independent pixel
//! values. These synthetic files never contain a display profile or a path.
use iris_base::rt::CancelToken;
use iris_core::Session;
use iris_media::{Error, Frame, Playback, Update, thumbnail};
use moxcms::ColorProfile;
use std::{fs, path::Path, sync::mpsc, time::Duration};

const ROTATE: &[u8] = b"II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0\x06\0\0\0\0\0\0\0";
// Inverse sRGB transfer, D65 P3 -> XYZ -> sRGB, then sRGB transfer.
// All values are in gamut. Allow two codes for profile and LUT rounding.
const PAIR: [u8; 8] = [220, 150, 60, 41, 90, 180, 140, 213];
const EXPECTED: [[u8; 4]; 2] = [[28, 146, 232, 41], [137, 183, 41, 213]];

fn play(path: &Path) -> Result<Update, Error> {
    let id = Session::default().begin().unwrap();
    let (tx, rx) = mpsc::sync_channel(1);
    let player = Playback::start(id, path.to_owned(), 37, move || {
        let _ = tx.try_send(());
    })
    .unwrap();
    rx.recv_timeout(Duration::from_secs(5)).unwrap();
    let result = player.take().unwrap();
    player.shutdown().unwrap();
    if let Ok(update) = &result {
        assert_eq!(update.id, id);
        assert!(update.state.still_image && update.state.paused);
    }
    result
}

fn photo(path: &Path, dimensions: (u32, u32)) -> Vec<u8> {
    let Some(Frame::Bgra {
        width,
        height,
        bgra,
    }) = play(path).unwrap().frame
    else {
        panic!("missing still image")
    };
    assert_eq!((width, height), dimensions);
    assert_eq!(bgra.len(), (width * height * 4) as usize);
    bgra
}

fn check(pixel: &[u8], expected: [u8; 4]) {
    assert_eq!(pixel[3], expected[3]);
    assert!(
        pixel[..3]
            .iter()
            .zip(expected)
            .all(|(&v, code)| v.abs_diff(code) <= 2),
        "got {pixel:?}, expected {expected:?}"
    );
}

fn png(icc: Option<&[u8]>) -> Vec<u8> {
    let mut info = png::Info::with_size(320, 2);
    info.color_type = png::ColorType::Rgba;
    info.exif_metadata = Some(ROTATE.into());
    info.icc_profile = icc.map(Into::into);
    let mut bytes = Vec::new();
    png::Encoder::with_info(&mut bytes, info)
        .unwrap()
        .write_header()
        .unwrap()
        .write_image_data(&PAIR.repeat(320))
        .unwrap();
    bytes
}

#[test]
fn p3_png_preserves_single_pixel_detail_in_the_rotated_original_and_reduces_the_tile_only() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("wide.png");
    let icc = ColorProfile::new_display_p3().encode().unwrap();
    let input = png(Some(&icc));
    fs::write(&path, &input).unwrap();
    let displayed = photo(&path, (2, 320));
    let stop = CancelToken::new();
    let reference = thumbnail::reference(&path, &stop).unwrap();
    assert_eq!((reference.width, reference.height), (2, 320));
    assert_eq!(reference.bgra, displayed);
    for (index, row) in displayed.as_chunks::<8>().0.iter().enumerate() {
        check(&row[..4], EXPECTED[index % 2]);
        check(&row[4..], EXPECTED[index % 2]);
    }

    let tile = thumbnail::load(&path, None, &stop).unwrap().unwrap();
    assert_eq!(tile.revision, reference.revision);
    assert_eq!((tile.width, tile.height), (1, 160));
    assert_eq!(tile.bgra.len(), 160 * 4);
    for pixel in tile.bgra.as_chunks::<4>().0 {
        // Two source columns contribute equally, weighted by straight alpha.
        check(pixel, [119, 177, 72, 127]);
    }
    assert_eq!(fs::read(&path).unwrap(), input);
    fs::write(&path, png(None)).unwrap();
    assert_eq!(&photo(&path, (2, 320))[..4], &[60, 150, 220, 41]);
}

#[test]
fn webp_applies_the_embedded_matrix_without_premultiplying_or_losing_alpha() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("wide.webp");
    let mut input = Vec::new();
    let mut encoder = image_webp::WebPEncoder::new(&mut input);
    encoder.set_exif_metadata(ROTATE.to_vec());
    encoder.set_icc_profile(ColorProfile::new_display_p3().encode().unwrap());
    encoder
        .encode(&PAIR, 2, 1, image_webp::ColorType::Rgba8)
        .unwrap();
    fs::write(&path, input).unwrap();
    let pixels = photo(&path, (1, 2));
    check(&pixels[..4], EXPECTED[0]);
    check(&pixels[4..], EXPECTED[1]);
}

#[test]
fn jpeg_assembles_split_app2_profiles_before_applying_exif() {
    // Use a synthetic matrix exchanging red and blue. Both original patches
    // are saturated, so an ordinary wide-gamut profile could clip identically.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rotated.jpg");
    let mut profile = ColorProfile::new_srgb();
    profile.cicp = None;
    std::mem::swap(&mut profile.red_colorant, &mut profile.blue_colorant);
    let bytes = profile.encode().unwrap();
    let (first, second) = bytes.split_at(bytes.len() / 2);
    let jpeg = include_bytes!("clockwise.jpg");
    let mut input = jpeg[..2].to_vec();
    for (sequence, data) in [(2, second), (1, first)] {
        input.extend_from_slice(b"\xff\xe2");
        input.extend_from_slice(&u16::try_from(data.len() + 16).unwrap().to_be_bytes());
        input.extend_from_slice(b"ICC_PROFILE\0");
        input.extend_from_slice(&[sequence, 2]);
        input.extend_from_slice(data);
    }
    input.extend_from_slice(&jpeg[2..]);
    fs::write(&path, &input).unwrap();
    let pixels = photo(&path, (8, 16));
    let top = &pixels[4 * (4 * 8 + 4)..][..4];
    let bottom = &pixels[4 * (12 * 8 + 4)..][..4];
    assert!(matches!(top, [250..=255, 0..=5, 0..=5, 255]), "{top:?}");
    assert!(
        matches!(bottom, [0..=5, 0..=5, 250..=255, 255]),
        "{bottom:?}"
    );

    // Remove the second fragment, retaining an otherwise valid JPEG.
    // Falling back to untagged RGB would exchange the two visible colors.
    input.drain(2..2 + 18 + second.len());
    fs::write(&path, input).unwrap();
    let stop = CancelToken::new();
    assert_eq!(play(&path).unwrap_err(), Error::ImageProfile);
    assert!(matches!(
        thumbnail::load(&path, None, &stop),
        Err(Error::ImageProfile)
    ));
    assert!(matches!(
        thumbnail::reference(&path, &stop),
        Err(Error::ImageProfile)
    ));
    fs::write(&path, jpeg).unwrap();
    let original = photo(&path, (8, 16));
    assert!(matches!(
        &original[4 * (4 * 8 + 4)..][..4],
        [0..=5, 0..=5, 250..=255, 255]
    ));
}

#[test]
fn unreadable_or_mismatched_profile_cannot_publish_raw_colors_or_poison_a_later_open() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("broken.png");
    let gray = ColorProfile::new_gray_with_gamma(1.).encode().unwrap();
    for bad in [b"bad profile".as_slice(), gray.as_slice()] {
        fs::write(&path, png(Some(bad))).unwrap();
        assert_eq!(play(&path).unwrap_err(), Error::ImageProfile);
        assert!(matches!(
            thumbnail::reference(&path, &CancelToken::new()),
            Err(Error::ImageProfile)
        ));
    }
    fs::write(&path, png(None)).unwrap();
    assert_eq!(&photo(&path, (2, 320))[..4], &[60, 150, 220, 41]);
}
