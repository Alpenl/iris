//! The same typed command and keymap supply labels, search and activation.
use crate::ui::kit::{Appearance, Change};
use crate::ui::video::{DecodeChoice, color::Choice as ColorChoice};
use crate::ui::windows::{PlaybackEdit, ReferenceMode};
use iris_app::shortcuts::{Command, Content, Gesture, GestureAction, Group, Keymap, Scheme};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Page {
    Commands,
    Settings,
    Appearance,
    Decode,
    Color,
    Account,
    #[cfg(feature = "devtools")]
    AccountTrial,
    Guide,
    Maintenance,
    Repairs,
    Schemes,
    Keys(Content),
    Gesture(Content, Gesture),
    Editor(Content, Command),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Item {
    Run(Command),
    Page(Page),
    Audio,
    Speed,
    Decode(DecodeChoice),
    Color(ColorChoice),
    Feedback,
    Maintenance(super::maintenance::Topic),
    Repair(usize),
    LocalRecording(bool),
    #[cfg(feature = "devtools")]
    Trial(crate::ui::account::trial::Choice),
    Playback(PlaybackEdit),
    FolderSkip(crate::ui::skip::Edit),
    Reference(ReferenceMode),
    Notes,
    TimeMarkers,
    Resume(crate::progress::Choice),
    PhotoMarks,
    Plugins,
    Sources,
    Feed,
    Adjust(Change),
    Scheme(Scheme),
    AssignGesture(Option<GestureAction>),
    Record {
        add: bool,
    },
    Reset,
    Disable,
    Import(Option<Content>),
    Export(Option<Content>),
}

#[derive(Default, Clone, Copy)]
pub(super) struct Menu {
    pub appearance: Appearance,
    pub normal: bool,
    pub repair: bool,
    pub reference: Option<ReferenceMode>,
    pub profile: bool,
    pub profile_maintenance: bool,
    #[cfg(feature = "devtools")]
    pub trial: bool,
    pub local_recording: Option<bool>,
    pub playback: Option<[PlaybackEdit; 2]>,
    pub folder: Option<crate::ui::skip::Choices>,
}

impl Menu {
    pub fn permits(self, item: Item) -> bool {
        match item {
            Item::Page(Page::Repairs) | Item::Repair(_) => {
                self.repair && !self.normal && !self.profile && self.reference.is_none()
            }
            Item::Reference(_) => self.normal && self.reference.is_none(),
            Item::Feed | Item::PhotoMarks | Item::TimeMarkers | Item::Resume(_) => {
                self.normal && self.profile && self.reference != Some(ReferenceMode::Preview)
            }
            Item::Notes => self.normal && self.profile,
            Item::Maintenance(topic) if topic.needs_profile() => {
                self.normal && self.profile && self.reference.is_none() && self.profile_maintenance
            }
            Item::Sources => self.normal,
            #[cfg(feature = "devtools")]
            Item::Page(Page::AccountTrial) | Item::Trial(_) => {
                self.trial && self.normal && self.profile && self.reference.is_none()
            }
            Item::LocalRecording(enabled) => self.local_recording == Some(!enabled),
            Item::Playback(_) => self.normal && self.profile && self.playback.is_some(),
            Item::FolderSkip(_) => {
                self.normal
                    && self.profile
                    && self.reference != Some(ReferenceMode::Preview)
                    && self.folder.is_some()
            }
            Item::Adjust(change) => self.appearance.supports(change),
            _ => true,
        }
    }
}

/// Commands worth a place at the top of the palette.
const PRIMARY: [Command; 7] = [
    Command::TogglePause,
    Command::JumpToTime,
    Command::OpenFile,
    Command::OpenFolder,
    Command::OpenSettings,
    Command::ToggleDirectory,
    Command::ToggleInfo,
];

/// Why a recorded key does not run its command.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Held {
    Navigation,
    Consent,
    Conflict,
}

/// What a row says about the shortcuts of its command.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(super) struct Shortcuts {
    pub keys: Vec<String>,
    pub held: Option<(Held, String)>,
}

impl Shortcuts {
    fn text(&self) -> String {
        let held = self.held.iter().map(|(_, text)| text.as_str());
        self.keys
            .iter()
            .map(String::as_str)
            .chain(held)
            .collect::<Vec<_>>()
            .join(" · ")
    }
}

pub(super) struct Candidate {
    pub item: Item,
    pub name: String,
    pub hint: String,
    pub shortcuts: Shortcuts,
}

impl Candidate {
    pub fn advertise(&mut self, shortcuts: Shortcuts) {
        self.hint = shortcuts.text();
        self.shortcuts = shortcuts;
    }
}

pub(super) fn content_name(content: Content) -> &'static str {
    match content {
        Content::Video => "视频",
        Content::Audio => "音频",
        Content::Image => "图片",
        Content::Document => "文档",
        Content::Idle => "空窗",
    }
}

pub(super) fn content_label(content: Content, a: Appearance) -> &'static str {
    a.label(content_name(content), content_en(content))
}

fn content_en(content: Content) -> &'static str {
    match content {
        Content::Video => "Video",
        Content::Audio => "Audio",
        Content::Image => "Photo",
        Content::Document => "Document",
        Content::Idle => "Idle",
    }
}

pub(super) fn scheme_name(scheme: Scheme) -> &'static str {
    match scheme {
        Scheme::Iris => "Iris",
        Scheme::Mpv => "mpv",
        Scheme::PotPlayer => "PotPlayer",
        Scheme::Iina => "IINA",
    }
}

