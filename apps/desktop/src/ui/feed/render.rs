use super::{BUTTONS, Button, Desktop, Panel};
use crate::{
    platform::{DRAWS_CAPTION, TITLE_HEIGHT, TITLE_INSET},
    ui::{
        kit::{
            self, Appearance, BadgeTone, ButtonSize, ButtonStyle, ButtonVariant, Glyph, IconSize,
            ThemeTokens, command_button, icons,
        },
        titlebar::drag_region,
    },
};
use gpui::{
    AccessibleAction, AnyElement, Context, Div, FontWeight, ObjectFit, Orientation, Role, Stateful,
    Window, div, img, list, prelude::*, px, relative,
};
use iris_app::feed::Row;

impl Panel {
    fn button(
        &self,
        i: usize,
        appearance: Appearance,
        t: ThemeTokens,
        cx: &Context<Desktop>,
    ) -> Stateful<Div> {
        let button = BUTTONS[i];
        let lane = self.reading.active;
        let source = &self.reading.source;
        let view = &self.reading.views[lane];
        let target = view.locator(source);
        let pinned = target.is_some_and(|item| self.favorites.contains(&item.post.object));
        let sound = target.is_some_and(|item| self.favorites.contains(&item.attachment.object));
        let expanded = view.expanded == Some(view.selected());
        let (name, zh, en) = match button {
            Button::Split if self.reading.split => ("split", "单视图", "One view"),
            Button::Split => ("split", "双视图", "Split"),
            Button::Insert => ("insert", "顶部新增", "Insert"),
            Button::Sort => ("sort", "倒序", "Reverse"),
            Button::More => ("more", "加载更多", "More"),
            Button::Delete => ("remove", "移除此行", "Remove row"),
            Button::Reorder => ("reorder", "附件换序", "Swap audio"),
            Button::Expand if expanded => ("expand", "收起", "Collapse"),
            Button::Expand => ("expand", "展开", "Expand"),
            Button::Save => ("save", "记住位置", "Save position"),
            Button::Restore => ("restore", "返回定位", "Go to position"),
            Button::Draft => ("draft", "临时草稿", "Draft"),
            Button::Post if pinned => ("post", "取消帖子收藏", "Unstar post"),
            Button::Post => ("post", "收藏帖子", "Star post"),
            Button::Audio if sound => ("audio", "取消附件收藏", "Unstar audio"),
            Button::Audio => ("audio", "收藏附件", "Star audio"),
            Button::Next => ("next", "切换附件", "Next audio"),
            Button::Play => ("play", "播放附件", "Play audio"),
            Button::Back => ("back", "返回条目", "Return to post"),
            Button::Media => ("media", "播放或暂停当前媒体", "Play or pause media"),
            Button::Close => ("close", "关闭", "Close"),
        };
        let caption = appearance.label(zh, en);
        let label = if button == Button::Play {
            self.trip.as_ref().map(|trip| trip.label(appearance))
        } else {
            None
        }
        .unwrap_or_else(|| caption.to_owned());
        let playing_trip = button == Button::Play
            && self.trip.is_some()
            && (label.starts_with("暂停") || label.starts_with("Pause"));
        let (variant, glyph, selected, accent_selected, mono) = match button {
            Button::Split => (
                ButtonVariant::Secondary,
                Some(Glyph::Layers),
                self.reading.split,
                true,
                false,
            ),
            Button::Insert => (
                ButtonVariant::Secondary,
                Some(Glyph::Plus),
                false,
                false,
                false,
            ),
            Button::Sort => (
                ButtonVariant::Secondary,
                Some(Glyph::Sort),
                false,
                false,
                false,
            ),
            Button::More => (
                ButtonVariant::Secondary,
                Some(Glyph::Refresh),
                false,
                false,
                false,
            ),
            Button::Delete => (
                ButtonVariant::Secondary,
                Some(Glyph::DeleteImage),
                false,
                false,
                false,
            ),
            Button::Reorder => (
                ButtonVariant::Secondary,
                Some(Glyph::Shuffle),
                false,
                false,
                false,
            ),
            Button::Expand => (
                ButtonVariant::Chip,
                Some(Glyph::Expand),
                expanded,
                false,
                false,
            ),
            Button::Save => (
                ButtonVariant::Secondary,
                Some(Glyph::Bookmark),
                false,
                false,
                false,
            ),
            Button::Restore => (
                ButtonVariant::Secondary,
                Some(Glyph::Restore),
                false,
                false,
                false,
            ),
            Button::Draft => (
                ButtonVariant::Secondary,
                Some(Glyph::FilePath),
                false,
                false,
                false,
            ),
            Button::Post => (
                ButtonVariant::Chip,
                Some(if pinned { Glyph::StarFill } else { Glyph::Star }),
                pinned,
                false,
                false,
            ),
            Button::Audio => (
                ButtonVariant::Chip,
                Some(if sound { Glyph::StarFill } else { Glyph::Star }),
                sound,
                false,
                false,
            ),
            Button::Next => (
                ButtonVariant::Secondary,
                Some(Glyph::Next),
                false,
                false,
                false,
            ),
            Button::Play => (
                ButtonVariant::Primary,
                Some(if playing_trip {
                    Glyph::Pause
                } else {
                    Glyph::Play
                }),
                false,
                false,
                self.trip.is_some(),
            ),
            Button::Back => (ButtonVariant::Chip, Some(Glyph::Restore), true, true, false),
            Button::Media => (
                ButtonVariant::Secondary,
                Some(Glyph::Music),
                false,
                false,
                false,
            ),
            Button::Close => (
                ButtonVariant::Secondary,
                Some(Glyph::Close),
                false,
                false,
                false,
            ),
        };
        let icon_color = match variant {
            ButtonVariant::Primary => t.on_accent,
            ButtonVariant::Chip
                if selected
                    && (accent_selected || matches!(button, Button::Post | Button::Audio)) =>
            {
                t.accent
            }
            ButtonVariant::Chip if selected => t.text,
            ButtonVariant::Secondary if selected && accent_selected => t.accent,
            _ => t.text_dim,
        };
        let owner = self.owner.clone();
        let version = source.version();
        let trip = self.trip.as_ref().map(|trip| trip.owner.clone());
        let disabled = self.disabled(button);
        if disabled {
            let styled = kit::style_button(
                div()
                    .id(&self.buttons[i])
                    .role(Role::Button)
                    .accessibility_id(format!("feed-{name}"))
                    .aria_label(label.clone())
                    .aria_description(if button == Button::Play {
                        appearance.label("正在准备测试音", "Preparing the audio sample")
                    } else {
                        appearance.label("正在更新收藏", "Updating favorites")
                    })
                    .a11y_synthetic_children(|tree| {
                        tree.parent_node().set_disabled();
                        tree.parent_node().set_busy();
                    }),
                ButtonStyle::new(variant, ButtonSize::Sm)
                    .selected(selected)
                    .accent_when_selected(accent_selected)
                    .disabled(true)
                    .busy(true),
                t,
            );
            return styled
                .when(mono, |d| d.font_family(t.font_mono))
                .when_some(glyph, |d, g| {
                    d.child(icons::render(g, IconSize::Sm, icon_color, t))
                })
                .child(label);
        }
        let invoke = move |view: &mut Desktop, window: &mut Window, cx: &mut Context<Desktop>| {
            let Some(panel) = &view.feed else { return };
            if !panel.owner.same_token(&owner) {
                return;
            }
            let same_trip = match (&trip, &panel.trip) {
                (None, None) => true,
                (Some(t), Some(actual)) => t.same_token(&actual.owner),
                _ => false,
            };
            if button != Button::Close
                && (!same_trip
                    || panel.reading.active != lane
                    || !target.is_some_and(|item| panel.reading.source.current(version, item))
                    || panel.reading.views[lane].locator(&panel.reading.source) != target)
            {
                return;
            }
            // A late Expand must never collapse the same item, or vice versa.
            if button == Button::Expand {
                let current = &panel.reading.views[lane];
                if (current.expanded == Some(current.selected())) != expanded {
                    return;
                }
            }
            view.feed_action(button, window, cx);
        };
        let styled = kit::style_button(
            command_button(
                format!("feed-{name}"),
                label.clone(),
                &self.buttons[i],
                cx,
                invoke.clone(),
            )
            .when(button == Button::Expand, |v| {
                let weak = cx.weak_entity();
                let action = if expanded {
                    AccessibleAction::Collapse
                } else {
                    AccessibleAction::Expand
                };
                v.aria_expanded(expanded)
                    .on_a11y_action(action, move |_, window, cx| {
                        let _ = weak.update(cx, |view, cx| invoke(view, window, cx));
                    })
            }),
            ButtonStyle::new(variant, ButtonSize::Sm)
                .selected(selected)
                .accent_when_selected(accent_selected),
            t,
        );
        styled
            .when(mono, |d| d.font_family(t.font_mono))
            .when_some(glyph, |d, g| {
                d.child(icons::render(g, IconSize::Sm, icon_color, t))
            })
            .child(label)
    }

