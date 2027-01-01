use super::{Client, Error, Instant, Methods, Provider, id, repository, source};
use iris_app::account::sync::{Category, Decision, Value};

macro_rules! choices {
    ($count:literal; $( $variant:ident => ($id:literal, $zh:literal, $en:literal) ),+ $(,)?) => {
        #[derive(Clone, Copy, Debug, Eq, PartialEq)]
        pub(in crate::ui) enum Choice { $( $variant ),+ }
        impl Choice {
            pub(in crate::ui) const ALL: [Self; $count] = [ $( Self::$variant ),+ ];
            pub(in crate::ui) fn names(self) -> (&'static str, &'static str) {
                match self { $( Self::$variant => ($zh, $en) ),+ }
            }
            pub(in crate::ui) fn id(self) -> &'static str {
                match self { $( Self::$variant => $id ),+ }
            }
        }
    };
}

choices! { 52;
    Google => ("trial-google", "模拟登录 A · Google", "Simulate sign-in A · Google"),
    GitHub => ("trial-github", "模拟登录 B · GitHub", "Simulate sign-in B · GitHub"),
    LinkedLogin => ("trial-linked-login", "用已绑定的另一 GitHub 身份登录", "Sign in with the linked GitHub identity"),
    LinkFree => ("trial-bind-new", "绑定未使用的 GitHub 身份", "Link an unused GitHub identity"),
    UnlinkFree => ("trial-unbind", "移除已绑定的 GitHub 身份", "Remove linked GitHub identity"),
    SwitchDevice => ("trial-switch", "切换模拟设备", "Switch simulated device"),
    Disconnect => ("trial-offline", "模拟这台设备断网", "Disconnect this mock device"),
    Reconnect => ("trial-reconnect", "重连并核对远端撤销", "Reconnect and verify revocations"),
    ExportPreview => ("trial-export", "核对本机记录和冲突副本的导出内容", "Check local export with conflict copies"),
    RetainedPreview => ("trial-retained", "核对旧空间留在本机的副本", "Check local copies of retired spaces"),
    CreateSpace => ("trial-create", "创建模拟空间并保管恢复码", "Create mock space and retain recovery code"),
    Recover => ("trial-recover", "使用模拟恢复码解锁并换码", "Unlock and rotate the mock recovery code"),
    SupplyCode => ("trial-supply-code", "模拟持有人另行提供恢复码...", "Have the holder provide a recovery code..."),
    ConfirmCode => ("trial-confirm-code", "确认交付模拟恢复码，解锁并换码", "Provide mock code, unlock and rotate it"),
    ApprovePeer => ("trial-approve", "批准另一设备解锁", "Approve unlock on the other device"),
    Samples => ("trial-samples", "在本机添加四类合成记录", "Add four types of local sample records"),
    ReturnEdit => ("trial-edit-reply", "送回同步回执", "Deliver sync reply"),
    Confirm => ("trial-confirm", "确认合并并发送所选修改", "Merge and send selected changes"),
    KeepLocal => ("trial-local", "首项冲突用本机值，确认合并", "Merge using this device for the first conflict"),
    TakeRemote => ("trial-remote", "首项冲突用远端值，确认合并", "Merge using the remote value for the first conflict"),
    KeepBoth => ("trial-both", "保留全部冲突副本，合并其余项", "Keep both versions of conflicts and merge other records"),
    Preview => ("trial-preview", "预览选中类别的合并结果", "Preview merge for selected types"),
    SelectAll => ("trial-all", "选择全部四类", "Select all four types"),
    Favorites => ("trial-favorites", "切换收藏", "Toggle favorites"),
    Bookmarks => ("trial-bookmarks", "切换书签", "Toggle bookmarks"),
    Lists => ("trial-lists", "切换命名列表", "Toggle named lists"),
    Progress => ("trial-progress", "切换进度", "Toggle progress"),
    Pause => ("trial-pause", "暂停同步并保留待发修改", "Pause and retain pending edits"),
    RemoveFavorite => ("trial-delete", "在本机移除模拟收藏", "Remove the sample favorite locally"),
    SignOut => ("trial-logout", "退出模拟账号", "Sign out of mock account"),
    CancelLogin => ("trial-cancel", "取消一次 A 登录，保留回执", "Cancel sign-in A and hold reply"),
    ReturnLogin => ("trial-login-reply", "送回旧登录回执", "Deliver late sign-in reply"),
    Bind => ("trial-link", "尝试绑定同邮箱的另一账号", "Try linking a different account with the same email"),
    Remove => ("trial-unlink", "尝试移除最后一种登录方式", "Try removing the last sign-in method"),
    GrantRepo => ("trial-repository", "授权模拟私库", "Allow mock private repository"),
    ReadRepo => ("trial-read-repository", "核对模拟私库读取权", "Check mock repository access"),
    RevokeRepo => ("trial-revoke-repository", "撤回私库授权", "Revoke repository access"),
    GrantSource => ("trial-source", "授权模拟来源", "Allow mock source"),
    ReadSource => ("trial-read-source", "核对模拟来源读取权", "Check mock source access"),
    RevokeSource => ("trial-revoke-source", "撤回来源授权", "Revoke source access"),
    Backup => ("trial-backup", "记录模拟服务快照", "Capture mock service snapshot"),
    Restore => ("trial-restore", "恢复模拟快照并重放变更", "Restore snapshot and replay changes"),
    Pressure => ("trial-pressure", "模拟预算预警和限流 30 秒", "Simulate a 30-second budget warning and rate limit"),
    Limit => ("trial-limit", "模拟容量已满", "Simulate full quota"),
    LiftLimit => ("trial-lift", "恢复模拟配额", "Restore mock quota"),
    RevokePeer => ("trial-revoke", "撤销另一设备...", "Revoke the other device..."),
    Clear => ("trial-clear", "清空模拟空间...", "Clear mock space..."),
    Close => ("trial-close", "注销模拟账号...", "Delete mock account..."),
    Cancel => ("trial-back", "取消操作", "Cancel"),
    ConfirmRevoke => ("trial-do-revoke", "模拟重新认证并确认撤销设备", "Reauthenticate and revoke device"),
    ConfirmClear => ("trial-do-clear", "模拟重新认证并确认清空空间", "Reauthenticate and clear space"),
    ConfirmClose => ("trial-do-close", "模拟重新认证并确认注销账号", "Reauthenticate and delete account"),
}

