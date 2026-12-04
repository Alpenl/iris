//! Centralized bilingual (`zh-Hans` / `en`) copy for Settings -> Presets,
//! Plugins (cards, GitHub updates, diagnostics), and Shortcuts.

use iris_app::{AuditCapabilityGroup, DiagnosticSource, RegistryKind};
use iris_core::locale::UiLocale;

/// Bilingual filter tokens for preset & plugin shortcut rows.
pub(in crate::ui) const PRESET_SHORTCUT_KEYWORDS: &str = "preset 预设";
pub(in crate::ui) const PLUGIN_SHORTCUT_KEYWORDS: &str = "plugin 插件";

// ── Presets tab ───────────────────────────────────────────────────────────────

pub(in crate::ui) const fn preset_update_btn(loc: UiLocale) -> &'static str {
    loc.pick("更新", "Update")
}

pub(in crate::ui) const fn preset_kind_badge(loc: UiLocale, builtin: bool) -> &'static str {
    if builtin {
        loc.pick("内置", "Built-in")
    } else {
        loc.pick("自定义", "Custom")
    }
}

pub(in crate::ui) const fn preset_active_badge(loc: UiLocale) -> &'static str {
    loc.pick("当前使用", "Active")
}

pub(in crate::ui) const fn preset_scope_layout(loc: UiLocale) -> &'static str {
    loc.pick("布局", "Layout")
}

pub(in crate::ui) const fn preset_scope_playback(loc: UiLocale) -> &'static str {
    loc.pick("播放策略", "Playback")
}

pub(in crate::ui) const fn preset_scope_plugins(loc: UiLocale) -> &'static str {
    loc.pick("插件组合", "Plugins")
}

pub(in crate::ui) const fn presets_heading(loc: UiLocale) -> (&'static str, &'static str) {
    (
        loc.pick("工作区与场景预设", "Workspace & Scene Presets"),
        loc.pick(
            "稀疏补丁仅修改预设声明字段，切回默认时自动还原个人基线",
            "Sparse patches only change declared fields and restore your personal baseline on Default",
        ),
    )
}

pub(in crate::ui) const fn save_new_preset_btn(loc: UiLocale) -> &'static str {
    loc.pick("+ 保存为新预设…", "+ Save New Preset…")
}

// ── Plugins tab ───────────────────────────────────────────────────────────────

pub(in crate::ui) const fn plugins_header_title(loc: UiLocale) -> &'static str {
    loc.pick(
        "控制面、虚拟数据源与界面主题插件",
        "Control-Plane, Virtual Source & UI Theme Plugins",
    )
}

pub(in crate::ui) const fn install_github_btn(loc: UiLocale, installing: bool) -> &'static str {
    if installing {
        loc.pick("正在拉取…", "Fetching…")
    } else {
        loc.pick("+ GitHub 安装…", "+ Install from GitHub…")
    }
}

pub(in crate::ui) const fn install_local_pkg_btn(loc: UiLocale) -> &'static str {
    loc.pick("本地安装包", "Install Package")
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

pub(in crate::ui) const fn open_plugins_dir_btn(loc: UiLocale) -> &'static str {
    loc.pick("打开插件目录", "Open Plugins Folder")
}

pub(in crate::ui) const fn plugin_source_tag(
    loc: UiLocale,
    is_official: bool,
    declarative_theme: bool,
) -> &'static str {
    if is_official {
        loc.pick("官方 Wasm", "Official Wasm")
    } else if declarative_theme {
        loc.pick("声明式主题", "Declarative Theme")
    } else {
        loc.pick("Wasm 沙箱", "Wasm Sandbox")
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

pub(in crate::ui) const fn plugin_theme_badge(loc: UiLocale) -> &'static str {
    loc.pick("主题皮肤", "Theme")
}

pub(in crate::ui) fn plugin_add_provider_btn(loc: UiLocale, label: &str) -> String {
    match loc {
        UiLocale::ZhHans => format!("+ 添加{label}"),
        UiLocale::En => format!("+ Add {label}"),
    }
}

pub(in crate::ui) const fn plugin_theme_btn(loc: UiLocale, active: bool) -> &'static str {
    if active {
        loc.pick("使用中", "Active")
    } else {
        loc.pick("应用主题", "Apply Theme")
    }
}

pub(in crate::ui) const fn plugin_diag_btn(loc: UiLocale, open: bool) -> &'static str {
    if open {
        loc.pick("收起诊断", "Hide Diagnostics")
    } else {
        loc.pick("诊断", "Diagnostics")
    }
}

pub(in crate::ui) const fn plugin_source_badge(loc: UiLocale) -> &'static str {
    loc.pick("数据源", "Source")
}

pub(in crate::ui) const fn plugin_supports_search_badge(loc: UiLocale) -> &'static str {
    loc.pick("支持搜索", "Searchable")
}

