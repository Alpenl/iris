use super::*;
use crate::ui::kit::{self, BadgeTone, ButtonSize, ButtonStyle, ButtonVariant, Glyph, IconSize};
use gpui::FontWeight;
use std::ops::Range;

fn display(path: &Path) -> String {
    let mut label = String::new();
    for ch in path.to_string_lossy().chars() {
        if iris_base::text::is_control_or_bidi(ch) || matches!(ch, '\u{2028}' | '\u{2029}') {
            label.extend(ch.escape_unicode());
        } else {
            label.push(ch);
        }
    }
    label
}

fn offline_review(group: &Path, count: usize, a: Appearance) -> String {
    let title = a.label("将以下目录标记为失联", "Mark this folder offline");
    let suffix = a.label(
        "个可用项目将标为失联。原文件、收藏和播放记录会保留。",
        if count == 1 {
            "item will go offline. Files, favorites and progress stay intact."
        } else {
            "items will go offline. Files, favorites and progress stay intact."
        },
    );
    format!("{title}\n{}\n{count} {suffix}", display(group))
}

impl Collection {
    fn labels(
        &self,
        action: LibraryAction,
        a: Appearance,
    ) -> (&'static str, &'static str, &'static str) {
        use LibraryAction::*;
        let (id, zh, en, spoken, description) = match action {
            Back if self.pending.is_some() || self.decision.is_some() => (
                "cancel",
                "取消",
                "Cancel",
                "取消并返回资料库",
                "Cancel and return to library",
            ),
            Back => ("back", "返回", "Back", "返回图库", "Back to Gallery"),
            Refresh => (
                "refresh",
                "刷新",
                "Refresh",
                "刷新资料记录，不扫描目录",
                "Refresh records without scanning folders",
            ),
            Filter => (
                "filter",
                self.scope.next().label(a),
                self.scope.next().label(a),
                "切换资料库筛选",
                "Switch library filter",
            ),
            BookmarksFilter if self.bookmarks_only => (
                "bookmarks",
                "全部",
                "All",
                "显示全部而非仅书签",
                "Show all instead of bookmarks only",
            ),
            BookmarksFilter => (
                "bookmarks",
                "书签",
                "Bookmarks",
                "仅显示书签项目",
                "Show bookmarked items only",
            ),
            Favorite => (
                "favorite",
                "收藏",
                "Favorite",
                "加入收藏",
                "Favorite this item",
            ),
            Unfavorite => (
                "unfavorite",
                "取消收藏",
                "Unstar",
                "取消收藏",
                "Unstar this item",
            ),
            Bookmark => (
                "bookmark",
                "书签",
                "Bookmark",
                "加入书签",
                "Bookmark this item",
            ),
            Unbookmark => (
                "unbookmark",
                "取消书签",
                "Unbookmark",
                "取消书签",
                "Remove bookmark",
            ),
            Open => (
                "open",
                "播放",
                "Play",
                "播放当前已授权项目",
                "Play from authorized folder",
            ),
            Offline => (
                "offline",
                "断开目录",
                "Offline",
                "查看标记此目录失联的影响",
                "Review marking this folder offline",
            ),
            File => (
                "file",
                "选文件",
                "File",
                "为失联项目选择新文件",
                "Choose a new file for this item",
            ),
            Folder => (
                "folder",
                "选目录",
                "Folder",
                "在所选目录仅核对此项的同名文件",
                "Choose a folder to check only this filename",
            ),
            Confirm if matches!(self.decision, Some(Decision::Offline { .. })) => (
                "confirm-offline",
                "确认断开",
                "Mark offline",
                "确认将目录标记为失联",
                "Mark offline for all items in this folder",
            ),
            Confirm => (
                "confirm-relink",
                "确认重联",
                "Relink",
                "确认所选文件重新关联",
                "Confirm relink to this file",
            ),
        };
        (id, a.label(zh, en), a.label(spoken, description))
    }

