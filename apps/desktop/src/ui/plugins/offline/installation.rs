//! Test credentials live in the *selected fixture*, outside the release
//! directory. No discovery, archive metadata, or checksum filename supplies a
//! key, source, host requirement, validity interval or expected archive hash.
use iris_base::{
    bounded_json,
    fs_util::{self, FileStamp},
    rt::CancelToken,
    text::hex_encode,
};
use iris_data::Profile;
use iris_plugin_host::{
    Capability, ProfileMode,
    catalog::{LocalApproval, LocalTrust},
    install::{InstallError, InstallReview, InstallStore, ReleaseVerifier, VerifiedRelease},
};
use serde::Deserialize;
use std::{
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

#[cfg(test)]
mod tests;

type Result<T> = std::result::Result<T, InstallError>;
type Scope = (u64, u64);
const APPROVAL_LIMIT: usize = 4096;
const SUMS_LIMIT: usize = 64 * 1024;

/// Private input to the devtools fixture only. The signed document remains
/// the author's unmodified SHA256SUMS, verified by the regular host.
#[derive(Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
struct Approval {
    public_key: [u8; 32],
    repository: String,
    plugin_id: String,
    version: String,
    sha256: [u8; 32],
    host_version: String,
    approved_at: u64,
    valid_until: u64,
}

impl Approval {
    fn decode(bytes: &[u8]) -> Result<LocalApproval> {
        let a: Self = bounded_json::decode_exact(bytes, APPROVAL_LIMIT)
            .map_err(|_| InstallError::Untrusted)?;
        if a.host_version != env!("CARGO_PKG_VERSION")
            || !a.version.starts_with("0.0.")
            || !matches!(a.valid_until.checked_sub(a.approved_at), Some(1..=3600))
        {
            return Err(InstallError::Untrusted);
        }
        let time = |seconds| {
            UNIX_EPOCH
                .checked_add(Duration::from_secs(seconds))
                .ok_or(InstallError::Expired)
        };
        Ok(LocalApproval {
            public_key: a.public_key,
            repository: a.repository,
            plugin_id: a.plugin_id,
            version: a.version,
            sha256: a.sha256,
            host_version: a.host_version,
            approved_at: time(a.approved_at)?,
            valid_until: time(a.valid_until)?,
            allow_rollback: false,
        })
    }
}

fn checked_directory(path: &Path) -> Result<()> {
    let meta = path.symlink_metadata()?;
    if !meta.is_dir() || fs_util::is_symlink_or_reparse(&meta) || path.canonicalize()? != path {
        return Err(InstallError::UnsafePath);
    }
    Ok(())
}

fn read(path: &Path, limit: usize) -> Result<(Vec<u8>, FileStamp)> {
    fs_util::read_stamped_file_bounded(path, limit)?.ok_or(InstallError::Untrusted)
}

fn current_root<'a>(profile: &'a Profile, scope: Scope, cancel: &CancelToken) -> Result<&'a Path> {
    if cancel.is_cancelled() || (profile.id(), profile.session_id()) != scope {
        return Err(InstallError::Stale);
    }
    Ok(profile.root()?)
}

pub(super) struct Source {
    fixture: PathBuf,
    scope: Scope,
    store: InstallStore,
    trust: LocalTrust,
}

impl Source {
    /// Run on the profile writer. A normal scan never creates this directory.
    pub(super) fn open(
        profile: &Profile,
        scope: Scope,
        existing: Option<InstallStore>,
        trust: LocalTrust,
        cancel: &CancelToken,
    ) -> Result<Self> {
        let root = current_root(profile, scope, cancel)?;
        let fixture = root.parent().ok_or(InstallError::UnsafePath)?.to_owned();
        checked_directory(&fixture.join("trust"))?;
        checked_directory(&fixture.join("release"))?;
        let path = root.join("plugins");
        if existing
            .as_ref()
            .is_some_and(|store| !store.belongs_to(&path))
        {
            return Err(InstallError::Stale);
        }
        let directory = &mut fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            directory.mode(0o700);
        }
        match directory.create(&path) {
            Ok(()) => {}
            Err(err) if err.kind() == ErrorKind::AlreadyExists => {}
            Err(err) => return Err(err.into()),
        }
        let fresh = InstallStore::open(&path, ProfileMode::Normal)?;
        current_root(profile, scope, cancel)?;
        Ok(Self {
            fixture,
            scope,
            store: existing.unwrap_or(fresh),
            trust,
        })
    }

    /// Signature and ZIP inspection run away from both GPUI and the writer.
    /// Cancelling a review must never populate a shared approval.
    pub(super) fn review(self, cancel: &CancelToken) -> Result<Review> {
        if cancel.is_cancelled() {
            return Err(InstallError::Stale);
        }
        let trust = self.fixture.join("trust");
        let release = self.fixture.join("release");
        checked_directory(&trust)?;
        checked_directory(&release)?;
        let (bytes, key_stamp) = read(&trust.join("approval.json"), APPROVAL_LIMIT)?;
        let approval = Approval::decode(&bytes)?;
        let (sums, sums_stamp) = read(&release.join("SHA256SUMS"), SUMS_LIMIT)?;
        let (signature, sig_stamp) = read(&release.join("SHA256SUMS.sig"), 64)?;
        let preview = LocalTrust::default();
        preview.approve(approval.clone(), &sums, &signature)?;
        if matches!(
            self.trust.verify(&approval.plugin_id, &approval.version),
            Err(InstallError::Revoked)
        ) {
            return Err(InstallError::Revoked);
        }
        // LocalTrust has now validated the ID, strict version and exact hash.
        let archive = release.join(format!(
            "{}-v{}.irisplugin",
            approval.plugin_id, approval.version
        ));
        let archive_stamp = FileStamp::read(&archive)?.ok_or(InstallError::Stale)?;
        let package = self.store.review(&archive, &preview)?;
        let manifest = package.manifest();
        if manifest.entry.is_none()
            || manifest.commands.is_empty()
            || manifest.permissions != [Capability::Notifications]
            || !manifest.dependencies.is_empty()
        {
            // This experiment has only a notification route. It cannot be
            // used to install undeclared dependencies or enable another UI.
            return Err(InstallError::ReadOnly);
        }
        let proof = Proof {
            source: self,
            approval,
            sums,
            signature,
            stamps: [key_stamp, sums_stamp, sig_stamp, archive_stamp],
        };
        proof.check_material(cancel)?;
        Ok(Review { package, proof })
    }
}

