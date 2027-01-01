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
        assert!(update.id == id && update.state.volume == 37);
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

fn encode_png(
    w: u32,
    h: u32,
    cfg: impl FnOnce(&mut png::Encoder<'_, &mut Vec<u8>>),
    data: &[u8],
) -> Vec<u8> {
    let mut buf = Vec::new();
    let mut enc = png::Encoder::new(&mut buf, w, h);
    cfg(&mut enc);
    enc.write_header().unwrap().write_image_data(data).unwrap();
    buf
}

fn png(rgba: &[u8]) -> Vec<u8> {
    encode_png(2, 1, |e| e.set_color(png::ColorType::Rgba), rgba)
}

fn bitmap(w: i32, h: i32, depth: u16, dib: usize, palette: &[[u8; 4]], rows: &[u8]) -> Vec<u8> {
    let start = 14 + dib + palette.len() * 4;
    let mut data = vec![0; start];
    data[..2].copy_from_slice(b"BM");
    data[2..6].copy_from_slice(&((start + rows.len()) as u32).to_le_bytes());
    data[10..14].copy_from_slice(&(start as u32).to_le_bytes());
    data[14..18].copy_from_slice(&(dib as u32).to_le_bytes());
    data[18..22].copy_from_slice(&w.to_le_bytes());
    data[22..26].copy_from_slice(&h.to_le_bytes());
    data[26..28].copy_from_slice(&1u16.to_le_bytes());
    data[28..30].copy_from_slice(&depth.to_le_bytes());
    data[46..50].copy_from_slice(&(palette.len() as u32).to_le_bytes());
    if dib >= 108 {
        data[70..74].copy_from_slice(&0x73524742u32.to_le_bytes());
    }
    data[14 + dib..].copy_from_slice(palette.as_flattened());
    data.extend_from_slice(rows);
    data
}

#[test]
fn bitmap_rows_palette_and_alpha_agree_in_viewer_gallery_and_reference() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("颜色.BmP");
    let stop = iris_base::rt::CancelToken::new();
    let palette = [[0, 0, 255, 0], [255, 0, 0, 19]];
    let expected = [0, 0, 255, 255, 255, 0, 0, 255];
    for bytes in [
        bitmap(2, 1, 1, 40, &palette, &[0x40, 9, 9, 9]),
        bitmap(2, 1, 4, 40, &palette, &[0x01, 9, 9, 9]),
        bitmap(2, 1, 8, 40, &palette, &[0, 1, 9, 9]),
        bitmap(2, 1, 16, 40, &[], &[0, 0x7c, 0x1f, 0]),
        bitmap(2, 1, 24, 40, &[], &[0, 0, 255, 255, 0, 0, 9, 9]),
        bitmap(2, 1, 32, 40, &[], &[0, 0, 255, 0, 255, 0, 0, 0]),
    ] {
        std::fs::write(&path, &bytes).unwrap();
        let image = load(&path).unwrap();
        assert!(image.state.still_image && !image.state.animated_image);
        let stamp = image.still_revision.unwrap();
        assert_eq!(pixels(image, (2, 1)), expected);
        let tile = iris_media::thumbnail::load_indexed(&path, stamp, None, &stop)
            .unwrap()
            .unwrap();
        assert_eq!(tile.bgra, expected);
        let original = iris_media::thumbnail::reference(&path, &stop).unwrap();
        assert_eq!(original.bgra, expected);
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
    }
    for (h, rows) in [
        (2, [4, 5, 6, 0, 1, 2, 3, 127]),
        (-2, [1, 2, 3, 127, 4, 5, 6, 0]),
    ] {
        let bytes = bitmap(1, h, 32, 40, &[], &rows);
        std::fs::write(&path, &bytes).unwrap();
        assert_eq!(
            pixels(load(&path).unwrap(), (1, 2)),
            [1, 2, 3, 127, 4, 5, 6, 0]
        );
    }
}

#[test]
fn bitmap_v4_panorama_preserves_source_geometry_and_downsamples_to_the_display_limit() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("panorama.bmp");
    let mut bytes = bitmap(17408, 272, 24, 108, &[], &[255, 0, 0].repeat(17408 * 272));
    let length = bytes.len() as u32 - 122;
    bytes[34..38].copy_from_slice(&length.to_le_bytes());
    std::fs::write(&path, bytes).unwrap();
    let image = load(&path).unwrap();
    assert_eq!(image.full_size, Some((17408, 272)));
    assert_eq!(
        pixels(image, (8192, 128)),
        [255, 0, 0, 255].repeat(8192 * 128)
    );
}

