//! Offline tests for the pinned public SDK. No player or guest is started.
#[path = "0.0.9/bindings.rs"]
mod bindings;

use iris_plugin_sdk::{
    api::{
        PLUGIN_API_VERSION, PROTOCOL_VERSION,
        v2::{ABI_VERSION, Capability, HostCommand, HostEvent, Id, Manifest},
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
