//! Centralized bilingual (`zh-Hans` / `en`) copy for Settings -> Plugins
//! (installed list, plugin detail, GitHub updates, diagnostics, directory, audit) and Shortcuts.

use iris_app::{
    AuditCapabilityGroup, DiagnosticSource, RegistryKind, RuntimeReason, RuntimeState,
    SafeModeReason,
};
use iris_core::keymap::{self, AffectedBinding, BindingSource};
use iris_core::locale::UiLocale;

use crate::ui::state::PluginsView;

/// Bilingual filter tokens for plugin shortcut rows.
pub(in crate::ui) const PLUGIN_SHORTCUT_KEYWORDS: &str = "plugin 插件";

// ── Plugins tab ───────────────────────────────────────────────────────────────

pub(in crate::ui) const fn plugins_view_label(loc: UiLocale, view: PluginsView) -> &'static str {
    match view {
        PluginsView::Installed => loc.pick("已安装", "Installed"),
        PluginsView::Discover => loc.pick("发现", "Discover"),
        PluginsView::Permissions => loc.pick("权限", "Permissions"),
    }
}

pub(in crate::ui) fn plugins_summary(
    loc: UiLocale,
    total: usize,
    enabled: usize,
    failed: usize,
) -> String {
    match (loc, failed) {
        (UiLocale::ZhHans, 0) => format!("{total} 个插件 · {enabled} 个已启用"),
        (UiLocale::ZhHans, _) => format!("{total} 个插件 · {enabled} 个已启用 · {failed} 个异常"),
        (UiLocale::En, 0) => format!("{total} plugin(s) · {enabled} enabled"),
        (UiLocale::En, _) => format!("{total} plugin(s) · {enabled} enabled · {failed} failing"),
    }
}

l10n! {
    pub(in crate::ui), {
        dependency_title => ("可选功能", "Optional features");
        dependency_update => ("更新", "Update");
        dependency_enable => ("启用", "Enable");
        dependency_view => ("查看插件", "View plugin");
        plugins_empty_title => ("还没有安装插件", "No plugins installed yet");
        plugins_empty_hint => ("在「发现」中浏览社区主题与数据源插件，或从 GitHub 仓库安装。", "Browse community themes and source plugins in Discover, or install from a GitHub repository.");
        browse_directory_btn => ("浏览社区目录 →", "Browse Directory →");
        plugins_dir_label => ("插件目录", "Plugins Folder");
        manual_install_title => ("手动安装", "Manual Install");
        manual_install_hint => ("从 GitHub 仓库或本地 .irisplugin 安装包安装，安装前都会弹出权限审核。", "Install from a GitHub repository or a local .irisplugin package; every install opens a permission review first.");
    }
}

pub(in crate::ui) const fn install_github_btn(loc: UiLocale, installing: bool) -> &'static str {
    if installing {
        loc.pick("正在拉取…", "Fetching…")
    } else {
        loc.pick("GitHub 仓库", "GitHub Repository")
    }
}

l10n!(pub(in crate::ui) install_local_pkg_btn => ("本地安装包", "Local Package"););

pub(in crate::ui) const fn check_updates_btn(loc: UiLocale, checking: bool) -> &'static str {
    if checking {
        loc.pick("检查中…", "Checking…")
    } else {
        loc.pick("检查更新", "Check Updates")
    }
}

l10n!(pub(in crate::ui) rescan_plugins_btn => ("重新扫描", "Rescan"););

/// Runtime flavour shown in the plugin detail header.
pub(in crate::ui) const fn plugin_runtime_tag(
    loc: UiLocale,
    declarative: bool,
    has_workbench: bool,
) -> &'static str {
    match (declarative, has_workbench) {
        (true, true) => loc.pick("纯声明工作台", "Declarative Workbench"),
        (true, false) => loc.pick("纯声明式", "Declarative"),
        (false, true) => loc.pick("工作台 · Wasm 沙箱", "Workbench · Wasm Sandbox"),
        (false, false) => loc.pick("Wasm 沙箱", "Wasm Sandbox"),
    }
}

/// Where an installed plugin came from (precedence: official, dev folder, GitHub, local).
pub(in crate::ui) const fn plugin_origin_label(
    loc: UiLocale,
    is_official: bool,
    is_dev: bool,
    is_github: bool,
) -> &'static str {
    if is_official {
        loc.pick("官方", "Official")
    } else if is_dev {
        loc.pick("开发目录", "Dev Folder")
    } else if is_github {
        "GitHub"
    } else {
        loc.pick("本地安装", "Local")
    }
}

l10n!(pub(in crate::ui) plugin_status_stopping => ("正在停止", "Stopping"););
l10n_fmt!(plugin_status_failed(detail: &str) => ("异常：{detail}", "Error: {detail}"));

pub(in crate::ui) const fn plugin_runtime_state_badge(
    loc: UiLocale,
    state: &RuntimeState,
) -> &'static str {
    match state {
        RuntimeState::DeclarativeApplied => loc.pick("已应用（纯声明）", "Applied (Declarative)"),
        RuntimeState::Dormant => loc.pick("未运行（按需激活）", "Dormant (On Demand)"),
        RuntimeState::Loading => loc.pick("加载中", "Loading"),
        RuntimeState::Running { .. } => loc.pick("运行中", "Running"),
        RuntimeState::Standby { .. } => loc.pick("短暂待机", "Standby"),
        RuntimeState::Disabled => loc.pick("用户禁用", "Disabled by User"),
        RuntimeState::FaultSuspended { .. } => loc.pick("故障暂停", "Fault Suspended"),
        RuntimeState::SecurityBlocked { .. } => loc.pick("安全阻止", "Security Blocked"),
    }
}

