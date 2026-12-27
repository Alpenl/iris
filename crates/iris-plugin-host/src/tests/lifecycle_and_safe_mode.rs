use crate::{
    ActionKind, BrowseTarget, Notice, PluginHost, PluginStatus, RuntimeReason, RuntimeState,
    check_archive_bytes,
    installation::{Approval, FaultStore, InitFailureCause, Installer, UpdateCommitState},
    ledger::{Ledger, Resource},
    network::NetworkGrant,
    package::{Package, Provenance},
    storage::{Storage, StorageExecutor},
};
use iris_api::{
    Color, DecorNode, FlowDirection, LocaleCatalog, PluginLocalesSpec, PluginModal, PresetSpec,
    SourceProviderSpec, ViewNode, WorkbenchSpec, WorkbenchViewDoc,
    v2::{
        Capability, ComponentSlotSpec, ErrorCode, Generation, HostCommand, HostEvent, HostRule, Id,
        NetworkDeclaration, Reply, Role, SourceEntrySummary,
        enhance::Chapter as ApiChapter,
        source::{PlaybackSnapshot, SourceDescriptor},
        task::{CredentialBucket, Task},
    },
};
use iris_base::net::http_client::HttpCancel;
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
    fn installer(&self) -> Installer {
        Installer::new(
            self.0.join("plugins-v2"),
            self.0.join("plugin-v2-state"),
            Ledger::default(),
        )
    }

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

fn state_write_on_init_wasm(key: &str, value: &str, trap_on_completed: bool) -> Vec<u8> {
    let task_json = serde_json::to_string(&Task::StateWrite {
        key: key.into(),
        value: Some(value.into()),
    })
    .unwrap();
    let task_esc = esc_wat_bytes(&task_json);
    let task_len = task_json.len();
    let init_needle = u64::from_le_bytes(*b":\"init\",");
    let completed_needle = u64::from_le_bytes(*b"complete");
    let empty_packed = (4096_u64 << 32) | 9_u64;
    let on_completed = if trap_on_completed {
        format!(
            "local.get $ptr local.get $len i64.const {completed_needle} call $has8 if unreachable end"
        )
    } else {
        String::new()
    };
    wat::parse_str(format!(
        r#"(module
            (import "iris_v2" "host_submit" (func $submit (param i32 i32) (result i64)))
            (memory (export "memory") 4 8)
            (data (i32.const 1024) "{task_esc}")
            (data (i32.const 4096) "\7b\22ok\22:[]\7d")
            (func (export "iris_abi_version") (result i32) i32.const 2)
            (func (export "iris_alloc") (param i32) (result i32) i32.const 16384)
            (func (export "iris_dealloc") (param i32 i32))
            (func $has8 (param $ptr i32) (param $len i32) (param $needle i64) (result i32)
                (local $i i32)
                (block $end (loop $scan
                    local.get $i i32.const 8 i32.add local.get $len i32.gt_u br_if $end
                    local.get $ptr local.get $i i32.add i64.load align=1 local.get $needle i64.eq
                    if i32.const 1 return end
                    local.get $i i32.const 1 i32.add local.set $i br $scan))
                i32.const 0)
            (func (export "iris_on_event") (param $ptr i32) (param $len i32) (result i64)
                local.get $ptr local.get $len i64.const {init_needle} call $has8
                if
                    i32.const 1024 i32.const {task_len} call $submit
                    i64.const 0 i64.lt_s
                    if unreachable end
                    i64.const {empty_packed} return
                end
                {on_completed}
                i64.const {empty_packed})
        )"#
    ))
    .unwrap()
}

fn has_any_staged_state_file(state_dir: &std::path::Path, installation_id: &str) -> bool {
    let Ok(entries) = std::fs::read_dir(state_dir) else {
        return false;
    };
    let prefix = format!("{installation_id}.staged.");
    let legacy = format!("{installation_id}.staged.json");
    entries.flatten().any(|entry| {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            return false;
        };
        name == legacy || (name.starts_with(&prefix) && name.ends_with(".json"))
    })
}

fn install_user_archive(
    installer: &mut Installer,
    bytes: &[u8],
    grants: Option<BTreeSet<Capability>>,
    previous: Option<(String, [u8; 32])>,
) -> crate::installation::Installed {
    try_install_user_archive(installer, bytes, grants, previous).unwrap()
}

fn try_install_user_archive(
    installer: &mut Installer,
    bytes: &[u8],
    grants: Option<BTreeSet<Capability>>,
    previous: Option<(String, [u8; 32])>,
) -> Result<crate::installation::Installed, ErrorCode> {
    let pkg = Package::from_zip(bytes, Provenance::User).unwrap();
    let granted = grants.unwrap_or_else(|| pkg.manifest.permissions.iter().copied().collect());
    let subtitle_transfer = crate::url_resolver::canonicalize_optional_subtitle_transfer(
        pkg.manifest.subtitle_transfer.as_ref(),
    )
    .unwrap();
    installer.install(
        bytes,
        Approval {
            digest: pkg.digest,
            local_files: vec![],
            grants: granted,
            network: pkg.manifest.network,
            subtitle_transfer,
            previous,
        },
    )
}

fn safe_svg(label: &str) -> String {
    format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path id="{label}" d="M4 4h16v16H4z"/></svg>"#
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
        layout_direction: None,
        align: None,
        compact_below: None,
        gap: Some(8.0),
        padding: Some(8.0),
        padding_start: None,
        padding_end: None,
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
        fonts: BTreeMap::new(),
        direction: None,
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
    let mut installer = dir.installer();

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
            Some("1.0.0"),
            installed.digest,
            InitFailureCause::WasmFault(ErrorCode::Internal),
            false,
        )
        .unwrap();
    let _ = faults
        .record_init_failure(
            &installed.installation_id,
            Some("1.0.0"),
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
    // HostAnnotationJob reserves a task slot, not a byte buffer.
    assert!(!safe_host.is_ledger_empty());
    drop(ann_job);
    assert!(safe_host.is_ledger_empty());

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
    wait(|| normal.is_ledger_empty());
    assert_eq!(
        normal.safe_mode_uninstall("vendor.safe", true),
        Err(ErrorCode::BadState)
    );
    let ledger = normal.resources().unwrap().ledger;
    for &kind in Resource::ALL {
        let lease = ledger.reserve("outstanding", &[(kind, 1)]).unwrap();
        assert!(!normal.is_ledger_empty(), "missed {kind:?}");
        drop(lease);
        assert!(normal.is_ledger_empty());
    }
}

fn installation_storage(dir: &TestDir, record: &crate::installation::Installed) -> Storage {
    Storage::new_with_staging(
        dir.0.join("plugin-v2-state"),
        record.installation_id.clone(),
        record.digest,
        CredentialVault::in_memory(),
        Ledger::default(),
        record.commit_state == UpdateCommitState::PendingFirstUse,
    )
    .unwrap()
}

fn staged_init(dir: &TestDir, installer: &mut Installer) -> (crate::installation::Installed, Id) {
    let package = |version| {
        declarative_workbench_archive("vendor.confirmed", version, "safe", Some(&noop_wasm()), &[])
    };
    let first = install_user_archive(installer, &package("1.0.0"), None, None);
    let cancel = HttpCancel::default();
    installation_storage(dir, &first)
        .write_state("key", Some("v1"), &cancel)
        .unwrap();
    let candidate = install_user_archive(
        installer,
        &package("2.0.0"),
        None,
        Some((first.installation_id, first.digest)),
    );
    assert_eq!(candidate.commit_state, UpdateCommitState::PendingFirstUse);
    let storage = installation_storage(dir, &candidate);
    let revision = storage.write_state("key", Some("v2"), &cancel).unwrap();
    storage.verify_staged().unwrap();
    (candidate, revision)
}

#[test]
fn in_place_upgrade_recovers_confirmed_init_before_changing_the_digest() {
    let dir = TestDir::new("confirmed-upgrade");
    let mut installer = dir.installer();
    let (candidate, revision) = staged_init(&dir, &mut installer);
    let confirmed = installer.confirm_update(&candidate).unwrap();
    // A queued load with the old PendingFirstUse snapshot would discard the
    // confirmed writes by reopening this same digest in staging mode.
    assert!(matches!(
        installer.load(&candidate),
        Err(ErrorCode::StaleHandle)
    ));
    // Restart directly into an upgrade, without opening a v2 control store.
    let package = declarative_workbench_archive(
        &confirmed.plugin_id,
        "3.0.0",
        "safe",
        Some(&noop_wasm()),
        &[],
    );
    let third = install_user_archive(
        &mut installer,
        &package,
        None,
        Some((confirmed.installation_id, confirmed.digest)),
    );
    assert_eq!(third.commit_state, UpdateCommitState::PendingFirstUse);
    assert_eq!(
        installation_storage(&dir, &third)
            .read_state("key", &HttpCancel::default())
            .unwrap(),
        (Some("v2".into()), revision)
    );
}

#[test]
fn upgrade_requires_the_base_of_a_confirmed_init_even_for_a_declarative_replacement() {
    let dir = TestDir::new("confirmed-base");
    let mut installer = dir.installer();
    let (candidate, revision) = staged_init(&dir, &mut installer);
    let confirmed = installer.confirm_update(&candidate).unwrap();
    let state_dir = dir.0.join("plugin-v2-state");
    let state = state_dir.join(format!("{}.json", confirmed.installation_id));
    let base = std::fs::read(&state).unwrap();
    std::fs::remove_file(&state).unwrap();
    let package = declarative_workbench_archive(&confirmed.plugin_id, "3.0.0", "safe", None, &[]);
    let previous = Some((confirmed.installation_id.clone(), confirmed.digest));
    assert_eq!(
        try_install_user_archive(&mut installer, &package, None, previous.clone()),
        Err(ErrorCode::StaleHandle)
    );
    assert!(!state.exists());
    assert!(has_any_staged_state_file(
        &state_dir,
        &confirmed.installation_id
    ));
    assert_eq!(
        installer.record(&confirmed.plugin_id).unwrap().as_ref(),
        Some(&confirmed)
    );
    assert_eq!(
        std::fs::read_dir(dir.0.join("plugins-v2/objects"))
            .unwrap()
            .count(),
        1
    );

    std::fs::write(&state, base).unwrap();
    let third = install_user_archive(&mut installer, &package, None, previous);
    assert_eq!(third.commit_state, UpdateCommitState::Confirmed);
    assert_eq!(
        installation_storage(&dir, &third)
            .read_state("key", &HttpCancel::default())
            .unwrap(),
        (Some("v2".into()), revision)
    );
}

#[test]
fn superseding_an_unconfirmed_init_and_rolling_back_keep_only_the_last_confirmed_state() {
    let dir = TestDir::new("pending-upgrade");
    let mut installer = dir.installer();
    let (candidate, _) = staged_init(&dir, &mut installer);
    let package = declarative_workbench_archive(
        &candidate.plugin_id,
        "3.0.0",
        "safe",
        Some(&noop_wasm()),
        &[],
    );
    let previous = Some((candidate.installation_id.clone(), candidate.digest));
    let objects = dir.0.join("plugins-v2/objects");
    let saved = dir.0.join("saved");
    std::fs::rename(&objects, &saved).unwrap();
    std::fs::write(&objects, b"blocked").unwrap();
    assert_eq!(
        try_install_user_archive(&mut installer, &package, None, previous.clone()),
        Err(ErrorCode::IoError)
    );
    assert!(has_any_staged_state_file(
        &dir.0.join("plugin-v2-state"),
        &candidate.installation_id
    ));
    std::fs::remove_file(&objects).unwrap();
    std::fs::rename(saved, objects).unwrap();
    let third = install_user_archive(&mut installer, &package, None, previous);
    let cancel = HttpCancel::default();
    let storage = installation_storage(&dir, &third);
    assert_eq!(
        storage.read_state("key", &cancel).unwrap(),
        (Some("v1".into()), Id(1))
    );
    storage.write_state("key", Some("v3"), &cancel).unwrap();
    // A late store open for v2 must not unlink the pending v3 file either.
    drop(installation_storage(&dir, &candidate));
    assert_eq!(
        installer.rollback_failed_update(&candidate),
        Err(ErrorCode::StaleHandle)
    );
    assert_eq!(
        storage.read_state("key", &cancel).unwrap(),
        (Some("v3".into()), Id(2))
    );
    let original = installer.rollback_failed_update(&third).unwrap().unwrap();
    assert!(!has_any_staged_state_file(
        &dir.0.join("plugin-v2-state"),
        &original.installation_id
    ));
    assert_eq!(
        installation_storage(&dir, &original)
            .read_state("key", &cancel)
            .unwrap(),
        (Some("v1".into()), Id(1))
    );
}

