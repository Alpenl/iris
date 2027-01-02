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
            &request,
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

fn ended() -> State {
    State {
        ended: true,
        ..State::default()
    }
}

fn mat_grant(account: u64, path: PathBuf) -> PlaylistGrant {
    PlaylistGrant::Materialized {
        identity: ResourceId {
            profile: PROFILE.0,
            source: 22,
            account,
            object: 18,
            revision: 1,
            representation: 5,
        },
        path,
    }
}

#[test]
fn source_browsing_and_stale_callbacks_cannot_steal_playback() {
    let batch = LocalBatch::route([LocalInput::File(path(1)), LocalInput::File(path(2))]);
    let mut p = Player::default();
    let first = p.open_batch(&batch, 1).unwrap();
    assert!(p.observe(first.id(), State::default()));
    let mut source = SourceBrowser::new(PROFILE, [key(1), key(1), key(3)]).unwrap();
    let (old, other) = (source.row(0).unwrap(), source.row(1).unwrap());
    assert_ne!(old.id(), other.id());
    assert!(source.reorder(&[old.id(), old.id(), RowId(3)]).is_err());
    assert_eq!(source.revision(), 1);
    source.reorder(&[other.id(), old.id(), RowId(3)]).unwrap();
    assert!(p.play_source(&source, &old).is_err());
    assert_eq!(p.queue_row(), Some(1));
    assert!(p.follows_batch(&batch) && p.is_current(first.id()));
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
        assert!(p.observe(at, ended()));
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
    assert!(
        p.play_playlist(&list, selected).is_err() && p.play_playlist(&stale, selected).is_err()
    );
    let next = resolving(p.step_queue(QueueStep::Next));
    let base = list.version();
    list.rename(base, "其他".into()).unwrap();
    p.update_playlist(base, &list).unwrap();
    assert!(!p.awaiting_playlist(&next));
    assert!(
        p.resolve_playlist(&next, &library(None), PlaylistGrant::Local(path(1)))
            .is_err()
    );
    assert!(p.observe(active, State::default()));
    assert_eq!(p.queue_row(), Some(0));
    assert_eq!(p.queue_target(), Some(0));
    assert!(!p.waiting_playlist());
    let next = resolving(p.step_queue(QueueStep::Next));
    let new = resolve(&mut p, next, 1);
    assert_ne!(active, new);
    assert_eq!(p.queue_row(), Some(1));
    let base = list.version();
    list.remove(list.select(1).unwrap()).unwrap();
    p.update_playlist(base, &list).unwrap();
    assert!(p.is_current(new) && p.queue_target().is_none());
}

