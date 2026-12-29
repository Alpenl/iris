use super::*;
use crate::{
    account::sync::{
        Category, Coverage, Field, Key, LocalRow, Preview, PreviewError, Record, RemoteRow,
        Resolution, Side, Snapshot, Stamp, Value, preview,
    },
    resume::{ColorLabel, TimeMarker},
};
use iris_core::{
    library::{ContentId, ContentRevision, MediaKey, ProfileId},
    playlist::{ListVersion, Playlist, PlaylistId, PlaylistRow, RowId, Track},
};

fn stamp(revision: u64) -> Stamp {
    Stamp {
        local: local(),
        space: space(10),
        revision: id(revision),
    }
}

fn conflict(
    account: &Account,
    category: Category,
    value: fn(Id) -> Value,
    now: Instant,
) -> Preview {
    let record = |n| Record {
        key: Key {
            category,
            id: id(7),
        },
        value: Some(value(id(n))),
    };
    let left = [LocalRow {
        record: record(8),
        base: Some(id(2)),
        change: Some(id(3)),
    }];
    let right = [RemoteRow {
        record: record(9),
        revision: id(6),
    }];
    preview(
        account,
        account.lease(Authority::Iris(space(10)), now).unwrap(),
        &[category],
        Snapshot {
            stamp: stamp(4),
            rows: &left,
            coverage: Coverage::Full,
        },
        Snapshot {
            stamp: stamp(8),
            rows: &right,
            coverage: Coverage::Full,
        },
        now,
    )
    .unwrap()
}

#[test]
fn independent_bookmark_edits_merge_but_label_conflicts_require_a_choice() {
    let now = Instant::now();
    let mut a = profile();
    let _active = login(&mut a, 10, now);
    let compare = conflict(&a, Category::Bookmark, Value::Bookmark, now);
    let row = &compare.review(&a, now).unwrap().rows[0];
    let base = TimeMarker {
        id: "m1".into(),
        position_ms: 50,
        label: "first".into(),
        color: None,
    };
    let local = TimeMarker {
        position_ms: 90,
        label: "local".into(),
        ..base.clone()
    };
    let remote = TimeMarker {
        color: Some(ColorLabel::Green),
        label: "remote".into(),
        ..base.clone()
    };
    let load = |key: Id| match key.get() {
        8 => Some(&local),
        9 => Some(&remote),
        _ => None,
    };
    let diff = row.bookmark_fields((id(2), &base), load, |_| None).unwrap();
    assert_eq!(diff.unresolved, [Field::Label]);
    assert!(diff.merged.is_none());
    assert!(matches!(
        row.bookmark_fields((id(5), &base), load, |_| panic!()),
        Err(PreviewError::Stale)
    ));
    let other = TimeMarker {
        id: "different".into(),
        ..base.clone()
    };
    assert!(
        row.bookmark_fields((id(2), &other), load, |_| panic!())
            .is_err()
    );
    let merged = row
        .bookmark_fields((id(2), &base), load, |field| {
            assert_eq!(field, Field::Label);
            Some(Side::Remote)
        })
        .unwrap()
        .merged
        .unwrap();
    assert_eq!(
        merged,
        TimeMarker {
            position_ms: 90,
            ..remote
        }
    );
    let choice = (
        row.key(),
        Resolution::Combined {
            value: Value::Bookmark(id(12)),
            change: id(13),
        },
    );
    compare
        .merge(&mut a, stamp(4), stamp(8), now, &[choice], |rows| {
            assert!(rows[0].local.record.value == Some(Value::Bookmark(id(12))));
            assert_eq!(rows[0].local.base, Some(id(6)));
            assert_eq!(rows[0].local.change, Some(id(13)));
            assert!(rows[0].alternate.is_none());
            Some(id(5))
        })
        .unwrap();
    assert_eq!(a.pending_count(now), Some(1));
}

#[test]
fn concurrent_bookmark_locators_are_kept_as_whole_handles() {
    let now = Instant::now();
    let mut a = profile();
    let _active = login(&mut a, 10, now);
    let compare = conflict(&a, Category::Bookmark, Value::Bookmark, now);
    let row = &compare.review(&a, now).unwrap().rows[0];
    let key = row.key();
    let wrong = Resolution::Combined {
        change: id(13),
        value: Value::NamedList(id(12)),
    };
    assert!(matches!(
        compare.merge(
            &mut a,
            stamp(4),
            stamp(8),
            now,
            &[(key, wrong)],
            |_| panic!()
        ),
        Err(PreviewError::InconsistentRecord)
    ));
    let compare = conflict(&a, Category::Bookmark, Value::Bookmark, now);
    compare
        .merge(&mut a, stamp(4), stamp(8), now, &[], |rows| {
            assert!(rows[0].local.record.value == Some(Value::Bookmark(id(8))));
            assert!(rows[0].alternate.unwrap().record.value == Some(Value::Bookmark(id(9))));
            Some(id(5))
        })
        .unwrap();
    assert_eq!(a.pending_count(now), Some(0));
}

