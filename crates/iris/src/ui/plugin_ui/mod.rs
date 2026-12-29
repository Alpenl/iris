//! Host-owned renderers for the plugin UI workbench:
//! - Sidebar plugin panels (`render_plugin_sidebar`)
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
    Rgba, SharedString, StatefulInteractiveElement, Styled, Svg, Window, div,
    prelude::FluentBuilder, px, svg,
};
use iris_api::{PluginModal, RemoteResource};

use super::WindowShell;
use super::draft::Dialog;
use super::kit::modal::{ModalCallback, ModalShellSpec, modal_shell};
use super::kit::text_buffer::{TextInputBuffers, format_slider_value};
use super::kit::{
    Button, ButtonSize, ButtonVariant, ellipsis_text, hstack, text_label, tip, vstack,
};
use super::state::InlinePluginForm;
use super::views::model_listener;
use super::window_manager::draft_close::Closing;
use crate::theme::{SPACE_MD, SPACE_SM, SPACE_XS, ThemeTokens};
use overlay::resolve_overlay_color;
use widgets::{WidgetRenderCtx, WidgetSurface, render_plugin_widget};

pub(in crate::ui) use svg_cache::InlineSvgCache;
use svg_cache::{InlineSvgLookup, InlineSvgRequest, MAX_INLINE_SVG_RASTER_DIM};
pub(in crate::ui) use widgets::ActiveSliderDrag;
fn render_widget_list(
    model: &Entity<WindowShell>,
    pid: &str,
    surface: &WidgetSurface<'_>,
    widgets: impl IntoIterator<Item = iris_api::Widget>,
    missing_thumbs: &mut Vec<(String, RemoteResource)>,
    t: ThemeTokens,
    cx: &App,
) -> Vec<AnyElement> {
    let mut rctx = WidgetRenderCtx {
        model,
        pid,
        surface,
        missing_thumbs,
        t,
        cx,
    };
    widgets
        .into_iter()
        .enumerate()
        .map(|(wi, w)| render_plugin_widget(&mut rctx, wi, w))
        .collect()
}

fn schedule_missing_thumbs(
    model: &Entity<WindowShell>,
    window: &Window,
    missing: Vec<(String, RemoteResource)>,
    sidebar_pid: Option<&str>,
) {
    if missing.is_empty() {
        return;
    }
    let weak = model.downgrade();
    let guard_pid = sidebar_pid.map(str::to_owned);
    window.on_next_frame(move |window, cx| {
        if guard_pid.is_some() && !window.is_visible() {
            return;
        }
        let _ = weak.update(cx, |this, cx| {
            if guard_pid
                .as_deref()
                .is_none_or(|pid| this.displayed_panel_provider().as_deref() == Some(pid))
            {
                this.request_widget_thumbnails(missing, cx);
            }
        });
    });
}

fn render_widgets_with_thumbs(
    model: &Entity<WindowShell>,
    pid: &str,
    surface: &WidgetSurface<'_>,
    widgets: impl IntoIterator<Item = iris_api::Widget>,
    window: &Window,
    t: ThemeTokens,
    cx: &App,
) -> Vec<AnyElement> {
    let mut missing = Vec::new();
    let nodes = render_widget_list(model, pid, surface, widgets, &mut missing, t, cx);
    schedule_missing_thumbs(model, window, missing, None);
    nodes
}

fn loading_lines(t: ThemeTokens) -> Div {
    vstack(18.).w_full().p(px(10.)).children(
        [0.62, 0.42, 0.72].map(|fraction| div().h(px(8.)).w(gpui::relative(fraction)).bg(t.hover)),
    )
}

