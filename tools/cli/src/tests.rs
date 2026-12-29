use super::*;
use std::path::Path;

fn fixtures() -> &'static Path {
    Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures"))
}

const MINIMAL: &str = r#"{
    "id":"studio.draft","name":"Draft","version":"0.0.1","protocol":2,
    "abi":2,"api_version":"0.0.9","entry":null,"preset":{"name":"Review"}
}"#;

fn manifest(text: &str) -> Result<&'static str, Diagnostic> {
    package::inspect(Path::new("."), text.as_bytes(), Mode::Lint).map(|(scope, _)| scope)
}

#[test]
fn the_public_compatibility_matrix_is_not_an_ordinary_version_comparison() {
    for version in [
        "0.0.3",
        "0.1.0",
        "0.1.8",
        "0.0.9",
        "0.0.10",
        PLUGIN_API_VERSION,
    ] {
        assert!(
            manifest(&MINIMAL.replace("0.0.9", version)).is_ok(),
            "{version}"
        );
    }
    for version in [
        "0.0.2", "0.0.4", "0.0.8", "0.0.11", "0.0.99", "0.1.9", "00.0.9",
    ] {
        let err = manifest(&MINIMAL.replace("0.0.9", version)).unwrap_err();
        assert_eq!(
            (err.field.as_str(), err.code),
            ("api_version", "IRIS-PLUGIN-002")
        );
    }
    let missing = MINIMAL.replace(r#""api_version":"0.0.9","#, "");
    assert_eq!(manifest(&missing).unwrap_err().field, "api_version");
    assert_eq!(
        manifest(&MINIMAL.replace("studio.draft", "Iris.fake"))
            .unwrap_err()
            .field,
        "id"
    );
    assert_eq!(
        manifest(&MINIMAL.replace(r#""abi":2"#, r#""abi":3"#))
            .unwrap_err()
            .field,
        "abi"
    );
}

#[test]
fn only_explicit_viewer_declarations_can_request_the_selected_resource() {
    let mut valid: Value = serde_json::from_str(MINIMAL).unwrap();
    valid["api_version"] = json!("0.0.10");
    valid["entry"] = json!("plugin.wasm");
    valid["permissions"] = json!(["read_selected_resource", "read_state"]);
    valid["viewer"] = json!({"experiment":1,"extensions":["a1"],"magic_hex":null});
    assert!(manifest(&valid.to_string()).is_ok());
    for (key, value, field) in [
        ("api_version", json!("0.1.8"), "api_version"),
        ("api_version", json!("0.0.9"), "api_version"),
        ("entry", Value::Null, "entry"),
        ("permissions", json!(["read_state"]), "permissions"),
        ("viewer", Value::Null, "viewer"),
        ("viewer", json!([1, ["a"], null]), "viewer"),
        ("viewer", json!({"extensions":["a"]}), "viewer"),
        (
            "viewer",
            json!({"experiment":2,"extensions":["a"]}),
            "viewer",
        ),
        (
            "viewer",
            json!({"experiment":1,"extensions":["a","a"]}),
            "viewer",
        ),
        (
            "viewer",
            json!({"experiment":1,"extensions":null,"magic_hex":"aa"}),
            "viewer",
        ),
        ("viewer", json!({"experiment":1,"magic_hex":"A0"}), "viewer"),
        (
            "viewer",
            json!({"experiment":1,"magic_hex":"000"}),
            "viewer",
        ),
        ("viewer", json!({"experiment":1,"extensions":[]}), "viewer"),
        (
            "viewer",
            json!({"experiment":1,"magic_hex":"aa","path":"private-content"}),
            "viewer",
        ),
    ] {
        let mut candidate = valid.clone();
        candidate[key] = value;
        let issue = manifest(&candidate.to_string()).unwrap_err();
        assert_eq!(issue.field, field, "{issue:?}");
        assert!(!issue.reason.contains("private-content"));
    }
    valid.as_object_mut().unwrap().remove("viewer");
    let issue = manifest(&valid.to_string()).unwrap_err();
    assert_eq!(issue.field, "permissions");
}

#[test]
fn reject_unknown_duplicate_and_malformed_fields_without_echoing_values() {
    let empty = MINIMAL.replacen(
        '{',
        r#"{"dependencies":[],"delivery_contracts":[],"viewport_gestures":{},"permissions":[],"#,
        1,
    );
    assert!(manifest(&empty).is_ok());
    for extra in [
        r#""unknown":"private-content","#,
        r#""unknown":[],"#,
        r#""unknown":{},"#,
        r#""\u0069d":"private-content","#,
        r#""permissions":["ui_theme","ui_theme"],"#,
    ] {
        let input = MINIMAL.replacen('{', &format!("{{{extra}"), 1);
        let diagnostic = manifest(&input).unwrap_err();
        assert!(
            !serde_json::to_string(&diagnostic)
                .unwrap()
                .contains("private-content")
        );
    }
    let syntax = manifest("{\n \"id\": }").unwrap_err();
    assert_eq!(syntax.position.unwrap().line, 2);
    let deep = format!("{}1{}", "[".repeat(33), "]".repeat(33));
    assert!(manifest(&deep).is_err());
}

#[test]
fn static_header_is_separate_from_the_unexecuted_script_body() {
    let source = include_str!("../tests/fixtures/action.js");
    assert_eq!(
        samples::javascript(source.as_bytes()).unwrap(),
        "script_declaration"
    );
    let viewer = r#"// @iris {"id":"demo.srt","contributes":{"viewers":[{"id":"blocks","extensions":["srt"],"intents":["view"]}]}}
export async function open(view) { return view }"#;
    assert!(samples::javascript(viewer.as_bytes()).is_ok());
    for invalid in [
        source.replace("activate", "open"),
        source.replace("commands", "command"),
        source.replace("sample.mark", "iris.privileged"),
        source.replace(r#"["sample.mark"]"#, r#"["sample.mark","sample.mark"]"#),
        viewer.replace(r#"["srt"]"#, r#"["../srt"]"#),
        source.replace(
            "\"contributes\"",
            "\"permissions\":[\"net_http\"],\"contributes\"",
        ),
    ] {
        assert!(
            samples::javascript(invalid.as_bytes()).is_err(),
            "{invalid}"
        );
    }
    let invalid = samples::javascript(b"// @iris {!\nexport function activate() {}").unwrap_err();
    assert!(invalid.position.unwrap().column > input::PREFIX.len());
}

#[test]
fn both_commands_follow_local_view_and_locale_references_without_modifying_inputs() {
    let board = fixtures().join("board");
    let script = fixtures().join("action.js");
    let manifest = board.join(MANIFEST);
    for command in ["check", "lint"] {
        for path in [&board, &manifest, &script] {
            let (code, report) = execute(vec![command.into(), path.as_os_str().into()]);
            assert_eq!(code, 0, "{report}");
            assert_eq!(report["ok"], true);
            assert_eq!(report["diagnostics"], json!([]));
            assert_eq!(report["api_version"], PLUGIN_API_VERSION);
        }
    }
    assert_eq!(
        std::fs::read(&script).unwrap(),
        include_bytes!("../tests/fixtures/action.js").as_slice()
    );
    assert_eq!(
        std::fs::read(&manifest).unwrap(),
        include_bytes!("../tests/fixtures/board/plugin.json").as_slice()
    );
}

#[test]
fn missing_references_name_the_failing_file_and_field_without_exposing_local_paths() {
    let root = fixtures().join("board");
    let mut cfg: Value =
        serde_json::from_str(include_str!("../tests/fixtures/board/plugin.json")).unwrap();
    let reject = |cfg: &Value| {
        package::inspect(&root, &serde_json::to_vec(cfg).unwrap(), Mode::Lint).unwrap_err()
    };
    cfg.as_object_mut().unwrap().remove("locales");
    let error = reject(&cfg);
    assert_eq!(error.file, "assets/main.json");
    assert_eq!(error.code, "missing_locale_key");
    assert!(error.field.starts_with("root.children[0]"), "{error:?}");
    cfg["workbench"]["view"] = json!("assets/absent.json");
    let error = reject(&cfg);
    assert_eq!(error.code, "IRIS-PLUGIN-004");
    assert_eq!(error.file, "assets/absent.json");
    assert_eq!(error.field, "view");
    cfg["workbench"]["view"] = json!("../outside.json");
    let error = reject(&cfg);
    assert_eq!(error.field, "workbench");
    assert!(!serde_json::to_string(&error).unwrap().contains("outside"));
}

#[test]
fn views_must_meet_their_own_declared_minimum_and_keep_controls_distinct() {
    let board = fixtures().join("board");
    let cfg = include_str!("../tests/fixtures/board/plugin.json");
    let previous = cfg.replace("0.0.9", "0.1.2");
    let error = package::inspect(&board, previous.as_bytes(), Mode::Check).unwrap_err();
    assert_eq!(error.file, "assets/main.json");
    assert_eq!(error.code, "playback_api_version");
    let supported = cfg.replace("0.0.9", "0.1.3");
    assert!(package::inspect(&board, supported.as_bytes(), Mode::Check).is_ok());

    let mut cfg: Value = serde_json::from_str(cfg).unwrap();
    cfg.as_object_mut().unwrap().remove("locales");
    cfg["workbench"]["view"] = json!("assets/duplicate.json");
    let error =
        package::inspect(fixtures(), &serde_json::to_vec(&cfg).unwrap(), Mode::Lint).unwrap_err();
    assert_eq!(error.code, "duplicate_id");
    assert_eq!(error.file, "assets/duplicate.json");
    assert!(error.field.starts_with("root.children[1]"));
}

#[test]
fn only_check_requires_the_declared_binary_to_have_been_built() {
    let root = fixtures().join("board");
    let input = MINIMAL.replace(r#""entry":null"#, r#""entry":"plugin.wasm""#);
    assert!(package::inspect(&root, input.as_bytes(), Mode::Lint).is_ok());
    let error = package::inspect(&root, input.as_bytes(), Mode::Check).unwrap_err();
    assert_eq!(error.file, "plugin.wasm");
    assert_eq!(error.field, "entry");
    assert_eq!(error.code, "IRIS-PLUGIN-004");
}

#[test]
fn a_workspace_requires_unique_slots_a_command_and_a_spoken_name() {
    let sample = r#"{"layout":["close","mark","restore"],"button":{"id":"mark","role":"button","label":"Mark","command":"bookmark.add"}}"#;
    assert_eq!(manifest(sample).unwrap(), "workspace_sample");
    for invalid in [
        sample.replace("\"close\"", "\"mark\""),
        sample.replace("Mark", "   "),
        sample.replace("Mark", r"\u202E"),
        sample.replace("bookmark.add", "bookmark.ad"),
        sample.replace("\"role\":\"button\"", "\"role\":\"image\""),
        sample.replace("\"layout\"", "\"permissions\":[],\"layout\""),
    ] {
        assert!(manifest(&invalid).is_err(), "{invalid}");
    }
}

#[test]
fn cli_results_are_machine_readable_with_distinct_usage_and_validation_status() {
    let run = |args: &[&str]| execute(args.iter().map(OsString::from).collect());
    assert_eq!(run(&["lint", "--fix"]).0, 2);
    let (code, report) = run(&["check", "https://example.invalid/x.js"]);
    assert_eq!(code, 2);
    assert_eq!(report["ok"], false);
    assert!(!report.to_string().contains("example.invalid"));
    let (code, report) = execute(vec![
        "lint".into(),
        fixtures().join("missing-script.js").into_os_string(),
    ]);
    assert_eq!(code, 1);
    assert_eq!(report["ok"], false);
    for key in ["file", "field", "code", "reason", "hint"] {
        assert!(report["diagnostics"][0][key].is_string(), "{key}");
    }
}
