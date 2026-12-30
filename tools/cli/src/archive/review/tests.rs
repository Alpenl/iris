//! Use actual ZIP bytes and the CLI dispatcher. All permissions remain ungranted.
use crate::{
    archive::{encode, sha256},
    execute,
    package::Files,
    starter,
};
use serde_json::{Value, json};
use std::{env, fs, path::PathBuf};

struct Original {
    path: PathBuf,
    bytes: Vec<u8>,
}

impl Original {
    fn new(wire: &Value) -> Self {
        let path = starter::temporary(&env::temp_dir()).with_extension("irisplugin");
        let mut files = Files::from([("plugin.json".into(), serde_json::to_vec(wire).unwrap())]);
        if !wire["entry"].is_null() {
            files.insert("plugin.wasm".into(), crate::wasm::minimal_v2_module());
        }
        let bytes = encode(&files).unwrap();
        starter::write_new(&path, &bytes).unwrap();
        Self { path, bytes }
    }

    fn compare(&self, candidate: &Self, expected: u8) -> Value {
        let (status, report) = execute(vec![
            "check".into(),
            "--against".into(),
            self.path.clone().into_os_string(),
            "--against-sha256".into(),
            sha256(&self.bytes).into(),
            "--sha256".into(),
            sha256(&candidate.bytes).into(),
            candidate.path.clone().into_os_string(),
        ]);
        assert_eq!(status, expected, "{report}");
        assert!(!report.to_string().contains(".iris-author-"));
        if expected != 0 {
            assert!(report.get("comparison").is_none());
        }
        report
    }
}

impl Drop for Original {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

fn original() -> Value {
    json!({"id":"demo.tools","name":"Tools","version":"0.0.1","protocol":2,"abi":2,
        "api_version":"0.0.9","entry":null,"preset":{"name":"Review"},
        "permissions":["read_state","control_playback"],
        "commands":[{"id":"open","title":"Open"},{"id":"stop","title":"Stop"}]})
}

#[test]
fn a_replacement_exposes_changed_requests_and_contributions_without_grants() {
    let old = Original::new(&original());
    let mut wire = original();
    wire["api_version"] = json!("0.0.10");
    wire["permissions"] = json!(["annotations", "read_state"]);
    wire["commands"] = json!([{"id":"open","title":"Review"},{"id":"mark","title":"Mark"}]);
    let new = Original::new(&wire);
    let report = old.compare(&new, 0);
    assert_eq!(report["minimum_api"], "0.0.10");
    assert_eq!(report["preview_blocker"]["field"], "permissions");
    assert_eq!(report["grants"], json!([]));
    assert_eq!(report["verification"], "UNVERIFIED");
    assert_eq!(report["runtime_executed"], false);
    assert_eq!(report["publishable"], false);
    let change = &report["comparison"];
    assert_eq!(change["previous"]["sha256"], sha256(&old.bytes));
    assert_eq!(change["previous"]["minimum_api"], "0.0.9");
    assert_eq!(change["previous_api_satisfies_candidate"], false);
    assert_eq!(change["same_version_different_bytes"], true);
    assert_eq!(
        change["permissions"],
        json!({"added":["annotations"],"removed":["control_playback"]})
    );
    assert_eq!(
        change["contributions"],
        json!({"added":["commands/mark"],"removed":["commands/stop"],"changed":["commands/open"]})
    );
    assert_eq!(fs::read(&old.path).unwrap(), old.bytes);
    assert_eq!(fs::read(&new.path).unwrap(), new.bytes);
}

#[test]
fn historical_api_order_and_network_changes_are_independent_of_permission_order() {
    let mut wire = original();
    wire["api_version"] = json!("0.1.8"); // Previously shipped wire version.
    let old = Original::new(&wire);
    wire["version"] = json!("0.0.2");
    wire["api_version"] = json!("0.0.9");
    wire["permissions"] = json!(["control_playback", "read_state"]);
    wire["network"] =
        json!({"net_hosts":[{"host":"sample.invalid","ports":[443],"schemes":["https"]}]});
    let candidate = Original::new(&wire);
    let report = old.compare(&candidate, 0);
    assert_eq!(report["preview_blocker"]["field"], "network");
    assert!(!report.to_string().contains("sample.invalid"));
    let change = &report["comparison"];
    assert_eq!(change["same_version_different_bytes"], false);
    assert_eq!(change["previous_api_satisfies_candidate"], false);
    assert_eq!(change["permissions"], json!({"added":[],"removed":[]}));
    assert_eq!(change["scope_fields_changed"], json!(["network"]));
}

#[test]
fn wrong_id_or_either_changed_input_stops_comparison() {
    let old = Original::new(&original());
    let mut wire = original();
    wire["id"] = json!("demo.different");
    let other = Original::new(&wire);
    assert_eq!(
        old.compare(&other, 1)["diagnostics"][0]["field"],
        "against.id"
    );
    wire["id"] = json!("demo.tools");
    wire["entry"] = json!("plugin.wasm");
    let candidate = Original::new(&wire);
    let result = old.compare(&candidate, 0);
    assert_eq!(result["preview_blocker"]["field"], "entry");
    assert_eq!(result["wasm_check"], "sections_imports_exports");
    assert_eq!(result["runtime_executed"], false);
    fs::write(&candidate.path, &old.bytes).unwrap();
    assert_eq!(
        old.compare(&candidate, 1)["diagnostics"][0]["field"],
        "sha256"
    );
    assert_eq!(
        candidate.compare(&old, 1)["diagnostics"][0]["field"],
        "against.sha256"
    );
}

#[test]
fn preview_and_static_review_explain_the_same_restriction() {
    fn preview(package: &Original, plain: bool, expected: u8) -> String {
        let mut args = vec![
            "--sha256".into(),
            sha256(&package.bytes).into(),
            package.path.clone().into_os_string(),
        ];
        if plain {
            args.insert(0, "--plain".into());
        }
        let options = crate::session::parse(args).unwrap();
        let mut output = Vec::new();
        assert_eq!(
            crate::preview::run(&options, &mut output).unwrap(),
            expected
        );
        String::from_utf8(output).unwrap()
    }
    let old = Original::new(&original());
    let plain = preview(&old, true, 0);
    assert!(plain.contains("Requested permissions · control_playback, read_state · none granted"));
    let mut wire = original();
    wire["permissions"] = json!(["annotations"]);
    let blocked = Original::new(&wire);
    let checked = old.compare(&blocked, 0);
    let result: Value = serde_json::from_str(&preview(&blocked, false, 1)).unwrap();
    assert_eq!(result["diagnostics"][0], checked["preview_blocker"]);
    assert_eq!(result["grants"], json!([]));
    assert!(result["preview"].is_null());
    assert!(result["archive"].is_null());
}
