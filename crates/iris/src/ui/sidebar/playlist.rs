//! 播放列表 page: source header and position, the current plugin's action buttons, then
//! 正在播放, 手动队列, 自动续播 · 来源列表 (a number grid for long episode lists) and a
//! collapsed 已播放, all as fixed-height rows of one virtualized list.

use crate::ui::kit::IconSize;
use std::ops::Range;
use std::rc::Rc;

use gpui::{
    AnyElement, Context, Div, Entity, InteractiveElement, IntoElement, MouseButton, MouseDownEvent,
    ParentElement, SharedString, StatefulInteractiveElement, Styled, div, prelude::FluentBuilder,
    px, relative, uniform_list,
};
use iris_app::UiLocale;
use iris_app::sidebar_pages::{
    NUMBER_GRID_COLUMNS, PlaylistSection, PlaylistTarget, PlaylistView, PlaylistVirtualRow,
    episode_number, plugin_action_buttons,
};
use iris_core::catalog::PlayQueue;
use iris_core::media_uri::MediaUri;
use iris_core::settings::OnEof;
use iris_core::store::QueueStoreError;

use super::super::context_menu::ContextTarget;
use super::super::kit::list_row::{
    interactive_scrollbar, media_row_id, row_action_icon, with_hover_actions,
};
use super::super::kit::{Button, ellipsis_text, icon, tip};
use super::super::state::ScrollbarTarget;
use super::super::views::model_listener;
use super::super::{IrisWindow, WindowShell};
use crate::assets::Icon;
use crate::theme::{SPACE_LG, SPACE_SM, SPACE_XS, ThemeTokens};

const ROW_PAD_X: f32 = 10.;
const SECTION_PT_COMPACT: f32 = 3.;
const SECTION_PT_REGULAR: f32 = 6.;
const GRID_PROGRESS_H: f32 = 2.;
const TOOLS_GAP: f32 = 2.;
const WARNING_GAP: f32 = 6.;

/// Standard playlist-page row height (design 03).
pub(in crate::ui) const PLAYLIST_ROW_H: f32 = 32.;
/// Compact playlist-page row height for short windows (`vp_h < 480`).
pub(in crate::ui) const COMPACT_PLAYLIST_ROW_H: f32 = 28.;

/// Pure playlist row height resolver (`28px` when `compact_header` is active, else `32px`).
pub(in crate::ui) const fn playlist_row_height(compact_header: bool) -> f32 {
    if compact_header {
        COMPACT_PLAYLIST_ROW_H
    } else {
        PLAYLIST_ROW_H
    }
}

/// Focused navigable item on the 播放列表 page (covers Queue rows, Upcoming source rows,
/// and Episode number grid cells).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::ui) enum PlaylistFocusTarget {
    /// Entry in the play queue by its `PlayQueue` index.
    Queue(usize),
    /// Entry in the active source list by its source index (Upcoming list row or Number Grid cell).
    Source(usize),
}

/// Keyboard navigation direction on the 播放列表 page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::ui) enum PlaylistNavKey {
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
}

/// Clamps / validates `current` against `view`, dropping stale targets.
pub(in crate::ui) fn clamp_playlist_focus(
    view: &PlaylistView<'_>,
    current: Option<PlaylistFocusTarget>,
) -> Option<PlaylistFocusTarget> {
    match current? {
        PlaylistFocusTarget::Queue(qix) => view
            .last_queue_index()
            .map(|last| PlaylistFocusTarget::Queue(qix.min(last))),
        PlaylistFocusTarget::Source(six) => {
            let range = view.navigable_source_range();
            (!range.is_empty())
                .then(|| PlaylistFocusTarget::Source(six.clamp(range.start, range.end - 1)))
        }
    }
}

/// Chooses the initial keyboard focus target when activating sidebar navigation on the
/// 播放列表 page: keeps a valid prior focus, otherwise focuses the active grid cell,
/// first queue item, or first upcoming source row.
pub(in crate::ui) fn initial_playlist_focus(
    view: &PlaylistView<'_>,
    prior: Option<PlaylistFocusTarget>,
) -> Option<PlaylistFocusTarget> {
    if let Some(valid) = clamp_playlist_focus(view, prior) {
        return Some(valid);
    }
    if let Some(ix) = view.current_queue_index() {
        return Some(PlaylistFocusTarget::Queue(ix));
    }
    if view.number_grid()
        && let Some(anchor) = view.anchor()
        && anchor < view.source_len()
    {
        return Some(PlaylistFocusTarget::Source(anchor));
    }
    if let Some(qix) = view.first_queue_index() {
        return Some(PlaylistFocusTarget::Queue(qix));
    }
    let range = view.navigable_source_range();
    (!range.is_empty()).then_some(PlaylistFocusTarget::Source(range.start))
}

fn step_grid_focus(
    view: &PlaylistView<'_>,
    six: usize,
    total: usize,
    key: PlaylistNavKey,
    first_target: impl FnOnce() -> Option<PlaylistFocusTarget>,
) -> Option<PlaylistFocusTarget> {
    let cols = NUMBER_GRID_COLUMNS;
    match key {
        PlaylistNavKey::Right if six + 1 < total => Some(PlaylistFocusTarget::Source(six + 1)),
        PlaylistNavKey::Right => first_target(),
        PlaylistNavKey::Left if six > 0 => Some(PlaylistFocusTarget::Source(six - 1)),
        PlaylistNavKey::Left => view
            .last_queue_index()
            .map(PlaylistFocusTarget::Queue)
            .or(Some(PlaylistFocusTarget::Source(total - 1))),
        PlaylistNavKey::Down if six + cols < total => Some(PlaylistFocusTarget::Source(six + cols)),
        PlaylistNavKey::Down => {
            let cur_row = six / cols;
            let last_row = (total - 1) / cols;
            if cur_row < last_row {
                Some(PlaylistFocusTarget::Source(total - 1))
            } else if let Some(first_q) = view.first_queue_index() {
                Some(PlaylistFocusTarget::Queue(first_q))
            } else {
                Some(PlaylistFocusTarget::Source((six % cols).min(total - 1)))
            }
        }
        PlaylistNavKey::Up if six >= cols => Some(PlaylistFocusTarget::Source(six - cols)),
        PlaylistNavKey::Up => view
            .last_queue_index()
            .map(PlaylistFocusTarget::Queue)
            .or_else(|| {
                let col = six % cols;
                let last_row_start = ((total - 1) / cols) * cols;
                Some(PlaylistFocusTarget::Source(
                    (last_row_start + col).min(total - 1),
                ))
            }),
        PlaylistNavKey::Home | PlaylistNavKey::End => unreachable!(),
    }
}

