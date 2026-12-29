//! Local author material only. The fixture substitutes the release authority, never
//! registry parsing, archive verification, installation, registration or cancellation.
use iris_base::text::hex_encode;
use iris_plugin_host::{
    Capability, ProfileMode,
    catalog::{Catalog, CatalogError, Revocations, Status, changes},
    grants::{Access, Requester, Scope},
    install::{
        InstallError, InstallStore, ReleaseVerifier, VerifiedRelease, VerifiedSource,
        inspect_archive,
    },
    manifest::ManifestIndex,
    session::Session,
};
use ring::digest::{SHA256, digest};
use serde_json::{Value, json};
use std::{
    fs,
    io::{Cursor, Write},
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant, SystemTime},
};
use zip::{ZipWriter, write::SimpleFileOptions};

const DIRECTORY: &[u8] = include_bytes!("../../../examples/registry.json");
const ID: &str = "demo.catalog";
const REPO: &str = "author/reader";

fn directory() -> Value {
    json!({"schema_version": 2, "entries": [{
        "id": ID, "name": "Reader", "summary": "Read documents", "kind": "tool",
        "github_spec": REPO, "author": "An untrusted display name", "api_version": "0.0.9"
    }]})
}

fn parse(value: &Value) -> Catalog {
    Catalog::parse(value.to_string().as_bytes()).unwrap()
}

#[test]
fn local_schema_two_checks_host_and_published_api_contract_separately() {
    let catalog = Catalog::parse(DIRECTORY).unwrap();
    let entry = catalog.entry("community.slate").unwrap();
    assert_eq!(entry.github_spec, "iris-plugins/iris-plugin-slate");
    assert_eq!(entry.permissions_hint, [Capability::UiTheme]);
    assert_eq!(
        entry.compatibility("0.0.42"),
        Err(CatalogError::MinimumHost)
    );
    assert_eq!(entry.compatibility("0.0.43"), Ok(()));
    assert!(
        catalog
            .entries()
            .iter()
            .all(|entry| entry.compatibility(env!("CARGO_PKG_VERSION")).is_ok())
    );
    assert_eq!(
        catalog
            .entry("community.bilibili")
            .unwrap()
            .compatibility("0.0.62"),
        Err(CatalogError::MinimumHost)
    );
}

