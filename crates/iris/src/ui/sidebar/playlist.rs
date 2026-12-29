//! 播放列表 page: source header and position, the current plugin's action buttons, then
//! 正在播放, 手动队列, 自动续播 · 来源列表 (a number grid for long episode lists) and a
//! collapsed 已播放, all as fixed-height rows of one virtualized list.

use crate::ui::kit::IconSize;
use std::collections::BTreeSet;
use std::ops::Range;
use std::rc::Rc;

use gpui::{
    AccessibleAction, AnyElement, App, Context, Div, Entity, InteractiveElement, IntoElement,
    MouseButton, MouseDownEvent, ParentElement, Role, SharedString, StatefulInteractiveElement,
    Styled, StyledImage, div, prelude::FluentBuilder, px, relative, uniform_list,
};
use iris_app::UiLocale;
use iris_app::sidebar_pages::{
    NUMBER_GRID_COLUMNS, PlaylistEdit, PlaylistExpansion, PlaylistRowKey, PlaylistSection,
    PlaylistTarget, PlaylistView, PlaylistVirtualRow, plugin_action_buttons,
};
use iris_core::catalog::{QueueItem, SidebarMode};
use iris_core::library::Kind;
use iris_core::media_uri::MediaUri;
use iris_core::settings::OnEof;
use iris_core::store::QueueStoreError;

use super::super::WindowShell;
use super::super::context_menu::ContextTarget;
use super::super::kit::list_row::{
    interactive_scrollbar, kind_glyph, row_action_icon, with_hover_actions,
};
use super::super::kit::{
    Button, ellipsis_text, hstack, icon, progressive_gray_title, stable_element_id, text_label,
    tip, vstack,
};
use super::super::state::ScrollbarTarget;
use super::super::views::model_listener;
use crate::assets::Icon;
use crate::theme::{SPACE_LG, SPACE_SM, SPACE_XS, ThemeTokens};

const ROW_PAD_X: f32 = 10.;
const SECTION_PT_COMPACT: f32 = 3.;
const SECTION_PT_REGULAR: f32 = 6.;
const GRID_PROGRESS_H: f32 = 2.;
const SOURCE_PROGRESS_H: f32 = 1.5;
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

impl PlaylistFocusTarget {
    /// Opening the sidebar does not pin an episode. Resolve its default focus
    /// from the live playback anchor until the user navigates to a specific row.
    pub(in crate::ui) fn initial_key(self, view: &PlaylistView<'_>) -> Option<PlaylistRowKey> {
        match self {
            Self::Source(_) if view.number_grid() => None,
            _ => self.key(view),
        }
    }

    pub(in crate::ui) fn key(self, view: &PlaylistView<'_>) -> Option<PlaylistRowKey> {
        view.row_key(match self {
            Self::Queue(queue_index) => PlaylistVirtualRow::Queue { queue_index },
            Self::Source(source_index) => PlaylistVirtualRow::Source { source_index },
        })
    }
}

/// A window owns one selection. Its focus key fences all indices against
/// reorders, replacement and remove/reinsert, even when a URI is reused.
#[derive(Default)]
pub(in crate::ui) struct PlaylistSelection {
    focus: Option<PlaylistRowKey>,
    anchor: Option<usize>,
    queue: BTreeSet<usize>,
}

impl PlaylistSelection {
    pub(in crate::ui) fn focus(&self) -> Option<&PlaylistRowKey> {
        self.focus.as_ref()
    }

    fn queue_focus(&self) -> Option<usize> {
        match self.focus()?.row() {
            PlaylistVirtualRow::Queue { queue_index } => Some(queue_index),
            _ => None,
        }
    }

    fn preview<'a>(&self, view: &PlaylistView<'a>, active: bool) -> Option<(usize, &'a QueueItem)> {
        let index = self.queue_focus()?;
        if !active || !view.matches_row(self.focus()?) {
            return None;
        }
        Some((index, view.queue_item_by_index(index)?))
    }

    pub(in crate::ui) fn reset(&mut self, key: Option<PlaylistRowKey>) {
        self.focus = key;
        self.anchor = self.queue_focus();
        self.queue.clear();
        self.queue.extend(self.anchor);
    }

    fn validated_target(&self, view: &PlaylistView<'_>) -> Option<PlaylistFocusTarget> {
        let key = self.focus.as_ref().filter(|old| view.matches_row(old))?;
        match key.row() {
            PlaylistVirtualRow::Queue { queue_index } => {
                Some(PlaylistFocusTarget::Queue(queue_index))
            }
            PlaylistVirtualRow::Source { source_index } => {
                Some(PlaylistFocusTarget::Source(source_index))
            }
            _ => None,
        }
    }

    fn remap_after_single_queue_remove(
        &mut self,
        prior_focus: Option<PlaylistFocusTarget>,
        new_view: &PlaylistView<'_>,
        removed_index: usize,
        removed_slot: usize,
    ) -> Option<PlaylistFocusTarget> {
        let Some(prior_focus) = prior_focus else {
            self.reset(None);
            return None;
        };
        let remap_ix = |ix: usize| -> Option<usize> {
            match ix.cmp(&removed_index) {
                std::cmp::Ordering::Less => Some(ix),
                std::cmp::Ordering::Equal => None,
                std::cmp::Ordering::Greater => Some(ix - 1),
            }
        };
        match prior_focus {
            PlaylistFocusTarget::Source(source_index) => {
                let next = PlaylistFocusTarget::Source(source_index);
                self.reset(next.key(new_view));
                self.focus.is_some().then_some(next)
            }
            PlaylistFocusTarget::Queue(focused_ix) => {
                self.queue = self
                    .queue
                    .iter()
                    .copied()
                    .filter_map(remap_ix)
                    .filter(|&ix| new_view.queue_item_by_index(ix).is_some())
                    .collect();
                if let Some(next_ix) = remap_ix(focused_ix) {
                    let next = PlaylistFocusTarget::Queue(next_ix);
                    let Some(next_key) = next.key(new_view) else {
                        self.reset(None);
                        return None;
                    };
                    self.focus = Some(next_key);
                    self.queue.insert(next_ix);
                    self.anchor = self
                        .anchor
                        .and_then(remap_ix)
                        .filter(|ix| self.queue.contains(ix))
                        .or(Some(next_ix));
                    Some(next)
                } else if !self.queue.is_empty() {
                    let next_ix = (removed_slot..new_view.queue_len())
                        .chain((0..removed_slot.min(new_view.queue_len())).rev())
                        .filter_map(|slot| new_view.queue_index(slot))
                        .find(|ix| self.queue.contains(ix))
                        .or_else(|| self.queue.iter().next_back().copied())?;
                    let next = PlaylistFocusTarget::Queue(next_ix);
                    let Some(next_key) = next.key(new_view) else {
                        self.reset(None);
                        return None;
                    };
                    self.focus = Some(next_key);
                    self.anchor = self
                        .anchor
                        .and_then(remap_ix)
                        .filter(|ix| self.queue.contains(ix))
                        .or(Some(next_ix));
                    Some(next)
                } else {
                    let next = next_focus_after_queue_remove(new_view, removed_slot);
                    self.reset(next.and_then(|t| t.key(new_view)));
                    next
                }
            }
        }
    }

    fn click(&mut self, view: &PlaylistView<'_>, key: PlaylistRowKey, toggle: bool, range: bool) {
        let PlaylistVirtualRow::Queue { queue_index } = key.row() else {
            self.reset(Some(key));
            return;
        };
        if !self.focus().is_some_and(|old| view.matches_row(old)) {
            self.reset(Some(key));
            return;
        }
        if range
            && let Some(start) = self.anchor.and_then(|ix| view.queue_slot(ix))
            && let Some(end) = view.queue_slot(queue_index)
        {
            if !toggle {
                self.queue.clear();
            }
            // In shuffle mode visual slots need not be consecutive backing indices.
            self.queue.extend(
                (start.min(end)..=start.max(end)).filter_map(|slot| view.queue_index(slot)),
            );
            self.focus = Some(key);
        } else if toggle {
            if self.queue.remove(&queue_index) {
                if self.focus() == Some(&key) {
                    self.focus = self
                        .queue
                        .last()
                        .and_then(|&ix| PlaylistFocusTarget::Queue(ix).key(view));
                }
                self.anchor = self.queue_focus();
            } else {
                self.queue.insert(queue_index);
                self.focus = Some(key);
                self.anchor = Some(queue_index);
            }
        } else {
            self.reset(Some(key));
        }
    }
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

const PREVIEW_FRAME_H_REGULAR: f32 = 112.;
const PREVIEW_FRAME_H_COMPACT: f32 = 72.;

fn delete_key_label() -> &'static str {
    if crate::platform::IS_MACOS {
        "⌫"
    } else {
        "Del"
    }
}

/// Clamps / validates `current` against `view`, dropping stale or collapsed targets.
pub(in crate::ui) fn clamp_playlist_focus(
    view: &PlaylistView<'_>,
    current: Option<PlaylistFocusTarget>,
    upcoming_expanded: bool,
) -> Option<PlaylistFocusTarget> {
    match current? {
        PlaylistFocusTarget::Queue(qix) => view
            .queue_item_by_index(qix)
            .map(|_| PlaylistFocusTarget::Queue(qix)),
        PlaylistFocusTarget::Source(six) => {
            let range = view.navigable_source_range(upcoming_expanded);
            (!range.is_empty())
                .then(|| PlaylistFocusTarget::Source(six.clamp(range.start, range.end - 1)))
        }
    }
}

/// Chooses the initial keyboard focus target when activating sidebar navigation on the
/// 播放列表 page: keeps a valid prior focus, otherwise focuses the active queue item,
/// first queued manual item, active source anchor (when expanded), or first source row.
pub(in crate::ui) fn initial_playlist_focus(
    view: &PlaylistView<'_>,
    prior: Option<PlaylistFocusTarget>,
    upcoming_expanded: bool,
) -> Option<PlaylistFocusTarget> {
    if let Some(valid) = clamp_playlist_focus(view, prior, upcoming_expanded) {
        return Some(valid);
    }
    if let Some(ix) = view.current_queue_index() {
        return Some(PlaylistFocusTarget::Queue(ix));
    }
    if let Some(qix) = view.first_queue_index() {
        return Some(PlaylistFocusTarget::Queue(qix));
    }
    let range = view.navigable_source_range(upcoming_expanded);
    if let Some(anchor) = view.anchor()
        && range.contains(&anchor)
    {
        return Some(PlaylistFocusTarget::Source(anchor));
    }
    (!range.is_empty()).then_some(PlaylistFocusTarget::Source(range.start))
}

