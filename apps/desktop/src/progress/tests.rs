use super::*;
use crate::profile::ProfileWorker;
use futures::executor::block_on;
use iris_app::{
    Action, State,
    resume::{ContentId, ContentRevision, ProfileId},
};
use tempfile::TempDir;

fn clock(seconds: u64) -> State {
    State {
        position: Duration::from_secs(seconds),
        duration: Some(Duration::from_secs(1024)),
        can_step_frames: true,
        ..State::default()
    }
}

fn key(client: &ProfileClient) -> MediaKey {
    MediaKey {
        profile: ProfileId(client.profile_id()),
        content: ContentId(1),
        revision: ContentRevision(1),
    }
}

async fn open(history: &mut History) -> (Player, Target, Tracking) {
    let mut player = Player::default();
    let request = player.open("synthetic.mkv".into()).unwrap();
    let target = history
        .target(ProfileMode::Normal, key(&history.client), request.id())
        .unwrap();
    let tracking = history
        .begin(
            &player,
            target,
            &request,
            OpenChoice::capture(&request),
            |_| None,
        )
        .unwrap()
        .await
        .unwrap();
    (player, target, tracking)
}

async fn finish(save: Option<Checkpoint>) -> bool {
    match save {
        Some(save) => save.await.unwrap(),
        None => false,
    }
}

#[test]
fn open_delivery_order_cannot_reverse_two_explicit_user_opens() {
    let root = TempDir::new().unwrap();
    block_on(async {
        let worker = ProfileWorker::start(root.path().into(), ProfileMode::Normal)
            .await
            .unwrap();
        let mut history = History::new(worker.client());
        let start = Instant::now();
        let mut prepare = || {
            let mut player = Player::default();
            let request = player.open("same.mkv".into()).unwrap();
            let t = history
                .target(ProfileMode::Normal, key(&history.client), request.id())
                .unwrap();
            let task = history
                .begin(&player, t, &request, OpenChoice::capture(&request), |_| {
                    None
                })
                .unwrap();
            (player, t, task)
        };
        let (mut first, a, slow) = prepare();
        let (mut second, b, fast) = prepare();
        let mut current = fast.await.unwrap();
        for tick in [0, 1] {
            second.observe(b.load, clock(20 + tick));
            finish(current.observe(
                &mut second,
                b,
                Activity::Playback,
                start + Duration::from_secs(tick),
                |_| panic!(),
            ))
            .await;
        }
        let mut old = slow.await.unwrap();
        first.observe(a.load, clock(400));
        finish(old.observe(
            &mut first,
            a,
            Activity::Playback,
            start + Duration::from_secs(2),
            |_| panic!(),
        ))
        .await;
        assert!(old.finish(&first, a).is_none());
        assert_eq!(
            current.progress(&second, b).unwrap().position,
            Duration::from_secs(21)
        );
        let final_save = current.finish(&second, b);
        second.close();
        assert!(finish(final_save).await);
        drop(history);
        worker.shutdown().unwrap();
    });
}

