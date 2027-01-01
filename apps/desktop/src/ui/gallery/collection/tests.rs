use super::*;

#[test]
fn favorite_bookmark_and_offline_are_independent_and_old_activations_are_not_reused() {
    let all = Scope::All;
    let favorites = all.next();
    let missing = favorites.next();
    assert!(all.includes(true, false, false, false));
    assert!(favorites.includes(false, true, false, false));
    assert!(missing.includes(false, true, false, false));
    assert!(!favorites.includes(true, false, false, false));
    assert!(!missing.includes(true, true, false, false));
    assert!(missing.next() == Scope::All);

    // Bookmark filter narrows any scope without altering the 3-way scope cycle.
    assert!(all.includes(true, false, true, true));
    assert!(!all.includes(true, true, false, true));
    assert!(favorites.includes(true, true, true, true));
    assert!(!favorites.includes(true, false, true, true));
    assert!(missing.includes(false, false, true, true));

    let previous = Mount::default();
    previous.stage(0..1);
    let stale = previous.option_node(0);
    let refreshed = Mount::default();
    refreshed.stage(0..1);
    assert!(!previous.same(&refreshed));
    assert_ne!(stale, refreshed.option_node(0));
    previous.stage(2..3);
    previous.stage(0..1);
    assert_ne!(stale, previous.option_node(0));
}

#[test]
fn scroll_anchor_preserves_subrow_viewport_across_refresh_and_favorite_updates() {
    use iris_app::resume::{ContentId, ContentRevision, ProfileId};
    use iris_data::{Profile, ProfileMode, db::Database, library::LibraryIndex};

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let profile = Profile::open(&root, ProfileMode::Normal).unwrap();
    let db = Database::open(&profile).unwrap();
    let rev = LibraryIndex::open(&db).unwrap().revision();
    let records: Vec<Record> = (0..40)
        .map(|i| Record {
            target: Target::for_test(
                MediaKey {
                    profile: ProfileId(1),
                    content: ContentId(i as u64 + 10),
                    revision: ContentRevision(1),
                },
                rev,
            ),
            path: PathBuf::from(format!("/library/clip_{i:02}.mp4")),
            favorite: i % 2 == 0,
            bookmarked: i % 3 == 0,
            available: true,
        })
        .collect();
    let visible: Vec<usize> = (0..40).collect();
    let top = 17. * ROW_HEIGHT + 13.5;
    let anchor = capture_collection_anchor(&records, &visible, top).unwrap();
    assert_eq!(anchor.key.content.0, 27);
    assert!((anchor.inset - 13.5).abs() < 1e-4);
    assert_eq!(
        resolve_collection_anchor(&records, &visible, anchor),
        Some(top)
    );

    // Prepending two new records shifts visible index 17 -> 19 while keeping exact 13.5px inset.
    let mut shifted = vec![38, 39];
    shifted.extend(0..38);
    assert_eq!(
        resolve_collection_anchor(&records, &shifted, anchor),
        Some(19. * ROW_HEIGHT + 13.5)
    );

    // When the anchored item is filtered out, resolve returns None so cursor reveal takes over.
    let favorites_only: Vec<usize> = (0..40).step_by(2).collect();
    assert_eq!(
        resolve_collection_anchor(&records, &favorites_only, anchor),
        None
    );
    assert_eq!(capture_collection_anchor(&records, &[], 50.), None);
    assert_eq!(
        capture_collection_anchor(&records, &visible, f32::NAN)
            .unwrap()
            .inset,
        0.
    );
}
