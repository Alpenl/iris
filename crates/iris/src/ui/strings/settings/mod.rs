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
    TimelineVisibility, WindowFrame,
};

use crate::ui::state::{
    AppearanceView, GeneralView, PlaybackView, PluginsView, SettingsTab, SettingsTarget, TracksView,
};

/// Bilingual title so users can always locate the language switcher even in an unfamiliar language.
pub(in crate::ui) const LANGUAGE_ROW_TITLE: &str = "语言 / Language";

l10n! {
    pub(in crate::ui), {
        plugin_api_label => ("插件接口", "Plugin API");
        window_section => ("窗口", "Window");
        controls_section => ("控制栏与提示", "Controls & Notifications");
        remove_registration => ("清理注册", "Remove registration");
        advanced_title => ("高级", "Advanced");
        more_options_label => ("更多", "More");
        restart_and_update => ("重启并更新", "Restart and update");
    }
}

l10n_fmt! {
    advanced_count(total: usize) => ("{total} 项", "{total} options"),
    advanced_changed(modified: usize) => ("已改 {modified} 项", "{modified} changed"),
    no_search_results(query: &str) => ("没有找到“{query}”", "No results for “{query}”"),
}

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

pub(in crate::ui) fn sub_view_label(loc: UiLocale, target: SettingsTarget) -> Option<&'static str> {
    use SettingsTarget::*;
    Some(match target {
        General(GeneralView::Account) => loc.pick("账号与私有插件", "Account & Private Plugins"),
        General(GeneralView::Files) => {
            loc.pick("文件关联与缩略图", "File Associations & Thumbnails")
        }
        General(GeneralView::History) => loc.pick("历史与数据", "History & Data"),
        General(GeneralView::Backup | GeneralView::BackupAdvanced) => {
            loc.pick("备份与还原", "Backup & Restore")
        }
        Appearance(AppearanceView::Presets) => loc.pick("工作区预设", "Workspace Presets"),
        Plugins(PluginsView::Discover) => workspace::add_plugins(loc),
        Plugins(PluginsView::Permissions) => loc.pick("权限总览", "Permissions"),
        _ => return None,
    })
}

pub(in crate::ui) fn search_target_badge(loc: UiLocale, target: SettingsTarget) -> String {
    let mut parts = vec![tab_label(loc, target.tab())];
    parts.extend(sub_view_label(loc, target));
    if target.collapsed().is_some() {
        parts.push(advanced_title(loc));
    }
    parts.join(" › ")
}

#[derive(Clone, Copy)]
pub(in crate::ui) struct SettingsSearchEntry {
    pub(in crate::ui) id: Setting,
    pub(in crate::ui) target: SettingsTarget,
    pub(in crate::ui) keywords: &'static str,
}

impl SettingsSearchEntry {
    pub(in crate::ui) const fn title(&self, loc: UiLocale) -> &'static str {
        self.id.title(loc)
    }
}

// The search entry is also the stable identity of its rendered scroll child.
macro_rules! settings_index {
    ($($target:expr => { $($id:ident: $zh:literal, $en:literal, $kw:literal;)+ })+) => {
        #[derive(Debug, PartialEq, Eq, Hash, Clone, Copy)]
        pub(in crate::ui) enum Setting { $($($id,)+)+ }
        impl Setting {
            pub(in crate::ui) const fn title(self, loc: UiLocale) -> &'static str {
                match self { $($(Self::$id => loc.pick($zh, $en),)+)+ }
            }
            pub(in crate::ui) const fn label(self, loc: UiLocale) -> (&'static str, &'static str) {
                (self.title(loc), "")
            }
        }
        pub(in crate::ui) const SETTINGS_SEARCH_INDEX: &[SettingsSearchEntry] = &[$($(
            SettingsSearchEntry {
                id: Setting::$id, target: $target, keywords: $kw,
            },
        )+)+];
    };
}

