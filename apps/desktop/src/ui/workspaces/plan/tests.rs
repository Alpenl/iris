use super::*;

fn read() -> WorkbenchViewDoc {
    let raw = include_bytes!("../../../../../../examples/plugins/reading-layout/assets/main.json");
    iris_base::bounded_json::decode_exact(raw, raw.len()).unwrap()
}

fn first_action(node: &mut ViewNode) -> Option<&mut ViewNode> {
    match node {
        ViewNode::Button { .. } => Some(node),
        ViewNode::Flow { children, .. } => children.iter_mut().find_map(first_action),
        _ => None,
    }
}

#[test]
fn commands_cannot_be_retargeted_or_turned_into_component_invocations() {
    let mut doc = read();
    assert!(Surface::read(&doc).is_some());
    let Some(ViewNode::Button { target, .. }) = first_action(&mut doc.root) else {
        panic!("missing sample control")
    };
    *target = Some("second-view".into());
    assert!(Surface::read(&doc).is_none());
    let Some(ViewNode::Button { action, target, .. }) = first_action(&mut doc.root) else {
        panic!("missing sample control")
    };
    *target = None;
    *action = ViewAction::InvokeComponentCommand;
    assert!(Surface::read(&doc).is_none());
}

#[test]
fn an_invisible_foreground_and_unknown_theme_cannot_replace_host_colors() {
    let base = Appearance::default().colors();
    let spec = UiThemeSpec {
        text: Some(format!("#{:06x}", base.panel)),
        ..UiThemeSpec::default()
    };
    assert!(palette(base, &spec).is_none());
    assert!(builtin("plugin:unrelated").is_none());
    assert_eq!(builtin("oled").unwrap().window, 0);
    assert_eq!(rgb(&Some("#fedcbaff".into()), base.text), 0xfedcba);
    assert_eq!(rgb(&Some("#00000000".into()), base.text), base.text);
}

#[test]
fn only_direct_controls_are_bound_and_time_fields_keep_their_order() {
    let raw = br#"{
        "kind":"flow","id":"bar","direction":"column","gap":8,
        "children":[
            {"kind":"slot","id":"tools","accept":"media.tools"},
            {"kind":"viewport","id":"video"},
            {"kind":"button","id":"pause","action":"toggle_playback","label":{"value":"Play"}},
            {"kind":"text","id":"progress","bind":"playback.position","format":"time"},
            {"kind":"button","id":"speaker","action":"toggle_mute","label":{"value":"Mute"}},
            {"kind":"text","id":"total","bind":"playback.duration","format":"time"}
        ]
    }"#;
    let view: WorkbenchViewDoc = iris_base::bounded_json::decode_exact(raw, raw.len()).unwrap();
    view.validate_for_api("assets/main.json", &Default::default(), Some("0.0.9"))
        .unwrap();
    let surface = Surface::read(&view).unwrap();
    assert_eq!(
        surface.commands,
        [Command::TogglePause, Command::ToggleMute]
    );
    assert_eq!((surface.position, surface.duration), (Some(1), Some(2)));
    assert!(surface.tools && !surface.content);
}
