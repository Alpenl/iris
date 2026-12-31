//! Per-window keyboard and menu state. Only Player changes a playback target.
use super::{
    Desktop,
    controls::{command_button, rate_label},
    kit::{self, Appearance, ButtonSize, ButtonStyle, ButtonVariant, Glyph, IconSize},
};
use gesture::{DELAY, Effect, Hold, Key, Ramp};
use gpui::{
    Context, FocusHandle, KeyDownEvent, KeyUpEvent, MouseButton, Role, SharedString, Subscription,
    Task, Window, div, prelude::*, px, rgba,
};
use iris_app::{
    Action, Phase,
    shortcuts::{Chord, Command, Focus, Route},
};
use iris_media::Error;
use std::time::{Duration, Instant};

mod gesture;

const STEPS: [i16; 4] = [1, 5, 10, 25];
const RATES: [u16; 3] = [200, 250, 300];
/// The speeds that are one click away.
const COMMON: [u16; 7] = [50, 75, 100, 125, 150, 200, 300];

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

impl Default for Speed {
    fn default() -> Self {
        Self {
            // Matches Preferences::default(): 0.10× per press, 2.0× while held.
            step: 2,
            rate: 0,
            right: true,
            direct: false,
            hold: Hold::default(),
            ramp: Ramp::default(),
            timer: None,
            origin: None,
            retry: None,
            menu: None,
        }
    }
}

pub(super) struct Menu {
    prior: FocusHandle,
    rows: Vec<(Item, FocusHandle)>,
    scroll: kit::MenuScroll,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Item {
    Slower,
    Faster,
    Rate(u16),
    Step,
    HoldRight,
    HoldDirect,
    Boost,
    Pitch,
}

impl Item {
    /// The keyboard visits these in the order in which they are drawn.
    fn all() -> impl Iterator<Item = Self> {
        [Self::Slower, Self::Faster]
            .into_iter()
            .chain(COMMON.map(Self::Rate))
            .chain([
                Self::Step,
                Self::HoldRight,
                Self::HoldDirect,
                Self::Boost,
                Self::Pitch,
            ])
    }

    fn id(self) -> SharedString {
        match self {
            Self::Slower => "speed-slower".into(),
            Self::Faster => "speed-faster".into(),
            Self::Rate(percent) => format!("speed-to-{percent}").into(),
            Self::Step => "speed-step".into(),
            Self::HoldRight => "speed-hold-right".into(),
            Self::HoldDirect => "speed-hold-direct".into(),
            Self::Boost => "speed-rate".into(),
            Self::Pitch => "speed-pitch".into(),
        }
    }
}

impl Speed {
    pub(super) fn apply_preferences(&mut self, prefs: &iris_data::config::Preferences) {
        self.step = STEPS
            .iter()
            .position(|&s| s == prefs.speed_step as i16)
            .unwrap_or(2);
        match prefs.hold_speed {
            0 => {
                self.right = false;
                if matches!(self.hold, Hold::Pending(_) | Hold::Active(Key::Right)) {
                    self.disarm();
                }
            }
            rate => {
                self.right = true;
                self.rate = RATES.iter().position(|&r| r == rate).unwrap_or(0);
            }
        }
    }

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

