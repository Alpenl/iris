use super::*;
use crate::ui::gallery::panel::{
    ListOptionSpec, bind_page_scroll, empty_list_view, listbox_frame, listbox_option,
    subview_action_button, subview_footer_bar, subview_header_bar, subview_review_frame,
    subview_status_bar,
};
use crate::ui::kit::{self, ButtonVariant, Glyph};
use gpui::FontWeight;
use std::ops::Range;

impl Button {
    fn labels(self, a: Appearance) -> (&'static str, &'static str, &'static str) {
        use Button::*;
        let (id, caption) = match self {
            Back => ("back", a.label("返回", "Back")),
            Refresh => ("refresh", a.label("刷新", "Refresh")),
            Import => ("import", a.label("导入", "Import")),
            Export => ("export", a.label("导出", "Export")),
            Approve => ("confirm-file", a.label("确认", "Confirm")),
            New => ("new", a.label("新建", "New")),
            Create => ("create", a.label("创建", "Create")),
            Open => ("open", a.label("查看", "Open")),
            Append => ("append", a.label("追加", "Add")),
            Next => ("next", a.label("插播", "Next")),
            Up => ("up", a.label("上移", "Up")),
            Down => ("down", a.label("下移", "Down")),
            Play => ("play", a.label("播放", "Play")),
            Save => ("save", a.label("记位置", "Save")),
            Resume => ("resume", a.label("继续", "Resume")),
        };
        let desc = match self {
            Back => a.label("返回上一层", "Go back"),
            Refresh => a.label("刷新播放列表", "Refresh playlists"),
            Import => a.label(
                "预览导入本地 M3U 或 M3U8",
                "Preview local M3U or M3U8 import",
            ),
            Export => a.label(
                "选择新 M3U8 文件并预览",
                "Export to a new M3U8 file after review",
            ),
            Approve => a.label(
                "确认预览中的列表操作",
                "Confirm the reviewed playlist action",
            ),
            New => a.label(
                "用图库所选项目新建列表",
                "New playlist from the selected gallery item",
            ),
            Create => a.label("创建播放列表", "Create playlist"),
            Open => a.label("查看所选列表", "Open selected playlist"),
            Append => a.label("追加图库所选项目", "Add selected gallery item to playlist"),
            Next => a.label("排在当前项目之后播放", "Play next after the current item"),
            Up => a.label("将所选项目上移", "Move selected item up"),
            Down => a.label("将所选项目下移", "Move selected item down"),
            Play => a.label("播放所选项目", "Play selected item"),
            Save => a.label(
                "保存本列表已确认的播放位置",
                "Save confirmed playlist position",
            ),
            Resume => a.label("从列表保存的位置继续", "Resume saved playlist position"),
        };
        (id, caption, desc)
    }
}

fn catalog_title(name: &str, count: usize, a: Appearance) -> String {
    let unit = a.label("项", if count == 1 { "item" } else { "items" });
    format!("{name} · {count} {unit}")
}

/// Snapshot of a live playlist row captured when binding or opening its
/// context menu. Revalidate against the live `View` before opening or
/// executing an action so pending jobs, remounts, list edits, or page
/// switches cannot act on a different track at the same index.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::ui) struct PlaylistMenuTarget {
    mount_id: u64,
    scope: Scope,
    version: ListVersion,
    row: RowId,
    index: usize,
    media: MediaKey,
}

impl PlaylistMenuTarget {
    pub(in crate::ui) fn session(&self) -> u64 {
        self.scope.session
    }

    pub(in crate::ui) fn media(&self) -> MediaKey {
        self.media
    }
}

fn capture_playlist_menu_target(
    mount_id: u64,
    scope: Scope,
    page: &Page,
    busy: bool,
    index: usize,
) -> Option<(PlaylistMenuTarget, (bool, bool))> {
    if busy {
        return None;
    }
    let Page::List(store) = page else {
        return None;
    };
    let list = store.list();
    let rows = list.rows();
    let row = rows.get(index)?;
    Some((
        PlaylistMenuTarget {
            mount_id,
            scope,
            version: list.version(),
            row: row.id,
            index,
            media: row.track.media,
        },
        (index > 0, index + 1 < rows.len()),
    ))
}

fn validate_playlist_menu_target(
    target: &PlaylistMenuTarget,
    mount_id: u64,
    scope: Scope,
    page: &Page,
    busy: bool,
) -> Option<usize> {
    if busy || target.mount_id != mount_id || target.scope != scope {
        return None;
    }
    let Page::List(store) = page else {
        return None;
    };
    let list = store.list();
    if list.version() != target.version {
        return None;
    }
    let row = list.rows().get(target.index)?;
    (row.id == target.row && row.track.media == target.media).then_some(target.index)
}

