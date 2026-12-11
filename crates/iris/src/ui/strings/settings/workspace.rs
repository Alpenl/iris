//! Centralized bilingual (`zh-Hans` / `en`) copy for Settings -> Plugins
//! (installed list, plugin detail, GitHub updates, diagnostics, directory, audit) and Shortcuts.

use iris_app::{AuditCapabilityGroup, DiagnosticSource, RegistryKind};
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

pub(in crate::ui) const fn plugins_empty_title(loc: UiLocale) -> &'static str {
    loc.pick("还没有安装插件", "No plugins installed yet")
}

pub(in crate::ui) const fn plugins_empty_hint(loc: UiLocale) -> &'static str {
    loc.pick(
        "在「发现」中浏览社区主题与数据源插件，或从 GitHub 仓库安装。",
        "Browse community themes and source plugins in Discover, or install from a GitHub repository.",
    )
}

pub(in crate::ui) const fn browse_directory_btn(loc: UiLocale) -> &'static str {
    loc.pick("浏览社区目录 →", "Browse Directory →")
}

pub(in crate::ui) const fn plugins_dir_label(loc: UiLocale) -> &'static str {
    loc.pick("插件目录", "Plugins Folder")
}

pub(in crate::ui) const fn manual_install_title(loc: UiLocale) -> &'static str {
    loc.pick("手动安装", "Manual Install")
}

pub(in crate::ui) const fn manual_install_hint(loc: UiLocale) -> &'static str {
    loc.pick(
        "从 GitHub 仓库或本地 .irisplugin 安装包安装，安装前都会弹出权限审核。",
        "Install from a GitHub repository or a local .irisplugin package; every install opens a permission review first.",
    )
}

pub(in crate::ui) const fn install_github_btn(loc: UiLocale, installing: bool) -> &'static str {
    if installing {
        loc.pick("正在拉取…", "Fetching…")
    } else {
        loc.pick("GitHub 仓库…", "GitHub Repository…")
    }
}

pub(in crate::ui) const fn install_local_pkg_btn(loc: UiLocale) -> &'static str {
    loc.pick("本地安装包…", "Local Package…")
}

pub(in crate::ui) const fn check_updates_btn(loc: UiLocale, checking: bool) -> &'static str {
    if checking {
        loc.pick("检查中…", "Checking…")
    } else {
        loc.pick("检查更新", "Check Updates")
    }
}

pub(in crate::ui) const fn rescan_plugins_btn(loc: UiLocale) -> &'static str {
    loc.pick("重新扫描", "Rescan")
}

/// Runtime flavour shown in the plugin detail header.
pub(in crate::ui) const fn plugin_runtime_tag(
    loc: UiLocale,
    declarative_theme: bool,
) -> &'static str {
    if declarative_theme {
        loc.pick("声明式主题", "Declarative Theme")
    } else {
        loc.pick("Wasm 沙箱", "Wasm Sandbox")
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

pub(in crate::ui) const fn plugin_status_dormant(loc: UiLocale) -> &'static str {
    loc.pick("等待窗口", "Idle")
}

pub(in crate::ui) const fn plugin_status_loading(loc: UiLocale) -> &'static str {
    loc.pick("加载中", "Loading")
}

pub(in crate::ui) const fn plugin_status_ready(loc: UiLocale) -> &'static str {
    loc.pick("运行中", "Running")
}

pub(in crate::ui) const fn plugin_status_stopping(loc: UiLocale) -> &'static str {
    loc.pick("正在停止", "Stopping")
}

pub(in crate::ui) const fn plugin_status_disabled(loc: UiLocale) -> &'static str {
    loc.pick("已禁用", "Disabled")
}

pub(in crate::ui) fn plugin_status_failed(loc: UiLocale, detail: &str) -> String {
    match loc {
        UiLocale::ZhHans => format!("异常：{detail}"),
        UiLocale::En => format!("Error: {detail}"),
    }
}

pub(in crate::ui) const fn plugin_failed_badge(loc: UiLocale) -> &'static str {
    loc.pick("异常", "Error")
}

