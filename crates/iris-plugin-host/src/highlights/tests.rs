use super::delivery::{Deliveries, Destination, Position};
use super::study::{Captured, Insertion, Track, Transcript, Transfer};
use super::*;
use iris_api::v2::{
    DeliveryOutcome as Outcome, HostEvent, Id, WireU64,
    enhance::{HeatRange, TimedTextSegment},
};
use iris_core::{
    annotations::{Addition, AppendTarget},
    library::{ContentId, ContentRevision, ProfileId},
};

mod guest;

const SCOPE: Scope = Scope::normal(5, 9, 1, 17);
const PLUGIN: &[u8] = br#"{
    "id":"probe.highlights","name":"Highlights","version":"0.0.1","api_version":"0.0.9",
    "protocol":2,"abi":2,"entry":"plugin.wasm",
    "commands":[{"id":"next_highlight","title":"Next"},{"id":"play_highlights","title":"Play"},
        {"id":"note_highlight","title":"Write"}],
    "permissions":["read_state","control_playback","media_enhance","read_media_audio","ui_sidebar"],
    "dependencies":[{"id":"iris.notes","min_version":"0.1.8","feature":"Save minutes",
        "contract":{"id":"notes.append","version":1}}]
}"#;
const STUDY: &[u8] = include_bytes!("../../../../examples/plugins/study/plugin.json");
const AUDIENCE: &[u8] = br#"{
    "id":"probe.audience","name":"Audience","version":"0.0.1","api_version":"0.0.9",
    "protocol":2,"abi":2,"entry":"plugin.wasm","permissions":["media_enhance"]
}"#;
const UPLOADER: &[u8] = br#"{
    "id":"probe.destination","name":"Transfer","version":"0.0.1","api_version":"0.0.9",
    "protocol":2,"abi":2,"entry":"plugin.wasm","subscribe_events":["content"],
    "permissions":["ui_modal","net_http","upload_selection"],"network":{"net_public":true}
}"#;

fn scene() -> Scene {
    Scene {
        key: MediaKey {
            profile: ProfileId(5),
            content: ContentId(6),
            revision: ContentRevision(3),
        },
        generation: Generation {
            media: Id(17),
            seek: Id(1),
            context: Id(9),
        },
        duration_ms: 100_000,
        live: false,
    }
}

fn note() -> AppendTarget {
    AppendTarget {
        profile: ProfileId(5),
        session: 18,
        note: [5; 16],
        draft: None,
        caret: None,
        revision: 8,
        media: None,
    }
}

fn setup<'a>(
    index: &'a ManifestIndex,
    registration: &'a Registration,
    session: &'a mut Session,
    instance: u64,
) -> Host<'a> {
    Host {
        index,
        registration,
        instance,
        session,
        scope: SCOPE,
        access: Access::local(Capability::ReadState, Requester::User, 17, 1),
        source: None,
    }
}

fn later() -> Instant {
    Instant::now() + Duration::from_secs(60)
}

fn invoke(host: &mut Host<'_>, cap: Capability) -> Invocation {
    host.access = Access::local(cap, Requester::User, 17, 1);
    if host.session.bind(host.index, host.access).is_err() {
        host.session
            .grant(host.index, Requester::User, host.access, later())
            .unwrap();
    }
    let binding = host.session.bind(host.index, host.access).unwrap();
    Invocation::begin(host, &binding, later()).unwrap()
}

fn timeline(highlights: &mut Highlights, host: &mut Host<'_>, scene: Scene) {
    let event = invoke(host, Capability::MediaEnhance);
    let heat = [25_000, 75_000].map(|ms| HeatRange {
        start_ms: WireU64(ms),
        end_ms: WireU64(ms + 1),
        intensity: 100,
    });
    highlights
        .timeline(
            host,
            event,
            scene,
            &HostCommand::SetTimelineMeta {
                media: scene.generation.media,
                generation: scene.generation,
                chapters: vec![],
                heat: heat.into(),
                activity: vec![],
                skip: vec![],
            },
        )
        .unwrap();
}

