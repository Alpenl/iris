//! Local synthetic releases. No credentials, network or plugin execution.
use iris_base::text::hex_encode;
use iris_core::{
    ProfileMode,
    resource::{ReadPurpose, ReadScope, ResourceId},
};
use iris_plugin_host::{
    catalog::{LocalApproval, LocalTrust},
    grants::{Requester, Scope},
    install::InstallStore,
    jobs::{
        Approval, Bytes, Error, Host, Jobs, Journal, PCM_LINEAR, Priority, Request, Visibility,
    },
    manifest::{ManifestIndex, Registration},
    session::Session,
};
use ring::{
    digest::{SHA256, digest},
    signature::{Ed25519KeyPair, KeyPair},
};
use std::{
    collections::BTreeMap,
    fs,
    io::{Cursor, Write},
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant, SystemTime},
};
use zip::{ZipWriter, write::SimpleFileOptions};

pub const SCOPE: Scope = Scope::normal(1, 12, 13, 14);
pub const LOUD: &[u8] = b"[-100,1,0]";
pub const QUIET: &[u8] = b"[100,-1,0]";
pub const PUBLIC: Visibility = Visibility::PublicReadOnly;

pub fn expires() -> Instant {
    Instant::now() + Duration::from_secs(60)
}

pub fn jobs() -> Jobs {
    Jobs::new(1, ProfileMode::Normal, 32 * 1024).unwrap()
}

pub struct Fixture {
    pub index: ManifestIndex,
    pub trust: LocalTrust,
    store: InstallStore,
    pub(super) temp: PathBuf,
}

impl Fixture {
    pub fn new() -> Self {
        static SERIAL: AtomicU64 = AtomicU64::new(1);
        let root = std::env::temp_dir().join(format!(
            "iris-jobs-{}-{}",
            std::process::id(),
            SERIAL.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).unwrap();
        let temp = root.canonicalize().unwrap();
        fs::create_dir(temp.join("plugins")).unwrap();
        Self {
            index: ManifestIndex::default(),
            trust: LocalTrust::default(),
            store: InstallStore::open(&temp.join("plugins"), ProfileMode::Normal).unwrap(),
            temp,
        }
    }

    pub fn host(&self) -> Host<'_, LocalTrust> {
        Host {
            index: &self.index,
            store: &self.store,
            trust: &self.trust,
        }
    }

    pub fn register(&mut self, id: &str) -> Registration {
        self.register_with_wasm(id, b"\0asm\x01\0\0\0")
    }

    pub fn register_with_wasm(&mut self, id: &str, wasm: &[u8]) -> Registration {
        let key = Ed25519KeyPair::from_seed_unchecked(&[21; 32]).unwrap();
        let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
        zip.start_file("plugin.json", SimpleFileOptions::default())
            .unwrap();
        let manifest = serde_json::json!({
            "id":id, "name":"Analysis", "version":"0.0.1", "api_version":"0.0.9",
            "protocol":2, "abi":2, "entry":"plugin.wasm", "subscribe_events":["content"],
            "permissions":["read_state","read_media_audio","ui_modal","net_http","upload_selection"]
        });
        zip.write_all(manifest.to_string().as_bytes()).unwrap();
        zip.start_file("plugin.wasm", SimpleFileOptions::default())
            .unwrap();
        zip.write_all(wasm).unwrap();
        let bytes = zip.finish().unwrap().into_inner();
        let sha = digest(&SHA256, &bytes);
        let name = format!("{id}-v0.0.1.irisplugin");
        let path = self.temp.join(&name);
        fs::write(&path, bytes).unwrap();
        let sums = format!("{}  {name}\n", hex_encode(sha.as_ref()));
        let now = SystemTime::now();
        self.trust
            .approve(
                LocalApproval {
                    public_key: key.public_key().as_ref().try_into().unwrap(),
                    repository: "local/model-consumer".into(),
                    plugin_id: id.into(),
                    version: "0.0.1".into(),
                    sha256: sha.as_ref().try_into().unwrap(),
                    host_version: env!("CARGO_PKG_VERSION").into(),
                    approved_at: now - Duration::from_secs(10),
                    valid_until: now + Duration::from_secs(3600),
                    allow_rollback: false,
                },
                sums.as_bytes(),
                key.sign(sums.as_bytes()).as_ref(),
            )
            .unwrap();
        let review = self.store.review(&path, &self.trust).unwrap();
        self.store
            .install(review, &self.trust)
            .unwrap()
            .into_declaration()
            .register(&mut self.index, &self.trust)
            .unwrap()
    }

