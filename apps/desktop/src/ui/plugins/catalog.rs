//! One center per profile. Panels retain only public IDs, derived labels and
//! capabilities, never file names, descriptions, account data or network rules.
mod configuration;
mod contributions;
mod inventory;
mod script;
pub(in crate::ui) mod source;
#[path = "viewers/runtime.rs"]
mod viewer_runtime;
pub(super) use contributions::{Lease, Offer, Purpose};
pub(super) use inventory::{Scan, ScanRequest, discover};

use super::presentation::{
    DetailMeta, capability_bit, capability_id, is_sensitive_capability, permission_label,
};
use gpui::SharedString;
use iris_base::text::has_control_or_bidi;
use iris_plugin_host::{
    Capability, ProfileMode,
    manifest::{Manifest, ManifestIndex, Registration},
    session::{Session, SessionId},
};
use std::{
    cell::RefCell,
    collections::{BTreeMap, HashMap},
    fmt,
    ops::Deref,
    rc::{Rc, Weak},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

pub(super) fn next_revision() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

const EMPTY: &str = "还没有插件。无需安装插件也能打开本地视频、音频和图片。";
const NO_MATCH: &str = "没有匹配的插件。试试切换标签或状态。";
pub(super) const PAGE_SIZE: usize = 5;
const MAX_PROJECTION_CACHE: usize = 16;

type DirProjectionSlot = ((Weak<[Item]>, Filters), CachedProjection);

#[derive(Default)]
struct CenterCache {
    revision: u64,
    owners_by_id: HashMap<String, Registration>,
    session_ids: Vec<SessionId>,
    sessions_by_owner: HashMap<usize, usize>,
    ordered_sessions: Vec<(Registration, Vec<usize>)>,
    live_sig: u64,
    trust_sig: u64,
    all_items: Option<Rc<[Item]>>,
    catalog_projections: Vec<(Filters, CachedProjection)>,
    directory_projections: Vec<DirProjectionSlot>,
}

struct CachedProjection {
    items: Rc<[Item]>,
    empty: bool,
    by_id: HashMap<SharedString, usize>,
}

#[derive(Clone, Copy, Default)]
struct OwnerLiveState {
    status: Status,
    enabled_sessions: usize,
    user_mask: u32,
    any_mask: u32,
}

impl OwnerLiveState {
    #[inline]
    fn grant_for(self, cap: Capability) -> Grant {
        let bit = capability_bit(cap);
        if (self.user_mask & bit) != 0 {
            Grant::User
        } else if (self.any_mask & bit) != 0 {
            Grant::Delegated
        } else {
            Grant::None
        }
    }
}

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
    revision: u64,
    cache: RefCell<CenterCache>,
}

fn cycle<T: Copy + PartialEq>(seq: &[T], cur: T) -> T {
    seq.iter()
        .position(|&x| x == cur)
        .map_or(seq[0], |i| seq[(i + 1) % seq.len()])
}

#[repr(u8)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(super) enum Tag {
    #[default]
    All = 0,
    Workspace = 1,
    Preset = 2,
    Theme = 3,
    Viewer = 4,
    Source = 5,
    Command = 6,
    Panel = 7,
    Tool = 8,
}

impl Tag {
    pub(super) fn label_bilingual(self, english: bool) -> &'static str {
        let (zh, en) = match self {
            Self::All => ("全部", "All"),
            Self::Workspace => ("工作区", "Workspace"),
            Self::Preset => ("预设", "Preset"),
            Self::Theme => ("主题", "Theme"),
            Self::Viewer => ("内容查看器", "Content viewer"),
            Self::Source => ("来源", "Source"),
            Self::Command => ("命令", "Command"),
            Self::Panel => ("面板", "Panel"),
            Self::Tool => ("工具", "Tool"),
        };
        if english { en } else { zh }
    }

    pub(super) fn label(self) -> &'static str {
        self.label_bilingual(false)
    }

    pub(super) fn next(self, directory: bool) -> Self {
        use Tag::*;
        let seq: &[Self] = if directory {
            &[All, Theme, Source, Tool]
        } else {
            &[
                All, Workspace, Preset, Theme, Viewer, Source, Command, Panel,
            ]
        };
        cycle(seq, self)
    }
}