#[test]
fn native_controls_and_queued_work_do_not_survive_regrant_or_reload() {
    use native::Authorization;
    let mut index = ManifestIndex::default();
    let owner = index.register(PLUGIN).unwrap();
    let mut session = Session::enabled(owner.clone(), SCOPE);
    let cap = Capability::UiSidebar;
    let access = Access::local(cap, Requester::User, 17, 3);
    let capture = |s: &Session| Authorization::capture(&index, s, &owner, SCOPE, 1, [access]);
    assert!(capture(&session).is_err());
    session
        .grant(&index, Requester::User, access, later())
        .unwrap();
    let auth = capture(&session).unwrap();
    assert!(auth.available(&index, std::slice::from_ref(&session)));
    assert!(
        auth.lease(
            &index,
            std::slice::from_mut(&mut session),
            Capability::ReadState
        )
        .is_err()
    );
    let job = auth
        .lease(&index, std::slice::from_mut(&mut session), cap)
        .unwrap();
    let mut service = Deliveries::default();
    let review = auth
        .with(
            &index,
            std::slice::from_mut(&mut session),
            cap,
            |host, grant| {
                let event = Invocation::begin(host, grant, later())?;
                service.review_minutes(host, event, note(), "本地纪要".into())
            },
        )
        .unwrap();
    assert_eq!(review.preview, "本地纪要");
    assert!(job.active());
    session.revoke(cap);
    assert!(!job.active());
    session
        .grant(&index, Requester::User, access, later())
        .unwrap();
    assert!(!auth.available(&index, std::slice::from_ref(&session)));
    let new = capture(&session).unwrap();
    let receipt = new
        .with(
            &index,
            std::slice::from_mut(&mut session),
            cap,
            |host, _| {
                service.confirm_note(review.id, host, Some(note()), None, |_, _| {
                    panic!("stale request")
                })
            },
        )
        .unwrap();
    assert_eq!(receipt.outcome, Outcome::Rejected);
    let job = new
        .lease(&index, std::slice::from_mut(&mut session), cap)
        .unwrap();
    session.reload(SCOPE);
    assert!(!job.active());
    assert!(!new.available(&index, std::slice::from_ref(&session)));
}

#[test]
fn seek_surface_reads_a_live_snapshot_only_while_both_contributions_are_authorized() {
    let mut index = ManifestIndex::default();
    let reg = index.register(PLUGIN).unwrap();
    let provider = index.register(AUDIENCE).unwrap();
    let mut source = Session::enabled(provider.clone(), SCOPE);
    let mut session = Session::enabled(reg.clone(), SCOPE);
    let mut analysis = Highlights::default();
    timeline(
        &mut analysis,
        &mut setup(&index, &provider, &mut source, 1),
        scene(),
    );
    let mut host = setup(&index, &reg, &mut session, 2);
    host.source = Some((&source, SCOPE));
    assert!(analysis.samples(&host, scene()).is_none());
    host.session
        .grant(&index, Requester::User, host.access, later())
        .unwrap();
    let curve: &[f32; 256] = analysis.samples(&host, scene()).unwrap();
    assert!(curve[64] > 0.0);
    let mut sought = scene();
    sought.generation.seek = Id(10);
    assert_eq!(analysis.samples(&host, sought), Some(curve));
    sought.generation.context = Id(22);
    assert!(analysis.samples(&host, sought).is_none());
    let event = invoke(&mut host, Capability::ReadState);
    analysis.bind_surface(&mut host, event, scene()).unwrap();
    assert!(
        analysis
            .samples_if_current(&index, std::slice::from_ref(&source), scene())
            .is_none()
    );
    host.session.revoke(Capability::ReadState);
    assert!(analysis.samples(&host, scene()).is_none());
    source.revoke(Capability::MediaEnhance);
    let mut host = setup(&index, &reg, &mut session, 2);
    host.session
        .grant(&index, Requester::User, host.access, later())
        .unwrap();
    host.source = Some((&source, SCOPE));
    assert!(analysis.samples(&host, scene()).is_none());
}