/// Chooses the next manual-queue selection after removing visible slot `removed_slot`:
/// advances to the item that shifted into `removed_slot`, or falls back to the previous
/// item when the last item was removed, or `None` once the manual queue is empty.
pub(in crate::ui) fn next_focus_after_queue_remove(
    view: &PlaylistView<'_>,
    removed_slot: usize,
) -> Option<PlaylistFocusTarget> {
    let len = view.queue_len();
    if len == 0 {
        return None;
    }
    let next_slot = removed_slot.min(len - 1);
    view.queue_index(next_slot).map(PlaylistFocusTarget::Queue)
}

fn step_grid_focus(
    view: &PlaylistView<'_>,
    six: usize,
    total: usize,
    key: PlaylistNavKey,
    first_target: impl FnOnce() -> Option<PlaylistFocusTarget>,
) -> Option<PlaylistFocusTarget> {
    let row = view.episode_row(six)?;
    let col = six - row.start;
    let same_column = |slot| {
        let adjacent = view.episode_row(slot)?;
        Some(PlaylistFocusTarget::Source(
            (adjacent.start + col).min(adjacent.end - 1),
        ))
    };
    match key {
        PlaylistNavKey::Right if six + 1 < total => Some(PlaylistFocusTarget::Source(six + 1)),
        PlaylistNavKey::Right => first_target(),
        PlaylistNavKey::Left if six > 0 => Some(PlaylistFocusTarget::Source(six - 1)),
        PlaylistNavKey::Left => view
            .last_queue_index()
            .map(PlaylistFocusTarget::Queue)
            .or(Some(PlaylistFocusTarget::Source(total - 1))),
        PlaylistNavKey::Down if row.end < total => same_column(row.end),
        PlaylistNavKey::Down => view
            .first_queue_index()
            .map(PlaylistFocusTarget::Queue)
            .or_else(|| same_column(0)),
        PlaylistNavKey::Up if row.start > 0 => same_column(row.start - 1),
        PlaylistNavKey::Up => view
            .last_queue_index()
            .map(PlaylistFocusTarget::Queue)
            .or_else(|| same_column(total - 1)),
        PlaylistNavKey::Home | PlaylistNavKey::End => unreachable!(),
    }
}

