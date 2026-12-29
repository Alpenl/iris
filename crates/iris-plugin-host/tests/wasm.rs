//! Real Pulley execution, ZIP installation and Session/Runtime checks.
//! Only the external release decision is substituted in this test. The
//! checked-in guides archive is pinned to a0453e73, never recompiled here.
#[path = "wasm/playback.rs"]
mod playback;

use iris_api::v2::{Capability, ErrorCode, HostCommand, pack};
use iris_base::text::hex_encode;
use iris_core::ProfileMode;
use iris_plugin_host::{
    grants::{Access, Binding, Requester, Scope},
    install::{
        InstallError, InstallStore, InstalledPackage, ReleaseVerifier, VerifiedRelease,
        VerifiedSource, inspect_archive,
    },
    manifest::ManifestIndex,
    runtime::{Invocation, Runtime},
    wasm::Executor,
};
use ring::digest::{SHA256, digest};
use std::{
    fs,
    io::{Cursor, Write},
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant, SystemTime},
};
use zip::{ZipWriter, write::SimpleFileOptions};

const GUIDES_SHA: &str = "130781f47abda8590c5661e030d3a5bfb66bb3dcb86412d14175a6e98a2b78aa";
const VIEW: Scope = Scope::normal(7, 8, 9, 0);

struct Fixture {
    path: PathBuf,
    release: VerifiedRelease,
    revoked: bool,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.path).unwrap();
    }
}

impl ReleaseVerifier for Fixture {
    fn verify(&self, id: &str, version: &str) -> Result<VerifiedRelease, InstallError> {
        if self.revoked || self.release.plugin_id != id || self.release.version != version {
            return Err(InstallError::Untrusted);
        }
        Ok(self.release.clone())
    }
}

