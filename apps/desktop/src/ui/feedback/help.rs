//! Offline instructions and the addresses shown beside their copy actions.
use super::{Appearance, Command, FeedbackDetails, Page, Storage};

pub(super) const SOURCE: &str = "https://github.com/Alpenl/iris";
pub(super) const RELEASES: &str = "https://github.com/Alpenl/iris/releases";
pub(super) const SECURITY: &str = "https://github.com/Alpenl/iris/security/advisories/new";
pub(super) const PLUGINS: &str = "https://github.com/iris-plugins";
pub(super) const ISSUES: &str = "https://github.com/Alpenl/iris/issues";

pub(super) fn local(a: Appearance) -> &'static str {
    a.label("无需登录。仅在本机处理，不发送、不自动补交。在编辑框按回车预览。","No sign-in needed. Feedback stays local. Nothing is sent or retried. Press Enter in the editor to preview.")
}

pub(super) fn selected_details(d: &FeedbackDetails, a: Appearance) -> Option<&'static str> {
    Some(match (d.email().is_some(), d.environment) {
        (false, false) => return None,
        (true, false) => a.label(
            "已添加联系邮箱。可在“补充信息”中移除。",
            "Contact email added. Remove it in Optional details.",
        ),
        (false, true) => a.label(
            "已添加版本与平台。可在“补充信息”中移除。",
            "Version and platform added. Remove them in Optional details.",
        ),
        (true, true) => a.label(
            "已添加联系邮箱、版本与平台。可在“补充信息”中分别移除。",
            "Email, version and platform added. Remove each in Optional details.",
        ),
    })
}

pub(super) fn details(d: &FeedbackDetails, a: Appearance) -> String {
    let absent = a.label("未添加", "Not added");
    let email = d.email().unwrap_or(absent);
    let state = if d.environment {
        a.label("已添加", "Added")
    } else {
        absent
    };
    let value = FeedbackDetails::environment_text();
    if a.english() {
        format!("Contact email\n{email}\n\nVersion and platform · {state}\n{value}")
    } else {
        format!("联系邮箱\n{email}\n\n版本与平台 · {state}\n{value}")
    }
}

