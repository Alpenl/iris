//! An ordinary picker supplies archive bytes only. The profile's independent
//! approval set is the sole authority, including at the publication boundary.
use super::store::{Result, Scope, current_root, open_store};
use crate::ui::plugins::presentation::permission_name;
use iris_base::{rt::CancelToken, semver::parse_semver, text::hex_encode};
use iris_data::Profile;
use iris_plugin_host::{
    Capability,
    catalog::{self, LocalTrust},
    install::{
        InstallError, InstallReview, InstallStore, ReleaseVerifier, SelectedRelease,
        VerifiedRelease,
    },
};
use std::{
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

#[cfg(test)]
mod tests;

type Window = (SystemTime, SystemTime);

pub(super) struct Source {
    scope: Scope,
    store: InstallStore,
    trust: LocalTrust,
}

impl Source {
    pub(super) fn open(
        profile: &Profile,
        scope: Scope,
        existing: Option<InstallStore>,
        trust: LocalTrust,
        cancel: &CancelToken,
    ) -> Result<Self> {
        let store = open_store(profile, scope, existing, cancel)?;
        Ok(Self {
            scope,
            store,
            trust,
        })
    }

    pub(super) fn review(self, path: &Path, cancel: &CancelToken) -> Result<Review> {
        if cancel.is_cancelled() {
            return Err(InstallError::Stale);
        }
        if path
            .extension()
            .is_none_or(|ext| !ext.eq_ignore_ascii_case("irisplugin"))
        {
            return Err(InstallError::Archive);
        }
        self.trust.restore_revocations(&self.store)?;
        let package = self.store.review(path, &self.trust)?;
        let window = self.trust.review_window(&package)?;
        let prior = self.store.selected(&package.manifest().id)?;
        if package.prior_version() != prior.as_ref().map(SelectedRelease::version)
            || cancel.is_cancelled()
        {
            return Err(InstallError::Stale);
        }
        // Compare on the picker worker. A selection record alone cannot tell us
        // what the prior package declared or whether it is still trusted.
        let changes = match &prior {
            None => String::new(),
            Some(selected) => match self.store.current(selected.id(), &self.trust) {
                Ok(Some(old)) if old.matches_selection(selected) => update_summary(
                    &catalog::changes(&package, &old)?,
                    &old.manifest().permissions,
                    &package.manifest().permissions,
                ),
                Ok(_) | Err(InstallError::Stale) => return Err(InstallError::Stale),
                // A damaged or revoked old package must not block its replacement.
                Err(_) => {
                    if self
                        .store
                        .selected(selected.id())?
                        .is_none_or(|now| !now.same_selection(selected))
                    {
                        return Err(InstallError::Stale);
                    }
                    "无法核验当前版本，权限和依赖变化未知。请逐项核对新版本声明。\n".to_owned()
                }
            },
        };
        if cancel.is_cancelled() {
            return Err(InstallError::Stale);
        }
        Ok(Review {
            source: self,
            prior,
            operation: Operation::Install(Box::new(package), window, changes),
        })
    }

    fn check(&self, profile: &Profile, cancel: &CancelToken) -> Result<()> {
        let root = current_root(profile, self.scope, cancel)?;
        if !self.store.belongs_to(&root.join("plugins")) {
            return Err(InstallError::Stale);
        }
        Ok(())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Management {
    Pin,
    Uninstall,
    Revoke,
}

enum Operation {
    Install(Box<InstallReview>, Window, String),
    Manage(Management),
}

pub(super) struct Review {
    source: Source,
    prior: Option<SelectedRelease>,
    operation: Operation,
}

impl Review {
    pub(super) fn manage(
        scope: Scope,
        store: InstallStore,
        trust: LocalTrust,
        prior: SelectedRelease,
        action: Management,
    ) -> Self {
        Self {
            source: Source {
                scope,
                store,
                trust,
            },
            prior: Some(prior),
            operation: Operation::Manage(action),
        }
    }

    pub(super) fn prior(&self) -> Option<&SelectedRelease> {
        self.prior.as_ref()
    }

    pub(super) fn revoking(&self) -> bool {
        matches!(self.operation, Operation::Manage(Management::Revoke))
    }

    pub(super) fn is_destructive(&self) -> bool {
        matches!(
            self.operation,
            Operation::Manage(Management::Uninstall | Management::Revoke)
        )
    }

    pub(super) fn labels(&self) -> (&'static str, &'static str) {
        match &self.operation {
            Operation::Install(..) if self.prior.is_some() => ("核对离线更新", "仅更新，不授权"),
            Operation::Install(..) => ("核对离线安装", "仅安装，不授权"),
            Operation::Manage(Management::Pin)
                if self.prior().is_some_and(SelectedRelease::pinned) =>
            {
                ("取消版本固定", "确认取消固定")
            }
            Operation::Manage(Management::Pin) => ("固定当前版本", "确认固定"),
            Operation::Manage(Management::Uninstall) => ("卸载插件", "确认卸载"),
            Operation::Manage(Management::Revoke) => ("撤销此版本信任", "确认撤销信任"),
        }
    }

    pub(super) fn summary(&self) -> String {
        if let Operation::Install(package, window, changes) = &self.operation {
            return installation_summary(package, *window, changes);
        }
        let Some(active) = self.prior() else {
            return super::STALE.to_owned();
        };
        let change = match self.operation {
            Operation::Manage(Management::Pin) if active.pinned() => {
                "允许以后手动更新。不会自动更新或授予权限。"
            }
            Operation::Manage(Management::Pin) => "固定此版本，取消固定前阻止更新和回退。",
            Operation::Manage(Management::Uninstall) => {
                "移除此资料的安装选择。保留归档、版本固定记录和用户作品。重新安装需再次核验和授权。"
            }
            Operation::Manage(Management::Revoke) => {
                "在此资料中永久阻止该版本安装、运行或回退。保留安装记录和用户作品，可另行卸载。"
            }
            Operation::Install(..) => return super::STALE.to_owned(),
        };
        // An unverified selection may contain an arbitrary publisher or version.
        // Never display those labels as authority, even on a removal prompt.
        let trust = &self.source.trust;
        let source = trust
            .verify(active.id(), active.version())
            .ok()
            .filter(|release| {
                release.sha256 == active.sha256() && &release.source == active.source()
            })
            .and_then(|release| {
                let approved = trust.approved_at(active.id(), active.version()).ok()?;
                Some(format!(
                    "已核来源 · {}\n公钥 SHA-256 · {}\n审批时间 {} · 到期时间 {}\n未联网查询最新撤销状态。",
                    release.source.repository,
                    grouped(&release.source.publisher),
                    utc(approved),
                    utc(release.valid_until),
                ))
            })
            .unwrap_or_else(|| "来源未核验".to_owned());
        let version = parse_semver(active.version())
            .map_or_else(|| "本机选择记录".to_owned(), |v| format!("版本 {v}"));
        let pinned = if active.pinned() {
            "已固定"
        } else {
            "未固定"
        };
        format!(
            "{} · {version} · {pinned}\n{source}\n包 SHA-256 · {}\n{change}\n确认后会停止此资料各窗口的相关功能并收回本次授权。",
            active.id(),
            grouped(&hex_encode(&active.sha256())),
        )
    }

    pub(super) fn apply(self, profile: &Profile, cancel: &CancelToken) -> Result<&'static str> {
        let Self {
            source,
            prior,
            operation,
        } = self;
        source.check(profile, cancel)?;
        let store = &source.store;
        if let Operation::Install(package, window, _) = operation {
            source.trust.restore_revocations(store)?;
            store.install(
                *package,
                &Guard {
                    source: &source,
                    profile,
                    cancel,
                    window,
                },
            )?;
            return Ok("已安装到本资料，未启用或授权。");
        }
        let selected = prior.as_ref().ok_or(InstallError::Stale)?;
        match operation {
            Operation::Manage(Management::Pin) => {
                store.set_selection_pinned(selected, !selected.pinned())?;
                Ok(if selected.pinned() {
                    "已取消固定。"
                } else {
                    "已固定当前版本。"
                })
            }
            Operation::Manage(Management::Uninstall) => {
                store.uninstall(selected)?;
                Ok("已卸载，归档、固定记录和用户作品均保留。")
            }
            Operation::Manage(Management::Revoke) => {
                // The center must already have stopped instances and blocked the
                // reviewed identity. Persist that decision even if it was removed.
                if !matches!(
                    source.trust.verify(selected.id(), selected.version()),
                    Err(InstallError::Revoked)
                ) {
                    return Err(InstallError::Stale);
                }
                source.trust.persist_revocations(store)?;
                Ok("已撤销此版本的信任，重启后仍会阻止安装和运行。")
            }
            Operation::Install(..) => Err(InstallError::Stale),
        }
    }
}

struct Guard<'a> {
    source: &'a Source,
    profile: &'a Profile,
    cancel: &'a CancelToken,
    window: Window,
}

impl ReleaseVerifier for Guard<'_> {
    fn verify(&self, id: &str, version: &str) -> Result<VerifiedRelease> {
        self.source.check(self.profile, self.cancel)?;
        let trust = &self.source.trust;
        let release = trust.verify(id, version)?;
        if (trust.approved_at(id, version)?, release.valid_until) != self.window {
            return Err(InstallError::Stale);
        }
        Ok(release)
    }
}

