//! 播放列表 page: source header and position, the current plugin's action buttons, then
//! 正在播放, 你排的队列, 接下来 · 来自来源 (a number grid for long episode lists) and a
//! collapsed 已播放, all as fixed-height rows of one virtualized list.

use std::ops::Range;
use std::rc::Rc;

use gpui::{
    AnyElement, Context, Div, Entity, InteractiveElement, IntoElement, MouseButton, MouseDownEvent,
    ParentElement, ScrollWheelEvent, SharedString, StatefulInteractiveElement, Styled, Window, div,
    prelude::FluentBuilder, px, uniform_list,
};
use iris_app::UiLocale;
use iris_app::sidebar_pages::{
    NUMBER_GRID_COLUMNS, NUMBER_GRID_SEGMENT, PlaylistPage, PlaylistRow, PlaylistTarget,
    episode_number, plugin_action_buttons,
};
use iris_core::catalog::QueueItem;
use iris_core::settings::OnEof;

use super::super::context_menu::{ContextMenu, ContextTarget};
use super::super::kit::list_row::{interactive_scrollbar, row_action_icon};
use super::super::kit::{compact_icon_button, ellipsis_text, icon, tip};
use super::super::state::ScrollbarTarget;
use super::super::views::model_listener;
use super::super::{IrisWindow, WindowShell};
use crate::assets::Icon;
use crate::theme::ThemeTokens;

/// Every playlist-page row is this tall (design 03).
const ROW_H: f32 = 32.;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Section {
    NowPlaying,
    Queue,
    Upcoming,
    Played,
}

#[derive(Clone)]
enum Row {
    Section(Section, usize),
    NowPlaying(String),
    Queue(usize, QueueItem),
    Source(usize, PlaylistRow),
    /// Number-grid label for the cells `start..end` (1-based episode span).
    GridLabel(usize, usize),
    /// Number-grid row: source indices `start..end`.
    Grid(usize, usize),
    PlayedQueue(QueueItem),
    Empty(&'static str),
}

/// Flattens the page into rows; 已播放 lists its contents only when expanded.
fn flatten(
    page: &PlaylistPage,
    now_title: Option<String>,
    played_expanded: bool,
    loc: UiLocale,
) -> Vec<Row> {
    let mut rows = Vec::new();
    if let Some(title) = now_title {
        rows.push(Row::Section(Section::NowPlaying, 0));
        rows.push(Row::NowPlaying(title));
    }
    rows.push(Row::Section(Section::Queue, page.queue.len()));
    if page.queue.is_empty() {
        rows.push(Row::Empty(loc.pick(
            "队列为空 · 右键条目选择「加入队列」",
            "Queue is empty · right-click an item to queue it",
        )));
    }
    rows.extend(page.queue.iter().cloned().map(|(ix, q)| Row::Queue(ix, q)));

    if page.number_grid {
        rows.push(Row::Section(Section::Upcoming, page.source_rows.len()));
        let total = page.source_rows.len();
        let mut seg = 0;
        while seg < total {
            let seg_end = (seg + NUMBER_GRID_SEGMENT).min(total);
            rows.push(Row::GridLabel(seg + 1, seg_end));
            let mut start = seg;
            while start < seg_end {
                let end = (start + NUMBER_GRID_COLUMNS).min(seg_end);
                rows.push(Row::Grid(start, end));
                start = end;
            }
            seg = seg_end;
        }
    } else {
        let upcoming = page.upcoming();
        let base = page.anchor.map_or(0, |a| a + 1);
        if !upcoming.is_empty() {
            rows.push(Row::Section(Section::Upcoming, upcoming.len()));
            rows.extend(
                upcoming
                    .iter()
                    .cloned()
                    .enumerate()
                    .map(|(i, r)| Row::Source(base + i, r)),
            );
        }
    }

    let played_source = if page.number_grid {
        &[][..]
    } else {
        page.played_source()
    };
    let played_count = played_source.len() + page.played_queue.len();
    if played_count > 0 {
        rows.push(Row::Section(Section::Played, played_count));
        if played_expanded {
            rows.extend(
                page.played_queue
                    .iter()
                    .rev()
                    .cloned()
                    .map(Row::PlayedQueue),
            );
            rows.extend(
                played_source
                    .iter()
                    .cloned()
                    .enumerate()
                    .rev()
                    .map(|(i, r)| Row::Source(i, r)),
            );
        }
    }
    rows
}

fn mode_phrase(loc: UiLocale, mode: OnEof) -> &'static str {
    match mode {
        OnEof::Pause => loc.pick("播完暂停", "Pause at end"),
        OnEof::Next => loc.pick("播完放下一个", "Then next"),
        OnEof::RepeatAll => loc.pick("列表循环", "Repeat all"),
        OnEof::Loop => loc.pick("单曲循环", "Repeat one"),
        OnEof::Shuffle => loc.pick("随机循环", "Shuffle"),
    }
}

