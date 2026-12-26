use super::*;
use serde::de::DeserializeOwned;

fn assert_decode_exact<T: Serialize + DeserializeOwned>(raw: &str) -> T {
    let wire: serde_json::Value = serde_json::from_str(raw).expect("valid json");
    let value: T = serde_json::from_str(raw).expect("deserialize");
    let normalized = serde_json::to_value(&value).expect("serialize");
    fn known(input: &serde_json::Value, normalized: &serde_json::Value) -> bool {
        match (input, normalized) {
            (serde_json::Value::Object(a), serde_json::Value::Object(b)) => a
                .iter()
                .all(|(k, v)| b.get(k).is_some_and(|other| known(v, other))),
            (serde_json::Value::Array(a), serde_json::Value::Array(b)) => {
                a.len() == b.len() && a.iter().zip(b).all(|(a, b)| known(a, b))
            }
            _ => true,
        }
    }
    assert!(
        known(&wire, &normalized),
        "decode_exact parity failed: wire={wire}, normalized={normalized}"
    );
    value
}

#[test]
fn workbench_spec_validates_window_bounds_icons_and_auxiliary() {
    let spec: WorkbenchSpec = assert_decode_exact(
        r#"{
            "view": "assets/main.json",
            "window": { "frame": "frameless", "initial_size": [240, 240] },
            "icons": { "play": "assets/icons/play.svg" },
            "auxiliary": [
                { "id": "lyrics", "view": "assets/lyrics.json", "initial_size": [320, 480] }
            ]
        }"#,
    );
    assert!(spec.validate().is_ok());
    assert_eq!(spec.auxiliary_id_set(), BTreeSet::from(["lyrics".into()]));

    // Explicit empty defaults keep decode_exact key parity.
    let minimal: WorkbenchSpec = assert_decode_exact(
        r#"{"view":"assets/main.json","window":null,"icons":{},"auxiliary":[]}"#,
    );
    assert!(minimal.validate().is_ok());

    // Out-of-range initial sizes rejected.
    for bad_size in [[239, 240], [3841, 240], [240, 119], [240, 2161]] {
        let mut s = spec.clone();
        s.window = Some(WorkbenchWindowSpec {
            frame: None,
            initial_size: Some(bad_size),
        });
        assert!(s.validate().is_err(), "expected rejection for {bad_size:?}");
    }

    // Unsafe asset paths and duplicate auxiliary IDs rejected.
    let mut bad_path = spec.clone();
    bad_path.view = "../escape.json".into();
    assert!(bad_path.validate().is_err());

    let mut bad_icon = spec.clone();
    bad_icon
        .icons
        .insert("play".into(), "assets/play.png".into());
    assert!(bad_icon.validate().is_err());

    let mut dup_aux = spec.clone();
    dup_aux.auxiliary.push(AuxiliaryWindowSpec {
        id: "lyrics".into(),
        view: "assets/other.json".into(),
        initial_size: None,
    });
    assert!(dup_aux.validate().is_err());

    // Unknown fields rejected.
    assert!(
        serde_json::from_str::<WorkbenchSpec>(r#"{"view":"assets/main.json","extra":true}"#)
            .is_err()
    );
}

#[test]
fn arc_spec_hit_test_and_drag_match_issue_269_section_06_5() {
    let arc = ArcSpec {
        center: [120.0, 120.0],
        radius: 96.0,
        start_deg: 135.0,
        sweep_deg: 270.0,
        width: 8.0,
    };
    let hit_width = 24.0;
    let duration_secs = 240.0;

    // Top of circle: (120, 24) -> 270 deg -> delta 135/270 = 0.5 -> 120s of 240s.
    assert!(arc.hit_test([120.0, 24.0], hit_width));
    let top = arc.sample_drag([120.0, 24.0], 0.0, None);
    assert!(!top.in_dead_zone);
    assert_eq!(top.locked_edge, None);
    assert!((top.ratio - 0.5).abs() < 1e-6);
    assert!((top.ratio * duration_secs - 120.0).abs() < 1e-4);

    // Right of circle: (216, 120) -> 0 deg -> delta 225/270 -> 200s of 240s.
    assert!(arc.hit_test([216.0, 120.0], hit_width));
    let right = arc.sample_drag([216.0, 120.0], top.ratio, None);
    assert!(!right.in_dead_zone);
    assert_eq!(right.locked_edge, None);
    assert!((right.ratio - (225.0 / 270.0)).abs() < 1e-6);
    assert!((right.ratio * duration_secs - 200.0).abs() < 1e-4);

    // Bottom 90 deg gap center: (120, 216) -> 90 deg -> outside hit!
    assert!(!arc.hit_test([120.0, 216.0], hit_width));

    // Center and radial outliers reject start hit.
    assert!(!arc.hit_test([120.0, 120.0], hit_width));
    assert!(!arc.hit_test([120.0, 24.0 - 13.0], hit_width));
    assert!(!arc.hit_test([120.0, 24.0 + 13.0], hit_width));

    // Drag crosses End (45 deg) into gap -> locks at End (1.0) even across gap & past Start.
    let deg_point = |deg: f32| -> [f32; 2] {
        let rad = deg.to_radians();
        [120.0 + 96.0 * rad.cos(), 120.0 + 96.0 * rad.sin()]
    };
    let enter_gap_end = arc.sample_drag(deg_point(60.0), 0.95, None);
    assert_eq!(enter_gap_end.locked_edge, Some(ArcEdge::End));
    assert!((enter_gap_end.ratio - 1.0).abs() < 1e-9);

    // Move across gap toward Start (120 deg) -> remains locked at End (1.0).
    let across_gap = arc.sample_drag(
        deg_point(120.0),
        enter_gap_end.ratio,
        enter_gap_end.locked_edge,
    );
    assert_eq!(across_gap.locked_edge, Some(ArcEdge::End));
    assert!((across_gap.ratio - 1.0).abs() < 1e-9);

    // Even wrapping past 135 deg to 145 deg stays locked to End until returning past End.
    let wrapped = arc.sample_drag(deg_point(145.0), across_gap.ratio, across_gap.locked_edge);
    assert_eq!(wrapped.locked_edge, Some(ArcEdge::End));
    assert!((wrapped.ratio - 1.0).abs() < 1e-9);

    // Returning past End (45 deg) to 30 deg unlocks cleanly!
    let unlocked = arc.sample_drag(deg_point(30.0), wrapped.ratio, wrapped.locked_edge);
    assert_eq!(unlocked.locked_edge, None);
    assert!((unlocked.ratio - (255.0 / 270.0)).abs() < 1e-6);

    // Symmetrically, crossing Start (135 deg) into gap locks to Start (0.0).
    let enter_gap_start = arc.sample_drag(deg_point(120.0), 0.05, None);
    assert_eq!(enter_gap_start.locked_edge, Some(ArcEdge::Start));
    assert_eq!(enter_gap_start.ratio, 0.0);
    let stay_start = arc.sample_drag(deg_point(60.0), 0.0, enter_gap_start.locked_edge);
    assert_eq!(stay_start.locked_edge, Some(ArcEdge::Start));
    assert_eq!(stay_start.ratio, 0.0);
    let unlock_start = arc.sample_drag(deg_point(165.0), 0.0, stay_start.locked_edge);
    assert_eq!(unlock_start.locked_edge, None);
    assert!((unlock_start.ratio - (30.0 / 270.0)).abs() < 1e-6);

    // Center dead-zone preserves prev_ratio and locked_edge.
    let dead = arc.sample_drag([124.0, 122.0], 0.62, None);
    assert!(dead.in_dead_zone);
    assert!((dead.ratio - 0.62).abs() < 1e-9);
    assert_eq!(dead.locked_edge, None);
}