pub(super) fn grouped(value: &str) -> String {
    value
        .as_bytes()
        .chunks(16)
        .map(String::from_utf8_lossy)
        .collect::<Vec<_>>()
        .join(" ")
}

/// Show the exact UTC second, with no dependence on a profile's locale or
/// system time zone. The supported calendar range also bounds the year loop.
pub(super) fn utc(time: SystemTime) -> String {
    let Ok(elapsed) = time.duration_since(UNIX_EPOCH) else {
        return "1970 年以前".into();
    };
    let seconds = elapsed.as_secs();
    if seconds > 253_402_300_799 {
        return format!("Unix 秒 {seconds}");
    }
    let mut days = seconds / 86_400;
    let mut year = 1970_u64;
    let leap = loop {
        let leap = u64::from(
            year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400)),
        );
        if days < 365 + leap {
            break leap;
        }
        days -= 365 + leap;
        year += 1;
    };
    let mut month = 1;
    for length in [31, 28 + leap, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31] {
        if days < length {
            break;
        }
        days -= length;
        month += 1;
    }
    format!(
        "{year}-{month:02}-{:02} {:02}:{:02}:{:02} UTC",
        days + 1,
        seconds / 3600 % 24,
        seconds / 60 % 60,
        seconds % 60
    )
}

