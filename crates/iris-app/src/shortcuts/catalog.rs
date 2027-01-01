//! Frozen 0.0.67 action IDs, media scopes and scheme data (a0453e73).
//! The label, settings row and key dispatcher all use the same identity.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Scheme {
    #[default]
    Iris,
    Mpv,
    PotPlayer,
    Iina,
}

impl Scheme {
    pub const ALL: [Self; 4] = [Self::Iris, Self::Mpv, Self::PotPlayer, Self::Iina];

    pub const fn id(self) -> &'static str {
        match self {
            Self::Iris => "iris_default",
            Self::Mpv => "mpv_classic",
            Self::PotPlayer => "pot_player",
            Self::Iina => "iina",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|s| s.id() == id)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Content {
    Video,
    Audio,
    Image,
    Document,
    Idle,
}

impl Content {
    pub const ALL: [Self; 5] = [
        Self::Video,
        Self::Audio,
        Self::Image,
        Self::Document,
        Self::Idle,
    ];
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Group {
    Playback,
    AudioSub,
    View,
    Photo,
    Files,
    Window,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Scope {
    Video,
    Image,
    Playback,
    PlaybackDoc,
    Visual,
    Viewport,
    Workspace,
    OutsideText,
    Global,
}

macro_rules! commands {
    ($($variant:ident, $id:literal, $group:ident, $scope:ident, $defaults:expr, $zh:literal, $en:literal;)+) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub enum Command { $($variant),+ }

        impl Command {
            pub const ALL: &'static [Self] = &[$(Self::$variant),+];
            pub const fn id(self) -> &'static str { match self { $(Self::$variant => $id),+ } }
            pub fn from_id(id: &str) -> Option<Self> {
                match id { $($id => Some(Self::$variant),)+ _ => None }
            }
            pub const fn zh(self) -> &'static str { match self { $(Self::$variant => $zh),+ } }
            pub const fn en(self) -> &'static str { match self { $(Self::$variant => $en),+ } }
            pub const fn group(self) -> Group { match self { $(Self::$variant => Group::$group),+ } }
            pub(super) const fn scope(self) -> Scope { match self { $(Self::$variant => Scope::$scope),+ } }
            pub const fn default_key(self, scheme: Scheme) -> &'static str {
                let keys = match self { $(Self::$variant => $defaults),+ };
                keys[scheme as usize]
            }
        }
    }
}

// Default columns are Iris, mpv, PotPlayer, IINA. Navigation ownership is
// decided at resolution, so a displaced Tab or F6 remains visible on import.
commands! {
    TogglePause, "toggle_pause", Playback, PlaybackDoc, ["space"; 4], "播放 / 暂停", "Play / Pause";
    SeekBack, "seek_back", Playback, Playback, ["left"; 4], "快退", "Seek Backward";
    SeekForward, "seek_forward", Playback, Playback, ["right"; 4], "快进", "Seek Forward";
    SeekBackLarge, "seek_back_large", Playback, Playback, ["shift-left", "down", "alt-left", "shift-left"], "大幅快退", "Large Seek Backward";
    SeekForwardLarge, "seek_forward_large", Playback, Playback, ["shift-right", "up", "alt-right", "shift-right"], "大幅快进", "Large Seek Forward";
    FrameBack, "frame_back", Playback, Video, [",", ",", "d", ","], "上一帧", "Previous Frame";
    FrameForward, "frame_forward", Playback, Video, [".", ".", "f", "."], "下一帧", "Next Frame";
    SpeedDown, "speed_down", Playback, Playback, ["[", "[", "x", "["], "减速播放", "Decrease Speed";
    SpeedUp, "speed_up", Playback, Playback, ["]", "]", "c", "]"], "加速播放", "Increase Speed";
    ResetSpeed, "reset_speed", Playback, Playback, ["backspace", "backspace", "z", "backspace"], "恢复原速 (1.0×)", "Reset Speed (1.0×)";
    HoldSpeedBoost, "hold_speed_boost", Playback, Playback, [""; 4], "按住临时倍速", "Hold for Temporary Speed";
    ToggleLoop, "toggle_loop", Playback, Playback, ["l", "shift-l", "alt-l", "secondary-l"], "切换单曲循环", "Toggle Loop";
    CyclePlaybackMode, "cycle_playback_mode", Playback, Playback, ["shift-l", "alt-shift-l", "shift-l", "shift-l"], "切换播放循环模式", "Cycle Playback Loop Mode";
    CycleAbLoop, "cycle_ab_loop", Playback, Playback, ["ctrl-shift-l"; 4], "设置或调整 A / B 点", "Set or Adjust A-B Loop";
    ClearAbLoop, "clear_ab_loop", Playback, Playback, ["ctrl-alt-shift-l"; 4], "清除 A-B 循环", "Clear A-B Loop";
    PrevChapter, "prev_chapter", Playback, Playback, ["shift-[", "pageup", "shift-pageup", "shift-["], "上一章节", "Previous Chapter";
    NextChapter, "next_chapter", Playback, Playback, ["shift-]", "pagedown", "shift-pagedown", "shift-]"], "下一章节", "Next Chapter";
    NextHighlight, "next_highlight", Playback, Playback, ["ctrl-alt-j"; 4], "下一个高能点", "Next Highlight";
    PlayHighlights, "play_highlights", Playback, Playback, ["ctrl-alt-h"; 4], "开启或退出精彩片段连播", "Toggle Highlight Playback";
    NoteHighlight, "note_highlight", Playback, Playback, ["ctrl-alt-n"; 4], "高能点记笔记", "Add Highlight to Notes";
    JumpToTime, "jump_to_time", Playback, Playback, ["secondary-g", "secondary-g", "g", "secondary-g"], "跳转到指定时间", "Jump to Time";
    NoteTime, "note_time", Playback, Playback, ["alt-t"; 4], "把当前时间记到笔记", "Add Time to Notes";
    NoteFrame, "note_frame", Playback, Visual, ["alt-f"; 4], "把画面或位置记到笔记", "Add Frame or Point to Notes";
    NoteCaption, "note_caption", Playback, Playback, ["alt-c"; 4], "把当前字幕记到笔记", "Add Subtitle to Notes";
    AddTimeMarker, "add_time_marker", Playback, Playback, ["shift-m"; 4], "在当前时间添加标记", "Add Time Marker";
    PrevTimeMarker, "prev_time_marker", Playback, Playback, ["alt-["; 4], "上一个时间标记", "Previous Time Marker";
    NextTimeMarker, "next_time_marker", Playback, Playback, ["alt-]"; 4], "下一个时间标记", "Next Time Marker";

    VolumeUp, "volume_up", AudioSub, Playback, ["up", "0", "up", "up"], "增大音量", "Volume Up";
    VolumeDown, "volume_down", AudioSub, Playback, ["down", "9", "down", "down"], "减小音量", "Volume Down";
    ToggleMute, "toggle_mute", AudioSub, Playback, ["m"; 4], "静音 / 取消静音", "Mute / Unmute";
    ToggleSubs, "toggle_subs", AudioSub, Playback, ["v", "v", "alt-h", "v"], "显示 / 隐藏字幕", "Show / Hide Subtitles";
    CycleSub, "cycle_sub", AudioSub, Video, ["j", "j", "l", "shift-s"], "切换字幕轨道", "Cycle Subtitle Track";
    SubSeekPrev, "sub_seek_prev", AudioSub, Video, ["shift-,", "ctrl-left", "shift-,", "shift-,"], "跳到上一句字幕", "Previous Subtitle Line";
    SubSeekNext, "sub_seek_next", AudioSub, Video, ["shift-.", "ctrl-right", "shift-.", "shift-."], "跳到下一句字幕", "Next Subtitle Line";
    SubDelayBack, "sub_delay_back", AudioSub, Video, ["z", "z", ",", "z"], "字幕提前 (-0.1s)", "Subtitle Earlier (-0.1s)";
    SubDelayForward, "sub_delay_forward", AudioSub, Video, ["x", "x", ".", "x"], "字幕延后 (+0.1s)", "Subtitle Later (+0.1s)";
    SubDelayReset, "sub_delay_reset", AudioSub, Video, ["shift-z", "ctrl-shift-z", "/", "shift-z"], "重置字幕偏移", "Reset Subtitle Delay";
    CycleAudio, "cycle_audio", AudioSub, Playback, ["a", "3", "a", "a"], "切换音轨", "Cycle Audio Track";
    AudioDelayBack, "audio_delay_back", AudioSub, Playback, ["alt-z", "ctrl--", "alt-,", "alt-z"], "音频提前 (-0.05s)", "Audio Earlier (-0.05s)";
    AudioDelayForward, "audio_delay_forward", AudioSub, Playback, ["alt-x", "ctrl-=", "alt-.", "alt-x"], "音频延后 (+0.05s)", "Audio Later (+0.05s)";
    AudioDelayReset, "audio_delay_reset", AudioSub, Playback, ["alt-shift-z", "ctrl-shift-0", "alt-/", "alt-shift-z"], "重置音画同步", "Reset Audio Delay";
    LoadSubtitle, "load_subtitle", AudioSub, Video, ["secondary-alt-o"; 4], "加载外挂字幕", "Load External Subtitle";

    CycleAspect, "cycle_aspect", View, Video, ["c", "shift-a", "f6", "c"], "切换画面比例", "Cycle Aspect Ratio";
    RotateCw, "rotate_cw", View, Visual, ["r", "alt-right", "alt-k", "r"], "顺时针旋转 90°", "Rotate 90° CW";
    RotateCcw, "rotate_ccw", View, Visual, ["shift-r", "alt-left", "alt-j", "shift-r"], "逆时针旋转 90°", "Rotate 90° CCW";
    ToggleHflip, "toggle_hflip", View, Visual, ["h", "alt-h", "alt-m", "h"], "水平镜像翻转", "Flip Horizontally";
    ToggleVflip, "toggle_vflip", View, Visual, ["shift-h", "alt-v", "alt-v", "shift-h"], "垂直镜像翻转", "Flip Vertically";

    VideoWindowFit, "video_window_fit", Window, Video, ["alt-shift-0"; 4], "视频窗口 · 适应屏幕", "Video Window · Fit Screen";
    VideoWindowHalf, "video_window_half", Window, Video, ["alt-shift-1"; 4], "视频窗口 · 0.5×", "Video Window · 0.5×";
    VideoWindowActual, "video_window_actual", Window, Video, ["alt-shift-2"; 4], "视频窗口 · 1×", "Video Window · 1×";
    VideoWindowOneHalf, "video_window_one_half", Window, Video, ["alt-shift-3"; 4], "视频窗口 · 1.5×", "Video Window · 1.5×";
    VideoWindowDouble, "video_window_double", Window, Video, ["alt-shift-4"; 4], "视频窗口 · 2×", "Video Window · 2×";

    PhotoAdvance, "photo_advance", Photo, Image, ["space"; 4], "下一张 / 暂停或继续动图 / 结束轮播", "Next Photo / Play or Pause Animation / End Slideshow";
    PhotoPrev, "photo_prev", Photo, Image, ["left"; 4], "上一张照片", "Previous Photo";
    PhotoNext, "photo_next", Photo, Image, ["right"; 4], "下一张照片", "Next Photo";
    ToggleImageSize, "toggle_image_size", Photo, Image, ["alt-i", "1", "alt-i", "alt-i"], "切换 1:1 原始尺寸", "Toggle 1:1 Actual Size";
    FitImage, "fit_image", Photo, Visual, ["0", "alt-0", "0", "0"], "适应窗口大小", "Fit to Window";
    ZoomIn, "zoom_in", Photo, Visual, ["="; 4], "放大画面", "Zoom In";
    ZoomOut, "zoom_out", Photo, Visual, ["-"; 4], "缩小画面", "Zoom Out";
    ToggleFilmstrip, "toggle_filmstrip", Photo, Image, ["g"; 4], "显示 / 隐藏缩略图条", "Show / Hide Filmstrip";
    ToggleSlideshow, "toggle_slideshow", Photo, Image, ["p"; 4], "开始、暂停或继续轮播", "Start, Pause or Resume Slideshow";
    PhotoShuffle, "photo_shuffle", Photo, Image, ["shift-p"; 4], "随机播放照片", "Shuffle Photos";
    PhotoGallery, "photo_gallery", Photo, Image, ["shift-g"; 4], "打开照片图库", "Open Photo Gallery";
    PhotoCompare, "photo_compare", Photo, Image, ["c"; 4], "并排比较照片", "Compare Photos Side by Side";
    PhotoKeepView, "photo_keep_view", Photo, Image, ["k"; 4], "翻页保持缩放和位置", "Keep Zoom and Position";
    PhotoPeek, "photo_peek", Photo, Image, ["z"; 4], "按住临时查看原图或全图", "Hold for Actual Size or Fit";
    ClearPhotoRating, "clear_photo_rating", Photo, Image, ["x"; 4], "清除照片评分", "Clear Photo Rating";
    RatePhoto1, "rate_photo_1", Photo, Image, ["1", "secondary-1", "1", "1"], "照片评为 1 星", "Rate Photo 1 Star";
    RatePhoto2, "rate_photo_2", Photo, Image, ["2", "secondary-2", "2", "2"], "照片评为 2 星", "Rate Photo 2 Stars";
    RatePhoto3, "rate_photo_3", Photo, Image, ["3", "secondary-3", "3", "3"], "照片评为 3 星", "Rate Photo 3 Stars";
    RatePhoto4, "rate_photo_4", Photo, Image, ["4", "secondary-4", "4", "4"], "照片评为 4 星", "Rate Photo 4 Stars";
    RatePhoto5, "rate_photo_5", Photo, Image, ["5", "secondary-5", "5", "5"], "照片评为 5 星", "Rate Photo 5 Stars";
    PhotoReject, "photo_reject", Photo, Image, ["shift-x"; 4], "切换照片淘汰标记", "Toggle Photo Rejection";
    PhotoTrash, "photo_trash", Photo, Image, ["delete"; 4], "移至回收站", "Move to Trash";
    PhotoUndo, "photo_undo", Photo, Image, ["secondary-z"; 4], "撤销照片标记", "Undo Photo Mark";
    PhotoRedo, "photo_redo", Photo, Image, ["secondary-shift-z"; 4], "重做照片标记", "Redo Photo Mark";

    OpenPrev, "open_prev", Files, Viewport, ["pageup", "shift-,", "pageup", "secondary-left"], "上一个媒体", "Previous Media";
    OpenNext, "open_next", Files, Viewport, ["pagedown", "shift-.", "pagedown", "secondary-right"], "下一个媒体", "Next Media";
    OpenFile, "open_file", Files, Workspace, ["secondary-o", "secondary-o", "f3", "secondary-o"], "打开文件", "Open File";
    OpenFolder, "open_folder", Files, Workspace, ["secondary-shift-o"; 4], "打开文件夹", "Open Folder";
    OpenUrl, "open_url", Files, Workspace, ["secondary-u"; 4], "打开网址", "Open URL";
    RefreshDirectory, "refresh_directory", Files, Workspace, ["secondary-r"; 4], "刷新目录", "Refresh Folder";
    ToggleSearch, "toggle_search", Files, Workspace, ["secondary-f"; 4], "搜索目录", "Search Folder";
    ToggleFavorite, "toggle_favorite", Files, Viewport, ["s", "shift-f", "b", "b"], "收藏 / 取消收藏", "Favorite / Unfavorite";
    TakeScreenshot, "take_screenshot", Files, Workspace, ["secondary-s", "s", "secondary-e", "secondary-s"], "保存当前帧截图", "Save Screenshot";

    NewWindow, "new_window", Window, Workspace, ["secondary-n"; 4], "新建窗口", "New Window";
    ToggleDirectory, "toggle_directory", Window, OutsideText, ["tab", "tab", "f7", "tab"], "显示或隐藏目录", "Toggle Directory";
    ToggleFullscreen, "toggle_fullscreen", Window, OutsideText, ["f", "f", "enter", "f"], "切换全屏", "Toggle Fullscreen";
    FullscreenDisplay1, "fullscreen_display_1", Window, OutsideText, ["f11"; 4], "在显示器 1 全屏", "Fullscreen on Display 1";
    FullscreenDisplay2, "fullscreen_display_2", Window, OutsideText, ["f12"; 4], "在显示器 2 全屏", "Fullscreen on Display 2";
    UiSizeUp, "ui_size_up", Window, Global, ["secondary-=", "", "secondary-=", "secondary-="], "放大界面", "Increase Interface Size";
    UiSizeDown, "ui_size_down", Window, Global, ["secondary--", "", "secondary--", "secondary--"], "缩小界面", "Decrease Interface Size";
    UiSizeReset, "ui_size_reset", Window, Global, ["secondary-0", "", "secondary-0", "secondary-0"], "恢复标准大小", "Reset Interface Size";
    CycleWindowSize, "cycle_window_size", Window, OutsideText, ["enter", "enter", "alt-enter", "enter"], "循环切换窗口大小", "Cycle Window Size";
    ToggleAlwaysOnTop, "toggle_always_on_top", Window, OutsideText, ["t", "shift-t", "t", "secondary-shift-t"], "切换始终置顶", "Toggle Always on Top";
    ToggleWindowFrame, "toggle_window_frame", Window, Workspace, ["secondary-shift-b"; 4], "切换无边框窗口", "Toggle Frameless Window";
    ToggleInfo, "toggle_info", Window, Viewport, ["i", "i", "tab", "i"], "媒体信息", "Media Info";
    ToggleStatsHud, "toggle_stats_hud", Window, Viewport, ["shift-i"; 4], "统计信息浮层", "Toggle Stats HUD";
    OpenPalette, "open_palette", Window, Workspace, ["secondary-p"; 4], "打开命令面板", "Command Palette";
    OpenSettings, "open_settings", Window, Global, ["secondary-,", "secondary-,", "f5", "secondary-,"], "打开设置", "Settings";
    CyclePreset, "cycle_preset", Window, Workspace, ["alt-w"; 4], "循环切换工作区预设", "Cycle Workspace Preset";
    TogglePrivacyMode, "toggle_privacy_mode", Window, Workspace, ["secondary-shift-n"; 4], "切换隐私模式", "Toggle Privacy Mode";
    Quit, "quit", Window, Global, ["secondary-q", "q", "secondary-q", "secondary-q"], "退出 Iris", "Quit Iris";
}

impl Command {
    pub fn applies(self, content: Content) -> bool {
        match self.scope() {
            Scope::Video => content == Content::Video,
            Scope::Image => content == Content::Image,
            Scope::Playback => matches!(content, Content::Video | Content::Audio),
            Scope::PlaybackDoc => {
                matches!(content, Content::Video | Content::Audio | Content::Document)
            }
            Scope::Visual => matches!(content, Content::Video | Content::Image),
            Scope::Viewport | Scope::Workspace | Scope::OutsideText | Scope::Global => true,
        }
    }

