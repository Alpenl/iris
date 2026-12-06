use super::*;
use iris_plugin_sdk::{
    api::{
        OverlayNode,
        v2::{Generation, Id},
    },
    serde_json::json,
    testing::{MockHost, completed_ok, scoped_event},
};

fn scoped(window: u64, seek: u64, body: HostEvent<Value>) -> HostEvent<Value> {
    scoped_event(
        window,
        Generation {
            seek: Id(seek),
            ..Generation::default()
        },
        body,
    )
}
fn completion(id: u64, mode: &str) -> HostEvent<Value> {
    completed_ok(Id(id), json!({"store_value": mode, "revision": "1"}))
}
#[test]
fn persisted_modes_are_window_scoped_and_late_reads_cannot_override_actions() {
    let mut plugin = Guides::default();
    let mut host = MockHost::default();
    plugin
        .event(
            scoped(1, 0, HostEvent::WindowOpened { snapshot: None }),
            &mut host,
        )
        .unwrap();
    plugin
        .event(
            scoped(2, 0, HostEvent::WindowOpened { snapshot: None }),
            &mut host,
        )
        .unwrap();
    let first = plugin
        .event(scoped(1, 0, completion(1, "thirds")), &mut host)
        .unwrap();
    assert!(first.iter().any(|c| matches!(c, HostCommand::SetOverlay { nodes } if matches!(nodes.as_slice(), [OverlayNode::Grid { cols: 3, .. }]))));
    plugin
        .event(
            scoped(
                2,
                0,
                HostEvent::Command {
                    id: "cross".into(),
                    snapshot: None,
                },
            ),
            &mut host,
        )
        .unwrap();
    // The second window's slow initial read must not undo its user action.
    let late = plugin
        .event(scoped(2, 0, completion(2, "thirds")), &mut host)
        .unwrap();
    assert!(
        !late
            .iter()
            .any(|c| matches!(c, HostCommand::SetOverlay { .. }))
    );
    assert!(matches!(
        host.tasks.back().map(|(_, task)| task),
        Some(Task::StateWrite { value: Some(v), .. }) if v == "cross"
    ));
    let first_cycle = plugin
        .event(
            scoped(
                1,
                0,
                HostEvent::Command {
                    id: "cycle".into(),
                    snapshot: None,
                },
            ),
            &mut host,
        )
        .unwrap();
    assert!(first_cycle.iter().any(
        |c| matches!(c, HostCommand::SetStatus { badge: Some(badge) } if badge.text == "黄金分割")
    ));
    let stale = plugin
        .event(scoped(2, 1, completion(2, "safe")), &mut host)
        .unwrap();
    assert!(stale.is_empty());
    plugin
        .event(HostEvent::WindowClosed { window: Id(2) }, &mut host)
        .unwrap();
    let reopened = plugin
        .event(
            scoped(2, 0, HostEvent::WindowOpened { snapshot: None }),
            &mut host,
        )
        .unwrap();
    assert!(
        reopened
            .iter()
            .any(|c| matches!(c, HostCommand::SetOverlay { nodes } if nodes.is_empty()))
    );
}

#[test]
fn extra_windows_past_cap_are_ignored_without_failing_plugin() {
    let mut plugin = Guides::default();
    let mut host = MockHost::default();
    for id in 1..=4 {
        plugin
            .event(
                scoped(id, 0, HostEvent::WindowOpened { snapshot: None }),
                &mut host,
            )
            .unwrap();
    }
    let fifth = plugin
        .event(
            scoped(5, 0, HostEvent::WindowOpened { snapshot: None }),
            &mut host,
        )
        .expect("5th window must not fail control actor with fatal error");
    assert!(fifth.is_empty());
}

#[test]
fn settings_command_syncs_sidebar_and_focuses_only_when_host_advertises_feature() {
    let mut plugin = Guides::default();
    let mut host = MockHost::default();
    let without_feature = plugin
        .event(
            scoped(
                1,
                0,
                HostEvent::Command {
                    id: "settings".into(),
                    snapshot: None,
                },
            ),
            &mut host,
        )
        .unwrap();
    assert!(
        without_feature
            .iter()
            .any(|c| matches!(c, HostCommand::SetSidebar { panel: Some(_) }))
    );
    assert!(
        !without_feature
            .iter()
            .any(|c| matches!(c, HostCommand::FocusSidebar { .. }))
    );

    let mut init = iris_plugin_sdk::testing::init_event(iris_plugin_sdk::api::v2::Role::Control);
    if let HostEvent::Init { features, .. } = &mut init {
        features.insert("settings_command".into());
    }
    plugin.event(init, &mut host).unwrap();
    let with_feature = plugin
        .event(
            scoped(
                1,
                0,
                HostEvent::Command {
                    id: "settings".into(),
                    snapshot: None,
                },
            ),
            &mut host,
        )
        .unwrap();
    assert!(with_feature.iter().any(|c| matches!(
        c,
        HostCommand::FocusSidebar {
            open: Some(true),
            mode: Some(SidebarTab::Plugins),
        }
    )));
}