pub(in crate::ui) fn plugin_runtime_reason_label(loc: UiLocale, reason: &RuntimeReason) -> String {
    match (loc, reason) {
        (UiLocale::ZhHans, RuntimeReason::Streaming(n)) => format!("正在为 {n} 个窗口供流"),
        (UiLocale::En, RuntimeReason::Streaming(1)) => "Streaming for 1 window".to_owned(),
        (UiLocale::En, RuntimeReason::Streaming(n)) => format!("Streaming for {n} windows"),
        (UiLocale::ZhHans, RuntimeReason::ActiveUi(0 | 1)) => "界面使用中".to_owned(),
        (UiLocale::ZhHans, RuntimeReason::ActiveUi(n)) => format!("界面使用中（{n} 窗口）"),
        (UiLocale::En, RuntimeReason::ActiveUi(0 | 1)) => "UI active".to_owned(),
        (UiLocale::En, RuntimeReason::ActiveUi(n)) => format!("UI active ({n} windows)"),
        (UiLocale::ZhHans, RuntimeReason::InFlightRequests(0 | 1)) => "请求处理中".to_owned(),
        (UiLocale::ZhHans, RuntimeReason::InFlightRequests(n)) => format!("{n} 个请求处理中"),
        (UiLocale::En, RuntimeReason::InFlightRequests(0 | 1)) => "Request in flight".to_owned(),
        (UiLocale::En, RuntimeReason::InFlightRequests(n)) => format!("{n} requests in flight"),
        (UiLocale::ZhHans, RuntimeReason::BackgroundTasks(0 | 1)) => "后台任务".to_owned(),
        (UiLocale::ZhHans, RuntimeReason::BackgroundTasks(n)) => format!("{n} 个后台任务"),
        (UiLocale::En, RuntimeReason::BackgroundTasks(0 | 1)) => "Background task".to_owned(),
        (UiLocale::En, RuntimeReason::BackgroundTasks(n)) => format!("{n} background tasks"),
    }
}

pub(in crate::ui) fn plugin_runtime_state_detail(loc: UiLocale, state: &RuntimeState) -> String {
    match state {
        RuntimeState::Running { reasons } if !reasons.is_empty() => {
            let joined = reasons
                .iter()
                .map(|r| plugin_runtime_reason_label(loc, r))
                .collect::<Vec<_>>()
                .join(" / ");
            match loc {
                UiLocale::ZhHans => format!("运行中 · {joined}"),
                UiLocale::En => format!("Running · {joined}"),
            }
        }
        RuntimeState::Standby { .. } => loc
            .pick(
                "短暂待机（空闲后自动回收）",
                "Standby (auto-reclaims when idle)",
            )
            .to_owned(),
        RuntimeState::FaultSuspended {
            consecutive_init_failures,
            ..
        } if *consecutive_init_failures > 0 => match loc {
            UiLocale::ZhHans => {
                format!("故障暂停（连续初始化失败 {consecutive_init_failures} 次）")
            }
            UiLocale::En => {
                format!("Fault Suspended ({consecutive_init_failures} consecutive init failures)")
            }
        },
        RuntimeState::SecurityBlocked { code } => {
            let detail = iris_app::error_code_label(loc, *code);
            match loc {
                UiLocale::ZhHans => format!("安全阻止：{detail}"),
                UiLocale::En => format!("Security Blocked: {detail}"),
            }
        }
        _ => plugin_runtime_state_badge(loc, state).to_owned(),
    }
}

l10n! {
    pub(in crate::ui), {
        plugin_fault_suspended_badge => ("故障暂停", "Fault Suspended");
        plugin_security_blocked_badge => ("安全阻止", "Security Blocked");
        plugin_auto_paused_badge => ("自动触发已暂停", "Auto-Triggers Paused");
    }
}

pub(in crate::ui) fn plugin_fault_suspended_title(
    loc: UiLocale,
    version: &str,
    consecutive_failures: u32,
) -> String {
    let ver_part = if version.is_empty() {
        String::new()
    } else {
        format!(" v{version}")
    };
    match (loc, consecutive_failures) {
        (UiLocale::ZhHans, 0) => format!("当前版本{ver_part}已故障暂停"),
        (UiLocale::ZhHans, n) => format!("当前版本{ver_part}已故障暂停（连续初始化失败 {n} 次）"),
        (UiLocale::En, 0) => format!("Version{ver_part} is fault-suspended"),
        (UiLocale::En, n) => {
            format!("Version{ver_part} is fault-suspended ({n} consecutive init failures)")
        }
    }
}

pub(in crate::ui) fn plugin_fault_suspended_desc(loc: UiLocale, version: &str) -> String {
    let ver_label = if version.is_empty() {
        loc.pick("当前版本", "the current version").to_owned()
    } else {
        format!("v{version}")
    };
    match loc {
        UiLocale::ZhHans => format!(
            "为避免反复崩溃，宿主已暂停自动启动 {ver_label}；该插件的配置、状态与登录凭据均已完整保留。你可以发起一次手动重试或查看诊断日志。"
        ),
        UiLocale::En => format!(
            "To prevent repeated crashes, automatic startup of {ver_label} is paused. All plugin settings, state, and credentials are preserved. You can trigger a one-shot retry or inspect diagnostics."
        ),
    }
}

