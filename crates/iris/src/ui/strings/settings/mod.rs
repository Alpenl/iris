//! Centralized bilingual (`zh-Hans` / `en`) copy for the 7-tab Settings modal,
//! global settings search index, General tab, Appearance tab, and About tab.

pub(in crate::ui) mod backup;
pub(in crate::ui) mod media;
mod system;
pub(in crate::ui) mod workspace;

pub(in crate::ui) use system::*;

use iris_core::locale::{AppLocale, UiLocale};
use iris_core::settings::{
    DockStyle, FitWindowToVideoPreference, OsdAnchor, Side, SidebarRowDensity, WindowFrame,
};

use crate::ui::state::{
    AppearanceView, GeneralView, PlaybackView, PluginsView, SettingsSubView, SettingsTab,
    TracksView,
};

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
        SettingsTab::About => loc.pick("关于", "About"),
    }
}

pub(in crate::ui) const fn general_view_label(loc: UiLocale, view: GeneralView) -> &'static str {
    match view {
        GeneralView::Basic => loc.pick("基础设置", "Basic"),
        GeneralView::DataBackup => loc.pick("数据与备份", "Data & Backup"),
    }
}

pub(in crate::ui) const fn appearance_view_label(
    loc: UiLocale,
    view: AppearanceView,
) -> &'static str {
    match view {
        AppearanceView::ThemeFonts => loc.pick("主题与字体", "Theme & Fonts"),
        AppearanceView::LayoutOverlays => loc.pick("布局与悬浮层", "Layout & Overlays"),
        AppearanceView::Presets => loc.pick("工作区预设", "Presets"),
    }
}

pub(in crate::ui) const fn sub_view_label(
    loc: UiLocale,
    sub_view: SettingsSubView,
) -> &'static str {
    match sub_view {
        SettingsSubView::General(v) => general_view_label(loc, v),
        SettingsSubView::Appearance(v) => appearance_view_label(loc, v),
        SettingsSubView::Playback(v) => media::playback_view_label(loc, v),
        SettingsSubView::Tracks(v) => media::tracks_view_label(loc, v),
        SettingsSubView::Plugins(v) => workspace::plugins_view_label(loc, v),
    }
}