/// Steps keyboard focus across Queue rows, Upcoming source rows, and 6-column Episode Number Grid cells.
pub(in crate::ui) fn step_playlist_focus(
    view: &PlaylistView<'_>,
    current: Option<PlaylistFocusTarget>,
    key: PlaylistNavKey,
    upcoming_expanded: bool,
) -> Option<PlaylistFocusTarget> {
    let src = view.navigable_source_range(upcoming_expanded);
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

    let Some(cur) = clamp_playlist_focus(view, current, upcoming_expanded) else {
        return match key {
            PlaylistNavKey::Up | PlaylistNavKey::Left => last_target(),
            PlaylistNavKey::Down | PlaylistNavKey::Right => first_target(),
            PlaylistNavKey::Home | PlaylistNavKey::End => unreachable!(),
        };
    };

    match cur {
        PlaylistFocusTarget::Queue(qix) => match key {
            PlaylistNavKey::Down => {
                if let Some(next) = view.queue_index(view.queue_slot(qix)? + 1) {
                    Some(PlaylistFocusTarget::Queue(next))
                } else if !src.is_empty() {
                    Some(PlaylistFocusTarget::Source(src.start))
                } else {
                    view.first_queue_index().map(PlaylistFocusTarget::Queue)
                }
            }
            PlaylistNavKey::Up => {
                if let Some(prev_q) = view
                    .queue_slot(qix)?
                    .checked_sub(1)
                    .and_then(|slot| view.queue_index(slot))
                {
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
    fn visible_playlist(&self) -> PlaylistView<'_> {
        let mut view = self.app.playlist_view();
        if self.catalog_ui.sidebar_kb_active
            && let Some(PlaylistFocusTarget::Source(slot)) = self.focused_playlist_target(&view)
        {
            view.show_episode_slot(slot);
        }
        view
    }

    pub(in crate::ui) fn playlist_expansion(&self, view: &PlaylistView<'_>) -> PlaylistExpansion {
        PlaylistExpansion {
            upcoming: self
                .catalog_ui
                .upcoming_expanded
                .unwrap_or_else(|| view.default_upcoming_expanded()),
            played: self.catalog_ui.played_expanded,
        }
    }

    /// Scrolls the playlist page so `target` (Queue row, Upcoming source row, or Grid cell) is visible.
    pub(in crate::ui) fn scroll_playlist_to_target(
        &self,
        target: PlaylistFocusTarget,
        strategy: gpui::ScrollStrategy,
    ) {
        let view = self.visible_playlist();
        let expansion = self.playlist_expansion(&view);
        let has_now = self.playback_view().playlist_now_title().is_some();
        let row_pos = match target {
            PlaylistFocusTarget::Queue(qix) => view.flat_row_index_for_queue(qix, has_now),
            PlaylistFocusTarget::Source(six) => {
                view.flat_row_index_for_source(six, has_now, expansion)
            }
        };
        if let Some(row) = row_pos {
            self.catalog_ui.queue_scroll.scroll_to_item(row, strategy);
        }
    }

    pub(in crate::ui) fn focused_playlist_target(
        &self,
        view: &PlaylistView<'_>,
    ) -> Option<PlaylistFocusTarget> {
        let expansion = self.playlist_expansion(view);
        if self.catalog_ui.playlist_selection.focus().is_none()
            && self.catalog_ui.sidebar_kb_active
            && view.number_grid()
        {
            return initial_playlist_focus(view, None, expansion.upcoming)
                .filter(|target| matches!(target, PlaylistFocusTarget::Source(_)));
        }
        let key = self
            .catalog_ui
            .playlist_selection
            .focus()
            .filter(|key| view.matches_row(key))?;
        match key.row() {
            PlaylistVirtualRow::Source { source_index }
                if view
                    .navigable_source_range(expansion.upcoming)
                    .contains(&source_index) =>
            {
                Some(PlaylistFocusTarget::Source(source_index))
            }
            PlaylistVirtualRow::Queue { queue_index } => {
                Some(PlaylistFocusTarget::Queue(queue_index))
            }
            _ => None,
        }
    }

    pub(in crate::ui) fn playlist_preview<'a>(
        &self,
        view: &PlaylistView<'a>,
    ) -> Option<(usize, &'a QueueItem)> {
        self.catalog_ui.playlist_selection.preview(
            view,
            self.catalog().sidebar_mode() == SidebarMode::Playlist && self.sidebar_kb_nav_active(),
        )
    }

    pub(in crate::ui) fn request_playlist_preview_for_focus(&mut self, cx: &mut Context<Self>) {
        let local = self
            .playlist_preview(&self.app.playlist_view())
            .and_then(|(_, item)| {
                let path = item.uri.as_local_path()?;
                (!iris_core::library::is_slow_network_path(path))
                    .then(|| (item.kind, path.to_owned()))
            });
        self.request_playlist_first_frame(local, cx);
    }

    pub(in crate::ui) fn select_playlist_row(
        &mut self,
        key: PlaylistRowKey,
        cx: &mut Context<Self>,
    ) -> bool {
        self.select_playlist_with_modifiers(key, gpui::Modifiers::default(), cx)
    }

    fn select_playlist_with_modifiers(
        &mut self,
        key: PlaylistRowKey,
        modifiers: gpui::Modifiers,
        cx: &mut Context<Self>,
    ) -> bool {
        let view = self.app.playlist_view();
        if !view.matches_row(&key) {
            return false;
        }
        self.catalog_ui.playlist_selection.click(
            &view,
            key,
            modifiers.control || modifiers.platform,
            modifiers.shift,
        );
        self.app
            .catalog_mut()
            .set_sidebar_mode(SidebarMode::Playlist);
        self.catalog_ui.playlist_segment_menu = None;
        self.catalog_ui.playlist_jump = None;
        self.catalog_ui.sidebar_kb_active = true;
        self.request_playlist_preview_for_focus(cx);
        self.notify_ui(cx);
        true
    }

    /// Delete acts on the selection. Row buttons act only on their own item.
    /// Neither removes a file from disk or interrupts playback.
    pub(in crate::ui) fn remove_playlist_queue_row(
        &mut self,
        key: &PlaylistRowKey,
        advance_focus: bool,
        window: Option<&mut gpui::Window>,
        cx: &mut Context<Self>,
    ) -> bool {
        let (slot_before, queue_index, prior_focus, multi_delete) = {
            let view = self.app.playlist_view();
            let PlaylistVirtualRow::Queue { queue_index } = key.row() else {
                return false;
            };
            if !view.matches_row(key) {
                return false;
            }
            let Some(slot) = view.queue_slot(queue_index) else {
                return false;
            };
            let was_focused = self.catalog_ui.playlist_selection.focus() == Some(key);
            if advance_focus && !was_focused {
                return false;
            }
            let prior_focus = self.catalog_ui.playlist_selection.validated_target(&view);
            if advance_focus && self.catalog_ui.playlist_selection.queue.len() > 1 {
                let selected = &self.catalog_ui.playlist_selection.queue;
                let first = (0..view.queue_len())
                    .find(|&s| view.queue_index(s).is_some_and(|ix| selected.contains(&ix)));
                let Some(first) = first else { return false };
                if !self.app.remove_queue_indices(selected) {
                    return false;
                }
                (first, queue_index, prior_focus, true)
            } else {
                if !self.activate_playlist_row(key, PlaylistEdit::Remove, cx) {
                    return false;
                }
                (slot, queue_index, prior_focus, false)
            }
        };
        let next_target = {
            let view = self.app.playlist_view();
            if multi_delete {
                let next = next_focus_after_queue_remove(&view, slot_before);
                self.catalog_ui
                    .playlist_selection
                    .reset(next.and_then(|target| target.key(&view)));
                next
            } else {
                self.catalog_ui
                    .playlist_selection
                    .remap_after_single_queue_remove(prior_focus, &view, queue_index, slot_before)
            }
        };
        if let Some(target) = next_target {
            self.scroll_playlist_to_target(target, gpui::ScrollStrategy::Nearest);
            self.request_playlist_preview_for_focus(cx);
        }
        self.broadcast_queue_changed_now(window, cx);
        self.notify_ui(cx);
        true
    }

    /// One authoritative execution path for user gestures and host queue commands.
    pub(in crate::ui) fn activate_playlist_row(
        &mut self,
        key: &PlaylistRowKey,
        edit: PlaylistEdit,
        cx: &mut Context<Self>,
    ) -> bool {
        let view = self.app.playlist_view();
        if !view.matches_row(key) {
            return false;
        }
        match key.row() {
            PlaylistVirtualRow::Queue { queue_index } => match edit {
                PlaylistEdit::MoveBy(delta) => {
                    let Some(slot) = view.queue_slot(queue_index) else {
                        return false;
                    };
                    return slot
                        .checked_add_signed(delta)
                        .is_some_and(|to| self.app.move_queue_slot(slot, to));
                }
                PlaylistEdit::Remove => return self.app.remove_queue_at(queue_index).is_some(),
                PlaylistEdit::PlayNext => {
                    let item = view.queue_item_by_index(queue_index).unwrap().clone();
                    self.app.insert_queue_next(item);
                    return true;
                }
                PlaylistEdit::Play => {
                    let item = view.queue_item_by_index(queue_index).unwrap().clone();
                    self.app.select_manual_queue();
                    self.open_media_uri(&item.uri, Some(item.title), cx);
                }
            },
            PlaylistVirtualRow::Source { .. } if edit == PlaylistEdit::Play => {
                match view.source_target(key) {
                    Some(PlaylistTarget::PluginEntry) => {
                        self.cancel_media_loads();
                        self.end_photo_peek(None, cx);
                        let out = self
                            .app
                            .play_playlist_occurrence(key.occurrence(), std::time::Instant::now());
                        self.apply_plugin_outcome(out, None, cx);
                    }
                    Some(PlaylistTarget::Catalog(item)) => self.open_catalog_item(item.clone(), cx),
                    None => return false,
                }
            }
            PlaylistVirtualRow::PlayedQueue { .. } if edit == PlaylistEdit::Play => {
                if matches!(key.uri(), MediaUri::Plugin { .. }) {
                    self.cancel_media_loads();
                    self.end_photo_peek(None, cx);
                }
                let Some(action) = self.app.replay_queue_item(key, std::time::Instant::now())
                else {
                    return false;
                };
                self.apply_step_action(action, false, cx);
            }
            _ => return false,
        }
        self.catalog_ui.playlist_segment_menu = None;
        self.catalog_ui.playlist_jump = None;
        self.catalog_ui.sidebar_kb_active = false;
        self.catalog_ui.playlist_selection.reset(None);
        self.dismiss_floating_sidebar_if_open(cx);
        true
    }

    pub(in crate::ui) fn clamp_playlist_focus(&mut self) {
        if self
            .focused_playlist_target(&self.app.playlist_view())
            .is_none()
        {
            self.catalog_ui.playlist_selection.reset(None);
        }
    }
}

fn playlist_heading<'a>(
    view: &PlaylistView<'a>,
    loc: UiLocale,
) -> (&'a str, Option<(usize, usize)>) {
    if view.is_playing_queue_item() {
        let position = view
            .current_queue_index()
            .and_then(|index| view.queue_slot(index))
            .map(|slot| (slot + 1, view.queue_len()));
        (loc.pick("手动队列", "Play Queue"), position)
    } else {
        let title = view
            .source_title()
            .unwrap_or_else(|| loc.pick("播放列表", "Playlist"));
        (title, view.position())
    }
}

pub(super) fn render_playlist_page(
    model: &Entity<WindowShell>,
    scrollbar_right_inset: f32,
    compact_header: bool,
    cx: &App,
) -> impl IntoElement + use<> {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let t = ThemeTokens::of(cx);
    let row_h = playlist_row_height(compact_header);
    let view = m.visible_playlist();
    let now_title = m
        .playback_view()
        .playlist_now_title()
        .map(SharedString::from);
    let has_now_playing = now_title.is_some();
    let expansion = m.playlist_expansion(&view);
    let row_count = view.virtual_row_count(has_now_playing, expansion);
    let preview_card = render_selected_queue_preview(model, m, &view, compact_header, t);

    let (header_title, position) = playlist_heading(&view, loc);
    let mode = mode_phrase(loc, m.app.effective_playback_mode());
    let subtitle = match position {
        Some((n, total)) => match loc {
            UiLocale::ZhHans => format!("第 {n} / {total} · {mode}"),
            UiLocale::En => format!("{n} of {total} · {mode}"),
        },
        None => mode.to_owned(),
    };
    let commands = m.plugins().window().commands();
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
    let header = vstack(header_gap)
        .w_full()
        .flex_none()
        .px(px(header_px))
        .pb(px(header_pb))
        .child(
            ellipsis_text(header_title.to_owned())
                .text_size(if compact_header { t.text_sm } else { t.text_md })
                .text_color(t.text),
        )
        .child(text_label(subtitle, t.text_xs, t.text_dim))
        .when(view.episode_segments().len() > 1, |d| {
            use crate::ui::kit::text_field::{TextFieldSpec, render_text_field};
            let enter = Rc::new(
                move |this: &mut WindowShell,
                      _: &mut gpui::Window,
                      cx: &mut Context<WindowShell>| {
                    let Ok(n) = this
                        .form_value(crate::ui::state::PLAYLIST_EPISODE)
                        .trim()
                        .parse::<u32>()
                    else {
                        return;
                    };
                    let view = this.app.playlist_view();
                    let Some(slot) = view.episode_numbers().and_then(|nums| nums.first_slot(n))
                    else {
                        this.show_toast(
                            match loc {
                                UiLocale::ZhHans => format!("没有第 {n} 集"),
                                UiLocale::En => format!("No episode {n}"),
                            },
                            cx,
                        );
                        return;
                    };
                    let target = PlaylistFocusTarget::Source(slot);
                    let Some(key) = target.key(&view) else { return };
                    if this.catalog_ui.playlist_jump.as_ref() == Some(&key)
                        && this.catalog_ui.sidebar_kb_active
                        && this.focused_playlist_target(&view) == Some(target)
                    {
                        this.activate_playlist_row(&key, PlaylistEdit::Play, cx);
                    } else {
                        this.catalog_ui.upcoming_expanded = Some(true);
                        this.select_playlist_row(key.clone(), cx);
                        this.catalog_ui.playlist_jump = Some(key);
                        this.scroll_playlist_to_target(target, gpui::ScrollStrategy::Center);
                    }
                },
            );
            d.child(render_text_field(
                model,
                TextFieldSpec::form(
                    crate::ui::state::PLAYLIST_EPISODE.into(),
                    None,
                    loc.pick("跳到第 N 集", "Go to episode"),
                    false,
                    Some(enter),
                ),
                None,
                cx,
            ))
        })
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

    let list = playlist_rows(model, row_count, now_title, row_h, None)
        .track_scroll(queue_scroll)
        .size_full();

    super::queue::drop_zone(div().id("playlist-drop"), model, t)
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
                .child(scrollbar),
        )
        .children(preview_card)
        // Keep the rows and the clear button fixed when an edit fails.
        .when_some(queue_warning, |d, warning| {
            d.child(
                hstack(WARNING_GAP)
                    .flex_none()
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

type PlaylistGuard = Rc<dyn Fn(&WindowShell) -> bool>;

/// The host draws these rows without exposing their titles or identities to the plugin.
/// Workbench scrolling is independent of the sidebar. The caller fences the page mount.
pub(in crate::ui) fn render_workbench_playlist(
    model: &Entity<WindowShell>,
    guard: PlaylistGuard,
    cx: &App,
) -> impl IntoElement + use<> {
    let m = model.read(cx);
    let now_title = m
        .playback_view()
        .playlist_now_title()
        .map(SharedString::from);
    let view = m.visible_playlist();
    let count = view.virtual_row_count(now_title.is_some(), m.playlist_expansion(&view));
    playlist_rows(model, count, now_title, PLAYLIST_ROW_H, Some(guard)).size_full()
}

fn playlist_rows(
    model: &Entity<WindowShell>,
    row_count: usize,
    now_title: Option<SharedString>,
    row_h: f32,
    guard: Option<PlaylistGuard>,
) -> gpui::UniformList {
    let list_model = model.downgrade();
    let has_now_playing = now_title.is_some();
    uniform_list(
        if guard.is_some() {
            "workbench-playlist-scroll"
        } else {
            "sidebar-playlist-scroll"
        },
        row_count,
        move |range: Range<usize>, _, cx| {
            let Some(model) = list_model.upgrade() else {
                return vec![];
            };
            let m = model.read(cx);
            let view = m.visible_playlist();
            let expansion = m.playlist_expansion(&view);
            let t = ThemeTokens::of(cx);
            let ctx = PlaylistRowCtx {
                model: &model,
                m,
                view: &view,
                now_title: now_title.as_ref(),
                guard: guard.as_ref(),
                expansion,
                row_h,
                t,
            };
            range
                .filter_map(|ix| {
                    let vrow = view.virtual_row_at(ix, has_now_playing, expansion)?;
                    Some(render_row(&ctx, ix, vrow))
                })
                .collect::<Vec<_>>()
        },
    )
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

fn playlist_section_id(section: PlaylistSection) -> gpui::ElementId {
    let name = match section {
        PlaylistSection::NowPlaying => "pl-sec-now",
        PlaylistSection::Queue => "pl-sec-queue",
        PlaylistSection::Upcoming => "pl-sec-upcoming",
        PlaylistSection::Played => "pl-sec-played",
    };
    name.into()
}

struct PlaylistRowCtx<'a> {
    model: &'a Entity<WindowShell>,
    m: &'a WindowShell,
    view: &'a PlaylistView<'a>,
    now_title: Option<&'a SharedString>,
    guard: Option<&'a PlaylistGuard>,
    expansion: PlaylistExpansion,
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
        PlaylistSection::NowPlaying => loc.pick("正在播放", "Now Playing").to_owned(),
        PlaylistSection::Queue => loc.pick("手动队列", "Play Queue").to_owned(),
        PlaylistSection::Upcoming => match ctx.view.source_title() {
            Some(title) => match loc {
                UiLocale::ZhHans => format!("来源自动续播 · {title}"),
                UiLocale::En => format!("Auto-continue · {title}"),
            },
            None => loc
                .pick("来源自动续播", "Auto-continue · Source")
                .to_owned(),
        },
        PlaylistSection::Played => loc.pick("已播放", "Played").to_owned(),
    };
    let toggle_expanded = match section {
        PlaylistSection::Upcoming => Some(ctx.expansion.upcoming),
        PlaylistSection::Played => Some(ctx.expansion.played),
        PlaylistSection::NowPlaying | PlaylistSection::Queue => None,
    };
    let mut d = base_row(playlist_section_id(section), ctx.row_h)
        .pt(px(if ctx.row_h <= COMPACT_PLAYLIST_ROW_H {
            SECTION_PT_COMPACT
        } else {
            SECTION_PT_REGULAR
        }))
        .when(section == PlaylistSection::Upcoming, |d| {
            d.border_t_1().border_color(t.line)
        })
        .text_size(t.text_xs)
        .text_color(t.text_faint)
        .when_some(toggle_expanded, |d, expanded| {
            d.child(if expanded { "▾" } else { "▸" })
        })
        .child(ellipsis_text(label).flex_1())
        .when(count > 0 && section != PlaylistSection::NowPlaying, |d| {
            d.child(count.to_string())
        });
    if section == PlaylistSection::Queue && ctx.guard.is_none() {
        d = d.child(queue_tools(ctx.model, ctx.m, ix, t));
    }
    if section == PlaylistSection::Upcoming {
        let guard = ctx.guard.cloned();
        d = d
            .cursor_pointer()
            .hover(|s| s.text_color(t.text))
            .tooltip(tip(
                loc.pick(
                    "不在手动队列中；手动队列播完后将按此来源继续播放。点击展开，可拖入或添加到手动队列",
                    "Not in Play Queue; plays after your queue finishes. Click to expand, drag, or add to queue.",
                ),
                None,
            ))
            .on_click(model_listener(ctx.model, move |this, _, _, cx| {
                if guard.as_ref().is_some_and(|check| !check(this)) {
                    return;
                }
                let currently_expanded = this.playlist_expansion(&this.app.playlist_view()).upcoming;
                this.catalog_ui.upcoming_expanded = Some(!currently_expanded);
                this.clamp_playlist_focus();
                this.notify_ui(cx);
            }));
    }
    if section == PlaylistSection::Played {
        let guard = ctx.guard.cloned();
        d = d
            .cursor_pointer()
            .hover(|s| s.text_color(t.text))
            .on_click(model_listener(ctx.model, move |this, _, _, cx| {
                if guard.as_ref().is_some_and(|check| !check(this)) {
                    return;
                }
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
    let selected = ctx.guard.is_none()
        && matches!(kb_focus, Some(PlaylistFocusTarget::Queue(_)))
        && ctx.m.catalog_ui.playlist_selection.queue.contains(&qix);
    let Some(key) = ctx
        .view
        .row_key(PlaylistVirtualRow::Queue { queue_index: qix })
    else {
        return div().into_any_element();
    };
    let key = Rc::new(key);
    let slot = ctx.view.queue_slot(qix).unwrap_or(qix);
    let guard = ctx.guard.cloned();
    let menu_key = key.clone();
    let title = SharedString::from(item.title.clone());
    let playing = ctx.view.current_queue_index() == Some(qix);
    let row = base_row(stable_element_id("pl-q", &key), ctx.row_h)
        .relative()
        .mx(px(SPACE_XS))
        .rounded(t.radius_sm)
        .when(playing, |d| {
            d.bg(t.selected)
                .child(icon(Icon::Play, IconSize::Sm, t.accent, t))
        })
        .when(selected, |d| d.bg(t.selected))
        .when(kb_focused || selected, |d| {
            d.child(
                div()
                    .absolute()
                    .inset_0()
                    .rounded(t.radius_sm)
                    .border_1()
                    .border_color(t.accent),
            )
        })
        .cursor_pointer()
        .hover(|s| s.bg(t.hover))
        .child(
            div()
                .flex_none()
                .min_w(px(SPACE_LG))
                .text_size(t.text_xs)
                .text_color(t.text_faint)
                .child((slot + 1).to_string()),
        )
        .when_some(ctx.m.plugin_queue_cover(&item.uri), |row, image| {
            row.child(
                gpui::img(image)
                    .size(px(ctx.row_h - 8.))
                    .flex_none()
                    .object_fit(gpui::ObjectFit::Cover),
            )
        });
    let row = if ctx.guard.is_none() {
        super::queue::queue_row(row, ctx.model, ctx.m, title.clone(), &key, t)
    } else {
        row
    };
    let mut actions = hstack(TOOLS_GAP);
    for (id, label, shortcut, glyph, action, enabled) in [
        (
            "pl-q-next",
            loc.pick("下一项播放", "Play Next"),
            None,
            Icon::PlayNext,
            PlaylistEdit::PlayNext,
            !playing && ctx.view.queue_len() > 1,
        ),
        (
            "pl-q-up",
            loc.pick("上移", "Move Up"),
            None,
            Icon::ArrowUp,
            PlaylistEdit::MoveBy(-1),
            slot > 0,
        ),
        (
            "pl-q-rm",
            loc.pick("移出队列", "Remove from Queue"),
            Some(SharedString::from(delete_key_label())),
            Icon::Close,
            PlaylistEdit::Remove,
            true,
        ),
    ] {
        if !enabled {
            continue;
        }
        let key = key.clone();
        let guard = guard.clone();
        actions = actions.child(
            row_action_icon(id, glyph, false, true, t)
                .tooltip(tip(label, shortcut))
                .on_click(model_listener(ctx.model, move |this, _, w, cx| {
                    cx.stop_propagation();
                    if !guard.as_ref().is_none_or(|check| check(this)) {
                        return;
                    }
                    if action == PlaylistEdit::Remove {
                        this.remove_playlist_queue_row(&key, false, Some(w), cx);
                    } else if this.activate_playlist_row(&key, action, cx) {
                        this.clamp_playlist_focus();
                        this.broadcast_queue_changed_now(Some(w), cx);
                        this.notify_ui(cx);
                    }
                })),
        );
    }
    let show_menu = ctx.guard.is_none();
    let summary = ctx.m.app.queue_visit_metadata(&item.uri).and_then(|entry| {
        let details = entry.details.as_ref();
        let label = match (
            details.and_then(|d| d.creator.as_ref()),
            details.and_then(|d| d.collection.as_ref()),
        ) {
            (Some(creator), Some(collection)) => format!("{creator} · {collection}"),
            (Some(text), None) | (None, Some(text)) => text.clone(),
            (None, None) => entry.subtitle.clone()?,
        };
        Some(
            ellipsis_text(label)
                .max_w(px(112.))
                .text_size(t.text_xs)
                .text_color(t.text_faint),
        )
    });
    with_hover_actions(
        row,
        SPACE_SM,
        || {
            ellipsis_text(title.clone())
                .flex_1()
                .text_size(t.text_sm)
                .text_color(if playing {
                    t.accent
                } else if kb_focused {
                    t.text
                } else {
                    t.text_muted
                })
        },
        summary,
        actions,
    )
    .on_mouse_down(
        MouseButton::Right,
        model_listener(ctx.model, move |this, ev: &MouseDownEvent, w, cx| {
            if !show_menu || !this.app.playlist_view().matches_row(&menu_key) {
                return;
            }
            this.app
                .catalog_mut()
                .set_sidebar_mode(SidebarMode::Playlist);
            this.catalog_ui
                .playlist_selection
                .reset(Some((*menu_key).clone()));
            this.open_context_menu_at(
                ev.position,
                ContextTarget::Playlist((*menu_key).clone()),
                w,
                cx,
            );
        }),
    )
    .on_click(model_listener(
        ctx.model,
        move |this, ev: &gpui::ClickEvent, _, cx| {
            if !guard.as_ref().is_none_or(|check| check(this)) {
                return;
            }
            if guard.is_some() {
                this.activate_playlist_row(&key, PlaylistEdit::Play, cx);
                return;
            }
            let mods = ev.modifiers();
            if ev.click_count() >= 2 && !(mods.shift || mods.control || mods.platform) {
                this.activate_playlist_row(&key, PlaylistEdit::Play, cx);
            } else {
                this.select_playlist_with_modifiers((*key).clone(), mods, cx);
            }
        },
    ))
    .into_any_element()
}

fn draggable_source(
    row: gpui::Stateful<Div>,
    target: PlaylistTarget<'_>,
    m: &WindowShell,
) -> gpui::Stateful<Div> {
    match target {
        PlaylistTarget::Catalog(item) => row.when_some(
            iris_core::catalog::QueueItem::from_catalog_item(item),
            |row, q| super::queue::draggable(row, q, item.row_uri(), m),
        ),
        PlaylistTarget::PluginEntry => row,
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
    let loc = ctx.m.ui_locale();
    let is_anchor = ctx.view.anchor() == Some(six);
    let is_playing_here = ctx.view.current_source_index() == Some(six);
    let played = r.watched;
    let played_ratio =
        (!is_anchor && played).then(|| r.watched_ratio.unwrap_or(1.0).clamp(0.0, 1.0));
    let partial_ratio = played_ratio.filter(|ratio| *ratio >= 0.01 && *ratio < 0.98);
    let kb_focused = kb_focus == Some(PlaylistFocusTarget::Source(six));
    let key = r.key;
    let guard = ctx.guard.cloned();
    let cover = matches!(r.target, PlaylistTarget::PluginEntry)
        .then(|| ctx.m.plugin_playback_cover(Some(key.occurrence())))
        .flatten();
    let row = base_row(stable_element_id("pl-src", &key), ctx.row_h)
        .relative()
        .when(is_playing_here, |row| {
            row.child(
                div()
                    .absolute()
                    .left_0()
                    .top(px(5.))
                    .bottom(px(5.))
                    .w(px(2.))
                    .bg(t.accent),
            )
        })
        .when_some(cover, |row, image| {
            row.child(
                gpui::img(image)
                    .size(px(ctx.row_h - 8.))
                    .flex_none()
                    .object_fit(gpui::ObjectFit::Cover),
            )
        })
        .when(is_playing_here, |row| {
            row.child(icon(Icon::Play, IconSize::Sm, t.accent, t))
        })
        .when(is_anchor && !is_playing_here, |row| {
            row.child(div().size(px(5.)).flex_none().bg(t.accent))
        });
    let row = if guard.is_none() {
        draggable_source(row, r.target, ctx.m)
    } else {
        row
    };
    let row = row
        .mx(px(SPACE_XS))
        .rounded(t.radius_sm)
        .when(is_playing_here && !kb_focused, |d| d.bg(t.selected))
        .when(kb_focused, |d| {
            d.bg(if is_playing_here { t.selected } else { t.hover })
                .border_1()
                .border_color(t.accent)
        })
        .cursor_pointer()
        .when(!is_playing_here, |d| d.hover(|s| s.bg(t.hover)));
    let title = SharedString::from(r.title.to_owned());
    let (played_color, unplayed_color, title_ratio) = if kb_focused || is_anchor {
        (t.text, t.text, None)
    } else {
        (t.text_faint, t.text_muted, played_ratio)
    };
    let row = if guard.is_none()
        && let PlaylistTarget::Catalog(catalog_item) = r.target
    {
        let already_queued = ctx.m.catalog().queue().contains(&catalog_item.uri);
        let add_key = key.clone();
        let add_btn = row_action_icon(
            stable_element_id("pl-src-add", &key),
            if already_queued {
                Icon::Check
            } else {
                Icon::Plus
            },
            already_queued,
            true,
            t,
        )
        .tooltip(tip(
            if already_queued {
                loc.pick("已在手动队列中", "Already in Play Queue")
            } else {
                loc.pick("加入手动队列", "Add to Play Queue")
            },
            None,
        ))
        .on_click(model_listener(ctx.model, move |this, _, _, cx| {
            cx.stop_propagation();
            if let Some(PlaylistTarget::Catalog(item)) =
                this.app.playlist_view().source_target(&add_key)
            {
                this.append_catalog_item_to_queue(&item.clone(), cx);
            }
        }));
        let menu_key = key.clone();
        with_hover_actions(
            row,
            SPACE_SM,
            move || {
                progressive_gray_title(
                    title.clone(),
                    title_ratio,
                    t.text_sm,
                    played_color,
                    unplayed_color,
                )
            },
            None,
            add_btn,
        )
        .on_mouse_down(
            MouseButton::Right,
            model_listener(ctx.model, move |this, ev: &MouseDownEvent, w, cx| {
                if let Some(target) =
                    ContextTarget::playlist_source(&this.app.playlist_view(), &menu_key)
                {
                    this.open_context_menu_at(ev.position, target, w, cx);
                }
            }),
        )
    } else {
        row.child(progressive_gray_title(
            title,
            title_ratio,
            t.text_sm,
            played_color,
            unplayed_color,
        ))
    };
    row.when_some(partial_ratio, |d, ratio| {
        d.child(
            div()
                .absolute()
                .left(px(ROW_PAD_X))
                .right(px(ROW_PAD_X))
                .bottom(px(1.))
                .h(px(SOURCE_PROGRESS_H))
                .bg(t.line)
                .child(div().h_full().w(relative(ratio)).bg(t.text_faint)),
        )
    })
    .on_click(model_listener(ctx.model, move |this, _, _, cx| {
        if guard.as_ref().is_none_or(|check| check(this)) {
            this.activate_playlist_row(&key, PlaylistEdit::Play, cx);
        }
    }))
    .into_any_element()
}

/// Keep accessibility activation on the same guarded path as a pointer or
/// keyboard click, including when these rows are embedded in a workbench.
fn episode_button(
    ctx: &PlaylistRowCtx<'_>,
    cell: gpui::Stateful<Div>,
    label: SharedString,
    selected: Option<bool>,
    activate: impl Fn(&mut WindowShell, &mut Context<WindowShell>) + Clone + 'static,
) -> gpui::Stateful<Div> {
    let weak = ctx.model.downgrade();
    let accent = ctx.t.accent;
    let guard = ctx.guard.cloned();
    let run = move |cx: &mut App| {
        let _ = weak.update(cx, |shell, cx| {
            if guard.as_ref().is_none_or(|check| check(shell)) {
                activate(shell, cx);
            }
        });
    };
    let click = run.clone();
    cell.role(Role::Button)
        .aria_label(label)
        .when_some(selected, |button, selected| {
            button.aria_toggled(selected.into())
        })
        .focusable()
        .tab_stop(true)
        .key_context("EpisodeButton")
        .focus_visible(move |s| s.border_2().border_color(accent))
        .on_click(move |_, _, cx| click(cx))
        .on_a11y_action(AccessibleAction::Click, move |_, _, cx| run(cx))
}

fn render_episode_ranges(ctx: &PlaylistRowCtx<'_>, ix: usize) -> AnyElement {
    let t = ctx.t;
    let loc = ctx.m.ui_locale();
    let ranges = ctx.view.episode_segments();
    let Some(current) = ctx.view.episode_segment_index() else {
        return div().into_any_element();
    };
    let mut bar = div()
        .id(("pl-grid-label", ix))
        .relative()
        .h(px(ctx.row_h))
        .w_full()
        .flex()
        .gap(px(4.))
        .items_center();
    if ranges.len() < 2 {
        return bar.into_any_element();
    }
    let chip = |id: gpui::ElementId, label: SharedString, selected: bool| {
        div()
            .id(id)
            .flex_none()
            .px(px(7.))
            .py(px(3.))
            .rounded(t.radius_sm)
            .cursor_pointer()
            .border_1()
            .text_size(t.text_xs)
            .border_color(if selected { t.accent } else { t.line })
            .when(selected, |d| d.bg(t.selected))
            .hover(|d| d.bg(t.hover))
            .child(label)
    };
    let choose = |i: usize, step: Option<(&'static str, &'static str)>| {
        let (slot, lo, hi) = ranges[i];
        let key = PlaylistFocusTarget::Source(slot).key(ctx.view)?;
        let (id, label, name) = if let Some((arrow, name)) = step {
            (
                gpui::ElementId::from(arrow),
                SharedString::from(arrow),
                SharedString::from(name),
            )
        } else {
            let range = SharedString::from(format!("{lo}–{hi}"));
            (("pl-segment", slot).into(), range.clone(), range)
        };
        Some(episode_button(
            ctx,
            chip(id, label, i == current),
            name,
            step.is_none().then_some(i == current),
            move |this, cx| {
                if this.select_playlist_row(key.clone(), cx) {
                    this.scroll_playlist_to_target(
                        PlaylistFocusTarget::Source(slot),
                        gpui::ScrollStrategy::Center,
                    );
                }
            },
        ))
    };
    let options = || (0..ranges.len()).filter_map(|i| choose(i, None));
    if ranges.len() as f32 * 76. <= ctx.m.effective_sidebar_width() {
        return bar.children(options()).into_any_element();
    }
    let (slot, lo, hi) = ranges[current];
    let Some(key) = PlaylistFocusTarget::Source(slot).key(ctx.view) else {
        return bar.into_any_element();
    };
    let open = ctx.m.catalog_ui.playlist_segment_menu.as_ref() == Some(&key);
    let toggle = episode_button(
        ctx,
        chip("pl-ranges".into(), format!("{lo}–{hi} ▾").into(), true).flex_1(),
        format!("{lo}–{hi}").into(),
        None,
        move |this, cx| {
            this.catalog_ui.playlist_segment_menu = (!open).then(|| key.clone());
            this.notify_ui(cx);
        },
    )
    .aria_expanded(open);
    if current > 0 {
        bar = bar.children(choose(
            current - 1,
            Some(("‹", loc.pick("上一段", "Previous range"))),
        ));
    }
    bar = bar.child(toggle);
    if current + 1 < ranges.len() {
        bar = bar.children(choose(
            current + 1,
            Some(("›", loc.pick("下一段", "Next range"))),
        ));
    }
    if open {
        // A uniform list row cannot expand. Anchor the scrollable choices
        // outside its clip while retaining the same row identity checks.
        let menu = div()
            .id("pl-range-options")
            .w(px(152.))
            .max_h(px(180.))
            .occlude()
            .flex()
            .flex_col()
            .overflow_y_scroll()
            .gap(px(4.))
            .p(px(4.))
            .bg(t.panel)
            .on_mouse_down_out(model_listener(ctx.model, |this, _, _, cx| {
                this.catalog_ui.playlist_segment_menu = None;
                this.notify_ui(cx);
            }))
            .children(options());
        bar = bar.child(gpui::deferred(
            gpui::anchored()
                .offset(gpui::point(px(0.), px(ctx.row_h)))
                .snap_to_window()
                .child(menu),
        ));
    }
    bar.into_any_element()
}

fn render_grid_cell(
    ctx: &PlaylistRowCtx<'_>,
    six: usize,
    cell_h: f32,
    kb_focus: Option<PlaylistFocusTarget>,
) -> Option<gpui::Stateful<Div>> {
    let r = ctx.view.source_row(six)?;
    let t = ctx.t;
    let current = ctx.view.current_source_index() == Some(six);
    let watched = r.watched;
    let partial_ratio = (!current)
        .then_some(r.watched_ratio)
        .flatten()
        .filter(|ratio| *ratio > 0.01 && *ratio < 0.99);
    let kb_focused = kb_focus == Some(PlaylistFocusTarget::Source(six));
    let label: SharedString = ctx.view.episode_numbers()?.at(six).to_string().into();
    let key = r.key;
    let cell = div().id(stable_element_id("pl-src", &key));
    let cell = if ctx.guard.is_none() {
        draggable_source(cell, r.target, ctx.m)
    } else {
        cell
    };
    let name = match ctx.m.ui_locale() {
        UiLocale::ZhHans => format!("第 {label} 集"),
        UiLocale::En => format!("Episode {label}"),
    };
    let cell = cell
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
        });
    Some(episode_button(
        ctx,
        cell,
        name.into(),
        Some(current || ctx.m.catalog_ui.playlist_jump.as_ref() == Some(&key)),
        move |this, cx| {
            this.activate_playlist_row(&key, PlaylistEdit::Play, cx);
        },
    ))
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
    base_row(("pl-grid", start), ctx.row_h)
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
    let Some(key) = ctx
        .view
        .row_key(PlaylistVirtualRow::PlayedQueue { played_index })
    else {
        return div().into_any_element();
    };
    let guard = ctx.guard.cloned();
    let row_id = stable_element_id("pl-played-q", &key);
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
            if guard.as_ref().is_none_or(|check| check(this)) {
                this.activate_playlist_row(&key, PlaylistEdit::Play, cx);
            }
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
        .then(|| ctx.m.focused_playlist_target(ctx.view))
        .flatten();
    let cell_h = (ctx.row_h - 6.).max(20.);
    match row {
        PlaylistVirtualRow::Section(section, count) => render_section_row(ctx, ix, section, count),
        PlaylistVirtualRow::NowPlaying => base_row(("pl-now", ix), ctx.row_h)
            .mx(px(SPACE_XS))
            .rounded(t.radius_sm)
            .bg(t.selected)
            .when_some(ctx.m.plugin_playback_cover(None), |row, image| {
                row.child(
                    gpui::img(image)
                        .size(px(ctx.row_h - 8.))
                        .flex_none()
                        .object_fit(gpui::ObjectFit::Cover),
                )
            })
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
        PlaylistVirtualRow::GridLabel { .. } => render_episode_ranges(ctx, ix),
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

/// Docked first-frame preview card at the bottom of the 播放列表 sidebar when a manual
/// playlist row is selected via single-click or keyboard navigation.
fn render_selected_queue_preview(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    view: &PlaylistView<'_>,
    compact_header: bool,
    t: ThemeTokens,
) -> Option<AnyElement> {
    let (qix, item) = m.playlist_preview(view)?;
    let selected_key = view.row_key(PlaylistVirtualRow::Queue { queue_index: qix })?;
    let loc = m.ui_locale();
    let playing = view.current_queue_index() == Some(qix);
    let del = delete_key_label();
    let count = m.catalog_ui.playlist_selection.queue.len();
    let hint = if count > 1 {
        match loc {
            UiLocale::ZhHans => format!("已选 {count} 项 · {del} 移出队列"),
            UiLocale::En => format!("{count} selected · {del} to remove"),
        }
    } else if playing {
        match loc {
            UiLocale::ZhHans => format!("正在播放 · {del} 移出队列"),
            UiLocale::En => format!("Now playing · {del} to remove"),
        }
    } else {
        match loc {
            UiLocale::ZhHans => format!("双击播放 · {del} 移出队列"),
            UiLocale::En => format!("Double-click to play · {del} to remove"),
        }
    };

    let (preview_img, is_loading, is_video_first_frame) = match &item.uri {
        MediaUri::Local(path)
            if item.kind != Kind::Audio && !iris_core::library::is_slow_network_path(path) =>
        {
            let video = item.kind == Kind::Video;
            if let Some(img) = m.cached_playlist_first_frame(item) {
                (Some(img), false, video)
            } else {
                let loading = if video {
                    m.video_preview.is_first_frame_loading(path)
                } else {
                    m.catalog_ui.thumbs.playlist_loading(&item.uri)
                };
                (None, loading, false)
            }
        }
        MediaUri::Plugin { .. } => (m.plugin_queue_cover(&item.uri), false, false),
        _ => (None, false, false),
    };

    let placeholder_text = if is_loading {
        if item.kind == Kind::Video {
            loc.pick("正在读取第 1 帧…", "Loading first frame…")
        } else {
            loc.pick("正在读取预览…", "Loading preview…")
        }
    } else {
        match (&item.uri, item.kind) {
            (MediaUri::HttpUrl(_), _) => loc.pick("网络流媒体", "Network stream"),
            (_, Kind::Audio) => loc.pick("音频项目", "Audio track"),
            _ => loc.pick("暂无首帧预览", "No preview available"),
        }
    };

    let frame_h = if compact_header {
        PREVIEW_FRAME_H_COMPACT
    } else {
        PREVIEW_FRAME_H_REGULAR
    };
    let play_key = selected_key.clone();
    let dbl_key = selected_key;
    let frame_box = div()
        .id("pl-preview-frame")
        .relative()
        .w_full()
        .h(px(frame_h))
        .rounded(t.radius_sm)
        .overflow_hidden()
        .bg(t.window_bg)
        .border_1()
        .border_color(t.line)
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .on_click(model_listener(
            model,
            move |this, ev: &gpui::ClickEvent, _, cx| {
                if ev.click_count() >= 2 {
                    this.activate_playlist_row(&dbl_key, PlaylistEdit::Play, cx);
                }
            },
        ))
        .map(|d| match preview_img {
            Some(img) => d
                .child(
                    gpui::img(img)
                        .size_full()
                        .object_fit(gpui::ObjectFit::Contain),
                )
                .when(is_video_first_frame, |d| {
                    d.child(
                        div()
                            .absolute()
                            .left(px(SPACE_XS))
                            .bottom(px(SPACE_XS))
                            .px(px(5.))
                            .py(px(1.))
                            .rounded(t.radius_sm)
                            .bg(t.panel)
                            .border_1()
                            .border_color(t.line)
                            .text_size(t.text_xs)
                            .text_color(t.text_dim)
                            .child(loc.pick("第 1 帧", "1st frame")),
                    )
                }),
            None => d.child(
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(SPACE_XS))
                    .child(icon(kind_glyph(item.kind), IconSize::Md, t.text_faint, t))
                    .child(text_label(placeholder_text, t.text_xs, t.text_faint)),
            ),
        });

    Some(
        div()
            .id("pl-preview-card")
            .flex_none()
            .w_full()
            .border_t_1()
            .border_color(t.line)
            .bg(t.card_bg)
            .px(px(ROW_PAD_X))
            .py(px(if compact_header { 6. } else { 8. }))
            .flex()
            .flex_col()
            .gap(px(if compact_header { 4. } else { 6. }))
            .child(frame_box)
            .child(
                hstack(SPACE_XS)
                    .w_full()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .child(
                                ellipsis_text(item.title.clone())
                                    .text_size(t.text_xs)
                                    .text_color(t.text),
                            )
                            .child(
                                ellipsis_text(hint)
                                    .text_size(t.text_xs)
                                    .text_color(t.text_faint),
                            ),
                    )
                    .child(
                        hstack(TOOLS_GAP)
                            .flex_none()
                            .child(
                                Button::compact_icon("pl-preview-play", Icon::Play, t)
                                    .tooltip(tip(
                                        loc.pick("立即播放", "Play Now"),
                                        Some("Enter".into()),
                                    ))
                                    .on_click(model_listener(model, move |this, _, _, cx| {
                                        this.activate_playlist_row(
                                            &play_key,
                                            PlaylistEdit::Play,
                                            cx,
                                        );
                                    })),
                            )
                            .child(
                                Button::compact_icon("pl-preview-close", Icon::Close, t)
                                    .tooltip(tip(
                                        loc.pick("关闭预览", "Close Preview"),
                                        Some("Esc".into()),
                                    ))
                                    .on_click(model_listener(model, |this, _, w, cx| {
                                        this.catalog_ui.playlist_selection.reset(None);
                                        this.catalog_ui.sidebar_kb_active = false;
                                        this.focus.focus(w, cx);
                                        this.notify_ui(cx);
                                    })),
                            ),
                    ),
            )
            .into_any_element(),
    )
}

fn clear_queue_key(revision: u64) -> String {
    format!("clear-queue:{revision}")
}

/// Add / import / export / clear tools on the 手动队列 section row.
fn queue_tools(model: &Entity<WindowShell>, m: &WindowShell, ix: usize, t: ThemeTokens) -> Div {
    let loc = m.ui_locale();
    let queue = m.catalog().queue();
    hstack(TOOLS_GAP)
        .flex_none()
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
        .when(!queue.is_empty(), |d| {
            let revision = queue.revision();
            let clear_key = clear_queue_key(revision);
            let confirm_clear = m.is_confirming(&clear_key);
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
                Button::compact_icon(("pl-q-clear", revision), Icon::Close, t)
                    .selected(confirm_clear)
                    .tooltip(tip(
                        if confirm_clear {
                            loc.pick("再次点击确认清空", "Click again to confirm")
                        } else {
                            loc.pick("清空播放队列", "Clear Play Queue")
                        },
                        None,
                    ))
                    .on_click(model_listener(model, move |this, _, w, cx| {
                        if this.catalog().queue().revision() == revision
                            && this.confirm_destructive(clear_key.clone(), cx)
                        {
                            let loc = this.ui_locale();
                            this.app.clear_queue();
                            this.clamp_playlist_focus();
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
pub(in crate::ui) mod tests {
    use super::*;

    pub(in crate::ui) struct TestPlaylistRig {
        dir: std::path::PathBuf,
        pub(in crate::ui) catalog: iris_app::CatalogController,
        pub(in crate::ui) plugins: iris_app::PluginController,
    }

    impl Drop for TestPlaylistRig {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    impl TestPlaylistRig {
        pub(in crate::ui) fn new(
            tag: &str,
            source_titles: &[&str],
            anchor_idx: Option<usize>,
            queue_names: &[&str],
        ) -> (Self, Option<MediaUri>) {
            use iris_core::catalog::{LocalDirectory, SidebarMode};
            use iris_core::library::{Entry, Kind, SortBy, SortOrder};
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
            let mut catalog = iris_app::CatalogController::load_from_dir(
                &data_dir,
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

        pub(in crate::ui) fn view(&self, current: Option<&MediaUri>) -> PlaylistView<'_> {
            PlaylistView::new(&self.catalog, &self.plugins, current)
        }
    }

    #[test]
    fn preview_requires_active_focus_and_the_same_queue_occurrence() {
        let (mut rig, _) = TestPlaylistRig::new("preview-focus", &[], None, &["a"]);
        let mut selection = PlaylistSelection::default();
        let view = rig.view(None);
        selection.reset(view.queue_key_at_slot(0));
        assert!(selection.preview(&view, true).is_some());
        assert!(selection.preview(&view, false).is_none());
        let item = rig.catalog.remove_queue_at(0).unwrap();
        assert!(rig.catalog.push_queue_item(item));
        let view = rig.view(None);
        assert!(selection.preview(&view, true).is_none());
        selection.reset(view.queue_key_at_slot(0));
        assert!(selection.preview(&view, true).is_some());
        selection.reset(None);
        assert!(selection.preview(&view, true).is_none());
    }

    fn virtual_rows(
        view: &PlaylistView<'_>,
        has_now: bool,
        expansion: PlaylistExpansion,
    ) -> Vec<PlaylistVirtualRow> {
        (0..view.virtual_row_count(has_now, expansion))
            .map(|ix| {
                view.virtual_row_at(ix, has_now, expansion)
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
    fn clear_queue_confirmation_expires_on_replacement_even_with_the_same_uri() {
        use crate::ui::overlays::OverlayState;
        use std::time::{Duration, Instant};
        let (mut rig, _) = TestPlaylistRig::new("queue-clear", &[], None, &["a"]);
        let mut pending = OverlayState::default();
        let now = Instant::now();
        let ttl = Duration::from_secs(3);
        let first = clear_queue_key(rig.catalog.queue().revision());
        assert!(!pending.confirm_or_arm(&first, now, ttl));
        let item = rig.catalog.remove_queue_at(0).unwrap();
        assert!(rig.catalog.push_queue_item(item));
        let next = clear_queue_key(rig.catalog.queue().revision());
        assert!(!pending.is_confirming(&next, now));
        assert!(!pending.confirm_or_arm(&next, now, ttl));
        assert!(pending.confirm_or_arm(next, now, ttl));
    }

    #[test]
    fn queue_row_rejects_same_uri_after_reinsertion_or_round_trip_reorder() {
        let (mut rig, _) = TestPlaylistRig::new("row-revision", &[], None, &["a", "b"]);
        let first = PlaylistFocusTarget::Queue(0).key(&rig.view(None)).unwrap();
        assert!(rig.catalog.move_queue_slot(0, 1));
        assert!(rig.catalog.move_queue_slot(1, 0));
        assert!(!rig.view(None).matches_row(&first));
        let second = PlaylistFocusTarget::Queue(1).key(&rig.view(None)).unwrap();
        let item = rig.catalog.remove_queue_at(1).unwrap();
        assert!(rig.catalog.push_queue_item(item));
        assert!(!rig.view(None).matches_row(&second));
    }

    #[test]
    fn playlist_heading_uses_only_the_playing_section_and_confirmed_position() {
        let (mut rig, cur) = TestPlaylistRig::new("heading", &["a", "b"], Some(1), &["q1", "q2"]);
        let view = rig.view(cur.as_ref());
        assert_eq!(
            playlist_heading(&view, UiLocale::En),
            (view.source_title().unwrap(), Some((2, 2)))
        );
        let queued = &rig.catalog.queue().items()[0].uri;
        assert_eq!(
            playlist_heading(&rig.view(Some(queued)), UiLocale::En),
            ("Play Queue", Some((1, 2)))
        );

        let pending = MediaUri::Plugin {
            plugin_id: "test".into(),
            source_id: "list".into(),
            entry_id: "unconfirmed".into(),
        };
        assert!(
            rig.catalog
                .push_queue_item(QueueItem::new(pending.clone(), "clip", Kind::Video))
        );
        let view = rig.view(Some(&pending));
        assert_eq!(view.current_queue_index(), None);
        assert_eq!(
            playlist_heading(&view, UiLocale::ZhHans),
            ("手动队列", None)
        );
    }

    #[test]
    fn sections_follow_the_contract_order_without_marking_skipped_items_played() {
        let (rig, cur) = TestPlaylistRig::new("sections", &["a", "b", "c"], Some(1), &["q1"]);
        let view = rig.view(cur.as_ref());
        // Collapsed by default: only the Upcoming disclosure header appears after manual queue.
        let collapsed = PlaylistExpansion::default();
        let rows = virtual_rows(&view, true, collapsed);
        assert_eq!(
            kinds(&rows),
            ["sec-now", "now", "sec-queue", "q", "sec-next"]
        );
        let expanded = PlaylistExpansion {
            upcoming: true,
            played: false,
        };
        let rows = virtual_rows(&view, true, expanded);
        assert_eq!(
            kinds(&rows),
            [
                "sec-now",
                "now",
                "sec-queue",
                "q",
                "sec-next",
                "src",
                "src",
                "src"
            ]
        );
        let rows = virtual_rows(
            &view,
            true,
            PlaylistExpansion {
                upcoming: true,
                played: true,
            },
        );
        assert_eq!(kinds(&rows).last(), Some(&"src"));
        assert!(!kinds(&rows).contains(&"sec-played"));
    }

    #[test]
    fn opening_a_number_grid_follows_playback_but_manual_focus_pins_the_row() {
        let titles: Vec<_> = (1..=40).map(|n| format!("第{n}集")).collect();
        let refs: Vec<_> = titles.iter().map(String::as_str).collect();
        for slot in [29, 30] {
            let (rig, cur) = TestPlaylistRig::new("follow", &refs, Some(slot), &[]);
            let view = rig.view(cur.as_ref());
            let target = initial_playlist_focus(&view, None, true).unwrap();
            assert_eq!(target, PlaylistFocusTarget::Source(slot));
            assert!(target.initial_key(&view).is_none());
            assert!(target.key(&view).is_some());
        }
    }

    #[test]
    fn long_episode_lists_become_six_column_grids_segmented_by_thirty() {
        let titles: Vec<String> = (1..=40).map(|n| format!("第{n}集")).collect();
        let refs: Vec<&str> = titles.iter().map(String::as_str).collect();
        let (rig, cur) = TestPlaylistRig::new("grid", &refs, Some(3), &[]);
        let view = rig.view(cur.as_ref());
        assert!(view.number_grid());
        let rows = virtual_rows(
            &view,
            false,
            PlaylistExpansion {
                upcoming: true,
                played: false,
            },
        );
        let grid: Vec<(usize, usize)> = rows
            .iter()
            .filter_map(|r| match r {
                PlaylistVirtualRow::Grid { start, end } => Some((*start, *end)),
                _ => None,
            })
            .collect();
        assert_eq!(grid.len(), 5);
        assert_eq!(grid[4], (24, 30));
        assert_eq!(view.episode_segments(), [(0, 1, 30), (30, 31, 40)]);
        let labels: Vec<(usize, usize)> = rows
            .iter()
            .filter_map(|r| match r {
                PlaylistVirtualRow::GridLabel { from, to } => Some((*from, *to)),
                _ => None,
            })
            .collect();
        assert_eq!(labels, [(1, 30)]);
        let mut next = rig.view(cur.as_ref());
        next.show_episode_slot(39);
        assert_eq!(next.episode_row(39), Some(36..40));
        assert!(!kinds(&rows).contains(&"sec-played"));
    }

    #[test]
    fn missing_episode_keeps_number_ranges_scroll_and_keyboard_in_agreement() {
        let titles: Vec<_> = (1..=101)
            .filter(|&n| n != 57)
            .map(|n| format!("第{n}集"))
            .collect();
        let refs: Vec<_> = titles.iter().map(String::as_str).collect();
        let (rig, cur) = TestPlaylistRig::new("missing-episode", &refs, Some(59), &[]);
        let view = rig.view(cur.as_ref());
        let expanded = PlaylistExpansion {
            upcoming: true,
            played: false,
        };
        let rows = virtual_rows(&view, true, expanded);
        let labels: Vec<_> = rows
            .iter()
            .filter_map(|row| match row {
                PlaylistVirtualRow::GridLabel { from, to } => Some((*from, *to)),
                _ => None,
            })
            .collect();
        assert_eq!(labels, [(61, 90)]);
        assert_eq!(
            view.episode_segments(),
            [(0, 1, 30), (30, 31, 60), (59, 61, 90), (89, 91, 101)]
        );
        // Episode 61 is source slot 59, immediately after a five-cell row.
        let row = view.flat_row_index_for_source(59, true, expanded).unwrap();
        assert_eq!(rows[row], PlaylistVirtualRow::Grid { start: 59, end: 65 });
        assert_eq!(
            rows[row - 1],
            PlaylistVirtualRow::GridLabel { from: 61, to: 90 }
        );
        for (index, descriptor) in rows.iter().enumerate() {
            if let PlaylistVirtualRow::Grid { start, end } = *descriptor {
                for slot in start..end {
                    assert_eq!(
                        view.flat_row_index_for_source(slot, true, expanded),
                        Some(index)
                    );
                }
            }
        }
        for (from, key, to) in [
            (54, PlaylistNavKey::Down, 59),
            (59, PlaylistNavKey::Up, 54),
            (64, PlaylistNavKey::Up, 58),
            (53, PlaylistNavKey::Down, 58),
            (58, PlaylistNavKey::Right, 59),
            (59, PlaylistNavKey::Left, 58),
        ] {
            assert_eq!(
                step_playlist_focus(&view, Some(PlaylistFocusTarget::Source(from)), key, true),
                Some(PlaylistFocusTarget::Source(to))
            );
        }
    }

    #[test]
    fn keyboard_navigation_covers_queue_upcoming_source_rows_and_episode_grid() {
        // 1. Standard list mode: Queue rows + all in-place source rows (`0..len`).
        let (mut list_rig, list_cur) = TestPlaylistRig::new(
            "kb-list",
            &["ep1", "ep2", "ep3", "ep4"],
            Some(1),
            &["q1", "q2"],
        );
        let list_view = list_rig.view(list_cur.as_ref());
        // When Upcoming is collapsed, navigation stays strictly inside the manual queue.
        assert_eq!(
            step_playlist_focus(
                &list_view,
                Some(PlaylistFocusTarget::Queue(1)),
                PlaylistNavKey::Down,
                false,
            ),
            Some(PlaylistFocusTarget::Queue(0))
        );
        assert_eq!(
            clamp_playlist_focus(&list_view, Some(PlaylistFocusTarget::Source(2)), false),
            None
        );

        assert_eq!(
            initial_playlist_focus(&list_view, None, true),
            Some(PlaylistFocusTarget::Queue(0))
        );
        let mut cur = initial_playlist_focus(&list_view, None, true);
        cur = step_playlist_focus(&list_view, cur, PlaylistNavKey::Down, true);
        assert_eq!(cur, Some(PlaylistFocusTarget::Queue(1)));
        cur = step_playlist_focus(&list_view, cur, PlaylistNavKey::Down, true);
        assert_eq!(cur, Some(PlaylistFocusTarget::Source(0)));
        cur = step_playlist_focus(&list_view, cur, PlaylistNavKey::Down, true);
        assert_eq!(cur, Some(PlaylistFocusTarget::Source(1)));
        cur = step_playlist_focus(&list_view, cur, PlaylistNavKey::Down, true);
        assert_eq!(cur, Some(PlaylistFocusTarget::Source(2)));
        cur = step_playlist_focus(&list_view, cur, PlaylistNavKey::Down, true);
        assert_eq!(cur, Some(PlaylistFocusTarget::Source(3)));
        cur = step_playlist_focus(&list_view, cur, PlaylistNavKey::Down, true);
        assert_eq!(cur, Some(PlaylistFocusTarget::Queue(0)));
        cur = step_playlist_focus(&list_view, cur, PlaylistNavKey::Up, true);
        assert_eq!(cur, Some(PlaylistFocusTarget::Source(3)));
        assert_eq!(
            step_playlist_focus(&list_view, cur, PlaylistNavKey::Home, true),
            Some(PlaylistFocusTarget::Queue(0))
        );
        assert_eq!(
            step_playlist_focus(&list_view, cur, PlaylistNavKey::End, true),
            Some(PlaylistFocusTarget::Source(3))
        );
        // Pre-anchor indices remain directly focusable; out-of-bounds indices clamp to `len - 1`.
        assert_eq!(
            clamp_playlist_focus(&list_view, Some(PlaylistFocusTarget::Source(0)), true),
            Some(PlaylistFocusTarget::Source(0))
        );
        assert_eq!(
            clamp_playlist_focus(&list_view, Some(PlaylistFocusTarget::Source(99)), true),
            Some(PlaylistFocusTarget::Source(3))
        );
        // Without a manual queue, initial focus lands directly on the active source anchor.
        list_rig.catalog.clear_queue();
        let list_no_queue = list_rig.view(list_cur.as_ref());
        assert_eq!(
            initial_playlist_focus(&list_no_queue, None, true),
            Some(PlaylistFocusTarget::Source(1))
        );
        let (empty_rig, _) = TestPlaylistRig::new("kb-empty", &[], None, &[]);
        assert_eq!(
            clamp_playlist_focus(
                &empty_rig.view(None),
                Some(PlaylistFocusTarget::Queue(0)),
                true
            ),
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
                PlaylistNavKey::Down,
                true,
            ),
            Some(PlaylistFocusTarget::Source(0))
        );
        assert_eq!(
            step_playlist_focus(
                &grid_view,
                Some(PlaylistFocusTarget::Source(0)),
                PlaylistNavKey::Right,
                true,
            ),
            Some(PlaylistFocusTarget::Source(1))
        );
        assert_eq!(
            step_playlist_focus(
                &grid_view,
                Some(PlaylistFocusTarget::Source(5)),
                PlaylistNavKey::Right,
                true,
            ),
            Some(PlaylistFocusTarget::Source(6))
        );
        // With queue present, Left from cell 0 and Right from last cell wrap through Queue(0).
        assert_eq!(
            step_playlist_focus(
                &grid_view,
                Some(PlaylistFocusTarget::Source(0)),
                PlaylistNavKey::Left,
                true,
            ),
            Some(PlaylistFocusTarget::Queue(0))
        );
        assert_eq!(
            step_playlist_focus(
                &grid_view,
                Some(PlaylistFocusTarget::Source(39)),
                PlaylistNavKey::Right,
                true,
            ),
            Some(PlaylistFocusTarget::Queue(0))
        );
        assert_eq!(
            step_playlist_focus(
                &grid_view,
                Some(PlaylistFocusTarget::Source(0)),
                PlaylistNavKey::Down,
                true,
            ),
            Some(PlaylistFocusTarget::Source(6))
        );
        // Column 4 in penultimate row (34) clamps to last available cell (39) in partial final row.
        assert_eq!(
            step_playlist_focus(
                &grid_view,
                Some(PlaylistFocusTarget::Source(34)),
                PlaylistNavKey::Down,
                true,
            ),
            Some(PlaylistFocusTarget::Source(39))
        );
        // Down from final row wraps back to Queue(0).
        assert_eq!(
            step_playlist_focus(
                &grid_view,
                Some(PlaylistFocusTarget::Source(39)),
                PlaylistNavKey::Down,
                true,
            ),
            Some(PlaylistFocusTarget::Queue(0))
        );
        // Up from top grid row moves back into Queue(0).
        assert_eq!(
            step_playlist_focus(
                &grid_view,
                Some(PlaylistFocusTarget::Source(2)),
                PlaylistNavKey::Up,
                true,
            ),
            Some(PlaylistFocusTarget::Queue(0))
        );
        assert_eq!(
            step_playlist_focus(
                &grid_view,
                Some(PlaylistFocusTarget::Source(7)),
                PlaylistNavKey::Up,
                true,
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
                PlaylistNavKey::Left,
                true,
            ),
            Some(PlaylistFocusTarget::Source(39))
        );
        assert_eq!(
            step_playlist_focus(
                &grid_only,
                Some(PlaylistFocusTarget::Source(39)),
                PlaylistNavKey::Right,
                true,
            ),
            Some(PlaylistFocusTarget::Source(0))
        );
    }

    #[test]
    fn queue_multiselect_toggles_extends_shrinks_and_rejects_stale_focus() {
        let (mut rig, _) = TestPlaylistRig::new("multi", &[], None, &["a", "b", "c", "d"]);
        let mut selection = PlaylistSelection::default();
        {
            let view = rig.view(None);
            let key = |slot| view.queue_key_at_slot(slot).unwrap();
            selection.click(&view, key(1), false, false);
            selection.click(&view, key(3), true, false);
            assert_eq!(selection.queue, BTreeSet::from([1, 3]));
            selection.click(&view, key(0), false, true);
            assert_eq!(selection.queue, BTreeSet::from([0, 1, 2, 3]));
            selection.click(&view, key(2), false, true);
            assert_eq!(selection.queue, BTreeSet::from([2, 3]));
            selection.click(&view, key(0), true, true);
            assert_eq!(selection.queue.len(), 4);
            selection.click(&view, key(0), true, false);
            assert_eq!(selection.queue, BTreeSet::from([1, 2, 3]));
            assert!(selection.queue.contains(&selection.queue_focus().unwrap()));
        }
        assert!(rig.catalog.move_queue_item(0, 1));
        let view = rig.view(None);
        assert!(!view.matches_row(selection.focus().unwrap()));
        let key = view.queue_key_at_slot(2).unwrap();
        selection.click(&view, key.clone(), true, false);
        assert_eq!(selection.queue, BTreeSet::from([2]));
        selection.click(&view, key, true, false);
        assert!(selection.queue.is_empty());
        assert!(selection.focus().is_none());
    }

    #[test]
    fn queue_multiselect_uses_displayed_slots_in_shuffle_order() {
        let (mut rig, _) =
            TestPlaylistRig::new("multi-shuffle", &[], None, &["a", "b", "c", "d", "e"]);
        rig.catalog
            .set_queue_order(iris_core::catalog::QueueOrder::Shuffle);
        let view = rig.view(None);
        let mut selection = PlaylistSelection::default();
        selection.reset(view.queue_key_at_slot(3));
        selection.click(&view, view.queue_key_at_slot(1).unwrap(), false, true);
        assert_eq!(
            selection.queue,
            (1..=3)
                .map(|slot| view.queue_index(slot).unwrap())
                .collect()
        );
        selection.click(&view, view.queue_key_at_slot(4).unwrap(), false, false);
        assert_eq!(
            selection.queue,
            BTreeSet::from([view.queue_index(4).unwrap()])
        );
    }

    #[test]
    fn queue_delete_advances_selection_to_next_then_previous_and_clears_when_empty() {
        let (mut rig, _) = TestPlaylistRig::new("del-advance", &["src1"], None, &["a", "b", "c"]);
        // Deleting middle item (slot 1: "b") advances to slot 1 ("c").
        assert_eq!(rig.catalog.remove_queue_at(1).unwrap().title, "b");
        let view = rig.view(None);
        assert_eq!(
            next_focus_after_queue_remove(&view, 1),
            Some(PlaylistFocusTarget::Queue(1))
        );
        assert_eq!(view.queue_item_by_index(1).unwrap().title, "c");

        // Deleting last item (slot 1: "c") retreats to previous slot 0 ("a").
        assert_eq!(rig.catalog.remove_queue_at(1).unwrap().title, "c");
        let view = rig.view(None);
        assert_eq!(
            next_focus_after_queue_remove(&view, 1),
            Some(PlaylistFocusTarget::Queue(0))
        );
        assert_eq!(view.queue_item_by_index(0).unwrap().title, "a");

        // Deleting final remaining item clears selection instead of jumping to source list.
        assert_eq!(rig.catalog.remove_queue_at(0).unwrap().title, "a");
        let view = rig.view(None);
        assert_eq!(next_focus_after_queue_remove(&view, 0), None);
    }

    #[test]
    fn compact_header_uses_28px_playlist_rows() {
        assert_eq!(playlist_row_height(true), 28.);
        assert_eq!(playlist_row_height(false), 32.);
    }

    #[test]
    fn playlist_target_row_ids_follow_occurrence_and_revision() {
        let (rig, _) = TestPlaylistRig::new("row-id", &["a", "b"], Some(0), &[]);
        let view = rig.view(None);
        let first = PlaylistFocusTarget::Source(0).key(&view).unwrap();
        let second = PlaylistFocusTarget::Source(1).key(&view).unwrap();
        assert_ne!(
            stable_element_id("pl-src", &first),
            stable_element_id("pl-src", &second)
        );
        assert_eq!(
            stable_element_id("pl-src", &first),
            stable_element_id("pl-src", &first)
        );
    }

    #[test]
    fn single_row_queue_removal_preserves_multiselect_and_duplicate_uri_occurrence() {
        // 1. Active multi-selection {0, 2, 4}: removing index 1 remaps selection to {0, 1, 3}
        //    with refreshed revision key and intact anchor/focus.
        let (mut rig, _) =
            TestPlaylistRig::new("multi-remap", &[], None, &["a", "b", "c", "d", "e"]);
        let mut selection = PlaylistSelection::default();
        let prior = {
            let view = rig.view(None);
            let key = |slot| view.queue_key_at_slot(slot).unwrap();
            selection.click(&view, key(0), false, false);
            selection.click(&view, key(2), true, false);
            selection.click(&view, key(4), true, false);
            assert_eq!(selection.queue, BTreeSet::from([0, 2, 4]));
            assert_eq!(selection.anchor, Some(4));
            selection.validated_target(&view)
        };
        assert_eq!(rig.catalog.remove_queue_at(1).unwrap().title, "b");
        {
            let new_view = rig.view(None);
            let next = selection.remap_after_single_queue_remove(prior, &new_view, 1, 1);
            assert_eq!(next, Some(PlaylistFocusTarget::Queue(3)));
            assert_eq!(selection.queue, BTreeSet::from([0, 1, 3]));
            assert_eq!(selection.anchor, Some(3));
            assert!(new_view.matches_row(selection.focus().unwrap()));
        }

        // 2. Shuffled queue + non-queue Source focus preservation:
        //    - Multi-selection under `QueueOrder::Shuffle` remaps backing indices `{0, 2, 3}` -> `{0, 1, 2}`.
        //    - Focus on `Source(1)` survives removing a `Queue` row with refreshed `PlaylistRevision`.
        let (mut shuf_rig, _) = TestPlaylistRig::new(
            "shuf-remap",
            &["src-0", "src-1"],
            Some(0),
            &["q0", "q1", "q2", "q3"],
        );
        shuf_rig
            .catalog
            .set_queue_order(iris_core::catalog::QueueOrder::Shuffle);
        let mut shuf_sel = PlaylistSelection::default();
        let (shuf_prior, removed_slot) = {
            let view = shuf_rig.view(None);
            let slot_of_1 = view.queue_slot(1).unwrap();
            for q_ix in [0usize, 2, 3] {
                let key = view
                    .queue_key_at_slot(view.queue_slot(q_ix).unwrap())
                    .unwrap();
                shuf_sel.click(&view, key, true, false);
            }
            assert_eq!(shuf_sel.queue, BTreeSet::from([0, 2, 3]));
            (shuf_sel.validated_target(&view), slot_of_1)
        };
        assert_eq!(shuf_rig.catalog.remove_queue_at(1).unwrap().title, "q1");
        {
            let new_view = shuf_rig.view(None);
            let _ =
                shuf_sel.remap_after_single_queue_remove(shuf_prior, &new_view, 1, removed_slot);
            assert_eq!(shuf_sel.queue, BTreeSet::from([0, 1, 2]));
            assert!(new_view.matches_row(shuf_sel.focus().unwrap()));
        }

        let mut src_sel = PlaylistSelection::default();
        let src_prior = {
            let view = shuf_rig.view(None);
            src_sel.reset(PlaylistFocusTarget::Source(1).key(&view));
            src_sel.validated_target(&view)
        };
        assert_eq!(shuf_rig.catalog.remove_queue_at(0).unwrap().title, "q0");
        {
            let new_view = shuf_rig.view(None);
            let next = src_sel.remap_after_single_queue_remove(src_prior, &new_view, 0, 0);
            assert_eq!(next, Some(PlaylistFocusTarget::Source(1)));
            assert!(new_view.matches_row(src_sel.focus().unwrap()));
        }
    }
}
