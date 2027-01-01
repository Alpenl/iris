//! The saved normal frame never follows an audience display.
mod commands;
mod geometry;
mod idle;
mod storage;

pub(in crate::ui) use storage::Policy;
pub(crate) use storage::{Layout, LayoutState};

use super::Desktop;
use crate::{
    platform::{self, window_placement as native},
    startup,
};
pub(super) use geometry::Saved;
use geometry::{Cycle, Growth, Mode, Rect, Scale, Screen, Size, record, restore, target};
use gpui::{
    App, Bounds, Context, DisplayId, Pixels, PlatformDisplay, Subscription, Task, Window,
    WindowBounds, WindowOptions, point, px, size,
};
use iris_app::{LoadId, Phase};
use std::{rc::Rc, time::Duration};
use storage::Open;

fn rect(b: Bounds<Pixels>) -> Rect {
    Rect::new(
        b.origin.x.into(),
        b.origin.y.into(),
        b.size.width.into(),
        b.size.height.into(),
    )
}

fn bounds(r: Rect) -> Bounds<Pixels> {
    Bounds::new(point(px(r.x), px(r.y)), size(px(r.w), px(r.h)))
}

fn screen(display: &dyn PlatformDisplay) -> Screen {
    Screen::new(
        display.uuid().ok().map(|id| *id.as_bytes()),
        rect(display.visible_bounds()),
    )
}

fn displays(cx: &App) -> Vec<Rc<dyn PlatformDisplay>> {
    let first = cx.primary_display().map(|d| d.id());
    let mut list = cx.displays();
    list.sort_by(|a, b| {
        let (x, y) = (rect(a.visible_bounds()), rect(b.visible_bounds()));
        (Some(a.id()) != first)
            .cmp(&(Some(b.id()) != first))
            .then_with(|| x.x.total_cmp(&y.x))
            .then_with(|| x.y.total_cmp(&y.y))
    });
    list
}

fn limits(options: &WindowOptions) -> (Size, Size) {
    let default = rect(options.window_bounds.unwrap_or_default().get_bounds());
    let min = options.window_min_size.unwrap_or_default();
    (
        (default.w, default.h),
        (min.width.into(), min.height.into()),
    )
}

fn configure(options: &mut WindowOptions, id: DisplayId, work: Rect, saved: Saved) {
    options.display_id = Some(id);
    if let Some(min) = &mut options.window_min_size {
        min.width = min.width.min(px(work.w));
        min.height = min.height.min(px(work.h));
    }
    let b = bounds(saved.normal);
    options.window_bounds = Some(match saved.mode {
        Mode::Windowed => WindowBounds::Windowed(b),
        Mode::Maximized => WindowBounds::Maximized(b),
        Mode::Fullscreen => WindowBounds::Fullscreen(b),
    });
}

fn restore_on_displays(
    options: &mut WindowOptions,
    saved: Option<Saved>,
    default: Size,
    min: Size,
    cx: &App,
) {
    let list = displays(cx);
    let screens: Vec<_> = list.iter().map(|d| screen(d.as_ref())).collect();
    if let Some((index, saved)) = restore(saved, &screens, default, min) {
        configure(options, list[index].id(), screens[index].work, saved);
    }
}

pub(super) fn initial(mode: startup::Mode, cx: &App) -> WindowOptions {
    let mut options = platform::options(cx);
    let (default, min) = limits(&options);
    let saved = if mode == startup::Mode::Normal {
        let state = cx.global::<LayoutState>();
        (!state.start_default).then_some(state.original).flatten()
    } else {
        None
    };
    restore_on_displays(&mut options, saved, default, min, cx);
    options
}

/// The notes come back where they last stood in a window of their own, and
/// stand `beside` the player the first time.
pub(super) fn notes(beside: Option<Saved>, cx: &App) -> WindowOptions {
    let saved = cx.global::<LayoutState>().notes().or(beside);
    panel(saved, (1180., 760.), (560., 400.), cx)
}

/// A window for a panel that leaves the player.
pub(super) fn panel(
    saved: Option<Saved>,
    default: (f32, f32),
    min: (f32, f32),
    cx: &App,
) -> WindowOptions {
    let mut options = platform::options(cx);
    options.window_min_size = Some(size(px(min.0), px(min.1)));
    restore_on_displays(&mut options, saved, default, min, cx);
    options
}

pub(super) fn remember_notes(window: &Window, cx: &App) {
    if mode(window) != Mode::Windowed || !window.is_visible() {
        return;
    }
    if let Some(display) = window.display(cx) {
        cx.global::<LayoutState>().remember_notes(Saved {
            normal: rect(window.bounds()),
            display: screen(display.as_ref()).uuid,
            mode: Mode::Windowed,
        });
    }
}

