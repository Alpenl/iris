//! Centralized bilingual (`zh-Hans` / `en`) copy for the 6-tab Settings modal,
//! global settings search index, General tab, and Appearance tab.

pub(in crate::ui) mod backup;
pub(in crate::ui) mod media;
mod system;
pub(in crate::ui) mod workspace;

pub(in crate::ui) use system::*;

use iris_core::locale::{AppLocale, UiLocale};
use iris_core::settings::{ChromeStylePreference, OsdAnchor, ResolvedChromeStyle, Side};

use crate::ui::state::{PlaybackView, PluginsView, SettingsSubView, SettingsTab, TracksView};

/// Bilingual title so users can always locate the language switcher even in an unfamiliar language.
pub(in crate::ui) const LANGUAGE_ROW_TITLE: &str = "语言 / Language";

pub(in crate::ui) const fn modal_title(loc: UiLocale) -> &'static str {
    loc.pick("设置", "Settings")
}

pub(in crate::ui) const fn search_placeholder(loc: UiLocale) -> &'static str {
    loc.pick("搜索设置…", "Search settings…")
}

pub(in crate::ui) const fn tab_label(loc: UiLocale, tab: SettingsTab) -> &'static str {
    match tab {
        SettingsTab::General => loc.pick("常规", "General"),
        SettingsTab::Appearance => loc.pick("外观", "Appearance"),
        SettingsTab::Playback => loc.pick("播放", "Playback"),
        SettingsTab::Tracks => loc.pick("字幕与音频", "Subtitles & Audio"),
        SettingsTab::Shortcuts => loc.pick("快捷键", "Shortcuts"),
        SettingsTab::Plugins => loc.pick("插件", "Plugins"),
    }
}

pub(in crate::ui) struct SettingsSearchEntry {
    pub(in crate::ui) tab: SettingsTab,
    pub(in crate::ui) sub_view: Option<SettingsSubView>,
    pub(in crate::ui) title_zh: &'static str,
    pub(in crate::ui) title_en: &'static str,
    pub(in crate::ui) keywords: &'static str,
}

impl SettingsSearchEntry {
    pub(in crate::ui) const fn title(&self, loc: UiLocale) -> &'static str {
        loc.pick(self.title_zh, self.title_en)
    }
}

