//! Runs on the selected profile's worker. Return plain summary text only.
//! No path, import plan, transaction ID or confirmation crosses back to the UI.
use super::Topic;
use crate::startup::maintenance::selected_folder;
use iris_base::rt::CancelToken;
use iris_data::{
    db::{Database, DbError},
    import::{
        self, ImportError, Status,
        media::{self, Report, Selection, UnmatchedReason},
    },
};
use std::{fmt::Write as _, path::Path};

#[cfg(test)]
mod tests;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Issue {
    Cancelled,
    Busy,
    Folder,
    Unfinished,
    Changed,
    Invalid,
    Unsupported,
    Profile,
}

impl Issue {
    pub(super) fn text(self, en: bool) -> &'static str {
        match (self, en) {
            (Self::Cancelled, false) => "已取消预览。",
            (Self::Cancelled, true) => "Preview cancelled.",
            (Self::Busy, false) => "资料忙。关闭旧版或等待当前任务结束后重试。",
            (Self::Busy, true) => {
                "Profile busy. Close the old app or wait for pending work, then retry."
            }
            (Self::Folder, false) => "请另选独立的旧资料目录，使用本地绝对路径。",
            (Self::Folder, true) => "Choose a separate local legacy folder with an absolute path.",
            (Self::Unfinished, false) => "旧版操作未完成。请在旧版中恢复后再试。",
            (Self::Unfinished, true) => {
                "An old operation is unfinished. Recover it in the old app first."
            }
            (Self::Changed, false) => "资料已变化，请重新预览。",
            (Self::Changed, true) => "The profile changed. Preview again.",
            (Self::Invalid, false) => "旧资料缺失、损坏或无法读取。请保留原件并核对所选目录。",
            (Self::Invalid, true) => {
                "Missing, damaged or unreadable data. Preserve the originals and check the folder."
            }
            (Self::Unsupported, false) => "旧版没有可迁入的偏好。当前设置未更改。",
            (Self::Unsupported, true) => {
                "No supported preferences found. Your settings are unchanged."
            }
            (Self::Profile, false) => "无法核对当前资料，请保留原件后重试。",
            (Self::Profile, true) => "Could not verify this profile. Keep the originals and retry.",
        }
    }
}

impl From<ImportError> for Issue {
    fn from(error: ImportError) -> Self {
        match error {
            ImportError::Busy | ImportError::Database(DbError::Busy) => Self::Busy,
            ImportError::SourceChanged | ImportError::TargetChanged | ImportError::Expired => {
                Self::Changed
            }
            ImportError::Unfinished => Self::Unfinished,
            ImportError::InvalidSource | ImportError::Unavailable => Self::Invalid,
            ImportError::NoPreferences => Self::Unsupported,
            ImportError::Database(_) | ImportError::Target(_) | ImportError::Conflict => {
                Self::Profile
            }
        }
    }
}

fn conclusion(status: Status, unmatched: bool, en: bool) -> &'static str {
    match (status, unmatched, en) {
        (Status::Ready, _, false) => {
            "可以迁入。请先保存或导出各窗口的作品。按 Esc 返回并查看“如何导入旧资料”，退出 Iris 后在终端重新预览并确认。"
        }
        (Status::Ready, _, true) => {
            "Ready. Save or export all work. Press Esc and see How to import a legacy profile. Quit Iris, then review and confirm in the terminal."
        }
        (Status::AlreadyMatches, _, false) => "无需更改。现有资料已匹配或旧版没有选中项。",
        (Status::AlreadyMatches, _, true) => {
            "No changes needed. The selection is empty or already matches."
        }
        (Status::Conflict, true, false) => {
            "未全部匹配，整组暂不能迁入。请保留原件，核对后重新预览。"
        }
        (Status::Conflict, true, true) => {
            "The whole selection is blocked. Keep the originals and preview again after reviewing unresolved items."
        }
        (Status::Conflict, false, false) => "现有资料与旧版有冲突。请保留两份原件，程序不会覆盖。",
        (Status::Conflict, false, true) => {
            "Existing data conflicts with this selection. Keep both copies. Neither will be overwritten."
        }
        (Status::Expired, _, _) => Issue::Changed.text(en),
    }
}

