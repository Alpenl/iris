//! The host labels and dispatches every visible action, including keyboard
//! and accessibility clicks. A recycled button cannot target the next load.
use super::{Active, Desktop, Origin, Surface};
use crate::ui::{
    kit::{
        Appearance, BadgeTone, BannerTone, Glyph, IconSize, ThemeTokens, badge, ellipsis_text,
        hbetween, hstack, icons, status_banner,
    },
    semantic_control::{
        ControlSource, SemanticControlDescriptor, render_semantic_button, validate_semantic_control,
    },
};
use gpui::{
    AnyElement, Context, Div, ElementId, FontWeight, MouseButton, Pixels, Role, Stateful, Window,
    div, prelude::*, px,
};
use iris_app::{Phase, shortcuts::Command};
use std::{rc::Rc, time::Duration};

pub(in crate::ui::workspaces) fn disabled_workspace_row(
    id: impl Into<ElementId>,
    a11y_id: impl Into<gpui::SharedString>,
    aria_label: impl Into<gpui::SharedString>,
    caption: &str,
    text_size: Pixels,
    trailing: AnyElement,
    t: ThemeTokens,
) -> Stateful<Div> {
    div()
        .id(id)
        .accessibility_id(a11y_id)
        .role(Role::Button)
        .aria_label(aria_label)
        .a11y_synthetic_children(|tree| tree.parent_node().set_disabled())
        .w_full()
        .flex_none()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(6.))
        .min_h(t.control_h_sm)
        .px(px(10.))
        .py(px(4.))
        .rounded(t.r_sm)
        .bg(t.bg)
        .border_1()
        .border_color(t.line)
        .opacity(0.6)
        .text_size(text_size)
        .text_color(t.text_dim)
        .child(ellipsis_text(caption).flex_1())
        .child(trailing)
}

impl Active {
    pub(in crate::ui::workspaces) fn build_semantic_row<L: Into<String>>(
        &self,
        (control_id, label, shortcut): (String, L, Option<String>),
        handle_index: usize,
        a: Appearance,
        cx: &Context<Desktop>,
        on_activate: impl Fn(&mut Desktop, &mut Window, &mut Context<Desktop>) + Clone + 'static,
    ) -> Option<Stateful<Div>> {
        let (colors, t) = (a.colors(), a.tokens());
        let label = label.into();
        let mut descriptor = self.control_set.get(&control_id)?.clone();
        descriptor.label = label.clone();
        if let Some(keys) = shortcut {
            descriptor = descriptor.with_description(keys);
        }
        validate_semantic_control(&descriptor).ok()?;
        let (control_window, control_gen) = (
            self.control_set.window_id(),
            self.control_set.mount_generation(),
        );
        let dispatch_id = control_id.clone();
        Some(
            render_semantic_button(
                &descriptor,
                control_id,
                label,
                &self.handles[handle_index],
                colors,
                cx,
                move |view, window, cx| {
                    if view.workspace.active.as_ref().is_some_and(|a| {
                        a.control_set
                            .dispatch(control_window, control_gen, &dispatch_id, &[])
                            .is_ok()
                    }) {
                        on_activate(view, window, cx);
                    }
                },
            )
            .w_full()
            .min_h(t.control_h_sm)
            .px(px(10.))
            .py(px(4.))
            .rounded(t.r_sm)
            .text_size(t.text_sm),
        )
    }
}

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

