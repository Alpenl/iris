//! Only the media clock is supplied by the test. Both players, the normal
//! queue, attachment selection and process media-control rules are real.
use super::{Edit, Feed, View};
use crate::{
    Action, LoadId, LocalBatch, LocalInput, Phase, Player, QueueAction, QueueStep, Receipt, State,
    transport_target::{PauseState, TransportTargets},
};
use std::time::Duration;

fn playing(targets: &mut TransportTargets, file: &str) -> (Player, LoadId) {
    let mut window = Player::default();
    let request = window.open(file.into()).unwrap();
    let id = request.id();
    targets.selected(&request);
    assert!(window.observe(id, State::default()));
    targets.observe(id, window.phase(), &[]);
    (window, id)
}

#[test]
fn returning_before_a_delayed_key_cannot_redirect_it_to_the_prior_binding() {
    let mut targets = TransportTargets::default();
    let (_peer, original) = playing(&mut targets, "music.wav");
    let mut clip = Player::default();
    let attachment_open = clip.open("pulse.wav".into()).unwrap();
    let attachment = attachment_open.id();
    targets.selected(&attachment_open);
    // A local key can arrive while the new player awaits its first frame.
    let captured = targets.selection();
    assert_eq!(targets.target(), Some(original));
    assert!(clip.observe(attachment, State::default()));
    targets.observe(attachment, clip.phase(), &[]);
    assert_eq!(targets.target(), Some(attachment));
    assert!(clip.close());
    targets.retire(attachment);
    assert_eq!(targets.target(), Some(original));
    assert_ne!(targets.selection(), captured);
}

#[test]
fn media_key_follows_the_resumed_queue_unless_a_newer_window_won() {
    for newer_command in [false, true] {
        for clock_first in [false, true] {
            let mut targets = TransportTargets::default();
            let (mut peer, older) = playing(&mut targets, "older.wav");
            let batch = LocalBatch::route(
                ["music.wav", "next.wav"].map(|path| LocalInput::File(path.into())),
            );
            let mut music = Player::default();
            let source_open = music.open_batch(&batch, 0).unwrap();
            let source = source_open.id();
            targets.selected(&source_open);
            let mut clock = State {
                position: Duration::from_secs(35),
                ..State::default()
            };
            assert!(music.observe(source, clock));
            targets.observe(source, music.phase(), &[]);
            assert_eq!(targets.playing_target(), Some(source));
            let pause = music.command(Action::Toggle).unwrap();
            assert!(targets.interrupt(pause));
            clock.paused = true;
            assert!(music.observe(source, clock));
            targets.observe(source, music.phase(), &[Receipt::Applied(pause)]);
            let (mut clip, attachment) = playing(&mut targets, "pulse.wav");
            assert_eq!(targets.target(), Some(attachment));
            assert!(clip.close());
            targets.retire(attachment);
            // The original queue is paused until the attachment worker exits.
            assert_eq!(targets.playing_target(), Some(older));
            assert!(targets.resume(pause));
            let restore = music.command(Action::Toggle).unwrap();
            targets.resuming(restore);
            if newer_command {
                let manual = peer.command(Action::Toggle).unwrap();
                targets.submitted(manual);
                assert!(peer.observe(
                    older,
                    State {
                        paused: true,
                        ..State::default()
                    }
                ));
                targets.observe(older, peer.phase(), &[Receipt::Applied(manual)]);
                assert_eq!(targets.target(), Some(older));
            }
            let reply = [Receipt::Applied(restore)];
            clock.paused = !clock_first;
            assert!(music.observe(source, clock));
            targets.observe(
                source,
                music.phase(),
                if clock_first { &[] } else { &reply },
            );
            assert!(targets.transitioning(source));
            assert_eq!(targets.target(), Some(older));
            clock.paused = false;
            assert!(music.observe(source, clock));
            targets.observe(
                source,
                music.phase(),
                if clock_first { &reply } else { &[] },
            );
            assert!(!targets.transitioning(source));
            let owner = if newer_command { older } else { source };
            assert_eq!(targets.target(), Some(owner));
            assert_eq!(music.state().position, Duration::from_secs(35));
            assert_eq!(music.queue_row(), Some(0));

            let Some(QueueAction::Open(next)) = music.step_queue(QueueStep::Next) else {
                panic!("the original queue was replaced");
            };
            targets.advance(Some(source), next.id());
            assert!(music.observe(next.id(), State::default()));
            targets.observe(next.id(), music.phase(), &[]);
            assert_eq!(
                targets.target(),
                Some(if newer_command { older } else { next.id() })
            );
            let settled = targets.selection();
            targets.observe(source, Phase::Ended, &[Receipt::Applied(restore)]);
            targets.observe(attachment, Phase::Playing, &[]);
            assert_eq!(targets.selection(), settled);
        }
    }
}

