//! Offline tests for the pinned public SDK. No player or guest is started.
#[path = "0.0.9/bindings.rs"]
mod bindings;
#[path = "0.0.10/bindings.rs"]
mod viewer;

use iris_plugin_sdk::{
    api::{
        PLUGIN_API_VERSION, PROTOCOL_VERSION,
        v2::{ABI_VERSION, Capability, ErrorCode, HostCommand, HostEvent, Id, Manifest, WireU64},
    },
    client::Init,
    is_unknown_event,
    ops::PendingOps,
    serde_json::{self, Value, json},
    testing::MockHost,
    window::WindowMap,
};
use std::collections::BTreeSet;

type Event = HostEvent<Value>;

#[test]
fn published_commands_keep_their_units_and_require_a_playback_grant() {
    let samples: Value = serde_json::from_str(include_str!("0.0.9/commands.json")).unwrap();
    let commands = [
        bindings::seek_absolute(120.0),
        bindings::seek_relative(-5.0),
        bindings::seek_percent(50.0),
    ];
    assert_eq!(serde_json::to_value(&commands).unwrap(), samples);
    for command in commands {
        assert!(!command.authorized(&BTreeSet::new()));
        assert!(!command.authorized(&BTreeSet::from([Capability::ReadState])));
        assert!(command.authorized(&BTreeSet::from([Capability::ControlPlayback])));
    }
}

#[test]
fn request_acceptance_does_not_supply_a_settled_position_or_change_another_window() {
    let event: Event = serde_json::from_str(include_str!("0.0.9/settled.json")).unwrap();
    let HostEvent::Window {
        window,
        generation,
        body,
    } = event
    else {
        panic!()
    };
    let HostEvent::Seeked {
        generation: acknowledged,
        position,
    } = *body
    else {
        panic!()
    };
    assert_eq!(acknowledged, generation);
    assert_eq!(window, Id(2));
    assert_eq!(generation.seek, Id(9));
    assert_eq!(position, 119.75);
    let mut windows = WindowMap::<f64>::new();
    windows
        .route(Id(1), generation, |_, _, _| panic!(), |p| *p = 7.0)
        .unwrap();
    windows
        .route(window, generation, |_, _, _| panic!(), |p| *p = position)
        .unwrap();
    assert_eq!(windows.get(&Id(1)), Some(&7.0));
    assert_eq!(windows.get(&Id(2)), Some(&119.75));
}

#[test]
fn a_cancelled_operation_closes_once_and_a_revoked_handle_is_never_closed_again() {
    let mut host = MockHost::default();
    let mut pending = PendingOps::new();
    pending.track(Id(10), "active").unwrap();
    pending.track(Id(11), "revoked").unwrap();
    assert_eq!(pending.cancel(&mut host, Id(10)), Some("active"));
    assert_eq!(pending.cancel(&mut host, Id(10)), None);
    assert_eq!(pending.take(Id(10)), None);
    assert_eq!(pending.clear_revoked(), vec!["revoked"]);
    assert_eq!(pending.take(Id(11)), None);
    assert_eq!(host.closed, vec![Id(10)]);
}

#[test]
fn unknown_events_fall_back_but_required_grants_and_unknown_commands_are_rejected() {
    let event: Event = serde_json::from_str(include_str!("0.0.9/optional.json")).unwrap();
    assert!(is_unknown_event(&event));
    let mut init = Init {
        protocol: PROTOCOL_VERSION,
        abi: ABI_VERSION,
        api_version: PLUGIN_API_VERSION.into(),
        ..Init::default()
    };
    assert!(!init.supports("0.1.0", Capability::ReadState));
    init.capabilities.insert(Capability::ReadState);
    assert!(init.supports("0.1.0", Capability::ReadState));
    assert!(init.supports("0.0.10", Capability::ReadState));
    assert!(!init.supports("0.0.11", Capability::ReadState));
    init.api_version = "0.0.9".into();
    assert!(!init.supports("0.0.10", Capability::ReadState));
    assert!(!init.supports("0.1.0", Capability::ControlPlayback));
    init.api_version = "0.0.3".into();
    assert!(!init.supports("0.1.0", Capability::ReadState));

    for name in ["unknown_required", "internal_debug", "experimental_preview"] {
        assert!(serde_json::from_value::<Capability>(json!(name)).is_err());
        assert!(serde_json::from_value::<HostCommand>(json!({"command":name})).is_err());
    }
}

#[test]
fn historical_and_current_manifests_keep_their_own_minimums() {
    for (source, minimum) in [
        (include_str!("0.0.3/plugin.json"), "0.0.3"),
        (include_str!("0.0.9/plugin.json"), "0.0.9"),
    ] {
        let manifest: Manifest = serde_json::from_str(source).unwrap();
        manifest.validate_extended().unwrap();
        assert_eq!(manifest.api_version.as_deref(), Some(minimum));
        assert!(!manifest.supports_viewer());
        assert!(
            !manifest
                .permissions
                .contains(&Capability::ReadSelectedResource)
        );
        assert!(
            serde_json::to_value(&manifest)
                .unwrap()
                .get("viewer")
                .is_none()
        );
        assert!(
            manifest
                .check_api_compatibility(PLUGIN_API_VERSION)
                .is_compatible()
        );
        assert!(
            manifest
                .subscribe_events
                .iter()
                .any(|event| event == "seeked")
        );
        assert!(manifest.permissions.contains(&Capability::ControlPlayback));
    }
}

