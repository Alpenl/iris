//! Exercise only injected system responses. These tests must never touch
//! the real pasteboard, wallpaper, Trash or Recycle Bin.
use super::{Photo, png};
use iris_base::{
    fs_util::{FileStamp, new_file::NewFile},
    rt::CancelToken,
};
use std::{
    fs,
    path::{Path, PathBuf},
};

fn sample(dir: &Path) -> (PathBuf, Photo) {
    let path = dir.canonicalize().unwrap().join("local.pNg");
    fs::write(&path, b"sample bytes").unwrap();
    let revision = FileStamp::read(&path).unwrap().unwrap();
    (path.clone(), Photo::decoded(&path, revision).unwrap())
}

#[test]
fn system_denial_never_falls_back_or_invalidates_the_photo() {
    let folder = tempfile::tempdir().unwrap();
    let (path, photo) = sample(folder.path());
    let cancel = CancelToken::new();
    let mut calls = 0;
    assert!(!photo.apply(&cancel, |_, _| {
        calls += 1;
        false
    }));
    assert_eq!(calls, 1);
    assert_eq!(fs::read(path).unwrap(), b"sample bytes");
    assert!(photo.verify(&cancel).is_ok());
    cancel.cancel();
    assert!(!photo.apply(&cancel, |_, _| panic!("revoked request reached system")));
}

#[test]
fn recycle_worker_is_bounded_and_revoked_before_system_handoff() {
    use iris_base::rt::{ThreadRole, live_threads, spawn_thread};
    let folder = tempfile::tempdir().unwrap();
    let (path, photo) = sample(folder.path());
    let cancel = CancelToken::new();
    let pending = cancel.clone();
    let role = ThreadRole::PhotoRecycle;
    let (send, receive) = std::sync::mpsc::channel();
    let worker = spawn_thread(role, move || {
        receive
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap();
        photo.apply(&pending, |_, _| panic!("stale worker reached system"))
    })
    .unwrap();
    assert_eq!(live_threads(role), 1);
    let second = spawn_thread(role, || {});
    cancel.cancel();
    send.send(()).unwrap();
    assert!(!worker.join().unwrap());
    assert_eq!(second.unwrap_err().kind(), std::io::ErrorKind::WouldBlock);
    assert_eq!(live_threads(role), 0);
    assert_eq!(fs::read(path).unwrap(), b"sample bytes");
}

#[test]
fn web_uris_missing_files_and_same_size_replacements_are_never_actionable() {
    let folder = tempfile::tempdir().unwrap();
    let (path, photo) = sample(folder.path());
    let cancel = CancelToken::new();
    for path in [
        "https://example.invalid/a.png",
        "//host/share.jpg",
        "relative.png",
    ] {
        assert!(Photo::decoded(Path::new(path), photo.revision()).is_none());
    }
    assert!(Photo::decoded(&path.with_extension("mov"), photo.revision()).is_none());
    // Joining a verbatim Windows path removes ".." before the decoder sees it.
    // Build the original OS string and prove the input still has a parent component.
    let mut raw = path.clone().into_os_string();
    let separator = std::path::MAIN_SEPARATOR_STR;
    raw.push(separator);
    raw.push("..");
    raw.push(separator);
    raw.push("other.png");
    let traversal = PathBuf::from(raw);
    assert!(
        traversal
            .components()
            .any(|p| p == std::path::Component::ParentDir)
    );
    assert!(Photo::decoded(&traversal, photo.revision()).is_none());
    fs::rename(&path, path.with_extension("old")).unwrap();
    assert!(!photo.apply(&cancel, |_, _| panic!("missing photo")));
    fs::write(&path, b"new contents").unwrap();
    assert_eq!(fs::metadata(&path).unwrap().len(), photo.revision().len());
    assert!(!photo.apply(&cancel, |_, _| panic!("file replaced")));
    assert_eq!(fs::read(path).unwrap(), b"new contents");
}

#[cfg(unix)]
#[test]
fn a_linked_parent_does_not_grant_access_even_to_the_identical_file() {
    use std::os::unix::fs::symlink;
    let folder = tempfile::tempdir().unwrap();
    let parent = folder.path().canonicalize().unwrap().join("granted");
    let moved = parent.with_file_name("moved");
    fs::create_dir(&parent).unwrap();
    let (_, photo) = sample(&parent);
    fs::rename(&parent, &moved).unwrap();
    symlink(&moved, &parent).unwrap();
    assert!(!photo.apply(&CancelToken::new(), |_, _| panic!("linked parent")));
}

#[test]
fn png_pixels_are_separate_from_original_bytes_and_neither_overwrites() {
    let folder = tempfile::tempdir().unwrap();
    let (path, photo) = sample(folder.path());
    let cancel = CancelToken::new();
    let copy = path.with_file_name("Iris-original.png");
    let rendered = path.with_file_name("Iris.png");
    let encoded = png(&photo, 1, 1, &[0, 1, 243, 120], &cancel).unwrap();
    photo
        .save_pixels(NewFile::selected(&rendered).unwrap(), &encoded, &cancel)
        .unwrap();
    photo
        .save_original(NewFile::selected(&copy).unwrap(), &cancel)
        .unwrap();
    assert_eq!(fs::read(&copy).unwrap(), fs::read(&path).unwrap());
    let saved = fs::read(&rendered).unwrap();
    assert_eq!(saved, encoded);
    assert_eq!(
        image::load_from_memory(&saved).unwrap().to_rgba8().as_raw(),
        &[243, 1, 0, 120]
    );
    assert!(NewFile::selected(&rendered).is_err());
    assert!(NewFile::selected(&path).is_err());
    let conflict = path.with_file_name("conflict.png");
    let selected = NewFile::selected(&conflict).unwrap();
    fs::write(&conflict, b"occupied").unwrap();
    assert!(photo.save_original(selected, &cancel).is_err());
    assert_eq!(fs::read(conflict).unwrap(), b"occupied");
    let aborted = path.with_file_name("aborted.png");
    let selected = NewFile::selected(&aborted).unwrap();
    cancel.cancel();
    assert!(photo.save_pixels(selected, &encoded, &cancel).is_err());
    assert!(!aborted.exists());
    assert_eq!(fs::read(path).unwrap(), b"sample bytes");
}
