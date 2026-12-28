//! Chrome auto-hide (fullscreen and windowed Floating), layout measurement probes,
//! fullscreen sidebar edge hover, window geometry / Fit-to-Video coordination, and
//! toast/OSD feedback timers.

pub(in crate::ui) mod geometry;
mod pointer;
mod shell;

use std::cell::Cell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::{App, Bounds, Context, Pixels, Point, SharedString, Size, Window, px};
use iris_app::{
    EffectiveShellConfig, FIT_ASPECT_DEADBAND, InitialWindowState, MIN_WINDOW_SIZE,
    WindowFitAnchor, aspect_within_deadband, compute_fitted_window_rect,
    effective_video_display_size,
};
use iris_core::library::Kind;
use iris_core::settings::{DEFAULT_WINDOW_SIZE, OpenWindowSize, Side};

use self::geometry::{
    ActiveVideoFit, BoundsApplyInput, BoundsCompletion, BoundsRequest, FullscreenExitContext,
    FullscreenTransitionAction, MusicCoverFitInput, OpenWindowSizeInput, OpenWindowSizePlan,
    PresetResizeInput, WindowCyclePlan, WindowFitInput, WindowFitPlan, WindowGeometryState,
    WindowSnapshotInput, rect_approx_eq_within, rect_has_positive_geometry, video_window_target,
};
pub(super) use self::pointer::{render_toast_overlay, render_top_pill};
use self::shell::should_poll_titlebar_hover;
pub(in crate::ui) use self::shell::{DockState, FloatingDockGeometry, TitlebarState};
use super::WindowShell;
use super::actions::VideoScale;
use super::state::{
    PopoverKind, ScrubState, bounds_to_window_rect, is_normal_window, is_window_maximized,
};
use crate::platform;
use crate::theme::ThemeTokens;

const FULLSCREEN_WAKE_DISTANCE: f32 = 2.0;
/// Outer window border margin (logical pixels) kept cursor-visible when windowed and
/// unmaximized so native OS resize edges/corners never lose their resize cursor.
pub(super) const WINDOW_RESIZE_EDGE_MARGIN: f32 = 8.0;
/// Lightweight guard poll while the cursor is hidden so non-client edge moves or
/// OS pointer exits that skip `MouseExitEvent` (Windows `WM_MOUSELEAVE`, multi-monitor
/// macOS fullscreen) promptly restore the OS cursor.
pub(super) const HIDDEN_CURSOR_GUARD_POLL: Duration = Duration::from_millis(120);
/// Poll cadence while the cursor is visible inside the window but held visible by an
/// interactive chrome surface, resize edge, or transient blocker.
pub(super) const CURSOR_HELD_BY_POINTER_POLL: Duration = Duration::from_millis(250);
/// Fullscreen inner edge hotzone width in logical pixels (screen edge stops the pointer).
pub(super) const FULLSCREEN_DIRECTORY_EDGE_W: f32 = 4.0;
/// Windowed inner edge hotzone width in logical pixels (wider target inside window border).
pub(super) const WINDOWED_DIRECTORY_EDGE_W: f32 = 8.0;
/// Dwell duration required inside the windowed edge hotzone before revealing `DirectoryPopup::Hover`.
pub(super) const WINDOWED_EDGE_HOVER_DWELL: Duration = Duration::from_millis(180);
/// Extra trigger margin above the bottom dock height so moving toward the bottom edge
/// reveals the dock comfortably without having to hit the exact bottom pixel row.
pub(super) const DOCK_REVEAL_MARGIN: f32 = 24.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::ui) enum NormalWindowResizePlan {
    ApplyNow,
    DeferCheckLiveWindow,
    Skip,
}

pub(in crate::ui) fn plan_normal_window_resize(
    window_is_normal: Option<bool>,
) -> NormalWindowResizePlan {
    match window_is_normal {
        Some(true) => NormalWindowResizePlan::ApplyNow,
        Some(false) => NormalWindowResizePlan::Skip,
        None => NormalWindowResizePlan::DeferCheckLiveWindow,
    }
}

fn should_restart_chrome_hide_timer(
    current_deadline: Option<Instant>,
    desired_max_wait: Duration,
    now: Instant,
) -> bool {
    current_deadline.is_none_or(|deadline| deadline > now + desired_max_wait)
}

#[derive(Clone, Copy, Debug)]
pub(super) struct DockRevealZoneInput {
    pub(super) pos: Point<Pixels>,
    pub(super) viewport: Size<Pixels>,
    pub(super) dock_h: f32,
    pub(super) floating_bottom_gap: f32,
    pub(super) dock_bounds: Option<Bounds<Pixels>>,
    pub(super) filmstrip_bounds: Option<Bounds<Pixels>>,
    pub(super) sidebar_side: Side,
    pub(super) excluded_sidebar_w: f32,
}

/// Returns whether `pos` lies inside the bottom dock reveal hotzone (or over the already-visible
/// dock / photo filmstrip), excluding the open sidebar's horizontal span so scrolling to the
/// bottom of the sidebar never pops up the bottom dock.
pub(super) fn pointer_in_dock_reveal_zone(input: DockRevealZoneInput) -> bool {
    if input.dock_bounds.is_some_and(|b| b.contains(&input.pos))
        || input
            .filmstrip_bounds
            .is_some_and(|b| b.contains(&input.pos))
    {
        return true;
    }
    let vp_w = f32::from(input.viewport.width);
    let vp_h = f32::from(input.viewport.height);
    let x = f32::from(input.pos.x);
    let y = f32::from(input.pos.y);
    if !vp_w.is_finite()
        || !vp_h.is_finite()
        || vp_w <= 0.
        || vp_h <= 0.
        || !x.is_finite()
        || !y.is_finite()
        || x < 0.
        || x > vp_w
        || y < 0.
        || y > vp_h
    {
        return false;
    }
    let excl = if input.excluded_sidebar_w.is_finite() {
        input.excluded_sidebar_w.max(0.)
    } else {
        0.
    };
    if excl > 0. {
        let in_sidebar_x = match input.sidebar_side {
            Side::Left => x < excl,
            Side::Right => x > vp_w - excl,
        };
        if in_sidebar_x {
            return false;
        }
    }
    let dock_h = if input.dock_h.is_finite() {
        input.dock_h.max(0.)
    } else {
        0.
    };
    if dock_h <= 0. {
        return false;
    }
    let gap = if input.floating_bottom_gap.is_finite() {
        input.floating_bottom_gap.max(0.)
    } else {
        0.
    };
    let zone_h = (dock_h + gap + DOCK_REVEAL_MARGIN).min(vp_h * 0.45);
    y >= vp_h - zone_h
}

pub(super) use super::state::DirectoryPopup;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DirectoryZone {
    Outside,
    Edge,
    Panel,
}

impl DirectoryZone {
    pub(super) fn at(
        position: Point<Pixels>,
        viewport: Size<Pixels>,
        top_inset: Pixels,
        dock_h: Pixels,
        side: Side,
        edge_w: Pixels,
        panel_w: Pixels,
    ) -> Self {
        if position.x < px(0.)
            || position.x >= viewport.width
            || position.y < top_inset
            || position.y >= viewport.height - dock_h
        {
            return Self::Outside;
        }
        let distance = match side {
            Side::Left => position.x,
            Side::Right => viewport.width - position.x,
        };
        if distance <= edge_w {
            Self::Edge
        } else if distance <= panel_w {
            Self::Panel
        } else {
            Self::Outside
        }
    }
}