impl Page {
    pub(super) fn title(self, a: Appearance) -> String {
        if a.english() {
            return match self {
                Self::Commands => "Command palette".into(),
                Self::Settings => "Settings".into(),
                Self::Appearance => "Appearance".into(),
                Self::Decode => "Decoding and deinterlacing".into(),
                Self::Color => "Picture adjustments".into(),
                Self::Account => "Account and sync".into(),
                #[cfg(feature = "devtools")]
                Self::AccountTrial => "Offline account exercise".into(),
                Self::Guide => "Getting started".into(),
                Self::Maintenance => "Import and recovery".into(),
                Self::Repairs => "Check and repair startup".into(),
                Self::Schemes => "Shortcut schemes".into(),
                Self::Keys(content) => format!("{} shortcuts", content_en(content)),
                Self::Gesture(scope, gesture) => {
                    format!("{} · {}", content_en(scope), gesture.en())
                }
                Self::Editor(content, cmd) => format!("{} · {}", content_en(content), cmd.en()),
            };
        }
        match self {
            Self::Commands => "命令面板".into(),
            Self::Settings => "设置".into(),
            Self::Appearance => "外观".into(),
            Self::Decode => "解码与隔行修复".into(),
            Self::Color => "画面调节".into(),
            Self::Account => "账号与同步".into(),
            #[cfg(feature = "devtools")]
            Self::AccountTrial => "离线账号演练".into(),
            Self::Guide => "帮助与入门".into(),
            Self::Maintenance => "资料导入与恢复".into(),
            Self::Repairs => "检查并修复启动问题".into(),
            Self::Schemes => "快捷键方案".into(),
            Self::Keys(content) => format!("{}快捷键", content_name(content)),
            Self::Gesture(scope, gesture) => format!("{} · {}", content_name(scope), gesture.zh()),
            Self::Editor(content, cmd) => format!("{} · {}", content_name(content), cmd.zh()),
        }
    }
}

impl Item {
    fn label(self) -> (String, &'static str) {
        match self {
            Self::Run(Command::TogglePrivacyMode) => {
                ("新建隐私窗口".into(), "new private window 隐私模式")
            }
            Self::Run(cmd) => (cmd.zh().into(), cmd.en()),
            Self::Page(Page::Editor(_, cmd)) => (cmd.zh().into(), cmd.en()),
            Self::Page(page) => (
                page.title(Appearance::default()),
                match page {
                    Page::Commands => "command palette",
                    Page::Settings => "settings preferences",
                    Page::Decode => {
                        "video decoding hardware software hwdec deinterlace 硬件解码 软件解码 硬解 软解 去隔行 反交错"
                    }
                    Page::Color => {
                        "video color colour brightness contrast saturation gamma 视频色彩 调色 亮度 对比度 饱和度 伽马"
                    }
                    Page::Appearance => {
                        "appearance theme language fonts size 主题 语言 字体 字号 界面大小"
                    }
                    Page::Account => {
                        "account guest sign in login sync Google GitHub private repository permissions 访客 登录 账户 云同步 私库 私有仓库 来源授权 diagnostics usage statistics automatic error reports 本机诊断 使用统计 自动错误摘要 清空错误计数"
                    }
                    #[cfg(feature = "devtools")]
                    Page::AccountTrial => "offline account exercise 模拟账号",
                    Page::Guide => "help getting started tutorial 引导",
                    Page::Repairs => {
                        "safe mode repair startup suspend plugins 安全模式 停用插件 隔离损坏偏好"
                    }
                    Page::Maintenance => {
                        "import and recovery backup back up restore repair legacy profile location folder queue favorites preferences settings 维护 导入旧资料 旧资料迁入 资料备份 修补 还原 恢复 收藏 播放队列 偏好 旧版笔记 资料位置 资料目录 备份偏好 备份设置 恢复偏好 恢复设置"
                    }
                    Page::Schemes => "keyboard shortcuts keymap bindings import export 导入 导出",
                    Page::Keys(scope) => match scope {
                        Content::Audio => {
                            "audio shortcuts mouse gestures wheel pointer 鼠标 手势 滚轮 侧键 中键"
                        }
                        Content::Image => {
                            "image photo shortcuts mouse gestures pointer 鼠标 手势 侧键 中键"
                        }
                        Content::Document => "document shortcuts",
                        Content::Video => {
                            "video shortcuts mouse gestures wheel pointer 鼠标 手势 滚轮 侧键 中键"
                        }
                        Content::Idle => "idle shortcuts",
                    },
                    Page::Editor(_, cmd) => cmd.en(),
                    Page::Gesture(_, gesture) => gesture.en(),
                },
            ),
            Self::Audio => (
                "音轨与音频设置".into(),
                "audio tracks volume delay 音量 延迟",
            ),
            Self::Speed => ("播放速度设置".into(), "playback speed pitch 倍速 音调"),
            Self::Decode(choice) => (choice.name(Appearance::default()).into(), choice.keywords()),
            Self::Color(choice) => (choice.names().0.into(), choice.names().1),
            Self::Playback(edit) => (edit.names().0.into(), edit.names().1),
            Self::FolderSkip(edit) => (
                edit.label(false),
                "skip intro outro credits folder 片头 片尾 跳过 文件夹",
            ),
            Self::Reference(ReferenceMode::Play) => {
                ("新建参考窗".into(), "new reference window compare 对比")
            }
            Self::Reference(ReferenceMode::Preview) => (
                "新建静音预览窗".into(),
                "new silent preview window muted reference 参考窗",
            ),
            Self::LocalRecording(false) => (
                "暂停本窗口的错误计数".into(),
                "pause local error counts diagnostics 本机诊断",
            ),
            Self::LocalRecording(true) => (
                "恢复本窗口的错误计数".into(),
                "resume local error counts diagnostics 本机诊断",
            ),
            #[cfg(feature = "devtools")]
            Self::Trial(choice) => (choice.names().0.into(), choice.names().1),
            Self::Repair(_) => ("核对修复".into(), "review repair"),
            Self::Maintenance(topic) => (topic.title(false).into(), topic.aliases()),
            Self::Feedback => (
                "离线反馈".into(),
                "feedback guest private 访客 问题 帮助与反馈 clear errors 清空错误计数",
            ),
            Self::Plugins => ("插件中心".into(), "plugins extensions 扩展"),
            Self::PhotoMarks => (
                "当前照片评分与色标".into(),
                "photo rating marks color label reject undo redo 标记 淘汰 撤销 重做",
            ),
            Self::Resume(choice) => (
                choice.label(false),
                "resume position conflict candidate playback 进度 冲突 候选",
            ),
            Self::TimeMarkers => (
                "时间标记与导出".into(),
                "time markers chapters copy export markdown ffmetadata 逐枚 章节 复制 跳转",
            ),
            Self::Notes => (
                "本机笔记与导出".into(),
                "notes media history draft edit export 作品 随手记 媒体笔记 历史 草稿 编辑",
            ),
            Self::Sources => ("浏览 WebDAV 来源".into(), "browse webdav source"),
            Self::Feed => ("浏览合成信息流".into(), "browse sample feed"),
            Self::Adjust(change) => (change.names().0.into(), change.names().1),
            Self::Scheme(s) => (scheme_name(s).into(), s.id()),
            Self::AssignGesture(Some(action)) => (action.zh().into(), action.en()),
            Self::AssignGesture(None) => ("清除此手势".into(), "clear reset gesture"),
            Self::Record { add: false } => ("录制主快捷键".into(), "record replace"),
            Self::Record { add: true } => ("添加备用快捷键".into(), "record add"),
            Self::Reset => ("恢复此项默认键位".into(), "reset default"),
            Self::Disable => ("清除此项自定义与默认绑定".into(), "disable clear"),
            Self::Import(_) => ("导入快捷键".into(), "import json"),
            Self::Export(_) => ("导出快捷键".into(), "export json"),
        }
    }
}

