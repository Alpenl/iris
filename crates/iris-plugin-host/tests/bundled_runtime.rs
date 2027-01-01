//! Real Pulley/Wasmtime execution of frozen bundled official plugins,
//! validation of all 21+ example manifests and 4 documented combinations,
//! M3-2j frozen-input unknown-format viewer challenge, and M3-3f rollback checks.
use iris_api::{
    OverlayNode, PLUGIN_API_VERSION,
    v2::{Capability, ErrorCode, HostCommand, ViewerResult, pack},
};
use iris_base::text::hex_encode;
use iris_core::{
    ProfileMode,
    resource::{ReadError, ResourceId},
};
use iris_plugin_host::{
    catalog::{
        LocalApproval, LocalTrust,
        bundled::{Bundled, Package},
        viewers::Directory,
    },
    grants::{Access, Binding, Requester, Scope},
    install::{InstallError, InstallStore, InstalledPackage},
    manifest::{ManifestIndex, parse_manifest},
    runner::{Command, Mode, Pending, Ready, Runner, ViewerRequest},
    runtime::Runtime,
    session::Session,
    wasm::Executor,
};
use ring::{
    digest::{SHA256, digest},
    signature::{Ed25519KeyPair, KeyPair},
};
use std::{
    collections::BTreeSet,
    fs,
    future::Future,
    io::{Cursor, Write},
    path::{Path, PathBuf},
    pin::pin,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    task::{Context, Poll, Wake},
    thread::{self, Thread},
    time::{Duration, Instant, SystemTime},
};

struct ThreadWake(Thread);

impl Wake for ThreadWake {
    fn wake(self: Arc<Self>) {
        self.0.unpark();
    }
    fn wake_by_ref(self: &Arc<Self>) {
        self.0.unpark();
    }
}

fn wait_ready(pending: Pending) -> Result<Ready, ErrorCode> {
    let waker = Arc::new(ThreadWake(thread::current())).into();
    let mut cx = Context::from_waker(&waker);
    let mut fut = pin!(pending.recv());
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match fut.as_mut().poll(&mut cx) {
            Poll::Ready(result) => return result,
            Poll::Pending => {
                assert!(
                    Instant::now() < deadline,
                    "runner timed out waiting for reply"
                );
                thread::park_timeout(Duration::from_millis(20));
            }
        }
    }
}
use zip::{ZipWriter, write::SimpleFileOptions};

const GUIDES_SHA: &str = "130781f47abda8590c5661e030d3a5bfb66bb3dcb86412d14175a6e98a2b78aa";
const WEBDAV_SHA: &str = "3934fadbc5e397c260788dce5ae7eaeac2ae5deb12b12c6d34024ce77ab77249";

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap()
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex_encode(digest(&SHA256, bytes).as_ref())
}

fn sha256_bytes(bytes: &[u8]) -> [u8; 32] {
    digest(&SHA256, bytes).as_ref().try_into().unwrap()
}

