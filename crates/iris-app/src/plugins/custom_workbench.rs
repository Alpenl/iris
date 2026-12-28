//! Per-window declarative custom workbench state, host-derived consent disclosure,
//! auxiliary window management, headless Arc dial & button state machines, and
//! localized workbench string resolution (Issue #269: 06§4–7).
//!
//! Strictly window-local: NEVER serialized into `WorkbenchSyncSnapshot`, NEVER
//! cloned to sibling windows, and NEVER persisted into `settings.conf` /
//! `PresetRuntime`.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use iris_api::i18n::format_message_with_fallback;
use iris_api::v2::{Capability, Id, Manifest};
use iris_api::workbench_view::WORKBENCH_MAX_AUXILIARY_WINDOWS;
use iris_api::{
    ArcEdge, ArcSpec, DerivedWorkbenchScope, PresetWindowFrame, TextFormat, TextSpec, ViewAction,
    ViewBinding, ViewNode, WorkbenchSpec, WorkbenchViewDoc,
};
use iris_core::locale::UiLocale;
use iris_core::player::format_time;
use iris_core::settings::WindowFrame;
use iris_plugin_host::{PluginInfo, ValidatedWorkbenchBundle};

use super::catalog_visits::{CatalogEntryKey, CatalogEntryTarget};
use crate::state_util::{MAX_NAVIGATION_HISTORY_DEPTH, NavigationHistory};

/// Maximum open auxiliary tool/inspector windows allowed for one custom workbench window.
pub const MAX_AUXILIARY_WINDOWS_PER_WORKBENCH: usize = WORKBENCH_MAX_AUXILIARY_WINDOWS;

/// Maximum duration a committed dial seek holds `PendingConfirm` against stale playback ticks.
pub const DIAL_CONFIRM_TIMEOUT: Duration = Duration::from_millis(1200);

/// Landing tolerance (seconds) within which an incoming playback position confirms a committed seek.
pub const DIAL_CONFIRM_TOLERANCE_SECS: f64 = 0.75;

/// Host-generated localized consent prompt derived strictly from a validated
/// [`ValidatedWorkbenchBundle`]'s [`DerivedWorkbenchScope`] and manifest permissions
/// (never trusting freeform plugin copy for security boundaries).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkbenchConsentPrompt {
    pub plugin_id: String,
    pub plugin_name: String,
    pub installation_id: String,
    pub content_digest: [u8; 32],
    pub has_wasm_code: bool,
    pub permissions: BTreeSet<Capability>,
    pub derived_scope: DerivedWorkbenchScope,
    pub title: String,
    pub summary: String,
    pub capabilities_lines: Vec<String>,
    pub boundary_guarantees: Vec<String>,
}

/// Builds a host-derived, localized [`WorkbenchConsentPrompt`] for switching a
/// window into a plugin's custom workbench (06§4).
pub fn build_workbench_consent_prompt(
    info: &PluginInfo,
    manifest: &Manifest,
    bundle: &ValidatedWorkbenchBundle,
    locale: UiLocale,
) -> Option<WorkbenchConsentPrompt> {
    let installed = info
        .binding
        .as_ref()
        .filter(|b| b.is_live())
        .map(|b| &b.installed)
        .or(info.installed.as_ref())?;
    let plugin_name = if manifest.name.trim().is_empty() {
        manifest.id.clone()
    } else {
        manifest.name.trim().to_owned()
    };
    let has_wasm_code = manifest.entry.is_some();
    let permissions: BTreeSet<Capability> = installed.grants.clone();
    let scope = bundle.derived_scope.clone();

    let title = match locale {
        UiLocale::ZhHans => format!("切换到自定义工作台 · {plugin_name}"),
        UiLocale::En => format!("Switch to Custom Workbench · {plugin_name}"),
    };

    let mut capabilities_lines = Vec::new();
    let mut readouts = scope
        .bindings
        .iter()
        .filter_map(|binding| match binding {
            ViewBinding::PlaybackPosition => Some(locale.pick("播放进度", "playback position")),
            ViewBinding::PlaybackDuration => Some(locale.pick("媒体时长", "duration")),
            ViewBinding::PlaybackPaused => Some(locale.pick("暂停状态", "pause state")),
            ViewBinding::PlaybackBuffering => Some(locale.pick("缓冲状态", "buffering state")),
            ViewBinding::PlaybackSeekable => Some(locale.pick("能否跳转", "seek availability")),
            ViewBinding::PlaybackVolume => Some(locale.pick("音量", "volume")),
            ViewBinding::PlaybackMuted => Some(locale.pick("静音状态", "mute state")),
            ViewBinding::PlaybackMode => Some(locale.pick("播放模式", "playback mode")),
            ViewBinding::MediaCreator => Some(locale.pick("创作者", "creator")),
            ViewBinding::MediaCollection => Some(locale.pick("所属集合", "collection")),
            ViewBinding::MediaCover => Some(locale.pick("媒体封面", "artwork")),
            ViewBinding::PlaybackVariant => Some(locale.pick("当前版本", "active variant")),
            ViewBinding::GroupProgress => {
                Some(locale.pick("列表加载进度", "playlist loading progress"))
            }
            ViewBinding::TimedText => Some(locale.pick(
                "当前媒体的时间文本",
                "timed transcript for the current media",
            )),
            ViewBinding::AudioCodec
            | ViewBinding::AudioSampleRate
            | ViewBinding::AudioChannels
            | ViewBinding::AudioFormat
            | ViewBinding::AudioBitrate
            | ViewBinding::AudioBitDepth => Some(locale.pick("音频参数", "audio parameters")),
            ViewBinding::MediaTitle => Some(locale.pick("媒体标题", "media title")),
            ViewBinding::LyricsCurrentLine => {
                Some(locale.pick("实时字幕或歌词", "live subtitles or lyrics"))
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    readouts.dedup();
    if scope
        .bindings
        .iter()
        .any(|b| matches!(b, ViewBinding::AudioLevels | ViewBinding::AudioSpectrum))
    {
        capabilities_lines.push(locale.pick("仅在你另行允许后，宿主才在此窗口及关联窗显示当前音轨的电平或频谱。插件无法读取音频。","Enable levels or spectrum separately for the current track in this window and its auxiliary views. The plugin cannot read audio.").to_owned());
    }
    if !readouts.is_empty() {
        capabilities_lines.push(match locale {
            UiLocale::ZhHans => format!("仅展示{}", readouts.join("、")),
            UiLocale::En => format!("Display only {}", readouts.join(", ")),
        });
    }
    let browses_sources = scope.bindings.iter().any(|b| {
        matches!(
            b,
            ViewBinding::MediaSources
                | ViewBinding::SourceEntries
                | ViewBinding::ItemCreator
                | ViewBinding::ItemCollection
                | ViewBinding::ItemUnavailableReason
                | ViewBinding::ItemName
                | ViewBinding::ItemThumbnail
                | ViewBinding::SelectionName
        )
    });
    if browses_sources {
        capabilities_lines.push(
            locale
                .pick(
                    "展示已启用媒体源的目录列表与缩略图",
                    "Display directory listings and thumbnails from enabled media sources",
                )
                .to_owned(),
        );
    }
    if scope.bindings.contains(&ViewBinding::PlaybackList)
        || scope
            .actions
            .iter()
            .any(|a| matches!(a, ViewAction::QueueNext | ViewAction::ReplaceQueue))
    {
        capabilities_lines.push(
            locale
                .pick(
                    "展示当前播放列表，允许你插播、替换或编辑临时队列",
                    "Show the current playlist and let you play next, replace or edit the queue",
                )
                .to_owned(),
        );
    }
    let transport = scope
        .actions
        .iter()
        .filter_map(|action| match action {
            ViewAction::TogglePlayback => Some(locale.pick("播放或暂停", "play or pause")),
            ViewAction::SeekAbsolute => Some(locale.pick("跳转进度", "seek")),
            ViewAction::ToggleFullscreen => Some(locale.pick("切换全屏", "toggle fullscreen")),
            ViewAction::OpenPrevious => Some(locale.pick("打开上一项", "open the previous item")),
            ViewAction::OpenNext => Some(locale.pick("打开下一项", "open the next item")),
            ViewAction::ToggleMute => Some(locale.pick("切换静音", "toggle mute")),
            ViewAction::ChooseVariant => {
                Some(locale.pick("切换媒体版本", "switch stream variants"))
            }
            ViewAction::RetryStream => Some(locale.pick("重试打开媒体", "retry playback")),
            ViewAction::ChoosePlaybackMode | ViewAction::CyclePlaybackMode => {
                Some(locale.pick("切换播放模式", "change playback mode"))
            }
            ViewAction::SetVolume => Some(locale.pick("调节音量", "adjust volume")),
            _ => None,
        })
        .collect::<Vec<_>>();
    if !transport.is_empty() {
        capabilities_lines.push(match locale {
            UiLocale::ZhHans => format!("仅在你操作控件时{}", transport.join("、")),
            UiLocale::En => format!("Only when you operate a control, {}", transport.join(", ")),
        });
    }
    if scope.actions.iter().any(|a| {
        matches!(
            a,
            ViewAction::BrowseSource
                | ViewAction::OpenEntry
                | ViewAction::PlayGroup
                | ViewAction::PlayFromBeginning
                | ViewAction::ResumeEntry
                | ViewAction::PlayEntry
                | ViewAction::RunEntryAction
                | ViewAction::EntryActions
        )
    }) {
        capabilities_lines.push(
            locale
                .pick(
                    "在你点击条目时浏览目录或发起媒体播放",
                    "Browse folders or start media playback on direct user selection",
                )
                .to_owned(),
        );
    }
    if scope
        .actions
        .iter()
        .any(|a| matches!(a, ViewAction::ChooseSubtitle | ViewAction::TranslateTrack))
    {
        capabilities_lines.push(
            locale
                .pick(
                    "在你点击时打开宿主字幕选择或请求已安装翻译插件",
                    "Open host subtitle picker or invoke an installed subtitle translator on user click",
                )
                .to_owned(),
        );
    }
    if !scope.auxiliary_targets.is_empty() {
        let targets: Vec<&str> = scope.auxiliary_targets.iter().map(String::as_str).collect();
        let joined = targets.join(", ");
        capabilities_lines.push(match locale {
            UiLocale::ZhHans => format!("可按需打开独立的辅助窗口（{joined}）"),
            UiLocale::En => format!("Open auxiliary tool window(s) on demand ({joined})"),
        });
    }
    if permissions.contains(&Capability::ReadChapters) {
        capabilities_lines.push(
            locale
                .pick(
                    "读取当前媒体的章节标记以绘制非交互式装饰刻度",
                    "Read current media chapter markers to draw non-interactive decorative marks",
                )
                .to_owned(),
        );
    }
    if capabilities_lines.is_empty() {
        capabilities_lines.push(
            locale
                .pick(
                    "仅呈现声明式静态界面元素",
                    "Render declarative layout elements only",
                )
                .to_owned(),
        );
    }

    let mut boundary_guarantees = Vec::new();
    if !has_wasm_code {
        boundary_guarantees.push(
            locale
                .pick(
                    "工作台自身不执行插件代码（零 Wasm）。独立工具经你选用后使用其各自已获授权的能力。",
                    "The workbench itself runs no Wasm. Tools you choose run with their own permissions.",
                )
                .to_owned(),
        );
    }
    if !permissions.contains(&Capability::MediaSource)
        && !permissions.contains(&Capability::Annotations)
    {
        boundary_guarantees.push(
            locale
                .pick("无本地文件读取权限", "Zero local file read access")
                .to_owned(),
        );
    }
    if !permissions.contains(&Capability::NetHttp)
        && !permissions.contains(&Capability::NetWs)
        && !permissions.contains(&Capability::NetTcp)
    {
        boundary_guarantees.push(
            locale
                .pick("无网络访问权限", "Zero network access")
                .to_owned(),
        );
    }
    if !permissions.contains(&Capability::ControlPlayback) {
        boundary_guarantees.push(
            locale
                .pick("无后台自动控制权限", "Zero background playback control")
                .to_owned(),
        );
    }
    boundary_guarantees.push(
        locale
            .pick(
                "仅作用于当前窗口，随时可退出并恢复原窗口尺寸与默认界面",
                "Applies to this window only; exit anytime to restore normal window size and default UI",
            )
            .to_owned(),
    );

    let summary = if !has_wasm_code && permissions.is_empty() {
        match locale {
            UiLocale::ZhHans => format!(
                "{plugin_name} 为纯声明式工作台（零权限）：仅用于展示当前播放信息与直接点击控制，无文件读取、无网络访问、无后台控制。"
            ),
            UiLocale::En => format!(
                "{plugin_name} is a declarative-only workbench (zero permissions): display-only readouts plus direct user play/pause/seek controls; zero file read, zero network access, and zero background control."
            ),
        }
    } else {
        match locale {
            UiLocale::ZhHans => {
                format!("{plugin_name} 将仅在当前窗口接管界面布局，不修改你的全局设置或其他窗口。")
            }
            UiLocale::En => format!(
                "{plugin_name} will replace the UI layout in this window only without modifying global settings or sibling windows."
            ),
        }
    };

    Some(WorkbenchConsentPrompt {
        plugin_id: manifest.id.clone(),
        plugin_name,
        installation_id: installed.installation_id.clone(),
        content_digest: installed.digest,
        has_wasm_code,
        permissions,
        derived_scope: scope,
        title,
        summary,
        capabilities_lines,
        boundary_guarantees,
    })
}

/// Pure navigation entry for declarative `ViewNode::Pages` (zero replayed side effects).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkbenchPageEntry {
    pub page_id: String,
    pub visit_id: Option<u64>,
    pub selected_entry: Option<CatalogEntryKey>,
    /// Originating row. A page may host several fixed sources without binding
    /// its own detail context to any one of them.
    pub focus: Option<(u64, CatalogEntryKey)>,
}

/// Page stack for multi-page declarative workbenches (e.g. Deep Cinema `home -> catalog -> detail -> player`).
/// Back/Forward stacks are bounded consistently at [`MAX_NAVIGATION_HISTORY_DEPTH`] (`64`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WorkbenchPageState {
    pub available_pages: Vec<String>,
    history: NavigationHistory<WorkbenchPageEntry>,
}

impl WorkbenchPageState {
    /// Each mounted Pages container owns exactly its direct children.
    pub fn from_pages(start: &str, children: &[ViewNode]) -> Self {
        Self {
            available_pages: children
                .iter()
                .filter_map(|child| child.id().map(str::to_owned))
                .collect(),
            history: NavigationHistory::with_initial(
                WorkbenchPageEntry {
                    page_id: start.to_owned(),
                    visit_id: None,
                    selected_entry: None,
                    focus: None,
                },
                MAX_NAVIGATION_HISTORY_DEPTH,
            ),
        }
    }

    pub fn current(&self) -> Option<&WorkbenchPageEntry> {
        self.history.current()
    }

    pub fn back_stack(&self) -> &[WorkbenchPageEntry] {
        self.history.back_stack()
    }

    pub fn forward_stack(&self) -> &[WorkbenchPageEntry] {
        self.history.forward_stack()
    }

    pub fn current_page_id(&self) -> Option<&str> {
        self.history.current().map(|e| e.page_id.as_str())
    }

    pub fn can_go_back(&self) -> bool {
        self.history.can_go_back()
    }

    pub fn can_go_forward(&self) -> bool {
        self.history.can_go_forward()
    }

    /// Navigates to `page_id` if declared in `available_pages`.
    pub fn navigate_to(
        &mut self,
        page_id: &str,
        visit_id: Option<u64>,
        selected_entry: Option<CatalogEntryKey>,
    ) -> bool {
        if !self.available_pages.iter().any(|p| p == page_id) {
            return false;
        }
        self.history.push(WorkbenchPageEntry {
            page_id: page_id.to_owned(),
            visit_id,
            selected_entry,
            focus: None,
        });
        true
    }

    pub(crate) fn remember_row(&mut self, visit: u64, key: CatalogEntryKey) {
        if let Some(entry) = self.history.current_mut() {
            entry.focus = Some((visit, key));
        }
    }

    pub(crate) fn replace_visit(&mut self, id: u64, selection: Option<CatalogEntryKey>) {
        if let Some(mut entry) = self.current().cloned() {
            entry.visit_id = Some(id);
            entry.selected_entry = selection;
            entry.focus = None;
            self.history.replace(entry);
        }
    }

    /// Pops the previous page snapshot without replaying any side-effect actions.
    pub fn navigate_back(&mut self) -> Option<WorkbenchPageEntry> {
        self.history.go_back()
    }

    /// Restores the next page snapshot without replaying any side-effect actions.
    pub fn navigate_forward(&mut self) -> Option<WorkbenchPageEntry> {
        self.history.go_forward()
    }
}

/// One history per structural container, local to a workbench or slot mount.
/// Page ids are local names. The path includes the parent page, so switching
/// a sibling never rekeys a history and hidden branches cannot receive input.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WorkbenchPages {
    histories: BTreeMap<String, WorkbenchPageState>,
    viewports: Vec<String>,
    // Validation allows one content panel, and only in the main layout.
    content_panel: Option<String>,
}

