//! Host-owned renderers for the plugin UI workbench:
//! - Sidebar plugin panels (`render_plugin_sidebar`)
//! - Control bar status badge slot (`render_plugin_status_slot`)
//! - Declarative `PluginModal` built on `kit::modal::modal_shell` with async validation

pub(super) mod overlay;
mod widgets;

use std::rc::Rc;

use gpui::{
    AnyElement, App, Entity, InteractiveElement, IntoElement, MouseButton, ParentElement,
    SharedString, StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder, px,
};
use iris_api::{RemoteResource, SidebarPanel, StatusBadge};

use super::WindowShell;
use super::kit::modal::{ModalCallback, ModalShellSpec, modal_shell};
use super::kit::{panel_header, surface_card, tip};
use super::views::model_listener;
use crate::theme::{ThemeFonts, ThemeTokens};
use widgets::{WidgetSurface, render_plugin_widget};

pub(in crate::ui) const MAX_VISIBLE_STATUS_BADGES: usize = 2;

pub(in crate::ui) fn render_plugin_status_slot(
    model: &Entity<WindowShell>,
    cx: &App,
) -> Option<impl IntoElement> {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let badges: Vec<(String, StatusBadge)> = m
        .plugins()
        .status_badges()
        .into_iter()
        .map(|(pid, b)| (pid.to_string(), b.clone()))
        .collect();
    if badges.is_empty() {
        return None;
    }
    let t = ThemeTokens::of(cx);
    let mono_font = ThemeFonts::of(cx).mono;
    let total = badges.len();
    let overflow_count = total.saturating_sub(MAX_VISIBLE_STATUS_BADGES);
    let overflow_tip = (overflow_count > 0).then(|| {
        badges
            .iter()
            .skip(MAX_VISIBLE_STATUS_BADGES)
            .map(|(pid, b)| format!("{} ({pid})", b.text))
            .collect::<Vec<_>>()
            .join(" · ")
    });
    let visible = badges.into_iter().take(MAX_VISIBLE_STATUS_BADGES);
    Some(
        div()
            .flex()
            .items_center()
            .gap(px(4.))
            .pr(px(4.))
            .children(visible.map(|(pid, badge)| {
                let action = badge.action_id.clone();
                let label = badge.text.clone();
                let tip_str = badge.tooltip.clone().unwrap_or_else(|| {
                    format!(
                        "{} · {label} ({pid})",
                        loc.pick("插件状态", "Plugin Status")
                    )
                });
                let status_id = SharedString::from(format!("plugin-st:{pid}:{}", badge.id));
                div()
                    .id(status_id)
                    .flex_none()
                    .h(px((f32::from(t.control_h_sm) - 2.).max(20.)))
                    .px(px(7.))
                    .flex()
                    .items_center()
                    .gap(px(5.))
                    .rounded(t.radius_md)
                    .bg(t.panel)
                    .border_1()
                    .border_color(if badge.accent {
                        t.accent
                    } else {
                        t.line_strong
                    })
                    .font_family(mono_font.clone())
                    .text_size(t.text_xs)
                    .text_color(if badge.accent { t.text } else { t.text_muted })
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
                    .when(badge.accent, |d| {
                        d.child(div().flex_none().size(px(5.)).bg(t.accent))
                    })
                    .child(
                        div()
                            .max_w(px((110. * t.ui_scale).round()))
                            .min_w(px(0.))
                            .line_clamp(1)
                            .text_ellipsis()
                            .child(label),
                    )
            }))
            .when_some(overflow_tip, |d, tip_str| {
                d.child(
                    div()
                        .id("plugin-st-overflow")
                        .h(px((f32::from(t.control_h_sm) - 2.).max(20.)))
                        .px(px(6.))
                        .flex()
                        .items_center()
                        .rounded(t.radius_md)
                        .bg(t.panel)
                        .border_1()
                        .border_color(t.line_strong)
                        .font_family(mono_font.clone())
                        .text_size(t.text_xs)
                        .text_color(t.text_dim)
                        .whitespace_nowrap()
                        .tooltip(tip(tip_str, None))
                        .child(format!("+{overflow_count}")),
                )
            }),
    )
}

