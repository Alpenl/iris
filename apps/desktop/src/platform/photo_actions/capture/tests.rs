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
