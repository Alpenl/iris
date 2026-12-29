//! Local fixtures only. Exercise the desktop writer across clean shutdown
//! and reopening. JSON is a test capture, not a public service protocol.
use super::*;
use crate::{
    profile::{Location, ProfileWorker},
    startup::{Scope, parse_with_profile},
};
use futures::executor::block_on;
use iris_app::diagnostics::Preview;
use iris_base::bounded_json;
use iris_data::{
    Profile, ProfileMode,
    config::{Config, Preferences},
    db::Database,
    import,
};
use serde_json::{Value, json};
use std::{collections::BTreeMap, ffi::OsString, fs, path::Path};

const LIMIT: usize = 1024;

fn capture(report: Report<'_>) -> Vec<u8> {
    // Destructure every field. Extra identifiers and new metrics must not
    // silently disappear in an adapter that only projects expected fields.
    let body = match report {
        Report::Usage {
            version,
            platform,
            counts,
        } => {
            let mut metrics = BTreeMap::new();
            for (key, count) in counts {
                let name = match key {
                    Metric::Open => "open",
                    Metric::PlayPause => "play_pause",
                    Metric::Seek => "seek",
                    Metric::SwitchAudio => "switch_audio",
                    Metric::FirstFrameUnderOneSecond => "under_1s",
                    Metric::FirstFrameOneToThreeSeconds => "1s_to_3s",
                    Metric::FirstFrameAtLeastThreeSeconds => "at_least_3s",
                };
                assert!(metrics.insert(name, *count).is_none());
            }
            json!({"version": version, "platform": platform, "counts": metrics})
        }
        Report::Errors { counts } => {
            let errors: Vec<_> = counts.iter().map(|(fault, count)| {
                json!({"category": fault.category(), "code": fault.code(), "count": count})
            }).collect();
            json!({"errors": errors})
        }
    };
    bounded_json::encode(&body, LIMIT).unwrap()
}

// A separate oracle for each recipient. Compare complete decoded values
// rather than searching for a short list of forbidden strings.
fn receive(channel: Channel, body: &[u8]) -> bool {
    let expected = match channel {
        Usage => json!({
            "version": env!("CARGO_PKG_VERSION"), "platform": std::env::consts::OS,
            "counts": {
                "open": 1, "play_pause": 1, "seek": 1, "switch_audio": 1,
                "under_1s": 2, "1s_to_3s": 2, "at_least_3s": 2
            }
        }),
        Errors => json!({"errors": [
            {"category":"player","code":"open","count":1},
            {"category":"image","code":"image_limit","count":1},
            {"category":"player","code":"decoder","count":1},
            {"category":"player","code":"audio","count":1},
            {"category":"video","code":"render","count":1},
            {"category":"video","code":"surface","count":2},
            {"category":"player","code":"worker","count":1}
        ]}),
    };
    bounded_json::decode::<Value>(body, LIMIT).is_ok_and(|value| value == expected)
}

fn deliver(d: &mut Diagnostics, choices: [bool; 2]) {
    let mut outbound = Vec::new();
    let mut pending = Vec::new();
    for (channel, enabled) in CHANNELS.into_iter().zip(choices) {
        let ticket = d.preview(channel, |report| pending.push((channel, capture(report))));
        assert_eq!(ticket.is_some(), enabled);
        if let Some(ticket) = ticket {
            let duplicate = d.preview(channel, |_| {}).unwrap();
            let delivered = d.publish(ticket, |report| {
                let bytes = capture(report);
                let accepted = receive(channel, &bytes);
                outbound.push((channel, bytes));
                accepted
            });
            assert_eq!(delivered, Some(true));
            assert!(
                d.publish(duplicate, |_| panic!("duplicate delivery"))
                    .is_none()
            );
        }
    }
    assert_eq!(
        pending.len(),
        choices.into_iter().filter(|enabled| *enabled).count()
    );
    assert_eq!(outbound, pending);
    no_pending(d);
}

