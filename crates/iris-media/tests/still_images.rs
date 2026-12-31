//! Offline pixel samples. The expected BGRA values and directions are fixed
//! independently of the worker's codecs.
use iris_core::Session;
use iris_media::{Error, Frame, Playback, Update};
use std::{path::Path, sync::mpsc, time::Duration};

fn load(path: &Path) -> Result<Update, Error> {
    let id = Session::default().begin().unwrap();
    let (tx, rx) = mpsc::sync_channel(1);
    let player = Playback::start(id, path.to_owned(), 37, move || {
        let _ = tx.try_send(());
    })
    .unwrap();
    rx.recv_timeout(Duration::from_secs(5)).unwrap();
    let result = player.take().unwrap();
    if let Ok(update) = &result {
        assert_eq!(update.id, id);
        assert_eq!(update.state.volume, 37);
    }
    player.shutdown().unwrap();
    result
}

fn pixels(update: Update, expected: (u32, u32)) -> Vec<u8> {
    let Some(Frame::Bgra {
        width,
        height,
        bgra,
    }) = update.frame
    else {
        panic!("no BGRA pixels")
    };
    assert_eq!((width, height), expected);
    assert_eq!(bgra.len(), width as usize * height as usize * 4);
    bgra
}

fn png(rgba: &[u8]) -> Vec<u8> {
    let mut buf = Vec::new();
    let mut encoder = png::Encoder::new(&mut buf, 2, 1);
    encoder.set_color(png::ColorType::Rgba);
    encoder
        .write_header()
        .unwrap()
        .write_image_data(rgba)
        .unwrap();
    buf
}

#[test]
fn replaced_png_keeps_each_loads_unpremultiplied_alpha() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("透明 #1.PNG");
    std::fs::write(&path, png(&[255, 3, 1, 83, 7, 5, 230, 0])).unwrap();
    let first = load(&path).unwrap();
    std::fs::write(&path, png(&[0, 2, 250, 255, 40, 20, 10, 127])).unwrap();
    let second = load(&path).unwrap();
    assert_ne!(first.id, second.id);
    assert_eq!(pixels(first, (2, 1)), [1, 3, 255, 83, 230, 5, 7, 0]);
    assert_eq!(pixels(second, (2, 1)), [250, 2, 0, 255, 10, 20, 40, 127]);
}

#[test]
fn webp_alpha_survives_a_horizontal_exif_flip() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mirror.webp");
    let mut buf = Vec::new();
    let mut encoder = image_webp::WebPEncoder::new(&mut buf);
    encoder.set_exif_metadata(
        b"II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0\x02\0\0\0\0\0\0\0".to_vec(),
    );
    encoder
        .encode(
            &[10, 20, 30, 42, 80, 90, 100, 255],
            2,
            1,
            image_webp::ColorType::Rgba8,
        )
        .unwrap();
    std::fs::write(&path, buf).unwrap();
    assert_eq!(
        pixels(load(&path).unwrap(), (2, 1)),
        [100, 90, 80, 255, 30, 20, 10, 42]
    );
}

#[test]
fn jpeg_clockwise_exif_moves_red_to_top_and_blue_to_bottom() {
    // Synthetic 16x8 PPM with red and blue 8x8 squares, compressed by
    // cjpeg -quality 95 -sample 1x1 -optimize, with a big-endian EXIF 6.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("portrait.jpg");
    std::fs::write(&path, include_bytes!("clockwise.jpg")).unwrap();
    let bgra = pixels(load(&path).unwrap(), (8, 16));
    let top = &bgra[4 * (4 * 8 + 4)..][..4];
    let bottom = &bgra[4 * (12 * 8 + 4)..][..4];
    assert!(matches!(top, [0..=5, 0..=5, 250..=255, 255]), "{top:?}");
    assert!(
        matches!(bottom, [250..=255, 0..=5, 0..=5, 255]),
        "{bottom:?}"
    );
}

