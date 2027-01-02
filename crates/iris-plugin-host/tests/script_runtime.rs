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
        ScriptPending, ViewerRequest, declares_script_command, declares_script_panel,
    },
    runtime::Runtime,
    script::{
        CallbackId, ControlAction, EntryExport, Limits, MediaStateKey, ScriptEffects, ScriptError,
        ScriptPanelRender, ScriptRuntimeError, ScriptSessionToken, ScriptViewerResult,
    },
    session::Session,
};
use ring::{
    digest::{SHA256, digest},
    rand::{SecureRandom, SystemRandom},
    signature::{Ed25519KeyPair, KeyPair},
};
use serde_json::{Value, json};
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

fn base_script_manifest(id: &str, name: &str, perms: &[&str]) -> Value {
    json!({
        "id": id,
        "name": name,
        "version": "0.0.1",
        "api_version": "0.0.10",
        "protocol": 2,
        "abi": 2,
        "entry": "plugin.js",
        "permissions": perms,
    })
}

fn cmd_script_manifest(id: &str, name: &str, perms: &[&str], commands: &[(&str, &str)]) -> Value {
    let mut m = base_script_manifest(id, name, perms);
    m["commands"] = json!(
        commands
            .iter()
            .map(|(cid, title)| json!({"id": cid, "title": title}))
            .collect::<Vec<_>>()
    );
    m
}

