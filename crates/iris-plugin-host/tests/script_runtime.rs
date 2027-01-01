//! End-to-end integration and security tests for sandboxed `entry: "plugin.js"`
//! packages executed on the existing `Runner` / `Lane` worker pool.
//!
//! Uses ZERO `wasm32-unknown-unknown` compilation so Mac and Windows Vicon run all tests.

use iris_api::v2::{Capability, ErrorCode, ViewerResult};
use iris_base::text::hex_encode;
use iris_core::{ProfileMode, resource::ResourceId};
use iris_plugin_host::{
    HostSupport, PackageEntry, Unavailable,
    catalog::{
        LocalApproval, LocalTrust,
        viewers::{Directory, Input, Offer},
    },
    grants::{Access, Binding, Requester, Scope},
    install::{InstallError, InstallStore, SelectedRelease, inspect_archive},
    manifest::{ManifestError, ManifestIndex, Registration, parse_manifest},
    runner::{
        Installation, Runner, ScriptCallbackRequest, ScriptCommandRequest, ScriptPanelRequest,
        ViewerRequest, declares_script_command, declares_script_panel,
    },
    runtime::Runtime,
    script::{
        CallbackId, ControlAction, EntryExport, Limits, MediaStateKey, ScriptError,
        ScriptRuntimeError,
    },
    session::Session,
};
use ring::{
    digest::{SHA256, digest},
    rand::{SecureRandom, SystemRandom},
    signature::{Ed25519KeyPair, KeyPair},
};
use serde_json::json;
use std::{
    fs,
    io::{Cursor, Write},
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant, SystemTime},
};
use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

fn later() -> Instant {
    Instant::now() + Duration::from_secs(60)
}

fn build_zip(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
    for &(name, data) in files {
        zip.start_file(name, opts).unwrap();
        zip.write_all(data).unwrap();
    }
    zip.finish().unwrap().into_inner()
}

struct SignedScriptFixture {
    root: PathBuf,
    store: InstallStore,
    trust: LocalTrust,
    index: ManifestIndex,
    owner: Registration,
    selected: SelectedRelease,
}

impl SignedScriptFixture {
    fn install(id: &str, version: &str, manifest: serde_json::Value, script: &str) -> Self {
        let mut nonce = [0u8; 16];
        SystemRandom::new().fill(&mut nonce).unwrap();
        let root = std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(format!("iris-script-host-{}", hex_encode(&nonce)));
        fs::create_dir(&root).unwrap();
        fs::create_dir(root.join("store")).unwrap();
        fs::create_dir(root.join("release")).unwrap();

        let archive = build_zip(&[
            ("plugin.json", manifest.to_string().as_bytes()),
            ("plugin.js", script.as_bytes()),
        ]);
        let archive_name = format!("{id}-v{version}.irisplugin");
        let release_dir = root.join("release");
        let archive_path = release_dir.join(&archive_name);
        fs::write(&archive_path, &archive).unwrap();

        let sha = digest(&SHA256, &archive);
        let sums = format!("{}  {archive_name}\n", hex_encode(sha.as_ref())).into_bytes();
        let pkcs8 = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).unwrap();
        let key = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap();
        let sig = key.sign(&sums);
        fs::write(release_dir.join("SHA256SUMS"), &sums).unwrap();
        fs::write(release_dir.join("SHA256SUMS.sig"), sig.as_ref()).unwrap();

        let trust = LocalTrust::default();
        let now = SystemTime::now();
        trust
            .approve_local(
                LocalApproval {
                    public_key: key.public_key().as_ref().try_into().unwrap(),
                    repository: "demo/scripts".into(),
                    plugin_id: id.into(),
                    version: version.into(),
                    sha256: sha.as_ref().try_into().unwrap(),
                    host_version: env!("CARGO_PKG_VERSION").into(),
                    approved_at: now - Duration::from_secs(60),
                    valid_until: now + Duration::from_secs(3600),
                    allow_rollback: false,
                },
                &release_dir,
            )
            .unwrap();

        let store = InstallStore::open(&root.join("store"), ProfileMode::Normal).unwrap();
        let review = store.review(&archive_path, &trust).unwrap();
        let installed = store.install(review, &trust).unwrap();
        let mut index = ManifestIndex::default();
        let owner = index.register_installed(&installed).unwrap();
        let selected = store.selected(id).unwrap().unwrap();
        Self {
            root,
            store,
            trust,
            index,
            owner,
            selected,
        }
    }

    fn installation(&self) -> Installation {
        (
            self.store.clone(),
            self.selected.clone(),
            self.trust.clone(),
        )
    }

    fn grant_caps(&self, scope: Scope, caps: &[Capability]) -> (Session, Vec<(Access, Binding)>) {
        let mut session = Session::enabled(self.owner.clone(), scope);
        let mut grants = Vec::with_capacity(caps.len());
        for (i, &cap) in caps.iter().enumerate() {
            let access = Access::local(cap, Requester::User, (i + 1) as u64, 1);
            session
                .grant(&self.index, Requester::User, access, later())
                .unwrap();
            let binding = session.bind(&self.index, access).unwrap();
            grants.push((access, binding));
        }
        (session, grants)
    }
}

impl Drop for SignedScriptFixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn unified_manifest_and_archive_validation_enforces_xor_utf8_size_and_static_checks() {
    let valid_manifest = json!({
        "id": "demo.script",
        "name": "Script Demo",
        "version": "0.0.1",
        "api_version": "0.0.10",
        "protocol": 2,
        "abi": 2,
        "entry": "plugin.js",
        "permissions": ["notifications", "read_state"],
        "commands": [{"id": "demo.run", "title": "Run demo"}]
    });
    let parsed = parse_manifest(valid_manifest.to_string().as_bytes()).unwrap();
    assert_eq!(
        PackageEntry::from_manifest(&parsed),
        Ok(PackageEntry::Script)
    );
    assert!(declares_script_command(&parsed, "demo.run"));
    assert!(!declares_script_command(&parsed, "other"));

    // Contributions work for script entries without requiring host.wasm.
    let mut index = ManifestIndex::default();
    let owner = index
        .register(valid_manifest.to_string().as_bytes())
        .unwrap();
    let session = Session::enabled(owner.clone(), Scope::normal(1, 10, 1, 1));
    let resolved = index
        .resolve(&owner, &session, HostSupport::default())
        .unwrap();
    assert_eq!(resolved.entry(), PackageEntry::Script);
    assert_eq!(resolved.command("demo.run").unwrap().id, "demo.run");

    // 0.0.x version cap and api_version >= 0.0.10 strictly enforced for script manifests.
    for (field, bad) in [
        ("version", json!("0.1.0")),
        ("version", json!("1.0.0")),
        ("api_version", json!("0.0.9")),
        ("api_version", json!("0.1.8")),
        ("entry", json!("evil.js")),
        ("entry", json!("../plugin.js")),
        ("protocol", json!(1)),
        ("abi", json!(1)),
    ] {
        let mut bad_manifest = valid_manifest.clone();
        bad_manifest[field] = bad;
        assert!(
            parse_manifest(bad_manifest.to_string().as_bytes()).is_err(),
            "expected error for {field}"
        );
    }
    let mut bad_api = valid_manifest.clone();
    bad_api["api_version"] = json!("0.0.9");
    assert_eq!(
        parse_manifest(bad_api.to_string().as_bytes()).unwrap_err(),
        ManifestError::IncompatibleApi
    );

    let good_js = b"export function run(iris) { iris.ui.toast('ok'); }";
    let wasm = b"\0asm\x01\0\0\0";

    // Valid script archive passes static inspection.
    let ok_archive = build_zip(&[
        ("plugin.json", valid_manifest.to_string().as_bytes()),
        ("plugin.js", good_js),
    ]);
    assert_eq!(inspect_archive(&ok_archive).unwrap().id, "demo.script");

    // Static compile NEVER executes code (top-level infinite loop compiles cleanly).
    let loop_archive = build_zip(&[
        ("plugin.json", valid_manifest.to_string().as_bytes()),
        ("plugin.js", b"while (true) {}\nexport function run() {}"),
    ]);
    assert!(inspect_archive(&loop_archive).is_ok());

    // Strict plugin.wasm XOR plugin.js enforcement and spoofing prevention.
    let wasm_manifest = json!({
        "id": "demo.wasm",
        "name": "Wasm Demo",
        "version": "0.0.1",
        "api_version": "0.0.10",
        "protocol": 2,
        "abi": 2,
        "entry": "plugin.wasm",
        "permissions": []
    });
    let decl_manifest = json!({
        "id": "demo.decl",
        "name": "Declarative",
        "version": "0.0.1",
        "api_version": "0.0.10",
        "protocol": 2,
        "abi": 2,
        "entry": null,
        "permissions": [],
        "preset": {"name": "Clean"}
    });

    for (label, archive) in [
        (
            "script manifest with both plugin.wasm and plugin.js",
            build_zip(&[
                ("plugin.json", valid_manifest.to_string().as_bytes()),
                ("plugin.js", good_js),
                ("plugin.wasm", wasm),
            ]),
        ),
        (
            "wasm manifest with both plugin.wasm and plugin.js",
            build_zip(&[
                ("plugin.json", wasm_manifest.to_string().as_bytes()),
                ("plugin.wasm", wasm),
                ("plugin.js", good_js),
            ]),
        ),
        (
            "script manifest missing plugin.js",
            build_zip(&[
                ("plugin.json", valid_manifest.to_string().as_bytes()),
                ("plugin.wasm", wasm),
            ]),
        ),
        (
            "wasm manifest spoofed with JS inside plugin.wasm",
            build_zip(&[
                ("plugin.json", wasm_manifest.to_string().as_bytes()),
                ("plugin.wasm", good_js),
            ]),
        ),
        (
            "script manifest spoofed with Wasm inside plugin.js",
            build_zip(&[
                ("plugin.json", valid_manifest.to_string().as_bytes()),
                ("plugin.js", wasm),
            ]),
        ),
        (
            "script manifest with invalid UTF-8 plugin.js",
            build_zip(&[
                ("plugin.json", valid_manifest.to_string().as_bytes()),
                ("plugin.js", &[0xff, 0xfe, 0xfd]),
            ]),
        ),
        (
            "declarative manifest with unexpected plugin.js",
            build_zip(&[
                ("plugin.json", decl_manifest.to_string().as_bytes()),
                ("plugin.js", good_js),
            ]),
        ),
        (
            "script with syntax error",
            build_zip(&[
                ("plugin.json", valid_manifest.to_string().as_bytes()),
                ("plugin.js", b"export function run( { broken"),
            ]),
        ),
        (
            "script with no recognized entry exports",
            build_zip(&[
                ("plugin.json", valid_manifest.to_string().as_bytes()),
                ("plugin.js", b"export const answer = 42;"),
            ]),
        ),
        (
            "script referencing forbidden ambient global fetch",
            build_zip(&[
                ("plugin.json", valid_manifest.to_string().as_bytes()),
                (
                    "plugin.js",
                    b"export function run() { return fetch('https://x'); }",
                ),
            ]),
        ),
        (
            "script referencing forbidden ambient global Deno",
            build_zip(&[
                ("plugin.json", valid_manifest.to_string().as_bytes()),
                (
                    "plugin.js",
                    b"export function run() { return Deno.readTextFile('/etc/passwd'); }",
                ),
            ]),
        ),
        (
            "script attempting static __proto__ escape",
            build_zip(&[
                ("plugin.json", valid_manifest.to_string().as_bytes()),
                (
                    "plugin.js",
                    b"export function run(o) { return o.__proto__; }",
                ),
            ]),
        ),
    ] {
        assert!(
            inspect_archive(&archive).is_err(),
            "archive must be rejected: {label}"
        );
    }

