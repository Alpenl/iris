//! Commands are resolved against the window at dispatch. Delayed work never
//! falls back to another window, file or audience display.
use super::geometry::{Next, Pin};
use super::idle::{Hidden, Zones};
use super::{
    Desktop, Mode, Rect, Saved, Scale, bounds, displays, mode, native, output, rect, screen,
};
use crate::ui::{
    sides::{Seats, TOOLS},
    window_drag::{PULLED, grip_window, pull_window},
};
use gpui::{
    App, Context, DispatchPhase, DisplayId, IntoElement, KeyDownEvent, MouseDownEvent,
    MouseExitEvent, MouseMoveEvent, MouseUpEvent, Pixels, Point, Styled, Window, canvas, px,
};
use iris_app::{LoadId, Phase};
use std::time::{Duration, Instant};

/// The controls answer a little above their upper edge.
const DOCK_REACH: f32 = 24.;

#[derive(Clone, Copy)]
pub(super) enum Goal {
    Bounds(Rect),
    Center,
    Scale(Scale, LoadId),
    Recover(Scale, LoadId),
    Audience(DisplayId),
}

enum Step {
    Wait,
    Done,
    Apply(native::Apply),
}

impl Desktop {
    fn prepare_placement(
        &mut self,
        goal: Goal,
        entering: bool,
        unzoomed: &mut bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<Step, &'static str> {
        if self.player.phase() == Phase::Closed {
            return Ok(Step::Done);
        }
        let motion = if let Goal::Audience(id) = goal {
            if !window.is_fullscreen() {
                return Ok(Step::Wait);
            }
            if cx.find_display(id).is_none() {
                // A display notification can precede the fullscreen one.
                // Undo only a transition we actually started. A failed move
                // from an existing fullscreen window leaves that screen alone.
                if entering {
                    self.placement.audience = Some(id);
                    self.settle_placement(window, cx);
                }
                return Err("目标显示器已断开");
            }
            self.placement.audience = Some(id);
            if window.display(cx).is_some_and(|d| d.id() == id) {
                return Ok(Step::Done);
            }
            native::Move::Fullscreen(id)
        } else {
            if matches!(goal, Goal::Center) {
                if window.is_fullscreen() {
                    return Ok(Step::Wait);
                }
                if window.is_maximized() {
                    if !*unzoomed {
                        window.zoom_window();
                        *unzoomed = true;
                    }
                    return Ok(Step::Wait);
                }
            }
            if mode(window) != Mode::Windowed {
                return Err("请先还原窗口再调整尺寸");
            }
            let now = output(window, cx).ok_or(native::FAILED)?;
            let current = rect(window.bounds());
            let min = self.placement.min;
            let planned = match goal {
                Goal::Center => now.work.centered(self.placement.default),
                Goal::Bounds(rect) => rect,
                Goal::Scale(scale, id) | Goal::Recover(scale, id) => {
                    let current_video = self.player.is_current(id)
                        && self
                            .placement
                            .source
                            .is_some_and(|(source, _)| source == id);
                    let scaled = if current_video {
                        self.scaled(scale, current, now, window)
                    } else {
                        None
                    };
                    match scaled {
                        Some(frame) => frame,
                        // Losing a display requires a reachable frame even
                        // when the movie changed or the controls no longer fit.
                        None if matches!(goal, Goal::Recover(..)) => current,
                        None if !current_video => return Ok(Step::Done),
                        None => return Err("没有可用于缩放的视频画面"),
                    }
                }
                Goal::Audience(_) => return Err(native::NO_DISPLAY),
            }
            .constrain(now.work, min);
            if !planned.valid() {
                return Err(native::FAILED);
            }
            if current.near(planned, 0.25) {
                return Ok(Step::Done);
            }
            if matches!(goal, Goal::Scale(..) | Goal::Recover(..)) {
                self.placement.growth.follow(current, planned);
            }
            self.placement.requested = Some(planned);
            native::Move::Windowed(bounds(planned))
        };
        Ok(native::prepare(window, motion)?.map_or(Step::Done, Step::Apply))
    }

