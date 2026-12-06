//! Reusable playback control widgets (step buttons, loop, speed selector,
//! stream quality variant trigger, and capped plugin toolbar button slot).

use gpui::{
    App, Entity, InteractiveElement, IntoElement, MouseButton, ParentElement, ScrollWheelEvent,
    SharedString, StatefulInteractiveElement, Styled, div, prelude::FluentBuilder, px,
};

use super::super::WindowShell;
use super::super::actions::ToggleLoop;
use super::super::kit::{ghost, hstack, icon, icon_button, icon_button_disabled, text_button, tip};
use super::super::plugin_ui::overlay::resolve_overlay_color;
use super::super::plugin_ui::{plugin_icon_svg, visible_toolbar_limit};
use super::super::state::PopoverKind;
use super::super::views::model_listener;
use super::anchor_wrap;
use crate::assets::Icon;
use crate::theme::{ThemeFonts, ThemeTokens};

/// Minimum baseline plugin toolbar buttons rendered inline on narrow docks before `+N`.
pub(in crate::ui) const MAX_VISIBLE_TOOLBAR_BUTTONS: usize = 4;

#[cfg(test)]
pub(in crate::ui) fn visible_toolbar_count(total: usize) -> usize {
    total.min(MAX_VISIBLE_TOOLBAR_BUTTONS)
}

/// Width-responsive visible plugin toolbar button count (`4` / `8` / `12`) matching the dock.
pub(in crate::ui) fn visible_toolbar_count_for_width(total: usize, norm_width: f32) -> usize {
    total.min(visible_toolbar_limit(norm_width))
}

pub(super) fn render_plugin_toolbar_slot(
    model: &Entity<WindowShell>,
    compact: bool,
    t: ThemeTokens,
    cx: &App,
) -> Option<impl IntoElement> {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let buttons: Vec<(String, iris_api::ToolbarButton)> = m
        .plugins()
        .toolbar_buttons()
        .into_iter()
        .map(|(pid, b)| (pid.to_string(), b.clone()))
        .collect();
    if buttons.is_empty() {
        return None;
    }
    let total = buttons.len();
    let visible = visible_toolbar_count_for_width(total, m.plugin_slot_norm_width(None));
    let overflow = total.saturating_sub(visible);

    let items = buttons.into_iter().take(visible).map(|(pid, btn)| {
        let hi = btn.active || btn.accent;
        let custom_col = btn.color.as_ref().map(|c| resolve_overlay_color(c, 1.0, t));
        let tip_lbl = btn
            .tooltip
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or(&btn.label)
            .to_string();
        let stable_id = SharedString::from(format!("plugin-tb:{pid}:{}", btn.id));
        let act = btn.action_id;
        let icon_path = btn
            .icon
            .as_deref()
            .and_then(crate::assets::custom_icon_path)
            .or_else(|| {
                (btn.icon.is_some() && compact).then(|| crate::assets::icon_path(Icon::Puzzle))
            });
        let base = ghost(stable_id, hi, t)
            .rounded(t.radius_md)
            .when(btn.accent, |d| {
                d.border_1().border_color(custom_col.unwrap_or(t.accent))
            })
            .tooltip(tip(tip_lbl, None))
            .on_click(model_listener(model, move |this, _, w, cx| {
                this.invoke_plugin_action(&pid, &act, w, cx);
            }));
        if let Some(path) = icon_path {
            let svg_icon = if let Some(col) = custom_col {
                plugin_icon_svg(path, if hi { 15. } else { 16. }, col)
            } else if hi {
                plugin_icon_svg(path, 15., t.accent)
            } else {
                plugin_icon_svg(path, 16., t.text_dim)
                    .group_hover("ghost", move |s| s.text_color(t.text))
            };
            return base.child(svg_icon);
        }
        let col = custom_col.unwrap_or(match (btn.accent, btn.active) {
            (true, _) => t.accent,
            (_, true) => t.text,
            _ => t.text_muted,
        });
        let glyph_col = custom_col.unwrap_or(if hi { t.accent } else { t.text_faint });
        let lbl = div()
            .max_w(px(88.))
            .min_w(px(0.))
            .line_clamp(1)
            .text_ellipsis()
            .text_size(t.text_sm)
            .text_color(col)
            .child(btn.label);
        base.px(px(if compact { 5. } else { 7. }))
            .gap(px(4.))
            .child(icon(Icon::Puzzle, 12., glyph_col))
            .child(lbl)
    });

    let overflow_btn = (overflow > 0).then(|| {
        let pop_open = m.overlays.popover == Some(PopoverKind::PluginOverflow);
        let slot = m.chrome.probes.anchor_plugin_overflow.clone();
        let btn = text_button(
            ("plugin-tb-overflow", usize::from(pop_open)),
            format!("+{overflow}"),
            t,
            cx,
        )
        .whitespace_nowrap()
        .rounded(t.radius_md)
        .border_1()
        .border_color(if pop_open { t.accent } else { t.line_strong })
        .when(pop_open, |d| d.bg(t.selected).text_color(t.accent))
        .tooltip(tip(
            loc.pick("更多插件工具栏操作", "More Plugin Toolbar Actions"),
            None,
        ))
        .on_click(model_listener(model, |this, _, w, cx| {
            if this.overlays.popover == Some(PopoverKind::PluginOverflow)
                && this.plugin_ui.overflow_from_status
            {
                this.plugin_ui.overflow_from_status = false;
                this.notify_ui(cx);
            } else {
                this.plugin_ui.overflow_from_status = false;
                this.toggle_popover(PopoverKind::PluginOverflow, w, cx);
            }
        }));
        anchor_wrap(slot, btn)
    });

    Some(
        hstack(if compact { 2. } else { 3. })
            .pr(px(if compact { 2. } else { 4. }))
            .children(items)
            .children(overflow_btn),
    )
}

