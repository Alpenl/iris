//! Declarative toolbar & shell layout editor settings tab:
//! preset layout templates, zone switcher with per-zone reset, bar config,
//! interactive slot list with inline inspector, visual `ActionButton` builder,
//! control checkboxes, sidebar tab ordering, and JSON import/export.

mod action_builder;
mod slot_inspector;

use gpui::{
    AnyElement, App, ClickEvent, ClipboardItem, Context, Div, Entity, InteractiveElement,
    IntoElement, MouseButton, ParentElement, StatefulInteractiveElement, Styled, Window, div,
    prelude::FluentBuilder, px,
};
use iris_api::{BarPlacement, BarSpec, HostControlId, LayoutItem, ShellLayoutSpec, SidebarTabId};
use iris_app::{
    BUILTIN_LAYOUT_TEMPLATES, LayoutZone, ShellLayoutStore, WorkbenchController,
    WorkbenchDomainChanges,
};
use iris_core::locale::UiLocale;

use action_builder::close_action_builder;
use slot_inspector::render_slot_section;

use super::super::WindowShell;
use super::super::kit::form::{checkbox, chip_button, segmented, setting_row, toggle};
use super::super::kit::{badge_pill, hbetween, hstack, icon, section_label, surface_card, vstack};
use super::super::strings::settings::{self as s_str, layout as s_ws};
use super::super::views::model_listener;
use crate::assets::Icon;
use crate::theme::{ThemeFonts, ThemeTokens};

pub(super) fn on_layout_edit(
    model: &Entity<WindowShell>,
    f: impl Fn(&mut WorkbenchController, &ShellLayoutSpec) -> WorkbenchDomainChanges + 'static,
) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
    model_listener(model, move |this, _, _, cx| {
        let base = this.effective_shell_layout();
        let wb = f(this.app.workbench_mut(), &base);
        this.apply_workbench_changes(wb, None, cx);
    })
}

