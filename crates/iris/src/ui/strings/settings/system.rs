//! Bilingual (`zh-Hans` / `en`) copy for General -> Auto-Update and File Associations sections.

use iris_core::locale::UiLocale;
use iris_core::settings::AutoUpdateMode;

// ── Software Version & Auto-Update section ────────────────────────────────────

l10n!(pub(in crate::ui) update_section_label => ("软件版本与自动更新", "Software Version & Auto-Update"););

pub(in crate::ui) fn client_version_title(loc: UiLocale, ver: &str) -> String {
    match loc {
        UiLocale::ZhHans => format!("客户端版本 · v{ver}"),
        UiLocale::En => format!("Client Version · v{ver}"),
    }
}

pub(in crate::ui) const fn update_idle_desc(loc: UiLocale, mode: AutoUpdateMode) -> &'static str {
    match mode {
        AutoUpdateMode::AutoDownload => loc.pick(
            "启动后自动检查 GitHub Releases 正式版，并在后台静默下载与 SHA-256 校验",
            "Checks GitHub Releases on launch, silently downloading and SHA-256 verifying updates",
        ),
        AutoUpdateMode::NotifyOnly => loc.pick(
            "启动后自动检查新版本并提示，需手动确认后下载",
            "Checks for releases on launch and notifies you before downloading",
        ),
        AutoUpdateMode::Off => loc.pick(
            "已关闭自动检查，可随时点击右侧按钮手动检查更新",
            "Automatic checks are off; click the button to check manually anytime",
        ),
    }
}

l10n! {
    pub(in crate::ui), {
        update_check_btn => ("检查更新", "Check Updates");
        update_checking_desc => ("正在连接更新源检查最新稳定版本…", "Contacting release feed for the latest stable version…");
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
    delta_bytes: Option<u64>,
    full_bytes: Option<u64>,
) -> String {
    if let Some(delta_sz) = delta_bytes.filter(|&sz| sz > 0) {
        let delta_mib = delta_sz as f64 / (1024.0 * 1024.0);
        if let Some(full_sz) = full_bytes.filter(|&sz| sz > delta_sz) {
            let full_mib = full_sz as f64 / (1024.0 * 1024.0);
            return match loc {
                UiLocale::ZhHans => format!(
                    "发现新版本 v{ver}（增量更新 {delta_mib:.1} MiB，原包 {full_mib:.1} MiB），点击右侧按钮后台下载"
                ),
                UiLocale::En => format!(
                    "Version v{ver} is available (incremental {delta_mib:.1} MiB vs {full_mib:.1} MiB full). Click to download in the background."
                ),
            };
        }
        return match loc {
            UiLocale::ZhHans => {
                format!("发现新版本 v{ver}（增量更新 {delta_mib:.1} MiB），点击右侧按钮后台下载")
            }
            UiLocale::En => format!(
                "Version v{ver} is available (incremental {delta_mib:.1} MiB). Click to download in the background."
            ),
        };
    }
    match loc {
        UiLocale::ZhHans => format!("发现新版本 v{ver}，点击右侧按钮后台下载并校验更新包"),
        UiLocale::En => {
            format!("Version v{ver} is available. Click to download and verify in the background.")
        }
    }
}

l10n!(pub(in crate::ui) update_download_btn => ("下载并准备更新", "Download Update"););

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
    is_delta: bool,
) -> String {
    let dl_mib = downloaded as f64 / (1024.0 * 1024.0);
    if let Some(tot) = total.filter(|&tot| tot > 0) {
        let tot_mib = tot as f64 / (1024.0 * 1024.0);
        let pct = (downloaded.saturating_mul(100) / tot).min(100);
        match (loc, is_delta) {
            (UiLocale::ZhHans, true) => format!(
                "正在后台下载增量更新 v{ver}（{dl_mib:.1} / {tot_mib:.1} MiB · {pct}%），不打断当前播放…"
            ),
            (UiLocale::ZhHans, false) => format!(
                "正在后台下载 v{ver}（{dl_mib:.1} / {tot_mib:.1} MiB · {pct}%），不打断当前播放…"
            ),
            (UiLocale::En, true) => format!(
                "Downloading incremental update v{ver} ({dl_mib:.1} / {tot_mib:.1} MiB · {pct}%) without interrupting playback…"
            ),
            (UiLocale::En, false) => format!(
                "Downloading v{ver} in background ({dl_mib:.1} / {tot_mib:.1} MiB · {pct}%) without interrupting playback…"
            ),
        }
    } else {
        match (loc, is_delta) {
            (UiLocale::ZhHans, true) => {
                format!("正在后台下载增量更新 v{ver}（已接收 {dl_mib:.1} MiB）…")
            }
            (UiLocale::ZhHans, false) => {
                format!("正在后台下载 v{ver}（已接收 {dl_mib:.1} MiB）…")
            }
            (UiLocale::En, true) => {
                format!("Downloading incremental update v{ver} ({dl_mib:.1} MiB received)…")
            }
            (UiLocale::En, false) => {
                format!("Downloading v{ver} in background ({dl_mib:.1} MiB received)…")
            }
        }
    }
}

