use super::*;
use std::ops::Range;

impl Button {
    fn labels(self, a: Appearance) -> (&'static str, &'static str, &'static str) {
        use Button::*;
        let (id, zh, en, spoken, description) = match self {
            Back => ("back", "返回", "Back", "返回上一层", "Go back"),
            Refresh => (
                "refresh",
                "刷新",
                "Refresh",
                "刷新播放列表",
                "Refresh playlists",
            ),
            Import => (
                "import",
                "导入",
                "Import",
                "预览导入本地 M3U 或 M3U8",
                "Preview local M3U or M3U8 import",
            ),
            Export => (
                "export",
                "导出",
                "Export",
                "选择新 M3U8 文件并预览",
                "Export to a new M3U8 file after review",
            ),
            Approve => (
                "confirm-file",
                "确认",
                "Confirm",
                "确认预览中的列表操作",
                "Confirm the reviewed playlist action",
            ),
            New => (
                "new",
                "新建",
                "New",
                "用图库所选项目新建列表",
                "New playlist from the selected gallery item",
            ),
            Create => (
                "create",
                "创建",
                "Create",
                "创建播放列表",
                "Create playlist",
            ),
            Open => (
                "open",
                "查看",
                "Open",
                "查看所选列表",
                "Open selected playlist",
            ),
            Append => (
                "append",
                "追加",
                "Add",
                "追加图库所选项目",
                "Add selected gallery item to playlist",
            ),
            Next => (
                "next",
                "插播",
                "Next",
                "排在当前项目之后播放",
                "Play next after the current item",
            ),
            Up => (
                "up",
                "上移",
                "Up",
                "将所选项目上移",
                "Move selected item up",
            ),
            Down => (
                "down",
                "下移",
                "Down",
                "将所选项目下移",
                "Move selected item down",
            ),
            Play => ("play", "播放", "Play", "播放所选项目", "Play selected item"),
            Save => (
                "save",
                "记位置",
                "Save",
                "保存本列表已确认的播放位置",
                "Save confirmed playlist position",
            ),
            Resume => (
                "resume",
                "继续",
                "Resume",
                "从列表保存的位置继续",
                "Resume saved playlist position",
            ),
        };
        (id, a.label(zh, en), a.label(spoken, description))
    }
}

fn catalog_title(name: &str, count: usize, a: Appearance) -> String {
    let unit = a.label("项", if count == 1 { "item" } else { "items" });
    format!("{name} · {count} {unit}")
}

impl View {
    fn label(&self, index: usize, a: Appearance) -> Option<String> {
        Some(match &self.page {
            Page::Catalog(items) => {
                let item = items.get(index)?;
                catalog_title(&item.name, item.rows, a)
            }
            Page::List(store) => {
                let row = store.list().rows().get(index)?;
                let title = row
                    .track
                    .title
                    .as_deref()
                    .unwrap_or(a.label("未命名媒体", "Untitled media"));
                let prefix = if store.checkpoint().is_some_and(|p| p.selected.row == row.id) {
                    a.label("已记 · ", "Saved · ")
                } else {
                    ""
                };
                let availability = if self.unavailable.contains(&row.track.media) {
                    a.label("失联或未授权 · ", "Missing or no access · ")
                } else {
                    ""
                };
                format!("{prefix}{availability}{}. {title}", index + 1)
            }
        })
    }