macro_rules! outcomes {
    ($( $variant:ident => ($zh:literal, $en:literal) ),+ $(,)?) => {
        #[derive(Clone, Copy, Debug, Eq, PartialEq)]
        pub(in crate::ui) enum Outcome { $( $variant, )+ Rejected(Error) }
        impl Outcome {
            pub(in crate::ui) fn text(self, english: bool) -> &'static str {
                let (zh, en) = match self {
                    $( Self::$variant => ($zh, $en), )+
                    Self::Rejected(Error::Stale | Error::Expired) => ("已拒收失效的回执或操作。", "Stale reply or action rejected."),
                    Self::Rejected(Error::LastProvider) => ("须保留一种登录方式。", "Keep at least one sign-in method."),
                    Self::Rejected(Error::OwnedElsewhere) => ("登录方式属于另一账号，未合并。", "That method belongs to another account. No merge was made."),
                    Self::Rejected(Error::VaultConflict) => ("凭据已更改，未覆盖。", "Credential changed and was left intact."),
                    Self::Rejected(_) => ("模拟操作未完成。", "Mock action failed."),
                };
                if english { en } else { zh }
            }
        }
    };
}

outcomes! {
    SystemStored => ("已保存在隔离凭据库。", "Saved in the isolated credential store."),
    SessionOnly => ("模拟授权仅限本次演练。", "Mock access lasts only for this exercise."),
    SignedOut => ("已退出，未确认的修改留在原账号。", "Signed out. Unconfirmed edits stay with their owner."),
    Revoked => ("已撤回所选模拟授权。", "Selected mock access revoked."),
    LoginHeld => ("登录已取消。可切换账号再送回旧回执。", "Sign-in canceled. Switch accounts before delivering the old reply."),
    EditHeld => ("修改待确认。可先退出再送回回执。", "Change pending. You can sign out before delivering the reply."),
    Committed => ("已核对模拟回执并保存修订。", "Receipt verified and revision saved."),
    Switched => ("已切换模拟设备。", "Switched simulated device."),
    Disconnected => ("设备已离线。本机可编辑，重连后请重新预览。", "Device offline. Edit locally and review again after reconnecting."),
    WithdrawalPending => ("已撤本机授权。远端撤销待确认。", "Local access removed. Remote revocation pending."),
    Reconnected => ("已重连并核对授权，未上传修改。", "Reconnected and checked access. No edits uploaded."),
    AccessLost => ("此设备的远端授权已失效。本机副本保留。", "Remote access ended. Local copies remain."),
    ExportReady => ("已核对本机导出内容，未写入文件。", "Local export verified in memory. No file was written."),
    RetainedReady => ("已核对旧空间的本机副本，未恢复远端授权或写入文件。", "Local copies verified. No access restored or files written."),
    Created => ("已保管模拟恢复码。请选择同步范围。", "Mock recovery code retained. Choose what to sync."),
    WarnCode => ("需要持有人提供当前恢复码。继续将信任这台设备并使旧码失效。", "The holder must supply the current code. This trusts the device and invalidates the old code."),
    Recovered => ("已解锁，原模拟恢复码失效。", "Unlocked. The previous recovery code has expired."),
    Approved => ("已批准另一设备解锁。", "The other device may now read the mock space."),
    Edited => ("已修改本机样本，未上传。", "Sample edited locally. Nothing uploaded."),
    Selected => ("范围已更新，请重新预览。", "Selection changed. Review again."),
    Reviewed => ("已读取模拟服务，未上传。", "Mock service read. Nothing uploaded."),
    Merged => ("已合并，无需上传。", "Merged. No upload required."),
    Preserved => ("冲突双方均已保留，可重新预览后选择。", "Both versions retained. Preview again to choose."),
    Paused => ("同步已暂停，待发修改仍在本机。", "Sync paused. Pending edits remain local."),
    RepoRead => ("已核对私库读取权。", "Repository read access verified."),
    SourceRead => ("已核对来源读取权。", "Source read access verified."),
    BackedUp => ("已保存模拟密文快照。", "Mock ciphertext snapshot saved."),
    Restored => ("已重放变更，未恢复旧权限。", "Changes replayed. Old permissions remain revoked."),
    BudgetWarning => ("模拟预算预警 30 秒。暂停新建空间，限制增加用量的提交。", "Mock budget warning for 30 seconds. New spaces paused and growth limited."),
    NewSpacePaused => ("模拟预算预警，暂时无法新建空间。", "New spaces paused during the mock budget warning."),
    RateLimited => ("模拟提交已限流。修改仍在本机，稍后可重新预览。", "Mock submission rate-limited. Edits kept locally. Preview again later."),
    AtLimit => ("模拟容量已满，仍可读取或删除。", "Mock storage full. Reads and removals remain available."),
    LimitLifted => ("已恢复模拟配额。", "Mock quota restored."),
    WarnRevoke => ("将撤销另一设备并换密钥，无法追回离线副本。", "Revoke and rotate the key? Offline copies remain."),
    WarnClear => ("将清空模拟空间，保留账号和本地副本。", "Clear this space? Account and local copies remain."),
    WarnClose => ("将删除模拟账号和空间，仅保留本地副本。", "Delete this account and space? Local copies remain."),
    DeviceRevoked => ("另一设备已撤销，密钥和模拟恢复码已更新。", "Device revoked. Key and recovery code rotated."),
    Cleared => ("模拟空间已清空，重新登录可另建空间。", "Space cleared. Sign in to create a new one."),
    AccountRemoved => ("模拟账号及其空间已删除。", "Mock account and space removed."),
    Cancelled => ("已取消。", "Canceled."),
}

