//! Offline filesystem checks. The fixture replaces only the publisher's trust service.
//! ZIP decoding, manifest validation, hashing and all filesystem operations are real.
use iris_base::text::hex_encode;
use iris_core::ProfileMode;
use iris_plugin_host::install::{
    InstallError, InstallStore, ReleaseVerifier, VerifiedRelease, VerifiedSource, inspect_archive,
};
use iris_plugin_host::{
    HostSupport, Unavailable,
    grants::Scope,
    manifest::{ManifestError, ManifestIndex},
    session::Session,
};
use ring::digest::{SHA256, digest};
use std::{
    cell::Cell,
    fs,
    io::{Cursor, Write},
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, SystemTime},
};
use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

const ID: &str = "example.test";
const WASM: &[u8] = b"\0asm\x01\0\0\0";
const READER: &[u8] = include_bytes!("../../../examples/plugins/reading-layout/plugin.json");
const VIEW: &[u8] = include_bytes!("../../../examples/plugins/reading-layout/assets/main.json");

fn package(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    for &(name, content) in files {
        zip.start_file(name, options).unwrap();
        zip.write_all(content).unwrap();
    }
    zip.finish().unwrap().into_inner()
}

fn plugin(id: &str, version: &str, permissions: &[&str]) -> Vec<u8> {
    let manifest = serde_json::json!({
        "id": id, "name": "Demo", "version": version, "api_version": "0.0.9",
        "protocol": 2, "abi": 2, "entry": "plugin.wasm", "permissions": permissions,
    });
    package(&[
        ("plugin.json", manifest.to_string().as_bytes()),
        ("plugin.wasm", WASM),
    ])
}

#[test]
fn zip_checks_paths_links_file_identity_and_declared_resources_without_running_code() {
    let original = package(&[("plugin.json", READER), ("assets/main.json", VIEW)]);
    assert_eq!(
        inspect_archive(&original).unwrap().id,
        "example.reading-layout"
    );
    assert!(inspect_archive(&plugin(ID, "0.0.1", &[])).is_ok());
    assert!(inspect_archive(&original[..original.len() - 1]).is_err());
    assert!(inspect_archive(&package(&[("plugin.json", READER)])).is_err());
    assert!(
        inspect_archive(&package(&[
            ("plugin.json", READER),
            ("assets/main.json", b"{}")
        ]))
        .is_err()
    );
    assert!(inspect_archive(&package(&[("plugin.json", b"{}")])).is_err());
    for extra in [
        "../outside",
        "/outside",
        "assets/../escape",
        "assets\\outside",
        "assets/CON.txt",
        "assets/Main.json",
        "assets/main.json/child",
        "plugin.wasm",
        "other",
        "assets/native.dll",
    ] {
        let bytes = package(&[
            ("plugin.json", READER),
            ("assets/main.json", VIEW),
            (extra, b"data"),
        ]);
        assert!(inspect_archive(&bytes).is_err(), "{extra}");
    }
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
    zip.start_file("plugin.json", options).unwrap();
    zip.write_all(READER).unwrap();
    zip.add_symlink("assets/main.json", "../../outside", options)
        .unwrap();
    assert!(inspect_archive(&zip.finish().unwrap().into_inner()).is_err());
}

struct Temp(PathBuf);

