use iris_app::{
    LoadId, LocalBatch, LocalInput, OpenIntent, OpenRequest, Phase, PlaybackMode, Player,
    QueueAction, QueueStep, State,
};
use std::path::Path;

fn files<const N: usize>(paths: [&str; N]) -> LocalBatch {
    LocalBatch::route(paths.map(|path| LocalInput::File(path.into())))
}

#[test]
fn a_mixed_gesture_keeps_the_first_picture_and_restores_its_kind_after_selection() {
    let mut batch = files(["deck.pdf", "frame.png", "clip.mp4", "clip.srt", "song.flac"]);
    assert_eq!(batch.playback(), Some(Path::new("frame.png")));
    assert_eq!(batch.items()[1].intent(), OpenIntent::Play);
    assert_eq!(
        batch.items()[3].intent(),
        OpenIntent::Subtitle { media: Some(2) }
    );
    assert_eq!(batch.select_media(2), Some(Path::new("clip.mp4")));
    assert_eq!(batch.items()[1].intent(), OpenIntent::Image);
    assert_eq!(batch.select_media(1), Some(Path::new("frame.png")));
    assert_eq!(batch.items()[2].intent(), OpenIntent::Media);
}

fn opening(action: Option<QueueAction>) -> OpenRequest {
    let Some(QueueAction::Open(request)) = action else {
        panic!("expected a fresh load")
    };
    request
}

fn eof(player: &mut Player, id: LoadId) -> Option<QueueAction> {
    assert!(player.observe(
        id,
        State {
            ended: true,
            ..State::default()
        }
    ));
    player.advance_on_eof(id)
}

#[test]
fn duplicate_paths_and_late_callbacks_do_not_move_the_committed_row() {
    let batch = files(["intro.pdf", "a.mp4", "a.srt", "b.mp3", "a.mp4"]);
    let mut player = Player::default();
    assert_eq!(batch.start_row(), Some(1));
    let first = player.open_batch(&batch, 1).unwrap();
    assert_eq!(player.queue_target(), Some(1));
    assert_eq!(player.queue_row(), None);
    assert!(player.advance_on_eof(first.id()).is_none());
    assert!(player.observe(first.id(), State::default()));
    assert_eq!(player.queue_row(), Some(1));
    assert!(player.open_batch(&batch, 2).is_none());
    assert!(player.open_batch(&batch, usize::MAX).is_none());
    assert!(player.is_current(first.id()));
    let second = opening(eof(&mut player, first.id()));
    assert_eq!(second.path(), Path::new("b.mp3"));
    assert_eq!(player.queue_row(), Some(1));
    assert_eq!(player.queue_target(), Some(3));
    assert!(player.advance_on_eof(first.id()).is_none());
    let last = opening(eof(&mut player, second.id()));
    assert_eq!(last.path(), first.path());
    assert_ne!(first.id(), last.id());
    assert!(!player.observe(
        first.id(),
        State {
            ended: true,
            ..State::default()
        }
    ));
    assert!(!player.failed(second.id()));
    assert_eq!(player.queue_row(), Some(3));
    assert!(player.observe(last.id(), State::default()));
    assert!(player.advance_on_eof(first.id()).is_none());
    assert_eq!(player.queue_row(), Some(4));
    assert!(eof(&mut player, last.id()).is_none());
    assert_eq!(player.phase(), Phase::Ended);
    assert_eq!(player.cycle_playback_mode(), PlaybackMode::RepeatAll);
    assert!(eof(&mut player, last.id()).is_none());
    assert!(player.observe(last.id(), State::default()));
    assert!(player.observe(
        last.id(),
        State {
            ended: true,
            ..State::default()
        }
    ));
    assert!(player.advance_on_eof(first.id()).is_none());
    let wrapped = opening(player.advance_on_eof(last.id()));
    assert_eq!(wrapped.path(), first.path());
    assert_eq!(player.queue_target(), Some(1));
    assert_ne!(wrapped.id(), last.id());
}

#[test]
fn a_failed_switch_keeps_both_the_successful_row_and_the_manual_navigation_target() {
    let batch = files(["a.mp4", "bad.mp4", "b.mp4"]);
    let mut player = Player::default();
    let first = player.open_batch(&batch, 0).unwrap();
    let bad = opening(eof(&mut player, first.id()));
    assert!(player.failed(bad.id()));
    assert_eq!(player.phase(), Phase::Failed);
    assert_eq!(player.queue_row(), Some(0));
    assert_eq!(player.queue_target(), Some(1));
    assert!(!player.failed(bad.id()));
    assert!(!player.observe(bad.id(), State::default()));
    assert!(player.advance_on_eof(bad.id()).is_none());
    let next = opening(player.step_queue(QueueStep::Next));
    assert_eq!(next.path(), Path::new("b.mp4"));
    assert!(player.observe(next.id(), State::default()));
    assert_eq!(player.queue_row(), Some(2));
    assert!(player.close());
    assert!(player.step_queue(QueueStep::Previous).is_none());
    assert!(player.open_batch(&batch, 1).is_none());
    assert_eq!(player.queue_target(), None);
    assert_eq!(player.queue_row(), None);
}

