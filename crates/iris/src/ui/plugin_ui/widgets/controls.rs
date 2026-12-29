//! Renderers for the interactive and list-like plugin widgets. Each one takes
//! the shared [`WidgetCx`] so `render_plugin_widget` stays a plain dispatcher.

use crate::ui::strings::feedback;
use std::cell::Cell;
use std::rc::Rc;

use gpui::{
    AnyElement, Bounds, ClipboardItem, Context, InteractiveElement, IntoElement, MouseButton,
    MouseDownEvent, ObjectFit, ParentElement, Pixels, Point, StatefulInteractiveElement, Styled,
    StyledImage, Window, canvas, div, prelude::FluentBuilder, px, relative,
};

use super::super::super::WindowShell;
use super::super::super::kit::form::{StepAvailability, chip_button, stepper_box, toggle};
use super::super::super::kit::text_buffer::format_slider_value;
use super::super::super::kit::text_field::{AreaOptions, render_text_area};
use super::super::super::kit::text_field::{FormEnterCallback, TextFieldSpec, render_text_field};
use super::super::super::kit::{Button, ButtonSize, ButtonVariant};
use super::super::super::kit::{hbetween, hstack, tip, vstack};
use super::super::super::views::model_listener;
use super::super::content::Editor;
use super::super::overlay::resolve_overlay_color;
use super::super::{OpenIn, link_host, web_link};
use super::{
    PillButtonStyle, PluginButtonPlacement, ValCallback, WidgetCx, WidgetRenderCtx, WidgetSurface,
    dispatch_widget_value, finite_value, icon_pill_button, row_box, sanitize_range, step_clamped,
    text_label, trunc_txt, widget_element_id,
};
use iris_api::SelectOption;
use iris_api::{
    Widget,
    content::{ContentOutcome, SubmitKeys},
};
use unicode_segmentation::UnicodeSegmentation;

use crate::assets::Icon;
use crate::theme::{SPACE_LG, SPACE_SM, SPACE_XS, ThemeFonts};

const SLIDER_TRACK_PAD_X: f32 = 5.;
const SLIDER_BAR_TOP: f32 = 6.;
const LIST_THUMB_W: f32 = 40.;
const LIST_THUMB_H: f32 = 26.;
const LIST_ROW_PAD_Y: f32 = 6.;

/// Active plugin slider drag state owned by `PluginUiState` and driven by `#root`
/// pointer capture (eliminating paint-time `window.on_mouse_event` listener leaks
/// and per-frame `last_emitted` resets).
pub(in crate::ui) struct ActiveSliderDrag {
    scope: String,
    pub(in crate::ui) target: Rc<super::WidgetTarget>,
    dispatch: ValCallback<f64>,
    track_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    min: f64,
    max: f64,
    step: f64,
    last_emitted: f64,
}

impl ActiveSliderDrag {
    fn next_emitted_value(&mut self, x_px: f32) -> Option<f64> {
        let bounds = self.track_bounds.get()?;
        let snapped = slider_value_at_x(
            x_px,
            f32::from(bounds.origin.x),
            f32::from(bounds.size.width),
            self.min,
            self.max,
            self.step,
        )?;
        if (snapped - self.last_emitted).abs() > 1e-9 {
            self.last_emitted = snapped;
            Some(snapped)
        } else {
            None
        }
    }
}

fn slider_value_at_x(
    x_px: f32,
    origin_x_px: f32,
    width_px: f32,
    lo: f64,
    hi: f64,
    st: f64,
) -> Option<f64> {
    if !width_px.is_finite() || width_px <= 0.0 || !x_px.is_finite() || !origin_x_px.is_finite() {
        return None;
    }
    let r = ((x_px - origin_x_px) / width_px).clamp(0.0, 1.0) as f64;
    let raw = lo + r * (hi - lo);
    let steps = ((raw - lo) / st).round();
    Some(step_clamped(lo, steps * st, lo, hi))
}

impl WindowShell {
    fn end_plugin_slider_drag(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.plugin_ui.active_slider_drag = None;
        self.reconcile_dock_hover(window, cx);
        self.wake_cursor(cx);
        self.notify_ui(cx);
    }

