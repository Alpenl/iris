use super::{
    PluginHost, WindowSession, catalog_item_from_source_entry,
    installation::{Approval, Installed, Installer},
    ledger::Ledger,
    package::{Package, Provenance},
    runtime::{Control, Resources, Setup},
};
use iris_api::v2::{Capability, ErrorCode, NetworkDeclaration};
use iris_api::{SourceEntryKind, StreamVariant, v2::WireU64, v2::source::SourceEntry};
use iris_base::rt::CancelToken;
use iris_core::catalog::CatalogItemKind;
use iris_core::library::Kind;
use iris_core::media_uri::MediaUri;
use iris_core::vault::CredentialVault;
use std::{
    collections::BTreeSet,
    io::{Cursor, Write},
    path::{Path, PathBuf},
    sync::Arc,
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant},
};
use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

mod fuzz;
mod guest_contracts;
mod lifecycle_and_safe_mode;
mod subtitle_transfer_e2e;
mod wat_abi;

#[test]
fn byte_counter_and_encoder_share_exact_limits_and_errors() {
    use iris_core::bounded_json::encode;
    let compare = |value: &str, limit| {
        assert_eq!(
            super::json_len(value, limit),
            encode(&value, limit)
                .map(|v| v.len())
                .map_err(super::json_error)
        );
    };
    for value in ["\0\0".into(), "章\n\\🔥\"".repeat(4096), String::new()] {
        let n = serde_json::to_vec(&value).unwrap().len();
        compare(&value, n);
        compare(&value, n - 1);
    }
    let bad_key = std::collections::BTreeMap::from([([1, 2], ())]);
    assert_eq!(
        super::json_len(&bad_key, 1024),
        Err(ErrorCode::InvalidArgument)
    );
    assert_eq!(
        encode(&bad_key, 1024).map_err(super::json_error),
        Err(ErrorCode::InvalidArgument)
    );
}

struct TestDir(PathBuf);

impl TestDir {
    #[track_caller]
    fn open_window(&self) -> (PluginHost, WindowSession) {
        let host = PluginHost::open_in(&self.0, CredentialVault::in_memory(), &[], false).unwrap();
        let (window, _) = host.open_window(&[], "dark");
        (host, window)
    }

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
        let dir = std::env::temp_dir().join(format!("iris-{label}-{}-{id}", std::process::id()));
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
fn shutdown_window(host: &PluginHost, window: WindowSession) {
    window.shutdown();
    drop(window);
    host.shutdown();
}

#[track_caller]
fn until(mut condition: impl FnMut() -> bool, timeout: Duration) {
    let end = Instant::now() + timeout;
    while !condition() {
        assert!(Instant::now() < end, "condition timed out");
        std::thread::sleep(Duration::from_millis(5));
    }
}

pub(crate) fn esc_wat_bytes(s: &str) -> String {
    s.bytes().map(|b| format!("\\{b:02x}")).collect()
}

fn zip_entries(entries: &[(&str, &[u8])]) -> Vec<u8> {
    write_zip(
        entries,
        SimpleFileOptions::default().compression_method(CompressionMethod::Stored),
    )
}

fn write_zip(entries: &[(&str, &[u8])], opts: SimpleFileOptions) -> Vec<u8> {
    let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
    for (name, bytes) in entries {
        writer.start_file(*name, opts).unwrap();
        writer.write_all(bytes).unwrap();
    }
    writer.finish().unwrap().into_inner()
}

fn wasm_archive(manifest: &impl serde::Serialize, wasm: &[u8]) -> Vec<u8> {
    zip_entries(&[
        ("plugin.json", &serde_json::to_vec(manifest).unwrap()),
        ("plugin.wasm", wasm),
    ])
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

impl Setup {
    pub(crate) fn for_test_dir(root: &Path) -> Self {
        Self {
            resources: Resources::new().unwrap(),
            state_directory: root.join("state"),
            temporary_directory: root.join("temp"),
            vault: CredentialVault::in_memory(),
            wake: Arc::new(|| {}),
        }
    }
}

// Runtime tests also need deliberately unsupported manifests. Keep archive
// construction separate from Control::load so they can assert the exact error.
pub(crate) struct ControlFixture {
    pub(crate) root: PathBuf,
    pub(crate) installer: Installer,
    pub(crate) installed: Installed,
    pub(crate) setup: Setup,
}

impl ControlFixture {
    pub(crate) fn archive(manifest: &[u8], wasm: &[u8]) -> Vec<u8> {
        write_zip(
            &[("plugin.json", manifest), ("plugin.wasm", wasm)],
            SimpleFileOptions::default(),
        )
    }

    #[track_caller]
    pub(crate) fn install(
        root: PathBuf,
        manifest: &serde_json::Value,
        wasm: &[u8],
        grants: Vec<Capability>,
        installer: fn(&Path, Ledger) -> Installer,
    ) -> Self {
        let setup = Setup::for_test_dir(&root);
        let mut installer = installer(&root, setup.resources.ledger.clone());
        let installed = Self::install_module(&mut installer, manifest, wasm, grants);
        Self {
            root,
            installer,
            installed,
            setup,
        }
    }

    #[track_caller]
    pub(crate) fn install_module(
        installer: &mut Installer,
        manifest: &serde_json::Value,
        wasm: &[u8],
        grants: Vec<Capability>,
    ) -> Installed {
        let bytes = Self::archive(&serde_json::to_vec(manifest).unwrap(), wasm);
        let digest = Package::from_zip(&bytes, Provenance::User).unwrap().digest;
        installer
            .install(
                &bytes,
                Approval {
                    digest,
                    grants: grants.into_iter().collect(),
                    network: NetworkDeclaration::default(),
                    local_files: vec![],
                    subtitle_transfer: None,
                    previous: None,
                },
            )
            .unwrap()
    }

    pub(crate) fn try_load(&self) -> Result<Control, ErrorCode> {
        Control::load(
            &self.installer,
            self.installed.clone(),
            self.setup.clone(),
            &CancelToken::new(),
        )
    }

    #[track_caller]
    pub(crate) fn load(&self) -> Control {
        self.try_load().unwrap()
    }
}

impl Drop for ControlFixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

#[test]
fn catalog_item_maps_v2_source_entry_fields() {
    let entry = SourceEntry {
        playback_id: None,
        details: None,
        id: "ep1".into(),
        name: "Episode 1".into(),
        kind: SourceEntryKind::Video,
        size: Some(WireU64(4096)),
        modified_secs: Some(WireU64(1_700_000_000)),
        duration: Some(123.5),
        subtitle: Some("1080p".into()),
        variants: vec![StreamVariant {
            id: "hd".into(),
            label: "HD".into(),
        }],
        thumbnail: None,
        badge: None,
        description: None,
        watched_ratio: None,
        actions: Vec::new(),
        playable_folder: false,
    };
    let item = catalog_item_from_source_entry("iris.webdav", "nas", &entry);
    assert_eq!(
        item.uri,
        MediaUri::Plugin {
            plugin_id: "iris.webdav".into(),
            source_id: "nas".into(),
            entry_id: "ep1".into(),
        }
    );
    assert_eq!(item.kind, CatalogItemKind::Media(Kind::Video));
    assert_eq!(item.size, 4096);
    assert_eq!(item.modified_secs, 1_700_000_000);
    assert_eq!(item.duration, Some(123.5));
    assert_eq!(item.variants.len(), 1);
}
