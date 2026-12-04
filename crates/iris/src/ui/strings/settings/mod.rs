//! Centralized bilingual (`zh-Hans` / `en`) copy for the Settings modal,
//! navigation tabs, global settings search index, Appearance & General tab,
//! auto-update section, and file associations section.

pub(in crate::ui) mod backup;
pub(in crate::ui) mod layout;
pub(in crate::ui) mod media;
pub(in crate::ui) mod workspace;

use iris_core::locale::{AppLocale, UiLocale};
use iris_core::settings::{AutoUpdateMode, OsdAnchor, Side};

use crate::ui::state::SettingsTab;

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
        SettingsTab::Appearance => loc.pick("外观与常规", "Appearance & General"),
        SettingsTab::Layout => loc.pick("工具栏与布局", "Toolbar & Layout"),
        SettingsTab::Presets => loc.pick("工作区预设", "Workspace Presets"),
        SettingsTab::Playback => loc.pick("播放", "Playback"),
        SettingsTab::Tracks => loc.pick("字幕与音频", "Subtitles & Audio"),
        SettingsTab::View => loc.pick("看图", "Photos"),
        SettingsTab::Plugins => loc.pick("插件", "Plugins"),
        SettingsTab::Shortcuts => loc.pick("快捷键", "Shortcuts"),
    }
}