#[test]
fn directory_rows_never_join_explicit_inputs_or_another_directory() {
    let mut batch = LocalBatch::route([
        LocalInput::Listed("one/pic.jpg".into()),
        LocalInput::Listed("one/song.mp3".into()),
        LocalInput::Listed("two/b.mp4".into()),
        LocalInput::File("one/x.mp4".into()),
        LocalInput::File("two/y.png".into()),
        LocalInput::Listed("one/read.pdf".into()),
    ]);
    assert_eq!(batch.start_row(), Some(3));
    let mut player = Player::default();
    let first = player.open_batch(&batch, 3).unwrap();
    assert_eq!(player.playback_mode(), PlaybackMode::Next);
    let next = opening(eof(&mut player, first.id()));
    assert_eq!(next.path(), Path::new("two/y.png"));
    assert!(eof(&mut player, next.id()).is_none());
    assert_eq!(batch.select_media(0), Some(Path::new("one/pic.jpg")));
    assert_eq!(batch.start_row(), Some(0));
    player.open_batch(&batch, 0).unwrap();
    assert_eq!(player.playback_mode(), PlaybackMode::Pause);
    assert_eq!(player.queue_row(), None);
    let adjacent = opening(player.step_queue(QueueStep::Previous));
    assert_eq!(adjacent.path(), Path::new("one/song.mp3"));
    assert_eq!(player.queue_target(), Some(1));
    let photo = opening(player.step_queue(QueueStep::Next));
    assert_eq!(photo.path(), Path::new("one/pic.jpg"));
    assert!(!player.observe(adjacent.id(), State::default()));
    assert!(player.observe(photo.id(), State::default()));
    assert_eq!(player.queue_row(), Some(0));
    player.open("single.mp4".into()).unwrap();
    assert_eq!(player.queue_target(), None);
    assert!(player.step_queue(QueueStep::Next).is_none());
}

#[test]
fn single_file_modes_pause_replay_once_and_restore_the_interrupted_mode() {
    use PlaybackMode::*;
    let mut player = Player::default();
    let batch = files(["a.jpg", "a.srt"]);
    assert_eq!(
        batch.items()[1].intent(),
        OpenIntent::Subtitle { media: None }
    );
    let id = player.open_batch(&batch, 0).unwrap().id();
    assert_eq!(player.playback_mode(), Pause);
    assert!(eof(&mut player, id).is_none());
    assert_eq!(player.toggle_loop(), Loop);
    assert!(eof(&mut player, id).is_none());
    assert!(player.observe(id, State::default()));
    assert!(matches!(eof(&mut player, id), Some(QueueAction::Replay)));
    assert!(eof(&mut player, id).is_none());
    assert_eq!(player.toggle_loop(), Pause);
    for mode in [Next, RepeatAll, Loop, Shuffle, Pause] {
        assert_eq!(player.cycle_playback_mode(), mode);
        assert!(player.observe(id, State::default()));
        assert_eq!(
            matches!(eof(&mut player, id), Some(QueueAction::Replay)),
            matches!(mode, RepeatAll | Loop | Shuffle)
        );
        assert!(player.advance_on_eof(id).is_none());
    }
}

#[test]
fn shuffle_visits_every_row_once_per_round_and_never_repeats_at_the_seam() {
    use PlaybackMode::*;
    let mut player = Player::default();
    let batch = files(["a.jpg", "b.mp4", "b.mp4", "c.mp4", "d.mp4"]);
    let mut id = player.open_batch(&batch, 2).unwrap().id();
    assert_eq!(player.cycle_playback_mode(), RepeatAll);
    assert_eq!(player.cycle_playback_mode(), Loop);
    assert_eq!(player.cycle_playback_mode(), Shuffle);
    let mut previous = None;
    for _ in 0..4 {
        let mut visited = [false; 5];
        for _ in 0..5 {
            let row = player.queue_target().unwrap();
            assert_ne!(previous, Some(row));
            assert!(!visited[row]);
            visited[row] = true;
            previous = Some(row);
            assert_eq!(player.toggle_loop(), Loop);
            assert_eq!(player.toggle_loop(), Shuffle);
            id = opening(eof(&mut player, id)).id();
        }
        assert!(visited.into_iter().all(|seen| seen));
    }
    let row = player.queue_target().unwrap();
    assert_eq!(player.cycle_playback_mode(), Pause);
    assert_eq!(player.queue_target(), Some(row));
    assert!(player.observe(id, State::default()));
    let previous = opening(player.step_queue(QueueStep::Previous));
    let original = (row + 4) % 5;
    assert_eq!(player.queue_target(), Some(original));
    assert_eq!(Some(previous.path()), batch.items()[original].path());
}

