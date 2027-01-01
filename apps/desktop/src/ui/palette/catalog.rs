//! The same typed command and keymap supply labels, search and activation.
use std::{borrow::Cow, sync::OnceLock};

use crate::ui::kit::Appearance;
pub(super) use crate::ui::settings::catalog::{QueryTerm, QueryTerms};
#[cfg(test)]
use crate::ui::settings::catalog::{contains_ci as contains_ascii_ci, highlight_range_utf8};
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
        let mut parts = self
            .keys
            .iter()
            .map(String::as_str)
            .chain(self.held.iter().map(|(_, text)| text.as_str()));
        let Some(first) = parts.next() else {
            return String::new();
        };
        let mut out = String::from(first);
        for part in parts {
            out.push_str(" · ");
            out.push_str(part);
        }
        out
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
    fn static_info(self) -> Option<(&'static str, &'static str, &'static str)> {
        macro_rules! pages {
            ($( $(#[$meta:meta])* $v:ident => ($zh:literal, $en:literal, $al:literal) ),+ $(,)?) => {
                match self {
                    $( $(#[$meta])* Self::$v => Some(($zh, $en, $al)), )+
                    Self::Keys(_) | Self::Gesture(..) | Self::Editor(..) => None,
                }
            };
        }
        pages! {
            Commands => ("命令面板", "Command palette", "command palette"),
            Decode => ("解码与隔行修复", "Decoding and deinterlacing", "video decoding hardware software hwdec deinterlace 硬件解码 软件解码 硬解 软解 去隔行 反交错"),
            Color => ("画面调节", "Picture adjustments", "video color colour brightness contrast saturation gamma 视频色彩 调色 亮度 对比度 饱和度 伽马"),
            Account => ("账号与同步", "Account and sync", "account guest sign in login sync Google GitHub private repository permissions 访客 登录 账户 云同步 私库 私有仓库 来源授权 diagnostics usage statistics automatic error reports 本机诊断 使用统计 自动错误摘要 清空错误计数"),
            #[cfg(feature = "devtools")]
            AccountTrial => ("离线账号演练", "Offline account exercise", "offline account exercise 模拟账号"),
            Guide => ("帮助与入门", "Getting started", "help getting started tutorial 引导"),
            Maintenance => ("资料导入与恢复", "Import and recovery", "import and recovery backup back up restore repair legacy profile location folder queue favorites preferences settings 维护 导入旧资料 旧资料迁入 资料备份 修补 还原 恢复 收藏 播放队列 偏好 旧版笔记 资料位置 资料目录 备份偏好 备份设置 恢复偏好 恢复设置"),
            Repairs => ("检查并修复启动问题", "Check and repair startup", "safe mode repair startup suspend plugins 安全模式 停用插件 隔离损坏偏好"),
            Schemes => ("快捷键方案", "Shortcut schemes", "keyboard shortcuts keymap bindings import export 导入 导出"),
        }
    }

    fn title_cow(self, a: Appearance) -> Cow<'static, str> {
        if let Some((zh, en, _)) = self.static_info() {
            return Cow::Borrowed(a.label(zh, en));
        }
        Cow::Owned(match self {
            Self::Keys(c) if a.english() => format!("{} shortcuts", content_en(c)),
            Self::Keys(c) => format!("{}快捷键", content_name(c)),
            Self::Gesture(scope, g) => {
                format!("{} · {}", content_label(scope, a), a.label(g.zh(), g.en()))
            }
            Self::Editor(c, cmd) => {
                format!("{} · {}", content_label(c, a), a.label(cmd.zh(), cmd.en()))
            }
            _ => unreachable!(),
        })
    }

    pub(super) fn title(self, a: Appearance) -> String {
        self.title_cow(a).into_owned()
    }
}

macro_rules! static_item_table {
    ($self:expr, $a:expr; $( $(#[$meta:meta])* $pat:pat => ($zh:expr, $en:expr, $aliases:expr) ),+ $(,)?) => {
        match $self {
            $( $(#[$meta])* $pat => {
                let (zh, en, aliases) = ($zh, $en, $aliases);
                (Cow::Borrowed(zh), Cow::Borrowed($a.label(zh, en)), aliases)
            } )+
            Self::Page(_) | Self::Decode(_) | Self::Color(_) | Self::FolderSkip(_) | Self::Resume(_) => unreachable!(),
        }
    };
}

impl Item {
    fn describe(self, a: Appearance) -> (Cow<'static, str>, Cow<'static, str>, &'static str) {
        let b = Cow::Borrowed;
        match self {
            Self::Page(Page::Editor(_, cmd)) => {
                return (b(cmd.zh()), b(a.label(cmd.zh(), cmd.en())), cmd.en());
            }
            Self::Page(page) => {
                if let Some((zh, en, aliases)) = page.static_info() {
                    return (b(zh), b(a.label(zh, en)), aliases);
                }
                let zh = page.title_cow(Appearance::default());
                let name = if a.english() {
                    page.title_cow(a)
                } else {
                    zh.clone()
                };
                let aliases = match page {
                    Page::Keys(Content::Audio) => {
                        "audio shortcuts mouse gestures wheel pointer 鼠标 手势 滚轮 侧键 中键"
                    }
                    Page::Keys(Content::Video) => {
                        "video shortcuts mouse gestures wheel pointer 鼠标 手势 滚轮 侧键 中键"
                    }
                    Page::Keys(Content::Image) => {
                        "image photo shortcuts mouse gestures pointer 鼠标 手势 侧键 中键"
                    }
                    Page::Keys(Content::Document) => "document shortcuts",
                    Page::Keys(Content::Idle) => "idle shortcuts",
                    Page::Gesture(_, g) => g.en(),
                    _ => unreachable!(),
                };
                return (zh, name, aliases);
            }
            Self::Decode(c) => {
                return (b(c.name(Appearance::default())), b(c.name(a)), c.keywords());
            }
            Self::Color(c) => return (b(c.names().0), b(c.name(a)), c.names().1),
            Self::FolderSkip(e) => {
                return (
                    Cow::Owned(e.label(false)),
                    Cow::Owned(e.label(a.english())),
                    "skip intro outro credits folder 片头 片尾 跳过 文件夹",
                );
            }
            Self::Resume(c) => {
                return (
                    Cow::Owned(c.label(false)),
                    Cow::Owned(c.label(a.english())),
                    "resume position conflict candidate playback 进度 冲突 候选",
                );
            }
            _ => {}
        }
        static_item_table! { self, a;
            Self::Run(Command::TogglePrivacyMode) => ("新建隐私窗口", "New private window", "new private window 隐私模式"),
            Self::Run(cmd) => (cmd.zh(), cmd.en(), cmd.en()),
            Self::Audio => ("音轨与音频设置", "Audio settings", "audio tracks volume delay 音量 延迟"),
            Self::Speed => ("播放速度设置", "Playback speed", "playback speed pitch 倍速 音调"),
            Self::Reference(ReferenceMode::Play) => ("新建参考窗", "New reference window", "new reference window compare 对比"),
            Self::Reference(ReferenceMode::Preview) => ("新建静音预览窗", "New silent preview window", "new silent preview window muted reference 参考窗"),
            Self::LocalRecording(false) => ("暂停本窗口的错误计数", "Pause error counts in this window", "pause local error counts diagnostics 本机诊断"),
            Self::LocalRecording(true) => ("恢复本窗口的错误计数", "Resume error counts in this window", "resume local error counts diagnostics 本机诊断"),
            #[cfg(feature = "devtools")]
            Self::Trial(c) => (c.names().0, c.names().1, c.names().1),
            Self::Repair(_) => ("核对修复", "Review repair", "review repair"),
            Self::Maintenance(t) => (t.title(false), t.title(true), t.aliases()),
            Self::Feedback => ("离线反馈", "Offline feedback", "feedback guest private 访客 问题 帮助与反馈 clear errors 清空错误计数"),
            Self::Plugins => ("插件中心", "Plugin center", "plugins extensions 扩展"),
            Self::PhotoMarks => ("当前照片评分与色标", "Current photo rating and color label", "photo rating marks color label reject undo redo 标记 淘汰 撤销 重做"),
            Self::TimeMarkers => ("时间标记与导出", "Time markers and export", "time markers chapters copy export markdown ffmetadata 逐枚 章节 复制 跳转"),
            Self::Notes => ("笔记", "Notes", "notes markdown media history draft edit window dock right split preview insert time frame caption photo point link jump recover original export 作品 随手记 媒体笔记 历史 草稿 编辑 独立窗口 贴右侧 分屏 预览 插入 时间 画面 字幕 图片位置 链接 点时间跳转 找回原文 导出"),
            Self::Sources => ("浏览 WebDAV 来源", "Browse WebDAV sources", "browse webdav source"),
            Self::Feed => ("浏览合成信息流", "Browse sample feed", "browse sample feed"),
            Self::Scheme(s) => (scheme_name(s), scheme_name(s), s.id()),
            Self::AssignGesture(Some(act)) => (act.zh(), act.en(), act.en()),
            Self::AssignGesture(None) => ("清除此手势", "Clear this gesture", "clear reset gesture"),
            Self::Record { add: false } => ("录制主快捷键", "Record primary shortcut", "record replace"),
            Self::Record { add: true } => ("添加备用快捷键", "Add alternate shortcut", "record add"),
            Self::Reset => ("恢复此项默认键位", "Restore default shortcut", "reset default"),
            Self::Disable => ("清除此项自定义与默认绑定", "Clear all shortcuts for this command", "disable clear"),
            Self::Import(_) => ("导入快捷键", "Import shortcuts", "import json"),
            Self::Export(_) => ("导出快捷键", "Export shortcuts", "export json"),
        }
    }
}

pub(super) fn query_terms(query: &str) -> QueryTerms {
    QueryTerms::parse(query)
}

fn static_item_hint(
    a: Appearance,
    page: Page,
    item: Item,
    map: &Keymap,
) -> Option<Cow<'static, str>> {
    Some(match item {
        Item::Page(Page::Gesture(scope, gesture)) => {
            Cow::Borrowed(map.gesture(scope, gesture).map_or_else(
                || a.label("未设置", "Unassigned"),
                |action| a.label(action.zh(), action.en()),
            ))
        }
        Item::AssignGesture(action) if matches!(page, Page::Gesture(scope, gesture) if map.gesture(scope, gesture) == action) => {
            Cow::Borrowed(a.label("当前设置", "Current"))
        }
        Item::Scheme(scheme) if scheme == map.scheme() => {
            Cow::Borrowed(a.label("当前方案", "Current"))
        }
        Item::Page(Page::Account) => {
            Cow::Borrowed(a.label("访客 · 登录未启用", "Guest · Sign-in unavailable"))
        }
        Item::Page(Page::Schemes) => Cow::Borrowed(scheme_name(map.scheme())),
        Item::Import(Some(scope)) | Item::Export(Some(scope)) => Cow::Owned(if a.english() {
            format!("{} only", content_en(scope))
        } else {
            format!("仅{}", content_name(scope))
        }),
        Item::Maintenance(topic) => Cow::Borrowed(topic.hint(a.english())),
        Item::Reference(ReferenceMode::Play) => Cow::Borrowed(a.label(
            "队列独立，随主窗关闭",
            "Separate queue, closes with this window",
        )),
        Item::Reference(ReferenceMode::Preview) => {
            Cow::Borrowed(a.label("取消静音后转为参考播放", "Unmute for reference playback"))
        }
        _ => return None,
    })
}

fn build_nav_held(originals: &[String], english: bool) -> Option<(Held, String)> {
    let mut held_text = String::new();
    for orig in originals {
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
            if english {
                held_text.push_str(key);
                held_text.push_str(" now navigates");
            } else {
                held_text.push_str("原 ");
                held_text.push_str(key);
                held_text.push_str(" 用于导航");
            }
        }
    }
    (!held_text.is_empty()).then_some((Held::Navigation, held_text))
}

struct CmdCacheEntry {
    originals: Vec<String>,
    shortcuts: Shortcuts,
    hint: String,
    query_score: Option<Option<u16>>,
}

/// Per-search lazy cache of `(Command, Content)` shortcut bindings and match score.
pub(super) struct CmdCache {
    slots: Vec<Option<CmdCacheEntry>>,
}

impl CmdCache {
    pub(super) fn new() -> Self {
        Self {
            slots: std::iter::repeat_with(|| None)
                .take(Command::ALL.len() * Content::ALL.len())
                .collect(),
        }
    }

    #[inline]
    fn get_mut<'a>(
        &'a mut self,
        map: &Keymap,
        english: bool,
        cmd: Command,
        scope: Content,
    ) -> &'a mut CmdCacheEntry {
        let idx = (cmd as usize) * Content::ALL.len() + (scope as usize);
        self.slots[idx].get_or_insert_with(|| {
            let originals = map.recorded(cmd, scope);
            let shortcuts = Shortcuts {
                keys: map.keys(cmd, scope),
                held: build_nav_held(&originals, english),
            };
            let hint = shortcuts.text();
            CmdCacheEntry {
                originals,
                shortcuts,
                hint,
                query_score: None,
            }
        })
    }
}

