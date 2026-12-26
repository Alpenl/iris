//! Host-owned renderers for the plugin UI workbench:
//! - Sidebar plugin panels (`render_plugin_sidebar`)
//! - Control bar status badge slot (`render_plugin_status_slot`)
//! - Declarative `PluginModal` built on `kit::modal::modal_shell` with async validation

mod collection;
pub(in crate::ui) mod content;
pub(super) mod overlay;
pub(super) mod panels;
pub(in crate::ui) mod rich_text;
mod svg_cache;
mod widgets;

use std::rc::Rc;

use gpui::{
    AnyElement, App, Div, Entity, InteractiveElement, IntoElement, MouseButton, ParentElement,
    Rgba, SharedString, StatefulInteractiveElement, Styled, Svg, Window, canvas, div,
    prelude::FluentBuilder, px, svg,
};
use iris_api::{PluginModal, RemoteResource, SidebarPanel, StatusBadge};

use super::WindowShell;
use super::kit::modal::{ModalCallback, ModalShellSpec, modal_shell};
use super::kit::{Button, ButtonSize, ButtonVariant, ellipsis_text, hstack, tip, vstack};
use super::state::{InlinePluginForm, PopoverKind};
use super::views::model_listener;
use crate::theme::{SPACE_MD, SPACE_SM, SPACE_XS, ThemeFonts, ThemeTokens};
use overlay::resolve_overlay_color;
use widgets::{WidgetRenderCtx, WidgetSurface, render_plugin_widget};

pub(in crate::ui) use svg_cache::InlineSvgCache;
use svg_cache::{InlineSvgLookup, InlineSvgRequest, MAX_INLINE_SVG_RASTER_DIM};
pub(in crate::ui) use widgets::ActiveSliderDrag;
fn render_panel_contents(
    model: &Entity<WindowShell>,
    m: &panels::PanelMount,
    width: f32,
    window: &Window,
    cx: &App,
) -> AnyElement {
    let t = ThemeTokens::of(cx);
    let mut missing = vec![];
    let primary = panels::documents::primary(model.read(cx), m.mount_id);
    let footer_group =
        primary.is_some() && matches!(&m.widgets[..], [_, iris_api::Widget::ButtonGroup { .. }]);
    let surface = WidgetSurface::Panel {
        mount: m.mount_id,
        footer_group,
        revision: m.revision,
        width: (width - 24.).max(1.),
        window,
    };
    let mut children = if let Some(pid) = m.plugin.as_deref() {
        let mut ctx = WidgetRenderCtx {
            model,
            pid,
            surface: &surface,
            missing_thumbs: &mut missing,
            t,
            cx,
        };
        m.widgets
            .iter()
            .cloned()
            .enumerate()
            .map(|(i, w)| render_plugin_widget(&mut ctx, i, w))
            .collect::<Vec<_>>()
    } else {
        panels::documents::native_contents(
            model,
            primary.expect("native notes always have a document"),
            &m.widgets[0],
            window,
            (width - 24.).max(1.),
            cx,
        )
    };
    if !missing.is_empty() {
        let weak = model.downgrade();
        window.on_next_frame(move |_, cx| {
            let _ = weak.update(cx, |s, cx| s.request_widget_thumbnails(missing, cx));
        });
    }
    if let Some(doc) = primary {
        let extra = if footer_group { children.pop() } else { None };
        children.extend(panels::documents::footer(model, doc, extra, cx));
    }
    // A list scrolls itself and leaves the widgets around it in place.
    let lists = m.plugin.is_none()
        || m.widgets
            .iter()
            .any(|w| matches!(w, iris_api::Widget::Collection { .. }));
    vstack(if primary.is_some() { 2. } else { 8. })
        .id(("panel-content", m.mount_id.0))
        .w_full()
        .flex_1()
        .min_h_0()
        .px(px(10.))
        .py(px(if primary.is_some() { 4. } else { 10. }))
        .map(|d| {
            if lists {
                d.overflow_hidden()
            } else {
                d.overflow_y_scroll()
            }
        })
        .children(children)
        .when(m.revision.0 == 0, |d| d.child("正在载入…"))
        .into_any_element()
}

fn ensure_svg_frame_budget(model: &Entity<WindowShell>, m: &WindowShell, window: &Window) {
    if m.plugin_ui.inline_svgs.arm_frame_budget() {
        let weak = model.downgrade();
        window.on_next_frame(move |_, cx| {
            let _ = weak.update(cx, |this, _| {
                this.plugin_ui.inline_svgs.reset_frame_budget();
            });
        });
    }
}

pub(in crate::ui) const MAX_VISIBLE_STATUS_BADGES: usize = 2;

const PAD_TIGHT: f32 = 2.;
const PAD_CRUMB: f32 = 3.;
const GAP_CHIP: f32 = 5.;
const DOT_SM: f32 = 5.;
const PAD_COMPACT: f32 = 6.;
const PAD_BADGE_X: f32 = 7.;
const PAD_PANEL: f32 = 10.;
const GAP_SECTION: f32 = 14.;

