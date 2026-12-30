mod audio;
mod chapters;
pub(super) mod inputs;
mod timeline;

pub(super) use super::kit::command_button;
pub(super) use audio::AudioControls;
pub(super) use timeline::Timeline;

use super::{ACCENT, Desktop, HOVER, LINE, SECONDARY, TEXT, kit};
use accesskit::ActionData;
use gpui::{
    AccessibleAction, Bounds, Context, KeyDownEvent, MouseButton, Orientation, Pixels, Role,
    Window, div, prelude::*, px, rgb, rgba,
};
use iris_app::{Action, LoadId, Phase, PlaybackMode, QueueStep, shortcuts::Focus};
use std::{cell::Cell, rc::Rc, time::Duration};

const PLAY: &[u8] = include_bytes!("../../../../Resources/Icons/play.svg");
const PAUSE: &[u8] = include_bytes!("../../../../Resources/Icons/pause.svg");
const ENTER_FULL: &[u8] = include_bytes!("../../../../Resources/Icons/fullscreen.svg");
const EXIT_FULL: &[u8] = include_bytes!("../../../../Resources/Icons/fullscreen-exit.svg");
const AUDIO: &[u8] = include_bytes!("../../../../Resources/Icons/audio.svg");
const SOUND: &[u8] = include_bytes!("../../../../Resources/Icons/volume.svg");
const SILENT: &[u8] = include_bytes!("../../../../Resources/Icons/volume-mute.svg");

#[derive(Clone, Copy)]
enum Button {
    Toggle,
    Audio,
    Mute,
    Screen,
}

#[derive(Clone, Copy)]
enum Slider {
    Time,
    Volume,
}

impl Slider {
    fn set_value(
        self,
        data: Option<&ActionData>,
        duration: Duration,
        volume_limit: u8,
    ) -> Option<Action> {
        let ActionData::NumericValue(value) = *data? else {
            return None;
        };
        if !value.is_finite() {
            return None;
        }
        match self {
            Self::Volume => Some(Action::Volume(
                value.clamp(0., f64::from(volume_limit)).round() as u8,
            )),
            Self::Time if duration.is_zero() => None,
            Self::Time => {
                let time = Duration::try_from_secs_f64(value.max(0.)).unwrap_or(duration);
                Some(Action::Seek(time.min(duration)))
            }
        }
    }
}

fn live_clock(a: super::kit::Appearance, elapsed: &str) -> gpui::Stateful<gpui::Div> {
    let caption = format!("{}  {elapsed}", a.label("直播", "Live"));
    div()
        .id("live-elapsed")
        .font_family(a.mono())
        .accessibility_id("live-elapsed")
        .role(Role::Label)
        // AccessKit maps Role::Label's platform name (UIA Name, AT-SPI name,
        // macOS AXValue) from `value`, ignoring `label`.
        .aria_value(caption.clone())
        .child(caption)
}