/// Steps keyboard focus across Queue rows, Upcoming source rows, and 6-column Episode Number Grid cells.
pub(in crate::ui) fn step_playlist_focus(
    view: &PlaylistView<'_>,
    current: Option<PlaylistFocusTarget>,
    key: PlaylistNavKey,
) -> Option<PlaylistFocusTarget> {
    let src = view.navigable_source_range();
    let first_target = || -> Option<PlaylistFocusTarget> {
        view.first_queue_index()
            .map(PlaylistFocusTarget::Queue)
            .or_else(|| (!src.is_empty()).then_some(PlaylistFocusTarget::Source(src.start)))
    };
    let last_target = || -> Option<PlaylistFocusTarget> {
        if !src.is_empty() {
            Some(PlaylistFocusTarget::Source(src.end - 1))
        } else {
            view.last_queue_index().map(PlaylistFocusTarget::Queue)
        }
    };

    match key {
        PlaylistNavKey::Home => return first_target(),
        PlaylistNavKey::End => return last_target(),
        _ => {}
    }

    let Some(cur) = clamp_playlist_focus(view, current) else {
        return match key {
            PlaylistNavKey::Up | PlaylistNavKey::Left => last_target(),
            PlaylistNavKey::Down | PlaylistNavKey::Right => first_target(),
            PlaylistNavKey::Home | PlaylistNavKey::End => unreachable!(),
        };
    };

    match cur {
        PlaylistFocusTarget::Queue(qix) => match key {
            PlaylistNavKey::Down => {
                if qix + 1 < view.queue_len() {
                    Some(PlaylistFocusTarget::Queue(qix + 1))
                } else if !src.is_empty() {
                    Some(PlaylistFocusTarget::Source(src.start))
                } else {
                    view.first_queue_index().map(PlaylistFocusTarget::Queue)
                }
            }
            PlaylistNavKey::Up => {
                if let Some(prev_q) = qix.checked_sub(1) {
                    Some(PlaylistFocusTarget::Queue(prev_q))
                } else if !src.is_empty() {
                    Some(PlaylistFocusTarget::Source(src.end - 1))
                } else {
                    view.last_queue_index().map(PlaylistFocusTarget::Queue)
                }
            }
            PlaylistNavKey::Left | PlaylistNavKey::Right => Some(cur),
            PlaylistNavKey::Home | PlaylistNavKey::End => unreachable!(),
        },
        PlaylistFocusTarget::Source(six) if !view.number_grid() => match key {
            PlaylistNavKey::Down => {
                if six + 1 < src.end {
                    Some(PlaylistFocusTarget::Source(six + 1))
                } else {
                    first_target()
                }
            }
            PlaylistNavKey::Up => {
                if six > src.start {
                    Some(PlaylistFocusTarget::Source(six - 1))
                } else if let Some(last_q) = view.last_queue_index() {
                    Some(PlaylistFocusTarget::Queue(last_q))
                } else {
                    Some(PlaylistFocusTarget::Source(src.end - 1))
                }
            }
            PlaylistNavKey::Left | PlaylistNavKey::Right => Some(cur),
            PlaylistNavKey::Home | PlaylistNavKey::End => unreachable!(),
        },
        PlaylistFocusTarget::Source(six) => step_grid_focus(view, six, src.end, key, first_target),
    }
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
    /// Scrolls the playlist page so `target` (Queue row, Upcoming source row, or Grid cell) is visible.
    pub(in crate::ui) fn scroll_playlist_to_target(
        &self,
        target: PlaylistFocusTarget,
        strategy: gpui::ScrollStrategy,
    ) {
        let view = self.app.playlist_view();
        let has_now = self.playback_view().current_title().is_some()
            || self.playback_view().current_media_uri().is_some();
        let row_pos = match target {
            PlaylistFocusTarget::Queue(qix) => view.flat_row_index_for_queue(qix, has_now),
            PlaylistFocusTarget::Source(six) => {
                view.flat_row_index_for_source(six, has_now, self.catalog_ui.played_expanded)
            }
        };
        if let Some(row) = row_pos {
            self.catalog_ui.queue_scroll.scroll_to_item(row, strategy);
        }
    }

    /// Opens a source row of the playlist page.
    pub(in crate::ui) fn open_playlist_target(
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
        self.dismiss_floating_sidebar_if_open(cx);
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
        self.dismiss_floating_sidebar_if_open(cx);
    }

    /// Re-clamps keyboard playlist focus against the current queue/source rows.
    pub(in crate::ui) fn clamp_playlist_focus(&mut self) {
        let view = self.app.playlist_view();
        self.catalog_ui.playlist_focus =
            clamp_playlist_focus(&view, self.catalog_ui.playlist_focus);
    }
}

