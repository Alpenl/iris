//! Host-owned renderers for the plugin UI workbench:
//! - Sidebar plugin panels (`render_plugin_sidebar`)
//! - Control bar status badge slot (`render_plugin_status_slot`)
//! - Declarative `PluginModal` built on `kit::modal::modal_shell` with async validation

pub(super) mod overlay;
mod widgets;

use std::rc::Rc;

use gpui::{
    AnyElement, App, Entity, InteractiveElement, IntoElement, MouseButton, ParentElement, Rgba,
    SharedString, StatefulInteractiveElement, Styled, Svg, Window, canvas, div,
    prelude::FluentBuilder, px, svg,
};
use iris_api::{DockMode, RemoteResource, SidebarPanel, StatusBadge};
use iris_core::settings::ResolvedChromeStyle;

use super::WindowShell;
use super::kit::modal::{ModalCallback, ModalShellSpec, modal_shell};
use super::kit::{panel_header, surface_card, tip};
use super::state::PopoverKind;
use super::views::model_listener;
use crate::theme::{ThemeFonts, ThemeTokens};
use overlay::resolve_overlay_color;
use widgets::{WidgetSurface, render_plugin_widget};

pub(in crate::ui) const MAX_VISIBLE_STATUS_BADGES: usize = 2;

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

/// Width-responsive visible toolbar button budget (`4` / `8` / `12`) for a 1.0×-normalized dock width.
pub(in crate::ui) fn visible_toolbar_limit(norm_width: f32) -> usize {
    let w = if norm_width.is_finite() {
        norm_width.max(0.)
    } else {
        0.
    };
    if w >= 1120. {
        12
    } else if w >= 760. {
        8
    } else {
        4
    }
}

pub(in crate::ui) fn plugin_icon_svg(path: SharedString, size: f32, color: Rgba) -> Svg {
    svg()
        .path(path)
        .size(px(size))
        .flex_none()
        .text_color(color)
}

pub(in crate::ui) fn custom_plugin_icon(name: &str, size: f32, color: Rgba) -> Option<Svg> {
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

impl WindowShell {
    /// Returns the dock's logical available width normalized to 1.0× UI scale (matching
    /// `DockVisibility::for_scaled_width`), preferring the live `dock_bounds` probe and falling
    /// back to `dock_available_width(window)` or the last known window width.
    pub(in crate::ui) fn plugin_slot_norm_width(&self, window: Option<&Window>) -> f32 {
        let raw_w = self
            .chrome
            .probes
            .dock_bounds
            .get()
            .map(|b| f32::from(b.size.width))
            .filter(|w| w.is_finite() && *w > 0.)
            .or_else(|| window.map(|w| self.dock_available_width(w)))
            .unwrap_or_else(|| {
                let total = self.chrome.last_window_size.map_or(960., |(w, _)| w);
                let base = if !self.chrome.fullscreen && self.settings().directory_open {
                    (total - self.settings().directory_width).max(0.)
                } else {
                    total
                };
                let shell = self.app.effective_shell_config();
                match shell.dock {
                    DockMode::FloatingAutoHide | DockMode::BottomHover => {
                        let margin = shell.dock_margin.unwrap_or(12.);
                        let inner = (base - margin * 2.).max(0.);
                        match shell.floating_dock_max_width {
                            Some(max_w) if max_w <= 0. => inner,
                            Some(max_w) => inner.min(max_w),
                            None if shell.chrome_style == ResolvedChromeStyle::Floating => {
                                inner.min(760.)
                            }
                            None => inner,
                        }
                    }
                    DockMode::Docked | DockMode::Hidden => base,
                }
            });
        let scale = self.settings().ui_font_scale;
        let scale = if scale.is_finite() {
            scale.clamp(
                iris_core::settings::MIN_UI_FONT_SCALE,
                iris_core::settings::MAX_UI_FONT_SCALE,
            )
        } else {
            1.0
        };
        if raw_w.is_finite() {
            raw_w.max(0.) / scale
        } else {
            0.
        }
    }
}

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
        m.plugin_ui.status_overflow_anchor.set(None);
        return None;
    }
    let t = ThemeTokens::of(cx);
    let mono_font = ThemeFonts::of(cx).mono;
    let total = badges.len();
    let limit = visible_status_badge_limit(m.plugin_slot_norm_width(None));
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
            .gap(px(4.))
            .pr(px(4.))
            .children(visible.map(|(pid, badge)| {
                let action = badge.action_id.clone();
                let label = badge.text.clone();
                let custom_col = badge
                    .color
                    .as_ref()
                    .map(|c| resolve_overlay_color(c, 1.0, t));
                let dot_col = custom_col.or_else(|| badge.accent.then_some(t.accent));
                let border_col = custom_col.unwrap_or(if badge.accent {
                    t.accent
                } else {
                    t.line_strong
                });
                let text_col =
                    custom_col.unwrap_or(if badge.accent { t.text } else { t.text_muted });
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
                        d.child(div().flex_none().size(px(5.)).bg(col))
                    })
                    .child(
                        div()
                            .max_w(px((160. * t.ui_scale).round()))
                            .min_w(px(0.))
                            .line_clamp(1)
                            .text_ellipsis()
                            .child(label),
                    )
            }))
            .when_some(overflow_tip, |d, tip_str| {
                let btn = div()
                    .id(("plugin-st-overflow", usize::from(pop_open)))
                    .h(px((f32::from(t.control_h_sm) - 2.).max(20.)))
                    .px(px(6.))
                    .flex()
                    .items_center()
                    .rounded(t.radius_md)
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
            let section_key = format!("{}:{pid}:{si}:{}", pid.len(), section.heading);
            let default_collapsed = section.collapsed;
            let is_collapsed = section.collapsible
                && m.is_plugin_section_collapsed(&section_key, default_collapsed);
            let mut widget_els: Vec<AnyElement> = Vec::new();
            if !is_collapsed {
                widget_els.reserve(section.widgets.len());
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
                        .px(px(4.))
                        .py(px(2.))
                        .rounded(t.radius_sm)
                        .flex()
                        .items_center()
                        .gap(px(5.))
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
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .line_clamp(1)
                                .text_ellipsis()
                                .child(title),
                        )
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
                    .gap(px(6.))
                    .children(heading_el)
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
                modal_w,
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

    let mut spec = ModalShellSpec::dialog(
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
    .with_submit_disabled(is_submitting);
    if modal.hide_footer {
        spec.footer = None;
    }

    Some(modal_shell(model, spec, t, cx))
}

#[cfg(test)]
mod tests {
    use super::{
        MAX_VISIBLE_STATUS_BADGES, resolve_modal_dimensions, visible_status_badge_limit,
        visible_toolbar_limit,
    };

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

        assert_eq!(visible_toolbar_limit(f32::NAN), 4);
        assert_eq!(visible_toolbar_limit(-100.), 4);
        assert_eq!(visible_toolbar_limit(759.9), 4);
        assert_eq!(visible_toolbar_limit(760.), 8);
        assert_eq!(visible_toolbar_limit(1119.9), 8);
        assert_eq!(visible_toolbar_limit(1120.), 12);
        assert_eq!(visible_toolbar_limit(1920.), 12);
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
