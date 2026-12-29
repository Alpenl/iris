use iris_core::library::{Filter, Mark, Scope, Sort};
use iris_data::{
    Profile, ProfileMode,
    db::{Database, DbError},
    library::{AuthorizedFile, IndexError, LibraryIndex},
};
use std::{fs, io, path::Path};

fn item(path: &Path) -> io::Result<AuthorizedFile> {
    Ok(AuthorizedFile {
        path: path.into(),
        captured: None,
    })
}

#[test]
fn rescan_after_interruption_and_reopen_preserves_one_owner() {
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path().canonicalize().unwrap();
    let dir = base.join("selected");
    fs::create_dir(&dir).unwrap();
    let path = dir.join("a.mkv");
    let moved = dir.join("b.mkv");
    let other = base.join("untouched.mkv");
    fs::write(&path, b"take A").unwrap();
    fs::write(&other, b"take A").unwrap();
    let profile = Profile::open(&base, ProfileMode::Normal).unwrap();
    let mut db = Database::open(&profile).unwrap();
    let mut index = LibraryIndex::open(&db).unwrap();
    let fresh = index.revision();
    assert!(fresh.scan(&dir, [item(&other)]).is_err());
    // The media file reached disk, but the first indexing pass never committed.
    drop(fresh.scan(&dir, [item(&path)]).unwrap());
    assert_eq!(LibraryIndex::open(&db).unwrap().view().entries().count(), 0);
    index
        .publish(&mut db, fresh.scan(&dir, [item(&path)]).unwrap())
        .unwrap();
    let key = index.view().entries().next().unwrap().key;
    let at = index.revision();
    let stored_revision = db.revision().unwrap();
    index
        .publish(&mut db, at.scan(&dir, [item(&path)]).unwrap())
        .unwrap();
    assert_eq!(db.revision().unwrap(), stored_revision);
    assert_ne!(index.revision(), at);
    let at = index.revision();
    let stale = at.scan(&dir, [item(&path)]).unwrap();
    index.mark(&mut db, at, key, Mark::Favorite(true)).unwrap();
    assert!(matches!(
        index.publish(&mut db, stale),
        Err(IndexError::Database(DbError::Stale))
    ));
    fs::rename(&path, &moved).unwrap();
    fs::write(&path, b"take B").unwrap();
    let scan = index
        .revision()
        .scan(&dir, [item(&path), item(&moved)])
        .unwrap();
    index.publish(&mut db, scan).unwrap();
    let old_session = index.revision();
    drop(db);
    drop(profile);
    let profile = Profile::open(&base, ProfileMode::Normal).unwrap();
    let mut db = Database::open(&profile).unwrap();
    let mut index = LibraryIndex::open(&db).unwrap();
    let favorites = index
        .view()
        .search(Scope::Local, "", Filter::Favorites, Sort::Name, false);
    assert_eq!(favorites.len(), 1);
    assert_eq!(favorites[0].key, key);
    assert_eq!(favorites[0].title, "b.mkv");
    assert_eq!(index.view().entries().count(), 2);
    assert!(
        index
            .mark(&mut db, old_session, key, Mark::Favorite(false))
            .is_err()
    );
    assert_eq!(fs::read(other).unwrap(), b"take A");
}

#[test]
fn changed_files_cannot_publish_partial_results_or_retarget_a_relink() {
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path().canonicalize().unwrap();
    let dir = base.join("media");
    fs::create_dir(&dir).unwrap();
    let path = dir.join("a.mkv");
    fs::write(&path, b"take A").unwrap();
    let profile = Profile::open(&base, ProfileMode::Normal).unwrap();
    let mut db = Database::open(&profile).unwrap();
    let mut index = LibraryIndex::open(&db).unwrap();
    let scan = index.revision().scan(&dir, [item(&path)]).unwrap();
    index.publish(&mut db, scan).unwrap();
    let key = index.view().entries().next().unwrap().key;
    let at = index.revision();
    assert!(
        at.scan(&dir, [item(&path), Err(io::ErrorKind::Interrupted.into())])
            .is_err()
    );
    let scan = at.scan(&dir, [item(&path)]).unwrap();
    fs::write(&path, b"take B").unwrap();
    assert!(index.publish(&mut db, scan).is_err());
    assert_eq!(index.revision(), at);
    index.disconnect(&mut db, at, &dir).unwrap();
    assert!(!index.view().get(key).unwrap().available);
    assert!(index.preview_relink(key, item(&path).unwrap()).is_err());
    let candidate = base.join("copy.mkv");
    fs::write(&candidate, b"take A").unwrap();
    let choice = index
        .preview_relink(key, item(&candidate).unwrap())
        .unwrap();
    fs::write(&candidate, b"take C").unwrap();
    assert!(index.confirm_relink(&mut db, choice).is_err());
    assert!(!index.view().get(key).unwrap().available);
    fs::write(&candidate, b"take A").unwrap();
    let choice = index
        .preview_relink(key, item(&candidate).unwrap())
        .unwrap();
    index.confirm_relink(&mut db, choice).unwrap();
    let restored = LibraryIndex::open(&db).unwrap();
    assert_eq!(restored.view().get(key).unwrap().title, "copy.mkv");
    assert_eq!(fs::read(path).unwrap(), b"take B");
}

