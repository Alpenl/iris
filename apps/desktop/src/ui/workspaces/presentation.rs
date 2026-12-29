//! The host labels and dispatches every visible action, including keyboard
//! and accessibility clicks. A recycled button cannot target the next load.
use super::Desktop;
use crate::ui::kit::command_button;
use gpui::{Context, Role, Window, div, prelude::*, px, rgb};
use std::{rc::Rc, time::Duration};

impl Desktop {
    pub(in crate::ui) fn workspace_bar(
        &self,
        window: &Window,
        cx: &Context<Self>,
        time_label: fn(Duration) -> String,
    ) -> Option<impl IntoElement + use<>> {
        let active = self.workspace.active.as_ref()?;
        if !active.current() || !self.configuration_current(&active.binding, cx) {
            return None;
        }
        let appearance = self.workspace_appearance(cx);
        let colors = appearance.colors();
        let plan = &active.plan;
        let surface = plan.surface.as_ref();
        let mount = active.mount.clone();
        let restore = command_button(
            "workspace-restore",
            appearance.label("恢复此窗口原有设置", "Restore this window"),
            &active.handles[0],
            cx,
            move |view, window, cx| {
                if !view.modal_open()
                    && !view.choosing
                    && view
                        .workspace
                        .active
                        .as_ref()
                        .is_some_and(|a| Rc::ptr_eq(&a.mount, &mount))
                {
                    view.restore_workspace(window, cx);
                }
            },
        )
        .flex_none()
        .cursor_pointer()
        .px(px(6.))
        .py(px(3.))
        .border_1()
        .border_color(rgb(colors.line))
        .hover(|v| v.bg(rgb(colors.hover)))
        .focus_visible(|v| v.border_color(rgb(colors.accent)))
        .child(appearance.label("恢复", "Restore"));
        let [left, right] = self.gallery.insets(window);
        let size = window.viewport_size();
        let width = (f32::from(size.width) - left - right - 24.).clamp(156., 246.);
        let h = (f32::from(size.height) - 166.).clamp(62., 320.);
        let align_left = surface.is_some_and(|s| s.left);
        let mut bar = div()
            .id(&active.handles[0])
            .role(Role::Group)
            .aria_label(appearance.label("当前窗口工作区", "Window workspace"))
            .absolute()
            .occlude()
            .top(px(54.))
            .when(align_left, |bar| bar.left(px(left + 10.)))
            .when(!align_left, |bar| bar.right(px(right + 10.)))
            .w(px(width))
            .p(px(8.))
            .flex()
            .flex_col()
            .gap(px(surface.map_or(4., |s| s.gap)))
            .border_1()
            .border_color(rgb(colors.line))
            .bg(rgb(colors.panel))
            .text_color(rgb(colors.text))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .child(plan.owner.id().to_owned()),
                    )
                    .child(restore),
            );
        if let Some(surface) = surface {
            let mut body = div()
                .id("workspace-controls")
                .max_h(px(h))
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .gap(px(surface.gap));
            if surface.content {
                body = body.child(
                    div()
                        .text_size(px(appearance.metrics().small))
                        .text_color(rgb(colors.muted))
                        .child(
                            appearance
                                .label("内容面板 · 未加载查看器", "Content panel · No viewer"),
                        ),
                );
            }
            let owner = self.command_owner();
            let state = self.player.state();
            for i in 0..=surface.commands.len() {
                if surface.position == Some(i) || surface.duration == Some(i) {
                    let mut labels = Vec::new();
                    if surface.position == Some(i) {
                        labels.push(format!(
                            "{}  {}",
                            appearance.label("位置", "Position"),
                            time_label(state.position)
                        ));
                    }
                    if surface.duration == Some(i) {
                        let duration = state.duration.map_or_else(|| "—".to_string(), time_label);
                        labels.push(format!(
                            "{}  {duration}",
                            appearance.label("时长", "Duration")
                        ));
                    }
                    body = body.child(
                        div()
                            .text_color(rgb(colors.muted))
                            .child(labels.join(" / ")),
                    );
                }
                let Some(&command) = surface.commands.get(i) else {
                    break;
                };
                let name = appearance.label(command.zh(), command.en());
                if !self.command_available(command, owner) {
                    body = body.child(
                        div()
                            .id(("workspace-disabled", i))
                            .role(Role::Button)
                            .aria_label(name)
                            .a11y_synthetic_children(|tree| tree.parent_node().set_disabled())
                            .flex_none()
                            .px(px(6.))
                            .py(px(3.))
                            .text_color(rgb(colors.muted))
                            .child(format!(
                                "{} · {}",
                                name,
                                appearance.label("不可用", "Unavailable")
                            )),
                    );
                    continue;
                }
                let expected = active.mount.clone();
                body = body.child(
                    command_button(
                        format!("workspace-{}", command.id()),
                        name,
                        &active.handles[i + 1],
                        cx,
                        move |view, window, cx| {
                            if view.workspace.active.as_ref().is_some_and(|a| {
                                Rc::ptr_eq(&expected, &a.mount)
                                    && a.current()
                                    && view.configuration_current(&a.binding, cx)
                            }) && view.command_owner() == owner
                                && !view.modal_open()
                                && !view.choosing
                            {
                                view.execute_command(command, owner, window, cx);
                            }
                        },
                    )
                    .flex_none()
                    .cursor_pointer()
                    .px(px(6.))
                    .py(px(3.))
                    .border_1()
                    .border_color(rgb(colors.line))
                    .hover(|v| v.bg(rgb(colors.hover)))
                    .focus_visible(|v| v.border_color(rgb(colors.accent)))
                    .child(name),
                );
            }
            bar = bar.child(body);
        }
        Some(bar)
    }
}
