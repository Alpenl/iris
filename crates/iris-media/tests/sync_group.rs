//! Explicit, test-only M3-2l exercise. A session's confirmed position is
//! the clock. Only the observer reads the painted marker and joint locations.
//! Keep this in a separate test binary. Other libmpv tests must not start
//! decoders in the same harness while we sample both live outputs.
#[path = "sync_group/capture.rs"]
mod capture;
use iris_core::{Action, Command, Receipt, Session};
use iris_media::{Frame, Playback, PlaybackStats};
use std::{
    path::Path,
    sync::mpsc::{self, Receiver},
    time::{Duration, Instant},
};

const FRONT: &[u8] = include_bytes!("../../../tests/probes/sync_group/camera-a.mkv");
const BACK: &[u8] = include_bytes!("../../../tests/probes/sync_group/camera-b.mkv");
const ARM: &[u8] = include_bytes!("../../../tests/probes/sync_group/arm.c3d");
const VIDEO_TOLERANCE: i64 = 50;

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
    wake: Receiver<()>,
    back: bool,
    frame: Option<Picture>,
    stats: PlaybackStats,
    pending: Option<Command>,
}

impl Video {
    fn open(folder: &Path, back: bool) -> Self {
        let path = folder.join(if back { "b.mkv" } else { "a.mkv" });
        std::fs::write(&path, if back { BACK } else { FRONT }).unwrap();
        let mut session = Session::default();
        let id = session.begin().unwrap();
        let (notify, wake) = mpsc::sync_channel(1);
        let player = Playback::start(id, path, 0, move || {
            let _ = notify.try_send(());
        })
        .unwrap();
        let mut video = Self {
            session,
            player,
            wake,
            back,
            frame: None,
            stats: PlaybackStats::default(),
            pending: None,
        };
        video.wait(|v| v.session.state().duration.is_some() && v.frame.is_some());
        video.pause(true);
        video
    }

    fn read(&mut self) {
        let Some(next) = self.player.take() else {
            return;
        };
        let update = next.unwrap();
        assert!(self.session.observe(update.id, update.state));
        self.stats = update.stats;
        if let Some(frame) = update.frame {
            self.frame = Some(inspect(&frame, self.back).expect("missing marker or joint"));
        }
        for receipt in update.receipts {
            assert_eq!(
                receipt,
                Receipt::Applied(self.pending.take().expect("unsolicited receipt"))
            );
        }
    }

    fn wait(&mut self, until: impl Fn(&Self) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            self.read();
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

    fn next(&mut self) {
        let last = self.frame.unwrap().time_ms;
        self.wait(|v| v.frame.unwrap().time_ms > last);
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

impl Group<'_> {
    fn readings(&self) -> (Sample, Sample) {
        let now = self.master.clock();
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

    fn pause(&mut self, paused: bool) {
        // Dispatch both first. Neither session depends on the other's clock.
        for stream in [&mut *self.master, &mut *self.back] {
            if stream.session.state().paused != paused {
                stream.send(Action::Toggle);
            }
        }
        for stream in [&mut *self.master, &mut *self.back] {
            stream.wait(|v| v.session.state().paused == paused);
        }
    }

    fn seek(&mut self, ms: i64) {
        self.master.seek(ms);
        let actual = self.master.clock();
        assert_eq!(actual, ms);
        if (-400..5200).contains(&actual) {
            self.back.seek(actual + 400);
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

    fn play_until(&mut self, until: i64) -> (Vec<i64>, Vec<i64>) {
        let mut offsets = Vec::new();
        let mut pose_offsets = Vec::new();
        while self.master.frame.unwrap().time_ms < until {
            self.master.next();
            self.back.read();
            let front = self.master.frame.unwrap();
            let back = self.back.frame.unwrap();
            offsets.push(back.time_ms - front.time_ms);
            let (b, arm) = self.readings();
            if let Some(visible) = b.picture() {
                assert!((visible.time_ms - self.master.clock()).abs() <= VIDEO_TOLERANCE);
            }
            if let Some(visible) = arm.picture() {
                assert!((visible.time_ms - self.master.clock()).abs() <= 5);
                pose_offsets.push(visible.time_ms - front.time_ms);
                if visible.time_ms == front.time_ms {
                    assert_eq!(visible.joints, front.joints);
                }
            }
        }
        (offsets, pose_offsets)
    }
}

#[test]
fn measured_alignment_on_two_video_clocks_and_an_external_skeleton() {
    let dir = tempfile::tempdir().unwrap();
    let mut primary = Video::open(dir.path(), false);
    primary.seek(400);
    primary.pause(false);
    let mut single = Vec::new();
    while primary.frame.unwrap().time_ms < 800 {
        primary.next();
        single.push(primary.frame.unwrap().time_ms);
    }
    primary.pause(true);
    println!(
        "single {}",
        serde_json::json!({
            "master_ms":single, "master_counters":primary.counters(),
        })
    );

    let mut follower = Video::open(dir.path(), true);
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

        group.seek(800);
        group.verify_pose(800);
        group.pause(false);
        let (stable, pose) = group.play_until(1200);
        assert_eq!(stable.len(), pose.len());
        assert!(
            stable.len() >= 2
                && stable
                    .iter()
                    .filter(|ms| ms.abs() <= VIDEO_TOLERANCE)
                    .count()
                    * 2
                    >= stable.len(),
            "stable_drift_ms={stable:?} master_counters={} back_counters={}",
            group.master.counters(),
            group.back.counters()
        );
        group.back.speed(200);
        let (fast, _) = group.play_until(1600);
        assert_eq!(group.master.session.state().speed_percent, 100);
        assert!(matches!(group.readings().0, Sample::Drift(ms) if ms > VIDEO_TOLERANCE));
        group.pause(true);
        group.back.speed(100);
        let start = Instant::now();
        group.seek(1800);
        group.verify_pose(1800);
        let elapsed = start.elapsed();
        println!(
            "paired {}",
            serde_json::json!({
                "initial_error_ms":wrong, "stable_drift_ms":stable,
                "c3d_vs_picture_ms":pose,
                "double_speed_drift_ms":fast, "seek_and_realign_us":elapsed.as_micros(),
                "master_counters":group.master.counters(),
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
        group.pause(false);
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