impl WorkbenchPages {
    pub fn from_view(root: &ViewNode) -> Self {
        let mut pages = Self::default();
        pages.collect(root, String::new());
        pages
    }

    pub fn child_path(parent: &str, index: usize) -> String {
        format!("{parent}/{index}")
    }
    pub fn page_path(parent: &str, id: &str) -> String {
        format!("{parent}/page:{id}")
    }

    fn collect(&mut self, node: &ViewNode, path: String) {
        match node {
            ViewNode::Viewport { .. } => self.viewports.push(path),
            ViewNode::ContentPanel { .. } => self.content_panel = Some(path),
            ViewNode::Pages {
                start, children, ..
            } => {
                self.histories.insert(
                    path.clone(),
                    WorkbenchPageState::from_pages(start, children),
                );
                for child in children {
                    if let Some(id) = child.id() {
                        self.collect(child, Self::page_path(&path, id));
                    }
                }
            }
            ViewNode::Canvas { children, .. } | ViewNode::Flow { children, .. } => {
                for (index, child) in children.iter().enumerate() {
                    self.collect(child, Self::child_path(&path, index));
                }
            }
            _ => {}
        }
    }

    pub fn is_empty(&self) -> bool {
        self.histories.is_empty()
    }

    /// Only the viewport's ancestors should leave a cutout for native video.
    /// Match whole path segments so siblings such as /1 and /10 stay separate.
    pub fn viewport_visible_in(&self, subtree: &str) -> bool {
        self.viewports.iter().any(|path| {
            path.strip_prefix(subtree)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
                && self.is_visible(path)
        })
    }

    pub fn content_panel_visible(&self) -> bool {
        self.content_panel
            .as_deref()
            .is_some_and(|path| self.is_visible(path))
    }

    pub fn hidden_viewport(&self) -> Option<&str> {
        let [path] = self.viewports.as_slice() else {
            return None;
        };
        (!self.is_visible(path)).then_some(path)
    }

    pub fn reveal_viewport(&mut self) {
        let Some(path) = self.hidden_viewport().map(str::to_owned) else {
            return;
        };
        // Activate ancestors before their children, without replaying actions.
        let mut parent = path.as_str();
        let mut route = Vec::new();
        while let Some((p, id)) = parent.rsplit_once("/page:") {
            route.push((p, id.split('/').next().unwrap()));
            parent = p;
        }
        for (p, id) in route.into_iter().rev() {
            if let Some(state) = self.get_mut(p)
                && state.current_page_id() != Some(id)
            {
                state.navigate_to(id, None, None);
            }
        }
    }

    pub fn get(&self, path: &str) -> Option<&WorkbenchPageState> {
        self.histories.get(path)
    }

    pub fn is_visible(&self, mut path: &str) -> bool {
        while let Some((parent, branch)) = path.rsplit_once("/page:") {
            if self
                .get(parent)
                .and_then(WorkbenchPageState::current_page_id)
                != branch.split('/').next()
            {
                return false;
            }
            path = parent;
        }
        true
    }

    pub fn get_mut(&mut self, path: &str) -> Option<&mut WorkbenchPageState> {
        self.is_visible(path)
            .then(|| self.histories.get_mut(path))
            .flatten()
    }

    pub fn navigate_to(
        &mut self,
        path: &str,
        dest: &str,
        visit: Option<u64>,
        selection: Option<CatalogEntryKey>,
    ) -> bool {
        let Some(scope) = self.destination(path, dest) else {
            return false;
        };
        self.histories
            .get_mut(scope)
            .is_some_and(|state| state.navigate_to(dest, visit, selection))
    }