    fn option(
        &self,
        index: usize,
        a: Appearance,
        window: &Window,
        cx: &Context<Desktop>,
    ) -> Option<Stateful<Div>> {
        let t = a.tokens();
        let row = self.records.get(*self.visible.get(index)?)?;
        let offline = if row.available {
            ""
        } else {
            a.label("失联 · ", "Offline · ")
        };
        let favorite = if row.favorite {
            a.label("收藏 · ", "Favorite · ")
        } else {
            ""
        };
        let bookmarked = if row.bookmarked {
            a.label("书签 · ", "Bookmarked · ")
        } else {
            ""
        };
        let file_name = crate::startup::file_title(&row.path);
        let aria_title = format!("{offline}{favorite}{bookmarked}{file_name}");
        let dir = display(row.path.parent()?);
        let selected = index == self.cursor;
        let list_focused = self.focus.is_focused(window);
        let node = self.mount.option_node(index);
        let click = self.mount.clone();
        let select = click.clone();
        let weak = cx.weak_entity();
        Some(
            div()
                .id(("library-record", node))
                .accessibility_id(format!("library-item-{}", row.target.key.content.0))
                .role(Role::ListBoxOption)
                .aria_label(format!("{aria_title} · {dir}"))
                .aria_selected(selected)
                .aria_position_in_set(index)
                .aria_size_of_set(self.visible.len())
                .when(selected && list_focused, |el| el.aria_active_descendant())
                .relative()
                .flex()
                .flex_col()
                .justify_center()
                .gap(px(2.))
                .h(px(ROW_HEIGHT))
                .pl(px(10.))
                .pr(px(10.))
                .w_full()
                .rounded(t.r_sm)
                .overflow_hidden()
                .cursor_pointer()
                .when(selected, |el| {
                    el.bg(t.selected)
                        .text_color(t.text)
                        .child(kit::active_accent_bar(t))
                        .when(list_focused, |el| el.child(kit::kb_focus_ring_overlay(t)))
                })
                .when(!selected, |el| {
                    el.text_color(if row.available {
                        t.text_muted
                    } else {
                        t.text_dim
                    })
                    .hover(move |s| s.bg(t.hover).text_color(t.text))
                })
                .active(move |s| s.bg(t.selected))
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .flex()
                        .items_center()
                        .gap(px(5.))
                        .child(
                            kit::ellipsis_text(file_name)
                                .flex_1()
                                .text_size(t.text_sm)
                                .when(selected, |el| el.font_weight(FontWeight::MEDIUM)),
                        )
                        .when(row.favorite, |el| {
                            el.child(kit::icons::render_px(Glyph::StarFill, px(11.), t.accent))
                        })
                        .when(row.bookmarked, |el| {
                            el.child(kit::icons::render_px(Glyph::Bookmark, px(11.), t.accent))
                        })
                        .when(!row.available, |el| {
                            el.child(kit::badge(a.label("失联", "Offline"), BadgeTone::Danger, t))
                        }),
                )
                .child(
                    div()
                        .w_full()
                        .font_family(t.font_mono)
                        .text_size(t.text_xs)
                        .text_color(t.text_faint)
                        .truncate()
                        .child(dir),
                )
                .on_click(cx.listener(move |desktop, _, window, cx| {
                    desktop.collection_select(&click, index, Some(node), window, cx)
                }))
                .on_a11y_action(AccessibleAction::Click, move |_, window, cx| {
                    let _ = weak.update(cx, |desktop, cx| {
                        desktop.collection_select(&select, index, Some(node), window, cx)
                    });
                }),
        )
    }

    fn listing(&self, a: Appearance, cx: &Context<Desktop>) -> Stateful<Div> {
        let t = a.tokens();
        let keys = if self.visible.is_empty() {
            if self.records.is_empty() {
                a.label(
                    "在图库添加目录后，这里会显示已登记的本地媒体。",
                    "Add a folder in Gallery to see registered local media.",
                )
            } else {
                a.label("没有符合筛选的项目", "No matching items")
            }
        } else {
            a.label(
                "上下键选择，空格切换收藏，回车播放或为失联项选择文件，Esc 返回。",
                "Arrows select. Space toggles favorites. Enter plays or locates a file. Esc returns.",
            )
        };
        let mut options = div()
            .id(&self.focus)
            .track_focus(&self.focus)
            .accessibility_id("library-records")
            .role(Role::ListBox)
            .aria_label(format!(
                "{} · {}",
                a.label("本地资料库", "Local library"),
                self.scope.label(a)
            ))
            .aria_orientation(Orientation::Vertical)
            .aria_size_of_set(self.visible.len())
            .aria_description(keys)
            .w_full()
            .flex_1()
            .min_h_0()
            .overflow_hidden()
            .bg(t.surface)
            .border_1()
            .border_color(rgba(0))
            .focus_visible(move |el| el.border_color(t.accent));
        if self.visible.is_empty() {
            return options.flex().items_center().justify_center().child(
                div()
                    .w_full()
                    .px(px(16.))
                    .py(px(12.))
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(8.))
                    .child(kit::icons::render(
                        Glyph::Star,
                        IconSize::Lg,
                        t.text_faint,
                        t,
                    ))
                    .child(
                        div()
                            .text_center()
                            .text_size(t.text_sm)
                            .text_color(t.text_dim)
                            .child(keys),
                    ),
            );
        }
        for (action, key) in [
            (AccessibleAction::ScrollUp, "pageup"),
            (AccessibleAction::ScrollDown, "pagedown"),
        ] {
            let weak = cx.weak_entity();
            let mount = self.mount.clone();
            options = options.on_a11y_action(action, move |_, window, cx| {
                let _ = weak.update(cx, |desktop, cx| {
                    desktop.collection_move(&mount, key, window, cx)
                });
            });
        }
        let mount = self.mount.clone();
        options.child(
            uniform_list(
                "library-options",
                self.visible.len(),
                cx.processor(move |desktop, range: Range<usize>, window, cx| {
                    let Some(view) = desktop
                        .gallery
                        .collection
                        .as_ref()
                        .filter(|v| v.mount.same(&mount))
                    else {
                        return Vec::new();
                    };
                    view.mount.stage(range.clone());
                    range
                        .filter_map(|index| view.option(index, a, window, cx))
                        .collect::<Vec<_>>()
                }),
            )
            .track_scroll(&self.scroll)
            .size_full(),
        )
    }

    fn review(&self, decision: &Decision, a: Appearance) -> String {
        match decision {
            Decision::Offline { group, count, .. } => offline_review(group, *count, a),
            Decision::Link(choice) => {
                let (key, path) = choice.target();
                let Some(original) = self.selected().filter(|r| r.target.key == key) else {
                    return a
                        .label("项目已变化，请取消", "Item changed. Cancel.")
                        .into();
                };
                let before = a.label("原位置", "Previous location");
                let after = a.label("新位置", "New location");
                let note = a.label(
                    "文件内容相符。仅重新关联这一项。",
                    "Content matches. Relink this item only.",
                );
                format!(
                    "{before}\n{}\n{after}\n{}\n{note}",
                    display(&original.path),
                    display(path)
                )
            }
        }
    }

    fn review_card(&self, decision: &Decision, a: Appearance) -> Div {
        let t = a.tokens();
        let note = self.review(decision, a);
        let is_offline = matches!(decision, Decision::Offline { .. });
        let accent_col = if is_offline { t.danger } else { t.accent };
        let path_box = |label: &'static str, value: String| {
            div()
                .w_full()
                .flex()
                .flex_col()
                .gap(px(3.))
                .child(
                    div()
                        .text_size(t.text_xs)
                        .text_color(t.text_dim)
                        .child(label),
                )
                .child(
                    div()
                        .w_full()
                        .px(px(8.))
                        .py(px(5.))
                        .rounded(t.r_sm)
                        .bg(t.surface)
                        .border_1()
                        .border_color(t.line)
                        .font_family(t.font_mono)
                        .text_size(t.text_xs)
                        .text_color(t.text)
                        .child(value),
                )
        };
        let card = div()
            .id("library-review")
            .role(Role::Status)
            .aria_label(note.clone())
            .w_full()
            .flex_1()
            .min_h_0()
            .overflow_scroll()
            .p(px(10.))
            .rounded(t.r_md)
            .bg(t.bg)
            .border_1()
            .border_color(if is_offline { t.danger } else { t.line_strong })
            .flex()
            .flex_col()
            .gap(px(8.));

        let card = match decision {
            Decision::Offline { group, count, .. } => {
                let suffix = a.label(
                    "个可用项目将标为失联。原文件、收藏和播放记录会保留。",
                    if *count == 1 {
                        "item will go offline. Files, favorites and progress stay intact."
                    } else {
                        "items will go offline. Files, favorites and progress stay intact."
                    },
                );
                card.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .child(kit::icons::render(Glyph::Info, IconSize::Sm, accent_col, t))
                        .child(
                            div()
                                .font_weight(FontWeight::MEDIUM)
                                .text_size(t.text_sm)
                                .text_color(accent_col)
                                .child(a.label("将以下目录标记为失联", "Mark this folder offline")),
                        ),
                )
                .child(path_box(a.label("受影响目录", "Folder"), display(group)))
                .child(
                    div()
                        .px(px(8.))
                        .py(px(6.))
                        .rounded(t.r_sm)
                        .bg(t.danger_tint)
                        .border_1()
                        .border_color(t.danger)
                        .text_size(t.text_xs)
                        .text_color(t.text)
                        .child(format!("{count} {suffix}")),
                )
            }
            Decision::Link(choice) => {
                let (key, path) = choice.target();
                if let Some(original) = self.selected().filter(|r| r.target.key == key) {
                    card.child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .child(kit::icons::render(Glyph::Link, IconSize::Sm, accent_col, t))
                            .child(
                                div()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_size(t.text_sm)
                                    .text_color(t.text)
                                    .child(a.label("核对重新关联", "Confirm relink")),
                            ),
                    )
                    .child(path_box(
                        a.label("原位置", "Previous location"),
                        display(&original.path),
                    ))
                    .child(path_box(a.label("新位置", "New location"), display(path)))
                    .child(
                        div()
                            .px(px(8.))
                            .py(px(6.))
                            .rounded(t.r_sm)
                            .bg(t.accent_tint)
                            .border_1()
                            .border_color(t.accent)
                            .text_size(t.text_xs)
                            .text_color(t.text)
                            .child(a.label(
                                "文件内容相符。仅重新关联这一项。",
                                "Content matches. Relink this item only.",
                            )),
                    )
                } else {
                    card.child(div().text_size(t.text_sm).text_color(t.danger).child(note))
                }
            }
        };

        div()
            .flex_1()
            .min_h_0()
            .w_full()
            .p(px(8.))
            .flex()
            .flex_col()
            .child(card)
    }

    pub(in crate::ui::gallery) fn render(&self, a: Appearance, cx: &Context<Desktop>) -> Div {
        let t = a.tokens();
        let scope_tone = if self.scope == Scope::All {
            BadgeTone::Neutral
        } else if self.scope == Scope::Missing {
            BadgeTone::Danger
        } else {
            BadgeTone::Accent
        };
        let mut body = div()
            .flex()
            .flex_col()
            .size_full()
            .bg(t.surface)
            .font_family(t.font_ui)
            .text_color(t.text)
            .child(
                div()
                    .flex_none()
                    .w_full()
                    .min_h(px(34.))
                    .px(px(10.))
                    .py(px(5.))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(6.))
                    .bg(t.bg)
                    .border_b_1()
                    .border_color(t.line)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .child(div().flex_none().size(px(6.)).bg(t.accent))
                            .child(
                                kit::ellipsis_text(a.label("资料库", "Library"))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_size(t.text_sm)
                                    .text_color(t.text),
                            )
                            .child(kit::badge(self.scope.label(a), scope_tone, t))
                            .when(self.bookmarks_only, |el| {
                                el.child(kit::badge(
                                    a.label("书签", "Bookmarks"),
                                    BadgeTone::Accent,
                                    t,
                                ))
                            }),
                    )
                    .child(kit::badge(
                        self.visible.len().to_string(),
                        BadgeTone::Neutral,
                        t,
                    )),
            );

        if let Some(decision) = &self.decision {
            body = body.child(self.review_card(decision, a));
        } else if self.pending.is_none() {
            body = body.child(self.listing(a, cx));
        } else {
            body = body.child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(kit::icons::render(
                        Glyph::Refresh,
                        IconSize::Lg,
                        t.text_faint,
                        t,
                    )),
            );
        }

        let message = if let Some((zh, en)) = self.status {
            a.label(zh, en)
        } else if self.visible.is_empty() {
            a.label(
                "可刷新资料库或切换筛选。",
                "Refresh the library or switch filters.",
            )
        } else if self.selected().is_some_and(|r| !r.available) {
            a.label(
                "选目录只核对这一项的同名文件。",
                "Folder checks this filename only.",
            )
        } else {
            a.label(
                "空格切换收藏，回车播放",
                "Space toggles favorite. Enter plays.",
            )
        };
        if self.decision.is_none() {
            body = body.child(
                div()
                    .id("library-status")
                    .role(Role::Status)
                    .aria_label(message)
                    .flex_none()
                    .w_full()
                    .px(px(10.))
                    .py(px(5.))
                    .bg(t.bg)
                    .border_t_1()
                    .border_color(t.line)
                    .text_size(t.text_xs)
                    .text_color(t.text_dim)
                    .child(message),
            );
        }

        let mut footer = div()
            .flex_none()
            .w_full()
            .p(px(6.))
            .flex()
            .flex_col()
            .gap(px(4.))
            .bg(t.bg)
            .border_t_1()
            .border_color(t.line);
        for line in self.buttons.chunks(3) {
            footer = footer.child(div().flex().w_full().flex_none().gap(px(4.)).children(
                line.iter().map(|&(action, ref focus)| {
                    let (id, caption, label) = self.labels(action, a);
                    let spoken = if action == LibraryAction::Filter {
                        format!("{label} · {caption}")
                    } else {
                        label.to_owned()
                    };
                    let origin = focus.clone();
                    let variant = match action {
                        LibraryAction::Confirm
                            if matches!(self.decision, Some(Decision::Offline { .. })) =>
                        {
                            ButtonVariant::Danger
                        }
                        LibraryAction::Confirm | LibraryAction::Open => ButtonVariant::Primary,
                        LibraryAction::Offline => ButtonVariant::Danger,
                        LibraryAction::BookmarksFilter if self.bookmarks_only => {
                            ButtonVariant::Chip
                        }
                        _ => ButtonVariant::Secondary,
                    };
                    let selected = action == LibraryAction::BookmarksFilter && self.bookmarks_only;
                    kit::style_button(
                        command_button(
                            format!("library-{id}"),
                            spoken,
                            focus,
                            cx,
                            move |desktop, window, cx| {
                                if desktop.gallery.collection.as_ref().is_some_and(|v| {
                                    v.buttons
                                        .iter()
                                        .any(|(cmd, handle)| *cmd == action && *handle == origin)
                                }) {
                                    desktop.collection_action(action, window, cx);
                                }
                            },
                        ),
                        ButtonStyle::new(variant, ButtonSize::Xs).selected(selected),
                        t,
                    )
                    .flex_1()
                    .min_w_0()
                    .h(px(24.))
                    .px(px(6.))
                    .child(div().min_w_0().truncate().child(caption))
                }),
            ));
        }
        body.child(footer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disconnect_count_and_path_are_unambiguous_in_either_language() {
        let zh = Appearance::default();
        let mut en = zh;
        en.apply(crate::ui::kit::Change::Language);
        let path = Path::new("本地 ⭐");
        assert_eq!(
            offline_review(path, 2, zh),
            "将以下目录标记为失联\n本地 ⭐\n2 个可用项目将标为失联。原文件、收藏和播放记录会保留。"
        );
        for (count, summary) in [
            (1, "1 item will go offline."),
            (2, "2 items will go offline."),
        ] {
            let message = offline_review(path, count, en);
            assert!(message.starts_with("Mark this folder offline\n本地 ⭐\n"));
            assert!(message.contains(summary));
            assert!(message.contains("Files, favorites and progress stay intact."));
        }
        let untrusted = Path::new("演出\n1 item\u{202e}abc");
        for a in [zh, en] {
            let message = offline_review(untrusted, 2, a);
            assert_eq!(message.lines().count(), 3);
            assert!(!message.contains('\u{202e}'));
        }
    }
}