pub(super) fn render_playlist_page(
    model: &Entity<WindowShell>,
    scrollbar_right_inset: f32,
    compact_header: bool,
    cx: &mut Context<IrisWindow>,
) -> impl IntoElement + use<> {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let t = ThemeTokens::of(cx);
    let row_h = playlist_row_height(compact_header);
    let view = m.app.playlist_view();
    let now_title: Option<SharedString> = m
        .playback_view()
        .current_title()
        .map(|s| SharedString::from(s.to_owned()))
        .or_else(|| {
            m.playback_view()
                .current_media_uri()
                .map(|u| SharedString::from(u.display_name()))
        });
    let has_now_playing = now_title.is_some();
    let row_count = view.virtual_row_count(has_now_playing, m.catalog_ui.played_expanded);

    let header_title = if view.current_queue_index().is_some() {
        loc.pick("手动队列", "Play Queue").to_owned()
    } else {
        view.source_title()
            .map(str::to_owned)
            .unwrap_or_else(|| loc.pick("播放列表", "Playlist").to_owned())
    };
    let mode = mode_phrase(loc, m.app.effective_playback_mode());
    let subtitle = match view
        .current_queue_index()
        .map(|i| (i + 1, view.queue_len()))
        .or_else(|| view.position())
    {
        Some((n, total)) => match loc {
            UiLocale::ZhHans => format!("第 {n} / {total} · {mode}"),
            UiLocale::En => format!("{n} of {total} · {mode}"),
        },
        None => mode.to_owned(),
    };
    let commands = m.plugins().commands();
    let actions = view
        .action_plugin()
        .map(|pid| plugin_action_buttons(&commands, pid))
        .unwrap_or_default();
    let action_pid = view.action_plugin().unwrap_or_default().to_owned();
    let queue_warning = m.queue_save_warning();

    let header_px = if compact_header { 10. } else { 12. };
    let header_pb = if compact_header { 4. } else { 8. };
    let header_gap = if compact_header { 1. } else { 2. };
    let action_btn_h = if compact_header { 22. } else { 26. };
    let action_pt = if compact_header { 4. } else { 6. };
    let header = div()
        .w_full()
        .flex_none()
        .px(px(header_px))
        .pb(px(header_pb))
        .flex()
        .flex_col()
        .gap(px(header_gap))
        .child(
            ellipsis_text(header_title)
                .text_size(if compact_header { t.text_sm } else { t.text_md })
                .text_color(t.text),
        )
        .child(
            div()
                .text_size(t.text_xs)
                .text_color(t.text_dim)
                .child(subtitle),
        )
        .when(!actions.is_empty(), |d| {
            d.child(
                div()
                    .pt(px(action_pt))
                    .flex()
                    .flex_wrap()
                    .gap(px(6.))
                    .children(actions.into_iter().enumerate().map(|(i, a)| {
                        let pid = action_pid.clone();
                        div()
                            .id(("pl-action", i))
                            .h(px(action_btn_h))
                            .px(px(if compact_header { 8. } else { 10. }))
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
                    })),
            )
        });

    let queue_scroll = &m.catalog_ui.queue_scroll;
    let dragging_scroll = m
        .chrome
        .scrub
        .scrollbar_drag
        .is_some_and(|d| d.target == ScrollbarTarget::Queue);
    let weak_scroll = model.downgrade();
    let scrollbar = interactive_scrollbar(
        "playlist-vscroll",
        queue_scroll,
        dragging_scroll,
        scrollbar_right_inset,
        t,
        move |grab_offset, _, cx| {
            let _ = weak_scroll.update(cx, |this, cx| {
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
                let m = model.read(cx);
                let view = m.app.playlist_view();
                let played_expanded = m.catalog_ui.played_expanded;
                let t = ThemeTokens::of(cx);
                let ctx = PlaylistRowCtx {
                    model: &model,
                    m,
                    view: &view,
                    now_title: now_title.as_ref(),
                    row_h,
                    t,
                };
                range
                    .filter_map(|ix| {
                        let vrow = view.virtual_row_at(ix, has_now_playing, played_expanded)?;
                        Some(render_row(&ctx, ix, vrow))
                    })
                    .collect::<Vec<_>>()
            },
        ),
    )
    .track_scroll(queue_scroll)
    .size_full();

    super::queue::drop_zone(div().id("playlist-drop"), model, None, t)
        .w_full()
        .flex_1()
        .min_h_0()
        .flex()
        .flex_col()
        .child(header)
        .child(
            div()
                .relative()
                .w_full()
                .flex_1()
                .min_h_0()
                .child(list)
                .children(scrollbar),
        )
        // Keep the rows and the clear button fixed when an edit fails.
        .when_some(queue_warning, |d, warning| {
            d.child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(WARNING_GAP))
                    .px(px(header_px))
                    .py(px(WARNING_GAP))
                    .text_size(t.text_xs)
                    .text_color(t.danger)
                    .child(div().flex_1().min_w_0().child(warning))
                    .when(
                        m.catalog().queue_save_error() == Some(QueueStoreError::Io),
                        |d| {
                            d.child(
                                div()
                                    .id("retry-save-queue")
                                    .flex_none()
                                    .cursor_pointer()
                                    .px(px(WARNING_GAP))
                                    .py(px(SPACE_XS))
                                    .rounded(t.radius_sm)
                                    .text_color(t.accent)
                                    .hover(|s| s.bg(t.hover))
                                    .child(loc.pick("重试", "Retry"))
                                    .on_click(model_listener(model, |this, _, _, cx| {
                                        if this.catalog().queue_save_error()
                                            == Some(QueueStoreError::Io)
                                        {
                                            this.app.save_queue_if_allowed();
                                            this.show_queue_update(
                                                this.ui_locale().pick("队列已保存", "Queue saved"),
                                                cx,
                                            );
                                            this.notify_ui(cx);
                                        }
                                    })),
                            )
                        },
                    ),
            )
        })
}

fn base_row(id: impl Into<gpui::ElementId>, row_h: f32) -> gpui::Stateful<Div> {
    div()
        .id(id)
        .w_full()
        .h(px(row_h))
        .px(px(ROW_PAD_X))
        .flex()
        .items_center()
        .gap(px(SPACE_SM))
}

fn playlist_target_uri(target: &PlaylistTarget) -> MediaUri {
    match target {
        PlaylistTarget::PluginEntry { plugin_id, entry } => MediaUri::Plugin {
            plugin_id: plugin_id.clone(),
            source_id: entry.source_id.clone(),
            entry_id: entry.entry_id.clone(),
        },
        PlaylistTarget::Catalog(item) => item.uri.clone(),
    }
}

fn playlist_target_row_id(target: &PlaylistTarget) -> gpui::ElementId {
    media_row_id("pl-src", &playlist_target_uri(target))
}