#[test]
fn safe_mode_uninstall_recovers_confirmed_init_before_reinstalling_a_different_digest() {
    let dir = TestDir::new("safe-confirmed-reinstall");
    let mut installer = dir.installer();
    let (candidate, revision) = staged_init(&dir, &mut installer);
    let confirmed = installer.confirm_update(&candidate).unwrap();
    // Simulate a crash after the install record was confirmed but before
    // commit_staged. Safe Mode opens no control store to finish that commit.
    let id = &confirmed.plugin_id;
    let cancel = HttpCancel::default();
    let state_dir = dir.0.join("plugin-v2-state");
    assert!(has_any_staged_state_file(
        &state_dir,
        &confirmed.installation_id
    ));
    let host = PluginHost::open_safe_mode(Some(dir.0.clone()));
    let state = state_dir.join(format!("{}.json", confirmed.installation_id));
    let base = std::fs::read(&state).unwrap();
    std::fs::write(&state, b"unreadable").unwrap();
    assert!(host.safe_mode_uninstall(id, false).is_err());
    assert_eq!(std::fs::read(&state).unwrap(), b"unreadable");
    assert!(has_any_staged_state_file(
        &state_dir,
        &confirmed.installation_id
    ));
    assert_eq!(installer.record(id).unwrap(), Some(confirmed.clone()));
    assert!(installer.archived(id).unwrap().is_none());
    std::fs::write(&state, base).unwrap();
    host.safe_mode_uninstall(id, false).unwrap();
    assert!(!has_any_staged_state_file(
        &state_dir,
        &confirmed.installation_id
    ));
    let archived = installer.archived(id).unwrap().unwrap();
    let restored = install_user_archive(
        &mut installer,
        &declarative_workbench_archive(id, "3.0.0", "safe", Some(&noop_wasm()), &[]),
        None,
        Some((archived.installation_id, archived.digest)),
    );
    assert_eq!(restored.installation_id, confirmed.installation_id);
    assert_ne!(restored.digest, confirmed.digest);
    assert_eq!(
        installation_storage(&dir, &restored)
            .read_state("key", &cancel)
            .unwrap(),
        (Some("v2".into()), revision)
    );
    assert!(!has_any_staged_state_file(
        &state_dir,
        &restored.installation_id
    ));
    assert_eq!(host.telemetry().guest_entry_calls, 0);
}

#[test]
fn restored_wasm_init_and_manual_retry_cannot_overwrite_archived_state_on_failure() {
    let dir = TestDir::new("restored-init");
    let mut installer = dir.installer();
    let id = "vendor.restored";
    let package = |version, wasm: &[u8]| {
        declarative_workbench_archive(
            id,
            version,
            "safe",
            Some(wasm),
            &[Capability::Notifications],
        )
    };
    let first = install_user_archive(&mut installer, &package("1.0.0", &noop_wasm()), None, None);
    let cancel = HttpCancel::default();
    let original_revision = installation_storage(&dir, &first)
        .write_state("key", Some("stable"), &cancel)
        .unwrap();
    let state_dir = dir.0.join("plugin-v2-state");
    let state = state_dir.join(format!("{}.json", first.installation_id));
    let baseline = std::fs::read(&state).unwrap();
    let safe = PluginHost::open_safe_mode(Some(dir.0.clone()));
    safe.safe_mode_uninstall(id, false).unwrap();
    let archived = installer.archived(id).unwrap().unwrap();
    let broken = package("2.0.0", &state_write_on_init_wasm("key", "dirty", true));
    // A failed install cannot consume the recovery identity before there is
    // an installed record to take its place.
    let objects = dir.0.join("plugins-v2/objects");
    std::fs::remove_dir(&objects).unwrap();
    std::fs::write(&objects, b"blocked").unwrap();
    assert_eq!(
        try_install_user_archive(
            &mut installer,
            &broken,
            None,
            Some((archived.installation_id.clone(), archived.digest)),
        ),
        Err(ErrorCode::IoError)
    );
    assert_eq!(installer.archived(id).unwrap().as_ref(), Some(&archived));
    assert!(installer.record(id).unwrap().is_none());
    assert_eq!(std::fs::read(&state).unwrap(), baseline);
    std::fs::remove_file(objects).unwrap();
    let restored = install_user_archive(
        &mut installer,
        &broken,
        None,
        Some((archived.installation_id, archived.digest)),
    );
    assert_eq!(restored.installation_id, first.installation_id);
    assert_eq!(restored.commit_state, UpdateCommitState::PendingFirstUse);
    assert!(restored.previous_good.is_none());

    // An uninstall removes the old executable. Without a rollback target the
    // failed package must remain installed for explicit retry, even on restart.
    for retry in [false, true] {
        let host = PluginHost::open_in(&dir.0, CredentialVault::in_memory(), &[], false).unwrap();
        let (mut ws, _) = host.open_window(&[], "dark");
        wait(|| {
            ws.poll();
            ws.list().len() == 1
        });
        if retry {
            assert_eq!(ws.list()[0].status, PluginStatus::FaultSuspended);
            ws.retry_suspended_plugin(id).unwrap();
        } else {
            ws.activate_plugin(id).unwrap();
        }
        wait(|| {
            ws.poll();
            host.telemetry().guest_entry_calls >= 2
                && ws.list()[0].status == PluginStatus::FaultSuspended
                && !has_any_staged_state_file(&state_dir, &restored.installation_id)
        });
        assert_eq!(host.telemetry().wasm_instantiations, 1);
        assert_eq!(std::fs::read(&state).unwrap(), baseline);
        assert_eq!(installer.record(id).unwrap().as_ref(), Some(&restored));
        assert!(installer.verified_package(&restored).is_ok());
        assert!(matches!(installer.load(&restored), Err(ErrorCode::Denied)));
        ws.shutdown();
        drop(ws);
        host.shutdown();
        wait(|| host.is_ledger_empty());
    }

    // Re-archiving the failed package preserves the original identity. A
    // working replacement commits just once on its first successful activation.
    safe.safe_mode_uninstall(id, false).unwrap();
    let archived = installer.archived(id).unwrap().unwrap();
    assert_eq!(archived.installation_id, first.installation_id);
    let fixed = install_user_archive(
        &mut installer,
        &package("3.0.0", &state_write_on_init_wasm("key", "fixed", false)),
        None,
        Some((archived.installation_id, archived.digest)),
    );
    assert_eq!(fixed.commit_state, UpdateCommitState::PendingFirstUse);
    let host = PluginHost::open_in(&dir.0, CredentialVault::in_memory(), &[], false).unwrap();
    let (mut ws, _) = host.open_window(&[], "dark");
    wait(|| {
        ws.poll();
        ws.list().len() == 1
    });
    ws.activate_plugin(id).unwrap();
    wait(|| {
        ws.poll();
        ws.is_ready(id)
    });
    let confirmed = installer.record(id).unwrap().unwrap();
    assert_eq!(confirmed.commit_state, UpdateCommitState::Confirmed);
    assert_eq!(confirmed.installation_id, first.installation_id);
    assert!(!has_any_staged_state_file(
        &state_dir,
        &confirmed.installation_id
    ));
    assert_eq!(
        installation_storage(&dir, &confirmed)
            .read_state("key", &cancel)
            .unwrap(),
        (Some("fixed".into()), Id(original_revision.0 + 1))
    );
    ws.shutdown();
    drop(ws);
    host.shutdown();
    wait(|| host.is_ledger_empty());
}

#[test]
fn safe_mode_uninstall_preserves_identity_for_reinstall_and_retries_failed_wipes() {
    let dir = TestDir::new("safe-uninstall");
    let root = dir.0.join("plugins-v2");
    let mut installer = dir.installer();
    let id = "vendor.recovery";
    let original_package = declarative_workbench_archive(id, "1.0.0", "safe", None, &[]);
    let first = install_user_archive(&mut installer, &original_package, None, None);
    let state_dir = dir.0.join("plugin-v2-state");
    let state = state_dir.join(format!("{}.json", first.installation_id));
    let cancel = HttpCancel::default();
    let revision = installation_storage(&dir, &first)
        .write_state("key", Some("preserved"), &cancel)
        .unwrap();
    let original = std::fs::read(&state).unwrap();
    let archive = declarative_workbench_archive(id, "2.0.0", "safe", Some(&noop_wasm()), &[]);
    let installed = install_user_archive(
        &mut installer,
        &archive,
        None,
        Some((first.installation_id, first.digest)),
    );
    assert_eq!(installed.commit_state, UpdateCommitState::PendingFirstUse);
    // Simulate a crash after init wrote staged data but before confirmation.
    installation_storage(&dir, &installed)
        .write_state("key", Some("not-confirmed"), &cancel)
        .unwrap();
    let host = PluginHost::open_safe_mode(Some(dir.0.clone()));

    // The Safe Mode UI promises to preserve data. Reinstallation must be
    // able to offer that exact identity, even after repairing a corrupt marker.
    let marker = root.join("archived").join(format!("{id}.json"));
    std::fs::create_dir_all(marker.parent().unwrap()).unwrap();
    std::fs::write(&marker, b"damaged").unwrap();
    assert!(host.safe_mode_uninstall(id, false).is_err());
    assert_eq!(std::fs::read(&marker).unwrap(), b"damaged");
    assert_eq!(installer.record(id).unwrap().as_ref(), Some(&installed));
    assert!(installer.load(&installed).is_ok());
    std::fs::remove_file(marker).unwrap();
    host.safe_mode_uninstall(id, false).unwrap();
    assert!(installer.record(id).unwrap().is_none());
    let archived = installer.archived(id).unwrap().unwrap();
    assert_eq!(archived.installation_id, installed.installation_id);
    assert_eq!(archived.digest, installed.digest);
    let restored = install_user_archive(
        &mut installer,
        &archive,
        None,
        Some((archived.installation_id, archived.digest)),
    );
    assert_eq!(restored.installation_id, installed.installation_id);
    assert_eq!(restored.commit_state, UpdateCommitState::PendingFirstUse);
    assert!(restored.previous_good.is_none());
    assert_eq!(
        installation_storage(&dir, &restored)
            .read_state("key", &cancel)
            .unwrap(),
        (Some("preserved".into()), revision)
    );

    let temp = dir.0.join("plugin-v2-temp").join(&restored.installation_id);
    std::fs::create_dir_all(&temp).unwrap();
    let lock = iris_core::fs_util::lock_file(&state.with_extension("lock")).unwrap();
    assert_eq!(
        host.safe_mode_uninstall(id, true),
        Err(ErrorCode::Backpressure)
    );
    assert_eq!(installer.record(id).unwrap().as_ref(), Some(&restored));
    assert_eq!(std::fs::read(&state).unwrap(), original);
    drop(lock);
    let origins = state_dir
        .join("origins")
        .join(format!("{}.lock", restored.installation_id));
    let lock = iris_core::fs_util::lock_file(&origins).unwrap();
    assert_eq!(
        host.safe_mode_uninstall(id, true),
        Err(ErrorCode::Backpressure)
    );
    assert_eq!(std::fs::read(&state).unwrap(), original);
    assert_eq!(installer.record(id).unwrap().as_ref(), Some(&restored));
    drop(lock);
    let summary = state.with_extension("summaries.json");
    std::fs::create_dir(&summary).unwrap();
    assert_eq!(host.safe_mode_uninstall(id, true), Err(ErrorCode::IoError));
    assert_eq!(installer.record(id).unwrap().as_ref(), Some(&restored));
    std::fs::remove_dir(&summary).unwrap();
    host.safe_mode_uninstall(id, true).unwrap();
    assert!(!state.exists() && !temp.exists());
    assert!(installer.record(id).unwrap().is_none());
    assert!(installer.archived(id).unwrap().is_none());
    assert_eq!(host.telemetry().guest_entry_calls, 0);
}

