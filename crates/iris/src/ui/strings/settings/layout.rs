//! Centralized bilingual (`zh-Hans` / `en`) copy for Settings -> Layout Editor
//! (`layout_editor/{mod.rs, action_builder.rs, slot_inspector.rs}`).

use iris_api::{BarPlacement, ControlDisplayStyle, HostControlId, SidebarTabId, TimelineStyle};
use iris_app::LayoutZone;
use iris_core::locale::UiLocale;

use crate::ui::state::LayoutActionCategory;

pub(in crate::ui) const fn layout_zone_options(loc: UiLocale) -> [(&'static str, LayoutZone); 5] {
    [
        (loc.pick("标题栏", "Titlebar"), LayoutZone::Titlebar),
        (loc.pick("视频底栏", "Video Dock"), LayoutZone::DockVideo),
        (loc.pick("音频底栏", "Audio Dock"), LayoutZone::DockAudio),
        (loc.pick("看图底栏", "Photo Dock"), LayoutZone::DockPhoto),
        (
            loc.pick("全屏底栏", "Fullscreen"),
            LayoutZone::DockFullscreen,
        ),
    ]
}

pub(in crate::ui) const fn layout_zone_label(loc: UiLocale, zone: LayoutZone) -> &'static str {
    match zone {
        LayoutZone::Titlebar => loc.pick("标题栏", "Titlebar"),
        LayoutZone::DockVideo => loc.pick("视频底栏", "Video Dock"),
        LayoutZone::DockAudio => loc.pick("音频底栏", "Audio Dock"),
        LayoutZone::DockPhoto => loc.pick("看图底栏", "Photo Dock"),
        LayoutZone::DockFullscreen => loc.pick("全屏底栏", "Fullscreen Dock"),
    }
}

pub(in crate::ui) const fn placement_options(loc: UiLocale) -> [(&'static str, BarPlacement); 4] {
    [
        (loc.pick("贴底", "Bottom"), BarPlacement::BottomDocked),
        (
            loc.pick("底悬浮", "Float Bottom"),
            BarPlacement::BottomFloating,
        ),
        (loc.pick("贴顶", "Top"), BarPlacement::TopDocked),
        (loc.pick("顶悬浮", "Float Top"), BarPlacement::TopFloating),
    ]
}

pub(in crate::ui) const fn timeline_options(loc: UiLocale) -> [(&'static str, TimelineStyle); 3] {
    [
        (loc.pick("贴缝", "Seam"), TimelineStyle::Seam),
        (loc.pick("嵌入", "Embedded"), TimelineStyle::Embedded),
        (loc.pick("胶囊", "Pill"), TimelineStyle::Pill),
    ]
}

pub(in crate::ui) const fn max_width_options(loc: UiLocale) -> [(&'static str, u16); 4] {
    [
        (loc.pick("铺满", "Full"), 0),
        ("520px", 520),
        ("680px", 680),
        ("840px", 840),
    ]
}

pub(in crate::ui) const fn sidebar_tabs_options(
    loc: UiLocale,
) -> [(SidebarTabId, &'static str); 4] {
    [
        (SidebarTabId::Files, loc.pick("目录", "Files")),
        (SidebarTabId::Sources, loc.pick("数据源", "Sources")),
        (SidebarTabId::Queue, loc.pick("队列", "Queue")),
        (SidebarTabId::Plugins, loc.pick("插件", "Plugins")),
    ]
}

pub(in crate::ui) fn layout_template_switched_toast(loc: UiLocale, name: &str) -> String {
    match loc {
        UiLocale::ZhHans => format!("已切换布局模板 · {name}"),
        UiLocale::En => format!("Layout template · {name}"),
    }
}

pub(in crate::ui) const fn layout_customized_badge(loc: UiLocale) -> &'static str {
    loc.pick("已自定义", "Customized")
}

pub(in crate::ui) const fn export_theme_pkg_btn(loc: UiLocale) -> &'static str {
    loc.pick("导出主题包", "Export Theme Pack")
}

pub(in crate::ui) const fn exported_theme_pkg_toast(loc: UiLocale) -> &'static str {
    loc.pick(
        "已复制声明式主题包 plugin.json 到剪贴板",
        "Copied declarative theme pack plugin.json to clipboard",
    )
}

pub(in crate::ui) const fn exported_layout_toast(loc: UiLocale) -> &'static str {
    loc.pick(
        "已复制当前布局 JSON 到剪贴板",
        "Copied current layout JSON to clipboard",
    )
}