pub(in crate::ui) struct SettingsSearchEntry {
    pub(in crate::ui) tab: SettingsTab,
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
        tab: SettingsTab::Appearance,
        title_zh: "语言 / Language（界面与原生菜单语言）",
        title_en: "Language / 语言 (UI & Native Menus)",
        keywords: "语言 界面 中文 英文 跟随系统 language locale chinese english system i18n",
    },
    SettingsSearchEntry {
        tab: SettingsTab::Appearance,
        title_zh: "色彩与面板主题",
        title_en: "Color & Panel Themes",
        keywords: "主题 皮肤 深色 浅色 配色 theme graphite oled studio glacier daylight paper",
    },
    SettingsSearchEntry {
        tab: SettingsTab::Appearance,
        title_zh: "界面字体缩放与自定义字体",
        title_en: "UI Font Scale & Custom Fonts",
        keywords: "字号 缩放 字体 font scale mono ui",
    },
    SettingsSearchEntry {
        tab: SettingsTab::Appearance,
        title_zh: "隐藏标题栏与 OSD 提示位置",
        title_en: "Hide Titlebar & OSD Position",
        keywords: "标题栏 隐藏 osd 提示 anchor titlebar",
    },
    SettingsSearchEntry {
        tab: SettingsTab::Appearance,
        title_zh: "全屏界面隐藏时间",
        title_en: "Fullscreen Auto-Hide Delay",
        keywords: "全屏 隐藏 光标 工具栏 hide fullscreen cursor delay",
    },
    SettingsSearchEntry {
        tab: SettingsTab::Appearance,
        title_zh: "侧栏停靠位置与宽度",
        title_en: "Sidebar Dock Side & Width",
        keywords: "侧栏 目录 左侧 右侧 宽度 sidebar dock width",
    },
    SettingsSearchEntry {
        tab: SettingsTab::Appearance,
        title_zh: "悬浮控制栏与紧凑模式",
        title_en: "Floating Dock & Compact Controls",
        keywords: "控制栏 底栏 悬浮 紧凑 dock floating compact",
    },
    SettingsSearchEntry {
        tab: SettingsTab::Appearance,
        title_zh: "窗口置顶与记住窗口尺寸",
        title_en: "Always on Top & Remember Window Size",
        keywords: "置顶 窗口 尺寸 pin window size always on top",
    },
    SettingsSearchEntry {
        tab: SettingsTab::Appearance,
        title_zh: "自动更新与文件关联",
        title_en: "Auto-Update & File Associations",
        keywords: "更新 版本 文件关联 默认打开 update version association default app",
    },
    SettingsSearchEntry {
        tab: SettingsTab::Appearance,
        title_zh: "配置备份与还原（导入 / 导出）",
        title_en: "Config Backup & Restore (Import / Export)",
        keywords: "备份 还原 导出 导入 迁移 backup restore export import bundle profile",
    },
    SettingsSearchEntry {
        tab: SettingsTab::Appearance,
        title_zh: "配置目录、日志与历史清理",
        title_en: "Config Folder, Logs & History Cleanup",
        keywords: "配置 日志 清除 最近 进度 data log recent progress history",
    },
    SettingsSearchEntry {
        tab: SettingsTab::Layout,
        title_zh: "布局模板（Iris / IINA / PotPlayer / 极简）",
        title_en: "Layout Templates (Iris / IINA / PotPlayer / Minimal)",
        keywords: "布局 模板 悬浮 胶囊 双行 layout template iina potplayer minimal",
    },
    SettingsSearchEntry {
        tab: SettingsTab::Layout,
        title_zh: "标题栏与底栏按钮编排、空白与分隔线",
        title_en: "Titlebar & Dock Slots, Spacers & Separators",
        keywords: "工具栏 槽位 排序 按钮 进度条 贴顶 贴底 spacer separator timeline slot",
    },
    SettingsSearchEntry {
        tab: SettingsTab::Layout,
        title_zh: "侧栏标签页排序与布局 JSON 导入导出",
        title_en: "Sidebar Tab Order & Layout JSON Import/Export",
        keywords: "侧栏 标签页 导出 导入 json sidebar tabs export import",
    },
    SettingsSearchEntry {
        tab: SettingsTab::Presets,
        title_zh: "工作区与场景预设",
        title_en: "Workspace & Scene Presets",
        keywords: "预设 观影 审片 小窗 音乐 preset cinema review study pip",
    },
    SettingsSearchEntry {
        tab: SettingsTab::Playback,
        title_zh: "播完后行为",
        title_en: "End-of-File Behavior",
        keywords: "播完 结束 下一项 单曲循环 eof loop next pause",
    },
    SettingsSearchEntry {
        tab: SettingsTab::Playback,
        title_zh: "方向键跳转步长",
        title_en: "Arrow Key Seek Step",
        keywords: "快进 快退 步长 seek step arrow",
    },
    SettingsSearchEntry {
        tab: SettingsTab::Playback,
        title_zh: "鼠标点击、滚轮与手势行为",
        title_en: "Mouse Click, Wheel & Gesture Actions",
        keywords: "单击 双击 中键 侧键 滚轮 缩放 音量 mouse wheel click gesture",
    },
    SettingsSearchEntry {
        tab: SettingsTab::Playback,
        title_zh: "硬件解码、去隔行与续播策略",
        title_en: "Hardware Decoding, Deinterlace & Resume",
        keywords: "硬解 软解 去隔行 进度 倍速 截图 hwdec deinterlace resume speed screenshot",
    },
    SettingsSearchEntry {
        tab: SettingsTab::Tracks,
        title_zh: "字幕语言、字号、位置与样式",
        title_en: "Subtitle Language, Scale, Position & Styling",
        keywords: "字幕 语言 简中 繁中 英文 字号 字体 描边 阴影 背景 ass subtitle slang style font",
    },
    SettingsSearchEntry {
        tab: SettingsTab::Tracks,
        title_zh: "声道输出、音效均衡与音频输出设备",
        title_en: "Audio Channels, EQ Presets & Output Device",
        keywords: "音频 输出 设备 扬声器 耳机 声道 均衡 增益 音调 audio device channels eq boost pitch",
    },
    SettingsSearchEntry {
        tab: SettingsTab::View,
        title_zh: "照片默认视图与看图双击行为",
        title_en: "Default Photo View & Double-Click Behavior",
        keywords: "照片 看图 1:1 适应窗口 缩略图 photo filmstrip zoom fit actual",
    },
    SettingsSearchEntry {
        tab: SettingsTab::Plugins,
        title_zh: "插件管理、诊断日志、配额与主题皮肤",
        title_en: "Plugins, Diagnostics, Quotas & Theme Packs",
        keywords: "插件 诊断 日志 配额 错误 github 安装 扫描 数据源 权限 plugin wasm log quota",
    },
    SettingsSearchEntry {
        tab: SettingsTab::Plugins,
        title_zh: "社区插件与主题目录及权限审计",
        title_en: "Community Plugin Directory & Capability Audit",
        keywords: "目录 市场 发现 社区 审计 权限 directory registry discover community audit capability",
    },
    SettingsSearchEntry {
        tab: SettingsTab::Shortcuts,
        title_zh: "快捷键方案、录制、冲突与导入导出",
        title_en: "Keymap Schemes, Recording, Conflicts & JSON Import/Export",
        keywords: "快捷键 键位 录制 冲突 解绑 导出 导入 iina mpv potplayer keymap shortcut",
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

pub(in crate::ui) const fn remove_label(loc: UiLocale) -> &'static str {
    loc.pick("移除", "Remove")
}