pub(super) fn time_label(time: Duration) -> String {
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

pub(super) fn fraction(position: Pixels, bounds: Bounds<Pixels>) -> Option<f32> {
    let width = f32::from(bounds.size.width);
    let offset = f32::from(position - bounds.origin.x);
    (width.is_finite() && width > 0. && offset.is_finite()).then(|| (offset / width).clamp(0., 1.))
}

impl Desktop {
    pub(super) fn progress_drag(&self) -> bool {
        self.timeline.pressing()
    }

    fn activate(&mut self, button: Button, window: &mut Window, cx: &mut Context<Self>) {
        if self.hide_chrome(window)
            || self.modal_open()
            || self.choosing
            || self.player.phase() == Phase::Closed
        {
            return;
        }
        self.gallery.cancel_drag(cx);
        match button {
            Button::Toggle => self.perform(Action::Toggle, cx),
            Button::Audio => self.show_audio(window, cx),
            Button::Mute => self.perform(self.player.toggle_mute(), cx),
            Button::Screen => self.toggle_display(window, cx),
        }
    }

    fn button(
        &self,
        button: Button,
        window: &Window,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let a = self.workspace_appearance(cx);
        let (id, label, icon, focus) = match button {
            Button::Toggle if self.player.state().can_toggle_animation() => {
                let (label, icon) = if self.player.state().paused {
                    (a.label("播放动图", "Play animation"), PLAY)
                } else {
                    (a.label("暂停动图", "Pause animation"), PAUSE)
                };
                ("photo-animation", label, icon, &self.toggle_focus)
            }
            Button::Toggle => match self.player.phase() {
                Phase::Playing => (
                    "transport",
                    a.label("暂停", "Pause"),
                    PAUSE,
                    &self.toggle_focus,
                ),
                Phase::Ended => (
                    "transport",
                    a.label("重新播放", "Replay"),
                    PLAY,
                    &self.toggle_focus,
                ),
                _ => (
                    "transport",
                    a.label("播放", "Play"),
                    PLAY,
                    &self.toggle_focus,
                ),
            },
            Button::Audio => (
                "audio-settings",
                a.label("音轨与音画同步", "Audio tracks and sync"),
                AUDIO,
                &self.audio_controls.settings,
            ),
            Button::Mute if self.player.state().silent() => (
                "mute",
                a.label("取消静音", "Unmute"),
                SILENT,
                &self.audio_controls.mute,
            ),
            Button::Mute => (
                "mute",
                a.label("静音", "Mute"),
                SOUND,
                &self.audio_controls.mute,
            ),
            Button::Screen if window.is_fullscreen() => (
                "screen",
                a.label("退出全屏", "Exit fullscreen"),
                EXIT_FULL,
                &self.screen_focus,
            ),
            Button::Screen => (
                "screen",
                a.label("全屏", "Fullscreen"),
                ENTER_FULL,
                &self.screen_focus,
            ),
        };
        let owner = self.media.as_ref().map(|media| media.id());
        let button_el = command_button(id, label, focus, cx, move |view, window, cx| {
            if !matches!(button, Button::Toggle | Button::Mute | Button::Audio)
                || owner.is_some_and(|id| view.player.is_current(id))
            {
                view.activate(button, window, cx);
            }
        })
        .when(matches!(button, Button::Audio), |el| {
            el.aria_expanded(self.audio_controls.is_open())
        });
        kit::icon(a, button_el, icon, kit::Icon::Plain)
    }

    fn adjust(&mut self, slider: Slider, increase: bool, cx: &mut Context<Self>) {
        let action = match slider {
            Slider::Time => Action::SeekBy(if increase { 5 } else { -5 }),
            Slider::Volume => self.player.adjust_volume(if increase { 5 } else { -5 }),
        };
        self.perform(action, cx);
    }

    fn slider(&self, slider: Slider, cx: &Context<Self>) -> impl IntoElement + use<> {
        let a = self.workspace_appearance(cx);
        let state = self.player.state();
        let duration = state.duration.unwrap_or_default();
        let (id, label, focus, value, max, mut description) = match slider {
            Slider::Time => (
                "position",
                a.label("播放进度", "Playback position"),
                &self.timeline.focus,
                state.timeline_position().as_secs_f64(),
                duration.as_secs_f64(),
                if state.ended {
                    format!(
                        "{} {}{} {}",
                        a.label("已结束，最后位置", "Ended. Last position"),
                        time_label(state.position),
                        a.label("，总时长", ", total duration"),
                        time_label(duration)
                    )
                } else {
                    format!("{} / {}", time_label(state.position), time_label(duration))
                },
            ),
            Slider::Volume => (
                "volume",
                a.label("音量", "Volume"),
                &self.volume_focus,
                f64::from(state.volume),
                f64::from(state.volume_limit()),
                if state.muted {
                    format!("{} {}%", a.label("已静音", "Muted"), state.volume)
                } else {
                    format!("{}%", state.volume)
                },
            ),
        };
        if matches!(slider, Slider::Time) {
            description
                .push_str(a.label("。按住 Shift 拖动精调", ". Shift-drag for fine adjustment"));
            if self.current_progress().is_some() {
                description.push_str(a.label(
                    "，右键标记当前播放位置",
                    ". Right-click to mark the current position",
                ));
            }
        }
        let progress = if matches!(slider, Slider::Volume) {
            if state.muted {
                0.
            } else {
                audio::volume_fraction(state.volume, state.volume_limit())
            }
        } else if max > 0. {
            (value / max).clamp(0., 1.) as f32
        } else {
            0.
        };
        let range = self.timeline_range();
        let owner = self.media.as_ref().map(|media| media.id());
        let volume_limit = state.volume_limit();
        let available = move |view: &Self| match slider {
            Slider::Time => range.is_some() && range == view.timeline_range(),
            Slider::Volume => {
                !view.modal_open()
                    && !view.choosing
                    && owner.is_some_and(|id| view.player.is_current(id))
                    && view.player.state().volume_limit() == volume_limit
            }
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
            .aria_numeric_value_step(match slider {
                Slider::Time => self.seek_step(cx),
                Slider::Volume => 5.,
            })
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
            .focus_visible(|s| s.border_color(rgb(a.colors().accent)));
        element = match slider {
            Slider::Time => element
                .when_some(range, |element, range| {
                    self.timeline_events(element, range, bounds, cx)
                })
                .child(
                    self.timeline_track(progress, state, cx)
                        .children(chapters::markers(state)),
                ),
            Slider::Volume => element
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |view, event: &gpui::MouseDownEvent, window, cx| {
                        if available(view)
                            && let Some(progress) = fraction(event.position.x, bounds.get())
                        {
                            window.focus(&focus, cx);
                            view.perform(
                                Action::Volume(audio::volume_at(progress, volume_limit)),
                                cx,
                            )
                        }
                    }),
                )
                .child(kit::track(a, id, progress, false)),
        };
        for (action, up) in [
            (AccessibleAction::Increment, true),
            (AccessibleAction::Decrement, false),
        ] {
            let weak = cx.weak_entity();
            element = element.on_a11y_action(action, move |_, _, cx| {
                let _ = weak.update(cx, |view, cx| {
                    if available(view) {
                        view.adjust(slider, up, cx);
                    }
                });
            });
        }
        let weak = cx.weak_entity();
        element.on_a11y_action(AccessibleAction::SetValue, move |data, _, cx| {
            if let Some(action) = slider.set_value(data, duration, volume_limit) {
                let _ = weak.update(cx, |view, cx| {
                    if available(view) {
                        view.perform(action, cx);
                    }
                });
            }
        })
    }

    fn queue_key(
        &mut self,
        event: &KeyDownEvent,
        focus: Focus,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let stroke = &event.keystroke;
        let mods = stroke.modifiers;
        if mods.control || mods.platform || mods.alt {
            return false;
        }
        // PhotoAdvance ends the slideshow before addressing an animation.
        if !mods.shift
            && stroke.key == "space"
            && focus == Focus::Content
            && self.gallery.slideshow_active()
        {
            if !event.is_held {
                self.stop_slideshow(window, cx);
            }
            return true;
        }
        // This is the resolved PhotoAdvance control, including remapped
        // bindings. The animation clock also works for a single loose file.
        if !mods.shift
            && stroke.key == "space"
            && focus == Focus::Content
            && self.player.state().can_toggle_animation()
        {
            if !event.is_held {
                self.perform(Action::Toggle, cx);
            }
            return true;
        }
        if self.player.queue_target().is_none() {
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
            "left" if photo && focus != Focus::InputList => QueueStep::Previous,
            "right" if photo && focus != Focus::InputList => QueueStep::Next,
            "space" if self.player.state().still_image && focus == Focus::Content => {
                QueueStep::Next
            }
            _ => return false,
        };
        if !event.is_held {
            if self.step_slideshow(step, window, cx) {
                return true;
            }
            self.checkpoint_progress(cx);
            if let Some(action) = self.player.step_queue(step) {
                self.queue_action(action, window, cx);
            }
        }
        true
    }

    pub(super) fn key(
        &mut self,
        owner: Option<LoadId>,
        key: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.transport_key(key, window, cx) {
            return;
        }
        if self.palette.is_some() {
            self.palette_key(key, window, cx);
            return;
        }
        let stroke = &key.keystroke;
        let modifiers = stroke.modifiers;
        let closing = modifiers == gpui::Modifiers::secondary_key(cx)
            && matches!(stroke.key.as_str(), "q" | "w");
        if !closing && self.player.phase() == Phase::Closed {
            return;
        }
        if !closing {
            if self.viewer_picker.is_some() {
                self.viewer_picker_key(key, window, cx);
                return;
            }
            if self.document.is_some() {
                self.document_key(key, window, cx);
                return;
            }
            if self.sources.is_some() {
                self.sources_key(key, window, cx);
                return;
            }
            if self.culling.is_open() {
                self.culling_key(key, window, cx);
                return;
            }
            if self.study.is_open() {
                self.study_key(key, window, cx);
                return;
            }
            if self.marker_panel_open() {
                self.marker_panel_key(key, window, cx);
                return;
            }
            if self.details.is_open() {
                self.details_key(key, window, cx);
                return;
            }
            if self.plugins.is_some() {
                self.plugins_key(key, window, cx);
                return;
            }
            if self.feedback.is_some() {
                self.feedback_key(key, window, cx);
                return;
            }
            if self.feed.is_some() {
                self.feed_key(key, window, cx);
                return;
            }
            if self.jump.is_some() {
                self.jump_key(key, window, cx);
                return;
            }
            if self.speed.menu.is_some() {
                self.speed_menu_key(key, window, cx);
                return;
            }
            if self.subtitles.is_open() {
                self.subtitle_key(key, window, cx);
                return;
            }
            if self.audio_output.is_open() {
                self.output_key(key, window, cx);
                return;
            }
            if self.audio_controls.is_open() {
                self.audio_panel_key(key, window, cx);
                return;
            }
            if self.choosing {
                return;
            }
            if stroke.key == "f6" {
                self.window_activity(window, cx);
            }
            if self.gallery_key(key, window, cx) {
                return;
            }
            self.gallery.cancel_drag(cx);
        }
        let focus = if self.inputs.focused(window) {
            Focus::InputList
        } else if self.gallery.focused(window) {
            // The highlighted gallery item may differ from the playing photo.
            // Even a rebound destructive command must stay out of this scope.
            Focus::Workspace
        } else if self.timeline.focus.is_focused(window) {
            Focus::Timeline
        } else if self.volume_focus.is_focused(window) {
            Focus::Volume
        } else if self.focus.is_focused(window) || window.focused(cx).is_none() {
            Focus::Content
        } else {
            // The remaining mounted controls own their activation keys,
            // including the load-local chapter buttons.
            Focus::Button
        };
        if stroke.key == "delete" && focus != Focus::Content {
            window.prevent_default();
            cx.stop_propagation();
            return;
        }
        let routed;
        let key = if closing {
            key
        } else {
            let Some(mapped) = self.shortcut_down(owner, focus, key, window, cx) else {
                return;
            };
            routed = mapped;
            &routed
        };
        let stroke = &key.keystroke;
        let modifiers = stroke.modifiers;
        if self.window_key(owner, key, window, cx)
            || self.chapter_key(owner, key, window, cx)
            || self.queue_key(key, focus, window, cx)
        {
            window.prevent_default();
            cx.stop_propagation();
            return;
        }
        let still = self.player.state().still_image;
        if closing {
            // Holding W while the next window regains focus must not close it.
            if !key.is_held {
                if stroke.key == "q" {
                    self.request_quit(window, cx);
                } else {
                    self.request_close(window, cx);
                }
            }
        } else if modifiers.platform || modifiers.control {
            return;
        } else if !modifiers.alt
            && matches!(stroke.key.as_str(), "left" | "right")
            && self.inputs.focused(window)
        {
            self.step_input(stroke.key == "right", window, cx);
        } else if still && (modifiers.alt || !matches!(stroke.key.as_str(), "tab" | "escape")) {
            if !self.photo_key(key, window, cx) {
                return;
            }
        } else if modifiers.alt {
            if !self.audio_shortcut(key, window, cx) {
                return;
            }
        } else if !modifiers.function
            && self.video.layout().is_some()
            && let Some(action) = super::video::shortcut(&stroke.key, modifiers.shift, key.is_held)
        {
            self.perform(action, cx);
        } else {
            match stroke.key.as_str() {
                _ if !still && self.speed_key(key, window, cx) => {}
                "escape" if self.timeline.pressing() => self.cancel_preview(cx),
                "escape" if self.speed.is_holding() => self.cancel_speed(cx),
                "tab" if modifiers.shift => window.focus_prev(cx),
                "tab" => window.focus_next(cx),
                "escape" if self.gallery.slideshow_active() => self.stop_slideshow(window, cx),
                "escape" if window.is_fullscreen() => self.toggle_display(window, cx),
                "escape" => window.focus(&self.focus, cx),
                "home" | "end" if self.timeline.focus.is_focused(window) && !key.is_held => {
                    if let Some(range) = self.timeline_range() {
                        let ratio = if stroke.key == "home" { 0. } else { 1. };
                        self.perform(Action::Seek(range.at(ratio)), cx);
                    }
                }
                "left" | "right" if modifiers.shift && !self.volume_focus.is_focused(window) => {
                    self.perform(
                        Action::SeekBy(if stroke.key == "right" { 30 } else { -30 }),
                        cx,
                    )
                }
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
                _ => return,
            }
        }
        window.prevent_default();
        cx.stop_propagation();
    }
    pub(super) fn handle_drop_files(
        &mut self,
        files: &gpui::ExternalPaths,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.drop_files(files, window, cx);
    }

    pub(super) fn render_input_bar(&self, cx: &Context<Self>) -> Option<gpui::Div> {
        self.input_bar(cx)
    }

    pub(super) fn render_audio_overlay(
        &self,
        cx: &Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        self.audio_overlay(cx)
    }

    pub(super) fn render_playback_dock(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let state = self.player.state();
        let a = self.workspace_appearance(cx);
        let m = a.metrics();
        let p = a.colors();
        let width = f32::from(window.viewport_size().width);
        let narrow = kit::compact(width, a);
        let elapsed = time_label(state.position);
        let range = self.timeline_range();
        let jump = move |view: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
            if range.is_some() && view.timeline_range() == range {
                view.begin_jump(window, cx);
            }
        };
        let weak = cx.weak_entity();
        let live = self.live_playback();
        let clock = if live {
            live_clock(a, &elapsed)
        } else {
            div()
                .id("jump-time")
                .font_family(a.mono())
                .child(elapsed.clone())
                .when_some(state.duration, |v, _| {
                    v.role(Role::Button)
                        .accessibility_id("jump-time")
                        .aria_label(a.label("跳转到指定时间", "Jump to time"))
                        .aria_value(elapsed)
                        .track_focus(&self.timeline.jump)
                        .cursor_pointer()
                        .border_1()
                        .border_color(rgba(0))
                        .hover(|s| s.text_color(rgb(p.accent)))
                        .focus_visible(|s| s.border_color(rgb(p.accent)))
                        .on_click(cx.listener(move |view, _, window, cx| jump(view, window, cx)))
                        .on_a11y_action(AccessibleAction::Click, move |_, window, cx| {
                            let _ = weak.update(cx, |view, cx| jump(view, window, cx));
                        })
                })
        };
        let navigation = self.chapter_bar(window, cx);
        let timeline = div()
            .id(&self.timeline.focus)
            .h(px(super::TIMELINE_HEIGHT))
            .flex_none()
            .flex()
            .items_center()
            .gap(px(10.))
            .px(px(12.))
            .text_size(px(m.small))
            .border_t_1()
            .border_color(rgb(p.line))
            .child(clock)
            .when_some(state.duration, |v, total| {
                v.child(self.slider(Slider::Time, cx)).child(
                    div()
                        .text_color(rgb(p.muted))
                        .font_family(a.mono())
                        .child(if state.ended {
                            format!("{} · {}", a.label("已结束", "Ended"), time_label(total))
                        } else {
                            time_label(total)
                        }),
                )
            })
            .when_some(navigation, |v, bar| v.child(bar));
        // A new load gets a new speed handle. Scope the entire transport subtree
        // to it so retained system actions cannot affect a replacement item.
        let footer = div()
            .id(&self.speed_focus)
            .h(px(super::TRANSPORT_HEIGHT))
            .flex_none()
            .flex()
            .items_center()
            .px(px(8.))
            .gap(px(if narrow { 4. } else { 8. }))
            .child(self.button(Button::Toggle, window, cx))
            .when_some(
                state.audio.filter(|track| !narrow && track.count > 1),
                |v, track| {
                    let label = format!(
                        "{} {}/{}",
                        a.label("音轨", "Track"),
                        track.ordinal,
                        track.count
                    );
                    v.child(
                        div()
                            .id("audio-track")
                            .accessibility_id("audio-track")
                            .role(Role::Status)
                            .aria_label(label.clone())
                            .text_color(rgb(p.muted))
                            .child(label),
                    )
                },
            )
            .child(self.speed_button(cx))
            .when(!narrow && state.audio_delay_ms != 0, |v| {
                let delay = audio::delay_label(state.audio_delay_ms);
                v.child(
                    div()
                        .id("sync-offset")
                        .role(Role::Status)
                        .aria_label(format!("{} {delay}", a.label("音画同步", "Audio sync")))
                        .text_color(rgb(p.muted))
                        .child(delay),
                )
            })
            .child(div().flex_1())
            .child(self.subtitle_button(cx))
            .child(self.output_button(cx))
            .child(self.button(Button::Audio, window, cx))
            .child(self.button(Button::Mute, window, cx))
            .child(self.slider(Slider::Volume, cx))
            .when(m.text <= 13. || width >= 480., |v| {
                v.child(
                    div()
                        .w(px((m.text * 2.).max(25.)))
                        .font_family(a.mono())
                        .text_color(rgb(p.muted))
                        .child(state.volume.to_string()),
                )
                .child(div().w(px(1.)).h(px(16.)).bg(rgb(p.line)))
            })
            .child(self.button(Button::Screen, window, cx));
        div()
            .flex_none()
            .flex()
            .flex_col()
            .bg(rgb(p.panel))
            .child(timeline)
            .child(footer)
    }

    pub(super) fn render_photo_dock(
        &self,
        window: &Window,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let state = self.player.state();
        self.photo_toolbar(window, cx)
            .when(state.can_toggle_animation(), |toolbar| {
                toolbar.child(self.button(Button::Toggle, window, cx))
            })
            .child(self.button(Button::Screen, window, cx))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accessibility_uses_absolute_seconds_and_percent_with_the_advertised_bounds() {
        let end = Duration::from_secs(10);
        let set = |kind: Slider, v| kind.set_value(Some(&ActionData::NumericValue(v)), end, 100);
        assert_eq!(
            set(Slider::Time, 1.5),
            Some(Action::Seek(Duration::from_millis(1500)))
        );
        assert_eq!(set(Slider::Time, -1.), Some(Action::Seek(Duration::ZERO)));
        assert_eq!(set(Slider::Time, f64::MAX), Some(Action::Seek(end)));
        assert_eq!(set(Slider::Volume, 37.), Some(Action::Volume(37)));
        assert_eq!(set(Slider::Volume, 36.6), Some(Action::Volume(37)));
        assert_eq!(set(Slider::Volume, 180.), Some(Action::Volume(100)));
        assert_eq!(
            Slider::Volume.set_value(Some(&ActionData::NumericValue(180.)), end, 200),
            Some(Action::Volume(180))
        );
        assert_eq!(
            Slider::Volume.set_value(Some(&ActionData::NumericValue(220.)), end, 200),
            Some(Action::Volume(200))
        );
        for kind in [Slider::Time, Slider::Volume] {
            for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
                assert_eq!(set(kind, bad), None);
            }
            assert_eq!(kind.set_value(None, end, 100), None);
            assert_eq!(
                kind.set_value(Some(&ActionData::Value("37".into())), end, 100),
                None
            );
        }
        assert_eq!(
            Slider::Time.set_value(Some(&ActionData::NumericValue(1.)), Duration::ZERO, 100),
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
        assert_eq!(fraction(px(f32::NAN), track), None);
        assert_eq!(fraction(px(f32::INFINITY), track), None);
        let mut invalid = track;
        invalid.size.width = px(f32::INFINITY);
        assert_eq!(fraction(px(150.), invalid), None);
        assert_eq!(time_label(Duration::from_secs(3730)), "1:02:10");
    }

    #[test]
    fn live_clock_exposes_elapsed_text_through_accesskit_value_for_role_label() {
        use crate::ui::kit::{Appearance, Change};
        use gpui::Element;

        let zh = Appearance::default();
        let mut en = Appearance::default();
        assert!(en.apply(Change::Language));

        for (appearance, expected) in [(zh, "直播  00:05"), (en, "Live  00:05")] {
            let element = live_clock(appearance, &time_label(Duration::from_secs(5)));
            let role = element.a11y_role().expect("live-elapsed role");
            assert_eq!(role, Role::Label);
            let mut node = accesskit::Node::new(role);
            element.write_a11y_info(&mut node);
            assert_eq!(node.author_id(), Some("live-elapsed"));
            assert_eq!(node.value(), Some(expected));
            assert_eq!(node.label(), None);
        }
    }
}