#[test]
fn receiver_rejects_payload_substitution_and_extra_or_duplicated_fields() {
    let mut d = window(Mode::Normal, [true; 2]);
    events(&mut d);
    for (channel, other) in [(Usage, Errors), (Errors, Usage)] {
        let ticket = d.preview(channel, |_| {}).unwrap();
        let bytes = d.publish(ticket, capture).unwrap();
        assert!(receive(channel, &bytes));
        assert!(!receive(other, &bytes));
        let mut changed: Value = bounded_json::decode(&bytes, LIMIT).unwrap();
        changed["device"] = json!("fixture");
        assert!(!receive(
            channel,
            &bounded_json::encode(&changed, LIMIT).unwrap()
        ));
        let duplicate = match channel {
            Usage => br#"{"counts":{},"#.as_slice(),
            Errors => br#"{"errors":[],"#.as_slice(),
        };
        assert!(!receive(channel, &[duplicate, &bytes[1..]].concat()));
    }
}

fn exercise(launch: &Scope, choices: [bool; 2]) -> Vec<Preview> {
    let mut d = window(launch.mode, choices);
    events(&mut d);
    for mode in [Mode::Private, Mode::Safe] {
        let scope = Scope::acquire(mode).unwrap();
        let directory = scope.temporary_root();
        assert!(scope.profile_parent().is_none());
        let mut restricted = window(scope.mode, choices);
        events(&mut restricted);
        deliver(&mut restricted, [false; 2]);
        restricted.close();
        scope.finish().unwrap();
        assert!(!directory.try_exists().unwrap());
    }
    deliver(&mut d, choices);

    // Revoke while a batch awaits handoff. Keep the other side's exact
    // preview live, then ensure the disabled interval cannot be recovered.
    for (index, channel) in CHANNELS.into_iter().enumerate() {
        if !choices[index] {
            continue;
        }
        events(&mut d);
        let stale = d.preview(channel, |_| {}).unwrap();
        let other = CHANNELS[1 - index];
        let retained = d.preview(other, |_| {});
        assert_eq!(retained.is_some(), choices[1 - index]);
        d.set_consent(channel, false);
        assert!(d.preview(channel, |_| panic!()).is_none());
        if let Some(ticket) = retained {
            let bytes = d.publish(ticket, capture).unwrap();
            assert!(receive(other, &bytes));
        }
        match channel {
            Usage => d.record_usage(Metric::Seek),
            Errors => d.record_error(Fault::Audio),
        }
        d.set_consent(channel, true);
        no_pending(&d);
        events(&mut d);
        assert!(d.publish(stale, |_| panic!("revoked batch")).is_none());
        deliver(&mut d, choices);
    }
    events(&mut d);
    let tickets = CHANNELS
        .into_iter()
        .filter_map(|ch| d.preview(ch, |_| {}))
        .collect();
    let (_, local) = inspect(Mode::Normal, &d, |_| {});
    d.close();
    assert!(!local.unwrap().live());
    assert_eq!(services(Mode::Normal, &d), [Unavailable; 2]);
    no_pending(&d);
    tickets
}

fn reopen(parent: &Path, id: u64, expected: &Preferences) -> (Scope, ProfileWorker) {
    let args = [
        OsString::from("--profile-dir"),
        parent.as_os_str().to_owned(),
    ];
    let (launch, selection) = parse_with_profile(args.into_iter()).unwrap();
    let scope = Scope::acquire(launch.mode)
        .unwrap()
        .select(selection, &launch.paths)
        .unwrap();
    assert_eq!(scope.profile_parent().as_deref(), Some(parent));
    let location = Location::Reopen {
        parent: scope.profile_parent().unwrap(),
        portable: false,
        expected: Some(id),
        inspect: false,
    };
    let (worker, loaded) = block_on(ProfileWorker::start_with(
        location,
        ProfileMode::Normal,
        |_, config| (config.map(|c| c.preferences().clone()), None),
    ))
    .unwrap();
    assert_eq!(loaded.as_ref(), Some(expected));
    assert!(worker.client().persistent());
    assert_eq!(worker.client().profile_id(), id);
    (scope, worker)
}