impl Fixture {
    fn install(bytes: &[u8]) -> (Self, InstalledPackage) {
        static SERIAL: AtomicU64 = AtomicU64::new(1);
        let path = std::env::temp_dir().join(format!(
            "iris-pulley-{}-{}",
            std::process::id(),
            SERIAL.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        let path = path.canonicalize().unwrap();
        let manifest = inspect_archive(bytes).unwrap();
        let sha = digest(&SHA256, bytes);
        let official = hex_encode(sha.as_ref()) == GUIDES_SHA;
        assert_eq!(official, manifest.id == "iris.guides");
        let fixture = Self {
            path,
            revoked: false,
            release: VerifiedRelease {
                plugin_id: manifest.id,
                version: manifest.version,
                sha256: sha.as_ref().try_into().unwrap(),
                source: VerifiedSource {
                    publisher: "fixture".into(),
                    repository: "test/offline".into(),
                    official,
                },
                valid_until: SystemTime::now() + Duration::from_secs(600),
            },
        };
        fs::create_dir(fixture.path.join("store")).unwrap();
        let store = InstallStore::open(&fixture.path.join("store"), ProfileMode::Normal).unwrap();
        let file = fixture.path.join("input.irisplugin");
        fs::write(&file, bytes).unwrap();
        let review = store.review(&file, &fixture).unwrap();
        let package = store.install(review, &fixture).unwrap();
        (fixture, package)
    }
}

fn later() -> Instant {
    Instant::now() + Duration::from_secs(180)
}
fn access() -> Access {
    Access::local(Capability::Notifications, Requester::User, 2, 1)
}
fn enable(package: &InstalledPackage) -> (ManifestIndex, Runtime, Binding) {
    let mut index = ManifestIndex::default();
    let owner = index.register_installed(package).unwrap();
    let mut runtime = Runtime::enabled(owner, VIEW);
    let grant = runtime
        .grant(&index, Requester::User, access(), later())
        .unwrap();
    (index, runtime, grant)
}

fn command(index: &ManifestIndex, runtime: &mut Runtime, grant: &Binding, id: &str) -> Invocation {
    runtime
        .command(index, id, grant, VIEW, access(), later())
        .unwrap()
}

#[test]
fn frozen_guides_thirds_runs_offline_with_only_real_notice_output() {
    let original = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../Resources/Plugins/iris.guides.irisplugin");
    let bytes = fs::read(original).unwrap();
    assert_eq!(hex_encode(digest(&SHA256, &bytes).as_ref()), GUIDES_SHA);
    let (fixture, package) = Fixture::install(&bytes);
    let (index, mut runtime, grant) = enable(&package);
    let mut executor = Executor::new().unwrap();
    let job = command(&index, &mut runtime, &grant, "thirds");
    let result = executor.preview_notifications(&package, &fixture, job);
    runtime
        .finish(&index, result, VIEW, access(), |commands| {
            let messages: Vec<_> = commands
                .iter()
                .map(|command| match command {
                    HostCommand::ShowToast { message } => message,
                    _ => panic!("unexpected effect in notification preview"),
                })
                .collect();
            assert!(messages.iter().any(|message| message.contains("三分线")));
            assert!(messages.iter().any(|message| message.contains("尚未保存")));
        })
        .unwrap();

    // A UI-only response does not constitute a successful notice preview.
    let job = command(&index, &mut runtime, &grant, "settings");
    let result = executor.preview_notifications(&package, &fixture, job);
    assert_eq!(
        runtime.finish(&index, result, VIEW, access(), |_| panic!()),
        Err(ErrorCode::Unsupported)
    );
}

fn probe(name: &str, reply: &str) -> Vec<u8> {
    probe_with_body(name, reply, "")
}

fn probe_with_body(name: &str, reply: &str, extra: &str) -> Vec<u8> {
    use std::fmt::Write as _;
    let mut data = String::new();
    for byte in reply.as_bytes() {
        write!(data, "\\{byte:02x}").unwrap();
    }
    let result = pack(4096, reply.len() as u32);
    let module = wat::parse_str(format!(
        r#"(module
        (memory (export "memory") 1)
        (data (i32.const 4096) "{data}")
        (func (export "iris_abi_version") (result i32) i32.const 2)
        (func (export "iris_alloc") (param i32) (result i32) i32.const 64)
        (func (export "iris_dealloc") (param i32 i32))
        (func (export "iris_on_event") (param i32 i32) (result i64) {extra} i64.const {result}))"#
    ))
    .unwrap();
    let manifest = serde_json::json!({"id":"probe.test","name":name,"version":"0.0.1",
        "api_version":"0.0.9","entry":"plugin.wasm","protocol":2,"abi":2,
        "commands":[{"id":"show","title":"Show"}],"permissions":["notifications","ui_overlay"]});
    archive(&manifest, &module)
}

fn archive(manifest: &serde_json::Value, module: &[u8]) -> Vec<u8> {
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    zip.start_file("plugin.json", SimpleFileOptions::default())
        .unwrap();
    zip.write_all(manifest.to_string().as_bytes()).unwrap();
    zip.start_file("plugin.wasm", SimpleFileOptions::default())
        .unwrap();
    zip.write_all(module).unwrap();
    zip.finish().unwrap().into_inner()
}

#[test]
fn guest_state_is_scoped_to_one_grant_and_previews_start_clean() {
    let notice = r#"{"ok":[{"command":"show_toast","message":"0"}]}"#;
    let ptr = 4096 + notice.find('0').unwrap();
    let increment =
        format!("i32.const {ptr} i32.const {ptr} i32.load8_u i32.const 1 i32.add i32.store8");
    let (fixture, package) = Fixture::install(&probe_with_body("Counter", notice, &increment));
    let (index, mut runtime, mut grant) = enable(&package);
    let mut executor = Executor::new().unwrap();
    for (reissue, preview, expected) in [
        (false, false, "1"),
        (false, false, "2"),
        (true, false, "1"),
        (false, true, "1"),
        (false, true, "1"),
    ] {
        if reissue {
            grant = runtime
                .grant(&index, Requester::User, access(), later())
                .unwrap();
        }
        let job = command(&index, &mut runtime, &grant, "show");
        let result = if preview {
            executor.preview_notifications(&package, &fixture, job)
        } else {
            executor.execute(&package, &fixture, job)
        };
        runtime
            .finish(&index, result, VIEW, access(), |reply| {
                assert!(
                    matches!(reply, [HostCommand::ShowToast { message }] if message == expected)
                );
            })
            .unwrap();
    }
}

#[test]
fn command_requires_matching_release_current_grant_and_running_worker() {
    let notice = r#"{"ok":[{"command":"show_toast","message":"ok"}]}"#;
    let (mut fixture, package) = Fixture::install(&probe("One", notice));
    let (index, mut runtime, grant) = enable(&package);
    let mut executor = Executor::new().unwrap();
    let (other, different) = Fixture::install(&probe("Different", notice));
    let job = command(&index, &mut runtime, &grant, "show");
    let result = executor.execute(&different, &other, job);
    assert_eq!(
        runtime.finish(&index, result, VIEW, access(), |_| panic!()),
        Err(ErrorCode::StaleHandle)
    );

    // The declaration bytes and version are identical. Only the approved
    // executable payload and installation differ.
    let (alternate, changed) = Fixture::install(&probe("One", r#"{"ok":[]}"#));
    let job = command(&index, &mut runtime, &grant, "show");
    assert_eq!(package.manifest_bytes(), changed.manifest_bytes());
    let result = executor.execute(&changed, &alternate, job);
    assert_eq!(
        runtime.finish(&index, result, VIEW, access(), |_| panic!()),
        Err(ErrorCode::StaleHandle)
    );

    let job = command(&index, &mut runtime, &grant, "show");
    let result = executor.execute(&package, &fixture, job);
    runtime
        .finish(&index, result, VIEW, access(), |reply| {
            assert!(matches!(reply, [HostCommand::ShowToast { message }] if message == "ok"));
        })
        .unwrap();
    let job = command(&index, &mut runtime, &grant, "show");
    let result = executor.execute(&package, &fixture, job);
    runtime.revoke(Capability::Notifications);
    assert!(
        runtime
            .finish(&index, result, VIEW, access(), |_| panic!())
            .is_err()
    );

    let fresh = runtime
        .grant(&index, Requester::User, access(), later())
        .unwrap();
    let job = command(&index, &mut runtime, &fresh, "show");
    fixture.revoked = true;
    let result = executor.execute(&package, &fixture, job);
    assert_eq!(
        runtime.finish(&index, result, VIEW, access(), |_| panic!()),
        Err(ErrorCode::Denied)
    );
    fixture.revoked = false;
    let job = command(&index, &mut runtime, &fresh, "show");
    executor.shutdown();
    let result = executor.execute(&package, &fixture, job);
    assert_eq!(
        runtime.finish(&index, result, VIEW, access(), |_| panic!()),
        Err(ErrorCode::Cancelled)
    );
}

#[test]
fn control_never_discards_unapproved_effects_and_preview_rejects_other_actions() {
    let mut executor = Executor::new().unwrap();
    for (preview, reply, expected) in [
        (
            false,
            r#"{"ok":[{"command":"show_toast","message":"ok"},{"command":"set_overlay","nodes":[]}]}"#,
            ErrorCode::Denied,
        ),
        (
            true,
            r#"{"ok":[{"command":"show_toast","message":"ok"},{"command":"toggle_fullscreen"}]}"#,
            ErrorCode::Denied,
        ),
        (
            false,
            r#"{"ok":[{"command":"show_toast","message":"ok","extra":42}]}"#,
            ErrorCode::InvalidArgument,
        ),
        (true, "not a reply", ErrorCode::InvalidArgument),
    ] {
        let (fixture, package) = Fixture::install(&probe("One", reply));
        let (index, mut runtime, grant) = enable(&package);
        let job = command(&index, &mut runtime, &grant, "show");
        let result = if preview {
            executor.preview_notifications(&package, &fixture, job)
        } else {
            executor.execute(&package, &fixture, job)
        };
        assert_eq!(
            runtime.finish(&index, result, VIEW, access(), |_| panic!()),
            Err(expected)
        );
    }
}