pub(in crate::ui) const fn delete_label(loc: UiLocale) -> &'static str {
    loc.pick("删除", "Delete")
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
        "未找到匹配的设置项，试试输入“语言 / 主题 / 字幕 / 快捷键 / 滚轮 / 插件”",
        "No matching settings. Try \"language / theme / subtitle / shortcut / wheel / plugin\".",
    )
}

// ── Appearance & General tab ──────────────────────────────────────────────────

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
    loc.pick("插件外观覆盖中", "Plugin Theme Active")
}

pub(in crate::ui) const fn theme_section_title(loc: UiLocale) -> &'static str {
    loc.pick("色彩与面板主题", "Color & Panel Themes")
}

pub(in crate::ui) const fn theme_section_hint(loc: UiLocale) -> &'static str {
    loc.pick(
        "内置深色 / 浅色工作台配色与已启用插件主题，实时无重启切换",
        "Built-in dark / light palettes and enabled plugin themes, applied live",
    )
}

pub(in crate::ui) const fn enabled_plugin_themes_label(loc: UiLocale) -> &'static str {
    loc.pick("已启用的插件主题", "Enabled Plugin Themes")
}

pub(in crate::ui) const fn ui_scale_title(loc: UiLocale) -> &'static str {
    loc.pick("界面字体缩放", "UI Font Scale")
}

