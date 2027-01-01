use super::*;

fn file(name: &str, inode: u64, digest: u8) -> LocalFile {
    LocalFile {
        path: Path::new("media").join(name),
        object: Some((1, inode)),
        digest: [digest; 32],
        captured: None,
    }
}

fn catalog() -> Library {
    Library::restore(ProfileId(7), []).unwrap()
}

#[test]
fn rename_replacement_and_drive_loss_never_reassign_user_work() {
    let mut library = catalog();
    let dir = Path::new("media");
    library.rescan(dir, vec![file("old", 9, 42)]).unwrap();
    let key = library.entries().next().unwrap().key;
    library.mark(key, Mark::Favorite(true)).unwrap();
    library.mark(key, Mark::Bookmarked(true)).unwrap();
    // A same-length replacement takes the former name before the rename
    // is discovered. Listing order must not move the marks to this clip.
    library
        .rescan(dir, vec![file("old", 10, 43), file("moved", 9, 42)])
        .unwrap();
    let original = library.get(key).unwrap();
    assert!(original.favorite && original.bookmarked && original.available);
    assert_eq!(original.title, "moved");
    let replacement = library.entries().find(|e| e.title == "old").unwrap();
    assert_ne!(replacement.key.content, key.content);
    assert!(!replacement.favorite && !replacement.bookmarked);
    library.rescan(dir, vec![]).unwrap();
    assert!(!library.get(key).unwrap().available);
    library.rescan(dir, vec![file("moved", 9, 42)]).unwrap();
    assert!(library.get(key).unwrap().favorite);
    assert_eq!(library.entries().count(), 2);
}

#[test]
fn same_bytes_are_not_ownership_and_a_reused_file_number_is_not_a_revision() {
    let mut library = catalog();
    let dir = Path::new("media");
    library.rescan(dir, vec![file("a", 9, 42)]).unwrap();
    let key = library.entries().next().unwrap().key;
    library
        .rescan(dir, vec![file("a", 9, 99), file("b", 10, 42)])
        .unwrap();
    assert_eq!(library.entries().count(), 3);
    assert!(!library.get(key).unwrap().available);
    assert_eq!(
        library.relink(key, file("a", 9, 99)),
        Err(LibraryError::Mismatch)
    );
    assert_eq!(
        library.relink(key, file("b", 10, 42)),
        Err(LibraryError::Occupied)
    );
    library.relink(key, file("c", 11, 42)).unwrap();
    assert_eq!(library.get(key).unwrap().title, "c");
    assert_eq!(
        library.relink(key, file("d", 11, 42)),
        Err(LibraryError::NotMissing)
    );
}

#[test]
fn remote_title_ignores_renditions_but_not_account_source_profile_or_cut() {
    let mut library = catalog();
    let original = ResourceId {
        profile: 7,
        account: 3,
        source: 4,
        object: 5,
        revision: 6,
        representation: 20,
    };
    let key = library.observe_remote(original, "Film".into()).unwrap();
    library.mark(key, Mark::Favorite(true)).unwrap();
    let second = ResourceId {
        representation: 90,
        ..original
    };
    assert_eq!(library.observe_remote(second, "Movie".into()).unwrap(), key);
    assert_eq!(library.entries().count(), 1);
    for id in [
        ResourceId {
            source: 8,
            ..original
        },
        ResourceId {
            account: 9,
            ..original
        },
    ] {
        let separate = library.observe_remote(id, "Movie".into()).unwrap();
        assert_ne!(separate.content, key.content);
        assert!(!library.get(separate).unwrap().favorite);
    }
    let new_cut = library
        .observe_remote(
            ResourceId {
                revision: 9,
                ..original
            },
            "Movie".into(),
        )
        .unwrap();
    assert_eq!(new_cut.content, key.content);
    assert_ne!(new_cut.revision, key.revision);
    assert_eq!(
        library.mark(key, Mark::Favorite(false)),
        Err(LibraryError::Stale)
    );
    assert!(
        library
            .observe_remote(
                ResourceId {
                    profile: 8,
                    ..original
                },
                "Movie".into()
            )
            .is_err()
    );
    let matches = library.search(
        Scope::Remote {
            source: 4,
            account: 3,
        },
        "mOv",
        Filter::All,
        Sort::Name,
        false,
    );
    assert_eq!(matches.len(), 1);
    assert_eq!(matches[0].key, new_cut);
    assert!(matches[0].favorite);
    assert!(
        library
            .search(Scope::Local, "", Filter::All, Sort::Name, false)
            .is_empty()
    );
}

