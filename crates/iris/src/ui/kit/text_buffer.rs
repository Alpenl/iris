//! UTF-8 / UTF-16 text buffer (`TextInputState`) and
//! form/modal field store and input sessions (`TextInputBuffers`).

pub(in crate::ui) mod markdown;
use std::cell::{Cell, OnceCell, RefCell};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ops::Range;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

use super::text_field::{ActiveTextLayout, TextFieldDrag};
use iris_api::{PluginModal, Widget};
use unicode_segmentation::UnicodeSegmentation;

pub(super) const MAX_UNDO_SNAPSHOTS: usize = 32;
const HORIZONTAL_SCROLL_LOOKAHEAD: f32 = 16.0;

#[derive(Clone, Debug, PartialEq, Eq)]
struct UndoSnapshot {
    content: String,
    selected_range: Range<usize>,
    selection_reversed: bool,
}

#[derive(Clone, Copy, PartialEq)]
pub(in crate::ui) struct SelectionAnchor {
    pub center: f32,
    pub top: f32,
    pub bottom: f32,
    pub width: f32,
    pub height: f32,
}

#[derive(Default)]
pub(in crate::ui) struct AreaScroll {
    #[cfg(any(debug_assertions, feature = "devtools"))]
    pub bounds: Cell<[f32; 4]>,
    #[cfg(any(debug_assertions, feature = "devtools"))]
    pub layouts: Cell<u64>,
    #[cfg(any(debug_assertions, feature = "devtools"))]
    pub paints: Cell<u64>,
    #[cfg(any(debug_assertions, feature = "devtools"))]
    pub painted_revision: Cell<u64>,
    pub y: Cell<f32>,
    pub max: Cell<f32>,
    pub caret: Cell<Option<usize>>,
    pub reveal: Cell<bool>,
    pub anchor: Cell<Option<SelectionAnchor>>,
    pub image_rect: Cell<Option<gpui::Bounds<gpui::Pixels>>>,
}

#[derive(Clone)]
pub(in crate::ui) struct AreaState {
    pub markdown: bool,
    pub searching: bool,
    pub zoom: i8,
    pub typewriter: bool,
    pub paragraph_focus: bool,
    pub time_links: bool,
    pub attachments: Option<std::path::PathBuf>,
    pub source_mode: bool,
    pub crop: Option<(usize, markdown::Crop)>,
    pub slash_index: usize,
    pub read_only: bool,
    pub limit: usize,
    pub overflow: bool,
    pub instance_id: u64,
    pub revision: u64,
    pub scroll: Rc<AreaScroll>,
}
// A revision is a local edit identity, including for undo and a recreated field.
// It is never derived from the (potentially sensitive) text.
fn fresh_revision() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

const MAX_DRAFT_BYTES: usize = iris_api::v2::MESSAGE_LIMIT;
const MAX_DRAFT_FIELDS: usize = 32;

#[derive(Clone)]
pub(in crate::ui) struct Draft {
    pub(in crate::ui) revision: u64,
    pub(in crate::ui) dirty: bool,
    pub(in crate::ui) oversized: bool,
    pub(in crate::ui) upstream: bool,
    pub(in crate::ui) goal_x: Option<f32>,
    pub(in crate::ui) reveal_caret: Rc<Cell<bool>>,
}

impl Draft {
    fn new() -> Self {
        Self {
            revision: fresh_revision(),
            dirty: false,
            oversized: false,
            upstream: false,
            goal_x: None,
            reveal_caret: Rc::new(Cell::new(true)),
        }
    }

    fn moved(&mut self) {
        self.upstream = false;
        self.goal_x = None;
        self.reveal_caret.set(true);
    }
}

fn multiline_text(text: &str, limit: usize) -> String {
    let mut output = String::with_capacity(text.len().min(limit));
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\r' {
            if chars.peek() == Some(&'\n') {
                chars.next();
            }
            output.push('\n');
        } else if !ch.is_control() || ch == '\n' || ch == '\t' {
            output.push(ch);
        }
        if output.len() > limit {
            break;
        }
    }
    output
}

fn first_non_ascii(s: &str) -> usize {
    s.bytes().position(|b| !b.is_ascii()).unwrap_or(s.len())
}

pub(in crate::ui) struct TextInputState {
    projection: OnceCell<Rc<markdown::Projection>>,
    pub(in crate::ui) area: Option<AreaState>,
    content: String,
    ascii_prefix_len: usize,
    pub(in crate::ui) selected_range: Range<usize>,
    pub(in crate::ui) selection_reversed: bool,
    pub(in crate::ui) marked_range: Option<Range<usize>>,
    // A plugin can refresh a field spec while its edit buffer is still alive.
    // Once classified as secret, retained text must never become readable on refresh.
    secret: Cell<bool>,
    undo_stack: Vec<UndoSnapshot>,
    redo_stack: Vec<UndoSnapshot>,
    scroll_offset: Rc<Cell<f32>>,
    pub(in crate::ui) draft: Option<Draft>,
}

impl Default for TextInputState {
    fn default() -> Self {
        Self {
            projection: Default::default(),
            content: String::new(),
            ascii_prefix_len: 0,
            selected_range: 0..0,
            selection_reversed: false,
            marked_range: None,
            area: None,
            secret: Cell::new(false),
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            scroll_offset: Rc::new(Cell::new(0.0)),
            draft: None,
        }
    }
}

impl Clone for TextInputState {
    fn clone(&self) -> Self {
        Self {
            projection: Default::default(),
            content: self.content.clone(),
            ascii_prefix_len: self.ascii_prefix_len,
            selected_range: self.selected_range.clone(),
            selection_reversed: self.selection_reversed,
            marked_range: self.marked_range.clone(),
            area: self.area.clone(),
            secret: Cell::new(self.secret.get()),
            undo_stack: self.undo_stack.clone(),
            redo_stack: self.redo_stack.clone(),
            scroll_offset: Rc::new(Cell::new(self.scroll_offset.get())),
            draft: self.draft.as_ref().map(|draft| Draft {
                reveal_caret: Rc::new(Cell::new(draft.reveal_caret.get())),
                ..draft.clone()
            }),
        }
    }
}

/// Computes the next horizontal scroll offset for a single-line text input with ~16px
/// lookahead margin, clamping cleanly when text shrinks and keeping Select All stable.
pub(super) fn compute_scroll_x(
    prev_scroll: f32,
    caret_x: f32,
    line_width: f32,
    viewport_width: f32,
    caret_w: f32,
    all_selected: bool,
) -> f32 {
    if !viewport_width.is_finite() || viewport_width <= 0.0 {
        return 0.0;
    }
    let max_scroll = (line_width + caret_w - viewport_width).max(0.0);
    if max_scroll <= 0.0 {
        return 0.0;
    }
    let mut scroll = if prev_scroll.is_finite() {
        prev_scroll.clamp(0.0, max_scroll)
    } else {
        0.0
    };
    if all_selected {
        return scroll;
    }
    let lookahead = HORIZONTAL_SCROLL_LOOKAHEAD.min((viewport_width * 0.25).max(0.0));
    let right_limit = scroll + viewport_width - lookahead;
    let left_limit = scroll + lookahead;
    if caret_x + caret_w > right_limit {
        scroll = (caret_x + caret_w + lookahead - viewport_width).clamp(0.0, max_scroll);
    } else if caret_x < left_limit {
        scroll = (caret_x - lookahead).clamp(0.0, max_scroll);
    }
    scroll
}

impl TextInputState {
    pub(in crate::ui) fn with_text(s: impl Into<String>) -> Self {
        let mut content = s.into();
        content.retain(|c| !c.is_control());
        let len = content.len();
        let ascii_prefix_len = first_non_ascii(&content);
        Self {
            content,
            ascii_prefix_len,
            projection: Default::default(),
            selected_range: len..len,
            selection_reversed: false,
            marked_range: None,
            area: None,
            secret: Cell::new(false),
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            scroll_offset: Rc::new(Cell::new(0.0)),
            draft: None,
        }
    }

    pub(in crate::ui) fn multiline(initial: &str) -> Self {
        let content = multiline_text(initial, MAX_DRAFT_BYTES);
        let len = content.len();
        let ascii_prefix_len = first_non_ascii(&content);
        Self {
            content,
            ascii_prefix_len,
            selected_range: len..len,
            draft: Some(Draft::new()),
            ..Self::default()
        }
    }

    fn splice_content(&mut self, range: Range<usize>, new_text: &str) {
        let old_prefix = self.ascii_prefix_len;
        self.content.replace_range(range.clone(), new_text);
        if old_prefix >= range.start {
            if let Some(rel) = new_text.bytes().position(|b| !b.is_ascii()) {
                self.ascii_prefix_len = range.start + rel;
            } else if old_prefix > range.end {
                self.ascii_prefix_len = old_prefix - range.len() + new_text.len();
            } else {
                let resume = range.start + new_text.len();
                self.ascii_prefix_len = resume + first_non_ascii(&self.content[resume..]);
            }
        }
    }

    /// Whether a multi-line field may hold `len` bytes after an edit.
    fn permits(&mut self, len: usize) -> bool {
        if let Some(area) = &mut self.area {
            area.overflow = len > area.limit;
            return !area.read_only && !area.overflow && area.revision < u64::MAX;
        }
        if let Some(draft) = &mut self.draft {
            draft.oversized = len > MAX_DRAFT_BYTES;
            return !draft.oversized;
        }
        true
    }

    fn accept_edit(&mut self, range: Range<usize>, replacement: &str) -> bool {
        if !self.permits(self.content.len() - range.len() + replacement.len()) {
            return false;
        }
        if self.content[range] != *replacement {
            self.draft_changed();
        }
        true
    }

    fn draft_changed(&mut self) {
        if let Some(draft) = &mut self.draft {
            draft.dirty = true;
            draft.revision = fresh_revision();
            draft.oversized = false;
            draft.moved();
        }
    }

    pub(in crate::ui) fn document(content: String, read_only: bool, limit: usize) -> Self {
        let end = content.len();
        let ascii_prefix_len = first_non_ascii(&content);
        Self {
            content,
            ascii_prefix_len,
            selected_range: end..end,
            area: Some(AreaState {
                markdown: false,
                searching: false,
                zoom: 0,
                typewriter: false,
                paragraph_focus: false,
                time_links: false,
                attachments: None,
                source_mode: false,
                crop: None,
                slash_index: 0,
                read_only,
                limit,
                instance_id: fresh_revision(),
                revision: 0,
                overflow: false,
                scroll: Default::default(),
            }),
            ..Self::default()
        }
    }
    /// Multi-line fields keep line breaks and tabs. A single-line paste turns
    /// line breaks into spaces.
    pub(in crate::ui) fn normalize(&self, text: &str) -> String {
        if let Some(limit) = self.multiline_limit() {
            return multiline_text(text, limit);
        }
        text.chars()
            .map(|c| if matches!(c, '\r' | '\n') { ' ' } else { c })
            .filter(|c| !c.is_control())
            .collect()
    }
    fn multiline_limit(&self) -> Option<usize> {
        match (&self.area, &self.draft) {
            (Some(area), _) => Some(area.limit),
            (None, Some(_)) => Some(MAX_DRAFT_BYTES),
            (None, None) => None,
        }
    }
    fn document_changed(&mut self) {
        if let Some(area) = &mut self.area {
            area.crop = None;
            area.slash_index = 0;
            area.revision = area.revision.saturating_add(1);
            area.scroll.reveal.set(true);
            self.trim_history(2 * 1024 * 1024);
        }
    }
    pub(in crate::ui) fn trim_history(&mut self, budget: usize) {
        let mut used = self
            .undo_stack
            .iter()
            .chain(&self.redo_stack)
            .map(|s| s.content.len())
            .sum::<usize>();
        while used > budget {
            let stack = if self.undo_stack.len() > usize::from(self.marked_range.is_some()) {
                &mut self.undo_stack
            } else {
                &mut self.redo_stack
            };
            if stack.is_empty() {
                break;
            }
            used -= stack.remove(0).content.len();
        }
    }
    pub(in crate::ui) fn finish_composition(&mut self) {
        if self.marked_range.take().is_some()
            && self
                .undo_stack
                .last()
                .is_none_or(|original| original.content != self.content)
        {
            self.document_changed();
        }
    }
    pub(in crate::ui) fn apply_output(&mut self, range: Range<usize>, text: &str, follow: bool) {
        let start = range.start;
        let end = range.end;
        let map = |pos: usize| {
            if pos <= start {
                pos
            } else if pos < end {
                start + text.len()
            } else {
                pos - (end - start) + text.len()
            }
        };
        self.selected_range = map(self.selected_range.start)..map(self.selected_range.end);
        self.projection.take();
        self.splice_content(range, text);
        if let Some(a) = &mut self.area {
            a.revision += 1;
            if follow
                && self.selected_range.is_empty()
                && a.scroll.y.get() >= a.scroll.max.get() - 1.
            {
                a.scroll.y.set(f32::MAX);
            }
        }
    }
    pub(in crate::ui) fn is_secret(&self) -> bool {
        self.secret.get()
    }

    pub(in crate::ui) fn mark_secret(&self) {
        self.secret.set(true);
    }