    pub(super) fn place(&mut self, goal: Goal, window: &mut Window, cx: &mut Context<Self>) {
        if let Goal::Audience(id) = goal
            && cx.find_display(id).is_none()
        {
            self.message = Some("目标显示器已断开");
            cx.notify();
            return;
        }
        // Let GPUI capture the original normal frame and maximized state
        // *before* moving the fullscreen HWND. Esc restores the source monitor.
        let entering = matches!(goal, Goal::Audience(_)) && !window.is_fullscreen();
        if entering || (matches!(goal, Goal::Center) && window.is_fullscreen()) {
            self.capture_placement(window, cx);
            window.toggle_fullscreen();
        }
        self.placement.pending = Some(cx.spawn_in(window, async move |view, cx| {
            let start = Instant::now();
            let mut unzoomed = false;
            let outcome = loop {
                match view.update_in(cx, |view, window, cx| {
                    view.prepare_placement(goal, entering, &mut unzoomed, window, cx)
                }) {
                    Err(_) => return,
                    Ok(Err(reason)) => break Err(reason),
                    Ok(Ok(Step::Done)) => break Ok(()),
                    // No yield between checking the live target and applying
                    // the operation outside the reentrant GPUI borrow.
                    Ok(Ok(Step::Apply(apply))) => break apply(),
                    Ok(Ok(Step::Wait)) => {
                        if start.elapsed() >= Duration::from_secs(2) {
                            break Err("系统未完成全屏切换");
                        }
                        cx.background_executor()
                            .timer(Duration::from_millis(32))
                            .await;
                    }
                }
            };
            let _ = view.update(cx, |view, cx| {
                let released = view.gallery.release();
                if let Err(reason) = outcome
                    && view.player.phase() != Phase::Closed
                {
                    view.placement.requested = None;
                    view.message = Some(reason);
                    cx.notify();
                } else if released {
                    cx.notify();
                }
            });
        }));
    }

    /// Widen the window for a panel that was just opened, so that the picture
    /// keeps its size, or take that width back after it closed.
    pub(in crate::ui) fn fit_sides(
        &mut self,
        panel: usize,
        was: Seats,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let current = rect(window.bounds());
        let open = self.gallery.wanted()[panel].is_some();
        let back = (!open)
            .then(|| self.placement.growth.take(panel, current))
            .flatten();
        if mode(window) != Mode::Windowed
            || self.gallery.unframed(window)
            || self.player.phase() == Phase::Closed
        {
            return;
        }
        let planned = if open {
            output(window, cx).and_then(|now| {
                let width = self
                    .gallery
                    .window_for(panel, &was, current.w, now.work.w)?;
                let right = self.gallery.on_right(panel);
                let growth = &mut self.placement.growth;
                Some(growth.add(panel, right, current, width, now.work))
            })
        } else {
            // The screen may now have the room that the other panel missed.
            let other = 1 - panel;
            back.map(|back| {
                let growth = &mut self.placement.growth;
                match growth.short(other).zip(output(window, cx)) {
                    Some((short, now)) => {
                        let right = self.gallery.on_right(other);
                        growth.add(other, right, back, back.w + short, now.work)
                    }
                    None => back,
                }
            })
        };
        if let Some(planned) = planned.filter(|planned| !planned.near(current, 1.)) {
            self.gallery.hold(was, window);
            self.place(Goal::Bounds(planned), window, cx);
        }
    }

    /// A frame next to the picture, on the side where panels dock.
    pub(in crate::ui) fn beside_picture(
        &self,
        width: f32,
        window: &Window,
        cx: &App,
    ) -> Option<Saved> {
        let display = window.display(cx)?;
        let player = rect(window.inner_window_bounds().get_bounds());
        // Room that a docked panel is about to give back.
        let docked = self.gallery.docked(TOOLS, window);
        let x = if self.gallery.on_right(TOOLS) {
            player.x + player.w - docked
        } else {
            player.x + docked - width
        };
        Some(Saved {
            normal: Rect::new(x, player.y, width, player.h),
            display: screen(display.as_ref()).uuid,
            mode: Mode::Windowed,
        })
    }

