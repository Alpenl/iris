//! Exercise the installed command and the actual finite polling loop.
//! Changes model editor saves. The CLI must leave all fixtures untouched.
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::{AtomicU64, Ordering},
};

static SERIAL: AtomicU64 = AtomicU64::new(0);
const BOARD: &str = "board/plugin.json";
const LOCALE: &str = "board/assets/en.json";
const VIEW: &str = "board/assets/main.json";
const SETTLED: &str = "reference/0.0.9/settled.json";

struct Project(PathBuf);

impl Project {
    fn new() -> Self {
        let id = SERIAL.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!("iris-preview-{}-{id}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let p = Self(root);
        fs::create_dir_all(p.0.join("board/assets")).unwrap();
        p.save(BOARD, include_bytes!("fixtures/board/plugin.json"));
        p.save(LOCALE, include_bytes!("fixtures/board/assets/en.json"));
        p.save(VIEW, include_bytes!("fixtures/board/assets/main.json"));
        p
    }

    fn reference(&self) {
        let samples = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/sdk");
        for item in [
            "0.0.3/plugin.json",
            "0.0.9/plugin.json",
            "0.0.9/commands.json",
            "0.0.9/settled.json",
            "0.0.9/optional.json",
            "0.0.10/plugin.json",
            "0.0.10/viewer_input.json",
            "0.0.10/viewer_read.json",
            "0.0.10/viewer_display.json",
        ] {
            let path = self.0.join("reference").join(item);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::copy(samples.join(item), path).unwrap();
        }
    }

    fn save(&self, name: &str, bytes: impl AsRef<[u8]>) {
        let stage = self.0.join("editor-save");
        fs::write(&stage, bytes).unwrap();
        fs::rename(stage, self.0.join(name)).unwrap();
    }

    fn json(&self, name: &str) -> Value {
        serde_json::from_slice(&fs::read(self.0.join(name)).unwrap()).unwrap()
    }

    fn cli(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_iris-cli"));
        cmd.current_dir(&self.0)
            .env_clear()
            .args(args)
            .stdin(Stdio::null());
        #[cfg(windows)]
        if let Some(root) = std::env::var_os("SystemRoot") {
            cmd.env("SystemRoot", root);
        }
        cmd
    }

    fn run(&self, args: &[&str], code: i32) -> String {
        let output = self.cli(args).output().unwrap();
        assert!(output.stderr.is_empty());
        let text = String::from_utf8(output.stdout).unwrap();
        assert_eq!(output.status.code(), Some(code), "{args:?}: {text}");
        assert!(!text.contains("iris-preview-"));
        text
    }

    fn report(&self, args: &[&str], code: i32) -> Value {
        serde_json::from_str(&self.run(args, code)).unwrap()
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

#[test]
fn terminal_projects_localized_controls_and_script_declarations_without_executing_them() {
    let p = Project::new();
    let result = p.report(&["dev", "board"], 0);
    assert_eq!(result["revision"], 1);
    assert_eq!(result["state"], "ready");
    assert_eq!(result["preview"]["sample_window"], 1);
    assert_eq!(
        result["preview"]["controls"][0],
        json!({"id":"play","role":"button","label":"Play"})
    );
    assert_eq!(result["preview"]["controls"][1]["label"], "180 s");
    assert_eq!(result["preview"]["focus"], "play");
    assert!(
        p.run(&["preview", "--plain", "board"], 0)
            .contains("> [button] Play")
    );
    p.save("action.js", include_bytes!("fixtures/action.js"));
    let checked = p.report(&["check", "action.js"], 0);
    assert_eq!(checked["scope"], "script_declaration");
    assert_eq!(checked["runtime_executed"], false);
    assert!(!checked.to_string().contains("never execute"));
    // dev executes action.js inside the real sandbox and catches its uncaught throw safely.
    let action = p.report(&["dev", "action.js"], 1);
    assert_eq!(action["runtime_executed"], true);
    assert_eq!(action["state"], "rejected");
    assert_eq!(action["diagnostics"][0]["field"], "runtime");
    assert!(!action.to_string().contains("never execute"));
    // A valid JS script executes cleanly in dev with runtime_executed=true.
    p.run(&["create", "--template", "js", "mark.js"], 0);
    let mark = p.report(&["dev", "mark.js"], 0);
    assert_eq!(mark["runtime_executed"], true);
    assert_eq!(mark["grants"], json!(["annotations"]));
    assert_eq!(mark["runtime"]["commands"], json!(["bookmark.add"]));
    assert_eq!(mark["preview"]["focus"], "demo.mark");
    p.run(&["dev", "--watch", "0", "board"], 2);
    p.run(&["dev", "--write", "board"], 2);
}

#[test]
fn a_portable_workbench_keeps_its_labels_and_focus_without_a_seek_preset_or_source() {
    let p = Project::new();
    let source = p.report(&["dev", "board"], 0);
    assert!(
        source["preview"]
            .get("sample_seek_target_seconds")
            .is_none()
    );
    let packed = p.report(&["pack", "--out", "out", "board"], 0);
    let archive = "desk.irisplugin";
    let digest = packed["sha256"].as_str().unwrap();
    fs::rename(
        p.0.join("out").join(packed["archive"].as_str().unwrap()),
        p.0.join(archive),
    )
    .unwrap();
    for dir in ["board", "out"] {
        fs::remove_dir_all(p.0.join(dir)).unwrap();
    }
    let original = fs::read(p.0.join(archive)).unwrap();
    let selected = p.report(&["check", "--sha256", digest, archive], 0);
    let result = p.report(&["preview", "--sha256", digest, archive], 0);
    assert_eq!(result["preview"], source["preview"]);
    assert_eq!(result["preview"]["focus"], "play");
    assert_eq!(result["archive"], selected);
    assert_eq!(result["archive"]["digest_matched"], true);
    assert_eq!(result["archive"]["verification"], "UNVERIFIED");
    assert_eq!(result["archive"]["publishable"], false);
    assert_eq!(result["archive"]["signed"], false);
    assert_eq!(result["runtime_executed"], false);
    assert_eq!(result["grants"], json!([]));
    let plain = p.run(&["dev", "--plain", "--sha256", digest, archive], 0);
    assert!(plain.contains(digest) && plain.contains("UNVERIFIED"));
    assert!(plain.contains("> [button] Play") && plain.contains("[text] 180 s"));
    p.run(&["preview", archive], 2);
    p.run(&["dev", "--watch", "1", "--sha256", digest, archive], 2);
    let wrong = "0".repeat(64);
    let denied = p.report(&["preview", "--sha256", &wrong, archive], 1);
    assert_eq!(denied["diagnostics"][0]["field"], "sha256");
    assert!(denied["archive"].is_null() && denied["preview"].is_null());
    assert!(
        !p.run(&["preview", "--plain", "--sha256", &wrong, archive], 1)
            .contains("Play")
    );
    assert_eq!(fs::read(p.0.join(archive)).unwrap(), original);
    assert_eq!(fs::read_dir(&p.0).unwrap().count(), 1);
}

#[test]
fn sdk_replay_uses_the_real_landing_and_refuses_a_requested_instead_of_settled_position() {
    let p = Project::new();
    p.reference();
    let check = ["check", "--sdk-reference", "reference"];
    let preview = ["dev", "--sdk-reference", "reference", "board"];
    assert_eq!(p.report(&check, 0)["scope"], "sdk_wire_samples");
    let frame = p.report(&preview, 0);
    assert_eq!(frame["preview"]["sample_window"], 2);
    assert_eq!(frame["preview"]["sample_position_seconds"], 119.75);
    let mut event = p.json(SETTLED);
    event["body"]["position"] = json!(120.0);
    p.save(SETTLED, event.to_string());
    assert_eq!(p.report(&check, 1)["diagnostics"][0]["field"], "body");
    let rejected = p.report(&preview, 1);
    assert_eq!(rejected["state"], "rejected");
    assert_eq!(rejected["revision"], 0);
    assert!(rejected["preview"].is_null());
}

#[test]
fn sdk_gate_refuses_changed_units_a_known_optional_event_and_missing_authority() {
    let p = Project::new();
    p.reference();
    let check = ["check", "--sdk-reference", "reference"];
    for (file, field) in [
        ("reference/0.0.9/commands.json", "command"),
        ("reference/0.0.9/optional.json", "body"),
        ("reference/0.0.3/plugin.json", "permissions"),
    ] {
        let original = fs::read(p.0.join(file)).unwrap();
        let mut value = p.json(file);
        match field {
            "command" => value[0] = json!({"command":"seek_absolute","milliseconds":120000}),
            "body" => value["body"] = p.json(SETTLED)["body"].clone(),
            "permissions" => value["permissions"]
                .as_array_mut()
                .unwrap()
                .retain(|permission| permission != "control_playback"),
            _ => unreachable!(),
        }
        p.save(file, value.to_string());
        let issue = p.report(&check, 1);
        assert_eq!(issue["diagnostics"][0]["field"], field);
        p.save(file, original);
    }
    p.report(&check, 0);
}

#[test]
fn sdk_replay_requires_the_experiment_and_fresh_handles_without_running_the_viewer() {
    let p = Project::new();
    p.reference();
    let check = ["check", "--sdk-reference", "reference"];
    let report = p.report(&check, 0);
    assert_eq!(report["scope"], "sdk_wire_samples");
    assert_eq!(report["experimental"], true);
    assert_eq!(report["publishable"], false);
    assert_eq!(report["runtime_executed"], false);
    assert_eq!(report["grants"], json!([]));
    for (file, pointer, wrong) in [
        ("plugin", "/viewer/experiment", json!(2)),
        (
            "plugin",
            "/permissions",
            json!(["read_state", "read_selected_resource"]),
        ),
        ("viewer_input", "/window", json!("3")),
        ("viewer_input", "/generation/media", json!("8")),
        ("viewer_input", "/body/input/size", json!(12)),
        ("viewer_input", "/body/input/blob", json!("021")),
        ("viewer_read", "/request_id", json!("12")),
        ("viewer_read", "/result/offset", json!("7")),
        ("viewer_display", "/request_id", json!("11")),
        ("viewer_display", "/result/locator", json!("line-1")),
        ("viewer_display", "/result/text", json!("sensitive-sample")),
    ] {
        let file = format!("reference/0.0.10/{file}.json");
        let original = fs::read(p.0.join(&file)).unwrap();
        let mut value = p.json(&file);
        *value.pointer_mut(pointer).unwrap() = wrong;
        p.save(&file, value.to_string());
        let issue = p.report(&check, 1);
        assert_eq!(
            issue["diagnostics"][0]["file"],
            file.strip_prefix("reference/").unwrap()
        );
        assert!(!issue.to_string().contains("sensitive-sample"));
        p.save(&file, original);
    }
    p.report(&check, 0);
    let input = "reference/0.0.10/viewer_input.json";
    let original = fs::read(p.0.join(input)).unwrap();
    let mut extra = p.json(input);
    extra["body"]["path"] = json!("sensitive-sample");
    p.save(input, extra.to_string());
    let issue = p.report(&check, 1);
    assert_eq!(issue["diagnostics"][0]["file"], "0.0.10/viewer_input.json");
    assert!(!issue.to_string().contains("sensitive-sample"));
    p.save(input, original);
    fs::remove_file(p.0.join("reference/0.0.10/viewer_read.json")).unwrap();
    assert_eq!(
        p.report(&check, 1)["diagnostics"][0]["file"],
        "0.0.10/viewer_read.json"
    );
}

#[test]
fn a_valid_but_unexpected_step_fails_only_the_author_scenario() {
    let p = Project::new();
    p.reference();
    p.run(&["create", "--template", "config", "review"], 0);
    let scenario = [
        "test",
        "--expect-position",
        "124.75",
        "--sdk-reference",
        "reference",
        "review",
    ];
    let report = p.report(&scenario, 0);
    assert_eq!(report["scope"], "seek_preview_scenario");
    assert_eq!(report["preview"]["sample_seek_target_seconds"], 124.75);
    assert_eq!(report["runtime_executed"], false);
    let mut preset = p.json("review/plugin.json");
    preset["preset"]["playback"]["seek_step"] = json!(10);
    p.save("review/plugin.json", preset.to_string());
    p.run(&["check", "review"], 0);
    let problem = p.report(&scenario, 1);
    assert_eq!(
        problem["diagnostics"][0]["field"],
        "preset.playback.seek_step"
    );
    assert_eq!(
        problem["diagnostics"][0]["reason"],
        "unexpected preview seek position"
    );
    assert_eq!(p.json("review/plugin.json"), preset);
    p.run(&["test", "--expect-position", "NaN", "review"], 2);
    p.run(
        &["test", "--expect-position", "0", "--watch", "1", "review"],
        2,
    );
}

#[test]
fn reload_tracks_dependencies_and_restores_only_the_previous_valid_focus() {
    let p = Project::new();
    p.reference();
    let mut process = p
        .cli(&[
            "dev",
            "--watch",
            "15",
            "--stop-file",
            "stop",
            "--sdk-reference",
            "reference",
            "board",
        ])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut events = BufReader::new(process.stdout.take().unwrap()).lines();
    let mut next = |phase: &str, revision: u32| {
        let message: Value = serde_json::from_str(&events.next().unwrap().unwrap()).unwrap();
        assert_eq!(message["state"], phase, "{message}");
        assert_eq!(message["revision"], revision, "{message}");
        assert_eq!(message["preview"]["focus"], "play", "{message}");
        assert_eq!(message["preview"]["sample_position_seconds"], 119.75);
        assert_eq!(message["ok"], phase != "rejected", "{message}");
        assert_eq!(message["grants"], json!([]));
        message
    };
    next("ready", 1);
    let translation = json!({"messages":{"play":"Listen"}}).to_string();
    p.save(LOCALE, &translation);
    let current = next("reloaded", 2);
    assert_eq!(current["preview"]["controls"][0]["label"], "Listen");
    fs::remove_file(p.0.join(LOCALE)).unwrap();
    let missing = next("rejected", 2);
    assert_eq!(missing["preview"], current["preview"]);
    assert_eq!(missing["diagnostics"][0]["file"], "assets/en.json");
    p.save(LOCALE, &translation);
    next("restored", 2);

    let mut view = p.json(VIEW);
    let mut button = view["children"][0].clone();
    button["id"] = json!("first");
    view["children"].as_array_mut().unwrap().insert(0, button);
    p.save(VIEW, view.to_string());
    let reordered = next("reloaded", 3);
    assert_eq!(reordered["preview"]["controls"][0]["id"], "first");
    let mut changed = p.json(BOARD);
    changed["permissions"] = json!(["control_playback"]);
    p.save(BOARD, changed.to_string());
    let denied = next("rejected", 3);
    assert_eq!(denied["preview"], reordered["preview"]);
    assert_eq!(denied["diagnostics"][0]["field"], "permissions");
    p.save(BOARD, include_bytes!("fixtures/board/plugin.json"));
    next("restored", 3);
    let mut replacement = p.json(BOARD);
    replacement["id"] = json!("studio.another");
    p.save(BOARD, replacement.to_string());
    assert_eq!(next("rejected", 3)["diagnostics"][0]["field"], "id");
    p.save(BOARD, include_bytes!("fixtures/board/plugin.json"));
    next("restored", 3);
    let snapshot = fs::read(p.0.join(SETTLED)).unwrap();
    let mut stale = p.json(SETTLED);
    stale["generation"]["seek"] = json!("8");
    p.save(SETTLED, stale.to_string());
    assert_eq!(next("rejected", 3)["diagnostics"][0]["field"], "generation");
    p.save(SETTLED, snapshot);
    next("restored", 3);
    p.save("stop", "done");
    assert_eq!(next("stopped", 3)["stop_reason"], "cancelled");
    assert!(process.wait().unwrap().success());
    assert_eq!(fs::read_to_string(p.0.join("stop")).unwrap(), "done");
    assert_eq!(fs::read_to_string(p.0.join(LOCALE)).unwrap(), translation);
}

#[test]
fn watch_times_out_without_republishing_or_writing_an_unchanged_project() {
    let p = Project::new();
    let output = p.run(&["dev", "--watch", "1", "board"], 0);
    let events: Vec<Value> = output
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(events.len(), 2, "{events:?}");
    assert_eq!(events[0]["state"], "ready");
    assert_eq!(events[1]["state"], "stopped");
    assert_eq!(events[1]["stop_reason"], "timeout");
    assert_eq!(events[1]["revision"], 1);
    assert_eq!(fs::read_dir(&p.0).unwrap().count(), 1);
    assert_eq!(fs::read_dir(p.0.join("board")).unwrap().count(), 2);
    assert_eq!(
        fs::read(p.0.join(BOARD)).unwrap(),
        include_bytes!("fixtures/board/plugin.json")
    );
    // A pre-existing marker stops before opening the requested input.
    p.save("cancel", "keep");
    let cancelled = p.report(
        &["dev", "--watch", "120", "--stop-file", "cancel", "missing"],
        1,
    );
    assert_eq!(cancelled["revision"], 0);
    assert_eq!(cancelled["state"], "stopped");
    assert_eq!(cancelled["diagnostics"], json!([]));
    assert_eq!(fs::read_to_string(p.0.join("cancel")).unwrap(), "keep");
}

#[test]
fn dev_watch_preserves_last_validated_preview_on_syntax_error_and_permission_escalation() {
    let p = Project::new();
    let mut process = p
        .cli(&["dev", "--watch", "15", "--stop-file", "stop", "board"])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut events = BufReader::new(process.stdout.take().unwrap()).lines();
    let mut next = || -> Value { serde_json::from_str(&events.next().unwrap().unwrap()).unwrap() };

    let ready = next();
    assert_eq!(ready["state"], "ready");
    assert_eq!(ready["revision"], 1);
    assert_eq!(ready["ok"], true);
    let baseline_preview = ready["preview"].clone();

    // Malformed JSON syntax keeps the last validated preview intact.
    p.save(BOARD, b"{\"id\": broken");
    let syntax_err = next();
    assert_eq!(syntax_err["state"], "rejected");
    assert_eq!(syntax_err["revision"], 1);
    assert_eq!(syntax_err["ok"], false);
    assert_eq!(syntax_err["preview"], baseline_preview);
    assert_eq!(syntax_err["grants"], json!([]));

    p.save(BOARD, include_bytes!("fixtures/board/plugin.json"));
    let restored_a = next();
    assert_eq!(restored_a["state"], "restored");
    assert_eq!(restored_a["revision"], 1);
    assert_eq!(restored_a["preview"], baseline_preview);

    // Permission escalation is rejected while keeping the last validated preview.
    let mut escalated = p.json(BOARD);
    escalated["permissions"] = json!(["read_state", "net_http"]);
    p.save(BOARD, escalated.to_string());
    let perm_err = next();
    assert_eq!(perm_err["state"], "rejected");
    assert_eq!(perm_err["revision"], 1);
    assert_eq!(perm_err["ok"], false);
    assert_eq!(perm_err["preview"], baseline_preview);
    assert_eq!(perm_err["diagnostics"][0]["field"], "permissions");
    assert_eq!(perm_err["grants"], json!([]));

    p.save(BOARD, include_bytes!("fixtures/board/plugin.json"));
    let restored_b = next();
    assert_eq!(restored_b["state"], "restored");
    assert_eq!(restored_b["revision"], 1);

    p.save("stop", "done");
    let stopped = next();
    assert_eq!(stopped["state"], "stopped");
    assert_eq!(stopped["stop_reason"], "cancelled");
    assert!(process.wait().unwrap().success());
}
