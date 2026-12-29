use super::*;
use std::{cell::Cell, fs};

// SHA-256 of the three ASCII bytes "abc".
const DIGEST: [u8; 32] = [
    0xba, 0x78, 0x16, 0xbf, 0x8f, 0x01, 0xcf, 0xea, 0x41, 0x41, 0x40, 0xde, 0x5d, 0xae, 0x22, 0x23,
    0xb0, 0x03, 0x61, 0xa3, 0x96, 0x17, 0x7a, 0x9c, 0xb4, 0x10, 0xff, 0x61, 0xf2, 0x00, 0x15, 0xad,
];

fn example(folder: &Path) -> (NewFile, Output) {
    let source = folder.join("photo.jpg");
    fs::write(&source, b"abc").unwrap();
    fs::write(folder.join("photo (2).jpg"), b"prior").unwrap();
    let mut anchor = None;
    let name = target(
        &mut Names::default(),
        &mut anchor,
        folder,
        "photo.jpg",
        || true,
    )
    .unwrap();
    let stamp = FileStamp::read(&source).unwrap().unwrap();
    assert_eq!(name, "photo (3).jpg");
    assert_eq!(folder.read_dir().unwrap().count(), 2);
    (
        anchor.unwrap(),
        Output {
            source,
            stamp,
            digest: DIGEST,
            name,
        },
    )
}

#[test]
fn same_directory_and_two_collisions_leave_all_originals_intact() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().canonicalize().unwrap();
    let (anchor, row) = example(&folder);
    copy_one(&anchor, &row, || true).unwrap();
    assert!(copy_one(&anchor, &row, || true).is_err());
    assert_eq!(fs::read(folder.join("photo (3).jpg")).unwrap(), b"abc");
    assert_eq!(fs::read(folder.join("photo (2).jpg")).unwrap(), b"prior");
    assert_eq!(fs::read(&row.source).unwrap(), b"abc");
    assert_eq!(folder.read_dir().unwrap().count(), 3);
}

#[test]
fn replacement_revocation_and_a_late_collision_never_publish_or_rename() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().canonicalize().unwrap();
    let (anchor, mut row) = example(&folder);
    let allow = Cell::new(true);
    assert!(copy_one(&anchor, &row, || allow.replace(false)).is_err());
    row.digest = [7; 32];
    assert!(copy_one(&anchor, &row, || true).is_err());
    row.digest = DIGEST;
    fs::write(&row.source, b"replacement").unwrap();
    assert!(copy_one(&anchor, &row, || true).is_err());
    assert_eq!(folder.read_dir().unwrap().count(), 2);
    fs::write(&row.source, b"abc").unwrap();
    row.stamp = FileStamp::read(&row.source).unwrap().unwrap();
    fs::write(folder.join(&row.name), b"other").unwrap();
    assert!(copy_one(&anchor, &row, || true).is_err());
    assert_eq!(fs::read(folder.join(&row.name)).unwrap(), b"other");
    assert_eq!(folder.read_dir().unwrap().count(), 3);
}