#[test]
fn grid_metrics_match_issue_269_section_06_13() {
    // 1140px with min_column_width=180, gap=12 -> 6 cols; 4 visible + 1 above + 1 below = 6 rows -> 36 slots.
    let wide = GridMetrics::compute(1140.0, 180.0, 12.0, 4, 1);
    assert_eq!(wide.columns, 6);
    assert!((wide.column_width - 180.0).abs() < 1e-4);
    assert_eq!(wide.materialized_rows, 6);
    assert_eq!(wide.materialized_slots, 36);
    assert_eq!(wide.visible_item_range(10, 1000), (54, 90));

    // 564px -> 3 cols -> 18 slots.
    let narrow = GridMetrics::compute(564.0, 180.0, 12.0, 4, 1);
    assert_eq!(narrow.columns, 3);
    assert!((narrow.column_width - 180.0).abs() < 1e-4);
    assert_eq!(narrow.materialized_rows, 6);
    assert_eq!(narrow.materialized_slots, 18);
    assert_eq!(narrow.visible_item_range(2, 100), (3, 21));

    // Prefetch rows clamped to WORKBENCH_MAX_PREFETCH_ROWS (4).
    let clamped = GridMetrics::compute(1140.0, 180.0, 12.0, 4, 99);
    assert_eq!(clamped.prefetch_rows, 4);
    assert_eq!(clamped.materialized_rows, 12);
}

#[test]
fn circular_turntable_and_multipage_media_views_roundtrip_and_validate() {
    let turntable_raw = r##"{
        "kind": "canvas",
        "id": "dial",
        "size": [240.0, 240.0],
        "background": "#121316",
        "children": [
            {
                "kind": "svg_decor",
                "asset": "assets/platter.svg",
                "center": [120.0, 120.0],
                "size": [196.0, 196.0],
                "rotate_clock": { "clock": "effective_playback_time", "period_secs": 1.8 }
            },
            {
                "kind": "region",
                "id": "tonearm",
                "fallback": [
                    { "kind": "line", "x1": 120.0, "y1": 24.0, "x2": 120.0, "y2": 64.0, "width": 2.0, "color": "accent" }
                ]
            },
            {
                "kind": "range",
                "id": "arc_seek",
                "bind": "playback.position",
                "action": "seek_absolute",
                "step": 5.0,
                "shape": {
                    "kind": "arc",
                    "center": [120.0, 120.0],
                    "radius": 96.0,
                    "start_deg": 135.0,
                    "sweep_deg": 270.0,
                    "width": 8.0
                },
                "hit_width": 24.0,
                "track": "dim",
                "fill": "accent",
                "label": { "message_key": "seek.label" }
            },
            {
                "kind": "button",
                "id": "play_btn",
                "action": "toggle_playback",
                "shape": { "kind": "circle", "center": [120.0, 120.0], "radius": 28.0 },
                "fill": "accent",
                "foreground": "dark",
                "icon": "play"
            },
            {
                "kind": "button",
                "id": "open_lyrics",
                "action": "open_auxiliary",
                "target": "lyrics",
                "label": { "message_key": "lyrics.open" }
            },
            {
                "kind": "text",
                "bind": "media.title",
                "format": "plain",
                "center": [120.0, 186.0],
                "foreground": "white",
                "font_size": 12.0
            }
        ]
    }"##;
    let doc: WorkbenchViewDoc = assert_decode_exact(turntable_raw);
    let ctx = WorkbenchValidationContext {
        source_ids: Default::default(),
        role: super::WorkbenchRole::Main,
        auxiliary_ids: BTreeSet::from(["lyrics".into()]),
        available_assets: Some(BTreeSet::from(["assets/platter.svg".into()])),
        default_locale_keys: Some(BTreeSet::from(["seek.label".into(), "lyrics.open".into()])),
    };
    let scope = doc
        .validate_for_api("assets/main.json", &ctx, Some("0.0.3"))
        .expect("original seek and toggle controls remain valid");
    assert!(scope.bindings.contains(&ViewBinding::PlaybackPosition));
    assert!(scope.bindings.contains(&ViewBinding::MediaTitle));
    assert!(scope.actions.contains(&ViewAction::SeekAbsolute));
    assert!(scope.actions.contains(&ViewAction::TogglePlayback));
    assert!(scope.actions.contains(&ViewAction::OpenAuxiliary));
    assert_eq!(scope.auxiliary_targets, BTreeSet::from(["lyrics".into()]));
    assert_eq!(scope.region_ids, BTreeSet::from(["tonearm".into()]));
    assert!(!scope.has_viewport);

    // Multi-page media library with Grid + item.thumbnail + Viewport on player page.
    let library_raw = r#"{
        "kind": "pages",
        "start": "sources",
        "children": [
            {
                "kind": "flow",
                "id": "sources",
                "direction": "column",
                "gap": 8.0,
                "children": [
                    {
                        "kind": "list",
                        "id": "source_list",
                        "bind": "media.sources",
                        "item": {
                            "kind": "button",
                            "id": "source_item",
                            "action": "browse_source",
                            "target": "entries",
                            "label": { "bind": "item.name" }
                        }
                    }
                ]
            },
            {
                "kind": "flow",
                "id": "entries",
                "direction": "column",
                "compact_below": 640.0,
                "children": [
                    {
                        "kind": "button",
                        "id": "back_btn",
                        "action": "navigate_back",
                        "label": { "value": "Back" }
                    },
                    {
                        "kind": "grid",
                        "id": "poster_grid",
                        "bind": "source.entries",
                        "min_column_width": 180.0,
                        "gap": 12.0,
                        "prefetch_rows": 1,
                        "item": {
                            "kind": "button",
                            "id": "entry_card",
                            "action": "play_entry",
                            "target": "player",
                            "label": { "bind": "item.name" },
                            "image": { "bind": "item.thumbnail", "aspect": [2, 3] }
                        }
                    }
                ]
            },
            {
                "kind": "flow",
                "id": "player",
                "direction": "column",
                "children": [
                    { "kind": "viewport", "id": "main_video" },
                    { "kind": "slot", "id": "sub_slot", "accept": "subtitle_controls" }
                ]
            }
        ]
    }"#;
    let lib_doc: WorkbenchViewDoc = assert_decode_exact(library_raw);
    let lib_scope = lib_doc
        .validate(
            "assets/library.json",
            &WorkbenchValidationContext::default(),
        )
        .expect("valid library view");
    assert!(lib_scope.has_viewport);
    assert!(lib_scope.bindings.contains(&ViewBinding::MediaSources));
    assert!(lib_scope.bindings.contains(&ViewBinding::SourceEntries));
    assert!(lib_scope.bindings.contains(&ViewBinding::ItemName));
    assert!(lib_scope.bindings.contains(&ViewBinding::ItemThumbnail));
    assert_eq!(
        lib_scope.slot_accepts,
        BTreeSet::from(["subtitle_controls".into()])
    );
}