pub(in crate::ui) const fn plugin_update_badge(loc: UiLocale) -> &'static str {
    loc.pick("有更新", "Update")
}

pub(in crate::ui) const fn plugin_theme_active_badge(loc: UiLocale) -> &'static str {
    loc.pick("当前主题", "Active Theme")
}

pub(in crate::ui) const fn plugin_back_btn(loc: UiLocale) -> &'static str {
    loc.pick("← 已安装插件", "← Installed Plugins")
}

pub(in crate::ui) fn plugin_author_label(loc: UiLocale, author: &str) -> String {
    match loc {
        UiLocale::ZhHans => format!("作者 {author}"),
        UiLocale::En => format!("by {author}"),
    }
}

pub(in crate::ui) const fn plugin_view_diag_btn(loc: UiLocale) -> &'static str {
    loc.pick("查看诊断", "View Diagnostics")
}

pub(in crate::ui) const fn plugin_contrib_title(loc: UiLocale) -> &'static str {
    loc.pick("提供的功能", "Contributions")
}

pub(in crate::ui) const fn plugin_contrib_theme_title(loc: UiLocale) -> &'static str {
    loc.pick("界面主题", "UI Theme")
}

pub(in crate::ui) const fn plugin_theme_active_desc(loc: UiLocale) -> &'static str {
    loc.pick("正在使用此插件提供的主题", "This plugin's theme is in use")
}

pub(in crate::ui) const fn plugin_theme_available_desc(loc: UiLocale) -> &'static str {
    loc.pick(
        "已授权，可在「外观」中切换使用",
        "Granted — switch to it in Appearance",
    )
}

pub(in crate::ui) const fn plugin_theme_disabled_desc(loc: UiLocale) -> &'static str {
    loc.pick(
        "启用插件后可在「外观」中使用",
        "Enable the plugin to use its theme",
    )
}

pub(in crate::ui) const fn plugin_theme_denied_desc(loc: UiLocale) -> &'static str {
    loc.pick(
        "安装时未授予主题权限，主题不会生效",
        "Theme permission was not granted, so the theme stays off",
    )
}

pub(in crate::ui) const fn plugin_open_appearance_btn(loc: UiLocale) -> &'static str {
    loc.pick("前往外观切换 →", "Appearance →")
}

pub(in crate::ui) const fn plugin_contrib_sources_title(loc: UiLocale) -> &'static str {
    loc.pick("媒体数据源", "Media Sources")
}

pub(in crate::ui) fn plugin_sources_desc(loc: UiLocale, count: usize) -> String {
    match (loc, count) {
        (UiLocale::ZhHans, 0) => "可在侧栏「媒体库」中添加并浏览".to_owned(),
        (UiLocale::ZhHans, n) => format!("已添加 {n} 个数据源，可在侧栏「媒体库」中浏览"),
        (UiLocale::En, 0) => "Add and browse sources from the Library sidebar".to_owned(),
        (UiLocale::En, n) => format!("{n} source(s) added; browse them in the Library sidebar"),
    }
}

pub(in crate::ui) const fn plugin_open_sources_btn(loc: UiLocale) -> &'static str {
    loc.pick("媒体库侧栏管理 →", "Library Sidebar →")
}

pub(in crate::ui) const fn plugin_contrib_commands_title(loc: UiLocale) -> &'static str {
    loc.pick("命令", "Commands")
}

pub(in crate::ui) fn plugin_commands_desc(loc: UiLocale, count: usize) -> String {
    match loc {
        UiLocale::ZhHans => format!("提供 {count} 个命令，可在「快捷键」中绑定按键"),
        UiLocale::En => format!("{count} command(s); bind keys to them in Shortcuts"),
    }
}

pub(in crate::ui) const fn plugin_open_shortcuts_btn(loc: UiLocale) -> &'static str {
    loc.pick("前往快捷键 →", "Shortcuts →")
}

pub(in crate::ui) const fn plugin_perms_title(loc: UiLocale) -> &'static str {
    loc.pick("已授予权限", "Granted Permissions")
}