fn temp_dir(prefix: &str) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let path = std::env::temp_dir().join(format!(
        "iris-{prefix}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir(&path).unwrap();
    path.canonicalize().unwrap()
}

fn later() -> Instant {
    Instant::now() + Duration::from_secs(120)
}

fn pack_archive(manifest: &[u8], wasm: Option<&[u8]>) -> Vec<u8> {
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    zip.start_file("plugin.json", SimpleFileOptions::default())
        .unwrap();
    zip.write_all(manifest).unwrap();
    if let Some(module) = wasm {
        zip.start_file("plugin.wasm", SimpleFileOptions::default())
            .unwrap();
        zip.write_all(module).unwrap();
    }
    zip.finish().unwrap().into_inner()
}

#[path = "support/distribution.rs"]
mod authority;

struct OfficialFixture {
    root: PathBuf,
    store: InstallStore,
    trust: LocalTrust,
}

impl Drop for OfficialFixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

impl OfficialFixture {
    fn install_bundled(file_name: &str, expected_sha: &str) -> (Self, InstalledPackage) {
        let path = repo_root().join("Resources/Plugins").join(file_name);
        let bytes = fs::read(&path).unwrap();
        assert_eq!(sha256_hex(&bytes), expected_sha, "{file_name}");
        let bundles = Bundled::embedded(ProfileMode::Normal).unwrap();
        let requested = bundles
            .packages()
            .iter()
            .find(|p| p.sha256() == sha256_bytes(&bytes))
            .unwrap();
        let root = temp_dir("bundled");
        fs::create_dir(root.join("store")).unwrap();
        let store = InstallStore::open(&root.join("store"), ProfileMode::Normal).unwrap();
        let fixture = Self {
            root,
            store: store.clone(),
            trust: LocalTrust::default(),
        };
        fixture.trust.restore_revocations(&store).unwrap();
        assert_eq!(
            requested.review_embedded(&store, &fixture.trust).err(),
            Some(InstallError::Untrusted)
        );
        let issuer = authority::Issuer::new();
        issuer
            .approve(&fixture.trust, &issuer.claim(requested))
            .unwrap();
        let review = requested.review_embedded(&store, &fixture.trust).unwrap();
        assert!(store.selections().unwrap().is_empty());
        let package = store.install(review, &fixture.trust).unwrap();
        assert_eq!(package.archive_bytes(), bytes);
        (fixture, package)
    }
}

#[test]
fn frozen_guides_draw_all_modes_without_persistence_or_other_ui_effects() {
    let (fx, package) = OfficialFixture::install_bundled("iris.guides.irisplugin", GUIDES_SHA);
    let mut index = ManifestIndex::default();
    let owner = index.register_installed(&package).unwrap();
    let selected = fx.store.selected("iris.guides").unwrap().unwrap();
    let scope = Scope::normal(1, 2, 3, 4);
    let mut session = Session::enabled(owner.clone(), scope);
    let (mode, access) = Mode::overlay(scope).unwrap();
    assert!(session.bind(&index, access).is_err());
    let issue = |session: &mut Session| {
        session
            .grant(&index, Requester::User, access, later())
            .unwrap();
        session.bind(&index, access).unwrap()
    };
    let mut runner = Runner::default();
    let mut run = |session: &mut Session, grant: &Binding, id: &str| {
        let pending = runner
            .submit(
                &index,
                session,
                (fx.store.clone(), selected.clone(), fx.trust.clone()),
                Command {
                    owner: &owner,
                    id,
                    binding: grant,
                    scope,
                    access,
                    deadline: later(),
                    mode,
                },
            )
            .unwrap();
        wait_ready(pending)
            .unwrap()
            .finish(&index, session, &selected, scope, access, |commands| {
                let [HostCommand::SetOverlay { nodes }] = commands else {
                    panic!("unexpected effect: {commands:?}")
                };
                nodes.clone()
            })
            .unwrap()
    };
    let grant = issue(&mut session);
    use OverlayNode::*;
    assert!(matches!(
        run(&mut session, &grant, "cycle").as_slice(),
        [Grid {
            cols: 3,
            rows: 3,
            ..
        }]
    ));
    assert!(matches!(
        run(&mut session, &grant, "cycle").as_slice(),
        [Line { .. }, Line { .. }, Line { .. }, Line { .. }]
    ));
    assert!(matches!(
        run(&mut session, &grant, "cross").as_slice(),
        [Crosshair { .. }]
    ));
    assert!(matches!(
        run(&mut session, &grant, "cinema").as_slice(),
        [Box { .. }, Text { .. }]
    ));
    assert!(matches!(
        run(&mut session, &grant, "safe").as_slice(),
        [Box { .. }, Box { .. }, Text { .. }]
    ));
    assert!(run(&mut session, &grant, "off").is_empty());
    assert!(matches!(
        run(&mut session, &grant, "thirds").as_slice(),
        [Grid { .. }]
    ));
    session.revoke(Capability::UiOverlay);
    let renewed = issue(&mut session);
    assert!(matches!(
        run(&mut session, &renewed, "cycle").as_slice(),
        [Grid { .. }]
    ));
    runner.shutdown().unwrap();
}

#[test]
fn frozen_bundled_guides_and_webdav_execute_in_pulley_with_zero_preauth_and_capability_denial() {
    let scope = Scope::normal(1, 2, 3, 0);

    // 1. Frozen iris.guides
    let (guides_fx, guides_pkg) =
        OfficialFixture::install_bundled("iris.guides.irisplugin", GUIDES_SHA);
    assert_eq!(guides_pkg.manifest().id, "iris.guides");
    assert_eq!(guides_pkg.manifest().version, "0.0.7");
    let mut guides_index = ManifestIndex::default();
    let guides_owner = guides_index.register_installed(&guides_pkg).unwrap();
    let mut guides_rt = Runtime::enabled(guides_owner.clone(), scope);
    for &cap in &guides_pkg.manifest().permissions {
        assert!(
            !guides_rt.session().allows(&guides_owner, cap),
            "iris.guides must have zero pre-authorized {cap:?}"
        );
    }
    let notify_access = Access::local(Capability::Notifications, Requester::User, 1, 1);
    let guides_grant = guides_rt
        .grant(&guides_index, Requester::User, notify_access, later())
        .unwrap();
    let mut guides_exec = Executor::new().unwrap();
    let job = guides_rt
        .command(
            &guides_index,
            "thirds",
            &guides_grant,
            scope,
            notify_access,
            later(),
        )
        .unwrap();
    let result = guides_exec.preview_notifications(&guides_pkg, &guides_fx.trust, job);
    guides_rt
        .finish(&guides_index, result, scope, notify_access, |commands| {
            assert!(commands.iter().any(
                |c| matches!(c, HostCommand::ShowToast { message } if message.contains("三分线"))
            ));
        })
        .unwrap();
    // Shutdown cancels subsequent execution cleanly.
    let job_after = guides_rt
        .command(
            &guides_index,
            "thirds",
            &guides_grant,
            scope,
            notify_access,
            later(),
        )
        .unwrap();
    guides_exec.shutdown();
    let cancelled = guides_exec.preview_notifications(&guides_pkg, &guides_fx.trust, job_after);
    assert_eq!(
        guides_rt.finish(&guides_index, cancelled, scope, notify_access, |_| panic!()),
        Err(ErrorCode::Cancelled)
    );

    // 2. Frozen iris.webdav
    let (webdav_fx, webdav_pkg) =
        OfficialFixture::install_bundled("iris.webdav.irisplugin", WEBDAV_SHA);
    assert_eq!(webdav_pkg.manifest().id, "iris.webdav");
    assert_eq!(webdav_pkg.manifest().version, "0.0.13");
    assert_eq!(webdav_pkg.manifest().api_version.as_deref(), Some("0.0.9"));
    assert!(
        webdav_pkg
            .manifest()
            .commands
            .iter()
            .any(|c| c.id == "add_server")
    );
    let mut webdav_index = ManifestIndex::default();
    let webdav_owner = webdav_index.register_installed(&webdav_pkg).unwrap();
    let mut webdav_rt = Runtime::enabled(webdav_owner.clone(), scope);
    for &cap in &webdav_pkg.manifest().permissions {
        assert!(
            !webdav_rt.session().allows(&webdav_owner, cap),
            "iris.webdav must have zero pre-authorized {cap:?}"
        );
    }

    // Direct UiModal command dispatch via Runtime::command is blocked (must go through Runner).
    let modal_access = Access::local(Capability::UiModal, Requester::User, 2, 1);
    let modal_grant = webdav_rt
        .grant(&webdav_index, Requester::User, modal_access, later())
        .unwrap();
    assert_eq!(
        webdav_rt
            .command(
                &webdav_index,
                "add_server",
                &modal_grant,
                scope,
                modal_access,
                later(),
            )
            .err(),
        Some(ErrorCode::Denied)
    );

    // In Mode::Control with Notifications grant, frozen iris.webdav's add_server attempts
    // async host_submit(StateRead), which the sandbox rejects with Denied.
    let webdav_notify = Access::local(Capability::Notifications, Requester::User, 2, 2);
    let webdav_notify_grant = webdav_rt
        .grant(&webdav_index, Requester::User, webdav_notify, later())
        .unwrap();
    let mut webdav_exec = Executor::new().unwrap();
    let denied_job = webdav_rt
        .command(
            &webdav_index,
            "add_server",
            &webdav_notify_grant,
            scope,
            webdav_notify,
            later(),
        )
        .unwrap();
    let denied_res = webdav_exec.execute(&webdav_pkg, &webdav_fx.trust, denied_job);
    assert_eq!(
        webdav_rt.finish(
            &webdav_index,
            denied_res,
            scope,
            webdav_notify,
            |_| panic!()
        ),
        Err(ErrorCode::Denied)
    );

    // In Mode::PreviewNotifications with explicit Notifications grant (and zero NetHttp/Secrets/MediaSource),
    // frozen iris.webdav compiles & runs in Pulley, receives Denied from host_submit(StateRead),
    // and emits a real ShowToast reply.
    let ok_job = webdav_rt
        .command(
            &webdav_index,
            "add_server",
            &webdav_notify_grant,
            scope,
            webdav_notify,
            later(),
        )
        .unwrap();
    let ok_res = webdav_exec.preview_notifications(&webdav_pkg, &webdav_fx.trust, ok_job);
    webdav_rt
        .finish(&webdav_index, ok_res, scope, webdav_notify, |commands| {
            assert!(
                commands.iter().any(
                    |c| matches!(c, HostCommand::ShowToast { message } if !message.is_empty())
                ),
                "expected iris.webdav add_server preview to emit a real toast, got {commands:?}"
            );
        })
        .unwrap();

    // Clean shutdown cancels further invocations.
    let post_job = webdav_rt
        .command(
            &webdav_index,
            "add_server",
            &webdav_notify_grant,
            scope,
            webdav_notify,
            later(),
        )
        .unwrap();
    webdav_exec.shutdown();
    let post_res = webdav_exec.preview_notifications(&webdav_pkg, &webdav_fx.trust, post_job);
    assert_eq!(
        webdav_rt.finish(&webdav_index, post_res, scope, webdav_notify, |_| panic!()),
        Err(ErrorCode::Cancelled)
    );
}

#[test]
fn all_21_examples_and_four_documented_combinations_validate_with_zero_preauth() {
    let examples_dir = repo_root().join("examples/plugins");
    let mut found_ids = BTreeSet::new();
    let mut manifests = std::collections::BTreeMap::new();

    for entry in fs::read_dir(&examples_dir).unwrap() {
        let dir = entry.unwrap().path();
        let manifest_path = dir.join("plugin.json");
        if !manifest_path.is_file() {
            continue;
        }
        let raw = fs::read(&manifest_path).unwrap();
        let manifest = parse_manifest(&raw)
            .unwrap_or_else(|e| panic!("failed to parse {}: {e:?}", manifest_path.display()));
        manifest
            .validate_extended()
            .unwrap_or_else(|e| panic!("invalid {}: {e}", manifest_path.display()));
        assert!(
            manifest
                .check_api_compatibility(PLUGIN_API_VERSION)
                .is_compatible(),
            "{} incompatible with host API {PLUGIN_API_VERSION}",
            manifest.id
        );
        let dir_name = dir.file_name().unwrap().to_str().unwrap().to_owned();
        found_ids.insert(manifest.id.clone());
        manifests.insert(dir_name, (raw, manifest));
    }

    // All 21 documented examples must exist and validate cleanly.
    const DOCUMENTED_21: [&str; 21] = [
        "amber-dial",
        "amber-dial-marks",
        "cinema-ui",
        "content-reader",
        "daylight-studio",
        "deep-cinema",
        "minutes",
        "nordic-glass",
        "notebook",
        "notes",
        "playback-desk",
        "pot-studio",
        "reading-layout",
        "skyline",
        "slate-minimal",
        "study",
        "subtitle-translator",
        "text-preview",
        "video-discussion",
        "virtual-audio",
        "watch-stats",
    ];
    for name in DOCUMENTED_21 {
        assert!(manifests.contains_key(name), "missing example {name}");
    }
    assert!(found_ids.len() >= 21);

    // Verify all 4 documented example combinations register cleanly with zero pre-auth.
    const FOUR_PAIRS: [(&str, &str); 4] = [
        ("playback-desk", "virtual-audio"),
        ("deep-cinema", "watch-stats"),
        ("minutes", "study"),
        ("reading-layout", "content-reader"),
    ];
    let scope = Scope::normal(1, 5, 6, 0);
    for (left_name, right_name) in FOUR_PAIRS {
        let mut index = ManifestIndex::default();
        let (left_raw, left_manifest) = &manifests[left_name];
        let (right_raw, right_manifest) = &manifests[right_name];
        let left_reg = index.register(left_raw).unwrap();
        let right_reg = index.register(right_raw).unwrap();
        assert_ne!(left_reg.id(), right_reg.id());

        let left_session = Session::enabled(left_reg.clone(), scope);
        let right_session = Session::enabled(right_reg.clone(), scope);
        for &cap in &left_manifest.permissions {
            assert!(!left_session.allows(&left_reg, cap));
        }
        for &cap in &right_manifest.permissions {
            assert!(!right_session.allows(&right_reg, cap));
        }
        if (left_name, right_name) == ("minutes", "study") {
            let dep = left_manifest
                .dependencies
                .iter()
                .find(|d| d.id == "example.study")
                .expect("minutes must declare optional dependency on example.study");
            let contract = dep.contract.as_ref().expect("minutes delivery contract");
            assert_eq!(
                (contract.id.as_str(), contract.version),
                ("notes.append", 1)
            );
            assert!(
                right_manifest
                    .delivery_contracts
                    .iter()
                    .any(|c| c.id == "notes.append" && c.version == 1),
                "study must provide notes.append@1"
            );
        }
    }
}

fn escaped_wat_bytes(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    for byte in bytes {
        write!(out, "\\{byte:02x}").unwrap();
    }
    out
}

/// Real Iris V2 viewer Wasm binary for the M3-2j unknown-format challenge.
/// Reads the blob via `iris_v2::{host_blob_len, host_blob_read, host_close}`,
/// verifies magic `"IRISX\n"`, distinguishes local (`'L'`) vs remote (`'R'`)
/// payload byte 6, closes the blob, echoes the live `request_id`, and returns
/// `ViewerResult::Display` with pagination locators.
fn unknown_format_viewer_wasm() -> Vec<u8> {
    let prefix = br#"{"ok":[{"command":"viewer_result","request_id":""#;
    let local_suffix = br#"","result":{"kind":"display","title":"Unknown Card","text":"Local card page 1","locator":"card-1","previous":null,"next":"card-2"}}]}"#;
    let remote_suffix = br#"","result":{"kind":"display","title":"Unknown Card","text":"Remote card page 1","locator":"card-1","previous":null,"next":"card-2"}}]}"#;
    let head = prefix.len();
    let local_len = local_suffix.len();
    let remote_len = remote_suffix.len();
    let shift = pack(128, 0);
    wat::parse_str(format!(
        r#"(module
      (import "iris_v2" "host_blob_len" (func $len (param i64) (result i64)))
      (import "iris_v2" "host_blob_read" (func $read (param i64 i64 i32 i32) (result i64)))
      (import "iris_v2" "host_close" (func $close (param i64) (result i32)))
      (memory (export "memory") 19)
      (data (i32.const 128) "{prefix}")
      (data (i32.const 1024) "{local_suffix}")
      (data (i32.const 2048) "{remote_suffix}")
      (func (export "iris_abi_version") (result i32) i32.const 2)
      (func (export "iris_alloc") (param i32) (result i32) i32.const 4096)
      (func (export "iris_dealloc") (param i32 i32))
      (func $find (param $ptr i32) (param $tag i32) (param $skip i32) (result i32)
        (loop $scan
          local.get $ptr i32.load local.get $tag i32.eq
          if local.get $ptr local.get $skip i32.add return end
          local.get $ptr i32.const 1 i32.add local.set $ptr br $scan) unreachable)
      (func (export "iris_on_event") (param $event i32) (param i32) (result i64)
        (local $id i64) (local $ptr i32) (local $n i32) (local $digits i32) (local $remote i32)
        local.get $event i32.const 0x626f6c62 i32.const 7 call $find local.set $ptr
        (block $end (loop $number
          local.get $ptr i32.load8_u i32.const 34 i32.eq br_if $end
          local.get $id i64.const 10 i64.mul
          local.get $ptr i64.load8_u i64.const 48 i64.sub i64.add local.set $id
          local.get $ptr i32.const 1 i32.add local.set $ptr br $number))
        local.get $id call $len i32.wrap_i64 local.set $n
        local.get $n i32.const 7 i32.lt_u if unreachable end
        local.get $id i64.const 0 i32.const 131072 local.get $n call $read
        local.get $n i64.extend_i32_u i64.ne if unreachable end
        ;; Verify magic "IRISX\n" (0x49 0x52 0x49 0x53 0x58 0x0a)
        i32.const 131072 i32.load8_u i32.const 0x49 i32.ne if unreachable end
        i32.const 131073 i32.load8_u i32.const 0x52 i32.ne if unreachable end
        i32.const 131074 i32.load8_u i32.const 0x49 i32.ne if unreachable end
        i32.const 131075 i32.load8_u i32.const 0x53 i32.ne if unreachable end
        i32.const 131076 i32.load8_u i32.const 0x58 i32.ne if unreachable end
        i32.const 131077 i32.load8_u i32.const 0x0a i32.ne if unreachable end
        i32.const 131078 i32.load8_u i32.const 0x52 i32.eq local.set $remote
        local.get $id call $close if unreachable end
        local.get $event i32.const 0x75716572 i32.const 13 call $find local.set $ptr
        (block $done (loop $copy
          local.get $ptr i32.load8_u i32.const 34 i32.eq br_if $done
          i32.const 128 i32.const {head} i32.add local.get $digits i32.add
          local.get $ptr i32.load8_u i32.store8
          local.get $digits i32.const 1 i32.add local.set $digits
          local.get $ptr i32.const 1 i32.add local.set $ptr br $copy))
        local.get $remote if (result i32) i32.const {remote_len} else i32.const {local_len} end local.set $n
        i32.const 128 i32.const {head} i32.add local.get $digits i32.add
        local.get $remote if (result i32) i32.const 2048 else i32.const 1024 end
        local.get $n memory.copy
        i64.const {shift} local.get $n i32.const {head} i32.add local.get $digits i32.add i64.extend_i32_u i64.or))"#,
        prefix = escaped_wat_bytes(prefix),
        local_suffix = escaped_wat_bytes(local_suffix),
        remote_suffix = escaped_wat_bytes(remote_suffix),
    ))
    .unwrap()
}

