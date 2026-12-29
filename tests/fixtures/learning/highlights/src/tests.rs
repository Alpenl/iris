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

const IDS: [&str; 3] = ["next_highlight", "play_highlights", "note_highlight"];

fn manifest() -> Manifest {
    decode(include_bytes!("../plugin.json"), MESSAGE_LIMIT).unwrap()
}

#[test]
fn manifest_pairs_each_command_with_its_own_panel() {
    let m = manifest();
    m.validate_extended().unwrap();
    assert_eq!(m.id, "studio.highlights");
    assert_eq!(m.version, env!("CARGO_PKG_VERSION"));
    assert_eq!(m.api_version.as_deref(), Some("0.0.9"));
    assert_eq!(m.abi, ABI_VERSION);
    assert_eq!(m.entry.as_deref(), Some("plugin.wasm"));
    assert_eq!(m.subscribe_events, ["dock_panel"]);
    assert_eq!(
        m.permissions,
        [
            Capability::UiDockPanel,
            Capability::ReadState,
            Capability::ControlPlayback,
            Capability::ReadMediaAudio,
        ]
    );
    assert!(m.local_files.is_empty());
    assert_eq!(m.commands.len(), IDS.len());
    assert_eq!(m.dock_panels.len(), IDS.len());
    for ((command, panel), id) in m.commands.iter().zip(&m.dock_panels).zip(IDS) {
        assert_eq!(command.id, id);
        assert_eq!(panel.id, id);
        assert_eq!(command.title, panel.title);
        assert!(panel.speech.is_none());
    }
}

#[test]
fn rejects_incomplete_or_ambiguous_declarations() {
    let mut m = manifest();
    m.subscribe_events.clear();
    assert!(m.validate_extended().is_err());
    let mut m = manifest();
    m.permissions.retain(|p| *p != Capability::ReadState);
    assert!(m.validate_extended().is_err());
    let mut m = manifest();
    m.dock_panels[1].id = m.dock_panels[0].id.clone();
    assert!(m.validate_extended().is_err());
}

#[test]
fn each_first_command_opens_only_the_requested_panel() {
    let other_grants = BTreeSet::from([
        Capability::ReadState,
        Capability::ControlPlayback,
        Capability::ReadMediaAudio,
    ]);
    for id in IDS {
        let raw = json!({
            "event": "window", "window": "42",
            "generation": {"media": "3", "seek": "0", "context": "4"},
            "body": {"event": "command", "id": id, "snapshot": null}
        });
        let event = decode(&encode(&raw, MESSAGE_LIMIT).unwrap(), MESSAGE_LIMIT).unwrap();
        let ok = handle(event).unwrap();
        assert_eq!(ok.len(), 1);
        assert!(!ok[0].authorized(&other_grants));
        assert!(ok[0].authorized(&BTreeSet::from([Capability::UiDockPanel])));
        let reply = encode(&Reply::Ok { ok }, MESSAGE_LIMIT).unwrap();
        assert_eq!(
            decode::<Value>(&reply, MESSAGE_LIMIT).unwrap(),
            json!({"ok": [{"command": "open_dock_panel", "panel_id": id}]})
        );
    }
}

#[test]
fn ignores_wrong_scope_snapshot_and_unrelated_commands() {
    let generation = Generation {
        media: Id(3),
        seek: Id(0),
        context: Id(4),
    };
    let scoped = |body| scoped_event(42, generation, body);
    let command = |id: &str| HostEvent::Command {
        id: id.into(),
        snapshot: None,
    };
    for id in IDS {
        for event in [
            command(id),
            scoped(scoped(command(id))),
            scoped_event(0, generation, command(id)),
            scoped_event(
                42,
                Generation {
                    media: Id(0),
                    ..generation
                },
                command(id),
            ),
            scoped_event(
                42,
                Generation {
                    context: Id(0),
                    ..generation
                },
                command(id),
            ),
            scoped_event(
                42,
                Generation {
                    seek: Id(1),
                    ..generation
                },
                command(id),
            ),
            scoped(HostEvent::Command {
                id: id.into(),
                snapshot: Some(PlaybackSnapshot::default()),
            }),
            scoped(HostEvent::Action {
                id: id.into(),
                value: None,
                snapshot: None,
            }),
        ] {
            assert!(handle(event).unwrap().is_empty());
        }
    }
    for event in [
        init_event(Role::Control),
        scoped(command("study")),
        scoped(command("NEXT_HIGHLIGHT")),
        scoped(command("play_highlights_more")),
        scoped(command(" note_highlight")),
        scoped(HostEvent::Unknown),
        HostEvent::WindowClosed { window: Id(42) },
    ] {
        assert!(handle(event).unwrap().is_empty());
    }
}

#[test]
fn duplicate_command_id_fails_before_dispatch() {
    let raw =
        br#"{"event":"window","window":"42","generation":{"media":"3","seek":"0","context":"4"},
        "body":{"event":"command","id":"play_highlights","id":"note_highlight","snapshot":null}}"#;
    assert!(matches!(
        decode::<HostEvent<Value>>(raw, MESSAGE_LIMIT),
        Err(ErrorCode::InvalidArgument)
    ));
}
