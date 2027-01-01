//! Small pieces that every part of the notes uses.
use super::NotesView;
use crate::ui::kit::{self, Button, Glyph, ThemeTokens};
use gpui::{
    AnyElement, Context, Div, ElementId, FocusHandle, SharedString, Window, div, prelude::*, px,
};

/// Where every line of the notes starts.
pub(super) const PAD: f32 = 20.;

/// Height of the row that names the note.
pub(super) fn head_height(t: ThemeTokens) -> f32 {
    (48. * t.ui_scale.max(1.)).round()
}

pub(super) fn hrow() -> Div {
    div().flex().items_center()
}

pub(super) fn vcol() -> Div {
    div().flex().flex_col()
}

pub(super) fn root_box(id: &'static str, a: kit::Appearance) -> gpui::Stateful<Div> {
    let t = a.tokens();
    vcol()
        .id(id)
        .size_full()
        .overflow_hidden()
        .bg(t.bg)
        .text_color(t.text)
        .font_family(SharedString::from(a.ui_font_name().to_owned()))
        .text_size(t.text_md)
}

pub(super) fn focus(
    window: &mut Window,
    id: impl Into<ElementId>,
    cx: &mut Context<NotesView>,
) -> FocusHandle {
    window
        .use_keyed_state(id, cx, |_, cx| cx.focus_handle().tab_stop(true))
        .read(cx)
        .clone()
}

pub(super) fn section_head(label: impl Into<SharedString>, t: ThemeTokens) -> Div {
    kit::section_label(label, t)
        .px(px(PAD))
        .pt(t.sp_3)
        .pb(t.sp_1)
}

pub(super) fn badge(text: impl Into<SharedString>, color: gpui::Rgba, t: ThemeTokens) -> Div {
    div()
        .flex_none()
        .text_size(t.text_xs)
        .text_color(color)
        .child(text.into())
}

impl NotesView {
    pub(super) fn list_row(
        &self,
        id: (&'static str, Option<usize>),
        label: impl Into<SharedString>,
        selected: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
        act: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + Clone + 'static,
    ) -> gpui::Stateful<Div> {
        let t = self.appearance.tokens();
        let (el_id, a11y_id): (ElementId, SharedString) = match id {
            (n, None) => (n.into(), n.into()),
            (n, Some(i)) => ((n, i).into(), format!("{n}-{i}").into()),
        };
        let button = Button::surface(el_id.clone(), label, None, None, t)
            .accessibility_id(a11y_id)
            .focus_handle(&focus(window, el_id, cx))
            .on_activate(cx, act);
        kit::style_list_row(
            button,
            kit::ListRowStyle::new(kit::RowDensity::Standard).selected(selected),
            t,
        )
    }

    pub(super) fn icon(
        &self,
        id: &'static str,
        glyph: Glyph,
        (zh, en): (&'static str, &'static str),
        window: &mut Window,
        cx: &mut Context<Self>,
        act: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + Clone + 'static,
    ) -> AnyElement {
        let (t, label) = (self.appearance.tokens(), self.appearance.label(zh, en));
        Button::compact_icon(id, glyph, label, t)
            .accessibility_id(id)
            .focus_handle(&focus(window, id, cx))
            .tooltip(kit::tooltip_view(t, label, None))
            .on_activate(cx, act)
            .into_any_element()
    }

    pub(super) fn section(&self, cx: &gpui::App) -> Option<usize> {
        let tab = self.active()?;
        tab.reading.section(tab.editor.read(cx).caret())
    }
}