l10n!(pub(in crate::ui) plugin_retry_version_btn => ("重试此版本", "Retry This Version"););
l10n_fmt!(plugin_retry_started_toast(name: &str) => ("已发起「{name}」的单次重试", "Triggered one-shot retry for \"{name}\""));

l10n! {
    pub(in crate::ui), {
        plugin_auto_paused_title => ("本会话已暂停自动触发", "Auto-Triggers Paused for This Session");
        plugin_auto_paused_desc => ("该插件在运行中发生过异常，本次会话已暂停自动规则与后台触发；手动点击、命令及数据源浏览仍可正常使用。", "This plugin encountered a runtime fault, so automatic rules and background triggers are paused for this session. Manual commands, controls, and browsing remain available.");
        plugin_workbench_kind_label => ("自定义工作台", "Custom Workbench");
        plugin_workbench_active_badge => ("当前工作台", "Active Workbench");
        plugin_workbench_switch_btn => ("切换到工作台", "Switch to Workbench");
        plugin_workbench_exit_btn => ("退出当前工作台", "Exit Active Workbench");
    }
}

pub(in crate::ui) fn plugin_workbench_desc(
    loc: UiLocale,
    active: bool,
    aux_count: usize,
    enabled: bool,
) -> String {
    if active {
        return loc
            .pick(
                "当前窗口正在使用此工作台（仅作用于当前窗口，随时可退出）",
                "Active in this window (window-local; exit anytime without affecting other windows)",
            )
            .to_owned();
    }
    if !enabled {
        return loc
            .pick(
                "提供独立声明式工作台界面，启用插件后可在当前窗口切换",
                "Provides a declarative custom workbench; enable the plugin to switch into it in this window",
            )
            .to_owned();
    }
    match (loc, aux_count) {
        (UiLocale::ZhHans, 0) => {
            "可在当前窗口切换为此插件的声明式工作台，不影响其他窗口".to_owned()
        }
        (UiLocale::ZhHans, n) => {
            format!("可在当前窗口切换为此声明式工作台（含 {n} 个可选辅助窗）")
        }
        (UiLocale::En, 0) => {
            "Switch this window into this declarative workbench without affecting other windows"
                .to_owned()
        }
        (UiLocale::En, n) => {
            format!("Switch this window into this declarative workbench ({n} auxiliary window(s))")
        }
    }
}

l10n! {
    pub(in crate::ui), {
        workbench_consent_confirm_btn => ("切换到此工作台", "Enter Workbench");
        workbench_consent_cancel_btn => ("保持默认界面", "Keep Default UI");

        // ── Safe Mode plugin management ───────────────────────────────────────────────
        safe_mode_pill_label => ("安全模式", "Safe Mode");
        safe_mode_manage_plugins_btn => ("管理插件", "Manage Plugins");
        safe_mode_banner_title => ("安全模式已启用", "Safe Mode Active");
        safe_mode_banner_desc => ("本次会话已跳过全部插件（包括官方内置插件）、插件主题、插件预设、自定义工作台与后台插件更新，零 Wasm 代码执行。你可以在下方安全禁用或卸载问题插件，然后正常重新启动。", "All plugins (including bundled official plugins), plugin themes, presets, custom workbenches, and plugin auto-updates are skipped in this session with zero Wasm execution. Disable or uninstall problematic plugins below, then relaunch normally.");
    }
}

pub(in crate::ui) const fn safe_mode_reason_badge(
    loc: UiLocale,
    reason: SafeModeReason,
) -> &'static str {
    match reason {
        SafeModeReason::CliFlag => loc.pick("参数 --safe-mode", "--safe-mode flag"),
        SafeModeReason::ShiftKey => loc.pick("启动时按住 Shift", "Shift held at launch"),
        SafeModeReason::CrashLoopPrompt => loc.pick("启动崩溃保护", "Crash-loop guard"),
    }
}

l10n! {
    pub(in crate::ui), {
        safe_mode_relaunch_normal_btn => ("正常重新启动", "Relaunch Normally");
        safe_mode_inventory_heading => ("已安装插件清单（只读核查）", "Installed Plugins (Read-Only)");
        safe_mode_inventory_empty => ("插件目录中没有已安装的第三方插件记录。官方内置插件在本次安全模式会话中也已全部跳过。", "No installed third-party plugin records found in the plugins folder. Bundled official plugins are also skipped during Safe Mode.");
        safe_mode_corrupt_title => ("插件目录读取异常（已 Fail-Closed 保留原件）", "Plugin Directory Error (Fail-Closed Protection)");
        safe_mode_corrupt_desc => ("部分或全部插件安装记录无法安全解析。Iris 已保留磁盘原件且不做任何自动覆写，请检查插件目录后再正常启动。", "Some or all plugin records could not be safely read. Iris preserved the files on disk without overwriting them; inspect the plugins folder before relaunching normally.");
        safe_mode_skipped_badge => ("本次安全模式跳过", "Skipped in Safe Mode");
        safe_mode_disabled_next_badge => ("下次启动已禁用", "Disabled Next Launch");
        safe_mode_disable_btn => ("禁用", "Disable");
        safe_mode_already_disabled_btn => ("已禁用", "Disabled");
        safe_mode_uninstall_btn => ("卸载", "Uninstall");
        safe_mode_uninstall_confirm_btn => ("再次点击确认卸载", "Click Again to Uninstall");
        safe_mode_pending_first_use_badge => ("待首次验证", "Pending First Use");
        safe_mode_official_readonly_note => ("内置官方插件不可卸载，可设为下次启动禁用", "Bundled official plugin cannot be uninstalled; disable for next launch instead");
    }
}