fn category_name(category: Category, english: bool) -> &'static str {
    let (zh, en) = match category {
        Category::Favorite => ("收藏", "Favorites"),
        Category::Bookmark => ("书签", "Bookmarks"),
        Category::NamedList => ("命名列表", "Lists"),
        Category::Progress => ("进度", "Progress"),
    };
    if english { en } else { zh }
}

impl Client {
    pub(in crate::ui) fn summary(&self, english: bool, now: Instant) -> String {
        let d = &self.active;
        let name = match d.account.identity(now).map(|identity| identity.methods) {
            Some(Methods::Only(Provider::Google)) => "A · Google",
            Some(Methods::Only(Provider::GitHub)) => "B · GitHub",
            Some(Methods::Both) => "A · Google + GitHub",
            _ if english => "Guest",
            _ => "访客",
        };
        let pending = match (d.account.pending_count(now), english) {
            (Some(count), true) => format!(" · {count} pending"),
            (Some(count), false) => format!(" · 待确认 {count}"),
            (None, _) => String::new(),
        };
        let state = |enabled| match (enabled, english) {
            (true, false) => "已授权",
            (false, false) => "未授权",
            (true, true) => "on",
            (false, true) => "off",
        };
        let repo = state(d.granted(repository(), now));
        let source = state(d.granted(source(), now));
        let calls = self.service.calls;
        let device = if d.local.device == id(3) { 1 } else { 2 };
        let mut result = if english {
            format!(
                "Offline simulation. Leaving clears all changes.\n{name}{pending} · Mock requests {calls}\nRepository {repo} · Source {source}\nDevice {device}"
            )
        } else {
            format!(
                "仅在本机模拟，离开演练即清空。\n{name}{pending} · 模拟请求 {calls}\n私库{repo} · 来源{source}\n设备 {device}"
            )
        };
        if d.offline {
            result.push_str(if english {
                " · Disconnected"
            } else {
                " · 已离线"
            });
        }
        if !d.withdrawals.is_empty() {
            result.push_str(if english {
                " · Remote revocation pending"
            } else {
                " · 远端撤销待确认"
            });
        }
        let Ok(space) = d.space(now) else {
            return result;
        };
        if !d.offline && self.service.constrained(now) {
            result.push_str(if english {
                " · Budget warning"
            } else {
                " · 预算预警"
            });
        }
        if d.offline
            && let Some(replica) = d.edits.replicas.get(&space)
        {
            let edits = replica
                .items
                .values()
                .filter(|v| v.change.is_some())
                .count();
            let label = if english {
                "Local edits"
            } else {
                "本机待合并"
            };
            result.push_str(&format!(" · {label} {edits}"));
        }
        if d.key(now).is_err() {
            result.push_str(if english {
                " · Locked"
            } else {
                " · 未解锁"
            });
            return result;
        }
        let kinds = d
            .edits
            .selected
            .iter()
            .map(|c| category_name(*c, english))
            .collect::<Vec<_>>()
            .join(" / ");
        result.push_str(if english {
            " · Unlocked · "
        } else {
            " · 已解锁 · "
        });
        result.push_str(if !kinds.is_empty() {
            &kinds
        } else if english {
            "No selection"
        } else {
            "尚未选择"
        });
        let copies = d.edits.replicas[&space]
            .items
            .values()
            .filter(|v| v.alternate.is_some())
            .count();
        if copies > 0 {
            let label = if english {
                "Alternates"
            } else {
                "保留副本"
            };
            result.push_str(&format!(" · {label} {copies}"));
        }
        if let Some((review, summary)) = d.summary(now) {
            let (local, remote, omitted, conflicts) = (
                summary.local_count,
                summary.remote_count,
                summary.omitted,
                summary.conflicts(),
            );
            let counts = if english {
                format!(
                    "\nLocal {local} · Remote {remote} · Omitted {omitted} · Conflicts {conflicts}\nMock service sees account, device, IDs, revisions and usage."
                )
            } else {
                format!(
                    "\n本机 {local} · 远端 {remote} · 未选 {omitted} · 冲突 {conflicts}\n模拟服务可见账号、设备、编号、修订和用量。"
                )
            };
            result.push_str(&counts);
            if review.quota.warn() {
                result.push_str(if english {
                    " Quota ≥80%."
                } else {
                    " 用量已达 80%。"
                });
            }
            if review.expired {
                result.push_str(if english {
                    " Full recheck."
                } else {
                    " 游标已过期，已全量比对。"
                });
            }
            if let Some(row) = summary
                .rows
                .iter()
                .find(|r| r.decision == Decision::Conflict)
            {
                let value = |value| match value {
                    Some(Value::Progress { millis, .. }) => {
                        format!("{}:{:02}", millis / 60_000, millis / 1000 % 60)
                    }
                    Some(_) if english => "edited".into(),
                    Some(_) => "已编辑".into(),
                    None if english => "removed".into(),
                    None => "已移除".into(),
                };
                let label = category_name(row.key().category, english);
                let left = value(row.local.and_then(|r| r.record.value));
                let right = value(row.remote.and_then(|r| r.record.value));
                let conflict = if english {
                    format!("\n{label} · This device {left} · Remote {right}")
                } else {
                    format!("\n{label} · 本机 {left} · 远端 {right}")
                };
                result.push_str(&conflict);
            }
        }
        result
    }
}
