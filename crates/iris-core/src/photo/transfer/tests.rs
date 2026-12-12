use std::fs;

use super::*;
use crate::test_util::TestDir;

fn add(dir: &Path, name: &str, bytes: &[u8]) -> PathBuf {
    let path = dir.join(name);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    File::create_new(&path).unwrap().write_all(bytes).unwrap();
    path
}

fn entries(dir: &Path) -> Vec<PathBuf> {
    let mut paths = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect::<Vec<_>>();
    paths.sort();
    paths
}

#[test]
fn photo_export_preserves_existing_files_unicode_and_each_original() {
    let dir = TestDir::new("transfer-names");
    let first = add(&dir, "一/镜头 café.🪴.jpg", b"A");
    let other = add(&dir, "二/镜头 café.🪴.jpg", b"B");
    let existing = add(&dir, "输出/镜头 café.🪴.jpg", b"never overwrite");
    let folder = existing.parent().unwrap();
    let cancel = AtomicBool::new(false);
    let paths = vec![first.clone(), other.clone(), dir.join("missing.png")];
    let snapshot = Selection::capture(paths, None, &cancel).unwrap();
    assert_eq!(snapshot.count(), 2);
    assert_eq!(
        snapshot.copy_into(folder, &cancel),
        CopyReport {
            copied: 2,
            renamed: 2,
            failed: 1
        }
    );
    assert_eq!(fs::read(folder.join("镜头 café.🪴 (2).jpg")).unwrap(), b"A");
    assert_eq!(fs::read(folder.join("镜头 café.🪴 (3).jpg")).unwrap(), b"B");
    assert_eq!(fs::read(&existing).unwrap(), b"never overwrite");
    assert_eq!(fs::read(&first).unwrap(), b"A");
    assert_eq!(fs::read(&other).unwrap(), b"B");
    assert_eq!(entries(folder).len(), 3);
}

#[test]
fn photo_export_rejects_replacements_before_and_after_the_folder_prompt() {
    let dir = TestDir::new("transfer-replaced");
    let visible = add(&dir, "a.png", b"A");
    let chosen = add(&dir, "b.png", b"B");
    let stable = add(&dir, "c.png", b"C");
    let before = FileVersion::read(&visible).unwrap();
    fs::rename(&visible, dir.join("old-a.png")).unwrap();
    add(&dir, "a.png", b"X");
    assert!(LocalPhoto::capture(visible.clone(), Some(&before)).is_err());
    let cancel = AtomicBool::new(false);
    let snapshot = Selection::capture(
        vec![visible.clone(), chosen.clone(), stable.clone()],
        Some((visible, before)),
        &cancel,
    )
    .unwrap();
    fs::rename(&chosen, dir.join("old-b.png")).unwrap();
    add(&dir, "b.png", b"Y");
    let out = dir.join("out");
    fs::create_dir(&out).unwrap();
    assert_eq!(
        snapshot.copy_into(&out, &cancel),
        CopyReport {
            copied: 1,
            renamed: 0,
            failed: 2
        }
    );
    assert_eq!(entries(&out), [out.join("c.png")]);
    assert_eq!(fs::read(stable).unwrap(), b"C");
}

#[test]
fn photo_export_two_writers_and_screenshot_never_clobber_the_source() {
    let dir = TestDir::new("transfer-race");
    let src = add(&dir, "img.png", b"original");
    let image = LocalPhoto::capture(src.clone(), None).unwrap();
    let cancel = AtomicBool::new(false);
    let barrier = std::sync::Barrier::new(2);
    std::thread::scope(|scope| {
        let (barrier, image, src, cancel) = (&barrier, &image, &src, &cancel);
        for bytes in [b"first".as_slice(), b"second"] {
            scope.spawn(move || {
                barrier.wait();
                image.save_screenshot(src, bytes, cancel).unwrap();
            });
        }
    });
    let mut copies = [
        fs::read(dir.join("img (2).png")).unwrap(),
        fs::read(dir.join("img (3).png")).unwrap(),
    ];
    copies.sort();
    assert_eq!(copies, [b"first".as_slice(), b"second"]);
    assert_eq!(fs::read(src).unwrap(), b"original");
    assert_eq!(entries(&dir).len(), 3);
}

#[test]
fn photo_export_cancel_short_read_and_source_change_leave_no_partial_files() {
    let dir = TestDir::new("transfer-abort");
    let src = add(&dir, "a.png", b"src");
    let image = LocalPhoto::capture(src.clone(), None).unwrap();
    let mut output = Destination::open(&dir).unwrap();
    let cancel = AtomicBool::new(false);
    let name = OsStr::new("out.png");
    let result = output.publish(&image, name, 20, &mut b"short".as_slice(), &cancel);
    assert_eq!(result.unwrap_err().kind(), io::ErrorKind::UnexpectedEof);
    struct WhileReading<F>(F);
    impl<F: FnMut()> Read for WhileReading<F> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            (self.0)();
            buf[0] = 1;
            Ok(1)
        }
    }
    let mut abort = WhileReading(|| cancel.store(true, Ordering::Release));
    assert!(
        output
            .publish(&image, name, 10, &mut abort, &cancel)
            .is_err()
    );
    assert!(Selection::capture(vec![src.clone()], None, &cancel).is_err());
    assert_eq!(entries(&dir), std::slice::from_ref(&src));
    cancel.store(false, Ordering::Release);
    let mut replace = WhileReading(|| {
        fs::rename(&src, dir.join("old.png")).unwrap();
        add(&dir, "a.png", b"replacement");
    });
    assert!(
        output
            .publish(&image, name, 1, &mut replace, &cancel)
            .is_err()
    );
    assert_eq!(entries(&dir), [src.clone(), dir.join("old.png")]);
    assert_eq!(fs::read(src).unwrap(), b"replacement");
}

#[cfg(unix)]
#[test]
fn photo_export_rejects_source_links_and_never_follows_a_dangling_destination() {
    use std::os::unix::fs::symlink;
    let dir = TestDir::new("transfer-links");
    let src = add(&dir, "a.jpg", b"src");
    let alias = dir.join("alias.jpg");
    symlink(&src, &alias).unwrap();
    assert!(LocalPhoto::capture(alias, None).is_err());
    let out = dir.join("out");
    fs::create_dir(&out).unwrap();
    symlink(dir.join("missing"), out.join("a.jpg")).unwrap();
    let cancel = AtomicBool::new(false);
    let snapshot = Selection::capture(vec![src], None, &cancel).unwrap();
    assert_eq!(
        snapshot.copy_into(&out, &cancel),
        CopyReport {
            copied: 1,
            renamed: 1,
            failed: 0
        }
    );
    assert_eq!(fs::read(out.join("a (2).jpg")).unwrap(), b"src");
    assert!(out.join("a.jpg").is_symlink());
    assert!(!dir.join("missing").exists());
}
