//! Centered modal dialog shell (`t.radius_lg`, scrim click/scroll isolation)
//! and popup/context-menu row primitives, generic over any target GPUI entity.

use crate::ui::kit::IconSize;
use std::rc::Rc;

#[cfg(any(debug_assertions, feature = "devtools"))]
use std::cell::Cell;

#[cfg(any(debug_assertions, feature = "devtools"))]
use gpui::Bounds;
use gpui::{
    AnyElement, App, Context, Div, ElementId, Entity, FontWeight, InteractiveElement, IntoElement,
    MouseButton, ParentElement, Pixels, Rgba, ScrollHandle, SharedString, Stateful,
    StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder, px,
};

use super::super::WindowShell;
use super::super::views::model_listener;
use super::{Button, ButtonSize, ButtonVariant, ellipsis_text, icon, panel_header, tip_in};
use crate::assets::Icon;
use crate::theme::{ActiveLocale, ThemeFonts, ThemeTokens};

pub(in crate::ui) type ModalCallback<V> = Rc<dyn Fn(&mut V, &mut Window, &mut Context<V>)>;

#[cfg(any(debug_assertions, feature = "devtools"))]
pub(in crate::ui) type ModalBoundsProbe = Rc<Cell<Option<Bounds<Pixels>>>>;

#[cfg(any(debug_assertions, feature = "devtools"))]
#[derive(Clone, Copy, Debug)]
pub(in crate::ui) struct ModalSubmitState {
    pub(in crate::ui) bounds: Bounds<Pixels>,
    pub(in crate::ui) enabled: bool,
}

#[cfg(any(debug_assertions, feature = "devtools"))]
pub(in crate::ui) type ModalSubmitProbe = Rc<Cell<Option<ModalSubmitState>>>;

pub(in crate::ui) struct ModalFooterSpec<V> {
    pub(in crate::ui) cancel_label: SharedString,
    pub(in crate::ui) submit_label: SharedString,
    pub(in crate::ui) submit_key: Option<u64>,
    pub(in crate::ui) submit_busy: bool,
    pub(in crate::ui) submit_disabled_reason: Option<SharedString>,
    pub(in crate::ui) cancel_hint: Option<SharedString>,
    pub(in crate::ui) submit_hint: Option<SharedString>,
    pub(in crate::ui) submit_danger: bool,
    pub(in crate::ui) secondary_buttons: Vec<AnyElement>,
    pub(in crate::ui) on_submit: ModalCallback<V>,
    #[cfg(any(debug_assertions, feature = "devtools"))]
    pub(in crate::ui) cancel_probe: Option<ModalBoundsProbe>,
    #[cfg(any(debug_assertions, feature = "devtools"))]
    pub(in crate::ui) submit_probe: Option<ModalSubmitProbe>,
}

pub(in crate::ui) struct ModalShellSpec<V> {
    pub(in crate::ui) id_prefix: &'static str,
    pub(in crate::ui) title: SharedString,
    pub(in crate::ui) header_hint: Option<SharedString>,
    pub(in crate::ui) error: Option<SharedString>,
    pub(in crate::ui) status: Option<(SharedString, Option<Rgba>)>,
    pub(in crate::ui) scrim_top: Pixels,
    pub(in crate::ui) width: f32,
    pub(in crate::ui) fixed_height: Option<f32>,
    pub(in crate::ui) max_height: f32,
    pub(in crate::ui) raw_body: bool,
    /// Use a single padded surface for a short title, form and action row.
    pub(in crate::ui) plain: bool,
    pub(in crate::ui) accent_border: bool,
    session_id: ElementId,
    pub(in crate::ui) body_scroll_handle: Option<ScrollHandle>,
    pub(in crate::ui) body_children: Option<Vec<AnyElement>>,
    pub(in crate::ui) body_gap: f32,
    pub(in crate::ui) body: AnyElement,
    pub(in crate::ui) on_cancel: ModalCallback<V>,
    pub(in crate::ui) footer: Option<ModalFooterSpec<V>>,
}