#[test]
fn truncated_images_fail_without_poisoning_the_next_open() {
    let dir = tempfile::tempdir().unwrap();
    let image = png(&[233, 9, 12, 255, 0, 0, 0, 255]);
    let jpg = include_bytes!("clockwise.jpg");
    for (name, bytes) in [
        ("bad.png", &image[..image.len() - 8]),
        ("bad.jpg", &jpg[..jpg.len() - 2]),
        ("bad.webp", &b"RIFF\xff\xff\xff\xffWEBPVP8L"[..]),
    ] {
        let path = dir.path().join(name);
        std::fs::write(&path, bytes).unwrap();
        assert_eq!(load(&path).unwrap_err(), Error::Open);
        assert_eq!(std::fs::read(path).unwrap(), bytes);
    }
    let good = dir.path().join("good.png");
    std::fs::write(&good, &image).unwrap();
    let update = load(&good).unwrap();
    assert!(update.state.still_image && update.state.paused);
    assert_eq!(update.state.duration, None);
    assert_eq!(pixels(update, (2, 1))[..4], [12, 9, 233, 255]);
}

#[test]
fn rejects_a_large_snapshot_or_canvas_before_decoding_pixels() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("oversize.png");
    std::fs::write(&path, b"\x89PNG\r\n\x1a\n").unwrap();
    let file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
    file.set_len(256 * 1024 * 1024 + 1).unwrap();
    drop(file);
    assert_eq!(load(&path).unwrap_err(), Error::ImageLimit);
    for (w, h) in [(65_536, 1), (16_385, 16_384)] {
        let mut header = Vec::new();
        drop(png::Encoder::new(&mut header, w, h).write_header().unwrap());
        std::fs::write(&path, header).unwrap();
        assert_eq!(load(&path).unwrap_err(), Error::ImageLimit);
    }
}

#[test]
fn a_picture_beyond_the_shown_size_is_reduced_and_keeps_its_full_size() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("wide.png");
    let mut bytes = Vec::new();
    let mut writer = png::Encoder::new(&mut bytes, 16_384, 2)
        .write_header()
        .unwrap();
    // Every output pixel covers a 2x2 block with the mean of 10 and 30.
    writer.write_image_data(&[10, 30].repeat(16_384)).unwrap();
    writer.finish().unwrap();
    std::fs::write(&path, bytes).unwrap();
    let update = load(&path).unwrap();
    assert_eq!(update.full_size, Some((16_384, 2)));
    assert_eq!(pixels(update, (8192, 1)), [20, 20, 20, 255].repeat(8192));

    let mut bytes = Vec::new();
    let mut writer = png::Encoder::new(&mut bytes, 8192, 1)
        .write_header()
        .unwrap();
    writer.write_image_data(&[7; 8192]).unwrap();
    writer.finish().unwrap();
    std::fs::write(&path, bytes).unwrap();
    assert_eq!(load(&path).unwrap().full_size, None);
}

#[test]
fn palette_transparency_and_high_bit_grayscale_have_the_right_stride() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sample.png");
    let mut bytes = Vec::new();
    let mut encoder = png::Encoder::new(&mut bytes, 2, 1);
    encoder.set_color(png::ColorType::Indexed);
    encoder.set_palette([14, 90, 255, 70, 3, 0].as_slice());
    encoder.set_trns([128, 255].as_slice());
    encoder
        .write_header()
        .unwrap()
        .write_image_data(&[0, 1])
        .unwrap();
    std::fs::write(&path, bytes).unwrap();
    assert_eq!(
        pixels(load(&path).unwrap(), (2, 1)),
        [255, 90, 14, 128, 0, 3, 70, 255]
    );
    let mut bytes = Vec::new();
    let mut encoder = png::Encoder::new(&mut bytes, 2, 1);
    encoder.set_color(png::ColorType::GrayscaleAlpha);
    encoder.set_depth(png::BitDepth::Sixteen);
    encoder
        .write_header()
        .unwrap()
        .write_image_data(&[0xab, 0, 0xdd, 0, 1, 2, 3, 4])
        .unwrap();
    std::fs::write(&path, bytes).unwrap();
    assert_eq!(
        pixels(load(&path).unwrap(), (2, 1)),
        [0xab, 0xab, 0xab, 0xdd, 1, 1, 1, 3]
    );
}

