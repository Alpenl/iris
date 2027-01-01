//! Two seconds of synthetic PCM. Locate the two test pulses; no speech
//! model, subtitle input, installation, network, or user directory is used.
use super::*;
use crate::profile::{Location, ProfileWorker};
use iris_app::Player;
use iris_base::rt::{ThreadRole, spawn_thread};
use iris_data::{
    db::Collection,
    library::{AuthorizedFile, LibraryIndex},
};
use iris_plugin_host::{
    grants::Scope,
    highlights::{
        Generation, Id, Scene,
        study::{AudioBlock, SourceClock, Track},
    },
    jobs::ResourceId,
    manifest::ManifestIndex,
    session::Session,
};
use std::{fs, path::PathBuf};

const STUDY: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../examples/plugins/study/plugin.json"
));

fn wav() -> Vec<u8> {
    let mut bytes = b"RIFF".to_vec();
    bytes.extend_from_slice(&64_036_u32.to_le_bytes());
    bytes
        .extend_from_slice(b"WAVEfmt \x10\0\0\0\x01\0\x01\0\x80\x3e\0\0\0\x7d\0\0\x02\0\x10\0data");
    bytes.extend_from_slice(&64_000_u32.to_le_bytes());
    for n in 0..32_000 {
        let pulse: i16 = match n {
            4_000 => 1,
            24_000 => 2,
            _ => 0,
        };
        bytes.extend_from_slice(&pulse.to_le_bytes());
    }
    bytes
}

fn writer(location: Location) -> ProfileWorker {
    block_on(ProfileWorker::start_with(
        location,
        ProfileMode::Normal,
        |_, _| ((), None),
    ))
    .unwrap()
    .0
}

struct Fixture {
    root: PathBuf,
    path: PathBuf,
    worker: ProfileWorker,
    target: Target,
    plan: LocalPlan<'static>,
    media_sha256: [u8; 32],
    _home: tempfile::TempDir,
}

fn submit_sync<T: Send + 'static>(
    client: &ProfileClient,
    f: impl FnOnce(&mut iris_data::db::Database<'_>) -> T + Send + 'static,
) -> T {
    block_on(client.submit(f).unwrap().recv()).unwrap()
}

impl Fixture {
    fn new() -> Self {
        let home = tempfile::tempdir().unwrap();
        let root = home.path().canonicalize().unwrap();
        let dir = root.join("media");
        fs::create_dir(&dir).unwrap();
        let (path, bytes) = (dir.join("markers.wav"), wav());
        fs::write(&path, &bytes).unwrap();
        let worker = writer(Location::Create {
            parent: root.clone(),
            portable: false,
        });
        let client = worker.client();
        let row = AuthorizedFile {
            path: path.clone(),
            captured: None,
        };
        let base = submit_sync(&client, |db| LibraryIndex::open(db).unwrap().revision());
        let scan = base.scan(&dir, [Ok(row)]).unwrap();
        let media = submit_sync(&client, move |db| {
            let mut library = LibraryIndex::open(db).unwrap();
            library.publish(db, scan).unwrap();
            library.view().entries().next().unwrap().key
        });
        let load = Player::default().open(path.clone()).unwrap().id();
        let target = Target {
            mode: ProfileMode::Normal,
            session: client.session_id(),
            media,
            load,
        };
        let generation = Generation {
            media: Id(7),
            context: Id(2),
            seek: Id(1),
        };
        let scene = Scene {
            key: media,
            generation,
            duration_ms: 2000,
            live: false,
        };
        let plan = LocalPlan {
            job: 101,
            resource: ResourceId {
                profile: client.profile_id(),
                account: 0,
                source: 1,
                object: media.content.0,
                revision: media.revision.0,
                representation: 1,
            },
            track: Track {
                scene,
                name: "audio.original",
                revision: Id(42),
            },
            clock: SourceClock {
                zero_pts: 1500,
                numerator: 1,
                denominator: 1000,
            },
            audio_sha256: content_sha256(&bytes[44..]),
            recognizer_sha256: content_sha256(b"test only - synthetic pulse locations, v1"),
        };
        let media_sha256 = content_sha256(&bytes);
        Self {
            root,
            path,
            worker,
            target,
            plan,
            media_sha256,
            _home: home,
        }
    }

    fn restart(mut self) -> Self {
        self.worker.shutdown().unwrap();
        self.worker = writer(Location::Reopen {
            parent: self.root.clone(),
            portable: false,
            expected: Some(self.target.media.profile.0),
            inspect: false,
        });
        let client = self.worker.client();
        assert_ne!(client.session_id(), self.target.session);
        self.target.session = client.session_id();
        self.target.load = Player::default().open(self.path.clone()).unwrap().id();
        (
            self.plan.track.scene.generation.media,
            self.plan.track.revision,
        ) = (Id(19), Id(82));
        self
    }