pub(in crate::ui) const SETTINGS_SEARCH_INDEX: &[SettingsSearchEntry] = &[
    SettingsSearchEntry {
        tab: SettingsTab::General,
        sub_view: None,
        title_zh: "语言 / Language（界面与原生菜单语言）",
        title_en: "Language / 语言 (UI & Native Menus)",
        keywords: "语言 界面 中文 英文 跟随系统 language locale chinese english system i18n",
    },
    SettingsSearchEntry {
        tab: SettingsTab::General,
        sub_view: None,
        title_zh: "自动更新与文件关联",
        title_en: "Auto-Update & File Associations",
        keywords: "更新 版本 文件关联 默认打开 update version association default app",
    },
    SettingsSearchEntry {
        tab: SettingsTab::General,
        sub_view: None,
        title_zh: "配置备份与还原（导入 / 导出）",
        title_en: "Config Backup & Restore (Import / Export)",
        keywords: "备份 还原 导出 导入 迁移 backup restore export import bundle profile",
    },
    SettingsSearchEntry {
        tab: SettingsTab::General,
        sub_view: None,
        title_zh: "配置目录、日志与历史清理",
        title_en: "Config Folder, Logs & History Cleanup",
        keywords: "配置 日志 清除 最近 进度 data log recent progress history",
    },
    SettingsSearchEntry {
        tab: SettingsTab::Appearance,
        sub_view: None,
        title_zh: "色彩与面板主题",
        title_en: "Color & Panel Themes",
        keywords: "主题 皮肤 深色 浅色 配色 theme graphite oled studio glacier daylight paper",
    },
    SettingsSearchEntry {
        tab: SettingsTab::Appearance,
        sub_view: None,
        title_zh: "界面样式（跟随主题 / 标准停靠 / 悬浮沉浸 / 双行工作台）",
        title_en: "Chrome Style (Auto / Standard / Floating / Dual Row)",
        keywords: "样式 风格 标准 悬浮 双行 控制栏 标题栏 chrome style auto standard floating dual row dock",
    },
    SettingsSearchEntry {
        tab: SettingsTab::Appearance,
        sub_view: None,
        title_zh: "界面字体缩放与自定义字体",
        title_en: "UI Font Scale & Custom Fonts",
        keywords: "字号 缩放 字体 font scale mono ui",
    },
    SettingsSearchEntry {
        tab: SettingsTab::Appearance,
        sub_view: None,
        title_zh: "侧栏停靠位置、宽度与首启展开",
        title_en: "Sidebar Dock Side, Width & Visibility",
        keywords: "侧栏 目录 左侧 右侧 宽度 sidebar dock width",
    },
    SettingsSearchEntry {
        tab: SettingsTab::Appearance,
        sub_view: None,
        title_zh: "OSD 提示位置与自动隐藏延迟",
        title_en: "OSD Position & Auto-Hide Delay",
        keywords: "osd 提示 全屏 悬浮 隐藏 光标 anchor hide fullscreen floating cursor delay",
    },
    SettingsSearchEntry {
        tab: SettingsTab::Appearance,
        sub_view: None,
        title_zh: "窗口置顶与启动窗口状态",
        title_en: "Always on Top & Startup Window State",
        keywords: "置顶 启动 窗口 尺寸 位置 居中 全屏 最大化 pin startup window size position centered fullscreen maximized always on top",
    },
    SettingsSearchEntry {
        tab: SettingsTab::Playback,
        sub_view: Some(SettingsSubView::Playback(PlaybackView::Video)),
        title_zh: "播完后行为与方向键跳转步长",
        title_en: "End-of-File Behavior & Arrow Seek Step",
        keywords: "播完 结束 下一项 单曲循环 快进 快退 步长 eof loop next pause seek step",
    },
    SettingsSearchEntry {
        tab: SettingsTab::Playback,
        sub_view: Some(SettingsSubView::Playback(PlaybackView::Gestures)),
        title_zh: "鼠标点击、滚轮与手势行为",
        title_en: "Mouse Click, Wheel & Gesture Actions",
        keywords: "单击 双击 中键 侧键 滚轮 缩放 音量 mouse wheel click gesture",
    },
    SettingsSearchEntry {
        tab: SettingsTab::Playback,
        sub_view: Some(SettingsSubView::Playback(PlaybackView::Video)),
        title_zh: "硬件解码、去隔行、续播与截图",
        title_en: "Hardware Decoding, Deinterlace, Resume & Screenshots",
        keywords: "硬解 软解 去隔行 进度 倍速 截图 hwdec deinterlace resume speed screenshot",
    },
    SettingsSearchEntry {
        tab: SettingsTab::Playback,
        sub_view: Some(SettingsSubView::Playback(PlaybackView::Photo)),
        title_zh: "照片默认视图、双击与缩略图条",
        title_en: "Default Photo View, Double-Click & Filmstrip",
        keywords: "照片 看图 1:1 适应窗口 缩略图 photo filmstrip zoom fit actual",
    },
    SettingsSearchEntry {
        tab: SettingsTab::Tracks,
        sub_view: Some(SettingsSubView::Tracks(TracksView::Subtitles)),
        title_zh: "字幕语言、字号、位置与样式",
        title_en: "Subtitle Language, Scale, Position & Styling",
        keywords: "字幕 语言 简中 繁中 英文 字号 字体 描边 阴影 背景 ass subtitle slang style font",
    },
    SettingsSearchEntry {
        tab: SettingsTab::Tracks,
        sub_view: Some(SettingsSubView::Tracks(TracksView::Audio)),
        title_zh: "声道输出、音效均衡与音频输出设备",
        title_en: "Audio Channels, EQ Presets & Output Device",
        keywords: "音频 输出 设备 扬声器 耳机 声道 均衡 增益 音调 audio device channels eq boost pitch",
    },
    SettingsSearchEntry {
        tab: SettingsTab::Shortcuts,
        sub_view: None,
        title_zh: "快捷键方案、录制、冲突与导入导出",
        title_en: "Keymap Schemes, Recording, Conflicts & JSON Import/Export",
        keywords: "快捷键 键位 录制 冲突 解绑 导出 导入 iina mpv potplayer keymap shortcut",
    },
    SettingsSearchEntry {
        tab: SettingsTab::Plugins,
        sub_view: Some(SettingsSubView::Plugins(PluginsView::Installed)),
        title_zh: "已安装插件、详情、诊断日志与主题皮肤",
        title_en: "Installed Plugins, Details, Diagnostics & Theme Packs",
        keywords: "插件 已安装 详情 诊断 日志 配额 错误 扫描 数据源 删除 plugin installed wasm log quota",
    },
    SettingsSearchEntry {
        tab: SettingsTab::Plugins,
        sub_view: Some(SettingsSubView::Plugins(PluginsView::Discover)),
        title_zh: "发现社区插件与主题目录（GitHub / 本地安装）",
        title_en: "Discover Community Plugins & Themes (GitHub / Local Install)",
        keywords: "目录 市场 发现 社区 安装 github plugin directory registry discover community install",
    },
    SettingsSearchEntry {
        tab: SettingsTab::Plugins,
        sub_view: Some(SettingsSubView::Plugins(PluginsView::Permissions)),
        title_zh: "插件权限审计总览",
        title_en: "Plugin Capability Audit",
        keywords: "审计 权限 能力 安全 audit capability permissions security",
    },
];

