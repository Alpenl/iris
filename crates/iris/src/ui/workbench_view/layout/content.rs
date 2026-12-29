//! The layout has no binding, command, or state getter for the provider's data.
use super::super::ContentProvider;
use super::{IrisWindow, LayoutNodeCtx, model_listener};
use crate::ui::{
    kit::{Button, form::chip_button, hstack, stable_element_id, tip_in},
    plugin_ui::render_plugin_sidebar,
};
use gpui::{
    AnyElement, Context, InteractiveElement, IntoElement, ParentElement,
    StatefulInteractiveElement, Styled, Window, div, px,
};

pub(super) fn render(
    ctx: &LayoutNodeCtx<'_>,
    id: &str,
    window: &Window,
    cx: &Context<IrisWindow>,
) -> AnyElement {
    let shell = ctx.model.read(cx);
    let loc = shell.ui_locale();
    let t = ctx.rctx.tokens;
    let instance = ctx.rctx.pages.instance;
    let surface = div()
        .id(ctx.rctx.element_id("content", id))
        .flex_1()
        .min_h_0()
        .min_w_0()
        .overflow_hidden()
        .flex()
        .flex_col()
        .bg(t.panel)
        .text_color(t.text)
        .text_size(t.text_sm);
    let selected = shell.selected_content_provider();
    let picker_key = ctx.rctx.element_id("content-choices", id);
    let mut body = surface;
    if let Some(target @ (_, pid, _)) = selected {
        let open = shell.workbench_ui.catalog_picker.as_ref() == Some(&picker_key);
        let origin = target.clone();
        let key = picker_key.clone();
        let label = loc.pick("更多", "More");
        let more = Button::compact_icon(
            stable_element_id("wb-content-more", (id, target)),
            crate::assets::Icon::More,
            t,
        )
        .aria_label(label)
        .aria_expanded(open)
        .selected(open)
        .tooltip(tip_in(t, label, None))
        .on_click(model_listener(ctx.model, move |shell, _, _, cx| {
            if !shell.has_blocking_overlay() && shell.selected_content_provider() == Some(&origin) {
                shell.workbench_ui.catalog_picker = (!open).then(|| key.clone());
                shell.notify_ui(cx);
            }
        }));
        #[cfg(any(debug_assertions, feature = "devtools"))]
        let more = {
            let provider = pid.to_owned();
            div()
                .relative()
                .child(more)
                .child(crate::ui::plugin_ui::content::probe(shell, move |p, b| {
                    p.provider = Some(provider);
                    p.change_provider = Some(b);
                }))
        };
        body = body.child(hstack(6.).flex_none().justify_end().px(px(6.)).child(more));
        if !open {
            return body
                .child(render_plugin_sidebar(ctx.model, pid, window, cx))
                .into_any_element();
        }
    }
    let mut choices = shell
        .visible_sidebar_panels()
        .filter_map(|(pid, panel, _)| {
            Some((pid, panel, shell.plugins().window().content_owner(pid)?))
        })
        .peekable();
    let heading = if choices.peek().is_none() {
        loc.pick("暂无可用内容", "No content available")
    } else if selected.is_some() {
        loc.pick("换一项内容", "Change content")
    } else {
        loc.pick("这里放什么", "What goes here?")
    };
    let mut buttons = hstack(8.).w_full().flex_wrap().justify_center();
    for (pid, panel, owner) in choices {
        let target: ContentProvider = (instance, pid.to_owned(), owner);
        let origin = selected.cloned();
        let key = picker_key.clone();
        let button = chip_button(
            stable_element_id("workbench-content", (id, &target, &origin)),
            panel.title.clone(),
            selected == Some(&target),
            t,
        )
        .on_click(model_listener(ctx.model, move |shell, _, window, cx| {
            if shell.has_blocking_overlay()
                || shell.selected_content_provider() != origin.as_ref()
                || (origin.is_some() && shell.workbench_ui.catalog_picker.as_ref() != Some(&key))
                || !shell.content_provider_available(&target)
            {
                return;
            }
            shell.workbench_ui.catalog_picker = None;
            shell.workbench_ui.content_provider = Some(target.clone());
            shell.sync_view_timer(cx);
            shell.reconcile_input_focus(window, cx);
            shell.notify_ui(cx);
        }));
        #[cfg(any(debug_assertions, feature = "devtools"))]
        let button = {
            let key = pid.to_owned();
            div()
                .relative()
                .child(button)
                .child(crate::ui::plugin_ui::content::probe(shell, move |p, b| {
                    p.choices.insert(key, b);
                }))
        };
        buttons = buttons.child(div().flex_none().child(button));
    }
    body.child(
        div()
            .id(picker_key)
            .p(px(8.))
            .gap(px(10.))
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .child(heading)
            .child(buttons),
    )
    .children(selected.map(|(_, pid, _)| render_plugin_sidebar(ctx.model, pid, window, cx)))
    .into_any_element()
}
