//! Temporary test-only author keys. No player key, user profile or network.
use super::*;
use crate::{
    Capability,
    catalog::Catalog,
    grants::{Access, Requester, Scope},
    install::InstallStore,
};
use iris_core::ProfileMode;
use ring::signature::{Ed25519KeyPair, KeyPair};
use std::{
    fs,
    io::{Cursor, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant},
};
use zip::{ZipWriter, write::SimpleFileOptions};

mod distribution;

const ID: &str = "Demo.reader";
const DIRECTORY: &[u8] = br#"{"schema_version":2,"entries":[{"id":"Demo.reader","name":"Reader","summary":"Read","kind":"tool","github_spec":"author/reader","api_version":"0.0.9"}]}"#;

struct Temp(PathBuf);

impl Temp {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let path = std::env::temp_dir().join(format!(
            "iris-approval-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        fs::create_dir(path.join("store")).unwrap();
        Self(path.canonicalize().unwrap())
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

struct Release {
    approval: LocalApproval,
    sums: Vec<u8>,
    signature: Vec<u8>,
    path: PathBuf,
}

fn release(root: &Path, seed: u8, version: &str) -> Release {
    release_named(root, seed, version, "Reader")
}

fn release_named(root: &Path, seed: u8, version: &str, name: &str) -> Release {
    let key = Ed25519KeyPair::from_seed_unchecked(&[seed; 32]).unwrap();
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    zip.start_file("plugin.json", SimpleFileOptions::default())
        .unwrap();
    let manifest = serde_json::json!({"id":ID, "version":version, "name":name, "api_version":"0.0.9", "protocol":2, "abi":2, "entry":"plugin.wasm","permissions":["read_state"]});
    zip.write_all(manifest.to_string().as_bytes()).unwrap();
    zip.start_file("plugin.wasm", SimpleFileOptions::default())
        .unwrap();
    zip.write_all(b"\0asm\x01\0\0\0").unwrap();
    let bytes = zip.finish().unwrap().into_inner();
    let sha = digest(&SHA256, &bytes);
    let name = format!("{ID}-v{version}.irisplugin");
    let path = root.join(&name);
    fs::write(&path, bytes).unwrap();
    let sums = format!("{}  {name}\n", hex_encode(sha.as_ref())).into_bytes();
    let now = SystemTime::now();
    Release {
        approval: LocalApproval {
            public_key: key.public_key().as_ref().try_into().unwrap(),
            repository: "author/reader".into(),
            plugin_id: ID.into(),
            version: version.into(),
            sha256: sha.as_ref().try_into().unwrap(),
            host_version: env!("CARGO_PKG_VERSION").into(),
            approved_at: now - Duration::from_secs(60),
            valid_until: now + Duration::from_secs(3600),
            allow_rollback: true,
        },
        signature: key.sign(&sums).as_ref().to_vec(),
        sums,
        path,
    }
}

impl Release {
    fn approve(&self, trust: &LocalTrust) -> Result<(), InstallError> {
        trust.approve(self.approval.clone(), &self.sums, &self.signature)
    }
}

#[test]
fn a_local_release_cannot_supply_its_own_authority_or_extend_a_review() {
    let temp = Temp::new();
    let store = temp.store();
    let trust = LocalTrust::default();
    let first = release(&temp.0, 7, "0.0.1");
    let sums = temp.0.join("SHA256SUMS");
    let sig = temp.0.join("SHA256SUMS.sig");
    let approve = |scope| trust.approve_local(scope, &temp.0);
    fs::write(&sums, &first.sums).unwrap();
    fs::write(temp.0.join("approval.json"), b"{}").unwrap();
    assert!(approve(first.approval.clone()).is_err());
    fs::write(&sig, [0; 65]).unwrap();
    assert!(approve(first.approval.clone()).is_err());
    fs::write(&sig, &first.signature).unwrap();
    fs::write(&sums, [&first.sums[..], b"\n"].concat()).unwrap();
    assert_eq!(
        approve(first.approval.clone()),
        Err(InstallError::Untrusted)
    );
    fs::write(&sums, &first.sums).unwrap();
    #[cfg(unix)]
    {
        let original = temp.0.join("original");
        fs::rename(&sig, &original).unwrap();
        std::os::unix::fs::symlink(&original, &sig).unwrap();
        assert!(approve(first.approval.clone()).is_err());
        fs::remove_file(&sig).unwrap();
        fs::rename(&original, &sig).unwrap();
    }
    let mut expired = first.approval.clone();
    expired.valid_until = SystemTime::now();
    assert_eq!(approve(expired), Err(InstallError::Expired));
    assert!(matches!(
        store.review(&first.path, &trust),
        Err(InstallError::Untrusted)
    ));
    approve(first.approval.clone()).unwrap();
    let review = store.review(&first.path, &trust).unwrap();
    assert_eq!(
        trust.review_window(&review).unwrap(),
        (first.approval.approved_at, first.approval.valid_until)
    );
    let elsewhere = LocalTrust::default();
    let mut changed = first.approval.clone();
    changed.repository = "another/reader".into();
    elsewhere.approve_local(changed, &temp.0).unwrap();
    assert_eq!(
        elsewhere.review_window(&review),
        Err(InstallError::SourceChanged)
    );
    trust.revoke_repository("AUTHOR/reader");
    assert_eq!(trust.review_window(&review), Err(InstallError::Revoked));
    assert!(matches!(
        store.install(review, &trust),
        Err(InstallError::Revoked)
    ));
    fs::remove_file(&sums).unwrap();
    assert_eq!(approve(first.approval.clone()), Err(InstallError::Revoked));
    assert!(store.selections().unwrap().is_empty());
}

#[test]
fn uninstall_retires_one_revision_and_retains_history_without_granting_access() {
    let temp = Temp::new();
    let store = temp.store();
    let trust = LocalTrust::default();
    let first = release(&temp.0, 2, "0.0.1");
    let next = release(&temp.0, 2, "0.0.2");
    let newer = release(&temp.0, 2, "0.0.3");
    for package in [&first, &next, &newer] {
        package.approve(&trust).unwrap();
    }
    let original = store
        .install(store.review(&first.path, &trust).unwrap(), &trust)
        .unwrap();
    let old = store.selected(ID).unwrap().unwrap();
    let current = store
        .install(store.review(&next.path, &trust).unwrap(), &trust)
        .unwrap();
    assert_eq!(store.uninstall(&old), Err(InstallError::Stale));
    let unpinned = store.selected(ID).unwrap().unwrap();
    let pending = store.review(&newer.path, &trust).unwrap();
    store.set_pinned(&current, true).unwrap();
    assert_eq!(store.uninstall(&unpinned), Err(InstallError::Stale));
    let selected = store.selected(ID).unwrap().unwrap();
    assert_eq!(temp.store().uninstall(&selected), Err(InstallError::Stale));
    let work = temp.0.join("store/work");
    fs::write(&work, b"kept").unwrap();
    store.uninstall(&selected).unwrap();
    assert_eq!(store.uninstall(&selected), Err(InstallError::Stale));
    assert!(store.selected(ID).unwrap().is_none());
    assert!(store.selections().unwrap().is_empty());
    assert!(store.current(ID, &trust).unwrap().is_none());
    assert!(matches!(
        store.install(pending, &trust),
        Err(InstallError::Stale)
    ));
    assert!(matches!(
        store.review_rollback(ID, &trust),
        Err(InstallError::NoRollback)
    ));
    assert!(matches!(
        store.review(&newer.path, &trust),
        Err(InstallError::Pinned)
    ));
    for package in [&original, &current] {
        assert!(
            temp.0
                .join("store")
                .join(hex_encode(&package.sha256()))
                .join("package.irisplugin")
                .is_file()
        );
    }
    let store = temp.store();
    let catalog = Catalog::parse(DIRECTORY).unwrap();
    let preview = catalog.preview(ID, &next.sums, &store, &trust).unwrap();
    let review = preview.review(&next.path, &trust).unwrap();
    assert!(review.prior_version().is_none());
    let restored = store.install(review, &trust).unwrap();
    let fresh = store.selected(ID).unwrap().unwrap();
    assert!(fresh.pinned());
    assert!(!current.matches_selection(&fresh));
    assert!(restored.matches_selection(&fresh));
    assert_eq!(fs::read(work).unwrap(), b"kept");
    let mut index = ManifestIndex::default();
    let owner = index.register_installed(&restored).unwrap();
    let mut sessions = [Session::enabled(owner.clone(), Scope::normal(1, 2, 3, 4))];
    store.set_selection_pinned(&fresh, false).unwrap();
    trust.revoke_version(ID, "0.0.2");
    assert!(!trust.stop_revoked(&current, &owner, &mut index, &mut sessions));
    assert!(sessions[0].is_enabled(&owner));
    assert!(trust.stop_revoked(&restored, &owner, &mut index, &mut sessions));
    assert!(!sessions[0].is_enabled(&owner));
    store
        .uninstall(&store.selected(ID).unwrap().unwrap())
        .unwrap();
    assert!(matches!(
        store.review(&next.path, &trust),
        Err(InstallError::Revoked)
    ));
    assert!(matches!(
        store.review(&first.path, &trust),
        Err(InstallError::Conflict)
    ));
    let other = LocalTrust::default();
    let mut alternate = newer.approval.clone();
    alternate.repository = "takeover/reader".into();
    other
        .approve(alternate, &newer.sums, &newer.signature)
        .unwrap();
    assert!(matches!(
        store.review(&newer.path, &other),
        Err(InstallError::SourceChanged)
    ));
    let changed = release_named(&temp.0, 2, "0.0.2", "Changed");
    let alternate = LocalTrust::default();
    changed.approve(&alternate).unwrap();
    assert!(matches!(
        store.review(&changed.path, &alternate),
        Err(InstallError::Conflict)
    ));
    let review = store.review(&newer.path, &trust).unwrap();
    store.install(review, &trust).unwrap();
    assert!(matches!(
        store.review_rollback(ID, &trust),
        Err(InstallError::Revoked)
    ));
}

#[test]
fn restoring_revocations_merges_denials_without_restoring_any_approval() {
    let temp = Temp::new();
    let store = temp.store();
    let first = release(&temp.0, 3, "0.0.1");
    let second = release(&temp.0, 3, "0.0.2");
    let old = LocalTrust::default();
    old.restore_revocations(&store).unwrap();
    assert_eq!(fs::read_dir(temp.0.join("store")).unwrap().count(), 0);
    first.approve(&old).unwrap();
    second.approve(&old).unwrap();
    let review = store.review(&first.path, &old).unwrap();
    let updated = LocalTrust::default();
    updated.revoke_version(ID, "0.0.1");
    updated.persist_revocations(&store).unwrap();
    old.revoke_version(ID, "0.0.9");
    old.persist_revocations(&store).unwrap();
    assert!(matches!(
        store.install(review, &old),
        Err(InstallError::Revoked)
    ));
    let after = LocalTrust::default();
    after.restore_revocations(&temp.store()).unwrap();
    assert_eq!(first.approve(&after), Err(InstallError::Revoked));
    assert!(matches!(
        after.verify(ID, "0.0.9"),
        Err(InstallError::Revoked)
    ));
    assert!(matches!(
        after.verify(ID, "0.0.2"),
        Err(InstallError::Untrusted)
    ));
    second.approve(&after).unwrap();
    let publisher = after.verify(ID, "0.0.2").unwrap().source.publisher;
    after.revoke_publisher(&publisher);
    after.revoke_repository("OTHER/READER");
    after.persist_revocations(&store).unwrap();
    let restarted = LocalTrust::default();
    restarted.restore_revocations(&store).unwrap();
    assert_eq!(second.approve(&restarted), Err(InstallError::Revoked));
    let mut different = release(&temp.0, 4, "0.0.3");
    different.approval.repository = "other/reader".into();
    assert_eq!(different.approve(&restarted), Err(InstallError::Revoked));
    assert!(store.selections().unwrap().is_empty());
    let path = store.revocations_path().unwrap();
    let other = Temp::new();
    assert_eq!(
        old.persist_revocations(&other.store()),
        Err(InstallError::Stale)
    );
    assert_eq!(
        old.restore_revocations(&other.store()),
        Err(InstallError::Stale)
    );
    assert_eq!(fs::read_dir(other.0.join("store")).unwrap().count(), 0);
    assert!(matches!(
        old.verify(ID, "0.0.1"),
        Err(InstallError::Revoked)
    ));
    fs::write(&path, b"{").unwrap();
    assert!(old.restore_revocations(&store).is_err());
    assert!(old.verify(ID, "0.0.2").is_err());
    assert!(after.persist_revocations(&store).is_err());
    assert_eq!(fs::read(&path).unwrap(), b"{");
    fs::remove_file(&path).unwrap();
    assert_eq!(
        old.restore_revocations(&store),
        Err(InstallError::CorruptRecord)
    );
    assert!(old.verify(ID, "0.0.2").is_err());
}

#[test]
fn legacy_archive_identity_is_not_a_signed_next_approval() {
    let temp = Temp::new();
    let store = temp.store();
    let trust = LocalTrust::default();
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../Resources/Plugins");
    for id in ["iris.guides", "iris.webdav"] {
        let bytes = fs::read(root.join(format!("{id}.irisplugin"))).unwrap();
        let manifest = crate::install::inspect_archive(&bytes).unwrap();
        assert_eq!(manifest.id, id);
        let path = temp.0.join(format!("{id}.irisplugin"));
        fs::write(&path, bytes).unwrap();
        assert!(matches!(
            store.review(&path, &trust),
            Err(InstallError::Untrusted)
        ));
    }
    assert!(store.selections().unwrap().is_empty());
}

#[test]
fn detached_signature_and_external_scope_are_both_required() {
    let temp = Temp::new();
    let trust = LocalTrust::default();
    let first = release(&temp.0, 8, "0.0.1");
    let second = release(&temp.0, 9, "0.0.2");
    let approve = |approval| trust.approve(approval, &first.sums, &first.signature);
    assert!(temp.store().review(&first.path, &trust).is_err());
    for mutate in [
        (|a: &mut LocalApproval| a.plugin_id = "iris.guides".into()) as fn(&mut LocalApproval),
        |a| a.plugin_id = "different.id".into(),
        |a| a.repository = "wrong/../repo".into(),
        |a| a.version = "0.0.2".into(),
        |a| a.sha256[0] ^= 1,
        |a| a.host_version = "0.0.0".into(),
        |a| a.public_key[0] ^= 1,
        |a| a.approved_at = SystemTime::now() + Duration::from_secs(600),
        |a| a.valid_until = SystemTime::UNIX_EPOCH,
    ] {
        let mut bad = first.approval.clone();
        mutate(&mut bad);
        assert!(approve(bad).is_err());
    }
    assert!(
        trust
            .approve(first.approval.clone(), &first.sums, &[])
            .is_err()
    );
    assert!(
        trust
            .approve(first.approval.clone(), &first.sums, &second.signature)
            .is_err()
    );
    let mut changed = first.sums.clone();
    changed.push(b'\n');
    assert!(
        trust
            .approve(first.approval.clone(), &changed, &first.signature)
            .is_err()
    );
    assert!(trust.verify(ID, "0.0.1").is_err());
    first.approve(&trust).unwrap();
    assert_eq!(second.approve(&trust), Err(InstallError::SourceChanged));
    assert!(trust.verify(ID, "0.0.2").is_err());
    let mut replay = first.approval.clone();
    replay.approved_at -= Duration::from_secs(1);
    assert_eq!(approve(replay), Err(InstallError::Stale));
}

#[test]
fn a_signed_multi_asset_list_does_not_expand_the_explicit_approval() {
    let temp = Temp::new();
    let trust = LocalTrust::default();
    let key = Ed25519KeyPair::from_seed_unchecked(&[6; 32]).unwrap();
    let mut first = release(&temp.0, 6, "0.0.1");
    let hash = hex_encode(&first.approval.sha256);
    first
        .sums
        .extend_from_slice(format!("{hash}  other.reader-v0.0.1.irisplugin\n").as_bytes());
    first.signature = key.sign(&first.sums).as_ref().to_vec();
    first.approve(&trust).unwrap();
    assert_eq!(
        trust.approved_at(ID, "0.0.1").unwrap(),
        first.approval.approved_at
    );
    assert!(trust.verify("other.reader", "0.0.1").is_err());
    let mut reserved = first.approval.clone();
    reserved.plugin_id = "IRIS.fake".into();
    let claim = format!("{hash}  IRIS.fake-v0.0.1.irisplugin\n");
    assert_eq!(
        trust.approve(
            reserved,
            claim.as_bytes(),
            key.sign(claim.as_bytes()).as_ref()
        ),
        Err(InstallError::Untrusted)
    );
    first.approval.sha256[0] ^= 1;
    first.sums = format!(
        "{}  {ID}-v0.0.1.irisplugin\n",
        hex_encode(&first.approval.sha256)
    )
    .into_bytes();
    first.signature = key.sign(&first.sums).as_ref().to_vec();
    assert_eq!(first.approve(&trust), Err(InstallError::Conflict));
}

#[test]
fn real_archive_review_selection_and_pending_registration_follow_current_revocations() {
    let temp = Temp::new();
    let trust = LocalTrust::default();
    let scanner = trust.clone();
    let first = release(&temp.0, 7, "0.0.1");
    first.approve(&trust).unwrap();
    let store = temp.store();
    assert!(store.belongs_to(&temp.0.join("store")));
    assert!(!store.belongs_to(&temp.0));
    let catalog = Catalog::parse(DIRECTORY).unwrap();
    let preview = catalog.preview(ID, &first.sums, &store, &scanner).unwrap();
    let review = preview.review(&first.path, &scanner).unwrap();
    let installed = store.install(review, &trust).unwrap();
    let selection = store.clone().selections().unwrap().pop().unwrap();
    assert_eq!(selection.id(), ID);
    assert!(installed.matches_selection(&selection));
    assert!(selection.same_selection(&store.selected(ID).unwrap().unwrap()));
    assert!(!selection.same_selection(&temp.store().selected(ID).unwrap().unwrap()));
    let current = store.current(ID, &scanner).unwrap().unwrap();
    current.verify(&scanner).unwrap();
    let declaration = current.into_declaration();
    assert!(declaration.matches_selection(&selection));
    assert_eq!(declaration.manifest().id, ID);
    let mut index = ManifestIndex::default();
    let registration = declaration.register(&mut index, &scanner).unwrap();
    let scope = Scope::normal(1, 2, 3, 4);
    let access = Access::local(Capability::ReadState, Requester::User, 1, 1);
    let deadline = Instant::now() + Duration::from_secs(60);
    let mut sessions = [Session::enabled(registration.clone(), scope)];
    sessions[0]
        .grant(&index, Requester::User, access, deadline)
        .unwrap();
    let binding = sessions[0].bind(&index, access).unwrap();
    let call = sessions[0]
        .begin(&index, &binding, scope, access, deadline)
        .unwrap();
    let callback_trust = trust.clone();
    let _wake = call
        .worker()
        .register_callback(Arc::new(move || {
            assert!(callback_trust.0.try_write().is_ok());
        }))
        .unwrap();
    store.set_pinned(&installed, true).unwrap();
    assert!(!declaration.matches_selection(&store.selected(ID).unwrap().unwrap()));
    trust.revoke_publisher(&installed.source().publisher);
    assert!(trust.stop_revoked(&installed, &registration, &mut index, &mut sessions));
    assert!(call.worker().is_cancelled() && call.cancel_token().is_cancelled());
    assert_eq!(declaration.verify(&scanner), Err(InstallError::Revoked));
    assert!(declaration.register(&mut index, &scanner).is_err());
    assert!(store.current(ID, &scanner).is_err());
    assert_eq!(first.approve(&trust), Err(InstallError::Revoked));
    assert!(store.selections().unwrap()[0].pinned());
}

#[test]
fn a_downgrade_requires_explicit_recovery_and_fresh_permission_at_commit() {
    let temp = Temp::new();
    let trust = LocalTrust::default();
    let store = temp.store();
    let mut first = release(&temp.0, 5, "0.0.9");
    let next = release(&temp.0, 5, "0.0.10");
    for author in [&first, &next] {
        author.approve(&trust).unwrap();
        let review = store.review(&author.path, &trust).unwrap();
        store.install(review, &trust).unwrap();
    }
    assert!(store.review(&first.path, &trust).is_err());
    let rollback = store.review_rollback(ID, &trust).unwrap();
    first.approval.approved_at += Duration::from_secs(1);
    first.approval.allow_rollback = false;
    first.approve(&trust).unwrap();
    assert!(matches!(
        store.install(rollback, &trust),
        Err(InstallError::NoRollback)
    ));
    assert!(matches!(
        store.review_rollback(ID, &trust),
        Err(InstallError::NoRollback)
    ));
    first.approval.approved_at += Duration::from_secs(1);
    first.approval.allow_rollback = true;
    first.approve(&trust).unwrap();
    let rollback = store.review_rollback(ID, &trust).unwrap();
    trust.revoke_version(ID, "0.0.9");
    assert!(matches!(
        store.install(rollback, &trust),
        Err(InstallError::Revoked)
    ));
    assert_eq!(store.selected(ID).unwrap().unwrap().version(), "0.0.10");
    trust.revoke_repository("AUTHOR/reader");
    assert!(matches!(
        store.current(ID, &trust),
        Err(InstallError::Revoked)
    ));
}

#[test]
fn read_only_enumeration_never_confers_trust_on_corrupt_or_replaced_bytes() {
    let temp = Temp::new();
    let trust = LocalTrust::default();
    let store = temp.store();
    let first = release(&temp.0, 3, "0.0.1");
    first.approve(&trust).unwrap();
    let review = store.review(&first.path, &trust).unwrap();
    store.install(review, &trust).unwrap();
    let root = temp.0.join("store");
    let archive = root
        .join(hex_encode(&first.approval.sha256))
        .join("package.irisplugin");
    let other = release(&temp.0, 3, "0.0.2");
    fs::copy(&other.path, &archive).unwrap();
    assert_eq!(store.selections().unwrap().len(), 1);
    assert!(matches!(
        store.current(ID, &trust),
        Err(InstallError::Untrusted)
    ));
    // A digest mismatch is rejected before the ZIP parser sees the payload.
    fs::write(&archive, b"not a zip").unwrap();
    assert!(matches!(
        store.current(ID, &trust),
        Err(InstallError::Untrusted)
    ));
    #[cfg(unix)]
    {
        let link = root.join("alias.json");
        std::os::unix::fs::symlink(root.join("demo.reader.json"), &link).unwrap();
        assert!(store.selections().is_err());
        fs::remove_file(link).unwrap();
    }
    fs::write(root.join("other.json"), b"{").unwrap();
    assert!(store.selections().is_err());
}

#[test]
fn restore_from_profile_dir_enforces_persisted_revocations_and_fails_closed_on_corruption() {
    let temp = Temp::new();
    let fresh_plugins = temp.0.join("fresh-plugins");
    let fresh_trust = LocalTrust::default();
    assert!(fresh_trust.restore_from_profile_dir(&fresh_plugins).is_ok());
    assert!(!fresh_plugins.exists());
    assert!(!fresh_trust.revocations_unavailable());

    // Install v0.0.1, revoke it, and persist revocations.
    let store = temp.store();
    let plugins_dir = temp.0.join("store");
    let trust = LocalTrust::default();
    let rel = release(&temp.0, 9, "0.0.1");
    rel.approve(&trust).unwrap();
    let review = store.review(&rel.path, &trust).unwrap();
    store.install(review, &trust).unwrap();
    trust.revoke_version(ID, "0.0.1");
    trust.persist_revocations(&store).unwrap();

    // Fresh startup trust restores revocations BEFORE any scan or approval:
    // revoked version cannot be re-approved or revived from cached store.
    let restarted = LocalTrust::default();
    restarted.restore_from_profile_dir(&plugins_dir).unwrap();
    assert!(!restarted.revocations_unavailable());
    assert!(matches!(
        rel.approve(&restarted),
        Err(InstallError::Revoked)
    ));
    assert!(matches!(
        store.current(ID, &restarted),
        Err(InstallError::Revoked)
    ));

    // Corrupt revocations.json on disk -> startup restore fails closed and blocks ALL approvals.
    let rev_path = store.revocations_path().unwrap();
    fs::write(&rev_path, b"{corrupt").unwrap();
    let broken = LocalTrust::default();
    assert!(matches!(
        broken.restore_from_profile_dir(&plugins_dir),
        Err(InstallError::CorruptRecord)
    ));
    assert!(broken.revocations_unavailable());
    let next_rel = release(&temp.0, 9, "0.0.2");
    assert!(matches!(
        next_rel.approve(&broken),
        Err(InstallError::Untrusted)
    ));
    assert!(matches!(
        store.current(ID, &broken),
        Err(InstallError::Untrusted)
    ));

    #[cfg(unix)]
    {
        let link = temp.0.join("linked-plugins");
        std::os::unix::fs::symlink(&plugins_dir, &link).unwrap();
        let linked = LocalTrust::default();
        assert!(linked.restore_from_profile_dir(&link).is_err());
        assert!(linked.revocations_unavailable());
        assert!(matches!(
            next_rel.approve(&linked),
            Err(InstallError::Untrusted)
        ));
    }
}

#[test]
fn recovery_can_pause_one_selection_without_loading_it_or_granting_trust() {
    let temp = Temp::new();
    let store = temp.store();
    let trust = LocalTrust::default();
    let release = release(&temp.0, 2, "0.0.1");
    release.approve(&trust).unwrap();
    let installed = store
        .install(store.review(&release.path, &trust).unwrap(), &trust)
        .unwrap();
    let review = store.selected(ID).unwrap().unwrap();
    assert_eq!(
        temp.store().set_suspended(&review, true),
        Err(InstallError::Stale)
    );
    store.set_suspended(&review, true).unwrap();
    assert_eq!(store.set_suspended(&review, true), Err(InstallError::Stale));
    let paused = store.selected(ID).unwrap().unwrap();
    assert!(paused.suspended());
    assert!(!installed.matches_selection(&paused));
    assert!(store.current(ID, &trust).unwrap().is_none());
    let reopened = temp.store();
    let current = reopened.selections().unwrap().pop().unwrap();
    assert!(current.suspended());
    assert!(
        reopened
            .current(ID, &LocalTrust::default())
            .unwrap()
            .is_none()
    );
    trust.revoke_version(ID, "0.0.1");
    reopened.set_suspended(&current, false).unwrap();
    assert!(matches!(
        reopened.current(ID, &trust),
        Err(InstallError::Revoked)
    ));
    assert!(matches!(
        reopened.current(ID, &LocalTrust::default()),
        Err(InstallError::Untrusted)
    ));
}