pub(super) fn peer(window: &Window, cx: &App) -> WindowOptions {
    let mut options = platform::options(cx);
    if let Some(display) = window.display(cx) {
        let (_, min) = limits(&options);
        let work = rect(display.visible_bounds());
        let mut r = rect(window.inner_window_bounds().get_bounds());
        if r.valid() && work.valid() {
            r.x += 28.;
            r.y += 28.;
            if r.x + r.w > work.x + work.w || r.y + r.h > work.y + work.h {
                r.x = work.x;
                r.y = work.y;
            }
            configure(
                &mut options,
                display.id(),
                work,
                Saved {
                    normal: r.constrain(work, min),
                    display: None,
                    mode: Mode::Windowed,
                },
            );
        }
    }
    options
}

fn mode(window: &Window) -> Mode {
    if window.is_fullscreen() {
        Mode::Fullscreen
    } else if window.is_maximized() {
        Mode::Maximized
    } else {
        Mode::Windowed
    }
}

#[cfg_attr(test, derive(Debug))]
#[derive(Clone, Copy, PartialEq)]
struct Output {
    id: DisplayId,
    work: Rect,
    dpi: f32,
}

fn output(window: &Window, cx: &App) -> Option<Output> {
    let display = window.display(cx).or_else(|| cx.primary_display())?;
    let work = rect(native::workspace(window, display.visible_bounds()));
    work.valid().then_some(Output {
        id: display.id(),
        work,
        dpi: window.scale_factor(),
    })
}

pub(super) struct Placement {
    policy: Policy,
    default: Size,
    min: Size,
    saved: Option<Saved>,
    last: Option<Output>,
    cycle: Cycle,
    pin: native::Topmost,
    timed: bool,
    source: Option<(LoadId, Size)>,
    zoom: Option<Scale>,
    requested: Option<Rect>,
    growth: Growth,
    audience: Option<DisplayId>,
    pending: Option<Task<()>>,
    settle: Option<Task<()>>,
    idle: Option<Task<()>>,
    chrome: idle::Idle,
    _displays: Subscription,
}

impl Placement {
    pub(super) fn new(
        launch: startup::Mode,
        window: &mut Window,
        cx: &mut Context<Desktop>,
    ) -> Self {
        let (policy, initial_saved) = if launch == startup::Mode::Normal {
            let state = cx.global::<LayoutState>();
            let saved = (!state.start_default)
                .then_some(state.original)
                .flatten()
                .filter(|s| s.normal.valid());
            (state.policy, saved)
        } else {
            (Policy::default(), None)
        };
        let (default, min) = limits(&platform::options(cx));
        cx.observe_window_bounds(window, Desktop::settle_placement)
            .detach();
        cx.observe_window_display(window, Desktop::settle_placement)
            .detach();
        cx.observe_window_visibility(window, |view, visibility, window, cx| {
            if visibility.is_visible() {
                view.settle_placement(window, cx);
            }
        })
        .detach();
        cx.observe_window_activation(window, |view, window, cx| {
            if window.is_window_active() {
                view.capture_placement(window, cx);
            }
        })
        .detach();
        let handle = window.window_handle();
        let displays = cx.observe_displays(move |_, cx| {
            // Display events can arrive inside a window update.
            cx.defer(move |cx| {
                if let Some(handle) = handle.downcast::<Desktop>() {
                    let _ = handle.update(cx, Desktop::settle_placement);
                }
            });
        });
        let mut pin = native::Topmost::default();
        let result = pin.set(window, policy.pin.wanted(false));
        cx.defer_in(window, move |view, window, cx| {
            view.capture_placement(window, cx);
            view.settle_placement(window, cx);
            if let Err(reason) = result {
                view.message = Some(reason.message(view.appearance.english()));
                cx.notify();
            }
        });
        Self {
            policy,
            default,
            min,
            saved: initial_saved,
            last: None,
            cycle: Cycle::default(),
            pin,
            timed: false,
            source: None,
            zoom: None,
            requested: None,
            growth: Growth::default(),
            audience: None,
            pending: None,
            settle: None,
            idle: None,
            chrome: idle::Idle::default(),
            _displays: displays,
        }
    }
}

/// Tracks the last observed output across fullscreen/maximized transitions so
/// exiting fullscreen onto the same display/DPI does not trigger a false
/// display-recovery resize, while moving to a different output still does.
fn track_output<O: Copy + PartialEq>(
    last: &mut Option<O>,
    now: O,
    fullscreen: bool,
    maximized: bool,
) -> Option<bool> {
    let previous = last.replace(now);
    (!fullscreen && !maximized).then_some(previous != Some(now))
}