#[test]
fn fifty_enabled_wasm_plugins_discover_statically_with_zero_wasm_and_coalesce_window_activation() {
    let dir = TestDir::new("lazy-50");
    let mut installer = dir.installer();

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
        if (2..=4).contains(&idx) {
            manifest["permissions"] = serde_json::json!([
                "media_source",
                "url_resolver",
                "read_state",
                "control_playback"
            ]);
            manifest["auto_rules"] = serde_json::json!([{"id":"speed","title":"Speed","controls":["playback_speed"],"default_enabled":true}]);
        }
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
    // Manual selection lists all resolvers. URL matching only lists p00.
    assert_eq!(win_a.url_resolvers(None).len(), 50);
    let matching = win_a.url_resolvers(Some("https://example.test/video"));
    assert_eq!(matching.len(), 1);
    assert_eq!(matching[0].0, "vendor.p00");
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

    // A rule declaration is not consent. Only a matching window, package and media may wake.
    let record = |id: &str| {
        win_a
            .list()
            .iter()
            .find(|p| p.id == id)
            .unwrap()
            .installed
            .clone()
            .unwrap()
    };
    let photo = record("vendor.p02");
    let video = record("vendor.p03");
    let on_photo = Some(iris_api::MediaKind::Photo);
    assert!(
        win_a
            .set_media_trigger("vendor.p02", &photo.installation_id, [0; 32], on_photo)
            .is_err()
    );
    win_a
        .set_media_trigger("vendor.p02", &photo.installation_id, photo.digest, on_photo)
        .unwrap();
    win_a
        .set_media_trigger(
            "vendor.p03",
            &video.installation_id,
            video.digest,
            Some(iris_api::MediaKind::Video),
        )
        .unwrap();
    let snapshot = PlaybackSnapshot {
        kind: on_photo,
        ..Default::default()
    };
    assert!(win_b.announce_media_opened(snapshot.clone()).is_some());
    assert!(win_a.announce_media_opened(snapshot.clone()).is_some());
    assert!(win_a.announce_media_opened(snapshot).is_none());
    wait(|| {
        win_a.poll();
        win_b.poll();
        win_a.is_ready("vendor.p02")
    });
    assert!(!win_b.is_ready("vendor.p02"));
    assert!(!win_a.is_ready("vendor.p03"));
    assert!(!win_a.is_ready("vendor.p04"));
    assert_eq!(host.telemetry().wasm_instantiations, 3);
    win_a
        .set_media_trigger("vendor.p02", &photo.installation_id, photo.digest, None)
        .unwrap();
    let info = win_a.list().iter().find(|p| p.id == "vendor.p02").unwrap();
    assert_eq!(win_a.media_trigger(info), None);

    win_a.shutdown();
    win_b.shutdown();
    drop((win_a, win_b));
    host.shutdown();
    wait(|| host.is_ledger_empty());
}

#[test]
fn dependency_driven_standby_reclaim_module_cache_hit_and_stream_preservation() {
    let dir = TestDir::new("standby");
    let mut installer = dir.installer();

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
    let state_dir = dir.0.join("plugin-v2-state");
    std::fs::create_dir_all(&state_dir).unwrap();
    let mut installer = dir.installer();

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
            Some("1.0.0"),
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
    let v1_record = serde_json::json!({
        "schema": 1,
        "installation": upg_v1.installation_id,
        "revision": "1",
        "entries": { "k": "stable-v1" },
    });
    std::fs::write(
        &confirmed_state_path,
        serde_json::to_vec(&v1_record).unwrap(),
    )
    .unwrap();

    // Upgrade v1 -> v2 (PendingFirstUse, writes staged state during Init then traps on Completed,
    // and revokes `ui_status`!).
    let upg_v2_pkg = zip_entries(&[
        (
            "plugin.json",
            &serde_json::to_vec(&upg_manifest("2.0.0", &["notifications"])).unwrap(),
        ),
        (
            "plugin.wasm",
            &state_write_on_init_wasm("k", "dirty-v2", true),
        ),
    ]);
    let upg_v2 = install_user_archive(
        &mut installer,
        &upg_v2_pkg,
        Some(BTreeSet::from([Capability::Notifications])),
        Some((upg_v1.installation_id.clone(), upg_v1.digest)),
    );
    assert_eq!(upg_v2.commit_state, UpdateCommitState::PendingFirstUse);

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
            !has_any_staged_state_file(&state_dir, &upg_v1.installation_id),
            "staged v2 state must be discarded"
        );
        let confirmed_json: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&confirmed_state_path).unwrap()).unwrap();
        assert_eq!(
            confirmed_json["entries"]["k"], "stable-v1",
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
            // The catalog can still contain the pre-retry suspension. The
            // attempt clears it on disk before instantiating the guest.
            host.telemetry().wasm_instantiations == 1
                && ws
                    .list()
                    .iter()
                    .any(|p| p.id == "vendor.trap" && p.status == PluginStatus::FaultSuspended)
                && fault_store
                    .version_state(&trap_rec.installation_id, Some("1.0.0"), trap_rec.digest)
                    .unwrap()
                    .is_some_and(|f| f.suspended && f.consecutive_init_failures == 2)
        });

        ws.shutdown();
        drop(ws);
        host.shutdown();
        wait(|| host.host_bytes_used() == 0 && host.control_stores_used() == 0);
    }

    // Upgrade `vendor.upg` v1 -> v3 (PendingFirstUse, working Wasm writing staged state during Init)
    // -> commits atomically!
    let upg_v3_pkg = zip_entries(&[
        (
            "plugin.json",
            &serde_json::to_vec(&upg_manifest("3.0.0", &["notifications"])).unwrap(),
        ),
        (
            "plugin.wasm",
            &state_write_on_init_wasm("k", "committed-v3", false),
        ),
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
        !has_any_staged_state_file(&state_dir, &upg_v1.installation_id),
        "staged file must be committed and removed"
    );
    let committed_json: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&confirmed_state_path).unwrap()).unwrap();
    assert_eq!(committed_json["entries"]["k"], "committed-v3");
    assert_eq!(committed_json["revision"], "2");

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
    let mut installer = dir.installer();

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

        let instance = ws.open_workbench_instance().unwrap();
        // `request_workbench_region` enforces `ReadChapters` when chapters non-empty.
        let chapter = ApiChapter {
            start_ms: 1000.into(),
            title: "Opening".into(),
        };
        assert_eq!(
            ws.request_workbench_region(
                instance,
                "vendor.wb_nocap",
                "marks",
                [200.0, 20.0],
                120.0,
                std::slice::from_ref(&chapter),
            ),
            Err(ErrorCode::Denied)
        );
        ws.request_workbench_region(
            instance,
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
        // Closing and reopening the same region without a media advance cannot
        // resurrect the old nodes or deliver an already queued old callback.
        ws.request_workbench_region(instance, "vendor.wb_reg", "marks", [300., 30.], 120., &[])
            .unwrap();
        ws.close_workbench_instance(instance);
        assert!(
            ws.workbench_region_nodes("vendor.wb_reg", "marks")
                .is_empty()
        );
        assert_eq!(
            ws.request_workbench_region(instance, "vendor.wb_reg", "marks", [300., 30.], 120., &[]),
            Err(ErrorCode::StaleHandle)
        );
        let next = ws.open_workbench_instance().unwrap();
        ws.poll();
        assert!(
            ws.workbench_region_nodes("vendor.wb_reg", "marks")
                .is_empty()
        );
        ws.request_workbench_region(
            next,
            "vendor.wb_reg",
            "marks",
            [200., 20.],
            120.,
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

#[test]
fn safe_mode_hardening_vault_flag_and_previous_good_path_traversal_guard() {
    let dir = TestDir::new("safe-mode-hardening");
    let prod_safe = PluginHost::open_safe_mode(None);
    assert!(prod_safe.is_safe_mode());
    assert!(
        prod_safe.safe_mode_uses_system_vault(),
        "production Safe Mode (data_dir=None) MUST retain use_system_vault=true"
    );
    let iso_safe = PluginHost::open_safe_mode(Some(dir.0.clone()));
    assert!(iso_safe.is_safe_mode());
    assert!(!iso_safe.safe_mode_uses_system_vault());

    // Tampered `previous_good.object` MUST NOT unlink arbitrary files on safe_mode_uninstall!
    let installed_dir = dir.0.join("plugins-v2").join("installed");
    let objects_dir = dir.0.join("plugins-v2").join("objects");
    std::fs::create_dir_all(&installed_dir).unwrap();
    std::fs::create_dir_all(&objects_dir).unwrap();
    let victim = dir.0.join("victim.txt");
    std::fs::write(&victim, b"precious-user-file").unwrap();

    let inst_id = "0123456789abcdef0123456789abcdef";
    let digest = [0x11u8; 32];
    let digest_hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    let tampered = serde_json::json!({
        "plugin_id": "vendor.evil",
        "installation_id": inst_id,
        "digest": digest,
        "object": format!("{inst_id}-{digest_hex}.irisplugin"),
        "grants": [],
        "network": { "net_public": false, "net_hosts": [], "public_ports": [], "tcp_targets": [] },
        "github": null,
        "commit_state": "pending_first_use",
        "previous_good": {
            "digest": vec![0x22u8; 32],
            "object": "../../victim.txt",
            "grants": [],
            "network": { "net_public": false, "net_hosts": [], "public_ports": [], "tcp_targets": [] },
            "github": null
        }
    });
    std::fs::write(
        installed_dir.join("vendor.evil.json"),
        serde_json::to_vec(&tampered).unwrap(),
    )
    .unwrap();

    let inv = iso_safe.read_safe_mode_inventory();
    assert!(inv.corrupt_error.is_some());
    assert_eq!(
        inv.plugins
            .iter()
            .find(|p| p.plugin_id == "vendor.evil")
            .unwrap()
            .record_error,
        Some(ErrorCode::InvalidArgument)
    );
    for delete_data in [false, true] {
        assert_eq!(
            iso_safe.safe_mode_uninstall("vendor.evil", delete_data),
            Err(ErrorCode::InvalidArgument)
        );
        assert_eq!(
            std::fs::read(installed_dir.join("vendor.evil.json")).unwrap(),
            serde_json::to_vec(&tampered).unwrap()
        );
    }
    assert!(
        victim.exists(),
        "tampered previous_good.object must NEVER delete files outside validated objects"
    );
    assert_eq!(std::fs::read(&victim).unwrap(), b"precious-user-file");
}

#[test]
fn bundle_validation_rejects_message_key_without_locales() {
    let view = WorkbenchViewDoc::new(ViewNode::Flow {
        id: Some("root".into()),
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
            ViewNode::Viewport { id: "stage".into() },
            ViewNode::Text {
                id: Some("lbl".into()),
                bind: None,
                value: None,
                message_key: Some("missing_title".into()),
                format: None,
                center: None,
                foreground: None,
                font_size: None,
            },
        ],
    });
    let manifest = serde_json::json!({
        "id": "vendor.nolocale",
        "name": "No Locale",
        "version": "1.0.0",
        "api_version": iris_api::PLUGIN_API_VERSION,
        "protocol": 2,
        "abi": 2,
        "entry": null,
        "permissions": [],
        "workbench": {
            "view": "assets/main.json"
        }
    });
    let archive = zip_entries(&[
        ("plugin.json", &serde_json::to_vec(&manifest).unwrap()),
        ("assets/main.json", &serde_json::to_vec(&view).unwrap()),
    ]);
    let report = check_archive_bytes(&archive);
    assert!(!report.valid);
    assert!(
        report
            .diagnostics
            .iter()
            .any(|d| d.code == "missing_locale_key"),
        "expected missing_locale_key diagnostic, got: {:?}",
        report.diagnostics
    );
}

#[test]
fn read_chapters_only_plugin_receives_chapters_without_state_leak() {
    let dir = TestDir::new("read-chapters-only");
    let mut installer = dir.installer();

    let region_reply = serde_json::to_string(&Reply::Ok {
        ok: vec![HostCommand::SetWorkbenchRegion {
            region_id: "marks".into(),
            generation: Generation::default(),
            nodes: vec![DecorNode::Line {
                x1: 10.0,
                y1: 20.0,
                x2: 30.0,
                y2: 20.0,
                width: 2.0,
                color: Color::Accent,
                opacity: 0.9,
            }],
        }],
    })
    .unwrap();
    let reply_esc = esc_wat_bytes(&region_reply);
    let reply_packed = (2048_u64 << 32) | region_reply.len() as u64;
    let empty_packed = (16384_u64 << 32) | 9_u64;
    let leak_uri = u64::from_le_bytes(*b"secret-u");
    let leak_title = u64::from_le_bytes(*b"Secret T");
    let ch2 = u64::from_le_bytes(*b"Chapter2");
    let wb_req = u64::from_le_bytes(*b"workbenc");
    let wasm = wat::parse_str(format!(
        r#"(module
            (memory (export "memory") 4 8)
            (data (i32.const 2048) "{reply_esc}")
            (data (i32.const 16384) "\7b\22ok\22:[]\7d")
            (global $saw_ch (mut i32) (i32.const 0))
            (func (export "iris_abi_version") (result i32) i32.const 2)
            (func (export "iris_alloc") (param i32) (result i32) i32.const 32768)
            (func (export "iris_dealloc") (param i32 i32))
            (func $has8 (param $ptr i32) (param $len i32) (param $needle i64) (result i32)
                (local $i i32)
                (block $end (loop $scan
                    local.get $i i32.const 8 i32.add local.get $len i32.gt_u br_if $end
                    local.get $ptr local.get $i i32.add i64.load align=1 local.get $needle i64.eq
                    if i32.const 1 return end
                    local.get $i i32.const 1 i32.add local.set $i br $scan))
                i32.const 0)
            (func (export "iris_on_event") (param $ptr i32) (param $len i32) (result i64)
                local.get $ptr local.get $len i64.const {leak_uri} call $has8
                if unreachable end
                local.get $ptr local.get $len i64.const {leak_title} call $has8
                if unreachable end
                local.get $ptr local.get $len i64.const {ch2} call $has8
                if i32.const 1 global.set $saw_ch end
                local.get $ptr local.get $len i64.const {wb_req} call $has8
                if
                    global.get $saw_ch
                    if i64.const {reply_packed} return end
                end
                i64.const {empty_packed})
        )"#
    ))
    .unwrap();

    // ONLY `ReadChapters`, NO `ReadState`!
    let archive = declarative_workbench_archive(
        "vendor.chapters_only",
        "1.0.0",
        "dial",
        Some(&wasm),
        &[Capability::ReadChapters],
    );
    install_user_archive(&mut installer, &archive, None, None);

    let host = PluginHost::open_in(&dir.0, CredentialVault::in_memory(), &[], false).unwrap();
    let (mut ws, _) = host.open_window(&[], "dark");
    wait(|| {
        ws.poll();
        ws.list().iter().any(|p| p.id == "vendor.chapters_only")
    });

    // Seed sensitive MediaOpened snapshot (URI + title must NEVER reach the ReadChapters-only plugin).
    let chapters = vec![ApiChapter {
        start_ms: 60_000.into(),
        title: "Chapter2".into(),
    }];
    let _ = ws.broadcast(&HostEvent::MediaOpened {
        generation: ws.generation(),
        snapshot: PlaybackSnapshot {
            uri: Some("file:///secret-uri.mp4".into()),
            title: Some("Secret Title".into()),
            duration: 240.0,
            chapters: chapters.clone(),
            ..PlaybackSnapshot::default()
        },
    });

    // Wake dormant plugin via request_workbench_region -> receives chapters without URI/title leak!
    let instance = ws.open_workbench_instance().unwrap();
    ws.request_workbench_region(
        instance,
        "vendor.chapters_only",
        "marks",
        [240.0, 240.0],
        240.0,
        &chapters,
    )
    .unwrap();
    wait(|| {
        ws.poll();
        ws.workbench_region_nodes("vendor.chapters_only", "marks")
            .len()
            == 1
    });
    assert!(
        ws.has_state_listeners(),
        "ReadChapters-only ready plugin must be counted by has_state_listeners()"
    );

    // Subsequent StateChanged broadcast with sensitive fields still delivers chapters cleanly without trapping!
    let _ = ws.broadcast(&HostEvent::StateChanged {
        generation: ws.generation(),
        snapshot: PlaybackSnapshot {
            uri: Some("file:///secret-uri.mp4".into()),
            title: Some("Secret Title".into()),
            duration: 240.0,
            chapters,
            ..PlaybackSnapshot::default()
        },
    });
    std::thread::sleep(Duration::from_millis(40));
    ws.poll();
    assert!(ws.is_ready("vendor.chapters_only"));

    ws.shutdown();
    drop(ws);
    host.shutdown();
    wait(|| host.host_bytes_used() == 0 && host.control_stores_used() == 0);
}