    pub(in crate::ui) fn place_music_fit(
        &mut self,
        [w, h]: [f32; 2],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if mode(window) != Mode::Windowed || !w.is_finite() || !h.is_finite() {
            return;
        }
        let Some(now) = output(window, cx) else {
            return;
        };
        let w = w + self.gallery.insets(window).into_iter().sum::<f32>();
        let current = rect(window.bounds());
        let planned = Rect::new(
            current.x + (current.w - w) * 0.5,
            current.y + (current.h - h) * 0.5,
            w,
            h,
        )
        .constrain(now.work, self.placement.min);
        if planned.valid() && !planned.near(current, 1.0) {
            self.placement.growth.follow(current, planned);
            self.place(Goal::Bounds(planned), window, cx);
        }
    }

    pub(in crate::ui) fn toggle_display(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.modal_open() || self.choosing || self.player.phase() == Phase::Closed {
            return;
        }
        self.placement.pending = None;
        self.capture_placement(window, cx);
        self.cancel_preview(cx);
        self.cancel_speed(cx);
        if !window.is_fullscreen() {
            self.placement.audience = window.display(cx).map(|d| d.id());
        }
        window.toggle_fullscreen();
    }

    fn cycle_size(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(now) = output(window, cx) else {
            return;
        };
        let p = &mut self.placement;
        let default = now.work.centered(p.default).constrain(now.work, p.min);
        p.zoom = None;
        match p.cycle.next(
            mode(window),
            rect(window.bounds()),
            default,
            now.work,
            p.min,
        ) {
            Next::Windowed(_) if window.is_fullscreen() => self.place(Goal::Center, window, cx),
            Next::Windowed(r) => self.place(Goal::Bounds(r), window, cx),
            Next::Fullscreen => self.toggle_display(window, cx),
        }
    }

    fn resize_for_frameless(&mut self, on: bool, window: &mut Window, cx: &mut Context<Self>) {
        if mode(window) == Mode::Windowed
            && let Some((id, _)) = self.placement.source
        {
            let goal = if on {
                Goal::Scale(Scale::Current, id)
            } else {
                let mut frame = rect(window.bounds());
                frame.h += self.chrome_height();
                Goal::Bounds(frame)
            };
            self.place(goal, window, cx);
        }
    }

    pub(in crate::ui) fn apply_policy(
        &mut self,
        policy: super::Policy,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let prev = self.placement.policy;
        self.placement.policy = policy;
        if prev.pin != policy.pin
            && let Err(message) = self
                .placement
                .pin
                .set(window, policy.pin.wanted(self.placement.timed))
        {
            self.message = Some(message);
        }
        if prev.frameless != policy.frameless {
            self.resize_for_frameless(policy.frameless, window, cx);
        }
        if prev.frameless != policy.frameless || prev.hide != policy.hide {
            self.window_activity(window, cx);
        }
    }

    pub(in crate::ui) fn pinned(&self) -> bool {
        self.placement.policy.pin == Pin::Always
    }

    /// The button shows the result itself, so only a refusal needs words.
    pub(in crate::ui) fn press_pin(&mut self, window: &Window, cx: &mut Context<Self>) {
        if self.modal_open() || self.choosing || self.player.phase() == Phase::Closed {
            return;
        }
        if let Err(reason) = self.toggle_pin(window, cx) {
            self.message = Some(reason);
        }
        cx.notify();
    }