#[test]
fn long_extensionless_png_retains_single_pixel_detail_after_orientation() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("long");
    let mut buf = Vec::new();
    let mut info = png::Info::with_size(1, 8192);
    info.exif_metadata =
        Some((&b"II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0\x06\0\0\0\0\0\0\0"[..]).into());
    let source = [0u8, 255].repeat(4096);
    png::Encoder::with_info(&mut buf, info)
        .unwrap()
        .write_header()
        .unwrap()
        .write_image_data(&source)
        .unwrap();
    std::fs::write(&path, buf).unwrap();
    let bgra = pixels(load(&path).unwrap(), (8192, 1));
    for (&v, pixel) in source.iter().rev().zip(bgra.as_chunks::<4>().0) {
        assert_eq!(pixel, &[v, v, v, 255]);
    }
}

#[test]
fn lossy_webp_preserves_alpha_and_channel_order() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("photo.webp");
    let mut buf = Vec::new();
    let mut encoder = image_webp::WebPEncoder::new(&mut buf);
    let mut params = image_webp::EncoderParams::default();
    params.use_lossy = true;
    encoder.set_params(params);
    encoder
        .encode(
            &[250, 3, 7, 88].repeat(16 * 16),
            16,
            16,
            image_webp::ColorType::Rgba8,
        )
        .unwrap();
    std::fs::write(&path, buf).unwrap();
    let result = pixels(load(&path).unwrap(), (16, 16));
    assert!(matches!(&result[..4], [0..=24, 0..=24, 230..=255, 88]));
}

fn encode_tiff_rgba8(
    width: u32,
    height: u32,
    rgba: &[u8],
    orientation: Option<u16>,
    icc: Option<&[u8]>,
) -> Vec<u8> {
    let mut cursor = std::io::Cursor::new(Vec::new());
    {
        let mut encoder = tiff::encoder::TiffEncoder::new(&mut cursor).unwrap();
        let mut image = encoder
            .new_image::<tiff::encoder::colortype::RGBA8>(width, height)
            .unwrap();
        if let Some(orient) = orientation {
            image
                .encoder()
                .write_tag(tiff::tags::Tag::Orientation, orient)
                .unwrap();
        }
        if let Some(profile) = icc {
            image
                .encoder()
                .write_tag(tiff::tags::Tag::IccProfile, profile)
                .unwrap();
        }
        image.write_data(rgba).unwrap();
    }
    cursor.into_inner()
}

