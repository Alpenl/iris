use super::{Button, Context, Desktop, Format, Panel, TimeMarker, Window};
use crate::ui::{
    controls::time_label,
    kit::{Appearance, command_button},
};
use gpui::{
    AccessibleAction, Div, Role, SharedString, Stateful, div, prelude::*, px, relative, rgb, rgba,
};
use iris_base::rt::CancelToken;
use std::time::Duration;

fn description(a: Appearance, item: &TimeMarker, index: usize, count: usize) -> String {
    let time = Duration::from_millis(item.position_ms);
    let mut text = format!(
        "{} {} / {} · {}.{:03}",
        a.label("标记", "Marker"),
        index + 1,
        count,
        time_label(time),
        time.subsec_millis(),
    );
    if !item.label.trim().is_empty() {
        text.push_str(" · ");
        text.push_str(&item.label.trim().replace(['\n', '\t'], " "));
    }
    text
}

impl Panel {
    fn label(&self, action: Button, a: Appearance) -> (&'static str, &'static str) {
        match action {
            Button::Previous => ("marker-previous", a.label("上一枚", "Previous")),
            Button::Next => ("marker-next", a.label("下一枚", "Next")),
            Button::Jump => ("marker-jump", a.label("跳转", "Jump")),
            Button::Scope => (
                "marker-all",
                if self.all {
                    a.label("范围 · 全部与章节", "Scope · All + chapters")
                } else {
                    a.label("范围 · 选中标记", "Scope · Selected")
                },
            ),
            Button::Format => (
                "marker-format",
                match self.format {
                    Format::Markdown => "Markdown",
                    Format::Ffmetadata => "FFmetadata",
                },
            ),
            Button::Copy => ("marker-copy", a.label("复制", "Copy")),
            Button::Save => ("marker-save", a.label("另存为…", "Save as…")),
            Button::Retry => ("marker-retry", a.label("追加原标记", "Add pending marker")),
            Button::Discard => (
                "marker-discard",
                a.label("放弃本次标记", "Discard pending marker"),
            ),
            Button::Close => ("marker-close", a.label("关闭", "Close")),
        }
    }
}

impl Desktop {
    fn choose_marker(
        &mut self,
        token: &CancelToken,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.marker_panel_owns(token)
            || !self.can_open_markers()
            || !window.is_window_active()
            || self
                .timeline_notes()
                .is_none_or(|items| !items.items().iter().any(|m| m.id == id))
        {
            return;
        }
        if let Some(panel) = &mut self.timeline.notes.panel
            && !panel.busy
        {
            panel.selected = Some(id.to_owned());
            panel.status = "";
            window.focus(&panel.document, cx);
            panel.rebind(window, cx);
        }
    }

    /// At most the current mark and its two immediate neighbors are mounted.
    /// A click or an accessibility action names a mark, never the row index.
    fn marker_list(&self, panel: &Panel, window: &Window, cx: &Context<Self>) -> Stateful<Div> {
        let a = self.appearance;
        let p = a.colors();
        let mut list = div()
            .id(&panel.document)
            .track_focus(&panel.document)
            .role(Role::ListBox)
            .accessibility_id("marker-list")
            .aria_label(a.label("时间标记", "Time markers"))
            .border_1()
            .border_color(rgb(p.line))
            .focus_visible(|v| v.border_color(rgb(p.accent)))
            .min_h(px(a.metrics().row))
            .bg(rgb(p.window));
        let Some(items) = self.timeline.notes.items.as_ref() else {
            return list;
        };
        let marks = items.items();
        let Some(index) = marks
            .iter()
            .position(|m| panel.selected.as_ref() == Some(&m.id))
        else {
            return list.child(a.label("暂无标记", "No markers"));
        };
        let start = index.saturating_sub(1).min(marks.len().saturating_sub(3));
        for (ordinal, mark) in marks.iter().enumerate().skip(start).take(3) {
            let mut text = description(a, mark, ordinal, marks.len());
            if ordinal >= items.playable().len() {
                text.push_str(a.label(
                    " · 超出当前时长，仅可导出",
                    " · Outside playback duration, export only",
                ));
            }
            let selected = ordinal == index;
            let id = SharedString::from(format!("marker-item-{}", mark.id));
            let mut option = div()
                .id(id.clone())
                .accessibility_id(id)
                .role(Role::ListBoxOption)
                .aria_label(text.clone())
                .aria_selected(selected)
                .aria_position_in_set(ordinal)
                .aria_size_of_set(marks.len())
                .when(selected && panel.document.is_focused(window), |v| {
                    v.aria_active_descendant()
                })
                .h(px(a.metrics().row))
                .px(px(8.))
                .flex()
                .items_center()
                .when(selected, |v| {
                    v.bg(rgb(p.selected))
                        .border_l_2()
                        .border_color(rgb(p.accent))
                })
                .child(div().truncate().child(text));
            if !panel.busy {
                let pointer = panel.token.clone();
                let token = pointer.clone();
                let click = mark.id.clone();
                let id = click.clone();
                let weak = cx.weak_entity();
                option = option
                    .cursor_pointer()
                    .hover(|v| v.bg(rgb(p.hover)))
                    .on_click(cx.listener(move |view, _, window, cx| {
                        view.choose_marker(&pointer, &click, window, cx);
                    }))
                    .on_a11y_action(AccessibleAction::Click, move |_, window, cx| {
                        let _ =
                            weak.update(cx, |view, cx| view.choose_marker(&token, &id, window, cx));
                    });
            } else {
                option = option.a11y_synthetic_children(|tree| tree.parent_node().set_disabled());
            }
            list = list.child(option);
        }
        list
    }

