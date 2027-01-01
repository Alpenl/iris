//! The same typed command and keymap supply labels, search and activation.
use std::borrow::Cow;

use crate::ui::kit::Appearance;
use crate::ui::video::{DecodeChoice, color::Choice as ColorChoice};
use crate::ui::windows::ReferenceMode;
use iris_app::shortcuts::{Command, Content, Gesture, GestureAction, Group, Keymap, Scheme};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Page {
    Commands,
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
    FolderSkip(crate::ui::skip::Edit),
    Reference(ReferenceMode),
    Notes,
    TimeMarkers,
    Resume(crate::progress::Choice),
    PhotoMarks,
    Plugins,
    Sources,
    Feed,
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
            Item::FolderSkip(_) => {
                self.normal
                    && self.profile
                    && self.reference != Some(ReferenceMode::Preview)
                    && self.folder.is_some()
            }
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
        match (self.keys.as_slice(), &self.held) {
            ([], None) => String::new(),
            ([only], None) => only.clone(),
            ([], Some((_, text))) => text.clone(),
            _ => {
                let mut out = String::new();
                for key in &self.keys {
                    if !out.is_empty() {
                        out.push_str(" · ");
                    }
                    out.push_str(key);
                }
                if let Some((_, text)) = &self.held {
                    if !out.is_empty() {
                        out.push_str(" · ");
                    }
                    out.push_str(text);
                }
                out
            }
        }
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

fn content_names(content: Content) -> (&'static str, &'static str) {
    match content {
        Content::Video => ("视频", "Video"),
        Content::Audio => ("音频", "Audio"),
        Content::Image => ("图片", "Photo"),
        Content::Document => ("文档", "Document"),
        Content::Idle => ("空窗", "Idle"),
    }
}

pub(super) fn content_name(content: Content) -> &'static str {
    content_names(content).0
}

pub(super) fn content_label(content: Content, a: Appearance) -> &'static str {
    let (zh, en) = content_names(content);
    a.label(zh, en)
}

fn content_en(content: Content) -> &'static str {
    content_names(content).1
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
        match self {
            Self::Commands => a.label("命令面板", "Command palette").into(),
            Self::Decode => a
                .label("解码与隔行修复", "Decoding and deinterlacing")
                .into(),
            Self::Color => a.label("画面调节", "Picture adjustments").into(),
            Self::Account => a.label("账号与同步", "Account and sync").into(),
            #[cfg(feature = "devtools")]
            Self::AccountTrial => a.label("离线账号演练", "Offline account exercise").into(),
            Self::Guide => a.label("帮助与入门", "Getting started").into(),
            Self::Maintenance => a.label("资料导入与恢复", "Import and recovery").into(),
            Self::Repairs => a
                .label("检查并修复启动问题", "Check and repair startup")
                .into(),
            Self::Schemes => a.label("快捷键方案", "Shortcut schemes").into(),
            Self::Keys(c) if a.english() => format!("{} shortcuts", content_en(c)),
            Self::Keys(c) => format!("{}快捷键", content_name(c)),
            Self::Gesture(scope, g) => {
                format!("{} · {}", content_label(scope, a), a.label(g.zh(), g.en()))
            }
            Self::Editor(c, cmd) => {
                format!("{} · {}", content_label(c, a), a.label(cmd.zh(), cmd.en()))
            }
        }
    }
}