/// Scale-aware maximum label width for a plugin status badge (`110px` compact / `136px` regular)
/// so wide plugin badges never crowd host transport controls or clip `More`/`Fullscreen`.
fn status_badge_label_max_w(compact: bool, ui_scale: f32) -> f32 {
    let scale = if ui_scale.is_finite() && ui_scale > 0. {
        ui_scale
    } else {
        iris_core::settings::UiSize::Standard.layout_scale()
    };
    let base = if compact { 110. } else { 136. };
    (base * scale).round()
}

/// Width-responsive visible status badge budget (`2..=6`) for a 1.0×-normalized dock width.
pub(in crate::ui) fn visible_status_badge_limit(norm_width: f32) -> usize {
    let w = if norm_width.is_finite() {
        norm_width.max(0.)
    } else {
        0.
    };
    if w >= 1280. {
        6
    } else if w >= 1120. {
        5
    } else if w >= 960. {
        4
    } else if w >= 820. {
        3
    } else {
        MAX_VISIBLE_STATUS_BADGES
    }
}

/// Width-responsive visible toolbar button budget (`2` / `4` / `8` / `12`) for a 1.0×-normalized dock width.
pub(in crate::ui) fn visible_toolbar_limit(norm_width: f32) -> usize {
    let w = if norm_width.is_finite() {
        norm_width.max(0.)
    } else {
        0.
    };
    // A 900-wide dock already carries transport, status, quality, audio, speed, volume,
    // favorite and More/Fullscreen; four plugin buttons plus `+N` there still pushed
    // More/Fullscreen off-screen, and eight at 1120 left no slack.
    if w >= 1760. {
        12
    } else if w >= 1440. {
        8
    } else if w >= 1120. {
        4
    } else {
        2
    }
}

pub(in crate::ui) fn plugin_icon_svg(path: SharedString, size: gpui::Pixels, color: Rgba) -> Svg {
    svg().path(path).size(size).flex_none().text_color(color)
}

pub(in crate::ui) fn custom_plugin_icon(
    name: &str,
    size: gpui::Pixels,
    color: Rgba,
) -> Option<Svg> {
    crate::assets::custom_icon_path(name).map(|path| plugin_icon_svg(path, size, color))
}

fn resolve_modal_dimensions(
    vp_w: f32,
    vp_h: f32,
    scrim_top: f32,
    req_w: Option<f32>,
    req_h: Option<f32>,
) -> (f32, f32) {
    let target_w = req_w
        .filter(|w| w.is_finite())
        .map_or(460., |w| w.clamp(320., 920.));
    let target_h = req_h
        .filter(|h| h.is_finite())
        .map_or(540., |h| h.clamp(240., 820.));
    let avail_w = if vp_w.is_finite() {
        (vp_w - 24.).max(0.)
    } else {
        460.
    };
    let avail_h = if vp_h.is_finite() && scrim_top.is_finite() {
        (vp_h - scrim_top - 24.).max(0.)
    } else {
        540.
    };
    (avail_w.min(target_w), avail_h.min(target_h))
}