    pub(crate) fn destination<'a>(&self, mut path: &'a str, dest: &str) -> Option<&'a str> {
        if !self.is_visible(path) {
            return None;
        }
        loop {
            let state = self.histories.get(path)?;
            if state.available_pages.iter().any(|p| p == dest) {
                return Some(path);
            }
            path = path.rsplit_once("/page:")?.0;
        }
    }

    // Hidden parents and sibling containers retain their own back and forward
    // stacks. Only these real histories own catalog visits.
    pub(crate) fn entries(&self) -> impl Iterator<Item = (&str, &WorkbenchPageEntry)> {
        self.histories.iter().flat_map(|(path, state)| {
            state
                .current()
                .into_iter()
                .chain(state.back_stack())
                .chain(state.forward_stack())
                .map(move |entry| (path.as_str(), entry))
        })
    }

    pub(crate) fn current_entries(&self) -> impl Iterator<Item = (&str, &WorkbenchPageEntry)> {
        self.histories
            .iter()
            .filter_map(|(path, state)| Some((path.as_str(), state.current()?)))
    }

    pub(crate) fn retain_visits(&mut self, keep: impl Fn(u64) -> bool) {
        for state in self.histories.values_mut() {
            let Some(current) = state.current() else {
                continue;
            };
            let fallback = current
                .visit_id
                .filter(|id| !keep(*id))
                .map(|_| current.page_id.clone());
            state
                .history
                .retain(|entry| entry.visit_id.is_none_or(&keep));
            if let Some(page_id) = fallback
                && state.navigate_back().is_none()
                && state.navigate_forward().is_none()
            {
                state.navigate_to(&page_id, None, None);
            }
        }
    }

    /// Single-page diagnostics cannot choose between concurrently visible containers.
    pub fn single_visible_page(&self) -> Option<&str> {
        let mut visible = self
            .histories
            .iter()
            .filter(|(path, _)| self.is_visible(path));
        let first = visible.next()?.1;
        visible
            .next()
            .is_none()
            .then(|| first.current_page_id())
            .flatten()
    }
}

/// Geometry-specific state for an active range pointer drag (`Arc` vs linear `Bar`).
#[derive(Clone, Debug, PartialEq)]
pub enum RangeGeometry {
    Arc {
        arc: ArcSpec,
        hit_width: f32,
        locked_edge: Option<ArcEdge>,
    },
    Bar,
}

/// A bar either represents elapsed seconds or the host's current volume scale.
/// Volume is piecewise on the dock, so only the UI converts its pointer ratio.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum RangeScale {
    Seek(f64),
    Volume(f64),
}

impl RangeScale {
    pub fn maximum(self) -> f64 {
        match self {
            Self::Seek(max) | Self::Volume(max) => max,
        }
    }

    fn valid(&self) -> bool {
        self.maximum().is_finite() && self.maximum() > 0.0
    }
}

/// Active pointer drag state on a declarative `ViewNode::Range` (`RangeShape::Arc` or `RangeShape::Bar`).
#[derive(Clone, Debug, PartialEq)]
pub struct RangeDragState {
    pub target_id: String,
    pub media_generation: Id,
    pub geometry: RangeGeometry,
    pub scale: RangeScale,
    pub preview_ratio: f64,
}

impl RangeDragState {
    pub const fn is_arc(&self) -> bool {
        matches!(self.geometry, RangeGeometry::Arc { .. })
    }

    pub const fn is_bar(&self) -> bool {
        matches!(self.geometry, RangeGeometry::Bar)
    }

    pub const fn arc(&self) -> Option<ArcSpec> {
        match self.geometry {
            RangeGeometry::Arc { arc, .. } => Some(arc),
            RangeGeometry::Bar => None,
        }
    }

    pub const fn locked_edge(&self) -> Option<ArcEdge> {
        match self.geometry {
            RangeGeometry::Arc { locked_edge, .. } => locked_edge,
            RangeGeometry::Bar => None,
        }
    }
}

/// Post-release seek confirmation lock preventing stale playback ticks from
/// snapping the range thumb backward before the seek lands or times out.
#[derive(Clone, Debug, PartialEq)]
pub struct DialPendingConfirm {
    pub target_id: String,
    pub media_generation: Id,
    pub target_secs: f64,
    pub target_ratio: f64,
    pub submitted_at: Instant,
}

/// Structured reason an active range drag was cancelled without emitting a seek.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DialCancelReason {
    EscapeKey,
    MediaChanged,
    FocusLost,
    ModalOpened,
    LayoutDiscontinuity,
    TargetReplaced,
    NotSeekable,
    SeekError,
}

/// Result of releasing a pointer drag on [`WorkbenchRangeState`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum DialReleaseOutcome {
    /// No drag was active.
    Idle,
    /// Drag was cancelled or failed re-verification; emit ZERO seeks.
    Cancelled,
    /// Verified release; caller should emit AT MOST ONE `Command::SeekAbsolute(target_secs)`.
    SeekAbsolute(f64),
    /// The host converts this position through its native volume curve.
    SetVolumeRatio(f64),
}

/// Steps are relative. Absolute input uses seconds for seeks or percentage points for volume.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum DialAdjustment {
    By(f64),
    To(f64),
}

impl DialAdjustment {
    /// Absolute values outside the exposed range are stale or invalid.
    pub fn value(self, current: f64, maximum: f64) -> Option<f64> {
        if !maximum.is_finite() || maximum <= 0.0 {
            return None;
        }
        match self {
            Self::By(delta) if delta.is_finite() && delta != 0.0 && current.is_finite() => {
                Some((current + delta).clamp(0.0, maximum))
            }
            Self::To(value) if (0.0..=maximum).contains(&value) => Some(value),
            _ => None,
        }
    }
}

/// Result of a keyboard or accessibility adjustment on [`WorkbenchRangeState`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum DialStepOutcome {
    /// Target is not seekable or step parameters are invalid; emit ZERO seeks.
    Noop,
    /// Current position is already clamped at `[0, duration]`; emit ZERO seeks.
    AtBoundary,
    /// Caller should emit ONE `Command::SeekAbsolute(target_secs)`.
    SeekAbsolute(f64),
}

/// Arc and bar controls share a single pointer capture. Only a seek can
/// override the displayed playback position or create a pending confirmation.
/// A volume drag preserves any earlier seek awaiting confirmation.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct WorkbenchRangeState {
    dragging: Option<RangeDragState>,
    pending_confirm: Option<DialPendingConfirm>,
}

impl WorkbenchRangeState {
    pub fn is_dragging(&self) -> bool {
        self.dragging.is_some()
    }

    pub fn is_dragging_arc(&self) -> bool {
        self.dragging.as_ref().is_some_and(RangeDragState::is_arc)
    }

    pub fn is_dragging_bar(&self) -> bool {
        self.dragging.as_ref().is_some_and(RangeDragState::is_bar)
    }

    pub fn is_dragging_target(&self, target_id: &str) -> bool {
        self.dragging
            .as_ref()
            .is_some_and(|drag| drag.target_id == target_id)
    }

    pub fn dragging(&self) -> Option<&RangeDragState> {
        self.dragging.as_ref()
    }

    pub fn pending_confirm(&self) -> Option<&DialPendingConfirm> {
        self.pending_confirm.as_ref()
    }