#[test]
fn read_only_seek_surface_never_starts_or_rebinds_a_plugin() {
    let mut index = ManifestIndex::default();
    let reg = index.register(PLUGIN).unwrap();
    let provider = index.register(AUDIENCE).unwrap();
    let mut sessions = [
        Session::enabled(provider.clone(), SCOPE),
        Session::enabled(reg.clone(), SCOPE),
    ];
    let mut analysis = Highlights::default();
    timeline(
        &mut analysis,
        &mut setup(&index, &provider, &mut sessions[0], 1),
        scene(),
    );
    assert!(
        analysis
            .samples_if_current(&index, &sessions, scene())
            .is_none()
    );
    assert!(!sessions[1].is_active());
    let [source, reader] = &mut sessions;
    let mut host = setup(&index, &reg, reader, 2);
    host.source = Some((source, SCOPE));
    let event = invoke(&mut host, Capability::ReadState);
    analysis.bind_surface(&mut host, event, scene()).unwrap();
    assert!(
        analysis
            .samples_if_current(&index, &sessions, scene())
            .unwrap()[64]
            > 0.0
    );
    assert!(
        analysis
            .samples_if_current(
                &index,
                &sessions,
                Scene {
                    live: true,
                    ..scene()
                }
            )
            .is_none()
    );
    sessions[1].revoke(Capability::ReadState);
    let _replacement = invoke(
        &mut setup(&index, &reg, &mut sessions[1], 2),
        Capability::ReadState,
    );
    assert!(
        analysis
            .samples_if_current(&index, &sessions, scene())
            .is_none()
    );
    timeline(
        &mut analysis,
        &mut setup(&index, &reg, &mut sessions[1], 2),
        scene(),
    );
    assert!(
        analysis
            .samples_if_current(&index, &sessions, scene())
            .is_some()
    );
    sessions[1].disable();
    assert!(
        analysis
            .samples_if_current(&index, &sessions, scene())
            .is_none()
    );
}

#[test]
fn audio_navigation_and_note_links_use_the_same_observed_peak_in_a_long_recording() {
    let mut index = ManifestIndex::default();
    let reg = index.register(PLUGIN).unwrap();
    let mut session = Session::enabled(reg.clone(), SCOPE);
    let mut host = setup(&index, &reg, &mut session, 1);
    let mut h = Highlights::default();
    let scene = Scene {
        duration_ms: 86_400_000,
        ..scene()
    };
    let event = invoke(&mut host, Capability::ReadMediaAudio);
    h.levels(
        &mut host,
        event,
        scene,
        &[(4000, -54.), (4037, -6.), (4075, -70.)],
    )
    .unwrap();
    let event = invoke(&mut host, Capability::ControlPlayback);
    let mut actions = Vec::new();
    assert_eq!(
        h.command(
            &mut host,
            event,
            scene,
            "next_highlight",
            Clock::default(),
            |action| {
                actions.push(action);
                true
            }
        ),
        Ok(Playback::Jumped)
    );
    let (_, link) = h.nearest(&host, scene, 4500, &"a".repeat(64)).unwrap();
    assert_eq!(link.position_ms, 4037);
    assert_eq!(
        actions,
        [Action::Seek(Duration::from_millis(link.position_ms))]
    );
}

#[test]
fn rms_does_not_override_audience_data_or_restart_a_sequence_on_each_observation() {
    let mut index = ManifestIndex::default();
    let reg = index.register(PLUGIN).unwrap();
    let mut session = Session::enabled(reg.clone(), SCOPE);
    let mut host = setup(&index, &reg, &mut session, 1);
    let mut h = Highlights::default();
    timeline(&mut h, &mut host, scene());
    let event = invoke(&mut host, Capability::ReadMediaAudio);
    h.levels(&mut host, event, scene(), &[(10_000, -6.0)])
        .unwrap();
    assert_eq!(h.samples(&host, scene()).unwrap()[25], 0.0);
    h.clear();
    let event = invoke(&mut host, Capability::ReadMediaAudio);
    h.levels(&mut host, event, scene(), &[(10_000, -6.0), (50_000, -6.0)])
        .unwrap();
    assert!(h.samples(&host, scene()).unwrap()[25] > 0.0);
    let event = invoke(&mut host, Capability::ControlPlayback);
    h.command(
        &mut host,
        event,
        scene(),
        "play_highlights",
        Clock::default(),
        |_| true,
    )
    .unwrap();
    let event = invoke(&mut host, Capability::ReadMediaAudio);
    h.levels(&mut host, event, scene(), &[(80_000, -1.0)])
        .unwrap();
    assert_eq!(
        h.tick(&host, scene(), Clock::default(), |_| panic!()),
        Playback::Waiting
    );
    host.session.revoke(Capability::ReadMediaAudio);
    assert_eq!(
        h.tick(&host, scene(), Clock::default(), |_| panic!()),
        Playback::Stopped
    );
    assert!(h.samples(&host, scene()).is_none());
}