fn playlist(name: &str, order: &[(u64, &str)]) -> Playlist {
    let profile = ProfileId(local().profile.get());
    let media = MediaKey {
        profile,
        content: ContentId(1),
        revision: ContentRevision(1),
    };
    let rows = order
        .iter()
        .map(|&(n, title)| PlaylistRow {
            id: RowId(n),
            track: Track {
                media,
                title: Some(title.into()),
            },
        })
        .collect();
    Playlist::restore(
        ListVersion {
            profile,
            id: PlaylistId(7),
            revision: 4,
        },
        name.into(),
        3,
        rows,
    )
    .unwrap()
}

#[test]
fn repeated_media_survive_renames_and_delete_edit_never_drops_an_occurrence() {
    let now = Instant::now();
    let mut a = profile();
    let _active = login(&mut a, 10, now);
    let compare = conflict(&a, Category::NamedList, Value::NamedList, now);
    let row = &compare.review(&a, now).unwrap().rows[0];
    let base = playlist("A", &[(1, "one"), (2, "two")]);
    let local = playlist("B", &[(1, "local"), (2, "two")]);
    let remote = playlist("A", &[(1, "remote"), (2, "edited")]);
    let load = |key: Id| {
        if key == id(8) {
            Some(&local)
        } else {
            Some(&remote)
        }
    };
    let fields = row.playlist_fields((id(2), &base), load, |_| None).unwrap();
    assert_eq!(fields.unresolved, [Field::Title(RowId(1))]);
    assert!(fields.merged.is_none());
    let ready = row
        .playlist_fields((id(2), &base), load, |_| Some(Side::Local))
        .unwrap()
        .merged
        .unwrap();
    assert_eq!(ready.name(), "B");
    assert_eq!(ready.rows().len(), 2);
    assert!(ready.rows()[0].track.media == ready.rows()[1].track.media);
    assert_eq!(ready.rows()[0].track.title.as_deref(), Some("local"));
    assert_eq!(ready.rows()[1].track.title.as_deref(), Some("edited"));
    assert_eq!(ready.last_row(), 3);
    assert_eq!(ready.version().revision, 5);

    let remote = playlist("C", &[(1, "remote"), (2, "edited")]);
    let load = |key: Id| {
        if key == id(8) {
            Some(&local)
        } else {
            Some(&remote)
        }
    };
    let fields = row.playlist_fields((id(2), &base), load, |_| None).unwrap();
    assert_eq!(fields.unresolved, [Field::ListName, Field::Title(RowId(1))]);
    assert!(matches!(
        row.playlist_fields((id(5), &base), load, |_| panic!()),
        Err(PreviewError::Stale)
    ));
    assert!(fields.merged.is_none());
    let ready = row
        .playlist_fields((id(2), &base), load, |field| {
            Some(if field == Field::ListName {
                Side::Remote
            } else {
                Side::Local
            })
        })
        .unwrap()
        .merged
        .unwrap();
    assert_eq!(ready.name(), "C");
    assert_eq!(ready.rows().len(), 2);
    assert!(ready.rows()[0].track.media == ready.rows()[1].track.media);
    assert_eq!(ready.rows()[0].track.title.as_deref(), Some("local"));
    assert_eq!(ready.rows()[1].track.title.as_deref(), Some("edited"));
    assert_eq!(ready.last_row(), 3);
    assert_eq!(ready.version().revision, 5);

    let deleted = playlist("A", &[(2, "two")]);
    let fields = row
        .playlist_fields(
            (id(2), &base),
            |key| {
                if key == id(8) {
                    Some(&deleted)
                } else {
                    Some(&remote)
                }
            },
            |_| None,
        )
        .unwrap();
    assert_eq!(fields.unresolved, [Field::Order]);
    assert!(fields.merged.is_none());
    let one = playlist("A", &[(2, "two"), (1, "one")]);
    let two = playlist("A", &[(1, "one"), (3, "more"), (2, "two")]);
    let fields = row
        .playlist_fields(
            (id(2), &base),
            |key| if key == id(8) { Some(&one) } else { Some(&two) },
            |_| None,
        )
        .unwrap();
    assert_eq!(fields.unresolved, [Field::Order]);
    assert!(fields.merged.is_none());
    let choice = (
        row.key(),
        Resolution::Combined {
            value: Value::NamedList(id(12)),
            change: id(13),
        },
    );
    compare
        .merge(&mut a, stamp(4), stamp(8), now, &[choice], |rows| {
            assert!(rows[0].local.record.value == Some(Value::NamedList(id(12))));
            assert_eq!(rows[0].local.base, Some(id(6)));
            assert_eq!(rows[0].local.change, Some(id(13)));
            assert!(rows[0].alternate.is_none());
            Some(id(5))
        })
        .unwrap();
    assert_eq!(a.pending_count(now), Some(1));
}
