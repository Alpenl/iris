//! Explicit M3-2l exercise. A's confirmed position drives the session.
//! Pair actual pictures by their render deadlines. Only the independent
//! observer reads the painted marker and joint locations.
//! Keep this in a separate test binary. Other libmpv tests must not start
//! decoders in the same harness while we sample both live outputs.
#[path = "sync_group/capture.rs"]
mod capture;
use iris_core::{Action, Command, Receipt, Session};
use iris_media::{
    FOLLOWER_PREROLL, FollowerFrames, Frame, Playback, PlaybackInput, PlaybackOptions,
    PlaybackStats, VideoOutput,
};
use std::{
    path::Path,
    rc::Rc,
    sync::mpsc::{self, Receiver, SyncSender},
    time::{Duration, Instant},
};

const FRONT: &[u8] = include_bytes!("../../../tests/probes/sync_group/camera-a.mkv");
const BACK: &[u8] = include_bytes!("../../../tests/probes/sync_group/camera-b.mkv");
const ARM: &[u8] = include_bytes!("../../../tests/probes/sync_group/arm.c3d");
const VIDEO_TOLERANCE: i64 = 50;
const BACK_OFFSET: i64 = 400;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Picture {
    time_ms: i64,
    joints: [(i64, i64); 3],
}

fn inspect(frame: &Frame, back: bool) -> Option<Picture> {
    let Frame::Bgra {
        width: 64,
        height: 48,
        bgra,
    } = frame
    else {
        return None;
    };
    let mut bits = 0;
    for bit in 0..13 {
        let start = (64 * 3 + 4 + bit * 4) * 4;
        match bgra.get(start..start + 3)? {
            channels if channels.iter().all(|&c| c >= 230) => bits |= 1 << bit,
            channels if channels.iter().all(|&c| c <= 25) => {}
            _ => return None,
        }
    }
    if bits & 0x1001 != 0x1001 || (bits & 0x800 != 0) != back {
        return None;
    }
    let mut dots = [(0, 0, 0); 3];
    for (i, pixel) in bgra.as_chunks::<4>().0.iter().enumerate() {
        let joint = match pixel {
            [221..=255, 0..=31, 0..=31, _] => 0,
            [0..=31, 221..=255, 0..=31, _] => 1,
            [0..=31, 0..=31, 221..=255, _] => 2,
            _ => continue,
        };
        dots[joint].0 += i as i64 % 64;
        dots[joint].1 += i as i64 / 64;
        dots[joint].2 += 1;
    }
    dots.iter()
        .all(|&(_, _, count)| count == 9)
        .then_some(Picture {
            time_ms: ((bits >> 1) & 1023) * 10 - 1000,
            joints: dots.map(|(x, y, _)| (if back { 63 - x / 9 } else { x / 9 }, y / 9)),
        })
}

struct Video {
    session: Session,
    player: Playback,
    wake: Rc<Receiver<()>>,
    back: bool,
    frame: Option<Picture>,
    stamp: Duration,
    stats: PlaybackStats,
    pending: Option<Command>,
    follower: Option<FollowerFrames>,
    received: Vec<i64>,
    received_stamps: Vec<i64>,
}

impl Video {
    fn open(folder: &Path, back: bool, notify: SyncSender<()>, wake: Rc<Receiver<()>>) -> Self {
        let path = folder.join(if back { "b.mkv" } else { "a.mkv" });
        std::fs::write(&path, if back { BACK } else { FRONT }).unwrap();
        let mut session = Session::default();
        let id = session.begin().unwrap();
        let mut options = PlaybackOptions::new(VideoOutput::Software);
        options.input = if back {
            PlaybackInput::SilentFollower
        } else {
            PlaybackInput::SyncMaster
        };
        let player = Playback::start_with_output(id, path, 0.into(), options, move || {
            let _ = notify.try_send(());
        })
        .unwrap();
        let mut video = Self {
            session,
            player,
            wake,
            back,
            frame: None,
            stamp: Duration::ZERO,
            stats: PlaybackStats::default(),
            pending: None,
            follower: None,
            received: Vec::new(),
            received_stamps: Vec::new(),
        };
        video.wait(|v| v.session.state().duration.is_some() && v.frame.is_some());
        video.pause(true);
        video
    }