pub(in crate::ui) const fn ui_scale_hint(loc: UiLocale) -> &'static str {
    loc.pick(
        "全局缩放界面字号与控件行高（85%–135%），实时生效且不随预设覆盖",
        "Scale UI text and control heights globally (85%–135%) live; preserved across presets",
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

pub(in crate::ui) const fn hide_titlebar_copy(loc: UiLocale) -> (&'static str, &'static str) {
    (
        loc.pick("隐藏窗口标题栏", "Hide Window Titlebar"),
        loc.pick(
            "无边框沉浸播放；鼠标移至窗口顶部边缘或右键菜单可随时恢复",
            "Borderless playback; hover the top edge or use the context menu anytime",
        ),
    )
}

pub(in crate::ui) const fn floating_dock_copy(loc: UiLocale) -> (&'static str, &'static str) {
    (
        loc.pick("窗口悬浮控制栏", "Floating Controls in Window"),
        loc.pick(
            "窗口模式下也将底部播放控制栏悬浮在画面上方",
            "Float the bottom playback dock over video in windowed mode as well",
        ),
    )
}

pub(in crate::ui) const fn compact_controls_copy(loc: UiLocale) -> (&'static str, &'static str) {
    (
        loc.pick("紧凑控制栏模式", "Compact Controls"),
        loc.pick(
            "收紧底栏按钮间距与尺寸，为迷你小窗留出更多画面空间",
            "Tighten dock button spacing and size to save space in compact windows",
        ),
    )
}

pub(in crate::ui) const fn titlebar_meta_copy(loc: UiLocale) -> (&'static str, &'static str) {
    (
        loc.pick("标题栏显示编码元信息", "Show Codec Info in Titlebar"),
        loc.pick(
            "在顶部标题栏右侧展示分辨率、硬解状态或色彩空间",
            "Show resolution, hardware decode state, or color space on the titlebar right",
        ),
    )
}

pub(in crate::ui) const fn remember_win_size_copy(loc: UiLocale) -> (&'static str, &'static str) {
    (
        loc.pick("记住窗口尺寸", "Remember Window Size"),
        loc.pick(
            "退出时保存当前窗口宽高，下次启动自动恢复",
            "Save window width and height on quit and restore on next launch",
        ),
    )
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
    loc.pick("全屏界面隐藏时间", "Fullscreen Auto-Hide Delay")
}

pub(in crate::ui) const fn fullscreen_hide_hint(loc: UiLocale) -> &'static str {
    loc.pick(
        "鼠标静止多久后自动隐藏全屏工具栏与光标",
        "Idle delay before hiding fullscreen controls and cursor",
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

pub(in crate::ui) const fn layout_shortcut_title(loc: UiLocale) -> &'static str {
    loc.pick("工具栏与槽位布局", "Toolbar & Slot Layout")
}

pub(in crate::ui) const fn layout_shortcut_hint(loc: UiLocale) -> &'static str {
    loc.pick(
        "自由编排标题栏、底栏与全屏控制栏按钮顺序、双行进度条、贴顶/悬浮胶囊与侧栏标签页",
        "Arrange titlebar, dock, and fullscreen buttons, dual-row timelines, capsules, and sidebar tabs",
    )
}

pub(in crate::ui) const fn layout_shortcut_btn(loc: UiLocale) -> &'static str {
    loc.pick("自定义布局 →", "Customize Layout →")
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

// ── Software Version & Auto-Update section ────────────────────────────────────

pub(in crate::ui) const fn update_section_label(loc: UiLocale) -> &'static str {
    loc.pick("软件版本与自动更新", "Software Version & Auto-Update")
}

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

pub(in crate::ui) const fn update_check_btn(loc: UiLocale) -> &'static str {
    loc.pick("检查更新", "Check Updates")
}

pub(in crate::ui) const fn update_checking_desc(loc: UiLocale) -> &'static str {
    loc.pick(
        "正在连接更新源检查最新稳定版本…",
        "Contacting release feed for the latest stable version…",
    )
}

pub(in crate::ui) const fn update_checking_btn(loc: UiLocale) -> &'static str {
    loc.pick("检查中…", "Checking…")
}

pub(in crate::ui) fn update_up_to_date_desc(loc: UiLocale, ver: &str) -> String {
    match loc {
        UiLocale::ZhHans => format!("当前已是最新正式版本（v{ver}）"),
        UiLocale::En => format!("You are up to date (v{ver})"),
    }
}

pub(in crate::ui) const fn update_recheck_btn(loc: UiLocale) -> &'static str {
    loc.pick("重新检查", "Check Again")
}

pub(in crate::ui) fn update_available_download_desc(loc: UiLocale, ver: &str) -> String {
    match loc {
        UiLocale::ZhHans => format!("发现新版本 v{ver}，点击右侧按钮后台下载并校验更新包"),
        UiLocale::En => {
            format!("Version v{ver} is available. Click to download and verify in the background.")
        }
    }
}

pub(in crate::ui) const fn update_download_btn(loc: UiLocale) -> &'static str {
    loc.pick("下载并准备更新", "Download Update")
}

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

pub(in crate::ui) const fn update_open_release_btn(loc: UiLocale) -> &'static str {
    loc.pick("前往发布页", "Open Release Page")
}

