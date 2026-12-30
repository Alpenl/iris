//! Per-window keyboard and menu state. Only Player changes a playback target.
use super::{
    Desktop,
    controls::{command_button, rate_label},
    kit::{self, BadgeTone, ButtonSize, ButtonStyle, ButtonVariant},
};
use gesture::{DELAY, Effect, Hold, Key, Ramp};
use gpui::{
    Context, FocusHandle, KeyDownEvent, KeyUpEvent, MouseButton, Role, Subscription, Task, Window,
    div, prelude::*, px, relative, rgba,
};
use iris_app::{
    Action, Phase,
    shortcuts::{Chord, Command, Focus, Route},
};
use iris_media::Error;
use std::time::{Duration, Instant};

mod gesture;

const STEPS: [i16; 4] = [1, 5, 10, 25];
const RATES: [u16; 3] = [300, 200, 250];

#[derive(Default)]
pub(super) struct Speed {
    step: usize,
    rate: usize,
    right: bool,
    direct: bool,
    hold: Hold,
    ramp: Ramp,
    timer: Option<Task<()>>,
    origin: Option<(FocusHandle, Subscription)>,
    retry: Option<Task<()>>,
    pub(super) menu: Option<Menu>,
}

pub(super) struct Menu {
    prior: FocusHandle,
    rows: [FocusHandle; 6],
}

impl Speed {
    pub(super) fn step_points(&self) -> i16 {
        STEPS[self.step]
    }

    pub(super) fn is_holding(&self) -> bool {
        matches!(self.hold, Hold::Pending(_) | Hold::Active(_))
    }

    fn disarm(&mut self) {
        self.hold.cancel();
        self.timer = None;
        self.origin = None;
    }

    pub(super) fn supersede(&mut self) {
        self.disarm();
        self.retry = None;
    }

    pub(super) fn retire(&mut self) {
        self.supersede();
        self.ramp = Ramp::default();
        self.menu = None;
    }
}

impl Desktop {
    fn boost_allowed(&self, window: &Window) -> bool {
        window.is_window_active()
            && window.is_visible()
            && self.transport_shortcuts_available(window)
            && self.player.phase() == Phase::Playing
            && self.player.state().duration.is_some()
            && self
                .speed
                .origin
                .as_ref()
                .is_none_or(|(focus, _)| focus.is_focused(window))
    }

    fn start_boost(&mut self, cx: &mut Context<Self>) {
        let Some(media) = &self.media else { return };
        self.speed.ramp = Ramp::default();
        if !self
            .player
            .begin_speed_boost(RATES[self.speed.rate], |cmd| media.send(cmd).is_ok())
        {
            self.speed.disarm();
            self.message = Some("暂时无法加速");
            cx.notify();
        }
    }

