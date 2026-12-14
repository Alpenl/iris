//! Per-window geometry. All presentation transitions, size choices and restore decisions
//! live here. Native backends report observations and execute the resulting actions.

use std::time::{Duration, Instant};

use iris_app::{
    FIT_ASPECT_DEADBAND, FitWindowRect, InitialWindowMode, InitialWindowState, MIN_WINDOW_SIZE,
    WindowFitAnchor, WindowStateSnapshot, aspect_within_deadband, compute_fitted_window_rect,
};
use iris_core::settings::DEFAULT_WINDOW_SIZE;

use crate::platform;

/// Position never determines whether two window sizes are distinct.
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

    fn same_size(self, other: Self) -> bool {
        (self.w - other.w).abs() <= WINDOW_CYCLE_TOLERANCE
            && (self.h - other.h).abs() <= WINDOW_CYCLE_TOLERANCE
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

/// Ordinary window geometry, including saved sizes without a known origin.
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
pub(super) enum NativeWindowMode {
    Windowed,
    Tiled,
    Maximized,
    Fullscreen,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum WindowMode {
    Starting(InitialWindowMode),
    Windowed,
    Tiled,
    Resizing,
    Maximized,
    // Win32 briefly restores its normal rectangle before entering fullscreen.
    EnteringFullscreen {
        maximized: bool,
        until: Instant,
    },
    Fullscreen {
        maximized: bool,
        exit_requested: Option<Instant>,
    },
    RestoringMaximized {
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

/// Keep the startup size cap, but center within the usable desktop.
pub(super) fn centered_rect_in_display(
    desired: (f32, f32),
    display: platform::DisplayWorkBounds,
) -> WindowRect {
    let work = display.usable_work_rect();
    let w = desired.0.clamp(
        MIN_WINDOW_SIZE.0,
        (display.w - 24.).min(work.w).max(MIN_WINDOW_SIZE.0),
    );
    let h = desired.1.clamp(
        MIN_WINDOW_SIZE.1,
        (display.h - 48.).min(work.h).max(MIN_WINDOW_SIZE.1),
    );
    let x = work.x + (work.w - w) * 0.5;
    let y = work.y + (work.h - h) * 0.5;
    WindowRect { x, y, w, h }
}

/// Computes the default size (`DefaultCentered`) for `display`, fitting to `active_video` when
/// `fit_enabled` is active.
pub(super) fn default_centered_rect(
    display: platform::DisplayWorkBounds,
    fit_enabled: bool,
    active_video: Option<(f32, f32)>,
    chrome_insets: (f32, f32),
) -> WindowRect {
    if fit_enabled && let Some(video) = active_video {
        return WindowRect::from_fit(compute_fitted_window_rect(
            video,
            None,
            chrome_insets,
            display.usable_work_rect(),
            MIN_WINDOW_SIZE,
            WindowFitAnchor::CenterInWorkArea,
        ));
    }
    centered_rect_in_display(DEFAULT_WINDOW_SIZE, display)
}

/// Resolves the manual size (`LastCustom`) onto `display` (clamping disconnected-monitor origins back
/// onto `display`), returning `None` if absent, invalid, or duplicate of `default_centered`.
#[cfg(test)]
pub(super) fn resolve_custom_rect(
    custom: Option<CustomWindowBounds>,
    display: platform::DisplayWorkBounds,
    default_centered: WindowRect,
) -> Option<WindowRect> {
    resolve_custom_rect_for_fit(custom, display, default_centered, None, None)
}

/// Resolves the manual size (`LastCustom`) onto `display`, optionally re-fitting it to an active video's
/// aspect ratio (`Some((video_display_size, chrome_insets))`) while preserving custom center and
/// video area, then deduplicating against `default_centered`.
pub(super) fn resolve_custom_rect_for_fit(
    custom: Option<CustomWindowBounds>,
    display: platform::DisplayWorkBounds,
    default_centered: WindowRect,
    fit_video: Option<((f32, f32), (f32, f32))>,
    viewport: Option<(f32, f32)>,
) -> Option<WindowRect> {
    let custom = custom?;
    let (cw, ch) = custom.size;
    if !cw.is_finite() || !ch.is_finite() || cw < 480. || ch < 300. {
        return None;
    }
    let work = display.usable_work_rect();
    let w = cw.min(work.w);
    let h = ch.min(work.h);
    let raw = if let Some((x, y)) = custom.origin
        && x.is_finite()
        && y.is_finite()
        && (x + w).min(work.x + work.w) - x.max(work.x) >= 120.
        && y >= display.y - 8.
        && y <= work.y + work.h - 60.
    {
        WindowRect {
            x: x.clamp(work.x, (work.x + work.w - w).max(work.x)),
            y: y.clamp(work.y, (work.y + work.h - h).max(work.y)),
            w,
            h,
        }
    } else {
        centered_rect_in_display((w, h), display)
    };
    let rect = if let Some((video, chrome)) = fit_video {
        let desired_video =
            viewport.unwrap_or(((cw - chrome.0).max(1.0), (ch - chrome.1).max(1.0)));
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
    if !rect.is_valid() || rect.same_size(default_centered) {
        None
    } else {
        Some(rect)
    }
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

/// Runtime tracking for `#155` window fit-to-video and interactive aspect locking.
#[derive(Default)]
struct FitTracker {
    /// A single frameless layout gesture, scoped to the load awaiting its video dimensions.
    snap_generation: Option<u64>,
    fitted_video: Option<(u64, u32, u32)>,
    /// Unclamped user-chosen video viewport size (from manual drag resize or `LastCustom`),
    /// preserved across video switches so clamping a tall portrait video never shrinks
    /// subsequent landscape videos.
    user_desired_video_size: Option<(f32, f32)>,
    applied_chrome_h: f32,
    last_enabled: bool,
    last_aspect_lock: Option<platform::WindowAspectLock>,
    resize_end_task: Option<gpui::Task<()>>,
    /// Target bounds of an in-flight async `schedule_set_window_bounds` call that has not yet
    /// executed `apply()`. Rapid toggles (e.g. double-Tab) derive from this target and cancel
    /// superseded tasks instead of computing from stale pre-resize `window.bounds()`.
    pending_bounds_target: Option<WindowRect>,
    bounds_apply_seq: u64,
    bounds_apply_task: Option<gpui::Task<()>>,
}

/// Active video display dimensions paired with its `(load_generation, width, height)` key.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct ActiveVideoFit {
    pub(super) size: (f32, f32),
    pub(super) key: (u64, u32, u32),
}

/// Inputs sampled from the live window and shell to evaluate Fit-to-Video synchronization.
#[derive(Clone, Copy, Debug)]
pub(super) struct WindowFitInput {
    pub(super) enabled: bool,
    pub(super) resizing_sidebar: bool,
    pub(super) chrome_insets: (f32, f32),
    pub(super) active_video: Option<ActiveVideoFit>,
    pub(super) actual_bounds: WindowRect,
}

/// Side effects emitted by [`WindowGeometryState::plan_window_fit`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct WindowFitPlan {
    /// `Some(lock)` means the platform aspect-ratio lock changed and must be synchronized.
    pub(super) aspect_lock: Option<Option<platform::WindowAspectLock>>,
    /// `Some(rect)` means the caller should schedule an async window-bounds update to `rect`.
    pub(super) schedule_bounds: Option<WindowRect>,
}

impl WindowFitPlan {
    const fn noop() -> Self {
        Self {
            aspect_lock: None,
            schedule_bounds: None,
        }
    }
}

/// Window commands emitted for keyboard, menu and native presentation changes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum WindowAction {
    None,
    SetBounds(WindowRect),
    ToggleFullscreen,
    ToggleMaximize,
}

pub(in crate::ui) struct WindowGeometryState {
    mode: WindowMode,
    fit: FitTracker,
    // A confirmed normal frame and a user-selected size serve different purposes.
    // Auto-fit can change the former, but never writes the latter.
    normal: Option<CustomWindowBounds>,
    custom: Option<CustomWindowBounds>,
    // Captured with the manual frame. A future Enter may use different titlebar insets.
    custom_viewport: Option<(f32, f32)>,
    before_frameless: Option<CustomWindowBounds>,
    // An explicit size survives fullscreen. Resolve it against desktop insets on exit.
    requested: Option<CustomWindowBounds>,
    last_windowed_display: Option<platform::DisplayWorkBounds>,
    desktop_settles_at: Option<Instant>,
    last_scale: f64,
}

impl WindowGeometryState {
    pub(super) fn new(
        initial_scale: f64,
        initial_window: InitialWindowState,
        has_saved_size: bool,
    ) -> Self {
        let saved = has_saved_size.then_some(CustomWindowBounds {
            origin: initial_window.origin,
            size: initial_window.size,
        });
        Self {
            mode: if initial_window.mode == InitialWindowMode::Windowed {
                WindowMode::Windowed
            } else {
                WindowMode::Starting(initial_window.mode)
            },
            fit: FitTracker::default(),
            normal: saved,
            custom: saved,
            custom_viewport: None,
            before_frameless: None,
            requested: None,
            last_windowed_display: None,
            desktop_settles_at: None,
            last_scale: initial_scale,
        }
    }

    pub(in crate::ui) fn is_fullscreen(&self) -> bool {
        matches!(self.mode, WindowMode::Fullscreen { .. })
    }

    pub(super) fn may_be_tiled(&self, rect: WindowRect) -> bool {
        // A move alone or our own resize must never turn a normal frame into a tile.
        self.fit.pending_bounds_target.is_none()
            && !self.is_resizing()
            && self
                .normal
                .is_none_or(|normal| normal.size != (rect.w, rect.h))
    }

    pub(super) fn is_resizing(&self) -> bool {
        self.mode == WindowMode::Resizing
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
    pub(super) fn preset_size(&self, live: Option<WindowRect>) -> Option<(f32, f32)> {
        if self.mode == WindowMode::Windowed
            && let Some(rect) = self.fit.pending_bounds_target.or(live)
            && rect.is_valid()
        {
            return Some((rect.w, rect.h));
        }
        self.normal.map(|b| b.size)
    }

    #[inline]
    pub(in crate::ui) fn last_windowed_display_work_w(&self) -> Option<f32> {
        self.last_windowed_display.map(|d| d.usable_work_rect().w)
    }

    #[inline]
    pub(super) fn clear_resize_end_task(&mut self) {
        self.fit.resize_end_task = None;
    }

    #[inline]
    pub(super) fn resize_end_scheduled(&self) -> bool {
        self.fit.resize_end_task.is_some()
    }

    pub(super) fn set_resize_end_task(&mut self, task: gpui::Task<()>) {
        self.fit.resize_end_task = Some(task);
    }

    fn in_fullscreen_exit_grace(&self, now: Instant) -> bool {
        // Only the desktop work area needs time to settle after leaving a Space.
        // Never discard a user gesture on the basis of this deadline.
        self.desktop_settles_at.is_some_and(|until| now < until)
    }

    fn cancel_auto_resize(&mut self) {
        self.fit.snap_generation = None;
        self.fit.resize_end_task = None;
        self.cancel_pending_bounds_apply();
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

    pub(in crate::ui) fn finish_startup_grace(&mut self) -> bool {
        if let WindowMode::Starting(mode) = self.mode {
            self.mode = WindowMode::Windowed;
            return mode == InitialWindowMode::Fullscreen;
        }
        false
    }

    /// Enter, F, Esc and the fullscreen button all use this path. The native
    /// green button is observed by observe_presentation without a prior request.
    pub(super) fn request_fullscreen(&mut self, now: Instant) -> WindowAction {
        let until = now + Duration::from_secs(2);
        match self.mode {
            WindowMode::Fullscreen {
                ref mut exit_requested,
                ..
            } => {
                if exit_requested.is_some_and(|deadline| deadline > now) {
                    return WindowAction::None;
                }
                *exit_requested = Some(until);
            }
            WindowMode::EnteringFullscreen { until, .. } if until > now => {
                return WindowAction::None;
            }
            _ => {
                let maximized = matches!(
                    self.mode,
                    WindowMode::Maximized | WindowMode::RestoringMaximized { .. }
                );
                self.mode = WindowMode::EnteringFullscreen { maximized, until };
                self.fit.last_aspect_lock = None;
            }
        }
        self.cancel_auto_resize();
        WindowAction::ToggleFullscreen
    }

    pub(super) fn request_maximize(&mut self, now: Instant) -> WindowAction {
        if self.is_fullscreen() {
            return self.request_fullscreen(now);
        }
        self.cancel_auto_resize();
        self.fit.last_aspect_lock = None;
        WindowAction::ToggleMaximize
    }

    /// The OS owns actual presentation. Only this transition chooses what to
    /// restore. In particular, requesting an exit never consumes a queued preset.
    pub(super) fn observe_presentation(
        &mut self,
        actual: NativeWindowMode,
        now: Instant,
    ) -> WindowAction {
        use NativeWindowMode as Native;
        use WindowMode as Mode;

        let next = match actual {
            Native::Maximized => Mode::Maximized,
            Native::Tiled => Mode::Tiled,
            Native::Windowed => Mode::Windowed,
            Native::Fullscreen => {
                if !self.is_fullscreen() {
                    let maximized = matches!(
                        self.mode,
                        Mode::Maximized
                            | Mode::RestoringMaximized { .. }
                            | Mode::EnteringFullscreen {
                                maximized: true,
                                ..
                            }
                    );
                    self.cancel_auto_resize();
                    self.mode = Mode::Fullscreen {
                        maximized,
                        exit_requested: None,
                    };
                }
                return WindowAction::None;
            }
        };
        match self.mode {
            Mode::Starting(_) if actual == Native::Windowed => return WindowAction::None,
            Mode::EnteringFullscreen { until, .. } if now < until => return WindowAction::None,
            Mode::RestoringMaximized { until } if actual == Native::Windowed && now < until => {
                return WindowAction::None;
            }
            Mode::Resizing if actual == Native::Windowed => return WindowAction::None,
            Mode::Fullscreen { maximized, .. } => {
                self.desktop_settles_at = Some(now + Duration::from_millis(800));
                self.mode = next;
                if self.requested.is_none() && maximized && actual != Native::Maximized {
                    self.mode = Mode::RestoringMaximized {
                        until: now + Duration::from_secs(2),
                    };
                    return WindowAction::ToggleMaximize;
                }
            }
            _ => {}
        }
        if matches!(next, Mode::Maximized | Mode::Tiled) && self.mode != next {
            self.cancel_auto_resize();
        }
        self.mode = next;
        WindowAction::None
    }

    /// A frame switch is reversible until a new size is explicitly chosen.
    pub(in crate::ui) fn change_frame(&mut self, frameless: bool, video: bool) {
        let previous = self.before_frameless.take();
        if !video || self.mode != WindowMode::Windowed {
            return;
        }
        if frameless {
            self.before_frameless = self
                .fit
                .pending_bounds_target
                .map(CustomWindowBounds::from_rect)
                .or(self.normal);
        } else if let Some(bounds) = previous
            && self.requested.is_none()
        {
            self.cancel_auto_resize();
            self.requested = Some(bounds);
        }
    }

    pub(in crate::ui) fn request_size(&mut self, size: (f32, f32)) {
        if size.0.is_finite()
            && size.1.is_finite()
            && size.0 >= MIN_WINDOW_SIZE.0
            && size.1 >= MIN_WINDOW_SIZE.1
        {
            self.cancel_auto_resize();
            self.before_frameless = None;
            self.requested = Some(CustomWindowBounds { origin: None, size });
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

    pub(super) fn take_ready_video_snap(
        &mut self,
        generation: Option<u64>,
        input: WindowFitInput,
    ) -> bool {
        let Some(pending) = self.fit.snap_generation.take() else {
            return false;
        };
        if generation != Some(pending)
            || input.resizing_sidebar
            || self.mode != WindowMode::Windowed
        {
            return false;
        }
        if input.active_video.is_none() || !input.actual_bounds.has_positive_geometry() {
            self.fit.snap_generation = Some(pending);
            return false;
        }
        true
    }

    /// A frameless layout change can request a single fit using the insets of the
    /// proposed window. Only continuous fit owns the native aspect lock.
    pub(super) fn plan_window_fit(
        &mut self,
        input: WindowFitInput,
        raw_display: impl FnOnce() -> platform::DisplayWorkBounds,
        snap_insets: Option<&dyn Fn(f32, f32) -> (f32, f32)>,
        now: Instant,
    ) -> WindowFitPlan {
        if self.is_resizing() {
            return WindowFitPlan::noop();
        }
        let windowed = self.mode == WindowMode::Windowed;
        let (chrome_w, chrome_h) = input.chrome_insets;
        let desired_lock = if input.enabled && windowed {
            input.active_video.map(|video| platform::WindowAspectLock {
                aspect: video.size.0 / video.size.1,
                chrome_w,
                chrome_h,
            })
        } else {
            None
        };

        if matches!(
            self.mode,
            WindowMode::Windowed | WindowMode::Maximized | WindowMode::Tiled
        ) && let Some(request) = self.requested.take()
        {
            self.fit.snap_generation = None;
            let display = self.effective_windowed_display(raw_display(), false, now);
            return self.plan_requested_size(request, input, display, desired_lock);
        }
        if !windowed {
            return WindowFitPlan {
                aspect_lock: self.take_aspect_lock_update(None),
                schedule_bounds: None,
            };
        }
        let snap = snap_insets.is_some();
        if (!input.enabled && !snap) || input.active_video.is_none() {
            self.fit.last_enabled = input.enabled;
            if self.fit.snap_generation.is_none() {
                self.fit.applied_chrome_h = chrome_h;
            }
            if input.active_video.is_none() {
                self.fit.fitted_video = None;
            }
            return WindowFitPlan {
                aspect_lock: self.take_aspect_lock_update(desired_lock),
                schedule_bounds: None,
            };
        }

        // A divider drag changes the layout, never the host window.
        if input.resizing_sidebar {
            return WindowFitPlan::noop();
        }

        let Some(ActiveVideoFit {
            size: (vw, vh),
            key: video_key,
        }) = input.active_video
        else {
            return WindowFitPlan::noop();
        };
        if !input.actual_bounds.has_positive_geometry() {
            return WindowFitPlan::noop();
        }

        let turned_on = !self.fit.last_enabled;
        let video_changed = self.fit.fitted_video != Some(video_key);
        let chrome_h_changed = (chrome_h - self.fit.applied_chrome_h).abs() > 0.5;

        let effective_current = self
            .fit
            .pending_bounds_target
            .unwrap_or(input.actual_bounds);
        let below_min = !effective_current.is_valid();
        let cur_video = (
            (effective_current.w - chrome_w).max(1.0),
            (effective_current.h - chrome_h).max(1.0),
        );
        let fit_trigger = snap || video_changed || turned_on || chrome_h_changed || below_min;
        let source_video = if snap && self.before_frameless.is_some() {
            (
                cur_video.0,
                (effective_current.h - self.fit.applied_chrome_h).max(1.),
            )
        } else {
            cur_video
        };
        if input.enabled
            && fit_trigger
            && !below_min
            && (turned_on || self.fit.user_desired_video_size.is_none())
        {
            self.fit.user_desired_video_size = Some(source_video);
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
        let needs_fit_resize = fit_trigger && (below_min || !already_fits);
        let target = if needs_fit_resize {
            let display = self.effective_windowed_display(raw_display(), false, now);
            let work = display.usable_work_rect();
            let desired_video = if below_min {
                None
            } else if snap && !input.enabled {
                Some(source_video)
            } else {
                self.fit.user_desired_video_size.or(Some(cur_video))
            };
            let fit = |insets| {
                WindowRect::from_fit(compute_fitted_window_rect(
                    (vw, vh),
                    desired_video,
                    insets,
                    work,
                    MIN_WINDOW_SIZE,
                    WindowFitAnchor::KeepCenter(effective_current.to_fit()),
                ))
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
            self.fit.resize_end_task = None;
        }
        self.fit.last_enabled = input.enabled;
        self.fit.applied_chrome_h = chrome_h;

        match resolve_window_bounds_apply(
            input.actual_bounds,
            target,
            self.fit.pending_bounds_target.is_some(),
        ) {
            WindowBoundsApplyAction::Schedule(target) => {
                self.fit.resize_end_task = None;
                // Clear aspect lock before resizing so AppKit never distorts `setFrame:` (e.g.
                // narrowing 480×846 to 476×846 on 9:16); `schedule_set_window_bounds` re-syncs the
                // lock immediately after `setFrame:` completes.
                let aspect_lock = if self.fit.last_aspect_lock.is_some() {
                    self.fit.last_aspect_lock = None;
                    Some(None)
                } else {
                    None
                };
                WindowFitPlan {
                    aspect_lock,
                    schedule_bounds: Some(target),
                }
            }
            WindowBoundsApplyAction::CancelPending => {
                self.cancel_pending_bounds_apply();
                let aspect_lock = self.take_aspect_lock_update(desired_lock);
                WindowFitPlan {
                    aspect_lock,
                    schedule_bounds: None,
                }
            }
            WindowBoundsApplyAction::Keep => {
                let aspect_lock = if self.fit.pending_bounds_target.is_none() {
                    self.take_aspect_lock_update(desired_lock)
                } else {
                    None
                };
                WindowFitPlan {
                    aspect_lock,
                    schedule_bounds: None,
                }
            }
        }
    }

    pub(super) fn cancel_pending_bounds_apply(&mut self) {
        self.fit.bounds_apply_seq = self.fit.bounds_apply_seq.wrapping_add(1);
        self.fit.pending_bounds_target = None;
        self.fit.bounds_apply_task = None;
    }

    /// Marks the start of a programmatic window-bounds resize.
    pub(super) fn begin_bounds_apply(&mut self, is_macos: bool) -> bool {
        self.fit.resize_end_task = None;
        if is_macos && self.fit.last_aspect_lock.is_some() {
            self.fit.last_aspect_lock = None;
            true
        } else {
            false
        }
    }

    pub(super) fn register_bounds_apply_target(&mut self, target: WindowRect) -> u64 {
        let seq = self.fit.bounds_apply_seq.wrapping_add(1);
        self.fit.bounds_apply_seq = seq;
        self.fit.pending_bounds_target = Some(target);
        seq
    }

    pub(super) fn set_bounds_apply_task(&mut self, task: gpui::Task<()>) {
        self.fit.bounds_apply_task = Some(task);
    }

    pub(super) fn claim_bounds_apply(&self, seq: u64) -> bool {
        self.fit.bounds_apply_seq == seq && self.fit.pending_bounds_target.is_some()
    }

    pub(super) fn finish_bounds_apply_task(&mut self, seq: u64) {
        if self.fit.bounds_apply_seq == seq {
            self.fit.pending_bounds_target = None;
            self.fit.bounds_apply_task = None;
        }
    }

    fn plan_requested_size(
        &mut self,
        request: CustomWindowBounds,
        input: WindowFitInput,
        display: platform::DisplayWorkBounds,
        desired_lock: Option<platform::WindowAspectLock>,
    ) -> WindowFitPlan {
        let work = display.usable_work_rect();
        let (cw, ch) = input.chrome_insets;
        let w = request.size.0.clamp(MIN_WINDOW_SIZE.0, work.w);
        let h = request.size.1.clamp(MIN_WINDOW_SIZE.1, work.h);
        let current = input.actual_bounds;
        let (x, y) = request.origin.unwrap_or_else(|| {
            if self.mode != WindowMode::Windowed || !current.has_positive_geometry() {
                (work.x + (work.w - w) * 0.5, work.y + (work.h - h) * 0.5)
            } else {
                (
                    current.x + (current.w - w) * 0.5,
                    current.y + (current.h - h) * 0.5,
                )
            }
        });
        let base_rect = WindowRect {
            x: x.clamp(work.x, (work.x + work.w - w).max(work.x)),
            y: y.clamp(work.y, (work.y + work.h - h).max(work.y)),
            w,
            h,
        };
        let desired_video = (
            (request.size.0 - cw).max(1.0),
            (request.size.1 - ch).max(1.0),
        );
        let target = if input.enabled
            && let Some(video) = input.active_video
        {
            WindowRect::from_fit(compute_fitted_window_rect(
                video.size,
                Some(desired_video),
                (cw, ch),
                work,
                MIN_WINDOW_SIZE,
                WindowFitAnchor::KeepCenter(base_rect.to_fit()),
            ))
        } else {
            base_rect
        };

        // Preserve the requested area even if this monitor had to clamp it.
        self.fit.user_desired_video_size = Some(desired_video);
        self.fit.fitted_video = input.active_video.map(|v| v.key);
        self.fit.applied_chrome_h = ch;
        self.fit.last_enabled = input.enabled;
        let resize = self.mode != WindowMode::Windowed || !current.approx_eq_within(target, 1.);
        WindowFitPlan {
            aspect_lock: self.take_aspect_lock_update(if resize { None } else { desired_lock }),
            schedule_bounds: resize.then_some(target),
        }
    }

    /// Enter only selects a size on the desktop. In a native presentation it
    /// backs out one level, without changing the user's saved frame.
    pub(super) fn plan_window_cycle(
        &mut self,
        input: WindowFitInput,
        display: platform::DisplayWorkBounds,
        now: Instant,
    ) -> WindowAction {
        if self.is_fullscreen() {
            return self.request_fullscreen(now);
        }
        if self.mode == WindowMode::Maximized {
            return self.request_maximize(now);
        }
        if !matches!(self.mode, WindowMode::Windowed | WindowMode::Tiled) {
            return WindowAction::None;
        }
        let display = self.effective_windowed_display(display, false, now);
        let current = self
            .fit
            .pending_bounds_target
            .unwrap_or(input.actual_bounds);
        let video = input.active_video.map(|v| v.size);
        let chrome = input.chrome_insets;
        let default = default_centered_rect(display, input.enabled, video, chrome);
        let custom = if current.same_size(default) {
            let fit = video.filter(|_| input.enabled).map(|size| (size, chrome));
            resolve_custom_rect_for_fit(self.custom, display, default, fit, self.custom_viewport)
        } else {
            None
        };
        let target = custom.unwrap_or(default);
        self.cancel_auto_resize();
        self.before_frameless = None;
        self.requested = None;
        let (w, h) = custom
            .and(self.custom)
            .map_or((target.w, target.h), |c| c.size);
        self.fit.user_desired_video_size = custom
            .and(self.custom_viewport)
            .or(Some(((w - chrome.0).max(1.), (h - chrome.1).max(1.))));
        self.fit.applied_chrome_h = chrome.1;
        self.fit.last_enabled = input.enabled;
        self.fit.fitted_video = input.active_video.map(|v| v.key);
        if target.approx_eq_within(input.actual_bounds, 1.) {
            WindowAction::None
        } else {
            WindowAction::SetBounds(target)
        }
    }

    pub(in crate::ui) fn begin_manual_resize(&mut self) {
        if matches!(self.mode, WindowMode::Windowed | WindowMode::Tiled) {
            self.cancel_auto_resize();
            self.requested = None;
            self.mode = WindowMode::Resizing;
        }
    }

    /// Only a manual resize commits a new custom size. A focus
    /// change, an animation, moving the window or applying our own target is
    /// just an observation. Return true while the release still needs polling.
    pub(super) fn record_window_snapshot(
        &mut self,
        input: WindowFitInput,
        restore_bounds: WindowRect,
        live_resize: bool,
        raw_display: impl FnOnce() -> platform::DisplayWorkBounds,
        now: Instant,
    ) -> bool {
        if live_resize {
            self.begin_manual_resize();
            return self.is_resizing();
        }
        if !matches!(self.mode, WindowMode::Windowed | WindowMode::Resizing) {
            if self.normal.is_none() && self.is_fullscreen() && restore_bounds.is_valid() {
                self.normal = Some(CustomWindowBounds::from_rect(restore_bounds));
            }
            return false;
        }
        let manual = self.is_resizing();
        self.fit.resize_end_task = None;
        self.mode = WindowMode::Windowed;
        let rect = input.actual_bounds;
        if !rect.is_valid() {
            return false;
        }
        if let Some(target) = self.fit.pending_bounds_target
            && !rect.approx_eq_within(target, 1.)
        {
            return false;
        }
        let display = self.effective_windowed_display(raw_display(), false, now);
        let observed = CustomWindowBounds::from_rect(rect);
        let previous = self.normal.replace(observed);
        if !manual {
            if self.fit.pending_bounds_target.is_none()
                && let Some(prev) = previous
                && prev.size == observed.size
                && prev.origin != observed.origin
            {
                if let Some(custom) = &mut self.custom
                    && custom.size == observed.size
                {
                    custom.origin = observed.origin;
                }
                if let Some(original) = &mut self.before_frameless
                    && let Some((x, y)) = original.origin
                    && let Some((px, py)) = prev.origin
                {
                    original.origin = Some((x + rect.x - px, y + rect.y - py));
                }
            }
            return false;
        }
        self.before_frameless = None;
        // Reevaluate once after release. For a native aspect-locked resize the
        // viewport already fits and no second OS call will be made.
        self.fit.fitted_video = None;
        self.fit.last_enabled = input.enabled;
        self.fit.applied_chrome_h = input.chrome_insets.1;
        let (cw, ch) = input.chrome_insets;
        let viewport = ((rect.w - cw).max(1.), (rect.h - ch).max(1.));
        self.fit.user_desired_video_size = Some(viewport);
        let default = default_centered_rect(
            display,
            input.enabled,
            input.active_video.map(|v| v.size),
            input.chrome_insets,
        );
        if !rect.same_size(default) {
            self.custom = Some(observed);
            self.custom_viewport = input.active_video.map(|_| viewport);
        }
        false
    }

    pub(in crate::ui) fn shutdown_snapshot(&self) -> WindowStateSnapshot {
        use WindowMode as Mode;
        let (fullscreen, maximized) = match self.mode {
            Mode::Starting(mode) => (
                mode == InitialWindowMode::Fullscreen,
                mode == InitialWindowMode::Maximized,
            ),
            Mode::Fullscreen { .. } => (true, false),
            Mode::Maximized | Mode::RestoringMaximized { .. } => (false, true),
            Mode::EnteringFullscreen { maximized, .. } => (false, maximized),
            Mode::Windowed | Mode::Tiled | Mode::Resizing => (false, false),
        };
        WindowStateSnapshot {
            normal_origin: self.normal.and_then(|b| b.origin),
            normal_size: self.normal.map(|b| b.size),
            maximized,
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
    use iris_core::settings::DEFAULT_WINDOW_SIZE;

    use super::{
        ActiveVideoFit, CustomWindowBounds, NativeWindowMode as Native, WindowAction,
        WindowBoundsApplyAction, WindowFitInput, WindowFitPlan, WindowGeometryState, WindowRect,
        centered_rect_in_display, resolve_custom_rect, resolve_custom_rect_for_fit,
        resolve_window_bounds_apply, resolve_windowed_display_bounds,
    };
    use crate::platform::DisplayWorkBounds;

    fn macos_desktop_display() -> DisplayWorkBounds {
        DisplayWorkBounds {
            x: 0.,
            y: 0.,
            w: 1470.,
            h: 956.,
            top_inset: 34.,
            left_inset: 0.,
            right_inset: 0.,
            bottom_inset: 76.,
        }
    }

    fn macos_fullscreen_space_display() -> DisplayWorkBounds {
        DisplayWorkBounds {
            x: 0.,
            y: 0.,
            w: 1470.,
            h: 956.,
            top_inset: 33.,
            left_inset: 0.,
            right_inset: 0.,
            bottom_inset: 0.,
        }
    }

    fn initial_normal() -> InitialWindowState {
        InitialWindowState {
            origin: None,
            size: DEFAULT_WINDOW_SIZE,
            mode: InitialWindowMode::Windowed,
        }
    }

    #[test]
    fn custom_size_ignores_position_and_recovers_disconnected_displays() {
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
                y: 152.5,
                w: 1280.,
                h: 800.
            }
        );

        let near_def = CustomWindowBounds {
            origin: Some((100., 143.)),
            size: (1285., 796.),
        };
        assert_eq!(resolve_custom_rect(Some(near_def), display, def), None);

        // Disconnected monitor custom origin re-centers custom size onto active display cleanly;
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
                y: 202.5,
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
    fn window_fit_cycle_uses_desktop_work_area_refits_last_custom_and_recovers_narrow_windows() {
        let desktop = macos_desktop_display();
        let fullscreen_space = macos_fullscreen_space_display();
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
                None,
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
            None,
        )
        .expect("distinct custom rect should remain selectable");
        assert!(fitted_custom_4_3.is_valid());
        assert!(((fitted_custom_4_3.w / fitted_custom_4_3.h) - (4.0 / 3.0)).abs() < 0.02);

        // A window narrower than 480 still has positive geometry and recovers on the next video.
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

        // Portrait LastCustom height-clamping must NOT shrink subsequent landscape videos.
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
    fn bounds_requests_only_cancel_when_superseded() {
        let actual = WindowRect {
            x: 100.,
            y: 120.,
            w: 852.,
            h: 480.,
        };
        let target = WindowRect {
            w: 960.,
            h: 540.,
            ..actual
        };
        assert_eq!(
            resolve_window_bounds_apply(actual, Some(target), false),
            WindowBoundsApplyAction::Schedule(target)
        );
        assert_eq!(
            resolve_window_bounds_apply(actual, Some(actual), true),
            WindowBoundsApplyAction::CancelPending
        );
        assert_eq!(
            resolve_window_bounds_apply(actual, Some(actual), false),
            WindowBoundsApplyAction::Keep
        );
        assert_eq!(
            resolve_window_bounds_apply(actual, None, true),
            WindowBoundsApplyAction::Keep
        );
    }

    #[test]
    fn closing_frameless_sidebar_supersedes_entry_fit_and_repeated_toggles_do_not_drift() {
        let now = Instant::now();
        let mut geom = WindowGeometryState::new(2.0, initial_normal(), false);
        let mut input = WindowFitInput {
            enabled: false,
            resizing_sidebar: false,
            chrome_insets: (295., 36.),
            active_video: Some(ActiveVideoFit {
                size: (1920., 1080.),
                key: (1, 1920, 1080),
            }),
            actual_bounds: WindowRect {
                x: 100.,
                y: 120.,
                w: 1080.,
                h: 480.,
            },
        };
        // Enter frameless while the sidebar is docked, then close it before
        // the OS has applied the first resize. Only the newer target may run.
        let opened =
            geom.plan_window_fit(input, macos_desktop_display, Some(&|_, _| (295., 36.)), now);
        let opening = geom.register_bounds_apply_target(opened.schedule_bounds.unwrap());
        input.chrome_insets = (0., 0.);
        let closed =
            geom.plan_window_fit(input, macos_desktop_display, Some(&|_, _| (0., 0.)), now);
        let target = closed.schedule_bounds.unwrap();
        assert!((target.w - target.h * 16. / 9.).abs() <= 1.);
        let closing = geom.register_bounds_apply_target(target);
        assert!(!geom.claim_bounds_apply(opening));
        assert!(geom.claim_bounds_apply(closing));
        geom.finish_bounds_apply_task(closing);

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

        // Only an unconfirmed startup fullscreen needs deferred pin restoration.
        assert!(geom.finish_startup_grace());
        assert!(!geom.finish_startup_grace());

        // A requested zoom that never arrived must not be saved as maximized.
        let initial_max = InitialWindowState {
            origin: Some((50., 60.)),
            size: (1000., 640.),
            mode: InitialWindowMode::Maximized,
        };
        let mut geom_max = WindowGeometryState::new(1.0, initial_max, true);
        assert!(!geom_max.finish_startup_grace());
        let snap_max = geom_max.shutdown_snapshot();
        assert!(!snap_max.maximized);
        assert!(!snap_max.fullscreen);
        assert_eq!(snap_max.normal_size, Some((1000., 640.)));
    }

    #[test]
    fn requested_sizes_clamp_to_work_area_and_sync_fit_once() {
        let now = Instant::now();
        let display = DisplayWorkBounds {
            left_inset: 48.,
            ..macos_desktop_display()
        };
        let work = display.usable_work_rect();
        let mut geom = WindowGeometryState::new(2., initial_normal(), false);
        let mut input = video_input(WindowRect {
            x: 0.,
            y: 780.,
            w: 500.,
            h: 320.,
        });
        geom.request_size((640., 360.));
        let target = geom
            .plan_window_fit(input, || display, None, now)
            .schedule_bounds
            .unwrap();
        assert!(target.x >= work.x && target.y >= work.y);
        assert!(target.x + target.w <= work.x + work.w && target.y + target.h <= work.y + work.h);
        input.enabled = true;
        geom.request_size((640., 360.));
        input.actual_bounds = geom
            .plan_window_fit(input, || display, None, now)
            .schedule_bounds
            .unwrap();
        assert_eq!((input.actual_bounds.w, input.actual_bounds.h), (640., 360.));
        assert_eq!(
            geom.plan_window_fit(input, || display, None, now)
                .schedule_bounds,
            None
        );
        geom.request_size((200., 200.));
        assert_eq!(
            geom.plan_window_fit(input, || display, None, now),
            WindowFitPlan::noop()
        );
    }

    fn video_input(actual_bounds: WindowRect) -> WindowFitInput {
        WindowFitInput {
            enabled: false,
            resizing_sidebar: false,
            active_video: Some(ActiveVideoFit {
                size: (1920., 1080.),
                key: (1, 1920, 1080),
            }),
            chrome_insets: (0., 0.),
            actual_bounds,
        }
    }

    const MANUAL: WindowRect = WindowRect {
        x: 140.,
        y: 120.,
        w: 1000.,
        h: 640.,
    };

    fn drag(geom: &mut WindowGeometryState, input: WindowFitInput, now: Instant) {
        let bounds = input.actual_bounds;
        assert!(geom.record_window_snapshot(input, bounds, true, macos_desktop_display, now));
        assert_eq!(
            geom.plan_window_fit(input, macos_desktop_display, None, now),
            WindowFitPlan::noop()
        );
        assert!(!geom.record_window_snapshot(input, bounds, false, macos_desktop_display, now));
    }

    #[test]
    fn enter_uses_size_only_and_never_enters_fullscreen() {
        let mut geom = WindowGeometryState::new(2., initial_normal(), false);
        let now = Instant::now();
        let display = macos_desktop_display();
        let default = centered_rect_in_display(DEFAULT_WINDOW_SIZE, display);
        let moved = WindowRect {
            x: default.x + 30.,
            ..default
        };
        assert_eq!(
            geom.plan_window_cycle(video_input(default), display, now),
            WindowAction::None
        );
        assert_eq!(
            geom.plan_window_cycle(video_input(moved), display, now),
            WindowAction::SetBounds(default)
        );
        drag(&mut geom, video_input(MANUAL), now);
        assert_eq!(
            geom.plan_window_cycle(video_input(MANUAL), display, now),
            WindowAction::SetBounds(default)
        );
        for frame in [default, moved] {
            geom.record_window_snapshot(
                video_input(frame),
                frame,
                false,
                macos_desktop_display,
                now,
            );
        }
        assert_eq!(
            geom.plan_window_cycle(video_input(moved), display, now),
            WindowAction::SetBounds(MANUAL)
        );
        geom.observe_presentation(Native::Maximized, now);
        assert_eq!(
            geom.plan_window_cycle(video_input(default), display, now),
            WindowAction::ToggleMaximize
        );
        assert!(geom.shutdown_snapshot().maximized);
        assert_eq!(
            geom.shutdown_snapshot().normal_size,
            Some(DEFAULT_WINDOW_SIZE)
        );
    }

    #[test]
    fn fullscreen_exit_restores_one_level_or_applies_latest_preset_once() {
        let now = Instant::now();
        let display = macos_desktop_display();
        let fs = video_input(MANUAL);
        for maximized in [false, true] {
            for preset in [false, true] {
                // Native green button, F / Esc, Enter.
                for path in 0..3 {
                    let mut g = WindowGeometryState::new(2., initial_normal(), false);
                    drag(&mut g, video_input(MANUAL), now);
                    if maximized {
                        g.observe_presentation(Native::Maximized, now);
                    }
                    if path != 0 {
                        assert_eq!(g.request_fullscreen(now), WindowAction::ToggleFullscreen);
                        // Win32 temporarily restores the ordinary window during entry.
                        g.observe_presentation(Native::Windowed, now);
                    }
                    g.observe_presentation(Native::Fullscreen, now);
                    assert!(g.shutdown_snapshot().fullscreen);
                    if preset {
                        g.request_size((800., 450.));
                        g.request_size((640., 360.));
                        assert_eq!(
                            g.plan_window_fit(fs, macos_fullscreen_space_display, None, now)
                                .schedule_bounds,
                            None
                        );
                    }
                    match path {
                        0 => {}
                        1 => assert_eq!(g.request_fullscreen(now), WindowAction::ToggleFullscreen),
                        _ => assert_eq!(
                            g.plan_window_cycle(fs, display, now),
                            WindowAction::ToggleFullscreen
                        ),
                    }
                    if path != 0 {
                        assert_eq!(g.plan_window_cycle(fs, display, now), WindowAction::None);
                    }
                    let exit = g.observe_presentation(Native::Windowed, now);
                    let restore_max = maximized && !preset;
                    assert_eq!(
                        exit,
                        if restore_max {
                            WindowAction::ToggleMaximize
                        } else {
                            WindowAction::None
                        }
                    );
                    assert_eq!(
                        g.shutdown_snapshot().normal_size,
                        Some((MANUAL.w, MANUAL.h))
                    );
                    let mut desktop = video_input(MANUAL);
                    let plan = g.plan_window_fit(desktop, macos_desktop_display, None, now);
                    assert_eq!(
                        plan.schedule_bounds.map(|r| (r.w, r.h)),
                        preset.then_some((640., 360.))
                    );
                    desktop.actual_bounds = plan.schedule_bounds.unwrap_or(MANUAL);
                    assert_eq!(
                        g.plan_window_fit(desktop, macos_desktop_display, None, now)
                            .schedule_bounds,
                        None
                    );
                    if restore_max {
                        assert_eq!(
                            g.observe_presentation(Native::Maximized, now),
                            WindowAction::None
                        );
                        assert!(g.shutdown_snapshot().maximized);
                    }
                }
            }
        }
    }

    #[test]
    fn frame_round_trips_preserve_image_area_and_manual_size() {
        let now = Instant::now();
        for enabled in [true, false] {
            let mut g = WindowGeometryState::new(2., initial_normal(), false);
            let start = if enabled {
                WindowRect {
                    w: 960.,
                    h: 576.,
                    ..MANUAL
                }
            } else {
                MANUAL
            };
            let mut input = video_input(start);
            input.enabled = enabled;
            input.chrome_insets = (0., 36.);
            drag(&mut g, input, now);
            g.plan_window_fit(input, macos_desktop_display, None, now);
            for _ in 0..10 {
                g.change_frame(true, true);
                input.chrome_insets = (0., 0.);
                g.request_video_snap(Some(1));
                assert!(g.take_ready_video_snap(Some(1), input));
                let snap = g
                    .plan_window_fit(input, macos_desktop_display, Some(&|_, _| (0., 0.)), now)
                    .schedule_bounds
                    .unwrap();
                if enabled {
                    assert_eq!((snap.w, snap.h), (960., 540.));
                }
                let seq = g.register_bounds_apply_target(snap);
                assert!(g.claim_bounds_apply(seq));
                input.actual_bounds = snap;
                g.record_window_snapshot(input, snap, false, macos_desktop_display, now);
                g.finish_bounds_apply_task(seq);
                // A focus callback after the apply must not promote this fit to custom.
                g.record_window_snapshot(
                    input,
                    snap,
                    false,
                    macos_desktop_display,
                    now + Duration::from_secs(1),
                );
                assert_eq!(g.custom, Some(CustomWindowBounds::from_rect(start)));
                g.change_frame(false, true);
                input.chrome_insets = (0., 36.);
                input.actual_bounds = g
                    .plan_window_fit(input, macos_desktop_display, None, now)
                    .schedule_bounds
                    .unwrap();
                assert_eq!(input.actual_bounds, start);
                g.record_window_snapshot(input, start, false, macos_desktop_display, now);
            }
        }
    }

    #[test]
    fn dragging_immediately_supersedes_an_auto_fit_and_frame_restore() {
        let now = Instant::now();
        let mut g = WindowGeometryState::new(2., initial_normal(), false);
        drag(&mut g, video_input(MANUAL), now);
        g.change_frame(true, true);
        g.request_video_snap(Some(1));
        g.begin_bounds_apply(true);
        let seq = g.register_bounds_apply_target(MANUAL);
        let mut input = video_input(WindowRect {
            w: 720.,
            h: 405.,
            ..MANUAL
        });
        input.enabled = true;
        drag(&mut g, input, now + Duration::from_millis(30));
        assert!(!g.claim_bounds_apply(seq));
        assert_eq!(g.custom.unwrap().size, (720., 405.));
        assert!(!g.take_ready_video_snap(Some(1), input));
        g.change_frame(false, true);
        input.chrome_insets = (0., 36.);
        let fit = g
            .plan_window_fit(input, macos_desktop_display, None, now)
            .schedule_bounds
            .unwrap();
        assert_eq!((fit.w, fit.h), (720., 441.));
        input.actual_bounds = fit;
        let WindowAction::SetBounds(default) =
            g.plan_window_cycle(input, macos_desktop_display(), now)
        else {
            panic!("expected default desktop size");
        };
        input.actual_bounds = default;
        assert_eq!(
            g.plan_window_cycle(input, macos_desktop_display(), now),
            WindowAction::SetBounds(fit)
        );
    }

    #[test]
    fn rapid_enter_cancels_the_pending_default_and_restores_the_drag_lock() {
        let now = Instant::now();
        let mut g = WindowGeometryState::new(2., initial_normal(), false);
        let mut input = video_input(WindowRect {
            w: 720.,
            h: 405.,
            ..MANUAL
        });
        input.enabled = true;
        drag(&mut g, input, now);
        g.plan_window_fit(input, macos_desktop_display, None, now);
        let WindowAction::SetBounds(default) =
            g.plan_window_cycle(input, macos_desktop_display(), now)
        else {
            panic!("expected default desktop size");
        };
        assert!(g.begin_bounds_apply(true));
        let seq = g.register_bounds_apply_target(default);
        assert_eq!(
            g.plan_window_cycle(input, macos_desktop_display(), now),
            WindowAction::None
        );
        assert!(!g.claim_bounds_apply(seq));
        let resumed = g.plan_window_fit(input, macos_desktop_display, None, now);
        assert_eq!(resumed.schedule_bounds, None);
        assert!(matches!(resumed.aspect_lock, Some(Some(_))));
    }

    #[test]
    fn system_layouts_and_async_callbacks_preserve_each_windows_own_size() {
        let now = Instant::now();
        let mut a = WindowGeometryState::new(2., initial_normal(), false);
        let mut b = WindowGeometryState::new(1., initial_normal(), false);
        let other = WindowRect {
            w: 800.,
            h: 450.,
            ..MANUAL
        };
        drag(&mut a, video_input(MANUAL), now);
        drag(&mut b, video_input(other), now);
        let tile = WindowRect {
            x: 0.,
            y: 34.,
            w: 735.,
            h: 846.,
        };
        assert!(a.may_be_tiled(tile));
        assert!(!a.may_be_tiled(WindowRect { x: 0., ..MANUAL }));
        for mode in [Native::Tiled, Native::Maximized, Native::Fullscreen] {
            a.observe_presentation(mode, now);
            a.record_window_snapshot(video_input(tile), tile, false, macos_desktop_display, now);
            assert_eq!(a.preset_size(Some(tile)), Some((1000., 640.)));
            assert_eq!(a.shutdown_snapshot().normal_size, Some((1000., 640.)));
            assert_eq!(b.preset_size(None), Some((800., 450.)));
        }
        // The OS already restored the zoomed window. No second toggle.
        assert_eq!(
            a.observe_presentation(Native::Maximized, now),
            WindowAction::None
        );
        a.observe_presentation(Native::Windowed, now);
        let stale = a.register_bounds_apply_target(tile);
        let latest = a.register_bounds_apply_target(other);
        a.finish_bounds_apply_task(stale);
        assert!(!a.claim_bounds_apply(stale));
        assert!(a.claim_bounds_apply(latest));
        assert_eq!(a.preset_size(Some(MANUAL)), Some((800., 450.)));
        a.record_window_snapshot(video_input(tile), tile, false, macos_desktop_display, now);
        assert_eq!(a.shutdown_snapshot().normal_size, Some((1000., 640.)));
        assert_eq!(a.custom, Some(CustomWindowBounds::from_rect(MANUAL)));
        assert_eq!(b.custom, Some(CustomWindowBounds::from_rect(other)));
    }

    #[test]
    fn plan_window_fit_skips_display_query_on_steady_state_frames() {
        let now = Instant::now();
        let display = macos_desktop_display();
        let mut geom = WindowGeometryState::new(2.0, initial_normal(), false);
        let input = WindowFitInput {
            enabled: true,
            resizing_sidebar: false,
            active_video: Some(ActiveVideoFit {
                size: (1920., 1080.),
                key: (1, 1920, 1080),
            }),
            // Use a non-16:9 starting viewport (960x640 = 3:2) so calm Fit-to-Video genuinely
            // emits an initial fit target before reaching steady state.
            actual_bounds: WindowRect {
                x: 100.,
                y: 100.,
                w: 960.,
                h: 700.,
            },
            chrome_insets: (0., 60.),
        };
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
        let settled_bounds = first.schedule_bounds.expect("initial fit target");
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
        let current_16_9 = WindowRect {
            x: 120.,
            y: 120.,
            w: 960.,
            h: 540.,
        };
        let p_turn_on = geom.plan_window_fit(
            WindowFitInput {
                enabled: true,
                resizing_sidebar: false,
                chrome_insets: (0., 0.),
                active_video: Some(ActiveVideoFit {
                    size: (3840., 2160.),
                    key: (1, 3840, 2160),
                }),
                actual_bounds: current_16_9,
            },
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
                WindowFitInput {
                    enabled: true,
                    resizing_sidebar: false,
                    chrome_insets: (0., 0.),
                    active_video: Some(ActiveVideoFit {
                        size: (vw, vh),
                        key: (2 + idx as u64, vw as u32, vh as u32),
                    }),
                    actual_bounds: current_16_9,
                },
                || desktop,
                None,
                t0 + Duration::from_millis(20 * (idx as u64 + 1)),
            );
            assert_eq!(plan.schedule_bounds, None);
        }

        // 3. True aspect change (16:9 -> 4:3) fits smoothly around the preserved 960x540 area
        //    (not raw 1:1 1440x1080 pixels), and switching back to 16:9 restores ~960x540.
        let p_4_3 = geom.plan_window_fit(
            WindowFitInput {
                enabled: true,
                resizing_sidebar: false,
                chrome_insets: (0., 0.),
                active_video: Some(ActiveVideoFit {
                    size: (1440., 1080.),
                    key: (10, 1440, 1080),
                }),
                actual_bounds: current_16_9,
            },
            || desktop,
            None,
            t0 + Duration::from_millis(120),
        );
        let fitted_4_3 = p_4_3.schedule_bounds.expect("4:3 aspect change must fit");
        assert!(fitted_4_3.w < 1000. && fitted_4_3.h < 700.);
        assert!(((fitted_4_3.w / fitted_4_3.h) - (4.0 / 3.0)).abs() < 0.02);

        let p_back = geom.plan_window_fit(
            WindowFitInput {
                enabled: true,
                resizing_sidebar: false,
                chrome_insets: (0., 0.),
                active_video: Some(ActiveVideoFit {
                    size: (1920., 1080.),
                    key: (11, 1920, 1080),
                }),
                actual_bounds: fitted_4_3,
            },
            || desktop,
            None,
            t0 + Duration::from_millis(160),
        );
        let restored = p_back
            .schedule_bounds
            .expect("returning to 16:9 must restore landscape aspect");
        assert!((restored.w - 960.).abs() <= 2.0);
        assert!((restored.h - 540.).abs() <= 2.0);
    }

    #[test]
    fn frameless_snap_waits_for_dimensions_only_on_the_original_load() {
        let now = Instant::now();
        let display = macos_desktop_display();
        let mut geom = WindowGeometryState::new(2., initial_normal(), false);
        let bounds = WindowRect {
            x: 80.,
            y: 100.,
            w: 1080.,
            h: 480.,
        };
        let loading = WindowFitInput {
            enabled: false,
            resizing_sidebar: false,
            chrome_insets: (0., 0.),
            active_video: None,
            actual_bounds: bounds,
        };
        let ready = WindowFitInput {
            active_video: Some(ActiveVideoFit {
                size: (1920., 1080.),
                key: (42, 1920, 1080),
            }),
            ..loading
        };

        geom.request_video_snap(Some(42));
        assert!(!geom.take_ready_video_snap(Some(42), loading));
        assert!(
            geom.plan_window_fit(loading, || display, None, now)
                .schedule_bounds
                .is_none()
        );
        assert!(geom.take_ready_video_snap(Some(42), ready));
        let target = geom
            .plan_window_fit(ready, || display, Some(&|_, _| (0., 0.)), now)
            .schedule_bounds
            .expect("late dimensions must trigger the original snap");
        assert!(((target.w / target.h) - 16. / 9.).abs() < 0.01);
        assert!(!geom.take_ready_video_snap(Some(42), ready));
        assert!(!geom.fit.last_enabled);
        assert!(geom.fit.last_aspect_lock.is_none());

        for (generation, next) in [
            (
                Some(43),
                WindowFitInput {
                    active_video: Some(ActiveVideoFit {
                        size: (1920., 1080.),
                        key: (43, 1920, 1080),
                    }),
                    ..loading
                },
            ),
            (None, loading), // home, non-video, failed load, or leaving frameless
            (
                Some(42),
                WindowFitInput {
                    resizing_sidebar: true,
                    ..loading
                },
            ),
        ] {
            geom.request_video_snap(Some(42));
            assert!(!geom.take_ready_video_snap(generation, next));
            assert!(!geom.take_ready_video_snap(Some(42), ready));
        }

        // Manual sizing while the decoder is still waiting takes precedence.
        let mut geom = WindowGeometryState::new(2., initial_normal(), false);
        geom.record_window_snapshot(loading, bounds, false, || display, now);
        geom.request_video_snap(Some(42));
        let dragged = WindowFitInput {
            actual_bounds: WindowRect { w: 900., ..bounds },
            ..loading
        };
        assert!(geom.record_window_snapshot(dragged, bounds, true, || display, now));
        geom.record_window_snapshot(dragged, bounds, false, || display, now);
        assert!(!geom.take_ready_video_snap(Some(42), ready));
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
                    enabled: false,
                    resizing_sidebar: false,
                    chrome_insets: (0., 0.),
                    active_video: Some(ActiveVideoFit {
                        size: (1920., 1080.),
                        key: (1, 1920, 1080),
                    }),
                    actual_bounds: WindowRect {
                        x: 120.,
                        y: 80.,
                        w: 960.,
                        h: 700.,
                    },
                },
                || desktop,
                Some(&|_, _| (0., 0.)),
                t0,
            )
            .schedule_bounds
            .expect("non-16:9 window must snap on frameless entry");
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
        let start = WindowRect {
            x: 80.,
            y: 60.,
            w: 1100.,
            h: 720.,
        };
        let initial_sw = sidebar_for(start.w, start.h);
        let with_sidebar = geom
            .plan_window_fit(
                WindowFitInput {
                    enabled: false,
                    resizing_sidebar: false,
                    chrome_insets: initial_sw,
                    active_video: Some(ActiveVideoFit {
                        size: (1920., 1080.),
                        key: (2, 1920, 1080),
                    }),
                    actual_bounds: start,
                },
                || desktop,
                Some(&sidebar_for),
                t0 + Duration::from_millis(50),
            )
            .schedule_bounds
            .expect("docked sidebar window must snap video viewport to 16:9");
        let (sw, th) = sidebar_for(with_sidebar.w, with_sidebar.h);
        assert!(sw > 0.);
        let width_error = (with_sidebar.w - sw) - (with_sidebar.h - th) * 16. / 9.;
        assert!(
            width_error.abs() <= 1.,
            "unexpected residual bars: {width_error}"
        );

        // A system presentation cancels snaps even when late video dimensions arrive.
        for mode in [Native::Fullscreen, Native::Maximized, Native::Tiled] {
            geom.request_video_snap(Some(1));
            geom.observe_presentation(mode, t0);
            let mut input = video_input(start);
            input.enabled = true;
            assert!(!geom.take_ready_video_snap(Some(1), input));
            assert_eq!(
                geom.plan_window_fit(input, || desktop, Some(&|_, _| (0., 0.)), t0)
                    .schedule_bounds,
                None
            );
            geom.observe_presentation(Native::Windowed, t0);
        }
        for input in [
            WindowFitInput {
                active_video: None,
                ..video_input(start)
            },
            video_input(WindowRect {
                w: 960.,
                h: 540.,
                ..start
            }),
        ] {
            assert_eq!(
                geom.plan_window_fit(input, || desktop, Some(&|_, _| (0., 0.)), t0)
                    .schedule_bounds,
                None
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
        let start = WindowRect {
            x: 120.,
            y: 80.,
            w: 1000.,
            h: 600.,
        };
        let initial_sw = sidebar_for(start.w, start.h);
        assert!(initial_sw.0 > 0.0, "start window must be docked");

        let snapped = geom
            .plan_window_fit(
                WindowFitInput {
                    enabled: false,
                    resizing_sidebar: false,
                    chrome_insets: initial_sw,
                    active_video: Some(ActiveVideoFit {
                        size: (1080., 1920.),
                        key: (3, 1080, 1920),
                    }),
                    actual_bounds: start,
                },
                || desktop,
                Some(&sidebar_for),
                t0,
            )
            .schedule_bounds
            .expect("portrait video snap must produce a resized target");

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
}
