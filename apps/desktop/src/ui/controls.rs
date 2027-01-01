mod audio;
mod chapters;
pub(super) mod inputs;
mod more;
mod timeline;
mod tracks;

pub(super) use super::kit::command_button;
pub(super) use audio::AudioControls;
pub(super) use more::More;
pub(super) use timeline::Timeline;
pub(super) use tracks::track_labels;

use super::{Desktop, kit};
use accesskit::ActionData;
use gpui::{
    AccessibleAction, Bounds, Context, KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent,
    Orientation, Pixels, Role, ScrollDelta, ScrollEvent, TouchPhase, Window, div, prelude::*, px,
    rgba,
};
use iris_app::{Action, LoadId, Phase, PlaybackMode, QueueStep, shortcuts::Focus};
use kit::{Glyph, IconSize};
use std::{cell::Cell, rc::Rc, time::Duration};

const DOCK_MENU_W: f32 = 260.;
const VOLUME_BARS: usize = 10;
const VOLUME_BAR_SLOT: f32 = 6.;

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

/// Outer padding of the button row.
const fn dock_row_pad_x(compact: bool) -> f32 {
    if compact { 4. } else { 8. }
}

/// The empty margin between a dock button's edge and its icon. The times above
/// line up with the icons, not with the invisible button frames.
fn dock_ink(t: kit::ThemeTokens) -> f32 {
    f32::from((t.control_h_md - t.icon_md) / 2. + t.icon_md / 8.)
}

/// Text inset of the clickable elapsed time: 2px padding and a 1px focus border.
const CLOCK_INSET: f32 = 3.;

const TOOLBAR_BASELINE_BUTTONS: usize = 4;
const MAX_VISIBLE_STATUS_BADGES: usize = 2;

/// Live occupancy of optional plugin/stream slots so empty slots reclaim
/// width for core controls instead of reserving phantom space.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DockSlotOccupancy {
    toolbar_buttons: usize,
    status_badges: usize,
    has_stream_variant: bool,
}

impl DockSlotOccupancy {
    #[cfg(test)]
    const WORST_CASE: Self = Self {
        toolbar_buttons: TOOLBAR_BASELINE_BUTTONS,
        status_badges: MAX_VISIBLE_STATUS_BADGES,
        has_stream_variant: true,
    };

    fn reclaimed_width_for_kind(self, is_photo: bool) -> f32 {
        let free_tb = TOOLBAR_BASELINE_BUTTONS.saturating_sub(self.toolbar_buttons) as f32 * 24.0;
        let free_status =
            MAX_VISIBLE_STATUS_BADGES.saturating_sub(self.status_badges) as f32 * 32.0;
        let free_variant = if !is_photo && !self.has_stream_variant {
            18.0
        } else {
            0.0
        };
        free_tb + free_status + free_variant
    }
}

/// Which controls fit in the dock. The playback menu lists the others, so
/// both must read the same answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DockVisibility {
    compact: bool,
    volume_track: bool,
    loop_tag: bool,
    speed: bool,
    audio: bool,
    audio_lang: bool,
    subtitles: bool,
    favorite: bool,
    info: bool,
    toolbar_inline: usize,
    status_inline: usize,
}

impl DockVisibility {
    #[cfg(test)]
    fn for_width(width: f32, ui_scale: f32) -> Self {
        Self::for_width_with_occupancy(width, ui_scale, false, DockSlotOccupancy::WORST_CASE)
    }

    fn for_width_with_occupancy(
        width: f32,
        ui_scale: f32,
        is_photo: bool,
        occupancy: DockSlotOccupancy,
    ) -> Self {
        let scale = if ui_scale.is_finite() && ui_scale > 0. {
            ui_scale
        } else {
            1.
        };
        let base = if width.is_finite() {
            width.max(0.) / scale
        } else {
            0.
        };
        let effective = base + occupancy.reclaimed_width_for_kind(is_photo);
        let toolbar_inline = if base >= 760. {
            occupancy.toolbar_buttons.min(TOOLBAR_BASELINE_BUTTONS)
        } else if base >= 600. {
            occupancy.toolbar_buttons.min(2)
        } else {
            0
        };
        let status_inline = if base >= 700. {
            occupancy.status_badges.min(MAX_VISIBLE_STATUS_BADGES)
        } else {
            0
        };
        Self {
            compact: base < 680.,
            volume_track: base >= 760. || effective >= 820.,
            loop_tag: base >= 640. || effective >= 720.,
            speed: base >= 600. || effective >= 680.,
            audio: base >= 540. || effective >= 620.,
            audio_lang: base >= 660.,
            subtitles: base >= 460. || effective >= 540.,
            favorite: base >= 520.,
            info: base >= 560.,
            toolbar_inline,
            status_inline,
        }
    }
}

/// Format-aware monospace minimum width (`MM:SS`, `H:MM:SS`, `HH:MM:SS`) so crossing
/// digit boundaries (`9:59 -> 10:00`) never jitters adjacent controls or timeline ends.
fn timestamp_min_w(
    duration: Option<Duration>,
    position: Duration,
    pad_x: f32,
    text_size: f32,
) -> f32 {
    let max_secs = duration.unwrap_or_default().max(position).as_secs();
    let hours = max_secs / 3_600;
    let chars = if hours == 0 {
        5.0
    } else {
        (hours.ilog10() + 7) as f32
    };
    let font_px = if text_size.is_finite() && text_size > 0. {
        text_size
    } else {
        11.0
    };
    let pad = if pad_x.is_finite() { pad_x.max(0.) } else { 0. };
    (chars * font_px * 0.64 + pad * 2.0).ceil()
}

pub(super) const fn playback_mode_glyph(mode: PlaybackMode) -> Glyph {
    match mode {
        PlaybackMode::Pause | PlaybackMode::RepeatAll => Glyph::Repeat,
        PlaybackMode::Next => Glyph::PlayNext,
        PlaybackMode::Loop => Glyph::RepeatOne,
        PlaybackMode::Shuffle => Glyph::Shuffle,
    }
}