#[test]
fn opening_a_replacement_queue_during_a_sample_expires_the_old_return() {
    let mut targets = TransportTargets::default();
    let (mut music, prior) = playing(&mut targets, "song.wav");
    let pause = music.command(Action::Toggle).unwrap();
    assert!(targets.interrupt(pause));
    assert!(music.observe(
        prior,
        State {
            paused: true,
            ..State::default()
        }
    ));
    targets.observe(prior, music.phase(), &[Receipt::Applied(pause)]);
    assert_eq!(targets.pause_state(pause), PauseState::Confirmed);
    let (mut clip, attachment) = playing(&mut targets, "pulse.wav");

    // Deliberately reopen the same path as a member of a different queue.
    let replacement = LocalBatch::route(
        ["song.wav", "replacement.wav"].map(|path| LocalInput::File(path.into())),
    );
    let current_open = music.open_batch(&replacement, 0).unwrap();
    let current = current_open.id();
    assert_ne!(prior, current);
    targets.retire(prior);
    targets.selected(&current_open);
    assert!(music.observe(current, State::default()));
    targets.observe(current, music.phase(), &[]);
    let expected = targets.selection();
    assert_eq!(targets.playing_target(), Some(current));
    assert!(clip.observe(
        attachment,
        State {
            ended: true,
            ..State::default()
        }
    ));
    targets.observe(attachment, clip.phase(), &[]);
    assert!(clip.close());
    targets.retire(attachment);
    assert!(!targets.resume(pause));
    assert_eq!(targets.pause_state(pause), PauseState::Invalid);
    assert!(!music.observe(
        prior,
        State {
            ended: true,
            ..State::default()
        }
    ));
    assert_eq!(
        targets.observe(prior, Phase::Paused, &[Receipt::Applied(pause)]),
        None
    );
    assert_eq!(targets.selection(), expected);
    let Some(QueueAction::Open(next)) = music.step_queue(QueueStep::Next) else {
        panic!("replacement queue was lost");
    };
    assert_eq!(next.path(), std::path::Path::new("replacement.wav"));
}