pub(in crate::ui) const fn plugin_no_perms(loc: UiLocale) -> &'static str {
    loc.pick("未授予任何权限", "No permissions granted")
}

pub(in crate::ui) const fn plugin_updates_title(loc: UiLocale) -> &'static str {
    loc.pick("来源与更新", "Source & Updates")
}

pub(in crate::ui) const fn plugin_remove_title(loc: UiLocale) -> &'static str {
    loc.pick("删除插件", "Remove Plugin")
}

pub(in crate::ui) const fn plugin_remove_hint(loc: UiLocale) -> &'static str {
    loc.pick(
        "从 Iris 中移除此插件；确认时可选择保留登录凭据与偏好设置。",
        "Removes the plugin from Iris; you can keep its credentials and preferences when confirming.",
    )
}

pub(in crate::ui) const fn plugin_settings_btn(loc: UiLocale) -> &'static str {
    loc.pick("插件设置", "Settings")
}

pub(in crate::ui) const fn plugin_remove_btn(loc: UiLocale) -> &'static str {
    loc.pick("删除…", "Remove…")
}

pub(in crate::ui) const fn plugin_official_note(loc: UiLocale) -> &'static str {
    loc.pick(
        "官方插件随 Iris 内置，可以停用，但不能删除。",
        "Official plugins ship with Iris; they can be disabled but not removed.",
    )
}

pub(in crate::ui) const fn developer_mode_copy(loc: UiLocale) -> (&'static str, &'static str) {
    match loc {
        UiLocale::ZhHans => (
            "开发者模式",
            "给插件作者用：从本地开发目录载入插件，改完一键热重载。载入仍会弹出权限审核，权限变多时重新审核。只载入你自己写或信任的代码。",
        ),
        UiLocale::En => (
            "Developer Mode",
            "For plugin authors: load a plugin from a local dev folder and hot-reload it after edits. Loading still opens a permission review, and a reload that asks for more permissions is reviewed again. Only load code you wrote or trust.",
        ),
    }
}

pub(in crate::ui) const fn dev_plugin_dir_btn(loc: UiLocale) -> &'static str {
    loc.pick("开发目录…", "Dev Folder…")
}

pub(in crate::ui) const fn dev_plugin_dir_prompt(loc: UiLocale) -> &'static str {
    loc.pick("选择插件开发目录", "Choose Plugin Dev Folder")
}

pub(in crate::ui) const fn dev_plugin_reload_btn(loc: UiLocale) -> &'static str {
    loc.pick("热重载", "Hot Reload")
}

// ── Plugin GitHub provenance row ──────────────────────────────────────────────

pub(in crate::ui) fn plugin_gh_review_btn(loc: UiLocale, version: &str) -> String {
    match loc {
        UiLocale::ZhHans => format!("审核新权限 v{version}"),
        UiLocale::En => format!("Review Permissions v{version}"),
    }
}

pub(in crate::ui) fn plugin_gh_pending_idle_badge(loc: UiLocale, version: &str) -> String {
    match loc {
        UiLocale::ZhHans => format!("v{version} 播完生效"),
        UiLocale::En => format!("v{version} After Playback"),
    }
}

pub(in crate::ui) const fn plugin_gh_unpin_btn(loc: UiLocale) -> &'static str {
    loc.pick("解除版本锁定", "Unpin Version")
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