l10n_fmt! {
    safe_mode_inventory_summary(total: usize, disabled_next: usize) => (
        "{total} 个已记录插件 · {disabled_next} 个已设为下次启动禁用",
        "{total} recorded plugin(s) · {disabled_next} disabled for next launch"
    ),
    safe_mode_record_corrupt_badge(detail: &str) => ("记录损坏 · {detail}", "Corrupt Record · {detail}"),
    safe_mode_disabled_toast(name: &str) => ("已将「{name}」设为下次启动禁用", "Marked \"{name}\" as disabled for next launch"),
    safe_mode_uninstalled_toast(name: &str) => ("已在安全模式下卸载「{name}」（已保留数据）", "Uninstalled \"{name}\" in Safe Mode (data preserved)"),
}

// ── Subtitle transfer consent ─────────────────────────────────────────────────

l10n! {
    pub(in crate::ui), {
        subtitle_transfer_consent_title => ("Iris · 确认字幕翻译传输", "Iris · Confirm Subtitle Translation Transfer");
        subtitle_transfer_confirm_btn => ("仅本次允许", "Allow Once");
        subtitle_transfer_cancel_btn => ("取消", "Cancel");
        plugin_failed_badge => ("异常", "Error");
        plugin_update_badge => ("有更新", "Update");
        plugin_theme_active_badge => ("当前主题", "Active Theme");
        plugin_back_btn => ("← 已安装插件", "← Installed Plugins");
    }
}

l10n_fmt!(plugin_author_label(author: &str) => ("作者 {author}", "by {author}"));

l10n! {
    pub(in crate::ui), {
        plugin_view_diag_btn => ("查看诊断", "View Diagnostics");
        plugin_contrib_title => ("提供的功能", "Contributions");
        plugin_contrib_theme_title => ("界面主题", "UI Theme");
        plugin_theme_active_desc => ("正在使用此插件提供的主题", "This plugin's theme is in use");
        plugin_theme_available_desc => ("已授权，可在「外观」中切换使用", "Granted — switch to it in Appearance");
        plugin_theme_disabled_desc => ("启用插件后可在「外观」中使用", "Enable the plugin to use its theme");
        plugin_theme_denied_desc => ("安装时未授予主题权限，主题不会生效", "Theme permission was not granted, so the theme stays off");
        plugin_open_appearance_btn => ("前往外观切换 →", "Appearance →");
        plugin_contrib_sources_title => ("媒体数据源", "Media Sources");
    }
}

pub(in crate::ui) fn plugin_sources_desc(
    loc: UiLocale,
    live_count: usize,
    summary_count: usize,
) -> String {
    match (loc, live_count, summary_count) {
        (UiLocale::ZhHans, 0, 0) => "可在侧栏「浏览」中添加并浏览".to_owned(),
        (UiLocale::ZhHans, 0, s) => {
            format!("已缓存 {s} 个源入口摘要（未运行时亦可展示），点击时按需唤醒")
        }
        (UiLocale::ZhHans, n, _) => format!("已添加 {n} 个数据源，可在侧栏「浏览」中浏览"),
        (UiLocale::En, 0, 0) => "Add and browse sources from the Browse sidebar".to_owned(),
        (UiLocale::En, 0, s) => {
            format!("{s} cached source summary entry(ies) available while dormant; wakes on demand")
        }
        (UiLocale::En, n, _) => format!("{n} source(s) added; browse them in the Browse sidebar"),
    }
}

l10n_fmt! {
    plugin_sources_summary_more(remaining: usize) => ("+{remaining} 项", "+{remaining} more"),
    plugin_commands_desc(count: usize) => (
        "提供 {count} 个命令，可在「快捷键」中绑定按键",
        "{count} command(s); bind keys to them in Shortcuts"
    ),
    plugin_gh_review_btn(version: &str) => ("审核新权限 v{version}", "Review Permissions v{version}"),
    plugin_gh_pending_idle_badge(version: &str) => ("v{version} 播完生效", "v{version} After Playback"),
}

l10n_copy! {
    developer_mode_copy => (
        "开发者模式", "Developer Mode";
        "给插件作者用：从本地开发目录载入插件，改完一键热重载。载入仍会弹出权限审核，权限变多时重新审核。只载入你自己写或信任的代码。",
        "For plugin authors: load a plugin from a local dev folder and hot-reload it after edits. Loading still opens a permission review, and a reload that asks for more permissions is reviewed again. Only load code you wrote or trust."
    ),
}