#[test]
fn validator_catches_all_contract_violations() {
    let base_ctx = WorkbenchValidationContext {
        source_ids: Default::default(),
        role: super::WorkbenchRole::Main,
        auxiliary_ids: BTreeSet::from(["lyrics".into()]),
        available_assets: Some(BTreeSet::from(["assets/ok.svg".into()])),
        default_locale_keys: Some(BTreeSet::from(["ok.key".into()])),
    };

    // 1. Auxiliary views forbid Viewport and OpenAuxiliary.
    let aux_ctx = WorkbenchValidationContext {
        role: super::WorkbenchRole::Auxiliary,
        ..base_ctx.clone()
    };
    let aux_bad = ViewNode::Flow {
        id: None,
        direction: FlowDirection::Column,
        layout_direction: None,
        align: None,
        compact_below: None,
        gap: None,
        padding: None,
        padding_start: None,
        padding_end: None,
        background: None,
        children: vec![
            ViewNode::Viewport { id: "vp".into() },
            ViewNode::Button {
                source: None,
                folder_target: None,
                subtitle: None,
                badge: None,
                show_progress: false,
                id: "open_sub".into(),
                action: ViewAction::OpenAuxiliary,
                target: Some("lyrics".into()),
                label: None,
                image: None,
                shape: None,
                fill: None,
                foreground: None,
                icon: None,
            },
        ],
    };
    let errs = validate_workbench_view("assets/aux.json", &aux_bad, &aux_ctx).unwrap_err();
    let codes: BTreeSet<_> = errs.iter().map(|d| d.code).collect();
    assert!(codes.contains("auxiliary_viewport_forbidden"));
    assert!(codes.contains("auxiliary_nested_open"));

    // 2. Duplicate simultaneous viewport, Button with SeekAbsolute, Range with wrong bind/action,
    // item.name outside template, unsafe/missing SVG, missing locale key, duplicate ID, unknown page target.
    let bad_tree = ViewNode::Pages {
        id: None,
        start: "missing_start".into(),
        children: vec![ViewNode::Flow {
            id: Some("p1".into()),
            direction: FlowDirection::Column,
            layout_direction: None,
            align: None,
            compact_below: None,
            gap: None,
            padding: None,
            padding_start: None,
            padding_end: None,
            background: None,
            children: vec![
                ViewNode::Viewport { id: "vp1".into() },
                ViewNode::Viewport { id: "vp2".into() },
                ViewNode::Button {
                    source: None,
                    folder_target: None,
                    subtitle: None,
                    badge: None,
                    show_progress: false,
                    id: "dup".into(),
                    action: ViewAction::SeekAbsolute,
                    target: None,
                    label: None,
                    image: None,
                    shape: None,
                    fill: None,
                    foreground: None,
                    icon: None,
                },
                ViewNode::Button {
                    source: None,
                    folder_target: None,
                    subtitle: None,
                    badge: None,
                    show_progress: false,
                    id: "dup".into(),
                    action: ViewAction::NavigateTo,
                    target: Some("no_such_page".into()),
                    label: Some(TextSpec {
                        bind: Some(ViewBinding::ItemName),
                        value: None,
                        message_key: Some("missing.key".into()),
                    }),
                    image: Some(ImageBindSpec {
                        bind: ViewBinding::ItemThumbnail,
                        aspect: Some([0, 9]),
                    }),
                    shape: None,
                    fill: None,
                    foreground: None,
                    icon: None,
                },
                ViewNode::Range {
                    id: "bad_range".into(),
                    bind: ViewBinding::MediaTitle,
                    action: ViewAction::TogglePlayback,
                    step: 0.0,
                    shape: RangeShape::Arc {
                        center: [0.0, 0.0],
                        radius: -5.0,
                        start_deg: 0.0,
                        sweep_deg: 0.0,
                        width: 0.0,
                    },
                    hit_width: None,
                    track: None,
                    fill: None,
                    label: None,
                },
                ViewNode::SvgDecor {
                    id: None,
                    asset: "assets/missing.svg".into(),
                    center: None,
                    size: None,
                    tint: None,
                    rotate_clock: None,
                },
                ViewNode::SvgDecor {
                    id: None,
                    asset: "../escape.svg".into(),
                    center: None,
                    size: None,
                    tint: None,
                    rotate_clock: None,
                },
            ],
        }],
    };
    let errs = validate_workbench_view("assets/bad.json", &bad_tree, &base_ctx).unwrap_err();
    let codes: BTreeSet<_> = errs.iter().map(|d| d.code).collect();
    for expected in [
        "unknown_pages_start",
        "duplicate_viewport",
        "button_seek_absolute",
        "duplicate_id",
        "unknown_page_target",
        "item_binding_outside_template",
        "missing_locale_key",
        "invalid_range_binding",
        "invalid_range_action",
        "invalid_geometry",
        "missing_svg_asset",
        "unsafe_svg_asset",
    ] {
        assert!(
            codes.contains(expected),
            "missing expected diagnostic `{expected}` in {codes:?}"
        );
    }

    // 3. Max depth (16) and max node count (512) bounds.
    let mut deep = ViewNode::Line {
        x1: 0.0,
        y1: 0.0,
        x2: 10.0,
        y2: 0.0,
        width: 1.0,
        color: Color::White,
    };
    for _ in 0..17 {
        deep = ViewNode::Flow {
            id: None,
            direction: FlowDirection::Column,
            layout_direction: None,
            align: None,
            compact_below: None,
            gap: None,
            padding: None,
            padding_start: None,
            padding_end: None,
            background: None,
            children: vec![deep],
        };
    }
    let deep_errs = validate_workbench_view("assets/deep.json", &deep, &base_ctx).unwrap_err();
    assert!(deep_errs.iter().any(|d| d.code == "max_depth"));

    let many = ViewNode::Flow {
        id: None,
        direction: FlowDirection::Column,
        layout_direction: None,
        align: None,
        compact_below: None,
        gap: None,
        padding: None,
        padding_start: None,
        padding_end: None,
        background: None,
        children: (0..520)
            .map(|_| ViewNode::Line {
                x1: 0.0,
                y1: 0.0,
                x2: 1.0,
                y2: 0.0,
                width: 1.0,
                color: Color::White,
            })
            .collect(),
    };
    let many_errs = validate_workbench_view("assets/many.json", &many, &base_ctx).unwrap_err();
    assert!(many_errs.iter().any(|d| d.code == "max_nodes"));
}