struct LocalInstaller {
    root: PathBuf,
    store: InstallStore,
    trust: LocalTrust,
    key: Ed25519KeyPair,
}

impl LocalInstaller {
    fn new(prefix: &str, seed: [u8; 32]) -> Self {
        let root = temp_dir(prefix);
        fs::create_dir(root.join("store")).unwrap();
        let store = InstallStore::open(&root.join("store"), ProfileMode::Normal).unwrap();
        Self {
            root,
            store,
            trust: LocalTrust::default(),
            key: Ed25519KeyPair::from_seed_unchecked(&seed).unwrap(),
        }
    }

    fn approve_and_install(
        &self,
        id: &str,
        version: &str,
        archive_bytes: &[u8],
        allow_rollback: bool,
    ) -> InstalledPackage {
        let sha = sha256_bytes(archive_bytes);
        let file_name = format!("{id}-v{version}.irisplugin");
        let path = self.root.join(&file_name);
        fs::write(&path, archive_bytes).unwrap();
        let sums = format!("{}  {file_name}\n", hex_encode(&sha)).into_bytes();
        let now = SystemTime::now();
        self.trust
            .approve(
                LocalApproval {
                    public_key: self.key.public_key().as_ref().try_into().unwrap(),
                    repository: "challenge/unknown-cards".into(),
                    plugin_id: id.into(),
                    version: version.into(),
                    sha256: sha,
                    host_version: env!("CARGO_PKG_VERSION").into(),
                    approved_at: now - Duration::from_secs(30),
                    valid_until: now + Duration::from_secs(3600),
                    allow_rollback,
                },
                &sums,
                self.key.sign(&sums).as_ref(),
            )
            .unwrap();
        let review = self.store.review(&path, &self.trust).unwrap();
        self.store.install(review, &self.trust).unwrap()
    }
}