#[test]
fn a_chosen_mode_applies_at_once_and_choosing_it_again_changes_nothing() {
    use PlaybackMode::*;
    let mut player = Player::default();
    let batch = files(["a.mp4", "b.mp4", "c.mp4", "d.mp4"]);
    let mut id = player.open_batch(&batch, 1).unwrap().id();
    player.set_playback_mode(Shuffle);
    let mut visited = vec![player.queue_target().unwrap()];
    for _ in 0..3 {
        // A repeated choice must not reshuffle the rows still to come.
        player.set_playback_mode(Shuffle);
        player.set_playback_mode(Loop);
        assert_eq!(player.playback_mode(), Loop);
        player.set_playback_mode(Shuffle);
        assert_eq!(player.playback_mode(), Shuffle);
        id = opening(eof(&mut player, id)).id();
        visited.push(player.queue_target().unwrap());
    }
    visited.sort_unstable();
    assert_eq!(visited, [0, 1, 2, 3]);

    let row = player.queue_target().unwrap();
    player.set_playback_mode(Pause);
    assert_eq!(player.queue_target(), Some(row));
    assert!(eof(&mut player, id).is_none());
    player.set_playback_mode(RepeatAll);
    assert!(player.observe(id, State::default()));
    opening(eof(&mut player, id));
    assert_eq!(player.queue_target(), Some((row + 1) % 4));
}

#[test]
fn row_selection_preserves_queue_state_only_in_the_same_gesture() {
    let paths = ["a.mp4", "b.mp4", "a.mp4"];
    let mut batch = files(paths);
    let mut player = Player::default();
    let first = player.open_batch(&batch, 0).unwrap();
    assert!(player.observe(first.id(), State::default()));
    assert_eq!(player.toggle_loop(), PlaybackMode::Loop);
    assert_eq!(batch.select_media(2), Some(Path::new("a.mp4")));
    let selected = player.open_batch(&batch, 2).unwrap();
    assert!(player.failed(selected.id()));
    assert_eq!(player.queue_row(), Some(0));
    assert_eq!(player.queue_target(), Some(2));
    assert_eq!(player.playback_mode(), PlaybackMode::Loop);
    let replacement = player.open_batch(&files(paths), 2).unwrap();
    assert_eq!(player.queue_row(), None);
    assert_eq!(player.queue_target(), Some(2));
    assert_eq!(player.playback_mode(), PlaybackMode::Next);
    assert!(player.failed(replacement.id()));
    assert!(player.queue_row().is_none());
    assert_eq!(
        opening(player.step_queue(QueueStep::Previous)).path(),
        Path::new("b.mp4")
    );
}

#[test]
fn a_replaced_browser_does_not_stop_the_queue_or_revive_superseded_loads() {
    let mut player = Player::default();
    let first = player
        .open_batch(&files(["a.mp4", "skip.pdf", "b.mp4", "a.mp4"]), 0)
        .unwrap();
    // An empty or browsing-only selection cannot replace an opening load.
    assert!(player.open_batch(&files(["readme.txt"]), 0).is_none());
    assert!(player.advance_on_eof(first.id()).is_none());
    assert_eq!(player.queue_row(), None);
    // A very short clip may first be observed already at EOF.
    let auto = opening(eof(&mut player, first.id()));
    assert_eq!(auto.path(), Path::new("b.mp4"));
    assert_eq!(player.queue_row(), Some(0));
    assert_eq!(player.queue_target(), Some(2));
    let manual = opening(player.step_queue(QueueStep::Next));
    assert_eq!(manual.path(), first.path());
    assert_ne!(manual.id(), first.id());
    assert!(!player.failed(auto.id()));
    assert!(!player.observe(first.id(), State::default()));
    assert!(player.advance_on_eof(first.id()).is_none());
    assert_eq!(player.queue_row(), Some(0));
    assert_eq!(player.queue_target(), Some(3));
    assert!(eof(&mut player, manual.id()).is_none());
    assert_eq!(player.queue_row(), Some(3));
    assert_eq!(player.phase(), Phase::Ended);
}
