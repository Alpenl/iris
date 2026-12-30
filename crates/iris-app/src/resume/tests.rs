use super::*;

fn window() -> (Player, Target, OpenRequest) {
    let mut player = Player::default();
    let path = if cfg!(windows) {
        r"C:\test\season\episode.mp4"
    } else {
        "/test/season/episode.mp4"
    };
    let request = player.open(path.into()).unwrap();
    let current = Target {
        mode: ProfileMode::Normal,
        session: 9,
        media: MediaKey {
            profile: ProfileId(1),
            content: ContentId(2),
            revision: ContentRevision(3),
        },
        load: request.id(),
    };
    (player, current, request)
}

fn at(seconds: u64) -> State {
    State {
        position: Duration::from_secs(seconds),
        duration: Some(Duration::from_secs(1024)),
        can_step_frames: true,
        ..State::default()
    }
}

fn fresh(player: &Player, target: Target) -> Resume {
    Resume::open(player, target, |_| Ok::<_, ()>(None)).unwrap()
}

fn saved(at: u64) -> Progress {
    Progress {
        position: Duration::from_secs(at),
        duration: Duration::from_secs(1024),
        watched: Watched::default(),
    }
}

#[test]
fn a_local_folder_without_history_handles_automatic_episodes_but_never_claims_progress() {
    let (mut player, target, request) = window();
    let rule = FolderSkip {
        intro_seconds: 25,
        outro_seconds: 10,
    };
    for mode in [ProfileMode::Private, ProfileMode::Safe] {
        assert!(FolderClock::open(&player, mode, &request, rule).is_none());
    }
    let mut clock = FolderClock::open(&player, target.mode, &request, rule).unwrap();
    let now = Instant::now();
    player.observe(target.load, at(0));
    assert_eq!(
        clock.observe(&player, Activity::Playback, now),
        Some(Action::Seek(Duration::from_secs(25)))
    );
    clock.interrupt();
    player.observe(target.load, at(2));
    assert_eq!(clock.observe(&player, Activity::Playback, now), None);
    // A manual jump into the credits cannot be mistaken for a natural crossing.
    player.observe(target.load, at(1013));
    clock.observe(&player, Activity::Playback, now + Duration::from_secs(1));
    clock.interrupt();
    player.observe(target.load, at(1014));
    assert_eq!(
        clock.observe(&player, Activity::Playback, now + Duration::from_secs(2)),
        None
    );
    player.observe(target.load, at(1013));
    clock.observe(&player, Activity::Playback, now + Duration::from_secs(3));
    player.observe(target.load, at(1014));
    assert_eq!(
        clock.observe(&player, Activity::Playback, now + Duration::from_secs(4)),
        Some(Action::Seek(Duration::from_secs(1024)))
    );
    assert_eq!(player.phase(), Phase::Playing);
    let next = player.open(request.path().to_owned()).unwrap();
    player.observe(next.id(), at(0));
    assert_eq!(
        clock.observe(&player, Activity::Playback, now + Duration::from_secs(5)),
        None
    );
}

#[test]
fn disabling_a_folder_while_playing_cancels_the_old_cut_without_reopening() {
    let (mut player, t, request) = window();
    let rule = FolderSkip {
        intro_seconds: 10,
        outro_seconds: 10,
    };
    let mut resume = fresh(&player, t);
    let intent = resume
        .opening(&player, t, &request, |_| Some(rule))
        .unwrap();
    player.observe(t.load, at(1013));
    let owner = resume.confirm(&player, t, intent).unwrap();
    let now = Instant::now();
    assert_eq!(
        resume.observe(&player, t, owner, Activity::Playback, now),
        None
    );
    resume.update_folder(&player, t, owner, FolderSkip::default());
    player.observe(t.load, at(1014));
    assert_eq!(
        resume.observe(
            &player,
            t,
            owner,
            Activity::Playback,
            now + Duration::from_secs(1)
        ),
        None
    );
    assert_eq!(
        resume.preferred().unwrap().position,
        Duration::from_secs(1014)
    );
}