l10n! {
    pub(in crate::ui), {
        plugin_open_sources_btn => ("浏览侧栏管理 →", "Browse Sidebar →");
        plugin_contrib_commands_title => ("命令", "Commands");
        plugin_open_shortcuts_btn => ("前往快捷键 →", "Shortcuts →");
        plugin_perms_title => ("已授予权限", "Granted Permissions");
        plugin_no_perms => ("未授予任何权限", "No permissions granted");
        plugin_updates_title => ("来源与更新", "Source & Updates");
        plugin_remove_title => ("删除插件", "Remove Plugin");
        plugin_remove_hint => ("从 Iris 中移除此插件；确认时可选择保留登录凭据与偏好设置。", "Removes the plugin from Iris; you can keep its credentials and preferences when confirming.");
        component_start => ("在本窗口持续使用", "Keep running in this window");
        component_stop => ("结束本窗口持续使用", "Stop continuous use");
        plugin_start_btn => ("在此窗口启动", "Start in this window");
        plugin_settings_btn => ("插件设置", "Settings");
        plugin_remove_btn => ("删除", "Remove");
        plugin_official_note => ("官方插件随 Iris 内置，可以停用，但不能删除。", "Official plugins ship with Iris; they can be disabled but not removed.");
        dev_plugin_dir_btn => ("开发目录", "Dev Folder");
        dev_plugin_dir_prompt => ("选择插件开发目录", "Choose Plugin Dev Folder");
        dev_plugin_reload_btn => ("热重载", "Hot Reload");
        // ── Plugin GitHub provenance row ──────────────────────────────────────────────
        plugin_gh_unpin_btn => ("解除版本锁定", "Unpin Version");
    }
}

pub(in crate::ui) const fn plugin_gh_auto_update_btn(loc: UiLocale, enabled: bool) -> &'static str {
    if enabled {
        loc.pick("自动更新：开", "Auto-Update: On")
    } else {
        loc.pick("自动更新：关", "Auto-Update: Off")
    }
}

pub(in crate::ui) fn plugin_gh_release_label(tag: &str) -> String {
    format!("Release {tag}")
}

// ── Plugin Diagnostics drawer ─────────────────────────────────────────────────

pub(in crate::ui) const fn diagnostic_source_label(
    loc: UiLocale,
    source: DiagnosticSource,
) -> &'static str {
    match source {
        DiagnosticSource::GuestLog => loc.pick("插件日志", "Plugin Log"),
        DiagnosticSource::HostError => loc.pick("宿主错误", "Host Error"),
        DiagnosticSource::QuotaDenied => loc.pick("配额受限", "Quota Denied"),
        DiagnosticSource::Lifecycle => loc.pick("生命周期", "Lifecycle"),
    }
}

l10n_fmt!(diag_instance_badge(short: &str) => ("实例 {short}", "Instance {short}"));

l10n! {
    pub(in crate::ui), {
        diag_title => ("运行诊断", "Runtime Diagnostics");
        diag_refresh_btn => ("刷新", "Refresh");
        diag_copy_btn => ("复制诊断", "Copy Report");
        diag_clear_btn => ("清空日志", "Clear Logs");
    }
}

pub(in crate::ui) fn diag_last_error_title(
    loc: UiLocale,
    code_label: Option<&str>,
    source_label: &str,
) -> String {
    match (loc, code_label) {
        (UiLocale::ZhHans, Some(c)) => format!("最近异常 · {c}（{source_label}）"),
        (UiLocale::En, Some(c)) => format!("Last Error · {c} ({source_label})"),
        (UiLocale::ZhHans, None) => format!("最近异常 · {source_label}"),
        (UiLocale::En, None) => format!("Last Error · {source_label}"),
    }
}

l10n! {
    pub(in crate::ui), {
        diag_quotas_heading => ("实时配额占用（Ledger）", "Live Quota Usage (Ledger)");
        diag_lifecycle_heading => ("宿主生命周期统计", "Host Lifecycle Telemetry");
    }
}

pub(in crate::ui) const fn diag_lifecycle_safe_mode_badge(
    loc: UiLocale,
    active: bool,
) -> &'static str {
    if active {
        loc.pick("安全模式：开", "Safe Mode: On")
    } else {
        loc.pick("安全模式：关", "Safe Mode: Off")
    }
}

l10n! {
    pub(in crate::ui), {
        diag_metric_discovered => ("已发现插件", "Discovered");
        diag_metric_manifest_reads => ("清单读取", "Manifest Reads");
        diag_metric_wasm_compiles => ("Wasm 编译", "Wasm Compiles");
        diag_metric_cache_hits => ("模块缓存命中", "Cache Hits");
        diag_metric_instantiations => ("Wasm 实例化", "Instantiations");
        diag_metric_guest_calls => ("Guest 入口调用", "Guest Calls");
        diag_metric_active_instances => ("活跃实例", "Active Instances");
        diag_metric_standby_instances => ("待机实例", "Standby Instances");
    }
}

l10n_fmt! {
    diag_recent_logs_heading(count: usize, max: usize) => (
        "最近日志（{count}/{max}，最新在前）",
        "Recent Logs ({count}/{max}, newest first)"
    ),
    diag_dropped_badge(dropped: u64) => ("限流丢弃 {dropped} 条", "{dropped} rate-limited"),
}

l10n!(pub(in crate::ui) diag_empty_logs => ("暂无该插件日志或错误记录", "No logs or errors recorded for this plugin"););

// ── Shortcuts tab ─────────────────────────────────────────────────────────────

