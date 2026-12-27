use super::{
    AppRig, HostCommand, Id, Instant, PluginSideEffect, Reply, build_routed_wat, support::wasm_zip,
    wait_until,
};
use crate::plugins::PluginBatchOutcome;
use iris_api::v2::{Capability, DeliveryOutcome};
use serde_json::json;

fn reply(ok: Vec<HostCommand>) -> String {
    serde_json::to_string(&Reply::Ok { ok }).unwrap()
}

fn wait_result(rig: &mut AppRig, expected: &str) {
    wait_until(expected, || {
        rig.poll(Instant::now()).effects.iter().any(|effect|
        matches!(effect, PluginSideEffect::ShowToast{message,..} if message.contains(expected)))
    });
}

#[test]
fn delivery_confirms_once_wakes_receiver_and_never_retries_timeout() {
    let mut rig = AppRig::new("text-delivery");
    let manifest = |id: &str| {
        json!({"id":id,"name":id,"version":"0.1.0","api_version":iris_api::PLUGIN_API_VERSION,
        "protocol":2,"abi":2,"entry":"plugin.wasm","permissions":[Capability::Notifications]})
    };
    let contract = json!({"id":"notes.append","version":1});
    let mut sender = manifest("test.sender");
    sender["dependencies"] = json!([{"id":"test.notes","github_spec":"test/notes","min_version":"0.1.0","feature":"Notes","contract":contract}]);
    let mut receiver = manifest("test.notes");
    receiver["delivery_contracts"] = json!([contract]);
    let empty = reply(vec![]);
    let notify = |s: &str| reply(vec![HostCommand::ShowToast { message: s.into() }]);
    let sending = build_routed_wat(
        &[
            (b"complete", &notify("finished")),
            (b"rejected", &notify("denied")),
            (b"unknown\"", &notify("uncertain")),
            (b"\"failed\"", &notify("failure")),
        ],
        &empty,
    );
    let receiving = build_routed_wat(
        &[(
            b"save-now",
            &reply(vec![HostCommand::ResolveDelivery {
                delivery_id: Id(2),
                outcome: DeliveryOutcome::Completed,
            }]),
        )],
        &empty,
    );
    rig.install_zip("test.sender", &wasm_zip(sender, &sending));
    let ask = |rig: &mut AppRig, text: &str| {
        let sender = rig
            .ctrl
            .list()
            .iter()
            .find(|p| p.id == "test.sender")
            .unwrap()
            .binding
            .clone()
            .unwrap();
        let mut out = PluginBatchOutcome::default();
        rig.ctrl
            .request_delivery(sender.into(), Id(4), "test.notes", text.into(), &mut out);
        out.effects
    };
    assert!(matches!(
        &ask(&mut rig, "missing")[..],
        [PluginSideEffect::OfferDependency { .. }]
    ));
    wait_result(&mut rig, "failure");
    let notes = wasm_zip(receiver, &receiving);
    rig.install_zip_dormant("test.notes", &notes);
    assert!(matches!(
        &ask(&mut rig, "deny")[..],
        [PluginSideEffect::ConfirmDelivery { id: Id(1), .. }]
    ));
    rig.ctrl.confirm_delivery(Id(1), false, |_| unreachable!());
    wait_result(&mut rig, "denied");
    assert!(matches!(
        &ask(&mut rig, "save-now")[..],
        [PluginSideEffect::ConfirmDelivery { id: Id(2), .. }]
    ));
    let result = rig.ctrl.confirm_delivery(Id(2), true, |_| unreachable!());
    assert!(matches!(
        &result.effects[..],
        [PluginSideEffect::DeliveryTimeout(Id(2))]
    ));
    wait_result(&mut rig, "finished");
    assert!(matches!(
        &ask(&mut rig, "no reply")[..],
        [PluginSideEffect::DeliveryTimeout(Id(3))]
    ));
    rig.ctrl.expire_delivery(Id(3));
    wait_result(&mut rig, "uncertain");

    // Even byte-identical reinstallation must not inherit a previous decision.
    let _ = rig.ctrl.uninstall_plugin(
        super::PluginContext {
            player: &mut rig.player,
            store: &mut rig.store,
            settings: &rig.settings,
            active_source: &mut rig.active_source,
            ownership: None,
        },
        "test.notes",
        false,
        Instant::now(),
    );
    wait_until("notes removed", || {
        rig.poll(Instant::now());
        rig.ctrl.list().iter().all(|p| p.id != "test.notes")
    });
    rig.install_zip_dormant("test.notes", &notes);
    assert!(matches!(
        &ask(&mut rig, "reinstalled")[..],
        [PluginSideEffect::ConfirmDelivery { id: Id(4), .. }]
    ));
}

