use super::*;

const WINDOW: u64 = 11;

fn observation(ms: u64, paused: bool) -> State {
    State {
        duration: Some(Duration::from_secs(90)),
        position: Duration::from_millis(ms),
        paused,
        ..State::default()
    }
}

fn open(player: &mut Player) -> LoadId {
    let load = player
        .open("private-synthetic-input.wav".into())
        .unwrap()
        .id();
    assert!(current(player, load).is_err());
    assert!(player.observe(load, observation(2000, false)));
    load
}

#[test]
fn observed_media_has_to_belong_to_the_current_player_and_load() {
    let mut player = Player::default();
    let load = open(&mut player);
    assert!(current(&player, load).is_ok());
    let mut other = Player::default();
    let next = open(&mut other);
    assert!(current(&other, load).is_err());
    assert!(current(&player, next).is_err());
    let next = open(&mut player);
    assert!(current(&player, load).is_err());
    assert!(!player.observe(load, observation(2500, true)));
    assert!(current(&player, next).is_ok());
    player.close();
    assert!(current(&player, next).is_err());
}

fn start(desk: &Desk, player: &Player, load: LoadId) -> Observer {
    Review::request(desk, WINDOW, player, load)
        .unwrap()
        .decide(desk, WINDOW, player, Decision::ReadCurrentPlayback)
        .unwrap()
}

fn stopped(observer: &Observer) {
    assert_eq!(observer.subscription.check(), Err(ErrorCode::Cancelled));
    assert!(!observer.runtime.session().is_active());
    assert!(
        !observer
            .runtime
            .session()
            .allows(&observer.request.owner, Capability::ReadState)
    );
    assert!(observer.clock.is_none());
}

fn confirmed_events_and_close() {
    let mut desk = Desk::installed();
    let mut player = Player::default();
    let load = open(&mut player);
    let request = Review::request(&desk, WINDOW, &player, load).unwrap();
    assert!(matches!(
        request.decide(&desk, WINDOW, &player, Decision::Decline),
        Err(ErrorCode::Denied)
    ));
    assert_eq!(
        desk.center.inspect(|_, sessions| sessions.is_empty()),
        Some(true)
    );
    let request = Review::request(&desk, WINDOW, &player, load).unwrap();
    assert!(matches!(
        request.decide(&desk, WINDOW + 1, &player, Decision::ReadCurrentPlayback),
        Err(ErrorCode::StaleHandle)
    ));
    let request = Review::request(&desk, WINDOW, &player, load).unwrap();
    let load = open(&mut player);
    assert!(matches!(
        request.decide(&desk, WINDOW, &player, Decision::ReadCurrentPlayback),
        Err(ErrorCode::StaleHandle)
    ));
    let mut active = start(&desk, &player, load);
    let session = active.runtime.session();
    assert!(session.allows(&desk.owner, Capability::ReadState));
    for cap in [
        Capability::ControlPlayback,
        Capability::ReadMediaAudio,
        Capability::Notifications,
    ] {
        assert!(!session.has_grant(&desk.owner, cap));
    }
    assert_eq!(
        active.observe(&desk, WINDOW + 1, &player),
        Err(ErrorCode::StaleHandle)
    );
    active.observe(&desk, WINDOW, &player).unwrap();
    assert!(player.observe(load, observation(2500, true)));
    assert_eq!(player.phase(), Phase::Paused);
    active.observe(&desk, WINDOW, &player).unwrap();
    let paused = desk
        .center
        .inspect(|index, _| {
            active
                .runtime
                .snapshot(index, active.request.scope(), &active.subscription)
        })
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(paused.paused && paused.position == 2.5);
    assert!(paused.uri.is_none() && paused.title.is_none());
    assert!(player.observe(load, observation(3000, false)));
    assert_eq!(player.phase(), Phase::Playing);
    active.observe(&desk, WINDOW, &player).unwrap();
    assert!(player.observe(
        load,
        State {
            ended: true,
            ..observation(90000, false)
        }
    ));
    assert_eq!(player.phase(), Phase::Ended);
    active.observe(&desk, WINDOW, &player).unwrap();
    active.close(&desk, &mut player).unwrap();
    assert_eq!(player.phase(), Phase::Closed);
    stopped(&active);
    desk.uninstall(None);
}