    pub(super) fn restore_speed(&mut self, cx: &mut Context<Self>) {
        let Some(media) = &self.media else { return };
        let id = media.id();
        if self.player.end_speed_boost(|cmd| media.send(cmd).is_ok()) {
            return;
        }
        // The bounded media queue may be occupied by a seek or track switch.
        // Keep one cancellable retry, even while the window is inactive.
        self.speed.retry = Some(cx.spawn(async move |view, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(40))
                    .await;
                let waiting = view.update(cx, |view, _| {
                    let Some(media) = view.media.as_ref().filter(|media| media.id() == id) else {
                        return false;
                    };
                    let mut busy = false;
                    view.player.end_speed_boost(|cmd| {
                        let sent = media.send(cmd);
                        busy = matches!(sent, Err(Error::Busy));
                        sent.is_ok()
                    });
                    busy
                });
                if !matches!(waiting, Ok(true)) {
                    break;
                }
            }
        }));
    }

    pub(super) fn cancel_speed(&mut self, cx: &mut Context<Self>) {
        let active = matches!(self.speed.hold, Hold::Active(_));
        self.speed.disarm();
        self.speed.ramp = Ramp::default();
        if active {
            self.restore_speed(cx);
        }
    }

    pub(super) fn speed_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.transport_shortcuts_available(window) {
            return false;
        }
        let key = event.keystroke.key.as_str();
        if event.keystroke.modifiers.shift {
            return event.is_held
                && key == "right"
                && matches!(
                    self.speed.hold,
                    Hold::Pending(_) | Hold::Active(Key::Right) | Hold::Suppressed(Key::Right)
                );
        }
        let now = Instant::now();
        match key {
            "[" | "]" => {
                let direction = if key == "]" { 1 } else { -1 };
                let delta =
                    self.speed
                        .ramp
                        .step(direction, STEPS[self.speed.step], event.is_held, now);
                if delta != 0 {
                    self.perform(self.player.adjust_speed(delta), cx);
                }
                return true;
            }
            "backspace" if !event.is_held => {
                self.speed.ramp = Ramp::default();
                self.perform(Action::SpeedPercent(100), cx);
                return true;
            }
            _ => {}
        }
        let Some(key) = Key::parse(key) else {
            return false;
        };
        let enabled = match key {
            Key::Right => {
                self.speed.right
                    && !self.volume_focus.is_focused(window)
                    && !self.timeline.focus.is_focused(window)
            }
            Key::Direct => {
                self.speed.direct
                    || self
                        .keymap
                        .customized(Command::HoldSpeedBoost, self.shortcut_content())
            }
        };
        let eligible = enabled && self.boost_allowed(window);
        let effect = self.speed.hold.press(key, event.is_held, eligible, now);
        match effect {
            Effect::Pass => return false,
            Effect::Arm | Effect::Boost => {
                let Some(focus) = window.focused(cx) else {
                    self.speed.disarm();
                    return true;
                };
                let blur = cx.on_blur(&focus, window, |view, _, cx| view.cancel_speed(cx));
                self.speed.origin = Some((focus, blur));
                if effect == Effect::Boost {
                    self.start_boost(cx);
                } else if let Some(id) = self.media.as_ref().map(|media| media.id()) {
                    let deadline = cx.background_executor().timer(DELAY);
                    self.speed.timer = Some(cx.spawn_in(window, async move |view, cx| {
                        deadline.await;
                        let _ = view.update_in(cx, |view, window, cx| {
                            if !view.player.is_current(id) || view.speed.hold != Hold::Pending(now)
                            {
                                return;
                            }
                            if !view.boost_allowed(window) {
                                view.cancel_speed(cx);
                            } else if view.speed.hold.timeout(now) == Effect::Boost {
                                view.start_boost(cx);
                            }
                        });
                    }));
                }
            }
            _ => {}
        }
        true
    }

    pub(super) fn speed_key_up(
        &mut self,
        event: &KeyUpEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let name = event.keystroke.key.as_str();
        if matches!(name, "[" | "]") {
            self.speed.ramp = Ramp::default();
        }
        let Some(key) = Key::parse(name) else { return };
        let effect = self.speed.hold.release(key, Instant::now());
        if effect == Effect::Pass {
            return;
        }
        let can_seek = self.boost_allowed(window);
        self.speed.disarm();
        match effect {
            Effect::Seek if can_seek => self.perform(Action::SeekBy(5), cx),
            Effect::Restore => self.restore_speed(cx),
            _ => {}
        }
        // A release must restore an old hold even if focus has moved, but
        // leave the new input target's own key-up handling intact.
        if self.transport_shortcuts_available(window) {
            window.prevent_default();
            cx.stop_propagation();
        }
    }

    pub(super) fn show_speed(
        &mut self,
        id: Option<iris_app::LoadId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.choosing
            || self.modal_open()
            || self.player.state().still_image
            || !id.is_some_and(|id| self.player.is_current(id))
        {
            return;
        }
        self.cancel_speed(cx);
        self.cancel_preview(cx);
        let menu = Menu {
            prior: window.focused(cx).unwrap_or_else(|| self.focus.clone()),
            rows: std::array::from_fn(|_| cx.focus_handle()),
        };
        window.focus(&menu.rows[0], cx);
        self.speed.menu = Some(menu);
        cx.notify();
    }

    pub(super) fn speed_button(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        let a = self.workspace_appearance(cx);
        let t = a.tokens();
        let rate = self.player.state().speed_percent;
        let speed = format!("{:.2}×", f64::from(rate) / 100.);
        let shown = rate_label(rate);
        let open = self.speed.menu.is_some();
        let non_unity = rate != 100;
        let id = self.media.as_ref().map(|media| media.id());
        let button = command_button(
            "speed-options",
            "播放速度设置",
            &self.speed_focus,
            cx,
            move |view, window, cx| view.show_speed(id, window, cx),
        )
        .aria_expanded(open)
        .tooltip(kit::tooltip_view(
            t,
            a.label("倍速 · 右键还原", "Speed · right-click to reset"),
            None,
        ))
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(move |view, _, _, cx| {
                if !view.modal_open()
                    && !view.choosing
                    && id.is_some_and(|id| view.player.is_current(id))
                {
                    view.perform(Action::SpeedPercent(100), cx);
                }
                cx.stop_propagation();
            }),
        );
        div()
            .id("playback-rate")
            .accessibility_id("playback-rate")
            .role(Role::Status)
            .aria_label(format!("播放速度 {speed}"))
            .flex_none()
            .flex()
            .items_center()
            .child(
                kit::style_mono_button(button, open, false, false, t)
                    .px(px(7.))
                    .when(non_unity, |v| v.text_color(t.text))
                    .child(shown),
            )
    }

    fn dismiss_speed_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(menu) = self.speed.menu.take() {
            window.focus(&menu.prior, cx);
            cx.notify();
        }
    }

    pub(super) fn speed_menu_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(menu) = &self.speed.menu else { return };
        let name = event.keystroke.key.as_str();
        match name {
            "escape" => self.dismiss_speed_menu(window, cx),
            "tab" | "down" | "up" => {
                let n = menu.rows.len();
                let at = menu
                    .rows
                    .iter()
                    .position(|h| h.is_focused(window))
                    .unwrap_or(0);
                let back = name == "up" || name == "tab" && event.keystroke.modifiers.shift;
                window.focus(&menu.rows[(at + if back { n - 1 } else { 1 }) % n], cx);
            }
            _ => return,
        }
        window.prevent_default();
        cx.stop_propagation();
    }

    pub(super) fn speed_menu(&self, menu: &Menu, cx: &Context<Self>) -> impl IntoElement + use<> {
        let a = self.workspace_appearance(cx);
        let t = a.tokens();
        let panel = menu.rows[0].clone();
        let switch = |on| if on { "开" } else { "关" };
        let rate_label = format!(
            "{:.2}×",
            f64::from(self.player.state().speed_percent) / 100.
        );
        let step = f64::from(STEPS[self.speed.step]) / 100.;
        let boost = f64::from(RATES[self.speed.rate]) / 100.;
        let pitch = self.player.state().pitch_correction;
        let scope = self.shortcut_content();
        let bound = self.keymap.customized(Command::HoldSpeedBoost, scope)
            || Chord::parse("d")
                .is_ok_and(|d| self.keymap.resolve(scope, Focus::Content, &d) != Route::Unbound);
        let bound_key = if bound {
            self.keymap
                .keys(Command::HoldSpeedBoost, scope)
                .first()
                .map_or_else(|| "未设置".to_owned(), Clone::clone)
        } else {
            String::new()
        };
        let direct = if bound {
            format!("临时倍速键，{bound_key} · 编辑")
        } else {
            format!("按住 D 立即加速，{}", switch(self.speed.direct))
        };
        let row_button = |id: &'static str, label: String, focus: &FocusHandle| {
            let origin = focus.clone();
            command_button(id, label, focus, cx, move |view, window, cx| {
                if !view
                    .speed
                    .menu
                    .as_ref()
                    .is_some_and(|menu| menu.rows.contains(&origin))
                {
                    return;
                }
                match id {
                    "speed-step" => view.speed.step = (view.speed.step + 1) % STEPS.len(),
                    "speed-hold-right" => view.speed.right = !view.speed.right,
                    "speed-hold-direct" if bound => {
                        view.dismiss_speed_menu(window, cx);
                        view.edit_speed_binding(window, cx);
                    }
                    "speed-hold-direct" => view.speed.direct = !view.speed.direct,
                    "speed-rate" => view.speed.rate = (view.speed.rate + 1) % RATES.len(),
                    "speed-pitch" => view.perform(
                        Action::PitchCorrection(!view.player.state().pitch_correction),
                        cx,
                    ),
                    _ => view.dismiss_speed_menu(window, cx),
                }
                cx.notify();
            })
        };
        let option_row = |id: &'static str,
                          aria: String,
                          focus: &FocusHandle,
                          title: &'static str,
                          active_title: bool,
                          control: gpui::Div| {
            row_button(id, aria, focus)
                .w_full()
                .min_h(t.row_h + px(6.))
                .px(t.sp_2)
                .py(px(4.))
                .rounded(t.r_sm)
                .border_1()
                .border_color(rgba(0))
                .flex()
                .items_center()
                .justify_between()
                .gap(t.sp_2)
                .cursor_pointer()
                .text_size(t.text_sm)
                .text_color(if active_title { t.text } else { t.text_muted })
                .hover(move |v| v.bg(t.hover).text_color(t.text))
                .active(move |v| v.bg(t.selected))
                .focus_visible(move |v| v.border_color(t.accent).bg(t.hover))
                .child(kit::ellipsis_text(title).flex_1())
                .child(control)
        };
        let step_row = option_row(
            "speed-step",
            format!("倍速步长，{step:.2}×"),
            &menu.rows[0],
            "倍速步长",
            true,
            kit::segmented_visual(
                &[
                    ("0.01×", self.speed.step == 0),
                    ("0.05×", self.speed.step == 1),
                    ("0.10×", self.speed.step == 2),
                    ("0.25×", self.speed.step == 3),
                ],
                t,
            )
            .flex_none()
            .font_family(t.font_mono),
        );
        let hold_right_row = option_row(
            "speed-hold-right",
            format!("长按 → 加速，{}", switch(self.speed.right)),
            &menu.rows[1],
            "长按 → 加速",
            self.speed.right,
            kit::toggle_indicator(self.speed.right, false, t),
        );
        let hold_direct_row = option_row(
            "speed-hold-direct",
            direct,
            &menu.rows[2],
            if bound {
                "临时倍速键"
            } else {
                "按住 D 立即加速"
            },
            bound || self.speed.direct,
            if bound {
                kit::hstack(6.)
                    .flex_none()
                    .child(kit::keycap(bound_key, t))
                    .child(kit::badge("编辑", BadgeTone::Accent, t))
            } else {
                kit::toggle_indicator(self.speed.direct, false, t)
            },
        );
        let boost_rate_row = option_row(
            "speed-rate",
            format!("临时倍速，{boost}×"),
            &menu.rows[3],
            "临时倍速",
            true,
            kit::segmented_visual(
                &[
                    ("2×", self.speed.rate == 1),
                    ("2.5×", self.speed.rate == 2),
                    ("3×", self.speed.rate == 0),
                ],
                t,
            )
            .flex_none()
            .font_family(t.font_mono),
        );
        let pitch_row = option_row(
            "speed-pitch",
            format!("变速时保持音调，{}", switch(pitch)),
            &menu.rows[4],
            "变速时保持音调",
            pitch,
            kit::toggle_indicator(pitch, false, t),
        );
        let done_button = kit::style_button(
            row_button("speed-done", "完成".to_owned(), &menu.rows[5]),
            ButtonStyle::new(ButtonVariant::Secondary, ButtonSize::Sm),
            t,
        )
        .child("完成");
        let scale = t.ui_scale.max(1.);
        kit::modal_backdrop("speed-backdrop", px(0.), t)
            .on_pinch(|_, _, cx| cx.stop_propagation())
            .child(
                kit::popover_surface(t)
                    .id(&menu.rows[0])
                    .role(Role::Dialog)
                    .a11y_synthetic_children(|tree| tree.parent_node().set_modal())
                    .aria_label("播放速度设置")
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                    .on_mouse_down_out(cx.listener(move |view, _, window, cx| {
                        if view
                            .speed
                            .menu
                            .as_ref()
                            .is_some_and(|menu| menu.rows[0] == panel)
                        {
                            view.dismiss_speed_menu(window, cx);
                        }
                    }))
                    .w(px((356. * scale).round()))
                    .max_w(relative(0.94))
                    .flex()
                    .flex_col()
                    .font_family(t.font_ui)
                    .text_size(t.text_md)
                    .text_color(t.text)
                    .child(kit::panel_header(
                        "播放速度设置",
                        Some(rate_label.into()),
                        Some(kit::keycap("[ / ]", t).into_any_element()),
                        t,
                    ))
                    .child(
                        div()
                            .w_full()
                            .p(t.sp_2)
                            .flex()
                            .flex_col()
                            .gap(t.sp_1)
                            .child(step_row)
                            .child(kit::divider_h(t))
                            .child(hold_right_row)
                            .child(hold_direct_row)
                            .child(boost_rate_row)
                            .child(kit::divider_h(t))
                            .child(pitch_row),
                    )
                    .child(
                        div()
                            .w_full()
                            .flex_none()
                            .px(t.sp_3)
                            .py(t.sp_2)
                            .bg(t.bg)
                            .border_t_1()
                            .border_color(t.line)
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(t.sp_2)
                            .child(kit::keycap_hint("Backspace", "恢复 1×", t))
                            .child(done_button),
                    ),
            )
    }
}
