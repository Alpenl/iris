//! Protocol exercise for the two synthetic audio streams in tests/probes/media.
//! Pulse identification here is deliberately test-only and cannot recognize speech.
use super::*;
use crate::{
    grants::Scope,
    jobs::{Error, Journal},
    manifest::ManifestIndex,
    session::Session,
};
use iris_api::v2::{Generation, WireU64};
use iris_core::{
    library::{ContentId, ContentRevision, MediaKey, ProfileId},
    resource::ResourceId,
};
use std::time::{Duration, Instant};

const SCOPE: Scope = Scope::normal(5, 8, 11, 17);

fn plan() -> LocalPlan<'static> {
    LocalPlan {
        job: 41,
        resource: ResourceId {
            profile: 5,
            account: 0,
            source: 1,
            object: 6,
            revision: 3,
            representation: 9,
        },
        track: Track {
            scene: Scene {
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
                duration_ms: 6000,
                live: false,
            },
            name: "audio.original",
            revision: Id(71),
        },
        clock: SourceClock {
            zero_pts: 1500,
            numerator: 1,
            denominator: 1000,
        },
        audio_sha256: [12; 32],
        recognizer_sha256: [24; 32],
    }
}

fn exercise(test: impl FnOnce(&mut Host<'_>, &mut Checkpoint)) {
    let mut index = ManifestIndex::default();
    let mut manifest: serde_json::Value = serde_json::from_slice(include_bytes!(
        "../../../../../examples/plugins/study/plugin.json"
    ))
    .unwrap();
    // The artifact grant is intentionally separate from transcribe_audio.
    manifest["permissions"]
        .as_array_mut()
        .unwrap()
        .push("media_enhance".into());
    let registration = index
        .register(&serde_json::to_vec(&manifest).unwrap())
        .unwrap();
    let mut session = Session::enabled(registration.clone(), SCOPE);
    let mut host = Host {
        index: &index,
        registration: &registration,
        instance: 1,
        session: &mut session,
        scope: SCOPE,
        access: plan().access(),
        source: None,
    };
    test(&mut host, &mut Checkpoint::default());
}

fn invoke(host: &mut Host<'_>, access: Access) -> Invocation {
    let later = Instant::now() + Duration::from_secs(60);
    host.access = access;
    if host.session.bind(host.index, access).is_err() {
        host.session
            .grant(host.index, Requester::User, access, later)
            .unwrap();
    }
    let binding = host.session.bind(host.index, access).unwrap();
    Invocation::begin(host, &binding, later).unwrap()
}

/// Store the actual serialized checkpoint and enforce the profile writer's
/// revision contract. Lose one acknowledgement *after* the bytes commit.
#[derive(Default)]
struct Checkpoint {
    entry: Option<(u64, Vec<u8>)>,
    lose_reply: bool,
}

impl Journal for Checkpoint {
    fn load(&self, profile: u64, id: u64) -> Result<Option<(u64, Vec<u8>)>, Error> {
        assert_eq!((profile, id), (5, 41));
        Ok(self.entry.clone())
    }

    fn commit(
        &mut self,
        profile: u64,
        id: u64,
        expected: Option<u64>,
        bytes: &[u8],
    ) -> Result<u64, Error> {
        if self.load(profile, id)?.map(|row| row.0) != expected {
            return Err(Error::Changed);
        }
        let revision = expected.unwrap_or_default() + 1;
        self.entry = Some((revision, bytes.to_vec()));
        if std::mem::take(&mut self.lose_reply) {
            return Err(Error::Unknown);
        }
        Ok(revision)
    }
}

fn pulses(second: u16) -> Vec<i16> {
    let mut pcm = vec![0; 16_000];
    for ms in (250..750).step_by(50) {
        pcm[16 * ms] = 1000 + second as i16;
        pcm[16 * ms + 1] = -pcm[16 * ms];
    }
    pcm
}

fn read_pulses(pcm: &[i16]) -> Result<Vec<TimedTextSegment>, ErrorCode> {
    let marks: Vec<_> = pcm
        .as_chunks::<800>()
        .0
        .iter()
        .enumerate()
        .filter(|(_, frame)| frame[0] != 0 && frame[1] == -frame[0])
        .collect();
    let (start, first) = *marks.first().ok_or(ErrorCode::InvalidArgument)?;
    let tag = first[0] - 1000;
    if !(0..6).contains(&tag)
        || marks
            .iter()
            .enumerate()
            .any(|(i, (pos, frame))| *pos != start + i || frame[0] != first[0])
    {
        return Err(ErrorCode::InvalidArgument);
    }
    Ok(vec![TimedTextSegment {
        segment_id: format!("cue.{tag}"),
        text: format!("TAG-{tag}"),
        start_ms: WireU64(start as u64 * 50),
        end_ms: WireU64((start + marks.len()) as u64 * 50),
        translation: None,
    }])
}

fn process(
    job: &mut LocalTranscription,
    host: &Host<'_>,
    input: LocalPlan<'_>,
    second: u16,
) -> ProcessedBlock {
    let start = 1500 + i64::from(second) * 1000;
    let pcm = pulses(second);
    job.process(
        host,
        input,
        AudioBlock::Samples {
            pts: start..start + 1000,
            mono_16khz: &pcm,
        },
        read_pulses,
    )
    .unwrap()
}

fn export(host: &mut Host<'_>) -> Invocation {
    invoke(
        host,
        Access::local(Capability::MediaEnhance, Requester::User, 54, 7),
    )
}

#[test]
fn rejected_track_or_interval_must_not_displace_a_valid_pending_block() {
    exercise(|host, journal| {
        let input = plan();
        let event = invoke(host, input.access());
        let mut job = LocalTranscription::create(host, event, input, journal).unwrap();
        let pending = process(&mut job, host, input, 0);
        let mut obsolete = input;
        obsolete.track.revision.0 += 1;
        let before = journal.entry.clone();
        for (plan, pts, expected) in [
            (obsolete, 1500..2500, ErrorCode::StaleHandle),
            (input, 2500..3500, ErrorCode::RangeInvalid),
        ] {
            assert!(matches!(
                job.process(host, plan, AudioBlock::Gap(pts), |_| unreachable!()),
                Err(error) if error == expected
            ));
            assert_eq!((job.next_pts(), &journal.entry), (1500, &before));
        }
        assert_eq!(job.confirm(host, input, pending, journal), Ok(()));
        assert_eq!(job.next_pts(), 2500);
    });
}

#[test]
fn original_track_resumes_across_seeks_track_switches_and_a_lost_commit_receipt() {
    exercise(|host, journal| {
        let mut input = plan();
        let event = invoke(host, input.access());
        let mut job = LocalTranscription::create(host, event, input, journal).unwrap();
        let old = process(&mut job, host, input, 0);
        let active = process(&mut job, host, input, 0);
        let mut player = iris_core::Session::default();
        let id = player.begin().unwrap();
        for (ordinal, speed, ms) in [(1, 100, 300), (2, 150, 5400), (1, 125, 1400)] {
            let selected = iris_core::AudioTrack {
                ordinal,
                count: 2,
                revision: 71,
            };
            assert!(player.observe(
                id,
                iris_core::State {
                    position: Duration::from_millis(ms),
                    speed_percent: speed,
                    duration: Some(Duration::from_secs(6)),
                    audio: Some(selected),
                    ..Default::default()
                }
            ));
            assert_eq!(player.state().audio, Some(selected));
            assert_eq!(job.next_pts(), 1500);
        }
        assert_eq!(
            job.confirm(host, input, old, journal),
            Err(ErrorCode::StaleHandle)
        );
        input.track.scene.generation.seek = Id(12);
        job.confirm(host, input, active, journal).unwrap();
        assert_eq!(job.next_pts(), 2500);
        assert!(matches!(
            job.transcript(host, input),
            Err(ErrorCode::BadState)
        ));
        let pending = process(&mut job, host, input, 1);
        let alternate = Track {
            name: "audio.other",
            revision: Id(72),
            ..input.track
        };
        assert_eq!(
            job.confirm(
                host,
                LocalPlan {
                    track: alternate,
                    ..input
                },
                pending,
                journal
            ),
            Err(ErrorCode::StaleHandle)
        );
        assert_eq!(job.next_pts(), 2500);
        let pending = process(&mut job, host, input, 1);
        journal.lose_reply = true;
        assert_eq!(
            job.confirm(host, input, pending, journal),
            Err(ErrorCode::IoError)
        );
        assert_eq!(job.next_pts(), 2500);
        let pcm = pulses(1);
        assert!(matches!(
            job.process(
                host,
                input,
                AudioBlock::Samples {
                    pts: 2500..3500,
                    mono_16khz: &pcm
                },
                |_| panic!("uncertain commit must be reloaded first")
            ),
            Err(ErrorCode::BadState)
        ));
        drop(job);

        // Reopen in a different window/load with a freshly resolved track.
        host.scope = Scope::normal(5, 18, 21, 55);
        *host.session = Session::enabled(host.registration.clone(), host.scope);
        host.instance = 2;
        input.track.scene.generation = Generation {
            media: Id(55),
            context: Id(19),
            seek: Id(1),
        };
        input.track.revision = Id(9);
        let event = invoke(host, input.access());
        let mut job = LocalTranscription::resume(host, event, input, journal).unwrap();
        assert_eq!(job.next_pts(), 3500);
        let pcm = pulses(3);
        assert!(matches!(
            job.process(
                host,
                input,
                AudioBlock::Samples {
                    pts: 4500..5500,
                    mono_16khz: &pcm,
                },
                |_| panic!("unconfirmed gap")
            ),
            Err(ErrorCode::RangeInvalid)
        ));
        let gap = job
            .process(host, input, AudioBlock::Gap(3500..4500), |_| {
                panic!("no PCM in a gap")
            })
            .unwrap();
        job.confirm(host, input, gap, journal).unwrap();
        for second in [3, 4, 5] {
            let pending = process(&mut job, host, input, second);
            job.confirm(host, input, pending, journal).unwrap();
        }
        let transcript = job.transcript(host, input).unwrap();
        let mut player = iris_core::Session::default();
        let id = player.begin().unwrap();
        for (speed, ms, expected) in [
            (150, 5400, Some("TAG-5")),
            (100, 2350, None),
            (125, 1400, Some("TAG-1")),
            (200, 1750, None),
        ] {
            assert!(player.observe(
                id,
                iris_core::State {
                    position: Duration::from_millis(ms),
                    speed_percent: speed,
                    duration: Some(Duration::from_secs(6)),
                    ..Default::default()
                }
            ));
            input.track.scene.generation.seek.0 += 1;
            let now = player.state().position.as_millis() as u64;
            let rows = transcript.follow(host, input.track, now).unwrap();
            assert_eq!(rows.first().map(|row| row.text.as_str()), expected);
            assert_eq!(job.next_pts(), 7500);
        }
        assert!(transcript.follow(host, alternate, 1400).is_err());
        let grant = export(host);
        let mut srt = transcript
            .subrip(host, grant, input.track, Vec::new())
            .unwrap();
        assert!(!srt.advance(host, input.track).unwrap());
        assert!(srt.advance(host, input.track).unwrap());
        let bytes = srt.finish(host, input.track).unwrap();
        let expected = "1\n00:00:00,250 --> 00:00:00,750\nTAG-0\n\n2\n00:00:01,250 --> 00:00:01,750\nTAG-1\n\n3\n00:00:03,250 --> 00:00:03,750\nTAG-3\n\n4\n00:00:04,250 --> 00:00:04,750\nTAG-4\n\n5\n00:00:05,250 --> 00:00:05,750\nTAG-5\n\n";
        assert_eq!(bytes, expected.as_bytes());
    });
}

#[test]
fn a_changed_input_model_or_mapping_cannot_resume_or_rewrite_the_saved_prefix() {
    exercise(|host, journal| {
        let input = plan();
        let grant = invoke(host, input.access());
        let mut job = LocalTranscription::create(host, grant, input, journal).unwrap();
        let reply = process(&mut job, host, input, 0);
        job.confirm(host, input, reply, journal).unwrap();
        let saved = journal.entry.clone();
        let mut different = input.resource;
        different.representation += 1;
        for changed in [
            LocalPlan {
                resource: different,
                ..input
            },
            LocalPlan {
                recognizer_sha256: [17; 32],
                ..input
            },
            LocalPlan {
                audio_sha256: [16; 32],
                ..input
            },
            LocalPlan {
                clock: SourceClock {
                    zero_pts: 1000,
                    ..input.clock
                },
                ..input
            },
        ] {
            let pending = process(&mut job, host, input, 1);
            assert_eq!(
                job.confirm(host, changed, pending, journal),
                Err(ErrorCode::StaleHandle)
            );
            let grant = invoke(host, changed.access());
            assert!(matches!(
                LocalTranscription::resume(host, grant, changed, journal),
                Err(ErrorCode::StaleHandle)
            ));
        }
        let pending = process(&mut job, host, input, 1);
        host.session.revoke(Capability::TranscribeAudio);
        assert!(job.confirm(host, input, pending, journal).is_err());
        assert_eq!(journal.entry, saved);
        let bytes = &mut journal.entry.as_mut().unwrap().1;
        let mut malformed: serde_json::Value = serde_json::from_slice(bytes).unwrap();
        malformed["blocks"][0]["end"] = 2600.into();
        *bytes = serde_json::to_vec(&malformed).unwrap();
        let grant = invoke(host, input.access());
        assert!(matches!(
            LocalTranscription::resume(host, grant, input, journal),
            Err(ErrorCode::RangeInvalid)
        ));
    });
}

#[test]
fn a_restored_task_fences_a_suspended_writer_before_the_next_segment() {
    exercise(|host, journal| {
        let input = plan();
        let event = invoke(host, input.access());
        let mut old = LocalTranscription::create(host, event, input, journal).unwrap();
        old.verify_checkpoint(host, input, journal).unwrap();
        let late = process(&mut old, host, input, 0);
        let event = invoke(host, input.access());
        let mut restored = LocalTranscription::resume(host, event, input, journal).unwrap();
        assert_eq!(
            old.verify_checkpoint(host, input, journal),
            Err(ErrorCode::StaleHandle)
        );
        restored.verify_checkpoint(host, input, journal).unwrap();
        let saved = journal.entry.clone();
        assert_eq!(
            old.confirm(host, input, late, journal),
            Err(ErrorCode::StaleHandle)
        );
        assert_eq!(journal.entry, saved);
        let fresh = process(&mut restored, host, input, 0);
        restored.confirm(host, input, fresh, journal).unwrap();
        assert_eq!(restored.next_pts(), 2500);
    });
}

#[test]
fn no_implicit_outbound_channel_unknown_note_replay_or_partial_publication() {
    exercise(|host, _| {
        let input = plan();
        let event = invoke(host, input.access());
        let transcript =
            Transcript::local(host, event, input.track, read_pulses(&pulses(0)).unwrap()).unwrap();
        let translate =
            Access::local(Capability::SubtitleTranslate, Requester::User, 41, 3).to_recipient(8, 5);
        assert_eq!(
            host.session.grant(
                host.index,
                Requester::User,
                translate,
                Instant::now() + Duration::from_secs(60)
            ),
            Err(ErrorCode::Denied)
        );
        let event = invoke(host, input.access());
        let mut attempts = 0;
        let quote = Quote {
            target: AppendTarget {
                profile: ProfileId(5),
                session: 18,
                note: [1; 16],
                draft: None,
                caret: None,
                revision: 8,
                media: Some(input.track.scene.key),
            },
            segment: "cue.0",
            digest: &"a".repeat(64),
        };
        let outcome = transcript.quote(host, event, input.track, quote, |_, addition| {
            attempts += 1;
            assert!(matches!(addition, Addition::Excerpt { at, .. } if at.position_ms == 250));
            DeliveryOutcome::Unknown
        });
        assert_eq!(outcome, Ok(DeliveryOutcome::Unknown));
        let wrong = invoke(host, input.access());
        assert!(matches!(
            transcript.subrip(host, wrong, input.track, Vec::new()),
            Err(ErrorCode::Denied)
        ));
        let grant = export(host);
        let mut writer = transcript
            .subrip(host, grant, input.track, Vec::new())
            .unwrap();
        assert!(!writer.advance(host, input.track).unwrap());
        host.session.revoke(Capability::MediaEnhance);
        assert_eq!(writer.advance(host, input.track), Err(ErrorCode::Denied));
        assert!(writer.finish(host, input.track).is_err());
        assert_eq!(attempts, 1);
    });
}