pub(in crate::ui) fn render_plugin_status_slot(
    model: &Entity<WindowShell>,
    compact: bool,
    limit: usize,
    cx: &App,
) -> Option<impl IntoElement> {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let badges: Vec<(String, StatusBadge)> = m
        .visible_status_badges()
        .into_iter()
        .map(|(pid, b)| (pid.to_string(), b.clone()))
        .collect();
    if badges.is_empty() {
        m.plugin_ui.status_overflow_anchor.set(None);
        return None;
    }
    let t = ThemeTokens::of(cx);
    let mono_font = ThemeFonts::of(cx).mono;
    let total = badges.len();
    let label_max_w = status_badge_label_max_w(compact, t.ui_scale);
    let overflow_count = total.saturating_sub(limit);
    if overflow_count == 0 {
        m.plugin_ui.status_overflow_anchor.set(None);
    }
    let overflow_tip = (overflow_count > 0).then(|| {
        let preview = badges
            .iter()
            .skip(limit)
            .map(|(pid, b)| format!("{} ({pid})", b.text))
            .collect::<Vec<_>>()
            .join(" · ");
        format!(
            "{} · {preview}",
            loc.pick("更多插件状态", "More Plugin Statuses")
        )
    });
    let pop_open = m.overlays.popover == Some(PopoverKind::PluginOverflow);
    let anchor_slot = m.plugin_ui.status_overflow_anchor.clone();
    let visible = badges.into_iter().take(limit);
    Some(
        div()
            .flex()
            .items_center()
            .gap(px(SPACE_XS))
            .children(visible.map(|(pid, badge)| {
                let action = badge.action_id.clone();
                let label = badge.text.clone();
                let custom_col = badge
                    .color
                    .as_ref()
                    .map(|c| resolve_overlay_color(c, 1.0, t));
                let dot_col = custom_col.or_else(|| badge.accent.then_some(t.accent));
                // The dot already marks `accent`; an orange frame too made every badge shout.
                let border_col = custom_col.unwrap_or(t.line_strong);
                let text_col =
                    custom_col.unwrap_or(if badge.accent { t.text } else { t.text_muted });
                let tip_str = badge.tooltip.clone().unwrap_or_else(|| {
                    format!(
                        "{} · {label} ({pid})",
                        loc.pick("插件状态", "Plugin Status")
                    )
                });
                let status_id = SharedString::from(format!("plugin-st:{pid}:{}", badge.id));
                let button = div().id(status_id);
                #[cfg(any(debug_assertions, feature = "devtools"))]
                let button = button.when_some(action.as_deref(), |button, id| {
                    button.relative().child(super::chrome::plugin_button_probe(
                        &m.chrome.probes.status_buttons,
                        &pid,
                        &badge.id,
                        id,
                    ))
                });
                button
                    .flex_none()
                    .h(t.control_h_sm)
                    .px(px(PAD_BADGE_X))
                    .flex()
                    .items_center()
                    .gap(px(GAP_CHIP))
                    .rounded(t.radius_sm)
                    .bg(t.panel)
                    .border_1()
                    .border_color(border_col)
                    .font_family(mono_font.clone())
                    .text_size(t.text_xs)
                    .text_color(text_col)
                    .when(action.is_some(), |d| {
                        d.cursor_pointer().hover(|s| s.bg(t.hover))
                    })
                    .tooltip(tip(tip_str, None))
                    .when_some(action, |d, act| {
                        d.on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(model_listener(model, move |this, _, w, cx| {
                                this.invoke_plugin_action(&pid, &act, w, cx);
                            }))
                    })
                    .when_some(dot_col, |d, col| {
                        d.child(div().flex_none().size(px(DOT_SM)).rounded_full().bg(col))
                    })
                    .child(ellipsis_text(label).max_w(px(label_max_w)))
            }))
            .when_some(overflow_tip, |d, tip_str| {
                let btn = div()
                    // Keep one identity while the popover toggles. Changing the
                    // id with `pop_open` leaves GPUI's pending press attached to
                    // a different element on the next frame.
                    .id("plugin-st-overflow")
                    .h(t.control_h_sm)
                    .px(px(PAD_COMPACT))
                    .flex()
                    .items_center()
                    .rounded(t.radius_sm)
                    .cursor_pointer()
                    .bg(if pop_open { t.selected } else { t.panel })
                    .border_1()
                    .border_color(if pop_open { t.accent } else { t.line_strong })
                    .font_family(mono_font.clone())
                    .text_size(t.text_xs)
                    .text_color(if pop_open { t.accent } else { t.text_dim })
                    .hover(|s| s.bg(t.hover).text_color(t.text))
                    .whitespace_nowrap()
                    .tooltip(tip(tip_str, None))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(model_listener(model, |this, _, w, cx| {
                        if this.overlays.popover == Some(PopoverKind::PluginOverflow)
                            && !this.plugin_ui.overflow_from_status
                        {
                            this.plugin_ui.overflow_from_status = true;
                            this.notify_ui(cx);
                        } else {
                            this.plugin_ui.overflow_from_status = true;
                            this.toggle_popover(PopoverKind::PluginOverflow, w, cx);
                        }
                    }))
                    .child(format!("+{overflow_count}"));
                d.child(
                    div().relative().flex_none().child(btn).child(
                        canvas(move |b, _, _| anchor_slot.set(Some(b)), |_, _, _, _| {})
                            .absolute()
                            .inset_0()
                            .size_full(),
                    ),
                )
            }),
    )
}

