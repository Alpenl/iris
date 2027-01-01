use super::{BUTTONS, Button, Desktop, Panel};
use crate::{
    platform::{DRAWS_CAPTION, TITLE_INSET},
    ui::{
        kit::{
            self, Appearance, ButtonSize, ButtonStyle, ButtonVariant, Glyph, IconSize, ThemeTokens,
            command_button, icons,
        },
        titlebar::drag_region,
    },
};
use gpui::{
    AccessibleAction, AnyElement, Context, Div, FontWeight, ObjectFit, Orientation, Role,
    SharedString, Stateful, Window, div, img, list, prelude::*, px, relative,
};
use iris_app::{
    Phase,
    feed::{Locator, Version},
};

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
        let (name, caption) = match button {
            Button::Split if self.reading.split => {
                ("split", appearance.label("单视图", "One view"))
            }
            Button::Split => ("split", appearance.label("双视图", "Split")),
            Button::Insert => ("insert", appearance.label("顶部新增", "Insert")),
            Button::Sort => ("sort", appearance.label("倒序", "Reverse")),
            Button::More => ("more", appearance.label("加载更多", "More")),
            Button::Delete => ("remove", appearance.label("移除此行", "Remove row")),
            Button::Reorder => ("reorder", appearance.label("附件换序", "Swap audio")),
            Button::Expand if expanded => ("expand", appearance.label("收起", "Collapse")),
            Button::Expand => ("expand", appearance.label("展开", "Expand")),
            Button::Save => ("save", appearance.label("记住位置", "Save position")),
            Button::Restore => ("restore", appearance.label("返回定位", "Go to position")),
            Button::Draft => ("draft", appearance.label("临时草稿", "Draft")),
            Button::Post if pinned => ("post", appearance.label("取消帖子收藏", "Unstar post")),
            Button::Post => ("post", appearance.label("收藏帖子", "Star post")),
            Button::Audio if sound => ("audio", appearance.label("取消附件收藏", "Unstar audio")),
            Button::Audio => ("audio", appearance.label("收藏附件", "Star audio")),
            Button::Next => ("next", appearance.label("切换附件", "Next audio")),
            Button::Play => ("play", appearance.label("播放附件", "Play audio")),
            Button::Back => ("back", appearance.label("返回条目", "Return to post")),
            Button::Media => (
                "media",
                appearance.label("播放或暂停当前媒体", "Play or pause media"),
            ),
            Button::Close => ("close", appearance.label("关闭", "Close")),
        };
        let label = (button == Button::Play)
            .then(|| self.trip.as_ref().map(|trip| trip.label(appearance)))
            .flatten()
            .unwrap_or_else(|| caption.to_owned());
        let trip_phase = self.trip.as_ref().map(super::Trip::phase);
        let split = self.reading.split;
        use {ButtonSize::*, ButtonVariant::*};
        let star = |filled| {
            let glyph = if filled { Glyph::StarFill } else { Glyph::Star };
            Some((glyph, if filled { t.accent } else { t.text_dim }))
        };
        let (variant, size, icon, selected) = match button {
            Button::Split => (Ghost, Md, None, self.reading.split),
            Button::Post => (Ghost, Sm, star(pinned), false),
            Button::Audio => (Ghost, Sm, star(sound), false),
            Button::Next | Button::Back | Button::Media => (Secondary, Sm, None, false),
            Button::Play => {
                let glyph = if trip_phase == Some(Phase::Playing) {
                    Glyph::Pause
                } else {
                    Glyph::Play
                };
                (Primary, Sm, Some((glyph, t.on_accent)), false)
            }
            _ => (Ghost, Sm, None, false),
        };
        let owner = self.owner.clone();
        let version = source.version();
        let trip = self.trip.as_ref().map(|trip| trip.owner.clone());
        let disabled = self.disabled(button);
        let style = ButtonStyle::new(variant, size)
            .selected(selected)
            .disabled(disabled)
            .busy(disabled);
        let styled = if disabled {
            kit::style_button(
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
                style,
                t,
            )
        } else {
            let invoke = move |view: &mut Desktop,
                               window: &mut Window,
                               cx: &mut Context<Desktop>| {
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
                // A delayed click must never reverse an already completed
                // toggle, even when the row and attachment stayed the same.
                let current = &panel.reading.views[lane];
                let changed = match button {
                    Button::Split => panel.reading.split != split,
                    Button::Play => panel.trip.as_ref().map(super::Trip::phase) != trip_phase,
                    Button::Expand => (current.expanded == Some(current.selected())) != expanded,
                    Button::Post => target
                        .is_none_or(|item| panel.favorites.contains(&item.post.object) != pinned),
                    Button::Audio => target.is_none_or(|item| {
                        panel.favorites.contains(&item.attachment.object) != sound
                    }),
                    _ => false,
                };
                if changed {
                    return;
                }
                view.feed_action(button, window, cx);
            };
            if button == Button::Close {
                let base =
                    command_button("feed-close".to_owned(), label, &self.buttons[i], cx, invoke);
                return kit::style_icon_button(base, Glyph::Close, false, false, false, t);
            }
            kit::style_button(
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
                style,
                t,
            )
        };
        styled
            .when_some(icon, |d, (glyph, ink)| {
                d.child(icons::render(glyph, IconSize::Sm, ink, t))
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
        let target = view.row_locator(source, row.occurrence)?;
        let chosen = target.attachment;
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
        let slot_name = |obj: u64| if obj.is_multiple_of(2) { "A" } else { "B" };
        let items = row
            .attachments
            .map(|item_id| {
                let name = slot_name(item_id.object);
                let focus = if selected && item_id == chosen {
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
        let click = move |host: &mut Desktop,
                          item: Locator,
                          window: &mut Window,
                          cx: &mut Context<Desktop>| {
            if host
                .feed
                .as_ref()
                .is_some_and(|p| p.owner.same_token(&owner))
            {
                host.select_feed_row(lane, version, item, window, cx);
            }
        };
        let weak = cx.weak_entity();
        let pointer = click.clone();
        let help = appearance.label(
            "这两段 12 秒的测试音由本机生成。声道每秒切换一次，A 较低，B 较高。选择附件后按回车试听。",
            "Two locally generated 12-second tones alternate channels every second. A is lower and B is higher. Press Enter to listen.",
        );
        let attachment_chips = row.attachments.into_iter().map(|item_id| {
            let name = slot_name(item_id.object);
            let is_chosen = selected && item_id == chosen;
            let is_starred = self.favorites.contains(&item_id.object);
            let item = Locator {
                attachment: item_id,
                ..target
            };
            let pick = click.clone();
            let accessible = click.clone();
            let weak = weak.clone();
            let id = format!("feed-{lane}-row-{}-audio-{name}", row.occurrence);
            let caption = appearance.label("选择附件", "Select audio");
            let (bg, border, fg) = if is_chosen {
                (t.surface_raised, t.line_strong, t.text)
            } else {
                (t.bg, t.line, t.text_muted)
            };
            div()
                .id(id.clone())
                .accessibility_id(id)
                .role(Role::Button)
                .aria_label(format!("#{} · {caption} {name}", row.occurrence))
                .aria_selected(is_chosen)
                .cursor_pointer()
                .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |v, _, w, cx| {
                    cx.stop_propagation();
                    pick(v, item, w, cx);
                }))
                .on_a11y_action(AccessibleAction::Click, move |_, w, cx| {
                    cx.stop_propagation();
                    let _ = weak.update(cx, |v, cx| accessible(v, item, w, cx));
                })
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
                .child(format!("{} {name}", appearance.label("附件", "Audio")))
                .child(
                    div()
                        .font_family(t.font_mono)
                        .text_size(t.text_xs)
                        .text_color(t.text_faint)
                        .child("12s"),
                )
                .when(is_starred, |chip| {
                    chip.child(icons::render(Glyph::StarFill, IconSize::Sm, t.accent, t))
                })
        });

        let mut about: Vec<(SharedString, bool)> =
            vec![(appearance.label("声音实验室", "Sound lab").into(), false)];
        for (shown, zh, en) in [
            (is_repost, "转发", "Repost"),
            (is_playing_row, "试听中", "Playing"),
            (has_draft, "草稿", "Draft"),
        ] {
            if shown {
                about.push((appearance.label(zh, en).into(), false));
            }
        }
        let card_group = "feed-card-row";
        let card = div()
            .relative()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(6.))
            .px(px(12.))
            .py(px(10.))
            .rounded(t.r_md)
            .when(!selected, |c| {
                c.group_hover(card_group, move |s| s.bg(t.hover))
            })
            .when(selected, |c| c.bg(t.selected))
            .child(
                kit::hbetween(8.)
                    .w_full()
                    .child(kit::facts(about, t).flex_1())
                    .when(post_starred, |v| {
                        v.child(icons::render(Glyph::StarFill, IconSize::Sm, t.accent, t))
                    }),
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
                let noun = appearance.label("附件", "Audio");
                let wave_desc = appearance.label(
                    " 波形，左右声道轮流每秒发出一次脉冲。",
                    " waveform. One pulse per second, alternating left and right.",
                );
                let wave_label = format!("{noun} {audio}{wave_desc}");
                let channels = format!(
                    "{noun} {audio} · {}",
                    appearance.label("左右声道脉冲波形", "Stereo L/R pulse")
                );
                let wave_facts = vec![
                    (channels.into(), false),
                    ("16 kHz".into(), false),
                    ("12s".into(), false),
                ];
                let wave_box = div()
                    .id(id.clone())
                    .accessibility_id(id)
                    .role(Role::Image)
                    .aria_label(wave_label)
                    .w_full()
                    .h(px(super::signal::HEIGHT as f32))
                    .flex_none()
                    .relative()
                    .overflow_hidden()
                    .child(
                        img(image)
                            .absolute()
                            .inset_0()
                            .size_full()
                            .object_fit(ObjectFit::Fill),
                    );
                r.child(
                    kit::vstack(4.)
                        .w_full()
                        .child(kit::facts(wave_facts, t))
                        .child(wave_box),
                )
            })
            .child(
                kit::hstack(6.)
                    .w_full()
                    .flex_wrap()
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
                .on_click(cx.listener(move |v, _, w, cx| pointer(v, target, w, cx)))
                .on_a11y_action(AccessibleAction::Click, move |_, w, cx| {
                    let _ = weak.update(cx, |v, cx| click(v, target, w, cx));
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
                        let Some(last) = f.rows().len().checked_sub(1) else {
                            return;
                        };
                        let i = f
                            .index(panel.reading.views[lane].selected())
                            .unwrap_or_default()
                            .saturating_add_signed(delta)
                            .min(last);
                        if let Some(item) =
                            panel.reading.views[lane].row_locator(f, f.rows()[i].occurrence)
                        {
                            panel.reveal(lane, i);
                            host.select_feed_row(lane, version, item, window, cx);
                        }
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
                        let t = host.appearance.tokens();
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
            div()
                .w_full()
                .flex_none()
                .px(t.sp_3)
                .py(px(5.))
                .bg(t.surface)
                .border_b_1()
                .border_color(t.line)
                .text_size(t.text_xs)
                .font_weight(FontWeight::MEDIUM)
                .text_color(if active_lane { t.text } else { t.text_dim })
                .child(label)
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
        version: Version,
        item: Locator,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if window.is_window_active()
            && window.is_visible()
            && self.feed_live()
            && let Some(p) = &mut self.feed
            && p.editor.is_none()
            && lane < p.count()
            && p.reading.views[lane]
                .select_current(&p.reading.source, version, item)
                .is_ok()
        {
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
        let t = appearance.tokens();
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
                    .child(kit::empty_state_card(
                        Some(Glyph::Info),
                        hint,
                        None,
                        Vec::new(),
                        t,
                    ))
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
                    .child(
                        kit::ellipsis_text(appearance.label("合成信息流", "Sample feed"))
                            .font_weight(FontWeight::MEDIUM)
                            .text_size(t.text_md)
                            .text_color(t.text),
                    )
                    .child(kit::facts(
                        vec![
                            (appearance.label("离线", "Offline").into(), false),
                            (
                                format!("{row_count} {}", appearance.label("条", "rows")).into(),
                                false,
                            ),
                        ],
                        t,
                    )),
            )
            .child(panel.button(0, appearance, t, cx))
            .child(panel.button(BUTTONS.len() - 1, appearance, t, cx))
            .when(DRAWS_CAPTION, |v| {
                v.child(self.window_caption(t, window, cx))
            });

        let buttons_in = |range: std::ops::Range<usize>| {
            kit::hstack(5.)
                .flex_wrap()
                .children(range.map(|i| panel.button(i, appearance, t, cx)))
        };
        let list_toolbar = kit::hstack(5.)
            .flex_wrap()
            .flex_none()
            .px(t.sp_3)
            .py(px(6.))
            .bg(t.bg)
            .border_b_1()
            .border_color(t.line)
            .children((1..6).map(|i| panel.button(i, appearance, t, cx)))
            .child(kit::dock_sep(t))
            .children((6..9).map(|i| panel.button(i, appearance, t, cx)));

        let player_strip = kit::hbetween(8.)
            .flex_wrap()
            .flex_none()
            .px(t.sp_3)
            .py(px(7.))
            .bg(t.surface)
            .border_t_1()
            .border_color(t.line_strong)
            .child(buttons_in(9..13))
            .child(
                kit::hstack(6.).flex_wrap().children(
                    (13..BUTTONS.len() - 1)
                        .filter(|&i| BUTTONS[i] != Button::Back || panel.trip.is_some())
                        .map(|i| panel.button(i, appearance, t, cx)),
                ),
            );

        let status_label = panel.status.unwrap_or(appearance.label(
            "上下键选择帖子，左右键切换附件，回车试听，Esc 返回。",
            "Up and Down select a post. Left and Right switch audio. Enter plays and Esc returns.",
        ));
        let status_color = if panel.status.is_some() || panel.trip.is_some() {
            t.text_muted
        } else {
            t.text_dim
        };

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
                        .text_size(t.text_xs)
                        .text_color(status_color)
                        .child(status_label),
                )
                .child(player_strip)
                .into_any_element(),
        )
    }
}
