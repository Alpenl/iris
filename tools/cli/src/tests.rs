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
    assert_eq!(error.file.as_ref(), "assets/main.json");
    assert_eq!(error.code, "missing_locale_key");
    assert!(error.field.starts_with("root.children[0]"), "{error:?}");
    cfg["workbench"]["view"] = json!("assets/absent.json");
    let error = reject(&cfg);
    assert_eq!(error.code, "IRIS-PLUGIN-004");
    assert_eq!(error.file.as_ref(), "assets/absent.json");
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
    assert_eq!(error.file.as_ref(), "assets/main.json");
    assert_eq!(error.code, "playback_api_version");
    let supported = cfg.replace("0.0.9", "0.1.3");
    assert!(package::inspect(&board, supported.as_bytes(), Mode::Check).is_ok());

    let mut cfg: Value = serde_json::from_str(cfg).unwrap();
    cfg.as_object_mut().unwrap().remove("locales");
    cfg["workbench"]["view"] = json!("assets/duplicate.json");
    let error =
        package::inspect(fixtures(), &serde_json::to_vec(&cfg).unwrap(), Mode::Lint).unwrap_err();
    assert_eq!(error.code, "duplicate_id");
    assert_eq!(error.file.as_ref(), "assets/duplicate.json");
    assert!(error.field.starts_with("root.children[1]"));
}