impl WindowShell {
    /// Scrolls the playlist page so queue item `queue_ix` is visible.
    pub(in crate::ui) fn scroll_playlist_to_queue_item(
        &self,
        queue_ix: usize,
        strategy: gpui::ScrollStrategy,
    ) {
        let page = self.app.playlist_page();
        let now = self.playback_view().current_media_uri().is_some();
        let rows = flatten(&page, now.then(String::new), false, self.ui_locale());
        if let Some(row) = rows
            .iter()
            .position(|r| matches!(r, Row::Queue(q, _) if *q == queue_ix))
        {
            self.catalog_ui.queue_scroll.scroll_to_item(row, strategy);
        }
    }

    /// Opens a source row of the playlist page.
    fn open_playlist_target(
        &mut self,
        target: PlaylistTarget,
        title: String,
        cx: &mut Context<Self>,
    ) {
        self.catalog_ui.sidebar_kb_active = false;
        match target {
            PlaylistTarget::PluginEntry { plugin_id, entry } => {
                self.resolve_plugin_entry(
                    &plugin_id,
                    &entry.source_id,
                    &entry.entry_id,
                    Some(title),
                    None,
                    cx,
                );
            }
            PlaylistTarget::Catalog(item) => self.open_catalog_item(item, cx),
        }
    }

    /// Plays queued row `ix` as a cut-in: the source item now playing is where the
    /// queue hands back once it runs out.
    pub(in crate::ui) fn play_queue_row(&mut self, ix: usize, cx: &mut Context<Self>) {
        self.catalog_ui.sidebar_kb_active = false;
        let Some(item) = self.catalog().queue().get(ix).cloned() else {
            return;
        };
        self.app.begin_queue_cut_in();
        self.open_media_uri(&item.uri, Some(item.title), cx);
    }
}