    fn observe(&mut self, mut update: iris_media::Update) {
        assert!(self.session.observe(update.id, update.state));
        self.stats = update.stats;
        if let Some(follower) = &mut self.follower {
            for (stamp, frame) in update.pictures() {
                self.received_stamps.push(stamp.as_millis() as i64);
                self.received.push(inspect(frame, true).unwrap().time_ms);
            }
            follower.observe(&mut update);
            assert!(update.frame.is_none(), "untimed follower image");
        } else if let Some(frame) = update.frame {
            self.stamp = update.frame_position.unwrap();
            self.frame = Some(inspect(&frame, self.back).expect("missing marker or joint"));
        }
        for receipt in update.receipts {
            assert_eq!(
                receipt,
                Receipt::Applied(self.pending.take().expect("unsolicited receipt"))
            );
        }
    }

    fn wait(&mut self, until: impl FnMut(&Self) -> bool) {
        self.wait_with(|| {}, until);
    }

    fn wait_with(&mut self, mut sample_peer: impl FnMut(), mut until: impl FnMut(&Self) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            // Take both delivery slots before inspecting pixels or processing
            // receipts. Otherwise the cost of inspecting A shifts B's sample.
            let next = self.player.take();
            sample_peer();
            if let Some(next) = next {
                self.observe(next.unwrap());
            }
            if self.pending.is_none() && until(self) {
                return;
            }
            assert!(
                self.wake
                    .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                    .is_ok(),
                "back={} state={:?}, frame={:?}, pending={:?}",
                self.back,
                self.session.state(),
                self.frame,
                self.pending
            );
        }
    }

    fn send(&mut self, action: Action) {
        assert!(self.pending.is_none());
        let command = self.session.command(action).unwrap();
        self.player.send(command).unwrap();
        self.pending = Some(command);
    }

    fn pause(&mut self, paused: bool) {
        if self.session.state().paused != paused {
            self.send(Action::Toggle);
            self.wait(|v| v.session.state().paused == paused);
        }
    }

    fn seek(&mut self, ms: i64) {
        self.follower = None;
        self.received.clear();
        self.received_stamps.clear();
        self.frame = None;
        self.send(Action::Seek(Duration::from_millis(ms.try_into().unwrap())));
        self.wait(|v| v.frame.is_some());
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Sample {
    Ready(Picture),
    Drift(i64),
    Missing,
    Outside,
}

impl Sample {
    fn picture(self) -> Option<Picture> {
        match self {
            Self::Ready(frame) => Some(frame),
            _ => None,
        }
    }

    fn at(self, time_ms: i64, tolerance: i64) -> Self {
        if let Self::Ready(frame) = self {
            let drift = frame.time_ms - time_ms;
            if drift.abs() > tolerance {
                return Self::Drift(drift);
            }
        }
        self
    }
}

impl Video {
    fn clock(&self) -> i64 {
        self.session.state().position.as_millis() as i64
    }

    fn next(&mut self, sample_peer: impl FnMut()) {
        let last = self.frame.unwrap().time_ms;
        self.wait_with(sample_peer, |v| v.frame.unwrap().time_ms > last);
    }

    fn step(&mut self) {
        let previous = self.frame.unwrap().time_ms;
        self.send(Action::FrameForward);
        self.wait(|v| v.session.state().paused && v.frame.unwrap().time_ms > previous);
    }

    fn speed(&mut self, percent: u16) {
        self.send(Action::SpeedPercent(percent));
        self.wait(|v| v.session.state().speed_percent == percent);
    }

    fn counters(&self) -> serde_json::Value {
        serde_json::json!({
            "vo_dropped": self.stats.vo_dropped_frames,
            "decoder_dropped": self.stats.decoder_dropped_frames,
        })
    }
}

/// Explicit selection of the master and followers. Dropping the group has
/// no transport side effects and never hands out a global media-key token.
struct Group<'a> {
    master: &'a mut Video,
    back: &'a mut Video,
    joints: capture::Capture<'a>,
}

#[derive(Default)]
struct Samples {
    // Host elapsed time and both independently painted markers. Never feed
    // observations back into scheduling or leave out late pictures.
    frames: Vec<[i64; 3]>,
    drift: Vec<i64>,
    pose: Vec<i64>,
    // B and skeleton actually eligible for display with each master picture.
    // Keep a missing sample as None, including in the drift control.
    presentation: Vec<[Option<i64>; 2]>,
    back_updates: Vec<i64>,
    // Master session position, master frame position, B deliveries so far.
    timing: Vec<[i64; 3]>,
}

