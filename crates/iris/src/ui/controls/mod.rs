//! Playback control bar (`render_dock`): the timeline row, the transport row and the volume
//! slider. Hidden while nothing is open.

mod dock;
mod fields;
mod timeline;

use std::cell::Cell;
use std::rc::Rc;

use gpui::{
    App, Bounds, Div, Entity, HoverListenerMode, InteractiveElement, IntoElement, MouseButton,
    MouseDownEvent, ParentElement, Pixels, ScrollEvent, StatefulInteractiveElement, Styled, Window,
    canvas, div, prelude::FluentBuilder, px, relative,
};
use iris_core::library::Kind;
use iris_core::settings::DEFAULT_MAX_VOLUME;

pub(in crate::ui) use dock::{DockOverflowControl, DockVisibility};
pub(in crate::ui) use fields::{playback_mode_icon, speed_label};

use super::WindowShell;
use super::kit::{Button, tip};
use super::views::model_listener;
use super::volume::volume_to_bar_ratio;
use crate::assets::Icon;
use crate::theme::{ThemeFonts, ThemeTokens};

pub(in crate::ui) const FLOATING_DOCK_MAX_W: f32 = 760.;

/// Side padding shared by the timeline and the buttons below it.
const DOCK_PAD_X: f32 = 12.;
/// Space below the buttons, and above them when there is no timeline row.
const DOCK_PAD_Y: f32 = 4.;
/// The 20 px line of time labels plus the space above it, which the curve grows into.
const TIMELINE_ROW_H: f32 = 26.;
const VOLUME_TRACK_W: f32 = 72.;

pub(super) fn anchor_wrap(slot: Rc<Cell<Option<Bounds<Pixels>>>>, child: impl IntoElement) -> Div {
    div().relative().flex_none().child(child).child(
        canvas(move |b, _, _| slot.set(Some(b)), |_, _, _, _| {})
            .absolute()
            .inset_0()
            .size_full(),
    )
}

fn timeline_row_height(scale: f32) -> f32 {
    (TIMELINE_ROW_H * scale).round()
}

impl WindowShell {
    pub(in crate::ui) fn act_tip(
        &self,
        label: impl Into<gpui::SharedString>,
        action_id: &str,
    ) -> impl Fn(&mut Window, &mut App) -> gpui::AnyView + 'static {
        tip(label, self.key_hint(action_id))
    }

    pub(in crate::ui) fn paired_key_hint(
        &self,
        first_action: &str,
        second_action: &str,
    ) -> Option<gpui::SharedString> {
        match (self.key_hint(first_action), self.key_hint(second_action)) {
            (Some(a), Some(b)) => Some(format!("{a} / {b}").into()),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        }
    }

    pub(in crate::ui) fn effective_dock_height(&self, t: ThemeTokens) -> f32 {
        let Some(kind) = self.playback_view().kind() else {
            return 0.;
        };
        let top = if self.timeline_row_visible(kind) {
            timeline_row_height(t.ui_scale)
        } else {
            DOCK_PAD_Y
        };
        top + f32::from(t.dock_h) + DOCK_PAD_Y
    }

    fn timeline_row_visible(&self, kind: Kind) -> bool {
        matches!(kind, Kind::Video | Kind::Audio)
            && self.settings().timeline_visibility != iris_core::settings::TimelineVisibility::Never
    }

    pub(in crate::ui) fn dock_available_width(&self, window: &Window) -> f32 {
        self.dock_width_for(f32::from(window.viewport_size().width))
    }

    pub(in crate::ui) fn dock_visibility_for_kind(
        &self,
        kind: Kind,
        window: &Window,
    ) -> DockVisibility {
        DockVisibility::for_width(
            self.dock_available_width(window),
            self.settings().ui_size.layout_scale(),
            kind,
            self.visible_toolbar_buttons().len(),
            self.settings().dock_precision_controls,
            self.playback_view().state().ab_start.is_some(),
        )
    }

    pub(in crate::ui) fn current_dock_visibility(&self, window: &Window) -> Option<DockVisibility> {
        let kind = self.playback_view().kind()?;
        Some(self.dock_visibility_for_kind(kind, window))
    }
}

pub(in crate::ui) fn render_dock(
    model: &Entity<WindowShell>,
    kind: Kind,
    window: &Window,
    cx: &App,
) -> impl IntoElement + use<> {
    let m = model.read(cx);
    let t = ThemeTokens::of(cx);
    let vis = m.dock_visibility_for_kind(kind, window);
    let pres = m.shell_presentation();
    let has_timeline = m.timeline_row_visible(kind);
    let capsule = pres.floating_dock.capsule;
    let total_h = m.effective_dock_height(t);
    let hide_dividers = pres.hide_dividers;
    let dock_slot = m.chrome.probes.dock_bounds.clone();

    let controls_row = div()
        .id("dock-row-controls")
        .w_full()
        .flex_none()
        .h(t.dock_h)
        .px(px(DOCK_PAD_X))
        .overflow_hidden()
        .flex()
        .items_center()
        .gap(px(4.))
        .children(dock::render_dock_controls_row(model, kind, vis, window, cx));

    let timeline_row = has_timeline.then(|| dock::render_timeline_row(model, t, cx));
    let flow_docked = pres.dock == super::chrome::DockState::Docked;
    let dock_bg = if flow_docked || t.dock_bg.a < 0.99 {
        t.dock_bg
    } else {
        t.overlay
    };

    div()
        .relative()
        .w_full()
        .h(px(total_h))
        .flex_none()
        .flex()
        .flex_col()
        .justify_end()
        .pb(px(DOCK_PAD_Y))
        .bg(dock_bg)
        .when(capsule, |d| d.rounded(t.radius_lg))
        .when(!hide_dividers, |d| {
            let d = d.border_color(t.line_strong);
            if capsule {
                d.border_1()
            } else {
                d.border_t_1()
            }
        })
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(
            canvas(move |b, _, _| dock_slot.set(Some(b)), |_, _, _, _| {})
                .absolute()
                .inset_0()
                .size_full(),
        )
        .children(timeline_row)
        .child(controls_row)
}

