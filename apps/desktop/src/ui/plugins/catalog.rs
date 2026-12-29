//! One center per profile. Panels retain only public IDs, derived labels and
//! capabilities, never file names, descriptions, account data or network rules.
use iris_plugin_host::{
    Capability, ProfileMode,
    manifest::{ManifestIndex, Registration},
    session::Session,
};
use std::rc::Rc;

const EMPTY: &str = "还没有插件。无需安装插件也能打开本地视频、音频和图片。";
const NO_MATCH: &str = "没有匹配的插件。试试切换标签或状态。";
pub(super) const PAGE_SIZE: usize = 5;

pub(in crate::ui) struct PluginCenter {
    mode: ProfileMode,
    index: ManifestIndex,
    sessions: Vec<Session>,
    revision: Rc<()>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Tag {
    #[default]
    All,
    Workspace,
    Preset,
    Theme,
    Viewer,
    Source,
    Command,
    Panel,
}

impl Tag {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::All => "全部",
            Self::Workspace => "工作区",
            Self::Preset => "预设",
            Self::Theme => "主题",
            Self::Viewer => "内容查看器",
            Self::Source => "来源",
            Self::Command => "命令",
            Self::Panel => "面板",
        }
    }

    pub(super) fn next(self) -> Self {
        match self {
            Self::All => Self::Workspace,
            Self::Workspace => Self::Preset,
            Self::Preset => Self::Theme,
            Self::Theme => Self::Viewer,
            Self::Viewer => Self::Source,
            Self::Source => Self::Command,
            Self::Command => Self::Panel,
            Self::Panel => Self::All,
        }
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum Status {
    #[default]
    All,
    Enabled,
    Running,
    Granted,
    Disabled,
}

impl Status {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::All => "全部",
            Self::Enabled => "已启用",
            Self::Running => "运行中",
            Self::Granted => "已授权",
            Self::Disabled => "未启用",
        }
    }

    pub(super) fn next(self) -> Self {
        match self {
            Self::All => Self::Enabled,
            Self::Enabled => Self::Running,
            Self::Running => Self::Granted,
            Self::Granted => Self::Disabled,
            Self::Disabled => Self::All,
        }
    }
}

#[derive(Clone, Copy, Default)]
pub(super) struct Filters {
    pub tag: Tag,
    pub status: Status,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Grant {
    None,
    User,
    Delegated,
}

pub(super) struct Item {
    pub owner: Registration,
    pub tags: Vec<Tag>,
    pub status: Status,
    pub permissions: Vec<(Capability, Grant)>,
}

impl Item {
    fn matches(&self, filter: Filters) -> bool {
        (filter.tag == Tag::All || self.tags.contains(&filter.tag))
            && match filter.status {
                Status::All => true,
                Status::Enabled => self.status != Status::Disabled,
                Status::Granted => self
                    .permissions
                    .iter()
                    .any(|(_, grant)| *grant != Grant::None),
                status => self.status == status,
            }
    }
}

pub(super) struct Snapshot {
    pub items: Vec<Item>,
    pub filters: Filters,
    pub selected: usize,
    mode: ProfileMode,
    empty: bool,
    revision: Rc<()>,
}

impl Snapshot {
    pub fn current(&self) -> Option<&Item> {
        self.items.get(self.selected)
    }

    pub fn empty_message(&self) -> Option<&'static str> {
        match self.mode {
            ProfileMode::Private => Some("隐私窗口只使用内置功能，不显示普通资料的插件和授权。"),
            ProfileMode::Safe => Some("安全模式下插件已暂停。正常启动后可管理插件。"),
            ProfileMode::Normal if self.empty => Some(EMPTY),
            ProfileMode::Normal if self.items.is_empty() => Some(NO_MATCH),
            ProfileMode::Normal => None,
        }
    }

    pub fn can_filter(&self) -> bool {
        self.mode == ProfileMode::Normal && !self.empty
    }