settings_index! {
    SettingsTarget::General(GeneralView::Basic) => {
        Language: "语言 / Language", "Language", "语言 language locale chinese english system 中文 英文 跟随系统";
        Startup: "启动窗口", "Startup Window", "remember restore size position 启动 居中 尺寸 位置";
        AutoUpdate: "自动更新", "Automatic Updates", "下载 提醒 策略 download notify policy";
        Privacy: "隐私模式", "Privacy Mode", "无痕 incognito history 历史";
        Telemetry: "允许遥测", "Allow Telemetry", "统计 usage analytics";
        Errors: "上传错误摘要", "Share Error Summaries", "遥测 telemetry diagnostics";
    }
    SettingsTarget::General(GeneralView::Account) => {
        Account: "账号与私有插件", "Account & Private Plugins", "登录 绑定 退出 授权 仓库 github google login link sign out repositories";
    }
    SettingsTarget::General(GeneralView::Files) => {
        Files: "文件关联", "File Associations", "默认播放器 默认打开 default player finder explorer 视频 访达 资源管理器";
        Thumbnails: "系统视频缩略图", "System Video Thumbnails", "预览 注册 finder explorer 访达 资源管理器 preview";
    }
    SettingsTarget::General(GeneralView::Backup) => {
        Backup: "备份与还原", "Backup & Restore", "配置 导入 导出 设置 书签 预设 快捷键 import export settings bookmarks presets shortcuts";
    }
    SettingsTarget::General(GeneralView::BackupAdvanced) => {
        Clipboard: "复制备份内容", "Copy Backup Contents", "json 剪贴板 clipboard 导出";
        Paste: "从剪贴板还原", "Restore from Clipboard", "json 粘贴 paste 导入";
        Portable: "便携模式", "Portable Mode", "portable_data usb 导入 本机 迁移";
    }
    SettingsTarget::General(GeneralView::History) => {
        Recent: "最近打开", "Recent Items", "清除 清理 失效 历史 prune missing history taskbar";
        Progress: "播放进度", "Playback Progress", "clear resume 清除 续播";
        Data: "数据文件夹", "Data Folder", "配置目录 config settings.conf";
    }
    SettingsTarget::Appearance(AppearanceView::Overview) => {
        Theme: "主题", "Theme", "配色 皮肤 深色 浅色 graphite oled studio glacier daylight paper plugin";
        Size: "界面大小", "Interface Size", "字号 缩放 ui scale";
        Frame: "窗口", "Window", "无边框 标准 标题栏 frameless borderless frame titlebar";
        Dock: "控制栏", "Controls", "悬浮胶囊 贴底 dock floating capsule";
        Timeline: "进度条显示", "Timeline Visibility", "时间轴 隐藏 悬停 常驻 hover hide always";
        Curve: "进度条样式", "Timeline Style", "高能 曲线 热度 响度 curve highlights";
        Side: "侧栏位置", "Sidebar Side", "左侧 右侧 停靠 left right";
    }
    SettingsTarget::Appearance(AppearanceView::Presets) => {
        Presets: "工作区预设", "Workspace Presets", "切换 保存 管理 编辑 删除 复制 场景 插件 save switch edit delete copy plugin";
    }
    SettingsTarget::Appearance(AppearanceView::Advanced) => {
        Top: "窗口置顶", "Always on Top", "窗口 播放时 pin window";
        Music: "音乐模式贴合封面", "Fit Window to Album Cover", "专辑 音频 music art";
        Edge: "窗口边缘悬停展开侧栏", "Reveal Sidebar on Hover", "edge windowed 自动";
        Precision: "控制栏精修工具", "Precision Controls", "逐帧 循环 frame step A-B loop";
        Hide: "自动隐藏延迟", "Auto-Hide Delay", "光标 控制栏 cursor controls";
        Osd: "OSD 提示位置", "OSD Position", "音量 消息 通知 anchor";
        Clock: "全屏时钟", "Fullscreen Clock", "时间 秒 time seconds";
        UiFont: "界面字体", "UI Font", "space grotesk 自定义";
        MonoFont: "等宽字体", "Monospace Font", "ibm plex mono 自定义";
    }
    SettingsTarget::Playback(PlaybackView::Overview) => {
        End: "播完后", "After Playback", "播放模式 连播 暂停 列表循环 单曲 随机 eof repeat loop shuffle next pause";
        Resume: "记住播放进度", "Resume Playback", "续播 历史 progress";
        Click: "单击画面暂停 / 播放", "Click to Play or Pause", "鼠标 mouse single";
        Seek: "方向键跳转步长", "Arrow Key Seek Step", "秒 快进 快退 seconds";
        Hold: "长按倍速", "Hold to Boost Speed", "方向键 快进 右键 临时倍速 加速 2x 2.5x 3x right seek temporary rate";
        Single: "单窗口模式", "Single-Window Mode", "复用 新建 reuse replace";
        Fit: "窗口贴合视频", "Fit Window to Video", "比例 黑边 aspect resize";
        Open: "打开时的窗口尺寸", "Window Size on Open", "初始 全屏 50 100 150 200 scale fullscreen";
        ShotDir: "截图保存目录", "Screenshot Folder", "路径 path directory";
        Format: "截图格式", "Screenshot Format", "png jpeg jpg webp";
    }
    SettingsTarget::Playback(PlaybackView::Advanced) => {
        Speed: "倍速快捷键步长", "Speed Shortcut Step", "0.01 0.05 0.1 0.25";
        Simultaneous: "允许多窗口同时播放", "Allow Simultaneous Playback", "multiple windows";
        Intro: "跳过片头", "Skip Intro", "文件夹 开头 folder seconds";
        Outro: "跳过片尾", "Skip Outro", "文件夹 结尾 folder credits";
        Decode: "硬件解码", "Hardware Decoding", "硬解 软解 hwdec software";
        ShotSubs: "截图包含字幕", "Include Subtitles in Screenshots", "capture";
        CopyShot: "截图同时复制到剪贴板", "Copy Screenshot to Clipboard", "粘贴 paste";
        Wheel: "滚轮", "Scroll Wheel", "鼠标 手势 mouse gestures volume";
        CtrlWheel: "⌘ / Ctrl + 滚轮", "Cmd / Ctrl + Scroll Wheel", "鼠标 手势 mouse gesture zoom";
        ShiftWheel: "Shift + 滚轮", "Shift + Scroll Wheel", "鼠标 手势 mouse gesture";
        Double: "双击", "Double Click", "鼠标 手势 mouse gesture";
        Middle: "中键", "Middle Click", "鼠标 手势 mouse gesture";
        SideButtons: "侧键", "Side Buttons", "鼠标 手势 mouse gesture";
        Gestures: "插件手势", "Plugin Gestures", "触控板 双指 滑动 swipe";
        Photo: "照片默认视图", "Default Photo View", "原始 适应 1:1 zoom";
        PhotoDouble: "双击照片", "Photo Double Click", "原始 1:1 actual";
        Strip: "底部胶片条", "Photo Filmstrip", "照片 thumbnails";
    }
    SettingsTarget::Tracks(TracksView::Overview) => {
        Lang: "字幕优先语言", "Preferred Subtitle Language", "简中 繁中 英文 自动 slang";
        SubFont: "字幕字体", "Subtitle Font", "sans-serif";
    }
    SettingsTarget::Tracks(TracksView::Advanced) => {
        Border: "字幕描边粗细", "Subtitle Outline Width", "边框 border";
        Shadow: "字幕阴影偏移", "Subtitle Shadow Offset", "样式 style";
        Opacity: "字幕背景不透明度", "Subtitle Background Opacity", "底框 透明度 background";
        Ass: "ASS 样式覆盖", "ASS Style Override", "ssa 特效 缩放 scale";
        Passthrough: "杜比 / DTS 透传", "Dolby / DTS Passthrough", "功放 源码 pcm ac-3";
        Pitch: "变速时保持音调", "Preserve Pitch", "倍速 校正 correction speed";
        Gain: "音频增益", "Audio Gain", "音量 db";
        Normalize: "平衡混音音量", "Normalize Downmix", "归一化 多声道 立体声 stereo";
        Bass: "混入低音炮声道", "Mix in Subwoofer Channel", "混音 lfe downmix";
        Center: "中央声道（对白）", "Center Channel (Dialogue)", "混音 downmix";
        Surround: "环绕声道", "Surround Channel", "混音 downmix";
    }
    SettingsTarget::Shortcuts => {
        Shortcuts: "按键方案", "Keyboard Scheme", "录制 绑定 冲突 修改 导入 导出 恢复默认 record bind conflict keymap reset import export";
    }
    SettingsTarget::Plugins(PluginsView::Installed) => {
        Installed: "已安装的插件", "Installed Plugins", "检查更新 诊断 启用 停用 删除 更新 update diagnostics enable disable remove";
    }
    SettingsTarget::Plugins(PluginsView::Discover) => {
        Discover: "添加插件", "Add Plugins", "安装 社区 发现 本地 主题 github iris-plugins install discover registry";
    }
    SettingsTarget::Plugins(PluginsView::Permissions) => {
        Permissions: "权限总览", "Permissions", "授权 安全 审计 capability audit";
    }
    SettingsTarget::Plugins(PluginsView::Advanced) => {
        PluginDir: "插件目录", "Plugin Folder", "文件夹 directory";
        Rescan: "重新扫描插件目录", "Rescan Plugins", "刷新 refresh";
        Developer: "开发者模式", "Developer Mode", "本机 载入插件文件夹 load local folder dev";
    }
    SettingsTarget::About => {
        Version: "检查更新", "Check for Updates", "软件 版本 下载 version download";
        Release: "更新日志", "Release Notes", "发布 changelog";
        Issues: "反馈问题", "Report an Issue", "github bug feedback";
        Security: "报告安全漏洞", "Report a Security Vulnerability", "private 安全";
        Repo: "源代码", "Source Code", "github 仓库 repository";
        Upload: "上传错误日志", "Upload Error Log", "诊断 排查 diagnostics report";
        Log: "运行日志", "Runtime Log", "诊断 diagnostics";
        Events: "诊断事件", "Diagnostic Events", "jsonl 日志 log";
    }
}