fn playlist_section_id(section: PlaylistSection) -> gpui::ElementId {
    let name = match section {
        PlaylistSection::NowPlaying => "pl-sec-now",
        PlaylistSection::Queue => "pl-sec-queue",
        PlaylistSection::Upcoming => "pl-sec-upcoming",
        PlaylistSection::Played => "pl-sec-played",
    };
    name.into()
}

fn queue_row_matches(queue: &PlayQueue, index: usize, expected: &MediaUri) -> bool {
    queue.get(index).is_some_and(|item| &item.uri == expected)
}

struct PlaylistRowCtx<'a> {
    model: &'a Entity<WindowShell>,
    m: &'a WindowShell,
    view: &'a PlaylistView<'a>,
    now_title: Option<&'a SharedString>,
    row_h: f32,
    t: ThemeTokens,
}

fn render_section_row(
    ctx: &PlaylistRowCtx<'_>,
    ix: usize,
    section: PlaylistSection,
    count: usize,
) -> AnyElement {
    let t = ctx.t;
    let loc = ctx.m.ui_locale();
    let label = match section {
        PlaylistSection::NowPlaying => loc.pick("正在播放", "Now Playing"),
        PlaylistSection::Queue => loc.pick("手动队列", "Play Queue"),
        PlaylistSection::Upcoming => loc.pick("自动续播 · 来源列表", "Auto-play · Source"),
        PlaylistSection::Played => loc.pick("已播放", "Played"),
    };
    let expanded = ctx.m.catalog_ui.played_expanded;
    let mut d = base_row(playlist_section_id(section), ctx.row_h)
        .pt(px(if ctx.row_h <= COMPACT_PLAYLIST_ROW_H {
            SECTION_PT_COMPACT
        } else {
            SECTION_PT_REGULAR
        }))
        .text_size(t.text_xs)
        .text_color(t.text_faint)
        .when(section == PlaylistSection::Played, |d| {
            d.child(if expanded { "▾" } else { "▸" })
        })
        .child(ellipsis_text(label).flex_1())
        .when(count > 0 && section != PlaylistSection::NowPlaying, |d| {
            d.child(count.to_string())
        });
    if section == PlaylistSection::Queue {
        d = d.child(queue_tools(ctx.model, ctx.m, ix, t));
    }
    if section == PlaylistSection::Played {
        d = d
            .cursor_pointer()
            .hover(|s| s.text_color(t.text))
            .on_click(model_listener(ctx.model, |this, _, _, cx| {
                this.catalog_ui.played_expanded = !this.catalog_ui.played_expanded;
                this.notify_ui(cx);
            }));
    }
    d.into_any_element()
}

fn render_queue_row(
    ctx: &PlaylistRowCtx<'_>,
    qix: usize,
    kb_focus: Option<PlaylistFocusTarget>,
) -> AnyElement {
    let Some(item) = ctx.view.queue_item_by_index(qix) else {
        return div().into_any_element();
    };
    let t = ctx.t;
    let loc = ctx.m.ui_locale();
    let kb_focused = kb_focus == Some(PlaylistFocusTarget::Queue(qix));
    let uri = Rc::new(item.uri.clone());
    let menu_uri = uri.clone();
    let remove_uri = uri.clone();
    let title = SharedString::from(item.title.clone());
    let kind = item.kind;
    let playing = ctx.view.current_queue_index() == Some(qix);
    let row = base_row(media_row_id("pl-q", &uri), ctx.row_h)
        .mx(px(SPACE_XS))
        .rounded(t.radius_sm)
        .when(kb_focused, |d| {
            d.bg(t.hover).border_1().border_color(t.accent)
        })
        .when(playing, |d| {
            d.bg(t.selected)
                .child(icon(Icon::Play, IconSize::Sm, t.accent, t))
        })
        .cursor_pointer()
        .hover(|s| s.bg(t.hover))
        .child(
            div()
                .flex_none()
                .min_w(px(SPACE_LG))
                .text_size(t.text_xs)
                .text_color(t.text_faint)
                .child((qix + 1).to_string()),
        );
    let row = super::queue::drop_zone(row, ctx.model, Some(item.uri.clone()), t);
    let remove = row_action_icon("pl-q-rm", Icon::Close, false, true, t)
        .tooltip(tip(loc.pick("移出队列", "Remove from Queue"), None))
        .on_click(model_listener(ctx.model, move |this, _, w, cx| {
            cx.stop_propagation();
            if queue_row_matches(this.catalog().queue(), qix, &remove_uri)
                && this.app.remove_queue_uri(&remove_uri)
            {
                this.clamp_playlist_focus();
                this.broadcast_queue_changed_now(Some(w), cx);
                this.notify_ui(cx);
            }
        }));
    with_hover_actions(
        row,
        SPACE_SM,
        || {
            ellipsis_text(title.clone())
                .flex_1()
                .text_size(t.text_sm)
                .text_color(if playing { t.accent } else { t.text_muted })
        },
        None,
        remove,
    )
    .on_mouse_down(
        MouseButton::Right,
        model_listener(ctx.model, move |this, ev: &MouseDownEvent, w, cx| {
            this.open_context_menu_at(
                ev.position,
                ContextTarget::Media {
                    uri: menu_uri.as_ref().clone(),
                    title: title.to_string(),
                    kind: Some(kind),
                    folder_id: None,
                },
                w,
                cx,
            );
        }),
    )
    .on_click(model_listener(ctx.model, move |this, _, _, cx| {
        if queue_row_matches(this.catalog().queue(), qix, &uri) {
            this.play_queue_row(qix, cx);
        }
    }))
    .into_any_element()
}

fn draggable_source(
    row: gpui::Stateful<Div>,
    target: &PlaylistTarget,
    m: &WindowShell,
) -> gpui::Stateful<Div> {
    match target {
        PlaylistTarget::Catalog(item) => row.when_some(
            iris_core::catalog::QueueItem::from_catalog_item(item),
            |row, q| super::queue::draggable(row, q, m),
        ),
        PlaylistTarget::PluginEntry { .. } => row,
    }
}