    pub(super) fn scroll_offset_cell(&self) -> Rc<Cell<f32>> {
        self.scroll_offset.clone()
    }

    fn snapshot(&self) -> UndoSnapshot {
        UndoSnapshot {
            content: self.content.clone(),
            selected_range: self.clamped_range(self.selected_range.clone()),
            selection_reversed: self.selection_reversed,
        }
    }

    fn push_undo(&mut self) {
        if self.secret.get() {
            self.undo_stack.clear();
            self.redo_stack.clear();
            return;
        }
        let snap = self.snapshot();
        if self.undo_stack.last() != Some(&snap) {
            if self.undo_stack.len() >= MAX_UNDO_SNAPSHOTS {
                self.undo_stack.remove(0);
            }
            self.undo_stack.push(snap);
        }
        self.redo_stack.clear();
    }

    fn step_history(&mut self, undo: bool) -> bool {
        if self.secret.get() {
            self.undo_stack.clear();
            self.redo_stack.clear();
            return false;
        }
        let source = if undo {
            &self.undo_stack
        } else {
            &self.redo_stack
        };
        if source.last().is_some_and(|s| {
            self.area
                .as_ref()
                .is_some_and(|a| a.read_only || s.content.len() > a.limit)
        }) {
            return false;
        }
        let cur = self.snapshot();
        let (source, dest) = if undo {
            (&mut self.undo_stack, &mut self.redo_stack)
        } else {
            (&mut self.redo_stack, &mut self.undo_stack)
        };
        let Some(entry) = source.pop() else {
            return false;
        };
        if dest.len() >= MAX_UNDO_SNAPSHOTS {
            dest.remove(0);
        }
        dest.push(cur);
        self.projection.take();
        self.draft_changed();
        self.ascii_prefix_len = first_non_ascii(&entry.content);
        self.content = entry.content;
        self.document_changed();
        self.selected_range = self.clamped_range(entry.selected_range);
        self.selection_reversed = entry.selection_reversed;
        self.marked_range = None;
        true
    }

    pub(in crate::ui) fn undo(&mut self) -> bool {
        self.step_history(true)
    }

    pub(in crate::ui) fn redo(&mut self) -> bool {
        self.step_history(false)
    }

    fn unsaved_revision(&self) -> Option<u64> {
        self.draft
            .as_ref()
            .filter(|d| d.dirty && !self.is_empty())
            .map(|d| d.revision)
    }

    pub(in crate::ui) fn is_empty(&self) -> bool {
        self.content.is_empty()
    }

    pub(in crate::ui) fn text(&self) -> &str {
        &self.content
    }

    pub(in crate::ui) fn clear(&mut self) {
        if !self.accept_edit(0..self.content.len(), "") {
            return;
        }
        if !self.content.is_empty() {
            self.push_undo();
            self.document_changed();
        }
        self.projection.take();
        self.content.clear();
        self.ascii_prefix_len = 0;
        self.selected_range = 0..0;
        self.selection_reversed = false;
        self.marked_range = None;
        self.scroll_offset.set(0.0);
    }

    pub(in crate::ui) fn select_all(&mut self) {
        if let Some(draft) = &mut self.draft {
            draft.moved();
        }
        self.finish_composition();
        self.selected_range = 0..self.content.len();
        self.selection_reversed = false;
    }

    pub(in crate::ui) fn select_word_at_display(&mut self, display_byte: usize) {
        if let Some(draft) = &mut self.draft {
            draft.moved();
        }
        self.finish_composition();
        if self.content.is_empty() {
            self.selected_range = 0..0;
            self.selection_reversed = false;
            return;
        }
        if self.secret.get() {
            self.select_all();
            return;
        }
        if let Some(range) = self.token_at(display_byte) {
            self.selected_range = range;
            self.selection_reversed = false;
            return;
        }
        let pos = self.content_offset_from_display(display_byte);
        let len = self.content.len();
        let anchor = if pos >= len {
            self.prev_grapheme_boundary(len)
        } else if pos > 0 {
            let at_class = self.content[pos..]
                .graphemes(true)
                .next()
                .map(classify_grapheme);
            let prev_start = self.prev_grapheme_boundary(pos);
            let prev_class = self.content[prev_start..pos]
                .graphemes(true)
                .next()
                .map(classify_grapheme);
            if at_class == Some(GraphemeClass::Whitespace)
                && prev_class == Some(GraphemeClass::Word)
            {
                prev_start
            } else {
                pos
            }
        } else {
            0
        };
        let Some(first) = self.content[anchor..].graphemes(true).next() else {
            self.selected_range = 0..0;
            self.selection_reversed = false;
            return;
        };
        let target = classify_grapheme(first);
        let mut start = anchor;
        for (idx, g) in self.content[..anchor].grapheme_indices(true).rev() {
            if classify_grapheme(g) != target {
                break;
            }
            start = idx;
        }
        let mut end = anchor + first.len();
        for (rel_idx, g) in self.content[anchor + first.len()..].grapheme_indices(true) {
            if classify_grapheme(g) != target {
                break;
            }
            end = anchor + first.len() + rel_idx + g.len();
        }
        self.selected_range = start..end;
        self.selection_reversed = false;
    }

    pub(in crate::ui) fn caret(&self) -> usize {
        let range = self.clamped_range(self.selected_range.clone());
        if self.selection_reversed {
            range.start
        } else {
            range.end
        }
    }

    fn anchor(&self) -> usize {
        let range = self.clamped_range(self.selected_range.clone());
        if self.selection_reversed {
            range.end
        } else {
            range.start
        }
    }

    fn move_to(&mut self, pos: usize, extend: bool) {
        if let Some(draft) = &mut self.draft {
            draft.moved();
        }
        let pos = self.clamped_boundary(pos);
        let previous = self.caret();
        if self.projection.get().is_some()
            && self.content[previous.min(pos)..previous.max(pos)].contains('\n')
        {
            self.projection.take();
        }
        self.finish_composition();
        if extend {
            let anchor = self.anchor();
            if pos < anchor {
                self.selected_range = pos..anchor;
                self.selection_reversed = true;
            } else {
                self.selected_range = anchor..pos;
                self.selection_reversed = false;
            }
        } else {
            self.selected_range = pos..pos;
            self.selection_reversed = false;
        }
    }

    /// Copy without a selection copies the whole field. Cut requires a selection.
    pub(in crate::ui) fn clipboard_text(&self, whole_if_unselected: bool) -> Option<&str> {
        if self.secret.get() {
            return None;
        }
        let selection = self.clamped_range(self.selected_range.clone());
        let text = if selection.is_empty() && whole_if_unselected {
            self.text()
        } else {
            &self.content[selection]
        };
        (!text.is_empty()).then_some(text)
    }

    pub(in crate::ui) fn native_text_for_range(
        &self,
        requested: Range<usize>,
        adjusted: &mut Option<Range<usize>>,
    ) -> Option<String> {
        if self.secret.get() {
            *adjusted = None;
            return None;
        }
        let range = self.range_from_utf16(&requested);
        *adjusted = Some(self.range_to_utf16(&range));
        Some(self.content[range].to_owned())
    }

    pub(in crate::ui) fn move_left(&mut self, extend: bool) {
        if !extend && !self.selected_range.is_empty() {
            self.move_to(self.selected_range.start, false);
        } else {
            let next = self.prev_grapheme_boundary(self.caret());
            self.move_to(next, extend);
        }
    }

    pub(in crate::ui) fn move_right(&mut self, extend: bool) {
        if !extend && !self.selected_range.is_empty() {
            self.move_to(self.selected_range.end, false);
        } else {
            let next = self.next_grapheme_boundary(self.caret());
            self.move_to(next, extend);
        }
    }

    pub(in crate::ui) fn move_home(&mut self, extend: bool) {
        self.move_to(0, extend);
    }

    pub(in crate::ui) fn move_end(&mut self, extend: bool) {
        let len = self.content.len();
        self.move_to(len, extend);
    }

    pub(in crate::ui) fn move_word_left(&mut self, extend: bool) {
        let base = if !extend && !self.selected_range.is_empty() {
            self.clamped_range(self.selected_range.clone()).start
        } else {
            self.caret()
        };
        let next = self.prev_word_boundary(base);
        self.move_to(next, extend);
    }

    pub(in crate::ui) fn move_word_right(&mut self, extend: bool) {
        let base = if !extend && !self.selected_range.is_empty() {
            self.clamped_range(self.selected_range.clone()).end
        } else {
            self.caret()
        };
        let next = self.next_word_boundary(base);
        self.move_to(next, extend);
    }

    pub(in crate::ui) fn backspace(&mut self) {
        if self.delete_pair() {
            return;
        }
        if self.selected_range == (0..0) {
            return;
        }
        let r = if !self.selected_range.is_empty() {
            self.clamped_range(self.selected_range.clone())
        } else {
            let pos = self.selected_range.start;
            self.prev_grapheme_boundary(pos)..pos
        };
        self.replace_utf8(r, "");
    }

    pub(in crate::ui) fn delete_forward(&mut self) {
        let r = if !self.selected_range.is_empty() {
            self.clamped_range(self.selected_range.clone())
        } else {
            let pos = self.clamped_boundary(self.selected_range.end);
            if pos >= self.content.len() {
                return;
            }
            pos..self.next_grapheme_boundary(pos)
        };
        self.replace_utf8(r, "");
    }

    pub(in crate::ui) fn delete_word_back(&mut self) {
        let r = if !self.selected_range.is_empty() {
            self.clamped_range(self.selected_range.clone())
        } else {
            let pos = self.caret();
            let start = self.prev_word_boundary(pos);
            if start == pos {
                return;
            }
            start..pos
        };
        self.replace_utf8(r, "");
    }

    pub(in crate::ui) fn delete_word_forward(&mut self) {
        let r = if !self.selected_range.is_empty() {
            self.clamped_range(self.selected_range.clone())
        } else {
            let pos = self.caret();
            let end = self.next_word_boundary(pos);
            if end == pos {
                return;
            }
            pos..end
        };
        self.replace_utf8(r, "");
    }

    pub(in crate::ui) fn delete_to_start(&mut self) {
        let range = if self.selected_range.is_empty() {
            let pos = self.caret();
            let start = self.content[..pos].rfind('\n').map_or(0, |index| index + 1);
            start..pos
        } else {
            self.clamped_range(self.selected_range.clone())
        };
        if !range.is_empty() {
            self.replace_utf8(range, "");
        }
    }

    pub(in crate::ui) fn insert_paste(&mut self, raw: &str) {
        let clean = self.normalize(raw);
        self.replace_utf8(self.clamped_range(self.selected_range.clone()), &clean);
    }

    fn replace_utf8(&mut self, range: Range<usize>, new_text: &str) {
        let range = self.clamped_range(range);
        if !self.accept_edit(range.clone(), new_text) {
            return;
        }
        if self.content[range.clone()] != *new_text {
            self.push_undo();
            self.document_changed();
        }
        let pos = range.start + new_text.len();
        self.projection.take();
        self.splice_content(range, new_text);
        self.selected_range = pos..pos;
        self.selection_reversed = false;
        self.marked_range = None;
    }

    /// Plain display text without any synthetic cursor glyph; the caret and selection
    /// highlight are painted independently from `ShapedLine` metrics.
    pub(super) fn display_text(&self) -> String {
        if self.secret.get() {
            "•".repeat(self.content.graphemes(true).count())
        } else {
            self.projection()
                .map_or_else(|| self.content.clone(), |v| v.shown.clone())
        }
    }

    pub(super) fn slice_display(&self, display_range: &Range<usize>) -> Option<String> {
        if self.secret.get() {
            return None;
        }
        let text = self
            .projection()
            .map_or(self.content.as_str(), |v| v.shown.as_str());
        text.get(display_range.clone()).map(str::to_owned)
    }

    pub(super) fn display_offset(&self, content_byte: usize) -> usize {
        let cursor = self.clamped_boundary(content_byte);
        if self.secret.get() {
            self.content
                .grapheme_indices(true)
                .take_while(|(offset, segment)| offset + segment.len() <= cursor)
                .count()
                * '•'.len_utf8()
        } else {
            self.projection().map_or(cursor, |v| v.display(cursor))
        }
    }

    pub(in crate::ui) fn display_range(&self, content_range: &Range<usize>) -> Range<usize> {
        let range = self.clamped_range(content_range.clone());
        self.display_offset(range.start)..self.display_offset(range.end)
    }

    pub(in crate::ui) fn display_caret_index(&self) -> usize {
        self.display_offset(self.caret())
    }

    /// Maps a UTF-8 byte index in [`Self::display_text`] back to a grapheme boundary
    /// in `self.content`.
    pub(in crate::ui) fn content_offset_from_display(&self, display_byte: usize) -> usize {
        if self.secret.get() {
            let mask_len = '•'.len_utf8();
            let target_grapheme = display_byte.saturating_add(mask_len / 2) / mask_len;
            self.content
                .grapheme_indices(true)
                .nth(target_grapheme)
                .map_or(self.content.len(), |(idx, _)| idx)
        } else {
            let clamped = self.clamped_boundary(
                self.projection()
                    .map_or(display_byte, |v| v.source(display_byte)),
            );
            let len = self.content.len();
            if clamped == 0 || clamped == len {
                return clamped;
            }
            let raw_prev = self.grapheme_start_containing(clamped);
            if raw_prev == clamped {
                return clamped;
            }
            let prev = self.snap_boundary(raw_prev, false);
            let raw_next = self.content[raw_prev..]
                .graphemes(true)
                .next()
                .map_or(len, |g| raw_prev + g.len());
            let next = self.snap_boundary(raw_next, true);
            if clamped.saturating_sub(prev) <= next.saturating_sub(clamped) {
                prev
            } else {
                next
            }
        }
    }