impl Group<'_> {
    fn readings(&self) -> (Sample, Sample) {
        self.readings_at(self.master.clock())
    }

    fn readings_at(&self, now: i64) -> (Sample, Sample) {
        // Discontinuous ranges are measured from the source PTS, not
        // inferred from the last picture returned by the renderer.
        let back = match now {
            2200..2700 => Sample::Missing,
            -400..5200 => self.back.frame.map_or(Sample::Missing, Sample::Ready),
            _ => Sample::Outside,
        };
        let pose = self.joints.sample(now + 1000);
        (back.at(now, VIDEO_TOLERANCE), pose.at(now, 5))
    }

    fn play(&mut self) {
        let start = self.master.session.state().position;
        self.back.follower = Some(FollowerFrames::new(
            self.back.player.id(),
            start,
            start + Duration::from_millis(BACK_OFFSET as u64),
        ));
        self.back.received.clear();
        self.back.received_stamps.clear();
        let deadline = Instant::now() + FOLLOWER_PREROLL;
        self.back.send(Action::Toggle);
        // The deadline is independent of B's progress, including a gap or EOF.
        while Instant::now() < deadline {
            if let Some(next) = self.back.player.take() {
                self.back.observe(next.unwrap());
            }
            let _ = self
                .back
                .wake
                .recv_timeout(deadline.saturating_duration_since(Instant::now()));
        }
        self.master.send(Action::Toggle);
    }

    fn pause(&mut self) {
        for stream in [&mut *self.master, &mut *self.back] {
            if !stream.session.state().paused {
                stream.send(Action::Toggle);
            }
        }
        for stream in [&mut *self.master, &mut *self.back] {
            stream.wait(|v| v.session.state().paused);
        }
        self.back.follower = None;
    }

    fn seek(&mut self, ms: i64) {
        self.master.seek(ms);
        let actual = self.master.clock();
        assert_eq!(actual, ms);
        if (-400..5200).contains(&actual) {
            self.back.seek(actual + BACK_OFFSET);
        }
    }

    /// Independent visual check at instants present in all three streams.
    fn verify_pose(&self, ms: i64) {
        let front = self.master.frame.unwrap();
        assert_eq!(front.time_ms, ms);
        assert_eq!(
            self.readings(),
            (Sample::Ready(front), Sample::Ready(front))
        );
    }

    // Drive real paused decoders through two common 200 ms periods.
    // The secondary schedule comes solely from the known frame rates.
    // Its marker is strictly an oracle, never a source of seek targets.
    fn verify_cadence(&mut self) {
        self.seek(800);
        self.verify_pose(800);
        let mut follower_ms = 800;
        for t in (840..=1200).step_by(40) {
            self.master.step();
            if follower_ms + 50 <= t {
                self.back.step();
                follower_ms += 50;
            }
            assert_eq!(self.master.clock(), t);
            assert_eq!(self.master.frame.unwrap().time_ms, t);
            assert_eq!(self.back.clock(), follower_ms + 400);
            assert_eq!(self.back.frame.unwrap().time_ms, follower_ms);
            let (follower, arm) = self.readings();
            assert_eq!(follower.picture(), self.back.frame);
            assert_eq!(arm.picture(), self.master.frame);
            if follower_ms == t {
                self.verify_pose(t);
            }
        }
    }

    fn play_until(&mut self, until: i64) -> Samples {
        let start = Instant::now();
        let mut samples = Samples::default();
        while self.master.frame.unwrap().time_ms < until {
            // Each player has just one replaceable delivery slot. Service
            // both on either wake, including while the master is between
            // frames. Only a new master image triggers a measurement.
            self.master.next(|| {
                if let Some(next) = self.back.player.take() {
                    self.back.observe(next.unwrap());
                }
            });
            samples.back_updates.append(&mut self.back.received);
            if let Some(buffer) = &mut self.back.follower
                && let Some(frame) = buffer.take_due(
                    self.master.stamp,
                    self.master.session.state().speed_percent,
                    self.back.session.state().speed_percent,
                )
            {
                self.back.frame = Some(inspect(&frame, true).expect("missing marker or joint"));
            }
            let front = self.master.frame.unwrap();
            let back = self.back.frame.unwrap();
            samples.timing.push([
                self.master.clock(),
                self.master.stamp.as_millis() as i64,
                self.back.received_stamps.len() as i64,
            ]);
            samples.frames.push([
                start.elapsed().as_micros() as i64,
                front.time_ms,
                back.time_ms,
            ]);
            samples.drift.push(back.time_ms - front.time_ms);
            // A new session notification can be a frame ahead of the image.
            // Visibility and the pose must use the same time as frame selection.
            let (video, skeleton) = self.readings_at(self.master.stamp.as_millis() as i64);
            let visible = video.picture();
            let pose = skeleton.picture();
            if let Some(pose) = pose {
                assert_eq!(pose.joints, front.joints);
            }
            samples.presentation.push([
                visible.map(|picture| picture.time_ms - front.time_ms),
                pose.map(|picture| picture.time_ms - front.time_ms),
            ]);

            // Retain the independent session-clock observations for diagnosis.
            let (b, arm) = self.readings();
            if let Some(visible) = b.picture() {
                assert!((visible.time_ms - self.master.clock()).abs() <= VIDEO_TOLERANCE);
            }
            if let Some(visible) = arm.picture() {
                assert!((visible.time_ms - self.master.clock()).abs() <= 5);
                samples.pose.push(visible.time_ms - front.time_ms);
                if visible.time_ms == front.time_ms {
                    assert_eq!(visible.joints, front.joints);
                }
            }
        }
        samples
    }
}