// ── Shared action labels ──────────────────────────────────────────────────────

pub(in crate::ui) const fn confirm_again(loc: UiLocale) -> &'static str {
    loc.pick("再次点击确认", "Click Again to Confirm")
}

pub(in crate::ui) const fn reset_default(loc: UiLocale) -> &'static str {
    loc.pick("恢复默认", "Reset Default")
}

pub(in crate::ui) const fn apply_label(loc: UiLocale) -> &'static str {
    loc.pick("应用", "Apply")
}

pub(in crate::ui) const fn cancel_label(loc: UiLocale) -> &'static str {
    loc.pick("取消", "Cancel")
}

pub(in crate::ui) const fn clear_label(loc: UiLocale) -> &'static str {
    loc.pick("清除", "Clear")
}

pub(in crate::ui) const fn unknown_value(loc: UiLocale) -> &'static str {
    loc.pick("未知", "Unknown")
}

pub(in crate::ui) const fn clipboard_no_text(loc: UiLocale) -> &'static str {
    loc.pick("剪贴板中没有文本内容", "Clipboard contains no text")
}

pub(in crate::ui) const fn export_json_btn(loc: UiLocale) -> &'static str {
    loc.pick("导出 JSON", "Export JSON")
}

pub(in crate::ui) const fn import_json_btn(loc: UiLocale) -> &'static str {
    loc.pick("导入 JSON", "Import JSON")
}

// ── Settings modal chrome & search ────────────────────────────────────────────

pub(in crate::ui) fn write_blocked_title(loc: UiLocale, names: &str) -> String {
    match loc {
        UiLocale::ZhHans => format!("配置保护已触发：{names} 解析失败"),
        UiLocale::En => format!("Config protection active: failed to parse {names}"),
    }
}

pub(in crate::ui) const fn write_blocked_desc(loc: UiLocale) -> &'static str {
    loc.pick(
        "为防止覆盖原有配置，本会话已阻止写回该文件；请先修复或备份磁盘文件后重启 Iris。",
        "Writes to this file are blocked for this session to avoid overwriting your config. Fix or back up the file on disk and restart Iris.",
    )
}

pub(in crate::ui) fn search_results_heading(loc: UiLocale, count: usize) -> String {
    match loc {
        UiLocale::ZhHans => format!("搜索结果（{count}）"),
        UiLocale::En => format!("Search Results ({count})"),
    }
}

pub(in crate::ui) const fn clear_search_label(loc: UiLocale) -> &'static str {
    loc.pick("清除搜索", "Clear Search")
}

pub(in crate::ui) const fn search_empty_hint(loc: UiLocale) -> &'static str {
    loc.pick(
        "未找到匹配的设置项，试试输入“语言 / 主题 / 样式 / 字幕 / 快捷键 / 插件”",
        "No matching settings. Try \"language / theme / style / subtitle / shortcut / plugin\".",
    )
}