fn cancellation_and_removal() {
    let mut desk = Desk::installed();
    let mut player = Player::default();
    let load = open(&mut player);
    let mut first = start(&desk, &player, load);
    first.observe(&desk, WINDOW, &player).unwrap();
    first.stop();
    stopped(&first);
    assert_eq!(
        first.observe(&desk, WINDOW, &player),
        Err(ErrorCode::Cancelled)
    );

    let mut second = start(&desk, &player, load);
    assert!(!first.subscription.same_subscription(&second.subscription));
    let load = open(&mut player);
    assert_eq!(
        second.observe(&desk, WINDOW, &player),
        Err(ErrorCode::StaleHandle)
    );
    stopped(&second);

    let pending = Review::request(&desk, WINDOW, &player, load).unwrap();
    let mut third = start(&desk, &player, load);
    third.observe(&desk, WINDOW, &player).unwrap();
    desk.uninstall(Some(&mut third));
    stopped(&third);
    assert!(
        pending
            .decide(&desk, WINDOW, &player, Decision::ReadCurrentPlayback)
            .is_err()
    );
    assert_eq!(
        third.observe(&desk, WINDOW, &player),
        Err(ErrorCode::Cancelled)
    );
    assert!(Review::request(&desk, WINDOW, &player, load).is_err());
}

fn installation_trust_and_approval_do_not_cross_profiles() {
    use crate::ui::plugins::Filters;
    use iris_plugin_host::ProfileMode;

    let mut desk = Desk::installed();
    let mut other = Desk::installed();
    let mut player = Player::default();
    let load = open(&mut player);
    let reviewed = Review::request(&desk, WINDOW, &player, load).unwrap();
    assert!(matches!(
        reviewed.decide(&other, WINDOW, &player, Decision::ReadCurrentPlayback),
        Err(ErrorCode::StaleHandle)
    ));
    let mut active = start(&desk, &player, load);
    let row = desk
        .center
        .snapshot(ProfileMode::Normal, Filters::default(), Some(&desk.owner));
    assert!(desk.center.revoke_fixture(desk.profile, &row));
    assert_eq!(
        active.observe(&desk, WINDOW, &player),
        Err(ErrorCode::StaleHandle)
    );
    stopped(&active);
    assert!(Review::request(&desk, WINDOW, &player, load).is_err());
    let mut unaffected = start(&other, &player, load);
    unaffected.observe(&other, WINDOW, &player).unwrap();
    other.uninstall(Some(&mut unaffected));
    stopped(&unaffected);
}

fn wrong_position_must_trap_in_the_guest() {
    let mut desk = Desk::installed();
    let mut player = Player::default();
    let load = open(&mut player);
    let mut observer = start(&desk, &player, load);
    // The first observed position is still legal, but the independent Wasm
    // oracle expects exactly 2s. A guest returning success unconditionally
    // would make this negative control fail.
    assert!(player.observe(load, observation(8000, false)));
    assert_eq!(
        observer.observe(&desk, WINDOW, &player),
        Err(ErrorCode::InvalidArgument)
    );
    stopped(&observer);
    assert_eq!(player.phase(), Phase::Playing);
    assert!(player.observe(load, observation(8500, true)));
    desk.uninstall(None);
}

#[test]
#[ignore = "requires a private IRIS_PLAYBACK_FIXTURE_DIR from install_playback_fixture"]
fn signed_playback_review_observe_stop_and_uninstall() {
    spawn_thread(ThreadRole::PluginPoolWorker, || {
        confirmed_events_and_close();
        cancellation_and_removal();
        installation_trust_and_approval_do_not_cross_profiles();
        wrong_position_must_trap_in_the_guest();
    })
    .unwrap()
    .join()
    .unwrap();
}