#[test]
fn packed_bitmap_thumbnail_uses_native_rows_without_a_display_sized_intermediate() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("packed.bmp");
    let palette = [[0, 0, 0, 0], [255, 255, 255, 0]];
    let data = bitmap(16384, 2047, 1, 40, &palette, &vec![0x55; 2048 * 2047]);
    std::fs::write(&path, &data).unwrap();
    let stop = iris_base::rt::CancelToken::new();
    let tile = iris_media::thumbnail::load(&path, None, &stop)
        .unwrap()
        .unwrap();
    assert_eq!((tile.width, tile.height), (160, 20));
    // A 102.4-pixel interval covers 51 to 51.4 white pixels.
    // Reducing via the display surface would first average the stripes away.
    assert_eq!(&tile.bgra[..4], [127, 127, 127, 255]);
    assert_eq!(&tile.bgra[8..12], [128, 128, 128, 255]);
    assert_eq!(
        iris_media::thumbnail::decode_bytes(&data, &stop).unwrap(),
        (160, 20, tile.bgra)
    );
}

#[test]
fn packed_bitmap_at_the_expansion_ceiling_still_has_a_small_gallery_tile() {
    let palette = [[0, 0, 0, 0], [255, 255, 255, 0]];
    let bytes = bitmap(8192, 6400, 1, 40, &palette, &vec![0x55; 1024 * 6400]);
    let (w, h, bgra) =
        iris_media::thumbnail::decode_bytes(&bytes, &iris_base::rt::CancelToken::new()).unwrap();
    assert_eq!((w, h), (160, 125));
    assert_eq!(bgra.len(), 160 * 125 * 4);
    assert_eq!(&bgra[..4], [126, 126, 126, 255]);
    assert_eq!(&bgra[8..12], [128, 128, 128, 255]);
}

#[test]
fn streamed_bitmap_chooses_alpha_across_all_rows_before_area_averaging() {
    let stop = iris_base::rt::CancelToken::new();
    for (alpha, expected) in [(0, [128, 0, 128, 255]), (255, [0, 0, 255, 128])] {
        let rows = [[255, 0, 0, 0].repeat(320), [0, 0, 255, alpha].repeat(320)].concat();
        let bytes = bitmap(320, -2, 32, 40, &[], &rows);
        assert_eq!(
            iris_media::thumbnail::decode_bytes(&bytes, &stop).unwrap(),
            (160, 1, expected.repeat(160))
        );
    }
}

#[test]
fn bitmap_rejects_missing_rows_bad_palette_and_huge_dimensions_before_allocation() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("invalid.bmp");
    let stop = iris_base::rt::CancelToken::new();
    let mut overlap = bitmap(1, 1, 24, 40, &[], &[0; 4]);
    overlap[10..14].copy_from_slice(&14u32.to_le_bytes());
    let mut compressed = bitmap(1, 1, 24, 40, &[], &[0; 4]);
    compressed[30] = 1;
    let mut linked_profile = bitmap(1, 1, 24, 124, &[], &[0; 4]);
    linked_profile[70..74].copy_from_slice(&0x4c49_4e4bu32.to_le_bytes());
    for (bytes, error) in [
        (overlap, Error::Open),
        (compressed, Error::ImageUnsupported),
        (linked_profile, Error::ImageProfile),
        (bitmap(3, 1, 24, 40, &[], &[0; 9]), Error::Open),
        (bitmap(1, 1, 8, 40, &[[0; 4]], &[1, 0, 0, 0]), Error::Open),
        (bitmap(65536, 1, 24, 40, &[], &[]), Error::ImageLimit),
        (bitmap(1, i32::MIN, 24, 40, &[], &[]), Error::ImageLimit),
        (bitmap(65535, 65535, 1, 40, &[], &[]), Error::ImageLimit),
        (bitmap(8192, 8192, 1, 40, &[], &[]), Error::ImageLimit),
    ] {
        std::fs::write(&path, &bytes).unwrap();
        assert_eq!(load(&path).unwrap_err(), error);
        assert!(matches!(iris_media::thumbnail::load(&path, None, &stop), Err(e) if e == error));
    }
}

