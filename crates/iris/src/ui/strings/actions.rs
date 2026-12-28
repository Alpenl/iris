//! Bilingual (`zh-Hans` / `en`) labels for keymap schemes, action categories,
//! bindable actions, reserved shortcuts, and conflict descriptions.

use iris_core::keymap::{ActionCategory, ConflictTarget, KeymapScheme};
use iris_core::locale::UiLocale;

use super::chrome::{media_info_label, open_stream_label};

pub(in crate::ui) const fn keymap_scheme_label(
    locale: UiLocale,
    scheme: KeymapScheme,
) -> &'static str {
    match scheme {
        KeymapScheme::IrisDefault => locale.pick("Iris 默认", "Iris Default"),
        KeymapScheme::MpvClassic => locale.pick("mpv 经典", "mpv Classic"),
        KeymapScheme::PotPlayer => locale.pick("PotPlayer 风格", "PotPlayer"),
        KeymapScheme::Iina => locale.pick("IINA 风格", "IINA"),
    }
}

pub(in crate::ui) const fn keymap_scheme_description(
    locale: UiLocale,
    scheme: KeymapScheme,
) -> &'static str {
    match scheme {
        KeymapScheme::IrisDefault => locale.pick(
            "兼顾视频播放、逐帧审片与照片浏览的现代默认键位",
            "Modern defaults balanced for video playback, frame review, and photo browsing",
        ),
        KeymapScheme::MpvClassic => locale.pick(
            "沿用 mpv 9/0 音量、[/] 倍速、</> 切集与 S 截图习惯",
            "Classic mpv layout: 9/0 volume, [/] speed, </> playlist, S screenshot",
        ),
        KeymapScheme::PotPlayer => locale.pick(
            "沿用 PotPlayer Z/X/C 倍速、D/F 逐帧、Enter 全屏与 F5 设置习惯",
            "PotPlayer layout: Z/X/C speed, D/F frame step, Enter fullscreen, F5 settings",
        ),
        KeymapScheme::Iina => {
            if crate::platform::IS_MACOS {
                locale.pick(
                    "沿用 macOS IINA 风格：⌘←/→ 切集、⌘L 循环、⇧S 字幕轨与 B 收藏",
                    "macOS IINA layout: ⌘←/→ prev/next, ⌘L loop, ⇧S subtitles, B favorite",
                )
            } else {
                locale.pick(
                    "沿用 IINA 风格：Ctrl+←/→ 切集、Ctrl+L 循环、Shift+S 字幕轨与 B 收藏",
                    "IINA layout: Ctrl+←/→ prev/next, Ctrl+L loop, Shift+S subtitles, B favorite",
                )
            }
        }
    }
}

pub(in crate::ui) const fn action_category_label(
    locale: UiLocale,
    category: ActionCategory,
) -> &'static str {
    match category {
        ActionCategory::Playback => locale.pick("播放与进度", "Playback & Seek"),
        ActionCategory::AudioSub => locale.pick("音频与字幕", "Audio & Subtitles"),
        ActionCategory::View => locale.pick("画面与变换", "Video & Transform"),
        ActionCategory::Photo => locale.pick("照片浏览", "Photo Browsing"),
        ActionCategory::Files => locale.pick("列表与文件", "Files & Library"),
        ActionCategory::Window => locale.pick("窗口与工作区", "Window & Workspace"),
    }
}