pub(super) fn render_playlist_page(
    model: &Entity<WindowShell>,
    scrollbar_right_inset: f32,
    _window: &Window,
    cx: &mut Context<IrisWindow>,
) -> impl IntoElement + use<> {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let t = ThemeTokens::of(cx);
    let page = m.app.playlist_page();
    let now_title = m
        .playback_view()
        .current_title()
        .map(str::to_owned)
        .or_else(|| {
            m.playback_view()
                .current_media_uri()
                .map(|u| u.display_name())
        });
    let rows = Rc::new(flatten(&page, now_title, m.catalog_ui.played_expanded, loc));
    let row_count = rows.len();

    let header_title = page
        .source_title
        .clone()
        .unwrap_or_else(|| loc.pick("播放列表", "Playlist").to_owned());
    let mode = mode_phrase(loc, m.app.effective_playback_mode());
    let subtitle = match page.position() {
        Some((n, total)) => match loc {
            UiLocale::ZhHans => format!("第 {n} / {total} · {mode}"),
            UiLocale::En => format!("{n} of {total} · {mode}"),
        },
        None => mode.to_owned(),
    };
    let commands = m.plugins().commands();
    let actions = page
        .action_plugin
        .as_deref()
        .map(|pid| plugin_action_buttons(&commands, pid))
        .unwrap_or_default();
    let action_pid = page.action_plugin.clone().unwrap_or_default();
    let queue_write_blocked = m.catalog().is_queue_write_blocked();

    let header = div()
        .w_full()
        .flex_none()
        .px(px(12.))
        .pb(px(8.))
        .flex()
        .flex_col()
        .gap(px(2.))
        .child(
            ellipsis_text(header_title)
                .text_size(t.text_md)
                .text_color(t.text),
        )
        .child(
            div()
                .text_size(t.text_xs)
                .text_color(t.text_dim)
                .child(subtitle),
        )
        .when(!actions.is_empty(), |d| {
            d.child(div().pt(px(6.)).flex().flex_wrap().gap(px(6.)).children(
                actions.into_iter().enumerate().map(|(i, a)| {
                    let pid = action_pid.clone();
                    div()
                        .id(("pl-action", i))
                        .h(px(26.))
                        .px(px(10.))
                        .flex()
                        .items_center()
                        .rounded(t.radius_sm)
                        .border_1()
                        .border_color(t.line)
                        .cursor_pointer()
                        .text_size(t.text_sm)
                        .text_color(t.text_muted)
                        .hover(|s| s.bg(t.hover).text_color(t.text))
                        .child(a.label)
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(model_listener(model, move |this, _, w, cx| {
                            this.notify_ui(cx);
                            this.invoke_plugin_command(&pid, &a.command_id, w, cx);
                        }))
                }),
            ))
        })
        .when(queue_write_blocked, |d| {
            d.child(
                div()
                    .pt(px(4.))
                    .text_size(t.text_xs)
                    .text_color(t.danger)
                    .child(loc.pick(
                        "queue.json 异常：已保留磁盘原文件并暂停自动覆写",
                        "queue.json error: preserved original file on disk and paused auto-save",
                    )),
            )
        });

    let page = Rc::new(page);
    let queue_scroll = m.catalog_ui.queue_scroll.clone();
    let dragging_scroll = m
        .chrome
        .scrub
        .scrollbar_drag
        .is_some_and(|d| d.target == ScrollbarTarget::Queue);
    let weak_scroll = model.downgrade();
    let scrollbar = interactive_scrollbar(
        "playlist-vscroll",
        &queue_scroll,
        dragging_scroll,
        scrollbar_right_inset,
        t,
        move |grab_offset, _, cx| {
            let _ = weak_scroll.update(cx, |this, cx| {
                this.catalog_ui.hovered_queue_row = None;
                this.begin_scrollbar_drag(ScrollbarTarget::Queue, grab_offset, cx);
            });
        },
    );

    let list = uniform_list(
        "sidebar-playlist-scroll",
        row_count,
        cx.processor(
            move |win: &mut IrisWindow, range: Range<usize>, _window, cx| {
                let model = win.model.clone();
                range
                    .filter_map(|ix| {
                        let row = rows.get(ix)?.clone();
                        Some(render_row(&model, ix, row, &page, cx))
                    })
                    .collect::<Vec<_>>()
            },
        ),
    )
    .track_scroll(queue_scroll)
    .size_full();

    div()
        .w_full()
        .flex_1()
        .min_h(px(0.))
        .flex()
        .flex_col()
        .child(header)
        .child(
            div()
                .relative()
                .w_full()
                .flex_1()
                .min_h(px(0.))
                .on_scroll_wheel(model_listener(
                    model,
                    |this, _: &ScrollWheelEvent, _, cx| {
                        if this.catalog_ui.hovered_queue_row.take().is_some() {
                            this.notify_ui(cx);
                        }
                    },
                ))
                .child(list)
                .children(scrollbar),
        )
}

fn base_row(id: impl Into<gpui::ElementId>, _t: ThemeTokens) -> gpui::Stateful<Div> {
    div()
        .id(id)
        .w_full()
        .h(px(ROW_H))
        .px(px(10.))
        .flex()
        .items_center()
        .gap(px(8.))
}

