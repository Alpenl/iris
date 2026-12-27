//! Reusable playback control widgets (step buttons, loop, speed selector,
//! stream quality variant trigger, and capped plugin toolbar button slot).

use crate::ui::kit::IconSize;
use gpui::{
    App, Entity, InteractiveElement, IntoElement, ParentElement, ScrollEvent, SharedString, Styled,
    prelude::FluentBuilder, px,
};
use iris_core::{library::Kind, settings::OnEof};

use super::super::WindowShell;
use super::super::actions::CyclePlaybackMode;
use super::super::kit::{Button, ellipsis_text, hstack, icon, text_button, tip};
use super::super::plugin_ui::overlay::resolve_overlay_color;
use super::super::plugin_ui::plugin_icon_svg;
use super::super::state::PopoverKind;
use super::super::strings::settings::media::on_eof_label;
use super::super::views::model_listener;
use super::anchor_wrap;
use crate::assets::Icon;
use crate::theme::ThemeTokens;

pub(super) fn render_plugin_toolbar_slot(
    model: &Entity<WindowShell>,
    compact: bool,
    t: ThemeTokens,
    visible: usize,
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
            .and_then(crate::assets::custom_icon_path)
            .or_else(|| {
                (btn.icon.is_some() && compact).then(|| crate::assets::icon_path(Icon::Puzzle))
            });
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
        base.px(px(if compact { 5. } else { 7. }))
            .gap(px(4.))
            .child(icon(Icon::Puzzle, IconSize::Sm, glyph_col, t))
            .child(lbl)
            .on_click(click)
    });

    let overflow_btn = (overflow > 0).then(|| {
        let pop_open = m.overlays.popover == Some(PopoverKind::PluginOverflow);
        let btn = text_button("plugin-tb-overflow", format!("+{overflow}"), t, cx)
            .selected(pop_open)
            .accent_when_selected(true)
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
        anchor_wrap(
            m.chrome.probes.popover_slot(PopoverKind::PluginOverflow),
            btn,
        )
    });

    Some(
        hstack(if compact { 2. } else { 3. })
            .children(items)
            .children(overflow_btn),
    )
}

impl WindowShell {
    pub(in crate::ui) fn stream_variant_control_label(&self) -> Option<String> {
        let meta = self.app.switchable_stream()?;
        Some(meta.reported_variant_index().map_or_else(
            || self.ui_locale().pick("未报告", "Unreported").to_owned(),
            |i| meta.variants[i].label.clone(),
        ))
    }
}