pub(in crate::ui) const fn shortcut_scope_label(
    loc: UiLocale,
    mask: u8,
    is_viewport: bool,
) -> &'static str {
    use keymap::{SCOPE_AUDIO, SCOPE_DOCUMENT, SCOPE_IMAGE, SCOPE_VIDEO};
    const AV: u8 = SCOPE_VIDEO | SCOPE_AUDIO;
    const AV_DOCUMENT: u8 = AV | SCOPE_DOCUMENT;
    const VISUAL: u8 = SCOPE_VIDEO | SCOPE_IMAGE;
    match mask {
        VISUAL => loc.pick("视频/看图", "Video/Photo"),
        AV => loc.pick("视频/音频", "Video/Audio"),
        AV_DOCUMENT => loc.pick("视频/音频/文档", "Video/Audio/Document"),
        SCOPE_VIDEO => loc.pick("视频", "Video"),
        SCOPE_IMAGE => loc.pick("看图", "Photo"),
        _ if is_viewport => loc.pick("视口", "Viewport"),
        _ => loc.pick("全局", "Global"),
    }
}

fn affected_scope(loc: UiLocale, mask: u8) -> String {
    if mask == keymap::SCOPE_ALL {
        return loc.pick("全部范围", "all contexts").into();
    }
    [
        (keymap::SCOPE_VIDEO, loc.pick("视频", "video")),
        (keymap::SCOPE_AUDIO, loc.pick("音频", "audio")),
        (keymap::SCOPE_IMAGE, loc.pick("图片", "photos")),
        (keymap::SCOPE_DOCUMENT, loc.pick("文档", "documents")),
        (keymap::SCOPE_IDLE, loc.pick("空窗口", "empty windows")),
    ]
    .into_iter()
    .filter_map(|(bit, label)| (mask & bit != 0).then_some(label))
    .collect::<Vec<_>>()
    .join(loc.pick("、", ", "))
}

pub(in crate::ui) fn shortcut_impact(
    loc: UiLocale,
    item: &AffectedBinding,
    name: &str,
    is_macos: bool,
) -> String {
    let slot = match item.source {
        BindingSource::Fixed => return name.into(),
        BindingSource::Primary => loc.pick("自定义主键", "custom primary"),
        BindingSource::Extra => loc.pick("附加键", "extra key"),
        BindingSource::Scheme => loc.pick("方案默认键", "scheme default"),
    };
    let mut parts = vec![name.to_owned()];
    if item.removed {
        parts.push(match loc {
            UiLocale::ZhHans => format!("移除整个{slot}"),
            UiLocale::En => format!("Remove {slot} entirely"),
        });
    } else {
        parts.push(slot.to_owned());
    }
    if item.lost_scope != 0 {
        let scope = affected_scope(loc, item.lost_scope);
        parts.push(match loc {
            UiLocale::ZhHans => format!("{scope}中失效"),
            UiLocale::En => format!("Reassigned in {scope}"),
        });
    }
    if item.retained_scope != 0 {
        let scope = affected_scope(loc, item.retained_scope);
        parts.push(match loc {
            UiLocale::ZhHans => format!("{scope}中保留"),
            UiLocale::En => format!("Kept in {scope}"),
        });
    }
    if !item.other_keys.is_empty() {
        let keys = item
            .other_keys
            .iter()
            .map(|key| keymap::format_keystroke_display(key, is_macos))
            .collect::<Vec<_>>()
            .join(loc.pick("、", ", "));
        parts.push(match loc {
            UiLocale::ZhHans => format!("另保留 {keys}"),
            UiLocale::En => format!("Also keeps {keys}"),
        });
    }
    parts.join(" · ")
}

l10n_fmt! {
    shortcut_conflict_msg(display: &str, target: &str, count: usize) => (
        "将 {display} 绑定给「{target}」会影响以下 {count} 项",
        "Assigning {display} to “{target}” changes {count} binding(s)"
    ),
    shortcut_reserved_msg(display: &str) => (
        "{display} 是固定快捷键，请选择其他按键",
        "{display} is reserved. Choose another key."
    ),
    shortcut_bound_toast(display: &str) => ("已绑定快捷键 · {display}", "Shortcut bound · {display}"),
    keymap_imported_toast(count: usize) => (
        "已导入快捷键方案（{count} 项自定义覆盖）",
        "Imported keymap ({count} custom override(s))"
    ),
    keymap_scheme_switched_toast(name: &str) => ("已切换快捷键方案 · {name}", "Keymap scheme · {name}"),
    recording_banner_text(label: &str) => (
        "正在录制「{label}」：请直接按下目标按键或组合键，按 Esc 取消",
        "Recording \"{label}\": press a key or combo, or Esc to cancel"
    ),
    recording_add_banner_text(label: &str) => (
        "正在为「{label}」添加按键：请直接按下目标按键或组合键，按 Esc 取消",
        "Adding binding for \"{label}\": press a key or combo, or Esc to cancel"
    ),
    overrode_shortcut_toast(display: &str) => ("已覆盖并绑定 · {display}", "Overrode & bound · {display}"),
}

