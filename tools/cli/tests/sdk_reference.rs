//! Exercises the shipped CLI and public API on the same release samples used by
//! sdk_reference.py. The independent SDK consumer tests live in the snapshot.
use iris_api::{
    PLUGIN_API_VERSION,
    v2::{Capability, HostCommand, HostEvent, Id, Manifest},
};
use serde_json::{Value, json};
use std::{collections::BTreeSet, path::Path, process::Command};

fn samples() -> &'static Path {
    Path::new(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/fixtures/sdk"
    ))
}

fn sample(path: &str) -> Value {
    serde_json::from_slice(&std::fs::read(samples().join(path)).unwrap()).unwrap()
}

#[test]
fn the_cli_accepts_the_frozen_and_current_minimums_without_wasm_or_upgrades() {
    for version in ["0.0.3", "0.0.9", "0.0.10"] {
        let dir = samples().join(version);
        let before = std::fs::read(dir.join("plugin.json")).unwrap();
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_iris-cli"));
        cmd.arg("lint").arg(&dir).env_clear();
        #[cfg(windows)]
        if let Some(root) = std::env::var_os("SystemRoot") {
            cmd.env("SystemRoot", root);
        }
        let output = cmd.output().unwrap();
        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert!(output.status.success(), "{report}");
        assert_eq!(report["api_version"], PLUGIN_API_VERSION);
        assert_eq!(report["scope"], "declarations_and_view_references");
        let manifest: Manifest = serde_json::from_slice(&before).unwrap();
        assert_eq!(manifest.api_version.as_deref(), Some(version));
        if version == "0.0.10" {
            assert!(manifest.supports_viewer());
            assert_eq!(report["experimental"], true);
            assert_eq!(report["viewer"]["experiment"], 1);
            assert_eq!(report["grants"], json!([]));
        } else {
            assert!(!manifest.supports_viewer());
            assert!(report.get("experimental").is_none());
            assert!(report.get("viewer").is_none());
        }
        assert_eq!(std::fs::read(dir.join("plugin.json")).unwrap(), before);
    }
}

#[test]
fn the_existing_optional_dependency_cannot_grant_a_permission_or_become_required() {
    let mut data = sample("0.0.9/plugin.json");
    let before: Manifest = serde_json::from_value(data.clone()).unwrap();
    data["dependencies"] = json!([{
        "id": "vendor.not-installed",
        "github_spec": "vendor/not-installed",
        "min_version": "1.0.0",
        "feature": "Optional note export"
    }]);
    let optional: Manifest = serde_json::from_value(data.clone()).unwrap();
    optional.validate_extended().unwrap();
    assert_eq!(optional.permissions, before.permissions);
    assert_eq!(optional.api_version, before.api_version);
    let mut old = optional;
    old.api_version = Some("0.1.6".into());
    assert!(old.validate_extended().is_err());

    data["dependencies"][0]["required"] = json!(true);
    assert!(serde_json::from_value::<Manifest>(data).is_err());
    for permission in ["future_required", "internal_debug", "experimental_preview"] {
        let mut data = sample("0.0.9/plugin.json");
        data["permissions"] = json!([permission]);
        assert!(serde_json::from_value::<Manifest>(data).is_err());
    }
}

#[test]
fn strict_wire_values_do_not_accept_other_units_or_grants() {
    let mut commands = sample("0.0.9/commands.json");
    let typed: Vec<HostCommand> = serde_json::from_value(commands.clone()).unwrap();
    assert!(matches!(
        typed[0],
        HostCommand::SeekAbsolute { seconds: 120.0 }
    ));
    assert!(matches!(
        typed[1],
        HostCommand::SeekRelative { seconds: -5.0 }
    ));
    assert!(matches!(
        typed[2],
        HostCommand::SeekPercent { percent: 50.0 }
    ));
    for cmd in &typed {
        assert!(cmd.authorized(&BTreeSet::from([Capability::ControlPlayback])));
        assert!(!cmd.authorized(&BTreeSet::from([Capability::ReadState])));
    }
    commands[0]["milliseconds"] = json!(120000);
    assert!(serde_json::from_value::<Vec<HostCommand>>(commands).is_err());
}

#[test]
fn the_unknown_optional_event_and_the_settled_sample_follow_different_paths() {
    let event: HostEvent<Value> = serde_json::from_value(sample("0.0.9/optional.json")).unwrap();
    assert!(matches!(event, HostEvent::Window { body, .. } if matches!(*body, HostEvent::Unknown)));
    let event: HostEvent<Value> = serde_json::from_value(sample("0.0.9/settled.json")).unwrap();
    let HostEvent::Window {
        window,
        generation,
        body,
    } = event
    else {
        panic!()
    };
    assert_eq!(window, Id(2));
    assert_eq!(
        (generation.media, generation.seek, generation.context),
        (Id(3), Id(9), Id(4))
    );
    assert!(
        matches!(*body, HostEvent::Seeked { generation: inner, position: 119.75 } if inner == generation)
    );
}