// Closed, synthetic profiles only. Comparing names alone would miss an
// accidental queue or identity written into an existing file.
fn snapshot(root: &Path) -> BTreeMap<OsString, Vec<u8>> {
    fs::read_dir(root)
        .unwrap()
        .map(|item| {
            let entry = item.unwrap();
            assert!(entry.file_type().unwrap().is_file());
            (entry.file_name(), fs::read(entry.path()).unwrap())
        })
        .collect()
}

#[test]
fn fresh_and_imported_profiles_never_replay_old_consent_counts_or_tickets() {
    for source in std::iter::once(None).chain(CHOICES.map(Some)) {
        let room = tempfile::tempdir().unwrap();
        let parent = room.path().canonicalize().unwrap();
        let profile = Profile::create(&parent, ProfileMode::Normal, false).unwrap();
        Database::open(&profile).unwrap();
        let root = profile.root().unwrap().to_owned();
        let id = profile.id();
        let mut expected = Preferences::default();
        if let Some([usage, errors]) = source {
            let old = parent.join("legacy");
            fs::create_dir(&old).unwrap();
            for lock in [".iris-instance.lock", ".iris-profile-restore.lock"] {
                fs::write(old.join(lock), []).unwrap();
            }
            let settings = format!(
                "seek_step=7\ntelemetry_enabled={usage}\ntelemetry_errors={errors}\n\
                 privacy_mode=true\naccount_token=test-only\nplugin_identity=fixture\n"
            );
            fs::write(old.join("settings.conf"), settings).unwrap();
            fs::write(old.join("telemetry.json"), br#"{"fixture":"test-only"}"#).unwrap();
            let baseline = snapshot(&old);
            let mut plan = import::preview(&old, &profile).unwrap();
            assert_eq!(plan.status(), import::Status::Ready);
            assert_eq!(plan.omitted(), 5);
            assert_eq!(plan.confirm(&profile), Ok(import::Outcome::Imported));
            assert!(snapshot(&old) == baseline);
            expected.seek_step = 7.;
        }
        let config = Config::open(&profile).unwrap();
        assert_eq!(config.preferences(), &expected);
        if source.is_some() {
            config.backup().unwrap();
        }
        drop(config);
        drop(profile);
        assert!(!root.join("telemetry.json").try_exists().unwrap());
        for path in [
            root.join("settings.toml"),
            root.join("preferences.backup.json"),
        ] {
            assert_eq!(path.try_exists().unwrap(), source.is_some());
            if source.is_none() {
                continue;
            }
            let text = fs::read_to_string(path).unwrap();
            for denied in [
                "telemetry",
                "privacy_mode",
                "account_token",
                "plugin_identity",
                "fixture",
                "test-only",
            ] {
                assert!(!text.contains(denied));
            }
        }
        let original = snapshot(&root);
        let (launch, writer) = reopen(&parent, id, &expected);
        let first_session = writer.client().session_id();
        let stale: Vec<_> = CHOICES
            .into_iter()
            .flat_map(|choice| exercise(&launch, choice))
            .collect();
        assert_eq!(stale.len(), 4);
        writer.shutdown().unwrap();
        launch.finish().unwrap();
        assert!(snapshot(&root) == original);

        let (launch, restarted) = reopen(&parent, id, &expected);
        assert_ne!(first_session, restarted.client().session_id());
        let mut fresh = window(launch.mode, [true; 2]);
        events(&mut fresh);
        for ticket in stale {
            assert!(
                fresh
                    .publish(ticket, |_| panic!("prior process batch"))
                    .is_none()
            );
        }
        deliver(&mut fresh, [true; 2]);
        fresh.close();
        restarted.shutdown().unwrap();
        launch.finish().unwrap();
        assert!(snapshot(&root) == original);
    }
}