pub(in crate::ui) const fn imported_layout_toast(loc: UiLocale) -> &'static str {
    loc.pick(
        "已导入并应用声明式布局",
        "Imported and applied declarative layout",
    )
}

pub(in crate::ui) const fn reset_template_default_btn(loc: UiLocale) -> &'static str {
    loc.pick("还原模板默认", "Reset Template")
}

pub(in crate::ui) const fn reset_template_default_toast(loc: UiLocale) -> &'static str {
    loc.pick(
        "已清除自定义槽位覆盖，恢复模板默认",
        "Cleared custom slot overrides and restored template defaults",
    )
}

pub(in crate::ui) const fn bar_visible_copy(loc: UiLocale) -> (&'static str, &'static str) {
    (
        loc.pick("显示此工具栏", "Show This Bar"),
        loc.pick(
            "关闭后隐藏该区域的栏位（随时可在设置或右键恢复）",
            "Hide this bar zone (can be restored in settings or context menu)",
        ),
    )
}

pub(in crate::ui) const fn bar_placement_copy(loc: UiLocale) -> (&'static str, &'static str) {
    (
        loc.pick("停靠与悬浮位置", "Dock / Float Placement"),
        loc.pick(
            "支持贴底、底部悬浮、贴顶与顶部悬浮",
            "Choose bottom-docked, floating bottom, top-docked, or floating top",
        ),
    )
}

pub(in crate::ui) const fn bar_maxw_copy(loc: UiLocale) -> (&'static str, &'static str) {
    (
        loc.pick("悬浮最大宽度", "Floating Max Width"),
        loc.pick(
            "悬浮模式下限制宽度形成居中胶囊（如 IINA 风格）",
            "Constrain width in floating mode to form a centered pill (IINA style)",
        ),
    )
}

pub(in crate::ui) const fn bar_timeline_copy(loc: UiLocale) -> (&'static str, &'static str) {
    (
        loc.pick("进度条形态", "Timeline Style"),
        loc.pick(
            "贴缝吸附在边缘、或作为内嵌/圆角胶囊控件参与行排布",
            "Snap as a seam along the edge, or lay out inline as embedded or pill",
        ),
    )
}

pub(in crate::ui) const fn bar_dual_row_copy(loc: UiLocale) -> (&'static str, &'static str) {
    (
        loc.pick("双行控制栏", "Dual-Row Controls"),
        loc.pick(
            "启用独立双行（如第 1 行独立进度条 + 第 2 行控制按钮）",
            "Enable two rows (e.g. dedicated timeline on row 1 + controls on row 2)",
        ),
    )
}

pub(in crate::ui) const fn layout_header_copy(loc: UiLocale) -> (&'static str, &'static str) {
    (
        loc.pick("声明式布局模板与槽位编排", "Declarative Layout Templates & Slots"),
        loc.pick(
            "Core 窗口安全与视频渲染不可更改，其余标题栏、底栏与侧栏标签页皆可自由定制",
            "Core window safety and video rendering stay fixed; titlebar, docks, and sidebar tabs are customizable",
        ),
    )
}

pub(in crate::ui) const fn layout_reset_zone_btn(loc: UiLocale) -> &'static str {
    loc.pick("恢复本区域默认", "Reset Zone")
}

pub(in crate::ui) fn layout_reset_zone_toast(loc: UiLocale, zone: LayoutZone) -> String {
    let label = layout_zone_label(loc, zone);
    match loc {
        UiLocale::ZhHans => format!("已恢复「{label}」为模板默认"),
        UiLocale::En => format!("Reset \"{label}\" to template default"),
    }
}

pub(in crate::ui) const fn layout_editing_row_copy(loc: UiLocale) -> (&'static str, &'static str) {
    (
        loc.pick("正在编辑的行", "Editing Row"),
        loc.pick(
            "切换编辑双行控制栏的第 1 行或第 2 行槽位",
            "Switch between editing row 1 or row 2 slots of a dual-row bar",
        ),
    )
}