#[test]
fn concurrent_record_revision_is_reloaded_before_saving_both_candidates() {
    let root = TempDir::new().unwrap();
    block_on(async {
        let worker = ProfileWorker::start(root.path().into(), ProfileMode::Normal)
            .await
            .unwrap();
        let mut history = History::new(worker.client());
        let (mut player, t, mut track) = open(&mut history).await;
        let start = Instant::now();
        for n in [0, 1] {
            player.observe(t.load, clock(16 + n));
            finish(track.observe(
                &mut player,
                t,
                Activity::Playback,
                start + Duration::from_secs(n),
                |_| panic!(),
            ))
            .await;
        }
        let pending = track.finish(&player, t);
        // A different device's revision reaches the writer while our save
        // is queued. Use the real codec to construct that independent write.
        let mut other = Resume::open(&player, t, |_| Ok::<_, ()>(None)).unwrap();
        let intent = other.control(&player, t, Control::Seek).unwrap();
        player.observe(t.load, clock(321));
        let owner = other.confirm(&player, t, intent).unwrap();
        let remote = other.prepare_save(&player, t, owner).unwrap();
        let changed = worker
            .client()
            .submit(move |db| {
                remote.write(|session, key, expected, value| {
                    db.commit(
                        session,
                        &[Change {
                            collection: Collection::Progress,
                            key,
                            expected,
                            value,
                        }],
                    )
                })
            })
            .unwrap();
        assert_eq!(changed.recv().await.unwrap(), Ok(Some(1)));
        assert!(finish(pending).await);
        let (_, _, reloaded) = open(&mut history).await;
        let choices = reloaded.row.resume.borrow().candidates().to_vec();
        assert_eq!(choices.len(), 2);
        assert_eq!(choices[0].position, Duration::from_secs(17));
        assert_eq!(choices[1].position, Duration::from_secs(321));
        assert_eq!(
            worker
                .client()
                .submit(|db| db.revision())
                .unwrap()
                .recv()
                .await
                .unwrap(),
            Ok(2)
        );
        drop(history);
        worker.shutdown().unwrap();
    });
}

#[test]
fn new_window_rewatch_revokes_an_old_snapshot_even_if_old_close_runs_last() {
    let root = TempDir::new().unwrap();
    block_on(async {
        let worker = ProfileWorker::start(root.path().into(), ProfileMode::Normal)
            .await
            .unwrap();
        let mut history = History::new(worker.client());
        let (mut a, ta, mut old) = open(&mut history).await;
        let (mut b, tb, mut new) = open(&mut history).await;
        let start = Instant::now();
        for tick in [0, 1] {
            a.observe(ta.load, clock(700 + tick));
            assert!(
                old.observe(
                    &mut a,
                    ta,
                    Activity::Playback,
                    start + Duration::from_secs(tick),
                    |_| panic!()
                )
                .is_none()
            );
        }
        let late = old.finish(&a, ta).unwrap();
        b.observe(tb.load, clock(300));
        let seek = b.command(Action::Seek(Duration::from_secs(11))).unwrap();
        new.submitted(&b, tb, seek, Some(Control::Seek));
        b.observe(tb.load, clock(12));
        new.receipt(&b, tb, seek, true);
        let current = new.observe(
            &mut b,
            tb,
            Activity::Playback,
            start + Duration::from_secs(3),
            |_| panic!(),
        );
        assert!(finish(current).await);
        assert_eq!(
            new.progress(&b, tb).unwrap().position,
            Duration::from_secs(12)
        );
        assert!(!finish(new.finish(&b, tb)).await);
        b.close();
        a.close();
        assert_eq!(late.await, Ok(false));
        assert_eq!(
            worker
                .client()
                .submit(|db| db.revision())
                .unwrap()
                .recv()
                .await
                .unwrap(),
            Ok(1)
        );
        drop(history);
        worker.shutdown().unwrap();
    });
}

#[test]
fn delayed_seek_receipt_from_an_old_window_cannot_undo_a_confirmed_rewatch() {
    let root = TempDir::new().unwrap();
    block_on(async {
        let worker = ProfileWorker::start(root.path().into(), ProfileMode::Normal)
            .await
            .unwrap();
        let mut history = History::new(worker.client());
        let (mut a, ta, mut old) = open(&mut history).await;
        let (mut b, tb, mut live) = open(&mut history).await;
        a.observe(ta.load, clock(500));
        b.observe(tb.load, clock(300));
        let first = a.command(Action::Seek(Duration::from_secs(770))).unwrap();
        old.submitted(&a, ta, first, Some(Control::Seek));
        let second = b.command(Action::Seek(Duration::from_secs(12))).unwrap();
        live.submitted(&b, tb, second, Some(Control::Seek));
        b.observe(tb.load, clock(12));
        live.receipt(&b, tb, second, true);
        assert!(
            finish(live.observe(&mut b, tb, Activity::Playback, Instant::now(), |_| panic!()))
                .await
        );
        a.observe(ta.load, clock(770));
        old.receipt(&a, ta, first, true);
        assert!(
            old.observe(&mut a, ta, Activity::Playback, Instant::now(), |_| panic!())
                .is_none()
        );
        assert!(old.finish(&a, ta).is_none());
        assert!(live.finish(&b, tb).is_none());
        drop(history);
        let mut fresh = History::new(worker.client());
        let (p, t, reopened) = open(&mut fresh).await;
        assert_eq!(
            reopened.progress(&p, t).unwrap().position,
            Duration::from_secs(12)
        );
        drop(fresh);
        worker.shutdown().unwrap();
    });
}