pub(in crate::ui) fn quota_item_label(loc: UiLocale, raw_name: &'static str) -> &'static str {
    if loc.is_zh() {
        return raw_name;
    }
    match raw_name {
        "Wasm 内存" => "Wasm Memory",
        "宿主内存" => "Host Memory",
        "临时磁盘" => "Temp Disk",
        "叠层内存" => "Overlay Memory",
        "控制实例" => "Control Stores",
        "流实例" => "Stream Stores",
        "异步任务" => "Async Tasks",
        "活跃句柄" => "Active Handles",
        "HTTP 连接" => "HTTP Conns",
        "控制 HTTP" => "Control HTTP",
        "WebSocket" => "WebSocket",
        "TCP 连接" => "TCP Conns",
        "流读取" => "Stream Reads",
        "文件校验" => "File Hashes",
        "DNS 解析" => "DNS Lookups",
        "认证回调" => "Auth Callbacks",
        "播放会话" => "Play Sessions",
        "流清单条目" => "Stream Entries",
        "中继线程" => "Relay Workers",
        "弹幕/叠层条数" => "Overlay Cues",
        "外挂轨道" => "Extra Tracks",
        _ => raw_name,
    }
}

pub(in crate::ui) fn diag_instance_badge(loc: UiLocale, short: &str) -> String {
    match loc {
        UiLocale::ZhHans => format!("实例 {short}"),
        UiLocale::En => format!("Instance {short}"),
    }
}

pub(in crate::ui) const fn diag_title(loc: UiLocale) -> &'static str {
    loc.pick("运行诊断", "Runtime Diagnostics")
}

pub(in crate::ui) const fn diag_refresh_btn(loc: UiLocale) -> &'static str {
    loc.pick("刷新", "Refresh")
}

pub(in crate::ui) const fn diag_copy_btn(loc: UiLocale) -> &'static str {
    loc.pick("复制诊断", "Copy Report")
}

pub(in crate::ui) const fn diag_copied_toast(loc: UiLocale) -> &'static str {
    loc.pick(
        "已复制插件诊断报告（已脱敏）",
        "Copied redacted plugin diagnostics report",
    )
}

pub(in crate::ui) const fn diag_clear_btn(loc: UiLocale) -> &'static str {
    loc.pick("清空日志", "Clear Logs")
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

pub(in crate::ui) const fn diag_quotas_heading(loc: UiLocale) -> &'static str {
    loc.pick("实时配额占用（Ledger）", "Live Quota Usage (Ledger)")
}

pub(in crate::ui) fn diag_recent_logs_heading(loc: UiLocale, count: usize, max: usize) -> String {
    match loc {
        UiLocale::ZhHans => format!("最近日志（{count}/{max}，最新在前）"),
        UiLocale::En => format!("Recent Logs ({count}/{max}, newest first)"),
    }
}

pub(in crate::ui) fn diag_dropped_badge(loc: UiLocale, dropped: u64) -> String {
    match loc {
        UiLocale::ZhHans => format!("限流丢弃 {dropped} 条"),
        UiLocale::En => format!("{dropped} rate-limited"),
    }
}

pub(in crate::ui) const fn diag_empty_logs(loc: UiLocale) -> &'static str {
    loc.pick(
        "暂无该插件日志或错误记录",
        "No logs or errors recorded for this plugin",
    )
}

// ── Shortcuts tab ─────────────────────────────────────────────────────────────

pub(in crate::ui) const fn shortcut_scope_label(
    loc: UiLocale,
    has_v: bool,
    has_a: bool,
    has_i: bool,
    is_viewport: bool,
) -> &'static str {
    match (has_v, has_a, has_i) {
        (true, false, true) => loc.pick("视频/看图", "Video/Photo"),
        (true, true, false) => loc.pick("视频/音频", "Video/Audio"),
        (true, false, false) => loc.pick("视频", "Video"),
        (false, false, true) => loc.pick("看图", "Photo"),
        _ if is_viewport => loc.pick("视口", "Viewport"),
        _ => loc.pick("全局", "Global"),
    }
}

pub(in crate::ui) fn shortcut_conflict_msg(loc: UiLocale, display: &str, other: &str) -> String {
    match loc {
        UiLocale::ZhHans => format!("无法绑定 {display}：与「{other}」冲突"),
        UiLocale::En => format!("Cannot bind {display}: conflicts with \"{other}\""),
    }
}

pub(in crate::ui) fn shortcut_bound_toast(loc: UiLocale, display: &str) -> String {
    match loc {
        UiLocale::ZhHans => format!("已绑定快捷键 · {display}"),
        UiLocale::En => format!("Shortcut bound · {display}"),
    }
}

pub(in crate::ui) const fn reset_all_shortcuts_btn(loc: UiLocale) -> &'static str {
    loc.pick("全部恢复默认", "Reset All")
}