#[test]
fn lazy_webdav_style_async_init_registers_sources_before_browse() {
    let dir = TestDir::new("async-webdav-wake");
    let mut installer = dir.installer();

    let task_json = serde_json::to_string(&Task::StateRead {
        key: "servers".into(),
    })
    .unwrap();
    let set_sources_json = serde_json::to_string(&Reply::Ok {
        ok: vec![HostCommand::SetSources {
            sources: vec![SourceDescriptor {
                id: "webdav".into(),
                name: "WebDAV".into(),
                ..SourceDescriptor::default()
            }],
        }],
    })
    .unwrap();
    let browse_toast_json = serde_json::to_string(&Reply::Ok {
        ok: vec![HostCommand::ShowToast {
            message: "browsed-webdav".into(),
        }],
    })
    .unwrap();
    let task_esc = esc_wat_bytes(&task_json);
    let set_sources_esc = esc_wat_bytes(&set_sources_json);
    let browse_toast_esc = esc_wat_bytes(&browse_toast_json);
    let task_len = task_json.len();
    let set_sources_packed = (2048_u64 << 32) | set_sources_json.len() as u64;
    let empty_packed = (4096_u64 << 32) | 9_u64;
    let browse_packed = (6144_u64 << 32) | browse_toast_json.len() as u64;
    let init_needle = u64::from_le_bytes(*b":\"init\",");
    let completed_needle = u64::from_le_bytes(*b"complete");
    let browse_needle = u64::from_le_bytes(*b"source_b");

    let wasm = wat::parse_str(format!(
        r#"(module
            (import "iris_v2" "host_submit" (func $submit (param i32 i32) (result i64)))
            (memory (export "memory") 4 8)
            (data (i32.const 1024) "{task_esc}")
            (data (i32.const 2048) "{set_sources_esc}")
            (data (i32.const 4096) "\7b\22ok\22:[]\7d")
            (data (i32.const 6144) "{browse_toast_esc}")
            (func (export "iris_abi_version") (result i32) i32.const 2)
            (func (export "iris_alloc") (param i32) (result i32) i32.const 16384)
            (func (export "iris_dealloc") (param i32 i32))
            (func $has8 (param $ptr i32) (param $len i32) (param $needle i64) (result i32)
                (local $i i32)
                (block $end (loop $scan
                    local.get $i i32.const 8 i32.add local.get $len i32.gt_u br_if $end
                    local.get $ptr local.get $i i32.add i64.load align=1 local.get $needle i64.eq
                    if i32.const 1 return end
                    local.get $i i32.const 1 i32.add local.set $i br $scan))
                i32.const 0)
            (func (export "iris_on_event") (param $ptr i32) (param $len i32) (result i64)
                local.get $ptr local.get $len i64.const {init_needle} call $has8
                if
                    i32.const 1024 i32.const {task_len} call $submit
                    i64.const 0 i64.lt_s
                    if unreachable end
                    i64.const {empty_packed} return
                end
                local.get $ptr local.get $len i64.const {completed_needle} call $has8
                if i64.const {set_sources_packed} return end
                local.get $ptr local.get $len i64.const {browse_needle} call $has8
                if i64.const {browse_packed} return end
                i64.const {empty_packed})
        )"#
    ))
    .unwrap();

    let manifest = serde_json::json!({
        "id": "vendor.async_src",
        "name": "Async Sources",
        "version": "1.0.0",
        "api_version": iris_api::PLUGIN_API_VERSION,
        "protocol": 2,
        "abi": 2,
        "entry": "plugin.wasm",
        "permissions": ["media_source", "notifications"],
    });
    let pkg = zip_entries(&[
        ("plugin.json", &serde_json::to_vec(&manifest).unwrap()),
        ("plugin.wasm", &wasm),
    ]);
    install_user_archive(&mut installer, &pkg, None, None);

    let host = PluginHost::open_in(&dir.0, CredentialVault::in_memory(), &[], false).unwrap();
    let (mut ws, _) = host.open_window(&[], "dark");
    wait(|| {
        ws.poll();
        ws.list().iter().any(|p| p.id == "vendor.async_src")
    });
    assert_eq!(host.telemetry().wasm_instantiations, 0);

    // Waking dormant plugin via browse("webdav") must wait for async Init -> SetSources!
    let (_view, _req) = ws
        .browse(
            "vendor.async_src",
            BrowseTarget {
                source: "webdav".into(),
                folder: None,
                query: None,
                filters: BTreeMap::new(),
            },
        )
        .unwrap();
    let mut saw_toast = false;
    wait(|| {
        let rep = ws.poll();
        for n in &rep.notices {
            if let Notice::Error {
                plugin: Some(p),
                code,
                ..
            } = n
            {
                panic!("unexpected error for {p}: {code:?}");
            }
        }
        if rep.actions.iter().any(
            |a| matches!(&a.kind, ActionKind::ShowToast { message } if message == "browsed-webdav"),
        ) {
            saw_toast = true;
        }
        saw_toast
    });

    // Browsing a non-existent source_id once async init completed still fails cleanly with StaleHandle.
    let (_view2, req2) = ws
        .browse(
            "vendor.async_src",
            BrowseTarget {
                source: "missing".into(),
                folder: None,
                query: None,
                filters: BTreeMap::new(),
            },
        )
        .unwrap();
    wait(|| {
        ws.poll().notices.iter().any(|n| {
            matches!(
                n,
                Notice::Error {
                    plugin: Some(p),
                    request: Some(r),
                    code: ErrorCode::StaleHandle,
                    ..
                } if p == "vendor.async_src" && *r == req2
            )
        })
    });

    ws.shutdown();
    drop(ws);
    host.shutdown();
    wait(|| host.host_bytes_used() == 0 && host.control_stores_used() == 0);
}