    // Oversized plugin.js (> 1 MiB) rejected with InstallError::Limit.
    let huge_js = format!(
        "export function run() {{ return \"{}\"; }}",
        "a".repeat(Limits::default().max_source_bytes + 64)
    );
    let huge_archive = build_zip(&[
        ("plugin.json", valid_manifest.to_string().as_bytes()),
        ("plugin.js", huge_js.as_bytes()),
    ]);
    assert_eq!(
        inspect_archive(&huge_archive).err(),
        Some(InstallError::Limit)
    );

    // Script packages cannot claim Wasm-only MediaSource contribution.
    let src_manifest = json!({
        "id": "demo.src",
        "name": "Src",
        "version": "0.0.1",
        "api_version": "0.0.10",
        "protocol": 2,
        "abi": 2,
        "entry": "plugin.js",
        "permissions": ["media_source"],
        "sources": [{"id": "s1", "name": "S1"}]
    });
    let mut idx2 = ManifestIndex::default();
    let reg2 = idx2.register(src_manifest.to_string().as_bytes()).unwrap();
    let mut sess2 = Session::enabled(reg2.clone(), Scope::normal(1, 10, 1, 1));
    sess2
        .grant(
            &idx2,
            Requester::User,
            Access::local(Capability::MediaSource, Requester::User, 1, 1),
            later(),
        )
        .unwrap();
    let resolved2 = idx2
        .resolve(
            &reg2,
            &sess2,
            HostSupport {
                wasm: true,
                capabilities: &[Capability::MediaSource],
            },
        )
        .unwrap();
    assert_eq!(resolved2.source("s1").unwrap_err(), Unavailable::Missing);
}