pub(crate) fn action_title(locale: UiLocale, id: &str) -> &'static str {
    match id {
        "toggle_pause" => locale.pick("播放 / 暂停", "Play / Pause"),
        "seek_back" => locale.pick("快退", "Seek Backward"),
        "seek_forward" => locale.pick("快进", "Seek Forward"),
        "seek_back_large" => locale.pick("大幅快退", "Large Seek Backward"),
        "seek_forward_large" => locale.pick("大幅快进", "Large Seek Forward"),
        "frame_back" => locale.pick("上一帧", "Previous Frame"),
        "frame_forward" => locale.pick("下一帧", "Next Frame"),
        "speed_down" => locale.pick("减速", "Slow Down"),
        "speed_up" => locale.pick("加速", "Speed Up"),
        "reset_speed" => locale.pick("恢复 1.0×", "Reset to 1.0×"),
        "hold_speed_boost" => locale.pick("按住临时倍速", "Hold for Temporary Speed"),
        "toggle_loop" => locale.pick("单曲循环", "Repeat One"),
        "cycle_playback_mode" => locale.pick("切换播完后行为", "Cycle End of Playback Action"),
        "cycle_ab_loop" => locale.pick("A-B 循环", "A-B Loop"),
        "clear_ab_loop" => locale.pick("清除 A-B 循环", "Clear A-B Loop"),
        "prev_chapter" => locale.pick("上一章", "Previous Chapter"),
        "next_chapter" => locale.pick("下一章", "Next Chapter"),
        "next_highlight" => locale.pick("下一个高能点", "Next Highlight"),
        "play_highlights" => locale.pick("只看高能片段", "Play Highlights Only"),
        "note_highlight" => locale.pick("高能点记笔记", "Add Highlight to Notes"),
        "jump_to_time" => locale.pick("跳到指定时间", "Jump to Time"),
        "add_time_marker" => locale.pick("添加时间标记", "Add Time Marker"),
        "prev_time_marker" => locale.pick("上一个时间标记", "Previous Time Marker"),
        "next_time_marker" => locale.pick("下一个时间标记", "Next Time Marker"),
        "copy_markers_markdown" => {
            locale.pick("复制时间标记为 Markdown", "Copy Time Markers as Markdown")
        }
        "copy_markers_ffmetadata" => locale.pick(
            "复制时间标记为 FFmetadata",
            "Copy Time Markers as FFmetadata",
        ),
        "volume_up" => locale.pick("增大音量", "Volume Up"),
        "volume_down" => locale.pick("减小音量", "Volume Down"),
        "toggle_mute" => locale.pick("静音", "Mute"),
        "toggle_subs" => locale.pick("显示 / 隐藏字幕", "Show / Hide Subtitles"),
        "cycle_sub" => locale.pick("切换字幕", "Cycle Subtitles"),
        "sub_seek_prev" => locale.pick("上一句字幕", "Previous Subtitle"),
        "sub_seek_next" => locale.pick("下一句字幕", "Next Subtitle"),
        "sub_delay_back" => locale.pick("字幕提前 0.1 秒", "Subtitles 0.1 s Earlier"),
        "sub_delay_forward" => locale.pick("字幕延后 0.1 秒", "Subtitles 0.1 s Later"),
        "sub_delay_reset" => locale.pick("字幕时间归零", "Reset Subtitle Timing"),
        "cycle_audio" => locale.pick("切换音轨", "Cycle Audio Track"),
        "audio_delay_back" => locale.pick("声音提前 0.05 秒", "Audio 0.05 s Earlier"),
        "audio_delay_forward" => locale.pick("声音延后 0.05 秒", "Audio 0.05 s Later"),
        "audio_delay_reset" => locale.pick("声音时间归零", "Reset Audio Timing"),
        "load_subtitle" => locale.pick("加载字幕文件", "Load Subtitle File"),
        "cycle_aspect" => locale.pick("画面比例", "Aspect Ratio"),
        "rotate_cw" => locale.pick("顺时针旋转", "Rotate Clockwise"),
        "rotate_ccw" => locale.pick("逆时针旋转", "Rotate Counterclockwise"),
        "toggle_hflip" => locale.pick("左右翻转", "Flip Horizontally"),
        "toggle_vflip" => locale.pick("上下翻转", "Flip Vertically"),
        "photo_prev" => locale.pick("上一张", "Previous Photo"),
        "video_window_fit" => locale.pick("窗口适应屏幕", "Fit Window to Screen"),
        "video_window_half" => locale.pick("窗口 0.5×", "Window 0.5×"),
        "video_window_actual" => locale.pick("窗口 1×", "Window 1×"),
        "video_window_one_half" => locale.pick("窗口 1.5×", "Window 1.5×"),
        "video_window_double" => locale.pick("窗口 2×", "Window 2×"),
        "photo_advance" => locale.pick(
            "下一张，或暂停动图和幻灯片",
            "Next Photo or Pause Animation and Slideshow",
        ),
        "photo_next" => locale.pick("下一张", "Next Photo"),
        "photo_shuffle" => locale.pick("幻灯片随机播放", "Shuffle Slideshow"),
        "photo_gallery" => locale.pick("图库", "Gallery"),
        "photo_compare" => locale.pick("并排比较", "Compare Side by Side"),
        "photo_keep_view" => locale.pick("翻页时保持缩放", "Keep Zoom Between Photos"),
        "photo_peek" => locale.pick("按住临时查看原图或全图", "Hold for Actual Size or Fit"),
        "photo_undo" => locale.pick("撤销标记", "Undo Mark"),
        "photo_redo" => locale.pick("重做标记", "Redo Mark"),
        "photo_reject" => locale.pick("标为淘汰", "Mark as Rejected"),
        "photo_trash" => {
            if crate::platform::IS_MACOS {
                locale.pick("移到废纸篓", "Move to Trash")
            } else {
                locale.pick("移到回收站", "Move to Trash")
            }
        }
        "clear_photo_rating" => locale.pick("清除评分", "Clear Rating"),
        "rate_photo_1" => locale.pick("评 1 星", "Rate 1 Star"),
        "rate_photo_2" => locale.pick("评 2 星", "Rate 2 Stars"),
        "rate_photo_3" => locale.pick("评 3 星", "Rate 3 Stars"),
        "rate_photo_4" => locale.pick("评 4 星", "Rate 4 Stars"),
        "rate_photo_5" => locale.pick("评 5 星", "Rate 5 Stars"),
        "toggle_image_size" => locale.pick("原始大小", "Actual Size"),
        "fit_image" => locale.pick("适应窗口", "Fit to Window"),
        "zoom_in" => locale.pick("放大画面", "Zoom In"),
        "zoom_out" => locale.pick("缩小画面", "Zoom Out"),
        "toggle_filmstrip" => locale.pick("胶片条", "Filmstrip"),
        "toggle_slideshow" => locale.pick("幻灯片", "Slideshow"),
        "open_prev" => locale.pick("上一项", "Previous Item"),
        "open_next" => locale.pick("下一项", "Next Item"),
        "open_file" => locale.pick("打开文件", "Open File"),
        "open_folder" => locale.pick("打开文件夹", "Open Folder"),
        "open_url" => open_stream_label(locale),
        "import_playlist" => locale.pick("导入播放列表", "Import Playlist"),
        "export_playlist" => locale.pick("导出队列", "Export Queue"),
        "refresh_directory" => locale.pick("刷新文件夹", "Refresh Folder"),
        "toggle_search" => locale.pick("搜索文件", "Search Files"),
        "toggle_favorite" => locale.pick("收藏 / 取消收藏", "Favorite / Unfavorite"),
        "take_screenshot" => locale.pick("截图", "Screenshot"),
        "new_window" => locale.pick("新建窗口", "New Window"),
        "toggle_directory" => locale.pick("侧栏", "Sidebar"),
        "toggle_fullscreen" => locale.pick("全屏", "Fullscreen"),
        "fullscreen_display_1" => locale.pick("在显示器 1 全屏", "Fullscreen on Display 1"),
        "fullscreen_display_2" => locale.pick("在显示器 2 全屏", "Fullscreen on Display 2"),
        "ui_size_up" => locale.pick("放大界面", "Increase Interface Size"),
        "ui_size_down" => locale.pick("缩小界面", "Decrease Interface Size"),
        "ui_size_reset" => locale.pick("界面恢复标准大小", "Reset Interface Size"),
        "cycle_window_size" => locale.pick("切换窗口大小", "Cycle Window Size"),
        "toggle_always_on_top" => locale.pick("始终置顶", "Always on Top"),
        "toggle_window_frame" => locale.pick("无边框", "Frameless"),
        "toggle_info" => media_info_label(locale),
        "toggle_stats_hud" => locale.pick("统计信息", "Statistics"),
        "cycle_preset" => locale.pick("下一个工作区预设", "Next Workspace Preset"),
        "toggle_privacy_mode" => locale.pick("隐私模式", "Privacy Mode"),
        "open_palette" => locale.pick("命令面板", "Command Palette"),
        "open_settings" => locale.pick("设置", "Settings"),
        "quit" => locale.pick("退出 Iris", "Quit Iris"),
        _ => locale.pick("快捷键操作", "Shortcut Action"),
    }
}

