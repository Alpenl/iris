use super::*;
use iris_plugin_sdk::{
    api::v2::{
        ABI_VERSION, Capability, Generation, Id, MESSAGE_LIMIT, Manifest, Reply, Role,
        source::PlaybackSnapshot,
    },
    json::{decode, encode},
    serde_json::json,
    testing::{init_event, scoped_event},
};
use std::collections::BTreeSet;

#[test]
fn manifest_exposes_one_command_without_media_or_file_access() {
    let manifest: Manifest = decode(include_bytes!("../plugin.json"), MESSAGE_LIMIT).unwrap();
    manifest.validate_extended().unwrap();
    assert_eq!(manifest.id, "example.culling");
    assert_eq!(manifest.version, env!("CARGO_PKG_VERSION"));
    assert_eq!(manifest.api_version.as_deref(), Some("0.0.9"));
    assert_eq!(manifest.abi, ABI_VERSION);
    assert_eq!(manifest.entry.as_deref(), Some("plugin.wasm"));
    assert_eq!(
        manifest.permissions,
        [Capability::UiModal, Capability::Annotations]
    );
    assert!(manifest.local_files.is_empty());
    assert!(manifest.subscribe_events.is_empty());
    assert_eq!(manifest.commands.len(), 1);
    assert_eq!(manifest.commands[0].id, "photo_compare");
    assert_eq!(manifest.commands[0].title, "比较照片");
}

#[test]
fn first_window_command_requests_only_the_host_comparison() {
    // Each invocation may be the first event in a fresh Wasm instance.
    let raw =
        br#"{"event":"window","window":"42","generation":{"media":"3","seek":"0","context":"4"},
        "body":{"event":"command","id":"photo_compare","snapshot":null}}"#;
    let ok = handle(decode(raw, MESSAGE_LIMIT).unwrap()).unwrap();
    assert_eq!(ok.len(), 1);
    assert!(!ok[0].authorized(&BTreeSet::new()));
    assert!(!ok[0].authorized(&BTreeSet::from([Capability::Annotations])));
    assert!(ok[0].authorized(&BTreeSet::from([Capability::UiModal])));

    let reply = encode(&Reply::Ok { ok }, MESSAGE_LIMIT).unwrap();
    assert_eq!(
        decode::<Value>(&reply, MESSAGE_LIMIT).unwrap(),
        json!({"ok": [{"command": "open_modal", "modal": {
            "id": "photo_compare", "title": "比较照片",
            "subtitle": null, "widgets": [], "submit_label": null, "cancel_label": null,
            "secondary_actions": [], "status": null, "timer": null,
            "width": null, "max_height": null, "hide_footer": false
        }}]})
    );
}

#[test]
fn ignores_unscoped_nested_unrelated_and_data_bearing_events() {
    let command = |id: &str| HostEvent::Command {
        id: id.to_owned(),
        snapshot: None,
    };
    let scoped = |body| scoped_event(13, Generation::default(), body);
    for event in [
        command("photo_compare"),
        scoped(scoped(command("photo_compare"))),
        scoped(command("PHOTO_COMPARE")),
        scoped(command("photo_compare_more")),
        scoped(HostEvent::Action {
            id: "photo_compare".into(),
            value: None,
            snapshot: None,
        }),
        scoped(HostEvent::Command {
            id: "photo_compare".into(),
            snapshot: Some(PlaybackSnapshot {
                uri: Some("synthetic://private".into()),
                ..PlaybackSnapshot::default()
            }),
        }),
        init_event(Role::Control),
        HostEvent::WindowClosed { window: Id(13) },
        scoped(HostEvent::Unknown),
    ] {
        assert!(handle(event).unwrap().is_empty());
    }
}

#[test]
fn duplicate_command_id_is_rejected_before_dispatch() {
    let raw =
        br#"{"event":"window","window":"42","generation":{"media":"3","seek":"0","context":"4"},
        "body":{"event":"command","id":"other","id":"photo_compare","snapshot":null}}"#;
    assert!(matches!(
        decode::<HostEvent<Value>>(raw, MESSAGE_LIMIT),
        Err(ErrorCode::InvalidArgument)
    ));
}