/// Renders `plugin_id`'s sidebar panel as a Browse page body (the breadcrumb above names it).
pub(in crate::ui) fn render_plugin_sidebar(
    model: &Entity<WindowShell>,
    plugin_id: &str,
    window: &Window,
    cx: &App,
) -> impl IntoElement + use<> {
    let m = model.read(cx);
    ensure_svg_frame_budget(model, m, window);
    let loc = m.ui_locale();
    let panels: Vec<(String, SidebarPanel)> = m
        .visible_sidebar_panels()
        .into_iter()
        .filter(|(pid, _)| *pid == plugin_id)
        .map(|(pid, p)| (pid.to_string(), p.clone()))
        .collect();
    let empty = panels.is_empty();
    let has_list = panels
        .iter()
        .flat_map(|(_, p)| &p.sections)
        .flat_map(|s| &s.widgets)
        .any(|w| matches!(w, iris_api::Widget::Collection { .. }));
    let t = ThemeTokens::of(cx);

    let mut panel_els: Vec<AnyElement> = Vec::with_capacity(panels.len());
    let mut missing_thumbs: Vec<(String, RemoteResource)> = Vec::new();
    for (pid, panel_data) in panels {
        let mut section_els: Vec<AnyElement> = Vec::with_capacity(panel_data.sections.len());
        for (si, section) in panel_data.sections.into_iter().enumerate() {
            let list_section = section
                .widgets
                .iter()
                .any(|w| matches!(w, iris_api::Widget::Collection { .. }));
            let section_key = format!("{}:{pid}:{si}:{}", pid.len(), section.heading);
            let default_collapsed = section.collapsed;
            let is_collapsed = section.collapsible
                && m.is_plugin_section_collapsed(&section_key, default_collapsed);
            let mut widget_els: Vec<AnyElement> = Vec::new();
            if !is_collapsed {
                widget_els.reserve(section.widgets.len());
                let surface = WidgetSurface::Sidebar {
                    section_ix: si,
                    window,
                };
                let mut rctx = WidgetRenderCtx {
                    model,
                    pid: &pid,
                    surface: &surface,
                    missing_thumbs: &mut missing_thumbs,
                    t,
                    cx,
                };
                for (wi, widget) in section.widgets.into_iter().enumerate() {
                    widget_els.push(render_plugin_widget(&mut rctx, wi, widget));
                }
            }
            let heading_el = if section.collapsible {
                let title = if section.heading.trim().is_empty() {
                    loc.pick("分区", "Section").to_string()
                } else {
                    section.heading
                };
                let toggle_id =
                    SharedString::from(format!("plugin-section-toggle:{}:{pid}:{si}", pid.len()));
                let key_owned = section_key;
                Some(
                    div()
                        .id(toggle_id)
                        .w_full()
                        .px(px(SPACE_XS))
                        .py(px(PAD_TIGHT))
                        .rounded(t.radius_sm)
                        .flex()
                        .items_center()
                        .gap(px(GAP_CHIP))
                        .cursor_pointer()
                        .text_size(t.text_xs)
                        .text_color(t.text_dim)
                        .hover(|s| s.bg(t.hover).text_color(t.text))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(model_listener(model, move |this, _, _, cx| {
                            this.toggle_plugin_section_collapsed(
                                key_owned.clone(),
                                default_collapsed,
                                cx,
                            );
                        }))
                        .child(if is_collapsed { "▸" } else { "▾" })
                        .child(ellipsis_text(title).flex_1())
                        .into_any_element(),
                )
            } else if !section.heading.is_empty() {
                Some(
                    div()
                        .text_size(t.text_xs)
                        .text_color(t.text_faint)
                        .child(section.heading)
                        .into_any_element(),
                )
            } else {
                None
            };
            section_els.push(
                div()
                    .id(SharedString::from(format!(
                        "plugin-section:{}:{pid}:{si}",
                        pid.len()
                    )))
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap(px(PAD_COMPACT))
                    .when_else(
                        list_section,
                        |d| d.flex_1().min_h_0().overflow_hidden(),
                        |d| d.flex_none(),
                    )
                    .children(heading_el)
                    .children(widget_els)
                    .into_any_element(),
            );
        }
        panel_els.push(
            div()
                .id(SharedString::from(format!(
                    "plugin-panel:{}:{pid}",
                    pid.len()
                )))
                .w_full()
                .when_else(
                    has_list,
                    |d| d.flex_1().min_h_0().overflow_hidden(),
                    |d| d.flex_none(),
                )
                .flex()
                .flex_col()
                .gap(px(SPACE_SM))
                .children(section_els)
                .into_any_element(),
        );
    }

    if !missing_thumbs.is_empty() {
        let weak = model.downgrade();
        let pid = plugin_id.to_owned();
        window.on_next_frame(move |window, cx| {
            if !window.is_visible() {
                return;
            }
            let _ = weak.update(cx, |this, cx| {
                if this.displayed_panel_provider().as_deref() == Some(pid.as_str()) {
                    this.request_widget_thumbnails(missing_thumbs, cx);
                }
            });
        });
    }

    div()
        .id("plugin-sidebar-scroll")
        .w_full()
        .flex_1()
        .min_h_0()
        .when_else(has_list, |d| d.overflow_hidden(), |d| d.overflow_y_scroll())
        .flex()
        .flex_col()
        .child(
            div()
                .w_full()
                .when_else(
                    has_list,
                    |d| d.flex_1().min_h_0().overflow_hidden(),
                    |d| d.flex_none(),
                )
                .p(px(PAD_PANEL))
                .flex()
                .flex_col()
                .gap(px(GAP_SECTION))
                .when(empty, |d| {
                    d.child(
                        div()
                            .px(px(SPACE_XS))
                            .py(px(SPACE_SM))
                            .flex()
                            .flex_col()
                            .gap(px(SPACE_XS))
                            .child(div().text_size(t.text_md).text_color(t.text_dim).child(
                                loc.pick(
                                    "该插件当前没有面板内容",
                                    "This plugin has no panel content right now",
                                ),
                            ))
                            .child(div().text_size(t.text_sm).text_color(t.text_faint).child(
                                loc.pick(
                                    "在 设置 → 插件 中启用或添加外部插件",
                                    "Enable or add plugins in Settings → Plugins",
                                ),
                            )),
                    )
                })
                .children(panel_els),
        )
}

pub(in crate::ui) fn connected_green(t: ThemeTokens) -> Rgba {
    if t.is_dark() {
        gpui::rgba(0x34D399FF)
    } else {
        gpui::rgba(0x16803CFF)
    }
}