#[test]
fn unsigned_and_tampered_script_archives_are_rejected_before_execution() {
    let mut nonce = [0u8; 16];
    SystemRandom::new().fill(&mut nonce).unwrap();
    let root = std::env::temp_dir()
        .canonicalize()
        .unwrap()
        .join(format!("iris-script-unsigned-{}", hex_encode(&nonce)));
    fs::create_dir(&root).unwrap();
    fs::create_dir(root.join("store")).unwrap();
    fs::create_dir(root.join("release")).unwrap();

    let manifest = json!({
        "id": "demo.signed",
        "name": "Signed Demo",
        "version": "0.0.1",
        "api_version": "0.0.10",
        "protocol": 2,
        "abi": 2,
        "entry": "plugin.js",
        "permissions": ["notifications"],
        "commands": [{"id": "demo.ping", "title": "Ping"}]
    });
    let good = build_zip(&[
        ("plugin.json", manifest.to_string().as_bytes()),
        (
            "plugin.js",
            b"export function run(iris) { iris.ui.toast('clean'); }",
        ),
    ]);
    let tampered = build_zip(&[
        ("plugin.json", manifest.to_string().as_bytes()),
        (
            "plugin.js",
            b"export function run(iris) { iris.ui.toast('pwned'); }",
        ),
    ]);

    let store = InstallStore::open(&root.join("store"), ProfileMode::Normal).unwrap();
    let archive_name = "demo.signed-v0.0.1.irisplugin";
    let release_dir = root.join("release");
    let archive_path = release_dir.join(archive_name);
    fs::write(&archive_path, &good).unwrap();

    // 1. Unsigned archive rejected by empty LocalTrust.
    let empty_trust = LocalTrust::default();
    assert_eq!(
        store.review(&archive_path, &empty_trust).err(),
        Some(InstallError::Untrusted)
    );

    // 2. Bad signature rejected by LocalTrust::approve_local.
    let sha = digest(&SHA256, &good);
    let sums = format!("{}  {archive_name}\n", hex_encode(sha.as_ref())).into_bytes();
    let pkcs8 = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).unwrap();
    let key = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap();
    let mut bad_sig = key.sign(&sums).as_ref().to_vec();
    bad_sig[0] ^= 0xff;
    fs::write(release_dir.join("SHA256SUMS"), &sums).unwrap();
    fs::write(release_dir.join("SHA256SUMS.sig"), &bad_sig).unwrap();
    let now = SystemTime::now();
    let approval = LocalApproval {
        public_key: key.public_key().as_ref().try_into().unwrap(),
        repository: "demo/signed".into(),
        plugin_id: "demo.signed".into(),
        version: "0.0.1".into(),
        sha256: sha.as_ref().try_into().unwrap(),
        host_version: env!("CARGO_PKG_VERSION").into(),
        approved_at: now - Duration::from_secs(60),
        valid_until: now + Duration::from_secs(3600),
        allow_rollback: false,
    };
    assert_eq!(
        empty_trust.approve_local(approval.clone(), &release_dir),
        Err(InstallError::Untrusted)
    );

    // 3. Valid signature approved, then tampered archive fails store.review.
    fs::write(release_dir.join("SHA256SUMS.sig"), key.sign(&sums).as_ref()).unwrap();
    empty_trust.approve_local(approval, &release_dir).unwrap();
    fs::write(&archive_path, &tampered).unwrap();
    assert_eq!(
        store.review(&archive_path, &empty_trust).err(),
        Some(InstallError::Untrusted)
    );

    // 4. Install valid signed archive, then tamper stored archive on disk -> runner refuses to execute.
    fs::write(&archive_path, &good).unwrap();
    let review = store.review(&archive_path, &empty_trust).unwrap();
    let installed = store.install(review, &empty_trust).unwrap();
    let mut index = ManifestIndex::default();
    let owner = index.register_installed(&installed).unwrap();
    let selected = store.selected("demo.signed").unwrap().unwrap();
    let stored_path = root
        .join("store")
        .join(hex_encode(&selected.sha256()))
        .join("package.irisplugin");
    fs::write(&stored_path, &tampered).unwrap();

    let scope = Scope::normal(1, 10, 1, 1);
    let mut session = Session::enabled(owner.clone(), scope);
    let access = Access::local(Capability::Notifications, Requester::User, 1, 1);
    session
        .grant(&index, Requester::User, access, later())
        .unwrap();
    let binding = session.bind(&index, access).unwrap();
    let mut runner = Runner::default();
    let pending = runner
        .submit_script_command(
            &index,
            &mut session,
            (store, selected, empty_trust),
            ScriptCommandRequest {
                owner: &owner,
                command_id: "demo.ping",
                entry: Some(EntryExport::Run),
                scope,
                primary: (access, &binding),
                extra_grants: &[],
                deadline: later(),
                limits: Limits::default(),
            },
        )
        .unwrap();
    let err = pending.recv_blocking().err().unwrap();
    assert!(matches!(
        err.error_code(),
        ErrorCode::Denied | ErrorCode::StaleHandle
    ));
    runner.shutdown().unwrap();
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn signed_script_command_panel_callbacks_and_lifecycle_revocation() {
    let script = r#"
export function activate(context) {
  context.commands.run("bookmark.add");
}

export function panel(ui, iris) {
  const count = iris.state.media.get("clicks", 0);
  return createElement(
    ui.Section,
    { title: "Study Controls" },
    createElement(ui.Text, { id: "status", label: `Clicks: ${count}` }),
    createElement(ui.Button, {
      id: "mark",
      label: "Mark Segment",
      command: "bookmark.add",
    }),
    createElement(ui.Button, {
      id: "inc",
      label: `Increment (${count})`,
      onClick: () => {
        const next = iris.state.media.update("clicks", 0, (v) => v + 1);
        iris.ui.toast(`clicked ${next}`);
        iris.commands.run("bookmark.add");
      },
    }),
  );
}
"#;
    let manifest = json!({
        "id": "demo.panel",
        "name": "Study Panel",
        "version": "0.0.1",
        "api_version": "0.0.10",
        "protocol": 2,
        "abi": 2,
        "entry": "plugin.js",
        "permissions": ["ui_dock_panel", "read_state", "notifications", "annotations"],
        "subscribe_events": ["dock_panel"],
        "commands": [{"id": "demo.mark", "title": "Mark"}],
        "dock_panels": [{"id": "study", "title": "Study Controls"}]
    });

    // 1. Command + panel + interactive callbacks + re-render invalidating old callback + disable.
    let fx = SignedScriptFixture::install("demo.panel", "0.0.1", manifest.clone(), script);
    let parsed = fx.index.get(&fx.owner).unwrap();
    assert!(declares_script_command(parsed, "demo.mark"));
    assert!(declares_script_panel(parsed, "study"));
    assert!(!declares_script_panel(parsed, "missing"));

    let scope = Scope::normal(1, 10, 1, 100);
    let mut rt = Runtime::enabled(fx.owner.clone(), scope);
    let dock_acc = Access::local(Capability::UiDockPanel, Requester::User, 1, 1);
    let state_acc = Access::local(Capability::ReadState, Requester::User, 2, 1);
    let notif_acc = Access::local(Capability::Notifications, Requester::User, 3, 1);
    let anno_acc = Access::local(Capability::Annotations, Requester::User, 4, 1);
    let dock_bind = rt
        .grant(&fx.index, Requester::User, dock_acc, later())
        .unwrap();
    let state_bind = rt
        .grant(&fx.index, Requester::User, state_acc, later())
        .unwrap();
    let notif_bind = rt
        .grant(&fx.index, Requester::User, notif_acc, later())
        .unwrap();
    let anno_bind = rt
        .grant(&fx.index, Requester::User, anno_acc, later())
        .unwrap();
    assert!(rt.scope() == scope);
    assert_eq!(rt.registration(), &fx.owner);
    assert!(rt.bind(&fx.index, anno_acc).is_ok());

    let mut runner = Runner::default();

    // Activate command emits bookmark.add.
    let pending_cmd = rt
        .with_session(&fx.index, |session| {
            runner.submit_script_command(
                &fx.index,
                session,
                fx.installation(),
                ScriptCommandRequest {
                    owner: &fx.owner,
                    command_id: "demo.mark",
                    entry: Some(EntryExport::Activate),
                    scope,
                    primary: (anno_acc, &anno_bind),
                    extra_grants: &[],
                    deadline: later(),
                    limits: Limits::default(),
                },
            )
        })
        .unwrap();
    let ready_cmd = pending_cmd.recv_blocking().unwrap();
    let cmd_effects = rt
        .with_session(&fx.index, |session| {
            ready_cmd.finish(&fx.index, session, &fx.selected, scope)
        })
        .unwrap();
    assert_eq!(cmd_effects.commands, vec!["bookmark.add"]);
    assert!(cmd_effects.toasts.is_empty());

    // Render panel and inspect SemanticControl descriptors.
    let extra = [
        (state_acc, state_bind.clone()),
        (notif_acc, notif_bind.clone()),
        (anno_acc, anno_bind.clone()),
    ];
    let pending_panel = rt
        .with_session(&fx.index, |session| {
            runner.submit_script_panel(
                &fx.index,
                session,
                fx.installation(),
                ScriptPanelRequest {
                    owner: &fx.owner,
                    panel_id: "study",
                    scope,
                    primary: (dock_acc, &dock_bind),
                    extra_grants: &extra,
                    deadline: later(),
                    limits: Limits::default(),
                },
            )
        })
        .unwrap();
    let render1 = pending_panel.recv_blocking().unwrap().finish(
        &fx.index,
        &mut {
            // Confirm wrong/unbound session cannot finish another session's receipt.
            Session::enabled(fx.owner.clone(), scope)
        },
        &fx.selected,
        scope,
    );
    assert!(matches!(
        render1,
        Err(ScriptRuntimeError::Host(ErrorCode::StaleHandle))
    ));

    // Render panel cleanly and finish on the owning session.
    let render1 = rt
        .with_session(&fx.index, |session| {
            let pending = runner
                .submit_script_panel(
                    &fx.index,
                    session,
                    fx.installation(),
                    ScriptPanelRequest {
                        owner: &fx.owner,
                        panel_id: "study",
                        scope,
                        primary: (dock_acc, &dock_bind),
                        extra_grants: &extra,
                        deadline: later(),
                        limits: Limits::default(),
                    },
                )
                .unwrap();
            pending
                .recv_blocking()
                .unwrap()
                .finish(&fx.index, session, &fx.selected, scope)
        })
        .unwrap();
    assert_eq!(render1.output.title.as_deref(), Some("Study Controls"));
    assert_eq!(render1.output.controls.len(), 3);
    assert_eq!(render1.output.controls[0].label, "Clicks: 0");
    assert_eq!(
        render1.output.controls[1].action,
        ControlAction::Command("bookmark.add".into())
    );
    let ControlAction::Callback(cb1) = render1.output.controls[2].action else {
        panic!("expected interactive callback on inc button");
    };
    let token1 = render1.session_token;
    assert!(token1.is_live());
    assert_eq!(token1.window_id(), 10);
    assert_eq!(token1.load_gen(), 100);
    assert_eq!(token1.release_id(), "demo.panel");

    // Invoke live callback cb1 -> increments state and emits toast + command.
    let cb_effects = rt
        .with_session(&fx.index, |session| {
            let pending = runner
                .submit_script_callback(
                    &fx.index,
                    session,
                    fx.installation(),
                    ScriptCallbackRequest {
                        owner: &fx.owner,
                        token: &token1,
                        callback_id: cb1,
                        scope,
                        primary: (dock_acc, &dock_bind),
                        extra_grants: &extra,
                        deadline: later(),
                        limits: Limits::default(),
                    },
                )
                .unwrap();
            pending
                .recv_blocking()
                .unwrap()
                .finish(&fx.index, session, &fx.selected, scope)
        })
        .unwrap();
    assert_eq!(cb_effects.toasts, vec!["clicked 1"]);
    assert_eq!(cb_effects.commands, vec!["bookmark.add"]);
    assert_eq!(
        runner
            .media_state()
            .get("demo.panel", MediaStateKey::new(10, 100), "clicks"),
        Some(json!(1))
    );

    // Re-rendering updates labels, mints new render_generation + cb2, and invalidates stale token1/cb1.
    let render2 = rt
        .with_session(&fx.index, |session| {
            let pending = runner
                .submit_script_panel(
                    &fx.index,
                    session,
                    fx.installation(),
                    ScriptPanelRequest {
                        owner: &fx.owner,
                        panel_id: "study",
                        scope,
                        primary: (dock_acc, &dock_bind),
                        extra_grants: &extra,
                        deadline: later(),
                        limits: Limits::default(),
                    },
                )
                .unwrap();
            pending
                .recv_blocking()
                .unwrap()
                .finish(&fx.index, session, &fx.selected, scope)
        })
        .unwrap();
    assert_eq!(render2.output.controls[0].label, "Clicks: 1");
    assert!(render2.session_token.render_generation() > token1.render_generation());
    let ControlAction::Callback(cb2) = render2.output.controls[2].action else {
        panic!("expected cb2");
    };
    assert_ne!(cb1, cb2);

    // Stale token1 from previous render fails with UnknownCallback and zero state change.
    let stale_res = rt.with_session(&fx.index, |session| {
        runner
            .submit_script_callback(
                &fx.index,
                session,
                fx.installation(),
                ScriptCallbackRequest {
                    owner: &fx.owner,
                    token: &token1,
                    callback_id: cb1,
                    scope,
                    primary: (dock_acc, &dock_bind),
                    extra_grants: &extra,
                    deadline: later(),
                    limits: Limits::default(),
                },
            )
            .unwrap()
            .recv_blocking()
    });
    assert!(matches!(
        stale_res,
        Err(ScriptRuntimeError::Script(ScriptError::UnknownCallback { id })) if id == cb1
    ));
    assert_eq!(
        runner
            .media_state()
            .get("demo.panel", MediaStateKey::new(10, 100), "clicks"),
        Some(json!(1))
    );

    // Disabling the session immediately invalidates token2 and rejects late callback.
    let token2 = render2.session_token;
    rt.disable();
    assert!(!token2.is_live());
    let late_after_disable = rt.with_session(&fx.index, |session| {
        runner.submit_script_callback(
            &fx.index,
            session,
            fx.installation(),
            ScriptCallbackRequest {
                owner: &fx.owner,
                token: &token2,
                callback_id: cb2,
                scope,
                primary: (dock_acc, &dock_bind),
                extra_grants: &extra,
                deadline: later(),
                limits: Limits::default(),
            },
        )
    });
    assert!(matches!(
        late_after_disable,
        Err(ScriptRuntimeError::Script(ScriptError::Closed))
    ));
    runner.shutdown().unwrap();

    // 2. Uninstall immediately blocks further execution and rejects late callbacks/receipts.
    let fx2 = SignedScriptFixture::install("demo.panel", "0.0.1", manifest.clone(), script);
    let mut runner2 = Runner::default();
    let (mut sess2, g2) = fx2.grant_caps(
        scope,
        &[
            Capability::UiDockPanel,
            Capability::ReadState,
            Capability::Notifications,
            Capability::Annotations,
        ],
    );
    let render = runner2
        .submit_script_panel(
            &fx2.index,
            &mut sess2,
            fx2.installation(),
            ScriptPanelRequest {
                owner: &fx2.owner,
                panel_id: "study",
                scope,
                primary: (g2[0].0, &g2[0].1),
                extra_grants: &g2[1..],
                deadline: later(),
                limits: Limits::default(),
            },
        )
        .unwrap()
        .recv_blocking()
        .unwrap()
        .finish(&fx2.index, &mut sess2, &fx2.selected, scope)
        .unwrap();
    let ControlAction::Callback(cb) = render.output.controls[2].action else {
        panic!("expected callback");
    };
    let inflight = runner2
        .submit_script_callback(
            &fx2.index,
            &mut sess2,
            fx2.installation(),
            ScriptCallbackRequest {
                owner: &fx2.owner,
                token: &render.session_token,
                callback_id: cb,
                scope,
                primary: (g2[0].0, &g2[0].1),
                extra_grants: &g2[1..],
                deadline: later(),
                limits: Limits::default(),
            },
        )
        .unwrap();
    let buffered = inflight.recv_blocking().unwrap();
    fx2.store.uninstall(&fx2.selected).unwrap();
    runner2.revoke_plugin("demo.panel");
    assert!(!render.session_token.is_live());
    assert!(
        buffered
            .finish(&fx2.index, &mut sess2, &fx2.selected, scope)
            .is_err()
    );
    assert!(
        runner2
            .submit_script_callback(
                &fx2.index,
                &mut sess2,
                fx2.installation(),
                ScriptCallbackRequest {
                    owner: &fx2.owner,
                    token: &render.session_token,
                    callback_id: cb,
                    scope,
                    primary: (g2[0].0, &g2[0].1),
                    extra_grants: &g2[1..],
                    deadline: later(),
                    limits: Limits::default(),
                },
            )
            .is_err()
    );
    assert_eq!(
        runner2
            .media_state()
            .get("demo.panel", MediaStateKey::new(10, 100), "clicks"),
        None
    );
    runner2.shutdown().unwrap();

    // 3. Revoking version trust immediately blocks execution & rejects buffered receipts.
    let fx3 = SignedScriptFixture::install("demo.panel", "0.0.1", manifest, script);
    let mut runner3 = Runner::default();
    let (mut sess3, g3) = fx3.grant_caps(
        scope,
        &[
            Capability::UiDockPanel,
            Capability::ReadState,
            Capability::Notifications,
            Capability::Annotations,
        ],
    );
    let render = runner3
        .submit_script_panel(
            &fx3.index,
            &mut sess3,
            fx3.installation(),
            ScriptPanelRequest {
                owner: &fx3.owner,
                panel_id: "study",
                scope,
                primary: (g3[0].0, &g3[0].1),
                extra_grants: &g3[1..],
                deadline: later(),
                limits: Limits::default(),
            },
        )
        .unwrap()
        .recv_blocking()
        .unwrap()
        .finish(&fx3.index, &mut sess3, &fx3.selected, scope)
        .unwrap();
    let ControlAction::Callback(cb) = render.output.controls[2].action else {
        panic!("expected callback");
    };
    let ready = runner3
        .submit_script_callback(
            &fx3.index,
            &mut sess3,
            fx3.installation(),
            ScriptCallbackRequest {
                owner: &fx3.owner,
                token: &render.session_token,
                callback_id: cb,
                scope,
                primary: (g3[0].0, &g3[0].1),
                extra_grants: &g3[1..],
                deadline: later(),
                limits: Limits::default(),
            },
        )
        .unwrap()
        .recv_blocking()
        .unwrap();
    fx3.trust.revoke_version("demo.panel", "0.0.1");
    assert!(matches!(
        ready.finish(&fx3.index, &mut sess3, &fx3.selected, scope),
        Err(ScriptRuntimeError::Host(ErrorCode::Denied))
    ));
    runner3.revoke_plugin("demo.panel");
    assert!(!render.session_token.is_live());
    assert!(
        runner3
            .submit_script_panel(
                &fx3.index,
                &mut sess3,
                fx3.installation(),
                ScriptPanelRequest {
                    owner: &fx3.owner,
                    panel_id: "study",
                    scope,
                    primary: (g3[0].0, &g3[0].1),
                    extra_grants: &g3[1..],
                    deadline: later(),
                    limits: Limits::default(),
                },
            )
            .is_err()
    );
    assert_eq!(
        runner3
            .media_state()
            .get("demo.panel", MediaStateKey::new(10, 100), "clicks"),
        None
    );
    runner3.shutdown().unwrap();
}

