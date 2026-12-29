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

fn planned_batch(root: &Path) -> Batch {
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
    Batch {
        anchor: anchor.unwrap(),
        folder,
        files: files.into(),
        completed: 0,
        renamed: 0,
        bytes: 9,
    }
}

#[test]
fn conflicts_recheck_only_the_remainder_even_across_a_second_collision() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let mut batch = planned_batch(&root);
    let folder = batch.folder.clone();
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

#[test]
fn a_late_directory_keeps_the_remaining_review_and_its_own_contents() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let mut batch = planned_batch(&root);
    let folder = batch.folder.clone();
    let occupant = folder.join("b.jpg");
    fs::create_dir(&occupant).unwrap();
    fs::write(occupant.join("prior"), b"keep").unwrap();

    let failure = batch.publish(|| true).unwrap_err();
    assert_eq!(batch.completed, 1);
    let status = batch.retry_status(failure.kind(), || true).unwrap();
    for hint in ["已复制 1 张", "b.jpg", "按 R", "剩余 2 张"] {
        assert!(status.contains(hint), "{status}");
    }
    assert!(batch.retry_status(failure.kind(), || false).is_none());
    batch = batch.replan(|| true).unwrap();
    assert_eq!(batch.pending()[0].name, "b (2).jpg");
    assert_eq!(batch.pending()[1].name, "c.jpg");
    assert_eq!(folder.read_dir().unwrap().count(), 2);
    assert!(!folder.join("b (2).jpg").exists());
    batch.publish(|| true).unwrap();
    assert_eq!(batch.completed, 3);
    assert_eq!(folder.read_dir().unwrap().count(), 4);
    assert_eq!(fs::read(occupant.join("prior")).unwrap(), b"keep");
    for name in ["a.jpg", "b (2).jpg", "c.jpg"] {
        assert_eq!(fs::read(folder.join(name)).unwrap(), b"abc");
    }
    assert!(!folder.join("a (2).jpg").exists());
}

#[cfg(unix)]
#[test]
fn a_late_dangling_link_is_an_occupied_leaf_and_never_a_destination() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let mut batch = planned_batch(&root);
    let link = batch.folder.join("b.jpg");
    let missing = root.join("missing");
    std::os::unix::fs::symlink(&missing, &link).unwrap();
    let failure = batch.publish(|| true).unwrap_err();
    assert!(batch.retry_status(failure.kind(), || true).is_some());
    let mut retry = batch.replan(|| true).unwrap();
    assert_eq!(retry.pending()[0].name, "b (2).jpg");
    retry.publish(|| true).unwrap();
    assert_eq!(fs::read_link(link).unwrap(), missing);
    assert!(!missing.exists());
    assert_eq!(fs::read(retry.folder.join("b (2).jpg")).unwrap(), b"abc");
}

#[test]
fn storage_retry_does_not_revive_cancelled_changed_or_unrelated_failures() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let batch = planned_batch(&root);
    // Query the existing space guard without reserving or writing any bytes.
    let full = batch.anchor.check_space(u64::MAX).unwrap_err().kind();
    assert_eq!(full, io::ErrorKind::StorageFull);
    for kind in [full, io::ErrorKind::QuotaExceeded] {
        let status = batch.retry_status(kind, || true).unwrap();
        for hint in ["空间", "a.jpg", "按 R", "剩余 3 张"] {
            assert!(status.contains(hint), "{status}");
        }
        assert!(batch.retry_status(kind, || false).is_none());
    }
    for kind in [
        io::ErrorKind::InvalidInput,
        io::ErrorKind::IsADirectory,
        io::ErrorKind::Interrupted,
        io::ErrorKind::InvalidData,
        io::ErrorKind::PermissionDenied,
    ] {
        assert!(batch.retry_status(kind, || true).is_none());
    }
    fs::rename(root.join("a.jpg"), root.join("before.jpg")).unwrap();
    fs::write(root.join("a.jpg"), b"abc").unwrap();
    assert!(batch.retry_status(full, || true).is_none());
    assert_eq!(batch.folder.read_dir().unwrap().count(), 0);
}

#[test]
fn result_is_a_snapshot_of_the_verified_prefix_without_a_new_folder_read() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let mut batch = planned_batch(&root);
    fs::write(batch.folder.join("b.jpg"), b"occupied").unwrap();
    assert!(batch.publish(|| true).is_err());
    let partial = batch.receipt();
    assert_eq!(
        partial.names(false).collect::<Vec<_>>(),
        ["已复制 · a.jpg", "在此停止 · b.jpg", "未开始 · c.jpg",]
    );
    assert!(partial.summary(false).contains("1 / 3"));
    assert!(
        partial
            .summary(false)
            .contains(batch.folder.to_str().unwrap())
    );

    let mut retry = batch.replan(|| true).unwrap();
    retry.publish(|| true).unwrap();
    let done = retry.receipt();
    let folder = retry.folder.clone();
    drop(retry);
    fs::rename(&folder, root.join("moved")).unwrap();
    assert_eq!(
        done.names(true).collect::<Vec<_>>(),
        [
            "Copied · a.jpg",
            "Copied · b.jpg → b (2).jpg",
            "Copied · c.jpg",
        ]
    );
    assert!(done.summary(true).contains("3 / 3"));
    assert_eq!(partial.names(true).nth(1).unwrap(), "Stopped here · b.jpg");
    assert!(!folder.exists());
    assert_eq!(fs::read(root.join("moved/b.jpg")).unwrap(), b"occupied");
}
