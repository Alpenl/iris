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

use iris_api::i18n::{format_message_with_fallback, resolve_locale_tag};
use iris_api::v2::{Capability, Id, Manifest};
use iris_api::workbench_view::WORKBENCH_MAX_AUXILIARY_WINDOWS;
use iris_api::{
    ArcEdge, ArcSpec, DecorNode, DerivedWorkbenchScope, PresetWindowFrame, TextFormat, TextSpec,
    ViewAction, ViewBinding, ViewNode, WorkbenchSpec, WorkbenchViewDoc,
};
use iris_core::locale::UiLocale;
use iris_core::player::format_time;
use iris_core::settings::WindowFrame;
use iris_plugin_host::{PluginInfo, ValidatedWorkbenchBundle};

use super::catalog_visits::CatalogEntryKey;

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
    let displays_playback = scope.bindings.iter().any(|b| {
        matches!(
            b,
            ViewBinding::PlaybackPosition
                | ViewBinding::MediaTitle
                | ViewBinding::LyricsCurrentLine
        )
    });
    if displays_playback {
        capabilities_lines.push(
            locale
                .pick(
                    "仅展示当前媒体标题、播放进度或实时字幕/歌词",
                    "Display-only readout of current media title, playback position, or live subtitle/lyric line",
                )
                .to_owned(),
        );
    }
    let browses_sources = scope.bindings.iter().any(|b| {
        matches!(
            b,
            ViewBinding::MediaSources
                | ViewBinding::SourceEntries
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
    let has_transport = scope.actions.iter().any(|a| {
        matches!(
            a,
            ViewAction::TogglePlayback | ViewAction::SeekAbsolute | ViewAction::ToggleFullscreen
        )
    });
    if has_transport {
        capabilities_lines.push(
            locale
                .pick(
                    "仅在你点击或拖动时执行播放/暂停、进度跳转或全屏切换",
                    "Perform play/pause, seek, or fullscreen toggle strictly on direct user click/drag",
                )
                .to_owned(),
        );
    }
    if scope.actions.iter().any(|a| {
        matches!(
            a,
            ViewAction::BrowseSource
                | ViewAction::OpenEntry
                | ViewAction::PlayEntry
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
                    "纯声明式工作台：不执行任何插件代码（零 Wasm）",
                    "Pure declarative workbench: zero guest code execution (no Wasm)",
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
}

/// Page stack for multi-page declarative workbenches (e.g. Deep Cinema `home -> catalog -> detail -> player`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WorkbenchPageState {
    pub available_pages: Vec<String>,
    pub current: Option<WorkbenchPageEntry>,
    pub back_stack: Vec<WorkbenchPageEntry>,
    pub forward_stack: Vec<WorkbenchPageEntry>,
}

impl WorkbenchPageState {
    /// Initializes page navigation from the first `ViewNode::Pages` container in `bundle.main_view`.
    pub fn from_bundle(bundle: &ValidatedWorkbenchBundle) -> Self {
        let Some(main_view) = &bundle.main_view else {
            return Self::default();
        };
        let Some((start, pages)) = find_pages_spec(&main_view.root) else {
            return Self::default();
        };
        Self {
            available_pages: pages,
            current: Some(WorkbenchPageEntry {
                page_id: start,
                visit_id: None,
                selected_entry: None,
            }),
            back_stack: Vec::new(),
            forward_stack: Vec::new(),
        }
    }

    pub fn current_page_id(&self) -> Option<&str> {
        self.current.as_ref().map(|e| e.page_id.as_str())
    }

    pub fn can_go_back(&self) -> bool {
        !self.back_stack.is_empty()
    }

    pub fn can_go_forward(&self) -> bool {
        !self.forward_stack.is_empty()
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
        let next = WorkbenchPageEntry {
            page_id: page_id.to_owned(),
            visit_id,
            selected_entry,
        };
        if let Some(prev) = self.current.replace(next) {
            self.back_stack.push(prev);
        }
        self.forward_stack.clear();
        true
    }

    /// Pops the previous page snapshot without replaying any side-effect actions.
    pub fn navigate_back(&mut self) -> Option<WorkbenchPageEntry> {
        let prev = self.back_stack.pop()?;
        if let Some(cur) = self.current.replace(prev.clone()) {
            self.forward_stack.push(cur);
        }
        Some(prev)
    }

    /// Restores the next page snapshot without replaying any side-effect actions.
    pub fn navigate_forward(&mut self) -> Option<WorkbenchPageEntry> {
        let next = self.forward_stack.pop()?;
        if let Some(cur) = self.current.replace(next.clone()) {
            self.back_stack.push(cur);
        }
        Some(next)
    }
}

fn find_pages_spec(node: &ViewNode) -> Option<(String, Vec<String>)> {
    match node {
        ViewNode::Pages {
            start, children, ..
        } => {
            let pages: Vec<String> = children
                .iter()
                .filter_map(|child| child.id().map(str::to_owned))
                .collect();
            Some((start.clone(), pages))
        }
        ViewNode::Canvas { children, .. } | ViewNode::Flow { children, .. } => {
            children.iter().find_map(find_pages_spec)
        }
        _ => None,
    }
}

/// Active pointer drag state on a declarative `ViewNode::Range` (`RangeShape::Arc`).
#[derive(Clone, Debug, PartialEq)]
pub struct DialDragState {
    pub target_id: String,
    pub media_generation: Id,
    pub arc: ArcSpec,
    pub hit_width: f32,
    pub duration_secs: f64,
    pub preview_ratio: f64,
    pub locked_edge: Option<ArcEdge>,
}

/// Post-release seek confirmation lock preventing stale playback ticks from
/// snapping the dial thumb backward before the seek lands or times out.
#[derive(Clone, Debug, PartialEq)]
pub struct DialPendingConfirm {
    pub target_id: String,
    pub media_generation: Id,
    pub target_secs: f64,
    pub target_ratio: f64,
    pub submitted_at: Instant,
}

/// Structured reason an active dial drag was cancelled without emitting a seek.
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

/// Result of releasing a pointer drag on [`WorkbenchDialState`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum DialReleaseOutcome {
    /// No drag was active.
    Idle,
    /// Drag was cancelled or failed re-verification; emit ZERO seeks.
    Cancelled,
    /// Verified release; caller should emit AT MOST ONE `Command::SeekAbsolute(target_secs)`.
    SeekAbsolute(f64),
}

/// Keyboard and AccessKit steps are relative. UI Automation sends absolute seconds.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum DialAdjustment {
    By(f64),
    To(f64),
}

/// Result of a keyboard or accessibility adjustment on [`WorkbenchDialState`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum DialStepOutcome {
    /// Target is not seekable or step parameters are invalid; emit ZERO seeks.
    Noop,
    /// Current position is already clamped at `[0, duration]`; emit ZERO seeks.
    AtBoundary,
    /// Caller should emit ONE `Command::SeekAbsolute(target_secs)`.
    SeekAbsolute(f64),
}

/// Headless Arc Dial interaction state machine implementing every 06§5 invariant:
/// - Press validates hit + seekable -> starts preview (0 seeks).
/// - Move samples via [`ArcSpec::sample_drag`] with gap endpoint locking & center dead-zone (0 seeks).
/// - Release re-verifies `(media_generation, target_id, seekable)` -> emits AT MOST ONE `SeekAbsolute`
///   and holds `PendingConfirm` until landing or timeout/error.
/// - Cancel (`Esc`, media change, focus loss, modal open, layout discontinuity, target replaced) -> 0 seeks.
/// - Discrete adjustment (`adjust_dial`) clamps `[0, duration]` and emits 0 seeks when already at boundary.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct WorkbenchDialState {
    dragging: Option<DialDragState>,
    pending_confirm: Option<DialPendingConfirm>,
}

