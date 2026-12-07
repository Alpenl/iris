//! Chrome auto-hide (fullscreen and windowed Floating), layout measurement probes,
//! fullscreen sidebar edge hover, and toast/OSD feedback timers.

mod pointer;
mod shell;

use std::cell::Cell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::{App, Bounds, Context, Pixels, Point, SharedString, Size, Window, px};
use iris_app::{
    FitWindowRect, InitialWindowMode, InitialWindowState, MIN_WINDOW_SIZE, WindowFitAnchor,
    compute_fitted_window_rect, compute_sidebar_adjusted_window_rect, effective_video_display_size,
};
use iris_core::library::Kind;
use iris_core::settings::{DEFAULT_WINDOW_SIZE, Side};

pub(super) use self::pointer::render_top_pill;
use self::shell::should_poll_macos_titlebar_hover;
pub(in crate::ui) use self::shell::{
    AppMenuVerticalAnchor, FloatingDockGeometry, compute_app_menu_placement,
    compute_dock_available_width,
};
use super::WindowShell;
use super::state::{PopoverKind, ScrubState};
use crate::platform;
use crate::theme::{FLOAT_GAP, ThemeTokens};

const FULLSCREEN_WAKE_DISTANCE: f32 = 2.0;
/// Extra trigger margin above the bottom dock height so moving toward the bottom edge
/// reveals the dock comfortably without having to hit the exact bottom pixel row.
pub(super) const DOCK_REVEAL_MARGIN: f32 = 24.0;
/// Logical pixel tolerance used to deduplicate State 1 (`DefaultCentered`) and State 2 (`LastCustom`).
pub(super) const WINDOW_CYCLE_TOLERANCE: f32 = 8.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct WindowRect {
    pub(super) x: f32,
    pub(super) y: f32,
    pub(super) w: f32,
    pub(super) h: f32,
}

impl WindowRect {
    pub(super) fn is_valid(self) -> bool {
        self.x.is_finite()
            && self.y.is_finite()
            && self.w.is_finite()
            && self.h.is_finite()
            && self.w >= 480.
            && self.h >= 300.
    }

    pub(super) fn has_positive_geometry(self) -> bool {
        self.x.is_finite()
            && self.y.is_finite()
            && self.w.is_finite()
            && self.h.is_finite()
            && self.w > 0.
            && self.h > 0.
    }

    pub(super) fn approx_eq(self, other: Self) -> bool {
        self.approx_eq_within(other, WINDOW_CYCLE_TOLERANCE)
    }

    pub(super) fn approx_eq_within(self, other: Self, tol: f32) -> bool {
        (self.x - other.x).abs() <= tol
            && (self.y - other.y).abs() <= tol
            && (self.w - other.w).abs() <= tol
            && (self.h - other.h).abs() <= tol
    }

    pub(super) const fn to_fit(self) -> FitWindowRect {
        FitWindowRect {
            x: self.x,
            y: self.y,
            w: self.w,
            h: self.h,
        }
    }

    pub(super) const fn from_fit(rect: FitWindowRect) -> Self {
        Self {
            x: rect.x,
            y: rect.y,
            w: rect.w,
            h: rect.h,
        }
    }
}

/// Persisted or live custom windowed geometry (State 2). Never stores Fullscreen or Maximized.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct CustomWindowBounds {
    pub(super) origin: Option<(f32, f32)>,
    pub(super) size: (f32, f32),
}