#[test]
fn independent_views_compare_the_same_collection_revision_in_sqlite() {
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path().canonicalize().unwrap();
    let path = base.join("a.mkv");
    fs::write(&path, b"first").unwrap();
    let profile = Profile::open(&base, ProfileMode::Normal).unwrap();
    let mut db = Database::open(&profile).unwrap();
    let mut one = LibraryIndex::open(&db).unwrap();
    let mut two = LibraryIndex::open(&db).unwrap();
    let first = one.revision().scan(&base, [item(&path)]).unwrap();
    let late = two.revision().scan(&base, [item(&path)]).unwrap();
    one.publish(&mut db, first).unwrap();
    assert!(two.publish(&mut db, late).is_err());
    assert_eq!(two.view().entries().count(), 0);
    assert_eq!(LibraryIndex::open(&db).unwrap().view().entries().count(), 1);
}

#[test]
fn directory_change_invalidates_an_empty_scan_before_it_disconnects_active_work() {
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path().canonicalize().unwrap();
    let dir = base.join("media");
    let path = dir.join("a.mkv");
    fs::create_dir(&dir).unwrap();
    fs::write(&path, b"first").unwrap();
    let profile = Profile::open(&base, ProfileMode::Normal).unwrap();
    let mut db = Database::open(&profile).unwrap();
    let mut index = LibraryIndex::open(&db).unwrap();
    let initial = index.revision().scan(&dir, [item(&path)]).unwrap();
    index.publish(&mut db, initial).unwrap();
    let hidden = base.join("a.mkv");
    fs::rename(&path, &hidden).unwrap();
    let late = index.revision().scan(&dir, []).unwrap();
    fs::rename(&hidden, &path).unwrap();
    let current = index.revision().scan(&dir, [item(&path)]).unwrap();
    index.publish(&mut db, current).unwrap();
    assert!(index.publish(&mut db, late).is_err());
    assert!(index.view().entries().next().unwrap().available);
}

#[cfg(unix)]
#[test]
fn a_redirect_during_enumeration_is_rejected_before_reading_the_next_item() {
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path().canonicalize().unwrap();
    let dir = base.join("selected");
    let other = base.join("not-selected");
    fs::create_dir(&dir).unwrap();
    fs::create_dir(&other).unwrap();
    fs::write(other.join("clip.mkv"), b"unrelated").unwrap();
    let profile = Profile::open(&base, ProfileMode::Normal).unwrap();
    let db = Database::open(&profile).unwrap();
    let index = LibraryIndex::open(&db).unwrap();
    let input = std::iter::once_with(|| {
        fs::rename(&dir, base.join("renamed")).unwrap();
        std::os::unix::fs::symlink(&other, &dir).unwrap();
        item(&dir.join("clip.mkv"))
    });
    assert!(index.revision().scan(&dir, input).is_err());
    assert_eq!(index.view().entries().count(), 0);
}

#[test]
fn remote_rendition_and_cut_have_different_identity_rules_after_reload() {
    use iris_core::resource::ResourceId;

    let temp = tempfile::tempdir().unwrap();
    let profile = Profile::open(temp.path(), ProfileMode::Normal).unwrap();
    let mut db = Database::open(&profile).unwrap();
    let mut index = LibraryIndex::open(&db).unwrap();
    let resource = ResourceId {
        profile: profile.id(),
        account: 27,
        source: 3,
        object: 70,
        revision: 1,
        representation: 8,
    };
    let original = index
        .observe_remote(&mut db, index.revision(), resource, "Talk".into())
        .unwrap();
    index
        .mark(&mut db, index.revision(), original, Mark::Bookmarked(true))
        .unwrap();
    let mut index = LibraryIndex::open(&db).unwrap();
    let new_rendition = ResourceId {
        representation: 11,
        ..resource
    };
    let refreshed = index
        .observe_remote(&mut db, index.revision(), new_rendition, "Talk HD".into())
        .unwrap();
    assert_eq!(refreshed, original);
    let other_account = ResourceId {
        account: 1,
        ..resource
    };
    let separate = index
        .observe_remote(&mut db, index.revision(), other_account, "Talk".into())
        .unwrap();
    assert_ne!(separate.content, original.content);
    let edit = ResourceId {
        revision: 2,
        ..resource
    };
    let revised = index
        .observe_remote(&mut db, index.revision(), edit, "Talk".into())
        .unwrap();
    assert_eq!(revised.content, original.content);
    let reloaded = LibraryIndex::open(&db).unwrap();
    assert_eq!(reloaded.view().entries().count(), 2);
    assert!(reloaded.view().get(original).is_none());
    assert!(reloaded.view().get(revised).unwrap().bookmarked);
    assert!(!reloaded.view().get(separate).unwrap().bookmarked);
}

