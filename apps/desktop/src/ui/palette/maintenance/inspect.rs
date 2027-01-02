//! Run on the selected profile's worker. Display only non-identifying counts
//! and source row numbers. The opaque reviewed operation lives in one prompt.
use super::Topic;
use crate::startup::maintenance::selected_folder;
use iris_base::rt::CancelToken;
use iris_data::{
    annotations::FrameIssue,
    backup,
    db::{Database, DbError},
    import::{
        self, ImportError, Status,
        media::{self, Report, Selection, UnmatchedReason},
        notes,
    },
};
use std::{
    fmt::Write as _,
    path::{Path, PathBuf},
};

#[cfg(test)]
mod tests;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Issue {
    Cancelled,
    Busy,
    Folder,
    Archive,
    Occupied,
    Storage,
    Note,
    Unfinished,
    Changed,
    Invalid,
    Unsupported,
    Profile,
}

impl Issue {
    pub(super) fn text(self, en: bool) -> &'static str {
        macro_rules! msg {
            ($($v:ident => ($zh:literal, $eng:literal);)+) => {
                match self { $(Self::$v => if en { $eng } else { $zh },)+ }
            };
        }
        msg! {
            Cancelled => ("已取消预览。", "Preview cancelled.");
            Busy => ("资料忙。关闭旧版或等待当前任务结束后重试。", "Profile busy. Close the old app or wait for pending work, then retry.");
            Folder => ("请另选独立的旧资料目录，使用本地绝对路径。", "Choose a separate local legacy folder with an absolute path.");
            Archive => ("无法核对备份。请保留原件，使用当前资料以外的独立本地目录，并确认备份属于当前资料。", "Cannot verify this backup. Preserve the originals. Use a separate local folder and a backup belonging to this profile.");
            Occupied => ("目标位置已有其他内容，无法覆盖。请保留双方文件，备份时可另选空目录。", "The destination contains other data. Keep both copies and choose an empty folder for a new backup.");
            Storage => ("无法完成读写。请检查磁盘空间、文件权限和目录状态，保留原件后重试。", "Could not complete file access. Check space, permissions and folder availability. Keep the originals and retry.");
            Note => ("请选择旧版 notes 目录中的通用笔记 notes.md 或原名未改的媒体笔记。", "Choose notes.md or an original media note in the old notes folder.");
            Unfinished => ("旧版操作未完成。请在旧版中恢复后再试。", "An old operation is unfinished. Recover it in the old app first.");
            Changed => ("资料已变化，请重新预览。", "The profile changed. Preview again.");
            Invalid => ("旧资料缺失、损坏或无法读取。请保留原件并核对所选目录。", "Missing, damaged or unreadable data. Preserve the originals and check the folder.");
            Unsupported => ("旧版没有可迁入的偏好。当前设置未更改。", "No supported preferences found. Your settings are unchanged.");
            Profile => ("无法核对当前资料，请保留原件后重试。", "Could not verify this profile. Keep the originals and retry.");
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
            ImportError::Database(DbError::Storage | DbError::ReadOnly)
            | ImportError::Target(_) => Self::Storage,
            ImportError::Database(_) | ImportError::Conflict => Self::Profile,
        }
    }
}

pub(super) fn archive_issue(error: DbError) -> Issue {
    match error {
        DbError::Busy => Issue::Busy,
        DbError::Stale => Issue::Changed,
        DbError::Conflict => Issue::Occupied,
        DbError::Storage | DbError::ReadOnly => Issue::Storage,
        DbError::Corrupt | DbError::Invalid | DbError::Unsupported | DbError::Limit => {
            Issue::Archive
        }
    }
}