impl Drop for LocalInstaller {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn m3_2j_unknown_format_viewer_challenge_preserves_frozen_inputs_and_lifecycle() {
    let root_repo = repo_root();
    let frozen_paths = [
        "crates/iris-plugin-host/src/wasm/viewer.rs",
        "crates/iris-plugin-sdk/src/viewer.rs",
        "Resources/Plugins/iris.webdav.irisplugin",
        "tools/cli/src/main.rs",
        "tests/fixtures/sdk/reviewed.sha256",
    ];
    let before_hashes: Vec<String> = frozen_paths
        .iter()
        .map(|rel| sha256_hex(&fs::read(root_repo.join(rel)).unwrap()))
        .collect();

    let installer = LocalInstaller::new("m3-2j", [77; 32]);
    let wasm = unknown_format_viewer_wasm();

    let make_manifest = |version: &str| {
        serde_json::json!({
            "id": "challenge.unknown-cards",
            "name": "Unknown Format Cards",
            "version": version,
            "api_version": "0.0.10",
            "protocol": 2,
            "abi": 2,
            "entry": "plugin.wasm",
            "permissions": ["read_selected_resource"],
            "viewer": {
                "experiment": 1,
                "extensions": [],
                "magic_hex": "49524953580a"
            }
        })
        .to_string()
        .into_bytes()
    };