pub(in crate::ui) const fn layout_row_options(loc: UiLocale) -> [(&'static str, usize); 2] {
    [
        (loc.pick("第 1 行（上）", "Row 1 (Top)"), 0),
        (loc.pick("第 2 行（下）", "Row 2 (Bottom)"), 1),
    ]
}

pub(in crate::ui) const fn layout_zone_section(loc: UiLocale) -> &'static str {
    loc.pick("按区域自定义槽位", "Customize Slots by Zone")
}

pub(in crate::ui) const fn layout_visible_controls_section(loc: UiLocale) -> &'static str {
    loc.pick("勾选本区域可见控件", "Visible Controls in This Zone")
}

pub(in crate::ui) const fn layout_sidebar_tabs_section(loc: UiLocale) -> &'static str {
    loc.pick("侧栏标签页显隐与排序", "Sidebar Tabs Visibility & Order")
}

// ── ActionButton Builder & Slot Inspector ─────────────────────────────────────

pub(in crate::ui) const fn ins_action_btn(loc: UiLocale) -> &'static str {
    loc.pick("+ 自定义动作按钮", "+ Action Button")
}

pub(in crate::ui) const fn ins_spacer_btn(loc: UiLocale) -> &'static str {
    loc.pick("+ 弹性空白", "+ Spacer")
}

pub(in crate::ui) const fn ins_sep_btn(loc: UiLocale) -> &'static str {
    loc.pick("+ 分隔线", "+ Separator")
}

pub(in crate::ui) const fn ins_pl_status_btn(loc: UiLocale) -> &'static str {
    loc.pick("+ 插件状态槽", "+ Plugin Status")
}

pub(in crate::ui) const fn ins_pl_toolbar_btn(loc: UiLocale) -> &'static str {
    loc.pick("+ 插件工具栏槽", "+ Plugin Toolbar")
}

pub(in crate::ui) const fn ab_title(loc: UiLocale, editing: bool) -> &'static str {
    if editing {
        loc.pick("编辑自定义动作按钮", "Edit Custom Action Button")
    } else {
        loc.pick("新建自定义动作按钮", "New Custom Action Button")
    }
}

pub(in crate::ui) const fn ab_target_mode_options(loc: UiLocale) -> [(&'static str, bool); 2] {
    [
        (loc.pick("左键主动作", "Primary (Left Click)"), false),
        (
            loc.pick("右键副动作（可选）", "Alt (Right Click, Opt.)"),
            true,
        ),
    ]
}

pub(in crate::ui) fn ab_left_summary(loc: UiLocale, title: &str) -> String {
    match loc {
        UiLocale::ZhHans => format!("左键：{title}"),
        UiLocale::En => format!("Left: {title}"),
    }
}

pub(in crate::ui) fn ab_right_summary(loc: UiLocale, title: &str) -> String {
    match loc {
        UiLocale::ZhHans => format!("· 右键：{title}"),
        UiLocale::En => format!("· Right: {title}"),
    }
}

pub(in crate::ui) const fn ab_clear_alt_btn(loc: UiLocale) -> &'static str {
    loc.pick("清除右键", "Clear Right")
}

pub(in crate::ui) const fn ab_category_options(
    loc: UiLocale,
) -> [(&'static str, LayoutActionCategory); 7] {
    [
        (loc.pick("播放", "Playback"), LayoutActionCategory::Playback),
        (
            loc.pick("音频字幕", "Audio/Sub"),
            LayoutActionCategory::AudioSub,
        ),
        (loc.pick("画面", "Video"), LayoutActionCategory::View),
        (loc.pick("看图", "Photo"), LayoutActionCategory::Photo),
        (loc.pick("文件", "Files"), LayoutActionCategory::Files),
        (loc.pick("窗口", "Window"), LayoutActionCategory::Window),
        (
            loc.pick("插件命令", "Plugins"),
            LayoutActionCategory::Plugins,
        ),
    ]
}

pub(in crate::ui) const fn ab_no_plugin_commands(loc: UiLocale) -> &'static str {
    loc.pick(
        "当前暂无已启用的插件命令（安装或启用含命令的插件后可在此选用）",
        "No enabled plugin commands yet (install or enable a plugin that exposes commands)",
    )
}

pub(in crate::ui) const fn ab_pick_icon_section(loc: UiLocale) -> &'static str {
    loc.pick(
        "选择图标（实时同步当前主题 SVG 覆写）",
        "Choose Icon (Syncs with Active Theme SVG Overrides)",
    )
}

