use super::{Action, Active, Appearance, Desktop, Edit, Layout, Mounted, Reference, Source};
use crate::ui::{
    kit::{
        Change, Glyph, IconSize, builtin_themes, ellipsis_text, icons, theme_swatch,
        toggle_indicator,
    },
    semantic_control::{
        ControlSource, SemanticControlDescriptor, render_semantic_button, validate_semantic_control,
    },
};
use gpui::{Context, Div, FontWeight, Role, Stateful, div, prelude::*, px};
use iris_app::shortcuts::Command;

fn source_glyph(source: Source) -> Glyph {
    match source {
        Source::File => Glyph::FilePath,
        Source::Folder => Glyph::FolderOpen,
        Source::Webdav => Glyph::Globe,
        Source::Hidden => Glyph::Close,
    }
}

fn reference_glyph(reference: Reference) -> Glyph {
    match reference {
        Reference::Play => Glyph::Layers,
        Reference::Preview => Glyph::Preview,
        Reference::Hidden => Glyph::Close,
    }
}

impl Layout {
    fn source_label(&self, a: Appearance) -> &'static str {
        match self.source {
            Source::File => a.label("选择本地文件…", "Choose local file…"),
            Source::Folder => a.label("选择本地文件夹…", "Choose local folder…"),
            Source::Webdav => a.label("浏览 WebDAV 来源…", "Browse WebDAV…"),
            Source::Hidden => a.label("隐藏", "Hidden"),
        }
    }

    fn reference_label(&self, a: Appearance) -> &'static str {
        match self.reference {
            Reference::Play => a.label("新建参考窗…", "New reference window…"),
            Reference::Preview => a.label("新建静音预览窗…", "New silent preview…"),
            Reference::Hidden => a.label("隐藏", "Hidden"),
        }
    }

    fn controls_label(&self, a: Appearance) -> String {
        self.buttons
            .iter()
            .map(|cmd| a.label(cmd.zh(), cmd.en()))
            .collect::<Vec<_>>()
            .join(" · ")
    }
}

impl Action {
    fn label(self, layout: &Layout, a: Appearance) -> (&'static str, String) {
        let (id, label) = match self {
            Self::Source => ("source", layout.source_label(a)),
            Self::Reference => ("reference", layout.reference_label(a)),
            Self::Edit => ("edit", a.label("调整预设…", "Edit preset…")),
            Self::Next => ("next", a.label("切换预设", "Cycle presets")),
            Self::Change(Edit::Side) => (
                "side",
                if layout.left {
                    a.label("控件位置 · 左侧", "Controls · Left")
                } else {
                    a.label("控件位置 · 右侧", "Controls · Right")
                },
            ),
            Self::Change(Edit::Clock) => (
                "clock",
                if layout.clock {
                    a.label("时间 · 显示", "Time · Visible")
                } else {
                    a.label("时间 · 隐藏", "Time · Hidden")
                },
            ),
            Self::Change(Edit::Theme) => {
                let label = layout.theme().map_or_else(
                    || a.label("跟随本窗", "Use window theme"),
                    |mut theme| {
                        if a.english() {
                            theme.apply(Change::Language);
                        }
                        theme.value(Change::Theme)
                    },
                );
                return ("theme", format!("{} · {label}", a.title(Change::Theme)));
            }
            Self::Change(Edit::Buttons) => {
                return (
                    "buttons",
                    format!(
                        "{} · {}",
                        a.label("切换按钮组", "Change buttons"),
                        layout.controls_label(a)
                    ),
                );
            }
            Self::Change(Edit::Source) => {
                return (
                    "source-choice",
                    format!("{} · {}", a.label("来源", "Source"), layout.source_label(a)),
                );
            }
            Self::Change(Edit::Reference) => {
                return (
                    "reference-choice",
                    format!(
                        "{} · {}",
                        a.label("双窗", "Second window"),
                        layout.reference_label(a)
                    ),
                );
            }
            Self::Import => ("import", a.label("预览导入…", "Preview import…")),
            Self::Export => ("export", a.label("导出草稿…", "Export draft…")),
            Self::Apply => (
                "apply",
                a.label("保存并应用到本窗", "Save and apply in this window"),
            ),
            Self::Cancel => ("cancel", a.label("取消编辑", "Cancel edit")),
            Self::Forget => (
                "forget",
                a.label(
                    "从本窗移除个人预设并恢复",
                    "Remove personal preset and restore",
                ),
            ),
            Self::CancelTransfer => ("cancel-transfer", a.label("取消操作", "Cancel operation")),
        };
        (id, label.to_owned())
    }
}