fn render_panel_contents(
    model: &Entity<WindowShell>,
    m: &panels::PanelMount,
    width: f32,
    window: &Window,
    cx: &App,
) -> AnyElement {
    let t = ThemeTokens::of(cx);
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
        render_widgets_with_thumbs(
            model,
            pid,
            &surface,
            m.widgets.iter().cloned(),
            window,
            t,
            cx,
        )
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
    if let Some(doc) = primary {
        let extra = if footer_group { children.pop() } else { None };
        children.extend(panels::documents::footer(model, doc, extra, window, cx));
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
        .when(m.revision.0 == 0 && m.widgets.is_empty(), |d| {
            d.child(loading_lines(t))
        })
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

const PAD_TIGHT: f32 = 2.;
const GAP_CHIP: f32 = 5.;
const PAD_COMPACT: f32 = 6.;
const PAD_PANEL: f32 = 10.;
const GAP_SECTION: f32 = 14.;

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
    let panel = m
        .visible_sidebar_panels()
        .find(|(pid, _, _)| *pid == plugin_id);
    let t = ThemeTokens::of(cx);

    let mut has_list = false;
    let mut missing_thumbs: Vec<(String, RemoteResource)> = Vec::new();
    let panel_el = panel.map(|(pid, panel_data, session)| {
        let mut section_els: Vec<AnyElement> = Vec::with_capacity(panel_data.sections.len());
        for (si, section) in panel_data.sections.iter().enumerate() {
            let list_section = section
                .widgets
                .iter()
                .any(|w| matches!(w, iris_api::Widget::Collection { .. }));
            has_list |= list_section;
            let toggle = m.plugin_section_toggle(pid, si, section);
            let widget_els = if matches!(toggle, Some((_, true))) {
                Vec::new()
            } else {
                let surface = WidgetSurface::Sidebar {
                    session,
                    section_ix: si,
                    window,
                };
                render_widget_list(
                    model,
                    pid,
                    &surface,
                    section.widgets.iter().cloned(),
                    &mut missing_thumbs,
                    t,
                    cx,
                )
            };
            let heading_el = if let Some((key, is_collapsed)) = toggle {
                let default_collapsed = section.collapsed;
                let title = if section.heading.trim().is_empty() {
                    loc.pick("分区", "Section").to_string()
                } else {
                    section.heading.clone()
                };
                let toggle_id =
                    SharedString::from(format!("plugin-section-toggle:{}:{pid}:{si}", pid.len()));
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
                                key.clone(),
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
                    text_label(section.heading.clone(), t.text_xs, t.text_faint).into_any_element(),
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
    });

    schedule_missing_thumbs(model, window, missing_thumbs, Some(plugin_id));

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
                .children(panel_el),
        )
}

pub(in crate::ui) fn connected_green(t: ThemeTokens) -> Rgba {
    if t.is_dark() {
        gpui::rgba(0x34D399FF)
    } else {
        gpui::rgba(0x16803CFF)
    }
}

#[derive(Clone, Copy)]
enum OpenIn {
    Browser,
    Iris(fn(&url::Url)),
}

fn web_link(raw: &str) -> Option<url::Url> {
    let url = url::Url::parse(raw).ok()?;
    (matches!(url.scheme(), "https" | "http")
        && url.has_host()
        && url.username().is_empty()
        && url.password().is_none()
        && url.port() != Some(0))
    .then_some(url)
}

fn link_host(target: &url::Url) -> &str {
    &target[url::Position::BeforeHost..url::Position::AfterPort]
}

impl WindowShell {
    // Use the parsed URL for both the security decision and the actual open.
    // A plugin-supplied label, path or query must never supply the host.
    fn confirm_plugin_link(
        &mut self,
        pid: &str,
        target: url::Url,
        destination: OpenIn,
        current: impl Fn(&WindowShell) -> bool + 'static,
        cx: &mut gpui::Context<Self>,
    ) {
        if self.prompt_covers_forms() || !current(self) {
            return;
        }
        let loc = self.ui_locale();
        let plugin = self.plugins().display_name(pid);
        let host = link_host(&target);
        let title = match (destination, loc.is_zh()) {
            (OpenIn::Browser, true) => format!("在浏览器里打开 {host}"),
            (OpenIn::Browser, false) => format!("Open {host} in your browser"),
            (OpenIn::Iris(_), true) => format!("在 Iris 内打开 {host}"),
            (OpenIn::Iris(_), false) => format!("Open {host} in Iris"),
        };
        let message = if loc.is_zh() {
            format!("这是「{plugin}」给的链接。")
        } else {
            format!("This link was provided by “{plugin}”.")
        };
        let dialog = Dialog::new(
            loc,
            title,
            message,
            loc.pick("打开", "Open"),
            move |s, _, cx| {
                if !s.prompt_covers_forms() && current(s) {
                    match destination {
                        OpenIn::Browser => cx.open_url(target.as_str()),
                        OpenIn::Iris(open) => open(&target),
                    }
                }
            },
        );
        self.show_draft_dialog(dialog, cx);
    }
}

// A rendered click can arrive after a plugin refreshed or replaced its form.
fn matches_submission(
    active: Option<(&str, &PluginModal, u64)>,
    session: u64,
    action: Option<&str>,
) -> bool {
    active.is_some_and(|(_, modal, current)| {
        current == session
            && action.is_none_or(|id| {
                !modal.hide_footer && modal.secondary_actions.iter().any(|a| a.id == id)
            })
    })
}

// Only ordinary modal fields are removed by clear_modal_fields. Independent
// TextArea drafts keep their own revision, export and receipt lifecycle.
fn form_changed(inputs: &TextInputBuffers, prefix: &str, widgets: &[iris_api::Widget]) -> bool {
    use iris_api::{TextAreaContent, Widget};
    widgets.iter().any(|widget| {
        let changed = |id: &str, initial: &str| {
            inputs
                .form_fields
                .get(&format!("{prefix}{id}"))
                .is_some_and(|f| f.text() != initial)
        };
        match widget {
            Widget::Row { children, .. }
            | Widget::Column { children, .. }
            | Widget::Card { children, .. } => form_changed(inputs, prefix, children),
            Widget::Input { id, value, .. }
            | Widget::Select {
                id,
                selected: value,
                ..
            }
            | Widget::Document {
                id,
                content: TextAreaContent::Form { value },
                ..
            } => changed(id, value),
            Widget::Toggle { id, checked, .. } => {
                changed(id, if *checked { "true" } else { "false" })
            }
            Widget::Slider {
                id, value, step, ..
            } => changed(id, &format_slider_value(*value, *step)),
            _ => false,
        }
    })
}

impl WindowShell {
    pub(super) fn edited_plugin_form(&self) -> Option<u64> {
        let (pid, modal, session) = self.plugins().window().active_modal_session()?;
        let prefix = format!("modal:{pid}:{}:", modal.id);
        (self.text_inputs.is_current_modal(session)
            && form_changed(&self.text_inputs, &prefix, &modal.widgets))
        .then_some(session)
    }

    pub(super) fn guard_plugin_form_close(
        &mut self,
        intent: Option<&Closing>,
        cx: &mut gpui::Context<Self>,
    ) -> bool {
        let Some(session) = self.edited_plugin_form() else {
            return false;
        };
        let loc = self.ui_locale();
        let intent = intent.cloned();
        let dialog = Dialog::new(
            loc,
            loc.pick("不保存这次输入？", "Discard your changes?"),
            loc.pick(
                "关掉后，这次改过的表单内容会丢失。",
                "Closing this form will discard your changes.",
            ),
            loc.pick("不保存", "Don’t Save"),
            move |s, w, cx| {
                // The presentation can change or end while the prompt is open.
                // Keep the host session only, never a copy of form credentials.
                if s.prompt_covers_forms() || s.edited_plugin_form() != Some(session) {
                    return;
                }
                s.cancel_active_plugin_modal(Some(w), cx);
                if let Some(intent) = intent {
                    intent.resume(s, cx);
                }
            },
        )
        .destructive(loc);
        self.show_draft_dialog(dialog, cx);
        true
    }

    pub(super) fn guard_plugin_form_escape(
        &mut self,
        held: bool,
        window: &Window,
        cx: &mut gpui::Context<Self>,
    ) -> bool {
        let visible = match self.top_overlay_layer() {
            Some(super::state::ActiveOverlayLayer::FloatingPluginModal) => {
                self.is_player_window(window)
            }
            None => self.is_active_plugin_modal_inline() && self.inline_form_tabs_here(window),
            _ => false,
        };
        if !visible
            || (self.text_inputs.form_focused_here(window)
                && self
                    .text_inputs
                    .active_form_key()
                    .and_then(|key| self.text_inputs.form_fields.get(key))
                    .is_some_and(|f| f.marked_range.is_some()))
        {
            return false;
        }
        held || self.guard_plugin_form_close(None, cx)
    }
}

fn submit_callback(session: u64, action: Option<String>) -> ModalCallback<WindowShell> {
    Rc::new(move |this, w, cx| {
        if !this.prompt_covers_forms()
            && !this.plugins().modal().is_submitting(session)
            && matches_submission(
                this.plugins().window().active_modal_session(),
                session,
                action.as_deref(),
            )
        {
            this.submit_active_plugin_modal(action.clone(), w, cx);
        }
    })
}

fn cancel_callback(session: Option<u64>) -> ModalCallback<WindowShell> {
    Rc::new(move |this, w, cx| {
        if this
            .plugins()
            .window()
            .active_modal_session()
            .map(|(_, _, current)| current)
            == session
            && !this.prompt_covers_forms()
            && !this.guard_plugin_form_close(None, cx)
        {
            this.cancel_active_plugin_modal(Some(w), cx);
        }
    })
}

fn secondary_buttons(
    model: &Entity<WindowShell>,
    session: u64,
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
            let id = SharedString::from(format!("modal-action:{session}:{}", action.id));
            let submit = submit_callback(session, Some(action.id.clone()));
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
            text_label(subtitle, t.text_sm, t.text_dim).into_any_element(),
        );
    }
    widgets
}