impl Desktop {
    pub(super) fn close_placement(&mut self, window: &Window, cx: &mut Context<Self>) {
        self.capture_placement(window, cx);
        self.placement.idle = None;
        self.placement.settle = None;
        self.placement.pending = None;
        // A slow media shutdown must not leave a floating, unresponsive window.
        let _ = self.placement.pin.set(window, false);
    }

    pub(super) fn capture_placement(&mut self, window: &Window, cx: &mut Context<Self>) {
        if self.player.phase() == Phase::Closed || !window.is_visible() {
            return;
        }
        let Some(display) = window.display(cx) else {
            return;
        };
        let presentation = mode(window);
        let normal = if presentation == Mode::Windowed {
            window.bounds()
        } else {
            window.inner_window_bounds().get_bounds()
        };
        let sample = Saved {
            normal: rect(normal),
            display: screen(display.as_ref()).uuid,
            mode: presentation,
        };
        record(&mut self.placement.saved, sample);
        if self.mode == startup::Mode::Normal
            && self.reference.is_none()
            && let Some(mut saved) = self.placement.saved
        {
            // The next start opens the window without these panels.
            saved.normal = self.placement.growth.without(saved.normal);
            let id = window.window_handle().window_id();
            let state = cx.global_mut::<LayoutState>();
            if window.is_window_active() {
                state.activate(id);
            }
            state.remember(id, saved);
        }
    }

    fn settle_placement(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.player.phase() == Phase::Closed {
            return;
        }
        let delay = cx.background_executor().timer(Duration::from_millis(160));
        self.placement.settle = Some(cx.spawn_in(window, async move |view, cx| {
            delay.await;
            let _ = view.update_in(cx, Self::reconcile_placement);
        }));
    }

    fn reconcile_placement(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.player.phase() == Phase::Closed {
            return;
        }
        if self.placement.pending.as_ref().is_none_or(Task::is_ready) {
            self.placement.pending = None;
            if self.tools.release() {
                cx.notify();
            }
        }
        if self.pin_focus.is_focused(window) && self.titlebar_end(window) != &self.pin_focus {
            window.focus(self.entry_focus(), cx);
        }
        // A removed display can make the window invisible. Wait for at
        // least one replacement display, but not for a paint on the old one.
        if window.is_fullscreen()
            && self
                .placement
                .audience
                .is_some_and(|id| cx.find_display(id).is_none())
            && cx.primary_display().is_some()
        {
            self.placement.audience = None;
            self.placement.pending = None;
            self.placement.last = None;
            self.placement.requested = None;
            // The disconnected screen may never paint a final frame. Expose
            // the controls immediately without moving keyboard focus.
            self.placement.idle = None;
            self.placement.chrome = idle::Idle::default();
            window.toggle_fullscreen();
            self.message = Some(self.appearance.label(
                "全屏显示器已断开，已请求恢复窗口",
                "Fullscreen display disconnected. Restoring the window.",
            ));
            cx.notify();
            return;
        }
        if !window.is_visible() {
            return;
        }
        let prior = self.placement.saved;
        self.capture_placement(window, cx);
        self.window_activity(window, cx);
        let Some(now) = output(window, cx) else {
            return;
        };
        let fullscreen = window.is_fullscreen();
        if fullscreen {
            self.placement.audience.get_or_insert(now.id);
        } else {
            self.placement.audience = None;
        }
        let Some(output_changed) = track_output(
            &mut self.placement.last,
            now,
            fullscreen,
            window.is_maximized(),
        ) else {
            return;
        };
        let current = rect(window.bounds());
        if !current.valid() {
            return;
        }
        let requested = self.placement.requested.take();
        if output_changed {
            let scale =
                self.placement
                    .zoom
                    .or(self.placement.policy.fits().then_some(Scale::Current));
            if let (Some(scale), Some((id, _))) = (scale, self.placement.source) {
                self.place(commands::Goal::Recover(scale, id), window, cx);
                return;
            }
        }
        // A fullscreen/maximized column close cannot resize the normal
        // frame until the compositor has restored it.
        if self.placement.pending.is_none()
            && self.placement.growth.expanded()
            && self.tools.column().is_none()
            && !self.at_home()
        {
            self.place(commands::Goal::Column, window, cx);
        } else if output_changed {
            let planned = current.constrain(now.work, self.placement.min);
            if !planned.near(current, 0.75) {
                self.place(commands::Goal::Bounds(planned), window, cx);
            }
        } else if prior.is_none_or(|s| s.mode == Mode::Windowed)
            && let Some(saved) = requested.or(prior.map(|s| s.normal))
            && ((saved.w - current.w).abs() > 1. || (saved.h - current.h).abs() > 1.)
        {
            self.placement.zoom = None;
            if requested.is_none()
                && self.placement.policy.fits()
                && let Some((id, _)) = self.placement.source
            {
                self.place(commands::Goal::Scale(Scale::Current, id), window, cx);
            }
        }
    }