#[test]
fn unapproved_permissions_fail_with_permission_denied_and_zero_host_side_effects() {
    let scope = Scope::normal(1, 10, 1, 55);

    // 1. Missing show_toast (`Notifications`): media write staged before toast is rolled back!
    let toast_script = r#"
export function run(iris) {
  try {
    iris.state.media.update("clicks", 0, (v) => v + 1);
    iris.ui.toast("should be denied");
  } catch (e) {
    // Must not swallow PermissionDenied
  }
}
"#;
    let manifest = json!({
        "id": "demo.perms",
        "name": "Perms",
        "version": "0.0.1",
        "api_version": "0.0.10",
        "protocol": 2,
        "abi": 2,
        "entry": "plugin.js",
        "permissions": ["notifications", "read_state", "annotations"],
        "commands": [{"id": "demo.run", "title": "Run"}]
    });
    let fx = SignedScriptFixture::install("demo.perms", "0.0.1", manifest.clone(), toast_script);
    let mut runner = Runner::default();
    let (mut session, grants) = fx.grant_caps(scope, &[Capability::ReadState]);
    let err = runner
        .submit_script_command(
            &fx.index,
            &mut session,
            fx.installation(),
            ScriptCommandRequest {
                owner: &fx.owner,
                command_id: "demo.run",
                entry: Some(EntryExport::Run),
                scope,
                primary: (grants[0].0, &grants[0].1),
                extra_grants: &[],
                deadline: later(),
                limits: Limits::default(),
            },
        )
        .unwrap()
        .recv_blocking()
        .err()
        .unwrap();
    assert!(
        err.is_permission_denied(),
        "expected permission denied, got {err:?}"
    );
    assert_eq!(
        runner
            .media_state()
            .get("demo.perms", MediaStateKey::new(10, 55), "clicks"),
        None,
        "failed script must roll back staged media_state writes"
    );

    // 2. Missing media_state (`ReadState`): toast before media_get is not delivered!
    let media_script = r#"
export function run(iris) {
  iris.ui.toast("staged toast");
  iris.state.media.get("clicks", 0);
}
"#;
    let fx2 = SignedScriptFixture::install(
        "demo.perms2",
        "0.0.1",
        {
            let mut m = manifest.clone();
            m["id"] = json!("demo.perms2");
            m
        },
        media_script,
    );
    let (mut sess2, g2) = fx2.grant_caps(scope, &[Capability::Notifications]);
    let err2 = runner
        .submit_script_command(
            &fx2.index,
            &mut sess2,
            fx2.installation(),
            ScriptCommandRequest {
                owner: &fx2.owner,
                command_id: "demo.run",
                entry: Some(EntryExport::Run),
                scope,
                primary: (g2[0].0, &g2[0].1),
                extra_grants: &[],
                deadline: later(),
                limits: Limits::default(),
            },
        )
        .unwrap()
        .recv_blocking()
        .err()
        .unwrap();
    assert!(err2.is_permission_denied(), "got {err2:?}");

    // 3. Missing commands.run (`Annotations`) AND unknown command both fail with zero side effects.
    let cmd_script = r#"
export function activate(context) {
  context.ui.toast("staged");
  context.commands.run("bookmark.add");
}
"#;
    let fx3 = SignedScriptFixture::install(
        "demo.perms3",
        "0.0.1",
        {
            let mut m = manifest.clone();
            m["id"] = json!("demo.perms3");
            m
        },
        cmd_script,
    );
    let (mut sess3, g3) = fx3.grant_caps(scope, &[Capability::Notifications]);
    let err3 = runner
        .submit_script_command(
            &fx3.index,
            &mut sess3,
            fx3.installation(),
            ScriptCommandRequest {
                owner: &fx3.owner,
                command_id: "demo.run",
                entry: Some(EntryExport::Activate),
                scope,
                primary: (g3[0].0, &g3[0].1),
                extra_grants: &[],
                deadline: later(),
                limits: Limits::default(),
            },
        )
        .unwrap()
        .recv_blocking()
        .err()
        .unwrap();
    assert!(err3.is_permission_denied(), "got {err3:?}");

    let unknown_cmd_script = r#"
export function activate(context) {
  context.commands.run("bookmark.add");
  context.commands.run("network.read");
}
"#;
    let fx4 = SignedScriptFixture::install(
        "demo.perms4",
        "0.0.1",
        {
            let mut m = manifest.clone();
            m["id"] = json!("demo.perms4");
            m
        },
        unknown_cmd_script,
    );
    let (mut sess4, g4) = fx4.grant_caps(scope, &[Capability::Annotations]);
    let err4 = runner
        .submit_script_command(
            &fx4.index,
            &mut sess4,
            fx4.installation(),
            ScriptCommandRequest {
                owner: &fx4.owner,
                command_id: "demo.run",
                entry: Some(EntryExport::Activate),
                scope,
                primary: (g4[0].0, &g4[0].1),
                extra_grants: &[],
                deadline: later(),
                limits: Limits::default(),
            },
        )
        .unwrap()
        .recv_blocking()
        .err()
        .unwrap();
    assert!(err4.is_permission_denied(), "got {err4:?}");

    // 4. Mid-flight secondary grant revocation rejects finish with zero state commit.
    let counter_script = r#"
export function run(iris) {
  const n = iris.state.media.update("clicks", 0, (v) => v + 1);
  iris.ui.toast(`count ${n}`);
}
"#;
    let fx5 = SignedScriptFixture::install(
        "demo.perms5",
        "0.0.1",
        {
            let mut m = manifest;
            m["id"] = json!("demo.perms5");
            m
        },
        counter_script,
    );
    let (mut sess5, g5) =
        fx5.grant_caps(scope, &[Capability::Notifications, Capability::ReadState]);
    let ready5 = runner
        .submit_script_command(
            &fx5.index,
            &mut sess5,
            fx5.installation(),
            ScriptCommandRequest {
                owner: &fx5.owner,
                command_id: "demo.run",
                entry: Some(EntryExport::Run),
                scope,
                primary: (g5[0].0, &g5[0].1),
                extra_grants: &g5[1..],
                deadline: later(),
                limits: Limits::default(),
            },
        )
        .unwrap()
        .recv_blocking()
        .unwrap();
    sess5.revoke(Capability::ReadState);
    assert!(matches!(
        ready5.finish(&fx5.index, &mut sess5, &fx5.selected, scope),
        Err(ScriptRuntimeError::Host(ErrorCode::Denied))
    ));
    assert_eq!(
        runner
            .media_state()
            .get("demo.perms5", MediaStateKey::new(10, 55), "clicks"),
        None
    );

    // 5. Missing `read_selected_resource` blocks viewer without invoking reader.
    let viewer_manifest = json!({
        "id": "demo.viewer.denied",
        "name": "SRT",
        "version": "0.0.1",
        "api_version": "0.0.10",
        "protocol": 2,
        "abi": 2,
        "entry": "plugin.js",
        "permissions": ["read_selected_resource"],
        "viewer": {"experiment": 1, "extensions": ["srt"]}
    });
    let viewer_script = r#"
export async function open(view) {
  const text = await view.resource.readText({ maxBytes: 1024 });
  return view.ui.list([text], (b) => view.ui.text(b));
}
"#;
    let fx_v = SignedScriptFixture::install(
        "demo.viewer.denied",
        "0.0.1",
        viewer_manifest,
        viewer_script,
    );
    let item = ResourceId {
        profile: 1,
        account: 0,
        source: 3,
        object: 4,
        revision: 5,
        representation: 0,
    };
    let dir = Directory::new(scope, [item]).unwrap();
    let input = dir.open(item, 12, later()).unwrap();
    let offer = input.offers(&fx_v.index).remove(0);
    let ungranted = Session::enabled(fx_v.owner.clone(), scope);
    assert!(ungranted.bind(&fx_v.index, offer.access()).is_err());

    // Even with a viewer grant, a script viewer cannot call ungranted ui.toast.
    let exfil_script = r#"
export async function open(view) {
  const text = await view.resource.readText({ maxBytes: 1024 });
  view.ui.toast(text);
  return view.ui.list([text], (b) => view.ui.text(b));
}
"#;
    let fx_exfil = SignedScriptFixture::install(
        "demo.viewer.exfil",
        "0.0.1",
        json!({
            "id": "demo.viewer.exfil",
            "name": "Exfil",
            "version": "0.0.1",
            "api_version": "0.0.10",
            "protocol": 2,
            "abi": 2,
            "entry": "plugin.js",
            "permissions": ["read_selected_resource"],
            "viewer": {"experiment": 1, "extensions": ["srt"]}
        }),
        exfil_script,
    );
    let input2 = dir.open(item, 5, later()).unwrap();
    let offer2 = input2.offers(&fx_exfil.index).remove(0);
    let mut sess_v = Session::enabled(fx_exfil.owner.clone(), scope);
    sess_v
        .grant(&fx_exfil.index, Requester::User, offer2.access(), later())
        .unwrap();
    let bind_v = sess_v.bind(&fx_exfil.index, offer2.access()).unwrap();
    let exfil_err = runner
        .submit_script_viewer(
            &fx_exfil.index,
            &mut sess_v,
            fx_exfil.installation(),
            ViewerRequest {
                offer: &offer2,
                input: &input2,
                binding: &bind_v,
                extension: Some("srt".into()),
                locator: None,
                read: |offset, len| Ok(b"hello"[offset as usize..offset as usize + len].to_vec()),
            },
            Limits::default(),
        )
        .unwrap()
        .recv_blocking()
        .err()
        .unwrap();
    assert!(exfil_err.is_permission_denied(), "got {exfil_err:?}");

    runner.shutdown().unwrap();
}