#[test]
fn automatic_next_honours_a_later_progress_point_only_when_skipping_an_intro() {
    for (intro_seconds, position, expected) in
        [(25, 70, Some(70)), (25, 8, Some(25)), (0, 70, None)]
    {
        let (mut player, t, request) = window();
        let resume = Resume::open(&player, t, |_| {
            Ok::<_, ()>(Some((1, encode(&[saved(position)]))))
        })
        .unwrap();
        let mut clock = FolderClock::open(
            &player,
            t.mode,
            &request,
            FolderSkip {
                intro_seconds,
                outro_seconds: 10,
            },
        )
        .unwrap();
        clock.protect_opening(&player, t, &resume);
        player.observe(t.load, at(0));
        assert_eq!(
            clock.observe(&player, Activity::Playback, Instant::now()),
            expected.map(|s| Action::Seek(Duration::from_secs(s)))
        );
        assert!(resume.owner.is_none());
        assert_eq!(resume.preferred(), Some(saved(position)));
    }
}

#[test]
fn video_rule_waits_for_decoded_frame_and_explicit_seek_supersedes_pending_open() {
    let (mut player, t, request) = window();
    let mut resume =
        Resume::open(&player, t, |_| Ok::<_, ()>(Some((1, encode(&[saved(9)]))))).unwrap();
    let rule = FolderSkip {
        intro_seconds: 20,
        outro_seconds: 10,
    };
    let opening = resume
        .opening(&player, t, &request, |_| Some(rule))
        .unwrap();
    player.observe(
        t.load,
        State {
            can_step_frames: false,
            ..at(0)
        },
    );
    let owner = resume.confirm(&player, t, opening).unwrap();
    let now = Instant::now();
    assert_eq!(
        resume.observe(&player, t, owner, Activity::Playback, now),
        None
    );
    player.observe(t.load, at(1));
    assert_eq!(
        resume.observe(
            &player,
            t,
            owner,
            Activity::Playback,
            now + Duration::from_secs(1)
        ),
        Some(Action::Seek(Duration::from_secs(20)))
    );
    assert_eq!(resume.preferred(), Some(saved(9)));
    let actual = resume.control(&player, t, Control::Seek).unwrap();
    player.observe(t.load, at(3));
    let new_owner = resume.confirm(&player, t, actual).unwrap();
    assert_eq!(
        resume.observe(
            &player,
            t,
            owner,
            Activity::Settled,
            now + Duration::from_secs(2)
        ),
        None
    );
    assert_eq!(
        resume.observe(
            &player,
            t,
            new_owner,
            Activity::Playback,
            now + Duration::from_secs(3)
        ),
        None
    );
    assert_eq!(resume.preferred(), Some(saved(3)));
}

#[test]
fn coverage_requires_plausible_forward_motion_at_one_observed_speed() {
    let fast = |n| State {
        speed_percent: 200,
        ..at(n)
    };
    let second = Duration::from_secs(1);
    assert!(continuous(fast(2), fast(4), second));
    assert!(!continuous(at(2), fast(4), second));
    assert!(!continuous(at(2), at(4), second));
    assert!(!continuous(fast(2), fast(4), Duration::from_millis(100)));
    assert!(!continuous(at(2), at(3), Duration::ZERO));
    assert!(!continuous(at(2), at(1), second));
    assert!(!continuous(
        at(2),
        State {
            duration: Some(second * 100),
            ..at(3)
        },
        second
    ));
}

#[test]
fn late_identity_lookup_cannot_supersede_a_newer_control() {
    let (mut first, a, req) = window();
    let old = OpenChoice::capture(&req).unwrap();
    let (mut second, b, _) = window();
    let mut resume = fresh(&second, b);
    second.observe(b.load, at(12));
    let seek = resume.control(&second, b, Control::Seek).unwrap();
    assert!(resume.confirm(&second, b, seek).is_some());
    let delayed = resume
        .open_selected(&first, a, &req, old, |_| None)
        .unwrap();
    first.observe(a.load, at(700));
    assert!(resume.confirm(&first, a, delayed).is_none());
    assert_eq!(resume.preferred(), Some(saved(12)));
}

#[test]
fn pending_reads_never_initialize_from_a_failed_or_replaced_database() {
    let (mut player, t, req) = window();
    let mut resume = Resume::pending(&player, t).unwrap();
    let open = resume.opening(&player, t, &req, |_| None).unwrap();
    assert_eq!(resume.pending_key(), Some("progress/1/2/3"));
    assert!(!resume.restore(Some((1, vec![1]))));
    player.observe(t.load, at(5));
    assert!(resume.confirm(&player, t, open).is_none());
    assert!(resume.restore(Some((1, encode(&[saved(31)])))));
    assert!(!resume.restore(None));
    assert!(resume.pending_key().is_none());
    assert_eq!(resume.preferred(), Some(saved(31)));
}

