//! Renderers for the interactive and list-like plugin widgets. Each one takes
//! the shared [`WidgetCx`] so `render_plugin_widget` stays a plain dispatcher.

use std::rc::Rc;

use gpui::{
    AnyElement, ClipboardItem, IntoElement, ParentElement, StatefulInteractiveElement, Styled,
    Window, div, prelude::FluentBuilder, px,
};

use super::super::super::WindowShell;
use super::super::super::kit::form::{check_indicator, chip_button, stepper_box};
use super::super::super::kit::text_buffer::format_slider_value;
use super::super::super::kit::text_field::{FormEnterCallback, TextFieldSpec, render_text_field};
use super::super::super::kit::{badge_pill, hbetween, hstack, surface_card, vstack};
use super::super::super::views::model_listener;
use super::{
    ValCallback, WidgetCx, dispatch_widget_value, finite_value, icon_pill_button, progress_bar,
    row_box, sanitize_range, step_clamped, trunc_txt, txt, widget_element_id,
};
use iris_api::SelectOption;

use crate::assets::Icon;
use crate::theme::FONT_MONO;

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
    pub(super) active: bool,
    pub(super) action_id: String,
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

        let pid_owned = self.pid.to_string();
        let step_cb: ValCallback<f64> = Rc::new(move |this, delta, w, cx| {
            let base = mk
                .as_deref()
                .and_then(|k| this.text_inputs.form_fields.get(k))
                .and_then(|s| s.text().trim().parse::<f64>().ok())
                .map_or(cur_val, |v| finite_value(v, lo, hi, cur_val));
            let next_s = format_slider_value(step_clamped(base, delta, lo, hi), st);
            let target = (&pid_owned[..], &id[..], Some(&action_id[..]), mk.as_deref());
            dispatch_widget_value(this, target, next_s, w, cx);
        });
        let dec_cb = step_cb.clone();
        let controls = stepper_box(
            widget_element_id("pl-sldr-dec", &self.scope, None),
            widget_element_id("pl-sldr-inc", &self.scope, None),
            readout,
            self.rest_bg,
            t,
            model_listener(self.model, move |this, _, w, cx| dec_cb(this, -st, w, cx)),
            model_listener(self.model, move |this, _, w, cx| step_cb(this, st, w, cx)),
        );
        let lbl_col = if self.is_modal {
            t.text_muted
        } else {
            t.text_dim
        };
        let lbl = trunc_txt(label, t.text_sm, lbl_col).flex_1().min_w(px(0.));
        vstack(5.)
            .child(hbetween(8.).child(lbl).child(controls))
            .child(progress_bar(ratio, t))
            .into_any_element()
    }

    pub(super) fn modal_input(
        &self,
        spec: InputSpec,
        modal_id: &str,
        on_submit: FormEnterCallback<WindowShell>,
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
            .when_some(label.filter(|l| !l.is_empty()), |d, l| {
                d.child(txt(l, t.text_sm, t.text_muted))
            })
            .child(render_text_field(self.model, spec, Some(window), self.cx))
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
        let pid_owned = self.pid.to_string();
        let field_key = format!("sb:{pid_owned}:{id}");
        let seed_sub = value.clone();
        let target_act = action_id.filter(|a| !a.is_empty()).unwrap_or(id);
        let fk_sub = field_key.clone();
        let submit_cb: FormEnterCallback<WindowShell> = Rc::new(move |this, w, cx| {
            let had_modal = this.plugins().active_modal().is_some();
            let val = this
                .text_inputs
                .form_fields
                .get(&fk_sub)
                .map_or_else(|| seed_sub.clone(), |s| s.text().to_string());
            this.invoke_plugin_widget_action(&pid_owned, &target_act, Some(val), w, cx);
            if had_modal || this.plugins().active_modal().is_none() {
                this.text_inputs.active_form_key = None;
                this.focus.focus(w);
            }
            this.notify_plugin_panel(cx);
        });
        let btn_cb = submit_cb.clone();
        let spec =
            TextFieldSpec::form(field_key, Some(value), placeholder, secret, Some(submit_cb));
        let btn = chip_button(
            widget_element_id("pl-inp-sub", &self.scope, None),
            "提交",
            false,
            t,
        )
        .h(px(f32::from(t.control_h_md).max(30.)))
        .on_click(model_listener(self.model, move |this, _, w, cx| {
            btn_cb(this, w, cx);
        }));
        let field = div().flex_1().min_w(px(0.)).child(render_text_field(
            self.model,
            spec,
            Some(window),
            self.cx,
        ));
        vstack(4.)
            .when_some(label.filter(|l| !l.is_empty()), |d, l| {
                d.child(txt(l, t.text_xs, t.text_dim))
            })
            .child(hstack(4.).child(field).child(btn))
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
        let lbl = trunc_txt(label, lbl_size, lbl_col).flex_1().min_w(px(0.));
        let pid_owned = self.pid.to_string();
        let row_id = widget_element_id("pl-tgl", &self.scope, Some(&id));
        row_box(row_id, self.rest_bg, border, t)
            .h(self.control_h())
            .px(px(if is_modal { 10. } else { 8. }))
            .on_click(model_listener(self.model, move |this, _, w, cx| {
                let next_s = if !cur { "true" } else { "false" };
                let target = (&pid_owned[..], &id[..], action_id.as_deref(), mk.as_deref());
                dispatch_widget_value(this, target, next_s.into(), w, cx);
            }))
            .child(lbl)
            .child(check_indicator(cur, 14., t))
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
        let pid_owned = self.pid.to_string();
        let on_sel: ValCallback<String> = Rc::new(move |this, val, w, cx| {
            let target = (&pid_owned[..], &id[..], action_id.as_deref(), mk.as_deref());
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
            .when_some(label.filter(|l| !l.is_empty()), |d, l| {
                d.child(txt(l, lbl_size, lbl_col))
            })
            .child(div().flex().flex_wrap().gap(px(4.)).children(chips))
            .into_any_element()
    }

    pub(super) fn list_item(&self, spec: ListItemSpec) -> AnyElement {
        let t = self.t;
        let ListItemSpec {
            id,
            title,
            subtitle,
            badge,
            active,
            action_id,
        } = spec;
        let t_col = if active { t.text } else { t.text_muted };
        let text_col = vstack(1.)
            .flex_1()
            .min_w(px(0.))
            .child(trunc_txt(title, t.text_sm, t_col))
            .when_some(subtitle.filter(|s| !s.is_empty()), |d, sub| {
                d.child(trunc_txt(sub, t.text_xs, t.text_faint))
            });
        let (bg, border) = if active {
            (t.selected, t.accent)
        } else {
            (self.rest_bg, t.line)
        };
        let pid_owned = self.pid.to_string();
        let rid = widget_element_id("pl-li", &self.scope, Some(&id));
        row_box(rid, bg, border, t)
            .px(px(8.))
            .py(px(6.))
            .on_click(model_listener(self.model, move |this, _, w, cx| {
                this.invoke_plugin_action(&pid_owned, &action_id, w, cx);
            }))
            .child(text_col)
            .when_some(badge.filter(|b| !b.is_empty()), |d, b| {
                d.child(badge_pill(b, active, t))
            })
            .into_any_element()
    }

    pub(super) fn link(
        &self,
        label: String,
        url: String,
        button_text: Option<String>,
    ) -> AnyElement {
        let t = self.t;
        let copy_url = url.clone();
        let btn_lbl = button_text
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("复制链接")
            .to_string();
        let btn_id = widget_element_id("pl-lnk-copy", &self.scope, None);
        let copy_btn = icon_pill_button(
            btn_id,
            btn_lbl,
            Some(Icon::Link),
            true,
            t.control_h_md,
            t.panel,
            t,
        )
        .on_click(model_listener(self.model, move |this, _, _, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string(copy_url.clone()));
            this.show_toast("已复制链接到剪贴板", cx);
        }));
        surface_card(6., t)
            .when(!label.is_empty(), |d| {
                d.child(txt(label, t.text_sm, t.text_muted))
            })
            .child(trunc_txt(url, t.text_xs, t.text_dim).font_family(FONT_MONO))
            .child(hstack(0.).child(copy_btn))
            .into_any_element()
    }
}