/// Mute button plus a thin slider. The number only appears above 100, where the line alone
/// no longer says how loud it is.
pub(super) fn render_volume(
    model: &Entity<WindowShell>,
    vis: DockVisibility,
    t: ThemeTokens,
    cx: &App,
) -> impl IntoElement {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let state = m.playback_view().state();
    let (volume, muted) = (state.volume, state.muted);
    let max_vol = m.settings().max_volume();
    let silent = muted || volume <= 0.5;
    let boosted = !muted && volume > DEFAULT_MAX_VOLUME + 0.5;
    let fill = if muted {
        0.
    } else {
        volume_to_bar_ratio(volume, max_vol) as f32
    };
    let slider = vis.show_volume_slider
        || (vis.volume_slider_on_hover
            && (m.chrome.scrub.volume_hover || m.chrome.scrub.dragging_volume));
    let vol_slot = m.chrome.probes.vol_bounds.clone();
    let vol_tip = format!("{} {volume:.0}", loc.pick("音量", "Volume"));
    let vol_hint = m.paired_key_hint("volume_down", "volume_up");
    let reset = model_listener(
        model,
        |this: &mut WindowShell, _: &MouseDownEvent, _, cx| {
            this.reset_volume(cx);
            cx.stop_propagation();
        },
    );
    div()
        .id("volume")
        .flex_none()
        .h(t.control_h_md)
        .flex()
        .items_center()
        .gap(px(4.))
        .hover_listener_mode(HoverListenerMode::InputModalityIndependent)
        .on_hover(model_listener(model, |this, hovered: &bool, _, cx| {
            if this.chrome.scrub.volume_hover != *hovered {
                this.chrome.scrub.volume_hover = *hovered;
                this.notify_ui(cx);
            }
        }))
        .on_mouse_down(MouseButton::Right, reset)
        .on_scroll(model_listener(model, |this, ev: &ScrollEvent, _, cx| {
            let delta = this
                .chrome
                .scrub
                .wheel_delta(ev, crate::ui::state::WheelTarget::Volume);
            if delta.abs() >= 0.5 {
                this.adjust_volume_by(delta, cx);
            }
            cx.stop_propagation();
        }))
        .child(
            Button::icon(
                ("mute", usize::from(silent)),
                if silent {
                    Icon::VolumeMute
                } else {
                    Icon::Volume
                },
                t,
            )
            .tooltip(m.act_tip(
                if silent {
                    loc.pick("取消静音", "Unmute")
                } else {
                    loc.pick("静音", "Mute")
                },
                "toggle_mute",
            ))
            .on_click_and_right_down(
                model_listener(model, |this, _, _, cx| this.toggle_mute(cx)),
                model_listener(model, |this, _, _, cx| {
                    this.reset_volume(cx);
                    cx.stop_propagation();
                }),
            ),
        )
        .when(slider, |d| {
            d.child(
                div()
                    .id("vol-slider")
                    .relative()
                    .flex_none()
                    .w(px((VOLUME_TRACK_W * t.ui_scale).round()))
                    .h(t.control_h_md)
                    .flex()
                    .items_center()
                    .cursor_pointer()
                    .tooltip(tip(vol_tip, vol_hint))
                    .on_mouse_down(
                        MouseButton::Left,
                        model_listener(model, |this, ev: &MouseDownEvent, _, cx| {
                            this.chrome.scrub.dragging_volume = true;
                            this.reveal_dock(cx);
                            this.set_volume_from_x(ev.position.x, cx);
                            cx.stop_propagation();
                        }),
                    )
                    .child(
                        canvas(move |b, _, _| vol_slot.set(Some(b)), |_, _, _, _| {})
                            .absolute()
                            .inset_0()
                            .size_full(),
                    )
                    .child(
                        div()
                            .w_full()
                            .h(px(4.))
                            .bg(t.line_strong)
                            .child(div().h_full().w(relative(fill)).bg(t.text_muted)),
                    ),
            )
        })
        .when(boosted && (slider || vis.volume_slider_on_hover), |d| {
            d.child(
                div()
                    .flex_none()
                    .pl(px(4.))
                    .whitespace_nowrap()
                    .font_family(ThemeFonts::of(cx).mono)
                    .text_size(t.text_sm)
                    .text_color(t.text_muted)
                    .child(format!("{volume:.0}")),
            )
        })
}

#[cfg(test)]
mod tests {
    #[test]
    fn timeline_row_scales_with_the_interface() {
        use iris_core::settings::UiSize;
        for (size, height) in [
            (UiSize::Small, 26.),
            (UiSize::Standard, 28.),
            (UiSize::Large, 33.),
            (UiSize::XLarge, 37.),
        ] {
            assert_eq!(super::timeline_row_height(size.layout_scale()), height);
        }
    }
}
