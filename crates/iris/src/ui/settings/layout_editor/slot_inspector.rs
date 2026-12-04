//! Slot list labels, interactive row rendering, and inline per-slot inspector:
//! edits `ControlDisplayStyle`, fold `priority` (`0..=3`), cross-row moves
//! (`Row 1 <-> Row 2`), `Group { pill }` wrap / toggle / unwrap, and launches
//! in-place `ActionButton` editing.

use gpui::{
    AnyElement, App, Entity, InteractiveElement, IntoElement, MouseButton, ParentElement,
    StatefulInteractiveElement, Styled, div, prelude::FluentBuilder, px,
};
use iris_api::{ControlDisplayStyle, LayoutItem};
use iris_app::LayoutZone;
use iris_core::locale::UiLocale;

use super::super::super::WindowShell;
use super::super::super::kit::form::{chip_button, setting_row, toggle};
use super::super::super::kit::{
    badge_pill, hbetween, hstack, icon, section_label, surface_card, vstack,
};
use super::super::super::strings::settings::{self as s_str, layout as s_ws};
use super::super::super::views::model_listener;
use super::action_builder::{
    action_display_title, open_edit_action_builder, render_action_builder, render_insert_toolbar,
};
use super::{layout_seg_row, on_layout_edit};
use crate::assets::Icon;
use crate::theme::{ThemeFonts, ThemeTokens};

fn item_label(m: &WindowShell, item: &LayoutItem) -> String {
    let loc = m.ui_locale();
    match item {
        LayoutItem::Control { id, .. } => s_ws::control_label(loc, *id).to_string(),
        LayoutItem::ActionButton { label, action, .. } => {
            let name = label
                .as_deref()
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| action_display_title(m, action));
            s_ws::custom_action_item_label(loc, &name)
        }
        LayoutItem::Spacer => s_ws::spacer_item_label(loc).to_string(),
        LayoutItem::Separator => s_ws::separator_item_label(loc).to_string(),
        LayoutItem::Group { items, pill } => s_ws::group_item_label(loc, *pill, items.len()),
        LayoutItem::PluginStatusSlot => s_ws::plugin_status_slot_label(loc).to_string(),
        LayoutItem::PluginToolbarSlot => s_ws::plugin_toolbar_slot_label(loc).to_string(),
    }
}

const PRIO_BADGES: [&str; 4] = ["P0", "P1", "P2", "P3"];