pub(in crate::ui) fn update_downloading_desc(
    loc: UiLocale,
    ver: &str,
    downloaded: u64,
    total: Option<u64>,
) -> String {
    let dl_mib = downloaded as f64 / (1024.0 * 1024.0);
    if let Some(tot) = total.filter(|&tot| tot > 0) {
        let tot_mib = tot as f64 / (1024.0 * 1024.0);
        let pct = (downloaded.saturating_mul(100) / tot).min(100);
        match loc {
            UiLocale::ZhHans => format!(
                "正在后台下载 v{ver}（{dl_mib:.1} / {tot_mib:.1} MiB · {pct}%），不打断当前播放…"
            ),
            UiLocale::En => format!(
                "Downloading v{ver} in background ({dl_mib:.1} / {tot_mib:.1} MiB · {pct}%) without interrupting playback…"
            ),
        }
    } else {
        match loc {
            UiLocale::ZhHans => format!("正在后台下载 v{ver}（已接收 {dl_mib:.1} MiB）…"),
            UiLocale::En => format!("Downloading v{ver} in background ({dl_mib:.1} MiB received)…"),
        }
    }
}

pub(in crate::ui) const fn update_downloading_btn(loc: UiLocale) -> &'static str {
    loc.pick("下载中…", "Downloading…")
}

pub(in crate::ui) fn update_ready_restart_desc(loc: UiLocale, ver: &str) -> String {
    match loc {
        UiLocale::ZhHans => {
            format!("新版本 v{ver} 已通过 SHA-256 校验并解压就绪，重启即可自动完成替换")
        }
        UiLocale::En => {
            format!(
                "Version v{ver} is verified (SHA-256) and unpacked. Restart to apply automatically."
            )
        }
    }
}

pub(in crate::ui) const fn update_restart_btn(loc: UiLocale) -> &'static str {
    loc.pick("立即重启更新", "Restart to Update")
}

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

pub(in crate::ui) const fn auto_update_policy_title(loc: UiLocale) -> &'static str {
    loc.pick("自动检查与更新策略", "Auto-Update Policy")
}

pub(in crate::ui) const fn auto_update_policy_hint(loc: UiLocale) -> &'static str {
    loc.pick(
        "后台静默校验更新包并支持原地覆盖替换（macOS 自动清理隔离属性免输 xattr）",
        "Verifies updates in the background and applies them in place (clears macOS quarantine automatically)",
    )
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

pub(in crate::ui) const fn file_assoc_section_title(loc: UiLocale) -> &'static str {
    loc.pick("文件关联与默认播放器", "File Associations & Default Player")
}

pub(in crate::ui) const fn file_assoc_win_row_title(loc: UiLocale) -> &'static str {
    loc.pick("系统文件关联", "System File Associations")
}

pub(in crate::ui) const fn file_assoc_registered_badge(loc: UiLocale) -> &'static str {
    loc.pick("已注册", "Registered")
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

pub(in crate::ui) const fn file_assoc_other_path_badge(loc: UiLocale) -> &'static str {
    loc.pick("指向其他位置", "Other Location")
}

pub(in crate::ui) const fn file_assoc_other_path_desc(loc: UiLocale) -> &'static str {
    loc.pick(
        "当前系统文件关联指向其他目录的 Iris 程序，点击下方按钮可更新为当前程序并打开默认应用设置",
        "Current file associations point to another Iris executable. Click below to update to this build and open Default Apps.",
    )
}

pub(in crate::ui) const fn file_assoc_unregistered_badge(loc: UiLocale) -> &'static str {
    loc.pick("未注册", "Not Registered")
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

pub(in crate::ui) const fn file_assoc_register_open_btn(loc: UiLocale) -> &'static str {
    loc.pick(
        "注册文件关联并打开默认应用设置",
        "Register & Open Default Apps",
    )
}

pub(in crate::ui) const fn file_assoc_unregister_btn(loc: UiLocale) -> &'static str {
    loc.pick("移除文件关联", "Remove Associations")
}