impl CustomWindowBounds {
    pub(super) fn from_rect(rect: WindowRect) -> Self {
        Self {
            origin: Some((rect.x, rect.y)),
            size: (rect.w, rect.h),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum CurrentWindowPresentation {
    Fullscreen,
    Maximized,
    Windowed(WindowRect),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum WindowCycleTarget {
    DefaultCentered(WindowRect),
    LastCustom(WindowRect),
    Fullscreen,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum PendingWindowBounds {
    /// Recompute desktop-centered bounds after exiting fullscreen so macOS fullscreen Space's
    /// Dock-less `visibleFrame` never skews the target rectangle.
    DefaultCentered,
    Exact(WindowRect),
}

/// Selects desktop display work bounds while in fullscreen so macOS fullscreen Spaces
/// (whose `NSScreen.visibleFrame` omits the Dock) do not skew centered or fitted bounds.
pub(super) fn resolve_windowed_display_bounds(
    current: platform::DisplayWorkBounds,
    last_windowed: Option<platform::DisplayWorkBounds>,
    in_fullscreen: bool,
) -> platform::DisplayWorkBounds {
    if in_fullscreen
        && let Some(prev) = last_windowed
        && (prev.x - current.x).abs() <= 2.
        && (prev.y - current.y).abs() <= 2.
        && (prev.w - current.w).abs() <= 2.
        && (prev.h - current.h).abs() <= 2.
    {
        return prev;
    }
    current
}

/// Computes State 1 (`DefaultCentered`): canonical default size centered on `display`,
/// clamped to `display`'s work area and respecting `top_inset` (macOS menu bar / top taskbar).
pub(super) fn centered_rect_in_display(
    desired: (f32, f32),
    display: platform::DisplayWorkBounds,
) -> WindowRect {
    let w = desired.0.min((display.w - 24.).max(480.)).max(480.);
    let h = desired.1.min((display.h - 48.).max(300.)).max(300.);
    let x = display.x + (display.w - w) * 0.5;
    let min_y = display.y + display.top_inset.max(0.);
    let max_y = (display.y + display.h - h).max(min_y);
    let y = (display.y + (display.h - h) * 0.5).clamp(min_y, max_y);
    WindowRect { x, y, w, h }
}

/// Resolves State 2 (`LastCustom`) onto `display` (clamping disconnected-monitor origins back
/// onto `display`), returning `None` if absent, invalid, or duplicate of `default_centered`.
#[cfg(test)]
pub(super) fn resolve_custom_rect(
    custom: Option<CustomWindowBounds>,
    display: platform::DisplayWorkBounds,
    default_centered: WindowRect,
) -> Option<WindowRect> {
    resolve_custom_rect_for_fit(custom, display, default_centered, None)
}

/// Resolves State 2 (`LastCustom`) onto `display`, optionally re-fitting it to an active video's
/// aspect ratio (`Some((video_display_size, chrome_insets))`) while preserving custom center and
/// video area, then deduplicating against `default_centered`.
pub(super) fn resolve_custom_rect_for_fit(
    custom: Option<CustomWindowBounds>,
    display: platform::DisplayWorkBounds,
    default_centered: WindowRect,
    fit_video: Option<((f32, f32), (f32, f32))>,
) -> Option<WindowRect> {
    let custom = custom?;
    let (cw, ch) = custom.size;
    if !cw.is_finite() || !ch.is_finite() || cw < 480. || ch < 300. {
        return None;
    }
    let w = cw.clamp(480., display.w.max(480.));
    let h = ch.clamp(300., display.h.max(300.));
    let min_y = display.y + display.top_inset.max(0.);
    let max_y = (display.y + display.h - 60.).max(min_y);
    let raw = if let Some((ox, oy)) = custom.origin
        && ox.is_finite()
        && oy.is_finite()
    {
        let right = ox + w;
        let disp_right = display.x + display.w;
        let overlap_x = right.min(disp_right) - ox.max(display.x);
        let on_display = overlap_x >= 120. && oy >= display.y - 8. && oy <= max_y;
        if on_display {
            WindowRect {
                x: ox,
                y: oy.clamp(min_y, max_y),
                w,
                h,
            }
        } else {
            centered_rect_in_display((w, h), display)
        }
    } else {
        centered_rect_in_display((w, h), display)
    };
    let rect = if let Some((video, chrome)) = fit_video {
        let desired_video = ((raw.w - chrome.0).max(1.0), (raw.h - chrome.1).max(1.0));
        WindowRect::from_fit(compute_fitted_window_rect(
            video,
            Some(desired_video),
            chrome,
            display.usable_work_rect(),
            MIN_WINDOW_SIZE,
            WindowFitAnchor::KeepCenter(raw.to_fit()),
        ))
    } else {
        raw
    };
    if !rect.is_valid() || rect.approx_eq(default_centered) {
        None
    } else {
        Some(rect)
    }
}

/// Pure 3-state window size cycle (`DefaultCentered -> LastCustom -> Fullscreen -> DefaultCentered`),
/// strictly excluding `Maximized` and deduplicating whenever `LastCustom` is absent or overlaps
/// `DefaultCentered` (or `Fullscreen`, which `CustomWindowBounds` never stores).
pub(super) fn next_window_cycle_target(
    current: CurrentWindowPresentation,
    default_centered: WindowRect,
    resolved_custom: Option<WindowRect>,
) -> WindowCycleTarget {
    match current {
        CurrentWindowPresentation::Fullscreen => {
            WindowCycleTarget::DefaultCentered(default_centered)
        }
        CurrentWindowPresentation::Maximized => WindowCycleTarget::Fullscreen,
        CurrentWindowPresentation::Windowed(rect) => {
            if rect.approx_eq(default_centered) {
                match resolved_custom {
                    Some(custom) => WindowCycleTarget::LastCustom(custom),
                    None => WindowCycleTarget::Fullscreen,
                }
            } else {
                WindowCycleTarget::Fullscreen
            }
        }
    }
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DirectoryPopup {
    Hidden,
    Hover,
    Manual,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DirectoryZone {
    Outside,
    Edge,
    Panel,
}

impl DirectoryZone {
    fn at(
        position: Point<Pixels>,
        viewport: Size<Pixels>,
        dock_h: Pixels,
        side: Side,
        panel_w: Pixels,
    ) -> Self {
        if position.x < px(0.)
            || position.x >= viewport.width
            || position.y < px(0.)
            || position.y >= viewport.height - dock_h
        {
            return Self::Outside;
        }
        let distance = match side {
            Side::Left => position.x,
            Side::Right => viewport.width - position.x,
        };
        if distance <= px(4.) {
            Self::Edge
        } else if distance <= panel_w {
            Self::Panel
        } else {
            Self::Outside
        }
    }
}

impl DirectoryPopup {
    pub(super) fn is_open(self) -> bool {
        self != Self::Hidden
    }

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

/// Shared layout probes written during GPUI prepaint for hit-testing, popovers, and devtools.
#[derive(Clone, Default)]
pub(super) struct LayoutProbes {
    pub(super) progress_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    pub(super) vol_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    pub(super) dock_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    pub(super) filmstrip_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    pub(super) info_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    pub(super) anchor_sub: Rc<Cell<Option<Bounds<Pixels>>>>,
    pub(super) anchor_audio: Rc<Cell<Option<Bounds<Pixels>>>>,
    pub(super) anchor_speed: Rc<Cell<Option<Bounds<Pixels>>>>,
    pub(super) anchor_more: Rc<Cell<Option<Bounds<Pixels>>>>,
    pub(super) anchor_variants: Rc<Cell<Option<Bounds<Pixels>>>>,
    pub(super) anchor_plugin_overflow: Rc<Cell<Option<Bounds<Pixels>>>>,
    pub(super) anchor_settings: Rc<Cell<Option<Bounds<Pixels>>>>,
    pub(super) anchor_sidebar_toggle: Rc<Cell<Option<Bounds<Pixels>>>>,
    pub(super) anchor_titlebar_app_menu: Rc<Cell<Option<Bounds<Pixels>>>>,
    pub(super) anchor_sidebar_app_menu: Rc<Cell<Option<Bounds<Pixels>>>>,
}

impl LayoutProbes {
    /// Resets every per-frame anchor before child canvases write the current frame's bounds so
    /// hidden controls (empty-state dock, collapsed popovers, etc.) never leave stale rectangles.
    pub(super) fn reset_frame_anchors(&self) {
        self.progress_bounds.set(None);
        self.vol_bounds.set(None);
        self.dock_bounds.set(None);
        self.filmstrip_bounds.set(None);
        self.info_bounds.set(None);
        self.anchor_sub.set(None);
        self.anchor_audio.set(None);
        self.anchor_speed.set(None);
        self.anchor_more.set(None);
        self.anchor_variants.set(None);
        self.anchor_plugin_overflow.set(None);
        self.anchor_settings.set(None);
        self.anchor_sidebar_toggle.set(None);
        self.anchor_titlebar_app_menu.set(None);
        self.anchor_sidebar_app_menu.set(None);
    }

    pub(super) fn popover_anchor(&self, kind: PopoverKind) -> Option<Bounds<Pixels>> {
        match kind {
            PopoverKind::Subtitles => self.anchor_sub.get(),
            PopoverKind::Audio => self.anchor_audio.get(),
            PopoverKind::Speed => self.anchor_speed.get(),
            PopoverKind::More => self.anchor_more.get(),
            PopoverKind::Variants => self.anchor_variants.get(),
            PopoverKind::PluginOverflow => self.anchor_plugin_overflow.get(),
        }
    }
}

/// Runtime tracking for `#155` window fit-to-video and interactive aspect locking.
#[derive(Default)]
pub(super) struct FitWindowState {
    pub(super) fitted_video: Option<(u64, u32, u32)>,
    /// Unclamped user-chosen video viewport size (from manual drag resize or `LastCustom`),
    /// preserved across video switches so clamping a tall portrait video never shrinks
    /// subsequent landscape videos.
    pub(super) user_desired_video_size: Option<(f32, f32)>,
    pub(super) applied_sidebar_w: f32,
    pub(super) applied_chrome_h: f32,
    pub(super) last_enabled: bool,
    pub(super) last_aspect_lock: Option<platform::WindowAspectLock>,
    pub(super) settle_task: Option<gpui::Task<()>>,
    /// Target bounds of an in-flight async `schedule_set_window_bounds` call that has not yet
    /// executed `apply()`. Rapid toggles (e.g. double-Tab) derive from this target and cancel
    /// superseded tasks instead of computing from stale pre-resize `window.bounds()`.
    pub(super) pending_bounds_target: Option<WindowRect>,
    pub(super) bounds_apply_seq: u64,
    pub(super) bounds_apply_task: Option<gpui::Task<()>>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum WindowBoundsApplyAction {
    Schedule(WindowRect),
    CancelPending,
    Keep,
}

fn resolve_window_bounds_apply(
    actual_current: WindowRect,
    target: Option<WindowRect>,
    has_pending_bounds: bool,
) -> WindowBoundsApplyAction {
    match target {
        Some(target) if !actual_current.approx_eq_within(target, 1.0) => {
            WindowBoundsApplyAction::Schedule(target)
        }
        Some(_) if has_pending_bounds => WindowBoundsApplyAction::CancelPending,
        _ => WindowBoundsApplyAction::Keep,
    }
}

/// Window chrome state: fullscreen & Floating visibility, hover hotzones, scrub state, OSD/Toast.
pub(super) struct WindowChromeState {
    pub(super) probes: LayoutProbes,
    pub(super) scrub: ScrubState,
    pub(super) fit: FitWindowState,
    pub(super) fullscreen: bool,
    pub(super) chrome_visible: bool,
    pub(super) cursor_visible: bool,
    pub(super) titlebar_hover: bool,
    pub(super) show_remaining: bool,
    pub(super) resizing_dir: Option<(f32, f32)>,
    pub(super) last_window_origin: Option<(f32, f32)>,
    pub(super) last_window_size: Option<(f32, f32)>,
    pub(super) last_windowed_display: Option<platform::DisplayWorkBounds>,
    pub(super) fullscreen_exit_grace_until: Option<Instant>,
    pub(super) custom_window_bounds: Option<CustomWindowBounds>,
    pub(super) last_window_maximized: bool,
    pub(super) last_window_fullscreen: bool,
    pub(super) pending_initial_fullscreen: bool,
    pub(super) pending_initial_maximized: bool,
    pub(super) pending_window_bounds: Option<PendingWindowBounds>,
    pub(super) ignore_custom_bounds_until: Option<Instant>,
    pub(super) last_viewport_height: f64,
    pub(super) last_activity: Instant,
    pub(super) last_cursor_activity: Instant,
    pub(super) hide_armed: bool,
    pub(super) mouse_pos: Option<Point<Pixels>>,
    pub(super) last_pointer_pos: Option<Point<Pixels>>,
    pub(super) toast: Option<SharedString>,
    pub(super) toast_is_error: bool,
    pub(super) toast_seq: u64,
    pub(super) osd: Option<SharedString>,
    pub(super) osd_seq: u64,
    pub(super) last_render_sec: i64,
    pub(super) last_render_bar_px: i32,
    pub(super) last_render_cache_px: i32,
    pub(super) last_cache_tick: Instant,
    pub(super) last_bar_tick: Instant,
    pub(super) last_scale: f64,
    pub(super) render_count: Cell<u64>,
    pub(super) traffic_lights_epoch: u64,
    pub(super) _traffic_lights_resync: Option<gpui::Task<()>>,
    pub(super) pending_focus_reconcile: bool,
    pub(in crate::ui) app_menu_from_sidebar: bool,
    pub(super) last_shell_sidebar_width: Option<f32>,
    pub(in crate::ui) sidebar_width_hint_overridden: bool,
    pub(in crate::ui) startup_synced: bool,
    pub(in crate::ui) last_titlebar_hidden: bool,
    pub(in crate::ui) shown_minimal_sidebar_hint: bool,
}

impl WindowChromeState {
    pub(super) fn new(
        now: Instant,
        initial_scale: f64,
        initial_window: InitialWindowState,
        has_saved_size: bool,
    ) -> Self {
        let opening_fullscreen = initial_window.mode == InitialWindowMode::Fullscreen;
        let opening_maximized = initial_window.mode == InitialWindowMode::Maximized;
        Self {
            probes: LayoutProbes::default(),
            scrub: ScrubState::default(),
            fit: FitWindowState::default(),
            fullscreen: false,
            chrome_visible: false,
            cursor_visible: true,
            titlebar_hover: false,
            show_remaining: false,
            resizing_dir: None,
            last_window_origin: initial_window.origin,
            last_window_size: has_saved_size.then_some(initial_window.size),
            last_windowed_display: None,
            fullscreen_exit_grace_until: None,
            custom_window_bounds: has_saved_size.then_some(CustomWindowBounds {
                origin: initial_window.origin,
                size: initial_window.size,
            }),
            last_window_maximized: opening_maximized,
            last_window_fullscreen: opening_fullscreen,
            pending_initial_fullscreen: opening_fullscreen,
            pending_initial_maximized: opening_maximized,
            pending_window_bounds: None,
            ignore_custom_bounds_until: None,
            last_viewport_height: 0.,
            last_activity: now,
            last_cursor_activity: now,
            hide_armed: false,
            mouse_pos: None,
            last_pointer_pos: None,
            toast: None,
            toast_is_error: false,
            toast_seq: 0,
            osd: None,
            osd_seq: 0,
            last_render_sec: -1,
            last_render_bar_px: -1,
            last_render_cache_px: -1,
            last_cache_tick: now,
            last_bar_tick: now,
            last_scale: initial_scale,
            render_count: Cell::new(0),
            traffic_lights_epoch: 0,
            _traffic_lights_resync: None,
            pending_focus_reconcile: false,
            app_menu_from_sidebar: false,
            last_shell_sidebar_width: None,
            sidebar_width_hint_overridden: false,
            startup_synced: false,
            last_titlebar_hidden: false,
            shown_minimal_sidebar_hint: false,
        }
    }
}

impl WindowShell {
    pub(super) fn popover_anchor(&self, kind: PopoverKind) -> Option<Bounds<Pixels>> {
        self.chrome.probes.popover_anchor(kind)
    }

    pub(super) fn toggle_popover(
        &mut self,
        kind: PopoverKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_app_menu();
        self.overlays.toggle_popover(kind);
        self.reconcile_input_focus(window, cx);
        if self.overlays.popover.is_some() {
            self.reveal_dock(cx);
        } else {
            self.touch_dock_if_visible(cx);
        }
        self.notify_ui(cx);
    }

    pub(super) fn close_overlays(&mut self, cx: &mut Context<Self>) {
        self.close_app_menu();
        self.overlays.close_all();
        self.sync_view_timer(cx);
        self.touch_dock_if_visible(cx);
        self.notify_ui(cx);
    }

    /// True whenever playback chrome should auto-hide after idle: fullscreen OR windowed
    /// `FloatingAutoHide` / `BottomHover` dock during active media playback.
    pub(in crate::ui) fn auto_hide_chrome_active(&self) -> bool {
        self.shell_presentation().dock_auto_hide
    }

    pub(super) fn chrome_shown(&self) -> bool {
        !self.auto_hide_chrome_active() || self.chrome.chrome_visible
    }

    /// True when the mouse cursor should remain visible (always visible when windowed,
    /// and independently tracked from the bottom dock in fullscreen).
    pub(in crate::ui) fn cursor_shown(&self) -> bool {
        !self.chrome.fullscreen || self.chrome.cursor_visible
    }

    /// True when the fullscreen filename chip at the top corner should be rendered
    /// (revealed either alongside the bottom dock or on top-edge hover).
    pub(in crate::ui) fn fullscreen_name_chip_visible(&self) -> bool {
        self.chrome.fullscreen
            && (self.chrome.chrome_visible || self.chrome.titlebar_hover)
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
        if !pres.dock_visible {
            return false;
        }
        let sidebar_w = self.effective_sidebar_width();
        let excluded_sidebar_w = if self.chrome.fullscreen {
            if self.overlays.dir_popup.is_open() {
                sidebar_w
            } else {
                0.
            }
        } else if self.settings().directory_open {
            sidebar_w
        } else {
            0.
        };
        let floating_bottom_gap = if pres.dock_floating {
            pres.floating_dock.margin_bottom
        } else {
            0.
        };
        pointer_in_dock_reveal_zone(DockRevealZoneInput {
            pos,
            viewport,
            dock_h: self.effective_dock_height(t),
            floating_bottom_gap,
            dock_bounds: self
                .chrome
                .chrome_visible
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
        let session = self.playback_view();
        session.kind() == Some(Kind::Photo)
            && self.settings().photo_filmstrip
            && (!self.auto_hide_chrome_active() || self.chrome.chrome_visible)
            && self.catalog().photo_paths().len() >= 2
            && session
                .current()
                .is_some_and(|cur| self.catalog().photo_paths().iter().any(|p| p == cur))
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

    fn fit_chrome_insets(&self, cx: &App) -> (f32, f32) {
        let t = ThemeTokens::of(cx);
        let pres = self.shell_presentation();
        let chrome_w = if !self.chrome.fullscreen && self.settings().directory_open {
            self.effective_sidebar_width()
        } else {
            0.0
        };
        let mut chrome_h = 0.0;
        if pres.docked_titlebar {
            chrome_h += f32::from(t.titlebar_h);
        }
        if !self.chrome.fullscreen && pres.dock_visible && !pres.dock_floating {
            chrome_h += self.effective_dock_height(t);
        }
        (chrome_w, chrome_h)
    }

    fn default_centered_rect_for_display(
        &self,
        display: platform::DisplayWorkBounds,
        cx: &App,
    ) -> WindowRect {
        if self.effective_shell_config().fit_window_to_video
            && let Some(video) = self.active_video_display_size()
        {
            let chrome = self.fit_chrome_insets(cx);
            return WindowRect::from_fit(compute_fitted_window_rect(
                video,
                None,
                chrome,
                display.usable_work_rect(),
                MIN_WINDOW_SIZE,
                WindowFitAnchor::CenterInWorkArea,
            ));
        }
        centered_rect_in_display(DEFAULT_WINDOW_SIZE, display)
    }

    pub(in crate::ui) fn schedule_sync_window_fit(&self, cx: &mut Context<Self>) {
        let window_handle = self.window_handle;
        cx.spawn(async move |this, cx| {
            let _ = window_handle.update(cx, |_, window, app| {
                let _ = this.update(app, |this, cx| {
                    this.sync_window_fit(window, cx);
                });
            });
        })
        .detach();
    }

    fn in_fullscreen_exit_grace(&self) -> bool {
        self.chrome
            .fullscreen_exit_grace_until
            .is_some_and(|until| Instant::now() < until)
    }

    fn effective_windowed_display(
        &mut self,
        window: &Window,
        cx: &App,
        fs: bool,
    ) -> platform::DisplayWorkBounds {
        let raw = active_display_work_bounds(window, cx);
        let in_transition = fs || self.in_fullscreen_exit_grace();
        let resolved =
            resolve_windowed_display_bounds(raw, self.chrome.last_windowed_display, in_transition);
        if !in_transition {
            self.chrome.last_windowed_display = Some(raw);
        }
        resolved
    }

    pub(super) fn record_windowed_display(&mut self, window: &Window, cx: &App) {
        if !window.is_fullscreen() && !self.in_fullscreen_exit_grace() {
            self.chrome.last_windowed_display = Some(active_display_work_bounds(window, cx));
        }
    }

    /// Synchronizes the platform aspect-ratio lock and fits the windowed frame to the active
    /// video (on video open/rotation, fit toggle, chrome height change, or Option-A sidebar toggle).
    pub(in crate::ui) fn sync_window_fit(&mut self, window: &Window, cx: &mut Context<Self>) {
        let enabled = self.effective_shell_config().fit_window_to_video;
        let fs = window.is_fullscreen();
        let max = !fs
            && (platform::is_window_maximized(window)
                || matches!(window.window_bounds(), gpui::WindowBounds::Maximized(_)));
        let pending_mode =
            self.chrome.pending_initial_fullscreen || self.chrome.pending_initial_maximized;
        let (chrome_w, chrome_h) = self.fit_chrome_insets(cx);
        let video = self.active_video_display_size();

        let desired_lock = if enabled && !fs && !max && !pending_mode {
            video.map(|(vw, vh)| platform::WindowAspectLock {
                aspect: vw / vh,
                chrome_w,
                chrome_h,
            })
        } else {
            None
        };

        if !enabled || fs || max || pending_mode || video.is_none() {
            if desired_lock != self.chrome.fit.last_aspect_lock {
                platform::sync_window_aspect_lock(window, desired_lock);
                self.chrome.fit.last_aspect_lock = desired_lock;
            }
            self.chrome.fit.last_enabled = enabled;
            self.chrome.fit.applied_sidebar_w = chrome_w;
            self.chrome.fit.applied_chrome_h = chrome_h;
            if video.is_none() {
                self.chrome.fit.fitted_video = None;
            }
            if !enabled || fs || max || video.is_none() {
                self.chrome.fit.settle_task = None;
            }
            return;
        }
        // Defer while the user is actively dragging the sidebar resize handle or waiting for a
        // post-fullscreen bounds restore.
        if self.chrome.resizing_dir.is_some() || self.chrome.pending_window_bounds.is_some() {
            return;
        }

        let Some((vw, vh)) = video else {
            return;
        };
        let video_key = self.fit_video_key((vw, vh));
        let turned_on = !self.chrome.fit.last_enabled;
        let video_changed = self.chrome.fit.fitted_video != Some(video_key);
        let sidebar_changed = (chrome_w - self.chrome.fit.applied_sidebar_w).abs() > 0.5;
        let chrome_h_changed = (chrome_h - self.chrome.fit.applied_chrome_h).abs() > 0.5;

        let b = window.bounds();
        let actual_current = WindowRect {
            x: f32::from(b.origin.x),
            y: f32::from(b.origin.y),
            w: f32::from(b.size.width),
            h: f32::from(b.size.height),
        };
        if !actual_current.has_positive_geometry() {
            return;
        }
        let effective_current = self
            .chrome
            .fit
            .pending_bounds_target
            .unwrap_or(actual_current);
        let below_min = !effective_current.is_valid();
        let display = self.effective_windowed_display(window, cx, false);
        let work = display.usable_work_rect();

        let target = if video_changed || turned_on || chrome_h_changed || below_min {
            let desired_video = if !turned_on && !below_min {
                self.chrome.fit.user_desired_video_size
            } else {
                None
            };
            Some(WindowRect::from_fit(compute_fitted_window_rect(
                (vw, vh),
                desired_video,
                (chrome_w, chrome_h),
                work,
                MIN_WINDOW_SIZE,
                WindowFitAnchor::KeepCenter(effective_current.to_fit()),
            )))
        } else if sidebar_changed {
            Some(WindowRect::from_fit(compute_sidebar_adjusted_window_rect(
                effective_current.to_fit(),
                (vw, vh),
                self.chrome.fit.applied_sidebar_w,
                chrome_w,
                self.settings().directory_side == Side::Left,
                chrome_h,
                work,
                MIN_WINDOW_SIZE,
            )))
        } else {
            None
        };

        self.chrome.fit.fitted_video = Some(video_key);
        self.chrome.fit.last_enabled = true;
        self.chrome.fit.applied_sidebar_w = chrome_w;
        self.chrome.fit.applied_chrome_h = chrome_h;

        match resolve_window_bounds_apply(
            actual_current,
            target,
            self.chrome.fit.pending_bounds_target.is_some(),
        ) {
            WindowBoundsApplyAction::Schedule(target) => {
                self.chrome.fit.settle_task = None;
                // Clear aspect lock before resizing so AppKit never distorts `setFrame:` (e.g.
                // narrowing 480×846 to 476×846 on 9:16); `schedule_set_window_bounds` re-syncs the
                // lock immediately after `setFrame:` completes.
                if self.chrome.fit.last_aspect_lock.is_some() {
                    platform::sync_window_aspect_lock(window, None);
                    self.chrome.fit.last_aspect_lock = None;
                }
                self.schedule_set_window_bounds(window, target, cx);
            }
            WindowBoundsApplyAction::CancelPending => {
                self.cancel_pending_window_bounds_apply();
                if desired_lock != self.chrome.fit.last_aspect_lock {
                    platform::sync_window_aspect_lock(window, desired_lock);
                    self.chrome.fit.last_aspect_lock = desired_lock;
                }
            }
            WindowBoundsApplyAction::Keep => {
                if self.chrome.fit.pending_bounds_target.is_none()
                    && desired_lock != self.chrome.fit.last_aspect_lock
                {
                    platform::sync_window_aspect_lock(window, desired_lock);
                    self.chrome.fit.last_aspect_lock = desired_lock;
                }
            }
        }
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
        let enabled = self.effective_shell_config().fit_window_to_video;
        let (chrome_w, chrome_h) = self.fit_chrome_insets(cx);
        if !enabled
            || window.is_fullscreen()
            || platform::is_window_maximized(window)
            || (chrome_w <= 0.5 && chrome_h <= 0.5)
            || self.active_video_display_size().is_none()
        {
            self.chrome.fit.settle_task = None;
            return;
        }
        let window_handle = self.window_handle;
        self.chrome.fit.settle_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(140))
                .await;
            let _ = window_handle.update(cx, |_, window, app| {
                let _ = this.update(app, |this, cx| {
                    this.chrome.fit.settle_task = None;
                    if !this.effective_shell_config().fit_window_to_video
                        || window.is_fullscreen()
                        || platform::is_window_maximized(window)
                        || this.chrome.resizing_dir.is_some()
                    {
                        return;
                    }
                    let Some(video) = this.active_video_display_size() else {
                        return;
                    };
                    let (cw, ch) = this.fit_chrome_insets(cx);
                    if cw <= 0.5 && ch <= 0.5 {
                        return;
                    }
                    let b = window.bounds();
                    let current = WindowRect {
                        x: f32::from(b.origin.x),
                        y: f32::from(b.origin.y),
                        w: f32::from(b.size.width),
                        h: f32::from(b.size.height),
                    };
                    if !current.has_positive_geometry() {
                        return;
                    }
                    let work = this
                        .effective_windowed_display(window, cx, false)
                        .usable_work_rect();
                    let cur_vw = (current.w - cw).max(1.0);
                    let cur_vh = (cur_vw / (video.0 / video.1)).max(1.0);
                    let target = WindowRect::from_fit(compute_fitted_window_rect(
                        video,
                        Some((cur_vw, cur_vh)),
                        (cw, ch),
                        work,
                        MIN_WINDOW_SIZE,
                        WindowFitAnchor::KeepCenter(current.to_fit()),
                    ));
                    if !current.approx_eq_within(target, 1.0) {
                        this.schedule_set_window_bounds(window, target, cx);
                    }
                });
            });
        }));
    }

    pub(super) fn cancel_pending_window_bounds_apply(&mut self) {
        self.chrome.fit.bounds_apply_seq = self.chrome.fit.bounds_apply_seq.wrapping_add(1);
        self.chrome.fit.pending_bounds_target = None;
        self.chrome.fit.bounds_apply_task = None;
    }

    pub(super) fn schedule_set_window_bounds(
        &mut self,
        window: &Window,
        target: WindowRect,
        cx: &mut Context<Self>,
    ) {
        let next_deadline = Instant::now() + Duration::from_millis(450);
        self.chrome.ignore_custom_bounds_until = Some(
            self.chrome
                .ignore_custom_bounds_until
                .map_or(next_deadline, |prev| prev.max(next_deadline)),
        );
        if platform::IS_MACOS && self.chrome.fit.last_aspect_lock.is_some() {
            platform::sync_window_aspect_lock(window, None);
            self.chrome.fit.last_aspect_lock = None;
        }
        let Some(apply) =
            platform::prepare_set_window_bounds(window, target.x, target.y, target.w, target.h)
        else {
            self.cancel_pending_window_bounds_apply();
            return;
        };
        let seq = self.chrome.fit.bounds_apply_seq.wrapping_add(1);
        self.chrome.fit.bounds_apply_seq = seq;
        self.chrome.fit.pending_bounds_target = Some(target);
        let window_handle = self.window_handle;
        self.chrome.fit.bounds_apply_task = Some(cx.spawn(async move |this, cx| {
            let should_apply = this
                .update(cx, |this, _| {
                    if this.chrome.fit.bounds_apply_seq != seq {
                        return false;
                    }
                    this.chrome.fit.pending_bounds_target = None;
                    true
                })
                .unwrap_or(false);
            if !should_apply {
                return;
            }
            apply();
            let _ = window_handle.update(cx, |_, window, app| {
                let _ = this.update(app, |this, cx| {
                    if this.chrome.fit.bounds_apply_seq == seq {
                        this.chrome.fit.bounds_apply_task = None;
                    }
                    this.sync_window_fit(window, cx);
                });
            });
        }));
    }

    /// Executes the `Enter` 3-state window cycle (`DefaultCentered -> LastCustom -> Fullscreen`,
    /// strictly excluding `Maximized` and skipping any duplicate states).
    pub(in crate::ui) fn perform_window_size_cycle(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.has_blocking_overlay() {
            return;
        }
        let fs = window.is_fullscreen();
        if fs && self.chrome.pending_window_bounds.is_some() {
            return;
        }
        let display = self.effective_windowed_display(window, cx, fs);
        let default_centered = self.default_centered_rect_for_display(display, cx);
        let fit_enabled = self.effective_shell_config().fit_window_to_video;
        let fit_video = fit_enabled
            .then(|| {
                self.active_video_display_size()
                    .map(|video| (video, self.fit_chrome_insets(cx)))
            })
            .flatten();
        let max = !fs && platform::is_window_maximized(window);
        let current = if fs {
            CurrentWindowPresentation::Fullscreen
        } else if max {
            CurrentWindowPresentation::Maximized
        } else {
            let b = window.bounds();
            let rect = WindowRect {
                x: f32::from(b.origin.x),
                y: f32::from(b.origin.y),
                w: f32::from(b.size.width),
                h: f32::from(b.size.height),
            };
            // When fit-to-video is enabled, `snapshot_window_state` already records genuine user
            // moves/resizes into `custom_window_bounds`; never overwrite that with an auto-fitted
            // or screen-height-clamped portrait rectangle.
            if !fit_enabled && rect.is_valid() && !rect.approx_eq(default_centered) {
                self.chrome.custom_window_bounds = Some(CustomWindowBounds::from_rect(rect));
            }
            CurrentWindowPresentation::Windowed(rect)
        };
        let resolved_custom = resolve_custom_rect_for_fit(
            self.chrome.custom_window_bounds,
            display,
            default_centered,
            fit_video,
        );
        match next_window_cycle_target(current, default_centered, resolved_custom) {
            WindowCycleTarget::DefaultCentered(target) => {
                self.chrome.pending_initial_fullscreen = false;
                self.chrome.pending_initial_maximized = false;
                self.chrome.fit.user_desired_video_size = None;
                let (cw, ch) = self.fit_chrome_insets(cx);
                self.chrome.fit.applied_sidebar_w = cw;
                self.chrome.fit.applied_chrome_h = ch;
                if fs {
                    self.chrome.pending_window_bounds = Some(PendingWindowBounds::DefaultCentered);
                    self.chrome.ignore_custom_bounds_until =
                        Some(Instant::now() + Duration::from_millis(800));
                    platform::exit_fullscreen_unmaximized(window);
                } else {
                    self.schedule_set_window_bounds(window, target, cx);
                }
            }
            WindowCycleTarget::LastCustom(target) => {
                self.chrome.pending_initial_fullscreen = false;
                self.chrome.pending_initial_maximized = false;
                let (cw, ch) = self.fit_chrome_insets(cx);
                self.chrome.fit.user_desired_video_size = self
                    .chrome
                    .custom_window_bounds
                    .map(|c| ((c.size.0 - cw).max(1.0), (c.size.1 - ch).max(1.0)))
                    .or(Some(((target.w - cw).max(1.0), (target.h - ch).max(1.0))));
                self.chrome.fit.applied_sidebar_w = cw;
                self.chrome.fit.applied_chrome_h = ch;
                if fs {
                    self.chrome.pending_window_bounds = Some(PendingWindowBounds::Exact(target));
                    self.chrome.ignore_custom_bounds_until =
                        Some(Instant::now() + Duration::from_millis(800));
                    platform::exit_fullscreen_unmaximized(window);
                } else {
                    self.schedule_set_window_bounds(window, target, cx);
                }
            }
            WindowCycleTarget::Fullscreen => {
                self.chrome.pending_initial_fullscreen = false;
                self.chrome.pending_window_bounds = None;
                self.cancel_pending_window_bounds_apply();
                self.chrome.ignore_custom_bounds_until =
                    Some(Instant::now() + Duration::from_millis(600));
                self.chrome.fit.last_aspect_lock = None;
                platform::sync_window_aspect_lock(window, None);
                platform::toggle_fullscreen(window, self.settings().always_on_top);
            }
        }
    }

    pub(super) fn snapshot_window_state(&mut self, window: &Window, cx: &App) -> bool {
        let mut user_resized_now = false;
        let wb = window.window_bounds();
        let fs = window.is_fullscreen();
        let max = !fs
            && (platform::is_window_maximized(window)
                || matches!(wb, gpui::WindowBounds::Maximized(_)));
        if fs {
            self.chrome.pending_initial_fullscreen = false;
        }
        if max {
            self.chrome.pending_initial_maximized = false;
        }
        if !fs
            && !max
            && !self.chrome.pending_initial_fullscreen
            && !self.chrome.pending_initial_maximized
        {
            let display = self.effective_windowed_display(window, cx, false);
            let default_centered = self.default_centered_rect_for_display(display, cx);
            let b = window.bounds();
            let rect = WindowRect {
                x: f32::from(b.origin.x),
                y: f32::from(b.origin.y),
                w: f32::from(b.size.width),
                h: f32::from(b.size.height),
            };
            if rect.is_valid() {
                let prev_size = self.chrome.last_window_size;
                let prev_origin = self.chrome.last_window_origin;
                self.chrome.last_window_size = Some((rect.w, rect.h));
                self.chrome.last_window_origin = Some((rect.x, rect.y));
                let programmatic = self.chrome.pending_window_bounds.is_some()
                    || self.in_fullscreen_exit_grace()
                    || self
                        .chrome
                        .ignore_custom_bounds_until
                        .is_some_and(|until| Instant::now() < until);
                if !programmatic {
                    let size_changed = prev_size.is_some_and(|(pw, ph)| {
                        (pw - rect.w).abs() > 2.0 || (ph - rect.h).abs() > 2.0
                    });
                    let origin_changed = prev_origin.is_some_and(|(px, py)| {
                        (px - rect.x).abs() > 2.0 || (py - rect.y).abs() > 2.0
                    });
                    if size_changed {
                        let (cw, ch) = self.fit_chrome_insets(cx);
                        self.chrome.fit.user_desired_video_size =
                            Some(((rect.w - cw).max(1.0), (rect.h - ch).max(1.0)));
                        user_resized_now = true;
                    }
                    let user_adjusted = !self.effective_shell_config().fit_window_to_video
                        || size_changed
                        || origin_changed;
                    if user_adjusted && !rect.approx_eq(default_centered) {
                        self.chrome.custom_window_bounds =
                            Some(CustomWindowBounds::from_rect(rect));
                    }
                }
            }
        } else if self.chrome.last_window_size.is_none() {
            let restore = wb.get_bounds();
            let rect = WindowRect {
                x: f32::from(restore.origin.x),
                y: f32::from(restore.origin.y),
                w: f32::from(restore.size.width),
                h: f32::from(restore.size.height),
            };
            if rect.is_valid() {
                self.chrome.last_window_size = Some((rect.w, rect.h));
                self.chrome.last_window_origin = Some((rect.x, rect.y));
                if self.chrome.custom_window_bounds.is_none() {
                    let display = resolve_windowed_display_bounds(
                        active_display_work_bounds(window, cx),
                        self.chrome.last_windowed_display,
                        fs,
                    );
                    let default_centered = self.default_centered_rect_for_display(display, cx);
                    if !rect.approx_eq(default_centered) {
                        self.chrome.custom_window_bounds =
                            Some(CustomWindowBounds::from_rect(rect));
                    }
                }
            }
        }
        self.chrome.last_window_fullscreen = fs || self.chrome.pending_initial_fullscreen;
        self.chrome.last_window_maximized =
            !self.chrome.last_window_fullscreen && (max || self.chrome.pending_initial_maximized);
        user_resized_now
    }

    pub(super) fn sync_fullscreen(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let fs = window.is_fullscreen();
        if fs == self.chrome.fullscreen {
            if !platform::IS_MACOS && !window.is_window_hovered() {
                self.on_window_pointer_exit(window, cx);
            }
            return;
        }
        self.chrome.fullscreen = fs;
        self.app.set_window_fullscreen(fs);
        let fs_out = self.app.broadcast_plugin_state_changed(Instant::now());
        self.apply_plugin_outcome(fs_out, Some(window), cx);
        self.broadcast_workspace_changed_now(Some(window), cx);
        self.overlays.dir_popup = DirectoryPopup::Hidden;
        self.sync_view_timer(cx);
        let pos = window.mouse_position();
        self.chrome.mouse_pos = Some(pos);
        self.chrome.last_pointer_pos = Some(pos);
        if !self.sidebar_is_visible() && self.text_inputs.search_focus.is_focused(window) {
            self.focus.focus(window);
        }
        self.close_app_menu();
        self.overlays.close_menus();
        let t = ThemeTokens::of(cx);
        let vp = window.viewport_size();
        let in_top_hot = fs
            && !self.has_blocking_overlay()
            && pos.x >= px(0.)
            && pos.x < vp.width
            && pos.y >= px(0.)
            && pos.y <= px(f32::from(t.control_h_md) + FLOAT_GAP + 12.);
        self.chrome.titlebar_hover = in_top_hot;
        // Clear `chrome_visible` before probing so stale pre-transition `dock_bounds`
        // cannot hold the bottom dock open upon entering fullscreen.
        self.chrome.chrome_visible = false;
        self.chrome.chrome_visible =
            fs && !self.has_blocking_overlay() && self.pointer_in_dock_reveal_zone(pos, vp, t);
        self.chrome.cursor_visible = true;
        let now = Instant::now();
        self.chrome.last_activity = now;
        self.chrome.last_cursor_activity = now;
        platform::sync_fullscreen_shell(window, fs, self.settings().always_on_top);
        if platform::IS_MACOS {
            self.chrome.traffic_lights_epoch = self.chrome.traffic_lights_epoch.wrapping_add(1);
            self.sync_macos_traffic_lights(window, cx);
        }
        if fs {
            self.chrome.fullscreen_exit_grace_until = None;
            self.cancel_pending_window_bounds_apply();
            self.arm_chrome_hide(cx);
            self.sync_window_fit(window, cx);
        } else {
            // Keep pre-fullscreen desktop work bounds authoritative across macOS Space exit
            // frames where `NSScreen.visibleFrame` still briefly omits the Dock.
            self.chrome.fullscreen_exit_grace_until =
                Some(Instant::now() + Duration::from_millis(800));
            let pending = self.chrome.pending_window_bounds.take();
            if self.auto_hide_chrome_active() && self.chrome.chrome_visible {
                self.arm_chrome_hide(cx);
            }
            if let Some(pending) = pending {
                let target = match pending {
                    PendingWindowBounds::DefaultCentered => {
                        let display = self.effective_windowed_display(window, cx, true);
                        let target = self.default_centered_rect_for_display(display, cx);
                        // Stale video or fullscreen insets would make the later sync_window_fit
                        // in this sync_window_and_viewport overwrite centering with a KeepCenter
                        // refit anchored to AppKit's restored pre-fullscreen frame.
                        self.chrome.fit.fitted_video = self
                            .active_video_display_size()
                            .map(|video| self.fit_video_key(video));
                        let (chrome_w, chrome_h) = self.fit_chrome_insets(cx);
                        self.chrome.fit.applied_sidebar_w = chrome_w;
                        self.chrome.fit.applied_chrome_h = chrome_h;
                        self.chrome.fit.last_enabled =
                            self.effective_shell_config().fit_window_to_video;
                        target
                    }
                    PendingWindowBounds::Exact(rect) => rect,
                };
                self.schedule_set_window_bounds(window, target, cx);
            } else {
                self.sync_window_fit(window, cx);
            }
        }
        self.sync_viewport_effects(cx);
        self.notify_ui(cx);
    }

    /// Reveals the auto-hidden bottom dock (and wakes the fullscreen cursor) and resets
    /// the hide countdown. Only call from bottom-zone hover, dock interactions, or explicit
    /// theme/chrome-style switches.
    pub(in crate::ui) fn reveal_dock(&mut self, cx: &mut Context<Self>) {
        let now = Instant::now();
        self.chrome.last_activity = now;
        self.chrome.last_cursor_activity = now;
        let mut dirty = false;
        let mut effects_changed = false;
        if !self.chrome.chrome_visible {
            self.chrome.chrome_visible = true;
            effects_changed = true;
            dirty = true;
        }
        if !self.chrome.cursor_visible {
            self.chrome.cursor_visible = true;
            dirty = true;
        }
        if effects_changed {
            self.sync_viewport_effects(cx);
        }
        if dirty {
            self.notify_ui(cx);
        }
        self.arm_chrome_hide(cx);
    }

    /// Wakes the fullscreen mouse cursor without popping up the bottom dock, and ensures
    /// the auto-hide loop is armed if either the cursor or dock is currently visible.
    pub(in crate::ui) fn wake_cursor(&mut self, cx: &mut Context<Self>) {
        self.chrome.last_cursor_activity = Instant::now();
        if self.chrome.fullscreen && !self.chrome.cursor_visible {
            self.chrome.cursor_visible = true;
            self.notify_ui(cx);
        }
        self.arm_chrome_hide(cx);
    }

    /// Refreshes the dock hide countdown only if the dock is already visible (never reveals
    /// a hidden dock), while also waking the fullscreen cursor and arming the hide timer.
    pub(in crate::ui) fn touch_dock_if_visible(&mut self, cx: &mut Context<Self>) {
        if self.chrome.chrome_visible {
            self.chrome.last_activity = Instant::now();
        }
        self.wake_cursor(cx);
    }

    pub(in crate::ui) fn macos_titlebar_hover_poll_active(&self) -> bool {
        should_poll_macos_titlebar_hover(
            platform::IS_MACOS,
            self.shell_presentation(),
            self.chrome.titlebar_hover,
        )
    }

    pub(super) fn arm_chrome_hide(&mut self, cx: &mut Context<Self>) {
        let needs_timer = (self.auto_hide_chrome_active() && self.chrome.chrome_visible)
            || (self.chrome.fullscreen && self.chrome.cursor_visible)
            || self.macos_titlebar_hover_poll_active();
        if needs_timer && !self.chrome.hide_armed {
            self.chrome.hide_armed = true;
            let window_handle = self.window_handle;
            cx.spawn(async move |this, cx| {
                loop {
                    let wait = window_handle
                        .update(cx, |_, window, app| {
                            this.update(app, |this, cx| this.hide_check(window, cx))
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
            })
            .detach();
        }
    }

    fn hide_check(&mut self, window: &Window, cx: &mut Context<Self>) -> Option<Duration> {
        if platform::IS_MACOS
            && (self.chrome.mouse_pos.is_some()
                || self.chrome.titlebar_hover
                || self.catalog_ui.hovered_queue_row.is_some()
                || self.catalog_ui.hovered_recent_row.is_some())
            && !platform::is_cursor_inside_window(window)
        {
            self.on_window_pointer_exit(window, cx);
        }
        let t = ThemeTokens::of(cx);
        let over_dock = match (self.chrome.mouse_pos, self.chrome.probes.dock_bounds.get()) {
            (Some(p), Some(b)) => b.contains(&p),
            _ => false,
        };
        let over_filmstrip = match (
            self.chrome.mouse_pos,
            self.chrome.probes.filmstrip_bounds.get(),
        ) {
            (Some(p), Some(b)) => b.contains(&p),
            _ => false,
        };
        let over_info = self.overlays.info_open
            && match (self.chrome.mouse_pos, self.chrome.probes.info_bounds.get()) {
                (Some(p), Some(b)) => b.contains(&p),
                _ => false,
            };
        let over_frameless_tb = self.overlay_titlebar_enabled() && self.chrome.titlebar_hover;
        let in_dock_zone = !self.has_blocking_overlay()
            && self
                .chrome
                .mouse_pos
                .is_some_and(|p| self.pointer_in_dock_reveal_zone(p, window.viewport_size(), t));

        let hide_ms = self.settings().fullscreen_hide_ms;
        debug_assert!(
            (iris_core::settings::MIN_FULLSCREEN_HIDE_MS
                ..=iris_core::settings::MAX_FULLSCREEN_HIDE_MS)
                .contains(&hide_ms)
        );
        let delay = Duration::from_millis(hide_ms);

        let mut next_wait: Option<Duration> = None;
        let mut schedule = |wait: Duration| {
            next_wait = Some(match next_wait {
                Some(cur) => cur.min(wait),
                None => wait,
            });
        };
        let mut dirty = false;
        let mut effects_changed = false;

        if self.auto_hide_chrome_active() && self.chrome.chrome_visible {
            let dock_held_by_interaction = self.overlays.popover.is_some()
                || self.chrome.scrub.seeking
                || self.chrome.scrub.dragging_volume;
            let dock_held_by_pointer = self.plugin_ui.active_slider_drag.is_some()
                || (!self.has_blocking_overlay() && (over_dock || over_filmstrip))
                || in_dock_zone;
            if dock_held_by_interaction {
                // Re-armed explicitly when the popover, seek, or volume drag ends.
            } else if dock_held_by_pointer {
                if platform::IS_MACOS || self.plugin_ui.active_slider_drag.is_some() {
                    schedule(Duration::from_millis(250));
                }
            } else {
                let idle = self.chrome.last_activity.elapsed();
                if idle < delay {
                    schedule(delay - idle);
                } else {
                    self.chrome.chrome_visible = false;
                    self.chrome.scrub.timeline_hover = false;
                    if let Some(pos) = self.chrome.mouse_pos {
                        self.chrome.last_pointer_pos = Some(pos);
                    }
                    effects_changed = true;
                    dirty = true;
                }
            }
        }

        if self.chrome.fullscreen && self.chrome.cursor_visible {
            let cursor_held_by_interaction = self.has_blocking_overlay()
                || self.overlays.dir_popup.is_open()
                || self.chrome.resizing_dir.is_some()
                || self.chrome.scrub.seeking
                || self.chrome.scrub.dragging_volume
                || self.chrome.scrub.scrollbar_drag.is_some();
            let cursor_held_by_pointer = self.plugin_ui.active_slider_drag.is_some()
                || over_dock
                || over_filmstrip
                || over_info
                || over_frameless_tb;
            if cursor_held_by_interaction {
                // Re-armed explicitly when the overlay, sidebar popup, or drag ends.
            } else if cursor_held_by_pointer {
                if platform::IS_MACOS || self.plugin_ui.active_slider_drag.is_some() {
                    schedule(Duration::from_millis(250));
                }
            } else {
                let idle = self.chrome.last_cursor_activity.elapsed();
                if idle < delay {
                    schedule(delay - idle);
                } else {
                    self.chrome.cursor_visible = false;
                    if let Some(pos) = self.chrome.mouse_pos {
                        self.chrome.last_pointer_pos = Some(pos);
                    }
                    dirty = true;
                }
            }
        }

        if self.macos_titlebar_hover_poll_active() {
            schedule(Duration::from_millis(120));
        }

        if effects_changed {
            self.sync_viewport_effects(cx);
        }
        if dirty {
            self.notify_ui(cx);
        }
        if next_wait.is_none() {
            self.chrome.hide_armed = false;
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

    fn push_toast(
        &mut self,
        msg: SharedString,
        is_error: bool,
        duration: Duration,
        cx: &mut Context<Self>,
    ) {
        self.chrome.toast = Some(msg);
        self.chrome.toast_is_error = is_error;
        self.chrome.toast_seq += 1;
        let seq = self.chrome.toast_seq;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(duration).await;
            let _ = this.update(cx, |this, cx| {
                if this.chrome.toast_seq == seq {
                    this.chrome.toast = None;
                    this.chrome.toast_is_error = false;
                    this.notify_ui(cx);
                }
            });
        })
        .detach();
        self.notify_ui(cx);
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
        self.chrome.osd = Some(msg.into());
        self.chrome.osd_seq += 1;
        let seq = self.chrome.osd_seq;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(duration).await;
            let _ = this.update(cx, |this, cx| {
                if this.chrome.osd_seq == seq {
                    this.chrome.osd = None;
                    this.notify_ui(cx);
                }
            });
        })
        .detach();
        self.notify_ui(cx);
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

fn active_display_work_bounds(window: &Window, cx: &App) -> platform::DisplayWorkBounds {
    if let Some(bounds) = platform::active_display_bounds(window) {
        return bounds;
    }
    if let Some(display) = window.display(cx) {
        let b = display.bounds();
        return platform::DisplayWorkBounds {
            x: f32::from(b.origin.x),
            y: f32::from(b.origin.y),
            w: f32::from(b.size.width),
            h: f32::from(b.size.height),
            top_inset: 0.,
            left_inset: 0.,
            right_inset: 0.,
            bottom_inset: 0.,
        };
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

#[cfg(test)]
mod tests {
    use super::{
        CurrentWindowPresentation, CustomWindowBounds, DOCK_REVEAL_MARGIN, DirectoryPopup,
        DirectoryZone, DockRevealZoneInput, WindowBoundsApplyAction, WindowCycleTarget, WindowRect,
        centered_rect_in_display, next_window_cycle_target, pointer_in_dock_reveal_zone,
        resolve_custom_rect, resolve_custom_rect_for_fit, resolve_window_bounds_apply,
        resolve_windowed_display_bounds, should_wake_chrome,
    };
    use crate::platform::DisplayWorkBounds;
    use gpui::{Bounds, px};
    use iris_app::{
        MIN_WINDOW_SIZE, WindowFitAnchor, compute_fitted_window_rect,
        compute_sidebar_adjusted_window_rect,
    };
    use iris_core::settings::{DEFAULT_WINDOW_SIZE, Side};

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
    }

    #[test]
    fn window_size_cycle_deduplicates_and_excludes_maximized() {
        let display = DisplayWorkBounds {
            x: 0.,
            y: 0.,
            w: 1920.,
            h: 1080.,
            top_inset: 25.,
            left_inset: 0.,
            right_inset: 0.,
            bottom_inset: 0.,
        };
        let def = centered_rect_in_display(DEFAULT_WINDOW_SIZE, display);
        assert_eq!(
            def,
            WindowRect {
                x: 320.,
                y: 140.,
                w: 1280.,
                h: 800.
            }
        );

        // 1. Cold startup (no custom bounds): collapses to 2 states (DefaultCentered <-> Fullscreen).
        assert_eq!(
            next_window_cycle_target(CurrentWindowPresentation::Windowed(def), def, None),
            WindowCycleTarget::Fullscreen
        );
        assert_eq!(
            next_window_cycle_target(CurrentWindowPresentation::Fullscreen, def, None),
            WindowCycleTarget::DefaultCentered(def)
        );

        // 2. Duplicate custom bounds within 8px tolerance of DefaultCentered -> collapsed cleanly.
        let near_def = CustomWindowBounds {
            origin: Some((324., 143.)),
            size: (1285., 796.),
        };
        assert_eq!(resolve_custom_rect(Some(near_def), display, def), None);

        // 3. Distinct custom windowed bounds: full 3-state cycle Default -> LastCustom -> Fullscreen -> Default.
        let custom = CustomWindowBounds {
            origin: Some((100., 120.)),
            size: (1440., 860.),
        };
        let resolved = resolve_custom_rect(Some(custom), display, def).unwrap();
        assert_eq!(
            resolved,
            WindowRect {
                x: 100.,
                y: 120.,
                w: 1440.,
                h: 860.,
            }
        );
        assert_eq!(
            next_window_cycle_target(
                CurrentWindowPresentation::Windowed(def),
                def,
                Some(resolved)
            ),
            WindowCycleTarget::LastCustom(resolved)
        );
        assert_eq!(
            next_window_cycle_target(
                CurrentWindowPresentation::Windowed(resolved),
                def,
                Some(resolved),
            ),
            WindowCycleTarget::Fullscreen
        );
        assert_eq!(
            next_window_cycle_target(CurrentWindowPresentation::Fullscreen, def, Some(resolved)),
            WindowCycleTarget::DefaultCentered(def)
        );

        // 4. Startup inherited Fullscreen with saved custom: Fullscreen -> DefaultCentered -> LastCustom -> Fullscreen
        //    (never duplicates State 2 and State 3!).
        let step1 =
            next_window_cycle_target(CurrentWindowPresentation::Fullscreen, def, Some(resolved));
        assert_eq!(step1, WindowCycleTarget::DefaultCentered(def));
        let step2 = next_window_cycle_target(
            CurrentWindowPresentation::Windowed(def),
            def,
            Some(resolved),
        );
        assert_eq!(step2, WindowCycleTarget::LastCustom(resolved));
        let step3 = next_window_cycle_target(
            CurrentWindowPresentation::Windowed(resolved),
            def,
            Some(resolved),
        );
        assert_eq!(step3, WindowCycleTarget::Fullscreen);

        // 5. Maximized window exits to Fullscreen and never cycles back into Maximized.
        assert_eq!(
            next_window_cycle_target(CurrentWindowPresentation::Maximized, def, Some(resolved)),
            WindowCycleTarget::Fullscreen
        );
        assert_eq!(
            next_window_cycle_target(CurrentWindowPresentation::Maximized, def, None),
            WindowCycleTarget::Fullscreen
        );

        // 6. Disconnected monitor custom origin re-centers custom size onto active display cleanly;
        //    notched short display clamps DefaultCentered below menu bar `top_inset`.
        let unplugged = CustomWindowBounds {
            origin: Some((4200., 120.)),
            size: (1100., 700.),
        };
        let recentered = resolve_custom_rect(Some(unplugged), display, def).unwrap();
        assert_eq!(
            recentered,
            WindowRect {
                x: 410.,
                y: 190.,
                w: 1100.,
                h: 700.
            }
        );

        let notched = DisplayWorkBounds {
            x: 0.,
            y: 0.,
            w: 1440.,
            h: 840.,
            top_inset: 37.,
            left_inset: 0.,
            right_inset: 0.,
            bottom_inset: 0.,
        };
        let notched_def = centered_rect_in_display(DEFAULT_WINDOW_SIZE, notched);
        assert!(notched_def.y >= 37.);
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
                let zone = |distance: f32, y: f32| {
                    let x = if side == Side::Left {
                        distance
                    } else {
                        width - distance
                    };
                    DirectoryZone::at(gpui::point(px(x), px(y)), viewport, px(44.), side, px(280.))
                };
                assert_eq!(zone(1., 0.), Edge);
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

    #[test]
    fn window_fit_cycle_uses_desktop_work_area_refits_last_custom_and_recovers_narrow_windows() {
        // 1. macOS 1470×956 with permanent Dock: desktop usable work area (0, 34, 1470, 846) vs
        //    fullscreen Space visibleFrame (0, 33, 1470, 923) without Dock deduction.
        let desktop = DisplayWorkBounds {
            x: 0.,
            y: 0.,
            w: 1470.,
            h: 956.,
            top_inset: 34.,
            left_inset: 0.,
            right_inset: 0.,
            bottom_inset: 76.,
        };
        let fullscreen_space = DisplayWorkBounds {
            x: 0.,
            y: 0.,
            w: 1470.,
            h: 956.,
            top_inset: 33.,
            left_inset: 0.,
            right_inset: 0.,
            bottom_inset: 0.,
        };
        let resolved_display =
            resolve_windowed_display_bounds(fullscreen_space, Some(desktop), true);
        assert_eq!(resolved_display, desktop);

        let def_16_9 = WindowRect::from_fit(compute_fitted_window_rect(
            (1280., 720.),
            None,
            (0., 0.),
            resolved_display.usable_work_rect(),
            MIN_WINDOW_SIZE,
            WindowFitAnchor::CenterInWorkArea,
        ));
        assert_eq!(
            def_16_9,
            WindowRect {
                x: 95.,
                y: 97.,
                w: 1280.,
                h: 720.,
            }
        );
        let def_9_16 = WindowRect::from_fit(compute_fitted_window_rect(
            (720., 1280.),
            None,
            (0., 0.),
            resolved_display.usable_work_rect(),
            MIN_WINDOW_SIZE,
            WindowFitAnchor::CenterInWorkArea,
        ));
        assert_eq!(
            def_9_16,
            WindowRect {
                x: 495.,
                y: 34.,
                w: 480.,
                h: 846.,
            }
        );

        // 2. LastCustom recorded from a 16:9 video re-fits cleanly to a 9:16 video (no black bars),
        //    and deduplicates when the re-fitted rect equals DefaultCentered.
        let custom_16_9 = CustomWindowBounds {
            origin: Some((95., 118.)),
            size: (1280., 720.),
        };
        assert_eq!(
            resolve_custom_rect_for_fit(
                Some(custom_16_9),
                desktop,
                def_9_16,
                Some(((720., 1280.), (0., 0.))),
            ),
            None
        );

        // Smaller custom 16:9 window on the left side re-fits to a 4:3 video preserving center & area.
        let custom_small = CustomWindowBounds {
            origin: Some((40., 100.)),
            size: (640., 360.),
        };
        let def_4_3 = WindowRect::from_fit(compute_fitted_window_rect(
            (960., 720.),
            None,
            (0., 0.),
            desktop.usable_work_rect(),
            MIN_WINDOW_SIZE,
            WindowFitAnchor::CenterInWorkArea,
        ));
        let fitted_custom_4_3 = resolve_custom_rect_for_fit(
            Some(custom_small),
            desktop,
            def_4_3,
            Some(((960., 720.), (0., 0.))),
        )
        .expect("distinct custom rect should remain selectable");
        assert!(fitted_custom_4_3.is_valid());
        assert!(((fitted_custom_4_3.w / fitted_custom_4_3.h) - (4.0 / 3.0)).abs() < 0.02);

        // 3. A window narrower than 480 (e.g. 476×846 or 405×720) still has positive geometry
        //    so fitting never freezes and recovers to a valid >= 480×300 target on the next video.
        let squeezed = WindowRect {
            x: 475.,
            y: 34.,
            w: 476.,
            h: 846.,
        };
        assert!(!squeezed.is_valid());
        assert!(squeezed.has_positive_geometry());
        let recovered = WindowRect::from_fit(compute_fitted_window_rect(
            (1280., 720.),
            None,
            (0., 0.),
            desktop.usable_work_rect(),
            MIN_WINDOW_SIZE,
            WindowFitAnchor::KeepCenter(squeezed.to_fit()),
        ));
        assert!(recovered.is_valid());
        assert_eq!(recovered.w, 1280.);
        assert_eq!(recovered.h, 720.);

        // 4. Portrait LastCustom height-clamping must NOT shrink subsequent landscape videos
        //    when the unclamped user_desired_video_size (1000×563) is preserved across switches.
        let desired_custom = (1000., 563.);
        let portrait_clamped = WindowRect::from_fit(compute_fitted_window_rect(
            (720., 1280.),
            Some(desired_custom),
            (0., 0.),
            desktop.usable_work_rect(),
            MIN_WINDOW_SIZE,
            WindowFitAnchor::KeepCenter(
                WindowRect {
                    x: 79.,
                    y: 118.,
                    w: 1000.,
                    h: 563.,
                }
                .to_fit(),
            ),
        ));
        assert_eq!((portrait_clamped.w, portrait_clamped.h), (480., 846.));
        // Switching back to 16:9 reuses unclamped `desired_custom` (1000×563), NOT clamped 480×846!
        let restored_landscape = WindowRect::from_fit(compute_fitted_window_rect(
            (1280., 720.),
            Some(desired_custom),
            (0., 0.),
            desktop.usable_work_rect(),
            MIN_WINDOW_SIZE,
            WindowFitAnchor::KeepCenter(portrait_clamped.to_fit()),
        ));
        assert!((restored_landscape.w - 1000.).abs() <= 1.0);
        assert!((restored_landscape.h - 563.).abs() <= 1.0);
    }

    #[test]
    fn rapid_sidebar_double_toggle_cancels_pending_bounds_instead_of_shrinking_or_drifting() {
        let desktop = DisplayWorkBounds {
            x: 0.,
            y: 0.,
            w: 1470.,
            h: 956.,
            top_inset: 34.,
            left_inset: 0.,
            right_inset: 0.,
            bottom_inset: 76.,
        };
        let work = desktop.usable_work_rect();

        // Issue #176 repro geometry: 852×480 video with 420pt sidebar on right and left.
        for (sidebar_on_left, start_x) in [(false, 100.), (true, 500.)] {
            let actual = WindowRect {
                x: start_x,
                y: 120.,
                w: 852.,
                h: 480.,
            };

            // First Tab (open sidebar): schedules widening by +420pt.
            let opened = WindowRect::from_fit(compute_sidebar_adjusted_window_rect(
                actual.to_fit(),
                (852., 480.),
                0.,
                420.,
                sidebar_on_left,
                0.,
                work,
                MIN_WINDOW_SIZE,
            ));
            assert_eq!(opened.w, 1272.);
            assert_eq!(opened.h, 480.);
            assert_eq!(
                resolve_window_bounds_apply(actual, Some(opened), false),
                WindowBoundsApplyAction::Schedule(opened)
            );

            // Second Tab (close sidebar) before first async resize applies: using the pending
            // target (`opened`) as effective current recovers `actual` and cancels the pending task.
            let closed = WindowRect::from_fit(compute_sidebar_adjusted_window_rect(
                opened.to_fit(),
                (852., 480.),
                420.,
                0.,
                sidebar_on_left,
                0.,
                work,
                MIN_WINDOW_SIZE,
            ));
            assert_eq!(closed, actual);
            assert_eq!(
                resolve_window_bounds_apply(actual, Some(closed), true),
                WindowBoundsApplyAction::CancelPending
            );
        }

        // Unrelated sync (`target == None`) must keep an in-flight resize intact.
        let actual = WindowRect {
            x: 100.,
            y: 120.,
            w: 852.,
            h: 480.,
        };
        assert_eq!(
            resolve_window_bounds_apply(actual, None, true),
            WindowBoundsApplyAction::Keep
        );
        assert_eq!(
            resolve_window_bounds_apply(actual, Some(actual), false),
            WindowBoundsApplyAction::Keep
        );
    }
}