#[test]
fn standby_ticks_do_not_reset_ttl_and_modal_task_auth_prevent_eviction() {
    let dir = TestDir::new("standby-hardening");
    let mut installer = dir.installer();

    let modal_reply = serde_json::to_string(&Reply::Ok {
        ok: vec![HostCommand::OpenModal {
            modal: Box::new(PluginModal {
                id: "cfg".into(),
                title: "Config".into(),
                subtitle: None,
                widgets: Vec::new(),
                submit_label: Some("Save".into()),
                cancel_label: None,
                secondary_actions: Vec::new(),
                status: None,
                timer: None,
                width: None,
                max_height: None,
                hide_footer: false,
            }),
        }],
    })
    .unwrap();
    let wasm = reply_on_tag_wasm(b"\"command", &modal_reply);
    let manifest = serde_json::json!({
        "id": "vendor.modal_sb",
        "name": "Modal Standby",
        "version": "1.0.0",
        "api_version": iris_api::PLUGIN_API_VERSION,
        "protocol": 2,
        "abi": 2,
        "entry": "plugin.wasm",
        "permissions": ["read_state", "ui_modal"],
        "commands": [{"id": "open_cfg", "title": "Open"}],
    });
    let pkg = zip_entries(&[
        ("plugin.json", &serde_json::to_vec(&manifest).unwrap()),
        ("plugin.wasm", &wasm),
    ]);
    let installed = install_user_archive(&mut installer, &pkg, None, None);

    let host = PluginHost::open_in(&dir.0, CredentialVault::in_memory(), &[], false).unwrap();
    let (mut ws, _) = host.open_window(&[], "dark");
    host.set_standby_ttl(Duration::from_millis(80)).unwrap();
    wait(|| {
        ws.poll();
        ws.list().iter().any(|p| p.id == "vendor.modal_sb")
    });

    // 1. Continuous Tick broadcasts while in Standby MUST NOT prevent standby eviction!
    ws.activate_plugin("vendor.modal_sb").unwrap();
    wait(|| {
        ws.poll();
        ws.is_ready("vendor.modal_sb")
    });
    ws.release_plugin_ui("vendor.modal_sb").unwrap();
    wait(|| {
        let _ = ws.broadcast(&HostEvent::Tick {
            generation: ws.generation(),
            position: 1.0,
            duration: 60.0,
            paused: false,
        });
        ws.poll();
        host.telemetry().active_control_instances == 0
            && ws
                .list()
                .iter()
                .any(|p| p.id == "vendor.modal_sb" && p.status == PluginStatus::Dormant)
    });

    // 2. Wake via Command (NO activate_plugin!) opening a modal -> modal MUST prevent eviction!
    let _ = ws.send_user_event(
        "vendor.modal_sb",
        HostEvent::Command {
            id: "open_cfg".into(),
            snapshot: None,
        },
    );
    wait(|| {
        ws.poll();
        ws.active_modal()
            .is_some_and(|(p, m)| p == "vendor.modal_sb" && m.id == "cfg")
    });
    std::thread::sleep(Duration::from_millis(200));
    ws.poll();
    assert!(
        ws.is_ready("vendor.modal_sb") && ws.active_modal().is_some(),
        "open modal must keep plugin alive past standby TTL"
    );
    ws.dismiss_modal("vendor.modal_sb");

    // 3. Active Resource::Task or Resource::Auth lease MUST also prevent eviction!
    let resources = host.resources().unwrap();
    let task_lease = resources
        .ledger
        .reserve(&installed.installation_id, &[(Resource::Task, 1)])
        .unwrap();
    std::thread::sleep(Duration::from_millis(200));
    ws.poll();
    assert!(ws.is_ready("vendor.modal_sb"));
    drop(task_lease);

    let auth_lease = resources
        .ledger
        .reserve(&installed.installation_id, &[(Resource::Auth, 1)])
        .unwrap();
    std::thread::sleep(Duration::from_millis(200));
    ws.poll();
    assert!(ws.is_ready("vendor.modal_sb"));
    drop(auth_lease);

    // Once all dependencies are released, eviction completes cleanly.
    wait(|| {
        ws.poll();
        host.telemetry().active_control_instances == 0
            && ws
                .list()
                .iter()
                .any(|p| p.id == "vendor.modal_sb" && p.status == PluginStatus::Dormant)
    });

    ws.shutdown();
    drop(ws);
    host.shutdown();
    wait(|| host.host_bytes_used() == 0 && host.control_stores_used() == 0);
}

#[test]
fn seek_during_lazy_compile_and_disable_cancels_pending_requests() {
    let dir = TestDir::new("seek-and-disable");
    let mut installer = dir.installer();

    let toast_reply = serde_json::to_string(&Reply::Ok {
        ok: vec![HostCommand::ShowToast {
            message: "ran-after-seek".into(),
        }],
    })
    .unwrap();
    let wasm = reply_on_tag_wasm(b"\"command", &toast_reply);
    let manifest = serde_json::json!({
        "id": "vendor.seek_wake",
        "name": "Seek Wake",
        "version": "1.0.0",
        "api_version": iris_api::PLUGIN_API_VERSION,
        "protocol": 2,
        "abi": 2,
        "entry": "plugin.wasm",
        "permissions": ["notifications", "media_source"],
        "commands": [{"id": "go", "title": "Go"}],
        "sources": [{"id": "s1", "name": "S1"}],
    });
    let pkg = zip_entries(&[
        ("plugin.json", &serde_json::to_vec(&manifest).unwrap()),
        ("plugin.wasm", &wasm),
    ]);
    install_user_archive(&mut installer, &pkg, None, None);

    let host = PluginHost::open_in(&dir.0, CredentialVault::in_memory(), &[], false).unwrap();
    let (mut ws, _) = host.open_window(&[], "dark");
    wait(|| {
        ws.poll();
        ws.list().iter().any(|p| p.id == "vendor.seek_wake")
    });

    // Queue Command on dormant plugin AND immediately seek before Wasm finishes compiling!
    let _ = ws.send_user_event(
        "vendor.seek_wake",
        HostEvent::Command {
            id: "go".into(),
            snapshot: None,
        },
    );
    ws.advance_seek().unwrap();
    wait(|| {
        ws.poll().actions.iter().any(
            |a| matches!(&a.kind, ActionKind::ShowToast { message } if message == "ran-after-seek"),
        )
    });

    // Disabling a plugin with an in-flight request MUST fail the ticket with Cancelled (not strand it).
    let (_view, req) = ws
        .browse(
            "vendor.seek_wake",
            BrowseTarget {
                source: "s1".into(),
                folder: None,
                query: None,
                filters: BTreeMap::new(),
            },
        )
        .unwrap();
    let _ = ws.set_enabled_with_snapshot("vendor.seek_wake", false, PlaybackSnapshot::default());
    wait(|| {
        ws.poll().notices.iter().any(|n| {
            matches!(
                n,
                Notice::Error {
                    plugin: Some(p),
                    request: Some(r),
                    code: ErrorCode::Cancelled,
                    ..
                } if p == "vendor.seek_wake" && *r == req
            )
        })
    });

    ws.shutdown();
    drop(ws);
    host.shutdown();
    wait(|| host.host_bytes_used() == 0 && host.control_stores_used() == 0);
}

#[test]
fn fault_store_corruption_fails_closed_and_init_non_global_command_triggers_rollback() {
    let dir = TestDir::new("fault-fail-closed");
    let plugins_root = dir.0.join("plugins-v2");
    let mut installer = dir.installer();

    // 1. Corrupt `faults/<inst_id>.json` must fail CLOSED as FaultSuspended and preserve file on disk.
    let ok_manifest = serde_json::json!({
        "id": "vendor.corrupt_fault",
        "name": "Corrupt Fault",
        "version": "1.0.0",
        "api_version": iris_api::PLUGIN_API_VERSION,
        "protocol": 2,
        "abi": 2,
        "entry": "plugin.wasm",
        "permissions": ["notifications"],
    });
    let ok_pkg = zip_entries(&[
        ("plugin.json", &serde_json::to_vec(&ok_manifest).unwrap()),
        ("plugin.wasm", &noop_wasm()),
    ]);
    let corrupt_rec = install_user_archive(&mut installer, &ok_pkg, None, None);
    let fault_path = plugins_root
        .join("faults")
        .join(format!("{}.json", corrupt_rec.installation_id));
    std::fs::create_dir_all(fault_path.parent().unwrap()).unwrap();
    std::fs::write(&fault_path, b"{corrupt-fault-record").unwrap();

    // 2. `PendingFirstUse` update whose `Init` returns non-global `ShowToast` must be classified as
    //    an attributable init failure (BEFORE initialized=true) and roll back to v1!
    let bad_init_reply = serde_json::to_string(&Reply::Ok {
        ok: vec![HostCommand::ShowToast {
            message: "illegal-during-init".into(),
        }],
    })
    .unwrap();
    let v1_manifest = serde_json::json!({
        "id": "vendor.bad_init_cmd",
        "name": "Bad Init Cmd",
        "version": "1.0.0",
        "api_version": iris_api::PLUGIN_API_VERSION,
        "protocol": 2,
        "abi": 2,
        "entry": "plugin.wasm",
        "permissions": ["notifications"],
    });
    let v1_pkg = zip_entries(&[
        ("plugin.json", &serde_json::to_vec(&v1_manifest).unwrap()),
        ("plugin.wasm", &noop_wasm()),
    ]);
    let v1 = install_user_archive(&mut installer, &v1_pkg, None, None);
    let v2_manifest = serde_json::json!({
        "id": "vendor.bad_init_cmd",
        "name": "Bad Init Cmd",
        "version": "2.0.0",
        "api_version": iris_api::PLUGIN_API_VERSION,
        "protocol": 2,
        "abi": 2,
        "entry": "plugin.wasm",
        "permissions": ["notifications"],
    });
    let v2_pkg = zip_entries(&[
        ("plugin.json", &serde_json::to_vec(&v2_manifest).unwrap()),
        (
            "plugin.wasm",
            &reply_on_tag_wasm(b":\"init\",", &bad_init_reply),
        ),
    ]);
    let v2 = install_user_archive(
        &mut installer,
        &v2_pkg,
        None,
        Some((v1.installation_id.clone(), v1.digest)),
    );
    assert_eq!(v2.commit_state, UpdateCommitState::PendingFirstUse);

    let host = PluginHost::open_in(&dir.0, CredentialVault::in_memory(), &[], false).unwrap();
    let (mut ws, _) = host.open_window(&[], "dark");
    wait(|| {
        ws.poll();
        ws.list().len() == 2
    });
    let corrupt_info = ws
        .list()
        .iter()
        .find(|p| p.id == "vendor.corrupt_fault")
        .unwrap();
    assert_eq!(
        corrupt_info.status,
        PluginStatus::FaultSuspended,
        "corrupt fault file must fail closed as FaultSuspended"
    );
    assert_eq!(
        std::fs::read(&fault_path).unwrap(),
        b"{corrupt-fault-record",
        "corrupt fault file must be preserved untouched on disk"
    );

    ws.activate_plugin("vendor.bad_init_cmd").unwrap();
    wait(|| {
        ws.poll();
        installer
            .record("vendor.bad_init_cmd")
            .unwrap()
            .is_some_and(|r| {
                r.digest == v1.digest && r.commit_state == UpdateCommitState::Confirmed
            })
    });

    ws.shutdown();
    drop(ws);
    host.shutdown();
    wait(|| host.host_bytes_used() == 0 && host.control_stores_used() == 0);
}