impl Item {
    fn english(self, a: Appearance) -> String {
        match self {
            Self::Run(Command::TogglePrivacyMode) => "New private window".into(),
            Self::Run(cmd) | Self::Page(Page::Editor(_, cmd)) => cmd.en().into(),
            Self::Page(page) => page.title(a),
            Self::Audio => "Audio settings".into(),
            Self::Speed => "Playback speed".into(),
            Self::Decode(choice) => choice.name(a).into(),
            Self::Color(choice) => choice.name(a).into(),
            Self::Playback(edit) => a.label(edit.names().0, edit.names().2).into(),
            Self::FolderSkip(edit) => edit.label(true),
            Self::Reference(ReferenceMode::Play) => "New reference window".into(),
            Self::Reference(ReferenceMode::Preview) => "New silent preview window".into(),
            Self::LocalRecording(false) => "Pause error counts in this window".into(),
            Self::LocalRecording(true) => "Resume error counts in this window".into(),
            #[cfg(feature = "devtools")]
            Self::Trial(choice) => choice.names().1.into(),
            Self::Repair(_) => "Review repair".into(),
            Self::Maintenance(topic) => topic.title(true).into(),
            Self::Feedback => "Offline feedback".into(),
            Self::Plugins => "Plugin center".into(),
            Self::Resume(choice) => choice.label(true),
            Self::TimeMarkers => "Time markers and export".into(),
            Self::Notes => "Local notes and export".into(),
            Self::PhotoMarks => "Current photo rating and color label".into(),
            Self::Sources => "Browse WebDAV sources".into(),
            Self::Feed => "Browse sample feed".into(),
            Self::Adjust(change) => a.title(change).into(),
            Self::Scheme(s) => scheme_name(s).into(),
            Self::AssignGesture(Some(action)) => action.en().into(),
            Self::AssignGesture(None) => "Clear this gesture".into(),
            Self::Record { add: false } => "Record primary shortcut".into(),
            Self::Record { add: true } => "Add alternate shortcut".into(),
            Self::Reset => "Restore default shortcut".into(),
            Self::Disable => "Clear all shortcuts for this command".into(),
            Self::Import(_) => "Import shortcuts".into(),
            Self::Export(_) => "Export shortcuts".into(),
        }
    }
}

