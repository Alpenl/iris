//! Test credentials live in the *selected fixture*, outside the release
//! directory. No discovery, archive metadata, or checksum filename supplies a
//! key, source, host requirement, validity interval or expected archive hash.
use super::{
    package::grouped,
    store::{Result, Scope, current_root, open_store},
};
use iris_base::{
    bounded_json,
    fs_util::{self, FileStamp},
    rt::CancelToken,
    text::hex_encode,
};
use iris_data::Profile;
use iris_plugin_host::{
    Capability,
    catalog::{LocalApproval, LocalTrust},
    install::{InstallError, InstallReview, InstallStore, ReleaseVerifier, VerifiedRelease},
    manifest::{Manifest, supports_viewer},
};
use serde::Deserialize;
use std::{
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

#[cfg(test)]
use super::super::{jobs, playback};
#[cfg(test)]
mod tests;

pub(super) const UNAVAILABLE: &str = "无法访问测试资料，请检查独立审批和离线测试包。";
pub(super) const INSTALLED: &str = "已安装测试包，未启用或授权。命令请查看“功能”，来源请在“浏览来源”启用，查看器请从所选文件进入。";

pub(super) fn problem(error: InstallError) -> &'static str {
    match error {
        InstallError::Stale => super::STALE,
        InstallError::Expired => "测试审批尚未生效或已过期，请重新生成测试材料。",
        InstallError::Revoked => "该测试版的信任已撤销，无法继续。",
        InstallError::Untrusted | InstallError::SourceChanged => {
            "测试公钥、来源、版本、签名或包摘要无法核验。"
        }
        InstallError::ReadOnly => {
            "开发测试入口只接收无依赖的通知、挑片、单文件只读查看器、只读来源或已核对的学习面板测试包。"
        }
        InstallError::Pinned => "已固定此版本，未更新测试包。",
        InstallError::Conflict => "版本已安装或与保留的安装记录冲突，请使用独立的新测试资料。",
        _ => UNAVAILABLE,
    }
}

pub(in crate::ui::plugins) const APPROVAL_LIMIT: usize = 4096;
pub(in crate::ui::plugins) const SUMS_LIMIT: usize = 64 * 1024;

