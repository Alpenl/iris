//! Give each test its own issuer. Nothing is signed by, or trusted as, a
//! player release. Exercise both the immutable archive and the file path.
use super::*;
use crate::catalog::bundled::{Bundled, Package};
use serde_json::json;
#[path = "../../../../tests/support/distribution.rs"]
mod authority;
use authority::Issuer;

#[test]
fn delivery_rechecks_the_approved_embedded_bytes_before_publication_and_reinstall() {
    let issuer = Issuer::new();
    let bundles = Bundled::embedded(ProfileMode::Normal).unwrap();
    let temp = Temp::new();
    let store = temp.store();
    let trust = LocalTrust::default();
    trust.restore_revocations(&store).unwrap();
    let artwork = temp.0.join("notes.md");
    fs::write(&artwork, b"standalone user work").unwrap();
    for package in bundles.packages() {
        let manifest = package.manifest();
        let id = &manifest.id;
        let version = &manifest.version;
        let claim = issuer.claim(package);
        assert_eq!(
            package.review_embedded(&store, &trust).err(),
            Some(InstallError::Untrusted)
        );
        issuer.approve(&trust, &claim).unwrap();
        let review = package.review_embedded(&store, &trust).unwrap();
        assert!(review.source().official && review.prior_version().is_none());
        assert_eq!(review.sha256(), package.sha256());
        assert_eq!(review.source().publisher, claim["publisher"]);
        assert!(store.selected(id).unwrap().is_none());
        assert!(store.current(id, &trust).unwrap().is_none());
        drop(review); // declining leaves no installation
        let review = package.review_embedded(&store, &trust).unwrap();
        let installed = store.install(review, &trust).unwrap();
        let file = temp.0.join(format!("{id}.irisplugin"));
        fs::write(&file, installed.archive_bytes()).unwrap();
        assert_eq!(installed.sha256(), package.sha256());
        assert_eq!(
            store.review_rollback(id, &trust).err(),
            Some(InstallError::NoRollback)
        );
        let registration = installed.into_declaration();
        let mut index = ManifestIndex::default();
        let owner = registration.register(&mut index, &trust).unwrap();
        assert_eq!(index.get(&owner).unwrap().permissions, manifest.permissions);
        store
            .uninstall(&store.selected(id).unwrap().unwrap())
            .unwrap();
        let copy = store.review(&file, &trust).unwrap();
        assert_eq!(copy.sha256(), package.sha256());
        store.install(copy, &trust).unwrap();
        store
            .uninstall(&store.selected(id).unwrap().unwrap())
            .unwrap();
        let pending = package.review_embedded(&store, &trust).unwrap();
        trust.revoke_version(id, version);
        assert_eq!(
            store.install(pending, &trust).err(),
            Some(InstallError::Revoked)
        );
        assert!(store.selected(id).unwrap().is_none());
        trust.persist_revocations(&store).unwrap();
        let fresh = LocalTrust::default();
        fresh.restore_revocations(&store).unwrap();
        assert_eq!(issuer.approve(&fresh, &claim), Err(InstallError::Revoked));
        assert_eq!(
            store.review(&file, &fresh).err(),
            Some(InstallError::Revoked)
        );
        assert_eq!(fs::read(&artwork).unwrap(), b"standalone user work");
    }
}

#[test]
fn declaration_rechecks_signed_dependencies_before_registration_in_another_trust_context() {
    let issuer = Issuer::new();
    let inventory = Bundled::embedded(ProfileMode::Normal).unwrap();
    let package = &inventory.packages()[0];
    let temp = Temp::new();
    let store = temp.store();
    let accepted = LocalTrust::default();
    let mut claim = issuer.claim(package);
    issuer.approve(&accepted, &claim).unwrap();
    let review = package.review_embedded(&store, &accepted).unwrap();
    let installed = store.install(review, &accepted).unwrap();

    let different = LocalTrust::default();
    claim["dependencies"] = json!([{"id":"iris.other","min_version":"0.0.1","feature":"Other"}]);
    issuer.approve(&different, &claim).unwrap();
    assert_eq!(installed.verify(&different), Err(InstallError::Untrusted));
    let declaration = installed.into_declaration();
    declaration.verify(&accepted).unwrap();
    assert_eq!(declaration.verify(&different), Err(InstallError::Untrusted));
    let mut index = ManifestIndex::default();
    assert_eq!(
        declaration.register(&mut index, &different).err(),
        Some(InstallError::Untrusted)
    );
    assert_eq!(index.declarations().len(), 0);
    declaration.register(&mut index, &accepted).unwrap();
    assert_eq!(index.declarations().len(), 1);
}

#[test]
fn delivery_rejects_signed_mismatches_and_never_takes_keys_from_the_distribution() {
    let issuer = Issuer::new();
    let other = Issuer::new();
    let temp = Temp::new();
    let store = temp.store();
    let bundles = Bundled::embedded(ProfileMode::Normal).unwrap();
    let package = &bundles.packages()[0];
    let trust = LocalTrust::default();
    let claim = issuer.claim(package);
    let mut bytes = serde_json::to_vec(&claim).unwrap();
    let signature = issuer.0.sign(&bytes);
    let refused = Err(InstallError::Untrusted);
    assert_eq!(
        trust.approve_distribution(other.key(), &bytes, signature.as_ref()),
        refused
    );
    bytes.push(b' ');
    assert_eq!(
        trust.approve_distribution(issuer.key(), &bytes, signature.as_ref()),
        refused
    );
    let duplicate = claim
        .to_string()
        .replacen('{', "{\"allow_rollback\":true,", 1);
    for bad in [duplicate.as_bytes(), &vec![b' '; 65_537]] {
        assert_eq!(
            trust.approve_distribution(issuer.key(), bad, issuer.0.sign(bad).as_ref()),
            refused
        );
    }
    for (field, value) in [
        ("schema", json!("approval")),
        ("publisher", json!("0".repeat(64))),
        ("repository", json!("../local")),
        ("plugin_id", json!("other.plugin")),
        ("version", json!("0.0.01")),
        ("version", json!("0.1.0")),
        ("sha256", json!("F".repeat(64))),
        ("host_version", json!("0.0.999")),
        ("public_key", json!(issuer.key())),
        ("dependencies", json!(null)),
    ] {
        let mut changed = claim.clone();
        changed[field] = value;
        assert_eq!(issuer.approve(&trust, &changed), refused, "{field}");
    }
    for (from, until) in [(1, 2), (4_100_000_000_u64, 4_100_000_060_u64)] {
        let mut changed = claim.clone();
        changed["approved_at"] = json!(from);
        changed["valid_until"] = json!(until);
        assert_eq!(issuer.approve(&trust, &changed), Err(InstallError::Expired));
    }
    assert_eq!(
        package.check_release(&trust).err(),
        Some(InstallError::Untrusted)
    );
    for (field, value) in [
        ("version", json!("0.0.99")),
        ("sha256", json!("a".repeat(64))),
        (
            "dependencies",
            json!([{"id":"iris.other","min_version":"0.0.1","feature":"Other"}]),
        ),
    ] {
        let trust = LocalTrust::default();
        let mut changed = claim.clone();
        changed[field] = value;
        issuer.approve(&trust, &changed).unwrap();
        assert_eq!(
            package.check_release(&trust).err(),
            Some(InstallError::Untrusted),
            "{field}"
        );
        assert_eq!(
            package.review_embedded(&store, &trust).err(),
            Some(InstallError::Untrusted)
        );
    }
    assert!(store.selections().unwrap().is_empty());
}