fn render_inline_form_header(
    model: &Entity<WindowShell>,
    inline: Option<&InlinePluginForm>,
    cancel: ModalCallback<WindowShell>,
    hide_dividers: bool,
    loc: iris_core::locale::UiLocale,
    t: ThemeTokens,
) -> Div {
    let mut title = hstack(4.).flex_1().min_w_0().child(
        Button::ghost("inline-form-back", t)
            .child("‹")
            .text_size(t.text_lg)
            .tooltip(tip(loc.pick("返回", "Back"), None))
            .on_click(model_listener(model, move |this, _, w, cx| {
                cancel(this, w, cx)
            })),
    );
    if let Some(form) = inline {
        let label = if let Some((_, name)) = &form.editing_source {
            format!("{} {name}", loc.pick("编辑", "Edit"))
        } else {
            format!("{} {}", loc.pick("添加", "Add"), form.add_label)
        };
        title = title.child(
            ellipsis_text(label)
                .flex_1()
                .text_size(t.text_sm)
                .text_color(t.text),
        );
    }

    div()
        .w_full()
        .flex_none()
        .px(px(PAD_PANEL))
        .py(px(PAD_COMPACT))
        .flex()
        .items_center()
        .when(!hide_dividers, |d| d.border_b_1().border_color(t.line))
        .child(title)
}