    fn row(
        &self,
        lane: usize,
        index: usize,
        appearance: Appearance,
        t: ThemeTokens,
        window: &Window,
        cx: &Context<Desktop>,
    ) -> Option<AnyElement> {
        let source = &self.reading.source;
        let row = *source.rows().get(index)?;
        let view = &self.reading.views[lane];
        let selected = view.selected() == row.occurrence;
        let expanded = view.expanded == Some(row.occurrence);
        let post_starred = self.favorites.contains(&row.post.object);
        let has_draft = view.draft(source, row).is_some();
        let is_repost = row.occurrence != row.post.object;
        let is_playing_row = self
            .trip
            .as_ref()
            .is_some_and(|trip| trip.occurrence() == row.occurrence);
        let preview = self.previews[lane]
            .as_ref()
            .filter(|_| expanded)
            .and_then(|job| job.for_row(row));
        let chosen = view.locator(source).map(|item| item.attachment);
        let id = format!("feed-{lane}-row-{}", row.occurrence);
        let title = row.caption();
        let mut label = if post_starred {
            format!("{title} · {}", appearance.label("已收藏", "Starred"))
        } else {
            title.clone()
        };
        if has_draft {
            label.push_str(appearance.label(" · 有草稿", " · Draft"));
        }
        let items = row
            .attachments
            .map(|item_id| {
                let name = if item_id.object.is_multiple_of(2) {
                    "A"
                } else {
                    "B"
                };
                let focus = if selected && Some(item_id) == chosen {
                    appearance.label("选中 ", "Selected ")
                } else {
                    ""
                };
                let star = if self.favorites.contains(&item_id.object) {
                    appearance.label(" 已收藏", " starred")
                } else {
                    ""
                };
                format!("{focus}{} {name}{star}", appearance.label("附件", "Audio"))
            })
            .join("    ");
        let owner = self.owner.clone();
        let version = source.version();
        let click = move |host: &mut Desktop, window: &mut Window, cx: &mut Context<Desktop>| {
            if host.feed_live()
                && let Some(p) = &mut host.feed
                && p.owner.same_token(&owner)
                && lane < p.count()
                && p.reading.source.version() == version
                && p.reading.source.rows().get(index) == Some(&row)
            {
                host.select_feed_row(lane, row, window, cx);
            }
        };
        let weak = cx.weak_entity();
        let pointer = click.clone();
        let help = appearance.label(
            "这两段 12 秒的测试音由本机生成。声道每秒切换一次，A 较低，B 较高。选择附件后按回车试听。",
            "Two locally generated 12-second tones alternate channels every second. A is lower and B is higher. Press Enter to listen.",
        );
        let attachment_chips = row.attachments.into_iter().map(|item_id| {
            let name = if item_id.object.is_multiple_of(2) {
                "A"
            } else {
                "B"
            };
            let is_chosen = selected && Some(item_id) == chosen;
            let is_starred = self.favorites.contains(&item_id.object);
            let (bg, border, fg, glyph) = if is_chosen {
                (t.accent_tint, t.accent, t.accent, Glyph::Volume)
            } else {
                (t.bg, t.line, t.text_muted, Glyph::Music)
            };
            div()
                .flex_none()
                .px(px(8.))
                .py(px(3.))
                .rounded(t.r_sm)
                .bg(bg)
                .border_1()
                .border_color(border)
                .flex()
                .items_center()
                .gap(px(5.))
                .text_size(t.text_xs)
                .text_color(fg)
                .child(icons::render(glyph, IconSize::Sm, fg, t))
                .child(format!("{} {name}", appearance.label("附件", "Audio")))
                .child(
                    div()
                        .font_family(t.font_mono)
                        .text_size(t.text_xs)
                        .text_color(if is_chosen { t.accent } else { t.text_faint })
                        .child("12s"),
                )
                .when(is_starred, |chip| {
                    chip.child(icons::render(Glyph::StarFill, IconSize::Sm, t.accent, t))
                })
        });

        let card_group = "feed-card-row";
        let card = div()
            .relative()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(7.))
            .px(px(12.))
            .py(px(10.))
            .rounded(t.r_md)
            .bg(if selected { t.selected } else { t.surface })
            .border_1()
            .border_color(if selected { t.accent } else { t.line })
            .when(!selected, |c| {
                c.group_hover(card_group, move |s| {
                    s.bg(t.hover).border_color(t.line_strong)
                })
            })
            .when(selected, |c| c.child(kit::active_accent_bar(t)))
            .child(
                kit::hbetween(8.)
                    .w_full()
                    .child(
                        kit::hstack(6.)
                            .min_w_0()
                            .child(icons::render(
                                Glyph::Audio,
                                IconSize::Sm,
                                if is_playing_row || selected {
                                    t.accent
                                } else {
                                    t.text_dim
                                },
                                t,
                            ))
                            .child(
                                div()
                                    .text_size(t.text_xs)
                                    .text_color(t.text_dim)
                                    .child(appearance.label("声音实验室", "Sound lab")),
                            )
                            .child(kit::badge(
                                format!("#{}", row.occurrence),
                                if selected {
                                    BadgeTone::Accent
                                } else {
                                    BadgeTone::Neutral
                                },
                                t,
                            ))
                            .when(is_repost, |meta| {
                                meta.child(kit::badge(
                                    appearance.label("转发", "Repost"),
                                    BadgeTone::Muted,
                                    t,
                                ))
                            }),
                    )
                    .child(
                        kit::hstack(4.)
                            .flex_none()
                            .when(is_playing_row, |badges| {
                                badges.child(kit::badge(
                                    appearance.label("试听中", "Playing"),
                                    BadgeTone::Accent,
                                    t,
                                ))
                            })
                            .when(post_starred, |badges| {
                                badges.child(
                                    div()
                                        .flex_none()
                                        .px(px(5.))
                                        .py(px(1.))
                                        .rounded(t.r_sm)
                                        .bg(t.accent_tint)
                                        .border_1()
                                        .border_color(t.accent)
                                        .flex()
                                        .items_center()
                                        .gap(px(3.))
                                        .text_size(t.text_xs)
                                        .text_color(t.accent)
                                        .child(icons::render(
                                            Glyph::StarFill,
                                            IconSize::Sm,
                                            t.accent,
                                            t,
                                        ))
                                        .child(appearance.label("已收藏", "Starred")),
                                )
                            })
                            .when(has_draft, |badges| {
                                badges.child(kit::badge(
                                    appearance.label("草稿", "Draft"),
                                    BadgeTone::Neutral,
                                    t,
                                ))
                            }),
                    ),
            )
            .child(
                kit::ellipsis_text(title)
                    .w_full()
                    .font_weight(FontWeight::MEDIUM)
                    .text_size(t.text_md)
                    .text_color(t.text),
            )
            .when(expanded, |r| {
                r.child(
                    div()
                        .w_full()
                        .text_size(t.text_sm)
                        .line_height(relative(1.4))
                        .text_color(t.text_dim)
                        .child(help),
                )
            })
            .when_some(preview, |r, (image, audio)| {
                let id = format!("feed-{lane}-wave-{}", row.occurrence);
                let wave_label = if appearance.english() {
                    format!(
                        "Audio {audio} waveform. One pulse per second, alternating left and right."
                    )
                } else {
                    format!("附件 {audio} 波形，左右声道轮流每秒发出一次脉冲。")
                };
                r.child(
                    div()
                        .w_full()
                        .p(px(6.))
                        .rounded(t.r_sm)
                        .bg(t.bg)
                        .border_1()
                        .border_color(t.line)
                        .flex()
                        .flex_col()
                        .gap(px(4.))
                        .child(
                            kit::hbetween(6.)
                                .w_full()
                                .child(
                                    div()
                                        .font_family(t.font_mono)
                                        .text_size(t.text_xs)
                                        .text_color(t.text_dim)
                                        .child(if appearance.english() {
                                            format!("Audio {audio} · Stereo L/R pulse")
                                        } else {
                                            format!("附件 {audio} · 左右声道脉冲波形")
                                        }),
                                )
                                .child(kit::badge("16 kHz · 12s", BadgeTone::Muted, t)),
                        )
                        .child(
                            div()
                                .id(id.clone())
                                .accessibility_id(id)
                                .role(Role::Image)
                                .aria_label(wave_label)
                                .w_full()
                                .h(px(super::signal::HEIGHT as f32))
                                .flex_none()
                                .child(img(image).size_full().object_fit(ObjectFit::Contain)),
                        ),
                )
            })
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(6.))
                    .children(attachment_chips),
            );

        Some(
            div()
                .id(id.clone())
                .group(card_group)
                .accessibility_id(id)
                .role(Role::ListBoxOption)
                .aria_position_in_set(index + 1)
                .aria_size_of_set(source.rows().len())
                .aria_selected(selected)
                .aria_label(format!("#{} · {label}，{items}", row.occurrence))
                .when(expanded, |r| r.aria_description(help))
                .when(selected && self.focus[lane].is_focused(window), |r| {
                    r.aria_active_descendant()
                })
                .on_click(cx.listener(move |v, _, w, cx| pointer(v, w, cx)))
                .on_a11y_action(AccessibleAction::Click, move |_, w, cx| {
                    let _ = weak.update(cx, |v, cx| click(v, w, cx));
                })
                .w_full()
                .px(px(10.))
                .py(px(4.))
                .cursor_pointer()
                .child(card)
                .into_any_element(),
        )
    }

    fn lane(
        &self,
        lane: usize,
        appearance: Appearance,
        t: ThemeTokens,
        cx: &Context<Desktop>,
    ) -> Div {
        let source = &self.reading.source;
        let state = self.lists[lane].clone();
        let active_lane = self.reading.active == lane;
        let label = if self.reading.split {
            if lane == 0 {
                appearance.label("左侧信息流", "Left feed")
            } else {
                appearance.label("右侧信息流", "Right feed")
            }
        } else {
            appearance.label("合成信息流", "Sample feed")
        };
        let mut body = div()
            .id(&self.focus[lane])
            .track_focus(&self.focus[lane])
            .role(Role::ListBox)
            .aria_orientation(Orientation::Vertical)
            .accessibility_id(format!("feed-view-{lane}"))
            .aria_label(label)
            .aria_size_of_set(source.rows().len())
            .aria_description(appearance.label(
                "上下移动，左右切换附件，空格展开，回车试听，Esc 返回。",
                "Move with Up and Down. Left and Right switch audio. Space expands a row, Enter plays and Esc returns.",
            ))
            .border_1()
            .border_color(if active_lane && self.reading.split {
                t.line_strong
            } else {
                t.bg
            })
            .focus_visible(move |v| v.border_color(t.accent))
            .flex_1()
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .bg(t.bg);
        for (action, delta) in [
            (AccessibleAction::ScrollDown, 5),
            (AccessibleAction::ScrollUp, -5),
        ] {
            let owner = self.owner.clone();
            let version = source.version();
            let target = self.reading.views[lane].locator(source);
            let weak = cx.weak_entity();
            body = body.on_a11y_action(action, move |_, window, cx| {
                let _ = weak.update(cx, |host, cx| {
                    if host.feed_live()
                        && let Some(panel) = &host.feed
                        && panel.owner.same_token(&owner)
                        && panel.editor.is_none()
                        && panel.reading.source.version() == version
                        && panel.reading.views[lane].locator(&panel.reading.source) == target
                        && lane < panel.count()
                    {
                        let f = &panel.reading.source;
                        let i = f
                            .index(panel.reading.views[lane].selected())
                            .unwrap_or_default()
                            .saturating_add_signed(delta)
                            .min(f.rows().len() - 1);
                        panel.reveal(lane, i);
                        host.select_feed_row(lane, f.rows()[i], window, cx);
                    }
                });
            });
        }
        let owner = self.owner.clone();
        let list_body = body
            .relative()
            .child(
                list(
                    state,
                    cx.processor(move |host, index: usize, window, cx| {
                        let t = host.appearance.tokens_for_titlebar(TITLE_HEIGHT);
                        host.feed
                            .as_ref()
                            .filter(|p| {
                                host.feed_live()
                                    && p.editor.is_none()
                                    && p.owner.same_token(&owner)
                                    && lane < p.count()
                            })
                            .and_then(|p| p.row(lane, index, host.appearance, t, window, cx))
                            .unwrap_or_else(|| div().into_any_element())
                    }),
                )
                .size_full(),
            )
            .when_some(
                self.reading.views[lane]
                    .expanded
                    .and_then(|id| source.index(id)),
                |v, i| v.child(self.watch_preview(lane, i, cx)),
            );

        let lane_header = self.reading.split.then(|| {
            let selected_occ = self.reading.views[lane].selected();
            kit::hbetween(8.)
                .w_full()
                .flex_none()
                .px(t.sp_3)
                .py(px(5.))
                .bg(t.surface)
                .border_b_1()
                .border_color(t.line)
                .child(
                    kit::hstack(6.)
                        .child(div().size(px(6.)).flex_none().bg(if active_lane {
                            t.accent
                        } else {
                            t.line_strong
                        }))
                        .child(
                            div()
                                .text_size(t.text_xs)
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(if active_lane { t.text } else { t.text_dim })
                                .child(label),
                        ),
                )
                .child(kit::badge(
                    format!("#{selected_occ}"),
                    if active_lane {
                        BadgeTone::Accent
                    } else {
                        BadgeTone::Neutral
                    },
                    t,
                ))
        });

        div()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .when(lane > 0, |d| d.border_l_1().border_color(t.line_strong))
            .children(lane_header)
            .child(list_body)
    }
}