    let archive_v1 = pack_archive(&make_manifest("0.0.1"), Some(&wasm));
    let pkg_v1 =
        installer.approve_and_install("challenge.unknown-cards", "0.0.1", &archive_v1, false);
    let mut index = ManifestIndex::default();
    let owner = index.register_installed(&pkg_v1).unwrap();
    let selected = installer
        .store
        .selected("challenge.unknown-cards")
        .unwrap()
        .unwrap();
    let installation = (
        installer.store.clone(),
        selected.clone(),
        installer.trust.clone(),
    );

    // Local & authorized remote WebDAV-backed unknown-format items in dual views.
    let scope_local = Scope::normal(1, 10, 101, 0);
    let scope_remote = Scope::normal(1, 20, 202, 0);
    let local_id = ResourceId {
        profile: 1,
        account: 0,
        source: 1,
        object: 100,
        revision: 1,
        representation: 0,
    };
    let remote_id = ResourceId {
        profile: 1,
        account: 2,
        source: 99,
        object: 500,
        revision: 3,
        representation: 0,
    };
    let local_bytes = b"IRISX\nLOCAL-CARD-1".to_vec();
    let remote_bytes = b"IRISX\nREMOTE-CARD-1".to_vec();

    let dir_local = Directory::new(scope_local, [local_id]).unwrap();
    let dir_remote = Directory::new(scope_remote, [remote_id]).unwrap();
    let input_local = dir_local
        .open(local_id, local_bytes.len() as u64, later())
        .unwrap();
    let input_remote = dir_remote
        .open(remote_id, remote_bytes.len() as u64, later())
        .unwrap();

