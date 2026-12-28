//! Playback control widgets: previous/next, speed and the plugin buttons.

use crate::ui::kit::IconSize;
use gpui::{
    App, Entity, InteractiveElement, IntoElement, ParentElement, ScrollEvent, SharedString, Styled,
    prelude::FluentBuilder, px,
};
use iris_core::settings::OnEof;

#[cfg(test)]
use super::super::content_control::{StepButtonMode, step_button_mode};

use super::super::WindowShell;
use super::super::kit::{Button, ellipsis_text, hstack, icon, text_button, tip};
use super::super::plugin_ui::overlay::resolve_overlay_color;
use super::super::plugin_ui::plugin_icon_svg;
use super::super::state::PopoverKind;
use super::super::views::model_listener;
use super::anchor_wrap;
use crate::assets::Icon;
use crate::theme::ThemeTokens;

pub(super) fn render_plugin_toolbar_slot(
    model: &Entity<WindowShell>,
    visible: usize,
    t: ThemeTokens,
    cx: &App,
) -> impl IntoElement {
    let m = model.read(cx);
    let buttons: Vec<(String, iris_api::ToolbarButton)> = m
        .visible_toolbar_buttons()
        .into_iter()
        .take(visible)
        .map(|(pid, b)| (pid.to_string(), b.clone()))
        .collect();
    let items = buttons.into_iter().map(|(pid, btn)| {
        let hi = btn.active || btn.accent;
        let custom_col = btn.color.as_ref().map(|c| resolve_overlay_color(c, 1.0, t));
        let tip_lbl = btn
            .tooltip
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or(&btn.label)
            .to_string();
        let stable_id = SharedString::from(format!("plugin-tb:{pid}:{}", btn.id));
        #[cfg(any(debug_assertions, feature = "devtools"))]
        let probe = super::super::chrome::plugin_button_probe(
            &m.chrome.probes.toolbar_buttons,
            &pid,
            &btn.id,
            &btn.action_id,
        );
        let act = btn.action_id;
        let icon_path = btn
            .icon
            .as_deref()
            .and_then(crate::assets::custom_icon_path);
        // `accent` tints the glyph; an orange frame on top read as a pressed primary button.
        let base = Button::ghost(stable_id, t)
            .selected(hi)
            .tooltip(tip(tip_lbl, None));
        let click = model_listener(model, move |this, _, w, cx| {
            this.invoke_plugin_action(&pid, &act, w, cx);
        });
        #[cfg(any(debug_assertions, feature = "devtools"))]
        let base = base.relative().child(probe);
        if let Some(path) = icon_path {
            let svg_icon = if let Some(col) = custom_col {
                plugin_icon_svg(path, t.icon_md, col)
            } else if hi {
                plugin_icon_svg(path, t.icon_md, t.accent)
            } else {
                plugin_icon_svg(path, t.icon_md, t.text_dim)
                    .group_hover("ghost", move |s| s.text_color(t.text))
            };
            return base.child(svg_icon).on_click(click);
        }
        let col = custom_col.unwrap_or(match (btn.accent, btn.active) {
            (true, _) => t.accent,
            (_, true) => t.text,
            _ => t.text_muted,
        });
        let glyph_col = custom_col.unwrap_or(if hi { t.accent } else { t.text_faint });
        let lbl = ellipsis_text(btn.label)
            .max_w(px((88. * t.ui_scale).round()))
            .text_size(t.text_sm)
            .text_color(col);
        base.px(px(7.))
            .gap(px(4.))
            .child(icon(Icon::Puzzle, IconSize::Sm, glyph_col, t))
            .child(lbl)
            .on_click(click)
    });

    hstack(4.).flex_none().children(items)
}

pub(super) fn step_button(
    model: &Entity<WindowShell>,
    id: &'static str,
    delta: isize,
    t: ThemeTokens,
    cx: &App,
) -> impl IntoElement {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let control = m.content_step(delta);
    let photo = control.is_photo_step();
    let glyph = if delta < 0 { Icon::Prev } else { Icon::Next };
    let reason = match (photo, delta < 0) {
        (true, true) => loc.pick("没有上一张", "No previous photo"),
        (true, false) => loc.pick("没有下一张", "No next photo"),
        (false, true) => loc.pick("没有上一项", "No previous item"),
        (false, false) => loc.pick("没有下一项", "No next item"),
    };
    Button::icon(control.element_id(id), glyph, t)
        .disabled_with_tip(
            !control.enabled(),
            reason,
            m.act_tip(control.step_label(loc), control.hint_id()),
        )
        .on_click(model_listener(model, move |this, _, window, cx| {
            this.activate_control(control, window, true, cx);
        }))
}

pub(in crate::ui) const fn playback_mode_icon(mode: OnEof) -> Icon {
    match mode {
        OnEof::Pause => Icon::Repeat,
        OnEof::Next => Icon::PlayNext,
        OnEof::RepeatAll => Icon::Repeat,
        OnEof::Loop => Icon::RepeatOne,
        OnEof::Shuffle => Icon::Shuffle,
    }
}

/// `1.0×`, `1.5×`, `1.25×`: at least one decimal, a second one only when it says something.
pub(in crate::ui) fn speed_label(speed: f64) -> String {
    let hundredths = (speed * 100.).round() as i64;
    if hundredths % 10 == 0 {
        format!("{speed:.1}×")
    } else {
        format!("{speed:.2}×")
    }
}

pub(super) fn speed_button(
    model: &Entity<WindowShell>,
    speed: f64,
    t: ThemeTokens,
    cx: &App,
) -> impl IntoElement {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let speed_pop = m.overlays.popover == Some(PopoverKind::Speed);
    let modified = (speed - 1.).abs() > 0.001;
    let tip_txt = loc.pick("倍速，右键恢复 1.0×", "Speed, right-click for 1.0×");
    let btn = text_button("speed", speed_label(speed), t, cx)
        .selected(speed_pop)
        .when(modified, |d| d.text_color(t.text))
        .tooltip(tip(tip_txt, None))
        .on_click_and_right_down(
            model_listener(model, |this, _, w, cx| {
                this.toggle_popover(PopoverKind::Speed, w, cx);
            }),
            model_listener(model, |this, _, _, cx| {
                if this.overlays.popover.is_some() {
                    this.overlays.close_popover();
                    this.touch_dock_if_visible(cx);
                }
                let (out, wb) = this.app.reset_speed();
                this.apply_remembered_playback_action(out, wb, cx);
                this.notify_ui(cx);
                cx.stop_propagation();
            }),
        );
    anchor_wrap(m.chrome.probes.popover_slot(PopoverKind::Speed), btn).on_scroll(model_listener(
        model,
        |this, ev: &ScrollEvent, _, cx| {
            let step = this
                .chrome
                .scrub
                .wheel_delta(ev, crate::ui::state::WheelTarget::SpeedButton)
                as isize;
            if step != 0 {
                let (out, wb) = this.app.step_speed(step.signum());
                this.apply_remembered_playback_action(out, wb, cx);
                this.notify_ui(cx);
            }
            cx.stop_propagation();
        },
    ))
}

#[cfg(test)]
mod tests;
