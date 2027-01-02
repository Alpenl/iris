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
        .begin(&player, target, &request, None, true, |_| None)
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

async fn start_worker(root: &TempDir) -> ProfileWorker {
    ProfileWorker::start(root.path().into(), ProfileMode::Normal)
        .await
        .unwrap()
}

fn observe(
    track: &mut Tracking,
    player: &mut Player,
    t: Target,
    at: Instant,
) -> Option<Checkpoint> {
    track.observe(player, t, Activity::Playback, at, |_| panic!())
}

async fn db_revision(worker: &ProfileWorker) -> Result<u64, DbError> {
    worker
        .client()
        .submit(|db| db.revision())
        .unwrap()
        .recv()
        .await
        .unwrap()
}

#[test]
fn open_delivery_order_cannot_reverse_two_explicit_user_opens() {
    let root = TempDir::new().unwrap();
    block_on(async {
        let worker = start_worker(&root).await;
        let mut history = History::new(worker.client());
        let start = Instant::now();
        let mut prepare = || {
            let mut player = Player::default();
            let request = player.open("same.mkv".into()).unwrap();
            let t = history
                .target(ProfileMode::Normal, key(&history.client), request.id())
                .unwrap();
            let task = history
                .begin(&player, t, &request, None, true, |_| None)
                .unwrap();
            (player, t, task)
        };
        let (mut first, a, slow) = prepare();
        let (mut second, b, fast) = prepare();
        let mut current = fast.await.unwrap();
        for tick in [0, 1] {
            second.observe(b.load, clock(20 + tick));
            finish(observe(
                &mut current,
                &mut second,
                b,
                start + Duration::from_secs(tick),
            ))
            .await;
        }
        let mut old = slow.await.unwrap();
        first.observe(a.load, clock(400));
        finish(observe(
            &mut old,
            &mut first,
            a,
            start + Duration::from_secs(2),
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
        let worker = start_worker(&root).await;
        let mut history = History::new(worker.client());
        let (mut player, t, mut track) = open(&mut history).await;
        let start = Instant::now();
        for n in [0, 1] {
            player.observe(t.load, clock(16 + n));
            finish(observe(
                &mut track,
                &mut player,
                t,
                start + Duration::from_secs(n),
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
        assert_eq!(db_revision(&worker).await, Ok(2));
        drop(history);
        worker.shutdown().unwrap();
    });
}

#[test]
fn new_window_rewatch_revokes_an_old_snapshot_even_if_old_close_runs_last() {
    let root = TempDir::new().unwrap();
    block_on(async {
        let worker = start_worker(&root).await;
        let mut history = History::new(worker.client());
        let (mut a, ta, mut old) = open(&mut history).await;
        let (mut b, tb, mut new) = open(&mut history).await;
        let start = Instant::now();
        for tick in [0, 1] {
            a.observe(ta.load, clock(700 + tick));
            assert!(observe(&mut old, &mut a, ta, start + Duration::from_secs(tick)).is_none());
        }
        let late = old.finish(&a, ta).unwrap();
        b.observe(tb.load, clock(300));
        let seek = b.command(Action::Seek(Duration::from_secs(11))).unwrap();
        new.submitted(&b, tb, seek, Some(Control::Seek));
        b.observe(tb.load, clock(12));
        new.receipt(&b, tb, seek, true);
        let current = observe(&mut new, &mut b, tb, start + Duration::from_secs(3));
        assert!(finish(current).await);
        assert_eq!(
            new.progress(&b, tb).unwrap().position,
            Duration::from_secs(12)
        );
        assert!(!finish(new.finish(&b, tb)).await);
        b.close();
        a.close();
        assert_eq!(late.await, Ok(false));
        assert_eq!(db_revision(&worker).await, Ok(1));
        drop(history);
        worker.shutdown().unwrap();
    });
}

#[test]
fn delayed_seek_receipt_from_an_old_window_cannot_undo_a_confirmed_rewatch() {
    let root = TempDir::new().unwrap();
    block_on(async {
        let worker = start_worker(&root).await;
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
        assert!(finish(observe(&mut live, &mut b, tb, Instant::now())).await);
        a.observe(ta.load, clock(770));
        old.receipt(&a, ta, first, true);
        assert!(observe(&mut old, &mut a, ta, Instant::now()).is_none());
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
        let worker = start_worker(&root).await;
        let mut history = History::new(worker.client());
        let (mut player, t, mut track) = open(&mut history).await;
        for mode in [ProfileMode::Private, ProfileMode::Safe] {
            assert!(history.target(mode, t.media, t.load).is_none());
        }
        let now = Instant::now();
        for n in [0, 1] {
            player.observe(t.load, clock(20 + n));
            assert!(observe(&mut track, &mut player, t, now + Duration::from_secs(n)).is_none());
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
        assert_eq!(db_revision(&worker).await, Ok(0));
        worker.shutdown().unwrap();
    });
}

#[test]
fn commands_interrupt_coverage_until_the_matching_receipts_and_observed_pause() {
    let root = TempDir::new().unwrap();
    block_on(async {
        let worker = start_worker(&root).await;
        let mut history = History::new(worker.client());
        let (mut player, t, mut track) = open(&mut history).await;
        let start = Instant::now();
        player.observe(t.load, clock(1));
        finish(observe(&mut track, &mut player, t, start)).await;
        let first = player.command(Action::SeekBy(1)).unwrap();
        let second = player.command(Action::Toggle).unwrap();
        track.submitted(&player, t, first, Some(Control::Seek));
        track.submitted(&player, t, second, Some(Control::Pause));
        player.observe(t.load, clock(2));
        track.receipt(&player, t, second, true);
        assert!(observe(&mut track, &mut player, t, start + Duration::from_secs(1)).is_none());
        track.receipt(&player, t, first, true);
        assert!(observe(&mut track, &mut player, t, start + Duration::from_secs(2)).is_none());
        assert_eq!(track.progress(&player, t), None);
        player.observe(
            t.load,
            State {
                paused: true,
                ..clock(3)
            },
        );
        assert!(
            finish(observe(
                &mut track,
                &mut player,
                t,
                start + Duration::from_secs(3)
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
        let worker = start_worker(&root).await;
        let mut history = History::new(worker.client());
        let (mut player, t, mut track) = open(&mut history).await;
        let start = Instant::now();
        for n in 0..=5 {
            player.observe(t.load, clock(30 + n));
            let save = observe(&mut track, &mut player, t, start + Duration::from_secs(n));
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
            observe(
                &mut track,
                &mut player,
                t,
                start + Duration::from_millis(5500)
            )
            .is_none()
        );
        player.observe(t.load, clock(36));
        assert!(observe(&mut track, &mut player, t, start + Duration::from_secs(6)).is_none());
        player.observe(
            t.load,
            State {
                ended: true,
                ..clock(1000)
            },
        );
        let eof = observe(&mut track, &mut player, t, start + Duration::from_secs(7));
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
        let worker = start_worker(&root).await;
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
            finish(observe(
                &mut track,
                &mut player,
                t,
                start + Duration::from_secs(5)
            ))
            .await
        );
        let end = track.finish(&player, t);
        player.close();
        finish(end).await;
        drop(history);
        worker.shutdown().unwrap();

        let next = start_worker(&root).await;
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
        let worker = start_worker(&root).await;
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
            assert!(finish(observe(track, p, t, Instant::now())).await);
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
                finish(observe(&mut track, &mut p, t, Instant::now())).await,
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

#[test]
fn a_late_open_cannot_overwrite_a_rewatch_after_the_newer_window_closed() {
    let root = TempDir::new().unwrap();
    block_on(async {
        let worker = start_worker(&root).await;
        let mut history = History::new(worker.client());
        let mut slow = Player::default();
        let first = slow.open("same.mkv".into()).unwrap();
        let old = history
            .target(ProfileMode::Normal, key(&history.client), first.id())
            .unwrap();
        let (mut newer, t, mut track) = open(&mut history).await;
        let now = Instant::now();
        assert!(newer.observe(t.load, clock(400)));
        let seek = newer
            .command(Action::Seek(Duration::from_secs(12)))
            .unwrap();
        track.submitted(&newer, t, seek, Some(Control::Seek));
        assert!(newer.observe(t.load, clock(12)));
        track.receipt(&newer, t, seek, true);
        assert!(finish(observe(&mut track, &mut newer, t, now)).await);
        assert!(!finish(track.finish(&newer, t)).await);
        newer.close();

        // The slow window was still checking its path. Its opening did not
        // hold a live progress row while the new window was playing.
        let mut delayed = history
            .begin(&slow, old, &first, None, true, |_| None)
            .unwrap()
            .await
            .unwrap();
        for n in [0, 1] {
            assert!(slow.observe(old.load, clock(400 + n)));
            assert!(observe(&mut delayed, &mut slow, old, now + Duration::from_secs(n)).is_none());
        }
        assert_eq!(
            delayed.progress(&slow, old).unwrap().position,
            Duration::from_secs(12)
        );
        assert!(delayed.finish(&slow, old).is_none());
        assert_eq!(db_revision(&worker).await, Ok(1));
        drop(history);
        worker.shutdown().unwrap();
    });
}

async fn local(history: &mut History, path: &Path) -> (Player, Target, Tracking) {
    if !path.exists() {
        std::fs::write(path, b"local").unwrap();
    }
    open_media(history, path, key(&history.client)).await
}

async fn open_media(
    history: &mut History,
    path: &Path,
    media: MediaKey,
) -> (Player, Target, Tracking) {
    let mut player = Player::default();
    let request = player.open(path.to_owned()).unwrap();
    let target = history
        .target(ProfileMode::Normal, media, request.id())
        .unwrap();
    let standalone = if media.is_loose() {
        crate::library::resolve_position(
            &history.client,
            path.to_owned(),
            iris_base::rt::CancelToken::new(),
        )
        .await
        .unwrap()
        .unwrap()
        .standalone
    } else {
        None
    };
    let mut tracking = history
        .begin(&player, target, &request, standalone, true, |_| None)
        .unwrap()
        .await
        .unwrap();
    tracking.remember_local(
        &request,
        iris_base::fs_util::FileStamp::follow(path).unwrap(),
    );
    (player, target, tracking)
}

fn seek(track: &mut Tracking, player: &mut Player, target: Target, position: u64) -> Checkpoint {
    player.observe(target.load, clock(0));
    let command = player
        .command(Action::Seek(Duration::from_secs(position)))
        .unwrap();
    track.submitted(player, target, command, Some(Control::Seek));
    player.observe(target.load, clock(position));
    track.receipt(player, target, command, true);
    observe(track, player, target, Instant::now()).unwrap()
}

async fn recent(worker: &ProfileWorker) -> Vec<iris_data::db::Recent> {
    worker
        .client()
        .submit(|db| db.recent())
        .unwrap()
        .recv()
        .await
        .unwrap()
        .unwrap()
}

#[test]
fn clear_recent_excludes_a_closed_window_but_keeps_its_progress_and_a_new_open() {
    let root = TempDir::new().unwrap();
    block_on(async {
        let worker = start_worker(&root).await;
        let mut history = History::new(worker.client());
        let old = root.path().join("old.mkv");
        let moved = root.path().join("moved.mkv");
        let (mut a, ta, mut first) = local(&mut history, &old).await;
        let pending = seek(&mut first, &mut a, ta, 401);
        let final_save = first.finish(&a, ta);
        a.close();
        let clears = history.clears.clone();
        let deleted = worker
            .client()
            .submit(move |db| clears.clear_recent(db))
            .unwrap();
        assert_eq!(deleted.recv().await.unwrap(), Ok(0));
        assert_eq!(pending.await, Ok(true));
        assert!(!finish(final_save).await);
        assert!(recent(&worker).await.is_empty());
        let (mut b, tb, mut second) = local(&mut history, &moved).await;
        assert_eq!(
            second.progress(&b, tb).unwrap().position,
            Duration::from_secs(401)
        );
        assert_eq!(seek(&mut second, &mut b, tb, 12).await, Ok(true));
        let items = recent(&worker).await;
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].path, moved.to_str().unwrap());
        assert_eq!(
            iris_app::resume::saved(items[0].progress.as_ref().unwrap())
                .unwrap()
                .position,
            Duration::from_secs(12)
        );
        assert_eq!(db_revision(&worker).await, Ok(2));
        drop(history);
        worker.shutdown().unwrap();
    });
}

#[test]
fn clear_progress_invalidates_live_rows_unresolved_opens_and_prepared_first_writes() {
    let root = TempDir::new().unwrap();
    block_on(async {
        let worker = start_worker(&root).await;
        let mut history = History::new(worker.client());
        let path = root.path().join("item.mkv");
        let mut slow = Player::default();
        let request = slow.open(path.clone()).unwrap();
        let slow_target = history
            .target(ProfileMode::Normal, key(&history.client), request.id())
            .unwrap();
        let (mut a, ta, mut first) = local(&mut history, &path).await;
        let pending = seek(&mut first, &mut a, ta, 500);
        let clear = || {
            let clears = history.clears.clone();
            worker
                .client()
                .submit(move |db| clears.clear_progress(db))
                .unwrap()
        };
        assert_eq!(clear().recv().await.unwrap(), Ok(0));
        assert_eq!(pending.await, Ok(false));
        assert_eq!(first.progress(&a, ta), None);
        assert!(first.finish(&a, ta).is_none());
        assert!(
            history
                .begin(&slow, slow_target, &request, None, true, |_| None)
                .is_none()
        );
        assert!(recent(&worker).await.is_empty());
        assert_eq!(db_revision(&worker).await, Ok(0));
        let (mut b, tb, mut second) = local(&mut history, &path).await;
        assert_eq!(second.progress(&b, tb), None);
        assert_eq!(seek(&mut second, &mut b, tb, 17).await, Ok(true));
        let late = seek(&mut second, &mut b, tb, 22);
        let clears = history.clears.clone();
        let deleted = worker
            .client()
            .submit(move |db| clears.clear_progress(db))
            .unwrap();
        assert_eq!(deleted.recv().await.unwrap(), Ok(1));
        assert_eq!(late.await, Ok(false));
        assert_eq!(second.progress(&b, tb), None);
        let (c, tc, reopened) = local(&mut history, &path).await;
        assert_eq!(reopened.progress(&c, tc), None);
        let recent = recent(&worker).await;
        assert_eq!(recent.len(), 1);
        assert_eq!(recent[0].path, path.to_str().unwrap());
        assert_eq!(recent[0].media_key(), Some(tb.media));
        assert!(recent[0].progress.is_none());
        drop(history);
        worker.shutdown().unwrap();
    });
}

#[test]
fn superseded_close_cannot_republish_a_previous_path_after_relink() {
    let root = TempDir::new().unwrap();
    block_on(async {
        let worker = start_worker(&root).await;
        let mut history = History::new(worker.client());
        let old = root.path().join("old.mkv");
        let moved = root.path().join("moved.mkv");
        let (mut a, ta, mut first) = local(&mut history, &old).await;
        let late = seek(&mut first, &mut a, ta, 700);
        let (mut b, tb, mut second) = local(&mut history, &moved).await;
        assert_eq!(seek(&mut second, &mut b, tb, 12).await, Ok(true));
        assert_eq!(late.await, Ok(false));
        assert!(first.finish(&a, ta).is_none());
        assert_eq!(seek(&mut second, &mut b, tb, 21).await, Ok(true));
        let rows = worker
            .client()
            .submit(|db| db.list(Collection::Queue, "recent/"))
            .unwrap()
            .recv()
            .await
            .unwrap()
            .unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].1.revision, 1);
        assert_eq!(rows[0].1.value, moved.to_str().unwrap().as_bytes());
        assert_eq!(db_revision(&worker).await, Ok(2));
        drop(history);
        worker.shutdown().unwrap();
    });
}

#[test]
fn authorized_scan_binds_a_playing_file_before_import_and_delayed_saves_use_the_same_row() {
    use iris_app::resume::progress_key;
    use iris_base::rt::CancelToken;
    use iris_data::library::LibraryIndex;
    for seeded in [false, true] {
        let root = TempDir::new().unwrap();
        let folder = root.path().canonicalize().unwrap().join("media");
        std::fs::create_dir(&folder).unwrap();
        let path = folder.join("one.mp4");
        std::fs::write(&path, b"verified bytes").unwrap();
        block_on(async {
            let worker = start_worker(&root).await;
            let client = worker.client();
            let mut history = History::new(client.clone());
            let (loose, _) = crate::library::loose(&client, &path).unwrap();
            let (mut a, ta, mut first) = open_media(&mut history, &path, loose).await;
            if seeded {
                assert_eq!(seek(&mut first, &mut a, ta, 12).await, Ok(true));
            }
            let pending = seek(&mut first, &mut a, ta, 42);
            let (_, keys) = crate::library::prepare(&client, folder, CancelToken::new())
                .await
                .unwrap()
                .publish(&client)
                .await
                .unwrap();
            let indexed = keys[1].unwrap();
            assert!(!indexed.is_loose());
            assert_eq!(first.row.file.indexed(), Some(indexed));
            let stored = || {
                client
                    .submit(move |db| {
                        let indexed_key = progress_key(indexed);
                        let record = db.get(Collection::Progress, &indexed_key).unwrap();
                        assert!(
                            db.get(Collection::Progress, &progress_key(loose))
                                .unwrap()
                                .is_none()
                        );
                        let library = LibraryIndex::open(db).unwrap();
                        assert!(library.view().get(indexed).is_some());
                        let files = db.recent().unwrap();
                        if let Some(r) = record.as_ref() {
                            assert_eq!(files.len(), 1);
                            assert_eq!(files[0].progress.as_ref(), Some(&r.value));
                        }
                        record.map(|r| {
                            (
                                r.revision,
                                iris_app::resume::saved(&r.value)
                                    .unwrap()
                                    .position
                                    .as_secs(),
                            )
                        })
                    })
                    .unwrap()
            };
            assert_eq!(stored().recv().await.unwrap(), seeded.then_some((2, 12)));
            assert_eq!(pending.await, Ok(true));
            assert_eq!(
                stored().recv().await.unwrap(),
                Some((2 + u64::from(seeded), 42))
            );
            let late = seek(&mut first, &mut a, ta, 401);
            let (mut b, tb, mut second) = open_media(&mut history, &path, indexed).await;
            assert!(Rc::ptr_eq(&first.row, &second.row));
            assert_eq!(seek(&mut second, &mut b, tb, 17).await, Ok(true));
            assert_eq!(late.await, Ok(false));
            assert_eq!(
                stored().recv().await.unwrap(),
                Some((3 + u64::from(seeded), 17))
            );
            assert_eq!(seek(&mut first, &mut a, ta, 9).await, Ok(true));
            assert_eq!(
                stored().recv().await.unwrap(),
                Some((4 + u64::from(seeded), 9))
            );
            drop(history);
            worker.shutdown().unwrap();
            let reopened = start_worker(&root).await;
            let mut history = History::new(reopened.client());
            let (p, t, tracked) = open_media(&mut history, &path, indexed).await;
            assert_eq!(
                tracked.progress(&p, t).unwrap().position,
                Duration::from_secs(9)
            );
            drop(history);
            reopened.shutdown().unwrap();
        });
    }
}

#[test]
fn a_negative_lookup_cannot_outlive_registration() {
    use iris_base::rt::CancelToken;
    let root = TempDir::new().unwrap();
    let path = root.path().canonicalize().unwrap().join("one.mp4");
    std::fs::write(&path, b"one").unwrap();
    block_on(async {
        let worker = start_worker(&root).await;
        let client = worker.client();
        let mut history = History::new(client.clone());
        let mut player = Player::default();
        let request = player.open(path.clone()).unwrap();
        let crate::library::Position {
            media: loose,
            stamp,
            standalone: revision,
        } = crate::library::resolve_position(&client, path.clone(), CancelToken::new())
            .await
            .unwrap()
            .unwrap();
        assert!(loose.is_loose());
        let old = history
            .target(ProfileMode::Normal, loose, request.id())
            .unwrap();
        let delayed = history
            .begin(&player, old, &request, revision, true, |_| None)
            .unwrap();
        let indexed =
            crate::library::add(&client, path.clone(), stamp.unwrap(), CancelToken::new())
                .await
                .unwrap();
        assert!(matches!(delayed.await, Err(DbError::Stale)));
        assert_eq!(db_revision(&worker).await, Ok(1));
        let (mut b, tb, mut second) = open_media(&mut history, &path, indexed).await;
        assert_eq!(seek(&mut second, &mut b, tb, 17).await, Ok(true));
        assert_eq!(db_revision(&worker).await, Ok(2));
        drop(history);
        worker.shutdown().unwrap();
    });
}

#[test]
fn a_delayed_lookup_cannot_reclaim_the_last_closed_window_after_indexing() {
    use iris_base::rt::CancelToken;
    for closed_first in [false, true] {
        let root = TempDir::new().unwrap();
        let path = root.path().canonicalize().unwrap().join("one.mp4");
        std::fs::write(&path, b"one").unwrap();
        block_on(async {
            let worker = start_worker(&root).await;
            let client = worker.client();
            let mut history = History::new(client.clone());
            let mut slow = Player::default();
            let request = slow.open(path.clone()).unwrap();
            let (loose, stamp) = crate::library::loose(&client, &path).unwrap();
            let (mut a, ta, mut first) = open_media(&mut history, &path, loose).await;
            if closed_first {
                assert_eq!(seek(&mut first, &mut a, ta, 12).await, Ok(true));
                drop(first);
                a.close();
            } else {
                crate::library::add(&client, path.clone(), stamp, CancelToken::new())
                    .await
                    .unwrap();
                assert_eq!(seek(&mut first, &mut a, ta, 12).await, Ok(true));
                drop(first);
                a.close();
            }
            let indexed = crate::library::add(&client, path, stamp, CancelToken::new())
                .await
                .unwrap();
            let old = history
                .target(ProfileMode::Normal, indexed, request.id())
                .unwrap();
            let mut late = history
                .begin(&slow, old, &request, None, true, |_| None)
                .unwrap()
                .await
                .unwrap();
            let now = Instant::now();
            for n in [0, 1] {
                assert!(slow.observe(old.load, clock(400 + n)));
                assert!(observe(&mut late, &mut slow, old, now + Duration::from_secs(n)).is_none());
            }
            assert!(late.finish(&slow, old).is_none());
            assert_eq!(db_revision(&worker).await, Ok(2));
            drop(history);
            worker.shutdown().unwrap();
        });
    }
}