    let offer_local = input_local.offers(&index).pop().unwrap();
    let offer_remote = input_remote.offers(&index).pop().unwrap();

    // 1. Deny without user grant
    let mut ungranted = Session::enabled(owner.clone(), scope_local);
    let mut session_local = Session::enabled(owner.clone(), scope_local);
    session_local
        .grant(&index, Requester::User, offer_local.access(), later())
        .unwrap();
    let binding_local = session_local.bind(&index, offer_local.access()).unwrap();

    let mut runner = Runner::default();
    assert_eq!(
        runner
            .submit_viewer(
                &index,
                &mut ungranted,
                installation.clone(),
                ViewerRequest {
                    offer: &offer_local,
                    input: &input_local,
                    binding: &binding_local,
                    extension: None,
                    locator: None,
                    read: |_, _| Ok(b"IRISX\nLOCAL-CARD-1".to_vec()),
                },
            )
            .err(),
        Some(ErrorCode::Denied)
    );

    // 2. Render local unknown-format page in View A
    let local_copy = local_bytes.clone();
    let pending_local = runner
        .submit_viewer(
            &index,
            &mut session_local,
            installation.clone(),
            ViewerRequest {
                offer: &offer_local,
                input: &input_local,
                binding: &binding_local,
                extension: None,
                locator: None,
                read: move |offset, len| {
                    let start = offset as usize;
                    let end = start + len;
                    local_copy
                        .get(start..end)
                        .map(|s| s.to_vec())
                        .ok_or(ReadError::InvalidRange)
                },
            },
        )
        .unwrap();
    let ready_local = wait_ready(pending_local).unwrap();
    let displayed_local = ready_local
        .finish_viewer(
            &index,
            &mut session_local,
            &selected,
            &offer_local,
            &input_local,
        )
        .unwrap();
    assert_eq!(
        displayed_local,
        ViewerResult::Display {
            title: "Unknown Card".into(),
            text: "Local card page 1".into(),
            locator: "card-1".into(),
            previous: None,
            next: Some("card-2".into()),
        }
    );

