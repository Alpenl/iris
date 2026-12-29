//! Synthetic community release for an isolated desktop exercise. Export only
//! on an explicit --ignored run with IRIS_WASM_FIXTURE_DIR set to a fresh,
//! private child of the process temporary directory. Keep trust/ separate
//! from release/ when copying both to the initialized development profile.
#[path = "wasm/learning.rs"]
mod learning;
#[path = "wasm/playback/fixture.rs"]
mod playback;

use iris_api::v2::{Capability, HostCommand, pack};
use iris_base::{
    fs_util::{is_symlink_or_reparse, new_file::NewFile},
    text::hex_encode,
};
use iris_plugin_host::{
    ProfileMode,
    catalog::{LocalApproval, LocalTrust},
    grants::{Access, Requester, Scope},
    install::{InstallError, InstallStore, inspect_archive},
    manifest::ManifestIndex,
    runtime::Runtime,
    wasm::Executor,
};
use ring::{
    digest::{SHA256, digest},
    rand::{SecureRandom, SystemRandom},
    signature::{Ed25519KeyPair, KeyPair},
};
use std::{
    env, fs,
    io::{self, Cursor, ErrorKind, Write},
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use zip::{ZipWriter, write::SimpleFileOptions};

const ID: &str = "demo.notice";
const VERSION: &str = "0.0.1";
const REPOSITORY: &str = "offline/notice-fixture";
const NOTICE: &str = r#"{"ok":[{"command":"show_toast","message":"Offline Wasm notice"}]}"#;

fn archive() -> Vec<u8> {
    let manifest = serde_json::json!({
        "id": ID, "version": VERSION, "name": "Offline notice", "api_version": "0.0.9",
        "protocol": 2, "abi": 2, "entry": "plugin.wasm", "permissions": ["notifications"],
        "commands": [{"id": "show", "title": "Show notice"}]
    });
    let output = pack(64, NOTICE.len() as u32);
    let wasm = wat::parse_str(format!(
        r#"(module
        (memory (export "memory") 1)
        (data (i32.const 64) {NOTICE:?})
        (func (export "iris_abi_version") (result i32) i32.const 2)
        (func (export "iris_alloc") (param i32) (result i32) i32.const 4096)
        (func (export "iris_dealloc") (param i32 i32))
        (func (export "iris_on_event") (param i32 i32) (result i64) i64.const {output}))"#
    ))
    .unwrap();
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    zip.start_file("plugin.json", SimpleFileOptions::default())
        .unwrap();
    zip.write_all(manifest.to_string().as_bytes()).unwrap();
    zip.start_file("plugin.wasm", SimpleFileOptions::default())
        .unwrap();
    zip.write_all(&wasm).unwrap();
    zip.finish().unwrap().into_inner()
}

fn sign(sums: &[u8]) -> ([u8; 32], [u8; 64]) {
    // Only the public key and detached signature leave this function.
    let private = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).unwrap();
    let key = Ed25519KeyPair::from_pkcs8(private.as_ref()).unwrap();
    (
        key.public_key().as_ref().try_into().unwrap(),
        key.sign(sums).as_ref().try_into().unwrap(),
    )
}

fn private_dir(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new().mode(0o700).create(path)
    }
    #[cfg(not(unix))]
    fs::create_dir(path)
}