    pub fn page(&self) -> std::ops::Range<usize> {
        let start = self.selected / PAGE_SIZE * PAGE_SIZE;
        start..(start + PAGE_SIZE).min(self.items.len())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Change {
    Revoke(Capability),
    Disable,
}

impl PluginCenter {
    pub(super) fn for_profile(mode: ProfileMode) -> Self {
        Self {
            mode,
            index: ManifestIndex::default(),
            sessions: Vec::new(),
            revision: Rc::new(()),
        }
    }

    /// Route external install, session and grant changes through the same edit
    /// boundary, then notify observers. No panel may reuse the previous revision.
    pub(in crate::ui) fn edit<R>(
        &mut self,
        change: impl FnOnce(&mut ManifestIndex, &mut Vec<Session>) -> R,
    ) -> Option<R> {
        if self.mode != ProfileMode::Normal {
            return None;
        }
        self.revision = Rc::new(());
        Some(change(&mut self.index, &mut self.sessions))
    }

    fn status(&self, owner: &Registration) -> Status {
        let mut status = Status::Disabled;
        for session in self.sessions.iter().filter(|s| s.is_enabled(owner)) {
            if session.is_active() {
                return Status::Running;
            }
            status = Status::Enabled;
        }
        status
    }

    fn grant(&self, owner: &Registration, capability: Capability) -> Grant {
        let mut state = Grant::None;
        for session in &self.sessions {
            if session.allows(owner, capability) {
                return Grant::User;
            }
            if session.has_grant(owner, capability) {
                state = Grant::Delegated;
            }
        }
        state
    }

    pub(super) fn snapshot(
        &self,
        window: ProfileMode,
        filters: Filters,
        preferred: Option<&Registration>,
    ) -> Snapshot {
        let mode = if window == ProfileMode::Normal {
            self.mode
        } else {
            window
        };
        let mut result = Snapshot {
            items: Vec::new(),
            filters,
            selected: 0,
            mode,
            empty: true,
            revision: self.revision.clone(),
        };
        if mode != ProfileMode::Normal {
            return result;
        }
        for (owner, manifest) in self.index.declarations() {
            result.empty = false;
            let tags = [
                (Tag::Workspace, manifest.workbench.is_some()),
                (Tag::Preset, manifest.preset.is_some()),
                (Tag::Theme, manifest.theme.is_some()),
                (Tag::Viewer, manifest.supports_content()),
                (Tag::Command, !manifest.commands.is_empty()),
                (
                    Tag::Source,
                    !manifest.sources.is_empty() || manifest.source_provider.is_some(),
                ),
                (
                    Tag::Panel,
                    !manifest.dock_panels.is_empty()
                        || manifest.permissions.contains(&Capability::UiSidebar),
                ),
            ]
            .into_iter()
            .filter_map(|(tag, present)| present.then_some(tag))
            .collect();
            let item = Item {
                owner: owner.clone(),
                tags,
                status: self.status(owner),
                permissions: manifest
                    .permissions
                    .iter()
                    .map(|&cap| (cap, self.grant(owner, cap)))
                    .collect(),
            };
            if item.matches(filters) {
                if preferred == Some(owner) {
                    result.selected = result.items.len();
                }
                result.items.push(item);
            }
        }
        result
    }

    pub(super) fn current(&self, window: ProfileMode, snapshot: &Snapshot) -> bool {
        let mode = if window == ProfileMode::Normal {
            self.mode
        } else {
            window
        };
        if snapshot.mode != mode {
            return false;
        }
        if mode != ProfileMode::Normal {
            // Never let an observer reveal changes in another profile.
            return snapshot.items.is_empty();
        }
        Rc::ptr_eq(&snapshot.revision, &self.revision)
            && snapshot.page().all(|i| {
                let item = &snapshot.items[i];
                let shows_grants =
                    i == snapshot.selected || snapshot.filters.status == Status::Granted;
                self.index.get(&item.owner).is_some()
                    && item.status == self.status(&item.owner)
                    && (!shows_grants
                        || item
                            .permissions
                            .iter()
                            .all(|&(cap, grant)| self.grant(&item.owner, cap) == grant))
            })
    }

    pub(super) fn apply(
        &mut self,
        window: ProfileMode,
        snapshot: &Snapshot,
        change: Change,
    ) -> bool {
        let Some(item) = snapshot.current() else {
            return false;
        };
        if window != ProfileMode::Normal
            || self.mode != ProfileMode::Normal
            || !self.current(window, snapshot)
            || item.status == Status::Disabled
        {
            return false;
        }
        if let Change::Revoke(capability) = change
            && !item
                .permissions
                .iter()
                .any(|&(cap, grant)| cap == capability && grant != Grant::None)
        {
            return false;
        }
        self.edit(|_, sessions| {
            for session in sessions.iter_mut().filter(|s| s.is_enabled(&item.owner)) {
                match change {
                    Change::Disable => session.disable(),
                    Change::Revoke(capability) => session.revoke(capability),
                }
            }
        })
        .is_some()
    }
}

#[cfg(test)]
mod tests;