#[test]
fn rollback_refuses_widening_network_declaration_and_staged_storage_protects_secrets() {
    let dir = TestDir::new("rollback-net-and-staged");
    let mut installer = dir.installer();

    let make_net_pkg = |ver: &str, net: NetworkDeclaration| {
        let manifest = serde_json::json!({
            "id": "vendor.net_rb",
            "name": "Net Rollback",
            "version": ver,
            "api_version": iris_api::PLUGIN_API_VERSION,
            "protocol": 2,
            "abi": 2,
            "entry": "plugin.wasm",
            "permissions": ["net_http"],
            "network": net,
        });
        zip_entries(&[
            ("plugin.json", &serde_json::to_vec(&manifest).unwrap()),
            ("plugin.wasm", &noop_wasm()),
        ])
    };
    let broad = NetworkDeclaration {
        net_public: false,
        net_hosts: vec![HostRule {
            host: "*.example.com".into(),
            schemes: vec!["https".into()],
            ports: vec![443],
        }],
        public_ports: Vec::new(),
        tcp_targets: Vec::new(),
    };
    let narrow = NetworkDeclaration {
        net_public: false,
        net_hosts: vec![HostRule {
            host: "api.example.com".into(),
            schemes: vec!["https".into()],
            ports: vec![443],
        }],
        public_ports: Vec::new(),
        tcp_targets: Vec::new(),
    };

    let v1_broad = install_user_archive(
        &mut installer,
        &make_net_pkg("1.0.0", broad.clone()),
        None,
        None,
    );
    let v2_narrow = install_user_archive(
        &mut installer,
        &make_net_pkg("2.0.0", narrow.clone()),
        None,
        Some((v1_broad.installation_id.clone(), v1_broad.digest)),
    );
    assert_eq!(
        installer.rollback_failed_update(&v2_narrow).unwrap(),
        None,
        "rollback must refuse resurrecting broader *.example.com over narrowed api.example.com"
    );

    // Conversely, rolling back from a broader candidate to a narrower v1 is safe and permitted.
    let v3_narrow = install_user_archive(
        &mut installer,
        &make_net_pkg("3.0.0", narrow),
        None,
        Some((v2_narrow.installation_id.clone(), v2_narrow.digest)),
    );
    let v3_confirmed = installer.confirm_update(&v3_narrow).unwrap();
    let v4_broad = install_user_archive(
        &mut installer,
        &make_net_pkg("4.0.0", broad),
        None,
        Some((v3_confirmed.installation_id.clone(), v3_confirmed.digest)),
    );
    let rolled = installer.rollback_failed_update(&v4_broad).unwrap();
    assert_eq!(
        rolled.map(|r| r.digest),
        Some(v3_confirmed.digest),
        "rollback to strictly narrower network declaration is permitted"
    );

    // Staged Storage invariants (5.1, 5.4, 5.7):
    let state_dir = dir.0.join("plugin-v2-state");
    std::fs::create_dir_all(&state_dir).unwrap();
    let inst = "fedcba9876543210fedcba9876543210".to_owned();
    let digest_v1 = [0x01u8; 32];
    let digest_v2 = [0x02u8; 32];
    let vault = CredentialVault::in_memory();
    let ledger = Ledger::default();
    let cancel = HttpCancel::default();

    // Seed confirmed v1 state.
    let s1 = Storage::new_with_staging(
        state_dir.clone(),
        inst.clone(),
        digest_v1,
        vault.clone(),
        ledger.clone(),
        false,
    )
    .unwrap();
    s1.write_state("k", Some("v1"), &cancel).unwrap();

    // Open v2 in staged mode:
    let s2 = std::sync::Arc::new(
        Storage::new_with_staging(
            state_dir.clone(),
            inst.clone(),
            digest_v2,
            vault.clone(),
            ledger.clone(),
            true,
        )
        .unwrap(),
    );
    // 5.4: SecretWrite during staged mode MUST be rejected with BadState and never mutate vault!
    let net = NetworkGrant::new(
        inst.clone(),
        BTreeSet::from([Capability::Secrets]),
        NetworkDeclaration::default(),
        &ledger,
    )
    .unwrap();
    let exec =
        StorageExecutor::new(s2.clone(), net, BTreeSet::from([Capability::Secrets])).unwrap();
    let ctx = crate::actor::TaskContext {
        instance_id: Id(1),
        window: None,
        owner: inst.clone(),
        role: Role::Control,
        generation: Generation::default(),
        cancel: cancel.clone(),
        ledger: ledger.clone(),
    };
    let secret_res = crate::actor::Executor::prepare(
        &exec,
        Task::SecretWrite {
            bucket: CredentialBucket::Plugin,
            key: "tok".into(),
            value: Some("leaked".into()),
        },
        &BTreeMap::new(),
        ctx,
    );
    assert_eq!(secret_res.err(), Some(ErrorCode::BadState));
    assert_eq!(
        vault
            .try_get_secret(&format!("plugin-v2.{inst}"), "p.tok")
            .unwrap(),
        None
    );

    // Staged state write does not mutate confirmed file yet, and confirmed-mode open crash recovery promotes it!
    s2.write_state("k", Some("v2-staged"), &cancel).unwrap();
    assert_eq!(
        s1.read_state("k", &cancel).unwrap().0.as_deref(),
        Some("v1")
    );
    assert!(s2.verify_staged().is_ok());

    // Simulate confirmed-mode open recovery after crash between confirm_update and commit_staged:
    let recovered = Storage::new_with_staging(
        state_dir.clone(),
        inst.clone(),
        digest_v2,
        vault.clone(),
        ledger.clone(),
        false,
    )
    .unwrap();
    assert_eq!(
        recovered.read_state("k", &cancel).unwrap().0.as_deref(),
        Some("v2-staged")
    );
    assert!(!has_any_staged_state_file(&state_dir, &inst));

    // 5.7: Base revision mismatch blocks commit_staged from clobbering newer confirmed writes!
    let s3_staged = Storage::new_with_staging(
        state_dir.clone(),
        inst.clone(),
        [0x03u8; 32],
        vault,
        ledger,
        true,
    )
    .unwrap();
    s3_staged
        .write_state("k", Some("v3-stale"), &cancel)
        .unwrap();
    recovered
        .write_state("k", Some("v2-newer"), &cancel)
        .unwrap();
    assert_eq!(s3_staged.verify_staged(), Err(ErrorCode::StaleHandle));
    assert_eq!(s3_staged.commit_staged(), Err(ErrorCode::StaleHandle));
    Storage::recover_staged_file(&state_dir, &inst, [0x03; 32], true).unwrap();
    assert!(!has_any_staged_state_file(&state_dir, &inst));
    assert_eq!(
        recovered.read_state("k", &cancel).unwrap().0.as_deref(),
        Some("v2-newer")
    );
}

#[test]
fn host_load_package_asset_rejects_previous_good_during_pending_and_after_uninstall() {
    let dir = TestDir::new("asset-gate-pending-uninstall");
    let plugins_root = dir.0.join("plugins-v2");
    let mut installer = dir.installer();

    let v1_bytes = declarative_workbench_archive(
        "vendor.asset_life",
        "1.0.0",
        "v1-svg",
        Some(&noop_wasm()),
        &[],
    );
    let v1 = install_user_archive(&mut installer, &v1_bytes, None, None);

    // Upgrade to v2 in PendingFirstUse: v1's `.irisplugin` still exists in `objects/`.
    let v2_bytes = declarative_workbench_archive(
        "vendor.asset_life",
        "2.0.0",
        "v2-svg",
        Some(&noop_wasm()),
        &[],
    );
    let v2 = install_user_archive(
        &mut installer,
        &v2_bytes,
        None,
        Some((v1.installation_id.clone(), v1.digest)),
    );
    assert_eq!(v2.commit_state, UpdateCommitState::PendingFirstUse);
    assert!(
        plugins_root.join("objects").join(&v1.object).exists(),
        "previous_good object stays on disk during PendingFirstUse"
    );

    let host = PluginHost::open_in(&dir.0, CredentialVault::in_memory(), &[], false).unwrap();
    let (mut ws, _) = host.open_window(&[], "dark");
    wait(|| {
        ws.poll();
        ws.list().iter().any(|p| p.id == "vendor.asset_life")
    });

    // Active v2 asset loads; previous_good v1 digest MUST be rejected even though on disk.
    let v2_icon = ws
        .load_package_asset(&v2.installation_id, v2.digest, "assets/icon.svg")
        .expect("active installed v2 digest must load");
    assert!(std::str::from_utf8(&v2_icon).unwrap().contains("v2-svg"));
    assert!(
        ws.load_package_asset(&v1.installation_id, v1.digest, "assets/icon.svg")
            .is_none(),
        "previous_good digest must not be accessible via load_package_asset"
    );

    // Uninstalling immediately tombstones and blocks asset access.
    let _ = ws.uninstall("vendor.asset_life", false);
    wait(|| {
        ws.poll();
        ws.list().is_empty()
    });
    assert!(
        ws.load_package_asset(&v2.installation_id, v2.digest, "assets/icon.svg")
            .is_none(),
        "uninstalled plugin assets must be blocked"
    );
    host.shutdown();
}

#[test]
fn corrupt_pending_first_use_archive_records_digest_fault_and_rolls_back_on_restart() {
    let dir = TestDir::new("corrupt-pending-rollback");
    let plugins_root = dir.0.join("plugins-v2");
    let mut installer = dir.installer();

    let make_wasm_pkg = |id: &str, version: &str| {
        let manifest = serde_json::json!({
            "id": id,
            "name": format!("CorruptTest {version}"),
            "version": version,
            "api_version": iris_api::PLUGIN_API_VERSION,
            "protocol": 2,
            "abi": 2,
            "entry": "plugin.wasm",
            "permissions": []
        });
        zip_entries(&[
            ("plugin.json", &serde_json::to_vec(&manifest).unwrap()),
            ("plugin.wasm", &noop_wasm()),
        ])
    };

    // Case 1: v1 -> v2 (PendingFirstUse), corrupt v2 archive on disk so `manifest == None` on scan.
    let v1_bytes = make_wasm_pkg("vendor.corrupt_rb", "1.0.0");
    let v1 = install_user_archive(&mut installer, &v1_bytes, None, None);
    let v2_bytes = make_wasm_pkg("vendor.corrupt_rb", "2.0.0");
    let v2 = install_user_archive(
        &mut installer,
        &v2_bytes,
        None,
        Some((v1.installation_id.clone(), v1.digest)),
    );
    assert_eq!(v2.commit_state, UpdateCommitState::PendingFirstUse);
    std::fs::write(
        plugins_root.join("objects").join(&v2.object),
        b"corrupt-zip",
    )
    .unwrap();

    // Case 2: Corrupt PendingFirstUse whose `previous_good` is also missing -> must become FaultSuspended!
    let orphan_v1_bytes = make_wasm_pkg("vendor.corrupt_orphan", "1.0.0");
    let orphan_v1 = install_user_archive(&mut installer, &orphan_v1_bytes, None, None);
    let orphan_v2_bytes = make_wasm_pkg("vendor.corrupt_orphan", "2.0.0");
    let orphan_v2 = install_user_archive(
        &mut installer,
        &orphan_v2_bytes,
        None,
        Some((orphan_v1.installation_id.clone(), orphan_v1.digest)),
    );
    std::fs::write(
        plugins_root.join("objects").join(&orphan_v2.object),
        b"corrupt-zip",
    )
    .unwrap();
    std::fs::remove_file(plugins_root.join("objects").join(&orphan_v1.object)).unwrap();

    {
        let host = PluginHost::open_in(&dir.0, CredentialVault::in_memory(), &[], false).unwrap();
        let (mut ws, _) = host.open_window(&[], "dark");
        wait(|| {
            ws.poll();
            ws.list().len() == 2
        });

        // Activating `vendor.corrupt_rb` must fail load, record digest-keyed fault, and auto-rollback to v1!
        ws.activate_plugin("vendor.corrupt_rb").unwrap();
        wait(|| {
            ws.poll();
            ws.list().iter().any(|p| {
                p.id == "vendor.corrupt_rb"
                    && p.manifest.as_ref().map(|m| m.version.as_str()) == Some("1.0.0")
                    && p.runtime_state == RuntimeState::Dormant
            })
        });
        let restored = installer.record("vendor.corrupt_rb").unwrap().unwrap();
        assert_eq!(restored.digest, v1.digest);
        assert_eq!(restored.commit_state, UpdateCommitState::Confirmed);

        let faults = FaultStore::new(&plugins_root);
        assert!(
            faults
                .version_state(&v2.installation_id, None, v2.digest)
                .unwrap()
                .is_some(),
            "fault must be recorded keyed by digest when corrupt candidate has manifest == None"
        );

        // Activating `vendor.corrupt_orphan` cannot rollback (previous_good missing) -> FaultSuspended!
        ws.activate_plugin("vendor.corrupt_orphan").unwrap();
        wait(|| {
            ws.poll();
            ws.list().iter().any(|p| {
                p.id == "vendor.corrupt_orphan"
                    && matches!(p.runtime_state, RuntimeState::FaultSuspended { .. })
            })
        });
        host.shutdown();
    }

    // Restarting host keeps `vendor.corrupt_orphan` FaultSuspended (recognized by digest even with manifest == None).
    {
        let host = PluginHost::open_in(&dir.0, CredentialVault::in_memory(), &[], false).unwrap();
        let (mut ws, _) = host.open_window(&[], "dark");
        wait(|| {
            ws.poll();
            ws.list().iter().any(|p| {
                p.id == "vendor.corrupt_orphan"
                    && matches!(p.runtime_state, RuntimeState::FaultSuspended { .. })
            })
        });
        host.shutdown();
    }
}