#[test]
fn catalog_rejects_conflicting_and_unsafe_discovery_data() {
    let mut duplicate = directory();
    let mut other = duplicate["entries"][0].clone();
    other["id"] = json!("DEMO.CATALOG");
    duplicate["entries"].as_array_mut().unwrap().push(other);
    assert!(Catalog::parse(duplicate.to_string().as_bytes()).is_err());
    for (field, value) in [
        ("id", json!("IRIS.guides")),
        ("github_spec", json!("other/../repo")),
        ("github_spec", json!("author/reader#v0.0.1")),
        (
            "github_spec",
            json!("https://user:secret@example.invalid/reader"),
        ),
        ("name", json!("reader\u{202e}repo")),
        ("homepage", json!("https://user:secret@example.invalid/")),
        ("api_version", json!("0.0.09")),
        (
            "dependencies",
            json!([{"id":ID,"min_version":"0.0.1","feature":"self"}]),
        ),
        ("verified", json!(true)),
    ] {
        let mut bad = directory();
        bad["entries"][0][field] = value;
        assert!(
            Catalog::parse(bad.to_string().as_bytes()).is_err(),
            "{field}"
        );
    }
    assert!(Catalog::parse(br#"{"schema_version":2,"schema_version":2,"entries":[]}"#).is_err());
    assert!(Catalog::parse(&vec![b' '; 512 * 1024 + 1]).is_err());
}

struct Temp(PathBuf);

impl Temp {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let root = std::env::temp_dir().join(format!(
            "iris-catalog-{}-{}",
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
}

impl Drop for Temp {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

struct Author {
    path: PathBuf,
    sums: Vec<u8>,
    release: VerifiedRelease,
}

impl Author {
    fn new(root: &Temp, version: &str, permissions: &[&str]) -> Self {
        let manifest = json!({"id":ID, "version":version, "name":"Reader", "api_version":"0.0.9",
            "protocol":2, "abi":2, "entry":"plugin.wasm", "permissions":permissions});
        let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
        zip.start_file("plugin.json", SimpleFileOptions::default())
            .unwrap();
        zip.write_all(manifest.to_string().as_bytes()).unwrap();
        zip.start_file("plugin.wasm", SimpleFileOptions::default())
            .unwrap();
        zip.write_all(b"\0asm\x01\0\0\0").unwrap();
        let bytes = zip.finish().unwrap().into_inner();
        let sha = digest(&SHA256, &bytes);
        let filename = format!("{ID}-v{version}.irisplugin");
        let path = root.0.join(&filename);
        fs::write(&path, bytes).unwrap();
        Self {
            path,
            sums: format!("{}  {filename}\n", hex_encode(sha.as_ref())).into_bytes(),
            release: VerifiedRelease {
                plugin_id: ID.into(),
                version: version.into(),
                sha256: sha.as_ref().try_into().unwrap(),
                source: VerifiedSource {
                    publisher: "test-key".into(),
                    repository: REPO.into(),
                    official: false,
                },
                valid_until: SystemTime::now() + Duration::from_secs(3600),
            },
        }
    }
}

impl ReleaseVerifier for Author {
    fn verify(&self, id: &str, version: &str) -> Result<VerifiedRelease, InstallError> {
        (id == self.release.plugin_id && version == self.release.version)
            .then(|| self.release.clone())
            .ok_or(InstallError::Untrusted)
    }
}

#[test]
fn local_metadata_reads_are_explicit_bounded_and_never_follow_links() {
    let temp = Temp::new();
    let path = temp.0.join("registry.json");
    for mode in [ProfileMode::Private, ProfileMode::Safe] {
        assert!(matches!(
            Catalog::read(&path, mode),
            Err(CatalogError::Install(InstallError::ReadOnly))
        ));
    }
    fs::write(&path, directory().to_string()).unwrap();
    let catalog = Catalog::read(&path, ProfileMode::Normal).unwrap();
    let author = Author::new(&temp, "0.0.1", &[]);
    let store = temp.store();
    let sums = temp.0.join("SHA256SUMS");
    fs::write(&sums, &author.sums).unwrap();
    assert_eq!(
        catalog
            .preview_file(ID, &sums, &store, &author)
            .unwrap()
            .status(),
        Status::New
    );
    #[cfg(unix)]
    {
        let link = temp.0.join("alias");
        std::os::unix::fs::symlink(&temp.0, &link).unwrap();
        assert!(Catalog::read(&link.join("registry.json"), ProfileMode::Normal).is_err());
        assert!(
            catalog
                .preview_file(ID, &link.join("SHA256SUMS"), &store, &author)
                .is_err()
        );
    }
    fs::write(&sums, vec![b' '; 65_537]).unwrap();
    assert!(catalog.preview_file(ID, &sums, &store, &author).is_err());
    assert!(store.selected(ID).unwrap().is_none());
}

#[test]
fn insufficient_authority_and_incompatible_releases_remain_preview_only() {
    let temp = Temp::new();
    let store = temp.store();
    let catalog = parse(&directory());
    let release = Author::new(&temp, "0.0.1", &[]);
    let mut other = Author::new(&temp, "0.0.2", &[]);
    let preview = catalog.preview(ID, &release.sums, &store, &other).unwrap();
    assert_eq!(preview.version(), "0.0.1");
    assert_eq!(
        preview.status(),
        Status::Blocked(CatalogError::Install(InstallError::Untrusted))
    );
    assert!(preview.review(&release.path, &release).is_err());
    for (field, value, why) in [
        ("min_iris_version", "0.0.9999", CatalogError::MinimumHost),
        ("api_version", "0.0.4", CatalogError::IncompatibleApi),
    ] {
        let mut bad = directory();
        bad["entries"][0][field] = json!(value);
        let bad = parse(&bad);
        let preview = bad.preview(ID, &release.sums, &store, &release).unwrap();
        assert_eq!(preview.status(), Status::Blocked(why));
        assert!(preview.review(&release.path, &release).is_err());
    }
    let preview = catalog
        .preview(ID, &release.sums, &store, &release)
        .unwrap();
    assert!(preview.review(&other.path, &other).is_err());
    other.release.valid_until = SystemTime::UNIX_EPOCH;
    let preview = catalog.preview(ID, &other.sums, &store, &other).unwrap();
    assert_eq!(
        preview.status(),
        Status::Blocked(CatalogError::Install(InstallError::Expired))
    );
    assert!(preview.review(&other.path, &other).is_err());
    assert_eq!(fs::read_dir(temp.0.join("store")).unwrap().count(), 0);
}

#[test]
fn a_compatible_declaration_must_still_match_the_exact_reviewed_archive() {
    let temp = Temp::new();
    let store = temp.store();
    let author = Author::new(&temp, "0.0.1", &[]);
    for (key, value) in [
        ("api_version", json!("0.0.3")),
        (
            "dependencies",
            json!([{
                "id":"demo.extra", "github_spec":"author/extra", "feature":"Notes",
                "min_version":"0.0.1"
            }]),
        ),
    ] {
        let mut declared = directory();
        declared["entries"][0][key] = value;
        let catalog = parse(&declared);
        let preview = catalog.preview(ID, &author.sums, &store, &author).unwrap();
        assert_eq!(preview.entry().id, ID);
        assert_eq!(preview.status(), Status::New);
        assert!(matches!(
            preview.review(&author.path, &author),
            Err(CatalogError::Mismatch)
        ));
    }
    let catalog = parse(&directory());
    let mut sums = author.sums.clone();
    sums[0] = if sums[0] == b'0' { b'1' } else { b'0' };
    let preview = catalog.preview(ID, &sums, &store, &author).unwrap();
    assert_eq!(
        preview.status(),
        Status::Blocked(CatalogError::Install(InstallError::Untrusted))
    );
    assert!(preview.source().is_none());
    assert!(store.selected(ID).unwrap().is_none());
}

#[test]
fn updates_bind_the_selection_and_compare_actual_permissions_without_auto_install() {
    let temp = Temp::new();
    let store = temp.store();
    let catalog = parse(&directory());
    let old = Author::new(&temp, "0.0.9", &[]);
    let next = Author::new(&temp, "0.0.10", &["read_state"]);
    let preview = catalog.preview(ID, &old.sums, &store, &old).unwrap();
    assert_eq!(preview.status(), Status::New);
    assert_eq!(preview.sha256(), old.release.sha256);
    assert_eq!(preview.source().unwrap().publisher, "test-key");
    let review = preview.review(&old.path, &old).unwrap();
    assert!(store.selected(ID).unwrap().is_none());
    let installed = store.install(review, &old).unwrap();
    assert_eq!(
        catalog
            .preview(ID, &old.sums, &store, &old)
            .unwrap()
            .status(),
        Status::Current
    );
    let stale = catalog.preview(ID, &next.sums, &store, &next).unwrap();
    assert_eq!(stale.status(), Status::Update);
    store.set_pinned(&installed, true).unwrap();
    let pinned = catalog.preview(ID, &next.sums, &store, &next).unwrap();
    assert_eq!(
        pinned.status(),
        Status::Blocked(CatalogError::Install(InstallError::Pinned))
    );
    let reopened = temp.store();
    let snapshot = reopened.selected(ID).unwrap().unwrap();
    assert!(snapshot.pinned());
    reopened.set_selection_pinned(&snapshot, false).unwrap();
    assert!(reopened.set_selection_pinned(&snapshot, true).is_err());
    assert!(stale.review(&next.path, &next).is_err());
    assert!(pinned.review(&next.path, &next).is_err());
    let active = store.current(ID, &old).unwrap().unwrap();
    let preview = catalog.preview(ID, &next.sums, &store, &next).unwrap();
    let review = preview.review(&next.path, &next).unwrap();
    assert_eq!(
        changes(&review, &active).unwrap().added_permissions,
        [Capability::ReadState]
    );
    assert!(changes(&review, &installed).is_err());
    assert_eq!(store.selected(ID).unwrap().unwrap().version(), "0.0.9");
    store.install(review, &next).unwrap();
    let older = catalog.preview(ID, &old.sums, &store, &old).unwrap();
    assert_eq!(older.status(), Status::Older);
    assert!(older.review(&old.path, &old).is_err());
}

#[test]
fn removed_entries_transfers_reissues_and_changed_author_keys_cannot_replace_installations() {
    let temp = Temp::new();
    let store = temp.store();
    let catalog = parse(&directory());
    let old = Author::new(&temp, "0.0.1", &[]);
    let review = store.review(&old.path, &old).unwrap();
    store.install(review, &old).unwrap();
    let mut next = Author::new(&temp, "0.0.2", &["read_state"]);
    let stale = catalog.preview(ID, &next.sums, &store, &next).unwrap();
    next.release.source.publisher = "different-key".into();
    assert!(stale.review(&next.path, &next).is_err());
    let source_changed = Status::Blocked(CatalogError::Install(InstallError::SourceChanged));
    assert_eq!(
        catalog
            .preview(ID, &next.sums, &store, &next)
            .unwrap()
            .status(),
        source_changed
    );
    next.release.source.publisher = "test-key".into();
    next.release.source.repository = "new-owner/reader".into();
    let mut moved = directory();
    moved["entries"][0]["github_spec"] = json!("new-owner/reader");
    for directory in [&catalog, &parse(&moved)] {
        let preview = directory.preview(ID, &next.sums, &store, &next).unwrap();
        assert_eq!(preview.status(), source_changed);
        assert!(preview.review(&next.path, &next).is_err());
    }
    let swapped = Author::new(&temp, "0.0.1", &["read_state"]);
    assert_eq!(
        catalog
            .preview(ID, &swapped.sums, &store, &swapped)
            .unwrap()
            .status(),
        Status::Blocked(CatalogError::Install(InstallError::Conflict))
    );
    let empty = parse(&json!({"schema_version":2,"entries":[]}));
    assert!(matches!(
        empty.preview(ID, &old.sums, &store, &old),
        Err(CatalogError::NotListed)
    ));
    assert_eq!(
        store.current(ID, &old).unwrap().unwrap().sha256(),
        old.release.sha256
    );
}

#[test]
fn known_revocation_cancels_running_work_and_survives_catalog_replacement_and_pin() {
    let temp = Temp::new();
    let store = temp.store();
    let old = Author::new(&temp, "0.0.1", &["read_state"]);
    let next = Author::new(&temp, "0.0.2", &[]);
    let catalog = parse(&directory());
    let mut revoked = Revocations::default();
    let review = store.review(&old.path, &revoked.enforce(&old)).unwrap();
    let installed = store.install(review, &revoked.enforce(&old)).unwrap();
    store.set_pinned(&installed, true).unwrap();
    let mut index = ManifestIndex::default();
    let owner = index.register_installed(&installed).unwrap();
    let scope = Scope::normal(1, 2, 3, 4);
    let access = Access::local(Capability::ReadState, Requester::User, 1, 1);
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut sessions = [Session::enabled(owner.clone(), scope)];
    sessions[0]
        .grant(&index, Requester::User, access, deadline)
        .unwrap();
    let binding = sessions[0].bind(&index, access).unwrap();
    let call = sessions[0]
        .begin(&index, &binding, scope, access, deadline)
        .unwrap();
    assert!(!revoked.stop_revoked(&installed, &owner, &mut index, &mut sessions));
    revoked.revoke_version(ID, "0.0.1");
    assert!(revoked.stop_revoked(&installed, &owner, &mut index, &mut sessions));
    assert!(call.worker().is_cancelled() && call.cancel_token().is_cancelled());
    assert!(index.get(&owner).is_none());
    let reader = temp.store();
    let selected = reader.selected(ID).unwrap().unwrap();
    assert!(selected.pinned());
    assert!(matches!(
        reader.current(ID, &revoked.enforce(&old)),
        Err(InstallError::Revoked)
    ));
    reader.set_selection_pinned(&selected, false).unwrap();
    let preview = catalog
        .preview(ID, &next.sums, &store, &revoked.enforce(&next))
        .unwrap();
    let review = preview.review(&next.path, &revoked.enforce(&next)).unwrap();
    let installed = store.install(review, &revoked.enforce(&next)).unwrap();
    let replacement = index.register_installed(&installed).unwrap();
    assert!(!revoked.stop_revoked(&installed, &owner, &mut index, &mut sessions));
    assert!(index.get(&replacement).is_some());
    assert!(matches!(
        store.review_rollback(ID, &revoked.enforce(&old)),
        Err(InstallError::Revoked)
    ));
    let restored = parse(&directory());
    assert_eq!(
        restored
            .preview(ID, &old.sums, &store, &revoked.enforce(&old))
            .unwrap()
            .status(),
        Status::Blocked(CatalogError::Install(InstallError::Revoked))
    );
    revoked.revoke_repository("AUTHOR/reader");
    assert!(matches!(
        store.current(ID, &revoked.enforce(&next)),
        Err(InstallError::Revoked)
    ));
    assert!(revoked.stop_revoked(&installed, &replacement, &mut index, &mut sessions));
}

#[test]
fn publisher_revocation_also_blocks_an_already_reviewed_release() {
    let temp = Temp::new();
    let store = temp.store();
    let author = Author::new(&temp, "0.0.1", &[]);
    let mut revoked = Revocations::default();
    let review = store
        .review(&author.path, &revoked.enforce(&author))
        .unwrap();
    revoked.revoke_publisher("test-key");
    assert!(matches!(
        store.install(review, &revoked.enforce(&author)),
        Err(InstallError::Revoked)
    ));
    assert!(store.selected(ID).unwrap().is_none());
}

#[test]
fn bundled_archives_remain_separate_from_community_discovery() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../Resources/Plugins");
    let index: Value = serde_json::from_slice(&fs::read(root.join("index.json")).unwrap()).unwrap();
    let catalog = Catalog::parse(DIRECTORY).unwrap();
    let packages = index["packages"].as_array().unwrap();
    assert!(!packages.is_empty());
    for file in packages {
        let bytes = fs::read(root.join(file["file"].as_str().unwrap())).unwrap();
        let manifest = inspect_archive(&bytes).unwrap();
        assert_eq!(file["sha256"], hex_encode(digest(&SHA256, &bytes).as_ref()));
        assert_eq!(file["id"], manifest.id);
        assert_eq!(file["version"], manifest.version);
        assert!(catalog.entry(&manifest.id).is_none());
    }
}