fn render_source_row(
    ctx: &PlaylistRowCtx<'_>,
    six: usize,
    kb_focus: Option<PlaylistFocusTarget>,
) -> AnyElement {
    let Some(r) = ctx.view.source_row(six) else {
        return div().into_any_element();
    };
    let t = ctx.t;
    let played = r.watched;
    let kb_focused = kb_focus == Some(PlaylistFocusTarget::Source(six));
    let title = r.title.clone();
    let target = r.target;
    let row_id = playlist_target_row_id(&target);
    let row = base_row(row_id, ctx.row_h);
    let row = draggable_source(row, &target, ctx.m);
    row.mx(px(SPACE_XS))
        .rounded(t.radius_sm)
        .when(kb_focused, |d| {
            d.bg(t.hover).border_1().border_color(t.accent)
        })
        .cursor_pointer()
        .hover(|s| s.bg(t.hover))
        .child(
            ellipsis_text(r.title)
                .flex_1()
                .text_size(t.text_sm)
                .text_color(if kb_focused {
                    t.text
                } else if played {
                    t.text_faint
                } else {
                    t.text_muted
                }),
        )
        .on_click(model_listener(ctx.model, move |this, _, _, cx| {
            if this
                .app
                .playlist_view()
                .source_row(six)
                .is_none_or(|row| row.target != target)
            {
                return;
            }
            this.open_playlist_target(target.clone(), title.clone(), cx);
        }))
        .into_any_element()
}

fn render_grid_cell(
    ctx: &PlaylistRowCtx<'_>,
    six: usize,
    cell_h: f32,
    kb_focus: Option<PlaylistFocusTarget>,
) -> Option<gpui::Stateful<Div>> {
    let r = ctx.view.source_row(six)?;
    let t = ctx.t;
    let current = ctx.view.anchor() == Some(six);
    let watched = r.watched;
    let partial_ratio = (!current)
        .then_some(r.watched_ratio)
        .flatten()
        .filter(|ratio| *ratio > 0.01 && *ratio < 0.99);
    let kb_focused = kb_focus == Some(PlaylistFocusTarget::Source(six));
    let label: SharedString = episode_number(&r.title)
        .map_or_else(|| (six + 1).to_string(), |n| n.to_string())
        .into();
    let title = r.title;
    let target = r.target;
    let cell_id = playlist_target_row_id(&target);
    Some(
        draggable_source(div().id(cell_id), &target, ctx.m)
            .relative()
            .overflow_hidden()
            .flex_1()
            .h(px(cell_h))
            .flex()
            .items_center()
            .justify_center()
            .rounded(t.radius_sm)
            .cursor_pointer()
            .text_size(t.text_sm)
            .when(current, |d| {
                d.bg(t.accent)
                    .text_color(t.window_bg)
                    .when(kb_focused, |d| d.border_2().border_color(t.text))
            })
            .when(!current, |d| {
                d.bg(if kb_focused { t.hover } else { t.card_bg })
                    .text_color(if kb_focused {
                        t.text
                    } else if watched {
                        t.text_faint
                    } else {
                        t.text_muted
                    })
                    .when(kb_focused, |d| d.border_1().border_color(t.accent))
                    .when(watched && !kb_focused, |d| d.opacity(0.55))
                    .hover(|s| s.bg(t.hover).text_color(t.text))
            })
            .child(label)
            .when_some(partial_ratio, |d, ratio| {
                d.child(
                    div()
                        .absolute()
                        .left_0()
                        .right_0()
                        .bottom_0()
                        .h(px(GRID_PROGRESS_H))
                        .bg(t.line)
                        .child(div().h_full().w(relative(ratio)).bg(t.text_faint)),
                )
            })
            .on_click(model_listener(ctx.model, move |this, _, _, cx| {
                if this
                    .app
                    .playlist_view()
                    .source_row(six)
                    .is_none_or(|row| row.target != target)
                {
                    return;
                }
                this.open_playlist_target(target.clone(), title.clone(), cx);
            })),
    )
}

fn render_grid_row(
    ctx: &PlaylistRowCtx<'_>,
    start: usize,
    end: usize,
    cell_h: f32,
    kb_focus: Option<PlaylistFocusTarget>,
) -> AnyElement {
    let cells = (start..end).filter_map(|six| render_grid_cell(ctx, six, cell_h, kb_focus));
    let pad = NUMBER_GRID_COLUMNS.saturating_sub(end - start);
    let row_id = (start..end)
        .find_map(|six| {
            ctx.view
                .source_row(six)
                .map(|row| playlist_target_row_id(&row.target))
        })
        .unwrap_or_else(|| ("pl-grid", start).into());
    base_row(row_id, ctx.row_h)
        .gap(px(SPACE_XS))
        .children(cells)
        .children((0..pad).map(|_| div().flex_1()))
        .into_any_element()
}

fn render_played_queue_row(ctx: &PlaylistRowCtx<'_>, played_index: usize) -> AnyElement {
    let Some(item) = ctx.view.played_queue_item(played_index) else {
        return div().into_any_element();
    };
    let t = ctx.t;
    let uri = item.uri.clone();
    let title = item.title.clone();
    let row_id = media_row_id("pl-played-q", &uri);
    base_row(row_id, ctx.row_h)
        .mx(px(SPACE_XS))
        .rounded(t.radius_sm)
        .cursor_pointer()
        .hover(|s| s.bg(t.hover))
        .child(
            ellipsis_text(item.title.clone())
                .flex_1()
                .text_size(t.text_sm)
                .text_color(t.text_faint),
        )
        .on_click(model_listener(ctx.model, move |this, _, _, cx| {
            let current = this.app.playlist_view().played_queue_item(played_index);
            if current.is_none_or(|item| item.uri != uri) {
                return;
            }
            this.catalog_ui.sidebar_kb_active = false;
            this.open_media_uri(&uri, Some(title.clone()), cx);
            this.dismiss_floating_sidebar_if_open(cx);
        }))
        .into_any_element()
}

