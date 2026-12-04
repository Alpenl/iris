//! Declarative slot-based renderer for [`iris_api::LayoutItem`] and all 39 [`HostControlId`]s,
//! shared between the titlebar and every dock bar (video / audio / photo / fullscreen).

mod media_controls;
mod titlebar_controls;

use gpui::{
    AnyElement, App, Entity, InteractiveElement, IntoElement, MouseButton, ParentElement,
    SharedString, StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder, px,
};
use iris_api::{ControlDisplayStyle, HostControlId, LayoutItem, TimelineStyle};
use iris_core::player::format_time;

use super::super::WindowShell;
use super::super::kit::{badge_pill, ghost, hstack, icon_on_ghost, tip};
use super::super::views::model_listener;
use super::dock_sep;
use super::fields::render_plugin_toolbar_slot;
use crate::assets::Icon;
use crate::theme::{FONT_MONO, ThemeTokens};

#[derive(Clone, Copy)]
pub(in crate::ui) struct BarRenderCtx {
    pub(in crate::ui) avail_w: f32,
    pub(in crate::ui) compact: bool,
    pub(in crate::ui) modal_open: bool,
    pub(in crate::ui) timeline_style: TimelineStyle,
}

impl BarRenderCtx {
    fn max_priority(self) -> u8 {
        if self.avail_w < if self.compact { 420. } else { 460. } {
            0
        } else if self.avail_w < if self.compact { 520. } else { 580. } {
            1
        } else if self.avail_w < if self.compact { 640. } else { 700. } {
            2
        } else {
            u8::MAX
        }
    }

    fn narrow(self) -> bool {
        self.avail_w < if self.compact { 560. } else { 640. }
    }

    fn tiny(self) -> bool {
        self.avail_w < if self.compact { 440. } else { 500. }
    }
}

pub(in crate::ui) fn render_bar_items(
    model: &Entity<WindowShell>,
    items: &[LayoutItem],
    bar_ctx: BarRenderCtx,
    t: ThemeTokens,
    window: Option<&Window>,
    cx: &App,
    prefix: &str,
) -> Vec<AnyElement> {
    let mut out = Vec::with_capacity(items.len());
    let max_prio = bar_ctx.max_priority();
    for (idx, item) in items.iter().enumerate() {
        let key = format!("{prefix}:{idx}");
        match item {
            LayoutItem::Control {
                id,
                style,
                priority,
            } => {
                if *priority > max_prio {
                    continue;
                }
                if let Some(el) =
                    render_host_control(model, *id, *style, bar_ctx, &key, t, window, cx)
                {
                    out.push(el);
                }
            }
            LayoutItem::ActionButton {
                action,
                alt_action,
                icon: icon_name,
                label,
                priority,
            } => {
                if *priority > max_prio {
                    continue;
                }
                out.push(render_action_button(
                    model,
                    &key,
                    action,
                    alt_action.as_deref(),
                    icon_name.as_deref(),
                    label.as_deref(),
                    bar_ctx,
                    t,
                    cx,
                ));
            }
            LayoutItem::Spacer => {
                out.push(div().flex_1().min_w(px(4.)).into_any_element());
            }
            LayoutItem::Separator => {
                out.push(dock_sep(bar_ctx.compact, t).into_any_element());
            }
            LayoutItem::Group { items: inner, pill } => {
                let children = render_bar_items(model, inner, bar_ctx, t, window, cx, &key);
                if !children.is_empty() {
                    let grp = hstack(if bar_ctx.compact { 1. } else { 2. })
                        .when(*pill, |d| {
                            d.px(px(4.))
                                .rounded(t.radius_md)
                                .bg(t.panel)
                                .border_1()
                                .border_color(t.line)
                        })
                        .children(children);
                    out.push(grp.into_any_element());
                }
            }
            LayoutItem::PluginStatusSlot => {
                if !bar_ctx.tiny()
                    && let Some(el) = super::super::plugin_ui::render_plugin_status_slot(model, cx)
                {
                    out.push(el.into_any_element());
                }
            }
            LayoutItem::PluginToolbarSlot => {
                if !bar_ctx.tiny()
                    && let Some(el) = render_plugin_toolbar_slot(model, bar_ctx.compact, t, cx)
                {
                    out.push(el.into_any_element());
                }
            }
        }
    }
    out
}

fn resolve_action_title(m: &WindowShell, action: &str) -> String {
    if let Some(rest) = action.strip_prefix("plugin:")
        && let Some((pid, cid)) = rest.split_once(':')
    {
        return m
            .plugins()
            .commands()
            .into_iter()
            .find(|(p, _, cmd)| *p == pid && cmd.id == cid)
            .map(|(_, _, cmd)| cmd.title.clone())
            .unwrap_or_else(|| cid.to_string());
    }
    super::super::strings::actions::action_title(m.ui_locale(), action).to_string()
}

