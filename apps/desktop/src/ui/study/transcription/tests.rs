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

impl Fixture {
    fn new() -> Self {
        let home = tempfile::tempdir().unwrap();
        let root = home.path().canonicalize().unwrap();
        let dir = root.join("media");
        fs::create_dir(&dir).unwrap();
        let path = dir.join("markers.wav");
        let bytes = wav();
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
        let base = block_on(
            client
                .submit(|db| LibraryIndex::open(db).unwrap().revision())
                .unwrap()
                .recv(),
        )
        .unwrap();
        let scan = base.scan(&dir, [Ok(row)]).unwrap();
        let media = block_on(
            client
                .submit(move |db| {
                    let mut library = LibraryIndex::open(db).unwrap();
                    library.publish(db, scan).unwrap();
                    library.view().entries().next().unwrap().key
                })
                .unwrap()
                .recv(),
        )
        .unwrap();
        let target = Target {
            mode: ProfileMode::Normal,
            session: client.session_id(),
            media,
            load: Player::default().open(path.clone()).unwrap().id(),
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
                scene: Scene {
                    key: media,
                    generation: Generation {
                        media: Id(7),
                        context: Id(2),
                        seek: Id(1),
                    },
                    duration_ms: 2000,
                    live: false,
                },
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
        Self {
            root,
            path,
            worker,
            target,
            plan,
            media_sha256: content_sha256(&bytes),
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
        self.plan.track.scene.generation.media = Id(19);
        self.plan.track.revision = Id(82);
        self
    }

    fn session(&self, owner: &str, test: impl FnOnce(&mut Host<'_>)) {
        let mut manifest: serde_json::Value = serde_json::from_slice(STUDY).unwrap();
        manifest["id"] = owner.into();
        manifest["permissions"]
            .as_array_mut()
            .unwrap()
            .push("media_enhance".into());
        let mut index = ManifestIndex::default();
        let registration = index
            .register(&serde_json::to_vec(&manifest).unwrap())
            .unwrap();
        let generation = self.plan.track.scene.generation;
        let scope = Scope::normal(
            self.target.media.profile.0,
            11,
            generation.context.0,
            generation.media.0,
        );
        let mut session = Session::enabled(registration.clone(), scope);
        let mut host = Host {
            index: &index,
            registration: &registration,
            instance: 1,
            session: &mut session,
            scope,
            access: self.plan.access(),
            source: None,
        };
        test(&mut host);
    }

    fn open(&self, host: &mut Host<'_>, start: Start) -> Result<Task, ErrorCode> {
        Task::open(
            host,
            &self.worker.client(),
            self.target,
            self.media_sha256,
            self.plan,
            start,
        )
    }

    fn process(&self, task: &mut Task, host: &Host<'_>, second: usize) -> ProcessedBlock {
        let bytes = fs::read(&self.path).unwrap();
        assert_eq!(content_sha256(&bytes), self.media_sha256);
        assert_eq!(content_sha256(&bytes[44..]), self.plan.audio_sha256);
        let begin = 44 + second * 32_000;
        let samples = bytes[begin..begin + 32_000]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|b| i16::from_le_bytes([b[0], b[1]]))
            .collect::<Vec<_>>();
        let pts = 1500 + second as i64 * 1000;
        task.job
            .process(
                host,
                self.plan,
                AudioBlock::Samples {
                    pts: pts..pts + 1000,
                    mono_16khz: &samples,
                },
                |pcm| {
                    let at = pcm.iter().position(|n| *n > 0).unwrap();
                    let mark = pcm[at];
                    let start = at / 16;
                    serde_json::from_value(serde_json::json!([{
                        "segment_id":format!("pulse.{mark}"),
                        "text":format!("脉冲 {mark}"),
                        "start_ms":start.to_string(),
                        "end_ms":(start+50).to_string(),
                    }]))
                    .map_err(|_| ErrorCode::InvalidArgument)
                },
            )
            .unwrap()
    }

    fn rows(&self) -> Vec<(String, iris_data::db::Record)> {
        block_on(
            self.worker
                .client()
                .submit(|db| db.list(Collection::Queue, "transcription/").unwrap())
                .unwrap()
                .recv(),
        )
        .unwrap()
    }
}

fn grant(host: &mut Host<'_>, access: Access) {
    host.session
        .grant(
            host.index,
            Requester::User,
            access,
            Instant::now() + Duration::from_secs(60),
        )
        .unwrap();
}

#[test]
fn a_revoked_racing_or_superseded_export_never_replaces_a_user_file() {
    spawn_thread(ThreadRole::PluginPoolWorker, || {
        let fixture = Fixture::new();
        let plan = fixture.plan;
        fixture.session("example.study", |host| {
            grant(host, plan.access());
            let mut task = fixture.open(host, Start::Create).unwrap();
            for second in 0..2 {
                let block = fixture.process(&mut task, host, second);
                task.confirm(host, plan, block).unwrap();
            }
            let confirmed = fixture.rows();
            let path = fixture.root.join("output.srt");
            let choose = |host: &mut Host<'_>| {
                let selected = NewFile::selected(&path).unwrap();
                grant(host, output_access(&selected, plan));
                selected
            };
            let selected = choose(host);
            let mut revoked = task.export(host, plan, selected).unwrap();
            assert!(!revoked.advance(host, plan, 2).unwrap());
            host.session.revoke(Capability::MediaEnhance);
            assert_eq!(revoked.advance(host, plan, 2), Err(ErrorCode::Denied));
            assert_eq!(revoked.publish(host, plan), Err(ErrorCode::Denied));
            assert!(!path.exists());

            let selected = choose(host);
            let mut stale = task.export(host, plan, selected).unwrap();
            assert!(!stale.advance(host, plan, 3).unwrap());
            assert_eq!(fixture.rows(), confirmed);
            // Another instance obtains a fresh grant and claims the same
            // confirmed prefix. The old instance still has a live grant.
            fixture.session("example.study", |other| {
                grant(other, plan.access());
                let reclaimed = fixture.open(other, Start::Resume).unwrap();
                assert_eq!(reclaimed.job.next_pts(), 3500);
            });
            assert_eq!(stale.advance(host, plan, 3), Err(ErrorCode::StaleHandle));
            assert_eq!(stale.publish(host, plan), Err(ErrorCode::StaleHandle));
            assert!(!path.exists());

            let latest = fixture.open(host, Start::Resume).unwrap();
            let selected = choose(host);
            let mut racing = latest.export(host, plan, selected).unwrap();
            assert!(racing.advance(host, plan, 1024).unwrap());
            fs::write(&path, b"user work").unwrap();
            assert_eq!(racing.publish(host, plan), Err(ErrorCode::IoError));
            assert_eq!(fs::read(&path).unwrap(), b"user work");
            assert!(!fixture.root.read_dir().unwrap().any(|row| {
                row.unwrap()
                    .file_name()
                    .to_string_lossy()
                    .ends_with(".part")
            }));
        });
        fixture.worker.shutdown().unwrap();
    })
    .unwrap()
    .join()
    .unwrap();
}

#[test]
fn a_full_profile_queue_is_backpressure_and_never_replays_a_rejected_create() {
    spawn_thread(ThreadRole::PluginPoolWorker, || {
        let fixture = Fixture::new();
        fixture.session("example.study", |host| {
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
            loop {
                match client.submit(|_| ()) {
                    Ok(pending) => admitted.push(pending),
                    Err(SubmitError::Busy) => break,
                    Err(other) => panic!("unexpected queue failure: {other:?}"),
                }
            }
            let rejected = fixture.open(host, Start::Create);
            release.send(()).unwrap();
            assert!(matches!(rejected, Err(ErrorCode::Backpressure)));
            block_on(inflight.recv()).unwrap();
            for request in admitted {
                block_on(request.recv()).unwrap();
            }
            assert!(fixture.rows().is_empty());
            let created = fixture.open(host, Start::Create).unwrap();
            assert_eq!(created.job.next_pts(), 1500);
            assert_eq!(fixture.rows().len(), 1);
        });
        fixture.worker.shutdown().unwrap();
    })
    .unwrap()
    .join()
    .unwrap();
}

#[test]
fn stale_input_rejected_before_a_profile_write() {
    spawn_thread(ThreadRole::PluginPoolWorker, || {
        let fixture = Fixture::new();
        fixture.session("example.study", |host| {
            let client = fixture.worker.client();
            grant(host, fixture.plan.access());
            let mut private = fixture.target;
            private.mode = ProfileMode::Private;
            assert!(matches!(
                Task::open(
                    host,
                    &client,
                    private,
                    fixture.media_sha256,
                    fixture.plan,
                    Start::Create
                ),
                Err(ErrorCode::Denied)
            ));
            let mut previous = fixture.target;
            previous.session = previous.session.wrapping_add(1);
            assert!(matches!(
                Task::open(
                    host,
                    &client,
                    previous,
                    fixture.media_sha256,
                    fixture.plan,
                    Start::Create
                ),
                Err(ErrorCode::Denied)
            ));
            let current = content_sha256(b"a different media revision");
            assert!(matches!(
                Task::open(
                    host,
                    &client,
                    fixture.target,
                    current,
                    fixture.plan,
                    Start::Create
                ),
                Err(ErrorCode::StaleHandle)
            ));
            assert!(fixture.rows().is_empty());
            let mut job = fixture.open(host, Start::Create).unwrap();
            let receipt = fixture.rows();
            let late = fixture.process(&mut job, host, 0);
            host.session.revoke(Capability::TranscribeAudio);
            grant(host, fixture.plan.access());
            assert_eq!(
                job.confirm(host, fixture.plan, late),
                Err(ErrorCode::StaleHandle)
            );
            assert_eq!(fixture.rows(), receipt);
        });
        fixture.worker.shutdown().unwrap();
    })
    .unwrap()
    .join()
    .unwrap();
}

#[test]
fn an_interrupted_local_task_requires_a_new_grant_and_resumes_at_the_original_tick() {
    spawn_thread(ThreadRole::PluginPoolWorker, || {
        let first = Fixture::new();
        first.session("example.study", |host| {
            assert!(first.open(host, Start::Create).is_err());
            assert!(first.rows().is_empty());
            grant(host, first.plan.access());
            let mut task = first.open(host, Start::Create).unwrap();
            let processed = first.process(&mut task, host, 0);
            let mut jumped = first.plan;
            jumped.track.scene.generation.seek = Id(29);
            task.confirm(host, jumped, processed).unwrap();
            assert_eq!(task.job.next_pts(), 2500);
            let _unconfirmed = first.process(&mut task, host, 1);
        });
        let saved = first.rows();
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0].0, "transcription/0000000000000065");
        let second = first.restart();
        second.session("example.other", |host| {
            grant(host, second.plan.access());
            assert!(matches!(
                second.open(host, Start::Resume),
                Err(ErrorCode::StaleHandle)
            ));
            assert_eq!(second.rows(), saved);
        });
        second.session("example.study", |host| {
            assert!(second.open(host, Start::Resume).is_err());
            grant(host, second.plan.access());
            let mut task = second.open(host, Start::Resume).unwrap();
            assert_eq!(task.job.next_pts(), 2500);
            let processed = second.process(&mut task, host, 1);
            task.confirm(host, second.plan, processed).unwrap();
            assert_eq!(task.job.next_pts(), 3500);
            let path = second.root.join("verified.srt");
            let destination = || NewFile::selected(&path).unwrap();
            assert!(task.export(host, second.plan, destination()).is_err());
            let selected = destination();
            grant(host, output_access(&selected, second.plan));
            let unselected = NewFile::selected(&second.root.join("other.srt")).unwrap();
            assert!(task.export(host, second.plan, unselected).is_err());
            let mut output = task.export(host, second.plan, selected).unwrap();
            assert_eq!(
                output.advance(host, second.plan, 0),
                Err(ErrorCode::Backpressure)
            );
            for _ in 0..100 {
                if output.advance(host, second.plan, 3).unwrap() {
                    break;
                }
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
    })
    .unwrap()
    .join()
    .unwrap();
}

#[test]
fn ordinary_controller_gates_on_explicit_local_provider_survives_seek_and_cancels_on_track_switch()
{
    let track_a = Some(iris_app::AudioTrack {
        ordinal: 1,
        count: 2,
        revision: 1,
    });
    let track_b = Some(iris_app::AudioTrack {
        ordinal: 2,
        count: 2,
        revision: 1,
    });
    let mut ctl = Controller::new(track_a);

    // Without capability grant: zero transcription controls or status shown
    assert!(ctl.controls(false).is_empty());
    assert!(ctl.status_line(false).is_none());

    // With capability grant, default provider is None -> Start is refused (no auto-run / no cloud)
    assert_eq!(ctl.controls(true), vec![Control::Start]);
    assert!(ctl.apply(Control::Start, track_a).contains("本地转写模型"));
    assert_eq!(ctl.phase(), Phase::Idle);

    // Invalid provider names (blank / BiDi / control) or all-zero digest are rejected
    assert_eq!(
        LocalProvider::validated(" \t ", "0.0.1", [1; 32], "MIT"),
        Err(ErrorCode::InvalidArgument)
    );
    assert_eq!(
        LocalProvider::validated("local.asr\u{202E}", "0.0.1", [1; 32], "MIT"),
        Err(ErrorCode::InvalidArgument)
    );
    assert_eq!(
        LocalProvider::validated("local.whisper-tiny", "0.0.1", [0; 32], "MIT"),
        Err(ErrorCode::InvalidArgument)
    );

    // Explicitly selecting a verified local provider enables Start -> Pause -> Resume -> Complete
    let provider = LocalProvider::validated("local.whisper-tiny", "0.0.1", [9; 32], "MIT").unwrap();
    ctl.select_provider(provider);
    let initial_gen = ctl.current_generation();
    ctl.apply(Control::Start, track_a);
    let run_a = ctl.current_generation();
    assert_eq!(run_a.track, track_a);
    assert!(run_a.generation > initial_gen.generation);
    assert_eq!(ctl.phase(), Phase::Running);
    assert_eq!(ctl.controls(true), vec![Control::Pause, Control::Cancel]);

    // Seek and speed changes on the same audio track keep transcription running
    assert!(ctl.observe_playback_seek_or_speed(track_a));
    assert_eq!(ctl.current_generation(), run_a);
    ctl.confirm_progress(run_a, track_a, 1500, 1, false)
        .unwrap();
    ctl.apply(Control::Pause, track_a);
    assert_eq!(ctl.phase(), Phase::Paused);
    assert_eq!(
        ctl.controls(true),
        vec![Control::Resume, Control::Cancel, Control::ExportSrt]
    );
    ctl.apply(Control::Resume, track_a);
    assert_eq!(ctl.phase(), Phase::Running);

    // Switching audio tracks cancels active transcription cleanly and bumps generation
    assert!(!ctl.observe_playback_seek_or_speed(track_b));
    assert_eq!(ctl.phase(), Phase::Cancelled);
    assert_eq!(ctl.confirmed_pts_ms(), None);
    assert_eq!(ctl.segments(), 0);
    let after_switch = ctl.current_generation();
    assert_eq!(after_switch.track, track_b);
    assert!(after_switch.generation > run_a.generation);

    // Late progress callback from track_a is rejected with StaleHandle and zero mutation
    assert_eq!(
        ctl.confirm_progress(run_a, track_b, 1800, 2, true),
        Err(ErrorCode::StaleHandle)
    );
    assert_eq!(ctl.phase(), Phase::Cancelled);
    assert_eq!(ctl.confirmed_pts_ms(), None);
    assert_eq!(ctl.segments(), 0);
    assert_eq!(ctl.current_generation(), after_switch);

    // Restarting on track_b and completing exposes ExportSrt
    ctl.apply(Control::Start, track_b);
    let run_b = ctl.current_generation();
    assert_eq!(run_b.track, track_b);
    assert!(run_b.generation > after_switch.generation);
    ctl.confirm_progress(run_b, track_b, 2000, 2, true).unwrap();
    assert_eq!(ctl.phase(), Phase::Completed);
    assert_eq!(ctl.controls(true), vec![Control::ExportSrt, Control::Start]);
    assert!(
        ctl.status_detail(true)
            .unwrap()
            .contains("音轨 2/2 · 修订 1")
    );
}

#[test]
fn cycle_audio_increments_generation_cancels_work_and_rejects_late_callbacks_without_mutation() {
    use crate::ui::study::playback::observe_study_transcription_tick;
    use iris_app::{Action, Receipt, State};

    let track_1 = AudioTrack {
        ordinal: 1,
        count: 2,
        revision: 1,
    };
    let track_2 = AudioTrack {
        ordinal: 2,
        count: 2,
        revision: 1,
    };
    let mut player = Player::default();
    let load = player.open("timeline.mkv".into()).unwrap().id();
    let mut state = State {
        duration: Some(Duration::from_secs(12)),
        audio: Some(track_1),
        ..State::default()
    };
    assert!(player.observe(load, state));

    let mut ctl = Controller::new(player.state().audio);
    ctl.select_provider(
        LocalProvider::validated("local.whisper-small", "0.0.2", [7; 32], "Apache-2.0").unwrap(),
    );
    ctl.apply(Control::Start, player.state().audio);
    let gen_1 = ctl.current_generation();
    assert_eq!(gen_1.track, Some(track_1));
    ctl.confirm_progress(gen_1, Some(track_1), 1000, 1, false)
        .unwrap();

    // Real CycleAudio switches ordinal 1 -> 2 and study_tick cancels in-flight transcription.
    let cycle = player.command(Action::CycleAudio).unwrap();
    state.audio = Some(track_2);
    assert!(player.observe(load, state));
    assert!(observe_study_transcription_tick(
        &mut ctl,
        player.state().audio,
        &[Receipt::Applied(cycle)]
    ));
    let cancelled_gen = ctl.current_generation();
    assert_eq!(ctl.phase(), Phase::Cancelled);
    assert_eq!(ctl.confirmed_pts_ms(), None);
    assert_eq!(ctl.segments(), 0);
    assert_eq!(cancelled_gen.track, Some(track_2));
    assert!(cancelled_gen.generation > gen_1.generation);

    // Late callbacks from old track_1 fail closed with StaleHandle and zero mutation.
    for observed_track in [Some(track_2), Some(track_1)] {
        assert_eq!(
            ctl.confirm_progress(gen_1, observed_track, 2000, 2, true),
            Err(ErrorCode::StaleHandle)
        );
        assert_eq!(ctl.phase(), Phase::Cancelled);
        assert_eq!(ctl.confirmed_pts_ms(), None);
        assert_eq!(ctl.segments(), 0);
        assert_eq!(ctl.current_generation(), cancelled_gen);
    }

    // Start a fresh run on track_2; late track_1 completion cannot corrupt track_2 progress.
    ctl.apply(Control::Start, player.state().audio);
    let gen_2 = ctl.current_generation();
    assert_eq!(gen_2.track, Some(track_2));
    assert!(gen_2.generation > cancelled_gen.generation);
    ctl.confirm_progress(gen_2, Some(track_2), 500, 1, false)
        .unwrap();
    assert_eq!(
        ctl.confirm_progress(gen_1, Some(track_2), 9999, 99, true),
        Err(ErrorCode::StaleHandle)
    );
    assert_eq!(ctl.phase(), Phase::Running);
    assert_eq!(ctl.confirmed_pts_ms(), Some(500));
    assert_eq!(ctl.segments(), 1);
    assert_eq!(ctl.current_generation(), gen_2);

    // Cycle back to track_1 (A -> B -> A) and restart: the original gen_1 on the
    // EXACT same AudioTrack is STILL rejected because generation incremented.
    let cycle_back = player.command(Action::CycleAudio).unwrap();
    state.audio = Some(track_1);
    assert!(player.observe(load, state));
    assert!(observe_study_transcription_tick(
        &mut ctl,
        player.state().audio,
        &[Receipt::Applied(cycle_back)]
    ));
    ctl.apply(Control::Start, player.state().audio);
    let gen_3 = ctl.current_generation();
    assert_eq!(gen_3.track, Some(track_1));
    assert!(gen_3.generation > gen_2.generation);
    assert_eq!(
        ctl.confirm_progress(gen_1, Some(track_1), 1500, 2, true),
        Err(ErrorCode::StaleHandle)
    );
    assert_eq!(ctl.phase(), Phase::Running);
    assert_eq!(ctl.confirmed_pts_ms(), Some(0));
    assert_eq!(ctl.segments(), 0);

    // Pre-tick race: live player track already changed before study_tick ran.
    assert_eq!(
        ctl.confirm_progress(gen_3, Some(track_2), 600, 1, false),
        Err(ErrorCode::StaleHandle)
    );
    assert_eq!(ctl.phase(), Phase::Running);
    assert_eq!(ctl.confirmed_pts_ms(), Some(0));
    assert_eq!(ctl.segments(), 0);
    assert_eq!(ctl.current_generation(), gen_3);
}

#[test]
fn track_reorder_with_same_ordinal_increments_generation_and_rejects_old_order_callbacks() {
    use crate::ui::study::playback::observe_study_transcription_tick;
    use iris_app::{Action, State};

    // Tracks reorder while ordinal=1 and count=3 remain identical (revision 10 -> 11).
    let order_1 = AudioTrack {
        ordinal: 1,
        count: 3,
        revision: 10,
    };
    let order_2 = AudioTrack {
        ordinal: 1,
        count: 3,
        revision: 11,
    };
    let mut player = Player::default();
    let load = player.open("reordered.mkv".into()).unwrap().id();
    let mut state = State {
        duration: Some(Duration::from_secs(10)),
        audio: Some(order_1),
        ..State::default()
    };
    assert!(player.observe(load, state));
    assert!(player.command(Action::SelectAudio(order_1)).is_some());

    let mut ctl = Controller::new(player.state().audio);
    ctl.select_provider(
        LocalProvider::validated("local.whisper-tiny", "0.0.1", [3; 32], "MIT").unwrap(),
    );
    ctl.apply(Control::Start, player.state().audio);
    let gen_order_1 = ctl.current_generation();
    ctl.confirm_progress(gen_order_1, Some(order_1), 1200, 2, false)
        .unwrap();

    // Backend reports reordered track list: same ordinal (1) and count (3), new revision (11).
    state.audio = Some(order_2);
    assert!(player.observe(load, state));
    assert!(player.command(Action::SelectAudio(order_1)).is_none());
    assert!(observe_study_transcription_tick(
        &mut ctl,
        player.state().audio,
        &[]
    ));
    let cancelled_gen = ctl.current_generation();
    assert_eq!(ctl.phase(), Phase::Cancelled);
    assert_eq!(ctl.confirmed_pts_ms(), None);
    assert_eq!(ctl.segments(), 0);
    assert_eq!(cancelled_gen.track, Some(order_2));
    assert!(cancelled_gen.generation > gen_order_1.generation);

    // Late callback from old track order fails closed with zero mutation.
    assert_eq!(
        ctl.confirm_progress(gen_order_1, Some(order_2), 2400, 4, true),
        Err(ErrorCode::StaleHandle)
    );
    assert_eq!(ctl.phase(), Phase::Cancelled);
    assert_eq!(ctl.confirmed_pts_ms(), None);
    assert_eq!(ctl.segments(), 0);
    assert_eq!(ctl.current_generation(), cancelled_gen);

    // Restart under the new order; old-order callback still rejected with zero mutation.
    ctl.apply(Control::Start, Some(order_2));
    let gen_order_2 = ctl.current_generation();
    assert!(gen_order_2.generation > cancelled_gen.generation);
    ctl.confirm_progress(gen_order_2, Some(order_2), 600, 1, false)
        .unwrap();
    assert_eq!(
        ctl.confirm_progress(gen_order_1, Some(order_2), 3000, 5, true),
        Err(ErrorCode::StaleHandle)
    );
    assert_eq!(ctl.phase(), Phase::Running);
    assert_eq!(ctl.confirmed_pts_ms(), Some(600));
    assert_eq!(ctl.segments(), 1);
    assert_eq!(ctl.current_generation(), gen_order_2);

    // Protocol-level check: journaled LocalTranscription also rejects track revision reorder
    // with the exact same logical track name and leaves SQLite rows unchanged.
    spawn_thread(ThreadRole::PluginPoolWorker, || {
        let fixture = Fixture::new();
        fixture.session("example.study", |host| {
            grant(host, fixture.plan.access());
            let mut task = fixture.open(host, Start::Create).unwrap();
            let before_rows = fixture.rows();
            let late_block = fixture.process(&mut task, host, 0);
            let mut reordered_plan = fixture.plan;
            reordered_plan.track.revision = Id(fixture.plan.track.revision.0 + 1);
            assert_eq!(
                task.confirm(host, reordered_plan, late_block),
                Err(ErrorCode::StaleHandle)
            );
            assert_eq!(fixture.rows(), before_rows);
        });
        fixture.worker.shutdown().unwrap();
    })
    .unwrap()
    .join()
    .unwrap();
}

#[test]
fn seek_and_speed_changes_preserve_exact_pts_intervals_and_reject_stale_or_regressed_results() {
    use crate::ui::study::playback::observe_study_transcription_tick;
    use iris_app::{Action, Receipt, State};
    use iris_media::SubtitleTrack;

    // Independent expected schedule for markers.wav (zero_pts = 1500, 1/1000s, 2000ms):
    // Pulse 1 at sample 4_000 / 16 kHz = 250ms..300ms; Pulse 2 at 1500ms..1550ms.
    let expected_intervals: [(u64, u64, &str); 2] = [(250, 300, "脉冲 1"), (1500, 1550, "脉冲 2")];

    let track_a = AudioTrack {
        ordinal: 1,
        count: 2,
        revision: 42,
    };
    let track_b = AudioTrack {
        ordinal: 2,
        count: 2,
        revision: 42,
    };
    let mut player = Player::default();
    let load = player.open("markers.wav".into()).unwrap().id();
    let mut state = State {
        duration: Some(Duration::from_secs(2)),
        audio: Some(track_a),
        ..State::default()
    };
    assert!(player.observe(load, state));

    let mut ctl = Controller::new(player.state().audio);
    ctl.select_provider(
        LocalProvider::validated("local.pulse-verifier", "0.0.1", [5; 32], "MIT").unwrap(),
    );
    ctl.apply(Control::Start, player.state().audio);
    let active_gen = ctl.current_generation();
    ctl.confirm_progress(active_gen, Some(track_a), 1000, 1, false)
        .unwrap();

    // Seek and playback speed changes on the SAME audio track never bump generation or cancel.
    for (action, pos_ms, speed) in [
        (Action::Seek(Duration::from_millis(1800)), 1800, 100),
        (Action::SpeedPercent(150), 1800, 150),
        (Action::SeekBy(-1), 800, 150),
        (Action::SpeedPercent(75), 800, 75),
        (Action::SpeedPercent(200), 250, 200),
    ] {
        let cmd = player.command(action).unwrap();
        state.position = Duration::from_millis(pos_ms);
        state.speed_percent = speed;
        assert!(player.observe(load, state));
        assert!(!observe_study_transcription_tick(
            &mut ctl,
            player.state().audio,
            &[Receipt::Applied(cmd)]
        ));
        assert_eq!(ctl.phase(), Phase::Running);
        assert_eq!(ctl.current_generation(), active_gen);
        assert_eq!(ctl.confirmed_pts_ms(), Some(1000));
        assert_eq!(ctl.segments(), 1);
    }

    // Negative PTS, regressed PTS, and regressed segment count all fail closed with zero mutation.
    assert_eq!(
        ctl.confirm_progress(active_gen, Some(track_a), -1, 1, false),
        Err(ErrorCode::RangeInvalid)
    );
    assert_eq!(
        ctl.confirm_progress(active_gen, Some(track_a), 999, 1, false),
        Err(ErrorCode::StaleHandle)
    );
    assert_eq!(
        ctl.confirm_progress(active_gen, Some(track_a), 1500, 0, false),
        Err(ErrorCode::StaleHandle)
    );
    assert_eq!(ctl.confirmed_pts_ms(), Some(1000));
    assert_eq!(ctl.segments(), 1);
    assert_eq!(ctl.phase(), Phase::Running);

    // Late callback while Paused fails closed with zero mutation; Resume lets valid progress finish.
    ctl.apply(Control::Pause, Some(track_a));
    assert_eq!(
        ctl.confirm_progress(active_gen, Some(track_a), 1500, 2, false),
        Err(ErrorCode::StaleHandle)
    );
    assert_eq!(ctl.phase(), Phase::Paused);
    assert_eq!(ctl.confirmed_pts_ms(), Some(1000));
    assert_eq!(ctl.segments(), 1);
    ctl.apply(Control::Resume, Some(track_a));
    ctl.confirm_progress(active_gen, Some(track_a), 2000, 2, true)
        .unwrap();
    assert_eq!(ctl.phase(), Phase::Completed);
    // Callback after Completed also fails closed with zero mutation.
    assert_eq!(
        ctl.confirm_progress(active_gen, Some(track_a), 2000, 3, true),
        Err(ErrorCode::StaleHandle)
    );
    assert_eq!(ctl.segments(), 2);

    // Track switch after Completed clears stale completion and bumps generation.
    assert!(!ctl.reset_on_track_change(Some(track_b)));
    assert_eq!(ctl.phase(), Phase::Cancelled);
    assert_eq!(ctl.segments(), 0);
    assert_eq!(ctl.confirmed_pts_ms(), None);
    assert_eq!(ctl.controls(true), vec![Control::Start]);
    assert!(ctl.current_generation().generation > active_gen.generation);

    // End-to-end SRT export & SubtitleTrack cue interval comparison against independent schedule.
    spawn_thread(ThreadRole::PluginPoolWorker, move || {
        let fixture = Fixture::new();
        fixture.session("example.study", |host| {
            grant(host, fixture.plan.access());
            let mut task = fixture.open(host, Start::Create).unwrap();
            let mut plan = fixture.plan;
            for second in 0..2 {
                let block = fixture.process(&mut task, host, second);
                // Simulate seek generation advancing mid-transcription.
                plan.track.scene.generation.seek.0 += 1;
                task.confirm(host, plan, block).unwrap();
            }
            let out_path = fixture.root.join("intervals.srt");
            let selected = NewFile::selected(&out_path).unwrap();
            grant(host, output_access(&selected, plan));
            let mut export = task.export(host, plan, selected).unwrap();
            while !export.advance(host, plan, 256).unwrap() {}
            export.publish(host, plan).unwrap();
            let srt_text = fs::read_to_string(&out_path).unwrap();
            let parsed = SubtitleTrack::parse("srt", &srt_text).unwrap();
            let cues: Vec<_> = parsed.subrip_cues().unwrap().collect();
            assert_eq!(cues.len(), expected_intervals.len());
            for (index, (start_ms, end_ms, label)) in expected_intervals.into_iter().enumerate() {
                assert_eq!(cues[index].0, (start_ms as i64)..(end_ms as i64));
                assert_eq!(cues[index].1.as_ref(), label);
                // Exact half-open boundary checks independent of playback speed.
                assert_eq!(parsed.visible_subrip_cue(start_ms as i64 - 1), None);
                assert_eq!(parsed.visible_subrip_cue(start_ms as i64), Some(index));
                assert_eq!(parsed.visible_subrip_cue(end_ms as i64 - 1), Some(index));
                assert_eq!(parsed.visible_subrip_cue(end_ms as i64), None);
            }
        });
        fixture.worker.shutdown().unwrap();
    })
    .unwrap()
    .join()
    .unwrap();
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

    // Exercise both: (false) music playing -> attachment auto-pauses & resumes on return;
    // (true) user manually paused music BEFORE opening attachment -> return keeps music paused.
    for manually_paused_before_attachment in [false, true] {
        // 1. Background music queue playing in Window 1 (zero WebView dependency).
        let mut targets = TransportTargets::default();
        let batch =
            LocalBatch::route(["bgm-1.wav", "bgm-2.wav"].map(|path| LocalInput::File(path.into())));
        let mut music = Player::default();
        let music_id = music.open_batch(&batch, 0).unwrap().id();
        targets.selected(music_id);
        let mut music_state = State {
            position: Duration::from_secs(42),
            duration: Some(Duration::from_secs(180)),
            audio: Some(AudioTrack {
                ordinal: 1,
                count: 2,
                revision: 1,
            }),
            ..State::default()
        };
        assert!(music.observe(music_id, music_state));
        targets.observe(music_id, music.phase(), &[]);
        assert_eq!(targets.target(), Some(music_id));
        assert_eq!(targets.playing_target(), Some(music_id));

        // 2. Window 2 reads a document (PDF) — media key stays strictly on background music.
        let doc_batch = LocalBatch::route([LocalInput::File("handbook.pdf".into())]);
        assert_eq!(doc_batch.items()[0].intent(), OpenIntent::Document);
        assert_eq!(doc_batch.start_row(), None);
        let pdf_source = ReadSource::from_bytes(
            ResourceId {
                profile: 1,
                account: 0,
                source: 2,
                object: 9,
                revision: 1,
                representation: 0,
            },
            b"%PDF-1.7\n%v10-joint\n".as_slice().into(),
        )
        .no_store();
        let pdf_grant = pdf_source
            .grant(
                ReadPurpose::Open,
                0..20,
                Instant::now() + Duration::from_secs(60),
            )
            .unwrap();
        let mut doc_view = DocumentView::open(pdf_grant).unwrap();
        let _page_req = doc_view.request(PageTarget::First).unwrap();
        assert_eq!(targets.target(), Some(music_id));
        assert_eq!(targets.playing_target(), Some(music_id));

        // 3. Multi-track switch & track reorder on active media cancels local transcription
        //    and rejects late stale callbacks with zero state mutation.
        let mut ctl = Controller::new(music.state().audio);
        ctl.select_provider(
            LocalProvider::validated("local.whisper-v10", "0.0.1", [8; 32], "MIT").unwrap(),
        );
        ctl.apply(Control::Start, music.state().audio);
        let gen_track1 = ctl.current_generation();
        ctl.confirm_progress(gen_track1, music.state().audio, 1000, 1, false)
            .unwrap();

        let cycle = music.command(Action::CycleAudio).unwrap();
        music_state.audio = Some(AudioTrack {
            ordinal: 2,
            count: 2,
            revision: 1,
        });
        assert!(music.observe(music_id, music_state));
        assert!(observe_study_transcription_tick(
            &mut ctl,
            music.state().audio,
            &[Receipt::Applied(cycle)]
        ));
        assert_eq!(ctl.phase(), Phase::Cancelled);
        assert_eq!(
            ctl.confirm_progress(gen_track1, music.state().audio, 2000, 2, true),
            Err(ErrorCode::StaleHandle)
        );
        assert_eq!(ctl.phase(), Phase::Cancelled);
        assert_eq!(ctl.confirmed_pts_ms(), None);

        // Restart on track 2, then reorder track list keeping ordinal=2 (revision 1 -> 2).
        ctl.apply(Control::Start, music.state().audio);
        let gen_track2 = ctl.current_generation();
        ctl.confirm_progress(gen_track2, music.state().audio, 750, 1, false)
            .unwrap();
        music_state.audio = Some(AudioTrack {
            ordinal: 2,
            count: 2,
            revision: 2,
        });
        assert!(music.observe(music_id, music_state));
        assert!(observe_study_transcription_tick(
            &mut ctl,
            music.state().audio,
            &[]
        ));
        assert_eq!(ctl.phase(), Phase::Cancelled);
        assert_eq!(
            ctl.confirm_progress(gen_track2, music.state().audio, 1500, 2, true),
            Err(ErrorCode::StaleHandle)
        );
        assert_eq!(ctl.confirmed_pts_ms(), None);
        assert_eq!(ctl.segments(), 0);

        // 4. Native synthetic feed opens offline (zero WebView), selects a repost row and
        //    attachment B, then prepends/reorders/swaps while preserving stable locator.
        let mut feed = Feed::new(1, 7);
        let mut views = [View::new(&feed), View::new(&feed)];
        let repost = feed.rows()[7];
        assert_eq!(repost.occurrence, 8);
        assert_eq!(repost.post, feed.rows()[0].post);
        views[1].select(repost);
        views[1].next_attachment(&feed);
        views[1].remember_top(&feed, 7, 16.);
        views[1].save(&feed);
        let origin = views[1].return_point();
        let selected = origin.locator(&feed).unwrap();
        for edit in [Edit::Prepend, Edit::Reverse, Edit::SwapAttachments] {
            feed.edit(feed.version(), edit, &mut views).unwrap();
        }
        let expected_index = feed.index(repost.occurrence).unwrap();
        assert_eq!(
            views[1].locator(&feed).unwrap().attachment,
            selected.attachment
        );
        assert_eq!(views[1].top(&feed), Some((expected_index, 16.)));
        assert_eq!(views[1].restore(&feed), Ok(expected_index));
        // Browsing and reordering never steal media-key ownership from background music.
        assert_eq!(targets.target(), Some(music_id));

        // 5. Optional manual pause of background music BEFORE playing the feed attachment.
        let auto_pause = if manually_paused_before_attachment {
            let manual = music.command(Action::Toggle).unwrap();
            targets.submitted(manual);
            music_state.paused = true;
            assert!(music.observe(music_id, music_state));
            targets.observe(music_id, music.phase(), &[Receipt::Applied(manual)]);
            assert_eq!(targets.playing_target(), None);
            None
        } else {
            let pause = music.command(Action::Toggle).unwrap();
            assert!(targets.interrupt(pause));
            music_state.paused = true;
            assert!(music.observe(music_id, music_state));
            targets.observe(music_id, music.phase(), &[Receipt::Applied(pause)]);
            assert_eq!(targets.pause_state(pause), PauseState::Confirmed);
            Some(pause)
        };

        // 6. Play bounded offline feed audio attachment; mutate feed mid-playback; return.
        let clip_owner = CancelToken::new();
        let clip_source = ReadSource::from_bytes(
            selected.attachment,
            b"RIFF\x24\0\0\0WAVEfmt ".as_slice().into(),
        )
        .no_store();
        clip_source.revoke_with(&clip_owner).unwrap();
        let clip_grant = clip_source
            .grant(
                ReadPurpose::Open,
                0..16,
                Instant::now() + Duration::from_secs(30),
            )
            .unwrap();
        assert!(!clip_grant.cacheable());
        let mut clip = Player::default();
        let clip_id = clip.open("pulse-v10.wav".into()).unwrap().id();
        targets.selected(clip_id);
        assert!(clip.observe(clip_id, State::default()));
        targets.observe(clip_id, clip.phase(), &[]);
        assert_eq!(targets.target(), Some(clip_id));

        feed.edit(feed.version(), Edit::Prepend, &mut views)
            .unwrap();
        views[1].select(feed.rows()[0]);
        assert_eq!(
            views[1].back(&feed, selected, &origin),
            Ok(feed.index(repost.occurrence).unwrap())
        );
        assert_eq!(
            views[1].locator(&feed).unwrap().attachment,
            selected.attachment
        );
        assert_eq!(
            views[1].top(&feed),
            Some((feed.index(repost.occurrence).unwrap(), 16.))
        );

        // Return closes attachment, revokes its temporary grant, and resumes ONLY auto-paused music.
        clip_owner.cancel();
        assert!(clip_grant.check().is_err());
        assert!(clip.close());
        targets.retire(clip_id);

        if let Some(pause) = auto_pause {
            assert!(targets.resume(pause));
            let restore = music.command(Action::Toggle).unwrap();
            targets.resuming(restore);
            music_state.paused = false;
            assert!(music.observe(music_id, music_state));
            targets.observe(music_id, music.phase(), &[Receipt::Applied(restore)]);
            assert_eq!(music.phase(), PlayerPhase::Playing);
            assert_eq!(targets.target(), Some(music_id));
            assert_eq!(targets.playing_target(), Some(music_id));
        } else {
            assert_eq!(music.phase(), PlayerPhase::Paused);
            assert_eq!(targets.playing_target(), None);
        }

        // Background music queue, position, and cancelled transcription remain intact.
        assert_eq!(music.state().position, Duration::from_secs(42));
        assert_eq!(music.queue_row(), Some(0));
        assert_eq!(ctl.phase(), Phase::Cancelled);
        let Some(QueueAction::Open(next)) = music.step_queue(QueueStep::Next) else {
            panic!("background music queue was replaced");
        };
        assert_eq!(next.path(), std::path::Path::new("bgm-2.wav"));
    }
}

#[test]
fn unapproved_cloud_translation_is_refused_with_zero_egress_and_unknown_note_append_dedups() {
    use iris_plugin_host::highlights::{AppendTarget, DeliveryOutcome, delivery::Deliveries};

    // 1. Unapproved cloud translation sends ZERO outbound bytes
    let subtitle = b"1\n00:00:00,250 --> 00:00:00,300\nhello\n\n";
    let mut egress_bytes = 0_u64;
    assert_eq!(
        request_cloud_translation(
            None,
            "https://api.example.invalid/translate",
            subtitle,
            &mut egress_bytes
        ),
        Err(ErrorCode::Denied)
    );
    assert_eq!(egress_bytes, 0);

    // Partial capability or unacknowledged paid-service cost also sends ZERO bytes
    let incomplete = CloudTranslationApproval {
        recipient: "https://api.example.invalid/translate".into(),
        bytes: subtitle.len(),
        paid_service_acknowledged: false,
        capabilities: vec![Capability::SubtitleTranslate, Capability::NetHttp],
    };
    assert_eq!(
        request_cloud_translation(
            Some(&incomplete),
            "https://api.example.invalid/translate",
            subtitle,
            &mut egress_bytes
        ),
        Err(ErrorCode::Denied)
    );
    assert_eq!(egress_bytes, 0);

    // 2. Unknown note-append delivery outcome prevents duplicate retry via Deliveries
    let fixture = Fixture::new();
    let mut manifest: serde_json::Value = serde_json::from_slice(STUDY).unwrap();
    manifest["id"] = "example.minutes".into();
    manifest["dependencies"] = serde_json::json!([{
        "id": "iris.notes",
        "min_version": "0.1.8",
        "feature": "Save minutes",
        "contract": { "id": "notes.append", "version": 1 }
    }]);
    let mut index = ManifestIndex::default();
    let registration = index
        .register(&serde_json::to_vec(&manifest).unwrap())
        .unwrap();
    let generation = fixture.plan.track.scene.generation;
    let scope = Scope::normal(
        fixture.target.media.profile.0,
        11,
        generation.context.0,
        generation.media.0,
    );
    let access = Access::local(
        Capability::UiDockPanel,
        Requester::User,
        generation.media.0,
        1,
    );
    let mut session = Session::enabled(registration.clone(), scope);
    let expires = Instant::now() + Duration::from_secs(60);
    session
        .grant(&index, Requester::User, access, expires)
        .unwrap();
    let binding = session.bind(&index, access).unwrap();
    let mut host = Host {
        index: &index,
        registration: &registration,
        instance: 1,
        session: &mut session,
        scope,
        access,
        source: None,
    };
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
    let event = Invocation::begin(&mut host, &binding, expires).unwrap();
    let review = deliveries
        .review_minutes(&host, event, target, "转写纪要 1".into())
        .unwrap();
    let mut writes = 0_usize;
    let receipt = deliveries
        .confirm_note(
            review.id,
            &mut host,
            Some(target),
            Some(fixture.plan.track.scene),
            |_, _| {
                writes += 1;
                DeliveryOutcome::Unknown
            },
        )
        .unwrap();
    assert_eq!(receipt.outcome, DeliveryOutcome::Unknown);
    assert_eq!(writes, 1);
    // Re-confirming the exact same review ID after Unknown outcome is refused (0 duplicate writes!)
    assert!(
        deliveries
            .confirm_note(
                review.id,
                &mut host,
                Some(target),
                Some(fixture.plan.track.scene),
                |_, _| {
                    writes += 1;
                    DeliveryOutcome::Completed
                }
            )
            .is_err()
    );
    assert_eq!(writes, 1);
    fixture.worker.shutdown().unwrap();
}