impl<V> ModalShellSpec<V> {
    #[allow(clippy::too_many_arguments)]
    pub(in crate::ui) fn dialog(
        id_prefix: &'static str,
        title: impl Into<SharedString>,
        scrim_top: Pixels,
        width: f32,
        max_height: f32,
        cancel_label: impl Into<SharedString>,
        submit_label: impl Into<SharedString>,
        body: AnyElement,
        on_cancel: ModalCallback<V>,
        on_submit: ModalCallback<V>,
    ) -> Self {
        Self {
            id_prefix,
            title: title.into(),
            header_hint: None,
            error: None,
            status: None,
            scrim_top,
            width,
            fixed_height: None,
            max_height,
            raw_body: false,
            plain: false,
            accent_border: false,
            session_id: (id_prefix, 0usize).into(),
            body_scroll_handle: None,
            body_children: None,
            body_gap: 0.,
            body,
            on_cancel,
            footer: Some(ModalFooterSpec {
                cancel_label: cancel_label.into(),
                submit_label: submit_label.into(),
                submit_key: None,
                submit_busy: false,
                submit_disabled_reason: None,
                cancel_hint: None,
                submit_hint: None,
                submit_danger: false,
                secondary_buttons: Vec::new(),
                on_submit,
                #[cfg(any(debug_assertions, feature = "devtools"))]
                cancel_probe: None,
                #[cfg(any(debug_assertions, feature = "devtools"))]
                submit_probe: None,
            }),
        }
    }

    pub(in crate::ui) fn with_error(mut self, error: Option<SharedString>) -> Self {
        self.error = error;
        self
    }

    pub(in crate::ui) fn with_status(
        mut self,
        status: Option<(SharedString, Option<Rgba>)>,
    ) -> Self {
        self.status = status;
        self
    }

    pub(in crate::ui) fn with_secondary_buttons(mut self, buttons: Vec<AnyElement>) -> Self {
        if let Some(footer) = &mut self.footer {
            footer.secondary_buttons = buttons;
        }
        self
    }

    pub(in crate::ui) fn with_submit_busy(mut self, busy: bool) -> Self {
        if let Some(footer) = &mut self.footer {
            footer.submit_busy = busy;
        }
        self
    }

    pub(in crate::ui) fn with_submit_danger(mut self, danger: bool) -> Self {
        if let Some(footer) = &mut self.footer {
            footer.submit_danger = danger;
        }
        self
    }

    /// Scope the scroll position and every pending press, including the footer.
    pub(in crate::ui) fn with_session_key(mut self, key: impl std::hash::Hash) -> Self {
        self.session_id = super::stable_element_id(self.id_prefix, key);
        self
    }

    pub(in crate::ui) fn with_body_scroll_handle(mut self, handle: ScrollHandle) -> Self {
        self.body_scroll_handle = Some(handle);
        self
    }

    pub(in crate::ui) fn with_body_children(mut self, children: Vec<AnyElement>, gap: f32) -> Self {
        self.body_children = Some(children);
        self.body_gap = gap;
        self
    }

    #[cfg(any(debug_assertions, feature = "devtools"))]
    pub(in crate::ui) fn with_footer_probes(
        mut self,
        cancel: ModalBoundsProbe,
        submit: ModalSubmitProbe,
    ) -> Self {
        if let Some(footer) = &mut self.footer {
            footer.cancel_probe = Some(cancel);
            footer.submit_probe = Some(submit);
        }
        self
    }
}

#[cfg(any(debug_assertions, feature = "devtools"))]
fn footer_probe<T: 'static>(
    slot: Rc<Cell<Option<T>>>,
    value: impl FnOnce(Bounds<Pixels>) -> T + 'static,
) -> impl IntoElement {
    gpui::canvas(
        move |rect, window, _| {
            let clipped = rect.intersect(&window.content_mask().bounds);
            if clipped.size.width > px(0.) && clipped.size.height > px(0.) {
                slot.set(Some(value(clipped)));
            }
        },
        |_, _, _, _| {},
    )
    .absolute()
    .inset_0()
    .size_full()
}