#[test]
fn only_check_requires_the_declared_binary_to_have_been_built() {
    let root = fixtures().join("board");
    let input = MINIMAL.replace(r#""entry":null"#, r#""entry":"plugin.wasm""#);
    assert!(package::inspect(&root, input.as_bytes(), Mode::Lint).is_ok());
    let error = package::inspect(&root, input.as_bytes(), Mode::Check).unwrap_err();
    assert_eq!(error.file.as_ref(), "plugin.wasm");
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

#[test]
fn hardening_regressions_cover_optional_headers_viewer_outputs_media_keys_and_icon_dedup() {
    // 1. optional_header rejects hidden or duplicate // @iris declarations in JSX/TSX bodies.
    assert!(
        samples::optional_header(
            "panel.tsx",
            "export function panel() {}\n// @iris {\"id\":\"demo.hidden\"}\n"
        )
        .is_err()
    );
    assert!(
        samples::optional_header(
            "panel.tsx",
            "// @iris {\"id\":\"demo.one\"}\n// @iris {\"id\":\"demo.two\"}\nexport function panel() {}\n"
        )
        .is_err()
    );

    // 2. Viewer script sandbox test enforces read_selected_resource AND passes when declared.
    let viewer_manifest = json!({
        "id": "demo.viewer", "name": "Viewer", "version": "0.0.1", "protocol": 2, "abi": 2,
        "api_version": "0.0.10", "entry": "plugin.js", "permissions": ["read_selected_resource"],
        "viewer": { "experiment": 1, "extensions": ["srt"] }
    });
    let viewer_ok = r#"export function open(view) { view.resource.readText(); return { title: "SRT", blocks: [{ kind: "text", text: "line 1\nline 2" }], controls: [] }; }"#;
    assert_eq!(
        sandbox::run_script_tests("plugin.js", &viewer_manifest, viewer_ok, None, None).unwrap()["ok"],
        true
    );
    let mut no_perm_viewer = viewer_manifest.clone();
    no_perm_viewer["permissions"] = json!([]);
    assert_eq!(
        sandbox::run_script_tests("plugin.js", &no_perm_viewer, viewer_ok, None, None)
            .unwrap_err()
            .field,
        "permissions"
    );

    // 3. Viewer blocks reject Bidi RLO (\u{202E}) and NUL (\0); panel rejects Bidi title & dup layout.
    for bad_viewer in [
        r#"export function open(view) { view.resource.readText(); return { title: "Ok", blocks: [{ kind: "text", text: "a\u202Eb" }], controls: [] }; }"#,
        r#"export function open(view) { view.resource.readText(); return { title: "Ok", blocks: [{ kind: "text", text: "a\u0000b" }], controls: [] }; }"#,
        r#"export function open(view) { view.resource.readText(); return { title: "Bad\u202E", blocks: [{ kind: "text", text: "ok" }], controls: [] }; }"#,
    ] {
        assert!(
            sandbox::run_script_tests("plugin.js", &viewer_manifest, bad_viewer, None, None)
                .is_err()
        );
    }
    let panel_manifest = json!({
        "id": "demo.panel", "name": "Panel", "version": "0.0.1", "protocol": 2, "abi": 2,
        "api_version": "0.0.10", "entry": "plugin.js", "permissions": ["ui_sidebar"]
    });
    for bad_panel in [
        r#"export function panel() { return { title: "Bad\u202E", controls: [{ id: "ok", role: "button", label: "Ok" }] }; }"#,
        r#"export function panel() { return { layout: ["ok", "ok"], controls: [{ id: "ok", role: "button", label: "Ok" }] }; }"#,
    ] {
        assert!(
            sandbox::run_script_tests("plugin.js", &panel_manifest, bad_panel, None, None).is_err()
        );
    }

    // 4. CliHostBridge rejects control/bidi media keys consistently instead of silent mismatch.
    let state_manifest = json!({
        "id": "demo.state", "name": "State", "version": "0.0.1", "protocol": 2, "abi": 2,
        "api_version": "0.0.10", "entry": "plugin.js", "permissions": ["read_state"]
    });
    let bad_key = r#"export function run(iris) { iris.state.media.set("bad\nkey", 1); }"#;
    assert_eq!(
        sandbox::run_script_tests("plugin.js", &state_manifest, bad_key, None, None)
            .unwrap_err()
            .field,
        "runtime"
    );

    // 5. Workbench icons referencing the same SVG deduplicate cleanly without double-reading.
    let dir = starter::temporary(&std::env::temp_dir());
    std::fs::create_dir_all(dir.join("assets")).unwrap();
    let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><path d="M1 1h14v14H1z"/></svg>"#;
    starter::write_new(&dir.join("assets/shared.svg"), svg).unwrap();
    starter::write_new(
        &dir.join("assets/main.json"),
        br#"{"kind":"flow","id":"desk","direction":"row","children":[{"kind":"text","value":"Hi"}]}"#,
    )
    .unwrap();
    let cfg = json!({
        "id": "demo.icons", "name": "Icons", "version": "0.0.1", "protocol": 2, "abi": 2,
        "api_version": "0.0.10", "entry": null,
        "workbench": { "view": "assets/main.json", "icons": { "a": "assets/shared.svg", "b": "assets/shared.svg" } }
    });
    assert!(package::inspect(&dir, &serde_json::to_vec(&cfg).unwrap(), Mode::Check).is_ok());
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn cli_comment_permission_inference_toast_parity_and_utf8_diff_columns() {
    // 1. AST-backed infer_permissions handles comments, regex literals, and `${...}` templates.
    use iris_api::v2::Capability;
    for (src, expected) in [
        (
            r#"// iris.ui.toast("commented out");
            /* iris.commands.run("bookmark.add"); iris.state.media.get("x"); */
            export function run(iris) { iris.commands.run(`playback.toggle`); }"#,
            vec![Capability::ControlPlayback],
        ),
        (
            r#"export function run(iris) {
              const u = "https://example.com";
              if (/https?:\/\//.test(u)) iris.ui.toast("ok");
            }"#,
            vec![Capability::Notifications],
        ),
        (
            r#"export function run(iris) {
              const r = /foo"bar/; // iris.commands.run('bookmark.add')
              if (!r.test("x")) iris.ui.toast("ok");
            }"#,
            vec![Capability::Notifications],
        ),
        (
            r#"export function run() {
              const a = `${ /* iris.commands.run("bookmark.add") */ "clean" }`;
              const b = `${"a`b"}`; // iris.ui.toast("commented")
              return a + b;
            }"#,
            vec![],
        ),
    ] {
        let module = samples::compile_static("plugin.js", src).unwrap();
        assert_eq!(samples::infer_permissions(None, &module), expected, "{src}");
    }

    // 2. CliHostBridge::toast rejects empty/whitespace and control/BiDi characters matching host.
    let toast_manifest = json!({
        "id": "demo.toast", "name": "Toast", "version": "0.0.1", "protocol": 2, "abi": 2,
        "api_version": "0.0.10", "entry": "plugin.js", "permissions": ["notifications"]
    });
    for bad_toast in [
        r#"export function run(iris) { iris.ui.toast("   "); }"#,
        r#"export function run(iris) { iris.ui.toast("line1\nline2"); }"#,
        r#"export function run(iris) { iris.ui.toast("spoof\u202Etxt"); }"#,
    ] {
        assert_eq!(
            sandbox::run_script_tests("plugin.js", &toast_manifest, bad_toast, None, None)
                .unwrap_err()
                .field,
            "runtime"
        );
    }

    // 3. author::diff_position snaps mid-UTF8 scalar differences to char boundary & char column.
    // '①' = [0xE2, 0x91, 0xA0], '②' = [0xE2, 0x91, 0xA1] share their first 2 UTF-8 bytes!
    let pos = author::diff_position("标题\n中文①".as_bytes(), "标题\n中文②".as_bytes());
    assert_eq!(pos, Position { line: 2, column: 3 });
}

#[test]
#[ignore = "perf benchmark: run with --ignored --nocapture"]
fn perf_bench_iris_cli() {
    use std::time::Instant;
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let plugins_dir = manifest_dir.join("../../Resources/Plugins");
    let extract_wasm = |name: &str| {
        let raw = std::fs::read(plugins_dir.join(name)).unwrap();
        let mut zip = zip::ZipArchive::new(std::io::Cursor::new(raw)).unwrap();
        let mut out = Vec::new();
        std::io::Read::read_to_end(&mut zip.by_name("plugin.wasm").unwrap(), &mut out).unwrap();
        out
    };
    let guides_wasm = extract_wasm("iris.guides.irisplugin");
    let webdav_wasm = extract_wasm("iris.webdav.irisplugin");

    // 1. Wasm structural validator on official bundled modules (400x)
    let t0 = Instant::now();
    for _ in 0..200 {
        crate::wasm::validate(&guides_wasm).unwrap();
        crate::wasm::validate(&webdav_wasm).unwrap();
    }
    let wasm_ms = t0.elapsed().as_secs_f64() * 1000.0;

    // 2. Archive encode + decode + verify (Wasm + SVG assets, 100x)
    let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><path d="M2 2h12v12H2z"/></svg>"#;
    let archive_manifest = serde_json::to_vec(&json!({
        "id": "demo.bench",
        "name": "Bench",
        "version": "0.0.1",
        "protocol": 2,
        "abi": 2,
        "api_version": "0.0.10",
        "entry": "plugin.wasm",
        "permissions": ["read_state"]
    }))
    .unwrap();
    let files = package::Files::from([
        (MANIFEST.to_owned(), archive_manifest),
        (package::WASM_ENTRY.to_owned(), guides_wasm.clone()),
        ("assets/icon1.svg".to_owned(), svg.to_vec()),
        ("assets/icon2.svg".to_owned(), svg.to_vec()),
    ]);
    let t1 = Instant::now();
    for _ in 0..100 {
        let zip_bytes = archive::encode(&files).unwrap();
        let hash = archive::sha256(&zip_bytes);
        let checked = archive::verify(&zip_bytes, Some(&hash), None).unwrap();
        assert_eq!(checked.report["ok"], true);
    }
    let archive_ms = t1.elapsed().as_secs_f64() * 1000.0;

    // 3. Manifest + workbench view + locale + repeated icon inspection (500x)
    let board_dir = fixtures().join("board");
    let board_bytes = std::fs::read(board_dir.join(MANIFEST)).unwrap();
    let t2 = Instant::now();
    for _ in 0..500 {
        let (scope, _) = package::inspect(&board_dir, &board_bytes, Mode::Check).unwrap();
        assert_eq!(scope, "unpacked_declarations_and_wasm");
    }
    let inspect_ms = t2.elapsed().as_secs_f64() * 1000.0;

    // 4. Full sandbox script test suite on counter template (50x)
    let counter_manifest: Value = serde_json::from_str(starter::COUNTER_MANIFEST).unwrap();
    let counter_js = input::Template::Counter.source().1;
    let t3 = Instant::now();
    for _ in 0..50 {
        let report = sandbox::run_script_tests(
            package::SCRIPT_ENTRY,
            &counter_manifest,
            counter_js,
            None,
            None,
        )
        .unwrap();
        assert_eq!(report["ok"], true);
    }
    let sandbox_ms = t3.elapsed().as_secs_f64() * 1000.0;

    // 5. Capability parsing (100k)
    let cap_names = [
        "read_state",
        "control_playback",
        "annotations",
        "notifications",
        "ui_sidebar",
        "ui_dock_panel",
        "read_selected_resource",
        "invalid_cap",
    ];
    let t4 = Instant::now();
    let mut cap_hits = 0usize;
    for i in 0..100_000 {
        if samples::parse_capability(cap_names[i & 7]).is_some() {
            cap_hits += 1;
        }
    }
    assert_eq!(cap_hits, 87_500);
    let parse_cap_ms = t4.elapsed().as_secs_f64() * 1000.0;

    eprintln!(
        "BENCH iris-cli: wasm_validate_x400={wasm_ms:.2}ms archive_wasm_x100={archive_ms:.2}ms inspect_board_x500={inspect_ms:.2}ms sandbox_counter_x50={sandbox_ms:.2}ms parse_cap_100k={parse_cap_ms:.2}ms"
    );
}

#[test]
fn cli_script_sandbox_and_controls_match_host_rules() {
    use iris_api::v2::{Capability, Manifest};
    use iris_script::HostError;

    // 1. Disallowed script capabilities (`ui_status`, `ui_overlay`, `ui_theme`) rejected everywhere.
    for cap in [
        Capability::UiStatus,
        Capability::UiOverlay,
        Capability::UiTheme,
    ] {
        assert!(
            !samples::is_allowed_script_capability(cap),
            "script capability should be rejected: {cap:?}"
        );
    }
    for cap_name in ["ui_status", "ui_overlay", "ui_theme"] {
        let single_file = format!(
            "// @iris {{\"id\":\"demo.badcap\",\"permissions\":[\"{cap_name}\"]}}\nexport function panel() {{ return {{ controls: [{{ id: \"ok\", role: \"button\", label: \"Ok\" }}] }}; }}"
        );
        assert!(
            samples::javascript_checked("bad.js", single_file.as_bytes()).is_err(),
            "single-file header must reject {cap_name}"
        );

        let pkg_manifest_val = json!({
            "id": "demo.badpkg", "name": "BadPkg", "version": "0.0.1", "protocol": 2, "abi": 2,
            "api_version": "0.0.10", "entry": "plugin.js", "permissions": [cap_name]
        });
        let pkg_manifest: Manifest = serde_json::from_value(pkg_manifest_val.clone()).unwrap();
        let pkg_js = r#"export function panel() { return { controls: [{ id: "ok", role: "button", label: "Ok" }] }; }"#;
        let compiled = samples::compile_static("plugin.js", pkg_js).unwrap();
        assert_eq!(
            samples::validate_script_entries("plugin.js", &pkg_manifest, &compiled)
                .unwrap_err()
                .field,
            "permissions",
            "plugin.js package check must reject {cap_name}"
        );
        assert_eq!(
            sandbox::run_script_tests("plugin.js", &pkg_manifest_val, pkg_js, None, None)
                .unwrap_err()
                .field,
            "permissions",
            "sandbox test must reject {cap_name}"
        );
    }

    // 2. Semantic control & panel validation matches host char units, whitespace, value, and roles.
    let panel_manifest = json!({
        "id": "demo.panel", "name": "Panel", "version": "0.0.1", "protocol": 2, "abi": 2,
        "api_version": "0.0.10", "entry": "plugin.js", "permissions": ["ui_sidebar"]
    });
    // Normal control: 90 Chinese chars (270 UTF-8 bytes, <= 120 chars) MUST PASS in CLI like host!
    let cjk_90 = "中".repeat(90);
    let cjk_panel = format!(
        r#"export function panel() {{ return {{ title: "{cjk_90}", controls: [{{ id: "ok", role: "text", label: "{cjk_90}", value: "{cjk_90}" }}] }}; }}"#
    );
    assert_eq!(
        sandbox::run_script_tests("plugin.js", &panel_manifest, &cjk_panel, None, None)
            .expect("90-char CJK title/label/value (270 bytes) must pass")
            .get("ok")
            .and_then(Value::as_bool),
        Some(true)
    );
    // Counterexamples rejected by host must also be rejected by CLI.
    let ascii_130 = "x".repeat(130);
    let id_81 = "a".repeat(81);
    let val_257 = "v".repeat(257);
    for (case, js) in [
        (
            "blank_title",
            r#"export function panel() { return { title: "   ", controls: [{ id: "ok", role: "button", label: "Ok" }] }; }"#.to_owned(),
        ),
        (
            "line_sep_title",
            "export function panel() { return { title: \"a\\u2028b\", controls: [{ id: \"ok\", role: \"button\", label: \"Ok\" }] }; }".to_owned(),
        ),
        (
            "padded_id",
            r#"export function panel() { return { controls: [{ id: " a ", role: "button", label: "Ok" }] }; }"#.to_owned(),
        ),
        (
            "long_id_81",
            format!(
                r#"export function panel() {{ return {{ controls: [{{ id: "{id_81}", role: "button", label: "Ok" }}] }}; }}"#
            ),
        ),
        (
            "long_label_130",
            format!(
                r#"export function panel() {{ return {{ controls: [{{ id: "ok", role: "button", label: "{ascii_130}" }}] }}; }}"#
            ),
        ),
        (
            "value_nul",
            r#"export function panel() { return { controls: [{ id: "ok", role: "text", label: "Ok", value: "a\u0000b" }] }; }"#.to_owned(),
        ),
        (
            "value_bidi",
            r#"export function panel() { return { controls: [{ id: "ok", role: "text", label: "Ok", value: "a\u202Eb" }] }; }"#.to_owned(),
        ),
        (
            "value_257_chars",
            format!(
                r#"export function panel() {{ return {{ controls: [{{ id: "ok", role: "text", label: "Ok", value: "{val_257}" }}] }}; }}"#
            ),
        ),
        (
            "padded_layout_slot",
            r#"export function panel() { return { layout: [" ok "], controls: [{ id: "ok", role: "button", label: "Ok" }] }; }"#.to_owned(),
        ),
        (
            "unsupported_role_range",
            r#"export function panel() { return { controls: [{ id: "ok", role: "range", label: "Ok" }] }; }"#.to_owned(),
        ),
        (
            "unsupported_command_action",
            r#"export function panel() { return { controls: [{ id: "ok", role: "button", label: "Ok", command: "unknown.cmd" }] }; }"#.to_owned(),
        ),
    ] {
        assert!(
            sandbox::run_script_tests("plugin.js", &panel_manifest, &js, None, None).is_err(),
            "panel counterexample must fail: {case}"
        );
    }

    // 3. Shared command + toast budget (64 per invocation) returns LimitExceeded ("sandbox").
    let budget_manifest = json!({
        "id": "demo.budget", "name": "Budget", "version": "0.0.1", "protocol": 2, "abi": 2,
        "api_version": "0.0.10", "entry": "plugin.js",
        "permissions": ["annotations", "notifications"]
    });
    let at_limit = r#"export function run(iris) {
        for (let i = 0; i < 32; i++) iris.commands.run("bookmark.add");
        for (let i = 0; i < 32; i++) iris.ui.toast("ok");
    }"#;
    assert_eq!(
        sandbox::run_script_tests("plugin.js", &budget_manifest, at_limit, None, None)
            .expect("32 commands + 32 toasts = 64 must pass")
            .get("ok")
            .and_then(Value::as_bool),
        Some(true)
    );
    let over_limit = r#"export function run(iris) {
        for (let i = 0; i < 40; i++) iris.commands.run("bookmark.add");
        for (let i = 0; i < 25; i++) iris.ui.toast("ok");
    }"#;
    let over_err = sandbox::run_script_tests("plugin.js", &budget_manifest, over_limit, None, None)
        .unwrap_err();
    assert_eq!(
        over_err.field, "sandbox",
        "expected sandbox limit error: {over_err:?}"
    );
    assert_eq!(over_err.code, "IRIS-PLUGIN-004");

    // 4. media_state key/value limits return LimitExceeded ("sandbox", IRIS-PLUGIN-004), not InvalidArgument.
    let state_manifest = json!({
        "id": "demo.state", "name": "State", "version": "0.0.1", "protocol": 2, "abi": 2,
        "api_version": "0.0.10", "entry": "plugin.js", "permissions": ["read_state"]
    });
    let too_many_keys = r#"export function run(iris) {
        for (let i = 0; i < 65; i++) iris.state.media.set("k" + i, i);
    }"#;
    let key_err =
        sandbox::run_script_tests("plugin.js", &state_manifest, too_many_keys, None, None)
            .unwrap_err();
    assert_eq!(
        key_err.field, "sandbox",
        "key limit must map to sandbox: {key_err:?}"
    );
    assert_eq!(key_err.code, "IRIS-PLUGIN-004");

    let too_large_val = r#"export function run(iris) {
        iris.state.media.set("big", "x".repeat(17000));
    }"#;
    let val_err =
        sandbox::run_script_tests("plugin.js", &state_manifest, too_large_val, None, None)
            .unwrap_err();
    assert_eq!(
        val_err.field, "sandbox",
        "value limit must map to sandbox: {val_err:?}"
    );
    assert_eq!(val_err.code, "IRIS-PLUGIN-004");

    // 5. Viewer Cursor::read_text short first read (< magic_hex prefix) returns PermissionDenied.
    let magic_manifest = json!({
        "id": "demo.magic", "name": "Magic", "version": "0.0.1", "protocol": 2, "abi": 2,
        "api_version": "0.0.10", "entry": "plugin.js", "permissions": ["read_selected_resource"],
        "viewer": { "experiment": 1, "extensions": ["srt"], "magic_hex": "310a3030" }
    });
    let mut cursor = viewer::Cursor::select(&magic_manifest, None).unwrap();
    assert!(
        matches!(cursor.read_text(2), Err(HostError::PermissionDenied(_))),
        "short first read (< magic_hex prefix_len) must return HostError::PermissionDenied"
    );
    // Normal control: reading >= prefix_len succeeds.
    assert!(cursor.read_text(4).is_ok());

    let short_read_viewer =
        r#"export function open(view) { view.resource.readText({ maxBytes: 2 }); return "ok"; }"#;
    let short_err =
        sandbox::run_script_tests("plugin.js", &magic_manifest, short_read_viewer, None, None)
            .unwrap_err();
    assert_eq!(
        short_err.field, "permissions",
        "short magic_hex first read must surface as permissions denied: {short_err:?}"
    );
    assert_eq!(short_err.code, "IRIS-PLUGIN-001");
}