    pub fn matches(self, query: &str) -> bool {
        let (mut buf, mut owned) = ([0u8; 64], String::new());
        query.split_whitespace().all(|term| {
            let lower = if !term.is_ascii() {
                owned = term.to_lowercase();
                owned.as_str()
            } else if term.len() <= buf.len() {
                buf[..term.len()].copy_from_slice(term.as_bytes());
                buf[..term.len()].make_ascii_lowercase();
                std::str::from_utf8(&buf[..term.len()]).expect("valid utf8")
            } else {
                owned.clear();
                owned.push_str(term);
                owned.make_ascii_lowercase();
                owned.as_str()
            };
            self.id().contains(lower)
                || iris_base::text::contains_lowercased_needle(self.zh(), lower)
                || iris_base::text::contains_lowercased_needle(self.en(), lower)
        })
    }

    /// The original binding survives until its owning extension is authorized.
    pub fn awaits_extension(self) -> bool {
        matches!(
            self,
            Self::NextHighlight | Self::PlayHighlights | Self::NoteHighlight | Self::PhotoCompare
        )
    }

    pub(super) fn narrower_than(self, other: Self) -> bool {
        let mut strict = false;
        for content in Content::ALL {
            if self.applies(content) && !other.applies(content) {
                return false;
            }
            strict |= other.applies(content) && !self.applies(content);
        }
        strict
    }
}
