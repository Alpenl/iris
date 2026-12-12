//! Reusable playback control widgets (step buttons, loop, speed selector,
//! stream quality variant trigger, and capped plugin toolbar button slot).

use crate::ui::kit::IconSize;
use gpui::{
    App, Entity, InteractiveElement, IntoElement, MouseButton, ParentElement, ScrollWheelEvent,
    SharedString, StatefulInteractiveElement, Styled, Window, prelude::FluentBuilder, px,
};
use iris_core::{library::Kind, settings::OnEof};

use super::super::WindowShell;
use super::super::actions::CyclePlaybackMode;
use super::super::kit::{
    ellipsis_text, ghost, hstack, icon, icon_button, icon_button_disabled, icon_on_ghost,
    text_button, tip,
};
use super::super::plugin_ui::overlay::resolve_overlay_color;
use super::super::plugin_ui::{plugin_icon_svg, visible_toolbar_limit};
use super::super::state::PopoverKind;
use super::super::strings::settings::media::on_eof_label;
use super::super::views::model_listener;
use super::anchor_wrap;
use crate::assets::Icon;
use crate::theme::ThemeTokens;

/// Inline count before `+N` when the dock has room for the toolbar slot.
pub(in crate::ui) fn visible_toolbar_count_for_width(total: usize, norm_width: f32) -> usize {
    total.min(visible_toolbar_limit(norm_width))
}

pub(super) fn render_plugin_toolbar_slot(
    model: &Entity<WindowShell>,
    compact: bool,
    t: ThemeTokens,
    window: &Window,
    cx: &App,
) -> Option<impl IntoElement> {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let buttons: Vec<(String, iris_api::ToolbarButton)> = m
        .visible_toolbar_buttons()
        .into_iter()
        .map(|(pid, b)| (pid.to_string(), b.clone()))
        .collect();
    if buttons.is_empty() {
        return None;
    }
    let total = buttons.len();
    let visible = visible_toolbar_count_for_width(total, m.plugin_slot_norm_width(Some(window)));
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
        #[cfg(any(debug_assertions, feature = "devtools"))]
        let probe = super::super::chrome::toolbar_button_probe(
            &m.chrome.probes.toolbar_buttons,
            &pid,
            &btn,
        );
        let act = btn.action_id;
        let icon_path = btn
            .icon
            .as_deref()
            .and_then(crate::assets::custom_icon_path)
            .or_else(|| {
                (btn.icon.is_some() && compact).then(|| crate::assets::icon_path(Icon::Puzzle))
            });
        // `accent` tints the glyph; an orange frame on top read as a pressed primary button.
        let base = ghost(stable_id, hi, t)
            .tooltip(tip(tip_lbl, None))
            .on_click(model_listener(model, move |this, _, w, cx| {
                this.invoke_plugin_action(&pid, &act, w, cx);
            }));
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
            return base.child(svg_icon);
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
        base.px(px(if compact { 5. } else { 7. }))
            .gap(px(4.))
            .child(icon(Icon::Puzzle, IconSize::Sm, glyph_col, t))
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
    // Plugins label variants like "480P 清晰 · HEVC"; the dock shows the head (the quality),
    // the tooltip and popover carry the full label.
    let short = label
        .split(" · ")
        .next()
        .unwrap_or(&label)
        .trim()
        .to_string();
    let btn = text_button(("variants", usize::from(var_pop)), short, t, cx)
        .when(var_pop, |d| d.bg(t.selected).text_color(t.accent))
        .tooltip(tip(tip_text, None))
        .on_click(model_listener(model, |this, _, w, cx| {
            this.toggle_popover(PopoverKind::Variants, w, cx);
        }));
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
    let photo = m.playback_view().kind() == Some(Kind::Photo);
    let (glyph, label, action) = match (photo, delta < 0) {
        (true, true) => (
            Icon::Prev,
            loc.pick("上一张", "Previous Photo"),
            "photo_prev",
        ),
        (true, false) => (Icon::Next, loc.pick("下一张", "Next Photo"), "photo_next"),
        (false, true) => (Icon::Prev, loc.pick("上一个", "Previous"), "open_prev"),
        (false, false) => (Icon::Next, loc.pick("下一个", "Next"), "open_next"),
    };
    if photo && !m.can_step_photo(delta) {
        return icon_button_disabled(id, glyph, false, t).tooltip(tip(
            loc.pick("当前列表没有其他照片", "No other photos in this list"),
            None,
        ));
    }
    if !photo && !m.app.can_step_media(delta) {
        return icon_button_disabled(id, glyph, false, t).tooltip(tip(
            loc.pick("当前列表仅有一项", "Only one item in list"),
            None,
        ));
    }
    icon_button(id, glyph, false, t)
        .tooltip(m.act_tip(label, action))
        .on_click(model_listener(model, move |this, _, w, cx| {
            this.dispatch_action_id(action, w, cx);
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

pub(super) fn playback_mode_button(
    model: &Entity<WindowShell>,
    mode: OnEof,
    is_live: bool,
    t: ThemeTokens,
    cx: &App,
) -> impl IntoElement {
    let m = model.read(cx);
    let loc = m.ui_locale();
    if is_live {
        return icon_button_disabled("loop", Icon::Repeat, false, t)
            .tooltip(tip(
                loc.pick(
                    "直播流不支持循环模式",
                    "Loop modes unavailable for live streams",
                ),
                None,
            ))
            .into_any_element();
    }
    let pop_open = m.overlays.popover == Some(PopoverKind::PlaybackMode);
    let active = mode != OnEof::Pause;
    let glyph = playback_mode_icon(mode);
    let slot = m.chrome.probes.anchor_loop.clone();
    let tip_txt = format!(
        "{} · {} · {}",
        loc.pick("播放模式", "Playback Mode"),
        on_eof_label(loc, mode),
        loc.pick("点击选择，右键切换", "Click to pick, right-click to cycle"),
    );
    let btn = ghost(
        ("loop", (mode as usize) * 2 + usize::from(pop_open)),
        active || pop_open,
        t,
    )
    .child(if active {
        icon(glyph, IconSize::Md, t.accent, t)
    } else {
        icon_on_ghost(glyph, if pop_open { t.text } else { t.text_dim }, t)
    })
    .tooltip(tip(tip_txt, m.key_hint("cycle_playback_mode")))
    .on_click(model_listener(model, |this, _, w, cx| {
        this.toggle_popover(PopoverKind::PlaybackMode, w, cx);
    }))
    .on_mouse_down(
        MouseButton::Right,
        model_listener(model, |this, _, w, cx| {
            if this.overlays.popover.take().is_some() {
                this.overlays.popover_index = None;
                this.touch_dock_if_visible(cx);
            }
            this.cycle_playback_mode(&CyclePlaybackMode, w, cx);
            cx.stop_propagation();
        }),
    );
    anchor_wrap(slot, btn).into_any_element()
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
    let slot = m.chrome.probes.anchor_speed.clone();
    let tip_txt = loc.pick(
        "播放速度 · 点击选择，右键还原 1.0×",
        "Playback Speed · Click to pick, right-click for 1.0×",
    );
    let btn = text_button(
        ("speed", usize::from(speed_pop) * 2 + usize::from(modified)),
        format!("{speed:.2}×"),
        t,
        cx,
    )
    .whitespace_nowrap()
    .when(speed_pop, |d| {
        d.bg(t.selected)
            .text_color(if modified { t.accent } else { t.text })
    })
    .when(!speed_pop && modified, |d| d.text_color(t.accent))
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
