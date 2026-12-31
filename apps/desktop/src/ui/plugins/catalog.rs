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
    pub(super) fn label_bilingual(self, english: bool) -> &'static str {
        match (self, english) {
            (Self::All, false) => "全部",
            (Self::All, true) => "All",
            (Self::Workspace, false) => "工作区",
            (Self::Workspace, true) => "Workspace",
            (Self::Preset, false) => "预设",
            (Self::Preset, true) => "Preset",
            (Self::Theme, false) => "主题",
            (Self::Theme, true) => "Theme",
            (Self::Viewer, false) => "内容查看器",
            (Self::Viewer, true) => "Content viewer",
            (Self::Source, false) => "来源",
            (Self::Source, true) => "Source",
            (Self::Command, false) => "命令",
            (Self::Command, true) => "Command",
            (Self::Panel, false) => "面板",
            (Self::Panel, true) => "Panel",
            (Self::Tool, false) => "工具",
            (Self::Tool, true) => "Tool",
        }
    }

    pub(super) fn label(self) -> &'static str {
        self.label_bilingual(false)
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
    pub(super) fn label_bilingual(self, english: bool) -> &'static str {
        match (self, english) {
            (Self::All, false) => "全部",
            (Self::All, true) => "All",
            (Self::Enabled, false) => "已启用",
            (Self::Enabled, true) => "Enabled",
            (Self::Running, false) => "运行中",
            (Self::Running, true) => "Running",
            (Self::Granted, false) => "已授权",
            (Self::Granted, true) => "Granted",
            (Self::Disabled, false) => "未启用",
            (Self::Disabled, true) => "Disabled",
            (Self::Unverified, false) => "未核验",
            (Self::Unverified, true) => "Unverified",
            (Self::Compatible, false) => "版本兼容",
            (Self::Compatible, true) => "Compatible",
            (Self::Incompatible, false) => "不兼容",
            (Self::Incompatible, true) => "Incompatible",
        }
    }

    pub(super) fn label(self) -> &'static str {
        self.label_bilingual(false)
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::ui) struct PluginPermissionSummary {
    pub capability: Capability,
    pub capability_id: &'static str,
    pub label_zh: &'static str,
    pub label_en: &'static str,
    pub granted: bool,
    pub revocable: bool,
    pub sensitive: bool,
    pub outbound: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::ui) struct PluginSummary {
    pub id: String,
    pub version: Option<String>,
    pub api_version: Option<String>,
    pub status_label: &'static str,
    pub is_error: bool,
    pub enabled: bool,
    pub can_disable: bool,
    pub can_uninstall: bool,
    pub configurable: bool,
    pub pinned: bool,
    pub suspended: bool,
    pub revoked: bool,
    pub sha256: Option<String>,
    pub tags: Vec<&'static str>,
    pub permissions: Vec<PluginPermissionSummary>,
    pub diagnostics: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::ui) struct PermissionAuditEntry {
    pub plugin_id: String,
    pub enabled: bool,
    pub granted: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::ui) struct PermissionAuditGroup {
    pub capability: Capability,
    pub capability_id: &'static str,
    pub label_zh: &'static str,
    pub label_en: &'static str,
    pub sensitive: bool,
    pub outbound: bool,
    pub entries: Vec<PermissionAuditEntry>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::ui) struct BundledPluginSummary {
    pub id: String,
    pub name: String,
    pub version: String,
    pub summary: String,
    pub installed: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::ui) struct PluginThemeSummary {
    pub plugin_id: String,
    pub theme_id: String,
    pub label: String,
    pub window_rgb: u32,
    pub panel_rgb: u32,
    pub accent_rgb: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::ui) struct PluginToolbarItem {
    pub plugin_id: String,
    pub command_id: String,
    pub label: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::ui) struct PluginStatusBadge {
    pub plugin_id: String,
    pub label: String,
}

fn sanitize_label(raw: Option<&str>, max_chars: usize) -> Option<String> {
    let text = raw?.trim();
    if text.is_empty()
        || text.chars().count() > max_chars
        || text
            .chars()
            .any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'))
    {
        return None;
    }
    Some(text.to_owned())
}

fn parse_hex_rgb(raw: &Option<String>, fallback: u32) -> u32 {
    let Some(text) = raw.as_deref() else {
        return fallback;
    };
    let Some(hex) = text.trim().strip_prefix('#') else {
        return fallback;
    };
    match hex.len() {
        6 => u32::from_str_radix(hex, 16).unwrap_or(fallback),
        8 => u32::from_str_radix(&hex[..6], 16).unwrap_or(fallback),
        _ => fallback,
    }
}