#[test]
fn clocks_do_not_advance_a_pending_seek_and_revoke_stops_the_sequence() {
    let mut index = ManifestIndex::default();
    let reg = index.register(PLUGIN).unwrap();
    let mut session = Session::enabled(reg.clone(), SCOPE);
    let mut host = setup(&index, &reg, &mut session, 1);
    let mut h = Highlights::default();
    timeline(&mut h, &mut host, scene());
    let event = invoke(&mut host, Capability::ControlPlayback);
    let mut actions = vec![];
    assert_eq!(
        h.command(
            &mut host,
            event,
            scene(),
            "play_highlights",
            Clock {
                paused: true,
                ..Clock::default()
            },
            |a| {
                actions.push(a);
                true
            }
        ),
        Ok(Playback::Jumped)
    );
    assert_eq!(
        actions,
        [Action::Seek(Duration::from_millis(21_029)), Action::Toggle]
    );
    let tick = |ms, settled| Clock {
        position_ms: ms,
        settled,
        ..Clock::default()
    };
    assert_eq!(
        h.tick(&host, scene(), tick(86_000, false), |_| panic!()),
        Playback::Waiting
    );
    assert_eq!(
        h.tick(&host, scene(), tick(21_029, true), |_| panic!()),
        Playback::Waiting
    );
    assert_eq!(
        h.tick(&host, scene(), tick(30_000, false), |a| {
            actions.push(a);
            true
        }),
        Playback::Jumped
    );
    assert_eq!(actions[2], Action::Seek(Duration::from_millis(71_029)));
    host.session.revoke(Capability::MediaEnhance);
    assert_eq!(
        h.tick(&host, scene(), tick(71_029, true), |_| panic!()),
        Playback::Stopped
    );
    assert!(h.samples(&host, scene()).is_none());
}

#[test]
fn live_unknown_duration_same_path_replacement_and_failed_seeks_never_jump() {
    let mut index = ManifestIndex::default();
    let reg = index.register(PLUGIN).unwrap();
    let mut session = Session::enabled(reg.clone(), SCOPE);
    let mut host = setup(&index, &reg, &mut session, 1);
    let mut h = Highlights::default();
    timeline(&mut h, &mut host, scene());
    let event = invoke(&mut host, Capability::ControlPlayback);
    assert_eq!(
        h.command(
            &mut host,
            event,
            scene(),
            "play_highlights",
            Clock::default(),
            |_| false
        ),
        Err(ErrorCode::BadState)
    );
    assert_eq!(
        h.tick(&host, scene(), Clock::default(), |_| panic!()),
        Playback::Stopped
    );
    let mut replaced = scene();
    replaced.key.revision = ContentRevision(4);
    for target in [
        replaced,
        Scene {
            live: true,
            ..scene()
        },
        Scene {
            duration_ms: 0,
            ..scene()
        },
    ] {
        let event = invoke(&mut host, Capability::ControlPlayback);
        assert_eq!(
            h.command(
                &mut host,
                event,
                target,
                "next_highlight",
                Clock::default(),
                |_| panic!()
            ),
            Ok(Playback::NoData)
        );
        assert!(h.samples(&host, target).is_none());
    }
    let event = invoke(&mut host, Capability::ControlPlayback);
    let clock = Clock {
        position_ms: 75_100,
        ..Clock::default()
    };
    assert_eq!(
        h.command(
            &mut host,
            event,
            scene(),
            "next_highlight",
            clock,
            |_| panic!()
        ),
        Ok(Playback::LastPeak)
    );
}