struct Proof {
    source: Source,
    approval: LocalApproval,
    sums: Vec<u8>,
    signature: Vec<u8>,
    stamps: [FileStamp; 4],
}

impl Proof {
    fn check_material(&self, cancel: &CancelToken) -> Result<()> {
        if cancel.is_cancelled() {
            return Err(InstallError::Stale);
        }
        let trust = self.source.fixture.join("trust");
        let release = self.source.fixture.join("release");
        checked_directory(&trust)?;
        checked_directory(&release)?;
        for (file, stamp) in [
            trust.join("approval.json"),
            release.join("SHA256SUMS"),
            release.join("SHA256SUMS.sig"),
            release.join(format!(
                "{}-v{}.irisplugin",
                self.approval.plugin_id, self.approval.version
            )),
        ]
        .iter()
        .zip(&self.stamps)
        {
            FileStamp::verify(file, Some(stamp)).map_err(|_| InstallError::Stale)?;
        }
        Ok(())
    }
}

/// InstallStore calls this guard again just before publishing the selection.
struct Guard<'a> {
    proof: &'a Proof,
    profile: &'a Profile,
    cancel: &'a CancelToken,
}

impl Guard<'_> {
    fn check(&self) -> Result<()> {
        let source = &self.proof.source;
        let root = current_root(self.profile, source.scope, self.cancel)?;
        if !source.store.belongs_to(&root.join("plugins"))
            || root.parent() != Some(source.fixture.as_path())
        {
            return Err(InstallError::Stale);
        }
        self.proof.check_material(self.cancel)
    }
}

impl ReleaseVerifier for Guard<'_> {
    fn verify(&self, id: &str, version: &str) -> Result<VerifiedRelease> {
        self.check()?;
        let approval = &self.proof.approval;
        if id != approval.plugin_id || version != approval.version {
            return Err(InstallError::Untrusted);
        }
        self.proof.source.trust.verify(id, version)
    }
}

pub(super) struct Review {
    package: InstallReview,
    proof: Proof,
}

impl Review {
    pub(super) fn summary(&self) -> String {
        let approval = &self.proof.approval;
        let package = &self.package;
        let source = package.source();
        let manifest = package.manifest();
        let grouped = |text: &str| {
            text.as_bytes()
                .chunks(16)
                .map(String::from_utf8_lossy)
                .collect::<Vec<_>>()
                .join(" ")
        };
        let timestamp = |time: SystemTime| {
            time.duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs()
        };
        let operation = if package.prior_version().is_some() {
            "更新已安装的测试包"
        } else {
            "安装离线测试包"
        };
        format!(
            "{operation} · {} {} · {} 字节\n来源 · {} · 仅限当前开发资料\n\
             公钥 SHA-256 · {}\n包 SHA-256 · {}\n\
             宿主 {} · 审批有效期（Unix 秒）{} 至 {}\n\
             本地签名已核验，未联网查询撤销状态。\n\
             {} 条命令 · 无依赖 · 声明权限仅限发送通知。\n\
             安装不会授权或执行。请另行确认本窗的单次通知预览，退出程序后测试信任失效。",
            manifest.id,
            manifest.version,
            package.size(),
            source.repository,
            grouped(&source.publisher),
            grouped(&hex_encode(&package.sha256())),
            approval.host_version,
            timestamp(approval.approved_at),
            timestamp(approval.valid_until),
            manifest.commands.len(),
        )
    }

    /// Called once on the profile writer, only after explicit confirmation.
    pub(super) fn install(self, profile: &Profile, cancel: &CancelToken) -> Result<()> {
        let Self { package, proof } = self;
        let guard = Guard {
            profile,
            proof: &proof,
            cancel,
        };
        guard.check()?;
        let trust = &proof.source.trust;
        let approval = &proof.approval;
        let prior = trust.verify(&approval.plugin_id, &approval.version).is_ok();
        trust.approve(approval.clone(), &proof.sums, &proof.signature)?;
        if let Err(problem) = proof.source.store.install(package, &guard) {
            // A failed transaction must not authorize a subsequently injected
            // selection. Never invalidate another successful window's receipt.
            if !prior {
                trust.revoke_version(&approval.plugin_id, &approval.version);
            }
            return Err(problem);
        }
        Ok(())
    }
}
