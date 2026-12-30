use super::{Button, Context, Desktop, Format, Panel, TimeMarker, Window};
use crate::ui::{
    controls::{time_label, timeline::rail::marker_color},
    kit::{
        Appearance,
        button::{ButtonSize, ButtonStyle, ButtonVariant, style_button},
        command_button, ellipsis_text,
        icons::{self, Glyph, IconSize},
        list::active_accent_bar,
        modal::modal_backdrop,
        surface::{BadgeTone, badge, badge_pill},
    },
};
use gpui::{
    AccessibleAction, Div, FontWeight, MouseButton, Role, SharedString, Stateful, div, prelude::*,
    px, relative, rgba,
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

fn timestamp_ms(position_ms: u64) -> String {
    let time = Duration::from_millis(position_ms);
    format!("{}.{:03}", time_label(time), time.subsec_millis())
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

    fn button_style(&self, action: Button, enabled: bool) -> ButtonStyle {
        match action {
            Button::Jump | Button::Retry => {
                ButtonStyle::new(ButtonVariant::Primary, ButtonSize::Sm).disabled(!enabled)
            }
            Button::Discard => {
                ButtonStyle::new(ButtonVariant::Danger, ButtonSize::Sm).disabled(!enabled)
            }
            Button::Scope => ButtonStyle::new(ButtonVariant::Chip, ButtonSize::Sm)
                .selected(self.all)
                .disabled(!enabled),
            Button::Format => ButtonStyle::new(ButtonVariant::Chip, ButtonSize::Sm)
                .selected(self.format == Format::Ffmetadata)
                .disabled(!enabled),
            Button::Previous | Button::Next | Button::Copy | Button::Save | Button::Close => {
                ButtonStyle::new(ButtonVariant::Secondary, ButtonSize::Sm).disabled(!enabled)
            }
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
        let t = a.tokens();
        let mut list = div()
            .id(&panel.document)
            .track_focus(&panel.document)
            .role(Role::ListBox)
            .accessibility_id("marker-list")
            .aria_label(a.label("时间标记", "Time markers"))
            .w_full()
            .p(t.sp_1)
            .flex()
            .flex_col()
            .gap(px(2.))
            .rounded(t.r_md)
            .bg(t.bg)
            .border_1()
            .border_color(t.line)
            .focus_visible(move |v| v.border_color(t.accent))
            .min_h(px((f32::from(t.row_h) + 8.).max(36.)));
        let Some(items) = self.timeline.notes.items.as_ref() else {
            return list;
        };
        let marks = items.items();
        let Some(index) = marks
            .iter()
            .position(|m| panel.selected.as_ref() == Some(&m.id))
        else {
            return list.child(
                div()
                    .w_full()
                    .px(t.sp_3)
                    .py(t.sp_3)
                    .flex()
                    .items_center()
                    .justify_center()
                    .gap(t.sp_2)
                    .text_size(t.text_sm)
                    .text_color(t.text_dim)
                    .child(icons::render(
                        Glyph::Bookmark,
                        IconSize::Sm,
                        t.text_faint,
                        t,
                    ))
                    .child(a.label("暂无标记", "No markers")),
            );
        };
        let start = index.saturating_sub(1).min(marks.len().saturating_sub(3));
        for (ordinal, mark) in marks.iter().enumerate().skip(start).take(3) {
            let mut text = description(a, mark, ordinal, marks.len());
            let outside = ordinal >= items.playable().len();
            if outside {
                text.push_str(a.label(
                    " · 超出当前时长，仅可导出",
                    " · Outside playback duration, export only",
                ));
            }
            let selected = ordinal == index;
            let id = SharedString::from(format!("marker-item-{}", mark.id));
            let dot_color = marker_color(mark.color, t);
            let stamp = timestamp_ms(mark.position_ms);
            let trimmed = mark.label.trim().replace(['\n', '\t'], " ");
            let label_text = if trimmed.is_empty() {
                format!("{} {}", a.label("标记", "Marker"), ordinal + 1)
            } else {
                trimmed
            };
            let has_custom_label = !mark.label.trim().is_empty();

            let mut option = div()
                .id(id.clone())
                .accessibility_id(id)
                .role(Role::ListBoxOption)
                .aria_label(text)
                .aria_selected(selected)
                .aria_position_in_set(ordinal)
                .aria_size_of_set(marks.len())
                .when(selected && panel.document.is_focused(window), |v| {
                    v.aria_active_descendant()
                })
                .relative()
                .w_full()
                .min_h(t.row_h)
                .px(px(10.))
                .py(px(4.))
                .flex()
                .items_center()
                .gap(t.sp_2)
                .rounded(t.r_sm)
                .border_1()
                .border_color(rgba(0))
                .when(selected, |v| {
                    v.bg(t.selected)
                        .text_color(t.text)
                        .child(active_accent_bar(t))
                })
                .when(!selected, |v| v.text_color(t.text_muted))
                .child(
                    div()
                        .size(px(6.))
                        .flex_none()
                        .rounded(t.r_pill)
                        .bg(dot_color),
                )
                .child(
                    div()
                        .flex_none()
                        .px(px(5.))
                        .py(px(1.))
                        .rounded(t.r_xs)
                        .bg(if selected { t.bg } else { t.surface })
                        .border_1()
                        .border_color(if selected { t.accent } else { t.line })
                        .font_family(t.font_mono)
                        .text_size(t.text_xs)
                        .text_color(if selected { t.accent } else { t.text_muted })
                        .whitespace_nowrap()
                        .child(stamp),
                )
                .child(
                    ellipsis_text(label_text)
                        .flex_1()
                        .text_size(t.text_md)
                        .text_color(if selected {
                            t.text
                        } else if has_custom_label {
                            t.text_muted
                        } else {
                            t.text_dim
                        }),
                )
                .when(outside, |v| {
                    v.child(badge(
                        a.label("仅导出", "Export only"),
                        BadgeTone::Danger,
                        t,
                    ))
                })
                .child(
                    div()
                        .flex_none()
                        .font_family(t.font_mono)
                        .text_size(t.text_xs)
                        .text_color(t.text_faint)
                        .whitespace_nowrap()
                        .child(format!("{} / {}", ordinal + 1, marks.len())),
                );
            if !panel.busy {
                let pointer = panel.token.clone();
                let token = pointer.clone();
                let click = mark.id.clone();
                let id = click.clone();
                let weak = cx.weak_entity();
                option = option
                    .cursor_pointer()
                    .when(!selected, |v| v.hover(move |s| s.bg(t.hover)))
                    .on_click(cx.listener(move |view, _, window, cx| {
                        view.choose_marker(&pointer, &click, window, cx);
                    }))
                    .on_a11y_action(AccessibleAction::Click, move |_, window, cx| {
                        let _ =
                            weak.update(cx, |view, cx| view.choose_marker(&token, &id, window, cx));
                    });
            } else {
                option = option
                    .opacity(0.55)
                    .a11y_synthetic_children(|tree| tree.parent_node().set_disabled());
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
        let t = a.tokens();
        let title = a.label("时间标记与导出", "Time markers and export");
        let has_draft = self.timeline.notes.draft.is_some();

        let count_pill = if has_draft {
            badge(a.label("待核对", "Pending"), BadgeTone::Accent, t)
        } else if let Some(items) = self.timeline.notes.items.as_ref() {
            let total = items.items().len();
            let text = if let Some(idx) = panel
                .selected
                .as_deref()
                .and_then(|id| items.items().iter().position(|m| m.id == id))
            {
                format!("{} / {total}", idx + 1)
            } else {
                format!("{total}")
            };
            badge_pill(text, total > 0, t)
        } else {
            badge(a.label("读取中", "Loading"), BadgeTone::Muted, t)
        };

        let header = div()
            .w_full()
            .min_h(px((f32::from(t.control_h_md) + 12.).max(38.)))
            .flex_none()
            .px(px(14.))
            .py(t.sp_2)
            .flex()
            .items_center()
            .justify_between()
            .gap(t.sp_2)
            .bg(t.bg)
            .border_b_1()
            .border_color(t.line)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap(t.sp_2)
                    .child(div().size(px(6.)).flex_none().bg(t.accent))
                    .child(icons::render(Glyph::Bookmark, IconSize::Sm, t.accent, t))
                    .child(
                        ellipsis_text(title)
                            .flex_1()
                            .font_weight(FontWeight::MEDIUM)
                            .text_size(t.text_lg)
                            .text_color(t.text),
                    ),
            )
            .child(count_pill);

        let mut actions = div()
            .w_full()
            .flex_none()
            .px(px(14.))
            .py(px(10.))
            .bg(t.bg)
            .border_t_1()
            .border_color(t.line)
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(6.));
        for (action, focus) in &panel.buttons {
            let action = *action;
            let (id, label) = panel.label(action, a);
            let enabled = panel.allows(action, self.timeline.notes.items.as_deref());
            let style = panel.button_style(action, enabled);
            let base = if enabled {
                let origin = focus.clone();
                command_button(id, label, focus, cx, move |view, window, cx| {
                    if view.timeline.notes.panel.as_ref().is_some_and(|p| {
                        p.buttons.iter().any(|(b, f)| *b == action && *f == origin)
                    }) {
                        view.marker_panel_action(action, window, cx);
                    }
                })
            } else {
                div()
                    .id(focus)
                    .role(Role::Button)
                    .accessibility_id(id)
                    .aria_label(label)
                    .a11y_synthetic_children(|tree| tree.parent_node().set_disabled())
            };
            let icon_color = match style.variant {
                ButtonVariant::Primary => t.on_accent,
                ButtonVariant::Danger => t.danger,
                _ if style.selected => t.text,
                _ => t.text_muted,
            };
            let leading = match action {
                Button::Previous => Some(Glyph::Prev),
                Button::Jump => Some(Glyph::Play),
                Button::Retry => Some(Glyph::Refresh),
                _ => None,
            };
            let trailing = match action {
                Button::Next => Some(Glyph::Next),
                _ => None,
            };
            let styled = style_button(base, style, t)
                .when(action == Button::Scope, |v| {
                    v.aria_toggled(panel.all.into())
                })
                .when(action == Button::Format, |v| v.font_family(t.font_mono))
                .when_some(leading, |v, glyph| {
                    v.child(icons::render(glyph, IconSize::Sm, icon_color, t))
                })
                .child(label)
                .when_some(trailing, |v, glyph| {
                    v.child(icons::render(glyph, IconSize::Sm, icon_color, t))
                });
            actions = actions.child(styled);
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
                format!(
                    "{stamp} · {}",
                    a.label(
                        "上方是最新标记。追加会保留同刻的每一枚。关闭面板后仍可重试，换片后清除。",
                        "Latest markers above. Adding keeps every mark at this time. Close keeps this edit until you change media.",
                    )
                )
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

        let status_strip = div()
            .id("marker-status")
            .role(Role::Status)
            .aria_label(status.to_owned())
            .w_full()
            .flex_none()
            .px(px(14.))
            .py(t.sp_2)
            .bg(if has_draft { t.accent_tint } else { t.bg })
            .border_t_1()
            .border_color(if has_draft { t.accent } else { t.line })
            .flex()
            .items_center()
            .gap(t.sp_2)
            .child(
                div()
                    .size(px(6.))
                    .flex_none()
                    .bg(if has_draft { t.accent } else { t.text_dim }),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(t.text_sm)
                    .text_color(if has_draft { t.text } else { t.text_muted })
                    .child(status.to_owned()),
            );

        let body = div()
            .id("marker-body")
            .w_full()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .p(px(14.))
            .flex()
            .flex_col()
            .gap(t.sp_2)
            .child(self.marker_list(panel, window, cx));

        let card = div()
            .id("marker-card")
            .role(Role::Dialog)
            .a11y_synthetic_children(|tree| tree.parent_node().set_modal())
            .accessibility_id("marker-dialog")
            .aria_label(title)
            .max_h(relative(0.92))
            .max_w(relative(0.96))
            .w(px(480.))
            .flex()
            .flex_col()
            .rounded(t.r_lg)
            .bg(t.surface)
            .text_color(t.text)
            .text_size(t.text_md)
            .border_1()
            .border_color(if has_draft { t.accent } else { t.line_strong })
            .shadow(t.elevation_shadow())
            .overflow_hidden()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .child(header)
            .child(body)
            .child(status_strip)
            .child(actions);

        Some(modal_backdrop("marker-backdrop", px(0.), t).child(card))
    }
}