impl Item {
    fn describe(self, a: Appearance) -> (Cow<'static, str>, Cow<'static, str>, &'static str) {
        let pick = |zh: &'static str, en: &'static str, aliases: &'static str| {
            (Cow::Borrowed(zh), Cow::Borrowed(a.label(zh, en)), aliases)
        };
        match self {
            Self::Run(Command::TogglePrivacyMode) => pick(
                "新建隐私窗口",
                "New private window",
                "new private window 隐私模式",
            ),
            Self::Run(cmd) | Self::Page(Page::Editor(_, cmd)) => pick(cmd.zh(), cmd.en(), cmd.en()),
            Self::Page(page) => {
                let zh = page.title(Appearance::default());
                let name = if a.english() {
                    page.title(a)
                } else {
                    zh.clone()
                };
                let aliases = match page {
                    Page::Commands => "command palette",
                    Page::Decode => {
                        "video decoding hardware software hwdec deinterlace 硬件解码 软件解码 硬解 软解 去隔行 反交错"
                    }
                    Page::Color => {
                        "video color colour brightness contrast saturation gamma 视频色彩 调色 亮度 对比度 饱和度 伽马"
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
                };
                (Cow::Owned(zh), Cow::Owned(name), aliases)
            }
            Self::Audio => pick(
                "音轨与音频设置",
                "Audio settings",
                "audio tracks volume delay 音量 延迟",
            ),
            Self::Speed => pick(
                "播放速度设置",
                "Playback speed",
                "playback speed pitch 倍速 音调",
            ),
            Self::Decode(c) => (
                Cow::Borrowed(c.name(Appearance::default())),
                Cow::Borrowed(c.name(a)),
                c.keywords(),
            ),
            Self::Color(c) => (
                Cow::Borrowed(c.names().0),
                Cow::Borrowed(c.name(a)),
                c.names().1,
            ),
            Self::FolderSkip(e) => (
                Cow::Owned(e.label(false)),
                Cow::Owned(e.label(a.english())),
                "skip intro outro credits folder 片头 片尾 跳过 文件夹",
            ),
            Self::Reference(ReferenceMode::Play) => pick(
                "新建参考窗",
                "New reference window",
                "new reference window compare 对比",
            ),
            Self::Reference(ReferenceMode::Preview) => pick(
                "新建静音预览窗",
                "New silent preview window",
                "new silent preview window muted reference 参考窗",
            ),
            Self::LocalRecording(false) => pick(
                "暂停本窗口的错误计数",
                "Pause error counts in this window",
                "pause local error counts diagnostics 本机诊断",
            ),
            Self::LocalRecording(true) => pick(
                "恢复本窗口的错误计数",
                "Resume error counts in this window",
                "resume local error counts diagnostics 本机诊断",
            ),
            #[cfg(feature = "devtools")]
            Self::Trial(c) => pick(c.names().0, c.names().1, c.names().1),
            Self::Repair(_) => pick("核对修复", "Review repair", "review repair"),
            Self::Maintenance(t) => pick(t.title(false), t.title(true), t.aliases()),
            Self::Feedback => pick(
                "离线反馈",
                "Offline feedback",
                "feedback guest private 访客 问题 帮助与反馈 clear errors 清空错误计数",
            ),
            Self::Plugins => pick("插件中心", "Plugin center", "plugins extensions 扩展"),
            Self::PhotoMarks => pick(
                "当前照片评分与色标",
                "Current photo rating and color label",
                "photo rating marks color label reject undo redo 标记 淘汰 撤销 重做",
            ),
            Self::Resume(c) => (
                Cow::Owned(c.label(false)),
                Cow::Owned(c.label(a.english())),
                "resume position conflict candidate playback 进度 冲突 候选",
            ),
            Self::TimeMarkers => pick(
                "时间标记与导出",
                "Time markers and export",
                "time markers chapters copy export markdown ffmetadata 逐枚 章节 复制 跳转",
            ),
            Self::Notes => pick(
                "笔记",
                "Notes",
                "notes markdown media history draft edit window dock right split preview insert time frame caption photo point link jump recover original export 作品 随手记 媒体笔记 历史 草稿 编辑 独立窗口 贴右侧 分屏 预览 插入 时间 画面 字幕 图片位置 链接 点时间跳转 找回原文 导出",
            ),
            Self::Sources => pick(
                "浏览 WebDAV 来源",
                "Browse WebDAV sources",
                "browse webdav source",
            ),
            Self::Feed => pick("浏览合成信息流", "Browse sample feed", "browse sample feed"),
            Self::Scheme(s) => pick(scheme_name(s), scheme_name(s), s.id()),
            Self::AssignGesture(Some(act)) => pick(act.zh(), act.en(), act.en()),
            Self::AssignGesture(None) => {
                pick("清除此手势", "Clear this gesture", "clear reset gesture")
            }
            Self::Record { add: false } => {
                pick("录制主快捷键", "Record primary shortcut", "record replace")
            }
            Self::Record { add: true } => {
                pick("添加备用快捷键", "Add alternate shortcut", "record add")
            }
            Self::Reset => pick(
                "恢复此项默认键位",
                "Restore default shortcut",
                "reset default",
            ),
            Self::Disable => pick(
                "清除此项自定义与默认绑定",
                "Clear all shortcuts for this command",
                "disable clear",
            ),
            Self::Import(_) => pick("导入快捷键", "Import shortcuts", "import json"),
            Self::Export(_) => pick("导出快捷键", "Export shortcuts", "export json"),
        }
    }
}