    /// Starts an Arc dial preview drag if `point` hits the active arc stroke band and the media
    /// is seekable. Cancels any prior drag or pending confirmation. Emits ZERO seeks.
    #[allow(clippy::too_many_arguments)]
    pub fn press_arc(
        &mut self,
        target_id: &str,
        arc: ArcSpec,
        hit_width: f32,
        point: [f32; 2],
        current_secs: f64,
        duration_secs: f64,
        seekable: bool,
        media_generation: Id,
    ) -> bool {
        if !seekable
            || !duration_secs.is_finite()
            || duration_secs <= 0.0
            || !arc.hit_test(point, hit_width)
        {
            return false;
        }
        let initial_ratio = if current_secs.is_finite() {
            (current_secs / duration_secs).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let sample = arc.sample_drag(point, initial_ratio, None);
        self.pending_confirm = None;
        self.dragging = Some(RangeDragState {
            target_id: target_id.to_owned(),
            media_generation,
            geometry: RangeGeometry::Arc {
                arc,
                hit_width,
                locked_edge: sample.locked_edge,
            },
            scale: RangeScale::Seek(duration_secs),
            preview_ratio: sample.ratio,
        });
        true
    }

    /// `None` disables the control. A valid press only starts a preview.
    pub fn press_bar(
        &mut self,
        target_id: &str,
        ratio: f64,
        scale: Option<RangeScale>,
        media_generation: Id,
    ) -> bool {
        let Some(scale) = scale.filter(RangeScale::valid) else {
            return false;
        };
        if !ratio.is_finite() {
            return false;
        }
        if matches!(scale, RangeScale::Seek(_)) {
            self.pending_confirm = None;
        }
        self.dragging = Some(RangeDragState {
            target_id: target_id.to_owned(),
            media_generation,
            geometry: RangeGeometry::Bar,
            scale,
            preview_ratio: ratio.clamp(0.0, 1.0),
        });
        true
    }

    pub fn volume_preview_ratio(&self, media_generation: Id, maximum: f64) -> Option<f64> {
        self.dragging
            .as_ref()
            .filter(|drag| {
                drag.media_generation == media_generation
                    && drag.scale == RangeScale::Volume(maximum)
            })
            .map(|drag| drag.preview_ratio)
    }

    /// Updates preview position during Arc pointer movement with gap endpoint locking and
    /// center dead-zone protection. Emits ZERO seeks.
    pub fn move_arc_pointer(&mut self, point: [f32; 2]) -> Option<f64> {
        let drag = self.dragging.as_mut()?;
        let RangeGeometry::Arc {
            arc, locked_edge, ..
        } = &mut drag.geometry
        else {
            return None;
        };
        let sample = arc.sample_drag(point, drag.preview_ratio, *locked_edge);
        drag.preview_ratio = sample.ratio;
        *locked_edge = sample.locked_edge;
        Some(drag.preview_ratio * drag.scale.maximum())
    }

    /// Updates preview ratio while dragging linear bar `target_id`. Emits ZERO seeks.
    pub fn update_bar_ratio(&mut self, target_id: &str, ratio: f64) -> Option<f64> {
        if !ratio.is_finite() {
            return None;
        }
        let drag = self.dragging.as_mut()?;
        if !drag.is_bar() || drag.target_id != target_id {
            return None;
        }
        drag.preview_ratio = ratio.clamp(0.0, 1.0);
        Some(drag.preview_ratio)
    }

    /// Releases an active Arc drag, re-verifying `(media_generation, target_id, seekable)`
    /// before emitting AT MOST ONE `SeekAbsolute` and entering `PendingConfirm`.
    pub fn release_arc(
        &mut self,
        current_media_generation: Id,
        current_target_id: &str,
        seekable: bool,
        current_duration_secs: f64,
        now: Instant,
    ) -> DialReleaseOutcome {
        if !self.is_dragging_arc() {
            return DialReleaseOutcome::Idle;
        }
        self.finish_release(
            current_media_generation,
            current_target_id,
            None,
            seekable.then_some(RangeScale::Seek(current_duration_secs)),
            now,
        )
    }

    /// Revalidate media, control, and scale before committing once on pointer release.
    pub fn release_bar(
        &mut self,
        current_media_generation: Id,
        current_target_id: &str,
        release_ratio: Option<f64>,
        current_scale: Option<RangeScale>,
        now: Instant,
    ) -> DialReleaseOutcome {
        if !self.is_dragging_bar() {
            return DialReleaseOutcome::Idle;
        }
        self.finish_release(
            current_media_generation,
            current_target_id,
            release_ratio,
            current_scale,
            now,
        )
    }

    fn finish_release(
        &mut self,
        current_media_generation: Id,
        current_target_id: &str,
        release_ratio: Option<f64>,
        current_scale: Option<RangeScale>,
        now: Instant,
    ) -> DialReleaseOutcome {
        let Some(drag) = self.dragging.take() else {
            return DialReleaseOutcome::Idle;
        };
        let Some(scale) = current_scale.filter(RangeScale::valid) else {
            return DialReleaseOutcome::Cancelled;
        };
        let ratio = release_ratio.unwrap_or(drag.preview_ratio);
        if drag.media_generation != current_media_generation
            || drag.target_id != current_target_id
            || !ratio.is_finite()
        {
            return DialReleaseOutcome::Cancelled;
        }
        let ratio = ratio.clamp(0.0, 1.0);
        let current_duration_secs = match (drag.scale, scale) {
            (RangeScale::Seek(_), RangeScale::Seek(duration)) => duration,
            // A change in boost settings would reinterpret the pointer position.
            (RangeScale::Volume(before), RangeScale::Volume(after)) if before == after => {
                return DialReleaseOutcome::SetVolumeRatio(ratio);
            }
            _ => return DialReleaseOutcome::Cancelled,
        };
        let target_secs = (ratio * current_duration_secs).clamp(0.0, current_duration_secs);
        let target_ratio = (target_secs / current_duration_secs).clamp(0.0, 1.0);
        self.pending_confirm = Some(DialPendingConfirm {
            target_id: drag.target_id,
            media_generation: current_media_generation,
            target_secs,
            target_ratio,
            submitted_at: now,
        });
        DialReleaseOutcome::SeekAbsolute(target_secs)
    }

    /// Cancels any active Arc or Bar drag (and clears pending confirm on media/target/error
    /// invalidation). Emits ZERO seeks.
    pub fn cancel(&mut self, reason: DialCancelReason) -> bool {
        let had_drag = self.dragging.take().is_some();
        let clear_pending = matches!(
            reason,
            DialCancelReason::MediaChanged
                | DialCancelReason::TargetReplaced
                | DialCancelReason::NotSeekable
                | DialCancelReason::SeekError
        );
        let had_pending = if clear_pending {
            self.pending_confirm.take().is_some()
        } else {
            false
        };
        had_drag || had_pending
    }

    /// A volume gesture and an earlier seek may belong to different mounts.
    pub fn cancel_targets(&mut self, removed: impl Fn(&str) -> bool) -> bool {
        let drag = self.dragging.take_if(|d| removed(&d.target_id));
        let pending = self.pending_confirm.take_if(|p| removed(&p.target_id));
        drag.is_some() || pending.is_some()
    }

    /// Apply a keyboard or accessibility action against the last confirmed or pending position.
    /// Clamps to `[0.0, duration_secs]` and emits ZERO seeks when already at a boundary.
    #[allow(clippy::too_many_arguments)]
    pub fn adjust_range(
        &mut self,
        target_id: &str,
        adjustment: DialAdjustment,
        current_secs: f64,
        duration_secs: f64,
        seekable: bool,
        media_generation: Id,
        now: Instant,
    ) -> DialStepOutcome {
        if !seekable
            || !duration_secs.is_finite()
            || duration_secs <= 0.0
            || self.dragging.is_some()
        {
            return DialStepOutcome::Noop;
        }
        let base_secs = match &self.pending_confirm {
            Some(pending)
                if pending.target_id == target_id
                    && pending.media_generation == media_generation
                    && now.saturating_duration_since(pending.submitted_at)
                        < DIAL_CONFIRM_TIMEOUT =>
            {
                pending.target_secs.clamp(0.0, duration_secs)
            }
            _ => {
                if current_secs.is_finite() {
                    current_secs.clamp(0.0, duration_secs)
                } else {
                    0.0
                }
            }
        };
        let Some(target_secs) = adjustment.value(base_secs, duration_secs) else {
            return DialStepOutcome::Noop;
        };
        if (target_secs - base_secs).abs() <= 1e-6 {
            return DialStepOutcome::AtBoundary;
        }
        let target_ratio = (target_secs / duration_secs).clamp(0.0, 1.0);
        self.pending_confirm = Some(DialPendingConfirm {
            target_id: target_id.to_owned(),
            media_generation,
            target_secs,
            target_ratio,
            submitted_at: now,
        });
        DialStepOutcome::SeekAbsolute(target_secs)
    }

    /// Returns `(override_secs, override_ratio)` when an active Arc/Bar drag or unexpired
    /// `PendingConfirm` matches `media_generation`.
    pub fn effective_seek_override(
        &self,
        media_generation: Id,
        now: Instant,
    ) -> Option<(f64, f64)> {
        if let Some(drag) = &self.dragging
            && drag.media_generation == media_generation
            && let RangeScale::Seek(duration) = drag.scale
        {
            let ratio = drag.preview_ratio.clamp(0.0, 1.0);
            let secs = ratio * duration;
            return Some((secs, ratio));
        }
        if let Some(pending) = &self.pending_confirm
            && pending.media_generation == media_generation
            && now.saturating_duration_since(pending.submitted_at) < DIAL_CONFIRM_TIMEOUT
        {
            return Some((pending.target_secs, pending.target_ratio));
        }
        None
    }

    /// Returns `(displayed_secs, displayed_ratio)` honoring live drag preview and
    /// `PendingConfirm` anti-snapback protection for matching `media_generation`.
    pub fn displayed_position(
        &self,
        playback_secs: f64,
        duration_secs: f64,
        media_generation: Id,
        now: Instant,
    ) -> (f64, f64) {
        if let Some(override_pos) = self.effective_seek_override(media_generation, now) {
            return override_pos;
        }
        if duration_secs.is_finite() && duration_secs > 0.0 && playback_secs.is_finite() {
            let clamped = playback_secs.clamp(0.0, duration_secs);
            (clamped, (clamped / duration_secs).clamp(0.0, 1.0))
        } else {
            (0.0, 0.0)
        }
    }

    /// Reconciles `PendingConfirm` against an observed playback position tick, releasing
    /// the lock once the seek lands within tolerance, times out, or media changes.
    pub fn on_playback_tick(&mut self, playback_secs: f64, media_generation: Id, now: Instant) {
        let should_clear = self.pending_confirm.as_ref().is_some_and(|pending| {
            pending.media_generation != media_generation
                || now.saturating_duration_since(pending.submitted_at) >= DIAL_CONFIRM_TIMEOUT
                || (playback_secs.is_finite()
                    && (playback_secs - pending.target_secs).abs() <= DIAL_CONFIRM_TOLERANCE_SECS)
        });
        if should_clear {
            self.pending_confirm = None;
        }
    }

    /// Releases `PendingConfirm` immediately when a seek fails so the thumb returns to
    /// the real playback position.
    pub fn on_seek_error(&mut self) {
        self.pending_confirm = None;
    }
}

/// Intended action meaning captured when a declarative workbench button is pressed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ButtonMeaning {
    pub node_id: String,
    pub action: ViewAction,
    pub target: Option<String>,
    pub entry: Option<CatalogEntryTarget>,
    /// Semantic polarity or revision at press time. A change cancels release.
    pub semantic_token: String,
}

/// Outcome of releasing a pointer on [`WorkbenchButtonState`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ButtonReleaseOutcome {
    Idle,
    Execute(ButtonMeaning),
    CancelledMeaningChanged,
    CancelledPointerOutside,
}

/// Headless button press-release state machine preventing accidental execution when
/// a button's semantic meaning changes between press and release (06§5).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WorkbenchButtonState {
    pressed: Option<ButtonMeaning>,
}

impl WorkbenchButtonState {
    pub fn press(&mut self, meaning: ButtonMeaning) {
        self.pressed = Some(meaning);
    }

    pub fn pressed(&self) -> Option<&ButtonMeaning> {
        self.pressed.as_ref()
    }

    pub fn release(
        &mut self,
        current_meaning: &ButtonMeaning,
        pointer_inside: bool,
    ) -> ButtonReleaseOutcome {
        let Some(pressed) = self.pressed.take() else {
            return ButtonReleaseOutcome::Idle;
        };
        if !pointer_inside {
            return ButtonReleaseOutcome::CancelledPointerOutside;
        }
        if &pressed != current_meaning {
            return ButtonReleaseOutcome::CancelledMeaningChanged;
        }
        ButtonReleaseOutcome::Execute(pressed)
    }

    pub fn cancel(&mut self) -> bool {
        self.pressed.take().is_some()
    }
}

/// Decision returned by [`ActiveCustomWorkbench::open_auxiliary_window`].
#[derive(Clone, Debug, PartialEq)]
pub enum AuxiliaryAction {
    OpenNew {
        target_id: String,
        view: Box<WorkbenchViewDoc>,
        initial_size: Option<(u32, u32)>,
    },
    FocusExisting {
        target_id: String,
    },
    BudgetExceeded {
        max_open: usize,
    },
    UnknownTarget,
    NoActiveWorkbench,
}

/// Outcome of entering a custom workbench in one host window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WorkbenchEnterOutcome {
    Entered {
        workbench_instance_id: Id,
        initial_size: Option<(u32, u32)>,
        frame_override: Option<WindowFrame>,
        closed_auxiliary: Vec<String>,
    },
    ConsentRequired(Box<WorkbenchConsentPrompt>),
}

