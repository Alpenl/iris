use super::*;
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
        let title = format!(
            "{offline}{favorite}{bookmarked}{}",
            crate::startup::file_title(&row.path)
        );
        let dir = display(row.path.parent()?);
        let selected = index == self.cursor;
        let node = self.mount.option_node(index);
        let click = self.mount.clone();
        let select = click.clone();
        let weak = cx.weak_entity();
        Some(
            div()
                .id(("library-record", node))
                .accessibility_id(format!("library-item-{}", row.target.key.content.0))
                .role(Role::ListBoxOption)
                .aria_label(format!("{title} · {dir}"))
                .aria_selected(selected)
                .aria_position_in_set(index)
                .aria_size_of_set(self.visible.len())
                .when(selected && self.focus.is_focused(window), |el| {
                    el.aria_active_descendant()
                })
                .flex()
                .flex_col()
                .justify_center()
                .h(px(ROW_HEIGHT))
                .px(px(6.))
                .w_full()
                .overflow_hidden()
                .cursor_pointer()
                .when(selected, |el| el.bg(rgb(HOVER)).text_color(rgb(ACCENT)))
                .hover(|el| el.bg(rgb(HOVER)))
                .child(div().truncate().child(title))
                .child(div().truncate().text_color(rgb(SECONDARY)).child(dir))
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
            .border_1()
            .border_color(rgba(0))
            .focus_visible(|el| el.border_color(rgb(ACCENT)));
        if self.visible.is_empty() {
            return options.child(div().p(px(6.)).child(keys));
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

    pub(in crate::ui::gallery) fn render(&self, a: Appearance, cx: &Context<Desktop>) -> Div {
        let title = format!(
            "{} · {}  {}",
            a.label("资料库", "Library"),
            self.scope.label(a),
            self.visible.len()
        );
        let mut body = div()
            .flex()
            .flex_col()
            .size_full()
            .p(px(5.))
            .gap(px(3.))
            .text_size(px(a.metrics().small.min(14.)))
            .child(div().flex_none().truncate().w_full().child(title));
        if let Some(decision) = &self.decision {
            let note = self.review(decision, a);
            body = body.child(
                div()
                    .id("library-review")
                    .role(Role::Status)
                    .aria_label(note.clone())
                    .flex_1()
                    .min_h_0()
                    .overflow_scroll()
                    .child(note),
            );
        } else if self.pending.is_none() {
            body = body.child(self.listing(a, cx));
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
                    .text_color(rgb(SECONDARY))
                    .child(message),
            );
        }
        for line in self.buttons.chunks(3) {
            body = body.child(
                div()
                    .flex()
                    .w_full()
                    .h(px(26.))
                    .flex_none()
                    .gap(px(3.))
                    .children(line.iter().map(|&(action, ref focus)| {
                        let (id, caption, label) = self.labels(action, a);
                        let spoken = if action == LibraryAction::Filter {
                            format!("{label} · {caption}")
                        } else {
                            label.to_owned()
                        };
                        let origin = focus.clone();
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
                        )
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .justify_center()
                        .items_center()
                        .cursor_pointer()
                        .border_1()
                        .border_color(rgba(0))
                        .bg(rgb(HOVER))
                        .hover(|el| el.text_color(rgb(ACCENT)))
                        .focus_visible(|el| el.border_color(rgb(ACCENT)))
                        .child(div().truncate().child(caption))
                    })),
            );
        }
        body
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
