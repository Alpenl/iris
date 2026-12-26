//! The layout has no binding, command, or state getter for the provider's data.
use super::{IrisWindow, LayoutNodeCtx, model_listener};
use crate::ui::{kit::form::chip_button, plugin_ui::render_plugin_sidebar};
use gpui::{
    AnyElement, Context, InteractiveElement, IntoElement, ParentElement, SharedString,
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
    let instance = ctx.rctx.workbench_instance_id;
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
    if let Some(pid) = shell.workbench_content_provider() {
        let switch = chip_button(
            ctx.rctx.element_id("change-content", id),
            format!("{} · {pid}", loc.pick("切换内容", "Change provider")),
            false,
            t,
        )
        .on_click(model_listener(ctx.model, move |shell, _, window, cx| {
            shell.workbench_ui.content_provider = None;
            shell.sync_view_timer(cx);
            shell.reconcile_input_focus(window, cx);
            shell.notify_ui(cx);
        }));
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
    let choices = shell
        .visible_sidebar_panels()
        .into_iter()
        .filter_map(|(pid, panel)| Some((pid, panel, shell.plugins().window().content_owner(pid)?)))
        .collect::<Vec<_>>();
    let heading = if choices.is_empty() {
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
        let pid = pid.to_owned();
        #[cfg(any(debug_assertions, feature = "devtools"))]
        let key = pid.clone();
        let button = chip_button(
            SharedString::from(format!("content-picker-{id}-{pid}")),
            format!("{} · {pid}", panel.title),
            false,
            t,
        )
        .on_click(model_listener(ctx.model, move |shell, _, _, cx| {
            if shell.plugins().window().content_owner(&pid).as_ref() == Some(&owner)
                && shell
                    .app
                    .active_custom_workbench()
                    .is_some_and(|wb| wb.workbench_instance_id == instance)
            {
                shell.workbench_ui.content_provider = Some((instance, pid.clone(), owner.clone()));
                shell.sync_view_timer(cx);
                shell.notify_ui(cx);
            }
        }));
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