    pub(in crate::ui) fn set_cursor_from_display(&mut self, display_byte: usize, extend: bool) {
        let pos = self.content_offset_from_display(display_byte);
        self.move_to(pos, extend);
    }

    pub(in crate::ui) fn offset_to_utf16(&self, utf8_offset: usize) -> usize {
        let target = utf8_offset.min(self.content.len());
        if target <= self.ascii_prefix_len {
            return target;
        }
        let mut u16_off = self.ascii_prefix_len;
        let mut u8_cnt = self.ascii_prefix_len;
        for ch in self.content[self.ascii_prefix_len..].chars() {
            if u8_cnt >= target {
                break;
            }
            u8_cnt += ch.len_utf8();
            u16_off += ch.len_utf16();
        }
        u16_off
    }

    pub(in crate::ui) fn range_to_utf16(&self, r: &Range<usize>) -> Range<usize> {
        let len = self.content.len();
        let start_target = r.start.min(len);
        let end_target = r.end.min(len);
        if start_target.max(end_target) <= self.ascii_prefix_len {
            return start_target..end_target;
        }
        if end_target < start_target {
            return self.offset_to_utf16(r.start)..self.offset_to_utf16(r.end);
        }
        let base = start_target.min(self.ascii_prefix_len);
        let mut u8_cnt = base;
        let mut u16_off = base;
        let mut chars = self.content[base..].chars();
        while u8_cnt < start_target {
            let Some(ch) = chars.next() else { break };
            u8_cnt += ch.len_utf8();
            u16_off += ch.len_utf16();
        }
        let u16_start = u16_off;
        while u8_cnt < end_target {
            let Some(ch) = chars.next() else { break };
            u8_cnt += ch.len_utf8();
            u16_off += ch.len_utf16();
        }
        u16_start..u16_off
    }

    pub(in crate::ui) fn range_from_utf16(&self, r: &Range<usize>) -> Range<usize> {
        let u16_start = r.start;
        let u16_end = r.end.max(u16_start);
        let len = self.content.len();
        if self.ascii_prefix_len == len {
            return u16_start.min(len)..u16_end.min(len);
        }
        if u16_end <= self.ascii_prefix_len {
            return u16_start..u16_end;
        }
        let base = u16_start.min(self.ascii_prefix_len);
        let mut utf8 = base;
        let mut u16_acc = base;
        let mut chars = self.content[base..].chars();
        while u16_acc < u16_start {
            let Some(ch) = chars.next() else {
                return len..len;
            };
            u16_acc += ch.len_utf16();
            utf8 += ch.len_utf8();
        }
        let utf8_start = utf8;
        while u16_acc < u16_end {
            let Some(ch) = chars.next() else {
                return utf8_start..len;
            };
            u16_acc += ch.len_utf16();
            utf8 += ch.len_utf8();
        }
        utf8_start..utf8
    }

    pub(in crate::ui) fn replace_utf16(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
    ) {
        let was_marked = self.marked_range.is_some();
        let range = self.clamped_range(
            range_utf16
                .map(|r| self.range_from_utf16(&r))
                .or_else(|| self.marked_range.clone())
                .unwrap_or_else(|| self.selected_range.clone()),
        );
        let clean = self.normalize(new_text);
        let new_text = clean.as_str();
        if !self.accept_edit(range.clone(), new_text) {
            return;
        }
        let changed = !was_marked && self.content[range.clone()] != *new_text;
        if changed {
            self.push_undo();
        }
        let pos = range.start + new_text.len();
        self.projection.take();
        self.splice_content(range, new_text);
        self.selected_range = pos..pos;
        self.selection_reversed = false;
        self.marked_range = None;
        if changed
            || (was_marked
                && self
                    .undo_stack
                    .last()
                    .is_none_or(|s| s.content != self.content))
        {
            self.document_changed();
        }
        if was_marked
            && self
                .undo_stack
                .last()
                .is_some_and(|s| s.content == self.content)
        {
            self.undo_stack.pop();
        }
    }

    pub(in crate::ui) fn replace_and_mark_utf16(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        new_selected_utf16: Option<Range<usize>>,
    ) {
        let was_marked = self.marked_range.is_some();
        let range = self.clamped_range(
            range_utf16
                .map(|r| self.range_from_utf16(&r))
                .or_else(|| self.marked_range.clone())
                .unwrap_or_else(|| self.selected_range.clone()),
        );
        // IME selection offsets refer to the unfiltered UTF-16 composition string.
        let limit = self.multiline_limit();
        let filter = |text: &str| -> String {
            if let Some(limit) = limit {
                multiline_text(text, limit)
            } else {
                text.chars().filter(|c| !c.is_control()).collect()
            }
        };
        let filtered_offset =
            |offset| filter(&new_text[..utf16_to_utf8_in(new_text, offset)]).len();
        let clean = filter(new_text);
        if !self.accept_edit(range.clone(), &clean) {
            return;
        }
        let content_changed = !was_marked && self.content[range.clone()] != clean;
        if content_changed {
            self.push_undo();
        }
        let start = range.start;
        let end = start + clean.len();
        self.projection.take();
        self.splice_content(range, &clean);
        self.marked_range = (!clean.is_empty()).then_some(start..end);
        self.selected_range = new_selected_utf16.map_or(end..end, |r| {
            (start + filtered_offset(r.start))..(start + filtered_offset(r.end.max(r.start)))
        });
        self.selection_reversed = false;
        if self.marked_range.is_none() {
            if was_marked
                && self
                    .undo_stack
                    .last()
                    .is_some_and(|s| s.content == self.content)
            {
                self.undo_stack.pop();
            } else if was_marked || content_changed {
                self.document_changed();
            }
        }
    }

    fn clamped_boundary(&self, pos: usize) -> usize {
        let mut p = pos.min(self.content.len());
        while p > 0 && !self.content.is_char_boundary(p) {
            p -= 1;
        }
        p
    }

    fn clamped_range(&self, r: Range<usize>) -> Range<usize> {
        let s = self.clamped_boundary(r.start);
        s..self.clamped_boundary(r.end).max(s)
    }

    /// Given a valid UTF-8 char boundary `0 < clamped < len`, returns the start byte
    /// offset of the UAX #29 extended grapheme cluster containing `clamped` in $O(1)$.
    fn grapheme_start_containing(&self, clamped: usize) -> usize {
        let next_char = clamped
            + self.content[clamped..]
                .chars()
                .next()
                .map_or(0, char::len_utf8);
        self.content[..next_char]
            .grapheme_indices(true)
            .next_back()
            .map_or(0, |(i, _)| i)
    }

    fn prev_grapheme_boundary(&self, pos: usize) -> usize {
        self.snap_boundary(self.raw_prev_grapheme_boundary(pos), false)
    }
    fn raw_prev_grapheme_boundary(&self, pos: usize) -> usize {
        let len = self.content.len();
        if pos > len {
            return len;
        }
        if pos == 0 {
            return 0;
        }
        if self.content.is_char_boundary(pos) {
            self.content[..pos]
                .grapheme_indices(true)
                .next_back()
                .map_or(0, |(i, _)| i)
        } else {
            self.grapheme_start_containing(self.clamped_boundary(pos))
        }
    }

    fn next_grapheme_boundary(&self, pos: usize) -> usize {
        self.snap_boundary(self.raw_next_grapheme_boundary(pos), true)
    }
    fn raw_next_grapheme_boundary(&self, pos: usize) -> usize {
        let len = self.content.len();
        if pos >= len {
            return len;
        }
        let clamped = self.clamped_boundary(pos);
        let start = if clamped == 0 {
            0
        } else {
            self.grapheme_start_containing(clamped)
        };
        self.content[start..]
            .graphemes(true)
            .next()
            .map_or(len, |g| start + g.len())
    }

    fn prev_word_boundary(&self, pos: usize) -> usize {
        self.snap_boundary(self.raw_prev_word_boundary(pos), false)
    }
    fn raw_prev_word_boundary(&self, pos: usize) -> usize {
        let pos = self.clamped_boundary(pos);
        if pos == 0 || self.secret.get() {
            return 0;
        }
        let mut iter = self.content[..pos]
            .grapheme_indices(true)
            .rev()
            .skip_while(|(_, g)| classify_grapheme(g) == GraphemeClass::Whitespace);
        let Some((mut start, first)) = iter.next() else {
            return 0;
        };
        let target = classify_grapheme(first);
        for (idx, g) in iter {
            if classify_grapheme(g) != target {
                break;
            }
            start = idx;
        }
        start
    }