pub(super) fn render_variant_selector(
    model: &Entity<WindowShell>,
    t: ThemeTokens,
    cx: &App,
) -> Option<impl IntoElement> {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let meta = m.plugins().active_stream_meta()?;
    if meta
        .plugin_id
        .as_deref()
        .is_some_and(|pid| !m.plugins().is_ready(pid))
        || m.playback_view().current_media_uri().is_none()
    {
        return None;
    }
    let label = meta
        .active_variant
        .as_deref()
        .and_then(|aid| meta.variants.iter().find(|v| v.id == aid))
        .or_else(|| meta.variants.first())
        .map(|v| v.label.clone())?;
    let var_pop = m.overlays.popover == Some(PopoverKind::Variants);
    let slot = m.chrome.probes.anchor_variants.clone();
    let tip_text = format!(
        "{} · {label}",
        loc.pick("切换清晰度 / 播放线路", "Switch Quality / Stream")
    );
    let btn = ghost(("variants", usize::from(var_pop)), var_pop, t)
        .px(px(6.))
        .rounded(t.radius_md)
        .border_1()
        .border_color(if var_pop { t.accent } else { t.line_strong })
        .font_family(ThemeFonts::of(cx).mono)
        .text_size(t.text_sm)
        .when(var_pop, |d| d.bg(t.selected).text_color(t.accent))
        .when(!var_pop, |d| d.text_color(t.text))
        .tooltip(tip(tip_text, None))
        .on_click(model_listener(model, |this, _, w, cx| {
            this.toggle_popover(PopoverKind::Variants, w, cx);
        }))
        .child(
            div()
                .max_w(px((96. * t.ui_scale).round()))
                .min_w(px(0.))
                .line_clamp(1)
                .text_ellipsis()
                .child(label),
        );
    Some(anchor_wrap(slot, btn))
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
    let (glyph, lbl, act) = if delta < 0 {
        (Icon::Prev, loc.pick("上一个", "Previous"), "open_prev")
    } else {
        (Icon::Next, loc.pick("下一个", "Next"), "open_next")
    };
    if !m.app.can_step_media(delta) {
        return icon_button_disabled(id, glyph, false, t).tooltip(tip(
            loc.pick("当前列表仅有一项", "Only one item in list"),
            None,
        ));
    }
    icon_button(id, glyph, false, t)
        .tooltip(m.act_tip(lbl, act))
        .on_click(model_listener(model, move |this, _, _, cx| {
            this.step(delta, true, cx);
        }))
}

pub(super) fn loop_button(
    model: &Entity<WindowShell>,
    looping: bool,
    t: ThemeTokens,
    cx: &App,
) -> impl IntoElement {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let lbl = if looping {
        loc.pick("关闭单曲循环", "Disable Loop")
    } else {
        loc.pick("单曲循环", "Loop")
    };
    icon_button(("loop", usize::from(looping)), Icon::Repeat, looping, t)
        .tooltip(m.act_tip(lbl, "toggle_loop"))
        .on_click(model_listener(model, |this, _, w, cx| {
            this.toggle_loop(&ToggleLoop, w, cx);
        }))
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
    let slot = m.chrome.probes.anchor_speed.clone();
    let tip_txt = loc.pick(
        "播放速度 · 点击选择，右键还原 1.0×",
        "Playback Speed · Click to pick, right-click for 1.0×",
    );
    let btn = text_button(
        ("speed", usize::from(speed_pop)),
        format!("{speed:.2}×"),
        t,
        cx,
    )
    .whitespace_nowrap()
    .when(speed_pop, |d| d.bg(t.selected).text_color(t.text))
    .when((speed - 1.).abs() > 0.001, |d| d.text_color(t.text))
    .tooltip(tip(tip_txt, m.paired_key_hint("speed_down", "speed_up")))
    .on_click(model_listener(model, |this, _, w, cx| {
        this.toggle_popover(PopoverKind::Speed, w, cx);
    }))
    .on_mouse_down(
        MouseButton::Right,
        model_listener(model, |this, _, _, cx| {
            if this.overlays.popover.take().is_some() {
                this.overlays.popover_index = None;
                this.touch_dock_if_visible(cx);
            }
            let out = this.app.playback_mut().reset_speed();
            this.apply_playback_action(out, cx);
            this.notify_ui(cx);
            cx.stop_propagation();
        }),
    )
    .on_scroll_wheel(model_listener(
        model,
        |this, ev: &ScrollWheelEvent, _, cx| {
            let step = this.damped_wheel_steps(ev, 36.);
            if step != 0 {
                let out = this.app.playback_mut().step_speed(step.signum());
                this.apply_playback_action(out, cx);
                this.notify_ui(cx);
            }
            cx.stop_propagation();
        },
    ));
    anchor_wrap(slot, btn)
}

#[cfg(test)]
mod tests;