#[test]
fn browsing_two_views_does_not_replace_music_or_resume_a_manually_paused_session() {
    for user_paused in [false, true] {
        let mut targets = TransportTargets::default();
        let batch = LocalBatch::route(
            ["track-a.wav", "track-b.wav"].map(|name| LocalInput::File(name.into())),
        );
        let mut music = Player::default();
        let original_open = music.open_batch(&batch, 0).unwrap();
        let original = original_open.id();
        targets.selected(&original_open);
        let mut clock = State {
            position: Duration::from_secs(28),
            duration: Some(Duration::from_secs(123)),
            ..State::default()
        };
        assert!(music.observe(original, clock));
        targets.observe(original, music.phase(), &[]);
        let mut source = Feed::new(1, 1);
        let mut panes = [View::new(&source), View::new(&source)];
        panes[1].select(source.rows()[7]);
        panes[1].next_attachment(&source);
        panes[1].remember_top(&source, 7, 14.);
        let origin = panes[1].return_point();
        let selected = origin.locator(&source).unwrap();
        let before_reading = targets.selection();
        panes[1].expanded = Some(8);
        let preview = panes[1].expanded_locator(&source).unwrap();
        panes[1]
            .keep_draft(&source, selected, "first edit")
            .unwrap();
        assert_eq!(panes[1].preview_index(&source, preview), Some(7));
        assert_eq!(targets.selection(), before_reading);
        // Reading and focus changes do not acquire the media key.
        for paused in [true, false] {
            assert_eq!(targets.target(), Some(original));
            let cmd = music.command(Action::Toggle).unwrap();
            targets.submitted(cmd);
            clock.paused = paused;
            assert!(music.observe(original, clock));
            targets.observe(original, music.phase(), &[Receipt::Applied(cmd)]);
        }
        let pause = music.command(Action::Toggle).unwrap();
        assert!(targets.interrupt(pause));
        assert_eq!(targets.pause_state(pause), PauseState::Waiting);
        clock.paused = true;
        assert!(music.observe(original, clock));
        targets.observe(original, music.phase(), &[Receipt::Applied(pause)]);
        assert_eq!(targets.pause_state(pause), PauseState::Confirmed);
        let mut attachment = Player::default();
        let clip_open = attachment.open("pulse.wav".into()).unwrap();
        let clip = clip_open.id();
        assert_ne!(clip, original);
        targets.selected(&clip_open);
        assert!(attachment.observe(clip, State::default()));
        targets.observe(clip, attachment.phase(), &[]);
        assert_eq!(targets.target(), Some(clip));
        assert!(music.is_current(original));
        assert_eq!(music.queue_row(), Some(0));
        if user_paused {
            let manual = attachment.command(Action::Toggle).unwrap();
            targets.submitted(manual);
            targets.abandon(pause);
            assert!(attachment.observe(
                clip,
                State {
                    paused: true,
                    ..State::default()
                }
            ));
            targets.observe(clip, attachment.phase(), &[Receipt::Applied(manual)]);
        }
        let before_browsing = targets.selection();
        panes[1]
            .keep_draft(&source, selected, "edited while listening")
            .unwrap();
        panes[1].select(source.rows()[14]);
        panes[1].save(&source);
        panes[1].expanded = Some(15);
        let late = panes[1].expanded_locator(&source).unwrap();
        for edit in [Edit::Prepend, Edit::SwapAttachments, Edit::Reverse] {
            source.edit(source.version(), edit, &mut panes).unwrap();
            assert_eq!(panes[1].preview_index(&source, preview), None);
            assert_eq!(panes[1].preview_index(&source, late), source.index(15));
            assert_eq!(targets.selection(), before_browsing);
        }
        assert!(attachment.close());
        targets.retire(clip);
        let at = panes[1].back(&source, selected, &origin).unwrap();
        assert_eq!(source.rows()[at].occurrence, 8);
        assert_eq!(panes[1].top(&source), Some((at, 14.)));
        assert_eq!(
            panes[1].locator(&source).unwrap().attachment,
            selected.attachment
        );
        assert_eq!(panes[0].selected(), 1);
        assert_eq!(panes[1].expanded, Some(15));
        assert_eq!(
            panes[1].draft(&source, source.rows()[at]),
            Some("edited while listening")
        );
        assert_eq!(panes[0].draft(&source, source.rows()[at]), None);
        assert_eq!(panes[1].preview_index(&source, late), source.index(15));
        assert_eq!(panes[1].restore(&source), Ok(source.index(15).unwrap()));
        let resume = targets.resume(pause);
        assert_eq!(resume, !user_paused);
        if resume {
            clock.paused = false;
            assert!(music.observe(original, clock));
            targets.observe(original, music.phase(), &[]);
            assert_eq!(targets.target(), Some(original));
        }
        assert_eq!(music.phase() == Phase::Paused, user_paused);
        let after_return = targets.selection();
        assert_eq!(targets.observe(clip, Phase::Playing, &[]), None);
        assert_eq!(targets.selection(), after_return);
        assert_eq!(music.state().position, Duration::from_secs(28));
        let Some(QueueAction::Open(second)) = music.step_queue(QueueStep::Next) else {
            panic!("music queue replaced")
        };
        assert_eq!(second.path(), std::path::Path::new("track-b.wav"));
    }
}
