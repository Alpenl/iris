//! Selection and scrolling belong to one window.
//! The list holds no paths, playback handles, thumbnails or decoded frames.
use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, HashSet},
    ops::Range,
    rc::Rc,
    sync::atomic::{AtomicU64, Ordering},
};

static NEXT_MOUNT_ID: AtomicU64 = AtomicU64::new(1);

/// Width of a card in the filmstrip and the space between two.
pub const CARD: f32 = 72.;
pub const CARD_GAP: f32 = 8.;

struct Rendered {
    id: u64,
    bounds: Cell<(usize, usize)>,
    deferred: Cell<bool>,
    nodes: RefCell<HashMap<usize, u64>>,
}

impl Default for Rendered {
    fn default() -> Self {
        Self {
            id: NEXT_MOUNT_ID.fetch_add(1, Ordering::Relaxed),
            bounds: Cell::new((0, 0)),
            deferred: Cell::new(false),
            nodes: RefCell::new(HashMap::new()),
        }
    }
}

/// A mount survives ordinary redraws, never a remount or a projection change.
#[derive(Clone, Default)]
pub struct Mount(Rc<Rendered>);

impl Mount {
    pub fn same(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }

    pub fn id(&self) -> u64 {
        self.0.id
    }

    /// AccessKit resolves even an old action against the *current* tree by
    /// node id. Keep a node across redraws, never across a gap in visibility.
    /// The stable occurrence id remains the public automation id.
    pub fn option_node(&self, index: usize) -> u64 {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        *self
            .0
            .nodes
            .borrow_mut()
            .entry(index)
            .or_insert_with(|| NEXT.fetch_add(1, Ordering::Relaxed))
    }

    /// A frame can lay out the list more than once. Register at most one
    /// deferred callback, which will consume the most recent real layout.
    pub fn stage(&self, range: Range<usize>) -> bool {
        self.0
            .nodes
            .borrow_mut()
            .retain(|index, _| range.contains(index));
        self.0.bounds.set((range.start, range.end));
        !self.0.deferred.replace(true)
    }

    pub fn layout(&self) -> Range<usize> {
        self.0.deferred.set(false);
        let (start, end) = self.0.bounds.get();
        start..end
    }

    pub fn contains(&self, index: usize) -> bool {
        let (start, end) = self.0.bounds.get();
        (start..end).contains(&index)
    }

    /// Receiving an action must never allocate a node for a recycled row.
    pub fn accepts_node(&self, index: usize, node: u64) -> bool {
        self.contains(index) && self.0.nodes.borrow().get(&index) == Some(&node)
    }