#[allow(clippy::too_many_arguments)]
fn render_action_button(
    model: &Entity<WindowShell>,
    key: &str,
    action: &str,
    alt_action: Option<&str>,
    icon_name: Option<&str>,
    label: Option<&str>,
    bar_ctx: BarRenderCtx,
    t: ThemeTokens,
    cx: &App,
) -> AnyElement {
    let m = model.read(cx);
    let act_left = action.to_string();
    let act_right = alt_action.map(str::to_string);
    let title = label
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| resolve_action_title(m, action));
    let loc = m.ui_locale();
    let tooltip_txt = if let Some(alt) = alt_action {
        let alt_title = resolve_action_title(m, alt);
        match loc {
            iris_core::locale::UiLocale::ZhHans => format!("{title}（右键：{alt_title}）"),
            iris_core::locale::UiLocale::En => format!("{title} (Right-click: {alt_title})"),
        }
    } else {
        title.clone()
    };
    let mapped_icon = icon_name.and_then(Icon::from_name);
    let btn_id = SharedString::from(format!("act-btn:{key}:{action}"));
    let mut base = ghost(btn_id, false, t)
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .tooltip(tip(tooltip_txt, m.key_hint(action)))
        .when(!bar_ctx.modal_open, |d| {
            d.on_click(model_listener(model, move |this, _, w, cx| {
                this.dispatch_action_id(&act_left, w, cx);
            }))
        });
    if let Some(alt) = act_right
        && !bar_ctx.modal_open
    {
        base = base.on_mouse_down(
            MouseButton::Right,
            model_listener(model, move |this, _, w, cx| {
                this.dispatch_action_id(&alt, w, cx);
                cx.stop_propagation();
            }),
        );
    }
    match (mapped_icon, label.filter(|s| !s.is_empty())) {
        (Some(glyph), Some(lbl)) if !bar_ctx.compact => base
            .px(px(6.))
            .gap(px(4.))
            .child(icon_on_ghost(glyph, t.text_dim, t))
            .child(div().text_size(t.text_sm).child(lbl.to_string()))
            .into_any_element(),
        (Some(glyph), _) => base
            .child(icon_on_ghost(glyph, t.text_dim, t))
            .into_any_element(),
        (None, _) => base
            .px(px(6.))
            .text_size(t.text_sm)
            .child(title)
            .into_any_element(),
    }
}

#[allow(clippy::too_many_arguments)]
fn render_host_control(
    model: &Entity<WindowShell>,
    id: HostControlId,
    style: ControlDisplayStyle,
    bar_ctx: BarRenderCtx,
    key: &str,
    t: ThemeTokens,
    window: Option<&Window>,
    cx: &App,
) -> Option<AnyElement> {
    use HostControlId::*;
    match id {
        Brand | Breadcrumb | MediaMeta | UpdateBadge | PresetSwitcher | AlwaysOnTop
        | SidebarToggle | CommandPalette | Settings | Fullscreen => {
            titlebar_controls::render_titlebar_control(
                model,
                id,
                style,
                bar_ctx.modal_open,
                key,
                t,
                cx,
            )
        }
        _ => media_controls::render_media_control(model, id, style, bar_ctx, key, t, window, cx),
    }
}

pub(super) fn render_time_readout(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    show_total: bool,
    compact: bool,
    t: ThemeTokens,
) -> AnyElement {
    let state = m.playback_view().state();
    let rem = m.chrome.show_remaining;
    let scrub = &m.chrome.scrub;
    let shown_pos = scrub
        .seek_preview_ratio
        .filter(|_| scrub.seeking && state.duration > 0.)
        .map_or(state.time_pos, |r| r as f64 * state.duration);
    let second_time = if state.duration <= 0. {
        "--:--".into()
    } else if rem {
        format!("-{}", format_time((state.duration - shown_pos).max(0.)))
    } else {
        format_time(state.duration)
    };
    let loc = m.ui_locale();
    if state.is_live {
        return div()
            .id("live-badge")
            .ml(px(if compact { 2. } else { 4. }))
            .tooltip(tip(loc.pick("实时直播流", "Live Stream"), None))
            .child(badge_pill("● LIVE", true, t))
            .into_any_element();
    }
    let tip_lbl = if rem {
        loc.pick("点击显示总时长", "Click to show total duration")
    } else {
        loc.pick("点击显示剩余时间", "Click to show remaining time")
    };
    hstack(if compact { 4. } else { 5. })
        .id(("time-readout", usize::from(rem)))
        .h(t.control_h_md)
        .ml(px(if compact { 2. } else { 4. }))
        .px(px(if compact { 4. } else { 6. }))
        .rounded(t.radius_sm)
        .cursor_pointer()
        .hover(|s| s.bg(t.hover))
        .font_family(FONT_MONO)
        .text_size(t.text_md)
        .tooltip(tip(tip_lbl, None))
        .on_click(model_listener(model, |this, _, _, cx| {
            this.chrome.show_remaining = !this.chrome.show_remaining;
            this.notify_ui(cx);
        }))
        .child(div().text_color(t.text).child(format_time(shown_pos)))
        .when(show_total, |d| {
            d.child(div().text_color(t.text_faint).child("/"))
                .child(div().text_color(t.text_dim).child(second_time))
        })
        .into_any_element()
}