#[test]
fn jpeg_xl_codestream_and_container_have_the_same_oriented_srgb_and_straight_alpha_in_every_view() {
    use iris_media::thumbnail;
    let dir = tempfile::tempdir().unwrap();
    let stop = iris_base::rt::CancelToken::new();
    for (name, bytes, alpha) in [
        (
            "plain.jxl",
            include_bytes!("../../../tests/fixtures/preview/plain.jxl").as_slice(),
            false,
        ),
        (
            "alpha.JXL",
            include_bytes!("../../../tests/fixtures/preview/alpha.jxl").as_slice(),
            true,
        ),
    ] {
        let path = dir.path().join(name);
        std::fs::write(&path, bytes).unwrap();
        let update = load(&path).unwrap();
        assert!(update.state.still_image && update.state.paused && !update.state.animated_image);
        assert_eq!(update.embedded_sensor, None);
        let revision = update.still_revision.unwrap();
        let original = pixels(update, (192, 128));
        let tile = thumbnail::load_indexed(&path, revision, None, &stop)
            .unwrap()
            .unwrap();
        assert_eq!((tile.width, tile.height), (160, 107));
        assert_eq!(tile.revision, revision);
        assert_eq!(
            thumbnail::decode_bytes(bytes, &stop).unwrap(),
            (160, 107, tile.bgra.clone())
        );
        let compare = thumbnail::reference(&path, &stop).unwrap();
        assert_eq!(compare.bgra, original);
        for (w, h, data) in [(192, 128, &original), (160, 107, &tile.bgra)] {
            let point = |x: usize, y: usize| &data[4 * ((y * h / 4) * w + x * w / 4)..][..4];
            assert_eq!(point(1, 1), [14, 8, 245, 255]);
            assert_eq!(point(3, 1), [9, 248, 8, if alpha { 192 } else { 255 }]);
            assert_eq!(point(1, 3), [243, 11, 6, if alpha { 128 } else { 255 }]);
            assert_eq!(point(3, 3)[3], if alpha { 0 } else { 255 });
        }
        std::fs::write(&path, &bytes[..bytes.len() - 1]).unwrap();
        assert!(load(&path).is_err());
        assert!(thumbnail::load(&path, None, &stop).is_err());
        assert!(thumbnail::load_indexed(&path, revision, None, &stop).is_err());
        std::fs::write(&path, bytes).unwrap();
        assert_eq!(pixels(load(&path).unwrap(), (192, 128)), original);
    }
}

#[test]
fn jpeg_xl_input_limit_precedes_the_file_snapshot_and_decode() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("large.jxl");
    std::fs::write(&path, b"\xff\x0a").unwrap();
    std::fs::OpenOptions::new()
        .write(true)
        .open(&path)
        .unwrap()
        .set_len((8 << 20) + 1)
        .unwrap();
    assert_eq!(load(&path).unwrap_err(), Error::ImageLimit);
    let stop = iris_base::rt::CancelToken::new();
    assert!(matches!(
        iris_media::thumbnail::load(&path, None, &stop),
        Err(Error::ImageLimit)
    ));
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
    let mut enc = image_webp::WebPEncoder::new(&mut buf);
    enc.set_exif_metadata(
        b"II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0\x02\0\0\0\0\0\0\0".to_vec(),
    );
    enc.encode(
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
    assert!(update.state.still_image && update.state.paused && update.state.duration.is_none());
    assert_eq!(pixels(update, (2, 1))[..4], [12, 9, 233, 255]);
}

#[test]
fn rejects_a_large_snapshot_or_canvas_before_decoding_pixels() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("oversize.png");
    std::fs::write(&path, b"\x89PNG\r\n\x1a\n").unwrap();
    std::fs::OpenOptions::new()
        .write(true)
        .open(&path)
        .unwrap()
        .set_len(256 * 1024 * 1024 + 1)
        .unwrap();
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
    std::fs::write(
        &path,
        encode_png(16_384, 2, |_| {}, &[10, 30].repeat(16_384)),
    )
    .unwrap();
    let update = load(&path).unwrap();
    assert_eq!(update.full_size, Some((16_384, 2)));
    assert_eq!(pixels(update, (8192, 1)), [20, 20, 20, 255].repeat(8192));
    std::fs::write(&path, encode_png(8192, 1, |_| {}, &[7; 8192])).unwrap();
    assert_eq!(load(&path).unwrap().full_size, None);
}

