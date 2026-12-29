use super::*;
use crate::{LocalBatch, LocalInput, QueueAction, State};
use iris_core::library::{ContentId, ContentRevision, Entry as Media, LocalFile};

const PROFILE: ProfileId = ProfileId(44);

fn key(n: u64) -> MediaKey {
    MediaKey {
        profile: PROFILE,
        content: ContentId(n),
        revision: ContentRevision(1),
    }
}

fn path(n: u64) -> PathBuf {
    let root = if cfg!(windows) {
        r"C:\fixture"
    } else {
        "/fixture"
    };
    PathBuf::from(root).join(format!("{n}.mp4"))
}

fn library(offline: Option<u64>) -> Library {
    Library::restore(
        PROFILE,
        (1..=6).map(|n| Media {
            key: key(n),
            location: if n == 6 {
                Location::Remote {
                    source: 22,
                    account: 81,
                    object: 18,
                }
            } else {
                Location::Local(LocalFile {
                    path: path(n),
                    object: None,
                    digest: [n as u8; 32],
                    captured: None,
                })
            },
            title: format!("{n}.mp4"),
            available: Some(n) != offline,
            favorite: false,
            bookmarked: false,
            last_opened: None,
        }),
    )
    .unwrap()
}

fn list() -> Playlist {
    let mut list = Playlist::new(PROFILE, PlaylistId(4), "清单".into()).unwrap();
    list.insert_before(
        list.version(),
        None,
        [1, 2, 1, 3].map(|n| Track::from(key(n))).into(),
    )
    .unwrap();
    list
}

fn resolve(player: &mut Player, request: PlaylistRequest, expected: u64) -> LoadId {
    assert_eq!(request.media(), key(expected));
    let open = player
        .resolve_playlist(
            request,
            &library(None),
            PlaylistGrant::Local(path(expected)),
        )
        .unwrap();
    assert!(player.observe(open.id(), State::default()));
    open.id()
}

fn resolving(action: Option<QueueAction>) -> PlaylistRequest {
    let Some(QueueAction::Resolve(request)) = action else {
        panic!("expected a grant request")
    };
    request
}

#[test]
fn source_browsing_and_stale_callbacks_cannot_steal_playback() {
    let batch = LocalBatch::route([LocalInput::File(path(1)), LocalInput::File(path(2))]);
    let mut p = Player::default();
    let first = p.open_batch(&batch, 1).unwrap();
    assert!(p.observe(first.id(), State::default()));
    let mut source = SourceBrowser::new(PROFILE, [key(1), key(1), key(3)]).unwrap();
    let old = source.row(0).unwrap();
    let other = source.row(1).unwrap();
    assert_ne!(old.id(), other.id());
    assert!(source.reorder(&[old.id(), old.id(), RowId(3)]).is_err());
    assert_eq!(source.revision(), 1);
    source.reorder(&[other.id(), old.id(), RowId(3)]).unwrap();
    assert!(p.play_source(&source, &old).is_err());
    assert_eq!(p.queue_row(), Some(1));
    assert!(p.follows_batch(&batch));
    assert!(p.is_current(first.id()));
    let current = source.row(1).unwrap();
    assert_eq!(current.id(), old.id());
    let sibling = SourceBrowser::new(PROFILE, [key(1), key(1), key(3)]).unwrap();
    assert!(p.play_source(&sibling, &current).is_err());
    let request = p.play_source(&source, &current).unwrap();
    assert!(!p.follows_batch(&batch));
    let id = resolve(&mut p, request, 1);
    source.reorder(&[RowId(3), RowId(1), RowId(2)]).unwrap();
    assert!(p.is_current(id));
    let next = resolving(p.step_queue(QueueStep::Next));
    resolve(&mut p, next, 3);
}