    /// The two keys that change the speed, and the one that restores it.
    fn speed_step_key(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) -> bool {
        let direction = match event.keystroke.key.as_str() {
            "[" => -1,
            "]" => 1,
            "backspace" if !event.is_held => {
                self.speed.ramp = Ramp::default();
                self.perform(Action::SpeedPercent(100), cx);
                return true;
            }
            _ => return false,
        };
        let step = self.speed.step_points();
        let delta = self
            .speed
            .ramp
            .step(direction, step, event.is_held, Instant::now());
        if delta != 0 {
            self.perform(self.player.adjust_speed(delta), cx);
        }
        true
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
        if self.speed_step_key(event, cx) {
            return true;
        }
        let now = Instant::now();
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
        let rows: Vec<_> = Item::all().map(|item| (item, cx.focus_handle())).collect();
        let prior = window.focused(cx).unwrap_or_else(|| self.focus.clone());
        let current = Item::Rate(self.player.state().speed_percent);
        if let Some((_, focus)) = rows
            .iter()
            .find(|(item, _)| *item == current)
            .or(rows.first())
        {
            window.focus(focus, cx);
        }
        self.speed.menu = Some(Menu {
            prior,
            rows,
            scroll: kit::MenuScroll::default(),
        });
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
            a.label("播放速度设置", "Playback speed"),
            &self.speed_focus,
            cx,
            move |view, window, cx| view.show_speed(id, window, cx),
        )
        .aria_expanded(open)
        .when(!open, |v| {
            let tip = a.label("倍速 · 右键还原", "Speed · right-click to reset");
            v.tooltip(kit::tooltip_view(t, tip, None))
        })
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
            .aria_label(format!("{} {speed}", a.label("播放速度", "Speed")))
            .flex_none()
            .flex()
            .items_center()
            .child(
                kit::style_mono_button(button, open, false, t)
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

    /// The user's own key for holding a higher speed. Without one, `D` is free
    /// to take that role.
    fn boost_key(&self, a: Appearance) -> Option<String> {
        let scope = self.shortcut_content();
        let taken = self.keymap.customized(Command::HoldSpeedBoost, scope)
            || Chord::parse("d")
                .is_ok_and(|d| self.keymap.resolve(scope, Focus::Content, &d) != Route::Unbound);
        taken.then(|| {
            self.keymap
                .keys(Command::HoldSpeedBoost, scope)
                .into_iter()
                .next()
                .unwrap_or_else(|| a.label("未设置", "Not set").to_owned())
        })
    }

    fn speed_item(
        &mut self,
        item: Item,
        origin: &FocusHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // The handles belong to one opening of the menu.
        if !self
            .speed
            .menu
            .as_ref()
            .is_some_and(|menu| menu.rows.iter().any(|(_, focus)| focus == origin))
        {
            return;
        }
        match item {
            Item::Slower => {
                let step = self.speed.step_points();
                self.perform(self.player.adjust_speed(-step), cx);
            }
            Item::Faster => {
                let step = self.speed.step_points();
                self.perform(self.player.adjust_speed(step), cx);
            }
            Item::Rate(percent) => self.perform(Action::SpeedPercent(percent), cx),
            Item::Step => {
                self.speed.step = (self.speed.step + 1) % STEPS.len();
                let value = STEPS[self.speed.step] as u16;
                self.save_preference(iris_data::config::Change::SpeedStep(value), cx);
            }
            Item::HoldRight => {
                self.speed.right = !self.speed.right;
                let value = if self.speed.right {
                    RATES[self.speed.rate]
                } else {
                    0
                };
                self.save_preference(iris_data::config::Change::HoldSpeed(value), cx);
            }
            Item::HoldDirect if self.boost_key(self.appearance).is_some() => {
                self.dismiss_speed_menu(window, cx);
                self.edit_speed_binding(window, cx);
            }
            Item::HoldDirect => self.speed.direct = !self.speed.direct,
            Item::Boost => {
                self.speed.rate = (self.speed.rate + 1) % RATES.len();
                self.speed.right = true;
                let value = RATES[self.speed.rate];
                self.save_preference(iris_data::config::Change::HoldSpeed(value), cx);
            }
            Item::Pitch => self.perform(
                Action::PitchCorrection(!self.player.state().pitch_correction),
                cx,
            ),
        }
        cx.notify();
    }

    pub(super) fn speed_menu_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(menu) = &self.speed.menu else { return };
        let key = &event.keystroke;
        if key.key == "escape" {
            self.dismiss_speed_menu(window, cx);
        } else {
            let rows: Vec<_> = menu.rows.iter().map(|(_, focus)| focus).collect();
            let moved = kit::menu_step(&rows, key, window, cx);
            if !moved && (key.modifiers.modified() || !self.speed_step_key(event, cx)) {
                return;
            }
            cx.notify();
        }
        window.prevent_default();
        cx.stop_propagation();
    }