    // 3. Cross-view grant isolation: View A binding cannot open View B
    let mut session_remote = Session::enabled(owner.clone(), scope_remote);
    assert_eq!(
        runner
            .submit_viewer(
                &index,
                &mut session_remote,
                installation.clone(),
                ViewerRequest {
                    offer: &offer_remote,
                    input: &input_remote,
                    binding: &binding_local,
                    extension: None,
                    locator: None,
                    read: |_, _| Ok(b"IRISX\nREMOTE-CARD-1".to_vec()),
                },
            )
            .err(),
        Some(ErrorCode::Denied)
    );

    // 4. Render authorized remote/WebDAV-backed unknown-format page in View B
    session_remote
        .grant(&index, Requester::User, offer_remote.access(), later())
        .unwrap();
    let binding_remote = session_remote.bind(&index, offer_remote.access()).unwrap();
    let remote_copy = remote_bytes.clone();
    let pending_remote = runner
        .submit_viewer(
            &index,
            &mut session_remote,
            installation.clone(),
            ViewerRequest {
                offer: &offer_remote,
                input: &input_remote,
                binding: &binding_remote,
                extension: None,
                locator: None,
                read: move |offset, len| {
                    let start = offset as usize;
                    let end = start + len;
                    remote_copy
                        .get(start..end)
                        .map(|s| s.to_vec())
                        .ok_or(ReadError::InvalidRange)
                },
            },
        )
        .unwrap();
    let ready_remote = wait_ready(pending_remote).unwrap();
    let displayed_remote = ready_remote
        .finish_viewer(
            &index,
            &mut session_remote,
            &selected,
            &offer_remote,
            &input_remote,
        )
        .unwrap();
    assert_eq!(
        displayed_remote,
        ViewerResult::Display {
            title: "Unknown Card".into(),
            text: "Remote card page 1".into(),
            locator: "card-1".into(),
            previous: None,
            next: Some("card-2".into()),
        }
    );

    // 5. Reusing a consumed single-use viewer grant is denied; fresh grant with wrong magic fails Unsupported.
    assert_eq!(
        runner
            .submit_viewer(
                &index,
                &mut session_local,
                installation.clone(),
                ViewerRequest {
                    offer: &offer_local,
                    input: &input_local,
                    binding: &binding_local,
                    extension: None,
                    locator: None,
                    read: |_, _| Ok(b"PLAIN\nNOT-A-CARD-1".to_vec()),
                },
            )
            .err(),
        Some(ErrorCode::Denied)
    );
    session_local
        .grant(&index, Requester::User, offer_local.access(), later())
        .unwrap();
    let binding_bad = session_local.bind(&index, offer_local.access()).unwrap();
    let bad_magic = b"PLAIN\nNOT-A-CARD-1".to_vec();
    let pending_bad = runner
        .submit_viewer(
            &index,
            &mut session_local,
            installation.clone(),
            ViewerRequest {
                offer: &offer_local,
                input: &input_local,
                binding: &binding_bad,
                extension: None,
                locator: None,
                read: move |offset, len| {
                    let start = offset as usize;
                    Ok(bad_magic[start..start + len].to_vec())
                },
            },
        )
        .unwrap();
    let ready_bad = wait_ready(pending_bad).unwrap();
    assert_eq!(
        ready_bad.finish_viewer(
            &index,
            &mut session_local,
            &selected,
            &offer_local,
            &input_local
        ),
        Err(ErrorCode::Unsupported)
    );

    // 6. Disable -> denied
    session_local.disable();
    assert_eq!(
        runner
            .submit_viewer(
                &index,
                &mut session_local,
                installation.clone(),
                ViewerRequest {
                    offer: &offer_local,
                    input: &input_local,
                    binding: &binding_bad,
                    extension: None,
                    locator: None,
                    read: |_, _| Ok(b"IRISX\nLOCAL-CARD-1".to_vec()),
                },
            )
            .err(),
        Some(ErrorCode::Denied)
    );

    // 7. Revoke -> rejected
    installer
        .trust
        .revoke_version("challenge.unknown-cards", "0.0.1");
    assert_eq!(
        runner
            .submit_viewer(
                &index,
                &mut session_remote,
                installation,
                ViewerRequest {
                    offer: &offer_remote,
                    input: &input_remote,
                    binding: &binding_remote,
                    extension: None,
                    locator: None,
                    read: |_, _| Ok(b"IRISX\nREMOTE-CARD-1".to_vec()),
                },
            )
            .err(),
        Some(ErrorCode::Denied)
    );