#[derive(Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub(in crate::ui::plugins) struct Approval {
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
    pub(in crate::ui::plugins) fn decode(bytes: &[u8]) -> Result<LocalApproval> {
        let a: Self = bounded_json::decode_exact(bytes, APPROVAL_LIMIT)
            .map_err(|_| InstallError::Untrusted)?;
        if a.host_version != env!("CARGO_PKG_VERSION")
            || !a.version.starts_with("0.0.")
            || !matches!(a.valid_until.checked_sub(a.approved_at), Some(1..=3600))
        {
            return Err(InstallError::Untrusted);
        }
        let time = |s| {
            UNIX_EPOCH
                .checked_add(Duration::from_secs(s))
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

pub(in crate::ui::plugins) fn checked_directory(path: &Path) -> Result<()> {
    let meta = path.symlink_metadata()?;
    if !meta.is_dir() || fs_util::is_symlink_or_reparse(&meta) || path.canonicalize()? != path {
        return Err(InstallError::UnsafePath);
    }
    Ok(())
}

pub(in crate::ui::plugins) fn read(path: &Path, limit: usize) -> Result<(Vec<u8>, FileStamp)> {
    fs_util::read_stamped_file_bounded(path, limit)?.ok_or(InstallError::Untrusted)
}

pub(in crate::ui::plugins) struct Source {
    fixture: PathBuf,
    scope: Scope,
    store: InstallStore,
    trust: LocalTrust,
}

pub(in crate::ui::plugins) fn supported(manifest: &Manifest) -> bool {
    if manifest.entry.is_none() || !manifest.dependencies.is_empty() {
        return false;
    }
    if let Some(provider) = &manifest.source_provider {
        return iris_plugin_host::webdav::declares_provider(manifest)
            && matches!(manifest.commands.as_slice(), [cmd] if cmd.id == provider.add_command_id)
            && manifest.permissions.iter().all(|cap| {
                matches!(
                    cap,
                    Capability::MediaSource | Capability::NetHttp | Capability::Secrets
                )
            })
            && manifest.viewer.is_none()
            && manifest.settings_command_id.is_none()
            && manifest.local_files.is_empty()
            && manifest.sources.is_empty()
            && manifest.dock_panels.is_empty()
            && manifest.preset.is_none()
            && manifest.theme.is_none()
            && manifest.workbench.is_none()
            && manifest.subscribe_events.is_empty()
            && manifest.sensitive_keys.is_empty()
            && manifest.viewport_gestures.is_empty()
            && manifest.delivery_contracts.is_empty()
            && manifest.url_patterns.is_empty()
            && manifest.auto_rules.is_empty()
            && manifest.component_slots.is_empty()
            && manifest.subtitle_transfer.is_none()
            && manifest.network == Default::default();
    }
    if manifest.permissions == [Capability::Notifications] {
        return !manifest.commands.is_empty() && manifest.viewer.is_none();
    }
    if manifest.settings_command_id.is_some()
        || !manifest.local_files.is_empty()
        || !manifest.sources.is_empty()
        || !manifest.dock_panels.is_empty()
        || manifest.preset.is_some()
        || manifest.theme.is_some()
        || manifest.workbench.is_some()
        || !manifest.subscribe_events.is_empty()
    {
        return false;
    }
    if manifest.permissions == [Capability::UiModal, Capability::Annotations] {
        return manifest.entry.as_deref() == Some("plugin.wasm")
            && manifest.viewer.is_none()
            && matches!(manifest.commands.as_slice(), [c] if c.id == iris_plugin_host::runner::PHOTO_COMPARE);
    }
    manifest.permissions == [Capability::ReadSelectedResource]
        && supports_viewer(manifest)
        && manifest.commands.is_empty()
        && manifest.viewport_gestures.is_empty()
        && manifest.delivery_contracts.is_empty()
        && manifest.url_patterns.is_empty()
        && manifest.auto_rules.is_empty()
        && manifest.component_slots.is_empty()
        && manifest.subtitle_transfer.is_none()
        && manifest.network == Default::default()
}

const LEARNING_SOURCE: &str = "offline/learning-fixture";

fn desktop_supported(approval: &LocalApproval, manifest: &Manifest) -> bool {
    use Capability::*;
    use iris_plugin_host::{highlights::COMMANDS, runner::declares_panel};

    if approval.plugin_id != manifest.id || approval.version != manifest.version {
        return false;
    }
    if approval.repository != LEARNING_SOURCE {
        return supported(manifest);
    }
    // The signed development source can exercise precisely these two
    // contracts. Author and display strings belong to the approved package.
    let (commands, events): (&[&str], &[&str]) = match manifest.permissions.as_slice() {
        [UiDockPanel, ReadState, ReadSubtitleCue, InsertVideoFrame] => {
            (&["study"], &["dock_panel", "text_area"])
        }
        [UiDockPanel, ReadState, ControlPlayback, ReadMediaAudio] => (&COMMANDS, &["dock_panel"]),
        _ => return false,
    };
    manifest.version == "0.0.1"
        && manifest.api_version.as_deref() == Some("0.0.9")
        && manifest.protocol == 2
        && manifest.abi == 2
        && manifest.network == Default::default()
        && manifest.local_files.is_empty()
        && manifest.viewer.is_none()
        && manifest.viewport_gestures.is_empty()
        && manifest.sources.is_empty()
        && manifest.source_provider.is_none()
        && manifest.theme.is_none()
        && manifest.url_patterns.is_empty()
        && manifest.sensitive_keys.is_empty()
        && manifest.settings_command_id.is_none()
        && manifest.preset.is_none()
        && manifest.workbench.is_none()
        && manifest.locales.is_none()
        && manifest.subtitle_transfer.is_none()
        && manifest.component_slots.is_empty()
        && manifest.auto_rules.is_empty()
        && manifest.dependencies.is_empty()
        && manifest.delivery_contracts.is_empty()
        && manifest.subscribe_events == events
        && manifest.commands.len() == commands.len()
        && manifest.dock_panels.len() == commands.len()
        && commands.iter().enumerate().all(|(i, &id)| {
            let command = &manifest.commands[i];
            let panel = &manifest.dock_panels[i];
            command.id == id
                && command.subtitle.is_none()
                && command.shortcut_hint.is_none()
                && !command.context_menu
                && panel.id == id
                && panel.title == command.title
                && panel.default_edge == Default::default()
                && panel.speech.is_none()
                && declares_panel(manifest, id)
        })
}

pub(in crate::ui::plugins) enum ReviewKind {
    Desktop,
    #[cfg(test)]
    ModelExercise,
    #[cfg(test)]
    PlaybackExercise,
}

fn fixture_files(fixture: &Path, id: &str, version: &str) -> Result<[PathBuf; 4]> {
    let trust = fixture.join("trust");
    let release = fixture.join("release");
    checked_directory(&trust)?;
    checked_directory(&release)?;
    Ok([
        trust.join("approval.json"),
        release.join("SHA256SUMS"),
        release.join("SHA256SUMS.sig"),
        release.join(format!("{id}-v{version}.irisplugin")),
    ])
}

impl Source {
    pub(in crate::ui::plugins) fn open(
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
        Ok(Self {
            fixture,
            scope,
            store: open_store(profile, scope, existing, cancel)?,
            trust,
        })
    }

    pub(in crate::ui::plugins) fn review(self, cancel: &CancelToken) -> Result<Review> {
        self.review_for(cancel, ReviewKind::Desktop)
    }

    pub(in crate::ui::plugins) fn review_for(
        self,
        cancel: &CancelToken,
        kind: ReviewKind,
    ) -> Result<Review> {
        if cancel.is_cancelled() {
            return Err(InstallError::Stale);
        }
        let trust_dir = self.fixture.join("trust");
        let release_dir = self.fixture.join("release");
        checked_directory(&trust_dir)?;
        checked_directory(&release_dir)?;
        let (bytes, key_stamp) = read(&trust_dir.join("approval.json"), APPROVAL_LIMIT)?;
        let approval = Approval::decode(&bytes)?;
        let (sums, sums_stamp) = read(&release_dir.join("SHA256SUMS"), SUMS_LIMIT)?;
        let (signature, sig_stamp) = read(&release_dir.join("SHA256SUMS.sig"), 64)?;
        let preview = LocalTrust::default();
        preview.approve(approval.clone(), &sums, &signature)?;
        if matches!(
            self.trust.verify(&approval.plugin_id, &approval.version),
            Err(InstallError::Revoked)
        ) {
            return Err(InstallError::Revoked);
        }
        let archive = release_dir.join(format!(
            "{}-v{}.irisplugin",
            approval.plugin_id, approval.version
        ));
        let archive_stamp = FileStamp::read(&archive)?.ok_or(InstallError::Stale)?;
        let package = self.store.review(&archive, &preview)?;
        let eligible = match kind {
            ReviewKind::Desktop => desktop_supported(&approval, package.manifest()),
            #[cfg(test)]
            ReviewKind::ModelExercise => jobs::eligible(&approval, package.manifest()),
            #[cfg(test)]
            ReviewKind::PlaybackExercise => playback::eligible(&approval, package.manifest()),
        };
        if !eligible {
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

pub(in crate::ui::plugins) struct Proof {
    source: Source,
    pub(in crate::ui::plugins) approval: LocalApproval,
    sums: Vec<u8>,
    signature: Vec<u8>,
    stamps: [FileStamp; 4],
}

impl Proof {
    fn check_material(&self, cancel: &CancelToken) -> Result<()> {
        if cancel.is_cancelled() {
            return Err(InstallError::Stale);
        }
        let files = fixture_files(
            &self.source.fixture,
            &self.approval.plugin_id,
            &self.approval.version,
        )?;
        for (file, stamp) in files.iter().zip(&self.stamps) {
            FileStamp::verify(file, Some(stamp)).map_err(|_| InstallError::Stale)?;
        }
        Ok(())
    }
}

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

pub(in crate::ui::plugins) struct Review {
    pub(in crate::ui::plugins) package: InstallReview,
    pub(in crate::ui::plugins) proof: Proof,
}

impl Review {
    pub(super) fn summary(&self) -> String {
        let approval = &self.proof.approval;
        let package = &self.package;
        let source = package.source();
        let manifest = package.manifest();
        let ts = |t: SystemTime| t.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
        let operation = if package.prior_version().is_some() {
            "更新已安装的测试包"
        } else {
            "安装离线测试包"
        };
        let permissions = if manifest.source_provider.is_some() {
            if manifest.permissions.contains(&Capability::Secrets) {
                "声明媒体来源、网络访问和凭据权限。在“浏览来源”另行启用，确认目录和身份后才连接。"
            } else {
                "声明媒体来源和网络访问权限。在“浏览来源”另行启用，确认匿名只读目录后才连接。"
            }
        } else if manifest.permissions == [Capability::Notifications] {
            "声明权限仅限发送通知。请另行确认本窗的单次通知预览。"
        } else if supports_viewer(manifest) {
            "仅声明单文件只读权限。需从来源另行选择文件并逐次授权。"
        } else if manifest.permissions.contains(&Capability::UiDockPanel) {
            if manifest.permissions.contains(&Capability::ReadMediaAudio) {
                "高能片段可请求打开面板、读取播放状态、控制播放和读取媒体音频。需逐次确认，音频分析另行授权。"
            } else {
                "媒体笔记可请求打开面板和读取播放状态。摘录字幕和插入视频帧需另外授权。"
            }
        } else {
            "声明照片比较对话框和标注权限。另行确认比较，评分与筛选复制需单独授权。\nCompare photos. Ratings and filtered copies require separate permission."
        };
        format!(
            "{operation} · {} {} · {} 字节\n来源 · {} · 仅限当前开发资料\n\
             公钥 SHA-256 · {}\n包 SHA-256 · {}\n\
             宿主 {} · 审批有效期（Unix 秒）{} 至 {}\n\
             本地签名已核验，未联网查询撤销状态。\n\
             {} 条命令 · 无依赖 · {permissions}\n\
             安装不会授权或执行。退出程序后测试信任失效。",
            manifest.id,
            manifest.version,
            package.size(),
            source.repository,
            grouped(&source.publisher),
            grouped(&hex_encode(&package.sha256())),
            approval.host_version,
            ts(approval.approved_at),
            ts(approval.valid_until),
            manifest.commands.len(),
        )
    }

    pub(in crate::ui::plugins) fn install(
        self,
        profile: &Profile,
        cancel: &CancelToken,
    ) -> Result<()> {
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
            if !prior {
                trust.revoke_version(&approval.plugin_id, &approval.version);
            }
            return Err(problem);
        }
        Ok(())
    }
}