fn request(host: &mut Host<'_>, deliveries: &mut Deliveries, target: AppendTarget) -> Id {
    let event = invoke(host, Capability::UiSidebar);
    let command = HostCommand::DeliverText {
        request_id: Id(77),
        dependency: "iris.notes".into(),
        text: "memo".into(),
    };
    let prompt = deliveries
        .request(host, event, command, Destination::general(target).unwrap())
        .unwrap();
    assert_eq!(prompt.sender, *host.registration);
    assert_eq!(prompt.recipient.as_deref(), Some("iris.notes"));
    assert_eq!(prompt.bytes, 4);
    prompt.id
}

#[test]
fn dependency_queries_reveal_only_approved_notes_targets_and_do_not_write() {
    let mut index = ManifestIndex::default();
    let reg = index.register(PLUGIN).unwrap();
    let mut session = Session::enabled(reg.clone(), SCOPE);
    let mut host = setup(&index, &reg, &mut session, 1);
    let target = Destination::general(note()).unwrap();
    for (dependency, destination, expected) in [
        ("iris.notes", Some(&target), true),
        ("iris.notes", None, false),
        ("unknown.package", Some(&target), false),
    ] {
        let event = invoke(&mut host, Capability::UiSidebar);
        let command = HostCommand::CheckDependency {
            request_id: Id(3),
            dependency: dependency.into(),
        };
        let answer = Deliveries::availability(&mut host, event, &command, destination).unwrap();
        assert!(matches!(answer, HostEvent::DependencyAvailability {
                request_id: Id(3), available
            } if available == expected));
    }
}

#[test]
fn unapproved_changed_or_revoked_target_never_writes_and_a_receipt_is_final() {
    let mut index = ManifestIndex::default();
    let reg = index.register(PLUGIN).unwrap();
    let mut session = Session::enabled(reg.clone(), SCOPE);
    let mut host = setup(&index, &reg, &mut session, 1);
    let mut d = Deliveries::default();
    let id = request(&mut host, &mut d, note());
    assert_eq!(d.reject(id).unwrap().outcome, Outcome::Rejected);
    let id = request(&mut host, &mut d, note());
    let peer = AppendTarget {
        revision: note().revision + 1,
        ..note()
    };
    assert_eq!(
        d.confirm_note(id, &mut host, Some(peer), None, |_, _| panic!())
            .unwrap()
            .outcome,
        Outcome::Rejected
    );
    let id = request(&mut host, &mut d, note());
    host.session.revoke(Capability::UiSidebar);
    let _replacement = invoke(&mut host, Capability::UiSidebar);
    assert_eq!(
        d.confirm_note(id, &mut host, Some(note()), None, |_, _| panic!())
            .unwrap()
            .outcome,
        Outcome::Rejected
    );
    let id = request(&mut host, &mut d, note());
    let receipt = d
        .confirm_note(id, &mut host, Some(note()), None, |to, item| {
            assert!(to == note());
            assert!(matches!(item, Addition::Minutes(s) if s == "memo"));
            Outcome::Completed
        })
        .unwrap();
    assert!(matches!(
        receipt.into_event(&host),
        Some(HostEvent::DeliveryResult {
            request_id: Id(77),
            outcome: Outcome::Completed
        })
    ));
    assert!(matches!(
        d.confirm_note(id, &mut host, Some(note()), None, |_, _| panic!()),
        Err(ErrorCode::StaleHandle)
    ));
}