pub(in crate::ui) fn action_search_keywords(id: &str) -> &'static str {
    match id {
        "toggle_pause" => "play pause bf zt bofang zanting space",
        "seek_back" => "seek back rewind kt kuaitui",
        "seek_forward" => "seek forward kj kuaijin",
        "seek_back_large" => "seek back large dfkt dafukuaitui",
        "seek_forward_large" => "seek forward large dfkj dafukuaijin",
        "frame_back" => "frame prev syz shangyizhen step",
        "frame_forward" => "frame next xyz xiayizhen step",
        "speed_down" => "减速播放 Decrease Speed speed slower rate js jiansu beisu",
        "speed_up" => "加速播放 Increase Speed speed faster rate js jiasu beisu",
        "reset_speed" => "恢复原速 (1.0×) Reset Speed (1.0×) speed reset normal 1x ys yuansu",
        "hold_speed_boost" => {
            "speed boost hold temporary fast 2x 2.5x 3x anzhulinshibeisu beisu jiasu 按住 临时 倍速 加速"
        }
        "toggle_loop" => "切换单曲循环 Toggle Loop loop repeat xh xunhuan danqu",
        "cycle_playback_mode" => {
            "切换播放循环模式 Cycle Playback Loop Mode 播放模式 播完后 随机循环 顺序连播 列表循环 播完暂停 loop repeat shuffle next mode playback xh xunhuan suiji lianbo bofang moshi"
        }
        "cycle_ab_loop" => {
            "设置或调整 A / B 点 Set or Adjust A-B Loop ab loop point qj qujian xunhuan"
        }
        "clear_ab_loop" => "ab clear qc qingchu",
        "prev_chapter" => "上一章节 chapter prev syzj shangyizhangjie",
        "next_chapter" => "下一章节 chapter next xyzj xiayizhangjie",
        "next_highlight" => "highlight gaoneng 热度 精彩 高能 Next",
        "play_highlights" => {
            "开启或退出精彩片段连播 Toggle Highlight Playback highlight gaoneng 热度 精彩 高能 Play"
        }
        "note_highlight" => "highlight gaoneng 热度 精彩 高能 Note",
        "jump_to_time" => "跳转到指定时间 jump goto time seek timestamp tz tiaozhuan shijian",
        "add_time_marker" => "在当前时间添加标记 marker bookmark timestamp add bj biaoji tianjia",
        "prev_time_marker" => "marker bookmark prev syg shangyige biaoji",
        "next_time_marker" => "marker bookmark next xyg xiayige biaoji",
        "copy_markers_markdown" => "marker bookmark export markdown md copy fz fuzhi biaoji",
        "copy_markers_ffmetadata" => {
            "marker chapter export ffmetadata ffmpeg copy fz fuzhi biaoji zhangjie"
        }
        "volume_up" => "volume up louder yl yinliang",
        "volume_down" => "volume down quieter yl yinliang",
        "toggle_mute" => "静音 / 取消静音 Mute / Unmute mute silence jy jingyin",
        "toggle_subs" => "subtitle sub toggle zm zimu",
        "cycle_sub" => "切换字幕轨道 Cycle Subtitle Track subtitle sub track cycle zm zimu",
        "sub_seek_prev" => "跳到上一句字幕 Previous Subtitle Line subtitle cue prev zm zimu",
        "sub_seek_next" => "跳到下一句字幕 Next Subtitle Line subtitle cue next zm zimu",
        "sub_delay_back" => {
            "字幕提前 (-0.1s) Subtitle Earlier (-0.1s) subtitle delay earlier zm zimu yanchi"
        }
        "sub_delay_forward" => {
            "字幕延后 (+0.1s) Subtitle Later (+0.1s) subtitle delay later zm zimu yanchi"
        }
        "sub_delay_reset" => "重置字幕偏移 Reset Subtitle Delay subtitle delay reset zm zimu",
        "cycle_audio" => "audio track cycle yg yingui",
        "audio_delay_back" => {
            "音频提前 (-0.05s) Audio Earlier (-0.05s) audio delay sync earlier yh yinhua yanchi"
        }
        "audio_delay_forward" => {
            "音频延后 (+0.05s) Audio Later (+0.05s) audio delay sync later yh yinhua yanchi"
        }
        "audio_delay_reset" => "重置音画同步 Reset Audio Delay audio delay sync reset yh yinhua",
        "load_subtitle" => {
            "加载外挂字幕 Load External Subtitle subtitle load external srt ass vtt zm zimu waigua"
        }
        "cycle_aspect" => "切换画面比例 Cycle Aspect Ratio aspect ratio bl bili huamian",
        "rotate_cw" => "顺时针旋转 90° Rotate 90° CW rotate cw 90 xz xuanzhuan",
        "rotate_ccw" => "逆时针旋转 90° Rotate 90° CCW rotate ccw 90 xz xuanzhuan",
        "toggle_hflip" => "水平镜像翻转 水平翻转 flip mirror horizontal jx jingxiang fanzhuan",
        "toggle_vflip" => "垂直镜像翻转 垂直翻转 flip vertical fz fanzhuan",
        "photo_prev" => "上一张照片 photo image prev syz shangyizhang",
        "photo_next" => "下一张照片 photo image next xyz xiayizhang",
        "photo_shuffle" => "随机播放照片 Shuffle Photos photo slideshow shuffle random 幻灯片 随机",
        "photo_gallery" => {
            "打开照片图库 Open Photo Gallery photo gallery grid contact sheet 照片 图库 网格"
        }
        "photo_compare" => {
            "并排比较照片 Compare Photos Side by Side photo compare reference side by side 对比 参考图"
        }
        "photo_keep_view" => {
            "翻页保持缩放和位置 Keep Zoom and Position photo preserve zoom position 保持缩放"
        }
        "photo_peek" => "photo hold peek preview 临时 原图 适应",
        "photo_undo" => "撤销照片标记 Undo Photo Mark photo image mark rating undo chexiao",
        "photo_redo" => "重做照片标记 Redo Photo Mark photo image mark rating redo chongzuo",
        "photo_reject" => {
            "切换照片淘汰标记 Toggle Photo Rejection photo image mark reject restore taotai 淘汰 取消"
        }
        "photo_trash" => {
            "移至废纸篓 photo image delete remove trash recycle bin 照片 图片 删除 移至回收站 回收站 废纸篓 sc hsz fzl shanchu huishouzhan feizhilou"
        }
        id if iris_core::keymap::PHOTO_RATING_ACTIONS.contains(&id) => {
            "照片评为 清除照片评分 Clear Photo Rating photo image rate rating stars 照片 图片 评分 星级 pingfen xingji"
        }
        "photo_advance" => {
            "下一张 / 暂停动图或轮播 Next Photo / Pause Animation or Slideshow next photo animation pause 照片 翻页 动图"
        }
        id if id.starts_with("video_window_") => "视频窗口 Video Window scale size 窗口 倍率 尺寸",
        "toggle_image_size" => {
            "切换 1:1 原始尺寸 Toggle 1:1 Actual Size photo image actual size 1:1 100% original pixels 照片 图片 原图 原始大小 实际尺寸 原尺寸 ys yuanshi"
        }
        "fit_image" => {
            "适应窗口大小 photo image fit window reset zoom 照片 图片 适应窗口 还原缩放 sy shiying"
        }
        "zoom_in" => "photo image zoom in 照片 图片 放大 fd fangda",
        "zoom_out" => "photo image zoom out 照片 图片 缩小 sx suoxiao",
        "toggle_filmstrip" => {
            "显示 / 隐藏缩略图条 Show / Hide Filmstrip 缩略图条 photo image filmstrip thumbnails 照片 图片 缩略图 胶片条 slt suolvetu"
        }
        "toggle_slideshow" => {
            "开始 / 暂停照片幻灯片 Start / Pause Slideshow slideshow photo image auto play 照片 图片 幻灯片 自动播放 hdp huandengpian zhaopian"
        }
        "open_prev" => "上一个媒体 Previous Media prev media item syg shangyige",
        "open_next" => "下一个媒体 Next Media next media item xyg xiayige",
        "open_file" => "打开文件或文件夹 Open File or Folder open file folder dk dakai wenjian",
        "open_folder" => "open folder directory dir dk dakai wenjianjia mulu",
        "open_url" => {
            "打开网络流 Open Network Stream 打开链接 wangzhi url stream network http hls wl wangluo"
        }
        "import_playlist" => {
            "导入播放列表 (.m3u / .m3u8) Import Playlist (.m3u / .m3u8) playlist m3u m3u8 import queue dr daoru bofangliebiao duilie"
        }
        "export_playlist" => {
            "导出播放队列为 .m3u8 Export Queue as .m3u8 playlist m3u m3u8 export save queue dc daochu bofangliebiao duilie"
        }
        "refresh_directory" => "刷新目录 refresh reload dir sx shuaxin mulu",
        "toggle_search" => "搜索目录 Search Folder search filter ss sousuo",
        "toggle_favorite" => "favorite star bookmark sc shoucang",
        "take_screenshot" => "保存当前帧截图 Save Screenshot screenshot capture snapshot jt jietu",
        "new_window" => "new window multi open xjck xinjian chuangkou",
        "toggle_directory" => {
            "展开 / 收起侧栏 Toggle Sidebar sidebar directory panel cl celan mulu"
        }
        "toggle_fullscreen" => "切换全屏 Toggle Fullscreen fullscreen qp quanping",
        "fullscreen_display_1" => "fullscreen display monitor screen 1 xianshiqi quanping",
        "fullscreen_display_2" => "fullscreen display monitor screen 2 xianshiqi quanping",
        "ui_size_up" => "ui scale zoom in larger 界面 缩放 放大 字号 jiemian fangda",
        "ui_size_down" => "ui scale zoom out smaller 界面 缩放 缩小 字号 jiemian suoxiao",
        "ui_size_reset" => "ui scale zoom reset default 界面 缩放 重置 恢复 标准 jiemian huifu",
        "cycle_window_size" => {
            "循环切换窗口大小 window size cycle default custom fullscreen enter ck chuangkou daxiao quanping huiche"
        }
        "toggle_always_on_top" => "切换始终置顶 Toggle Always on Top pin always on top zd zhiding",
        "toggle_window_frame" => {
            "切换无边框窗口 Toggle Frameless Window frameless borderless window frame titlebar wbk wubiankuang wubiaotilan chuangkou"
        }
        "toggle_info" => {
            "媒体详情 照片详情 Media Details Photo Details info stats media codec fps photo image exif metadata camera lens exposure aperture shutter focal length iso 照片信息 图片详情 拍摄参数 相机 镜头 光圈 快门 焦距 感光度 拍摄时间 元数据 xq xiangqing tongji"
        }
        "toggle_stats_hud" => {
            "统计信息浮层 Toggle Stats HUD stats hud overlay osd info fps bitrate codec drop frame transparent text 统计信息 统计信息浮层 浮层 透明 文字 帧率 码率 丢帧 tjxx fc"
        }
        "cycle_preset" => {
            "循环切换工作区预设 Cycle Workspace Preset preset workspace mode layout cycle ys yushe gongzuoqu moshi"
        }
        "toggle_privacy_mode" => {
            "切换隐私模式 Toggle Privacy Mode privacy incognito private history clear ys yinsi wuhen lishi"
        }
        "open_palette" => "打开命令面板 command palette ml minglingmianban",
        "open_settings" => "打开设置 settings preferences sz shezhi",
        "quit" => "quit exit close tc tuichu",
        _ => "",
    }
}