impl Command {
    pub(super) fn label(
        self,
        a: Appearance,
        page: Page,
        pending_picture: bool,
        enlarged: bool,
    ) -> (&'static str, &'static str) {
        macro_rules! labels {
            ($($pat:pat $(if $guard:expr)? => ($id:literal, $zh:literal, $en:literal);)+) => {
                match self {
                    #[cfg(feature = "devtools")]
                    Self::Rehearse(action) => action.label(),
                    #[cfg(feature = "devtools")]
                    Self::Guest(action) => action.label(a),
                    $($pat $(if $guard)? => ($id, a.label($zh, $en)),)+
                }
            };
        }
        use Command::*;
        labels! {
            Help => ("feedback-help", "关于与报告渠道", "Help and reporting");
            Details => ("feedback-details", "补充信息", "Optional details");
            EnterEmail => ("feedback-enter-email", "添加联系邮箱", "Add contact email");
            AttachEmail => ("feedback-attach-email", "确认添加邮箱", "Attach email");
            RemoveEmail => ("feedback-remove-email", "移除联系邮箱", "Remove contact email");
            Environment(true) => ("feedback-environment", "添加版本与平台", "Add version and platform");
            Environment(false) => ("feedback-remove-environment", "移除版本与平台", "Remove version and platform");
            Source => ("feedback-source", "复制源码网址", "Copy source link");
            Release => ("feedback-releases", "复制发行说明网址", "Copy release notes link");
            Security => ("feedback-security", "复制私密安全报告网址", "Copy private security report link");
            Plugins => ("feedback-plugin-source", "复制插件组织网址", "Copy plugin organization link");
            Back if matches!(page, Page::Edit | Page::Diagnostics) => ("feedback-cancel", "关闭", "Close");
            Back if pending_picture => ("feedback-discard", "放弃截图", "Discard screenshot");
            Back if page == Page::Review => ("feedback-edit", "返回修改", "Back to editing");
            Back => ("feedback-back", "返回", "Back");
            Cancel => ("feedback-stop", "取消操作", "Cancel");
            Retry => ("feedback-retry", "重新读取草稿", "Reload draft");
            ShowDraft => ("feedback-draft", "查看文字草稿", "View text draft");
            Restore => ("feedback-restore", "用草稿替换当前文字", "Replace text with draft");
            Delete => ("feedback-delete", "删除已存草稿", "Delete saved draft");
            Save => ("feedback-save", "保存文字草稿", "Save text draft");
            Replace => ("feedback-replace", "替换已存文字草稿", "Replace saved text draft");
            Review => ("feedback-preview", "预览反馈", "Preview feedback");
            Copy => ("feedback-copy", "复制文字", "Copy text");
            Export => ("feedback-export", "选择文件夹并导出", "Choose folder and export");
            RefreshDiagnostics => ("feedback-refresh-diagnostics", "重新预览", "Refresh preview");
            Pick => ("feedback-pick", "选择截图", "Choose screenshot");
            Inspect => ("feedback-inspect", "查看截图", "View screenshot");
            Remove => ("feedback-remove", "移除截图", "Remove screenshot");
            Zoom if enlarged => ("feedback-fit", "适应窗口", "Fit to window");
            Zoom => ("feedback-zoom", "原始尺寸", "Actual size");
            Keep if pending_picture => ("feedback-keep", "添加这张截图", "Attach screenshot");
            Keep => ("feedback-done", "完成", "Done");
            InspectErrors => ("feedback-errors", "本机诊断", "Local diagnostics");
            Recording(false) => ("feedback-pause-errors", "暂停本窗口的错误计数", "Pause error counting");
            Recording(true) => ("feedback-resume-errors", "恢复本窗口的错误计数", "Resume error counting");
            Privacy => ("feedback-privacy", "自动上报与隐私", "Automatic reports and privacy");
            IncludeErrors => ("feedback-include-errors", "附上以上错误摘要", "Attach error summary");
            DetachErrors => ("feedback-detach-errors", "移除错误摘要", "Remove error summary");
            ClearErrors => ("feedback-clear-errors", "清空错误计数", "Clear error counts");
            CopyErrors => ("feedback-copy-errors", "复制错误计数", "Copy error counts");
        }
    }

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

pub(super) fn retention(storage: Storage, a: Appearance) -> &'static str {
    match storage {
        Storage::Off => a.label("仅保留在本窗口。关闭后清除本次文字与截图。需要保留请先导出。","Closing this window clears the text and screenshot. Export first to keep them."),
        Storage::Retry => a.label("草稿状态未确认。可重新读取草稿，或先预览并导出当前内容。","Draft status unknown. Choose Reload draft or preview and export your current feedback."),
        _ => a.label("预览后可手动保存文字草稿。关闭会丢弃未保存的内容。","Save a text draft from the preview. Closing discards unsaved changes."),
    }
}