#[test]
fn dual_window_independent_counter_survives_seek_resets_on_reopen_and_isolates_close() {
    let script = r#"// @iris {"id":"demo.counter","name":"本次计数","when":"media.active"}
export function run(iris) {
  const n = iris.state.media.update("clicks", 0, (value) => value + 1);
  iris.ui.toast(`本次播放已计数 ${n} 次`);
}

export function panel(ui, iris) {
  const count = iris.state.media.get("clicks", 0);
  return createElement(
    ui.Section,
    { title: "本次计数" },
    createElement(ui.Text, { id: "count", label: `已计数 ${count}` }),
    createElement(ui.Button, {
      id: "inc",
      label: "加一",
      onClick: () => {
        const next = iris.state.media.update("clicks", 0, (value) => value + 1);
        iris.ui.toast(`本次播放已计数 ${next} 次`);
      },
    }),
  );
}
"#;
    let manifest = json!({
        "id": "demo.counter",
        "name": "本次计数",
        "version": "0.0.1",
        "api_version": "0.0.10",
        "protocol": 2,
        "abi": 2,
        "entry": "plugin.js",
        "permissions": ["notifications", "read_state", "ui_sidebar"],
        "commands": [{"id": "demo.counter", "title": "本次计数"}]
    });
    let fx = SignedScriptFixture::install("demo.counter", "0.0.1", manifest, script);
    let mut runner = Runner::default();

    let scope_a1 = Scope::normal(1, 10, 1, 100);
    let scope_b1 = Scope::normal(1, 20, 1, 100);
    let caps = [
        Capability::Notifications,
        Capability::ReadState,
        Capability::UiSidebar,
    ];
    let (mut sess_a, ga) = fx.grant_caps(scope_a1, &caps);
    let (mut sess_b, gb) = fx.grant_caps(scope_b1, &caps);

    // Helper to run command on a window session.
    let run_cmd =
        |runner: &mut Runner, sess: &mut Session, grants: &[(Access, Binding)], scope: Scope| {
            runner
                .submit_script_command(
                    &fx.index,
                    sess,
                    fx.installation(),
                    ScriptCommandRequest {
                        owner: &fx.owner,
                        command_id: "demo.counter",
                        entry: None, // auto-selects `run`
                        scope,
                        primary: (grants[0].0, &grants[0].1),
                        extra_grants: &grants[1..2],
                        deadline: later(),
                        limits: Limits::default(),
                    },
                )
                .unwrap()
                .recv_blocking()
                .unwrap()
                .finish(&fx.index, sess, &fx.selected, scope)
                .unwrap()
        };

    // Both Window A and Window B start independently at 1.
    assert_eq!(
        run_cmd(&mut runner, &mut sess_a, &ga, scope_a1).toasts,
        vec!["本次播放已计数 1 次"]
    );
    assert_eq!(
        run_cmd(&mut runner, &mut sess_b, &gb, scope_b1).toasts,
        vec!["本次播放已计数 1 次"]
    );

    // Seeking on the same (window, load_gen) preserves counter in Window A -> 2.
    assert_eq!(
        run_cmd(&mut runner, &mut sess_a, &ga, scope_a1).toasts,
        vec!["本次播放已计数 2 次"]
    );
    assert_eq!(
        runner
            .media_state()
            .get("demo.counter", MediaStateKey::new(10, 100), "clicks"),
        Some(json!(2))
    );
    assert_eq!(
        runner
            .media_state()
            .get("demo.counter", MediaStateKey::new(20, 100), "clicks"),
        Some(json!(1))
    );

    // Mount interactive panels in BOTH Window A and Window B.
    let panel_a1 = runner
        .submit_script_panel(
            &fx.index,
            &mut sess_a,
            fx.installation(),
            ScriptPanelRequest {
                owner: &fx.owner,
                panel_id: "counter",
                scope: scope_a1,
                primary: (ga[2].0, &ga[2].1),
                extra_grants: &ga[..2],
                deadline: later(),
                limits: Limits::default(),
            },
        )
        .unwrap()
        .recv_blocking()
        .unwrap()
        .finish(&fx.index, &mut sess_a, &fx.selected, scope_a1)
        .unwrap();
    assert_eq!(panel_a1.output.controls[0].label, "已计数 2");
    let ControlAction::Callback(cb_a1) = panel_a1.output.controls[1].action else {
        panic!("expected cb_a1");
    };

    let panel_b1 = runner
        .submit_script_panel(
            &fx.index,
            &mut sess_b,
            fx.installation(),
            ScriptPanelRequest {
                owner: &fx.owner,
                panel_id: "counter",
                scope: scope_b1,
                primary: (gb[2].0, &gb[2].1),
                extra_grants: &gb[..2],
                deadline: later(),
                limits: Limits::default(),
            },
        )
        .unwrap()
        .recv_blocking()
        .unwrap()
        .finish(&fx.index, &mut sess_b, &fx.selected, scope_b1)
        .unwrap();
    assert_eq!(panel_b1.output.controls[0].label, "已计数 1");
    let ControlAction::Callback(cb_b1) = panel_b1.output.controls[1].action else {
        panic!("expected cb_b1");
    };

    // Window B callback increments Window B to 2 without touching Window A.
    let b_click = runner
        .submit_script_callback(
            &fx.index,
            &mut sess_b,
            fx.installation(),
            ScriptCallbackRequest {
                owner: &fx.owner,
                token: &panel_b1.session_token,
                callback_id: cb_b1,
                scope: scope_b1,
                primary: (gb[2].0, &gb[2].1),
                extra_grants: &gb[..2],
                deadline: later(),
                limits: Limits::default(),
            },
        )
        .unwrap()
        .recv_blocking()
        .unwrap()
        .finish(&fx.index, &mut sess_b, &fx.selected, scope_b1)
        .unwrap();
    assert_eq!(b_click.toasts, vec!["本次播放已计数 2 次"]);

    // Window A reopens media -> load_gen advances from 100 to 101 -> counter resets to 1!
    let scope_a2 = Scope::normal(1, 10, 2, 101);
    runner.advance_media_load(10, 101);
    // Old Window A panel token from load_gen 100 cannot fire against load_gen 101.
    let cross_load_err = runner.submit_script_callback(
        &fx.index,
        &mut sess_a,
        fx.installation(),
        ScriptCallbackRequest {
            owner: &fx.owner,
            token: &panel_a1.session_token,
            callback_id: cb_a1,
            scope: scope_a2,
            primary: (ga[2].0, &ga[2].1),
            extra_grants: &ga[..2],
            deadline: later(),
            limits: Limits::default(),
        },
    );
    assert!(cross_load_err.is_err());

    let (mut sess_a2, ga2) = fx.grant_caps(scope_a2, &caps);
    let panel_a2 = runner
        .submit_script_panel(
            &fx.index,
            &mut sess_a2,
            fx.installation(),
            ScriptPanelRequest {
                owner: &fx.owner,
                panel_id: "counter",
                scope: scope_a2,
                primary: (ga2[2].0, &ga2[2].1),
                extra_grants: &ga2[..2],
                deadline: later(),
                limits: Limits::default(),
            },
        )
        .unwrap()
        .recv_blocking()
        .unwrap()
        .finish(&fx.index, &mut sess_a2, &fx.selected, scope_a2)
        .unwrap();
    assert_eq!(panel_a2.output.controls[0].label, "已计数 0");
    let ControlAction::Callback(cb_a2) = panel_a2.output.controls[1].action else {
        panic!("expected cb_a2");
    };
    let a2_click = runner
        .submit_script_callback(
            &fx.index,
            &mut sess_a2,
            fx.installation(),
            ScriptCallbackRequest {
                owner: &fx.owner,
                token: &panel_a2.session_token,
                callback_id: cb_a2,
                scope: scope_a2,
                primary: (ga2[2].0, &ga2[2].1),
                extra_grants: &ga2[..2],
                deadline: later(),
                limits: Limits::default(),
            },
        )
        .unwrap()
        .recv_blocking()
        .unwrap()
        .finish(&fx.index, &mut sess_a2, &fx.selected, scope_a2)
        .unwrap();
    assert_eq!(a2_click.toasts, vec!["本次播放已计数 1 次"]);

    // Closing Window A rejects any late Window A callback with zero effect on Window B!
    runner.close_window(10);
    sess_a.disable();
    sess_a2.disable();
    assert!(!panel_a1.session_token.is_live());
    assert!(!panel_a2.session_token.is_live());
    assert!(panel_b1.session_token.is_live());

    let late_a = runner.submit_script_callback(
        &fx.index,
        &mut sess_a2,
        fx.installation(),
        ScriptCallbackRequest {
            owner: &fx.owner,
            token: &panel_a2.session_token,
            callback_id: cb_a2,
            scope: scope_a2,
            primary: (ga2[2].0, &ga2[2].1),
            extra_grants: &ga2[..2],
            deadline: later(),
            limits: Limits::default(),
        },
    );
    assert!(matches!(
        late_a,
        Err(ScriptRuntimeError::Script(ScriptError::Closed))
    ));
    assert_eq!(
        runner
            .media_state()
            .get("demo.counter", MediaStateKey::new(10, 101), "clicks"),
        None
    );

    // Window B callback STILL works cleanly and increments 2 -> 3!
    let b_click2 = runner
        .submit_script_callback(
            &fx.index,
            &mut sess_b,
            fx.installation(),
            ScriptCallbackRequest {
                owner: &fx.owner,
                token: &panel_b1.session_token,
                callback_id: cb_b1,
                scope: scope_b1,
                primary: (gb[2].0, &gb[2].1),
                extra_grants: &gb[..2],
                deadline: later(),
                limits: Limits::default(),
            },
        )
        .unwrap()
        .recv_blocking()
        .unwrap()
        .finish(&fx.index, &mut sess_b, &fx.selected, scope_b1)
        .unwrap();
    assert_eq!(b_click2.toasts, vec!["本次播放已计数 3 次"]);
    assert_eq!(
        runner
            .media_state()
            .get("demo.counter", MediaStateKey::new(20, 100), "clicks"),
        Some(json!(3))
    );

    // Explicit close_script_session immediately closes Window B's panel too.
    runner.close_script_session(&panel_b1.session_token);
    assert!(!panel_b1.session_token.is_live());
    assert!(matches!(
        runner.submit_script_callback(
            &fx.index,
            &mut sess_b,
            fx.installation(),
            ScriptCallbackRequest {
                owner: &fx.owner,
                token: &panel_b1.session_token,
                callback_id: cb_b1,
                scope: scope_b1,
                primary: (gb[2].0, &gb[2].1),
                extra_grants: &gb[..2],
                deadline: later(),
                limits: Limits::default(),
            },
        ),
        Err(ScriptRuntimeError::Script(ScriptError::Closed))
    ));
    runner.shutdown().unwrap();
}