l10n!(pub(in crate::ui) update_downloading_btn => ("下载中…", "Downloading…"););

pub(in crate::ui) fn update_ready_restart_desc(
    loc: UiLocale,
    ver: &str,
    used_delta: bool,
) -> String {
    match (loc, used_delta) {
        (UiLocale::ZhHans, true) => {
            format!("新版本 v{ver} 已通过增量更新校验就绪，重启即可自动完成替换")
        }
        (UiLocale::ZhHans, false) => {
            format!("新版本 v{ver} 已通过 SHA-256 校验并解压就绪，重启即可自动完成替换")
        }
        (UiLocale::En, true) => {
            format!(
                "Version v{ver} is verified via incremental update and ready. Restart to apply automatically."
            )
        }
        (UiLocale::En, false) => {
            format!(
                "Version v{ver} is verified (SHA-256) and unpacked. Restart to apply automatically."
            )
        }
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
            "当前目录只读，请定位已校验更新包手动替换",
            "Install folder is read-only; reveal the verified package to replace manually",
        )
    });
    match loc {
        UiLocale::ZhHans => format!("新版本 v{ver} 已校验完成（{why}）"),
        UiLocale::En => format!("Version v{ver} verified ({why})"),
    }
}

pub(in crate::ui) const fn update_retry_btn(loc: UiLocale, has_retry: bool) -> &'static str {
    if has_retry {
        loc.pick("重试下载", "Retry Download")
    } else {
        loc.pick("重试检查", "Retry Check")
    }
}

l10n!(pub(in crate::ui) auto_update_policy_title => ("自动检查与更新策略", "Auto-Update Policy"););

pub(in crate::ui) const fn auto_update_policy_hint(loc: UiLocale, is_macos: bool) -> &'static str {
    if is_macos {
        loc.pick(
            "后台静默校验更新包并支持原地覆盖替换（自动清理 macOS 隔离属性免输 xattr）",
            "Verifies updates in the background and applies them in place (clears macOS quarantine automatically)",
        )
    } else {
        loc.pick(
            "后台静默校验更新包并支持自动安装或便携目录原地替换",
            "Verifies updates in the background and applies them in place automatically",
        )
    }
}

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
        UiLocale::ZhHans => format!(
            "当前程序已向当前用户注册全部 {ext_count} 种音视频与图片格式，可在 Windows「默认应用」中将 Iris 设为默认播放器"
        ),
        UiLocale::En => format!(
            "Registered all {ext_count} video, audio, and photo formats for this user. Set Iris as default in Windows Default Apps."
        ),
    }
}

l10n! {
    pub(in crate::ui), {
        file_assoc_other_path_badge => ("指向其他位置", "Other Location");
        file_assoc_other_path_desc => ("当前系统文件关联指向其他目录的 Iris 程序，点击下方按钮可更新为当前程序并打开默认应用设置", "Current file associations point to another Iris executable. Click below to update to this build and open Default Apps.");
        file_assoc_unregistered_badge => ("未注册", "Not Registered");
    }
}

