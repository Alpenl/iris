mod command_button;
pub(super) mod inputs;

use super::{ACCENT, Desktop, HOVER, LINE, SECONDARY, TEXT};
use crate::platform::{TITLE_HEIGHT, TITLE_INSET};
use accesskit::ActionData;
pub(super) use command_button::command_button;
use gpui::{
    AccessibleAction, Bounds, Context, KeyDownEvent, MouseButton, Orientation, Pixels, Role,
    Window, div, prelude::*, px, relative, rgb, rgba, svg,
};
use iris_app::{Action, Phase, PlaybackMode, QueueStep};
use std::{cell::Cell, rc::Rc, time::Duration};

const PLAY: &[u8] = include_bytes!("../../../../Resources/Icons/play.svg");
const PAUSE: &[u8] = include_bytes!("../../../../Resources/Icons/pause.svg");
const OPEN: &[u8] = include_bytes!("../../../../Resources/Icons/folder-open.svg");
const ENTER_FULL: &[u8] = include_bytes!("../../../../Resources/Icons/fullscreen.svg");
const EXIT_FULL: &[u8] = include_bytes!("../../../../Resources/Icons/fullscreen-exit.svg");
const SOUND: &[u8] = include_bytes!("../../../../Resources/Icons/volume.svg");
const SILENT: &[u8] = include_bytes!("../../../../Resources/Icons/volume-mute.svg");

#[derive(Clone, Copy)]
enum Button {
    Open,
    Toggle,
    Screen,
}

#[derive(Clone, Copy)]
enum Slider {
    Time,
    Volume,
}

impl Slider {
    fn set_value(self, data: Option<&ActionData>, duration: Duration) -> Option<Action> {
        let ActionData::NumericValue(value) = *data? else {
            return None;
        };
        if !value.is_finite() {
            return None;
        }
        match self {
            Self::Volume => Some(Action::Volume(value.clamp(0., 100.).round() as u8)),
            Self::Time if duration.is_zero() => None,
            Self::Time => {
                let time = Duration::try_from_secs_f64(value.max(0.)).unwrap_or(duration);
                Some(Action::Seek(time.min(duration)))
            }
        }
    }
}

fn time_label(time: Duration) -> String {
    let seconds = time.as_secs();
    if seconds < 3600 {
        format!("{:02}:{:02}", seconds / 60, seconds % 60)
    } else {
        format!(
            "{}:{:02}:{:02}",
            seconds / 3600,
            seconds / 60 % 60,
            seconds % 60
        )
    }
}

fn fraction(position: Pixels, bounds: Bounds<Pixels>) -> Option<f32> {
    let width = f32::from(bounds.size.width);
    (width > 0.).then(|| (f32::from(position - bounds.origin.x) / width).clamp(0., 1.))
}

impl Desktop {
    fn activate(&mut self, button: Button, window: &mut Window, cx: &mut Context<Self>) {
        if self.jump.is_some() {
            return;
        }
        match button {
            Button::Open => self.choose(false, window, cx),
            Button::Toggle => self.perform(Action::Toggle, cx),
            Button::Screen => window.toggle_fullscreen(),
        }
    }

    fn button(
        &self,
        button: Button,
        window: &Window,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let (id, label, icon, focus) = match button {
            Button::Open => ("open", "打开文件", OPEN, &self.open_focus),
            Button::Toggle => match self.player.phase() {
                Phase::Playing => ("transport", "暂停", PAUSE, &self.toggle_focus),
                Phase::Ended => ("transport", "重新播放", PLAY, &self.toggle_focus),
                _ => ("transport", "播放", PLAY, &self.toggle_focus),
            },
            Button::Screen if window.is_fullscreen() => {
                ("screen", "退出全屏", EXIT_FULL, &self.screen_focus)
            }
            Button::Screen => ("screen", "全屏", ENTER_FULL, &self.screen_focus),
        };
        let large = matches!(button, Button::Open)
            && matches!(self.player.phase(), Phase::Empty | Phase::Failed);
        command_button(id, label, focus, cx, move |view, window, cx| {
            view.activate(button, window, cx);
        })
        .h(px(28.))
        .min_w(px(28.))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .border_1()
        .border_color(rgba(0))
        .cursor_pointer()
        .when(large, |v| {
            v.px(px(14.))
                .h(px(36.))
                .gap(px(8.))
                .border_color(rgb(LINE))
                .bg(rgb(0x191a1d))
        })
        .hover(|s| s.bg(rgb(HOVER)))
        .focus_visible(|s| s.border_color(rgb(ACCENT)).bg(rgb(HOVER)))
        .child(svg().data(icon).size(px(16.)).text_color(rgb(TEXT)))
        .when(large, |v| v.child(label))
    }