#[test]
fn natural_order_works_beyond_machine_integers_and_dates_have_no_invented_fallback() {
    let mut library = catalog();
    let mut first = file("Scene10", 2, 2);
    first.captured = Some(20);
    let mut second = file("scene2", 1, 1);
    second.captured = Some(120);
    let long = "SCENE123456789012345678901234567890";
    library
        .rescan(Path::new("media"), vec![first, second, file(long, 3, 3)])
        .unwrap();
    let names = |sort, descending| {
        library
            .search(Scope::Local, " scene ", Filter::All, sort, descending)
            .into_iter()
            .map(|r| r.title.as_str())
            .collect::<Vec<_>>()
    };
    assert_eq!(names(Sort::Name, false), ["scene2", "Scene10", long]);
    assert_eq!(names(Sort::Captured, false), ["Scene10", "scene2", long]);
    assert_eq!(names(Sort::Captured, true), ["scene2", "Scene10", long]);
    let keys: Vec<_> = library.entries().map(|e| e.key).collect();
    for i in [0, 1, 0] {
        library.mark(keys[i], Mark::Opened).unwrap();
    }
    let recent = library.search(
        Scope::Directory(Path::new("media")),
        "",
        Filter::Recent,
        Sort::Recent,
        true,
    );
    assert_eq!(
        recent.iter().map(|r| r.key).collect::<Vec<_>>(),
        [keys[0], keys[1]]
    );
}

#[test]
fn invalid_or_exhausted_batch_cannot_partially_disconnect_existing_rows() {
    let mut library = catalog();
    let dir = Path::new("media");
    library.rescan(dir, vec![file("a", 4, 2)]).unwrap();
    let key = library.entries().next().unwrap().key;
    for bad in [
        vec![file("sub/a", 3, 3)],
        vec![file("b", 2, 2), file("b", 3, 3)],
    ] {
        assert_eq!(library.rescan(dir, bad), Err(LibraryError::Invalid));
        assert!(library.get(key).unwrap().available);
        assert_eq!(library.entries().count(), 1);
    }
    let mut row = library.get(key).unwrap().clone();
    row.key.content = ContentId(u64::MAX);
    assert!(Library::restore(ProfileId(8), [row.clone()]).is_err());
    assert!(Library::restore(ProfileId(7), [row.clone(), row.clone()]).is_err());
    let mut full = Library::restore(ProfileId(7), [row]).unwrap();
    assert_eq!(
        full.rescan(dir, vec![file("b", 3, 4)]),
        Err(LibraryError::Exhausted)
    );
    assert!(full.entries().next().unwrap().available);
}

#[test]
fn ambiguous_hard_link_moves_require_a_choice_instead_of_first_match() {
    let mut library = catalog();
    let dir = Path::new("media");
    library
        .rescan(dir, vec![file("one", 1, 2), file("two", 1, 2)])
        .unwrap();
    let key = library.entries().next().unwrap().key;
    library.mark(key, Mark::Bookmarked(true)).unwrap();
    library.rescan(dir, vec![file("new", 1, 2)]).unwrap();
    assert!(!library.get(key).unwrap().available);
    assert!(!library.entries().find(|e| e.available).unwrap().bookmarked);
    assert_eq!(library.mark(key, Mark::Opened), Err(LibraryError::Missing));
    assert_eq!(
        library
            .search(Scope::Local, "", Filter::Missing, Sort::Name, true)
            .len(),
        2
    );
}

#[test]
fn moving_across_selected_directories_does_not_depend_on_listing_order() {
    let mut library = catalog();
    let dir = Path::new("media");
    library.rescan(dir, vec![file("one", 8, 40)]).unwrap();
    let key = library.entries().next().unwrap().key;
    let mut moved = file("two", 8, 40);
    moved.path = Path::new("another").join("two");
    library
        .rescan_directories([
            (PathBuf::from("another"), vec![moved]),
            (dir.to_owned(), vec![]),
        ])
        .unwrap();
    assert_eq!(library.entries().count(), 1);
    assert_eq!(library.get(key).unwrap().title, "two");
    library.rescan(dir, vec![]).unwrap();
    assert!(library.get(key).unwrap().available);
}