// ── General & Appearance tabs ─────────────────────────────────────────────────

pub(in crate::ui) const fn language_row_desc(loc: UiLocale) -> &'static str {
    loc.pick(
        "切换应用界面与原生菜单语言，实时生效无需重启",
        "Switch interface and native menu language live without restarting",
    )
}

pub(in crate::ui) const fn locale_system_label(loc: UiLocale) -> &'static str {
    loc.pick("跟随系统", "System")
}

pub(in crate::ui) fn locale_switched_toast(active: UiLocale, pref: AppLocale) -> String {
    let target = match pref {
        AppLocale::System => locale_system_label(active),
        AppLocale::ZhHans => UiLocale::ZhHans.native_name(),
        AppLocale::En => UiLocale::En.native_name(),
    };
    match active {
        UiLocale::ZhHans => format!("已切换语言 · {target}"),
        UiLocale::En => format!("Language · {target}"),
    }
}

pub(in crate::ui) fn theme_switched_toast(loc: UiLocale, name: &str) -> String {
    match loc {
        UiLocale::ZhHans => format!("已切换主题 · {name}"),
        UiLocale::En => format!("Theme · {name}"),
    }
}

pub(in crate::ui) fn plugin_theme_switched_toast(loc: UiLocale, name: &str) -> String {
    match loc {
        UiLocale::ZhHans => format!("已切换插件主题 · {name}"),
        UiLocale::En => format!("Plugin Theme · {name}"),
    }
}

pub(in crate::ui) const fn plugin_theme_override_badge(loc: UiLocale) -> &'static str {
    loc.pick("插件主题生效中", "Plugin Theme Active")
}

pub(in crate::ui) const fn theme_section_title(loc: UiLocale) -> &'static str {
    loc.pick("色彩与面板主题", "Color & Panel Themes")
}

pub(in crate::ui) const fn theme_section_hint(loc: UiLocale) -> &'static str {
    loc.pick(
        "内置深色 / 浅色工作台配色与已授权插件主题，实时无重启切换",
        "Built-in dark / light palettes and granted plugin themes, applied live",
    )
}

pub(in crate::ui) const fn enabled_plugin_themes_label(loc: UiLocale) -> &'static str {
    loc.pick("已授权的插件主题", "Granted Plugin Themes")
}

pub(in crate::ui) const fn chrome_style_section_title(loc: UiLocale) -> &'static str {
    loc.pick("界面样式", "Chrome Style")
}

pub(in crate::ui) const fn chrome_style_section_hint(loc: UiLocale) -> &'static str {
    loc.pick(
        "控制标题栏与底部播放控制栏形态；「跟随主题」将采纳当前插件主题的推荐风格",
        "Choose titlebar and bottom dock layout; Auto follows the active plugin theme's preferred style",
    )
}

pub(in crate::ui) const fn chrome_style_pref_options(
    loc: UiLocale,
) -> [(&'static str, ChromeStylePreference); 4] {
    [
        (loc.pick("跟随主题", "Auto"), ChromeStylePreference::Auto),
        (
            loc.pick("标准停靠", "Standard"),
            ChromeStylePreference::Standard,
        ),
        (
            loc.pick("悬浮沉浸", "Floating"),
            ChromeStylePreference::Floating,
        ),
        (
            loc.pick("双行工作台", "Dual Row"),
            ChromeStylePreference::DualRow,
        ),
    ]
}

pub(in crate::ui) const fn resolved_chrome_style_label(
    loc: UiLocale,
    style: ResolvedChromeStyle,
) -> &'static str {
    match style {
        ResolvedChromeStyle::Standard => loc.pick("标准停靠", "Standard"),
        ResolvedChromeStyle::Floating => loc.pick("悬浮沉浸", "Floating"),
        ResolvedChromeStyle::DualRow => loc.pick("双行工作台", "Dual Row"),
    }
}

pub(in crate::ui) fn chrome_style_auto_suggested_hint(
    loc: UiLocale,
    theme_name: &str,
    style: ResolvedChromeStyle,
) -> String {
    let style_lbl = resolved_chrome_style_label(loc, style);
    match loc {
        UiLocale::ZhHans => format!("当前由「{theme_name}」建议：{style_lbl}"),
        UiLocale::En => format!("Suggested by \"{theme_name}\": {style_lbl}"),
    }
}