/// Zero-heap-allocation ASCII case-insensitive substring check against a pre-lowercased needle.
/// Copies short strings into a stack buffer and uses precompiled `make_ascii_lowercase` + `str::contains`.
fn contains_ascii_ci(haystack: &str, needle_lower: &str) -> bool {
    if needle_lower.is_empty() {
        return true;
    }
    let bytes = haystack.as_bytes();
    if needle_lower.len() > bytes.len() {
        return false;
    }
    if bytes.len() <= 256 {
        let mut buf = [0_u8; 256];
        let slice = &mut buf[..bytes.len()];
        slice.copy_from_slice(bytes);
        slice.make_ascii_lowercase();
        // Lowercasing ASCII bytes preserves valid UTF-8.
        std::str::from_utf8(slice).is_ok_and(|lower| lower.contains(needle_lower))
    } else {
        haystack.to_ascii_lowercase().contains(needle_lower)
    }
}

pub(super) fn query_terms(query: &str) -> Vec<(&str, String)> {
    query
        .split_whitespace()
        .map(|term| (term, term.to_ascii_lowercase()))
        .collect()
}

pub(super) fn candidate(
    a: Appearance,
    page: Page,
    item: Item,
    content: Content,
    map: &Keymap,
    terms: &[(&str, String)],
) -> Option<Candidate> {
    let (zh, name, aliases) = item.describe(a);
    let key = match item {
        Item::Run(cmd) => Some((cmd, content)),
        Item::Page(Page::Editor(scope, cmd)) => Some((cmd, scope)),
        _ => None,
    };
    let mut originals = Vec::new();
    let mut shortcuts = Shortcuts::default();
    let hint = match (key, item) {
        (Some((cmd, scope)), _) => {
            originals = map.recorded(cmd, scope);
            // These migrated keys are now navigation. Never advertise them
            // as an effective shortcut for the command they used to invoke.
            let mut held_text = String::new();
            for orig in &originals {
                let nav = if orig.eq_ignore_ascii_case("tab") {
                    Some("TAB")
                } else if orig.eq_ignore_ascii_case("f6") {
                    Some("F6")
                } else {
                    None
                };
                if let Some(key) = nav {
                    if !held_text.is_empty() {
                        held_text.push_str(" · ");
                    }
                    if a.english() {
                        held_text.push_str(key);
                        held_text.push_str(" now navigates");
                    } else {
                        held_text.push_str("原 ");
                        held_text.push_str(key);
                        held_text.push_str(" 用于导航");
                    }
                }
            }
            shortcuts = Shortcuts {
                keys: map.keys(cmd, scope),
                held: (!held_text.is_empty()).then_some((Held::Navigation, held_text)),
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
    let matches = terms.is_empty()
        || terms.iter().all(|(raw, lower)| {
            contains_ascii_ci(&name, lower)
                || (a.english() && contains_ascii_ci(&zh, lower))
                || contains_ascii_ci(aliases, lower)
                || contains_ascii_ci(&hint, lower)
                || originals.iter().any(|o| contains_ascii_ci(o, lower))
                || key.is_some_and(|(cmd, _)| cmd.matches(raw))
        });
    matches.then(|| Candidate {
        item,
        name: name.into_owned(),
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
    if menu.repair && matches!(page, Page::Commands | Page::Maintenance) {
        items.push(Item::Page(Page::Repairs));
    }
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
            if available(Command::TogglePause) {
                items.extend([Item::Speed, Item::Audio]);
                if content == Content::Video {
                    items.extend([Item::Page(Page::Decode), Item::Page(Page::Color)]);
                    if let Some(folder) = menu.folder {
                        items.extend(folder.edits().map(Item::FolderSkip));
                    }
                }
            }
            items.extend([
                Item::Page(Page::Account),
                Item::Plugins,
                Item::Page(Page::Schemes),
            ]);
            items.extend(Content::ALL.map(|scope| Item::Page(Page::Keys(scope))));
            items.extend([Item::Page(Page::Guide), Item::Feedback]);
            if !query.trim().is_empty() {
                items.push(Item::Page(Page::Maintenance));
            }
        }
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
    let terms = query_terms(query);
    items
        .into_iter()
        .filter(|item| menu.permits(*item))
        .filter_map(|item| candidate(menu.appearance, page, item, content, map, &terms))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn normal_profile() -> Menu {
        Menu {
            normal: true,
            profile: true,
            ..Menu::default()
        }
    }

    fn rows_none(menu: Menu, page: Page, content: Content, q: &str) -> Vec<Candidate> {
        results(menu, page, content, &Keymap::default(), q, |_| false)
    }

    fn items_of(rows: &[Candidate]) -> Vec<Item> {
        rows.iter().map(|r| r.item).collect()
    }

    #[test]
    fn reference_commands_require_a_normal_primary_window_and_recheck_old_rows() {
        let main = normal_profile();
        let preview = Menu {
            reference: Some(ReferenceMode::Preview),
            ..main
        };
        for (mode, query) in [
            (ReferenceMode::Play, "参考窗 compare"),
            (ReferenceMode::Preview, "静音预览 silent"),
        ] {
            let rows = rows_none(main, Page::Commands, Content::Idle, query);
            let item = Item::Reference(mode);
            assert_eq!(items_of(&rows), [item]);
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
        for query in ["新建隐私窗口", "private window", "隐私模式"] {
            let rows = results(
                Menu::default(),
                Page::Commands,
                Content::Idle,
                &map,
                query,
                |c| c == Command::TogglePrivacyMode,
            );
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].item, Item::Run(Command::TogglePrivacyMode));
            assert_eq!(rows[0].name, "新建隐私窗口");
            assert!(!rows[0].hint.is_empty());
            assert!(rows_none(Menu::default(), Page::Commands, Content::Idle, query).is_empty());
        }
    }

    #[test]
    fn native_marks_require_an_eligible_photo_and_a_normal_profile() {
        let map = Keymap::default();
        let menu = normal_profile();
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
        let menu = normal_profile();
        let offered = |menu, content, q| {
            rows_none(menu, Page::Commands, content, q)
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
                for query in [
                    "媒体笔记 导出",
                    "notes export",
                    "草稿",
                    "点时间跳转",
                    "dock right",
                ] {
                    let rows = rows_none(menu, Page::Commands, Content::Idle, query);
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
            items_of(&results(
                Menu::default(),
                Page::Commands,
                Content::Video,
                map,
                q,
                |_| true,
            ))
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
            items_of(&results(
                Menu::default(),
                page,
                Content::Idle,
                &map,
                "",
                idle,
            ))
        };
        assert!(!entries(Page::Commands).contains(&Item::Speed));
        assert!(!entries(Page::Commands).contains(&Item::Audio));
        assert!(entries(Page::Commands).contains(&Item::Page(Page::Guide)));
        assert!(entries(Page::Guide).contains(&Item::Feedback));
        assert!(entries(Page::Guide).contains(&Item::Run(Command::OpenFolder)));
        assert!(!entries(Page::Commands).contains(&Item::Run(Command::NextHighlight)));
    }

    #[cfg(feature = "devtools")]
    #[test]
    fn account_exercise_rechecks_the_isolated_primary_window_on_every_action() {
        let active = Menu {
            trial: true,
            ..normal_profile()
        };
        let entry = Item::Page(Page::AccountTrial);
        let visible = |menu| {
            rows_none(menu, Page::Account, Content::Idle, "离线账号")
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
            assert!(rows_none(blocked, Page::AccountTrial, Content::Idle, "").is_empty());
        }
    }

    #[test]
    fn local_diagnostic_controls_recheck_the_window_before_activation() {
        for local_recording in [None, Some(false), Some(true)] {
            let menu = Menu {
                local_recording,
                ..Menu::default()
            };
            let rows = rows_none(menu, Page::Account, Content::Idle, "本机诊断");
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
        for query in ["guest sync", "账号"] {
            assert!(
                rows_none(Menu::default(), Page::Commands, Content::Idle, query)
                    .iter()
                    .any(|r| r.item == Item::Page(Page::Account))
            );
        }
        let rows = results(
            Menu::default(),
            Page::Account,
            Content::Idle,
            &Keymap::default(),
            "",
            |cmd| cmd == Command::OpenFile,
        );
        assert_eq!(
            items_of(&rows),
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
            let rows = rows_none(menu, Page::Commands, Content::Idle, query);
            let account = rows
                .iter()
                .find(|r| r.item == Item::Page(Page::Account))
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
                items_of(&rows),
                [
                    Item::Run(Command::OpenFile),
                    Item::Run(Command::OpenFolder),
                    Item::Plugins,
                    Item::Sources,
                    Item::Feedback,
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
            let rows = rows_none(Menu::default(), Page::Keys(content), Content::Idle, "space");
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
        let pages = rows_none(Menu::default(), Page::Commands, Content::Idle, "");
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
        let menu = normal_profile();
        for page in [Page::Commands]
            .into_iter()
            .chain(Content::ALL.map(Page::Keys))
        {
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
    fn palette_search_stays_bilingual_after_switching_language() {
        let menu = Menu {
            appearance: Appearance::new(Some("Test Mono")).with_english(true),
            ..Menu::default()
        };
        assert_eq!(Page::Account.title(menu.appearance), "Account and sync");
        let rows = rows_none(menu, Page::Commands, Content::Idle, "账号 sync");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].item, Item::Page(Page::Account));
        assert_eq!(rows[0].name, "Account and sync");
        assert_eq!(rows[0].hint, "Guest · Sign-in unavailable");
    }

    #[test]
    fn an_old_source_row_is_unavailable_after_losing_the_profile_or_normal_mode() {
        for (normal, profile) in [(false, false), (true, false), (false, true), (true, true)] {
            let menu = Menu {
                normal,
                profile,
                ..Default::default()
            };
            let rows = rows_none(menu, Page::Commands, Content::Idle, "");
            for (item, expected) in [(Item::Feed, normal && profile), (Item::Sources, normal)] {
                assert_eq!(menu.permits(item), expected);
                assert_eq!(rows.iter().any(|r| r.item == item), expected);
            }
        }
    }

    #[test]
    fn ascii_ci_matcher_handles_cjk_mixed_case_and_long_haystacks() {
        assert!(contains_ascii_ci("打开 File", "file"));
        assert!(contains_ascii_ci("打开 File", "打开"));
        assert!(!contains_ascii_ci("打开", "file"));
        assert!(contains_ascii_ci("abc", ""));
        let long = format!("{}TargetWord{}", "x".repeat(300), "y".repeat(20));
        assert!(contains_ascii_ci(&long, "targetword"));
        assert!(!contains_ascii_ci(&long, "missing"));
    }
}