#[test]
fn nearest_highlight_belongs_to_the_selected_draft_and_original_sender() {
    let mut index = ManifestIndex::default();
    let reg = index.register(PLUGIN).unwrap();
    let mut session = Session::enabled(reg.clone(), SCOPE);
    let mut host = setup(&index, &reg, &mut session, 1);
    let mut h = Highlights::default();
    timeline(&mut h, &mut host, scene());
    let mut d = Deliveries::default();
    let target = AppendTarget {
        media: Some(scene().key),
        draft: Some([7; 16]),
        ..note()
    };
    let digest = "a".repeat(64);
    let pos = Position {
        scene: scene(),
        ms: 76_000,
        digest: &digest,
    };
    let event = invoke(&mut host, Capability::ReadState);
    assert!(d.highlight(&host, event, &h, note(), pos).is_err());
    let event = invoke(&mut host, Capability::ReadState);
    let p = d.highlight(&host, event, &h, target, pos).unwrap();
    let result = d
        .confirm_note(
            p.id,
            &mut host,
            Some(target),
            Some(scene()),
            |selection, item| {
                assert!(selection == target);
                let Addition::Highlight(at) = item else {
                    panic!()
                };
                assert!(at.matches(&digest));
                assert_eq!(at.position_ms, 75_195);
                Outcome::Completed
            },
        )
        .unwrap();
    assert_eq!(result.outcome, Outcome::Completed);
    let event = invoke(&mut host, Capability::ReadState);
    let p = d.highlight(&host, event, &h, target, pos).unwrap();
    host.session.revoke(Capability::MediaEnhance);
    assert_eq!(
        d.confirm_note(
            p.id,
            &mut host,
            Some(target),
            Some(scene()),
            |_, _| panic!()
        )
        .unwrap()
        .outcome,
        Outcome::Rejected
    );
}

#[test]
fn late_capture_stale_track_and_revoked_transcript_do_not_follow_other_media() {
    let mut index = ManifestIndex::default();
    let reg = index.register(STUDY).unwrap();
    let mut session = Session::enabled(reg.clone(), SCOPE);
    let mut host = setup(&index, &reg, &mut session, 2);
    let digest = "a".repeat(64);
    let target = AppendTarget {
        media: Some(scene().key),
        draft: Some([7; 16]),
        ..note()
    };
    let position = Position {
        scene: scene(),
        ms: 5,
        digest: &digest,
    };
    let event = invoke(&mut host, Capability::InsertVideoFrame);
    let capture = Insertion::begin(&host, event, target, position).unwrap();
    let mut after = scene();
    after.generation.seek = Id(4);
    assert_eq!(
        capture.finish(
            &mut host,
            Some(target),
            Position {
                scene: after,
                ..position
            },
            Captured::Frame(vec![1]),
            |_, _| panic!()
        ),
        Err(ErrorCode::StaleHandle)
    );
    let event = invoke(&mut host, Capability::InsertVideoFrame);
    let capture = Insertion::begin(&host, event, target, position).unwrap();
    assert_eq!(
        capture.finish(
            &mut host,
            Some(target),
            Position {
                ms: 150,
                ..position
            },
            Captured::Frame(vec![1]),
            |_, _| panic!()
        ),
        Err(ErrorCode::StaleHandle)
    );
    let event = invoke(&mut host, Capability::ReadSubtitleCue);
    let capture = Insertion::begin(&host, event, target, position).unwrap();
    assert_eq!(
        capture.finish(
            &mut host,
            Some(target),
            position,
            Captured::Subtitle("字幕".into()),
            |_, item| {
                assert!(matches!(item, Addition::Excerpt { text, .. } if text == "字幕"));
                Outcome::Completed
            }
        ),
        Ok(Outcome::Completed)
    );
    let track = Track {
        scene: scene(),
        name: "audio.3",
        revision: Id(71),
    };
    let row = |id: &str, start, end| TimedTextSegment {
        segment_id: id.into(),
        start_ms: WireU64(start),
        end_ms: WireU64(end),
        text: "原文".into(),
        translation: Some("Translation".into()),
    };
    let event = invoke(&mut host, Capability::TranscribeAudio);
    let transcript = Transcript::local(
        &mut host,
        event,
        track,
        vec![row("one", 0, 50), row("two", 25, 90)],
    )
    .unwrap();
    assert_eq!(transcript.follow(&host, track, 25).unwrap().len(), 2);
    assert_eq!(
        transcript
            .follow(
                &host,
                Track {
                    scene: after,
                    ..track
                },
                50
            )
            .unwrap()[0]
            .segment_id,
        "two"
    );
    assert!(transcript.follow(&host, track, 90).unwrap().is_empty());
    assert_eq!(transcript.search(&host, track, "tRans").unwrap().len(), 2);
    assert!(
        transcript
            .search(
                &host,
                Track {
                    revision: Id(72),
                    ..track
                },
                ""
            )
            .is_err()
    );
    host.session.revoke(Capability::TranscribeAudio);
    assert!(transcript.follow(&host, track, 0).is_err());
}