// A rendered click can arrive after a plugin refreshed or replaced its form.
fn matches_submission(
    active: Option<(&str, &PluginModal)>,
    pid: &str,
    modal_id: &str,
    action: Option<&str>,
) -> bool {
    active.is_some_and(|(owner, modal)| {
        owner == pid
            && modal.id == modal_id
            && action.is_none_or(|id| {
                !modal.hide_footer && modal.secondary_actions.iter().any(|a| a.id == id)
            })
    })
}

fn submit_callback(
    pid: &str,
    modal_id: &str,
    action: Option<String>,
) -> ModalCallback<WindowShell> {
    let pid = pid.to_owned();
    let modal_id = modal_id.to_owned();
    Rc::new(move |this, w, cx| {
        if matches_submission(
            this.plugins().active_modal(),
            &pid,
            &modal_id,
            action.as_deref(),
        ) {
            this.submit_active_plugin_modal(action.clone(), w, cx);
        }
    })
}

fn secondary_buttons(
    model: &Entity<WindowShell>,
    pid: &str,
    modal: &PluginModal,
    size: ButtonSize,
    busy_tip: Option<&str>,
    t: ThemeTokens,
) -> Vec<AnyElement> {
    if modal.hide_footer {
        return Vec::new();
    }
    modal
        .secondary_actions
        .iter()
        .map(|action| {
            let id = SharedString::from(format!("modal-action:{pid}:{}:{}", modal.id, action.id));
            let submit = submit_callback(pid, &modal.id, Some(action.id.clone()));
            Button::text(id, action.label.clone(), ButtonVariant::Secondary, size, t)
                .when_some(busy_tip, |button, tip| {
                    button.busy_with_tip(true, tip.to_owned())
                })
                .on_click(model_listener(model, move |this, _, w, cx| {
                    submit(this, w, cx)
                }))
        })
        .collect()
}

/// Keep each top-level widget a direct scroll child in both presentations.
/// `modal_input_targets` uses this ordering, including the optional subtitle.
fn modal_body_children(
    subtitle: Option<String>,
    mut widgets: Vec<AnyElement>,
    t: ThemeTokens,
) -> Vec<AnyElement> {
    if let Some(subtitle) = subtitle.filter(|s| !s.trim().is_empty()) {
        widgets.insert(
            0,
            div()
                .text_size(t.text_sm)
                .text_color(t.text_dim)
                .child(subtitle)
                .into_any_element(),
        );
    }
    widgets
}

fn render_inline_form_header(
    model: &Entity<WindowShell>,
    inline: Option<&InlinePluginForm>,
    exclusive: bool,
    hide_dividers: bool,
    loc: iris_core::locale::UiLocale,
    t: ThemeTokens,
) -> Div {
    let mut crumbs = hstack(4.).flex_1().min_w_0().when(!exclusive, |d| {
        d.child(super::sidebar::home_crumb(model, loc, t))
    });
    if let Some(form) = inline {
        if let Some((_, source_name)) = &form.editing_source {
            let name = source_name.clone();
            crumbs = crumbs
                .child(
                    div()
                        .id("sb-inline-form-crumb-src")
                        .min_w_0()
                        .px(px(PAD_CRUMB))
                        .rounded(t.radius_sm)
                        .cursor_pointer()
                        .text_size(t.text_sm)
                        .text_color(t.text_dim)
                        .hover(|s| s.bg(t.hover).text_color(t.text))
                        .child(ellipsis_text(name))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(model_listener(model, |this, _, w, cx| {
                            this.cancel_active_plugin_modal(Some(w), cx);
                        })),
                )
                .child(
                    div()
                        .text_size(t.text_xs)
                        .text_color(t.text_faint)
                        .child("/"),
                )
                .child(
                    div()
                        .flex_none()
                        .text_size(t.text_sm)
                        .text_color(t.text)
                        .child(loc.pick("编辑", "Edit")),
                );
        } else {
            crumbs = crumbs
                .child(
                    div()
                        .flex_none()
                        .text_size(t.text_sm)
                        .text_color(t.text_dim)
                        .child(loc.pick("添加位置", "Add Location")),
                )
                .child(
                    div()
                        .text_size(t.text_xs)
                        .text_color(t.text_faint)
                        .child("/"),
                )
                .child(
                    ellipsis_text(form.add_label.clone())
                        .text_size(t.text_sm)
                        .text_color(t.text),
                );
        }
    }

    div()
        .w_full()
        .flex_none()
        .px(px(PAD_PANEL))
        .py(px(PAD_COMPACT))
        .flex()
        .items_center()
        .when(!hide_dividers, |d| d.border_b_1().border_color(t.line))
        .child(crumbs)
}