#[test]
fn decor_nodes_validate_and_reject_interactive_or_unknown_fields() {
    let valid: Vec<DecorNode> = assert_decode_exact(
        r#"[
            {"kind":"line","x1":0.0,"y1":0.0,"x2":10.0,"y2":20.0,"width":2.0,"color":"accent"},
            {"kind":"arc","center":[50.0,50.0],"radius":30.0,"start_deg":0.0,"sweep_deg":180.0,"width":4.0,"color":"white"},
            {"kind":"circle","center":[50.0,50.0],"radius":6.0,"fill":"accent"},
            {"kind":"polyline","points":[[0.0,0.0],[10.0,10.0],[20.0,0.0]],"width":1.5,"color":"muted","closed":false}
        ]"#,
    );
    assert!(validate_decor_nodes(&valid).is_ok());

    // Interactive button or extra action fields are strictly rejected.
    assert!(
        serde_json::from_str::<DecorNode>(
            r#"{"kind":"button","id":"evil","action":"toggle_playback"}"#
        )
        .is_err()
    );
    assert!(
        serde_json::from_str::<DecorNode>(
            r#"{"kind":"line","x1":0.0,"y1":0.0,"x2":1.0,"y2":1.0,"width":1.0,"color":"white","action":"toggle_playback"}"#
        )
        .is_err()
    );
}

#[test]
fn decor_clock_ccw_arc_asset_paths_and_simultaneous_viewport_rules() {
    // DecorClock pure math.
    assert_eq!(DecorClock::Static.angle_deg(10.0, 0.5), 0.0);
    let spin = DecorClock::EffectivePlaybackTime { period_secs: 2.0 };
    assert!((spin.angle_deg(0.5, 0.0) - 90.0).abs() < 1e-4);
    assert!((spin.angle_deg(2.5, 0.0) - 90.0).abs() < 1e-4);
    let arm = DecorClock::MediaPosition {
        start_deg: -15.0,
        end_deg: 25.0,
    };
    assert!((arm.angle_deg(0.0, 0.0) - (-15.0)).abs() < 1e-4);
    assert!((arm.angle_deg(0.0, 0.5) - 5.0).abs() < 1e-4);
    assert!((arm.angle_deg(0.0, 1.5) - 25.0).abs() < 1e-4);

    // Counter-clockwise arc and full-circle arc.
    let ccw = ArcSpec {
        center: [100.0, 100.0],
        radius: 50.0,
        start_deg: 45.0,
        sweep_deg: -270.0,
        width: 6.0,
    };
    assert!(ccw.hit_test([100.0, 50.0], 16.0)); // top = 270 deg -> ccw delta = 135 deg -> 0.5
    let mid = ccw.sample_drag([100.0, 50.0], 0.0, None);
    assert!((mid.ratio - 0.5).abs() < 1e-6);
    assert!(!ccw.hit_test([100.0, 150.0], 16.0)); // bottom gap

    let full = ArcSpec {
        center: [100.0, 100.0],
        radius: 50.0,
        start_deg: 0.0,
        sweep_deg: 360.0,
        width: 6.0,
    };
    assert!(full.hit_test([100.0, 150.0], 16.0));
    let q = full.sample_drag([100.0, 150.0], 0.0, None);
    assert!((q.ratio - 0.25).abs() < 1e-6);

    // Asset path edge cases.
    assert!(is_safe_asset_path("assets/views/main.v1.json", ".json"));
    for bad in [
        "assets/CON.svg",
        "assets/sub/NUL.json",
        "assets/a..svg",
        "assets/.svg",
        "/assets/ok.svg",
        "assets//ok.svg",
        "assets/ok.SVG",
        "https://example.com/a.svg",
    ] {
        assert!(
            !is_safe_asset_path(bad, ".svg"),
            "expected rejection for {bad}"
        );
    }

    // Pages allowing 1 viewport per mutually exclusive page passes; outer + inner fails;
    // interactive button inside Region.fallback fails.
    let ctx = WorkbenchValidationContext::default();
    let exclusive_pages = ViewNode::Pages {
        id: None,
        start: "a".into(),
        children: vec![
            ViewNode::Flow {
                id: Some("a".into()),
                direction: FlowDirection::Column,
                layout_direction: None,
                align: None,
                compact_below: None,
                gap: None,
                padding: None,
                padding_start: None,
                padding_end: None,
                background: None,
                children: vec![ViewNode::Viewport { id: "vp_a".into() }],
            },
            ViewNode::Flow {
                id: Some("b".into()),
                direction: FlowDirection::Column,
                layout_direction: None,
                align: None,
                compact_below: None,
                gap: None,
                padding: None,
                padding_start: None,
                padding_end: None,
                background: None,
                children: vec![ViewNode::Viewport { id: "vp_b".into() }],
            },
        ],
    };
    assert!(validate_workbench_view("assets/ok.json", &exclusive_pages, &ctx).is_ok());

    let outer_plus_inner = ViewNode::Flow {
        id: None,
        direction: FlowDirection::Column,
        layout_direction: None,
        align: None,
        compact_below: None,
        gap: None,
        padding: None,
        padding_start: None,
        padding_end: None,
        background: None,
        children: vec![
            ViewNode::Viewport {
                id: "vp_outer".into(),
            },
            exclusive_pages,
            ViewNode::Region {
                id: "r1".into(),
                fallback: vec![ViewNode::Button {
                    source: None,
                    folder_target: None,
                    subtitle: None,
                    badge: None,
                    show_progress: false,
                    id: "bad_btn".into(),
                    action: ViewAction::TogglePlayback,
                    target: None,
                    label: None,
                    image: None,
                    shape: None,
                    fill: None,
                    foreground: None,
                    icon: None,
                }],
            },
        ],
    };
    let errs = validate_workbench_view("assets/bad2.json", &outer_plus_inner, &ctx).unwrap_err();
    let codes: BTreeSet<_> = errs.iter().map(|d| d.code).collect();
    assert!(codes.contains("duplicate_viewport"));
    assert!(codes.contains("interactive_in_region"));
}