pub(in crate::ui) fn search_target_badge(
    loc: UiLocale,
    tab: SettingsTab,
    sub_view: Option<SettingsSubView>,
) -> String {
    let tab_lbl = tab_label(loc, tab);
    match sub_view {
        Some(sv) => format!("{tab_lbl} › {}", sub_view_label(loc, sv)),
        None => tab_lbl.to_owned(),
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
        sub_view: Some(SettingsSubView::General(GeneralView::Basic)),
        title_zh: "语言 / Language（界面显示语言）",
        title_en: "Language / 语言 (Interface Language)",
        keywords: "语言 界面 中文 英文 跟随系统 language locale chinese english system i18n",
    },
    SettingsSearchEntry {
        tab: SettingsTab::General,
        sub_view: Some(SettingsSubView::General(GeneralView::Basic)),
        title_zh: "启动窗口状态（继承上次状态 / 默认居中）",
        title_en: "Startup Window State (Restore Last / Default Centered)",
        keywords: "启动 窗口 尺寸 位置 居中 全屏 最大化 startup window size position centered fullscreen maximized remember",
    },
    SettingsSearchEntry {
        tab: SettingsTab::General,
        sub_view: Some(SettingsSubView::General(GeneralView::Basic)),
        title_zh: "隐私模式（不记录历史、隐藏记录与任务栏清理）",
        title_en: "Privacy Mode (Pause History, Hide Lists & Clear Taskbar)",
        keywords: "隐私 无痕 历史 最近 继续观看 任务栏 跳转列表 privacy incognito history recent taskbar jump list",
    },
    SettingsSearchEntry {
        tab: SettingsTab::General,
        sub_view: Some(SettingsSubView::General(GeneralView::Basic)),
        title_zh: "文件关联与默认播放器",
        title_en: "File Associations & Default Player",
        keywords: "文件关联 默认打开 默认播放器 关联 格式 association default app player",
    },
    SettingsSearchEntry {
        tab: SettingsTab::General,
        sub_view: Some(SettingsSubView::General(GeneralView::DataBackup)),
        title_zh: "配置备份与还原（导入 / 导出）",
        title_en: "Config Backup & Restore (Import / Export)",
        keywords: "备份 还原 导出 导入 迁移 书签 backup restore export import bundle profile bookmarks",
    },
    SettingsSearchEntry {
        tab: SettingsTab::General,
        sub_view: Some(SettingsSubView::General(GeneralView::DataBackup)),
        title_zh: "配置目录、日志与历史清理",
        title_en: "Config Folder, Logs & History Cleanup",
        keywords: "配置 日志 清除 清理 失效 最近 进度 data log recent progress history prune missing",
    },
    SettingsSearchEntry {
        tab: SettingsTab::Appearance,
        sub_view: Some(SettingsSubView::Appearance(AppearanceView::ThemeFonts)),
        title_zh: "色彩与面板主题",
        title_en: "Color & Panel Themes",
        keywords: "主题 皮肤 深色 浅色 配色 theme graphite oled studio glacier daylight paper",
    },
    SettingsSearchEntry {
        tab: SettingsTab::Appearance,
        sub_view: Some(SettingsSubView::Appearance(AppearanceView::ThemeFonts)),
        title_zh: "窗口（标准 / 无边框）与控制栏（贴底 / 悬浮胶囊）",
        title_en: "Window (Standard / Frameless) & Controls (Bottom Bar / Floating)",
        keywords: "窗口 边框 无边框 无框 标题栏 控制栏 贴底 悬浮 胶囊 window frame frameless borderless titlebar dock controls floating capsule",
    },
    SettingsSearchEntry {
        tab: SettingsTab::Appearance,
        sub_view: Some(SettingsSubView::Appearance(AppearanceView::ThemeFonts)),
        title_zh: "控制栏精修工具（逐帧步进与 A-B 循环）",
        title_en: "Dock Precision Controls (Frame-Step & A-B Loop)",
        keywords: "逐帧 上一帧 下一帧 ab A-B 循环 精修 工作台 控制栏 frame step loop precision dock",
    },
    SettingsSearchEntry {
        tab: SettingsTab::Appearance,
        sub_view: Some(SettingsSubView::Appearance(AppearanceView::ThemeFonts)),
        title_zh: "界面大小与自定义字体",
        title_en: "Interface Size & Custom Fonts",
        keywords: concat!(
            "字号 缩放 字体 等宽 界面大小 大小 ",
            "放大 缩小 size font scale mono ui"
        ),
    },
    SettingsSearchEntry {
        tab: SettingsTab::Appearance,
        sub_view: Some(SettingsSubView::Appearance(AppearanceView::LayoutOverlays)),
        title_zh: "窗口贴合视频比例（去黑边与等比缩放）",
        title_en: "Fit Window to Video Aspect Ratio",
        keywords: "贴合 窗口 比例 黑边 缩放 fit window video aspect ratio lock resize letterbox borderless",
    },
    SettingsSearchEntry {
        tab: SettingsTab::Appearance,
        sub_view: Some(SettingsSubView::Appearance(AppearanceView::LayoutOverlays)),
        title_zh: "侧栏停靠位置与自适应宽度",
        title_en: "Sidebar Dock Side & Responsive Width",
        keywords: "侧栏 目录 左侧 右侧 宽度 自动 响应 自适应 sidebar dock side width auto responsive",
    },
    SettingsSearchEntry {
        tab: SettingsTab::Appearance,
        sub_view: Some(SettingsSubView::Appearance(AppearanceView::LayoutOverlays)),
        title_zh: "侧栏列表行高与封面视图（大封面 2× / 紧凑 1×）",
        title_en: "Sidebar List Height & Cover View (Large Covers 2× / Compact 1×)",
        keywords: "侧栏 列表 行高 密度 封面 缩略图 紧凑 大封面 2x sidebar list row height density cover thumbnail compact comfortable",
    },
    SettingsSearchEntry {
        tab: SettingsTab::Appearance,
        sub_view: Some(SettingsSubView::Appearance(AppearanceView::LayoutOverlays)),
        title_zh: "OSD 提示位置与自动隐藏延迟",
        title_en: "OSD Position & Auto-Hide Delay",
        keywords: "osd 提示 全屏 悬浮 隐藏 光标 anchor hide fullscreen floating cursor delay",
    },
    SettingsSearchEntry {
        tab: SettingsTab::Appearance,
        sub_view: Some(SettingsSubView::Appearance(AppearanceView::Presets)),
        title_zh: "工作区预设与插件模式（保存 / 切换 / 管理）",
        title_en: "Workspace Presets & Plugin Modes (Save / Switch / Manage)",
        keywords: "预设 工作区 模式 场景 保存 切换 沉浸 精听 小窗 插件 preset workspace mode save switch cinema study compact plugin",
    },
    SettingsSearchEntry {
        tab: SettingsTab::Playback,
        sub_view: Some(SettingsSubView::Playback(PlaybackView::Video)),
        title_zh: "按文件夹跳过片头与片尾",
        title_en: "Skip Intro and Outro by Folder",
        keywords: "跳过片头 片尾 文件夹 秒数 片尾曲 片头曲 跳过开头 结尾 folder skip intro outro credits seconds",
    },
    SettingsSearchEntry {
        tab: SettingsTab::Playback,
        sub_view: Some(SettingsSubView::Playback(PlaybackView::Video)),
        title_zh: "播放模式、播完后行为与方向键跳转步长",
        title_en: "Playback Modes, End-of-File Behavior & Arrow Seek Step",
        keywords: "播放模式 播完 结束 自动连播 下一项 列表循环 单曲循环 随机循环 快进 快退 步长 eof loop repeat shuffle next pause seek step",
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
        keywords: "硬解 软解 去隔行 进度 倍速 截图 格式 png jpeg jpg webp hwdec deinterlace resume speed screenshot format",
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
        title_zh: "声道输出、音效均衡、音量增益与音频输出设备",
        title_en: "Audio Channels, EQ Presets, Volume Boost & Output Device",
        keywords: "音频 输出 设备 扬声器 耳机 声道 均衡 音量 增益 150 音调 audio device channels eq volume boost 150 pitch",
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
        keywords: "插件 已安装 详情 诊断 日志 配额 错误 扫描 数据源 删除 安全模式 工作台 故障 暂停 重试 生命周期 plugin installed wasm log quota safe mode workbench fault suspended retry telemetry",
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
        keywords: "审计 权限 能力 安全 章节 字幕 翻译 audit capability permissions security chapters subtitle translate",
    },
    SettingsSearchEntry {
        tab: SettingsTab::About,
        sub_view: None,
        title_zh: "软件版本与自动更新",
        title_en: "Software Version & Auto-Update",
        keywords: "更新 版本 自动更新 检查更新 发布 update version auto check release",
    },
    SettingsSearchEntry {
        tab: SettingsTab::About,
        sub_view: None,
        title_zh: "关于 Iris、GitHub 仓库与插件组织链接",
        title_en: "About Iris, GitHub Repository & Plugin Organization",
        keywords: "关于 仓库 组织 源码 链接 反馈 问题 安全 about github repo repository org iris-plugins releases issues security",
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
        UiLocale::ZhHans => format!("已暂停写入 {names}"),
        UiLocale::En => format!("Writes paused for {names}"),
    }
}