pub(super) fn candidate(
    a: Appearance,
    page: Page,
    item: Item,
    content: Content,
    map: &Keymap,
    query: &str,
) -> Option<Candidate> {
    let (zh, aliases) = item.label();
    let name = if a.english() {
        item.english(a)
    } else {
        zh.clone()
    };
    let key = match item {
        Item::Run(cmd) => Some((cmd, content)),
        Item::Page(Page::Editor(scope, cmd)) => Some((cmd, scope)),
        _ => None,
    };
    let mut recorded = String::new();
    let mut shortcuts = Shortcuts::default();
    let hint = match (key, item) {
        (Some((cmd, scope)), _) => {
            let originals = map.recorded(cmd, scope);
            recorded = originals.join(" ");
            // These migrated keys are now navigation. Never advertise them
            // as an effective shortcut for the command they used to invoke.
            let held: Vec<_> = originals
                .iter()
                .filter(|key| matches!(key.to_ascii_lowercase().as_str(), "tab" | "f6"))
                .map(|key| {
                    let key = key.to_ascii_uppercase();
                    if a.english() {
                        format!("{key} now navigates")
                    } else {
                        format!("原 {key} 用于导航")
                    }
                })
                .collect();
            shortcuts = Shortcuts {
                keys: map.keys(cmd, scope),
                held: (!held.is_empty()).then(|| (Held::Navigation, held.join(" · "))),
            };
            shortcuts.text()
        }
        (_, Item::Page(Page::Gesture(scope, gesture))) => map
            .gesture(scope, gesture)
            .map_or_else(
                || a.label("未设置", "Unassigned"),
                |action| a.label(action.zh(), action.en()),
            )
            .into(),
        (_, Item::AssignGesture(action)) if matches!(page, Page::Gesture(scope, gesture) if map.gesture(scope, gesture) == action) => {
            a.label("当前设置", "Current").into()
        }
        (_, Item::Scheme(scheme)) if scheme == map.scheme() => {
            a.label("当前方案", "Current").into()
        }
        (_, Item::Page(Page::Account)) => a
            .label("访客 · 登录未启用", "Guest · Sign-in unavailable")
            .into(),
        (_, Item::Page(Page::Schemes)) => scheme_name(map.scheme()).into(),
        (_, Item::Import(Some(scope)) | Item::Export(Some(scope))) => {
            if a.english() {
                format!("{} only", content_en(scope))
            } else {
                format!("仅{}", content_name(scope))
            }
        }
        (_, Item::Maintenance(topic)) => topic.hint(a.english()).into(),
        (_, Item::Adjust(setting)) => a.value(setting).into(),
        (_, Item::Playback(edit)) => edit.value(a.english()),
        (_, Item::Reference(ReferenceMode::Play)) => a
            .label(
                "队列独立，随主窗关闭",
                "Separate queue, closes with this window",
            )
            .into(),
        (_, Item::Reference(ReferenceMode::Preview)) => a
            .label("取消静音后转为参考播放", "Unmute for reference playback")
            .into(),
        _ => String::new(),
    };
    let text = format!("{name} {zh} {aliases} {hint} {recorded}").to_ascii_lowercase();
    query
        .split_whitespace()
        .all(|term| {
            text.contains(&term.to_ascii_lowercase())
                || key.is_some_and(|(cmd, _)| cmd.matches(term))
        })
        .then_some(Candidate {
            item,
            name,
            hint,
            shortcuts,
        })
}

/// Stored extension bindings are not active shortcuts until this exact
/// installation, content scope and map have passed confirmation.
pub(super) fn extension_shortcuts(
    a: Appearance,
    map: &Keymap,
    cmd: Command,
    content: Content,
    status: iris_app::shortcuts::extension::Status,
) -> Shortcuts {
    use iris_app::shortcuts::{Chord, Focus, Route, extension::Status};
    let held = |reason, text: &str| Shortcuts {
        held: Some((reason, text.to_owned())),
        ..Shortcuts::default()
    };
    match status {
        Status::Restored if cmd.awaits_extension() && cmd.applies(content) => {
            let mut keys = Vec::new();
            for raw in map.recorded(cmd, content) {
                if let Ok(key) = Chord::parse(&raw)
                    && map.resolve(content, Focus::Content, &key) == Route::Blocked
                {
                    let text = key.display(map.host());
                    if !keys.contains(&text) {
                        keys.push(text);
                    }
                }
            }
            Shortcuts { keys, held: None }
        }
        Status::AwaitingConfirmation => {
            held(Held::Consent, a.label("快捷键待确认", "Shortcut pending"))
        }
        Status::Conflict => held(Held::Conflict, a.label("快捷键冲突", "Shortcut conflict")),
        _ => Shortcuts::default(),
    }
}

/// Commands in the order of their groups, so that each heading appears once.
fn grouped(keep: impl Fn(Command) -> bool) -> Vec<Command> {
    let mut commands: Vec<_> = Command::ALL
        .iter()
        .copied()
        .filter(|cmd| keep(*cmd))
        .collect();
    commands.sort_by_key(|cmd| cmd.group() as u8);
    commands
}

/// The heading a row belongs under while nothing is being searched for.
pub(super) fn section(page: Page, item: Item, a: Appearance) -> Option<&'static str> {
    let group = |cmd: Command| match cmd.group() {
        Group::Playback => a.label("播放", "Playback"),
        Group::AudioSub => a.label("音频与字幕", "Audio and subtitles"),
        Group::View => a.label("画面", "View"),
        Group::Photo => a.label("照片", "Photo"),
        Group::Files => a.label("文件", "Files"),
        Group::Window => a.label("窗口", "Window"),
    };
    let common = a.label("常用", "Common");
    Some(match (page, item) {
        (Page::Commands, Item::Page(Page::Repairs) | Item::TimeMarkers | Item::PhotoMarks) => {
            common
        }
        (Page::Commands, Item::Run(cmd)) if PRIMARY.contains(&cmd) => common,
        (Page::Commands, Item::Run(cmd)) => group(cmd),
        (Page::Commands, Item::Reference(_) | Item::Notes | Item::Sources | Item::Feed) => {
            a.label("工具", "Tools")
        }
        (Page::Commands, Item::Resume(_)) => a.label("续播", "Resume"),
        (Page::Commands, _) => a.label("设置", "Settings"),
        (Page::Settings, Item::Page(Page::Repairs)) => return None,
        (
            Page::Settings,
            Item::Speed
            | Item::Audio
            | Item::FolderSkip(_)
            | Item::Playback(_)
            | Item::Page(Page::Decode | Page::Color),
        ) => a.label("播放", "Playback"),
        (Page::Settings, Item::Page(Page::Schemes | Page::Keys(_))) => {
            a.label("快捷键", "Shortcuts")
        }
        (Page::Settings, Item::Page(Page::Guide | Page::Maintenance) | Item::Feedback) => {
            a.label("帮助", "Help")
        }
        (Page::Settings, _) => a.label("通用", "General"),
        (Page::Keys(_), Item::Page(Page::Gesture(..))) => a.label("鼠标手势", "Mouse gestures"),
        (Page::Keys(_), Item::Page(Page::Editor(_, cmd))) => group(cmd),
        _ => return None,
    })
}