// ── Shared action labels & modal chrome ───────────────────────────────────────

l10n! {
    pub(in crate::ui), {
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
        locale_system_label => ("跟随系统", "System");
        plugin_theme_override_badge => ("插件主题生效中", "Plugin Theme Active");
        enabled_plugin_themes_label => ("已授权的插件主题", "Granted Plugin Themes");
        ui_size_title => ("界面大小", "Interface Size");
        clear_recent_and_taskbar_btn => ("清除最近播放与任务栏记录", "Clear Recent & Taskbar History");
        recent_history_cleared => ("已清空最近播放记录，并已请求系统清理最近项目。", "Cleared recent items in Iris and asked the system to clear its list.");
        apply_fonts_btn => ("应用字体", "Apply Fonts");
        fonts_applied_toast => ("已应用字体设置", "Applied font settings");
        fonts_reset_toast => ("已恢复默认内置字体", "Restored built-in fonts");
        ui_font_label => ("界面字体 (UI Font)", "UI Font");
        ui_font_placeholder => ("默认：Space Grotesk", "Default: Space Grotesk");
        mono_font_label => ("等宽字体 (Mono Font)", "Monospace Font");
        mono_font_placeholder => ("默认：IBM Plex Mono", "Default: IBM Plex Mono");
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
    dock_precision_controls_copy => ("控制栏精修工具", "Dock Precision Controls"; "显示逐帧步进和 A-B 循环。", "Show frame stepping and A-B loop controls."),
    windowed_edge_hover_sidebar_copy => ("窗口边缘悬停展开侧栏", "Windowed Edge-Hover Sidebar"; "移开收起。全屏时始终开启。", "Move away to hide. Always on in fullscreen."),
    privacy_mode_copy => ("隐私模式", "Privacy Mode"; "暂停遥测和历史记录，清理系统最近项目。保留已有播放记录。", "Pause telemetry and history, and clear system recents. Saved history is kept."),
    fit_window_to_video_copy => ("窗口贴合视频", "Fit Window to Video"; "调整窗口时保持视频比例，展开侧栏时暂停。", "Keep the video aspect ratio while resizing. Paused when the sidebar is open."),
    music_fit_window_copy => ("音乐模式贴合封面", "Fit Window to Album Cover"; "有封面时缩小窗口，一次显示一句歌词。", "Fit the cover and show one line of lyrics at a time."),
    open_window_size_copy => ("打开视频时的窗口尺寸", "Video Window Size on Open"; "预设指定窗口尺寸时优先使用预设。", "A size saved in the active preset takes priority."),
    fullscreen_hide_copy => ("自动隐藏延迟", "Controls Auto-Hide Delay"; "鼠标静止多久后自动隐藏播放控制栏与光标", "Idle delay before auto-hiding the playback controls and cursor"),
    custom_fonts_copy => ("界面与等宽字体", "UI & Monospace Fonts"; "输入系统字体名称，留空使用内置字体。", "Enter a font family or leave blank for built-in fonts."),
    recent_history_copy => ("最近打开记录", "Recent History"; "包括系统最近项目。", "Includes system recents."),
    progress_history_copy => ("播放进度历史", "Playback Progress History"; "清除所有本地与远程媒体的续播时间点，收藏列表不受影响", "Clear saved resume timestamps for local and remote media; favorites stay intact"),
}

l10n_fmt! {
    write_blocked_title(names: &str) => ("已暂停写入 {names}", "Writes paused for {names}"),
    theme_switched_toast(name: &str) => ("已切换主题 · {name}", "Theme · {name}"),
    plugin_theme_switched_toast(name: &str) => ("已切换插件主题 · {name}", "Plugin Theme · {name}"),
    locale_switched_fmt(target: &str) => ("已切换语言 · {target}", "Language · {target}"),
    pruned_missing_fmt(count: usize) => ("已清理 {count} 条失效的本地媒体记录", "Pruned {count} missing local record(s)"),
    cleared_progress_fmt(count: usize) => ("已清除 {count} 条播放进度", "Cleared {count} saved playback position(s)"),
}

// ── General & Appearance tabs ─────────────────────────────────────────────────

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

pub(in crate::ui) const fn side_options(loc: UiLocale) -> [(&'static str, Side); 2] {
    [
        (loc.pick("左侧", "Left"), Side::Left),
        (loc.pick("右侧", "Right"), Side::Right),
    ]
}

pub(in crate::ui) const fn window_startup_options(loc: UiLocale) -> [(&'static str, bool); 2] {
    [
        (loc.pick("继承上次状态", "Restore Last"), true),
        (loc.pick("默认尺寸居中", "Default Centered"), false),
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
    use iris_core::settings::AutoUpdateMode;

    use super::*;
    use crate::ui::settings::SETTINGS_TABS;

    use super::super::{assert_bilingual, has_cjk};

    #[test]
    fn settings_tabs_and_search_index_are_bilingual_and_complete() {
        assert_eq!(SETTINGS_TABS.len(), 7);
        assert!(LANGUAGE_ROW_TITLE.contains("Language") && LANGUAGE_ROW_TITLE.contains("语言"));
        for tab in SETTINGS_TABS {
            let zh = tab_label(UiLocale::ZhHans, tab);
            let en = tab_label(UiLocale::En, tab);
            assert_bilingual(zh, en);
            assert!(
                SETTINGS_SEARCH_INDEX.iter().any(|e| e.target.tab() == tab),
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
        let mut ids = std::collections::HashSet::new();
        for entry in SETTINGS_SEARCH_INDEX {
            assert!(
                ids.insert(entry.id),
                "repeated settings result {:?}",
                entry.id
            );
            assert!(!entry.title(UiLocale::ZhHans).trim().is_empty());
            assert!(!entry.title(UiLocale::En).trim().is_empty());
            assert!(!entry.keywords.trim().is_empty());
            let en = search_target_badge(UiLocale::En, entry.target);
            let zh = search_target_badge(UiLocale::ZhHans, entry.target);
            assert_bilingual(&zh, &en);
            assert_eq!(
                en.ends_with(" › Advanced"),
                entry.target.collapsed().is_some()
            );
        }
    }

    #[test]
    fn localized_options_keep_the_same_values_in_the_same_order() {
        fn check<T: std::fmt::Debug + PartialEq, const N: usize>(
            choices: fn(UiLocale) -> [(&'static str, T); N],
        ) {
            let zh = choices(UiLocale::ZhHans);
            let en = choices(UiLocale::En);
            for ((zh, zh_value), (en, en_value)) in zh.into_iter().zip(en) {
                assert_eq!(zh_value, en_value, "different values for {zh:?} and {en:?}");
                if zh == en {
                    // Percentages, clock patterns and audio channel names are shared.
                    assert!(!en.trim().is_empty() && !has_cjk(en), "{en:?}");
                } else {
                    assert_bilingual(zh, en);
                }
            }
        }
        check(auto_update_options);
        check(window_frame_options);
        check(dock_style_options);
        check(timeline_style_options);
        check(timeline_visibility_options);
        check(always_on_top_options);
        check(side_options);
        check(window_startup_options);
        check(fit_window_to_video_options);
        check(open_window_size_options);
        check(fullscreen_clock_options);
        check(osd_anchor_options);
        check(media::mouse_action_options);
        check(media::on_eof_options);
        check(media::video_wheel_options);
        check(media::ctrl_wheel_options);
        check(media::shift_wheel_options);
        check(media::side_buttons_options);
        check(media::hwdec_options);
        check(media::ass_override_options);
        check(media::audio_channels_options);
        check(media::audio_passthrough_options);
        check(media::audio_eq_options);
        check(media::sub_lang_options);
        check(media::photo_default_options);
        check(media::photo_dbl_options);
    }

    #[test]
    fn settings_helpers_have_bilingual_parity() {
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
        for is_macos in [true, false] {
            let ph = workspace::shortcut_filter_placeholder(UiLocale::En, is_macos);
            assert!(!ph.is_empty() && !has_cjk(ph));
            let shot_en = media::screenshot_dir_desc(UiLocale::En, "", is_macos);
            let shot_zh = media::screenshot_dir_desc(UiLocale::ZhHans, "", is_macos);
            assert!(!shot_en.is_empty() && !has_cjk(&shot_en) && !shot_zh.is_empty());
            let (wheel_t, wheel_h) = media::ctrl_wheel_copy(UiLocale::En, is_macos);
            assert!(!wheel_t.is_empty() && !has_cjk(wheel_t));
            assert!(!wheel_h.is_empty() && !has_cjk(wheel_h));
            if is_macos {
                assert!(ph.contains("⌘P"));
                assert!(shot_en.contains("Desktop") && !shot_en.contains("Pictures"));
                assert!(wheel_t.contains('⌘') && !wheel_t.contains("Ctrl"));
            } else {
                assert!(ph.contains("Ctrl+P") && !ph.contains('⌘'));
                assert!(shot_en.contains("Pictures") && !shot_en.contains("Desktop"));
                assert!(wheel_t.contains("Ctrl") && !wheel_t.contains('⌘'));
            }
        }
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

        assert_eq!(media::audio_channels_options(UiLocale::En).len(), 5);
        assert_eq!(media::audio_passthrough_options(UiLocale::En).len(), 3);
    }
}
