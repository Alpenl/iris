//! Only the media clock is supplied by the test. Both players, the normal
//! queue, attachment selection and process media-control rules are real.
use super::{Edit, Feed, View};
use crate::{
    Action, LocalBatch, LocalInput, Phase, Player, QueueAction, QueueStep, Receipt, State,
    transport_target::{PauseState, TransportTargets},
};
use std::time::Duration;

#[test]
fn browsing_two_views_does_not_replace_music_or_resume_a_manually_paused_session() {
    for user_paused in [false, true] {
        let mut targets = TransportTargets::default();
        let batch = LocalBatch::route(
            ["track-a.wav", "track-b.wav"].map(|name| LocalInput::File(name.into())),
        );
        let mut music = Player::default();
        let original = music.open_batch(&batch, 0).unwrap().id();
        targets.selected(original);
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
        let clip = attachment.open("pulse.wav".into()).unwrap().id();
        assert_ne!(clip, original);
        targets.selected(clip);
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
