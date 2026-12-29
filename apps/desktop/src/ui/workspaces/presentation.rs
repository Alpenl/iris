//! The host labels and dispatches every visible action, including keyboard
//! and accessibility clicks. A recycled button cannot target the next load.
use super::{Desktop, Origin, Surface};
use crate::ui::kit::command_button;
use gpui::{Context, Role, Window, div, prelude::*, px, rgb};
use iris_app::shortcuts::Command;
use std::{rc::Rc, time::Duration};

// Restore and status are always visible. The editor replaces the media
// controls in the scrolling area with its own buttons.
fn control_row(surface: &Surface, editing: bool, index: usize) -> Option<usize> {
    let button = index.checked_sub(1)?;
    if editing {
        return button.checked_sub(surface.commands.len());
    }
    let before = |label: Option<usize>| label.is_some_and(|at| at <= button);
    Some(
        button
            + usize::from(surface.content)
            + usize::from(before(surface.position))
            + usize::from(surface.duration != surface.position && before(surface.duration)),
    )
}

impl Desktop {
    pub(super) fn workspace_shortcut(&self, command: Command) -> Option<String> {
        let keys = self.keymap.keys(command, self.shortcut_content());
        let a = self.appearance;
        (!keys.is_empty()).then(|| {
            format!(
                "{} {}",
                a.label("内容区快捷键", "Content shortcut"),
                keys.join(a.label("、", ", "))
            )
        })
    }

    pub(in crate::ui) fn workspace_bar(
        &self,
        window: &Window,
        cx: &Context<Self>,
        time_label: fn(Duration) -> String,
    ) -> Option<impl IntoElement + use<>> {
        let active = self.workspace.active.as_ref()?;
        let live = active.current(self, cx);
        let appearance = self.workspace_appearance(cx);
        let colors = appearance.colors();
        let title = match &active.origin {
            _ if !live => appearance.label("预设已失效", "Preset unavailable"),
            Origin::Installed(plugin) => plugin.binding.registration().id(),
            Origin::Host(host) => host.title(appearance),
        };
        let surface = active.surface.as_ref();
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
        let mut available = f32::from(size.height) - 166.;
        let align_left = surface.is_some_and(|s| s.left);
        let mut bar = div()
            .id(&active.handles[0])
            .role(Role::Group)
            .accessibility_id("workspace-bar")
            .aria_label(format!(
                "{} · {title}",
                appearance.label("当前窗口工作区", "Window workspace")
            ))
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
                    .child(div().flex_1().min_w_0().truncate().child(title.to_owned()))
                    .child(restore),
            );
        if !live {
            let issue = appearance.label(
                "来源、安装或权限已变化。点恢复返回默认界面。",
                "Source, installation or permission changed. Restore the default workspace.",
            );
            return Some(
                bar.child(
                    div()
                        .id("workspace-unavailable")
                        .role(Role::Status)
                        .accessibility_id("workspace-unavailable")
                        .aria_label(issue)
                        .child(issue),
                ),
            );
        }
        if let Origin::Installed(plugin) = &active.origin
            && plugin.skipped
        {
            available -= 62.;
            let issue = appearance.label(
                "不支持的布局和来源未启用。可随时恢复。",
                "Unsupported settings or sources are inactive. Restore at any time.",
            );
            bar = bar.child(
                div()
                    .id("workspace-unsupported")
                    .role(Role::Status)
                    .accessibility_id("workspace-unsupported")
                    .aria_label(issue)
                    .child(issue),
            );
        }
        if let Origin::Host(host) = &active.origin
            && let Some(status) = host.editor_status(appearance)
        {
            available -= 84.;
            bar = bar.child(
                div()
                    .id("workspace-draft")
                    .flex_none()
                    .role(Role::Status)
                    .accessibility_id("workspace-draft")
                    .aria_label(status)
                    .text_size(px(appearance.metrics().small))
                    .text_color(rgb(colors.muted))
                    .child(status),
            );
        }
        if let Some(surface) = surface {
            let editing = matches!(&active.origin, Origin::Host(host) if host.editing());
            let focused = active.handles.iter().position(|h| h.is_focused(window));
            if active.focused.replace(focused) != focused
                && let Some(row) = focused.and_then(|i| control_row(surface, editing, i))
            {
                active.scroll.scroll_to_item(row);
            }
            let mut body = div()
                .id("workspace-controls")
                .max_h(px(available.clamp(62., 320.)))
                .overflow_y_scroll()
                .track_scroll(&active.scroll)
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
                if editing {
                    break;
                }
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
                            .accessibility_id(format!("workspace-{}", command.id()))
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
                                Rc::ptr_eq(&expected, &a.mount) && a.current(view, cx)
                            }) && view.command_owner() == owner
                                && !view.modal_open()
                                && !view.choosing
                            {
                                view.execute_command(command, owner, window, cx);
                            }
                        },
                    )
                    .when_some(self.workspace_shortcut(command), |v, keys| {
                        v.aria_description(keys)
                    })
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
            if let Origin::Host(host) = &active.origin {
                body = host.controls(body, active, self, cx);
            }
            bar = bar.child(body);
        }
        Some(bar)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tab_reveals_the_live_button_even_when_labels_take_the_first_rows() {
        let mut surface = Surface {
            commands: vec![Command::TogglePause, Command::ToggleMute],
            left: true,
            content: true,
            position: Some(0),
            duration: Some(0),
            tools: false,
            gap: 5.,
        };
        assert_eq!(control_row(&surface, false, 0), None);
        assert_eq!(control_row(&surface, false, 1), Some(2));
        assert_eq!(control_row(&surface, false, 3), Some(4));
        surface.duration = Some(1);
        assert_eq!(control_row(&surface, false, 2), Some(4));
        assert_eq!(control_row(&surface, true, 1), None);
        assert_eq!(control_row(&surface, true, 3), Some(0));
        assert_eq!(control_row(&surface, true, 11), Some(8));
    }
}
