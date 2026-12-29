//! Independent temporary publisher. Exercise the real offline archive,
//! detached approval, content store and revocation without running Wasm.
use super::*;
use crate::{
    ProfileMode,
    catalog::{LocalApproval, LocalTrust},
    install::InstallStore,
};
use iris_base::text::hex_encode;
use ring::{
    digest::{SHA256, digest},
    rand::SystemRandom,
    signature::{Ed25519KeyPair, KeyPair},
};
use std::{
    fs,
    io::{Cursor, Write},
    path::PathBuf,
    time::SystemTime,
};
use zip::{ZipWriter, write::SimpleFileOptions};

struct Temp(PathBuf);

impl Drop for Temp {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

#[test]
fn signed_offline_review_has_no_effect_until_accepted_and_no_grants_after_install() {
    let secret = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).unwrap();
    let signer = Ed25519KeyPair::from_pkcs8(secret.as_ref()).unwrap();
    let root = std::env::temp_dir().join(format!(
        "iris-photo-test-{}",
        hex_encode(signer.public_key().as_ref())
    ));
    fs::create_dir(&root).unwrap();
    let root = Temp(root.canonicalize().unwrap());
    let folder_path = root.0.join("store");
    fs::create_dir(&folder_path).unwrap();
    let store = InstallStore::open(&folder_path, ProfileMode::Normal).unwrap();
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    zip.start_file("plugin.json", SimpleFileOptions::default())
        .unwrap();
    zip.write_all(PACKAGE).unwrap();
    zip.start_file("plugin.wasm", SimpleFileOptions::default())
        .unwrap();
    zip.write_all(b"\0asm\x01\0\0\0").unwrap();
    let bytes = zip.finish().unwrap().into_inner();
    let name = "probe.photos-v0.0.1.irisplugin";
    let file = root.0.join(name);
    fs::write(&file, &bytes).unwrap();
    let hash = digest(&SHA256, &bytes);
    let sums = format!("{}  {name}\n", hex_encode(hash.as_ref()));
    let trust = LocalTrust::default();
    assert!(store.review(&file, &trust).is_err());
    let now = SystemTime::now();
    let approval = LocalApproval {
        public_key: signer.public_key().as_ref().try_into().unwrap(),
        repository: "test/photos".into(),
        plugin_id: "probe.photos".into(),
        version: "0.0.1".into(),
        sha256: hash.as_ref().try_into().unwrap(),
        host_version: env!("CARGO_PKG_VERSION").into(),
        approved_at: now,
        valid_until: now + Duration::from_secs(3600),
        allow_rollback: false,
    };
    let signature = signer.sign(sums.as_bytes());
    trust
        .approve(approval, sums.as_bytes(), signature.as_ref())
        .unwrap();
    drop(store.review(&file, &trust).unwrap());
    assert!(store.selected("probe.photos").unwrap().is_none());
    let review = store.review(&file, &trust).unwrap();
    let package = store.install(review, &trust).unwrap();
    let mut index = ManifestIndex::default();
    let owner = index.register_installed(&package).unwrap();
    let mut sessions = [Session::enabled(owner.clone(), SCOPE)];
    assert!(Contribution::bind(&index, &sessions[0], HOST, &owner, "compare", folder()).is_err());
    grant(&index, &mut sessions[0], Use::Compare);
    grant(&index, &mut sessions[0], Use::Marks);
    let selected =
        Contribution::bind(&index, &sessions[0], HOST, &owner, "compare", folder()).unwrap();
    let pending = selected
        .start(&index, &mut sessions, folder(), Use::Marks)
        .unwrap();
    trust.revoke_version("probe.photos", "0.0.1");
    assert!(trust.stop_revoked(&package, &owner, &mut index, &mut sessions));
    assert!(!pending.active());
    assert!(!selected.available(&index, &sessions, folder(), Use::Compare));
    assert!(store.current("probe.photos", &trust).is_err());
    assert_eq!(fs::read(file).unwrap(), bytes);
}
