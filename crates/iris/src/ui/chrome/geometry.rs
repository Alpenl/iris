//! Window geometry, Fit-to-Video, 3-state window size cycle, and fullscreen-transition
//! state machine.
//!
//! All state transitions are kept pure/explicit so window lifecycle invariants (startup
//! fullscreen/maximized grace, post-fullscreen bounds restoration, rapid sidebar toggles,
//! and programmatic-resize protection) can be verified directly in unit tests without a
//! live GPUI `Window`.

use std::time::{Duration, Instant};

use iris_app::{
    FIT_ASPECT_DEADBAND, FitWindowRect, InitialWindowMode, InitialWindowState, MIN_WINDOW_SIZE,
    WindowFitAnchor, WindowStateSnapshot, aspect_within_deadband, compute_fitted_window_rect,
};
use iris_core::settings::{DEFAULT_WINDOW_SIZE, OpenWindowSize};

use crate::platform;
use crate::ui::actions::VideoScale;

/// Logical pixel tolerance used to deduplicate State 1 (`DefaultCentered`) and State 2 (`LastCustom`).
pub(super) const WINDOW_CYCLE_TOLERANCE: f32 = 8.0;

/// Target square viewport edge in logical pixels when fitting the window to
/// embedded album cover art in music mode (`#368`). Non-square covers preserve
/// their aspect ratio around the same viewport area while respecting
/// `MIN_WINDOW_SIZE` and the active display work area.
pub(super) const MUSIC_COVER_TARGET_SIDE: f32 = 520.0;

/// Alias for [`FitWindowRect`] (eliminating the duplicate mirror struct and `to_fit`/`from_fit` shims).
pub(super) type WindowRect = FitWindowRect;

pub(super) fn rect_is_valid(rect: WindowRect) -> bool {
    rect.x.is_finite()
        && rect.y.is_finite()
        && rect.w.is_finite()
        && rect.h.is_finite()
        && rect.w >= MIN_WINDOW_SIZE.0
        && rect.h >= MIN_WINDOW_SIZE.1
}

pub(super) fn rect_has_positive_geometry(rect: WindowRect) -> bool {
    rect.x.is_finite()
        && rect.y.is_finite()
        && rect.w.is_finite()
        && rect.h.is_finite()
        && rect.w > 0.
        && rect.h > 0.
}

pub(super) fn rect_approx_eq(a: WindowRect, b: WindowRect) -> bool {
    rect_approx_eq_within(a, b, WINDOW_CYCLE_TOLERANCE)
}

pub(super) fn rect_approx_eq_within(a: WindowRect, b: WindowRect, tol: f32) -> bool {
    (a.x - b.x).abs() <= tol
        && (a.y - b.y).abs() <= tol
        && (a.w - b.w).abs() <= tol
        && (a.h - b.h).abs() <= tol
}

pub(in crate::ui) use crate::ui::state::{
    clamp_centered_size_in_display, clamp_rect_on_display, rect_overlaps_display,
};

/// GPUI restore placement for State 2. Never stores Fullscreen or Maximized.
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

/// Only media-driven changes expire when video disappears or continuous fit stops.
/// A pending music restore also owns the normal geometry saved on shutdown.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum BoundsRequest {
    Media(WindowRect, (u64, u32, u32)),
    Explicit(WindowRect),
    MusicRestore(WindowRect),
}

impl BoundsRequest {
    pub(super) fn rect(self) -> WindowRect {
        match self {
            Self::Media(rect, _) | Self::Explicit(rect) | Self::MusicRestore(rect) => rect,
        }
    }