pub(in crate::ui) const fn write_blocked_desc(loc: UiLocale) -> &'static str {
    loc.pick(
        "无法安全读取或恢复这些配置。请先备份并检查原件，修复后重启 Iris。",
        "Iris could not safely read or restore this configuration. Back up and check the files, then restart Iris after correcting the problem.",
    )
}

pub(in crate::ui) const fn retry_settings_save(loc: UiLocale) -> &'static str {
    loc.pick("重试保存", "Retry Save")
}

pub(in crate::ui) const fn settings_saved(loc: UiLocale) -> &'static str {
    loc.pick("设置已保存", "Settings saved")
}

pub(in crate::ui) const fn settings_not_saved(loc: UiLocale) -> &'static str {
    loc.pick(
        "设置已在本次使用中生效，但未能保存到 settings.conf。请检查可用空间和写入权限。",
        "Changes are active for this session. Iris could not save settings.conf. Check free space and write permissions.",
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

pub(in crate::ui) const fn language_row_desc(loc: UiLocale, is_macos: bool) -> &'static str {
    if is_macos {
        loc.pick(
            "切换应用界面与原生菜单语言，实时生效无需重启",
            "Switch interface and native menu language live without restarting",
        )
    } else {
        loc.pick(
            "切换应用界面语言，实时生效无需重启",
            "Switch interface language live without restarting",
        )
    }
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

pub(in crate::ui) const fn window_layout_section_title(loc: UiLocale) -> &'static str {
    loc.pick("窗口与控制栏", "Window & Controls")
}

pub(in crate::ui) const fn window_layout_section_hint(loc: UiLocale) -> &'static str {
    loc.pick(
        "无边框播放时，将指针移到顶部可显示工具栏，拖动画面可移动窗口。展开停靠侧栏后，工具栏保持显示。",
        "In frameless playback, move to the top to show the toolbar or drag the picture to move the window. The toolbar stays visible with a docked sidebar.",
    )
}

pub(in crate::ui) const fn window_frame_label(loc: UiLocale) -> &'static str {
    loc.pick("窗口", "Window")
}

pub(in crate::ui) const fn dock_style_label(loc: UiLocale) -> &'static str {
    loc.pick("控制栏", "Controls")
}

pub(in crate::ui) const fn dock_precision_controls_label(loc: UiLocale) -> &'static str {
    loc.pick("控制栏精修工具", "Dock Precision Controls")
}

pub(in crate::ui) const fn dock_precision_controls_hint(loc: UiLocale) -> &'static str {
    loc.pick(
        "在底部控制栏显示逐帧步进（-1f / +1f）与 A-B 循环按钮",
        "Show frame-step (-1f / +1f) and A-B loop buttons on the dock",
    )
}

pub(in crate::ui) const fn window_frame_options(loc: UiLocale) -> [(&'static str, WindowFrame); 2] {
    [
        (loc.pick("标准", "Standard"), WindowFrame::Standard),
        (loc.pick("无边框", "Frameless"), WindowFrame::Frameless),
    ]
}

pub(in crate::ui) const fn dock_style_options(loc: UiLocale) -> [(&'static str, DockStyle); 2] {
    [
        (loc.pick("贴底", "Bottom Bar"), DockStyle::Standard),
        (loc.pick("悬浮胶囊", "Floating"), DockStyle::Floating),
    ]
}

pub(in crate::ui) fn ui_size_detail(loc: UiLocale, text: f32, icon: f32) -> String {
    format!(
        "{} · {} {text} px · {} {icon} px",
        ui_size_hint(loc),
        loc.pick("正文", "Text"),
        loc.pick("图标", "Icons")
    )
}

pub(in crate::ui) const fn ui_size_title(loc: UiLocale) -> &'static str {
    loc.pick("界面大小", "Interface Size")
}

pub(in crate::ui) const fn ui_size_hint(loc: UiLocale) -> &'static str {
    loc.pick(
        "文字、图标和按钮一起变，不影响画面和字幕",
        "Text, icons and buttons resize together; video and subtitles stay unchanged",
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
        "默认随窗口宽度自适应；可拖拽侧栏边缘手动调节，双击分隔边恢复自动",
        "Adapts automatically to window width; drag the sidebar edge to customize, or double-click the resize handle to restore Auto",
    )
}

pub(in crate::ui) const fn sidebar_width_auto_label(loc: UiLocale) -> &'static str {
    loc.pick("自动", "Auto")
}

pub(in crate::ui) const fn sidebar_row_density_title(loc: UiLocale) -> &'static str {
    loc.pick("侧栏列表行高", "Sidebar List Height")
}

