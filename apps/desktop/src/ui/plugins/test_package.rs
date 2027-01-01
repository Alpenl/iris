//! Production installer fixtures. Only throwaway keys, user namespaces and temporary stores.
use super::{Filters, PluginCenter};
use iris_base::{rt::CancelToken, text::hex_encode};
use iris_plugin_host::{
    ProfileMode,
    catalog::{LocalApproval, LocalTrust, bundled::Package},
    install::{InstallError, InstallStore},
    manifest::Registration,
};
use std::{
    fs,
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

#[path = "../../../../../crates/iris-plugin-host/tests/support/distribution.rs"]
pub(super) mod authority;

pub(in crate::ui) const KEY: (u64, u64) = (17, 23);

pub(super) fn scan(center: &mut PluginCenter, root: &Path) {
    let scan = center
        .scan_request(KEY)
        .unwrap()
        .open(root)
        .unwrap()
        .read(&CancelToken::new())
        .unwrap();
    center.reconcile(scan);
}

pub(in crate::ui) struct SignedScriptEnv {
    _dir: tempfile::TempDir,
    pub(super) root: PathBuf,
    pub(super) store: InstallStore,
    pub(super) trust: LocalTrust,
    pub(in crate::ui) center: PluginCenter,
}

impl SignedScriptEnv {
    pub(in crate::ui) fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        fs::create_dir(root.join("plugins")).unwrap();
        fs::create_dir(root.join("release")).unwrap();
        let trust = LocalTrust::default();
        let store = InstallStore::open(&root.join("plugins"), ProfileMode::Normal).unwrap();
        let mut center = PluginCenter::with_trust(ProfileMode::Normal, trust.clone());
        scan(&mut center, &root);
        Self {
            _dir: dir,
            root,
            store,
            trust,
            center,
        }
    }

    pub(super) fn install_vector_with_key(
        &mut self,
        public_key: [u8; 32],
        id: &str,
        version: &str,
        archive: &[u8],
        sha256: [u8; 32],
        sig: &[u8; 64],
    ) -> Registration {
        let release_dir = self.root.join("release").join(format!("{id}-{version}"));
        fs::create_dir_all(&release_dir).unwrap();
        let archive_name = format!("{id}-v{version}.irisplugin");
        let archive_path = release_dir.join(&archive_name);
        fs::write(&archive_path, archive).unwrap();
        fs::write(
            release_dir.join("SHA256SUMS"),
            format!("{}  {archive_name}\n", hex_encode(&sha256)),
        )
        .unwrap();
        fs::write(release_dir.join("SHA256SUMS.sig"), sig).unwrap();

        let now = SystemTime::now();
        self.trust
            .approve_local(
                LocalApproval {
                    public_key,
                    repository: format!("test/{}", id.replace('.', "-")),
                    plugin_id: id.to_owned(),
                    version: version.to_owned(),
                    sha256,
                    host_version: env!("CARGO_PKG_VERSION").into(),
                    approved_at: now - Duration::from_secs(60),
                    valid_until: now + Duration::from_secs(3600),
                    allow_rollback: false,
                },
                &release_dir,
            )
            .unwrap();
        self.store
            .install(
                self.store.review(&archive_path, &self.trust).unwrap(),
                &self.trust,
            )
            .unwrap();
        scan(&mut self.center, &self.root);
        find_owner(&self.center, id)
    }
}

pub(super) fn find_owner(center: &PluginCenter, id: &str) -> Registration {
    let snap = center.snapshot(ProfileMode::Normal, Filters::default(), None);
    snap.items
        .iter()
        .find(|item| item.owner.id() == id)
        .and_then(|item| item.owner.registration())
        .expect("installed plugin registered")
        .clone()
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xffff_ffff_u32;
    for &b in bytes {
        crc ^= u32::from(b);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xedb8_8320 & (crc & 1).wrapping_neg());
        }
    }
    !crc
}

pub(super) fn stored_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let push16 =
        |b: &mut Vec<u8>, v: &[u16]| v.iter().for_each(|x| b.extend_from_slice(&x.to_le_bytes()));
    let push32 =
        |b: &mut Vec<u8>, v: &[u32]| v.iter().for_each(|x| b.extend_from_slice(&x.to_le_bytes()));
    let (mut out, mut central) = (Vec::new(), Vec::new());
    for &(name, data) in entries {
        let (offset, crc, len, nlen) = (
            out.len() as u32,
            crc32(data),
            data.len() as u32,
            name.len() as u16,
        );
        push32(&mut out, &[0x0403_4b50]);
        push16(&mut out, &[20, 0, 0, 0, 0x0021]);
        push32(&mut out, &[crc, len, len]);
        push16(&mut out, &[nlen, 0]);
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(data);

        push32(&mut central, &[0x0201_4b50]);
        push16(&mut central, &[0x0314, 20, 0, 0, 0, 0x0021]);
        push32(&mut central, &[crc, len, len]);
        push16(&mut central, &[nlen, 0, 0, 0, 0]);
        push32(&mut central, &[0, offset]);
        central.extend_from_slice(name.as_bytes());
    }
    let (cd_offset, cd_len, count) = (out.len() as u32, central.len() as u32, entries.len() as u16);
    out.extend_from_slice(&central);
    push32(&mut out, &[0x0605_4b50]);
    push16(&mut out, &[0, 0, count, count]);
    push32(&mut out, &[cd_len, cd_offset]);
    push16(&mut out, &[0]);
    out
}

impl SignedScriptEnv {
    pub(in crate::ui) fn install_source(&mut self, id: &str, login: bool) {
        let mut manifest: serde_json::Value = serde_json::from_str(include_str!(
            "../../../../../plugins/bundled/webdav/plugin.json"
        ))
        .unwrap();
        manifest["id"] = id.into();
        manifest["author"] = "Fixture".into();
        manifest["commands"][0]["id"] = "mount_directory".into();
        manifest["commands"][0]["title"] = "Open fixture collection".into();
        manifest["source_provider"]["add_command_id"] = "mount_directory".into();
        if !login {
            manifest["permissions"] = serde_json::json!(["media_source", "net_http"]);
        }
        let version = manifest["version"].as_str().unwrap();
        let archive = stored_zip(&[
            ("plugin.json", manifest.to_string().as_bytes()),
            (
                "plugin.js",
                include_bytes!("../../../../../plugins/bundled/webdav/plugin.js"),
            ),
        ]);
        self.install_archive(id, version, &archive);
    }

    pub(super) fn install_archive(
        &mut self,
        id: &str,
        version: &str,
        archive: &[u8],
    ) -> Registration {
        use ring::{
            digest::{SHA256, digest},
            rand::SystemRandom,
            signature::{Ed25519KeyPair, KeyPair},
        };
        let sha256: [u8; 32] = digest(&SHA256, archive).as_ref().try_into().unwrap();
        let raw = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).unwrap();
        let key = Ed25519KeyPair::from_pkcs8(raw.as_ref()).unwrap();
        let sums = format!("{}  {id}-v{version}.irisplugin\n", hex_encode(&sha256));
        self.install_vector_with_key(
            key.public_key().as_ref().try_into().unwrap(),
            id,
            version,
            archive,
            sha256,
            key.sign(sums.as_bytes()).as_ref().try_into().unwrap(),
        )
    }
}
