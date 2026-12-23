//! Bilingual (`zh-Hans` / `en`) copy for General -> Auto-Update and File Associations sections.

use iris_core::locale::UiLocale;
use iris_core::settings::AutoUpdateMode;

// ── Software Version & Auto-Update section ────────────────────────────────────

l10n!(pub(in crate::ui) update_section_label => ("版本与更新", "Version & Updates"););

pub(in crate::ui) fn client_version_title(loc: UiLocale, ver: &str) -> String {
    match loc {
        UiLocale::ZhHans => format!("客户端版本 · v{ver}"),
        UiLocale::En => format!("Client Version · v{ver}"),
    }
}

pub(in crate::ui) const fn update_idle_desc(loc: UiLocale, mode: AutoUpdateMode) -> &'static str {
    match mode {
        AutoUpdateMode::AutoDownload => loc.pick(
            "启动后自动下载新版本，点重启才会更新",
            "New versions download after launch and install when you restart from here",
        ),
        AutoUpdateMode::NotifyOnly => loc.pick(
            "启动后有新版本会提醒，由你决定下载",
            "Tells you about new versions; you choose when to download",
        ),
        AutoUpdateMode::Off => loc.pick("不会自动检查", "Automatic checks are off"),
    }
}

l10n! {
    pub(in crate::ui), {
        update_check_btn => ("检查更新", "Check Updates");
        update_checking_desc => ("正在检查…", "Checking…");
        update_checking_btn => ("检查中…", "Checking…");
    }
}

pub(in crate::ui) fn update_up_to_date_desc(loc: UiLocale, ver: &str) -> String {
    match loc {
        UiLocale::ZhHans => format!("当前已是最新正式版本（v{ver}）"),
        UiLocale::En => format!("You are up to date (v{ver})"),
    }
}

l10n!(pub(in crate::ui) update_recheck_btn => ("重新检查", "Check Again"););

pub(in crate::ui) fn update_available_download_desc(
    loc: UiLocale,
    ver: &str,
    download_bytes: Option<u64>,
) -> String {
    let size = download_bytes
        .filter(|&bytes| bytes > 0)
        .map(|bytes| bytes as f64 / (1024.0 * 1024.0));
    match (loc, size) {
        (UiLocale::ZhHans, Some(mib)) => format!("有新版本 v{ver}（{mib:.1} MiB）"),
        (UiLocale::ZhHans, None) => format!("有新版本 v{ver}"),
        (UiLocale::En, Some(mib)) => format!("Version v{ver} is available ({mib:.1} MiB)"),
        (UiLocale::En, None) => format!("Version v{ver} is available"),
    }
}

l10n!(pub(in crate::ui) update_download_btn => ("下载更新", "Download Update"););

pub(in crate::ui) fn update_available_fallback_desc(
    loc: UiLocale,
    ver: &str,
    reason: Option<&str>,
) -> String {
    let why = reason.unwrap_or_else(|| {
        loc.pick(
            "请前往发布页面下载对应安装包",
            "Download the installer from the release page",
        )
    });
    match loc {
        UiLocale::ZhHans => format!("发现新版本 v{ver}（{why}）"),
        UiLocale::En => format!("Version v{ver} available ({why})"),
    }
}

l10n!(pub(in crate::ui) update_open_release_btn => ("前往发布页", "Open Release Page"););

pub(in crate::ui) fn update_downloading_desc(
    loc: UiLocale,
    ver: &str,
    downloaded: u64,
    total: Option<u64>,
) -> String {
    let dl_mib = downloaded as f64 / (1024.0 * 1024.0);
    let progress = match total.filter(|&total| total > 0) {
        Some(total) => {
            let tot_mib = total as f64 / (1024.0 * 1024.0);
            let pct = (downloaded.saturating_mul(100) / total).min(100);
            format!("{dl_mib:.1} / {tot_mib:.1} MiB · {pct}%")
        }
        None => format!("{dl_mib:.1} MiB"),
    };
    match loc {
        UiLocale::ZhHans => format!("正在下载 v{ver}（{progress}），不影响播放"),
        UiLocale::En => format!("Downloading v{ver} ({progress}); playback is not interrupted"),
    }
}

l10n!(pub(in crate::ui) update_downloading_btn => ("下载中…", "Downloading…"););

pub(in crate::ui) fn update_ready_restart_desc(loc: UiLocale, ver: &str) -> String {
    match loc {
        UiLocale::ZhHans => format!("新版本 v{ver} 已下载好，重启后更新"),
        UiLocale::En => format!("Version v{ver} is downloaded. Restart to update."),
    }
}

l10n!(pub(in crate::ui) update_restart_btn => ("立即重启更新", "Restart to Update"););

pub(in crate::ui) fn update_ready_fallback_desc(
    loc: UiLocale,
    ver: &str,
    reason: Option<&str>,
) -> String {
    let why = reason.unwrap_or_else(|| {
        loc.pick(
            "安装位置不能写入，请手动替换",
            "the install folder is read-only; replace it manually",
        )
    });
    match loc {
        UiLocale::ZhHans => format!("新版本 v{ver} 已下载好（{why}）"),
        UiLocale::En => format!("Version v{ver} is downloaded ({why})"),
    }
}

pub(in crate::ui) const fn update_retry_btn(loc: UiLocale, has_retry: bool) -> &'static str {
    if has_retry {
        loc.pick("重试下载", "Retry Download")
    } else {
        loc.pick("重试检查", "Retry Check")
    }
}

l10n!(pub(in crate::ui) auto_update_policy_title => ("自动更新", "Auto-Update"););

