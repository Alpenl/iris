use super::*;
use crate::v2::{Capability, HostCommand, HostEvent, Manifest, Reply};
use serde_json::{Value, from_value, json, to_value};
use std::collections::BTreeSet;

fn declaration() -> Value {
    json!({
        "id":"example.viewer", "name":"Sample", "version":"0.0.1",
        "api_version":"0.0.10", "protocol":2, "abi":2, "entry":"plugin.wasm",
        "permissions":["read_selected_resource"],
        "viewer":{"experiment":1,"extensions":["sample"]}
    })
}

fn valid_manifest(raw: Value) -> bool {
    from_value::<Manifest>(raw).is_ok_and(|m| m.validate_extended().is_ok())
}

#[test]
fn old_manifests_retain_their_shape_and_never_offer_bytes() {
    for api in ["0.0.3", "0.1.3", "0.1.8", "0.0.9", "0.0.10"] {
        let mut raw = declaration();
        raw.as_object_mut().unwrap().remove("viewer");
        raw["api_version"] = json!(api);
        raw["permissions"] = json!(["ui_sidebar"]);
        if api != "0.0.3" {
            raw["subscribe_events"] = json!(["content"]);
        }
        let m: Manifest = from_value(raw).unwrap();
        m.validate_extended().unwrap();
        assert!(!m.supports_viewer());
        assert!(to_value(m).unwrap().get("viewer").is_none());
    }
}

#[test]
fn explicit_experiment_requires_its_own_permission_module_and_api() {
    let manifest: Manifest = from_value(declaration()).unwrap();
    manifest.validate_extended().unwrap();
    assert!(manifest.supports_viewer());
    assert!(!manifest.supports_content());
    assert!(
        manifest
            .check_api_compatibility(crate::PLUGIN_API_VERSION)
            .is_compatible()
    );
    assert!(!manifest.check_api_compatibility("0.0.9").is_compatible());
    for api in ["0.0.3", "0.1.8", "0.0.9", "0.1.9"] {
        let mut raw = declaration();
        raw["api_version"] = json!(api);
        assert!(!valid_manifest(raw), "{api}");
    }
    for grants in [
        json!([]),
        json!(["ui_modal"]),
        json!(["read_local_files"]),
        json!(["read_selected_resource", "read_selected_resource"]),
    ] {
        let mut raw = declaration();
        raw["permissions"] = grants;
        assert!(!valid_manifest(raw));
    }
    let mut raw = declaration();
    raw.as_object_mut().unwrap().remove("viewer");
    assert!(!valid_manifest(raw));
    let mut raw = declaration();
    raw["entry"] = Value::Null;
    raw["preset"] = json!({"name":"No code"});
    assert!(!valid_manifest(raw));
}

#[test]
fn declaration_has_named_fields_and_bounded_canonical_selectors() {
    let mut legacy = declaration();
    legacy["permissions"] = json!([]);
    legacy["viewer"] = Value::Null;
    assert!(from_value::<Manifest>(legacy).is_err());
    for spec in [
        json!({"experiment":1,"extensions":[],"magic_hex":"00"}),
        json!({"experiment":1,"extensions":["0123456789abcdef"],"magic_hex":null}),
    ] {
        let mut raw = declaration();
        raw["viewer"] = spec.clone();
        let decoded: Manifest = from_value(raw).unwrap();
        decoded.validate_extended().unwrap();
        assert_eq!(to_value(decoded).unwrap()["viewer"], spec);
    }
    for spec in [
        Value::Null,
        json!([1, ["sample"], null]),
        json!({"extensions":["sample"]}),
        json!({"experiment":true,"extensions":["sample"]}),
        json!({"experiment":2,"extensions":["sample"]}),
        json!({"experiment":1,"extensions":[],"magic_hex":null}),
        json!({"experiment":1,"extensions":null,"magic_hex":"00"}),
        json!({"experiment":1,"extensions":["x","x"]}),
        json!({"experiment":1,"extensions":["x"],"path":"other"}),
        json!({"experiment":1,"extensions": (0..17).map(|n|n.to_string()).collect::<Vec<_>>() }),
    ] {
        let mut raw = declaration();
        raw["viewer"] = spec;
        assert!(!valid_manifest(raw));
    }
    for extension in ["", ".ext", "UP", "a/b", "路径", "a.b", "0123456789abcdefg"] {
        let mut raw = declaration();
        raw["viewer"]["extensions"] = json!([extension]);
        assert!(!valid_manifest(raw), "{extension}");
    }
    for magic in ["", "0", "aZ", "FF", " 0", "0x12", &"00".repeat(33)] {
        let mut raw = declaration();
        raw["viewer"]["magic_hex"] = json!(magic);
        assert!(!valid_manifest(raw), "{magic}");
    }
}

#[test]
fn matching_is_static_bounded_and_never_downgrades_a_declared_prefix() {
    let mut spec: ViewerSpec = from_value(declaration()["viewer"].clone()).unwrap();
    assert!(spec.matches(Some("SaMpLe"), &[]));
    assert!(!spec.matches(None, &[]));
    assert!(!spec.matches(Some("name.sample"), &[]));
    spec.magic_hex = Some("00af".into());
    assert_eq!(spec.prefix_len(), 2);
    assert!(spec.matches(None, &[0, 175, 1]));
    assert!(!spec.matches(Some("sample"), &[0]));
    assert!(!spec.matches(Some("sample"), &[0, 174]));
    spec.extensions.clear();
    spec.magic_hex = Some("ff".repeat(32));
    assert!(spec.matches(None, &[255; 32]));
    assert_eq!(to_value(&spec).unwrap()["extensions"], json!([]));
    spec.magic_hex = Some("ff".repeat(33));
    assert!(!spec.matches(None, &[255; 33]));
}