fn render_inline_form_active_body(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    pid: String,
    modal: PluginModal,
    window: &Window,
    t: ThemeTokens,
    cx: &App,
) -> AnyElement {
    let loc = m.ui_locale();
    let widgets = m.text_inputs.filter_visible_modal_widgets(&pid, &modal);
    let is_submitting = m.plugins().modal().is_submitting(&pid, &modal.id);
    let modal_error = m
        .plugins()
        .modal()
        .error()
        .map(|err| SharedString::from(err.to_owned()));
    let submit_label = if is_submitting {
        loc.pick("连接中…", "Connecting…").into()
    } else {
        modal
            .submit_label
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| loc.pick("保存并连接", "Save & Connect").into())
    };
    let cancel_label = modal
        .cancel_label
        .clone()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| loc.pick("取消", "Cancel").into());
    let submit_cb = submit_callback(&pid, &modal.id, None);
    let sb_w = m.effective_sidebar_content_width(f32::from(window.viewport_size().width));
    let mut missing_thumbs: Vec<(String, RemoteResource)> = Vec::new();
    let mut widget_nodes: Vec<AnyElement> = Vec::with_capacity(widgets.len());
    {
        let surface = WidgetSurface::Modal {
            modal_id: &modal.id,
            modal_w: sb_w,
            inline_sidebar: true,
            on_submit: submit_cb.clone(),
            window,
        };
        let mut rctx = WidgetRenderCtx {
            model,
            pid: &pid,
            surface: &surface,
            missing_thumbs: &mut missing_thumbs,
            t,
            cx,
        };
        for (wi, widget) in widgets.into_iter().enumerate() {
            widget_nodes.push(render_plugin_widget(&mut rctx, wi, widget));
        }
    }
    if !missing_thumbs.is_empty() {
        let weak = model.downgrade();
        window.on_next_frame(move |_, cx| {
            let _ = weak.update(cx, |this, cx| {
                this.request_widget_thumbnails(missing_thumbs, cx);
            });
        });
    }
    let error_banner = modal_error.as_ref().map(|err| {
        hstack(6.)
            .w_full()
            .items_start()
            .p(px(SPACE_SM))
            .rounded(t.radius_md)
            .bg(t.card_bg)
            .border_1()
            .border_color(t.danger)
            .child(
                div()
                    .flex_none()
                    .mt(px(SPACE_XS))
                    .size(px(PAD_COMPACT))
                    .rounded_full()
                    .bg(t.danger),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(t.text_xs)
                    .text_color(t.danger)
                    .child(err.clone()),
            )
    });
    let status_line = m.plugins().modal().status(&modal).map(|st| {
        let color = st
            .color
            .as_ref()
            .map(|c| resolve_overlay_color(c, 1.0, t))
            .unwrap_or(t.text_dim);
        div()
            .text_size(t.text_xs)
            .text_color(color)
            .child(st.text.clone())
    });
    let secondary_buttons = secondary_buttons(
        model,
        &pid,
        &modal,
        ButtonSize::Sm,
        is_submitting.then_some(submit_label.as_str()),
        t,
    );
    let footer = (!modal.hide_footer).then(|| {
        vstack(6.)
            .w_full()
            .pt(px(SPACE_XS))
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(PAD_COMPACT))
                    .child(
                        Button::text(
                            "inline-form-submit",
                            submit_label,
                            ButtonVariant::Primary,
                            ButtonSize::Sm,
                            t,
                        )
                        .busy_with_tip(is_submitting, loc.pick("连接中…", "Connecting…"))
                        .on_click(model_listener(
                            model,
                            move |this, _, w, cx| {
                                submit_cb(this, w, cx);
                            },
                        )),
                    )
                    .children(secondary_buttons)
                    .child(
                        Button::text(
                            "inline-form-cancel",
                            cancel_label,
                            ButtonVariant::Secondary,
                            ButtonSize::Sm,
                            t,
                        )
                        .on_click(model_listener(
                            model,
                            |this, _, w, cx| {
                                this.cancel_active_plugin_modal(Some(w), cx);
                            },
                        )),
                    ),
            )
            .children(status_line)
    });

    let modal_key = format!("{}:{pid}:{}", pid.len(), modal.id);
    let children = modal_body_children(modal.subtitle, widget_nodes, t);
    div()
        .id("sidebar-inline-form-scroll")
        .w_full()
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .track_scroll(&m.text_inputs.modal_scroll_for(&modal_key))
        .flex()
        .flex_col()
        .px(px(PAD_PANEL))
        .pt(px(PAD_PANEL))
        .gap(px(SPACE_SM))
        .children(
            children
                .into_iter()
                .map(|child| div().w_full().flex_none().flex().flex_col().child(child)),
        )
        .children(error_banner.map(|error| error.flex_none()))
        .children(footer.map(|footer| footer.flex_none()))
        .child(div().flex_none().h(px(PAD_TIGHT)))
        .into_any_element()
}