#[test]
fn validator_forbids_slot_in_auxiliary_and_recursive_region_or_template_nesting() {
    let base_ctx = WorkbenchValidationContext::default();
    let aux_ctx = WorkbenchValidationContext {
        role: super::WorkbenchRole::Auxiliary,
        ..WorkbenchValidationContext::default()
    };

    // [UI-1] Component-slot / auxiliary views cannot declare `ViewNode::Slot` (blocks cycles).
    let aux_slot = ViewNode::Flow {
        id: None,
        direction: FlowDirection::Column,
        layout_direction: None,
        align: None,
        compact_below: None,
        gap: None,
        padding: None,
        padding_start: None,
        padding_end: None,
        background: None,
        children: vec![ViewNode::Slot {
            id: "nested_slot".into(),
            accept: "media.tools".into(),
        }],
    };
    let errs = validate_workbench_view("assets/slot.json", &aux_slot, &aux_ctx).unwrap_err();
    assert!(errs.iter().any(|d| d.code == "auxiliary_slot_forbidden"));

    // [UI-8a] `Region.fallback` forbids nested `Region`, `Canvas`, `Flow`, and `Pages`.
    let bad_region_fallback = ViewNode::Region {
        id: "outer_region".into(),
        fallback: vec![
            ViewNode::Region {
                id: "inner_region".into(),
                fallback: Vec::new(),
            },
            ViewNode::Canvas {
                id: None,
                size: [100.0, 100.0],
                background: None,
                children: Vec::new(),
            },
            ViewNode::Flow {
                id: None,
                direction: FlowDirection::Row,
                layout_direction: None,
                align: None,
                compact_below: None,
                gap: None,
                padding: None,
                padding_start: None,
                padding_end: None,
                background: None,
                children: Vec::new(),
            },
            ViewNode::Pages {
                id: None,
                start: "p1".into(),
                children: vec![ViewNode::Text {
                    id: Some("p1".into()),
                    bind: None,
                    value: Some("hi".into()),
                    message_key: None,
                    format: None,
                    center: None,
                    foreground: None,
                    font_size: None,
                }],
            },
        ],
    };
    let fb_errs =
        validate_workbench_view("assets/fb.json", &bad_region_fallback, &base_ctx).unwrap_err();
    let fb_codes: BTreeSet<_> = fb_errs.iter().map(|d| d.code).collect();
    assert!(fb_codes.contains("nested_region_forbidden"));
    assert!(fb_codes.contains("container_in_region"));

    // Leaf decorative nodes inside `Region.fallback` remain valid.
    let ok_region_fallback = ViewNode::Region {
        id: "ok_region".into(),
        fallback: vec![
            ViewNode::Line {
                x1: 0.0,
                y1: 0.0,
                x2: 10.0,
                y2: 10.0,
                width: 2.0,
                color: Color::Accent,
            },
            ViewNode::Text {
                id: None,
                bind: None,
                value: Some("Fallback".into()),
                message_key: None,
                format: None,
                center: None,
                foreground: None,
                font_size: None,
            },
        ],
    };
    assert!(validate_workbench_view("assets/ok_fb.json", &ok_region_fallback, &base_ctx).is_ok());

    // [UI-8b] Repeating `list.item` / `grid.item` forbids `List`, `Grid`, `Pages`, and `Slot`.
    let leaf_btn = |id: &str| ViewNode::Button {
        source: None,
        folder_target: None,
        subtitle: None,
        badge: None,
        show_progress: false,
        id: id.into(),
        action: ViewAction::PlayEntry,
        target: None,
        label: Some(TextSpec {
            bind: Some(ViewBinding::ItemName),
            value: None,
            message_key: None,
        }),
        image: None,
        shape: None,
        fill: None,
        foreground: None,
        icon: None,
    };
    let nested_in_item = ViewNode::List {
        source: None,
        title: None,
        id: "outer_list".into(),
        bind: ViewBinding::MediaSources,
        item: Box::new(ViewNode::Flow {
            id: None,
            direction: FlowDirection::Column,
            layout_direction: None,
            align: None,
            compact_below: None,
            gap: None,
            padding: None,
            padding_start: None,
            padding_end: None,
            background: None,
            children: vec![
                ViewNode::List {
                    source: None,
                    title: None,
                    id: "inner_list".into(),
                    bind: ViewBinding::SourceEntries,
                    item: Box::new(leaf_btn("b1")),
                },
                ViewNode::Grid {
                    source: None,
                    title: None,
                    max_rows: None,
                    id: "inner_grid".into(),
                    bind: ViewBinding::SourceEntries,
                    min_column_width: 120.0,
                    gap: 8.0,
                    prefetch_rows: None,
                    item: Box::new(leaf_btn("b2")),
                },
                ViewNode::Pages {
                    id: None,
                    start: "p1".into(),
                    children: vec![ViewNode::Text {
                        id: Some("p1".into()),
                        bind: None,
                        value: Some("page".into()),
                        message_key: None,
                        format: None,
                        center: None,
                        foreground: None,
                        font_size: None,
                    }],
                },
                ViewNode::Slot {
                    id: "item_slot".into(),
                    accept: "media.tools".into(),
                },
            ],
        }),
    };
    let item_errs =
        validate_workbench_view("assets/item.json", &nested_in_item, &base_ctx).unwrap_err();
    let item_codes: BTreeSet<_> = item_errs.iter().map(|d| d.code).collect();
    assert!(item_codes.contains("collection_in_template"));
    assert!(item_codes.contains("pages_in_template"));
    assert!(item_codes.contains("slot_in_template"));

    // Non-nested `Flow` item template inside `List` remains valid.
    let ok_item = ViewNode::List {
        source: None,
        title: None,
        id: "ok_list".into(),
        bind: ViewBinding::SourceEntries,
        item: Box::new(ViewNode::Flow {
            id: None,
            direction: FlowDirection::Row,
            layout_direction: None,
            align: None,
            compact_below: None,
            gap: Some(6.0),
            padding: None,
            padding_start: None,
            padding_end: None,
            background: None,
            children: vec![leaf_btn("ok_btn")],
        }),
    };
    assert!(validate_workbench_view("assets/ok_item.json", &ok_item, &base_ctx).is_ok());
}

#[test]
fn component_authority_is_derived_for_each_contribution() {
    let mut manifest: crate::v2::Manifest = serde_json::from_str(r#"{
        "id":"test.time", "name":"Timer", "version":"1.0.0",
        "api_version":"0.1.2", "protocol":2, "abi":2, "entry":"plugin.wasm",
        "permissions":["ui_overlay"], "subscribe_events":["component_use"],
        "component_slots":[{"id":"tools","slot_kind":"media.tools","view":"assets/watch-tools.json","title":"Tools"}],
        "commands":[{"id":"reset","title":"Reset"},{"id":"toggle_hud","title":"HUD"},{"id":"copy_summary","title":"Private"}]
    }"#).unwrap();
    manifest.validate().unwrap();
    let fixture = r#"{"kind":"flow","direction":"row","children":[
        {"kind":"component_value","id":"elapsed","field":"watched_ms","format":"duration_ms"},
        {"kind":"button","id":"restart","action":"invoke_component_command","target":"reset","label":{"value":"Reset"}},
        {"kind":"component_switch","id":"hud","field":"hud_enabled","target":"toggle_hud","presentation":"overlay","label":{"value":"HUD"}}
    ]}"#;
    let check = |text: &str, role: WorkbenchRole| {
        let doc: WorkbenchViewDoc = assert_decode_exact(text);
        doc.validate(
            "assets/watch-tools.json",
            &WorkbenchValidationContext {
                role,
                ..Default::default()
            },
        )
    };
    let scope = check(fixture, manifest.component_role()).unwrap();
    assert_eq!(scope.component.commands.len(), 2);
    assert!(!scope.component.commands.contains_key("copy_summary"));
    assert_eq!(
        scope.component.fields["watched_ms"],
        ComponentField::DurationMs
    );
    for role in [WorkbenchRole::Main, WorkbenchRole::Auxiliary] {
        assert!(check(fixture, role).is_err());
    }
    for bad in [
        fixture.replace("\"reset\"", "\"private\""),
        fixture.replace("\"reset\"", "\"foreign.reset\""),
        fixture.replace("watched_ms", "hud_enabled"),
        fixture.replace("toggle_hud", "reset"),
        format!(r#"{{"kind":"region","id":"r","fallback":[{fixture}]}}"#),
    ] {
        let diagnostics = check(&bad, manifest.component_role()).unwrap_err();
        assert!(
            diagnostics
                .iter()
                .all(|d| d.file == "assets/watch-tools.json" && d.path.starts_with("root"))
        );
    }
    manifest
        .permissions
        .retain(|g| *g != crate::v2::Capability::UiOverlay);
    assert!(check(fixture, manifest.component_role()).is_err());
    manifest.permissions.push(crate::v2::Capability::UiOverlay);
    manifest.api_version = Some("0.1.1".into());
    assert!(manifest.validate().is_err());
    assert!(check(fixture, manifest.component_role()).is_err());
    manifest.api_version = Some(crate::PLUGIN_API_VERSION.into());
    manifest.subscribe_events.clear();
    assert!(check(fixture, manifest.component_role()).is_err());
}