impl View {
    fn menu_busy(&self) -> bool {
        self.pending.is_some() || self.review.is_some() || self.name.is_some()
    }

    fn menu_target(&self, index: usize) -> Option<(PlaylistMenuTarget, (bool, bool))> {
        capture_playlist_menu_target(
            self.mount.id(),
            self.scope,
            &self.page,
            self.menu_busy(),
            index,
        )
    }

    pub(super) fn validate_menu_target(&self, target: &PlaylistMenuTarget) -> Option<usize> {
        validate_playlist_menu_target(
            target,
            self.mount.id(),
            self.scope,
            &self.page,
            self.menu_busy(),
        )
    }

    fn list_row_state<'a>(
        &self,
        store: &'a iris_data::playlist::PlaylistStore,
        index: usize,
        a: Appearance,
    ) -> Option<(&'a str, bool, bool)> {
        let row = store.list().rows().get(index)?;
        let title = row
            .track
            .title
            .as_deref()
            .unwrap_or(a.label("未命名媒体", "Untitled media"));
        let saved = store.checkpoint().is_some_and(|p| p.selected.row == row.id);
        let missing = self.unavailable.contains(&row.track.media);
        Some((title, saved, missing))
    }

    fn label(&self, index: usize, a: Appearance) -> Option<String> {
        Some(match &self.page {
            Page::Catalog(items) => {
                let item = items.get(index)?;
                catalog_title(&item.name, item.rows, a)
            }
            Page::List(store) => {
                let (title, saved, missing) = self.list_row_state(store, index, a)?;
                let prefix = if saved {
                    a.label("已记 · ", "Saved · ")
                } else {
                    ""
                };
                let avail = if missing {
                    a.label("失联或未授权 · ", "Missing or no access · ")
                } else {
                    ""
                };
                format!("{prefix}{avail}{}. {title}", index + 1)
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
        let row_body = match &self.page {
            Page::Catalog(items) => {
                let item = items.get(index)?;
                kit::hstack(6.)
                    .flex_1()
                    .min_w_0()
                    .child(kit::icons::render_px(Glyph::Layers, px(12.), t.text_dim))
                    .child(
                        kit::ellipsis_text(item.name.clone())
                            .flex_1()
                            .text_size(t.text_sm)
                            .when(selected, |el| el.font_weight(FontWeight::MEDIUM)),
                    )
                    .child(
                        div()
                            .flex_none()
                            .text_size(t.text_xs)
                            .text_color(t.text_dim)
                            .child(item.rows.to_string()),
                    )
            }
            Page::List(store) => {
                let (title, saved, missing) = self.list_row_state(store, index, a)?;
                let tags = [
                    (saved, "已记", "Saved", false),
                    (missing, "失联", "Missing", true),
                ]
                .into_iter()
                .filter(|(on, ..)| *on)
                .map(|(_, zh, en, prob)| (a.label(zh, en).into(), prob))
                .collect();
                kit::hstack(6.)
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .flex_none()
                            .font_family(t.font_mono)
                            .text_size(t.text_xs)
                            .text_color(t.text_faint)
                            .child(format!("{}.", index + 1)),
                    )
                    .child(
                        kit::ellipsis_text(title.to_owned())
                            .flex_1()
                            .text_size(t.text_sm)
                            .when(selected, |el| el.font_weight(FontWeight::MEDIUM)),
                    )
                    .child(kit::facts(tags, t))
            }
        };
        let row_ctx = self.menu_target(index);
        Some(
            listbox_option(
                ListOptionSpec {
                    id: ("playlist-option", node),
                    a11y_id: format!("playlist-item-{index}"),
                    aria_label: label,
                    index,
                    size: self.count(),
                    selected,
                    list_focused,
                    height: ROW_HEIGHT,
                    unselected_color: t.text_muted,
                },
                t,
                window,
                cx,
                move |view, window, cx| {
                    view.select_playlist_row(&click, index, Some(node), window, cx)
                },
            )
            .items_center()
            .child(row_body)
            .when_some(row_ctx, |el, (target, reorder)| {
                el.on_mouse_down(
                    gpui::MouseButton::Right,
                    cx.listener(move |view, event: &gpui::MouseDownEvent, window, cx| {
                        if view
                            .gallery
                            .validate_playlist_menu_target(&target)
                            .is_none()
                        {
                            return;
                        }
                        let path = view.playlist_row_path(target.session(), target.media());
                        view.open_playlist_row_menu(
                            target,
                            path,
                            reorder,
                            event.position,
                            window,
                            cx,
                        );
                        cx.stop_propagation();
                    }),
                )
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
        let list = listbox_frame(
            &self.focus,
            "playlist-rows",
            match &self.page {
                Page::Catalog(_) => a.label("播放列表", "Playlists"),
                Page::List(_) => a.label("列表项目", "Playlist items"),
            },
            self.count(),
        )
        .aria_description(description);
        if self.count() == 0 {
            return list
                .flex()
                .items_center()
                .justify_center()
                .child(empty_list_view(Glyph::Layers, description, t));
        }
        let scroll_mount = self.mount.clone();
        let list = bind_page_scroll(list, cx, move |view, key, window, cx| {
            view.move_playlist_cursor(&scroll_mount, key, window, cx)
        });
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
            .px(px(4.))
            .size_full(),
        )
    }

    fn review_card(&self, review: &playlist::Review, a: Appearance) -> Div {
        let t = a.tokens();
        let (total_count, missing_count) = review.counts();
        let missing_items = review.missing_items();
        let counts = vec![
            (
                format!("{} {total_count}", a.label("总项数", "Items")).into(),
                false,
            ),
            (
                format!("{} {missing_count}", a.label("失联项", "Missing")).into(),
                missing_count > 0,
            ),
        ];
        subview_review_frame(
            "playlist-file-review",
            review.message(a),
            false,
            t,
            |card| {
                card.child(div().font_weight(FontWeight::MEDIUM).text_size(t.text_sm).text_color(t.text).child(review.heading(a)))
                .child(div().w_full().font_family(t.font_mono).text_size(t.text_xs).text_color(t.text_muted).child(review.path_display()))
                .child(kit::facts(counts, t))
                .when(!missing_items.is_empty(), |el| {
                    let note = a.label(
                        "失联项保留原位置，恢复文件后请重新添加目录。",
                        "Missing items keep their places. Restore the files and add the folder again.",
                    );
                    el.child(
                        kit::vstack(3.)
                            .w_full()
                            .px(px(8.))
                            .py(px(6.))
                            .rounded(t.r_sm)
                            .bg(t.danger_tint)
                            .border_1()
                            .border_color(t.danger)
                            .children(missing_items.iter().take(8).map(|row| {
                                div().font_family(t.font_mono).text_size(t.text_xs).text_color(t.text).truncate().child(row.clone())
                            }))
                            .when(missing_items.len() > 8, |el| el.child(div().text_size(t.text_xs).text_color(t.text_dim).child("…")))
                            .child(div().pt(px(2.)).text_size(t.text_xs).text_color(t.text_muted).child(note)),
                    )
                })
            },
        )
    }

    pub(in crate::ui::gallery) fn render(&self, a: Appearance, cx: &Context<Desktop>) -> Div {
        let t = a.tokens();
        let heading = match &self.page {
            Page::Catalog(_) if self.name.is_some() => a.label("新建播放列表", "New playlist"),
            Page::Catalog(_) => a.label("播放列表", "Playlists"),
            Page::List(store) => store.list().name(),
        };
        // The tab above already names the catalog.
        let named =
            self.name.is_some() || self.review.is_some() || matches!(self.page, Page::List(_));
        let mut body = div()
            .flex()
            .flex_col()
            .size_full()
            .font_family(t.font_ui)
            .text_color(t.text)
            .when(named, |el| {
                let count = (self.name.is_none() && self.review.is_none()).then(|| self.count());
                el.child(subview_header_bar(
                    kit::ellipsis_text(heading.to_owned())
                        .flex_1()
                        .text_size(t.text_sm),
                    count,
                    t,
                ))
            });

        if let Some(source) = self.offered.as_ref() {
            let text = format!(
                "{} · {}",
                a.label("已选文件", "Selected file"),
                crate::startup::file_title(&source.path)
            );
            body = body.child(
                kit::hstack(6.)
                    .id("playlist-offered")
                    .accessibility_id("playlist-offered")
                    .role(Role::Label)
                    .aria_value(text.clone())
                    .flex_none()
                    .w_full()
                    .px(px(10.))
                    .py(px(5.))
                    .bg(t.surface_raised)
                    .border_b_1()
                    .border_color(t.line)
                    .text_size(t.text_xs)
                    .text_color(t.text_dim)
                    .child(kit::ellipsis_text(text).flex_1()),
            );
        }

        body = if let Some(review) = &self.review {
            body.child(self.review_card(review, a))
        } else if let Some(name) = &self.name {
            body.child(
                kit::vstack(6.)
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .p(px(10.))
                    .overflow_hidden()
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

        let footer =
            subview_footer_bar().children(self.buttons.iter().map(|&(action, ref focus)| {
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
                    _ => ButtonVariant::Secondary,
                };
                subview_action_button(
                    (format!("playlist-{id}"), label, text),
                    focus,
                    (variant, false),
                    t,
                    cx,
                    move |d, w, cx| {
                        if d.gallery.lists.view.as_ref().is_some_and(|v| {
                            v.buttons.iter().any(|(b, h)| *b == action && *h == origin)
                        }) {
                            d.list_action(action, w, cx);
                        }
                    },
                )
            }));
        body.child(subview_status_bar("playlist-status", help, t))
            .child(footer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn english_playlist_actions_include_the_visible_caption_and_keep_their_ids() {
        use Button::*;
        let zh = Appearance::default();
        let en = zh.with_english(true);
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
        let en = zh.with_english(true);
        let name = "片单 ⭐";
        assert_eq!(catalog_title(name, 1, en), "片单 ⭐ · 1 item");
        assert_eq!(catalog_title(name, 2, en), "片单 ⭐ · 2 items");
        assert_eq!(catalog_title(name, 0, en), "片单 ⭐ · 0 items");
        assert_eq!(catalog_title(name, 1, zh), "片单 ⭐ · 1 项");
    }

    #[test]
    fn ir047_playlist_menu_target_rejects_pending_remount_reorder_catalog_and_scope_drift() {
        use iris_app::resume::{ContentId, ContentRevision, ProfileId};
        use iris_data::{Profile, ProfileMode, db::Database, playlist::PlaylistStore};

        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let profile = Profile::open(&root, ProfileMode::Normal).unwrap();
        let mut db = Database::open(&profile).unwrap();
        let scope = Scope {
            profile: db.profile_id(),
            session: db.session_id(),
        };
        let mk = |content| MediaKey {
            profile: ProfileId(scope.profile),
            content: ContentId(content),
            revision: ContentRevision(1),
        };
        let first = mk(1);
        let second = mk(2);
        let store = PlaylistStore::create(
            &mut db,
            "Queue".into(),
            vec![Track::from(first), Track::from(second)],
        )
        .unwrap();
        let list_id = store.list().version().id;
        let mount = Mount::default();
        let page = Page::List(store);

        // Counterexample 1: pending/review/name busy state blocks menu capture.
        assert!(capture_playlist_menu_target(mount.id(), scope, &page, true, 0).is_none());

        // Normal control: capture & validate live row 0 and row 1.
        let (target0, reorder0) =
            capture_playlist_menu_target(mount.id(), scope, &page, false, 0).unwrap();
        assert_eq!(reorder0, (false, true));
        assert_eq!(
            validate_playlist_menu_target(&target0, mount.id(), scope, &page, false),
            Some(0)
        );
        let (target1, reorder1) =
            capture_playlist_menu_target(mount.id(), scope, &page, false, 1).unwrap();
        assert_eq!(reorder1, (true, false));
        assert_eq!(
            validate_playlist_menu_target(&target1, mount.id(), scope, &page, false),
            Some(1)
        );

        // Counterexample 2: pending async job arriving after menu opened invalidates target.
        assert!(validate_playlist_menu_target(&target0, mount.id(), scope, &page, true).is_none());

        // Counterexample 3: remounting the list invalidates target even with same rows.
        let remount = Mount::default();
        assert!(
            validate_playlist_menu_target(&target0, remount.id(), scope, &page, false).is_none()
        );

        // Counterexample 4: reordering the playlist changes ListVersion & RowId at index 0.
        let mut edited = PlaylistStore::open(&db, list_id).unwrap().unwrap();
        let row0_id = edited.list().rows()[0].id;
        let sel1 = edited.list().select(1).unwrap();
        edited
            .edit(&mut db, |list| list.move_before(sel1, Some(row0_id)))
            .unwrap();
        let reordered_page = Page::List(edited);
        assert!(
            validate_playlist_menu_target(&target0, mount.id(), scope, &reordered_page, false)
                .is_none()
        );

        // Counterexample 5: switching back to Page::Catalog or changing session invalidates target.
        let catalog = Page::Catalog(Vec::new());
        assert!(
            validate_playlist_menu_target(&target0, mount.id(), scope, &catalog, false).is_none()
        );
        let other_scope = Scope {
            session: scope.session + 1,
            ..scope
        };
        assert!(
            validate_playlist_menu_target(&target0, mount.id(), other_scope, &page, false)
                .is_none()
        );
    }
}