/// Inline sidebar form page (`首页 / 添加位置 / <Provider>` or `首页 / <server> / 编辑`)
/// backed by the active plugin's declarative [`iris_api::PluginModal`].
pub(in crate::ui) fn render_inline_plugin_form(
    model: &Entity<WindowShell>,
    window: &Window,
    cx: &App,
) -> impl IntoElement + use<> {
    let m = model.read(cx);
    ensure_svg_frame_budget(model, m, window);
    let t = ThemeTokens::of(cx);
    let loc = m.ui_locale();
    let exclusive = m.app.exclusive_sidebar_plugin().is_some();
    let hide_dividers = m.hide_shell_dividers();
    let inline = m.catalog_ui.inline_form.clone();
    let header =
        render_inline_form_header(model, inline.as_ref(), exclusive, hide_dividers, loc, t);

    let active_modal = m.plugins().active_modal().and_then(|(pid, md)| {
        inline
            .as_ref()
            .filter(|f| f.plugin_id == pid)
            .map(|_| (pid.to_owned(), md.clone()))
    });

    let body: AnyElement = if let Some((pid, modal)) = active_modal {
        render_inline_form_active_body(model, m, pid, modal, window, t, cx)
    } else {
        vstack(10.)
            .w_full()
            .flex_1()
            .p(px(SPACE_MD))
            .child(
                div()
                    .text_size(t.text_sm)
                    .text_color(t.text_dim)
                    .child(loc.pick("正在加载表单…", "Loading form…")),
            )
            .child(
                div().child(
                    Button::text(
                        "inline-form-loading-cancel",
                        loc.pick("取消", "Cancel"),
                        ButtonVariant::Secondary,
                        ButtonSize::Sm,
                        t,
                    )
                    .on_click(model_listener(model, |this, _, w, cx| {
                        this.cancel_active_plugin_modal(Some(w), cx);
                    })),
                ),
            )
            .into_any_element()
    };

    div()
        .w_full()
        .flex_1()
        .min_h_0()
        .flex()
        .flex_col()
        .child(header)
        .child(body)
}

pub(in crate::ui) fn render_plugin_modal(
    model: &Entity<WindowShell>,
    window: &Window,
    cx: &App,
) -> Option<AnyElement> {
    let m = model.read(cx);
    ensure_svg_frame_budget(model, m, window);
    if m.has_trusted_modal() || m.is_active_plugin_modal_inline() {
        return None;
    }
    let loc = m.ui_locale();
    let (pid, modal) = m
        .plugins()
        .active_modal()
        .map(|(p, md)| (p.to_string(), md.clone()))?;

    let t = ThemeTokens::of(cx);
    let vp = window.viewport_size();
    let scrim_top_px = m.modal_scrim_top(t);
    let scrim_top = f32::from(scrim_top_px);
    let (modal_w, max_h) = resolve_modal_dimensions(
        f32::from(vp.width),
        f32::from(vp.height),
        scrim_top,
        modal.width,
        modal.max_height,
    );
    let modal_key = format!("{}:{pid}:{}", pid.len(), modal.id);
    let scroll_handle = m.text_inputs.modal_scroll_for(&modal_key);

    let is_submitting = m.plugins().modal().is_submitting(&pid, &modal.id);
    let modal_error = m
        .plugins()
        .modal()
        .error()
        .map(|err| SharedString::from(err.to_owned()));

    let submit_label = if is_submitting {
        loc.pick("处理中…", "Working…").into()
    } else {
        modal
            .submit_label
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| loc.pick("确认", "Confirm").into())
    };
    let cancel_label = modal
        .cancel_label
        .clone()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| loc.pick("取消", "Cancel").into());

    let submit_cb = submit_callback(&pid, &modal.id, None);
    let cancel_cb: ModalCallback<WindowShell> = Rc::new(|this, w, cx| {
        this.cancel_active_plugin_modal(Some(w), cx);
    });
    let secondary_buttons = secondary_buttons(
        model,
        &pid,
        &modal,
        ButtonSize::Md,
        is_submitting.then_some(submit_label.as_str()),
        t,
    );
    let status_banner = m.plugins().modal().status(&modal).map(|st| {
        let color = st.color.as_ref().map(|c| resolve_overlay_color(c, 1.0, t));
        (SharedString::from(st.text.clone()), color)
    });

    let widgets = m.text_inputs.filter_visible_modal_widgets(&pid, &modal);
    let mut widget_nodes: Vec<AnyElement> = Vec::with_capacity(widgets.len());
    let mut missing_thumbs: Vec<(String, RemoteResource)> = Vec::new();
    {
        let surface = WidgetSurface::Modal {
            modal_id: &modal.id,
            modal_w,
            inline_sidebar: false,
            on_submit: submit_cb.clone(),
            window,
        };
        let mut rctx = WidgetRenderCtx {
            model,
            pid: &pid,
            surface: &surface,
            missing_thumbs: &mut missing_thumbs,
            t,
            cx,
        };
        for (wi, widget) in widgets.into_iter().enumerate() {
            widget_nodes.push(render_plugin_widget(&mut rctx, wi, widget));
        }
    }
    if !missing_thumbs.is_empty() {
        let weak = model.downgrade();
        window.on_next_frame(move |_, cx| {
            let _ = weak.update(cx, |this, cx| {
                this.request_widget_thumbnails(missing_thumbs, cx);
            });
        });
    }

    let body_children = modal_body_children(modal.subtitle, widget_nodes, t);

    let mut spec = ModalShellSpec::dialog(
        "plugin-modal",
        modal.title,
        scrim_top_px,
        modal_w,
        max_h,
        cancel_label,
        submit_label,
        div().into_any_element(),
        cancel_cb,
        submit_cb,
    )
    .with_body_scroll_key(modal_key)
    .with_body_scroll_handle(scroll_handle)
    .with_body_children(body_children, SPACE_MD)
    .with_error(modal_error)
    .with_status(status_banner)
    .with_secondary_buttons(secondary_buttons)
    .with_submit_busy(is_submitting);
    if modal.hide_footer {
        spec.footer = None;
    }

    Some(modal_shell(model, spec, t, cx))
}

