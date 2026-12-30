use super::*;
use crate::ui::kit::{self, BadgeTone, ButtonSize, ButtonStyle, ButtonVariant, Glyph, IconSize};
use gpui::FontWeight;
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
        let t = a.tokens();
        let label = self.label(index, a)?;
        let selected = index == self.cursor;
        let list_focused = self.focus.is_focused(window);
        let node = self.mount.option_node(index);
        let click = self.mount.clone();
        let select = click.clone();
        let weak = cx.weak_entity();
        let row_body = match &self.page {
            Page::Catalog(items) => {
                let item = items.get(index)?;
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(kit::icons::render_px(
                        Glyph::Layers,
                        px(12.),
                        if selected { t.accent } else { t.text_dim },
                    ))
                    .child(
                        kit::ellipsis_text(item.name.clone())
                            .flex_1()
                            .text_size(t.text_sm)
                            .when(selected, |el| el.font_weight(FontWeight::MEDIUM)),
                    )
                    .child(kit::badge(item.rows.to_string(), BadgeTone::Neutral, t))
            }
            Page::List(store) => {
                let row = store.list().rows().get(index)?;
                let title = row
                    .track
                    .title
                    .as_deref()
                    .unwrap_or(a.label("未命名媒体", "Untitled media"))
                    .to_owned();
                let saved = store.checkpoint().is_some_and(|p| p.selected.row == row.id);
                let missing = self.unavailable.contains(&row.track.media);
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(
                        div()
                            .flex_none()
                            .font_family(t.font_mono)
                            .text_size(t.text_xs)
                            .text_color(if selected { t.accent } else { t.text_faint })
                            .child(format!("{}.", index + 1)),
                    )
                    .child(
                        kit::ellipsis_text(title)
                            .flex_1()
                            .text_size(t.text_sm)
                            .when(selected, |el| el.font_weight(FontWeight::MEDIUM)),
                    )
                    .when(saved, |el| {
                        el.child(kit::badge(a.label("已记", "Saved"), BadgeTone::Accent, t))
                    })
                    .when(missing, |el| {
                        el.child(kit::badge(a.label("失联", "Missing"), BadgeTone::Danger, t))
                    })
            }
        };
        Some(
            div()
                .id(("playlist-option", node))
                .accessibility_id(format!("playlist-item-{index}"))
                .role(Role::ListBoxOption)
                .aria_label(label)
                .aria_selected(selected)
                .aria_position_in_set(index)
                .aria_size_of_set(self.count())
                .when(selected && list_focused, |el| el.aria_active_descendant())
                .relative()
                .flex()
                .items_center()
                .px(px(10.))
                .h(px(ROW_HEIGHT))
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
                    el.text_color(t.text_muted)
                        .hover(move |s| s.bg(t.hover).text_color(t.text))
                })
                .active(move |s| s.bg(t.selected))
                .child(row_body)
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
        let t = a.tokens();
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
            .bg(t.surface)
            .border_1()
            .border_color(rgba(0))
            .focus_visible(move |el| el.border_color(t.accent));
        if self.count() == 0 {
            return list.flex().items_center().justify_center().child(
                div()
                    .w_full()
                    .px(px(16.))
                    .py(px(12.))
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(8.))
                    .child(kit::icons::render(
                        Glyph::Layers,
                        IconSize::Lg,
                        t.text_faint,
                        t,
                    ))
                    .child(
                        div()
                            .text_center()
                            .text_size(t.text_sm)
                            .text_color(t.text_dim)
                            .child(description),
                    ),
            );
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

    fn review_card(&self, review: &playlist::Review, a: Appearance) -> Div {
        let t = a.tokens();
        let message = review.message(a);
        let (total_count, missing_count) = review.counts();
        let missing_items = review.missing_items();
        let card = div()
            .id("playlist-file-review")
            .role(Role::Status)
            .aria_label(message)
            .w_full()
            .flex_1()
            .min_h_0()
            .overflow_scroll()
            .p(px(10.))
            .rounded(t.r_md)
            .bg(t.bg)
            .border_1()
            .border_color(t.line_strong)
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(kit::icons::render(Glyph::FilePath, IconSize::Sm, t.accent, t))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .font_weight(FontWeight::MEDIUM)
                            .text_size(t.text_sm)
                            .text_color(t.text)
                            .child(review.heading(a)),
                    ),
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
                    .text_color(t.text_muted)
                    .child(review.path_display()),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(6.))
                    .child(kit::badge(
                        format!("{} {total_count}", a.label("总项数", "Items")),
                        BadgeTone::Neutral,
                        t,
                    ))
                    .child(kit::badge(
                        format!("{} {missing_count}", a.label("失联项", "Missing")),
                        if missing_count > 0 {
                            BadgeTone::Danger
                        } else {
                            BadgeTone::Neutral
                        },
                        t,
                    )),
            )
            .when(!missing_items.is_empty(), |el| {
                el.child(
                    div()
                        .w_full()
                        .px(px(8.))
                        .py(px(6.))
                        .rounded(t.r_sm)
                        .bg(t.danger_tint)
                        .border_1()
                        .border_color(t.danger)
                        .flex()
                        .flex_col()
                        .gap(px(3.))
                        .children(missing_items.iter().take(8).map(|row| {
                            div()
                                .font_family(t.font_mono)
                                .text_size(t.text_xs)
                                .text_color(t.text)
                                .truncate()
                                .child(row.clone())
                        }))
                        .when(missing_items.len() > 8, |el| {
                            el.child(div().text_size(t.text_xs).text_color(t.text_dim).child("…"))
                        })
                        .child(div().pt(px(2.)).text_size(t.text_xs).text_color(t.text_muted).child(
                            a.label(
                                "失联项保留原位置，恢复文件后请重新添加目录。",
                                "Missing items keep their places. Restore the files and add the folder again.",
                            ),
                        )),
                )
            });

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
        let heading = match &self.page {
            Page::Catalog(_) if self.name.is_some() => a.label("新建播放列表", "New playlist"),
            Page::Catalog(_) => a.label("播放列表", "Playlists"),
            Page::List(store) => store.list().name(),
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
                                kit::ellipsis_text(heading.to_owned())
                                    .flex_1()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_size(t.text_sm)
                                    .text_color(t.text),
                            ),
                    )
                    .when(self.name.is_none() && self.review.is_none(), |el| {
                        el.child(kit::badge(self.count().to_string(), BadgeTone::Neutral, t))
                    }),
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
                    .px(px(10.))
                    .py(px(5.))
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .bg(t.surface_raised)
                    .border_b_1()
                    .border_color(t.line)
                    .text_size(t.text_xs)
                    .text_color(t.text_dim)
                    .child(kit::icons::render_px(Glyph::Layers, px(11.), t.accent))
                    .child(kit::ellipsis_text(text).flex_1()),
            );
        }

        body = if let Some(review) = &self.review {
            body.child(self.review_card(review, a))
        } else if let Some(name) = &self.name {
            body.child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .p(px(10.))
                    .overflow_hidden()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(
                        div()
                            .text_size(t.text_xs)
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(t.text_dim)
                            .child(a.label("列表名称", "Playlist name")),
                    )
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
                .px(px(10.))
                .py(px(5.))
                .bg(t.bg)
                .border_t_1()
                .border_color(t.line)
                .text_size(t.text_xs)
                .text_color(t.text_dim)
                .child(help),
        );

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
        for row in self.buttons.chunks(3) {
            footer = footer.child(div().flex_none().flex().w_full().gap(px(4.)).children(
                row.iter().map(|&(action, ref focus)| {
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
                    let variant = match action {
                        Button::Approve | Button::Create | Button::Play => ButtonVariant::Primary,
                        Button::Resume => ButtonVariant::Chip,
                        _ => ButtonVariant::Secondary,
                    };
                    let selected = action == Button::Resume;
                    kit::style_button(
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
                        ),
                        ButtonStyle::new(variant, ButtonSize::Xs).selected(selected),
                        t,
                    )
                    .flex_1()
                    .min_w_0()
                    .h(px(24.))
                    .px(px(6.))
                    .child(div().min_w_0().truncate().child(text))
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
