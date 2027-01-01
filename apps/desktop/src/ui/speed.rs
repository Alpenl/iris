//! Per-window keyboard and menu state. Only Player changes a playback target.
use super::{
    Desktop,
    controls::{command_button, rate_label},
    kit::{self, Appearance, ButtonSize, ButtonStyle, ButtonVariant, Glyph, IconSize},
};
use gesture::{DELAY, Effect, Hold, Key, Ramp};
use gpui::{
    Context, FocusHandle, KeyDownEvent, KeyUpEvent, MouseButton, Role, SharedString, Subscription,
    Task, Window, div, prelude::*, px,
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
    /// Return whether the window must cancel a right-arrow hold. Keep the
    /// active gesture intact until cancel_speed can restore the player's rate.
    pub(super) fn apply_preferences(&mut self, prefs: &iris_data::config::Preferences) -> bool {
        self.step = STEPS
            .iter()
            .position(|&s| s == prefs.speed_step as i16)
            .unwrap_or(2);
        self.right = prefs.hold_speed != 0;
        if self.right {
            self.rate = RATES
                .iter()
                .position(|&rate| rate == prefs.hold_speed)
                .unwrap_or(0);
        }
        !self.right && matches!(self.hold, Hold::Pending(_) | Hold::Active(Key::Right))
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

    pub(super) fn clear_suppressed(&mut self) {
        self.hold.clear_suppressed();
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
            if !event.is_held && key == "right" {
                self.speed.hold.clear_suppressed();
            }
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
                let focus = match window.focused(cx) {
                    Some(focus) => focus,
                    None => {
                        window.focus(&self.focus, cx);
                        self.focus.clone()
                    }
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
        self.prepare_dock_overlay(cx);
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
            Item::Slower | Item::Faster => {
                let step = self.speed.step_points() * if item == Item::Slower { -1 } else { 1 };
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
        let named = |zh: &str, en: &str, v: &str| {
            if a.english() {
                format!("{en}, {v}")
            } else {
                format!("{zh}，{v}")
            }
        };
        let switch =
            |on: bool| a.label(if on { "开" } else { "关" }, if on { "on" } else { "off" });
        let control = |item: Item, label: String| {
            let (_, focus) = menu.rows.iter().find(|(r, _)| *r == item)?;
            let origin = focus.clone();
            let btn = command_button(item.id(), label, focus, cx, move |v, w, cx| {
                v.speed_item(item, &origin, w, cx)
            });
            Some((focus.is_focused(window), btn))
        };
        let rule = || (false, kit::menu_divider(t).into_any_element());
        let mut lines: Vec<kit::MenuLine> = Vec::new();

        let nudge = |item: Item, glyph: Glyph, label: &str| {
            let (f, b) = control(item, label.to_owned())?;
            let st = ButtonStyle::new(ButtonVariant::Secondary, ButtonSize::Md);
            let btn = kit::style_button(b.aria_value(rate_label(rate)), st, t)
                .w(px((44. * t.ui_scale.max(1.)).round()))
                .child(kit::icons::primary(glyph, IconSize::Sm, t));
            Some((f, btn))
        };
        if let Some(((sf, slower), (ff, faster))) =
            nudge(Item::Slower, Glyph::Minus, a.label("慢一点", "Slower")).zip(nudge(
                Item::Faster,
                Glyph::Plus,
                a.label("快一点", "Faster"),
            ))
        {
            let readout = kit::hstack(0.)
                .flex_1()
                .justify_center()
                .font_family(t.font_mono)
                .text_size(px((20. * t.ui_scale).round()))
                .whitespace_nowrap()
                .child(rate_label(rate));
            let line = kit::hstack(0.)
                .flex_none()
                .w_full()
                .px(px(11.))
                .py(px(8.))
                .child(slower)
                .child(readout)
                .child(faster);
            lines.push((sf || ff, line.into_any_element()));
        }

        let mut held = false;
        let common: Vec<_> = COMMON
            .into_iter()
            .filter_map(|p| {
                let label = (f64::from(p) / 100.).to_string();
                let (focused, button) = control(Item::Rate(p), format!("{label}×"))?;
                held |= focused;
                let chosen = p == rate;
                Some(
                    kit::style_segment(button.aria_selected(chosen), chosen, false, t)
                        .h(t.control_h_sm)
                        .px_0()
                        .font_family(t.font_mono)
                        .text_size(t.text_xs)
                        .text_color(if chosen { t.text } else { t.text_muted })
                        .child(label),
                )
            })
            .collect();
        lines.push((
            held,
            kit::hstack(0.)
                .flex_none()
                .w_full()
                .px(px(5.))
                .pb(px(6.))
                .children(common)
                .into_any_element(),
        ));
        lines.push(rule());

        let switch_row = |item: Item, zh: &'static str, en: &'static str, on: bool| {
            let (f, b) = control(item, named(zh, en, switch(on)))?;
            Some((
                f,
                kit::menu_switch(b, a.label(zh, en), None, on, t).into_any_element(),
            ))
        };
        let segment_row =
            |item: Item,
             a11y: String,
             title: &'static str,
             labels: &[String],
             sel: usize,
             on_pick: fn(&mut Self, usize, &mut Context<Self>)| {
                let (f, b) = control(item, a11y)?;
                let weak = cx.weak_entity();
                let opts: Vec<_> = labels
                    .iter()
                    .enumerate()
                    .map(|(i, l)| (l.as_str(), i == sel))
                    .collect();
                let pick = kit::segmented_pick(&opts, t, move |i, _, cx| {
                    _ = weak.update(cx, |v, cx| {
                        on_pick(v, i, cx);
                        cx.notify();
                    });
                })
                .flex_none()
                .w_auto()
                .font_family(t.font_mono);
                let line = kit::menu_line(b, t)
                    .py(px(3.))
                    .child(kit::ellipsis_text(title).flex_1())
                    .child(pick);
                Some((f, line.into_any_element()))
            };

        let step = format!("{:.2}×", f64::from(self.speed.step_points()) / 100.);
        let steps = STEPS.map(|p| (f64::from(p) / 100.).to_string());
        lines.extend(segment_row(
            Item::Step,
            named("倍速步长", "Speed step", &step),
            a.label("步长", "Step"),
            &steps,
            self.speed.step,
            |v, i, cx| {
                v.speed.step = i;
                v.save_preference(iris_data::config::Change::SpeedStep(STEPS[i] as u16), cx);
            },
        ));
        lines.extend(switch_row(
            Item::HoldRight,
            "长按 → 加速",
            "Hold → to speed up",
            self.speed.right,
        ));
        let (direct, bound) = (self.speed.direct, self.boost_key(a));
        let label = match &bound {
            Some(k) if a.english() => format!("Speed-up key, {k} · Edit"),
            Some(k) => format!("临时倍速键，{k} · 编辑"),
            None => named("按住 D 立即加速", "Hold D to speed up", switch(direct)),
        };
        if let Some((f, b)) = control(Item::HoldDirect, label) {
            let line = match bound {
                Some(k) => kit::menu_line(b, t)
                    .child(kit::ellipsis_text(a.label("临时倍速键", "Speed-up key")).flex_1())
                    .child(kit::menu_value(k, t))
                    .child(kit::menu_arrow(false, t)),
                None => kit::menu_switch(
                    b,
                    a.label("按住 D 立即加速", "Hold D to speed up"),
                    None,
                    direct,
                    t,
                ),
            };
            lines.push((f, line.into_any_element()));
        }
        let rates = RATES.map(|p| format!("{}×", f64::from(p) / 100.));
        lines.extend(segment_row(
            Item::Boost,
            named("临时倍速", "Speed while held", &rates[self.speed.rate]),
            a.label("临时倍速", "Speed while held"),
            &rates,
            self.speed.rate,
            |v, i, cx| {
                (v.speed.rate, v.speed.right) = (i, true);
                v.save_preference(iris_data::config::Change::HoldSpeed(RATES[i]), cx);
            },
        ));
        lines.push(rule());
        lines.extend(switch_row(
            Item::Pitch,
            "变速时保持音调",
            "Keep pitch",
            self.player.state().pitch_correction,
        ));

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
    fn a_preference_update_cannot_consume_the_restore_for_an_active_right_hold() {
        let mut speed = Speed::default();
        let now = Instant::now();
        assert_eq!(speed.hold.press(Key::Right, false, true, now), Effect::Arm);
        assert_eq!(speed.hold.timeout(now), Effect::Boost);
        let prefs = iris_data::config::Preferences {
            hold_speed: 0,
            ..Default::default()
        };
        assert!(speed.apply_preferences(&prefs));
        assert_eq!(speed.hold.release(Key::Right, now + DELAY), Effect::Restore);
    }

    #[test]
    fn disabling_the_right_arrow_cancels_its_timer_but_not_a_different_held_shortcut() {
        let mut speed = Speed::default();
        let now = Instant::now();
        let prefs = iris_data::config::Preferences {
            hold_speed: 0,
            ..Default::default()
        };
        assert_eq!(speed.hold.press(Key::Right, false, true, now), Effect::Arm);
        assert!(!speed.apply_preferences(&Default::default()));
        assert!(speed.apply_preferences(&prefs));
        speed.disarm();
        assert_eq!(speed.hold.timeout(now), Effect::Pass);
        assert_eq!(speed.hold.release(Key::Right, now), Effect::Consume);
        assert!(!speed.apply_preferences(&prefs));
        assert_eq!(
            speed.hold.press(Key::Direct, false, true, now),
            Effect::Boost
        );
        assert!(!speed.apply_preferences(&prefs));
        assert_eq!(speed.hold.release(Key::Direct, now), Effect::Restore);
    }

    #[test]
    fn every_row_has_its_own_identity() {
        let ids: std::collections::HashSet<_> = Item::all().map(Item::id).collect();
        assert_eq!(ids.len(), Item::all().count());
    }
}