fn permission_list(permissions: &[Capability]) -> String {
    if permissions.is_empty() {
        return "无".to_owned();
    }
    permissions
        .iter()
        .map(|&cap| permission_name(cap))
        .collect::<Vec<_>>()
        .join("、")
}

fn update_summary(
    changes: &catalog::Changes,
    before: &[Capability],
    after: &[Capability],
) -> String {
    let mut lines = Vec::new();
    if !changes.added_permissions.is_empty() {
        lines.push(format!(
            "新增权限 · {}",
            permission_list(&changes.added_permissions)
        ));
    }
    let removed: Vec<_> = before
        .iter()
        .copied()
        .filter(|cap| !after.contains(cap))
        .collect();
    if !removed.is_empty() {
        lines.push(format!("移除权限 · {}", permission_list(&removed)));
    }
    let fields: Vec<_> = [
        (changes.network_changed, "网络访问"),
        (changes.local_files_changed, "本地文件"),
        (changes.subtitle_transfer_changed, "字幕传输"),
        (changes.dependencies_changed, "可选依赖"),
    ]
    .into_iter()
    .filter_map(|(changed, name)| changed.then_some(name))
    .collect();
    if !fields.is_empty() {
        lines.push(format!("声明变化 · {}", fields.join("、")));
    }
    if lines.is_empty() {
        return "权限、网络访问、本地文件、字幕传输和可选依赖声明未变化。\n".to_owned();
    }
    format!("{}\n", lines.join("\n"))
}

fn installation_summary(
    package: &InstallReview,
    (approved, until): Window,
    changes: &str,
) -> String {
    let manifest = package.manifest();
    let source = package.source();
    let operation = package.prior_version().map_or_else(
        || "安装".to_owned(),
        |prior| format!("从 {prior} 更新，停止已有功能并收回本次授权"),
    );
    let permissions = permission_list(&manifest.permissions);
    let dependencies = if manifest.dependencies.is_empty() {
        "无".to_owned()
    } else {
        manifest
            .dependencies
            .iter()
            .map(|dep| format!("{} ≥ {}", dep.id, dep.min_version))
            .collect::<Vec<_>>()
            .join("、")
    };
    format!(
        "{operation} · {} {} · {} 字节\n{changes}社区来源 · {}\n公钥 SHA-256 · {}\n包 SHA-256 · {}\n\
         宿主 {} · 仅限本资料的此版本及摘要\n审批时间 {} · 到期时间 {}\n\
         已核验本地签名记录，未联网查询最新撤销状态。\n声明权限 · {permissions}\n\
         可选依赖 · {dependencies}。不会自动安装依赖。\n安装不会运行插件。启用和授权须另行确认。",
        manifest.id,
        manifest.version,
        package.size(),
        source.repository,
        grouped(&source.publisher),
        grouped(&hex_encode(&package.sha256())),
        env!("CARGO_PKG_VERSION"),
        utc(approved),
        utc(until),
    )
}