    // 8. Uninstall -> selection retired and offers empty
    installer.store.uninstall(&selected).unwrap();
    assert!(index.remove(&owner));
    assert!(!offer_local.current(&index, &selected, &input_local));
    assert!(input_local.offers(&index).is_empty());

    // 9. Recovery via clean re-install of approved 0.0.2
    let archive_v2 = pack_archive(&make_manifest("0.0.2"), Some(&wasm));
    let pkg_v2 =
        installer.approve_and_install("challenge.unknown-cards", "0.0.2", &archive_v2, false);
    let owner_v2 = index.register_installed(&pkg_v2).unwrap();
    let selected_v2 = installer
        .store
        .selected("challenge.unknown-cards")
        .unwrap()
        .unwrap();
    let offer_v2 = input_local.offers(&index).pop().unwrap();
    let mut session_v2 = Session::enabled(owner_v2, scope_local);
    session_v2
        .grant(&index, Requester::User, offer_v2.access(), later())
        .unwrap();
    let binding_v2 = session_v2.bind(&index, offer_v2.access()).unwrap();
    let local_copy_v2 = local_bytes;
    let pending_v2 = runner
        .submit_viewer(
            &index,
            &mut session_v2,
            (
                installer.store.clone(),
                selected_v2.clone(),
                installer.trust.clone(),
            ),
            ViewerRequest {
                offer: &offer_v2,
                input: &input_local,
                binding: &binding_v2,
                extension: None,
                locator: None,
                read: move |offset, len| {
                    let start = offset as usize;
                    Ok(local_copy_v2[start..start + len].to_vec())
                },
            },
        )
        .unwrap();
    let recovered = wait_ready(pending_v2)
        .unwrap()
        .finish_viewer(
            &index,
            &mut session_v2,
            &selected_v2,
            &offer_v2,
            &input_local,
        )
        .unwrap();
    assert!(matches!(
        recovered,
        ViewerResult::Display { text, locator, .. } if text == "Local card page 1" && locator == "card-1"
    ));

    drop(installer);

    // 10. All 5 frozen inputs remain byte-identical!
    let after_hashes: Vec<String> = frozen_paths
        .iter()
        .map(|rel| sha256_hex(&fs::read(root_repo.join(rel)).unwrap()))
        .collect();
    assert_eq!(
        before_hashes, after_hashes,
        "M3-2j frozen inputs must remain unchanged"
    );
}

#[test]
fn m3_3f_rollback_refuses_revoked_or_tampered_prior_version_and_preserves_revocations() {
    let installer = LocalInstaller::new("m3-3f", [91; 32]);

    let make = |version: &str| {
        let manifest = serde_json::json!({
            "id": "community.rollback",
            "name": "Rollback Guard",
            "version": version,
            "api_version": "0.0.9",
            "protocol": 2,
            "abi": 2,
            "entry": null,
            "preset": {"name": "Base"}
        })
        .to_string()
        .into_bytes();
        pack_archive(&manifest, None)
    };
    let v1 = make("0.0.1");
    let v2 = make("0.0.2");

    installer.approve_and_install("community.rollback", "0.0.1", &v1, true);
    installer.approve_and_install("community.rollback", "0.0.2", &v2, false);

    // Revoking prior version 0.0.1 blocks rollback even when allow_rollback was true.
    installer
        .trust
        .revoke_version("community.rollback", "0.0.1");
    assert_eq!(
        installer
            .store
            .review_rollback("community.rollback", &installer.trust)
            .err(),
        Some(InstallError::Revoked)
    );
    // Current 0.0.2 remains selected and revocation remains enforced on retry.
    assert_eq!(
        installer
            .store
            .selected("community.rollback")
            .unwrap()
            .unwrap()
            .version(),
        "0.0.2"
    );
    assert_eq!(
        installer
            .store
            .review_rollback("community.rollback", &installer.trust)
            .err(),
        Some(InstallError::Revoked)
    );

    // Now test tampered retained prior archive fails rollback closed.
    let installer2 = LocalInstaller::new("m3-3f-tamper", [92; 32]);
    let pkg1 = installer2.approve_and_install("community.rollback", "0.0.1", &v1, true);
    installer2.approve_and_install("community.rollback", "0.0.2", &v2, false);
    let retained_v1 = installer2
        .root
        .join("store")
        .join(hex_encode(&pkg1.sha256()))
        .join("package.irisplugin");
    fs::write(&retained_v1, b"tampered-prior-bytes").unwrap();
    assert!(matches!(
        installer2
            .store
            .review_rollback("community.rollback", &installer2.trust),
        Err(InstallError::Untrusted)
    ));
}