#[test]
fn pending_first_use_rollback_preserves_and_reloads_source_summaries() {
    let dir = TestDir::new("rollback-preserves-summaries");
    let mut installer = dir.installer();

    let pub_reply = serde_json::to_string(&Reply::Ok {
        ok: vec![HostCommand::PublishSourceSummaries {
            source_id: "nas".into(),
            folder_id: None,
            entries: vec![SourceEntrySummary {
                entry_id: "saved-ep1".into(),
                display_name: "Saved Episode 1".into(),
                icon: Some("video".into()),
            }],
        }],
    })
    .unwrap();
    let v1_manifest = serde_json::json!({
        "id": "vendor.rb_summaries",
        "name": "Summaries v1",
        "version": "1.0.0",
        "api_version": iris_api::PLUGIN_API_VERSION,
        "protocol": 2,
        "abi": 2,
        "entry": "plugin.wasm",
        "permissions": ["media_source"],
    });
    let v1_pkg = zip_entries(&[
        ("plugin.json", &serde_json::to_vec(&v1_manifest).unwrap()),
        ("plugin.wasm", &reply_on_tag_wasm(b":\"init\",", &pub_reply)),
    ]);
    let v1 = install_user_archive(&mut installer, &v1_pkg, None, None);

    // Step 1: Run v1 so it persists its `SourceEntrySummary` cache to disk.
    {
        let host = PluginHost::open_in(&dir.0, CredentialVault::in_memory(), &[], false).unwrap();
        let (mut ws, _) = host.open_window(&[], "dark");
        wait(|| {
            ws.poll();
            ws.list().iter().any(|p| p.id == "vendor.rb_summaries")
        });
        ws.activate_plugin("vendor.rb_summaries").unwrap();
        wait(|| {
            ws.poll();
            ws.source_summaries().iter().any(|(pid, sid, entries)| {
                *pid == "vendor.rb_summaries"
                    && *sid == "nas"
                    && entries.len() == 1
                    && entries[0].entry_id == "saved-ep1"
            })
        });
        host.shutdown();
    }

    // Step 2: Upgrade to a trapping v2 (PendingFirstUse).
    let v2_manifest = serde_json::json!({
        "id": "vendor.rb_summaries",
        "name": "Summaries v2 (traps)",
        "version": "2.0.0",
        "api_version": iris_api::PLUGIN_API_VERSION,
        "protocol": 2,
        "abi": 2,
        "entry": "plugin.wasm",
        "permissions": ["media_source"],
    });
    let v2_pkg = zip_entries(&[
        ("plugin.json", &serde_json::to_vec(&v2_manifest).unwrap()),
        ("plugin.wasm", &trap_on_init_wasm()),
    ]);
    let v2 = install_user_archive(
        &mut installer,
        &v2_pkg,
        None,
        Some((v1.installation_id.clone(), v1.digest)),
    );
    assert_eq!(v2.commit_state, UpdateCommitState::PendingFirstUse);

    // Step 3: Open host and activate trapping v2 -> auto-rollback to v1 must PRESERVE and
    // immediately reload v1's cached `source_summaries` without waking v1 Wasm!
    {
        let host = PluginHost::open_in(&dir.0, CredentialVault::in_memory(), &[], false).unwrap();
        let (mut ws, _) = host.open_window(&[], "dark");
        wait(|| {
            ws.poll();
            ws.list().iter().any(|p| p.id == "vendor.rb_summaries")
        });
        ws.activate_plugin("vendor.rb_summaries").unwrap();
        wait(|| {
            ws.poll();
            let rolled_back = ws.list().iter().any(|p| {
                p.id == "vendor.rb_summaries"
                    && p.manifest.as_ref().map(|m| m.version.as_str()) == Some("1.0.0")
                    && p.runtime_state == RuntimeState::Dormant
            });
            let summaries_restored = ws.source_summaries().iter().any(|(pid, sid, entries)| {
                *pid == "vendor.rb_summaries"
                    && *sid == "nas"
                    && entries.len() == 1
                    && entries[0].entry_id == "saved-ep1"
            });
            rolled_back && summaries_restored
        });
        host.shutdown();
    }
}

const RESET_VIEW: &[u8] = br#"{"kind":"button","id":"reset_timer","action":"invoke_component_command","target":"reset","label":{"value":"Reset"}}"#;

fn component_archive(id: &str, ack: &str, permissions: &[&str], view: &[u8]) -> Vec<u8> {
    let wasm = reply_on_tag_wasm(b"nent_com", ack);
    let manifest = serde_json::json!({
        "id":id,"name":"Shared title","version":"1.0.0","protocol":2,"abi":2,
        "api_version":iris_api::PLUGIN_API_VERSION,"entry":"plugin.wasm","permissions":permissions,
        "subscribe_events":["component_use"],
        "commands":[{"id":"reset","title":"Reset"},{"id":"private","title":"Other"}],
        "component_slots":[{"id":"timer","slot_kind":"media.tools","view":"assets/tool.json"}]
    });
    zip_entries(&[
        ("plugin.json", &serde_json::to_vec(&manifest).unwrap()),
        ("plugin.wasm", &wasm),
        ("assets/tool.json", view),
    ])
}

#[test]
fn component_mount_is_bound_to_provider_window_and_one_acknowledgement() {
    use crate::{ComponentKey, ComponentStatus};
    use iris_api::v2::{ComponentInput, ComponentOutcome};
    let dir = TestDir::new("component-turn");
    let mut installer = dir.installer();
    let mut keys = Vec::new();
    for (name, ack) in [
        (
            "tool.alpha",
            r#"{"ok":[{"command":"component_result","outcome":"applied"}]}"#,
        ),
        ("tool.beta", r#"{"ok":[]}"#),
    ] {
        let archive = component_archive(name, ack, &[], RESET_VIEW);
        let rec = install_user_archive(&mut installer, &archive, None, None);
        keys.push(ComponentKey {
            plugin: name.into(),
            installation: rec.installation_id,
            digest: rec.digest,
            contribution: "timer".into(),
        });
    }
    let host = PluginHost::open_in(&dir.0, CredentialVault::in_memory(), &[], false).unwrap();
    let (mut a, _) = host.open_window(&[], "dark");
    let (mut b, _) = host.open_window(&[], "dark");
    wait(|| {
        a.poll();
        b.poll();
        a.component_slots(Some("media.tools")).len() == 2 && b.list().len() == 2
    });
    assert!(
        a.list()
            .iter()
            .all(|info| info.status == PluginStatus::Dormant)
    );
    let ai = a.open_workbench_instance().unwrap();
    let bi = b.open_workbench_instance().unwrap();
    let key = &keys[0];
    a.mount_component(ai, 1, key).unwrap();
    // Re-registering a live mount is idempotent. A different provider
    // cannot reuse its generation, since release only names the generation.
    a.mount_component(ai, 1, key).unwrap();
    assert_eq!(
        a.mount_component(ai, 1, &keys[1]),
        Err(ErrorCode::StaleHandle)
    );
    assert!(!a.component_active(&keys[1].plugin));
    a.mount_component(ai, 2, key).unwrap();
    wait(|| {
        a.poll();
        a.component_view(1, key).unwrap().status == ComponentStatus::Ready
    });
    assert!(!b.component_active(&key.plugin));
    b.mount_component(bi, 1, key).unwrap();
    a.mount_component(ai, 3, &keys[1]).unwrap();
    wait(|| {
        a.poll();
        b.poll();
        b.component_view(1, key).unwrap().status == ComponentStatus::Ready
            && a.component_view(3, &keys[1]).unwrap().status == ComponentStatus::Ready
    });
    assert_eq!(
        a.invoke_component(1, key, "private", ComponentInput::Trigger),
        Err(ErrorCode::Denied)
    );
    assert_eq!(
        a.invoke_component(1, &keys[1], "reset", ComponentInput::Trigger),
        Err(ErrorCode::StaleHandle)
    );
    a.invoke_component(1, key, "reset", ComponentInput::Trigger)
        .unwrap();
    assert_eq!(
        a.invoke_component(2, key, "reset", ComponentInput::Trigger),
        Err(ErrorCode::Backpressure)
    );
    assert!(a.component_command_busy(&key.plugin, "reset"));
    assert!(!a.component_command_busy(&key.plugin, "private"));
    assert!(!b.component_command_busy(&key.plugin, "reset"));
    let duplicate = a.send_user_event(
        &key.plugin,
        HostEvent::Command {
            id: "reset".into(),
            snapshot: None,
        },
    );
    assert!(matches!(
        duplicate.notices.as_slice(),
        [crate::Notice::Error {
            code: ErrorCode::Backpressure,
            ..
        }]
    ));
    a.advance_seek().unwrap();
    a.invoke_component(3, &keys[1], "reset", ComponentInput::Trigger)
        .unwrap();
    wait(|| {
        a.poll();
        let primary = a.component_view(1, key).unwrap().status;
        let secondary = a.component_view(3, &keys[1]).unwrap().status;
        assert!(
            matches!(
                primary,
                ComponentStatus::Pending | ComponentStatus::Confirmed(ComponentOutcome::Applied)
            ),
            "{primary:?} {secondary:?}"
        );
        assert!(
            matches!(
                secondary,
                ComponentStatus::Pending | ComponentStatus::Unknown
            ),
            "{primary:?} {secondary:?}"
        );
        primary == ComponentStatus::Confirmed(ComponentOutcome::Applied)
            && secondary == ComponentStatus::Unknown
    });
    assert_eq!(
        a.component_view(2, key).unwrap().status,
        ComponentStatus::Ready
    );
    // Each independent missing acknowledgement gets one read-only refresh.
    // The first successful refresh must not consume the window's retry budget.
    let incomplete = &keys[1];
    wait(|| {
        a.poll();
        a.component_session(&incomplete.plugin)
            .lock()
            .receipt
            .is_none()
    });
    a.invoke_component(3, incomplete, "reset", ComponentInput::Trigger)
        .unwrap();
    wait(|| {
        a.poll();
        a.component_session(&incomplete.plugin)
            .lock()
            .receipt
            .is_none()
    });
    assert_eq!(
        a.component_view(3, incomplete).unwrap().status,
        ComponentStatus::Unknown
    );
    a.unmount_component(1);
    assert!(a.component_view(1, key).is_none());
    assert!(a.component_active(&key.plugin));
    a.close_workbench_instance(ai);
    assert!(!a.component_active(&key.plugin));
    assert!(b.component_active(&key.plugin));
    assert_eq!(a.mount_component(ai, 1, key), Err(ErrorCode::StaleHandle));
    // Disable after the actor took the message from the queue, before it gained
    // execution rights. The target window does not poll to assist cancellation.
    {
        use crate::actor::component::{Checkpoint, Phase};
        use std::sync::{Arc, Mutex, mpsc};
        let (entered, paused) = mpsc::sync_channel(1);
        let (resume, released) = mpsc::sync_channel(1);
        let released = Mutex::new(released);
        let callbacks = Arc::new(AtomicU64::new(0));
        let observed = callbacks.clone();
        let session = b.component_session(&key.plugin).clone();
        session.lock().probe = Some(Arc::new(move |step, _| match step {
            Checkpoint::Claim => {
                entered.send(()).unwrap();
                released
                    .lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(10))
                    .unwrap();
            }
            Checkpoint::GuestReturned => {
                observed.fetch_add(1, Ordering::SeqCst);
            }
            Checkpoint::Dispatch => {}
        }));
        b.invoke_component(1, key, "reset", ComponentInput::Trigger)
            .unwrap();
        paused.recv_timeout(Duration::from_secs(10)).unwrap();
        let report = a.set_enabled_with_snapshot(&key.plugin, false, PlaybackSnapshot::default());
        assert!(report.notices.is_empty());
        wait(|| {
            a.poll();
            a.list().iter().any(|p| p.id == key.plugin && !p.enabled)
        });
        resume.send(()).unwrap();
        wait(|| {
            matches!(
                session.lock().receipt.as_ref().unwrap().phase,
                Phase::Done(_)
            )
        });
        assert_eq!(callbacks.load(Ordering::SeqCst), 0);
        assert_eq!(
            session.lock().receipt.as_ref().unwrap().phase,
            Phase::Done(ComponentStatus::Unavailable)
        );
    }
    wait(|| {
        a.poll();
        b.poll();
        b.component_slots(Some("media.tools")).len() == 1 && !b.component_active(&key.plugin)
    });
    assert_eq!(
        b.invoke_component(1, key, "reset", ComponentInput::Trigger),
        Err(ErrorCode::StaleHandle)
    );
    let _ = b.set_enabled_with_snapshot(&key.plugin, true, PlaybackSnapshot::default());
    wait(|| {
        b.poll();
        b.component_slots(Some("media.tools")).len() == 2
    });
    assert!(b.component_view(1, key).is_none());
    b.mount_component(bi, 4, key).unwrap();
    wait(|| {
        b.poll();
        b.component_view(4, key)
            .is_some_and(|v| v.status == ComponentStatus::Ready)
    });
    let _ = b.uninstall(&key.plugin, false);
    wait(|| {
        b.poll();
        b.list().len() == 1 && !b.component_active(&key.plugin)
    });
    assert_eq!(b.mount_component(bi, 5, key), Err(ErrorCode::StaleHandle));
    b.close_workbench_instance(bi);
    host.shutdown();
}