    fn adjust(&mut self, slider: Slider, increase: bool, cx: &mut Context<Self>) {
        let action = match slider {
            Slider::Time => Action::SeekBy(if increase { 5 } else { -5 }),
            Slider::Volume => self.player.adjust_volume(if increase { 5 } else { -5 }),
        };
        self.perform(action, cx);
    }

    fn slider(&self, slider: Slider, cx: &Context<Self>) -> impl IntoElement + use<> {
        let state = self.player.state();
        let duration = state.duration.unwrap_or_default();
        let (id, label, focus, value, max, description) = match slider {
            Slider::Time => (
                "position",
                "播放进度",
                &self.time_focus,
                state.timeline_position().as_secs_f64(),
                duration.as_secs_f64(),
                if state.ended {
                    format!("已结束，最后位置 {}", time_label(state.position))
                } else {
                    time_label(state.position)
                },
            ),
            Slider::Volume => (
                "volume",
                "音量",
                &self.volume_focus,
                f64::from(state.volume),
                100.,
                format!("{}%", state.volume),
            ),
        };
        let progress = if max > 0. {
            (value / max).clamp(0., 1.) as f32
        } else {
            0.
        };
        let bounds = Rc::new(Cell::new(Bounds::<Pixels>::default()));
        let measured = bounds.clone();
        let focus = focus.clone();
        let mut element = div()
            .on_children_prepainted(move |children, _, _| {
                if let Some(track) = children.first() {
                    measured.set(*track);
                }
            })
            .id(id)
            .track_focus(&focus)
            .role(Role::Slider)
            .accessibility_id(id)
            .aria_label(label)
            // AccessKit on macOS gives string values precedence over numbers.
            // Keep the human-readable clock without hiding AXValue's range.
            .aria_description(description)
            .aria_numeric_value(value)
            .aria_min_numeric_value(0.)
            .aria_max_numeric_value(max)
            .aria_numeric_value_step(5.)
            .aria_orientation(Orientation::Horizontal)
            .h(px(18.))
            .flex()
            .items_center()
            .border_1()
            .border_color(rgba(0))
            .when(matches!(slider, Slider::Time), |v| {
                v.flex_1().min_w(px(10.))
            })
            .when(matches!(slider, Slider::Volume), |v| {
                v.w(px(74.)).flex_none()
            })
            .cursor_pointer()
            .group(id)
            .focus_visible(|s| s.border_color(rgb(ACCENT)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |view, event: &gpui::MouseDownEvent, window, cx| {
                    if let Some(progress) = fraction(event.position.x, bounds.get()) {
                        window.focus(&focus, cx);
                        match slider {
                            Slider::Time => {
                                view.perform(Action::Seek(duration.mul_f32(progress)), cx)
                            }
                            Slider::Volume => {
                                view.perform(Action::Volume((100. * progress).round() as u8), cx)
                            }
                        }
                    }
                }),
            )
            .child(
                div()
                    .w_full()
                    .h(px(4.))
                    .bg(rgb(0x51545e))
                    .group_hover(id, |s| s.h(px(6.)))
                    .child(div().h_full().w(relative(progress)).bg(rgb(
                        if matches!(slider, Slider::Time) {
                            ACCENT
                        } else {
                            SECONDARY
                        },
                    ))),
            );
        for (action, up) in [
            (AccessibleAction::Increment, true),
            (AccessibleAction::Decrement, false),
        ] {
            let weak = cx.weak_entity();
            element = element.on_a11y_action(action, move |_, _, cx| {
                let _ = weak.update(cx, |view, cx| view.adjust(slider, up, cx));
            });
        }
        let weak = cx.weak_entity();
        element.on_a11y_action(AccessibleAction::SetValue, move |data, _, cx| {
            if let Some(action) = slider.set_value(data, duration) {
                let _ = weak.update(cx, |view, cx| view.perform(action, cx));
            }
        })
    }