pub(super) fn playback_mode_label(mode: PlaybackMode, a: kit::Appearance) -> &'static str {
    match mode {
        PlaybackMode::Pause => a.label("播完暂停", "Pause at end"),
        PlaybackMode::Next => a.label("播完放下一个", "Play next"),
        PlaybackMode::RepeatAll => a.label("列表循环", "Repeat all"),
        PlaybackMode::Loop => a.label("单曲循环", "Repeat one"),
        PlaybackMode::Shuffle => a.label("随机循环", "Shuffle"),
    }
}

fn volume_wheel_step(event: &ScrollEvent) -> Option<bool> {
    if event.touch_phase == TouchPhase::Cancelled {
        return None;
    }
    let y = match event.delta {
        ScrollDelta::Lines(point) => {
            if event.touch_phase != TouchPhase::Moved {
                return None;
            }
            point.y
        }
        ScrollDelta::Pixels(point) => {
            let y = f32::from(point.y);
            if y.abs() < 8. {
                return None;
            }
            y
        }
    };
    (y.is_finite() && y != 0.).then_some(y > 0.)
}

fn live_clock(a: super::kit::Appearance, elapsed: &str) -> gpui::Stateful<gpui::Div> {
    let t = a.tokens();
    let caption = format!("{}  {elapsed}", a.label("直播", "Live"));
    div()
        .id("live-elapsed")
        .accessibility_id("live-elapsed")
        .role(Role::Label)
        // AccessKit maps Role::Label's platform name (UIA Name, AT-SPI name,
        // macOS AXValue) from `value`, ignoring `label`.
        .aria_value(caption.clone())
        .flex_none()
        .h(px(18.))
        .px(px(6.))
        .rounded(t.r_sm)
        .bg(t.accent_tint)
        .border_1()
        .border_color(t.accent)
        .flex()
        .items_center()
        .gap(px(5.))
        .font_family(a.mono())
        .text_size(t.text_xs)
        .text_color(t.accent)
        .whitespace_nowrap()
        .child(
            div()
                .flex_none()
                .size(px(5.))
                .rounded(t.r_pill)
                .bg(t.accent),
        )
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

pub(in crate::ui) fn time_label_ms(time: Duration) -> String {
    format!("{}.{:03}", time_label(time), time.subsec_millis())
}

pub(super) fn fraction(position: Pixels, bounds: Bounds<Pixels>) -> Option<f32> {
    let width = f32::from(bounds.size.width);
    let offset = f32::from(position - bounds.origin.x);
    (width.is_finite() && width > 0. && offset.is_finite()).then(|| (offset / width).clamp(0., 1.))
}

/// One decimal is enough unless the rate was tuned more finely.
pub(super) fn rate_label(percent: u16) -> String {
    if percent.is_multiple_of(10) {
        format!("{:.1}×", f64::from(percent) / 100.)
    } else {
        format!("{:.2}×", f64::from(percent) / 100.)
    }
}

/// Hundredths are enough unless the offset was tuned more finely.
pub(super) fn delay_label(ms: i32) -> String {
    let seconds = f64::from(ms) / 1000.;
    match ms {
        0 => "0.00s".into(),
        _ if ms % 10 == 0 => format!("{seconds:+.2}s"),
        _ => format!("{seconds:+.3}s"),
    }
}

/// Bars that are lit. Any audible level lights at least one.
fn lit_volume_bars(volume: u8, muted: bool, limit: u8) -> usize {
    if muted {
        return 0;
    }
    let lit = audio::volume_fraction(volume, limit) * VOLUME_BARS as f32;
    ((lit - 1e-4).ceil().max(0.) as usize).min(VOLUME_BARS)
}

/// Even bars, brighter under the pointer. The last three mark the boost range.
fn volume_bars(volume: u8, muted: bool, limit: u8, t: kit::ThemeTokens) -> gpui::Div {
    let lit = lit_volume_bars(volume, muted, limit);
    let boost_from = if limit > 100 { 7 } else { VOLUME_BARS };
    div()
        .flex()
        .items_center()
        .children((0..VOLUME_BARS).map(move |i| {
            let boost = i >= boost_from;
            div().w(px(VOLUME_BAR_SLOT)).flex_none().child(
                div()
                    .w(px(4.))
                    .h(px(10.))
                    .rounded(px(1.))
                    .map(|bar| match (i < lit, boost) {
                        (true, true) => bar.bg(t.accent),
                        (true, false) => bar
                            .bg(t.text_dim)
                            .group_hover("dock-volume", move |s| s.bg(t.text)),
                        (false, true) => bar.bg(kit::tokens::with_alpha(t.accent, 0.30)),
                        (false, false) => bar.bg(t.line_strong),
                    }),
            )
        }))
}

impl Desktop {
    pub(in crate::ui) fn dock_menu_step(
        &mut self,
        rows: &[&gpui::FocusHandle],
        event: &KeyDownEvent,
        dismiss: fn(&mut Self, &mut Window, &mut Context<Self>),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if event.keystroke.key == "escape" {
            dismiss(self, window, cx);
        } else if kit::menu_step(rows, &event.keystroke, window, cx) {
            cx.notify();
        } else {
            return;
        }
        window.prevent_default();
        cx.stop_propagation();
    }

    pub(super) fn progress_drag(&self) -> bool {
        self.timeline.pressing()
    }

    fn activate(&mut self, button: Button, window: &mut Window, cx: &mut Context<Self>) {
        if self.modal_open() || self.choosing || self.player.phase() == Phase::Closed {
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
        let t = a.tokens();
        let state = self.player.state();
        let silent = state.silent();
        let (id, label, glyph, focus) = match button {
            Button::Toggle if state.can_toggle_animation() => {
                let (label, glyph) = if state.paused {
                    (a.label("播放动图", "Play animation"), Glyph::Play)
                } else {
                    (a.label("暂停动图", "Pause animation"), Glyph::Pause)
                };
                ("photo-animation", label, glyph, &self.toggle_focus)
            }
            Button::Toggle => match self.player.phase() {
                Phase::Playing => (
                    "transport",
                    a.label("暂停", "Pause"),
                    Glyph::Pause,
                    &self.toggle_focus,
                ),
                Phase::Ended => (
                    "transport",
                    a.label("重新播放", "Replay"),
                    Glyph::Play,
                    &self.toggle_focus,
                ),
                _ => (
                    "transport",
                    a.label("播放", "Play"),
                    Glyph::Play,
                    &self.toggle_focus,
                ),
            },
            Button::Audio => (
                "audio-settings",
                a.label("音轨与音画同步", "Audio tracks and sync"),
                Glyph::Audio,
                &self.audio_controls.settings,
            ),
            Button::Mute if silent => (
                "mute",
                a.label("取消静音", "Unmute"),
                Glyph::VolumeMute,
                &self.audio_controls.mute,
            ),
            Button::Mute => (
                "mute",
                a.label("静音", "Mute"),
                Glyph::Volume,
                &self.audio_controls.mute,
            ),
            Button::Screen if window.is_fullscreen() => (
                "screen",
                a.label("退出全屏", "Exit fullscreen"),
                Glyph::FullscreenExit,
                &self.screen_focus,
            ),
            Button::Screen => (
                "screen",
                a.label("全屏", "Fullscreen"),
                Glyph::Fullscreen,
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
        match button {
            Button::Toggle => button_el
                .flex_none()
                .h(t.control_h_md)
                .min_w(t.control_h_md)
                .flex()
                .items_center()
                .justify_center()
                .rounded(t.r_sm)
                .border_1()
                .border_color(rgba(0))
                .cursor_pointer()
                .text_color(t.text)
                .hover(move |s| s.bg(t.hover))
                .active(move |s| s.bg(t.selected))
                .focus_visible(move |s| s.border_color(t.accent).bg(t.hover))
                .tooltip(kit::tooltip_view(t, label, None))
                .child(kit::icons::primary(glyph, IconSize::Md, t)),
            Button::Audio => {
                let open = self.audio_controls.is_open();
                let lost = self.output_lost();
                let tip = if lost {
                    audio::lost_label(a)
                } else {
                    a.label("音轨", "Audio")
                };
                kit::style_icon_button(
                    button_el.when(lost, |el| el.aria_description(tip)),
                    glyph,
                    false,
                    open,
                    false,
                    t,
                )
                .when(lost, |el| el.border_color(t.danger))
                .when(!open, |el| el.tooltip(kit::tooltip_view(t, tip, None)))
            }
            Button::Mute => {
                let tip_text = if silent {
                    a.label("取消静音 · 右键恢复 100%", "Unmute · right-click for 100%")
                } else {
                    a.label("静音 · 右键恢复 100%", "Mute · right-click for 100%")
                };
                kit::style_icon_button(button_el, glyph, false, false, false, t)
                    .tooltip(kit::tooltip_view(t, tip_text, None))
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |view, _, _, cx| {
                            if !view.modal_open()
                                && !view.choosing
                                && owner.is_some_and(|id| view.player.is_current(id))
                            {
                                view.perform(Action::Volume(100), cx);
                            }
                            cx.stop_propagation();
                        }),
                    )
            }
            Button::Screen => kit::style_icon_button(button_el, glyph, false, false, false, t)
                .tooltip(kit::tooltip_view(t, label, None))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation()),
        }
    }

    pub(super) fn step_queue_action(
        &mut self,
        step: QueueStep,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.gallery.cancel_drag(cx);
        self.cancel_preview(cx);
        self.cancel_speed(cx);
        if self.step_slideshow(step, window, cx) {
            return;
        }
        self.checkpoint_progress(cx);
        if let Some(action) = self.player.step_queue(step) {
            self.queue_action(action, window, cx);
        }
    }

    fn step_dock_queue(
        &mut self,
        owner: LoadId,
        step: QueueStep,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.modal_open() || self.choosing || !self.player.is_current(owner) {
            return;
        }
        self.step_queue_action(step, window, cx);
    }

    fn dock_visibility_for(
        &self,
        occupancy: DockSlotOccupancy,
        window: &Window,
        cx: &Context<Self>,
    ) -> DockVisibility {
        DockVisibility::for_width_with_occupancy(
            self.tools.room(window)[0],
            self.workspace_appearance(cx).tokens().ui_scale,
            self.player.state().still_image,
            occupancy,
        )
    }

    fn dock_visibility(&self, window: &Window, cx: &Context<Self>) -> DockVisibility {
        let mode = self.plugins_profile_mode();
        let center = self.plugin_center.read(cx);
        let occupancy = DockSlotOccupancy {
            toolbar_buttons: center.toolbar_items(mode).len(),
            status_badges: center.status_badges(mode).len(),
            has_stream_variant: false,
        };
        self.dock_visibility_for(occupancy, window, cx)
    }

    pub(super) fn step_dock_button(
        &self,
        step: QueueStep,
        focus: &gpui::FocusHandle,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let a = self.workspace_appearance(cx);
        let t = a.tokens();
        let owner = self.media.as_ref().map(|media| media.id());
        let can_step = self.player.queue_target().is_some() && self.player.queue_order().len() > 1;
        let (id, label, glyph) = match step {
            QueueStep::Previous => ("dock-prev", a.label("上一个", "Previous"), Glyph::Prev),
            QueueStep::Next => ("dock-next", a.label("下一个", "Next"), Glyph::Next),
        };
        let reason = a.label("当前列表仅有一项", "Only one item in list");
        let base = if can_step {
            command_button(id, label, focus, cx, move |view, window, cx| {
                if let Some(owner) = owner {
                    view.step_dock_queue(owner, step, window, cx);
                }
            })
            .tooltip(kit::tooltip_view(t, label, None))
        } else {
            div()
                .id(focus)
                .accessibility_id(id)
                .role(Role::Button)
                .aria_label(label)
                .aria_description(reason)
                .a11y_synthetic_children(|tree| tree.parent_node().set_disabled())
                .tooltip(kit::tooltip_view(t, reason, None))
        };
        kit::style_icon_button(base, glyph, false, false, !can_step, t)
    }

    fn adjust(&mut self, slider: Slider, increase: bool, cx: &mut Context<Self>) {
        let action = match slider {
            Slider::Time => Action::SeekBy(if increase { 5 } else { -5 }),
            Slider::Volume => self.player.adjust_volume(if increase { 5 } else { -5 }),
        };
        self.perform(action, cx);
    }

    fn slider(&self, slider: Slider, shown: bool, cx: &Context<Self>) -> impl IntoElement + use<> {
        let a = self.workspace_appearance(cx);
        let t = a.tokens();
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
            if self.current_media().is_some() {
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
        let track_w = if shown {
            VOLUME_BARS as f32 * VOLUME_BAR_SLOT + 2.
        } else {
            0.
        };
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
            .flex()
            .items_center()
            .rounded(t.r_sm)
            .border_1()
            .border_color(rgba(0))
            .when(matches!(slider, Slider::Time), |v| {
                v.h(t.timeline_hit).flex_1().min_w(px(10.))
            })
            .when(matches!(slider, Slider::Volume), |v| {
                v.h(t.control_h_md)
                    .w(px(track_w))
                    .flex_none()
                    .overflow_hidden()
            })
            .cursor_pointer()
            .group(id)
            .focus_visible(move |s| s.border_color(t.accent));
        element = match slider {
            Slider::Time => element
                .when_some(range, |element, range| {
                    self.timeline_events(element, range, bounds, cx)
                })
                .child(self.timeline_track(progress, state, cx)),
            Slider::Volume => {
                let vol_tip = if volume_limit <= 100 {
                    a.label(
                        "音量 · 点击或拖动调节，右键恢复 100%（音频菜单可开启 200% 增益）",
                        "Volume · Click or drag, right-click for 100% (enable 200% boost in Audio menu)",
                    )
                } else {
                    a.label(
                        "音量 · 点击或拖动调节，右键恢复 100%",
                        "Volume · Click or drag to adjust, right-click for 100%",
                    )
                };
                let down_bounds = bounds.clone();
                let drag_bounds = bounds.clone();
                let press = owner.map(|id| (id, volume_limit));
                let release = |view: &mut Self,
                               _: &gpui::MouseUpEvent,
                               _: &mut Window,
                               _: &mut Context<Self>| {
                    view.audio_controls.volume_press = None;
                };
                element
                    .tooltip(kit::tooltip_view(t, vol_tip, None))
                    .on_mouse_down_out(cx.listener(|view, _, _, _| {
                        view.audio_controls.volume_press = None;
                    }))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |view, event: &MouseDownEvent, window, cx| {
                            crate::ui::window_drag::keep_press();
                            if window.is_window_active()
                                && available(view)
                                && let Some(progress) =
                                    fraction(event.position.x, down_bounds.get())
                            {
                                window.focus(&focus, cx);
                                view.audio_controls.volume_press = press;
                                view.perform(
                                    Action::Volume(audio::volume_at(progress, volume_limit)),
                                    cx,
                                );
                            }
                            cx.stop_propagation();
                        }),
                    )
                    .on_mouse_up(MouseButton::Left, cx.listener(release))
                    .on_mouse_up_out(MouseButton::Left, cx.listener(release))
                    .on_mouse_move(
                        cx.listener(move |view, event: &MouseMoveEvent, window, cx| {
                            if event.pressed_button != Some(MouseButton::Left)
                                || !window.is_window_active()
                                || !view.volume_focus.is_focused(window)
                                || view.audio_controls.volume_press != press
                                || !available(view)
                            {
                                view.audio_controls.volume_press = None;
                                return;
                            }
                            if let Some(progress) = fraction(event.position.x, drag_bounds.get()) {
                                let next = audio::volume_at(progress, volume_limit);
                                if view.player.state().volume != next || view.player.state().muted {
                                    view.perform(Action::Volume(next), cx);
                                }
                            }
                        }),
                    )
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |view, _, _, cx| {
                            if available(view) {
                                view.perform(Action::Volume(100), cx);
                            }
                            cx.stop_propagation();
                        }),
                    )
                    .on_scroll(cx.listener(move |view, event: &ScrollEvent, _, cx| {
                        if available(view)
                            && let Some(increase) = volume_wheel_step(event)
                        {
                            view.adjust(Slider::Volume, increase, cx);
                        }
                        cx.stop_propagation();
                    }))
                    .when(shown, |v| {
                        v.child(volume_bars(state.volume, state.muted, volume_limit, t))
                    })
            }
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
                self.message = Some(playback_mode_label(mode, self.workspace_appearance(cx)));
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

    fn dispatch_modal_key(
        &mut self,
        key: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.viewer_picker.is_some() {
            self.viewer_picker_key(key, window, cx);
        } else if self.document.is_some() {
            self.document_key(key, window, cx);
        } else if self.sources.is_some() {
            self.sources_key(key, window, cx);
        } else if self.culling.is_open() {
            self.culling_key(key, window, cx);
        } else if self.study.is_open() {
            self.study_key(key, window, cx);
        } else if self.marker_panel_open() {
            self.marker_panel_key(key, window, cx);
        } else if self.details.is_open() {
            self.details_key(key, window, cx);
        } else if self.plugins.is_some() {
            self.plugins_key(key, window, cx);
        } else if self.feedback.is_some() {
            self.feedback_key(key, window, cx);
        } else if self.feed.is_some() {
            self.feed_key(key, window, cx);
        } else if self.jump.is_some() {
            self.jump_key(key, window, cx);
        } else if self.more.is_open() {
            self.more_key(key, window, cx);
        } else if self.stage_menu.is_some() {
            self.context_menu_key(key, window, cx);
        } else if self.gallery_menu_open() {
            self.gallery_menu_key(key, window, cx);
        } else if self.tools_menu_open() {
            self.tools_menu_key(key, window, cx);
        } else if self.speed.menu.is_some() {
            self.speed_menu_key(key, window, cx);
        } else if self.subtitles.is_open() {
            self.subtitle_key(key, window, cx);
        } else if self.audio_output.is_open() {
            self.output_key(key, window, cx);
        } else if self.audio_controls.is_open() {
            self.audio_panel_key(key, window, cx);
        } else {
            return false;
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
        if self.photo.picking() && key.keystroke.key == "escape" {
            self.stop_picking(window, cx);
            cx.stop_propagation();
            return;
        }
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
        // What a note leaves unused is not meant for the player, except for
        // the shortcuts that work while typing anywhere.
        if !closing && !self.modal_open() && self.notes_focused(window, cx) {
            if let Some(key) = self.shortcut_down(owner, Focus::Text, key, window, cx)
                && key.keystroke.modifiers.secondary(cx)
                && self.window_key(owner, &key, window, cx)
            {
                window.prevent_default();
                cx.stop_propagation();
            }
            return;
        }
        if !closing {
            if self.dispatch_modal_key(key, window, cx) || self.choosing {
                return;
            }
            if stroke.key == "f6" {
                self.window_activity(window, cx);
            }
            if self.gallery.search_focused(window, cx) {
                if stroke.key == "escape"
                    && !key.is_held
                    && let Some(has_draft) = self.gallery.search_escape_has_draft(cx)
                {
                    if has_draft {
                        self.clear_gallery_search(window, cx);
                    } else {
                        self.focus_gallery_list(window, cx);
                    }
                    window.prevent_default();
                    cx.stop_propagation();
                }
                return;
            }
            if key.keystroke.key == "escape" && self.tools.cancel_resize() {
                cx.stop_propagation();
                cx.notify();
                return;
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

    /// The playback menus open in one place, flush with the last dock button.
    pub(super) fn dock_menu(
        &self,
        [id, label]: [&'static str; 2],
        scroll: &kit::MenuScroll,
        lines: Vec<kit::MenuLine>,
        dismiss: fn(&mut Self, &mut Window, &mut Context<Self>),
        window: &Window,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let t = self.workspace_appearance(cx).tokens();
        let compact = self.dock_visibility(window, cx).compact;
        let (dock, view, gap) = (self.dock.get(), window.viewport_size(), px(8.));
        let width = px((DOCK_MENU_W * t.ui_scale.max(1.)).round());
        let right = (view.width - dock.right() + px(dock_row_pad_x(compact)))
            .min(view.width - width - gap)
            .max(gap);
        let bottom = (view.height - dock.top() + gap).max(gap);
        let height = f32::from(view.height - bottom - gap).max(120.);
        let weak = cx.weak_entity();
        kit::menu_backdrop(
            gpui::SharedString::from(format!("{id}-backdrop")),
            move |window, cx| {
                let _ = weak.update(cx, |view, cx| dismiss(view, window, cx));
            },
        )
        .child(
            kit::menu_panel(id, width.into(), height, scroll, lines, t)
                .right(right)
                .bottom(bottom)
                .role(Role::Dialog)
                .a11y_synthetic_children(|tree| tree.parent_node().set_modal())
                .aria_label(label)
                .font_family(t.font_ui)
                .text_color(t.text),
        )
    }

    pub(super) fn render_playback_dock(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let state = self.player.state();
        let a = self.workspace_appearance(cx);
        let t = a.tokens();
        let plugin_mode = self.plugins_profile_mode();
        let (all_toolbar_items, all_status_items) = {
            let center = self.plugin_center.read(cx);
            (
                center.toolbar_items(plugin_mode),
                center.status_badges(plugin_mode),
            )
        };
        let vis = self.dock_visibility_for(
            DockSlotOccupancy {
                toolbar_buttons: all_toolbar_items.len(),
                status_badges: all_status_items.len(),
                has_stream_variant: false,
            },
            window,
            cx,
        );
        let pad_x = dock_row_pad_x(vis.compact);
        let elapsed = time_label(state.position);
        let range = self.timeline_range();
        let jump = move |view: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
            if range.is_some() && view.timeline_range() == range {
                view.begin_jump(window, cx);
            }
        };
        let weak = cx.weak_entity();
        let live = self.live_playback();
        let font_px = f32::from(t.text_sm);
        let left_min_w = timestamp_min_w(state.duration, state.position, 2., font_px);
        let right_min_w = timestamp_min_w(state.duration, state.position, 0., font_px);
        let clock = if live {
            live_clock(a, &elapsed)
        } else {
            div()
                .id("jump-time")
                .flex_none()
                .min_w(px(left_min_w))
                .px(px(2.))
                .rounded(t.r_sm)
                .font_family(a.mono())
                .text_color(t.text)
                .whitespace_nowrap()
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
                        .hover(move |s| s.bg(t.hover).text_color(t.accent))
                        .focus_visible(move |s| s.border_color(t.accent))
                        .on_click(cx.listener(move |view, _, window, cx| jump(view, window, cx)))
                        .on_a11y_action(AccessibleAction::Click, move |_, window, cx| {
                            let _ = weak.update(cx, |view, cx| jump(view, window, cx));
                        })
                })
        };
        let timeline_shown = self.timeline_visible(window);
        let timeline_row_h = if timeline_shown {
            super::timeline_height(t)
        } else {
            0.
        };
        let edge = pad_x + dock_ink(t);
        let timeline = timeline_shown.then(|| {
            div()
                .id(&self.timeline.focus)
                .h(px(timeline_row_h))
                .flex_none()
                .flex()
                .items_center()
                .gap(t.sp_2)
                .pl(px(if live { edge } else { edge - CLOCK_INSET }))
                .pr(px(edge))
                .text_size(t.text_sm)
                .child(clock)
                .when(live && state.duration.is_none(), |v| {
                    v.child(self.live_timeline_track(cx))
                })
                .when_some(state.duration, |v, total| {
                    v.child(self.slider(Slider::Time, true, cx)).child(
                        div()
                            .flex_none()
                            .min_w(px(right_min_w))
                            .flex()
                            .items_center()
                            .justify_end()
                            .font_family(a.mono())
                            .text_color(t.text_dim)
                            .whitespace_nowrap()
                            .child(if state.ended {
                                format!("{} · {}", a.label("已结束", "Ended"), time_label(total))
                            } else {
                                time_label(total)
                            }),
                    )
                })
        });

        // These handles belong to one load, so a retained system action cannot
        // reach the item that replaces it.
        let dock_handles =
            window.use_keyed_state::<[gpui::FocusHandle; 3]>(&self.speed_focus, cx, |_, cx| {
                [
                    cx.focus_handle(),
                    cx.focus_handle(),
                    cx.focus_handle().tab_index(4).tab_stop(true),
                ]
            });
        let fine_handles = window.use_keyed_state("fine-tools", cx, |_, cx| {
            [cx.focus_handle(), cx.focus_handle(), cx.focus_handle()]
        });
        let [frame_back_h, frame_fwd_h, ab_h] = fine_handles.read(cx).clone();
        let extra_handles = window.use_keyed_state("dock-extra-btns", cx, |_, cx| {
            [cx.focus_handle(), cx.focus_handle()]
        });
        let [fav_h, info_h] = extra_handles.read(cx).clone();
        let dock_handles = dock_handles.read(cx);
        let owner = self.media.as_ref().map(|media| media.id());
        let gap = px(if vis.compact { 2. } else { 4. });
        let group = || div().flex_none().flex().items_center().gap(gap);

        let transport = group()
            .child(self.step_dock_button(QueueStep::Previous, &dock_handles[0], cx))
            .child(self.button(Button::Toggle, window, cx))
            .child(self.step_dock_button(QueueStep::Next, &dock_handles[1], cx));

        // A narrow dock shows the track only while it is wanted. It stays
        // mounted, so the keyboard and a screen reader can always reach it.
        let track = vis.volume_track
            || self.audio_controls.volume_hover
            || self.volume_focus.is_focused(window)
            || self.audio_controls.mute.is_focused(window);
        let boosted = !state.muted && state.volume > 100;
        let volume = group()
            .id("dock-volume")
            .group("dock-volume")
            .on_hover(cx.listener(|view, hovered: &bool, _, cx| {
                if view.audio_controls.volume_hover != *hovered {
                    view.audio_controls.volume_hover = *hovered;
                    cx.notify();
                }
            }))
            .child(self.button(Button::Mute, window, cx))
            .child(self.slider(Slider::Volume, track, cx))
            .when(boosted || (track && !vis.compact), |v| {
                v.child(
                    div()
                        .id("vol-readout")
                        .flex_none()
                        .min_w(px((f32::from(t.text_sm) * 2.1 + 3.).ceil().max(26.)))
                        .text_right()
                        .whitespace_nowrap()
                        .cursor_pointer()
                        .font_family(a.mono())
                        .text_size(t.text_sm)
                        .text_color(if state.muted {
                            t.text_faint
                        } else if boosted {
                            t.accent
                        } else {
                            t.text_dim
                        })
                        .tooltip(kit::tooltip_view(
                            t,
                            a.label("音量 · 右键恢复 100%", "Volume · right-click for 100%"),
                            None,
                        ))
                        .on_mouse_down(
                            MouseButton::Right,
                            cx.listener(move |view, _, _, cx| {
                                if !view.modal_open()
                                    && !view.choosing
                                    && owner.is_some_and(|id| view.player.is_current(id))
                                {
                                    view.perform(Action::Volume(100), cx);
                                }
                                cx.stop_propagation();
                            }),
                        )
                        .child(if state.muted { 0 } else { state.volume }.to_string()),
                )
            });

        let audio_lang_tag = (vis.audio && vis.audio_lang)
            .then(|| {
                let ord = state.audio?.ordinal;
                let lang = self
                    .audio_controls
                    .names
                    .get(ord.checked_sub(1)?)?
                    .language
                    .as_deref()?;
                let short = lang
                    .split(['-', '_'])
                    .next()
                    .unwrap_or(lang)
                    .chars()
                    .take(3)
                    .collect::<String>()
                    .to_ascii_uppercase();
                (!short.is_empty()).then_some(short)
            })
            .flatten();
        let audio = vis.audio.then(|| {
            let button = self.button(Button::Audio, window, cx);
            let inner = match state.audio.filter(|track| track.count > 1) {
                Some(track) => div()
                    .id("audio-track")
                    .accessibility_id("audio-track")
                    .role(Role::Status)
                    .aria_label(format!(
                        "{} {}/{}",
                        a.label("音轨", "Track"),
                        track.ordinal,
                        track.count
                    ))
                    .flex_none()
                    .child(button)
                    .into_any_element(),
                None => button.into_any_element(),
            };
            match audio_lang_tag {
                Some(tag) => div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(2.))
                    .child(inner)
                    .child(
                        div()
                            .id("audio-lang-badge")
                            .accessibility_id("audio-lang-badge")
                            .flex_none()
                            .px(px(3.))
                            .h(px(16.))
                            .rounded(t.r_xs)
                            .bg(t.surface)
                            .border_1()
                            .border_color(t.line)
                            .flex()
                            .items_center()
                            .font_family(a.mono())
                            .text_size(t.text_xs)
                            .text_color(t.text_dim)
                            .child(tag),
                    )
                    .into_any_element(),
                None => inner,
            }
        });
        let fine_tools =
            (self.fine_tools && !state.still_image && state.duration.is_some()).then(|| {
                let can_step = state.can_step_frames;
                let can_fwd = can_step && !state.ended;
                let ab_active = state.ab_loop != iris_app::AbLoop::Off;
                let fine_btn = |id: &'static str,
                                label: &'static str,
                                text: &'static str,
                                px_pad: f32,
                                focus: &gpui::FocusHandle,
                                cmd: iris_app::shortcuts::Command,
                                action: Action,
                                enabled: bool,
                                active: bool| {
                    kit::style_mono_button(
                        command_button(id, label, focus, cx, move |view, _, cx| {
                            if enabled && owner.is_some_and(|id| view.player.is_current(id)) {
                                view.perform(action, cx);
                            }
                        })
                        .when(!enabled, |el| {
                            el.a11y_synthetic_children(|tree| tree.parent_node().set_disabled())
                        })
                        .tooltip(kit::tooltip_view(
                            t,
                            label,
                            self.key_hint(cmd),
                        )),
                        active,
                        !enabled,
                        t,
                    )
                    .px(px(px_pad))
                    .child(text)
                };
                group()
                    .child(fine_btn(
                        "dock-frame-back",
                        a.label("上一帧", "Previous frame"),
                        "−1f",
                        5.,
                        &frame_back_h,
                        iris_app::shortcuts::Command::FrameBack,
                        Action::FrameBack,
                        can_step,
                        false,
                    ))
                    .child(fine_btn(
                        "dock-frame-fwd",
                        a.label("下一帧", "Next frame"),
                        "+1f",
                        5.,
                        &frame_fwd_h,
                        iris_app::shortcuts::Command::FrameForward,
                        Action::FrameForward,
                        can_fwd,
                        false,
                    ))
                    .child(fine_btn(
                        "dock-ab-loop",
                        a.label("A-B 循环", "A-B loop"),
                        "A-B",
                        6.,
                        &ab_h,
                        iris_app::shortcuts::Command::CycleAbLoop,
                        Action::CycleAbLoop,
                        true,
                        ab_active,
                    ))
            });
        let fav_uri = self.current_favorite_uri();
        let is_fav = fav_uri
            .as_deref()
            .is_some_and(|uri| self.is_favorite_uri(uri, cx));
        let favorite_btn = vis.favorite.then(|| {
            let can_fav = fav_uri.is_some();
            let label = if is_fav {
                a.label("取消收藏", "Remove favorite")
            } else {
                a.label("收藏", "Favorite")
            };
            kit::style_icon_button(
                command_button("dock-favorite", label, &fav_h, cx, move |view, _, cx| {
                    if can_fav {
                        view.toggle_current_favorite(cx);
                    }
                })
                .when(!can_fav, |el| {
                    el.a11y_synthetic_children(|tree| tree.parent_node().set_disabled())
                })
                .tooltip(kit::tooltip_view(t, label, None)),
                if is_fav { Glyph::StarFill } else { Glyph::Star },
                is_fav,
                false,
                !can_fav,
                t,
            )
        });
        let info_btn = vis.info.then(|| {
            let can_info = self.details_available();
            let label = a.label("媒体信息", "Media info");
            kit::style_icon_button(
                command_button("dock-info", label, &info_h, cx, move |view, window, cx| {
                    if can_info {
                        view.begin_details(window, cx);
                    }
                })
                .when(!can_info, |el| {
                    el.a11y_synthetic_children(|tree| tree.parent_node().set_disabled())
                })
                .tooltip(kit::tooltip_view(t, label, None)),
                Glyph::Info,
                self.details.is_open(),
                false,
                !can_info,
                t,
            )
        });
        let plugin_toolbar_items: Vec<_> = all_toolbar_items
            .into_iter()
            .take(vis.toolbar_inline)
            .collect();
        let plugin_status_items: Vec<_> = all_status_items
            .into_iter()
            .take(vis.status_inline)
            .collect();
        let options = group()
            .when(!plugin_status_items.is_empty(), |v| {
                v.children(
                    plugin_status_items
                        .into_iter()
                        .enumerate()
                        .map(|(i, badge)| {
                            div()
                                .id(("plugin-status-badge", i))
                                .flex_none()
                                .px(px(5.))
                                .h(px(18.))
                                .rounded(t.r_xs)
                                .bg(t.surface)
                                .border_1()
                                .border_color(t.line)
                                .flex()
                                .items_center()
                                .text_size(t.text_xs)
                                .text_color(t.text_muted)
                                .child(badge.label)
                        }),
                )
            })
            .when(!plugin_toolbar_items.is_empty(), |v| {
                v.children(
                    plugin_toolbar_items
                        .into_iter()
                        .enumerate()
                        .map(|(i, item)| {
                            let plugin_id = item.plugin_id;
                            let plugin_id_ax = plugin_id.clone();
                            let weak_ax = cx.weak_entity();
                            let label = item.label;
                            kit::style_mono_button(
                                div()
                                    .id(("plugin-toolbar-item", i))
                                    .role(Role::Button)
                                    .aria_label(label.clone())
                                    .cursor_pointer()
                                    .on_click(cx.listener(move |view, _, window, cx| {
                                        view.begin_plugins_for(Some(&plugin_id), window, cx);
                                    }))
                                    .on_a11y_action(
                                        AccessibleAction::Click,
                                        move |_, window, cx| {
                                            let _ = weak_ax.update(cx, |view, cx| {
                                                view.begin_plugins_for(
                                                    Some(&plugin_id_ax),
                                                    window,
                                                    cx,
                                                );
                                            });
                                        },
                                    )
                                    .px(px(5.))
                                    .child(label),
                                false,
                                false,
                                t,
                            )
                        }),
                )
            })
            .children(favorite_btn)
            .children(info_btn)
            .when(vis.subtitles, |v| v.child(self.subtitle_button(cx)))
            .children(audio)
            .when(vis.speed, |v| v.child(self.speed_button(cx)))
            .child(self.more_button(window, cx))
            .child(self.button(Button::Screen, window, cx));

        // A new load gets a new speed handle. Scope the entire transport subtree
        // to it so retained system actions cannot affect a replacement item.
        let footer = div()
            .id(&self.speed_focus)
            .h(t.dock_h)
            .flex_none()
            .flex()
            .items_center()
            .px(px(pad_x))
            .gap(px(if vis.compact { 6. } else { 12. }))
            .overflow_hidden()
            .child(transport)
            .child(volume)
            .children(fine_tools)
            .when(vis.loop_tag, |v| {
                v.children(self.loop_tag(&dock_handles[2], cx))
            })
            .child(div().flex_1().min_w(px(4.)))
            .child(options);

        let place = self.dock.clone();
        let measure = move |rows: Vec<Bounds<Pixels>>, _: &mut Window, _: &mut gpui::App| {
            if let Some(dock) = rows.into_iter().reduce(|a, b| a.union(&b)) {
                place.set(dock);
            }
        };
        let hover_listener = cx.listener(|view, hovered: &bool, _, cx| {
            if view.dock_hover != *hovered {
                view.dock_hover = *hovered;
                cx.notify();
            }
        });
        let controls = div()
            .on_children_prepainted(measure)
            .id("playback-dock")
            .flex()
            .flex_col()
            .on_hover(hover_listener)
            .children(timeline)
            .child(footer);
        self.dock_seat(controls, t, window)
    }

    /// The ground of the controls: a bar below the picture, or a sheet on it
    /// while the window has no bars of its own.
    fn dock_seat(
        &self,
        controls: gpui::Stateful<gpui::Div>,
        t: kit::ThemeTokens,
        window: &Window,
    ) -> gpui::Stateful<gpui::Div> {
        let over = self.chrome_over_picture(window);
        controls
            .flex_none()
            .w_full()
            .border_t_1()
            .border_color(t.line_strong)
            .bg(if over { t.overlay } else { t.dock_bg })
            .when(over, |v| v.absolute().left_0().bottom_0().occlude())
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .on_scroll(|_, _, cx| cx.stop_propagation())
    }

    /// The photo controls with the strip of neighbouring files above them.
    pub(super) fn render_photo_dock(
        &self,
        window: &Window,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let state = self.player.state();
        let toolbar = self
            .photo_toolbar(window, cx)
            .when(state.can_toggle_animation(), |toolbar| {
                toolbar.child(self.button(Button::Toggle, window, cx))
            })
            .child(self.button(Button::Screen, window, cx));
        let controls = div()
            .id("photo-dock")
            .flex()
            .flex_col()
            .children(self.filmstrip(window, cx))
            .child(toolbar);
        self.dock_seat(controls, self.workspace_appearance(cx).tokens(), window)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_offset_has_a_sign_and_no_more_digits_than_it_needs() {
        assert_eq!(
            [0, 50, -100, -15].map(delay_label),
            ["0.00s", "+0.05s", "-0.10s", "-0.015s"]
        );
    }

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
        use crate::ui::kit::Appearance;
        use gpui::Element;

        let zh = Appearance::default();
        let en = Appearance::default().with_english(true);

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

    #[test]
    fn timestamp_min_w_reserves_stable_width_across_minute_and_hour_boundaries() {
        let short_a = timestamp_min_w(
            Some(Duration::from_secs(600)),
            Duration::from_secs(599),
            0.,
            11.,
        );
        let short_b = timestamp_min_w(
            Some(Duration::from_secs(600)),
            Duration::from_secs(600),
            0.,
            11.,
        );
        assert_eq!(short_a, 36.0);
        assert_eq!(short_a, short_b);

        let hour_start = timestamp_min_w(
            Some(Duration::from_secs(7200)),
            Duration::from_secs(5),
            0.,
            11.,
        );
        let hour_mid = timestamp_min_w(
            Some(Duration::from_secs(7200)),
            Duration::from_secs(3605),
            0.,
            11.,
        );
        assert_eq!(hour_start, 50.0);
        assert_eq!(hour_start, hour_mid);
        assert!(
            timestamp_min_w(Some(Duration::from_secs(40_000)), Duration::ZERO, 0., 11.)
                > hour_start
        );
    }

    #[test]
    fn volume_bars_light_from_the_first_audible_step_to_the_limit() {
        assert_eq!(lit_volume_bars(0, false, 100), 0);
        assert_eq!(lit_volume_bars(1, false, 100), 1);
        assert_eq!(lit_volume_bars(50, false, 100), 5);
        assert_eq!(lit_volume_bars(100, false, 100), 10);
        assert_eq!(lit_volume_bars(100, true, 100), 0);
        assert_eq!(lit_volume_bars(100, false, 200), 7);
        assert_eq!(lit_volume_bars(101, false, 200), 8);
        assert_eq!(lit_volume_bars(200, false, 200), 10);
    }

    #[test]
    fn a_narrowing_dock_gives_up_volume_then_speed_then_audio_then_subtitles() {
        let at = |width, scale| {
            let v = DockVisibility::for_width(width, scale);
            [v.volume_track, v.speed, v.audio, v.subtitles]
        };
        assert_eq!(at(960., 1.), [true; 4]);
        assert_eq!(at(720., 1.), [false, true, true, true]);
        assert_eq!(at(560., 1.), [false, false, true, true]);
        assert_eq!(at(500., 1.), [false, false, false, true]);
        assert_eq!(at(400., 1.), [false; 4]);
        assert_eq!(at(960., 2.), [false, false, false, true]);
        assert_eq!(at(f32::NAN, 1.), [false; 4]);
    }

    #[test]
    fn empty_optional_slots_reclaim_dock_width_without_starving_core_controls() {
        let empty = DockSlotOccupancy {
            toolbar_buttons: 0,
            status_badges: 0,
            has_stream_variant: false,
        };
        assert_eq!(empty.reclaimed_width_for_kind(false), 178.);
        assert_eq!(empty.reclaimed_width_for_kind(true), 160.);
        let v = DockVisibility::for_width_with_occupancy(660., 1., false, empty);
        assert!(v.volume_track);
        assert!(v.speed);
        assert!(v.audio);
        assert!(v.subtitles);
    }
}