pub(in crate::ui) const fn file_assoc_register_ok_toast(loc: UiLocale) -> &'static str {
    loc.pick(
        "已注册文件关联，请在系统默认应用中将 Iris 设为默认播放器",
        "Registered file associations. Choose Iris in Default Apps.",
    )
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

pub(in crate::ui) const fn file_assoc_unregister_ok_toast(loc: UiLocale) -> &'static str {
    loc.pick("已移除文件关联", "Removed file associations")
}

pub(in crate::ui) fn file_assoc_unregister_err_toast(
    loc: UiLocale,
    err: impl std::fmt::Display,
) -> String {
    match loc {
        UiLocale::ZhHans => format!("移除文件关联失败 · {err}"),
        UiLocale::En => format!("Failed to remove file associations · {err}"),
    }
}

pub(in crate::ui) const fn file_assoc_macos_row_title(loc: UiLocale) -> &'static str {
    loc.pick("系统默认打开方式", "System Default Handler")
}

pub(in crate::ui) const fn file_assoc_macos_badge(loc: UiLocale) -> &'static str {
    loc.pick("系统管理", "System Managed")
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

pub(in crate::ui) const fn file_assoc_macos_guidance(loc: UiLocale) -> &'static str {
    loc.pick(
        "访达 → 文件右键显示简介 → 打开方式选择 Iris → 全部更改",
        "Finder → Right-click file → Get Info → Open with: Iris → Change All",
    )
}

#[cfg(test)]
mod tests {
    use iris_api::{ControlDisplayStyle, HostControlId};
    use iris_app::{DiagnosticSource, LayoutZone};
    use iris_core::locale::{AppLocale, UiLocale};
    use iris_core::settings::AutoUpdateMode;

    use super::{
        LANGUAGE_ROW_TITLE, SETTINGS_SEARCH_INDEX, auto_update_options, layout,
        locale_switched_toast, media, osd_anchor_options, side_options, tab_label,
        update_idle_desc, workspace,
    };
    use crate::ui::settings::SETTINGS_TABS;

    fn has_cjk(s: &str) -> bool {
        s.chars()
            .any(|c| matches!(c, '\u{3400}'..='\u{4DBF}' | '\u{4E00}'..='\u{9FFF}' | '\u{F900}'..='\u{FAFF}'))
    }

    #[test]
    fn settings_tabs_and_search_index_are_bilingual_and_complete() {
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
        for lbl in auto_update_options(UiLocale::En)
            .into_iter()
            .map(|(l, _)| l)
            .chain(side_options(UiLocale::En).into_iter().map(|(l, _)| l))
            .chain(osd_anchor_options(UiLocale::En).into_iter().map(|(l, _)| l))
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
            .chain(
                layout::layout_zone_options(UiLocale::En)
                    .into_iter()
                    .map(|(l, _)| l),
            )
            .chain(
                layout::placement_options(UiLocale::En)
                    .into_iter()
                    .map(|(l, _)| l),
            )
            .chain(
                layout::ab_category_options(UiLocale::En)
                    .into_iter()
                    .map(|(l, _)| l),
            )
        {
            assert!(!lbl.is_empty() && !has_cjk(lbl), "CJK in EN option: {lbl}");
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
        for &id in HostControlId::ALL {
            let zh = layout::control_label(UiLocale::ZhHans, id);
            let en = layout::control_label(UiLocale::En, id);
            assert!(!zh.is_empty() && !en.is_empty() && !has_cjk(en));
        }
        for style in [
            ControlDisplayStyle::Default,
            ControlDisplayStyle::IconOnly,
            ControlDisplayStyle::Label,
            ControlDisplayStyle::Compact,
        ] {
            let en = layout::control_style_label(UiLocale::En, style);
            assert!(!en.is_empty() && !has_cjk(en));
        }
        for &zone in LayoutZone::ALL {
            let en = layout::layout_zone_label(UiLocale::En, zone);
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
