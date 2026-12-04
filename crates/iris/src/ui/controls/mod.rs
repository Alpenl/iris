//! Declarative responsive control bar (`render_dock`): supports single/dual rows,
//! top/bottom docked or floating placement, optional floating pill max width,
//! seam/embedded/pill timelines, and volume bar.

mod fields;
mod layout_render;
mod timeline;

use std::cell::Cell;
use std::rc::Rc;

use gpui::{
    App, Bounds, Div, Entity, InteractiveElement, IntoElement, MouseButton, MouseDownEvent,
    ParentElement, Pixels, ScrollWheelEvent, StatefulInteractiveElement, Styled, Window, canvas,
    div, prelude::FluentBuilder, px,
};
use iris_api::{BarPlacement, HostControlId, LayoutItem, TimelineStyle};
use iris_core::library::Kind;

pub(in crate::ui) use layout_render::{BarRenderCtx, render_bar_items};

use super::WindowShell;
use super::actions::ToggleMute;
use super::kit::{icon_button, separator, tip};
use super::views::model_listener;
use crate::assets::Icon;
use crate::theme::{FONT_MONO, ThemeTokens};

fn anchor_wrap(
    slot: Rc<Cell<Option<Bounds<Pixels>>>>,
    child: impl IntoElement,
) -> impl IntoElement {
    div().relative().flex_none().child(child).child(
        canvas(move |b, _, _| slot.set(Some(b)), |_, _, _, _| {})
            .absolute()
            .size_full(),
    )
}

fn dock_sep(compact: bool, t: ThemeTokens) -> Div {
    if compact {
        div().flex_none().w(px(1.)).h(px(14.)).mx(px(3.)).bg(t.line)
    } else {
        separator(t)
    }
}

fn bar_has_inline_timeline(rows: &[Vec<LayoutItem>]) -> bool {
    fn walk(items: &[LayoutItem]) -> bool {
        items.iter().any(|item| match item {
            LayoutItem::Control {
                id: HostControlId::Timeline,
                ..
            } => true,
            LayoutItem::Group { items, .. } => walk(items),
            _ => false,
        })
    }
    rows.iter().any(|row| walk(row))
}

impl WindowShell {
    pub(in crate::ui) fn act_tip(
        &self,
        label: impl Into<gpui::SharedString>,
        action_id: &str,
    ) -> impl Fn(&mut Window, &mut App) -> gpui::AnyView + 'static {
        tip(label, self.key_hint(action_id))
    }

    fn dock_available_width(&self, window: &Window) -> f32 {
        let total = f32::from(window.viewport_size().width);
        let base = if !self.chrome.fullscreen && self.settings().directory_open {
            (total - self.settings().directory_width).max(0.)
        } else {
            total
        };
        if let Some(max_w) = self.effective_active_dock().floating_max_width {
            base.min(max_w)
        } else {
            base
        }
    }
}

pub(in crate::ui) fn render_dock(
    model: &Entity<WindowShell>,
    floating: bool,
    window: &Window,
    cx: &App,
) -> impl IntoElement + use<> {
    let m = model.read(cx);
    let t = ThemeTokens::of(cx);
    let bar = m.effective_active_dock();
    let kind = m.playback_view().kind();
    let compact = m.effective_compact_controls();
    let avail_w = m.dock_available_width(window);
    let bar_ctx = BarRenderCtx {
        avail_w,
        compact,
        modal_open: m.has_active_modal(),
        timeline_style: bar.timeline_style,
    };
    let is_top = matches!(
        bar.placement,
        BarPlacement::TopDocked | BarPlacement::TopFloating
    );
    let has_inline_timeline = bar_has_inline_timeline(&bar.rows);
    let show_seam_timeline = matches!(kind, Some(Kind::Video | Kind::Audio))
        && bar.timeline_style == TimelineStyle::Seam
        && !has_inline_timeline;
    let total_h = m.effective_dock_height(t);
    let pad_x = if compact { 5. } else { 8. };
    let gap_x = if compact { 2. } else { 4. };

    let rendered_rows: Vec<_> = bar
        .rows
        .iter()
        .enumerate()
        .map(|(row_ix, items)| {
            let children = render_bar_items(
                model,
                items,
                bar_ctx,
                t,
                Some(window),
                cx,
                &format!("dk-{row_ix}"),
            );
            let timeline_only = items.len() == 1
                && matches!(
                    items[0],
                    LayoutItem::Control {
                        id: HostControlId::Timeline,
                        ..
                    }
                );
            div()
                .id(("dock-row", row_ix))
                .w_full()
                .when(timeline_only, |d| d.h(px(22.)).px(px(pad_x + 2.)))
                .when(!timeline_only, |d| {
                    d.flex_1().min_h(t.control_h_md).px(px(pad_x))
                })
                .flex()
                .items_center()
                .gap(px(gap_x))
                .children(children)
        })
        .collect();

    let timeline = show_seam_timeline.then(|| timeline::render_timeline(model, is_top, t, cx));
    let capsule = floating && bar.floating_max_width.is_some();

    div()
        .relative()
        .w_full()
        .h(px(total_h.max(f32::from(t.dock_h))))
        .flex_none()
        .flex()
        .flex_col()
        .justify_center()
        .when(capsule, |d| {
            d.rounded(t.radius_lg)
                .bg(t.overlay)
                .border_1()
                .border_color(t.line_strong)
        })
        .when(!floating, |d| {
            d.bg(t.dock_bg).when(!show_seam_timeline, |d| {
                if is_top {
                    d.border_b_1().border_color(t.line)
                } else {
                    d.border_t_1().border_color(t.line)
                }
            })
        })
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .children(rendered_rows)
        .children(timeline)
}