#[cfg(test)]
mod tests {
    use super::{
        MAX_VISIBLE_STATUS_BADGES, resolve_modal_dimensions, status_badge_label_max_w,
        visible_status_badge_limit, visible_toolbar_limit,
    };

    #[test]
    fn modal_clicks_follow_declared_action_identity_across_refresh() {
        let mut modal = iris_api::PluginModal {
            id: "login".into(),
            title: "Login".into(),
            secondary_actions: ["test", "help"]
                .map(|id| iris_api::ModalAction {
                    id: id.into(),
                    label: id.into(),
                })
                .into(),
            subtitle: None,
            widgets: Vec::new(),
            submit_label: None,
            cancel_label: None,
            status: None,
            timer: None,
            width: None,
            max_height: None,
            hide_footer: false,
        };
        let accepts = |owner, modal: &iris_api::PluginModal| {
            super::matches_submission(Some((owner, modal)), "demo", "login", Some("test"))
        };
        assert!(accepts("demo", &modal));
        modal.secondary_actions.reverse();
        assert!(accepts("demo", &modal));
        assert!(!accepts("another", &modal));
        modal.hide_footer = true;
        assert!(!accepts("demo", &modal));
        modal.hide_footer = false;
        modal.secondary_actions.pop();
        assert!(!accepts("demo", &modal));
        assert!(super::matches_submission(
            Some(("demo", &modal)),
            "demo",
            "login",
            None
        ));
        modal.id = "next".into();
        assert!(!super::matches_submission(
            Some(("demo", &modal)),
            "demo",
            "login",
            None
        ));
        assert!(!super::matches_submission(None, "demo", "login", None));
    }

    #[test]
    fn responsive_status_and_toolbar_limits_scale_across_width_tiers() {
        assert_eq!(
            visible_status_badge_limit(f32::NAN),
            MAX_VISIBLE_STATUS_BADGES
        );
        assert_eq!(visible_status_badge_limit(600.), 2);
        assert_eq!(visible_status_badge_limit(819.9), 2);
        assert_eq!(visible_status_badge_limit(820.), 3);
        assert_eq!(visible_status_badge_limit(960.), 4);
        assert_eq!(visible_status_badge_limit(1120.), 5);
        assert_eq!(visible_status_badge_limit(1280.), 6);
        assert_eq!(visible_status_badge_limit(1920.), 6);

        assert_eq!(visible_toolbar_limit(f32::NAN), 2);
        assert_eq!(visible_toolbar_limit(-100.), 2);
        assert_eq!(visible_toolbar_limit(893.), 2);
        assert_eq!(visible_toolbar_limit(1119.9), 2);
        assert_eq!(visible_toolbar_limit(1120.), 4);
        assert_eq!(visible_toolbar_limit(1439.9), 4);
        assert_eq!(visible_toolbar_limit(1440.), 8);
        assert_eq!(visible_toolbar_limit(1759.9), 8);
        assert_eq!(visible_toolbar_limit(1760.), 12);
        assert_eq!(status_badge_label_max_w(true, 1.0), 110.);
        assert_eq!(status_badge_label_max_w(false, 1.0), 136.);
        assert_eq!(status_badge_label_max_w(true, 1.35), 149.);
        assert_eq!(status_badge_label_max_w(false, f32::NAN), 147.);
    }

    #[test]
    fn modal_dimensions_clamp_requested_bounds_against_viewport() {
        assert_eq!(
            resolve_modal_dimensions(1280., 800., 36., None, None),
            (460., 540.)
        );
        assert_eq!(
            resolve_modal_dimensions(1280., 900., 36., Some(800.), Some(720.)),
            (800., 720.)
        );
        assert_eq!(
            resolve_modal_dimensions(1280., 900., 36., Some(1200.), Some(1200.)),
            (920., 820.)
        );
        assert_eq!(
            resolve_modal_dimensions(1280., 900., 36., Some(100.), Some(100.)),
            (320., 240.)
        );
        assert_eq!(
            resolve_modal_dimensions(500., 400., 40., Some(800.), Some(700.)),
            (476., 336.)
        );
        assert_eq!(
            resolve_modal_dimensions(1280., 800., 36., Some(f32::NAN), Some(f32::INFINITY)),
            (460., 540.)
        );
    }
}