pub(super) fn document(storage: Storage, a: Appearance, local_counts: bool) -> String {
    let local = local(a);
    let drafts = match storage {
        Storage::Off | Storage::Retry => retention(storage,a),
        _ => a.label(
            "“保存文字草稿”只保存填写的文字。已有草稿时，请先查看旧稿。在预览页选“查看文字草稿”，按 Esc 返回预览后可选“替换已存文字草稿”。重新打开同一份普通资料或便携资料，重启后可恢复已保存的文字。",
            "Save text draft keeps only what you typed. If a draft exists, choose View text draft from the preview. Press Esc to return, then choose Replace saved text draft. Reopen the same regular or portable profile to restore saved text."
        )
    };
    let counts = if local_counts {
        a.label(
            "“本机诊断”显示本窗口的错误计数。暂停后保留已有计数，关闭窗口会清除。隐私窗口不记录。\n有计数时可选择“附上以上错误摘要”，回到编辑页可选“移除错误摘要”。清空错误计数会使包含它的预览失效。已导出的文件请自行管理。",
            "Local diagnostics shows error counts for this window. Pausing keeps existing counts. Closing the window clears them. Private windows keep no counts.\nWhen counts are available, choose Attach error summary. Choose Remove error summary in the editor to undo. Clear error counts invalidates previews containing them. You manage files already exported."
        )
    } else {
        a.label("本窗口的本机诊断不记录错误计数，无法附加错误摘要。","Local diagnostics keeps no error counts in this window. No error summary can be attached.")
    };
    let version = env!("CARGO_PKG_VERSION");
    if a.english() {
        return format!(
            "Iris {version} · Offline feedback\n\
             {local}\n\
             If a file fails to open, choose Offline feedback beside the error. The report starts blank. No file or error summary is attached automatically.\n\
             Tab and Shift+Tab move focus. F6 switches regions. Esc goes back.\n\
             Enter one line of up to 4,000 characters. Omit paths, accounts and credentials.\n\
             Open Optional details. Choose Add contact email and then Attach email, or Add version and platform. Use Remove contact email or Remove version and platform to undo. Copies and exports include your selections. Drafts exclude them.\n\
             Use Choose screenshot for one static PNG up to 2 MiB. Select Actual size and use the arrow keys to pan. Choose Attach screenshot to include it or press Esc to discard it. In the editor, use View screenshot or Remove screenshot.\n\
             Select Preview feedback, then Choose folder and export. Text alone goes to iris-feedback.txt. With a screenshot, both go to iris-feedback.zip. Existing files are never overwritten. Choose another folder if needed.\n\
             {drafts}\n\
             Usage statistics and automatic error reports are off by default. Manual feedback leaves both settings unchanged.\n\
             {counts}\n\
             For older profiles and backups, open Settings > Getting started > Import and recovery.\n\n\
             GitHub source and public issues\n{SOURCE}\n{ISSUES}\n\
             Release notes\n{RELEASES}\nPlugin organization\n{PLUGINS}\n\
             Report security issues privately\n{SECURITY}\n\
             For risks involving Iris or its permissions, use the private report link for Iris maintainers. For problems confined to a plugin, use its publisher’s private channel. Never post private reports in public issues. Iris never forwards your report."
        );
    }
    format!(
        "Iris {version} · 离线反馈\n\
         {local}\n\
         文件打开失败时，也可在错误提示旁选“离线反馈”。编辑页初始为空，不自动附加文件或错误摘要。\n\
         Tab 和 Shift+Tab 移动焦点，F6 切换区域，Esc 返回。\n\
         输入单行文字，最多 4,000 字。请勿填写路径、账号或凭据。\n\
         打开“补充信息”，选“添加联系邮箱”并“确认添加邮箱”，或选“添加版本与平台”。选“移除联系邮箱”或“移除版本与平台”可撤回。复制和导出包含已选信息，草稿不包含。\n\
         用“选择截图”选一张不超过 2 MiB 的静态 PNG。选“原始尺寸”后可用方向键平移。选“添加这张截图”确认，或按 Esc 放弃。返回编辑页可用“查看截图”复核，也可移除截图。\n\
         选“预览反馈”，再选“选择文件夹并导出”。纯文字保存为 iris-feedback.txt，附截图时保存为 iris-feedback.zip。同名文件不会被覆盖，可另选文件夹重试。\n\
         {drafts}\n\
         使用统计和自动错误摘要各自默认关闭。手动反馈不会打开它们。\n\
         {counts}\n\
         查看旧资料或备份说明，请前往“设置 > 帮助与入门 > 资料导入与恢复”。\n\n\
         GitHub 源码与公开问题\n{SOURCE}\n{ISSUES}\n\
         发行说明\n{RELEASES}\n插件组织\n{PLUGINS}\n\
         安全问题请私密报告\n{SECURITY}\n\
         涉及 Iris 本体或权限边界，请通过上方私密入口联系 Iris 维护者。仅涉及插件时，请使用发布者的私密渠道。公开问题中请勿粘贴私密报告。Iris 不会转交反馈。"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guest_help_names_the_actual_controls_in_both_languages() {
        use Command::*;
        let zh = Appearance::default();
        let en = zh.with_english(true);
        for a in [zh, en] {
            let text = document(Storage::Written, a, true);
            for (command, page, pending) in [
                (Details, Page::Edit, false),
                (EnterEmail, Page::Details, false),
                (AttachEmail, Page::Email, false),
                (RemoveEmail, Page::Details, false),
                (Environment(true), Page::Details, false),
                (Environment(false), Page::Details, false),
                (Pick, Page::Edit, false),
                (Inspect, Page::Edit, false),
                (Remove, Page::Edit, false),
                (Zoom, Page::Picture, true),
                (Keep, Page::Picture, true),
                (Review, Page::Edit, false),
                (Export, Page::Review, false),
                (ShowDraft, Page::Review, false),
                (Replace, Page::Review, false),
                (IncludeErrors, Page::Errors(Some(true)), false),
                (DetachErrors, Page::Edit, false),
                (ClearErrors, Page::Errors(Some(false)), false),
            ] {
                let (id, label) = command.label(a, page, pending, false);
                assert!(text.contains(label), "{id} missing {label}");
                assert_eq!(id, command.label(zh, page, pending, false).0);
            }
            assert!(text.contains(a.label(
                "设置 > 帮助与入门 > 资料导入与恢复",
                "Settings > Getting started > Import and recovery"
            )));
            for (zh, en) in [
                (
                    "错误提示旁选“离线反馈”",
                    "Offline feedback beside the error",
                ),
                (
                    "不自动附加文件或错误摘要",
                    "No file or error summary is attached automatically",
                ),
                (
                    "私密入口联系 Iris 维护者",
                    "private report link for Iris maintainers",
                ),
                ("发布者的私密渠道", "publisher’s private channel"),
                ("不会转交反馈", "never forwards your report"),
            ] {
                assert!(text.contains(a.label(zh, en)));
            }
            let private = document(Storage::Off, a, false);
            assert!(
                private.contains(a.label("无法附加错误摘要", "No error summary can be attached"))
            );
            for command in [
                ShowDraft,
                Save,
                Replace,
                IncludeErrors,
                DetachErrors,
                ClearErrors,
            ] {
                assert!(!private.contains(command.label(a, Page::Edit, false, false).1));
            }
            let retry = document(Storage::Retry, a, true);
            assert!(retry.contains(Retry.label(a, Page::Edit, false, false).1));
            assert!(!retry.contains(Replace.label(a, Page::Review, false, false).1));
        }
        let text = document(Storage::Empty, en, true);
        assert!(!text.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c)));
        for part in "No sign-in|Nothing is sent|Shift+Tab|F6|Esc|4,000|2 MiB|iris-feedback.zip|iris-feedback.txt|never overwritten|off by default".split('|') {
            assert!(text.contains(part), "{part}");
        }
        for command in [Source, Release, Security, Plugins] {
            assert!(text.lines().any(|line| Some(line) == command.url()));
        }
    }

    #[test]
    fn offline_help_separates_automatic_services_from_revocable_manual_details() {
        for storage in [
            Storage::Off,
            Storage::Retry,
            Storage::Empty,
            Storage::Written,
            Storage::Reviewed,
        ] {
            let text = document(storage, Appearance::default(), true);
            for required in "使用统计|自动错误摘要|各自默认关闭|本机诊断|隐私窗口不记录|移除错误摘要|已导出的文件".split('|') {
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
        let text = document(Storage::Off, Appearance::default(), false);
        for (action, url) in [
            (Command::Source, SOURCE),
            (Command::Release, RELEASES),
            (Command::Plugins, PLUGINS),
            (Command::Security, SECURITY),
        ] {
            assert_eq!(action.url(), Some(url));
            assert_eq!(text.lines().filter(|line| *line == url).count(), 1);
        }
        assert!(text.lines().any(|line| line == ISSUES));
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
            let text = document(storage, Appearance::default(), true);
            for part in "无需登录|不自动补交|4,000|2 MiB|静态 PNG|可移除|Shift+Tab|F6|Esc|iris-feedback.txt|iris-feedback.zip|同名文件不会被覆盖".split('|') {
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