#[test]
fn only_selected_dependencies_are_queued_after_the_main_package_is_installed() {
    for choices in [vec![], vec!["a"], vec!["a", "b"]] {
        let mut rig = AppRig::new("dependency-review");
        let deps=["a","b"].map(|s|json!({"id":format!("test.{s}"),"github_spec":format!("test/{s}"),"min_version":"0.1.0","feature":s}));
        let manifest = json!({"id":"test.main","name":"Main","version":"0.1.0","api_version":iris_api::PLUGIN_API_VERSION,
            "protocol":2,"abi":2,"entry":"plugin.wasm","permissions":[],"dependencies":deps});
        let path = rig.dir.0.join("test.main.irisplugin");
        std::fs::write(
            &path,
            wasm_zip(manifest, &build_routed_wat(&[], &reply(vec![]))),
        )
        .unwrap();
        rig.ctrl.review_package_path(path);
        wait_until("main package review", || {
            rig.poll(Instant::now());
            rig.ctrl.review_summary().is_some()
        });
        let id = rig.ctrl.review_summary().unwrap().id;
        for name in ["a", "b"] {
            let dep = format!("test.{name}");
            assert!(rig.ctrl.dependency_selected(&dep));
            rig.ctrl
                .select_dependency(id, &dep, choices.contains(&name));
        }
        assert!(!rig.ctrl.dependency_ready());
        rig.ctrl.approve_host_consent();
        wait_until("main installed independently", || {
            rig.poll(Instant::now());
            !rig.ctrl.has_host_consent() && rig.ctrl.list().iter().any(|p| p.id == "test.main")
        });
        let queued = std::iter::from_fn(|| rig.ctrl.next_dependency())
            .map(|dep| dep.feature)
            .collect::<Vec<_>>();
        assert_eq!(queued, choices);
        assert!(
            !rig.ctrl
                .list()
                .iter()
                .any(|p| p.id == "test.a" || p.id == "test.b")
        );
    }
}

#[test]
fn upgrading_the_main_package_never_queues_new_dependencies() {
    let mut rig = AppRig::new("dependency-upgrade");
    let mut manifest = json!({
        "id":"test.main", "name":"Main", "version":"0.1.0", "api_version":iris_api::PLUGIN_API_VERSION,
        "protocol":2, "abi":2, "entry":"plugin.wasm", "permissions":[]
    });
    let guest = build_routed_wat(&[], &reply(vec![]));
    rig.install_zip_dormant("test.main", &wasm_zip(manifest.clone(), &guest));
    manifest["version"] = json!("0.2.0");
    manifest["dependencies"] = json!([{"id":"test.notes","github_spec":"test/notes","min_version":"0.1.0","feature":"Notes"}]);
    rig.install_zip_dormant("test.main", &wasm_zip(manifest, &guest));
    assert!(rig.ctrl.next_dependency().is_none());
}

#[test]
fn native_notes_require_an_exact_declaration_and_fresh_consent_for_each_write() {
    use crate::plugins::{DependencyStatus, dependency_status};
    let dep = json!({"id":"iris.notes","min_version":"0.1.8","feature":"Notes",
        "contract":{"id":"notes.append","version":1}});
    let status = |value| dependency_status(&serde_json::from_value(value).unwrap(), None);
    assert_eq!(status(dep.clone()), DependencyStatus::Available);
    for (field, value, expected) in [
        (
            "contract",
            json!({"id":"notes.append","version":2}),
            DependencyStatus::UnsupportedContract,
        ),
        (
            "contract",
            json!({"id":"notes.read","version":1}),
            DependencyStatus::UnsupportedContract,
        ),
        (
            "min_version",
            json!("99.0.0"),
            DependencyStatus::Outdated { pinned: false },
        ),
        (
            "github_spec",
            json!("other/notes"),
            DependencyStatus::DifferentSource,
        ),
    ] {
        let mut invalid = dep.clone();
        invalid[field] = value;
        assert_eq!(status(invalid), expected);
    }
    let mut rig = AppRig::new("native-notes");
    let sender = json!({"id":"test.writer","name":"writer","version":"0.1.0",
        "api_version":iris_api::PLUGIN_API_VERSION,"protocol":2,"abi":2,"entry":"plugin.wasm",
        "permissions":[Capability::Notifications],"dependencies":[dep]});
    let notify = |s: &str| reply(vec![HostCommand::ShowToast { message: s.into() }]);
    let sending = build_routed_wat(
        &[
            (b"complete", &notify("written")),
            (b"rejected", &notify("denied")),
            (b"\"failed\"", &notify("failure")),
        ],
        &reply(vec![]),
    );
    rig.install_zip("test.writer", &wasm_zip(sender, &sending));
    let writer = rig
        .ctrl
        .list()
        .iter()
        .find(|p| p.id == "test.writer")
        .unwrap()
        .binding
        .clone()
        .unwrap();
    let ask = |rig: &mut AppRig, target| {
        let mut out = PluginBatchOutcome::default();
        rig.ctrl.request_delivery(
            writer.clone().into(),
            Id(7),
            target,
            "note".into(),
            &mut out,
        );
        out.effects
    };
    assert!(ask(&mut rig, "iris.other").is_empty());
    wait_result(&mut rig, "failure");
    for n in 1..=4 {
        assert!(matches!(&ask(&mut rig, "iris.notes")[..],
            [PluginSideEffect::ConfirmDelivery { id, receiver: None, bytes: 4, .. }] if id.0 == n));
        if n == 4 {
            rig.ctrl.expire_delivery(Id(n));
        }
        rig.ctrl.confirm_delivery(Id(n), n != 1, |text| {
            assert_eq!(text, "note");
            match n {
                2 => DeliveryOutcome::Completed,
                3 => DeliveryOutcome::Failed,
                _ => panic!("unapproved append"),
            }
        });
        rig.ctrl
            .confirm_delivery(Id(n), true, |_| panic!("replayed append"));
        wait_result(
            &mut rig,
            match n {
                1 => "denied",
                2 => "written",
                _ => "failure",
            },
        );
    }
}
