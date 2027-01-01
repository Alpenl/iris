use super::{Action, Active, Appearance, Desktop, Edit, Layout, Mounted, Reference, Source};
use crate::ui::{
    kit::{Glyph, IconSize, builtin_themes, icons, theme_swatch, toggle_indicator},
    semantic_control::{ControlSource, SemanticControlDescriptor},
    workspaces::presentation::disabled_workspace_row,
};
use gpui::{Context, Div, FontWeight, Stateful, prelude::*, px};
use iris_app::shortcuts::Command;

fn source_glyph(source: Source) -> Glyph {
    match source {
        Source::File => Glyph::AlignLeft,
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
            Source::File => a.label("选择本地文件", "Choose local file"),
            Source::Folder => a.label("选择本地文件夹", "Choose local folder"),
            Source::Webdav => a.label("浏览 WebDAV 来源", "Browse WebDAV"),
            Source::Hidden => a.label("隐藏", "Hidden"),
        }
    }

    fn reference_label(&self, a: Appearance) -> &'static str {
        match self.reference {
            Reference::Play => a.label("新建参考窗", "New reference window"),
            Reference::Preview => a.label("新建静音预览窗", "New silent preview"),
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
        let (id, zh, en) = match self {
            Self::Source => return ("source", layout.source_label(a).to_owned()),
            Self::Reference => return ("reference", layout.reference_label(a).to_owned()),
            Self::Edit => ("edit", "调整预设", "Edit preset"),
            Self::Next => ("next", "切换预设", "Cycle presets"),
            Self::Change(Edit::Side) if layout.left => {
                ("side", "控件位置 · 左侧", "Controls · Left")
            }
            Self::Change(Edit::Side) => ("side", "控件位置 · 右侧", "Controls · Right"),
            Self::Change(Edit::Clock) if layout.clock => ("clock", "时间 · 显示", "Time · Visible"),
            Self::Change(Edit::Clock) => ("clock", "时间 · 隐藏", "Time · Hidden"),
            Self::Change(Edit::Theme) => {
                let label = layout.theme().map_or_else(
                    || a.label("跟随本窗", "Use window theme"),
                    |theme| theme.theme_info().display_name(a.english()),
                );
                return ("theme", format!("{} · {label}", a.label("主题", "Theme")));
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
            Self::Import => ("import", "预览导入", "Preview import"),
            Self::Export => ("export", "导出草稿", "Export draft"),
            Self::Apply => ("apply", "保存并应用到本窗", "Save and apply in this window"),
            Self::Cancel => ("cancel", "取消编辑", "Cancel edit"),
            Self::Forget => (
                "forget",
                "从本窗移除个人预设并恢复",
                "Remove personal preset and restore",
            ),
            Self::CancelTransfer => ("cancel-transfer", "取消操作", "Cancel operation"),
        };
        (id, a.label(zh, en).to_owned())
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
        for (index, action) in actions.into_iter().enumerate() {
            let (id, label) = action.label(layout, a);
            let control_id = format!("workspace-{id}");
            if action == Action::Reference && !view.can_open_reference() {
                let reason = a.label(
                    "请从主窗口新建参考窗",
                    "Open a reference from the main window",
                );
                let icon = icons::render(
                    reference_glyph(layout.reference),
                    IconSize::Sm,
                    t.text_faint,
                    t,
                );
                body = body.child(disabled_workspace_row(
                    "workspace-no-reference",
                    "workspace-reference",
                    format!("{label} · {reason}"),
                    reason,
                    t.text_xs,
                    icon.into_any_element(),
                    t,
                ));
                continue;
            }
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
            let mount = active.mount.clone();
            let Some(button) = active.build_semantic_row(
                (control_id, label, shortcut),
                first + index,
                a,
                cx,
                move |view, window, cx| view.preset_action(&mount, owner, action, window, cx),
            ) else {
                continue;
            };
            let row = |b: Stateful<Div>,
                       bg: gpui::Rgba,
                       bd: gpui::Rgba,
                       fg: gpui::Rgba,
                       hbd: gpui::Rgba| {
                b.justify_between()
                    .bg(bg)
                    .border_color(bd)
                    .text_color(fg)
                    .hover(move |s| s.bg(t.hover).border_color(hbd).text_color(t.text))
                    .active(move |s| s.bg(t.selected).text_color(t.text))
                    .focus_visible(move |s| s.border_color(t.accent).text_color(t.text))
            };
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
                Action::Change(Edit::Theme) => {
                    let (win_rgb, acc_rgb, is_override) = swatch_preview;
                    let border = if is_override { t.accent } else { t.line };
                    row(button, t.surface, border, t.text, t.accent).child(theme_swatch(
                        win_rgb,
                        acc_rgb,
                        is_override,
                        t,
                    ))
                }
                Action::Change(Edit::Clock) => {
                    row(button, t.surface, t.line, t.text, t.line_strong).child(toggle_indicator(
                        layout.clock,
                        false,
                        t,
                    ))
                }
                _ => {
                    let mt = action == Action::Import
                        || (index == 0
                            && matches!(action, Action::Source | Action::Reference | Action::Edit));
                    let (bg, border, fg, hover_border) = match action {
                        Action::Cancel | Action::CancelTransfer => {
                            (t.bg, t.line_strong, t.text_muted, t.line_strong)
                        }
                        Action::Change(Edit::Side | Edit::Buttons) => {
                            (t.surface, t.line, t.text, t.line_strong)
                        }
                        Action::Change(Edit::Source | Edit::Reference)
                        | Action::Source
                        | Action::Reference => (t.surface, t.line, t.text_muted, t.line_strong),
                        Action::Import | Action::Export => {
                            (t.bg, t.line_strong, t.text_muted, t.accent)
                        }
                        Action::Edit | Action::Next => {
                            (t.surface_raised, t.line_strong, t.text_muted, t.accent)
                        }
                        _ => unreachable!(),
                    };
                    let icon = match action {
                        Action::Cancel | Action::CancelTransfer => Some((Glyph::Close, t.text_dim)),
                        Action::Change(Edit::Side) => Some((
                            if layout.left {
                                Glyph::PanelLeft
                            } else {
                                Glyph::PanelRight
                            },
                            t.accent,
                        )),
                        Action::Change(Edit::Buttons) | Action::Edit => {
                            Some((Glyph::Sliders, t.text_dim))
                        }
                        Action::Change(Edit::Source) | Action::Source => {
                            Some((source_glyph(layout.source), t.text_dim))
                        }
                        Action::Change(Edit::Reference) | Action::Reference => {
                            Some((reference_glyph(layout.reference), t.text_dim))
                        }
                        Action::Import => Some((Glyph::FolderOpen, t.text_dim)),
                        Action::Next => Some((Glyph::Layers, t.accent)),
                        Action::Export => None,
                        _ => unreachable!(),
                    };
                    row(
                        button.when(mt, |b| b.mt(px(4.))),
                        bg,
                        border,
                        fg,
                        hover_border,
                    )
                    .when_some(icon, |b, (g, col)| {
                        b.child(icons::render(g, IconSize::Sm, col, t))
                    })
                }
            };
            body = body.child(styled);
        }
        body
    }
}
