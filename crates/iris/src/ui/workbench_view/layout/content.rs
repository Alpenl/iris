//! The layout has no binding, command, or state getter for the provider's data.
use super::super::ContentProvider;
use super::{IrisWindow, LayoutNodeCtx, model_listener};
use crate::ui::{
    kit::{form::chip_button, stable_element_id},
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
    let provider_button = |target: ContentProvider, label: String| {
        let switching = selected.is_some();
        let key = stable_element_id("workbench-content", (id, &target, switching));
        chip_button(key, label, false, t).on_click(model_listener(
            ctx.model,
            move |shell, _, window, cx| {
                // A release can arrive before the new owner or page is painted.
                if shell.selected_content_provider() != switching.then_some(&target)
                    || (!switching && !shell.content_provider_available(&target))
                {
                    return;
                }
                shell.workbench_ui.content_provider = (!switching).then(|| target.clone());
                shell.sync_view_timer(cx);
                if switching {
                    shell.reconcile_input_focus(window, cx);
                }
                shell.notify_ui(cx);
            },
        ))
    };
    if let Some(target @ (_, pid, _)) = selected {
        let switch = provider_button(
            target.clone(),
            format!("{} · {pid}", loc.pick("切换内容", "Change provider")),
        );
        #[cfg(any(debug_assertions, feature = "devtools"))]
        let switch = {
            let provider = pid.to_owned();
            div()
                .relative()
                .child(switch)
                .child(crate::ui::plugin_ui::content::probe(shell, move |p, b| {
                    p.provider = Some(provider);
                    p.change_provider = Some(b);
                }))
        };
        return surface
            .child(div().flex_none().p(px(6.)).child(switch))
            .child(render_plugin_sidebar(ctx.model, pid, window, cx))
            .into_any_element();
    }
    let mut choices = shell
        .visible_sidebar_panels()
        .filter_map(|(pid, panel, _)| {
            Some((pid, panel, shell.plugins().window().content_owner(pid)?))
        })
        .peekable();
    let heading = if choices.peek().is_none() {
        loc.pick("暂无可用内容面板", "No active content panels")
    } else {
        loc.pick("选择内容来源", "Choose content provider")
    };
    let mut picker = surface
        .p(px(8.))
        .gap(px(6.))
        .overflow_y_scroll()
        .child(heading);
    for (pid, panel, owner) in choices {
        #[cfg(any(debug_assertions, feature = "devtools"))]
        let key = pid.to_owned();
        let button = provider_button(
            (instance, pid.to_owned(), owner),
            format!("{} · {pid}", panel.title),
        );
        #[cfg(any(debug_assertions, feature = "devtools"))]
        let button = div()
            .relative()
            .child(button)
            .child(crate::ui::plugin_ui::content::probe(shell, move |p, b| {
                p.choices.insert(key, b);
            }));
        picker = picker.child(div().flex_none().child(button));
    }
    picker.into_any_element()
}