pub(in crate::ui) const fn ab_no_icon_btn(loc: UiLocale) -> &'static str {
    loc.pick("无图标（纯文字）", "No Icon (Text Only)")
}

pub(in crate::ui) const fn ab_custom_label(loc: UiLocale) -> &'static str {
    loc.pick("自定义文字", "Custom Label")
}

pub(in crate::ui) const fn ab_label_placeholder(loc: UiLocale) -> &'static str {
    loc.pick(
        "留空则自动使用动作名称（最多 64 字符）",
        "Leave blank to use action title (max 64 chars)",
    )
}

pub(in crate::ui) const fn ab_clear_label_btn(loc: UiLocale) -> &'static str {
    loc.pick("清空", "Clear")
}

pub(in crate::ui) const fn ab_priority_label(loc: UiLocale) -> &'static str {
    loc.pick("折叠优先级", "Fold Priority")
}

pub(in crate::ui) const fn priority_options(loc: UiLocale) -> [(&'static str, u8); 4] {
    [
        (loc.pick("常驻 0", "Pin 0"), 0),
        (loc.pick("高 1", "High 1"), 1),
        (loc.pick("中 2", "Med 2"), 2),
        (loc.pick("低 3", "Low 3"), 3),
    ]
}

pub(in crate::ui) const fn ab_preview_label(loc: UiLocale) -> &'static str {
    loc.pick("实时预览", "Live Preview")
}

pub(in crate::ui) const fn ab_has_alt_badge(loc: UiLocale) -> &'static str {
    loc.pick("含右键", "Has Right")
}

pub(in crate::ui) const fn ab_commit_btn(loc: UiLocale, editing: bool) -> &'static str {
    if editing {
        loc.pick("保存修改", "Save Changes")
    } else {
        loc.pick("添加到当前行", "Add to Row")
    }
}

pub(in crate::ui) const fn ab_updated_toast(loc: UiLocale) -> &'static str {
    loc.pick("已更新自定义动作按钮", "Updated custom action button")
}

pub(in crate::ui) const fn ab_added_toast(loc: UiLocale) -> &'static str {
    loc.pick("已添加自定义动作按钮", "Added custom action button")
}

pub(in crate::ui) const fn control_label(loc: UiLocale, id: HostControlId) -> &'static str {
    use HostControlId::*;
    match id {
        Brand => loc.pick("IRIS 品牌徽标", "IRIS Brand"),
        Breadcrumb => loc.pick("目录 / 文件路径", "Folder / File Path"),
        MediaMeta => loc.pick("编码元信息", "Codec Metadata"),
        UpdateBadge => loc.pick("更新提示胶囊", "Update Badge"),
        PresetSwitcher => loc.pick("工作区预设按钮", "Preset Switcher"),
        AlwaysOnTop => loc.pick("窗口置顶按钮", "Always on Top"),
        SidebarToggle => loc.pick("侧栏开关", "Sidebar Toggle"),
        CommandPalette => loc.pick("命令面板", "Command Palette"),
        Settings => loc.pick("设置按钮", "Settings Button"),
        Fullscreen => loc.pick("全屏切换", "Fullscreen Toggle"),
        PrevMedia => loc.pick("上一个媒体", "Previous Media"),
        NextMedia => loc.pick("下一个媒体", "Next Media"),
        PlayPause => loc.pick("播放 / 暂停", "Play / Pause"),
        SeekBack => loc.pick("单步快退", "Seek Backward"),
        SeekForward => loc.pick("单步快进", "Seek Forward"),
        FrameBack => loc.pick("上一帧", "Previous Frame"),
        FrameForward => loc.pick("下一帧", "Next Frame"),
        Timeline => loc.pick("内嵌进度条", "Inline Timeline"),
        TimeReadout => loc.pick("时间读数", "Time Readout"),
        AbLoop => loc.pick("A-B 循环标记", "A-B Loop"),
        StreamVariant => loc.pick("清晰度切换", "Stream Quality"),
        Screenshot => loc.pick("截图", "Screenshot"),
        LoopToggle => loc.pick("单曲循环", "Loop Toggle"),
        AspectCycle => loc.pick("画面比例", "Aspect Ratio"),
        Subtitles => loc.pick("字幕菜单", "Subtitles Menu"),
        AudioTrack => loc.pick("音轨菜单", "Audio Menu"),
        Speed => loc.pick("倍速菜单", "Speed Menu"),
        MoreMenu => loc.pick("更多菜单", "More Menu"),
        Volume => loc.pick("音量条与静音", "Volume & Mute"),
        MuteOnly => loc.pick("仅静音按钮", "Mute Button"),
        MediaInfo => loc.pick("媒体统计", "Media Info"),
        Favorite => loc.pick("收藏按钮", "Favorite Button"),
        PhotoCounter => loc.pick("照片序号", "Photo Counter"),
        PhotoFilmstrip => loc.pick("缩略图条开关", "Filmstrip Toggle"),
        PhotoFlipH => loc.pick("水平镜像", "Flip Horizontal"),
        PhotoRotateCw => loc.pick("顺时针旋转", "Rotate CW"),
        PhotoZoomControls => loc.pick("缩放滑块与比例", "Zoom Slider & Ratio"),
        PhotoFit => loc.pick("适应窗口", "Fit to Window"),
        PhotoActualSize => loc.pick("1:1 原始大小", "1:1 Actual Size"),
    }
}