#[test]
fn repeated_open_offline_and_wrong_account_do_not_authorize_a_resource() {
    let mut p = Player::default();
    let source = SourceBrowser::new(PROFILE, [key(6)]).unwrap();
    let row = source.row(0).unwrap();
    let old = p.play_source(&source, &row).unwrap();
    let pending = p.play_source(&source, &row).unwrap();
    let live = library(None);
    assert_eq!(
        p.resolve_playlist(&old, &live, mat_grant(81, path(6)))
            .err(),
        Some(PlaylistError::Stale)
    );
    assert_eq!(
        p.resolve_playlist(&pending, &library(Some(6)), mat_grant(81, path(6)))
            .err(),
        Some(PlaylistError::Unavailable)
    );
    let wrong_account = p.retry_playlist().unwrap();
    assert_eq!(
        p.resolve_playlist(&wrong_account, &live, mat_grant(75, path(6)))
            .err(),
        Some(PlaylistError::Stale)
    );
    let retry_grant = |p: &mut Player, grant: PlaylistGrant| {
        let req = p.retry_playlist().unwrap();
        p.resolve_playlist(&req, &live, grant)
    };
    assert_eq!(
        retry_grant(&mut p, mat_grant(81, path(6))).unwrap().path(),
        path(6)
    );
    let staged_root = PathBuf::from(if cfg!(windows) { "C:/temp" } else { "/tmp" });
    let staged = staged_root.join(".iris-0123456789abcdef.part");
    assert_eq!(
        retry_grant(&mut p, mat_grant(81, staged_root.join("notes.txt"))).err(),
        Some(PlaylistError::Unavailable)
    );
    assert_eq!(
        retry_grant(&mut p, mat_grant(81, staged.clone()))
            .unwrap()
            .path(),
        staged
    );
    let req = p.retry_playlist().unwrap();
    p.close();
    assert!(!p.awaiting_playlist(&req));
    assert!(
        p.resolve_playlist(&req, &live, mat_grant(81, path(6)))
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
    assert!(p.follows_batch(&local) && p.observe(returned.id(), State::default()));
    assert!(p.step_queue(QueueStep::Next).is_none());
}

#[test]
fn a_rejected_insert_keeps_the_exact_duplicate_playing_until_retry_is_authorized() {
    let mut player = Player::default();
    let batch = LocalBatch::route([
        LocalInput::File(path(1)),
        LocalInput::File(path(1)),
        LocalInput::File(path(3)),
    ]);
    let first = player.open_batch(&batch, 1).unwrap();
    assert!(player.observe(first.id(), State::default()));
    player.play_next(first.id(), PROFILE, &[key(6)]).unwrap();
    let request = resolving(player.step_queue(QueueStep::Next));
    assert_eq!(player.queue_row(), Some(1));
    assert!(player.follows_batch(&batch));
    assert_eq!(
        player
            .resolve_playlist(&request, &library(None), mat_grant(75, path(6)))
            .err(),
        Some(PlaylistError::Stale)
    );
    assert!(player.observe(first.id(), State::default()));
    assert_eq!(player.queue_row(), Some(1));
    assert!(player.follows_batch(&batch));
    let retry = player.retry_playlist().unwrap();
    let open = player
        .resolve_playlist(&retry, &library(None), mat_grant(81, path(6)))
        .unwrap();
    assert!(player.observe(open.id(), State::default()));
    assert_eq!(player.queue_row(), None);
    assert!(!player.follows_batch(&batch));
    let Some(QueueAction::Open(next)) = player.step_queue(QueueStep::Next) else {
        panic!()
    };
    assert_eq!(next.path(), path(3));
    assert!(player.observe(next.id(), State::default()));
    assert_eq!(player.queue_row(), Some(2));
}

#[test]
fn withdrawing_the_only_insert_keeps_the_anchor_and_dispatches_its_eof_once() {
    for when in ["before", "during", "after"] {
        let mut player = Player::default();
        let batch = LocalBatch::route([
            LocalInput::File(path(1)),
            LocalInput::File(path(1)),
            LocalInput::File(path(3)),
        ]);
        let first = player.open_batch(&batch, 1).unwrap();
        let id = first.id();
        assert!(player.observe(id, State::default()));
        player.play_next(id, PROFILE, &[key(6)]).unwrap();
        let pending = if when == "before" {
            assert!(player.observe(id, ended()));
            resolving(player.advance_on_eof(id))
        } else {
            resolving(player.step_queue(QueueStep::Next))
        };
        if when == "during" {
            assert!(player.observe(id, ended()));
        }
        assert!(player.advance_on_eof(id).is_none());
        assert!(player.reject_playlist(&pending));
        assert!(!player.reject_playlist(&pending));
        assert!(player.is_current(id) && player.follows_batch(&batch));
        assert_eq!(player.queue_row(), Some(1));
        if when == "after" {
            assert_eq!(player.phase(), Phase::Playing);
            assert!(player.observe(id, ended()));
        }
        let Some(QueueAction::Open(next)) = player.advance_on_eof(id) else {
            panic!("EOF {when} authorization must reach the successor");
        };
        assert_eq!(next.path(), path(3));
        assert!(player.advance_on_eof(id).is_none());
    }
}

#[test]
fn rejection_preserves_other_inserts_the_accepted_occurrence_and_newer_requests() {
    let mut player = Player::default();
    let mut list = list();
    let selected = list.select(2).unwrap();
    let start = player.play_playlist(&list, selected).unwrap();
    let id = resolve(&mut player, start, 1);
    player
        .play_next(id, PROFILE, &[key(6), key(4), key(6), key(5), key(5)])
        .unwrap();
    let first = resolving(player.step_queue(QueueStep::Next));
    let second = resolving(player.step_queue(QueueStep::Next));
    assert!(!player.reject_playlist(&first));
    let active = resolve(&mut player, second, 4);
    let reverse = resolving(player.step_queue(QueueStep::Previous));
    assert!(player.reject_playlist(&reverse));
    assert!(player.is_current(active) && player.queue_row().is_none());
    let forward = resolving(player.step_queue(QueueStep::Next));
    assert_eq!(forward.media(), key(6));
    list.rename(selected.version, "修订".into()).unwrap();
    player.update_playlist(selected.version, &list).unwrap();
    assert!(!player.waiting_playlist());
    assert!(!player.reject_playlist(&forward));
    // Updating the playlist cancels the stale pending navigation while keeping
    // the unplayed insert queued; stepping to it again and rejecting it works.
    let retry = resolving(player.step_queue(QueueStep::Next));
    assert_eq!(retry.media(), key(6));
    assert!(!player.reject_playlist(&forward));
    assert!(player.reject_playlist(&retry));
    player.play_next(active, PROFILE, &[key(4)]).unwrap();
    let mut current = active;
    for n in [4, 5, 5, 3] {
        assert!(player.observe(current, ended()));
        let next = resolving(player.advance_on_eof(current));
        current = resolve(&mut player, next, n);
    }
    assert_eq!(
        player.playlist_checkpoint().unwrap().selected,
        list.select(3).unwrap()
    );
}

#[test]
fn a_single_local_anchor_is_reopened_once_after_the_last_insert_ends() {
    let mut player = Player::default();
    let batch = LocalBatch::route([LocalInput::File(path(1)), LocalInput::Listed(path(3))]);
    let first = player.open_batch(&batch, 0).unwrap();
    assert!(player.observe(first.id(), State::default()));
    assert_eq!(player.playback_mode(), PlaybackMode::Pause);
    player
        .play_next(first.id(), PROFILE, &[key(2), key(2)])
        .unwrap();
    let mut playing = first.id();
    for _ in 0..2 {
        assert!(player.observe(playing, ended()));
        let next = resolving(player.advance_on_eof(playing));
        assert!(player.advance_on_eof(playing).is_none());
        let insert = resolve(&mut player, next, 2);
        assert_ne!(insert, playing);
        assert!(!player.follows_batch(&batch));
        playing = insert;
    }
    assert!(player.observe(playing, ended()));
    let Some(QueueAction::Open(back)) = player.advance_on_eof(playing) else {
        panic!("natural insert EOF must return to the sole user-selected file");
    };
    assert_eq!(back.path(), first.path());
    assert_ne!(back.id(), first.id());
    assert!(player.follows_batch(&batch) && player.queue_order().collect::<Vec<_>>() == [0]);
    assert!(player.advance_on_eof(playing).is_none() && player.observe(back.id(), ended()));
    assert!(
        player.advance_on_eof(back.id()).is_none() && player.step_queue(QueueStep::Next).is_none()
    );
}

#[test]
fn returning_to_a_single_registered_source_rechecks_its_grant() {
    let mut player = Player::default();
    let source = SourceBrowser::new(PROFILE, [key(1)]).unwrap();
    let first = player
        .play_source(&source, &source.row(0).unwrap())
        .unwrap();
    let anchor = resolve(&mut player, first, 1);
    player.play_next(anchor, PROFILE, &[key(4)]).unwrap();
    let request = resolving(player.step_queue(QueueStep::Next));
    let insert = resolve(&mut player, request, 4);
    assert!(player.observe(insert, ended()));
    let back = resolving(player.advance_on_eof(insert));
    assert_eq!(back.media(), key(1));
    assert_eq!(
        player
            .resolve_playlist(&back, &library(Some(1)), PlaylistGrant::Local(path(1)))
            .err(),
        Some(PlaylistError::Unavailable)
    );
    assert!(player.is_current(insert) && player.advance_on_eof(insert).is_none());
    let retry = player.retry_playlist().unwrap();
    let restored = resolve(&mut player, retry, 1);
    assert_ne!(restored, anchor);
    assert!(player.observe(restored, ended()) && player.advance_on_eof(restored).is_none());
}

#[test]
fn an_edit_during_an_insert_follows_the_occurrence_and_resume_omits_the_insert() {
    let mut list = list();
    let mut player = Player::default();
    let (second_copy, first_copy) = (list.select(2).unwrap(), list.select(0).unwrap());
    let request = player.play_playlist(&list, second_copy).unwrap();
    let anchor = resolve(&mut player, request, 1);
    player.play_next(anchor, PROFILE, &[key(4)]).unwrap();
    let request = resolving(player.step_queue(QueueStep::Next));
    let insert = resolve(&mut player, request, 4);
    let before = player.playlist_checkpoint().unwrap();
    list.move_before(second_copy, Some(first_copy.row)).unwrap();
    player.update_playlist(second_copy.version, &list).unwrap();
    let saved = player.playlist_checkpoint().unwrap();
    assert_eq!(
        (saved.selected, saved.selected.row),
        (list.select(0).unwrap(), second_copy.row)
    );
    assert!(player.play_playlist(&list, second_copy).is_err() && player.is_current(insert));
    let mut restarted = Player::default();
    assert!(restarted.resume_playlist(&list, before).is_err());
    let request = restarted.resume_playlist(&list, saved).unwrap();
    assert!(restarted.playlist_checkpoint().is_none());
    resolve(&mut restarted, request, 1);
    assert_eq!(restarted.playlist_checkpoint(), Some(saved));
    assert!(player.observe(insert, ended()));
    let next = resolving(player.advance_on_eof(insert));
    resolve(&mut player, next, 1);
    let resumed_next = resolving(restarted.step_queue(QueueStep::Next));
    resolve(&mut restarted, resumed_next, 1);
    for session in [&player, &restarted] {
        assert_eq!(
            session.playlist_checkpoint().unwrap().selected.row,
            first_copy.row
        );
        assert_eq!(session.queue_row(), Some(1));
    }
}

#[test]
fn a_duplicate_insert_does_not_borrow_the_directory_anchor_or_a_reordered_row() {
    let mut player = Player::default();
    let mut source = SourceBrowser::new(PROFILE, [key(1), key(1), key(2)]).unwrap();
    let selected = source.row(1).unwrap();
    let request = player.play_source(&source, &selected).unwrap();
    assert_eq!(player.source_target(&source), Some(1));
    let first = resolve(&mut player, request, 1);
    player.play_next(first, PROFILE, &[key(1)]).unwrap();
    let insert = resolving(player.step_queue(QueueStep::Next));
    assert_eq!(
        (player.source_target(&source), player.queue_target()),
        (None, Some(1))
    );
    resolve(&mut player, insert, 1);
    assert_eq!(player.source_target(&source), None);
    let back = resolving(player.step_queue(QueueStep::Previous));
    assert_eq!(player.source_target(&source), Some(1));
    resolve(&mut player, back, 1);
    source.reorder(&[RowId(2), RowId(1), RowId(3)]).unwrap();
    assert_eq!(source.row(1).unwrap().media(), selected.media());
    assert_eq!(player.source_target(&source), None);
    assert!(player.play_source(&source, &selected).is_err());
    let current = source.row(0).unwrap();
    let new = player.play_source(&source, &current).unwrap();
    assert_eq!(player.source_target(&source), Some(0));
    resolve(&mut player, new, 1);
}

#[test]
fn a_delivery_from_another_window_or_a_prior_local_filename_is_rejected() {
    let (mut a, mut b) = (Player::default(), Player::default());
    let list = list();
    let first = list.select(0).unwrap();
    let foreign = a.play_playlist(&list, first).unwrap();
    let own = b.play_playlist(&list, first).unwrap();
    assert_eq!(
        b.resolve_playlist(&foreign, &library(None), PlaylistGrant::Local(path(1)))
            .err(),
        Some(PlaylistError::Stale)
    );
    assert!(b.awaiting_playlist(&own));
    assert_eq!(
        b.resolve_playlist(&own, &library(None), PlaylistGrant::Local(path(2)))
            .err(),
        Some(PlaylistError::Stale)
    );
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
    assert!(p.awaiting_playlist(&next) && p.detach_playlist(list.version()));
    assert!(p.is_current(active) && !p.awaiting_playlist(&next));
    assert!(p.playlist_checkpoint().is_none() && p.step_queue(QueueStep::Next).is_none());
}

#[test]
fn recover_source_restores_confirmed_library_row_without_resetting_queue_or_inserts() {
    let mut player = Player::default();
    let mut source = SourceBrowser::new(PROFILE, [key(1), key(2), key(3)]).unwrap();
    let selected = source.row(1).unwrap();
    let request = player.play_source(&source, &selected).unwrap();
    let first = resolve(&mut player, request, 2);
    for _ in 0..3 {
        player.cycle_playback_mode();
    }
    assert_eq!(player.playback_mode(), PlaybackMode::Shuffle);
    let order = player.queue_order().collect::<Vec<_>>();
    player.play_next(first, PROFILE, &[key(3)]).unwrap();
    assert!(player.recover_source(&source, 1, path(2)).is_none());
    assert!(player.failed(first));
    let other = SourceBrowser::new(PROFILE, [key(1), key(2), key(3)]).unwrap();
    assert!(player.recover_source(&source, 0, path(2)).is_none());
    assert!(player.recover_source(&other, 1, path(2)).is_none());
    assert!(
        player
            .recover_source(&source, 1, PathBuf::from("relative.mp4"))
            .is_none()
    );
    let resumed = player.recover_source(&source, 1, path(2)).unwrap();
    assert_ne!(resumed.id(), first);
    assert_eq!(
        (resumed.path(), player.source_target(&source)),
        (path(2).as_path(), Some(1))
    );
    assert_eq!(player.queue_order().collect::<Vec<_>>(), order);
    assert_eq!(player.playback_mode(), PlaybackMode::Shuffle);
    assert!(player.recover_source(&source, 1, path(2)).is_none());
    assert!(player.observe(resumed.id(), ended()));
    assert!(
        matches!(player.advance_on_eof(resumed.id()), Some(QueueAction::Resolve(grant)) if grant.media() == key(3))
    );
    source.reorder(&[RowId(2), RowId(1), RowId(3)]).unwrap();
    assert!(player.recover_source(&source, 1, path(2)).is_none());
}

#[test]
fn a_slow_grant_for_a_duplicate_never_outranks_a_later_rewatch_in_another_window() {
    use crate::resume::{Control, Resume, Target};
    use iris_core::ProfileMode;
    use std::time::Duration;

    let list = list();
    let mut slow = Player::default();
    let mut current = Player::default();
    let first = slow.play_playlist(&list, list.select(2).unwrap()).unwrap();
    let other = current
        .play_playlist(&list, list.select(0).unwrap())
        .unwrap();
    let newer = resolve(&mut current, other, 1);
    let b = Target {
        mode: ProfileMode::Normal,
        session: 7,
        media: key(1),
        load: newer,
    };
    let mut resume = Resume::open(&current, b, |_| Ok::<_, ()>(None)).unwrap();
    let frame = |seconds| State {
        duration: Some(Duration::from_secs(1024)),
        position: Duration::from_secs(seconds),
        ..State::default()
    };
    let seek = resume.control(&current, b, Control::Seek).unwrap();
    assert!(current.observe(newer, frame(12)));
    assert!(resume.confirm(&current, b, seek).is_some());

    let late = slow
        .resolve_playlist(&first, &library(None), PlaylistGrant::Local(path(1)))
        .unwrap();
    let a = Target {
        load: late.id(),
        ..b
    };
    let opened = resume.opening(&slow, a, &late, |_| None).unwrap();
    assert!(slow.observe(a.load, frame(700)));
    assert_eq!(
        slow.playlist_checkpoint().unwrap().selected,
        list.select(2).unwrap()
    );
    assert!(resume.confirm(&slow, a, opened).is_none());
    assert_eq!(
        resume.preferred().unwrap().position,
        Duration::from_secs(12)
    );
}

#[test]
fn a_late_playlist_grant_preserves_the_newer_windows_media_keys() {
    use crate::{Action, Receipt, transport_target::TransportTargets};

    let list = list();
    let mut targets = TransportTargets::default();
    let mut slow = Player::default();
    let mut peer = Player::default();
    let pending = slow.play_playlist(&list, list.select(2).unwrap()).unwrap();
    let other = peer.open(path(1)).unwrap();
    targets.selected(&other);
    assert!(peer.observe(other.id(), State::default()));
    targets.observe(other.id(), peer.phase(), &[]);
    let pause = peer.command(Action::Toggle).unwrap();
    targets.submitted(pause);
    assert!(peer.observe(
        other.id(),
        State {
            paused: true,
            ..State::default()
        }
    ));
    targets.observe(other.id(), peer.phase(), &[Receipt::Applied(pause)]);
    let late = slow
        .resolve_playlist(&pending, &library(None), PlaylistGrant::Local(path(1)))
        .unwrap();
    targets.selected(&late);
    assert!(slow.observe(late.id(), State::default()));
    targets.observe(late.id(), slow.phase(), &[]);
    assert_eq!(targets.target(), Some(other.id()));
    assert_eq!(targets.playing_target(), None);
    targets.retire(other.id());
    assert_eq!(targets.playing_target(), Some(late.id()));
}

#[test]
fn failed_or_cancelled_non_insert_switch_restores_original_queue_and_clears_waiting() {
    let batch = LocalBatch::route([LocalInput::File(path(1)), LocalInput::File(path(2))]);
    let mut player = Player::default();
    let first = player.open_batch(&batch, 0).unwrap();
    assert!(player.observe(first.id(), State::default()));
    assert_eq!(player.toggle_loop(), PlaybackMode::Loop);

    // Attempt switching to a 1-row registered source whose resolution fails and is dropped.
    let single = SourceBrowser::new(PROFILE, [key(6)]).unwrap();
    let req = player
        .play_source(&single, &single.row(0).unwrap())
        .unwrap();
    assert_eq!(
        player
            .resolve_playlist(&req, &library(Some(6)), mat_grant(81, path(6)))
            .err(),
        Some(PlaylistError::Unavailable)
    );
    drop(req);

    // Original local batch, Loop mode, play_next and EOF must remain intact.
    assert!(
        player.follows_batch(&batch),
        "failed switch must not destroy original local batch"
    );
    assert_eq!(player.queue_row(), Some(0));
    assert_eq!(player.queue_target(), Some(0));
    assert_eq!(player.playback_mode(), PlaybackMode::Loop);
    assert!(
        player.play_next(first.id(), PROFILE, &[key(4)]).is_ok(),
        "play_next must not stay blocked after non-insert request failure"
    );
    assert!(player.observe(first.id(), ended()));
    let next = resolving(player.advance_on_eof(first.id()));
    assert_eq!(next.media(), key(4));
}

#[test]
fn failed_or_cancelled_same_queue_step_clears_waiting_and_keeps_eof_loop_and_play_next() {
    let mut player = Player::default();
    let list = list();
    let start = player
        .play_playlist(&list, list.select(0).unwrap())
        .unwrap();
    let active = resolve(&mut player, start, 1);
    assert_eq!(player.toggle_loop(), PlaybackMode::Loop);

    // Step to row 1 (key 2) and fail/cancel the request.
    let pending = resolving(player.step_queue(QueueStep::Next));
    assert_eq!(pending.media(), key(2));
    assert_eq!(
        player
            .resolve_playlist(&pending, &library(Some(2)), PlaylistGrant::Local(path(2)))
            .err(),
        Some(PlaylistError::Unavailable)
    );
    drop(pending);

    // Waiting must clear, cursor must stay on confirmed row 0, and Loop/play_next must work.
    assert!(player.observe(active, State::default()));
    assert_eq!(player.queue_row(), Some(0));
    assert_eq!(player.queue_target(), Some(0));
    assert!(
        player.play_next(active, PROFILE, &[key(4)]).is_ok(),
        "play_next must work after same-queue step failure"
    );
    let insert = resolving(player.step_queue(QueueStep::Next));
    drop(insert);
    assert!(player.observe(active, ended()));
    assert!(
        player.advance_on_eof(active).is_some(),
        "EOF/Loop must not stay blocked after failed step"
    );
}

#[test]
fn appending_to_playlist_during_resolution_clears_waiting_without_retry_playlist() {
    let mut player = Player::default();
    let mut list = list();
    let start = player
        .play_playlist(&list, list.select(0).unwrap())
        .unwrap();
    let active = resolve(&mut player, start, 1);

    // Step to row 1 (non-insert); while resolving, append a row (keeps both row 0 and row 1).
    let stale = resolving(player.step_queue(QueueStep::Next));
    let base = list.version();
    list.insert_before(base, None, vec![Track::from(key(5))])
        .unwrap();
    player.update_playlist(base, &list).unwrap();

    assert!(!player.awaiting_playlist(&stale));
    assert_eq!(
        player
            .resolve_playlist(&stale, &library(None), PlaylistGrant::Local(path(2)))
            .err(),
        Some(PlaylistError::Stale)
    );
    assert!(
        player.play_next(active, PROFILE, &[key(4)]).is_ok(),
        "update_playlist must not leave waiting stuck on Weak::new()"
    );
    assert!(player.observe(active, ended()));
    let next = resolving(player.advance_on_eof(active));
    assert_eq!(next.media(), key(4));
}

#[test]
fn editing_playlist_during_resolution_invalidates_stale_request_and_clears_waiting_without_retry() {
    // Subcase A: editing playlist (including removing pending non-current row) during step.
    let mut player = Player::default();
    let mut list = list(); // [RowId(1):1, RowId(2):2, RowId(3):1, RowId(4):3]
    let start = player
        .play_playlist(&list, list.select(0).unwrap())
        .unwrap();
    let active = resolve(&mut player, start, 1);

    let stale = resolving(player.step_queue(QueueStep::Next));
    assert_eq!(stale.media(), key(2));
    let base = list.version();
    // Remove row 1 (the pending target, NOT the playing row 0).
    list.remove(list.select(1).unwrap()).unwrap();
    player.update_playlist(base, &list).unwrap();

    assert!(!player.awaiting_playlist(&stale));
    assert_eq!(
        player
            .resolve_playlist(&stale, &library(None), PlaylistGrant::Local(path(2)))
            .err(),
        Some(PlaylistError::Stale)
    );
    // Playing row 0 is still in the list; queue must stay attached and waiting must be cleared.
    assert_eq!(player.queue_row(), Some(0));
    assert_eq!(player.queue_target(), Some(0));
    assert!(
        player.play_next(active, PROFILE, &[key(4)]).is_ok(),
        "play_next must not hang after update_playlist during resolution"
    );
    // Subcase B: editing playlist while a play_next insert is resolving.
    let stale_insert = resolving(player.step_queue(QueueStep::Next));
    assert_eq!(stale_insert.media(), key(4));
    let base = list.version();
    list.insert_before(base, None, vec![Track::from(key(5))])
        .unwrap();
    player.update_playlist(base, &list).unwrap();

    assert!(!player.awaiting_playlist(&stale_insert));
    assert_eq!(
        player
            .resolve_playlist(&stale_insert, &library(None), PlaylistGrant::Local(path(4)))
            .err(),
        Some(PlaylistError::Stale)
    );
    assert!(
        player.play_next(active, PROFILE, &[key(5)]).is_ok(),
        "play_next must not hang after update_playlist during insert resolution"
    );
    assert!(player.observe(active, ended()));
    let next = resolving(player.advance_on_eof(active));
    assert_eq!(next.media(), key(5));
}

#[test]
fn non_insert_rejection_cancel_and_eof_controls_behave_without_loops() {
    // 1. Explicit reject_playlist & cancel_playlist on non-insert switch restore
    //    the original source queue and re-enable recover_source & Loop/EOF.
    let mut player = Player::default();
    let src_a = SourceBrowser::new(PROFILE, [key(1), key(2)]).unwrap();
    let src_b = SourceBrowser::new(PROFILE, [key(3)]).unwrap();
    let open_a = player.play_source(&src_a, &src_a.row(0).unwrap()).unwrap();
    let id_a = resolve(&mut player, open_a, 1);
    assert_eq!(player.source_target(&src_a), Some(0));

    // Switch to src_b then reject explicitly.
    let req_b = player.play_source(&src_b, &src_b.row(0).unwrap()).unwrap();
    assert!(player.waiting_playlist());
    assert_eq!(player.source_target(&src_b), Some(0));
    assert_eq!(player.source_target(&src_a), None);
    assert!(player.reject_playlist(&req_b));
    assert!(!player.reject_playlist(&req_b));
    assert!(!player.waiting_playlist());
    assert_eq!(player.source_target(&src_a), Some(0));
    assert_eq!(player.queue_row(), Some(0));

    // Switch to src_b then cancel synchronously (simulating stop_slideshow).
    let req_b2 = player.play_source(&src_b, &src_b.row(0).unwrap()).unwrap();
    assert!(player.cancel_playlist());
    assert!(!player.cancel_playlist());
    assert!(!player.awaiting_playlist(&req_b2));
    assert_eq!(
        player
            .resolve_playlist(&req_b2, &library(None), PlaylistGrant::Local(path(3)))
            .err(),
        Some(PlaylistError::Stale)
    );
    assert_eq!(player.source_target(&src_a), Some(0));

    // Failure of current load after cancelled switch can still recover_source.
    assert!(player.failed(id_a));
    let recovered = player.recover_source(&src_a, 0, path(1)).unwrap();
    assert!(player.observe(recovered.id(), State::default()));

    // 2. EOF-initiated non-insert failure does NOT infinite-loop on the same EOF,
    //    and re-arms normally once the load leaves EOF (e.g. Replay).
    assert!(player.observe(recovered.id(), ended()));
    let eof_next = resolving(player.advance_on_eof(recovered.id()));
    assert_eq!(eof_next.media(), key(2));
    assert!(player.reject_playlist(&eof_next));
    assert!(!player.waiting_playlist());
    assert_eq!(player.source_target(&src_a), Some(0));
    assert!(
        player.advance_on_eof(recovered.id()).is_none(),
        "already-consumed EOF must not infinite-loop retrying failed row"
    );
    assert!(player.observe(recovered.id(), State::default()));
    assert_eq!(player.toggle_loop(), PlaybackMode::Loop);
    assert!(player.observe(recovered.id(), ended()));
    assert!(matches!(
        player.advance_on_eof(recovered.id()),
        Some(QueueAction::Replay)
    ));
}

#[test]
fn editing_a_pending_playlist_invalidates_stale_request_without_corrupting_active_batch() {
    let batch = LocalBatch::route([LocalInput::File(path(1)), LocalInput::File(path(2))]);
    let mut player = Player::default();
    let active = player.open_batch(&batch, 0).unwrap();
    assert!(player.observe(active.id(), State::default()));

    // Start switching from local batch to named playlist P(v1).
    let mut list = list();
    let base = list.version();
    let pending = player
        .play_playlist(&list, list.select(0).unwrap())
        .unwrap();
    assert!(player.waiting_playlist());
    assert!(!player.follows_batch(&batch));

    // Edit P(v1) -> P(v2) while pending is still resolving.
    list.insert_before(base, None, vec![Track::from(key(5))])
        .unwrap();
    assert_eq!(
        player.update_playlist(base, &list).err(),
        Some(PlaylistError::Stale)
    );
    // Stale pending P(v1) must be invalidated and original local batch restored.
    assert!(!player.waiting_playlist());
    assert!(!player.awaiting_playlist(&pending));
    assert_eq!(
        player
            .resolve_playlist(&pending, &library(None), PlaylistGrant::Local(path(1)))
            .err(),
        Some(PlaylistError::Stale)
    );
    assert!(player.follows_batch(&batch));
    assert_eq!(player.queue_row(), Some(0));
    assert!(player.observe(active.id(), ended()));
    let Some(QueueAction::Open(next)) = player.advance_on_eof(active.id()) else {
        panic!("original local batch must advance on EOF");
    };
    assert_eq!(next.path(), path(2));
}

#[test]
fn ir037_can_step_queue_tracks_single_row_play_next_inserts_and_sole_anchor() {
    let mut player = Player::default();
    assert!(!player.can_step_queue(QueueStep::Previous));
    assert!(!player.can_step_queue(QueueStep::Next));

    // Single-row local queue without inserts: neither direction is reachable.
    let single = LocalBatch::route([LocalInput::File(path(1))]);
    let anchor = player.open_batch(&single, 0).unwrap();
    assert!(player.observe(anchor.id(), State::default()));
    assert!(!player.can_step_queue(QueueStep::Previous));
    assert!(!player.can_step_queue(QueueStep::Next));

    // Queue a play_next insert on the 1-row main queue: Next enters the insert,
    // while Previous remains disabled while still on the sole anchor.
    player.play_next(anchor.id(), PROFILE, &[key(2)]).unwrap();
    assert_eq!(player.queue_order().len(), 1);
    assert!(!player.can_step_queue(QueueStep::Previous));
    assert!(player.can_step_queue(QueueStep::Next));

    // Stepping Next stages/enters the insert: now BOTH Previous (anchor) and
    // Next (sole_anchor return) are reachable.
    let insert_req = resolving(player.step_queue(QueueStep::Next));
    assert!(player.can_step_queue(QueueStep::Previous));
    assert!(player.can_step_queue(QueueStep::Next));
    let insert_id = resolve(&mut player, insert_req, 2);
    assert!(player.is_current(insert_id));
    assert!(player.can_step_queue(QueueStep::Previous));
    assert!(player.can_step_queue(QueueStep::Next));

    // Stepping Previous from insert 0 returns to the sole anchor while keeping
    // the insert queued ahead: Previous is disabled, Next can re-enter it.
    let Some(QueueAction::Open(back)) = player.step_queue(QueueStep::Previous) else {
        panic!("expected return to sole anchor");
    };
    assert_eq!(back.path(), path(1));
    assert!(player.observe(back.id(), State::default()));
    assert!(!player.can_step_queue(QueueStep::Previous));
    assert!(player.can_step_queue(QueueStep::Next));

    // Re-entering the insert and stepping Next past the end clears inserts and
    // returns to the sole anchor with neither direction reachable.
    let again = resolving(player.step_queue(QueueStep::Next));
    let _ = resolve(&mut player, again, 2);
    assert!(player.can_step_queue(QueueStep::Previous));
    assert!(player.can_step_queue(QueueStep::Next));
    let Some(QueueAction::Open(done)) = player.step_queue(QueueStep::Next) else {
        panic!("expected return to sole anchor after finishing insert");
    };
    assert_eq!(done.path(), path(1));
    assert!(player.observe(done.id(), State::default()));
    assert!(!player.can_step_queue(QueueStep::Previous));
    assert!(!player.can_step_queue(QueueStep::Next));

    // Multi-row queue allows both directions.
    let pair = LocalBatch::route([LocalInput::File(path(1)), LocalInput::File(path(2))]);
    let open = player.open_batch(&pair, 0).unwrap();
    assert!(player.observe(open.id(), State::default()));
    assert!(player.can_step_queue(QueueStep::Previous));
    assert!(player.can_step_queue(QueueStep::Next));
}