fn command_glyph(command: Command, playing: bool) -> Glyph {
    match command {
        Command::TogglePause if playing => Glyph::Pause,
        Command::TogglePause => Glyph::Play,
        Command::OpenPrev | Command::PrevChapter | Command::FrameBack | Command::SeekBack => {
            Glyph::Prev
        }
        Command::OpenNext | Command::NextChapter | Command::FrameForward | Command::SeekForward => {
            Glyph::Next
        }
        Command::ToggleMute => Glyph::VolumeMute,
        Command::ToggleFullscreen => Glyph::Fullscreen,
        Command::CyclePlaybackMode => Glyph::Repeat,
        _ => Glyph::Sliders,
    }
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
        let t = appearance.tokens();
        let title = match &active.origin {
            _ if !live => appearance.label("预设已失效", "Preset unavailable"),
            Origin::Installed(plugin) => plugin.binding.registration().id(),
            Origin::Host(host) => host.title(appearance),
        };
        let (header_glyph, origin_badge) = match &active.origin {
            _ if !live => (
                Glyph::Layers,
                Some((appearance.label("失效", "Stale"), BadgeTone::Danger)),
            ),
            Origin::Installed(_) => (
                Glyph::Puzzle,
                Some((appearance.label("扩展", "Ext"), BadgeTone::Neutral)),
            ),
            Origin::Host(host) if host.editing() => (
                Glyph::Sliders,
                Some((appearance.label("草稿", "Draft"), BadgeTone::Accent)),
            ),
            Origin::Host(host) if host.is_personal() => (
                Glyph::Layers,
                Some((appearance.label("个人", "Custom"), BadgeTone::Accent)),
            ),
            Origin::Host(_) => (Glyph::Layers, None),
        };
        let surface = active.surface.as_ref();
        let mount = active.mount.clone();
        let control_window = active.control_set.window_id();
        let control_gen = active.control_set.mount_generation();
        let restore_descriptor = active
            .control_set
            .get("workspace-restore")
            .cloned()
            .map(|mut desc| {
                desc.label = appearance
                    .label("恢复此窗口原有设置", "Restore this window")
                    .to_owned();
                desc
            })
            .filter(|desc| validate_semantic_control(desc).is_ok())
            .unwrap_or_else(|| {
                SemanticControlDescriptor::new(
                    "workspace-restore",
                    appearance.label("恢复此窗口原有设置", "Restore this window"),
                    ControlSource::Declarative,
                    None,
                )
            });
        let restore = render_semantic_button(
            &restore_descriptor,
            "workspace-restore",
            appearance.label("恢复", "Restore"),
            &active.handles[0],
            colors,
            cx,
            move |view, window, cx| {
                if !view.modal_open()
                    && !view.choosing
                    && view.workspace.active.as_ref().is_some_and(|a| {
                        Rc::ptr_eq(&a.mount, &mount)
                            && a.control_set
                                .dispatch(control_window, control_gen, "workspace-restore", &[])
                                .is_ok()
                    })
                {
                    view.restore_workspace(window, cx);
                }
            },
        )
        .min_h(t.control_h_sm)
        .px(px(8.))
        .py(px(2.))
        .rounded(t.r_sm)
        .bg(t.surface_raised)
        .border_color(t.line_strong)
        .text_size(t.text_xs)
        .text_color(t.text_muted)
        .hover(move |s| s.bg(t.hover).border_color(t.accent).text_color(t.text))
        .active(move |s| s.bg(t.selected).text_color(t.text))
        .focus_visible(move |s| s.border_color(t.accent).text_color(t.text));
        let [width, height] = self.tools.room(window);
        let width = (width - 24.).clamp(156., 264.);
        let mut available = height - 166.;
        let align_left = surface.is_some_and(|s| s.left);
        let header = hbetween(6.)
            .w_full()
            .flex_none()
            .px(px(10.))
            .py(px(7.))
            .bg(t.bg)
            .border_b_1()
            .border_color(t.line)
            .child(
                hstack(6.)
                    .flex_1()
                    .min_w(px(0.))
                    .child(icons::render(
                        header_glyph,
                        IconSize::Sm,
                        if live { t.accent } else { t.danger },
                        t,
                    ))
                    .child(
                        ellipsis_text(title.to_owned())
                            .flex_1()
                            .text_size(t.text_md)
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(t.text),
                    )
                    .when_some(origin_badge, |row, (label, tone)| {
                        row.child(badge(label, tone, t))
                    }),
            )
            .child(restore);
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
            .when(align_left, |bar| bar.left(px(10.)))
            .when(!align_left, |bar| bar.right(px(10.)))
            .w(px(width))
            .flex()
            .flex_col()
            .overflow_hidden()
            .rounded(t.r_lg)
            .border_1()
            .border_color(t.line_strong)
            .bg(t.overlay)
            .shadow(t.elevation_shadow())
            .font_family(t.font_ui)
            .text_color(t.text)
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .on_scroll(|_, _, cx| cx.stop_propagation())
            .child(header);
        if !live {
            let issue = appearance.label(
                "来源、安装或权限已变化。点恢复返回默认界面。",
                "Source, installation or permission changed. Restore the default workspace.",
            );
            return Some(bar.child(div().w_full().p(px(8.)).child(status_banner(
                "workspace-unavailable",
                issue,
                BannerTone::Danger,
                t,
            ))));
        }
        let add_banner = |bar: Stateful<Div>, id, msg, tone| {
            bar.child(
                div()
                    .w_full()
                    .px(px(8.))
                    .pt(px(8.))
                    .child(status_banner(id, msg, tone, t)),
            )
        };
        if let Origin::Installed(plugin) = &active.origin
            && plugin.skipped
        {
            available -= 62.;
            let msg = if surface.is_some_and(|s| s.player_page.is_some()) {
                appearance.label(
                    "仅预览播放页。其他页面和工具未启用。",
                    "Player preview only. Other pages and tools are inactive.",
                )
            } else {
                appearance.label(
                    "不支持的布局和来源未启用。可随时恢复。",
                    "Unsupported settings or sources are inactive. Restore at any time.",
                )
            };
            bar = add_banner(bar, "workspace-unsupported", msg, BannerTone::Info);
        }
        if let Origin::Host(host) = &active.origin
            && let Some(status) = host.editor_status(appearance)
        {
            available -= 84.;
            bar = add_banner(bar, "workspace-draft", status, host.editor_banner_tone());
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
                .w_full()
                .max_h(px(available.clamp(68., 340.)))
                .overflow_y_scroll()
                .track_scroll(&active.scroll)
                .p(px(8.))
                .flex()
                .flex_col()
                .gap(px(surface.gap.max(4.)));
            if surface.content {
                let caption =
                    appearance.label("内容面板 · 未加载查看器", "Content panel · No viewer");
                body = body.child(
                    hstack(6.)
                        .w_full()
                        .flex_none()
                        .px(px(8.))
                        .py(px(6.))
                        .rounded(t.r_sm)
                        .bg(t.bg)
                        .border_1()
                        .border_color(t.line)
                        .child(icons::render(Glyph::Info, IconSize::Sm, t.text_dim, t))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .text_size(t.text_xs)
                                .text_color(t.text_muted)
                                .child(caption),
                        ),
                );
            }
            let owner = self.command_owner();
            let state = self.player.state();
            let playing = self.player.phase() == Phase::Playing;
            for i in 0..=surface.commands.len() {
                if editing {
                    break;
                }
                if surface.position == Some(i) || surface.duration == Some(i) {
                    let duration = state.duration.map_or_else(|| "—".to_string(), time_label);
                    let cell = |label: &'static str, value: String, fg| {
                        hstack(5.)
                            .child(
                                div()
                                    .text_size(t.text_xs)
                                    .text_color(t.text_dim)
                                    .child(label),
                            )
                            .child(
                                div()
                                    .font_family(t.font_mono)
                                    .text_size(t.text_xs)
                                    .text_color(fg)
                                    .child(value),
                            )
                    };
                    body = body.child(
                        hbetween(8.)
                            .w_full()
                            .flex_none()
                            .px(px(8.))
                            .py(px(5.))
                            .rounded(t.r_sm)
                            .bg(t.bg)
                            .border_1()
                            .border_color(t.line)
                            .when(surface.position == Some(i), |r| {
                                r.child(cell(
                                    appearance.label("位置", "Position"),
                                    time_label(state.position),
                                    t.text,
                                ))
                            })
                            .when(surface.duration == Some(i), |r| {
                                r.child(cell(
                                    appearance.label("时长", "Duration"),
                                    duration,
                                    t.text_muted,
                                ))
                            }),
                    );
                }
                let Some(&command) = surface.commands.get(i) else {
                    break;
                };
                let name = appearance.label(command.zh(), command.en());
                if !self.command_available(command, owner) {
                    let unavail = badge(
                        appearance.label("不可用", "Unavailable"),
                        BadgeTone::Muted,
                        t,
                    );
                    body = body.child(disabled_workspace_row(
                        ("workspace-disabled", i),
                        format!("workspace-{}", command.id()),
                        name,
                        name,
                        t.text_sm,
                        unavail.into_any_element(),
                        t,
                    ));
                    continue;
                }
                let expected = active.mount.clone();
                let Some(btn) =
                    active.build_semantic_row(
                        (
                            format!("workspace-{}", command.id()),
                            name,
                            self.workspace_shortcut(command),
                        ),
                        i + 1,
                        appearance,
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
                else {
                    continue;
                };
                let glyph = command_glyph(command, playing);
                body = body.child(
                    btn.bg(t.surface)
                        .border_color(t.line)
                        .text_color(t.text_muted)
                        .justify_between()
                        .hover(move |s| {
                            s.bg(t.hover).border_color(t.line_strong).text_color(t.text)
                        })
                        .active(move |s| s.bg(t.selected).text_color(t.text))
                        .focus_visible(move |s| s.border_color(t.accent).text_color(t.text))
                        .child(icons::render(glyph, IconSize::Sm, t.text_dim, t)),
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
            player_page: None,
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