fn conclusion(status: Status, unmatched: bool, en: bool) -> &'static str {
    let pick = |zh, eng| if en { eng } else { zh };
    match (status, unmatched) {
        (Status::Ready, _) => pick(
            "可以导入。确认时会重新核对两份资料。旧版原件、账号与授权不变。按 Esc 取消。",
            "Ready to import. Confirmation rechecks both profiles. Originals, accounts and permissions stay unchanged. Esc cancels.",
        ),
        (Status::AlreadyMatches, _) => pick(
            "无需更改。现有资料已匹配或旧版没有选中项。",
            "No changes needed. The selection is empty or already matches.",
        ),
        (Status::Conflict, true) => pick(
            "未全部匹配，整组暂不能迁入。请保留原件，核对后重新预览。",
            "The whole selection is blocked. Keep the originals and preview again after reviewing unresolved items.",
        ),
        (Status::Conflict, false) => pick(
            "现有资料与旧版有冲突。请保留两份原件，程序不会覆盖。",
            "Existing data conflicts with this selection. Keep both copies. Neither will be overwritten.",
        ),
        (Status::Expired, _) => Issue::Changed.text(en),
    }
}

fn media_summary(
    report: &Report,
    selection: Selection,
    copy: Option<&media::PlaylistCopy>,
    en: bool,
) -> String {
    const SHOWN: usize = 20;
    let pick = |zh, eng| if en { eng } else { zh };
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
        text.push_str(pick("\n\n旧记录行号或队列序号", "\n\nOriginal positions"));
    }
    for issue in report.unmatched.iter().take(SHOWN) {
        let reason = match issue.reason {
            UnmatchedReason::NotIndexed => pick("未登记", "Not indexed"),
            UnmatchedReason::Ambiguous => {
                pick("同一路径有多个版本", "Multiple versions at one path")
            }
            UnmatchedReason::NonLocal => pick("非本地来源", "Non-local source"),
            UnmatchedReason::Unsupported => pick("不支持的地址", "Unsupported address"),
        };
        let _ = write!(text, "\n{} · {reason}", issue.row);
    }
    if missing > SHOWN {
        text.push_str(pick(
            "\n仅列出前 20 项。退出 Iris 后，在对应媒体导入命令末尾加 --explain 可只读查看全部。",
            "\nShowing the first 20. For all positions, append --explain to the media import command after exiting Iris.",
        ));
    }
    text.push_str("\n\n");
    text.push_str(conclusion(report.status, missing != 0, en));
    let has = |reason| report.unmatched.iter().any(|issue| issue.reason == reason);
    for (cond, zh, eng) in [
        (
            has(UnmatchedReason::NotIndexed),
            "\n未登记的本地媒体请先核对原件，再到图库选择“添加目录”。",
            "\nFor unregistered local media, verify the original files, then choose Gallery > Add folder.",
        ),
        (
            has(UnmatchedReason::Ambiguous),
            "\n请到图库核对同一路径的不同版本。程序不会代选。",
            "\nCheck competing versions in Gallery. No version was chosen automatically.",
        ),
        (
            has(UnmatchedReason::NonLocal) || has(UnmatchedReason::Unsupported),
            "\n添加目录无法匹配非本地或不支持的地址，请在旧版中保留相应记录。",
            "\nAdding a folder cannot resolve non-local or unsupported addresses. Keep those records in the old app.",
        ),
    ] {
        if cond {
            text.push_str(pick(zh, eng));
        }
    }
    if let Some(copy) = copy {
        let media::PlaylistCopy {
            name,
            current_rows,
            renamed,
            changed_positions,
            write_bytes,
        } = copy;
        if report.status == Status::Conflict {
            text.push_str(pick(
                "\n\n独立列表已更改、移除或重名。不会再次创建。",
                "\n\nThe separate playlist has changed, was removed or has a name conflict. No new copy will be created.",
            ));
        } else {
            let changed = changed_positions.len();
            if en {
                let suffix = if changed == 1 { "" } else { "s" };
                let _ = write!(
                    text,
                    "\n\nItems in current list · {current_rows} · {changed} differing position{suffix}"
                );
            } else {
                let _ = write!(
                    text,
                    "\n\n当前列表共 {current_rows} 项，{changed} 个位置有差异。"
                );
            }
            if *renamed {
                text.push_str(pick(
                    "\n当前列表已改名。",
                    "\nThe current list was renamed.",
                ));
            }
            if changed > 0 {
                text.push_str(pick("\n差异位置", "\nPositions"));
                for i in changed_positions.iter().take(SHOWN) {
                    let _ = write!(text, " {i}");
                }
                if changed > SHOWN {
                    text.push('…');
                }
            }
            if en {
                let _ = write!(
                    text,
                    "\nSeparate playlist · {name}\nData to add · {write_bytes} bytes. Existing lists and playback stay unchanged."
                );
            } else {
                let _ = write!(
                    text,
                    "\n独立列表「{name}」，将增加 {write_bytes} 字节的记录。已有列表和当前播放不变。"
                );
            }
        }
    } else if report.status != Status::Conflict && report.items > 0 {
        let name = match selection {
            Selection::Queue => media::QUEUE_LIST,
            Selection::Recent => media::RECENT_LIST,
            _ => return text,
        };
        if en {
            let _ = write!(
                text,
                "\n\nSeparate playlist · {name}\nPlayback and recent history stay unchanged."
            );
        } else {
            let _ = write!(
                text,
                "\n\n独立播放列表「{name}」。当前播放和最近打开记录不变。"
            );
        }
    }
    text
}

