//! Centralized bilingual (`zh-Hans` / `en`) copy for the 7-tab Settings modal,
//! global settings search index, General tab, Appearance tab, and About tab.

pub(in crate::ui) mod account;
pub(in crate::ui) mod backup;
pub(in crate::ui) mod media;
mod system;
pub(in crate::ui) mod workspace;

pub(in crate::ui) use system::*;

use iris_core::locale::{AppLocale, UiLocale};
use iris_core::settings::{
    DockStyle, FitWindowToVideoPreference, FullscreenClock, OpenWindowSize, OsdAnchor, Side,
    SidebarRowDensity, TimelineVisibility, WindowFrame,
};

use crate::ui::state::{
    AppearanceView, GeneralView, PlaybackView, PluginsView, SettingsSubView, SettingsTab,
    TracksView,
};

/// Bilingual title so users can always locate the language switcher even in an unfamiliar language.
pub(in crate::ui) const LANGUAGE_ROW_TITLE: &str = "语言 / Language";

l10n! {
    pub(in crate::ui), {
        modal_title => ("设置", "Settings");
        search_placeholder => ("搜索设置…", "Search settings…");
    }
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
        GeneralView::Account => loc.pick("账号与诊断", "Account & diagnostics"),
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

macro_rules! search_entries {
    ($( ($tab:expr, $sv:expr, $zh:expr, $en:expr, $kw:expr) ),+ $(,)?) => {
        &[
            $(
                SettingsSearchEntry {
                    tab: $tab,
                    sub_view: $sv,
                    title_zh: $zh,
                    title_en: $en,
                    keywords: $kw,
                },
            )+
        ]
    };
}

pub(in crate::ui) const SETTINGS_SEARCH_INDEX: &[SettingsSearchEntry] = {
    use SettingsSubView as Sv;
    use SettingsTab::*;
    search_entries![
        (
            General,
            Some(Sv::General(GeneralView::Basic)),
            "语言 / Language（界面显示语言）",
            "Language / 语言 (Interface Language)",
            "语言 界面 中文 英文 跟随系统 language locale chinese english system i18n"
        ),
        (
            General,
            Some(Sv::General(GeneralView::Basic)),
            "启动窗口状态（继承上次状态 / 默认居中）",
            "Startup Window State (Restore Last / Default Centered)",
            "启动 窗口 尺寸 位置 居中 全屏 最大化 startup window size position centered fullscreen maximized remember"
        ),
        (
            General,
            Some(Sv::General(GeneralView::Basic)),
            "隐私模式（不记录历史、隐藏记录与任务栏清理）",
            "Privacy Mode (Pause History, Hide Lists & Clear Taskbar)",
            "隐私 无痕 历史 最近 继续观看 任务栏 跳转列表 privacy incognito history recent taskbar jump list"
        ),
        (
            General,
            Some(Sv::General(GeneralView::Basic)),
            "文件关联与默认播放器",
            "File Associations & Default Player",
            "文件关联 默认打开 默认播放器 关联 格式 association default app player"
        ),
        (
            General,
            Some(Sv::General(GeneralView::Basic)),
            "系统视频缩略图",
            "System Video Thumbnails",
            "缩略图 视频 资源管理器 访达 explorer finder quick look thumbnails"
        ),
        (
            General,
            Some(Sv::General(GeneralView::Account)),
            "登录、绑定账号与私有插件",
            "Sign in, link accounts and install private plugins",
            "登录 登陆 绑定 退出 账户 账号 私有 插件 google github login link sign out private plugins"
        ),
        (
            General,
            Some(Sv::General(GeneralView::Account)),
            "遥测与错误摘要",
            "Telemetry and error summaries",
            "隐私 遥测 统计 使用 错误 日志 上传 诊断 privacy telemetry usage error logs diagnostics"
        ),
        (
            General,
            Some(Sv::General(GeneralView::DataBackup)),
            "配置备份与还原（导入 / 导出）",
            "Config Backup & Restore (Import / Export)",
            "备份 还原 导出 导入 迁移 书签 backup restore export import bundle profile bookmarks"
        ),
        (
            General,
            Some(Sv::General(GeneralView::DataBackup)),
            "配置目录、便携模式、日志与历史清理",
            "Config Folder, Portable Mode, Logs & History Cleanup",
            "配置 便携 便携版 便携模式 继承 导入 默认目录 portable_data u盘 日志 清除 清理 失效 最近 进度 portable usb import standard default data log recent progress history prune missing"
        ),
        (
            Appearance,
            Some(Sv::Appearance(AppearanceView::ThemeFonts)),
            "色彩与面板主题",
            "Color & Panel Themes",
            "主题 皮肤 深色 浅色 配色 theme graphite oled studio glacier daylight paper"
        ),
        (
            Appearance,
            Some(Sv::Appearance(AppearanceView::ThemeFonts)),
            "窗口（标准 / 无边框）与控制栏（贴底 / 悬浮胶囊）",
            "Window (Standard / Frameless) & Controls (Bottom Bar / Floating)",
            "窗口 边框 无边框 无框 标题栏 控制栏 贴底 悬浮 胶囊 window frame frameless borderless titlebar dock controls floating capsule"
        ),
        (
            Appearance,
            Some(Sv::Appearance(AppearanceView::ThemeFonts)),
            "控制栏精修工具（逐帧步进与 A-B 循环）",
            "Dock Precision Controls (Frame-Step & A-B Loop)",
            "逐帧 上一帧 下一帧 ab A-B 循环 精修 工作台 控制栏 frame step loop precision dock"
        ),
        (
            Appearance,
            Some(Sv::Appearance(AppearanceView::ThemeFonts)),
            "进度条显示（悬停 / 始终 / 隐藏）",
            "Timeline Visibility (On Hover / Always / Never)",
            "进度条 时间轴 显示 隐藏 悬停 常驻 timeline progress seekbar show hide hover always never"
        ),
        (
            Appearance,
            Some(Sv::Appearance(AppearanceView::ThemeFonts)),
            "界面大小与自定义字体",
            "Interface Size & Custom Fonts",
            "字号 缩放 字体 等宽 界面大小 大小 放大 缩小 size font scale mono ui"
        ),
        (
            Appearance,
            Some(Sv::Appearance(AppearanceView::LayoutOverlays)),
            "窗口贴合视频比例（去黑边与等比缩放）",
            "Fit Window to Video Aspect Ratio",
            "贴合 窗口 比例 黑边 缩放 fit window video aspect ratio lock resize letterbox borderless"
        ),
        (
            Appearance,
            Some(Sv::Appearance(AppearanceView::LayoutOverlays)),
            "打开视频时的窗口尺寸（默认 / 50% / 100% / 150% / 200% / 全屏）",
            "Video Window Size on Open (Default / 50% / 100% / 150% / 200% / Fullscreen)",
            "打开 视频 媒体 文件 画面 尺寸 窗口 初始 倍率 原始 像素 50% 100% 150% 200% 全屏 open video media file window size initial scale pixel 50 100 150 200 fullscreen"
        ),
        (
            Appearance,
            Some(Sv::Appearance(AppearanceView::LayoutOverlays)),
            "音乐模式贴合封面窗口（按封面比例铺满）",
            "Fit Window to Album Cover in Music Mode",
            "音乐 音频 封面 专辑 贴合 窗口 比例 music audio cover art album fit window aspect ratio"
        ),
        (
            Appearance,
            Some(Sv::Appearance(AppearanceView::LayoutOverlays)),
            "侧栏停靠位置与自适应宽度",
            "Sidebar Dock Side & Responsive Width",
            "侧栏 目录 左侧 右侧 宽度 自动 响应 自适应 sidebar dock side width auto responsive"
        ),
        (
            Appearance,
            Some(Sv::Appearance(AppearanceView::LayoutOverlays)),
            "窗口边缘悬停展开侧栏",
            "Windowed Edge-Hover Sidebar",
            "侧栏 播放列表 窗口 边缘 边框 悬停 自动 展开 收起 隐藏 sidebar playlist windowed edge border hover auto reveal hide"
        ),
        (
            Appearance,
            Some(Sv::Appearance(AppearanceView::LayoutOverlays)),
            "侧栏列表行高与封面视图（大封面 2× / 紧凑 1×）",
            "Sidebar List Height & Cover View (Large Covers 2× / Compact 1×)",
            "侧栏 列表 行高 密度 封面 缩略图 紧凑 大封面 2x sidebar list row height density cover thumbnail compact comfortable"
        ),
        (
            Appearance,
            Some(Sv::Appearance(AppearanceView::LayoutOverlays)),
            "全屏时钟",
            "Fullscreen Clock",
            "全屏 时间 系统 时钟 秒 小时 分钟 clock time fullscreen seconds minutes"
        ),
        (
            Appearance,
            Some(Sv::Appearance(AppearanceView::LayoutOverlays)),
            "OSD 提示位置与自动隐藏延迟",
            "OSD Position & Auto-Hide Delay",
            "osd 提示 全屏 悬浮 隐藏 光标 anchor hide fullscreen floating cursor delay"
        ),
        (
            Appearance,
            Some(Sv::Appearance(AppearanceView::Presets)),
            "工作区预设与插件模式（保存 / 切换 / 管理）",
            "Workspace Presets & Plugin Modes (Save / Switch / Manage)",
            "预设 工作区 模式 场景 保存 切换 沉浸 精听 小窗 插件 preset workspace mode save switch cinema study compact plugin"
        ),
        (
            Playback,
            Some(Sv::Playback(PlaybackView::Video)),
            "按文件夹跳过片头与片尾",
            "Skip Intro and Outro by Folder",
            "跳过片头 片尾 文件夹 秒数 片尾曲 片头曲 跳过开头 结尾 folder skip intro outro credits seconds"
        ),
        (
            Playback,
            Some(Sv::Playback(PlaybackView::Video)),
            "播放模式、播完后行为、跳转步长与倍速步长",
            "Playback Modes, End-of-File Behavior, Seek Step & Speed Step",
            "播放模式 播完 结束 自动连播 下一项 列表循环 单曲循环 随机循环 快进 快退 步长 倍速 0.01 0.05 0.1 0.25 eof loop repeat shuffle next pause seek speed step"
        ),
        (
            Playback,
            Some(Sv::Playback(PlaybackView::Video)),
            "长按快进键临时倍速与长按倍速倍率（2× / 2.5× / 3×）",
            "Hold Seek Forward for Temporary Speed & Boost Rate (2× / 2.5× / 3×)",
            "长按 方向键 右键 倍速 临时倍速 加速 2x 2.5x 3x hold right arrow temporary speed boost rate"
        ),
        (
            Playback,
            Some(Sv::Playback(PlaybackView::Gestures)),
            "鼠标点击、滚轮与手势行为",
            "Mouse Click, Wheel & Gesture Actions",
            "单击 双击 中键 侧键 滚轮 缩放 音量 mouse wheel click gesture"
        ),
        (
            Playback,
            Some(Sv::Playback(PlaybackView::Video)),
            "单窗口模式与多窗口同时播放",
            "Single-Window Mode & Simultaneous Multi-Window Playback",
            "单窗口 锁定 复用 当前窗口 多窗口 同时播放 单一窗口 独占 音视频 single window reuse lock simultaneous multi playback exclusive"
        ),
        (
            Playback,
            Some(Sv::Playback(PlaybackView::Video)),
            "硬件解码、去隔行、续播与截图",
            "Hardware Decoding, Deinterlace, Resume & Screenshots",
            "硬解 软解 去隔行 进度 倍速 截图 格式 png jpeg jpg webp hwdec deinterlace resume speed screenshot format"
        ),
        (
            Playback,
            Some(Sv::Playback(PlaybackView::Video)),
            "截图同时复制到剪贴板",
            "Copy Screenshot to Clipboard",
            "截图 复制 剪贴板 粘贴 图片 视频 照片 screenshot copy clipboard paste image video photo"
        ),
        (
            Playback,
            Some(Sv::Playback(PlaybackView::Photo)),
            "照片默认视图、双击与缩略图条",
            "Default Photo View, Double-Click & Filmstrip",
            "照片 看图 1:1 适应窗口 缩略图 photo filmstrip zoom fit actual"
        ),
        (
            Tracks,
            Some(Sv::Tracks(TracksView::Subtitles)),
            "字幕语言、字号、位置与样式",
            "Subtitle Language, Scale, Position & Styling",
            "字幕 主字幕 语言 简中 繁中 英文 字号 位置 字体 描边 阴影 背景 ass subtitle primary slang style font position"
        ),
        (
            Tracks,
            Some(Sv::Tracks(TracksView::Subtitles)),
            "双字幕：副字幕垂直位置、副字幕紧跟主字幕与副字幕间距",
            "Dual Subtitles: Secondary Position, Follow Primary & Secondary Gap",
            "双字幕 副字幕 第二字幕 垂直位置 紧跟主字幕 紧贴 上下排列 间距 顶栏避让 ass dual secondary subtitle position follow primary stack gap"
        ),
        (
            Tracks,
            Some(Sv::Tracks(TracksView::Audio)),
            "声道输出（5.1 / 7.1）、杜比 / DTS 透传、混音增益、音效均衡与输出设备",
            "Audio Channels (5.1 / 7.1), Dolby / DTS Passthrough, Downmix & Gain, EQ & Output Device",
            "音频 输出 设备 扬声器 耳机 声道 5.1 7.1 环绕 杜比 dts 透传 源码 混音 归一化 lfe 低音 中央 增益 均衡 音量 200 音调 audio device channels surround 5.1 7.1 dolby ac3 eac3 dts truehd passthrough spdif downmix normalize lfe center gain eq volume boost 200 pitch"
        ),
        (
            Shortcuts,
            None,
            "快捷键方案、录制、冲突与导入导出",
            "Keymap Schemes, Recording, Conflicts & JSON Import/Export",
            "快捷键 键位 录制 冲突 解绑 导出 导入 iina mpv potplayer keymap shortcut"
        ),
        (
            Plugins,
            Some(Sv::Plugins(PluginsView::Installed)),
            "已安装插件、详情、诊断日志与主题皮肤",
            "Installed Plugins, Details, Diagnostics & Theme Packs",
            "插件 已安装 详情 诊断 日志 配额 错误 扫描 数据源 删除 安全模式 工作台 故障 暂停 重试 生命周期 plugin installed wasm log quota safe mode workbench fault suspended retry telemetry"
        ),
        (
            Plugins,
            Some(Sv::Plugins(PluginsView::Discover)),
            "发现社区插件与主题目录（GitHub / 本地安装）",
            "Discover Community Plugins & Themes (GitHub / Local Install)",
            "目录 市场 发现 社区 安装 github plugin directory registry discover community install"
        ),
        (
            Plugins,
            Some(Sv::Plugins(PluginsView::Permissions)),
            "插件权限审计总览",
            "Plugin Capability Audit",
            "审计 权限 能力 安全 章节 字幕 翻译 audit capability permissions security chapters subtitle translate"
        ),
        (
            About,
            None,
            "软件版本与自动更新",
            "Software Version & Auto-Update",
            "更新 版本 自动更新 检查更新 发布 update version auto check release"
        ),
        (
            About,
            None,
            "关于 Iris、GitHub 仓库与插件组织链接",
            "About Iris, GitHub Repository & Plugin Organization",
            "关于 仓库 组织 源码 链接 反馈 问题 安全 about github repo repository org iris-plugins releases issues security"
        ),
    ]
};

// ── Shared action labels & modal chrome ───────────────────────────────────────

l10n! {
    pub(in crate::ui), {
        confirm_again => ("再次点击确认", "Click Again to Confirm");
        reset_default => ("恢复默认", "Reset Default");
        apply_label => ("应用", "Apply");
        cancel_label => ("取消", "Cancel");
        clear_label => ("清除", "Clear");
        unknown_value => ("未知", "Unknown");
        clipboard_no_text => ("剪贴板中没有文本内容", "Clipboard contains no text");
        export_json_btn => ("导出 JSON", "Export JSON");
        import_json_btn => ("导入 JSON", "Import JSON");
        write_blocked_desc => ("无法安全读取或恢复这些配置。请先备份并检查原件，修复后重启 Iris。", "Iris could not safely read or restore this configuration. Back up and check the files, then restart Iris after correcting the problem.");
        retry_settings_save => ("重试保存", "Retry Save");
        settings_saved => ("设置已保存", "Settings saved");
        settings_not_saved => ("设置已在本次使用中生效，但未能保存到 settings.conf。请检查可用空间和写入权限。", "Changes are active for this session. Iris could not save settings.conf. Check free space and write permissions.");
        clear_search_label => ("清除搜索", "Clear Search");
        search_empty_hint => ("未找到匹配的设置项，试试输入“语言 / 主题 / 样式 / 字幕 / 快捷键 / 插件”", "No matching settings. Try \"language / theme / style / subtitle / shortcut / plugin\".");
        locale_system_label => ("跟随系统", "System");
        plugin_theme_override_badge => ("插件主题生效中", "Plugin Theme Active");
        theme_section_title => ("色彩与面板主题", "Color & Panel Themes");
        theme_section_hint => ("内置深色 / 浅色工作台配色与已授权插件主题，实时无重启切换", "Built-in dark / light palettes and granted plugin themes, applied live");
        enabled_plugin_themes_label => ("已授权的插件主题", "Granted Plugin Themes");
        window_layout_section_title => ("窗口与控制栏", "Window & Controls");
        window_layout_section_hint => ("无边框播放时，将指针移到顶部可显示工具栏，拖动画面可移动窗口。展开停靠侧栏后，工具栏保持显示。", "In frameless playback, move to the top to show the toolbar or drag the picture to move the window. The toolbar stays visible with a docked sidebar.");
        window_frame_label => ("窗口", "Window");
        dock_style_label => ("控制栏", "Controls");
        ui_size_title => ("界面大小", "Interface Size");
        ui_size_hint => ("文字、图标和按钮一起变，不影响画面和字幕", "Text, icons and buttons resize together; video and subtitles stay unchanged");
        sidebar_width_auto_label => ("自动", "Auto");
        clear_recent_and_taskbar_btn => ("清除最近播放与任务栏记录", "Clear Recent & Taskbar History");
        recent_history_cleared => ("已清空最近播放记录，并已请求系统清理最近项目。", "Cleared recent items in Iris and asked the system to clear its list.");
        apply_fonts_btn => ("应用字体", "Apply Fonts");
        fonts_applied_toast => ("已应用字体设置", "Applied font settings");
        fonts_reset_toast => ("已恢复默认内置字体", "Restored built-in fonts");
        ui_font_label => ("界面字体 (UI Font)", "UI Font");
        ui_font_placeholder => ("默认：Space Grotesk", "Default: Space Grotesk");
        mono_font_label => ("等宽字体 (Mono Font)", "Monospace Font");
        mono_font_placeholder => ("默认：IBM Plex Mono", "Default: IBM Plex Mono");
        config_paths_section_label => ("配置与日志路径", "Config & Log Paths");
        history_cleanup_section_label => ("历史清理", "History Cleanup");
        config_dir_title => ("配置与数据目录", "Config & Data Folder");
        portable_mode_badge => ("便携模式", "Portable Mode");
        runtime_log_title => ("运行日志（自动轮转）", "Runtime Log (Rotating)");
        events_log_title => ("结构化诊断事件（JSONL）", "Structured Diagnostic Events (JSONL)");
        prune_missing_failed => ("未能完成清理，请检查记录文件后重试", "Could not finish pruning. Check the records files and retry.");
        prune_missing_btn => ("清理失效", "Prune Missing");
        clear_progress_btn => ("清除进度", "Clear Progress");
        clear_progress_failed => ("无法清空播放进度，请检查记录文件后重试", "Could not clear progress. Check the records file and retry.");
    }
}

l10n_copy! {
    timeline_visibility_copy => ("进度条显示", "Timeline Visibility"; "选择进度条跟随悬停、始终显示或完全隐藏", "Show the timeline on hover, always, or never"),
    timeline_curve_copy => ("进度条样式", "Timeline style"; "高能模式用曲线显示热度或响度，着色部分表示看过的片段", "Highlights shows heat or loudness. Tinted sections mark watched intervals."),
    dock_precision_controls_copy => ("控制栏精修工具", "Dock Precision Controls"; "在底部控制栏显示逐帧步进（-1f / +1f）与 A-B 循环按钮", "Show frame-step (-1f / +1f) and A-B loop buttons on the dock"),
    always_on_top_copy => ("窗口置顶", "Always on Top"; "选择窗口置顶的时机", "Choose when the window stays above other apps"),
    sidebar_side_copy => ("面板默认停靠侧", "Default Panel Side"; "全屏时将鼠标移到这一侧的屏幕边缘可展开侧栏，移回画面可收起", "Move the cursor to this screen edge in fullscreen to reveal the sidebar"),
    windowed_edge_hover_sidebar_copy => ("窗口边缘悬停展开侧栏", "Windowed Edge-Hover Sidebar"; "窗口模式下侧栏收起时，悬停侧栏边缘自动展开、移开自动收起（全屏默认已开启）", "Auto-reveal the collapsed sidebar when hovering its edge in windowed mode, and auto-hide on leave (always enabled in fullscreen)"),
    sidebar_width_copy => ("面板默认宽度", "Default Panel Width"; "文件目录和播放列表可分别拖动调节，双击分隔边恢复默认位置和尺寸", "Resize Files and Playlist independently. Double-click a divider to restore the default side and size."),
    sidebar_row_density_copy => ("侧栏列表行高", "Sidebar List Height"; "在 2× 大封面视图（16:9 缩略图与双行标题）与 1× 紧凑单行列表之间切换", "Switch between 2× large cover rows (16:9 thumbnails and 2-line titles) and 1× compact single-line rows"),
    window_startup_copy => ("启动窗口状态", "Startup Window State"; "重新打开时继承上次关闭的尺寸、位置、最大化与全屏状态，或以统一默认尺寸居中打开", "Restore last window size, position, maximized, and fullscreen state on launch, or always open centered at the default size"),
    privacy_mode_copy => ("隐私模式", "Privacy Mode"; "开启后暂停遥测，不再记录最近打开与播放进度，隐藏欢迎页及侧栏中的历史记录，并清理系统任务栏 / 最近文档列表（不会删除既有历史文件）", "Pause telemetry and recording of recent items and playback progress, hide history lists in the welcome screen and sidebar, and clear OS taskbar / recent documents (keeps existing saved records intact)"),
    fit_window_to_video_copy => ("窗口贴合视频", "Fit Window to Video"; "窗口模式下按视频比例调整尺寸并在拖边缩放时保持比例（仅视频；展开侧栏浏览时自动暂停）", "Match windowed frame to video aspect ratio and lock proportion while resizing (video only; paused while sidebar is open)"),
    music_fit_window_copy => ("音乐模式贴合封面", "Fit Window to Album Cover"; "播放带封面的本地音频时，窗口缩成封面的形状，歌词一次显示一句；关闭时显示封面、歌曲信息和滚动歌词", "Shape the window like the cover of local music and show lyrics one line at a time. Turn off to show the cover, song details, and scrolling lyrics."),
    open_window_size_copy => ("打开视频时的窗口尺寸", "Video Window Size on Open"; "打开新视频时的初始窗口尺寸；按倍率超出桌面可用空间时等比缩小至适合桌面（仅视频；预设锁定窗口尺寸时保持预设）", "Initial window size when opening a video; scaled sizes shrink proportionally to fit the desktop work area when larger (video only; yields to size-locked presets)"),
    fullscreen_clock_copy => ("全屏时钟", "Fullscreen Clock"; "全屏时显示本机时间，暂停后继续更新", "Show local time in fullscreen, including while paused"),
    osd_anchor_copy => ("OSD 提示位置", "OSD Position"; "音量、倍速与提示消息在视口中的停靠锚点", "Viewport anchor for volume, speed, and status OSD notifications"),
    fullscreen_hide_copy => ("自动隐藏延迟", "Controls Auto-Hide Delay"; "鼠标静止多久后自动隐藏播放控制栏与光标", "Idle delay before auto-hiding the playback controls and cursor"),
    custom_fonts_copy => ("界面与等宽字体", "UI & Monospace Fonts"; "留空时使用内置 Space Grotesk / IBM Plex Mono，可填写系统已安装字体家族名", "Leave blank for built-in Space Grotesk / IBM Plex Mono, or enter an installed font family"),
    recent_history_copy => ("最近打开记录", "Recent History"; "管理欢迎页、侧栏「继续观看」与系统任务栏 / 最近文档中的历史记录，支持清理失效本地条目或全部清除", "Manage recent items shown on the welcome screen, Continue Watching sidebar, and OS taskbar / recent documents; prune missing local files or clear all"),
    progress_history_copy => ("播放进度历史", "Playback Progress History"; "清除所有本地与远程媒体的续播时间点，收藏列表不受影响", "Clear saved resume timestamps for local and remote media; favorites stay intact"),
}

l10n_fmt! {
    write_blocked_title(names: &str) => ("已暂停写入 {names}", "Writes paused for {names}"),
    search_results_heading(count: usize) => ("搜索结果（{count}）", "Search Results ({count})"),
    theme_switched_toast(name: &str) => ("已切换主题 · {name}", "Theme · {name}"),
    plugin_theme_switched_toast(name: &str) => ("已切换插件主题 · {name}", "Plugin Theme · {name}"),
    locale_switched_fmt(target: &str) => ("已切换语言 · {target}", "Language · {target}"),
    pruned_missing_fmt(count: usize) => ("已清理 {count} 条失效的本地媒体记录", "Pruned {count} missing local record(s)"),
    cleared_progress_fmt(count: usize) => ("已清除 {count} 条播放进度", "Cleared {count} saved playback position(s)"),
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

pub(in crate::ui) fn locale_switched_toast(active: UiLocale, pref: AppLocale) -> String {
    let target = match pref {
        AppLocale::System => locale_system_label(active),
        AppLocale::ZhHans => UiLocale::ZhHans.native_name(),
        AppLocale::En => UiLocale::En.native_name(),
    };
    locale_switched_fmt(active, target)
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

pub(in crate::ui) const fn timeline_style_options(loc: UiLocale) -> [(&'static str, bool); 2] {
    [
        (loc.pick("传统", "Classic"), false),
        (loc.pick("高能", "Highlights"), true),
    ]
}

pub(in crate::ui) const fn timeline_visibility_options(
    loc: UiLocale,
) -> [(&'static str, TimelineVisibility); 3] {
    [
        (loc.pick("悬停", "On Hover"), TimelineVisibility::Auto),
        (loc.pick("始终", "Always"), TimelineVisibility::Always),
        (loc.pick("隐藏", "Never"), TimelineVisibility::Never),
    ]
}

pub(in crate::ui) const fn always_on_top_options(
    loc: UiLocale,
) -> [(&'static str, iris_core::settings::AlwaysOnTopMode); 3] {
    [
        (
            loc.pick("从不", "Never"),
            iris_core::settings::AlwaysOnTopMode::Never,
        ),
        (
            loc.pick("始终", "Always"),
            iris_core::settings::AlwaysOnTopMode::Always,
        ),
        (
            loc.pick("仅播放时", "While Playing"),
            iris_core::settings::AlwaysOnTopMode::WhilePlaying,
        ),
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

pub(in crate::ui) const fn side_options(loc: UiLocale) -> [(&'static str, Side); 2] {
    [
        (loc.pick("左侧", "Left"), Side::Left),
        (loc.pick("右侧", "Right"), Side::Right),
    ]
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

pub(in crate::ui) const fn window_startup_options(loc: UiLocale) -> [(&'static str, bool); 2] {
    [
        (loc.pick("继承上次状态", "Restore Last"), true),
        (loc.pick("默认尺寸居中", "Default Centered"), false),
    ]
}

pub(in crate::ui) const fn privacy_mode_options(loc: UiLocale) -> [(&'static str, bool); 2] {
    [
        (loc.pick("开启", "On"), true),
        (loc.pick("关闭", "Off"), false),
    ]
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

pub(in crate::ui) const fn fit_window_to_video_options(
    loc: UiLocale,
) -> [(&'static str, FitWindowToVideoPreference); 2] {
    [
        (loc.pick("开启", "On"), FitWindowToVideoPreference::On),
        (loc.pick("关闭", "Off"), FitWindowToVideoPreference::Off),
    ]
}

pub(in crate::ui) const fn open_window_size_options(
    loc: UiLocale,
) -> [(&'static str, OpenWindowSize); 6] {
    [
        (loc.pick("默认", "Default"), OpenWindowSize::Default),
        ("50%", OpenWindowSize::Scale50),
        ("100%", OpenWindowSize::Scale100),
        ("150%", OpenWindowSize::Scale150),
        ("200%", OpenWindowSize::Scale200),
        (loc.pick("全屏", "Fullscreen"), OpenWindowSize::Fullscreen),
    ]
}

pub(in crate::ui) const fn fullscreen_clock_options(
    loc: UiLocale,
) -> [(&'static str, FullscreenClock); 3] {
    [
        (loc.pick("关闭", "Off"), FullscreenClock::Off),
        ("HH:mm", FullscreenClock::Minutes),
        ("HH:mm:ss", FullscreenClock::Seconds),
    ]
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

pub(in crate::ui) const fn portable_mode_hint(
    loc: UiLocale,
    active: bool,
    is_macos: bool,
) -> &'static str {
    if active {
        loc.pick(
            "配置、历史、插件与日志均保存在当前便携目录内",
            "Settings, history, plugins, and logs are stored inside this portable folder",
        )
    } else if is_macos {
        loc.pick(
            "便携模式：在 Iris.app 同级目录新建 portable_data 文件夹后重启即可生效",
            "Portable mode: create a portable_data folder next to Iris.app and relaunch",
        )
    } else {
        loc.pick(
            "便携模式：在 iris.exe 同级目录新建 portable_data 文件夹后重启即可生效",
            "Portable mode: create a portable_data folder next to iris.exe and relaunch",
        )
    }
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

pub(in crate::ui) fn pruned_missing_toast(loc: UiLocale, count: usize) -> String {
    if count == 0 {
        loc.pick(
            "未发现失效的本地媒体记录",
            "No missing local media records found",
        )
        .to_owned()
    } else {
        pruned_missing_fmt(loc, count)
    }
}

pub(in crate::ui) fn cleared_progress_toast(loc: UiLocale, count: usize) -> String {
    if count > 0 {
        cleared_progress_fmt(loc, count)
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
        config_paths_section_label, dock_precision_controls_copy, dock_style_options,
        fit_window_to_video_copy, fit_window_to_video_options, general_view_label,
        history_cleanup_section_label, language_row_desc, locale_switched_toast, media,
        music_fit_window_copy, open_window_size_copy, open_window_size_options, osd_anchor_options,
        prune_missing_btn, pruned_missing_toast, search_target_badge, side_options,
        sidebar_row_density_copy, sidebar_row_density_options, sidebar_width_auto_label,
        sidebar_width_copy, sub_view_label, tab_label, timeline_curve_copy, timeline_style_options,
        timeline_visibility_copy, timeline_visibility_options, update_idle_desc,
        window_frame_options, window_startup_copy, window_startup_options,
        windowed_edge_hover_sidebar_copy, workspace,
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
        for view in [
            GeneralView::Basic,
            GeneralView::Account,
            GeneralView::DataBackup,
        ] {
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
                timeline_visibility_options(UiLocale::En)
                    .into_iter()
                    .map(|(l, _)| l),
            )
            .chain(
                fit_window_to_video_options(UiLocale::En)
                    .into_iter()
                    .map(|(l, _)| l),
            )
            .chain(
                open_window_size_options(UiLocale::En)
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
            sidebar_width_copy(UiLocale::En).1,
            sidebar_width_auto_label(UiLocale::En),
            sidebar_row_density_copy(UiLocale::En).0,
            sidebar_row_density_copy(UiLocale::En).1,
            windowed_edge_hover_sidebar_copy(UiLocale::En).0,
            windowed_edge_hover_sidebar_copy(UiLocale::En).1,
            fit_window_to_video_copy(UiLocale::En).1,
            open_window_size_copy(UiLocale::En).0,
            open_window_size_copy(UiLocale::En).1,
            dock_precision_controls_copy(UiLocale::En).0,
            dock_precision_controls_copy(UiLocale::En).1,
            timeline_curve_copy(UiLocale::En).0,
            timeline_curve_copy(UiLocale::En).1,
            timeline_style_options(UiLocale::En)[0].0,
            timeline_style_options(UiLocale::En)[1].0,
            timeline_visibility_copy(UiLocale::En).0,
            timeline_visibility_copy(UiLocale::En).1,
            workspace::shortcut_filter_all(UiLocale::En),
            workspace::plugin_dir_fetching_btn(UiLocale::En),
        ] {
            assert!(!en.is_empty() && !has_cjk(en), "CJK in EN label: {en}");
        }
        let (_, sub_scale_help) = media::sub_scale_copy(UiLocale::En);
        let (_, sub_pos_help) = media::sub_pos_copy(UiLocale::En);
        assert!(sub_scale_help.contains("PGS/SUP"));
        assert!(sub_scale_help.contains("ASS/SSA"));
        assert!(sub_pos_help.contains("PGS/SUP"));
        assert!(sub_pos_help.contains("ASS/SSA"));
        assert!(!fit_window_to_video_copy(UiLocale::En).1.contains("Minimal"));
        assert!(
            !fit_window_to_video_copy(UiLocale::ZhHans)
                .1
                .contains("极简")
        );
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
                media::screenshot_copy_clipboard_copy(UiLocale::ZhHans).0,
                media::screenshot_copy_clipboard_copy(UiLocale::En).0,
            ),
            (
                media::screenshot_copy_clipboard_copy(UiLocale::ZhHans).1,
                media::screenshot_copy_clipboard_copy(UiLocale::En).1,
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
            workspace::safe_mode_inventory_summary(UiLocale::En, 3, 1),
            workspace::safe_mode_record_corrupt_badge(UiLocale::En, "I/O error"),
            workspace::safe_mode_disabled_toast(UiLocale::En, "Demo"),
            workspace::safe_mode_uninstalled_toast(UiLocale::En, "Demo"),
            workspace::plugin_sources_desc(UiLocale::En, 0, 2),
            workspace::plugin_sources_summary_more(UiLocale::En, 3),
        ] {
            assert!(!s.is_empty() && !has_cjk(&s), "CJK in EN string: {s}");
        }

        // Verify bilingual parity for new music cover fit & audio processing copy.
        for (zh, en) in [
            (
                music_fit_window_copy(UiLocale::ZhHans).0,
                music_fit_window_copy(UiLocale::En).0,
            ),
            (
                music_fit_window_copy(UiLocale::ZhHans).1,
                music_fit_window_copy(UiLocale::En).1,
            ),
            (
                media::reset_audio_processing_btn(UiLocale::ZhHans),
                media::reset_audio_processing_btn(UiLocale::En),
            ),
            (
                media::audio_passthrough_copy(UiLocale::ZhHans).0,
                media::audio_passthrough_copy(UiLocale::En).0,
            ),
            (
                media::audio_normalize_downmix_copy(UiLocale::ZhHans).0,
                media::audio_normalize_downmix_copy(UiLocale::En).0,
            ),
            (
                media::audio_lfe_downmix_copy(UiLocale::ZhHans).0,
                media::audio_lfe_downmix_copy(UiLocale::En).0,
            ),
            (
                media::audio_center_mix_copy(UiLocale::ZhHans).0,
                media::audio_center_mix_copy(UiLocale::En).0,
            ),
            (
                media::audio_surround_mix_copy(UiLocale::ZhHans).0,
                media::audio_surround_mix_copy(UiLocale::En).0,
            ),
            (
                media::audio_gain_copy(UiLocale::ZhHans).0,
                media::audio_gain_copy(UiLocale::En).0,
            ),
        ] {
            assert!(!zh.is_empty() && !en.is_empty() && zh != en);
            assert!(!has_cjk(en), "unexpected CJK in EN string: {en}");
        }
        assert_eq!(media::audio_channels_options(UiLocale::En).len(), 5);
        assert_eq!(media::audio_passthrough_options(UiLocale::En).len(), 3);
    }
}
