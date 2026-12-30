//! Expanded SDK contract & behavioral compatibility suite (M3-1c, M3-3a).
//! Covers optional vs required capability handling, unchanged-signature
//! behavioral regressions, and deprecation/migration compatibility floors.
use iris_plugin_sdk::{
    api::{
        PLUGIN_API_VERSION, PROTOCOL_VERSION,
        v2::{ABI_VERSION, Capability, Generation, HostCommand, HostEvent, Id, Manifest},
    },
    check_api_compatibility,
    client::Init,
    is_unknown_event,
    ops::PendingOps,
    serde_json::{self, Value, json},
    testing::{MockHost, scoped_event},
    ui::playback,
    window::WindowMap,
};
use std::collections::BTreeSet;

#[test]
fn optional_capabilities_and_future_events_tolerate_absence_while_required_rejects() {
    let mut init = Init {
        protocol: PROTOCOL_VERSION,
        abi: ABI_VERSION,
        api_version: PLUGIN_API_VERSION.into(),
        capabilities: BTreeSet::from([Capability::ReadState]),
        ..Init::default()
    };
    assert!(init.supports("0.0.3", Capability::ReadState));
    assert!(init.supports("0.1.0", Capability::ReadState));
    assert!(init.supports("0.0.9", Capability::ReadState));
    assert!(init.supports("0.0.10", Capability::ReadState));
    assert!(!init.supports("0.0.10", Capability::ReadSelectedResource));
    assert!(!init.supports("0.0.11", Capability::ReadState));

    init.capabilities.insert(Capability::ReadSelectedResource);
    assert!(init.supports("0.0.10", Capability::ReadSelectedResource));
    init.api_version = "0.0.9".into();
    assert!(!init.supports("0.0.10", Capability::ReadSelectedResource));

    // Unknown optional events are tolerated both at top-level and window-scoped.
    let top_level: HostEvent<Value> =
        serde_json::from_value(json!({"event": "future_optional_notice", "extra": 1})).unwrap();
    assert!(matches!(top_level, HostEvent::Unknown));
    assert!(is_unknown_event(&top_level));

    let scoped: HostEvent<Value> = serde_json::from_value(json!({
        "event": "window",
        "window": "4",
        "generation": {"media": "1", "seek": "0", "context": "2"},
        "body": {"event": "future_window_hint", "detail": "ignored"}
    }))
    .unwrap();
    assert!(is_unknown_event(&scoped));

    // Unknown required capabilities and unknown commands fail closed.
    for unknown in ["future_required_cap", "fs_write", "net_raw", "shell_exec"] {
        assert!(serde_json::from_value::<Capability>(json!(unknown)).is_err());
        assert!(serde_json::from_value::<HostCommand>(json!({"command": unknown})).is_err());
        let bad_manifest = json!({
            "id": "demo.compat",
            "name": "Compat",
            "version": "0.0.1",
            "api_version": "0.0.9",
            "protocol": 2,
            "abi": 2,
            "entry": null,
            "preset": {"name": "Base"},
            "permissions": [unknown]
        });
        assert!(serde_json::from_value::<Manifest>(bad_manifest).is_err());
    }
}