    fn session_with(
        &self,
        owner: &str,
        edit_manifest: impl FnOnce(&mut serde_json::Value),
        test: impl FnOnce(&mut Host<'_>),
    ) {
        let mut manifest: serde_json::Value = serde_json::from_slice(STUDY).unwrap();
        manifest["id"] = owner.into();
        edit_manifest(&mut manifest);
        let mut index = ManifestIndex::default();
        let registration = index
            .register(&serde_json::to_vec(&manifest).unwrap())
            .unwrap();
        let g = self.plan.track.scene.generation;
        let scope = Scope::normal(self.target.media.profile.0, 11, g.context.0, g.media.0);
        let mut session = Session::enabled(registration.clone(), scope);
        test(&mut Host {
            index: &index,
            registration: &registration,
            instance: 1,
            session: &mut session,
            scope,
            access: self.plan.access(),
            source: None,
        });
    }

    fn session(&self, owner: &str, test: impl FnOnce(&mut Host<'_>)) {
        self.session_with(
            owner,
            |m| {
                m["permissions"]
                    .as_array_mut()
                    .unwrap()
                    .push("media_enhance".into())
            },
            test,
        );
    }

    fn open(&self, host: &mut Host<'_>, resume: bool) -> Result<Task, ErrorCode> {
        Task::open(
            host,
            &self.worker.client(),
            self.target,
            self.media_sha256,
            self.plan,
            resume,
        )
    }

    fn process(&self, task: &mut Task, host: &Host<'_>, second: usize) -> ProcessedBlock {
        let bytes = fs::read(&self.path).unwrap();
        assert_eq!(content_sha256(&bytes), self.media_sha256);
        assert_eq!(content_sha256(&bytes[44..]), self.plan.audio_sha256);
        let begin = 44 + second * 32_000;
        let samples: Vec<i16> = bytes[begin..begin + 32_000]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|b| i16::from_le_bytes(*b))
            .collect();
        let pts = 1500 + second as i64 * 1000;
        let block = AudioBlock::Samples {
            pts: pts..pts + 1000,
            mono_16khz: &samples,
        };
        task.job
            .process(host, self.plan, block, pulse_segments)
            .unwrap()
    }

    fn rows(&self) -> Vec<(String, iris_data::db::Record)> {
        submit_sync(&self.worker.client(), |db| {
            db.list(Collection::Queue, "transcription/").unwrap()
        })
    }

    fn confirm_pulses(&self, host: &mut Host<'_>, bump_seek: bool) -> (Task, LocalPlan<'static>) {
        grant(host, self.plan.access());
        let (mut task, mut plan) = (self.open(host, false).unwrap(), self.plan);
        for second in 0..2 {
            let block = self.process(&mut task, host, second);
            if bump_seek {
                plan.track.scene.generation.seek.0 += 1;
            }
            task.confirm(host, plan, block).unwrap();
        }
        (task, plan)
    }
}

fn pulse_segments<T: serde::de::DeserializeOwned>(pcm: &[i16]) -> Result<T, ErrorCode> {
    let at = pcm.iter().position(|n| *n > 0).unwrap();
    let (mark, start) = (pcm[at], at / 16);
    serde_json::from_value(serde_json::json!([{
        "segment_id": format!("pulse.{mark}"),
        "text": format!("脉冲 {mark}"),
        "start_ms": start.to_string(),
        "end_ms": (start + 50).to_string(),
    }]))
    .map_err(|_| ErrorCode::InvalidArgument)
}

fn grant(host: &mut Host<'_>, access: Access) {
    let deadline = Instant::now() + Duration::from_secs(60);
    host.session
        .grant(host.index, Requester::User, access, deadline)
        .unwrap();
}

fn choose_export(host: &mut Host<'_>, path: &std::path::Path, plan: LocalPlan<'_>) -> NewFile {
    let selected = NewFile::selected(path).unwrap();
    grant(host, output_access(&selected, plan));
    selected
}

fn on_worker_thread(run: impl FnOnce(Fixture) + Send + 'static) {
    spawn_thread(ThreadRole::PluginPoolWorker, move || run(Fixture::new()))
        .unwrap()
        .join()
        .unwrap();
}

fn on_worker_fixture(run: impl FnOnce(&Fixture) + Send + 'static) {
    on_worker_thread(move |f| {
        run(&f);
        f.worker.shutdown().unwrap();
    });
}

fn on_study_session(run: impl FnOnce(&Fixture, &mut Host<'_>) + Send + 'static) {
    on_worker_fixture(move |f| f.session("example.study", |h| run(f, h)));
}

fn cycle_audio_to(
    player: &mut Player,
    load: iris_app::LoadId,
    state: &mut iris_app::State,
    ctl: &mut Controller,
    next: AudioTrack,
) -> TrackGeneration {
    use crate::ui::study::playback::observe_study_transcription_tick;
    let cmd = player.command(iris_app::Action::CycleAudio).unwrap();
    state.audio = Some(next);
    assert!(player.observe(load, *state));
    assert!(observe_study_transcription_tick(
        ctl,
        player.state().audio,
        &[iris_app::Receipt::Applied(cmd)],
    ));
    ctl.current_generation()
}

const fn audio_track(ordinal: usize, count: usize, revision: u64) -> AudioTrack {
    AudioTrack {
        ordinal,
        count,
        revision,
    }
}

fn open_player(
    name: &str,
    secs: u64,
    track: AudioTrack,
) -> (Player, iris_app::LoadId, iris_app::State) {
    let mut player = Player::default();
    let load = player.open(name.into()).unwrap().id();
    let state = iris_app::State {
        duration: Some(Duration::from_secs(secs)),
        audio: Some(track),
        ..iris_app::State::default()
    };
    assert!(player.observe(load, state));
    (player, load, state)
}

fn assert_running(ctl: &Controller, expected: TrackGeneration, pts: i64, segs: usize) {
    let cur = (
        ctl.phase,
        ctl.confirmed_pts_ms,
        ctl.segments,
        ctl.current_generation(),
    );
    assert_eq!(cur, (Phase::Running, Some(pts), segs, expected));
}

fn start_controller(
    track: Option<AudioTrack>,
    id: &str,
    version: &str,
    seed: u8,
    license: &str,
) -> (Controller, TrackGeneration) {
    let mut ctl = Controller::new(track);
    ctl.select_provider(LocalProvider::validated(id, version, [seed; 32], license).unwrap());
    ctl.apply(Control::Start, track);
    let generation = ctl.current_generation();
    (ctl, generation)
}

fn assert_cancelled(ctl: &Controller) {
    assert_eq!(
        (ctl.phase, ctl.confirmed_pts_ms, ctl.segments),
        (Phase::Cancelled, None, 0)
    );
}

fn assert_stale_cancelled(
    ctl: &mut Controller,
    stale: TrackGeneration,
    track: Option<AudioTrack>,
    expected: TrackGeneration,
) {
    assert_eq!(
        ctl.confirm_progress(stale, track, 2000, 2, true),
        Err(ErrorCode::StaleHandle)
    );
    assert_cancelled(ctl);
    assert_eq!(ctl.current_generation(), expected);
}

#[test]
fn a_revoked_racing_or_superseded_export_never_replaces_a_user_file() {
    on_study_session(|fixture, host| {
        let (task, plan) = fixture.confirm_pulses(host, false);
        let (confirmed, path) = (fixture.rows(), fixture.root.join("output.srt"));
        let sel = choose_export(host, &path, plan);
        let mut revoked = task.export(host, plan, sel).unwrap();
        assert!(!revoked.advance(host, plan, 2).unwrap());
        host.session.revoke(Capability::MediaEnhance);
        assert_eq!(revoked.advance(host, plan, 2), Err(ErrorCode::Denied));
        assert_eq!(revoked.publish(host, plan), Err(ErrorCode::Denied));
        assert!(!path.exists());

        let sel = choose_export(host, &path, plan);
        let mut stale = task.export(host, plan, sel).unwrap();
        assert!(!stale.advance(host, plan, 3).unwrap());
        assert_eq!(fixture.rows(), confirmed);
        fixture.session("example.study", |other| {
            grant(other, plan.access());
            assert_eq!(fixture.open(other, true).unwrap().job.next_pts(), 3500);
        });
        assert_eq!(stale.advance(host, plan, 3), Err(ErrorCode::StaleHandle));
        assert_eq!(stale.publish(host, plan), Err(ErrorCode::StaleHandle));
        assert!(!path.exists());

        let latest = fixture.open(host, true).unwrap();
        let sel = choose_export(host, &path, plan);
        let mut racing = latest.export(host, plan, sel).unwrap();
        assert!(racing.advance(host, plan, 1024).unwrap());
        fs::write(&path, b"user work").unwrap();
        assert_eq!(racing.publish(host, plan), Err(ErrorCode::IoError));
        assert_eq!(fs::read(&path).unwrap(), b"user work");
        let has_part = fixture
            .root
            .read_dir()
            .unwrap()
            .any(|r| r.unwrap().file_name().to_string_lossy().ends_with(".part"));
        assert!(!has_part);
    });
}

#[test]
fn a_full_profile_queue_is_backpressure_and_never_replays_a_rejected_create() {
    on_study_session(|fixture, host| {
        grant(host, fixture.plan.access());
        let client = fixture.worker.client();
        let (started, started_rx) = std::sync::mpsc::channel();
        let (release, gate) = std::sync::mpsc::channel();
        let inflight = client
            .submit(move |_| {
                started.send(()).unwrap();
                gate.recv_timeout(Duration::from_secs(5)).unwrap();
            })
            .unwrap();
        started_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        let mut admitted = Vec::new();
        while let Ok(pending) = client.submit(|_| ()) {
            admitted.push(pending);
        }
        let rejected = fixture.open(host, false);
        release.send(()).unwrap();
        assert!(matches!(rejected, Err(ErrorCode::Backpressure)));
        block_on(inflight.recv()).unwrap();
        for request in admitted {
            block_on(request.recv()).unwrap();
        }
        assert!(fixture.rows().is_empty());
        let created = fixture.open(host, false).unwrap();
        assert_eq!((created.job.next_pts(), fixture.rows().len()), (1500, 1));
    });
}

#[test]
fn stale_input_rejected_before_a_profile_write() {
    on_study_session(|fixture, host| {
        let client = fixture.worker.client();
        grant(host, fixture.plan.access());
        let private = Target {
            mode: ProfileMode::Private,
            ..fixture.target
        };
        let previous = Target {
            session: fixture.target.session.wrapping_add(1),
            ..fixture.target
        };
        let bad_sha = content_sha256(b"a different media revision");
        for (target, sha, expected) in [
            (private, fixture.media_sha256, ErrorCode::Denied),
            (previous, fixture.media_sha256, ErrorCode::Denied),
            (fixture.target, bad_sha, ErrorCode::StaleHandle),
        ] {
            let err = Task::open(host, &client, target, sha, fixture.plan, false).err();
            assert_eq!(err, Some(expected));
        }
        assert!(fixture.rows().is_empty());
        let mut job = fixture.open(host, false).unwrap();
        let (receipt, late) = (fixture.rows(), fixture.process(&mut job, host, 0));
        host.session.revoke(Capability::TranscribeAudio);
        grant(host, fixture.plan.access());
        assert_eq!(
            job.confirm(host, fixture.plan, late),
            Err(ErrorCode::StaleHandle)
        );
        assert_eq!(fixture.rows(), receipt);
    });
}

#[test]
fn an_interrupted_local_task_requires_a_new_grant_and_resumes_at_the_original_tick() {
    on_worker_thread(|first| {
        first.session("example.study", |host| {
            assert!(first.open(host, false).is_err() && first.rows().is_empty());
            grant(host, first.plan.access());
            let mut task = first.open(host, false).unwrap();
            let processed = first.process(&mut task, host, 0);
            let mut jumped = first.plan;
            jumped.track.scene.generation.seek = Id(29);
            task.confirm(host, jumped, processed).unwrap();
            assert_eq!(task.job.next_pts(), 2500);
            let _unconfirmed = first.process(&mut task, host, 1);
        });
        let saved = first.rows();
        assert_eq!(
            (saved.len(), saved[0].0.as_str()),
            (1, "transcription/0000000000000065")
        );
        let second = first.restart();
        second.session("example.other", |host| {
            grant(host, second.plan.access());
            assert!(matches!(
                second.open(host, true),
                Err(ErrorCode::StaleHandle)
            ));
            assert_eq!(second.rows(), saved);
        });
        second.session("example.study", |host| {
            assert!(second.open(host, true).is_err());
            grant(host, second.plan.access());
            let mut task = second.open(host, true).unwrap();
            assert_eq!(task.job.next_pts(), 2500);
            let processed = second.process(&mut task, host, 1);
            task.confirm(host, second.plan, processed).unwrap();
            assert_eq!(task.job.next_pts(), 3500);
            let path = second.root.join("verified.srt");
            assert!(
                task.export(host, second.plan, NewFile::selected(&path).unwrap())
                    .is_err()
            );
            let selected = choose_export(host, &path, second.plan);
            let unselected = NewFile::selected(&second.root.join("other.srt")).unwrap();
            assert!(task.export(host, second.plan, unselected).is_err());
            let mut output = task.export(host, second.plan, selected).unwrap();
            assert_eq!(
                output.advance(host, second.plan, 0),
                Err(ErrorCode::Backpressure)
            );
            while !output.advance(host, second.plan, 3).unwrap() {
                assert!(!path.exists());
            }
            let bytes = concat!(
                "1\n00:00:00,250 --> 00:00:00,300\n脉冲 1\n\n",
                "2\n00:00:01,500 --> 00:00:01,550\n脉冲 2\n\n",
            )
            .as_bytes();
            assert!(!path.exists());
            assert_eq!(output.publish(host, second.plan), Ok(content_sha256(bytes)));
            assert_eq!(fs::read(&path).unwrap(), bytes);
        });
        assert_eq!(fs::read(&second.path).unwrap(), wav());
        second.worker.shutdown().unwrap();
    });
}

#[test]
fn ordinary_controller_gates_on_explicit_local_provider_survives_seek_and_cancels_on_track_switch()
{
    use Control::*;
    let (track_a, track_b) = (Some(audio_track(1, 2, 1)), Some(audio_track(2, 2, 1)));
    let mut ctl = Controller::new(track_a);
    let check = |c: &Controller, phase, buttons: &[Control]| {
        assert_eq!((c.phase(), c.controls(true).as_slice()), (phase, buttons));
    };

    assert!(ctl.controls(false).is_empty() && ctl.status_detail(false).is_none());
    check(&ctl, Phase::Idle, &[Start]);
    assert!(ctl.apply(Start, track_a).contains("本地转写模型"));
    assert_eq!(ctl.phase(), Phase::Idle);

    for (id, seed) in [
        (" \t ", 1),
        ("local.asr\u{202E}", 1),
        ("local.whisper-tiny", 0),
    ] {
        let res = LocalProvider::validated(id, "0.0.1", [seed; 32], "MIT");
        assert_eq!(res, Err(ErrorCode::InvalidArgument));
    }

    let provider = LocalProvider::validated("local.whisper-tiny", "0.0.1", [9; 32], "MIT").unwrap();
    ctl.select_provider(provider);
    let initial_gen = ctl.current_generation();
    ctl.apply(Start, track_a);
    let run_a = ctl.current_generation();
    assert!(run_a.track == track_a && run_a.generation > initial_gen.generation);
    check(&ctl, Phase::Running, &[Pause, Cancel]);

    assert!(ctl.observe_playback_seek_or_speed(track_a));
    ctl.confirm_progress(run_a, track_a, 1500, 1, false)
        .unwrap();
    ctl.apply(Pause, track_a);
    check(&ctl, Phase::Paused, &[Resume, Cancel, ExportSrt]);
    ctl.apply(Resume, track_a);
    assert_eq!(ctl.phase(), Phase::Running);

    assert!(!ctl.observe_playback_seek_or_speed(track_b));
    assert_cancelled(&ctl);
    let after_switch = ctl.current_generation();
    assert!(after_switch.track == track_b && after_switch.generation > run_a.generation);
    assert_stale_cancelled(&mut ctl, run_a, track_b, after_switch);

    ctl.apply(Start, track_b);
    let run_b = ctl.current_generation();
    assert!(run_b.track == track_b && run_b.generation > after_switch.generation);
    ctl.confirm_progress(run_b, track_b, 2000, 2, true).unwrap();
    check(&ctl, Phase::Completed, &[ExportSrt, Start]);
    assert!(
        ctl.status_detail(true)
            .unwrap()
            .contains("音轨 2/2 · 修订 1")
    );
}

#[test]
fn cycle_audio_increments_generation_cancels_work_and_rejects_late_callbacks_without_mutation() {
    use crate::ui::study::playback::observe_study_transcription_tick;
    use iris_app::{Action, Receipt};

    let (track_1, track_2) = (audio_track(1, 2, 1), audio_track(2, 2, 1));
    let (mut player, load, mut state) = open_player("timeline.mkv", 12, track_1);
    let (mut ctl, gen_1) = start_controller(
        player.state().audio,
        "local.whisper-small",
        "0.0.2",
        7,
        "Apache-2.0",
    );
    assert_eq!(gen_1.track, Some(track_1));
    ctl.confirm_progress(gen_1, Some(track_1), 1000, 1, false)
        .unwrap();

    let cancelled_gen = cycle_audio_to(&mut player, load, &mut state, &mut ctl, track_2);
    assert_cancelled(&ctl);
    assert!(cancelled_gen.track == Some(track_2) && cancelled_gen.generation > gen_1.generation);

    for observed_track in [Some(track_2), Some(track_1)] {
        assert_stale_cancelled(&mut ctl, gen_1, observed_track, cancelled_gen);
    }

    ctl.apply(Control::Start, player.state().audio);
    let gen_2 = ctl.current_generation();
    assert!(gen_2.track == Some(track_2) && gen_2.generation > cancelled_gen.generation);
    ctl.confirm_progress(gen_2, Some(track_2), 500, 1, false)
        .unwrap();
    let stale_err = ctl.confirm_progress(gen_1, Some(track_2), 9999, 99, true);
    assert_eq!(stale_err, Err(ErrorCode::StaleHandle));
    assert_running(&ctl, gen_2, 500, 1);

    cycle_audio_to(&mut player, load, &mut state, &mut ctl, track_1);
    ctl.apply(Control::Start, player.state().audio);
    let gen_3 = ctl.current_generation();
    assert!(gen_3.track == Some(track_1) && gen_3.generation > gen_2.generation);
    for (g, trk, pts, seg, done) in [
        (gen_1, Some(track_1), 1500, 2, true),
        (gen_3, Some(track_2), 600, 1, false),
    ] {
        assert_eq!(
            ctl.confirm_progress(g, trk, pts, seg, done),
            Err(ErrorCode::StaleHandle)
        );
        assert_running(&ctl, gen_3, 0, 0);
    }

    ctl.confirm_progress(gen_3, Some(track_1), 400, 1, false)
        .unwrap();
    let (c1, c2) = (
        player.command(Action::CycleAudio).unwrap(),
        player.command(Action::CycleAudio).unwrap(),
    );
    assert!(observe_study_transcription_tick(
        &mut ctl,
        Some(track_1),
        &[Receipt::Applied(c1), Receipt::Applied(c2)]
    ));
    let round_trip_gen = ctl.current_generation();
    assert!(round_trip_gen.generation > gen_3.generation);
    assert_stale_cancelled(&mut ctl, gen_3, Some(track_1), round_trip_gen);
}

#[test]
fn a_seek_receipt_cannot_mask_a_reorder_in_an_idle_or_completed_panel() {
    use crate::ui::study::playback::observe_study_transcription_tick;
    use iris_app::{Action, Receipt};

    let first = audio_track(1, 2, 41);
    let reordered = audio_track(1, 2, 42);
    let (player, _, _) = open_player("two-tracks.mkv", 10, first);
    let seek = player
        .command(Action::Seek(Duration::from_secs(3)))
        .unwrap();
    let (mut completed, old) = start_controller(Some(first), "local.detector", "0.0.1", 5, "MIT");
    completed
        .confirm_progress(old, Some(first), 2000, 1, true)
        .unwrap();
    for mut ctl in [Controller::new(Some(first)), completed] {
        let prior = ctl.current_generation();
        let stop = iris_base::rt::CancelToken::new();
        assert!(ctl.bind_operation(&stop));
        observe_study_transcription_tick(&mut ctl, Some(reordered), &[Receipt::Applied(seek)]);
        let now = ctl.current_generation();
        assert_eq!(now.track, Some(reordered));
        assert!(now.generation > prior.generation);
        assert!(stop.is_cancelled());
        assert!(!ctl.controls(true).contains(&Control::ExportSrt));
    }
}

#[test]
fn same_tick_round_trip_invalidates_pending_transcript_work_but_rejected_switch_does_not() {
    use crate::ui::study::playback::observe_study_transcription_tick;
    use iris_app::{Action, Receipt};
    let first = audio_track(1, 2, 3);
    let (player, _, _) = open_player("two-tracks.mkv", 10, first);
    let mut ctl = Controller::new(Some(first));
    let prior = ctl.current_generation();
    let stop = iris_base::rt::CancelToken::new();
    assert!(ctl.bind_operation(&stop));
    let cycle = || player.command(Action::CycleAudio).unwrap();
    let speed = player.command(Action::SpeedPercent(150)).unwrap();
    observe_study_transcription_tick(
        &mut ctl,
        Some(first),
        &[Receipt::Rejected(cycle()), Receipt::Applied(speed)],
    );
    assert_eq!(ctl.current_generation(), prior);
    assert!(!stop.is_cancelled());
    observe_study_transcription_tick(
        &mut ctl,
        Some(first),
        &[Receipt::Applied(cycle()), Receipt::Applied(cycle())],
    );
    assert!(stop.is_cancelled());
    assert_ne!(ctl.current_generation(), prior);
    let fresh = iris_base::rt::CancelToken::new();
    assert!(ctl.bind_operation(&fresh));
    assert!(!fresh.is_cancelled());
}

#[test]
fn track_reorder_with_same_ordinal_increments_generation_and_rejects_old_order_callbacks() {
    use crate::ui::study::playback::observe_study_transcription_tick;
    use iris_app::Action;

    let (order_1, order_2) = (audio_track(1, 3, 10), audio_track(1, 3, 11));
    let (mut player, load, mut state) = open_player("reordered.mkv", 10, order_1);
    assert!(player.command(Action::SelectAudio(order_1)).is_some());

    let (mut ctl, gen_order_1) = start_controller(
        player.state().audio,
        "local.whisper-tiny",
        "0.0.1",
        3,
        "MIT",
    );
    ctl.confirm_progress(gen_order_1, Some(order_1), 1200, 2, false)
        .unwrap();

    state.audio = Some(order_2);
    assert!(player.observe(load, state) && player.command(Action::SelectAudio(order_1)).is_none());
    assert!(observe_study_transcription_tick(
        &mut ctl,
        player.state().audio,
        &[]
    ));
    let cancelled_gen = ctl.current_generation();
    assert!(
        cancelled_gen.track == Some(order_2) && cancelled_gen.generation > gen_order_1.generation
    );
    assert_stale_cancelled(&mut ctl, gen_order_1, Some(order_2), cancelled_gen);

    ctl.apply(Control::Start, Some(order_2));
    let gen_order_2 = ctl.current_generation();
    assert!(gen_order_2.generation > cancelled_gen.generation);
    ctl.confirm_progress(gen_order_2, Some(order_2), 600, 1, false)
        .unwrap();
    assert_eq!(
        ctl.confirm_progress(gen_order_1, Some(order_2), 3000, 5, true),
        Err(ErrorCode::StaleHandle)
    );
    assert_running(&ctl, gen_order_2, 600, 1);

    on_study_session(|fixture, host| {
        grant(host, fixture.plan.access());
        let mut task = fixture.open(host, false).unwrap();
        let (before_rows, late_block) = (fixture.rows(), fixture.process(&mut task, host, 0));
        let mut reordered_plan = fixture.plan;
        reordered_plan.track.revision = Id(fixture.plan.track.revision.0 + 1);
        assert_eq!(
            task.confirm(host, reordered_plan, late_block),
            Err(ErrorCode::StaleHandle)
        );
        assert_eq!(fixture.rows(), before_rows);
    });
}

#[test]
fn seek_and_speed_changes_preserve_exact_pts_intervals_and_reject_stale_or_regressed_results() {
    use crate::ui::study::playback::observe_study_transcription_tick;
    use iris_app::{Action, Receipt};
    use iris_media::SubtitleTrack;

    let expected_intervals = [(250_u64, 300_u64, "脉冲 1"), (1500, 1550, "脉冲 2")];
    let (track_a, track_b) = (audio_track(1, 2, 42), audio_track(2, 2, 42));
    let (mut player, load, mut state) = open_player("markers.wav", 2, track_a);
    let (mut ctl, active_gen) = start_controller(
        player.state().audio,
        "local.pulse-verifier",
        "0.0.1",
        5,
        "MIT",
    );
    ctl.confirm_progress(active_gen, Some(track_a), 1000, 1, false)
        .unwrap();

    for (action, pos_ms, speed) in [
        (Action::Seek(Duration::from_millis(1800)), 1800, 100),
        (Action::SpeedPercent(150), 1800, 150),
        (Action::SeekBy(-1), 800, 150),
        (Action::SpeedPercent(75), 800, 75),
        (Action::SpeedPercent(200), 250, 200),
    ] {
        let cmd = player.command(action).unwrap();
        (state.position, state.speed_percent) = (Duration::from_millis(pos_ms), speed);
        assert!(player.observe(load, state));
        assert!(!observe_study_transcription_tick(
            &mut ctl,
            player.state().audio,
            &[Receipt::Applied(cmd)]
        ));
        assert_running(&ctl, active_gen, 1000, 1);
    }

    for (pts, segs, err) in [
        (-1, 1, ErrorCode::RangeInvalid),
        (999, 1, ErrorCode::StaleHandle),
        (1500, 0, ErrorCode::StaleHandle),
    ] {
        assert_eq!(
            ctl.confirm_progress(active_gen, Some(track_a), pts, segs, false),
            Err(err)
        );
    }
    assert_running(&ctl, active_gen, 1000, 1);

    ctl.apply(Control::Pause, Some(track_a));
    assert_eq!(
        ctl.confirm_progress(active_gen, Some(track_a), 1500, 2, false),
        Err(ErrorCode::StaleHandle)
    );
    assert_eq!(
        (ctl.phase, ctl.confirmed_pts_ms, ctl.segments),
        (Phase::Paused, Some(1000), 1)
    );
    ctl.apply(Control::Resume, Some(track_a));
    ctl.confirm_progress(active_gen, Some(track_a), 2000, 2, true)
        .unwrap();
    assert_eq!(ctl.phase(), Phase::Completed);
    assert_eq!(
        ctl.confirm_progress(active_gen, Some(track_a), 2000, 3, true),
        Err(ErrorCode::StaleHandle)
    );
    assert_eq!(ctl.segments, 2);

    assert!(!ctl.reset_on_track_change(Some(track_b)));
    assert_cancelled(&ctl);
    assert_eq!(ctl.controls(true), vec![Control::Start]);
    assert!(ctl.current_generation().generation > active_gen.generation);

    on_study_session(move |fixture, host| {
        let (task, plan) = fixture.confirm_pulses(host, true);
        let out_path = fixture.root.join("intervals.srt");
        let sel = choose_export(host, &out_path, plan);
        let mut export = task.export(host, plan, sel).unwrap();
        while !export.advance(host, plan, 256).unwrap() {}
        export.publish(host, plan).unwrap();
        let parsed = SubtitleTrack::parse("srt", &fs::read_to_string(&out_path).unwrap()).unwrap();
        let cues: Vec<_> = parsed.subrip_cues().unwrap().collect();
        assert_eq!(cues.len(), expected_intervals.len());
        for (i, (s, e, label)) in expected_intervals.into_iter().enumerate() {
            assert_eq!(
                (&cues[i].0, cues[i].1.as_ref()),
                (&((s as i64)..(e as i64)), label)
            );
            for (t, want) in [
                (s as i64 - 1, None),
                (s as i64, Some(i)),
                (e as i64 - 1, Some(i)),
                (e as i64, None),
            ] {
                assert_eq!(parsed.visible_subrip_cue(t), want);
            }
        }
    });
}

#[test]
fn v10_joint_music_document_track_switch_feed_locator_attachment_and_zero_webview() {
    use crate::ui::study::playback::observe_study_transcription_tick;
    use iris_app::{
        Action, LocalBatch, LocalInput, OpenIntent, Phase as PlayerPhase, QueueAction, QueueStep,
        Receipt, State,
        document::{DocumentView, PageTarget},
        feed::{Edit, Feed, View},
        resources::{ReadPurpose, ReadSource},
        transport_target::{PauseState, TransportTargets},
    };
    use iris_base::rt::CancelToken;

    let open_grant = |id: ResourceId, bytes: &'static [u8], owner: Option<&CancelToken>| {
        let src = ReadSource::from_bytes(id, bytes.into()).no_store();
        if let Some(tok) = owner {
            src.revoke_with(tok).unwrap();
        }
        src.grant(
            ReadPurpose::Open,
            0..bytes.len() as u64,
            Instant::now() + Duration::from_secs(30),
        )
        .unwrap()
    };
    let toggle_music = |music: &mut Player, id, st: &mut State, paused| {
        let cmd = music.command(Action::Toggle).unwrap();
        st.paused = paused;
        assert!(music.observe(id, *st));
        cmd
    };

    for manually_paused_before_attachment in [false, true] {
        let mut targets = TransportTargets::default();
        let batch =
            LocalBatch::route(["bgm-1.wav", "bgm-2.wav"].map(|p| LocalInput::File(p.into())));
        let mut music = Player::default();
        let music_id_open = music.open_batch(&batch, 0).unwrap();
        let music_id = music_id_open.id();
        let assert_music_playing = |t: &TransportTargets| {
            assert_eq!(
                (t.target(), t.playing_target()),
                (Some(music_id), Some(music_id))
            );
        };
        targets.selected(&music_id_open);
        let mut music_state = State {
            position: Duration::from_secs(42),
            duration: Some(Duration::from_secs(180)),
            audio: Some(audio_track(1, 2, 1)),
            ..State::default()
        };
        assert!(music.observe(music_id, music_state));
        targets.observe(music_id, music.phase(), &[]);
        assert_music_playing(&targets);

        let doc_batch = LocalBatch::route([LocalInput::File("handbook.pdf".into())]);
        assert_eq!(
            (doc_batch.items()[0].intent(), doc_batch.start_row()),
            (OpenIntent::Document, None)
        );
        let pdf_res = ResourceId {
            profile: 1,
            account: 0,
            source: 2,
            object: 9,
            revision: 1,
            representation: 0,
        };
        let pdf_grant = open_grant(pdf_res, b"%PDF-1.7\n%v10-joint\n", None);
        let _page_req = DocumentView::open(pdf_grant)
            .unwrap()
            .request(PageTarget::First)
            .unwrap();
        assert_music_playing(&targets);

        let (mut ctl, gen_track1) =
            start_controller(music.state().audio, "local.whisper-v10", "0.0.1", 8, "MIT");
        ctl.confirm_progress(gen_track1, music.state().audio, 1000, 1, false)
            .unwrap();

        let next_t2 = audio_track(2, 2, 1);
        let cancelled_1 = cycle_audio_to(&mut music, music_id, &mut music_state, &mut ctl, next_t2);
        assert_stale_cancelled(&mut ctl, gen_track1, music.state().audio, cancelled_1);

        ctl.apply(Control::Start, music.state().audio);
        let gen_track2 = ctl.current_generation();
        ctl.confirm_progress(gen_track2, music.state().audio, 750, 1, false)
            .unwrap();
        music_state.audio = Some(audio_track(2, 2, 2));
        assert!(music.observe(music_id, music_state));
        assert!(observe_study_transcription_tick(
            &mut ctl,
            music.state().audio,
            &[]
        ));
        let cancelled_2 = ctl.current_generation();
        assert_stale_cancelled(&mut ctl, gen_track2, music.state().audio, cancelled_2);

        let mut feed = Feed::new(1, 7);
        let mut views = [View::new(&feed), View::new(&feed)];
        let repost = feed.rows()[7];
        assert_eq!((repost.occurrence, repost.post), (8, feed.rows()[0].post));
        views[1].select(repost);
        views[1].next_attachment(&feed);
        views[1].remember_top(&feed, 7, 16.);
        views[1].save(&feed);
        let origin = views[1].return_point();
        let selected = origin.locator(&feed).unwrap();
        for edit in [Edit::Prepend, Edit::Reverse, Edit::SwapAttachments] {
            feed.edit(feed.version(), edit, &mut views).unwrap();
        }
        let expected_idx = feed.index(repost.occurrence).unwrap();
        assert_eq!(
            views[1].locator(&feed).unwrap().attachment,
            selected.attachment
        );
        assert_eq!(
            (views[1].top(&feed), views[1].restore(&feed)),
            (Some((expected_idx, 16.)), Ok(expected_idx))
        );
        assert_eq!(targets.target(), Some(music_id));

        let auto_pause = if manually_paused_before_attachment {
            let manual = toggle_music(&mut music, music_id, &mut music_state, true);
            targets.submitted(manual);
            targets.observe(music_id, music.phase(), &[Receipt::Applied(manual)]);
            assert_eq!(targets.playing_target(), None);
            None
        } else {
            let pause = toggle_music(&mut music, music_id, &mut music_state, true);
            assert!(targets.interrupt(pause));
            targets.observe(music_id, music.phase(), &[Receipt::Applied(pause)]);
            assert_eq!(targets.pause_state(pause), PauseState::Confirmed);
            Some(pause)
        };

        let clip_owner = CancelToken::new();
        let clip_grant = open_grant(
            selected.attachment,
            b"RIFF\x24\0\0\0WAVEfmt ",
            Some(&clip_owner),
        );
        assert!(!clip_grant.cacheable());
        let mut clip = Player::default();
        let clip_id_open = clip.open("pulse-v10.wav".into()).unwrap();
        let clip_id = clip_id_open.id();
        targets.selected(&clip_id_open);
        assert!(clip.observe(clip_id, State::default()));
        targets.observe(clip_id, clip.phase(), &[]);
        assert_eq!(targets.target(), Some(clip_id));

        feed.edit(feed.version(), Edit::Prepend, &mut views)
            .unwrap();
        views[1].select(feed.rows()[0]);
        let back_idx = feed.index(repost.occurrence).unwrap();
        assert_eq!(views[1].back(&feed, selected, &origin), Ok(back_idx));
        assert_eq!(
            views[1].locator(&feed).unwrap().attachment,
            selected.attachment
        );
        assert_eq!(views[1].top(&feed), Some((back_idx, 16.)));

        clip_owner.cancel();
        assert!(clip_grant.check().is_err() && clip.close());
        targets.retire(clip_id);

        if let Some(pause) = auto_pause {
            assert!(targets.resume(pause));
            let restore = toggle_music(&mut music, music_id, &mut music_state, false);
            targets.resuming(restore);
            targets.observe(music_id, music.phase(), &[Receipt::Applied(restore)]);
            assert_eq!(music.phase(), PlayerPhase::Playing);
            assert_music_playing(&targets);
        } else {
            assert_eq!(
                (music.phase(), targets.playing_target()),
                (PlayerPhase::Paused, None)
            );
        }

        assert_eq!(music.state().position, Duration::from_secs(42));
        assert_eq!(
            (music.queue_row(), ctl.phase()),
            (Some(0), Phase::Cancelled)
        );
        let Some(QueueAction::Open(next)) = music.step_queue(QueueStep::Next) else {
            panic!("background music queue was replaced");
        };
        assert_eq!(next.path(), std::path::Path::new("bgm-2.wav"));
    }
}

fn verify_minutes_dedup(fixture: &Fixture, host: &mut Host<'_>, access: Access) {
    use iris_plugin_host::highlights::{AppendTarget, DeliveryOutcome, delivery::Deliveries};
    host.access = access;
    let expires = Instant::now() + Duration::from_secs(60);
    host.session
        .grant(host.index, Requester::User, access, expires)
        .unwrap();
    let binding = host.session.bind(host.index, access).unwrap();
    let target = AppendTarget {
        profile: fixture.target.media.profile,
        session: fixture.target.session,
        note: [7; 16],
        draft: None,
        caret: None,
        revision: 1,
        media: None,
    };
    let mut deliveries = Deliveries::default();
    let ev = Invocation::begin(host, &binding, expires).unwrap();
    let review = deliveries
        .review_minutes(host, ev, target, "转写纪要 1".into())
        .unwrap();
    let (mut writes, scene) = (0_usize, Some(fixture.plan.track.scene));
    let receipt = deliveries
        .confirm_note(review.id, host, Some(target), scene, |_, _| {
            writes += 1;
            DeliveryOutcome::Unknown
        })
        .unwrap();
    assert!(receipt.outcome == DeliveryOutcome::Unknown && writes == 1);
    let dup = deliveries.confirm_note(review.id, host, Some(target), scene, |_, _| {
        writes += 1;
        DeliveryOutcome::Completed
    });
    assert!(dup.is_err() && writes == 1);
}

#[test]
fn unapproved_cloud_translation_is_refused_with_zero_egress_and_unknown_note_append_dedups() {
    let (url, subtitle) = (
        "https://api.example.invalid/translate",
        b"1\n00:00:00,250 --> 00:00:00,300\nhello\n\n".as_slice(),
    );
    let mut egress_bytes = 0_u64;
    let incomplete = CloudTranslationApproval {
        recipient: url.into(),
        bytes: subtitle.len(),
        paid_service_acknowledged: false,
        capabilities: vec![Capability::SubtitleTranslate, Capability::NetHttp],
    };
    for approval in [None, Some(&incomplete)] {
        assert_eq!(
            request_cloud_translation(approval, url, subtitle, &mut egress_bytes),
            Err(ErrorCode::Denied)
        );
        assert_eq!(egress_bytes, 0);
    }

    on_worker_fixture(|fixture| {
        let g = fixture.plan.track.scene.generation;
        let access = Access::local(Capability::UiDockPanel, Requester::User, g.media.0, 1);
        let add_dep = |m: &mut serde_json::Value| {
            m["dependencies"] = serde_json::json!([{
                "id": "iris.notes", "min_version": "0.1.8", "feature": "Save minutes",
                "contract": { "id": "notes.append", "version": 1 }
            }]);
        };
        fixture.session_with("example.minutes", add_dep, |h| {
            verify_minutes_dedup(fixture, h, access);
        });
    });
}