    /// The bars stay at a fixed height. The column depends on the new frame.
    fn surroundings(&self, window: &Window) -> geometry::Surroundings<'_> {
        // A timeline that comes and goes takes no room of its own.
        let timeline = !self.player.state().still_image && self.timeline_stays();
        let chrome = if self.chrome_over_picture(window) {
            0.
        } else {
            f32::from(self.appearance.tokens().titlebar_h)
                + self.input_bar_height()
                + self.dock_height(timeline)
        };
        geometry::Surroundings {
            column: self.tools.column(),
            bars: chrome,
        }
    }

    fn scaled(&self, scale: Scale, current: Rect, output: Output, window: &Window) -> Option<Rect> {
        let (_, picture) = self.placement.source?;
        target(
            scale,
            picture,
            output.dpi,
            output.work,
            current,
            self.placement.min,
            self.surroundings(window),
        )
    }

    /// Observe only accepted backend state. Pictures and album art never
    /// cause timed pinning or an automatic video resize.
    pub(super) fn placement_media(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let timed = self.player.phase() == Phase::Playing && !self.player.state().still_image;
        if self.placement.timed != timed {
            self.placement.timed = timed;
            if let Err(reason) = self
                .placement
                .pin
                .set(window, self.placement.policy.pin.wanted(timed))
            {
                self.message = Some(reason.message(self.appearance.english()));
            }
            self.window_activity(window, cx);
        }
        let media = self.media.as_ref().map(|m| m.id());
        let source = media.zip(self.video.layout().map(|layout| layout.display_pixels()));
        if self.placement.source == source {
            return;
        }
        let previous = std::mem::replace(&mut self.placement.source, source);
        self.window_activity(window, cx);
        self.placement.requested = None;
        let Some((id, _)) = source else {
            self.placement.zoom = None;
            return;
        };
        let fresh = previous.is_none_or(|(was, _)| was != id);
        if fresh {
            self.placement.zoom = None;
        }
        if mode(window) != Mode::Windowed {
            return;
        }
        if fresh {
            match self.placement.policy.open {
                Open::Resize(scale) => self.placement.zoom = Some(scale),
                Open::Fullscreen => {
                    self.placement.audience = window.display(cx).map(|d| d.id());
                    window.toggle_fullscreen();
                    return;
                }
                Open::Keep => {}
            }
        }
        if let Some(scale) =
            self.placement
                .zoom
                .or(self.placement.policy.fits().then_some(Scale::Current))
        {
            self.place(commands::Goal::Scale(scale, id), window, cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_column_closed_in_fullscreen_waits_for_the_original_normal_frame() {
        let desk = Rect::new(150., 60., 900., 600.);
        let work = Rect::new(0., 0., 1600., 900.);
        let mut growth = Growth::default();
        let wide = growth.column(desk, work, Some(&crate::ui::side::Width::new()));
        let mut last = Some(1);
        for (fullscreen, maximized) in [(true, false), (false, true)] {
            assert_eq!(track_output(&mut last, 1, fullscreen, maximized), None);
            assert!(growth.expanded());
            assert_eq!(growth.without(wide), desk);
        }
        assert_eq!(track_output(&mut last, 1, false, false), Some(false));
        assert_eq!(growth.column(wide, work, None), desk);
        assert!(!growth.expanded());
    }

    #[test]
    fn saved_normal_frame_survives_fullscreen_launch_and_same_output_exit() {
        let normal = Rect::new(140., 96., 1120., 680.);
        let mut saved = Some(Saved {
            normal,
            display: Some([7; 16]),
            mode: Mode::Fullscreen,
        });
        record(
            &mut saved,
            Saved {
                normal: Rect::new(0., 0., 2560., 1440.),
                display: Some([9; 16]),
                mode: Mode::Fullscreen,
            },
        );
        assert_eq!(
            saved.map(|s| (s.normal, s.display, s.mode)),
            Some((normal, Some([7; 16]), Mode::Fullscreen))
        );

        let (out_a, out_b) = (
            (1u64, Rect::new(0., 0., 2560., 1400.), 200u32),
            (2u64, Rect::new(2560., 0., 1920., 1040.), 100u32),
        );
        let mut last = Some(out_a);
        assert_eq!(track_output(&mut last, out_a, true, false), None);
        assert_eq!(track_output(&mut last, out_a, false, false), Some(false));
        assert_eq!(track_output(&mut last, out_a, true, false), None);
        assert_eq!(track_output(&mut last, out_b, false, false), Some(true));
    }
}
