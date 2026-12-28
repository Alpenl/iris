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
        "speed_down" => locale.pick("减速播放", "Decrease Speed"),
        "speed_up" => locale.pick("加速播放", "Increase Speed"),
        "reset_speed" => locale.pick("恢复原速 (1.0×)", "Reset Speed (1.0×)"),
        "hold_speed_boost" => locale.pick("按住临时倍速", "Hold for Temporary Speed"),
        "toggle_loop" => locale.pick("切换单曲循环", "Toggle Loop"),
        "cycle_playback_mode" => locale.pick("切换播放循环模式", "Cycle Playback Loop Mode"),
        "cycle_ab_loop" => locale.pick("设置或调整 A / B 点", "Set or Adjust A-B Loop"),
        "clear_ab_loop" => locale.pick("清除 A-B 循环", "Clear A-B Loop"),
        "prev_chapter" => locale.pick("上一章节", "Previous Chapter"),
        "next_chapter" => locale.pick("下一章节", "Next Chapter"),
        "next_highlight" => locale.pick("下一个高能点", "Next Highlight"),
        "play_highlights" => locale.pick("开启或退出精彩片段连播", "Toggle Highlight Playback"),
        "note_highlight" => locale.pick("高能点记笔记", "Add Highlight to Notes"),
        "jump_to_time" => locale.pick("跳转到指定时间…", "Jump to Time…"),
        "add_time_marker" => locale.pick("在当前时间添加标记", "Add Time Marker"),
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
        "toggle_mute" => locale.pick("静音 / 取消静音", "Mute / Unmute"),
        "toggle_subs" => locale.pick("显示 / 隐藏字幕", "Show / Hide Subtitles"),
        "cycle_sub" => locale.pick("切换字幕轨道", "Cycle Subtitle Track"),
        "sub_seek_prev" => locale.pick("跳到上一句字幕", "Previous Subtitle Line"),
        "sub_seek_next" => locale.pick("跳到下一句字幕", "Next Subtitle Line"),
        "sub_delay_back" => locale.pick("字幕提前 (-0.1s)", "Subtitle Earlier (-0.1s)"),
        "sub_delay_forward" => locale.pick("字幕延后 (+0.1s)", "Subtitle Later (+0.1s)"),
        "sub_delay_reset" => locale.pick("重置字幕偏移", "Reset Subtitle Delay"),
        "cycle_audio" => locale.pick("切换音轨", "Cycle Audio Track"),
        "audio_delay_back" => locale.pick("音频提前 (-0.05s)", "Audio Earlier (-0.05s)"),
        "audio_delay_forward" => locale.pick("音频延后 (+0.05s)", "Audio Later (+0.05s)"),
        "audio_delay_reset" => locale.pick("重置音画同步", "Reset Audio Delay"),
        "load_subtitle" => locale.pick("加载外挂字幕…", "Load External Subtitle…"),
        "cycle_aspect" => locale.pick("切换画面比例", "Cycle Aspect Ratio"),
        "rotate_cw" => locale.pick("顺时针旋转 90°", "Rotate 90° CW"),
        "rotate_ccw" => locale.pick("逆时针旋转 90°", "Rotate 90° CCW"),
        "toggle_hflip" => locale.pick("水平镜像翻转", "Flip Horizontally"),
        "toggle_vflip" => locale.pick("垂直镜像翻转", "Flip Vertically"),
        "photo_prev" => locale.pick("上一张照片", "Previous Photo"),
        "video_window_fit" => locale.pick("视频窗口 · 适应屏幕", "Video Window · Fit Screen"),
        "video_window_half" => locale.pick("视频窗口 · 0.5×", "Video Window · 0.5×"),
        "video_window_actual" => locale.pick("视频窗口 · 1×", "Video Window · 1×"),
        "video_window_one_half" => locale.pick("视频窗口 · 1.5×", "Video Window · 1.5×"),
        "video_window_double" => locale.pick("视频窗口 · 2×", "Video Window · 2×"),
        "photo_advance" => locale.pick(
            "下一张 / 暂停动图或轮播",
            "Next Photo / Pause Animation or Slideshow",
        ),
        "photo_next" => locale.pick("下一张照片", "Next Photo"),
        "photo_shuffle" => locale.pick("随机播放照片", "Shuffle Photos"),
        "photo_gallery" => locale.pick("打开照片图库", "Open Photo Gallery"),
        "photo_compare" => locale.pick("并排比较照片", "Compare Photos Side by Side"),
        "photo_keep_view" => locale.pick("翻页保持缩放和位置", "Keep Zoom and Position"),
        "photo_peek" => locale.pick("按住临时查看原图或全图", "Hold for Actual Size or Fit"),
        "photo_undo" => locale.pick("撤销照片标记", "Undo Photo Mark"),
        "photo_redo" => locale.pick("重做照片标记", "Redo Photo Mark"),
        "photo_reject" => locale.pick("切换照片淘汰标记", "Toggle Photo Rejection"),
        "photo_trash" => {
            if crate::platform::IS_MACOS {
                locale.pick("移至废纸篓", "Move to Trash")
            } else {
                locale.pick("移至回收站", "Move to Trash")
            }
        }
        "clear_photo_rating" => locale.pick("清除照片评分", "Clear Photo Rating"),
        "rate_photo_1" => locale.pick("照片评为 1 星", "Rate Photo 1 Star"),
        "rate_photo_2" => locale.pick("照片评为 2 星", "Rate Photo 2 Stars"),
        "rate_photo_3" => locale.pick("照片评为 3 星", "Rate Photo 3 Stars"),
        "rate_photo_4" => locale.pick("照片评为 4 星", "Rate Photo 4 Stars"),
        "rate_photo_5" => locale.pick("照片评为 5 星", "Rate Photo 5 Stars"),
        "toggle_image_size" => locale.pick("切换 1:1 原始尺寸", "Toggle 1:1 Actual Size"),
        "fit_image" => locale.pick("适应窗口大小", "Fit to Window"),
        "zoom_in" => locale.pick("放大画面", "Zoom In"),
        "zoom_out" => locale.pick("缩小画面", "Zoom Out"),
        "toggle_filmstrip" => locale.pick("显示 / 隐藏缩略图条", "Show / Hide Filmstrip"),
        "toggle_slideshow" => locale.pick("开始 / 暂停照片幻灯片", "Start / Pause Slideshow"),
        "open_prev" => locale.pick("上一个媒体", "Previous Media"),
        "open_next" => locale.pick("下一个媒体", "Next Media"),
        "open_file" => {
            if crate::platform::IS_MACOS {
                locale.pick("打开文件或文件夹…", "Open File or Folder…")
            } else {
                locale.pick("打开文件…", "Open File…")
            }
        }
        "open_folder" => locale.pick("打开文件夹…", "Open Folder…"),
        "open_url" => open_stream_label(locale),
        "import_playlist" => locale.pick(
            "导入播放列表 (.m3u / .m3u8)…",
            "Import Playlist (.m3u / .m3u8)…",
        ),
        "export_playlist" => locale.pick("导出播放队列为 .m3u8…", "Export Queue as .m3u8…"),
        "refresh_directory" => locale.pick("刷新目录", "Refresh Folder"),
        "toggle_search" => locale.pick("搜索目录", "Search Folder"),
        "toggle_favorite" => locale.pick("收藏 / 取消收藏", "Favorite / Unfavorite"),
        "take_screenshot" => locale.pick("保存当前帧截图", "Save Screenshot"),
        "new_window" => locale.pick("新建窗口", "New Window"),
        "toggle_directory" => locale.pick("展开 / 收起侧栏", "Toggle Sidebar"),
        "toggle_fullscreen" => locale.pick("切换全屏", "Toggle Fullscreen"),
        "fullscreen_display_1" => locale.pick("在显示器 1 全屏", "Fullscreen on Display 1"),
        "fullscreen_display_2" => locale.pick("在显示器 2 全屏", "Fullscreen on Display 2"),
        "ui_size_up" => locale.pick("放大界面", "Increase Interface Size"),
        "ui_size_down" => locale.pick("缩小界面", "Decrease Interface Size"),
        "ui_size_reset" => locale.pick("恢复标准大小", "Reset Interface Size"),
        "toggle_portrait_window" => locale.pick("切换竖屏小窗", "Toggle Portrait Window"),
        "cycle_window_size" => locale.pick("循环切换窗口大小", "Cycle Window Size"),
        "toggle_always_on_top" => locale.pick("切换始终置顶", "Toggle Always on Top"),
        "toggle_window_frame" => locale.pick("切换无边框窗口", "Toggle Frameless Window"),
        "toggle_info" => media_info_label(locale),
        "toggle_stats_hud" => locale.pick("统计信息浮层", "Toggle Stats HUD"),
        "cycle_preset" => locale.pick("循环切换工作区预设", "Cycle Workspace Preset"),
        "toggle_privacy_mode" => locale.pick("切换隐私模式", "Toggle Privacy Mode"),
        "open_palette" => locale.pick("打开命令面板…", "Command Palette…"),
        "open_settings" => locale.pick("打开设置…", "Settings…"),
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
        "speed_down" => "speed slower rate js jiansu beisu",
        "speed_up" => "speed faster rate js jiasu beisu",
        "reset_speed" => "speed reset normal 1x ys yuansu",
        "hold_speed_boost" => {
            "speed boost hold temporary fast 2x 2.5x 3x anzhulinshibeisu beisu jiasu 按住 临时 倍速 加速"
        }
        "toggle_loop" => "loop repeat xh xunhuan danqu",
        "cycle_playback_mode" => {
            "loop repeat shuffle next mode playback xh xunhuan suiji lianbo bofang moshi"
        }
        "cycle_ab_loop" => "ab loop point qj qujian xunhuan",
        "clear_ab_loop" => "ab clear qc qingchu",
        "prev_chapter" => "chapter prev syzj shangyizhangjie",
        "next_chapter" => "chapter next xyzj xiayizhangjie",
        "next_highlight" => "highlight gaoneng 热度 精彩 高能 Next",
        "play_highlights" => "highlight gaoneng 热度 精彩 高能 Play",
        "note_highlight" => "highlight gaoneng 热度 精彩 高能 Note",
        "jump_to_time" => "jump goto time seek timestamp tz tiaozhuan shijian",
        "add_time_marker" => "marker bookmark timestamp add bj biaoji tianjia",
        "prev_time_marker" => "marker bookmark prev syg shangyige biaoji",
        "next_time_marker" => "marker bookmark next xyg xiayige biaoji",
        "copy_markers_markdown" => "marker bookmark export markdown md copy fz fuzhi biaoji",
        "copy_markers_ffmetadata" => {
            "marker chapter export ffmetadata ffmpeg copy fz fuzhi biaoji zhangjie"
        }
        "volume_up" => "volume up louder yl yinliang",
        "volume_down" => "volume down quieter yl yinliang",
        "toggle_mute" => "mute silence jy jingyin",
        "toggle_subs" => "subtitle sub toggle zm zimu",
        "cycle_sub" => "subtitle sub track cycle zm zimu",
        "sub_seek_prev" => "subtitle cue prev zm zimu",
        "sub_seek_next" => "subtitle cue next zm zimu",
        "sub_delay_back" => "subtitle delay earlier zm zimu yanchi",
        "sub_delay_forward" => "subtitle delay later zm zimu yanchi",
        "sub_delay_reset" => "subtitle delay reset zm zimu",
        "cycle_audio" => "audio track cycle yg yingui",
        "audio_delay_back" => "audio delay sync earlier yh yinhua yanchi",
        "audio_delay_forward" => "audio delay sync later yh yinhua yanchi",
        "audio_delay_reset" => "audio delay sync reset yh yinhua",
        "load_subtitle" => "subtitle load external srt ass vtt zm zimu waigua",
        "cycle_aspect" => "aspect ratio bl bili huamian",
        "rotate_cw" => "rotate cw 90 xz xuanzhuan",
        "rotate_ccw" => "rotate ccw 90 xz xuanzhuan",
        "toggle_hflip" => "flip mirror horizontal jx jingxiang fanzhuan",
        "toggle_vflip" => "flip vertical fz fanzhuan",
        "photo_prev" => "photo image prev syz shangyizhang",
        "photo_next" => "photo image next xyz xiayizhang",
        "photo_shuffle" => "photo slideshow shuffle random 幻灯片 随机",
        "photo_gallery" => "photo gallery grid contact sheet 照片 图库 网格",
        "photo_compare" => "photo compare reference side by side 对比 参考图",
        "photo_keep_view" => "photo preserve zoom position 保持缩放",
        "photo_peek" => "photo hold peek preview 临时 原图 适应",
        "photo_undo" => "photo image mark rating undo chexiao",
        "photo_redo" => "photo image mark rating redo chongzuo",
        "photo_reject" => "photo image mark reject restore taotai 淘汰 取消",
        "photo_trash" => {
            "photo image delete remove trash recycle bin 照片 图片 删除 移至回收站 回收站 废纸篓 sc hsz fzl shanchu huishouzhan feizhilou"
        }
        id if iris_core::keymap::PHOTO_RATING_ACTIONS.contains(&id) => {
            "photo image rate rating stars 照片 图片 评分 星级 pingfen xingji"
        }
        "photo_advance" => "next photo animation pause 照片 翻页 动图",
        id if id.starts_with("video_window_") => "video window scale size 窗口 倍率 尺寸",
        "toggle_image_size" => {
            "photo image actual size 1:1 100% original pixels 照片 图片 原图 原始大小 实际尺寸 原尺寸 ys yuanshi"
        }
        "fit_image" => "photo image fit window reset zoom 照片 图片 适应窗口 还原缩放 sy shiying",
        "zoom_in" => "photo image zoom in 照片 图片 放大 fd fangda",
        "zoom_out" => "photo image zoom out 照片 图片 缩小 sx suoxiao",
        "toggle_filmstrip" => {
            "photo image filmstrip thumbnails 照片 图片 缩略图 胶片条 slt suolvetu"
        }
        "toggle_slideshow" => {
            "slideshow photo image auto play 照片 图片 幻灯片 自动播放 hdp huandengpian zhaopian"
        }
        "open_prev" => "prev media item syg shangyige",
        "open_next" => "next media item xyg xiayige",
        "open_file" => "open file folder dk dakai wenjian",
        "open_folder" => "open folder directory dir dk dakai wenjianjia mulu",
        "open_url" => "url stream network http hls wl wangluo",
        "import_playlist" => "playlist m3u m3u8 import queue dr daoru bofangliebiao duilie",
        "export_playlist" => "playlist m3u m3u8 export save queue dc daochu bofangliebiao duilie",
        "refresh_directory" => "refresh reload dir sx shuaxin mulu",
        "toggle_search" => "search filter ss sousuo",
        "toggle_favorite" => "favorite star bookmark sc shoucang",
        "take_screenshot" => "screenshot capture snapshot jt jietu",
        "new_window" => "new window multi open xjck xinjian chuangkou",
        "toggle_directory" => "sidebar directory panel cl celan mulu",
        "toggle_fullscreen" => "fullscreen qp quanping",
        "fullscreen_display_1" => "fullscreen display monitor screen 1 xianshiqi quanping",
        "fullscreen_display_2" => "fullscreen display monitor screen 2 xianshiqi quanping",
        "ui_size_up" => "ui scale zoom in larger 界面 缩放 放大 字号 jiemian fangda",
        "ui_size_down" => "ui scale zoom out smaller 界面 缩放 缩小 字号 jiemian suoxiao",
        "ui_size_reset" => "ui scale zoom reset default 界面 缩放 重置 恢复 标准 jiemian huifu",
        "toggle_portrait_window" => {
            "手机 竖屏 小窗 还原窗口 phone portrait window shouji shuping xiaochuang"
        }
        "cycle_window_size" => {
            "window size cycle default custom fullscreen enter ck chuangkou daxiao quanping huiche"
        }
        "toggle_always_on_top" => "pin always on top zd zhiding",
        "toggle_window_frame" => {
            "frameless borderless window frame titlebar wbk wubiankuang wubiaotilan chuangkou"
        }
        "toggle_info" => {
            "info stats media codec fps photo image exif metadata camera lens exposure aperture shutter focal length iso 照片信息 图片详情 拍摄参数 相机 镜头 光圈 快门 焦距 感光度 拍摄时间 元数据 xq xiangqing tongji"
        }
        "toggle_stats_hud" => {
            "stats hud overlay osd info fps bitrate codec drop frame transparent text 统计信息 统计信息浮层 浮层 透明 文字 帧率 码率 丢帧 tjxx fc"
        }
        "cycle_preset" => "preset workspace mode layout cycle ys yushe gongzuoqu moshi",
        "toggle_privacy_mode" => "privacy incognito private history clear ys yinsi wuhen lishi",
        "open_palette" => "command palette ml minglingmianban",
        "open_settings" => "settings preferences sz shezhi",
        "quit" => "quit exit close tc tuichu",
        _ => "",
    }
}

fn reserved_shortcut_label(locale: UiLocale, action_id: &str) -> &'static str {
    match action_id {
        "toggle_info" => locale.pick("媒体详情（固定快捷键）", "Media Info (Reserved)"),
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