pub(in crate::ui::palette) enum Operation {
    Preferences(Box<import::Preview>),
    Media(Box<media::Preview>),
    Note(Box<notes::Preview>),
    Archive(Box<backup::Creation>),
    RepairWorks(Box<backup::Preview>),
    RetireDamagedNotes,
}

impl Operation {
    pub(super) fn label(&self) -> (&'static str, &'static str) {
        match self {
            Self::Media(plan) if plan.playlist_copy().is_some() => {
                ("另存独立列表", "Import as separate playlist")
            }
            Self::Note(plan) if plan.copy_of().is_some() => ("另存独立副本", "Import as copy"),
            Self::Archive(_) => ("确认备份", "Confirm backup"),
            Self::RepairWorks(_) => ("补回缺失原件", "Recover originals"),
            Self::RetireDamagedNotes => ("移除损坏笔记索引", "Retire damaged note records"),
            _ => ("确认导入", "Confirm import"),
        }
    }

    pub(super) fn commit(self, owner: (u64, u64), db: &mut Database<'_>) -> Result<(), Issue> {
        if (db.profile_id(), db.session_id()) != owner || db.is_read_only() {
            return Err(Issue::Changed);
        }
        match self {
            Self::Media(mut plan) => plan.confirm(db).map(drop).map_err(Into::into),
            Self::Note(mut plan) => plan.confirm(db).map(drop).map_err(Into::into),
            Self::Archive(plan) => plan.create(db).map(drop).map_err(archive_issue),
            Self::RepairWorks(plan) => plan.repair(db).map(drop).map_err(archive_issue),
            Self::RetireDamagedNotes => db
                .retire_all_damaged_notes()
                .map(drop)
                .map_err(archive_issue),
            // Only the active preference writer can apply this review.
            Self::Preferences(_) => Err(Issue::Profile),
        }
    }
}

pub(super) fn review_damaged_notes_for_archive(
    db: &Database<'_>,
    owner: (u64, u64),
    token: &CancelToken,
    en: bool,
) -> Result<(String, Option<Operation>), Issue> {
    if token.is_cancelled() {
        return Err(Issue::Cancelled);
    }
    if (db.profile_id(), db.session_id()) != owner {
        return Err(Issue::Changed);
    }
    if db.is_read_only() {
        return Err(Issue::Archive);
    }
    // Fail closed if the profile root or works directory itself is tampered
    // (symlink, non-directory, or bad permissions) rather than offering retirement.
    let damaged = db.damaged_note_count().map_err(archive_issue)?;
    if damaged == 0 {
        return Err(Issue::Archive);
    }
    let text = if en {
        format!(
            "Found {damaged} damaged or missing-original note record(s) blocking library backup.\n\nRetiring these damaged index records leaves all .md and picture files on disk untouched and preserves every healthy note. After confirming, run Back up library again."
        )
    } else {
        format!(
            "检测到 {damaged} 条原文件损坏或缺失的笔记索引，导致资料库备份无法继续。\n\n移除这些损坏索引不会改动磁盘上的任何 .md 或图片原件，也不会影响其他完好笔记。确认移除后，请重新执行“备份资料库”。"
        )
    };
    Ok((text, Some(Operation::RetireDamagedNotes)))
}

