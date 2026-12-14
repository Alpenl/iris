use crate::{
    Notice, PluginHost, PluginStatus, RuntimeReason, RuntimeState, check_archive_bytes,
    installation::{Approval, FaultStore, InitFailureCause, Installer, UpdateCommitState},
    ledger::{Ledger, Resource},
    package::{Package, Provenance},
};
use iris_api::{
    Color, DecorNode, FlowDirection, LocaleCatalog, PluginLocalesSpec, PresetSpec,
    SourceProviderSpec, ViewNode, WorkbenchSpec, WorkbenchViewDoc,
    v2::{
        Capability, ComponentSlotSpec, ErrorCode, Generation, HostCommand, HostEvent, Reply,
        SourceEntrySummary, enhance::Chapter as ApiChapter, source::PlaybackSnapshot,
    },
};
use iris_core::vault::CredentialVault;
use std::{
    collections::{BTreeMap, BTreeSet},
    io::{Cursor, Write},
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant},
};
use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

struct TestDir(PathBuf);

impl TestDir {
    fn new(label: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("iris-p269-{label}-{}-{id}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        if self.0.starts_with(std::env::temp_dir()) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}

#[track_caller]
fn wait(mut check: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !check() {
        assert!(
            Instant::now() < deadline,
            "timed out waiting in Issue #269 test"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn esc_wat_bytes(s: &str) -> String {
    s.bytes().map(|b| format!("\\{b:02x}")).collect()
}

fn zip_entries(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
    let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
    for (name, bytes) in entries {
        writer.start_file(*name, opts).unwrap();
        writer.write_all(bytes).unwrap();
    }
    writer.finish().unwrap().into_inner()
}

fn noop_wasm() -> Vec<u8> {
    wat::parse_str(
        r#"(module
            (memory (export "memory") 1 4)
            (data (i32.const 1024) "\7b\22ok\22:[]\7d")
            (func (export "iris_abi_version") (result i32) i32.const 2)
            (func (export "iris_alloc") (param i32) (result i32) i32.const 2048)
            (func (export "iris_dealloc") (param i32 i32))
            (func (export "iris_on_event") (param i32 i32) (result i64)
                i64.const 4398046511113)
        )"#,
    )
    .unwrap()
}

fn trap_on_init_wasm() -> Vec<u8> {
    wat::parse_str(
        r#"(module
            (memory (export "memory") 1 4)
            (func (export "iris_abi_version") (result i32) i32.const 2)
            (func (export "iris_alloc") (param i32) (result i32) i32.const 2048)
            (func (export "iris_dealloc") (param i32 i32))
            (func (export "iris_on_event") (param i32 i32) (result i64)
                unreachable)
        )"#,
    )
    .unwrap()
}

fn trap_on_command_wasm() -> Vec<u8> {
    let needle = u64::from_le_bytes(*b"\"command");
    wat::parse_str(format!(
        r#"(module
            (memory (export "memory") 4 8)
            (data (i32.const 1024) "\7b\22ok\22:[]\7d")
            (func (export "iris_abi_version") (result i32) i32.const 2)
            (func (export "iris_alloc") (param i32) (result i32) i32.const 16384)
            (func (export "iris_dealloc") (param i32 i32))
            (func $has8 (param $ptr i32) (param $len i32) (result i32)
                (local $i i32)
                (block $end (loop $scan
                    local.get $i i32.const 8 i32.add local.get $len i32.gt_u br_if $end
                    local.get $ptr local.get $i i32.add i64.load align=1 i64.const {needle} i64.eq
                    if i32.const 1 return end
                    local.get $i i32.const 1 i32.add local.set $i br $scan))
                i32.const 0)
            (func (export "iris_on_event") (param $ptr i32) (param $len i32) (result i64)
                local.get $ptr local.get $len call $has8
                if unreachable end
                i64.const 4398046511113)
        )"#
    ))
    .unwrap()
}

fn reply_on_tag_wasm(tag8: &[u8; 8], reply_json: &str) -> Vec<u8> {
    let needle = u64::from_le_bytes(*tag8);
    let reply_esc = esc_wat_bytes(reply_json);
    let reply_packed = (2048_u64 << 32) | reply_json.len() as u64;
    let empty_packed = (16384_u64 << 32) | 9_u64;
    wat::parse_str(format!(
        r#"(module
            (memory (export "memory") 4 8)
            (data (i32.const 2048) "{reply_esc}")
            (data (i32.const 16384) "\7b\22ok\22:[]\7d")
            (func (export "iris_abi_version") (result i32) i32.const 2)
            (func (export "iris_alloc") (param i32) (result i32) i32.const 32768)
            (func (export "iris_dealloc") (param i32 i32))
            (func $has8 (param $ptr i32) (param $len i32) (result i32)
                (local $i i32)
                (block $end (loop $scan
                    local.get $i i32.const 8 i32.add local.get $len i32.gt_u br_if $end
                    local.get $ptr local.get $i i32.add i64.load align=1 i64.const {needle} i64.eq
                    if i32.const 1 return end
                    local.get $i i32.const 1 i32.add local.set $i br $scan))
                i32.const 0)
            (func (export "iris_on_event") (param $ptr i32) (param $len i32) (result i64)
                local.get $ptr local.get $len call $has8
                if (result i64) i64.const {reply_packed} else i64.const {empty_packed} end)
        )"#
    ))
    .unwrap()
}

fn install_user_archive(
    installer: &mut Installer,
    bytes: &[u8],
    grants: Option<BTreeSet<Capability>>,
    previous: Option<(String, [u8; 32])>,
) -> crate::installation::Installed {
    let pkg = Package::from_zip(bytes, Provenance::User).unwrap();
    let granted = grants.unwrap_or_else(|| pkg.manifest.permissions.iter().copied().collect());
    installer
        .install(
            bytes,
            Approval {
                digest: pkg.digest,
                grants: granted,
                network: pkg.manifest.network,
                previous,
            },
        )
        .unwrap()
}

fn safe_svg(label: &str) -> String {
    format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path d="M4 4h16v16H4z"/><!-- {label} --></svg>"#
    )
}

fn declarative_workbench_archive(
    id: &str,
    version: &str,
    svg_label: &str,
    with_wasm: Option<&[u8]>,
    perms: &[Capability],
) -> Vec<u8> {
    let view = WorkbenchViewDoc::new(ViewNode::Flow {
        id: Some("root".into()),
        direction: FlowDirection::Column,
        compact_below: None,
        gap: Some(8.0),
        padding: Some(8.0),
        background: None,
        children: vec![
            ViewNode::Viewport { id: "stage".into() },
            ViewNode::Slot {
                id: "slot_a".into(),
                accept: "transport_extra".into(),
            },
            ViewNode::Region {
                id: "marks".into(),
                fallback: Vec::new(),
            },
        ],
    });
    let slot_view = WorkbenchViewDoc::new(ViewNode::Text {
        id: Some("badge".into()),
        bind: None,
        value: Some("Slot OK".into()),
        message_key: None,
        format: None,
        center: None,
        foreground: None,
        font_size: None,
    });
    let en_locale = LocaleCatalog {
        messages: BTreeMap::from([("title".into(), "Workbench Title".into())]),
    };
    let zh_locale = LocaleCatalog {
        messages: BTreeMap::from([("title".into(), "工作台标题".into())]),
    };
    let workbench = WorkbenchSpec {
        view: "assets/main.json".into(),
        window: None,
        icons: BTreeMap::from([("play".into(), "assets/icon.svg".into())]),
        auxiliary: Vec::new(),
    };
    let locales = PluginLocalesSpec {
        default_locale: "en".into(),
        files: BTreeMap::from([
            ("en".into(), "assets/en.json".into()),
            ("zh-Hans".into(), "assets/zh.json".into()),
        ]),
    };
    let component_slots = vec![ComponentSlotSpec {
        id: "extra_badge".into(),
        slot_kind: "transport_extra".into(),
        view: "assets/slot.json".into(),
        title: Some("Extra Badge".into()),
    }];
    let preset = PresetSpec {
        name: "Workbench Preset".into(),
        description: None,
        icon: None,
        layout: None,
        playback: None,
        open_source_id: None,
    };
    let manifest = serde_json::json!({
        "id": id,
        "name": id,
        "version": version,
        "api_version": iris_api::PLUGIN_API_VERSION,
        "protocol": 2,
        "abi": 2,
        "entry": with_wasm.map(|_| "plugin.wasm"),
        "permissions": perms,
        "commands": [{"id": "go", "title": "Go"}],
        "preset": preset,
        "workbench": workbench,
        "locales": locales,
        "component_slots": component_slots,
    });
    let manifest_bytes = serde_json::to_vec(&manifest).unwrap();
    let view_bytes = serde_json::to_vec(&view).unwrap();
    let slot_bytes = serde_json::to_vec(&slot_view).unwrap();
    let en_bytes = serde_json::to_vec(&en_locale).unwrap();
    let zh_bytes = serde_json::to_vec(&zh_locale).unwrap();
    let svg_bytes = safe_svg(svg_label).into_bytes();

    let mut entries: Vec<(&str, &[u8])> = vec![
        ("plugin.json", &manifest_bytes),
        ("assets/main.json", &view_bytes),
        ("assets/slot.json", &slot_bytes),
        ("assets/en.json", &en_bytes),
        ("assets/zh.json", &zh_bytes),
        ("assets/icon.svg", &svg_bytes),
    ];
    if let Some(wasm) = with_wasm {
        entries.push(("plugin.wasm", wasm));
    }
    zip_entries(&entries)
}

#[test]
fn safe_mode_zero_host_guarantee_annotations_inventory_and_uninstall() {
    let dir = TestDir::new("safe-mode");
    let plugins_root = dir.0.join("plugins-v2");
    let mut installer = Installer::new(plugins_root.clone(), Ledger::default());

    let manifest = serde_json::json!({
        "id": "vendor.safe",
        "name": "Safe Fixture",
        "version": "1.0.0",
        "api_version": iris_api::PLUGIN_API_VERSION,
        "protocol": 2,
        "abi": 2,
        "entry": "plugin.wasm",
        "permissions": ["notifications"],
    });
    let archive = zip_entries(&[
        ("plugin.json", &serde_json::to_vec(&manifest).unwrap()),
        ("plugin.wasm", &noop_wasm()),
    ]);
    let installed = install_user_archive(&mut installer, &archive, None, None);

    // Record a persisted 2-strike fault so Safe Mode inventory surfaces it read-only.
    let faults = FaultStore::new(&plugins_root);
    let _ = faults
        .record_init_failure(
            &installed.installation_id,
            "1.0.0",
            installed.digest,
            InitFailureCause::WasmFault(ErrorCode::Internal),
            false,
        )
        .unwrap();
    let _ = faults
        .record_init_failure(
            &installed.installation_id,
            "1.0.0",
            installed.digest,
            InitFailureCause::WasmFault(ErrorCode::Internal),
            false,
        )
        .unwrap();

    // Open Safe Mode host: ZERO runtime, hub, io pool, threads, or Wasm.
    let safe_host = PluginHost::open_safe_mode(Some(dir.0.clone()));
    assert!(safe_host.is_safe_mode());
    let snap = safe_host.telemetry();
    assert!(snap.safe_mode_active);
    assert_eq!(snap.wasm_compiles, 0);
    assert_eq!(snap.wasm_instantiations, 0);
    assert_eq!(snap.guest_entry_calls, 0);
    assert_eq!(snap.active_control_instances, 0);
    assert_eq!(safe_host.control_stores_used(), 0);

    // Opening a window in Safe Mode returns a permanently silent disconnected session.
    let (mut session, _) = safe_host.open_window(&[], "dark");
    assert!(!session.is_connected());
    assert!(session.poll().notices.is_empty());
    assert_eq!(safe_host.control_stores_used(), 0);

    // Local host photo annotation continues to work safely in Safe Mode.
    let ann_job = safe_host
        .begin_host_annotation()
        .expect("Safe Mode must permit local host annotations without spawning Hub");
    assert!(safe_host.host_bytes_used() > 0);
    drop(ann_job);
    assert_eq!(safe_host.host_bytes_used(), 0);

    // Read-only inventory surfaces installed plugin + persisted fault metadata.
    let inv = safe_host.read_safe_mode_inventory();
    assert!(inv.corrupt_error.is_none());
    assert_eq!(inv.plugins.len(), 1);
    assert_eq!(inv.plugins[0].plugin_id, "vendor.safe");
    assert!(inv.plugins[0].fault_suspended);
    assert_eq!(inv.plugins[0].consecutive_init_failures, 2);

    // Safe Mode uninstall rejects bundled `iris.*` and cleanly removes user plugins.
    assert_eq!(
        safe_host.safe_mode_uninstall("iris.guides", true),
        Err(ErrorCode::Denied)
    );
    safe_host.safe_mode_uninstall("vendor.safe", true).unwrap();
    assert!(safe_host.read_safe_mode_inventory().plugins.is_empty());
    assert_eq!(safe_host.telemetry().wasm_instantiations, 0);

    // Fail-Closed corrupt `plugins-v2` (regular file instead of directory) is preserved on disk.
    let corrupt_dir = TestDir::new("safe-mode-corrupt");
    let corrupt_path = corrupt_dir.0.join("plugins-v2");
    std::fs::write(&corrupt_path, b"corrupt-sentinel").unwrap();
    let corrupt_host = PluginHost::open_safe_mode(Some(corrupt_dir.0.clone()));
    let corrupt_inv = corrupt_host.read_safe_mode_inventory();
    assert!(corrupt_inv.corrupt_error.is_some());
    assert_eq!(std::fs::read(&corrupt_path).unwrap(), b"corrupt-sentinel");

    // Normal host shutdown permanently blocks late `open_window` from recreating Hub.
    let normal_dir = TestDir::new("shutdown-guard");
    let normal =
        PluginHost::open_in(&normal_dir.0, CredentialVault::in_memory(), &[], false).unwrap();
    let (w1, _) = normal.open_window(&[], "dark");
    assert!(w1.is_connected());
    drop(w1);
    normal.shutdown();
    let (late, _) = normal.open_window(&[], "dark");
    assert!(!late.is_connected());
    assert_eq!(normal.control_stores_used(), 0);
}

#[test]
fn fifty_enabled_wasm_plugins_discover_statically_with_zero_wasm_and_coalesce_window_activation() {
    let dir = TestDir::new("lazy-50");
    let plugins_root = dir.0.join("plugins-v2");
    let mut installer = Installer::new(plugins_root, Ledger::default());

    let wasm = noop_wasm();
    for idx in 0..50 {
        let id = format!("vendor.p{idx:02}");
        let mut manifest = serde_json::json!({
            "id": id,
            "name": format!("Plugin {idx:02}"),
            "version": "1.0.0",
            "api_version": iris_api::PLUGIN_API_VERSION,
            "protocol": 2,
            "abi": 2,
            "entry": "plugin.wasm",
            "permissions": ["media_source", "url_resolver"],
            "commands": [{"id": "add", "title": "Add"}],
            "source_provider": SourceProviderSpec {
                label: format!("Provider {idx:02}"),
                short_name: Some(format!("P{idx:02}")),
                add_command_id: "add".into(),
            },
        });
        if idx == 0 {
            manifest["url_patterns"] = serde_json::json!(["https://example.test/*"]);
        }
        let archive = zip_entries(&[
            ("plugin.json", &serde_json::to_vec(&manifest).unwrap()),
            ("plugin.wasm", &wasm),
        ]);
        install_user_archive(&mut installer, &archive, None, None);
    }

    // Also install 1 pure declarative workbench package (0 Wasm).
    let decl_wb = declarative_workbench_archive("vendor.decl_wb", "1.0.0", "decl", None, &[]);
    install_user_archive(&mut installer, &decl_wb, None, None);

    let host = PluginHost::open_in(&dir.0, CredentialVault::in_memory(), &[], false).unwrap();
    let (mut win_a, _) = host.open_window(&[], "dark");
    let (mut win_b, _) = host.open_window(&[], "dark");

    wait(|| {
        win_a.poll();
        win_b.poll();
        win_a.list().len() == 51
            && win_b.list().len() == 51
            && win_a.list().iter().any(|p| {
                p.id == "vendor.decl_wb"
                    && p.status == PluginStatus::Ready
                    && p.runtime_state == RuntimeState::DeclarativeApplied
            })
    });

    // Strict zero-Wasm discovery invariants with 50 enabled Wasm plugins + 1 declarative workbench.
    let t0 = host.telemetry();
    assert_eq!(t0.discovered_count, 51);
    assert!(t0.manifest_reads >= 51);
    assert_eq!(t0.wasm_compiles, 0);
    assert_eq!(t0.wasm_instantiations, 0);
    assert_eq!(t0.guest_entry_calls, 0);
    assert_eq!(t0.active_control_instances, 0);
    assert_eq!(host.control_stores_used(), 0);

    for idx in 0..50 {
        let id = format!("vendor.p{idx:02}");
        let info = win_a.list().iter().find(|p| p.id == id).unwrap();
        assert_eq!(info.status, PluginStatus::Dormant);
        assert_eq!(info.runtime_state, RuntimeState::Dormant);
    }
    // Static manifest contributions are visible while Dormant.
    assert_eq!(win_a.source_providers().len(), 50);
    assert_eq!(win_a.url_resolvers(None).len(), 1);
    assert_eq!(win_a.workbenches().len(), 1);
    assert!(win_a.workbench_bundle("vendor.decl_wb").is_some());
    assert_eq!(win_a.component_slots(None).len(), 1);
    assert!(win_a.preset_for("vendor.decl_wb").is_some());
    assert!(win_a.commands().len() >= 51);

    // Activate 1 Wasm plugin in Window A ONLY: Window B stays isolated and 49 others stay Dormant.
    win_a.activate_plugin("vendor.p00").unwrap();
    wait(|| {
        win_a.poll();
        win_b.poll();
        win_a.is_ready("vendor.p00")
    });
    let t1 = host.telemetry();
    assert_eq!(t1.wasm_compiles, 1);
    assert_eq!(t1.wasm_instantiations, 1);
    assert_eq!(t1.active_control_instances, 1);
    assert_eq!(host.control_stores_used(), 1);
    assert!(!win_b.is_ready("vendor.p00"));

    // Window B broadcasts MediaOpened: must NOT wake dormant plugins or attach Window B to p00.
    let _ = win_b.broadcast(&HostEvent::MediaOpened {
        generation: win_b.generation(),
        snapshot: PlaybackSnapshot::default(),
    });
    std::thread::sleep(Duration::from_millis(50));
    win_b.poll();
    assert!(!win_b.is_ready("vendor.p00"));
    assert_eq!(host.telemetry().wasm_instantiations, 1);

    // Coalesced multi-window activation for `vendor.p01`: Window A + Window B => ONE compile/instance.
    win_a.activate_plugin("vendor.p01").unwrap();
    win_b.activate_plugin("vendor.p01").unwrap();
    wait(|| {
        win_a.poll();
        win_b.poll();
        win_a.is_ready("vendor.p01") && win_b.is_ready("vendor.p01")
    });
    let t2 = host.telemetry();
    assert_eq!(t2.wasm_instantiations, 2);
    assert_eq!(t2.active_control_instances, 2);
    assert_eq!(host.control_stores_used(), 2);

    win_a.shutdown();
    win_b.shutdown();
    drop((win_a, win_b));
    host.shutdown();
    wait(|| host.host_bytes_used() == 0 && host.control_stores_used() == 0);
}

#[test]
fn dependency_driven_standby_reclaim_module_cache_hit_and_stream_preservation() {
    let dir = TestDir::new("standby");
    let plugins_root = dir.0.join("plugins-v2");
    let mut installer = Installer::new(plugins_root, Ledger::default());

    let manifest = serde_json::json!({
        "id": "vendor.standby",
        "name": "Standby Fixture",
        "version": "1.0.0",
        "api_version": iris_api::PLUGIN_API_VERSION,
        "protocol": 2,
        "abi": 2,
        "entry": "plugin.wasm",
        "permissions": ["read_state"],
    });
    let archive = zip_entries(&[
        ("plugin.json", &serde_json::to_vec(&manifest).unwrap()),
        ("plugin.wasm", &noop_wasm()),
    ]);
    let installed = install_user_archive(&mut installer, &archive, None, None);

    let host = PluginHost::open_in(&dir.0, CredentialVault::in_memory(), &[], false).unwrap();
    let (mut ws, _) = host.open_window(&[], "dark");
    host.set_standby_ttl(Duration::from_millis(60)).unwrap();

    wait(|| {
        ws.poll();
        ws.list().iter().any(|p| p.id == "vendor.standby")
    });
    ws.activate_plugin("vendor.standby").unwrap();
    wait(|| {
        ws.poll();
        ws.is_ready("vendor.standby")
            && ws.list().iter().any(|p| {
                p.id == "vendor.standby"
                    && matches!(
                        &p.runtime_state,
                        RuntimeState::Running { reasons }
                            if reasons.contains(&RuntimeReason::ActiveUi(1))
                    )
            })
    });
    assert_eq!(host.telemetry().wasm_compiles, 1);
    assert_eq!(host.telemetry().wasm_instantiations, 1);

    // Releasing UI dependency transitions to Standby and reclaims ControlStore after TTL.
    ws.release_plugin_ui("vendor.standby").unwrap();
    wait(|| {
        ws.poll();
        host.telemetry().active_control_instances == 0
            && host.control_stores_used() == 0
            && ws.list().iter().any(|p| {
                p.id == "vendor.standby"
                    && p.status == PluginStatus::Dormant
                    && p.runtime_state == RuntimeState::Dormant
            })
    });

    // Ordinary Tick broadcast must NOT wake a Dormant plugin.
    let _ = ws.broadcast(&HostEvent::Tick {
        generation: ws.generation(),
        position: 1.0,
        duration: 10.0,
        paused: false,
    });
    std::thread::sleep(Duration::from_millis(40));
    ws.poll();
    assert_eq!(host.telemetry().wasm_instantiations, 1);

    // Re-activating hits compiled Module cache (0 extra compiles) and creates a fresh instance.
    ws.activate_plugin("vendor.standby").unwrap();
    wait(|| {
        ws.poll();
        ws.is_ready("vendor.standby")
    });
    let after_re = host.telemetry();
    assert_eq!(after_re.wasm_compiles, 1);
    assert!(after_re.module_cache_hits >= 1);
    assert_eq!(after_re.wasm_instantiations, 2);

    // Active stream dependency prevents standby eviction past TTL and reports Streaming(1).
    let resources = host.resources().unwrap();
    let stream_lease = resources
        .ledger
        .reserve(
            &installed.installation_id,
            &[(Resource::PlaybackSession, 1)],
        )
        .unwrap();
    ws.release_plugin_ui("vendor.standby").unwrap();
    std::thread::sleep(Duration::from_millis(160));
    wait(|| {
        ws.poll();
        ws.is_ready("vendor.standby")
            && ws.list().iter().any(|p| {
                p.id == "vendor.standby"
                    && matches!(
                        &p.runtime_state,
                        RuntimeState::Running { reasons }
                            if reasons.contains(&RuntimeReason::Streaming(1))
                    )
            })
    });
    assert_eq!(host.telemetry().active_control_instances, 1);

    // Dropping the stream lease allows standby eviction to proceed cleanly.
    drop(stream_lease);
    wait(|| {
        ws.poll();
        host.telemetry().active_control_instances == 0
            && ws
                .list()
                .iter()
                .any(|p| p.id == "vendor.standby" && p.status == PluginStatus::Dormant)
    });

    ws.shutdown();
    drop(ws);
    host.shutdown();
    wait(|| host.host_bytes_used() == 0 && host.control_stores_used() == 0);
}

#[test]
fn fault_isolation_two_strike_persistence_update_one_strike_rollback_and_runtime_auto_pause() {
    let dir = TestDir::new("fault-isolation");
    let plugins_root = dir.0.join("plugins-v2");
    let state_dir = dir.0.join("state");
    std::fs::create_dir_all(&state_dir).unwrap();
    let mut installer = Installer::new(plugins_root.clone(), Ledger::default());

    // 1. Attributable init-trap plugin (`vendor.trap`): 2 strikes -> persisted FaultSuspended.
    let trap_manifest_v1 = serde_json::json!({
        "id": "vendor.trap",
        "name": "Trap Fixture",
        "version": "1.0.0",
        "api_version": iris_api::PLUGIN_API_VERSION,
        "protocol": 2,
        "abi": 2,
        "entry": "plugin.wasm",
        "permissions": ["notifications"],
    });
    let trap_v1 = zip_entries(&[
        (
            "plugin.json",
            &serde_json::to_vec(&trap_manifest_v1).unwrap(),
        ),
        ("plugin.wasm", &trap_on_init_wasm()),
    ]);
    let trap_rec = install_user_archive(&mut installer, &trap_v1, None, None);

    // External/host errors must NEVER increment consecutive_init_failures.
    let fault_store = FaultStore::new(&plugins_root);
    let non_attr = fault_store
        .record_init_failure(
            &trap_rec.installation_id,
            "1.0.0",
            trap_rec.digest,
            InitFailureCause::ExternalOrHost(ErrorCode::Cancelled),
            false,
        )
        .unwrap();
    assert_eq!(non_attr.consecutive_init_failures, 0);
    assert!(!non_attr.suspended);

    // 2. Runtime-crash plugin (`vendor.rtcrash`): succeeds Init, traps on Command.
    let rtcrash_manifest = serde_json::json!({
        "id": "vendor.rtcrash",
        "name": "Runtime Crash Fixture",
        "version": "1.0.0",
        "api_version": iris_api::PLUGIN_API_VERSION,
        "protocol": 2,
        "abi": 2,
        "entry": "plugin.wasm",
        "permissions": ["notifications"],
        "commands": [{"id": "boom", "title": "Boom"}],
    });
    let rtcrash_pkg = zip_entries(&[
        (
            "plugin.json",
            &serde_json::to_vec(&rtcrash_manifest).unwrap(),
        ),
        ("plugin.wasm", &trap_on_command_wasm()),
    ]);
    install_user_archive(&mut installer, &rtcrash_pkg, None, None);

    // 3. Update candidate (`vendor.upg`): v1 good -> v2 PendingFirstUse traps -> 1-strike rollback!
    let upg_manifest = |ver: &str, perms: &[&str]| {
        serde_json::json!({
            "id": "vendor.upg",
            "name": "Upgrade Fixture",
            "version": ver,
            "api_version": iris_api::PLUGIN_API_VERSION,
            "protocol": 2,
            "abi": 2,
            "entry": "plugin.wasm",
            "permissions": perms,
        })
    };
    let upg_v1_pkg = zip_entries(&[
        (
            "plugin.json",
            &serde_json::to_vec(&upg_manifest("1.0.0", &["notifications", "ui_status"])).unwrap(),
        ),
        ("plugin.wasm", &noop_wasm()),
    ]);
    let upg_v1 = install_user_archive(&mut installer, &upg_v1_pkg, None, None);
    let confirmed_state_path = state_dir.join(format!("{}.json", upg_v1.installation_id));
    let staged_state_path = state_dir.join(format!("{}.staged.json", upg_v1.installation_id));
    std::fs::write(&confirmed_state_path, br#"{"k":"stable-v1"}"#).unwrap();

    // Upgrade v1 -> v2 (PendingFirstUse, traps on init, and revokes `ui_status`!).
    let upg_v2_pkg = zip_entries(&[
        (
            "plugin.json",
            &serde_json::to_vec(&upg_manifest("2.0.0", &["notifications"])).unwrap(),
        ),
        ("plugin.wasm", &trap_on_init_wasm()),
    ]);
    let upg_v2 = install_user_archive(
        &mut installer,
        &upg_v2_pkg,
        Some(BTreeSet::from([Capability::Notifications])),
        Some((upg_v1.installation_id.clone(), upg_v1.digest)),
    );
    assert_eq!(upg_v2.commit_state, UpdateCommitState::PendingFirstUse);
    std::fs::write(&staged_state_path, br#"{"k":"dirty-v2"}"#).unwrap();

    // Run host 1: test 2-strike FaultSuspended, 1-strike update rollback, and runtime auto-pause.
    {
        let host = PluginHost::open_in(&dir.0, CredentialVault::in_memory(), &[], false).unwrap();
        let (mut ws, _) = host.open_window(&[], "dark");
        wait(|| {
            ws.poll();
            ws.list().len() == 3
        });

        // Strike 1 on `vendor.trap` -> Failed, NOT yet FaultSuspended.
        ws.activate_plugin("vendor.trap").unwrap();
        wait(|| {
            ws.poll();
            ws.list()
                .iter()
                .any(|p| p.id == "vendor.trap" && matches!(p.status, PluginStatus::Failed(_)))
        });
        assert_ne!(
            ws.list()
                .iter()
                .find(|p| p.id == "vendor.trap")
                .unwrap()
                .status,
            PluginStatus::FaultSuspended
        );

        // Strike 2 on `vendor.trap` -> FaultSuspended (persisted).
        ws.activate_plugin("vendor.trap").unwrap();
        wait(|| {
            ws.poll();
            ws.list().iter().any(|p| {
                p.id == "vendor.trap"
                    && p.status == PluginStatus::FaultSuspended
                    && matches!(
                        p.runtime_state,
                        RuntimeState::FaultSuspended {
                            consecutive_init_failures: 2,
                            ..
                        }
                    )
            })
        });

        // 1st failure on `PendingFirstUse` candidate `vendor.upg` v2 -> immediate rollback to v1!
        ws.activate_plugin("vendor.upg").unwrap();
        wait(|| {
            ws.poll();
            installer
                .record("vendor.upg")
                .unwrap()
                .is_some_and(|r| r.digest == upg_v1.digest)
        });
        let rolled = installer.record("vendor.upg").unwrap().unwrap();
        assert_eq!(rolled.digest, upg_v1.digest);
        assert_eq!(rolled.commit_state, UpdateCommitState::Confirmed);
        assert_eq!(
            rolled.grants,
            BTreeSet::from([Capability::Notifications]),
            "rollback must NEVER resurrect revoked ui_status permission"
        );
        assert!(
            !staged_state_path.exists(),
            "staged v2 state must be discarded"
        );
        assert_eq!(
            std::fs::read(&confirmed_state_path).unwrap(),
            br#"{"k":"stable-v1"}"#,
            "confirmed v1 state must remain intact"
        );

        // Runtime crash after ready -> runtime_auto_paused = true, no cross-restart suspension.
        ws.activate_plugin("vendor.rtcrash").unwrap();
        wait(|| {
            ws.poll();
            ws.is_ready("vendor.rtcrash")
        });
        let _ = ws.send_user_event(
            "vendor.rtcrash",
            HostEvent::Command {
                id: "boom".into(),
                snapshot: None,
            },
        );
        wait(|| {
            ws.poll();
            ws.list().iter().any(|p| {
                p.id == "vendor.rtcrash"
                    && p.runtime_auto_paused
                    && matches!(p.status, PluginStatus::Failed(_))
            })
        });

        ws.shutdown();
        drop(ws);
        host.shutdown();
        wait(|| host.host_bytes_used() == 0 && host.control_stores_used() == 0);
    }

    // Run host 2 (fresh restart): `vendor.trap` stays FaultSuspended; `vendor.rtcrash` is Dormant!
    {
        let host = PluginHost::open_in(&dir.0, CredentialVault::in_memory(), &[], false).unwrap();
        let (mut ws, _) = host.open_window(&[], "dark");
        wait(|| {
            ws.poll();
            ws.list().len() == 3
        });
        let trap_info = ws.list().iter().find(|p| p.id == "vendor.trap").unwrap();
        assert_eq!(trap_info.status, PluginStatus::FaultSuspended);
        let rt_info = ws.list().iter().find(|p| p.id == "vendor.rtcrash").unwrap();
        assert_eq!(rt_info.status, PluginStatus::Dormant);
        assert!(!rt_info.runtime_auto_paused);

        // Normal activation of a FaultSuspended plugin is rejected with Denied (0 instantiations).
        ws.activate_plugin("vendor.trap").unwrap();
        wait(|| {
            ws.poll().notices.iter().any(|n| {
                matches!(
                    n,
                    Notice::Error {
                        plugin: Some(p),
                        code: ErrorCode::Denied,
                        ..
                    } if p == "vendor.trap"
                )
            })
        });
        assert_eq!(host.telemetry().wasm_instantiations, 0);

        // Explicit one-shot manual retry runs 1 attempt and re-suspends when still failing.
        ws.retry_suspended_plugin("vendor.trap").unwrap();
        wait(|| {
            ws.poll();
            host.telemetry().wasm_instantiations == 1
                && ws
                    .list()
                    .iter()
                    .any(|p| p.id == "vendor.trap" && p.status == PluginStatus::FaultSuspended)
        });

        ws.shutdown();
        drop(ws);
        host.shutdown();
        wait(|| host.host_bytes_used() == 0 && host.control_stores_used() == 0);
    }

    // Upgrade `vendor.upg` v1 -> v3 (PendingFirstUse, working Wasm) with staged state -> commits atomically!
    let upg_v3_pkg = zip_entries(&[
        (
            "plugin.json",
            &serde_json::to_vec(&upg_manifest("3.0.0", &["notifications"])).unwrap(),
        ),
        ("plugin.wasm", &noop_wasm()),
    ]);
    let upg_v3 = install_user_archive(
        &mut installer,
        &upg_v3_pkg,
        Some(BTreeSet::from([Capability::Notifications])),
        Some((upg_v1.installation_id.clone(), upg_v1.digest)),
    );
    assert_eq!(upg_v3.commit_state, UpdateCommitState::PendingFirstUse);
    let v1_obj_path = plugins_root.join("objects").join(&upg_v1.object);
    assert!(v1_obj_path.exists());
    std::fs::write(&staged_state_path, br#"{"k":"committed-v3"}"#).unwrap();

    // Also upgrade `vendor.trap` to working 2.0.0: new `(version, digest)` is NOT blocked by 1.0.0!
    let trap_manifest_v2 = serde_json::json!({
        "id": "vendor.trap",
        "name": "Trap Fixture Fixed",
        "version": "2.0.0",
        "api_version": iris_api::PLUGIN_API_VERSION,
        "protocol": 2,
        "abi": 2,
        "entry": "plugin.wasm",
        "permissions": ["notifications"],
    });
    let trap_v2 = zip_entries(&[
        (
            "plugin.json",
            &serde_json::to_vec(&trap_manifest_v2).unwrap(),
        ),
        ("plugin.wasm", &noop_wasm()),
    ]);
    install_user_archive(
        &mut installer,
        &trap_v2,
        None,
        Some((trap_rec.installation_id, trap_rec.digest)),
    );

    let host = PluginHost::open_in(&dir.0, CredentialVault::in_memory(), &[], false).unwrap();
    let (mut ws, _) = host.open_window(&[], "dark");
    wait(|| {
        ws.poll();
        ws.list().len() == 3
    });
    ws.activate_plugin("vendor.upg").unwrap();
    ws.activate_plugin("vendor.trap").unwrap();
    wait(|| {
        ws.poll();
        ws.is_ready("vendor.upg")
            && ws.is_ready("vendor.trap")
            && installer
                .record("vendor.upg")
                .unwrap()
                .is_some_and(|r| r.commit_state == UpdateCommitState::Confirmed)
    });
    assert!(
        !v1_obj_path.exists(),
        "retired previous_good object must be pruned on confirm"
    );
    assert!(
        !staged_state_path.exists(),
        "staged file must be committed and removed"
    );
    assert_eq!(
        std::fs::read(&confirmed_state_path).unwrap(),
        br#"{"k":"committed-v3"}"#
    );

    ws.shutdown();
    drop(ws);
    host.shutdown();
    wait(|| host.host_bytes_used() == 0 && host.control_stores_used() == 0);
}

#[test]
fn workbench_validation_check_archive_versioned_assets_source_summaries_and_regions() {
    // 1. `check_archive_bytes` accepts valid declarative workbench and rejects bad SVG / missing asset / bad API.
    let good_wb = declarative_workbench_archive("vendor.wb_ok", "1.0.0", "ok", None, &[]);
    let ok_report = check_archive_bytes(&good_wb);
    assert!(
        ok_report.valid,
        "unexpected diagnostics: {:?}",
        ok_report.diagnostics
    );
    assert!(ok_report.diagnostics.is_empty());

    let bad_svg_manifest = serde_json::json!({
        "id": "vendor.wb_badsvg",
        "name": "Bad SVG",
        "version": "1.0.0",
        "api_version": iris_api::PLUGIN_API_VERSION,
        "protocol": 2,
        "abi": 2,
        "entry": null,
        "permissions": [],
        "workbench": {
            "view": "assets/main.json",
            "icons": {"play": "assets/evil.svg"}
        }
    });
    let simple_view = serde_json::to_vec(&WorkbenchViewDoc::new(ViewNode::Viewport {
        id: "stage".into(),
    }))
    .unwrap();
    let bad_svg_archive = zip_entries(&[
        (
            "plugin.json",
            &serde_json::to_vec(&bad_svg_manifest).unwrap(),
        ),
        ("assets/main.json", &simple_view),
        (
            "assets/evil.svg",
            br#"<svg xmlns="http://www.w3.org/2000/svg"><script>alert(1)</script></svg>"#,
        ),
    ]);
    let bad_svg_report = check_archive_bytes(&bad_svg_archive);
    assert!(!bad_svg_report.valid);
    assert!(!bad_svg_report.diagnostics.is_empty());

    // 2. Content-addressed versioned assets NEVER cross-contaminate across plugins or digests.
    let dir = TestDir::new("assets-summaries-regions");
    let plugins_root = dir.0.join("plugins-v2");
    let mut installer = Installer::new(plugins_root, Ledger::default());

    let asset_a_v1 =
        declarative_workbench_archive("vendor.asset_a", "1.0.0", "asset-a-v1", None, &[]);
    let asset_b = declarative_workbench_archive("vendor.asset_b", "1.0.0", "asset-b", None, &[]);
    let rec_a_v1 = install_user_archive(&mut installer, &asset_a_v1, None, None);
    let rec_b = install_user_archive(&mut installer, &asset_b, None, None);

    // 3. Plugin publishing `SourceEntrySummary` on Init.
    let pub_reply = serde_json::to_string(&Reply::Ok {
        ok: vec![HostCommand::PublishSourceSummaries {
            source_id: "nas".into(),
            folder_id: None,
            entries: vec![SourceEntrySummary {
                entry_id: "ep1".into(),
                display_name: "Episode One".into(),
                icon: Some("video".into()),
            }],
        }],
    })
    .unwrap();
    let pub_wasm = reply_on_tag_wasm(b":\"init\",", &pub_reply);
    let pub_manifest = serde_json::json!({
        "id": "vendor.summaries",
        "name": "Summaries Fixture",
        "version": "1.0.0",
        "api_version": iris_api::PLUGIN_API_VERSION,
        "protocol": 2,
        "abi": 2,
        "entry": "plugin.wasm",
        "permissions": ["media_source"],
    });
    let pub_pkg = zip_entries(&[
        ("plugin.json", &serde_json::to_vec(&pub_manifest).unwrap()),
        ("plugin.wasm", &pub_wasm),
    ]);
    install_user_archive(&mut installer, &pub_pkg, None, None);

    // 4. Workbench region plugin (`vendor.wb_reg`) with `ReadChapters` vs without.
    let region_reply = serde_json::to_string(&Reply::Ok {
        ok: vec![HostCommand::SetWorkbenchRegion {
            region_id: "marks".into(),
            generation: Generation::default(),
            nodes: vec![DecorNode::Line {
                x1: 0.0,
                y1: 4.0,
                x2: 100.0,
                y2: 4.0,
                width: 2.0,
                color: Color::Accent,
                opacity: 1.0,
            }],
        }],
    })
    .unwrap();
    let reg_wasm = reply_on_tag_wasm(b"\"workben", &region_reply);
    let reg_pkg_with_cap = declarative_workbench_archive(
        "vendor.wb_reg",
        "1.0.0",
        "reg",
        Some(&reg_wasm),
        &[Capability::ReadChapters],
    );
    install_user_archive(&mut installer, &reg_pkg_with_cap, None, None);

    let reg_pkg_no_cap =
        declarative_workbench_archive("vendor.wb_nocap", "1.0.0", "nocap", Some(&reg_wasm), &[]);
    install_user_archive(&mut installer, &reg_pkg_no_cap, None, None);

    {
        let host = PluginHost::open_in(&dir.0, CredentialVault::in_memory(), &[], false).unwrap();
        let (mut ws, _) = host.open_window(&[], "dark");
        wait(|| {
            ws.poll();
            ws.list().len() == 5
        });

        // Verify immutable content-addressed asset lookup separates A and B.
        let bytes_a = ws
            .load_package_asset(
                &rec_a_v1.installation_id,
                rec_a_v1.digest,
                "assets/icon.svg",
            )
            .unwrap();
        let bytes_b = ws
            .load_package_asset(&rec_b.installation_id, rec_b.digest, "assets/icon.svg")
            .unwrap();
        assert!(
            std::str::from_utf8(&bytes_a)
                .unwrap()
                .contains("asset-a-v1")
        );
        assert!(std::str::from_utf8(&bytes_b).unwrap().contains("asset-b"));

        // Activate `vendor.summaries` so it persists `SourceEntrySummary`.
        ws.activate_plugin("vendor.summaries").unwrap();
        wait(|| {
            ws.poll();
            ws.source_summaries().iter().any(|(pid, sid, entries)| {
                *pid == "vendor.summaries"
                    && *sid == "nas"
                    && entries.len() == 1
                    && entries[0].entry_id == "ep1"
            })
        });

        // `request_workbench_region` enforces `ReadChapters` when chapters non-empty.
        let chapter = ApiChapter {
            start_ms: 1000.into(),
            title: "Opening".into(),
        };
        assert_eq!(
            ws.request_workbench_region(
                "vendor.wb_nocap",
                "marks",
                [200.0, 20.0],
                120.0,
                std::slice::from_ref(&chapter),
            ),
            Err(ErrorCode::Denied)
        );
        ws.request_workbench_region(
            "vendor.wb_reg",
            "marks",
            [200.0, 20.0],
            120.0,
            std::slice::from_ref(&chapter),
        )
        .unwrap();
        wait(|| {
            ws.poll();
            ws.workbench_region_nodes("vendor.wb_reg", "marks").len() == 1
        });
        // Media advance clears dynamic workbench region nodes immediately.
        ws.advance_media().unwrap();
        assert!(
            ws.workbench_region_nodes("vendor.wb_reg", "marks")
                .is_empty()
        );

        ws.shutdown();
        drop(ws);
        host.shutdown();
        wait(|| host.host_bytes_used() == 0 && host.control_stores_used() == 0);
    }

    // Upgrade `vendor.asset_a` v1 -> v2 and reopen a fresh host:
    // - Old `(a_inst, a_v1_digest)` asset MUST return `None` (no fallback to v2 or B!).
    // - Persisted `SourceEntrySummary` is immediately visible while `vendor.summaries` is Dormant (0 Wasm!).
    let asset_a_v2 =
        declarative_workbench_archive("vendor.asset_a", "2.0.0", "asset-a-v2", None, &[]);
    let rec_a_v2 = install_user_archive(
        &mut installer,
        &asset_a_v2,
        None,
        Some((rec_a_v1.installation_id.clone(), rec_a_v1.digest)),
    );

    let host2 = PluginHost::open_in(&dir.0, CredentialVault::in_memory(), &[], false).unwrap();
    let (mut ws2, _) = host2.open_window(&[], "dark");
    wait(|| {
        ws2.poll();
        ws2.list().len() == 5
    });
    assert_eq!(host2.telemetry().wasm_instantiations, 0);
    assert!(
        ws2.load_package_asset(
            &rec_a_v1.installation_id,
            rec_a_v1.digest,
            "assets/icon.svg"
        )
        .is_none(),
        "old content_digest asset address must NEVER fall back to newer version or another package"
    );
    let bytes_a_v2 = ws2
        .load_package_asset(
            &rec_a_v2.installation_id,
            rec_a_v2.digest,
            "assets/icon.svg",
        )
        .unwrap();
    assert!(
        std::str::from_utf8(&bytes_a_v2)
            .unwrap()
            .contains("asset-a-v2")
    );
    assert!(ws2.source_summaries().iter().any(|(pid, sid, entries)| {
        *pid == "vendor.summaries" && *sid == "nas" && entries[0].display_name == "Episode One"
    }));

    // Disabling hides source summaries immediately.
    let _ = ws2.set_enabled_with_snapshot("vendor.summaries", false, PlaybackSnapshot::default());
    wait(|| {
        ws2.poll();
        ws2.source_summaries().is_empty()
    });

    ws2.shutdown();
    drop(ws2);
    host2.shutdown();
    wait(|| host2.host_bytes_used() == 0 && host2.control_stores_used() == 0);
}