impl Temp {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let root = std::env::temp_dir().join(format!(
            "iris-offline-install-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).unwrap();
        fs::create_dir(root.join("store")).unwrap();
        Self(root.canonicalize().unwrap())
    }

    fn store(&self) -> InstallStore {
        InstallStore::open(&self.0.join("store"), ProfileMode::Normal).unwrap()
    }

    fn input(&self, bytes: &[u8]) -> PathBuf {
        let path = self.0.join("input.irisplugin");
        fs::write(&path, bytes).unwrap();
        path
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

struct Fixture {
    releases: Vec<VerifiedRelease>,
    revoked: Cell<Option<&'static str>>,
}

impl Fixture {
    fn new(archives: &[&[u8]]) -> Self {
        let releases = archives
            .iter()
            .map(|bytes| {
                let manifest = inspect_archive(bytes).unwrap();
                VerifiedRelease {
                    plugin_id: manifest.id,
                    version: manifest.version,
                    sha256: digest(&SHA256, bytes).as_ref().try_into().unwrap(),
                    source: VerifiedSource {
                        publisher: "test-author".into(),
                        repository: "owner/repository".into(),
                        official: false,
                    },
                    valid_until: SystemTime::now() + Duration::from_secs(3600),
                }
            })
            .collect();
        Self {
            releases,
            revoked: Cell::new(None),
        }
    }
}

impl ReleaseVerifier for Fixture {
    fn verify(&self, id: &str, version: &str) -> Result<VerifiedRelease, InstallError> {
        if self.revoked.get() == Some(version) {
            return Err(InstallError::Revoked);
        }
        self.releases
            .iter()
            .find(|r| r.plugin_id == id && r.version == version)
            .cloned()
            .ok_or(InstallError::Untrusted)
    }
}

#[test]
fn review_is_read_only_and_neither_the_source_file_nor_authority_can_change() {
    let temp = Temp::new();
    let store = temp.store();
    let original = plugin(ID, "0.0.1", &[]);
    let path = temp.input(&original);
    let mut trust = Fixture::new(&[&original]);
    assert!(store.review(&path, &Fixture::new(&[])).is_err());
    let review = store.review(&path, &trust).unwrap();
    assert_eq!(review.manifest().id, ID);
    assert_eq!(review.size(), original.len());
    assert_eq!(review.source().publisher, "test-author");
    assert_eq!(review.sha256(), trust.releases[0].sha256);
    temp.input(&plugin(ID, "0.0.1", &["read_state"]));
    assert!(store.install(review, &trust).is_err());
    assert!(store.review(&path, &trust).is_err());
    temp.input(&original);
    let review = store.review(&path, &trust).unwrap();
    trust.revoked.set(Some("0.0.1"));
    assert!(matches!(
        store.install(review, &trust),
        Err(InstallError::Revoked)
    ));
    trust.revoked.set(None);
    trust.releases[0].valid_until = SystemTime::UNIX_EPOCH;
    assert!(matches!(
        store.review(&path, &trust),
        Err(InstallError::Expired)
    ));
    assert!(store.current(ID, &trust).unwrap().is_none());
    assert_eq!(fs::read_dir(temp.0.join("store")).unwrap().count(), 0);
}

#[test]
fn pinned_and_replaced_candidates_never_displace_the_installed_version() {
    let temp = Temp::new();
    let store = temp.store();
    let first = plugin(ID, "0.0.1", &[]);
    let second = plugin(ID, "0.0.2", &["read_state"]);
    let mut trust = Fixture::new(&[&first, &second]);
    let path = temp.input(&first);
    let review = store.review(&path, &trust).unwrap();
    let installed = store.install(review, &trust).unwrap();
    assert_eq!(installed.manifest().version, "0.0.1");
    assert_eq!(installed.archive_bytes(), first);
    assert!(!installed.pinned());
    assert!(store.review(&path, &trust).is_err());
    temp.input(&second);
    let stale = store.review(&path, &trust).unwrap();
    store.set_pinned(&installed, true).unwrap();
    let reopened = temp.store();
    let pinned = reopened.current(ID, &trust).unwrap().unwrap();
    assert!(pinned.pinned());
    assert!(matches!(
        reopened.review(&path, &trust),
        Err(InstallError::Pinned)
    ));
    reopened.set_pinned(&pinned, false).unwrap();
    assert!(store.install(stale, &trust).is_err());
    trust.releases[1].source.repository = "different/owner".into();
    assert!(matches!(
        store.review(&path, &trust),
        Err(InstallError::SourceChanged)
    ));
    let swapped = plugin(ID, "0.0.1", &["read_state"]);
    temp.input(&swapped);
    assert!(store.review(&path, &Fixture::new(&[&swapped])).is_err());
    assert_eq!(
        store.current(ID, &trust).unwrap().unwrap().archive_bytes(),
        first
    );
}

#[test]
fn changing_or_reinstalling_a_suspended_selection_never_reactivates_it() {
    let temp = Temp::new();
    let store = temp.store();
    let first = plugin(ID, "0.0.1", &[]);
    let second = plugin(ID, "0.0.2", &["read_state"]);
    let trust = Fixture::new(&[&first, &second]);
    let review = store.review(&temp.input(&first), &trust).unwrap();
    store.install(review, &trust).unwrap();
    let selected = store.selected(ID).unwrap().unwrap();
    store.set_suspended(&selected, true).unwrap();
    let mut index = ManifestIndex::default();
    for step in ["update", "rollback", "reinstall"] {
        let review = match step {
            "update" => store.review(&temp.input(&second), &trust).unwrap(),
            "rollback" => store.review_rollback(ID, &trust).unwrap(),
            _ => {
                store
                    .uninstall(&store.selected(ID).unwrap().unwrap())
                    .unwrap();
                assert!(store.selected(ID).unwrap().is_none());
                store.review(&temp.input(&first), &trust).unwrap()
            }
        };
        let changed = store.install(review, &trust).unwrap();
        let reopened = temp.store();
        let paused = reopened.selected(ID).unwrap().unwrap();
        assert!(paused.suspended(), "{step}");
        assert_eq!(paused.version(), changed.manifest().version);
        assert!(reopened.current(ID, &trust).unwrap().is_none());
        assert!(index.register_installed(&changed).is_err());
        assert!(changed.verify(&trust).is_err());
        let declaration = changed.into_declaration();
        assert!(declaration.verify(&trust).is_err());
        assert!(declaration.register(&mut index, &trust).is_err());
        assert_eq!(index.declarations().len(), 0);
    }
    store
        .set_suspended(&store.selected(ID).unwrap().unwrap(), false)
        .unwrap();
    let active = store.current(ID, &trust).unwrap().unwrap();
    assert_eq!(active.archive_bytes(), first);
    index.register_installed(&active).unwrap();
}

#[test]
fn rollback_reuses_the_previous_directory_only_while_still_trusted() {
    let temp = Temp::new();
    let store = temp.store();
    let first = plugin(ID, "0.0.1", &[]);
    let second = plugin(ID, "0.0.2", &["read_state"]);
    let trust = Fixture::new(&[&first, &second]);
    for bytes in [&first, &second] {
        let review = store.review(&temp.input(bytes), &trust).unwrap();
        store.install(review, &trust).unwrap();
    }
    let work = temp.0.join("user-notes.txt");
    fs::write(&work, b"keep").unwrap();
    let rollback = store.review_rollback(ID, &trust).unwrap();
    assert_eq!(rollback.manifest().version, "0.0.1");
    trust.revoked.set(Some("0.0.1"));
    assert!(store.install(rollback, &trust).is_err());
    assert!(store.review_rollback(ID, &trust).is_err());
    assert_eq!(
        store.current(ID, &trust).unwrap().unwrap().archive_bytes(),
        second
    );
    trust.revoked.set(Some("0.0.2"));
    assert!(store.current(ID, &trust).is_err());
    let rollback = store.review_rollback(ID, &trust).unwrap();
    let restored = store.install(rollback, &trust).unwrap();
    assert_eq!(restored.archive_bytes(), first);
    assert!(store.review_rollback(ID, &trust).is_err());
    assert_eq!(fs::read(work).unwrap(), b"keep");
}

#[test]
fn source_authority_controls_reserved_names_and_read_only_profiles_never_write() {
    let temp = Temp::new();
    let bytes = plugin("iris.demo", "0.0.1", &[]);
    let path = temp.input(&bytes);
    let mut trust = Fixture::new(&[&bytes]);
    let store = temp.store();
    assert!(matches!(
        store.review(&path, &trust),
        Err(InstallError::Untrusted)
    ));
    trust.releases[0].source.official = true;
    for mode in [ProfileMode::Private, ProfileMode::Safe] {
        assert!(matches!(
            InstallStore::open(&temp.0.join("store"), mode),
            Err(InstallError::ReadOnly)
        ));
    }
    let review = store.review(&path, &trust).unwrap();
    assert!(matches!(
        temp.store().install(review, &trust),
        Err(InstallError::Stale)
    ));
    assert_eq!(fs::read_dir(temp.0.join("store")).unwrap().count(), 0);
    assert!(store.current("../outside", &trust).is_err());
    assert!(store.current("CON", &trust).is_err());
    let review = store.review(&path, &trust).unwrap();
    assert!(store.install(review, &trust).is_ok());
}

#[test]
fn existing_files_and_damaged_records_are_never_overwritten() {
    let temp = Temp::new();
    let bytes = plugin(ID, "0.0.1", &[]);
    let path = temp.input(&bytes);
    let trust = Fixture::new(&[&bytes]);
    let store = temp.store();
    let review = store.review(&path, &trust).unwrap();
    let object = temp
        .0
        .join("store")
        .join(hex_encode(digest(&SHA256, &bytes).as_ref()));
    fs::create_dir(&object).unwrap();
    let file = object.join("package.irisplugin");
    fs::write(&file, b"other").unwrap();
    assert!(store.install(review, &trust).is_err());
    assert_eq!(fs::read(&file).unwrap(), b"other");
    let record = temp.0.join("store/example.test.json");
    fs::write(&record, b"{").unwrap();
    assert!(store.review(&path, &trust).is_err());
    assert!(store.current(ID, &trust).is_err());
    assert_eq!(fs::read(&record).unwrap(), b"{");
}

#[cfg(unix)]
#[test]
fn symlinks_in_source_store_and_object_paths_cannot_redirect_installation() {
    use std::os::unix::fs::symlink;
    let temp = Temp::new();
    let bytes = plugin(ID, "0.0.1", &[]);
    let path = temp.input(&bytes);
    let trust = Fixture::new(&[&bytes]);
    let store = temp.store();
    let link = temp.0.join("link");
    symlink(&path, &link).unwrap();
    assert!(store.review(&link, &trust).is_err());
    let alias = temp.0.join("alias");
    symlink(&temp.0, &alias).unwrap();
    assert!(
        store
            .review(&alias.join("input.irisplugin"), &trust)
            .is_err()
    );
    assert!(InstallStore::open(&alias.join("store"), ProfileMode::Normal).is_err());
    let outside = temp.0.join("outside");
    fs::create_dir(&outside).unwrap();
    let review = store.review(&path, &trust).unwrap();
    let object = temp
        .0
        .join("store")
        .join(hex_encode(digest(&SHA256, &bytes).as_ref()));
    symlink(&outside, &object).unwrap();
    assert!(store.install(review, &trust).is_err());
    assert_eq!(fs::read_dir(outside).unwrap().count(), 0);
    symlink(&path, temp.0.join("store/example.test.json")).unwrap();
    assert!(store.review(&path, &trust).is_err());
    assert_eq!(fs::read(path).unwrap(), bytes);
}

#[test]
fn updating_does_not_enable_a_new_registration_or_inherit_the_old_session() {
    let temp = Temp::new();
    let store = temp.store();
    let first = plugin(ID, "0.0.1", &[]);
    let second = plugin(ID, "0.0.2", &["read_state"]);
    let trust = Fixture::new(&[&first, &second]);
    let review = store.review(&temp.input(&first), &trust).unwrap();
    let old = store.install(review, &trust).unwrap();
    let mut index = ManifestIndex::default();
    let registration = index.register_installed(&old).unwrap();
    let session = Session::enabled(registration.clone(), Scope::normal(1, 2, 3, 4));
    let review = store.review(&temp.input(&second), &trust).unwrap();
    assert_eq!(review.prior_version(), Some("0.0.1"));
    assert_eq!(
        review.manifest().permissions,
        [iris_api::v2::Capability::ReadState]
    );
    let new = store.install(review, &trust).unwrap();
    assert_eq!(
        index.register_installed(&new),
        Err(ManifestError::DuplicateId)
    );
    assert!(index.remove(&registration));
    let replacement = index.register_installed(&new).unwrap();
    assert!(matches!(
        index.resolve(&replacement, &session, HostSupport::default()),
        Err(Unavailable::Disabled)
    ));
    assert!(index.get(&registration).is_none());
}

#[test]
fn revoked_after_copy_leaves_the_old_selection_and_can_never_activate_the_copy() {
    struct LateRevocation<'a> {
        releases: &'a Fixture,
        staged: PathBuf,
    }
    impl ReleaseVerifier for LateRevocation<'_> {
        fn verify(&self, id: &str, version: &str) -> Result<VerifiedRelease, InstallError> {
            if version == "0.0.2" && self.staged.is_file() {
                return Err(InstallError::Revoked);
            }
            self.releases.verify(id, version)
        }
    }
    let temp = Temp::new();
    let store = temp.store();
    let first = plugin(ID, "0.0.1", &[]);
    let second = plugin(ID, "0.0.2", &[]);
    let trust = Fixture::new(&[&first, &second]);
    let late = LateRevocation {
        releases: &trust,
        staged: temp
            .0
            .join("store")
            .join(hex_encode(&trust.releases[1].sha256))
            .join("package.irisplugin"),
    };
    let initial = store.review(&temp.input(&first), &late).unwrap();
    store.install(initial, &late).unwrap();
    let selection = temp.0.join("store/example.test.json");
    let before = fs::read(&selection).unwrap();
    let review = store.review(&temp.input(&second), &late).unwrap();
    assert!(matches!(
        store.install(review, &late),
        Err(InstallError::Revoked)
    ));
    assert_eq!(fs::read(selection).unwrap(), before);
    assert_eq!(
        temp.store()
            .current(ID, &late)
            .unwrap()
            .unwrap()
            .archive_bytes(),
        first
    );
    assert!(matches!(
        store.review(&late.staged, &late),
        Err(InstallError::Revoked)
    ));
}

#[test]
fn wrong_release_identity_or_unsupported_package_contents_are_rejected() {
    let temp = Temp::new();
    let store = temp.store();
    let bytes = plugin(ID, "0.0.1", &[]);
    let mut trust = Fixture::new(&[&bytes]);
    let path = temp.input(&bytes);
    trust.releases[0].source.publisher.clear();
    assert!(matches!(
        store.review(&path, &trust),
        Err(InstallError::Untrusted)
    ));
    trust.releases[0].source.publisher = "test-author".to_owned();
    trust.releases[0].sha256[0] ^= 1;
    assert!(matches!(
        store.review(&path, &trust),
        Err(InstallError::Untrusted)
    ));

    let manifest = br#"{"id":"example.test","name":"Test","version":"0.0.1","api_version":"0.0.9","protocol":2,"abi":2,"entry":"plugin.wasm"}"#;
    assert!(inspect_archive(&package(&[("plugin.json", manifest)])).is_err());
    for invalid in [b"".as_slice(), b"not wasm", b"\0asm\x02\0\0\0"] {
        assert!(
            inspect_archive(&package(&[
                ("plugin.json", manifest),
                ("plugin.wasm", invalid)
            ]))
            .is_err()
        );
    }
    for (name, data) in [
        ("assets/image", b"\x7fELF".as_slice()),
        ("assets/icon.svg", b"<svg><script>alert()</script></svg>"),
        ("assets/tool.dat", b"MZ ..."),
        ("assets/fat32.dat", b"\xbe\xba\xfe\xca\x00\x00\x00\x02"),
        ("assets/fat64.dat", b"\xca\xfe\xba\xbf\x00\x00\x00\x02"),
        ("assets/fat64le.dat", b"\xbf\xba\xfe\xca\x00\x00\x00\x02"),
        ("assets/mod.dat", b"\0asm\x01\0\0\0"),
        ("assets/hidden.wasm", b"plain text"),
    ] {
        assert!(
            inspect_archive(&package(&[
                ("plugin.json", manifest),
                ("plugin.wasm", WASM),
                (name, data)
            ]))
            .is_err()
        );
    }
    let oversized = vec![b' '; iris_api::v2::MESSAGE_LIMIT + 1];
    assert!(matches!(
        inspect_archive(&package(&[("plugin.json", &oversized)])),
        Err(InstallError::Limit)
    ));
}

#[test]
fn retry_after_interrupted_directory_creation_selects_only_the_full_archive() {
    let temp = Temp::new();
    let store = temp.store();
    let bytes = plugin(ID, "0.0.1", &[]);
    let trust = Fixture::new(&[&bytes]);
    let object = temp
        .0
        .join("store")
        .join(hex_encode(&trust.releases[0].sha256));
    fs::create_dir(&object).unwrap();
    assert!(store.current(ID, &trust).unwrap().is_none());
    let review = store.review(&temp.input(&bytes), &trust).unwrap();
    store.install(review, &trust).unwrap();
    assert_eq!(fs::read(object.join("package.irisplugin")).unwrap(), bytes);
}

#[test]
fn forged_zip_uncompressed_size_header_is_rejected_without_large_allocation() {
    // Build a valid tiny ZIP containing a deflated asset, then forge its local + central
    // uncompressed size fields to 15 MiB (below EXPANDED_LIMIT) with only 16 real bytes.
    let mut forged = package(&[
        ("plugin.json", READER),
        ("assets/main.json", VIEW),
        ("assets/big.txt", b"0123456789abcdef"),
    ]);
    let fake_size: u32 = 15 * 1024 * 1024;
    let fake_bytes = fake_size.to_le_bytes();
    let needle = b"assets/big.txt";
    // Patch uncompressed_size (offset 22 in local file header, 24 in central directory header).
    let mut patched = 0usize;
    for i in 0..forged.len().saturating_sub(4) {
        if &forged[i..i + 4] == b"PK\x03\x04" {
            let name_len = u16::from_le_bytes([forged[i + 26], forged[i + 27]]) as usize;
            if forged.get(i + 30..i + 30 + name_len) == Some(needle.as_slice()) {
                forged[i + 22..i + 26].copy_from_slice(&fake_bytes);
                patched += 1;
            }
        } else if &forged[i..i + 4] == b"PK\x01\x02" {
            let name_len = u16::from_le_bytes([forged[i + 28], forged[i + 29]]) as usize;
            if forged.get(i + 46..i + 46 + name_len) == Some(needle.as_slice()) {
                forged[i + 24..i + 28].copy_from_slice(&fake_bytes);
                patched += 1;
            }
        }
    }
    assert_eq!(patched, 2, "expected to patch local and central headers");
    assert_eq!(inspect_archive(&forged).err(), Some(InstallError::Archive));
}

#[test]
fn install_recovers_from_leftover_crash_temp_file_in_object_directory() {
    let temp = Temp::new();
    let store = temp.store();
    let archive = plugin(ID, "0.0.1", &[]);
    let trust = Fixture::new(&[&archive]);
    let sha_hex = hex_encode(digest(&SHA256, &archive).as_ref());
    let obj_dir = temp.0.join("store").join(&sha_hex);
    fs::create_dir_all(&obj_dir).unwrap();
    fs::write(obj_dir.join(".iris.99999.0.tmp"), b"interrupted write").unwrap();
    fs::write(obj_dir.join(".DS_Store"), b"finder").unwrap();

    let path = temp.input(&archive);
    let review = store.review(&path, &trust).unwrap();
    let installed = store
        .install(review, &trust)
        .expect("leftover temp file must not block installing exact SHA-256 package");
    assert_eq!(installed.archive_bytes(), archive);

    // Control: a tampered existing `package.irisplugin` must still fail closed with Conflict.
    let other_temp = Temp::new();
    let other_store = other_temp.store();
    let other_dir = other_temp.0.join("store").join(&sha_hex);
    fs::create_dir_all(&other_dir).unwrap();
    fs::write(other_dir.join("package.irisplugin"), b"tampered bytes").unwrap();
    let other_review = other_store
        .review(&other_temp.input(&archive), &trust)
        .unwrap();
    assert!(matches!(
        other_store.install(other_review, &trust),
        Err(InstallError::Conflict)
    ));
}
