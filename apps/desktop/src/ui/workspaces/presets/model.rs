//! Personal layouts select existing host controls. A layout holds no URL,
//! path, command argument, provider identity, grant or plugin reference.
use crate::ui::{
    kit::Appearance,
    workspaces::{Surface, plan::builtin_appearance},
};
use iris_app::shortcuts::Command;
use iris_plugin_host::BUILTIN_THEME_IDS;
use serde::{Deserialize, Serialize};

pub(super) const LIMIT: usize = 4096;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Slot {
    Browse,
    Compare,
    Personal,
}

impl Slot {
    pub(super) fn next(slot: Option<Self>, saved: bool) -> Option<Self> {
        match slot {
            None => Some(Self::Browse),
            Some(Self::Browse) => Some(Self::Compare),
            Some(Self::Compare) if saved => Some(Self::Personal),
            _ => None,
        }
    }

    pub(super) fn layout(self, saved: Option<&Layout>) -> Result<Layout, ()> {
        match self {
            Self::Browse => Layout::read(include_bytes!("browse.json")),
            Self::Compare => Layout::read(include_bytes!("compare.json")),
            Self::Personal => saved.cloned().ok_or(()),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Source {
    File,
    Folder,
    Webdav,
    Hidden,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(in crate::ui) enum Reference {
    Play,
    Preview,
    Hidden,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Layout {
    pub left: bool,
    pub clock: bool,
    // Absent in older files. Only built-in palettes travel with a layout.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "read_theme"
    )]
    pub theme: Option<String>,
    pub source: Source,
    pub reference: Reference,
    #[serde(with = "buttons")]
    pub buttons: Vec<Command>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Edit {
    Side,
    Clock,
    Theme,
    Source,
    Reference,
    Buttons,
}

fn read_theme<'de, D: serde::Deserializer<'de>>(data: D) -> Result<Option<String>, D::Error> {
    let name = String::deserialize(data)?;
    if !BUILTIN_THEME_IDS.contains(&name.as_str()) {
        return Err(serde::de::Error::custom("invalid built-in preset theme"));
    }
    Ok(Some(name))
}

mod buttons {
    use super::*;
    use serde::{Deserializer, Serializer, de::Error};

    pub(super) fn serialize<S: Serializer>(
        commands: &[Command],
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        serializer.collect_seq(commands.iter().map(|command| command.id()))
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Vec<Command>, D::Error> {
        let names = Vec::<String>::deserialize(deserializer)?;
        approved_buttons(&names).ok_or_else(|| D::Error::custom("invalid preset buttons"))
    }
}

pub(super) fn approved_buttons(names: &[String]) -> Option<Vec<Command>> {
    if !(1..=8).contains(&names.len()) {
        return None;
    }
    let mut commands = Vec::with_capacity(names.len());
    for name in names {
        let command = Command::from_id(name).filter(|cmd| {
            GROUPS.iter().any(|group| group.contains(cmd)) && !commands.contains(cmd)
        })?;
        commands.push(command);
    }
    Some(commands)
}

const GROUPS: &[&[Command]] = &[
    &[
        Command::OpenPrev,
        Command::TogglePause,
        Command::OpenNext,
        Command::ToggleMute,
    ],
    &[
        Command::FrameBack,
        Command::TogglePause,
        Command::FrameForward,
        Command::ToggleFullscreen,
    ],
    &[
        Command::SeekBack,
        Command::TogglePause,
        Command::SeekForward,
        Command::CyclePlaybackMode,
    ],
];

impl Layout {
    pub(super) fn read(bytes: &[u8]) -> Result<Self, ()> {
        iris_base::bounded_json::decode_exact(bytes, LIMIT).map_err(|_| ())
    }

    pub(super) fn theme(&self) -> Option<Appearance> {
        self.theme.as_deref().and_then(builtin_appearance)
    }

    pub(super) fn surface(&self) -> Surface {
        Surface {
            player_page: None,
            commands: self.buttons.clone(),
            left: self.left,
            content: false,
            position: self.clock.then_some(0),
            duration: self.clock.then_some(0),
            tools: false,
            gap: 5.,
        }
    }

    pub(super) fn change(&mut self, edit: Edit) {
        match edit {
            Edit::Side => self.left = !self.left,
            Edit::Clock => self.clock = !self.clock,
            Edit::Theme => {
                let next = BUILTIN_THEME_IDS
                    .iter()
                    .position(|id| Some(*id) == self.theme.as_deref())
                    .map_or(0, |index| index + 1);
                self.theme = BUILTIN_THEME_IDS.get(next).map(|id| (*id).to_owned());
            }
            Edit::Source => {
                self.source = match self.source {
                    Source::File => Source::Folder,
                    Source::Folder => Source::Webdav,
                    Source::Webdav => Source::Hidden,
                    Source::Hidden => Source::File,
                }
            }
            Edit::Reference => {
                self.reference = match self.reference {
                    Reference::Play => Reference::Preview,
                    Reference::Preview => Reference::Hidden,
                    Reference::Hidden => Reference::Play,
                }
            }
            Edit::Buttons => {
                let next = GROUPS
                    .iter()
                    .position(|group| *group == self.buttons.as_slice())
                    .map_or(0, |i| (i + 1) % GROUPS.len());
                self.buttons = GROUPS[next].to_vec();
            }
        }
    }
}