pub(in crate::ui) const fn chrome_style_auto_default_hint(loc: UiLocale) -> &'static str {
    loc.pick(
        "当前主题未指定推荐风格，默认使用「标准停靠」",
        "Current theme has no style preference; using Standard",
    )
}

pub(in crate::ui) const fn ui_scale_title(loc: UiLocale) -> &'static str {
    loc.pick("界面字体缩放", "UI Font Scale")
}

pub(in crate::ui) const fn ui_scale_hint(loc: UiLocale) -> &'static str {
    loc.pick(
        "全局缩放界面字号与控件行高（85%–135%），实时生效",
        "Scale UI text and control heights globally (85%–135%) live",
    )
}

pub(in crate::ui) const fn sidebar_side_title(loc: UiLocale) -> &'static str {
    loc.pick("侧栏停靠位置", "Sidebar Dock Side")
}

pub(in crate::ui) const fn sidebar_side_hint(loc: UiLocale) -> &'static str {
    loc.pick(
        "全屏时将鼠标移到这一侧的屏幕边缘可展开侧栏，移回画面可收起",
        "Move the cursor to this screen edge in fullscreen to reveal the sidebar",
    )
}

pub(in crate::ui) const fn side_options(loc: UiLocale) -> [(&'static str, Side); 2] {
    [
        (loc.pick("左侧", "Left"), Side::Left),
        (loc.pick("右侧", "Right"), Side::Right),
    ]
}

pub(in crate::ui) const fn sidebar_width_title(loc: UiLocale) -> &'static str {
    loc.pick("侧栏面板宽度", "Sidebar Width")
}

pub(in crate::ui) const fn sidebar_width_hint(loc: UiLocale) -> &'static str {
    loc.pick(
        "也可直接拖拽侧栏边缘调节",
        "You can also drag the sidebar edge directly",
    )
}

pub(in crate::ui) const fn show_sidebar_title(loc: UiLocale) -> &'static str {
    loc.pick("显示停靠侧栏", "Show Docked Sidebar")
}

pub(in crate::ui) const fn show_sidebar_hint(loc: UiLocale) -> &'static str {
    loc.pick(
        "在窗口内停靠显示目录、数据源、队列与插件面板",
        "Dock the files, sources, queue, and plugins panel inside the window",
    )
}

pub(in crate::ui) const fn window_startup_copy(loc: UiLocale) -> (&'static str, &'static str) {
    (
        loc.pick("启动窗口状态", "Startup Window State"),
        loc.pick(
            "重新打开时继承上次关闭的尺寸、位置、最大化与全屏状态，或以统一默认尺寸居中打开",
            "Restore last window size, position, maximized, and fullscreen state on launch, or always open centered at the default size",
        ),
    )
}

pub(in crate::ui) const fn window_startup_options(loc: UiLocale) -> [(&'static str, bool); 2] {
    [
        (loc.pick("继承上次状态", "Restore Last"), true),
        (loc.pick("默认尺寸居中", "Default Centered"), false),
    ]
}

pub(in crate::ui) const fn osd_anchor_title(loc: UiLocale) -> &'static str {
    loc.pick("OSD 提示位置", "OSD Position")
}

pub(in crate::ui) const fn osd_anchor_hint(loc: UiLocale) -> &'static str {
    loc.pick(
        "音量、倍速与提示消息在视口中的停靠锚点",
        "Viewport anchor for volume, speed, and status OSD notifications",
    )
}

pub(in crate::ui) const fn osd_anchor_options(loc: UiLocale) -> [(&'static str, OsdAnchor); 4] {
    [
        (loc.pick("顶部居中", "Top Center"), OsdAnchor::TopCenter),
        (loc.pick("左上", "Top Left"), OsdAnchor::TopLeft),
        (loc.pick("右上", "Top Right"), OsdAnchor::TopRight),
        (
            loc.pick("底部居中", "Bottom Center"),
            OsdAnchor::BottomCenter,
        ),
    ]
}

pub(in crate::ui) const fn fullscreen_hide_title(loc: UiLocale) -> &'static str {
    loc.pick("自动隐藏延迟", "Controls Auto-Hide Delay")
}

