use iris_app::{AbLoop, Action, Chapter, Player, State};
use std::time::Duration;

#[test]
fn reopening_a_file_revokes_chapter_and_loop_commands_even_with_identical_ordinals() {
    let mut player = Player::default();
    let id = player.open("same.mkv".into()).unwrap().id();
    let actions = [
        Action::PrevChapter,
        Action::NextChapter,
        Action::CycleAbLoop,
        Action::ClearAbLoop,
    ];
    for action in actions {
        assert!(!player.submit(action, |_| panic!("still opening")));
    }
    assert!(player.observe(id, State::default()));
    for action in actions {
        assert!(player.command(action).is_none());
    }
    let state = State {
        chapter: Some(Chapter {
            ordinal: 1,
            count: 2,
        }),
        duration: Some(Duration::from_secs(10)),
        position: Duration::from_secs(2),
        can_step_frames: true,
        ab_loop: AbLoop::Start(Duration::from_secs(1)),
        ..State::default()
    };
    assert!(player.observe(id, state));
    let queued = actions.map(|action| player.command(action).unwrap());
    for action in actions {
        assert!(player.submit(action, |c| c.id() == id && c.action() == action));
    }
    assert_eq!(player.state(), state);
    let fresh = player.open("same.mkv".into()).unwrap().id();
    assert_eq!(player.state().chapter, None);
    assert_eq!(player.state().ab_loop, AbLoop::Off);
    let replacement = State {
        ab_loop: AbLoop::Off,
        ..state
    };
    assert!(player.observe(fresh, replacement));
    for old in queued {
        assert!(!player.is_current(old.id()));
        player.settle(iris_app::Receipt::Rejected(old));
    }
    assert!(!player.observe(id, state));
    assert_eq!(player.state(), replacement);
    assert_eq!(player.command(Action::NextChapter).unwrap().id(), fresh);
    assert!(player.observe(
        fresh,
        State {
            chapter: Some(Chapter {
                ordinal: 2,
                count: 2
            }),
            ..replacement
        }
    ));
    assert!(player.command(Action::NextChapter).is_none());
    assert!(player.command(Action::PrevChapter).is_some());
    assert!(player.close());
    for action in actions {
        assert!(player.command(action).is_none());
    }
}