struct PreparedPluginModal {
    title: String,
    hide_footer: bool,
    scroll_handle: gpui::ScrollHandle,
    is_submitting: bool,
    modal_error: Option<SharedString>,
    submit_label: String,
    cancel_label: String,
    submit_cb: ModalCallback<WindowShell>,
    secondary_buttons: Vec<AnyElement>,
    status: Option<(SharedString, Option<Rgba>)>,
    body_children: Vec<AnyElement>,
}

impl PreparedPluginModal {
    fn prepare(
        model: &Entity<WindowShell>,
        m: &WindowShell,
        (pid, modal, session): (&str, &PluginModal, u64),
        (modal_w, inline_sidebar): (f32, bool),
        window: &Window,
        t: ThemeTokens,
        cx: &App,
    ) -> Self {
        let loc = m.ui_locale();
        let (busy_lbl, default_submit, btn_size) = if inline_sidebar {
            (
                loc.pick("连接中…", "Connecting…"),
                loc.pick("保存并连接", "Save & Connect"),
                ButtonSize::Sm,
            )
        } else {
            (
                loc.pick("处理中…", "Working…"),
                loc.pick("确认", "Confirm"),
                ButtonSize::Md,
            )
        };
        let scroll_handle = m.text_inputs.modal_scroll.clone();
        let is_submitting = m.plugins().modal().is_submitting(session);
        let modal_error = m
            .plugins()
            .modal()
            .error()
            .map(|err| SharedString::from(err.to_owned()));
        let submit_label = if is_submitting {
            busy_lbl.into()
        } else {
            modal
                .submit_label
                .clone()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| default_submit.into())
        };
        let cancel_label = modal
            .cancel_label
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| loc.pick("取消", "Cancel").into());
        let submit_cb = submit_callback(session, None);
        let secondary_buttons = secondary_buttons(
            model,
            session,
            modal,
            btn_size,
            is_submitting.then_some(submit_label.as_str()),
            t,
        );
        let status = m.plugins().modal().status(modal).map(|st| {
            let color = st.color.as_ref().map(|c| resolve_overlay_color(c, 1.0, t));
            (SharedString::from(st.text.clone()), color)
        });
        let widgets = m.text_inputs.filter_visible_modal_widgets(pid, modal);
        let surface = WidgetSurface::Modal {
            session,
            modal_id: &modal.id,
            modal_w,
            inline_sidebar,
            on_submit: submit_cb.clone(),
            window,
        };
        let widget_nodes = render_widgets_with_thumbs(model, pid, &surface, widgets, window, t, cx);
        let body_children = modal_body_children(modal.subtitle.clone(), widget_nodes, t);
        Self {
            title: modal.title.clone(),
            hide_footer: modal.hide_footer,
            scroll_handle,
            is_submitting,
            modal_error,
            submit_label,
            cancel_label,
            submit_cb,
            secondary_buttons,
            status,
            body_children,
        }
    }
}