pub(super) fn verify_archive_live(
    db: &Database<'_>,
    owner: (u64, u64),
    plan: &backup::Creation,
) -> Result<(), Issue> {
    if (db.profile_id(), db.session_id()) != owner || db.is_read_only() {
        return Err(Issue::Changed);
    }
    plan.verify_live(db).map_err(archive_issue)
}

pub(super) fn publish_archive(
    db: &Database<'_>,
    owner: (u64, u64),
    plan: backup::Creation,
) -> Result<(), Issue> {
    if (db.profile_id(), db.session_id()) != owner || db.is_read_only() {
        return Err(Issue::Changed);
    }
    plan.publish_database(db).map(drop).map_err(archive_issue)
}

pub(super) fn snapshot_archive(
    db: &Database<'_>,
    owner: (u64, u64),
    path: &Path,
    token: &CancelToken,
) -> Result<(backup::CreateSnapshot, PathBuf), Issue> {
    if token.is_cancelled() {
        return Err(Issue::Cancelled);
    }
    if (db.profile_id(), db.session_id()) != owner {
        return Err(Issue::Changed);
    }
    let folder = selected_folder(path).ok_or(Issue::Archive)?;
    let root = db.profile().root().map_err(|_| Issue::Changed)?;
    if folder.starts_with(root) || root.starts_with(&folder) {
        return Err(Issue::Archive);
    }
    let snapshot = backup::snapshot_create(db, &folder).map_err(archive_issue)?;
    if token.is_cancelled() {
        return Err(Issue::Cancelled);
    }
    Ok((snapshot, folder))
}

pub(super) fn finish_archive_review(
    db: &Database<'_>,
    owner: (u64, u64),
    path: &Path,
    folder: &Path,
    plan: backup::Creation,
    token: &CancelToken,
    en: bool,
) -> Result<(String, Option<Operation>), Issue> {
    if token.is_cancelled() {
        return Err(Issue::Cancelled);
    }
    if (db.profile_id(), db.session_id()) != owner {
        return Err(Issue::Changed);
    }
    if selected_folder(path).as_deref() != Some(folder) || db.profile().root().is_err() {
        return Err(Issue::Changed);
    }
    plan.verify_live(db).map_err(archive_issue)?;
    let text = archive_summary(plan.report(), false, en);
    let action = (!db.is_read_only()).then(|| Operation::Archive(Box::new(plan)));
    Ok((text, action))
}