fn media_summary(report: Report, en: bool) -> String {
    const SHOWN: usize = 20;
    let missing = report.unmatched.len();
    let Report {
        items,
        duplicates,
        offline,
        source_bytes,
        ..
    } = report;
    let mut text = if en {
        format!(
            "Read-only preview · {source_bytes} bytes\nItems {items} · Repeats {duplicates} · Offline {offline} · Unresolved {missing}"
        )
    } else {
        format!(
            "只读预览 · {source_bytes} 字节\n共 {items} 项，重复 {duplicates} 项，离线 {offline} 项，未匹配 {missing} 项。"
        )
    };
    if missing > 0 {
        text.push_str(if en {
            "\n\nOriginal positions"
        } else {
            "\n\n旧记录行号或队列序号"
        });
    }
    for issue in report.unmatched.iter().take(SHOWN) {
        let reason = match (issue.reason, en) {
            (UnmatchedReason::NotIndexed, false) => "未登记",
            (UnmatchedReason::NotIndexed, true) => "Not indexed",
            (UnmatchedReason::Ambiguous, false) => "同一路径有多个版本",
            (UnmatchedReason::Ambiguous, true) => "Multiple versions at one path",
            (UnmatchedReason::NonLocal, false) => "非本地来源",
            (UnmatchedReason::NonLocal, true) => "Non-local source",
            (UnmatchedReason::Unsupported, false) => "不支持的地址",
            (UnmatchedReason::Unsupported, true) => "Unsupported address",
        };
        let _ = write!(text, "\n{} · {reason}", issue.row);
    }
    if missing > SHOWN {
        text.push_str(if en {
            "\nShowing the first 20. For all positions, append --explain to the media import command after exiting Iris."
        } else {
            "\n仅列出前 20 项。退出 Iris 后，在对应媒体导入命令末尾加 --explain 可只读查看全部。"
        });
    }
    text.push_str("\n\n");
    text.push_str(conclusion(report.status, missing != 0, en));
    let has = |reason| report.unmatched.iter().any(|issue| issue.reason == reason);
    if has(UnmatchedReason::NotIndexed) {
        text.push_str(if en {
            "\nFor unregistered local media, verify the original files, then choose Gallery > Add folder."
        } else {
            "\n未登记的本地媒体请先核对原件，再到图库选择“添加目录”。"
        });
    }
    if has(UnmatchedReason::Ambiguous) {
        text.push_str(if en {
            "\nCheck competing versions in Gallery. No version was chosen automatically."
        } else {
            "\n请到图库核对同一路径的不同版本。程序不会代选。"
        });
    }
    if has(UnmatchedReason::NonLocal) || has(UnmatchedReason::Unsupported) {
        text.push_str(if en {
            "\nAdding a folder cannot resolve non-local or unsupported addresses. Keep those records in the old app."
        } else {
            "\n添加目录无法匹配非本地或不支持的地址，请在旧版中保留相应记录。"
        });
    }
    text
}

pub(super) fn read(
    db: &Database<'_>,
    owner: (u64, u64),
    path: &Path,
    topic: Topic,
    token: &CancelToken,
    en: bool,
) -> Result<String, Issue> {
    if token.is_cancelled() {
        return Err(Issue::Cancelled);
    }
    if (db.profile_id(), db.session_id()) != owner {
        return Err(Issue::Changed);
    }
    let folder = selected_folder(path).ok_or(Issue::Folder)?;
    let root = db.profile().root().map_err(|_| Issue::Changed)?;
    if folder.starts_with(root) || root.starts_with(&folder) {
        return Err(Issue::Folder);
    }
    let text = match topic {
        Topic::Preferences => {
            let plan = import::preview(&folder, db.profile())?;
            let bytes = plan.source_bytes();
            let changed = plan.difference_count();
            let skipped = plan.omitted();
            let next = conclusion(plan.status(), false, en);
            plan.cancel();
            if en {
                format!(
                    "Read-only preview · {bytes} bytes\nDifferent preferences {changed} · Omitted entries {skipped}\n\n{next}"
                )
            } else {
                format!(
                    "只读预览 · {bytes} 字节\n有 {changed} 项偏好不同，另有 {skipped} 项不会迁入。\n\n{next}"
                )
            }
        }
        Topic::Favorites => media_summary(media::inspect(&folder, db, Selection::Favorites)?, en),
        Topic::Queue => media_summary(media::inspect(&folder, db, Selection::Queue)?, en),
        Topic::Annotations => {
            media_summary(media::inspect(&folder, db, Selection::Annotations)?, en)
        }
        Topic::FolderSkips => {
            media_summary(media::inspect(&folder, db, Selection::FolderSkips)?, en)
        }
        Topic::Recovery | Topic::Import | Topic::Backup | Topic::Location => {
            return Err(Issue::Folder);
        }
    };
    if token.is_cancelled() {
        return Err(Issue::Cancelled);
    }
    if selected_folder(path).as_ref() != Some(&folder) || db.profile().root().is_err() {
        return Err(Issue::Changed);
    }
    Ok(text)
}