#[test]
fn a_live_alias_in_an_unselected_folder_prevents_an_ambiguous_reassociation() {
    let mut library = catalog();
    let dir = Path::new("media");
    library.rescan(dir, vec![file("original", 1, 2)]).unwrap();
    let key = library.entries().next().unwrap().key;
    let mut alias = file("alias", 1, 2);
    alias.path = Path::new("other").join("alias");
    library.rescan(Path::new("other"), vec![alias]).unwrap();
    library.rescan(dir, vec![]).unwrap();
    library
        .rescan(dir, vec![file("another-link", 1, 2)])
        .unwrap();
    assert!(!library.get(key).unwrap().available);
}

#[test]
fn loose_files_keep_a_stable_identity_apart_from_the_library() {
    let key = |path, revision| MediaKey::loose(ProfileId(7), path, [revision; 32]);
    let film = key("/v/a.mkv", 10);
    assert!(film.is_loose());
    assert_eq!(film, key("/v/a.mkv", 10));
    // Stored on disk. A change here loses every saved position.
    assert_eq!(film.content.0, 0xaef3_852e_f4de_5878);
    assert_eq!(key("/v/a.mkv", 11).content, film.content);
    assert_ne!(key("/v/a.mkv", 11).revision, film.revision);
    assert_ne!(key("/v/b.mkv", 10).content, film.content);
    let known = MediaKey {
        profile: ProfileId(7),
        content: ContentId(1),
        revision: ContentRevision(1),
    };
    assert!(!known.is_loose());
}

#[test]
fn adding_one_file_leaves_its_neighbors_alone_and_keeps_known_work() {
    let mut library = catalog();
    let dir = Path::new("media");
    library
        .rescan(dir, vec![file("a", 1, 1), file("b", 2, 2)])
        .unwrap();
    let neighbors: Vec<_> = library.entries().cloned().collect();
    let key = library.add(file("c", 3, 3)).unwrap();
    assert_eq!(library.add(file("c", 3, 3)).unwrap(), key);
    assert_eq!(library.entries().count(), 3);
    for row in &neighbors {
        assert!(library.get(row.key) == Some(row));
    }
    // Other contents under the same name are another work.
    let replaced = library.add(file("c", 4, 4)).unwrap();
    assert_ne!(replaced, key);
    assert!(!library.get(key).unwrap().available);
    // The former file under a new name is recognized again.
    assert_eq!(library.add(file("renamed", 3, 3)).unwrap(), key);
    assert!(library.get(key).unwrap().available);
}

