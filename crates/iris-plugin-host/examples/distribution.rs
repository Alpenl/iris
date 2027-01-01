//! Offline release inspection and isolated candidate rehearsal. This program
//! never opens a player profile, grants a capability or invokes a guest.
use iris_base::{
    bounded_json, fs_util::read_regular_file_bounded, semver::parse_semver, text::hex_encode,
};
use iris_plugin_host::{
    Capability, ProfileMode,
    catalog::{LocalApproval, LocalTrust},
    install::{InstallError, InstallStore, inspect_archive},
    manifest::ManifestIndex,
};
use ring::{
    digest::{SHA256, digest},
    rand::{SecureRandom, SystemRandom},
    signature::{Ed25519KeyPair, KeyPair},
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    env, fs,
    io::{Cursor, Read},
    path::{Path, PathBuf},
    process::ExitCode,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

type Result<T> = std::result::Result<T, InstallError>;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Index {
    schema: String,
    release_eligible: bool,
    guest_inputs_sha256: String,
    packages: Vec<Candidate>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Candidate {
    id: String,
    version: String,
    api_version: String,
    file: String,
    bundled: bool,
    sha256: String,
    entry_sha256: String,
    permissions: Vec<Capability>,
}

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Result<Self> {
        let mut nonce = [0; 16];
        SystemRandom::new()
            .fill(&mut nonce)
            .map_err(|_| InstallError::Untrusted)?;
        let path = env::temp_dir()
            .canonicalize()?
            .join(format!("iris-offline-{}", hex_encode(&nonce)));
        let builder = fs::DirBuilder::new();
        #[cfg(unix)]
        let builder = {
            use std::os::unix::fs::DirBuilderExt;
            let mut builder = builder;
            builder.mode(0o700);
            builder
        };
        builder.create(&path)?;
        Ok(Self(path))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn read(path: &Path, limit: usize) -> Result<Vec<u8>> {
    read_regular_file_bounded(path, limit)?.ok_or(InstallError::UnsafePath)
}

fn require(ok: bool) -> Result<()> {
    ok.then_some(()).ok_or(InstallError::Untrusted)
}

fn sha(bytes: &[u8]) -> String {
    hex_encode(digest(&SHA256, bytes).as_ref())
}

/// The independently provided key, manifest, detached signature and archive
/// are checked together. No authority is taken from a sibling file.
fn review(key: &Path, claim: &Path, signature: &Path, archive: &Path) -> Result<()> {
    let key: [u8; 32] = read(key, 32)?
        .try_into()
        .map_err(|_| InstallError::Untrusted)?;
    let scratch = Scratch::new()?;
    let store = InstallStore::open(&scratch.0, ProfileMode::Normal)?;
    let trust = LocalTrust::default();
    trust.approve_distribution(&key, &read(claim, 65536)?, &read(signature, 64)?)?;
    let selected = store.review(archive, &trust)?;
    let manifest = selected.manifest();
    require(selected.source().official && store.selected(&manifest.id)?.is_none())?;
    println!(
        "{}",
        json!({
            "id": manifest.id, "version": manifest.version, "sha256": hex_encode(&selected.sha256()),
            "publisher": selected.source().publisher, "signature_verified": true,
            "revocations_checked": false, "installed": false, "release_eligible": false,
        })
    );
    Ok(())
}

impl Candidate {
    fn inspect(&self, folder: &Path) -> Result<PathBuf> {
        require(
            iris_api::is_valid_id(&self.id)
                && self.bundled == iris_api::is_reserved_official_id(&self.id)
                && parse_semver(&self.version).is_some_and(|v| v.to_string() == self.version)
                && self.file == format!("{}-v{}.irisplugin", self.id, self.version),
        )?;
        let path = folder.join(&self.file);
        let bytes = read(&path, iris_api::PACKAGE_LIMIT)?;
        require(sha(&bytes) == self.sha256)?;
        let m = inspect_archive(&bytes)?;
        require(
            m.id == self.id
                && m.version == self.version
                && m.api_version.as_ref() == Some(&self.api_version)
                && m.permissions == self.permissions
                && m.dependencies.is_empty(),
        )?;
        let mut archive =
            zip::ZipArchive::new(Cursor::new(&bytes)).map_err(|_| InstallError::Archive)?;
        let mut entry = Vec::new();
        archive
            .by_name(m.entry.as_deref().ok_or(InstallError::Archive)?)
            .map_err(|_| InstallError::Archive)?
            .take(iris_api::EXPANDED_LIMIT as u64 + 1)
            .read_to_end(&mut entry)?;
        require(entry.len() <= iris_api::EXPANDED_LIMIT && sha(&entry) == self.entry_sha256)?;
        Ok(path)
    }

    fn trial_authority(&self, bytes: &[u8], trust: &LocalTrust) -> Result<()> {
        let generated = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new())
            .map_err(|_| InstallError::Untrusted)?;
        let key =
            Ed25519KeyPair::from_pkcs8(generated.as_ref()).map_err(|_| InstallError::Untrusted)?;
        let public_key = key.public_key().as_ref();
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| InstallError::Expired)?
            .as_secs();
        let host = env!("CARGO_PKG_VERSION");
        if self.bundled {
            let claim = serde_json::to_vec(&json!({
                "schema": "iris-plugin-release/v1", "publisher": sha(public_key),
                "repository": "isolated/player", "host_version": host,
                "plugin_id": self.id, "version": self.version, "sha256": self.sha256,
                "approved_at": now, "valid_until": now + 300,
                "allow_rollback": false, "dependencies": [],
            }))
            .map_err(|_| InstallError::Untrusted)?;
            trust.approve_distribution(
                public_key.try_into().unwrap(),
                &claim,
                key.sign(&claim).as_ref(),
            )
        } else {
            // The on-demand projects still use provisional author IDs. They
            // must follow the independent author path with no reserved rights.
            require(sha(bytes) == self.sha256)?;
            let sums = format!("{}  {}\n", self.sha256, self.file);
            let scope = LocalApproval {
                public_key: public_key.try_into().unwrap(),
                repository: "isolated/author".into(),
                plugin_id: self.id.clone(),
                version: self.version.clone(),
                sha256: digest(&SHA256, bytes).as_ref().try_into().unwrap(),
                host_version: host.into(),
                approved_at: UNIX_EPOCH + Duration::from_secs(now),
                valid_until: UNIX_EPOCH + Duration::from_secs(now + 300),
                allow_rollback: false,
            };
            trust.approve(scope, sums.as_bytes(), key.sign(sums.as_bytes()).as_ref())
        }
    }
}

fn rehearse(folder: &Path, pin: &str) -> Result<()> {
    let bytes = read(&folder.join("CANDIDATES.json"), 65536)?;
    require(sha(&bytes) == pin)?;
    let plan: Index =
        bounded_json::decode_exact(&bytes, 65536).map_err(|_| InstallError::Untrusted)?;
    require(
        plan.schema == "iris-offline-candidates/v2"
            && plan.guest_inputs_sha256.len() == 64
            && plan
                .guest_inputs_sha256
                .bytes()
                .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
            && !plan.release_eligible
            && plan.packages.len() == 6
            && plan.packages.iter().filter(|p| p.bundled).count() == 2
            && fs::read_dir(folder)?.count() == plan.packages.len() + 1,
    )?;
    let scratch = Scratch::new()?;
    let store = InstallStore::open(&scratch.0, ProfileMode::Normal)?;
    let trust = LocalTrust::default();
    trust.restore_revocations(&store)?;
    let mut index = ManifestIndex::default();
    for item in &plan.packages {
        let path = item.inspect(folder)?;
        require(store.review(&path, &trust).err() == Some(InstallError::Untrusted))?;
        item.trial_authority(&read(&path, iris_api::PACKAGE_LIMIT)?, &trust)?;
        drop(store.review(&path, &trust)?);
        require(store.selected(&item.id)?.is_none())?;
        let selection = store.review(&path, &trust)?;
        require(selection.source().official == item.bundled)?;
        let installed = store.install(selection, &trust)?;
        let declaration = installed.into_declaration();
        let owner = declaration.register(&mut index, &trust)?;
        require(
            index
                .get(&owner)
                .is_some_and(|m| m.permissions == item.permissions),
        )?;
    }
    let reopened = InstallStore::open(&scratch.0, ProfileMode::Normal)?;
    for item in &plan.packages {
        let active = reopened
            .current(&item.id, &trust)?
            .ok_or(InstallError::Stale)?;
        require(sha(active.archive_bytes()) == item.sha256)?;
        trust.revoke_version(&item.id, &item.version);
        require(active.verify(&trust) == Err(InstallError::Revoked))?;
        let selected = reopened.selected(&item.id)?.ok_or(InstallError::Stale)?;
        reopened.uninstall(&selected)?;
        require(reopened.selected(&item.id)?.is_none())?;
    }
    trust.persist_revocations(&reopened)?;
    let restored = LocalTrust::default();
    restored.restore_revocations(&reopened)?;
    for item in &plan.packages {
        let path = folder.join(&item.file);
        require(reopened.review(&path, &restored).err() == Some(InstallError::Revoked))?;
    }
    println!(
        "{}",
        json!({
            "index_sha256":pin, "temporary_authorities":true, "release_eligible":false,
            "guest_inputs_sha256":plan.guest_inputs_sha256,
            "installed_reopened_revoked_removed":plan.packages.len(),
            "registered":index.declarations().len(), "guests_executed":false, "grants":0,
        })
    );
    Ok(())
}

fn run() -> Result<()> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    match args.as_slice() {
        [mode, folder, digest] if mode == "rehearse" => rehearse(
            Path::new(folder),
            digest.to_str().ok_or(InstallError::Untrusted)?,
        ),
        [mode, key, claim, signature, archive] if mode == "review" => review(
            Path::new(key),
            Path::new(claim),
            Path::new(signature),
            Path::new(archive),
        ),
        _ => {
            eprintln!("Expected rehearse ABS_DIR INDEX_SHA256 or review KEY CLAIM SIG ABS_ARCHIVE");
            Err(InstallError::UnsafePath)
        }
    }
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detached_review_uses_only_the_selected_issuer_and_does_not_install() {
        let dir = Scratch::new().unwrap();
        let key = dir.0.join("key");
        let claim = dir.0.join("claim");
        let sig = dir.0.join("signature");
        let archive = dir.0.join("iris.guides-v0.0.7.irisplugin");
        let bytes = include_bytes!("../../../Resources/Plugins/iris.guides.irisplugin");
        let generated = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).unwrap();
        let signer = Ed25519KeyPair::from_pkcs8(generated.as_ref()).unwrap();
        let public = signer.public_key().as_ref();
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let body = serde_json::to_vec(&json!({
            "schema":"iris-plugin-release/v1","publisher":sha(public),
            "repository":"isolated/player","plugin_id":"iris.guides","version":"0.0.7",
            "host_version": env!("CARGO_PKG_VERSION"),"sha256":sha(bytes),
            "approved_at":now, "valid_until":now + 300,"allow_rollback":false,"dependencies":[],
        }))
        .unwrap();
        fs::write(&key, public).unwrap();
        fs::write(&archive, bytes).unwrap();
        fs::write(&sig, signer.sign(&body).as_ref()).unwrap();
        fs::write(&claim, &body).unwrap();
        review(&key, &claim, &sig, &archive).unwrap();
        fs::write(&key, [0; 32]).unwrap();
        assert_eq!(
            review(&key, &claim, &sig, &archive),
            Err(InstallError::Untrusted)
        );
        fs::write(&key, public).unwrap();
        fs::write(&claim, [body.as_slice(), b" "].concat()).unwrap();
        assert_eq!(
            review(&key, &claim, &sig, &archive),
            Err(InstallError::Untrusted)
        );
        assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 4);
    }
}
