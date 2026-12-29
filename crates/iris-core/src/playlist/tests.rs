use super::*;
use crate::library::{ContentId, ContentRevision};

fn key(id: u64) -> MediaKey {
    MediaKey {
        profile: ProfileId(1),
        content: ContentId(id),
        revision: ContentRevision(1),
    }
}

fn tracks(ids: &[u64]) -> Vec<Track> {
    ids.iter().map(|id| Track::from(key(*id))).collect()
}

fn sample() -> Playlist {
    let mut list = Playlist::new(ProfileId(1), PlaylistId(2), "晚间播放".into()).unwrap();
    list.insert_before(list.version(), None, tracks(&[1, 2, 1]))
        .unwrap();
    list
}

#[test]
fn dropping_between_duplicates_does_not_redirect_an_old_index() {
    let mut list = sample();
    let first = list.select(0).unwrap();
    let last = list.select(2).unwrap();
    assert_ne!(first.row, last.row);
    list.move_before(last, Some(first.row)).unwrap();
    let moved = list.select(0).unwrap();
    assert_eq!(moved.row, last.row);
    assert_eq!(list.get(first).err(), Some(PlaylistError::Stale));
    assert_eq!(list.remove(last), Err(PlaylistError::Stale));
    list.insert_before(moved.version, Some(first.row), tracks(&[3, 4]))
        .unwrap();
    assert_eq!(
        list.rows()
            .iter()
            .map(|item| item.track.media.content.0)
            .collect::<Vec<_>>(),
        [1, 3, 4, 1, 2]
    );
    assert_eq!(list.select(3).unwrap().row, first.row);
}

#[test]
fn reopening_after_removal_never_recycles_a_row() {
    let mut list = sample();
    let removed = list.select(2).unwrap();
    list.remove(removed).unwrap();
    let mut restored = Playlist::restore(
        list.version(),
        list.name().into(),
        list.last_row(),
        list.rows().to_vec(),
    )
    .unwrap();
    restored
        .insert_before(restored.version(), None, tracks(&[1]))
        .unwrap();
    let saved = restored.select(2).unwrap();
    assert!(saved.row.0 > removed.row.0);
    assert_eq!(restored.get(removed).err(), Some(PlaylistError::Stale));
}

#[test]
fn unknown_anchors_conflicting_profiles_and_reused_ids_fail_atomically() {
    let mut list = sample();
    let before = list.clone();
    let target = list.select(0).unwrap();
    assert_eq!(
        list.move_before(target, Some(RowId(91))),
        Err(PlaylistError::Stale)
    );
    let mut foreign = tracks(&[3, 4]);
    foreign[1].media.profile = ProfileId(2);
    assert_eq!(
        list.insert_before(list.version(), None, foreign),
        Err(PlaylistError::Invalid)
    );
    assert_eq!(
        list.rename(list.version(), "  ".into()),
        Err(PlaylistError::Invalid)
    );
    assert!(list == before);
    let mut rows = list.rows().to_vec();
    rows[1].id = rows[0].id;
    assert!(Playlist::restore(list.version(), "晚间".into(), list.last_row(), rows).is_err());
    assert!(Playlist::restore(list.version(), "晚间".into(), 0, list.rows().to_vec()).is_err());
}

#[test]
fn an_exhausted_revision_or_row_sequence_cannot_partially_publish() {
    let sample = sample();
    for (revision, last_row) in [(u64::MAX, 3), (12, u64::MAX)] {
        let mut list = Playlist::restore(
            ListVersion {
                revision,
                ..sample.version()
            },
            "list".into(),
            last_row,
            sample.rows().to_vec(),
        )
        .unwrap();
        let before = list.clone();
        assert_eq!(
            list.insert_before(list.version(), None, tracks(&[4])),
            Err(PlaylistError::Limit)
        );
        assert!(list == before);
    }
}