#[test]
fn temporary_duplicates_retrace_to_the_anchor_then_resume_the_original_successor() {
    let mut p = Player::default();
    let list = list();
    let selected = list.select(2).unwrap();
    let begin = p.play_playlist(&list, selected).unwrap();
    let id = resolve(&mut p, begin, 1);
    p.play_next(id, PROFILE, &[key(4), key(5)]).unwrap();
    let first = resolving(p.step_queue(QueueStep::Next));
    let insert = resolve(&mut p, first, 4);
    assert_eq!(p.playlist_checkpoint().unwrap().selected, selected);
    assert!(p.play_next(id, PROFILE, &[key(1)]).is_err());
    let previous = resolving(p.step_queue(QueueStep::Previous));
    let returned = resolve(&mut p, previous, 1);
    assert_ne!(id, returned);
    assert!(p.advance_on_eof(insert).is_none());
    let mut at = returned;
    for expected in [4, 5, 3] {
        assert!(p.observe(
            at,
            State {
                ended: true,
                ..State::default()
            }
        ));
        let request = resolving(p.advance_on_eof(at));
        assert!(p.advance_on_eof(at).is_none());
        at = resolve(&mut p, request, expected);
    }
    assert_eq!(
        p.playlist_checkpoint().unwrap().selected,
        list.select(3).unwrap()
    );
    assert_eq!(list.rows().len(), 4);
}

#[test]
fn selected_occurrence_survives_edits_and_old_resolutions_cannot_retarget() {
    let mut p = Player::default();
    let mut list = list();
    let selected = list.select(2).unwrap();
    let request = p.play_playlist(&list, selected).unwrap();
    let active = resolve(&mut p, request, 1);
    let stale = list.clone();
    list.move_before(selected, Some(RowId(1))).unwrap();
    p.update_playlist(selected.version, &list).unwrap();
    assert_eq!(p.queue_row(), Some(0));
    assert!(p.is_current(active));
    assert!(p.play_playlist(&list, selected).is_err());
    assert!(p.play_playlist(&stale, selected).is_err());
    let next = resolving(p.step_queue(QueueStep::Next));
    let base = list.version();
    list.rename(base, "其他".into()).unwrap();
    p.update_playlist(base, &list).unwrap();
    assert!(!p.awaiting_playlist(&next));
    assert!(
        p.resolve_playlist(next, &library(None), PlaylistGrant::Local(path(1)))
            .is_err()
    );
    assert!(p.observe(active, State::default()));
    assert_eq!(p.queue_row(), Some(0));
    let retry = p.retry_playlist().unwrap();
    let new = resolve(&mut p, retry, 1);
    assert_ne!(active, new);
    assert_eq!(p.queue_row(), Some(1));
    let base = list.version();
    list.remove(list.select(1).unwrap()).unwrap();
    p.update_playlist(base, &list).unwrap();
    assert!(p.is_current(new));
    assert!(p.queue_target().is_none());
}

#[test]
fn repeated_open_offline_and_wrong_account_do_not_authorize_a_resource() {
    let mut p = Player::default();
    let source = SourceBrowser::new(PROFILE, [key(6)]).unwrap();
    let row = source.row(0).unwrap();
    let old = p.play_source(&source, &row).unwrap();
    let pending = p.play_source(&source, &row).unwrap();
    let grant = |account| PlaylistGrant::Materialized {
        identity: ResourceId {
            profile: PROFILE.0,
            source: 22,
            account,
            object: 18,
            revision: 1,
            representation: 5,
        },
        path: path(6),
    };
    assert!(matches!(
        p.resolve_playlist(old, &library(None), grant(81)),
        Err(PlaylistError::Stale)
    ));
    assert!(matches!(
        p.resolve_playlist(pending, &library(Some(6)), grant(81)),
        Err(PlaylistError::Unavailable)
    ));
    let request = p.retry_playlist().unwrap();
    assert!(matches!(
        p.resolve_playlist(request, &library(None), grant(75)),
        Err(PlaylistError::Stale)
    ));
    let request = p.retry_playlist().unwrap();
    let open = p
        .resolve_playlist(request, &library(None), grant(81))
        .unwrap();
    assert_eq!(open.path(), path(6));
    let request = p.retry_playlist().unwrap();
    p.close();
    assert!(!p.awaiting_playlist(&request));
    assert!(
        p.resolve_playlist(request, &library(None), grant(81))
            .is_err()
    );
}