#[test]
fn try_update_rolls_back_all_indices_and_search_matches_mixed_ascii_unicode_order() {
    let mut library = catalog();
    let a = library.add(file("item 10.mkv", 1, 1)).unwrap();
    let b = library.add(file("Item 2.mkv", 2, 2)).unwrap();
    let c = library.add(file("Äpfel.mkv", 3, 3)).unwrap();
    library.mark(a, Mark::Opened).unwrap();
    let remote = library
        .observe_remote(
            ResourceId {
                profile: 7,
                account: 1,
                source: 1,
                object: 77,
                revision: 1,
                representation: 0,
            },
            "Remote".into(),
        )
        .unwrap();

    // Failed commit must roll back replacement of an existing path, remote relink, and mark(Opened).
    let err: Result<(), &'static str> = library.try_update(
        |lib| {
            lib.add(file("item 10.mkv", 99, 99)).unwrap();
            lib.mark(b, Mark::Opened).unwrap();
            lib.relink_remote(
                remote,
                ResourceId {
                    profile: 7,
                    account: 1,
                    source: 1,
                    object: 88,
                    revision: 2,
                    representation: 0,
                },
                Some("Renamed".into()),
            )
            .unwrap();
            Ok(())
        },
        |_, changed| {
            assert!(changed.len() >= 3);
            assert!(changed.windows(2).all(|w| w[0] < w[1]));
            Err("abort")
        },
    );
    assert_eq!(err, Err("abort"));
    assert_eq!(library.len(), 4);
    assert_eq!(
        library
            .local_by_path(Path::new("media/item 10.mkv"))
            .map(|e| e.key),
        Some(a)
    );
    assert!(library.get(a).unwrap().available);
    assert_eq!(library.get(b).unwrap().last_opened, None);
    assert_eq!(library.get(remote).unwrap().title, "Remote");
    // max_last_opened rolled back so the next Mark::Opened receives 2, not 3.
    library.mark(c, Mark::Opened).unwrap();
    assert_eq!(library.get(c).unwrap().last_opened, Some(2));

    // ASCII fast-path and Unicode fallback preserve identical natural ordering.
    let ordered: Vec<_> = library
        .search(Scope::Local, "", Filter::All, Sort::Name, false)
        .into_iter()
        .map(|e| e.title.as_str())
        .collect();
    assert_eq!(ordered, ["Item 2.mkv", "item 10.mkv", "Äpfel.mkv"]);
    let filtered: Vec<_> = library
        .search(Scope::Local, "ITEM 2", Filter::All, Sort::Name, false)
        .into_iter()
        .map(|e| e.title.as_str())
        .collect();
    assert_eq!(filtered, ["Item 2.mkv"]);

    // Non-ASCII CJK + Kelvin / Turkish dotted-I folding parity without dropping matches.
    let _ = library.add(file("电影_300K_Take.mkv", 4, 4)).unwrap();
    let _ = library.add(file("İstanbul_01.mkv", 5, 5)).unwrap();
    assert_eq!(
        library
            .search(Scope::Local, "电影_300k", Filter::All, Sort::Name, false)
            .len(),
        1
    );
    assert!(
        library
            .search(Scope::Local, "i", Filter::All, Sort::Name, false)
            .iter()
            .any(|e| e.title == "İstanbul_01.mkv")
    );
}

#[test]
fn natural_sort_preserves_strict_weak_order_for_greek_final_sigma_and_titlecase() {
    use std::cmp::Ordering;
    let samples = [
        "αaςz", "αaΣ!", "Αaςa", "AΣ!", "aςz", "ǅep", "ǆep", "Ǆep", "ǅep_2", "ǆep_10", "K_1", "k_1",
        "~_1",
    ];
    for a in samples {
        assert_eq!(super::natural_ci_titles(a, a), Ordering::Equal);
        for b in samples {
            let ab = super::natural_ci_titles(a, b);
            assert_eq!(ab.reverse(), super::natural_ci_titles(b, a), "{a} vs {b}");
            for c in samples {
                let (bc, ac) = (
                    super::natural_ci_titles(b, c),
                    super::natural_ci_titles(a, c),
                );
                if ab == Ordering::Less && bc != Ordering::Greater {
                    assert_eq!(ac, Ordering::Less, "cycle on ({a}, {b}, {c})");
                }
                if ab == Ordering::Equal && bc == Ordering::Equal {
                    assert_eq!(ac, Ordering::Equal, "equiv break on ({a}, {b}, {c})");
                }
            }
        }
    }
    for (x, y) in [("ǅep", "ǆep"), ("ǆep", "Ǆep"), ("ǅep", "Ǆep")] {
        assert_eq!(super::natural_ci_titles(x, y), Ordering::Equal);
    }
    for perm in [
        ["αaςz", "αaΣ!", "Αaςa"],
        ["αaΣ!", "Αaςa", "αaςz"],
        ["Αaςa", "αaςz", "αaΣ!"],
    ] {
        let mut lib = Library::restore(ProfileId(7), []).unwrap();
        for (i, name) in perm.into_iter().enumerate() {
            let _ = lib.add(file(name, (i + 1) as u64, (i + 1) as u8)).unwrap();
        }
        let sorted: Vec<_> = lib
            .search(Scope::Local, "", Filter::All, Sort::Name, false)
            .into_iter()
            .map(|e| e.title.as_str())
            .collect();
        assert_eq!(sorted, ["αaΣ!", "Αaςa", "αaςz"]);
    }
}