impl WorkbenchDialState {
    pub fn is_dragging(&self) -> bool {
        self.dragging.is_some()
    }

    pub fn dragging(&self) -> Option<&DialDragState> {
        self.dragging.as_ref()
    }

    pub fn pending_confirm(&self) -> Option<&DialPendingConfirm> {
        self.pending_confirm.as_ref()
    }

    /// Starts a preview drag if `point` hits the active arc stroke band and the media is seekable.
    /// Emits ZERO seeks.
    #[allow(clippy::too_many_arguments)]
    pub fn press(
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
        self.dragging = Some(DialDragState {
            target_id: target_id.to_owned(),
            media_generation,
            arc,
            hit_width,
            duration_secs,
            preview_ratio: sample.ratio,
            locked_edge: sample.locked_edge,
        });
        true
    }

    /// Updates preview position during pointer movement with gap endpoint locking and
    /// center dead-zone protection. Emits ZERO seeks.
    pub fn move_pointer(&mut self, point: [f32; 2]) -> Option<f64> {
        let drag = self.dragging.as_mut()?;
        let sample = drag
            .arc
            .sample_drag(point, drag.preview_ratio, drag.locked_edge);
        drag.preview_ratio = sample.ratio;
        drag.locked_edge = sample.locked_edge;
        Some((drag.preview_ratio * drag.duration_secs).clamp(0.0, drag.duration_secs))
    }

