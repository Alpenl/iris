//! Ask the host to open its media notebook for this invocation only.
//! The host retains the draft, attachments, revision and user decisions.
use iris_plugin_sdk::{
    api::v2::{ErrorCode, HostCommand, HostEvent, Id},
    serde_json::Value,
    ui::DockPanel,
};

const STUDY: &str = "study";

fn handle(event: HostEvent<Value>) -> Result<Vec<HostCommand>, ErrorCode> {
    let HostEvent::Window {
        window,
        generation,
        body,
    } = event
    else {
        return Ok(Vec::new());
    };
    // The panel runner binds a media item and view, never a pending seek.
    // Only the host can check that this scope and the grants are still live.
    if window == Id(0)
        || generation.media == Id(0)
        || generation.context == Id(0)
        || generation.seek != Id(0)
    {
        return Ok(Vec::new());
    }
    match *body {
        HostEvent::Command { id, snapshot: None } if id == STUDY => {
            Ok(vec![DockPanel::open(STUDY)])
        }
        _ => Ok(Vec::new()),
    }
}

iris_plugin_sdk::export_typed_plugin!(handle);

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use iris_plugin_sdk::{
        api::v2::{
            Capability, DeliveryContract, Generation, MESSAGE_LIMIT, Manifest, Reply, Role,
            source::PlaybackSnapshot,
        },
        json::{decode, encode},
        serde_json::json,
        testing::{init_event, scoped_event},
        ui::DockEdge,
    };
    use std::collections::BTreeSet;

    fn manifest() -> Manifest {
        decode(include_bytes!("../plugin.json"), MESSAGE_LIMIT).unwrap()
    }

    #[test]
    fn one_editor_command_and_panel_without_a_private_store_or_delivery_target() {
        let m = manifest();
        m.validate_extended().unwrap();
        assert_eq!(m.id, "studio.notebook");
        assert_eq!(m.version, env!("CARGO_PKG_VERSION"));
        assert_eq!(m.api_version.as_deref(), Some("0.0.9"));
        assert_eq!((m.protocol, m.abi), (2, 2));
        assert_eq!(m.entry.as_deref(), Some("plugin.wasm"));
        assert_eq!(m.commands.len(), 1);
        assert_eq!(m.dock_panels.len(), 1);
        let panel = &m.dock_panels[0];
        assert_eq!(panel.id, "study");
        assert_eq!(m.commands[0].id, panel.id);
        assert_eq!(m.commands[0].title, "媒体笔记");
        assert_eq!(panel.title, m.commands[0].title);
        assert_eq!(panel.default_edge, DockEdge::Right);
        assert!(panel.speech.is_none());
        assert_eq!(m.subscribe_events, ["dock_panel", "text_area"]);
        assert_eq!(
            m.permissions,
            [
                Capability::UiDockPanel,
                Capability::ReadState,
                Capability::ReadSubtitleCue,
                Capability::InsertVideoFrame,
            ]
        );
        assert_eq!(m.network, Default::default());
        assert!(m.local_files.is_empty());
        assert!(m.dependencies.is_empty() && m.delivery_contracts.is_empty());
    }

    #[test]
    fn media_tools_need_the_editor_contract_and_cannot_add_raw_network_access() {
        let mut m = manifest();
        m.permissions.retain(|cap| *cap != Capability::ReadState);
        assert!(m.validate_extended().is_err());
        let mut m = manifest();
        m.subscribe_events.retain(|event| event != "text_area");
        assert!(m.validate_extended().is_err());
        let mut m = manifest();
        m.permissions.push(Capability::NetHttp);
        assert!(m.validate_extended().is_err());
    }

    #[test]
    fn first_event_returns_one_panel_request_without_reading_or_writing_notes() {
        let raw = br#"{"event":"window","window":"9007199254740993",
          "generation":{"media":"7","seek":"0","context":"12"},
          "body":{"event":"command","id":"study","snapshot":null}}"#;
        let ok = handle(decode(raw, MESSAGE_LIMIT).unwrap()).unwrap();
        assert_eq!(ok.len(), 1);
        assert!(!ok[0].authorized(&BTreeSet::new()));
        assert!(!ok[0].authorized(&BTreeSet::from([
            Capability::ReadState,
            Capability::ReadSubtitleCue,
            Capability::InsertVideoFrame,
        ])));
        assert!(ok[0].authorized(&BTreeSet::from([Capability::UiDockPanel])));
        let reply = encode(&Reply::Ok { ok }, MESSAGE_LIMIT).unwrap();
        assert_eq!(
            decode::<Value>(&reply, MESSAGE_LIMIT).unwrap(),
            json!({"ok":[{"command":"open_dock_panel","panel_id":"study"}]})
        );
    }

    #[test]
    fn decline_unscoped_or_data_bearing_commands_and_unrelated_editor_events() {
        let command = |id: &str| HostEvent::Command {
            id: id.into(),
            snapshot: None,
        };
        let generation = Generation {
            media: Id(7),
            context: Id(12),
            seek: Id(0),
        };
        let scoped = |body| scoped_event(42, generation, body);
        for event in [
            init_event(Role::Control),
            command(STUDY),
            scoped(scoped(command(STUDY))),
            scoped_event(0, generation, command(STUDY)),
            scoped_event(
                42,
                Generation {
                    media: Id(0),
                    ..generation
                },
                command(STUDY),
            ),
            scoped_event(
                42,
                Generation {
                    context: Id(0),
                    ..generation
                },
                command(STUDY),
            ),
            scoped_event(
                42,
                Generation {
                    seek: Id(1),
                    ..generation
                },
                command(STUDY),
            ),
            scoped(command("STUDY")),
            scoped(command("note_highlight")),
            scoped(HostEvent::Command {
                id: STUDY.into(),
                snapshot: Some(PlaybackSnapshot::default()),
            }),
            scoped(HostEvent::DockPanelOpened {
                panel_id: STUDY.into(),
                mount_id: Id(9),
            }),
            scoped(HostEvent::ReceiveText {
                delivery_id: Id(1),
                sender: "example.minutes".into(),
                contract: DeliveryContract {
                    id: "notes.append".into(),
                    version: 1,
                },
                text: "unrequested".into(),
            }),
            scoped(HostEvent::Unknown),
        ] {
            assert!(handle(event).unwrap().is_empty());
        }
    }
}