fn render_inline_form_active_body(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    active: (&str, &PluginModal, u64),
    cancel: ModalCallback<WindowShell>,
    window: &Window,
    t: ThemeTokens,
    cx: &App,
) -> AnyElement {
    let sb_w = m.effective_sidebar_content_width(f32::from(window.viewport_size().width));
    let prep = PreparedPluginModal::prepare(model, m, active, (sb_w, true), window, t, cx);
    // A modal error has no field id. Keep it directly below the inputs.
    let error_banner = prep
        .modal_error
        .map(|err| text_label(err, t.text_sm, t.danger).w_full());
    let status_line = prep.status.map(|(text, color)| {
        div()
            .text_size(t.text_xs)
            .text_color(color.unwrap_or(t.text_dim))
            .child(text)
    });
    let submit_cb = prep.submit_cb;
    let footer = (!prep.hide_footer).then(|| {
        vstack(6.)
            .w_full()
            .pt(px(SPACE_XS))
            .child(
                hstack(PAD_COMPACT)
                    .w_full()
                    .flex_wrap()
                    .justify_end()
                    .child(
                        Button::text(
                            "inline-form-cancel",
                            prep.cancel_label,
                            ButtonVariant::Secondary,
                            ButtonSize::Sm,
                            t,
                        )
                        .on_click(model_listener(model, move |this, _, w, cx| {
                            cancel(this, w, cx)
                        })),
                    )
                    .children(prep.secondary_buttons)
                    .child(
                        Button::text(
                            "inline-form-submit",
                            prep.submit_label,
                            ButtonVariant::Primary,
                            ButtonSize::Sm,
                            t,
                        )
                        .busy(prep.is_submitting)
                        .on_click(model_listener(
                            model,
                            move |this, _, w, cx| {
                                submit_cb(this, w, cx);
                            },
                        )),
                    ),
            )
            .children(status_line)
    });

    div()
        .id("sidebar-inline-form-scroll")
        .w_full()
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .track_scroll(&prep.scroll_handle)
        .flex()
        .flex_col()
        .px(px(PAD_PANEL))
        .pt(px(PAD_PANEL))
        .gap(px(SPACE_SM))
        .children(
            prep.body_children
                .into_iter()
                .map(|child| div().w_full().flex_none().flex().flex_col().child(child)),
        )
        .children(error_banner.map(|error| error.flex_none()))
        .children(footer.map(|footer| footer.flex_none()))
        .child(div().flex_none().h(px(PAD_TIGHT)))
        .into_any_element()
}