    pub(super) fn speed_overlay(
        &self,
        window: &Window,
        cx: &Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        let menu = self.speed.menu.as_ref()?;
        let a = self.workspace_appearance(cx);
        let t = a.tokens();
        let rate = self.player.state().speed_percent;
        let named = |zh: &str, en: &str, value: &str| {
            if a.english() {
                format!("{en}, {value}")
            } else {
                format!("{zh}，{value}")
            }
        };
        let switch = |on: bool| {
            if on {
                a.label("开", "on")
            } else {
                a.label("关", "off")
            }
        };
        let control = |item: Item, label: String| {
            let (_, focus) = menu.rows.iter().find(|(row, _)| *row == item)?;
            let origin = focus.clone();
            let button = command_button(item.id(), label, focus, cx, move |view, window, cx| {
                view.speed_item(item, &origin, window, cx)
            });
            Some((focus.is_focused(window), button))
        };
        let rule = || (false, kit::menu_divider(t).into_any_element());
        let mut lines: Vec<kit::MenuLine> = Vec::new();

        let nudge = |item: Item, glyph: Glyph, label: &str| {
            control(item, label.to_owned()).map(|(focused, button)| {
                let button = kit::style_button(
                    button.aria_value(rate_label(rate)),
                    ButtonStyle::new(ButtonVariant::Secondary, ButtonSize::Md),
                    t,
                )
                .w(px((44. * t.ui_scale.max(1.)).round()))
                .child(kit::icons::primary(glyph, IconSize::Sm, t));
                (focused, button)
            })
        };
        if let Some(((slower_focused, slower), (faster_focused, faster))) =
            nudge(Item::Slower, Glyph::Minus, a.label("慢一点", "Slower")).zip(nudge(
                Item::Faster,
                Glyph::Plus,
                a.label("快一点", "Faster"),
            ))
        {
            let line = div()
                .flex_none()
                .w_full()
                .px(px(11.))
                .py(px(8.))
                .flex()
                .items_center()
                .child(slower)
                .child(
                    div()
                        .flex_1()
                        .flex()
                        .justify_center()
                        .font_family(t.font_mono)
                        .text_size(px((20. * t.ui_scale).round()))
                        .whitespace_nowrap()
                        .child(rate_label(rate)),
                )
                .child(faster);
            lines.push((slower_focused || faster_focused, line.into_any_element()));
        }

        let mut held = false;
        let common: Vec<_> = COMMON
            .into_iter()
            .filter_map(|percent| {
                let label = (f64::from(percent) / 100.).to_string();
                let (focused, button) = control(Item::Rate(percent), format!("{label}×"))?;
                held |= focused;
                let chosen = percent == rate;
                Some(
                    button
                        .aria_selected(chosen)
                        .flex_1()
                        .h(t.control_h_sm)
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(t.r_sm)
                        .border_1()
                        .border_color(rgba(0))
                        .cursor_pointer()
                        .font_family(t.font_mono)
                        .text_size(t.text_xs)
                        .text_color(if chosen { t.text } else { t.text_muted })
                        .when(chosen, |v| v.bg(t.selected))
                        .when(!chosen, |v| {
                            v.hover(move |s| s.bg(t.hover).text_color(t.text))
                        })
                        .focus_visible(move |s| s.border_color(t.accent))
                        .child(label),
                )
            })
            .collect();
        let common = div()
            .flex_none()
            .w_full()
            .px(px(5.))
            .pb(px(6.))
            .flex()
            .children(common);
        lines.push((held, common.into_any_element()));
        lines.push(rule());

        let weak = cx.weak_entity();
        let step = format!("{:.2}×", f64::from(self.speed.step_points()) / 100.);
        let steps = STEPS.map(|points| (f64::from(points) / 100.).to_string());
        lines.extend(
            control(Item::Step, named("倍速步长", "Speed step", &step)).map(|(focused, button)| {
                let weak = weak.clone();
                let options: Vec<_> = steps
                    .iter()
                    .enumerate()
                    .map(|(index, label)| (label.as_str(), index == self.speed.step))
                    .collect();
                let line = kit::menu_line(button, t)
                    .py(px(3.))
                    .child(kit::ellipsis_text(a.label("步长", "Step")).flex_1())
                    .child(
                        kit::segmented_pick(&options, t, move |index, _, cx| {
                            let _ = weak.update(cx, |view, cx| {
                                view.speed.step = index;
                                let value = STEPS[index] as u16;
                                view.save_preference(
                                    iris_data::config::Change::SpeedStep(value),
                                    cx,
                                );
                                cx.notify();
                            });
                        })
                        .flex_none()
                        .w_auto()
                        .font_family(t.font_mono),
                    );
                (focused, line.into_any_element())
            }),
        );

        let right = self.speed.right;
        lines.extend(
            control(
                Item::HoldRight,
                named("长按 → 加速", "Hold → to speed up", switch(right)),
            )
            .map(|(focused, button)| {
                let title = a.label("长按 → 加速", "Hold → to speed up");
                let line = kit::menu_switch(button, title, None, right, t);
                (focused, line.into_any_element())
            }),
        );
        let direct = self.speed.direct;
        let bound = self.boost_key(a);
        let label = match &bound {
            Some(key) if a.english() => format!("Speed-up key, {key} · Edit"),
            Some(key) => format!("临时倍速键，{key} · 编辑"),
            None => named("按住 D 立即加速", "Hold D to speed up", switch(direct)),
        };
        lines.extend(control(Item::HoldDirect, label).map(|(focused, button)| {
            let line = match bound {
                Some(key) => kit::menu_line(button, t)
                    .child(kit::ellipsis_text(a.label("临时倍速键", "Speed-up key")).flex_1())
                    .child(kit::menu_value(key, t))
                    .child(kit::menu_arrow(false, t)),
                None => {
                    let title = a.label("按住 D 立即加速", "Hold D to speed up");
                    kit::menu_switch(button, title, None, direct, t)
                }
            };
            (focused, line.into_any_element())
        }));
        let rates = RATES.map(|percent| format!("{}×", f64::from(percent) / 100.));
        lines.extend(
            control(
                Item::Boost,
                named("临时倍速", "Speed while held", &rates[self.speed.rate]),
            )
            .map(|(focused, button)| {
                let options: Vec<_> = rates
                    .iter()
                    .enumerate()
                    .map(|(index, label)| (label.as_str(), index == self.speed.rate))
                    .collect();
                let line = kit::menu_line(button, t)
                    .py(px(3.))
                    .child(kit::ellipsis_text(a.label("临时倍速", "Speed while held")).flex_1())
                    .child(
                        kit::segmented_pick(&options, t, move |index, _, cx| {
                            let _ = weak.update(cx, |view, cx| {
                                view.speed.rate = index;
                                view.speed.right = true;
                                let value = RATES[index];
                                view.save_preference(
                                    iris_data::config::Change::HoldSpeed(value),
                                    cx,
                                );
                                cx.notify();
                            });
                        })
                        .flex_none()
                        .w_auto()
                        .font_family(t.font_mono),
                    );
                (focused, line.into_any_element())
            }),
        );
        lines.push(rule());

        let pitch = self.player.state().pitch_correction;
        lines.extend(
            control(
                Item::Pitch,
                named("变速时保持音调", "Keep pitch", switch(pitch)),
            )
            .map(|(focused, button)| {
                let title = a.label("变速时保持音调", "Keep pitch");
                let line = kit::menu_switch(button, title, None, pitch, t);
                (focused, line.into_any_element())
            }),
        );

        Some(self.dock_menu(
            ["speed-panel", a.label("播放速度设置", "Playback speed")],
            &menu.scroll,
            lines,
            Self::dismiss_speed_menu,
            window,
            cx,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_defaults_are_a_tenth_per_press_and_two_times_while_held() {
        let speed = Speed::default();
        assert_eq!(speed.step_points(), 10);
        assert_eq!(RATES[speed.rate], 200);
        assert!(speed.right && !speed.direct);

        let mut prefs = iris_data::config::Preferences {
            speed_step: 25,
            hold_speed: 0,
            ..Default::default()
        };
        let mut custom = Speed::default();
        custom.apply_preferences(&prefs);
        assert_eq!(custom.step_points(), 25);
        assert!(!custom.right);

        prefs.hold_speed = 300;
        custom.apply_preferences(&prefs);
        assert!(custom.right);
        assert_eq!(RATES[custom.rate], 300);
    }

    #[test]
    fn every_row_has_its_own_identity() {
        let ids: std::collections::HashSet<_> = Item::all().map(Item::id).collect();
        assert_eq!(ids.len(), Item::all().count());
    }
}