fn archive_summary(report: &backup::Report, repair: bool, en: bool) -> String {
    let backup::Report {
        revision,
        notes,
        drafts,
        missing_frames,
        detached,
        damaged_originals,
        unrecognized,
        skipped,
        already_present,
        to_copy,
        write_bytes,
    } = report;
    let missing = missing_frames.len();
    let mut text = if en {
        format!(
            "Revision {revision} · Notes {notes} · Saved drafts {drafts}\nOriginals to copy {to_copy} · Already present {already_present}\nMissing frames {missing} · Unindexed {detached} · Unrecognized {unrecognized}\nEstimated write size {write_bytes} bytes\n\n"
        )
    } else {
        format!(
            "修订 {revision} · 笔记 {notes} 篇 · 已保存的草稿 {drafts} 份\n需复制原件 {to_copy} 个，已有 {already_present} 个。\n帧图缺失 {missing} 张，未索引 {detached} 个，未识别 {unrecognized} 个。\n预计写入 {write_bytes} 字节。\n\n"
        )
    };
    if *damaged_originals > 0 {
        if en {
            let _ = write!(
                text,
                "Excluded {damaged_originals} damaged unindexed original(s) left untouched on disk.\n\n"
            );
        } else {
            let _ = write!(
                text,
                "已跳过 {damaged_originals} 个未索引的损坏原件（原文件保留在原处）。\n\n"
            );
        }
    }
    match (repair, en) {
        (false, true) => text.push_str("Includes the library, history, indexed works and verified unindexed originals. Unrecognized files stay in place. Keep this copy private. Media files and preferences require separate backups."),
        (false, false) => text.push_str("包含资料库、历史、已索引作品和校验通过的未索引原件。未识别文件保留在原处。请妥善保管副本。媒体和偏好需单独备份。"),
        (true, true) => {
            let _ = write!(text, "Skipped {skipped} changed or absent records. Only missing originals for identical current records can be recovered. Existing files and the database stay unchanged.");
        }
        (true, false) => {
            let _ = write!(text, "跳过已更改或不存在的记录 {skipped} 条。只补回与当前记录完全匹配的缺失原件，不更改已有文件和数据库。");
        }
    }
    if repair && *to_copy == 0 {
        text.push_str(if en {
            "\nNo matching missing originals."
        } else {
            "\n没有可补回的缺失原件。"
        });
    }
    text
}

fn selected_note(path: &Path) -> Result<(&Path, &str), Issue> {
    let dir = path.parent().ok_or(Issue::Note)?;
    if dir.file_name().and_then(|v| v.to_str()) != Some("notes")
        || path.extension().and_then(|v| v.to_str()) != Some("md")
    {
        return Err(Issue::Note);
    }
    let stem = path
        .file_stem()
        .and_then(|v| v.to_str())
        .ok_or(Issue::Note)?;
    Ok((dir.parent().ok_or(Issue::Note)?, stem))
}

fn review_note(
    db: &Database<'_>,
    folder: &Path,
    stem: &str,
    en: bool,
) -> Result<(String, Option<Operation>), Issue> {
    let mut plan = notes::preview(folder, stem, db)?;
    let pick = |zh, eng| if en { eng } else { zh };
    let mut text = String::new();
    if plan.status() == Status::Conflict {
        let existing = db.note(plan.note_id()).map_err(ImportError::from)?;
        let lines = existing.markdown().lines().count();
        let incoming = plan.markdown().lines().count();
        text = if en {
            format!(
                "Different versions · Current {lines} lines · Selected {incoming} lines\nAn independent copy preserves your existing note and drafts.\n\n"
            )
        } else {
            format!(
                "两个版本不同。当前 {lines} 行，所选 {incoming} 行。\n另存副本会保留当前笔记和未保存的草稿。\n\n"
            )
        };
        plan = plan.into_copy(db)?;
    }
    let bytes = plan.source_bytes();
    let writing = plan.write_bytes();
    let linked = plan.linked_times();
    let unresolved = plan.unresolved_times();
    let missing = plan
        .issues()
        .iter()
        .filter(|i| matches!(i, FrameIssue::Missing(_)))
        .count();
    let damaged = plan.issues().len() - missing;
    if en {
        let _ = write!(
            text,
            "Read-only preview · {bytes} bytes · To import {writing} bytes\nLinked times {linked} · Unresolved {unresolved}\nMissing frames {missing} · Damaged {damaged}"
        );
    } else {
        let _ = write!(
            text,
            "只读预览 · {bytes} 字节，将导入 {writing} 字节\n已重联 {linked} 处时间链接，未匹配 {unresolved} 处。\n帧图缺失 {missing} 张，损坏 {damaged} 张。"
        );
    }
    if plan.unmatched() || unresolved != 0 {
        text.push_str(pick(
            "\n未匹配的媒体将保留原始引用。可先在图库登记并核对原文件，再重新预览。",
            "\nUnmatched media keep their original references. Register and verify the originals in Gallery, then preview again.",
        ));
    }
    if !plan.issues().is_empty() {
        text.push_str(pick(
            "\n仅复制校验通过的帧图。请保留旧版附件，找回原图后可再次导入。",
            "\nOnly verified frames will be copied. Keep old attachments and import again after recovering missing frames.",
        ));
    }
    text.push_str("\n\n");
    text.push_str(conclusion(plan.status(), false, en));
    let action = (plan.status() == Status::Ready).then(|| Operation::Note(Box::new(plan)));
    Ok((text, action))
}

