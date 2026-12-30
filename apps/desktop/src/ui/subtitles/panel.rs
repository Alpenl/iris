use super::layout::Adjustment;
use super::{Desktop, Primary, Secondary, SubtitleAction, SubtitleSlot, command_button};
use crate::ui::kit::{
    self, BadgeTone, ButtonSize, ButtonStyle, ButtonVariant, Glyph, IconSize, icons,
};
use gpui::{
    Context, FocusHandle, KeyDownEvent, MouseButton, Role, ScrollHandle, Window, div, prelude::*,
    px, relative,
};
use iris_app::{Action, LoadId};
use std::rc::Rc;

pub(super) struct Panel {
    owner: LoadId,
    prior: FocusHandle,
    handles: Vec<FocusHandle>,
    scroll: ScrollHandle,
}

#[derive(Clone, Copy)]
enum Item {
    Load(SubtitleSlot),
    Apply(SubtitleAction),
    Layout(Adjustment),
    Previous,
    Next,
    Toggle,
    Close,
}

/// The dialog has a single scrolling surface, so even a short window can
/// reach the load and close buttons with Tab. Track rows have three buttons.
fn focused_row(index: usize, tracks: usize) -> usize {
    let after = 2 + 3 * tracks;
    match index {
        0 | 1 => 2,
        _ if tracks == 0 => 3,
        _ if index < after => 3 + (index - 2) / 3,
        _ => {
            tracks
                + match index - after {
                    0..=2 => 3,
                    3..=5 => 5, // The delay readout occupies its own row.
                    6 | 7 => 6,
                    8..=10 => 8, // The layout summary occupies its own row.
                    11..=13 => 9,
                    _ => 10,
                }
        }
    }
}

impl Desktop {
    pub(in crate::ui) fn subtitle_button(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        let owner = self.subtitle_owner();
        let a = self.workspace_appearance(cx);
        let t = a.tokens();
        let open = self.subtitles.is_open();
        let has_active =
            self.subtitles.visible && self.subtitles.snapshot.selected.iter().any(Option::is_some);
        kit::style_icon_button(
            command_button(
                "subtitle-settings",
                "外挂字幕与同步",
                &self.subtitles.settings,
                cx,
                move |view, window, cx| {
                    let Some(owner) = owner else {
                        return;
                    };
                    if Some(owner) != view.subtitle_owner() || view.modal_open() || view.choosing {
                        return;
                    }
                    view.cancel_speed(cx);
                    view.cancel_preview(cx);
                    let count = view.subtitles.snapshot.tracks.len();
                    let buttons = if count == 0 { 3 } else { 18 + count * 3 };
                    let panel = Rc::new(Panel {
                        owner,
                        prior: window
                            .focused(cx)
                            .unwrap_or_else(|| view.subtitles.settings.clone()),
                        handles: (0..buttons).map(|_| cx.focus_handle()).collect(),
                        scroll: ScrollHandle::new(),
                    });
                    window.focus(&panel.handles[0], cx);
                    view.subtitles.panel = Some(panel);
                    view.message = None;
                    cx.notify();
                },
            )
            .aria_expanded(open),
            Glyph::Subtitles,
            false,
            open || has_active,
            has_active,
            false,
            t,
        )
        .when(open || has_active, |s| {
            s.border_color(if open { t.accent } else { t.line_strong })
        })
    }

    pub(super) fn dismiss_subtitles(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(panel) = self.subtitles.panel.take() {
            if panel.handles.iter().any(|h| h.is_focused(window)) {
                window.focus(&panel.prior, cx);
            }
            cx.notify();
        }
    }