l10n! {
    pub(in crate::ui), {
        reset_all_shortcuts_btn => ("全部恢复默认", "Reset All");
        shortcut_save_failed => ("快捷键未保存，请检查 keymap.json 的大小和写入权限", "Shortcuts were not saved. Check the size and permissions of keymap.json.");
        shortcuts_already_default => ("快捷键已是默认设置", "Shortcuts already use their defaults");
        reset_all_shortcuts_toast => ("已将全部快捷键恢复为当前方案默认值", "Reset all shortcuts to scheme defaults");
        shortcuts_heading => ("快捷键方案与自定义录制", "Keymap Schemes & Custom Recording");
        keymap_exported_toast => ("已复制快捷键方案 JSON 到剪贴板", "Copied keymap JSON to clipboard");
        unbind_btn => ("解绑", "Unbind");
        reset_btn => ("重置", "Reset");
        add_shortcut_binding_tip => ("添加按键绑定", "Add key binding");
        remove_shortcut_binding_tip => ("移除该按键绑定", "Remove this key binding");
        unbound_shortcut_toast => ("已解绑该快捷键", "Unbound shortcut");
        override_conflict_btn => ("确认改键", "Confirm reassignment");
        shortcut_conflicts_changed => ("按键用途已变化，请重新确认", "The affected bindings have changed. Review them again.");
        shortcut_inactive_target => ("已保存，当前不可用", "Saved, currently unavailable");
        fixed_shortcuts_heading => ("固定快捷键（修改下方按键后仍可用）", "Fixed shortcuts remain available after editing other bindings");
        fixed_shortcut_exit => ("返回或退出全屏", "Go back or exit fullscreen");
        fixed_shortcut_appearance => ("恢复默认外观", "Reset appearance");
        locate_conflict_btn => ("定位冲突项", "Locate Conflict");
        dismiss_btn => ("知道了", "Dismiss");
    }
}

pub(in crate::ui) const fn shortcut_filter_placeholder(
    loc: UiLocale,
    is_macos: bool,
) -> &'static str {
    if is_macos {
        loc.pick(
            "搜索动作名称、英文 ID、拼音首字母或按键（如 sub / loop / ⌘P）…",
            "Filter by action name, ID, or key (e.g. sub / loop / ⌘P)…",
        )
    } else {
        loc.pick(
            "搜索动作名称、英文 ID、拼音首字母或按键（如 sub / loop / Ctrl+P）…",
            "Filter by action name, ID, or key (e.g. sub / loop / Ctrl+P)…",
        )
    }
}

l10n!(pub(in crate::ui) shortcut_filter_all => ("全部", "All"););

pub(in crate::ui) fn shortcut_filter_modified(loc: UiLocale, count: usize) -> String {
    if count == 0 {
        loc.pick("已修改", "Modified").to_owned()
    } else {
        match loc {
            UiLocale::ZhHans => format!("已修改 ({count})"),
            UiLocale::En => format!("Modified ({count})"),
        }
    }
}

l10n! {
    pub(in crate::ui), {
        shortcut_no_matches => ("没有匹配的快捷键项", "No matching shortcuts");
        plugin_shortcuts_section => ("启用插件命令快捷键", "Enabled Plugin Command Shortcuts");
        plugin_badge => ("插件", "Plugin");
        press_combo_placeholder => ("按下组合键…", "Press keys…");
        unbound_label => ("未绑定", "Unbound");

        // ── Plugin capability audit & community directory ─────────────────────────────
        capability_audit_hint => ("按高敏感能力分组汇总已安装插件获得的权限，点击插件可查看详情。", "Installed plugins grouped by granted high-signal capabilities. Click a plugin to open its details.");
    }
}

pub(in crate::ui) const fn audit_group_label(
    loc: UiLocale,
    group: AuditCapabilityGroup,
) -> &'static str {
    match group {
        AuditCapabilityGroup::Network => loc.pick("网络访问", "Network"),
        AuditCapabilityGroup::PlaybackControl => loc.pick("播放控制", "Playback Control"),
        AuditCapabilityGroup::AnnotationsWrite => loc.pick("标注写入", "Annotations"),
        AuditCapabilityGroup::UiTheme => loc.pick("外观与主题", "Theme & Style"),
        AuditCapabilityGroup::MediaSource => loc.pick("媒体数据源", "Media Source"),
    }
}

l10n! {
    pub(in crate::ui), {
        audit_none_label => ("无", "None");
        audit_extended_heading => ("工作台与字幕扩展能力", "Workbench & Subtitle Capabilities");
        audit_read_chapters_label => ("读取章节列表", "Read Chapters");
        audit_subtitle_translate_label => ("受限字幕翻译", "Scoped Subtitle Translation");
        expand_btn => ("展开", "Expand");
        collapse_btn => ("收起", "Collapse");
        plugin_directory_title => ("社区目录", "Community Directory");
        plugin_directory_hint => ("经审核收录的插件与主题，作者各自维护仓库；安装前同样校验 SHA-256 并弹出权限审核。想收录自己的插件，到 iris-plugins/.github 提 PR", "Reviewed plugins and themes, each maintained in its author's own repository; installs still verify SHA-256 and ask for permission review. To list yours, open a PR on iris-plugins/.github");
    }
}

pub(in crate::ui) const fn plugin_dir_refresh_btn(loc: UiLocale, loading: bool) -> &'static str {
    if loading {
        loc.pick("刷新中…", "Refreshing…")
    } else {
        loc.pick("刷新目录", "Refresh")
    }
}

l10n!(pub(in crate::ui) plugin_dir_all_filter => ("全部", "All"););

pub(in crate::ui) const fn plugin_dir_kind_label(
    loc: UiLocale,
    kind: RegistryKind,
) -> &'static str {
    match kind {
        RegistryKind::Theme => loc.pick("主题皮肤", "Theme"),
        RegistryKind::Source => loc.pick("数据源", "Source"),
        RegistryKind::Tool => loc.pick("工具", "Tool"),
    }
}