/// Reason a window exited its active custom workbench back to the default host UI.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WorkbenchExitReason {
    UserExit,
    PluginDisabled,
    PluginUninstalled,
    ParentWindowClosing,
    FatalFault(String),
    ResetAppearance,
}

/// Restoration delta returned when exiting a custom workbench.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkbenchExitOutcome {
    pub exited_plugin_id: String,
    pub closed_workbench_instance_id: Id,
    pub closed_auxiliary: Vec<String>,
    pub restore_normal_size: Option<(u32, u32)>,
    pub fault_notice: Option<String>,
}

/// Strictly window-local state for an active declarative custom workbench.
#[derive(Clone, Debug)]
pub struct ActiveCustomWorkbench {
    pub plugin_id: String,
    pub installation_id: String,
    pub content_digest: [u8; 32],
    pub workbench_instance_id: Id,
    pub spec: WorkbenchSpec,
    pub bundle: Arc<ValidatedWorkbenchBundle>,
    pub pre_enter_normal_size: Option<(u32, u32)>,
    pub initial_size_applied: bool,
    pub frame_override: Option<WindowFrame>,
    pub active_locale: String,
    pub pages: WorkbenchPages,
    pub auxiliary_open: BTreeSet<String>,
    pub range: WorkbenchRangeState,
    pub button: WorkbenchButtonState,
}

impl ActiveCustomWorkbench {
    /// Returns `true` while either a linear bar drag or an arc dial drag is in progress.
    pub fn has_active_drag(&self) -> bool {
        self.range.is_dragging()
    }

    /// Cancels any active range drag (plus invalidation-scoped pending confirmation)
    /// and pressed button with ZERO seeks.
    pub fn cancel_interactions(&mut self, reason: DialCancelReason) -> bool {
        let mut changed = self.range.cancel(reason);
        changed |= self.button.cancel();
        changed
    }

    /// Returns `(override_secs, override_ratio)` when a range drag or unexpired
    /// `PendingConfirm` overrides the live playback position for `media_generation`.
    pub fn effective_seek_override(
        &self,
        media_generation: Id,
        now: Instant,
    ) -> Option<(f64, f64)> {
        self.range.effective_seek_override(media_generation, now)
    }

    /// Returns `(displayed_secs, displayed_ratio)` unifying range drag preview,
    /// `PendingConfirm`, and live playback fallback.
    pub fn displayed_position(
        &self,
        playback_secs: f64,
        duration_secs: f64,
        media_generation: Id,
        now: Instant,
    ) -> (f64, f64) {
        self.range
            .displayed_position(playback_secs, duration_secs, media_generation, now)
    }
    /// Validates `target_id` against `self.spec.auxiliary`, enforcing at most 1 open
    /// instance per `(window, target_id)` and the per-window auxiliary window cap.
    pub fn open_auxiliary_window(&mut self, target_id: &str) -> AuxiliaryAction {
        let Some(aux_spec) = self.spec.auxiliary.iter().find(|a| a.id == target_id) else {
            return AuxiliaryAction::UnknownTarget;
        };
        let Some(view) = self.bundle.auxiliary_views.get(target_id).cloned() else {
            return AuxiliaryAction::UnknownTarget;
        };
        if self.auxiliary_open.contains(target_id) {
            return AuxiliaryAction::FocusExisting {
                target_id: target_id.to_owned(),
            };
        }
        if self.auxiliary_open.len() >= MAX_AUXILIARY_WINDOWS_PER_WORKBENCH {
            return AuxiliaryAction::BudgetExceeded {
                max_open: MAX_AUXILIARY_WINDOWS_PER_WORKBENCH,
            };
        }
        self.auxiliary_open.insert(target_id.to_owned());
        AuxiliaryAction::OpenNew {
            target_id: target_id.to_owned(),
            view: Box::new(view),
            initial_size: aux_spec.initial_size.map(|[w, h]| (w, h)),
        }
    }

    pub fn close_auxiliary_window(&mut self, target_id: &str) -> bool {
        self.auxiliary_open.remove(target_id)
    }

    pub fn open_auxiliary_targets(&self) -> Vec<String> {
        self.auxiliary_open.iter().cloned().collect()
    }

    /// Maps `WorkbenchWindowSpec.frame` to host [`WindowFrame`].
    pub const fn map_window_frame(frame: PresetWindowFrame) -> WindowFrame {
        super::presets::map_window_frame(frame)
    }
}

/// Formats a [`TextSpec`] using the locale already resolved for this bundle by
/// [`ValidatedWorkbenchBundle::resolve_locale_tag`] and whole-message fallback.
pub fn resolve_workbench_text(
    bundle: &ValidatedWorkbenchBundle,
    active_locale: &str,
    text_spec: &TextSpec,
    binding_value: Option<String>,
) -> String {
    if let Some(key) = text_spec.message_key.as_deref()
        && let Some(default_tag) = bundle.default_locale.as_deref()
        && let Some(default_catalog) = bundle.locales.get(default_tag)
    {
        let active_catalog = bundle.locales.get(active_locale).unwrap_or(default_catalog);
        let mut params = BTreeMap::new();
        // Locale placeholders are not a second way to request undeclared bindings.
        if let (Some(binding), Some(value)) = (text_spec.bind, &binding_value) {
            params.insert(binding.as_str().to_owned(), value.clone());
            params.insert("value".to_owned(), value.clone());
        }
        if let Some(formatted) =
            format_message_with_fallback(active_catalog, default_catalog, key, &params)
        {
            return formatted;
        }
    }
    if text_spec.bind.is_some()
        && let Some(value) = binding_value
        && !value.is_empty()
    {
        return value;
    }
    text_spec.value.clone().unwrap_or_default()
}