#[test]
fn historical_releases_follow_the_wire_sequence_and_keep_their_minimums() {
    use iris_plugin_sdk::check_api_compatibility;
    let accepts =
        |minimum: &str, host: &str| check_api_compatibility(Some(minimum), host).is_compatible();
    assert_eq!(
        (PLUGIN_API_VERSION, PROTOCOL_VERSION, ABI_VERSION),
        ("0.0.10", 2, 2)
    );
    for patch in 0..=8 {
        assert!(accepts(&format!("0.1.{patch}"), PLUGIN_API_VERSION));
    }
    for patch in 4..=8 {
        assert!(!accepts(&format!("0.0.{patch}"), PLUGIN_API_VERSION));
    }
    for minimum in ["0.0.2", "0.1.9", "0.0.11", "0.0.010"] {
        assert!(!accepts(minimum, PLUGIN_API_VERSION));
    }
    assert!(!accepts("0.0.9", "0.1.8"));
    let manifest: Manifest = serde_json::from_str(include_str!("0.0.10/plugin.json")).unwrap();
    manifest.validate_extended().unwrap();
    assert!(manifest.supports_viewer());
    assert_eq!(manifest.api_version.as_deref(), Some(PLUGIN_API_VERSION));
    assert!(
        manifest
            .check_api_compatibility(PLUGIN_API_VERSION)
            .is_compatible()
    );
    for host in ["0.0.3", "0.1.8", "0.0.9"] {
        assert!(!manifest.check_api_compatibility(host).is_compatible());
        let mut downgraded = manifest.clone();
        downgraded.api_version = Some(host.into());
        assert!(downgraded.validate_extended().is_err());
    }
    let spec: &viewer::ViewerSpec = manifest.viewer.as_ref().unwrap();
    assert!(spec.matches(None, b"first\nsecond"));
    assert!(!spec.matches(Some("other"), b"wrong\nsecond"));
}

fn check_viewer_reply(commands: &[HostCommand], sample: &str) {
    let [command] = commands else {
        panic!("expected one viewer response")
    };
    let expected: Value = serde_json::from_str(sample).unwrap();
    assert_eq!(serde_json::to_value(command).unwrap(), expected);
    assert!(!command.authorized(&BTreeSet::new()));
    assert!(!command.authorized(&BTreeSet::from([
        Capability::ReadState,
        Capability::ControlPlayback
    ])));
    assert!(command.authorized(&BTreeSet::from([Capability::ReadSelectedResource])));
}

#[test]
fn viewer_reads_and_displays_only_the_current_block() {
    let mut host = MockHost::default();
    let mut event: Event = serde_json::from_str(include_str!("0.0.10/viewer_input.json")).unwrap();
    host.insert_blob(Id(21), b"first\nsecond".to_vec());
    let first = viewer::dispatch(
        &mut host,
        event.clone(),
        |input: &viewer::ViewerInput, bytes| {
            assert_eq!(bytes, b"first\nsecond");
            assert_eq!(input.offset, WireU64(0));
            assert_eq!(input.locator.as_deref(), Some("line-2"));
            Ok(viewer::ViewerResult::Read {
                offset: WireU64(6),
                len: 6,
            })
        },
    )
    .unwrap();
    check_viewer_reply(&first, include_str!("0.0.10/viewer_read.json"));
    assert!(host.blobs.is_empty());
    let HostEvent::Window { body, .. } = &mut event else {
        panic!()
    };
    let HostEvent::ViewerInput { input } = body.as_mut() else {
        panic!()
    };
    input.request_id = Id(12);
    input.blob = Id(22);
    input.offset = WireU64(6);
    input.len = 6;
    host.insert_blob(Id(22), b"second".to_vec());
    let second = viewer::dispatch(&mut host, event, |input, bytes| {
        assert_eq!(bytes, b"second");
        Ok(viewer::ViewerResult::Display {
            title: "Two lines".into(),
            text: String::from_utf8(bytes.to_vec()).unwrap(),
            locator: input.locator.clone().unwrap(),
            previous: Some("line-1".into()),
            next: None,
        })
    })
    .unwrap();
    check_viewer_reply(&second, include_str!("0.0.10/viewer_display.json"));
    assert_eq!(host.taken_blobs, [Id(21), Id(22)]);
    assert!(host.blobs.is_empty() && host.tasks.is_empty());
}

#[test]
fn viewer_rejects_unscoped_input_and_out_of_bounds_or_replayed_blocks() {
    let mut host = MockHost::default();
    let event: Event = serde_json::from_str(include_str!("0.0.10/viewer_input.json")).unwrap();
    let HostEvent::Window { body, .. } = event.clone() else {
        panic!()
    };
    host.insert_blob(Id(21), b"first\nsecond".to_vec());
    let outside = viewer::dispatch(&mut host, *body, |_, _| panic!());
    assert_eq!(outside.unwrap_err(), ErrorCode::OutOfWindow);
    assert!(host.taken_blobs.is_empty());
    let range = viewer::dispatch(&mut host, event.clone(), |_, _| {
        Ok(viewer::ViewerResult::Read {
            offset: WireU64(11),
            len: 2,
        })
    });
    assert_eq!(range.unwrap_err(), ErrorCode::InvalidArgument);
    let stale = viewer::dispatch(&mut host, event, |_, _| panic!());
    assert_eq!(stale.unwrap_err(), ErrorCode::StaleHandle);
}
