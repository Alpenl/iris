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

    // Invalid provider names (blank / BiDi / control) are rejected
    assert_eq!(
        LocalProvider::validated(" \t ", "0.0.1", [1; 32], "MIT"),
        Err(ErrorCode::InvalidArgument)
    );
    assert_eq!(
        LocalProvider::validated("local.asr\u{202E}", "0.0.1", [1; 32], "MIT"),
        Err(ErrorCode::InvalidArgument)
    );

    // Explicitly selecting a verified local provider enables Start -> Pause -> Resume -> Complete
    let provider = LocalProvider::validated("local.whisper-tiny", "0.0.1", [9; 32], "MIT").unwrap();
    ctl.select_provider(provider);
    ctl.apply(Control::Start, track_a);
    assert_eq!(ctl.phase(), Phase::Running);
    assert_eq!(ctl.controls(true), vec![Control::Pause, Control::Cancel]);

    // Seek and speed changes on the same audio track keep transcription running
    assert!(ctl.observe_playback_seek_or_speed(track_a));
    ctl.record_progress(1500, 1, false);
    ctl.apply(Control::Pause, track_a);
    assert_eq!(ctl.phase(), Phase::Paused);
    assert_eq!(
        ctl.controls(true),
        vec![Control::Resume, Control::Cancel, Control::ExportSrt]
    );
    ctl.apply(Control::Resume, track_a);
    assert_eq!(ctl.phase(), Phase::Running);

    // Switching audio tracks cancels active transcription cleanly
    assert!(!ctl.observe_playback_seek_or_speed(track_b));
    assert_eq!(ctl.phase(), Phase::Cancelled);

    // Restarting on track_b and completing exposes ExportSrt
    ctl.apply(Control::Start, track_b);
    ctl.record_progress(2000, 2, true);
    assert_eq!(ctl.phase(), Phase::Completed);
    assert_eq!(ctl.controls(true), vec![Control::ExportSrt, Control::Start]);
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