pub(super) fn render_volume(
    model: &Entity<WindowShell>,
    narrow: bool,
    compact: bool,
    t: ThemeTokens,
    cx: &App,
) -> impl IntoElement {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let state = m.playback_view().state();
    let volume = state.volume;
    let max_vol = m.settings().max_volume();
    let muted = state.muted;
    let boosted = !muted && volume > 100.5;
    let filled = if muted {
        0
    } else {
        ((volume / max_vol) * 10.).round().clamp(0., 10.) as usize
    };
    let vol_slot = m.chrome.probes.vol_bounds.clone();
    let mute_hint = m.key_hint("toggle_mute");
    let vol_hint = m.key_hint("volume_up");
    div()
        .id("volume")
        .group("volume")
        .h(t.control_h_md)
        .flex()
        .items_center()
        .gap(px(if compact { 2. } else { 4. }))
        .on_scroll_wheel(model_listener(
            model,
            |this, ev: &ScrollWheelEvent, _, cx| {
                let delta = this.damped_volume_delta(ev);
                if delta.abs() >= 0.5 {
                    this.adjust_volume_by(delta, cx);
                }
                cx.stop_propagation();
            },
        ))
        .child(
            icon_button(
                ("mute", usize::from(muted)),
                if muted || volume <= 0.5 {
                    Icon::VolumeMute
                } else {
                    Icon::Volume
                },
                muted,
                t,
            )
            .tooltip(tip(
                if muted {
                    loc.pick("取消静音", "Unmute")
                } else {
                    loc.pick("静音", "Mute")
                },
                mute_hint,
            ))
            .on_click(model_listener(model, |this, _, w, cx| {
                this.toggle_mute(&ToggleMute, w, cx);
            })),
        )
        .when(!narrow, |d| {
            d.child(
                div()
                    .id("vol-bars")
                    .relative()
                    .flex()
                    .items_center()
                    .h(t.control_h_md)
                    .cursor_pointer()
                    .tooltip(tip(
                        loc.pick(
                            "音量 · 点击或按住拖动调节",
                            "Volume · Click or drag to adjust",
                        ),
                        vol_hint,
                    ))
                    .on_mouse_down(
                        MouseButton::Left,
                        model_listener(model, |this, ev: &MouseDownEvent, _, cx| {
                            this.chrome.scrub.dragging_volume = true;
                            this.set_volume_from_x(ev.position.x, cx);
                            cx.stop_propagation();
                        }),
                    )
                    .child(
                        canvas(move |b, _, _| vol_slot.set(Some(b)), |_, _, _, _| {})
                            .absolute()
                            .size_full(),
                    )
                    .children((0..10).map(|i| {
                        let on = i < filled;
                        div()
                            .w(px(if compact { 5. } else { 6. }))
                            .h(t.control_h_md)
                            .flex()
                            .items_center()
                            .child(
                                div()
                                    .w(px(if compact { 3. } else { 4. }))
                                    .h(px(10.))
                                    .when(on, |d| {
                                        d.bg(t.text_dim)
                                            .group_hover("volume", move |s| s.bg(t.text))
                                    })
                                    .when(!on, |d| d.bg(t.line_strong)),
                            )
                    })),
            )
            .when(!compact, |d| {
                d.child(
                    div()
                        .w(px(26.))
                        .pl(px(2.))
                        .font_family(FONT_MONO)
                        .text_size(t.text_sm)
                        .text_color(if muted {
                            t.text_faint
                        } else if boosted {
                            t.accent
                        } else {
                            t.text_dim
                        })
                        .child(if muted {
                            "0".to_string()
                        } else {
                            format!("{volume:.0}")
                        }),
                )
            })
        })
}