macro_rules! impl_slice_list {
    ($ty:ty, $elem:ty, |$self:ident| $slice:expr) => {
        impl Deref for $ty {
            type Target = [$elem];
            #[inline]
            fn deref(&$self) -> &[$elem] {
                $slice
            }
        }
        impl PartialEq for $ty {
            fn eq(&self, other: &Self) -> bool {
                **self == **other
            }
        }
        impl<const N: usize> PartialEq<[$elem; N]> for $ty {
            fn eq(&self, other: &[$elem; N]) -> bool {
                **self == other[..]
            }
        }
        impl fmt::Debug for $ty {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                (**self).fmt(f)
            }
        }
        impl<'a> IntoIterator for &'a $ty {
            type Item = &'a $elem;
            type IntoIter = std::slice::Iter<'a, $elem>;
            #[inline]
            fn into_iter(self) -> Self::IntoIter {
                (**self).iter()
            }
        }
    };
}

#[derive(Clone, Copy, Default, Eq)]
pub(super) struct TagList {
    mask: u16,
    len: u8,
    items: [Tag; 8],
}

impl TagList {
    #[inline]
    pub(super) fn single(tag: Tag) -> Self {
        let mut list = Self::default();
        list.push(tag);
        list
    }

    #[inline]
    pub(super) fn push(&mut self, tag: Tag) {
        let bit = 1u16 << (tag as u8);
        if (self.mask & bit) == 0 && (self.len as usize) < self.items.len() {
            self.mask |= bit;
            self.items[self.len as usize] = tag;
            self.len += 1;
        }
    }

    #[inline]
    pub(super) fn has(self, tag: Tag) -> bool {
        tag == Tag::All || (self.mask & (1u16 << (tag as u8))) != 0
    }

    fn from_manifest(m: &Manifest) -> Self {
        let panel = !m.dock_panels.is_empty()
            || m.permissions.iter().any(|c| {
                matches!(
                    c,
                    Capability::UiSidebar | Capability::UiToolbar | Capability::UiModal
                )
            });
        [
            (Tag::Workspace, m.workbench.is_some()),
            (Tag::Preset, m.preset.is_some()),
            (Tag::Theme, m.theme.is_some()),
            (
                Tag::Viewer,
                m.supports_content() || iris_plugin_host::manifest::supports_viewer(m),
            ),
            (Tag::Command, !m.commands.is_empty()),
            (
                Tag::Source,
                !m.sources.is_empty() || m.source_provider.is_some(),
            ),
            (Tag::Panel, panel),
        ]
        .into_iter()
        .filter_map(|(t, on)| on.then_some(t))
        .collect()
    }
}

impl_slice_list!(TagList, Tag, |self| &self.items[..usize::from(self.len)]);

impl From<Vec<Tag>> for TagList {
    fn from(vec: Vec<Tag>) -> Self {
        vec.into_iter().collect()
    }
}

impl FromIterator<Tag> for TagList {
    fn from_iter<T: IntoIterator<Item = Tag>>(iter: T) -> Self {
        let mut list = Self::default();
        iter.into_iter().for_each(|t| list.push(t));
        list
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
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
        let (zh, en) = match self {
            Self::All => ("全部", "All"),
            Self::Enabled => ("已启用", "Enabled"),
            Self::Running => ("运行中", "Running"),
            Self::Granted => ("已授权", "Granted"),
            Self::Disabled => ("未启用", "Disabled"),
            Self::Unverified => ("未核验", "Unverified"),
            Self::Compatible => ("版本兼容", "Compatible"),
            Self::Incompatible => ("不兼容", "Incompatible"),
        };
        if english { en } else { zh }
    }

    pub(super) fn label(self) -> &'static str {
        self.label_bilingual(false)
    }

    pub(super) fn next(self, directory: bool) -> Self {
        use Status::*;
        let seq: &[Self] = if directory {
            &[All, Compatible, Incompatible]
        } else {
            &[All, Enabled, Running, Granted, Disabled, Unverified]
        };
        cycle(seq, self)
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Hash)]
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
    #[inline]
    pub(super) fn granted(self) -> bool {
        matches!(self, Self::User | Self::Delegated)
    }
}

#[derive(Clone, Default, Eq)]
pub(super) struct PermList {
    items: Arc<[(Capability, Grant)]>,
    granted: bool,
}

impl PermList {
    #[inline]
    pub(super) fn any_granted(&self) -> bool {
        self.granted
    }
}

impl_slice_list!(PermList, (Capability, Grant), |self| &self.items);

impl From<Vec<(Capability, Grant)>> for PermList {
    fn from(vec: Vec<(Capability, Grant)>) -> Self {
        let granted = vec.iter().any(|(_, g)| g.granted());
        Self {
            items: vec.into(),
            granted,
        }
    }
}