#[inline]
fn base_term_score(name: &str, zh: &str, english: bool, terms: &QueryTerms) -> u16 {
    let mut score = 0u16;
    let _ = terms.all(|term| {
        let best = term
            .find_in(name)
            .into_iter()
            .map(|pos| (name, pos))
            .chain(
                english
                    .then(|| term.find_in(zh).map(|pos| (zh, pos)))
                    .flatten(),
            )
            .map(|(hay, pos)| {
                if pos == 0 && hay.len() == term.lower().len() {
                    400u16
                } else if pos == 0 {
                    250
                } else if hay.as_bytes()[pos - 1].is_ascii_whitespace() {
                    160
                } else {
                    100
                }
            })
            .max()
            .unwrap_or(40);
        score = score.saturating_add(best);
        true
    });
    score
}

fn candidate_scored_cached(
    a: Appearance,
    page: Page,
    item: Item,
    content: Content,
    map: &Keymap,
    terms: &QueryTerms,
    cache: &mut CmdCache,
) -> Option<(Candidate, u16)> {
    let key = match item {
        Item::Run(cmd) => Some((cmd, content)),
        Item::Page(Page::Editor(scope, cmd)) => Some((cmd, scope)),
        _ => None,
    };
    let primary_bonus = if matches!(item, Item::Run(c) if PRIMARY.contains(&c)) {
        15u16
    } else {
        0u16
    };

    if let Some((cmd, scope)) = key
        && cmd != Command::TogglePrivacyMode
    {
        let english = a.english();
        let entry = cache.get_mut(map, english, cmd, scope);
        let base = if terms.is_empty() {
            0
        } else {
            (*entry.query_score.get_or_insert_with(|| {
                let (zh, en) = (cmd.zh(), cmd.en());
                let name = a.label(zh, en);
                let matched = terms.all(|term| {
                    term.matches(name)
                        || (english && term.matches(zh))
                        || term.matches(en)
                        || (term.lower_is_ascii() && cmd.id().contains(term.lower()))
                        || term.matches(&entry.hint)
                        || entry.originals.iter().any(|o| term.matches(o))
                });
                matched.then(|| base_term_score(name, zh, english, terms))
            }))?
        };
        return Some((
            Candidate {
                item,
                name: a.label(cmd.zh(), cmd.en()).to_owned(),
                hint: entry.hint.clone(),
                shortcuts: entry.shortcuts.clone(),
            },
            base.saturating_add(primary_bonus),
        ));
    }

    let (zh, name, aliases) = item.describe(a);
    let non_cmd_hint = key
        .is_none()
        .then(|| static_item_hint(a, page, item, map))
        .flatten();
    let score = if terms.is_empty() {
        0
    } else {
        let matched = terms.all(|term| {
            term.matches(&name)
                || (a.english() && term.matches(&zh))
                || term.matches(aliases)
                || non_cmd_hint.as_deref().is_some_and(|h| term.matches(h))
                || key.is_some_and(|(cmd, scope)| {
                    (term.lower_is_ascii() && cmd.id().contains(term.lower())) || {
                        let entry = cache.get_mut(map, a.english(), cmd, scope);
                        term.matches(&entry.hint) || entry.originals.iter().any(|o| term.matches(o))
                    }
                })
        });
        if !matched {
            return None;
        }
        base_term_score(&name, &zh, a.english(), terms).saturating_add(primary_bonus)
    };

    let (hint, shortcuts) = match key {
        Some((cmd, scope)) => {
            let entry = cache.get_mut(map, a.english(), cmd, scope);
            (entry.hint.clone(), entry.shortcuts.clone())
        }
        None => (
            non_cmd_hint.map_or_else(String::new, Cow::into_owned),
            Shortcuts::default(),
        ),
    };
    Some((
        Candidate {
            item,
            name: name.into_owned(),
            hint,
            shortcuts,
        },
        score,
    ))
}