    fn queue_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let stroke = &event.keystroke;
        let mods = stroke.modifiers;
        if mods.control || mods.platform || mods.alt || self.player.queue_target().is_none() {
            return false;
        }
        let photo = self.player.state().still_image || self.player.phase() == Phase::Failed;
        if stroke.key == "l" && !photo {
            if !event.is_held {
                let mode = if mods.shift {
                    self.player.cycle_playback_mode()
                } else {
                    self.player.toggle_loop()
                };
                self.message = Some(match mode {
                    PlaybackMode::Pause => "播完暂停",
                    PlaybackMode::Next => "按顺序播放",
                    PlaybackMode::RepeatAll => "列表循环",
                    PlaybackMode::Loop => "单项循环",
                    PlaybackMode::Shuffle => "随机播放",
                });
                cx.notify();
            }
            return true;
        }
        if mods.shift {
            return false;
        }
        let step = match stroke.key.as_str() {
            "pageup" => QueueStep::Previous,
            "pagedown" => QueueStep::Next,
            "left" if photo && !self.inputs.focused(window) => QueueStep::Previous,
            "right" if photo && !self.inputs.focused(window) => QueueStep::Next,
            "space"
                if self.player.state().still_image
                    && !self.inputs.focused(window)
                    && !self.photo.button_focused(window)
                    && !self.screen_focus.is_focused(window)
                    && !self.open_focus.is_focused(window) =>
            {
                QueueStep::Next
            }
            _ => return false,
        };
        if !event.is_held
            && let Some(action) = self.player.step_queue(step)
        {
            self.queue_action(action, window, cx);
        }
        true
    }

    fn key(&mut self, key: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let stroke = &key.keystroke;
        let modifiers = stroke.modifiers;
        if self.jump.is_some()
            && !((modifiers.platform || modifiers.control)
                && matches!(stroke.key.as_str(), "q" | "w"))
        {
            self.jump_key(key, window, cx);
            return;
        }
        if self.queue_key(key, window, cx) {
            window.prevent_default();
            cx.stop_propagation();
            return;
        }
        let still = self.player.state().still_image;
        if (modifiers.platform || modifiers.control)
            && stroke.key == "g"
            && !modifiers.alt
            && !still
        {
            self.begin_jump(window, cx);
        } else if (modifiers.platform || modifiers.control) && stroke.key == "o" {
            self.choose(modifiers.shift, window, cx);
        } else if (modifiers.platform || modifiers.control)
            && matches!(stroke.key.as_str(), "q" | "w")
        {
            self.request_close(window, cx);
        } else if still && (modifiers.alt || !matches!(stroke.key.as_str(), "tab" | "escape")) {
            if !self.photo_key(key, window, cx) {
                return;
            }
        } else if modifiers.platform || modifiers.control || modifiers.alt {
            return;
        } else {
            let button_focused = self.inputs.focused(window)
                || [
                    &self.open_focus,
                    &self.toggle_focus,
                    &self.jump_focus,
                    &self.screen_focus,
                ]
                .iter()
                .any(|handle| handle.is_focused(window));
            match stroke.key.as_str() {
                "tab" if modifiers.shift => window.focus_prev(cx),
                "tab" => window.focus_next(cx),
                "escape" if window.is_fullscreen() => window.toggle_fullscreen(),
                "escape" => window.focus(&self.focus, cx),
                // GPUI already activates the focused button once on key-up.
                "space" if !button_focused && !key.is_held => self.perform(Action::Toggle, cx),
                "left" | "right" if self.inputs.focused(window) => {
                    self.step_input(stroke.key == "right", window, cx)
                }
                "left" | "right" if modifiers.shift && !self.volume_focus.is_focused(window) => {
                    self.perform(
                        Action::SeekBy(if stroke.key == "right" { 30 } else { -30 }),
                        cx,
                    )
                }
                "," | "." if !modifiers.shift && self.player.state().can_step_frames => self
                    .perform(
                        if stroke.key == "." {
                            Action::FrameForward
                        } else {
                            Action::FrameBack
                        },
                        cx,
                    ),
                "left" | "right" => self.adjust(
                    if self.volume_focus.is_focused(window) {
                        Slider::Volume
                    } else {
                        Slider::Time
                    },
                    stroke.key == "right",
                    cx,
                ),
                "up" | "down" => self.adjust(Slider::Volume, stroke.key == "up", cx),
                "a" if !modifiers.shift && !key.is_held => {
                    if self
                        .player
                        .state()
                        .audio
                        .is_some_and(|track| track.count > 1)
                    {
                        self.perform(Action::CycleAudio, cx);
                    } else if self.media.is_some() {
                        self.message = Some("当前媒体没有其他音轨");
                        cx.notify();
                    }
                }
                "[" | "]" | "backspace" if !modifiers.shift && !key.is_held => {
                    let target = match stroke.key.as_str() {
                        "[" => self.player.adjust_speed(-10),
                        "]" => self.player.adjust_speed(10),
                        _ => Action::SpeedPercent(100),
                    };
                    self.perform(target, cx);
                }
                _ => return,
            }
        }
        window.prevent_default();
        cx.stop_propagation();
    }
}