#[test]
fn disabled_stale_or_replaced_sessions_cannot_publish_a_prepared_save() {
    let root = TempDir::new().unwrap();
    block_on(async {
        let worker = ProfileWorker::start(root.path().into(), ProfileMode::Normal)
            .await
            .unwrap();
        let mut history = History::new(worker.client());
        let (mut player, t, mut track) = open(&mut history).await;
        for mode in [ProfileMode::Private, ProfileMode::Safe] {
            assert!(history.target(mode, t.media, t.load).is_none());
        }
        let now = Instant::now();
        for n in [0, 1] {
            player.observe(t.load, clock(20 + n));
            assert!(
                track
                    .observe(
                        &mut player,
                        t,
                        Activity::Playback,
                        now + Duration::from_secs(n),
                        |_| panic!()
                    )
                    .is_none()
            );
        }
        assert!(
            track
                .progress(
                    &player,
                    Target {
                        session: t.session + 1,
                        ..t
                    }
                )
                .is_none()
        );
        let pending = track.finish(&player, t).unwrap();
        drop(history);
        assert_eq!(pending.await, Err(DbError::Stale));
        assert_eq!(
            worker
                .client()
                .submit(|db| db.revision())
                .unwrap()
                .recv()
                .await
                .unwrap(),
            Ok(0)
        );
        worker.shutdown().unwrap();
    });
}

#[test]
fn commands_interrupt_coverage_until_the_matching_receipts_and_observed_pause() {
    let root = TempDir::new().unwrap();
    block_on(async {
        let worker = ProfileWorker::start(root.path().into(), ProfileMode::Normal)
            .await
            .unwrap();
        let mut history = History::new(worker.client());
        let (mut player, t, mut track) = open(&mut history).await;
        let start = Instant::now();
        player.observe(t.load, clock(1));
        finish(track.observe(&mut player, t, Activity::Playback, start, |_| panic!())).await;
        let first = player.command(Action::SeekBy(1)).unwrap();
        let second = player.command(Action::Toggle).unwrap();
        track.submitted(&player, t, first, Some(Control::Seek));
        track.submitted(&player, t, second, Some(Control::Pause));
        player.observe(t.load, clock(2));
        track.receipt(&player, t, second, true);
        assert!(
            track
                .observe(
                    &mut player,
                    t,
                    Activity::Playback,
                    start + Duration::from_secs(1),
                    |_| panic!()
                )
                .is_none()
        );
        track.receipt(&player, t, first, true);
        assert!(
            track
                .observe(
                    &mut player,
                    t,
                    Activity::Playback,
                    start + Duration::from_secs(2),
                    |_| panic!()
                )
                .is_none()
        );
        assert_eq!(track.progress(&player, t), None);
        player.observe(
            t.load,
            State {
                paused: true,
                ..clock(3)
            },
        );
        assert!(
            finish(track.observe(
                &mut player,
                t,
                Activity::Playback,
                start + Duration::from_secs(3),
                |_| panic!()
            ))
            .await
        );
        let saved = track.progress(&player, t).unwrap();
        assert_eq!(saved.position, Duration::from_secs(3));
        assert!(saved.watched.ranges().is_empty());
        player.open("replacement".into()).unwrap();
        assert!(track.finish(&player, t).is_none());
        drop(history);
        worker.shutdown().unwrap();
    });
}