/// Formats a numeric binding value according to a `ViewNode::Text`'s [`TextFormat`].
pub fn format_workbench_numeric_binding(format: TextFormat, value: f64) -> String {
    if !value.is_finite() {
        return String::new();
    }
    match format {
        TextFormat::Time => format_time(value),
        TextFormat::Percent => format!("{:.0}%", (value * 100.0).clamp(0.0, 100.0)),
        TextFormat::Speed => format!("{value:.2}×"),
        TextFormat::Plain => format!("{value}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use iris_api::i18n::LocaleCatalog;
    use iris_api::v2::NetworkDeclaration;
    use iris_api::{AuxiliaryWindowSpec, WorkbenchWindowSpec};
    use iris_plugin_host::{Installed, PluginStatus, RuntimeState};

    fn amber_arc() -> ArcSpec {
        // 270-degree dial centered at (100, 100), radius 70, bottom 90-degree gap (45°..135°).
        ArcSpec {
            center: [100.0, 100.0],
            radius: 70.0,
            start_deg: 135.0,
            sweep_deg: 270.0,
            width: 12.0,
        }
    }

    fn point_on_circle(arc: ArcSpec, deg: f32, r_scale: f32) -> [f32; 2] {
        let rad = deg.to_radians();
        [
            arc.center[0] + arc.radius * r_scale * rad.cos(),
            arc.center[1] + arc.radius * r_scale * rad.sin(),
        ]
    }

    fn dummy_bundle_with_locales() -> ValidatedWorkbenchBundle {
        let mut locales = BTreeMap::new();
        locales.insert(
            "en".to_owned(),
            LocaleCatalog {
                messages: BTreeMap::from([
                    ("greeting".into(), "Hello {value}".into()),
                    ("only_en".into(), "Fallback English {value}".into()),
                    ("broken_zh".into(), "Safe English {value}".into()),
                ]),
            },
        );
        locales.insert(
            "zh-Hans".to_owned(),
            LocaleCatalog {
                messages: BTreeMap::from([
                    ("greeting".into(), "你好 {value}".into()),
                    // Malformed placeholder triggers whole-message fallback to default catalog!
                    ("broken_zh".into(), "损坏模板 {unclosed".into()),
                ]),
            },
        );
        let mut derived_scope = DerivedWorkbenchScope::default();
        derived_scope.bindings.insert(ViewBinding::PlaybackPosition);
        derived_scope.bindings.insert(ViewBinding::MediaTitle);
        derived_scope.actions.insert(ViewAction::TogglePlayback);
        derived_scope.actions.insert(ViewAction::SeekAbsolute);
        ValidatedWorkbenchBundle {
            main_view: None,
            auxiliary_views: BTreeMap::new(),
            derived_scope,
            locales,
            default_locale: Some("en".into()),
            icon_svgs: BTreeMap::new(),
            decor_svgs: BTreeMap::new(),
            font_assets: BTreeMap::new(),
            component_scopes: Default::default(),
            component_slot_views: BTreeMap::new(),
        }
    }

    #[test]
    fn amber_dial_zero_permission_consent_prompt_discloses_strict_boundaries() {
        let manifest = Manifest {
            id: "example.amber-dial".into(),
            name: "Amber Dial".into(),
            version: "0.0.1".into(),
            protocol: 2,
            abi: 2,
            api_version: Some("0.0.3".into()),
            author: "Iris".into(),
            description: "Minimal dial".into(),
            entry: None,
            permissions: Vec::new(),
            network: NetworkDeclaration::default(),
            commands: Vec::new(),
            sources: Vec::new(),
            source_provider: None,
            theme: None,
            url_patterns: Vec::new(),
            sensitive_keys: Vec::new(),
            viewport_gestures: Default::default(),
            subscribe_events: Vec::new(),
            settings_command_id: None,
            preset: None,
            workbench: Some(WorkbenchSpec {
                view: "assets/main.json".into(),
                window: Some(WorkbenchWindowSpec {
                    frame: Some(PresetWindowFrame::Frameless),
                    initial_size: Some([360, 220]),
                }),
                icons: BTreeMap::new(),
                fonts: BTreeMap::new(),
                direction: None,
                auxiliary: Vec::new(),
            }),
            locales: None,
            local_files: vec![],
            subtitle_transfer: None,
            dock_panels: vec![],
            component_slots: Vec::new(),
            auto_rules: Vec::new(),
            dependencies: vec![],
            delivery_contracts: vec![],
        };
        let installed: Installed = serde_json::from_value(serde_json::json!({
            "plugin_id": "example.amber-dial",
            "installation_id": "inst-amber-1",
            "digest": vec![7u8; 32],
            "object": "",
            "grants": [],
            "network": { "net_public": false }
        }))
        .expect("valid Installed fixture");
        let info = PluginInfo {
            activation: Default::default(),
            id: "example.amber-dial".into(),
            enabled: true,
            status: PluginStatus::Ready,
            runtime_state: RuntimeState::DeclarativeApplied,
            runtime_auto_paused: false,
            installed: Some(installed),
            manifest: Some(Arc::new(manifest.clone())),
            workbench: None,
            binding: None,
            sources: None,
            source_summaries: BTreeMap::new(),
        };
        let bundle = dummy_bundle_with_locales();

        let prompt_en =
            build_workbench_consent_prompt(&info, &manifest, &bundle, UiLocale::En).unwrap();
        assert!(!prompt_en.has_wasm_code);
        assert!(prompt_en.permissions.is_empty());
        assert!(prompt_en.summary.contains("zero permissions"));
        assert!(prompt_en.summary.contains("zero file read"));
        assert!(prompt_en.summary.contains("zero network"));
        assert!(prompt_en.summary.contains("zero background control"));

        let prompt_zh =
            build_workbench_consent_prompt(&info, &manifest, &bundle, UiLocale::ZhHans).unwrap();
        assert!(prompt_zh.summary.contains("零权限"));
        assert!(prompt_zh.summary.contains("无文件读取"));
        assert!(prompt_zh.summary.contains("无网络"));
        assert!(!prompt_en.capabilities_lines.join(" ").contains("volume"));

        let mut bundle = bundle;
        bundle.derived_scope.bindings = BTreeSet::from([ViewBinding::PlaybackVolume]);
        bundle.derived_scope.actions =
            BTreeSet::from([ViewAction::SetVolume, ViewAction::OpenNext]);
        let prompt =
            build_workbench_consent_prompt(&info, &manifest, &bundle, UiLocale::ZhHans).unwrap();
        let lines = prompt.capabilities_lines.join(" ");
        assert!(lines.contains("仅展示音量"));
        assert!(lines.contains("仅在你操作控件时"));
        assert!(lines.contains("调节音量") && lines.contains("打开下一项"));
        assert!(!lines.contains("打开上一项") && !lines.contains("切换静音"));
    }

    #[test]
    fn arc_dial_hit_test_preview_gap_lock_deadzone_single_seek_and_pending_confirm() {
        let arc = amber_arc();
        let mut range = WorkbenchRangeState::default();
        let now = Instant::now();
        let media_gen = Id(11);

        // 1. Press in bottom gap (90 deg) or far outside stroke or unseekable -> rejected, 0 seeks.
        assert!(!range.press_arc(
            "seek-dial",
            arc,
            24.0,
            point_on_circle(arc, 90.0, 1.0),
            30.0,
            100.0,
            true,
            media_gen,
        ));
        assert!(!range.press_arc(
            "seek-dial",
            arc,
            24.0,
            point_on_circle(arc, 270.0, 2.0),
            30.0,
            100.0,
            true,
            media_gen,
        ));
        assert!(!range.press_arc(
            "seek-dial",
            arc,
            24.0,
            point_on_circle(arc, 270.0, 1.0),
            30.0,
            100.0,
            false,
            media_gen,
        ));
        assert!(!range.is_dragging());

        // 2. Press on active arc at top (270 deg -> 50% -> 50s): starts preview (0 seeks).
        assert!(range.press_arc(
            "seek-dial",
            arc,
            24.0,
            point_on_circle(arc, 270.0, 1.0),
            10.0,
            100.0,
            true,
            media_gen,
        ));
        let (preview_secs, _) = range.displayed_position(10.0, 100.0, media_gen, now);
        assert!((preview_secs - 50.0).abs() < 1.0);
        // Mismatched media generation falls back to live playback instead of leaking stale drag preview.
        assert_eq!(
            range.displayed_position(10.0, 100.0, Id(12), now),
            (10.0, 0.1)
        );

        // 3. Move near center dead-zone -> holds previous preview angle instead of jumping wildly!
        let before_deadzone = range.dragging().unwrap().preview_ratio;
        let _ = range.move_arc_pointer([arc.center[0] + 1.0, arc.center[1] + 1.0]);
        assert!((range.dragging().unwrap().preview_ratio - before_deadzone).abs() < 1e-6);

        // 4. Move toward end edge (35 deg, near 45 deg end) then cross into bottom gap (80 deg) ->
        //    locks cleanly to ArcEdge::End (ratio 1.0) without wrapping to 0.0!
        let _ = range.move_arc_pointer(point_on_circle(arc, 35.0, 1.0));
        let gap_secs = range
            .move_arc_pointer(point_on_circle(arc, 80.0, 1.0))
            .unwrap();
        assert_eq!(range.dragging().unwrap().locked_edge(), Some(ArcEdge::End));
        assert!((gap_secs - 100.0).abs() < 1e-4);

        // 5. Move back onto 75% point (337.5 deg) and release -> emits AT MOST ONE SeekAbsolute!
        let _ = range.move_arc_pointer(point_on_circle(arc, 337.5, 1.0));
        let release = range.release_arc(media_gen, "seek-dial", true, 100.0, now);
        let target = match release {
            DialReleaseOutcome::SeekAbsolute(secs) => secs,
            other => panic!("expected SeekAbsolute, got {other:?}"),
        };
        assert!((target - 75.0).abs() < 1.5);
        assert_eq!(
            range.release_arc(media_gen, "seek-dial", true, 100.0, now),
            DialReleaseOutcome::Idle
        );

        // 6. PendingConfirm protects thumb from snapping back on stale playback ticks at 10s!
        assert!(range.pending_confirm().is_some());
        range.on_playback_tick(10.5, media_gen, now + Duration::from_millis(100));
        assert!(range.pending_confirm().is_some());
        let (shown_secs, _) =
            range.displayed_position(10.5, 100.0, media_gen, now + Duration::from_millis(100));
        assert!((shown_secs - target).abs() < 1e-6);

        // 7. Landing within tolerance releases PendingConfirm.
        range.on_playback_tick(target + 0.2, media_gen, now + Duration::from_millis(250));
        assert!(range.pending_confirm().is_none());

        // 8. Timeout or seek error also releases PendingConfirm cleanly.
        assert!(range.press_arc(
            "seek-dial",
            arc,
            24.0,
            point_on_circle(arc, 270.0, 1.0),
            10.0,
            100.0,
            true,
            media_gen,
        ));
        let _ = range.release_arc(media_gen, "seek-dial", true, 100.0, now);
        assert!(range.pending_confirm().is_some());
        range.on_playback_tick(10.0, media_gen, now + DIAL_CONFIRM_TIMEOUT);
        assert!(range.pending_confirm().is_none());

        assert!(range.press_arc(
            "seek-dial",
            arc,
            24.0,
            point_on_circle(arc, 270.0, 1.0),
            10.0,
            100.0,
            true,
            media_gen,
        ));
        let _ = range.release_arc(media_gen, "seek-dial", true, 100.0, now);
        range.on_seek_error();
        assert!(range.pending_confirm().is_none());
    }

    #[test]
    fn arc_dial_cancel_reasons_and_reverification_emit_zero_seeks() {
        let arc = amber_arc();
        let now = Instant::now();
        let media_gen = Id(5);

        for reason in [
            DialCancelReason::EscapeKey,
            DialCancelReason::MediaChanged,
            DialCancelReason::FocusLost,
            DialCancelReason::ModalOpened,
            DialCancelReason::LayoutDiscontinuity,
            DialCancelReason::TargetReplaced,
        ] {
            let mut range = WorkbenchRangeState::default();
            assert!(range.press_arc(
                "seek-dial",
                arc,
                24.0,
                point_on_circle(arc, 270.0, 1.0),
                10.0,
                100.0,
                true,
                media_gen,
            ));
            assert!(range.cancel(reason));
            assert_eq!(
                range.release_arc(media_gen, "seek-dial", true, 100.0, now),
                DialReleaseOutcome::Idle
            );
        }

        // Release re-verification rejects media generation change, target swap, or non-seekable state.
        let mut range = WorkbenchRangeState::default();
        assert!(range.press_arc(
            "seek-dial",
            arc,
            24.0,
            point_on_circle(arc, 270.0, 1.0),
            10.0,
            100.0,
            true,
            media_gen,
        ));
        assert_eq!(
            range.release_arc(Id(6), "seek-dial", true, 100.0, now),
            DialReleaseOutcome::Cancelled
        );

        assert!(range.press_arc(
            "seek-dial",
            arc,
            24.0,
            point_on_circle(arc, 270.0, 1.0),
            10.0,
            100.0,
            true,
            media_gen,
        ));
        assert_eq!(
            range.release_arc(media_gen, "other-dial", true, 100.0, now),
            DialReleaseOutcome::Cancelled
        );

        assert!(range.press_arc(
            "seek-dial",
            arc,
            24.0,
            point_on_circle(arc, 270.0, 1.0),
            10.0,
            100.0,
            true,
            media_gen,
        ));
        assert_eq!(
            range.release_arc(media_gen, "seek-dial", false, 100.0, now),
            DialReleaseOutcome::Cancelled
        );
    }

    #[test]
    fn absolute_accessibility_adjustment_rejects_invalid_values_and_coalesces_repeat() {
        let mut range = WorkbenchRangeState::default();
        let now = Instant::now();
        let mut adjust =
            |value| range.adjust_range("position", value, 10.0, 100.0, true, Id(9), now);
        for invalid in [f64::NAN, f64::INFINITY, -1.0, 101.0] {
            assert_eq!(adjust(DialAdjustment::To(invalid)), DialStepOutcome::Noop);
        }
        assert_eq!(
            adjust(DialAdjustment::To(71.5)),
            DialStepOutcome::SeekAbsolute(71.5)
        );
        assert_eq!(
            adjust(DialAdjustment::To(71.5)),
            DialStepOutcome::AtBoundary
        );
        assert_eq!(
            adjust(DialAdjustment::By(-5.0)),
            DialStepOutcome::SeekAbsolute(66.5)
        );
    }

    #[test]
    fn arc_dial_discrete_step_clamps_and_emits_zero_seeks_at_boundaries() {
        let mut range = WorkbenchRangeState::default();
        let now = Instant::now();
        let media_gen = Id(9);

        // Already at 0.0 stepping backward -> AtBoundary (0 seeks!).
        assert_eq!(
            range.adjust_range(
                "seek-dial",
                DialAdjustment::By(-5.0),
                0.0,
                100.0,
                true,
                media_gen,
                now
            ),
            DialStepOutcome::AtBoundary
        );
        // Already at duration stepping forward -> AtBoundary (0 seeks!).
        assert_eq!(
            range.adjust_range(
                "seek-dial",
                DialAdjustment::By(5.0),
                100.0,
                100.0,
                true,
                media_gen,
                now
            ),
            DialStepOutcome::AtBoundary
        );
        // Stepping forward clamps cleanly at duration.
        assert_eq!(
            range.adjust_range(
                "seek-dial",
                DialAdjustment::By(15.0),
                92.0,
                100.0,
                true,
                media_gen,
                now
            ),
            DialStepOutcome::SeekAbsolute(100.0)
        );
        // Subsequent forward step at clamped pending boundary -> AtBoundary (0 seeks!).
        assert_eq!(
            range.adjust_range(
                "seek-dial",
                DialAdjustment::By(5.0),
                92.0,
                100.0,
                true,
                media_gen,
                now
            ),
            DialStepOutcome::AtBoundary
        );
    }

    #[test]
    fn workbench_button_cancels_when_meaning_flips_or_pointer_leaves() {
        let mut btn = WorkbenchButtonState::default();
        let play_meaning = ButtonMeaning {
            node_id: "play-btn".into(),
            action: ViewAction::TogglePlayback,
            target: None,
            entry: None,
            semantic_token: "play".into(),
        };
        let pause_meaning = ButtonMeaning {
            semantic_token: "pause".into(),
            ..play_meaning.clone()
        };

        btn.press(play_meaning.clone());
        assert_eq!(
            btn.release(&play_meaning, true),
            ButtonReleaseOutcome::Execute(play_meaning.clone())
        );

        // Meaning flipped between press and release -> CancelledMeaningChanged!
        btn.press(play_meaning.clone());
        assert_eq!(
            btn.release(&pause_meaning, true),
            ButtonReleaseOutcome::CancelledMeaningChanged
        );

        // Pointer released outside bounds -> CancelledPointerOutside!
        btn.press(play_meaning.clone());
        assert_eq!(
            btn.release(&play_meaning, false),
            ButtonReleaseOutcome::CancelledPointerOutside
        );
    }

    #[test]
    fn queue_next_release_requires_the_pressed_occurrence_and_current_revisions() {
        let mut button = WorkbenchButtonState::default();
        let meaning = |visit_id, page_generation, row: &str, revision: &str| ButtonMeaning {
            node_id: "add".into(),
            action: ViewAction::QueueNext,
            target: None,
            entry: Some(CatalogEntryTarget {
                visit_id,
                page_generation,
                key: CatalogEntryKey::new("installation", "album", row),
            }),
            semantic_token: revision.into(),
        };
        let a = meaning(1, 1, "A", "queue:1");
        for changed in [
            meaning(1, 1, "B", "queue:1"),
            meaning(2, 1, "A", "queue:1"),
            meaning(1, 2, "A", "queue:1"),
            meaning(1, 1, "A", "queue:2"),
        ] {
            button.press(a.clone());
            assert_eq!(
                button.release(&changed, true),
                ButtonReleaseOutcome::CancelledMeaningChanged
            );
        }
        button.press(a.clone());
        assert_eq!(
            button.release(&a, true),
            ButtonReleaseOutcome::Execute(a.clone())
        );
        assert_eq!(button.release(&a, true), ButtonReleaseOutcome::Idle);
    }

    #[test]
    fn auxiliary_window_enforces_single_instance_and_per_window_budget() {
        let mut aux_specs = Vec::new();
        let mut aux_views = BTreeMap::new();
        for idx in 0..=MAX_AUXILIARY_WINDOWS_PER_WORKBENCH {
            let id = format!("aux-{idx}");
            aux_specs.push(AuxiliaryWindowSpec {
                id: id.clone(),
                view: format!("assets/{id}.json"),
                initial_size: Some([400, 300]),
            });
            let aux_doc: WorkbenchViewDoc = serde_json::from_value(serde_json::json!({
                "kind": "flow",
                "id": format!("root-{idx}"),
                "direction": "column",
                "children": []
            }))
            .expect("valid WorkbenchViewDoc");
            aux_views.insert(id, aux_doc);
        }
        let mut bundle = dummy_bundle_with_locales();
        bundle.auxiliary_views = aux_views;
        let mut wb = ActiveCustomWorkbench {
            plugin_id: "example.cinema".into(),
            installation_id: "inst-1".into(),
            content_digest: [1u8; 32],
            workbench_instance_id: Id(1),
            spec: WorkbenchSpec {
                view: "assets/main.json".into(),
                window: None,
                icons: BTreeMap::new(),
                fonts: BTreeMap::new(),
                direction: None,
                auxiliary: aux_specs,
            },
            bundle: Arc::new(bundle),
            pre_enter_normal_size: Some((1280, 800)),
            initial_size_applied: false,
            frame_override: None,
            active_locale: "en".into(),
            pages: WorkbenchPages::default(),
            auxiliary_open: BTreeSet::new(),
            range: WorkbenchRangeState::default(),
            button: WorkbenchButtonState::default(),
        };

        assert_eq!(
            wb.open_auxiliary_window("missing"),
            AuxiliaryAction::UnknownTarget
        );
        assert!(matches!(
            wb.open_auxiliary_window("aux-0"),
            AuxiliaryAction::OpenNew { ref target_id, initial_size: Some((400, 300)), .. } if target_id == "aux-0"
        ));
        // Second open for same target_id focuses existing instead of duplicating.
        assert_eq!(
            wb.open_auxiliary_window("aux-0"),
            AuxiliaryAction::FocusExisting {
                target_id: "aux-0".into(),
            }
        );
        for idx in 1..MAX_AUXILIARY_WINDOWS_PER_WORKBENCH {
            assert!(matches!(
                wb.open_auxiliary_window(&format!("aux-{idx}")),
                AuxiliaryAction::OpenNew { .. }
            ));
        }
        // Exceeding budget returns BudgetExceeded.
        assert_eq!(
            wb.open_auxiliary_window(&format!("aux-{MAX_AUXILIARY_WINDOWS_PER_WORKBENCH}")),
            AuxiliaryAction::BudgetExceeded {
                max_open: MAX_AUXILIARY_WINDOWS_PER_WORKBENCH,
            }
        );
    }

    #[test]
    fn locale_placeholders_only_resolve_the_nodes_own_binding() {
        let mut bundle = dummy_bundle_with_locales();
        bundle
            .locales
            .get_mut("en")
            .unwrap()
            .messages
            .insert("level".into(), "Volume {playback.volume} ({value})".into());
        let mut label = TextSpec {
            bind: None,
            value: Some("fallback".into()),
            message_key: Some("level".into()),
        };
        let render =
            |spec: &TextSpec| resolve_workbench_text(&bundle, "en", spec, Some("145%".into()));
        assert_eq!(render(&label), "Volume {playback.volume} ({value})");
        label.bind = Some(ViewBinding::MediaTitle);
        assert_eq!(render(&label), "Volume {playback.volume} (145%)");
        label.bind = Some(ViewBinding::PlaybackVolume);
        assert_eq!(render(&label), "Volume 145% (145%)");
        assert_eq!(
            resolve_workbench_text(&bundle, "en", &label, None),
            "Volume {playback.volume} ({value})"
        );
    }

    #[test]
    fn resolve_workbench_text_isolates_bcp47_scripts_and_falls_back_whole_message() {
        let bundle = dummy_bundle_with_locales();
        let render = |tag: &str, label: &TextSpec| {
            let locale = bundle.resolve_locale_tag(Some(tag), &[]).unwrap();
            resolve_workbench_text(&bundle, &locale, label, Some("Iris".into()))
        };
        let greeting = TextSpec {
            value: None,
            bind: Some(ViewBinding::MediaTitle),
            message_key: Some("greeting".into()),
        };
        let only_en = TextSpec {
            value: None,
            bind: Some(ViewBinding::MediaTitle),
            message_key: Some("only_en".into()),
        };
        let broken_zh = TextSpec {
            value: None,
            bind: Some(ViewBinding::MediaTitle),
            message_key: Some("broken_zh".into()),
        };

        // zh-CN resolves to zh-Hans; zh-Hant MUST NOT cross scripts to zh-Hans (falls back to default "en").
        assert_eq!(render("zh-CN", &greeting), "你好 Iris");
        assert_eq!(render("zh-Hant", &greeting), "Hello Iris");
        // Missing key and broken template both perform whole-message fallback to default catalog.
        assert_eq!(render("zh-Hans", &only_en), "Fallback English Iris");
        assert_eq!(render("zh-Hans", &broken_zh), "Safe English Iris");
    }

    #[test]
    fn volume_drag_is_independent_of_seek_and_preserves_pending_confirmation() {
        let mut range = WorkbenchRangeState::default();
        let now = Instant::now();
        let media = Id(42);
        let volume = Some(RangeScale::Volume(200.0));
        assert!(range.press_bar("volume", 0.5, volume, media));
        assert_eq!(range.effective_seek_override(media, now), None);
        assert_eq!(range.update_bar_ratio("volume", 0.85), Some(0.85));
        assert_eq!(range.volume_preview_ratio(media, 200.0), Some(0.85));
        assert_eq!(range.volume_preview_ratio(Id(43), 200.0), None);
        assert_eq!(range.volume_preview_ratio(media, 100.0), None);
        assert_eq!(
            range.release_bar(media, "volume", Some(0.7), volume, now),
            DialReleaseOutcome::SetVolumeRatio(0.7)
        );
        assert_eq!(
            range.release_bar(media, "volume", Some(0.7), volume, now),
            DialReleaseOutcome::Idle
        );
        assert!(range.pending_confirm().is_none());
        assert_eq!(
            range.adjust_range(
                "seek",
                DialAdjustment::To(30.0),
                0.0,
                60.0,
                true,
                media,
                now
            ),
            DialStepOutcome::SeekAbsolute(30.0)
        );
        assert!(range.press_bar("volume", 0.4, volume, media));
        assert_eq!(range.effective_seek_override(media, now), Some((30.0, 0.5)));
        assert_eq!(
            range.release_bar(media, "volume", Some(1.1), volume, now),
            DialReleaseOutcome::SetVolumeRatio(1.0)
        );
        assert_eq!(range.effective_seek_override(media, now), Some((30.0, 0.5)));
        assert!(range.press_bar("volume", 0.3, volume, media));
        assert!(range.cancel_targets(|id| id == "seek"));
        assert!(range.pending_confirm().is_none());
        assert!(range.is_dragging_target("volume"));
    }

    #[test]
    fn volume_rejects_stale_targets_invalid_input_and_changed_boost() {
        let mut range = WorkbenchRangeState::default();
        let now = Instant::now();
        let media = Id(42);
        let volume = Some(RangeScale::Volume(100.0));
        for (generation, id, ratio, scale) in [
            (Id(43), "volume", 0.4, volume),
            (media, "other", 0.4, volume),
            (media, "volume", f64::NAN, volume),
            (media, "volume", 0.4, None),
            (media, "volume", 0.4, Some(RangeScale::Seek(100.0))),
            (media, "volume", 0.4, Some(RangeScale::Volume(200.0))),
        ] {
            assert!(range.press_bar("volume", 0.5, volume, media));
            assert_eq!(
                range.release_bar(generation, id, Some(ratio), scale, now),
                DialReleaseOutcome::Cancelled
            );
            assert!(!range.is_dragging());
            assert!(range.pending_confirm().is_none());
        }
        assert!(range.press_bar("volume", 0.5, volume, media));
        assert!(range.cancel(DialCancelReason::FocusLost));
        assert_eq!(
            range.release_bar(media, "volume", None, volume, now),
            DialReleaseOutcome::Idle
        );
        assert_eq!(DialAdjustment::By(5.0).value(99.0, 200.0), Some(104.0));
        assert_eq!(DialAdjustment::By(-5.0).value(2.0, 200.0), Some(0.0));
        assert_eq!(DialAdjustment::To(150.0).value(0.0, 200.0), Some(150.0));
        assert_eq!(DialAdjustment::To(150.0).value(0.0, 100.0), None);
        assert_eq!(DialAdjustment::To(f64::NAN).value(0.0, 100.0), None);
    }

    #[test]
    fn bar_drag_press_move_release_pending_confirm_reverification_and_cancel_invariants() {
        let mut range = WorkbenchRangeState::default();
        let now = Instant::now();
        let media_gen = Id(42);

        // Rejects non-seekable, non-positive duration, or NaN ratio (0 seeks).
        assert!(!range.press_bar("seek-bar", 0.5, None, media_gen));
        assert!(!range.press_bar("seek-bar", 0.5, Some(RangeScale::Seek(0.0)), media_gen));
        assert!(!range.press_bar(
            "seek-bar",
            f64::NAN,
            Some(RangeScale::Seek(100.0)),
            media_gen
        ));
        assert!(!range.is_dragging());

        // Press clamps ratio and reports preview override only for matching generation.
        assert!(range.press_bar("seek-bar", 1.25, Some(RangeScale::Seek(200.0)), media_gen));
        assert!(range.is_dragging_bar());
        assert!(!range.is_dragging_arc());
        assert!(range.is_dragging_target("seek-bar"));
        assert!(!range.is_dragging_target("other-bar"));
        assert_eq!(
            range.effective_seek_override(media_gen, now),
            Some((200.0, 1.0))
        );
        assert_eq!(range.effective_seek_override(Id(43), now), None);

        // Move ignores mismatched target or NaN, clamps valid ratio.
        assert_eq!(range.update_bar_ratio("other-bar", 0.25), None);
        assert_eq!(range.update_bar_ratio("seek-bar", f64::NAN), None);
        assert_eq!(range.update_bar_ratio("seek-bar", 0.3), Some(0.3));
        assert_eq!(
            range.effective_seek_override(media_gen, now),
            Some((60.0, 0.3))
        );

        // Verified release emits AT MOST ONE SeekAbsolute AND enters PendingConfirm anti-snapback.
        assert_eq!(
            range.release_bar(
                media_gen,
                "seek-bar",
                Some(0.5),
                Some(RangeScale::Seek(200.0)),
                now
            ),
            DialReleaseOutcome::SeekAbsolute(100.0)
        );
        assert_eq!(
            range.release_bar(
                media_gen,
                "seek-bar",
                Some(0.5),
                Some(RangeScale::Seek(200.0)),
                now
            ),
            DialReleaseOutcome::Idle
        );
        assert!(range.pending_confirm().is_some());
        range.on_playback_tick(25.0, media_gen, now + Duration::from_millis(100));
        assert_eq!(
            range.displayed_position(25.0, 200.0, media_gen, now + Duration::from_millis(100)),
            (100.0, 0.5)
        );
        // Landing within tolerance releases PendingConfirm.
        range.on_playback_tick(100.2, media_gen, now + Duration::from_millis(200));
        assert!(range.pending_confirm().is_none());

        // Release rejects stale media generation, mismatched target_id, or non-seekable state.
        assert!(range.press_bar("seek-bar", 0.4, Some(RangeScale::Seek(200.0)), media_gen));
        assert_eq!(
            range.release_bar(Id(43), "seek-bar", None, Some(RangeScale::Seek(200.0)), now),
            DialReleaseOutcome::Cancelled
        );
        assert!(range.pending_confirm().is_none());
        assert!(range.press_bar("seek-bar", 0.4, Some(RangeScale::Seek(200.0)), media_gen));
        assert_eq!(
            range.release_bar(
                media_gen,
                "wrong-bar",
                None,
                Some(RangeScale::Seek(200.0)),
                now
            ),
            DialReleaseOutcome::Cancelled
        );
        assert!(range.press_bar("seek-bar", 0.4, Some(RangeScale::Seek(200.0)), media_gen));
        assert_eq!(
            range.release_bar(media_gen, "seek-bar", None, None, now),
            DialReleaseOutcome::Cancelled
        );

        // Explicit cancel emits 0 seeks and returns Idle on subsequent release.
        assert!(range.press_bar("seek-bar", 0.25, Some(RangeScale::Seek(200.0)), media_gen));
        assert!(range.cancel(DialCancelReason::EscapeKey));
        assert!(!range.cancel(DialCancelReason::EscapeKey));
        assert_eq!(
            range.release_bar(
                media_gen,
                "seek-bar",
                None,
                Some(RangeScale::Seek(200.0)),
                now
            ),
            DialReleaseOutcome::Idle
        );
    }

    #[test]
    fn active_custom_workbench_unified_cancel_mutual_exclusion_and_effective_seek_override() {
        let arc = amber_arc();
        let now = Instant::now();
        let media_gen = Id(7);
        let mut wb = ActiveCustomWorkbench {
            plugin_id: "example.cinema".into(),
            installation_id: "inst-1".into(),
            content_digest: [2u8; 32],
            workbench_instance_id: Id(1),
            spec: WorkbenchSpec {
                view: "assets/main.json".into(),
                window: None,
                icons: BTreeMap::new(),
                fonts: BTreeMap::new(),
                direction: None,
                auxiliary: Vec::new(),
            },
            bundle: Arc::new(dummy_bundle_with_locales()),
            pre_enter_normal_size: None,
            initial_size_applied: false,
            frame_override: None,
            active_locale: "en".into(),
            pages: WorkbenchPages::default(),
            auxiliary_open: BTreeSet::new(),
            range: WorkbenchRangeState::default(),
            button: WorkbenchButtonState::default(),
        };

        // Live playback fallback when no range interaction is active.
        assert_eq!(wb.effective_seek_override(media_gen, now), None);
        assert_eq!(
            wb.displayed_position(25.0, 100.0, media_gen, now),
            (25.0, 0.25)
        );

        // Arc drag overrides live playback; pressing bar is mutually exclusive and replaces arc drag.
        assert!(wb.range.press_arc(
            "seek-dial",
            arc,
            24.0,
            point_on_circle(arc, 270.0, 1.0),
            25.0,
            100.0,
            true,
            media_gen,
        ));
        assert!(wb.range.is_dragging_arc());
        let dial_override = wb
            .effective_seek_override(media_gen, now)
            .expect("dial override");
        assert!((dial_override.0 - 50.0).abs() < 1.0);

        assert!(
            wb.range
                .press_bar("seek-bar", 0.8, Some(RangeScale::Seek(100.0)), media_gen)
        );
        assert!(wb.has_active_drag());
        assert!(wb.range.is_dragging_bar());
        assert!(!wb.range.is_dragging_arc());
        // Attempting to release arc while bar is dragging is Idle and does NOT disturb bar drag.
        assert_eq!(
            wb.range
                .release_arc(media_gen, "seek-dial", true, 100.0, now),
            DialReleaseOutcome::Idle
        );
        assert!(wb.range.is_dragging_bar());
        assert_eq!(
            wb.effective_seek_override(media_gen, now),
            Some((80.0, 0.8))
        );
        assert_eq!(
            wb.displayed_position(25.0, 100.0, media_gen, now),
            (80.0, 0.8)
        );

        // `cancel_interactions` clears range drag and button in one call across reasons.
        for reason in [
            DialCancelReason::EscapeKey,
            DialCancelReason::MediaChanged,
            DialCancelReason::ModalOpened,
        ] {
            let _ = wb
                .range
                .press_bar("seek-bar", 0.3, Some(RangeScale::Seek(100.0)), media_gen);
            wb.button.press(ButtonMeaning {
                node_id: "play".into(),
                action: ViewAction::TogglePlayback,
                target: None,
                entry: None,
                semantic_token: "play".into(),
            });
            assert!(wb.cancel_interactions(reason));
            assert!(!wb.has_active_drag());
            assert!(!wb.range.is_dragging());
            assert!(wb.button.pressed().is_none());
            assert_eq!(wb.effective_seek_override(media_gen, now), None);
        }
    }

    #[test]
    fn workbench_page_state_bounds_history_to_shared_depth() {
        let mut pages = WorkbenchPageState {
            available_pages: vec!["home".into(), "catalog".into(), "detail".into()],
            history: NavigationHistory::with_initial(
                WorkbenchPageEntry {
                    page_id: "home".into(),
                    visit_id: None,
                    selected_entry: None,
                    focus: None,
                },
                MAX_NAVIGATION_HISTORY_DEPTH,
            ),
        };
        for i in 0..(MAX_NAVIGATION_HISTORY_DEPTH + 10) {
            let target = if i % 2 == 0 { "catalog" } else { "detail" };
            assert!(pages.navigate_to(target, Some(i as u64), None));
        }
        assert_eq!(pages.back_stack().len(), MAX_NAVIGATION_HISTORY_DEPTH);
        assert!(pages.can_go_back());
        assert!(!pages.can_go_forward());
        assert!(pages.navigate_back().is_some());
        assert!(pages.can_go_forward());
    }
}