impl DirectoryPopup {
    fn on_pointer(self, previous: DirectoryZone, current: DirectoryZone) -> Self {
        match self {
            Self::Hidden if current == DirectoryZone::Edge && previous != DirectoryZone::Edge => {
                Self::Hover
            }
            Self::Hover if current == DirectoryZone::Outside => Self::Hidden,
            _ => self,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DirectoryEdgeHoverMode {
    Disabled,
    /// Fullscreen: immediate reveal on fresh edge entry (`4px` hotzone).
    Immediate,
    /// Windowed opt-in: `8px` hotzone with a 180ms dwell debounce before revealing.
    WindowedDwell,
}

impl DirectoryEdgeHoverMode {
    pub(super) fn edge_width(self) -> Pixels {
        match self {
            Self::WindowedDwell => px(WINDOWED_DIRECTORY_EDGE_W),
            Self::Immediate | Self::Disabled => px(FULLSCREEN_DIRECTORY_EDGE_W),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct DirectoryEdgeHoverEligibility {
    pub(super) fullscreen: bool,
    pub(super) windowed_edge_hover_sidebar: bool,
    pub(super) docked_sidebar_open: bool,
    pub(super) custom_workbench_active: bool,
    pub(super) has_blocking_overlay: bool,
    pub(super) any_input_focused: bool,
    pub(super) bottom_drawer: bool,
    pub(super) window_active: bool,
    pub(super) pointer_pressed_or_dragging: bool,
    pub(super) window_resizing: bool,
}

impl DirectoryEdgeHoverEligibility {
    pub(super) const fn mode(self) -> DirectoryEdgeHoverMode {
        if self.custom_workbench_active
            || self.has_blocking_overlay
            || self.any_input_focused
            || self.bottom_drawer
            || self.pointer_pressed_or_dragging
        {
            return DirectoryEdgeHoverMode::Disabled;
        }
        if self.fullscreen {
            return DirectoryEdgeHoverMode::Immediate;
        }
        if self.windowed_edge_hover_sidebar
            && !self.docked_sidebar_open
            && self.window_active
            && !self.window_resizing
        {
            DirectoryEdgeHoverMode::WindowedDwell
        } else {
            DirectoryEdgeHoverMode::Disabled
        }
    }
}

/// Generation-tokenized dwell state for windowed sidebar edge-hover debounce.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct EdgeHoverDwell {
    armed: bool,
    seq: u64,
}

impl EdgeHoverDwell {
    pub(super) const fn is_pending(&self) -> bool {
        self.armed
    }

    pub(super) const fn is_current(&self, seq: u64) -> bool {
        self.armed && self.seq == seq
    }

    /// Arms a fresh dwell token if not already pending. Keeping an armed dwell
    /// intact lets small pointer jitter inside the edge hotzone finish cleanly.
    pub(super) fn arm(&mut self) -> Option<u64> {
        if self.armed {
            return None;
        }
        self.seq = self.seq.wrapping_add(1);
        self.armed = true;
        Some(self.seq)
    }

    /// Cancels any pending dwell and invalidates its token.
    pub(super) fn cancel(&mut self) -> bool {
        let was_armed = std::mem::take(&mut self.armed);
        if was_armed {
            self.seq = self.seq.wrapping_add(1);
        }
        was_armed
    }

    /// Consumes a fired timer token if it still matches the active pending dwell.
    pub(super) fn complete(&mut self, seq: u64) -> bool {
        if self.armed && self.seq == seq {
            self.armed = false;
            true
        } else {
            false
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DirectoryHoverAction {
    None,
    SetPopup(DirectoryPopup),
    ArmDwell(u64),
    CancelDwell,
}

pub(super) fn step_directory_hover(
    mode: DirectoryEdgeHoverMode,
    popup: DirectoryPopup,
    dwell: &mut EdgeHoverDwell,
    previous: DirectoryZone,
    current: DirectoryZone,
) -> DirectoryHoverAction {
    if mode == DirectoryEdgeHoverMode::WindowedDwell
        && popup == DirectoryPopup::Hidden
        && current == DirectoryZone::Edge
    {
        // Keep an existing dwell through pointer jitter. Only a fresh entry starts one.
        if previous != DirectoryZone::Edge
            && let Some(seq) = dwell.arm()
        {
            return DirectoryHoverAction::ArmDwell(seq);
        }
        return DirectoryHoverAction::None;
    }
    let cancelled = dwell.cancel();
    if mode != DirectoryEdgeHoverMode::Disabled {
        let next = popup.on_pointer(previous, current);
        if next != popup {
            return DirectoryHoverAction::SetPopup(next);
        }
    }
    if cancelled {
        DirectoryHoverAction::CancelDwell
    } else {
        DirectoryHoverAction::None
    }
}

pub(super) fn finish_directory_hover_dwell(
    mode: DirectoryEdgeHoverMode,
    popup: DirectoryPopup,
    dwell: &mut EdgeHoverDwell,
    seq: u64,
    pointer_inside_window: bool,
    current_zone: DirectoryZone,
) -> bool {
    if !dwell.complete(seq) {
        return false;
    }
    mode == DirectoryEdgeHoverMode::WindowedDwell
        && popup == DirectoryPopup::Hidden
        && pointer_inside_window
        && current_zone == DirectoryZone::Edge
}

/// Pure media/mode eligibility for cursor auto-hide:
/// - Fullscreen: allowed unless browsing the photo gallery or a hidden custom-workbench viewport.
/// - Windowed: allowed strictly during active video playback (loaded, playing, not paused/ended/
///   failed/loading) outside photo gallery and custom workbenches.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct CursorAutoHideEligibility {
    pub(super) fullscreen: bool,
    pub(super) media_kind: Option<Kind>,
    pub(super) video_actively_playing: bool,
    pub(super) gallery_open: bool,
    pub(super) custom_workbench_active: bool,
    pub(super) viewport_hidden_for_workbench: bool,
}

impl CursorAutoHideEligibility {
    pub(super) const fn is_eligible(self) -> bool {
        if self.gallery_open || self.viewport_hidden_for_workbench {
            return false;
        }
        if self.fullscreen {
            return true;
        }
        !self.custom_workbench_active
            && matches!(self.media_kind, Some(Kind::Video))
            && self.video_actively_playing
    }
}

/// Non-geometric blockers (window focus/visibility, overlays, menus, modals, floating panels,
/// active drags, drops, focused inputs) that must immediately keep/restore cursor visibility.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct CursorHideGuardState {
    pub(super) window_active: bool,
    pub(super) window_visible: bool,
    pub(super) window_resizing: bool,
    pub(super) has_top_overlay: bool,
    pub(super) has_panel_confirmation: bool,
    pub(super) has_floating_panel_overlay: bool,
    pub(super) dir_popup_open: bool,
    pub(super) edge_hover_dwell_pending: bool,
    pub(super) active_pointer_drag: bool,
    pub(super) pending_win_drag: bool,
    pub(super) active_file_or_url_drop: bool,
    pub(super) any_input_focused: bool,
    pub(super) source_tab_dropdown_open: bool,
}

impl CursorHideGuardState {
    /// Persistent blockers re-arm on dismissal. Transient gestures can end without a callback.
    const fn blocked_step(self) -> Option<CursorHideStep> {
        if !self.window_active
            || !self.window_visible
            || self.has_top_overlay
            || self.has_panel_confirmation
            || self.has_floating_panel_overlay
            || self.dir_popup_open
            || self.active_pointer_drag
            || self.pending_win_drag
            || self.any_input_focused
            || self.source_tab_dropdown_open
        {
            Some(CursorHideStep::EnsureVisibleStop)
        } else if self.window_resizing
            || self.edge_hover_dwell_pending
            || self.active_file_or_url_drop
        {
            Some(CursorHideStep::EnsureVisibleAndPoll(
                CURSOR_HELD_BY_POINTER_POLL,
            ))
        } else {
            None
        }
    }
}

/// Geometric & chrome-hover state describing whether the pointer is resting in a safe
/// hideable area (inside the window and, when windowed, inside `#video` away from outer
/// resize borders, docked/overlay titlebar, docked/overlay dock, sidebars, and cards).
#[derive(Clone, Copy, Debug)]
pub(super) struct CursorPointerZoneInput {
    pub(super) fullscreen: bool,
    pub(super) normal_window: bool,
    pub(super) pointer_inside_window: bool,
    pub(super) pointer_pos: Option<Point<Pixels>>,
    pub(super) viewport_size: Size<Pixels>,
    /// Measured `#video` viewport rect (`[x, y, w, h]`) excluding docked titlebar,
    /// flow-docked bottom dock, and docked panels + their resize dividers.
    pub(super) video_rect: Option<[f64; 4]>,
    pub(super) titlebar_hover: bool,
    pub(super) show_overlay_titlebar: bool,
    pub(super) over_dock: bool,
    pub(super) holding_overlay_dock: bool,
    pub(super) over_filmstrip: bool,
    pub(super) over_info: bool,
}

/// Returns whether the pointer position is in a safe hideable zone (never over interactive
/// chrome, titlebar, dock, sidebar, panels, or windowed resize edges).
pub(super) fn pointer_allows_cursor_hide(input: CursorPointerZoneInput) -> bool {
    if !input.pointer_inside_window {
        return false;
    }
    if input.show_overlay_titlebar
        || input.over_dock
        || input.holding_overlay_dock
        || input.over_filmstrip
        || input.over_info
    {
        return false;
    }
    if input.fullscreen {
        return true;
    }
    if input.titlebar_hover {
        return false;
    }
    let Some(pos) = input.pointer_pos else {
        return false;
    };
    let x = f32::from(pos.x);
    let y = f32::from(pos.y);
    if !x.is_finite() || !y.is_finite() {
        return false;
    }
    let Some([vx, vy, vw, vh]) = input.video_rect else {
        return false;
    };
    if !vx.is_finite()
        || !vy.is_finite()
        || !vw.is_finite()
        || !vh.is_finite()
        || vw <= 0.0
        || vh <= 0.0
    {
        return false;
    }
    let px = f64::from(x);
    let py = f64::from(y);
    if px < vx || px >= vx + vw || py < vy || py >= vy + vh {
        return false;
    }
    if input.normal_window {
        let vp_w = f32::from(input.viewport_size.width);
        let vp_h = f32::from(input.viewport_size.height);
        let margin = WINDOW_RESIZE_EDGE_MARGIN;
        if !vp_w.is_finite()
            || !vp_h.is_finite()
            || vp_w <= margin * 2.0
            || vp_h <= margin * 2.0
            || x < margin
            || x >= vp_w - margin
            || y < margin
            || y >= vp_h - margin
        {
            return false;
        }
    }
    true
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CursorHideStep {
    /// Cursor must be visible immediately and no cursor timer poll is needed.
    EnsureVisibleStop,
    /// Cursor must be visible immediately (resetting idle activity), then re-check after `Duration`.
    EnsureVisibleAndPoll(Duration),
    /// Cursor stays visible; re-check after `Duration` (remaining delay or pointer-hold poll).
    KeepVisibleAndPoll { wait: Duration, refresh_idle: bool },
    /// Idle delay elapsed in an allowed zone: transition cursor to hidden and guard-poll.
    HideCursorAndPoll(Duration),
    /// Cursor remains hidden and valid; continue guard polling.
    KeepHiddenAndPoll(Duration),
}

#[derive(Clone, Copy, Debug)]
pub(super) struct CursorAutoHideStepInput {
    pub(super) cursor_visible: bool,
    pub(super) eligible: bool,
    pub(super) guard: CursorHideGuardState,
    pub(super) pointer_zone: CursorPointerZoneInput,
    /// Only evaluated when `!cursor_visible`: true if a live platform pointer probe observed
    /// movement beyond the wake threshold without a GPUI `MouseMoveEvent`.
    pub(super) live_pointer_moved: bool,
    pub(super) idle_elapsed: Duration,
    pub(super) hide_delay: Duration,
}

/// Single-source-of-truth state transition for cursor auto-hide polling in both fullscreen
/// and windowed modes.
pub(super) fn step_cursor_auto_hide(input: CursorAutoHideStepInput) -> CursorHideStep {
    if !input.eligible {
        return CursorHideStep::EnsureVisibleStop;
    }
    if let Some(blocked) = input.guard.blocked_step() {
        return blocked;
    }
    if !input.pointer_zone.pointer_inside_window {
        return CursorHideStep::EnsureVisibleStop;
    }
    if !pointer_allows_cursor_hide(input.pointer_zone) {
        return if !input.cursor_visible {
            CursorHideStep::EnsureVisibleAndPoll(CURSOR_HELD_BY_POINTER_POLL)
        } else {
            CursorHideStep::KeepVisibleAndPoll {
                wait: CURSOR_HELD_BY_POINTER_POLL,
                refresh_idle: true,
            }
        };
    }
    if !input.cursor_visible {
        if input.live_pointer_moved {
            CursorHideStep::EnsureVisibleAndPoll(input.hide_delay)
        } else {
            CursorHideStep::KeepHiddenAndPoll(HIDDEN_CURSOR_GUARD_POLL)
        }
    } else if input.idle_elapsed < input.hide_delay {
        CursorHideStep::KeepVisibleAndPoll {
            wait: input.hide_delay - input.idle_elapsed,
            refresh_idle: false,
        }
    } else {
        CursorHideStep::HideCursorAndPoll(HIDDEN_CURSOR_GUARD_POLL)
    }
}

#[cfg(any(debug_assertions, feature = "devtools"))]
pub(super) struct PluginButtonProbe {
    pub(super) plugin_id: String,
    pub(super) id: String,
    pub(super) action_id: String,
    pub(super) bounds: Bounds<Pixels>,
}

#[cfg(any(debug_assertions, feature = "devtools"))]
type PluginButtonProbes = Rc<std::cell::RefCell<Vec<PluginButtonProbe>>>;

#[cfg(any(debug_assertions, feature = "devtools"))]
type PhotoButtonProbes = Rc<std::cell::RefCell<Vec<(&'static str, usize, Bounds<Pixels>)>>>;

/// Measure the button itself, clipped to the current dock or scroll viewport.
/// The absolute canvas contributes no width and does not register a hit target.
#[cfg(any(debug_assertions, feature = "devtools"))]
pub(super) fn plugin_button_probe(
    probes: &PluginButtonProbes,
    plugin_id: &str,
    id: &str,
    action_id: &str,
) -> impl gpui::IntoElement + use<> {
    use gpui::Styled;

    let probes = probes.clone();
    let plugin_id = plugin_id.to_owned();
    let id = id.to_owned();
    let action_id = action_id.to_owned();
    gpui::canvas(
        move |rect, window, _| {
            let bounds = rect.intersect(&window.content_mask().bounds);
            if bounds.size.width > px(0.) && bounds.size.height > px(0.) {
                probes.borrow_mut().push(PluginButtonProbe {
                    plugin_id,
                    id,
                    action_id,
                    bounds,
                });
            }
        },
        |_, _, _, _| {},
    )
    .absolute()
    .inset_0()
    .size_full()
}

/// Shared layout probes written during GPUI prepaint for hit-testing, popovers, and devtools.
#[derive(Clone, Default)]
pub(super) struct LayoutProbes {
    pub(super) progress_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    #[cfg(any(debug_assertions, feature = "devtools"))]
    pub(super) preview_painted: Rc<Cell<Option<(gpui::ImageId, u32)>>>,
    #[cfg(any(debug_assertions, feature = "devtools"))]
    pub(super) directory_covers: Rc<std::cell::RefCell<Vec<(usize, usize)>>>,
    #[cfg(any(debug_assertions, feature = "devtools"))]
    pub(super) photo_buttons: PhotoButtonProbes,
    #[cfg(any(debug_assertions, feature = "devtools"))]
    pub(super) retry_settings: Rc<Cell<Option<Bounds<Pixels>>>>,
    #[cfg(any(debug_assertions, feature = "devtools"))]
    pub(super) account_controls: [Rc<Cell<Option<Bounds<Pixels>>>>; 4],
    #[cfg(any(debug_assertions, feature = "devtools"))]
    pub(super) settings_controls: [Cell<Option<Bounds<Pixels>>>; 5],
    #[cfg(any(debug_assertions, feature = "devtools"))]
    pub(super) dialog_submit: super::kit::modal::ModalSubmitProbe,
    #[cfg(any(debug_assertions, feature = "devtools"))]
    pub(super) add_source: Rc<Cell<Option<Bounds<Pixels>>>>,
    #[cfg(any(debug_assertions, feature = "devtools"))]
    pub(super) photo_sort: Rc<Cell<Option<Bounds<Pixels>>>>,
    pub(super) vol_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    pub(super) dock_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    pub(super) portrait_rail: Rc<Cell<Option<Bounds<Pixels>>>>,
    #[cfg(any(debug_assertions, feature = "devtools"))]
    pub(super) portrait_buttons: PluginButtonProbes,
    pub(super) filmstrip_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    pub(super) info_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    popover_anchors: [Rc<Cell<Option<Bounds<Pixels>>>>; 9],
    #[cfg(any(debug_assertions, feature = "devtools"))]
    pub(super) toolbar_buttons: PluginButtonProbes,
    #[cfg(any(debug_assertions, feature = "devtools"))]
    pub(super) toolbar_overflow_buttons: PluginButtonProbes,
    #[cfg(any(debug_assertions, feature = "devtools"))]
    pub(super) status_buttons: PluginButtonProbes,
    pub(super) anchor_frame_toggle: Rc<Cell<Option<Bounds<Pixels>>>>,
    pub(super) anchor_settings: Rc<Cell<Option<Bounds<Pixels>>>>,
    pub(super) anchor_sidebar_toggle: Rc<Cell<Option<Bounds<Pixels>>>>,
    pub(super) anchor_titlebar_app_menu: Rc<Cell<Option<Bounds<Pixels>>>>,
}

impl LayoutProbes {
    /// Resets every per-frame anchor before child canvases write the current frame's bounds so
    /// hidden controls (empty-state dock, collapsed popovers, etc.) never leave stale rectangles.
    pub(super) fn reset_frame_anchors(&self) {
        self.progress_bounds.set(None);
        #[cfg(any(debug_assertions, feature = "devtools"))]
        self.preview_painted.set(None);
        self.vol_bounds.set(None);
        self.dock_bounds.set(None);
        self.portrait_rail.set(None);
        self.filmstrip_bounds.set(None);
        self.info_bounds.set(None);
        for slot in &self.popover_anchors {
            slot.set(None);
        }
        #[cfg(any(debug_assertions, feature = "devtools"))]
        {
            self.directory_covers.borrow_mut().clear();
            self.photo_buttons.borrow_mut().clear();
            self.add_source.set(None);
            self.photo_sort.set(None);
            self.dialog_submit.set(None);
            self.portrait_buttons.borrow_mut().clear();
            self.toolbar_buttons.borrow_mut().clear();
            self.toolbar_overflow_buttons.borrow_mut().clear();
            self.status_buttons.borrow_mut().clear();
        }
        self.anchor_frame_toggle.set(None);
        self.anchor_settings.set(None);
        self.anchor_sidebar_toggle.set(None);
        self.anchor_titlebar_app_menu.set(None);
    }

    pub(in crate::ui) fn popover_slot(
        &self,
        kind: PopoverKind,
    ) -> Rc<Cell<Option<Bounds<Pixels>>>> {
        self.popover_anchors[kind as usize].clone()
    }

    pub(super) fn popover_anchor(&self, kind: PopoverKind) -> Option<Bounds<Pixels>> {
        self.popover_anchors[kind as usize].get()
    }
}

/// Transient toast and OSD feedback banner state with monotonic generation tokens.
#[derive(Default)]
pub(in crate::ui) struct FeedbackState {
    toast: Option<SharedString>,
    toast_is_error: bool,
    toast_seq: u64,
    toast_for_media: bool,
    osd: Option<SharedString>,
    osd_seq: u64,
}

impl FeedbackState {
    pub(super) fn set_toast(&mut self, msg: SharedString, is_error: bool) -> u64 {
        self.toast_for_media = false;
        self.toast = Some(msg);
        self.toast_is_error = is_error;
        self.toast_seq = self.toast_seq.wrapping_add(1);
        self.toast_seq
    }

    pub(super) fn clear_toast_if_seq(&mut self, seq: u64) -> bool {
        if self.toast_seq == seq {
            self.toast = None;
            self.toast_is_error = false;
            true
        } else {
            false
        }
    }

    pub(super) fn dismiss_media_toast(&mut self) {
        if self.toast_for_media {
            self.dismiss_toast();
        }
    }

    pub(super) fn dismiss_toast(&mut self) {
        self.toast_for_media = false;
        self.toast = None;
        self.toast_is_error = false;
        self.toast_seq = self.toast_seq.wrapping_add(1);
    }

    pub(super) fn set_osd(&mut self, msg: SharedString) -> u64 {
        self.osd = Some(msg);
        self.osd_seq = self.osd_seq.wrapping_add(1);
        self.osd_seq
    }

    pub(super) fn clear_osd(&mut self) {
        self.osd = None;
        self.osd_seq = self.osd_seq.wrapping_add(1);
    }

    pub(super) fn clear_osd_if_seq(&mut self, seq: u64) -> bool {
        if self.osd_seq == seq {
            self.osd = None;
            true
        } else {
            false
        }
    }

    /// Active toast banner (`(message, is_toast=true, is_error)`), if any.
    pub(super) fn active_toast(&self) -> Option<(SharedString, bool, bool)> {
        self.toast
            .clone()
            .map(|msg| (msg, true, self.toast_is_error))
    }

    /// Active transient OSD banner (`(message, is_toast=false, is_error=false)`), if any.
    pub(super) fn active_osd(&self) -> Option<(SharedString, bool, bool)> {
        self.osd.clone().map(|msg| (msg, false, false))
    }

    /// Active feedback banner to render: `(message, is_toast, is_error)`.
    /// Toast takes priority over transient OSD.
    #[cfg(test)]
    pub(super) fn active_banner(&self) -> Option<(SharedString, bool, bool)> {
        self.active_toast().or_else(|| self.active_osd())
    }

    #[cfg(any(debug_assertions, feature = "devtools"))]
    pub(in crate::ui) fn toast(&self) -> Option<&SharedString> {
        self.toast.as_ref()
    }

    #[cfg(any(debug_assertions, feature = "devtools"))]
    pub(in crate::ui) fn osd(&self) -> Option<&SharedString> {
        self.osd.as_ref()
    }
}

/// Playback timeline repaint throttling and devtools render counter.
pub(in crate::ui) struct RenderThrottleState {
    last_render_sec: i64,
    last_render_bar_px: i32,
    last_render_cache_px: i32,
    last_cache_tick: Instant,
    last_bar_tick: Instant,
    #[cfg(any(debug_assertions, feature = "devtools", test))]
    render_count: Cell<u64>,
    still_scheduled: Cell<bool>,
    /// Last GPUI scene's generation and whether it left the media surface exposed.
    /// This records the scene decision, not a presentation acknowledgment.
    #[cfg(any(debug_assertions, feature = "devtools"))]
    pub(super) viewport_scene: Cell<Option<(u64, bool)>>,
    #[cfg(any(debug_assertions, feature = "devtools"))]
    pub(super) context_menu_scene: Cell<bool>,
}

impl RenderThrottleState {
    fn new(now: Instant) -> Self {
        Self {
            last_render_sec: -1,
            last_render_bar_px: -1,
            last_render_cache_px: -1,
            last_cache_tick: now,
            last_bar_tick: now,
            #[cfg(any(debug_assertions, feature = "devtools", test))]
            render_count: Cell::new(0),
            still_scheduled: Cell::new(false),
            #[cfg(any(debug_assertions, feature = "devtools"))]
            viewport_scene: Cell::new(None),
            #[cfg(any(debug_assertions, feature = "devtools"))]
            context_menu_scene: Cell::new(false),
        }
    }

    pub(in crate::ui) fn reset(&mut self) {
        self.last_render_sec = -1;
        self.last_render_bar_px = -1;
        self.last_render_cache_px = -1;
        self.still_scheduled.set(false);
    }

    pub(in crate::ui) fn claim_still_redraw(&self) -> bool {
        !self.still_scheduled.replace(true)
    }

    pub(in crate::ui) fn record_render(&self) {
        #[cfg(any(debug_assertions, feature = "devtools"))]
        self.viewport_scene.set(None);
        #[cfg(any(debug_assertions, feature = "devtools", test))]
        self.render_count
            .set(self.render_count.get().saturating_add(1));
    }

    #[cfg(any(debug_assertions, feature = "devtools", test))]
    pub(in crate::ui) fn render_count(&self) -> u64 {
        self.render_count.get()
    }

    pub(in crate::ui) fn should_repaint_position(
        &mut self,
        sec: i64,
        bar_px: i32,
        now: Instant,
        min_interval: Duration,
    ) -> bool {
        let sec_changed = sec != self.last_render_sec;
        let bar_moved = bar_px != self.last_render_bar_px
            && now.saturating_duration_since(self.last_bar_tick) >= min_interval;
        if sec_changed || bar_moved {
            self.last_render_sec = sec;
            self.last_render_bar_px = bar_px;
            self.last_bar_tick = now;
            true
        } else {
            false
        }
    }

    pub(in crate::ui) fn should_repaint_cache(
        &mut self,
        cache_px: i32,
        now: Instant,
        min_interval: Duration,
    ) -> bool {
        if cache_px != self.last_render_cache_px
            && now.saturating_duration_since(self.last_cache_tick) >= min_interval
        {
            self.last_render_cache_px = cache_px;
            self.last_cache_tick = now;
            true
        } else {
            false
        }
    }
}

/// Window chrome state: fullscreen & Floating visibility, hover hotzones, scrub state,
/// window geometry state machine, feedback banners, and render throttling.
pub(super) struct WindowChromeState {
    pub(super) probes: LayoutProbes,
    pub(super) scrub: ScrubState,
    pub(in crate::ui) geometry: WindowGeometryState,
    pub(in crate::ui) feedback: FeedbackState,
    pub(in crate::ui) render: RenderThrottleState,
    pub(in crate::ui) cached_shell_config: EffectiveShellConfig,
    pub(super) dock_revealed: bool,
    pub(super) cursor_visible: bool,
    pub(super) titlebar_hover: bool,
    pub(super) show_remaining: bool,
    pub(super) last_cursor_activity: Instant,
    hide_seq: u64,
    hide_task: Option<(Instant, gpui::Task<()>)>,
    pub(super) edge_hover_dwell: EdgeHoverDwell,
    pub(super) edge_hover_dwell_task: Option<gpui::Task<()>>,
    pub(in crate::ui) display_move_task: Option<gpui::Task<()>>,
    /// Operator display that initiated cross-screen fullscreen presentation (#324).
    pub(in crate::ui) presenter_origin_display: Option<gpui::DisplayId>,
    /// 1-based audience display number shown in the Presenter Control Window badge.
    pub(in crate::ui) presenter_target_display_num: Option<usize>,
    pub(super) mouse_pos: Option<Point<Pixels>>,
    pub(super) last_pointer_pos: Option<Point<Pixels>>,
    #[cfg(any(debug_assertions, feature = "devtools"))]
    pub(in crate::ui) synth_pointer_active: bool,
    pub(super) pending_focus_reconcile: bool,
    pub(in crate::ui) floating_panel_overlay_mounted: Cell<bool>,
    pub(in crate::ui) panel_confirmation_mounted: Cell<bool>,
    pub(in crate::ui) last_viewport_w: f32,
    pub(in crate::ui) last_viewport_h: f32,
}

impl WindowChromeState {
    pub(super) fn new(
        now: Instant,
        initial_scale: f64,
        initial_window: InitialWindowState,
        has_saved_size: bool,
        initial_shell_config: EffectiveShellConfig,
    ) -> Self {
        let last_viewport_w = if initial_window.size.0.is_finite() && initial_window.size.0 > 0. {
            initial_window.size.0
        } else {
            DEFAULT_WINDOW_SIZE.0
        };
        let last_viewport_h = if initial_window.size.1.is_finite() && initial_window.size.1 > 0. {
            initial_window.size.1
        } else {
            DEFAULT_WINDOW_SIZE.1
        };
        Self {
            probes: LayoutProbes::default(),
            scrub: ScrubState::default(),
            geometry: WindowGeometryState::new(initial_scale, initial_window, has_saved_size),
            feedback: FeedbackState::default(),
            render: RenderThrottleState::new(now),
            cached_shell_config: initial_shell_config,
            dock_revealed: false,
            cursor_visible: true,
            titlebar_hover: false,
            show_remaining: false,
            last_cursor_activity: now,
            hide_seq: 0,
            hide_task: None,
            edge_hover_dwell: EdgeHoverDwell::default(),
            edge_hover_dwell_task: None,
            display_move_task: None,
            presenter_origin_display: None,
            presenter_target_display_num: None,
            mouse_pos: None,
            last_pointer_pos: None,
            #[cfg(any(debug_assertions, feature = "devtools"))]
            synth_pointer_active: false,
            pending_focus_reconcile: false,
            floating_panel_overlay_mounted: Cell::new(false),
            panel_confirmation_mounted: Cell::new(false),
            last_viewport_w,
            last_viewport_h,
        }
    }

    fn reset_pointer_visibility(&mut self) -> bool {
        let changed = self.titlebar_hover || !self.cursor_visible;
        self.titlebar_hover = false;
        self.cursor_visible = true;
        changed
    }

    fn hide_deadline(&self) -> Option<Instant> {
        let (deadline, task) = self.hide_task.as_ref()?;
        // An unsuccessful window update ends the task without running hide_check.
        (!task.is_ready()).then_some(*deadline)
    }

    /// Returns `true` while a chrome/cursor auto-hide polling task is actively scheduled.
    pub(in crate::ui) fn is_hide_armed(&self) -> bool {
        self.hide_deadline().is_some()
    }

    /// Disarms the chrome/cursor auto-hide polling task and invalidates any in-flight tick.
    pub(in crate::ui) fn cancel_chrome_hide(&mut self) {
        self.hide_seq = self.hide_seq.wrapping_add(1);
        self.hide_task = None;
    }

    /// Cancels any pending windowed edge-hover dwell timer and invalidates its token.
    pub(in crate::ui) fn cancel_edge_hover_dwell(&mut self) {
        let _ = self.edge_hover_dwell.cancel();
        self.edge_hover_dwell_task = None;
    }
}

impl WindowShell {
    #[inline]
    pub(in crate::ui) fn is_fullscreen(&self) -> bool {
        self.chrome.geometry.is_fullscreen()
    }

    pub(super) fn popover_anchor(&self, kind: PopoverKind) -> Option<Bounds<Pixels>> {
        self.chrome.probes.popover_anchor(kind)
    }

    pub(super) fn toggle_popover(
        &mut self,
        kind: PopoverKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.overlays.popover != Some(kind) && !self.can_open_anchored_menu() {
            return;
        }
        self.overlays.toggle_popover(kind);
        self.reconcile_input_focus(window, cx);
        match self.overlays.popover {
            Some(PopoverKind::Presets) => {
                self.wake_cursor(cx);
                if self.popover_anchor(PopoverKind::Presets).is_none()
                    && self.show_overlay_titlebar()
                {
                    let weak = cx.weak_entity();
                    window.on_next_frame(move |_, cx| {
                        let _ = weak.update(cx, |this, cx| {
                            if this.overlays.popover == Some(PopoverKind::Presets) {
                                this.notify_ui(cx);
                            }
                        });
                    });
                }
            }
            Some(_) => self.reveal_dock(cx),
            None => {
                self.reconcile_dock_hover(window, cx);
                self.wake_cursor(cx);
            }
        }
        self.notify_ui(cx);
    }

    pub(super) fn close_overlays(&mut self, cx: &mut Context<Self>) {
        self.close_all_overlays(None, cx);
        self.clear_plugin_slider_drag();
        self.catalog_ui.sidebar_kb_active = false;
        self.catalog_ui.source_tab_dropdown_open = false;
        self.sync_view_timer(cx);
        self.touch_dock_if_visible(cx);
        self.notify_ui(cx);
    }

    pub(in crate::ui) fn dock_held_by_interaction(&self) -> bool {
        self.overlays
            .popover
            .is_some_and(|p| p != PopoverKind::Presets)
            || self.chrome.scrub.seeking
            || self.chrome.scrub.dragging_volume
            || self.plugin_ui.active_slider_drag.is_some()
    }

    /// Returns whether the current window and media playback state allows cursor auto-hide.
    pub(in crate::ui) fn cursor_auto_hide_eligible(&self) -> bool {
        let view = self.playback_view();
        CursorAutoHideEligibility {
            fullscreen: self.is_fullscreen(),
            media_kind: view.kind(),
            video_actively_playing: view.kind() == Some(Kind::Video)
                && view.is_actively_playing()
                && !view.is_failed()
                && !self.media_load_pending(),
            gallery_open: self.gallery_open(),
            custom_workbench_active: self.app.active_custom_workbench().is_some(),
            viewport_hidden_for_workbench: self.active().is_hidden_for_workbench(),
        }
        .is_eligible()
    }

    /// True when the mouse cursor should remain visible (either auto-hide is ineligible
    /// for the current window/playback state, or the idle delay has not hidden it).
    pub(in crate::ui) fn cursor_shown(&self) -> bool {
        !self.cursor_auto_hide_eligible() || self.chrome.cursor_visible
    }

    pub(super) fn cursor_hide_guard_state(
        &self,
        window: &Window,
        cx: &App,
    ) -> CursorHideGuardState {
        CursorHideGuardState {
            window_active: window.is_window_active(),
            window_visible: window.is_visible(),
            window_resizing: platform::is_window_resizing(window),
            has_top_overlay: self.top_overlay_layer().is_some(),
            has_panel_confirmation: self.chrome.panel_confirmation_mounted.get(),
            has_floating_panel_overlay: self.chrome.floating_panel_overlay_mounted.get(),
            dir_popup_open: self.overlays.dir_popup.is_open(),
            edge_hover_dwell_pending: self.chrome.edge_hover_dwell.is_pending(),
            active_pointer_drag: self.active_pointer_drag().is_some(),
            pending_win_drag: self.active().pending_win_drag_origin.is_some(),
            active_file_or_url_drop: cx.has_active_drag() || self.url_drop_hover,
            any_input_focused: self.text_inputs.is_any_focused(window),
            source_tab_dropdown_open: self.catalog_ui.source_tab_dropdown_open,
        }
    }

    pub(super) fn pointer_is_inside_window(&self, window: &Window) -> bool {
        #[cfg(any(debug_assertions, feature = "devtools"))]
        let synth = self.chrome.synth_pointer_active;
        #[cfg(not(any(debug_assertions, feature = "devtools")))]
        let synth = false;
        synth || platform::is_cursor_inside_window(window)
    }

    pub(super) fn live_pointer_position(
        &self,
        window: &Window,
        pointer_inside: bool,
    ) -> Option<Point<Pixels>> {
        #[cfg(any(debug_assertions, feature = "devtools"))]
        if self.chrome.synth_pointer_active {
            return self.chrome.mouse_pos;
        }
        if !pointer_inside {
            return None;
        }
        Some(window.mouse_position())
    }

    pub(in crate::ui) fn pointer_near_portrait_rail(&self, window: &Window) -> bool {
        let viewport = window.viewport_size();
        self.chrome.mouse_pos.is_some_and(|pos| {
            Bounds::new(Point::default(), viewport).contains(&pos)
                && pos.x >= viewport.width * (2. / 3.)
        })
    }

    pub(super) fn cursor_pointer_zone(
        &self,
        window: &Window,
        cx: &App,
        pointer_inside: bool,
        pointer_pos: Option<Point<Pixels>>,
    ) -> CursorPointerZoneInput {
        let over_dock = pointer_pos.is_some_and(|p| {
            [
                self.chrome.probes.dock_bounds.get(),
                self.chrome.probes.portrait_rail.get(),
            ]
            .into_iter()
            .flatten()
            .any(|b| b.contains(&p))
        });
        let over_filmstrip = match (pointer_pos, self.chrome.probes.filmstrip_bounds.get()) {
            (Some(p), Some(b)) => b.contains(&p),
            _ => false,
        };
        let over_info = self.overlays.info_open
            && match (pointer_pos, self.chrome.probes.info_bounds.get()) {
                (Some(p), Some(b)) => b.contains(&p),
                _ => false,
            };
        let holding_overlay_dock = self.chrome.dock_revealed
            && !self.dock_is_flow_docked()
            && !self.has_blocking_overlay()
            && pointer_pos.is_some_and(|pos| {
                self.pointer_in_dock_reveal_zone(pos, window.viewport_size(), ThemeTokens::of(cx))
            });
        CursorPointerZoneInput {
            fullscreen: self.is_fullscreen(),
            normal_window: is_normal_window(window),
            pointer_inside_window: pointer_inside,
            pointer_pos,
            viewport_size: window.viewport_size(),
            video_rect: self.active().probe.get().rect.map(|r| r.0),
            titlebar_hover: self.chrome.titlebar_hover,
            show_overlay_titlebar: self.show_overlay_titlebar(),
            over_dock,
            holding_overlay_dock,
            over_filmstrip,
            over_info,
        }
    }

    /// Single-source-of-truth decision for whether the OS cursor should currently be hidden.
    /// Used identically by `IrisWindow::render` and layout-reconciliation guards.
    pub(in crate::ui) fn should_hide_os_cursor(&self, window: &Window, cx: &App) -> bool {
        if self.cursor_shown() {
            return false;
        }
        // Always verify live OS cursor containment before hiding the real system cursor.
        let pointer_inside = platform::is_cursor_inside_window(window);
        if !pointer_inside {
            return false;
        }
        if self
            .cursor_hide_guard_state(window, cx)
            .blocked_step()
            .is_some()
        {
            return false;
        }
        let pointer_pos = self.live_pointer_position(window, pointer_inside);
        pointer_allows_cursor_hide(self.cursor_pointer_zone(
            window,
            cx,
            pointer_inside,
            pointer_pos,
        ))
    }

    pub(super) fn pointer_in_cursor_hide_zone(
        &self,
        pos: Point<Pixels>,
        window: &Window,
        cx: &App,
    ) -> bool {
        pointer_allows_cursor_hide(self.cursor_pointer_zone(window, cx, true, Some(pos)))
    }

    /// True when the fullscreen filename chip at the top corner should be rendered
    /// (the overlay header already contains the filename and media info).
    pub(in crate::ui) fn fullscreen_name_chip_visible(&self) -> bool {
        self.is_fullscreen()
            && (self.chrome.dock_revealed || self.chrome.titlebar_hover)
            && !self.show_overlay_titlebar()
            && (self.playback_view().current().is_some()
                || self.playback_view().current_title().is_some())
    }

    pub(super) fn pointer_in_dock_reveal_zone(
        &self,
        pos: Point<Pixels>,
        viewport: Size<Pixels>,
        t: ThemeTokens,
    ) -> bool {
        let pres = self.shell_presentation();
        if pres.dock != DockState::Overlay {
            return false;
        }
        let excluded_sidebar_w = if self.sidebar_is_visible() {
            self.effective_sidebar_width_for(
                f32::from(viewport.width),
                self.floating_sidebar_open(),
            )
        } else {
            0.
        };
        pointer_in_dock_reveal_zone(DockRevealZoneInput {
            pos,
            viewport,
            dock_h: self.effective_dock_height(t),
            floating_bottom_gap: pres.floating_dock.margin_bottom,
            dock_bounds: self
                .chrome
                .dock_revealed
                .then(|| self.chrome.probes.dock_bounds.get())
                .flatten(),
            filmstrip_bounds: self
                .photo_filmstrip_visible()
                .then(|| self.chrome.probes.filmstrip_bounds.get())
                .flatten(),
            sidebar_side: self.settings().directory_side,
            excluded_sidebar_w,
        })
    }

    /// True when the bottom photo thumbnail filmstrip is currently rendered inside `#video`.
    pub(in crate::ui) fn photo_filmstrip_visible(&self) -> bool {
        !self.gallery_open()
            && !self.page_open()
            && self.settings().photo_filmstrip
            && self.dock_is_visible()
            && self.photo_filmstrip_available()
    }

    pub(in crate::ui) fn info_label(&self) -> &'static str {
        let loc = self.ui_locale();
        if self.playback_view().kind() == Some(Kind::Photo) {
            loc.pick("照片详情", "Photo Details")
        } else {
            super::strings::chrome::media_info_label(loc)
        }
    }

    pub(in crate::ui) fn active_video_display_size(&self) -> Option<(f32, f32)> {
        let session = self.playback_view();
        if session.kind() != Some(Kind::Video) {
            return None;
        }
        let st = session.state();
        effective_video_display_size(st.video_size, st.rotation)
    }

    fn fit_video_key(&self, (vw, vh): (f32, f32)) -> (u64, u32, u32) {
        (
            self.playback().load_generation(),
            vw.round().max(1.0) as u32,
            vh.round().max(1.0) as u32,
        )
    }

    fn active_video_with_key(&self) -> Option<ActiveVideoFit> {
        // A pending load can still display its predecessor's video dimensions.
        if self.media_load_pending() || self.playback_view().is_failed() {
            return None;
        }
        self.active_video_display_size().map(|size| ActiveVideoFit {
            size,
            key: self.fit_video_key(size),
        })
    }

    fn loaded_video_generation(&self) -> Option<u64> {
        let session = self.playback_view();
        (!self.media_load_pending()
            && session.kind() == Some(Kind::Video)
            && !session.is_failed()
            && (session.is_loaded() || self.active_video_display_size().is_some()))
        .then(|| self.playback().load_generation())
    }

    pub(in crate::ui) fn active_music_cover_display_size(&self) -> Option<(f32, f32)> {
        let cover = self.active_audio_cover()?;
        let (w, h) = cover.display_size;
        (w > 0 && h > 0).then_some((w as f32, h as f32))
    }

    fn active_music_cover_with_key(&self) -> Option<ActiveVideoFit> {
        self.active_music_cover_display_size()
            .map(|size| ActiveVideoFit {
                size,
                key: self.fit_video_key(size),
            })
    }

    /// Fit-to-Video pauses automatically while the docked sidebar is open so browsing feeds
    /// never teleports the OS window or sidebar under the pointer; closing the sidebar resumes it.
    #[inline]
    fn fit_window_to_video_active(&self) -> bool {
        self.effective_shell_config().fit_window_to_video
            && !self.panels_reserve_space()
            && self.app.active_custom_workbench().is_none()
    }

    #[inline]
    fn music_fit_window_active(&self) -> bool {
        self.effective_shell_config().music_fit_window
            && !self.panels_reserve_space()
            && self.app.active_custom_workbench().is_none()
    }

    fn fit_insets_resolver(&self, cx: &App) -> impl Fn(f32, f32) -> (f32, f32) + use<> {
        let shell = self.effective_shell_config();
        let fs = self.is_fullscreen();
        let has_media = self.playback_view().kind().is_some();
        let custom_workbench = self.app.active_custom_workbench().is_some();
        let t = ThemeTokens::of(cx);
        let titlebar_h = f32::from(t.titlebar_h);
        let dock_h = self.effective_dock_height(t);
        let reserved = self.panel_insets_resolver();
        move |w, h| {
            let insets = reserved(w, h);
            let sidebar_w = insets.left + insets.right;
            let occupied = sidebar_w > 0. || insets.top + insets.bottom > 0.;
            let pres =
                shell::resolve_shell_presentation(shell, fs, has_media, occupied, custom_workbench);
            let (width, height) =
                shell::compute_fit_chrome_insets(pres, occupied, sidebar_w, titlebar_h, dock_h);
            (width, height + insets.top + insets.bottom)
        }
    }

    fn fit_chrome_insets(&self, window: &Window, cx: &App) -> (f32, f32) {
        let size = window.viewport_size();
        self.fit_insets_resolver(cx)(size.width.into(), size.height.into())
    }

    pub(in crate::ui) fn frameless_video_generation(&self) -> Option<u64> {
        let view = self.playback_view();
        (self.effective_shell_config().frame == iris_core::settings::WindowFrame::Frameless
            && !self.page_open()
            && view.kind() == Some(Kind::Video)
            && !view.is_failed()
            && !self.media_load_pending())
        .then(|| self.playback().load_generation())
    }

    pub(in crate::ui) fn schedule_sync_window_fit(&self, cx: &mut Context<Self>) {
        self.defer_on_player_window(cx, |this, window, cx| {
            this.sync_window_fit(window, cx);
        });
    }

    pub(super) fn zoom_by_key(&mut self, delta: f64, window: &mut Window, cx: &mut Context<Self>) {
        if self.fit_window_to_video_active()
            && is_normal_window(window)
            && self.active_video_display_size().is_some()
        {
            self.resize_video_window(VideoScale::Relative(delta.exp2() as f32), window, cx);
        } else {
            self.zoom_at(delta, None, cx);
        }
    }

    pub(in crate::ui) fn resizable_video_size(&self, window: &Window) -> Option<(f32, f32)> {
        if self.is_portrait_window()
            || !is_normal_window(window)
            || self.app.active_custom_workbench().is_some()
            || self.document_viewer.is_open()
            || self.media_load_pending()
            || self.photo_open_failed()
            || self.playback_view().is_failed()
        {
            return None;
        }
        self.active_video_display_size()
    }

    pub(in crate::ui) fn resize_video_window(
        &mut self,
        scale: VideoScale,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(video) = self.active_video_with_key() else {
            return;
        };
        self.on_player_window(Some(window), cx, move |this, window, cx| {
            if this.shutdown.is_done()
                || this.playback().load_generation() != video.key.0
                || this.resizable_video_size(window) != Some(video.size)
            {
                return;
            }
            let work = this
                .chrome
                .geometry
                .effective_windowed_display(
                    active_display_work_bounds(window, cx),
                    false,
                    Instant::now(),
                )
                .usable_work_rect();
            let current = bounds_to_window_rect(window.bounds());
            let insets = this.fit_insets_resolver(cx);
            let target = video_window_target(
                scale,
                video.size,
                window.scale_factor(),
                work,
                current,
                &insets,
            );
            this.fit_image(cx);
            let enabled = this.fit_window_to_video_active();
            let plan = this.chrome.geometry.plan_video_scale(
                current,
                target,
                insets(target.w, target.h),
                enabled,
                video,
            );
            this.apply_window_fit_plan(plan, window, cx);
        });
    }

    pub(in crate::ui) fn apply_preset_window_resize(
        &mut self,
        desired: (f32, f32),
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        self.apply_window_resize_with_min(desired, MIN_WINDOW_SIZE, window, cx);
    }

    /// Restores a saved normal-window size strictly when the live window is neither
    /// fullscreen nor maximized. When `window` is `None`, defers to the live `Window`
    /// and checks `is_normal_window` there instead of assuming `true`.
    pub(in crate::ui) fn restore_normal_window_size(
        &mut self,
        desired: (f32, f32),
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        let clamped = (
            desired.0.max(MIN_WINDOW_SIZE.0),
            desired.1.max(MIN_WINDOW_SIZE.1),
        );
        let window = window.filter(|w| self.is_player_window(w));
        match plan_normal_window_resize(window.as_deref().map(is_normal_window)) {
            NormalWindowResizePlan::ApplyNow => {
                self.apply_preset_window_resize(clamped, window, cx);
            }
            NormalWindowResizePlan::Skip => {}
            NormalWindowResizePlan::DeferCheckLiveWindow => {
                self.on_player_window(None, cx, move |this, window, cx| {
                    if is_normal_window(window) {
                        this.apply_preset_window_resize(clamped, Some(window), cx);
                    }
                });
            }
        }
    }

    pub(in crate::ui) fn apply_window_resize_with_min(
        &mut self,
        desired: (f32, f32),
        min_size: (f32, f32),
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        let min_w = min_size.0.max(1.0);
        let min_h = min_size.1.max(1.0);
        if !desired.0.is_finite()
            || !desired.1.is_finite()
            || desired.0 < min_w
            || desired.1 < min_h
        {
            return;
        }
        let Some(window) = window.filter(|w| self.is_player_window(w)) else {
            self.on_player_window(None, cx, move |this, window, cx| {
                this.apply_window_resize_with_min(desired, min_size, Some(window), cx);
            });
            return;
        };
        let fs = window.is_fullscreen();
        let max = is_window_maximized(window);
        let input = PresetResizeInput {
            desired,
            fullscreen: fs,
            maximized: max,
            bounds: bounds_to_window_rect(window.bounds()),
            raw_display: active_display_work_bounds(window, cx),
            fit_enabled: self.fit_window_to_video_active(),
            active_video: self.active_video_with_key(),
            chrome_insets: self.fit_chrome_insets(window, cx),
        };
        let plan =
            self.chrome
                .geometry
                .plan_window_resize_with_min(input, (min_w, min_h), Instant::now());
        self.apply_window_fit_plan(plan, window, cx);
    }

    pub(super) fn record_windowed_display(&mut self, window: &Window, cx: &App) {
        self.chrome.geometry.record_windowed_display(
            window.is_fullscreen(),
            || active_display_work_bounds(window, cx),
            Instant::now(),
        );
    }

    pub(in crate::ui) fn is_portrait_window(&self) -> bool {
        self.chrome.geometry.portrait_restore().is_some()
    }

    pub(in crate::ui) fn portrait_label(&self) -> &'static str {
        if self.is_portrait_window() {
            self.ui_locale().pick("还原窗口", "Restore Window")
        } else {
            self.ui_locale().pick("竖屏小窗", "Portrait Window")
        }
    }

    pub(in crate::ui) fn set_portrait_window(
        &mut self,
        enabled: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if enabled == self.is_portrait_window() || self.has_active_modal() {
            return;
        }
        self.overlays.close_menus();
        let loc = self.ui_locale();
        if !is_normal_window(window) || platform::is_window_resizing(window) {
            self.show_toast(
                loc.pick("请先回到普通窗口", "Return to a normal window first"),
                cx,
            );
            return;
        }
        if enabled {
            if self.app.active_custom_workbench().is_some()
                || self.page_open()
                || self.playback_view().kind() != Some(Kind::Video)
            {
                self.show_toast(
                    loc.pick("请先在播放器中打开视频", "Open a video in the player first"),
                    cx,
                );
                return;
            }
            let Some(target) = self.chrome.geometry.enter_portrait(
                bounds_to_window_rect(window.bounds()),
                active_display_work_bounds(window, cx).visible_work_rect(),
            ) else {
                self.show_toast(loc.pick("当前屏幕空间不足", "Not enough screen space"), cx);
                return;
            };
            self.cancel_all_pointer_drags(cx);
            self.overlays.dir_popup = super::state::DirectoryPopup::Hidden;
            self.on_sidebar_hidden(Some(window), cx);
            self.catalog_ui.sidebar_kb_active = false;
            self.schedule_set_window_bounds(window, BoundsRequest::Explicit(target), cx);
            self.reveal_dock(cx);
        } else {
            self.restore_portrait_window(window, cx);
        }
        self.reconcile_input_focus(window, cx);
        self.sync_view_timer(cx);
        self.sync_viewport_effects(cx);
        self.wake_cursor(cx);
        self.notify_ui(cx);
    }

    pub(in crate::ui) fn restore_portrait_window(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let Some(mut restore) = self.chrome.geometry.leave_portrait() else {
            return;
        };
        self.overlays.dir_popup = super::state::DirectoryPopup::Hidden;
        self.panels.portrait_panel = None;
        if window.is_fullscreen() {
            platform::exit_fullscreen_unmaximized(window);
            return;
        }
        let work = active_display_work_bounds(window, cx).usable_work_rect();
        restore.w = restore.w.min(work.w);
        restore.h = restore.h.min(work.h);
        restore.x = restore
            .x
            .clamp(work.x, work.x + (work.w - restore.w).max(0.));
        restore.y = restore
            .y
            .clamp(work.y, work.y + (work.h - restore.h).max(0.));
        let (_, chrome_h) = self.fit_insets_resolver(cx)(restore.w, restore.h);
        self.chrome.geometry.restored_portrait_bounds(
            self.active_video_with_key(),
            self.loaded_video_generation(),
            chrome_h,
            self.fit_window_to_video_active(),
        );
        self.schedule_set_window_bounds(window, BoundsRequest::Explicit(restore), cx);
        self.notify_ui(cx);
    }

    pub(in crate::ui) fn sync_window_fit(&mut self, window: &Window, cx: &mut Context<Self>) {
        if self.is_portrait_window()
            && is_normal_window(window)
            && !self.media_load_pending()
            && matches!(self.playback_view().kind(), Some(Kind::Audio | Kind::Photo))
        {
            self.restore_portrait_window(window, cx);
            return;
        }
        // Native live resizing owns each intermediate frame. A fit-to-video
        // correction would compete with AppKit/Win32 while the border is still
        // moving, so wait for the settled resize event before planning bounds.
        if platform::is_window_resizing(window) {
            self.schedule_sync_window_fit_after_resize(cx);
            return;
        }
        self.chrome.geometry.clear_resize_settle_task();
        let fs = window.is_fullscreen();
        if !fs && let Some(request) = self.chrome.geometry.take_unscheduled_bounds() {
            self.schedule_set_window_bounds(window, request, cx);
            return;
        }
        let max = is_window_maximized(window);
        let insets = self.fit_insets_resolver(cx);
        let size = window.viewport_size();
        let input = WindowFitInput {
            enabled: self.fit_window_to_video_active(),
            fullscreen: fs,
            maximized: max,
            resizing_sidebar: self.panels.drag.is_some(),
            chrome_insets: insets(size.width.into(), size.height.into()),
            active_video: self.active_video_with_key(),
            music: MusicCoverFitInput {
                setting_enabled: self.effective_shell_config().music_fit_window,
                paused_for_layout: self.panels_reserve_space()
                    || self.app.active_custom_workbench().is_some(),
                cover: self.active_music_cover_with_key(),
            },
            actual_bounds: bounds_to_window_rect(window.bounds()),
        };
        let open_input = OpenWindowSizeInput {
            preference: self.settings().open_window_size,
            loaded_video_generation: self.loaded_video_generation(),
            backing_scale: window.scale_factor(),
            preset_owns_window_size: self.app.workbench().preset_owns_window_size(),
            custom_workbench: self.app.active_custom_workbench().is_some(),
        };
        let plan = match self.chrome.geometry.plan_open_window_size(
            open_input,
            input,
            || active_display_work_bounds(window, cx),
            &insets,
            Instant::now(),
        ) {
            OpenWindowSizePlan::Continue => {
                let generation = self.frameless_video_generation();
                let snap = self.chrome.geometry.video_snap_ready(generation, input);
                self.chrome.geometry.plan_window_fit(
                    input,
                    || active_display_work_bounds(window, cx),
                    if snap { Some(&insets) } else { None },
                    Instant::now(),
                )
            }
            OpenWindowSizePlan::Handled(plan) => plan,
            OpenWindowSizePlan::EnterFullscreen {
                generation,
                aspect_lock,
            } => {
                if let Some(lock) = aspect_lock {
                    platform::sync_window_aspect_lock(window, lock);
                }
                self.schedule_enter_fullscreen_for_open(generation, cx);
                return;
            }
        };
        self.apply_window_fit_plan(plan, window, cx);
    }

    fn apply_window_fit_plan(
        &mut self,
        plan: WindowFitPlan,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(lock) = plan.aspect_lock {
            platform::sync_window_aspect_lock(window, lock);
        }
        if let Some(target) = plan.schedule_bounds {
            self.schedule_set_window_bounds(window, target, cx);
        }
    }

    fn schedule_enter_fullscreen_for_open(&mut self, generation: u64, cx: &mut Context<Self>) {
        self.on_player_window(None, cx, move |this, window, cx| {
            if this.loaded_video_generation() != Some(generation)
                || this.settings().open_window_size != OpenWindowSize::Fullscreen
                || this.app.workbench().preset_owns_window_size()
                || this.app.active_custom_workbench().is_some()
                || window.is_fullscreen()
                || this.chrome.geometry.is_pending_startup_fullscreen()
            {
                return;
            }
            this.overlays.close_menus();
            if this.chrome.geometry.prepare_manual_fullscreen_toggle(false) {
                this.record_windowed_display(window, cx);
                platform::sync_window_aspect_lock(window, None);
            }
            platform::toggle_fullscreen(window, this.always_on_top_target());
        });
    }

    /// Retries Fit-to-Video after native live resize ends. On both platforms the
    /// final layout callback can run while the native resize flag is still set,
    /// leaving the last correction without a later bounds notification.
    fn schedule_sync_window_fit_after_resize(&mut self, cx: &mut Context<Self>) {
        if self.chrome.geometry.has_resize_settle_task() {
            return;
        }
        let task =
            self.spawn_timer_on_player_window(Duration::from_millis(32), cx, |this, window, cx| {
                this.chrome.geometry.clear_resize_settle_task();
                this.sync_window_fit(window, cx);
            });
        self.chrome.geometry.set_resize_settle_task(task);
    }

    fn active_aspect_settle_media(&self) -> Option<ActiveVideoFit> {
        if self.shutdown.is_done() || self.media_load_pending() || self.playback_view().is_failed()
        {
            return None;
        }
        self.active_video_with_key()
            .filter(|_| self.fit_window_to_video_active())
            .or_else(|| {
                self.active_music_cover_with_key()
                    .filter(|_| self.music_fit_window_active())
            })
    }

    /// On macOS, when non-zero chrome insets (docked sidebar or docked titlebar/dock) prevent
    /// locking `NSWindow.contentAspectRatio` directly, gently snaps the window height to eliminate
    /// black bars shortly after an interactive drag resize finishes.
    pub(in crate::ui) fn schedule_macos_chrome_aspect_settle(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if !platform::IS_MACOS {
            return;
        }
        let (chrome_w, chrome_h) = self.fit_chrome_insets(window, cx);
        self.chrome.geometry.clear_settle_task();
        let Some(media) = self.active_aspect_settle_media() else {
            return;
        };
        if !is_normal_window(window) || (chrome_w <= 0.5 && chrome_h <= 0.5) {
            return;
        }
        let task = self.spawn_timer_on_player_window(
            Duration::from_millis(140),
            cx,
            move |this, window, cx| {
                this.chrome.geometry.clear_settle_task();
                if !is_normal_window(window)
                    || this.panels.drag.is_some()
                    || this.active_aspect_settle_media() != Some(media)
                {
                    return;
                }
                let video = media.size;
                let (cw, ch) = this.fit_chrome_insets(window, cx);
                if cw <= 0.5 && ch <= 0.5 {
                    return;
                }
                let current = bounds_to_window_rect(window.bounds());
                if !rect_has_positive_geometry(current) {
                    return;
                }
                let raw = active_display_work_bounds(window, cx);
                let work = this
                    .chrome
                    .geometry
                    .effective_windowed_display(raw, false, Instant::now())
                    .usable_work_rect();
                let cur_vw = (current.w - cw).max(1.0);
                let cur_vh_actual = (current.h - ch).max(1.0);
                if aspect_within_deadband((cur_vw, cur_vh_actual), video, FIT_ASPECT_DEADBAND) {
                    return;
                }
                let cur_vh = (cur_vw / (video.0 / video.1)).max(1.0);
                let target = compute_fitted_window_rect(
                    video,
                    Some((cur_vw, cur_vh)),
                    (cw, ch),
                    work,
                    MIN_WINDOW_SIZE,
                    WindowFitAnchor::KeepCenter(current),
                );
                if !rect_approx_eq_within(current, target, 1.0) {
                    this.schedule_set_window_bounds(
                        window,
                        BoundsRequest::Media(target, media.key),
                        cx,
                    );
                }
            },
        );
        self.chrome.geometry.set_settle_task(task);
    }

    fn bounds_apply_input(&self, window: &Window, cx: &App) -> Option<BoundsApplyInput> {
        if self.shutdown.is_done() {
            return None;
        }
        let generation = (!self.media_load_pending()).then(|| self.playback().load_generation());
        let media = if generation.is_none() || self.playback_view().is_failed() {
            None
        } else {
            self.active_video_with_key().or_else(|| {
                self.active_music_cover_with_key()
                    .filter(|_| self.music_fit_window_active())
            })
        };
        Some(BoundsApplyInput {
            frame: self.window_snapshot_input(window, cx),
            generation,
            media,
            scale: window.scale_factor(),
            dragging: self.panels.drag.is_some() || platform::is_window_resizing(window),
        })
    }

    fn schedule_set_window_bounds(
        &mut self,
        window: &Window,
        request: BoundsRequest,
        cx: &mut Context<Self>,
    ) {
        // Native live resize owns every intermediate frame. A fit-to-video task
        // queued before the gesture can otherwise snap the border while GPUI is
        // still laying out the old viewport, leaving the native video surface
        // one frame behind the shell.
        let Some(source) = self
            .bounds_apply_input(window, cx)
            .filter(|input| !input.dragging)
        else {
            self.chrome.geometry.cancel_pending_bounds_apply();
            return;
        };
        let target = request.rect();
        let Some(apply) =
            platform::prepare_set_window_bounds(window, target.x, target.y, target.w, target.h)
        else {
            self.chrome.geometry.cancel_pending_bounds_apply();
            return;
        };
        let seq = self.chrome.geometry.register_bounds_apply_target(request);
        let window_handle = self.window_handle;
        let task = cx.spawn(async move |this, cx| {
            // Validate against this live window just before escaping the GPUI
            // borrow. A media or input change need not have run its fit pass yet.
            let should_apply = window_handle
                .update(cx, |_, window, app| {
                    this.update(app, |this, cx| {
                        if !this.chrome.geometry.claim_bounds_apply(seq) {
                            return false;
                        }
                        if !source.can_apply(request, this.bounds_apply_input(window, cx)) {
                            this.chrome.geometry.cancel_pending_bounds_apply();
                            return false;
                        }
                        if this.chrome.geometry.begin_bounds_apply(Instant::now(), platform::IS_MACOS) {
                            platform::sync_window_aspect_lock(window, None);
                        }
                        true
                    }).unwrap_or(false)
                })
                .unwrap_or(false);
            if !should_apply {
                return;
            }
            apply();
            let _ = window_handle.update(cx, |_, window, app| {
                let _ = this.update(app, |this, cx| {
                    let observed = source.receipt(request, this.bounds_apply_input(window, cx));
                    let result = this.chrome.geometry.finish_bounds_apply_task(seq, target, observed);
                    match result {
                        BoundsCompletion::Superseded => return,
                        BoundsCompletion::Unconfirmed => {
                            log::debug!("window bounds seq={seq} not confirmed, no retry");
                            return;
                        }
                        BoundsCompletion::Recovered => {
                            log::debug!("window bounds seq={seq} confirmed with stale normal frame, cache refreshed");
                        }
                        BoundsCompletion::Confirmed => {}
                    }
                    this.sync_window_fit(window, cx);
                });
            });
        });
        self.chrome.geometry.set_bounds_apply_task(task);
    }

    /// Executes the `Enter` 3-state window cycle (`DefaultCentered -> LastCustom -> Fullscreen`,
    /// strictly excluding `Maximized` and skipping any duplicate states).
    pub(in crate::ui) fn perform_window_size_cycle(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_portrait_window() {
            self.toggle_fullscreen(window, cx);
            return;
        }
        if self.has_blocking_overlay() {
            return;
        }
        let input = self.window_snapshot_input(window, cx);
        match self.chrome.geometry.plan_window_cycle(
            input,
            active_display_work_bounds(window, cx),
            Instant::now(),
        ) {
            WindowCyclePlan::Noop => {}
            WindowCyclePlan::ScheduleBounds(target) => {
                self.schedule_set_window_bounds(window, target, cx);
            }
            WindowCyclePlan::ExitFullscreen => {
                platform::exit_fullscreen_unmaximized(window);
            }
            WindowCyclePlan::EnterFullscreen => {
                platform::sync_window_aspect_lock(window, None);
                platform::toggle_fullscreen(window, self.always_on_top_target());
            }
        }
    }

    fn window_snapshot_input(&self, window: &Window, cx: &App) -> WindowSnapshotInput {
        let wb = window.window_bounds();
        let fs = window.is_fullscreen();
        let max = is_window_maximized(window);
        WindowSnapshotInput {
            fullscreen: fs,
            maximized: max,
            bounds: bounds_to_window_rect(window.bounds()),
            restore_bounds: bounds_to_window_rect(wb.get_bounds()),
            fit_enabled: self.fit_window_to_video_active(),
            active_video: self.active_video_display_size(),
            chrome_insets: self.fit_chrome_insets(window, cx),
        }
    }

    pub(super) fn snapshot_window_state(&mut self, window: &Window, cx: &App) -> bool {
        let input = self.window_snapshot_input(window, cx);
        self.chrome.geometry.record_window_snapshot(
            input,
            || active_display_work_bounds(window, cx),
            Instant::now(),
        )
    }

    pub(super) fn sync_fullscreen(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let fs = window.is_fullscreen();
        if !self.chrome.geometry.begin_fullscreen_sync(fs) {
            if !platform::IS_MACOS && !window.is_window_hovered() {
                self.reconcile_pointer_inside_window(window, cx);
            }
            return;
        }
        self.cancel_panel_drag();
        if self.document_viewer.is_open() {
            self.document_viewer.controls_hidden = fs;
        }
        self.app.plugins_mut().set_window_fullscreen(fs);
        let fs_out = self.app.broadcast_plugin_state_changed(Instant::now());
        self.apply_plugin_outcome(fs_out, Some(window), cx);
        self.broadcast_workspace_changed_now(Some(window), cx);
        self.overlays.dir_popup = DirectoryPopup::Hidden;
        self.cancel_edge_hover_dwell();
        if fs {
            self.on_sidebar_hidden(Some(window), cx);
        } else {
            self.clear_plugin_slider_drag();
            self.catalog_ui.sidebar_kb_active = false;
            self.catalog_ui.source_tab_dropdown_open = false;
            self.sync_view_timer(cx);
        }
        let pos = window.mouse_position();
        self.chrome.mouse_pos = Some(pos);
        self.chrome.last_pointer_pos = Some(pos);
        if !self.sidebar_is_visible() && self.text_inputs.search_focus.is_focused(window) {
            self.focus.focus(window, cx);
        }
        self.overlays.close_menus();
        let t = ThemeTokens::of(cx);
        let vp = window.viewport_size();
        let in_top_hot = fs
            && !self.has_blocking_overlay()
            && pos.x >= px(0.)
            && pos.x < vp.width
            && pos.y >= px(0.)
            && pos.y <= self.shell_presentation().top_hover_height(&t);
        self.chrome.titlebar_hover = in_top_hot;
        // Clear `dock_revealed` before probing so stale pre-transition `dock_bounds`
        // cannot hold the bottom dock open upon entering fullscreen.
        self.chrome.dock_revealed = false;
        self.chrome.dock_revealed =
            fs && !self.has_blocking_overlay() && self.pointer_in_dock_reveal_zone(pos, vp, t);
        self.sync_cursor_hidden(false);
        self.chrome.cursor_visible = true;
        let now = Instant::now();
        self.chrome.last_cursor_activity = now;
        let always_on_top = self.always_on_top_target();
        platform::sync_fullscreen_shell(window, fs, always_on_top);
        if platform::IS_MACOS {
            let prev_pinned = self.native_always_on_top;
            if fs {
                if self.native_always_on_top {
                    platform::set_always_on_top(window, false);
                    self.native_always_on_top = false;
                }
            } else {
                if !always_on_top && self.native_always_on_top {
                    platform::set_always_on_top(window, false);
                }
                self.native_always_on_top = always_on_top;
            }
            if self.native_always_on_top != prev_pinned {
                self.sync_companion_windows_always_on_top(
                    self.native_always_on_top,
                    window.is_window_active(),
                    cx,
                );
            }
            self.sync_macos_traffic_lights(window, cx);
        }
        let fit_enabled = self.fit_window_to_video_active();
        let active_video = self.active_video_with_key();
        let chrome_insets = self.fit_chrome_insets(window, cx);
        let fs_action = self.chrome.geometry.finish_fullscreen_sync(
            || FullscreenExitContext {
                raw_display: active_display_work_bounds(window, cx),
                fit_enabled,
                active_video,
                chrome_insets,
            },
            now,
        );
        let presenter_moving_back = self.on_presenter_fullscreen_changed(fs, window, cx);
        match fs_action {
            FullscreenTransitionAction::EnteredFullscreen => {
                self.arm_chrome_hide(cx);
                self.sync_window_fit(window, cx);
            }
            FullscreenTransitionAction::ExitedScheduleBounds(target) => {
                if !presenter_moving_back {
                    self.chrome.geometry.queue_exit_bounds(target);
                    self.sync_window_fit(window, cx);
                }
            }
            FullscreenTransitionAction::ExitedSyncWindowFit => {
                if !presenter_moving_back {
                    self.sync_window_fit(window, cx);
                }
            }
        }
        self.sync_viewport_effects(cx);
        self.notify_ui(cx);
    }

    /// Hover, an open transport menu and drag gestures share one playback dock.
    pub(in crate::ui) fn reveal_dock(&mut self, cx: &mut Context<Self>) {
        if self.dock_is_flow_docked() {
            self.wake_cursor(cx);
            return;
        }
        self.chrome.last_cursor_activity = Instant::now();
        let revealed = !std::mem::replace(&mut self.chrome.dock_revealed, true);
        let woke = !std::mem::replace(&mut self.chrome.cursor_visible, true);
        if woke || self.cursor_hidden {
            self.sync_cursor_hidden(false);
        }
        if revealed {
            self.sync_viewport_effects(cx);
        }
        if revealed || woke {
            self.notify_ui(cx);
        }
        self.arm_chrome_hide(cx);
    }

    /// Immediately hides the hover-overlay bottom dock (zero 2s delay) and clears timeline hover.
    pub(in crate::ui) fn hide_dock_immediately(&mut self, cx: &mut Context<Self>) {
        if !self.chrome.dock_revealed && !self.chrome.scrub.timeline_hover {
            return;
        }
        let vis_changed = std::mem::take(&mut self.chrome.dock_revealed);
        self.chrome.scrub.timeline_hover = false;
        if let Some(pos) = self.chrome.mouse_pos {
            self.chrome.last_pointer_pos = Some(pos);
        }
        if vis_changed {
            self.sync_viewport_effects(cx);
        }
        self.notify_ui(cx);
    }

    /// Probe the pointer again when a menu closes or a drag ends.
    pub(in crate::ui) fn reconcile_dock_hover(&mut self, window: &Window, cx: &mut Context<Self>) {
        if !self.chrome.dock_revealed {
            return;
        }
        if self.dock_held_by_interaction() || self.pointer_holds_dock(window, cx) {
            self.arm_chrome_hide(cx);
        } else {
            self.hide_dock_immediately(cx);
        }
    }

    fn pointer_holds_dock(&self, window: &Window, cx: &App) -> bool {
        !self.has_blocking_overlay()
            && self.chrome.mouse_pos.is_some_and(|pos| {
                self.pointer_in_dock_reveal_zone(pos, window.viewport_size(), ThemeTokens::of(cx))
            })
    }

    pub(in crate::ui) fn schedule_reconcile_dock_hover(&self, cx: &mut Context<Self>) {
        self.defer_on_player_window(cx, |this, window, cx| {
            this.reconcile_dock_hover(window, cx);
        });
    }

    /// Immediately restores OS and UI cursor visibility without re-arming cursor auto-hide.
    pub(in crate::ui) fn restore_cursor_immediately(&mut self, cx: &mut Context<Self>) {
        self.chrome.last_cursor_activity = Instant::now();
        let was_hidden = !std::mem::replace(&mut self.chrome.cursor_visible, true);
        self.sync_cursor_hidden(false);
        if was_hidden {
            self.notify_ui(cx);
        }
    }

    /// Reconciles cursor visibility & auto-hide timer across playback eligibility transitions
    /// (e.g. pause/EOF/switching away from video restores immediately; starting/resuming video
    /// resets the idle countdown and arms auto-hide).
    pub(in crate::ui) fn reconcile_cursor_auto_hide(
        &mut self,
        was_eligible: bool,
        cx: &mut Context<Self>,
    ) {
        let now_eligible = self.cursor_auto_hide_eligible();
        if !now_eligible {
            self.restore_cursor_immediately(cx);
        } else if !was_eligible {
            self.chrome.last_cursor_activity = Instant::now();
            self.arm_chrome_hide(cx);
        }
    }

    /// Wakes the mouse cursor without popping up the bottom dock, and ensures
    /// the auto-hide / window-edge exit loop is armed if needed.
    pub(in crate::ui) fn wake_cursor(&mut self, cx: &mut Context<Self>) {
        self.restore_cursor_immediately(cx);
        self.arm_chrome_hide(cx);
    }

    /// Schedules immediate hover-bar reconciliation when either hover bottom bar is visible
    /// (never reveals a hidden bar), while also waking the mouse cursor.
    pub(in crate::ui) fn touch_dock_if_visible(&mut self, cx: &mut Context<Self>) {
        if self.chrome.dock_revealed {
            self.schedule_reconcile_dock_hover(cx);
        }
        self.wake_cursor(cx);
    }

    pub(in crate::ui) fn titlebar_hover_poll_active(&self) -> bool {
        should_poll_titlebar_hover(self.shell_presentation(), self.chrome.titlebar_hover)
    }

    fn chrome_poll_delay(&self, poll_dock: bool, cursor: Option<Duration>) -> Option<Duration> {
        let hover =
            self.titlebar_hover_poll_active() || self.overlays.dir_popup == DirectoryPopup::Hover;
        [
            poll_dock.then_some(Duration::from_millis(100)),
            hover.then_some(Duration::from_millis(120)),
            cursor,
        ]
        .into_iter()
        .flatten()
        .min()
    }

    pub(in crate::ui) fn arm_chrome_hide(&mut self, cx: &mut Context<Self>) {
        let dock_pinned = !self.is_fullscreen()
            && self.effective_shell_config().timeline_visibility
                == iris_core::settings::TimelineVisibility::Always;
        let poll_dock = self.chrome.dock_revealed && !dock_pinned && !self.dock_is_flow_docked();
        let cursor = if !self.chrome.cursor_visible {
            Some(HIDDEN_CURSOR_GUARD_POLL)
        } else if self.cursor_auto_hide_eligible() {
            let delay = Duration::from_millis(self.settings().fullscreen_hide_ms);
            Some(delay.saturating_sub(self.chrome.last_cursor_activity.elapsed()))
        } else {
            None
        };
        let Some(max_wait) = self.chrome_poll_delay(poll_dock, cursor) else {
            return;
        };
        let now = Instant::now();
        if !should_restart_chrome_hide_timer(self.chrome.hide_deadline(), max_wait, now) {
            return;
        }
        let seq = self.chrome.hide_seq.wrapping_add(1);
        self.chrome.hide_seq = seq;
        let window_handle = self.window_handle;
        let task = cx.spawn(async move |this, cx| {
            loop {
                let wait = window_handle
                    .update(cx, |_, window, app| {
                        this.update(app, |this, cx| {
                            if this.chrome.hide_seq != seq {
                                return None;
                            }
                            let wait = this.hide_check(window, cx)?;
                            if this.chrome.hide_seq != seq {
                                return None;
                            }
                            this.chrome.hide_task.as_mut()?.0 = Instant::now() + wait;
                            Some(wait)
                        })
                        .ok()
                        .flatten()
                    })
                    .ok()
                    .flatten();
                let Some(wait) = wait else {
                    break;
                };
                cx.background_executor().timer(wait).await;
            }
        });
        self.chrome.hide_task = Some((now, task));
    }

    fn hide_check(&mut self, window: &Window, cx: &mut Context<Self>) -> Option<Duration> {
        // Activation changes can race the polling task and do not always
        // deliver a pointer-exit event. Never auto-hide chrome/cursor while this
        // window is inactive. The activation observer restores the visible state and
        // native cursor before the next active frame.
        if !window.is_window_active() {
            let changed = self.chrome.reset_pointer_visibility();
            self.sync_cursor_hidden(false);
            self.chrome.cancel_chrome_hide();
            self.chrome.cancel_edge_hover_dwell();
            if changed {
                self.sync_secondary_subtitle_titlebar_clearance(cx);
                self.notify_ui(cx);
            }
            return None;
        }
        self.reconcile_pointer_inside_window(window, cx);
        let hide_ms = self.settings().fullscreen_hide_ms;
        debug_assert!(
            (iris_core::settings::MIN_FULLSCREEN_HIDE_MS
                ..=iris_core::settings::MAX_FULLSCREEN_HIDE_MS)
                .contains(&hide_ms)
        );
        let delay = Duration::from_millis(hide_ms);

        let mut poll_dock = false;
        // A modal or a drag re-arms the check on dismissal. Native edge exits
        // still need a live pointer check.
        if self.chrome.dock_revealed {
            if self.dock_is_flow_docked() {
                self.chrome.dock_revealed = false;
            } else if self.dock_held_by_interaction() {
                // Re-armed explicitly when the popover or drag finishes.
            } else if self.pointer_holds_dock(window, cx) {
                poll_dock = true;
            } else {
                self.hide_dock_immediately(cx);
            }
        }

        // Cursor auto-hide (fullscreen and windowed active video playback) shares one
        // pure state machine and honors `fullscreen_hide_ms`.
        let pointer_inside = self.pointer_is_inside_window(window);
        let pointer_pos = self.live_pointer_position(window, pointer_inside);
        let pointer_zone = self.cursor_pointer_zone(window, cx, pointer_inside, pointer_pos);
        let live_pointer_moved = !self.chrome.cursor_visible
            && pointer_pos.is_some_and(|pos| {
                should_wake_cursor(
                    self.is_fullscreen(),
                    self.chrome.last_pointer_pos,
                    pos,
                    false,
                )
            });
        let cursor = match step_cursor_auto_hide(CursorAutoHideStepInput {
            cursor_visible: self.chrome.cursor_visible,
            eligible: self.cursor_auto_hide_eligible(),
            guard: self.cursor_hide_guard_state(window, cx),
            pointer_zone,
            live_pointer_moved,
            idle_elapsed: self.chrome.last_cursor_activity.elapsed(),
            hide_delay: delay,
        }) {
            CursorHideStep::EnsureVisibleStop => {
                self.restore_cursor_immediately(cx);
                None
            }
            CursorHideStep::EnsureVisibleAndPoll(wait) => {
                self.restore_cursor_immediately(cx);
                if live_pointer_moved {
                    self.chrome.last_pointer_pos = pointer_pos;
                }
                Some(wait)
            }
            CursorHideStep::KeepVisibleAndPoll { wait, refresh_idle } => {
                if refresh_idle {
                    self.chrome.last_cursor_activity = Instant::now();
                }
                Some(wait)
            }
            CursorHideStep::HideCursorAndPoll(wait) => {
                self.chrome.cursor_visible = false;
                if let Some(pos) = pointer_pos {
                    self.chrome.last_pointer_pos = Some(pos);
                }
                self.notify_ui(cx);
                Some(wait)
            }
            CursorHideStep::KeepHiddenAndPoll(wait) => Some(wait),
        };

        let next_wait = self.chrome_poll_delay(poll_dock, cursor);
        if next_wait.is_none() {
            self.chrome.cancel_chrome_hide();
        }
        next_wait
    }

    pub(super) fn show_toast(&mut self, msg: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.push_toast(msg.into(), false, Duration::from_millis(2000), cx);
    }

    pub(super) fn show_error_toast(
        &mut self,
        msg: impl Into<SharedString>,
        cx: &mut Context<Self>,
    ) {
        self.push_toast(msg.into(), true, Duration::from_millis(3500), cx);
    }

    pub(super) fn show_media_toast(
        &mut self,
        msg: impl Into<SharedString>,
        is_error: bool,
        cx: &mut Context<Self>,
    ) {
        if is_error {
            self.show_error_toast(msg, cx);
        } else {
            self.show_toast(msg, cx);
        }
        self.chrome.feedback.toast_for_media = true;
    }

    fn arm_feedback_clear_timer(
        &mut self,
        duration: Duration,
        clear: impl FnOnce(&mut Self) -> bool + 'static,
        cx: &mut Context<Self>,
    ) {
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(duration).await;
            let _ = this.update(cx, |this, cx| {
                if clear(this) {
                    this.notify_ui(cx);
                }
            });
        })
        .detach();
        self.notify_ui(cx);
    }

    fn push_toast(
        &mut self,
        msg: SharedString,
        is_error: bool,
        duration: Duration,
        cx: &mut Context<Self>,
    ) {
        let seq = self.chrome.feedback.set_toast(msg, is_error);
        self.arm_feedback_clear_timer(
            duration,
            move |this| this.chrome.feedback.clear_toast_if_seq(seq),
            cx,
        );
    }

    pub(super) fn show_osd(&mut self, msg: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.show_osd_for(msg, Duration::from_millis(1200), cx);
    }

    pub(super) fn show_osd_for(
        &mut self,
        msg: impl Into<SharedString>,
        duration: Duration,
        cx: &mut Context<Self>,
    ) {
        let seq = self.chrome.feedback.set_osd(msg.into());
        self.arm_feedback_clear_timer(
            duration,
            move |this| this.chrome.feedback.clear_osd_if_seq(seq),
            cx,
        );
    }

    pub(super) fn set_directory_side(&mut self, side: Side, cx: &mut Context<Self>) {
        let Some(wb) = self.app.workbench_mut().set_directory_side(side) else {
            return;
        };
        self.apply_workbench_changes(wb, None, cx);
        let loc = self.ui_locale();
        self.show_toast(
            if side == Side::Left {
                loc.pick("侧栏移到左侧", "Sidebar moved to left")
            } else {
                loc.pick("侧栏移到右侧", "Sidebar moved to right")
            },
            cx,
        );
    }
}

fn display_work_bounds(
    full: Bounds<Pixels>,
    visible: Bounds<Pixels>,
) -> platform::DisplayWorkBounds {
    let x = f32::from(full.origin.x);
    let y = f32::from(full.origin.y);
    let w = f32::from(full.size.width);
    let h = f32::from(full.size.height);
    let vx = f32::from(visible.origin.x);
    let vy = f32::from(visible.origin.y);
    let vw = f32::from(visible.size.width);
    let vh = f32::from(visible.size.height);
    platform::DisplayWorkBounds {
        x,
        y,
        w,
        h,
        top_inset: (vy - y).max(0.),
        left_inset: (vx - x).max(0.),
        right_inset: ((x + w) - (vx + vw)).max(0.),
        bottom_inset: ((y + h) - (vy + vh)).max(0.),
    }
}

fn active_display_work_bounds(window: &Window, cx: &App) -> platform::DisplayWorkBounds {
    if let Some(display) = window.display(cx) {
        return display_work_bounds(display.bounds(), display.visible_bounds());
    }
    platform::DisplayWorkBounds {
        x: 0.,
        y: 0.,
        w: DEFAULT_WINDOW_SIZE.0,
        h: DEFAULT_WINDOW_SIZE.1,
        top_inset: 0.,
        left_inset: 0.,
        right_inset: 0.,
        bottom_inset: 0.,
    }
}

fn pointer_distance(a: Point<Pixels>, b: Point<Pixels>) -> f32 {
    f32::from(a.x - b.x).hypot(f32::from(a.y - b.y))
}

fn should_wake_chrome(last: Option<Point<Pixels>>, current: Point<Pixels>, pressed: bool) -> bool {
    pressed || last.is_none_or(|prev| pointer_distance(prev, current) >= FULLSCREEN_WAKE_DISTANCE)
}

/// Returns whether a pointer move should wake/refresh cursor visibility:
/// - Fullscreen keeps the 2 logical-pixel wake deadband so micro-jitter never wakes cursor/chrome.
/// - Windowed wakes immediately on any non-zero move while still ignoring exact zero-distance
///   synthetic `WM_MOUSEMOVE` events emitted during repaints or `ShowCursor` transitions.
pub(super) fn should_wake_cursor(
    fullscreen: bool,
    last: Option<Point<Pixels>>,
    current: Point<Pixels>,
    pressed: bool,
) -> bool {
    if fullscreen {
        should_wake_chrome(last, current, pressed)
    } else {
        pressed || last.is_none_or(|prev| pointer_distance(prev, current) > 0.0)
    }
}

#[cfg(test)]
mod tests {
    use gpui::{Bounds, px};
    use iris_core::settings::Side;

    use super::{
        CURSOR_HELD_BY_POINTER_POLL, CursorAutoHideEligibility, CursorAutoHideStepInput,
        CursorHideGuardState, CursorHideStep, CursorPointerZoneInput, DOCK_REVEAL_MARGIN,
        DirectoryEdgeHoverEligibility, DirectoryEdgeHoverMode, DirectoryHoverAction,
        DirectoryPopup, DirectoryZone, DockRevealZoneInput, EdgeHoverDwell,
        FULLSCREEN_DIRECTORY_EDGE_W, FeedbackState, HIDDEN_CURSOR_GUARD_POLL,
        NormalWindowResizePlan, RenderThrottleState, WINDOW_RESIZE_EDGE_MARGIN,
        WINDOWED_DIRECTORY_EDGE_W, WINDOWED_EDGE_HOVER_DWELL, display_work_bounds,
        finish_directory_hover_dwell, plan_normal_window_resize, pointer_allows_cursor_hide,
        pointer_in_dock_reveal_zone, should_restart_chrome_hide_timer, should_wake_chrome,
        should_wake_cursor, step_cursor_auto_hide, step_directory_hover,
    };

    #[test]
    fn video_window_sizes_use_physical_pixels_and_fit_the_active_display() {
        use super::geometry::WindowRect;
        use super::{VideoScale, video_window_target};
        let work = iris_app::WorkRect {
            x: -2048.,
            y: 20.,
            w: 2048.,
            h: 1200.,
        };
        let current = WindowRect {
            x: -1280.,
            y: 90.,
            w: 960.,
            h: 620.,
        };
        let size = |scale, backing| {
            video_window_target(scale, (1920., 1080.), backing, work, current, |_, _| {
                (0., 80.)
            })
        };
        for ratio in [0.5, 1., 1.5, 2.] {
            let r = size(VideoScale::Pixels(ratio), 2.);
            assert_eq!((r.w, r.h), (960. * ratio, 540. * ratio + 80.));
        }
        assert_eq!(
            size(VideoScale::Relative(1.5), 1.),
            size(VideoScale::Pixels(1.5), 2.)
        );
        let fit = size(VideoScale::Fit, 2.);
        assert_eq!(size(VideoScale::Pixels(2.), 1.), fit);
        assert!(fit.x >= work.x && fit.x + fit.w <= 0. && fit.y >= 20. && fit.y + fit.h <= 1220.);
        assert!((fit.h - 1200.).abs() <= 1.);
    }

    #[test]
    fn normal_window_resize_plan_never_assumes_true_when_window_is_absent() {
        assert_eq!(
            plan_normal_window_resize(Some(true)),
            NormalWindowResizePlan::ApplyNow
        );
        assert_eq!(
            plan_normal_window_resize(Some(false)),
            NormalWindowResizePlan::Skip
        );
        assert_eq!(
            plan_normal_window_resize(None),
            NormalWindowResizePlan::DeferCheckLiveWindow
        );
    }

    #[test]
    fn chrome_hide_timer_restarts_when_shorter_poll_becomes_needed() {
        use std::time::{Duration, Instant};

        let now = Instant::now();
        // A missing or completed task cannot postpone a fresh timer.
        assert!(should_restart_chrome_hide_timer(
            None,
            Duration::from_millis(2000),
            now
        ));
        assert!(should_restart_chrome_hide_timer(
            None,
            Duration::from_millis(120),
            now
        ));
        // Sleeping for 2000ms fullscreen cursor hide -> moving onto overlay titlebar (120ms) preempts.
        assert!(should_restart_chrome_hide_timer(
            Some(now + Duration::from_millis(2000)),
            Duration::from_millis(120),
            now
        ));
        // Already waking in 100ms -> 2000ms cursor check does not need restart.
        assert!(!should_restart_chrome_hide_timer(
            Some(now + Duration::from_millis(100)),
            Duration::from_millis(2000),
            now
        ));
    }

    #[test]
    fn dock_reveal_zone_gates_bottom_edge_and_excludes_open_sidebar() {
        let viewport = gpui::size(px(1920.), px(1080.));
        let base = |x: f32, y: f32, side: Side, excluded_sidebar_w: f32| {
            pointer_in_dock_reveal_zone(DockRevealZoneInput {
                pos: gpui::point(px(x), px(y)),
                viewport,
                dock_h: 36.,
                floating_bottom_gap: 0.,
                dock_bounds: None,
                filmstrip_bounds: None,
                sidebar_side: side,
                excluded_sidebar_w,
            })
        };
        // Mid-viewport, top edge, and side edges never reveal the bottom dock.
        assert!(!base(960., 540., Side::Left, 0.));
        assert!(!base(960., 12., Side::Left, 0.));
        assert!(!base(2., 540., Side::Left, 0.));
        assert!(!base(1918., 540., Side::Right, 0.));
        // Just above the trigger band (`1080 - (36 + 24) = 1020`) stays hidden.
        assert!(!base(
            960.,
            1080. - 36. - DOCK_REVEAL_MARGIN - 1.,
            Side::Left,
            0.
        ));
        // Inside the bottom dock reveal band triggers cleanly.
        assert!(base(960., 1080. - 36. - DOCK_REVEAL_MARGIN, Side::Left, 0.));
        assert!(base(960., 1075., Side::Left, 0.));
        // Open sidebar on Left or Right excludes its X-span so scrolling sidebar items
        // near the bottom never pops up the bottom dock.
        assert!(!base(120., 1070., Side::Left, 280.));
        assert!(base(300., 1070., Side::Left, 280.));
        assert!(!base(1800., 1070., Side::Right, 280.));
        assert!(base(1500., 1070., Side::Right, 280.));
        // Hovering an already-visible dock or filmstrip keeps it revealed even over sidebar X.
        let visible_dock = Bounds::new(
            gpui::point(px(0.), px(1044.)),
            gpui::size(px(1920.), px(36.)),
        );
        assert!(pointer_in_dock_reveal_zone(DockRevealZoneInput {
            pos: gpui::point(px(60.), px(1060.)),
            viewport,
            dock_h: 36.,
            floating_bottom_gap: 0.,
            dock_bounds: Some(visible_dock),
            filmstrip_bounds: None,
            sidebar_side: Side::Left,
            excluded_sidebar_w: 280.,
        }));
        // Unified 2-row hover AV dock (56px at 1.0x) matches its full height even when hidden (`dock_bounds = None`).
        assert!(pointer_in_dock_reveal_zone(DockRevealZoneInput {
            pos: gpui::point(px(960.), px(1080. - 56. - DOCK_REVEAL_MARGIN)),
            viewport,
            dock_h: 56.,
            floating_bottom_gap: 0.,
            dock_bounds: None,
            filmstrip_bounds: None,
            sidebar_side: Side::Left,
            excluded_sidebar_w: 0.,
        }));
        assert!(!pointer_in_dock_reveal_zone(DockRevealZoneInput {
            pos: gpui::point(px(960.), px(1080. - 56. - DOCK_REVEAL_MARGIN - 1.)),
            viewport,
            dock_h: 56.,
            floating_bottom_gap: 0.,
            dock_bounds: None,
            filmstrip_bounds: None,
            sidebar_side: Side::Left,
            excluded_sidebar_w: 0.,
        }));
    }

    #[test]
    fn fullscreen_chrome_ignores_synthetic_zero_distance_mouse_moves() {
        let origin = gpui::point(px(640.), px(360.));
        assert!(should_wake_chrome(None, origin, false));
        assert!(!should_wake_chrome(Some(origin), origin, false));
        assert!(!should_wake_chrome(
            Some(origin),
            gpui::point(px(640.6), px(360.4)),
            false,
        ));
        assert!(should_wake_chrome(
            Some(origin),
            gpui::point(px(643.), px(360.)),
            false,
        ));
        assert!(should_wake_chrome(Some(origin), origin, true));
    }

    #[test]
    fn fullscreen_directory_edges_use_viewport_coordinates_and_exclude_the_dock() {
        use DirectoryZone::{Edge, Outside, Panel};

        for width in [960., 1920.] {
            let viewport = gpui::size(px(width), px(720.));
            for side in [Side::Left, Side::Right] {
                let zone_with_header = |distance: f32, y: f32, header_h: f32| {
                    let x = if side == Side::Left {
                        distance
                    } else {
                        width - distance
                    };
                    DirectoryZone::at(
                        gpui::point(px(x), px(y)),
                        viewport,
                        px(header_h),
                        px(44.),
                        side,
                        px(FULLSCREEN_DIRECTORY_EDGE_W),
                        px(280.),
                    )
                };
                let zone = |distance, y| zone_with_header(distance, y, 0.);
                assert_eq!(zone(1., 0.), Edge);
                assert_eq!(zone_with_header(1., 0., 36.), Outside);
                assert_eq!(zone_with_header(1., 35., 36.), Outside);
                assert_eq!(zone_with_header(1., 36., 36.), Edge);
                assert_eq!(zone(4., 675.), Edge);
                assert_eq!(zone(5., 360.), Panel);
                assert_eq!(zone(279., 360.), Panel);
                assert_eq!(zone(281., 360.), Outside);
                assert_eq!(zone(width - 1., 360.), Outside);
                assert_eq!(zone(1., 676.), Outside);
                assert_eq!(zone(-1., 360.), Outside);
            }
        }
    }

    #[test]
    fn directory_hover_requires_fresh_edge_entry_and_respects_manual_open() {
        use DirectoryPopup::{Hidden, Hover, Manual};
        use DirectoryZone::{Edge, Outside, Panel};

        assert_eq!(Hidden.on_pointer(Outside, Panel), Hidden);
        assert_eq!(Hidden.on_pointer(Outside, Edge), Hover);
        assert_eq!(Hover.on_pointer(Edge, Panel), Hover);
        assert_eq!(Hover.on_pointer(Panel, Outside), Hidden);
        assert_eq!(Hidden.on_pointer(Edge, Edge), Hidden);
        assert_eq!(Hidden.on_pointer(Panel, Edge), Hover);
        assert_eq!(Manual.on_pointer(Panel, Outside), Manual);
    }

    fn base_edge_eligibility() -> DirectoryEdgeHoverEligibility {
        DirectoryEdgeHoverEligibility {
            fullscreen: false,
            windowed_edge_hover_sidebar: true,
            docked_sidebar_open: false,
            custom_workbench_active: false,
            has_blocking_overlay: false,
            any_input_focused: false,
            bottom_drawer: false,
            window_active: true,
            pointer_pressed_or_dragging: false,
            window_resizing: false,
        }
    }

    #[test]
    fn fullscreen_edge_hover_stays_immediate_regardless_of_windowed_setting() {
        use DirectoryPopup::{Hidden, Hover};
        use DirectoryZone::{Edge, Outside, Panel};

        for setting in [false, true] {
            let mode = DirectoryEdgeHoverEligibility {
                fullscreen: true,
                windowed_edge_hover_sidebar: setting,
                docked_sidebar_open: true,
                window_active: false,
                ..base_edge_eligibility()
            }
            .mode();
            assert_eq!(mode, DirectoryEdgeHoverMode::Immediate);
            assert_eq!(mode.edge_width(), px(FULLSCREEN_DIRECTORY_EDGE_W));

            let mut dwell = EdgeHoverDwell::default();
            assert_eq!(
                step_directory_hover(mode, Hidden, &mut dwell, Outside, Edge),
                DirectoryHoverAction::SetPopup(Hover)
            );
            assert!(!dwell.is_pending());
            assert_eq!(
                step_directory_hover(mode, Hover, &mut dwell, Edge, Panel),
                DirectoryHoverAction::None
            );
            assert_eq!(
                step_directory_hover(mode, Hover, &mut dwell, Panel, Outside),
                DirectoryHoverAction::SetPopup(Hidden)
            );
        }
    }

    #[test]
    fn windowed_edge_hover_disabled_when_setting_off_or_pinned_or_suppressed() {
        use DirectoryPopup::Hidden;
        use DirectoryZone::{Edge, Outside};

        let off = DirectoryEdgeHoverEligibility {
            windowed_edge_hover_sidebar: false,
            ..base_edge_eligibility()
        };
        assert_eq!(off.mode(), DirectoryEdgeHoverMode::Disabled);
        let mut dwell = EdgeHoverDwell::default();
        assert_eq!(
            step_directory_hover(off.mode(), Hidden, &mut dwell, Outside, Edge),
            DirectoryHoverAction::None
        );
        assert!(!dwell.is_pending());

        for suppressed in [
            DirectoryEdgeHoverEligibility {
                docked_sidebar_open: true,
                ..base_edge_eligibility()
            },
            DirectoryEdgeHoverEligibility {
                custom_workbench_active: true,
                ..base_edge_eligibility()
            },
            DirectoryEdgeHoverEligibility {
                has_blocking_overlay: true,
                ..base_edge_eligibility()
            },
            DirectoryEdgeHoverEligibility {
                any_input_focused: true,
                ..base_edge_eligibility()
            },
            DirectoryEdgeHoverEligibility {
                bottom_drawer: true,
                ..base_edge_eligibility()
            },
            DirectoryEdgeHoverEligibility {
                window_active: false,
                ..base_edge_eligibility()
            },
            DirectoryEdgeHoverEligibility {
                pointer_pressed_or_dragging: true,
                ..base_edge_eligibility()
            },
            DirectoryEdgeHoverEligibility {
                window_resizing: true,
                ..base_edge_eligibility()
            },
        ] {
            assert_eq!(suppressed.mode(), DirectoryEdgeHoverMode::Disabled);
        }
    }

    #[test]
    fn windowed_edge_hover_waits_180ms_dwell_and_opens_then_hides_on_leave_both_sides() {
        use DirectoryPopup::{Hidden, Hover, Manual};
        use DirectoryZone::{Edge, Outside, Panel};

        assert_eq!(
            WINDOWED_EDGE_HOVER_DWELL,
            std::time::Duration::from_millis(180)
        );
        let mode = base_edge_eligibility().mode();
        assert_eq!(mode, DirectoryEdgeHoverMode::WindowedDwell);
        assert_eq!(mode.edge_width(), px(WINDOWED_DIRECTORY_EDGE_W));

        let viewport = gpui::size(px(1280.), px(720.));
        for side in [Side::Left, Side::Right] {
            let zone_at = |distance: f32, y: f32| {
                let x = if side == Side::Left {
                    distance
                } else {
                    1280. - distance
                };
                DirectoryZone::at(
                    gpui::point(px(x), px(y)),
                    viewport,
                    px(36.),
                    px(58.),
                    side,
                    mode.edge_width(),
                    px(300.),
                )
            };

            // Titlebar (`y < 36`) and bottom dock (`y >= 720 - 58`) are excluded symmetrically.
            assert_eq!(zone_at(4., 10.), Outside);
            assert_eq!(zone_at(4., 662.), Outside);
            // 8px windowed inner edge hotzone is symmetric for Left and Right.
            assert_eq!(zone_at(1., 300.), Edge);
            assert_eq!(zone_at(8., 300.), Edge);
            assert_eq!(zone_at(9., 300.), Panel);
            assert_eq!(zone_at(300., 300.), Panel);
            assert_eq!(zone_at(301., 300.), Outside);

            // Entering edge arms dwell (does NOT open immediately).
            let mut dwell = EdgeHoverDwell::default();
            let seq =
                match step_directory_hover(mode, Hidden, &mut dwell, Outside, zone_at(6., 300.)) {
                    DirectoryHoverAction::ArmDwell(seq) => seq,
                    other => panic!("expected ArmDwell for {side:?}, got {other:?}"),
                };
            assert!(dwell.is_pending());

            // Small pointer jitter inside the edge keeps the same dwell timer running.
            assert_eq!(
                step_directory_hover(
                    mode,
                    Hidden,
                    &mut dwell,
                    zone_at(6., 300.),
                    zone_at(4., 305.)
                ),
                DirectoryHoverAction::None
            );
            assert!(dwell.is_current(seq));

            // After 180ms dwell fires while cursor is still inside the window & edge, opens Hover.
            assert!(finish_directory_hover_dwell(
                mode,
                Hidden,
                &mut dwell,
                seq,
                true,
                zone_at(4., 305.),
            ));
            assert!(!dwell.is_pending());

            // Moving into sidebar panel keeps Hover open; leaving into viewport auto-hides it.
            assert_eq!(
                step_directory_hover(
                    mode,
                    Hover,
                    &mut dwell,
                    zone_at(4., 305.),
                    zone_at(150., 305.)
                ),
                DirectoryHoverAction::None
            );
            assert_eq!(
                step_directory_hover(
                    mode,
                    Hover,
                    &mut dwell,
                    zone_at(150., 305.),
                    zone_at(350., 305.),
                ),
                DirectoryHoverAction::SetPopup(Hidden)
            );
            // Manual drawer stays open on leave.
            assert_eq!(
                step_directory_hover(
                    mode,
                    Manual,
                    &mut dwell,
                    zone_at(150., 305.),
                    zone_at(350., 305.),
                ),
                DirectoryHoverAction::None
            );
        }
    }

    #[test]
    fn windowed_edge_hover_dwell_is_cancelled_by_leave_drag_press_blur_modal_and_window_exit() {
        use DirectoryPopup::Hidden;
        use DirectoryZone::{Edge, Outside, Panel};

        let mode = base_edge_eligibility().mode();
        let mut dwell = EdgeHoverDwell::default();

        // 1. Leaving the hotzone before 180ms cancels the dwell timer.
        let seq1 = match step_directory_hover(mode, Hidden, &mut dwell, Outside, Edge) {
            DirectoryHoverAction::ArmDwell(seq) => seq,
            other => panic!("expected ArmDwell, got {other:?}"),
        };
        assert_eq!(
            step_directory_hover(mode, Hidden, &mut dwell, Edge, Panel),
            DirectoryHoverAction::CancelDwell
        );
        assert!(!dwell.is_pending());
        assert!(!finish_directory_hover_dwell(
            mode, Hidden, &mut dwell, seq1, true, Edge
        ));

        // 2. Starting drag / mouse press cancels pending dwell.
        let seq2 = match step_directory_hover(mode, Hidden, &mut dwell, Panel, Edge) {
            DirectoryHoverAction::ArmDwell(seq) => seq,
            other => panic!("expected ArmDwell, got {other:?}"),
        };
        let drag_mode = DirectoryEdgeHoverEligibility {
            pointer_pressed_or_dragging: true,
            ..base_edge_eligibility()
        }
        .mode();
        assert_eq!(
            step_directory_hover(drag_mode, Hidden, &mut dwell, Edge, Edge),
            DirectoryHoverAction::CancelDwell
        );
        assert!(!finish_directory_hover_dwell(
            mode, Hidden, &mut dwell, seq2, true, Edge
        ));

        // 3. Blur (window inactive) or modal opening before timer fires blocks opening.
        let seq3 = match step_directory_hover(mode, Hidden, &mut dwell, Outside, Edge) {
            DirectoryHoverAction::ArmDwell(seq) => seq,
            other => panic!("expected ArmDwell, got {other:?}"),
        };
        let blurred = DirectoryEdgeHoverEligibility {
            window_active: false,
            ..base_edge_eligibility()
        }
        .mode();
        assert!(!finish_directory_hover_dwell(
            blurred, Hidden, &mut dwell, seq3, true, Edge
        ));
        assert!(!dwell.is_pending());

        let seq4 = match step_directory_hover(mode, Hidden, &mut dwell, Outside, Edge) {
            DirectoryHoverAction::ArmDwell(seq) => seq,
            other => panic!("expected ArmDwell, got {other:?}"),
        };
        let modal_open = DirectoryEdgeHoverEligibility {
            has_blocking_overlay: true,
            ..base_edge_eligibility()
        }
        .mode();
        assert!(!finish_directory_hover_dwell(
            modal_open, Hidden, &mut dwell, seq4, true, Edge
        ));

        // 4. Cursor leaving the window before 180ms (e.g. Windows without MouseExitEvent) blocks opening.
        let seq5 = match step_directory_hover(mode, Hidden, &mut dwell, Outside, Edge) {
            DirectoryHoverAction::ArmDwell(seq) => seq,
            other => panic!("expected ArmDwell, got {other:?}"),
        };
        assert!(!finish_directory_hover_dwell(
            mode, Hidden, &mut dwell, seq5, false, Edge
        ));

        // 5. Explicit cancel (mouse down, sidebar toggle, fullscreen transition, blur) invalidates
        //    pending token so a late timer callback is ignored even after re-arming.
        let seq6 = match step_directory_hover(mode, Hidden, &mut dwell, Outside, Edge) {
            DirectoryHoverAction::ArmDwell(seq) => seq,
            other => panic!("expected ArmDwell, got {other:?}"),
        };
        assert!(dwell.cancel());
        let seq7 = match step_directory_hover(mode, Hidden, &mut dwell, Outside, Edge) {
            DirectoryHoverAction::ArmDwell(seq) => seq,
            other => panic!("expected ArmDwell, got {other:?}"),
        };
        assert_ne!(seq6, seq7);
        assert!(!finish_directory_hover_dwell(
            mode, Hidden, &mut dwell, seq6, true, Edge
        ));
        assert!(dwell.is_current(seq7));
        assert!(finish_directory_hover_dwell(
            mode, Hidden, &mut dwell, seq7, true, Edge
        ));

        // 6. After closing while pointer rests in Edge, jitter in Edge does NOT re-arm until fresh entry.
        assert_eq!(
            step_directory_hover(mode, Hidden, &mut dwell, Edge, Edge),
            DirectoryHoverAction::None
        );
        assert!(!dwell.is_pending());
    }

    #[test]
    fn feedback_state_generation_tokens_and_banner_priority() {
        let mut fb = FeedbackState::default();
        assert!(fb.active_banner().is_none());

        let osd_seq = fb.set_osd("Volume 80%".into());
        assert_eq!(
            fb.active_banner().map(|(m, t, e)| (m.to_string(), t, e)),
            Some(("Volume 80%".into(), false, false))
        );

        let stale = fb.set_toast("Playback failed".into(), true);
        fb.toast_for_media = true;
        fb.dismiss_media_toast();
        assert!(fb.toast.is_none());
        assert!(!fb.clear_toast_if_seq(stale));
        fb.set_toast("Added to favorites".into(), false);
        fb.toast_for_media = true;
        fb.set_toast("Settings saved".into(), false);
        fb.dismiss_media_toast();
        assert_eq!(fb.toast, Some("Settings saved".into()));

        // Toast supersedes OSD while active, and stale toast seq cannot clear newer toast.
        let t1 = fb.set_toast("Saved".into(), false);
        let t2 = fb.set_toast("Disk full".into(), true);
        assert!(!fb.clear_toast_if_seq(t1));
        assert_eq!(
            fb.active_banner().map(|(m, t, e)| (m.to_string(), t, e)),
            Some(("Disk full".into(), true, true))
        );

        // Dismissing toast bumps seq so in-flight timer for t2 is ignored, exposing OSD below.
        fb.dismiss_toast();
        assert!(!fb.clear_toast_if_seq(t2));
        assert_eq!(
            fb.active_banner().map(|(m, t, e)| (m.to_string(), t, e)),
            Some(("Volume 80%".into(), false, false))
        );
        assert!(fb.clear_osd_if_seq(osd_seq));
        assert!(fb.active_banner().is_none());
    }

    #[test]
    fn mpv_photo_requests_one_presentation_per_open_even_when_the_window_repaints() {
        let mut render = RenderThrottleState::new(std::time::Instant::now());
        assert!(render.claim_still_redraw());
        render.record_render();
        assert!(!render.claim_still_redraw());
        render.reset();
        assert!(render.claim_still_redraw());
        assert!(!render.claim_still_redraw());
    }

    #[test]
    fn render_throttle_gates_position_and_cache_repaints() {
        use std::time::{Duration, Instant};

        let t0 = Instant::now();
        let min_interval = Duration::from_millis(50);
        let mut throttle = RenderThrottleState::new(t0);
        assert_eq!(throttle.render_count(), 0);
        throttle.record_render();
        assert_eq!(throttle.render_count(), 1);

        // First second change always repaints.
        assert!(throttle.should_repaint_position(0, 10, t0, min_interval));
        // Same second and sub-interval bar move stays throttled.
        assert!(!throttle.should_repaint_position(
            0,
            11,
            t0 + Duration::from_millis(20),
            min_interval
        ));
        // Once min_interval elapses, pixel progress repaints.
        assert!(throttle.should_repaint_position(
            0,
            11,
            t0 + Duration::from_millis(60),
            min_interval
        ));
        // Whole-second rollover always repaints even within min_interval.
        assert!(throttle.should_repaint_position(
            1,
            11,
            t0 + Duration::from_millis(70),
            min_interval
        ));

        // Cache progress requires both pixel delta and min_interval.
        assert!(!throttle.should_repaint_cache(40, t0 + Duration::from_millis(10), min_interval));
        assert!(throttle.should_repaint_cache(40, t0 + Duration::from_millis(60), min_interval));
        assert!(!throttle.should_repaint_cache(40, t0 + Duration::from_millis(120), min_interval));

        throttle.reset();
        assert!(throttle.should_repaint_position(
            1,
            11,
            t0 + Duration::from_millis(125),
            min_interval
        ));
    }

    #[test]
    fn display_work_bounds_extracts_system_insets_on_macos_and_windows() {
        let mac_full = Bounds::new(gpui::point(px(0.), px(0.)), gpui::size(px(1470.), px(956.)));
        let mac_visible = Bounds::new(
            gpui::point(px(64.), px(34.)),
            gpui::size(px(1406.), px(846.)),
        );
        let mac = display_work_bounds(mac_full, mac_visible);
        assert_eq!(mac.x, 0.);
        assert_eq!(mac.y, 0.);
        assert_eq!(mac.w, 1470.);
        assert_eq!(mac.h, 956.);
        assert_eq!(mac.left_inset, 64.);
        assert_eq!(mac.top_inset, 34.);
        assert_eq!(mac.right_inset, 0.);
        assert_eq!(mac.bottom_inset, 76.);
        assert_eq!(
            mac.usable_work_rect(),
            iris_app::WorkRect {
                x: 64.,
                y: 34.,
                w: 1406.,
                h: 846.,
            }
        );

        let win_full = Bounds::new(
            gpui::point(px(-1920.), px(0.)),
            gpui::size(px(1920.), px(1080.)),
        );
        let win_visible = Bounds::new(
            gpui::point(px(-1920.), px(0.)),
            gpui::size(px(1860.), px(1032.)),
        );
        let win = display_work_bounds(win_full, win_visible);
        assert_eq!(win.x, -1920.);
        assert_eq!(win.y, 0.);
        assert_eq!(win.left_inset, 0.);
        assert_eq!(win.top_inset, 0.);
        assert_eq!(win.right_inset, 60.);
        assert_eq!(win.bottom_inset, 48.);
        assert_eq!(
            win.usable_work_rect(),
            iris_app::WorkRect {
                x: -1920.,
                y: 0.,
                w: 1860.,
                h: 1032.,
            }
        );
    }

    fn chrome_state(now: std::time::Instant) -> super::WindowChromeState {
        super::WindowChromeState::new(
            now,
            1.0,
            iris_app::InitialWindowState {
                size: (1280., 720.),
                origin: None,
                mode: iris_app::InitialWindowMode::Windowed,
            },
            false,
            iris_app::EffectiveShellConfig::preset(
                iris_core::settings::WindowFrame::default(),
                iris_core::settings::DockStyle::default(),
            ),
        )
    }

    #[test]
    fn leaving_hover_restores_a_hidden_cursor_even_when_both_change() {
        let mut chrome = chrome_state(std::time::Instant::now());
        chrome.titlebar_hover = true;
        chrome.cursor_visible = false;
        assert!(chrome.reset_pointer_visibility());
        assert!(!chrome.titlebar_hover && chrome.cursor_visible);
        assert!(!chrome.reset_pointer_visibility());
    }

    #[test]
    fn cancel_chrome_hide_disarms_task_bumps_seq_and_allows_rearm() {
        use std::time::{Duration, Instant};

        let now = Instant::now();
        let mut chrome = chrome_state(now);
        chrome.hide_seq = 7;
        let deadline = now + Duration::from_secs(2);
        assert!(super::should_restart_chrome_hide_timer(
            Some(deadline),
            Duration::from_millis(120),
            now
        ));

        // An update can finish early when the native window goes away.
        chrome.hide_task = Some((deadline, gpui::Task::ready(())));
        assert!(!chrome.is_hide_armed());
        assert!(chrome.hide_deadline().is_none());
        chrome.cancel_chrome_hide();
        assert_eq!(chrome.hide_seq, 8);
        assert!(chrome.hide_task.is_none());
        let dwell_seq = chrome.edge_hover_dwell.arm().unwrap();
        assert!(chrome.edge_hover_dwell.is_current(dwell_seq));
        // Finishing unrelated chrome-hide polling must not cancel an armed edge-hover dwell.
        chrome.cancel_chrome_hide();
        assert!(chrome.edge_hover_dwell.is_current(dwell_seq));
        chrome.cancel_edge_hover_dwell();
        assert!(!chrome.edge_hover_dwell.is_pending());
        assert!(!chrome.edge_hover_dwell.is_current(dwell_seq));
        assert!(chrome.edge_hover_dwell_task.is_none());
        assert!(super::should_restart_chrome_hide_timer(
            chrome.hide_deadline(),
            Duration::from_secs(2),
            now,
        ));
    }

    fn base_cursor_guard() -> CursorHideGuardState {
        CursorHideGuardState {
            window_active: true,
            window_visible: true,
            window_resizing: false,
            has_top_overlay: false,
            has_panel_confirmation: false,
            has_floating_panel_overlay: false,
            dir_popup_open: false,
            edge_hover_dwell_pending: false,
            active_pointer_drag: false,
            pending_win_drag: false,
            active_file_or_url_drop: false,
            any_input_focused: false,
            source_tab_dropdown_open: false,
        }
    }

    fn base_windowed_pointer_zone(x: f32, y: f32) -> CursorPointerZoneInput {
        CursorPointerZoneInput {
            fullscreen: false,
            normal_window: true,
            pointer_inside_window: true,
            pointer_pos: Some(gpui::point(px(x), px(y))),
            viewport_size: gpui::size(px(1280.), px(720.)),
            // Standard docked titlebar (32px) + flow-docked bottom bar (56px)
            video_rect: Some([0., 32., 1280., 632.]),
            titlebar_hover: false,
            show_overlay_titlebar: false,
            over_dock: false,
            holding_overlay_dock: false,
            over_filmstrip: false,
            over_info: false,
        }
    }

    #[test]
    fn cursor_auto_hide_eligibility_gates_windowed_to_active_video_and_preserves_fullscreen() {
        use iris_core::library::Kind;

        // Windowed mode: ONLY actively playing Video outside gallery/workbench is eligible.
        assert!(
            CursorAutoHideEligibility {
                fullscreen: false,
                media_kind: Some(Kind::Video),
                video_actively_playing: true,
                gallery_open: false,
                custom_workbench_active: false,
                viewport_hidden_for_workbench: false,
            }
            .is_eligible()
        );
        for ineligible in [
            // Paused / ended / loading / failed video
            CursorAutoHideEligibility {
                fullscreen: false,
                media_kind: Some(Kind::Video),
                video_actively_playing: false,
                gallery_open: false,
                custom_workbench_active: false,
                viewport_hidden_for_workbench: false,
            },
            // Photo, Audio, Idle
            CursorAutoHideEligibility {
                fullscreen: false,
                media_kind: Some(Kind::Photo),
                video_actively_playing: false,
                gallery_open: false,
                custom_workbench_active: false,
                viewport_hidden_for_workbench: false,
            },
            CursorAutoHideEligibility {
                fullscreen: false,
                media_kind: Some(Kind::Audio),
                video_actively_playing: false,
                gallery_open: false,
                custom_workbench_active: false,
                viewport_hidden_for_workbench: false,
            },
            CursorAutoHideEligibility {
                fullscreen: false,
                media_kind: None,
                video_actively_playing: false,
                gallery_open: false,
                custom_workbench_active: false,
                viewport_hidden_for_workbench: false,
            },
            // Gallery / custom workbench / hidden workbench viewport
            CursorAutoHideEligibility {
                fullscreen: false,
                media_kind: Some(Kind::Video),
                video_actively_playing: true,
                gallery_open: true,
                custom_workbench_active: false,
                viewport_hidden_for_workbench: false,
            },
            CursorAutoHideEligibility {
                fullscreen: false,
                media_kind: Some(Kind::Video),
                video_actively_playing: true,
                gallery_open: false,
                custom_workbench_active: true,
                viewport_hidden_for_workbench: false,
            },
            CursorAutoHideEligibility {
                fullscreen: false,
                media_kind: Some(Kind::Video),
                video_actively_playing: true,
                gallery_open: false,
                custom_workbench_active: false,
                viewport_hidden_for_workbench: true,
            },
        ] {
            assert!(!ineligible.is_eligible(), "{ineligible:?}");
        }

        // Fullscreen mode: eligible across media kinds & paused state, except gallery/hidden viewport.
        for (media_kind, playing) in [
            (Some(Kind::Video), true),
            (Some(Kind::Video), false),
            (Some(Kind::Photo), false),
            (Some(Kind::Audio), false),
            (None, false),
        ] {
            assert!(
                CursorAutoHideEligibility {
                    fullscreen: true,
                    media_kind,
                    video_actively_playing: playing,
                    gallery_open: false,
                    custom_workbench_active: false,
                    viewport_hidden_for_workbench: false,
                }
                .is_eligible()
            );
        }
        assert!(
            !CursorAutoHideEligibility {
                fullscreen: true,
                media_kind: Some(Kind::Photo),
                video_actively_playing: false,
                gallery_open: true,
                custom_workbench_active: false,
                viewport_hidden_for_workbench: false,
            }
            .is_eligible()
        );
        assert!(
            !CursorAutoHideEligibility {
                fullscreen: true,
                media_kind: Some(Kind::Video),
                video_actively_playing: true,
                gallery_open: false,
                custom_workbench_active: true,
                viewport_hidden_for_workbench: true,
            }
            .is_eligible()
        );
    }

    #[test]
    fn cursor_hide_guards_block_every_overlay_focus_loss_drag_and_drop_state() {
        let ok = base_cursor_guard();
        assert_eq!(ok.blocked_step(), None);

        // Non-polling blockers (explicitly re-armed on dismissal/activation).
        for blocked in [
            CursorHideGuardState {
                window_active: false,
                ..ok
            },
            CursorHideGuardState {
                window_visible: false,
                ..ok
            },
            CursorHideGuardState {
                has_top_overlay: true,
                ..ok
            },
            CursorHideGuardState {
                has_panel_confirmation: true,
                ..ok
            },
            CursorHideGuardState {
                has_floating_panel_overlay: true,
                ..ok
            },
            CursorHideGuardState {
                dir_popup_open: true,
                ..ok
            },
            CursorHideGuardState {
                active_pointer_drag: true,
                ..ok
            },
            CursorHideGuardState {
                pending_win_drag: true,
                ..ok
            },
            CursorHideGuardState {
                any_input_focused: true,
                ..ok
            },
            CursorHideGuardState {
                source_tab_dropdown_open: true,
                ..ok
            },
        ] {
            let resizing = CursorHideGuardState {
                window_resizing: true,
                ..blocked
            };
            for guard in [blocked, resizing] {
                assert_eq!(
                    guard.blocked_step(),
                    Some(CursorHideStep::EnsureVisibleStop),
                    "{guard:?}"
                );
            }
        }

        // Transient OS/gesture blockers keep polling while the window stays active & visible.
        for transient in [
            CursorHideGuardState {
                window_resizing: true,
                ..ok
            },
            CursorHideGuardState {
                edge_hover_dwell_pending: true,
                ..ok
            },
            CursorHideGuardState {
                active_file_or_url_drop: true,
                ..ok
            },
        ] {
            assert_eq!(
                transient.blocked_step(),
                Some(CursorHideStep::EnsureVisibleAndPoll(
                    CURSOR_HELD_BY_POINTER_POLL
                )),
                "{transient:?}"
            );
        }
    }

    #[test]
    fn pointer_allows_cursor_hide_protects_chrome_sidebar_and_resize_edges() {
        // Center of `#video` in windowed mode is allowed.
        assert!(pointer_allows_cursor_hide(base_windowed_pointer_zone(
            640., 360.
        )));

        // Outside window or unknown pointer/video rect is never allowed.
        assert!(!pointer_allows_cursor_hide(CursorPointerZoneInput {
            pointer_inside_window: false,
            ..base_windowed_pointer_zone(640., 360.)
        }));
        assert!(!pointer_allows_cursor_hide(CursorPointerZoneInput {
            pointer_pos: None,
            ..base_windowed_pointer_zone(640., 360.)
        }));
        assert!(!pointer_allows_cursor_hide(CursorPointerZoneInput {
            video_rect: None,
            ..base_windowed_pointer_zone(640., 360.)
        }));

        // Docked titlebar (y < 32), docked bottom bar (y >= 664), and docked sidebar (x < 280).
        assert!(!pointer_allows_cursor_hide(base_windowed_pointer_zone(
            640., 16.
        )));
        assert!(!pointer_allows_cursor_hide(base_windowed_pointer_zone(
            640., 680.
        )));
        let with_left_sidebar = CursorPointerZoneInput {
            video_rect: Some([280., 32., 1000., 632.]),
            ..base_windowed_pointer_zone(278., 360.)
        };
        assert!(!pointer_allows_cursor_hide(with_left_sidebar));
        assert!(pointer_allows_cursor_hide(CursorPointerZoneInput {
            pointer_pos: Some(gpui::point(px(280.), px(360.))),
            ..with_left_sidebar
        }));

        // Normal windowed outer resize borders (8px margin on all four edges) stay visible.
        let frameless = |x: f32, y: f32, normal_window: bool| CursorPointerZoneInput {
            normal_window,
            video_rect: Some([0., 0., 1280., 720.]),
            ..base_windowed_pointer_zone(x, y)
        };
        let edge = WINDOW_RESIZE_EDGE_MARGIN;
        assert!(!pointer_allows_cursor_hide(frameless(
            edge - 1.,
            360.,
            true
        )));
        assert!(!pointer_allows_cursor_hide(frameless(
            1280. - edge,
            360.,
            true
        )));
        assert!(!pointer_allows_cursor_hide(frameless(
            640.,
            edge - 1.,
            true
        )));
        assert!(!pointer_allows_cursor_hide(frameless(
            640.,
            720. - edge,
            true
        )));
        assert!(pointer_allows_cursor_hide(frameless(edge, edge, true)));
        // Maximized windows have no outer resize border, so inner edge coordinates allow hiding.
        assert!(pointer_allows_cursor_hide(frameless(2., 360., false)));

        // Interactive chrome hover flags protect both windowed and fullscreen.
        for fullscreen in [false, true] {
            let base = CursorPointerZoneInput {
                fullscreen,
                ..base_windowed_pointer_zone(640., 360.)
            };
            assert!(pointer_allows_cursor_hide(base));
            for blocked in [
                CursorPointerZoneInput {
                    show_overlay_titlebar: true,
                    ..base
                },
                CursorPointerZoneInput {
                    over_dock: true,
                    ..base
                },
                CursorPointerZoneInput {
                    holding_overlay_dock: true,
                    ..base
                },
                CursorPointerZoneInput {
                    over_filmstrip: true,
                    ..base
                },
                CursorPointerZoneInput {
                    over_info: true,
                    ..base
                },
            ] {
                assert!(!pointer_allows_cursor_hide(blocked));
            }
        }
        // Windowed titlebar hover protects the titlebar buffer even without an overlay titlebar.
        assert!(!pointer_allows_cursor_hide(CursorPointerZoneInput {
            titlebar_hover: true,
            ..base_windowed_pointer_zone(640., 36.)
        }));
    }

    #[test]
    fn cursor_wake_threshold_is_immediate_when_windowed_and_2px_when_fullscreen() {
        let origin = gpui::point(px(640.), px(360.));

        // Exact zero-distance synthetic move never wakes in either mode unless pressed.
        assert!(!should_wake_cursor(false, Some(origin), origin, false));
        assert!(!should_wake_cursor(true, Some(origin), origin, false));
        assert!(should_wake_cursor(false, Some(origin), origin, true));
        assert!(should_wake_cursor(true, Some(origin), origin, true));

        // 1px real movement wakes IMMEDIATELY in windowed mode, while fullscreen keeps 2px deadband.
        let one_px = gpui::point(px(641.), px(360.));
        assert!(should_wake_cursor(false, Some(origin), one_px, false));
        assert!(!should_wake_cursor(true, Some(origin), one_px, false));

        // 3px movement wakes both modes.
        let three_px = gpui::point(px(643.), px(360.));
        assert!(should_wake_cursor(false, Some(origin), three_px, false));
        assert!(should_wake_cursor(true, Some(origin), three_px, false));

        // Unknown previous position always wakes.
        assert!(should_wake_cursor(false, None, origin, false));
        assert!(should_wake_cursor(true, None, origin, false));
    }

    #[test]
    fn step_cursor_auto_hide_handles_full_windowed_and_fullscreen_lifecycle() {
        use std::time::Duration;

        let delay = Duration::from_secs(2);
        let mk = |fullscreen: bool,
                  cursor_visible: bool,
                  idle_ms: u64,
                  zone: CursorPointerZoneInput| CursorAutoHideStepInput {
            cursor_visible,
            eligible: true,
            guard: base_cursor_guard(),
            pointer_zone: CursorPointerZoneInput { fullscreen, ..zone },
            live_pointer_moved: false,
            idle_elapsed: Duration::from_millis(idle_ms),
            hide_delay: delay,
        };

        for fullscreen in [false, true] {
            let center = base_windowed_pointer_zone(640., 360.);
            // 1. Before delay elapses -> keep visible and sleep remaining time.
            assert_eq!(
                step_cursor_auto_hide(mk(fullscreen, true, 500, center)),
                CursorHideStep::KeepVisibleAndPoll {
                    wait: Duration::from_millis(1500),
                    refresh_idle: false,
                }
            );
            // 2. Once delay elapses -> hide cursor and switch to lightweight guard poll.
            assert_eq!(
                step_cursor_auto_hide(mk(fullscreen, true, 2000, center)),
                CursorHideStep::HideCursorAndPoll(HIDDEN_CURSOR_GUARD_POLL)
            );
            // 3. While hidden & stationary inside allowed zone -> stay hidden with guard poll.
            assert_eq!(
                step_cursor_auto_hide(mk(fullscreen, false, 3000, center)),
                CursorHideStep::KeepHiddenAndPoll(HIDDEN_CURSOR_GUARD_POLL)
            );
            // 4. Live OS probe detects movement -> immediately restore and restart delay.
            assert_eq!(
                step_cursor_auto_hide(CursorAutoHideStepInput {
                    live_pointer_moved: true,
                    ..mk(fullscreen, false, 3000, center)
                }),
                CursorHideStep::EnsureVisibleAndPoll(delay)
            );
            // 5. Pointer moves over dock/titlebar while hidden -> immediately restore & hold-poll.
            let on_dock = CursorPointerZoneInput {
                over_dock: true,
                ..center
            };
            assert_eq!(
                step_cursor_auto_hide(mk(fullscreen, false, 3000, on_dock)),
                CursorHideStep::EnsureVisibleAndPoll(CURSOR_HELD_BY_POINTER_POLL)
            );
            // 6. Pointer resting over dock while visible -> stays visible, refreshes idle timer.
            assert_eq!(
                step_cursor_auto_hide(mk(fullscreen, true, 5000, on_dock)),
                CursorHideStep::KeepVisibleAndPoll {
                    wait: CURSOR_HELD_BY_POINTER_POLL,
                    refresh_idle: true,
                }
            );
            // 7. Pointer exits window -> restore immediately & stop background polling.
            let outside = CursorPointerZoneInput {
                pointer_inside_window: false,
                ..center
            };
            assert_eq!(
                step_cursor_auto_hide(mk(fullscreen, false, 3000, outside)),
                CursorHideStep::EnsureVisibleStop
            );
            // 8. Leaving video playback / pausing (ineligible) -> restore immediately & stop.
            assert_eq!(
                step_cursor_auto_hide(CursorAutoHideStepInput {
                    eligible: false,
                    ..mk(fullscreen, false, 3000, center)
                }),
                CursorHideStep::EnsureVisibleStop
            );
            // 9. Opening an overlay or losing window focus -> restore immediately & stop.
            assert_eq!(
                step_cursor_auto_hide(CursorAutoHideStepInput {
                    guard: CursorHideGuardState {
                        has_top_overlay: true,
                        ..base_cursor_guard()
                    },
                    ..mk(fullscreen, false, 3000, center)
                }),
                CursorHideStep::EnsureVisibleStop
            );
            assert_eq!(
                step_cursor_auto_hide(CursorAutoHideStepInput {
                    guard: CursorHideGuardState {
                        window_active: false,
                        ..base_cursor_guard()
                    },
                    ..mk(fullscreen, false, 3000, center)
                }),
                CursorHideStep::EnsureVisibleStop
            );
            // 10. Transient file drag / native resize -> restore immediately & keep polling.
            assert_eq!(
                step_cursor_auto_hide(CursorAutoHideStepInput {
                    guard: CursorHideGuardState {
                        active_file_or_url_drop: true,
                        ..base_cursor_guard()
                    },
                    ..mk(fullscreen, false, 3000, center)
                }),
                CursorHideStep::EnsureVisibleAndPoll(CURSOR_HELD_BY_POINTER_POLL)
            );
        }

        // Windowed-specific: moving onto outer resize edge while hidden restores immediately.
        let resize_edge = base_windowed_pointer_zone(3., 360.);
        assert_eq!(
            step_cursor_auto_hide(mk(false, false, 3000, resize_edge)),
            CursorHideStep::EnsureVisibleAndPoll(CURSOR_HELD_BY_POINTER_POLL)
        );
    }
}
