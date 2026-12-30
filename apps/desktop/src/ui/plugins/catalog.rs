//! One center per profile. Panels retain only public IDs, derived labels and
//! capabilities, never file names, descriptions, account data or network rules.
mod configuration;
mod contributions;
mod inventory;
mod script;
#[path = "viewers/runtime.rs"]
mod viewer_runtime;
pub(super) use contributions::{Lease, Offer, Purpose};
pub(super) use inventory::{Scan, ScanRequest, discover};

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
    runner: iris_plugin_host::runner::Runner,
    playback: Option<super::playback::PlaybackBridge>,
    models: Option<super::jobs::ModelQueue>,
    installed: inventory::Inventory,
    next_view: u64,
    next_window_id: u64,
    #[cfg(any(test, feature = "devtools"))]
    examples: Option<configuration::Examples>,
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
    Tool,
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
            Self::Tool => "工具",
        }
    }

    pub(super) fn next(self, directory: bool) -> Self {
        if directory {
            return match self {
                Self::All => Self::Theme,
                Self::Theme => Self::Source,
                Self::Source => Self::Tool,
                _ => Self::All,
            };
        }
        match self {
            Self::All => Self::Workspace,
            Self::Workspace => Self::Preset,
            Self::Preset => Self::Theme,
            Self::Theme => Self::Viewer,
            Self::Viewer => Self::Source,
            Self::Source => Self::Command,
            Self::Command => Self::Panel,
            Self::Panel | Self::Tool => Self::All,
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
    Unverified,
    Compatible,
    Incompatible,
}

impl Status {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::All => "全部",
            Self::Enabled => "已启用",
            Self::Running => "运行中",
            Self::Granted => "已授权",
            Self::Disabled => "未启用",
            Self::Unverified => "未核验",
            Self::Compatible => "版本兼容",
            Self::Incompatible => "不兼容",
        }
    }

    pub(super) fn next(self, directory: bool) -> Self {
        if directory {
            return match self {
                Self::All => Self::Compatible,
                Self::Compatible => Self::Incompatible,
                _ => Self::All,
            };
        }
        match self {
            Self::All => Self::Enabled,
            Self::Enabled => Self::Running,
            Self::Running => Self::Granted,
            Self::Granted => Self::Disabled,
            Self::Disabled => Self::Unverified,
            Self::Unverified | Self::Compatible | Self::Incompatible => Self::All,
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
    Hint,
}

impl Grant {
    pub(super) fn granted(self) -> bool {
        matches!(self, Self::User | Self::Delegated)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Target {
    Live(Registration),
    Selection(String),
    Listing(String),
}

impl Target {
    pub(super) fn id(&self) -> &str {
        match self {
            Self::Live(owner) => owner.id(),
            Self::Selection(id) | Self::Listing(id) => id,
        }
    }

    pub(super) fn registration(&self) -> Option<&Registration> {
        match self {
            Self::Live(owner) => Some(owner),
            _ => None,
        }
    }
}

#[derive(Clone)]
pub(super) struct Item {
    pub owner: Target,
    pub detail: Option<String>,
    pub configurable: bool,
    pub tags: Vec<Tag>,
    pub status: Status,
    pub permissions: Vec<(Capability, Grant)>,
}

impl Item {
    pub(super) fn can_disable(&self) -> bool {
        self.owner.registration().is_some()
            && matches!(self.status, Status::Enabled | Status::Running)
    }

    fn matches(&self, filter: Filters) -> bool {
        (filter.tag == Tag::All || self.tags.contains(&filter.tag))
            && match filter.status {
                Status::All => true,
                Status::Enabled => self.can_disable(),
                Status::Granted => self.permissions.iter().any(|(_, grant)| grant.granted()),
                status => self.status == status,
            }
    }
}

#[derive(Clone)]
pub(super) struct Snapshot {
    pub items: Vec<Item>,
    pub offers: Vec<Offer>,
    pub directory: Option<Rc<[Item]>>,
    pub examples: bool,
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
            ProfileMode::Safe => {
                Some("安全模式下插件已暂停。请在命令面板中选择“检查并修复启动问题”。")
            }
            ProfileMode::Normal if self.empty && self.directory.is_some() => {
                Some("这份目录没有条目。")
            }
            ProfileMode::Normal if self.empty => Some(EMPTY),
            ProfileMode::Normal if self.items.is_empty() => Some(NO_MATCH),
            ProfileMode::Normal => None,
        }
    }

    pub fn allows_local(&self) -> bool {
        self.mode == ProfileMode::Normal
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
    #[cfg(test)]
    pub(super) fn for_profile(mode: ProfileMode) -> Self {
        Self::with_trust(mode, iris_plugin_host::catalog::LocalTrust::default())
    }

    /// Only the owner of this profile can supply independently provisioned
    /// release decisions. A limited profile never receives a normal trust set.
    pub(in crate::ui) fn with_trust(
        mode: ProfileMode,
        trust: iris_plugin_host::catalog::LocalTrust,
    ) -> Self {
        Self {
            mode,
            index: ManifestIndex::default(),
            sessions: Vec::new(),
            runner: Default::default(),
            playback: None,
            models: None,
            installed: if mode == ProfileMode::Normal {
                inventory::Inventory::new(trust)
            } else {
                inventory::Inventory::default()
            },
            next_view: 0,
            next_window_id: 0,
            #[cfg(any(test, feature = "devtools"))]
            examples: None,
            revision: Rc::new(()),
        }
    }

    pub(super) fn has_active_playback(&self) -> bool {
        self.playback
            .as_ref()
            .is_some_and(|bridge| !bridge.is_empty())
    }

    #[cfg(test)]
    pub(super) fn has_playback_executor(&self) -> bool {
        self.playback
            .as_ref()
            .is_some_and(super::playback::PlaybackBridge::has_executor)
    }

    #[cfg(test)]
    pub(super) fn playback_mut(
        &mut self,
    ) -> Result<&mut super::playback::PlaybackBridge, iris_plugin_host::highlights::ErrorCode> {
        if self.mode != ProfileMode::Normal {
            return Err(iris_plugin_host::highlights::ErrorCode::Denied);
        }
        Ok(self
            .playback
            .get_or_insert_with(super::playback::PlaybackBridge::default))
    }

    pub(super) fn has_active_models(&self) -> bool {
        self.models.as_ref().is_some_and(|queue| !queue.is_empty())
    }

    #[cfg(test)]
    pub(super) fn models_mut(
        &mut self,
        profile: u64,
        payload_budget: usize,
    ) -> Result<&mut super::jobs::ModelQueue, iris_plugin_host::jobs::Error> {
        if self.mode != ProfileMode::Normal {
            return Err(iris_plugin_host::jobs::Error::Denied);
        }
        if self.models.is_none() {
            self.models = Some(super::jobs::ModelQueue::new(
                profile,
                self.mode,
                payload_budget,
            )?);
        }
        self.models
            .as_mut()
            .ok_or(iris_plugin_host::jobs::Error::Denied)
    }

    pub(super) fn retire_owner_services(&mut self, owner: &Registration) {
        self.runner.revoke_plugin(owner.id());
        if let Some(bridge) = self.playback.as_mut() {
            bridge.stop_owner(owner);
            if bridge.is_empty() {
                self.playback = None;
            }
        }
        if let Some(queue) = self.models.as_mut() {
            queue.uninstall(owner);
            if queue.is_empty() {
                self.models = None;
            }
        }
    }

    pub(super) fn observe_playback(
        &mut self,
        player: &iris_app::Player,
        load: iris_app::LoadId,
        seeked: bool,
        interacting: bool,
    ) {
        if self.mode != ProfileMode::Normal {
            return;
        }
        if let Some(bridge) = self.playback.as_mut() {
            bridge.observe_player(&self.index, player, load, seeked, None);
            if bridge.is_empty() {
                self.playback = None;
            }
        }
        if let Some(queue) = self.models.as_mut() {
            let pressure = super::jobs::pressure(&[player], interacting);
            queue.note_pressure(pressure);
            if queue.is_empty() {
                self.models = None;
            }
        }
    }

    pub(in crate::ui) fn take_runner(&mut self) -> iris_plugin_host::runner::Runner {
        self.playback = None;
        self.models = None;
        std::mem::take(&mut self.runner)
    }

    pub(in crate::ui) fn inspect<R>(
        &self,
        read: impl FnOnce(&ManifestIndex, &[Session]) -> R,
    ) -> Option<R> {
        (self.mode == ProfileMode::Normal
            && self
                .index
                .declarations()
                .all(|(owner, _)| self.installed.authorized(owner)))
        .then(|| read(&self.index, &self.sessions))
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
        if self.inspect(|_, _| ()).is_none() {
            let retired = self
                .installed
                .retire_untrusted(&mut self.index, &mut self.sessions);
            for owner in &retired {
                self.retire_owner_services(owner);
            }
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
        self.project(
            window,
            filters,
            preferred.cloned().map(Target::Live).as_ref(),
            None,
        )
    }

    pub(super) fn project(
        &self,
        window: ProfileMode,
        filters: Filters,
        preferred: Option<&Target>,
        directory: Option<Rc<[Item]>>,
    ) -> Snapshot {
        let mode = if window == ProfileMode::Normal {
            self.mode
        } else {
            window
        };
        let mut result = Snapshot {
            items: Vec::new(),
            offers: Vec::new(),
            directory: None,
            examples: self.is_example_center(),
            filters,
            selected: 0,
            mode,
            empty: true,
            revision: self.revision.clone(),
        };
        if mode != ProfileMode::Normal {
            return result;
        }
        if let Some(entries) = directory {
            result.empty = entries.is_empty();
            result
                .items
                .extend(entries.iter().filter(|item| item.matches(filters)).cloned());
            result.directory = Some(entries);
            result.selected = result
                .items
                .iter()
                .position(|item| preferred == Some(&item.owner))
                .unwrap_or(0);
            return result;
        }
        for (owner, manifest) in self.index.declarations() {
            if !self.installed.authorized(owner) {
                continue;
            }
            result.empty = false;
            let tags = [
                (Tag::Workspace, manifest.workbench.is_some()),
                (Tag::Preset, manifest.preset.is_some()),
                (Tag::Theme, manifest.theme.is_some()),
                (
                    Tag::Viewer,
                    manifest.supports_content()
                        || iris_plugin_host::manifest::supports_viewer(manifest),
                ),
                (Tag::Command, !manifest.commands.is_empty()),
                (
                    Tag::Source,
                    !manifest.sources.is_empty() || manifest.source_provider.is_some(),
                ),
                (
                    Tag::Panel,
                    !manifest.dock_panels.is_empty()
                        || manifest.permissions.iter().any(|cap| {
                            matches!(
                                cap,
                                Capability::UiSidebar | Capability::UiToolbar | Capability::UiModal
                            )
                        }),
                ),
            ]
            .into_iter()
            .filter_map(|(tag, present)| present.then_some(tag))
            .collect();
            let item = Item {
                owner: Target::Live(owner.clone()),
                detail: self.installed.detail(owner),
                configurable: manifest.entry.is_none()
                    && (manifest.workbench.is_some()
                        || manifest.preset.is_some()
                        || manifest.theme.is_some())
                    && self.configured(owner),
                tags,
                status: self.status(owner),
                permissions: manifest
                    .permissions
                    .iter()
                    .map(|&cap| (cap, self.grant(owner, cap)))
                    .collect(),
            };
            if item.matches(filters) {
                result.items.push(item);
            }
        }
        for row in self.installed.unverified() {
            result.empty = false;
            if row.matches(filters) {
                result.items.push(row);
            }
        }
        result.selected = result
            .items
            .iter()
            .position(|item| preferred == Some(&item.owner))
            .unwrap_or(0);
        result.offers = self.offers(&result);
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
                let Some(owner) = item.owner.registration() else {
                    return true;
                };
                let shows_grants =
                    i == snapshot.selected || snapshot.filters.status == Status::Granted;
                self.index.get(owner).is_some()
                    && self.installed.authorized(owner)
                    && item.status == self.status(owner)
                    && (!shows_grants
                        || item
                            .permissions
                            .iter()
                            .all(|&(cap, grant)| self.grant(owner, cap) == grant))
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
        let Some(owner) = item.owner.registration() else {
            return false;
        };
        if window != ProfileMode::Normal
            || self.mode != ProfileMode::Normal
            || snapshot.directory.is_some()
            || !self.current(window, snapshot)
            || !item.can_disable()
        {
            return false;
        }
        if let Change::Revoke(capability) = change
            && !item
                .permissions
                .iter()
                .any(|&(cap, grant)| cap == capability && grant.granted())
        {
            return false;
        }
        let applied = self
            .edit(|_, sessions| {
                for session in sessions.iter_mut().filter(|s| s.is_enabled(owner)) {
                    match change {
                        Change::Disable => session.disable(),
                        Change::Revoke(capability) => session.revoke(capability),
                    }
                }
            })
            .is_some();
        if applied && change == Change::Disable {
            self.retire_owner_services(owner);
        }
        applied
    }
}

#[cfg(test)]
mod tests;
