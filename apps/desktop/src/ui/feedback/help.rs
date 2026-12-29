//! Offline instructions and the addresses shown beside their copy actions.
use super::{Command, Storage};

const SOURCE: &str = "https://github.com/Alpenl/iris";
const RELEASES: &str = "https://github.com/Alpenl/iris/releases";
const SECURITY: &str = "https://github.com/Alpenl/iris/security/advisories/new";
const PLUGINS: &str = "https://github.com/iris-plugins";

pub(super) const LOCAL: &str = "无需登录。仅在本机处理，不发送、不自动补交。在编辑框按回车预览。";

impl Command {
    pub(super) fn url(self) -> Option<&'static str> {
        match self {
            Self::Source => Some(SOURCE),
            Self::Release => Some(RELEASES),
            Self::Plugins => Some(PLUGINS),
            Self::Security => Some(SECURITY),
            _ => None,
        }
    }
}

pub(super) fn retention(storage: Storage) -> &'static str {
    match storage {
        Storage::Off => "仅保留在本窗口。关闭后清除本次文字与截图。需要保留请先导出。",
        Storage::Retry => "草稿状态未确认。可重新读取草稿，或先预览并导出当前内容。",
        _ => "预览后可手动保存文字草稿。关闭会丢弃未保存的内容，临时资料退出时清除。",
    }
}

pub(super) fn document(storage: Storage) -> String {
    let drafts = match storage {
        Storage::Off | Storage::Retry => retention(storage),
        _ => {
            "草稿只保存手动填写的文字。在预览页先查看旧稿，按 Esc 返回预览后可选择替换。临时资料退出时清除。若使用指定的普通资料或便携资料，重启后可恢复同一份资料中保存的文字。"
        }
    };
    format!(
        "Iris {} · 离线反馈\n\
         {LOCAL}\n\
         Tab 和 Shift+Tab 移动焦点，F6 切换区域，Esc 返回。\n\
         输入单行文字，最多 4,000 字。请勿填写路径、账号或凭据。\n\
         可手选一张不超过 2 MiB 的静态 PNG。请先查看截图，确认后再添加，返回编辑时可移除。\n\
         在预览页选择文件夹并导出。纯文字保存为 iris-feedback.txt，附截图时保存为 iris-feedback.zip。同名文件不会被覆盖。\n\
         {drafts}\n\
         使用统计和自动错误摘要各自默认关闭。手动反馈不会打开它们。\n\
         在“本机诊断”查看本窗口的错误计数。暂停后保留已有计数，关闭窗口会清除计数。隐私窗口不记录。\n\
         选择附上错误摘要后，可在编辑页选择“移除错误摘要”。清空计数会使包含它的预览失效。已导出的文件请自行管理。\n\n\
         GitHub 源码与公开问题\n{SOURCE}\n{SOURCE}/issues\n\
         发行说明\n{RELEASES}\n插件组织\n{PLUGINS}\n\
         安全问题请私密报告\n{SECURITY}\n\
         插件自身的问题请联系发布者。公开问题中请勿粘贴私密报告。",
        env!("CARGO_PKG_VERSION")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offline_help_separates_automatic_services_from_revocable_manual_details() {
        for storage in [
            Storage::Off,
            Storage::Retry,
            Storage::Empty,
            Storage::Written,
            Storage::Reviewed,
        ] {
            let text = document(storage);
            for required in [
                "使用统计",
                "自动错误摘要",
                "各自默认关闭",
                "本机诊断",
                "隐私窗口不记录",
                "移除错误摘要",
                "已导出的文件",
            ] {
                assert!(text.contains(required), "{storage:?}: {required}");
            }
            assert_eq!(
                text.contains("重启后可恢复"),
                matches!(
                    storage,
                    Storage::Empty | Storage::Written | Storage::Reviewed
                )
            );
        }
    }

    #[test]
    fn help_exposes_the_same_public_addresses_without_a_copy_or_network_action() {
        let text = document(Storage::Off);
        for (action, url) in [
            (Command::Source, "https://github.com/Alpenl/iris"),
            (Command::Release, "https://github.com/Alpenl/iris/releases"),
            (Command::Plugins, "https://github.com/iris-plugins"),
            (
                Command::Security,
                "https://github.com/Alpenl/iris/security/advisories/new",
            ),
        ] {
            assert_eq!(action.url(), Some(url));
            assert_eq!(text.lines().filter(|line| *line == url).count(), 1);
        }
        assert!(
            text.lines()
                .any(|line| line == "https://github.com/Alpenl/iris/issues")
        );
        for action in [
            Command::Help,
            Command::Copy,
            Command::Export,
            Command::Restore,
        ] {
            assert!(action.url().is_none());
        }
    }

    #[test]
    fn instructions_match_the_available_draft_actions_and_local_export_rules() {
        for storage in [
            Storage::Off,
            Storage::Retry,
            Storage::Empty,
            Storage::Written,
            Storage::Reviewed,
        ] {
            let text = document(storage);
            for part in [
                "无需登录",
                "不自动补交",
                "4,000",
                "2 MiB",
                "静态 PNG",
                "可移除",
                "Shift+Tab",
                "F6",
                "Esc",
                "iris-feedback.txt",
                "iris-feedback.zip",
                "同名文件不会被覆盖",
            ] {
                assert!(text.contains(part), "{storage:?}: {part}");
            }
            assert_eq!(text.contains("仅保留在本窗口"), storage == Storage::Off);
            assert_eq!(text.contains("重新读取草稿"), storage == Storage::Retry);
            assert_eq!(
                text.contains("先查看旧稿"),
                matches!(
                    storage,
                    Storage::Empty | Storage::Written | Storage::Reviewed
                )
            );
        }
    }
}