    /// Drives an active plugin slider drag from `#root`'s window-level pointer move handler.
    pub(in crate::ui) fn handle_plugin_slider_drag_move(
        &mut self,
        position: Point<Pixels>,
        pressed_left: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(drag) = self.plugin_ui.active_slider_drag.as_mut() else {
            return false;
        };
        if !pressed_left {
            self.end_plugin_slider_drag(window, cx);
        } else if let Some(next) = drag.next_emitted_value(f32::from(position.x)) {
            // Dispatch can close the overlay and clear this drag.
            let dispatch = drag.dispatch.clone();
            dispatch(self, next, window, cx);
        }
        true
    }

    /// Finishes an active plugin slider drag from `#root`'s window-level pointer up handler.
    pub(in crate::ui) fn finish_plugin_slider_drag(
        &mut self,
        position: Option<Point<Pixels>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(mut drag) = self.plugin_ui.active_slider_drag.take() else {
            return false;
        };
        if let Some(next) = position.and_then(|p| drag.next_emitted_value(f32::from(p.x))) {
            (drag.dispatch)(self, next, window, cx);
        }
        self.end_plugin_slider_drag(window, cx);
        true
    }

    /// Unconditionally clears any active plugin slider drag (blur, collapse, unmount, workbench switch).
    pub(in crate::ui) fn clear_plugin_slider_drag(&mut self) {
        self.plugin_ui.active_slider_drag = None;
    }
}

fn declares_link(widgets: &[Widget], expected: &str) -> bool {
    widgets.iter().any(|widget| match widget {
        Widget::Link { url, .. } => url == expected,
        Widget::Column { children, .. }
        | Widget::Row { children, .. }
        | Widget::Card { children, .. } => declares_link(children, expected),
        _ => false,
    })
}

impl super::WidgetTarget {
    fn link_current(&self, shell: &WindowShell, raw: &str) -> bool {
        if !self.is_current(shell) {
            return false;
        }
        match self.owner {
            super::WidgetOwner::Modal(_) => {
                shell
                    .plugins()
                    .window()
                    .active_modal()
                    .is_some_and(|(pid, modal)| {
                        pid == self.plugin
                            && declares_link(
                                &shell.text_inputs.filter_visible_modal_widgets(pid, modal),
                                raw,
                            )
                    })
            }
            super::WidgetOwner::Sidebar(_) => {
                shell.visible_sidebar_panels().any(|(pid, panel, _)| {
                    pid == self.plugin
                        && panel.sections.iter().enumerate().any(|(i, section)| {
                            !matches!(
                                shell.plugin_section_toggle(pid, i, section),
                                Some((_, true))
                            ) && declares_link(&section.widgets, raw)
                        })
                })
            }
            super::WidgetOwner::Dock(mount, revision) => {
                shell.plugins().window().panel_mounts().iter().any(|m| {
                    m.mount_id == mount
                        && m.revision == revision
                        && m.plugin() == self.plugin
                        && declares_link(&m.widgets, raw)
                })
            }
            // Collection rows expose rich-text links via content::Origin.
            super::WidgetOwner::Row => false,
        }
    }
}