impl Desktop {
    fn select_feed_row(
        &mut self,
        lane: usize,
        row: Row,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.feed_live()
            && let Some(p) = &mut self.feed
            && p.editor.is_none()
        {
            p.reading.views[lane].select(row);
            p.reading.active = lane;
            p.status = None;
            window.focus(&p.focus[lane], cx);
            self.sync_feed_previews(window, cx);
            cx.notify();
        }
    }

    pub(in crate::ui) fn feed_overlay(
        &self,
        window: &Window,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        let panel = self.feed.as_ref()?;
        let appearance = self.appearance;
        let t = appearance.tokens_for_titlebar(TITLE_HEIGHT);
        if !self.feed_live() {
            let hint = appearance.label(
                "资料会话已变化，请按 Esc 关闭。",
                "Profile session changed. Press Esc to close.",
            );
            return Some(
                div()
                    .id("feed-ended")
                    .absolute()
                    .inset_0()
                    .occlude()
                    .role(Role::Status)
                    .aria_label(hint)
                    .bg(t.bg)
                    .font_family(t.font_ui)
                    .text_size(t.text_md)
                    .text_color(t.text)
                    .flex()
                    .items_center()
                    .justify_center()
                    .p(t.sp_4)
                    .child(
                        div()
                            .w(px(440.))
                            .max_w(relative(0.92))
                            .p(t.sp_4)
                            .rounded(t.r_lg)
                            .bg(t.surface)
                            .border_1()
                            .border_color(t.line_strong)
                            .shadow(t.popover_shadow())
                            .flex()
                            .flex_col()
                            .gap(t.sp_2)
                            .child(
                                kit::hstack(8.)
                                    .child(div().size(px(6.)).flex_none().bg(t.danger))
                                    .child(
                                        div().text_size(t.text_md).text_color(t.text).child(hint),
                                    ),
                            )
                            .child(
                                kit::hstack(6.).child(kit::keycap("Esc", t)).child(
                                    div()
                                        .text_size(t.text_xs)
                                        .text_color(t.text_faint)
                                        .child(appearance.label("关闭信息流", "Close feed")),
                                ),
                            ),
                    )
                    .into_any_element(),
            );
        }
        if let Some(editor) = &panel.editor {
            return Some(editor.render(appearance, cx));
        }
        let row_count = panel.reading.source.rows().len();
        let header = div()
            .flex()
            .items_center()
            .flex_none()
            .gap(t.sp_2)
            .h(t.titlebar_h)
            .pl(px(TITLE_INSET))
            .when(!DRAWS_CAPTION, |v| v.pr(px(10.)))
            .bg(t.surface)
            .border_b_1()
            .border_color(t.line)
            .child(
                div()
                    .id("feed-title")
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .flex()
                    .items_center()
                    .gap(t.sp_2)
                    .map(|v| drag_region(v, window))
                    .child(div().size(px(6.)).flex_none().bg(t.accent))
                    .child(icons::render(Glyph::Layers, IconSize::Sm, t.text_dim, t))
                    .child(
                        kit::ellipsis_text(appearance.label("合成信息流", "Sample feed"))
                            .font_weight(FontWeight::MEDIUM)
                            .text_size(t.text_md)
                            .text_color(t.text),
                    )
                    .child(kit::badge(
                        appearance.label("离线", "OFFLINE"),
                        BadgeTone::Neutral,
                        t,
                    ))
                    .child(kit::badge(
                        if appearance.english() {
                            format!("{row_count} rows")
                        } else {
                            format!("{row_count} 条")
                        },
                        BadgeTone::Muted,
                        t,
                    ))
                    .when(panel.reading.split, |d| {
                        d.child(kit::badge(
                            appearance.label("双视图", "SPLIT"),
                            BadgeTone::Accent,
                            t,
                        ))
                    }),
            )
            .child(panel.button(0, appearance, t, cx))
            .child(panel.button(BUTTONS.len() - 1, appearance, t, cx))
            .when(DRAWS_CAPTION, |v| {
                v.child(self.window_caption(t, window, cx))
            });

        let list_toolbar = div()
            .flex()
            .items_center()
            .flex_wrap()
            .flex_none()
            .px(t.sp_3)
            .py(px(6.))
            .gap(px(5.))
            .bg(t.bg)
            .border_b_1()
            .border_color(t.line)
            .children((1..6).map(|i| panel.button(i, appearance, t, cx)))
            .child(kit::dock_sep(t))
            .children((6..9).map(|i| panel.button(i, appearance, t, cx)));

        let player_strip = div()
            .flex()
            .items_center()
            .justify_between()
            .flex_wrap()
            .flex_none()
            .px(t.sp_3)
            .py(px(7.))
            .gap(t.sp_2)
            .bg(t.surface)
            .border_t_1()
            .border_color(t.line_strong)
            .child(
                div()
                    .flex()
                    .items_center()
                    .flex_wrap()
                    .gap(px(5.))
                    .children((9..13).map(|i| panel.button(i, appearance, t, cx))),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .flex_wrap()
                    .gap(px(6.))
                    .px(px(6.))
                    .py(px(3.))
                    .rounded(t.r_sm)
                    .bg(t.bg)
                    .border_1()
                    .border_color(if panel.trip.is_some() {
                        t.accent
                    } else {
                        t.line
                    })
                    .children(
                        (13..BUTTONS.len() - 1)
                            .filter(|&i| BUTTONS[i] != Button::Back || panel.trip.is_some())
                            .map(|i| panel.button(i, appearance, t, cx)),
                    ),
            );

        let status_label = panel.status.unwrap_or(appearance.label(
            "上下键选择帖子，左右键切换附件，回车试听，Esc 返回。",
            "Up and Down select a post. Left and Right switch audio. Enter plays and Esc returns.",
        ));
        let status_active = panel.status.is_some() || panel.trip.is_some();

        Some(
            div()
                .id("feed-panel")
                .accessibility_id("feed-panel")
                .role(Role::Dialog)
                .aria_label(appearance.label("原生合成信息流", "Native sample feed"))
                .a11y_synthetic_children(|tree| tree.parent_node().set_modal())
                .absolute()
                .inset_0()
                .occlude()
                .flex()
                .flex_col()
                .font_family(t.font_ui)
                .text_size(t.text_md)
                .text_color(t.text)
                .bg(t.bg)
                .child(header)
                .child(list_toolbar)
                .child(
                    div()
                        .flex()
                        .flex_1()
                        .min_h_0()
                        .children((0..panel.count()).map(|i| panel.lane(i, appearance, t, cx))),
                )
                .child(
                    div()
                        .id("feed-status")
                        .accessibility_id("feed-status")
                        .role(Role::Status)
                        .aria_label(status_label)
                        .w_full()
                        .flex_none()
                        .px(t.sp_3)
                        .py(px(5.))
                        .bg(t.bg)
                        .border_t_1()
                        .border_color(t.line)
                        .flex()
                        .items_center()
                        .gap(t.sp_2)
                        .child(div().flex_none().size(px(6.)).bg(if status_active {
                            t.accent
                        } else {
                            t.text_faint
                        }))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(t.text_xs)
                                .text_color(if status_active {
                                    t.text_muted
                                } else {
                                    t.text_dim
                                })
                                .child(status_label),
                        ),
                )
                .child(player_strip)
                .into_any_element(),
        )
    }
}