#[test]
fn component_invalid_refresh_stops_until_explicit_retry_on_a_shared_use() {
    use crate::{ComponentStatus, actor::component::Purpose};
    use iris_api::v2::ComponentChange;
    let dir = TestDir::new("component-missing-state");
    let plugin = "tool.missing";
    // The guest always omits the required field, even on a read-only refresh.
    let archive = component_archive(
        plugin,
        r#"{"ok":[]}"#,
        &[],
        br#"{"kind":"component_value","id":"elapsed","field":"watched_ms","format":"duration_ms"}"#,
    );
    let rec = install_user_archive(&mut dir.installer(), &archive, None, None);
    let key = crate::ComponentKey {
        plugin: plugin.into(),
        installation: rec.installation_id,
        digest: rec.digest,
        contribution: "timer".into(),
    };
    let host = PluginHost::open_in(&dir.0, CredentialVault::in_memory(), &[], false).unwrap();
    let (mut window, _) = host.open_window(&[], "dark");
    wait(|| {
        window.poll();
        window.component_slots(None).len() == 1
    });
    let instance = window.open_workbench_instance().unwrap();
    window.set_component_native(plugin, true).unwrap();
    window.mount_component(instance, 1, &key).unwrap();
    let session = window.component_session(plugin).clone();
    for attempt in 0..2 {
        if attempt == 1 {
            window.unmount_component(1);
            window.mount_component(instance, 1, &key).unwrap();
            assert_eq!(window.component_session(plugin).id, session.id);
            assert!(
                session
                    .lock()
                    .receipt
                    .as_ref()
                    .is_some_and(|r| r.purpose == Purpose::Use(ComponentChange::Refresh))
            );
        }
        wait(|| {
            window.poll();
            window.component_view(1, &key).unwrap().status == ComponentStatus::Unavailable
        });
        assert!(session.lock().receipt.is_none());
    }
}

fn install_component_counter(dir: &TestDir) -> crate::ComponentKey {
    let plugin = "tool.counter";
    let archive = component_archive(
        plugin,
        r#"{"ok":[{"command":"set_sidebar","panel":{"title":"Reset"}},{"command":"component_result","outcome":"applied"}]}"#,
        &["ui_sidebar"],
        RESET_VIEW,
    );
    let installed = install_user_archive(&mut dir.installer(), &archive, None, None);
    crate::ComponentKey {
        plugin: plugin.into(),
        installation: installed.installation_id,
        digest: installed.digest,
        contribution: "timer".into(),
    }
}

/// A running reset owns the old receipt, not the next temporary session.
#[test]
fn component_last_mount_reopens_before_previous_guest_reply_is_delivered() {
    use crate::{ComponentStatus, actor::component::Checkpoint};
    use iris_api::v2::ComponentInput;
    use std::sync::{Arc, Mutex, mpsc};
    let dir = TestDir::new("component-reopen");
    let key = install_component_counter(&dir);
    let plugin = key.plugin.as_str();
    let host = PluginHost::open_in(&dir.0, CredentialVault::in_memory(), &[], false).unwrap();
    let (mut window, _) = host.open_window(&[], "dark");
    wait(|| {
        window.poll();
        window.component_slots(None).len() == 1
    });
    let old = window.open_workbench_instance().unwrap();
    window.mount_component(old, 1, &key).unwrap();
    wait(|| {
        window.poll();
        window.component_view(1, &key).unwrap().status == ComponentStatus::Ready
    });
    let (entered, paused) = mpsc::sync_channel(1);
    let (resume, released) = mpsc::sync_channel(1);
    let released = Mutex::new(released);
    let old_session = window.component_session(plugin);
    let prior = Arc::downgrade(old_session);
    let old_id = old_session.id;
    old_session.lock().probe = Some(Arc::new(move |step, _| {
        if step == Checkpoint::GuestReturned {
            entered.send(()).unwrap();
            let _ = released
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(10));
        }
    }));
    window
        .invoke_component(1, &key, "reset", ComponentInput::Trigger)
        .unwrap();
    paused.recv_timeout(Duration::from_secs(10)).unwrap();
    window.close_workbench_instance(old);
    let ended = !window.component_active(plugin);
    let next = window.open_workbench_instance().unwrap();
    window.mount_component(next, 2, &key).unwrap();
    let next_id = window.component_session(plugin).id;
    resume.send(()).unwrap();
    assert_ne!(old_id, next_id);
    assert!(ended);
    wait(|| {
        window.poll();
        window.component_view(2, &key).unwrap().status == ComponentStatus::Ready
            && prior.upgrade().is_none()
    });
    assert!(window.sidebar_panels().is_empty());
    assert!(window.component_view(1, &key).is_none());
    window.close_workbench_instance(next);
    assert!(!window.component_active(plugin));
    host.shutdown();
}

/// Exercise real queue, mailbox, Wasm and window delivery with an explicit stop at
/// each ownership boundary. No timing assumption about which worker runs first.
#[test]
fn component_exit_during_dispatch_claim_reply_and_slow_delivery() {
    use crate::{
        ComponentStatus,
        actor::component::{Checkpoint, Phase},
    };
    use iris_api::v2::{ComponentInput, ComponentOutcome};
    use std::sync::{Arc, Mutex, mpsc};

    let applied = ComponentStatus::Confirmed(ComponentOutcome::Applied);
    for stop in [
        Some(Checkpoint::Dispatch),
        Some(Checkpoint::Claim),
        Some(Checkpoint::GuestReturned),
        None, // The reply has been confirmed but has not yet been read by the window.
    ] {
        let dir = TestDir::new("component-exit");
        let key = install_component_counter(&dir);
        let plugin = key.plugin.as_str();
        let host = PluginHost::open_in(&dir.0, CredentialVault::in_memory(), &[], false).unwrap();
        let (mut a, _) = host.open_window(&[], "dark");
        let (mut b, _) = host.open_window(&[], "dark");
        let (mut cold, _) = host.open_window(&[], "dark");
        let left = a.open_workbench_instance().unwrap();
        let sibling = a.open_workbench_instance().unwrap();
        let right = b.open_workbench_instance().unwrap();
        wait(|| {
            a.poll();
            b.poll();
            a.component_slots(None).len() == 1 && b.component_slots(None).len() == 1
        });
        a.mount_component(left, 1, &key).unwrap();
        wait(|| {
            a.poll();
            a.component_view(1, &key).unwrap().status == ComponentStatus::Ready
        });
        a.mount_component(sibling, 2, &key).unwrap();
        wait(|| {
            b.poll();
            b.list()
                .iter()
                .any(|i| i.id == plugin && i.status == PluginStatus::Ready)
        });
        b.mount_component(right, 1, &key).unwrap();
        wait(|| {
            b.component_session(plugin)
                .lock()
                .receipt
                .as_ref()
                .is_some_and(|r| r.phase == Phase::Done(ComponentStatus::Ready))
        });
        b.poll_before_attachment(&key.installation);
        assert_eq!(
            b.component_view(1, &key).unwrap().status,
            ComponentStatus::Loading
        );
        assert_eq!(
            b.invoke_component(1, &key, "reset", ComponentInput::Trigger),
            Err(ErrorCode::Backpressure)
        );
        wait(|| {
            b.poll();
            b.component_view(1, &key).unwrap().status == ComponentStatus::Ready
        });
        if matches!(stop, Some(Checkpoint::Dispatch | Checkpoint::Claim)) {
            wait(|| {
                cold.poll();
                cold.component_slots(None).len() == 1
            });
            a.set_component_preset(plugin, true).unwrap();
            wait(|| a.component_session(plugin).lock().preset_sent);
        }
        let (entered, paused) = mpsc::sync_channel(1);
        let (resume, released) = mpsc::sync_channel(1);
        let released = Mutex::new(released);
        let calls = Arc::new(Mutex::new(Vec::new()));
        let observed = calls.clone();
        let target = a.subtitle_session_id;
        let probe = Arc::new(move |at, window| {
            if at == Checkpoint::GuestReturned {
                observed.lock().unwrap().push(window);
            }
            if window == target && Some(at) == stop {
                entered.send(()).unwrap();
                released
                    .lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(10))
                    .unwrap();
            }
        });
        for window in [&a, &b] {
            window.component_session(plugin).lock().probe = Some(probe.clone());
        }
        a.invoke_component(1, &key, "reset", ComponentInput::Trigger)
            .unwrap();
        if stop.is_some() {
            paused.recv_timeout(Duration::from_secs(10)).unwrap();
        } else {
            wait(|| {
                a.component_session(plugin)
                    .lock()
                    .receipt
                    .as_ref()
                    .is_some_and(|r| r.phase == Phase::Done(applied))
            });
        }
        // Same provider and local generation in another window. Its result must
        // remain observable even with the first window stalled and the Hub full.
        b.invoke_component(1, &key, "reset", ComponentInput::Trigger)
            .unwrap();
        a.close_workbench_instance(left);
        let replacement = a.open_workbench_instance().unwrap();
        a.mount_component(replacement, 3, &key).unwrap();
        assert!(a.component_view(1, &key).is_none());
        if stop == Some(Checkpoint::Dispatch) {
            let tick = HostEvent::Tick {
                generation: a.generation(),
                position: 0.,
                duration: 10.,
                paused: true,
            };
            // Leave exactly one place for Begin. The preset itself cannot
            // be queued, so no use may survive on the new window.
            for _ in 0..62 {
                assert!(a.send_to(plugin, tick.clone()).notices.is_empty());
            }
            assert_eq!(
                cold.set_component_preset(plugin, true),
                Err(ErrorCode::Backpressure)
            );
            assert!(!cold.component_active(plugin));
            assert!(!a.send_to(plugin, tick).notices.is_empty());
            // The old preset is leaving while an independent mount remains.
            // A full queue must not leave that mount locked in preset mode.
            a.set_component_preset(plugin, false).unwrap();
            a.poll();
            assert_eq!(
                a.invoke_component(3, &key, "reset", ComponentInput::Trigger),
                Err(ErrorCode::Backpressure)
            );
            assert!(a.component_session(plugin).lock().receipt.is_none());
            assert!(a.component_deadline().is_some()); // only the unsent preset exit
            a.advance_seek().unwrap();
        } else if stop == Some(Checkpoint::Claim) {
            // The Hub still drains, but the Actor is paused with a full mailbox.
            // Preset events, unlike ticks, are independent of manifest subscriptions.
            for _ in 0..32 {
                assert!(
                    a.send_to(plugin, HostEvent::PresetActivated)
                        .notices
                        .is_empty()
                );
            }
            a.set_component_preset(plugin, false).unwrap();
            let session = a.component_session(plugin);
            wait(|| session.lock().preset_in_flight == 0);
            let state = session.lock();
            assert!(state.preset_sent);
            assert!(state.preset_retry.is_some());
        }
        if stop.is_some() {
            resume.send(()).unwrap();
        }
        wait(|| {
            b.poll();
            b.component_view(1, &key).unwrap().status == applied
        });
        assert_eq!(b.sidebar_panels()[0].1.title, "Reset");
        let executed = matches!(stop, None | Some(Checkpoint::GuestReturned));
        let expected = if executed {
            vec![target, b.subtitle_session_id]
        } else {
            vec![b.subtitle_session_id]
        };
        assert_eq!(*calls.lock().unwrap(), expected, "{stop:?}");
        wait(|| {
            a.poll();
            !a.component_view(2, &key).unwrap().preset && a.component_deadline().is_none()
        });
        for generation in [2, 3] {
            assert!(!a.component_view(generation, &key).unwrap().preset);
            assert_eq!(
                a.component_view(generation, &key).unwrap().status,
                ComponentStatus::Ready
            );
        }
        assert_eq!(a.sidebar_panels().len(), usize::from(executed));
        if executed {
            assert_eq!(a.sidebar_panels()[0].1.title, "Reset");
        }
        let usage = Arc::downgrade(a.component_session(plugin));
        a.set_component_native(plugin, true).unwrap();
        a.close_workbench_instance(sibling);
        a.close_workbench_instance(replacement);
        assert!(a.component_active(plugin));
        assert_eq!(a.sidebar_panels().len(), usize::from(executed));
        a.set_component_native(plugin, false).unwrap();
        assert!(!a.component_active(plugin));
        assert!(a.sidebar_panels().is_empty());
        wait(|| usage.upgrade().is_none());
        assert_eq!(b.component_view(1, &key).unwrap().status, applied);
        assert_eq!(*calls.lock().unwrap(), expected);
        b.close_workbench_instance(right);
        host.shutdown();
    }
}
