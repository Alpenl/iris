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
use super::super::super::kit::form::{StepAvailability, checkbox_row, chip_button, stepper_box};
use super::super::super::kit::text_buffer::format_slider_value;
use super::super::super::kit::text_field::{AreaOptions, render_text_area};
use super::super::super::kit::text_field::{FormEnterCallback, TextFieldSpec, render_text_field};
use super::super::super::kit::{Button, ButtonSize, ButtonVariant};
use super::super::super::kit::{badge_pill, hbetween, hstack, surface_card, tip, vstack};
use super::super::super::views::model_listener;
use super::super::content::Editor;
use super::super::overlay::resolve_overlay_color;
use super::{
    PillButtonStyle, PluginButtonPlacement, ValCallback, WidgetCx, WidgetRenderCtx, WidgetSurface,
    dispatch_widget_value, finite_value, icon_pill_button, row_box, sanitize_range, step_clamped,
    text_label, trunc_txt, widget_element_id,
};
use iris_api::SelectOption;
use iris_api::{Widget, content::SubmitKeys};
use iris_core::locale::UiLocale;
use unicode_segmentation::UnicodeSegmentation;

use crate::assets::Icon;
use crate::theme::{SPACE_LG, SPACE_SM, SPACE_XS, ThemeFonts};

const SLIDER_TRACK_PAD_X: f32 = 5.;
const SLIDER_BAR_TOP: f32 = 6.;
const SLIDER_PILL_RADIUS: f32 = 99.;
const TOGGLE_MODAL_PAD_X: f32 = 10.;
const LIST_THUMB_W: f32 = 40.;
const LIST_THUMB_H: f32 = 26.;
const LIST_BADGE_PAD_X: f32 = 5.;
const LIST_BADGE_PAD_Y: f32 = 1.;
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
        let (thumb_sz, thumb_top, thumb_ml) = if is_dragging {
            (12., 2., -6.)
        } else {
            (10., 3., -5.)
        };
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
                            .rounded(px(SLIDER_PILL_RADIUS))
                            .bg(t.line),
                    )
                    .child(
                        div()
                            .absolute()
                            .top(px(SLIDER_BAR_TOP))
                            .left_0()
                            .h(px(SPACE_XS))
                            .w(relative(ratio))
                            .rounded(px(SLIDER_PILL_RADIUS))
                            .bg(t.accent),
                    )
                    .child(
                        div()
                            .absolute()
                            .top(px(thumb_top))
                            .left(relative(ratio))
                            .ml(px(thumb_ml))
                            .w(px(thumb_sz))
                            .h(px(thumb_sz))
                            .rounded(px(SLIDER_PILL_RADIUS))
                            .bg(t.accent)
                            .border_1()
                            .border_color(t.window_bg),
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
        let button = Button::text(
            widget_element_id("area-submit", &self.scope, Some(owner)),
            loc.pick("提交", "Submit"),
            ButtonVariant::Primary,
            ButtonSize::Sm,
            t,
        )
        .disabled(unavailable)
        .busy(busy)
        .tooltip(tip(loc.pick("提交", "Submit"), Some(shortcut.into())))
        .on_click(model_listener(self.model, move |shell, _, window, cx| {
            submit(shell, window, cx)
        }));
        let counter = if overflow {
            loc.pick("输入过长，未插入", "Input too large to insert")
                .to_string()
        } else {
            format!("{count}/{limit}")
        };
        let mut actions = hstack(4.).flex_wrap().min_w_0();
        if shell.text_inputs.active_form_key() == Some(key) && state.is_some() {
            for insertion in [Some("👍"), Some("❤️"), Some("😂"), None] {
                // GPUI 0.3 implements show_character_palette only on macOS.
                if insertion.is_none() && !crate::platform::IS_MACOS {
                    continue;
                }
                let editor = editor.clone();
                let symbol = insertion.unwrap_or("…");
                let label = if insertion.is_none() {
                    loc.pick("更多表情", "More emoji")
                } else {
                    loc.pick("插入表情", "Insert emoji")
                };
                actions = actions.child(
                    Button::text(
                        widget_element_id(
                            "area-emoji",
                            &self.scope,
                            Some(&format!("{owner}:{symbol}")),
                        ),
                        symbol,
                        ButtonVariant::Chip,
                        ButtonSize::Xs,
                        t,
                    )
                    .disabled(composing)
                    .tooltip(tip(label, None))
                    .on_click(model_listener(
                        self.model,
                        move |shell, _, window, cx| {
                            if !editor.owns_visible_field(shell)
                                || shell.text_inputs.active_form_key() != Some(&editor.field)
                            {
                                return;
                            }
                            let Some(current) =
                                shell.text_inputs.form_fields.get_mut(&editor.field)
                            else {
                                return;
                            };
                            if current.marked_range.is_some() {
                                return;
                            }
                            if let Some(emoji) = insertion {
                                current.insert_paste(emoji);
                                window.notify_text_input_changed(&shell.text_inputs.form_focus);
                            }
                            shell.text_inputs.focus_active_form(window, cx);
                            shell.notify_ui(cx);
                            if insertion.is_none() {
                                window.show_character_palette();
                            }
                        },
                    )),
                );
            }
        }
        if let Some(draft) = draft.filter(|d| d.dirty) {
            let revision = draft.revision;
            let confirm = format!("discard-draft:{revision}");
            let editor = editor.clone();
            let label = if shell.is_confirming(&confirm) {
                loc.pick("确认放弃", "Confirm")
            } else {
                loc.pick("放弃", "Discard")
            };
            actions = actions.child(
                Button::text(
                    widget_element_id("area-discard", &self.scope, Some(&confirm)),
                    label,
                    ButtonVariant::Chip,
                    ButtonSize::Xs,
                    t,
                )
                .disabled(busy || composing)
                .on_click(model_listener(
                    self.model,
                    move |shell, _, window, cx| {
                        editor.discard(shell, revision, &confirm, window, cx);
                    },
                )),
            );
        }
        vstack(5.)
            .w_full()
            .min_w_0()
            .flex_none()
            .child(field)
            .child(editor.footer(rctx, attachments.is_some(), busy, draft.map(|d| d.revision)))
            .child(
                hbetween(5.)
                    .w_full()
                    .flex_wrap()
                    .child(text_label(
                        counter,
                        t.text_xs,
                        if count > limit || overflow {
                            t.danger
                        } else {
                            t.text_dim
                        },
                    ))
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
        let border = match (cur, is_modal) {
            (true, _) => t.accent,
            (_, true) => t.line_strong,
            _ => t.line,
        };
        let lbl_col = if cur || is_modal {
            t.text
        } else {
            t.text_muted
        };
        let lbl_size = if is_modal { t.text_md } else { t.text_sm };
        let lbl = trunc_txt(label, lbl_size, lbl_col).flex_1();
        let pid_owned = self.target.clone();
        let row_id = widget_element_id("pl-tgl", &self.scope, Some(&id));
        let row = row_box(row_id, self.rest_bg, border, t)
            .h(self.control_h())
            .px(px(if is_modal {
                TOGGLE_MODAL_PAD_X
            } else {
                SPACE_SM
            }))
            .child(lbl);
        checkbox_row(
            row,
            cur,
            t,
            model_listener(self.model, move |this, &next: &bool, w, cx| {
                let target = (&pid_owned, &id[..], action_id.as_deref(), mk.as_deref());
                dispatch_widget_value(this, target, next.to_string(), w, cx);
            }),
        )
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
            chip_button(sid, opt.label, val == cur_sel, t)
                .h(chip_h)
                .on_click(model_listener(self.model, move |this, _, w, cx| {
                    cb(this, val.clone(), w, cx);
                }))
        });
        let (lbl_size, lbl_col) = if self.modal_id.is_some() {
            (t.text_sm, t.text_muted)
        } else {
            (t.text_xs, t.text_dim)
        };
        vstack(4.)
            .w_full()
            .when_some(label.filter(|l| !l.is_empty()), |d, l| {
                d.child(text_label(l, lbl_size, lbl_col))
            })
            .child(div().flex().flex_wrap().gap(px(SPACE_XS)).children(chips))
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
            if let Some(bc) = badge_color.as_ref() {
                let col = resolve_overlay_color(bc, 1.0, t);
                div()
                    .flex_none()
                    .px(px(LIST_BADGE_PAD_X))
                    .py(px(LIST_BADGE_PAD_Y))
                    .rounded(t.radius_sm)
                    .border_1()
                    .border_color(col)
                    .bg(if active { t.selected } else { t.window_bg })
                    .font_family(ThemeFonts::of(self.cx).mono)
                    .text_size(t.text_xs)
                    .text_color(col)
                    .whitespace_nowrap()
                    .child(b)
            } else {
                badge_pill(b, active, t, self.cx)
            }
        });
        let secondary_el = secondary_action.map(|sec| {
            self.render_plugin_button_item(
                sec,
                PluginButtonPlacement::RowSecondary {
                    item_id: id.clone(),
                },
            )
        });
        let (bg, border) = if active {
            (t.selected, t.accent)
        } else {
            (self.rest_bg, t.line)
        };
        let pid_owned = self.target.clone();
        let rid = widget_element_id("pl-li", &self.scope, Some(&id));
        row_box(rid, bg, border, t)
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
        let host_label = extract_url_host(&url).unwrap_or("").to_string();
        let can_open = !host_label.is_empty();
        let confirm_key = format!("open-link:{}:{url}", self.scope);
        let confirming = can_open && self.model.read(self.cx).is_confirming(&confirm_key);
        let open_lbl = if confirming {
            format!("{} {host_label}", loc.pick("确认打开", "Confirm Open"))
        } else {
            button_text
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(loc.pick("打开链接", "Open Link"))
                .to_string()
        };
        let link_pill = |kind: &'static str,
                         text: gpui::SharedString,
                         icon_path: Option<gpui::SharedString>,
                         accent| {
            icon_pill_button(
                widget_element_id(kind, &self.scope, None),
                text,
                PillButtonStyle {
                    icon_path,
                    accent,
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
        let open_url = url.clone();
        let open_host = host_label;
        let open_btn = can_open.then(|| {
            let open_tip = open_lbl.clone();
            link_pill(
                "pl-lnk-open",
                open_lbl.into(),
                Some(crate::assets::icon_path(Icon::Link)),
                confirming,
            )
            .tooltip(tip(open_tip, None))
            .on_click(model_listener(self.model, move |this, _, _, cx| {
                let loc = this.ui_locale();
                if this.confirm_destructive(confirm_key.clone(), cx) {
                    cx.open_url(&open_url);
                    let msg = match loc {
                        UiLocale::ZhHans => format!("已在浏览器打开 {open_host}"),
                        UiLocale::En => format!("Opened {open_host} in browser"),
                    };
                    this.show_toast(msg, cx);
                } else {
                    let msg = match loc {
                        UiLocale::ZhHans => format!("再次点击以确认打开外部域名：{open_host}"),
                        UiLocale::En => format!("Click again to open external host: {open_host}"),
                    };
                    this.show_toast(msg, cx);
                }
            }))
        });
        // Only a physical host-owned button can launch the WebKit window.
        // Keep external browser and copy actions available on all platforms.
        let actions = hstack(6.).w_full().flex_wrap();
        let actions = if let Some(open_web_window) = crate::platform::WEB_WINDOW
            && let Ok(target) = url::Url::parse(&url)
            && target.scheme() == "https"
            && target.domain().is_some()
            && target.port().is_none()
            && target.username().is_empty()
            && target.password().is_none()
        {
            let domain = target.host_str().unwrap_or_default().to_owned();
            let key = format!("web-window:{}:{target}", self.scope);
            let active = self.model.read(self.cx).is_confirming(&key);
            let title = if active {
                format!("{} {domain}", loc.pick("确认打开", "Confirm"))
            } else {
                loc.pick("在 Iris 内打开", "Open in Iris").to_owned()
            };
            actions.child(
                link_pill("pl-lnk-embedded", title.into(), None, true).on_click(model_listener(
                    self.model,
                    move |this, _, _, cx| {
                        if this.confirm_destructive(key.clone(), cx) {
                            open_web_window(&target);
                        } else {
                            let label = this
                                .ui_locale()
                                .pick("再次点击以在 Iris 内打开", "Click again to open in Iris");
                            this.show_toast(format!("{label} https://{domain}"), cx);
                        }
                    },
                )),
            )
        } else {
            actions
        };
        let copy_btn = link_pill(
            "pl-lnk-copy",
            loc.pick("复制链接", "Copy Link").into(),
            None,
            false,
        )
        .on_click(model_listener(self.model, move |this, _, _, cx| {
            let loc = this.ui_locale();
            cx.write_to_clipboard(ClipboardItem::new_string(copy_url.clone()));
            this.show_toast(feedback::link_copied(loc), cx);
        }));
        surface_card(6., t)
            .w_full()
            .when(!label.is_empty(), |d| {
                d.child(text_label(label, t.text_sm, t.text_muted))
            })
            .child(
                hstack(0.).w_full().child(
                    trunc_txt(url, t.text_xs, t.text_dim)
                        .flex_1()
                        .font_family(mono),
                ),
            )
            .child(actions.children(open_btn).child(copy_btn))
            .into_any_element()
    }
}

fn extract_url_host(url: &str) -> Option<&str> {
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))?;
    let authority = rest.split(['/', '?', '#']).next()?;
    let host_port = authority.rsplit('@').next()?;
    (!host_port.is_empty()).then_some(host_port)
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::rc::Rc;

    use gpui::{Bounds, point, px, size};

    use super::{ActiveSliderDrag, slider_value_at_x};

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