#[test]
fn queued_saves_are_revoked_and_acknowledging_a_write_never_clears_new_data() {
    let (mut player, t, _) = window();
    let mut resume = fresh(&player, t);
    player.observe(t.load, at(90));
    let initial = resume.control(&player, t, Control::Play).unwrap();
    let first = resume.confirm(&player, t, initial).unwrap();
    let pending = resume.prepare_save(&player, t, first).unwrap();
    let applied = pending
        .write(|_, _, _, _| Ok::<_, ()>(10))
        .unwrap()
        .unwrap();
    let restart = resume.control(&player, t, Control::Seek).unwrap();
    player.observe(t.load, at(2));
    let owner = resume.confirm(&player, t, restart).unwrap();
    let mut active = resume.prepare_save(&player, t, owner).unwrap();
    assert!(!pending.current());
    assert_eq!(
        pending.write(|_, _, _, _| -> Result<u64, ()> { panic!() }),
        Ok(None)
    );
    assert!(resume.committed(&pending, applied));
    assert!(!resume.committed(&pending, applied));
    assert!(resume.refresh_save(&mut active));
    assert_eq!(
        active.write(|_, _, expected, value| {
            assert_eq!(expected, Some(10));
            assert_eq!(decode(value).unwrap(), [saved(2)]);
            Ok::<_, ()>(11)
        }),
        Ok(Some(11))
    );
    assert!(resume.committed(&active, 11));
    assert!(resume.prepare_save(&player, t, owner).is_none());
    drop(resume);
    assert!(!active.current());
}

#[test]
fn marker_records_are_bound_to_the_real_load_and_digest() {
    let (mut player, t, _) = window();
    let digest = "99".repeat(32);
    assert!(t.marker_key(&player).is_none());
    player.observe(
        t.load,
        State {
            ended: true,
            ..at(7)
        },
    );
    assert_eq!(t.marker_key(&player).as_deref(), Some("markers/1/2/3"));
    let mut list = t.markers(&player, &digest, None).unwrap();
    for id in ["a", "b"] {
        assert!(t.add_marker(
            &player,
            &digest,
            &mut list,
            id.into(),
            "例\n分段".into(),
            Some(ColorLabel::Orange)
        ));
    }
    assert_eq!(list.items()[0].position_ms, 7000);
    let encoded = t.encode_markers(&player, &digest, &list).unwrap();
    let restored = t.markers(&player, &digest, Some(&encoded)).unwrap();
    assert_eq!(restored.items(), list.items());
    assert!(
        t.markers(&player, &"ab".repeat(32), Some(&encoded))
            .is_none()
    );
    assert!(
        t.markers(&player, &digest, Some(&encoded[..encoded.len() - 1]))
            .is_none()
    );
    let private = Target {
        mode: ProfileMode::Private,
        ..t
    };
    assert!(private.marker_key(&player).is_none());
    assert!(!private.add_marker(&player, &digest, &mut list, "x".into(), "".into(), None));
    assert!(private.encode_markers(&player, &digest, &list).is_none());
    let other = Target {
        media: MediaKey {
            revision: ContentRevision(9),
            ..t.media
        },
        ..t
    };
    assert!(other.encode_markers(&player, &digest, &list).is_none());
    player.close();
    assert!(t.encode_markers(&player, &digest, &list).is_none());
}