impl WidgetCx<'_> {
    pub(super) fn slider(&self, widget: Widget) -> AnyElement {
        let t = self.t;
        let Widget::Slider {
            id,
            label,
            value,
            min,
            max,
            step,
            unit,
            action_id,
        } = widget
        else {
            return div().into_any_element();
        };
        let (lo, hi, st, fallback) = sanitize_range(value, min, max, step);
        let mk = self.modal_key(&id);
        let cur_val = self
            .form_text(mk.as_deref())
            .and_then(|s| s.trim().parse::<f64>().ok())
            .map_or(fallback, |v| finite_value(v, lo, hi, fallback));
        let ratio = ((cur_val - lo) / (hi - lo)).clamp(0.0, 1.0) as f32;
        let val_str = format_slider_value(cur_val, st);
        let readout = unit
            .filter(|u| !u.is_empty())
            .map_or(val_str.clone(), |u| format!("{val_str}{u}"));

        let pid_for_drag = Rc::new(self.target.clone());
        let pid_owned = pid_for_drag.clone();
        let mk_for_step = mk.clone();
        let dispatch_val: ValCallback<f64> = Rc::new(move |this, next_val, w, cx| {
            let clamped = finite_value(next_val, lo, hi, cur_val);
            let next_s = format_slider_value(clamped, st);
            let target = (
                pid_owned.as_ref(),
                &id[..],
                Some(&action_id[..]),
                mk.as_deref(),
            );
            dispatch_widget_value(this, target, next_s, w, cx);
        });
        let step_dispatch = dispatch_val.clone();
        let step_cb: ValCallback<f64> = Rc::new(move |this, delta, w, cx| {
            let base = mk_for_step
                .as_deref()
                .and_then(|k| this.text_inputs.form_fields.get(k))
                .and_then(|s| s.text().trim().parse::<f64>().ok())
                .map_or(cur_val, |v| finite_value(v, lo, hi, cur_val));
            let next = step_clamped(base, delta, lo, hi);
            if next != base {
                step_dispatch(this, next, w, cx);
            }
        });
        let dec_cb = step_cb.clone();
        let controls = stepper_box(
            widget_element_id("pl-sldr-dec", &self.scope, None),
            widget_element_id("pl-sldr-inc", &self.scope, None),
            readout,
            StepAvailability::between(cur_val, lo, hi),
            self.rest_bg,
            t,
            self.cx,
            model_listener(self.model, move |this, _, w, cx| dec_cb(this, -st, w, cx)),
            model_listener(self.model, move |this, _, w, cx| step_cb(this, st, w, cx)),
        );
        let active_drag_bounds = self
            .model
            .read(self.cx)
            .plugin_ui
            .active_slider_drag
            .as_ref()
            .filter(|drag| drag.scope == self.scope)
            .map(|drag| drag.track_bounds.clone());
        let is_dragging = active_drag_bounds.is_some();
        let track_bounds: Rc<Cell<Option<Bounds<Pixels>>>> =
            active_drag_bounds.unwrap_or_else(|| Rc::new(Cell::new(None)));
        let probe_bounds = track_bounds.clone();
        let track_dispatch = dispatch_val;
        let scope_down = self.scope.clone();
        let thumb_w = if is_dragging { 5. } else { 3. };
        let track = div()
            .id(widget_element_id("pl-sldr-trk", &self.scope, None))
            .w_full()
            .px(px(SLIDER_TRACK_PAD_X))
            .h(px(SPACE_LG))
            .flex()
            .items_center()
            .cursor_pointer()
            .on_mouse_down(
                MouseButton::Left,
                model_listener(self.model, move |this, ev: &MouseDownEvent, w, cx| {
                    if !pid_for_drag.is_current(this) {
                        return;
                    }
                    let initial_snapped = track_bounds.get().and_then(|b| {
                        slider_value_at_x(
                            f32::from(ev.position.x),
                            f32::from(b.origin.x),
                            f32::from(b.size.width),
                            lo,
                            hi,
                            st,
                        )
                    });
                    this.plugin_ui.active_slider_drag = Some(ActiveSliderDrag {
                        scope: scope_down.clone(),
                        target: pid_for_drag.clone(),
                        dispatch: track_dispatch.clone(),
                        track_bounds: track_bounds.clone(),
                        min: lo,
                        max: hi,
                        step: st,
                        last_emitted: initial_snapped.unwrap_or(cur_val),
                    });
                    if let Some(snapped) = initial_snapped {
                        track_dispatch(this, snapped, w, cx);
                    }
                    this.notify_ui(cx);
                    cx.stop_propagation();
                }),
            )
            .child(
                div()
                    .relative()
                    .w_full()
                    .h(px(SPACE_LG))
                    .child(
                        canvas(move |b, _, _| probe_bounds.set(Some(b)), |_, _, _, _| {})
                            .absolute()
                            .size_full(),
                    )
                    .child(
                        div()
                            .absolute()
                            .top(px(SLIDER_BAR_TOP))
                            .left_0()
                            .right_0()
                            .h(px(SPACE_XS))
                            .bg(t.line_strong),
                    )
                    .child(
                        div()
                            .absolute()
                            .top(px(SLIDER_BAR_TOP))
                            .left_0()
                            .h(px(SPACE_XS))
                            .w(relative(ratio))
                            .bg(t.text_muted),
                    )
                    .child(
                        div()
                            .absolute()
                            .top_0()
                            .left(relative(ratio))
                            .ml(px(-thumb_w / 2.))
                            .w(px(thumb_w))
                            .h_full()
                            .bg(if is_dragging { t.accent } else { t.text }),
                    ),
            );
        let lbl_col = if self.modal_id.is_some() {
            t.text_muted
        } else {
            t.text_dim
        };
        let lbl = trunc_txt(label, t.text_sm, lbl_col).flex_1();
        vstack(4.)
            .w_full()
            .child(hbetween(8.).w_full().child(lbl).child(controls))
            .child(track)
            .into_any_element()
    }

    pub(super) fn text_area(&self, area: Widget, rctx: &WidgetRenderCtx<'_>) -> AnyElement {
        let Widget::TextArea {
            id,
            draft_key,
            initial,
            placeholder,
            min_rows,
            max_rows,
            max_chars,
            submit_keys,
            submit_action,
            attachments,
        } = area
        else {
            return div().into_any_element();
        };
        let shell = self.model.read(self.cx);
        let editor = Rc::new(Editor::new(rctx, id, draft_key, submit_action));
        let key = &editor.field;
        let owner = editor.owner();
        let state = shell
            .text_inputs
            .form_fields
            .get(key)
            .filter(|_| shell.text_inputs.owns_text_area(self.pid, owner));
        let text = state.map_or(initial.as_str(), |s| s.text());
        let count = text.graphemes(true).count();
        let limit = max_chars as usize;
        let draft = state.and_then(|s| s.draft.as_ref());
        let overflow = draft.is_some_and(|d| d.oversized);
        let busy = editor.busy(shell);
        let composing = state.is_some_and(|s| s.marked_range.is_some());
        let unavailable = owner.is_empty() || composing || count > limit || overflow;
        let submit: FormEnterCallback = {
            let editor = editor.clone();
            let initial = initial.clone();
            Rc::new(move |shell, _, cx| editor.submit(shell, &initial, limit, cx))
        };
        let t = self.t;
        let loc = self.loc;
        let shortcut = match submit_keys {
            SubmitKeys::Enter => "Enter",
            SubmitKeys::CommandEnter if crate::platform::IS_MACOS => "⌘↵",
            SubmitKeys::CommandEnter => "Ctrl+Enter",
        };
        let spec = TextFieldSpec::form(
            key.clone(),
            Some(initial),
            placeholder,
            false,
            Some(submit.clone()),
        );
        let field = render_text_area(
            self.model,
            spec,
            AreaOptions {
                owner: Some((self.pid.to_owned(), owner.to_owned())),
                min_rows,
                max_rows,
                submit_keys,
            },
            rctx.surface.window(),
            self.cx,
        );
        let receipt = editor.result(shell, draft.map(|d| d.revision));
        let message = receipt.map(|r| {
            let fallback = match r.outcome {
                ContentOutcome::Rejected => loc.pick(
                    "没提交成功，内容还在",
                    "Couldn’t submit. Your draft is here.",
                ),
                ContentOutcome::Unknown => loc.pick(
                    "不确定是否成功，先核对再试",
                    "Unknown result. Check before retrying.",
                ),
                ContentOutcome::Confirmed => loc.pick("已提交", "Submitted"),
            };
            text_label(
                r.message.clone().unwrap_or_else(|| fallback.to_owned()),
                t.text_xs,
                if r.outcome == ContentOutcome::Confirmed {
                    t.text_muted
                } else {
                    t.danger
                },
            )
        });
        let submit_label = if busy {
            loc.pick("提交中", "Submitting")
        } else if receipt.is_some_and(|r| r.outcome != ContentOutcome::Confirmed) {
            loc.pick("再次提交", "Resubmit")
        } else {
            loc.pick("提交", "Submit")
        };
        let painted = draft.map(|d| d.revision);
        let clicked = editor.clone();
        let button = Button::text(
            super::stable_element_id("area-submit", (&self.scope, owner, painted, busy)),
            submit_label,
            ButtonVariant::Primary,
            ButtonSize::Sm,
            t,
        )
        .disabled(unavailable)
        .busy(busy)
        .tooltip(tip(loc.pick("提交", "Submit"), Some(shortcut.into())))
        .on_click(model_listener(self.model, move |shell, _, window, cx| {
            if clicked.revision_matches(shell, painted) {
                submit(shell, window, cx)
            }
        }));
        let counter = if overflow {
            loc.pick("输入过长，未插入", "Input too large to insert")
                .to_string()
        } else {
            format!("{count}/{limit}")
        };
        let mut actions = hstack(4.).flex_wrap().min_w_0();
        if let Some(draft) = draft.filter(|_| !text.is_empty()) {
            let revision = draft.revision;
            let copy = editor.clone();
            actions = actions.child(crate::ui::kit::copy::CopyButton::new(
                widget_element_id("area-copy", &self.scope, Some(&revision.to_string())),
                loc.pick("复制草稿", "Copy draft"),
                loc,
                t,
                self.model,
                move |shell, cx| copy.copy_draft(shell, revision, cx),
            ));
            let editor = editor.clone();
            actions = actions.child(
                Button::text(
                    widget_element_id("area-clear", &self.scope, Some(&revision.to_string())),
                    loc.pick("清空", "Clear"),
                    ButtonVariant::Secondary,
                    ButtonSize::Sm,
                    t,
                )
                .disabled(busy || composing)
                .tooltip(tip(
                    loc.pick("清空后可撤销", "Undo to restore"),
                    Some(
                        if crate::platform::IS_MACOS {
                            "⌘Z"
                        } else {
                            "Ctrl+Z"
                        }
                        .into(),
                    ),
                ))
                .on_click(model_listener(self.model, move |shell, _, window, cx| {
                    editor.clear(shell, revision, window, cx)
                })),
            );
        }
        vstack(5.)
            .w_full()
            .min_w_0()
            .flex_none()
            .child(field)
            .children(message)
            .child(
                hstack(5.)
                    .w_full()
                    .flex_wrap()
                    .children(editor.attachment_button(rctx, attachments.is_some(), busy))
                    .child(text_label(
                        counter,
                        t.text_xs,
                        if count > limit || overflow {
                            t.danger
                        } else {
                            t.text_dim
                        },
                    ))
                    .child(div().flex_1())
                    .child(actions.child(button)),
            )
            .into_any_element()
    }

    pub(super) fn input(&self, widget: Widget, surface: &WidgetSurface<'_>) -> AnyElement {
        let Widget::Input {
            id,
            label,
            value,
            placeholder,
            secret,
            action_id,
            ..
        } = widget
        else {
            return div().into_any_element();
        };
        let t = self.t;
        let window = Some(surface.window());
        let (key, submit, button) = if let WidgetSurface::Modal {
            modal_id,
            on_submit,
            ..
        } = surface
        {
            (
                format!("modal:{}:{modal_id}:{id}", self.pid),
                on_submit.clone(),
                None,
            )
        } else {
            let target = self.target.clone();
            let key = target.panel().map_or_else(
                || format!("sb:{}:{id}", target.plugin),
                |(mount, _)| format!("dock:{}:{id}", mount.0),
            );
            let seed = value.clone();
            let action = action_id.filter(|a| !a.is_empty()).unwrap_or(id);
            let field = key.clone();
            let submit: FormEnterCallback = Rc::new(move |this, w, cx| {
                let had_modal = this.plugins().window().active_modal().is_some();
                let val = this
                    .text_inputs
                    .form_fields
                    .get(&field)
                    .map_or_else(|| seed.clone(), |s| s.text().to_string());
                if !target.dispatch(this, &action, Some(val), w, cx) {
                    return;
                }
                if had_modal || this.plugins().window().active_modal().is_none() {
                    this.clear_form_key_here(w, cx);
                    this.focus.focus(w, cx);
                }
                this.notify_ui(cx);
            });
            let on_click = submit.clone();
            let button = chip_button(
                widget_element_id("pl-inp-sub", &self.scope, None),
                self.loc.pick("提交", "Submit"),
                false,
                t,
            )
            .h(px(f32::from(t.control_h_md).max(30.)))
            .on_click(model_listener(self.model, move |this, _, w, cx| {
                on_click(this, w, cx)
            }));
            (key, submit, Some(button))
        };
        let spec = TextFieldSpec::form(key, Some(value), placeholder, secret, Some(submit));
        let field = render_text_field(self.model, spec, window, self.cx);
        let (gap, size, color) = if self.modal_id.is_some() {
            (5., t.text_sm, t.text_muted)
        } else {
            (4., t.text_xs, t.text_dim)
        };
        let group = vstack(gap)
            .w_full()
            .when_some(label.filter(|l| !l.is_empty()), |d, l| {
                d.child(text_label(l, size, color))
            });
        match button {
            Some(button) => group.child(
                hstack(4.)
                    .w_full()
                    .child(div().flex_1().min_w_0().child(field))
                    .child(button),
            ),
            None => group.child(field),
        }
        .into_any_element()
    }

    pub(super) fn toggle(
        &self,
        id: String,
        label: String,
        checked: bool,
        action_id: Option<String>,
    ) -> AnyElement {
        let t = self.t;
        let is_modal = self.modal_id.is_some();
        let mk = self.modal_key(&id);
        let cur = self
            .form_text(mk.as_deref())
            .map_or(checked, |s| s == "true");
        let label = trunc_txt(label, if is_modal { t.text_md } else { t.text_sm }, t.text).flex_1();
        let pid_owned = self.target.clone();
        let row_id = widget_element_id("pl-tgl", &self.scope, Some(&id));
        let label_id = widget_element_id("toggle-label", &self.scope, Some(&id));
        let change: ValCallback<bool> = Rc::new(move |this, next, w, cx| {
            let target = (&pid_owned, &id[..], action_id.as_deref(), mk.as_deref());
            dispatch_widget_value(this, target, next.to_string(), w, cx);
        });
        let toggle_change = change.clone();
        hbetween(8.)
            .w_full()
            .min_h(self.control_h())
            .child(
                label
                    .id(label_id)
                    .cursor_pointer()
                    .on_click(model_listener(self.model, move |s, _, w, cx| {
                        change(s, !cur, w, cx)
                    })),
            )
            .child(toggle(
                row_id,
                cur,
                t,
                None,
                model_listener(self.model, move |s, &next, w, cx| {
                    toggle_change(s, next, w, cx)
                }),
            ))
            .into_any_element()
    }

    pub(super) fn select(
        &self,
        id: String,
        label: Option<String>,
        selected: String,
        options: Vec<SelectOption>,
        action_id: Option<String>,
    ) -> AnyElement {
        let t = self.t;
        let mk = self.modal_key(&id);
        let cur_sel = self.form_text(mk.as_deref()).unwrap_or(selected);
        let pid_owned = self.target.clone();
        let on_sel: ValCallback<String> = Rc::new(move |this, val, w, cx| {
            let target = (&pid_owned, &id[..], action_id.as_deref(), mk.as_deref());
            dispatch_widget_value(this, target, val, w, cx);
        });
        let chip_h = self.control_h();
        let chips = options.into_iter().map(|opt| {
            let (cb, val) = (on_sel.clone(), opt.value);
            // The host enforces distinct option values, even across reordering.
            let sid = widget_element_id("pl-sel", &self.scope, Some(&val));
            let active = val == cur_sel;
            Button::ghost(sid, t)
                .child(opt.label)
                .selected(active)
                .px(px(9.))
                .text_size(t.text_sm)
                .h(chip_h)
                .on_click(model_listener(self.model, move |this, _, w, cx| {
                    if !active {
                        cb(this, val.clone(), w, cx);
                    }
                }))
        });
        hbetween(5.)
            .w_full()
            .flex_wrap()
            .when_some(label.filter(|l| !l.is_empty()), |v, label| {
                v.child(text_label(label, t.text_sm, t.text))
            })
            .child(
                hstack(0.)
                    .max_w_full()
                    .flex_wrap()
                    .bg(t.window_bg)
                    .border_1()
                    .border_color(t.line_strong)
                    .children(chips),
            )
            .into_any_element()
    }

    pub(super) fn list_item(&self, widget: Widget, rctx: &mut WidgetRenderCtx<'_>) -> AnyElement {
        let t = self.t;
        let Widget::ListItem {
            id,
            title,
            subtitle,
            badge,
            badge_color,
            active,
            action_id,
            thumbnail,
            secondary_action,
        } = widget
        else {
            return div().into_any_element();
        };
        let thumb_el = thumbnail.as_ref().map(|resource| {
            let thumbnail = super::resolve_widget_thumbnail(rctx, Some(resource));
            let frame = div()
                .w(px(LIST_THUMB_W))
                .h(px(LIST_THUMB_H))
                .flex_none()
                .rounded(t.radius_sm)
                .overflow_hidden()
                .bg(t.window_bg)
                .border_1()
                .border_color(if active { t.accent } else { t.line });
            match thumbnail {
                Some(image) => {
                    frame.child(gpui::img(image).size_full().object_fit(ObjectFit::Cover))
                }
                None => frame,
            }
        });
        let t_col = if active { t.text } else { t.text_muted };
        let text_col = vstack(1.)
            .flex_1()
            .min_w_0()
            .child(
                hstack(0.)
                    .w_full()
                    .child(trunc_txt(title, t.text_sm, t_col).flex_1()),
            )
            .when_some(subtitle.filter(|s| !s.is_empty()), |d, sub| {
                d.child(
                    hstack(0.)
                        .w_full()
                        .child(trunc_txt(sub, t.text_xs, t.text_faint).flex_1()),
                )
            });
        let badge_el = badge.filter(|b| !b.is_empty()).map(|b| {
            let color = badge_color
                .as_ref()
                .map(|c| resolve_overlay_color(c, 1., t))
                .unwrap_or(if active { t.accent } else { t.text_dim });
            text_label(b, t.text_xs, color)
                .flex_none()
                .font_family(ThemeFonts::of(self.cx).mono)
        });
        let secondary_el = secondary_action.map(|sec| {
            self.render_plugin_button_item(
                sec,
                PluginButtonPlacement::RowSecondary {
                    item_id: id.clone(),
                },
            )
        });
        let pid_owned = self.target.clone();
        let rid = widget_element_id("pl-li", &self.scope, Some(&id));
        row_box(rid, active, t)
            .px(px(SPACE_SM))
            .py(px(LIST_ROW_PAD_Y))
            .on_click(model_listener(self.model, move |this, _, w, cx| {
                pid_owned.button(this, &action_id, w, cx);
            }))
            .children(thumb_el)
            .child(text_col)
            .children(badge_el)
            .children(secondary_el)
            .into_any_element()
    }

    pub(super) fn link(
        &self,
        label: String,
        url: String,
        button_text: Option<String>,
    ) -> AnyElement {
        let loc = self.loc;
        let t = self.t;
        let mono = ThemeFonts::of(self.cx).mono;
        let copy_url = url.clone();
        let target = web_link(&url);
        let display = target.as_ref().map_or_else(
            || url.clone(),
            |target| target[url::Position::BeforeHost..].to_owned(),
        );
        let open_lbl = button_text
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(loc.pick("用浏览器打开", "Open in browser"))
            .to_owned();
        let open = |target: url::Url, destination: OpenIn| {
            let source = self.target.clone();
            let raw = url.clone();
            model_listener(self.model, move |this, _: &gpui::ClickEvent, _, cx| {
                let guard = source.clone();
                let expected = raw.clone();
                this.confirm_plugin_link(
                    &source.plugin,
                    target.clone(),
                    destination,
                    move |shell| guard.link_current(shell, &expected),
                    cx,
                );
            })
        };
        let link_pill = |kind: &'static str,
                         text: gpui::SharedString,
                         icon_path: Option<gpui::SharedString>| {
            icon_pill_button(
                widget_element_id(kind, &self.scope, None),
                text,
                PillButtonStyle {
                    icon_path,
                    accent: false,
                    color: None,
                    disabled: false,
                    tooltip: None,
                },
                t.control_h_md,
                t.panel,
                t,
                loc,
            )
        };
        let open_btn = target.clone().map(|target| {
            let hint = format!(
                "{} {}",
                loc.pick("用浏览器打开", "Open in browser"),
                link_host(&target)
            );
            link_pill(
                "pl-lnk-open",
                open_lbl.into(),
                Some(crate::assets::icon_path(Icon::Link)),
            )
            .tooltip(tip(hint, None))
            .on_click(open(target, OpenIn::Browser))
        });
        let actions = hstack(6.).w_full().flex_wrap();
        let actions = if let Some(open_web_window) = crate::platform::WEB_WINDOW
            && let Some(target) = target
            && target.scheme() == "https"
            && target.domain().is_some()
            && target.port().is_none()
        {
            actions.child(
                link_pill(
                    "pl-lnk-embedded",
                    loc.pick("在 Iris 内打开", "Open in Iris").into(),
                    None,
                )
                .on_click(open(target, OpenIn::Iris(open_web_window))),
            )
        } else {
            actions
        };
        let source = self.target.clone();
        let copy_btn = Button::compact_icon(
            widget_element_id("pl-lnk-copy", &self.scope, None),
            Icon::Link,
            t,
        )
        .tooltip(tip(loc.pick("复制链接", "Copy link"), None))
        .on_click(model_listener(self.model, move |this, _, _, cx| {
            if !source.link_current(this, &copy_url) {
                return;
            }
            let loc = this.ui_locale();
            cx.write_to_clipboard(ClipboardItem::new_string(copy_url.clone()));
            this.show_toast(feedback::link_copied(loc), cx);
        }));
        vstack(6.)
            .w_full()
            .when(!label.is_empty(), |d| {
                d.child(text_label(label, t.text_sm, t.text_muted))
            })
            .child(
                hstack(0.).w_full().child(
                    trunc_txt(display, t.text_xs, t.text_dim)
                        .flex_1()
                        .font_family(mono),
                ),
            )
            .child(actions.children(open_btn).child(copy_btn))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::rc::Rc;

    use gpui::{Bounds, point, px, size};

    use super::{ActiveSliderDrag, slider_value_at_x};

    #[test]
    fn republished_link_must_still_target_the_exact_url() {
        let links = [iris_api::Widget::Link {
            label: "https://elsewhere.example".into(),
            url: "https://example.org/a?q=1".into(),
            button_text: None,
        }];
        assert!(super::declares_link(&links, "https://example.org/a?q=1"));
        assert!(!super::declares_link(&links, "https://example.org/a?q=2"));
        assert!(!super::declares_link(&links, "https://elsewhere.example"));
    }

    #[test]
    fn slider_value_at_x_snaps_clamps_and_rejects_degenerate_bounds() {
        assert_eq!(slider_value_at_x(50.0, 0.0, 0.0, 0.0, 100.0, 1.0), None);
        assert_eq!(slider_value_at_x(50.0, 0.0, -10.0, 0.0, 100.0, 1.0), None);
        assert_eq!(
            slider_value_at_x(f32::NAN, 0.0, 100.0, 0.0, 100.0, 1.0),
            None
        );
        assert_eq!(
            slider_value_at_x(-25.0, 10.0, 100.0, 0.0, 10.0, 0.5),
            Some(0.0)
        );
        assert_eq!(
            slider_value_at_x(250.0, 10.0, 100.0, 0.0, 10.0, 0.5),
            Some(10.0)
        );
        assert_eq!(
            slider_value_at_x(60.0, 10.0, 100.0, 0.0, 10.0, 0.5),
            Some(5.0)
        );
        assert_eq!(
            slider_value_at_x(34.0, 10.0, 100.0, 0.0, 10.0, 0.5),
            Some(2.5)
        );
    }

    #[test]
    fn active_slider_drag_deduplicates_repeated_moves_on_same_step() {
        let mut drag = ActiveSliderDrag {
            scope: super::super::sidebar_widget_scope(1, 0, 1),
            target: Rc::new(super::super::WidgetTarget {
                plugin: "iris.guides".into(),
                owner: super::super::WidgetOwner::Sidebar(1),
            }),
            dispatch: Rc::new(|_, _, _, _| unreachable!()),
            track_bounds: Rc::new(Cell::new(Some(Bounds::new(
                point(px(10.0), px(20.0)),
                size(px(100.0), px(16.0)),
            )))),
            min: 0.0,
            max: 10.0,
            step: 1.0,
            last_emitted: 5.0,
        };
        // Pointer jitter inside the same snapped step (5.0) emits nothing.
        assert_eq!(drag.next_emitted_value(59.0), None);
        assert_eq!(drag.next_emitted_value(61.0), None);
        // Moving to a new step (7.0) emits once, then suppresses repeats at 7.0.
        assert_eq!(drag.next_emitted_value(80.0), Some(7.0));
        assert_eq!(drag.next_emitted_value(81.0), None);
    }
}