    pub(in crate::ui) fn subtitle_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(panel) = &self.subtitles.panel else {
            return;
        };
        let key = &event.keystroke;
        match key.key.as_str() {
            "escape" => self.dismiss_subtitles(window, cx),
            "tab" | "up" | "down" | "left" | "right" => {
                let backwards = matches!(key.key.as_str(), "up" | "left")
                    || (key.key == "tab" && key.modifiers.shift);
                let index = panel
                    .handles
                    .iter()
                    .position(|h| h.is_focused(window))
                    .unwrap_or(0);
                let n = panel.handles.len();
                let next = (index + if backwards { n - 1 } else { 1 }) % n;
                panel
                    .scroll
                    .scroll_to_item(focused_row(next, self.subtitles.snapshot.tracks.len()));
                window.focus(&panel.handles[next], cx);
            }
            _ => return,
        }
        window.prevent_default();
        cx.stop_propagation();
    }

    fn subtitle_item(
        &mut self,
        item: Item,
        owner: LoadId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match item {
            Item::Close => self.dismiss_subtitles(window, cx),
            Item::Toggle => self.toggle_subtitles(cx),
            Item::Layout(adjustment) => {
                self.subtitles.layout.adjust(adjustment);
                cx.notify();
            }
            Item::Previous | Item::Next => {
                let snapshot = &self.subtitles.snapshot;
                let target = match item {
                    Item::Previous => snapshot.previous,
                    _ => snapshot.next,
                };
                self.dismiss_subtitles(window, cx);
                if let Some(time) = target
                    && self
                        .player
                        .state()
                        .duration
                        .is_some_and(|duration| time < duration)
                {
                    self.perform(Action::Seek(time), cx);
                } else {
                    self.message = Some("当前方向没有可跳转的字幕");
                    cx.notify();
                }
            }
            Item::Load(slot) => {
                self.dismiss_subtitles(window, cx);
                self.choose_subtitle(owner, slot, window, cx);
            }
            Item::Apply(action) => {
                // A selection made while a file is being read wins over
                // the outstanding drop, even if it lands in the other slot.
                if matches!(action, SubtitleAction::Select(..) | SubtitleAction::Swap) {
                    self.cancel_subtitle_read();
                }
                self.perform(Action::Subtitle(action), cx);
            }
        }
    }

    pub(in crate::ui) fn subtitle_overlay(
        &self,
        cx: &Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        let panel = self.subtitles.panel.as_ref()?;
        let a = self.workspace_appearance(cx);
        let t = a.tokens();
        let snapshot = &self.subtitles.snapshot;
        let layout = self.subtitles.layout;
        let scale = t.ui_scale.max(1.);
        let live_backdrop = Rc::clone(panel);
        let button = |index: usize, item: Item, label: &'static str, selected: bool| {
            let live = Rc::clone(panel);
            let accessible = match item {
                Item::Apply(SubtitleAction::Select(_, Some(id)) | SubtitleAction::Remove(id)) => {
                    format!("字幕 {id} · {label}")
                }
                _ => label.to_owned(),
            };
            let base = command_button(
                format!("subtitle-option-{index}"),
                accessible,
                &panel.handles[index],
                cx,
                move |view, window, cx| {
                    if view.subtitle_owner() == Some(live.owner)
                        && view
                            .subtitles
                            .panel
                            .as_ref()
                            .is_some_and(|now| Rc::ptr_eq(now, &live))
                    {
                        view.subtitle_item(item, live.owner, window, cx);
                    }
                },
            )
            .when(
                matches!(item, Item::Apply(SubtitleAction::Select(_, Some(_)))),
                |v| v.aria_selected(selected),
            );
            match item {
                Item::Load(_) => kit::style_button(
                    base,
                    ButtonStyle::new(ButtonVariant::Secondary, ButtonSize::Sm),
                    t,
                )
                .flex_1()
                .min_w_0()
                .child(icons::render(Glyph::Plus, IconSize::Sm, t.accent, t))
                .child(kit::ellipsis_text(label)),
                Item::Apply(SubtitleAction::Select(_, Some(_))) => kit::style_button(
                    base,
                    ButtonStyle::new(ButtonVariant::Chip, ButtonSize::Xs).selected(selected),
                    t,
                )
                .when(selected, |d| {
                    d.child(icons::render(Glyph::Check, IconSize::Sm, t.accent, t))
                })
                .child(label),
                Item::Apply(SubtitleAction::Remove(_)) => kit::style_button(
                    base,
                    ButtonStyle::new(ButtonVariant::Ghost, ButtonSize::Xs),
                    t,
                )
                .child(label),
                Item::Apply(SubtitleAction::DelayByMs(delta)) => kit::style_button(
                    base,
                    ButtonStyle::new(ButtonVariant::Secondary, ButtonSize::Sm),
                    t,
                )
                .flex_1()
                .min_w_0()
                .font_family(t.font_mono)
                .child(icons::render(
                    if delta < 0 { Glyph::Minus } else { Glyph::Plus },
                    IconSize::Sm,
                    t.text_dim,
                    t,
                ))
                .child(kit::ellipsis_text(label)),
                Item::Apply(SubtitleAction::ResetDelay) | Item::Layout(Adjustment::Reset) => {
                    kit::style_button(
                        base,
                        ButtonStyle::new(ButtonVariant::Ghost, ButtonSize::Sm),
                        t,
                    )
                    .child(kit::icon_on_ghost(
                        Glyph::Restore,
                        IconSize::Sm,
                        t.text_dim,
                        t,
                    ))
                    .child(label)
                }
                Item::Previous => kit::style_button(
                    base,
                    ButtonStyle::new(ButtonVariant::Secondary, ButtonSize::Sm),
                    t,
                )
                .flex_1()
                .min_w_0()
                .child(icons::render(Glyph::Prev, IconSize::Sm, t.text_dim, t))
                .child(kit::ellipsis_text(label)),
                Item::Next => kit::style_button(
                    base,
                    ButtonStyle::new(ButtonVariant::Secondary, ButtonSize::Sm),
                    t,
                )
                .flex_1()
                .min_w_0()
                .child(kit::ellipsis_text(label))
                .child(icons::render(Glyph::Next, IconSize::Sm, t.text_dim, t)),
                Item::Layout(Adjustment::Follow) => kit::style_button(
                    base,
                    ButtonStyle::new(ButtonVariant::Chip, ButtonSize::Sm).selected(layout.follow),
                    t,
                )
                .flex_1()
                .min_w_0()
                .child(kit::ellipsis_text(label)),
                Item::Layout(Adjustment::Gap(delta) | Adjustment::Scale(delta)) => {
                    kit::style_button(
                        base,
                        ButtonStyle::new(ButtonVariant::Secondary, ButtonSize::Sm),
                        t,
                    )
                    .flex_1()
                    .min_w_0()
                    .child(icons::render(
                        if delta < 0 { Glyph::Minus } else { Glyph::Plus },
                        IconSize::Sm,
                        t.text_dim,
                        t,
                    ))
                    .child(kit::ellipsis_text(label))
                }
                Item::Apply(SubtitleAction::Swap | SubtitleAction::Select(_, None)) => {
                    kit::style_button(
                        base,
                        ButtonStyle::new(ButtonVariant::Secondary, ButtonSize::Xs),
                        t,
                    )
                    .flex_1()
                    .min_w_0()
                    .child(kit::ellipsis_text(label))
                }
                Item::Toggle => kit::style_button(
                    base,
                    ButtonStyle::new(ButtonVariant::Secondary, ButtonSize::Sm)
                        .selected(!self.subtitles.visible)
                        .accent_when_selected(true),
                    t,
                )
                .child(icons::render(
                    Glyph::Subtitles,
                    IconSize::Sm,
                    if self.subtitles.visible {
                        t.accent
                    } else {
                        t.text_dim
                    },
                    t,
                ))
                .child(label),
                Item::Close | Item::Apply(SubtitleAction::Attach(_)) => kit::style_button(
                    base,
                    ButtonStyle::new(ButtonVariant::Secondary, ButtonSize::Sm),
                    t,
                )
                .child(label),
            }
        };
        let row = || {
            div()
                .w_full()
                .flex()
                .flex_none()
                .items_center()
                .justify_between()
                .gap(t.sp_1)
                .px(t.sp_3)
                .py(px(3.))
        };
        let after = 2 + 3 * snapshot.tracks.len();
        let delay_secs = f64::from(snapshot.delay_ms) / 1000.;
        let delay = format!("字幕延迟 {delay_secs:+.2} 秒");
        let delay_badge = format!("{delay_secs:+.2}s");
        let placement = if layout.follow {
            format!("副轨跟随主轨，间距 {}%", layout.gap)
        } else {
            "副轨置顶".to_owned()
        };
        let style = format!("{placement}，字号 {:.1}×", layout.scale());
        Some(
            kit::modal_backdrop("subtitle-backdrop", px(0.), t)
                .on_pinch(|_, _, cx| cx.stop_propagation())
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |view, _, window, cx| {
                        if view.subtitle_owner() == Some(live_backdrop.owner)
                            && view
                                .subtitles
                                .panel
                                .as_ref()
                                .is_some_and(|now| Rc::ptr_eq(now, &live_backdrop))
                        {
                            view.dismiss_subtitles(window, cx);
                        }
                        cx.stop_propagation();
                    }),
                )
                .child(
                    div()
                        .id("subtitle-dialog")
                        .role(Role::Dialog)
                        .aria_label("外挂字幕与同步")
                        .a11y_synthetic_children(|tree| tree.parent_node().set_modal())
                        .flex()
                        .flex_col()
                        .w(px((388. * scale).round()))
                        .max_w(relative(0.96))
                        .max_h(relative(0.92))
                        .overflow_y_scroll()
                        .track_scroll(&panel.scroll)
                        .rounded(t.r_lg)
                        .bg(t.surface_raised)
                        .border_1()
                        .border_color(t.line_strong)
                        .shadow(t.elevation_shadow())
                        .occlude()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                        .font_family(t.font_ui)
                        .text_size(t.text_md)
                        .text_color(t.text)
                        // Child 0: header (kept in sync with focused_row indices)
                        .child(kit::panel_header(
                            "外挂字幕与同步",
                            None,
                            Some(kit::keycap("Esc", t).into_any_element()),
                            t,
                        ))
                        // Child 1: drag-and-drop zone hint
                        .child(
                            div()
                                .w_full()
                                .flex_none()
                                .px(t.sp_3)
                                .pt(t.sp_2)
                                .pb(px(2.))
                                .flex()
                                .items_center()
                                .gap(px(6.))
                                .text_size(t.text_xs)
                                .text_color(t.text_dim)
                                .child(icons::render(
                                    Glyph::Subtitles,
                                    IconSize::Sm,
                                    t.text_faint,
                                    t,
                                ))
                                .child("上半区拖入副字幕，下半区拖入主字幕"),
                        )
                        // Child 2: primary & secondary load buttons
                        .child(
                            row()
                                .py(t.sp_1)
                                .gap(t.sp_2)
                                .child(button(0, Item::Load(Primary), "加载主字幕", false))
                                .child(button(1, Item::Load(Secondary), "加载副字幕", false)),
                        )
                        .when(!snapshot.tracks.is_empty(), |v| {
                            // Children 3..3+tracks: per-track rows
                            v.children(snapshot.tracks.iter().enumerate().map(|(i, &id)| {
                                let n = 2 + 3 * i;
                                let is_primary = snapshot.selected[0] == Some(id);
                                let is_secondary = snapshot.selected[1] == Some(id);
                                let active_any = is_primary || is_secondary;
                                let title = if snapshot
                                    .song
                                    .as_ref()
                                    .is_some_and(|song| song.embedded == Some(id))
                                {
                                    format!("内嵌 {id}")
                                } else {
                                    format!("字幕 {id}")
                                };
                                div().w_full().flex_none().px(t.sp_3).py(px(2.)).child(
                                    div()
                                        .w_full()
                                        .min_h(t.row_h + px(4.))
                                        .px(px(8.))
                                        .py(px(4.))
                                        .rounded(t.r_sm)
                                        .bg(if active_any { t.selected } else { t.bg })
                                        .border_1()
                                        .border_color(if active_any { t.accent } else { t.line })
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .gap(t.sp_1)
                                        .child(
                                            kit::hstack(6.)
                                                .flex_1()
                                                .min_w_0()
                                                .when(active_any, |d| {
                                                    d.child(
                                                        div().flex_none().size(px(6.)).bg(t.accent),
                                                    )
                                                })
                                                .child(
                                                    kit::ellipsis_text(title)
                                                        .flex_1()
                                                        .text_size(t.text_sm)
                                                        .text_color(if active_any {
                                                            t.text
                                                        } else {
                                                            t.text_muted
                                                        }),
                                                ),
                                        )
                                        .child(
                                            kit::hstack(4.)
                                                .flex_none()
                                                .child(button(
                                                    n,
                                                    Item::Apply(SubtitleAction::Select(
                                                        Primary,
                                                        Some(id),
                                                    )),
                                                    "设为主轨",
                                                    is_primary,
                                                ))
                                                .child(button(
                                                    n + 1,
                                                    Item::Apply(SubtitleAction::Select(
                                                        Secondary,
                                                        Some(id),
                                                    )),
                                                    "设为副轨",
                                                    is_secondary,
                                                ))
                                                .child(button(
                                                    n + 2,
                                                    Item::Apply(SubtitleAction::Remove(id)),
                                                    "卸载",
                                                    false,
                                                )),
                                        ),
                                )
                            }))
                            // Child 3+tracks: swap & clear actions
                            .child(
                                row()
                                    .mt(t.sp_1)
                                    .pt(t.sp_2)
                                    .border_t_1()
                                    .border_color(t.line)
                                    .child(button(
                                        after,
                                        Item::Apply(SubtitleAction::Swap),
                                        "主副互换",
                                        false,
                                    ))
                                    .child(button(
                                        after + 1,
                                        Item::Apply(SubtitleAction::Select(Primary, None)),
                                        "关闭主轨",
                                        false,
                                    ))
                                    .child(button(
                                        after + 2,
                                        Item::Apply(SubtitleAction::Select(Secondary, None)),
                                        "关闭副轨",
                                        false,
                                    )),
                            )
                            // Child 4+tracks: delay status readout
                            .child(
                                div()
                                    .id("subtitle-delay")
                                    .role(Role::Status)
                                    .aria_label(delay)
                                    .w_full()
                                    .flex_none()
                                    .mt(t.sp_1)
                                    .px(t.sp_3)
                                    .pt(t.sp_2)
                                    .pb(px(2.))
                                    .border_t_1()
                                    .border_color(t.line)
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap(t.sp_2)
                                    .child(
                                        div()
                                            .text_size(t.text_xs)
                                            .text_color(t.text_dim)
                                            .child("时间偏移"),
                                    )
                                    .child(kit::badge(
                                        delay_badge,
                                        if snapshot.delay_ms != 0 {
                                            BadgeTone::Accent
                                        } else {
                                            BadgeTone::Neutral
                                        },
                                        t,
                                    )),
                            )
                            // Child 5+tracks: delay stepper buttons
                            .child(
                                row()
                                    .child(button(
                                        after + 3,
                                        Item::Apply(SubtitleAction::DelayByMs(-100)),
                                        "提前 0.1 秒",
                                        false,
                                    ))
                                    .child(button(
                                        after + 4,
                                        Item::Apply(SubtitleAction::ResetDelay),
                                        "重置",
                                        false,
                                    ))
                                    .child(button(
                                        after + 5,
                                        Item::Apply(SubtitleAction::DelayByMs(100)),
                                        "延后 0.1 秒",
                                        false,
                                    )),
                            )
                            // Child 6+tracks: cue seek buttons
                            .child(
                                row()
                                    .gap(t.sp_2)
                                    .child(button(after + 6, Item::Previous, "上一句", false))
                                    .child(button(after + 7, Item::Next, "下一句", false)),
                            )
                            // Child 7+tracks: style status readout
                            .child(
                                div()
                                    .id("subtitle-style")
                                    .role(Role::Status)
                                    .aria_label(style.clone())
                                    .w_full()
                                    .flex_none()
                                    .mt(t.sp_1)
                                    .px(t.sp_3)
                                    .pt(t.sp_2)
                                    .pb(px(2.))
                                    .border_t_1()
                                    .border_color(t.line)
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap(t.sp_2)
                                    .child(
                                        div()
                                            .flex_none()
                                            .text_size(t.text_xs)
                                            .text_color(t.text_dim)
                                            .child("字幕样式"),
                                    )
                                    .child(
                                        kit::ellipsis_text(style)
                                            .text_size(t.text_xs)
                                            .text_color(t.text_muted),
                                    ),
                            )
                            // Child 8+tracks: placement & gap buttons
                            .child(
                                row()
                                    .child(button(
                                        after + 8,
                                        Item::Layout(Adjustment::Gap(-1)),
                                        "减小间距",
                                        false,
                                    ))
                                    .child(button(
                                        after + 9,
                                        Item::Layout(Adjustment::Follow),
                                        if layout.follow {
                                            "副轨置顶"
                                        } else {
                                            "跟随主轨"
                                        },
                                        false,
                                    ))
                                    .child(button(
                                        after + 10,
                                        Item::Layout(Adjustment::Gap(1)),
                                        "增大间距",
                                        false,
                                    )),
                            )
                            // Child 9+tracks: scale & reset buttons
                            .child(
                                row()
                                    .child(button(
                                        after + 11,
                                        Item::Layout(Adjustment::Scale(-1)),
                                        "缩小字号",
                                        false,
                                    ))
                                    .child(button(
                                        after + 12,
                                        Item::Layout(Adjustment::Reset),
                                        "重置样式",
                                        false,
                                    ))
                                    .child(button(
                                        after + 13,
                                        Item::Layout(Adjustment::Scale(1)),
                                        "放大字号",
                                        false,
                                    )),
                            )
                        })
                        // Final child (3 when empty, 10+tracks when populated): separated footer
                        .child(
                            div()
                                .w_full()
                                .flex_none()
                                .mt(t.sp_2)
                                .px(t.sp_3)
                                .py(t.sp_2)
                                .bg(t.bg)
                                .border_t_1()
                                .border_color(t.line)
                                .flex()
                                .items_center()
                                .when(!snapshot.tracks.is_empty(), |d| d.justify_between())
                                .when(snapshot.tracks.is_empty(), |d| d.justify_end())
                                .gap(t.sp_2)
                                .when(!snapshot.tracks.is_empty(), |row| {
                                    row.child(button(
                                        after + 14,
                                        Item::Toggle,
                                        if self.subtitles.visible {
                                            "隐藏字幕"
                                        } else {
                                            "显示字幕"
                                        },
                                        false,
                                    ))
                                })
                                .child(button(panel.handles.len() - 1, Item::Close, "关闭", false)),
                        ),
                ),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::focused_row;

    #[test]
    fn tab_reaches_every_visible_row_in_short_windows() {
        assert_eq!([0, 1, 2].map(|index| focused_row(index, 0)), [2, 2, 3]);
        for tracks in 1..=8 {
            let after = 2 + 3 * tracks;
            assert_eq!(focused_row(2, tracks), 3);
            assert_eq!(focused_row(after - 1, tracks), 2 + tracks);
            assert_eq!(focused_row(after, tracks), 3 + tracks);
            assert_eq!(focused_row(after + 5, tracks), 5 + tracks);
            assert_eq!(focused_row(after + 7, tracks), 6 + tracks);
            assert_eq!(focused_row(after + 8, tracks), 8 + tracks);
            assert_eq!(focused_row(after + 13, tracks), 9 + tracks);
            assert_eq!(focused_row(after + 14, tracks), 10 + tracks);
            assert_eq!(focused_row(after + 15, tracks), 10 + tracks);
        }
    }
}