pub(in crate::ui) const fn fullscreen_hide_hint(loc: UiLocale) -> &'static str {
    loc.pick(
        "全屏或「悬浮沉浸」模式下，鼠标静止多久后自动隐藏控制栏与光标",
        "Idle delay before auto-hiding controls and cursor in fullscreen or Floating style",
    )
}

pub(in crate::ui) const fn always_on_top_title(loc: UiLocale) -> &'static str {
    loc.pick("窗口置顶", "Always on Top")
}

pub(in crate::ui) const fn always_on_top_hint(loc: UiLocale) -> &'static str {
    loc.pick(
        "使播放器窗口悬浮在其他应用上方",
        "Keep the player window above other applications",
    )
}

pub(in crate::ui) const fn custom_fonts_title(loc: UiLocale) -> &'static str {
    loc.pick("界面与等宽字体", "UI & Monospace Fonts")
}

pub(in crate::ui) const fn custom_fonts_hint(loc: UiLocale) -> &'static str {
    loc.pick(
        "留空时使用内置 Space Grotesk / IBM Plex Mono，可填写系统已安装字体家族名",
        "Leave blank for built-in Space Grotesk / IBM Plex Mono, or enter an installed font family",
    )
}

pub(in crate::ui) const fn apply_fonts_btn(loc: UiLocale) -> &'static str {
    loc.pick("应用字体", "Apply Fonts")
}

pub(in crate::ui) const fn fonts_applied_toast(loc: UiLocale) -> &'static str {
    loc.pick("已应用字体设置", "Applied font settings")
}

pub(in crate::ui) const fn fonts_reset_toast(loc: UiLocale) -> &'static str {
    loc.pick("已恢复默认内置字体", "Restored built-in fonts")
}

pub(in crate::ui) const fn ui_font_label(loc: UiLocale) -> &'static str {
    loc.pick("界面字体 (UI Font)", "UI Font")
}

pub(in crate::ui) const fn ui_font_placeholder(loc: UiLocale) -> &'static str {
    loc.pick("默认：Space Grotesk", "Default: Space Grotesk")
}

pub(in crate::ui) const fn mono_font_label(loc: UiLocale) -> &'static str {
    loc.pick("等宽字体 (Mono Font)", "Monospace Font")
}

pub(in crate::ui) const fn mono_font_placeholder(loc: UiLocale) -> &'static str {
    loc.pick("默认：IBM Plex Mono", "Default: IBM Plex Mono")
}

pub(in crate::ui) const fn data_section_label(loc: UiLocale) -> &'static str {
    loc.pick("应用数据与历史清理", "App Data & History Cleanup")
}

pub(in crate::ui) const fn config_dir_title(loc: UiLocale) -> &'static str {
    loc.pick("配置与数据目录", "Config & Data Folder")
}

pub(in crate::ui) const fn runtime_log_title(loc: UiLocale) -> &'static str {
    loc.pick("运行日志（自动轮转）", "Runtime Log (Rotating)")
}

pub(in crate::ui) const fn events_log_title(loc: UiLocale) -> &'static str {
    loc.pick(
        "结构化诊断事件（JSONL）",
        "Structured Diagnostic Events (JSONL)",
    )
}

pub(in crate::ui) const fn recent_history_title(loc: UiLocale) -> &'static str {
    loc.pick("最近打开记录", "Recent History")
}

pub(in crate::ui) const fn recent_history_hint(loc: UiLocale) -> &'static str {
    loc.pick(
        "清除空窗口显示的最近打开文件与远程地址列表",
        "Clear recent files and remote URLs shown on the welcome screen",
    )
}

pub(in crate::ui) const fn clear_recent_btn(loc: UiLocale) -> &'static str {
    loc.pick("清除最近", "Clear Recent")
}

pub(in crate::ui) const fn cleared_recent_toast(loc: UiLocale) -> &'static str {
    loc.pick("已清除最近打开记录", "Cleared recent history")
}

pub(in crate::ui) const fn progress_history_title(loc: UiLocale) -> &'static str {
    loc.pick("播放进度历史", "Playback Progress History")
}

