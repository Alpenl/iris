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
fn a_preview_never_combines_pages_or_retargets_playback() {
    let raw = br#"{
        "kind":"pages","start":"home","children":[
            {"kind":"flow","id":"home","children":[
                {"kind":"button","id":"mute","action":"toggle_mute","label":{"value":"Mute"}}
            ]},
            {"kind":"flow","id":"screen","children":[
                {"kind":"flow","children":[{"kind":"viewport","id":"video"}]},
                {"kind":"button","id":"toggle","action":"toggle_playback","label":{"value":"Pause"}}
            ]}
        ]
    }"#;
    let mut doc: WorkbenchViewDoc = iris_base::bounded_json::decode_exact(raw, raw.len()).unwrap();
    doc.validate_for_api("assets/main.json", &Default::default(), Some("0.0.9"))
        .unwrap();
    let view = Surface::read(&doc).unwrap();
    assert_eq!(view.player_page.as_deref(), Some("screen"));
    assert_eq!(view.commands, [Command::TogglePause]);
    let mut ambiguous = doc.clone();
    let ViewNode::Pages { children, .. } = &mut ambiguous.root else {
        unreachable!()
    };
    children.push(ViewNode::Viewport {
        id: "another".into(),
    });
    ambiguous
        .validate_for_api("assets/main.json", &Default::default(), Some("0.0.9"))
        .unwrap();
    assert!(Surface::read(&ambiguous).is_none());

    for (action, target) in [
        (ViewAction::TogglePlayback, Some("home".to_owned())),
        (ViewAction::InvokeComponentCommand, None),
    ] {
        let ViewNode::Pages { children, .. } = &mut doc.root else {
            unreachable!()
        };
        let Some(ViewNode::Button {
            action: current,
            target: dest,
            ..
        }) = first_action(&mut children[1])
        else {
            unreachable!()
        };
        *current = action;
        *dest = target;
        assert!(Surface::read(&doc).is_none());
    }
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

#[test]
fn closing_or_reloading_one_theme_only_retires_its_own_overlay() {
    let mut index = ManifestIndex::default();
    let owner = index
        .register(include_bytes!(
            "../../../../../../examples/plugins/slate-minimal/plugin.json"
        ))
        .unwrap();
    let left = Appearance::default();
    let right = left.with_theme("oled").unwrap();
    let a = Plan::review(&index, &owner, None, left.colors()).unwrap();
    let b = Plan::review(&index, &owner, None, right.colors()).unwrap();
    assert_eq!(a.directory, Some(false));
    assert_eq!(a.colors.unwrap().window, 0x0b0d10);
    let first = Scope::normal(1, 7, 11, 0);
    let second = Scope::normal(1, 8, 12, 0);
    assert!(a.accept(&index, first, false).is_err());
    let (mut session, binding, _) = a.accept(&index, first, true).unwrap();
    let (mut peer, other, _) = b.accept(&index, second, true).unwrap();
    assert!(!session.is_active() && !peer.is_active());
    assert!(binding.current(&index, &session));
    assert!(!binding.current(&index, &peer));
    session.disable();
    assert!(!binding.current(&index, &session));
    assert!(other.current(&index, &peer));
    peer.reload(second);
    assert!(!other.current(&index, &peer));
    assert_eq!(left.colors().window, 0x0e0f11);
    assert_eq!(right.colors().window, 0x000000);
}

#[test]
fn swatches_reject_multibyte_utf8_at_byte_6_without_panicking() {
    assert_eq!(rgb(&Some("#0b0d10".into()), 0xFFFFFF), 0x0B0D10);
    assert_eq!(rgb(&Some("#0B0D10FF".into()), 0xFFFFFF), 0x0B0D10);
    for bad in [
        "#12345中",
        "#abc🦀d",
        "#112233ZZ",
        "#12345",
        "#1234567",
        "0b0d10",
    ] {
        assert_eq!(rgb(&Some(bad.into()), 0xABCDEF), 0xABCDEF);
    }
}