pub(in crate::ui) const fn reset_all_shortcuts_toast(loc: UiLocale) -> &'static str {
    loc.pick(
        "已将全部快捷键恢复为当前方案默认值",
        "Reset all shortcuts to scheme defaults",
    )
}

pub(in crate::ui) const fn shortcuts_heading(loc: UiLocale) -> &'static str {
    loc.pick(
        "快捷键方案与自定义录制",
        "Keymap Schemes & Custom Recording",
    )
}

pub(in crate::ui) const fn keymap_exported_toast(loc: UiLocale) -> &'static str {
    loc.pick(
        "已复制快捷键方案 JSON 到剪贴板",
        "Copied keymap JSON to clipboard",
    )
}

pub(in crate::ui) fn keymap_imported_toast(loc: UiLocale, count: usize) -> String {
    match loc {
        UiLocale::ZhHans => format!("已导入快捷键方案（{count} 项自定义覆盖）"),
        UiLocale::En => format!("Imported keymap ({count} custom override(s))"),
    }
}

pub(in crate::ui) fn keymap_scheme_switched_toast(loc: UiLocale, name: &str) -> String {
    match loc {
        UiLocale::ZhHans => format!("已切换快捷键方案 · {name}"),
        UiLocale::En => format!("Keymap scheme · {name}"),
    }
}

pub(in crate::ui) fn recording_banner_text(loc: UiLocale, label: &str) -> String {
    match loc {
        UiLocale::ZhHans => {
            format!("正在录制「{label}」：请直接按下目标按键或组合键，按 Esc 取消")
        }
        UiLocale::En => format!("Recording \"{label}\": press a key or combo, or Esc to cancel"),
    }
}

pub(in crate::ui) const fn unbind_btn(loc: UiLocale) -> &'static str {
    loc.pick("解绑", "Unbind")
}

pub(in crate::ui) const fn reset_btn(loc: UiLocale) -> &'static str {
    loc.pick("重置", "Reset")
}

pub(in crate::ui) const fn unbound_shortcut_toast(loc: UiLocale) -> &'static str {
    loc.pick("已解绑该快捷键", "Unbound shortcut")
}

pub(in crate::ui) const fn override_conflict_btn(loc: UiLocale) -> &'static str {
    loc.pick("覆盖原绑定", "Override Existing")
}

pub(in crate::ui) fn overrode_shortcut_toast(loc: UiLocale, display: &str) -> String {
    match loc {
        UiLocale::ZhHans => format!("已覆盖并绑定 · {display}"),
        UiLocale::En => format!("Overrode & bound · {display}"),
    }
}

pub(in crate::ui) const fn locate_conflict_btn(loc: UiLocale) -> &'static str {
    loc.pick("定位冲突项", "Locate Conflict")
}

pub(in crate::ui) const fn dismiss_btn(loc: UiLocale) -> &'static str {
    loc.pick("知道了", "Dismiss")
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

pub(in crate::ui) const fn shortcut_filter_all(loc: UiLocale) -> &'static str {
    loc.pick("全部", "All")
}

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

pub(in crate::ui) const fn shortcut_no_matches(loc: UiLocale) -> &'static str {
    loc.pick("没有匹配的快捷键项", "No matching shortcuts")
}

pub(in crate::ui) const fn plugin_shortcuts_section(loc: UiLocale) -> &'static str {
    loc.pick("启用插件命令快捷键", "Enabled Plugin Command Shortcuts")
}

pub(in crate::ui) const fn plugin_badge(loc: UiLocale) -> &'static str {
    loc.pick("插件", "Plugin")
}

pub(in crate::ui) const fn press_combo_placeholder(loc: UiLocale) -> &'static str {
    loc.pick("按下组合键…", "Press keys…")
}

pub(in crate::ui) const fn unbound_label(loc: UiLocale) -> &'static str {
    loc.pick("未绑定", "Unbound")
}

// ── Plugin capability audit & community directory ─────────────────────────────