fn playback_scope(raw: &str, role: WorkbenchRole) -> DerivedWorkbenchScope {
    let ctx = WorkbenchValidationContext {
        role,
        ..Default::default()
    };
    let doc: WorkbenchViewDoc = assert_decode_exact(raw);
    for old in [None, Some("0.0.3"), Some("0.1.2"), Some("invalid")] {
        let errors = doc
            .validate_for_api("assets/main.json", &ctx, old)
            .unwrap_err();
        assert_eq!(errors[0].code, "playback_api_version", "{raw}");
    }
    doc.validate_for_api("assets/main.json", &ctx, Some("0.1.3"))
        .unwrap()
}

#[track_caller]
fn reject_playback(raw: &str, role: WorkbenchRole, code: &str) {
    let ctx = WorkbenchValidationContext {
        role,
        ..Default::default()
    };
    let doc: WorkbenchViewDoc = assert_decode_exact(raw);
    let errors = doc
        .validate_for_api("assets/main.json", &ctx, Some("0.1.3"))
        .unwrap_err();
    assert!(errors.iter().any(|e| e.code == code), "{raw}: {errors:?}");
}

#[test]
fn playback_readouts_and_direct_buttons_each_require_the_declared_api() {
    let check = |raw: &str| playback_scope(raw, WorkbenchRole::Main);
    for (key, binding) in [
        ("playback.duration", ViewBinding::PlaybackDuration),
        ("playback.paused", ViewBinding::PlaybackPaused),
        ("playback.buffering", ViewBinding::PlaybackBuffering),
        ("playback.seekable", ViewBinding::PlaybackSeekable),
        ("playback.volume", ViewBinding::PlaybackVolume),
        ("playback.muted", ViewBinding::PlaybackMuted),
        ("playback.mode", ViewBinding::PlaybackMode),
        ("playback.variant", ViewBinding::PlaybackVariant),
        ("playback.group_progress", ViewBinding::GroupProgress),
        ("media.creator", ViewBinding::MediaCreator),
        ("media.collection", ViewBinding::MediaCollection),
        ("audio.codec", ViewBinding::AudioCodec),
        ("audio.sample_rate", ViewBinding::AudioSampleRate),
        ("audio.channels", ViewBinding::AudioChannels),
        ("audio.bit_depth", ViewBinding::AudioBitDepth),
        ("audio.bitrate", ViewBinding::AudioBitrate),
        ("audio.format", ViewBinding::AudioFormat),
    ] {
        let scope = check(&format!(r#"{{"kind":"text","bind":"{key}"}}"#));
        assert_eq!(scope.bindings, BTreeSet::from([binding]));
        assert_eq!(binding.as_str(), key);
        assert_eq!(serde_json::to_value(binding).unwrap(), key);
    }
    for (key, action) in [
        ("open_previous", ViewAction::OpenPrevious),
        ("open_next", ViewAction::OpenNext),
        ("toggle_mute", ViewAction::ToggleMute),
        ("cycle_playback_mode", ViewAction::CyclePlaybackMode),
    ] {
        let scope = check(&format!(
            r#"{{"kind":"button","id":"btn","action":"{key}"}}"#
        ));
        assert_eq!(scope.actions, BTreeSet::from([action]));
        assert_eq!(action.as_str(), key);
    }
}

#[test]
fn volume_requires_a_paired_bar_range_and_keeps_existing_layout_limits() {
    let range = r#"{"kind":"range","id":"level","bind":"playback.volume","action":"set_volume",
        "step":1,"shape":{"kind":"bar","width":128,"height":8},"label":{"bind":"playback.muted"}}"#;
    let check = |raw: &str| {
        let doc: WorkbenchViewDoc = assert_decode_exact(raw);
        doc.validate_for_api(
            "assets/main.json",
            &WorkbenchValidationContext::default(),
            Some("0.1.3"),
        )
    };
    let scope = check(range).unwrap();
    assert_eq!(scope.actions, BTreeSet::from([ViewAction::SetVolume]));
    assert_eq!(
        scope.bindings,
        BTreeSet::from([ViewBinding::PlaybackVolume, ViewBinding::PlaybackMuted])
    );
    let aux = WorkbenchValidationContext {
        role: WorkbenchRole::Auxiliary,
        ..WorkbenchValidationContext::default()
    };
    let readout: WorkbenchViewDoc =
        assert_decode_exact(r#"{"kind":"text","bind":"playback.muted"}"#);
    assert!(readout.validate("assets/aux.json", &aux).is_ok());
    for control in [
        range,
        r#"{"kind":"button","id":"mute","action":"toggle_mute"}"#,
    ] {
        let doc: WorkbenchViewDoc = assert_decode_exact(control);
        let errors = doc.validate("assets/aux.json", &aux).unwrap_err();
        assert_eq!(errors[0].code, "playback_control_context");
        let list =
            format!(r#"{{"kind":"list","id":"tracks","bind":"source.entries","item":{control}}}"#);
        assert_eq!(
            check(&list).unwrap_err()[0].code,
            "playback_control_context"
        );
    }
    assert!(check(&range.replace(r#""step":1"#, r#""step":200"#)).is_ok());
    assert_eq!(
        check(&range.replace(r#""step":1"#, r#""step":201"#)).unwrap_err()[0].code,
        "invalid_geometry"
    );
    let seek = range
        .replace("playback.volume", "playback.position")
        .replace("set_volume", "seek_absolute");
    assert!(check(&seek).is_ok());
    let arc = range.replace(
        r#"{"kind":"bar","width":128,"height":8}"#,
        r#"{"kind":"arc","center":[64,64],"radius":32,"width":4,"start_deg":0,"sweep_deg":180}"#,
    );
    for (raw, code) in [
        (
            range.replace("set_volume", "seek_absolute"),
            "invalid_range_action",
        ),
        (
            range.replace("playback.volume", "playback.position"),
            "invalid_range_action",
        ),
        (
            range.replace("playback.volume", "playback.duration"),
            "invalid_range_binding",
        ),
        (arc, "invalid_range_shape"),
        (
            r#"{"kind":"button","id":"v","action":"set_volume"}"#.into(),
            "button_set_volume",
        ),
        (
            r#"{"kind":"button","id":"n","action":"open_next","target":"track"}"#.into(),
            "unexpected_action_target",
        ),
        (
            format!(r#"{{"kind":"region","id":"r","fallback":[{range}]}}"#),
            "interactive_in_region",
        ),
    ] {
        let errors = check(&raw).unwrap_err();
        assert!(errors.iter().any(|e| e.code == code), "{raw}: {errors:?}");
    }
}

#[test]
fn workbench_action_names_match_wire_values() {
    for action in [
        ViewAction::InvokeComponentCommand,
        ViewAction::SeekAbsolute,
        ViewAction::TogglePlayback,
        ViewAction::OpenPrevious,
        ViewAction::OpenNext,
        ViewAction::ToggleMute,
        ViewAction::CyclePlaybackMode,
        ViewAction::SetVolume,
        ViewAction::ChooseVariant,
        ViewAction::ChoosePlaybackMode,
        ViewAction::PlayGroup,
        ViewAction::PlayFromBeginning,
        ViewAction::ResumeEntry,
        ViewAction::QueueNext,
        ViewAction::ReplaceQueue,
        ViewAction::RetryStream,
        ViewAction::CancelGroup,
        ViewAction::ToggleFullscreen,
        ViewAction::OpenAuxiliary,
        ViewAction::BrowseSource,
        ViewAction::OpenEntry,
        ViewAction::PlayEntry,
        ViewAction::EntryActions,
        ViewAction::ChooseSubtitle,
        ViewAction::TranslateTrack,
        ViewAction::NavigateBack,
        ViewAction::NavigateTo,
    ] {
        assert_eq!(serde_json::to_value(action).unwrap(), action.as_str());
    }
}

#[test]
fn playback_text_formats_match_the_binding_without_restricting_existing_readouts() {
    let cases: &[(&str, &[&str])] = &[
        ("playback.duration", &["time", "plain"]),
        ("playback.volume", &["percent", "plain"]),
        ("playback.paused", &["plain"]),
        ("playback.buffering", &["plain"]),
        ("playback.seekable", &["plain"]),
        ("playback.muted", &["plain"]),
        ("playback.mode", &["plain"]),
        ("playback.variant", &["plain"]),
        ("playback.group_progress", &["plain"]),
        ("media.creator", &["plain"]),
        ("media.collection", &["plain"]),
        ("audio.codec", &["plain"]),
        ("audio.sample_rate", &["plain"]),
        ("audio.channels", &["plain"]),
        ("audio.bit_depth", &["plain"]),
        ("audio.bitrate", &["plain"]),
        ("audio.format", &["plain"]),
        ("playback.position", &["time", "percent", "speed", "plain"]),
    ];
    for &(key, allowed) in cases {
        for format in ["time", "percent", "speed", "plain"] {
            let doc: WorkbenchViewDoc = assert_decode_exact(&format!(
                r#"{{"kind":"text","bind":"{key}","format":"{format}"}}"#
            ));
            let result = doc.validate("assets/main.json", &WorkbenchValidationContext::default());
            if allowed.contains(&format) {
                assert!(result.is_ok(), "{key} {format}: {result:?}");
            } else {
                let errors = result.unwrap_err();
                assert_eq!(errors[0].path, "root.format");
                assert_eq!(errors[0].code, "invalid_playback_format");
            }
        }
    }
}

fn entry_list(item: &str) -> String {
    format!(r#"{{"kind":"list","id":"rows","bind":"source.entries","item":{item}}}"#)
}

fn component_role() -> WorkbenchRole {
    WorkbenchRole::Component {
        commands: BTreeSet::new(),
        can_run: true,
        overlay: true,
    }
}

#[test]
fn entry_metadata_requires_an_entry_template_in_text_and_button_labels() {
    use WorkbenchRole::Main;
    for (key, binding) in [
        ("item.creator", ViewBinding::ItemCreator),
        ("item.collection", ViewBinding::ItemCollection),
        (
            "item.unavailable_reason",
            ViewBinding::ItemUnavailableReason,
        ),
    ] {
        let text = format!(r#"{{"kind":"text","bind":"{key}","format":"plain"}}"#);
        assert_eq!(binding.as_str(), key);
        for format in ["time", "percent", "speed"] {
            reject_playback(
                &entry_list(&text.replace("plain", format)),
                Main,
                "invalid_playback_format",
            );
        }
        let button = format!(
            r#"{{"kind":"button","id":"open","action":"open_entry","label":{{"bind":"{key}"}}}}"#
        );
        for node in [text, button] {
            reject_playback(&node, Main, "item_binding_outside_template");
            let grid = format!(
                r#"{{"kind":"grid","id":"tiles","min_column_width":96,"bind":"source.entries","item":{node}}}"#
            );
            for rows in [entry_list(&node), grid] {
                let scope = playback_scope(&rows, Main);
                assert_eq!(
                    scope.bindings,
                    BTreeSet::from([ViewBinding::SourceEntries, binding])
                );
                reject_playback(
                    &rows.replace("source.entries", "media.sources"),
                    Main,
                    "entry_binding_context",
                );
            }
        }
    }
}

#[test]
fn playback_actions_reject_wrong_targets_roles_and_repeated_global_controls() {
    use ViewAction::*;
    use WorkbenchRole::{Auxiliary, Main};
    for action in [
        ChooseVariant,
        ChoosePlaybackMode,
        PlayGroup,
        PlayFromBeginning,
        ResumeEntry,
        QueueNext,
        ReplaceQueue,
        RetryStream,
        CancelGroup,
    ] {
        let key = action.as_str();
        let button = format!(r#"{{"kind":"button","id":"btn","action":"{key}"}}"#);
        assert_eq!(
            playback_scope(&button, Main).actions,
            BTreeSet::from([action])
        );
        reject_playback(&button, Auxiliary, "playback_control_context");
        if matches!(
            action,
            ReplaceQueue | QueueNext | PlayGroup | CancelGroup | RetryStream
        ) {
            reject_playback(&button, component_role(), "playback_control_context");
        }
        let rows = entry_list(&button);
        if matches!(
            action,
            PlayGroup | PlayFromBeginning | ResumeEntry | QueueNext
        ) {
            assert_eq!(
                playback_scope(&rows, Main).actions,
                BTreeSet::from([action])
            );
        } else {
            reject_playback(&rows, Main, "playback_control_context");
        }
        reject_playback(
            &rows.replace("source.entries", "media.sources"),
            Main,
            "playback_control_context",
        );
        let targeted =
            format!(r#"{{"kind":"button","id":"btn","action":"{key}","target":"unknown"}}"#);
        let code = if matches!(action, PlayGroup | PlayFromBeginning | ResumeEntry) {
            "unknown_page_target"
        } else {
            "unexpected_action_target"
        };
        reject_playback(&targeted, Main, code);
    }
}

#[test]
fn host_media_nodes_require_declared_api_and_valid_surface() {
    use ViewBinding::*;
    use WorkbenchRole::{Auxiliary, Main};
    for (kind, binding) in [
        ("audio_levels", AudioLevels),
        ("audio_spectrum", AudioSpectrum),
        ("timed_text", TimedText),
        ("playback_list", PlaybackList),
        ("media_cover", MediaCover),
    ] {
        let size = if binding == MediaCover {
            r#","size":160"#
        } else {
            ""
        };
        let node = format!(r#"{{"kind":"{kind}","id":"media"{size}}}"#);
        let scope = playback_scope(&node, Main);
        assert_eq!(scope.bindings, BTreeSet::from([binding]));
        assert_eq!(serde_json::to_value(binding).unwrap(), binding.as_str());
        let media_view = matches!(binding, AudioLevels | AudioSpectrum | TimedText);
        let code = if media_view {
            "media_view_context"
        } else {
            "playback_node_context"
        };
        for bad in [
            entry_list(&node),
            format!(r#"{{"kind":"canvas","size":[200,200],"children":[{node}]}}"#),
            format!(r#"{{"kind":"region","id":"r","fallback":[{node}]}}"#),
        ] {
            reject_playback(&bad, Main, code);
        }
        if binding == PlaybackList {
            reject_playback(&node, Auxiliary, "playlist_context");
        } else {
            assert_eq!(playback_scope(&node, Auxiliary).bindings, scope.bindings);
        }
        if binding != MediaCover {
            let code = if media_view {
                "media_view_context"
            } else {
                "playlist_context"
            };
            reject_playback(&node, component_role(), code);
            let other = node.replace(r#""media""#, r#""second""#);
            let duplicate = format!(r#"{{"kind":"flow","children":[{node},{other}]}}"#);
            reject_playback(&duplicate, Main, code);
        }
        assert!(
            serde_json::from_str::<WorkbenchViewDoc>(&format!(
                r#"{{"kind":"{kind}","id":"media"{size},"url":"https://invalid.example"}}"#
            ))
            .is_err()
        );
    }
    let cover = |size| format!(r#"{{"kind":"media_cover","id":"cover","size":{size}}}"#);
    playback_scope(&cover(16), Main);
    for size in [0, 15, 161] {
        reject_playback(&cover(size), Main, "cover_size");
    }
}

#[test]
fn host_surface_bindings_are_reserved_and_never_generic_inputs() {
    use WorkbenchRole::Main;
    for bind in [
        "audio.levels",
        "audio.spectrum",
        "playback.timed_text",
        "playback.list",
        "media.cover",
    ] {
        for raw in [
            format!(r#"{{"kind":"text","bind":"{bind}"}}"#),
            format!(
                r#"{{"kind":"button","id":"b","label":{{"bind":"{bind}"}},"action":"toggle_playback"}}"#
            ),
        ] {
            reject_playback(&raw, Main, "invalid_text_binding");
        }
        let image = format!(
            r#"{{"kind":"button","id":"b","image":{{"bind":"{bind}"}},"action":"open_entry"}}"#
        );
        reject_playback(&entry_list(&image), Main, "invalid_image_binding");
        let collection = entry_list(r#"{"kind":"text","bind":"item.name"}"#);
        reject_playback(
            &collection.replace("source.entries", bind),
            Main,
            "invalid_collection_binding",
        );
        let range = format!(
            r#"{{"kind":"range","id":"r","bind":"{bind}","action":"seek_absolute","step":1,"shape":{{"kind":"bar","width":100,"height":4}}}}"#
        );
        reject_playback(&range, Main, "invalid_range_binding");
    }
}

#[test]
fn content_panel_is_single_and_only_in_the_main_layout() {
    let panel: ViewNode = assert_decode_exact(r#"{"kind":"content_panel","id":"surface"}"#);
    let context = WorkbenchValidationContext::default();
    let scope = validate_workbench_view("view", &panel, &context).unwrap();
    assert!(scope.has_content_panel && scope.slot_accepts.is_empty());
    for role in [
        WorkbenchRole::Auxiliary,
        WorkbenchRole::Component {
            commands: BTreeSet::new(),
            can_run: true,
            overlay: false,
        },
    ] {
        let c = WorkbenchValidationContext {
            role,
            ..Default::default()
        };
        assert!(validate_workbench_view("view", &panel, &c).is_err());
    }
    let pair: ViewNode = assert_decode_exact(
        r#"{"kind":"flow","direction":"row","children":[{"kind":"content_panel","id":"a"},{"kind":"content_panel","id":"b"}]}"#,
    );
    assert!(validate_workbench_view("view", &pair, &context).is_err());
}

#[test]
fn rtl_layout_fields_require_api_0_1_5_and_preserve_bidi_control_rejection() {
    let raw = r#"{
        "kind": "flow",
        "id": "rtl_bar",
        "direction": "row",
        "layout_direction": "rtl",
        "align": "start",
        "padding": 8.0,
        "padding_start": 16.0,
        "padding_end": 4.0,
        "children": [
            {"kind": "text", "id": "arabic_title", "value": "مشغل وسائط متكامل مع دعم التخطيط من اليمين إلى اليسار"}
        ]
    }"#;
    let doc: WorkbenchViewDoc = assert_decode_exact(raw);
    let ctx = WorkbenchValidationContext::default();

    for old in [None, Some("0.0.3"), Some("0.1.3"), Some("0.1.4")] {
        let errs = doc
            .validate_for_api("assets/rtl.json", &ctx, old)
            .unwrap_err();
        assert_eq!(errs[0].code, "workbench_ext_api_version");
    }
    let scope = doc
        .validate_for_api("assets/rtl.json", &ctx, Some("0.1.5"))
        .expect("API 0.1.5 accepts RTL layout extensions");
    assert!(scope.uses_workbench_ext);

    // Negative directional padding is rejected.
    let bad_pad: WorkbenchViewDoc = assert_decode_exact(
        r#"{"kind":"flow","direction":"row","padding_start":-2.0,"children":[]}"#,
    );
    assert!(bad_pad.validate("assets/rtl.json", &ctx).is_err());

    // Anti-spoofing red line: bidi control characters MUST STILL be rejected even in RTL flows!
    for ch in ['\u{202E}', '\u{2066}', '\u{2067}', '\u{200F}', '\u{061C}'] {
        let spoof_json = format!(
            r#"{{"kind":"flow","direction":"row","layout_direction":"rtl","children":[{{"kind":"text","value":"ok{}spoof"}}]}}"#,
            ch
        );
        let spoof: WorkbenchViewDoc = serde_json::from_str(&spoof_json).unwrap();
        let errs = spoof
            .validate_for_api("assets/spoof.json", &ctx, Some("0.1.5"))
            .unwrap_err();
        assert!(
            errs.iter().any(|d| d.code == "invalid_text_value"),
            "expected bidi control U+{:04X} rejection, got {errs:?}",
            ch as u32
        );
    }
}

#[test]
fn catalog_controls_require_new_api_and_declared_directories() {
    use serde_json::json;
    let ctx = WorkbenchValidationContext {
        source_ids: BTreeSet::from(["audio".into()]),
        ..Default::default()
    };
    let make = |n, source: &str| {
        let controls = (0..n).map(|i|json!({"kind":"search_field","id":format!("q{i}"), "placeholder":"Search", "target":"home","source":{"source_id":source,"folder_id":format!("season-{i}")}})).collect::<Vec<_>>();
        serde_json::from_value::<WorkbenchViewDoc>(json!({"kind":"pages","id":"catalog","start":"home","children":[
            {"kind":"flow","id":"home","direction":"column","children":controls},
            {"kind":"flow","id":"show","direction":"column","children":[
                {"kind":"source_filters","id":"filters"},{"kind":"sibling_picker","id":"seasons"},
                {"kind":"number_grid","id":"episodes","bind":"source.entries","target":"home"}
            ]},
            {"kind":"viewport","id":"player"}
        ]})).unwrap()
    };
    let check = |n, src, api| make(n, src).validate_for_api("view.json", &ctx, Some(api));
    check(4, "audio", "0.1.8").unwrap();
    assert!(check(4, "audio", "0.1.7").is_err());
    assert!(check(1, "missing", "0.1.8").is_err());
    assert!(check(5, "audio", "0.1.8").is_err());
}