    fn option(
        &self,
        index: usize,
        a: Appearance,
        window: &Window,
        cx: &Context<Desktop>,
    ) -> Option<Stateful<Div>> {
        let label = self.label(index, a)?;
        let selected = index == self.cursor;
        let node = self.mount.option_node(index);
        let click = self.mount.clone();
        let select = click.clone();
        let weak = cx.weak_entity();
        Some(
            div()
                .id(("playlist-option", node))
                .accessibility_id(format!("playlist-item-{index}"))
                .role(Role::ListBoxOption)
                .aria_label(label.clone())
                .aria_selected(selected)
                .aria_position_in_set(index)
                .aria_size_of_set(self.count())
                .when(selected && self.focus.is_focused(window), |el| {
                    el.aria_active_descendant()
                })
                .flex()
                .items_center()
                .px(px(6.))
                .h(px(ROW_HEIGHT))
                .w_full()
                .overflow_hidden()
                .cursor_pointer()
                .when(selected, |el| el.bg(rgb(HOVER)).text_color(rgb(ACCENT)))
                .hover(|el| el.bg(rgb(HOVER)))
                .child(div().w_full().truncate().child(label))
                .on_click(cx.listener(move |view, _, window, cx| {
                    view.select_playlist_row(&click, index, node, window, cx)
                }))
                .on_a11y_action(AccessibleAction::Click, move |_, window, cx| {
                    let _ = weak.update(cx, |view, cx| {
                        view.select_playlist_row(&select, index, node, window, cx)
                    });
                }),
        )
    }

