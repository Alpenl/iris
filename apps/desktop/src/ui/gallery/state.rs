//! Selection, scrolling and the sidebar's live width belong to one window.
//! The list holds no paths, playback handles, thumbnails or decoded frames.
use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, HashSet},
    ops::Range,
    rc::Rc,
    sync::atomic::{AtomicU64, Ordering},
};

#[derive(Default)]
struct Rendered {
    bounds: Cell<(usize, usize)>,
    deferred: Cell<bool>,
    nodes: RefCell<HashMap<usize, u64>>,
}

/// A mount survives ordinary redraws, never a remount or a projection change.
#[derive(Clone, Default)]
pub struct Mount(Rc<Rendered>);

impl Mount {
    pub fn same(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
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

#[derive(Default)]
pub struct Rows {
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
    mark_ids: Option<HashSet<u64>>,
    query_ids: Option<HashSet<u64>>,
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
        if self.covers() { 48. } else { 28. }
    }

    /// Frozen 56px cards, 4px gaps, 10px frame. Reserve another 30px for
    /// the keyboard-accessible close button. Center on the selected occurrence.
    pub fn strip_range(&self, width: f32) -> std::ops::Range<usize> {
        let Some(cursor) = self.cursor.filter(|_| width.is_finite()) else {
            return 0..0;
        };
        let available = width - 30.;
        let fit = ((available - 6.) / 60.).floor() as usize;
        let count = (((available - 32.) / 60.).floor().clamp(3., 11.) as usize)
            .min(fit)
            .min(self.len());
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

    /// Preserve shuffle and queue order without expanding the visible selection.
    pub fn retain_visible_photos(&self, order: &mut Vec<usize>) {
        let slots: HashSet<_> = self
            .visible
            .iter()
            .map(|&i| self.source[i])
            .filter(|row| row.photo)
            .map(|row| row.slot)
            .collect();
        order.retain(|slot| slots.contains(slot));
    }

    fn project(&mut self) {
        self.visible.clear();
        let mut photo_count = 0usize;
        let mut has_covers = false;
        let mut target_row = None;
        for (i, row) in self.source.iter().enumerate() {
            let kind_ok = match self.filter {
                Filter::All => true,
                Filter::Media => !row.photo,
                Filter::Photos => {
                    row.photo
                        && self
                            .mark_ids
                            .as_ref()
                            .is_none_or(|ids| ids.contains(&row.id))
                }
            };
            if kind_ok
                && self
                    .query_ids
                    .as_ref()
                    .is_none_or(|ids| ids.contains(&row.id))
            {
                let vis_idx = self.visible.len();
                self.visible.push(i);
                if row.photo {
                    photo_count += 1;
                }
                has_covers |= row.pictured();
                if target_row.is_none() && Some(row.slot) == self.target {
                    target_row = Some(vis_idx);
                }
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
        self.mark_ids = None;
        self.refine(next, top)
    }

    pub fn filter_query(&mut self, matching: Option<&HashSet<u64>>, top: f32) -> f32 {
        let anchor = self.anchor(top);
        self.query_ids = matching.cloned();
        self.project();
        self.position(anchor)
    }

    pub fn source_rows(&self) -> &[Row] {
        &self.source
    }

    pub fn filter_marked(&mut self, matching: &HashSet<u64>, top: f32) -> f32 {
        self.mark_ids = Some(matching.clone());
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
        self.mark_ids = None;
        self.query_ids = None;
        self.project();
        Some(self.position(self.anchors[self.filter as usize]))
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Mode {
    Docked,
    Side,
    Bottom,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Layout {
    pub mode: Mode,
    pub width: f32,
    pub maximum: f32,
}

impl Layout {
    pub fn insets(self, right: bool) -> [f32; 2] {
        let mut sides = [0.; 2];
        if self.mode == Mode::Docked {
            sides[usize::from(right)] = self.width;
        }
        sides
    }
}

struct Resize {
    start: f32,
    initial: f32,
    width: f32,
    maximum: f32,
}

#[derive(Default)]
pub struct Dock {
    pub right: bool,
    manual: Option<f32>,
    resize: Option<Resize>,
}

impl Dock {
    // Frozen shell breakpoints and automatic widths at standard UI scale.
    pub fn layout(&self, [width, height]: [f32; 2], floating: bool, compact: bool) -> Layout {
        if width < 560. || height > width * 1.25 {
            return Layout {
                mode: Mode::Bottom,
                width,
                maximum: width,
            };
        }
        let (mode, max) = if floating {
            (Mode::Side, width - 64.)
        } else if width < 824. {
            (Mode::Side, 300.)
        } else {
            (Mode::Docked, (width * 0.33).min(width - 480.))
        };
        let auto = (width * 0.235)
            .clamp(272., if compact { 360. } else { 384. })
            .round();
        let requested = self
            .resize
            .as_ref()
            .map(|d| d.width)
            .or(self.manual)
            .unwrap_or(auto);
        Layout {
            mode,
            width: requested.min(max),
            maximum: max.min(520.),
        }
    }

    pub fn resizing(&self) -> bool {
        self.resize.is_some()
    }

    pub fn set_width(&mut self, width: f32, layout: Layout) {
        if width.is_finite() && layout.mode != Mode::Bottom {
            self.cancel();
            let next = width.clamp(216., layout.maximum);
            if next != layout.width {
                self.manual = Some(next);
            }
        }
    }

    pub fn auto(&mut self) {
        self.resize = None;
        self.manual = None;
    }

    pub fn begin(&mut self, x: f32, layout: Layout) {
        if layout.mode != Mode::Bottom && x.is_finite() {
            self.resize = Some(Resize {
                start: x,
                initial: layout.width,
                width: layout.width,
                maximum: layout.maximum,
            });
        }
    }

    pub fn drag(&mut self, x: f32) -> bool {
        let Some(active) = &mut self.resize else {
            return false;
        };
        if !x.is_finite() {
            return false;
        }
        let delta = if self.right {
            active.start - x
        } else {
            x - active.start
        };
        active.width = (active.initial + delta).clamp(216., active.maximum);
        true
    }

    pub fn finish(&mut self) {
        if let Some(active) = self.resize.take()
            && active.width != active.initial
        {
            self.manual = Some(active.width);
        }
    }

    pub fn cancel(&mut self) -> bool {
        self.resize.take().is_some()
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
