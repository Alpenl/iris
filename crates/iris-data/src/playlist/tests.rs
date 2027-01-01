use super::*;
use crate::{Profile, ProfileMode};

fn track(profile: ProfileId, id: u64) -> Track {
    Track::from(MediaKey {
        profile,
        content: ContentId(id),
        revision: ContentRevision(1),
    })
}

fn setup() -> (tempfile::TempDir, std::path::PathBuf, Profile) {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().canonicalize().unwrap();
    let profile = Profile::open(&dir, ProfileMode::Normal).unwrap();
    (temp, dir, profile)
}

#[test]
fn restart_keeps_duplicate_occurrences_but_never_replays_an_old_writer() {
    let (_temp, dir, profile) = setup();
    let mut db = Database::open(&profile).unwrap();
    let pid = ProfileId(db.profile_id());
    let tracks = vec![track(pid, 7), track(pid, 4), track(pid, 7)];
    let mut first = PlaylistStore::create(&mut db, "片单".into(), tracks).unwrap();
    let (id, active) = (first.list().version().id, first.list().select(2).unwrap());
    let mut other = PlaylistStore::open(&db, id).unwrap().unwrap();
    let cp = PlaylistCheckpoint {
        selected: active,
        order: PlaybackMode::Shuffle,
        looping: true,
    };
    first.save_checkpoint(&mut db, Some(cp)).unwrap();
    assert_eq!(
        other.edit(&mut db, |l| l.remove(active)),
        Err(DbError::Conflict)
    );
    assert_eq!(other.list().rows().len(), 3);
    let anchor = first.list().select(0).unwrap().row;
    first
        .edit(&mut db, |l| l.move_before(active, Some(anchor)))
        .unwrap();
    let revision = first.revision();
    drop(db);
    drop(profile);
    let profile = Profile::open(&dir, ProfileMode::Normal).unwrap();
    let mut db = Database::open(&profile).unwrap();
    let reopened = PlaylistStore::open(&db, id).unwrap().unwrap();
    let top = reopened.list().select(0).unwrap();
    assert_eq!((reopened.revision(), top.row), (revision, active.row));
    let cp = reopened.checkpoint().unwrap();
    assert_eq!(
        (cp.selected, cp.order, cp.looping),
        (top, PlaybackMode::Shuffle, true)
    );
    assert_eq!(first.save_checkpoint(&mut db, None), Err(DbError::Stale));
    let saved = db.get(Collection::Queue, &key(id)).unwrap().unwrap();
    let text = std::str::from_utf8(&saved.value).unwrap();
    for field in ["url", "path", "grant", "session", "account"] {
        assert!(!text.contains(field));
    }
    assert_eq!(PlaylistStore::catalog(&db).unwrap().len(), 1);
    reopened.delete(&mut db).unwrap();
    assert!(PlaylistStore::open(&db, id).unwrap().is_none());
    assert!(PlaylistStore::catalog(&db).unwrap().is_empty());
    let next = PlaylistStore::create(&mut db, "片单".into(), vec![]).unwrap();
    assert_ne!(next.list().version().id, id);
}

#[test]
fn malformed_or_unknown_fields_are_preserved_and_no_partial_edit_is_published() {
    let (_temp, _dir, profile) = setup();
    let mut db = Database::open(&profile).unwrap();
    let pid = ProfileId(db.profile_id());
    let mut book = PlaylistStore::create(&mut db, "旅程".into(), vec![track(pid, 9)]).unwrap();
    let (version, before) = (book.list().version(), db.revision().unwrap());
    assert_eq!(
        book.edit(&mut db, |l| l.rename(version, "坏\u{202e}名称".into())),
        Err(DbError::Invalid)
    );
    let result = book.edit(&mut db, |list| {
        list.clear(version)?;
        list.insert_before(list.version(), None, vec![track(ProfileId(0), 1)])
    });
    assert_eq!(result, Err(DbError::Invalid));
    assert_eq!(
        (book.list().version(), db.revision().unwrap()),
        (version, before)
    );
    let name = key(version.id);
    let saved = db.get(Collection::Queue, &name).unwrap().unwrap();
    let mut content: serde_json::Value = serde_json::from_slice(&saved.value).unwrap();
    content["unknown"] = serde_json::Value::Bool(true);
    let damaged = serde_json::to_vec(&content).unwrap();
    let ch = Change {
        collection: Collection::Queue,
        key: &name,
        expected: Some(before),
        value: &damaged,
    };
    db.commit(db.session_id(), &[ch]).unwrap();
    assert_eq!(
        PlaylistStore::open(&db, version.id).err(),
        Some(DbError::Corrupt)
    );
    assert_eq!(PlaylistStore::catalog(&db).err(), Some(DbError::Corrupt));
    assert_eq!(
        book.edit(&mut db, |l| l.clear(version)),
        Err(DbError::Conflict)
    );
    assert_eq!(
        db.get(Collection::Queue, &name).unwrap().unwrap().value,
        damaged
    );
}