fn reserved_shortcut_label(locale: UiLocale, action_id: &str) -> &'static str {
    match action_id {
        "toggle_info" => locale.pick("媒体信息（固定快捷键）", "Media Info (Reserved)"),
        "open_palette" => locale.pick("命令面板（固定快捷键）", "Command Palette (Reserved)"),
        "exit_fullscreen" => locale.pick("退出全屏（固定快捷键）", "Exit Fullscreen (Reserved)"),
        "reset_appearance" => locale.pick(
            "恢复默认外观（固定快捷键）",
            "Reset Default Appearance (Reserved)",
        ),
        _ => locale.pick("固定快捷键", "Reserved Shortcut"),
    }
}

l10n_fmt! {
    conflict_plugin_label(plugin_ref: &str) => ("插件命令 ({plugin_ref})", "Plugin Command ({plugin_ref})"),
    conflict_preset_label(preset_id: &str) => ("工作区预设 ({preset_id})", "Workspace Preset ({preset_id})"),
}

pub(in crate::ui) fn describe_conflict(locale: UiLocale, target: &ConflictTarget) -> String {
    match target {
        ConflictTarget::Reserved(id) => reserved_shortcut_label(locale, id).to_string(),
        ConflictTarget::Action(id) => action_title(locale, id).to_string(),
        ConflictTarget::Plugin(plugin_ref) => conflict_plugin_label(locale, plugin_ref),
        ConflictTarget::Preset(preset_id) => conflict_preset_label(locale, preset_id),
    }
}