pub(super) fn results(
    menu: Menu,
    page: Page,
    content: Content,
    map: &Keymap,
    query: &str,
    available: impl Fn(Command) -> bool,
) -> Vec<Candidate> {
    use Command::{OpenFile, OpenFolder, OpenPalette, OpenSettings};
    let mut items = Vec::new();
    if menu.repair && matches!(page, Page::Commands | Page::Settings | Page::Maintenance) {
        items.push(Item::Page(Page::Repairs));
    }
    let settings = |items: &mut Vec<Item>| {
        if available(Command::TogglePause) {
            items.extend([Item::Speed, Item::Audio]);
            if content == Content::Video {
                items.extend([Item::Page(Page::Decode), Item::Page(Page::Color)]);
                if let Some(folder) = menu.folder {
                    items.extend(folder.edits().map(Item::FolderSkip));
                }
            }
        }
        if let Some(playback) = menu.playback {
            items.extend(playback.map(Item::Playback));
        }
        items.extend([
            Item::Page(Page::Appearance),
            Item::Page(Page::Account),
            Item::Plugins,
        ]);
        if page == Page::Settings && available(Command::TogglePrivacyMode) {
            items.push(Item::Run(Command::TogglePrivacyMode));
        }
        items.push(Item::Page(Page::Schemes));
        items.extend(Content::ALL.map(|scope| Item::Page(Page::Keys(scope))));
        items.extend([Item::Page(Page::Guide), Item::Feedback]);
        if !query.trim().is_empty() {
            items.push(Item::Page(Page::Maintenance));
        }
    };
    match page {
        Page::Commands => {
            items.extend(
                PRIMARY
                    .into_iter()
                    .filter(|cmd| available(*cmd))
                    .map(Item::Run),
            );
            if matches!(content, Content::Video | Content::Audio) {
                items.push(Item::TimeMarkers);
            }
            if content == Content::Image && available(Command::ClearPhotoRating) {
                items.push(Item::PhotoMarks);
            }
            items.extend([
                Item::Reference(ReferenceMode::Play),
                Item::Reference(ReferenceMode::Preview),
                Item::Notes,
                Item::Sources,
                Item::Feed,
            ]);
            let rest =
                grouped(|cmd| !PRIMARY.contains(&cmd) && cmd != OpenPalette && available(cmd));
            items.extend(rest.into_iter().map(Item::Run));
            settings(&mut items);
        }
        Page::Settings => settings(&mut items),
        Page::Appearance => items.extend(Change::ALL.map(Item::Adjust)),
        Page::Decode => {
            if content == Content::Video && available(Command::TogglePause) {
                items.extend(DecodeChoice::ALL.map(Item::Decode));
            }
        }
        Page::Color => {
            if content == Content::Video && available(Command::TogglePause) {
                items.extend(ColorChoice::ALL.map(Item::Color));
            }
        }
        Page::Account => {
            for cmd in [OpenFile, OpenFolder] {
                if available(cmd) {
                    items.push(Item::Run(cmd));
                }
            }
            if menu.normal {
                // Existing local permission controls and the anonymous
                // address review. Opening either page never signs in.
                items.extend([Item::Plugins, Item::Sources]);
            }
            if let Some(recording) = menu.local_recording {
                items.push(Item::LocalRecording(!recording));
            }
            items.push(Item::Feedback);
            #[cfg(feature = "devtools")]
            items.push(Item::Page(Page::AccountTrial));
        }
        #[cfg(feature = "devtools")]
        Page::AccountTrial => items.extend(crate::ui::account::trial::Choice::ALL.map(Item::Trial)),
        Page::Guide => {
            items.extend([Item::Feedback, Item::Page(Page::Maintenance)]);
            for cmd in [OpenFile, OpenFolder, Command::JumpToTime, OpenSettings] {
                if available(cmd) {
                    items.push(Item::Run(cmd));
                }
            }
        }
        Page::Repairs => {}
        Page::Maintenance => items.extend(super::maintenance::Topic::ALL.map(Item::Maintenance)),
        Page::Schemes => {
            items.extend(Scheme::ALL.map(Item::Scheme));
            items.extend([Item::Import(None), Item::Export(None)]);
        }
        Page::Keys(scope) => {
            items.extend([Item::Import(Some(scope)), Item::Export(Some(scope))]);
            items.extend(
                Gesture::ALL
                    .iter()
                    .copied()
                    .filter(|gesture| !gesture.choices(scope).is_empty())
                    .map(|gesture| Item::Page(Page::Gesture(scope, gesture))),
            );
            let commands = grouped(|cmd| cmd.applies(scope) && !cmd.awaits_extension());
            items.extend(
                commands
                    .into_iter()
                    .map(|cmd| Item::Page(Page::Editor(scope, cmd))),
            );
        }
        Page::Gesture(scope, gesture) => {
            items.extend(
                gesture
                    .choices(scope)
                    .iter()
                    .copied()
                    .map(|action| Item::AssignGesture(Some(action))),
            );
            if map.gesture(scope, gesture).is_some() {
                items.push(Item::AssignGesture(None));
            }
        }
        Page::Editor(..) => items.extend([
            Item::Record { add: false },
            Item::Record { add: true },
            Item::Reset,
            Item::Disable,
        ]),
    }
    items
        .into_iter()
        .filter(|item| menu.permits(*item))
        .filter_map(|item| candidate(menu.appearance, page, item, content, map, query))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reference_commands_require_a_normal_primary_window_and_recheck_old_rows() {
        let main = Menu {
            normal: true,
            profile: true,
            ..Menu::default()
        };
        let preview = Menu {
            reference: Some(ReferenceMode::Preview),
            ..main
        };
        for (mode, query) in [
            (ReferenceMode::Play, "参考窗 compare"),
            (ReferenceMode::Preview, "静音预览 silent"),
        ] {
            let rows = results(
                main,
                Page::Commands,
                Content::Idle,
                &Keymap::default(),
                query,
                |_| false,
            );
            let item = Item::Reference(mode);
            assert_eq!(rows.iter().map(|r| r.item).collect::<Vec<_>>(), [item]);
            assert!(!Menu::default().permits(item));
            assert!(!preview.permits(item));
            assert!(
                !Menu {
                    reference: Some(ReferenceMode::Play),
                    ..main
                }
                .permits(item)
            );
        }
        assert!(!preview.permits(Item::Feed));
    }

    #[test]
    fn privacy_command_opens_a_new_window_and_respects_the_live_route() {
        let map = Keymap::default();
        for page in [Page::Commands, Page::Settings] {
            for query in ["新建隐私窗口", "private window", "隐私模式"] {
                let rows = results(Menu::default(), page, Content::Idle, &map, query, |cmd| {
                    cmd == Command::TogglePrivacyMode
                });
                assert_eq!(rows.len(), 1);
                assert_eq!(rows[0].item, Item::Run(Command::TogglePrivacyMode));
                assert_eq!(rows[0].name, "新建隐私窗口");
                assert!(!rows[0].hint.is_empty());
                assert!(
                    results(Menu::default(), page, Content::Idle, &map, query, |_| false)
                        .is_empty()
                );
            }
        }
    }

    #[test]
    fn native_marks_require_an_eligible_photo_and_a_normal_profile() {
        let map = Keymap::default();
        let menu = Menu {
            normal: true,
            profile: true,
            ..Menu::default()
        };
        let shown = |menu, content, ready, query: &str| {
            results(menu, Page::Commands, content, &map, query, |cmd| {
                ready && cmd == Command::ClearPhotoRating
            })
            .iter()
            .any(|row| row.item == Item::PhotoMarks)
        };
        assert!(shown(menu, Content::Image, true, "色标"));
        assert!(shown(menu, Content::Image, true, "photo color"));
        assert!(!shown(menu, Content::Image, false, ""));
        assert!(!shown(menu, Content::Video, true, ""));
        for blocked in [
            Menu {
                normal: false,
                ..menu
            },
            Menu {
                profile: false,
                ..menu
            },
            Menu {
                reference: Some(ReferenceMode::Preview),
                ..menu
            },
        ] {
            assert!(!shown(blocked, Content::Image, true, ""));
        }
    }

    #[test]
    fn time_marker_panel_requires_normal_profile_media_even_on_an_old_row() {
        let menu = Menu {
            normal: true,
            profile: true,
            ..Menu::default()
        };
        let offered = |menu, content, query: &str| {
            results(
                menu,
                Page::Commands,
                content,
                &Keymap::default(),
                query,
                |_| false,
            )
            .iter()
            .any(|row| row.item == Item::TimeMarkers)
        };
        assert!(offered(menu, Content::Video, "标记 导出"));
        assert!(offered(menu, Content::Audio, "markdown ffmetadata"));
        assert!(!offered(menu, Content::Video, "time_marker"));
        for other in [Content::Image, Content::Idle] {
            assert!(!offered(menu, other, ""));
        }
        for blocked in [
            Menu {
                normal: false,
                ..menu
            },
            Menu {
                profile: false,
                ..menu
            },
            Menu {
                reference: Some(ReferenceMode::Preview),
                ..menu
            },
        ] {
            assert!(!blocked.permits(Item::TimeMarkers));
            assert!(!offered(blocked, Content::Video, ""));
        }
    }

    #[test]
    fn local_works_are_available_offline_without_a_plugin_or_media() {
        for normal in [true, false] {
            for profile in [true, false] {
                let menu = Menu {
                    normal,
                    profile,
                    ..Menu::default()
                };
                for query in ["媒体笔记 导出", "notes export", "草稿"] {
                    let rows = results(
                        menu,
                        Page::Commands,
                        Content::Idle,
                        &Keymap::default(),
                        query,
                        |_| false,
                    );
                    assert_eq!(
                        rows.iter().filter(|row| row.item == Item::Notes).count(),
                        usize::from(normal && profile)
                    );
                }
            }
        }
    }

    #[test]
    fn bilingual_search_matches_every_term_and_preserves_displaced_bindings() {
        let mut map = Keymap::default();
        let find = |map: &Keymap, q: &str| {
            results(
                Menu::default(),
                Page::Commands,
                Content::Video,
                map,
                q,
                |_| true,
            )
            .into_iter()
            .map(|row| row.item)
            .collect::<Vec<_>>()
        };
        assert!(find(&map, "打开 FILE").contains(&Item::Run(Command::OpenFile)));
        assert_eq!(
            find(&map, "tab 目录"),
            [Item::Run(Command::ToggleDirectory)]
        );
        assert_eq!(find(&map, "反馈 guest"), [Item::Feedback]);
        assert!(find(&map, "volume 文件").is_empty());
        map.confirm(map.switch(Scheme::PotPlayer)).unwrap();
        assert_eq!(find(&map, "tab 信息"), [Item::Run(Command::ToggleInfo)]);
        assert_eq!(find(&map, "f6 aspect"), [Item::Run(Command::CycleAspect)]);
        assert_eq!(
            find(&map, "open_settings"),
            [Item::Run(Command::OpenSettings)]
        );
    }

    #[test]
    fn empty_and_settings_pages_do_not_simulate_unavailable_transport() {
        let map = Keymap::default();
        let idle = |cmd| {
            matches!(
                cmd,
                Command::OpenFolder | Command::OpenSettings | Command::OpenFile
            )
        };
        let entries = |page| {
            results(Menu::default(), page, Content::Idle, &map, "", idle)
                .into_iter()
                .map(|row| row.item)
                .collect::<Vec<_>>()
        };
        assert!(!entries(Page::Commands).contains(&Item::Speed));
        assert!(!entries(Page::Settings).contains(&Item::Audio));
        assert!(entries(Page::Settings).contains(&Item::Page(Page::Guide)));
        assert!(entries(Page::Guide).contains(&Item::Feedback));
        assert!(entries(Page::Guide).contains(&Item::Run(Command::OpenFolder)));
        assert!(!entries(Page::Commands).contains(&Item::Run(Command::NextHighlight)));
    }

    #[cfg(feature = "devtools")]
    #[test]
    fn account_exercise_rechecks_the_isolated_primary_window_on_every_action() {
        let active = Menu {
            normal: true,
            profile: true,
            trial: true,
            ..Menu::default()
        };
        let map = Keymap::default();
        let entry = Item::Page(Page::AccountTrial);
        let visible = |menu| {
            results(
                menu,
                Page::Account,
                Content::Idle,
                &map,
                "离线账号",
                |_| false,
            )
            .iter()
            .any(|row| row.item == entry)
        };
        assert!(visible(active));
        for blocked in [
            Menu {
                trial: false,
                ..active
            },
            Menu {
                normal: false,
                ..active
            },
            Menu {
                profile: false,
                ..active
            },
            Menu {
                reference: Some(ReferenceMode::Preview),
                ..active
            },
            Menu {
                reference: Some(ReferenceMode::Play),
                ..active
            },
        ] {
            assert!(!visible(blocked));
            assert!(!blocked.permits(entry));
            for choice in crate::ui::account::trial::Choice::ALL {
                assert!(active.permits(Item::Trial(choice)));
                assert!(!blocked.permits(Item::Trial(choice)));
            }
            assert!(
                results(blocked, Page::AccountTrial, Content::Idle, &map, "", |_| {
                    false
                })
                .is_empty()
            );
        }
    }

    #[test]
    fn local_diagnostic_controls_recheck_the_window_before_activation() {
        let map = Keymap::default();
        for local_recording in [None, Some(false), Some(true)] {
            let menu = Menu {
                local_recording,
                ..Menu::default()
            };
            let rows = results(
                menu,
                Page::Account,
                Content::Idle,
                &map,
                "本机诊断",
                |_| false,
            );
            let expected = local_recording.map(|on| Item::LocalRecording(!on));
            assert_eq!(rows.len(), usize::from(expected.is_some()));
            assert_eq!(rows.first().map(|row| row.item), expected);
            for on in [false, true] {
                let action = Item::LocalRecording(on);
                assert_eq!(menu.permits(action), Some(action) == expected);
            }
        }
    }

    #[test]
    fn guest_page_only_links_available_local_commands_and_offline_feedback() {
        let map = Keymap::default();
        for (page, query) in [(Page::Commands, "guest sync"), (Page::Settings, "账号")] {
            let rows = results(Menu::default(), page, Content::Idle, &map, query, |_| false);
            assert!(rows.iter().any(|r| r.item == Item::Page(Page::Account)));
        }
        let rows = results(
            Menu::default(),
            Page::Account,
            Content::Idle,
            &map,
            "",
            |cmd| cmd == Command::OpenFile,
        );
        assert_eq!(
            rows.iter().map(|r| r.item).collect::<Vec<_>>(),
            [Item::Run(Command::OpenFile), Item::Feedback]
        );
    }

    #[test]
    fn guest_permissions_are_local_and_source_access_starts_at_address_review() {
        let map = Keymap::default();
        let menu = Menu {
            normal: true,
            ..Menu::default()
        };
        for query in ["google", "GitHub", "私库", "来源授权"] {
            let rows = results(menu, Page::Settings, Content::Idle, &map, query, |_| false);
            let account = rows
                .iter()
                .find(|row| row.item == Item::Page(Page::Account))
                .unwrap();
            assert!(account.hint.contains("登录未启用"));
        }
        for profile in [false, true] {
            let rows = results(
                Menu { profile, ..menu },
                Page::Account,
                Content::Idle,
                &map,
                "",
                |_| true,
            );
            assert_eq!(
                rows.into_iter().map(|row| row.item).collect::<Vec<_>>(),
                [
                    Item::Run(Command::OpenFile),
                    Item::Run(Command::OpenFolder),
                    Item::Plugins,
                    Item::Sources,
                    Item::Feedback
                ]
            );
        }
        let restricted = results(
            Menu {
                normal: false,
                profile: true,
                ..menu
            },
            Page::Account,
            Content::Idle,
            &map,
            "",
            |_| true,
        );
        assert!(restricted.iter().all(|row| matches!(
            row.item,
            Item::Run(Command::OpenFile | Command::OpenFolder) | Item::Feedback
        )));
    }

    #[test]
    fn the_mouse_editor_lists_only_actions_that_the_stage_can_dispatch() {
        let menu = Menu {
            normal: true,
            ..Menu::default()
        };
        let mut map = Keymap::default();
        let page = Page::Gesture(Content::Video, Gesture::Middle);
        let choose = Item::AssignGesture(Some(GestureAction::Mute));
        let rows = results(
            menu,
            Page::Keys(Content::Video),
            Content::Idle,
            &map,
            "中键 middle",
            |_| false,
        );
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].item, Item::Page(page));
        let actions = results(menu, page, Content::Idle, &map, "mute", |_| false);
        assert_eq!(actions.len(), 1);
        assert_eq!(actions[0].item, choose);
        map.confirm(
            map.edit_gesture(Content::Video, Gesture::Middle, Some(GestureAction::Mute))
                .unwrap(),
        )
        .unwrap();
        let edits = results(menu, page, Content::Idle, &map, "", |_| false);
        assert!(
            edits
                .iter()
                .any(|row| row.item == Item::AssignGesture(None))
        );
        assert!(
            edits
                .iter()
                .any(|row| row.item == choose && row.hint == "当前设置")
        );
        assert!(
            results(
                menu,
                Page::Keys(Content::Image),
                Content::Video,
                &map,
                "wheel",
                |_| false
            )
            .is_empty()
        );
    }

    #[test]
    fn settings_expose_real_schemes_and_independent_content_scopes() {
        let map = Keymap::default();
        let schemes = results(
            Menu::default(),
            Page::Schemes,
            Content::Video,
            &map,
            "",
            |_| true,
        );
        for scheme in Scheme::ALL {
            assert!(schemes.iter().any(|row| row.item == Item::Scheme(scheme)));
        }
        for content in [Content::Audio, Content::Video, Content::Image] {
            let rows = results(
                Menu::default(),
                Page::Keys(content),
                Content::Idle,
                &map,
                "space",
                |_| false,
            );
            let cmd = if content == Content::Image {
                Command::PhotoAdvance
            } else {
                Command::TogglePause
            };
            assert!(
                rows.iter()
                    .any(|row| row.item == Item::Page(Page::Editor(content, cmd)))
            );
        }
    }

    #[test]
    fn every_scope_has_its_own_editor_and_navigation_is_not_advertised_as_active() {
        let map = Keymap::default();
        let pages = results(
            Menu::default(),
            Page::Settings,
            Content::Idle,
            &map,
            "",
            |_| false,
        );
        for scope in Content::ALL {
            assert!(
                pages
                    .iter()
                    .any(|row| row.item == Item::Page(Page::Keys(scope)))
            );
        }
        let directory = results(
            Menu::default(),
            Page::Commands,
            Content::Idle,
            &map,
            "tab 目录",
            |_| true,
        );
        assert_eq!(directory.len(), 1);
        assert_eq!(directory[0].name, Command::ToggleDirectory.zh());
        assert!(directory[0].hint.contains("用于导航"));
    }

    #[test]
    fn each_heading_covers_one_unbroken_run_of_rows() {
        let map = Keymap::default();
        let menu = Menu {
            normal: true,
            profile: true,
            ..Menu::default()
        };
        let pages = [Page::Commands, Page::Settings]
            .into_iter()
            .chain(Content::ALL.map(Page::Keys));
        for page in pages {
            for content in Content::ALL {
                let mut runs: Vec<_> = results(menu, page, content, &map, "", |_| true)
                    .iter()
                    .map(|row| section(page, row.item, menu.appearance))
                    .collect();
                runs.dedup();
                let distinct: std::collections::HashSet<_> = runs.iter().collect();
                assert_eq!(distinct.len(), runs.len(), "{page:?} {content:?} {runs:?}");
            }
        }
    }

    #[test]
    fn reserving_an_extension_key_never_displays_it_as_an_active_shortcut() {
        use iris_app::shortcuts::extension::{Availability, ExtensionBindings, Status};
        let map = Keymap::default();
        let cmd = Command::PhotoCompare;
        let owner = 42u8;
        let mut extensions = ExtensionBindings::default();
        let label = |status| {
            extension_shortcuts(Appearance::default(), &map, cmd, Content::Image, status).text()
        };
        let status = |bindings: &ExtensionBindings<u8>| {
            bindings.status(&map, cmd, Content::Image, Availability::Ready(&owner))
        };
        assert_eq!(label(status(&extensions)), "快捷键待确认");
        assert!(label(Status::Locked).is_empty());
        assert_eq!(label(Status::Conflict), "快捷键冲突");
        let review = extensions
            .review(&map, cmd, Content::Image, &owner)
            .unwrap();
        extensions.confirm(&map, review, &owner).unwrap();
        assert_eq!(label(status(&extensions)), "C");
        extensions.revoke(&owner);
        assert_eq!(label(status(&extensions)), "快捷键待确认");
    }

    #[test]
    fn appearance_search_stays_bilingual_after_switching_and_rejects_missing_fonts() {
        let map = Keymap::default();
        let mut menu = Menu::default();
        assert!(!menu.permits(Item::Adjust(Change::Mono)));
        menu.appearance = Appearance::new(Some("Test Mono"));
        menu.appearance.apply(Change::Language);
        let rows = results(
            menu,
            Page::Appearance,
            Content::Idle,
            &map,
            "主题 theme",
            |_| false,
        );
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].name, "Theme");
        assert_eq!(rows[0].hint, "Graphite Modular");
        assert_eq!(Page::Account.title(menu.appearance), "Account and sync");
        let rows = results(menu, Page::Appearance, Content::Idle, &map, "", |_| false);
        assert_eq!(rows.len(), Change::ALL.len());
    }

    #[test]
    fn an_old_source_row_is_unavailable_after_losing_the_profile_or_normal_mode() {
        let map = Keymap::default();
        for (normal, profile) in [(false, false), (true, false), (false, true), (true, true)] {
            let menu = Menu {
                normal,
                profile,
                ..Default::default()
            };
            let rows = results(menu, Page::Commands, Content::Idle, &map, "", |_| false);
            for (item, expected) in [(Item::Feed, normal && profile), (Item::Sources, normal)] {
                assert_eq!(menu.permits(item), expected);
                assert_eq!(rows.iter().any(|r| r.item == item), expected);
            }
        }
    }
}