#[test]
fn an_unreadable_index_can_never_be_reopened_as_an_empty_library() {
    use iris_data::db::{Change, Collection};

    let temp = tempfile::tempdir().unwrap();
    let profile = Profile::open(temp.path(), ProfileMode::Normal).unwrap();
    let mut db = Database::open(&profile).unwrap();
    let broken = b"unreadable library";
    db.commit(
        profile.session_id(),
        &[Change {
            collection: Collection::Library,
            key: "head",
            expected: None,
            value: broken,
        }],
    )
    .unwrap();
    assert!(matches!(
        LibraryIndex::open(&db),
        Err(IndexError::Database(DbError::Corrupt))
    ));
    assert_eq!(
        db.get(Collection::Library, "head").unwrap().unwrap().value,
        broken
    );
}

#[test]
fn both_ends_of_a_move_publish_together_regardless_of_enumeration_order() {
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path().canonicalize().unwrap();
    let src = base.join("a");
    let dst = base.join("b");
    fs::create_dir(&src).unwrap();
    fs::create_dir(&dst).unwrap();
    let first = src.join("first.mkv");
    let second = dst.join("second.mkv");
    fs::write(&first, b"clip").unwrap();
    let profile = Profile::open(&base, ProfileMode::Normal).unwrap();
    let mut db = Database::open(&profile).unwrap();
    let mut index = LibraryIndex::open(&db).unwrap();
    let scan = index.revision().scan(&src, [item(&first)]).unwrap();
    index.publish(&mut db, scan).unwrap();
    let key = index.view().entries().next().unwrap().key;
    fs::rename(&first, &second).unwrap();
    let at = index.revision();
    let listings = vec![
        at.scan(&dst, [item(&second)]).unwrap(),
        at.scan(&src, []).unwrap(),
    ];
    index.publish_scans(&mut db, listings).unwrap();
    let restored = LibraryIndex::open(&db).unwrap();
    assert_eq!(restored.view().entries().count(), 1);
    assert_eq!(restored.view().get(key).unwrap().title, "second.mkv");
}

#[test]
fn a_matching_path_alone_cannot_restore_progress_or_add_an_unlisted_file() {
    use iris_base::rt::CancelToken;
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let dir = root.join("media");
    fs::create_dir(&dir).unwrap();
    let path = dir.join("clip.mkv");
    fs::write(&path, b"take A").unwrap();
    let profile = Profile::open(&root, ProfileMode::Normal).unwrap();
    let mut db = Database::open(&profile).unwrap();
    let mut index = LibraryIndex::open(&db).unwrap();
    let cancel = CancelToken::new();
    assert!(index.resolve_local(&path, &cancel).unwrap().is_none());
    assert_eq!(index.view().entries().count(), 0);
    let scan = index.revision().scan(&dir, [item(&path)]).unwrap();
    index.publish(&mut db, scan).unwrap();
    let key = index.view().entries().next().unwrap().key;
    let found = index.resolve_local(&path, &cancel).unwrap().unwrap();
    assert_eq!(
        index.local_files(&dir).collect::<Vec<_>>(),
        vec![(key, path.as_path())]
    );
    assert_eq!(found.confirm(&db).unwrap(), key);
    let stale = index.resolve_local(&path, &cancel).unwrap().unwrap();
    index
        .mark(&mut db, index.revision(), key, Mark::Favorite(true))
        .unwrap();
    assert!(matches!(
        stale.confirm(&db),
        Err(IndexError::Database(DbError::Stale))
    ));
    let stale = index.resolve_local(&path, &cancel).unwrap().unwrap();
    fs::write(&path, b"take B").unwrap();
    assert!(stale.confirm(&db).is_err());
    assert!(index.resolve_local(&path, &cancel).unwrap().is_none());
    fs::write(&path, b"take A").unwrap();
    index.disconnect(&mut db, index.revision(), &dir).unwrap();
    assert_eq!(index.local_files(&dir).count(), 0);
    assert!(index.resolve_local(&path, &cancel).unwrap().is_none());
    assert!(index.view().get(key).unwrap().favorite);
}

#[test]
fn cancelled_enumeration_and_superseded_publication_preserve_the_library() {
    use iris_base::rt::CancelToken;
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let dir = root.join("media");
    fs::create_dir(&dir).unwrap();
    let path = dir.join("first.mkv");
    fs::write(&path, b"first").unwrap();
    let profile = Profile::open(&root, ProfileMode::Normal).unwrap();
    let mut db = Database::open(&profile).unwrap();
    let mut index = LibraryIndex::open(&db).unwrap();
    let base = index.revision();
    let token = CancelToken::new();
    let files = std::iter::once_with(|| {
        token.cancel();
        item(&path)
    });
    assert!(matches!(
        base.scan_cancellable(&dir, files, &token),
        Err(IndexError::File(io::ErrorKind::Interrupted))
    ));
    let scan = base.scan(&dir, [item(&path)]).unwrap();
    assert!(matches!(
        index.publish_cancellable(&mut db, vec![scan], &token),
        Err(IndexError::File(io::ErrorKind::Interrupted))
    ));
    assert!(index.resolve_local(&path, &token).is_err());
    assert_eq!(index.revision(), base);
    assert_eq!(LibraryIndex::open(&db).unwrap().view().entries().count(), 0);
}