fn render_row(ctx: &PlaylistRowCtx<'_>, ix: usize, row: PlaylistVirtualRow) -> AnyElement {
    let t = ctx.t;
    let loc = ctx.m.ui_locale();
    let kb_focus = ctx
        .m
        .catalog_ui
        .sidebar_kb_active
        .then(|| clamp_playlist_focus(ctx.view, ctx.m.catalog_ui.playlist_focus))
        .flatten();
    let cell_h = (ctx.row_h - 6.).max(20.);
    match row {
        PlaylistVirtualRow::Section(section, count) => render_section_row(ctx, ix, section, count),
        PlaylistVirtualRow::NowPlaying => base_row(("pl-now", ix), ctx.row_h)
            .mx(px(SPACE_XS))
            .rounded(t.radius_sm)
            .bg(t.selected)
            .child(icon(Icon::Play, IconSize::Sm, t.accent, t))
            .child(
                ellipsis_text(ctx.now_title.cloned().unwrap_or_default())
                    .flex_1()
                    .text_size(t.text_sm)
                    .text_color(t.text),
            )
            .into_any_element(),
        PlaylistVirtualRow::Queue { queue_index } => render_queue_row(ctx, queue_index, kb_focus),
        PlaylistVirtualRow::Source { source_index } => {
            render_source_row(ctx, source_index, kb_focus)
        }
        PlaylistVirtualRow::GridLabel { from, to } => base_row(("pl-grid-label", ix), ctx.row_h)
            .text_size(t.text_xs)
            .text_color(t.text_faint)
            .child(format!("{from}–{to}"))
            .into_any_element(),
        PlaylistVirtualRow::Grid { start, end } => {
            render_grid_row(ctx, start, end, cell_h, kb_focus)
        }
        PlaylistVirtualRow::PlayedQueue { played_index } => {
            render_played_queue_row(ctx, played_index)
        }
        PlaylistVirtualRow::EmptyQueue => base_row(("pl-empty", ix), ctx.row_h)
            .text_size(t.text_xs)
            .text_color(t.text_faint)
            .child(
                ellipsis_text(loc.pick(
                    "拖入文件，或右键选择「加入队列」",
                    "Drop files or right-click to add to queue",
                ))
                .flex_1(),
            )
            .into_any_element(),
    }
}