pub(in crate::ui) const fn sidebar_row_density_hint(loc: UiLocale) -> &'static str {
    loc.pick(
        "在 2× 大封面视图（16:9 缩略图与双行标题）与 1× 紧凑单行列表之间切换",
        "Switch between 2× large cover rows (16:9 thumbnails and 2-line titles) and 1× compact single-line rows",
    )
}

pub(in crate::ui) const fn sidebar_row_density_options(
    loc: UiLocale,
) -> [(&'static str, SidebarRowDensity); 2] {
    [
        (
            loc.pick("大封面 (2×)", "Large Covers (2×)"),
            SidebarRowDensity::Comfortable,
        ),
        (
            loc.pick("紧凑 (1×)", "Compact (1×)"),
            SidebarRowDensity::Compact,
        ),
    ]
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

pub(in crate::ui) const fn privacy_mode_title(loc: UiLocale) -> &'static str {
    loc.pick("隐私模式", "Privacy Mode")
}

pub(in crate::ui) const fn privacy_mode_hint(loc: UiLocale) -> &'static str {
    loc.pick(
        "开启后不再记录最近打开与播放进度，隐藏欢迎页及侧栏中的历史记录，并清理系统任务栏 / 最近文档列表（不会删除既有历史文件）",
        "Pause recording recent items and playback progress, hide history lists in the welcome screen and sidebar, and clear OS taskbar / recent documents (keeps existing saved records intact)",
    )
}

pub(in crate::ui) const fn privacy_mode_options(loc: UiLocale) -> [(&'static str, bool); 2] {
    [
        (loc.pick("开启", "On"), true),
        (loc.pick("关闭", "Off"), false),
    ]
}

pub(in crate::ui) const fn clear_recent_and_taskbar_btn(loc: UiLocale) -> &'static str {
    loc.pick("清除最近播放与任务栏记录", "Clear Recent & Taskbar History")
}

pub(in crate::ui) const fn recent_history_cleared(loc: UiLocale) -> &'static str {
    loc.pick(
        "已清空最近播放记录，并已请求系统清理最近项目。",
        "Cleared recent items in Iris and asked the system to clear its list.",
    )
}

pub(in crate::ui) const fn recent_history_clear_error(
    loc: UiLocale,
    kind: std::io::ErrorKind,
) -> &'static str {
    match kind {
        std::io::ErrorKind::InvalidData => loc.pick(
            "未清空最近播放记录。记录文件受保护，请检查 recent.tsv 和 recent_uris.tsv。",
            "Iris could not clear protected history. Check recent.tsv and recent_uris.tsv.",
        ),
        std::io::ErrorKind::WouldBlock => loc.pick(
            "最近播放记录正忙，未能清空。请稍后重试。",
            "Recent history is busy. Try clearing it again shortly.",
        ),
        _ => loc.pick(
            "未能清空最近播放记录，请检查磁盘空间和文件权限。",
            "Could not clear recent history. Check disk space and file permissions.",
        ),
    }
}

pub(in crate::ui) const fn fit_window_to_video_title(loc: UiLocale) -> &'static str {
    loc.pick("窗口贴合视频", "Fit Window to Video")
}

pub(in crate::ui) const fn fit_window_to_video_hint(loc: UiLocale) -> &'static str {
    loc.pick(
        "窗口模式下按视频比例调整尺寸并在拖边缩放时保持比例（仅视频；展开侧栏浏览时自动暂停）",
        "Match windowed frame to video aspect ratio and lock proportion while resizing (video only; paused while sidebar is open)",
    )
}

pub(in crate::ui) const fn fit_window_to_video_options(
    loc: UiLocale,
) -> [(&'static str, FitWindowToVideoPreference); 2] {
    [
        (loc.pick("开启", "On"), FitWindowToVideoPreference::On),
        (loc.pick("关闭", "Off"), FitWindowToVideoPreference::Off),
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
        "鼠标静止多久后自动隐藏播放控制栏与光标",
        "Idle delay before auto-hiding the playback controls and cursor",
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

pub(in crate::ui) const fn config_paths_section_label(loc: UiLocale) -> &'static str {
    loc.pick("配置与日志路径", "Config & Log Paths")
}

pub(in crate::ui) const fn history_cleanup_section_label(loc: UiLocale) -> &'static str {
    loc.pick("历史清理", "History Cleanup")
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

pub(in crate::ui) fn log_write_notice(
    loc: UiLocale,
    status: Option<iris_core::logging::LogWriteStatus>,
) -> Option<String> {
    let Some(status) = status else {
        return Some(
            loc.pick(
                "未能打开日志文件，请检查目录权限并重启 Iris。",
                "Could not open the log file. Check folder permissions and restart Iris.",
            )
            .to_owned(),
        );
    };
    let count = status.failures;
    if count == 0 {
        return None;
    }
    Some(match loc {
        UiLocale::ZhHans if status.last_write_failed => {
            format!("本次运行写入失败 {count} 次，请检查磁盘空间和目录权限。")
        }
        UiLocale::ZhHans => format!("写入已恢复。本次运行有 {count} 次写入失败。"),
        UiLocale::En => {
            let writes = if count == 1 { "write" } else { "writes" };
            let summary = format!("{count} {writes} failed this session.");
            if status.last_write_failed {
                format!("{summary} Check free disk space and folder permissions.")
            } else {
                format!("Writing resumed. {summary}")
            }
        }
    })
}

pub(in crate::ui) const fn recent_history_title(loc: UiLocale) -> &'static str {
    loc.pick("最近打开记录", "Recent History")
}

pub(in crate::ui) const fn recent_history_hint(loc: UiLocale) -> &'static str {
    loc.pick(
        "管理欢迎页、侧栏「继续观看」与系统任务栏 / 最近文档中的历史记录，支持清理失效本地条目或全部清除",
        "Manage recent items shown on the welcome screen, Continue Watching sidebar, and OS taskbar / recent documents; prune missing local files or clear all",
    )
}