fn output_dir(selected: &Path) -> io::Result<PathBuf> {
    let temp = env::temp_dir();
    let root = temp.canonicalize()?;
    let parent = selected.parent().ok_or(ErrorKind::InvalidInput)?;
    if !selected.is_absolute() || (parent != temp && parent != root) {
        return Err(ErrorKind::InvalidInput.into());
    }
    let path = root.join(selected.file_name().ok_or(ErrorKind::InvalidInput)?);
    let metadata = path.symlink_metadata()?;
    if !metadata.is_dir() || is_symlink_or_reparse(&metadata) {
        return Err(ErrorKind::InvalidInput.into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o777 != 0o700 {
            return Err(ErrorKind::PermissionDenied.into());
        }
    }
    if path.read_dir()?.next().is_some() {
        return Err(ErrorKind::AlreadyExists.into());
    }
    Ok(path)
}

fn publish(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut file = NewFile::selected(path)?.stage(bytes.len() as u64, None)?;
    file.append(bytes)?;
    file.publish(|| true)?;
    Ok(())
}

fn export(selected: &Path) -> io::Result<LocalApproval> {
    let root = output_dir(selected)?;
    let bytes = archive();
    let manifest = inspect_archive(&bytes).unwrap();
    assert_eq!(manifest.id, ID);
    assert_eq!(manifest.permissions, [Capability::Notifications]);
    export_release(&root, &bytes, ID, REPOSITORY)
}

fn export_release(
    root: &Path,
    bytes: &[u8],
    id: &str,
    repository: &str,
) -> io::Result<LocalApproval> {
    let sha256: [u8; 32] = digest(&SHA256, bytes).as_ref().try_into().unwrap();
    let name = format!("{id}-v{VERSION}.irisplugin");
    let sums = format!("{}  {name}\n", hex_encode(&sha256));
    let (public_key, signature) = sign(sums.as_bytes());
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let scope = LocalApproval {
        public_key,
        repository: repository.into(),
        plugin_id: id.into(),
        version: VERSION.into(),
        sha256,
        host_version: env!("CARGO_PKG_VERSION").into(),
        approved_at: UNIX_EPOCH + Duration::from_secs(now),
        valid_until: UNIX_EPOCH + Duration::from_secs(now + 3600),
        allow_rollback: false,
    };
    LocalTrust::default()
        .approve(scope.clone(), sums.as_bytes(), &signature)
        .unwrap();
    let approval = serde_json::json!({
        "public_key": scope.public_key, "repository": scope.repository,
        "plugin_id": scope.plugin_id, "version": scope.version, "sha256": scope.sha256,
        "host_version": scope.host_version, "approved_at": now, "valid_until": now + 3600
    });
    let release = root.join("release");
    let trust = root.join("trust");
    private_dir(&release)?;
    private_dir(&trust)?;
    publish(&release.join(name), bytes)?;
    publish(&release.join("SHA256SUMS"), sums.as_bytes())?;
    publish(&release.join("SHA256SUMS.sig"), &signature)?;
    publish(
        &trust.join("approval.json"),
        approval.to_string().as_bytes(),
    )?;
    Ok(scope)
}

#[test]
#[ignore = "manual offline desktop exercise in a freshly created private temporary directory"]
fn install_wasm_fixture() {
    let path = env::var_os("IRIS_WASM_FIXTURE_DIR").expect("set IRIS_WASM_FIXTURE_DIR explicitly");
    export(Path::new(&path)).expect("expected an empty private directory under the temp root");
}

/// Two independently signed inert consumers for the desktop model exercise.
/// No guest code is invoked: the CPU weights and PCM belong to the local host.
#[test]
#[ignore = "requires an empty private IRIS_JOBS_FIXTURE_DIR under the temporary directory"]
fn install_jobs_pair() {
    let output = env::var_os("IRIS_JOBS_FIXTURE_DIR").expect("set IRIS_JOBS_FIXTURE_DIR");
    let root = output_dir(Path::new(&output)).expect("empty private directory under temp");
    for id in ["sample.model-a", "sample.model-b"] {
        let folder = root.join(id);
        private_dir(&folder).unwrap();
        let manifest = serde_json::json!({
            "id": id, "name":"Local model exercise", "version":VERSION,
            "api_version":"0.0.9", "protocol":2, "abi":2, "entry":"plugin.wasm",
            "permissions":["read_state","read_media_audio"]
        });
        let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
        zip.start_file("plugin.json", SimpleFileOptions::default())
            .unwrap();
        zip.write_all(manifest.to_string().as_bytes()).unwrap();
        zip.start_file("plugin.wasm", SimpleFileOptions::default())
            .unwrap();
        zip.write_all(b"\0asm\x01\0\0\0").unwrap();
        let bytes = zip.finish().unwrap().into_inner();
        let checked = inspect_archive(&bytes).unwrap();
        assert_eq!(checked.id, id);
        assert_eq!(
            checked.permissions,
            [Capability::ReadState, Capability::ReadMediaAudio]
        );
        export_release(&folder, &bytes, id, "offline/jobs-fixture").unwrap();
    }
}

#[test]
#[ignore = "requires one SDK learning package, both reviewed digests and a fresh private directory"]
fn install_learning_fixture() {
    learning::export();
}

/// Only the explicitly selected example archive may use this exercise.
/// Sign its exact reviewed bytes. Never rebuild or modify its Wasm payload.
#[test]
#[ignore = "requires the SDK culling package, expected digest and an empty private temporary directory"]
fn install_culling_fixture() {
    let input =
        PathBuf::from(env::var_os("IRIS_CULLING_PACKAGE").expect("set IRIS_CULLING_PACKAGE"));
    let expected = env::var("IRIS_CULLING_SHA256").expect("set IRIS_CULLING_SHA256");
    let output = env::var_os("IRIS_CULLING_FIXTURE_DIR").expect("set IRIS_CULLING_FIXTURE_DIR");
    let root = output_dir(Path::new(&output)).expect("empty private directory under temp");
    let (bytes, stamp) =
        iris_base::fs_util::read_stamped_file_bounded(&input, iris_api::PACKAGE_LIMIT)
            .unwrap()
            .expect("existing SDK example");
    assert_eq!(
        hex_encode(digest(&SHA256, &bytes).as_ref()),
        expected.to_ascii_lowercase()
    );
    let manifest = inspect_archive(&bytes).unwrap();
    assert_eq!(manifest.id, "example.culling");
    assert_eq!(manifest.version, VERSION);
    assert_eq!(manifest.entry.as_deref(), Some("plugin.wasm"));
    assert_eq!(
        manifest.permissions,
        [Capability::UiModal, Capability::Annotations]
    );
    assert!(manifest.dependencies.is_empty());
    assert!(
        matches!(manifest.commands.as_slice(), [c] if c.id == iris_plugin_host::runner::PHOTO_COMPARE)
    );
    iris_base::fs_util::FileStamp::verify(&input, Some(&stamp)).unwrap();
    export_release(&root, &bytes, &manifest.id, "offline/culling-fixture").unwrap();
}

/// The digest must be provided separately from the selected archive. No
/// author-supplied approval or key is read from the delivery directory.
#[test]
#[ignore = "requires the SDK viewer package, expected digest and an empty private temporary directory"]
fn install_viewer_fixture() {
    install_viewer(
        "example.viewer",
        include_bytes!("../../iris-plugin-sdk/examples/viewer/plugin.json"),
    );
}

#[test]
#[ignore = "requires the controlled Leaf package, expected digest and an empty private temporary directory"]
fn install_leaf_viewer_fixture() {
    install_viewer(
        "studio.leaf",
        br#"{
            "id": "studio.leaf", "name": "Leaf cards", "version": "0.0.1",
            "api_version": "0.0.10", "protocol": 2, "abi": 2, "entry": "plugin.wasm",
            "permissions": ["read_selected_resource"],
            "viewer": {"experiment": 1, "magic_hex": "4c454146310a"}
        }"#,
    );
}