fn slot_meta_badge(loc: UiLocale, item: &LayoutItem) -> Option<String> {
    match item {
        LayoutItem::Control {
            style, priority, ..
        } => {
            let p = PRIO_BADGES[usize::from((*priority).min(3))];
            Some(if *style == ControlDisplayStyle::Default {
                p.to_string()
            } else {
                format!("{} · {p}", s_ws::control_style_label(loc, *style))
            })
        }
        LayoutItem::ActionButton {
            priority,
            alt_action,
            ..
        } => {
            let p = PRIO_BADGES[usize::from((*priority).min(3))];
            Some(if alt_action.is_some() {
                s_ws::dual_action_badge(loc, p)
            } else {
                p.to_string()
            })
        }
        LayoutItem::Group { pill: true, .. } => Some(s_ws::pill_badge(loc).to_string()),
        _ => None,
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn render_slot_section(
    model: &Entity<WindowShell>,
    zone: LayoutZone,
    row_ix: usize,
    items: &[LayoutItem],
    selected_slot: Option<usize>,
    is_dual_row: bool,
    builder_open: bool,
    t: ThemeTokens,
    cx: &App,
) -> impl IntoElement {
    let loc = model.read(cx).ui_locale();
    let slot_rows = render_slot_list(model, zone, row_ix, items, selected_slot, t, cx);
    let inspector = selected_slot.map(|sel_ix| {
        render_slot_inspector(
            model,
            zone,
            row_ix,
            sel_ix,
            items.len(),
            is_dual_row,
            &items[sel_ix],
            t,
            cx,
        )
    });
    vstack(6.)
        .child(
            hbetween(8.)
                .flex_wrap()
                .child(section_label(s_ws::slot_order_heading(loc), t))
                .child(render_insert_toolbar(
                    model,
                    zone,
                    row_ix,
                    builder_open,
                    loc,
                    t,
                )),
        )
        .when(builder_open, |d| {
            d.child(render_action_builder(model, zone, row_ix, t, cx))
        })
        .when(slot_rows.is_empty(), |d| {
            d.child(
                div()
                    .py(px(10.))
                    .text_size(t.text_sm)
                    .text_color(t.text_faint)
                    .child(s_ws::slot_empty_hint(loc)),
            )
        })
        .children(slot_rows)
        .when_some(inspector, |d, el| d.child(el))
}

fn render_slot_list(
    model: &Entity<WindowShell>,
    zone: LayoutZone,
    row_ix: usize,
    items: &[LayoutItem],
    selected_slot: Option<usize>,
    t: ThemeTokens,
    cx: &App,
) -> Vec<AnyElement> {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let mono_font = ThemeFonts::of(cx).mono;
    let total = items.len();
    items
        .iter()
        .enumerate()
        .map(|(ix, item)| {
            let label = item_label(m, item);
            let meta = slot_meta_badge(loc, item);
            let item_icon = match item {
                LayoutItem::ActionButton { icon: ic, .. } => {
                    ic.as_deref().and_then(Icon::from_name)
                }
                _ => None,
            };
            let is_selected = selected_slot == Some(ix);
            let mv_btn = |tag: &'static str, arrow: &'static str, delta: isize| {
                chip_button((tag, ix), arrow, false, t).on_click(model_listener(
                    model,
                    move |this, _, _, cx| {
                        let base = this.effective_shell_layout();
                        let wb = this
                            .app
                            .workbench_mut()
                            .layout_move_item(zone, row_ix, ix, delta, &base);
                        if this.overlays.layout_editor_selected_slot == Some(ix) {
                            this.overlays.layout_editor_selected_slot =
                                usize::try_from(ix as isize + delta).ok();
                        }
                        this.apply_workbench_changes(wb, None, cx);
                    },
                ))
            };
            hbetween(8.)
                .px(px(8.))
                .py(px(5.))
                .rounded(t.radius_sm)
                .bg(if is_selected { t.selected } else { t.window_bg })
                .border_1()
                .border_color(if is_selected { t.accent } else { t.line })
                .when(!is_selected, |d| d.hover(|s| s.bg(t.hover)))
                .child(
                    hstack(6.)
                        .id(("layout-slot-row", ix))
                        .flex_1()
                        .min_w(px(0.))
                        .cursor_pointer()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(model_listener(model, move |this, _, _, cx| {
                            this.overlays.layout_editor_selected_slot =
                                if is_selected { None } else { Some(ix) };
                            this.notify_ui(cx);
                        }))
                        .child(
                            div()
                                .font_family(mono_font.clone())
                                .text_size(t.text_xs)
                                .text_color(if is_selected { t.accent } else { t.text_faint })
                                .child(format!("{:02}", ix + 1)),
                        )
                        .when_some(item_icon, |d, g| {
                            d.child(icon(
                                g,
                                13.,
                                if is_selected { t.accent } else { t.text_dim },
                            ))
                        })
                        .child(
                            div()
                                .text_size(t.text_sm)
                                .text_color(t.text)
                                .truncate()
                                .child(label),
                        )
                        .when_some(meta, |d, tag| d.child(badge_pill(tag, is_selected, t))),
                )
                .child(
                    hstack(4.)
                        .flex_none()
                        .when(ix > 0, |d| d.child(mv_btn("slot-up", "↑", -1)))
                        .when(ix + 1 < total, |d| d.child(mv_btn("slot-dn", "↓", 1)))
                        .child(
                            chip_button(("slot-rm", ix), s_str::remove_label(loc), false, t)
                                .on_click(model_listener(model, move |this, _, _, cx| {
                                    let base = this.effective_shell_layout();
                                    let wb = this
                                        .app
                                        .workbench_mut()
                                        .layout_remove_item(zone, row_ix, ix, &base);
                                    if let Some(sel) = this.overlays.layout_editor_selected_slot {
                                        this.overlays.layout_editor_selected_slot =
                                            match sel.cmp(&ix) {
                                                std::cmp::Ordering::Equal => None,
                                                std::cmp::Ordering::Greater => Some(sel - 1),
                                                std::cmp::Ordering::Less => Some(sel),
                                            };
                                    }
                                    this.apply_workbench_changes(wb, None, cx);
                                })),
                        ),
                )
                .into_any_element()
        })
        .collect()
}

#[allow(clippy::too_many_arguments)]
fn render_slot_inspector(
    model: &Entity<WindowShell>,
    zone: LayoutZone,
    row_ix: usize,
    slot_ix: usize,
    total_items: usize,
    is_dual_row: bool,
    item: &LayoutItem,
    t: ThemeTokens,
    cx: &App,
) -> AnyElement {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let title = item_label(m, item);
    let is_group = matches!(item, LayoutItem::Group { .. });
    let can_merge_next = !is_group && slot_ix + 1 < total_items;

    let mut card = surface_card(8., t).border_color(t.accent).child(
        hbetween(8.)
            .child(
                hstack(6.)
                    .child(badge_pill(format!("#{:02}", slot_ix + 1), true, t))
                    .child(
                        div()
                            .text_size(t.text_md)
                            .text_color(t.text)
                            .child(s_ws::slot_inspector_title(loc, &title)),
                    ),
            )
            .child(
                chip_button("slot-insp-close", s_ws::collapse_btn(loc), false, t).on_click(
                    model_listener(model, |this, _, _, cx| {
                        this.overlays.layout_editor_selected_slot = None;
                        this.notify_ui(cx);
                    }),
                ),
            ),
    );

    let (prio_t, prio_h) = s_ws::slot_prio_copy(loc);
    let prio_opts = s_ws::priority_options(loc);
    let prio_row = |id: &'static str, prio: u8| {
        layout_seg_row(
            prio_t,
            prio_h,
            id,
            &prio_opts,
            prio.min(3),
            t,
            model,
            move |wb, p, b| wb.layout_set_item_priority(zone, row_ix, slot_ix, p, b),
        )
    };

    match item {
        LayoutItem::Control {
            style, priority, ..
        } => {
            let (style_t, style_h) = s_ws::slot_style_copy(loc);
            card = card
                .child(layout_seg_row(
                    style_t,
                    style_h,
                    "slot-ctrl-style",
                    &s_ws::control_style_options(loc),
                    *style,
                    t,
                    model,
                    move |wb, st, b| wb.layout_set_control_style(zone, row_ix, slot_ix, st, b),
                ))
                .child(prio_row("slot-ctrl-prio", *priority));
        }
        LayoutItem::ActionButton {
            action,
            alt_action,
            icon: icon_name,
            label,
            priority,
        } => {
            let (act, alt, ic, lbl) = (
                action.clone(),
                alt_action.clone(),
                icon_name.clone(),
                label.clone(),
            );
            let prio_val = (*priority).min(3);
            let left_name = action_display_title(m, action);
            let right_name = alt_action.as_deref().map(|a| action_display_title(m, a));
            let summary = s_ws::slot_action_summary(loc, &left_name, right_name.as_deref());
            card = card
                .child(
                    hbetween(8.)
                        .flex_wrap()
                        .child(
                            div()
                                .text_size(t.text_sm)
                                .text_color(t.text_dim)
                                .child(summary),
                        )
                        .child(
                            chip_button(
                                "slot-edit-action-btn",
                                s_ws::slot_edit_action_btn(loc),
                                true,
                                t,
                            )
                            .on_click(model_listener(
                                model,
                                move |this, _, _, cx| {
                                    open_edit_action_builder(
                                        this,
                                        slot_ix,
                                        &act,
                                        alt.as_deref(),
                                        ic.as_deref(),
                                        lbl.as_deref(),
                                        prio_val,
                                    );
                                    this.notify_ui(cx);
                                },
                            )),
                        ),
                )
                .child(prio_row("slot-act-prio", prio_val));
        }
        LayoutItem::Group { items, pill } => {
            let preview = items
                .iter()
                .take(4)
                .map(|it| item_label(m, it))
                .collect::<Vec<_>>()
                .join(" · ");
            let (pill_t, pill_h) = s_ws::slot_pill_copy(loc);
            card = card
                .child(
                    vstack(2.).child(
                        div()
                            .text_size(t.text_xs)
                            .text_color(t.text_faint)
                            .child(s_ws::slot_group_members(loc, &preview, items.len())),
                    ),
                )
                .child(setting_row(
                    pill_t,
                    pill_h,
                    toggle(
                        "slot-grp-pill",
                        *pill,
                        t,
                        on_layout_edit(model, move |wb, base| {
                            wb.layout_toggle_group_pill(zone, row_ix, slot_ix, base)
                        }),
                    ),
                    t,
                ));
        }
        LayoutItem::Spacer
        | LayoutItem::Separator
        | LayoutItem::PluginStatusSlot
        | LayoutItem::PluginToolbarSlot => {
            card = card.child(
                div()
                    .text_size(t.text_sm)
                    .text_color(t.text_faint)
                    .child(s_ws::slot_structural_hint(loc)),
            );
        }
    }

    let target_row = usize::from(row_ix == 0);
    let move_row_lbl = s_ws::slot_move_row_btn(loc, row_ix);
    let unwrap_btn = chip_button("slot-unwrap-grp", s_ws::slot_unwrap_grp_btn(loc), false, t)
        .on_click(on_layout_edit(model, move |wb, b| {
            wb.layout_unwrap_group(zone, row_ix, slot_ix, b)
        }));
    let wrap_one = chip_button(
        "slot-wrap-single",
        s_ws::slot_wrap_single_btn(loc),
        false,
        t,
    )
    .on_click(on_layout_edit(model, move |wb, b| {
        wb.layout_wrap_item_in_group(zone, row_ix, slot_ix, true, false, b)
    }));
    let wrap_two = chip_button("slot-wrap-pair", s_ws::slot_wrap_pair_btn(loc), false, t).on_click(
        on_layout_edit(model, move |wb, b| {
            wb.layout_wrap_item_in_group(zone, row_ix, slot_ix, true, true, b)
        }),
    );
    let move_row = chip_button("slot-move-row", move_row_lbl, false, t).on_click(model_listener(
        model,
        move |this, _, _, cx| {
            let base = this.effective_shell_layout();
            if let Some((new_ix, wb)) = this
                .app
                .workbench_mut()
                .layout_move_item_to_row(zone, row_ix, slot_ix, target_row, &base)
            {
                this.overlays.layout_editor_row = target_row;
                this.overlays.layout_editor_selected_slot = Some(new_ix);
                this.apply_workbench_changes(wb, None, cx);
            }
        },
    ));
    card.child(
        hstack(6.)
            .flex_wrap()
            .pt(px(4.))
            .when(is_group, |d| d.child(unwrap_btn))
            .when(!is_group, |d| d.child(wrap_one))
            .when(can_merge_next, |d| d.child(wrap_two))
            .when(is_dual_row, |d| d.child(move_row)),
    )
    .into_any_element()
}