impl Render for Desktop {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let state = self.player.state();
        let phase = self.player.phase();
        let empty = matches!(phase, Phase::Empty | Phase::Failed);
        let active = matches!(phase, Phase::Playing | Phase::Paused | Phase::Ended);
        let still = active && state.still_image;
        let header = div()
            .flex_none()
            .h(px(TITLE_HEIGHT))
            .flex()
            .items_center()
            .gap(px(12.))
            .pl(px(TITLE_INSET))
            .pr(px(8.))
            .bg(rgb(0x101113))
            .border_b_1()
            .border_color(rgb(LINE))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap(px(12.))
                    .overflow_hidden()
                    .on_mouse_down(MouseButton::Left, |_, window, _| window.start_window_move())
                    .child("IRIS")
                    .when_some(self.mode.indicator(), |v, label| {
                        v.child(
                            div()
                                .id("launch-mode")
                                .accessibility_id("launch-mode")
                                .role(Role::Status)
                                .aria_label(label)
                                .flex_none()
                                .text_color(rgb(ACCENT))
                                .child(label),
                        )
                    })
                    .when(!self.title.is_empty(), |v| {
                        v.child(div().h(px(14.)).w(px(1.)).bg(rgb(LINE))).child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .child(self.title.clone()),
                        )
                    }),
            )
            .when(!empty, |v| v.child(self.button(Button::Open, window, cx)));
        let stage = div()
            .relative()
            .flex_1()
            .min_h_0()
            .w_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(12.))
            .overflow_hidden()
            .bg(rgb(0x000000));
        let stage = if still {
            self.photo_stage(stage, window, cx)
        } else {
            self.video.compose(stage)
        };
        let stage = stage
            .when(phase == Phase::Opening, |v| v.child("正在打开…"))
            .when_some(self.message, |v, message| {
                v.child(
                    div()
                        .id("media-status")
                        .accessibility_id("media-status")
                        .when(active, |el| {
                            el.absolute()
                                .top(px(12.))
                                .px(px(12.))
                                .py(px(6.))
                                .bg(rgba(0x101113ee))
                        })
                        .role(Role::Status)
                        .aria_label(message)
                        .text_color(rgb(SECONDARY))
                        .child(message),
                )
            })
            .when(empty, |v| v.child(self.button(Button::Open, window, cx)));
        let elapsed = time_label(state.position);
        let weak = cx.weak_entity();
        let clock =
            div()
                .id("jump-time")
                .child(elapsed.clone())
                .when_some(state.duration, |v, _| {
                    v.role(Role::Button)
                        .accessibility_id("jump-time")
                        .aria_label("跳转到指定时间")
                        .aria_value(elapsed)
                        .track_focus(&self.jump_focus)
                        .cursor_pointer()
                        .border_1()
                        .border_color(rgba(0))
                        .hover(|s| s.text_color(rgb(ACCENT)))
                        .focus_visible(|s| s.border_color(rgb(ACCENT)))
                        .on_click(cx.listener(|view, _, window, cx| view.begin_jump(window, cx)))
                        .on_a11y_action(AccessibleAction::Click, move |_, window, cx| {
                            let _ = weak.update(cx, |view, cx| view.begin_jump(window, cx));
                        })
                });
        let timeline = div()
            .h(px(20.))
            .flex_none()
            .flex()
            .items_center()
            .gap(px(10.))
            .px(px(12.))
            .text_size(px(12.))
            .border_t_1()
            .border_color(rgb(LINE))
            .child(clock)
            .when_some(state.duration, |v, total| {
                v.child(self.slider(Slider::Time, cx)).child(
                    div().text_color(rgb(SECONDARY)).child(if state.ended {
                        "已结束".to_owned()
                    } else {
                        time_label(total)
                    }),
                )
            });
        let footer = div()
            .h(px(36.))
            .flex_none()
            .flex()
            .items_center()
            .px(px(8.))
            .gap(px(8.))
            .child(self.button(Button::Toggle, window, cx))
            .when_some(state.audio.filter(|track| track.count > 1), |v, track| {
                let label = format!("音轨 {}/{}", track.ordinal, track.count);
                v.child(
                    div()
                        .id("audio-track")
                        .accessibility_id("audio-track")
                        .role(Role::Status)
                        .aria_label(label.clone())
                        .text_color(rgb(SECONDARY))
                        .child(label),
                )
            })
            .when(state.speed_percent != 100, |v| {
                let speed = format!("{:.2}×", f64::from(state.speed_percent) / 100.);
                v.child(
                    div()
                        .id("playback-rate")
                        .accessibility_id("playback-rate")
                        .role(Role::Status)
                        .aria_label(format!("播放速度 {speed}"))
                        .text_color(rgb(SECONDARY))
                        .child(speed),
                )
            })
            .child(div().flex_1())
            .child(
                svg()
                    .data(if state.volume == 0 { SILENT } else { SOUND })
                    .size(px(16.))
                    .text_color(rgb(SECONDARY)),
            )
            .child(self.slider(Slider::Volume, cx))
            .child(
                div()
                    .w(px(25.))
                    .text_color(rgb(SECONDARY))
                    .child(state.volume.to_string()),
            )
            .child(div().w(px(1.)).h(px(16.)).bg(rgb(LINE)))
            .child(self.button(Button::Screen, window, cx));
        div()
            .id("player")
            .tab_group()
            .relative()
            .track_focus(&self.focus)
            .size_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .text_size(px(13.))
            .text_color(rgb(TEXT))
            .bg(rgb(0x151619))
            .on_key_down(cx.listener(Self::key))
            .on_drop(cx.listener(Self::drop_files))
            .when(still, |v| v.on_key_up(cx.listener(Self::photo_key_up)))
            .child(
                div()
                    .id("playback-content")
                    .size_full()
                    .flex()
                    .flex_col()
                    .when(self.jump.is_some(), |body| {
                        // The scrim occludes pointer input. Exclude the same
                        // subtree from assistive navigation until focus returns.
                        body.role(Role::Group)
                            .a11y_synthetic_children(|tree| tree.parent_node().set_hidden())
                    })
                    .child(header)
                    .when_some(self.input_bar(cx), |body, bar| body.child(bar))
                    .child(stage)
                    .when(active && !still, |v| v.child(timeline).child(footer))
                    .when(still, |v| {
                        v.child(self.photo_toolbar(window, cx).child(self.button(
                            Button::Screen,
                            window,
                            cx,
                        )))
                    }),
            )
            .when_some(self.jump.as_ref(), |v, jump| {
                v.child(self.jump_overlay(jump, cx))
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accessibility_uses_absolute_seconds_and_percent_with_the_advertised_bounds() {
        let end = Duration::from_secs(10);
        let set = |kind: Slider, v| kind.set_value(Some(&ActionData::NumericValue(v)), end);
        assert_eq!(
            set(Slider::Time, 1.5),
            Some(Action::Seek(Duration::from_millis(1500)))
        );
        assert_eq!(set(Slider::Time, -1.), Some(Action::Seek(Duration::ZERO)));
        assert_eq!(set(Slider::Time, f64::MAX), Some(Action::Seek(end)));
        assert_eq!(set(Slider::Volume, 37.), Some(Action::Volume(37)));
        assert_eq!(set(Slider::Volume, 36.6), Some(Action::Volume(37)));
        assert_eq!(set(Slider::Volume, 180.), Some(Action::Volume(100)));
        for kind in [Slider::Time, Slider::Volume] {
            for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
                assert_eq!(set(kind, bad), None);
            }
            assert_eq!(kind.set_value(None, end), None);
            assert_eq!(
                kind.set_value(Some(&ActionData::Value("37".into())), end),
                None
            );
        }
        assert_eq!(
            Slider::Time.set_value(Some(&ActionData::NumericValue(1.)), Duration::ZERO),
            None
        );
    }

    #[test]
    fn slider_maps_only_the_visible_track_and_time_preserves_hours() {
        let track = Bounds::new(gpui::point(px(100.), px(0.)), gpui::size(px(200.), px(4.)));
        assert_eq!(fraction(px(20.), track), Some(0.));
        assert_eq!(fraction(px(150.), track), Some(0.25));
        assert_eq!(fraction(px(330.), track), Some(1.));
        assert_eq!(fraction(px(1.), Bounds::default()), None);
        assert_eq!(time_label(Duration::from_secs(3730)), "1:02:10");
    }
}