fn install_viewer(id: &str, expected_manifest: &[u8]) {
    let input = PathBuf::from(
        env::var_os("IRIS_VIEWER_FIXTURE_PACKAGE").expect("set IRIS_VIEWER_FIXTURE_PACKAGE"),
    );
    let expected = env::var("IRIS_VIEWER_SHA256").expect("set IRIS_VIEWER_SHA256");
    let output = env::var_os("IRIS_WASM_FIXTURE_DIR").expect("set IRIS_WASM_FIXTURE_DIR");
    let root = output_dir(Path::new(&output)).expect("empty private directory under temp");
    let (bytes, stamp) =
        iris_base::fs_util::read_stamped_file_bounded(&input, iris_api::PACKAGE_LIMIT)
            .unwrap()
            .expect("existing viewer fixture");
    assert_eq!(
        hex_encode(digest(&SHA256, &bytes).as_ref()),
        expected.to_ascii_lowercase()
    );
    let manifest = inspect_archive(&bytes).unwrap();
    let example = iris_plugin_host::manifest::parse_manifest(expected_manifest).unwrap();
    assert_eq!(manifest.id, id);
    assert_eq!(manifest.version, VERSION);
    assert_eq!(manifest.permissions, [Capability::ReadSelectedResource]);
    assert!(manifest.commands.is_empty() && manifest.dependencies.is_empty());
    assert!(manifest.supports_viewer());
    assert_eq!(
        serde_json::to_value(&manifest).unwrap(),
        serde_json::to_value(example).unwrap()
    );
    iris_base::fs_util::FileStamp::verify(&input, Some(&stamp)).unwrap();
    export_release(&root, &bytes, &manifest.id, "offline/viewer-fixture").unwrap();
}

// Only test-owned scratch directories are removed. The manual export never
// adopts the caller's directory for cleanup.
struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        let mut nonce = [0; 16];
        SystemRandom::new().fill(&mut nonce).unwrap();
        let root = env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(format!("iris-notice-{}", hex_encode(&nonce)));
        private_dir(&root).unwrap();
        Self(root)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