impl Mounted {
    pub(in crate::ui::workspaces) fn control_descriptors(
        &self,
        a: Appearance,
    ) -> Vec<SemanticControlDescriptor> {
        let layout = self
            .editor
            .as_ref()
            .map_or(&self.saved.layout, |editor| &editor.draft);
        self.actions()
            .into_iter()
            .map(|action| {
                let (id, label) = action.label(layout, a);
                SemanticControlDescriptor::new(
                    format!("workspace-{id}"),
                    label,
                    ControlSource::Declarative,
                    None,
                )
            })
            .collect()
    }

    pub(in crate::ui::workspaces) fn editor_status(&self, a: Appearance) -> Option<&'static str> {
        self.editor.as_ref().map(|editor| match editor.notice {
            Some(notice) => notice.label(a),
            None => a.label(
                "仅保存在本窗。导出后可在下次使用。导入内容需确认后应用。",
                "Saved in this window only. Export for later use. Review imports before applying.",
            ),
        })
    }

    pub(in crate::ui::workspaces) fn controls(
        &self,
        mut body: Stateful<Div>,
        active: &Active,
        view: &Desktop,
        cx: &Context<Desktop>,
    ) -> Stateful<Div> {
        let a = view.workspace_appearance(cx);
        let colors = a.colors();
        let t = a.tokens();
        let layout = self
            .editor
            .as_ref()
            .map_or(&self.saved.layout, |editor| &editor.draft);
        let swatch_preview = layout
            .theme
            .as_deref()
            .and_then(|id| builtin_themes().into_iter().find(|info| info.id == id))
            .map(|info| (info.window, info.accent, true))
            .unwrap_or_else(|| {
                let base = view.appearance.colors();
                (base.window, base.accent, false)
            });
        let actions = self.actions();
        let first = active.handles.len() - actions.len();
        let owner = view.command_owner();
        let control_window = active.control_set.window_id();
        let control_gen = active.control_set.mount_generation();
        for (index, action) in actions.into_iter().enumerate() {
            let (id, label) = action.label(layout, a);
            let control_id = format!("workspace-{id}");
            if action == Action::Reference && !view.can_open_reference() {
                let reason = a.label(
                    "请从主窗口新建参考窗",
                    "Open a reference from the main window",
                );
                body = body.child(
                    div()
                        .id("workspace-no-reference")
                        .accessibility_id("workspace-reference")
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
                        .role(Role::Button)
                        .aria_label(format!("{label} · {reason}"))
                        .a11y_synthetic_children(|tree| tree.parent_node().set_disabled())
                        .text_size(t.text_xs)
                        .text_color(t.text_dim)
                        .child(ellipsis_text(reason).flex_1())
                        .child(icons::render(
                            reference_glyph(layout.reference),
                            IconSize::Sm,
                            t.text_faint,
                            t,
                        )),
                );
                continue;
            }
            let Some(mut descriptor) = active.control_set.get(&control_id).cloned() else {
                continue;
            };
            descriptor.label = label.clone();
            let shortcut = match action {
                Action::Next => view.workspace_shortcut(Command::CyclePreset),
                Action::Source if layout.source == Source::File => {
                    view.workspace_shortcut(Command::OpenFile)
                }
                Action::Source if layout.source == Source::Folder => {
                    view.workspace_shortcut(Command::OpenFolder)
                }
                _ => None,
            };
            if let Some(keys) = shortcut {
                descriptor = descriptor.with_description(keys);
            }
            if validate_semantic_control(&descriptor).is_err() {
                continue;
            }
            let mount = active.mount.clone();
            let dispatch_id = control_id.clone();
            let button = render_semantic_button(
                &descriptor,
                control_id,
                label,
                &active.handles[first + index],
                colors,
                cx,
                move |view, window, cx| {
                    if view.workspace.active.as_ref().is_some_and(|a| {
                        a.control_set
                            .dispatch(control_window, control_gen, &dispatch_id, &[])
                            .is_ok()
                    }) {
                        view.preset_action(&mount, owner, action, window, cx);
                    }
                },
            )
            .w_full()
            .min_h(t.control_h_sm)
            .px(px(10.))
            .py(px(4.))
            .rounded(t.r_sm)
            .text_size(t.text_sm);
            let styled = match action {
                Action::Apply => button
                    .mt(px(4.))
                    .justify_between()
                    .bg(t.accent)
                    .border_color(t.accent)
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(t.on_accent)
                    .hover(move |s| {
                        s.bg(t.accent_hover)
                            .border_color(t.accent_hover)
                            .text_color(t.on_accent)
                    })
                    .active(|s| s.opacity(0.85))
                    .focus_visible(move |s| s.border_color(t.text).text_color(t.on_accent))
                    .child(icons::render(Glyph::Check, IconSize::Sm, t.on_accent, t)),
                Action::Forget => button
                    .group("workspace-forget")
                    .justify_between()
                    .bg(t.danger_tint)
                    .border_color(t.danger)
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(t.danger)
                    .hover(move |s| s.bg(t.danger).border_color(t.danger).text_color(t.bg))
                    .active(|s| s.opacity(0.85))
                    .focus_visible(move |s| s.border_color(t.text))
                    .child(
                        icons::render(Glyph::Restore, IconSize::Sm, t.danger, t)
                            .group_hover("workspace-forget", move |s| s.text_color(t.bg)),
                    ),
                Action::Cancel | Action::CancelTransfer => button
                    .justify_between()
                    .bg(t.bg)
                    .border_color(t.line_strong)
                    .text_color(t.text_muted)
                    .hover(move |s| s.bg(t.hover).border_color(t.line_strong).text_color(t.text))
                    .active(move |s| s.bg(t.selected).text_color(t.text))
                    .focus_visible(move |s| s.border_color(t.accent).text_color(t.text))
                    .child(icons::render(Glyph::Close, IconSize::Sm, t.text_dim, t)),
                Action::Change(Edit::Theme) => {
                    let (win_rgb, acc_rgb, is_override) = swatch_preview;
                    button
                        .justify_between()
                        .bg(t.surface)
                        .border_color(if is_override { t.accent } else { t.line })
                        .text_color(t.text)
                        .hover(move |s| s.bg(t.hover).border_color(t.accent).text_color(t.text))
                        .active(move |s| s.bg(t.selected).text_color(t.text))
                        .focus_visible(move |s| s.border_color(t.accent).text_color(t.text))
                        .child(theme_swatch(win_rgb, acc_rgb, is_override, t))
                }
                Action::Change(Edit::Clock) => button
                    .justify_between()
                    .bg(t.surface)
                    .border_color(t.line)
                    .text_color(t.text)
                    .hover(move |s| s.bg(t.hover).border_color(t.line_strong).text_color(t.text))
                    .active(move |s| s.bg(t.selected).text_color(t.text))
                    .focus_visible(move |s| s.border_color(t.accent).text_color(t.text))
                    .child(toggle_indicator(layout.clock, false, t)),
                Action::Change(Edit::Side) => button
                    .justify_between()
                    .bg(t.surface)
                    .border_color(t.line)
                    .text_color(t.text)
                    .hover(move |s| s.bg(t.hover).border_color(t.line_strong).text_color(t.text))
                    .active(move |s| s.bg(t.selected).text_color(t.text))
                    .focus_visible(move |s| s.border_color(t.accent).text_color(t.text))
                    .child(icons::render(
                        if layout.left {
                            Glyph::PanelLeft
                        } else {
                            Glyph::PanelRight
                        },
                        IconSize::Sm,
                        t.accent,
                        t,
                    )),
                Action::Change(Edit::Buttons) => button
                    .justify_between()
                    .bg(t.surface)
                    .border_color(t.line)
                    .text_color(t.text)
                    .hover(move |s| s.bg(t.hover).border_color(t.line_strong).text_color(t.text))
                    .active(move |s| s.bg(t.selected).text_color(t.text))
                    .focus_visible(move |s| s.border_color(t.accent).text_color(t.text))
                    .child(icons::render(Glyph::Sliders, IconSize::Sm, t.text_dim, t)),
                Action::Change(Edit::Source) | Action::Source => button
                    .when(action == Action::Source && index == 0, |b| b.mt(px(4.)))
                    .justify_between()
                    .bg(t.surface)
                    .border_color(t.line)
                    .text_color(t.text_muted)
                    .hover(move |s| s.bg(t.hover).border_color(t.line_strong).text_color(t.text))
                    .active(move |s| s.bg(t.selected).text_color(t.text))
                    .focus_visible(move |s| s.border_color(t.accent).text_color(t.text))
                    .child(icons::render(
                        source_glyph(layout.source),
                        IconSize::Sm,
                        t.text_dim,
                        t,
                    )),
                Action::Change(Edit::Reference) | Action::Reference => button
                    .when(action == Action::Reference && index == 0, |b| b.mt(px(4.)))
                    .justify_between()
                    .bg(t.surface)
                    .border_color(t.line)
                    .text_color(t.text_muted)
                    .hover(move |s| s.bg(t.hover).border_color(t.line_strong).text_color(t.text))
                    .active(move |s| s.bg(t.selected).text_color(t.text))
                    .focus_visible(move |s| s.border_color(t.accent).text_color(t.text))
                    .child(icons::render(
                        reference_glyph(layout.reference),
                        IconSize::Sm,
                        t.text_dim,
                        t,
                    )),
                Action::Import => button
                    .mt(px(4.))
                    .justify_between()
                    .bg(t.bg)
                    .border_color(t.line_strong)
                    .text_color(t.text_muted)
                    .hover(move |s| s.bg(t.hover).border_color(t.accent).text_color(t.text))
                    .active(move |s| s.bg(t.selected).text_color(t.text))
                    .focus_visible(move |s| s.border_color(t.accent).text_color(t.text))
                    .child(icons::render(
                        Glyph::FolderOpen,
                        IconSize::Sm,
                        t.text_dim,
                        t,
                    )),
                Action::Export => button
                    .justify_between()
                    .bg(t.bg)
                    .border_color(t.line_strong)
                    .text_color(t.text_muted)
                    .hover(move |s| s.bg(t.hover).border_color(t.accent).text_color(t.text))
                    .active(move |s| s.bg(t.selected).text_color(t.text))
                    .focus_visible(move |s| s.border_color(t.accent).text_color(t.text))
                    .child(icons::render(Glyph::FilePath, IconSize::Sm, t.text_dim, t)),
                Action::Edit => button
                    .when(index == 0, |b| b.mt(px(4.)))
                    .justify_between()
                    .bg(t.surface_raised)
                    .border_color(t.line_strong)
                    .text_color(t.text_muted)
                    .hover(move |s| s.bg(t.hover).border_color(t.accent).text_color(t.text))
                    .active(move |s| s.bg(t.selected).text_color(t.text))
                    .focus_visible(move |s| s.border_color(t.accent).text_color(t.text))
                    .child(icons::render(Glyph::Sliders, IconSize::Sm, t.text_dim, t)),
                Action::Next => button
                    .justify_between()
                    .bg(t.surface_raised)
                    .border_color(t.line_strong)
                    .text_color(t.text_muted)
                    .hover(move |s| s.bg(t.hover).border_color(t.accent).text_color(t.text))
                    .active(move |s| s.bg(t.selected).text_color(t.text))
                    .focus_visible(move |s| s.border_color(t.accent).text_color(t.text))
                    .child(icons::render(Glyph::Layers, IconSize::Sm, t.accent, t)),
            };
            body = body.child(styled);
        }
        body
    }
}