#[test]
fn unchanged_signature_behavioral_invariants_seek_window_and_cancellation() {
    // 1. Seek unit (seconds/percent) and direction (negative relative seek)
    let abs = playback::seek_absolute(120.0);
    let rel_back = playback::seek_relative(-5.0);
    let pct = playback::seek_percent(50.0);
    assert_eq!(
        serde_json::to_value(&abs).unwrap(),
        json!({"command": "seek_absolute", "seconds": 120.0})
    );
    assert_eq!(
        serde_json::to_value(&rel_back).unwrap(),
        json!({"command": "seek_relative", "seconds": -5.0})
    );
    assert_eq!(
        serde_json::to_value(&pct).unwrap(),
        json!({"command": "seek_percent", "percent": 50.0})
    );
    for cmd in [&abs, &rel_back, &pct] {
        assert!(cmd.authorized(&BTreeSet::from([Capability::ControlPlayback])));
        assert!(!cmd.authorized(&BTreeSet::from([Capability::ReadState])));
        assert!(!cmd.authorized(&BTreeSet::new()));
    }

    // 2. Completion timing & target window identity isolation
    let gen_first = Generation {
        media: Id(3),
        seek: Id(9),
        context: Id(4),
    };
    let settled = scoped_event(
        2,
        gen_first,
        HostEvent::Seeked {
            generation: gen_first,
            position: 119.75,
        },
    );
    let mut windows = WindowMap::<f64>::new();
    windows
        .route(Id(1), gen_first, |_, _, _| panic!(), |pos| *pos = 12.5)
        .unwrap();
    if let HostEvent::Window {
        window,
        generation,
        body,
    } = settled
        && let HostEvent::Seeked {
            generation: inner,
            position,
        } = *body
    {
        assert_eq!(inner, generation);
        windows
            .route(
                window,
                generation,
                |_, _, _| panic!(),
                |pos| *pos = position,
            )
            .unwrap();
    } else {
        panic!("expected settled seek event");
    }
    assert_eq!(windows.get(&Id(1)), Some(&12.5));
    assert_eq!(windows.get(&Id(2)), Some(&119.75));
    windows.remove(Id(2));
    assert_eq!(windows.get(&Id(1)), Some(&12.5));
    assert_eq!(windows.get(&Id(2)), None);

    // 3. Cancel closes live handle exactly once; clear_revoked never closes again.
    let mut host = MockHost::default();
    let mut ops = PendingOps::new();
    ops.track(Id(101), "live").unwrap();
    ops.track(Id(102), "revoked-a").unwrap();
    ops.track(Id(103), "revoked-b").unwrap();
    assert_eq!(ops.cancel(&mut host, Id(101)), Some("live"));
    assert_eq!(ops.cancel(&mut host, Id(101)), None);
    let cleared = ops.clear_revoked();
    assert_eq!(cleared, vec!["revoked-a", "revoked-b"]);
    assert!(ops.clear_revoked().is_empty());
    assert_eq!(host.closed, vec![Id(101)]);
}

#[test]
fn deprecation_and_migration_compatibility_floors_preserve_historical_releases() {
    let compatible =
        |min: &str, host: &str| check_api_compatibility(Some(min), host).is_compatible();
    for legacy in ["0.0.3", "0.1.0", "0.1.3", "0.1.8", "0.0.9", "0.0.10"] {
        assert!(compatible(legacy, PLUGIN_API_VERSION), "{legacy}");
    }
    for rejected in ["0.0.2", "0.0.4", "0.0.8", "0.1.9", "0.0.11", "00.0.10"] {
        assert!(!compatible(rejected, PLUGIN_API_VERSION), "{rejected}");
    }
    // Older hosts cannot load newer API floor requirements.
    assert!(!compatible("0.0.10", "0.0.9"));
    assert!(!compatible("0.0.10", "0.1.8"));
    assert!(!compatible("0.0.9", "0.1.8"));
    assert!(!compatible("0.1.0", "0.0.3"));

    // A 0.0.10 viewer manifest must fail validation if its floor is lowered.
    let mut viewer_manifest: Manifest = serde_json::from_value(json!({
        "id": "demo.migration-viewer",
        "name": "Migration Viewer",
        "version": "0.0.1",
        "api_version": "0.0.10",
        "protocol": 2,
        "abi": 2,
        "entry": "plugin.wasm",
        "permissions": ["read_selected_resource"],
        "viewer": {"experiment": 1, "extensions": ["txt"], "magic_hex": null}
    }))
    .unwrap();
    viewer_manifest.validate_extended().unwrap();
    for older in ["0.0.9", "0.1.8", "0.0.3"] {
        viewer_manifest.api_version = Some(older.into());
        assert!(viewer_manifest.validate_extended().is_err(), "{older}");
    }
}