    pub fn authorize(&self, request: &Request<'_>) -> Session {
        let mut session = Session::enabled(request.owner.clone(), request.scope);
        session
            .grant(&self.index, Requester::User, request.access(), expires())
            .unwrap();
        session
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.temp).unwrap();
    }
}

pub struct Sample {
    pub id: ResourceId,
    pub visibility: Visibility,
    pub data: Vec<u8>,
    scope: ReadScope,
}

impl Sample {
    pub fn new(data: &[u8]) -> Self {
        let len = data.len() as u64;
        Self {
            id: ResourceId {
                profile: 1,
                account: 5,
                source: 6,
                object: 10,
                revision: 1,
                representation: 8,
            },
            visibility: PUBLIC,
            data: data.into(),
            scope: ReadScope::new(
                len,
                ReadPurpose::Component,
                0..len,
                expires(),
                Instant::now(),
            )
            .unwrap(),
        }
    }

    pub fn audio(level: i16, frames: usize) -> Self {
        let mut pcm = Self::new(&level.to_le_bytes().repeat(frames * 320));
        pcm.id.object = 14;
        pcm
    }

    pub fn bytes(&self) -> Bytes<'_> {
        Bytes {
            id: self.id,
            visibility: self.visibility,
            scope: &self.scope,
            data: &self.data,
        }
    }

    pub fn approval(&self) -> Approval {
        Approval {
            id: "sample.detector".into(),
            version: format!("0.0.{}", self.id.revision),
            variant: PCM_LINEAR.into(),
            license: "CC0".into(),
            source: self.id,
            visibility: self.visibility,
            bytes: self.data.len(),
            sha256: digest(&SHA256, &self.data).as_ref().try_into().unwrap(),
        }
    }

    pub fn install(&self, fx: &Fixture, queue: &mut Jobs, owner: &Registration) {
        queue
            .install(&fx.host(), owner, self.approval(), "CC0", self.bytes())
            .unwrap();
    }

    pub fn request<'a>(&'a self, owner: &'a Registration, id: u64) -> Request<'a> {
        Request {
            id,
            owner,
            scope: SCOPE,
            pcm: self.bytes(),
            priority: Priority::Background,
        }
    }
}

/// The only test double for persistence. Enforces the same compare-and-swap
/// rule as the profile writer, including a failure after irreversible handoff.
#[derive(Default)]
pub struct Records {
    pub rows: BTreeMap<(u64, u64), (u64, Vec<u8>)>,
    pub fail_revision: Option<u64>,
}

impl Journal for Records {
    fn load(&self, profile: u64, id: u64) -> Result<Option<(u64, Vec<u8>)>, Error> {
        Ok(self.rows.get(&(profile, id)).cloned())
    }
    fn commit(
        &mut self,
        profile: u64,
        id: u64,
        expected: Option<u64>,
        value: &[u8],
    ) -> Result<u64, Error> {
        if self.rows.get(&(profile, id)).map(|v| v.0) != expected {
            return Err(Error::Changed);
        }
        let revision = expected.unwrap_or(0) + 1;
        if self.fail_revision == Some(revision) {
            return Err(Error::Journal);
        }
        self.rows
            .insert((profile, id), (revision, value.to_owned()));
        Ok(revision)
    }
}