    fn matches_media(self, active: Option<ActiveVideoFit>) -> bool {
        match self {
            Self::Media(_, key) => active.is_some_and(|media| media.key == key),
            Self::Explicit(_) | Self::MusicRestore(_) => true,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum BoundsCompletion {
    Superseded,
    Unconfirmed,
    Confirmed,
    Recovered,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StartupMode {
    Fullscreen,
    Maximized,
}

/// Mutually exclusive window lifecycle transition phase.
///
/// Replacing four independent optional/boolean flags with one enum makes invalid combinations
/// (such as pending startup fullscreen alongside a pending fullscreen-exit bounds restore)
/// unrepresentable.
#[derive(Clone, Copy, Debug, PartialEq)]
enum WindowTransition {
    Idle,
    PendingStartup(StartupMode),
    /// Restore the saved portrait parent or recompute the desktop default on exit.
    AwaitingFullscreenExit(Option<WindowRect>),
    FullscreenExitGrace {
        until: Instant,
    },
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

fn centered_rect(desired: (f32, f32), origin: (f32, f32), size: (f32, f32)) -> WindowRect {
    let (w, h) = clamp_centered_size_in_display(desired, size.0, size.1, true);
    WindowRect {
        x: origin.0 + (size.0 - w) * 0.5,
        y: origin.1 + (size.1 - h) * 0.5,
        w,
        h,
    }
}

/// Recenter a disconnected custom window while keeping its titlebar reachable.
pub(super) fn centered_rect_in_display(
    desired: (f32, f32),
    display: platform::DisplayWorkBounds,
) -> WindowRect {
    let display = display.sanitized();
    let mut rect = centered_rect(desired, (display.x, display.y), (display.w, display.h));
    rect.y = rect.y.max(display.y + display.top_inset);
    rect
}

/// Computes State 1 (`DefaultCentered`) for `display`, fitting to `active_video` when
/// `fit_enabled` is active.
pub(super) fn default_centered_rect(
    display: platform::DisplayWorkBounds,
    fit_enabled: bool,
    active_video: Option<(f32, f32)>,
    chrome_insets: (f32, f32),
) -> WindowRect {
    let work = display.usable_work_rect();
    if fit_enabled && let Some(video) = active_video {
        return compute_fitted_window_rect(
            video,
            None,
            chrome_insets,
            work,
            MIN_WINDOW_SIZE,
            WindowFitAnchor::CenterInWorkArea,
        );
    }
    // Startup placement uses the visible desktop. Using the full screen here
    // would record an untouched startup window as a distinct LastCustom.
    centered_rect(DEFAULT_WINDOW_SIZE, (work.x, work.y), (work.w, work.h))
}

/// Test the original titlebar position before clamping the vertical origin.
/// Clamping first would make a window on a disconnected lower display look reachable.
fn restore_rect_on_display(rect: WindowRect, display: platform::DisplayWorkBounds) -> WindowRect {
    let display = display.sanitized();
    let screen = WindowRect {
        x: display.x,
        y: display.y,
        w: display.w,
        h: display.h,
    };
    let clamped = clamp_rect_on_display(
        (rect.x, rect.y),
        (rect.w, rect.h),
        screen,
        display.top_inset,
    );
    let candidate = WindowRect {
        y: rect.y,
        ..clamped
    };
    if rect_overlaps_display(candidate, screen, display.y + display.top_inset) {
        clamped
    } else {
        centered_rect_in_display((clamped.w, clamped.h), display)
    }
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
    if !cw.is_finite() || !ch.is_finite() || cw < MIN_WINDOW_SIZE.0 || ch < MIN_WINDOW_SIZE.1 {
        return None;
    }
    let raw = if let Some((x, y)) = custom.origin
        && x.is_finite()
        && y.is_finite()
    {
        restore_rect_on_display(WindowRect { x, y, w: cw, h: ch }, display)
    } else {
        centered_rect_in_display(custom.size, display)
    };
    let rect = if let Some((video, chrome)) = fit_video {
        let desired_video = ((raw.w - chrome.0).max(1.0), (raw.h - chrome.1).max(1.0));
        compute_fitted_window_rect(
            video,
            Some(desired_video),
            chrome,
            display.usable_work_rect(),
            MIN_WINDOW_SIZE,
            WindowFitAnchor::KeepCenter(raw),
        )
    } else {
        raw
    };
    if !rect_is_valid(rect) || rect_approx_eq(rect, default_centered) {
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
            if rect_approx_eq(rect, default_centered) {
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

#[derive(Clone, Copy, Debug, PartialEq)]
enum WindowBoundsApplyAction {
    Schedule(BoundsRequest),
    CancelPending,
    Keep,
}

fn resolve_window_bounds_apply(
    actual_current: WindowRect,
    target: Option<BoundsRequest>,
    has_pending_bounds: bool,
) -> WindowBoundsApplyAction {
    match target {
        Some(target) if !rect_approx_eq_within(actual_current, target.rect(), 1.0) => {
            WindowBoundsApplyAction::Schedule(target)
        }
        Some(_) if has_pending_bounds => WindowBoundsApplyAction::CancelPending,
        _ => WindowBoundsApplyAction::Keep,
    }
}

/// Computes the target windowed frame for a [`VideoScale`] (`Fit`, `Pixels(ratio)`, or
/// `Relative(ratio)`) on `work`, accounting for HiDPI `backing` scale and dynamic chrome
/// `insets` (docked sidebar, titlebar, and dock).
///
/// Single source of truth shared by `Alt+Shift+0/1/2/3/4` / `-/=` window scaling and
/// [`OpenWindowSize`] initial media sizing.
pub(super) fn video_window_target(
    scale: VideoScale,
    video: (f32, f32),
    backing: f32,
    work: iris_app::WorkRect,
    current: WindowRect,
    insets: impl Fn(f32, f32) -> (f32, f32),
) -> WindowRect {
    let backing = if backing.is_finite() && backing > 0.0 {
        backing
    } else {
        1.0
    };
    let factor = match scale {
        VideoScale::Fit => (work.w / video.0).max(work.h / video.1),
        VideoScale::Pixels(ratio) => ratio / backing,
        VideoScale::Relative(ratio) => {
            let (cw, ch) = insets(current.w, current.h);
            ratio * ((current.w - cw) / video.0).min((current.h - ch) / video.1)
        }
    };
    let mut target = current;
    // The sidebar can switch between docked and floating (or refine auto width) at the target size.
    for _ in 0..8 {
        let chrome = insets(target.w, target.h);
        target = compute_fitted_window_rect(
            video,
            Some((video.0 * factor, video.1 * factor)),
            chrome,
            work,
            MIN_WINDOW_SIZE,
            WindowFitAnchor::KeepCenter(current),
        );
        let next = insets(target.w, target.h);
        if (next.0 - chrome.0).abs() < 0.5 && (next.1 - chrome.1).abs() < 0.5 {
            break;
        }
    }
    target
}

/// Runtime tracking for `#155` window fit-to-video and interactive aspect locking.
#[derive(Default)]
struct FitTracker {
    /// A single frameless layout gesture, scoped to the load awaiting its video dimensions.
    snap_generation: Option<u64>,
    /// Last loaded-video `load_generation` for which [`OpenWindowSize`] was observed/applied,
    /// ensuring initial open sizing fires at most once per video load.
    open_size_applied_generation: Option<u64>,
    fitted_video: Option<(u64, u32, u32)>,
    /// Unclamped user-chosen video viewport size (from manual drag resize or `LastCustom`),
    /// preserved across video switches so clamping a tall portrait video never shrinks
    /// subsequent landscape videos.
    user_desired_video_size: Option<(f32, f32)>,
    applied_chrome_h: f32,
    last_enabled: bool,
    last_aspect_lock: Option<platform::WindowAspectLock>,
    settle_task: Option<gpui::Task<()>>,
    /// Re-runs Fit-to-Video after the native window finishes an interactive
    /// edge resize. The final WM_SIZE/windowDidResize callback can arrive
    /// before the platform clears its live-resize flag, so one deferred retry
    /// is kept separate from the macOS chrome-aspect settle task.
    resize_settle_task: Option<gpui::Task<()>>,
    /// Target awaiting native resize completion or an in-flight task. A pending
    /// target without a task is claimed by the first settled window fit pass.
    pending_bounds: Option<BoundsRequest>,
    bounds_apply_seq: u64,
    bounds_apply_task: Option<gpui::Task<()>>,
    /// Normal-window bounds captured once upon entering music cover-fit mode,
    /// restored on exit and preserved across `shutdown_snapshot()`.
    pre_music_bounds: Option<WindowRect>,
    /// True while music cover-fit mode currently owns the window geometry.
    in_music_fit: bool,
    fitted_music: Option<(u64, u32, u32)>,
    music_desired_viewport_size: Option<(f32, f32)>,
    music_last_rect: Option<WindowRect>,
}

/// Active video or cover display dimensions paired with its `(load_generation, width, height)` key.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct ActiveVideoFit {
    pub(super) size: (f32, f32),
    pub(super) key: (u64, u32, u32),
}

/// Music-mode embedded cover art fitting state sampled alongside [`WindowFitInput`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct MusicCoverFitInput {
    /// Persisted user preference (`settings.music_fit_window`).
    pub(super) setting_enabled: bool,
    /// True when docked sidebar or custom workbench temporarily pauses music cover fit
    /// without clearing saved `pre_music_bounds`.
    pub(super) paused_for_layout: bool,
    /// Active decoded local audio cover dimensions & generation key.
    pub(super) cover: Option<ActiveVideoFit>,
}

/// Inputs sampled from the live window and shell to evaluate Fit-to-Video & Music Cover sync.
#[derive(Clone, Copy, Debug)]
pub(super) struct WindowFitInput {
    pub(super) enabled: bool,
    pub(super) fullscreen: bool,
    pub(super) maximized: bool,
    pub(super) resizing_sidebar: bool,
    pub(super) chrome_insets: (f32, f32),
    pub(super) active_video: Option<ActiveVideoFit>,
    pub(super) music: MusicCoverFitInput,
    pub(super) actual_bounds: WindowRect,
}

/// Inputs for evaluating [`OpenWindowSize`] on a newly loaded video.
#[derive(Clone, Copy, Debug)]
pub(super) struct OpenWindowSizeInput {
    pub(super) preference: OpenWindowSize,
    /// Active `load_generation` when a video load has completed (`Kind::Video`, not pending/failed).
    pub(super) loaded_video_generation: Option<u64>,
    pub(super) backing_scale: f32,
    pub(super) preset_owns_window_size: bool,
    pub(super) custom_workbench: bool,
}

/// Decision emitted by [`WindowGeometryState::plan_open_window_size`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum OpenWindowSizePlan {
    /// No open-size transition needed right now; continue to normal [`WindowGeometryState::plan_window_fit`].
    Continue,
    /// Open-size handled this video load; apply the returned [`WindowFitPlan`] and skip
    /// [`WindowGeometryState::plan_window_fit`] on this pass so it never double-resizes.
    Handled(WindowFitPlan),
    /// Schedule entering fullscreen asynchronously for `generation` (clearing aspect lock if needed).
    EnterFullscreen {
        generation: u64,
        aspect_lock: Option<Option<platform::WindowAspectLock>>,
    },
}

/// Side effects emitted by [`WindowGeometryState::plan_window_fit`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct WindowFitPlan {
    /// `Some(lock)` means the platform aspect-ratio lock changed and must be synchronized.
    pub(super) aspect_lock: Option<Option<platform::WindowAspectLock>>,
    /// Bounds and ownership for the next asynchronous native resize.
    pub(super) schedule_bounds: Option<BoundsRequest>,
}

impl WindowFitPlan {
    const fn noop() -> Self {
        Self {
            aspect_lock: None,
            schedule_bounds: None,
        }
    }
}

/// Sample both coordinate spaces together for persistence and the Enter cycle.
#[derive(Clone, Copy, Debug)]
pub(super) struct WindowSnapshotInput {
    pub(super) fullscreen: bool,
    pub(super) maximized: bool,
    /// Live client bounds used by native moves, video fit and centering.
    pub(super) bounds: WindowRect,
    /// Inverse of GPUI's startup placement. On Windows, GPUI 0.3 splits the
    /// non-client area evenly between opposite sides in both directions.
    /// WM_MOVE instead reports the true client origin of our custom frame.
    pub(super) restore_bounds: WindowRect,
    pub(super) fit_enabled: bool,
    pub(super) active_video: Option<(f32, f32)>,
    pub(super) chrome_insets: (f32, f32),
}

/// Sampled on the original window at scheduling, before the native call and
/// on return. A closed window has no sample. A pending load has no generation.
#[derive(Clone, Copy, Debug)]
pub(super) struct BoundsApplyInput {
    pub(super) frame: WindowSnapshotInput,
    pub(super) generation: Option<u64>,
    pub(super) media: Option<ActiveVideoFit>,
    pub(super) scale: f32,
    pub(super) dragging: bool,
}

impl BoundsApplyInput {
    fn live(self, request: BoundsRequest, current: Option<Self>) -> Option<Self> {
        current.filter(|now| {
            !self.dragging
                && !now.dragging
                && !now.frame.fullscreen
                && now.scale == self.scale
                && request.matches_media(self.media)
                && request.matches_media(now.media)
        })
    }

    pub(super) fn can_apply(self, request: BoundsRequest, current: Option<Self>) -> bool {
        self.live(request, current).is_some_and(|now| {
            now.frame.maximized == self.frame.maximized
                && rect_approx_eq_within(now.frame.bounds, self.frame.bounds, 1.)
                && (!matches!(request, BoundsRequest::Media(..))
                    || (now.frame.fit_enabled == self.frame.fit_enabled
                        && now.frame.chrome_insets == self.frame.chrome_insets))
        })
    }

    pub(super) fn receipt(
        self,
        request: BoundsRequest,
        current: Option<Self>,
    ) -> Option<WindowSnapshotInput> {
        let now = self.live(request, current)?;
        (self.generation.is_some() && now.generation == self.generation).then_some(now.frame)
    }
}

/// Side effect emitted by [`WindowGeometryState::plan_window_cycle`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum WindowCyclePlan {
    Noop,
    ScheduleBounds(BoundsRequest),
    ExitFullscreen,
    EnterFullscreen,
}

/// Inputs sampled from the live window for a preset-driven window resize.
#[derive(Clone, Copy, Debug)]
pub(super) struct PresetResizeInput {
    pub(super) desired: (f32, f32),
    pub(super) fullscreen: bool,
    pub(super) maximized: bool,
    pub(super) bounds: WindowRect,
    pub(super) raw_display: platform::DisplayWorkBounds,
    pub(super) fit_enabled: bool,
    pub(super) active_video: Option<ActiveVideoFit>,
    pub(super) chrome_insets: (f32, f32),
}

/// Context needed when completing a fullscreen exit that has a queued post-exit bounds restore.
#[derive(Clone, Copy, Debug)]
pub(super) struct FullscreenExitContext {
    pub(super) raw_display: platform::DisplayWorkBounds,
    pub(super) fit_enabled: bool,
    pub(super) active_video: Option<ActiveVideoFit>,
    pub(super) chrome_insets: (f32, f32),
}

/// Side effect emitted when finishing a fullscreen transition.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum FullscreenTransitionAction {
    EnteredFullscreen,
    ExitedScheduleBounds(BoundsRequest),
    ExitedSyncWindowFit,
}

/// Encapsulated window geometry, fullscreen transition, and Fit-to-Video state machine.
pub(in crate::ui) struct WindowGeometryState {
    fullscreen: bool,
    transition: WindowTransition,
    fit: FitTracker,
    /// A temporary portrait viewport never becomes the normal window or preset geometry.
    portrait_restore: Option<WindowRect>,
    last_window_origin: Option<(f32, f32)>,
    last_window_size: Option<(f32, f32)>,
    last_windowed_display: Option<platform::DisplayWorkBounds>,
    custom_window_bounds: Option<CustomWindowBounds>,
    last_window_maximized: bool,
    ignore_custom_bounds_until: Option<Instant>,
    last_scale: f64,
}

const PORTRAIT_MIN_WIDTH: f32 = 320.;
const PORTRAIT_MIN_HEIGHT: f32 = 420.;
const PORTRAIT_RATIO: f32 = 9. / 16.;

fn portrait_target(bounds: WindowRect, width: f32, work: iris_app::WorkRect) -> WindowRect {
    let w = width
        .min(work.h * PORTRAIT_RATIO)
        .min(work.w)
        .max(PORTRAIT_MIN_WIDTH)
        .round();
    let h = (w / PORTRAIT_RATIO).round().min(work.h);
    WindowRect {
        x: (bounds.x + (bounds.w - w) / 2.).clamp(work.x, work.x + (work.w - w).max(0.)),
        y: (bounds.y + (bounds.h - h) / 2.).clamp(work.y, work.y + (work.h - h).max(0.)),
        w,
        h,
    }
}

impl WindowGeometryState {
    pub(in crate::ui) fn portrait_restore(&self) -> Option<WindowRect> {
        self.portrait_restore
    }

    pub(super) fn enter_portrait(
        &mut self,
        current: WindowRect,
        work: iris_app::WorkRect,
    ) -> Option<WindowRect> {
        if self.portrait_restore.is_some()
            || !rect_has_positive_geometry(current)
            || work.w < PORTRAIT_MIN_WIDTH
            || work.h < PORTRAIT_MIN_HEIGHT
        {
            return None;
        }
        self.cancel_pending_bounds_apply();
        self.fit.snap_generation = None;
        self.fit.settle_task = None;
        self.portrait_restore = Some(current);
        Some(portrait_target(current, 360., work))
    }

    pub(super) fn leave_portrait(&mut self) -> Option<WindowRect> {
        let restore = self.portrait_restore.take()?;
        if self.fullscreen {
            // A preset can be activated from Settings while the player is fullscreen.
            self.transition = WindowTransition::AwaitingFullscreenExit(Some(restore));
        }
        self.cancel_pending_bounds_apply();
        self.fit.snap_generation = None;
        Some(restore)
    }

    // Keep the user's restored rectangle for this load even when video fitting is
    // enabled. Subsequent loads participate in normal fitting again.
    pub(super) fn restored_portrait_bounds(
        &mut self,
        video: Option<ActiveVideoFit>,
        generation: Option<u64>,
        chrome_h: f32,
        enabled: bool,
    ) {
        self.fit.open_size_applied_generation = generation;
        self.fit.fitted_video = video.map(|v| v.key);
        self.fit.applied_chrome_h = chrome_h;
        self.fit.last_enabled = enabled;
    }

    fn portrait_fit(&mut self, bounds: WindowRect, work: iris_app::WorkRect) -> WindowFitPlan {
        if self.fit.pending_bounds.is_some()
            || !rect_has_positive_geometry(bounds)
            || work.w < PORTRAIT_MIN_WIDTH
            || work.h < PORTRAIT_MIN_HEIGHT
        {
            return WindowFitPlan::noop();
        }
        let target = portrait_target(bounds, bounds.w, work);
        let lock = platform::WindowAspectLock {
            min_width: PORTRAIT_MIN_WIDTH,
            aspect: target.w / target.h,
            chrome_w: 0.,
            chrome_h: 0.,
        };
        // Moving across displays must not snap the origin back to the old display.
        let resize = (bounds.w - target.w).abs() > 1. || (bounds.h - target.h).abs() > 1.;
        self.finish_bounds_plan(
            bounds,
            resize.then_some(BoundsRequest::Explicit(target)),
            Some(lock),
        )
    }

    pub(super) fn new(
        initial_scale: f64,
        initial_window: InitialWindowState,
        has_saved_size: bool,
    ) -> Self {
        let transition = match initial_window.mode {
            InitialWindowMode::Fullscreen => {
                WindowTransition::PendingStartup(StartupMode::Fullscreen)
            }
            InitialWindowMode::Maximized => {
                WindowTransition::PendingStartup(StartupMode::Maximized)
            }
            InitialWindowMode::Windowed => WindowTransition::Idle,
        };
        let opening_maximized = initial_window.mode == InitialWindowMode::Maximized;
        Self {
            fullscreen: false,
            transition,
            fit: FitTracker::default(),
            portrait_restore: None,
            last_window_origin: initial_window.origin,
            last_window_size: has_saved_size.then_some(initial_window.size),
            last_windowed_display: None,
            custom_window_bounds: has_saved_size.then_some(CustomWindowBounds {
                origin: initial_window.origin,
                size: initial_window.size,
            }),
            last_window_maximized: opening_maximized,
            ignore_custom_bounds_until: None,
            last_scale: initial_scale,
        }
    }

    #[inline]
    pub(in crate::ui) fn is_fullscreen(&self) -> bool {
        self.fullscreen
    }

    #[inline]
    pub(in crate::ui) fn last_scale(&self) -> f64 {
        self.last_scale
    }

    #[inline]
    pub(in crate::ui) fn set_scale(&mut self, scale: f64) {
        self.last_scale = scale;
    }

    #[inline]
    pub(in crate::ui) fn is_in_music_fit(&self) -> bool {
        self.fit.in_music_fit
    }

    #[inline]
    pub(in crate::ui) fn last_window_size(&self) -> Option<(f32, f32)> {
        self.last_window_size
    }

    #[inline]
    pub(in crate::ui) fn last_windowed_display_work_w(&self) -> Option<f32> {
        self.last_windowed_display.map(|d| d.usable_work_rect().w)
    }

    #[inline]
    pub(super) fn clear_settle_task(&mut self) {
        self.fit.settle_task = None;
    }

    #[inline]
    pub(super) fn set_settle_task(&mut self, task: gpui::Task<()>) {
        self.fit.settle_task = Some(task);
    }

    #[inline]
    pub(super) fn has_resize_settle_task(&self) -> bool {
        self.fit.resize_settle_task.is_some()
    }

    #[inline]
    pub(super) fn clear_resize_settle_task(&mut self) {
        self.fit.resize_settle_task = None;
    }

    #[inline]
    pub(super) fn set_resize_settle_task(&mut self, task: gpui::Task<()>) {
        self.fit.resize_settle_task = Some(task);
    }

    fn is_pending_startup(&self) -> bool {
        matches!(self.transition, WindowTransition::PendingStartup(_))
    }

    pub(in crate::ui) fn is_pending_startup_fullscreen(&self) -> bool {
        self.transition == WindowTransition::PendingStartup(StartupMode::Fullscreen)
    }

    fn effective_fullscreen(&self) -> bool {
        self.fullscreen || self.is_pending_startup_fullscreen()
    }

    fn is_pending_startup_maximized(&self) -> bool {
        self.transition == WindowTransition::PendingStartup(StartupMode::Maximized)
    }

    fn has_pending_exit_bounds(&self) -> bool {
        matches!(self.transition, WindowTransition::AwaitingFullscreenExit(_))
    }

    fn in_fullscreen_exit_grace(&self, now: Instant) -> bool {
        matches!(self.transition, WindowTransition::FullscreenExitGrace { until } if now < until)
    }

    fn clear_pending_startup(&mut self) {
        if self.is_pending_startup() {
            self.transition = WindowTransition::Idle;
        }
    }

    fn clear_pending_startup_or_exit(&mut self) {
        if matches!(
            self.transition,
            WindowTransition::PendingStartup(_) | WindowTransition::AwaitingFullscreenExit(_)
        ) {
            self.transition = WindowTransition::Idle;
        }
    }

    fn extend_ignore_custom_bounds(&mut self, now: Instant, duration: Duration) {
        let next_deadline = now + duration;
        self.ignore_custom_bounds_until = Some(
            self.ignore_custom_bounds_until
                .map_or(next_deadline, |prev| prev.max(next_deadline)),
        );
    }

    fn take_aspect_lock_update(
        &mut self,
        desired: Option<platform::WindowAspectLock>,
    ) -> Option<Option<platform::WindowAspectLock>> {
        if desired != self.fit.last_aspect_lock {
            self.fit.last_aspect_lock = desired;
            Some(desired)
        } else {
            None
        }
    }

    /// Expires the initial startup fullscreen/maximized grace period.
    /// Returns `true` iff a pending initial fullscreen was still armed (used on macOS to
    /// restore deferred `always_on_top` if fullscreen never engaged).
    pub(in crate::ui) fn finish_startup_grace(&mut self) -> bool {
        match self.transition {
            WindowTransition::PendingStartup(mode) => {
                self.transition = WindowTransition::Idle;
                mode == StartupMode::Fullscreen
            }
            WindowTransition::Idle
            | WindowTransition::AwaitingFullscreenExit(_)
            | WindowTransition::FullscreenExitGrace { .. } => false,
        }
    }

    /// Prepares geometry state before an explicit manual fullscreen toggle or `Esc` exit.
    /// Returns `true` if entering fullscreen and the caller should clear the OS aspect lock.
    pub(in crate::ui) fn prepare_manual_fullscreen_toggle(
        &mut self,
        currently_fullscreen: bool,
    ) -> bool {
        self.clear_pending_startup_or_exit();
        self.cancel_pending_bounds_apply();
        if !currently_fullscreen {
            self.fit.last_aspect_lock = None;
            true
        } else {
            false
        }
    }

    pub(super) fn record_windowed_display(
        &mut self,
        is_fullscreen: bool,
        raw_display: impl FnOnce() -> platform::DisplayWorkBounds,
        now: Instant,
    ) {
        if !is_fullscreen && !self.in_fullscreen_exit_grace(now) {
            self.last_windowed_display = Some(raw_display());
        }
    }

    pub(super) fn effective_windowed_display(
        &mut self,
        raw: platform::DisplayWorkBounds,
        in_fullscreen: bool,
        now: Instant,
    ) -> platform::DisplayWorkBounds {
        let in_transition = in_fullscreen || self.in_fullscreen_exit_grace(now);
        let resolved =
            resolve_windowed_display_bounds(raw, self.last_windowed_display, in_transition);
        if !in_transition {
            self.last_windowed_display = Some(raw);
        }
        resolved
    }

    pub(in crate::ui) fn request_video_snap(&mut self, generation: Option<u64>) {
        self.fit.snap_generation = generation;
    }

    pub(super) fn video_snap_ready(
        &mut self,
        generation: Option<u64>,
        input: WindowFitInput,
    ) -> bool {
        let Some(pending) = self.fit.snap_generation else {
            return false;
        };
        if generation != Some(pending)
            || input.fullscreen
            || input.maximized
            || input.resizing_sidebar
            || self.is_pending_startup()
            || self.has_pending_exit_bounds()
        {
            self.fit.snap_generation = None;
            return false;
        }
        // Decoder updates can enqueue multiple fits before GPUI runs the native
        // resize. Keep the gesture alive until its bounds are actually claimed.
        input.active_video.is_some() && rect_has_positive_geometry(input.actual_bounds)
    }

    /// Evaluates [`OpenWindowSize`] once per loaded video `load_generation`, reusing
    /// [`video_window_target`] so scaled sizes match `Alt+Shift+1/2/3/4` pixel-for-pixel
    /// while respecting fullscreen, maximized, size-locked presets, custom workbenches,
    /// and docked sidebar bounds.
    pub(super) fn plan_open_window_size(
        &mut self,
        open: OpenWindowSizeInput,
        fit: WindowFitInput,
        raw_display: impl FnOnce() -> platform::DisplayWorkBounds,
        insets: &dyn Fn(f32, f32) -> (f32, f32),
        now: Instant,
    ) -> OpenWindowSizePlan {
        let Some(generation) = open.loaded_video_generation else {
            return OpenWindowSizePlan::Continue;
        };
        if self.fit.open_size_applied_generation == Some(generation) {
            return OpenWindowSizePlan::Continue;
        }
        if open.preference == OpenWindowSize::Default {
            self.fit.open_size_applied_generation = Some(generation);
            return OpenWindowSizePlan::Continue;
        }
        if self.portrait_restore.is_some() || open.custom_workbench || open.preset_owns_window_size
        {
            self.fit.open_size_applied_generation = Some(generation);
            return OpenWindowSizePlan::Continue;
        }
        if fit.resizing_sidebar || self.has_pending_exit_bounds() {
            return OpenWindowSizePlan::Continue;
        }

        match open.preference {
            OpenWindowSize::Default => unreachable!(),
            OpenWindowSize::Fullscreen => {
                self.fit.open_size_applied_generation = Some(generation);
                if fit.fullscreen || self.is_pending_startup_fullscreen() {
                    return OpenWindowSizePlan::Continue;
                }
                self.fit.snap_generation = None;
                self.fit.settle_task = None;
                self.cancel_pending_bounds_apply();
                let aspect_lock = self.take_aspect_lock_update(None);
                OpenWindowSizePlan::EnterFullscreen {
                    generation,
                    aspect_lock,
                }
            }
            OpenWindowSize::Scale50
            | OpenWindowSize::Scale100
            | OpenWindowSize::Scale150
            | OpenWindowSize::Scale200 => {
                if fit.fullscreen || fit.maximized || self.is_pending_startup() {
                    self.fit.open_size_applied_generation = Some(generation);
                    return OpenWindowSizePlan::Continue;
                }
                let Some(video) = fit.active_video else {
                    return OpenWindowSizePlan::Continue;
                };
                if !rect_has_positive_geometry(fit.actual_bounds) {
                    return OpenWindowSizePlan::Continue;
                }
                let ratio = open.preference.pixel_scale().expect("scaled variant");
                self.fit.open_size_applied_generation = Some(generation);
                self.revoke_stale_media_bounds(fit);
                let exited_music_bounds = self.exit_music_fit_state();
                let effective_current = exited_music_bounds
                    .or(self.fit.pending_bounds.map(BoundsRequest::rect))
                    .unwrap_or(fit.actual_bounds);
                let display = self.effective_windowed_display(raw_display(), false, now);
                let work = display.usable_work_rect();
                let target = video_window_target(
                    VideoScale::Pixels(ratio),
                    video.size,
                    open.backing_scale,
                    work,
                    effective_current,
                    insets,
                );
                OpenWindowSizePlan::Handled(self.plan_video_scale(
                    fit.actual_bounds,
                    target,
                    insets(target.w, target.h),
                    fit.enabled,
                    video,
                ))
            }
        }
    }

    /// A frameless layout change can request a single fit using the insets of the
    /// proposed window. Only continuous fit (or music cover-fit) owns the native aspect lock.
    pub(super) fn plan_window_fit(
        &mut self,
        input: WindowFitInput,
        raw_display: impl FnOnce() -> platform::DisplayWorkBounds,
        snap_insets: Option<&dyn Fn(f32, f32) -> (f32, f32)>,
        now: Instant,
    ) -> WindowFitPlan {
        self.revoke_stale_media_bounds(input);
        let pending_mode = self.is_pending_startup();
        let (chrome_w, chrome_h) = input.chrome_insets;
        let snap = snap_insets.is_some();
        // Fullscreen, maximized, and startup-grace modes pause all automatic window fitting
        // without discarding saved `pre_music_bounds`.
        if input.fullscreen || input.maximized || pending_mode {
            let aspect_lock = self.take_aspect_lock_update(None);
            self.fit.last_enabled = input.enabled;
            self.fit.applied_chrome_h = chrome_h;
            if input.active_video.is_none() {
                self.fit.fitted_video = None;
            }
            if input.music.cover.is_none() {
                self.fit.fitted_music = None;
            }
            self.fit.settle_task = None;
            self.cancel_pending_bounds_apply();
            return WindowFitPlan {
                aspect_lock,
                schedule_bounds: None,
            };
        }

        // Defer while the user is actively dragging the sidebar resize handle or waiting for a
        // post-fullscreen bounds restore.
        if input.resizing_sidebar || self.has_pending_exit_bounds() {
            return WindowFitPlan::noop();
        }

        if self.portrait_restore.is_some() {
            let work = self
                .effective_windowed_display(raw_display(), false, now)
                .visible_work_rect();
            return self.portrait_fit(input.actual_bounds, work);
        }

        // Music mode cover-aspect window fitting (#368):
        // Active while playing local audio with embedded cover art, setting enabled, and not
        // paused by a docked sidebar or custom workbench.
        if input.music.setting_enabled
            && let Some(cover) = input.music.cover
        {
            if input.music.paused_for_layout {
                let aspect_lock = self.take_aspect_lock_update(None);
                self.fit.last_enabled = input.enabled;
                self.fit.applied_chrome_h = chrome_h;
                self.fit.fitted_video = None;
                self.fit.settle_task = None;
                self.cancel_pending_bounds_apply();
                return WindowFitPlan {
                    aspect_lock,
                    schedule_bounds: None,
                };
            }
            let (cw, ch) = cover.size;
            let desired_lock = Some(platform::WindowAspectLock {
                min_width: MIN_WINDOW_SIZE.0,
                aspect: cw / ch,
                chrome_w,
                chrome_h,
            });
            if !rect_has_positive_geometry(input.actual_bounds) {
                return WindowFitPlan {
                    aspect_lock: self.take_aspect_lock_update(desired_lock),
                    schedule_bounds: None,
                };
            }
            let effective_current = self
                .fit
                .pending_bounds
                .map(BoundsRequest::rect)
                .unwrap_or(input.actual_bounds);
            let entering_music = !self.fit.in_music_fit;
            if entering_music {
                if self.fit.pre_music_bounds.is_none() && rect_is_valid(effective_current) {
                    self.fit.pre_music_bounds = Some(effective_current);
                }
                self.fit.in_music_fit = true;
            }
            let music_changed = self.fit.fitted_music != Some(cover.key);
            let chrome_h_changed = (chrome_h - self.fit.applied_chrome_h).abs() > 0.5;
            let below_min = !rect_is_valid(effective_current);
            let cur_vp = (
                (effective_current.w - chrome_w).max(1.0),
                (effective_current.h - chrome_h).max(1.0),
            );
            let already_fits = aspect_within_deadband(cur_vp, (cw, ch), FIT_ASPECT_DEADBAND);
            let needs_resize = entering_music
                || below_min
                || ((music_changed || chrome_h_changed) && !already_fits);
            let target = if needs_resize {
                let display = self.effective_windowed_display(raw_display(), false, now);
                let work = display.usable_work_rect();
                let desired_vp = self
                    .fit
                    .music_desired_viewport_size
                    .unwrap_or((MUSIC_COVER_TARGET_SIDE, MUSIC_COVER_TARGET_SIDE));
                Some(compute_fitted_window_rect(
                    (cw, ch),
                    Some(desired_vp),
                    input.chrome_insets,
                    work,
                    MIN_WINDOW_SIZE,
                    WindowFitAnchor::KeepCenter(effective_current),
                ))
            } else {
                if self.last_windowed_display.is_none() {
                    let _ = self.effective_windowed_display(raw_display(), false, now);
                }
                None
            };
            self.fit.fitted_music = Some(cover.key);
            self.fit.fitted_video = None;
            self.fit.last_enabled = input.enabled;
            self.fit.applied_chrome_h = chrome_h;
            self.fit.music_last_rect = target.or(Some(effective_current));
            return self.finish_bounds_plan(
                input.actual_bounds,
                target.map(|rect| BoundsRequest::Media(rect, cover.key)),
                desired_lock,
            );
        }

        // Exiting music cover-fit mode (switched to video/photo/coverless audio/idle, or user
        // disabled the music cover fit setting). Capture `pre_music_bounds` so we either feed
        // it directly into Fit-to-Video or restore the pre-music normal window cleanly.
        let exited_music_bounds = self.exit_music_fit_state();

        let desired_lock = if input.enabled {
            input.active_video.map(|video| platform::WindowAspectLock {
                min_width: MIN_WINDOW_SIZE.0,
                aspect: video.size.0 / video.size.1,
                chrome_w,
                chrome_h,
            })
        } else {
            None
        };

        if (!input.enabled && !snap) || input.active_video.is_none() {
            let turned_off = !input.enabled && self.fit.last_enabled;
            self.fit.last_enabled = input.enabled;
            self.fit.applied_chrome_h = chrome_h;
            if input.active_video.is_none() {
                self.fit.fitted_video = None;
            }
            if let Some(pre) = exited_music_bounds {
                let display = self.effective_windowed_display(raw_display(), false, now);
                let restored = restore_rect_on_display(pre, display);
                return self.finish_bounds_plan(
                    input.actual_bounds,
                    Some(BoundsRequest::MusicRestore(restored)),
                    desired_lock,
                );
            }
            let aspect_lock = self.take_aspect_lock_update(desired_lock);
            self.fit.settle_task = None;
            // A same-frame fit pass follows fullscreen exit, even when idle. It must
            // leave explicit window changes and music restoration to their owners.
            if (turned_off || input.active_video.is_none())
                && matches!(self.fit.pending_bounds, Some(BoundsRequest::Media(..)))
            {
                self.cancel_pending_bounds_apply();
            }
            return WindowFitPlan {
                aspect_lock,
                schedule_bounds: None,
            };
        }

        let Some(ActiveVideoFit {
            size: (vw, vh),
            key: video_key,
        }) = input.active_video
        else {
            return WindowFitPlan::noop();
        };
        if !rect_has_positive_geometry(input.actual_bounds) {
            return WindowFitPlan::noop();
        }

        let turned_on = !self.fit.last_enabled;
        let video_changed = self.fit.fitted_video != Some(video_key);
        let chrome_h_changed = (chrome_h - self.fit.applied_chrome_h).abs() > 0.5;

        let effective_current = exited_music_bounds
            .or(self.fit.pending_bounds.map(BoundsRequest::rect))
            .unwrap_or(input.actual_bounds);
        let below_min = !rect_is_valid(effective_current);
        let cur_video = (
            (effective_current.w - chrome_w).max(1.0),
            (effective_current.h - chrome_h).max(1.0),
        );
        let fit_trigger = exited_music_bounds.is_some()
            || snap
            || video_changed
            || turned_on
            || chrome_h_changed
            || below_min;
        if input.enabled
            && fit_trigger
            && !below_min
            && (snap || turned_on || self.fit.user_desired_video_size.is_none())
        {
            self.fit.user_desired_video_size = Some(cur_video);
        }
        // A percentage tolerance smooths tiny changes in adaptive streams, but
        // could leave visible bars after an explicit layout change.
        let already_fits = if snap {
            (cur_video.0 - cur_video.1 * vw / vh)
                .abs()
                .max((cur_video.1 - cur_video.0 * vh / vw).abs())
                <= 1.
        } else {
            aspect_within_deadband(cur_video, (vw, vh), FIT_ASPECT_DEADBAND)
        };
        let needs_fit_resize =
            exited_music_bounds.is_some() || (fit_trigger && (below_min || !already_fits));
        let target = if needs_fit_resize {
            let display = self.effective_windowed_display(raw_display(), false, now);
            let work = display.usable_work_rect();
            let desired_video = if below_min {
                None
            } else if snap {
                Some(cur_video)
            } else {
                self.fit.user_desired_video_size.or(Some(cur_video))
            };
            let fit = |insets| {
                compute_fitted_window_rect(
                    (vw, vh),
                    desired_video,
                    insets,
                    work,
                    MIN_WINDOW_SIZE,
                    WindowFitAnchor::KeepCenter(effective_current),
                )
            };
            let mut insets = input.chrome_insets;
            let mut target = fit(insets);
            if let Some(resolve) = snap_insets {
                // Auto width and the one-third safety cap depend on the
                // target itself. A drawer also releases the entire header.
                // Each docked iteration reduces the width error by >= 2/3.
                for _ in 0..8 {
                    let next = resolve(target.w, target.h);
                    if (next.0 - insets.0).abs() < 0.5 && next.1 == insets.1 {
                        break;
                    }
                    insets = next;
                    target = fit(insets);
                }
            }
            Some(target)
        } else {
            if self.last_windowed_display.is_none() {
                let _ = self.effective_windowed_display(raw_display(), false, now);
            }
            None
        };

        if input.enabled {
            self.fit.fitted_video = Some(video_key);
        } else {
            self.fit.settle_task = None;
        }
        self.fit.last_enabled = input.enabled;
        self.fit.applied_chrome_h = chrome_h;

        if snap && target.is_none() && self.fit.pending_bounds.is_none() {
            // The current frame already has the requested aspect.
            self.fit.snap_generation = None;
        }
        self.finish_bounds_plan(
            input.actual_bounds,
            target.map(|rect| BoundsRequest::Media(rect, video_key)),
            desired_lock,
        )
    }

    fn exit_music_fit_state(&mut self) -> Option<WindowRect> {
        if self.fit.in_music_fit {
            self.fit.in_music_fit = false;
            self.fit.fitted_music = None;
            self.fit.music_desired_viewport_size = None;
            self.fit.music_last_rect = None;
            self.fit.pre_music_bounds.take()
        } else {
            None
        }
    }

    /// Both open sizing and manual scaling consumed this video's dimensions,
    /// even when continuous fit is disabled.
    pub(super) fn plan_video_scale(
        &mut self,
        current: WindowRect,
        target: WindowRect,
        insets: (f32, f32),
        fit_enabled: bool,
        video: ActiveVideoFit,
    ) -> WindowFitPlan {
        self.clear_pending_startup();
        self.fit.snap_generation = None;
        let lock =
            self.record_explicit_video_target(target, insets, fit_enabled, Some(video), true);
        self.finish_bounds_plan(current, Some(BoundsRequest::Media(target, video.key)), lock)
    }

    fn record_explicit_video_target(
        &mut self,
        target: WindowRect,
        (cw, ch): (f32, f32),
        fit_enabled: bool,
        active_video: Option<ActiveVideoFit>,
        allow_lock: bool,
    ) -> Option<platform::WindowAspectLock> {
        self.fit.settle_task = None;
        self.fit.user_desired_video_size =
            Some(((target.w - cw).max(1.0), (target.h - ch).max(1.0)));
        self.fit.fitted_video = active_video.map(|v| v.key);
        self.fit.applied_chrome_h = ch;
        self.fit.last_enabled = fit_enabled;
        if fit_enabled && allow_lock {
            active_video.map(|video| platform::WindowAspectLock {
                min_width: MIN_WINDOW_SIZE.0,
                aspect: video.size.0 / video.size.1,
                chrome_w: cw,
                chrome_h: ch,
            })
        } else {
            None
        }
    }

    fn finish_bounds_plan(
        &mut self,
        actual_bounds: WindowRect,
        target: Option<BoundsRequest>,
        desired_lock: Option<platform::WindowAspectLock>,
    ) -> WindowFitPlan {
        match resolve_window_bounds_apply(actual_bounds, target, self.fit.pending_bounds.is_some())
        {
            WindowBoundsApplyAction::Schedule(target) => {
                self.fit.settle_task = None;
                // Clear aspect lock before resizing so AppKit never distorts `setFrame:` (e.g.
                // narrowing 480×846 to 476×846 on 9:16); `schedule_set_window_bounds` re-syncs the
                // lock immediately after `setFrame:` completes.
                return WindowFitPlan {
                    aspect_lock: self.fit.last_aspect_lock.take().map(|_| None),
                    schedule_bounds: Some(target),
                };
            }
            WindowBoundsApplyAction::CancelPending => self.cancel_pending_bounds_apply(),
            WindowBoundsApplyAction::Keep if self.fit.pending_bounds.is_some() => {
                return WindowFitPlan::noop();
            }
            WindowBoundsApplyAction::Keep => {}
        }
        WindowFitPlan {
            aspect_lock: self.take_aspect_lock_update(desired_lock),
            schedule_bounds: None,
        }
    }

    // A pending frame participates in the next fit calculation. Revoke it before
    // using it as a center or a desired size, even if both loads have the same aspect.
    fn revoke_stale_media_bounds(&mut self, input: WindowFitInput) {
        if self
            .fit
            .pending_bounds
            .is_some_and(|request| !request.matches_media(input.active_video.or(input.music.cover)))
        {
            self.cancel_pending_bounds_apply();
        }
    }

    fn consume_pending_bounds(&mut self) -> bool {
        let Some(request) = self.fit.pending_bounds.take() else {
            return false;
        };
        // A later load may already own the next gesture.
        if let BoundsRequest::Media(_, (generation, ..)) = request
            && self.fit.snap_generation == Some(generation)
        {
            self.fit.snap_generation = None;
        }
        true
    }

    pub(super) fn cancel_pending_bounds_apply(&mut self) {
        self.fit.bounds_apply_seq = self.fit.bounds_apply_seq.wrapping_add(1);
        self.consume_pending_bounds();
        self.fit.bounds_apply_task = None;
    }

    /// Marks the start of a programmatic window-bounds resize.
    /// Returns whether the caller should clear the macOS aspect lock.
    pub(super) fn begin_bounds_apply(&mut self, now: Instant, is_macos: bool) -> bool {
        self.extend_ignore_custom_bounds(now, Duration::from_millis(450));
        if is_macos && self.fit.last_aspect_lock.is_some() {
            self.fit.last_aspect_lock = None;
            true
        } else {
            false
        }
    }

    /// AppKit reports fullscreen exit during live resize. Hold Enter's request
    /// until the same resize-settle path used for interactive resizing can apply it.
    pub(super) fn queue_exit_bounds(&mut self, request: BoundsRequest) {
        self.cancel_pending_bounds_apply();
        self.fit.pending_bounds = Some(request);
    }

    pub(super) fn take_unscheduled_bounds(&mut self) -> Option<BoundsRequest> {
        if self.fit.bounds_apply_task.is_some() {
            return None;
        }
        self.fit.pending_bounds.take()
    }

    pub(super) fn register_bounds_apply_target(&mut self, target: BoundsRequest) -> u64 {
        let seq = self.fit.bounds_apply_seq.wrapping_add(1);
        self.fit.bounds_apply_seq = seq;
        self.fit.pending_bounds = Some(target);
        seq
    }

    pub(super) fn set_bounds_apply_task(&mut self, task: gpui::Task<()>) {
        self.fit.bounds_apply_task = Some(task);
    }

    pub(super) fn claim_bounds_apply(&mut self, seq: u64) -> bool {
        self.fit.bounds_apply_seq == seq && self.consume_pending_bounds()
    }

    // The native setter returns no success flag. A matching live client frame is
    // the only receipt. Repair a missed bounds notification once, in restore
    // coordinates, without interpreting it as a user gesture or issuing a resize.
    pub(super) fn finish_bounds_apply_task(
        &mut self,
        seq: u64,
        target: WindowRect,
        observed: Option<WindowSnapshotInput>,
    ) -> BoundsCompletion {
        if self.fit.bounds_apply_seq != seq || self.fit.pending_bounds.is_some() {
            return BoundsCompletion::Superseded;
        }
        self.fit.bounds_apply_seq = seq.wrapping_add(1);
        self.fit.bounds_apply_task = None;
        let Some(frame) = observed else {
            return BoundsCompletion::Unconfirmed;
        };
        if frame.fullscreen
            || frame.maximized
            || self.is_pending_startup()
            || self.has_pending_exit_bounds()
            || !rect_approx_eq_within(frame.bounds, target, 1.)
        {
            return BoundsCompletion::Unconfirmed;
        }
        // Music and compact workbenches do not own the normal restore frame.
        let rect = frame.restore_bounds;
        if self.fit.in_music_fit || !rect_is_valid(target) {
            return BoundsCompletion::Confirmed;
        }
        if !rect_is_valid(rect)
            || (rect.w - frame.bounds.w).abs() > 1.
            || (rect.h - frame.bounds.h).abs() > 1.
        {
            return BoundsCompletion::Unconfirmed;
        }
        let matches = |state: &Self| {
            state.last_window_origin == Some((rect.x, rect.y))
                && state.last_window_size() == Some((rect.w, rect.h))
        };
        if matches(self) {
            return BoundsCompletion::Confirmed;
        }
        self.remember_normal_frame(rect);
        debug_assert!(matches(self));
        BoundsCompletion::Recovered
    }

    fn remember_normal_frame(&mut self, rect: WindowRect) {
        self.last_window_origin = Some((rect.x, rect.y));
        self.last_window_size = Some((rect.w, rect.h));
    }

    /// Plans a preset or custom-workbench window resize with an explicit minimum size floor
    /// (standard presets use `480x300`; compact custom workbenches allow down to
    /// `WORKBENCH_MIN_WIDTH x WORKBENCH_MIN_HEIGHT`).
    pub(super) fn plan_window_resize_with_min(
        &mut self,
        input: PresetResizeInput,
        min_size: (f32, f32),
        now: Instant,
    ) -> WindowFitPlan {
        let min_w = min_size.0.max(1.0);
        let min_h = min_size.1.max(1.0);
        let (dw, dh) = input.desired;
        if !dw.is_finite() || !dh.is_finite() || dw < min_w || dh < min_h {
            return WindowFitPlan::noop();
        }
        self.fit.snap_generation = None;
        let display = self.effective_windowed_display(input.raw_display, input.fullscreen, now);
        let work = display.usable_work_rect();
        let (cw, ch) = input.chrome_insets;
        let w = dw.clamp(min_w, work.w.max(min_w));
        let h = dh.clamp(min_h, work.h.max(min_h));
        let base_rect =
            if input.fullscreen || input.maximized || !rect_has_positive_geometry(input.bounds) {
                WindowRect {
                    x: work.x + ((work.w - w) * 0.5).max(0.),
                    y: work.y + ((work.h - h) * 0.5).max(0.),
                    w,
                    h,
                }
            } else {
                let cur_cx = input.bounds.x + input.bounds.w * 0.5;
                let cur_cy = input.bounds.y + input.bounds.h * 0.5;
                let min_x = work.x;
                let max_x = (work.x + work.w - w).max(min_x);
                let min_y = work.y;
                let max_y = (work.y + work.h - h).max(min_y);
                WindowRect {
                    x: (cur_cx - w * 0.5).clamp(min_x, max_x),
                    y: (cur_cy - h * 0.5).clamp(min_y, max_y),
                    w,
                    h,
                }
            };
        // A fixed size has no media owner unless we actually fit it to video.
        let fitted_video = input.active_video.filter(|_| input.fit_enabled);
        let target = if let Some(video) = fitted_video {
            let desired_video = ((w - cw).max(1.0), (h - ch).max(1.0));
            compute_fitted_window_rect(
                video.size,
                Some(desired_video),
                (cw, ch),
                work,
                (min_w, min_h),
                WindowFitAnchor::KeepCenter(base_rect),
            )
        } else {
            base_rect
        };

        let desired_lock = self.record_explicit_video_target(
            target,
            (cw, ch),
            input.fit_enabled,
            fitted_video,
            !input.fullscreen && !input.maximized,
        );

        if input.fullscreen {
            // `apply_window_resize_with_min` does not exit fullscreen; arming
            // `AwaitingFullscreenExit` here would permanently deadlock `Enter`
            // (`plan_window_cycle`) while fullscreen and teleport on OS exit.
            return WindowFitPlan {
                aspect_lock: self.take_aspect_lock_update(None),
                schedule_bounds: None,
            };
        }

        self.clear_pending_startup();

        let request = if let Some(video) = fitted_video {
            BoundsRequest::Media(target, video.key)
        } else {
            BoundsRequest::Explicit(target)
        };
        if input.maximized {
            WindowFitPlan {
                aspect_lock: self.fit.last_aspect_lock.take().map(|_| None),
                schedule_bounds: Some(request),
            }
        } else {
            self.finish_bounds_plan(input.bounds, Some(request), desired_lock)
        }
    }

    /// Plans the `Enter` 3-state window cycle (`DefaultCentered -> LastCustom -> Fullscreen`,
    /// strictly excluding `Maximized` and skipping any duplicate states).
    pub(super) fn plan_window_cycle(
        &mut self,
        input: WindowSnapshotInput,
        raw_display: platform::DisplayWorkBounds,
        now: Instant,
    ) -> WindowCyclePlan {
        self.fit.snap_generation = None;
        if input.fullscreen && self.has_pending_exit_bounds() {
            return WindowCyclePlan::Noop;
        }
        let display = self.effective_windowed_display(raw_display, input.fullscreen, now);
        let default_centered = default_centered_rect(
            display,
            input.fit_enabled,
            input.active_video,
            input.chrome_insets,
        );
        let fit_video = input
            .fit_enabled
            .then(|| input.active_video.map(|video| (video, input.chrome_insets)))
            .flatten();
        let current = if input.fullscreen {
            CurrentWindowPresentation::Fullscreen
        } else if input.maximized {
            CurrentWindowPresentation::Maximized
        } else {
            // When fit-to-video is enabled, `record_window_snapshot` already records genuine user
            // moves/resizes into `custom_window_bounds`; never overwrite that with an auto-fitted
            // or screen-height-clamped portrait rectangle.
            if !input.fit_enabled
                && rect_is_valid(input.restore_bounds)
                && !rect_approx_eq(input.bounds, default_centered)
            {
                self.custom_window_bounds =
                    Some(CustomWindowBounds::from_rect(input.restore_bounds));
            }
            CurrentWindowPresentation::Windowed(input.bounds)
        };
        // Enter applies a native client rect. Convert only when windowed,
        // using this frame's observed offset rather than guessing its insets.
        let mut custom = self.custom_window_bounds;
        if matches!(current, CurrentWindowPresentation::Windowed(_))
            && let Some((x, y)) = custom.as_mut().and_then(|c| c.origin.as_mut())
        {
            *x += input.bounds.x - input.restore_bounds.x;
            *y += input.bounds.y - input.restore_bounds.y;
        }
        let resolved_custom =
            resolve_custom_rect_for_fit(custom, display, default_centered, fit_video);
        let (cw, ch) = input.chrome_insets;
        match next_window_cycle_target(current, default_centered, resolved_custom) {
            WindowCycleTarget::DefaultCentered(_) => {
                self.fit.user_desired_video_size = None;
                self.fit.applied_chrome_h = ch;
                self.transition = WindowTransition::AwaitingFullscreenExit(None);
                self.extend_ignore_custom_bounds(now, Duration::from_millis(800));
                WindowCyclePlan::ExitFullscreen
            }
            WindowCycleTarget::LastCustom(target) => {
                self.clear_pending_startup();
                self.fit.user_desired_video_size = self
                    .custom_window_bounds
                    .map(|c| ((c.size.0 - cw).max(1.0), (c.size.1 - ch).max(1.0)));
                self.fit.applied_chrome_h = ch;
                WindowCyclePlan::ScheduleBounds(BoundsRequest::Explicit(target))
            }
            WindowCycleTarget::Fullscreen => {
                self.prepare_manual_fullscreen_toggle(false);
                self.extend_ignore_custom_bounds(now, Duration::from_millis(600));
                WindowCyclePlan::EnterFullscreen
            }
        }
    }

    /// Records the latest window geometry snapshot and returns `true` iff the user manually
    /// resized the windowed frame (so macOS can schedule a gentle aspect settle).
    pub(super) fn record_window_snapshot(
        &mut self,
        input: WindowSnapshotInput,
        raw_display: impl FnOnce() -> platform::DisplayWorkBounds,
        now: Instant,
    ) -> bool {
        if self.portrait_restore.is_some() {
            return false;
        }
        let mut user_resized_now = false;
        if (input.fullscreen && self.is_pending_startup_fullscreen())
            || (input.maximized && self.is_pending_startup_maximized())
        {
            self.transition = WindowTransition::Idle;
        }
        if !input.fullscreen && !input.maximized && !self.is_pending_startup() {
            let display = self.effective_windowed_display(raw_display(), false, now);
            let rect = input.restore_bounds;
            if rect_is_valid(rect) {
                let programmatic = self.has_pending_exit_bounds()
                    || self.in_fullscreen_exit_grace(now)
                    || self
                        .ignore_custom_bounds_until
                        .is_some_and(|until| now < until);
                // Cover fitting tracks the client frame separately from the normal restore frame.
                let music = self.fit.in_music_fit;
                let (rect, prev_size, prev_origin) = if music {
                    let prev = self.fit.music_last_rect.replace(input.bounds);
                    (
                        input.bounds,
                        prev.map(|r| (r.w, r.h)),
                        prev.map(|r| (r.x, r.y)),
                    )
                } else {
                    let previous = (rect, self.last_window_size, self.last_window_origin);
                    self.remember_normal_frame(rect);
                    previous
                };
                if !programmatic {
                    user_resized_now = prev_size
                        .is_some_and(|(w, h)| (w - rect.w).abs() > 2.0 || (h - rect.h).abs() > 2.0);
                    let moved = prev_origin
                        .is_some_and(|(x, y)| (x - rect.x).abs() > 2.0 || (y - rect.y).abs() > 2.0);
                    // A newer user gesture takes precedence over a deferred fullscreen exit.
                    if (user_resized_now || moved) && self.fit.pending_bounds.is_some() {
                        self.cancel_pending_bounds_apply();
                    }
                    if user_resized_now {
                        let (cw, ch) = input.chrome_insets;
                        let size = Some(((rect.w - cw).max(1.), (rect.h - ch).max(1.)));
                        if music {
                            self.fit.music_desired_viewport_size = size;
                        } else {
                            self.fit.snap_generation = None;
                            self.fit.user_desired_video_size = size;
                        }
                    }
                    if !music && (!input.fit_enabled || user_resized_now || moved) {
                        let default_centered = default_centered_rect(
                            display,
                            input.fit_enabled,
                            input.active_video,
                            input.chrome_insets,
                        );
                        if !rect_approx_eq(input.bounds, default_centered) {
                            self.custom_window_bounds = Some(CustomWindowBounds::from_rect(rect));
                        }
                    }
                }
            }
        } else if self.last_window_size.is_none() {
            let rect = input.restore_bounds;
            if rect_is_valid(rect) {
                self.remember_normal_frame(rect);
                if self.custom_window_bounds.is_none() {
                    let display = resolve_windowed_display_bounds(
                        raw_display(),
                        self.last_windowed_display,
                        input.fullscreen,
                    );
                    let default_centered = default_centered_rect(
                        display,
                        input.fit_enabled,
                        input.active_video,
                        input.chrome_insets,
                    );
                    if !rect_approx_eq(rect, default_centered) {
                        self.custom_window_bounds = Some(CustomWindowBounds::from_rect(rect));
                    }
                }
            }
        }
        let effective_fs = input.fullscreen || self.is_pending_startup_fullscreen();
        self.last_window_maximized =
            !effective_fs && (input.maximized || self.is_pending_startup_maximized());
        user_resized_now
    }

    /// Phase 1 of fullscreen sync: flips `fullscreen` iff it actually changed.
    /// Returning `false` means fullscreen state did not change.
    pub(super) fn begin_fullscreen_sync(&mut self, fs: bool) -> bool {
        if fs == self.fullscreen {
            return false;
        }
        self.fullscreen = fs;
        true
    }

    /// Phase 2 of fullscreen sync: updates transition phase, fit baseline, and returns
    /// the post-transition geometry action for the caller to execute.
    pub(super) fn finish_fullscreen_sync(
        &mut self,
        exit_ctx: impl FnOnce() -> FullscreenExitContext,
        now: Instant,
    ) -> FullscreenTransitionAction {
        if self.fullscreen {
            self.transition = WindowTransition::Idle;
            self.cancel_pending_bounds_apply();
            return FullscreenTransitionAction::EnteredFullscreen;
        }
        let transition = self.transition;
        // Keep pre-fullscreen desktop work bounds authoritative across macOS Space exit
        // frames where `NSScreen.visibleFrame` still briefly omits the Dock.
        self.transition = WindowTransition::FullscreenExitGrace {
            until: now + Duration::from_millis(800),
        };
        // GPUI restores the native window frame on ordinary exits. Both that frame
        // and explicit cycle targets must survive the immediate viewport fit pass.
        // Fullscreen chrome dimensions are not a windowed resize request (#171, #361).
        let ctx = exit_ctx();
        self.fit.fitted_video = ctx.active_video.map(|video| video.key);
        self.fit.applied_chrome_h = ctx.chrome_insets.1;
        self.fit.last_enabled = ctx.fit_enabled;
        if let WindowTransition::AwaitingFullscreenExit(restore) = transition {
            let display = self.effective_windowed_display(ctx.raw_display, true, now);
            let target = restore.unwrap_or_else(|| {
                default_centered_rect(
                    display,
                    ctx.fit_enabled,
                    ctx.active_video.map(|video| video.size),
                    ctx.chrome_insets,
                )
            });
            FullscreenTransitionAction::ExitedScheduleBounds(BoundsRequest::Explicit(target))
        } else {
            FullscreenTransitionAction::ExitedSyncWindowFit
        }
    }

    /// Builds the final persistence snapshot for `AppModel::shutdown_with_coordinator`.
    pub(in crate::ui) fn shutdown_snapshot(&self) -> WindowStateSnapshot {
        if let Some(r) = self.portrait_restore {
            return WindowStateSnapshot {
                normal_origin: Some((r.x, r.y)),
                normal_size: Some((r.w, r.h)),
                maximized: false,
                fullscreen: false,
            };
        }
        let fullscreen = self.effective_fullscreen();
        let pending_restore = match self.fit.pending_bounds {
            Some(BoundsRequest::MusicRestore(rect)) => Some(rect),
            _ => None,
        };
        let music_saved = self.fit.pre_music_bounds.or(pending_restore);
        let fallback_origin = music_saved.map(|r| (r.x, r.y)).or(self.last_window_origin);
        let fallback_size = music_saved.map(|r| (r.w, r.h)).or(self.last_window_size);
        let (normal_origin, normal_size) = if fullscreen || self.last_window_maximized {
            match self.custom_window_bounds {
                Some(custom) => (custom.origin.or(fallback_origin), Some(custom.size)),
                None => (fallback_origin, fallback_size),
            }
        } else if !self.has_pending_exit_bounds() {
            (fallback_origin, fallback_size)
        } else {
            (fallback_origin, None)
        };
        WindowStateSnapshot {
            normal_origin,
            normal_size,
            maximized: self.last_window_maximized,
            fullscreen,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use iris_app::{
        InitialWindowMode, InitialWindowState, MIN_WINDOW_SIZE, WindowFitAnchor,
        compute_fitted_window_rect,
    };
    use iris_core::settings::{DEFAULT_WINDOW_SIZE, OpenWindowSize};

    use super::{
        ActiveVideoFit, BoundsApplyInput, BoundsCompletion, BoundsRequest,
        CurrentWindowPresentation, CustomWindowBounds, FullscreenExitContext,
        FullscreenTransitionAction, MUSIC_COVER_TARGET_SIDE, MusicCoverFitInput, PresetResizeInput,
        WindowBoundsApplyAction, WindowCyclePlan, WindowCycleTarget, WindowFitInput, WindowFitPlan,
        WindowGeometryState, WindowRect, WindowSnapshotInput, centered_rect_in_display,
        next_window_cycle_target, rect_has_positive_geometry, rect_is_valid, resolve_custom_rect,
        resolve_custom_rect_for_fit, resolve_window_bounds_apply, resolve_windowed_display_bounds,
    };
    use super::{OpenWindowSizeInput, OpenWindowSizePlan};
    use crate::platform::DisplayWorkBounds;

    fn rect(x: f32, y: f32, w: f32, h: f32) -> WindowRect {
        WindowRect { x, y, w, h }
    }

    fn screen(w: f32, h: f32, top_inset: f32, bottom_inset: f32) -> DisplayWorkBounds {
        DisplayWorkBounds {
            x: 0.,
            y: 0.,
            w,
            h,
            top_inset,
            bottom_inset,
            left_inset: 0.,
            right_inset: 0.,
        }
    }

    fn media(generation: u64, w: f32, h: f32) -> ActiveVideoFit {
        ActiveVideoFit {
            size: (w, h),
            key: (generation, w as u32, h as u32),
        }
    }

    fn fit_at(actual_bounds: WindowRect) -> WindowFitInput {
        WindowFitInput {
            enabled: false,
            fullscreen: false,
            maximized: false,
            resizing_sidebar: false,
            chrome_insets: (0., 0.),
            active_video: None,
            music: MusicCoverFitInput::default(),
            actual_bounds,
        }
    }

    #[test]
    fn portrait_window_keeps_geometry_across_loads_and_restores_the_normal_snapshot() {
        let desktop = macos_desktop_display();
        let mut geom = WindowGeometryState::new(2., initial_normal(), true);
        let previous = WindowRect {
            x: 120.,
            y: 64.,
            w: 800.,
            h: 800.,
        };
        let work = desktop.usable_work_rect();
        let target = geom.enter_portrait(previous, work).unwrap();
        assert_eq!(
            (target.x, target.y, target.w, target.h),
            (340., 144., 360., 640.)
        );
        assert!(geom.enter_portrait(target, work).is_none());
        let snapshot = geom.shutdown_snapshot();
        assert_eq!(snapshot.normal_size, Some((800., 800.)));
        assert_eq!(snapshot.normal_origin, Some((120., 64.)));
        for (generation, w, h) in [(3, 1080, 1920), (4, 1920, 1080)] {
            let plan = geom.plan_window_fit(
                WindowFitInput {
                    enabled: true,
                    fullscreen: false,
                    maximized: false,
                    resizing_sidebar: false,
                    music: MusicCoverFitInput::default(),
                    chrome_insets: (0., 0.),
                    active_video: Some(ActiveVideoFit {
                        size: (w as f32, h as f32),
                        key: (generation, w, h),
                    }),
                    actual_bounds: target,
                },
                || desktop,
                None,
                Instant::now(),
            );
            assert!(plan.schedule_bounds.is_none());
            if generation == 3 {
                let lock = plan.aspect_lock.unwrap().unwrap();
                assert_eq!((lock.min_width, lock.aspect), (320., 9. / 16.));
            }
        }
        geom.register_bounds_apply_target(BoundsRequest::Explicit(target));
        assert_eq!(geom.leave_portrait(), Some(previous));
        assert!(geom.fit.pending_bounds.is_none());
        assert!(geom.leave_portrait().is_none());
    }

    #[test]
    fn portrait_window_fits_short_and_offset_work_areas_or_declines_entry() {
        let mut geom = WindowGeometryState::new(1., initial_normal(), true);
        let previous = WindowRect {
            x: -200.,
            y: 99.,
            w: 1000.,
            h: 600.,
        };
        let mut work = iris_app::WorkRect {
            x: -1024.,
            y: 40.,
            w: 1024.,
            h: 600.,
        };
        let target = geom.enter_portrait(previous, work).unwrap();
        assert_eq!(
            (target.x, target.y, target.w, target.h),
            (-338., 40., 338., 600.)
        );
        geom.leave_portrait();
        work.h = 500.;
        let target = geom.enter_portrait(previous, work).unwrap();
        assert_eq!((target.w, target.h), (320., 500.));
        geom.leave_portrait();
        work.w = 319.;
        assert!(geom.enter_portrait(previous, work).is_none());
        assert!(geom.portrait_restore().is_none());
    }

    fn snapshot_at(bounds: WindowRect) -> WindowSnapshotInput {
        WindowSnapshotInput {
            fullscreen: false,
            maximized: false,
            bounds,
            restore_bounds: bounds,
            fit_enabled: false,
            active_video: None,
            chrome_insets: (0., 0.),
        }
    }

    fn open_input(preference: OpenWindowSize, generation: u64) -> OpenWindowSizeInput {
        OpenWindowSizeInput {
            preference,
            loaded_video_generation: Some(generation),
            backing_scale: 1.0,
            preset_owns_window_size: false,
            custom_workbench: false,
        }
    }

    fn cover_fit(cover: Option<ActiveVideoFit>) -> MusicCoverFitInput {
        MusicCoverFitInput {
            setting_enabled: true,
            paused_for_layout: false,
            cover,
        }
    }

    fn macos_desktop_display() -> DisplayWorkBounds {
        screen(1470., 956., 34., 76.)
    }

    fn macos_fullscreen_space_display() -> DisplayWorkBounds {
        screen(1470., 956., 33., 0.)
    }

    fn initial_normal() -> InitialWindowState {
        InitialWindowState {
            origin: None,
            size: DEFAULT_WINDOW_SIZE,
            mode: InitialWindowMode::Windowed,
        }
    }

    #[test]
    fn invalid_display_metrics_fall_back_to_finite_centered_geometry() {
        let invalid = DisplayWorkBounds {
            x: f32::NAN,
            y: f32::INFINITY,
            w: f32::NAN,
            h: f32::NEG_INFINITY,
            top_inset: f32::NAN,
            left_inset: f32::INFINITY,
            right_inset: -10.0,
            bottom_inset: f32::NAN,
        };
        let rect = centered_rect_in_display(DEFAULT_WINDOW_SIZE, invalid);
        assert!(rect.x.is_finite() && rect.y.is_finite());
        assert!(rect.w.is_finite() && rect.h.is_finite());
        assert!(rect.w >= 480.0 && rect.h >= 300.0);
        assert_eq!(invalid.usable_work_rect().x, 0.0);
        assert_eq!(invalid.usable_work_rect().y, 0.0);
        assert!(invalid.usable_work_rect().w.is_finite());
        assert!(invalid.usable_work_rect().h.is_finite());
    }

    #[test]
    fn extreme_display_insets_keep_work_rect_finite() {
        let display = DisplayWorkBounds {
            x: f32::MAX,
            y: f32::MAX,
            w: f32::MAX,
            h: f32::MAX,
            top_inset: f32::MAX,
            left_inset: f32::MAX,
            right_inset: f32::MAX,
            bottom_inset: f32::MAX,
        };
        let work = display.usable_work_rect();
        assert!(
            [work.x, work.y, work.w, work.h]
                .into_iter()
                .all(|value| value.is_finite())
        );
    }

    #[test]
    fn window_size_cycle_deduplicates_and_excludes_maximized() {
        let display = screen(1920., 1080., 25., 0.);
        let def = centered_rect_in_display(DEFAULT_WINDOW_SIZE, display);
        assert_eq!(def, rect(320., 140., 1280., 800.));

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
        assert_eq!(resolved, rect(100., 120., 1440., 860.));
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
        assert_eq!(recentered, rect(410., 190., 1100., 700.));

        let notched = screen(1440., 840., 37., 0.);
        let notched_def = centered_rect_in_display(DEFAULT_WINDOW_SIZE, notched);
        assert!(notched_def.y >= 37.);
    }

    #[test]
    fn window_fit_cycle_uses_desktop_work_area_refits_last_custom_and_recovers_narrow_windows() {
        let desktop = macos_desktop_display();
        let fullscreen_space = macos_fullscreen_space_display();
        let resolved_display =
            resolve_windowed_display_bounds(fullscreen_space, Some(desktop), true);
        assert_eq!(resolved_display, desktop);

        let def_16_9 = compute_fitted_window_rect(
            (1280., 720.),
            None,
            (0., 0.),
            resolved_display.usable_work_rect(),
            MIN_WINDOW_SIZE,
            WindowFitAnchor::CenterInWorkArea,
        );
        assert_eq!(def_16_9, rect(95., 97., 1280., 720.));
        let def_9_16 = compute_fitted_window_rect(
            (720., 1280.),
            None,
            (0., 0.),
            resolved_display.usable_work_rect(),
            MIN_WINDOW_SIZE,
            WindowFitAnchor::CenterInWorkArea,
        );
        assert_eq!(def_9_16, rect(495., 34., 480., 846.));

        // LastCustom recorded from a 16:9 video re-fits cleanly to a 9:16 video (no black bars),
        // and deduplicates when the re-fitted rect equals DefaultCentered.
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
        let def_4_3 = compute_fitted_window_rect(
            (960., 720.),
            None,
            (0., 0.),
            desktop.usable_work_rect(),
            MIN_WINDOW_SIZE,
            WindowFitAnchor::CenterInWorkArea,
        );
        let fitted_custom_4_3 = resolve_custom_rect_for_fit(
            Some(custom_small),
            desktop,
            def_4_3,
            Some(((960., 720.), (0., 0.))),
        )
        .expect("distinct custom rect should remain selectable");
        assert!(rect_is_valid(fitted_custom_4_3));
        assert!(((fitted_custom_4_3.w / fitted_custom_4_3.h) - (4.0 / 3.0)).abs() < 0.02);

        // A window narrower than 480 still has positive geometry and recovers on the next video.
        let squeezed = rect(475., 34., 476., 846.);
        assert!(!rect_is_valid(squeezed));
        assert!(rect_has_positive_geometry(squeezed));
        let recovered = compute_fitted_window_rect(
            (1280., 720.),
            None,
            (0., 0.),
            desktop.usable_work_rect(),
            MIN_WINDOW_SIZE,
            WindowFitAnchor::KeepCenter(squeezed),
        );
        assert!(rect_is_valid(recovered));
        assert_eq!(recovered.w, 1280.);
        assert_eq!(recovered.h, 720.);

        // Portrait LastCustom height-clamping must NOT shrink subsequent landscape videos.
        let desired_custom = (1000., 563.);
        let portrait_clamped = compute_fitted_window_rect(
            (720., 1280.),
            Some(desired_custom),
            (0., 0.),
            desktop.usable_work_rect(),
            MIN_WINDOW_SIZE,
            WindowFitAnchor::KeepCenter(rect(79., 118., 1000., 563.)),
        );
        assert_eq!((portrait_clamped.w, portrait_clamped.h), (480., 846.));
        let restored_landscape = compute_fitted_window_rect(
            (1280., 720.),
            Some(desired_custom),
            (0., 0.),
            desktop.usable_work_rect(),
            MIN_WINDOW_SIZE,
            WindowFitAnchor::KeepCenter(portrait_clamped),
        );
        assert!((restored_landscape.w - 1000.).abs() <= 1.0);
        assert!((restored_landscape.h - 563.).abs() <= 1.0);
    }

    #[test]
    fn bounds_requests_only_cancel_when_superseded() {
        let actual = rect(100., 120., 852., 480.);
        let target = WindowRect {
            w: 960.,
            h: 540.,
            ..actual
        };
        let request = |rect| BoundsRequest::Media(rect, (1, 1280, 720));
        assert_eq!(
            resolve_window_bounds_apply(actual, Some(request(target)), false),
            WindowBoundsApplyAction::Schedule(request(target))
        );
        assert_eq!(
            resolve_window_bounds_apply(actual, Some(request(actual)), true),
            WindowBoundsApplyAction::CancelPending
        );
        assert_eq!(
            resolve_window_bounds_apply(actual, Some(request(actual)), false),
            WindowBoundsApplyAction::Keep
        );
        assert_eq!(
            resolve_window_bounds_apply(actual, None, true),
            WindowBoundsApplyAction::Keep
        );
    }

    #[test]
    fn disabling_fit_cancels_an_inflight_resize_before_it_can_apply() {
        let now = Instant::now();
        let display = macos_desktop_display();
        let input = WindowFitInput {
            enabled: true,
            chrome_insets: (0., 60.),
            active_video: Some(media(7, 1920., 1080.)),
            ..fit_at(rect(100., 100., 960., 700.))
        };
        // Losing the video or disabling fit before the native call invalidates the correction.
        for next in [
            WindowFitInput {
                enabled: false,
                ..input
            },
            WindowFitInput {
                active_video: None,
                ..input
            },
        ] {
            let mut geom = WindowGeometryState::new(2.0, initial_normal(), false);
            let target = geom
                .plan_window_fit(input, || display, None, now)
                .schedule_bounds
                .expect("non-fitting viewport should schedule a correction");
            let seq = geom.register_bounds_apply_target(target);
            let disabled = geom.plan_window_fit(next, || display, None, now);
            assert_eq!(disabled.schedule_bounds, None);
            assert!(!geom.claim_bounds_apply(seq));
            assert!(geom.fit.pending_bounds.is_none());
        }
    }

    #[test]
    fn bounds_lifecycle_does_not_transfer_an_open_resize_to_identical_new_media() {
        let now = Instant::now();
        let bounds = rect(100., 100., 960., 600.);
        let input = |generation| WindowFitInput {
            active_video: Some(media(generation, 1280., 720.)),
            ..fit_at(bounds)
        };
        for (first, next, accepted) in [(7, 7, true), (7, 8, false), (8, 7, false)] {
            let mut geom = WindowGeometryState::new(1., initial_normal(), false);
            let OpenWindowSizePlan::Handled(plan) = geom.plan_open_window_size(
                open_input(OpenWindowSize::Scale100, first),
                input(first),
                macos_desktop_display,
                &|_, _| (0., 0.),
                now,
            ) else {
                panic!("first media should request its open size");
            };
            let request = plan.schedule_bounds.unwrap();
            assert_eq!((request.rect().w, request.rect().h), (1280., 720.));
            let seq = geom.register_bounds_apply_target(request);
            let next_fit = geom.plan_window_fit(input(next), macos_desktop_display, None, now);
            assert!(next_fit.schedule_bounds.is_none());
            assert_eq!(geom.claim_bounds_apply(seq), accepted, "{first} -> {next}");
            assert!(!geom.claim_bounds_apply(seq));
            // A new gesture can arrive before the old task is consumed or cancelled.
            geom.register_bounds_apply_target(request);
            geom.request_video_snap(Some(next));
            geom.cancel_pending_bounds_apply();
            assert_eq!(geom.video_snap_ready(Some(next), input(next)), !accepted);
        }
    }

    #[test]
    fn bounds_lifecycle_recovers_a_missing_normal_frame_notification() {
        let now = Instant::now();
        let mut geom = WindowGeometryState::new(1., initial_normal(), false);
        let custom = rect(60., 80., 960., 600.);
        let target = rect(140., 100., 800., 560.);
        let observed = WindowSnapshotInput {
            // The restore frame and client origin need not coincide.
            restore_bounds: WindowRect { y: 104., ..target },
            ..snapshot_at(target)
        };
        for notified in [true, false] {
            geom.record_window_snapshot(snapshot_at(custom), macos_desktop_display, now);
            geom.begin_bounds_apply(now, false);
            let seq = geom.register_bounds_apply_target(BoundsRequest::Explicit(target));
            assert!(geom.claim_bounds_apply(seq));
            if notified {
                geom.record_window_snapshot(observed, macos_desktop_display, now);
            }
            // Before completion the missing callback leaves the old preset size visible.
            assert_eq!(
                geom.last_window_size(),
                Some(if notified { (800., 560.) } else { (960., 600.) })
            );
            let outcome = geom.finish_bounds_apply_task(seq, target, Some(observed));
            assert_eq!(
                outcome,
                if notified {
                    BoundsCompletion::Confirmed
                } else {
                    BoundsCompletion::Recovered
                }
            );
            let plan =
                geom.plan_window_fit(fit_at(observed.bounds), macos_desktop_display, None, now);
            assert!(plan.schedule_bounds.is_none(), "never resend the resize");
            assert_eq!(
                geom.last_window_size(),
                Some((800., 560.)),
                "notified={notified}"
            );
            assert_eq!(geom.shutdown_snapshot().normal_origin, Some((140., 104.)));
            assert_eq!(
                geom.custom_window_bounds,
                Some(CustomWindowBounds::from_rect(custom))
            );
        }
    }

    #[test]
    fn bounds_lifecycle_checks_the_live_window_before_and_after_the_native_call() {
        let bounds = rect(100., 100., 960., 600.);
        let target = rect(40., 70., 1080., 660.);
        let original = media(3, 1280., 720.);
        let request = BoundsRequest::Media(target, original.key);
        let source = BoundsApplyInput {
            frame: snapshot_at(bounds),
            generation: Some(3),
            media: Some(original),
            scale: 1.,
            dragging: false,
        };
        let changed = |frame| Some(BoundsApplyInput { frame, ..source });
        assert!(source.can_apply(request, Some(source)));
        let landed = changed(snapshot_at(target));
        assert!(
            !source.can_apply(request, landed),
            "the user already moved it"
        );
        assert_eq!(source.receipt(request, landed).unwrap().bounds, target);
        for live in [
            None, // closed window
            Some(BoundsApplyInput {
                dragging: true,
                ..source
            }),
            Some(BoundsApplyInput {
                scale: 2.,
                ..source
            }),
            Some(BoundsApplyInput {
                generation: None,
                media: None,
                ..source
            }),
            Some(BoundsApplyInput {
                generation: Some(4),
                media: Some(media(4, 1280., 720.)),
                ..source
            }),
            Some(BoundsApplyInput {
                media: Some(media(3, 720., 1280.)),
                ..source
            }),
            changed(WindowSnapshotInput {
                fullscreen: true,
                ..source.frame
            }),
        ] {
            assert!(!source.can_apply(request, live), "{live:?}");
            assert!(source.receipt(request, live).is_none(), "{live:?}");
        }
        for frame in [
            WindowSnapshotInput {
                maximized: true,
                ..source.frame
            },
            WindowSnapshotInput {
                chrome_insets: (170., 42.),
                ..source.frame
            },
            WindowSnapshotInput {
                fit_enabled: true,
                ..source.frame
            },
        ] {
            assert!(!source.can_apply(request, changed(frame)), "{frame:?}");
        }
        // An explicit window operation keeps its own authority across media changes.
        // Its old callback has no authority to repair the new load's cached frame.
        let explicit = BoundsRequest::Explicit(target);
        let replaced = Some(BoundsApplyInput {
            generation: Some(5),
            media: None,
            ..source
        });
        assert!(source.can_apply(explicit, replaced));
        assert!(source.receipt(explicit, replaced).is_none());
    }

    #[test]
    fn bounds_lifecycle_rejects_late_cancelled_duplicate_and_unconfirmed_receipts() {
        let original = rect(100., 100., 960., 600.);
        let target = rect(40., 70., 1080., 660.);
        let request = BoundsRequest::Explicit(target);
        let landed = snapshot_at(target);
        let mut geom = WindowGeometryState::new(1., initial_normal(), false);
        geom.record_window_snapshot(snapshot_at(original), macos_desktop_display, Instant::now());
        for observed in [
            None,
            Some(snapshot_at(original)),
            Some(WindowSnapshotInput {
                maximized: true,
                ..landed
            }),
            Some(WindowSnapshotInput {
                fullscreen: true,
                ..landed
            }),
            Some(WindowSnapshotInput {
                restore_bounds: original,
                ..landed
            }),
            Some(WindowSnapshotInput {
                restore_bounds: WindowRect {
                    x: f32::NAN,
                    ..target
                },
                ..landed
            }),
        ] {
            let seq = geom.register_bounds_apply_target(request);
            assert!(geom.claim_bounds_apply(seq));
            assert_eq!(
                geom.finish_bounds_apply_task(seq, target, observed),
                BoundsCompletion::Unconfirmed
            );
            assert_eq!(
                geom.finish_bounds_apply_task(seq, target, Some(landed)),
                BoundsCompletion::Superseded
            );
            assert_eq!(geom.last_window_size(), Some((960., 600.)));
        }
        let cancelled = geom.register_bounds_apply_target(request);
        assert!(geom.claim_bounds_apply(cancelled));
        geom.cancel_pending_bounds_apply();
        assert_eq!(
            geom.finish_bounds_apply_task(cancelled, target, Some(landed)),
            BoundsCompletion::Superseded
        );

        let old = geom.register_bounds_apply_target(request);
        assert!(geom.claim_bounds_apply(old));
        let new = geom.register_bounds_apply_target(request);
        assert_eq!(
            geom.finish_bounds_apply_task(old, target, Some(landed)),
            BoundsCompletion::Superseded
        );
        assert_eq!(geom.last_window_size(), Some((960., 600.)));
        assert!(geom.claim_bounds_apply(new));
        assert_eq!(
            geom.finish_bounds_apply_task(new, target, Some(landed)),
            BoundsCompletion::Recovered
        );
        for repeated in [old, new] {
            assert_eq!(
                geom.finish_bounds_apply_task(repeated, original, Some(snapshot_at(original))),
                BoundsCompletion::Superseded
            );
        }
        assert_eq!(geom.last_window_size(), Some((1080., 660.)));
        assert_eq!(
            geom.custom_window_bounds,
            Some(CustomWindowBounds::from_rect(original))
        );
    }

    #[test]
    fn fixed_window_resize_survives_pending_load_and_replacement() {
        let now = Instant::now();
        let bounds = rect(120., 100., 960., 540.);
        // Preparing another item leaves the previous session's dimensions visible.
        let video = media(7, 1280., 720.);
        let loading = BoundsApplyInput {
            frame: WindowSnapshotInput {
                active_video: Some(video.size),
                ..snapshot_at(bounds)
            },
            generation: None,
            media: None,
            scale: 1.,
            dragging: false,
        };
        let replaced = BoundsApplyInput {
            generation: Some(8),
            media: Some(media(8, 1280., 720.)),
            ..loading
        };
        for (desired, minimum) in [
            ((320., 200.), (240., 120.)),
            ((800., 500.), MIN_WINDOW_SIZE),
        ] {
            let mut geom = WindowGeometryState::new(1., initial_normal(), false);
            let plan = geom.plan_window_resize_with_min(
                PresetResizeInput {
                    desired,
                    fullscreen: false,
                    maximized: false,
                    bounds,
                    raw_display: macos_desktop_display(),
                    fit_enabled: false,
                    active_video: Some(video),
                    chrome_insets: (0., 0.),
                },
                minimum,
                now,
            );
            let request = plan.schedule_bounds.expect("fixed size requested");
            assert_eq!((request.rect().w, request.rect().h), desired);
            assert!(
                loading.can_apply(request, Some(loading)),
                "pending load cancelled {request:?}"
            );
            assert!(loading.can_apply(request, Some(replaced)));
            assert!(loading.receipt(request, Some(replaced)).is_none());
            let seq = geom.register_bounds_apply_target(request);
            geom.plan_window_fit(fit_at(bounds), macos_desktop_display, None, now);
            assert!(geom.claim_bounds_apply(seq));
            assert!(!geom.claim_bounds_apply(seq));
        }
    }

    #[test]
    fn idle_fit_preserves_window_resizes_but_revokes_video_scaling() {
        let now = Instant::now();
        let bounds = rect(120., 100., 960., 540.);
        let display = macos_desktop_display();
        for active_video in [None, Some(media(1, 1280., 720.))] {
            let mut geom = WindowGeometryState::new(2., initial_normal(), false);
            let plan = if let Some(video) = active_video {
                geom.plan_video_scale(bounds, rect(280., 190., 640., 360.), (0., 0.), false, video)
            } else {
                geom.plan_window_resize_with_min(
                    PresetResizeInput {
                        desired: (640., 360.),
                        fullscreen: false,
                        maximized: false,
                        bounds,
                        raw_display: display,
                        fit_enabled: false,
                        active_video,
                        chrome_insets: (0., 0.),
                    },
                    MIN_WINDOW_SIZE,
                    now,
                )
            };
            let seq = geom.register_bounds_apply_target(plan.schedule_bounds.unwrap());
            geom.plan_window_fit(fit_at(bounds), || display, None, now);
            assert_eq!(geom.claim_bounds_apply(seq), active_video.is_none());
        }
    }

    #[test]
    fn manual_exit_preserves_native_top_right_frame_across_fit_sync() {
        let now = Instant::now();
        let desktop = macos_desktop_display();
        let video = Some(media(1, 1920., 1080.));
        let frame = rect(730., 40., 720., 540.);
        for enabled in [true, false] {
            let mut geom = WindowGeometryState::new(2., initial_normal(), false);
            let normal = WindowFitInput {
                enabled,
                chrome_insets: (0., 80.),
                active_video: video,
                ..fit_at(frame)
            };
            assert!(geom.prepare_manual_fullscreen_toggle(false));
            assert!(geom.begin_fullscreen_sync(true));
            geom.finish_fullscreen_sync(|| unreachable!(), now);
            geom.plan_window_fit(
                WindowFitInput {
                    fullscreen: true,
                    chrome_insets: (0., 0.),
                    actual_bounds: rect(0., 0., desktop.w, desktop.h),
                    ..normal
                },
                || desktop,
                None,
                now,
            );
            assert!(!geom.prepare_manual_fullscreen_toggle(true));
            assert!(geom.begin_fullscreen_sync(false));
            assert_eq!(
                geom.finish_fullscreen_sync(
                    || FullscreenExitContext {
                        raw_display: desktop,
                        fit_enabled: enabled,
                        active_video: video,
                        chrome_insets: normal.chrome_insets,
                    },
                    now
                ),
                FullscreenTransitionAction::ExitedSyncWindowFit
            );
            let plan = geom.plan_window_fit(normal, || desktop, None, now);
            assert_eq!(plan.schedule_bounds, None);
            assert_eq!(plan.aspect_lock.flatten().is_some(), enabled);
        }
    }

    #[test]
    fn fullscreen_exit_to_default_centered_keeps_centering_across_immediate_fit_sync() {
        let t0 = Instant::now();
        let desktop = macos_desktop_display();
        let fs_space = macos_fullscreen_space_display();
        let custom_rect = rect(20., 44., 960., 540.);
        let screen = rect(0., 0., 1470., 956.);
        let video = Some(media(2, 1280., 720.));
        let default = rect(95., 58., 1280., 798.);
        for (enabled, active_video, expected_centered) in [
            (true, video, rect(95., 97., 1280., 720.)),
            (false, video, default),
            (true, None, default),
            (false, None, default),
        ] {
            let mut geom = WindowGeometryState::new(2.0, initial_normal(), false);
            let normal = WindowSnapshotInput {
                fit_enabled: enabled,
                active_video: active_video.map(|v| v.size),
                ..snapshot_at(custom_rect)
            };
            let fullscreen = WindowSnapshotInput {
                fullscreen: true,
                bounds: screen,
                ..normal
            };
            let fit = WindowFitInput {
                enabled,
                active_video,
                ..fit_at(custom_rect)
            };
            geom.record_windowed_display(false, || desktop, t0);
            geom.record_window_snapshot(normal, || desktop, t0);

            // Enter fullscreen, then switch video inside fullscreen to a new generation.
            assert!(geom.begin_fullscreen_sync(true));
            assert_eq!(
                geom.finish_fullscreen_sync(
                    || unreachable!("entering fullscreen never queries exit context"),
                    t0 + Duration::from_millis(100)
                ),
                FullscreenTransitionAction::EnteredFullscreen
            );
            geom.plan_window_fit(
                WindowFitInput {
                    fullscreen: true,
                    actual_bounds: screen,
                    ..fit
                },
                || fs_space,
                None,
                t0 + Duration::from_millis(150),
            );

            // Enter queues one restore. A second Enter during the transition is ignored.
            let cycle =
                geom.plan_window_cycle(fullscreen, fs_space, t0 + Duration::from_millis(200));
            assert_eq!(cycle, WindowCyclePlan::ExitFullscreen);
            let dup = geom.plan_window_cycle(fullscreen, fs_space, t0 + Duration::from_millis(210));
            assert_eq!(dup, WindowCyclePlan::Noop);

            // The fullscreen Space still reports a Dock-less visible frame.
            let t_exit = t0 + Duration::from_millis(300);
            assert!(geom.begin_fullscreen_sync(false));
            let action = geom.finish_fullscreen_sync(
                || FullscreenExitContext {
                    raw_display: fs_space,
                    fit_enabled: enabled,
                    active_video,
                    chrome_insets: (0., 0.),
                },
                t_exit,
            );
            let request = BoundsRequest::Explicit(expected_centered);
            assert_eq!(
                action,
                FullscreenTransitionAction::ExitedScheduleBounds(request)
            );
            geom.queue_exit_bounds(request);
            // A live resize can postpone the native operation until another callback.
            assert_eq!(geom.take_unscheduled_bounds(), Some(request));
            assert_eq!(geom.take_unscheduled_bounds(), None);
            geom.begin_bounds_apply(t_exit, true);
            let seq = geom.register_bounds_apply_target(request);

            // sync_window_and_viewport samples the old frame and syncs fit before the task runs.
            let follow_up = t_exit + Duration::from_millis(5);
            let user_resized = geom.record_window_snapshot(normal, || fs_space, follow_up);
            assert!(!user_resized);
            let follow_up_fit = geom.plan_window_fit(fit, || fs_space, None, follow_up);
            assert_eq!(follow_up_fit.schedule_bounds, None);
            assert!(
                geom.claim_bounds_apply(seq),
                "lost exit with fit={enabled}, video={active_video:?}"
            );
            assert!(!geom.claim_bounds_apply(seq));
        }
    }

    #[test]
    fn later_user_actions_revoke_deferred_and_scheduled_exit_bounds() {
        let mut geom = WindowGeometryState::new(2., initial_normal(), false);
        let now = Instant::now();
        let initial = rect(30., 68., 900., 512.);
        let request = BoundsRequest::Explicit(rect(95., 58., 1280., 798.));
        geom.record_window_snapshot(snapshot_at(initial), macos_desktop_display, now);
        for (frame, resized) in [
            (rect(75., 68., 900., 512.), false),
            (rect(75., 68., 1040., 610.), true),
        ] {
            geom.queue_exit_bounds(request);
            assert_eq!(
                geom.record_window_snapshot(snapshot_at(frame), macos_desktop_display, now),
                resized
            );
            assert_eq!(geom.take_unscheduled_bounds(), None);
            assert_eq!(
                geom.custom_window_bounds,
                Some(CustomWindowBounds::from_rect(frame))
            );
        }

        geom.queue_exit_bounds(request);
        assert!(geom.prepare_manual_fullscreen_toggle(false));
        assert_eq!(geom.take_unscheduled_bounds(), None);
        let old = geom.register_bounds_apply_target(request);
        assert!(geom.prepare_manual_fullscreen_toggle(false));
        assert!(!geom.claim_bounds_apply(old));
        let new = geom.register_bounds_apply_target(BoundsRequest::Explicit(initial));
        assert!(!geom.claim_bounds_apply(old));
        assert!(geom.claim_bounds_apply(new));
    }

    #[test]
    fn closing_frameless_sidebar_supersedes_entry_fit_and_repeated_toggles_do_not_drift() {
        let now = Instant::now();
        let mut geom = WindowGeometryState::new(2.0, initial_normal(), false);
        let mut input = WindowFitInput {
            chrome_insets: (295., 36.),
            active_video: Some(media(1, 1920., 1080.)),
            ..fit_at(rect(100., 120., 1080., 480.))
        };
        // Enter frameless while the sidebar is docked, then close it before
        // the OS has applied the first resize. Only the newer target may run.
        let opened =
            geom.plan_window_fit(input, macos_desktop_display, Some(&|_, _| (295., 36.)), now);
        let opening = geom.register_bounds_apply_target(opened.schedule_bounds.unwrap());
        input.chrome_insets = (0., 0.);
        let closed =
            geom.plan_window_fit(input, macos_desktop_display, Some(&|_, _| (0., 0.)), now);
        let closing_request = closed.schedule_bounds.unwrap();
        let target = closing_request.rect();
        assert!((target.w - target.h * 16. / 9.).abs() <= 1.);
        let closing = geom.register_bounds_apply_target(closing_request);
        assert!(!geom.claim_bounds_apply(opening));
        assert!(geom.claim_bounds_apply(closing));
        geom.finish_bounds_apply_task(closing, target, Some(snapshot_at(target)));

        input.actual_bounds = target;
        for _ in 0..3 {
            input.chrome_insets = (295., 36.);
            let browsing = geom.plan_window_fit(input, macos_desktop_display, None, now);
            assert_eq!(browsing, WindowFitPlan::noop());
            input.chrome_insets = (0., 0.);
            let again =
                geom.plan_window_fit(input, macos_desktop_display, Some(&|_, _| (0., 0.)), now);
            assert_eq!(again, WindowFitPlan::noop());
        }

        // Manual sizing stays free. A later explicit layout transition removes
        // even a 0.8% residual bar, below the adaptive-stream deadband.
        input.actual_bounds.w += 8.;
        assert_eq!(
            geom.plan_window_fit(input, macos_desktop_display, None, now),
            WindowFitPlan::noop()
        );
        let fitted =
            geom.plan_window_fit(input, macos_desktop_display, Some(&|_, _| (0., 0.)), now);
        assert!(fitted.schedule_bounds.is_some());
        assert!(!geom.fit.last_enabled);
        assert!(geom.fit.last_aspect_lock.is_none());
    }

    #[test]
    fn startup_grace_and_shutdown_snapshot_preserve_saved_geometry() {
        let initial_fs = InitialWindowState {
            origin: Some((120., 80.)),
            size: (1100., 700.),
            mode: InitialWindowMode::Fullscreen,
        };
        let mut geom = WindowGeometryState::new(2.0, initial_fs, true);

        // Before fullscreen engages, shutdown preserves custom bounds and fullscreen flag.
        let snap_pending = geom.shutdown_snapshot();
        assert_eq!(snap_pending.normal_origin, Some((120., 80.)));
        assert_eq!(snap_pending.normal_size, Some((1100., 700.)));
        assert!(snap_pending.fullscreen);
        assert!(!snap_pending.maximized);

        // Startup grace expiry returns true only once for PendingStartup(Fullscreen).
        assert!(geom.finish_startup_grace());
        assert!(!geom.finish_startup_grace());

        // Startup maximized returns false on finish_startup_grace.
        let initial_max = InitialWindowState {
            origin: Some((50., 60.)),
            size: (1000., 640.),
            mode: InitialWindowMode::Maximized,
        };
        let mut geom_max = WindowGeometryState::new(1.0, initial_max, true);
        assert!(!geom_max.finish_startup_grace());
        let snap_max = geom_max.shutdown_snapshot();
        assert!(snap_max.maximized);
        assert!(!snap_max.fullscreen);
        assert_eq!(snap_max.normal_size, Some((1000., 640.)));
    }

    #[test]
    fn asymmetric_frame_keeps_saved_placement_across_restarts_and_manual_moves() {
        let now = Instant::now();
        let display = screen(1920., 1080., 0., 0.);
        // Measured at 100% DPI on Windows: the outer rect is (525,94,1296,808),
        // the client begins at (533,94), and GPUI's restore rect at (533,98).
        let mut initial = InitialWindowState {
            origin: Some((533., 98.)),
            size: (1280., 800.),
            mode: InitialWindowMode::Windowed,
        };
        let snapshot = |(x, y)| WindowSnapshotInput {
            bounds: rect(x, y - 4., 1280., 800.),
            ..snapshot_at(rect(x, y, 1280., 800.))
        };
        for _ in 0..10 {
            let mut geom = WindowGeometryState::new(1., initial, true);
            let input = snapshot(initial.origin.unwrap());
            assert!(!geom.record_window_snapshot(input, || display, now));
            let saved = geom.shutdown_snapshot();
            assert_eq!(saved.normal_origin, Some((533., 98.)));
            assert_eq!(saved.normal_size, Some(initial.size));
            initial.origin = saved.normal_origin;
        }

        // A deliberate move must be saved, while Enter must send the original
        // client position (not the GPUI placement) to the native bounds setter.
        let mut geom = WindowGeometryState::new(1., initial, true);
        let moved = snapshot((183., 202.));
        geom.record_window_snapshot(moved, || display, now);
        assert_eq!(geom.shutdown_snapshot().normal_origin, Some((183., 202.)));
        assert_eq!(
            geom.plan_window_cycle(moved, display, now),
            WindowCyclePlan::EnterFullscreen
        );
        let centered = snapshot((320., 144.));
        let request = BoundsRequest::Explicit(moved.bounds);
        assert_eq!(
            geom.plan_window_cycle(centered, display, now),
            WindowCyclePlan::ScheduleBounds(request)
        );
        let seq = geom.register_bounds_apply_target(request);
        geom.plan_window_fit(fit_at(centered.bounds), || display, None, now);
        assert!(geom.claim_bounds_apply(seq));
    }

    #[test]
    fn manual_fullscreen_toggle_and_programmatic_grace_protect_custom_bounds() {
        let t0 = Instant::now();
        let desktop = macos_desktop_display();
        let mut geom = WindowGeometryState::new(2.0, initial_normal(), false);

        // Establish initial windowed bounds, then simulate a genuine user drag-resize.
        let snapshot = |bounds| WindowSnapshotInput {
            fit_enabled: true,
            active_video: Some((1280., 720.)),
            ..snapshot_at(bounds)
        };
        let initial = rect(95., 97., 1280., 720.);
        let dragged = rect(40., 60., 1000., 562.);
        assert!(!geom.record_window_snapshot(snapshot(initial), || desktop, t0,));
        assert!(geom.record_window_snapshot(
            snapshot(dragged),
            || desktop,
            t0 + Duration::from_millis(20),
        ));

        // Programmatic bounds apply sets a 450ms grace window so OS frames during resize
        // do not register as user resizes or overwrite custom_window_bounds.
        let t_prog = t0 + Duration::from_millis(50);
        let _ = geom.begin_bounds_apply(t_prog, true);
        let transient_os = rect(200., 120., 800., 450.);
        assert!(!geom.record_window_snapshot(
            snapshot(transient_os),
            || desktop,
            t_prog + Duration::from_millis(100),
        ));

        // Manual fullscreen toggle clears pending startup/exit and asks caller to clear OS lock
        // only when entering fullscreen.
        assert!(geom.prepare_manual_fullscreen_toggle(false));
        assert!(!geom.prepare_manual_fullscreen_toggle(true));
    }

    #[test]
    fn preset_resize_clamps_to_usable_work_rect_syncs_fit_and_defers_across_fullscreen() {
        let t0 = Instant::now();
        let desktop = DisplayWorkBounds {
            left_inset: 48.,
            ..macos_desktop_display()
        };
        let work = desktop.usable_work_rect();
        let mut geom = WindowGeometryState::new(2.0, initial_normal(), false);
        geom.record_windowed_display(false, || desktop, t0);

        // 1. Non-fitted resize near bottom-left edge must stay inside usable_work_rect (respecting
        //    left Dock / bottom Taskbar insets) rather than sliding behind system chrome.
        let near_edge = rect(0., 780., 500., 320.);
        let plan = geom.plan_window_resize_with_min(
            PresetResizeInput {
                desired: (640., 360.),
                fullscreen: false,
                maximized: false,
                bounds: near_edge,
                raw_display: desktop,
                fit_enabled: false,
                active_video: None,
                chrome_insets: (0., 0.),
            },
            (480., 300.),
            t0,
        );
        let target = plan
            .schedule_bounds
            .expect("normal preset resize must schedule bounds")
            .rect();
        assert!(target.x >= work.x - 0.01);
        assert!(target.y >= work.y - 0.01);
        assert!(target.x + target.w <= work.x + work.w + 0.01);
        assert!(target.y + target.h <= work.y + work.h + 0.01);

        // 2. Fitted preset resize updates FitTracker baseline atomically so an immediate follow-up
        //    `plan_window_fit` at the resized bounds produces zero second resize.
        let video = media(7, 1920., 1080.);
        let fit_plan = geom.plan_window_resize_with_min(
            PresetResizeInput {
                desired: (640., 360.),
                fullscreen: false,
                maximized: false,
                bounds: rect(200., 120., 1100., 700.),
                raw_display: desktop,
                fit_enabled: true,
                active_video: Some(video),
                chrome_insets: (0., 0.),
            },
            (480., 300.),
            t0 + Duration::from_millis(10),
        );
        let request = fit_plan.schedule_bounds.expect("fitted preset target");
        assert!(request.matches_media(Some(video)));
        assert!(!request.matches_media(Some(media(8, 1920., 1080.))));
        let fitted = request.rect();
        assert!((fitted.w - 640.).abs() <= 2.0);
        assert!((fitted.h - 360.).abs() <= 2.0);
        let followup = geom.plan_window_fit(
            WindowFitInput {
                enabled: true,
                active_video: Some(video),
                ..fit_at(fitted)
            },
            || desktop,
            None,
            t0 + Duration::from_millis(20),
        );
        assert_eq!(followup.schedule_bounds, None);

        // 3. Fullscreen preset resize stays in fullscreen without arming AwaitingFullscreenExit,
        //    so OS fullscreen exit syncs fit cleanly without teleporting to a stale target.
        assert!(geom.begin_fullscreen_sync(true));
        assert_eq!(
            geom.finish_fullscreen_sync(
                || unreachable!("entering fullscreen never reads exit_ctx"),
                t0 + Duration::from_millis(30)
            ),
            FullscreenTransitionAction::EnteredFullscreen
        );
        let fs_plan = geom.plan_window_resize_with_min(
            PresetResizeInput {
                desired: (640., 360.),
                fullscreen: true,
                maximized: false,
                bounds: rect(0., 0., 1470., 956.),
                raw_display: macos_fullscreen_space_display(),
                fit_enabled: true,
                active_video: Some(video),
                chrome_insets: (0., 0.),
            },
            MIN_WINDOW_SIZE,
            t0 + Duration::from_millis(40),
        );
        assert_eq!(fs_plan.schedule_bounds, None);
        assert!(!geom.has_pending_exit_bounds());
        assert!(geom.begin_fullscreen_sync(false));
        let exit_action = geom.finish_fullscreen_sync(
            || FullscreenExitContext {
                raw_display: macos_fullscreen_space_display(),
                fit_enabled: true,
                active_video: Some(video),
                chrome_insets: (0., 0.),
            },
            t0 + Duration::from_millis(50),
        );
        assert_eq!(exit_action, FullscreenTransitionAction::ExitedSyncWindowFit);

        // 4. Invalid / undersized desired sizes are ignored cleanly.
        assert_eq!(
            geom.plan_window_resize_with_min(
                PresetResizeInput {
                    desired: (200., 200.),
                    fullscreen: false,
                    maximized: false,
                    bounds: near_edge,
                    raw_display: desktop,
                    fit_enabled: false,
                    active_video: None,
                    chrome_insets: (0., 0.),
                },
                MIN_WINDOW_SIZE,
                t0 + Duration::from_millis(60),
            ),
            WindowFitPlan::noop()
        );
    }

    #[test]
    fn fullscreen_preset_resize_does_not_brick_enter_cycle_and_compact_min_size_is_respected() {
        let t0 = Instant::now();
        let desktop = macos_desktop_display();
        let fs_space = macos_fullscreen_space_display();
        let mut geom = WindowGeometryState::new(2.0, initial_normal(), false);
        geom.record_windowed_display(false, || desktop, t0);

        // Enter fullscreen and apply a sized preset.
        assert!(geom.begin_fullscreen_sync(true));
        assert_eq!(
            geom.finish_fullscreen_sync(
                || unreachable!("entering fullscreen never reads exit_ctx"),
                t0 + Duration::from_millis(10),
            ),
            FullscreenTransitionAction::EnteredFullscreen
        );
        let fs_bounds = rect(0., 0., 1470., 956.);
        let plan = geom.plan_window_resize_with_min(
            PresetResizeInput {
                desired: (800., 500.),
                fullscreen: true,
                maximized: false,
                bounds: fs_bounds,
                raw_display: fs_space,
                fit_enabled: false,
                active_video: None,
                chrome_insets: (0., 0.),
            },
            MIN_WINDOW_SIZE,
            t0 + Duration::from_millis(20),
        );
        assert_eq!(plan.schedule_bounds, None);
        assert!(!geom.has_pending_exit_bounds());

        // Pressing Enter in fullscreen must still exit fullscreen (never Noop!).
        let cycle = geom.plan_window_cycle(
            WindowSnapshotInput {
                fullscreen: true,
                restore_bounds: rect(100., 100., 1000., 640.),
                ..snapshot_at(fs_bounds)
            },
            fs_space,
            t0 + Duration::from_millis(30),
        );
        assert_eq!(cycle, WindowCyclePlan::ExitFullscreen);

        // Compact custom workbench resize with fit_enabled honors explicit min_size (< 480x300).
        let mut compact_geom = WindowGeometryState::new(1.0, initial_normal(), false);
        let compact = compact_geom
            .plan_window_resize_with_min(
                PresetResizeInput {
                    desired: (320., 180.),
                    fullscreen: false,
                    maximized: false,
                    bounds: rect(100., 100., 960., 540.),
                    raw_display: desktop,
                    fit_enabled: true,
                    active_video: Some(media(1, 1920., 1080.)),
                    chrome_insets: (0., 0.),
                },
                (240., 120.),
                t0 + Duration::from_millis(40),
            )
            .schedule_bounds
            .expect("compact workbench resize should schedule bounds")
            .rect();
        assert!(
            compact.w < MIN_WINDOW_SIZE.0 && compact.h < MIN_WINDOW_SIZE.1,
            "compact workbench target should respect explicit min_size, got {}x{}",
            compact.w,
            compact.h
        );
    }

    #[test]
    fn plan_window_fit_skips_display_query_on_steady_state_frames() {
        let now = Instant::now();
        let display = macos_desktop_display();
        let mut geom = WindowGeometryState::new(2.0, initial_normal(), false);
        let input = WindowFitInput {
            enabled: true,
            active_video: Some(media(1, 1920., 1080.)),
            chrome_insets: (0., 60.),
            ..fit_at(rect(100., 100., 960., 700.))
        };
        // Use a non-16:9 starting viewport (960x640 = 3:2) so calm Fit-to-Video genuinely
        // emits an initial fit target before reaching steady state.
        let mut display_calls = 0usize;
        let first = geom.plan_window_fit(
            input,
            || {
                display_calls += 1;
                display
            },
            None,
            now,
        );
        assert_eq!(display_calls, 1);
        let settled_bounds = first.schedule_bounds.expect("initial fit target").rect();
        let steady_input = WindowFitInput {
            actual_bounds: settled_bounds,
            ..input
        };
        let steady = geom.plan_window_fit(
            steady_input,
            || {
                display_calls += 1;
                display
            },
            None,
            now,
        );
        assert_eq!(
            display_calls, 1,
            "steady-state frame must not re-query platform display bounds"
        );
        assert!(steady.schedule_bounds.is_none());
    }

    #[test]
    fn calm_fit_preserves_viewport_size_and_skips_same_aspect_dash_switches() {
        let t0 = Instant::now();
        let desktop = macos_desktop_display();
        let mut geom = WindowGeometryState::new(2.0, initial_normal(), false);

        // 1. Turning fit on for a 16:9 4K video in an already-16:9 960x540 window keeps
        //    the current 960x540 size (no raw 1:1 4K jump and zero setFrame:).
        let current_16_9 = rect(120., 120., 960., 540.);
        let video_fit = |bounds, video| WindowFitInput {
            enabled: true,
            active_video: Some(video),
            ..fit_at(bounds)
        };
        let p_turn_on = geom.plan_window_fit(
            video_fit(current_16_9, media(1, 3840., 2160.)),
            || desktop,
            None,
            t0,
        );
        assert_eq!(p_turn_on.schedule_bounds, None);

        // 2. DASH adaptive resolution switches (4K -> 720p -> 1080p -> minor crop 1920x1072)
        //    all fall within FIT_ASPECT_DEADBAND and trigger zero window resizes.
        for (idx, (vw, vh)) in [(1280., 720.), (1920., 1080.), (1920., 1072.)]
            .into_iter()
            .enumerate()
        {
            let plan = geom.plan_window_fit(
                video_fit(current_16_9, media(2 + idx as u64, vw, vh)),
                || desktop,
                None,
                t0 + Duration::from_millis(20 * (idx as u64 + 1)),
            );
            assert_eq!(plan.schedule_bounds, None);
        }

        // 3. True aspect change (16:9 -> 4:3) fits smoothly around the preserved 960x540 area
        //    (not raw 1:1 1440x1080 pixels), and switching back to 16:9 restores ~960x540.
        let p_4_3 = geom.plan_window_fit(
            video_fit(current_16_9, media(10, 1440., 1080.)),
            || desktop,
            None,
            t0 + Duration::from_millis(120),
        );
        let fitted_4_3 = p_4_3
            .schedule_bounds
            .expect("4:3 aspect change must fit")
            .rect();
        assert!(fitted_4_3.w < 1000. && fitted_4_3.h < 700.);
        assert!(((fitted_4_3.w / fitted_4_3.h) - (4.0 / 3.0)).abs() < 0.02);

        let p_back = geom.plan_window_fit(
            video_fit(fitted_4_3, media(11, 1920., 1080.)),
            || desktop,
            None,
            t0 + Duration::from_millis(160),
        );
        let restored = p_back
            .schedule_bounds
            .expect("returning to 16:9 must restore landscape aspect")
            .rect();
        assert!((restored.w - 960.).abs() <= 2.0);
        assert!((restored.h - 540.).abs() <= 2.0);
    }

    #[test]
    fn frameless_snap_waits_for_dimensions_only_on_the_original_load() {
        let now = Instant::now();
        let display = macos_desktop_display();
        let mut geom = WindowGeometryState::new(2., initial_normal(), false);
        let bounds = rect(80., 100., 1080., 480.);
        let loading = fit_at(bounds);
        let ready = WindowFitInput {
            active_video: Some(media(42, 1920., 1080.)),
            ..loading
        };

        geom.request_video_snap(Some(42));
        assert!(!geom.video_snap_ready(Some(42), loading));
        assert!(
            geom.plan_window_fit(loading, || display, None, now)
                .schedule_bounds
                .is_none()
        );
        assert!(geom.video_snap_ready(Some(42), ready));
        let request = geom
            .plan_window_fit(ready, || display, Some(&|_, _| (0., 0.)), now)
            .schedule_bounds
            .expect("late dimensions must trigger the original snap");
        let target = request.rect();
        assert!(((target.w / target.h) - 16. / 9.).abs() < 0.01);
        let seq = geom.register_bounds_apply_target(request);
        // A second decoder notification arrives before the deferred resize runs.
        assert!(geom.video_snap_ready(Some(42), ready));
        assert!(
            geom.plan_window_fit(ready, || display, Some(&|_, _| (0., 0.)), now)
                .schedule_bounds
                .is_none()
        );
        assert!(geom.claim_bounds_apply(seq));
        assert!(!geom.video_snap_ready(Some(42), ready));
        assert!(!geom.fit.last_enabled);
        assert!(geom.fit.last_aspect_lock.is_none());

        for (generation, next) in [
            (
                Some(43),
                WindowFitInput {
                    active_video: Some(media(43, 1920., 1080.)),
                    ..loading
                },
            ),
            (None, loading), // home, non-video, failed load, or leaving frameless
            (
                Some(42),
                WindowFitInput {
                    fullscreen: true,
                    ..loading
                },
            ),
            (
                Some(42),
                WindowFitInput {
                    maximized: true,
                    ..loading
                },
            ),
            (
                Some(42),
                WindowFitInput {
                    resizing_sidebar: true,
                    ..loading
                },
            ),
        ] {
            geom.request_video_snap(Some(42));
            assert!(!geom.video_snap_ready(generation, next));
            assert!(!geom.video_snap_ready(Some(42), ready));
        }

        // Manual sizing while the decoder is still waiting takes precedence.
        let mut geom = WindowGeometryState::new(2., initial_normal(), false);
        let initial = snapshot_at(bounds);
        geom.record_window_snapshot(initial, || display, now);
        geom.request_video_snap(Some(42));
        let resized = WindowRect { w: 900., ..bounds };
        assert!(geom.record_window_snapshot(
            WindowSnapshotInput {
                bounds: resized,
                restore_bounds: resized,
                ..initial
            },
            || display,
            now
        ));
        assert!(!geom.video_snap_ready(Some(42), ready));
    }

    #[test]
    fn one_shot_video_fit_snaps_frameless_viewport_with_or_without_docked_sidebar() {
        let t0 = Instant::now();
        let desktop = macos_desktop_display();
        let mut geom = WindowGeometryState::new(2.0, initial_normal(), false);

        // 1. Even with continuous Fit-to-Video disabled (`enabled: false`), entering frameless
        //    with a 16:9 video inside a taller 960x700 window snaps to 16:9 without leaving
        //    continuous fit enabled or installing a lock.
        let target = geom
            .plan_window_fit(
                WindowFitInput {
                    active_video: Some(media(1, 1920., 1080.)),
                    ..fit_at(rect(120., 80., 960., 700.))
                },
                || desktop,
                Some(&|_, _| (0., 0.)),
                t0,
            )
            .schedule_bounds
            .expect("non-16:9 window must snap on frameless entry")
            .rect();
        assert!(((target.w / target.h) - (16.0 / 9.0)).abs() < 0.02);
        assert!(!geom.fit.last_enabled);
        assert!(geom.fit.last_aspect_lock.is_none());

        // 2. With a docked sidebar open (including responsive width refinement), the video area
        //    (`target.w - sidebar_w`) tightly fits 16:9 while keeping the sidebar open.
        let sidebar_for = |win_w: f32, win_h: f32| {
            if iris_app::resolve_sidebar_layout_mode(win_w, win_h, false).is_floating() {
                (0., 0.)
            } else {
                ((win_w * 0.235).clamp(240., 340.), 36.)
            }
        };
        let start = rect(80., 60., 1100., 720.);
        let initial_sw = sidebar_for(start.w, start.h);
        let with_sidebar = geom
            .plan_window_fit(
                WindowFitInput {
                    chrome_insets: initial_sw,
                    active_video: Some(media(2, 1920., 1080.)),
                    ..fit_at(start)
                },
                || desktop,
                Some(&sidebar_for),
                t0 + Duration::from_millis(50),
            )
            .schedule_bounds
            .expect("docked sidebar window must snap video viewport to 16:9")
            .rect();
        let (sw, th) = sidebar_for(with_sidebar.w, with_sidebar.h);
        assert!(sw > 0.);
        let width_error = (with_sidebar.w - sw) - (with_sidebar.h - th) * 16. / 9.;
        assert!(
            width_error.abs() <= 1.,
            "unexpected residual bars: {width_error}"
        );

        // 3. Fullscreen, maximized, no active video, or already-fitted windows are no-ops.
        for (fs, max, video, bounds) in [
            (true, false, Some(media(1, 1920., 1080.)), start),
            (false, true, Some(media(1, 1920., 1080.)), start),
            (false, false, None, start),
            (
                false,
                false,
                Some(media(1, 1920., 1080.)),
                rect(100., 100., 960., 540.),
            ),
        ] {
            assert!(
                geom.plan_window_fit(
                    WindowFitInput {
                        fullscreen: fs,
                        maximized: max,
                        active_video: video,
                        ..fit_at(bounds)
                    },
                    || desktop,
                    Some(&|_, _| (0., 0.)),
                    t0 + Duration::from_millis(100),
                )
                .schedule_bounds
                .is_none()
            );
        }
    }

    #[test]
    fn one_shot_video_fit_drops_sidebar_inset_when_portrait_snap_crosses_into_floating_mode() {
        let t0 = Instant::now();
        let desktop = macos_desktop_display();
        let mut geom = WindowGeometryState::new(2.0, initial_normal(), false);
        let sidebar_for = |win_w: f32, win_h: f32| {
            if iris_app::resolve_sidebar_layout_mode(win_w, win_h, false).is_floating() {
                (0., 0.)
            } else {
                ((win_w * 0.235).clamp(240., 340.), 36.)
            }
        };
        // Wide landscape window with docked sidebar open playing a 9:16 portrait video.
        let start = rect(120., 80., 1000., 600.);
        let initial_sw = sidebar_for(start.w, start.h);
        assert!(initial_sw.0 > 0.0, "start window must be docked");

        let snapped = geom
            .plan_window_fit(
                WindowFitInput {
                    chrome_insets: initial_sw,
                    active_video: Some(media(3, 1080., 1920.)),
                    ..fit_at(start)
                },
                || desktop,
                Some(&sidebar_for),
                t0,
            )
            .schedule_bounds
            .expect("portrait video snap must produce a resized target")
            .rect();

        assert!(
            iris_app::resolve_sidebar_layout_mode(snapped.w, snapped.h, false).is_floating(),
            "snapped portrait target ({}x{}) should enter floating-sidebar mode",
            snapped.w,
            snapped.h,
        );
        assert!(
            ((snapped.w / snapped.h) - (9.0 / 16.0)).abs() < 0.02,
            "expected tight 9:16 window without phantom sidebar width, got {}x{} (ratio {:.3})",
            snapped.w,
            snapped.h,
            snapped.w / snapped.h,
        );
    }

    #[test]
    fn open_window_size_scales_clamps_to_work_area_and_fires_once_per_generation() {
        let now = Instant::now();
        let fhd = screen(1920., 1080., 0., 40.);
        let current = rect(320., 120., 1280., 800.);
        let no_insets = |_: f32, _: f32| (0., 0.);
        let mut geom = WindowGeometryState::new(1.0, initial_normal(), false);

        // 1. Scale100 on 1280x720 (< 1920x1040 work area) opens at exact 1280x720.
        let fit_720 = WindowFitInput {
            active_video: Some(media(1, 1280., 720.)),
            ..fit_at(current)
        };
        let plan = geom.plan_open_window_size(
            open_input(OpenWindowSize::Scale100, 1),
            fit_720,
            || fhd,
            &no_insets,
            now,
        );
        let OpenWindowSizePlan::Handled(fit_plan) = plan else {
            panic!("expected Handled plan, got {plan:?}");
        };
        let request = fit_plan.schedule_bounds.expect("should resize to 1280x720");
        let target = request.rect();
        assert_eq!((target.w, target.h), (1280., 720.));

        // Register pending resize: a concurrent `plan_window_fit` before `apply()` runs must
        // preserve the pending open-size resize when continuous fit is already off.
        let seq = geom.register_bounds_apply_target(request);
        assert_eq!(
            geom.plan_open_window_size(
                open_input(OpenWindowSize::Scale100, 1),
                fit_720,
                || fhd,
                &no_insets,
                now,
            ),
            OpenWindowSizePlan::Continue
        );
        let concurrent = geom.plan_window_fit(fit_720, || fhd, None, now);
        assert_eq!(concurrent.schedule_bounds, None);
        assert!(geom.claim_bounds_apply(seq));

        // 2. Scale100 on 3840x2160 (> 1920x1040 work area) shrinks proportionally to fit work area.
        let fit_4k = WindowFitInput {
            active_video: Some(media(2, 3840., 2160.)),
            actual_bounds: target,
            ..fit_720
        };
        let OpenWindowSizePlan::Handled(plan_4k) = geom.plan_open_window_size(
            open_input(OpenWindowSize::Scale100, 2),
            fit_4k,
            || fhd,
            &no_insets,
            now,
        ) else {
            panic!("expected Handled plan for 4K video");
        };
        let rect_4k = plan_4k
            .schedule_bounds
            .expect("4K video should resize")
            .rect();
        assert!(rect_4k.w <= 1920. && rect_4k.h <= 1040.);
        assert!((rect_4k.h - 1040.).abs() <= 1.0);
        assert!(((rect_4k.w / rect_4k.h) - (16.0 / 9.0)).abs() < 0.01);

        // 3. Scale50 on small 640x360 video (320x180 target) respects MIN_WINDOW_SIZE (480x300).
        let fit_small = WindowFitInput {
            active_video: Some(media(3, 640., 360.)),
            actual_bounds: current,
            ..fit_720
        };
        let OpenWindowSizePlan::Handled(plan_small) = geom.plan_open_window_size(
            open_input(OpenWindowSize::Scale50, 3),
            fit_small,
            || fhd,
            &no_insets,
            now,
        ) else {
            panic!("expected Handled plan for small video");
        };
        let rect_small = plan_small
            .schedule_bounds
            .expect("small video should resize")
            .rect();
        assert!(rect_small.w >= MIN_WINDOW_SIZE.0 && rect_small.h >= MIN_WINDOW_SIZE.1);
        assert!(((rect_small.w / rect_small.h) - (16.0 / 9.0)).abs() < 0.01);

        // 4. HiDPI backing=2.0 with Scale150/Scale200 sizes in physical pixels + chrome insets.
        let chrome_insets = |_: f32, _: f32| (288., 72.);
        let fit_hidpi = WindowFitInput {
            chrome_insets: (288., 72.),
            active_video: Some(media(4, 1920., 1080.)),
            actual_bounds: current,
            ..fit_720
        };
        let OpenWindowSizePlan::Handled(plan_150) = geom.plan_open_window_size(
            OpenWindowSizeInput {
                backing_scale: 2.0,
                ..open_input(OpenWindowSize::Scale150, 4)
            },
            fit_hidpi,
            || fhd,
            &chrome_insets,
            now,
        ) else {
            panic!("expected Handled plan for HiDPI Scale150");
        };
        let rect_150 = plan_150
            .schedule_bounds
            .expect("HiDPI 150% should resize")
            .rect();
        // 1920*1.5/2 = 1440, 1080*1.5/2 = 810, plus (288, 72) chrome = (1728, 882).
        assert_eq!((rect_150.w, rect_150.h), (1728., 882.));
    }

    #[test]
    fn open_window_size_respects_fullscreen_maximized_presets_and_fullscreen_mode() {
        let now = Instant::now();
        let desktop = macos_desktop_display();
        let no_insets = |_: f32, _: f32| (0., 0.);
        let base_fit = WindowFitInput {
            enabled: true,
            active_video: Some(media(1, 1280., 720.)),
            ..fit_at(rect(80., 80., 960., 600.))
        };

        // Default observes generation without resizing, so changing preference mid-video
        // never surprises the currently playing video.
        let mut geom = WindowGeometryState::new(1.0, initial_normal(), false);
        assert_eq!(
            geom.plan_open_window_size(
                open_input(OpenWindowSize::Default, 1),
                base_fit,
                || desktop,
                &no_insets,
                now,
            ),
            OpenWindowSizePlan::Continue
        );
        assert_eq!(
            geom.plan_open_window_size(
                open_input(OpenWindowSize::Fullscreen, 1),
                base_fit,
                || desktop,
                &no_insets,
                now,
            ),
            OpenWindowSizePlan::Continue
        );

        // Next video (gen 2) with Fullscreen enters fullscreen cleanly once.
        let fs_plan = geom.plan_open_window_size(
            open_input(OpenWindowSize::Fullscreen, 2),
            WindowFitInput {
                active_video: Some(media(2, 1280., 720.)),
                ..base_fit
            },
            || desktop,
            &no_insets,
            now,
        );
        assert!(matches!(
            fs_plan,
            OpenWindowSizePlan::EnterFullscreen { generation: 2, .. }
        ));
        // Exiting fullscreen on the same generation does NOT bounce back to fullscreen.
        assert_eq!(
            geom.plan_open_window_size(
                open_input(OpenWindowSize::Fullscreen, 2),
                base_fit,
                || desktop,
                &no_insets,
                now,
            ),
            OpenWindowSizePlan::Continue
        );

        // Already fullscreen or pending startup fullscreen must NOT toggle fullscreen off!
        let mut startup_fs = WindowGeometryState::new(
            1.0,
            InitialWindowState {
                origin: None,
                size: DEFAULT_WINDOW_SIZE,
                mode: InitialWindowMode::Fullscreen,
            },
            false,
        );
        assert_eq!(
            startup_fs.plan_open_window_size(
                open_input(OpenWindowSize::Fullscreen, 1),
                base_fit,
                || desktop,
                &no_insets,
                now,
            ),
            OpenWindowSizePlan::Continue
        );

        // Maximized, fullscreen, size-locked preset, and custom workbench all suppress Scale100.
        for (fit_mod, preset_owns, custom_wb) in [
            (
                WindowFitInput {
                    maximized: true,
                    ..base_fit
                },
                false,
                false,
            ),
            (
                WindowFitInput {
                    fullscreen: true,
                    ..base_fit
                },
                false,
                false,
            ),
            (base_fit, true, false),
            (base_fit, false, true),
        ] {
            let mut g = WindowGeometryState::new(1.0, initial_normal(), false);
            assert_eq!(
                g.plan_open_window_size(
                    OpenWindowSizeInput {
                        preset_owns_window_size: preset_owns,
                        custom_workbench: custom_wb,
                        ..open_input(OpenWindowSize::Scale100, 5)
                    },
                    fit_mod,
                    || desktop,
                    &no_insets,
                    now,
                ),
                OpenWindowSizePlan::Continue
            );
        }

        // Fullscreen preference DOES transition cleanly from maximized when opening a video.
        let mut max_g = WindowGeometryState::new(1.0, initial_normal(), false);
        assert!(matches!(
            max_g.plan_open_window_size(
                open_input(OpenWindowSize::Fullscreen, 6),
                WindowFitInput {
                    maximized: true,
                    ..base_fit
                },
                || desktop,
                &no_insets,
                now,
            ),
            OpenWindowSizePlan::EnterFullscreen { generation: 6, .. }
        ));
    }

    #[test]
    fn music_cover_fit_sizes_window_to_cover_aspect_preserves_shutdown_and_restores_on_exit() {
        let t0 = Instant::now();
        let desktop = macos_desktop_display();
        let mut geom = WindowGeometryState::new(2.0, initial_normal(), false);
        let normal = rect(100., 80., 1200., 760.);
        let chrome = (0., 94.); // standard titlebar + docked bottom bar
        let music = |bounds, cover| WindowFitInput {
            chrome_insets: chrome,
            music: cover_fit(cover),
            ..fit_at(bounds)
        };

        // Seed normal window bounds before entering music mode.
        geom.record_window_snapshot(
            WindowSnapshotInput {
                chrome_insets: chrome,
                ..snapshot_at(normal)
            },
            || desktop,
            t0,
        );

        // 1. Open audio track with 1:1 square cover (1000x1000).
        let square_cover = media(1, 1000., 1000.);
        let enter = geom.plan_window_fit(
            music(normal, Some(square_cover)),
            || desktop,
            None,
            t0 + Duration::from_millis(10),
        );
        let sq_rect = enter
            .schedule_bounds
            .expect("square cover must fit window")
            .rect();
        assert!(geom.is_in_music_fit());
        assert!(
            ((sq_rect.w - MUSIC_COVER_TARGET_SIDE).abs() <= 2.0)
                && (((sq_rect.h - chrome.1) - MUSIC_COVER_TARGET_SIDE).abs() <= 2.0),
            "expected ~520x520 viewport + chrome, got {}x{}",
            sq_rect.w,
            sq_rect.h,
        );
        // Settled frame engages aspect lock matching 1:1 cover.
        let settled = geom.plan_window_fit(
            music(sq_rect, Some(square_cover)),
            || desktop,
            None,
            t0 + Duration::from_millis(30),
        );
        assert_eq!(settled.schedule_bounds, None);
        let lock = settled.aspect_lock.flatten().expect("cover aspect lock");
        assert!((lock.aspect - 1.0).abs() < 0.01);
        assert_eq!((lock.chrome_w, lock.chrome_h), chrome);

        // Quitting while in music mode must persist the pre-music normal bounds, not 520px.
        let snap = geom.shutdown_snapshot();
        assert_eq!(snap.normal_origin, Some((normal.x, normal.y)));
        assert_eq!(snap.normal_size, Some((normal.w, normal.h)));

        // 2. Switching to another 1:1 song must not resize the window.
        let same_aspect = geom.plan_window_fit(
            music(sq_rect, Some(media(2, 600., 600.))),
            || desktop,
            None,
            t0 + Duration::from_millis(50),
        );
        assert_eq!(same_aspect.schedule_bounds, None);

        // 3. Switching to a 16:9 OST cover resizes viewport proportionally to 16:9.
        let wide_cover = media(3, 1280., 720.);
        let wide_plan = geom.plan_window_fit(
            music(sq_rect, Some(wide_cover)),
            || desktop,
            None,
            t0 + Duration::from_millis(70),
        );
        let wide_rect = wide_plan
            .schedule_bounds
            .expect("16:9 cover must resize from 1:1")
            .rect();
        let vp_ratio = wide_rect.w / (wide_rect.h - chrome.1);
        assert!(
            (vp_ratio - (16.0 / 9.0)).abs() < 0.03,
            "expected ~16:9 cover viewport, got {vp_ratio:.3} ({}x{})",
            wide_rect.w,
            wide_rect.h,
        );

        // 4. Stopping playback (idle) restores exact pre-music bounds and clears aspect lock.
        let exit_plan = geom.plan_window_fit(
            music(wide_rect, None),
            || desktop,
            None,
            t0 + Duration::from_millis(90),
        );
        assert!(!geom.is_in_music_fit());
        assert_eq!(
            exit_plan.schedule_bounds,
            Some(BoundsRequest::MusicRestore(normal))
        );
    }

    #[test]
    fn music_cover_fit_transitions_cleanly_to_fit_video_sidebar_pause_and_setting_toggle() {
        let t0 = Instant::now();
        let desktop = macos_desktop_display();
        let mut geom = WindowGeometryState::new(2.0, initial_normal(), false);
        // Normal window already happens to be 16:9 (1280x720 with 0 chrome).
        let normal_16_9 = rect(90., 90., 1280., 720.);
        let cover = media(1, 800., 800.);
        let music_rect = geom
            .plan_window_fit(
                WindowFitInput {
                    enabled: true,
                    music: cover_fit(Some(cover)),
                    ..fit_at(normal_16_9)
                },
                || desktop,
                None,
                t0,
            )
            .schedule_bounds
            .expect("music cover fit target")
            .rect();

        // Opening a docked sidebar pauses music fit without losing `pre_music_bounds`.
        let paused = geom.plan_window_fit(
            WindowFitInput {
                enabled: true,
                chrome_insets: (280., 0.),
                music: MusicCoverFitInput {
                    paused_for_layout: true,
                    ..cover_fit(Some(cover))
                },
                ..fit_at(music_rect)
            },
            || desktop,
            None,
            t0 + Duration::from_millis(20),
        );
        assert_eq!(paused.schedule_bounds, None);
        assert!(geom.is_in_music_fit());

        // Switching from music mode straight to a 16:9 video with Fit-to-Video ON must
        // restore from `normal_16_9` (~1280x720), NOT stay stuck at compact `520x520`!
        let to_video = geom.plan_window_fit(
            WindowFitInput {
                enabled: true,
                active_video: Some(media(2, 1920., 1080.)),
                music: cover_fit(None),
                ..fit_at(music_rect)
            },
            || desktop,
            None,
            t0 + Duration::from_millis(40),
        );
        assert!(!geom.is_in_music_fit());
        let video_rect = to_video
            .schedule_bounds
            .expect("must expand back to video size from compact music window")
            .rect();
        assert!(
            (video_rect.w - 1280.).abs() <= 4.0 && (video_rect.h - 720.).abs() <= 4.0,
            "expected ~1280x720 video bounds restored from pre_music_bounds, got {}x{}",
            video_rect.w,
            video_rect.h,
        );

        // Re-entering music mode and toggling `music_fit_window` OFF restores pre-music bounds.
        let reenter = geom
            .plan_window_fit(
                WindowFitInput {
                    music: cover_fit(Some(media(3, 800., 800.))),
                    ..fit_at(video_rect)
                },
                || desktop,
                None,
                t0 + Duration::from_millis(60),
            )
            .schedule_bounds
            .expect("re-enter music cover fit")
            .rect();
        let disabled = WindowFitInput {
            music: MusicCoverFitInput {
                setting_enabled: false,
                ..cover_fit(Some(media(3, 800., 800.)))
            },
            ..fit_at(reenter)
        };
        let toggled_off =
            geom.plan_window_fit(disabled, || desktop, None, t0 + Duration::from_millis(80));
        assert!(!geom.is_in_music_fit());
        assert_eq!(
            toggled_off.schedule_bounds,
            Some(BoundsRequest::MusicRestore(video_rect))
        );

        // Intervening non-fit frames before the async bounds task runs MUST NOT cancel
        // the pending music-exit restore resize.
        let request = toggled_off.schedule_bounds.unwrap();
        let restore_target = request.rect();
        let seq = geom.register_bounds_apply_target(request);
        let intervening =
            geom.plan_window_fit(disabled, || desktop, None, t0 + Duration::from_millis(90));
        assert_eq!(intervening.schedule_bounds, None);
        // Shutdown while the restore is still in flight still persists `restore_target`.
        assert_eq!(
            geom.shutdown_snapshot().normal_size,
            Some((restore_target.w, restore_target.h))
        );
        assert!(
            geom.claim_bounds_apply(seq),
            "intervening non-fit frame must not cancel pending music-exit restore"
        );
        // Entering fullscreen while a music-exit restore is pending DOES cancel it.
        let reenter2 = geom
            .plan_window_fit(
                WindowFitInput {
                    music: cover_fit(Some(media(4, 800., 800.))),
                    ..fit_at(video_rect)
                },
                || desktop,
                None,
                t0 + Duration::from_millis(100),
            )
            .schedule_bounds
            .expect("reenter music fit")
            .rect();
        let exit2 = geom
            .plan_window_fit(
                WindowFitInput {
                    music: cover_fit(None),
                    ..fit_at(reenter2)
                },
                || desktop,
                None,
                t0 + Duration::from_millis(110),
            )
            .schedule_bounds
            .expect("music exit restore");
        let seq2 = geom.register_bounds_apply_target(exit2);
        let _ = geom.plan_window_fit(
            WindowFitInput {
                fullscreen: true,
                ..fit_at(reenter2)
            },
            || desktop,
            None,
            t0 + Duration::from_millis(120),
        );
        assert!(
            !geom.claim_bounds_apply(seq2),
            "entering fullscreen must cancel pending music-exit restore"
        );
    }

    #[test]
    fn music_restore_checks_original_titlebar_on_disconnected_displays() {
        let now = Instant::now();
        let desktop = macos_desktop_display();
        let centered = rect(135., 98., 1200., 760.);
        for (x, y, expected) in [
            (0., desktop.h, centered),
            (0., -desktop.h, centered),
            (-desktop.w, 0., centered),
            (desktop.w, 0., centered),
            (0., 0., rect(100., 80., 1200., 760.)),
        ] {
            let old_display = DisplayWorkBounds { x, y, ..desktop };
            let original = rect(x + 100., y + 80., 1200., 760.);
            let mut geom = WindowGeometryState::new(2., initial_normal(), false);
            let entered = geom
                .plan_window_fit(
                    WindowFitInput {
                        music: cover_fit(Some(media(1, 500., 500.))),
                        ..fit_at(original)
                    },
                    || old_display,
                    None,
                    now,
                )
                .schedule_bounds
                .unwrap()
                .rect();
            let moved = WindowRect {
                x: 200.,
                y: 200.,
                ..entered
            };
            let restore = geom.plan_window_fit(fit_at(moved), || desktop, None, now);
            assert_eq!(
                restore.schedule_bounds,
                Some(BoundsRequest::MusicRestore(expected))
            );
        }
    }

    #[test]
    fn untouched_window_uses_startup_visible_bounds_without_a_custom_stop() {
        let now = Instant::now();
        let desktop = screen(1470., 956., 34., 78.);
        let startup = rect(95., 58., 1280., 796.);
        let mut geom = WindowGeometryState::new(2., initial_normal(), false);
        let initial = snapshot_at(startup);
        geom.record_window_snapshot(initial, || desktop, now);
        assert!(geom.custom_window_bounds.is_none());
        assert_eq!(
            geom.plan_window_cycle(initial, desktop, now),
            WindowCyclePlan::EnterFullscreen
        );
        assert!(geom.begin_fullscreen_sync(true));
        geom.finish_fullscreen_sync(|| unreachable!(), now);
        let fullscreen = WindowSnapshotInput {
            fullscreen: true,
            bounds: rect(0., 33., 1470., 923.),
            ..initial
        };
        assert_eq!(
            geom.plan_window_cycle(fullscreen, desktop, now),
            WindowCyclePlan::ExitFullscreen
        );
        assert!(geom.begin_fullscreen_sync(false));
        let exit = geom.finish_fullscreen_sync(
            || FullscreenExitContext {
                raw_display: desktop,
                fit_enabled: false,
                active_video: None,
                chrome_insets: (0., 0.),
            },
            now,
        );
        let expected = BoundsRequest::Explicit(startup);
        assert_eq!(
            exit,
            FullscreenTransitionAction::ExitedScheduleBounds(expected)
        );
        // A new fullscreen request supersedes even an exit held by live resize.
        geom.queue_exit_bounds(expected);
        assert_eq!(
            geom.plan_window_cycle(initial, desktop, now),
            WindowCyclePlan::EnterFullscreen
        );
        assert!(geom.take_unscheduled_bounds().is_none());
    }
}
