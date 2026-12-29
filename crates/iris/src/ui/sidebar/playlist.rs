//! One virtual list for the current source, manual queue and played history.
use crate::ui::kit::IconSize;
use std::collections::BTreeSet;
use std::ops::Range;
use std::rc::Rc;

use crate::ui::kit::{ButtonSize, ButtonVariant};
use gpui::{
    AccessibleAction, AnyElement, App, Context, Div, Entity, InteractiveElement, IntoElement,
    MouseButton, MouseDownEvent, ParentElement, Role, SharedString, StatefulInteractiveElement,
    Styled, StyledImage, div, prelude::FluentBuilder, px, relative, uniform_list,
};
use iris_app::UiLocale;
use iris_app::sidebar_pages::{
    NUMBER_GRID_COLUMNS, PlaylistEdit, PlaylistExpansion, PlaylistRowKey, PlaylistSection,
    PlaylistTarget, PlaylistView, PlaylistVirtualRow, episode_number, plugin_action_buttons,
};
use iris_core::catalog::SidebarMode;
use iris_core::library::Kind;
use iris_core::media_uri::MediaUri;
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
use super::super::strings::feedback;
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
pub(in crate::ui) const PLAYLIST_ROW_H: f32 = 36.;
/// Compact playlist-page row height for short windows (`vp_h < 480`).
pub(in crate::ui) const COMPACT_PLAYLIST_ROW_H: f32 = 28.;