pub(super) fn candidate(
    a: Appearance,
    page: Page,
    item: Item,
    content: Content,
    map: &Keymap,
    terms: &QueryTerms,
) -> Option<Candidate> {
    let mut cache = CmdCache::new();
    candidate_scored_cached(a, page, item, content, map, terms, &mut cache).map(|(c, _)| c)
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

/// Commands pre-ordered once by their groups so each heading appears once with zero per-call sort.
fn commands_by_group() -> &'static [Command] {
    static ORDERED: OnceLock<Vec<Command>> = OnceLock::new();
    ORDERED.get_or_init(|| {
        let mut commands = Command::ALL.to_vec();
        commands.sort_by_key(|cmd| cmd.group() as u8);
        commands
    })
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
    let mut items = Vec::with_capacity(64);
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
            items.extend(
                commands_by_group()
                    .iter()
                    .copied()
                    .filter(|&cmd| !PRIMARY.contains(&cmd) && cmd != OpenPalette && available(cmd))
                    .map(Item::Run),
            );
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
            items.extend(
                commands_by_group()
                    .iter()
                    .copied()
                    .filter(|cmd| cmd.applies(scope) && !cmd.awaits_extension())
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
    let mut cache = CmdCache::new();
    let iter = items
        .into_iter()
        .filter(|item| menu.permits(*item))
        .filter_map(|item| {
            candidate_scored_cached(
                menu.appearance,
                page,
                item,
                content,
                map,
                &terms,
                &mut cache,
            )
        });
    if terms.is_empty() {
        return iter.map(|(c, _)| c).collect();
    }
    let mut scored: Vec<(Candidate, u16)> = iter.collect();
    scored.sort_by_key(|a| std::cmp::Reverse(a.1));
    scored.into_iter().map(|(c, _)| c).collect()
}

#[cfg(test)]
pub(super) fn bench_probe_after(a: Appearance) -> (u128, usize) {
    use std::{hint::black_box, time::Instant};
    let map = Keymap::default();
    let extras = [
        Item::Notes,
        Item::Plugins,
        Item::Feedback,
        Item::TimeMarkers,
        Item::PhotoMarks,
        Item::Page(Page::Decode),
        Item::Page(Page::Color),
        Item::Page(Page::Account),
        Item::Page(Page::Maintenance),
        Item::Page(Page::Schemes),
    ];
    let pool: Vec<Item> = Command::ALL
        .iter()
        .copied()
        .map(Item::Run)
        .chain(extras)
        .cycle()
        .take(20_000)
        .collect();
    let t0 = Instant::now();
    let mut hits = 0usize;
    for q in [
        "点时间跳转 export",
        "打开 FILE",
        "tab 目录",
        "硬件 解码",
        "missing_command_xyz",
    ] {
        let mut cache = CmdCache::new();
        let terms = query_terms(black_box(q));
        for &item in &pool {
            hits += usize::from(
                candidate_scored_cached(
                    a,
                    Page::Commands,
                    black_box(item),
                    Content::Video,
                    &map,
                    &terms,
                    &mut cache,
                )
                .is_some(),
            );
        }
    }
    (t0.elapsed().as_micros(), hits)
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

    fn blocked_menus(base: Menu) -> [Menu; 3] {
        [
            Menu {
                normal: false,
                ..base
            },
            Menu {
                profile: false,
                ..base
            },
            Menu {
                reference: Some(ReferenceMode::Preview),
                ..base
            },
        ]
    }

    fn rows_none(menu: Menu, page: Page, content: Content, q: &str) -> Vec<Candidate> {
        results(menu, page, content, &Keymap::default(), q, |_| false)
    }

    fn rows_all(menu: Menu, page: Page, content: Content, map: &Keymap, q: &str) -> Vec<Candidate> {
        results(menu, page, content, map, q, |_| true)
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
        for blocked in blocked_menus(menu) {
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
        for blocked in blocked_menus(menu) {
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
                for query in "媒体笔记 导出|notes export|草稿|点时间跳转|dock right".split('|')
                {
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
            items_of(&rows_all(
                Menu::default(),
                Page::Commands,
                Content::Video,
                map,
                q,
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
        for absent in [Item::Speed, Item::Audio, Item::Run(Command::NextHighlight)] {
            assert!(!entries(Page::Commands).contains(&absent));
        }
        assert!(entries(Page::Commands).contains(&Item::Page(Page::Guide)));
        assert!(entries(Page::Guide).contains(&Item::Feedback));
        assert!(entries(Page::Guide).contains(&Item::Run(Command::OpenFolder)));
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
        for blocked in blocked_menus(active).into_iter().chain([
            Menu {
                trial: false,
                ..active
            },
            Menu {
                reference: Some(ReferenceMode::Play),
                ..active
            },
        ]) {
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
            let rows = rows_all(
                Menu { profile, ..menu },
                Page::Account,
                Content::Idle,
                &map,
                "",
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
        let restricted = rows_all(
            Menu {
                normal: false,
                profile: true,
                ..menu
            },
            Page::Account,
            Content::Idle,
            &map,
            "",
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
        assert_eq!(items_of(&rows), [Item::Page(page)]);
        let actions = results(menu, page, Content::Idle, &map, "mute", |_| false);
        assert_eq!(items_of(&actions), [choose]);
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
        let schemes = rows_all(Menu::default(), Page::Schemes, Content::Video, &map, "");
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
        let directory = rows_all(
            Menu::default(),
            Page::Commands,
            Content::Idle,
            &map,
            "tab 目录",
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
                let mut runs: Vec<_> = rows_all(menu, page, content, &map, "")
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
        assert!(contains_ascii_ci("İSTANBUL", "İ"));
        assert!(contains_ascii_ci("İstanbul", "i") && contains_ascii_ci("Wİ", "wi"));
        assert!(contains_ascii_ci("KELVIN", "kelvin"));
        assert!(!contains_ascii_ci("打开", "file"));
        assert!(contains_ascii_ci("abc", ""));
        let long = format!("{}TargetWord{}", "x".repeat(300), "y".repeat(20));
        assert!(contains_ascii_ci(&long, "targetword"));
        assert!(!contains_ascii_ci(&long, "missing"));
    }

    #[test]
    fn utf8_multibyte_highlight_and_ranking_never_slice_mid_codepoint() {
        // Emoji (4B) + CJK (3B) + Turkish dotted İ (2B -> 3B lowercased) + Latin-1 Ü (2B).
        for (haystack, needle, expected) in [
            ("🎬 播放 File 窗口", "file", Some("File")),
            ("🎬 播放 File 窗口", "窗口", Some("窗口")),
            ("Über Stream", "über", Some("Über")),
            ("İris的视频播放器", "视频", Some("视频")),
        ] {
            let range = highlight_range_utf8(haystack, needle).expect("matched range");
            assert!(haystack.is_char_boundary(range.start));
            assert!(haystack.is_char_boundary(range.end));
            assert_eq!(Some(&haystack[range]), expected);
        }
        // Relevance ranking puts exact/prefix title matches ahead of deep alias matches.
        let en = Menu {
            appearance: Appearance::default().with_english(true),
            normal: true,
            profile: true,
            ..Menu::default()
        };
        let ranked = results(
            en,
            Page::Commands,
            Content::Video,
            &Keymap::default(),
            "open file",
            |_| true,
        );
        assert_eq!(
            ranked.first().map(|c| c.item),
            Some(Item::Run(Command::OpenFile))
        );
    }
}
