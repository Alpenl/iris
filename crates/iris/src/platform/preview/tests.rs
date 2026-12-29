use super::*;
use std::io::Cursor;
use std::path::PathBuf;

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/preview")
        .join(name)
        .canonicalize()
        .unwrap()
}

#[cfg(unix)]
#[test]
fn preview_links_keep_the_album_path_and_reject_a_replaced_source() {
    use iris_core::photo::transfer::LocalPhoto;
    use std::fs;
    use std::os::unix::fs::symlink;

    let dir = std::env::temp_dir().join(format!("iris-preview-links-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let live = AtomicBool::new(false);
    for (name, alias, size) in [
        ("right.dng", "portrait.DNG", (256, 384)),
        ("plain.jxl", "picture.JXL", (192, 128)),
    ] {
        let link = dir.join(alias);
        symlink(fixture(name), &link).unwrap();
        let version = FileVersion::read(&link).unwrap();
        assert!(LocalPhoto::capture(link.clone(), Some(&version)).is_err());
        let (_, info) = decode(&link, &version, &live).unwrap();
        assert_eq!(info.display(), size);
        assert!(thumbnail(&link, 48).is_some());
        fs::remove_file(&link).unwrap();
        if name == "plain.jxl" {
            symlink(fixture("alpha.jxl"), &link).unwrap();
            assert!(decode(&link, &version, &live).is_none());
            let alpha = FileVersion::read(&link).unwrap();
            let (image, _) = decode(&link, &alpha, &live).unwrap();
            assert_eq!(image.get_pixel(144, 96)[3], 0);
            fs::remove_file(&link).unwrap();

            // Matching bytes do not authorize the wrong decoder.
            let other = dir.join("other.dng");
            fs::copy(fixture(name), &other).unwrap();
            symlink("other.dng", &link).unwrap();
            let wrong = FileVersion::read(&link).unwrap();
            assert!(wrong.open_for_decode(&link).is_err());
            fs::remove_file(&link).unwrap();
            fs::remove_file(other).unwrap();
        }
    }
    fs::remove_dir(dir).unwrap();
}

#[test]
fn jpeg_xl_renders_real_quadrants_and_straight_alpha() {
    for (name, alpha) in [("plain.jxl", false), ("alpha.jxl", true)] {
        let path = fixture(name);
        let version = FileVersion::read(&path).unwrap();
        let (image, info) = decode(&path, &version, &AtomicBool::new(false)).unwrap();
        assert_eq!(info.stored, (192, 128));
        assert!(!info.embedded);
        assert_eq!(image.dimensions(), info.display());
        assert_eq!(image.get_pixel(48, 32).0, [245, 8, 14, 255]);
        assert_eq!(
            image.get_pixel(144, 32).0,
            [8, 248, 9, if alpha { 192 } else { 255 }]
        );
        assert_eq!(
            image.get_pixel(48, 96).0,
            [6, 11, 243, if alpha { 128 } else { 255 }]
        );
        assert_eq!(image.get_pixel(144, 96)[3], if alpha { 0 } else { 255 });
        let thumbnail = thumbnail(&path, 48).unwrap();
        let pixels = thumbnail.as_bytes(0).unwrap();
        assert_eq!(pixels.len(), 48 * 32 * 4);
        let i = 4 * (8 * 48 + 12);
        assert_eq!(pixels[i..i + 4], [14, 8, 245, 255]);
        assert!(decode(&path, &version, &AtomicBool::new(true)).is_none());
    }
}

#[test]
fn dng_uses_the_sensor_size_and_never_displays_the_first_ifd_as_the_photo() {
    let path = fixture("right.dng");
    let version = FileVersion::read(&path).unwrap();
    let (image, info) = decode(&path, &version, &AtomicBool::new(false)).unwrap();
    assert_eq!(info.stored, (384, 256));
    assert_eq!(info.display(), (256, 384));
    let (w, h) = image.dimensions();
    let [r, _, b, _] = image.get_pixel(w / 4, h / 4).0;
    #[cfg(windows)]
    assert!(info.embedded);
    if info.embedded {
        assert_eq!((w, h), (128, 192));
        assert!(r > 220 && b < 40);
    } else {
        assert_eq!((w, h), (256, 384));
        assert!(b > 180 && b > r.saturating_add(45));
    }
    let thumb = thumbnail(&path, 48).unwrap();
    let bgra = thumb.as_bytes(0).unwrap();
    assert_eq!(bgra.len(), 32 * 48 * 4);
    let i = 4 * (12 * 32 + 8);
    assert!(bgra[i].abs_diff(b) <= 8 && bgra[i + 2].abs_diff(r) <= 8);
}

#[test]
fn embedded_jpeg_is_strictly_bounded_and_applies_the_sensor_orientation_once() {
    let bytes = std::fs::read(fixture("right.dng")).unwrap();
    let sensor = raw::inspect(Cursor::new(&bytes), "dng").unwrap();
    let jpeg = sensor.jpeg.unwrap();
    assert_eq!(jpeg.declared, Some((192, 128)));
    let range = jpeg.offset as usize..(jpeg.offset + jpeg.bytes) as usize;
    let data = &bytes[range];
    let info = PreviewInfo {
        stored: sensor.size,
        orientation: sensor.orientation,
        embedded: true,
    };
    let image = embedded_jpeg(data, jpeg.declared, info).unwrap();
    assert_eq!(image.dimensions(), (128, 192));
    assert!(image.get_pixel(32, 48)[0] > 220);
    assert!(image.get_pixel(96, 48)[2] > 220);
    assert!(image.get_pixel(32, 144)[1] > 220);
    assert!(embedded_jpeg(data, Some((96, 64)), info).is_none());
    assert!(embedded_jpeg(&data[..data.len() - 1], jpeg.declared, info).is_none());
    assert!(embedded_jpeg(&data[1..], jpeg.declared, info).is_none());
    assert!(
        embedded_jpeg(
            data,
            None,
            PreviewInfo {
                stored: (192, 512),
                ..info
            }
        )
        .is_none()
    );
}

// Locate a field in the fixture's little-endian TIFF without using the parser
// being tested. This lets a test mutate one offset or count at a time.
fn value(data: &[u8], ifd: usize, tag: u16) -> usize {
    let count = usize::from(u16::from_le_bytes(data[ifd..ifd + 2].try_into().unwrap()));
    (0..count)
        .map(|n| ifd + 2 + n * 12)
        .find(|&pos| data[pos..pos + 2] == tag.to_le_bytes())
        .unwrap()
        + 8
}

fn offset(data: &[u8], pos: usize) -> usize {
    u32::from_le_bytes(data[pos..pos + 4].try_into().unwrap()) as usize
}

#[test]
fn rejects_a_wrong_camera_signature_cycles_out_of_file_tags_and_false_sensor_sizes() {
    let data = std::fs::read(fixture("right.dng")).unwrap();
    for wrong in ["cr2", "arw", "nef", "tiff"] {
        assert!(raw::inspect(Cursor::new(&data), wrong).is_none());
    }
    let pointers = offset(&data, value(&data, 8, 330));
    let sensor = offset(&data, pointers);
    let preview = offset(&data, pointers + 4);
    for (pos, replacement) in [
        (0, 0u32),
        (4, u32::MAX),
        (pointers, 8),
        (pointers + 4, sensor as u32),
        (value(&data, 8, 50706), 0),
        (value(&data, 8, 274), 9),
        (value(&data, 8, 330), u32::MAX),
        (value(&data, sensor, 256), 16_385),
        (value(&data, sensor, 279), 8),
        (value(&data, preview, 273), u32::MAX),
        (value(&data, preview, 279), u32::MAX),
    ] {
        let mut corrupt = data.clone();
        corrupt[pos..pos + 4].copy_from_slice(&replacement.to_le_bytes());
        assert!(
            raw::inspect(Cursor::new(corrupt), "dng").is_none(),
            "offset {pos}"
        );
    }
    let mut overlap = data;
    let dest = value(&overlap, preview, 273);
    let src = value(&overlap, sensor, 273);
    overlap.copy_within(src..src + 4, dest);
    assert!(
        raw::inspect(Cursor::new(&overlap), "dng")
            .unwrap()
            .jpeg
            .is_none()
    );
}

#[cfg(target_os = "macos")]
#[test]
fn an_equal_sized_alternate_ifd_prevents_ambiguous_imageio_sensor_output() {
    let mut data = std::fs::read(fixture("right.dng")).unwrap();
    let pointers = offset(&data, value(&data, 8, 330));
    let sensor = offset(&data, pointers);
    assert!(raw::inspect(Cursor::new(&data), "dng").unwrap().direct);
    // Describe a smaller single strip whose geometry exactly matches the JPEG.
    for (tag, n) in [(256, 192u32), (257, 128), (278, 128), (279, 192 * 128 * 2)] {
        let pos = value(&data, sensor, tag);
        data[pos..pos + 4].copy_from_slice(&n.to_le_bytes());
    }
    let result = raw::inspect(Cursor::new(&data), "dng").unwrap();
    assert!(!result.direct);
    assert_eq!(result.jpeg.unwrap().declared, Some(result.size));
}