#[test]
fn measured_alignment_on_two_video_clocks_and_an_external_skeleton() {
    let dir = tempfile::tempdir().unwrap();
    let (notify, wake) = mpsc::sync_channel(1);
    let wake = Rc::new(wake);
    let mut primary = Video::open(dir.path(), false, notify.clone(), Rc::clone(&wake));
    primary.seek(400);
    primary.pause(false);
    let mut single = Vec::new();
    while primary.frame.unwrap().time_ms < 800 {
        primary.next(|| {});
        single.push(primary.frame.unwrap().time_ms);
    }
    primary.pause(true);
    println!(
        "single {}",
        serde_json::json!({
            "master_ms":single, "master_counters":primary.counters(),
        })
    );

    let mut follower = Video::open(dir.path(), true, notify, wake);
    let positions = {
        let mut group = Group {
            master: &mut primary,
            back: &mut follower,
            joints: capture::Capture::decode(ARM).unwrap(),
        };
        // Negative control: matching local times is wrong by 400 ms.
        group.master.seek(1000);
        group.back.seek(1000);
        assert_eq!(group.master.frame.unwrap().time_ms, 1000);
        let wrong = group.back.frame.unwrap().time_ms - group.master.frame.unwrap().time_ms;
        assert_eq!(wrong, -400);
        assert_eq!(group.readings().0, Sample::Drift(wrong));
        assert!(group.readings().0.picture().is_none());

        group.verify_cadence();
        group.seek(800);
        group.verify_pose(800);
        group.play();
        let preroll = std::mem::take(&mut group.back.received);
        let Samples {
            frames,
            drift: stable,
            pose,
            presentation,
            back_updates,
            timing,
        } = group.play_until(1200);
        let back_stamps = std::mem::take(&mut group.back.received_stamps);
        assert_eq!(back_stamps.len(), preroll.len() + back_updates.len());
        // libmpv resets drop counters at a seek. Snapshot the actual run
        // before the speed change and the subsequent realignment.
        let master_counters = group.master.counters();
        let back_counters = group.back.counters();
        assert!(!group.master.session.state().paused);
        assert!(!group.back.session.state().paused);
        assert_eq!(stable.len(), pose.len());
        assert_eq!(stable.len(), presentation.len());
        assert!(
            stable.len() >= 2
                && back_updates.iter().any(|&ms| ms > 800)
                && frames.iter().any(|&[_, _, ms]| ms > 800)
                && stable.iter().all(|ms| ms.abs() <= VIDEO_TOLERANCE)
                && presentation
                    .iter()
                    .zip(&stable)
                    .all(|([video, arm], drift)| {
                        *video == Some(*drift) && arm.is_some_and(|ms| ms.abs() <= 5)
                    }),
            "stable_drift_ms={stable:?} presentation={presentation:?} frames={frames:?} timing={timing:?} back_stamps_ms={back_stamps:?} preroll_ms={preroll:?} back_updates_ms={back_updates:?} master_counters={master_counters} back_counters={back_counters}"
        );
        group.back.speed(200);
        let speed_start = group.back.frame.unwrap().time_ms;
        let Samples {
            frames: fast_frames,
            drift: fast,
            presentation: fast_presentation,
            back_updates: fast_updates,
            ..
        } = group.play_until(1600);
        let fast_master = group.master.counters();
        let fast_back = group.back.counters();
        assert_eq!(group.master.session.state().speed_percent, 100);
        assert_eq!(group.back.session.state().speed_percent, 200);
        // A stalled observer can reach the end of this interval before
        // the speed change. Require new pictures on both clocks and
        // compare their actual markers as well as the reported position.
        assert!(
            fast.last().is_some_and(|&ms| ms > VIDEO_TOLERANCE)
                && fast_presentation
                    .last()
                    .is_some_and(|[video, _]| video.is_none())
                && fast_frames
                    .last()
                    .is_some_and(|&[_, _, ms]| ms > speed_start)
                && fast_updates
                    .last()
                    .zip(back_updates.last())
                    .is_some_and(|(last, before)| last > before)
                && matches!(group.readings().0, Sample::Drift(ms) if ms > VIDEO_TOLERANCE),
            "double_speed_drift_ms={fast:?} frames={fast_frames:?} speed_start_ms={speed_start} back_updates_ms={fast_updates:?} master_counters={fast_master} back_counters={fast_back}"
        );
        group.pause();
        group.back.speed(100);
        let start = Instant::now();
        group.seek(1800);
        group.verify_pose(1800);
        let elapsed = start.elapsed();
        println!(
            "paired {}",
            serde_json::json!({
                "initial_error_ms":wrong, "stable_drift_ms":stable,
                "timing":timing,"back_stamps_ms":back_stamps,
                "frames":frames, "double_speed_frames":fast_frames,
                "preroll_ms":preroll,
                "back_updates_ms":back_updates,
                "c3d_vs_picture_ms":pose,
                "presentation_drift_ms":presentation,
                "double_speed_presentation_drift_ms":fast_presentation,
                "double_speed_drift_ms":fast, "double_speed_start_ms":speed_start,
                "seek_and_realign_us":elapsed.as_micros(),
                "double_speed_back_updates_ms":fast_updates,
                "master_counters":master_counters, "back_counters":back_counters,
                "double_speed_master_counters":fast_master, "double_speed_back_counters":fast_back,
            })
        );

        // B resolves a seek in the gap to a nearby picture. Never present
        // this as current. A must also continue when B remains paused.
        group.seek(2400);
        let landed = group.back.frame.unwrap().time_ms;
        assert!(!(2200..2700).contains(&landed));
        let (b, arm) = group.readings();
        assert_eq!(b, Sample::Missing);
        assert_eq!(arm.picture(), group.master.frame);
        group.master.pause(false);
        group.play_until(2960);
        group.master.pause(true);
        assert!(matches!(group.readings().0, Sample::Drift(ms) if ms < -VIDEO_TOLERANCE));
        group.seek(3200);
        group.verify_pose(3200);
        group.seek(3400);
        assert_eq!(
            group.readings(),
            (Sample::Ready(group.master.frame.unwrap()), Sample::Missing)
        );
        group.seek(3600);
        group.verify_pose(3600);
        group.seek(5000);
        group.play();
        group.play_until(5520);
        group.master.pause(true);
        group.back.wait(|v| v.session.state().ended);
        assert_eq!(group.readings(), (Sample::Outside, Sample::Outside));
        println!(
            "gaps {}",
            serde_json::json!({
                "back_missing_ms":[2200,2700], "wrist_missing_ms":[3400,3600],
                "back_seek_to_2400_landed_ms":landed,
                "followers_end_ms":5200, "master_ms":group.master.clock(),
                "master_counters":group.master.counters(),
            })
        );
        group.seek(4400);
        group.verify_pose(4400);
        (group.master.clock(), group.back.clock())
    };

    assert_eq!(positions, (4400, 4800));
    follower.seek(1200);
    assert_eq!(primary.clock(), 4400);
    primary.seek(2000);
    assert_eq!(follower.clock(), 1200);
    primary.player.shutdown().unwrap();
    follower.player.shutdown().unwrap();
}