/// Add / import / export / clear tools on the 手动队列 section row.
fn queue_tools(model: &Entity<WindowShell>, m: &WindowShell, ix: usize, t: ThemeTokens) -> Div {
    let loc = m.ui_locale();
    let has_items = !m.catalog().queue().is_empty();
    let confirm_clear = m.is_confirming("clear-queue");
    div()
        .flex_none()
        .flex()
        .items_center()
        .gap(px(TOOLS_GAP))
        .child(
            Button::compact_icon(("pl-q-add", ix), Icon::Plus, t)
                .tooltip(tip(
                    loc.pick("追加文件到播放队列", "Add Files to Queue"),
                    None,
                ))
                .on_click(model_listener(model, |this, _, w, cx| {
                    this.prompt_append_queue(w, cx);
                })),
        )
        .child(
            Button::compact_icon(("pl-q-import", ix), Icon::FolderOpen, t)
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
                Button::compact_icon(("pl-q-export", ix), Icon::Link, t)
                    .tooltip(tip(
                        loc.pick("将队列导出为 .m3u8 文件", "Export Queue as .m3u8"),
                        None,
                    ))
                    .on_click(model_listener(model, |this, _, w, cx| {
                        this.prompt_export_playlist(w, cx);
                    })),
            )
            .child(
                Button::compact_icon(("pl-q-clear", ix), Icon::Close, t)
                    .selected(confirm_clear)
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
                            if matches!(
                                this.catalog_ui.playlist_focus,
                                Some(PlaylistFocusTarget::Queue(_))
                            ) {
                                this.catalog_ui.playlist_focus = None;
                            }
                            this.broadcast_queue_changed_now(Some(w), cx);
                            this.notify_ui(cx);
                            this.show_queue_update(
                                loc.pick("已清空播放队列", "Play queue cleared"),
                                cx,
                            );
                        }
                    })),
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use iris_core::catalog::QueueItem;

    struct TestPlaylistRig {
        dir: std::path::PathBuf,
        catalog: iris_app::CatalogController,
        plugins: iris_app::PluginController,
    }

    impl Drop for TestPlaylistRig {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    impl TestPlaylistRig {
        fn new(
            tag: &str,
            source_titles: &[&str],
            anchor_idx: Option<usize>,
            queue_names: &[&str],
        ) -> (Self, Option<MediaUri>) {
            use iris_core::bookmarks::LocationStore;
            use iris_core::catalog::{LocalDirectory, SidebarMode};
            use iris_core::library::{Entry, Kind, SortBy, SortOrder};
            use iris_core::store::Store;
            use iris_core::vault::CredentialVault;
            use iris_plugin_host::PluginHost;
            use std::time::Instant;

            let dir = std::env::temp_dir().join(format!(
                "iris-playlist-ui-test-{tag}-{}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            let data_dir = dir.join("data");
            std::fs::create_dir_all(&data_dir).unwrap();
            let now = Instant::now();
            let host = PluginHost::open_in(&data_dir, CredentialVault::in_memory(), &[], true)
                .expect("open test PluginHost");
            let (plugins, _wake_rx) =
                iris_app::PluginController::open_window(host, &[], "graphite", now);
            let mut catalog = iris_app::CatalogController::with_stores(
                LocationStore::load_from(&data_dir.join("locations.json")),
                Store::default(),
                SidebarMode::Playlist,
                SortBy::Name,
                SortOrder::Asc,
            );
            let entries: Vec<Entry> = source_titles
                .iter()
                .enumerate()
                .map(|(i, title)| Entry {
                    path: dir.join(format!("{i:04}-{title}.mp4")),
                    name: (*title).to_owned(),
                    kind: Kind::Video,
                    size: 0,
                    modified_secs: 0,
                })
                .collect();
            let current = anchor_idx
                .and_then(|ix| entries.get(ix))
                .map(|e| MediaUri::Local(e.path.clone()));
            if !entries.is_empty() {
                catalog.set_local_directory(
                    LocalDirectory {
                        folder: Some(dir.clone()),
                        entries,
                        subfolders: Vec::new(),
                    },
                    &plugins,
                    current.as_ref(),
                    current.as_ref().and_then(MediaUri::as_local_path),
                );
            }
            for name in queue_names {
                assert!(catalog.push_queue_item(QueueItem::new(
                    MediaUri::HttpUrl(format!("https://x/{name}")),
                    *name,
                    Kind::Video,
                )));
            }
            (
                Self {
                    dir,
                    catalog,
                    plugins,
                },
                current,
            )
        }

        fn view(&self, current: Option<&MediaUri>) -> PlaylistView<'_> {
            PlaylistView::new(&self.catalog, &self.plugins, current)
        }
    }

    fn virtual_rows(
        view: &PlaylistView<'_>,
        has_now: bool,
        played_expanded: bool,
    ) -> Vec<PlaylistVirtualRow> {
        (0..view.virtual_row_count(has_now, played_expanded))
            .map(|ix| {
                view.virtual_row_at(ix, has_now, played_expanded)
                    .expect("row within virtual_row_count")
            })
            .collect()
    }

    fn kinds(rows: &[PlaylistVirtualRow]) -> Vec<&'static str> {
        rows.iter()
            .map(|r| match r {
                PlaylistVirtualRow::Section(PlaylistSection::NowPlaying, _) => "sec-now",
                PlaylistVirtualRow::Section(PlaylistSection::Queue, _) => "sec-queue",
                PlaylistVirtualRow::Section(PlaylistSection::Upcoming, _) => "sec-next",
                PlaylistVirtualRow::Section(PlaylistSection::Played, _) => "sec-played",
                PlaylistVirtualRow::NowPlaying => "now",
                PlaylistVirtualRow::Queue { .. } => "q",
                PlaylistVirtualRow::Source { .. } => "src",
                PlaylistVirtualRow::GridLabel { .. } => "grid-label",
                PlaylistVirtualRow::Grid { .. } => "grid",
                PlaylistVirtualRow::PlayedQueue { .. } => "played-q",
                PlaylistVirtualRow::EmptyQueue => "empty",
            })
            .collect()
    }

    #[test]
    fn queue_row_rejects_a_replacement_at_the_same_index() {
        let first = MediaUri::Local("a.mp4".into());
        let second = MediaUri::Local("b.mp4".into());
        let mut queue = PlayQueue::new();
        for uri in [&first, &second] {
            assert!(queue.push(QueueItem::new(
                uri.clone(),
                "same title",
                iris_core::library::Kind::Video,
            )));
        }
        assert!(queue_row_matches(&queue, 0, &first));
        assert!(queue.move_item(0, 1));
        assert!(!queue_row_matches(&queue, 0, &first));
        assert!(queue_row_matches(&queue, 0, &second));
        assert!(queue.remove(&second));
        assert!(!queue_row_matches(&queue, 0, &second));
        assert!(!queue_row_matches(&queue, 1, &first));
        assert!(queue_row_matches(&queue, 0, &first));
    }

    #[test]
    fn sections_follow_the_contract_order_and_played_stays_collapsed() {
        let (rig, cur) = TestPlaylistRig::new("sections", &["a", "b", "c"], Some(1), &["q1"]);
        let view = rig.view(cur.as_ref());
        let rows = virtual_rows(&view, true, false);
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
        let rows = virtual_rows(&view, true, true);
        assert_eq!(kinds(&rows).last(), Some(&"src"));
    }

    #[test]
    fn long_episode_lists_become_six_column_grids_segmented_by_thirty() {
        let titles: Vec<String> = (1..=40).map(|n| format!("第{n}集")).collect();
        let refs: Vec<&str> = titles.iter().map(String::as_str).collect();
        let (rig, cur) = TestPlaylistRig::new("grid", &refs, Some(3), &[]);
        let view = rig.view(cur.as_ref());
        assert!(view.number_grid());
        let rows = virtual_rows(&view, false, false);
        let grid: Vec<(usize, usize)> = rows
            .iter()
            .filter_map(|r| match r {
                PlaylistVirtualRow::Grid { start, end } => Some((*start, *end)),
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
                PlaylistVirtualRow::GridLabel { from, to } => Some((*from, *to)),
                _ => None,
            })
            .collect();
        assert_eq!(labels, [(1, 30), (31, 40)]);
        assert!(!kinds(&rows).contains(&"sec-played"));
    }

    #[test]
    fn keyboard_navigation_covers_queue_upcoming_source_rows_and_episode_grid() {
        // 1. Standard list mode: Queue rows + Upcoming source rows (after anchor).
        let (list_rig, list_cur) = TestPlaylistRig::new(
            "kb-list",
            &["ep1", "ep2", "ep3", "ep4"],
            Some(1),
            &["q1", "q2"],
        );
        let list_view = list_rig.view(list_cur.as_ref());
        assert_eq!(
            initial_playlist_focus(&list_view, None),
            Some(PlaylistFocusTarget::Queue(0))
        );
        let mut cur = initial_playlist_focus(&list_view, None);
        cur = step_playlist_focus(&list_view, cur, PlaylistNavKey::Down);
        assert_eq!(cur, Some(PlaylistFocusTarget::Queue(1)));
        cur = step_playlist_focus(&list_view, cur, PlaylistNavKey::Down);
        assert_eq!(cur, Some(PlaylistFocusTarget::Source(2)));
        cur = step_playlist_focus(&list_view, cur, PlaylistNavKey::Down);
        assert_eq!(cur, Some(PlaylistFocusTarget::Source(3)));
        cur = step_playlist_focus(&list_view, cur, PlaylistNavKey::Down);
        assert_eq!(cur, Some(PlaylistFocusTarget::Queue(0)));
        cur = step_playlist_focus(&list_view, cur, PlaylistNavKey::Up);
        assert_eq!(cur, Some(PlaylistFocusTarget::Source(3)));
        assert_eq!(
            step_playlist_focus(&list_view, cur, PlaylistNavKey::Home),
            Some(PlaylistFocusTarget::Queue(0))
        );
        assert_eq!(
            step_playlist_focus(&list_view, cur, PlaylistNavKey::End),
            Some(PlaylistFocusTarget::Source(3))
        );
        // Clamping snaps stale pre-anchor indices to the first upcoming row, and drops focus when empty.
        assert_eq!(
            clamp_playlist_focus(&list_view, Some(PlaylistFocusTarget::Source(0))),
            Some(PlaylistFocusTarget::Source(2))
        );
        let (empty_rig, _) = TestPlaylistRig::new("kb-empty", &[], None, &[]);
        assert_eq!(
            clamp_playlist_focus(&empty_rig.view(None), Some(PlaylistFocusTarget::Queue(0))),
            None
        );

        // 2. Number grid mode (40 episodes, 6 columns: 30 + 10; last row has 4 cells 36..40).
        let titles: Vec<String> = (1..=40).map(|n| format!("第{n}集")).collect();
        let refs: Vec<&str> = titles.iter().map(String::as_str).collect();
        let (mut grid_rig, grid_cur) = TestPlaylistRig::new("kb-grid", &refs, Some(3), &["q1"]);
        let grid_view = grid_rig.view(grid_cur.as_ref());
        assert!(grid_view.number_grid());
        assert_eq!(
            step_playlist_focus(
                &grid_view,
                Some(PlaylistFocusTarget::Queue(0)),
                PlaylistNavKey::Down
            ),
            Some(PlaylistFocusTarget::Source(0))
        );
        assert_eq!(
            step_playlist_focus(
                &grid_view,
                Some(PlaylistFocusTarget::Source(0)),
                PlaylistNavKey::Right
            ),
            Some(PlaylistFocusTarget::Source(1))
        );
        assert_eq!(
            step_playlist_focus(
                &grid_view,
                Some(PlaylistFocusTarget::Source(5)),
                PlaylistNavKey::Right
            ),
            Some(PlaylistFocusTarget::Source(6))
        );
        // With queue present, Left from cell 0 and Right from last cell wrap through Queue(0).
        assert_eq!(
            step_playlist_focus(
                &grid_view,
                Some(PlaylistFocusTarget::Source(0)),
                PlaylistNavKey::Left
            ),
            Some(PlaylistFocusTarget::Queue(0))
        );
        assert_eq!(
            step_playlist_focus(
                &grid_view,
                Some(PlaylistFocusTarget::Source(39)),
                PlaylistNavKey::Right
            ),
            Some(PlaylistFocusTarget::Queue(0))
        );
        assert_eq!(
            step_playlist_focus(
                &grid_view,
                Some(PlaylistFocusTarget::Source(0)),
                PlaylistNavKey::Down
            ),
            Some(PlaylistFocusTarget::Source(6))
        );
        // Column 4 in penultimate row (34) clamps to last available cell (39) in partial final row.
        assert_eq!(
            step_playlist_focus(
                &grid_view,
                Some(PlaylistFocusTarget::Source(34)),
                PlaylistNavKey::Down
            ),
            Some(PlaylistFocusTarget::Source(39))
        );
        // Down from final row wraps back to Queue(0).
        assert_eq!(
            step_playlist_focus(
                &grid_view,
                Some(PlaylistFocusTarget::Source(39)),
                PlaylistNavKey::Down
            ),
            Some(PlaylistFocusTarget::Queue(0))
        );
        // Up from top grid row moves back into Queue(0).
        assert_eq!(
            step_playlist_focus(
                &grid_view,
                Some(PlaylistFocusTarget::Source(2)),
                PlaylistNavKey::Up
            ),
            Some(PlaylistFocusTarget::Queue(0))
        );
        assert_eq!(
            step_playlist_focus(
                &grid_view,
                Some(PlaylistFocusTarget::Source(7)),
                PlaylistNavKey::Up
            ),
            Some(PlaylistFocusTarget::Source(1))
        );
        // Without queue, Left/Right wrap directly across grid endpoints.
        grid_rig.catalog.clear_queue();
        let grid_only = grid_rig.view(grid_cur.as_ref());
        assert_eq!(
            step_playlist_focus(
                &grid_only,
                Some(PlaylistFocusTarget::Source(0)),
                PlaylistNavKey::Left
            ),
            Some(PlaylistFocusTarget::Source(39))
        );
        assert_eq!(
            step_playlist_focus(
                &grid_only,
                Some(PlaylistFocusTarget::Source(39)),
                PlaylistNavKey::Right
            ),
            Some(PlaylistFocusTarget::Source(0))
        );
    }

    #[test]
    fn compact_header_uses_28px_playlist_rows() {
        assert_eq!(playlist_row_height(true), 28.);
        assert_eq!(playlist_row_height(false), 32.);
    }

    #[test]
    fn playlist_target_row_ids_follow_media_identity() {
        let first = PlaylistTarget::Catalog(iris_core::catalog::CatalogItem {
            uri: MediaUri::Local("/tmp/first.mp4".into()),
            name: "first".into(),
            kind: iris_core::catalog::CatalogItemKind::Media(iris_core::library::Kind::Video),
            size: 0,
            modified_secs: 0,
            duration: None,
            subtitle: None,
            is_live: false,
            variants: Vec::new(),
        });
        let second = PlaylistTarget::Catalog(iris_core::catalog::CatalogItem {
            uri: MediaUri::Local("/tmp/second.mp4".into()),
            name: "second".into(),
            kind: iris_core::catalog::CatalogItemKind::Media(iris_core::library::Kind::Video),
            size: 0,
            modified_secs: 0,
            duration: None,
            subtitle: None,
            is_live: false,
            variants: Vec::new(),
        });
        assert_eq!(
            playlist_target_row_id(&first),
            playlist_target_row_id(&first)
        );
        assert_ne!(
            playlist_target_row_id(&first),
            playlist_target_row_id(&second)
        );
    }
}