/// Centered modal shell with scrim backdrop anchored below any docked titlebar
/// that stops click/scroll propagation and blurs modal form focus on surface click-away.
pub(in crate::ui) fn modal_shell(
    entity: &Entity<WindowShell>,
    spec: ModalShellSpec<WindowShell>,
    t: ThemeTokens,
    cx: &App,
) -> AnyElement {
    modal_root(entity, spec, t, cx).into_any_element()
}

// Set the trusted font on the positioned scrim itself. A flow wrapper around an
// absolute scrim has no intrinsic height and can clip the entire consent dialog.
pub(in crate::ui) fn trusted_modal_shell(
    entity: &Entity<WindowShell>,
    spec: ModalShellSpec<WindowShell>,
    t: ThemeTokens,
    cx: &App,
) -> AnyElement {
    modal_root(entity, spec, t, cx)
        .font_family(ThemeFonts::builtin().ui)
        .into_any_element()
}

fn modal_root(
    entity: &Entity<WindowShell>,
    spec: ModalShellSpec<WindowShell>,
    t: ThemeTokens,
    cx: &App,
) -> Stateful<Div> {
    let scrim_top = spec.scrim_top;
    let weak = entity.downgrade();
    let weak_surface = weak.clone();
    let cancel = spec.on_cancel;
    let click = |action: ModalCallback<WindowShell>| {
        model_listener(entity, move |this, _, window, cx| action(this, window, cx))
    };
    let title = spec.title.clone();
    let close_btn = spec.footer.is_none().then(|| {
        let label = ActiveLocale::of(cx).pick("关闭", "Close");
        Button::icon((spec.id_prefix, 2usize), Icon::Close, t)
            .aria_label(label)
            .tooltip(tip_in(t, label, Some("Esc".into())))
            .on_click(click(cancel.clone()))
    });
    let inset = if spec.plain { px(20.) } else { px(14.) };
    let header = if spec.plain {
        div()
            .w_full()
            .flex_none()
            .px(inset)
            .pt(inset)
            .flex()
            .items_center()
            .gap(px(8.))
            .child(
                ellipsis_text(spec.title)
                    .flex_1()
                    .min_w(px(0.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_size(t.text_lg)
                    .text_color(t.text),
            )
            .when_some(spec.header_hint, |d, hint| {
                d.child(
                    ellipsis_text(hint)
                        .text_size(t.text_sm)
                        .text_color(t.text_dim),
                )
            })
            .children(close_btn)
    } else {
        panel_header(spec.title, spec.header_hint, close_btn, t, cx)
    };

    let error_banner = spec.error.filter(|msg| !msg.trim().is_empty()).map(|msg| {
        div()
            .w_full()
            .flex_none()
            .px(px(14.))
            .py(px(8.))
            .bg(t.window_bg)
            .border_t_1()
            .border_color(t.danger)
            .flex()
            .items_center()
            .gap(px(8.))
            .child(div().flex_none().size(px(6.)).bg(t.danger))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .text_size(t.text_sm)
                    .text_color(t.danger)
                    .child(msg),
            )
    });

    let status_banner = if error_banner.is_none() {
        spec.status
            .filter(|(msg, _)| !msg.trim().is_empty())
            .map(|(msg, color)| {
                div()
                    .w_full()
                    .flex_none()
                    .px(px(14.))
                    .py(px(6.))
                    .bg(t.window_bg)
                    .border_t_1()
                    .border_color(t.line)
                    .text_size(t.text_xs)
                    .text_color(color.unwrap_or(t.text_dim))
                    .child(msg)
            })
    } else {
        None
    };

    let footer = spec.footer.map(|f| {
        let submit_variant = if f.submit_danger {
            ButtonVariant::Danger
        } else {
            ButtonVariant::Primary
        };
        // An earlier press cannot confirm a different operation or a new dialog.
        let disabled = f.submit_disabled_reason.is_some();
        let submit_id =
            super::stable_element_id("modal-submit", (f.submit_key, f.submit_busy, disabled));
        let submit_btn_builder = Button::text(
            submit_id,
            f.submit_label.clone(),
            submit_variant,
            ButtonSize::Md,
            t,
        )
        .aria_label(f.submit_label.clone())
        .disabled(disabled)
        .when_some(f.submit_disabled_reason.or(f.submit_hint), |btn, hint| {
            btn.tooltip(tip_in(t, hint, None))
        })
        .busy_with_tip(f.submit_busy, f.submit_label);
        #[cfg(any(debug_assertions, feature = "devtools"))]
        let submit_btn_builder = submit_btn_builder.when_some(f.submit_probe, |btn, probe| {
            btn.relative()
                .child(footer_probe(probe, move |bounds| ModalSubmitState {
                    bounds,
                    enabled: !f.submit_busy && !disabled,
                }))
        });
        let submit_el = submit_btn_builder.on_click(click(f.on_submit));
        let cancel_btn_builder = Button::text(
            (spec.id_prefix, 4usize),
            f.cancel_label.clone(),
            ButtonVariant::Secondary,
            ButtonSize::Md,
            t,
        )
        .aria_label(f.cancel_label.clone())
        .tooltip(tip_in(
            t,
            f.cancel_hint.unwrap_or(f.cancel_label),
            Some("Esc".into()),
        ));
        #[cfg(any(debug_assertions, feature = "devtools"))]
        let cancel_btn_builder = cancel_btn_builder.when_some(f.cancel_probe, |btn, probe| {
            btn.relative()
                .child(footer_probe(probe, std::convert::identity))
        });
        let cancel_el = cancel_btn_builder.on_click(click(cancel.clone()));
        div()
            .w_full()
            .min_h(px(44.))
            .flex_none()
            .px(inset)
            .when(spec.plain, |d| d.pt(px(4.)).pb(inset))
            .when(!spec.plain, |d| {
                d.py(px(8.))
                    .bg(t.window_bg)
                    .border_t_1()
                    .border_color(t.line)
            })
            .flex()
            .flex_wrap()
            .items_center()
            .justify_end()
            .gap(px(8.))
            .children(f.secondary_buttons)
            .child(cancel_el)
            .child(submit_el)
    });

    let wrap = div()
        .id((spec.id_prefix, 3usize))
        .w_full()
        .flex_1()
        .min_h(px(0.))
        .flex();
    let body_wrap = if spec.raw_body {
        wrap.child(spec.body)
    } else {
        let scroll = spec.body_scroll_handle.as_ref();
        let wrap = wrap
            .overflow_y_scroll()
            .flex_col()
            .when_some(scroll, |d, handle| d.track_scroll(handle));
        let item = || div().w_full().flex_none().flex().flex_col();
        match spec.body_children {
            // Tracked forms reveal individual fields by index.
            Some(children) if scroll.is_some() => wrap
                .px(inset)
                .pt(px(14.))
                .gap(px(spec.body_gap))
                .children(children.into_iter().map(|child| item().child(child)))
                .child(div().w_full().h(px(14.)).flex_none()),
            Some(children) => wrap.child(
                item()
                    .px(inset)
                    .py(px(14.))
                    .gap(px(spec.body_gap))
                    .children(children),
            ),
            None => wrap.child(item().px(inset).py(px(14.)).child(spec.body)),
        }
    };

    div()
        .id(spec.session_id)
        .absolute()
        .top(scrim_top)
        .left_0()
        .right_0()
        .bottom_0()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .bg(t.scrim)
        .p(px(12.))
        .occlude()
        .on_mouse_down(MouseButton::Left, move |_, w, cx| {
            let _ = weak.update(cx, |this, cx| cancel(this, w, cx));
            cx.stop_propagation();
        })
        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
        .on_scroll(|_, _, cx| cx.stop_propagation())
        .child(
            div()
                .id((spec.id_prefix, 1usize))
                .role(gpui::Role::Dialog)
                .aria_label(title)
                .w(px(spec.width))
                .max_w(gpui::relative(1.))
                .when_some(spec.fixed_height, |d, h| d.h(px(h)))
                .when(spec.fixed_height.is_some(), |d| d.max_h(gpui::relative(1.)))
                .when(spec.fixed_height.is_none(), |d| {
                    d.flex_shrink_1().min_h(px(0.)).max_h(px(spec.max_height))
                })
                .flex()
                .flex_col()
                .rounded(t.radius_lg)
                .bg(t.panel)
                .border_1()
                .border_color(if spec.accent_border {
                    t.accent
                } else {
                    t.line_strong
                })
                .overflow_hidden()
                .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                    let _ = weak_surface.update(cx, |this, cx| {
                        this.blur_modal_form_focus(window, cx);
                    });
                    cx.stop_propagation();
                })
                .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                .child(header)
                .child(body_wrap)
                .children(error_banner)
                .children(status_banner)
                .children(footer),
        )
}