pub(in crate::ui) fn custom_action_item_label(loc: UiLocale, name: &str) -> String {
    match loc {
        UiLocale::ZhHans => format!("自定义动作 · {name}"),
        UiLocale::En => format!("Action · {name}"),
    }
}

pub(in crate::ui) const fn spacer_item_label(loc: UiLocale) -> &'static str {
    loc.pick("弹性空白 (Spacer)", "Spacer")
}

pub(in crate::ui) const fn separator_item_label(loc: UiLocale) -> &'static str {
    loc.pick("分隔线 (Separator)", "Separator")
}

pub(in crate::ui) fn group_item_label(loc: UiLocale, pill: bool, count: usize) -> String {
    match (loc, pill) {
        (UiLocale::ZhHans, true) => format!("胶囊分组（{count} 项）"),
        (UiLocale::ZhHans, false) => format!("紧凑分组（{count} 项）"),
        (UiLocale::En, true) => format!("Pill Group ({count})"),
        (UiLocale::En, false) => format!("Compact Group ({count})"),
    }
}

pub(in crate::ui) const fn plugin_status_slot_label(loc: UiLocale) -> &'static str {
    loc.pick("插件状态槽", "Plugin Status Slot")
}

pub(in crate::ui) const fn plugin_toolbar_slot_label(loc: UiLocale) -> &'static str {
    loc.pick("插件工具栏槽", "Plugin Toolbar Slot")
}

pub(in crate::ui) const fn control_style_label(
    loc: UiLocale,
    style: ControlDisplayStyle,
) -> &'static str {
    match style {
        ControlDisplayStyle::Default => loc.pick("默认", "Default"),
        ControlDisplayStyle::IconOnly => loc.pick("仅图标", "Icon Only"),
        ControlDisplayStyle::Label => loc.pick("文字", "Label"),
        ControlDisplayStyle::Compact => loc.pick("紧凑", "Compact"),
    }
}

pub(in crate::ui) const fn control_style_options(
    loc: UiLocale,
) -> [(&'static str, ControlDisplayStyle); 4] {
    [
        (
            control_style_label(loc, ControlDisplayStyle::Default),
            ControlDisplayStyle::Default,
        ),
        (
            control_style_label(loc, ControlDisplayStyle::IconOnly),
            ControlDisplayStyle::IconOnly,
        ),
        (
            control_style_label(loc, ControlDisplayStyle::Label),
            ControlDisplayStyle::Label,
        ),
        (
            control_style_label(loc, ControlDisplayStyle::Compact),
            ControlDisplayStyle::Compact,
        ),
    ]
}

pub(in crate::ui) fn dual_action_badge(loc: UiLocale, prio: &str) -> String {
    match loc {
        UiLocale::ZhHans => format!("双动作 · {prio}"),
        UiLocale::En => format!("Dual · {prio}"),
    }
}

pub(in crate::ui) const fn pill_badge(loc: UiLocale) -> &'static str {
    loc.pick("胶囊", "Pill")
}