pub(in crate::ui) const fn prune_missing_btn(loc: UiLocale) -> &'static str {
    loc.pick("清理失效", "Prune Missing")
}

pub(in crate::ui) fn pruned_missing_toast(loc: UiLocale, count: usize) -> String {
    if count == 0 {
        loc.pick(
            "未发现失效的本地媒体记录",
            "No missing local media records found",
        )
        .to_owned()
    } else {
        match loc {
            UiLocale::ZhHans => format!("已清理 {count} 条失效的本地媒体记录"),
            UiLocale::En => format!("Pruned {count} missing local record(s)"),
        }
    }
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
    use iris_core::settings::AutoUpdateMode;

    use super::{
        AppearanceView, GeneralView, LANGUAGE_ROW_TITLE, SETTINGS_SEARCH_INDEX, SettingsSubView,
        appearance_view_label, auto_update_options, auto_update_policy_hint,
        config_paths_section_label, dock_precision_controls_hint, dock_precision_controls_label,
        dock_style_options, fit_window_to_video_hint, fit_window_to_video_options,
        general_view_label, history_cleanup_section_label, language_row_desc,
        locale_switched_toast, media, osd_anchor_options, prune_missing_btn, pruned_missing_toast,
        search_target_badge, side_options, sidebar_row_density_hint, sidebar_row_density_options,
        sidebar_row_density_title, sidebar_width_auto_label, sidebar_width_hint, sub_view_label,
        tab_label, update_idle_desc, window_frame_options, window_startup_copy,
        window_startup_options, workspace,
    };
    use crate::ui::settings::SETTINGS_TABS;
    use crate::ui::state::SettingsTab;

    fn has_cjk(s: &str) -> bool {
        s.chars()
            .any(|c| matches!(c, '\u{3400}'..='\u{4DBF}' | '\u{4E00}'..='\u{9FFF}' | '\u{F900}'..='\u{FAFF}'))
    }

    #[test]
    fn settings_tabs_and_search_index_are_bilingual_and_complete() {
        assert_eq!(SETTINGS_TABS.len(), 7);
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
        assert!(
            SETTINGS_SEARCH_INDEX
                .iter()
                .any(|e| { e.keywords.contains("frameless") && e.keywords.contains("无边框") })
        );
        for entry in SETTINGS_SEARCH_INDEX {
            assert!(!entry.title_zh.trim().is_empty());
            assert!(!entry.title_en.trim().is_empty());
            assert!(!entry.keywords.trim().is_empty());
            assert!(
                !entry.title_zh.contains("首启展开") && !entry.title_zh.contains("窗口置顶"),
                "removed live toggle leaked into search index: {}",
                entry.title_zh
            );
            assert!(
                !entry.title_en.contains("Always on Top")
                    && !entry.title_en.contains("Show Docked Sidebar"),
                "removed live toggle leaked into EN search index: {}",
                entry.title_en
            );
            let badge_en = search_target_badge(UiLocale::En, entry.tab, entry.sub_view);
            assert!(!badge_en.is_empty() && !has_cjk(&badge_en));
            if entry.sub_view.is_some() {
                assert!(badge_en.contains(" › "));
            }
        }
        for view in [GeneralView::Basic, GeneralView::DataBackup] {
            let zh = general_view_label(UiLocale::ZhHans, view);
            let en = general_view_label(UiLocale::En, view);
            assert!(!zh.is_empty() && !en.is_empty() && zh != en && !has_cjk(en));
            assert_eq!(
                sub_view_label(UiLocale::En, SettingsSubView::General(view)),
                en
            );
            assert!(
                SETTINGS_SEARCH_INDEX
                    .iter()
                    .any(|e| e.sub_view == Some(SettingsSubView::General(view))),
                "missing search target for {view:?}"
            );
        }
        for view in [
            AppearanceView::ThemeFonts,
            AppearanceView::LayoutOverlays,
            AppearanceView::Presets,
        ] {
            let zh = appearance_view_label(UiLocale::ZhHans, view);
            let en = appearance_view_label(UiLocale::En, view);
            assert!(!zh.is_empty() && !en.is_empty() && zh != en && !has_cjk(en));
            assert_eq!(
                sub_view_label(UiLocale::En, SettingsSubView::Appearance(view)),
                en
            );
            assert!(
                SETTINGS_SEARCH_INDEX
                    .iter()
                    .any(|e| e.sub_view == Some(SettingsSubView::Appearance(view))),
                "missing search target for {view:?}"
            );
        }
        assert_eq!(
            search_target_badge(UiLocale::En, SettingsTab::Shortcuts, None),
            tab_label(UiLocale::En, SettingsTab::Shortcuts)
        );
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
        for lbl in auto_update_options(UiLocale::En)
            .into_iter()
            .map(|(l, _)| l)
            .chain(
                window_frame_options(UiLocale::En)
                    .into_iter()
                    .map(|(l, _)| l),
            )
            .chain(dock_style_options(UiLocale::En).into_iter().map(|(l, _)| l))
            .chain(
                fit_window_to_video_options(UiLocale::En)
                    .into_iter()
                    .map(|(l, _)| l),
            )
            .chain(side_options(UiLocale::En).into_iter().map(|(l, _)| l))
            .chain(
                sidebar_row_density_options(UiLocale::En)
                    .into_iter()
                    .map(|(l, _)| l),
            )
            .chain(osd_anchor_options(UiLocale::En).into_iter().map(|(l, _)| l))
            .chain(
                window_startup_options(UiLocale::En)
                    .into_iter()
                    .map(|(l, _)| l),
            )
            .chain(
                super::privacy_mode_options(UiLocale::En)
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
            let lang_en = language_row_desc(UiLocale::En, is_macos);
            let lang_zh = language_row_desc(UiLocale::ZhHans, is_macos);
            assert!(!lang_en.is_empty() && !has_cjk(lang_en) && !lang_zh.is_empty());
            let upd_en = auto_update_policy_hint(UiLocale::En, is_macos);
            let upd_zh = auto_update_policy_hint(UiLocale::ZhHans, is_macos);
            assert!(!upd_en.is_empty() && !has_cjk(upd_en) && !upd_zh.is_empty());
            let shot_en = media::screenshot_dir_desc(UiLocale::En, "", is_macos);
            let shot_zh = media::screenshot_dir_desc(UiLocale::ZhHans, "", is_macos);
            assert!(!shot_en.is_empty() && !has_cjk(&shot_en) && !shot_zh.is_empty());
            let (wheel_t, wheel_h) = media::ctrl_wheel_copy(UiLocale::En, is_macos);
            assert!(!wheel_t.is_empty() && !has_cjk(wheel_t));
            assert!(!wheel_h.is_empty() && !has_cjk(wheel_h));
            if is_macos {
                assert!(ph.contains("⌘P"));
                assert!(lang_en.contains("native menu"));
                assert!(upd_en.contains("macOS"));
                assert!(shot_en.contains("Desktop") && !shot_en.contains("Pictures"));
                assert!(wheel_t.contains('⌘') && !wheel_t.contains("Ctrl"));
            } else {
                assert!(ph.contains("Ctrl+P") && !ph.contains('⌘'));
                assert!(!lang_en.contains("native menu"));
                assert!(!upd_en.contains("macOS") && !upd_zh.contains("xattr"));
                assert!(shot_en.contains("Pictures") && !shot_en.contains("Desktop"));
                assert!(wheel_t.contains("Ctrl") && !wheel_t.contains('⌘'));
            }
        }
        for en in [
            media::video_playback_section(UiLocale::En),
            media::video_decoding_section(UiLocale::En),
            media::video_screenshots_section(UiLocale::En),
            config_paths_section_label(UiLocale::En),
            history_cleanup_section_label(UiLocale::En),
            prune_missing_btn(UiLocale::En),
            sidebar_width_hint(UiLocale::En),
            sidebar_width_auto_label(UiLocale::En),
            sidebar_row_density_title(UiLocale::En),
            sidebar_row_density_hint(UiLocale::En),
            fit_window_to_video_hint(UiLocale::En),
            dock_precision_controls_label(UiLocale::En),
            dock_precision_controls_hint(UiLocale::En),
            workspace::shortcut_filter_all(UiLocale::En),
            workspace::plugin_dir_fetching_btn(UiLocale::En),
        ] {
            assert!(!en.is_empty() && !has_cjk(en), "CJK in EN label: {en}");
        }
        assert!(!fit_window_to_video_hint(UiLocale::En).contains("Minimal"));
        assert!(!fit_window_to_video_hint(UiLocale::ZhHans).contains("极简"));
        for s in [
            pruned_missing_toast(UiLocale::En, 0),
            pruned_missing_toast(UiLocale::En, 2),
            workspace::shortcut_filter_modified(UiLocale::En, 0),
            workspace::shortcut_filter_modified(UiLocale::En, 3),
            workspace::plugin_gh_release_label("v1.0.0"),
        ] {
            assert!(!s.is_empty() && !has_cjk(&s), "CJK in EN string: {s}");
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

        // Issue #269: Safe Mode, RuntimeState, FaultSuspended, Custom Workbench,
        // Subtitle transfer consent, and Lifecycle telemetry bilingual parity.
        let new_static_pairs: &[(&str, &str)] = &[
            (
                workspace::safe_mode_pill_label(UiLocale::ZhHans),
                workspace::safe_mode_pill_label(UiLocale::En),
            ),
            (
                workspace::safe_mode_manage_plugins_btn(UiLocale::ZhHans),
                workspace::safe_mode_manage_plugins_btn(UiLocale::En),
            ),
            (
                workspace::safe_mode_banner_title(UiLocale::ZhHans),
                workspace::safe_mode_banner_title(UiLocale::En),
            ),
            (
                workspace::safe_mode_banner_desc(UiLocale::ZhHans),
                workspace::safe_mode_banner_desc(UiLocale::En),
            ),
            (
                workspace::safe_mode_relaunch_normal_btn(UiLocale::ZhHans),
                workspace::safe_mode_relaunch_normal_btn(UiLocale::En),
            ),
            (
                workspace::safe_mode_inventory_heading(UiLocale::ZhHans),
                workspace::safe_mode_inventory_heading(UiLocale::En),
            ),
            (
                workspace::safe_mode_inventory_empty(UiLocale::ZhHans),
                workspace::safe_mode_inventory_empty(UiLocale::En),
            ),
            (
                workspace::safe_mode_corrupt_title(UiLocale::ZhHans),
                workspace::safe_mode_corrupt_title(UiLocale::En),
            ),
            (
                workspace::safe_mode_corrupt_desc(UiLocale::ZhHans),
                workspace::safe_mode_corrupt_desc(UiLocale::En),
            ),
            (
                workspace::safe_mode_skipped_badge(UiLocale::ZhHans),
                workspace::safe_mode_skipped_badge(UiLocale::En),
            ),
            (
                workspace::safe_mode_disabled_next_badge(UiLocale::ZhHans),
                workspace::safe_mode_disabled_next_badge(UiLocale::En),
            ),
            (
                workspace::safe_mode_disable_btn(UiLocale::ZhHans),
                workspace::safe_mode_disable_btn(UiLocale::En),
            ),
            (
                workspace::safe_mode_already_disabled_btn(UiLocale::ZhHans),
                workspace::safe_mode_already_disabled_btn(UiLocale::En),
            ),
            (
                workspace::safe_mode_uninstall_btn(UiLocale::ZhHans),
                workspace::safe_mode_uninstall_btn(UiLocale::En),
            ),
            (
                workspace::safe_mode_uninstall_confirm_btn(UiLocale::ZhHans),
                workspace::safe_mode_uninstall_confirm_btn(UiLocale::En),
            ),
            (
                workspace::safe_mode_pending_first_use_badge(UiLocale::ZhHans),
                workspace::safe_mode_pending_first_use_badge(UiLocale::En),
            ),
            (
                workspace::safe_mode_official_readonly_note(UiLocale::ZhHans),
                workspace::safe_mode_official_readonly_note(UiLocale::En),
            ),
            (
                workspace::plugin_fault_suspended_badge(UiLocale::ZhHans),
                workspace::plugin_fault_suspended_badge(UiLocale::En),
            ),
            (
                workspace::plugin_security_blocked_badge(UiLocale::ZhHans),
                workspace::plugin_security_blocked_badge(UiLocale::En),
            ),
            (
                workspace::plugin_auto_paused_badge(UiLocale::ZhHans),
                workspace::plugin_auto_paused_badge(UiLocale::En),
            ),
            (
                workspace::plugin_retry_version_btn(UiLocale::ZhHans),
                workspace::plugin_retry_version_btn(UiLocale::En),
            ),
            (
                workspace::plugin_auto_paused_title(UiLocale::ZhHans),
                workspace::plugin_auto_paused_title(UiLocale::En),
            ),
            (
                workspace::plugin_auto_paused_desc(UiLocale::ZhHans),
                workspace::plugin_auto_paused_desc(UiLocale::En),
            ),
            (
                workspace::plugin_workbench_kind_label(UiLocale::ZhHans),
                workspace::plugin_workbench_kind_label(UiLocale::En),
            ),
            (
                workspace::plugin_workbench_active_badge(UiLocale::ZhHans),
                workspace::plugin_workbench_active_badge(UiLocale::En),
            ),
            (
                workspace::plugin_workbench_switch_btn(UiLocale::ZhHans),
                workspace::plugin_workbench_switch_btn(UiLocale::En),
            ),
            (
                workspace::plugin_workbench_exit_btn(UiLocale::ZhHans),
                workspace::plugin_workbench_exit_btn(UiLocale::En),
            ),
            (
                workspace::workbench_consent_title(UiLocale::ZhHans),
                workspace::workbench_consent_title(UiLocale::En),
            ),
            (
                workspace::workbench_consent_confirm_btn(UiLocale::ZhHans),
                workspace::workbench_consent_confirm_btn(UiLocale::En),
            ),
            (
                workspace::workbench_consent_cancel_btn(UiLocale::ZhHans),
                workspace::workbench_consent_cancel_btn(UiLocale::En),
            ),
            (
                workspace::subtitle_transfer_consent_title(UiLocale::ZhHans),
                workspace::subtitle_transfer_consent_title(UiLocale::En),
            ),
            (
                workspace::subtitle_transfer_confirm_btn(UiLocale::ZhHans),
                workspace::subtitle_transfer_confirm_btn(UiLocale::En),
            ),
            (
                workspace::subtitle_transfer_cancel_btn(UiLocale::ZhHans),
                workspace::subtitle_transfer_cancel_btn(UiLocale::En),
            ),
            (
                workspace::audit_extended_heading(UiLocale::ZhHans),
                workspace::audit_extended_heading(UiLocale::En),
            ),
            (
                workspace::audit_read_chapters_label(UiLocale::ZhHans),
                workspace::audit_read_chapters_label(UiLocale::En),
            ),
            (
                workspace::audit_subtitle_translate_label(UiLocale::ZhHans),
                workspace::audit_subtitle_translate_label(UiLocale::En),
            ),
            (
                workspace::diag_lifecycle_heading(UiLocale::ZhHans),
                workspace::diag_lifecycle_heading(UiLocale::En),
            ),
            (
                workspace::diag_lifecycle_safe_mode_badge(UiLocale::ZhHans, true),
                workspace::diag_lifecycle_safe_mode_badge(UiLocale::En, true),
            ),
            (
                workspace::diag_lifecycle_safe_mode_badge(UiLocale::ZhHans, false),
                workspace::diag_lifecycle_safe_mode_badge(UiLocale::En, false),
            ),
            (
                workspace::diag_metric_discovered(UiLocale::ZhHans),
                workspace::diag_metric_discovered(UiLocale::En),
            ),
            (
                workspace::diag_metric_manifest_reads(UiLocale::ZhHans),
                workspace::diag_metric_manifest_reads(UiLocale::En),
            ),
            (
                workspace::diag_metric_wasm_compiles(UiLocale::ZhHans),
                workspace::diag_metric_wasm_compiles(UiLocale::En),
            ),
            (
                workspace::diag_metric_cache_hits(UiLocale::ZhHans),
                workspace::diag_metric_cache_hits(UiLocale::En),
            ),
            (
                workspace::diag_metric_instantiations(UiLocale::ZhHans),
                workspace::diag_metric_instantiations(UiLocale::En),
            ),
            (
                workspace::diag_metric_guest_calls(UiLocale::ZhHans),
                workspace::diag_metric_guest_calls(UiLocale::En),
            ),
            (
                workspace::diag_metric_active_instances(UiLocale::ZhHans),
                workspace::diag_metric_active_instances(UiLocale::En),
            ),
            (
                workspace::diag_metric_standby_instances(UiLocale::ZhHans),
                workspace::diag_metric_standby_instances(UiLocale::En),
            ),
        ];
        for &(zh, en) in new_static_pairs {
            assert!(!zh.is_empty() && !en.is_empty() && zh != en);
            assert!(!has_cjk(en), "unexpected CJK in EN string: {en}");
        }

        for reason in [
            iris_app::SafeModeReason::CliFlag,
            iris_app::SafeModeReason::ShiftKey,
            iris_app::SafeModeReason::CrashLoopPrompt,
        ] {
            let zh = workspace::safe_mode_reason_badge(UiLocale::ZhHans, reason);
            let en = workspace::safe_mode_reason_badge(UiLocale::En, reason);
            assert!(!zh.is_empty() && !en.is_empty() && !has_cjk(en));
        }

        let states = [
            iris_app::RuntimeState::DeclarativeApplied,
            iris_app::RuntimeState::Dormant,
            iris_app::RuntimeState::Loading,
            iris_app::RuntimeState::Running {
                reasons: vec![
                    iris_app::RuntimeReason::Streaming(2),
                    iris_app::RuntimeReason::ActiveUi(1),
                    iris_app::RuntimeReason::InFlightRequests(3),
                    iris_app::RuntimeReason::BackgroundTasks(1),
                ],
            },
            iris_app::RuntimeState::Standby { since_ms: 1000 },
            iris_app::RuntimeState::FaultSuspended {
                consecutive_init_failures: 2,
                last_error: Some(-1),
            },
            iris_app::RuntimeState::SecurityBlocked {
                code: iris_api::v2::ErrorCode::Denied,
            },
            iris_app::RuntimeState::Disabled,
        ];
        for st in &states {
            let b_zh = workspace::plugin_runtime_state_badge(UiLocale::ZhHans, st);
            let b_en = workspace::plugin_runtime_state_badge(UiLocale::En, st);
            assert!(!b_zh.is_empty() && !b_en.is_empty() && !has_cjk(b_en));
            let d_zh = workspace::plugin_runtime_state_detail(UiLocale::ZhHans, st);
            let d_en = workspace::plugin_runtime_state_detail(UiLocale::En, st);
            assert!(!d_zh.is_empty() && !d_en.is_empty() && !has_cjk(&d_en));
        }

        for s in [
            workspace::plugin_fault_suspended_title(UiLocale::En, "0.2.0", 2),
            workspace::plugin_fault_suspended_desc(UiLocale::En, "0.2.0"),
            workspace::plugin_retry_started_toast(UiLocale::En, "Demo"),
            workspace::plugin_workbench_desc(UiLocale::En, false, 1, true),
            workspace::plugin_workbench_desc(UiLocale::En, true, 0, true),
            workspace::workbench_consent_desc(UiLocale::En, "Amber Dial"),
            workspace::workbench_exit_reason_notice(
                UiLocale::En,
                &iris_app::WorkbenchExitReason::UserExit,
            ),
            workspace::workbench_exit_reason_notice(
                UiLocale::En,
                &iris_app::WorkbenchExitReason::FatalFault("trap".into()),
            ),
            workspace::safe_mode_inventory_summary(UiLocale::En, 3, 1),
            workspace::safe_mode_record_corrupt_badge(UiLocale::En, "I/O error"),
            workspace::safe_mode_disabled_toast(UiLocale::En, "Demo"),
            workspace::safe_mode_uninstalled_toast(UiLocale::En, "Demo"),
            workspace::subtitle_transfer_consent_local_desc(UiLocale::En, "Sub", "Track 1"),
            workspace::subtitle_transfer_consent_hosted_desc(
                UiLocale::En,
                "Sub",
                "Track 1",
                "https://api.example.com/translate",
            ),
            workspace::plugin_sources_desc(UiLocale::En, 0, 2),
            workspace::plugin_sources_summary_more(UiLocale::En, 3),
        ] {
            assert!(!s.is_empty() && !has_cjk(&s), "CJK in EN string: {s}");
        }
    }
}