fn viewer_script_manifest(id: &str, name: &str, ext: &str) -> Value {
    let mut m = base_script_manifest(id, name, &["read_selected_resource"]);
    m["viewer"] = json!({"experiment": 1, "extensions": [ext]});
    m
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
    fn install(id: &str, version: &str, manifest: Value, script: &str) -> Self {
        let mut nonce = [0u8; 16];
        SystemRandom::new().fill(&mut nonce).unwrap();
        let root = std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(format!("iris-script-host-{}", hex_encode(&nonce)));
        for sub in ["", "store", "release"] {
            fs::create_dir(if sub.is_empty() {
                root.clone()
            } else {
                root.join(sub)
            })
            .unwrap();
        }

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
        fs::write(release_dir.join("SHA256SUMS"), &sums).unwrap();
        fs::write(release_dir.join("SHA256SUMS.sig"), key.sign(&sums).as_ref()).unwrap();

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
        let installed = store
            .install(store.review(&archive_path, &trust).unwrap(), &trust)
            .unwrap();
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
        let grants = caps
            .iter()
            .enumerate()
            .map(|(i, &cap)| {
                let access = Access::local(cap, Requester::User, (i + 1) as u64, 1);
                session
                    .grant(&self.index, Requester::User, access, later())
                    .unwrap();
                let binding = session.bind(&self.index, access).unwrap();
                (access, binding)
            })
            .collect();
        (session, grants)
    }

    #[allow(clippy::too_many_arguments)]
    fn submit_cmd(
        &self,
        runner: &mut Runner,
        session: &mut Session,
        command_id: &str,
        entry: Option<EntryExport>,
        scope: Scope,
        primary: (Access, &Binding),
        extra_grants: &[(Access, Binding)],
        limits: Limits,
    ) -> Result<ScriptPending<ScriptEffects>, ScriptRuntimeError> {
        runner.submit_script_command(
            &self.index,
            session,
            self.installation(),
            ScriptCommandRequest {
                owner: &self.owner,
                command_id,
                entry,
                scope,
                primary,
                extra_grants,
                deadline: Instant::now() + limits.timeout.max(Duration::from_secs(60)),
                limits,
            },
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn exec_cmd(
        &self,
        runner: &mut Runner,
        session: &mut Session,
        command_id: &str,
        entry: Option<EntryExport>,
        scope: Scope,
        primary: (Access, &Binding),
        extra_grants: &[(Access, Binding)],
        limits: Limits,
    ) -> Result<ScriptEffects, ScriptRuntimeError> {
        self.submit_cmd(
            runner,
            session,
            command_id,
            entry,
            scope,
            primary,
            extra_grants,
            limits,
        )?
        .recv_blocking()?
        .finish(&self.index, session, &self.selected, scope)
    }

    fn submit_panel(
        &self,
        runner: &mut Runner,
        session: &mut Session,
        panel_id: &str,
        scope: Scope,
        primary: (Access, &Binding),
        extra_grants: &[(Access, Binding)],
    ) -> Result<ScriptPending<ScriptPanelRender>, ScriptRuntimeError> {
        runner.submit_script_panel(
            &self.index,
            session,
            self.installation(),
            ScriptPanelRequest {
                owner: &self.owner,
                panel_id,
                scope,
                primary,
                extra_grants,
                deadline: later(),
                limits: Limits::default(),
            },
        )
    }

    fn exec_panel(
        &self,
        runner: &mut Runner,
        session: &mut Session,
        panel_id: &str,
        scope: Scope,
        primary: (Access, &Binding),
        extra_grants: &[(Access, Binding)],
    ) -> Result<ScriptPanelRender, ScriptRuntimeError> {
        self.submit_panel(runner, session, panel_id, scope, primary, extra_grants)?
            .recv_blocking()?
            .finish(&self.index, session, &self.selected, scope)
    }

    #[allow(clippy::too_many_arguments)]
    fn submit_cb(
        &self,
        runner: &mut Runner,
        session: &mut Session,
        token: &ScriptSessionToken,
        callback_id: CallbackId,
        scope: Scope,
        primary: (Access, &Binding),
        extra_grants: &[(Access, Binding)],
    ) -> Result<ScriptPending<ScriptEffects>, ScriptRuntimeError> {
        runner.submit_script_callback(
            &self.index,
            session,
            self.installation(),
            ScriptCallbackRequest {
                owner: &self.owner,
                token,
                callback_id,
                scope,
                primary,
                extra_grants,
                deadline: later(),
                limits: Limits::default(),
            },
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn exec_cb(
        &self,
        runner: &mut Runner,
        session: &mut Session,
        token: &ScriptSessionToken,
        callback_id: CallbackId,
        scope: Scope,
        primary: (Access, &Binding),
        extra_grants: &[(Access, Binding)],
    ) -> Result<ScriptEffects, ScriptRuntimeError> {
        self.submit_cb(
            runner,
            session,
            token,
            callback_id,
            scope,
            primary,
            extra_grants,
        )?
        .recv_blocking()?
        .finish(&self.index, session, &self.selected, scope)
    }

    fn prepare_viewer(
        &self,
        scope: Scope,
        object: u64,
        size: u64,
    ) -> (Directory, Input, Offer, Session, Binding) {
        let item = ResourceId {
            profile: 1,
            account: 0,
            source: 3,
            object,
            revision: 1,
            representation: 0,
        };
        let dir = Directory::new(scope, [item]).unwrap();
        let input = dir.open(item, size, later()).unwrap();
        let offer = input.offers(&self.index).remove(0);
        let mut sess = Session::enabled(self.owner.clone(), scope);
        sess.grant(&self.index, Requester::User, offer.access(), later())
            .unwrap();
        let binding = sess.bind(&self.index, offer.access()).unwrap();
        (dir, input, offer, sess, binding)
    }

    fn exec_viewer<F>(
        &self,
        runner: &mut Runner,
        scope: Scope,
        (object, size): (u64, u64),
        ext: &str,
        locator: Option<&str>,
        read: F,
    ) -> Result<ScriptViewerResult, ScriptRuntimeError>
    where
        F: FnMut(u64, usize) -> Result<Vec<u8>, iris_core::resource::ReadError> + Send + 'static,
    {
        let (_dir, input, offer, mut sess, binding) = self.prepare_viewer(scope, object, size);
        runner
            .submit_script_viewer(
                &self.index,
                &mut sess,
                self.installation(),
                ViewerRequest {
                    offer: &offer,
                    input: &input,
                    binding: &binding,
                    extension: Some(ext.to_owned()),
                    locator: locator.map(str::to_owned),
                    read,
                },
                Limits::default(),
            )?
            .recv_blocking()?
            .finish_viewer(&self.index, &mut sess, &self.selected, &offer, &input)
    }
}

impl Drop for SignedScriptFixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn viewer_contract_checks_both_directions_before_accepting_a_script_archive() {
    let viewer = viewer_script_manifest("demo.reader", "Reader", "txt");
    let command = cmd_script_manifest(
        "demo.command",
        "Command",
        &["notifications"],
        &[("go", "Go")],
    );
    let open = "export function open(view) { return view.resource.readText(); }";
    let run = "export function run(ctx) { return 'ordinary'; }";
    let inspect = |wire: &Value, source: &str| {
        inspect_archive(&build_zip(&[
            ("plugin.json", wire.to_string().as_bytes()),
            ("plugin.js", source.as_bytes()),
        ]))
    };
    assert!(inspect(&viewer, open).is_ok());
    assert!(inspect(&command, run).is_ok());
    let mut combined = viewer.clone();
    combined["commands"] = command["commands"].clone();
    let both = format!("{open}\n{run}");
    assert!(inspect(&combined, &both).is_ok());
    assert_eq!(inspect(&viewer, run).err(), Some(InstallError::Archive));
    assert_eq!(inspect(&command, &both).err(), Some(InstallError::Archive));
}

#[test]
fn unified_manifest_and_archive_validation_enforces_xor_utf8_size_and_static_checks() {
    let valid_manifest = cmd_script_manifest(
        "demo.script",
        "Script Demo",
        &["notifications", "read_state"],
        &[("demo.run", "Run demo")],
    );
    let parsed = parse_manifest(valid_manifest.to_string().as_bytes()).unwrap();
    assert_eq!(
        PackageEntry::from_manifest(&parsed),
        Ok(PackageEntry::Script)
    );
    assert!(declares_script_command(&parsed, "demo.run"));
    assert!(!declares_script_command(&parsed, "other"));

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
    let valid_bytes = valid_manifest.to_string().into_bytes();

    assert_eq!(
        inspect_archive(&build_zip(&[
            ("plugin.json", &valid_bytes),
            ("plugin.js", good_js)
        ]))
        .unwrap()
        .id,
        "demo.script"
    );
    assert!(
        inspect_archive(&build_zip(&[
            ("plugin.json", &valid_bytes),
            ("plugin.js", b"while (true) {}\nexport function run() {}"),
        ]))
        .is_ok()
    );

    let wasm_bytes = json!({
        "id": "demo.wasm", "name": "Wasm Demo", "version": "0.0.1", "api_version": "0.0.10",
        "protocol": 2, "abi": 2, "entry": "plugin.wasm", "permissions": []
    })
    .to_string()
    .into_bytes();
    let decl_bytes = json!({
        "id": "demo.decl", "name": "Declarative", "version": "0.0.1", "api_version": "0.0.10",
        "protocol": 2, "abi": 2, "entry": null, "permissions": [], "preset": {"name": "Clean"}
    })
    .to_string()
    .into_bytes();

    for (label, archive) in [
        (
            "script with both",
            build_zip(&[
                ("plugin.json", &valid_bytes),
                ("plugin.js", good_js),
                ("plugin.wasm", wasm),
            ]),
        ),
        (
            "wasm with both",
            build_zip(&[
                ("plugin.json", &wasm_bytes),
                ("plugin.wasm", wasm),
                ("plugin.js", good_js),
            ]),
        ),
        (
            "script missing js",
            build_zip(&[("plugin.json", &valid_bytes), ("plugin.wasm", wasm)]),
        ),
        (
            "wasm spoofed with js",
            build_zip(&[("plugin.json", &wasm_bytes), ("plugin.wasm", good_js)]),
        ),
        (
            "script spoofed with wasm",
            build_zip(&[("plugin.json", &valid_bytes), ("plugin.js", wasm)]),
        ),
        (
            "invalid utf8 js",
            build_zip(&[
                ("plugin.json", &valid_bytes),
                ("plugin.js", &[0xff, 0xfe, 0xfd]),
            ]),
        ),
        (
            "declarative with js",
            build_zip(&[("plugin.json", &decl_bytes), ("plugin.js", good_js)]),
        ),
        (
            "syntax error",
            build_zip(&[
                ("plugin.json", &valid_bytes),
                ("plugin.js", b"export function run( { broken"),
            ]),
        ),
        (
            "no recognized export",
            build_zip(&[
                ("plugin.json", &valid_bytes),
                ("plugin.js", b"export const answer = 42;"),
            ]),
        ),
        (
            "forbidden fetch",
            build_zip(&[
                ("plugin.json", &valid_bytes),
                (
                    "plugin.js",
                    b"export function run() { return fetch('https://x'); }",
                ),
            ]),
        ),
        (
            "forbidden Deno",
            build_zip(&[
                ("plugin.json", &valid_bytes),
                (
                    "plugin.js",
                    b"export function run() { return Deno.readTextFile('/etc/passwd'); }",
                ),
            ]),
        ),
        (
            "static __proto__",
            build_zip(&[
                ("plugin.json", &valid_bytes),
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

    let huge_js = format!(
        "export function run() {{ return \"{}\"; }}",
        "a".repeat(Limits::default().max_source_bytes + 64)
    );
    assert_eq!(
        inspect_archive(&build_zip(&[
            ("plugin.json", &valid_bytes),
            ("plugin.js", huge_js.as_bytes())
        ]))
        .err(),
        Some(InstallError::Limit)
    );

    let mut src_manifest = base_script_manifest("demo.src", "Src", &["media_source"]);
    src_manifest["sources"] = json!([{"id": "s1", "name": "S1"}]);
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
    for sub in ["", "store", "release"] {
        fs::create_dir(if sub.is_empty() {
            root.clone()
        } else {
            root.join(sub)
        })
        .unwrap();
    }

    let manifest = cmd_script_manifest(
        "demo.signed",
        "Signed Demo",
        &["notifications"],
        &[("demo.ping", "Ping")],
    );
    let mbytes = manifest.to_string().into_bytes();
    let good = build_zip(&[
        ("plugin.json", &mbytes),
        (
            "plugin.js",
            b"export function run(iris) { iris.ui.toast('clean'); }",
        ),
    ]);
    let tampered = build_zip(&[
        ("plugin.json", &mbytes),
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

    let empty_trust = LocalTrust::default();
    assert_eq!(
        store.review(&archive_path, &empty_trust).err(),
        Some(InstallError::Untrusted)
    );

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

    fs::write(release_dir.join("SHA256SUMS.sig"), key.sign(&sums).as_ref()).unwrap();
    empty_trust.approve_local(approval, &release_dir).unwrap();
    fs::write(&archive_path, &tampered).unwrap();
    assert_eq!(
        store.review(&archive_path, &empty_trust).err(),
        Some(InstallError::Untrusted)
    );

    fs::write(&archive_path, &good).unwrap();
    let installed = store
        .install(
            store.review(&archive_path, &empty_trust).unwrap(),
            &empty_trust,
        )
        .unwrap();
    let mut index = ManifestIndex::default();
    let owner = index.register_installed(&installed).unwrap();
    let selected = store.selected("demo.signed").unwrap().unwrap();
    fs::write(
        root.join("store")
            .join(hex_encode(&selected.sha256()))
            .join("package.irisplugin"),
        &tampered,
    )
    .unwrap();

    let scope = Scope::normal(1, 10, 1, 1);
    let mut session = Session::enabled(owner.clone(), scope);
    let access = Access::local(Capability::Notifications, Requester::User, 1, 1);
    session
        .grant(&index, Requester::User, access, later())
        .unwrap();
    let binding = session.bind(&index, access).unwrap();
    let mut runner = Runner::default();
    let err = runner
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
        .unwrap()
        .recv_blocking()
        .err()
        .unwrap();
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
export function activate(context) { context.commands.run("bookmark.add"); }
export function panel(ui, iris) {
  const count = iris.state.media.get("clicks", 0);
  return createElement(
    ui.Section,
    { title: "Study Controls" },
    createElement(ui.Text, { id: "status", label: `Clicks: ${count}` }),
    createElement(ui.Button, { id: "mark", label: "Mark Segment", command: "bookmark.add" }),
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
    let mut manifest = cmd_script_manifest(
        "demo.panel",
        "Study Panel",
        &[
            "ui_dock_panel",
            "read_state",
            "notifications",
            "annotations",
        ],
        &[("demo.mark", "Mark")],
    );
    manifest["subscribe_events"] = json!(["dock_panel"]);
    manifest["dock_panels"] = json!([{"id": "study", "title": "Study Controls"}]);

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
    let cmd_effects = rt
        .with_session(&fx.index, |s| {
            fx.exec_cmd(
                &mut runner,
                s,
                "demo.mark",
                Some(EntryExport::Activate),
                scope,
                (anno_acc, &anno_bind),
                &[],
                Limits::default(),
            )
        })
        .unwrap();
    assert_eq!(cmd_effects.commands, vec!["bookmark.add"]);
    assert!(cmd_effects.toasts.is_empty());

    let extra = [
        (state_acc, state_bind),
        (notif_acc, notif_bind),
        (anno_acc, anno_bind),
    ];
    let wrong_finish = rt
        .with_session(&fx.index, |s| {
            fx.submit_panel(
                &mut runner,
                s,
                "study",
                scope,
                (dock_acc, &dock_bind),
                &extra,
            )
        })
        .unwrap()
        .recv_blocking()
        .unwrap()
        .finish(
            &fx.index,
            &mut Session::enabled(fx.owner.clone(), scope),
            &fx.selected,
            scope,
        );
    assert!(matches!(
        wrong_finish,
        Err(ScriptRuntimeError::Host(ErrorCode::StaleHandle))
    ));

    let render1 = rt
        .with_session(&fx.index, |s| {
            fx.exec_panel(
                &mut runner,
                s,
                "study",
                scope,
                (dock_acc, &dock_bind),
                &extra,
            )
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
        panic!("expected cb1")
    };
    let token1 = render1.session_token;
    assert!(token1.is_live());
    assert_eq!(
        (token1.window_id(), token1.load_gen(), token1.release_id()),
        (10, 100, "demo.panel")
    );

    let cb_effects = rt
        .with_session(&fx.index, |s| {
            fx.exec_cb(
                &mut runner,
                s,
                &token1,
                cb1,
                scope,
                (dock_acc, &dock_bind),
                &extra,
            )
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

    let render2 = rt
        .with_session(&fx.index, |s| {
            fx.exec_panel(
                &mut runner,
                s,
                "study",
                scope,
                (dock_acc, &dock_bind),
                &extra,
            )
        })
        .unwrap();
    assert_eq!(render2.output.controls[0].label, "Clicks: 1");
    assert!(render2.session_token.render_generation() > token1.render_generation());
    let ControlAction::Callback(cb2) = render2.output.controls[2].action else {
        panic!("expected cb2")
    };
    assert_ne!(cb1, cb2);

    let stale_err = rt
        .with_session(&fx.index, |s| {
            fx.submit_cb(
                &mut runner,
                s,
                &token1,
                cb1,
                scope,
                (dock_acc, &dock_bind),
                &extra,
            )
            .unwrap()
            .recv_blocking()
        })
        .err()
        .unwrap();
    assert_eq!(
        stale_err,
        ScriptRuntimeError::Script(ScriptError::UnknownCallback { id: cb1 })
    );
    assert_eq!(
        runner
            .media_state()
            .get("demo.panel", MediaStateKey::new(10, 100), "clicks"),
        Some(json!(1))
    );

    let token2 = render2.session_token;
    rt.disable();
    assert!(!token2.is_live());
    let late_after_disable = rt.with_session(&fx.index, |s| {
        fx.submit_cb(
            &mut runner,
            s,
            &token2,
            cb2,
            scope,
            (dock_acc, &dock_bind),
            &extra,
        )
    });
    assert!(matches!(
        late_after_disable,
        Err(ScriptRuntimeError::Script(ScriptError::Closed))
    ));
    runner.shutdown().unwrap();

    // 2. Uninstall immediately blocks further execution and rejects late callbacks/receipts.
    let all_caps = [
        Capability::UiDockPanel,
        Capability::ReadState,
        Capability::Notifications,
        Capability::Annotations,
    ];
    let fx2 = SignedScriptFixture::install("demo.panel", "0.0.1", manifest.clone(), script);
    let mut runner2 = Runner::default();
    let (mut sess2, g2) = fx2.grant_caps(scope, &all_caps);
    let render = fx2
        .exec_panel(
            &mut runner2,
            &mut sess2,
            "study",
            scope,
            (g2[0].0, &g2[0].1),
            &g2[1..],
        )
        .unwrap();
    let ControlAction::Callback(cb) = render.output.controls[2].action else {
        panic!("expected cb")
    };
    let buffered = fx2
        .submit_cb(
            &mut runner2,
            &mut sess2,
            &render.session_token,
            cb,
            scope,
            (g2[0].0, &g2[0].1),
            &g2[1..],
        )
        .unwrap()
        .recv_blocking()
        .unwrap();
    fx2.store.uninstall(&fx2.selected).unwrap();
    runner2.revoke_plugin("demo.panel");
    assert!(!render.session_token.is_live());
    assert!(
        buffered
            .finish(&fx2.index, &mut sess2, &fx2.selected, scope)
            .is_err()
    );
    assert!(
        fx2.submit_cb(
            &mut runner2,
            &mut sess2,
            &render.session_token,
            cb,
            scope,
            (g2[0].0, &g2[0].1),
            &g2[1..]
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
    let (mut sess3, g3) = fx3.grant_caps(scope, &all_caps);
    let render = fx3
        .exec_panel(
            &mut runner3,
            &mut sess3,
            "study",
            scope,
            (g3[0].0, &g3[0].1),
            &g3[1..],
        )
        .unwrap();
    let ControlAction::Callback(cb) = render.output.controls[2].action else {
        panic!("expected cb")
    };
    let ready = fx3
        .submit_cb(
            &mut runner3,
            &mut sess3,
            &render.session_token,
            cb,
            scope,
            (g3[0].0, &g3[0].1),
            &g3[1..],
        )
        .unwrap()
        .recv_blocking()
        .unwrap();
    fx3.trust.revoke_version("demo.panel", "0.0.1");
    assert_eq!(
        ready
            .finish(&fx3.index, &mut sess3, &fx3.selected, scope)
            .err(),
        Some(ScriptRuntimeError::Host(ErrorCode::Denied))
    );
    runner3.revoke_plugin("demo.panel");
    assert!(!render.session_token.is_live());
    assert!(
        fx3.submit_panel(
            &mut runner3,
            &mut sess3,
            "study",
            scope,
            (g3[0].0, &g3[0].1),
            &g3[1..]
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
    let perms = ["notifications", "read_state", "annotations"];
    let mut runner = Runner::default();

    for (id, cap, entry, script) in [
        (
            "demo.perms",
            Capability::ReadState,
            EntryExport::Run,
            r#"export function run(iris) { try { iris.state.media.update("clicks", 0, (v) => v + 1); iris.ui.toast("denied"); } catch (e) {} }"#,
        ),
        (
            "demo.perms2",
            Capability::Notifications,
            EntryExport::Run,
            r#"export function run(iris) { iris.ui.toast("staged"); iris.state.media.get("clicks", 0); }"#,
        ),
        (
            "demo.perms3",
            Capability::Notifications,
            EntryExport::Activate,
            r#"export function activate(c) { c.ui.toast("staged"); c.commands.run("bookmark.add"); }"#,
        ),
        (
            "demo.perms4",
            Capability::Annotations,
            EntryExport::Activate,
            r#"export function activate(c) { c.commands.run("bookmark.add"); c.commands.run("network.read"); }"#,
        ),
    ] {
        let fx = SignedScriptFixture::install(
            id,
            "0.0.1",
            cmd_script_manifest(id, "Perms", &perms, &[("demo.run", "Run")]),
            script,
        );
        let (mut sess, grants) = fx.grant_caps(scope, &[cap]);
        let err = fx
            .submit_cmd(
                &mut runner,
                &mut sess,
                "demo.run",
                Some(entry),
                scope,
                (grants[0].0, &grants[0].1),
                &[],
                Limits::default(),
            )
            .unwrap()
            .recv_blocking()
            .err()
            .unwrap();
        assert!(
            err.is_permission_denied(),
            "{id} expected permission denied, got {err:?}"
        );
        assert_eq!(
            runner
                .media_state()
                .get(id, MediaStateKey::new(10, 55), "clicks"),
            None
        );
    }

    // Mid-flight secondary grant revocation rejects finish with zero state commit.
    let fx5 = SignedScriptFixture::install(
        "demo.perms5",
        "0.0.1",
        cmd_script_manifest("demo.perms5", "Perms", &perms, &[("demo.run", "Run")]),
        r#"export function run(iris) { const n = iris.state.media.update("clicks", 0, (v) => v + 1); iris.ui.toast(`count ${n}`); }"#,
    );
    let (mut sess5, g5) =
        fx5.grant_caps(scope, &[Capability::Notifications, Capability::ReadState]);
    let ready5 = fx5
        .submit_cmd(
            &mut runner,
            &mut sess5,
            "demo.run",
            Some(EntryExport::Run),
            scope,
            (g5[0].0, &g5[0].1),
            &g5[1..],
            Limits::default(),
        )
        .unwrap()
        .recv_blocking()
        .unwrap();
    sess5.revoke(Capability::ReadState);
    assert_eq!(
        ready5
            .finish(&fx5.index, &mut sess5, &fx5.selected, scope)
            .err(),
        Some(ScriptRuntimeError::Host(ErrorCode::Denied))
    );
    assert_eq!(
        runner
            .media_state()
            .get("demo.perms5", MediaStateKey::new(10, 55), "clicks"),
        None
    );

    // Missing `read_selected_resource` blocks viewer without invoking reader.
    let fx_v = SignedScriptFixture::install(
        "demo.viewer.denied",
        "0.0.1",
        viewer_script_manifest("demo.viewer.denied", "SRT", "srt"),
        r#"export async function open(v) { const t = await v.resource.readText({ maxBytes: 1024 }); return v.ui.list([t], (b) => v.ui.text(b)); }"#,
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
    let offer = dir
        .open(item, 12, later())
        .unwrap()
        .offers(&fx_v.index)
        .remove(0);
    assert!(
        Session::enabled(fx_v.owner.clone(), scope)
            .bind(&fx_v.index, offer.access())
            .is_err()
    );

    // Even with a viewer grant, a script viewer cannot call ungranted ui.toast.
    let fx_exfil = SignedScriptFixture::install(
        "demo.viewer.exfil",
        "0.0.1",
        viewer_script_manifest("demo.viewer.exfil", "Exfil", "srt"),
        r#"export async function open(v) { const t = await v.resource.readText({ maxBytes: 1024 }); v.ui.toast(t); return v.ui.list([t], (b) => v.ui.text(b)); }"#,
    );
    let exfil_err = fx_exfil
        .exec_viewer(&mut runner, scope, (4, 5), "srt", None, |off, len| {
            Ok(b"hello"[off as usize..off as usize + len].to_vec())
        })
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
    let manifest = cmd_script_manifest(
        "demo.counter",
        "本次计数",
        &["notifications", "read_state", "ui_sidebar"],
        &[("demo.counter", "本次计数")],
    );
    let fx = SignedScriptFixture::install("demo.counter", "0.0.1", manifest, script);
    let mut runner = Runner::default();

    let (scope_a1, scope_b1) = (Scope::normal(1, 10, 1, 100), Scope::normal(1, 20, 1, 100));
    let caps = [
        Capability::Notifications,
        Capability::ReadState,
        Capability::UiSidebar,
    ];
    let (mut sess_a, ga) = fx.grant_caps(scope_a1, &caps);
    let (mut sess_b, gb) = fx.grant_caps(scope_b1, &caps);

    let run_cmd =
        |runner: &mut Runner, sess: &mut Session, g: &[(Access, Binding)], scope: Scope| {
            fx.exec_cmd(
                runner,
                sess,
                "demo.counter",
                None,
                scope,
                (g[0].0, &g[0].1),
                &g[1..2],
                Limits::default(),
            )
            .unwrap()
        };

    assert_eq!(
        run_cmd(&mut runner, &mut sess_a, &ga, scope_a1).toasts,
        vec!["本次播放已计数 1 次"]
    );
    assert_eq!(
        run_cmd(&mut runner, &mut sess_b, &gb, scope_b1).toasts,
        vec!["本次播放已计数 1 次"]
    );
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

    let panel_a1 = fx
        .exec_panel(
            &mut runner,
            &mut sess_a,
            "counter",
            scope_a1,
            (ga[2].0, &ga[2].1),
            &ga[..2],
        )
        .unwrap();
    assert_eq!(panel_a1.output.controls[0].label, "已计数 2");
    let ControlAction::Callback(cb_a1) = panel_a1.output.controls[1].action else {
        panic!("expected cb_a1")
    };

    let panel_b1 = fx
        .exec_panel(
            &mut runner,
            &mut sess_b,
            "counter",
            scope_b1,
            (gb[2].0, &gb[2].1),
            &gb[..2],
        )
        .unwrap();
    assert_eq!(panel_b1.output.controls[0].label, "已计数 1");
    let ControlAction::Callback(cb_b1) = panel_b1.output.controls[1].action else {
        panic!("expected cb_b1")
    };

    let b_click = fx
        .exec_cb(
            &mut runner,
            &mut sess_b,
            &panel_b1.session_token,
            cb_b1,
            scope_b1,
            (gb[2].0, &gb[2].1),
            &gb[..2],
        )
        .unwrap();
    assert_eq!(b_click.toasts, vec!["本次播放已计数 2 次"]);

    let scope_a2 = Scope::normal(1, 10, 2, 101);
    runner.advance_media_load(10, 101);
    assert!(
        fx.submit_cb(
            &mut runner,
            &mut sess_a,
            &panel_a1.session_token,
            cb_a1,
            scope_a2,
            (ga[2].0, &ga[2].1),
            &ga[..2]
        )
        .is_err()
    );

    let (mut sess_a2, ga2) = fx.grant_caps(scope_a2, &caps);
    let panel_a2 = fx
        .exec_panel(
            &mut runner,
            &mut sess_a2,
            "counter",
            scope_a2,
            (ga2[2].0, &ga2[2].1),
            &ga2[..2],
        )
        .unwrap();
    assert_eq!(panel_a2.output.controls[0].label, "已计数 0");
    let ControlAction::Callback(cb_a2) = panel_a2.output.controls[1].action else {
        panic!("expected cb_a2")
    };
    let a2_click = fx
        .exec_cb(
            &mut runner,
            &mut sess_a2,
            &panel_a2.session_token,
            cb_a2,
            scope_a2,
            (ga2[2].0, &ga2[2].1),
            &ga2[..2],
        )
        .unwrap();
    assert_eq!(a2_click.toasts, vec!["本次播放已计数 1 次"]);

    runner.close_window(10);
    sess_a.disable();
    sess_a2.disable();
    assert!(!panel_a1.session_token.is_live() && !panel_a2.session_token.is_live());
    assert!(panel_b1.session_token.is_live());

    assert!(matches!(
        fx.submit_cb(
            &mut runner,
            &mut sess_a2,
            &panel_a2.session_token,
            cb_a2,
            scope_a2,
            (ga2[2].0, &ga2[2].1),
            &ga2[..2]
        ),
        Err(ScriptRuntimeError::Script(ScriptError::Closed))
    ));
    assert_eq!(
        runner
            .media_state()
            .get("demo.counter", MediaStateKey::new(10, 101), "clicks"),
        None
    );

    let b_click2 = fx
        .exec_cb(
            &mut runner,
            &mut sess_b,
            &panel_b1.session_token,
            cb_b1,
            scope_b1,
            (gb[2].0, &gb[2].1),
            &gb[..2],
        )
        .unwrap();
    assert_eq!(b_click2.toasts, vec!["本次播放已计数 3 次"]);
    assert_eq!(
        runner
            .media_state()
            .get("demo.counter", MediaStateKey::new(20, 100), "clicks"),
        Some(json!(3))
    );

    runner.close_script_session(&panel_b1.session_token);
    assert!(!panel_b1.session_token.is_live());
    assert!(matches!(
        fx.submit_cb(
            &mut runner,
            &mut sess_b,
            &panel_b1.session_token,
            cb_b1,
            scope_b1,
            (gb[2].0, &gb[2].1),
            &gb[..2]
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
    let fx = SignedScriptFixture::install(
        "demo.srt",
        "0.0.1",
        viewer_script_manifest("demo.srt", "SRT Blocks", "srt"),
        srt_script,
    );
    let srt =
        b"1\n00:00:01,000 --> 00:00:02,000\nHello\n\n2\n00:00:03,000 --> 00:00:04,000\nWorld\n";
    let scope = Scope::normal(1, 10, 1, 0);
    let mut runner = Runner::default();

    let (_dir1, input, offer, mut session, binding) = fx.prepare_viewer(scope, 4, srt.len() as u64);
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
    let res = pending
        .recv_blocking()
        .unwrap()
        .finish_viewer(&fx.index, &mut session, &fx.selected, &offer, &input)
        .unwrap();
    assert_eq!(reads.load(Ordering::SeqCst), 1);
    assert_eq!(res.output.blocks.len(), 2);
    assert!(
        res.output.blocks[0].text.contains("Hello") && res.output.blocks[1].text.contains("World")
    );

    let (_dir2, input2, offer2, mut sess2, bind2) = fx.prepare_viewer(scope, 5, srt.len() as u64);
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
    let display = futures_lite_block_on(pending2.recv())
        .unwrap()
        .finish_viewer(&fx.index, &mut sess2, &fx.selected, &offer2, &input2)
        .unwrap();
    assert!(
        matches!(display, ViewerResult::Display { ref text, .. } if text.contains("Hello") && text.contains("World"))
    );
    runner.shutdown().unwrap();
}

#[test]
fn hostile_signed_scripts_trap_cleanly_without_crashing_or_wedging_lane() {
    let (scope, healthy_scope) = (Scope::normal(1, 10, 1, 1), Scope::normal(1, 20, 1, 1));
    let healthy = SignedScriptFixture::install(
        "demo.healthy",
        "0.0.1",
        cmd_script_manifest(
            "demo.healthy",
            "Healthy",
            &["notifications"],
            &[("demo.ok", "OK")],
        ),
        "export function run(iris) { iris.ui.toast('still alive'); }",
    );

    type TrapPred = fn(&ScriptRuntimeError) -> bool;
    macro_rules! trap {
        ($id:literal, $src:literal, $lim:expr, $pat:pat) => {
            (
                $id,
                $src,
                $lim,
                (|e| matches!(e, ScriptRuntimeError::Script($pat))) as TrapPred,
            )
        };
    }
    let step_lim = Limits {
        max_steps: 2_000,
        ..Limits::default()
    };
    let cases = [
        trap!(
            "demo.inf",
            "export function run(iris) { try { while (true) {} } catch (e) {} iris.ui.toast('escaped'); }",
            step_lim,
            ScriptError::StepLimitExceeded { .. }
        ),
        trap!(
            "demo.topinf",
            "while (true) {}\nexport function run() {}",
            step_lim,
            ScriptError::StepLimitExceeded { .. }
        ),
        trap!(
            "demo.recurse",
            "function r(n) { return r(n + 1); }\nexport function run() { return r(0); }",
            Limits {
                max_call_depth: 16,
                ..Limits::default()
            },
            ScriptError::CallDepthExceeded { .. }
        ),
        trap!(
            "demo.oomstr",
            r#"export function run() { return "a".repeat(1000000); }"#,
            Limits {
                max_string_bytes: 1024,
                ..Limits::default()
            },
            ScriptError::StringLimitExceeded { .. }
        ),
        trap!(
            "demo.oomheap",
            r#"export function run() { const xs = []; const b = "x".repeat(512); for (let i = 0; i < 64; i++) xs.push(b + i); }"#,
            Limits {
                max_heap_bytes: 16 * 1024,
                max_string_bytes: 1024,
                ..Limits::default()
            },
            ScriptError::HeapLimitExceeded { .. }
        ),
        trap!(
            "demo.proto",
            r#"export function run() { try { const k = "__pro" + "to__"; return ({})[k]; } catch (e) { return "escaped"; } }"#,
            Limits::default(),
            ScriptError::ForbiddenProperty { .. }
        ),
    ];

    let mut runner = Runner::default();
    let (mut ok_sess, ok_grants) = healthy.grant_caps(healthy_scope, &[Capability::Notifications]);

    for (id, src, limits, check_err) in cases {
        let fx = SignedScriptFixture::install(
            id,
            "0.0.1",
            cmd_script_manifest(id, id, &["notifications"], &[("demo.bad", "Bad")]),
            src,
        );
        let (mut sess, grants) = fx.grant_caps(scope, &[Capability::Notifications]);
        let err = fx
            .submit_cmd(
                &mut runner,
                &mut sess,
                "demo.bad",
                Some(EntryExport::Run),
                scope,
                (grants[0].0, &grants[0].1),
                &[],
                limits,
            )
            .unwrap()
            .recv_blocking()
            .err()
            .unwrap();
        assert!(
            check_err(&err) && err.is_sandbox_trap(),
            "case `{id}` got {err:?}"
        );

        let ok_effects = healthy
            .exec_cmd(
                &mut runner,
                &mut ok_sess,
                "demo.ok",
                Some(EntryExport::Run),
                healthy_scope,
                (ok_grants[0].0, &ok_grants[0].1),
                &[],
                Limits::default(),
            )
            .unwrap();
        assert_eq!(ok_effects.toasts, vec!["still alive"]);
    }

    let slow = SignedScriptFixture::install(
        "demo.slow",
        "0.0.1",
        cmd_script_manifest(
            "demo.slow",
            "Slow",
            &["notifications"],
            &[("demo.slow", "Slow")],
        ),
        "export function run() { while (true) {} }",
    );
    let (mut slow_sess, slow_grants) = slow.grant_caps(scope, &[Capability::Notifications]);
    let pending_slow = slow
        .submit_cmd(
            &mut runner,
            &mut slow_sess,
            "demo.slow",
            Some(EntryExport::Run),
            scope,
            (slow_grants[0].0, &slow_grants[0].1),
            &[],
            Limits {
                max_steps: u64::MAX,
                timeout: Duration::from_secs(10),
                ..Limits::default()
            },
        )
        .unwrap();
    runner.close_window(10);
    slow_sess.disable();
    let slow_err = pending_slow.recv_blocking().err().unwrap();
    assert!(slow_err.is_rejected_late(), "got {slow_err:?}");

    let panel_fx = SignedScriptFixture::install(
        "demo.cbcheck",
        "0.0.1",
        base_script_manifest("demo.cbcheck", "CB", &["ui_sidebar"]),
        r#"export function panel(ui) { return createElement(ui.Button, { id: "ok", label: "OK", onClick: () => {} }); }"#,
    );
    let cb_scope = Scope::normal(1, 30, 1, 1);
    let (mut cb_sess, cb_grants) = panel_fx.grant_caps(cb_scope, &[Capability::UiSidebar]);
    let rendered = panel_fx
        .exec_panel(
            &mut runner,
            &mut cb_sess,
            "main",
            cb_scope,
            (cb_grants[0].0, &cb_grants[0].1),
            &[],
        )
        .unwrap();
    let bogus = panel_fx
        .submit_cb(
            &mut runner,
            &mut cb_sess,
            &rendered.session_token,
            CallbackId(99999),
            cb_scope,
            (cb_grants[0].0, &cb_grants[0].1),
            &[],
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
    let mut index = ManifestIndex::default();
    let regs: Vec<_> = (0..100)
        .map(|i| {
            let m = cmd_script_manifest(
                &format!("bench.Plugin{i}"),
                &format!("Bench Plugin {i}"),
                &["notifications", "read_state", "annotations", "ui_sidebar"],
                &[("bench.run", "Run"), ("bench.alt", "Alt")],
            );
            index.register(m.to_string().as_bytes()).unwrap()
        })
        .collect();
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
        assert!(c.command("bench.run").is_ok() && session.holds(&index, acc, &binding));
        let call = session
            .begin(&index, &binding, scope, acc, later())
            .unwrap();
        session.execute(&index, &call, scope, acc, || ()).unwrap();
    }
    let index_session_ms = t0.elapsed().as_secs_f64() * 1000.0;

    let mut wasm_manifest = cmd_script_manifest(
        "bench.wasm",
        "Bench Wasm",
        &["notifications", "read_state", "annotations"],
        &[("bench.cmd", "Cmd")],
    );
    wasm_manifest["entry"] = json!("plugin.wasm");
    let mut rt = Runtime::enabled(
        index
            .register(wasm_manifest.to_string().as_bytes())
            .unwrap(),
        scope,
    );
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

    let manifest_bytes = cmd_script_manifest(
        "bench.script",
        "Bench Script",
        &["notifications", "read_state"],
        &[("bench.run", "Run")],
    )
    .to_string()
    .into_bytes();
    let archive = build_zip(&[
        ("plugin.json", &manifest_bytes),
        (
            "plugin.js",
            br#"export function run(iris) { const n = iris.state.media.update("clicks", 0, (v) => v + 1); iris.ui.toast(`count ${n}`); }"#,
        ),
    ]);
    let t2 = Instant::now();
    for _ in 0..200 {
        std::hint::black_box(inspect_archive(&archive).unwrap());
    }
    let inspect_ms = t2.elapsed().as_secs_f64() * 1000.0;

    let fx = SignedScriptFixture::install(
        "bench.live",
        "0.0.1",
        cmd_script_manifest(
            "bench.live",
            "Bench Live",
            &["ui_sidebar", "read_state", "notifications"],
            &[("bench.run", "Run")],
        ),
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
        let render = fx
            .exec_panel(
                &mut runner,
                &mut sess,
                "main",
                scope,
                (grants[0].0, &grants[0].1),
                &grants[1..],
            )
            .unwrap();
        let ControlAction::Callback(cb) = render.output.controls[0].action else {
            panic!("expected cb")
        };
        fx.exec_cb(
            &mut runner,
            &mut sess,
            &render.session_token,
            cb,
            scope,
            (grants[0].0, &grants[0].1),
            &grants[1..],
        )
        .unwrap();
    }
    let runner_script_ms = t3.elapsed().as_secs_f64() * 1000.0;
    runner.shutdown().unwrap();

    let fx_10k = SignedScriptFixture::install(
        "bench.host10k",
        "0.0.1",
        cmd_script_manifest(
            "bench.host10k",
            "Bench Host 10k",
            &["read_state", "notifications"],
            &[("bench.10k", "Bench 10k")],
        ),
        r#"
export function run(iris) {
  let acc = 0;
  for (let i = 0; i < 5000; i++) {
    const key = "slot_" + (i & 31);
    iris.state.media.set(key, { count: i, tag: "active" });
    const cur = iris.state.media.get(key);
    acc += cur.count;
  }
  iris.ui.toast("done:" + acc);
}
"#,
    );
    let mut runner_10k = Runner::default();
    let (mut sess_10k, g_10k) =
        fx_10k.grant_caps(scope, &[Capability::ReadState, Capability::Notifications]);
    let limits_10k = Limits {
        max_steps: 2_000_000,
        max_heap_bytes: 32 * 1024 * 1024,
        timeout: Duration::from_secs(30),
        ..Limits::default()
    };
    let t4 = Instant::now();
    let effects_10k = fx_10k
        .exec_cmd(
            &mut runner_10k,
            &mut sess_10k,
            "bench.10k",
            Some(EntryExport::Run),
            scope,
            (g_10k[0].0, &g_10k[0].1),
            &g_10k[1..],
            limits_10k,
        )
        .unwrap();
    let host_calls_10k_ms = t4.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(effects_10k.toasts, vec!["done:12497500"]);
    runner_10k.shutdown().unwrap();

    eprintln!(
        "BENCH iris-plugin-host: index_session_x10k={index_session_ms:.2}ms runtime_cmd_x2k={runtime_cmd_ms:.2}ms inspect_zip_x200={inspect_ms:.2}ms runner_script_x50={runner_script_ms:.2}ms host_calls_10k={host_calls_10k_ms:.2}ms"
    );
}

#[test]
fn script_viewer_read_text_rewinds_split_multibyte_utf8_chunks() {
    let script = r#"
export async function open(view) {
  let out = "", chunks = 0;
  while (true) {
    const part = await view.resource.readText({ maxBytes: 4 });
    if (!part) break;
    out += part;
    chunks += 1;
  }
  return { title: `Chunks:${chunks}`, body: out };
}
"#;
    let fx = SignedScriptFixture::install(
        "demo.utf8-viewer",
        "0.0.1",
        viewer_script_manifest("demo.utf8-viewer", "UTF-8 Chunk Viewer", "txt"),
        script,
    );
    let payload = "你好世界🌍🎉abc".as_bytes().to_vec();
    let data = payload.clone();
    let mut runner = Runner::default();
    let res = fx
        .exec_viewer(
            &mut runner,
            Scope::normal(1, 20, 2, 0),
            (900, payload.len() as u64),
            "txt",
            Some("utf8.txt"),
            move |off, len| Ok(data[off as usize..off as usize + len].to_vec()),
        )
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
    let mut runner = Runner::default();

    for (idx, bad_script) in [
        r#"export function panel() { return { controls: [{ id: "b1", label: "Ok", role: "btn\u202E" }] }; }"#,
        r#"export function panel() { return { controls: [{ id: "b1", label: "Ok", command: "cmd\u0000" }] }; }"#,
        r#"export function panel() { return { layout: ["slot\n1"], controls: [] }; }"#,
    ]
    .into_iter()
    .enumerate()
    {
        let id = format!("demo.bidi.panel{idx}");
        let fx = SignedScriptFixture::install(
            &id,
            "0.0.1",
            cmd_script_manifest(&id, "Bidi Panel", &["ui_sidebar"], &[("demo.run", "Run")]),
            bad_script,
        );
        let (mut sess, grants) = fx.grant_caps(scope, &[Capability::UiSidebar]);
        let err = fx
            .submit_panel(&mut runner, &mut sess, "main", scope, (grants[0].0, &grants[0].1), &[])
            .unwrap()
            .recv_blocking()
            .err()
            .unwrap();
        assert_eq!(err.error_code(), ErrorCode::InvalidArgument, "case {idx}: {err:?}");
    }

    for (idx, bad_viewer) in [
        r#"export async function open(v) { await v.resource.readText(); return { blocks: [{ kind: "bad\u202E", text: "ok" }] }; }"#,
        r#"export async function open(v) { await v.resource.readText(); return { blocks: [{ kind: "text", text: "spoof\u202Etxt" }] }; }"#,
        r#"export async function open(v) { await v.resource.readText(); return { blocks: [{ kind: "text", text: "nul\u0000byte" }] }; }"#,
    ]
    .into_iter()
    .enumerate()
    {
        let id = format!("demo.bidi.viewer{idx}");
        let fx = SignedScriptFixture::install(&id, "0.0.1", viewer_script_manifest(&id, "Bidi Viewer", "txt"), bad_viewer);
        let err = fx
            .exec_viewer(&mut runner, scope, (901 + idx as u64, 4), "txt", Some("a.txt"), |_, _| Ok(b"abcd".to_vec()))
            .err()
            .unwrap();
        assert_eq!(err.error_code(), ErrorCode::InvalidArgument, "viewer case {idx}: {err:?}");
    }

    let fx_ok = SignedScriptFixture::install(
        "demo.bidi.viewer",
        "0.0.1",
        viewer_script_manifest("demo.bidi.viewer", "Bidi Viewer", "txt"),
        r#"export async function open(v) { const t = await v.resource.readText(); return { title: "Ok", body: t }; }"#,
    );
    let (_dir, input, offer, mut sess, binding) = fx_ok.prepare_viewer(scope, 950, 4);
    let pending = runner
        .submit_script_viewer(
            &fx_ok.index,
            &mut sess,
            fx_ok.installation(),
            ViewerRequest {
                offer: &offer,
                input: &input,
                binding: &binding,
                extension: Some("txt".into()),
                locator: Some("a.txt".into()),
                read: |_, _| Ok(b"abcd".to_vec()),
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

#[test]
fn revoking_secondary_capability_invalidates_cached_script_instance_and_callbacks() {
    let script = r#"
let cachedSecret = "clean", rendersOnInstance = 0;
export function panel(ui, ctx) {
  rendersOnInstance += 1;
  return ui.Section({ title: "Guard" },
    ui.Text({ id: "status", label: `${cachedSecret}:${rendersOnInstance}` }),
    ui.Button({
      id: "seed",
      label: "Seed",
      onClick: () => { cachedSecret = ctx.state.media.get("secret", "TOP_SECRET"); },
    }),
  );
}
"#;
    let fx = SignedScriptFixture::install(
        "demo.revoke.secondary",
        "0.0.1",
        base_script_manifest(
            "demo.revoke.secondary",
            "Secondary Revoke Guard",
            &["ui_sidebar", "read_state", "notifications"],
        ),
        script,
    );
    let scope = Scope::normal(1, 20, 1, 200);
    let mut rt = Runtime::enabled(fx.owner.clone(), scope);
    let ui_acc = Access::local(Capability::UiSidebar, Requester::User, 1, 20);
    let read_acc = Access::local(Capability::ReadState, Requester::User, 1, 20);
    let toast_acc = Access::local(Capability::Notifications, Requester::User, 1, 20);
    let ui_bind = rt
        .grant(&fx.index, Requester::User, ui_acc, later())
        .unwrap();
    let read_bind = rt
        .grant(&fx.index, Requester::User, read_acc, later())
        .unwrap();
    let toast_bind = rt
        .grant(&fx.index, Requester::User, toast_acc, later())
        .unwrap();

    let mut runner = Runner::default();
    let full_extra = [(read_acc, read_bind), (toast_acc, toast_bind.clone())];
    let render1 = rt
        .with_session(&fx.index, |s| {
            fx.exec_panel(
                &mut runner,
                s,
                "guard",
                scope,
                (ui_acc, &ui_bind),
                &full_extra,
            )
        })
        .unwrap();
    assert_eq!(render1.output.controls[0].label, "clean:1");
    let ControlAction::Callback(cb_seed) = render1.output.controls[1].action else {
        panic!("expected cb")
    };
    rt.with_session(&fx.index, |s| {
        fx.exec_cb(
            &mut runner,
            s,
            &render1.session_token,
            cb_seed,
            scope,
            (ui_acc, &ui_bind),
            &full_extra,
        )
    })
    .unwrap();
    let render1b = rt
        .with_session(&fx.index, |s| {
            fx.exec_panel(
                &mut runner,
                s,
                "guard",
                scope,
                (ui_acc, &ui_bind),
                &full_extra,
            )
        })
        .unwrap();
    assert_eq!(render1b.output.controls[0].label, "TOP_SECRET:2");
    let ControlAction::Callback(cb1) = render1b.output.controls[1].action else {
        panic!("expected cb1")
    };
    let token1 = render1b.session_token;

    rt.revoke(Capability::ReadState);
    let narrowed_extra = [(toast_acc, toast_bind)];
    let cb_err = rt
        .with_session(&fx.index, |s| {
            fx.submit_cb(
                &mut runner,
                s,
                &token1,
                cb1,
                scope,
                (ui_acc, &ui_bind),
                &narrowed_extra,
            )
            .unwrap()
            .recv_blocking()
        })
        .err()
        .expect("pre-revocation callback must fail closed");
    assert!(
        cb_err.is_rejected_late(),
        "expected Closed after secondary capability revocation, got {cb_err:?}"
    );

    let render2 = rt
        .with_session(&fx.index, |s| {
            fx.exec_panel(
                &mut runner,
                s,
                "guard",
                scope,
                (ui_acc, &ui_bind),
                &narrowed_extra,
            )
        })
        .unwrap();
    assert_eq!(render2.output.controls[0].label, "clean:1");
    runner.shutdown().unwrap();
}

#[test]
fn signed_source_provider_proposes_queries_and_cannot_replay_revoked_entries() {
    use iris_plugin_host::{
        runner::ScriptSourceRequest,
        webdav::{Entry, Folder, SourceInput, SourceOutput, Target, declares_provider},
    };
    let mut manifest: Value =
        serde_json::from_str(include_str!("../../../plugins/bundled/webdav/plugin.json")).unwrap();
    // Third-party identity, unchanged source code, no reserved namespace.
    manifest["id"] = json!("demo.directory");
    let script = include_str!("../../../plugins/bundled/webdav/plugin.js");
    let fx = SignedScriptFixture::install("demo.directory", "0.0.14", manifest.clone(), script);
    assert!(declares_provider(fx.index.get(&fx.owner).unwrap()));
    let mut runner = Runner::default();
    let scope = Scope::normal(1, 2, 3, 0);
    let mut session = Session::enabled(fx.owner.clone(), scope);
    let access = Access::local(Capability::MediaSource, Requester::User, 7, 1).with_source(44, 0);
    assert!(session.bind(&fx.index, access).is_err());
    session
        .grant(&fx.index, Requester::User, access, later())
        .unwrap();
    let binding = session.bind(&fx.index, access).unwrap();
    let mut submit = |session: &mut Session, input| {
        runner.submit_script_source(
            &fx.index,
            session,
            fx.installation(),
            ScriptSourceRequest {
                owner: &fx.owner,
                command_id: "add_server",
                scope,
                primary: (access, &binding),
                deadline: later(),
                input,
            },
        )
    };
    let query = submit(&mut session, SourceInput::Request)
        .unwrap()
        .recv_blocking()
        .unwrap()
        .finish(&fx.index, &mut session, &fx.selected, scope)
        .unwrap();
    assert!(matches!(query, SourceOutput::Request(_)));
    let folder = Folder::review(ProfileMode::Normal, "https://fixture.invalid/folder").unwrap();
    let entries = vec![
        Entry {
            name: "opaque".into(),
            target: Target::File {
                url: folder.url().join("opaque").unwrap(),
                size: Some(15),
                etag: Some("\"opaque-v1\"".into()),
            },
        },
        Entry {
            name: "directory".into(),
            target: Target::Folder(folder),
        },
    ];
    let sorted = submit(&mut session, SourceInput::Entries(entries))
        .unwrap()
        .recv_blocking()
        .unwrap()
        .finish(&fx.index, &mut session, &fx.selected, scope)
        .unwrap();
    let SourceOutput::Entries(sorted) = sorted else {
        panic!("missing page")
    };
    assert_eq!(
        sorted.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(),
        ["directory", "opaque"]
    );
    let ready = submit(&mut session, SourceInput::Entries(sorted))
        .unwrap()
        .recv_blocking()
        .unwrap();
    session.revoke(Capability::MediaSource);
    assert!(
        ready
            .finish(&fx.index, &mut session, &fx.selected, scope)
            .is_err()
    );
    assert!(submit(&mut session, SourceInput::Request).is_err());
    runner.shutdown().unwrap();

    for (decl, code) in [
        (manifest.clone(), "export function run() {}"),
        (
            {
                let mut m = manifest.clone();
                m["permissions"] = json!(["media_source"]);
                m
            },
            script,
        ),
        (
            {
                let mut m = manifest;
                m["source_provider"] = Value::Null;
                m
            },
            script,
        ),
    ] {
        let zip = build_zip(&[
            ("plugin.json", decl.to_string().as_bytes()),
            ("plugin.js", code.as_bytes()),
        ]);
        assert!(inspect_archive(&zip).is_err());
    }
}

#[test]
fn script_viewer_enforces_cumulative_output_budget_and_blocks_byte_cap() {
    let scope = Scope::normal(1, 31, 1, 0);
    let mut runner = Runner::default();

    // Counterexample A: viewer returns 512 KiB of valid blocks (fits in default 4 MiB VM heap,
    // but exceeds host validate_viewer_output cumulative blocks cap of 256 KiB).
    let oversized_viewer = SignedScriptFixture::install(
        "demo.oversized.viewer",
        "0.0.1",
        viewer_script_manifest("demo.oversized.viewer", "Oversized Viewer", "txt"),
        r#"export async function open(v) {
            await v.resource.readText();
            const chunk = "a".repeat(64 * 1024);
            return { title: "Big", blocks: Array(8).fill({ kind: "text", text: chunk }) };
        }"#,
    );
    let err = oversized_viewer
        .exec_viewer(
            &mut runner,
            scope,
            (1001, 4),
            "txt",
            Some("big.txt"),
            |_, _| Ok(b"abcd".to_vec()),
        )
        .expect_err("oversized viewer blocks must be rejected");
    assert_eq!(err.error_code(), ErrorCode::QuotaExceeded, "got {err:?}");

    // Counterexample B: shared JsStr amplification bomb in submit_script_panel under default Limits.
    let panel_bomb = SignedScriptFixture::install(
        "demo.panel.bomb",
        "0.0.1",
        cmd_script_manifest(
            "demo.panel.bomb",
            "Panel Bomb",
            &["ui_sidebar"],
            &[("demo.run", "Run")],
        ),
        r#"export function panel() {
            const s = "a".repeat(200 * 1024);
            return Array(64).fill({ id: "b", label: s, value: s, description: s });
        }"#,
    );
    let panel_scope = Scope::normal(1, 31, 2, 1);
    let (mut sess, grants) = panel_bomb.grant_caps(panel_scope, &[Capability::UiSidebar]);
    let bomb_err = panel_bomb
        .submit_panel(
            &mut runner,
            &mut sess,
            "main",
            panel_scope,
            (grants[0].0, &grants[0].1),
            &[],
        )
        .unwrap()
        .recv_blocking()
        .err()
        .expect("panel amplification bomb must trap");
    assert!(
        matches!(
            bomb_err,
            ScriptRuntimeError::Script(ScriptError::HeapLimitExceeded { .. })
        ),
        "got {bomb_err:?}"
    );

    // Normal control: modest 64 KiB viewer output succeeds cleanly.
    let ok_viewer = SignedScriptFixture::install(
        "demo.ok.viewer",
        "0.0.1",
        viewer_script_manifest("demo.ok.viewer", "OK Viewer", "txt"),
        r#"export async function open(v) {
            const t = await v.resource.readText();
            const chunk = "x".repeat(16 * 1024);
            return { title: "Ok", blocks: [{ kind: "text", text: t }, { kind: "text", text: chunk }] };
        }"#,
    );
    let ok_res = ok_viewer
        .exec_viewer(
            &mut runner,
            scope,
            (1002, 4),
            "txt",
            Some("ok.txt"),
            |_, _| Ok(b"abcd".to_vec()),
        )
        .unwrap();
    assert_eq!(ok_res.output.blocks.len(), 2);
    assert_eq!(ok_res.output.blocks[0].text, "abcd");

    runner.shutdown().unwrap();
}

#[test]
fn single_script_call_local_cancel_or_queued_timeout_does_not_fault_lane_or_session() {
    let scope = Scope::normal(1, 41, 1, 1);
    let fx = SignedScriptFixture::install(
        "demo.local.cancel",
        "0.0.1",
        cmd_script_manifest(
            "demo.local.cancel",
            "Local Cancel",
            &["notifications", "read_state"],
            &[("demo.work", "Work")],
        ),
        r#"
export function run(iris) {
  let n = 0;
  for (let i = 0; i < 4000; i++) { n += (i & 1); }
  const count = iris.state.media.update("runs", 0, (v) => v + 1);
  iris.ui.toast(`ok:${count}:${n}`);
}
"#,
    );

    let mut runner = Runner::default();
    let (mut session, grants) =
        fx.grant_caps(scope, &[Capability::Notifications, Capability::ReadState]);
    let primary = (grants[0].0, &grants[0].1);
    let extra = &grants[1..];
    let fast_limits = Limits {
        max_steps: 200_000,
        ..Limits::default()
    };

    // Path A: Queued job J2 locally cancelled while J1 runs must NOT fault lane or session.
    let j1 = fx
        .submit_cmd(
            &mut runner,
            &mut session,
            "demo.work",
            Some(EntryExport::Run),
            scope,
            primary,
            extra,
            fast_limits,
        )
        .unwrap();
    let j2 = fx
        .submit_cmd(
            &mut runner,
            &mut session,
            "demo.work",
            Some(EntryExport::Run),
            scope,
            primary,
            extra,
            fast_limits,
        )
        .unwrap();
    let j3 = fx
        .submit_cmd(
            &mut runner,
            &mut session,
            "demo.work",
            Some(EntryExport::Run),
            scope,
            primary,
            extra,
            fast_limits,
        )
        .unwrap();
    drop(j2);

    let r1 = j1
        .recv_blocking()
        .unwrap()
        .finish(&fx.index, &mut session, &fx.selected, scope)
        .unwrap();
    assert_eq!(r1.toasts, vec!["ok:1:2000"]);
    let r3 = j3
        .recv_blocking()
        .expect("sibling J3 must succeed after J2 local cancel")
        .finish(&fx.index, &mut session, &fx.selected, scope)
        .unwrap();
    assert!(
        r3.toasts.len() == 1 && r3.toasts[0].starts_with("ok:"),
        "unexpected J3 toasts: {:?}",
        r3.toasts
    );
    session.expire();
    assert!(
        session.is_enabled(&fx.owner) && session.is_active(),
        "session must stay healthy after queued local cancel"
    );
    let r_after = fx
        .exec_cmd(
            &mut runner,
            &mut session,
            "demo.work",
            Some(EntryExport::Run),
            scope,
            primary,
            extra,
            fast_limits,
        )
        .expect("follow-up command after queued local cancel must succeed");
    assert_eq!(r_after.toasts.len(), 1);

    // Path B: Queued job J5 expires in queue behind slow J4 must NOT fault lane or session.
    let slow_fx = SignedScriptFixture::install(
        "demo.queued.timeout",
        "0.0.1",
        cmd_script_manifest(
            "demo.queued.timeout",
            "Queued Timeout",
            &["notifications"],
            &[("demo.slow", "Slow"), ("demo.quick", "Quick")],
        ),
        r#"
export function run(iris) {
  let acc = 0;
  for (let i = 0; i < 200000; i++) { acc += i & 3; }
  iris.ui.toast(`slow:${acc}`);
}
export function activate(iris) {
  iris.ui.toast("quick:ok");
}
"#,
    );
    let slow_scope = Scope::normal(1, 42, 1, 1);
    let (mut slow_sess, slow_grants) = slow_fx.grant_caps(slow_scope, &[Capability::Notifications]);
    let slow_lim = Limits {
        max_steps: 5_000_000,
        timeout: Duration::from_secs(10),
        ..Limits::default()
    };
    let j4 = slow_fx
        .submit_cmd(
            &mut runner,
            &mut slow_sess,
            "demo.slow",
            Some(EntryExport::Run),
            slow_scope,
            (slow_grants[0].0, &slow_grants[0].1),
            &[],
            slow_lim,
        )
        .unwrap();
    let j5 = runner
        .submit_script_command(
            &slow_fx.index,
            &mut slow_sess,
            slow_fx.installation(),
            ScriptCommandRequest {
                owner: &slow_fx.owner,
                command_id: "demo.quick",
                entry: Some(EntryExport::Activate),
                scope: slow_scope,
                primary: (slow_grants[0].0, &slow_grants[0].1),
                extra_grants: &[],
                deadline: Instant::now() + Duration::from_millis(8),
                limits: slow_lim,
            },
        )
        .unwrap();
    let j6 = slow_fx
        .submit_cmd(
            &mut runner,
            &mut slow_sess,
            "demo.quick",
            Some(EntryExport::Activate),
            slow_scope,
            (slow_grants[0].0, &slow_grants[0].1),
            &[],
            slow_lim,
        )
        .unwrap();
    let r4 = j4
        .recv_blocking()
        .unwrap()
        .finish(
            &slow_fx.index,
            &mut slow_sess,
            &slow_fx.selected,
            slow_scope,
        )
        .unwrap();
    assert_eq!(r4.toasts.len(), 1);
    let j5_err = j5.recv_blocking().err().expect("queued J5 must time out");
    assert_eq!(j5_err.error_code(), ErrorCode::Timeout);
    let r6 = j6
        .recv_blocking()
        .expect("sibling J6 must succeed after queued J5 timeout")
        .finish(
            &slow_fx.index,
            &mut slow_sess,
            &slow_fx.selected,
            slow_scope,
        )
        .unwrap();
    assert_eq!(r6.toasts, vec!["quick:ok"]);
    slow_sess.expire();
    assert!(
        slow_sess.is_enabled(&slow_fx.owner) && slow_sess.is_active(),
        "session must stay healthy after queued timeout"
    );

    // Path C: In-flight local single-call cancellation resets torn VM without faulting lane/session.
    let inflight_fx = SignedScriptFixture::install(
        "demo.inflight.cancel",
        "0.0.1",
        cmd_script_manifest(
            "demo.inflight.cancel",
            "Inflight Cancel",
            &["notifications"],
            &[("demo.spin", "Spin"), ("demo.fast", "Fast")],
        ),
        r#"
let poisoned = "clean";
export function run(iris) {
  poisoned = "dirty";
  let acc = 0;
  for (let i = 0; i < 400000; i++) { acc += i & 1; }
  poisoned = "clean";
  iris.ui.toast(`run:${acc}`);
}
export function activate(iris) {
  iris.ui.toast(`state:${poisoned}`);
}
"#,
    );
    let inflight_scope = Scope::normal(1, 43, 1, 1);
    let (mut inf_sess, inf_grants) =
        inflight_fx.grant_caps(inflight_scope, &[Capability::Notifications]);
    let big_lim = Limits {
        max_steps: 5_000_000,
        timeout: Duration::from_secs(10),
        ..Limits::default()
    };
    let running = inflight_fx
        .submit_cmd(
            &mut runner,
            &mut inf_sess,
            "demo.spin",
            Some(EntryExport::Run),
            inflight_scope,
            (inf_grants[0].0, &inf_grants[0].1),
            &[],
            big_lim,
        )
        .unwrap();
    let follow_up = inflight_fx
        .submit_cmd(
            &mut runner,
            &mut inf_sess,
            "demo.fast",
            Some(EntryExport::Activate),
            inflight_scope,
            (inf_grants[0].0, &inf_grants[0].1),
            &[],
            big_lim,
        )
        .unwrap();
    std::thread::sleep(Duration::from_millis(5));
    running.cancel_token().cancel();
    let cancelled_err = running
        .recv_blocking()
        .err()
        .expect("locally cancelled call must fail with Cancelled");
    assert_eq!(cancelled_err.error_code(), ErrorCode::Cancelled);
    let follow_eff = follow_up
        .recv_blocking()
        .expect("follow-up call on same session must succeed")
        .finish(
            &inflight_fx.index,
            &mut inf_sess,
            &inflight_fx.selected,
            inflight_scope,
        )
        .unwrap();
    assert_eq!(
        follow_eff.toasts,
        vec!["state:clean"],
        "torn VM globals must be reset without faulting session"
    );
    inf_sess.expire();
    assert!(inf_sess.is_enabled(&inflight_fx.owner) && inf_sess.is_active());

    // Normal control: genuine sandbox trap (StepLimitExceeded) still faults the lane & session.
    let trap_fx = SignedScriptFixture::install(
        "demo.trap.fault",
        "0.0.1",
        cmd_script_manifest(
            "demo.trap.fault",
            "Trap Fault",
            &["notifications"],
            &[("demo.loop", "Loop")],
        ),
        "export function run() { while (true) {} }",
    );
    let trap_scope = Scope::normal(1, 44, 1, 1);
    let (mut trap_sess, trap_grants) = trap_fx.grant_caps(trap_scope, &[Capability::Notifications]);
    let trap_err = trap_fx
        .submit_cmd(
            &mut runner,
            &mut trap_sess,
            "demo.loop",
            Some(EntryExport::Run),
            trap_scope,
            (trap_grants[0].0, &trap_grants[0].1),
            &[],
            Limits {
                max_steps: 1_000,
                ..Limits::default()
            },
        )
        .unwrap()
        .recv_blocking()
        .err()
        .unwrap();
    assert!(trap_err.is_sandbox_trap());
    trap_sess.expire();
    assert!(!trap_sess.is_enabled(&trap_fx.owner));

    runner.shutdown().unwrap();
}

#[test]
fn revoking_extra_grant_synchronously_cancels_in_flight_script_call_and_close_clears_media_state() {
    let script = r#"
export function panel(ui, iris) {
  const n = iris.state.media.get("clicks", 0);
  return createElement(
    ui.Section,
    { title: "Revoke Test" },
    createElement(ui.Text, { id: "status", label: `Clicks: ${n}` }),
    createElement(ui.Button, {
      id: "inc",
      label: "Increment",
      onClick: () => {
        iris.state.media.update("clicks", 0, (v) => v + 1);
      },
    }),
    createElement(ui.Button, {
      id: "slow",
      label: "Slow",
      onClick: () => {
        let acc = 0;
        for (let i = 0; i < 400000; i++) { acc += i & 1; }
        iris.state.media.set("clicks", 99 + (acc & 0));
      },
    }),
  );
}
"#;
    let fx = SignedScriptFixture::install(
        "demo.extra.revoke",
        "0.0.1",
        base_script_manifest(
            "demo.extra.revoke",
            "Extra Revoke",
            &["ui_sidebar", "read_state", "notifications"],
        ),
        script,
    );
    let scope_a = Scope::normal(1, 50, 1, 1);
    let scope_b = Scope::normal(1, 51, 2, 1);
    let caps = [
        Capability::UiSidebar,
        Capability::ReadState,
        Capability::Notifications,
    ];
    let mut runner = Runner::default();
    let (mut sess_a, ga) = fx.grant_caps(scope_a, &caps);
    let (mut sess_b, gb) = fx.grant_caps(scope_b, &caps);

    let panel_a = fx
        .exec_panel(
            &mut runner,
            &mut sess_a,
            "p",
            scope_a,
            (ga[0].0, &ga[0].1),
            &ga[1..],
        )
        .unwrap();
    let panel_b = fx
        .exec_panel(
            &mut runner,
            &mut sess_b,
            "p",
            scope_b,
            (gb[0].0, &gb[0].1),
            &gb[1..],
        )
        .unwrap();

    // Seed both windows' MediaStateStore with clicks=1.
    let ControlAction::Callback(cb_inc_a) = panel_a.output.controls[1].action else {
        panic!("expected inc callback");
    };
    let ControlAction::Callback(cb_slow_a) = panel_a.output.controls[2].action else {
        panic!("expected slow callback");
    };
    let ControlAction::Callback(cb_inc_b) = panel_b.output.controls[1].action else {
        panic!("expected inc callback b");
    };
    fx.exec_cb(
        &mut runner,
        &mut sess_a,
        &panel_a.session_token,
        cb_inc_a,
        scope_a,
        (ga[0].0, &ga[0].1),
        &ga[1..],
    )
    .unwrap();
    fx.exec_cb(
        &mut runner,
        &mut sess_b,
        &panel_b.session_token,
        cb_inc_b,
        scope_b,
        (gb[0].0, &gb[0].1),
        &gb[1..],
    )
    .unwrap();
    assert_eq!(
        runner
            .media_state()
            .get("demo.extra.revoke", MediaStateKey::new(50, 1), "clicks"),
        Some(json!(1))
    );

    // Submit slow callback using extra grant ReadState, then revoke ReadState while in-flight.
    let pending = runner
        .submit_script_callback(
            &fx.index,
            &mut sess_a,
            fx.installation(),
            ScriptCallbackRequest {
                owner: &fx.owner,
                token: &panel_a.session_token,
                callback_id: cb_slow_a,
                scope: scope_a,
                primary: (ga[0].0, &ga[0].1),
                extra_grants: &ga[1..],
                deadline: later(),
                limits: Limits {
                    max_steps: 5_000_000,
                    timeout: Duration::from_secs(10),
                    ..Limits::default()
                },
            },
        )
        .unwrap();
    let call_cancel = pending.cancel_token();
    assert!(!call_cancel.is_cancelled());
    sess_a.revoke(Capability::ReadState);
    assert!(
        call_cancel.is_cancelled(),
        "revoking extra grant ReadState must synchronously cancel in-flight script Call"
    );
    let err = pending
        .recv_blocking()
        .err()
        .expect("cancelled callback must abort");
    assert_eq!(err.error_code(), ErrorCode::Cancelled);

    // Closing session A clears window 50 load 1 MediaStateStore without touching sibling window 51.
    runner.close_script_session(&panel_a.session_token);
    assert_eq!(
        runner
            .media_state()
            .get("demo.extra.revoke", MediaStateKey::new(50, 1), "clicks"),
        None,
        "close_script_session must clear that session's MediaStateStore"
    );
    assert_eq!(
        runner
            .media_state()
            .get("demo.extra.revoke", MediaStateKey::new(51, 1), "clicks"),
        Some(json!(1)),
        "sibling window MediaStateStore must remain intact"
    );

    runner.shutdown().unwrap();
}

#[test]
fn script_viewer_eof_at_exact_4_mib_and_cancelled_input_leave_clean_state() {
    let manifest = json!({
        "id": "demo.big.viewer",
        "name": "Big Viewer",
        "version": "0.0.1",
        "protocol": 2,
        "abi": 2,
        "api_version": "0.0.10",
        "entry": "plugin.js",
        "permissions": ["read_selected_resource"],
        "viewer": { "experiment": 1, "extensions": ["srt"] }
    });
    let js = r#"export function open(view) {
        let total = 0;
        while (true) {
            const chunk = view.resource.readText();
            if (!chunk) break;
            total += chunk.length;
        }
        return { title: "Big", blocks: [{ kind: "text", text: "bytes=" + total }] };
    }"#;
    let fx = SignedScriptFixture::install("demo.big.viewer", "0.0.1", manifest, js);
    let scope = Scope::normal(1, 70, 1, 1);
    let item = ResourceId {
        profile: 1,
        account: 0,
        source: 3,
        object: 4,
        revision: 5,
        representation: 0,
    };

    // 1. IR-068: Exact VIEWER_MAX_BYTES (4 MiB) read loop with default Limits terminates at EOF cleanly.
    let dir = Directory::new(scope, [item]).unwrap();
    let exact_len = iris_plugin_host::runner::VIEWER_MAX_BYTES;
    let input = dir.open(item, exact_len as u64, later()).unwrap();
    let offer = input.offers(&fx.index).remove(0);
    let mut session = Session::enabled(fx.owner.clone(), scope);
    session
        .grant(&fx.index, Requester::User, offer.access(), input.expires())
        .unwrap();
    let binding = session.bind(&fx.index, offer.access()).unwrap();
    let mut runner = Runner::default();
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
                locator: Some("page-1".into()),
                read: move |_, len| Ok(vec![b'x'; len]),
            },
            Limits::default(),
        )
        .unwrap();
    let ready = pending
        .recv_blocking()
        .expect("exact 4 MiB viewer read must succeed");
    let result = ready
        .finish_viewer(&fx.index, &mut session, &fx.selected, &offer, &input)
        .unwrap();
    assert_eq!(result.output.blocks[0].text, format!("bytes={exact_len}"));

    // 2. Control: resource larger than VIEWER_MAX_BYTES still hits LimitExceeded / QuotaExceeded.
    let dir2 = Directory::new(scope, [item]).unwrap();
    let over_len = iris_plugin_host::runner::VIEWER_MAX_BYTES + 1024;
    let input2 = dir2.open(item, over_len as u64, later()).unwrap();
    let offer2 = input2.offers(&fx.index).remove(0);
    let mut session2 = Session::enabled(fx.owner.clone(), scope);
    session2
        .grant(
            &fx.index,
            Requester::User,
            offer2.access(),
            input2.expires(),
        )
        .unwrap();
    let binding2 = session2.bind(&fx.index, offer2.access()).unwrap();
    let pending2 = runner
        .submit_script_viewer(
            &fx.index,
            &mut session2,
            fx.installation(),
            ViewerRequest {
                offer: &offer2,
                input: &input2,
                binding: &binding2,
                extension: Some("srt".into()),
                locator: Some("page-1".into()),
                read: move |_, len| Ok(vec![b'x'; len]),
            },
            Limits::default(),
        )
        .unwrap();
    let err2 = pending2
        .recv_blocking()
        .err()
        .expect("reading past VIEWER_MAX_BYTES must fail");
    assert_eq!(err2.error_code(), ErrorCode::QuotaExceeded);

    // 3. IR-064: Submitting with a revoked/cancelled Input leaves session dormant & unfaulted.
    let dir3 = Directory::new(scope, [item]).unwrap();
    let input3 = dir3.open(item, 32, later()).unwrap();
    let offer3 = input3.offers(&fx.index).remove(0);
    let mut session3 = Session::enabled(fx.owner.clone(), scope);
    session3
        .grant(
            &fx.index,
            Requester::User,
            offer3.access(),
            input3.expires(),
        )
        .unwrap();
    let binding3 = session3.bind(&fx.index, offer3.access()).unwrap();
    dir3.revoke();
    let err3 = runner
        .submit_script_viewer(
            &fx.index,
            &mut session3,
            fx.installation(),
            ViewerRequest {
                offer: &offer3,
                input: &input3,
                binding: &binding3,
                extension: Some("srt".into()),
                locator: Some("page-1".into()),
                read: move |_, len| Ok(vec![b'x'; len]),
            },
            Limits::default(),
        )
        .err()
        .expect("revoked input must fail");
    assert!(matches!(
        err3.error_code(),
        ErrorCode::Denied | ErrorCode::Cancelled
    ));
    assert!(!session3.is_active());
    session3.expire();
    assert!(!session3.is_active());

    runner.shutdown().unwrap();
}