#[test]
fn periodic_and_eof_writes_survive_immediate_load_replacement_without_filling_a_gap() {
    let root = TempDir::new().unwrap();
    block_on(async {
        let worker = ProfileWorker::start(root.path().into(), ProfileMode::Normal)
            .await
            .unwrap();
        let mut history = History::new(worker.client());
        let (mut player, t, mut track) = open(&mut history).await;
        let start = Instant::now();
        for n in 0..=5 {
            player.observe(t.load, clock(30 + n));
            let save = track.observe(
                &mut player,
                t,
                Activity::Playback,
                start + Duration::from_secs(n),
                |_| panic!(),
            );
            assert_eq!(finish(save).await, n == 5);
        }
        player.observe(
            t.load,
            State {
                duration: None,
                ..clock(35)
            },
        );
        assert!(
            track
                .observe(
                    &mut player,
                    t,
                    Activity::Playback,
                    start + Duration::from_millis(5500),
                    |_| panic!()
                )
                .is_none()
        );
        player.observe(t.load, clock(36));
        assert!(
            track
                .observe(
                    &mut player,
                    t,
                    Activity::Playback,
                    start + Duration::from_secs(6),
                    |_| panic!()
                )
                .is_none()
        );
        player.observe(
            t.load,
            State {
                ended: true,
                ..clock(1000)
            },
        );
        let eof = track.observe(
            &mut player,
            t,
            Activity::Playback,
            start + Duration::from_secs(7),
            |_| panic!(),
        );
        player.open("next.mkv".into()).unwrap();
        assert!(track.finish(&player, t).is_none());
        assert!(finish(eof).await);
        let (player, t, reloaded) = open(&mut history).await;
        let saved = reloaded.progress(&player, t).unwrap();
        assert_eq!(saved.position, saved.duration);
        let ranges = saved.watched.ranges();
        assert_eq!(ranges.len(), 1);
        assert_eq!(ranges[0], 30..35);
        drop(history);
        worker.shutdown().unwrap();
    });
}

#[test]
fn actual_sqlite_reopen_resumes_the_confirmed_pause_and_excludes_gaps() {
    let root = TempDir::new().unwrap();
    block_on(async {
        let worker = ProfileWorker::start(root.path().into(), ProfileMode::Normal)
            .await
            .unwrap();
        let mut history = History::new(worker.client());
        let (mut player, t, mut track) = open(&mut history).await;
        let start = Instant::now();
        for (tick, pos, activity) in [
            (0, 30, Activity::Playback),
            (1, 31, Activity::Playback),
            (2, 32, Activity::Interrupted),
            (3, 33, Activity::Playback),
            (4, 34, Activity::Playback),
        ] {
            assert!(player.observe(t.load, clock(pos)));
            finish(track.observe(
                &mut player,
                t,
                activity,
                start + Duration::from_secs(tick),
                |_| panic!(),
            ))
            .await;
        }
        let pause = player.command(Action::Toggle).unwrap();
        track.submitted(&player, t, pause, Some(Control::Pause));
        assert!(player.observe(
            t.load,
            State {
                paused: true,
                ..clock(35)
            }
        ));
        track.receipt(&player, t, pause, true);
        assert!(
            finish(track.observe(
                &mut player,
                t,
                Activity::Playback,
                start + Duration::from_secs(5),
                |_| panic!()
            ))
            .await
        );
        let end = track.finish(&player, t);
        player.close();
        finish(end).await;
        drop(history);
        worker.shutdown().unwrap();

        let next = ProfileWorker::start(root.path().into(), ProfileMode::Normal)
            .await
            .unwrap();
        let mut reopened = History::new(next.client());
        let (mut player, current, mut track) = open(&mut reopened).await;
        assert_ne!(t.session, current.session);
        assert!(player.observe(current.load, clock(0)));
        let mut action = None;
        finish(track.observe(
            &mut player,
            current,
            Activity::Playback,
            Instant::now(),
            |cmd| {
                action = Some(cmd.action());
                true
            },
        ))
        .await;
        assert_eq!(action, Some(Action::Seek(Duration::from_secs(35))));
        let saved = track.progress(&player, current).unwrap();
        assert_eq!(saved.watched.ranges(), [30..31, 33..34]);
        assert_eq!(track.progress(&player, t), None);
        drop(track);
        drop(reopened);
        next.shutdown().unwrap();
    });
}

