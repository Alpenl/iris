//! The same typed command and keymap supply labels, search and activation.
use iris_app::shortcuts::{Command, Content, Keymap, Scheme};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Page {
    Commands,
    Settings,
    Guide,
    Schemes,
    Keys(Content),
    Editor(Content, Command),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Item {
    Run(Command),
    Page(Page),
    Audio,
    Speed,
    Feedback,
    Plugins,
    Scheme(Scheme),
    Record { add: bool },
    Reset,
    Disable,
    Import(Option<Content>),
    Export(Option<Content>),
}

pub(super) struct Candidate {
    pub item: Item,
    pub name: String,
    pub hint: String,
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

pub(super) fn scheme_name(scheme: Scheme) -> &'static str {
    match scheme {
        Scheme::Iris => "Iris",
        Scheme::Mpv => "mpv",
        Scheme::PotPlayer => "PotPlayer",
        Scheme::Iina => "IINA",
    }
}

impl Page {
    pub(super) fn title(self) -> String {
        match self {
            Self::Commands => "命令面板".into(),
            Self::Settings => "设置".into(),
            Self::Guide => "帮助与入门".into(),
            Self::Schemes => "快捷键方案".into(),
            Self::Keys(content) => format!("{}快捷键", content_name(content)),
            Self::Editor(content, cmd) => format!("{} · {}", content_name(content), cmd.zh()),
        }
    }
}

impl Item {
    fn label(self) -> (String, &'static str) {
        match self {
            Self::Run(cmd) => (cmd.zh().into(), cmd.en()),
            Self::Page(Page::Editor(_, cmd)) => (cmd.zh().into(), cmd.en()),
            Self::Page(page) => (
                page.title(),
                match page {
                    Page::Commands => "command palette",
                    Page::Settings => "settings preferences",
                    Page::Guide => "help getting started tutorial 引导",
                    Page::Schemes => "keyboard shortcuts keymap bindings import export 导入 导出",
                    Page::Keys(scope) => match scope {
                        Content::Audio => "audio shortcuts",
                        Content::Image => "image photo shortcuts",
                        Content::Document => "document shortcuts",
                        Content::Video => "video shortcuts",
                        Content::Idle => "idle shortcuts",
                    },
                    Page::Editor(_, cmd) => cmd.en(),
                },
            ),
            Self::Audio => (
                "音轨与音频设置".into(),
                "audio tracks volume delay 音量 延迟",
            ),
            Self::Speed => ("播放速度设置".into(), "playback speed pitch 倍速 音调"),
            Self::Feedback => (
                "离线反馈".into(),
                "feedback guest private 访客 问题 帮助与反馈",
            ),
            Self::Plugins => ("插件中心".into(), "plugins extensions 扩展"),
            Self::Scheme(s) => (scheme_name(s).into(), s.id()),
            Self::Record { add: false } => ("录制主快捷键".into(), "record replace"),
            Self::Record { add: true } => ("添加备用快捷键".into(), "record add"),
            Self::Reset => ("恢复此项默认键位".into(), "reset default"),
            Self::Disable => ("清除此项自定义与默认绑定".into(), "disable clear"),
            Self::Import(_) => ("导入快捷键…".into(), "import json"),
            Self::Export(_) => ("导出快捷键…".into(), "export json"),
        }
    }
}

fn candidate(item: Item, content: Content, map: &Keymap, query: &str) -> Option<Candidate> {
    let (name, aliases) = item.label();
    let key = match item {
        Item::Run(cmd) => Some((cmd, content)),
        Item::Page(Page::Editor(scope, cmd)) => Some((cmd, scope)),
        _ => None,
    };
    let mut recorded = String::new();
    let hint = match (key, item) {
        (Some((cmd, scope)), _) => {
            let mut labels = map.keys(cmd, scope);
            let originals = map.recorded(cmd, scope);
            recorded = originals.join(" ");
            // These migrated keys are now navigation. Never advertise them
            // as an effective shortcut for the command they used to invoke.
            for original in originals {
                if matches!(original.to_ascii_lowercase().as_str(), "tab" | "f6") {
                    labels.push(format!("原 {} 用于导航", original.to_ascii_uppercase()));
                }
            }
            labels.join(" · ")
        }
        (_, Item::Scheme(scheme)) if scheme == map.scheme() => "当前方案".into(),
        (_, Item::Page(Page::Schemes)) => scheme_name(map.scheme()).into(),
        (_, Item::Import(Some(scope)) | Item::Export(Some(scope))) => {
            format!("仅{}", content_name(scope))
        }
        (_, Item::Page(_)) => "›".into(),
        _ => String::new(),
    };
    let text = format!("{name} {aliases} {hint} {recorded}").to_ascii_lowercase();
    query
        .split_whitespace()
        .all(|term| {
            text.contains(&term.to_ascii_lowercase())
                || key.is_some_and(|(cmd, _)| cmd.matches(term))
        })
        .then_some(Candidate { item, name, hint })
}

pub(super) fn results(
    page: Page,
    content: Content,
    map: &Keymap,
    query: &str,
    available: impl Fn(Command) -> bool,
) -> Vec<Candidate> {
    use Command::{OpenFile, OpenFolder, OpenPalette, OpenSettings};
    let mut items = Vec::new();
    let settings = |items: &mut Vec<Item>| {
        if available(Command::TogglePause) {
            items.extend([Item::Speed, Item::Audio]);
        }
        items.push(Item::Page(Page::Schemes));
        for scope in Content::ALL {
            items.push(Item::Page(Page::Keys(scope)));
        }
        items.extend([Item::Plugins, Item::Page(Page::Guide), Item::Feedback]);
    };
    match page {
        Page::Commands => {
            let primary = [
                Command::TogglePause,
                Command::JumpToTime,
                OpenFile,
                OpenFolder,
                OpenSettings,
                Command::ToggleDirectory,
                Command::ToggleInfo,
            ];
            for cmd in primary {
                if available(cmd) {
                    items.push(Item::Run(cmd));
                }
            }
            settings(&mut items);
            items.extend(
                Command::ALL
                    .iter()
                    .copied()
                    .filter(|cmd| !primary.contains(cmd) && *cmd != OpenPalette && available(*cmd))
                    .map(Item::Run),
            );
        }
        Page::Settings => settings(&mut items),
        Page::Guide => {
            items.push(Item::Feedback);
            for cmd in [OpenFile, OpenFolder, Command::JumpToTime, OpenSettings] {
                if available(cmd) {
                    items.push(Item::Run(cmd));
                }
            }
        }
        Page::Schemes => {
            items.extend(Scheme::ALL.map(Item::Scheme));
            items.extend([Item::Import(None), Item::Export(None)]);
        }
        Page::Keys(scope) => {
            items.extend([Item::Import(Some(scope)), Item::Export(Some(scope))]);
            items.extend(
                Command::ALL
                    .iter()
                    .copied()
                    .filter(|cmd| cmd.applies(scope) && !cmd.awaits_extension())
                    .map(|cmd| Item::Page(Page::Editor(scope, cmd))),
            );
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
        .filter_map(|item| candidate(item, content, map, query))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bilingual_search_matches_every_term_and_preserves_displaced_bindings() {
        let mut map = Keymap::default();
        let find = |map: &Keymap, q: &str| {
            results(Page::Commands, Content::Video, map, q, |_| true)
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
        assert_eq!(find(&map, "tab 详情"), [Item::Run(Command::ToggleInfo)]);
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
            results(page, Content::Idle, &map, "", idle)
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

    #[test]
    fn settings_expose_real_schemes_and_independent_content_scopes() {
        let map = Keymap::default();
        let schemes = results(Page::Schemes, Content::Video, &map, "", |_| true);
        for scheme in Scheme::ALL {
            assert!(schemes.iter().any(|row| row.item == Item::Scheme(scheme)));
        }
        for content in [Content::Audio, Content::Video, Content::Image] {
            let rows = results(Page::Keys(content), Content::Idle, &map, "space", |_| false);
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
        let pages = results(Page::Settings, Content::Idle, &map, "", |_| false);
        for scope in Content::ALL {
            assert!(
                pages
                    .iter()
                    .any(|row| row.item == Item::Page(Page::Keys(scope)))
            );
        }
        let directory = results(Page::Commands, Content::Idle, &map, "tab 目录", |_| true);
        assert_eq!(directory.len(), 1);
        assert_eq!(directory[0].name, Command::ToggleDirectory.zh());
        assert!(directory[0].hint.contains("用于导航"));
    }
}
