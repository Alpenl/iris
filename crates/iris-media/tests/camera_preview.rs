//! Synthetic classic TIFF trees. Only the isolated RGB JPEG and 16-bit
//! sensor bytes come from the repository's differently patterned DNG.
use iris_base::rt::CancelToken;
use iris_core::Session;
use iris_media::{Error, Frame, Playback, Update, thumbnail};
use std::{path::Path, sync::mpsc, time::Duration};

const DNG: &[u8] = include_bytes!("../../../tests/fixtures/preview/right.dng");

fn camera(make: &[u8], chain: bool, interchange: bool) -> Vec<u8> {
    let mut out = vec![0; 768];
    out[..8].copy_from_slice(b"II*\0\x10\0\0\0");
    if make == b"Canon\0" {
        out[8..16].copy_from_slice(b"CR\x02\0\0\x01\0\0");
    }
    out[720..726].copy_from_slice(b"\x08\0\x08\0\x08\0");
    out[732..732 + make.len()].copy_from_slice(make);
    out[752..760].copy_from_slice(b"\0\x01\0\0\0\x02\0\0");
    out.extend_from_slice(&[128; 6]); // ordinary thumbnail
    out.extend_from_slice(&DNG[5632..202240]);
    out.extend_from_slice(&DNG[202288..203419]);
    type Tag = (u16, u16, u32, u32);
    let mut directory = |offset, fields: &[Tag], next: u32| {
        let mut bytes = (fields.len() as u16).to_le_bytes().to_vec();
        for (tag, kind, count, value) in fields {
            bytes.extend_from_slice(&tag.to_le_bytes());
            bytes.extend_from_slice(&kind.to_le_bytes());
            bytes.extend_from_slice(&count.to_le_bytes());
            bytes.extend_from_slice(&value.to_le_bytes());
        }
        bytes.extend_from_slice(&next.to_le_bytes());
        out[offset..offset + bytes.len()].copy_from_slice(&bytes);
    };
    let mut fields = vec![
        (254, 4, 1, 1),
        (256, 4, 1, 2),
        (257, 4, 1, 1),
        (258, 3, 3, 720),
        (259, 3, 1, 1),
        (262, 3, 1, 2),
        (271, 2, make.len() as u32, 732),
        (273, 4, 1, 768),
        (274, 3, 1, 6),
        (277, 3, 1, 3),
        (278, 4, 1, 1),
        (279, 4, 1, 6),
    ];
    if !chain {
        fields.push((330, 4, 2, 752));
    }
    directory(16, &fields, if chain { 512 } else { 0 });
    directory(
        256,
        &[
            (254, 4, 1, 0),
            (256, 4, 1, 384),
            (257, 4, 1, 256),
            (258, 3, 1, 16),
            (259, 3, 1, 1),
            (262, 3, 1, 32803),
            (273, 4, 1, 774),
            (277, 3, 1, 1),
            (278, 4, 1, 256),
            (279, 4, 1, 196_608),
            (33421, 3, 2, 0x0002_0002),
            (33422, 1, 4, 0x0201_0100),
        ],
        0,
    );
    let mut fields = vec![
        (254, 4, 1, 1),
        (256, 4, 1, 192),
        (257, 4, 1, 128),
        (258, 3, 3, 720),
        (259, 3, 1, if interchange { 6 } else { 7 }),
        (262, 3, 1, 6),
    ];
    if interchange {
        fields.extend([(277, 3, 1, 3), (513, 4, 1, 197_382), (514, 4, 1, 1131)]);
    } else {
        fields.extend([
            (273, 4, 1, 197_382),
            (277, 3, 1, 3),
            (278, 4, 1, 128),
            (279, 4, 1, 1131),
        ]);
    }
    directory(512, &fields, if chain { 256 } else { 0 });
    out
}

fn load(path: &Path) -> Result<Update, Error> {
    let id = Session::default().begin().unwrap();
    let (tx, rx) = mpsc::sync_channel(1);
    let player = Playback::start(id, path.to_owned(), 0, move || {
        let _ = tx.try_send(());
    })
    .unwrap();
    rx.recv_timeout(Duration::from_secs(5)).unwrap();
    let result = player.take().unwrap();
    player.shutdown().unwrap();
    result
}