    pub(in crate::ui) fn marker_panel_overlay(
        &self,
        window: &Window,
        cx: &Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        let panel = self.timeline.notes.panel.as_ref()?;
        let a = self.appearance;
        let p = a.colors();
        let title = a.label("时间标记与导出", "Time markers and export");
        let mut actions = div().flex().flex_wrap().gap(px(6.));
        for (action, focus) in &panel.buttons {
            let action = *action;
            let (id, label) = panel.label(action, a);
            let enabled = panel.allows(action, self.timeline.notes.items.as_deref());
            let control = if enabled {
                let origin = focus.clone();
                command_button(id, label, focus, cx, move |view, window, cx| {
                    if view.timeline.notes.panel.as_ref().is_some_and(|p| {
                        p.buttons.iter().any(|(b, f)| *b == action && *f == origin)
                    }) {
                        view.marker_panel_action(action, window, cx);
                    }
                })
                .cursor_pointer()
                .hover(|v| v.bg(rgb(p.hover)))
                .focus_visible(|v| v.border_color(rgb(p.accent)))
            } else {
                div()
                    .id(focus)
                    .role(Role::Button)
                    .accessibility_id(id)
                    .aria_label(label)
                    .a11y_synthetic_children(|tree| tree.parent_node().set_disabled())
                    .text_color(rgb(p.dim))
            };
            actions = actions.child(
                control
                    .when(action == Button::Scope, |v| {
                        v.aria_toggled(panel.all.into())
                    })
                    .px(px(8.))
                    .py(px(4.))
                    .border_1()
                    .border_color(rgb(p.line))
                    .child(label),
            );
        }
        let draft;
        let status = if !panel.status.is_empty() {
            panel.status
        } else if let Some(held) = &self.timeline.notes.draft {
            let time = held.position();
            let stamp = format!("{}.{:03}", time_label(time), time.subsec_millis());
            let full = self
                .timeline
                .notes
                .items
                .as_ref()
                .is_some_and(|items| items.items().len() >= iris_app::resume::Markers::LIMIT);
            draft = if full {
                format!(
                    "{stamp} · {}",
                    a.label(
                        "标记数量已满，暂时无法追加。关闭保留本次操作。",
                        "Marker limit reached. Close to keep this pending edit."
                    )
                )
            } else {
                format!("{stamp} · {}", a.label(
                    "上方是最新标记。追加会保留同刻的每一枚。关闭面板后仍可重试，换片后清除。",
                    "Latest markers above. Adding keeps every mark at this time. Close keeps this edit until you change media.",
                ))
            };
            &draft
        } else if panel.selected.is_some() {
            a.label(
                "↑ ↓ 逐枚选择，回车跳转。导出包含媒体摘要。",
                "↑ ↓ select a marker. Enter jumps. Exports include the media digest.",
            )
        } else if !panel.chapters.is_empty() {
            a.label(
                "可导出本片章节和媒体摘要。",
                "Export chapters and the media digest.",
            )
        } else {
            a.label(
                "请先在播放位置添加时间标记。",
                "Add a marker at the playhead first.",
            )
        };
        let card = div()
            .id("marker-card")
            .role(Role::Dialog)
            .a11y_synthetic_children(|tree| tree.parent_node().set_modal())
            .accessibility_id("marker-dialog")
            .aria_label(title)
            .max_h(relative(0.96))
            .max_w(relative(0.96))
            .w(px(456.))
            .overflow_y_scroll()
            .p(px(12.))
            .bg(rgb(p.panel))
            .text_color(rgb(p.text))
            .text_size(px(a.metrics().text))
            .border_1()
            .border_color(rgb(p.line))
            .child(div().pb(px(8.)).child(title))
            .child(self.marker_list(panel, window, cx))
            .child(
                div()
                    .id("marker-status")
                    .role(Role::Status)
                    .aria_label(status.to_owned())
                    .py(px(6.))
                    .text_size(px(a.metrics().small))
                    .text_color(rgb(p.muted))
                    .child(status.to_owned()),
            )
            .child(actions);
        Some(
            div()
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .occlude()
                .bg(rgba(p.scrim))
                .child(card),
        )
    }
}