    pub fn pending(&self) -> bool {
        self.0.deferred.get()
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Row {
    pub id: u64,
    /// Lookup in this immutable source snapshot. Not an element identity.
    pub slot: usize,
    pub photo: bool,
    pub video: bool,
}

impl Row {
    /// Photos show themselves, videos show one of their frames.
    pub fn pictured(self) -> bool {
        self.photo || self.video
    }
}

#[derive(Clone, Copy)]
pub enum Pick {
    Select(u64),
    Click(u64),
    Enter,
}

impl Pick {
    pub fn accepts(self, mount: &Mount, rows: &Rows, index: usize, row: Row) -> bool {
        rows.at(index) == Some(row)
            && match self {
                Self::Select(node) | Self::Click(node) => mount.accepts_node(index, node),
                // A key can select the last item and activate it before the
                // next paint has revealed it. There is no retained UI node.
                Self::Enter => rows.cursor == Some(index),
            }
    }

    pub fn opens(self) -> bool {
        !matches!(self, Self::Select(_))
    }
}

#[derive(Default)]
pub struct Wheel {
    horizontal: bool,
    residual: f32,
}

impl Wheel {
    /// Preserve sub-step precision without carrying a reversal or a different
    /// axis into the next gesture. One event can move at most one full strip.
    pub fn step(&mut self, x: f32, y: f32) -> isize {
        if !x.is_finite() || !y.is_finite() {
            self.residual = 0.;
            return 0;
        }
        let horizontal = x.abs() > y.abs();
        let delta = if horizontal { -x } else { -y };
        if delta == 0. {
            return 0;
        }
        if self.horizontal != horizontal || delta.signum() != self.residual.signum() {
            self.residual = 0.;
        }
        self.horizontal = horizontal;
        self.residual = (self.residual + delta).clamp(-396., 396.);
        let count = (self.residual / 36.) as isize;
        self.residual %= 36.;
        count
    }
}

#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
pub enum Filter {
    #[default]
    All,
    Photos,
    Media,
}

#[derive(Clone, Copy)]
struct Anchor {
    id: u64,
    inset: f32,
}

#[inline]
fn bit_set(bits: &mut [u64], index: usize) {
    bits[index >> 6] |= 1u64 << (index & 63);
}

pub fn lowercase_query(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_ascii() {
        trimmed.to_ascii_lowercase()
    } else {
        trimmed.chars().flat_map(char::to_lowercase).collect()
    }
}

/// Zero-allocation case-insensitive substring check using a two-endpoint raw
/// byte scan for ASCII queries and a reusable scratch buffer for Unicode.
pub fn contains_case_insensitive(
    haystack: &str,
    needle_lower: &str,
    lower_buf: &mut String,
) -> bool {
    let n = needle_lower.as_bytes();
    if n.is_empty() {
        return true;
    }
    let h = haystack.as_bytes();
    if needle_lower.is_ascii() {
        if n.len() > h.len() {
            return false;
        }
        if n.len() == 1 {
            let lo = n[0];
            let hi = lo.to_ascii_uppercase();
            if h.contains(&lo) || (hi != lo && h.contains(&hi)) {
                return true;
            }
        } else {
            let (first_lo, first_hi) = (n[0], n[0].to_ascii_uppercase());
            let last_idx = n.len() - 1;
            let (last_lo, last_hi) = (n[last_idx], n[last_idx].to_ascii_uppercase());
            let mid = &n[1..last_idx];
            let end = h.len() - n.len();
            let mut i = 0;
            while i <= end {
                let b = h[i];
                if b == first_lo || b == first_hi {
                    let e = h[i + last_idx];
                    if (e == last_lo || e == last_hi)
                        && h[i + 1..i + last_idx].eq_ignore_ascii_case(mid)
                    {
                        return true;
                    }
                }
                i += 1;
            }
        }
        // Across all of Unicode, only U+0130 (C4 B0) and U+212A (E2 84 AA)
        // lowercase from non-ASCII bytes into ASCII bytes.
        if haystack.is_ascii() || (!h.contains(&0xC4) && !h.contains(&0xE2)) {
            return false;
        }
    } else if haystack.is_ascii() {
        return false;
    }
    lower_buf.clear();
    lower_buf.extend(haystack.chars().flat_map(char::to_lowercase));
    lower_buf.contains(needle_lower)
}

#[derive(Default)]
pub struct Rows {
    revision: u64,
    source: Vec<Row>,
    id_index: HashMap<u64, usize>,
    slots_sorted: bool,
    visible: Vec<usize>,
    pub filter: Filter,
    pub source_has_photos: bool,
    source_has_non_photos: bool,
    pub has_photos: bool,
    pub has_covers: bool,
    pub photo_count: usize,
    pub compact: bool,
    /// The explicit selection can be hidden by a temporary filter.
    wanted: Option<u64>,
    pub cursor: Option<usize>,
    target: Option<usize>,
    target_row: Option<usize>,
    mark_bits: Option<Vec<u64>>,
    query_bits: Option<Vec<u64>>,
    anchors: [Option<Anchor>; 3],
    pub moved: bool,
}

pub fn destination(
    current: usize,
    count: usize,
    height: f32,
    row_height: f32,
    key: &str,
) -> Option<usize> {
    let last = count.checked_sub(1)?;
    if current > last {
        return None;
    }
    let page = ((height / row_height) as usize).saturating_sub(1).max(1);
    Some(match key {
        "home" => 0,
        "end" => last,
        "up" => current.saturating_sub(1),
        "down" => current.saturating_add(1).min(last),
        "pageup" => current.saturating_sub(page),
        "pagedown" => current.saturating_add(page).min(last),
        _ => return None,
    })
}

impl Rows {
    pub fn source_rows(&self) -> &[Row] {
        &self.source
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// No files were opened here, which a filter that hides all does not mean.
    pub fn empty(&self) -> bool {
        self.source.is_empty()
    }

    pub fn len(&self) -> usize {
        self.visible.len()
    }

    pub fn at(&self, index: usize) -> Option<Row> {
        self.source.get(*self.visible.get(index)?).copied()
    }

    pub fn selected(&self) -> Option<Row> {
        self.at(self.cursor?)
    }

    /// Audio has no covers, so a list of nothing else stays on short rows.
    pub fn covers(&self) -> bool {
        self.has_covers && !self.compact
    }

    /// Both kinds are present, or a filter already hides one of them.
    pub fn filterable(&self) -> bool {
        self.filter != Filter::All || (self.source_has_photos && self.source_has_non_photos)
    }

    pub fn height(&self) -> f32 {
        if self.covers() { 80. } else { 40. }
    }

    /// The cards that fit beside each other, around the selected occurrence.
    pub fn strip_range(&self, width: f32) -> std::ops::Range<usize> {
        let Some(cursor) = self.cursor.filter(|_| width.is_finite()) else {
            return 0..0;
        };
        // Half a gap is saved by the last card, and the edges keep 20px each.
        let fit = ((width - 40. + CARD_GAP) / (CARD + CARD_GAP))
            .floor()
            .max(0.) as usize;
        let count = fit.min(11).min(self.len());
        let start = cursor.saturating_sub(count / 2).min(self.len() - count);
        start..start + count
    }

    fn source_slot_pos(&self, slot: usize) -> Option<usize> {
        if self.slots_sorted {
            let idx = self.source.partition_point(|row| row.slot < slot);
            (self.source.get(idx).is_some_and(|row| row.slot == slot)).then_some(idx)
        } else {
            self.source.iter().position(|row| row.slot == slot)
        }
    }

    pub fn photo_at_slot(&self, slot: usize) -> Option<Row> {
        let source_idx = self.source_slot_pos(slot)?;
        let row = self.source[source_idx];
        (row.photo && self.visible.binary_search(&source_idx).is_ok()).then_some(row)
    }

    pub fn target(&self) -> Option<usize> {
        self.target
    }

    pub fn target_row(&self) -> Option<usize> {
        self.target_row
    }

    pub fn select(&mut self, index: usize) -> bool {
        let Some(row) = self.at(index) else {
            return false;
        };
        self.wanted = Some(row.id);
        self.cursor = Some(index);
        self.moved = false;
        true
    }

    pub fn navigate(&mut self, key: &str, viewport: f32) -> Option<usize> {
        let next = destination(self.cursor?, self.len(), viewport, self.height(), key)?;
        self.select(next);
        Some(next)
    }

    /// Follow automatic advancement only when the user was following playback.
    /// A different cursor is a browsing choice, not a transport command.
    pub fn follow(&mut self, slot: Option<usize>) -> bool {
        let was_following = self
            .wanted
            .and_then(|id| self.id_index.get(&id).copied())
            .is_some_and(|i| Some(self.source[i].slot) == self.target);
        let Some(new) = slot.and_then(|s| self.source_slot_pos(s)) else {
            self.target = None;
            self.target_row = None;
            return false;
        };
        self.target = slot;
        self.target_row = if self.slots_sorted {
            self.visible.binary_search(&new).ok()
        } else {
            self.visible
                .iter()
                .position(|&i| Some(self.source[i].slot) == slot)
        };
        if !was_following {
            return false;
        }
        // Keep tracking hidden items too. The visible cursor can stay put
        // until a matching item arrives or the user makes another choice.
        self.wanted = Some(self.source[new].id);
        if let Some(index) = self.target_row {
            return self.select(index);
        }
        false
    }

    fn anchor(&self, top: f32) -> Option<Anchor> {
        let top = if top.is_finite() { top.max(0.) } else { 0. };
        let index = ((top / self.height()) as usize).min(self.len().checked_sub(1)?);
        Some(Anchor {
            id: self.at(index)?.id,
            inset: top - index as f32 * self.height(),
        })
    }

    fn closest(&self, id: u64) -> Option<usize> {
        let original = *self.id_index.get(&id)?;
        match self.visible.binary_search(&original) {
            Ok(at) => Some(at),
            Err(_) if self.visible.is_empty() => None,
            Err(0) => Some(0),
            Err(at) if at == self.len() => Some(at - 1),
            Err(at) if original - self.visible[at - 1] < self.visible[at] - original => {
                Some(at - 1)
            }
            Err(at) => Some(at),
        }
    }

    fn position(&self, anchor: Option<Anchor>) -> f32 {
        if let Some(saved) = anchor
            && let Some(index) = self.closest(saved.id)
        {
            return index as f32 * self.height() + saved.inset.min(self.height() - 1.);
        }
        self.cursor.unwrap_or_default() as f32 * self.height()
    }

    pub fn photos(&self) -> impl Iterator<Item = Row> + '_ {
        self.source.iter().copied().filter(|row| row.photo)
    }

    pub fn has_active_filter(&self) -> bool {
        self.filter != Filter::All || self.mark_bits.is_some() || self.query_bits.is_some()
    }

    fn ids_to_bits(&self, ids: &HashSet<u64>) -> Vec<u64> {
        let mut bits = vec![0u64; self.source.len().div_ceil(64)];
        for id in ids {
            if let Some(&idx) = self.id_index.get(id) {
                bit_set(&mut bits, idx);
            }
        }
        bits
    }

    /// Preserve shuffle and queue order without expanding the visible selection.
    pub fn retain_visible_photos(&self, order: &mut Vec<usize>) {
        if self.photo_count == 0 || order.is_empty() {
            order.clear();
            return;
        }
        let mut max_slot = 0usize;
        for &i in &self.visible {
            let row = self.source[i];
            if row.photo && row.slot > max_slot {
                max_slot = row.slot;
            }
        }
        if max_slot <= self.source.len().saturating_mul(4).max(4096) {
            let mut bits = vec![0u64; (max_slot + 1).div_ceil(64)];
            for &i in &self.visible {
                let row = self.source[i];
                if row.photo {
                    bits[row.slot >> 6] |= 1u64 << (row.slot & 63);
                }
            }
            order.retain(|&slot| slot <= max_slot && (bits[slot >> 6] >> (slot & 63)) & 1 != 0);
        } else {
            let mut slots = HashSet::with_capacity(self.photo_count);
            for &i in &self.visible {
                let row = self.source[i];
                if row.photo {
                    slots.insert(row.slot);
                }
            }
            order.retain(|slot| slots.contains(slot));
        }
    }

    fn project(&mut self) {
        self.revision = self.revision.wrapping_add(1);
        self.visible.clear();
        let (mut photo_count, mut has_covers, mut target_row) = (0usize, false, None);
        let (filter, target) = (self.filter, self.target);
        let mut emit = |i: usize, row: Row, visible: &mut Vec<usize>| {
            let ok = match filter {
                Filter::All => true,
                Filter::Media => !row.photo,
                Filter::Photos => row.photo,
            };
            if ok {
                let vis_idx = visible.len();
                visible.push(i);
                photo_count += usize::from(row.photo);
                has_covers |= row.pictured();
                if target_row.is_none() && Some(row.slot) == target {
                    target_row = Some(vis_idx);
                }
            }
        };
        let active_marks = (filter == Filter::Photos)
            .then_some(self.mark_bits.as_deref())
            .flatten();
        if active_marks.is_some() || self.query_bits.is_some() {
            let n = self.source.len();
            for w in 0..n.div_ceil(64) {
                let m = active_marks.map_or(!0u64, |b| b[w]);
                let q = self.query_bits.as_deref().map_or(!0u64, |b| b[w]);
                let (mut word, base) = (m & q, w << 6);
                while word != 0 {
                    let i = base + word.trailing_zeros() as usize;
                    word &= word - 1;
                    if i < n {
                        emit(i, self.source[i], &mut self.visible);
                    }
                }
            }
        } else {
            for (i, &row) in self.source.iter().enumerate() {
                emit(i, row, &mut self.visible);
            }
        }
        self.photo_count = photo_count;
        self.has_photos = photo_count > 0;
        self.has_covers = has_covers;
        self.target_row = target_row;
        self.cursor = self
            .wanted
            .and_then(|id| self.closest(id))
            .or_else(|| (!self.visible.is_empty()).then_some(0));
    }

    pub fn filter_to(&mut self, next: Filter, top: f32) -> f32 {
        self.mark_bits = None;
        self.refine(next, top)
    }

    pub fn clear_query(&mut self, top: f32) -> f32 {
        let anchor = self.anchor(top);
        self.query_bits = None;
        self.project();
        self.position(anchor)
    }

    #[cfg(test)]
    pub fn filter_query(&mut self, matching: Option<&HashSet<u64>>, top: f32) -> f32 {
        let anchor = self.anchor(top);
        self.query_bits = matching.map(|ids| self.ids_to_bits(ids));
        self.project();
        self.position(anchor)
    }

    pub fn filter_query_by(&mut self, top: f32, mut matches: impl FnMut(Row) -> bool) -> f32 {
        let anchor = self.anchor(top);
        let mut bits = vec![0u64; self.source.len().div_ceil(64)];
        for (i, &row) in self.source.iter().enumerate() {
            if matches(row) {
                bit_set(&mut bits, i);
            }
        }
        self.query_bits = Some(bits);
        self.project();
        self.position(anchor)
    }

    pub fn filter_marked(&mut self, matching: &HashSet<u64>, top: f32) -> f32 {
        self.mark_bits = Some(self.ids_to_bits(matching));
        self.refine(Filter::Photos, top)
    }

    fn refine(&mut self, next: Filter, top: f32) -> f32 {
        let anchor = self.anchor(top);
        if anchor.is_some() {
            self.anchors[self.filter as usize] = anchor;
        }
        self.filter = next;
        self.project();
        self.position(self.anchors[next as usize].or(anchor))
    }

    pub fn toggle_density(&mut self, top: f32) -> f32 {
        let anchor = self.anchor(top);
        self.compact = !self.compact;
        self.position(anchor)
    }

    /// After a reorder keep each viewport by occurrence. If a row disappeared
    /// prefer its next surviving neighbor in the *old* order, then its previous.
    pub fn replace(
        &mut self,
        next: Vec<Row>,
        target: Option<usize>,
        same_source: bool,
        top: f32,
    ) -> Option<f32> {
        let mut id_index = HashMap::with_capacity(next.len());
        let mut has_photos = false;
        let mut has_non_photos = false;
        let mut slots_sorted = true;
        let mut prev_slot = 0usize;
        let mut target_pos = None;
        for (i, row) in next.iter().enumerate() {
            if id_index.insert(row.id, i).is_some() {
                return None;
            }
            if i > 0 && row.slot <= prev_slot {
                slots_sorted = false;
            }
            prev_slot = row.slot;
            if target_pos.is_none() && Some(row.slot) == target {
                target_pos = Some(i);
            }
            if row.photo {
                has_photos = true;
            } else {
                has_non_photos = true;
            }
        }
        self.target = target_pos.and(target);
        self.moved = false;
        if same_source {
            self.anchors[self.filter as usize] = self.anchor(top);
            let survivor = |id| {
                if id_index.contains_key(&id) {
                    return Some(id);
                }
                let old = *self.id_index.get(&id)?;
                self.source[old + 1..]
                    .iter()
                    .chain(self.source[..old].iter().rev())
                    .find(|r| id_index.contains_key(&r.id))
                    .map(|r| r.id)
            };
            let wanted = self.wanted.and_then(survivor);
            self.moved = self.wanted != wanted;
            self.wanted = wanted;
            for (filter, anchor) in self.anchors.iter_mut().enumerate() {
                if let Some(old) = *anchor {
                    *anchor = survivor(old.id).map(|id| Anchor { id, ..old });
                    self.moved |= filter == self.filter as usize && !id_index.contains_key(&old.id);
                }
            }
        } else {
            self.anchors.fill(None);
            self.wanted = target_pos
                .map(|i| next[i].id)
                .or_else(|| next.first().map(|r| r.id));
        }
        self.source_has_photos = has_photos;
        self.source_has_non_photos = has_non_photos;
        self.slots_sorted = slots_sorted;
        self.source = next;
        self.id_index = id_index;
        self.mark_bits = None;
        self.query_bits = None;
        self.project();
        Some(self.position(self.anchors[self.filter as usize]))
    }
}

#[derive(Clone, Copy)]
pub struct Thumb {
    pub start: f32,
    pub size: f32,
    limit: f32,
    scale: f32,
    top: f32,
}

impl Thumb {
    pub fn new(height: f32, content: f32, top: f32) -> Option<Self> {
        if !height.is_finite()
            || !content.is_finite()
            || !top.is_finite()
            || height <= 21.
            || content <= height
        {
            return None;
        }
        let size = (height * height / content).clamp(20., height - 1.);
        let limit = content - height;
        let scale = limit / (height - size);
        let top = top.clamp(0., limit);
        Some(Self {
            start: top / scale,
            size,
            limit,
            scale,
            top,
        })
    }

    pub fn grab(self, origin: f32, pointer: f32) -> ScrollDrag {
        let inset = pointer - origin - self.start;
        // Clicking the track centers the thumb. Grabbing the thumb directly
        // keeps the exact finger offset, including a grab near its lower tip.
        let grab = if (0. ..=self.size).contains(&inset) {
            inset
        } else {
            self.size * 0.5
        };
        ScrollDrag {
            original: self.top,
            origin: origin + grab,
            thumb: self,
        }
    }
}

#[derive(Clone, Copy)]
pub struct ScrollDrag {
    pub original: f32,
    origin: f32,
    thumb: Thumb,
}

impl ScrollDrag {
    pub fn top(self, pointer: f32) -> f32 {
        if !pointer.is_finite() {
            return self.original;
        }
        ((pointer - self.origin) * self.thumb.scale).clamp(0., self.thumb.limit)
    }
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