#[cfg(test)]
mod tests {
    use super::{action_search_keywords, action_title};
    use crate::ui::SearchQuery;
    use iris_core::locale::UiLocale;

    #[test]
    fn renamed_commands_use_the_same_ids_for_search_and_display() {
        for (id, title, query) in [
            ("open_url", "打开网址", "打开网络流"),
            ("toggle_info", "媒体信息", "照片详情"),
            ("toggle_filmstrip", "胶片条", "缩略图条"),
            ("cycle_playback_mode", "切换播完后行为", "播放模式"),
            ("take_screenshot", "截图", "保存当前帧截图"),
        ] {
            assert_eq!(action_title(UiLocale::ZhHans, id), title);
            assert!(SearchQuery::new(query).matches([action_search_keywords(id)]));
        }
    }

    #[test]
    fn photo_search_terms_find_the_same_actions_in_both_languages() {
        for loc in [UiLocale::ZhHans, UiLocale::En] {
            for (id, queries) in [
                ("toggle_info", ["EXIF", "photo metadata", "拍摄参数"]),
                ("toggle_stats_hud", ["stats hud", "overlay", "统计信息"]),
                ("toggle_image_size", ["100%", "actual size", "原图"]),
                ("fit_image", ["fit window", "reset zoom", "适应窗口"]),
                ("toggle_filmstrip", ["thumbnails", "filmstrip", "缩略图"]),
                ("toggle_slideshow", ["slideshow", "auto play", "幻灯片"]),
            ] {
                let fields = [action_title(loc, id), action_search_keywords(id)];
                for query in queries {
                    assert!(SearchQuery::new(query).matches(fields), "{id} {query}");
                }
            }
        }
    }
}
