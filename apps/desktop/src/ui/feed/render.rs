use super::{BUTTONS, Button, Desktop, Panel};
use crate::{
    platform::{TITLE_HEIGHT, TITLE_INSET},
    ui::kit::{Appearance, command_button},
};
use gpui::{
    AccessibleAction, AnyElement, Context, Div, ObjectFit, Orientation, Role, Stateful, Window,
    div, img, list, prelude::*, px, rgb, rgba,
};
use iris_app::feed::Row;

impl Panel {
    fn button(&self, i: usize, appearance: Appearance, cx: &Context<Desktop>) -> Stateful<Div> {
        let colors = appearance.colors();
        let button = BUTTONS[i];
        let lane = self.reading.active;
        let source = &self.reading.source;
        let view = &self.reading.views[lane];
        let target = view.locator(source);
        let pinned = target.is_some_and(|t| self.favorites.contains(&t.post.object));
        let sound = target.is_some_and(|t| self.favorites.contains(&t.attachment.object));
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
            self.trip.as_ref().map(|t| t.label(appearance))
        } else {
            None
        }
        .unwrap_or_else(|| caption.to_owned());
        let owner = self.owner.clone();
        let version = source.version();
        let trip = self.trip.as_ref().map(|t| t.owner.clone());
        let disabled = self.disabled(button);
        if disabled {
            return div()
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
                })
                .flex_none()
                .px(px(7.))
                .py(px(5.))
                .opacity(0.6)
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
        command_button(
            format!("feed-{name}"),
            label.clone(),
            &self.buttons[i],
            cx,
            invoke.clone(),
        )
        .flex_none()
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
        })
        .cursor_pointer()
        .px(px(6.))
        .py(px(4.))
        .rounded(px(4.))
        .border_1()
        .border_color(rgba(0))
        .hover(move |v| v.bg(rgb(colors.hover)))
        .focus_visible(move |v| v.border_color(rgb(colors.accent)))
        .when(matches!(button, Button::Play | Button::Back), |v| {
            v.text_color(rgb(colors.accent))
        })
        .child(label)
    }

    fn row(
        &self,
        lane: usize,
        index: usize,
        appearance: Appearance,
        window: &Window,
        cx: &Context<Desktop>,
    ) -> Option<AnyElement> {
        let colors = appearance.colors();
        let source = &self.reading.source;
        let row = *source.rows().get(index)?;
        let view = &self.reading.views[lane];
        let selected = view.selected() == row.occurrence;
        let expanded = view.expanded == Some(row.occurrence);
        let preview = self.previews[lane]
            .as_ref()
            .filter(|_| expanded)
            .and_then(|job| job.for_row(row));
        let chosen = view.locator(source).map(|item| item.attachment);
        let id = format!("feed-{lane}-row-{}", row.occurrence);
        let title = row.caption();
        let mut label = if self.favorites.contains(&row.post.object) {
            format!("{title} · {}", appearance.label("已收藏", "Starred"))
        } else {
            title
        };
        if view.draft(source, row).is_some() {
            label.push_str(appearance.label(" · 有草稿", " · Draft"));
        }
        let items = row
            .attachments
            .map(|id| {
                let name = if id.object.is_multiple_of(2) {
                    "A"
                } else {
                    "B"
                };
                let focus = if selected && Some(id) == chosen {
                    appearance.label("选中 ", "Selected ")
                } else {
                    ""
                };
                let star = if self.favorites.contains(&id.object) {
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
        Some(
            div()
                .id(id.clone())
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
                .flex()
                .flex_col()
                .w_full()
                .gap(px(6.))
                .px(px(13.))
                .py(px(10.))
                .border_l_2()
                .border_b_1()
                .border_color(rgb(colors.line))
                .cursor_pointer()
                .hover(move |r| r.bg(rgb(colors.hover)))
                .when(selected, |r| {
                    r.bg(rgb(colors.hover)).border_color(rgb(colors.accent))
                })
                .child(
                    div()
                        .text_color(rgb(colors.muted))
                        .text_size(px(appearance.metrics().small))
                        .child(format!(
                            "{}   ·   {}{}",
                            appearance.label("声音实验室", "Sound lab"),
                            row.occurrence,
                            if row.occurrence != row.post.object {
                                appearance.label("   转发", "   Repost")
                            } else {
                                ""
                            }
                        )),
                )
                .child(div().w_full().truncate().child(label))
                .when(expanded, |r| r.child(div().w_full().child(help)))
                .when_some(preview, |r, (image, audio)| {
                    let id = format!("feed-{lane}-wave-{}", row.occurrence);
                    let label = if appearance.english() {
                        format!("Audio {audio} waveform. One pulse per second, alternating left and right.")
                    } else {
                        format!("附件 {audio} 波形，左右声道轮流每秒发出一次脉冲。")
                    };
                    r.child(div().id(id.clone()).accessibility_id(id)
                        .role(Role::Image).aria_label(label)
                        .w_full().h(px(super::signal::HEIGHT as f32)).flex_none()
                        .child(img(image).size_full().object_fit(ObjectFit::Contain)))
                })
                .child(
                    div()
                        .w_full()
                        .truncate()
                        .text_color(rgb(if selected {
                            colors.accent
                        } else {
                            colors.muted
                        }))
                        .child(items),
                )
                .into_any_element(),
        )
    }

    fn lane(&self, lane: usize, appearance: Appearance, cx: &Context<Desktop>) -> Stateful<Div> {
        let colors = appearance.colors();
        let source = &self.reading.source;
        let state = self.lists[lane].clone();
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
            .aria_description(appearance.label("上下移动，左右切换附件，空格展开，回车试听，Esc 返回。", "Move with Up and Down. Left and Right switch audio. Space expands a row, Enter plays and Esc returns."))
            .border_1()
            .border_color(rgb(if self.reading.active == lane {
                colors.line
            } else {
                colors.window
            }))
            .focus_visible(move |v| v.border_color(rgb(colors.accent)))
            .flex_1()
            .min_w_0()
            .min_h_0()
            .overflow_hidden();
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
        body.relative()
            .child(
                list(
                    state,
                    cx.processor(move |host, index: usize, window, cx| {
                        host.feed
                            .as_ref()
                            .filter(|p| {
                                host.feed_live()
                                    && p.editor.is_none()
                                    && p.owner.same_token(&owner)
                                    && lane < p.count()
                            })
                            .and_then(|p| p.row(lane, index, host.appearance, window, cx))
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
            )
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

    pub(in crate::ui) fn feed_overlay(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let panel = self.feed.as_ref()?;
        let appearance = self.appearance;
        let colors = appearance.colors();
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
                    .bg(rgb(colors.window))
                    .text_color(rgb(colors.text))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(hint)
                    .into_any_element(),
            );
        }
        if let Some(editor) = &panel.editor {
            return Some(editor.render(appearance, cx));
        }
        let header = div()
            .flex()
            .items_center()
            .flex_none()
            .gap(px(4.))
            .h(px(appearance.metrics().title_height(TITLE_HEIGHT)))
            .pl(px(TITLE_INSET))
            .pr(px(8.))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .child(appearance.label("合成信息流 · 离线", "Offline sample feed")),
            )
            .child(panel.button(0, appearance, cx))
            .child(panel.button(BUTTONS.len() - 1, appearance, cx));
        let bar = |range: std::ops::Range<usize>| {
            div()
                .flex()
                .items_center()
                .flex_wrap()
                .flex_none()
                .px(px(8.))
                .gap(px(3.))
                .py(px(3.))
                .bg(rgb(colors.panel))
                .children(
                    range
                        .filter(|&i| BUTTONS[i] != Button::Back || panel.trip.is_some())
                        .map(|i| panel.button(i, appearance, cx)),
                )
        };
        let label = panel.status.unwrap_or(appearance.label(
            "上下键选择帖子，左右键切换附件，回车试听，Esc 返回。",
            "Up and Down select a post. Left and Right switch audio. Enter plays and Esc returns.",
        ));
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
                .text_size(px(appearance.metrics().text))
                .text_color(rgb(colors.text))
                .bg(rgb(colors.window))
                .child(header)
                .child(bar(1..9))
                .child(
                    div()
                        .flex()
                        .flex_1()
                        .min_h_0()
                        .children((0..panel.count()).map(|i| panel.lane(i, appearance, cx))),
                )
                .child(
                    div()
                        .id("feed-status")
                        .accessibility_id("feed-status")
                        .role(Role::Status)
                        .aria_label(label)
                        .text_color(rgb(colors.muted))
                        .text_size(px(appearance.metrics().small))
                        .px(px(12.))
                        .py(px(3.))
                        .child(label),
                )
                .child(bar(9..BUTTONS.len() - 1))
                .into_any_element(),
        )
    }
}
