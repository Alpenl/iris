use super::*;
use iris_core::vault::CredentialVault;
use iris_plugin_host::PluginStatus;

#[test]
#[ignore = "official embedded Wasm lifecycle; scripts/test-plugin-v2-official.py"]
fn embedded_distribution_bootstraps_before_window_start_and_respects_disabled_plugins() {
    let root = TestDir::new("iris-bootstrap-runtime");

    let disabled = vec!["iris.webdav".to_owned()];
    let host =
        PluginHost::open_in(root.path(), CredentialVault::in_memory(), &disabled, true).unwrap();
    let (mut ui, _) = host.open_window(&disabled, "dark");
    wait(|| {
        ui.poll();
        ui.list()
            .iter()
            .any(|p| p.id == "iris.guides" && p.enabled && p.status == PluginStatus::Dormant)
            && ui
                .list()
                .iter()
                .any(|p| p.id == "iris.webdav" && !p.enabled && p.status == PluginStatus::Disabled)
    });
    assert_eq!(host.control_stores_used(), 0);
    ui.activate_plugin("iris.guides").unwrap();
    wait(|| {
        let ready = ui.is_ready("iris.guides");
        ui.poll();
        ready
            && ui
                .list()
                .iter()
                .any(|p| p.id == "iris.guides" && p.enabled && p.status == PluginStatus::Ready)
    });
    assert!(
        ui.list()
            .iter()
            .any(|p| p.id == "iris.webdav" && !p.enabled && !ui.is_ready("iris.webdav"))
    );
    assert_eq!(host.control_stores_used(), 1);

    let sent = ui.send_to(
        "iris.guides",
        HostEvent::Command {
            id: "thirds".into(),
            snapshot: None,
        },
    );
    assert!(sent.notices.is_empty());
    wait(|| {
        ui.poll();
        ui.overlay_nodes()
            .any(|(_, n)| matches!(n, OverlayNode::Grid { cols: 3, .. }))
    });

    ui.set_enabled_with_snapshot("iris.webdav", true, PlaybackSnapshot::default());
    wait(|| {
        ui.poll();
        ui.list()
            .iter()
            .any(|p| p.id == "iris.webdav" && p.enabled && p.status == PluginStatus::Dormant)
    });
    ui.activate_plugin("iris.webdav").unwrap();
    wait(|| {
        let ready = ui.is_ready("iris.webdav");
        ui.poll();
        ready
            && ui
                .list()
                .iter()
                .any(|p| p.id == "iris.webdav" && p.enabled && p.status == PluginStatus::Ready)
    });
    assert_eq!(host.control_stores_used(), 2);
    drop(ui);
    host.shutdown();
    wait(|| host.host_bytes_used() == 0);
}