fn render_row(
    model: &Entity<WindowShell>,
    ix: usize,
    row: Row,
    page: &PlaylistPage,
    cx: &mut Context<IrisWindow>,
) -> AnyElement {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let t = ThemeTokens::of(cx);
    match row {
        Row::Section(section, count) => {
            let label = match section {
                Section::NowPlaying => loc.pick("正在播放", "Now Playing"),
                Section::Queue => loc.pick("你排的队列", "Your Queue"),
                Section::Upcoming => loc.pick("接下来 · 来自来源", "Up Next · From Source"),
                Section::Played => loc.pick("已播放", "Played"),
            };
            let expanded = m.catalog_ui.played_expanded;
            let mut d = base_row(("pl-sec", ix), t)
                .pt(px(6.))
                .text_size(t.text_xs)
                .text_color(t.text_faint)
                .when(section == Section::Played, |d| {
                    d.child(if expanded { "▾" } else { "▸" })
                })
                .child(ellipsis_text(label).flex_1())
                .when(count > 0 && section != Section::NowPlaying, |d| {
                    d.child(count.to_string())
                });
            if section == Section::Queue {
                d = d.child(queue_tools(model, ix, t, cx));
            }
            if section == Section::Played {
                d = d
                    .cursor_pointer()
                    .hover(|s| s.text_color(t.text))
                    .on_click(model_listener(model, |this, _, _, cx| {
                        this.catalog_ui.played_expanded = !this.catalog_ui.played_expanded;
                        this.notify_ui(cx);
                    }));
            }
            d.into_any_element()
        }
        Row::NowPlaying(title) => base_row(("pl-now", ix), t)
            .mx(px(4.))
            .rounded(t.radius_sm)
            .bg(t.selected)
            .child(icon(Icon::Play, 12., t.accent))
            .child(
                ellipsis_text(title)
                    .flex_1()
                    .text_size(t.text_sm)
                    .text_color(t.text),
            )
            .into_any_element(),
        Row::Queue(qix, item) => {
            let hovered = m.catalog_ui.hovered_queue_row == Some(qix);
            let kb_focused =
                m.catalog_ui.sidebar_kb_active && m.catalog_ui.queue_focus_index == Some(qix);
            let uri = item.uri.clone();
            let title = item.title.clone();
            let kind = item.kind;
            base_row(("pl-q", ix), t)
                .mx(px(4.))
                .rounded(t.radius_sm)
                .when(kb_focused, |d| d.border_1().border_color(t.accent))
                .cursor_pointer()
                .hover(|s| s.bg(t.hover))
                .child(
                    div()
                        .flex_none()
                        .w(px(16.))
                        .text_size(t.text_xs)
                        .text_color(t.text_faint)
                        .child((qix + 1).to_string()),
                )
                .child(
                    ellipsis_text(item.title)
                        .flex_1()
                        .text_size(t.text_sm)
                        .text_color(t.text_muted),
                )
                .when(hovered, |d| {
                    d.child(
                        row_action_icon(("pl-q-rm", ix), Icon::Close, false, true, t)
                            .tooltip(tip(loc.pick("移出队列", "Remove from Queue"), None))
                            .on_click(model_listener(model, move |this, _, w, cx| {
                                this.app.remove_queue_at(qix);
                                this.catalog_ui.hovered_queue_row = None;
                                this.broadcast_queue_changed_now(Some(w), cx);
                                cx.stop_propagation();
                                this.notify_ui(cx);
                            })),
                    )
                })
                .on_hover(model_listener(model, move |this, h: &bool, _, cx| {
                    let next = if *h {
                        Some(qix)
                    } else if this.catalog_ui.hovered_queue_row == Some(qix) {
                        None
                    } else {
                        return;
                    };
                    if this.catalog_ui.hovered_queue_row != next {
                        this.catalog_ui.hovered_queue_row = next;
                        this.notify_ui(cx);
                    }
                }))
                .on_mouse_down(
                    MouseButton::Right,
                    model_listener(model, move |this, ev: &MouseDownEvent, w, cx| {
                        this.overlays.open_context_menu(ContextMenu {
                            pos: ev.position,
                            target: ContextTarget::Media {
                                uri: uri.clone(),
                                title: title.clone(),
                                kind: Some(kind),
                                folder_id: None,
                            },
                        });
                        this.reconcile_input_focus(w, cx);
                        cx.stop_propagation();
                        this.notify_ui(cx);
                    }),
                )
                .on_click(model_listener(model, move |this, _, _, cx| {
                    this.play_queue_row(qix, cx);
                }))
                .into_any_element()
        }
        Row::Source(six, r) => {
            let played = page.anchor.is_some_and(|a| six < a);
            let title = r.title.clone();
            let target = r.target.clone();
            base_row(("pl-src", ix), t)
                .mx(px(4.))
                .rounded(t.radius_sm)
                .cursor_pointer()
                .hover(|s| s.bg(t.hover))
                .child(
                    ellipsis_text(r.title)
                        .flex_1()
                        .text_size(t.text_sm)
                        .text_color(if played { t.text_faint } else { t.text_muted }),
                )
                .on_click(model_listener(model, move |this, _, _, cx| {
                    this.open_playlist_target(target.clone(), title.clone(), cx);
                }))
                .into_any_element()
        }
        Row::GridLabel(from, to) => base_row(("pl-grid-label", ix), t)
            .text_size(t.text_xs)
            .text_color(t.text_faint)
            .child(format!("{from}–{to}"))
            .into_any_element(),
        Row::Grid(start, end) => {
            let cells = (start..end).filter_map(|six| {
                let r = page.source_rows.get(six)?.clone();
                let current = page.anchor == Some(six);
                let watched = page.anchor.is_some_and(|a| six < a);
                let label: SharedString = episode_number(&r.title)
                    .map_or_else(|| (six + 1).to_string(), |n| n.to_string())
                    .into();
                let title = r.title.clone();
                let target = r.target;
                Some(
                    div()
                        .id(("pl-cell", six))
                        .flex_1()
                        .h(px(26.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(t.radius_sm)
                        .cursor_pointer()
                        .text_size(t.text_sm)
                        .when(current, |d| d.bg(t.accent).text_color(t.window_bg))
                        .when(!current, |d| {
                            d.bg(t.card_bg)
                                .text_color(if watched { t.text_faint } else { t.text_muted })
                                .when(watched, |d| d.opacity(0.55))
                                .hover(|s| s.bg(t.hover).text_color(t.text))
                        })
                        .child(label)
                        .on_click(model_listener(model, move |this, _, _, cx| {
                            this.open_playlist_target(target.clone(), title.clone(), cx);
                        })),
                )
            });
            let pad = NUMBER_GRID_COLUMNS.saturating_sub(end - start);
            base_row(("pl-grid", ix), t)
                .gap(px(4.))
                .children(cells)
                .children((0..pad).map(|_| div().flex_1()))
                .into_any_element()
        }
        Row::PlayedQueue(item) => {
            let uri = item.uri.clone();
            let title = item.title.clone();
            base_row(("pl-played-q", ix), t)
                .mx(px(4.))
                .rounded(t.radius_sm)
                .cursor_pointer()
                .hover(|s| s.bg(t.hover))
                .child(
                    ellipsis_text(item.title)
                        .flex_1()
                        .text_size(t.text_sm)
                        .text_color(t.text_faint),
                )
                .on_click(model_listener(model, move |this, _, _, cx| {
                    this.catalog_ui.sidebar_kb_active = false;
                    this.open_media_uri(&uri, Some(title.clone()), cx);
                }))
                .into_any_element()
        }
        Row::Empty(text) => base_row(("pl-empty", ix), t)
            .text_size(t.text_xs)
            .text_color(t.text_faint)
            .child(ellipsis_text(text).flex_1())
            .into_any_element(),
    }
}

/// Add / import / export / clear tools on the 你排的队列 section row.
fn queue_tools(
    model: &Entity<WindowShell>,
    ix: usize,
    t: ThemeTokens,
    cx: &Context<IrisWindow>,
) -> Div {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let has_items = !m.catalog().queue().is_empty();
    let confirm_clear = m.is_confirming("clear-queue");
    div()
        .flex_none()
        .flex()
        .items_center()
        .gap(px(2.))
        .child(
            compact_icon_button(("pl-q-add", ix), Icon::Plus, false, false, t)
                .tooltip(tip(
                    loc.pick("追加文件到播放队列…", "Add Files to Queue…"),
                    None,
                ))
                .on_click(model_listener(model, |this, _, w, cx| {
                    this.prompt_append_queue(w, cx);
                })),
        )
        .child(
            compact_icon_button(("pl-q-import", ix), Icon::FolderOpen, false, false, t)
                .tooltip(tip(
                    loc.pick("导入 .m3u / .m3u8 播放列表", "Import .m3u / .m3u8 Playlist"),
                    None,
                ))
                .on_click(model_listener(model, |this, _, w, cx| {
                    this.prompt_import_playlist(w, cx);
                })),
        )
        .when(has_items, |d| {
            d.child(
                compact_icon_button(("pl-q-export", ix), Icon::Link, false, false, t)
                    .tooltip(tip(
                        loc.pick("将队列导出为 .m3u8 文件", "Export Queue as .m3u8"),
                        None,
                    ))
                    .on_click(model_listener(model, |this, _, w, cx| {
                        this.prompt_export_playlist(w, cx);
                    })),
            )
            .child(
                compact_icon_button(("pl-q-clear", ix), Icon::Close, confirm_clear, false, t)
                    .tooltip(tip(
                        if confirm_clear {
                            loc.pick("再次点击确认清空", "Click again to confirm")
                        } else {
                            loc.pick("清空播放队列", "Clear Play Queue")
                        },
                        None,
                    ))
                    .on_click(model_listener(model, |this, _, w, cx| {
                        if this.confirm_destructive("clear-queue", cx) {
                            let loc = this.ui_locale();
                            this.app.clear_queue();
                            this.catalog_ui.hovered_queue_row = None;
                            this.catalog_ui.queue_focus_index = None;
                            this.broadcast_queue_changed_now(Some(w), cx);
                            this.notify_ui(cx);
                            this.show_toast(loc.pick("已清空播放队列", "Play queue cleared"), cx);
                        }
                    })),
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use iris_core::catalog::QueueItem;
    use iris_core::media_uri::MediaUri;

    fn row(title: &str) -> PlaylistRow {
        PlaylistRow {
            title: title.into(),
            target: PlaylistTarget::PluginEntry {
                plugin_id: "p".into(),
                entry: iris_api::v2::source::PlaylistEntry {
                    source_id: "s".into(),
                    entry_id: title.into(),
                    title: title.into(),
                    kind: None,
                    duration: None,
                    subtitle: None,
                },
            },
        }
    }

    fn kinds(rows: &[Row]) -> Vec<&'static str> {
        rows.iter()
            .map(|r| match r {
                Row::Section(Section::NowPlaying, _) => "sec-now",
                Row::Section(Section::Queue, _) => "sec-queue",
                Row::Section(Section::Upcoming, _) => "sec-next",
                Row::Section(Section::Played, _) => "sec-played",
                Row::NowPlaying(_) => "now",
                Row::Queue(..) => "q",
                Row::Source(..) => "src",
                Row::GridLabel(..) => "grid-label",
                Row::Grid(..) => "grid",
                Row::PlayedQueue(_) => "played-q",
                Row::Empty(_) => "empty",
            })
            .collect()
    }

    #[test]
    fn sections_follow_the_contract_order_and_played_stays_collapsed() {
        let page = PlaylistPage {
            source_rows: vec![row("a"), row("b"), row("c")],
            anchor: Some(1),
            queue: vec![(
                0,
                QueueItem::new(
                    MediaUri::HttpUrl("https://x/1".into()),
                    "q1",
                    iris_core::library::Kind::Video,
                ),
            )],
            ..Default::default()
        };
        let rows = flatten(&page, Some("b".into()), false, UiLocale::ZhHans);
        assert_eq!(
            kinds(&rows),
            [
                "sec-now",
                "now",
                "sec-queue",
                "q",
                "sec-next",
                "src",
                "sec-played"
            ]
        );
        let rows = flatten(&page, Some("b".into()), true, UiLocale::ZhHans);
        assert_eq!(kinds(&rows).last(), Some(&"src"));
    }

    #[test]
    fn long_episode_lists_become_six_column_grids_segmented_by_thirty() {
        let titles: Vec<String> = (1..=40).map(|n| format!("第{n}集")).collect();
        let page = PlaylistPage {
            source_rows: titles.iter().map(|t| row(t)).collect(),
            anchor: Some(3),
            number_grid: true,
            ..Default::default()
        };
        let rows = flatten(&page, None, false, UiLocale::ZhHans);
        let grid: Vec<(usize, usize)> = rows
            .iter()
            .filter_map(|r| match r {
                Row::Grid(s, e) => Some((*s, *e)),
                _ => None,
            })
            .collect();
        // 30 → 5 rows of 6; the remaining 10 → 6 + 4.
        assert_eq!(grid.len(), 7);
        assert_eq!(grid[4], (24, 30));
        assert_eq!(grid[5], (30, 36));
        assert_eq!(grid[6], (36, 40));
        let labels: Vec<(usize, usize)> = rows
            .iter()
            .filter_map(|r| match r {
                Row::GridLabel(a, b) => Some((*a, *b)),
                _ => None,
            })
            .collect();
        assert_eq!(labels, [(1, 30), (31, 40)]);
        assert!(!kinds(&rows).contains(&"sec-played"));
    }
}
