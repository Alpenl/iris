use super::*;
use iris_core::library::{ContentId, ContentRevision, ProfileId};
use std::path::PathBuf;

fn key(n: u64) -> MediaKey {
    MediaKey {
        profile: ProfileId(1),
        content: ContentId(n),
        revision: ContentRevision(3),
    }
}

fn root() -> PathBuf {
    if cfg!(windows) {
        PathBuf::from(r"C:\album")
    } else {
        PathBuf::from("/album")
    }
}

fn open(left: u64, keys: &[u64]) -> Option<Album> {
    let rows = keys
        .iter()
        .map(|&n| (key(n), root().join(format!("{n}.jpg"))));
    Album::new(&root(), key(left), rows)
}

#[test]
fn reject_implicit_siblings_and_ambiguous_rows() {
    for (left, keys) in [
        (1, vec![]),
        (1, vec![1]),
        (2, vec![1, 3]),
        (1, vec![1, 1, 2]),
    ] {
        assert!(open(left, &keys).is_none());
    }
    let foreign = MediaKey {
        profile: ProfileId(2),
        ..key(2)
    };
    for row in [
        (key(2), root().join("sub/b.jpg")),
        (key(2), root().join("../b.jpg")),
        (foreign, root().join("b.jpg")),
        (key(2), root().join("a.jpg")),
    ] {
        assert!(Album::new(&root(), key(1), [(key(1), root().join("a.jpg")), row]).is_none());
    }
}

#[test]
fn automatic_advance_requires_the_saved_revision_and_never_loops() {
    let mut album = open(3, &[1, 2, 3, 4]).unwrap();
    assert_eq!(album.left().media(), key(3));
    assert_eq!(
        album.keys().collect::<Vec<_>>(),
        [key(1), key(2), key(3), key(4)]
    );
    for n in [4, 1, 2] {
        let right = album.right();
        assert_eq!(right.media(), key(n));
        let newer = MediaKey {
            revision: ContentRevision(4),
            ..key(n)
        };
        assert_eq!(album.saved(&right, newer), None);
        assert_eq!(album.saved(&right, key(n)), Some(n != 2));
        assert_eq!(album.saved(&right, key(n)), None);
        assert_eq!(album.left().media(), key(3));
    }
    assert_eq!(album.right().media(), key(2));
    assert!(album.step(true));
    assert_eq!(album.right().media(), key(4));
}

#[test]
fn a_b_a_retires_results_and_linked_zoom_survives_navigation() {
    let mut album = open(1, &[1, 2, 3]).unwrap();
    let old = album.right();
    assert_eq!(album.zoom(), 1.0);
    for _ in 0..100 {
        album.magnify(true);
    }
    let enlarged = album.zoom();
    assert!(enlarged.is_finite() && enlarged > 1.);
    assert!(album.step(true));
    assert!(album.step(false));
    assert_eq!(album.right().media(), old.media());
    assert_eq!(album.saved(&old, key(2)), None);
    assert_eq!(album.zoom(), enlarged);
    for _ in 0..100 {
        album.magnify(false);
    }
    assert_eq!(album.zoom(), 1.);
    assert!(!open(1, &[1, 2]).unwrap().step(false));
}