    fn toggle_pin(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Result<&'static str, &'static str> {
        if !native::CAN_PIN {
            return Err(native::NO_PIN);
        }
        let next = self.placement.policy.pin.toggle();
        self.placement
            .pin
            .set(window, next.wanted(self.placement.timed))?;
        self.placement.policy.pin = next;
        let value = match next {
            Pin::Always => "always",
            Pin::Never => "never",
            Pin::WhilePlaying => "while_playing",
        };
        self.save_preference(
            iris_data::config::Change::AlwaysOnTopMode(value.to_owned()),
            cx,
        );
        Ok(if next == Pin::Always {
            "此窗口已置顶"
        } else {
            "已取消此窗口置顶"
        })
    }

    pub(in crate::ui) fn frameless(&self) -> bool {
        self.placement.policy.frameless
    }

    /// The title bar and controls lie on the content and wait at the window
    /// edges for the pointer. A frameless window has no bars of its own, whatever it shows.
    pub(in crate::ui) fn chrome_over_picture(&self, window: &Window) -> bool {
        self.frameless() || (window.is_fullscreen() && self.video.layout().is_some())
    }

    /// Height that a title bar on the picture takes from what lies below it.
    pub(in crate::ui) fn floating_header(&self, window: &Window) -> f32 {
        if self.chrome_over_picture(window) && !self.hidden_bars(window).header {
            f32::from(self.appearance.tokens().titlebar_h) + self.input_bar_height()
        } else {
            0.
        }
    }

    /// Height that the controls take from the lower edge of the picture.
    pub(in crate::ui) fn floating_dock(&self, window: &Window) -> f32 {
        if (self.chrome_over_picture(window) || self.dock_floating)
            && !self.hidden_bars(window).dock
        {
            let t = self.appearance.tokens();
            let timeline = if self.timeline_visible(window) {
                crate::ui::timeline_height(t)
            } else {
                0.
            };
            timeline + f32::from(t.dock_h) + self.dock_gap()
        } else {
            0.
        }
    }

    /// Only the floating style leaves a gap below it. The photo controls
    /// always lie flush with the lower edge.
    fn dock_gap(&self) -> f32 {
        if self.dock_floating && !self.player.state().still_image {
            crate::ui::kit::FLOAT_GAP
        } else {
            0.
        }
    }

    fn dock_shown(&self) -> bool {
        matches!(
            self.player.phase(),
            Phase::Playing | Phase::Paused | Phase::Ended
        )
    }

    /// Height that a panel on the picture leaves to the controls below it.
    pub(in crate::ui) fn panel_clearance(&self, panel: usize, window: &Window) -> f32 {
        if !self.dock_shown() || !self.gallery.over_dock(panel, window) {
            0.
        } else if self.dock_floats(window) {
            self.floating_dock(window)
        } else if self.gallery.insets(window) == [0.; 2] {
            // The controls stand below the whole picture.
            0.
        } else {
            let t = self.appearance.tokens();
            self.effective_timeline_height(t) + f32::from(t.dock_h)
        }
    }

    /// Height that the filmstrip leaves to the controls below it.
    pub(in crate::ui) fn dock_clearance(&self, window: &Window) -> f32 {
        if self.dock_shown() && self.gallery.above_dock(window) {
            self.floating_dock(window)
        } else {
            0.
        }
    }

    pub(in crate::ui) fn toggle_frameless(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let on = !self.frameless();
        self.placement.policy.frameless = on;
        self.save_preference(iris_data::config::Change::FramelessWindow(on), cx);
        let a = self.appearance;
        self.message = Some(if !on {
            a.label("已恢复窗口边框", "Window frame restored")
        } else {
            a.label(
                "无边框窗口：移到上下边缘显示按钮，按住任意位置拖动窗口",
                "Frameless: point at the top or bottom edge for controls, drag anywhere to move",
            )
        });
        // Keep the picture where it is and give the bars their own room back.
        self.resize_for_frameless(on, window, cx);
        self.window_activity(window, cx);
        cx.notify();
    }

    pub(in crate::ui) fn window_key(
        &mut self,
        owner: Option<LoadId>,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.modal_open() || self.choosing || self.player.phase() == Phase::Closed {
            return false;
        }
        let stroke = &event.keystroke;
        let m = stroke.modifiers;
        let name = stroke.key.as_str();
        let hidden = self.hidden_bars(window);
        self.window_activity(window, cx);
        if (hidden.header || hidden.dock) && name == "tab" && !m.alt && !m.control && !m.platform {
            let first = if m.shift {
                self.titlebar_end(window)
            } else if matches!(
                self.player.phase(),
                Phase::Playing | Phase::Paused | Phase::Ended
            ) && !self.player.state().still_image
            {
                &self.toggle_focus
            } else {
                self.entry_focus()
            };
            window.focus(first, cx);
            return true;
        }
        if m.control || m.platform {
            if name == "b" && m.shift && !m.alt && (m.control != m.platform) {
                if !event.is_held {
                    self.toggle_frameless(window, cx);
                }
                return true;
            }
            return false;
        }
        if m.alt && m.shift {
            let Some((id, _)) = self.placement.source else {
                return false;
            };
            if owner != Some(id) || !self.player.is_current(id) {
                return false;
            }
            let scale = match name {
                "0" => Scale::Fit,
                "1" => Scale::Half,
                "2" => Scale::Actual,
                "3" => Scale::OneAndHalf,
                "4" => Scale::Double,
                _ => return false,
            };
            if !event.is_held {
                if mode(window) == Mode::Windowed {
                    self.placement.zoom = Some(scale);
                    self.place(Goal::Scale(scale, id), window, cx);
                } else {
                    self.message = Some("请先还原窗口再调整尺寸");
                    cx.notify();
                }
            }
            return true;
        }
        if m.alt
            || m.shift
            || !matches!(name, "f" | "f11" | "f12" | "t" | "enter")
            || (name == "enter" && !self.focus.is_focused(window))
        {
            return false;
        }
        if event.is_held {
            return true;
        }
        match name {
            "f" => self.toggle_display(window, cx),
            "enter" => self.cycle_size(window, cx),
            "t" => {
                self.message = Some(self.toggle_pin(window, cx).unwrap_or_else(|reason| reason));
            }
            "f11" | "f12" if native::CAN_PRESENT => {
                let index = usize::from(name == "f12");
                self.fullscreen_on_display(index, window, cx);
                return true;
            }
            _ => self.message = Some(native::NO_DISPLAY),
        }
        cx.notify();
        true
    }

    pub(in crate::ui) fn fullscreen_on_display(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !native::CAN_PRESENT {
            self.message = Some(native::NO_DISPLAY);
            cx.notify();
            return;
        }
        if let Some(display) = displays(cx).get(index) {
            self.cancel_preview(cx);
            self.cancel_speed(cx);
            self.place(Goal::Audience(display.id()), window, cx);
        } else {
            self.message = Some("目标显示器不可用");
        }
        cx.notify();
    }

    /// Something other than the pointer needs the bars.
    fn holds_bars(&self, window: &Window) -> bool {
        !self.chrome_over_picture(window)
            // Keep the bars while the keyboard moves through them. A button
            // that was merely clicked also has the focus, but needs no bars.
            || (window.last_input_was_keyboard()
                && !self.focus.is_focused(window)
                && !self.notes.typing())
            || self.modal_open()
            || self.choosing
            || self.player.phase() == Phase::Closed
    }

    pub(in crate::ui) fn hidden_bars(&self, window: &Window) -> Hidden {
        if self.holds_bars(window) {
            return Hidden::default();
        }
        let t = self.appearance.tokens();
        let timeline = if self.timeline_visible(window) {
            crate::ui::timeline_height(t)
        } else {
            0.
        };
        let pointer = window.mouse_position();
        let [left, right] = self.gallery.dock_sides(window);
        let width = f32::from(window.viewport_size().width);
        let x = f32::from(pointer.x);
        let mut hidden = self.placement.chrome.hidden(
            f32::from(pointer.y),
            Zones {
                window: f32::from(window.viewport_size().height),
                // Notes on the picture reach up beside the title bar.
                header: if x > width - self.gallery.header_side(window) {
                    -1.
                } else {
                    f32::from(t.titlebar_h) + self.input_bar_height()
                },
                dock: timeline + f32::from(t.dock_h) + self.dock_gap() + DOCK_REACH,
                covered: x < left || x > width - right,
            },
        );
        // A side panel stands below the title bar and must not jump under the
        // pointer. What lies above the controls must not either.
        hidden.header &= !self.gallery.under_header(window);
        hidden.dock &= !self.gallery.above_dock(window);
        hidden
    }

    /// Record what this frame draws, so that a pointer event repaints only
    /// when it changes the bars.
    pub(in crate::ui) fn draw_bars(&mut self, window: &Window) -> Hidden {
        let hidden = self.hidden_bars(window);
        self.placement.chrome.drawn = hidden;
        hidden
    }

    /// The bars lie on the player and take its pointer events, so the whole
    /// window reports the pointer here.
    pub(in crate::ui) fn watch_pointer(cx: &Context<Self>) -> impl IntoElement + use<> {
        let view = cx.weak_entity();
        canvas(
            |_, _, _| (),
            move |_, (), window, _| {
                let [moved, released] = [view.clone(), view.clone()];
                // Any press may move the window. What needs the drag for
                // itself takes the press back when it gets the event.
                window.on_mouse_event(|event: &MouseDownEvent, phase, window, _| {
                    if phase == DispatchPhase::Capture {
                        grip_window(event, window);
                    }
                });
                window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                    if phase == DispatchPhase::Capture {
                        let pressed = event.pressed_button.is_some();
                        let at = Some(event.position);
                        let _ = moved
                            .update(cx, |view, cx| view.pointer_moved(at, pressed, window, cx));
                        pull_window(event, window, cx);
                    }
                });
                // The pointer may stay where a drag ended.
                window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
                    if phase == DispatchPhase::Capture {
                        crate::ui::window_drag::keep_press();
                        // A pulled window keeps its bars until the pointer moves again.
                        if event.position != PULLED {
                            let at = Some(event.position);
                            let _ = released
                                .update(cx, |view, cx| view.pointer_moved(at, false, window, cx));
                        }
                    }
                });
                // Leaving does not change the last position the window knows.
                window.on_mouse_event(move |event: &MouseExitEvent, phase, window, cx| {
                    if phase == DispatchPhase::Capture {
                        if event.pressed_button != Some(gpui::MouseButton::Left) {
                            crate::ui::window_drag::keep_press();
                        }
                        let pressed = event.pressed_button.is_some();
                        let _ = view
                            .update(cx, |view, cx| view.pointer_moved(None, pressed, window, cx));
                    }
                });
            },
        )
        .absolute()
        .size_0()
    }

    fn pointer_moved(
        &mut self,
        at: Option<Point<Pixels>>,
        pressed: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let size = window.viewport_size();
        let inside = at.is_some_and(|at| {
            at.x >= px(0.) && at.y >= px(0.) && at.x <= size.width && at.y <= size.height
        });
        self.placement.chrome.pointer(inside, pressed);
        self.window_activity(window, cx);
    }

    pub(in crate::ui) fn window_activity(&mut self, window: &Window, cx: &mut Context<Self>) {
        self.placement
            .chrome
            .activity(Instant::now(), self.placement.policy.hide);
        if self.hidden_bars(window) != self.placement.chrome.drawn {
            cx.notify();
        }
        if !self.chrome_over_picture(window) {
            self.placement.idle = None;
            return;
        }
        // Keep at most one timer while the pointer moves.
        if self.placement.idle.is_some() {
            return;
        }
        let mut wait = self.placement.policy.hide;
        self.placement.idle = Some(cx.spawn_in(window, async move |view, cx| {
            loop {
                cx.background_executor().timer(wait).await;
                let next = view.update_in(cx, |view, window, cx| {
                    let held = view.holds_bars(window);
                    let delay = view.placement.policy.hide;
                    let next = view.placement.chrome.tick(Instant::now(), delay, held);
                    if next.is_none() {
                        view.placement.idle = None;
                        cx.notify();
                    }
                    next
                });
                let Ok(Some(remaining)) = next else { break };
                wait = remaining;
            }
        }));
    }
}