pub(in crate::ui) fn render_plugin_sidebar(
    model: &Entity<WindowShell>,
    window: &Window,
    cx: &App,
) -> impl IntoElement + use<> {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let panels: Vec<(String, SidebarPanel)> = m
        .plugins()
        .sidebar_panels()
        .into_iter()
        .map(|(pid, p)| (pid.to_string(), p.clone()))
        .collect();
    let empty = panels.is_empty();
    let t = ThemeTokens::of(cx);

    let mut panel_els: Vec<AnyElement> = Vec::with_capacity(panels.len());
    let mut missing_thumbs: Vec<(String, RemoteResource)> = Vec::new();
    for (pid, panel_data) in panels {
        let mut section_els: Vec<AnyElement> = Vec::with_capacity(panel_data.sections.len());
        for (si, section) in panel_data.sections.into_iter().enumerate() {
            let mut widget_els: Vec<AnyElement> = Vec::with_capacity(section.widgets.len());
            for (wi, widget) in section.widgets.into_iter().enumerate() {
                widget_els.push(render_plugin_widget(
                    model,
                    &pid,
                    wi,
                    widget,
                    WidgetSurface::Sidebar {
                        section_ix: si,
                        window,
                    },
                    &mut missing_thumbs,
                    t,
                    cx,
                ));
            }
            section_els.push(
                div()
                    .id(SharedString::from(format!(
                        "plugin-section:{}:{pid}:{si}",
                        pid.len()
                    )))
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .when(!section.heading.is_empty(), |d| {
                        d.child(
                            div()
                                .text_size(t.text_xs)
                                .text_color(t.text_faint)
                                .child(section.heading),
                        )
                    })
                    .children(widget_els)
                    .into_any_element(),
            );
        }
        panel_els.push(
            surface_card(0., t)
                .id(SharedString::from(format!(
                    "plugin-panel:{}:{pid}",
                    pid.len()
                )))
                .w_full()
                .p(px(0.))
                .rounded(t.radius_lg)
                .overflow_hidden()
                .child(panel_header(panel_data.title, None, None, t, cx))
                .child(
                    div()
                        .w_full()
                        .p(px(10.))
                        .flex()
                        .flex_col()
                        .gap(px(8.))
                        .children(section_els),
                )
                .into_any_element(),
        );
    }

    if !missing_thumbs.is_empty() {
        let weak = model.downgrade();
        window.on_next_frame(move |_, cx| {
            let _ = weak.update(cx, |this, cx| {
                this.request_widget_thumbnails(missing_thumbs, cx);
            });
        });
    }

    div()
        .id("plugin-sidebar-scroll")
        .w_full()
        .flex_1()
        .min_h(px(0.))
        .overflow_y_scroll()
        .p(px(10.))
        .flex()
        .flex_col()
        .gap(px(14.))
        .when(empty, |d| {
            d.child(
                div()
                    .px(px(4.))
                    .py(px(8.))
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .child(
                        div()
                            .text_size(t.text_md)
                            .text_color(t.text_dim)
                            .child(loc.pick(
                                "没有提供侧栏面板的启用插件",
                                "No enabled plugins provide a sidebar panel",
                            )),
                    )
                    .child(
                        div()
                            .text_size(t.text_sm)
                            .text_color(t.text_faint)
                            .child(loc.pick(
                                "在 设置 → 插件 中启用或添加外部插件",
                                "Enable or add plugins in Settings → Plugins",
                            )),
                    ),
            )
        })
        .children(panel_els)
}

pub(in crate::ui) fn render_plugin_modal(
    model: &Entity<WindowShell>,
    window: &Window,
    cx: &App,
) -> Option<AnyElement> {
    let m = model.read(cx);
    if m.has_host_consent() {
        return None;
    }
    let loc = m.ui_locale();
    let (pid, modal) = m
        .plugins()
        .active_modal()
        .map(|(p, md)| (p.to_string(), md.clone()))?;

    let t = ThemeTokens::of(cx);
    let vp = window.viewport_size();
    let scrim_top = f32::from(m.modal_scrim_top(t));
    let modal_w = (f32::from(vp.width) - 24.).clamp(0., 460.);
    let max_h = (f32::from(vp.height) - scrim_top - 24.).clamp(0., 540.);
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

    let submit_cb: ModalCallback<WindowShell> = Rc::new(|this, w, cx| {
        this.submit_active_plugin_modal(w, cx);
    });
    let cancel_cb: ModalCallback<WindowShell> = Rc::new(|this, w, cx| {
        this.cancel_active_plugin_modal(Some(w), cx);
    });

    let mut widget_nodes: Vec<AnyElement> = Vec::with_capacity(modal.widgets.len());
    let mut missing_thumbs: Vec<(String, RemoteResource)> = Vec::new();
    for (wi, widget) in modal.widgets.into_iter().enumerate() {
        widget_nodes.push(render_plugin_widget(
            model,
            &pid,
            wi,
            widget,
            WidgetSurface::Modal {
                modal_id: &modal.id,
                on_submit: submit_cb.clone(),
                window,
            },
            &mut missing_thumbs,
            t,
            cx,
        ));
    }
    if !missing_thumbs.is_empty() {
        let weak = model.downgrade();
        window.on_next_frame(move |_, cx| {
            let _ = weak.update(cx, |this, cx| {
                this.request_widget_thumbnails(missing_thumbs, cx);
            });
        });
    }

    let mut body_children: Vec<AnyElement> = Vec::with_capacity(widget_nodes.len() + 1);
    if let Some(sub) = modal.subtitle.filter(|s| !s.trim().is_empty()) {
        body_children.push(
            div()
                .text_size(t.text_sm)
                .text_color(t.text_dim)
                .child(sub)
                .into_any_element(),
        );
    }
    body_children.extend(widget_nodes);

    Some(modal_shell(
        model,
        ModalShellSpec::dialog(
            "plugin-modal",
            modal.title,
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
        .with_body_children(body_children, 12.)
        .with_error(modal_error)
        .with_submit_disabled(is_submitting),
        t,
        cx,
    ))
}