pub(in crate::ui) const fn progress_history_hint(loc: UiLocale) -> &'static str {
    loc.pick(
        "清除所有本地与远程媒体的续播时间点，收藏列表不受影响",
        "Clear saved resume timestamps for local and remote media; favorites stay intact",
    )
}

pub(in crate::ui) const fn clear_progress_btn(loc: UiLocale) -> &'static str {
    loc.pick("清除进度", "Clear Progress")
}

pub(in crate::ui) fn cleared_progress_toast(loc: UiLocale, count: usize) -> String {
    if count > 0 {
        match loc {
            UiLocale::ZhHans => format!("已清除 {count} 条播放进度"),
            UiLocale::En => format!("Cleared {count} saved playback position(s)"),
        }
    } else {
        loc.pick(
            "没有可清除的播放进度",
            "No saved playback positions to clear",
        )
        .to_owned()
    }
}

#[cfg(test)]
mod tests {
    use iris_app::DiagnosticSource;
    use iris_core::locale::{AppLocale, UiLocale};
    use iris_core::settings::{AutoUpdateMode, ResolvedChromeStyle};

    use super::{
        LANGUAGE_ROW_TITLE, SETTINGS_SEARCH_INDEX, auto_update_options, chrome_style_pref_options,
        locale_switched_toast, media, osd_anchor_options, resolved_chrome_style_label,
        side_options, tab_label, update_idle_desc, window_startup_copy, window_startup_options,
        workspace,
    };
    use crate::ui::settings::SETTINGS_TABS;

    fn has_cjk(s: &str) -> bool {
        s.chars()
            .any(|c| matches!(c, '\u{3400}'..='\u{4DBF}' | '\u{4E00}'..='\u{9FFF}' | '\u{F900}'..='\u{FAFF}'))
    }

    #[test]
    fn settings_tabs_and_search_index_are_bilingual_and_complete() {
        assert_eq!(SETTINGS_TABS.len(), 6);
        assert!(LANGUAGE_ROW_TITLE.contains("Language") && LANGUAGE_ROW_TITLE.contains("语言"));
        for tab in SETTINGS_TABS {
            let zh = tab_label(UiLocale::ZhHans, tab);
            let en = tab_label(UiLocale::En, tab);
            assert!(!zh.is_empty() && !en.is_empty() && zh != en);
            assert!(!has_cjk(en), "English tab label leaked CJK: {en}");
            assert!(
                SETTINGS_SEARCH_INDEX.iter().any(|e| e.tab == tab),
                "missing search entry for {tab:?}"
            );
        }
        assert!(
            SETTINGS_SEARCH_INDEX
                .iter()
                .any(|e| { e.keywords.contains("language") && e.keywords.contains("语言") })
        );
        for entry in SETTINGS_SEARCH_INDEX {
            assert!(!entry.title_zh.trim().is_empty());
            assert!(!entry.title_en.trim().is_empty());
            assert!(!entry.keywords.trim().is_empty());
        }
        for view in [
            super::PlaybackView::Video,
            super::PlaybackView::Gestures,
            super::PlaybackView::Photo,
        ] {
            let zh = media::playback_view_label(UiLocale::ZhHans, view);
            let en = media::playback_view_label(UiLocale::En, view);
            assert!(!zh.is_empty() && !en.is_empty() && zh != en && !has_cjk(en));
            assert!(
                SETTINGS_SEARCH_INDEX
                    .iter()
                    .any(|e| e.sub_view == Some(super::SettingsSubView::Playback(view))),
                "missing search target for {view:?}"
            );
        }
        for view in [super::TracksView::Subtitles, super::TracksView::Audio] {
            let zh = media::tracks_view_label(UiLocale::ZhHans, view);
            let en = media::tracks_view_label(UiLocale::En, view);
            assert!(!zh.is_empty() && !en.is_empty() && zh != en && !has_cjk(en));
            assert!(
                SETTINGS_SEARCH_INDEX
                    .iter()
                    .any(|e| e.sub_view == Some(super::SettingsSubView::Tracks(view))),
                "missing search target for {view:?}"
            );
        }
        for view in [
            super::PluginsView::Installed,
            super::PluginsView::Discover,
            super::PluginsView::Permissions,
        ] {
            assert!(
                SETTINGS_SEARCH_INDEX
                    .iter()
                    .any(|e| e.sub_view == Some(super::SettingsSubView::Plugins(view))),
                "missing search target for {view:?}"
            );
        }
    }