#[test]
fn failed_write_keeps_unordered_candidates_until_a_matching_selection_succeeds() {
    let (mut player, t, _) = window();
    let mut resume = fresh(&player, t);
    player.observe(t.load, at(17));
    let pause = resume.control(&player, t, Control::Pause).unwrap();
    assert!(resume.confirm(&player, t, pause).is_none());
    let pause = resume.control(&player, t, Control::Pause).unwrap();
    player.observe(
        t.load,
        State {
            paused: true,
            ..at(17)
        },
    );
    let owner = resume.confirm(&player, t, pause).unwrap();
    assert_eq!(
        resume.flush(&player, t, owner, |_, _, _, _| Err("conflict")),
        Err("conflict")
    );
    let mut remote = saved(300);
    remote.watched.mark(
        Duration::from_secs(1),
        Duration::from_secs(3),
        remote.duration,
    );
    assert!(resume.merge_unordered(&player, t, owner, 2, &encode(&[remote])));
    assert!(!resume.merge_unordered(&player, t, owner, 2, &encode(&[saved(11)])));
    assert_eq!(resume.candidates(), &[saved(17), remote]);
    assert!(resume.preferred().is_none());
    let mut data = vec![];
    assert!(
        resume
            .flush(&player, t, owner, |_, _, expected, value| {
                assert_eq!(expected, Some(2));
                data.extend(value);
                Ok::<_, ()>(3)
            })
            .unwrap()
    );
    let mut reopened = Resume::open(&player, t, |_| Ok::<_, ()>(Some((3, data)))).unwrap();
    assert_eq!(reopened.candidates(), &[saved(17), remote]);
    let stale = reopened.control(&player, t, Control::Seek).unwrap();
    assert!(reopened.resolve(&player, t, stale, saved(20)).is_none());
    let chosen = reopened.control(&player, t, Control::Seek).unwrap();
    let resolved = reopened.resolve(&player, t, chosen, saved(17)).unwrap();
    assert_eq!(
        reopened.preferred(),
        Some(Progress {
            watched: remote.watched,
            ..saved(17)
        })
    );
    assert!(
        reopened
            .flush(&player, t, resolved, |_, _, expected, _| {
                assert_eq!(expected, Some(3));
                Ok::<_, ()>(4)
            })
            .unwrap()
    );
}

#[test]
fn persisted_times_are_exact_and_malformed_input_is_never_replaced() {
    let exact = Progress {
        position: Duration::new(8, 701),
        ..saved(0)
    };
    let valid = encode(&[exact]);
    assert_eq!(decode(&valid).unwrap(), [exact]);
    let mut bad_nanos = valid.clone();
    bad_nanos[9..13].copy_from_slice(&1_000_000_000u32.to_le_bytes());
    let (player, t, _) = window();
    for bytes in [
        vec![],
        vec![1],
        vec![2],
        bad_nanos,
        valid[1..].to_vec(),
        encode(&[saved(2048)]),
        encode(&[saved(0); MAX_CHOICES + 1]),
    ] {
        assert!(matches!(
            Resume::open(&player, t, |_| Ok::<_, ()>(Some((1, bytes)))),
            Err(RestoreError::Invalid)
        ));
    }
    assert!(matches!(
        Resume::open(&player, t, |_| Err("offline")),
        Err(RestoreError::Read("offline"))
    ));
}

#[test]
fn pending_intents_die_with_their_coordinator_even_if_the_load_is_the_same() {
    let (mut player, t, _) = window();
    let mut old = fresh(&player, t);
    player.observe(t.load, at(70));
    let earlier = old.control(&player, t, Control::Play).unwrap();
    let old_owner = old.confirm(&player, t, earlier).unwrap();
    let delayed = old.control(&player, t, Control::Seek).unwrap();
    drop(old);
    let mut current = fresh(&player, t);
    let later = current.control(&player, t, Control::Seek).unwrap();
    player.observe(t.load, at(20));
    assert!(current.confirm(&player, t, later).is_some());
    assert!(current.confirm(&player, t, delayed).is_none());
    assert!(
        !current
            .flush(&player, t, old_owner, |_, _, _, _| -> Result<u64, ()> {
                panic!()
            })
            .unwrap()
    );
}

#[test]
fn watch_intervals_exclude_buffer_drag_pause_seek_clock_gap_and_wrap() {
    use Activity::*;
    let (mut player, t, _) = window();
    let mut resume = fresh(&player, t);
    player.observe(t.load, at(1));
    let intent = resume.control(&player, t, Control::Play).unwrap();
    let owner = resume.confirm(&player, t, intent).unwrap();
    let start = Instant::now();
    for (time, state, activity) in [
        (0, at(1), Playback),
        (1, at(2), Playback),
        (2, at(3), Interrupted),
        (3, at(4), Playback),
        (4, at(5), Interrupted),
        (5, at(6), Playback),
        (
            6,
            State {
                paused: true,
                ..at(7)
            },
            Playback,
        ),
        (7, at(8), Playback),
        (8, at(9), Playback),
        (9, at(10), Settled),
        (10, at(11), Playback),
        (15, at(12), Playback),
        (16, at(800), Playback),
        (17, at(801), Playback),
        (18, at(0), Looping),
        (19, at(1), Looping),
    ] {
        assert!(player.observe(t.load, state));
        assert_eq!(
            resume.observe(
                &player,
                t,
                owner,
                activity,
                start + Duration::from_secs(time)
            ),
            None
        );
    }
    let progress = resume.preferred().unwrap();
    assert_eq!(progress.watched.ranges(), [0..2, 8..9, 800..801]);
    assert_eq!(progress.position, Duration::from_secs(801));
}