impl FromIterator<(Capability, Grant)> for PermList {
    fn from_iter<T: IntoIterator<Item = (Capability, Grant)>>(iter: T) -> Self {
        Self::from(iter.into_iter().collect::<Vec<_>>())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Target {
    Live(Registration),
    Selection(SharedString),
    Listing(SharedString),
}

impl Target {
    #[inline]
    pub(super) fn id(&self) -> &str {
        match self {
            Self::Live(owner) => owner.id(),
            Self::Selection(id) | Self::Listing(id) => id.as_ref(),
        }
    }

    #[inline]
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
    pub detail: Option<SharedString>,
    pub configurable: bool,
    pub tags: TagList,
    pub status: Status,
    pub permissions: PermList,
}

impl Item {
    #[inline]
    pub(super) fn can_disable(&self) -> bool {
        self.owner.registration().is_some()
            && matches!(self.status, Status::Enabled | Status::Running)
    }

    #[inline]
    fn matches(&self, filter: Filters) -> bool {
        self.tags.has(filter.tag)
            && match filter.status {
                Status::All => true,
                Status::Enabled => self.can_disable(),
                Status::Granted => self.permissions.any_granted(),
                status => self.status == status,
            }
    }
}

#[derive(Clone)]
pub(super) struct Snapshot {
    pub items: Rc<[Item]>,
    pub offers: Vec<Offer>,
    pub directory: Option<Rc<[Item]>>,
    pub examples: bool,
    pub filters: Filters,
    pub selected: usize,
    mode: ProfileMode,
    empty: bool,
    revision: u64,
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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

pub(in crate::ui::plugins) fn sanitize_label(
    raw: Option<&str>,
    max_chars: usize,
) -> Option<String> {
    let text = raw?.trim();
    (!text.is_empty()
        && text.chars().count() <= max_chars
        && !has_control_or_bidi(text)
        && !text.contains(['\r', '\n', '\u{2028}', '\u{2029}']))
    .then(|| text.to_owned())
}

fn build_cached_projection(src: &Rc<[Item]>, filters: Filters) -> CachedProjection {
    let items: Rc<[Item]> = if filters == Filters::default() {
        src.clone()
    } else {
        src.iter()
            .filter(|it| it.matches(filters))
            .cloned()
            .collect::<Vec<_>>()
            .into()
    };
    let mut by_id = HashMap::with_capacity(items.len());
    for (idx, item) in items.iter().enumerate() {
        by_id
            .entry(SharedString::from(item.owner.id().to_owned()))
            .or_insert(idx);
    }
    CachedProjection {
        items,
        empty: src.is_empty(),
        by_id,
    }
}

fn cached_projection<K: Eq>(
    slots: &mut Vec<(K, CachedProjection)>,
    key: K,
    build: impl FnOnce() -> CachedProjection,
) -> &CachedProjection {
    if let Some(pos) = slots.iter().position(|(k, _)| *k == key) {
        return &slots[pos].1;
    }
    if slots.len() >= MAX_PROJECTION_CACHE {
        slots.remove(0);
    }
    slots.push((key, build()));
    &slots.last().expect("pushed").1
}

#[inline]
fn resolve_selected(
    proj: &CachedProjection,
    preferred: Option<&Target>,
) -> (Rc<[Item]>, bool, usize) {
    let sel = preferred
        .and_then(|t| {
            proj.by_id
                .get(t.id())
                .copied()
                .filter(|&i| proj.items.get(i).is_some_and(|it| &it.owner == t))
        })
        .unwrap_or(0);
    (proj.items.clone(), proj.empty, sel)
}

fn parse_hex_rgb(raw: &Option<String>, fallback: u32) -> u32 {
    let Some(hex) = raw.as_deref().and_then(|s| s.trim().strip_prefix('#')) else {
        return fallback;
    };
    if !matches!(hex.len(), 6 | 8) || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return fallback;
    }
    hex.get(..6)
        .and_then(|rgb| u32::from_str_radix(rgb, 16).ok())
        .unwrap_or(fallback)
}

fn contrast_ratio(a: u32, b: u32) -> f64 {
    let ch = |byte: u32| {
        let c = f64::from(byte) / 255.0;
        if c <= 0.03928 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    let lum = |rgb: u32| {
        0.2126 * ch((rgb >> 16) & 0xff) + 0.7152 * ch((rgb >> 8) & 0xff) + 0.0722 * ch(rgb & 0xff)
    };
    let (la, lb) = (lum(a), lum(b));
    (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
}

fn theme_colors(
    base: crate::ui::kit::Colors,
    spec: &iris_plugin_host::UiThemeSpec,
) -> Option<crate::ui::kit::Colors> {
    let c = crate::ui::kit::Colors {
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
        scrim: base.scrim,
    };
    [c.window, c.panel, c.hover, c.selected]
        .into_iter()
        .all(|bg| {
            contrast_ratio(c.text, bg) >= 4.5
                && contrast_ratio(c.muted, bg) >= 3.0
                && contrast_ratio(c.accent, bg) >= 3.0
        })
        .then_some(c)
}

pub(in crate::ui) fn plugins_dir(profile_root: &std::path::Path) -> std::path::PathBuf {
    profile_root.join("plugins")
}

#[inline]
fn owner_ptr(owner: &Registration) -> usize {
    owner.id().as_ptr() as usize
}

impl PluginCenter {
    #[cfg(test)]
    pub(super) fn for_profile(mode: ProfileMode) -> Self {
        Self::with_trust(mode, iris_plugin_host::catalog::LocalTrust::default())
    }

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
            revision: next_revision(),
            cache: RefCell::new(CenterCache::default()),
        }
    }

    fn sync_cache(&self) {
        let rev = self.revision;
        let trust_sig = self.installed.trust_signature();
        let mut cache = self.cache.borrow_mut();
        let sessions_same = cache.revision == rev
            && cache.session_ids.len() == self.sessions.len()
            && cache
                .session_ids
                .iter()
                .zip(&self.sessions)
                .all(|(id, s)| id.belongs_to(s));

        if !sessions_same {
            if cache.revision != rev {
                cache.owners_by_id = self
                    .index
                    .declarations()
                    .map(|(o, _)| (inventory::lower_key(o.id()).into_owned(), o.clone()))
                    .collect();
            }
            cache.revision = rev;
            cache.session_ids = self.sessions.iter().map(Session::identity).collect();
            cache.sessions_by_owner.clear();
            cache.ordered_sessions.clear();
            let mut unmatched: Vec<usize> = (0..self.sessions.len()).collect();
            for (owner, _) in self.index.declarations() {
                if unmatched.is_empty() {
                    break;
                }
                let mut owned = Vec::new();
                unmatched.retain(|&idx| {
                    let hit = self.sessions[idx].registered_for(owner);
                    if hit {
                        owned.push(idx);
                    }
                    !hit
                });
                if !owned.is_empty() {
                    let slot = cache.ordered_sessions.len();
                    cache.sessions_by_owner.insert(owner_ptr(owner), slot);
                    cache.ordered_sessions.push((owner.clone(), owned));
                }
            }
        }

        let mut live_sig = 0xcbf2_9ce4_8422_2325_u64 ^ (self.sessions.len() as u64);
        for (slot, (owner, indices)) in cache.ordered_sessions.iter().enumerate() {
            let perms = self
                .index
                .get(owner)
                .map_or(&[][..], |m| m.permissions.as_slice());
            let mut flags = 0u64;
            for &idx in indices {
                let s = &self.sessions[idx];
                if s.is_enabled(owner) {
                    flags |= 1 | (u64::from(s.is_active()) << 1);
                    for &cap in perms {
                        let bit = u64::from(capability_bit(cap));
                        if s.allows(owner, cap) {
                            flags |= bit << 4;
                        } else if s.has_grant(owner, cap) {
                            flags |= bit << 36;
                        }
                    }
                }
                live_sig = (live_sig ^ ((idx as u64) << 4)).wrapping_mul(0x0100_0000_01b3);
            }
            live_sig = (live_sig ^ (slot as u64) ^ flags).wrapping_mul(0x0100_0000_01b3);
        }

        if !sessions_same || cache.live_sig != live_sig || cache.trust_sig != trust_sig {
            cache.live_sig = live_sig;
            cache.trust_sig = trust_sig;
            cache.all_items = None;
            cache.catalog_projections.clear();
        }
    }

    fn owner_live_state(
        &self,
        owner: &Registration,
        permissions: &[Capability],
        cache: &CenterCache,
    ) -> OwnerLiveState {
        let mut out = OwnerLiveState {
            status: Status::Disabled,
            ..Default::default()
        };
        let Some(&slot) = cache.sessions_by_owner.get(&owner_ptr(owner)) else {
            return out;
        };
        for &idx in &cache.ordered_sessions[slot].1 {
            let session = &self.sessions[idx];
            if !session.is_enabled(owner) {
                continue;
            }
            out.enabled_sessions += 1;
            if session.is_active() {
                out.status = Status::Running;
            } else if out.status == Status::Disabled {
                out.status = Status::Enabled;
            }
            for &cap in permissions {
                let bit = capability_bit(cap);
                if (out.user_mask & bit) != 0 {
                    continue;
                }
                if session.allows(owner, cap) {
                    out.user_mask |= bit;
                    out.any_mask |= bit;
                } else if (out.any_mask & bit) == 0 && session.has_grant(owner, cap) {
                    out.any_mask |= bit;
                }
            }
        }
        out
    }

    pub(super) fn has_active_playback(&self) -> bool {
        self.playback.as_ref().is_some_and(|b| !b.is_empty())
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
        (self.mode == ProfileMode::Normal)
            .then(|| self.playback.get_or_insert_with(Default::default))
            .ok_or(iris_plugin_host::highlights::ErrorCode::Denied)
    }

    pub(super) fn has_active_models(&self) -> bool {
        self.models.as_ref().is_some_and(|q| !q.is_empty())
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
        Ok(self.models.as_mut().expect("initialized"))
    }

    pub(super) fn retire_owner_services(&mut self, owner: &Registration) {
        self.runner.revoke_plugin(owner.id());
        if let Some(b) = self.playback.as_mut() {
            b.stop_owner(owner);
            if b.is_empty() {
                self.playback = None;
            }
        }
        if let Some(q) = self.models.as_mut() {
            q.uninstall(owner);
            if q.is_empty() {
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
        if let Some(b) = self.playback.as_mut() {
            b.observe_player(&self.index, player, load, seeked, None);
            if b.is_empty() {
                self.playback = None;
            }
        }
        if let Some(q) = self.models.as_mut() {
            q.note_pressure(super::jobs::pressure(&[player], interacting));
            if q.is_empty() {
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

    pub(in crate::ui) fn edit<R>(
        &mut self,
        change: impl FnOnce(&mut ManifestIndex, &mut Vec<Session>) -> R,
    ) -> Option<R> {
        if self.mode != ProfileMode::Normal {
            return None;
        }
        if self.inspect(|_, _| ()).is_none() {
            for owner in self
                .installed
                .retire_untrusted(&mut self.index, &mut self.sessions)
            {
                self.retire_owner_services(&owner);
            }
        }
        self.revision = next_revision();
        Some(change(&mut self.index, &mut self.sessions))
    }

    pub(super) fn status(&self, owner: &Registration) -> Status {
        self.sync_cache();
        self.owner_live_state(owner, &[], &self.cache.borrow())
            .status
    }

    pub(super) fn grant(&self, owner: &Registration, capability: Capability) -> Grant {
        self.sync_cache();
        self.owner_live_state(owner, &[capability], &self.cache.borrow())
            .grant_for(capability)
    }

    fn build_live_item(
        &self,
        owner: &Registration,
        manifest: &Manifest,
        cache: &CenterCache,
    ) -> Option<Item> {
        let (authorized, registered, detail) = self.installed.owner_state(owner);
        if !authorized {
            return None;
        }
        let live = self.owner_live_state(owner, &manifest.permissions, cache);
        let configurable = manifest.entry.is_none()
            && (manifest.workbench.is_some()
                || manifest.preset.is_some()
                || manifest.theme.is_some())
            && self.configured_with_state(owner, registered, authorized);
        Some(Item {
            owner: Target::Live(owner.clone()),
            detail,
            configurable,
            tags: TagList::from_manifest(manifest),
            status: live.status,
            permissions: manifest
                .permissions
                .iter()
                .map(|&c| (c, live.grant_for(c)))
                .collect(),
        })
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
            items: Rc::default(),
            offers: Vec::new(),
            directory: None,
            examples: self.is_example_center(),
            filters,
            selected: 0,
            mode,
            empty: true,
            revision: self.revision,
        };
        if mode != ProfileMode::Normal {
            return result;
        }
        if let Some(entries) = directory {
            let mut cache = self.cache.borrow_mut();
            cache
                .directory_projections
                .retain(|((w, _), _)| w.strong_count() > 0);
            let pos = cache.directory_projections.iter().position(|((w, f), _)| {
                *f == filters && w.upgrade().is_some_and(|s| Rc::ptr_eq(&s, &entries))
            });
            let proj = if let Some(i) = pos {
                &cache.directory_projections[i].1
            } else {
                if cache.directory_projections.len() >= MAX_PROJECTION_CACHE {
                    cache.directory_projections.remove(0);
                }
                cache.directory_projections.push((
                    (Rc::downgrade(&entries), filters),
                    build_cached_projection(&entries, filters),
                ));
                &cache.directory_projections.last().expect("pushed").1
            };
            (result.items, result.empty, result.selected) = resolve_selected(proj, preferred);
            result.directory = Some(entries);
            return result;
        }

        self.sync_cache();
        let all_items = {
            let cache = self.cache.borrow();
            if let Some((_, proj)) = cache
                .catalog_projections
                .iter()
                .find(|(f, _)| *f == filters)
            {
                (result.items, result.empty, result.selected) = resolve_selected(proj, preferred);
                drop(cache);
                result.offers = self.offers(&result);
                return result;
            }
            cache.all_items.clone()
        };
        let all_items = all_items.unwrap_or_else(|| {
            let mut all: Vec<Item> = {
                let cache = self.cache.borrow();
                self.index
                    .declarations()
                    .filter_map(|(o, m)| self.build_live_item(o, m, &cache))
                    .collect()
            };
            all.extend(self.installed.unverified());
            let rc: Rc<[Item]> = all.into();
            self.cache.borrow_mut().all_items = Some(rc.clone());
            rc
        });
        let mut cache = self.cache.borrow_mut();
        let proj = cached_projection(&mut cache.catalog_projections, filters, || {
            build_cached_projection(&all_items, filters)
        });
        (result.items, result.empty, result.selected) = resolve_selected(proj, preferred);
        drop(cache);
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
            return snapshot.items.is_empty();
        }
        if snapshot.revision != self.revision {
            return false;
        }
        self.sync_cache();
        let cache = self.cache.borrow();
        let check_item = |i: usize, item: &Item| {
            let Some(owner) = item.owner.registration() else {
                return true;
            };
            let Some(manifest) = self
                .index
                .get(owner)
                .filter(|_| self.installed.authorized(owner))
            else {
                return false;
            };
            let live = self.owner_live_state(owner, &manifest.permissions, &cache);
            let shows_grants = i == snapshot.selected || snapshot.filters.status == Status::Granted;
            item.status == live.status
                && (!shows_grants
                    || item
                        .permissions
                        .iter()
                        .all(|&(c, g)| live.grant_for(c) == g))
        };
        if snapshot.filters.status != Status::All {
            snapshot
                .items
                .iter()
                .enumerate()
                .all(|(i, item)| check_item(i, item))
        } else {
            snapshot.page().all(|i| check_item(i, &snapshot.items[i]))
        }
    }

    fn mutate_owner_sessions(&mut self, owner: &Registration, change: Change) -> bool {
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

    pub(super) fn apply(
        &mut self,
        window: ProfileMode,
        snapshot: &Snapshot,
        change: Change,
    ) -> bool {
        let Some(item) = snapshot.current() else {
            return false;
        };
        let Some(owner) = item.owner.registration().cloned() else {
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
        if let Change::Revoke(cap) = change
            && !item
                .permissions
                .iter()
                .any(|&(c, g)| c == cap && g.granted())
        {
            return false;
        }
        self.mutate_owner_sessions(&owner, change)
    }

    fn format_item_diagnostics(&self, item: &Item, sessions: usize, english: bool) -> String {
        use std::fmt::Write;
        let l = |zh, en| if english { en } else { zh };
        let sep = l("、", ", ");
        let meta = DetailMeta::parse(item.detail.as_deref());
        let mut out = format!("ID: {}\n", item.owner.id());
        if let Some(v) = meta.version {
            let _ = writeln!(out, "{}: {v}", l("版本", "Version"));
        }
        if let Some(api) = meta.api {
            let _ = writeln!(out, "API: {api}");
        }
        let _ = writeln!(
            out,
            "{}: {}\n{}: {sessions}",
            l("状态", "Status"),
            item.status.label_bilingual(english),
            l("活动会话", "Active sessions")
        );
        let tags: Vec<_> = item
            .tags
            .iter()
            .map(|t| t.label_bilingual(english))
            .collect();
        if !tags.is_empty() {
            let _ = writeln!(out, "{}: {}", l("类别", "Kinds"), tags.join(sep));
        }
        let flags: Vec<_> = [
            (meta.pinned, l("已固定", "pinned")),
            (meta.suspended, l("已停用", "suspended")),
            (meta.revoked, l("已撤销", "revoked")),
        ]
        .into_iter()
        .filter_map(|(on, s)| on.then_some(s))
        .collect();
        if !flags.is_empty() {
            let _ = writeln!(out, "{}: {}", l("标记", "Flags"), flags.join(sep));
        }
        if let Some(sha) = meta.sha256 {
            let _ = writeln!(out, "SHA-256: {sha}");
        }
        let _ = writeln!(
            out,
            "{}: {}",
            l("声明权限", "Permissions"),
            item.permissions.len()
        );
        for &(cap, grant) in &item.permissions {
            let g = match grant {
                Grant::User => l("已授权（用户）", "granted (user)"),
                Grant::Delegated => l("已授权（委托）", "granted (delegated)"),
                Grant::Hint => l("提示", "hint"),
                Grant::None => l("未授权", "not granted"),
            };
            let _ = writeln!(out, "  - {} [{g}]", permission_label(cap, english));
        }
        out.push_str(l(
            "此构建不收集运行时配额或插件日志历史。",
            "Runtime quota and plugin log history are not collected in this build.",
        ));
        out
    }

    fn enabled_session_count(&self, item: &Item, cache: &CenterCache) -> usize {
        item.owner.registration().map_or(0, |owner| {
            self.owner_live_state(owner, &[], cache).enabled_sessions
        })
    }

    pub(in crate::ui) fn summaries(
        &self,
        window: ProfileMode,
        english: bool,
    ) -> Vec<PluginSummary> {
        let snapshot = self.project(window, Filters::default(), None, None);
        self.sync_cache();
        let cache = self.cache.borrow();
        let example = self.is_example_center();
        snapshot
            .items
            .iter()
            .map(|item| {
                let meta = DetailMeta::parse(item.detail.as_deref());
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
                            capability_id: capability_id(capability),
                            label_zh: permission_label(capability, false),
                            label_en: permission_label(capability, true),
                            granted,
                            revocable: can_disable && granted,
                            sensitive: is_sensitive_capability(capability),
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
                        .map(|t| t.label_bilingual(english))
                        .collect(),
                    permissions,
                    diagnostics: self.format_item_diagnostics(
                        item,
                        self.enabled_session_count(item, &cache),
                        english,
                    ),
                }
            })
            .collect()
    }

    pub(in crate::ui) fn permissions_audit(
        &self,
        window: ProfileMode,
    ) -> Vec<PermissionAuditGroup> {
        let snapshot = self.project(window, Filters::default(), None, None);
        let mut groups: BTreeMap<&'static str, PermissionAuditGroup> = BTreeMap::new();
        for item in snapshot.items.iter() {
            let enabled = item.can_disable();
            let plugin_id = item.owner.id();
            for &(capability, grant) in &item.permissions {
                let id = capability_id(capability);
                groups
                    .entry(id)
                    .or_insert_with(|| PermissionAuditGroup {
                        capability,
                        capability_id: id,
                        label_zh: permission_label(capability, false),
                        label_en: permission_label(capability, true),
                        sensitive: is_sensitive_capability(capability),
                        outbound: super::consent::is_outbound(capability),
                        entries: Vec::new(),
                    })
                    .entries
                    .push(PermissionAuditEntry {
                        plugin_id: plugin_id.to_owned(),
                        enabled,
                        granted: grant.granted(),
                    });
            }
        }
        let mut result: Vec<_> = groups.into_values().collect();
        for g in &mut result {
            g.entries.sort_by(|a, b| a.plugin_id.cmp(&b.plugin_id));
        }
        result.sort_by_key(|g| (!g.outbound, !g.sensitive, g.capability_id));
        result
    }

    pub(in crate::ui) fn format_plugin_diagnostics(
        &self,
        window: ProfileMode,
        plugin_id: &str,
        english: bool,
    ) -> Option<String> {
        if window != ProfileMode::Normal || self.mode != ProfileMode::Normal {
            return None;
        }
        self.sync_cache();
        let cache = self.cache.borrow();
        if let Some(owner) = cache
            .owners_by_id
            .get(inventory::lower_key(plugin_id).as_ref())
            .filter(|o| o.id() == plugin_id)
            && let Some(manifest) = self.index.get(owner)
            && let Some(item) = self.build_live_item(owner, manifest, &cache)
        {
            return Some(self.format_item_diagnostics(
                &item,
                self.enabled_session_count(&item, &cache),
                english,
            ));
        }
        Some(self.format_item_diagnostics(&self.installed.unverified_item(plugin_id)?, 0, english))
    }

    pub(in crate::ui) fn bundled_summaries(
        &self,
        window: ProfileMode,
        english: bool,
    ) -> Vec<BundledPluginSummary> {
        if self.mode != ProfileMode::Normal {
            return Vec::new();
        }
        let Ok(inv) = iris_plugin_host::catalog::bundled::Bundled::embedded(window) else {
            return Vec::new();
        };
        inv.packages()
            .iter()
            .map(|package| {
                let m = package.manifest();
                let (state, _, installed) = self.bundled_status(package);
                let summary = if english {
                    format!(
                        "Bundled · API {}",
                        m.api_version.as_deref().unwrap_or("unspecified")
                    )
                } else {
                    state
                };
                BundledPluginSummary {
                    id: m.id.clone(),
                    name: m.name.clone(),
                    version: m.version.clone(),
                    summary,
                    installed,
                }
            })
            .collect()
    }

    fn authorized_owner_by_id(&self, plugin_id: &str) -> Option<Registration> {
        self.sync_cache();
        self.cache
            .borrow()
            .owners_by_id
            .get(inventory::lower_key(plugin_id).as_ref())
            .filter(|o| o.id() == plugin_id && self.installed.authorized(o))
            .cloned()
    }

    fn apply_for_plugin(&mut self, window: ProfileMode, plugin_id: &str, change: Change) -> bool {
        if window != ProfileMode::Normal || self.mode != ProfileMode::Normal {
            return false;
        }
        let Some(owner) = self.authorized_owner_by_id(plugin_id) else {
            return false;
        };
        if !matches!(self.status(&owner), Status::Enabled | Status::Running) {
            return false;
        }
        if let Change::Revoke(cap) = change
            && (!self
                .index
                .get(&owner)
                .is_some_and(|m| m.permissions.contains(&cap))
                || !self.grant(&owner, cap).granted())
        {
            return false;
        }
        self.mutate_owner_sessions(&owner, change)
    }

    pub(in crate::ui) fn disable_plugin(&mut self, window: ProfileMode, plugin_id: &str) -> bool {
        self.apply_for_plugin(window, plugin_id, Change::Disable)
    }

    pub(in crate::ui) fn revoke_plugin_permission(
        &mut self,
        window: ProfileMode,
        plugin_id: &str,
        capability: Capability,
    ) -> bool {
        self.apply_for_plugin(window, plugin_id, Change::Revoke(capability))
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
        (window == ProfileMode::Normal && self.mode == ProfileMode::Normal)
            .then(|| self.authorized_owner_by_id(theme_id.strip_prefix("plugin:")?))
            .flatten()
            .and_then(|owner| theme_colors(base, self.index.get(&owner)?.theme.as_ref()?))
    }

    fn granted_manifests_with(
        &self,
        window: ProfileMode,
        capability: Capability,
    ) -> Vec<(Registration, &Manifest)> {
        if window != ProfileMode::Normal || self.mode != ProfileMode::Normal {
            return Vec::new();
        }
        self.sync_cache();
        let cache = self.cache.borrow();
        cache
            .ordered_sessions
            .iter()
            .filter_map(|(owner, _)| {
                let manifest = self
                    .index
                    .get(owner)
                    .filter(|_| self.installed.authorized(owner))?;
                let live = self.owner_live_state(owner, &[capability], &cache);
                (live.status != Status::Disabled && live.any_mask != 0)
                    .then(|| (owner.clone(), manifest))
            })
            .collect()
    }

    pub(in crate::ui) fn toolbar_items(&self, window: ProfileMode) -> Vec<PluginToolbarItem> {
        self.granted_manifests_with(window, Capability::UiToolbar)
            .into_iter()
            .flat_map(|(owner, m)| {
                let pid = owner.id().to_owned();
                m.commands.iter().filter_map(move |cmd| {
                    Some(PluginToolbarItem {
                        plugin_id: pid.clone(),
                        command_id: cmd.id.clone(),
                        label: sanitize_label(Some(&cmd.title), 32)?,
                    })
                })
            })
            .collect()
    }

    pub(in crate::ui) fn status_badges(&self, window: ProfileMode) -> Vec<PluginStatusBadge> {
        self.granted_manifests_with(window, Capability::UiStatus)
            .into_iter()
            .map(|(owner, m)| PluginStatusBadge {
                plugin_id: owner.id().to_owned(),
                label: sanitize_label(Some(&m.name), 24).unwrap_or_else(|| owner.id().to_owned()),
            })
            .collect()
    }
}

#[cfg(test)]
mod tests;