/// Pure playlist row height resolver (`28px` when `compact_header` is active, else `36px`).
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

    fn is_only(&self, key: &PlaylistRowKey) -> bool {
        self.focus() == Some(key) && self.queue.len() == 1
    }

    fn queue_focus(&self) -> Option<usize> {
        match self.focus()?.row() {
            PlaylistVirtualRow::Queue { queue_index } => Some(queue_index),
            _ => None,
        }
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
    let first = view.navigable_source_range(true).start;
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
        PlaylistNavKey::Left if six > first => Some(PlaylistFocusTarget::Source(six - 1)),
        PlaylistNavKey::Left => view
            .last_queue_index()
            .map(PlaylistFocusTarget::Queue)
            .or(Some(PlaylistFocusTarget::Source(total - 1))),
        PlaylistNavKey::Down if row.end < total => same_column(row.end),
        PlaylistNavKey::Down => view
            .first_queue_index()
            .map(PlaylistFocusTarget::Queue)
            .or_else(|| same_column(0)),
        PlaylistNavKey::Up if row.start > first => same_column(row.start - 1),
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

/// Horizontal docking pairs ordinary source items. Headers, queue drag
/// boundaries, the episode grid and played rows retain their own lines.
#[derive(Default)]
struct PlaylistLines {
    pairs: Range<usize>,
}

impl PlaylistLines {
    fn line(&self, index: usize) -> usize {
        let before = index.saturating_sub(self.pairs.start);
        if self.pairs.contains(&index) {
            self.pairs.start + before / 2
        } else {
            index - before.min(self.pairs.len()) / 2
        }
    }
    fn cells(&self, line: usize) -> Range<usize> {
        if line < self.pairs.start {
            return line..line + 1;
        }
        let offset = line - self.pairs.start;
        if offset < self.pairs.len().div_ceil(2) {
            let start = self.pairs.start + 2 * offset;
            return start..(start + 2).min(self.pairs.end);
        }
        let start = line + self.pairs.len() / 2;
        start..start + 1
    }
}

impl WindowShell {
    fn playlist_lines(&self, view: &PlaylistView<'_>, has_now: bool) -> PlaylistLines {
        let expansion = self.playlist_expansion(view);
        let src = view.navigable_source_range(expansion.upcoming);
        if !view.number_grid()
            && !src.is_empty()
            && self.horizontal_playlist()
            && let Some(start) = view.flat_row_index_for_source(src.start, has_now, expansion)
        {
            return PlaylistLines {
                pairs: start..start + src.len(),
            };
        }
        PlaylistLines::default()
    }

    pub(in crate::ui) fn playlist_step(&self, key: PlaylistNavKey) -> Option<PlaylistFocusTarget> {
        let view = self.app.playlist_view();
        let upcoming = self.playlist_expansion(&view).upcoming;
        let current = self.focused_playlist_target(&view);
        let src = view.navigable_source_range(upcoming);
        if !view.number_grid()
            && self.horizontal_playlist()
            && let Some(PlaylistFocusTarget::Source(i)) = current
            && src.contains(&i)
        {
            let first = i - (i - src.start) % 2;
            match key {
                PlaylistNavKey::Left => {
                    return step_playlist_focus(&view, current, PlaylistNavKey::Up, upcoming);
                }
                PlaylistNavKey::Right => {
                    return step_playlist_focus(&view, current, PlaylistNavKey::Down, upcoming);
                }
                PlaylistNavKey::Up if first > src.start => {
                    return Some(PlaylistFocusTarget::Source(i - 2));
                }
                PlaylistNavKey::Down if first + 2 < src.end => {
                    return Some(PlaylistFocusTarget::Source((i + 2).min(src.end - 1)));
                }
                PlaylistNavKey::Up => {
                    return step_playlist_focus(
                        &view,
                        Some(PlaylistFocusTarget::Source(src.start)),
                        key,
                        upcoming,
                    );
                }
                PlaylistNavKey::Down => {
                    return step_playlist_focus(
                        &view,
                        Some(PlaylistFocusTarget::Source(src.end - 1)),
                        key,
                        upcoming,
                    );
                }
                _ => {}
            }
        }
        step_playlist_focus(&view, current, key, upcoming)
    }

    fn visible_playlist(&self) -> PlaylistView<'_> {
        let mut view = self.app.playlist_view();
        if self.catalog_ui.sidebar_kb_active
            && let Some(PlaylistFocusTarget::Source(slot)) = self.focused_playlist_target(&view)
        {
            view.show_episode_slot(slot);
        }
        view
    }

    pub(in crate::ui) fn playlist_expansion(&self, _view: &PlaylistView<'_>) -> PlaylistExpansion {
        PlaylistExpansion {
            upcoming: self
                .catalog_ui
                .upcoming_expanded
                .unwrap_or_else(|| PlaylistExpansion::default().upcoming),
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
            let line = self.playlist_lines(&view, has_now).line(row);
            self.catalog_ui.queue_scroll.scroll_to_item(line, strategy);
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

    pub(in crate::ui) fn request_playlist_preview_for_focus(&mut self, cx: &mut Context<Self>) {
        let item = {
            let view = self.app.playlist_view();
            match self.focused_playlist_target(&view) {
                Some(PlaylistFocusTarget::Queue(qix)) => view.queue_item_by_index(qix).cloned(),
                _ => None,
            }
        };
        if let Some(item) = item {
            self.request_playlist_first_frame(&item, cx);
        }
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

    pub(in crate::ui) fn schedule_queue_undo_expiry(
        &mut self,
        revision: u64,
        cx: &mut Context<Self>,
    ) {
        let timer = cx
            .background_executor()
            .timer(std::time::Duration::from_secs(8));
        cx.spawn(async move |weak, cx| {
            timer.await;
            let _ = weak.update(cx, |s, cx| {
                if s.app.catalog_mut().dismiss_queue_undo(revision) {
                    s.notify_ui(cx);
                }
            });
        })
        .detach();
    }

    fn queue_edit_failed(&mut self, cx: &mut Context<Self>) {
        self.show_error_toast(
            self.queue_save_warning()
                .unwrap_or_else(|| feedback::queue_edit_failed(self.ui_locale())),
            cx,
        );
    }
}

/// The custom workbench replaces the sidebar. Both surfaces use the same
/// window-local action, including its revision, expiry and error handling.
pub(in crate::ui) fn queue_undo_bar(
    model: &Entity<WindowShell>,
    t: ThemeTokens,
    cx: &App,
) -> Option<Div> {
    let shell = model.read(cx);
    let undo = shell.catalog().pending_queue_undo()?;
    let revision = undo.revision;
    let loc = shell.ui_locale();
    let message = match undo.replacement_count {
        Some(count) => SharedString::from(feedback::folder_queue_replaced(loc, count)),
        None => SharedString::from(feedback::queue_cleared(loc)),
    };
    Some(super::undo_bar(
        model,
        ("queue-undo", revision),
        message,
        t,
        cx,
        move |this, w, cx| {
            if this.has_active_modal() {
                return;
            }
            match this.app.undo_queue_edit(revision) {
                Ok(true) => {
                    this.clamp_playlist_focus();
                    this.broadcast_queue_changed_now(Some(w), cx);
                }
                Ok(false) => {}
                Err(_) => this.queue_edit_failed(cx),
            }
            this.notify_ui(cx);
        },
    ))
}

pub(in crate::ui) fn mode_control(model: &Entity<WindowShell>, width: f32, cx: &App) -> Div {
    use crate::ui::{
        controls::{anchor_wrap, playback_mode_icon},
        state::PopoverKind,
        strings::settings::media::on_eof_label,
    };
    let m = model.read(cx);
    let loc = m.ui_locale();
    let t = ThemeTokens::of(cx);
    let mode = m.app.effective_playback_mode();
    let kind = PopoverKind::PlaybackMode;
    let label = on_eof_label(loc, mode);
    let caption = loc.pick("播完后", "When Finished");
    let button = Button::ghost("playlist-mode", t)
        .h(t.control_h_sm)
        .gap(px(4.))
        .px(px(4.))
        .disabled(m.playback_view().state().is_live)
        .selected(m.overlays.popover == Some(kind))
        .aria_label(format!("{caption} · {label}"))
        .tooltip(tip(format!("{caption} · {label}"), None))
        .child(icon(playback_mode_icon(mode), IconSize::Sm, t.text_dim, t))
        .when(width >= 276. * t.ui_scale, |d| {
            d.child(text_label(label, t.text_sm, t.text_muted))
        })
        .on_click(model_listener(model, move |this, _, window, cx| {
            this.panels.menu = None;
            this.toggle_popover(kind, window, cx);
        }));
    anchor_wrap(m.chrome.probes.popover_slot(kind), button)
}

fn playing_progress(m: &WindowShell, t: ThemeTokens) -> Option<Div> {
    super::playback_ratio(m).map(|ratio| {
        div()
            .absolute()
            .left_0()
            .bottom_0()
            .h(px(2.))
            .w(relative(ratio))
            .bg(t.accent)
    })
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

    let queue_warning = m.queue_save_warning();
    let header_px = ROW_PAD_X;
    let empty = (row_count == 0).then(|| {
        vstack(SPACE_SM)
            .w_full()
            .items_center()
            .py(px(36.))
            .child(text_label(
                loc.pick("还没有要放的内容", "Nothing to play yet"),
                t.text_sm,
                t.text_dim,
            ))
            .child(
                Button::text(
                    "playlist-open",
                    loc.pick("打开文件", "Open File"),
                    ButtonVariant::Primary,
                    ButtonSize::Sm,
                    t,
                )
                .on_click(model_listener(model, |this, _, w, cx| {
                    this.open_file(w, cx)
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

    let lines = m.playlist_lines(&view, has_now_playing);
    let list = playlist_rows(model, row_count, now_title, row_h, None, lines)
        .track_scroll(queue_scroll)
        .size_full();

    super::queue::drop_zone(div().id("playlist-drop"), model, t)
        .w_full()
        .flex_1()
        .min_h_0()
        .flex()
        .flex_col()
        .children(empty)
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
        .children(queue_undo_bar(model, t, cx))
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
    playlist_rows(
        model,
        count,
        now_title,
        PLAYLIST_ROW_H,
        Some(guard),
        PlaylistLines::default(),
    )
    .size_full()
}

fn playlist_rows(
    model: &Entity<WindowShell>,
    row_count: usize,
    now_title: Option<SharedString>,
    row_h: f32,
    guard: Option<PlaylistGuard>,
    lines: PlaylistLines,
) -> gpui::UniformList {
    let list_model = model.downgrade();
    let has_now_playing = now_title.is_some();
    uniform_list(
        if guard.is_some() {
            "workbench-playlist-scroll"
        } else {
            "sidebar-playlist-scroll"
        },
        lines.line(row_count),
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
                cx,
                now_title: now_title.as_ref(),
                guard: guard.as_ref(),
                expansion,
                row_h,
                t,
            };
            range
                .filter_map(|line| {
                    let cells = lines.cells(line);
                    let render = |ix| {
                        view.virtual_row_at(ix, has_now_playing, expansion)
                            .map(|row| render_row(&ctx, ix, row))
                    };
                    if !lines.pairs.contains(&cells.start) {
                        return render(cells.start);
                    }
                    Some(
                        hstack(0.)
                            .w_full()
                            .h(px(row_h))
                            .children(
                                cells
                                    .filter_map(render)
                                    .map(|cell| div().w(relative(0.5)).min_w_0().child(cell)),
                            )
                            .into_any_element(),
                    )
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
    cx: &'a App,
    t: ThemeTokens,
}

fn source_heading(view: &PlaylistView<'_>, loc: UiLocale) -> String {
    let title = view.source_title().filter(|s| !s.trim().is_empty());
    if view.queue_is_empty() {
        return title
            .unwrap_or_else(|| loc.pick("播放列表", "Playlist"))
            .to_owned();
    }
    let next = loc.pick("接着放", "Up Next");
    title.map_or_else(|| next.to_owned(), |name| format!("{next} · {name}"))
}

fn render_section_row(
    ctx: &PlaylistRowCtx<'_>,
    section: PlaylistSection,
    count: usize,
) -> AnyElement {
    let t = ctx.t;
    let loc = ctx.m.ui_locale();
    let label = match section {
        PlaylistSection::NowPlaying => loc.pick("正在播放", "Now Playing").to_owned(),
        PlaylistSection::Queue => loc.pick("队列", "Queue").to_owned(),
        PlaylistSection::Upcoming => source_heading(ctx.view, loc),
        PlaylistSection::Played => loc.pick("已播放", "Played").to_owned(),
    };
    let toggle_expanded = match section {
        PlaylistSection::Upcoming => (!ctx.expansion.upcoming).then_some(false),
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
            let position = (section == PlaylistSection::Upcoming && ctx.view.queue_is_empty())
                .then(|| ctx.view.position())
                .flatten();
            d.child(
                position.map_or_else(|| count.to_string(), |(pos, len)| format!("{pos} / {len}")),
            )
        });
    if section == PlaylistSection::Upcoming {
        let guard = ctx.guard.cloned();
        d = d
            .cursor_pointer()
            .hover(|s| s.text_color(t.text))
            .tooltip(tip(
                loc.pick("展开或折叠列表", "Expand or collapse the list"),
                None,
            ))
            .on_click(model_listener(ctx.model, move |this, _, _, cx| {
                if guard.as_ref().is_some_and(|check| !check(this)) {
                    return;
                }
                let currently_expanded =
                    this.playlist_expansion(&this.app.playlist_view()).upcoming;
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
                .children(playing_progress(ctx.m, t))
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
        #[cfg(any(debug_assertions, feature = "devtools"))]
        let row = {
            let probes = ctx.m.chrome.probes.queue_rows.clone();
            row.child(
                gpui::canvas(
                    move |rect, window, _| {
                        let visible = rect.intersect(&window.content_mask().bounds);
                        if visible.size.width > px(0.) && visible.size.height > px(0.) {
                            probes.borrow_mut().insert(slot, visible);
                        }
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .inset_0()
                .size_full(),
            )
        };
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
            } else if !mods.modified()
                && this.catalog_ui.sidebar_kb_active
                && this.catalog_ui.playlist_selection.is_only(&key)
                && this.app.playlist_view().matches_row(&key)
            {
                this.catalog_ui.playlist_selection.reset(None);
                this.catalog_ui.sidebar_kb_active = false;
                this.notify_ui(cx);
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
            row.children(playing_progress(ctx.m, t))
        })
        .when(!is_playing_here, |row| {
            row.child(
                text_label((six + 1).to_string(), t.text_xs, t.text_faint)
                    .min_w(px(SPACE_LG))
                    .flex_none(),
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
                loc.pick("已在队列里", "Already in Queue")
            } else {
                loc.pick("加入队列", "Add to Queue")
            },
            None,
        ))
        .on_click(model_listener(ctx.model, move |this, _, _, cx| {
            cx.stop_propagation();
            if already_queued {
                return;
            }
            if let Some(PlaylistTarget::Catalog(item)) =
                this.app.playlist_view().source_target(&add_key)
            {
                this.append_catalog_item_to_queue(&item.clone(), cx);
            }
        }));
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
            already_queued.then(|| div().child(icon(Icon::Check, IconSize::Sm, t.accent, t))),
            add_btn,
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
    let menu_key = key.clone();
    row.when(guard.is_none(), |row| {
        row.on_mouse_down(
            MouseButton::Right,
            model_listener(ctx.model, move |this, ev: &MouseDownEvent, w, cx| {
                if let Some(target) =
                    ContextTarget::playlist_source(&this.app.playlist_view(), &menu_key)
                {
                    this.open_context_menu_at(ev.position, target, w, cx);
                }
            }),
        )
    })
    .when_some(partial_ratio, |d, ratio| {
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
    let mut bar = base_row(("pl-grid-label", ix), ctx.row_h)
        .relative()
        .text_size(t.text_sm)
        .text_color(t.text_dim)
        .child(ellipsis_text(source_heading(ctx.view, loc)).flex_1());
    let (lo, hi) = (ranges[current].1, ranges[current].2);
    let slot = ctx.view.segment_slots(current).start;
    let Some(key) = PlaylistFocusTarget::Source(slot).key(ctx.view) else {
        return bar.into_any_element();
    };
    let open = ctx.m.catalog_ui.playlist_segment_menu.as_ref() == Some(&key);
    let toggle = episode_button(
        ctx,
        div()
            .id("pl-ranges")
            .px(px(6.))
            .py(px(3.))
            .cursor_pointer()
            .hover(|s| s.bg(t.hover))
            .child(format!("{lo}–{hi} ▾")),
        format!("{lo}–{hi}").into(),
        None,
        move |this, cx| {
            if this.app.playlist_view().matches_row(&key) {
                this.catalog_ui.playlist_segment_menu = (!open).then(|| key.clone());
                this.notify_ui(cx);
            }
        },
    )
    .aria_expanded(open);
    bar = bar.child(toggle);
    if open {
        // A uniform list row cannot expand. Anchor the scrollable choices
        // outside its clip while retaining the same row identity checks.
        let cx = ctx.cx;
        let options = ranges.iter().enumerate().filter_map(|(i, &(_, lo, hi))| {
            let slots = ctx.view.segment_slots(i);
            if slots.is_empty() {
                return None;
            }
            let slot = slots.start;
            let key = PlaylistFocusTarget::Source(slot).key(ctx.view)?;
            let label = SharedString::from(format!("{lo}–{hi}"));
            Some(episode_button(
                ctx,
                div()
                    .id(stable_element_id("pl-segment", &key))
                    .px(px(7.))
                    .py(px(4.))
                    .cursor_pointer()
                    .hover(|d| d.bg(t.hover))
                    .when(i == current, |d| d.bg(t.selected))
                    .child(label.clone()),
                label,
                Some(i == current),
                move |this, cx| {
                    if this.select_playlist_row(key.clone(), cx) {
                        this.scroll_playlist_to_target(
                            PlaylistFocusTarget::Source(slot),
                            gpui::ScrollStrategy::Center,
                        );
                    }
                },
            ))
        });
        use crate::ui::kit::text_field::{TextFieldSpec, render_text_field};
        let enter = Rc::new(
            move |this: &mut WindowShell,
                  window: &mut gpui::Window,
                  cx: &mut Context<WindowShell>| {
                let Ok(n) = this
                    .form_value(crate::ui::state::PLAYLIST_EPISODE)
                    .trim()
                    .parse::<u32>()
                else {
                    return;
                };
                let view = this.app.playlist_view();
                let Some(slot) = view.navigable_source_range(true).find(|&i| {
                    n != 0 && view.source_title_at(i).and_then(episode_number) == Some(n)
                }) else {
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
                this.clear_form_key_here(window, cx);
                this.focus.focus(window, cx);
                let view = this.app.playlist_view();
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
        let input = render_text_field(
            ctx.model,
            TextFieldSpec::form(
                crate::ui::state::PLAYLIST_EPISODE.into(),
                None,
                loc.pick("第几集", "Go to episode"),
                false,
                Some(enter),
            ),
            None,
            cx,
        );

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
            .on_mouse_down_out(model_listener(ctx.model, |this, _, w, cx| {
                if this.text_inputs.active_form_key() == Some(crate::ui::state::PLAYLIST_EPISODE) {
                    this.clear_form_key_here(w, cx);
                }
                this.catalog_ui.playlist_segment_menu = None;
                this.notify_ui(cx);
            }))
            .on_click(model_listener(ctx.model, |this, _, w, cx| {
                if this.catalog_ui.playlist_segment_menu.is_none()
                    && this.text_inputs.active_form_key()
                        == Some(crate::ui::state::PLAYLIST_EPISODE)
                {
                    this.clear_form_key_here(w, cx);
                    this.focus.focus(w, cx);
                }
            }))
            .child(input)
            .children(options);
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
    let label: SharedString = episode_number(r.title)
        .map_or_else(|| (six + 1).to_string(), |n| n.to_string())
        .into();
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
    let menu_key = key.clone();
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
        .when(guard.is_none(), |row| {
            row.on_mouse_down(
                MouseButton::Right,
                model_listener(ctx.model, move |this, ev: &MouseDownEvent, w, cx| {
                    if this.app.playlist_view().matches_row(&menu_key) {
                        this.open_context_menu_at(
                            ev.position,
                            ContextTarget::Playlist(menu_key.clone()),
                            w,
                            cx,
                        );
                    }
                }),
            )
        })
        .on_click(model_listener(ctx.model, move |this, _, _, cx| {
            if guard.as_ref().is_none_or(|check| check(this)) {
                this.activate_playlist_row(&key, PlaylistEdit::Play, cx);
            }
        }))
        .into_any_element()
}

fn render_row(ctx: &PlaylistRowCtx<'_>, ix: usize, row: PlaylistVirtualRow) -> AnyElement {
    let t = ctx.t;
    let kb_focus = ctx
        .m
        .catalog_ui
        .sidebar_kb_active
        .then(|| ctx.m.focused_playlist_target(ctx.view))
        .flatten();
    let cell_h = (ctx.row_h - 6.).max(20.);
    match row {
        PlaylistVirtualRow::Section(section, count) => render_section_row(ctx, section, count),
        PlaylistVirtualRow::NowPlaying => base_row(("pl-now", ix), ctx.row_h)
            .relative()
            .children(playing_progress(ctx.m, t))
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
            .when(ctx.guard.is_none(), |row| {
                let generation = ctx.m.playback().load_generation();
                row.on_mouse_down(
                    MouseButton::Right,
                    model_listener(ctx.model, move |this, ev: &MouseDownEvent, w, cx| {
                        if this.playback().load_generation() != generation {
                            return;
                        }
                        let Some(uri) = this.app.current_favorite_target() else {
                            return;
                        };
                        let view = this.playback_view();
                        let (Some(title), Some(kind)) = (view.playlist_now_title(), view.kind())
                        else {
                            return;
                        };
                        let target = ContextTarget::Media {
                            uri,
                            catalog_row: None,
                            title,
                            kind: Some(kind),
                            folder_id: None,
                        };
                        this.open_context_menu_at(ev.position, target, w, cx);
                    }),
                )
            })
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
    if !m.catalog_ui.sidebar_kb_active {
        return None;
    }
    let PlaylistFocusTarget::Queue(qix) = m.focused_playlist_target(view)? else {
        return None;
    };
    let item = view.queue_item_by_index(qix)?;
    let selected_key = view.row_key(PlaylistVirtualRow::Queue { queue_index: qix })?;
    let loc = m.ui_locale();
    let count = m.catalog_ui.playlist_selection.queue.len();
    let multi = count > 1;
    let (preview, loading) = match &item.uri {
        MediaUri::Local(path)
            if !multi
                && matches!(item.kind, Kind::Video | Kind::Photo)
                && !iris_core::library::is_slow_network_path(path) =>
        {
            (
                m.cached_playlist_first_frame(path),
                m.is_playlist_first_frame_loading(path),
            )
        }
        MediaUri::Plugin { .. } if !multi => (m.plugin_queue_cover(&item.uri), false),
        _ => (None, false),
    };
    let frame_h = if compact_header {
        PREVIEW_FRAME_H_COMPACT
    } else {
        PREVIEW_FRAME_H_REGULAR
    };
    let title = if multi {
        match loc {
            UiLocale::ZhHans => format!("已选 {count} 项"),
            UiLocale::En => format!("{count} selected"),
        }
    } else {
        item.title.clone()
    };
    let action = if multi {
        loc.pick("移出队列", "Remove from Queue")
    } else {
        loc.pick("播放", "Play")
    };
    let selection = m.catalog_ui.playlist_selection.queue.clone();
    Some(
        vstack(SPACE_XS)
            .id("pl-preview-card")
            .flex_none()
            .w_full()
            .border_t_1()
            .border_color(t.line)
            .p(px(ROW_PAD_X))
            .when_some(preview, |d, img| {
                d.child(
                    gpui::img(img)
                        .w_full()
                        .h(px(frame_h))
                        .object_fit(gpui::ObjectFit::Contain),
                )
            })
            .child(
                hstack(SPACE_XS)
                    .w_full()
                    .when(!multi, |d| {
                        d.child(icon(kind_glyph(item.kind), IconSize::Sm, t.text_dim, t))
                    })
                    .when(loading, |d| d.child(div().size(px(12.)).bg(t.hover)))
                    .child(
                        ellipsis_text(title)
                            .text_size(t.text_sm)
                            .text_color(t.text)
                            .flex_1(),
                    )
                    .child(
                        Button::text(
                            stable_element_id("pl-preview-action", &selected_key),
                            action,
                            ButtonVariant::Secondary,
                            ButtonSize::Sm,
                            t,
                        )
                        .on_click(model_listener(
                            model,
                            move |this, _, w, cx| {
                                if this.catalog_ui.playlist_selection.focus() != Some(&selected_key)
                                    || this.catalog_ui.playlist_selection.queue != selection
                                {
                                    return;
                                }
                                if multi {
                                    this.remove_playlist_queue_row(
                                        &selected_key,
                                        true,
                                        Some(w),
                                        cx,
                                    );
                                } else {
                                    this.activate_playlist_row(
                                        &selected_key,
                                        PlaylistEdit::Play,
                                        cx,
                                    );
                                }
                            },
                        )),
                    ),
            )
            .into_any_element(),
    )
}

pub(in crate::ui) fn playlist_options(model: &Entity<WindowShell>, cx: &App) -> Div {
    use super::menu::item;
    let m = model.read(cx);
    let loc = m.ui_locale();
    let t = ThemeTokens::of(cx);
    let view = m.app.playlist_view();
    let revision = m.catalog().queue().revision();
    let mut options = vstack(0.)
        .child(
            item("pl-q-add", loc.pick("添加文件", "Add Files"), t)
                .on_click(model_listener(model, |s, _, w, cx| {
                    s.prompt_append_queue(w, cx)
                })),
        )
        .child(
            item(
                "pl-q-import",
                loc.pick("导入播放列表", "Import Playlist"),
                t,
            )
            .on_click(model_listener(model, |s, _, w, cx| {
                s.prompt_import_playlist(w, cx)
            })),
        )
        .child(
            item(
                "pl-q-export",
                loc.pick("导出播放列表", "Export Playlist"),
                t,
            )
            .disabled(view.queue_is_empty())
            .on_click(model_listener(model, |s, _, w, cx| {
                s.prompt_export_playlist(w, cx)
            })),
        );
    if let Some(pid) = view.action_plugin() {
        for action in plugin_action_buttons(&m.plugins().window().commands(), pid) {
            let pid = pid.to_owned();
            let id = stable_element_id("pl-action", (&pid, &action.command_id));
            options = options.child(item(id, action.label, t).on_click(model_listener(
                model,
                move |this, _, w, cx| {
                    if this.app.playlist_view().action_plugin() == Some(pid.as_str()) {
                        this.invoke_plugin_command(&pid, &action.command_id, w, cx);
                    }
                },
            )));
        }
    }
    options.when(!view.queue_is_empty(), |d| {
        d.child(
            item(
                ("pl-q-clear", revision),
                loc.pick("清空队列", "Clear Queue"),
                t,
            )
            .text_color(t.danger)
            .on_click(model_listener(model, move |s, _, w, cx| {
                match s.app.clear_queue_with_undo(revision) {
                    Ok(Some(token)) => {
                        s.clamp_playlist_focus();
                        s.schedule_queue_undo_expiry(token, cx);
                        s.broadcast_queue_changed_now(Some(w), cx);
                        s.notify_ui(cx);
                    }
                    Ok(None) => {}
                    Err(_) => s.queue_edit_failed(cx),
                }
            })),
        )
    })
}

#[cfg(test)]
pub(in crate::ui) mod tests {
    use super::*;
    use iris_core::catalog::QueueItem;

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

        pub(in crate::ui) fn view(&self, current: Option<&MediaUri>) -> PlaylistView<'_> {
            PlaylistView::new(&self.catalog, &self.plugins, current)
        }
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
            })
            .collect()
    }

    #[test]
    fn only_a_second_plain_click_on_the_same_single_selection_closes_preview() {
        let (rig, _) = TestPlaylistRig::new("toggle-preview", &[], None, &["one", "two"]);
        let view = rig.view(None);
        let first = PlaylistFocusTarget::Queue(0).key(&view).unwrap();
        let second = PlaylistFocusTarget::Queue(1).key(&view).unwrap();
        let mut selection = PlaylistSelection::default();
        selection.reset(Some(first.clone()));
        assert!(selection.is_only(&first));
        assert!(!selection.is_only(&second));
        selection.click(&view, second.clone(), true, false);
        assert!(!selection.is_only(&second));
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
    fn empty_and_single_item_playlists_have_no_duplicate_sections() {
        let (empty, _) = TestPlaylistRig::new("empty-playlist", &[], None, &[]);
        assert!(virtual_rows(&empty.view(None), false, PlaylistExpansion::default()).is_empty());
        let (rig, cur) = TestPlaylistRig::new("only", &["one"], Some(0), &[]);
        let view = rig.view(cur.as_ref());
        assert_eq!(
            kinds(&virtual_rows(&view, true, PlaylistExpansion::default())),
            ["sec-next", "src"]
        );
    }

    #[test]
    fn sections_follow_the_contract_order_without_marking_skipped_items_played() {
        let (rig, cur) = TestPlaylistRig::new("sections", &["a", "b", "c"], Some(1), &["q1"]);
        let view = rig.view(cur.as_ref());
        let collapsed = PlaylistExpansion {
            upcoming: false,
            played: false,
        };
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
            ["sec-now", "now", "sec-queue", "q", "sec-next", "src"]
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
        // 1. Standard list mode: Queue rows + source slots after the anchor.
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
        // Pre-anchor indices clamp to the first upcoming row, out-of-bounds indices clamp to `len - 1`.
        assert_eq!(
            clamp_playlist_focus(&list_view, Some(PlaylistFocusTarget::Source(0)), true),
            Some(PlaylistFocusTarget::Source(2))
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
            Some(PlaylistFocusTarget::Source(4))
        );
        assert_eq!(
            step_playlist_focus(
                &grid_view,
                Some(PlaylistFocusTarget::Source(4)),
                PlaylistNavKey::Right,
                true,
            ),
            Some(PlaylistFocusTarget::Source(5))
        );
        assert_eq!(
            step_playlist_focus(
                &grid_view,
                Some(PlaylistFocusTarget::Source(9)),
                PlaylistNavKey::Right,
                true,
            ),
            Some(PlaylistFocusTarget::Source(10))
        );
        // With queue present, Left from cell 4 and Right from last cell wrap through Queue(0).
        assert_eq!(
            step_playlist_focus(
                &grid_view,
                Some(PlaylistFocusTarget::Source(4)),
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
                Some(PlaylistFocusTarget::Source(4)),
                PlaylistNavKey::Down,
                true,
            ),
            Some(PlaylistFocusTarget::Source(10))
        );
        // The final segment starts at 30.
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
                Some(PlaylistFocusTarget::Source(6)),
                PlaylistNavKey::Up,
                true,
            ),
            Some(PlaylistFocusTarget::Queue(0))
        );
        assert_eq!(
            step_playlist_focus(
                &grid_view,
                Some(PlaylistFocusTarget::Source(11)),
                PlaylistNavKey::Up,
                true,
            ),
            Some(PlaylistFocusTarget::Source(5))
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
    fn horizontal_source_rows_map_back_to_original_indices_without_pairing_headers() {
        for n in 0..8 {
            let lines = PlaylistLines { pairs: 3..3 + n };
            let len = 3 + n + 2;
            assert_eq!(lines.line(len), 5 + n.div_ceil(2));
            let flat = (0..lines.line(len))
                .flat_map(|line| lines.cells(line))
                .collect::<Vec<_>>();
            assert_eq!(flat, (0..len).collect::<Vec<_>>());
            for index in 0..len {
                let row = lines.cells(lines.line(index));
                assert!(row.contains(&index));
                if !lines.pairs.contains(&index) {
                    assert_eq!(row.len(), 1);
                }
            }
        }
    }

    #[test]
    fn compact_header_uses_28px_playlist_rows() {
        assert_eq!(playlist_row_height(true), 28.);
        assert_eq!(playlist_row_height(false), 36.);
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