#[test]
fn automatic_open_is_one_shot_and_cannot_undo_rewatch_or_lost_seek() {
    let (mut player, t, request) = window();
    let mut resume =
        Resume::open(&player, t, |_| Ok::<_, ()>(Some((6, encode(&[saved(80)]))))).unwrap();
    let intent = resume
        .opening(&player, t, &request, |folder| {
            assert_eq!(folder, request.path().parent().unwrap());
            Some(FolderSkip {
                intro_seconds: 20,
                outro_seconds: 10,
            })
        })
        .unwrap();
    player.observe(t.load, at(0));
    let owner = resume.confirm(&player, t, intent).unwrap();
    let start = Instant::now();
    assert_eq!(
        resume.observe(&player, t, owner, Activity::Playback, start),
        Some(Action::Seek(Duration::from_secs(80)))
    );
    resume.rejected(&player, t, owner);
    for n in [1, 2] {
        player.observe(t.load, at(n));
        assert_eq!(
            resume.observe(
                &player,
                t,
                owner,
                Activity::Playback,
                start + Duration::from_secs(n)
            ),
            None
        );
    }
    assert_eq!(
        resume.preferred().unwrap().position,
        Duration::from_secs(80)
    );
    let seek = resume.control(&player, t, Control::Seek).unwrap();
    player.observe(t.load, at(0));
    let new = resume.confirm(&player, t, seek).unwrap();
    assert_eq!(resume.preferred().unwrap().position, Duration::ZERO);
    assert_eq!(
        resume.observe(
            &player,
            t,
            new,
            Activity::Playback,
            start + Duration::from_secs(3)
        ),
        None
    );
    player.observe(t.load, at(1));
    assert_eq!(
        resume.observe(
            &player,
            t,
            new,
            Activity::Playback,
            start + Duration::from_secs(4)
        ),
        None
    );
    assert_eq!(resume.preferred().unwrap().position, Duration::from_secs(1));
}

#[test]
fn outro_needs_a_real_crossing_and_a_real_eof() {
    for looping in [false, true] {
        let (mut player, t, request) = window();
        let mut resume = fresh(&player, t);
        let intent = resume
            .opening(&player, t, &request, |_| {
                Some(FolderSkip {
                    intro_seconds: 20,
                    outro_seconds: 10,
                })
            })
            .unwrap();
        player.observe(t.load, at(1013));
        let owner = resume.confirm(&player, t, intent).unwrap();
        if looping {
            player.toggle_loop();
        }
        let start = Instant::now();
        assert_eq!(
            resume.observe(&player, t, owner, Activity::Playback, start),
            None
        );
        player.observe(t.load, at(1014));
        assert_eq!(
            resume.observe(
                &player,
                t,
                owner,
                Activity::Playback,
                start + Duration::from_secs(1)
            ),
            (!looping).then_some(Action::Seek(Duration::from_secs(1024)))
        );
        assert_eq!(
            resume.preferred().unwrap().position,
            Duration::from_secs(1014)
        );
        assert_eq!(player.phase(), Phase::Playing);
        player.observe(
            t.load,
            State {
                ended: true,
                ..at(1022)
            },
        );
        assert_eq!(
            resume.observe(
                &player,
                t,
                owner,
                Activity::Playback,
                start + Duration::from_secs(2)
            ),
            None
        );
        let progress = resume.preferred().unwrap();
        assert_eq!(
            progress.position,
            Duration::from_secs(if looping { 1014 } else { 1024 })
        );
        let coverage = progress.watched.ranges();
        assert_eq!(coverage.len(), 1);
        assert_eq!(coverage[0], 1013..1014);
    }
}