    fn next_word_boundary(&self, pos: usize) -> usize {
        self.snap_boundary(self.raw_next_word_boundary(pos), true)
    }
    fn raw_next_word_boundary(&self, pos: usize) -> usize {
        let pos = self.clamped_boundary(pos);
        let len = self.content.len();
        if pos >= len || self.secret.get() {
            return len;
        }
        let mut iter = self.content[pos..]
            .grapheme_indices(true)
            .skip_while(|(_, g)| classify_grapheme(g) == GraphemeClass::Whitespace);
        let Some((rel_start, first)) = iter.next() else {
            return len;
        };
        let target = classify_grapheme(first);
        let mut end = pos + rel_start + first.len();
        for (rel_idx, g) in iter {
            if classify_grapheme(g) != target {
                break;
            }
            end = pos + rel_idx + g.len();
        }
        end
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum GraphemeClass {
    Whitespace,
    Word,
    Punctuation,
}

fn classify_grapheme(g: &str) -> GraphemeClass {
    if g.chars().all(char::is_whitespace) {
        GraphemeClass::Whitespace
    } else if g.chars().any(|c| c.is_alphanumeric() || c == '_') {
        GraphemeClass::Word
    } else {
        GraphemeClass::Punctuation
    }
}

pub(in crate::ui) fn format_slider_value(value: f64, step: f64) -> String {
    if !value.is_finite() {
        return "0".into();
    }
    let s = if step.is_finite() && step.abs() > 1e-6 {
        step.abs()
    } else {
        1.0
    };
    if (s - s.round()).abs() < 1e-6 && (value - value.round()).abs() < 1e-6 {
        format!("{:.0}", value.round())
    } else if (s * 10.0 - (s * 10.0).round()).abs() < 1e-5 {
        format!("{value:.1}")
    } else {
        format!("{value:.2}")
            .trim_end_matches('0')
            .trim_end_matches('.')
            .to_string()
    }
}

/// Pure data backing [`super::text_field::TextInputHub`] so search, palette, and
/// modal form lifecycles can be unit-tested without opening a GPUI window.
#[derive(Default)]
pub(in crate::ui) struct TextInputBuffers {
    pub(in crate::ui) search_open: bool,
    pub(in crate::ui) search_input: TextInputState,
    pub(in crate::ui) palette_input: TextInputState,
    pub(in crate::ui) form_fields: HashMap<String, TextInputState>,
    active_form_key: Option<String>,
    form_window: Option<gpui::WindowId>,
    pub(in crate::ui) active_layout: Rc<RefCell<Option<ActiveTextLayout>>>,
    pub(in crate::ui) active_drag: Option<TextFieldDrag>,
    active_modal_tag: Option<(String, String)>,
    /// Monotonic counter bumped whenever the plugin modal closes or switches identity
    /// so closing and reopening the same `(plugin_id, modal_id)` resets modal scroll.
    modal_session_gen: u64,
    // Last presented order lets a replacement field inherit the hidden input's
    // position even after the values controlling visibility have changed.
    modal_input_order: Vec<String>,
    draft_owners: HashMap<String, String>,
    // Revoked drafts lose their plugin key, selection and edit history immediately.
    // Only the local save prompt can still read the unsent text.
    orphaned_drafts: Vec<(u64, String)>,
}

pub(in crate::ui) fn text_area_key(
    pid: &str,
    modal: Option<&str>,
    id: &str,
    target: &str,
) -> String {
    match modal {
        Some(mid) => format!("modal:{pid}:{mid}:area:{id}:{target}"),
        None => format!("sb:{pid}:area:{id}:{target}"),
    }
}

fn draft_owner(key: &str) -> Option<&str> {
    let (scope, rest) = key.split_once(':')?;
    let (pid, rest) = rest.split_once(':')?;
    let suffix = match scope {
        "modal" => rest.split_once(':')?.1,
        "sb" => rest,
        _ => return None,
    };
    suffix.starts_with("area:").then_some(pid)
}

impl TextInputBuffers {
    pub(in crate::ui) fn active_form_key(&self) -> Option<&str> {
        self.active_form_key.as_deref()
    }

    pub(in crate::ui) fn active_form_mut(&mut self) -> Option<&mut TextInputState> {
        self.form_fields.get_mut(self.active_form_key.as_deref()?)
    }

    pub(in crate::ui) fn form_belongs_to(&self, owner: gpui::WindowId) -> bool {
        self.form_window.is_none_or(|window| window == owner)
    }

    pub(in crate::ui) fn clear_form_in_window(&mut self, owner: gpui::WindowId) -> bool {
        self.form_window == Some(owner) && self.clear_active_form()
    }

    // A new modal may select a field before its native host takes focus.
    // All other transfers supply the receiving window's identity.
    pub(in crate::ui) fn select_form(&mut self, key: String, owner: Option<gpui::WindowId>) {
        if self.active_form_key.as_ref() == Some(&key) && self.form_window == owner {
            return;
        }
        if !self.clear_active_form() {
            self.reset_text_interaction();
        }
        self.active_form_key = Some(key);
        self.form_window = owner;
    }

    pub(in crate::ui) fn reset_text_interaction(&mut self) {
        self.active_drag = None;
        // A previously rendered canvas still holds its own Rc. A late paint
        // must not publish that layout into a reopened field with the same key.
        self.active_layout = Default::default();
    }

    pub(in crate::ui) fn take_active_form(&mut self) -> Option<String> {
        let key = self.active_form_key.take()?;
        self.form_window = None;
        self.reset_text_interaction();
        if let Some(field) = self.form_fields.get_mut(&key) {
            // Retain the visible draft and account for preedit text exactly once.
            field.finish_composition();
        }
        Some(key)
    }

    pub(in crate::ui) fn clear_active_form(&mut self) -> bool {
        self.take_active_form().is_some()
    }

    pub(in crate::ui) fn bind_text_area_owner(&mut self, pid: &str, owner: &str) {
        if !self.owns_text_area(pid, owner) {
            self.orphan_drafts(pid);
            if !owner.is_empty() {
                self.draft_owners.insert(pid.to_owned(), owner.to_owned());
            }
        }
    }

    pub(in crate::ui) fn owns_text_area(&self, pid: &str, owner: &str) -> bool {
        self.draft_owners.get(pid).is_some_and(|live| live == owner)
    }

    fn orphan_drafts(&mut self, pid: &str) {
        self.draft_owners.remove(pid);
        self.form_fields.retain(|key, state| {
            if draft_owner(key) != Some(pid) {
                return true;
            }
            if let Some(revision) = state.unsaved_revision() {
                state.ascii_prefix_len = 0;
                self.orphaned_drafts
                    .push((revision, std::mem::take(&mut state.content)));
            }
            false
        });
        if self.active_form_key.as_deref().and_then(draft_owner) == Some(pid) {
            self.clear_active_form();
        }
    }

    pub(in crate::ui) fn pending_drafts(&self) -> impl Iterator<Item = (u64, &str)> {
        self.form_fields
            .iter()
            .filter(|(key, _)| draft_owner(key).is_some())
            .filter_map(|(_, state)| Some((state.unsaved_revision()?, state.text())))
            .chain(
                self.orphaned_drafts
                    .iter()
                    .map(|(revision, text)| (*revision, text.as_str())),
            )
    }

    pub(in crate::ui) fn ensure_text_area(&mut self, key: &str, initial: &str) -> bool {
        if self.form_fields.contains_key(key) {
            return true;
        }
        if self.orphaned_drafts.len()
            + self
                .form_fields
                .values()
                .filter(|state| state.draft.is_some())
                .count()
            >= MAX_DRAFT_FIELDS
        {
            let unused = self
                .form_fields
                .iter()
                .filter(|(k, _)| Some(k.as_str()) != self.active_form_key.as_deref())
                .filter_map(|(k, v)| {
                    v.draft
                        .as_ref()
                        .filter(|d| !d.dirty || v.is_empty())
                        .map(|d| (d.revision, k.clone()))
                })
                .min();
            let Some((_, discard)) = unused else {
                return false;
            };
            self.form_fields.remove(&discard);
        }
        self.form_fields
            .insert(key.to_owned(), TextInputState::multiline(initial));
        true
    }

    pub(in crate::ui) fn confirm_text_area(
        &mut self,
        pid: &str,
        id: &str,
        draft_key: &str,
        revision: u64,
        modal_id: Option<&str>,
    ) -> bool {
        if let Some(state) = self
            .form_fields
            .get_mut(&text_area_key(pid, modal_id, id, draft_key))
            && state.draft.as_ref().is_some_and(|d| d.revision == revision)
            && state.marked_range.is_none()
        {
            *state = TextInputState::multiline("");
            return true;
        }
        false
    }

    pub(in crate::ui) fn modal_session_gen(&self) -> u64 {
        self.modal_session_gen
    }

    pub(in crate::ui) fn is_focused_given(
        &self,
        search_focused: bool,
        palette_focused: bool,
        form_focused: bool,
    ) -> bool {
        (self.search_open && search_focused)
            || palette_focused
            || (self.active_form_key.is_some() && form_focused)
    }

    pub(in crate::ui) fn clear_modal_fields(&mut self) {
        self.form_fields.retain(|k, v| {
            if !k.starts_with("modal:") {
                return true;
            }
            // Closing ends the native composition session. Keep its visible
            // text but never resurrect the former input method's marked range.
            v.finish_composition();
            v.draft.is_some()
        });
        self.active_modal_tag = None;
        self.modal_session_gen = self.modal_session_gen.wrapping_add(1);
        self.modal_input_order.clear();
        if self
            .active_form_key
            .as_deref()
            .is_some_and(|k| k.starts_with("modal:"))
        {
            self.clear_active_form();
        }
    }

    pub(in crate::ui) fn clear_plugin_sidebar_fields(&mut self, plugin_id: &str) {
        self.orphan_drafts(plugin_id);
        let prefix = format!("sb:{plugin_id}:");
        self.form_fields.retain(|k, _| !k.starts_with(&prefix));
        if self
            .active_form_key
            .as_deref()
            .is_some_and(|k| k.starts_with(&prefix))
        {
            self.clear_active_form();
        }
    }

    pub(in crate::ui) fn retain_enabled_sidebar_fields(
        &mut self,
        mut is_enabled: impl FnMut(&str) -> bool,
    ) {
        let disabled = self
            .draft_owners
            .keys()
            .filter(|pid| !is_enabled(pid))
            .cloned()
            .collect::<Vec<_>>();
        for pid in disabled {
            self.orphan_drafts(&pid);
        }
        self.form_fields.retain(|k, _| {
            if let Some(pid) = draft_owner(k) {
                return self.draft_owners.contains_key(pid);
            }
            let Some(rest) = k.strip_prefix("sb:") else {
                return true;
            };
            rest.split_once(':').is_some_and(|(pid, _)| is_enabled(pid))
        });
        if self
            .active_form_key
            .as_deref()
            .and_then(draft_owner)
            .is_some_and(|pid| !self.draft_owners.contains_key(pid))
        {
            self.clear_active_form();
        }
        if let Some(active) = self.active_form_key.as_deref()
            && let Some(rest) = active.strip_prefix("sb:")
            && !rest.split_once(':').is_some_and(|(pid, _)| is_enabled(pid))
        {
            self.clear_active_form();
        }
    }

    fn current_modal_field_values(
        &self,
        pid: &str,
        modal: &PluginModal,
    ) -> BTreeMap<String, String> {
        let mut values = BTreeMap::new();
        visit_modal_widgets(&modal.widgets, 0, None, &mut |widget| {
            let (id, fallback) = match widget {
                Widget::Document {
                    id,
                    content: iris_api::TextAreaContent::Form { value },
                    ..
                } => (id, value.clone()),
                Widget::Input { id, value, .. } => (id, value.clone()),
                Widget::Toggle { id, checked, .. } => (id, checked.to_string()),
                Widget::Select { id, selected, .. } => (id, selected.clone()),
                Widget::Slider {
                    id, value, step, ..
                } => (id, format_slider_value(*value, *step)),
                _ => return,
            };
            let key = format!("modal:{pid}:{}:{id}", modal.id);
            let val = self
                .form_fields
                .get(&key)
                .map_or(fallback, |s| s.text().to_string());
            values.insert(id.clone(), val);
        });
        values
    }

    pub(in crate::ui) fn filter_visible_modal_widgets(
        &self,
        pid: &str,
        modal: &PluginModal,
    ) -> Vec<Widget> {
        let values = self.current_modal_field_values(pid, modal);
        filter_widgets(&modal.widgets, 0, &values)
    }

    pub(in crate::ui) fn has_input(widgets: &[Widget], input_id: &str) -> bool {
        let mut found = false;
        visit_modal_widgets(widgets, 0, None, &mut |w| {
            found |= match w {
                Widget::Input { id, .. } | Widget::Document { id, .. } => id == input_id,
                Widget::TextArea { id, draft_key, .. } => {
                    input_id == format!("area:{id}:{draft_key}")
                }
                _ => false,
            };
        });
        found
    }

    pub(in crate::ui) fn modal_has_visible_input_key(
        &self,
        pid: &str,
        modal: &PluginModal,
        key: &str,
    ) -> bool {
        let Some(rest) = key.strip_prefix("modal:") else {
            return false;
        };
        let prefix = format!("{pid}:{}:", modal.id);
        let Some(input_id) = rest.strip_prefix(&prefix) else {
            return false;
        };
        let values = self.current_modal_field_values(pid, modal);
        let mut found = false;
        visit_modal_widgets(&modal.widgets, 0, Some(&values), &mut |w| {
            found |= match w {
                Widget::Input { id, .. } | Widget::Document { id, .. } => id == input_id,
                Widget::TextArea { id, draft_key, .. } => {
                    input_id == format!("area:{id}:{draft_key}")
                }
                _ => false,
            };
        });
        found
    }

    /// Returns `(form_key, top_level_scroll_child_ix)` in visual order for every visible
    /// `Widget::Input` inside `modal` (including inputs nested inside visible
    /// `Row`/`Column`/`Card` containers up to depth 4).
    pub(in crate::ui) fn modal_input_targets(
        &self,
        pid: &str,
        modal: &PluginModal,
    ) -> Vec<(String, Option<usize>)> {
        let subtitle_offset = usize::from(
            modal
                .subtitle
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty()),
        );
        let values = self.current_modal_field_values(pid, modal);
        let mut targets = Vec::new();
        let mut visible_top_wi = 0usize;
        for top_widget in &modal.widgets {
            if !widget_is_visible(top_widget, &values) {
                continue;
            }
            let scroll_ix = Some(subtitle_offset + visible_top_wi);
            visible_top_wi += 1;
            visit_modal_widgets(
                std::slice::from_ref(top_widget),
                0,
                Some(&values),
                &mut |w| {
                    let key = match w {
                        Widget::Input { id, .. } | Widget::Document { id, .. } => {
                            format!("modal:{pid}:{}:{id}", modal.id)
                        }
                        Widget::TextArea { id, draft_key, .. } => {
                            let key = text_area_key(pid, Some(&modal.id), id, draft_key);
                            if !self.form_fields.contains_key(&key) {
                                return;
                            }
                            key
                        }
                        _ => return,
                    };
                    targets.push((key, scroll_ix));
                },
            );
        }
        targets
    }

    pub(in crate::ui) fn is_current_modal(&self, pid: &str, modal: &PluginModal) -> bool {
        self.active_modal_tag
            .as_ref()
            .is_some_and(|(p, m)| p == pid && m == &modal.id)
    }

    pub(in crate::ui) fn sync_plugin_modal(
        &mut self,
        active: Option<(&str, &PluginModal)>,
    ) -> bool {
        let Some((pid, modal)) = active else {
            self.clear_modal_fields();
            return false;
        };
        let same = self.is_current_modal(pid, modal);
        if !same {
            self.clear_modal_fields();
            self.active_modal_tag = Some((pid.to_string(), modal.id.clone()));
        }
        let modal_prefix = format!("modal:{pid}:{}:", modal.id);
        let was_empty = self.active_form_key.is_none()
            && !self
                .form_fields
                .keys()
                .any(|key| key.starts_with(&modal_prefix));
        let mut live_keys = BTreeSet::new();
        let mut drafts = Vec::new();
        let form_fields = &mut self.form_fields;
        visit_modal_widgets(&modal.widgets, 0, None, &mut |w| {
            let field_key = |id: &str| format!("{modal_prefix}{id}");
            match w {
                Widget::TextArea {
                    id,
                    draft_key,
                    initial,
                    ..
                } => {
                    drafts.push((text_area_key(pid, Some(&modal.id), id, draft_key), initial));
                }
                Widget::Document {
                    id,
                    content: iris_api::TextAreaContent::Form { value },
                    ..
                } => {
                    let key = field_key(id);
                    live_keys.insert(key.clone());
                    let field = form_fields.entry(key).or_default();
                    if field.area.is_none() {
                        *field = TextInputState::document(
                            value.clone(),
                            false,
                            iris_api::TEXT_FORM_BYTES,
                        );
                    }
                }
                Widget::Input {
                    id, value, secret, ..
                } => {
                    let key = field_key(id);
                    live_keys.insert(key.clone());
                    let state = form_fields
                        .entry(key)
                        .or_insert_with(|| TextInputState::with_text(value.as_str()));
                    if state.area.is_some() {
                        *state = TextInputState::with_text(value);
                    }
                    if *secret {
                        state.mark_secret();
                    }
                }
                Widget::Toggle { id, checked, .. } => {
                    let key = field_key(id);
                    live_keys.insert(key.clone());
                    form_fields
                        .entry(key)
                        .or_insert_with(|| TextInputState::with_text(checked.to_string()));
                }
                Widget::Select { id, selected, .. } => {
                    let key = field_key(id);
                    live_keys.insert(key.clone());
                    form_fields
                        .entry(key)
                        .or_insert_with(|| TextInputState::with_text(selected.as_str()));
                }
                Widget::Slider {
                    id, value, step, ..
                } => {
                    let key = field_key(id);
                    live_keys.insert(key.clone());
                    form_fields.entry(key).or_insert_with(|| {
                        TextInputState::with_text(format_slider_value(*value, *step))
                    });
                }
                _ => {}
            }
        });
        for (key, initial) in drafts {
            self.ensure_text_area(&key, initial);
        }
        if same {
            self.form_fields.retain(|k, v| {
                v.draft.is_some() || !k.starts_with(&modal_prefix) || live_keys.contains(k)
            });
        }
        self.reconcile_modal_input(pid, modal, !same || was_empty)
    }

    /// Re-evaluate the same visible input list after a local edit and a plugin
    /// presentation. A draft edit must never take focus from another surface.
    pub(in crate::ui) fn reconcile_modal_input(
        &mut self,
        pid: &str,
        modal: &PluginModal,
        opening: bool,
    ) -> bool {
        let targets = self
            .modal_input_targets(pid, modal)
            .into_iter()
            .map(|(key, _)| key)
            .collect();
        let previous = std::mem::replace(&mut self.modal_input_order, targets);
        let targets = &self.modal_input_order;
        if opening {
            // The old modal's keys were already cleared. A prompt with no
            // editable field cannot claim a form slot owned by another window.
            let Some(first) = targets.first() else {
                return false;
            };
            self.select_form(first.clone(), None);
        } else {
            let Some(focused) = &self.active_form_key else {
                return false;
            };
            if targets.contains(focused) {
                return false;
            }
            let Some(index) = previous.iter().position(|key| key == focused) else {
                return false;
            };
            // Prefer the replacement branch, not a persistent field that moved
            // up when multiple inputs disappeared (e.g. a public folder name).
            if let Some((_, key)) = targets
                .iter()
                .enumerate()
                .min_by_key(|(i, key)| (previous.contains(key), i.abs_diff(index)))
            {
                self.select_form(key.clone(), self.form_window);
            } else {
                self.clear_active_form();
            }
        }
        self.active_form_key.is_some()
    }

    pub(in crate::ui) fn collect_modal_values(
        &self,
        pid: &str,
        modal: &PluginModal,
    ) -> BTreeMap<String, String> {
        let current = self.current_modal_field_values(pid, modal);
        let mut values = BTreeMap::new();
        visit_modal_widgets(&modal.widgets, 0, Some(&current), &mut |widget| {
            let id = match widget {
                Widget::Document { id, .. }
                | Widget::Input { id, .. }
                | Widget::Toggle { id, .. }
                | Widget::Select { id, .. }
                | Widget::Slider { id, .. } => id,
                _ => return,
            };
            if let Some(val) = current.get(id) {
                values.insert(id.clone(), val.clone());
            }
        });
        values
    }
}

const MAX_MODAL_WIDGET_DEPTH: usize = 4;

fn widget_is_visible(widget: &Widget, values: &BTreeMap<String, String>) -> bool {
    widget.visible_when().is_none_or(|cond| {
        let current = values.get(&cond.field).map_or("", String::as_str);
        cond.matches(current)
    })
}

fn filter_widgets(
    widgets: &[Widget],
    depth: usize,
    values: &BTreeMap<String, String>,
) -> Vec<Widget> {
    if depth > MAX_MODAL_WIDGET_DEPTH {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(widgets.len());
    for widget in widgets {
        if !widget_is_visible(widget, values) {
            continue;
        }
        let filtered = match widget {
            Widget::Row {
                children,
                gap,
                wrap,
                visible_when,
            } => Widget::Row {
                children: filter_widgets(children, depth + 1, values),
                gap: *gap,
                wrap: *wrap,
                visible_when: visible_when.clone(),
            },
            Widget::Column {
                children,
                gap,
                visible_when,
            } => Widget::Column {
                children: filter_widgets(children, depth + 1, values),
                gap: *gap,
                visible_when: visible_when.clone(),
            },
            Widget::Card {
                title,
                children,
                bg,
                border,
                accent,
                visible_when,
            } => Widget::Card {
                title: title.clone(),
                children: filter_widgets(children, depth + 1, values),
                bg: bg.clone(),
                border: border.clone(),
                accent: *accent,
                visible_when: visible_when.clone(),
            },
            other => other.clone(),
        };
        out.push(filtered);
    }
    out
}

// Building the draft visits every widget. Interactions skip hidden subtrees.
fn visit_modal_widgets<'a>(
    widgets: &'a [Widget],
    depth: usize,
    values: Option<&BTreeMap<String, String>>,
    visit: &mut impl FnMut(&'a Widget),
) {
    if depth > MAX_MODAL_WIDGET_DEPTH {
        return;
    }
    for widget in widgets {
        if values.is_some_and(|values| !widget_is_visible(widget, values)) {
            continue;
        }
        visit(widget);
        match widget {
            Widget::Row { children, .. }
            | Widget::Column { children, .. }
            | Widget::Card { children, .. } => {
                visit_modal_widgets(children, depth + 1, values, visit);
            }
            _ => {}
        }
    }
}

fn utf16_to_utf8_in(s: &str, u16_off: usize) -> usize {
    let (mut utf8, mut u16_acc) = (0, 0);
    for ch in s.chars() {
        if u16_acc >= u16_off {
            break;
        }
        u16_acc += ch.len_utf16();
        utf8 += ch.len_utf8();
    }
    utf8
}

#[cfg(test)]
mod tests {
    use super::TextInputState;

    #[test]
    fn multiline_normalizes_native_paste_and_ime_without_changing_single_line() {
        let mut input = TextInputState::multiline("😄\r\n");
        input.insert_paste("你\r\n\r好\t\0\n");
        assert_eq!(input.text(), "😄\n你\n\n好\t\n");
        input.replace_and_mark_utf16(Some(3..4), "😀\r\n中", Some(4..5));
        assert_eq!(input.text(), "😄\n😀\n中\n\n好\t\n");
        assert_eq!(&input.text()[input.selected_range.clone()], "中");
        assert_eq!(
            input.range_to_utf16(input.marked_range.as_ref().unwrap()),
            3..7
        );
        input.replace_utf16(None, "新\r\n文");
        assert!(input.marked_range.is_none());
        assert_eq!(input.text(), "😄\n新\n文\n\n好\t\n");
        assert!(input.undo());
        assert_eq!(input.text(), "😄\n你\n\n好\t\n");
        let mut single = TextInputState::default();
        single.insert_paste("你\n好\t");
        assert_eq!(single.text(), "你 好");
    }

    #[test]
    fn multiline_grapheme_delete_and_overflow_never_split_an_edit() {
        let mut input = TextInputState::multiline("甲\n");
        input.insert_paste("👩🏽‍💻e\u{301}");
        input.backspace();
        assert_eq!(input.text(), "甲\n👩🏽‍💻");
        input.backspace();
        assert_eq!(input.text(), "甲\n");
        let before = input.unsaved_revision().unwrap();
        input.insert_paste(&"猫".repeat(super::MAX_DRAFT_BYTES));
        assert_eq!(input.text(), "甲\n");
        assert_eq!(input.unsaved_revision(), Some(before));
        assert!(input.draft.as_ref().unwrap().oversized);
        input.insert_paste("乙");
        assert!(!input.draft.as_ref().unwrap().oversized);
        assert_eq!(input.text(), "甲\n乙");
    }

    #[test]
    fn multiline_replies_are_bound_to_window_owner_target_and_revision() {
        use super::{TextInputBuffers, text_area_key};
        let mut a = TextInputBuffers::default();
        let mut b = TextInputBuffers::default();
        let key = text_area_key("plugin", None, "body", "post-a");
        let other = text_area_key("plugin", None, "body", "post-b");
        for window in [&mut a, &mut b] {
            window.bind_text_area_owner("plugin", "installation");
            assert!(window.ensure_text_area(&key, ""));
            window
                .form_fields
                .get_mut(&key)
                .unwrap()
                .insert_paste("first");
        }
        let revision = a.form_fields[&key].unsaved_revision().unwrap();
        assert!(!b.confirm_text_area("plugin", "body", "post-a", revision, None));
        assert!(a.ensure_text_area(&other, "other"));
        assert!(a.ensure_text_area(&key, "replaced initial"));
        assert_eq!(a.form_fields[&other].text(), "other");
        assert_eq!(a.form_fields[&key].text(), "first");
        let state = a.form_fields.get_mut(&key).unwrap();
        state.insert_paste(" updated");
        assert!(state.undo());
        assert_eq!(state.text(), "first");
        let newer = state.unsaved_revision().unwrap();
        assert_ne!(newer, revision);
        assert!(!a.confirm_text_area("plugin", "body", "post-a", revision, None));
        assert!(!a.confirm_text_area("plugin", "body", "post-b", newer, None));
        assert!(!a.confirm_text_area("plugin", "body", "post-a", newer, Some("modal")));
        assert!(a.confirm_text_area("plugin", "body", "post-a", newer, None));
        assert!(a.pending_drafts().next().is_none());
        assert!(a.form_fields[&key].is_empty());
        assert_eq!(b.form_fields[&key].text(), "first");
        b.bind_text_area_owner("plugin", "replacement");
        assert!(!b.form_fields.contains_key(&key));
        assert_eq!(b.pending_drafts().next().unwrap().1, "first");
    }

    #[test]
    fn multiline_delete_to_start_stops_at_newline_and_respects_selection() {
        let mut state = TextInputState::multiline("first\nآخر كلمة");
        state.delete_to_start();
        state.delete_to_start();
        assert_eq!(state.text(), "first\n");
        assert!(state.undo());
        assert_eq!(state.text(), "first\nآخر كلمة");
        state.selected_range = 0..5;
        state.delete_to_start();
        assert_eq!(state.text(), "\nآخر كلمة");
    }

    #[test]
    fn multiline_draft_capacity_never_evicts_dirty_or_revoked_text() {
        use super::{MAX_DRAFT_FIELDS, TextInputBuffers, text_area_key};
        let mut buffers = TextInputBuffers::default();
        buffers.bind_text_area_owner("plugin", "owner");
        for index in 0..MAX_DRAFT_FIELDS {
            let key = text_area_key("plugin", None, "reply", &index.to_string());
            assert!(buffers.ensure_text_area(&key, ""));
            buffers
                .form_fields
                .get_mut(&key)
                .unwrap()
                .insert_paste("text");
        }
        let next = text_area_key("plugin", None, "reply", "next");
        assert!(!buffers.ensure_text_area(&next, ""));
        buffers.clear_plugin_sidebar_fields("plugin");
        assert!(!buffers.ensure_text_area(&next, ""));
        assert_eq!(buffers.pending_drafts().count(), MAX_DRAFT_FIELDS);
    }

    #[test]
    fn multiline_modal_reopen_and_refresh_preserve_separate_explicit_submission() {
        use super::{PluginModal, TextInputBuffers, Widget, text_area_key};
        let modal = |initial: &str| PluginModal {
            id: "dialog".into(),
            title: "Test".into(),
            subtitle: None,
            widgets: vec![Widget::TextArea {
                id: "body".into(),
                draft_key: "post".into(),
                initial: initial.into(),
                placeholder: String::new(),
                min_rows: 2,
                max_rows: 4,
                max_chars: 32,
                submit_action: "send".into(),
                submit_keys: iris_api::content::SubmitKeys::CommandEnter,
                attachments: None,
            }],
            submit_label: None,
            cancel_label: None,
            secondary_actions: Vec::new(),
            status: None,
            timer: None,
            width: None,
            max_height: None,
            hide_footer: false,
        };
        let mut buffers = TextInputBuffers::default();
        buffers.bind_text_area_owner("plugin", "owner");
        let key = text_area_key("plugin", Some("dialog"), "body", "post");
        let first = modal("seed");
        assert!(buffers.sync_plugin_modal(Some(("plugin", &first))));
        assert_eq!(buffers.active_form_key.as_deref(), Some(key.as_str()));
        buffers
            .form_fields
            .get_mut(&key)
            .unwrap()
            .insert_paste("\nnew");
        let second = modal("reset");
        buffers.sync_plugin_modal(Some(("plugin", &second)));
        assert!(buffers.collect_modal_values("plugin", &second).is_empty());
        assert!(buffers.modal_has_visible_input_key("plugin", &second, &key));
        buffers.form_fields.get_mut(&key).unwrap().marked_range = Some(5..8);
        buffers.sync_plugin_modal(None);
        assert!(buffers.active_form_key.is_none());
        assert!(buffers.sync_plugin_modal(Some(("plugin", &second))));
        assert!(buffers.form_fields[&key].marked_range.is_none());
        assert_eq!(buffers.form_fields[&key].text(), "seed\nnew");
        let revision = buffers.form_fields[&key].unsaved_revision().unwrap();
        assert!(!buffers.confirm_text_area("plugin", "body", "post", revision, None));
        assert!(buffers.confirm_text_area("plugin", "body", "post", revision, Some("dialog")));
    }

    #[test]
    fn text_input_handles_cjk_emoji_utf16_ime_and_masked_cursor() {
        let mut input = TextInputState::default();
        input.mark_secret();
        input.replace_and_mark_utf16(None, "ni", None);
        assert_eq!(input.marked_range, Some(0..2));
        input.replace_utf16(None, "你好🎬a");
        assert_eq!(input.offset_to_utf16(input.content.len()), 5);
        input.move_left(false);
        input.move_left(false);
        assert_eq!(input.display_text(), "••••");
        assert_eq!(input.display_caret_index(), 2 * '•'.len_utf8());
        input.delete_forward();
        assert_eq!(input.text(), "你好a");
        assert_eq!(input.display_text(), "•••");
        assert_eq!(input.display_caret_index(), 2 * '•'.len_utf8());
    }

    #[test]
    fn grapheme_edits_keep_combining_marks_flags_and_joined_emoji_intact() {
        let mut input = TextInputState::with_text("e\u{301}🇨🇳👩‍👩‍👧‍👦");
        input.backspace();
        assert_eq!(input.text(), "e\u{301}🇨🇳");
        input.move_left(false);
        input.delete_forward();
        assert_eq!(input.text(), "e\u{301}");
        input.backspace();
        assert!(input.is_empty());

        input.replace_and_mark_utf16(None, "你\n🎬\t好", Some(2..4));
        assert_eq!(input.text(), "你🎬好");
        assert_eq!(input.range_to_utf16(&input.selected_range), 1..3);
    }

    #[test]
    fn delete_forward_at_end_is_a_noop() {
        let mut input = TextInputState::with_text("abc🎬");
        input.move_end(false);
        input.delete_forward();
        assert_eq!(input.text(), "abc🎬");
        assert_eq!(input.selected_range, input.text().len()..input.text().len());
    }

    #[test]
    fn display_hit_testing_and_shift_selection_work_for_plain_cjk_and_secret() {
        let mut plain = TextInputState::with_text("a你b");
        assert_eq!(plain.display_text(), "a你b");
        // Clicking at display byte 1 lands right before '你'; Shift+Right extends over '你'.
        plain.set_cursor_from_display(1, false);
        assert_eq!(plain.selected_range, 1..1);
        plain.move_right(true);
        assert_eq!(plain.selected_range, 1..4);
        assert!(!plain.selection_reversed);
        assert_eq!(plain.display_range(&plain.selected_range), 1..4);
        // Shift+Home reverses selection to start of buffer while anchoring at byte 1.
        plain.move_home(true);
        assert_eq!(plain.selected_range, 0..1);
        assert!(plain.selection_reversed);
        assert_eq!(plain.caret(), 0);
        // Clicking mid-grapheme snaps to a valid boundary.
        plain.set_cursor_from_display(2, false);
        assert_eq!(plain.selected_range, 1..1);

        let mut secret = TextInputState::with_text("你🔑a");
        secret.mark_secret();
        assert_eq!(secret.display_text(), "•••");
        secret.set_cursor_from_display('•'.len_utf8(), false);
        assert_eq!(secret.selected_range, 3..3);
        secret.set_cursor_from_display(2 * '•'.len_utf8(), true);
        assert_eq!(secret.selected_range, 3..7);
        assert_eq!(
            secret.display_range(&secret.selected_range),
            '•'.len_utf8()..(2 * '•'.len_utf8())
        );
    }

    #[test]
    fn secret_composition_and_selection_are_editable_but_cannot_be_read_back() {
        let mut input = TextInputState::with_text("前🔑後");
        input.mark_secret();
        let mut actual = Some(0..4);
        assert_eq!(
            input.native_text_for_range(0..usize::MAX, &mut actual),
            None
        );
        assert_eq!(actual, None);
        assert_eq!(input.clipboard_text(true), None);

        input.replace_and_mark_utf16(Some(1..3), "新🎬", Some(1..3));
        assert_eq!(input.range_to_utf16(&input.selected_range), 2..4);
        let marked = input.range_to_utf16(input.marked_range.as_ref().unwrap());
        assert_eq!(marked, 1..4);
        assert_eq!(input.native_text_for_range(marked, &mut actual), None);
        assert_eq!(input.clipboard_text(false), None);
        assert_eq!(input.display_text(), "••••");
        assert_eq!(input.display_caret_index(), 3 * '•'.len_utf8());

        input.replace_utf16(None, "鍵");
        assert_eq!(input.text(), "前鍵後");
        assert_eq!(input.marked_range, None);
        input.select_all();
        assert_eq!(input.clipboard_text(true), None);
        assert_eq!(input.clipboard_text(false), None);
        input.backspace();
        input.insert_paste("😀\n中");
        assert_eq!(input.text(), "😀 中");
        assert_eq!(input.range_to_utf16(&input.selected_range), 4..4);
        assert_eq!(input.native_text_for_range(0..4, &mut actual), None);
    }

    #[test]
    fn ordinary_native_and_clipboard_reads_use_unicode_boundaries() {
        let mut input = TextInputState::with_text("前🔑後");
        let mut actual = None;
        assert_eq!(
            input.native_text_for_range(1..2, &mut actual).as_deref(),
            Some("🔑")
        );
        assert_eq!(actual, Some(1..3));
        assert_eq!(
            input
                .native_text_for_range(3..usize::MAX, &mut actual)
                .as_deref(),
            Some("後")
        );
        assert_eq!(actual, Some(3..4));
        assert_eq!(input.clipboard_text(false), None);
        assert_eq!(input.clipboard_text(true), Some("前🔑後"));
        input.selected_range = input.range_from_utf16(&(1..3));
        assert_eq!(input.clipboard_text(false), Some("🔑"));
        assert_eq!(input.clipboard_text(true), Some("🔑"));
    }

    #[test]
    fn autofocused_password_stays_secret_across_modal_refresh() {
        use super::{PluginModal, TextInputBuffers, Widget};

        let mut modal = PluginModal {
            id: "auth".into(),
            title: String::new(),
            subtitle: None,
            submit_label: None,
            cancel_label: None,
            secondary_actions: Vec::new(),
            status: None,
            timer: None,
            widgets: vec![Widget::Input {
                id: "password".into(),
                label: None,
                value: "seed".into(),
                placeholder: String::new(),
                secret: true,
                action_id: None,
                visible_when: None,
            }],
            width: None,
            max_height: None,
            hide_footer: false,
        };
        let mut buffers = TextInputBuffers::default();
        assert!(buffers.sync_plugin_modal(Some(("plugin", &modal))));
        let key = buffers.active_form_key.clone().unwrap();
        let input = buffers.form_fields.get_mut(&key).unwrap();
        assert_eq!(input.native_text_for_range(0..4, &mut None), None);
        input.select_all();
        input.replace_utf16(None, "typed");
        let Widget::Input { secret, .. } = &mut modal.widgets[0] else {
            unreachable!()
        };
        *secret = false;
        buffers.sync_plugin_modal(Some(("plugin", &modal)));
        let retained = &buffers.form_fields[&key];
        assert_eq!(retained.display_text(), "•••••");
        assert_eq!(retained.clipboard_text(true), None);
        assert_eq!(retained.native_text_for_range(0..5, &mut None), None);
        assert_eq!(
            buffers.collect_modal_values("plugin", &modal)["password"],
            "typed"
        );

        buffers.clear_modal_fields();
        buffers.sync_plugin_modal(Some(("plugin", &modal)));
        assert_eq!(buffers.form_fields[&key].clipboard_text(true), Some("seed"));
    }

    #[test]
    fn in_place_modal_refresh_reassigns_or_clears_removed_input_focus() {
        use super::{PluginModal, TextInputBuffers, Widget};

        let make_modal = |widgets: Vec<Widget>| PluginModal {
            id: "wizard".into(),
            title: "登录向导".into(),
            subtitle: None,
            widgets,
            submit_label: None,
            cancel_label: None,
            secondary_actions: Vec::new(),
            status: None,
            timer: None,
            width: None,
            max_height: None,
            hide_footer: false,
        };
        let input = |id: &str| Widget::Input {
            id: id.into(),
            label: None,
            value: String::new(),
            placeholder: String::new(),
            secret: false,
            action_id: None,
            visible_when: None,
        };

        let mut buffers = TextInputBuffers::default();
        let step1 = make_modal(vec![input("phone")]);
        assert!(buffers.sync_plugin_modal(Some(("demo", &step1))));
        assert_eq!(
            buffers.active_form_key.as_deref(),
            Some("modal:demo:wizard:phone")
        );
        assert!(buffers.modal_has_visible_input_key("demo", &step1, "modal:demo:wizard:phone"));

        // Replacing the input ID within the same modal.id switches focus to the new live input.
        let step2 = make_modal(vec![input("otp")]);
        assert!(!buffers.modal_has_visible_input_key("demo", &step2, "modal:demo:wizard:phone"));
        assert!(buffers.sync_plugin_modal(Some(("demo", &step2))));
        assert_eq!(
            buffers.active_form_key.as_deref(),
            Some("modal:demo:wizard:otp")
        );

        // Removing all inputs within the same modal.id clears active_form_key so Esc/Enter work.
        let step3 = make_modal(vec![Widget::Label {
            text: "正在等待扫码确认…".into(),
            muted: false,
            mono: false,
            color: None,
            size: None,
            bold: false,
            visible_when: None,
        }]);
        assert!(!buffers.sync_plugin_modal(Some(("demo", &step3))));
        assert_eq!(buffers.active_form_key, None);
        assert!(!buffers.is_focused_given(false, false, true));

        // Transitioning back to an input re-focuses it cleanly.
        assert!(buffers.sync_plugin_modal(Some(("demo", &step1))));
        assert_eq!(
            buffers.active_form_key.as_deref(),
            Some("modal:demo:wizard:phone")
        );

        // Opening directly on the label-only step must leave a detached field alone.
        assert!(!buffers.sync_plugin_modal(None));
        let field = "dock:7:query";
        buffers.select_form(field.into(), None);
        assert!(!buffers.sync_plugin_modal(Some(("demo", &step3))));
        assert_eq!(buffers.active_form_key.as_deref(), Some(field));
    }

    #[test]
    fn word_and_line_navigation_and_deletion_handle_urls_cjk_emoji_and_selections() {
        // Basic words + multiple spaces.
        let mut input = TextInputState::with_text("hello   world");
        input.move_word_left(false);
        assert_eq!(input.selected_range, 8..8);
        input.move_word_left(false);
        assert_eq!(input.selected_range, 0..0);
        input.move_word_right(false);
        assert_eq!(input.selected_range, 5..5);
        input.move_word_right(true);
        assert_eq!(input.selected_range, 5..13);
        assert!(!input.selection_reversed);
        input.move_word_left(true);
        assert_eq!(input.selected_range, 5..8);
        input.move_word_left(true);
        assert_eq!(input.selected_range, 0..5);
        assert!(input.selection_reversed);

        // URLs & paths split cleanly on punctuation runs vs identifiers.
        let mut url = TextInputState::with_text("https://dav.example.com/ep_01");
        url.delete_word_back();
        assert_eq!(url.text(), "https://dav.example.com/");
        url.delete_word_back();
        assert_eq!(url.text(), "https://dav.example.com");
        url.move_home(false);
        url.delete_word_forward();
        assert_eq!(url.text(), "://dav.example.com");
        url.delete_word_forward();
        assert_eq!(url.text(), "dav.example.com");

        // Delete-to-start removes only text before caret, or active selection if present.
        let mut line = TextInputState::with_text("alpha beta gamma");
        line.move_word_left(false);
        assert_eq!(line.caret(), 11);
        line.delete_to_start();
        assert_eq!(line.text(), "gamma");
        assert_eq!(line.selected_range, 0..0);
        line.delete_to_start();
        assert_eq!(line.text(), "gamma");

        // Deleting with active selection removes only the selection.
        let mut sel = TextInputState::with_text("one two three");
        sel.move_word_left(true);
        assert_eq!(sel.selected_range, 8..13);
        sel.delete_word_back();
        assert_eq!(sel.text(), "one two ");
        sel.move_home(true);
        sel.delete_word_forward();
        assert_eq!(sel.text(), "");

        // CJK, combining marks, and emoji graphemes stay intact.
        let mut unicode = TextInputState::with_text("你好 🎬 e\u{301}x");
        unicode.move_word_left(false);
        assert_eq!(&unicode.text()[unicode.caret()..], "e\u{301}x");
        unicode.delete_word_forward();
        assert_eq!(unicode.text(), "你好 🎬 ");
        unicode.delete_word_back();
        assert_eq!(unicode.text(), "你好 ");
        unicode.delete_word_back();
        assert_eq!(unicode.text(), "");

        // Secret fields never expose internal word boundaries.
        let mut secret = TextInputState::with_text("my secret-pass");
        secret.mark_secret();
        secret.move_word_left(false);
        assert_eq!(secret.selected_range, 0..0);
        secret.move_word_right(false);
        assert_eq!(secret.selected_range, 14..14);
        secret.delete_word_back();
        assert!(secret.is_empty());
    }

    #[test]
    fn undo_and_redo_are_bounded_at_32_and_skipped_for_secret_fields() {
        use super::MAX_UNDO_SNAPSHOTS;

        let mut input = TextInputState::with_text("00:12:34");
        input.select_all();
        input.replace_utf16(None, "x");
        assert_eq!(input.text(), "x");
        assert!(input.undo());
        assert_eq!(input.text(), "00:12:34");
        assert_eq!(input.selected_range, 0..8);
        assert!(input.redo());
        assert_eq!(input.text(), "x");
        assert!(!input.redo());

        // New edit clears redo stack and caps undo history at MAX_UNDO_SNAPSHOTS.
        for i in 0..(MAX_UNDO_SNAPSHOTS + 8) {
            input.replace_utf16(None, &format!("{}", i % 10));
        }
        let mut steps = 0;
        while input.undo() {
            steps += 1;
        }
        assert_eq!(steps, MAX_UNDO_SNAPSHOTS);

        // Secret fields never record or replay undo/redo history.
        let mut secret = TextInputState::with_text("top-secret");
        secret.mark_secret();
        secret.select_all();
        secret.backspace();
        assert!(secret.is_empty());
        assert!(!secret.undo());
        assert!(!secret.redo());
        assert!(secret.is_empty());
    }

    #[test]
    fn double_click_word_selection_handles_urls_cjk_whitespace_and_secret() {
        let mut url = TextInputState::with_text("https://dav.example.com/ep_01");
        url.select_word_at_display(13); // inside "example"
        assert_eq!(&url.text()[url.selected_range.clone()], "example");
        url.select_word_at_display(6); // inside "://"
        assert_eq!(&url.text()[url.selected_range.clone()], "://");
        url.select_word_at_display(url.text().len()); // trailing end selects last word
        assert_eq!(&url.text()[url.selected_range.clone()], "ep_01");

        let mut cjk = TextInputState::with_text("你好 世界");
        cjk.select_word_at_display(3); // on '好'
        assert_eq!(&cjk.text()[cjk.selected_range.clone()], "你好");
        cjk.select_word_at_display(6); // boundary right after '好' before space
        assert_eq!(&cjk.text()[cjk.selected_range.clone()], "你好");

        let mut secret = TextInputState::with_text("alpha beta");
        secret.mark_secret();
        secret.select_word_at_display('•'.len_utf8());
        assert_eq!(secret.selected_range, 0..10);
    }

    #[test]
    fn compute_scroll_x_preserves_lookahead_and_select_all_stability() {
        use super::compute_scroll_x;

        // Text fits inside viewport -> always 0.
        assert_eq!(compute_scroll_x(40.0, 50.0, 100.0, 200.0, 1.5, false), 0.0);
        // Caret moving inside middle keeps existing scroll without jumping.
        assert_eq!(
            compute_scroll_x(50.0, 120.0, 400.0, 200.0, 1.5, false),
            50.0
        );
        // Caret approaching right edge scrolls forward with 16px lookahead.
        let scrolled_right = compute_scroll_x(0.0, 190.0, 400.0, 200.0, 1.5, false);
        assert!((scrolled_right - 7.5).abs() < 1e-3, "got {scrolled_right}");
        // Caret approaching left edge scrolls backward with 16px lookahead.
        let scrolled_left = compute_scroll_x(100.0, 108.0, 400.0, 200.0, 1.5, false);
        assert!((scrolled_left - 92.0).abs() < 1e-3, "got {scrolled_left}");
        // Select All keeps existing scroll (e.g. 0.0) instead of jumping to end.
        assert_eq!(compute_scroll_x(0.0, 400.0, 400.0, 200.0, 1.5, true), 0.0);
    }

    #[test]
    fn sync_plugin_modal_prunes_removed_keys_without_clobbering_live_inputs() {
        use super::{PluginModal, TextInputBuffers, Widget};

        let make_modal = |widgets: Vec<Widget>| PluginModal {
            id: "cfg".into(),
            title: "Config".into(),
            subtitle: None,
            widgets,
            submit_label: None,
            cancel_label: None,
            secondary_actions: Vec::new(),
            status: None,
            timer: None,
            width: None,
            max_height: None,
            hide_footer: false,
        };
        let mut buffers = TextInputBuffers::default();
        let initial = make_modal(vec![
            Widget::Input {
                id: "host".into(),
                label: None,
                value: "https://a.example".into(),
                placeholder: String::new(),
                secret: false,
                action_id: None,
                visible_when: None,
            },
            Widget::Toggle {
                id: "tls".into(),
                label: "TLS".into(),
                checked: true,
                action_id: None,
                visible_when: None,
            },
        ]);
        assert!(buffers.sync_plugin_modal(Some(("p", &initial))));
        buffers
            .form_fields
            .get_mut("modal:p:cfg:host")
            .unwrap()
            .replace_utf16(None, "/dav");

        // Same-modal refresh drops `tls` and updates `host`'s default value, but must NOT
        // clobber the user's edited buffer while pruning removed `tls`.
        let refreshed = make_modal(vec![Widget::Input {
            id: "host".into(),
            label: None,
            value: "https://server-default.example".into(),
            placeholder: String::new(),
            secret: false,
            action_id: None,
            visible_when: None,
        }]);
        buffers.sync_plugin_modal(Some(("p", &refreshed)));
        assert_eq!(
            buffers.form_fields["modal:p:cfg:host"].text(),
            "https://a.example/dav"
        );
        assert!(!buffers.form_fields.contains_key("modal:p:cfg:tls"));
    }

    #[test]
    fn nested_container_widgets_sync_focus_tab_and_collect_values_up_to_depth_four() {
        use super::{PluginModal, TextInputBuffers, Widget};
        use iris_api::SelectOption;

        let wrap_col = |child: Widget| Widget::Column {
            children: vec![child],
            gap: None,
            visible_when: None,
        };
        let depth_five_input = wrap_col(wrap_col(wrap_col(wrap_col(wrap_col(Widget::Input {
            id: "too_deep".into(),
            label: None,
            value: "ignored".into(),
            placeholder: String::new(),
            secret: false,
            action_id: None,
            visible_when: None,
        })))));

        let modal = PluginModal {
            id: "conn".into(),
            title: "Connect".into(),
            subtitle: Some("Server credentials".into()),
            widgets: vec![
                Widget::Card {
                    title: Some("Endpoint".into()),
                    children: vec![Widget::Row {
                        children: vec![
                            Widget::Input {
                                id: "host".into(),
                                label: None,
                                value: "dav.example".into(),
                                placeholder: String::new(),
                                secret: false,
                                action_id: None,
                                visible_when: None,
                            },
                            Widget::Input {
                                id: "token".into(),
                                label: None,
                                value: "s3cr3t".into(),
                                placeholder: String::new(),
                                secret: true,
                                action_id: None,
                                visible_when: None,
                            },
                        ],
                        gap: Some(6.),
                        wrap: false,
                        visible_when: None,
                    }],
                    bg: None,
                    border: None,
                    accent: false,
                    visible_when: None,
                },
                Widget::Column {
                    children: vec![
                        Widget::Toggle {
                            id: "verify".into(),
                            label: "Verify TLS".into(),
                            checked: true,
                            action_id: None,
                            visible_when: None,
                        },
                        Widget::Select {
                            id: "proto".into(),
                            label: None,
                            selected: "https".into(),
                            options: vec![SelectOption {
                                value: "https".into(),
                                label: "HTTPS".into(),
                            }],
                            action_id: None,
                            visible_when: None,
                        },
                        Widget::Slider {
                            id: "retries".into(),
                            label: "Retries".into(),
                            value: 3.0,
                            min: 0.0,
                            max: 10.0,
                            step: 1.0,
                            unit: None,
                            action_id: "retries".into(),
                        },
                    ],
                    gap: Some(4.),
                    visible_when: None,
                },
                depth_five_input,
            ],
            submit_label: None,
            cancel_label: None,
            secondary_actions: Vec::new(),
            status: None,
            timer: None,
            width: Some(640.),
            max_height: None,
            hide_footer: false,
        };

        let mut buffers = TextInputBuffers::default();
        assert!(buffers.sync_plugin_modal(Some(("p", &modal))));
        assert_eq!(
            buffers.active_form_key.as_deref(),
            Some("modal:p:conn:host")
        );
        assert!(buffers.modal_has_visible_input_key("p", &modal, "modal:p:conn:token"));
        assert!(!buffers.modal_has_visible_input_key("p", &modal, "modal:p:conn:too_deep"));
        // Subtitle occupies child index 0, so top-level Card at index 0 maps to scroll child 1.
        assert_eq!(
            buffers.modal_input_targets("p", &modal),
            vec![
                ("modal:p:conn:host".to_string(), Some(1)),
                ("modal:p:conn:token".to_string(), Some(1)),
            ]
        );
        assert_eq!(
            buffers.form_fields["modal:p:conn:token"].display_text(),
            "••••••"
        );
        buffers
            .form_fields
            .get_mut("modal:p:conn:host")
            .unwrap()
            .replace_utf16(None, ":443");
        let values = buffers.collect_modal_values("p", &modal);
        assert_eq!(values["host"], "dav.example:443");
        assert_eq!(values["token"], "s3cr3t");
        assert_eq!(values["verify"], "true");
        assert_eq!(values["proto"], "https");
        assert_eq!(values["retries"], "3");
        assert!(!values.contains_key("too_deep"));
    }

    #[test]
    fn replacing_a_conditional_input_keeps_focus_near_its_previous_position() {
        use super::{PluginModal, TextInputBuffers, Widget};
        use iris_api::FieldCondition;
        let input = |id: &str, when: Option<&str>, secret| Widget::Input {
            id: id.into(),
            label: None,
            value: String::new(),
            placeholder: String::new(),
            secret,
            action_id: None,
            visible_when: when.map(|value| FieldCondition {
                field: "custom".into(),
                equals_any: vec![value.into()],
            }),
        };
        let modal = PluginModal {
            id: "form".into(),
            title: "Form".into(),
            subtitle: None,
            widgets: vec![
                input("name", None, false),
                Widget::Toggle {
                    id: "custom".into(),
                    label: "Use token".into(),
                    checked: false,
                    action_id: None,
                    visible_when: None,
                },
                input("user", Some("false"), false),
                input("password", Some("false"), true),
                input("token", Some("true"), true),
                input("folder", None, false),
            ],
            submit_label: None,
            cancel_label: None,
            secondary_actions: Vec::new(),
            status: None,
            timer: None,
            width: None,
            max_height: None,
            hide_footer: false,
        };
        for field in ["user", "password"] {
            let mut buffers = TextInputBuffers::default();
            buffers.sync_plugin_modal(Some(("demo", &modal)));
            buffers.select_form(format!("modal:demo:form:{field}"), None);
            buffers.form_fields.insert(
                "modal:demo:form:custom".into(),
                TextInputState::with_text("true"),
            );
            assert!(buffers.reconcile_modal_input("demo", &modal, false));
            assert_eq!(
                buffers.active_form_key.as_deref(),
                Some("modal:demo:form:token")
            );
            buffers.form_fields.insert(
                "modal:demo:form:custom".into(),
                TextInputState::with_text("false"),
            );
            assert!(buffers.sync_plugin_modal(Some(("demo", &modal))));
            assert_eq!(
                buffers.active_form_key.as_deref(),
                Some("modal:demo:form:user")
            );
        }
    }

    #[test]
    fn visible_when_drives_filtering_focus_targets_and_submitted_values() {
        use super::{PluginModal, TextInputBuffers, Widget};
        use iris_api::{FieldCondition, SelectOption};

        let cond = |field: &str, vals: &[&str]| {
            Some(FieldCondition {
                field: field.into(),
                equals_any: vals.iter().map(|s| (*s).to_owned()).collect(),
            })
        };
        let modal = PluginModal {
            id: "connect".into(),
            title: "Connect".into(),
            subtitle: None,
            widgets: vec![
                Widget::Select {
                    id: "auth".into(),
                    label: Some("Auth".into()),
                    selected: "basic".into(),
                    options: vec![
                        SelectOption {
                            value: "basic".into(),
                            label: "Basic".into(),
                        },
                        SelectOption {
                            value: "token".into(),
                            label: "Token".into(),
                        },
                        SelectOption {
                            value: "none".into(),
                            label: "None".into(),
                        },
                    ],
                    action_id: None,
                    visible_when: None,
                },
                Widget::Input {
                    id: "username".into(),
                    label: Some("User".into()),
                    value: "alice".into(),
                    placeholder: String::new(),
                    secret: false,
                    action_id: None,
                    visible_when: cond("auth", &["basic"]),
                },
                Widget::Input {
                    id: "password".into(),
                    label: Some("Pass".into()),
                    value: "pw".into(),
                    placeholder: String::new(),
                    secret: true,
                    action_id: None,
                    visible_when: cond("auth", &["basic"]),
                },
                Widget::Input {
                    id: "token".into(),
                    label: Some("Token".into()),
                    value: "tok".into(),
                    placeholder: String::new(),
                    secret: true,
                    action_id: None,
                    visible_when: cond("auth", &["token"]),
                },
                Widget::Label {
                    text: "Stored in OS keychain".into(),
                    muted: true,
                    mono: false,
                    color: None,
                    size: None,
                    bold: false,
                    visible_when: cond("auth", &["basic", "token"]),
                },
            ],
            submit_label: None,
            cancel_label: None,
            secondary_actions: Vec::new(),
            status: None,
            timer: None,
            width: None,
            max_height: None,
            hide_footer: false,
        };

        let mut buffers = TextInputBuffers::default();
        assert!(buffers.sync_plugin_modal(Some(("demo.src", &modal))));
        assert_eq!(
            buffers.active_form_key.as_deref(),
            Some("modal:demo.src:connect:username")
        );
        assert!(buffers.modal_has_visible_input_key(
            "demo.src",
            &modal,
            "modal:demo.src:connect:password"
        ));
        assert!(!buffers.modal_has_visible_input_key(
            "demo.src",
            &modal,
            "modal:demo.src:connect:token"
        ));
        assert_eq!(
            buffers
                .filter_visible_modal_widgets("demo.src", &modal)
                .len(),
            4
        );
        assert_eq!(
            buffers.modal_input_targets("demo.src", &modal),
            vec![
                ("modal:demo.src:connect:username".into(), Some(1)),
                ("modal:demo.src:connect:password".into(), Some(2)),
            ]
        );
        let basic_vals = buffers.collect_modal_values("demo.src", &modal);
        assert_eq!(basic_vals.get("auth").map(String::as_str), Some("basic"));
        assert_eq!(
            basic_vals.get("username").map(String::as_str),
            Some("alice")
        );
        assert_eq!(basic_vals.get("password").map(String::as_str), Some("pw"));
        assert!(!basic_vals.contains_key("token"));

        // Switch auth -> token: token becomes visible, username/password hidden and omitted on submit.
        buffers.form_fields.insert(
            "modal:demo.src:connect:auth".into(),
            TextInputState::with_text("token"),
        );
        // This is a local selection. No plugin refresh is required for focus transfer.
        assert!(buffers.reconcile_modal_input("demo.src", &modal, false));
        assert_eq!(
            buffers.active_form_key.as_deref(),
            Some("modal:demo.src:connect:token")
        );
        assert_eq!(
            buffers
                .filter_visible_modal_widgets("demo.src", &modal)
                .len(),
            3
        );
        assert_eq!(
            buffers.modal_input_targets("demo.src", &modal),
            vec![("modal:demo.src:connect:token".into(), Some(1))]
        );
        let token_vals = buffers.collect_modal_values("demo.src", &modal);
        assert_eq!(token_vals.get("token").map(String::as_str), Some("tok"));
        assert!(!token_vals.contains_key("username"));
        assert!(!token_vals.contains_key("password"));

        // Switch auth -> none: only the Select widget remains visible.
        buffers.form_fields.insert(
            "modal:demo.src:connect:auth".into(),
            TextInputState::with_text("none"),
        );
        assert!(!buffers.reconcile_modal_input("demo.src", &modal, false));
        assert_eq!(buffers.active_form_key, None);
        assert_eq!(
            buffers
                .filter_visible_modal_widgets("demo.src", &modal)
                .len(),
            1
        );
        assert!(buffers.modal_input_targets("demo.src", &modal).is_empty());
        let none_vals = buffers.collect_modal_values("demo.src", &modal);
        assert_eq!(none_vals.len(), 1);
        assert_eq!(none_vals.get("auth").map(String::as_str), Some("none"));

        // Once the user has left the form, changing visibility cannot take focus.
        buffers.form_fields.insert(
            "modal:demo.src:connect:auth".into(),
            TextInputState::with_text("token"),
        );
        assert!(!buffers.reconcile_modal_input("demo.src", &modal, false));
        assert_eq!(buffers.active_form_key, None);
    }
}

#[cfg(test)]
mod area_tests {
    use super::*;
    #[test]
    fn selection_finishes_composition_once_and_trimming_preserves_ime() {
        let mut a = TextInputState::document("旧".into(), false, 1024);
        a.replace_and_mark_utf16(None, "词", None);
        a.trim_history(0);
        a.select_all();
        a.move_end(false);
        assert_eq!(a.area.as_ref().unwrap().revision, 1);
        assert!(a.undo());
        assert_eq!(a.text(), "旧");
        a.trim_history(0);
        assert!(!a.redo());
    }

    #[test]
    fn hard_breaks_composition_quota_and_undo() {
        let mut a = TextInputState::document(String::new(), false, 16);
        a.insert_paste("一\r\n二\r");
        assert_eq!(a.text(), "一\n二\n");
        a.replace_and_mark_utf16(None, "pin", Some(3..3));
        assert_eq!(a.area.as_ref().unwrap().revision, 1);
        a.replace_utf16(None, "拼");
        assert_eq!(a.area.as_ref().unwrap().revision, 2);
        a.insert_paste("123456");
        assert_eq!(a.text(), "一\n二\n拼");
        assert!(a.area.as_ref().unwrap().overflow);
        assert!(a.undo());
        assert_eq!(a.text(), "一\n二\n");
        assert!(a.redo());
        assert_eq!(a.text(), "一\n二\n拼");
    }

    #[test]
    fn o1_grapheme_and_utf16_parity_across_emoji_zwj_flags_cjk_crlf_and_256kb_notes() {
        let rich_corpus = "Hello\r\n世界👩🏽‍💻👨‍👩‍👧‍👦🇦🇺🇫🇷e\u{301}क्\u{94d}ष\r\nTail!";
        let buf = TextInputState::multiline(rich_corpus);
        let text = buf.text();
        let len = text.len();

        let ref_prev = |pos: usize| -> usize {
            if pos > len {
                return len;
            }
            text.grapheme_indices(true)
                .take_while(|(i, _)| *i < pos)
                .last()
                .map_or(0, |(i, _)| i)
        };
        let ref_next = |pos: usize| -> usize {
            text.grapheme_indices(true)
                .find(|(i, _)| *i > pos)
                .map_or(len, |(i, _)| i)
        };
        let ref_display = |display_byte: usize| -> usize {
            let mut clamped = display_byte.min(len);
            while clamped > 0 && !text.is_char_boundary(clamped) {
                clamped -= 1;
            }
            if clamped == 0 || clamped == len {
                return clamped;
            }
            if text.grapheme_indices(true).any(|(i, _)| i == clamped) {
                return clamped;
            }
            let prev = ref_prev(clamped);
            let next = ref_next(clamped);
            if clamped - prev <= next - clamped {
                prev
            } else {
                next
            }
        };
        let ref_to_u16 = |utf8_offset: usize| -> usize {
            let mut u16_off = 0;
            let mut u8_cnt = 0;
            for ch in text.chars() {
                if u8_cnt >= utf8_offset {
                    break;
                }
                u8_cnt += ch.len_utf8();
                u16_off += ch.len_utf16();
            }
            u16_off
        };

        for pos in 0..=len + 4 {
            assert_eq!(
                buf.raw_prev_grapheme_boundary(pos),
                ref_prev(pos),
                "prev@{pos}"
            );
            assert_eq!(
                buf.raw_next_grapheme_boundary(pos),
                ref_next(pos),
                "next@{pos}"
            );
            assert_eq!(
                buf.content_offset_from_display(pos),
                ref_display(pos),
                "disp@{pos}"
            );
            assert_eq!(buf.offset_to_utf16(pos), ref_to_u16(pos), "u16@{pos}");
        }
        let max_u16 = ref_to_u16(len) + 3;
        for u16_s in 0..=max_u16 {
            for u16_e in u16_s..=max_u16 {
                let expected = utf16_to_utf8_in(text, u16_s)..utf16_to_utf8_in(text, u16_e);
                assert_eq!(
                    buf.range_from_utf16(&(u16_s..u16_e)),
                    expected,
                    "from_u16 {u16_s}..{u16_e}"
                );
                assert_eq!(
                    buf.range_to_utf16(&expected),
                    ref_to_u16(expected.start)..ref_to_u16(expected.end),
                );
            }
        }

        // Large 256 KB note: verify O(1) grapheme/UTF-16 performance and incremental ascii_prefix_len
        // across edits and undo/redo roundtrips.
        let large_ascii = "Line 0123456789abcdef\n".repeat(12_000); // ~264 KB
        let mut doc = TextInputState::document(large_ascii.clone(), false, 512 * 1024);
        assert_eq!(doc.ascii_prefix_len, doc.text().len());

        let start = std::time::Instant::now();
        let tail = doc.text().len();
        for _ in 0..5_000 {
            assert_eq!(doc.raw_prev_grapheme_boundary(tail), tail - 1);
            assert_eq!(doc.raw_next_grapheme_boundary(tail - 5), tail - 4);
            assert_eq!(doc.content_offset_from_display(tail - 3), tail - 3);
            assert_eq!(doc.offset_to_utf16(tail - 7), tail - 7);
            assert_eq!(
                doc.range_from_utf16(&(tail - 20..tail - 2)),
                tail - 20..tail - 2
            );
        }
        assert!(
            start.elapsed() < std::time::Duration::from_millis(250),
            "256 KB O(1) operations took too long: {:?}",
            start.elapsed()
        );

        // Splice non-ASCII at middle, undo, redo, and replace back to ASCII.
        let mid = 130_000;
        doc.selected_range = mid..mid;
        doc.insert_paste("中👩🏽‍💻");
        assert_eq!(doc.ascii_prefix_len, mid);
        assert_eq!(doc.offset_to_utf16(mid), mid);
        assert_eq!(
            doc.offset_to_utf16(doc.text().len()),
            utf16_to_utf8_in(doc.text(), usize::MAX).min(doc.text().encode_utf16().count())
        );
        let edited = doc.text().to_owned();
        assert!(doc.undo());
        assert_eq!(doc.text(), large_ascii);
        assert_eq!(doc.ascii_prefix_len, large_ascii.len());
        assert!(doc.redo());
        assert_eq!(doc.text(), edited);
        assert_eq!(doc.ascii_prefix_len, mid);
    }

    #[test]
    fn replace_and_mark_utf16_empty_deletion_and_ime_cancel_revisions() {
        // (a) Deleting a non-empty selection via `replace_and_mark_utf16(..., "", ...)` bumps revision.
        let mut sel_del = TextInputState::document("hello world".into(), false, 1024);
        assert_eq!(sel_del.area.as_ref().unwrap().revision, 0);
        sel_del.selected_range = 6..11;
        sel_del.replace_and_mark_utf16(None, "", None);
        assert_eq!(sel_del.text(), "hello ");
        assert_eq!(sel_del.marked_range, None);
        assert_eq!(sel_del.area.as_ref().unwrap().revision, 1);
        assert!(sel_del.undo());
        assert_eq!(sel_del.text(), "hello world");

        // (b) Starting IME composition over a non-empty selection and clearing preedit with `""`
        // bumps revision and keeps a single undo step back to the pre-selection text.
        let mut ime_over_sel = TextInputState::document("hello world".into(), false, 1024);
        ime_over_sel.selected_range = 6..11;
        ime_over_sel.replace_and_mark_utf16(None, "ni", Some(2..2));
        assert_eq!(ime_over_sel.text(), "hello ni");
        assert_eq!(ime_over_sel.marked_range, Some(6..8));
        assert_eq!(ime_over_sel.area.as_ref().unwrap().revision, 0);
        ime_over_sel.replace_and_mark_utf16(None, "", None);
        assert_eq!(ime_over_sel.text(), "hello ");
        assert_eq!(ime_over_sel.marked_range, None);
        assert_eq!(ime_over_sel.area.as_ref().unwrap().revision, 1);
        assert!(ime_over_sel.undo());
        assert_eq!(ime_over_sel.text(), "hello world");

        // (c) Starting IME over an empty cursor and cancelling with `""` pops undo and leaves
        // `area.revision == 0` (clean document).
        let mut cancel_empty = TextInputState::document("hello".into(), false, 1024);
        let second_doc = TextInputState::document("hello".into(), false, 1024);
        assert_ne!(
            cancel_empty.area.as_ref().unwrap().instance_id,
            second_doc.area.as_ref().unwrap().instance_id
        );
        assert_eq!(cancel_empty.area.as_ref().unwrap().revision, 0);
        cancel_empty.replace_and_mark_utf16(None, "ni", Some(2..2));
        assert_eq!(cancel_empty.marked_range, Some(5..7));
        cancel_empty.replace_and_mark_utf16(None, "", None);
        assert_eq!(cancel_empty.text(), "hello");
        assert_eq!(cancel_empty.marked_range, None);
        assert_eq!(cancel_empty.area.as_ref().unwrap().revision, 0);
        assert!(!cancel_empty.undo());

        // Direct empty no-op with no prior marked range also leaves revision and undo stack intact.
        cancel_empty.replace_and_mark_utf16(None, "", None);
        assert_eq!(cancel_empty.area.as_ref().unwrap().revision, 0);
    }
}