#[test]
fn selected_audio_only_crosses_a_separate_single_use_approved_upload() {
    let mut index = ManifestIndex::default();
    let reg = index.register(STUDY).unwrap();
    let destination = index.register(UPLOADER).unwrap();
    let mut session = Session::enabled(reg.clone(), SCOPE);
    let mut transport = Session::enabled(destination.clone(), SCOPE);
    let mut host = setup(&index, &reg, &mut session, 1);
    let track = Track {
        scene: scene(),
        name: "audio.3",
        revision: Id(41),
    };
    let clip = study::Clip {
        panel: "study",
        track,
        start_ms: 3000,
        recipient: 14,
    };
    for invalid in [
        study::Clip {
            panel: "missing",
            ..clip
        },
        study::Clip {
            start_ms: 99_999,
            ..clip
        },
    ] {
        let event = invoke(&mut host, Capability::TranscribeAudio);
        assert!(Transfer::preview(&mut host, event, invalid, &[0; 32]).is_err());
    }
    let event = invoke(&mut host, Capability::TranscribeAudio);
    let transfer = Transfer::preview(&mut host, event, clip, &[1; 32]).unwrap();
    assert_eq!(transfer.service().model, "pocketsphinx-en-us");
    assert_eq!(transfer.byte_count(), 44 + 64);
    assert_eq!(transfer.time_range(), 3000..3002);
    let access = transfer.reviewed_access();
    assert!(
        host.session
            .grant(&index, Requester::User, access, later())
            .is_err()
    );
    let mut uploader = setup(&index, &destination, &mut transport, 2);
    uploader.access = access;
    uploader.source = Some((&*host.session, SCOPE));
    assert!(uploader.session.bind(&index, access).is_err());
    uploader
        .session
        .grant(&index, Requester::User, access, later())
        .unwrap();
    let grant = uploader.session.bind(&index, access).unwrap();
    let call = Invocation::begin(&mut uploader, &grant, later()).unwrap();
    assert_eq!(
        transfer.send(
            &mut uploader,
            call,
            track,
            14,
            |recipient, service, bytes| {
                assert_eq!(recipient, 14);
                assert_eq!(service.model, "pocketsphinx-en-us");
                assert_eq!(&bytes[..4], b"RIFF");
                assert_eq!(&bytes[44..48], &[1, 0, 1, 0]);
                bytes.len()
            }
        ),
        Ok(108)
    );
    assert!(uploader.session.bind(&index, access).is_err());
}

#[test]
fn a_new_audio_track_or_withdrawn_source_invalidates_an_approved_upload() {
    let mut index = ManifestIndex::default();
    let reg = index.register(STUDY).unwrap();
    let destination = index.register(UPLOADER).unwrap();
    let track = Track {
        scene: scene(),
        name: "audio.3",
        revision: Id(45),
    };
    for revoke in [false, true] {
        let mut session = Session::enabled(reg.clone(), SCOPE);
        let mut transport = Session::enabled(destination.clone(), SCOPE);
        let mut host = setup(&index, &reg, &mut session, 1);
        let event = invoke(&mut host, Capability::TranscribeAudio);
        let transfer = Transfer::preview(
            &mut host,
            event,
            study::Clip {
                panel: "study",
                track,
                start_ms: 0,
                recipient: 14,
            },
            &[1; 32],
        )
        .unwrap();
        let access = transfer.reviewed_access();
        let mut uploader = setup(&index, &destination, &mut transport, 2);
        uploader.access = access;
        uploader
            .session
            .grant(&index, Requester::User, access, later())
            .unwrap();
        let grant = uploader.session.bind(&index, access).unwrap();
        let call = Invocation::begin(&mut uploader, &grant, later()).unwrap();
        let now = if revoke {
            host.session.revoke(Capability::TranscribeAudio);
            track
        } else {
            Track {
                revision: Id(46),
                ..track
            }
        };
        uploader.source = Some((host.session, SCOPE));
        assert_eq!(
            transfer.send(&mut uploader, call, now, 14, |_, _, _| panic!()),
            Err(ErrorCode::Denied)
        );
    }
}