/// Full-window transparent click/scroll backdrop for anchored menus (`ContextMenu`,
/// `Popover`, `AppMenu`). Dismisses on left or right click outside the menu panel
/// and swallows scroll events so background surfaces stay stationary.
pub(in crate::ui) fn menu_backdrop(
    id: &'static str,
    model: &Entity<WindowShell>,
    on_dismiss: impl Fn(&mut WindowShell, &mut Window, &mut Context<WindowShell>) + 'static,
) -> Stateful<Div> {
    let dismiss = model_listener(model, move |this, _, window, cx| {
        on_dismiss(this, window, cx)
    });
    div()
        .id(id)
        .absolute()
        .inset_0()
        .on_any_mouse_down(move |event, window, cx| {
            if matches!(event.button, MouseButton::Left | MouseButton::Right) {
                dismiss(event, window, cx);
                cx.stop_propagation();
            }
        })
        .on_scroll(|_, _, cx| cx.stop_propagation())
}

/// Both the app and context menus consume clicks inside the scrollable panel.
/// Only their outer scrims dismiss a menu.
pub(in crate::ui) fn menu_panel(
    id: &'static str,
    width: f32,
    max_height: f32,
    scroll: &ScrollHandle,
    t: ThemeTokens,
) -> Stateful<Div> {
    div()
        .id(id)
        .occlude()
        .absolute()
        .w(px(width))
        .max_h(px(max_height))
        .overflow_y_scroll()
        .track_scroll(scroll)
        .p(px(4.))
        .flex()
        .flex_col()
        .rounded(t.radius_md)
        .bg(t.panel)
        .border_1()
        .border_color(t.line_strong)
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
}