    #[test]
    fn settings_option_tables_and_helpers_have_bilingual_parity() {
        for pref in AppLocale::ALL {
            assert!(!locale_switched_toast(UiLocale::ZhHans, pref).is_empty());
            assert!(!locale_switched_toast(UiLocale::En, pref).is_empty());
        }
        for mode in [
            AutoUpdateMode::AutoDownload,
            AutoUpdateMode::NotifyOnly,
            AutoUpdateMode::Off,
        ] {
            let en = update_idle_desc(UiLocale::En, mode);
            assert!(!update_idle_desc(UiLocale::ZhHans, mode).is_empty());
            assert!(!en.is_empty() && !has_cjk(en));
        }
        for style in [
            ResolvedChromeStyle::Standard,
            ResolvedChromeStyle::Floating,
            ResolvedChromeStyle::DualRow,
        ] {
            let en = resolved_chrome_style_label(UiLocale::En, style);
            assert!(!resolved_chrome_style_label(UiLocale::ZhHans, style).is_empty());
            assert!(!en.is_empty() && !has_cjk(en));
        }
        for lbl in auto_update_options(UiLocale::En)
            .into_iter()
            .map(|(l, _)| l)
            .chain(
                chrome_style_pref_options(UiLocale::En)
                    .into_iter()
                    .map(|(l, _)| l),
            )
            .chain(side_options(UiLocale::En).into_iter().map(|(l, _)| l))
            .chain(osd_anchor_options(UiLocale::En).into_iter().map(|(l, _)| l))
            .chain(
                window_startup_options(UiLocale::En)
                    .into_iter()
                    .map(|(l, _)| l),
            )
            .chain(
                media::mouse_action_options(UiLocale::En)
                    .into_iter()
                    .map(|(l, _)| l),
            )
            .chain(
                media::ass_override_options(UiLocale::En)
                    .into_iter()
                    .map(|(l, _)| l),
            )
            .chain(
                media::audio_eq_options(UiLocale::En)
                    .into_iter()
                    .map(|(l, _)| l),
            )
        {
            assert!(!lbl.is_empty() && !has_cjk(lbl), "CJK in EN option: {lbl}");
        }
        let (startup_t, startup_h) = window_startup_copy(UiLocale::En);
        assert!(!startup_t.is_empty() && !has_cjk(startup_t));
        assert!(!startup_h.is_empty() && !has_cjk(startup_h));
        for is_macos in [true, false] {
            let ph = workspace::shortcut_filter_placeholder(UiLocale::En, is_macos);
            assert!(!ph.is_empty() && !has_cjk(ph));
            if is_macos {
                assert!(ph.contains("⌘P"));
            } else {
                assert!(ph.contains("Ctrl+P") && !ph.contains('⌘'));
            }
        }
        for src in [
            DiagnosticSource::GuestLog,
            DiagnosticSource::HostError,
            DiagnosticSource::QuotaDenied,
            DiagnosticSource::Lifecycle,
        ] {
            let en = workspace::diagnostic_source_label(UiLocale::En, src);
            assert!(!en.is_empty() && !has_cjk(en));
        }
        for raw in [
            "Wasm 内存",
            "宿主内存",
            "临时磁盘",
            "叠层内存",
            "控制实例",
            "流实例",
            "异步任务",
            "活跃句柄",
            "HTTP 连接",
            "控制 HTTP",
            "WebSocket",
            "TCP 连接",
            "流读取",
            "文件校验",
            "DNS 解析",
            "认证回调",
            "播放会话",
            "流清单条目",
            "中继线程",
            "弹幕/叠层条数",
            "外挂轨道",
        ] {
            let en = workspace::quota_item_label(UiLocale::En, raw);
            assert!(
                !en.is_empty() && !has_cjk(en),
                "untranslated quota: {raw} -> {en}"
            );
        }
    }
}