    fn list(&self, a: Appearance, cx: &Context<Desktop>) -> Stateful<Div> {
        let description = if self.count() == 0 {
            a.label("暂无项目", "No items yet")
        } else {
            a.label(
                "上下键选择，回车查看或播放，Esc 返回。",
                "Arrow keys select. Enter opens or plays. Esc goes back.",
            )
        };
        let mut list = div()
            .id(&self.focus)
            .track_focus(&self.focus)
            .accessibility_id("playlist-rows")
            .role(Role::ListBox)
            .aria_orientation(Orientation::Vertical)
            .aria_size_of_set(self.count())
            .aria_label(match &self.page {
                Page::Catalog(_) => a.label("播放列表", "Playlists"),
                Page::List(_) => a.label("列表项目", "Playlist items"),
            })
            .aria_description(description)
            .w_full()
            .flex_1()
            .min_h_0()
            .overflow_hidden()
            .border_1()
            .border_color(rgba(0))
            .focus_visible(|el| el.border_color(rgb(ACCENT)));
        if self.count() == 0 {
            return list.child(div().p(px(6.)).child(description));
        }
        for (action, key) in [
            (AccessibleAction::ScrollUp, "pageup"),
            (AccessibleAction::ScrollDown, "pagedown"),
        ] {
            let weak = cx.weak_entity();
            let mount = self.mount.clone();
            list = list.on_a11y_action(action, move |_, window, cx| {
                let _ = weak.update(cx, |view, cx| {
                    view.move_playlist_cursor(&mount, key, window, cx)
                });
            });
        }
        let mount = self.mount.clone();
        list.child(
            uniform_list(
                "playlist-items",
                self.count(),
                cx.processor(move |desktop, range: Range<usize>, window, cx| {
                    let Some(view) = desktop
                        .gallery
                        .lists
                        .view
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

    pub(in crate::ui::gallery) fn render(&self, a: Appearance, cx: &Context<Desktop>) -> Div {
        let heading = match &self.page {
            Page::Catalog(_) if self.name.is_some() => a.label("新建播放列表", "New playlist"),
            Page::Catalog(_) => a.label("播放列表", "Playlists"),
            Page::List(store) => store.list().name(),
        };
        let mut body = div()
            .flex()
            .flex_col()
            .size_full()
            .p(px(5.))
            .gap(px(3.))
            .text_size(px(a.metrics().small.min(14.)))
            .child(
                div()
                    .flex_none()
                    .w_full()
                    .truncate()
                    .text_color(rgb(TEXT))
                    .child(heading.to_owned()),
            );
        if let Some(source) = self.offered.as_ref() {
            let text = format!(
                "{} · {}",
                a.label("图库所选", "Gallery"),
                crate::startup::file_title(&source.path)
            );
            body = body.child(
                div()
                    .id("playlist-offered")
                    .accessibility_id("playlist-offered")
                    .role(Role::Label)
                    .aria_value(text.clone())
                    .flex_none()
                    .w_full()
                    .truncate()
                    .text_color(rgb(SECONDARY))
                    .child(text),
            );
        }
        body = if let Some(review) = &self.review {
            let message = review.message(a);
            body.child(
                div()
                    .id("playlist-file-review")
                    .role(Role::Status)
                    .aria_label(message.clone())
                    .flex_1()
                    .min_h_0()
                    .overflow_scroll()
                    .child(message),
            )
        } else if let Some(name) = &self.name {
            body.child(
                div()
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .child(name.clone()),
            )
        } else {
            body.child(self.list(a, cx))
        };
        let help = if let Some((zh, en)) = self.status {
            a.label(zh, en)
        } else if self.name.is_some() {
            a.label(
                "回车创建列表，Esc 返回。",
                "Enter creates the playlist. Esc goes back.",
            )
        } else if self.offered.is_none() {
            a.label(
                "返回图库，添加目录后可新建或追加。",
                "Add a folder in Gallery to create or append.",
            )
        } else if self.count() == 0 {
            match &self.page {
                Page::Catalog(_) => a.label(
                    "选择“新建”或“导入”开始。",
                    "Choose New or Import to get started.",
                ),
                Page::List(_) => a.label(
                    "选择“追加”加入图库所选项目。",
                    "Choose Add to include the selected gallery item.",
                ),
            }
        } else {
            a.label(
                "上下键选择，回车查看或播放",
                "Arrows select. Enter opens or plays.",
            )
        };
        body = body.child(
            div()
                .id("playlist-status")
                .role(Role::Status)
                .aria_label(help)
                .flex_none()
                .w_full()
                .text_color(rgb(SECONDARY))
                .child(help),
        );
        for row in self.buttons.chunks(3) {
            body = body.child(
                div()
                    .flex_none()
                    .flex()
                    .w_full()
                    .h(px(26.))
                    .gap(px(3.))
                    .children(row.iter().map(|&(action, ref focus)| {
                        let (id, text, label) = if self.review.is_some() && action == Button::Back {
                            (
                                "cancel-file",
                                a.label("取消", "Cancel"),
                                a.label("取消本次列表操作", "Cancel this playlist action"),
                            )
                        } else {
                            action.labels(a)
                        };
                        let origin = focus.clone();
                        command_button(
                            format!("playlist-{id}"),
                            label,
                            focus,
                            cx,
                            move |desktop, window, cx| {
                                if desktop.gallery.lists.view.as_ref().is_some_and(|view| {
                                    view.buttons.iter().any(|(button, handle)| {
                                        *button == action && *handle == origin
                                    })
                                }) {
                                    desktop.list_action(action, window, cx);
                                }
                            },
                        )
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .border_1()
                        .border_color(rgba(0))
                        .bg(rgb(HOVER))
                        .hover(|el| el.text_color(rgb(ACCENT)))
                        .focus_visible(|el| el.border_color(rgb(ACCENT)))
                        .child(div().truncate().child(text))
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
    fn english_playlist_actions_include_the_visible_caption_and_keep_their_ids() {
        use Button::*;
        let zh = Appearance::default();
        let mut en = zh;
        en.apply(crate::ui::kit::Change::Language);
        for button in [
            Back, Refresh, Import, Export, Approve, New, Create, Open, Append, Next, Up, Down,
            Play, Save, Resume,
        ] {
            let (id, caption, name) = button.labels(en);
            assert_eq!(id, button.labels(zh).0);
            assert!(name.is_ascii() && caption.is_ascii());
            assert!(
                name.split_whitespace()
                    .any(|word| word.eq_ignore_ascii_case(caption)),
                "{id}: {caption} / {name}"
            );
        }
    }

    #[test]
    fn playlist_size_uses_the_window_language_and_preserves_the_user_name() {
        let zh = Appearance::default();
        let mut en = zh;
        en.apply(crate::ui::kit::Change::Language);
        let name = "片单 ⭐";
        assert_eq!(catalog_title(name, 1, en), "片单 ⭐ · 1 item");
        assert_eq!(catalog_title(name, 2, en), "片单 ⭐ · 2 items");
        assert_eq!(catalog_title(name, 0, en), "片单 ⭐ · 0 items");
        assert_eq!(catalog_title(name, 1, zh), "片单 ⭐ · 1 项");
    }
}