#[test]
fn export_rejects_reuse_and_uncontrolled_destinations() {
    let scratch = Scratch::new();
    assert!(output_dir(Path::new("relative")).is_err());
    assert!(output_dir(&env::temp_dir()).is_err());
    assert!(output_dir(&scratch.0.join("..").join("elsewhere")).is_err());
    let keep = scratch.0.join("keep");
    fs::write(&keep, b"original").unwrap();
    assert!(matches!(export(&scratch.0), Err(e) if e.kind() == ErrorKind::AlreadyExists));
    assert_eq!(fs::read(keep).unwrap(), b"original");
    assert_eq!(scratch.0.read_dir().unwrap().count(), 1);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let empty = Scratch::new();
        let alias = scratch.0.with_extension("link");
        std::os::unix::fs::symlink(&empty.0, &alias).unwrap();
        let result = output_dir(&alias);
        fs::remove_file(alias).unwrap();
        assert!(result.is_err());
        fs::set_permissions(&empty.0, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(
            output_dir(&empty.0).unwrap_err().kind(),
            ErrorKind::PermissionDenied
        );
    }
}

#[test]
fn signed_fixture_requires_the_right_author_and_a_separate_notification_grant() {
    let scratch = Scratch::new();
    let root = &scratch.0;
    let scope = export(root).unwrap();
    let release = root.join("release");
    let archive = release.join("demo.notice-v0.0.1.irisplugin");
    let sums = fs::read(release.join("SHA256SUMS")).unwrap();
    let signature = fs::read(release.join("SHA256SUMS.sig")).unwrap();
    let approval: serde_json::Value =
        serde_json::from_slice(&fs::read(root.join("trust/approval.json")).unwrap()).unwrap();
    assert_eq!(approval.as_object().unwrap().len(), 8);
    assert_eq!(approval["repository"], REPOSITORY);
    assert_eq!(approval["plugin_id"], ID);
    assert_eq!(approval["version"], VERSION);
    assert_eq!(approval["host_version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(approval["public_key"], serde_json::json!(scope.public_key));
    assert_eq!(approval["sha256"], serde_json::json!(scope.sha256));
    assert_eq!(
        approval["valid_until"].as_u64().unwrap() - approval["approved_at"].as_u64().unwrap(),
        3600
    );
    assert_eq!(release.read_dir().unwrap().count(), 3);
    assert_eq!(root.join("trust").read_dir().unwrap().count(), 1);
    let store_path = root.join("store");
    private_dir(&store_path).unwrap();
    let store = InstallStore::open(&store_path, ProfileMode::Normal).unwrap();
    let trust = LocalTrust::default();
    trust.restore_revocations(&store).unwrap();
    let mut other = scope.clone();
    other.public_key = sign(&sums).0;
    assert_ne!(other.public_key, scope.public_key);
    assert_eq!(
        trust.approve_local(other, &release),
        Err(InstallError::Untrusted)
    );
    assert!(matches!(
        store.review(&archive, &trust),
        Err(InstallError::Untrusted)
    ));
    assert_eq!(signature.len(), 64);
    trust.approve_local(scope.clone(), &release).unwrap();
    let review = store.review(&archive, &trust).unwrap();
    assert_eq!(
        trust.review_window(&review).unwrap(),
        (scope.approved_at, scope.valid_until)
    );
    assert!(!review.source().official);
    let package = store.install(review, &trust).unwrap();
    let mut index = ManifestIndex::default();
    let owner = index.register_installed(&package).unwrap();
    let view = Scope::normal(1, 2, 3, 0);
    let mut runtime = Runtime::enabled(owner, view);
    let access = Access::local(Capability::Notifications, Requester::User, 2, 1);
    assert!(runtime.session().bind(&index, access).is_err());
    let deadline = Instant::now() + Duration::from_secs(60);
    let grant = runtime
        .grant(&index, Requester::User, access, deadline)
        .unwrap();
    let invocation = runtime
        .command(&index, "show", &grant, view, access, deadline)
        .unwrap();
    let mut executor = Executor::new().unwrap();
    let result = executor.preview_notifications(&package, &trust, invocation);
    let message = runtime
        .finish(&index, result, view, access, |commands| {
            let [HostCommand::ShowToast { message }] = commands else {
                panic!("expected one notification");
            };
            message.clone()
        })
        .unwrap();
    assert_eq!(message, "Offline Wasm notice");
    trust.revoke_version(ID, VERSION);
    trust.persist_revocations(&store).unwrap();
    store
        .uninstall(&store.selected(ID).unwrap().unwrap())
        .unwrap();
    let restarted = LocalTrust::default();
    let store = InstallStore::open(&store_path, ProfileMode::Normal).unwrap();
    restarted.restore_revocations(&store).unwrap();
    assert_eq!(
        restarted.approve_local(scope, &release),
        Err(InstallError::Revoked)
    );
    assert!(matches!(
        store.review(&archive, &restarted),
        Err(InstallError::Revoked)
    ));
    assert!(store.selected(ID).unwrap().is_none());
}
