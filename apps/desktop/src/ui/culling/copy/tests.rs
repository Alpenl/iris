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

#[test]
fn conflicts_recheck_only_the_remainder_even_across_a_second_collision() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let folder = root.join("copies");
    fs::create_dir(&folder).unwrap();
    let mut anchor = None;
    let mut names = Names::default();
    let files = ["a.jpg", "b.jpg", "c.jpg"].map(|leaf| {
        let source = root.join(leaf);
        fs::write(&source, b"abc").unwrap();
        let stamp = FileStamp::read(&source).unwrap().unwrap();
        let name = target(&mut names, &mut anchor, &folder, leaf, || true).unwrap();
        Output {
            source,
            stamp,
            name,
            digest: DIGEST,
        }
    });
    let mut batch = Batch {
        anchor: anchor.unwrap(),
        folder: folder.clone(),
        files: files.into(),
        completed: 0,
        renamed: 0,
        bytes: 9,
    };
    fs::write(folder.join("b.jpg"), b"late").unwrap();
    assert_eq!(
        batch.publish(|| true).unwrap_err().kind(),
        io::ErrorKind::AlreadyExists
    );
    assert_eq!(batch.completed, 1);
    batch = batch.replan(|| true).unwrap();
    assert_eq!(batch.pending().len(), 2);
    assert_eq!(batch.pending()[0].name, "b (2).jpg");
    assert_eq!((batch.bytes, batch.renamed), (6, 1));
    assert_eq!(folder.read_dir().unwrap().count(), 2);

    fs::write(folder.join("c.jpg"), b"again").unwrap();
    assert_eq!(
        batch.publish(|| true).unwrap_err().kind(),
        io::ErrorKind::AlreadyExists
    );
    assert_eq!(batch.completed, 2);
    batch = batch.replan(|| true).unwrap();
    assert_eq!(batch.pending().len(), 1);
    assert_eq!(batch.pending()[0].name, "c (2).jpg");
    assert_eq!((batch.bytes, batch.renamed), (3, 1));
    assert!(!folder.join("c (2).jpg").exists());
    batch.publish(|| true).unwrap();
    assert_eq!(batch.completed, 3);
    assert_eq!(folder.read_dir().unwrap().count(), 5);
    assert!(!folder.join("a (2).jpg").exists());
    for leaf in ["a.jpg", "b (2).jpg", "c (2).jpg"] {
        assert_eq!(fs::read(folder.join(leaf)).unwrap(), b"abc");
    }
    for leaf in ["a.jpg", "b.jpg", "c.jpg"] {
        assert_eq!(fs::read(root.join(leaf)).unwrap(), b"abc");
    }
    assert_eq!(fs::read(folder.join("b.jpg")).unwrap(), b"late");
    assert_eq!(fs::read(folder.join("c.jpg")).unwrap(), b"again");
}

#[test]
fn retry_neither_retargets_a_replaced_source_nor_accepts_a_substituted_directory() {
    for (replace_source, replace_folder, active) in [
        (true, false, true),
        #[cfg(unix)]
        (false, true, true),
        (false, false, false),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let folder = root.join("copies");
        fs::create_dir(&folder).unwrap();
        let source = root.join("photo.jpg");
        fs::write(&source, b"abc").unwrap();
        let stamp = FileStamp::read(&source).unwrap().unwrap();
        let target = folder.join("photo.jpg");
        let mut batch = Batch {
            anchor: NewFile::selected_for_batch(&target).unwrap(),
            folder: folder.clone(),
            files: vec![Output {
                source: source.clone(),
                stamp,
                digest: DIGEST,
                name: "photo.jpg".into(),
            }],
            completed: 0,
            renamed: 0,
            bytes: 3,
        };
        fs::write(&target, b"occupied").unwrap();
        assert_eq!(
            batch.publish(|| true).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        if replace_source {
            fs::rename(&source, root.join("old.jpg")).unwrap();
            fs::write(&source, b"abc").unwrap();
        }
        #[cfg(windows)]
        assert!(fs::rename(&folder, root.join("previous")).is_err());
        if replace_folder {
            fs::rename(&folder, root.join("previous")).unwrap();
            fs::create_dir(&folder).unwrap();
        }
        assert!(batch.replan(|| active).is_err());
        let original = if replace_folder {
            root.join("previous/photo.jpg")
        } else {
            target
        };
        assert_eq!(fs::read(original).unwrap(), b"occupied");
        assert_eq!(fs::read(source).unwrap(), b"abc");
        assert!(!folder.join("photo (2).jpg").exists());
    }
}