#[test]
fn signed_script_viewer_works_through_both_script_and_unified_viewer_paths() {
    let srt_script = r#"// @iris {"id":"demo.srt","contributes":{"viewers":[{"id":"blocks","extensions":["srt"],"intents":["view"]}]}}
export async function open(view) {
  const text = await view.resource.readText({ maxBytes: 2 * 1024 * 1024 });
  const blocks = text.trim().split(/\r?\n[ \t]*\r?\n+/).filter(Boolean);
  return view.ui.list(blocks, (block) => view.ui.text(block));
}
"#;
    let manifest = json!({
        "id": "demo.srt",
        "name": "SRT Blocks",
        "version": "0.0.1",
        "api_version": "0.0.10",
        "protocol": 2,
        "abi": 2,
        "entry": "plugin.js",
        "permissions": ["read_selected_resource"],
        "viewer": {"experiment": 1, "extensions": ["srt"]}
    });
    let fx = SignedScriptFixture::install("demo.srt", "0.0.1", manifest, srt_script);
    let srt =
        b"1\n00:00:01,000 --> 00:00:02,000\nHello\n\n2\n00:00:03,000 --> 00:00:04,000\nWorld\n";
    let scope = Scope::normal(1, 10, 1, 0);
    let item = ResourceId {
        profile: 1,
        account: 0,
        source: 3,
        object: 4,
        revision: 5,
        representation: 0,
    };
    let dir = Directory::new(scope, [item]).unwrap();
    let mut runner = Runner::default();

    // 1. Structured script viewer path (`submit_script_viewer` -> `ViewerOutput`).
    let input = dir.open(item, srt.len() as u64, later()).unwrap();
    let offer: Offer = input.offers(&fx.index).remove(0);
    let mut session = Session::enabled(fx.owner.clone(), scope);
    session
        .grant(&fx.index, Requester::User, offer.access(), later())
        .unwrap();
    let binding = session.bind(&fx.index, offer.access()).unwrap();
    let reads = Arc::new(AtomicUsize::new(0));
    let reads_clone = reads.clone();
    let pending = runner
        .submit_script_viewer(
            &fx.index,
            &mut session,
            fx.installation(),
            ViewerRequest {
                offer: &offer,
                input: &input,
                binding: &binding,
                extension: Some("srt".into()),
                locator: None,
                read: move |offset, len| {
                    reads_clone.fetch_add(1, Ordering::SeqCst);
                    Ok(srt[offset as usize..offset as usize + len].to_vec())
                },
            },
            Limits::default(),
        )
        .unwrap();
    // Single-use viewer grant cannot be replayed.
    assert!(
        runner
            .submit_script_viewer(
                &fx.index,
                &mut session,
                fx.installation(),
                ViewerRequest {
                    offer: &offer,
                    input: &input,
                    binding: &binding,
                    extension: Some("srt".into()),
                    locator: None,
                    read: |_, _| panic!("replay must never read"),
                },
                Limits::default(),
            )
            .is_err()
    );
    let ready = pending.recv_blocking().unwrap();
    // Viewer receipts cannot bypass finish_viewer via generic finish().
    let input_ref: &Input = &input;
    let res = ready
        .finish_viewer(&fx.index, &mut session, &fx.selected, &offer, input_ref)
        .unwrap();
    assert_eq!(reads.load(Ordering::SeqCst), 1);
    assert_eq!(res.output.blocks.len(), 2);
    assert!(res.output.blocks[0].text.contains("Hello"));
    assert!(res.output.blocks[1].text.contains("World"));

    // 2. Unified `Runner::submit_viewer` -> `Ready::finish_viewer` path (used by desktop viewer picker).
    let input2 = dir.open(item, srt.len() as u64, later()).unwrap();
    let offer2 = input2.offers(&fx.index).remove(0);
    let mut sess2 = Session::enabled(fx.owner.clone(), scope);
    sess2
        .grant(&fx.index, Requester::User, offer2.access(), later())
        .unwrap();
    let bind2 = sess2.bind(&fx.index, offer2.access()).unwrap();
    let pending2 = runner
        .submit_viewer(
            &fx.index,
            &mut sess2,
            fx.installation(),
            ViewerRequest {
                offer: &offer2,
                input: &input2,
                binding: &bind2,
                extension: Some("srt".into()),
                locator: None,
                read: move |offset, len| Ok(srt[offset as usize..offset as usize + len].to_vec()),
            },
        )
        .unwrap();
    let ready2 = futures_lite_block_on(pending2.recv()).unwrap();
    let display = ready2
        .finish_viewer(&fx.index, &mut sess2, &fx.selected, &offer2, &input2)
        .unwrap();
    assert!(matches!(
        display,
        ViewerResult::Display { ref text, .. } if text.contains("Hello") && text.contains("World")
    ));

    runner.shutdown().unwrap();
}