l10n! {
    pub(in crate::ui), {
        plugin_dir_search_placeholder => ("搜索插件名称、标签、作者或 ID", "Search by name, tag, author, or ID");
        plugin_dir_loading_hint => ("正在从 GitHub CDN 拉取并校验社区目录…", "Fetching and validating community directory from GitHub CDN…");
        plugin_dir_not_loaded_hint => ("点击「刷新目录」加载社区主题包与插件清单", "Click Refresh to load the community theme & plugin index");
        plugin_dir_no_matches_hint => ("没有匹配的目录条目", "No matching directory entries");
        /// Installed directory entries link to the plugin's detail page.
        plugin_dir_installed_btn => ("已安装 ›", "Installed ›");
        plugin_dir_install_btn => ("安装", "Install");
        plugin_dir_switch_source_btn => ("切换至目录版", "Switch to Listed");
    }
}

pub(in crate::ui) fn plugin_dir_api_incompat_badge(
    loc: UiLocale,
    compat: &iris_api::ApiCompatibility,
) -> Option<String> {
    use iris_api::ApiCompatibility;
    match compat {
        ApiCompatibility::Compatible => None,
        ApiCompatibility::HostTooOld { plugin, .. } => Some(match loc {
            UiLocale::ZhHans => format!("需要更新 Iris (接口 v{plugin})"),
            UiLocale::En => format!("Update Iris (API v{plugin})"),
        }),
        ApiCompatibility::PluginTooOld { plugin, .. } => Some(match loc {
            UiLocale::ZhHans => format!("插件待适配 (接口 v{plugin})"),
            UiLocale::En => format!("Plugin needs update (API v{plugin})"),
        }),
        ApiCompatibility::MissingApiVersion => Some(
            loc.pick(
                "插件待适配 (接口 未声明)",
                "Plugin needs update (API missing)",
            )
            .to_owned(),
        ),
        ApiCompatibility::InvalidApiVersion { raw } => Some(match loc {
            UiLocale::ZhHans => format!("插件待适配 (接口 {raw})"),
            UiLocale::En => format!("Plugin needs update (API {raw})"),
        }),
    }
}

l10n! {
    pub(in crate::ui), {
        plugin_api_incompat_badge => ("接口不兼容", "API Incompatible");
        plugin_dir_fetching_btn => ("拉取中…", "Fetching…");
    }
}

l10n_fmt! {
    plugin_dir_requires_version(min_ver: &str) => ("需要 v{min_ver}+", "Requires v{min_ver}+"),
    plugin_dir_updated_label(date: &str) => ("更新于 {date}", "Updated {date}"),
}

pub(in crate::ui) fn audit_plugin_pill_label(loc: UiLocale, name: &str, enabled: bool) -> String {
    if enabled {
        name.to_owned()
    } else {
        match loc {
            UiLocale::ZhHans => format!("{name}（已停用）"),
            UiLocale::En => format!("{name} (Disabled)"),
        }
    }
}

l10n!(pub(in crate::ui) media_trigger_label => ("本窗口打开以下媒体时自动唤醒", "Wake on media open in this window"););

pub(in crate::ui) const fn media_trigger_choices(
    loc: UiLocale,
) -> [(Option<iris_api::MediaKind>, &'static str); 4] {
    use iris_api::MediaKind;
    [
        (None, loc.pick("关闭", "Off")),
        (Some(MediaKind::Video), loc.pick("视频", "Video")),
        (Some(MediaKind::Audio), loc.pick("音频", "Audio")),
        (Some(MediaKind::Photo), loc.pick("照片", "Photo")),
    ]
}

pub(in crate::ui) fn plugin_dependency_label(
    loc: UiLocale,
    dep: &iris_api::v2::PluginDependency,
) -> String {
    let feature = dep.display_feature(loc == UiLocale::En);
    let source = dep
        .github_spec
        .as_deref()
        .unwrap_or(loc.pick("内置", "Built in"));
    let optional = loc.pick("可选", "Optional");
    format!(
        "{optional} · {feature} · {} ≥ {} · {source}",
        dep.id, dep.min_version
    )
}

pub(in crate::ui) fn plugin_dependency_status(
    loc: UiLocale,
    state: iris_app::DependencyStatus,
) -> &'static str {
    use iris_app::DependencyStatus::*;
    match state {
        Missing => loc.pick("未安装", "Not installed"),
        DifferentSource => loc.pick(
            "来源不符，请核对仓库",
            "Source mismatch. Check the repository",
        ),
        InvalidPackage => loc.pick(
            "包损坏或接口不兼容，请更新插件或 Iris",
            "Damaged or incompatible. Update the plugin or Iris",
        ),
        Outdated { pinned: true } => {
            loc.pick("版本过低，请先解锁再更新", "Too old. Unpin before updating")
        }
        Outdated { pinned: false } => loc.pick("版本过低，请更新", "Too old. Update the plugin"),
        Disabled => loc.pick("已停用，可在详情页启用", "Disabled. Enable in details"),
        Suspended => loc.pick("已暂停，可在详情页重试", "Paused. Retry in details"),
        UnsupportedContract => loc.pick(
            "不支持所需约定，请等待作者更新",
            "Unsupported contract. Await an author update",
        ),
        Available => loc.pick("可用", "Available"),
    }
}

l10n_fmt! {
    plugin_feature_impact(name: &str, feature: &str) => (
        "停用或卸载后，{name} 的「{feature}」将不可用。",
        "Disabling or removing this plugin will turn off “{feature}” in {name}."
    ),
}