pub(in crate::ui) const fn plugin_source_login_btn(loc: UiLocale) -> &'static str {
    loc.pick("登录", "Sign In")
}

pub(in crate::ui) const fn plugin_source_config_btn(loc: UiLocale) -> &'static str {
    loc.pick("配置", "Configure")
}

pub(in crate::ui) const fn plugin_source_browse_btn(loc: UiLocale) -> &'static str {
    loc.pick("浏览", "Browse")
}

#[cfg(any(debug_assertions, feature = "devtools"))]
pub(in crate::ui) const fn dev_plugin_dir_btn(loc: UiLocale) -> &'static str {
    loc.pick("开发目录…", "Dev Folder…")
}

#[cfg(any(debug_assertions, feature = "devtools"))]
pub(in crate::ui) const fn dev_plugin_dir_prompt(loc: UiLocale) -> &'static str {
    loc.pick("选择插件开发目录", "Choose Plugin Dev Folder")
}

#[cfg(any(debug_assertions, feature = "devtools"))]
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

pub(in crate::ui) fn plugin_gh_tag_label(loc: UiLocale, pinned: bool, tag: &str) -> String {
    if pinned {
        match loc {
            UiLocale::ZhHans => format!("锁定 {tag}"),
            UiLocale::En => format!("Pinned {tag}"),
        }
    } else {
        format!("Release {tag}")
    }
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

pub(in crate::ui) fn switch_to_preset_title(loc: UiLocale, name: &str) -> String {
    match loc {
        UiLocale::ZhHans => format!("切换到预设 · {name}"),
        UiLocale::En => format!("Switch to Preset · {name}"),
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

pub(in crate::ui) const fn shortcut_filter_placeholder(loc: UiLocale) -> &'static str {
    loc.pick(
        "搜索动作名称、英文 ID、拼音首字母或按键（如 sub / loop / ⌘P）…",
        "Filter by action name, ID, or key (e.g. sub / loop / ⌘P)…",
    )
}

pub(in crate::ui) const fn shortcut_no_matches(loc: UiLocale) -> &'static str {
    loc.pick("没有匹配的快捷键项", "No matching shortcuts")
}

pub(in crate::ui) const fn preset_shortcuts_section(loc: UiLocale) -> &'static str {
    loc.pick("工作区预设快捷键", "Workspace Preset Shortcuts")
}

pub(in crate::ui) const fn preset_badge(loc: UiLocale) -> &'static str {
    loc.pick("预设", "Preset")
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

pub(in crate::ui) const fn capability_audit_title(loc: UiLocale) -> &'static str {
    loc.pick("权限审计总览", "Capability Audit Summary")
}

pub(in crate::ui) const fn capability_audit_hint(loc: UiLocale) -> &'static str {
    loc.pick(
        "按高敏感能力分组汇总当前已安装插件的已授予权限",
        "Installed plugins grouped by granted high-signal capabilities",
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
        AuditCapabilityGroup::UiTheme => loc.pick("外观与主题", "Theme & Layout"),
        AuditCapabilityGroup::MediaSource => loc.pick("媒体数据源", "Media Source"),
    }
}

pub(in crate::ui) const fn audit_none_label(loc: UiLocale) -> &'static str {
    loc.pick("无", "None")
}

pub(in crate::ui) fn audit_group_badge(
    loc: UiLocale,
    group: AuditCapabilityGroup,
    count: usize,
) -> String {
    format!("{} {count}", audit_group_label(loc, group))
}

pub(in crate::ui) const fn expand_btn(loc: UiLocale) -> &'static str {
    loc.pick("展开", "Expand")
}

pub(in crate::ui) const fn collapse_btn(loc: UiLocale) -> &'static str {
    loc.pick("收起", "Collapse")
}

pub(in crate::ui) const fn plugin_directory_title(loc: UiLocale) -> &'static str {
    loc.pick("社区插件与主题目录", "Community Plugin & Theme Directory")
}

pub(in crate::ui) const fn plugin_directory_hint(loc: UiLocale) -> &'static str {
    loc.pick(
        "只读 GitHub CDN 索引；安装始终经过 SHA-256 校验与宿主原生权限审核弹窗",
        "Read-only GitHub CDN index; installs always go through SHA-256 verification and native permission review",
    )
}

pub(in crate::ui) const fn plugin_dir_browse_btn(loc: UiLocale) -> &'static str {
    loc.pick("浏览目录", "Browse")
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

pub(in crate::ui) const fn plugin_dir_installed_badge(loc: UiLocale) -> &'static str {
    loc.pick("已安装", "Installed")
}

pub(in crate::ui) const fn plugin_dir_install_btn(loc: UiLocale) -> &'static str {
    loc.pick("安装…", "Install…")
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