pub(in crate::ui) fn menu_row(
    id: impl Into<ElementId>,
    glyph: Option<Icon>,
    label: impl Into<SharedString>,
    shortcut: Option<SharedString>,
    active_accent: bool,
    t: ThemeTokens,
    cx: &App,
) -> Stateful<Div> {
    let mono_font = ThemeFonts::of(cx).mono;
    div()
        .id(id)
        .h(t.row_h)
        .w_full()
        .flex_none()
        .px(px(10.))
        .flex()
        .items_center()
        .justify_between()
        .gap(px(12.))
        .rounded(t.radius_sm)
        .cursor_pointer()
        .text_size(t.text_md)
        .text_color(if active_accent { t.accent } else { t.text })
        .hover(|s| s.bg(t.hover))
        .active(|s| s.bg(t.selected))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .flex()
                .items_center()
                .gap(px(8.))
                .when_some(glyph, |d, g| {
                    d.child(icon(
                        g,
                        IconSize::Sm,
                        if active_accent { t.accent } else { t.text_dim },
                        t,
                    ))
                })
                .child(ellipsis_text(label)),
        )
        .when_some(shortcut.filter(|s| !s.is_empty()), |d, key| {
            d.child(
                div()
                    .flex_none()
                    .font_family(mono_font)
                    .text_size(t.text_xs)
                    .text_color(t.text_dim)
                    .whitespace_nowrap()
                    .child(key),
            )
        })
}

pub(in crate::ui) fn menu_divider(t: ThemeTokens) -> Div {
    div().w_full().flex_none().h(px(1.)).my(px(4.)).bg(t.line)
}