#[test]
fn later_successful_rewatch_wins_even_if_the_old_window_closes_last() {
    let (mut a, ta, _) = window();
    let (mut b, tb, _) = window();
    let mut resume = fresh(&a, ta);
    assert!(a.observe(ta.load, at(700)));
    assert!(b.observe(tb.load, at(400)));
    let command = resume.control(&a, ta, Control::Play).unwrap();
    let old = resume.confirm(&a, ta, command).unwrap();
    let late = resume.control(&a, ta, Control::Seek).unwrap();
    let rewatch = resume.control(&b, tb, Control::Seek).unwrap();
    assert!(b.observe(tb.load, at(12)));
    let owner = resume.confirm(&b, tb, rewatch).unwrap();
    assert!(a.observe(ta.load, at(701)));
    assert!(resume.confirm(&a, ta, late).is_none());
    let mut record = Vec::new();
    assert!(
        resume
            .flush(&b, tb, owner, |session, key, expected, value| {
                assert_eq!((session, key, expected), (9, "progress/1/2/3", None));
                record.extend(value);
                Ok::<_, ()>(1)
            })
            .unwrap()
    );
    b.close();
    assert!(
        !resume
            .flush(&a, ta, old, |_, _, _, _| -> Result<u64, ()> { panic!() })
            .unwrap()
    );
    assert!(
        !resume
            .flush(&b, tb, owner, |_, _, _, _| -> Result<u64, ()> { panic!() })
            .unwrap()
    );
    a.close();
    let (player, current, _) = window();
    let restored = Resume::open(&player, current, |_| Ok::<_, ()>(Some((1, record)))).unwrap();
    assert_eq!(
        restored.preferred().unwrap().position,
        Duration::from_secs(12)
    );
}

#[test]
fn restricted_profiles_never_read_and_invalidated_targets_never_write() {
    let (mut player, target, _) = window();
    for mode in [ProfileMode::Private, ProfileMode::Safe] {
        assert!(
            Resume::open(&player, Target { mode, ..target }, |_| -> Result<_, ()> {
                panic!()
            })
            .is_err()
        );
    }
    let mut resume = fresh(&player, target);
    player.observe(target.load, at(42));
    let intent = resume.control(&player, target, Control::Play).unwrap();
    let owner = resume.confirm(&player, target, intent).unwrap();
    for wrong in [
        Target {
            session: 10,
            ..target
        },
        Target {
            mode: ProfileMode::Private,
            ..target
        },
        Target {
            media: MediaKey {
                revision: ContentRevision(4),
                ..target.media
            },
            ..target
        },
    ] {
        assert!(
            !resume
                .flush(&player, wrong, owner, |_, _, _, _| -> Result<u64, ()> {
                    panic!()
                })
                .unwrap()
        );
    }
    player.open("new".into()).unwrap();
    assert!(
        !resume
            .flush(&player, target, owner, |_, _, _, _| -> Result<u64, ()> {
                panic!()
            })
            .unwrap()
    );
}

#[test]
fn shorter_playback_keeps_all_saved_points_without_seeking_outside_the_file() {
    let (mut player, t, _) = window();
    let digest = "99".repeat(32);
    player.observe(
        t.load,
        State {
            duration: Some(Duration::from_secs(10)),
            ..at(7)
        },
    );
    let point = |id: &str, position_ms| TimeMarker {
        id: id.into(),
        label: id.into(),
        position_ms,
        color: None,
    };
    let saved =
        TimeMarker::encode(&digest, &[point("valid", 1000), point("outside", 11000)]).unwrap();
    let mut list = t.markers(&player, &digest, Some(&saved)).unwrap();
    assert_eq!(list.items().len(), 2);
    assert!(list.seek(t.media, "valid").is_some());
    assert!(list.seek(t.media, "outside").is_none());
    assert!(!list.insert(point("new", 12000)));
    assert!(t.add_marker(
        &player,
        &digest,
        &mut list,
        "added".into(),
        String::new(),
        None
    ));
    let encoded = t.encode_markers(&player, &digest, &list).unwrap();
    let restored = t.markers(&player, &digest, Some(&encoded)).unwrap();
    assert_eq!(restored.items().len(), 3);
    assert_eq!(restored.items()[2], point("outside", 11000));
    assert!(restored.markdown("title", &[]).contains("outside"));
    assert_eq!(restored.playable().len(), 2);
    let export = restored.for_export(Some("outside"));
    assert!(
        export
            .markdown("title", &[])
            .contains("(outside playback duration) outside")
    );
    assert!(!export.markdown("title", &[]).contains("#t="));
    assert!(export.ffmetadata(&[]).unwrap().contains("START=11000"));
}
