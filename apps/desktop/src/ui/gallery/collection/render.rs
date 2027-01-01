use super::*;
use crate::ui::gallery::panel::{
    ListOptionSpec, bind_page_scroll, empty_list_view, listbox_frame, listbox_option,
    subview_action_button, subview_footer_bar, subview_header_bar, subview_review_frame,
    subview_status_bar,
};
use crate::ui::kit::{self, ButtonVariant, Glyph, IconSize};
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

fn offline_impact(count: usize, a: Appearance) -> String {
    let suffix = a.label(
        "个可用项目将标为失联。原文件、收藏和播放记录会保留。",
        if count == 1 {
            "item will go offline. Files, favorites and progress stay intact."
        } else {
            "items will go offline. Files, favorites and progress stay intact."
        },
    );
    format!("{count} {suffix}")
}

fn offline_review(group: &Path, count: usize, a: Appearance) -> String {
    let title = a.label("将以下目录标记为失联", "Mark this folder offline");
    format!("{title}\n{}\n{}", display(group), offline_impact(count, a))
}

impl Collection {
    fn labels(
        &self,
        action: LibraryAction,
        a: Appearance,
    ) -> (&'static str, &'static str, &'static str) {
        use LibraryAction::*;
        let canceling = self.pending.is_some() || self.decision.is_some();
        let offline = matches!(self.decision, Some(Decision::Offline { .. }));
        let next_scope = self.scope.next().label(a);
        let (id, caption) = match action {
            Back if canceling => ("cancel", a.label("取消", "Cancel")),
            Back => ("back", a.label("返回", "Back")),
            Refresh => ("refresh", a.label("刷新", "Refresh")),
            Filter => ("filter", next_scope),
            BookmarksFilter if self.bookmarks_only => ("bookmarks", a.label("全部", "All")),
            BookmarksFilter => ("bookmarks", a.label("书签", "Bookmarks")),
            Favorite => ("favorite", a.label("收藏", "Favorite")),
            Unfavorite => ("unfavorite", a.label("取消收藏", "Unstar")),
            Bookmark => ("bookmark", a.label("书签", "Bookmark")),
            Unbookmark => ("unbookmark", a.label("取消书签", "Unbookmark")),
            Open => ("open", a.label("播放", "Play")),
            Offline => ("offline", a.label("断开目录", "Offline")),
            File => ("file", a.label("选文件", "File")),
            Folder => ("folder", a.label("选目录", "Folder")),
            Confirm if offline => ("confirm-offline", a.label("确认断开", "Mark offline")),
            Confirm => ("confirm-relink", a.label("确认重联", "Relink")),
        };
        let desc = match action {
            Back if canceling => a.label("取消并返回资料库", "Cancel and return to library"),
            Back => a.label("返回图库", "Back to Gallery"),
            Refresh => a.label(
                "刷新资料记录，不扫描目录",
                "Refresh records without scanning folders",
            ),
            Filter => a.label("切换资料库筛选", "Switch library filter"),
            BookmarksFilter if self.bookmarks_only => {
                a.label("显示全部而非仅书签", "Show all instead of bookmarks only")
            }
            BookmarksFilter => a.label("仅显示书签项目", "Show bookmarked items only"),
            Favorite => a.label("加入收藏", "Favorite this item"),
            Unfavorite => a.label("取消收藏", "Unstar this item"),
            Bookmark => a.label("加入书签", "Bookmark this item"),
            Unbookmark => a.label("取消书签", "Remove bookmark"),
            Open => a.label("播放当前已授权项目", "Play from authorized folder"),
            Offline => a.label(
                "查看标记此目录失联的影响",
                "Review marking this folder offline",
            ),
            File => a.label("为失联项目选择新文件", "Choose a new file for this item"),
            Folder => a.label(
                "在所选目录仅核对此项的同名文件",
                "Choose a folder to check only this filename",
            ),
            Confirm if offline => a.label(
                "确认将目录标记为失联",
                "Mark offline for all items in this folder",
            ),
            Confirm => a.label("确认所选文件重新关联", "Confirm relink to this file"),
        };
        (id, caption, desc)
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
        let file_name = crate::startup::file_title(&row.path);
        let mut aria_title = String::new();
        for (shown, zh, en) in [
            (!row.available, "失联 · ", "Offline · "),
            (row.favorite, "收藏 · ", "Favorite · "),
            (row.bookmarked, "书签 · ", "Bookmarked · "),
        ] {
            if shown {
                aria_title.push_str(a.label(zh, en));
            }
        }
        aria_title.push_str(&file_name);
        let dir = display(row.path.parent()?);
        let selected = index == self.cursor;
        let node = self.mount.option_node(index);
        let click = self.mount.clone();
        let spec = ListOptionSpec {
            id: ("library-record", node),
            a11y_id: format!("library-item-{}", row.target.key.content.0),
            aria_label: format!("{aria_title} · {dir}"),
            index,
            size: self.visible.len(),
            selected,
            list_focused: self.focus.is_focused(window),
            height: ROW_HEIGHT,
            unselected_color: if row.available {
                t.text_muted
            } else {
                t.text_dim
            },
        };
        let title_row = kit::hstack(5.)
            .w_full()
            .min_w_0()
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
                el.child(kit::facts(
                    vec![(a.label("失联", "Offline").into(), true)],
                    t,
                ))
            });
        let dir_row = div()
            .w_full()
            .font_family(t.font_mono)
            .text_size(t.text_xs)
            .text_color(t.text_faint)
            .truncate()
            .child(dir);
        Some(
            listbox_option(spec, t, window, cx, move |d, w, cx| {
                d.collection_select(&click, index, Some(node), w, cx)
            })
            .flex_col()
            .justify_center()
            .gap(px(2.))
            .child(title_row)
            .child(dir_row),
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
        let options = listbox_frame(
            &self.focus,
            "library-records",
            format!(
                "{} · {}",
                a.label("本地资料库", "Local library"),
                self.scope.label(a)
            ),
            self.visible.len(),
            t,
        )
        .aria_description(keys);
        if self.visible.is_empty() {
            return options
                .flex()
                .items_center()
                .justify_center()
                .child(empty_list_view(Glyph::Star, keys, t));
        }
        let scroll_mount = self.mount.clone();
        let options = bind_page_scroll(options, cx, move |desktop, key, window, cx| {
            desktop.collection_move(&scroll_mount, key, window, cx)
        });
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
            .px(px(4.))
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
            kit::vstack(3.)
                .w_full()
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
        let head = |glyph, icon_col, text_col, title: &'static str| {
            kit::hstack(6.)
                .child(kit::icons::render(glyph, IconSize::Sm, icon_col, t))
                .child(
                    div()
                        .font_weight(FontWeight::MEDIUM)
                        .text_size(t.text_sm)
                        .text_color(text_col)
                        .child(title),
                )
        };
        let callout = |bg, border, text: String| {
            div()
                .px(px(8.))
                .py(px(6.))
                .rounded(t.r_sm)
                .bg(bg)
                .border_1()
                .border_color(border)
                .text_size(t.text_xs)
                .text_color(t.text)
                .child(text)
        };
        subview_review_frame(
            "library-review",
            note.clone(),
            is_offline,
            t,
            |card| match decision {
                Decision::Offline { group, count, .. } => card
                    .child(head(
                        Glyph::Info,
                        accent_col,
                        accent_col,
                        a.label("将以下目录标记为失联", "Mark this folder offline"),
                    ))
                    .child(path_box(a.label("受影响目录", "Folder"), display(group)))
                    .child(callout(t.danger_tint, t.danger, offline_impact(*count, a))),
                Decision::Link(choice) => {
                    let (key, path) = choice.target();
                    if let Some(original) = self.selected().filter(|r| r.target.key == key) {
                        let msg = a.label(
                            "文件内容相符。仅重新关联这一项。",
                            "Content matches. Relink this item only.",
                        );
                        card.child(head(
                            Glyph::Link,
                            accent_col,
                            t.text,
                            a.label("核对重新关联", "Confirm relink"),
                        ))
                        .child(path_box(
                            a.label("原位置", "Previous location"),
                            display(&original.path),
                        ))
                        .child(path_box(a.label("新位置", "New location"), display(path)))
                        .child(callout(
                            t.accent_tint,
                            t.accent,
                            msg.into(),
                        ))
                    } else {
                        card.child(div().text_size(t.text_sm).text_color(t.danger).child(note))
                    }
                }
            },
        )
    }

    pub(in crate::ui::gallery) fn render(&self, a: Appearance, cx: &Context<Desktop>) -> Div {
        let t = a.tokens();
        let mut tags = vec![(self.scope.label(a).into(), false)];
        if self.bookmarks_only {
            tags.push((a.label("书签", "Bookmarks").into(), false));
        }
        let header_left = kit::hstack(6.)
            .flex_1()
            .min_w_0()
            .child(
                kit::ellipsis_text(a.label("资料库", "Library"))
                    .font_weight(FontWeight::MEDIUM)
                    .text_size(t.text_sm)
                    .text_color(t.text),
            )
            .child(kit::facts(tags, t));
        let content = if let Some(decision) = &self.decision {
            self.review_card(decision, a).into_any_element()
        } else if self.pending.is_none() {
            self.listing(a, cx).into_any_element()
        } else {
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
                ))
                .into_any_element()
        };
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
        let footer =
            subview_footer_bar(t).children(self.buttons.iter().map(|&(action, ref focus)| {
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
                    LibraryAction::BookmarksFilter if self.bookmarks_only => ButtonVariant::Chip,
                    _ => ButtonVariant::Secondary,
                };
                let selected = action == LibraryAction::BookmarksFilter && self.bookmarks_only;
                subview_action_button(
                    (format!("library-{id}"), spoken, caption),
                    focus,
                    (variant, selected),
                    t,
                    cx,
                    move |d, w, cx| {
                        if d.gallery.collection.as_ref().is_some_and(|v| {
                            v.buttons.iter().any(|(c, h)| *c == action && *h == origin)
                        }) {
                            d.collection_action(action, w, cx);
                        }
                    },
                )
            }));
        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(t.surface)
            .font_family(t.font_ui)
            .text_color(t.text)
            .child(subview_header_bar(header_left, Some(self.visible.len()), t))
            .child(content)
            .when(self.decision.is_none(), |b| {
                b.child(subview_status_bar("library-status", message, t))
            })
            .child(footer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disconnect_count_and_path_are_unambiguous_in_either_language() {
        let zh = Appearance::default();
        let en = zh.with_english(true);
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