pub(super) fn render_variant_selector(
    model: &Entity<WindowShell>,
    t: ThemeTokens,
    cx: &App,
) -> Option<impl IntoElement> {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let label = m.stream_variant_control_label()?;
    let var_pop = m.overlays.popover == Some(PopoverKind::Variants);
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
    let btn = text_button("variants", short, t, cx)
        .selected(var_pop)
        .accent_when_selected(true)
        .tooltip(tip(tip_text, None))
        .on_click(model_listener(model, |this, _, w, cx| {
            this.toggle_popover(PopoverKind::Variants, w, cx);
        }));
    Some(anchor_wrap(
        m.chrome.probes.popover_slot(PopoverKind::Variants),
        btn,
    ))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum StepButtonMode {
    Photo,
    Media,
}

/// Selects whether the bottom dock prev/next buttons step photo-only (`photo_prev`/`photo_next`)
/// or step across all items in the active playback list/queue (`open_prev`/`open_next`).
///
/// An unfiltered active manual queue (`is_queue_active`) drives mixed-media playback (`5 / 6`),
/// so dock prev/next align with `PageUp`/`PageDown` instead of greying out on a lone photo (#347).
/// Directory photo browsing and active photo culling filters stay photo-only.
pub(super) const fn step_button_mode(
    kind: Option<Kind>,
    queue_active: bool,
    photo_filter_active: bool,
) -> StepButtonMode {
    if matches!(kind, Some(Kind::Photo)) && (!queue_active || photo_filter_active) {
        StepButtonMode::Photo
    } else {
        StepButtonMode::Media
    }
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
    let mode = step_button_mode(
        m.viewport_media_kind(),
        m.app.photo_queue_active(),
        m.catalog().photo_filter().active(),
    );
    let photo = mode == StepButtonMode::Photo;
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
    let generation = m.playback().load_generation();
    let directory = m.catalog().dir_generation();
    let queue = m.catalog().queue().revision();
    let filter = m.catalog().photo_filter();
    let can_step = move |this: &WindowShell| {
        let kind = this.viewport_media_kind();
        let current_mode = step_button_mode(
            kind,
            this.app.photo_queue_active(),
            this.catalog().photo_filter().active(),
        );
        if current_mode != mode
            || this.playback().load_generation() != generation
            || this.catalog().dir_generation() != directory
            || this.catalog().queue().revision() != queue
            || this.catalog().photo_filter() != filter
        {
            return false;
        }
        match current_mode {
            StepButtonMode::Photo => kind == Some(Kind::Photo) && this.can_step_photo(delta),
            StepButtonMode::Media => kind.is_some() && this.app.can_step_media(delta),
        }
    };
    let available = can_step(m);
    let reason = match (photo, delta < 0) {
        (true, true) => loc.pick("没有可浏览的上一张照片", "No previous photo available"),
        (true, false) => loc.pick("没有可浏览的下一张照片", "No next photo available"),
        (false, true) => loc.pick("没有可播放的上一个媒体", "No previous item available"),
        (false, false) => loc.pick("没有可播放的下一个媒体", "No next item available"),
    };
    // GPUI caches a visible tooltip by element ID. Invalidate it when the
    // navigation target or the explanation for a blocked step changes.
    Button::icon(
        (id, usize::from(photo) * 2 + usize::from(available)),
        glyph,
        t,
    )
    .disabled_with_tip(!available, reason, m.act_tip(label, action))
    .on_click(model_listener(model, move |this, _, w, cx| {
        if can_step(this) {
            this.dispatch_action_id(action, w, cx);
        }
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
    let pop_open = m.overlays.popover == Some(PopoverKind::PlaybackMode);
    let active = !is_live && mode != OnEof::Pause;
    let glyph = if is_live {
        Icon::Repeat
    } else {
        playback_mode_icon(mode)
    };
    let tip_txt = format!(
        "{} · {} · {}",
        loc.pick("播放模式", "Playback Mode"),
        on_eof_label(loc, mode),
        loc.pick("点击选择，右键切换", "Click to pick, right-click to cycle"),
    );
    // Only the mode/live explanation changes the tooltip, not the popover.
    let tip_key = if is_live { 0 } else { 1 + mode as usize };
    let btn = Button::icon(("loop", tip_key), glyph, t)
        .selected(active || (!is_live && pop_open))
        .accent_when_selected(active)
        .disabled_with_tip(
            is_live,
            loc.pick(
                "直播流不支持循环模式",
                "Loop modes unavailable for live streams",
            ),
            tip(tip_txt, None),
        )
        .on_click_and_right_down(
            model_listener(model, |this, _, w, cx| {
                if !this.playback_view().state().is_live {
                    this.toggle_popover(PopoverKind::PlaybackMode, w, cx);
                }
            }),
            model_listener(model, |this, _, w, cx| {
                cx.stop_propagation();
                if this.playback_view().state().is_live {
                    return;
                }
                if this.overlays.popover.take().is_some() {
                    this.overlays.popover_index = None;
                    this.touch_dock_if_visible(cx);
                }
                this.cycle_playback_mode(&CyclePlaybackMode, w, cx);
            }),
        );
    anchor_wrap(m.chrome.probes.popover_slot(PopoverKind::PlaybackMode), btn)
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
    let tip_txt = loc.pick(
        "播放速度 · 点击选择，右键还原 1.0×",
        "Playback Speed · Click to pick, right-click for 1.0×",
    );
    let btn = text_button("speed", format!("{speed:.2}×"), t, cx)
        .selected(speed_pop)
        .accent_when_selected(modified)
        .when(!speed_pop && modified, |d| d.text_color(t.accent))
        .tooltip(tip(tip_txt, None))
        .on_click_and_right_down(
            model_listener(model, |this, _, w, cx| {
                this.toggle_popover(PopoverKind::Speed, w, cx);
            }),
            model_listener(model, |this, _, _, cx| {
                if this.overlays.popover.take().is_some() {
                    this.overlays.popover_index = None;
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