pub(in crate::ui) const fn capability_audit_hint(loc: UiLocale) -> &'static str {
    loc.pick(
        "按高敏感能力分组汇总已安装插件获得的权限，点击插件可查看详情。",
        "Installed plugins grouped by granted high-signal capabilities. Click a plugin to open its details.",
    )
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

pub(in crate::ui) const fn audit_none_label(loc: UiLocale) -> &'static str {
    loc.pick("无", "None")
}

pub(in crate::ui) const fn expand_btn(loc: UiLocale) -> &'static str {
    loc.pick("展开", "Expand")
}

pub(in crate::ui) const fn collapse_btn(loc: UiLocale) -> &'static str {
    loc.pick("收起", "Collapse")
}

pub(in crate::ui) const fn plugin_directory_title(loc: UiLocale) -> &'static str {
    loc.pick("社区目录", "Community Directory")
}

pub(in crate::ui) const fn plugin_directory_hint(loc: UiLocale) -> &'static str {
    loc.pick(
        "经审核收录的插件与主题，作者各自维护仓库；安装前同样校验 SHA-256 并弹出权限审核。想收录自己的插件，到 iris-plugins/.github 提 PR",
        "Reviewed plugins and themes, each maintained in its author's own repository; installs still verify SHA-256 and ask for permission review. To list yours, open a PR on iris-plugins/.github",
    )
}

pub(in crate::ui) const fn plugin_dir_refresh_btn(loc: UiLocale, loading: bool) -> &'static str {
    if loading {
        loc.pick("刷新中…", "Refreshing…")
    } else {
        loc.pick("刷新目录", "Refresh")
    }
}

pub(in crate::ui) const fn plugin_dir_all_filter(loc: UiLocale) -> &'static str {
    loc.pick("全部", "All")
}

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

pub(in crate::ui) const fn plugin_dir_search_placeholder(loc: UiLocale) -> &'static str {
    loc.pick(
        "搜索目录名称、标签、作者或插件 ID…",
        "Filter directory by name, tag, author, or plugin ID…",
    )
}

pub(in crate::ui) const fn plugin_dir_loading_hint(loc: UiLocale) -> &'static str {
    loc.pick(
        "正在从 GitHub CDN 拉取并校验社区目录…",
        "Fetching and validating community directory from GitHub CDN…",
    )
}

pub(in crate::ui) const fn plugin_dir_not_loaded_hint(loc: UiLocale) -> &'static str {
    loc.pick(
        "点击「刷新目录」加载社区主题包与插件清单",
        "Click Refresh to load the community theme & plugin index",
    )
}

pub(in crate::ui) const fn plugin_dir_no_matches_hint(loc: UiLocale) -> &'static str {
    loc.pick("没有匹配的目录条目", "No matching directory entries")
}

/// Installed directory entries link to the plugin's detail page.
pub(in crate::ui) const fn plugin_dir_installed_btn(loc: UiLocale) -> &'static str {
    loc.pick("已安装 ›", "Installed ›")
}

pub(in crate::ui) const fn plugin_dir_install_btn(loc: UiLocale) -> &'static str {
    loc.pick("安装…", "Install…")
}

pub(in crate::ui) const fn plugin_dir_switch_source_btn(loc: UiLocale) -> &'static str {
    loc.pick("切换至目录版…", "Switch to Listed…")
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

pub(in crate::ui) const fn plugin_api_incompat_badge(loc: UiLocale) -> &'static str {
    loc.pick("接口不兼容", "API Incompatible")
}

pub(in crate::ui) const fn plugin_dir_fetching_btn(loc: UiLocale) -> &'static str {
    loc.pick("拉取中…", "Fetching…")
}

pub(in crate::ui) fn plugin_dir_requires_version(loc: UiLocale, min_ver: &str) -> String {
    match loc {
        UiLocale::ZhHans => format!("需要 v{min_ver}+"),
        UiLocale::En => format!("Requires v{min_ver}+"),
    }
}

pub(in crate::ui) fn plugin_dir_updated_label(loc: UiLocale, date: &str) -> String {
    match loc {
        UiLocale::ZhHans => format!("更新于 {date}"),
        UiLocale::En => format!("Updated {date}"),
    }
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
