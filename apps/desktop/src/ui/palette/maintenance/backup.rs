//! Bounded reads on the profile worker. Bind the destination only after the
//! native picker confirms, then release it as soon as the operation ends.
use super::{Choice, Topic};
use crate::startup::maintenance::selected_folder;
use iris_base::{fs_util::new_file::NewFile, rt::CancelToken, text::has_control_or_bidi};
use iris_data::{
    config::PreferenceBackup,
    db::{Database, DbError},
};
use std::path::{Path, PathBuf};

#[cfg(test)]
mod tests;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Problem {
    Cancelled,
    Busy,
    Missing,
    Unreadable,
    Destination,
    Changed,
    Write,
}

impl Problem {
    pub(super) fn label(self, en: bool) -> &'static str {
        match (self, en) {
            (Self::Cancelled, false) => "已取消。",
            (Self::Cancelled, true) => "Cancelled.",
            (Self::Busy, false) => "资料忙，请稍后重试。",
            (Self::Busy, true) => "The profile is busy. Try again shortly.",
            (Self::Missing, false) => "尚无可备份的偏好。请先在普通资料中保存偏好。",
            (Self::Missing, true) => {
                "No supported preferences have been saved yet. Save a preference in this profile first."
            }
            (Self::Unreadable, false) => "无法安全读取当前资料。请保留原件并检查资料目录。",
            (Self::Unreadable, true) => {
                "Unable to read this profile safely. Keep the originals and check the profile folder."
            }
            (Self::Destination, false) => {
                "请在资料和已有备份以外选择独立的本地空目录。现有文件不会被替换。"
            }
            (Self::Destination, true) => {
                "Choose an empty local folder outside profiles and existing backups. Existing files are never replaced."
            }
            (Self::Changed, false) => "资料、偏好或目标目录已变化。请重新核对。",
            (Self::Changed, true) => {
                "The profile, preferences or destination changed. Review again."
            }
            (Self::Write, false) => "无法创建备份。请检查写入权限和剩余空间。",
            (Self::Write, true) => {
                "Could not create the backup. Check write permission and available space."
            }
        }
    }
}

type Result<T> = std::result::Result<T, Problem>;

fn check(db: &Database<'_>, owner: (u64, u64), token: &CancelToken) -> Result<()> {
    if token.is_cancelled() {
        return Err(Problem::Cancelled);
    }
    if owner != (db.profile_id(), db.session_id()) {
        return Err(Problem::Changed);
    }
    Ok(())
}

fn label(path: &Path) -> Result<&str> {
    path.to_str()
        .filter(|s| !has_control_or_bidi(s) && !s.contains(['\u{2028}', '\u{2029}']))
        .ok_or(Problem::Unreadable)
}

pub(super) fn review(
    db: &Database<'_>,
    owner: (u64, u64),
    topic: Topic,
    token: &CancelToken,
    en: bool,
) -> Result<(String, Choice)> {
    check(db, owner, token)?;
    let profile = db.profile();
    let result = match topic {
        Topic::Location => {
            // Display paths only for this explicit location request. Never add
            // them to commands, status messages or navigation history.
            let root = profile.root().map_err(|_| Problem::Changed)?;
            let parent = label(root.parent().ok_or(Problem::Unreadable)?)?.to_owned();
            let folder = label(root)?;
            let text = if en {
                format!(
                    "Current profile folder\n{folder}\n\nParent folder for --profile-dir (PARENT in the instructions)\n{parent}\n\nCopy only if needed. Other apps may read the local path from the clipboard."
                )
            } else {
                format!(
                    "当前资料目录\n{folder}\n\n--profile-dir 使用的父目录（说明中的 PARENT）\n{parent}\n\n仅在需要时复制。其他应用可能从剪贴板读取此本机路径。"
                )
            };
            (text, Choice::CopyParent { owner, parent })
        }
        Topic::Backup => {
            let review = PreferenceBackup::review(profile).map_err(|error| match error {
                DbError::Invalid | DbError::Unsupported => Problem::Missing,
                DbError::Busy => Problem::Busy,
                DbError::Conflict | DbError::Stale => Problem::Changed,
                _ => Problem::Unreadable,
            })?;
            let bytes = review.write_bytes();
            let omitted = review.omitted();
            let name = PreferenceBackup::FILE;
            let text = if en {
                format!(
                    "Create {name} · {bytes} bytes\n\nOnly saved preferences and the profile identifier are included. Unrecognized entries omitted · {omitted}. The library, works, accounts, permissions and device settings are excluded.\n\nChoose an empty local folder outside your profile. Confirming in the system picker creates the file. Cancel there or press Esc here to stop."
                )
            } else {
                format!(
                    "将新建 {name} · {bytes} 字节\n\n只备份已保存的偏好和资料标识，跳过 {omitted} 个未识别项。资料库、作品、账号、授权和设备设置不在其中。\n\n请选择资料以外的本地空目录。在系统选择器中确认后才会写入。可在选择器中取消，也可在此按 Esc 返回。"
                )
            };
            (text, Choice::Backup { owner, review })
        }
        _ => return Err(Problem::Changed),
    };
    check(db, owner, token)?;
    Ok(result)
}

pub(super) struct Destination {
    folder: PathBuf,
    target: NewFile,
}

impl Destination {
    pub(super) fn capture(path: &Path, token: &CancelToken) -> Result<Self> {
        if token.is_cancelled() {
            return Err(Problem::Cancelled);
        }
        let folder = selected_folder(path).ok_or(Problem::Destination)?;
        let target = NewFile::selected(&folder.join(PreferenceBackup::FILE))
            .map_err(|_| Problem::Destination)?;
        if folder
            .read_dir()
            .map_err(|_| Problem::Destination)?
            .next()
            .is_some()
        {
            return Err(Problem::Destination);
        }
        target.check().map_err(|_| Problem::Changed)?;
        Ok(Self { folder, target })
    }

    pub(super) fn save(
        self,
        db: &Database<'_>,
        owner: (u64, u64),
        review: PreferenceBackup,
        token: &CancelToken,
    ) -> Result<()> {
        check(db, owner, token)?;
        let allowed = || {
            self.target.check().is_ok()
                && selected_folder(&self.folder).as_ref() == Some(&self.folder)
                && !token.is_cancelled()
        };
        if !allowed() {
            return Err(Problem::Changed);
        }
        review
            .save(db.profile(), &self.folder, allowed)
            .map_err(|error| match error {
                _ if token.is_cancelled() => Problem::Cancelled,
                DbError::Conflict | DbError::Invalid => Problem::Destination,
                DbError::Busy => Problem::Busy,
                DbError::Stale | DbError::Unsupported | DbError::Corrupt => Problem::Changed,
                _ => Problem::Write,
            })
    }
}