pub(in crate::ui) const fn slot_order_heading(loc: UiLocale) -> &'static str {
    loc.pick(
        "当前行槽位顺序（左 → 右，点击选中以调整属性）",
        "Row Slot Order (Left → Right, Click to Inspect)",
    )
}

pub(in crate::ui) const fn slot_empty_hint(loc: UiLocale) -> &'static str {
    loc.pick(
        "当前行暂无控件，请从下方勾选或点击添加动作按钮/空白/分隔线",
        "No items in this row. Check controls below or add an action button, spacer, or separator.",
    )
}

pub(in crate::ui) fn slot_inspector_title(loc: UiLocale, title: &str) -> String {
    match loc {
        UiLocale::ZhHans => format!("槽位属性 · {title}"),
        UiLocale::En => format!("Slot Properties · {title}"),
    }
}

pub(in crate::ui) const fn collapse_btn(loc: UiLocale) -> &'static str {
    loc.pick("收起", "Close")
}

pub(in crate::ui) const fn slot_prio_copy(loc: UiLocale) -> (&'static str, &'static str) {
    (
        loc.pick("响应式折叠优先级", "Responsive Fold Priority"),
        loc.pick(
            "窄窗口时数字越大的槽位越先隐藏（0 = 始终保留）",
            "Higher numbers hide first in narrow windows (0 = always visible)",
        ),
    )
}

pub(in crate::ui) const fn slot_style_copy(loc: UiLocale) -> (&'static str, &'static str) {
    (
        loc.pick("控件显示形态", "Control Display Style"),
        loc.pick(
            "控制该槽位的图标、文字标签与紧凑密度",
            "Control icon, label visibility, and compact density for this slot",
        ),
    )
}

pub(in crate::ui) fn slot_action_summary(loc: UiLocale, left: &str, right: Option<&str>) -> String {
    match (loc, right) {
        (UiLocale::ZhHans, Some(r)) => format!("左键：{left} · 右键：{r}"),
        (UiLocale::En, Some(r)) => format!("Left: {left} · Right: {r}"),
        (UiLocale::ZhHans, None) => format!("左键：{left}"),
        (UiLocale::En, None) => format!("Left: {left}"),
    }
}

pub(in crate::ui) const fn slot_edit_action_btn(loc: UiLocale) -> &'static str {
    loc.pick("编辑动作与图标…", "Edit Action & Icon…")
}

pub(in crate::ui) fn slot_group_members(loc: UiLocale, preview: &str, total_len: usize) -> String {
    if total_len > 4 {
        match loc {
            UiLocale::ZhHans => format!("组内元素：{preview} 等 {total_len} 项"),
            UiLocale::En => format!("Members: {preview} ({total_len} total)"),
        }
    } else {
        match loc {
            UiLocale::ZhHans => format!("组内元素：{preview}"),
            UiLocale::En => format!("Members: {preview}"),
        }
    }
}

pub(in crate::ui) const fn slot_pill_copy(loc: UiLocale) -> (&'static str, &'static str) {
    (
        loc.pick("胶囊外观（Pill）", "Pill Appearance"),
        loc.pick(
            "开启后为分组内控件绘制统一圆角胶囊底板与边框",
            "Draw a shared rounded pill surface and border around grouped items",
        ),
    )
}

pub(in crate::ui) const fn slot_structural_hint(loc: UiLocale) -> &'static str {
    loc.pick(
        "结构性占位槽位，可通过下方操作包入分组或跨行移动",
        "Structural placeholder slot; use actions below to group or move between rows",
    )
}

pub(in crate::ui) const fn slot_move_row_btn(loc: UiLocale, row_ix: usize) -> &'static str {
    if row_ix == 0 {
        loc.pick("移至第 2 行（下）", "Move to Row 2")
    } else {
        loc.pick("移至第 1 行（上）", "Move to Row 1")
    }
}

pub(in crate::ui) const fn slot_unwrap_grp_btn(loc: UiLocale) -> &'static str {
    loc.pick("展开分组到当前行", "Ungroup")
}

pub(in crate::ui) const fn slot_wrap_single_btn(loc: UiLocale) -> &'static str {
    loc.pick("包入胶囊分组", "Wrap in Pill")
}

pub(in crate::ui) const fn slot_wrap_pair_btn(loc: UiLocale) -> &'static str {
    loc.pick("与下一项合为胶囊", "Group with Next")
}