pub(super) fn read(
    db: &Database<'_>,
    owner: (u64, u64),
    path: &Path,
    topic: Topic,
    token: &CancelToken,
    en: bool,
) -> Result<(String, Option<Operation>), Issue> {
    if token.is_cancelled() {
        return Err(Issue::Cancelled);
    }
    if (db.profile_id(), db.session_id()) != owner {
        return Err(Issue::Changed);
    }
    let (path, stem) = if topic == Topic::Note {
        let (dir, stem) = selected_note(path)?;
        (dir, Some(stem))
    } else {
        (path, None)
    };
    let invalid_folder = match topic {
        Topic::Archive | Topic::RepairWorks => Issue::Archive,
        _ => Issue::Folder,
    };
    let folder = selected_folder(path).ok_or(invalid_folder)?;
    let root = db.profile().root().map_err(|_| Issue::Changed)?;
    if folder.starts_with(root) || root.starts_with(&folder) {
        return Err(invalid_folder);
    }
    let review = match topic {
        Topic::Archive => match backup::preview_create(db, &folder) {
            Ok(plan) => {
                let text = archive_summary(plan.report(), false, en);
                let action = (!db.is_read_only()).then(|| Operation::Archive(Box::new(plan)));
                (text, action)
            }
            Err(DbError::Corrupt) => review_damaged_notes_for_archive(db, owner, token, en)?,
            Err(err) => return Err(archive_issue(err)),
        },
        Topic::RepairWorks => {
            let plan = backup::preview_repair(db, &folder).map_err(archive_issue)?;
            let text = archive_summary(plan.report(), true, en);
            let action =
                (plan.report().to_copy > 0).then(|| Operation::RepairWorks(Box::new(plan)));
            (text, action)
        }
        Topic::Preferences => {
            let plan = import::preview(&folder, db.profile())?;
            let (bytes, changed, skipped) =
                (plan.source_bytes(), plan.difference_count(), plan.omitted());
            let next = conclusion(plan.status(), false, en);
            let text = if en {
                format!(
                    "Read-only preview · {bytes} bytes\nDifferent preferences {changed} · Omitted entries {skipped}\n\n{next}"
                )
            } else {
                format!(
                    "只读预览 · {bytes} 字节\n有 {changed} 项偏好不同，另有 {skipped} 项不会迁入。\n\n{next}"
                )
            };
            let action = (!db.is_read_only() && plan.status() == Status::Ready)
                .then(|| Operation::Preferences(Box::new(plan)));
            (text, action)
        }
        Topic::Note => review_note(db, &folder, stem.ok_or(Issue::Note)?, en)?,
        Topic::Favorites
        | Topic::Queue
        | Topic::Annotations
        | Topic::FolderSkips
        | Topic::Progress
        | Topic::Recent => {
            let sel = match topic {
                Topic::Favorites => Selection::Favorites,
                Topic::Queue => Selection::Queue,
                Topic::Annotations => Selection::Annotations,
                Topic::Progress => Selection::Progress,
                Topic::Recent => Selection::Recent,
                _ => Selection::FolderSkips,
            };
            if db.is_read_only() {
                (
                    media_summary(&media::inspect(&folder, db, sel)?, sel, None, en),
                    None,
                )
            } else {
                let plan = media::preview_with_playlist_copy(&folder, db, sel)?;
                let text = media_summary(plan.report(), sel, plan.playlist_copy(), en);
                let action =
                    (plan.status() == Status::Ready).then(|| Operation::Media(Box::new(plan)));
                (text, action)
            }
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
    Ok(review)
}