pub(in crate::ui) const fn auto_update_options(
    loc: UiLocale,
) -> [(&'static str, AutoUpdateMode); 3] {
    [
        (
            loc.pick("自动下载", "Auto Download"),
            AutoUpdateMode::AutoDownload,
        ),
        (
            loc.pick("仅提醒", "Notify Only"),
            AutoUpdateMode::NotifyOnly,
        ),
        (loc.pick("关闭", "Off"), AutoUpdateMode::Off),
    ]
}

// ── File Associations section ─────────────────────────────────────────────────

l10n! {
    pub(in crate::ui), {
        file_assoc_section_title => ("文件关联与默认播放器", "File Associations & Default Player");
        file_assoc_win_row_title => ("系统文件关联", "System File Associations");
        file_assoc_registered_badge => ("已注册", "Registered");
    }
}

pub(in crate::ui) fn file_assoc_registered_desc(loc: UiLocale, ext_count: usize) -> String {
    match loc {
        UiLocale::ZhHans => {
            format!("已支持打开 {ext_count} 种格式，在 Windows「默认应用」里选 Iris 即可设为默认")
        }
        UiLocale::En => format!(
            "Iris can open {ext_count} formats. Choose it in Windows Default Apps to make it the default."
        ),
    }
}

l10n! {
    pub(in crate::ui), {
        file_assoc_other_path_badge => ("指向其他位置", "Other Location");
        file_assoc_other_path_desc => ("现在关联的是另一个位置的 Iris，点下方按钮改为当前这个", "Files open with another copy of Iris. Click below to switch to this one.");
        file_assoc_unregistered_badge => ("未注册", "Not Registered");
    }
}

pub(in crate::ui) fn file_assoc_unregistered_desc(loc: UiLocale, ext_count: usize) -> String {
    match loc {
        UiLocale::ZhHans => format!("注册后可用 Iris 打开 {ext_count} 种格式，不需要管理员权限"),
        UiLocale::En => {
            format!("Register to open {ext_count} formats with Iris. No admin rights needed.")
        }
    }
}

l10n! {
    pub(in crate::ui), {
        file_assoc_register_open_btn => ("注册文件关联并打开默认应用设置", "Register & Open Default Apps");
        file_assoc_unregister_btn => ("移除文件关联", "Remove Associations");
        file_assoc_register_ok_toast => ("已注册文件关联，请在系统默认应用中将 Iris 设为默认播放器", "Registered file associations. Choose Iris in Default Apps.");
    }
}

pub(in crate::ui) fn file_assoc_open_default_err_toast(
    loc: UiLocale,
    err: impl std::fmt::Display,
) -> String {
    match loc {
        UiLocale::ZhHans => format!("已注册文件关联，但未能打开系统默认应用设置 · {err}"),
        UiLocale::En => format!("Registered associations, but failed to open Default Apps · {err}"),
    }
}

pub(in crate::ui) fn file_assoc_register_err_toast(
    loc: UiLocale,
    err: impl std::fmt::Display,
) -> String {
    match loc {
        UiLocale::ZhHans => format!("注册文件关联失败 · {err}"),
        UiLocale::En => format!("Failed to register file associations · {err}"),
    }
}

l10n!(pub(in crate::ui) file_assoc_unregister_ok_toast => ("已移除文件关联", "Removed file associations"););

pub(in crate::ui) fn file_assoc_unregister_err_toast(
    loc: UiLocale,
    err: impl std::fmt::Display,
) -> String {
    match loc {
        UiLocale::ZhHans => format!("移除文件关联失败 · {err}"),
        UiLocale::En => format!("Failed to remove file associations · {err}"),
    }
}

l10n! {
    pub(in crate::ui), {
        file_assoc_macos_row_title => ("系统默认打开方式", "System Default Handler");
        file_assoc_macos_badge => ("系统管理", "System Managed");
    }
}

pub(in crate::ui) fn file_assoc_macos_desc(loc: UiLocale, ext_count: usize) -> String {
    match loc {
        UiLocale::ZhHans => format!("Iris 能打开 {ext_count} 种格式。要设为默认，在访达里操作："),
        UiLocale::En => {
            format!("Iris can open {ext_count} formats. To make it the default, use Finder:")
        }
    }
}

l10n! {
    pub(in crate::ui), {
        file_assoc_macos_guidance => ("访达 → 文件右键显示简介 → 打开方式选择 Iris → 全部更改", "Finder → Right-click file → Get Info → Open with: Iris → Change All");

        // ── About tab ─────────────────────────────────────────────────────────────────
        about_tagline => ("面向视频、音频与图片的跨平台原生桌面播放器", "Cross-platform native desktop media player for video, audio, and photos");
        about_links_section_label => ("项目与社区链接", "Project & Community Links");
        about_open_link_btn => ("打开", "Open");
        about_repo_title => ("GitHub 主仓库", "GitHub Repository");
        about_repo_desc => ("源码与开发进度", "Source code and progress");
        about_org_title => ("插件组织（iris-plugins）", "Plugin Organization (iris-plugins)");
        about_org_desc => ("社区插件与开发模板", "Community plugins and templates");
        about_releases_title => ("版本发布与更新日志", "Releases & Changelog");
        about_releases_desc => ("各版本安装包与更新内容", "Installers and release notes");
        about_issues_title => ("问题反馈与功能建议", "Issues & Feature Requests");
        about_issues_desc => ("报告问题或提建议", "Report a problem or suggest an idea");
        about_security_title => ("安全漏洞私密报告", "Report a Security Vulnerability");
        about_security_desc => ("只有维护者能看到", "Only the maintainers can see it");
    }
}