pub(in crate::ui) fn file_assoc_unregistered_desc(loc: UiLocale, ext_count: usize) -> String {
    match loc {
        UiLocale::ZhHans => format!(
            "尚未写入当前用户（HKCU）文件关联；支持全部 {ext_count} 种音视频与图片格式，无需管理员权限"
        ),
        UiLocale::En => format!(
            "Per-user (HKCU) file associations are not registered yet. Supports {ext_count} media formats with no admin rights required."
        ),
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
        UiLocale::ZhHans => format!(
            "Iris 应用包已声明 {ext_count} 种音视频与图片格式支持，macOS 由系统访达统一管理默认应用："
        ),
        UiLocale::En => format!(
            "The Iris app bundle declares {ext_count} video, audio, and photo formats. macOS manages default apps in Finder:"
        ),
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
        about_repo_desc => ("查看源码、架构文档与开发进度", "Browse source code, architecture docs, and roadmap");
        about_org_title => ("插件组织（iris-plugins）", "Plugin Organization (iris-plugins)");
        about_org_desc => ("社区插件仓库、目录索引与插件开发模板", "Community plugins, directory registry, and plugin templates");
        about_releases_title => ("版本发布与更新日志", "Releases & Changelog");
        about_releases_desc => ("下载各平台安装包、便携包与对应源码归档", "Download platform installers, portable zips, and source archives");
        about_issues_title => ("问题反馈与功能建议", "Issues & Feature Requests");
        about_issues_desc => ("提交 Bug 报告或参与新功能讨论", "Report bugs or suggest improvements on GitHub");
        about_security_title => ("安全漏洞私密报告", "Report a Security Vulnerability");
        about_security_desc => ("通过 GitHub Security Advisories 私密提交安全问题", "Privately report security issues via GitHub Security Advisories");
    }
}

l10n! {
    pub(in crate::ui), {
        thumb_title => ("系统视频缩略图", "System Video Thumbnails");
        thumb_on => ("已开启", "On");
        thumb_off => ("已关闭", "Off");
        thumb_partial => ("部分格式已开启", "On for some formats");
        thumb_inactive => ("注册已失效", "Inactive");
        thumb_inactive_desc => ("系统已停用或替换了此扩展。关闭可清理 Iris 的剩余注册。", "The system disabled or replaced this extension. Turn it off to remove the remaining Iris registration.");
        thumb_other => ("其他副本", "Other copy");
        thumb_other_desc => ("另一份 Iris 已注册此扩展，请在那份应用中管理。", "Manage this extension in the other copy of Iris that registered it.");
        thumb_blocked => ("已有其他处理器", "Other providers in use");
        thumb_prefer => ("优先使用 Iris 缩略图", "Prefer Iris thumbnails");
        thumb_prefer_desc => ("对 MP4、M4V、MOV、MKV 和 WebM 优先使用 Iris 生成缩略图，仅影响当前用户。关闭或卸载时恢复原处理器，不改变默认播放器。", "Prefer Iris for MP4, M4V, MOV, MKV and WebM thumbnails for this user. Turning it off or uninstalling restores previous providers without changing the default player.");
        thumb_working => ("处理中…", "Working…");
        thumb_failed => ("操作失败", "Operation failed");
        thumb_retry => ("重新检查", "Check again");
        thumb_unavailable => ("不可用", "Unavailable");
        thumb_setup => ("请用新版安装程序安装或修复 Iris，以便卸载时自动恢复缩略图。", "Install or repair Iris with the latest Setup so uninstall can restore thumbnails.");
        thumb_bundle => ("请从安装好的 Iris.app 中使用此功能。", "This feature requires the installed Iris.app bundle.");
        thumb_enable => ("开启视频缩略图", "Enable video thumbnails");
        thumb_disable => ("关闭视频缩略图", "Disable video thumbnails");
        thumb_windows => ("为资源管理器生成 MP4、M4V、MOV、MKV 和 WebM 缩略图。跳过已有第三方处理器的格式，不改变默认播放器。", "Generate MP4, M4V, MOV, MKV and WebM thumbnails in Explorer. Formats with third-party providers are skipped. Your default player stays unchanged.");
        thumb_mac => ("向访达提供 MP4、M4V、MOV、MKV 和 WebM 缩略图。由 macOS 选择提供方，其他扩展和默认播放器保持不变。", "Offer MP4, M4V, MOV, MKV and WebM thumbnails in Finder. macOS chooses the provider. Other extensions and your default player stay unchanged.");
    }
}