    /// Releases an active drag, re-verifying `(media_generation, target_id, seekable)` before
    /// emitting AT MOST ONE `SeekAbsolute` and entering `PendingConfirm`.
    pub fn release(
        &mut self,
        current_media_generation: Id,
        current_target_id: &str,
        seekable: bool,
        current_duration_secs: f64,
        now: Instant,
    ) -> DialReleaseOutcome {
        let Some(drag) = self.dragging.take() else {
            return DialReleaseOutcome::Idle;
        };
        if drag.media_generation != current_media_generation
            || drag.target_id != current_target_id
            || !seekable
            || !current_duration_secs.is_finite()
            || current_duration_secs <= 0.0
        {
            return DialReleaseOutcome::Cancelled;
        }
        let target_secs =
            (drag.preview_ratio * current_duration_secs).clamp(0.0, current_duration_secs);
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

    /// Cancels an active drag (and clears pending confirm on media/target/error invalidation).
    /// Emits ZERO seeks.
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

    /// Cancels an active drag if layout/geometry changed discontinuously underneath the pointer.
    pub fn on_layout_discontinuity(
        &mut self,
        current_target_id: Option<&str>,
        current_arc: Option<ArcSpec>,
    ) -> bool {
        let should_cancel = self.dragging.as_ref().is_some_and(|drag| {
            current_target_id != Some(drag.target_id.as_str()) || current_arc != Some(drag.arc)
        });
        if should_cancel {
            self.cancel(DialCancelReason::LayoutDiscontinuity)
        } else {
            false
        }
    }

    /// Apply a keyboard or accessibility action against the last confirmed or pending position.
    /// Clamps to `[0.0, duration_secs]` and emits ZERO seeks when already at a boundary.
    #[allow(clippy::too_many_arguments)]
    pub fn adjust_dial(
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
        let target_secs = match adjustment {
            DialAdjustment::By(delta) if delta.is_finite() && delta != 0.0 => {
                (base_secs + delta).clamp(0.0, duration_secs)
            }
            DialAdjustment::To(seconds) if (0.0..=duration_secs).contains(&seconds) => seconds,
            _ => return DialStepOutcome::Noop,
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

    /// Returns `(displayed_secs, displayed_ratio)` honoring live drag preview and
    /// `PendingConfirm` anti-snapback protection against stale playback ticks.
    pub fn displayed_position(
        &self,
        playback_secs: f64,
        duration_secs: f64,
        media_generation: Id,
        now: Instant,
    ) -> (f64, f64) {
        if let Some(drag) = &self.dragging {
            let secs = (drag.preview_ratio * drag.duration_secs).clamp(0.0, drag.duration_secs);
            return (secs, drag.preview_ratio.clamp(0.0, 1.0));
        }
        if let Some(pending) = &self.pending_confirm
            && pending.media_generation == media_generation
            && now.saturating_duration_since(pending.submitted_at) < DIAL_CONFIRM_TIMEOUT
        {
            return (pending.target_secs, pending.target_ratio);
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

/// Active pointer drag state on a declarative `ViewNode::Range` (`RangeShape::Bar`).
#[derive(Clone, Debug, PartialEq)]
pub struct BarDragState {
    pub target_id: String,
    pub media_generation: Id,
    pub duration_secs: f64,
    pub preview_ratio: f64,
}

/// Headless linear range (`RangeShape::Bar`) pointer drag state machine mirroring
/// [`WorkbenchDialState`] invariants:
/// - Press validates seekable + finite duration/ratio -> starts preview (0 seeks).
/// - Move updates clamped preview ratio (0 seeks).
/// - Release re-verifies `(media_generation, target_id, seekable, duration)` -> emits AT MOST ONE
///   [`DialReleaseOutcome::SeekAbsolute`].
/// - Cancel (`Esc`, media change, stop, focus loss, modal open, target replaced) -> 0 seeks.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct WorkbenchBarDragState {
    dragging: Option<BarDragState>,
}

impl WorkbenchBarDragState {
    pub fn is_dragging(&self) -> bool {
        self.dragging.is_some()
    }

    pub fn is_dragging_target(&self, target_id: &str) -> bool {
        self.dragging
            .as_ref()
            .is_some_and(|drag| drag.target_id == target_id)
    }

    pub fn dragging(&self) -> Option<&BarDragState> {
        self.dragging.as_ref()
    }

    /// Starts a linear bar preview drag if the media is seekable and inputs are finite.
    /// Emits ZERO seeks.
    pub fn press(
        &mut self,
        target_id: &str,
        ratio: f64,
        duration_secs: f64,
        seekable: bool,
        media_generation: Id,
    ) -> bool {
        if !seekable || !duration_secs.is_finite() || duration_secs <= 0.0 || !ratio.is_finite() {
            return false;
        }
        self.dragging = Some(BarDragState {
            target_id: target_id.to_owned(),
            media_generation,
            duration_secs,
            preview_ratio: ratio.clamp(0.0, 1.0),
        });
        true
    }

    /// Updates preview ratio while dragging `target_id`. Emits ZERO seeks.
    pub fn update_ratio(&mut self, target_id: &str, ratio: f64) -> Option<f64> {
        if !ratio.is_finite() {
            return None;
        }
        let drag = self.dragging.as_mut()?;
        if drag.target_id != target_id {
            return None;
        }
        drag.preview_ratio = ratio.clamp(0.0, 1.0);
        Some((drag.preview_ratio * drag.duration_secs).clamp(0.0, drag.duration_secs))
    }

    /// Releases an active drag, re-verifying `(media_generation, target_id, seekable, duration)`
    /// before emitting AT MOST ONE [`DialReleaseOutcome::SeekAbsolute`].
    pub fn release(
        &mut self,
        current_media_generation: Id,
        current_target_id: &str,
        release_ratio: Option<f64>,
        seekable: bool,
        current_duration_secs: f64,
    ) -> DialReleaseOutcome {
        let Some(drag) = self.dragging.take() else {
            return DialReleaseOutcome::Idle;
        };
        if drag.media_generation != current_media_generation
            || drag.target_id != current_target_id
            || !seekable
            || !current_duration_secs.is_finite()
            || current_duration_secs <= 0.0
        {
            return DialReleaseOutcome::Cancelled;
        }
        let ratio = release_ratio
            .filter(|r| r.is_finite())
            .unwrap_or(drag.preview_ratio)
            .clamp(0.0, 1.0);
        let target_secs = (ratio * current_duration_secs).clamp(0.0, current_duration_secs);
        DialReleaseOutcome::SeekAbsolute(target_secs)
    }

    /// Cancels an active linear bar drag with ZERO seeks.
    pub fn cancel(&mut self) -> bool {
        self.dragging.take().is_some()
    }

    /// Returns `(preview_secs, preview_ratio)` when an active drag matches `media_generation`.
    pub fn preview_override(&self, media_generation: Id) -> Option<(f64, f64)> {
        let drag = self
            .dragging
            .as_ref()
            .filter(|d| d.media_generation == media_generation)?;
        let ratio = drag.preview_ratio.clamp(0.0, 1.0);
        let secs = (ratio * drag.duration_secs).clamp(0.0, drag.duration_secs);
        Some((secs, ratio))
    }
}

/// Intended action meaning captured when a declarative workbench button is pressed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ButtonMeaning {
    pub node_id: String,
    pub action: ViewAction,
    pub target: Option<String>,
    /// Semantic polarity/item identity at press time (e.g. `"play"` vs `"pause"`,
    /// or `"inst:src:entry"`). If this flips before release, execution is cancelled.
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
    pub pages: WorkbenchPageState,
    pub auxiliary_open: BTreeSet<String>,
    pub dial: WorkbenchDialState,
    pub bar_drag: WorkbenchBarDragState,
    pub button: WorkbenchButtonState,
    pub region_nodes: BTreeMap<String, Vec<DecorNode>>,
    pub fault_notice: Option<String>,
}

impl ActiveCustomWorkbench {
    /// Returns `true` while either a linear bar drag or an arc dial drag is in progress.
    pub fn has_active_drag(&self) -> bool {
        self.bar_drag.is_dragging() || self.dial.is_dragging()
    }

    /// Cancels any active linear bar drag, arc dial drag (plus invalidation-scoped
    /// pending confirmation), and pressed button with ZERO seeks.
    pub fn cancel_interactions(&mut self, reason: DialCancelReason) -> bool {
        let mut changed = self.bar_drag.cancel();
        changed |= self.dial.cancel(reason);
        changed |= self.button.cancel();
        changed
    }

    /// Returns `(override_secs, override_ratio)` when a linear bar drag, arc dial drag,
    /// or unexpired dial `PendingConfirm` overrides the live playback position for
    /// `media_generation`.
    pub fn effective_seek_override(
        &self,
        media_generation: Id,
        now: Instant,
    ) -> Option<(f64, f64)> {
        if let Some(bar_preview) = self.bar_drag.preview_override(media_generation) {
            return Some(bar_preview);
        }
        if let Some(drag) = self.dial.dragging()
            && drag.media_generation == media_generation
        {
            let ratio = drag.preview_ratio.clamp(0.0, 1.0);
            let secs = (ratio * drag.duration_secs).clamp(0.0, drag.duration_secs);
            return Some((secs, ratio));
        }
        if let Some(pending) = self.dial.pending_confirm()
            && pending.media_generation == media_generation
            && now.saturating_duration_since(pending.submitted_at) < DIAL_CONFIRM_TIMEOUT
        {
            return Some((pending.target_secs, pending.target_ratio));
        }
        None
    }

    /// Returns `(displayed_secs, displayed_ratio)` unifying linear bar drag preview,
    /// arc dial drag / `PendingConfirm`, and live playback fallback.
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
        match frame {
            PresetWindowFrame::Standard => WindowFrame::Standard,
            PresetWindowFrame::Frameless => WindowFrame::Frameless,
        }
    }
}

/// Resolves localized display text for a declarative [`TextSpec`] using strict BCP-47
/// script-safe locale resolution ([`resolve_locale_tag`]) and whole-message fallback
/// formatting ([`format_message_with_fallback`]).
pub fn resolve_workbench_text(
    bundle: &ValidatedWorkbenchBundle,
    explicit_locale: Option<&str>,
    system_locales: &[&str],
    text_spec: &TextSpec,
    binding_values: &BTreeMap<ViewBinding, String>,
) -> String {
    if let Some(key) = text_spec.message_key.as_deref()
        && let Some(default_tag) = bundle.default_locale.as_deref()
        && let Some(default_catalog) = bundle.locales.get(default_tag)
    {
        let available: Vec<&str> = bundle.locales.keys().map(String::as_str).collect();
        let active_tag =
            resolve_locale_tag(explicit_locale, system_locales, &available, default_tag);
        let active_catalog = bundle.locales.get(&active_tag).unwrap_or(default_catalog);
        let mut params = BTreeMap::new();
        for (binding, val) in binding_values {
            params.insert(binding.as_str().to_owned(), val.clone());
        }
        if let Some(bound_key) = text_spec.bind
            && let Some(val) = binding_values.get(&bound_key)
        {
            params.insert("value".to_owned(), val.clone());
        }
        if let Some(formatted) =
            format_message_with_fallback(active_catalog, default_catalog, key, &params)
        {
            return formatted;
        }
    }
    if let Some(bind) = text_spec.bind
        && let Some(val) = binding_values.get(&bind)
        && !val.is_empty()
    {
        return val.clone();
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
                auxiliary: Vec::new(),
            }),
            locales: None,
            subtitle_transfer: None,
            component_slots: Vec::new(),
            auto_rules: Vec::new(),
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
    }

    #[test]
    fn arc_dial_hit_test_preview_gap_lock_deadzone_single_seek_and_pending_confirm() {
        let arc = amber_arc();
        let mut dial = WorkbenchDialState::default();
        let now = Instant::now();
        let media_gen = Id(11);

        // 1. Press in bottom gap (90 deg) or far outside stroke or unseekable -> rejected, 0 seeks.
        assert!(!dial.press(
            "seek-dial",
            arc,
            24.0,
            point_on_circle(arc, 90.0, 1.0),
            30.0,
            100.0,
            true,
            media_gen,
        ));
        assert!(!dial.press(
            "seek-dial",
            arc,
            24.0,
            point_on_circle(arc, 270.0, 2.0),
            30.0,
            100.0,
            true,
            media_gen,
        ));
        assert!(!dial.press(
            "seek-dial",
            arc,
            24.0,
            point_on_circle(arc, 270.0, 1.0),
            30.0,
            100.0,
            false,
            media_gen,
        ));
        assert!(!dial.is_dragging());

        // 2. Press on active arc at top (270 deg -> 50% -> 50s): starts preview (0 seeks).
        assert!(dial.press(
            "seek-dial",
            arc,
            24.0,
            point_on_circle(arc, 270.0, 1.0),
            10.0,
            100.0,
            true,
            media_gen,
        ));
        let (preview_secs, _) = dial.displayed_position(10.0, 100.0, media_gen, now);
        assert!((preview_secs - 50.0).abs() < 1.0);

        // 3. Move near center dead-zone -> holds previous preview angle instead of jumping wildly!
        let before_deadzone = dial.dragging().unwrap().preview_ratio;
        let _ = dial.move_pointer([arc.center[0] + 1.0, arc.center[1] + 1.0]);
        assert!((dial.dragging().unwrap().preview_ratio - before_deadzone).abs() < 1e-6);

        // 4. Move toward end edge (35 deg, near 45 deg end) then cross into bottom gap (80 deg) ->
        //    locks cleanly to ArcEdge::End (ratio 1.0) without wrapping to 0.0!
        let _ = dial.move_pointer(point_on_circle(arc, 35.0, 1.0));
        let gap_secs = dial.move_pointer(point_on_circle(arc, 80.0, 1.0)).unwrap();
        assert_eq!(dial.dragging().unwrap().locked_edge, Some(ArcEdge::End));
        assert!((gap_secs - 100.0).abs() < 1e-4);

        // 5. Move back onto 75% point (337.5 deg) and release -> emits AT MOST ONE SeekAbsolute!
        let _ = dial.move_pointer(point_on_circle(arc, 337.5, 1.0));
        let release = dial.release(media_gen, "seek-dial", true, 100.0, now);
        let target = match release {
            DialReleaseOutcome::SeekAbsolute(secs) => secs,
            other => panic!("expected SeekAbsolute, got {other:?}"),
        };
        assert!((target - 75.0).abs() < 1.5);
        assert_eq!(
            dial.release(media_gen, "seek-dial", true, 100.0, now),
            DialReleaseOutcome::Idle
        );

        // 6. PendingConfirm protects thumb from snapping back on stale playback ticks at 10s!
        assert!(dial.pending_confirm().is_some());
        dial.on_playback_tick(10.5, media_gen, now + Duration::from_millis(100));
        assert!(dial.pending_confirm().is_some());
        let (shown_secs, _) =
            dial.displayed_position(10.5, 100.0, media_gen, now + Duration::from_millis(100));
        assert!((shown_secs - target).abs() < 1e-6);

        // 7. Landing within tolerance releases PendingConfirm.
        dial.on_playback_tick(target + 0.2, media_gen, now + Duration::from_millis(250));
        assert!(dial.pending_confirm().is_none());

        // 8. Timeout or seek error also releases PendingConfirm cleanly.
        assert!(dial.press(
            "seek-dial",
            arc,
            24.0,
            point_on_circle(arc, 270.0, 1.0),
            10.0,
            100.0,
            true,
            media_gen,
        ));
        let _ = dial.release(media_gen, "seek-dial", true, 100.0, now);
        assert!(dial.pending_confirm().is_some());
        dial.on_playback_tick(10.0, media_gen, now + DIAL_CONFIRM_TIMEOUT);
        assert!(dial.pending_confirm().is_none());

        assert!(dial.press(
            "seek-dial",
            arc,
            24.0,
            point_on_circle(arc, 270.0, 1.0),
            10.0,
            100.0,
            true,
            media_gen,
        ));
        let _ = dial.release(media_gen, "seek-dial", true, 100.0, now);
        dial.on_seek_error();
        assert!(dial.pending_confirm().is_none());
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
            let mut dial = WorkbenchDialState::default();
            assert!(dial.press(
                "seek-dial",
                arc,
                24.0,
                point_on_circle(arc, 270.0, 1.0),
                10.0,
                100.0,
                true,
                media_gen,
            ));
            assert!(dial.cancel(reason));
            assert_eq!(
                dial.release(media_gen, "seek-dial", true, 100.0, now),
                DialReleaseOutcome::Idle
            );
        }

        // Release re-verification rejects media generation change, target swap, or non-seekable state.
        let mut dial = WorkbenchDialState::default();
        assert!(dial.press(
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
            dial.release(Id(6), "seek-dial", true, 100.0, now),
            DialReleaseOutcome::Cancelled
        );

        assert!(dial.press(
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
            dial.release(media_gen, "other-dial", true, 100.0, now),
            DialReleaseOutcome::Cancelled
        );

        assert!(dial.press(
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
            dial.release(media_gen, "seek-dial", false, 100.0, now),
            DialReleaseOutcome::Cancelled
        );
    }

    #[test]
    fn absolute_accessibility_adjustment_rejects_invalid_values_and_coalesces_repeat() {
        let mut dial = WorkbenchDialState::default();
        let now = Instant::now();
        let mut adjust = |value| dial.adjust_dial("position", value, 10.0, 100.0, true, Id(9), now);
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
        let mut dial = WorkbenchDialState::default();
        let now = Instant::now();
        let media_gen = Id(9);

        // Already at 0.0 stepping backward -> AtBoundary (0 seeks!).
        assert_eq!(
            dial.adjust_dial(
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
            dial.adjust_dial(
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
            dial.adjust_dial(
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
            dial.adjust_dial(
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
                auxiliary: aux_specs,
            },
            bundle: Arc::new(bundle),
            pre_enter_normal_size: Some((1280, 800)),
            initial_size_applied: false,
            frame_override: None,
            active_locale: "en".into(),
            pages: WorkbenchPageState::default(),
            auxiliary_open: BTreeSet::new(),
            dial: WorkbenchDialState::default(),
            bar_drag: WorkbenchBarDragState::default(),
            button: WorkbenchButtonState::default(),
            region_nodes: BTreeMap::new(),
            fault_notice: None,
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
    fn resolve_workbench_text_isolates_bcp47_scripts_and_falls_back_whole_message() {
        let bundle = dummy_bundle_with_locales();
        let values = BTreeMap::from([(ViewBinding::MediaTitle, "Iris".to_owned())]);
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
        assert_eq!(
            resolve_workbench_text(&bundle, Some("zh-CN"), &[], &greeting, &values),
            "你好 Iris"
        );
        assert_eq!(
            resolve_workbench_text(&bundle, Some("zh-Hant"), &[], &greeting, &values),
            "Hello Iris"
        );
        // Missing key and broken template both perform whole-message fallback to default catalog.
        assert_eq!(
            resolve_workbench_text(&bundle, Some("zh-Hans"), &[], &only_en, &values),
            "Fallback English Iris"
        );
        assert_eq!(
            resolve_workbench_text(&bundle, Some("zh-Hans"), &[], &broken_zh, &values),
            "Safe English Iris"
        );
    }

    #[test]
    fn bar_drag_press_move_release_reverification_and_cancel_invariants() {
        let mut bar = WorkbenchBarDragState::default();
        let media_gen = Id(42);

        // Rejects non-seekable, non-positive duration, or NaN ratio (0 seeks).
        assert!(!bar.press("seek-bar", 0.5, 100.0, false, media_gen));
        assert!(!bar.press("seek-bar", 0.5, 0.0, true, media_gen));
        assert!(!bar.press("seek-bar", f64::NAN, 100.0, true, media_gen));
        assert!(!bar.is_dragging());

        // Press clamps ratio and reports preview override only for matching generation.
        assert!(bar.press("seek-bar", 1.25, 200.0, true, media_gen));
        assert!(bar.is_dragging_target("seek-bar"));
        assert!(!bar.is_dragging_target("other-bar"));
        assert_eq!(bar.preview_override(media_gen), Some((200.0, 1.0)));
        assert_eq!(bar.preview_override(Id(43)), None);

        // Move ignores mismatched target or NaN, clamps valid ratio.
        assert_eq!(bar.update_ratio("other-bar", 0.25), None);
        assert_eq!(bar.update_ratio("seek-bar", f64::NAN), None);
        assert_eq!(bar.update_ratio("seek-bar", 0.3), Some(60.0));
        assert_eq!(bar.preview_override(media_gen), Some((60.0, 0.3)));

        // Verified release emits AT MOST ONE SeekAbsolute; second release is Idle.
        assert_eq!(
            bar.release(media_gen, "seek-bar", Some(0.5), true, 200.0),
            DialReleaseOutcome::SeekAbsolute(100.0)
        );
        assert_eq!(
            bar.release(media_gen, "seek-bar", Some(0.5), true, 200.0),
            DialReleaseOutcome::Idle
        );

        // Release rejects stale media generation, mismatched target_id, or non-seekable state.
        assert!(bar.press("seek-bar", 0.4, 200.0, true, media_gen));
        assert_eq!(
            bar.release(Id(43), "seek-bar", None, true, 200.0),
            DialReleaseOutcome::Cancelled
        );
        assert!(bar.press("seek-bar", 0.4, 200.0, true, media_gen));
        assert_eq!(
            bar.release(media_gen, "wrong-bar", None, true, 200.0),
            DialReleaseOutcome::Cancelled
        );
        assert!(bar.press("seek-bar", 0.4, 200.0, true, media_gen));
        assert_eq!(
            bar.release(media_gen, "seek-bar", None, false, 200.0),
            DialReleaseOutcome::Cancelled
        );

        // Explicit cancel emits 0 seeks and returns Idle on subsequent release.
        assert!(bar.press("seek-bar", 0.25, 200.0, true, media_gen));
        assert!(bar.cancel());
        assert!(!bar.cancel());
        assert_eq!(
            bar.release(media_gen, "seek-bar", None, true, 200.0),
            DialReleaseOutcome::Idle
        );
    }

    #[test]
    fn active_custom_workbench_unified_cancel_and_effective_seek_override() {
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
                auxiliary: Vec::new(),
            },
            bundle: Arc::new(dummy_bundle_with_locales()),
            pre_enter_normal_size: None,
            initial_size_applied: false,
            frame_override: None,
            active_locale: "en".into(),
            pages: WorkbenchPageState::default(),
            auxiliary_open: BTreeSet::new(),
            dial: WorkbenchDialState::default(),
            bar_drag: WorkbenchBarDragState::default(),
            button: WorkbenchButtonState::default(),
            region_nodes: BTreeMap::new(),
            fault_notice: None,
        };

        // Live playback fallback when neither bar nor dial overrides.
        assert_eq!(wb.effective_seek_override(media_gen, now), None);
        assert_eq!(
            wb.displayed_position(25.0, 100.0, media_gen, now),
            (25.0, 0.25)
        );

        // Dial drag overrides live playback; bar drag takes precedence if active.
        assert!(wb.dial.press(
            "seek-dial",
            arc,
            24.0,
            point_on_circle(arc, 270.0, 1.0),
            25.0,
            100.0,
            true,
            media_gen,
        ));
        let dial_override = wb
            .effective_seek_override(media_gen, now)
            .expect("dial override");
        assert!((dial_override.0 - 50.0).abs() < 1.0);

        assert!(wb.bar_drag.press("seek-bar", 0.8, 100.0, true, media_gen));
        assert!(wb.has_active_drag());
        assert_eq!(
            wb.effective_seek_override(media_gen, now),
            Some((80.0, 0.8))
        );
        assert_eq!(
            wb.displayed_position(25.0, 100.0, media_gen, now),
            (80.0, 0.8)
        );

        wb.button.press(ButtonMeaning {
            node_id: "play".into(),
            action: ViewAction::TogglePlayback,
            target: None,
            semantic_token: "play".into(),
        });

        // `cancel_interactions` clears bar_drag, dial, and button in one call across reasons.
        for reason in [
            DialCancelReason::EscapeKey,
            DialCancelReason::MediaChanged,
            DialCancelReason::ModalOpened,
        ] {
            let _ = wb.bar_drag.press("seek-bar", 0.3, 100.0, true, media_gen);
            let _ = wb.dial.press(
                "seek-dial",
                arc,
                24.0,
                point_on_circle(arc, 270.0, 1.0),
                25.0,
                100.0,
                true,
                media_gen,
            );
            wb.button.press(ButtonMeaning {
                node_id: "play".into(),
                action: ViewAction::TogglePlayback,
                target: None,
                semantic_token: "play".into(),
            });
            assert!(wb.cancel_interactions(reason));
            assert!(!wb.has_active_drag());
            assert!(!wb.bar_drag.is_dragging());
            assert!(!wb.dial.is_dragging());
            assert!(wb.button.pressed().is_none());
            assert_eq!(wb.effective_seek_override(media_gen, now), None);
        }
    }
}