fn channel_luminance(byte: u32) -> f64 {
    let c = f64::from(byte) / 255.0;
    if c <= 0.03928 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

fn contrast_ratio(a: u32, b: u32) -> f64 {
    let lum = |rgb: u32| {
        0.2126 * channel_luminance((rgb >> 16) & 0xff)
            + 0.7152 * channel_luminance((rgb >> 8) & 0xff)
            + 0.0722 * channel_luminance(rgb & 0xff)
    };
    let (la, lb) = (lum(a), lum(b));
    (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
}

fn theme_colors(
    base: crate::ui::kit::Colors,
    spec: &iris_plugin_host::UiThemeSpec,
) -> Option<crate::ui::kit::Colors> {
    let colors = crate::ui::kit::Colors {
        window: parse_hex_rgb(&spec.window_bg, base.window),
        panel: parse_hex_rgb(&spec.panel, base.panel),
        hover: parse_hex_rgb(&spec.hover, base.hover),
        selected: parse_hex_rgb(&spec.selected, base.selected),
        line: parse_hex_rgb(&spec.line, base.line),
        text: parse_hex_rgb(&spec.text, base.text),
        muted: parse_hex_rgb(&spec.text_muted, base.muted),
        dim: parse_hex_rgb(&spec.text_dim, base.dim),
        faint: parse_hex_rgb(&spec.text_faint, base.faint),
        accent: parse_hex_rgb(&spec.accent, base.accent),
        track: parse_hex_rgb(&spec.timeline_track, base.track),
        // Never allow a plugin theme to weaken the backdrop scrim.
        scrim: base.scrim,
    };
    [colors.window, colors.panel, colors.hover, colors.selected]
        .into_iter()
        .all(|bg| {
            contrast_ratio(colors.text, bg) >= 4.5
                && contrast_ratio(colors.muted, bg) >= 3.0
                && contrast_ratio(colors.accent, bg) >= 3.0
        })
        .then_some(colors)
}

pub(in crate::ui) fn plugins_dir(profile_root: &std::path::Path) -> std::path::PathBuf {
    profile_root.join("plugins")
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

    fn format_item_diagnostics(&self, item: &Item, english: bool) -> String {
        use std::fmt::Write;
        let meta = super::presentation::DetailMeta::parse(item.detail.as_deref());
        let status = item.status.label_bilingual(english);
        let tags: Vec<_> = item
            .tags
            .iter()
            .map(|tag| tag.label_bilingual(english))
            .collect();
        let sessions = item.owner.registration().map_or(0, |owner| {
            self.sessions.iter().filter(|s| s.is_enabled(owner)).count()
        });
        let mut out = String::new();
        let _ = writeln!(out, "ID: {}", item.owner.id());
        if let Some(version) = meta.version {
            let _ = writeln!(
                out,
                "{}: {version}",
                if english { "Version" } else { "版本" }
            );
        }
        if let Some(api) = meta.api {
            let _ = writeln!(out, "API: {api}");
        }
        let _ = writeln!(out, "{}: {status}", if english { "Status" } else { "状态" });
        let _ = writeln!(
            out,
            "{}: {sessions}",
            if english {
                "Active sessions"
            } else {
                "活动会话"
            }
        );
        if !tags.is_empty() {
            let sep = if english { ", " } else { "、" };
            let _ = writeln!(
                out,
                "{}: {}",
                if english { "Kinds" } else { "类别" },
                tags.join(sep)
            );
        }
        let mut flags = Vec::new();
        if meta.pinned {
            flags.push(if english { "pinned" } else { "已固定" });
        }
        if meta.suspended {
            flags.push(if english { "suspended" } else { "已停用" });
        }
        if meta.revoked {
            flags.push(if english { "revoked" } else { "已撤销" });
        }
        if !flags.is_empty() {
            let sep = if english { ", " } else { "、" };
            let _ = writeln!(
                out,
                "{}: {}",
                if english { "Flags" } else { "标记" },
                flags.join(sep)
            );
        }
        if let Some(sha) = meta.sha256 {
            let _ = writeln!(out, "SHA-256: {sha}");
        }
        let _ = writeln!(
            out,
            "{}: {}",
            if english {
                "Permissions"
            } else {
                "声明权限"
            },
            item.permissions.len()
        );
        for &(cap, grant) in &item.permissions {
            let label = super::presentation::permission_label(cap, english);
            let grant_label = match (grant, english) {
                (Grant::User, false) => "已授权（用户）",
                (Grant::User, true) => "granted (user)",
                (Grant::Delegated, false) => "已授权（委托）",
                (Grant::Delegated, true) => "granted (delegated)",
                (Grant::Hint, false) => "提示",
                (Grant::Hint, true) => "hint",
                (Grant::None, false) => "未授权",
                (Grant::None, true) => "not granted",
            };
            let _ = writeln!(out, "  - {label} [{grant_label}]");
        }
        let _ = write!(
            out,
            "{}",
            if english {
                "Runtime quota and plugin log history are not collected in this build."
            } else {
                "此构建不收集运行时配额或插件日志历史。"
            }
        );
        out
    }

    pub(in crate::ui) fn summaries(
        &self,
        window: ProfileMode,
        english: bool,
    ) -> Vec<PluginSummary> {
        let snapshot = self.project(window, Filters::default(), None, None);
        let example = self.is_example_center();
        snapshot
            .items
            .iter()
            .map(|item| {
                let meta = super::presentation::DetailMeta::parse(item.detail.as_deref());
                let can_disable = item.can_disable();
                let can_uninstall = !example
                    && match &item.owner {
                        Target::Live(owner) => self.installed.registered(owner),
                        Target::Selection(_) => true,
                        Target::Listing(_) => false,
                    };
                let permissions = item
                    .permissions
                    .iter()
                    .map(|&(capability, grant)| {
                        let granted = grant.granted();
                        PluginPermissionSummary {
                            capability,
                            capability_id: super::presentation::capability_id(capability),
                            label_zh: super::presentation::permission_label(capability, false),
                            label_en: super::presentation::permission_label(capability, true),
                            granted,
                            revocable: can_disable && granted,
                            sensitive: super::presentation::is_sensitive_capability(capability),
                            outbound: super::consent::is_outbound(capability),
                        }
                    })
                    .collect();
                PluginSummary {
                    id: item.owner.id().to_owned(),
                    version: meta.version.map(str::to_owned),
                    api_version: meta.api.map(str::to_owned),
                    status_label: item.status.label_bilingual(english),
                    is_error: matches!(item.status, Status::Unverified | Status::Incompatible)
                        || meta.revoked,
                    enabled: can_disable,
                    can_disable,
                    can_uninstall,
                    configurable: item.configurable,
                    pinned: meta.pinned,
                    suspended: meta.suspended,
                    revoked: meta.revoked,
                    sha256: meta.sha256.map(str::to_owned),
                    tags: item
                        .tags
                        .iter()
                        .map(|tag| tag.label_bilingual(english))
                        .collect(),
                    permissions,
                    diagnostics: self.format_item_diagnostics(item, english),
                }
            })
            .collect()
    }

    pub(in crate::ui) fn permissions_audit(
        &self,
        window: ProfileMode,
    ) -> Vec<PermissionAuditGroup> {
        let snapshot = self.project(window, Filters::default(), None, None);
        let mut groups: std::collections::BTreeMap<&'static str, PermissionAuditGroup> =
            std::collections::BTreeMap::new();
        for item in &snapshot.items {
            let enabled = item.can_disable();
            let plugin_id = item.owner.id();
            for &(capability, grant) in &item.permissions {
                let id = super::presentation::capability_id(capability);
                let group = groups.entry(id).or_insert_with(|| PermissionAuditGroup {
                    capability,
                    capability_id: id,
                    label_zh: super::presentation::permission_label(capability, false),
                    label_en: super::presentation::permission_label(capability, true),
                    sensitive: super::presentation::is_sensitive_capability(capability),
                    outbound: super::consent::is_outbound(capability),
                    entries: Vec::new(),
                });
                group.entries.push(PermissionAuditEntry {
                    plugin_id: plugin_id.to_owned(),
                    enabled,
                    granted: grant.granted(),
                });
            }
        }
        groups.into_values().collect()
    }

    pub(in crate::ui) fn format_plugin_diagnostics(
        &self,
        window: ProfileMode,
        plugin_id: &str,
        english: bool,
    ) -> Option<String> {
        let snapshot = self.project(window, Filters::default(), None, None);
        let item = snapshot
            .items
            .iter()
            .find(|item| item.owner.id() == plugin_id)?;
        Some(self.format_item_diagnostics(item, english))
    }

    pub(in crate::ui) fn bundled_summaries(&self, english: bool) -> Vec<BundledPluginSummary> {
        let Ok(inventory) =
            iris_plugin_host::catalog::bundled::Bundled::embedded(ProfileMode::Normal)
        else {
            return Vec::new();
        };
        inventory
            .packages()
            .iter()
            .map(|package| {
                let manifest = package.manifest();
                let (state, _) = self.bundled_status(package);
                let summary = if english {
                    format!(
                        "Bundled · API {}",
                        manifest.api_version.as_deref().unwrap_or("unspecified")
                    )
                } else {
                    state
                };
                BundledPluginSummary {
                    id: manifest.id.clone(),
                    name: manifest.name.clone(),
                    version: manifest.version.clone(),
                    summary,
                    installed: self.has_installed_bundle(package),
                }
            })
            .collect()
    }

    pub(in crate::ui) fn disable_plugin(&mut self, window: ProfileMode, plugin_id: &str) -> bool {
        let mut snapshot = self.project(window, Filters::default(), None, None);
        let Some(index) = snapshot
            .items
            .iter()
            .position(|item| item.owner.id() == plugin_id)
        else {
            return false;
        };
        snapshot.selected = index;
        self.apply(window, &snapshot, Change::Disable)
    }

    pub(in crate::ui) fn revoke_plugin_permission(
        &mut self,
        window: ProfileMode,
        plugin_id: &str,
        capability: Capability,
    ) -> bool {
        let mut snapshot = self.project(window, Filters::default(), None, None);
        let Some(index) = snapshot
            .items
            .iter()
            .position(|item| item.owner.id() == plugin_id)
        else {
            return false;
        };
        snapshot.selected = index;
        self.apply(window, &snapshot, Change::Revoke(capability))
    }

    pub(in crate::ui) fn plugin_themes(&self, window: ProfileMode) -> Vec<PluginThemeSummary> {
        if window != ProfileMode::Normal || self.mode != ProfileMode::Normal {
            return Vec::new();
        }
        let base = crate::ui::kit::Appearance::default().colors();
        self.index
            .declarations()
            .filter(|(owner, _)| self.installed.authorized(owner))
            .filter_map(|(owner, manifest)| {
                let spec = manifest.theme.as_ref()?;
                let colors = theme_colors(base, spec)?;
                Some(PluginThemeSummary {
                    plugin_id: owner.id().to_owned(),
                    theme_id: format!("plugin:{}", owner.id()),
                    label: sanitize_label(spec.name.as_deref(), 40)
                        .unwrap_or_else(|| owner.id().to_owned()),
                    window_rgb: colors.window,
                    panel_rgb: colors.panel,
                    accent_rgb: colors.accent,
                })
            })
            .collect()
    }

    pub(in crate::ui) fn plugin_theme_colors(
        &self,
        window: ProfileMode,
        theme_id: &str,
        base: crate::ui::kit::Colors,
    ) -> Option<crate::ui::kit::Colors> {
        if window != ProfileMode::Normal || self.mode != ProfileMode::Normal {
            return None;
        }
        let plugin_id = theme_id.strip_prefix("plugin:")?;
        let (_, manifest) = self
            .index
            .declarations()
            .find(|(owner, _)| owner.id() == plugin_id && self.installed.authorized(owner))?;
        theme_colors(base, manifest.theme.as_ref()?)
    }

    pub(in crate::ui) fn toolbar_items(&self, window: ProfileMode) -> Vec<PluginToolbarItem> {
        if window != ProfileMode::Normal || self.mode != ProfileMode::Normal {
            return Vec::new();
        }
        let mut items = Vec::new();
        for (owner, manifest) in self.index.declarations() {
            if !self.installed.authorized(owner)
                || self.status(owner) == Status::Disabled
                || !self.grant(owner, Capability::UiToolbar).granted()
            {
                continue;
            }
            for command in &manifest.commands {
                if let Some(label) = sanitize_label(Some(command.title.as_str()), 32) {
                    items.push(PluginToolbarItem {
                        plugin_id: owner.id().to_owned(),
                        command_id: command.id.clone(),
                        label,
                    });
                }
            }
        }
        items
    }

    pub(in crate::ui) fn status_badges(&self, window: ProfileMode) -> Vec<PluginStatusBadge> {
        if window != ProfileMode::Normal || self.mode != ProfileMode::Normal {
            return Vec::new();
        }
        self.index
            .declarations()
            .filter(|(owner, _)| {
                self.installed.authorized(owner)
                    && self.status(owner) != Status::Disabled
                    && self.grant(owner, Capability::UiStatus).granted()
            })
            .map(|(owner, manifest)| PluginStatusBadge {
                plugin_id: owner.id().to_owned(),
                label: sanitize_label(Some(manifest.name.as_str()), 24)
                    .unwrap_or_else(|| owner.id().to_owned()),
            })
            .collect()
    }
}

#[cfg(test)]
mod tests;
