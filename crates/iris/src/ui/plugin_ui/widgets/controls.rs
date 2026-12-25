//! Renderers for the interactive and list-like plugin widgets. Each one takes
//! the shared [`WidgetCx`] so `render_plugin_widget` stays a plain dispatcher.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    AnyElement, Bounds, ClipboardItem, Context, InteractiveElement, IntoElement, MouseButton,
    MouseDownEvent, ObjectFit, ParentElement, Pixels, Point, RenderImage,
    StatefulInteractiveElement, Styled, StyledImage, Window, canvas, div, prelude::FluentBuilder,
    px, relative,
};

use super::super::super::WindowShell;
use super::super::super::kit::form::{StepAvailability, checkbox_row, chip_button, stepper_box};
use super::super::super::kit::text_buffer::{TextInputState, format_slider_value, text_area_key};
use super::super::super::kit::text_field::{AreaOptions, render_text_area};
use super::super::super::kit::text_field::{FormEnterCallback, TextFieldSpec, render_text_field};
use super::super::super::kit::{Button, ButtonSize, ButtonVariant};
use super::super::super::kit::{badge_pill, hbetween, hstack, surface_card, tip, vstack};
use super::super::super::views::model_listener;
use super::super::content::{editor_footer, submitting, target};
use super::super::overlay::resolve_overlay_color;
use super::{
    PillButtonStyle, ValCallback, WidgetCx, dispatch_widget_value, finite_value, icon_pill_button,
    row_box, sanitize_range, step_clamped, trunc_txt, txt, widget_element_id,
};
use iris_api::{ButtonSpec, Color, SelectOption};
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

pub(super) struct SliderSpec {
    pub(super) id: String,
    pub(super) label: String,
    pub(super) value: f64,
    pub(super) min: f64,
    pub(super) max: f64,
    pub(super) step: f64,
    pub(super) unit: Option<String>,
    pub(super) action_id: String,
}

pub(super) struct InputSpec {
    pub(super) id: String,
    pub(super) label: Option<String>,
    pub(super) value: String,
    pub(super) placeholder: String,
    pub(super) secret: bool,
    pub(super) action_id: Option<String>,
}

pub(super) struct ListItemSpec {
    pub(super) id: String,
    pub(super) title: String,
    pub(super) subtitle: Option<String>,
    pub(super) badge: Option<String>,
    pub(super) badge_color: Option<Color>,
    pub(super) active: bool,
    pub(super) action_id: String,
    pub(super) has_thumbnail: bool,
    pub(super) thumbnail: Option<Arc<RenderImage>>,
    pub(super) secondary_action: Option<ButtonSpec>,
}