#[test]
fn the_first_selection_replaces_the_inserts_and_restarts_keep_the_mode_only() {
    let mut p = Player::default();
    let list = list();
    let request = p.play_playlist(&list, list.select(0).unwrap()).unwrap();
    let load = resolve(&mut p, request, 1);
    p.play_next(load, PROFILE, &[key(4)]).unwrap();
    assert_eq!(p.cycle_playback_mode(), PlaybackMode::RepeatAll);
    assert_eq!(p.toggle_loop(), PlaybackMode::Loop);
    let checkpoint = p.playlist_checkpoint().unwrap();
    let mut next_session = Player::default();
    let begin = next_session.resume_playlist(&list, checkpoint).unwrap();
    resolve(&mut next_session, begin, 1);
    assert_eq!(next_session.playback_mode(), PlaybackMode::Loop);
    assert_eq!(next_session.toggle_loop(), PlaybackMode::RepeatAll);
    let step = resolving(next_session.step_queue(QueueStep::Next));
    resolve(&mut next_session, step, 2);
    let explicit = p.play_playlist(&list, list.select(1).unwrap()).unwrap();
    resolve(&mut p, explicit, 2);
    let step = resolving(p.step_queue(QueueStep::Next));
    resolve(&mut p, step, 1);
}

#[test]
fn one_local_item_can_be_interrupted_and_return_to_its_original_grant() {
    let mut p = Player::default();
    let local = LocalBatch::route([LocalInput::File(path(1))]);
    let first = p.open_batch(&local, 0).unwrap();
    assert!(p.observe(first.id(), State::default()));
    p.play_next(first.id(), PROFILE, &[key(2)]).unwrap();
    assert!(p.step_queue(QueueStep::Previous).is_none());
    let insert = resolving(p.step_queue(QueueStep::Next));
    let interlude = resolve(&mut p, insert, 2);
    assert!(!p.follows_batch(&local));
    let Some(QueueAction::Open(returned)) = p.step_queue(QueueStep::Next) else {
        panic!("expected to return to the local source")
    };
    assert_eq!(returned.path(), first.path());
    assert_ne!(interlude, returned.id());
    assert!(p.follows_batch(&local));
    assert!(p.observe(returned.id(), State::default()));
    assert!(p.step_queue(QueueStep::Next).is_none());
}

#[test]
fn a_delivery_from_another_window_or_a_prior_local_filename_is_rejected() {
    let mut a = Player::default();
    let mut b = Player::default();
    let list = list();
    let first = list.select(0).unwrap();
    let foreign = a.play_playlist(&list, first).unwrap();
    let own = b.play_playlist(&list, first).unwrap();
    assert!(matches!(
        b.resolve_playlist(foreign, &library(None), PlaylistGrant::Local(path(1))),
        Err(PlaylistError::Stale)
    ));
    assert!(b.awaiting_playlist(&own));
    assert!(matches!(
        b.resolve_playlist(own, &library(None), PlaylistGrant::Local(path(2))),
        Err(PlaylistError::Stale)
    ));
    assert_eq!(b.phase(), Phase::Empty);
    let retry = b.retry_playlist().unwrap();
    resolve(&mut b, retry, 1);
}

#[test]
fn retiring_a_list_revokes_only_the_matching_request_and_keeps_the_active_load() {
    let mut p = Player::default();
    let list = list();
    let current = p.play_playlist(&list, list.select(0).unwrap()).unwrap();
    let active = resolve(&mut p, current, 1);
    let next = resolving(p.step_queue(QueueStep::Next));
    assert!(!p.detach_playlist(ListVersion {
        id: PlaylistId(33),
        ..list.version()
    }));
    assert!(p.awaiting_playlist(&next));
    assert!(p.detach_playlist(list.version()));
    assert!(p.is_current(active));
    assert!(!p.awaiting_playlist(&next));
    assert!(p.playlist_checkpoint().is_none());
    assert!(p.step_queue(QueueStep::Next).is_none());
}
