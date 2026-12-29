mod command_button;

use super::{ACCENT, Desktop, HOVER, LINE, SECONDARY, TEXT};
use crate::platform::{TITLE_HEIGHT, TITLE_INSET};
use command_button::command_button;
use gpui::{
    AccessibleAction, Bounds, Context, KeyDownEvent, MouseButton, ObjectFit, Orientation, Pixels,
    Role, Window, div, img, prelude::*, px, relative, rgb, rgba, svg,
};
use iris_app::{Action, Phase};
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
            Button::Open => self.choose(window, cx),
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
        let state = self.player.state();
        let action = match slider {
            Slider::Time => {
                let delta = Duration::from_secs(5);
                Action::Seek(if increase {
                    state.position.saturating_add(delta)
                } else {
                    state.position.saturating_sub(delta)
                })
            }
            Slider::Volume => Action::Volume(if increase {
                state.volume.saturating_add(5)
            } else {
                state.volume.saturating_sub(5)
            }),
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
            .aria_value(description)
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
        element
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
        if (modifiers.platform || modifiers.control) && stroke.key == "g" && !modifiers.alt {
            self.begin_jump(window, cx);
        } else if (modifiers.platform || modifiers.control) && stroke.key == "o" {
            self.choose(window, cx);
        } else if (modifiers.platform || modifiers.control)
            && matches!(stroke.key.as_str(), "q" | "w")
        {
            self.request_close(window, cx);
        } else if modifiers.platform || modifiers.control || modifiers.alt {
            return;
        } else {
            let button_focused = [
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
                    let speed = self.player.state().speed_percent;
                    let target = match stroke.key.as_str() {
                        "[" => speed.saturating_sub(10),
                        "]" => speed.saturating_add(10),
                        _ => 100,
                    };
                    self.perform(Action::SpeedPercent(target), cx);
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
            .bg(rgb(0x000000))
            .when_some(self.frame.clone(), |v, image| {
                v.child(img(image).size_full().object_fit(ObjectFit::Contain))
            });
        #[cfg(target_os = "macos")]
        let stage = stage.when_some(
            self.surface.as_ref().and_then(|s| s.visible()),
            |v, native| {
                // This is presentation only. Keep clicks, scrolling and keyboard
                // focus in GPUI, including when the time editor covers the video.
                v.child(native.clone())
                    .child(div().absolute().size_full().occlude())
            },
        );
        let stage = stage
            .when(phase == Phase::Opening, |v| v.child("正在打开…"))
            .when_some(self.message, |v, message| {
                v.child(
                    div()
                        .id("media-status")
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
            .child(header)
            .child(stage)
            .when(active, |v| v.child(timeline).child(footer))
            .when_some(self.jump.as_ref(), |v, jump| {
                v.child(self.jump_overlay(jump, cx))
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