fn input() -> ViewerInput {
    ViewerInput {
        request_id: Id(11),
        size: WireU64(12),
        offset: WireU64(0),
        blob: Id(12),
        len: 12,
        locator: None,
    }
}

#[test]
fn byte_ranges_reject_truncation_overflow_and_invalid_handles() {
    let block = input();
    let read = |offset, len| ViewerResult::Read {
        offset: WireU64(offset),
        len,
    };
    assert!(read(6, 6).validate_for(&block).is_ok());
    for result in [read(0, 0), read(12, 1), read(6, 7), read(u64::MAX, 1)] {
        assert!(result.validate_for(&block).is_err());
    }
    let large = ViewerInput {
        size: WireU64(u64::MAX),
        ..input()
    };
    assert!(read(0, CHUNK_LIMIT as u32).validate_for(&large).is_ok());
    assert!(
        read(0, CHUNK_LIMIT as u32 + 1)
            .validate_for(&large)
            .is_err()
    );
    for invalid in [
        ViewerInput {
            request_id: Id(0),
            ..input()
        },
        ViewerInput {
            blob: Id(0),
            ..input()
        },
        ViewerInput {
            blob: Id(i64::MAX as u64 + 1),
            ..input()
        },
        ViewerInput {
            offset: WireU64(1),
            ..input()
        },
        ViewerInput {
            size: WireU64(0),
            ..input()
        },
        ViewerInput {
            locator: Some("a/b".into()),
            ..input()
        },
    ] {
        assert!(invalid.validate().is_err());
        assert!(read(0, 1).validate_for(&invalid).is_err());
    }
}

#[test]
fn window_wire_preserves_decimal_ids_and_only_the_current_viewer_grant() {
    let wire = json!({
        "event":"window", "window":"7", "generation":{"media":"0","seek":"0","context":"8"},
        "body":{"event":"viewer_input","input":{
            "request_id":"11","size":"12","offset":"0","blob":"12","len":12,"locator":null
        }}
    });
    let event: HostEvent<Value> = from_value(wire.clone()).unwrap();
    assert_eq!(to_value(&event).unwrap(), wire);
    let HostEvent::Window { body, .. } = event else {
        panic!("expected window")
    };
    let HostEvent::ViewerInput { input: current } = *body else {
        panic!("expected viewer input")
    };
    assert_eq!(current, input());
    let response = json!({"ok":[{
        "command":"viewer_result", "request_id":"11",
        "result":{"kind":"read", "offset":"6","len":6}
    }]});
    let reply: Reply<HostCommand> = from_value(response.clone()).unwrap();
    assert_eq!(to_value(&reply).unwrap(), response);
    let Reply::Ok { ok } = reply else {
        panic!("expected result")
    };
    assert_eq!(ok.len(), 1);
    assert!(ok[0].blobs().is_empty());
    assert!(ok[0].authorized(&BTreeSet::from([Capability::ReadSelectedResource])));
    assert!(!ok[0].authorized(&BTreeSet::from([
        Capability::UiModal,
        Capability::UiSidebar,
        Capability::ReadLocalFiles,
        Capability::ReadMediaAudio,
        Capability::MediaSource,
        Capability::MediaEnhance,
    ])));
    let mut invalid = wire;
    invalid["body"]["input"]["offset"] = json!(0);
    assert!(from_value::<HostEvent<Value>>(invalid).is_err());
    let mut invalid = response;
    invalid["ok"][0]["result"]["source"] = json!("other");
    assert!(from_value::<Reply<HostCommand>>(invalid).is_err());
    let mut large = input();
    large.size = WireU64(u64::MAX);
    large.offset = WireU64(9_007_199_254_740_993);
    large.validate().unwrap();
    let wire = to_value(&large).unwrap();
    assert_eq!(wire["offset"], "9007199254740993");
    assert_eq!(from_value::<ViewerInput>(wire).unwrap(), large);
}

#[test]
fn display_is_literal_nonblank_and_cannot_silently_change_a_target() {
    let block = ViewerInput {
        locator: Some("item-2".into()),
        ..input()
    };
    let sample = json!({
        "kind":"display","title":"标题","text":"a\nb\tc","locator":"item-2",
        "previous":"item-1","next":null
    });
    let display: ViewerResult = from_value(sample.clone()).unwrap();
    display.validate_for(&block).unwrap();
    assert_eq!(to_value(&display).unwrap(), sample);
    for (field, value) in [
        ("title", "\n".to_string()),
        ("title", "界".repeat(43)),
        ("text", " ".into()),
        ("text", "a\u{202e}b".into()),
        ("text", "a".repeat(32769)),
        ("locator", "other".into()),
        ("previous", "item-2".into()),
        ("next", "item-1".into()),
        ("next", "a".repeat(129)),
        ("next", "/dir".into()),
    ] {
        let mut bad = sample.clone();
        bad[field] = json!(value);
        assert!(
            from_value::<ViewerResult>(bad)
                .unwrap()
                .validate_for(&block)
                .is_err(),
            "{field}"
        );
    }
}
