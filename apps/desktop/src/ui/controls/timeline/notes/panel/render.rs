use super::{Button, Context, Desktop, Format, Panel, TimeMarker, Window};
use crate::ui::{
    controls::{time_label_ms, timeline::rail::marker_color},
    kit::{
        Appearance,
        button::{ButtonSize, ButtonStyle, ButtonVariant, style_button},
        command_button, ellipsis_text, hbetween, hstack,
        icons::{self, Glyph, IconSize},
        modal::{modal_backdrop, modal_card},
        surface::{BadgeTone, badge, badge_pill},
        vstack,
    },
};
use gpui::{
    AccessibleAction, FontWeight, Role, SharedString, Stateful, div, prelude::*, px, relative, rgba,
};
use iris_base::rt::CancelToken;
use std::time::Duration;

fn description(a: Appearance, item: &TimeMarker, index: usize, count: usize) -> String {
    let stamp = time_label_ms(Duration::from_millis(item.position_ms));
    let mut text = format!(
        "{} {} / {} · {stamp}",
        a.label("标记", "Marker"),
        index + 1,
        count
    );
    if !item.label.trim().is_empty() {
        text.push_str(" · ");
        text.push_str(&item.label.trim().replace(['\n', '\t'], " "));
    }
    text
}

impl Panel {
    fn button_spec(
        &self,
        action: Button,
        enabled: bool,
        a: Appearance,
    ) -> (&'static str, &'static str, ButtonStyle, Option<Glyph>) {
        use ButtonVariant::{Chip, Danger, Primary, Secondary};
        let plain = |id, l| (id, l, Secondary, false, None);
        let (id, label, variant, selected, leading) = match action {
            Button::Previous => (
                "marker-previous",
                a.label("上一枚", "Previous"),
                Secondary,
                false,
                Some(Glyph::Prev),
            ),
            Button::Next => plain("marker-next", a.label("下一枚", "Next")),
            Button::Jump => (
                "marker-jump",
                a.label("跳转", "Jump"),
                Primary,
                false,
                Some(Glyph::Play),
            ),
            Button::Scope => {
                let l = if self.all {
                    a.label("范围 · 全部与章节", "Scope · All + chapters")
                } else {
                    a.label("范围 · 选中标记", "Scope · Selected")
                };
                ("marker-all", l, Chip, self.all, None)
            }
            Button::Format => {
                let md = self.format == Format::Markdown;
                (
                    "marker-format",
                    if md { "Markdown" } else { "FFmetadata" },
                    Chip,
                    !md,
                    None,
                )
            }
            Button::Copy => plain("marker-copy", a.label("复制", "Copy")),
            Button::Save => plain("marker-save", a.label("另存为", "Save as")),
            Button::Retry => (
                "marker-retry",
                a.label("追加原标记", "Add pending marker"),
                Primary,
                false,
                Some(Glyph::Refresh),
            ),
            Button::Discard => (
                "marker-discard",
                a.label("放弃本次标记", "Discard pending marker"),
                Danger,
                false,
                None,
            ),
            Button::Close => plain("marker-close", a.label("关闭", "Close")),
        };
        let st = ButtonStyle::new(variant, ButtonSize::Sm)
            .selected(selected)
            .disabled(!enabled);
        (id, label, st, leading)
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

    fn marker_list(
        &self,
        panel: &Panel,
        window: &Window,
        cx: &Context<Self>,
    ) -> Stateful<gpui::Div> {
        let a = self.appearance;
        let t = a.tokens();
        let mut list = vstack(2.)
            .id(&panel.document)
            .track_focus(&panel.document)
            .role(Role::ListBox)
            .accessibility_id("marker-list")
            .aria_label(a.label("时间标记", "Time markers"))
            .w_full()
            .p(t.sp_1)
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
            let empty = hstack(f32::from(t.sp_2))
                .w_full()
                .px(t.sp_3)
                .py(t.sp_3)
                .justify_center()
                .text_size(t.text_sm)
                .text_color(t.text_dim)
                .child(icons::render(
                    Glyph::Bookmark,
                    IconSize::Sm,
                    t.text_faint,
                    t,
                ))
                .child(a.label("暂无标记", "No markers"));
            return list.child(empty);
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
            let trimmed = mark.label.trim().replace(['\n', '\t'], " ");
            let has_custom = !mark.label.trim().is_empty();
            let label_text = if trimmed.is_empty() {
                format!("{} {}", a.label("标记", "Marker"), ordinal + 1)
            } else {
                trimmed
            };
            let stamp = div()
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
                .child(time_label_ms(Duration::from_millis(mark.position_ms)));
            let label_ink = if selected {
                t.text
            } else if has_custom {
                t.text_muted
            } else {
                t.text_dim
            };
            let ord_el = div()
                .flex_none()
                .font_family(t.font_mono)
                .text_size(t.text_xs)
                .text_color(t.text_faint)
                .whitespace_nowrap()
                .child(format!("{} / {}", ordinal + 1, marks.len()));
            let mut option = hstack(f32::from(t.sp_2))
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
                .rounded(t.r_sm)
                .border_1()
                .border_color(rgba(0))
                .when(selected, |v| v.bg(t.selected).text_color(t.text))
                .when(!selected, |v| v.text_color(t.text_muted))
                .child(
                    div()
                        .size(px(6.))
                        .flex_none()
                        .rounded(t.r_pill)
                        .bg(marker_color(mark.color, t)),
                )
                .child(stamp)
                .child(
                    ellipsis_text(label_text)
                        .flex_1()
                        .text_size(t.text_md)
                        .text_color(label_ink),
                )
                .when(outside, |v| {
                    v.child(badge(
                        a.label("仅导出", "Export only"),
                        BadgeTone::Danger,
                        t,
                    ))
                })
                .child(ord_el);
            if !panel.busy {
                let (p_tok, a_tok, click, aid, weak) = (
                    panel.token.clone(),
                    panel.token.clone(),
                    mark.id.clone(),
                    mark.id.clone(),
                    cx.weak_entity(),
                );
                option = option
                    .cursor_pointer()
                    .when(!selected, |v| v.hover(move |s| s.bg(t.hover)))
                    .on_click(
                        cx.listener(move |v, _, w, cx| v.choose_marker(&p_tok, &click, w, cx)),
                    )
                    .on_a11y_action(AccessibleAction::Click, move |_, w, cx| {
                        _ = weak.update(cx, |v, cx| v.choose_marker(&a_tok, &aid, w, cx));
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
            let text = panel
                .selected
                .as_deref()
                .and_then(|id| items.items().iter().position(|m| m.id == id))
                .map_or_else(|| total.to_string(), |idx| format!("{} / {total}", idx + 1));
            badge_pill(text, total > 0, t)
        } else {
            badge(a.label("读取中", "Loading"), BadgeTone::Muted, t)
        };

        let header = hbetween(f32::from(t.sp_2))
            .w_full()
            .min_h(px((f32::from(t.control_h_md) + 12.).max(38.)))
            .flex_none()
            .px(px(14.))
            .py(t.sp_2)
            .bg(t.bg)
            .border_b_1()
            .border_color(t.line)
            .child(
                hstack(f32::from(t.sp_2))
                    .flex_1()
                    .min_w_0()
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

        let mut actions = hstack(6.)
            .w_full()
            .flex_none()
            .flex_wrap()
            .px(px(14.))
            .py(px(10.))
            .bg(t.bg)
            .border_t_1()
            .border_color(t.line);
        for &(action, ref focus) in &panel.buttons {
            let enabled = panel.allows(action, self.timeline.notes.items.as_deref());
            let (id, label, style, leading) = panel.button_spec(action, enabled, a);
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
            actions = actions.child(
                style_button(base, style, t)
                    .when(action == Button::Scope, |v| {
                        v.aria_toggled(panel.all.into())
                    })
                    .when(action == Button::Format, |v| v.font_family(t.font_mono))
                    .when_some(leading, |v, g| {
                        v.child(icons::render(g, IconSize::Sm, icon_color, t))
                    })
                    .child(label)
                    .when(action == Button::Next, |v| {
                        v.child(icons::render(Glyph::Next, IconSize::Sm, icon_color, t))
                    }),
            );
        }

        let draft;
        let status = if !panel.status.is_empty() {
            panel.status
        } else if let Some(held) = &self.timeline.notes.draft {
            let stamp = time_label_ms(held.position());
            let full = self
                .timeline
                .notes
                .items
                .as_ref()
                .is_some_and(|items| items.items().len() >= iris_app::resume::Markers::LIMIT);
            let note = if full {
                a.label(
                    "标记数量已满，暂时无法追加。关闭保留本次操作。",
                    "Marker limit reached. Close to keep this pending edit.",
                )
            } else {
                a.label(
                    "上方是最新标记。追加会保留同刻的每一枚。关闭面板后仍可重试，换片后清除。",
                    "Latest markers above. Adding keeps every mark at this time. Close keeps this edit until you change media.",
                )
            };
            draft = format!("{stamp} · {note}");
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

        let status_strip = hstack(f32::from(t.sp_2))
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

        let body = vstack(f32::from(t.sp_2))
            .id("marker-body")
            .w_full()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .p(px(14.))
            .child(self.marker_list(panel, window, cx));

        let card = modal_card("marker-card", title, 480., 9999., has_draft, t)
            .accessibility_id("marker-dialog")
            .max_h(relative(0.92))
            .max_w(relative(0.96))
            .text_color(t.text)
            .text_size(t.text_md)
            .child(header)
            .child(body)
            .child(status_strip)
            .child(actions);

        Some(modal_backdrop("marker-backdrop", px(0.), t).child(card))
    }
}