#[test]
fn classic_camera_previews_follow_orientation_without_exposing_sensor_as_an_original() {
    let dir = tempfile::tempdir().unwrap();
    let stop = CancelToken::new();
    for (name, bytes) in [
        ("photo.NEF", camera(b"NIKON CORPORATION\0", false, false)),
        ("photo.ArW", camera(b"SONY\0", false, true)),
        ("photo.cr2", camera(b"Canon\0", true, true)),
    ] {
        let path = dir.path().join(name);
        std::fs::write(&path, &bytes).unwrap();
        let update = load(&path).unwrap();
        let sensor = update.embedded_sensor.unwrap();
        assert_eq!(
            sensor.format.label(),
            name.rsplit('.').next().unwrap().to_ascii_uppercase()
        );
        assert_eq!(sensor.size, (256, 384));
        let Some(Frame::Bgra {
            width,
            height,
            bgra,
        }) = update.frame
        else {
            panic!("missing embedded JPEG");
        };
        assert_eq!((width, height), (128, 192));
        let sample = |x: usize, y: usize| &bgra[4 * (128 * y + x)..][..4];
        assert!(matches!(sample(32, 48), [0..=32, 0..=32, 220..=255, 255]));
        assert!(matches!(sample(96, 48), [220..=255, 0..=32, 0..=32, 255]));
        let tile = thumbnail::load(&path, None, &stop).unwrap().unwrap();
        assert_eq!(Some(tile.revision), update.still_revision);
        assert_eq!((tile.width, tile.height), (107, 160));
        assert!(
            path.extension()
                .and_then(thumbnail::still_extension)
                .is_none()
        );
        assert!(thumbnail::reference(&path, &stop).is_err());
        assert!(thumbnail::decode_bytes(&bytes, &stop).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
    }
}

#[test]
fn wrong_camera_or_ambiguous_ranges_never_publish_a_frame() {
    let dir = tempfile::tempdir().unwrap();
    let stop = CancelToken::new();
    let canon = camera(b"Canon\0", true, true);
    let change = |at: usize, value: u32| {
        let mut copy = canon.clone();
        copy[at..at + 4].copy_from_slice(&value.to_le_bytes());
        copy
    };
    // IFD fields start after the entry count. The value occupies bytes 8..12.
    let field = |ifd: usize, n: usize| ifd + 2 + n * 12 + 8;
    let mut make_from_bayer = change(field(16, 6), 774);
    make_from_bayer[774..780].copy_from_slice(b"Canon\0");
    for (name, bytes) in [
        ("renamed.tiff", canon.clone()),
        ("wrong-make.nef", camera(b"SONY\0", false, true)),
        ("wrong-container.arw", DNG.to_vec()),
        ("missing-signature.cr2", change(8, 0)),
        ("sensor-pointer.cr2", change(12, 512)),
        ("borrowed-make.cr2", make_from_bayer),
        ("cyclic.cr2", change(512 + 2 + 9 * 12, 16)),
        ("sensor-overlap.cr2", change(field(256, 6), 784)),
        ("sensor-short.cr2", change(field(256, 9), 2)),
        ("wrong-width.cr2", change(field(512, 1), 193)),
        ("truncated.cr2", change(field(512, 8), 1130)),
    ] {
        let path = dir.path().join(name);
        std::fs::write(&path, &bytes).unwrap();
        assert!(load(&path).is_err(), "{name}");
        assert!(thumbnail::load(&path, None, &stop).is_err(), "{name}");
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
    }
}

#[test]
fn a_broken_cr2_directory_chain_does_not_turn_the_thumbnail_into_a_tiff() {
    let mut bytes = camera(b"Canon\0", true, true);
    // Disconnect IFD0 from the rest of the chain. The CR2 header still
    // identifies the sensor directory independently of this pointer.
    let next = 16 + 2 + 12 * 12;
    bytes[next..next + 4].fill(0);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("disconnected.tiff");
    std::fs::write(&path, &bytes).unwrap();
    let stop = CancelToken::new();
    assert!(thumbnail::decode_bytes(&bytes, &stop).is_err());
    assert!(thumbnail::load(&path, None, &stop).is_err());
    assert!(matches!(load(&path), Err(Error::ImageUnsupported)));
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
}

#[test]
fn ordinary_tiff_pixels_before_the_first_directory_are_not_a_camera_header() {
    let mut bytes = camera(b"Canon\0", true, true);
    let next = 16 + 2 + 12 * 12;
    bytes[next..next + 4].fill(0);
    // TIFF permits its first strip immediately after the eight-byte header.
    // The six RGB bytes end where IFD0 starts, before a CR2 header could fit.
    bytes.copy_within(16..next + 4, 14);
    bytes[4..8].copy_from_slice(&14u32.to_le_bytes());
    bytes[8..14].copy_from_slice(b"CR\x02\0\x01\x02");
    let strip = 14 + 2 + 7 * 12 + 8;
    bytes[strip..strip + 4].copy_from_slice(&8u32.to_le_bytes());
    bytes.truncate(768);
    let (w, h, _) = thumbnail::decode_bytes(&bytes, &CancelToken::new()).unwrap();
    assert_eq!((w, h), (1, 2));
}

#[test]
fn a_single_reduced_tiff_with_no_secondary_directories_is_still_an_image() {
    let mut bytes = camera(b"Canon\0", true, true);
    bytes[8..16].fill(0);
    let next = 16 + 2 + 12 * 12;
    bytes[next..next + 4].fill(0);
    bytes.truncate(774);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("reduced.tiff");
    std::fs::write(&path, &bytes).unwrap();
    let update = load(&path).unwrap();
    assert!(update.embedded_sensor.is_none());
    assert!(matches!(
        update.frame,
        Some(Frame::Bgra {
            width: 1,
            height: 2,
            ..
        })
    ));
    let (w, h, _) = thumbnail::decode_bytes(&bytes, &CancelToken::new()).unwrap();
    assert_eq!((w, h), (1, 2));
}