/// Independent snapshots simulate a writer whose order cannot be reconstructed.
/// Normal peers share one History, as tested by the late-close scenario above.
#[test]
fn unordered_positions_survive_reopen_and_only_an_acknowledged_choice_resolves_them() {
    let root = TempDir::new().unwrap();
    block_on(async {
        let worker = ProfileWorker::start(root.path().into(), ProfileMode::Normal)
            .await
            .unwrap();
        let client = worker.client();
        let mut history = History::new(client.clone());
        let mut independent = History::new(client.clone());
        let (mut a, ta, mut left) = open(&mut history).await;
        let (mut b, tb, mut right) = open(&mut independent).await;
        for (p, t, track, at) in [(&mut a, ta, &mut left, 700), (&mut b, tb, &mut right, 12)] {
            p.observe(t.load, clock(at));
            let command = p.command(Action::Seek(Duration::from_secs(at))).unwrap();
            track.submitted(p, t, command, Some(Control::Seek));
            track.receipt(p, t, command, true);
            assert!(
                finish(track.observe(p, t, Activity::Playback, Instant::now(), |_| panic!())).await
            );
        }
        assert!(right.progress(&b, tb).is_none());
        let mut reopened = History::new(client.clone());
        let (mut p, t, mut track) = open(&mut reopened).await;
        p.observe(t.load, clock(1));
        assert!(
            track
                .observe(&mut p, t, Activity::Playback, Instant::now(), |_| panic!(
                    "ambiguous progress cannot auto-seek"
                ))
                .is_none()
        );
        let offers = track.resume_choices(&p, t);
        assert_eq!(offers.len(), 2);
        let selected = offers
            .into_iter()
            .find(|offer| offer.position() == Duration::from_secs(12))
            .unwrap();
        let stale = track.review_choice(&p, t, selected).unwrap();
        assert!(track.review_choice(&p, ta, selected).is_none());
        p.observe(
            t.load,
            State {
                duration: Some(Duration::from_secs(900)),
                ..clock(1)
            },
        );
        assert!(track.resume_choices(&p, t).is_empty());
        assert!(track.review_choice(&p, t, selected).is_none());
        p.observe(t.load, clock(1));

        for applied in [false, true] {
            let review = track.review_choice(&p, t, selected).unwrap();
            let command = p.command(Action::Seek(selected.position())).unwrap();
            track.submitted(&p, t, command, Some(Control::Seek));
            assert!(track.bind_resolution(&p, t, review));
            assert!(track.resume_choices(&p, t).is_empty());
            assert!(track.progress(&p, t).is_none());
            track.receipt(&p, t, command, applied);
            if applied {
                p.observe(t.load, clock(13));
            }
            assert_eq!(
                finish(track.observe(&mut p, t, Activity::Playback, Instant::now(), |_| panic!()))
                    .await,
                applied
            );
            if !applied {
                assert_eq!(track.resume_choices(&p, t).len(), 2);
            }
        }
        assert_eq!(
            track.progress(&p, t).unwrap().position,
            Duration::from_secs(13)
        );
        assert!(track.resume_choices(&p, t).is_empty());
        assert!(!track.accepts_resolution(&p, t, &stale));

        let mut fresh = History::new(client);
        let (p, t, read) = open(&mut fresh).await;
        assert_eq!(
            read.progress(&p, t).unwrap().position,
            Duration::from_secs(13)
        );
        worker.shutdown().unwrap();
    });
}