#[test]
fn palette_transparency_and_high_bit_grayscale_have_the_right_stride() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sample.png");
    let indexed = encode_png(
        2,
        1,
        |e| {
            e.set_color(png::ColorType::Indexed);
            e.set_palette([14, 90, 255, 70, 3, 0].as_slice());
            e.set_trns([128, 255].as_slice());
        },
        &[0, 1],
    );
    std::fs::write(&path, indexed).unwrap();
    assert_eq!(
        pixels(load(&path).unwrap(), (2, 1)),
        [255, 90, 14, 128, 0, 3, 70, 255]
    );
    let gray16 = encode_png(
        2,
        1,
        |e| {
            e.set_color(png::ColorType::GrayscaleAlpha);
            e.set_depth(png::BitDepth::Sixteen);
        },
        &[0xab, 0, 0xdd, 0, 1, 2, 3, 4],
    );
    std::fs::write(&path, gray16).unwrap();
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
    let mut enc = image_webp::WebPEncoder::new(&mut buf);
    let mut params = image_webp::EncoderParams::default();
    params.use_lossy = true;
    enc.set_params(params);
    enc.encode(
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
    w: u32,
    h: u32,
    rgba: &[u8],
    orient: Option<u16>,
    icc: Option<&[u8]>,
) -> Vec<u8> {
    let mut cursor = std::io::Cursor::new(Vec::new());
    let mut encoder = tiff::encoder::TiffEncoder::new(&mut cursor).unwrap();
    let mut img = encoder
        .new_image::<tiff::encoder::colortype::RGBA8>(w, h)
        .unwrap();
    if let Some(o) = orient {
        img.encoder()
            .write_tag(tiff::tags::Tag::Orientation, o)
            .unwrap();
    }
    if let Some(p) = icc {
        img.encoder()
            .write_tag(tiff::tags::Tag::IccProfile, p)
            .unwrap();
    }
    img.write_data(rgba).unwrap();
    cursor.into_inner()
}

#[test]
fn tiff_decodes_rgba8_rgb16_orientation_icc_and_thumbnails_within_bounds() {
    let dir = tempfile::tempdir().unwrap();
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

    let stop = iris_base::rt::CancelToken::new();
    let tile = iris_media::thumbnail::load(&path, None, &stop)
        .unwrap()
        .unwrap();
    assert_eq!((tile.width, tile.height), (2, 1));
    assert_eq!(tile.bgra, bgra);
    assert_eq!(
        iris_media::thumbnail::reference(&path, &stop).unwrap().bgra,
        tile.bgra
    );

    let mut cursor = std::io::Cursor::new(Vec::new());
    tiff::encoder::TiffEncoder::new(&mut cursor)
        .unwrap()
        .with_compression(tiff::encoder::Compression::Lzw)
        .write_image::<tiff::encoder::colortype::RGB16>(
            2,
            1,
            &[0xaa00, 0xbb00, 0xcc00, 0x1100, 0x2200, 0x3300],
        )
        .unwrap();
    let rgb16 = dir.path().join("deflate16.tif");
    std::fs::write(&rgb16, cursor.into_inner()).unwrap();
    assert_eq!(
        pixels(load(&rgb16).unwrap(), (2, 1)),
        [0xcc, 0xbb, 0xaa, 255, 0x33, 0x22, 0x11, 255]
    );

    let bad_icc = dir.path().join("bad_icc.tif");
    std::fs::write(
        &bad_icc,
        encode_tiff_rgba8(1, 1, &[1, 2, 3, 255], None, Some(b"not-a-valid-icc")),
    )
    .unwrap();
    assert_eq!(load(&bad_icc).unwrap_err(), Error::ImageProfile);

    let corrupt = dir.path().join("corrupt.tif");
    std::fs::write(&corrupt, b"II*\0\x08\0\0\0\xff").unwrap();
    assert_eq!(load(&corrupt).unwrap_err(), Error::Open);
    assert_eq!(pixels(load(&path).unwrap(), (2, 1)), bgra);

    for (name, bytes) in [
        ("sample.jxl", b"\xff\x0a\x00".as_slice()),
        ("camera.cr2", b"II*\0\x10\0\0\0CR\x02\0".as_slice()),
        ("camera.nef", b"MM\0*\0\0\0\x08".as_slice()),
        ("camera.arw", b"II*\0\x08\0\0\0".as_slice()),
    ] {
        let p = dir.path().join(name);
        std::fs::write(&p, bytes).unwrap();
        assert_eq!(load(&p).unwrap_err(), Error::ImageUnsupported);
        assert!(matches!(
            iris_media::thumbnail::load(&p, None, &stop),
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
    let mut session = Session::default();
    let mut seen_ids = Vec::new();
    for idx in [0usize, 1, 2, 1, 0, 2, 0] {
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
        let c = files[idx].1;
        assert_eq!(
            pixels(update, (2, 1)),
            [c[2], c[1], c[0], c[3], c[6], c[5], c[4], c[7]]
        );
    }
}