/// Inline sidebar form with a single back action and title,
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
    let hide_dividers = m.hide_shell_dividers();
    let inline = m.catalog_ui.inline_form.clone();
    let active = m
        .plugins()
        .window()
        .active_modal_session()
        .filter(|(pid, _, _)| inline.as_ref().is_some_and(|f| f.plugin_id == *pid));
    let cancel = cancel_callback(active.map(|(_, _, session)| session));
    let header = render_inline_form_header(
        model,
        inline.as_ref(),
        cancel.clone(),
        hide_dividers,
        loc,
        t,
    );

    let body: AnyElement = if let Some(active) = active {
        render_inline_form_active_body(model, m, active, cancel, window, t, cx)
    } else {
        vstack(10.)
            .w_full()
            .flex_1()
            .p(px(SPACE_MD))
            .child(loading_lines(t))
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
    let active @ (_, modal, session) = m.plugins().window().active_modal_session()?;

    let t = ThemeTokens::of(cx);
    let vp = window.viewport_size();
    let scrim_top_px = m.modal_scrim_top(t);
    let (modal_w, max_h) = resolve_modal_dimensions(
        f32::from(vp.width),
        f32::from(vp.height),
        f32::from(scrim_top_px),
        modal.width,
        modal.max_height,
    );
    let prep = PreparedPluginModal::prepare(model, m, active, (modal_w, false), window, t, cx);

    let mut spec = ModalShellSpec::dialog(
        "plugin-modal",
        prep.title,
        scrim_top_px,
        modal_w,
        max_h,
        prep.cancel_label,
        prep.submit_label,
        div().into_any_element(),
        cancel_callback(Some(session)),
        prep.submit_cb,
    )
    .with_session_key(session)
    .with_body_scroll_handle(prep.scroll_handle)
    .with_body_children(prep.body_children, SPACE_MD)
    .with_error(prep.modal_error)
    .with_status(prep.status)
    .with_secondary_buttons(prep.secondary_buttons)
    .with_submit_busy(prep.is_submitting);
    if prep.hide_footer {
        spec.footer = None;
    }

    Some(modal_shell(model, spec, t, cx))
}

#[cfg(test)]
mod tests {
    use super::resolve_modal_dimensions;

    #[test]
    fn link_confirmation_uses_the_resolved_host_and_port_only() {
        use super::{link_host, web_link};
        let target =
            web_link("https://EXAMPLE.org:8443/other.com?token=hidden#example.net").unwrap();
        assert_eq!(link_host(&target), "example.org:8443");
        assert_eq!(
            link_host(&web_link("http://[::1]:8080/path").unwrap()),
            "[::1]:8080"
        );
        assert_eq!(
            link_host(&web_link("https://bücher.example/").unwrap()),
            "xn--bcher-kva.example"
        );
        for bad in [
            "file:///tmp/a",
            "javascript:void(0)",
            "https://trusted.example@other.example/",
            "https://example.org:0/",
        ] {
            assert!(web_link(bad).is_none());
        }
    }

    #[test]
    fn discarding_a_form_checks_only_its_own_edits_and_never_exports_secrets() {
        use super::{TextInputBuffers, form_changed};
        use crate::ui::kit::text_buffer::TextInputState;
        let fields = [iris_api::Widget::Input {
            id: "password".into(),
            label: None,
            value: String::new(),
            placeholder: String::new(),
            secret: true,
            action_id: None,
            visible_when: None,
        }];
        let mut inputs = TextInputBuffers::default();
        let key = "modal:p:login:password";
        let field = TextInputState::default();
        field.mark_secret();
        inputs.form_fields.insert(key.into(), field);
        assert!(!form_changed(&inputs, "modal:p:login:", &fields));
        inputs
            .form_fields
            .get_mut(key)
            .unwrap()
            .insert_paste("edited");
        assert!(form_changed(&inputs, "modal:p:login:", &fields));
        assert!(!form_changed(&inputs, "modal:q:login:", &fields));
        assert!(inputs.pending_drafts().next().is_none());
        inputs.form_fields.get_mut(key).unwrap().clear();
        assert!(!form_changed(&inputs, "modal:p:login:", &fields));
    }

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
        let accepts = |session, modal: &iris_api::PluginModal| {
            super::matches_submission(Some(("demo", modal, session)), 1, Some("test"))
        };
        assert!(accepts(1, &modal));
        modal.secondary_actions.reverse();
        assert!(accepts(1, &modal));
        assert!(!accepts(2, &modal));
        assert!(!super::matches_submission(
            Some(("another", &modal, 3)),
            1,
            Some("test")
        ));
        modal.hide_footer = true;
        assert!(!accepts(1, &modal));
        modal.hide_footer = false;
        modal.secondary_actions.pop();
        assert!(!accepts(1, &modal));
        assert!(super::matches_submission(
            Some(("demo", &modal, 1)),
            1,
            None
        ));
        modal.id = "next".into();
        assert!(!super::matches_submission(
            Some(("demo", &modal, 4)),
            1,
            None
        ));
        assert!(!super::matches_submission(None, 1, None));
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