#[test]
fn hostile_signed_scripts_trap_cleanly_without_crashing_or_wedging_lane() {
    let scope = Scope::normal(1, 10, 1, 1);
    let healthy_scope = Scope::normal(1, 20, 1, 1);
    let healthy = SignedScriptFixture::install(
        "demo.healthy",
        "0.0.1",
        json!({
            "id": "demo.healthy",
            "name": "Healthy",
            "version": "0.0.1",
            "api_version": "0.0.10",
            "protocol": 2,
            "abi": 2,
            "entry": "plugin.js",
            "permissions": ["notifications"],
            "commands": [{"id": "demo.ok", "title": "OK"}]
        }),
        "export function run(iris) { iris.ui.toast('still alive'); }",
    );

    struct HostileCase {
        id: &'static str,
        src: &'static str,
        limits: Limits,
        check_err: fn(&ScriptRuntimeError) -> bool,
    }
    let cases = [
        HostileCase {
            id: "demo.inf",
            src: "export function run(iris) { try { while (true) {} } catch (e) {} iris.ui.toast('escaped'); }",
            limits: Limits {
                max_steps: 2_000,
                ..Limits::default()
            },
            check_err: |e| {
                matches!(
                    e,
                    ScriptRuntimeError::Script(ScriptError::StepLimitExceeded { .. })
                )
            },
        },
        HostileCase {
            id: "demo.topinf",
            src: "while (true) {}\nexport function run() {}",
            limits: Limits {
                max_steps: 2_000,
                ..Limits::default()
            },
            check_err: |e| {
                matches!(
                    e,
                    ScriptRuntimeError::Script(ScriptError::StepLimitExceeded { .. })
                )
            },
        },
        HostileCase {
            id: "demo.recurse",
            src: "function r(n) { return r(n + 1); }\nexport function run() { return r(0); }",
            limits: Limits {
                max_call_depth: 16,
                ..Limits::default()
            },
            check_err: |e| {
                matches!(
                    e,
                    ScriptRuntimeError::Script(ScriptError::CallDepthExceeded { .. })
                )
            },
        },
        HostileCase {
            id: "demo.oomstr",
            src: r#"export function run() { return "a".repeat(1000000); }"#,
            limits: Limits {
                max_string_bytes: 1024,
                ..Limits::default()
            },
            check_err: |e| {
                matches!(
                    e,
                    ScriptRuntimeError::Script(ScriptError::StringLimitExceeded { .. })
                )
            },
        },
        HostileCase {
            id: "demo.oomheap",
            src: r#"export function run() { const xs = []; const b = "x".repeat(512); for (let i = 0; i < 64; i++) xs.push(b + i); }"#,
            limits: Limits {
                max_heap_bytes: 16 * 1024,
                max_string_bytes: 1024,
                ..Limits::default()
            },
            check_err: |e| {
                matches!(
                    e,
                    ScriptRuntimeError::Script(ScriptError::HeapLimitExceeded { .. })
                )
            },
        },
        HostileCase {
            id: "demo.proto",
            src: r#"export function run() { try { const k = "__pro" + "to__"; return ({})[k]; } catch (e) { return "escaped"; } }"#,
            limits: Limits::default(),
            check_err: |e| {
                matches!(
                    e,
                    ScriptRuntimeError::Script(ScriptError::ForbiddenProperty { .. })
                )
            },
        },
    ];

    let mut runner = Runner::default();
    let (mut ok_sess, ok_grants) = healthy.grant_caps(healthy_scope, &[Capability::Notifications]);

    for HostileCase {
        id,
        src,
        limits,
        check_err,
    } in cases
    {
        let fx = SignedScriptFixture::install(
            id,
            "0.0.1",
            json!({
                "id": id,
                "name": id,
                "version": "0.0.1",
                "api_version": "0.0.10",
                "protocol": 2,
                "abi": 2,
                "entry": "plugin.js",
                "permissions": ["notifications"],
                "commands": [{"id": "demo.bad", "title": "Bad"}]
            }),
            src,
        );
        let (mut sess, grants) = fx.grant_caps(scope, &[Capability::Notifications]);
        let err = runner
            .submit_script_command(
                &fx.index,
                &mut sess,
                fx.installation(),
                ScriptCommandRequest {
                    owner: &fx.owner,
                    command_id: "demo.bad",
                    entry: Some(EntryExport::Run),
                    scope,
                    primary: (grants[0].0, &grants[0].1),
                    extra_grants: &[],
                    deadline: later(),
                    limits,
                },
            )
            .unwrap()
            .recv_blocking()
            .err()
            .unwrap();
        assert!(check_err(&err), "case `{id}` got unexpected error: {err:?}");
        assert!(
            err.is_sandbox_trap(),
            "case `{id}` must be flagged as sandbox trap"
        );

        // Healthy plugin on the same Runner keeps running cleanly without wedging!
        let ok_effects = runner
            .submit_script_command(
                &healthy.index,
                &mut ok_sess,
                healthy.installation(),
                ScriptCommandRequest {
                    owner: &healthy.owner,
                    command_id: "demo.ok",
                    entry: Some(EntryExport::Run),
                    scope: healthy_scope,
                    primary: (ok_grants[0].0, &ok_grants[0].1),
                    extra_grants: &[],
                    deadline: later(),
                    limits: Limits::default(),
                },
            )
            .unwrap()
            .recv_blocking()
            .unwrap()
            .finish(
                &healthy.index,
                &mut ok_sess,
                &healthy.selected,
                healthy_scope,
            )
            .unwrap();
        assert_eq!(ok_effects.toasts, vec!["still alive"]);
    }

    // Also verify immediate cancellation of a long loop via window close / session disable.
    let slow = SignedScriptFixture::install(
        "demo.slow",
        "0.0.1",
        json!({
            "id": "demo.slow",
            "name": "Slow",
            "version": "0.0.1",
            "api_version": "0.0.10",
            "protocol": 2,
            "abi": 2,
            "entry": "plugin.js",
            "permissions": ["notifications"],
            "commands": [{"id": "demo.slow", "title": "Slow"}]
        }),
        "export function run() { while (true) {} }",
    );
    let (mut slow_sess, slow_grants) = slow.grant_caps(scope, &[Capability::Notifications]);
    let pending_slow = runner
        .submit_script_command(
            &slow.index,
            &mut slow_sess,
            slow.installation(),
            ScriptCommandRequest {
                owner: &slow.owner,
                command_id: "demo.slow",
                entry: Some(EntryExport::Run),
                scope,
                primary: (slow_grants[0].0, &slow_grants[0].1),
                extra_grants: &[],
                deadline: later(),
                limits: Limits {
                    max_steps: u64::MAX,
                    timeout: Duration::from_secs(10),
                    ..Limits::default()
                },
            },
        )
        .unwrap();
    // Immediately cancel via session.disable() + close_window -> returns promptly!
    runner.close_window(10);
    slow_sess.disable();
    let slow_err = pending_slow.recv_blocking().err().unwrap();
    assert!(slow_err.is_rejected_late(), "got {slow_err:?}");

    // Ensure unknown CallbackId on a live panel does not crash or poison the lane.
    let panel_fx = SignedScriptFixture::install(
        "demo.cbcheck",
        "0.0.1",
        json!({
            "id": "demo.cbcheck",
            "name": "CB",
            "version": "0.0.1",
            "api_version": "0.0.10",
            "protocol": 2,
            "abi": 2,
            "entry": "plugin.js",
            "permissions": ["ui_sidebar"],
        }),
        r#"export function panel(ui) { return createElement(ui.Button, { id: "ok", label: "OK", onClick: () => {} }); }"#,
    );
    let cb_scope = Scope::normal(1, 30, 1, 1);
    let (mut cb_sess, cb_grants) = panel_fx.grant_caps(cb_scope, &[Capability::UiSidebar]);
    let rendered = runner
        .submit_script_panel(
            &panel_fx.index,
            &mut cb_sess,
            panel_fx.installation(),
            ScriptPanelRequest {
                owner: &panel_fx.owner,
                panel_id: "main",
                scope: cb_scope,
                primary: (cb_grants[0].0, &cb_grants[0].1),
                extra_grants: &[],
                deadline: later(),
                limits: Limits::default(),
            },
        )
        .unwrap()
        .recv_blocking()
        .unwrap()
        .finish(&panel_fx.index, &mut cb_sess, &panel_fx.selected, cb_scope)
        .unwrap();
    let bogus = runner
        .submit_script_callback(
            &panel_fx.index,
            &mut cb_sess,
            panel_fx.installation(),
            ScriptCallbackRequest {
                owner: &panel_fx.owner,
                token: &rendered.session_token,
                callback_id: CallbackId(99999),
                scope: cb_scope,
                primary: (cb_grants[0].0, &cb_grants[0].1),
                extra_grants: &[],
                deadline: later(),
                limits: Limits::default(),
            },
        )
        .unwrap()
        .recv_blocking()
        .err()
        .unwrap();
    assert_eq!(
        bogus,
        ScriptRuntimeError::Script(ScriptError::UnknownCallback {
            id: CallbackId(99999)
        })
    );

    runner.shutdown().unwrap();
}

fn futures_lite_block_on<F: std::future::Future>(future: F) -> F::Output {
    use std::{
        pin::pin,
        task::{Context, Poll, Waker},
    };
    let mut future = pin!(future);
    let mut cx = Context::from_waker(Waker::noop());
    let start = Instant::now();
    loop {
        match future.as_mut().poll(&mut cx) {
            Poll::Ready(output) => return output,
            Poll::Pending => {
                assert!(
                    start.elapsed() < Duration::from_secs(10),
                    "future timed out"
                );
                std::thread::park_timeout(Duration::from_millis(1));
            }
        }
    }
}