#[test]
fn tiff_decodes_rgba8_rgb16_orientation_icc_and_thumbnails_within_bounds() {
    let dir = tempfile::tempdir().unwrap();
    // 2x1 RGBA8 with Orientation=2 (horizontal flip) and valid sRGB ICC profile.
    let srgb = moxcms::ColorProfile::new_srgb().encode().unwrap();
    let tiff_bytes = encode_tiff_rgba8(
        2,
        1,
        &[10, 20, 30, 80, 200, 100, 50, 255],
        Some(2),
        Some(&srgb),
    );
    let path = dir.path().join("oriented.tiff");
    std::fs::write(&path, &tiff_bytes).unwrap();
    let bgra = pixels(load(&path).unwrap(), (2, 1));
    assert_eq!(bgra, [50, 100, 200, 255, 30, 20, 10, 80]);

    // Gallery thumbnail and reference decode must also work on TIFF.
    let stop = iris_base::rt::CancelToken::new();
    let tile = iris_media::thumbnail::load(&path, None, &stop)
        .unwrap()
        .unwrap();
    assert_eq!((tile.width, tile.height), (2, 1));
    assert_eq!(tile.bgra, [50, 100, 200, 255, 30, 20, 10, 80]);
    let reference = iris_media::thumbnail::reference(&path, &stop).unwrap();
    assert_eq!(reference.bgra, tile.bgra);

    // 16-bit RGB TIFF with LZW compression downscales to 8-bit BGRA cleanly.
    let mut cursor = std::io::Cursor::new(Vec::new());
    {
        let mut encoder = tiff::encoder::TiffEncoder::new(&mut cursor)
            .unwrap()
            .with_compression(tiff::encoder::Compression::Lzw);
        encoder
            .write_image::<tiff::encoder::colortype::RGB16>(
                2,
                1,
                &[0xaa00, 0xbb00, 0xcc00, 0x1100, 0x2200, 0x3300],
            )
            .unwrap();
    }
    let rgb16 = dir.path().join("deflate16.tif");
    std::fs::write(&rgb16, cursor.into_inner()).unwrap();
    assert_eq!(
        pixels(load(&rgb16).unwrap(), (2, 1)),
        [0xcc, 0xbb, 0xaa, 255, 0x33, 0x22, 0x11, 255]
    );

    // Corrupt ICC profile in TIFF fails closed with ImageProfile.
    let bad_icc = encode_tiff_rgba8(1, 1, &[1, 2, 3, 255], None, Some(b"not-a-valid-icc"));
    let bad_icc_path = dir.path().join("bad_icc.tif");
    std::fs::write(&bad_icc_path, bad_icc).unwrap();
    assert_eq!(load(&bad_icc_path).unwrap_err(), Error::ImageProfile);

    // Corrupt TIFF returns Error::Open without poisoning the next open.
    let corrupt = dir.path().join("corrupt.tif");
    std::fs::write(&corrupt, b"II*\0\x08\0\0\0\xff").unwrap();
    assert_eq!(load(&corrupt).unwrap_err(), Error::Open);
    assert_eq!(pixels(load(&path).unwrap(), (2, 1)), bgra);

    // Unsupported image extensions fail closed with ImageUnsupported.
    for (name, bytes) in [
        ("sample.jxl", b"\xff\x0a\x00".as_slice()),
        ("camera.cr2", b"II*\0\x10\0\0\0CR\x02\0".as_slice()),
        ("camera.nef", b"MM\0*\0\0\0\x08".as_slice()),
        ("camera.arw", b"II*\0\x08\0\0\0".as_slice()),
    ] {
        let unsupported = dir.path().join(name);
        std::fs::write(&unsupported, bytes).unwrap();
        assert_eq!(load(&unsupported).unwrap_err(), Error::ImageUnsupported);
        assert!(matches!(
            iris_media::thumbnail::load(&unsupported, None, &stop),
            Err(Error::ImageUnsupported)
        ));
    }
}

#[test]
fn rapid_reverse_paging_between_same_size_distinct_images_delivers_exact_pixels() {
    let dir = tempfile::tempdir().unwrap();
    let files = [
        (
            dir.path().join("01.png"),
            [250, 10, 20, 255, 250, 10, 20, 255],
        ),
        (
            dir.path().join("02.png"),
            [10, 245, 30, 255, 10, 245, 30, 255],
        ),
        (
            dir.path().join("03.png"),
            [20, 30, 240, 255, 20, 30, 240, 255],
        ),
    ];
    for (path, rgba) in &files {
        std::fs::write(path, png(rgba)).unwrap();
    }
    // Page forward 0 -> 1 -> 2 then rapidly reverse 2 -> 1 -> 0 -> 2 -> 0,
    // verifying every LoadId delivers its own exact same-size pixels.
    let mut session = Session::default();
    let sequence = [0usize, 1, 2, 1, 0, 2, 0];
    let mut seen_ids = Vec::new();
    for idx in sequence {
        let id = session.begin().unwrap();
        assert!(!seen_ids.contains(&id));
        seen_ids.push(id);
        let (tx, rx) = mpsc::sync_channel(1);
        let player = Playback::start(id, files[idx].0.clone(), 50, move || {
            let _ = tx.try_send(());
        })
        .unwrap();
        rx.recv_timeout(Duration::from_secs(5)).unwrap();
        let update = player.take().unwrap().unwrap();
        player.shutdown().unwrap();
        assert_eq!(update.id, id);
        let rgba = files[idx].1;
        let expected = [
            rgba[2], rgba[1], rgba[0], rgba[3], rgba[6], rgba[5], rgba[4], rgba[7],
        ];
        assert_eq!(pixels(update, (2, 1)), expected);
    }
}
