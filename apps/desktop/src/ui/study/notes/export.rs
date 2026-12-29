//! The picker grants one unused local filename. Check it again with the
//! current saved revision before showing Confirm, then at publication.
use super::{Appearance, CancelToken, DbError, Selection, source};
use crate::profile::ProfileClient;
use iris_data::annotations::FrameIssue;
use std::path::PathBuf;

pub(super) struct Destination {
    pub(super) path: PathBuf,
    pub(super) anchor: iris_base::fs_util::new_file::NewFile,
}

pub(super) fn destination(path: PathBuf) -> Result<Destination, ()> {
    let parent = path.parent().ok_or(())?;
    let name = path.file_name().ok_or(())?;
    if !path.is_absolute()
        || !crate::startup::is_local_path(&path)
        || path.as_os_str() != parent.join(name).as_os_str()
        || !path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("zip"))
        || path
            .components()
            .any(|part| matches!(part, std::path::Component::ParentDir))
    {
        return Err(());
    }
    let path = crate::startup::resolve_local(parent).ok_or(())?.join(name);
    if path.to_str().is_none_or(|s| {
        iris_base::text::has_control_or_bidi(s) || s.contains(['\u{2028}', '\u{2029}'])
    }) {
        return Err(());
    }
    let anchor = iris_base::fs_util::new_file::NewFile::selected(&path).map_err(|_| ())?;
    Ok(Destination { path, anchor })
}

pub(super) async fn review(
    profile: ProfileClient,
    owner: (u64, u64),
    stop: CancelToken,
    selected: Selection,
    target: Result<Destination, ()>,
) -> Result<Destination, DbError> {
    let target = target.map_err(|()| DbError::Invalid)?;
    profile
        .submit(move |db| source::review(db, owner, &stop, selected, target))
        .map_err(|_| DbError::Busy)?
        .recv()
        .await
        .map_err(|_| DbError::Storage)?
}

pub(super) fn failure(a: Appearance, error: DbError) -> &'static str {
    match error {
        DbError::Invalid => a.label(
            "请选择资料目录以外、尚不存在的本地 .zip 文件。原文已保留。",
            "Choose a new local .zip file outside the profile folder. The original is unchanged.",
        ),
        DbError::Conflict => a.label(
            "修订已更新或目标文件已存在。请刷新历史并选择新文件。",
            "The revision changed or the file already exists. Refresh History and choose a new file.",
        ),
        DbError::Stale => a.label(
            "资料或导出位置已改变。请核对原文后重新选择目标。",
            "The profile or destination changed. Review the note and choose the destination again.",
        ),
        _ => a.label(
            "暂时无法核对笔记和导出位置。请稍后重试。",
            "Could not verify the note and destination. Please try again later.",
        ),
    }
}

/// These are the actual frame references omitted by the archive writer.
/// Keep the complete IDs so users can find the same reference in both the
/// original Markdown and note.json, including when two hashes share a prefix.
pub(super) fn report(issues: &[FrameIssue], english: bool) -> (String, String) {
    let mut missing = 0;
    let mut body = String::new();
    for issue in issues {
        let (label, digest) = match issue {
            FrameIssue::Missing(digest) => {
                missing += 1;
                (if english { "Missing" } else { "缺失" }, digest)
            }
            FrameIssue::Damaged(digest) => (if english { "Damaged" } else { "损坏" }, digest),
        };
        if !body.is_empty() {
            body.push('\n');
        }
        body.push_str(label);
        body.push_str(" · attachment:");
        body.push_str(digest);
    }
    let damaged = issues.len() - missing;
    let message = if english {
        format!(
            "ZIP exported. Missing {missing}, damaged {damaged}. See note.json for details. Back returns to the original."
        )
    } else {
        format!(
            "ZIP 已导出。附件缺失 {missing} 项，损坏 {damaged} 项。清单见 note.json。选择返回可查看原文。"
        )
    };
    (message, body)
}

#[cfg(test)]
mod tests {
    use super::{FrameIssue, report};

    #[test]
    fn similar_attachment_names_remain_distinguishable_in_both_languages() {
        let stem = "e".repeat(63);
        let missing = format!("{stem}a");
        let broken = format!("{stem}b");
        let issues = [
            FrameIssue::Damaged(broken.clone()),
            FrameIssue::Missing(missing.clone()),
        ];
        let (message, list) = report(&issues, false);
        assert!(message.contains("附件缺失 1 项，损坏 1 项"));
        assert_eq!(
            list,
            format!("损坏 · attachment:{broken}\n缺失 · attachment:{missing}")
        );
        let (message, list) = report(&issues[1..], true);
        assert!(message.contains("Missing 1, damaged 0"));
        assert_eq!(list, format!("Missing · attachment:{missing}"));
    }
}