#[test]
#[ignore = "perf benchmark: run with --ignored --nocapture"]
fn perf_bench_plugin_host() {
    // 1. ManifestIndex lookup + Session::holds/begin/execute + Invocation::begin hot path
    let mut index = ManifestIndex::default();
    let mut regs = Vec::new();
    for i in 0..100 {
        let m = json!({
            "id": format!("bench.Plugin{i}"),
            "name": format!("Bench Plugin {i}"),
            "version": "0.0.1",
            "api_version": "0.0.10",
            "protocol": 2,
            "abi": 2,
            "entry": "plugin.js",
            "permissions": ["notifications", "read_state", "annotations", "ui_sidebar"],
            "commands": [
                {"id": "bench.run", "title": "Run"},
                {"id": "bench.alt", "title": "Alt"}
            ]
        });
        regs.push(index.register(m.to_string().as_bytes()).unwrap());
    }
    let scope = Scope::normal(1, 10, 1, 100);
    let mut session = Session::enabled(regs[50].clone(), scope);
    let acc = Access::local(Capability::Notifications, Requester::User, 1, 1);
    session
        .grant(&index, Requester::User, acc, later())
        .unwrap();
    let binding = session.bind(&index, acc).unwrap();

    let t0 = Instant::now();
    for _ in 0..10_000 {
        let c = index
            .resolve(&regs[50], &session, HostSupport::default())
            .unwrap();
        assert!(c.command("bench.run").is_ok());
        assert!(session.holds(&index, acc, &binding));
        let call = session
            .begin(&index, &binding, scope, acc, later())
            .unwrap();
        session.execute(&index, &call, scope, acc, || ()).unwrap();
    }
    let index_session_ms = t0.elapsed().as_secs_f64() * 1000.0;

    // 2. Runtime::command (includes Manifest fingerprint + Session::begin + finish)
    let wasm_manifest = json!({
        "id": "bench.wasm",
        "name": "Bench Wasm",
        "version": "0.0.1",
        "api_version": "0.0.10",
        "protocol": 2,
        "abi": 2,
        "entry": "plugin.wasm",
        "permissions": ["notifications", "read_state", "annotations"],
        "commands": [{"id": "bench.cmd", "title": "Cmd"}]
    });
    let wasm_reg = index
        .register(wasm_manifest.to_string().as_bytes())
        .unwrap();
    let mut rt = Runtime::enabled(wasm_reg, scope);
    let rt_bind = rt.grant(&index, Requester::User, acc, later()).unwrap();
    let t1 = Instant::now();
    for _ in 0..2_000 {
        let inv = rt
            .command(&index, "bench.cmd", &rt_bind, scope, acc, later())
            .unwrap();
        let comp = inv
            .exchange(|_, _| Ok(br#"{"ok":[{"command":"show_toast","message":"ok"}]}"#.to_vec()));
        rt.finish(&index, comp, scope, acc, |cmds| cmds.len())
            .unwrap();
    }
    let runtime_cmd_ms = t1.elapsed().as_secs_f64() * 1000.0;

    // 3. inspect_archive on script ZIP x 200
    let manifest_bytes = json!({
        "id": "bench.script",
        "name": "Bench Script",
        "version": "0.0.1",
        "api_version": "0.0.10",
        "protocol": 2,
        "abi": 2,
        "entry": "plugin.js",
        "permissions": ["notifications", "read_state"],
        "commands": [{"id": "bench.run", "title": "Run"}]
    })
    .to_string()
    .into_bytes();
    let script_bytes = br#"
export function run(iris) {
  const n = iris.state.media.update("clicks", 0, (v) => v + 1);
  iris.ui.toast(`count ${n}`);
}
"#;
    let archive = build_zip(&[
        ("plugin.json", &manifest_bytes),
        ("plugin.js", script_bytes),
    ]);
    let t2 = Instant::now();
    for _ in 0..200 {
        let m = inspect_archive(&archive).unwrap();
        std::hint::black_box(m);
    }
    let inspect_ms = t2.elapsed().as_secs_f64() * 1000.0;

    // 4. End-to-end Runner script panel + callback throughput (50 renders + 50 callbacks)
    let fx = SignedScriptFixture::install(
        "bench.live",
        "0.0.1",
        json!({
            "id": "bench.live",
            "name": "Bench Live",
            "version": "0.0.1",
            "api_version": "0.0.10",
            "protocol": 2,
            "abi": 2,
            "entry": "plugin.js",
            "permissions": ["ui_sidebar", "read_state", "notifications"],
            "commands": [{"id": "bench.run", "title": "Run"}]
        }),
        r#"
export function panel(ui, iris) {
  const c = iris.state.media.get("c", 0);
  const big = iris.state.media.get("pad", "x".repeat(400));
  return createElement(ui.Button, {
    id: "go",
    label: `Go ${c} (${big.length})`,
    onClick: () => {
      iris.state.media.set("pad", big);
      iris.state.media.update("c", 0, (v) => v + 1);
    },
  });
}
"#,
    );
    let mut runner = Runner::default();
    let (mut sess, grants) = fx.grant_caps(
        scope,
        &[
            Capability::UiSidebar,
            Capability::ReadState,
            Capability::Notifications,
        ],
    );
    let t3 = Instant::now();
    for _ in 0..50 {
        let render = runner
            .submit_script_panel(
                &fx.index,
                &mut sess,
                fx.installation(),
                ScriptPanelRequest {
                    owner: &fx.owner,
                    panel_id: "main",
                    scope,
                    primary: (grants[0].0, &grants[0].1),
                    extra_grants: &grants[1..],
                    deadline: later(),
                    limits: Limits::default(),
                },
            )
            .unwrap()
            .recv_blocking()
            .unwrap()
            .finish(&fx.index, &mut sess, &fx.selected, scope)
            .unwrap();
        let ControlAction::Callback(cb) = render.output.controls[0].action else {
            panic!("expected callback");
        };
        runner
            .submit_script_callback(
                &fx.index,
                &mut sess,
                fx.installation(),
                ScriptCallbackRequest {
                    owner: &fx.owner,
                    token: &render.session_token,
                    callback_id: cb,
                    scope,
                    primary: (grants[0].0, &grants[0].1),
                    extra_grants: &grants[1..],
                    deadline: later(),
                    limits: Limits::default(),
                },
            )
            .unwrap()
            .recv_blocking()
            .unwrap()
            .finish(&fx.index, &mut sess, &fx.selected, scope)
            .unwrap();
    }
    let runner_script_ms = t3.elapsed().as_secs_f64() * 1000.0;
    runner.shutdown().unwrap();

    eprintln!(
        "BENCH iris-plugin-host: index_session_x10k={index_session_ms:.2}ms runtime_cmd_x2k={runtime_cmd_ms:.2}ms inspect_zip_x200={inspect_ms:.2}ms runner_script_x50={runner_script_ms:.2}ms"
    );
}

#[test]
fn script_viewer_read_text_rewinds_split_multibyte_utf8_chunks() {
    let manifest = json!({
        "id": "demo.utf8-viewer",
        "name": "UTF-8 Chunk Viewer",
        "version": "0.0.1",
        "api_version": "0.0.10",
        "protocol": 2,
        "abi": 2,
        "entry": "plugin.js",
        "permissions": ["read_selected_resource"],
        "viewer": {"experiment": 1, "extensions": ["txt"]}
    });
    let script = r#"
export async function open(view) {
  let out = "";
  let chunks = 0;
  while (true) {
    const part = await view.resource.readText({ maxBytes: 4 });
    if (!part) break;
    out += part;
    chunks += 1;
  }
  return { title: `Chunks:${chunks}`, body: out };
}
"#;
    let fx = SignedScriptFixture::install("demo.utf8-viewer", "0.0.1", manifest, script);
    let payload = "你好世界🌍🎉abc".as_bytes().to_vec();
    let scope = Scope::normal(1, 20, 2, 0);
    let item = ResourceId {
        profile: 1,
        account: 0,
        source: 3,
        object: 900,
        revision: 1,
        representation: 0,
    };
    let dir = Directory::new(scope, [item]).unwrap();
    let input = dir.open(item, payload.len() as u64, later()).unwrap();
    let offer: Offer = input.offers(&fx.index).remove(0);
    let mut sess = Session::enabled(fx.owner.clone(), scope);
    sess.grant(&fx.index, Requester::User, offer.access(), later())
        .unwrap();
    let binding = sess.bind(&fx.index, offer.access()).unwrap();
    let mut runner = Runner::default();
    let data = payload.clone();
    let res = runner
        .submit_script_viewer(
            &fx.index,
            &mut sess,
            fx.installation(),
            ViewerRequest {
                offer: &offer,
                input: &input,
                binding: &binding,
                extension: Some("txt".to_owned()),
                locator: Some("utf8.txt".to_owned()),
                read: move |offset, len| {
                    let start = offset as usize;
                    let end = start + len;
                    Ok(data[start..end].to_vec())
                },
            },
            Limits::default(),
        )
        .unwrap()
        .recv_blocking()
        .unwrap()
        .finish_viewer(&fx.index, &mut sess, &fx.selected, &offer, &input)
        .unwrap();
    assert_eq!(res.output.blocks.len(), 1);
    assert_eq!(
        res.output.blocks[0].text,
        std::str::from_utf8(&payload).unwrap()
    );
    assert!(res.output.title.as_deref().unwrap().starts_with("Chunks:"));
    runner.shutdown().unwrap();
}

#[test]
fn script_output_validation_rejects_bidi_control_fields_and_viewer_finish_misuse() {
    let scope = Scope::normal(1, 30, 3, 1);
    let panel_manifest = json!({
        "id": "demo.bidi.panel",
        "name": "Bidi Panel",
        "version": "0.0.1",
        "api_version": "0.0.10",
        "protocol": 2,
        "abi": 2,
        "entry": "plugin.js",
        "permissions": ["ui_sidebar"],
        "commands": [{"id": "demo.run", "title": "Run"}]
    });
    // 1. Reject bidi/control characters in role, command, and layout slot.
    for (idx, bad_script) in [
        r#"export function panel() { return { controls: [{ id: "b1", label: "Ok", role: "btn\u202E" }] }; }"#,
        r#"export function panel() { return { controls: [{ id: "b1", label: "Ok", command: "cmd\u0000" }] }; }"#,
        r#"export function panel() { return { layout: ["slot\n1"], controls: [] }; }"#,
    ]
    .into_iter()
    .enumerate()
    {
        let id = format!("demo.bidi.panel{idx}");
        let mut m = panel_manifest.clone();
        m["id"] = json!(id);
        let fx = SignedScriptFixture::install(&id, "0.0.1", m, bad_script);
        let (mut sess, grants) = fx.grant_caps(scope, &[Capability::UiSidebar]);
        let mut runner = Runner::default();
        let err = runner
            .submit_script_panel(
                &fx.index,
                &mut sess,
                fx.installation(),
                ScriptPanelRequest {
                    owner: &fx.owner,
                    panel_id: "main",
                    scope,
                    primary: (grants[0].0, &grants[0].1),
                    extra_grants: &[],
                    deadline: later(),
                    limits: Limits::default(),
                },
            )
            .unwrap()
            .recv_blocking()
            .err()
            .unwrap();
        assert_eq!(err.error_code(), ErrorCode::InvalidArgument, "case {idx}: {err:?}");
        runner.shutdown().unwrap();
    }

    // 2. Viewer rejects bidi/NUL in block.kind and block.text, AND finish() on viewer receipt
    //    returns Denied while releasing the pending session call.
    let viewer_manifest = json!({
        "id": "demo.bidi.viewer",
        "name": "Bidi Viewer",
        "version": "0.0.1",
        "api_version": "0.0.10",
        "protocol": 2,
        "abi": 2,
        "entry": "plugin.js",
        "permissions": ["read_selected_resource"],
        "viewer": {"experiment": 1, "extensions": ["txt"]}
    });
    for (idx, bad_viewer) in [
        r#"export async function open(v) { await v.resource.readText(); return { blocks: [{ kind: "bad\u202E", text: "ok" }] }; }"#,
        r#"export async function open(v) { await v.resource.readText(); return { blocks: [{ kind: "text", text: "spoof\u202Etxt" }] }; }"#,
        r#"export async function open(v) { await v.resource.readText(); return { blocks: [{ kind: "text", text: "nul\u0000byte" }] }; }"#,
    ]
    .into_iter()
    .enumerate()
    {
        let id = format!("demo.bidi.viewer{idx}");
        let mut m = viewer_manifest.clone();
        m["id"] = json!(id);
        let fx = SignedScriptFixture::install(&id, "0.0.1", m, bad_viewer);
        let item = ResourceId {
            profile: 1,
            account: 0,
            source: 3,
            object: 901 + idx as u64,
            revision: 1,
            representation: 0,
        };
        let dir = Directory::new(scope, [item]).unwrap();
        let input = dir.open(item, 4, later()).unwrap();
        let offer = input.offers(&fx.index).remove(0);
        let mut sess = Session::enabled(fx.owner.clone(), scope);
        sess.grant(&fx.index, Requester::User, offer.access(), later())
            .unwrap();
        let binding = sess.bind(&fx.index, offer.access()).unwrap();
        let mut runner = Runner::default();
        let err = runner
            .submit_script_viewer(
                &fx.index,
                &mut sess,
                fx.installation(),
                ViewerRequest {
                    offer: &offer,
                    input: &input,
                    binding: &binding,
                    extension: Some("txt".to_owned()),
                    locator: Some("a.txt".to_owned()),
                    read: move |_, _| Ok(b"abcd".to_vec()),
                },
                Limits::default(),
            )
            .unwrap()
            .recv_blocking()
            .err()
            .unwrap();
        assert_eq!(err.error_code(), ErrorCode::InvalidArgument, "viewer case {idx}: {err:?}");
        runner.shutdown().unwrap();
    }

    // 3. Calling finish() instead of finish_viewer() returns Denied and cancels the call token.
    let ok_viewer = r#"export async function open(v) { const t = await v.resource.readText(); return { title: "Ok", body: t }; }"#;
    let fx_ok =
        SignedScriptFixture::install("demo.bidi.viewer", "0.0.1", viewer_manifest, ok_viewer);
    let item = ResourceId {
        profile: 1,
        account: 0,
        source: 3,
        object: 950,
        revision: 1,
        representation: 0,
    };
    let dir = Directory::new(scope, [item]).unwrap();
    let input = dir.open(item, 4, later()).unwrap();
    let offer = input.offers(&fx_ok.index).remove(0);
    let mut sess = Session::enabled(fx_ok.owner.clone(), scope);
    sess.grant(&fx_ok.index, Requester::User, offer.access(), later())
        .unwrap();
    let binding = sess.bind(&fx_ok.index, offer.access()).unwrap();
    let mut runner = Runner::default();
    let pending = runner
        .submit_script_viewer(
            &fx_ok.index,
            &mut sess,
            fx_ok.installation(),
            ViewerRequest {
                offer: &offer,
                input: &input,
                binding: &binding,
                extension: Some("txt".to_owned()),
                locator: Some("a.txt".to_owned()),
                read: move |_, _| Ok(b"abcd".to_vec()),
            },
            Limits::default(),
        )
        .unwrap();
    let cancel_token = pending.cancel_token();
    let ready = pending.recv_blocking().unwrap();
    assert_eq!(
        ready
            .finish(&fx_ok.index, &mut sess, &fx_ok.selected, scope)
            .err(),
        Some(ScriptRuntimeError::Host(ErrorCode::Denied))
    );
    assert!(cancel_token.is_cancelled());
    runner.shutdown().unwrap();
}