/// Active plugin slider drag state owned by `PluginUiState` and driven by `#root`
/// pointer capture (eliminating paint-time `window.on_mouse_event` listener leaks
/// and per-frame `last_emitted` resets).
#[derive(Clone, Debug)]
pub(in crate::ui) struct ActiveSliderDrag {
    pub(in crate::ui) scope: String,
    pub(in crate::ui) target: super::WidgetTarget,
    pub(in crate::ui) widget_id: String,
    pub(in crate::ui) action_id: String,
    pub(in crate::ui) modal_id: Option<String>,
    pub(in crate::ui) modal_key: Option<String>,
    pub(in crate::ui) track_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    pub(in crate::ui) min: f64,
    pub(in crate::ui) max: f64,
    pub(in crate::ui) step: f64,
    pub(in crate::ui) last_emitted: f64,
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
    /// Drives an active plugin slider drag from `#root`'s window-level pointer move handler.
    pub(in crate::ui) fn handle_plugin_slider_drag_move(
        &mut self,
        position: Point<Pixels>,
        pressed_left: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.plugin_ui.active_slider_drag.is_none() {
            return false;
        }
        if !pressed_left {
            self.plugin_ui.active_slider_drag = None;
            self.reconcile_dock_hover(window, cx);
            self.wake_cursor(cx);
            self.notify_ui(cx);
            return true;
        }
        let next = self.plugin_ui.active_slider_drag.as_mut().and_then(|drag| {
            let snapped = drag.next_emitted_value(f32::from(position.x))?;
            let clamped = finite_value(snapped, drag.min, drag.max, drag.min);
            Some((
                drag.target.clone(),
                drag.widget_id.clone(),
                drag.action_id.clone(),
                drag.modal_key.clone(),
                format_slider_value(clamped, drag.step),
            ))
        });
        if let Some((pid, widget_id, action_id, modal_key, next_s)) = next {
            dispatch_widget_value(
                self,
                (
                    &pid,
                    &widget_id,
                    Some(action_id.as_str()),
                    modal_key.as_deref(),
                ),
                next_s,
                window,
                cx,
            );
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
        if let Some(pos) = position
            && let Some(snapped) = drag.next_emitted_value(f32::from(pos.x))
        {
            let clamped = finite_value(snapped, drag.min, drag.max, drag.min);
            let next_s = format_slider_value(clamped, drag.step);
            dispatch_widget_value(
                self,
                (
                    &drag.target,
                    &drag.widget_id,
                    Some(drag.action_id.as_str()),
                    drag.modal_key.as_deref(),
                ),
                next_s,
                window,
                cx,
            );
        }
        self.reconcile_dock_hover(window, cx);
        self.wake_cursor(cx);
        self.notify_ui(cx);
        true
    }

    /// Unconditionally clears any active plugin slider drag (blur, collapse, unmount, workbench switch).
    pub(in crate::ui) fn clear_plugin_slider_drag(&mut self) {
        self.plugin_ui.active_slider_drag = None;
    }
}

impl WidgetCx<'_> {
    pub(super) fn slider(&self, spec: SliderSpec) -> AnyElement {
        let t = self.t;
        let SliderSpec {
            id,
            label,
            value,
            min,
            max,
            step,
            unit,
            action_id,
        } = spec;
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

        let pid_owned = self.target.clone();
        let id_for_drag = id.clone();
        let action_for_drag = action_id.clone();
        let modal_id_for_drag = self.modal_id.map(str::to_owned);
        let mk_for_drag = mk.clone();
        let pid_for_drag = pid_owned.clone();
        let mk_for_step = mk.clone();
        let dispatch_val: ValCallback<f64> = Rc::new(move |this, next_val, w, cx| {
            let clamped = finite_value(next_val, lo, hi, cur_val);
            let next_s = format_slider_value(clamped, st);
            let target = (&pid_owned, &id[..], Some(&action_id[..]), mk.as_deref());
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
                        widget_id: id_for_drag.clone(),
                        action_id: action_for_drag.clone(),
                        modal_id: modal_id_for_drag.clone(),
                        modal_key: mk_for_drag.clone(),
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
        let lbl_col = if self.is_modal {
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

    pub(super) fn modal_input(
        &self,
        spec: InputSpec,
        modal_id: &str,
        on_submit: FormEnterCallback,
        window: &Window,
    ) -> AnyElement {
        let t = self.t;
        let InputSpec {
            id,
            label,
            value,
            placeholder,
            secret,
            ..
        } = spec;
        let key = format!("modal:{}:{modal_id}:{id}", self.pid);
        let spec = TextFieldSpec::form(key, Some(value), placeholder, secret, Some(on_submit));
        vstack(5.)
            .w_full()
            .when_some(label.filter(|l| !l.is_empty()), |d, l| {
                d.child(txt(l, t.text_sm, t.text_muted))
            })
            .child(render_text_field(self.model, spec, Some(window), self.cx))
            .into_any_element()
    }

    pub(super) fn text_area(&self, area: Widget, window: &Window) -> AnyElement {
        let Widget::TextArea {
            id,
            draft_key,
            initial,
            placeholder,
            min_rows,
            max_rows,
            max_chars,
            submit_keys,
            ..
        } = &area
        else {
            return div().into_any_element();
        };
        let shell = self.model.read(self.cx);
        let owner = shell.plugins().content_owner(self.pid).unwrap_or_default();
        let key = text_area_key(self.pid, self.modal_id, id, draft_key);
        let state = shell
            .text_inputs
            .form_fields
            .get(&key)
            .filter(|_| shell.text_inputs.owns_text_area(self.pid, &owner));
        let text = state.map_or(initial.as_str(), |s| s.text());
        let count = text.graphemes(true).count();
        let limit = *max_chars as usize;
        let overflow = state
            .and_then(|s| s.draft.as_ref())
            .is_some_and(|d| d.oversized);
        let busy = submitting(shell, self.pid, id, draft_key, self.modal_id);
        let composing = state.is_some_and(|s| s.marked_range.is_some());
        let unavailable = owner.is_empty() || composing || count > limit || overflow;
        let pid = self.pid.to_owned();
        let field = key.clone();
        let submit_owner = owner.clone();
        let submit_modal = self.modal_id.map(str::to_owned);
        let widget = area.clone();
        let submit: FormEnterCallback = Rc::new(move |shell, _, cx| {
            let Widget::TextArea {
                id,
                draft_key,
                initial,
                ..
            } = &widget
            else {
                return;
            };
            if submit_owner.is_empty()
                || shell.plugins().content_owner(&pid).as_deref() != Some(submit_owner.as_str())
                || !shell.is_form_key_visible(&field)
                || submitting(shell, &pid, id, draft_key, submit_modal.as_deref())
            {
                return;
            }
            shell.text_inputs.bind_text_area_owner(&pid, &submit_owner);
            if !shell.text_inputs.ensure_text_area(&field, initial) {
                shell.show_toast(
                    shell.ui_locale().pick(
                        "请先处理现有草稿",
                        "Finish or discard existing drafts first",
                    ),
                    cx,
                );
                return;
            }
            let Some(current) = shell.text_inputs.form_fields.get(&field) else {
                return;
            };
            let Some(draft) = &current.draft else { return };
            if current.marked_range.is_some()
                || draft.oversized
                || current.text().graphemes(true).count() > limit
            {
                return;
            }
            shell.submit_text_area(
                &pid,
                &widget,
                current.text().to_owned(),
                draft.revision,
                (&submit_owner, submit_modal.as_deref()),
                cx,
            );
        });
        let t = self.t;
        let loc = self.loc;
        let shortcut = match submit_keys {
            SubmitKeys::Enter => "Enter",
            SubmitKeys::CommandEnter if crate::platform::IS_MACOS => "⌘↵",
            SubmitKeys::CommandEnter => "Ctrl+Enter",
        };
        let spec = TextFieldSpec::form(
            key.clone(),
            Some(initial.clone()),
            placeholder.clone(),
            false,
            Some(submit.clone()),
        );
        let field = render_text_area(
            self.model,
            spec,
            AreaOptions {
                owner: Some((self.pid.to_owned(), owner.clone())),
                min_rows: *min_rows,
                max_rows: *max_rows,
                submit_keys: *submit_keys,
            },
            window,
            self.cx,
        );
        let button = Button::text(
            widget_element_id("area-submit", &self.scope, Some(&key)),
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
        if shell.text_inputs.active_form_key.as_deref() == Some(&key) && state.is_some() {
            for insertion in [Some("👍"), Some("❤️"), Some("😂"), None] {
                // GPUI 0.3 implements show_character_palette only on macOS.
                if insertion.is_none() && !crate::platform::IS_MACOS {
                    continue;
                }
                let field = key.clone();
                let owner = owner.clone();
                let pid = self.pid.to_owned();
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
                            Some(&format!("{key}:{symbol}")),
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
                            if !shell.is_form_key_visible(&field)
                                || shell.text_inputs.active_form_key.as_deref() != Some(&field)
                                || shell.plugins().content_owner(&pid).as_deref()
                                    != Some(owner.as_str())
                                || !shell.text_inputs.owns_text_area(&pid, &owner)
                            {
                                return;
                            }
                            let Some(current) = shell.text_inputs.form_fields.get_mut(&field)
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
        if let Some(draft) = state.and_then(|s| s.draft.as_ref()).filter(|d| d.dirty) {
            let revision = draft.revision;
            let confirm = format!("discard-draft:{revision}");
            let pid = self.pid.to_owned();
            let id = id.clone();
            let draft_key = draft_key.clone();
            let modal = self.modal_id.map(str::to_owned);
            let label = if shell.is_confirming(&confirm) {
                loc.pick("确认放弃", "Confirm")
            } else {
                loc.pick("放弃", "Discard")
            };
            actions = actions.child(
                Button::text(
                    widget_element_id("area-discard", &self.scope, Some(&key)),
                    label,
                    ButtonVariant::Chip,
                    ButtonSize::Xs,
                    t,
                )
                .disabled(busy || composing)
                .on_click(model_listener(
                    self.model,
                    move |shell, _, window, cx| {
                        if !shell.is_form_key_visible(&key)
                            || shell.plugins().content_owner(&pid).as_ref() != Some(&owner)
                            || !shell.text_inputs.owns_text_area(&pid, &owner)
                            || submitting(shell, &pid, &id, &draft_key, modal.as_deref())
                            || !shell.confirm_destructive(confirm.clone(), cx)
                        {
                            return;
                        }
                        let Some(current) = shell.text_inputs.form_fields.get_mut(&key) else {
                            return;
                        };
                        if current
                            .draft
                            .as_ref()
                            .is_some_and(|d| d.revision == revision)
                            && current.marked_range.is_none()
                        {
                            *current = TextInputState::multiline("");
                            shell
                                .plugin_ui
                                .content
                                .remove_file(&owner, &target(&id, &draft_key, modal.as_deref()));
                            window.notify_text_input_changed(&shell.text_inputs.form_focus);
                            shell.notify_ui(cx);
                        }
                    },
                )),
            );
        }
        vstack(5.)
            .w_full()
            .min_w_0()
            .flex_none()
            .child(field)
            .child(editor_footer(
                self.model,
                self.pid,
                &area,
                self.cx,
                self.modal_id,
            ))
            .child(
                hbetween(5.)
                    .w_full()
                    .flex_wrap()
                    .child(txt(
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

    pub(super) fn sidebar_input(&self, spec: InputSpec, window: &Window) -> AnyElement {
        let t = self.t;
        let InputSpec {
            id,
            label,
            value,
            placeholder,
            secret,
            action_id,
        } = spec;
        let pid_owned = self.target.clone();
        let field_key = pid_owned.panel.map_or_else(
            || format!("sb:{}:{id}", pid_owned.plugin),
            |(mount, _)| format!("dock:{}:{id}", mount.0),
        );
        let seed_sub = value.clone();
        let target_act = action_id.filter(|a| !a.is_empty()).unwrap_or(id);
        let fk_sub = field_key.clone();
        let submit_cb: FormEnterCallback = Rc::new(move |this, w, cx| {
            let had_modal = this.plugins().active_modal().is_some();
            let val = this
                .text_inputs
                .form_fields
                .get(&fk_sub)
                .map_or_else(|| seed_sub.clone(), |s| s.text().to_string());
            pid_owned.dispatch(this, &target_act, Some(val), w, cx);
            if had_modal || this.plugins().active_modal().is_none() {
                this.text_inputs.clear_form_key_here(w);
                this.focus.focus(w, cx);
            }
            this.notify_ui(cx);
        });
        let btn_cb = submit_cb.clone();
        let spec =
            TextFieldSpec::form(field_key, Some(value), placeholder, secret, Some(submit_cb));
        let btn = chip_button(
            widget_element_id("pl-inp-sub", &self.scope, None),
            self.loc.pick("提交", "Submit"),
            false,
            t,
        )
        .h(px(f32::from(t.control_h_md).max(30.)))
        .on_click(model_listener(self.model, move |this, _, w, cx| {
            btn_cb(this, w, cx);
        }));
        let field = div().flex_1().min_w_0().child(render_text_field(
            self.model,
            spec,
            Some(window),
            self.cx,
        ));
        vstack(4.)
            .w_full()
            .when_some(label.filter(|l| !l.is_empty()), |d, l| {
                d.child(txt(l, t.text_xs, t.text_dim))
            })
            .child(hstack(4.).w_full().child(field).child(btn))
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
        let is_modal = self.is_modal;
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
        let modal_id = self.modal_id.map(str::to_owned);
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
                if let Some(mid) = modal_id.as_deref()
                    && this
                        .plugins()
                        .active_modal()
                        .is_none_or(|(pid, modal)| pid != pid_owned.plugin || modal.id != mid)
                {
                    return;
                }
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
        let chips = options.into_iter().enumerate().map(|(oi, opt)| {
            let (cb, val) = (on_sel.clone(), opt.value);
            let sid = widget_element_id("pl-sel", &self.scope, Some(&oi.to_string()));
            chip_button(sid, opt.label, val == cur_sel, t)
                .h(chip_h)
                .on_click(model_listener(self.model, move |this, _, w, cx| {
                    cb(this, val.clone(), w, cx);
                }))
        });
        let (lbl_size, lbl_col) = if self.is_modal {
            (t.text_sm, t.text_muted)
        } else {
            (t.text_xs, t.text_dim)
        };
        vstack(4.)
            .w_full()
            .when_some(label.filter(|l| !l.is_empty()), |d, l| {
                d.child(txt(l, lbl_size, lbl_col))
            })
            .child(div().flex().flex_wrap().gap(px(SPACE_XS)).children(chips))
            .into_any_element()
    }

    pub(super) fn list_item(&self, spec: ListItemSpec) -> AnyElement {
        let t = self.t;
        let ListItemSpec {
            id,
            title,
            subtitle,
            badge,
            badge_color,
            active,
            action_id,
            has_thumbnail,
            thumbnail,
            secondary_action,
        } = spec;
        let thumb_el = has_thumbnail.then(|| {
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
            let pid_sec = self.target.clone();
            let sec_act = sec.action_id;
            let sec_disabled = sec.disabled;
            let sec_color = sec.color.as_ref().map(|c| resolve_overlay_color(c, 1.0, t));
            let sec_icon = sec
                .icon
                .as_deref()
                .and_then(crate::assets::custom_icon_path);
            let sec_h = px((f32::from(t.control_h_sm) - 2.).max(20.));
            let sec_id = widget_element_id("pl-li-sec", &self.scope, Some(&id));
            icon_pill_button(
                sec_id,
                sec.label,
                PillButtonStyle {
                    icon_path: sec_icon,
                    accent: sec.accent,
                    color: sec_color,
                    disabled: sec_disabled,
                    tooltip: sec.tooltip,
                },
                sec_h,
                self.rest_bg,
                t,
                self.loc,
            )
            .flex_none()
            .on_click_in_row(model_listener(self.model, move |this, _, w, cx| {
                pid_sec.button(this, &sec_act, w, cx);
            }))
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
        let open_url = url.clone();
        let open_host = host_label;
        let open_btn = can_open.then(|| {
            let open_tip = open_lbl.clone();
            icon_pill_button(
                widget_element_id("pl-lnk-open", &self.scope, None),
                open_lbl,
                PillButtonStyle {
                    icon_path: Some(crate::assets::icon_path(Icon::Link)),
                    accent: confirming,
                    color: None,
                    disabled: false,
                    tooltip: None,
                },
                t.control_h_md,
                t.panel,
                t,
                loc,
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
                icon_pill_button(
                    widget_element_id("pl-lnk-embedded", &self.scope, None),
                    title,
                    PillButtonStyle {
                        icon_path: None,
                        accent: true,
                        color: None,
                        disabled: false,
                        tooltip: None,
                    },
                    t.control_h_md,
                    t.panel,
                    t,
                    loc,
                )
                .on_click(model_listener(self.model, move |this, _, _, cx| {
                    if this.confirm_destructive(key.clone(), cx) {
                        open_web_window(&target);
                    } else {
                        let label = this
                            .ui_locale()
                            .pick("再次点击以在 Iris 内打开", "Click again to open in Iris");
                        this.show_toast(format!("{label} https://{domain}"), cx);
                    }
                })),
            )
        } else {
            actions
        };
        let copy_btn = icon_pill_button(
            widget_element_id("pl-lnk-copy", &self.scope, None),
            loc.pick("复制链接", "Copy Link"),
            PillButtonStyle {
                icon_path: None,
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
        .on_click(model_listener(self.model, move |this, _, _, cx| {
            let loc = this.ui_locale();
            cx.write_to_clipboard(ClipboardItem::new_string(copy_url.clone()));
            this.show_toast(
                loc.pick("已复制链接到剪贴板", "Link copied to clipboard"),
                cx,
            );
        }));
        surface_card(6., t)
            .w_full()
            .when(!label.is_empty(), |d| {
                d.child(txt(label, t.text_sm, t.text_muted))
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
            scope: "sb:11:iris.guides:0:1".into(),
            target: super::super::WidgetTarget {
                plugin: "iris.guides".into(),
                panel: None,
            },
            widget_id: "opacity".into(),
            action_id: "set_opacity".into(),
            modal_id: None,
            modal_key: None,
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