#[allow(clippy::too_many_arguments)]
pub(super) fn layout_seg_row<T: Copy + PartialEq + 'static>(
    title: &'static str,
    desc: &'static str,
    id: &'static str,
    options: &[(&'static str, T)],
    current: T,
    t: ThemeTokens,
    model: &Entity<WindowShell>,
    f: impl Fn(&mut WorkbenchController, T, &ShellLayoutSpec) -> WorkbenchDomainChanges + Copy + 'static,
) -> Div {
    let ctrl = segmented(id, options, current, t, model, move |this, val, _, cx| {
        let base = this.effective_shell_layout();
        let wb = f(this.app.workbench_mut(), val, &base);
        this.apply_workbench_changes(wb, None, cx);
    });
    setting_row(title, desc, ctrl, t)
}

fn clear_editor_focus(shell: &mut WindowShell) {
    shell.overlays.layout_editor_selected_slot = None;
    close_action_builder(shell);
}

fn copy_export_result(
    this: &mut WindowShell,
    res: Result<String, String>,
    ok_msg: &'static str,
    cx: &mut Context<WindowShell>,
) {
    match res {
        Ok(json) => {
            cx.write_to_clipboard(ClipboardItem::new_string(json));
            this.show_toast(ok_msg, cx);
        }
        Err(err) => this.show_error_toast(err, cx),
    }
}

fn zone_supports_control(zone: LayoutZone, id: HostControlId) -> bool {
    use HostControlId::*;
    let titlebar_only = (Brand..=UpdateBadge).contains(&id);
    let photo = (PhotoCounter..=PhotoActualSize).contains(&id);
    match zone {
        LayoutZone::Titlebar => (Brand..=Fullscreen).contains(&id),
        LayoutZone::DockPhoto => {
            !titlebar_only
                && !(PlayPause..=Speed).contains(&id)
                && !matches!(id, PresetSwitcher | AlwaysOnTop | Volume | MuteOnly)
        }
        LayoutZone::DockAudio => {
            !titlebar_only
                && !photo
                && !matches!(
                    id,
                    PresetSwitcher
                        | AlwaysOnTop
                        | FrameBack
                        | FrameForward
                        | Screenshot
                        | AspectCycle
                        | Subtitles
                )
        }
        LayoutZone::DockVideo | LayoutZone::DockFullscreen => !titlebar_only && !photo,
    }
}

fn resolve_zone_bar(zone: LayoutZone, effective: &ShellLayoutSpec) -> BarSpec {
    zone.bar(effective)
        .cloned()
        .or_else(|| {
            (zone == LayoutZone::DockFullscreen)
                .then(|| effective.dock_video.clone())
                .flatten()
                .map(|mut b| {
                    b.placement = BarPlacement::BottomFloating;
                    b
                })
        })
        .unwrap_or_default()
}

fn render_template_cards(
    model: &Entity<WindowShell>,
    active_tpl: &str,
    has_custom: bool,
    loc: UiLocale,
    t: ThemeTokens,
) -> Vec<AnyElement> {
    BUILTIN_LAYOUT_TEMPLATES
        .chunks(2)
        .enumerate()
        .map(|(ri, pair)| {
            let cards = pair.iter().enumerate().map(|(ci, tpl)| {
                let active = active_tpl.eq_ignore_ascii_case(tpl.id) && !has_custom;
                let tpl_info = *tpl;
                vstack(4.)
                    .id(("layout-tpl-card", ri * 2 + ci))
                    .flex_1()
                    .min_w(px(0.))
                    .p(px(9.))
                    .rounded(t.radius_md)
                    .cursor_pointer()
                    .bg(if active { t.selected } else { t.window_bg })
                    .border_1()
                    .border_color(if active { t.accent } else { t.line })
                    .hover(|s| s.bg(t.hover))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(model_listener(model, move |this, _, _, cx| {
                        clear_editor_focus(this);
                        let wb = this.app.workbench_mut().set_layout_template(tpl_info.id);
                        this.apply_workbench_changes(wb, None, cx);
                        let cur = this.ui_locale();
                        this.show_toast(
                            s_ws::layout_template_switched_toast(cur, tpl_info.display_name(cur)),
                            cx,
                        );
                    }))
                    .child(
                        hbetween(6.)
                            .child(
                                div()
                                    .text_size(t.text_md)
                                    .text_color(t.text)
                                    .child(tpl.display_name(loc)),
                            )
                            .when(active, |d| d.child(icon(Icon::Check, 12., t.accent))),
                    )
                    .child(
                        div()
                            .text_size(t.text_xs)
                            .text_color(t.text_faint)
                            .truncate()
                            .child(tpl.display_description(loc)),
                    )
            });
            div().flex().gap(px(6.)).children(cards).into_any_element()
        })
        .collect()
}

fn render_top_actions(
    model: &Entity<WindowShell>,
    has_custom: bool,
    loc: UiLocale,
    t: ThemeTokens,
) -> impl IntoElement {
    let act = |id: &'static str,
               lbl: &'static str,
               f: fn(&mut WindowShell, &mut Context<WindowShell>)| {
        chip_button(id, lbl, false, t).on_click(model_listener(model, move |this, _, _, cx| {
            f(this, cx);
        }))
    };
    hstack(6.)
        .flex_wrap()
        .when(has_custom, |d| {
            d.child(badge_pill(s_ws::layout_customized_badge(loc), true, t))
        })
        .child(act(
            "layout-export-theme-pkg",
            s_ws::export_theme_pkg_btn(loc),
            |this, cx| {
                let (tokens, fonts) = (ThemeTokens::of(cx), ThemeFonts::of(cx));
                let res = ShellLayoutStore::export_theme_package_json(
                    tokens.to_theme_spec(&fonts),
                    this.effective_shell_layout(),
                );
                let cur = this.ui_locale();
                copy_export_result(this, res, s_ws::exported_theme_pkg_toast(cur), cx);
            },
        ))
        .child(act(
            "layout-export-json",
            s_str::export_json_btn(loc),
            |this, cx| {
                let res = ShellLayoutStore::export_json(&this.effective_shell_layout());
                let cur = this.ui_locale();
                copy_export_result(this, res, s_ws::exported_layout_toast(cur), cx);
            },
        ))
        .child(act(
            "layout-import-json",
            s_str::import_json_btn(loc),
            |this, cx| {
                let cur = this.ui_locale();
                let Some(raw) = cx.read_from_clipboard().and_then(|c| c.text()) else {
                    this.show_error_toast(s_str::clipboard_no_text(cur), cx);
                    return;
                };
                match this.app.workbench_mut().layout_import_json(&raw) {
                    Ok(wb) => {
                        clear_editor_focus(this);
                        this.apply_workbench_changes(wb, None, cx);
                        this.show_toast(s_ws::imported_layout_toast(cur), cx);
                    }
                    Err(err) => this.show_error_toast(err, cx),
                }
            },
        ))
        .when(has_custom, |d| {
            d.child(act(
                "layout-reset-custom",
                s_ws::reset_template_default_btn(loc),
                |this, cx| {
                    clear_editor_focus(this);
                    let wb = this.app.workbench_mut().layout_reset_custom();
                    this.apply_workbench_changes(wb, None, cx);
                    let cur = this.ui_locale();
                    this.show_toast(s_ws::reset_template_default_toast(cur), cx);
                },
            ))
        })
}

fn render_bar_config(
    model: &Entity<WindowShell>,
    zone: LayoutZone,
    bar: &BarSpec,
    is_dual_row: bool,
    loc: UiLocale,
    t: ThemeTokens,
) -> impl IntoElement {
    let vis = bar.visible;
    let max_w = match bar.floating_max_width {
        None => 0u16,
        Some(w) if w <= 560. => 520,
        Some(w) if w <= 740. => 680,
        Some(_) => 840,
    };
    let on_vis = on_layout_edit(model, move |wb, b| wb.layout_set_bar_visible(zone, !vis, b));
    let on_dual = model_listener(model, move |this, _, _, cx| {
        let base = this.effective_shell_layout();
        let wb = this
            .app
            .workbench_mut()
            .layout_set_bar_dual_row(zone, !is_dual_row, &base);
        this.overlays.layout_editor_row = 0;
        this.overlays.layout_editor_selected_slot = None;
        this.apply_workbench_changes(wb, None, cx);
    });
    let (vis_t, vis_h) = s_ws::bar_visible_copy(loc);
    let (place_t, place_h) = s_ws::bar_placement_copy(loc);
    let (maxw_t, maxw_h) = s_ws::bar_maxw_copy(loc);
    let (tl_t, tl_h) = s_ws::bar_timeline_copy(loc);
    let (dual_t, dual_h) = s_ws::bar_dual_row_copy(loc);
    surface_card(8., t)
        .child(setting_row(
            vis_t,
            vis_h,
            toggle("layout-bar-visible", vis, t, on_vis),
            t,
        ))
        .when(zone != LayoutZone::Titlebar, |d| {
            d.child(layout_seg_row(
                place_t,
                place_h,
                "layout-bar-placement",
                &s_ws::placement_options(loc),
                bar.placement,
                t,
                model,
                move |wb, v, b| wb.layout_set_bar_placement(zone, v, b),
            ))
            .child(layout_seg_row(
                maxw_t,
                maxw_h,
                "layout-bar-maxw",
                &s_ws::max_width_options(loc),
                max_w,
                t,
                model,
                move |wb, v, b| {
                    wb.layout_set_floating_max_width(zone, (v > 0).then_some(f32::from(v)), b)
                },
            ))
            .child(layout_seg_row(
                tl_t,
                tl_h,
                "layout-timeline-style",
                &s_ws::timeline_options(loc),
                bar.timeline_style,
                t,
                model,
                move |wb, v, b| wb.layout_set_timeline_style(zone, v, b),
            ))
            .child(setting_row(
                dual_t,
                dual_h,
                toggle("layout-dual-row", is_dual_row, t, on_dual),
                t,
            ))
        })
}

fn render_sidebar_tabs(
    model: &Entity<WindowShell>,
    sidebar_tabs: &[SidebarTabId],
    loc: UiLocale,
    t: ThemeTokens,
) -> Vec<AnyElement> {
    s_ws::sidebar_tabs_options(loc)
        .into_iter()
        .enumerate()
        .map(|(si, (tab, lbl))| {
            let pos = sidebar_tabs.iter().position(|cur| *cur == tab);
            let mv_btn = |tag: &'static str, arrow: &'static str, delta: isize| {
                chip_button((tag, si), arrow, false, t)
                    .on_click(on_layout_edit(model, move |wb, b| {
                        wb.layout_move_sidebar_tab(tab, delta, b)
                    }))
            };
            hbetween(8.)
                .px(px(8.))
                .py(px(5.))
                .rounded(t.radius_sm)
                .bg(t.window_bg)
                .border_1()
                .border_color(t.line)
                .child(checkbox(
                    ("sb-tab-chk", si),
                    pos.is_some(),
                    lbl,
                    t,
                    on_layout_edit(model, move |wb, b| wb.layout_toggle_sidebar_tab(tab, b)),
                ))
                .when_some(pos, |d, idx| {
                    d.child(
                        hstack(4.)
                            .when(idx > 0, |r| r.child(mv_btn("sb-tab-up", "↑", -1)))
                            .when(idx + 1 < sidebar_tabs.len(), |r| {
                                r.child(mv_btn("sb-tab-dn", "↓", 1))
                            }),
                    )
                })
                .into_any_element()
        })
        .collect()
}

pub(super) fn settings_layout(
    model: &Entity<WindowShell>,
    t: ThemeTokens,
    cx: &App,
) -> impl IntoElement {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let effective = m.effective_shell_layout();
    let active_tpl = m.settings().layout_template.clone();
    let has_custom = m.app.workbench().layout_store().has_custom();
    let zone = m.overlays.layout_editor_zone;
    let has_custom_zone = m.app.workbench().layout_has_custom_zone(zone);
    let selected_bar = resolve_zone_bar(zone, &effective);
    let active_row_ix = m
        .overlays
        .layout_editor_row
        .min(selected_bar.rows.len().max(1).saturating_sub(1));
    let active_items = selected_bar
        .rows
        .get(active_row_ix)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let is_dual_row = selected_bar.rows.len() >= 2;
    let selected_slot = m
        .overlays
        .layout_editor_selected_slot
        .filter(|&ix| ix < active_items.len());
    let builder_open = m.overlays.layout_action_builder_open;
    let sidebar_tabs = m.app.effective_sidebar_tabs();
    let candidate_checks = HostControlId::ALL
        .iter()
        .copied()
        .filter(|&id| zone_supports_control(zone, id))
        .enumerate()
        .map(|(ci, ctrl_id)| {
            let present = selected_bar.rows.iter().any(|row| {
                row.iter()
                    .any(|it| matches!(it, LayoutItem::Control { id, .. } if *id == ctrl_id))
            });
            checkbox(
                ("layout-ctrl-chk", ci),
                present,
                s_ws::control_label(loc, ctrl_id),
                t,
                on_layout_edit(model, move |wb, b| {
                    wb.layout_toggle_control(zone, active_row_ix, ctrl_id, b)
                }),
            )
        });

    let (hdr_t, hdr_h) = s_ws::layout_header_copy(loc);
    let title = vstack(2.)
        .child(div().text_size(t.text_md).text_color(t.text).child(hdr_t))
        .child(
            div()
                .text_size(t.text_sm)
                .text_color(t.text_faint)
                .child(hdr_h),
        );
    let zone_reset = has_custom_zone.then(|| {
        chip_button(
            "layout-reset-zone",
            s_ws::layout_reset_zone_btn(loc),
            false,
            t,
        )
        .on_click(model_listener(model, move |this, _, _, cx| {
            clear_editor_focus(this);
            let wb = this.app.workbench_mut().layout_reset_zone(zone);
            this.apply_workbench_changes(wb, None, cx);
            let cur = this.ui_locale();
            this.show_toast(s_ws::layout_reset_zone_toast(cur, zone), cx);
        }))
    });
    let zone_seg = segmented(
        "layout-zone-select",
        &s_ws::layout_zone_options(loc),
        zone,
        t,
        model,
        |this, z, _, cx| {
            this.overlays.layout_editor_zone = z;
            this.overlays.layout_editor_row = 0;
            clear_editor_focus(this);
            this.notify_ui(cx);
        },
    );
    let (row_t, row_h) = s_ws::layout_editing_row_copy(loc);
    let row_seg = is_dual_row.then(|| {
        setting_row(
            row_t,
            row_h,
            segmented(
                "layout-row-select",
                &s_ws::layout_row_options(loc),
                active_row_ix,
                t,
                model,
                |this, r, _, cx| {
                    this.overlays.layout_editor_row = r;
                    this.overlays.layout_editor_selected_slot = None;
                    this.notify_ui(cx);
                },
            ),
            t,
        )
    });

    vstack(14.)
        .child(
            vstack(8.)
                .pb(px(12.))
                .border_b_1()
                .border_color(t.line)
                .child(
                    hbetween(8.)
                        .flex_wrap()
                        .child(title)
                        .child(render_top_actions(model, has_custom, loc, t)),
                )
                .child(vstack(6.).children(render_template_cards(
                    model,
                    &active_tpl,
                    has_custom,
                    loc,
                    t,
                ))),
        )
        .child(
            vstack(8.)
                .child(
                    hbetween(8.)
                        .flex_wrap()
                        .child(section_label(s_ws::layout_zone_section(loc), t))
                        .when_some(zone_reset, |d, b| d.child(b)),
                )
                .child(zone_seg)
                .child(render_bar_config(
                    model,
                    zone,
                    &selected_bar,
                    is_dual_row,
                    loc,
                    t,
                )),
        )
        .when_some(row_seg, |d, row| d.child(row))
        .child(render_slot_section(
            model,
            zone,
            active_row_ix,
            active_items,
            selected_slot,
            is_dual_row,
            builder_open,
            t,
            cx,
        ))
        .child(
            vstack(6.)
                .pb(px(12.))
                .border_b_1()
                .border_color(t.line)
                .child(section_label(s_ws::layout_visible_controls_section(loc), t))
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap(px(10.))
                        .children(candidate_checks),
                ),
        )
        .child(
            vstack(6.)
                .child(section_label(s_ws::layout_sidebar_tabs_section(loc), t))
                .children(render_sidebar_tabs(model, &sidebar_tabs, loc, t)),
        )
}
