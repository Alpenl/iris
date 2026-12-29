//! Unified directory catalog model (`CatalogItem`), local directory view (`LocalDirectory`),
//! and decoupled playback queue (`PlayQueue`).

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

use crate::archive::ArchiveEntry;
use crate::library::{Entry, FolderEntry, Kind, SortBy, SortOrder, natural_cmp, sort_by_indices};
use crate::media_uri::MediaUri;
use crate::text::CaseInsensitiveNeedle;

/// Active sidebar page. Stored names belong to the preset format, independently
/// of the names presented in the UI or in the plugin API.
#[derive(Hash, Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub enum SidebarMode {
    #[serde(rename = "queue")]
    Playlist,
    #[default]
    #[serde(rename = "files")]
    Browse,
}

impl SidebarMode {
    pub const fn cycled(self) -> Self {
        match self {
            Self::Playlist => Self::Browse,
            Self::Browse => Self::Playlist,
        }
    }
}

/// Playable quality/variant descriptor independent of plugin transport schemas.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogVariant {
    pub id: String,
    pub label: String,
}

/// Active local folder browsing state, decoupled from playback [`crate::player::Session`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LocalDirectory {
    pub folder: Option<PathBuf>,
    pub entries: Vec<Entry>,
    pub subfolders: Vec<FolderEntry>,
}

impl LocalDirectory {
    pub fn folder(&self) -> Option<&Path> {
        self.folder.as_deref()
    }

    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    pub fn subfolders(&self) -> &[FolderEntry] {
        &self.subfolders
    }
}

/// Distinguishes navigable folders from playable/viewable media items.
#[derive(Clone, Debug, PartialEq)]
pub enum CatalogItemKind {
    Folder { folder_id: Option<String> },
    Media(Kind),
}

/// Unified directory item across local folders, `MediaSource` plugins, and favorites.
#[derive(Clone, Debug, PartialEq)]
pub struct CatalogItem {
    /// Stable playback, history, favorite and queue identity.
    pub uri: MediaUri,
    /// Only when a directory occurrence has a different key from the media it opens.
    pub source_row: Option<Box<MediaUri>>,
    /// A missing local favorite or a disabled provider row stays visible.
    pub unavailable: bool,
    pub name: String,
    pub kind: CatalogItemKind,
    pub size: u64,
    pub modified_secs: u64,
    pub duration: Option<f64>,
    pub subtitle: Option<String>,
    pub is_live: bool,
    pub variants: Vec<CatalogVariant>,
}

impl CatalogItem {
    /// Directory actions, thumbnails and navigation use the exact directory occurrence.
    pub fn row_uri(&self) -> &MediaUri {
        self.source_row.as_deref().unwrap_or(&self.uri)
    }

    pub fn from_local_folder(folder: &FolderEntry) -> Self {
        Self {
            uri: MediaUri::Local(folder.path.clone()),
            source_row: None,
            unavailable: false,
            name: folder.name.clone(),
            kind: CatalogItemKind::Folder { folder_id: None },
            size: 0,
            modified_secs: 0,
            duration: None,
            subtitle: None,
            is_live: false,
            variants: Vec::new(),
        }
    }

    pub fn from_local_entry(entry: &Entry) -> Self {
        Self {
            uri: MediaUri::Local(entry.path.clone()),
            source_row: None,
            unavailable: false,
            name: entry.name.clone(),
            kind: CatalogItemKind::Media(entry.kind),
            size: entry.size,
            modified_secs: entry.modified_secs,
            duration: None,
            subtitle: None,
            is_live: false,
            variants: Vec::new(),
        }
    }

    pub fn from_archive_entry(archive: &Path, entry: &ArchiveEntry) -> Self {
        Self {
            uri: MediaUri::archive(archive, &entry.entry_path),
            source_row: None,
            unavailable: false,
            name: entry.name.clone(),
            kind: CatalogItemKind::Media(entry.kind),
            size: entry.size,
            modified_secs: entry.modified_secs,
            duration: None,
            subtitle: None,
            is_live: false,
            variants: Vec::new(),
        }
    }

    pub fn is_folder(&self) -> bool {
        matches!(self.kind, CatalogItemKind::Folder { .. })
    }

    pub fn is_playable(&self) -> bool {
        !self.is_folder() && !self.unavailable
    }

    /// A user can retry a local file restored since the last scan. Automatic
    /// playback and queue insertion still require a playable row.
    pub fn can_open_media(&self) -> bool {
        !self.is_folder() && (!self.unavailable || self.uri.is_local())
    }

    pub fn media_kind(&self) -> Option<Kind> {
        match self.kind {
            CatalogItemKind::Media(k) => Some(k),
            CatalogItemKind::Folder { .. } => None,
        }
    }
}

impl From<&FolderEntry> for CatalogItem {
    fn from(folder: &FolderEntry) -> Self {
        Self::from_local_folder(folder)
    }
}

impl From<&Entry> for CatalogItem {
    fn from(entry: &Entry) -> Self {
        Self::from_local_entry(entry)
    }
}

/// Sorts `items` in-place, always keeping folders above media items.
/// `ascending = true` sorts in ascending order (`SortOrder::Asc`); `false` sorts descending.
pub fn sort_catalog_items(items: &mut [CatalogItem], by: SortBy, ascending: bool) {
    sort_by_indices(items, |a, b| match (a.is_folder(), b.is_folder()) {
        (true, false) => Ordering::Less,
        (false, true) => Ordering::Greater,
        (true, true) => {
            let ord = natural_cmp(&a.name, &b.name);
            if by == SortBy::Name && !ascending {
                ord.reverse()
            } else {
                ord
            }
        }
        (false, false) => {
            let ord = match by {
                SortBy::Name => natural_cmp(&a.name, &b.name),
                // The asynchronous date pass starts from this deterministic tie order.
                SortBy::DateTaken => return natural_cmp(&a.name, &b.name),
                SortBy::Modified => a
                    .modified_secs
                    .cmp(&b.modified_secs)
                    .then_with(|| natural_cmp(&a.name, &b.name)),
                SortBy::Size => a
                    .size
                    .cmp(&b.size)
                    .then_with(|| natural_cmp(&a.name, &b.name)),
            };
            if ascending { ord } else { ord.reverse() }
        }
    });
}

/// Convenience wrapper accepting [`SortOrder`] directly.
pub fn sort_catalog_items_with_order(items: &mut [CatalogItem], by: SortBy, order: SortOrder) {
    sort_catalog_items(items, by, order == SortOrder::Asc);
}

/// Category / favorite filter applied to [`CatalogItem`] lists.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MediaFilter {
    #[default]
    All,
    Video,
    Photo,
    Audio,
    FavoritesOnly,
}

impl MediaFilter {
    /// Returns whether `item` passes this directory filter.
    ///
    /// Subfolders remain visible under media-type filters (`Video` / `Photo` / `Audio`)
    /// so folder navigation keeps working while non-matching media entries are hidden.
    pub fn matches_item(
        self,
        item: &CatalogItem,
        is_favorite: impl FnOnce(&MediaUri) -> bool,
    ) -> bool {
        match self {
            Self::All => true,
            Self::Video => item.is_folder() || item.media_kind() == Some(Kind::Video),
            Self::Photo => item.is_folder() || item.media_kind() == Some(Kind::Photo),
            Self::Audio => item.is_folder() || item.media_kind() == Some(Kind::Audio),
            Self::FavoritesOnly => is_favorite(&item.uri),
        }
    }
}

fn matches_needle_filter(
    item: &CatalogItem,
    needle: &CaseInsensitiveNeedle,
    media_filter: MediaFilter,
    is_favorite: impl Fn(&MediaUri) -> bool,
    scratch: &mut String,
) -> bool {
    if !media_filter.matches_item(item, is_favorite) {
        return false;
    }
    needle.matches_with_scratch(&item.name, scratch)
        || item
            .subtitle
            .as_deref()
            .is_some_and(|sub| needle.matches_with_scratch(sub, scratch))
}

/// Pure predicate checking whether `item` passes keyword `query`, `media_filter`, and `is_favorite`.
pub fn matches_catalog_filter(
    item: &CatalogItem,
    query: &str,
    media_filter: MediaFilter,
    is_favorite: impl Fn(&MediaUri) -> bool,
) -> bool {
    let needle = CaseInsensitiveNeedle::new(query.trim());
    let mut scratch = String::new();
    matches_needle_filter(item, &needle, media_filter, is_favorite, &mut scratch)
}

/// Filters `items` by keyword `query`, `media_filter`, and `is_favorite`.
pub fn filter_catalog_items(
    items: &[CatalogItem],
    query: &str,
    media_filter: MediaFilter,
    is_favorite: impl Fn(&MediaUri) -> bool,
) -> Vec<CatalogItem> {
    let needle = CaseInsensitiveNeedle::new(query.trim());
    let mut scratch = String::new();
    items
        .iter()
        .filter(|item| {
            matches_needle_filter(item, &needle, media_filter, &is_favorite, &mut scratch)
        })
        .cloned()
        .collect()
}

/// Keeps the first occurrence of each key in input order without cloning keys.
pub(crate) fn retain_first_by_key<T, K: Eq + std::hash::Hash + ?Sized>(
    items: &mut Vec<T>,
    key: impl Fn(&T) -> &K,
) {
    let mut seen = HashSet::with_capacity(items.len());
    let duplicates: Vec<_> = items
        .iter()
        .enumerate()
        .filter_map(|(i, item)| (!seen.insert(key(item))).then_some(i))
        .collect();
    if let Some(&first) = duplicates.first() {
        let mut duplicates = duplicates.into_iter().peekable();
        let mut index = first;
        items
            .extract_if(first.., |_| {
                let duplicate = duplicates.next_if_eq(&index).is_some();
                index += 1;
                duplicate
            })
            .for_each(drop);
    }
}

/// Single playable/viewable item inside [`PlayQueue`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueueItem {
    pub uri: MediaUri,
    pub title: String,
    pub kind: Kind,
}

impl QueueItem {
    pub fn new(uri: MediaUri, title: impl Into<String>, kind: Kind) -> Self {
        Self {
            uri,
            title: title.into(),
            kind,
        }
    }

    pub fn from_catalog_item(item: &CatalogItem) -> Option<Self> {
        Self::from_catalog_if(item, |_| true)
    }

    fn from_catalog_if(
        item: &CatalogItem,
        accept: impl FnOnce(&CatalogItem) -> bool,
    ) -> Option<Self> {
        if item.unavailable {
            return None;
        }
        let kind = item.media_kind()?;
        accept(item).then(|| Self::new(item.uri.clone(), &item.name, kind))
    }

    pub fn from_local_entry(entry: &Entry) -> Self {
        Self {
            uri: MediaUri::Local(entry.path.clone()),
            title: entry.name.clone(),
            kind: entry.kind,
        }
    }
}

/// Playback ordering policy for [`PlayQueue`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QueueOrder {
    #[default]
    Sequential,
    RepeatAll,
    Shuffle,
}

impl QueueOrder {
    pub const fn next(self) -> Self {
        match self {
            Self::Sequential => Self::RepeatAll,
            Self::RepeatAll => Self::Shuffle,
            Self::Shuffle => Self::Sequential,
        }
    }
}

fn splitmix64(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// Builds a deterministic Fisher-Yates permutation over `0..len` for `seed`.
pub fn build_shuffle_plan(len: usize, seed: u64) -> Vec<usize> {
    let mut plan: Vec<usize> = (0..len).collect();
    if len <= 1 {
        return plan;
    }
    let mut rng = seed ^ (len as u64).wrapping_mul(0xD6E8_FEB8_6659_FD93);
    for i in (1..len).rev() {
        let j = (splitmix64(&mut rng) as usize) % (i + 1);
        plan.swap(i, j);
    }
    plan
}

/// A new round must not replay the last track at the boundary we enter.
/// Forward navigation starts at the head, backward navigation at the tail.
pub fn build_shuffle_round(
    len: usize,
    seed: u64,
    current: Option<usize>,
    delta: isize,
) -> Vec<usize> {
    let mut plan = build_shuffle_plan(len, seed);
    if len >= 2 {
        let (edge, neighbor) = if delta < 0 {
            (len - 1, len - 2)
        } else {
            (0, 1)
        };
        if Some(plan[edge]) == current {
            plan.swap(edge, neighbor);
        }
    }
    plan
}

/// A committed permutation. The inverse is built on first lookup. Slot moves
/// update the affected range, while unrestricted edits discard the inverse.
#[derive(Clone, Debug, Default)]
pub struct ShuffleOrder {
    indices: Vec<usize>,
    slots: OnceLock<Vec<usize>>,
}

impl ShuffleOrder {
    pub fn new(len: usize, seed: u64) -> Self {
        Self::next(len, seed, None, 1)
    }

    pub fn next(len: usize, seed: u64, current: Option<usize>, delta: isize) -> Self {
        Self {
            indices: build_shuffle_round(len, seed, current, delta),
            slots: OnceLock::new(),
        }
    }

    pub fn slot(&self, index: usize) -> Option<usize> {
        if index >= self.len() {
            return None;
        }
        let slots = self.slots.get_or_init(|| {
            let mut slots = vec![0; self.len()];
            for (slot, &i) in self.indices.iter().enumerate() {
                slots[i] = slot;
            }
            slots
        });
        Some(slots[index])
    }

    fn move_slot(&mut self, from: usize, to: usize) {
        let start = from.min(to);
        let moved = &mut self.indices[start..=from.max(to)];
        if from < to {
            moved.rotate_left(1);
        } else {
            moved.rotate_right(1);
        }
        if let Some(slots) = self.slots.get_mut() {
            for (offset, &index) in moved.iter().enumerate() {
                slots[index] = start + offset;
            }
        }
    }

    fn edit(&mut self) -> &mut Vec<usize> {
        self.slots.take();
        &mut self.indices
    }
}

impl std::ops::Deref for ShuffleOrder {
    type Target = [usize];

    fn deref(&self) -> &Self::Target {
        &self.indices
    }
}

impl PartialEq for ShuffleOrder {
    fn eq(&self, other: &Self) -> bool {
        self.indices == other.indices
    }
}

impl Eq for ShuffleOrder {}

/// Step relative to a playlist slot or removal gap (which can be at `len`).
/// Only out-of-range wraparound needs wider arithmetic.
pub fn step_index(len: usize, slot: usize, delta: isize, wrap: bool) -> Option<usize> {
    slot.checked_add_signed(delta)
        .filter(|&i| i < len)
        .or_else(|| {
            (wrap && len != 0)
                .then(|| (slot as i128 + delta as i128).rem_euclid(len as i128) as usize)
        })
}

// A decoder may still finish while a newer request is being prepared.
// Each can target a different occurrence of the playing URI.
type PendingSelections<T> = [Option<T>; 2];
const PREPARING: usize = 0;
const ADMITTED: usize = 1;

/// Positions are in either base or shuffle order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct RemovalGaps {
    recent: Vec<(MediaUri, usize)>,
    pending: PendingSelections<usize>,
}

impl RemovalGaps {
    const LIMIT: usize = 16;

    fn get(&self, uri: &MediaUri) -> Option<usize> {
        self.recent
            .iter()
            .find(|(u, _)| u == uri)
            .map(|(_, slot)| *slot)
    }

    fn positions_mut(&mut self) -> impl Iterator<Item = &mut usize> {
        self.recent
            .iter_mut()
            .map(|(_, slot)| slot)
            .chain(self.pending.iter_mut().flatten())
    }

    fn shift_for_removal(&mut self, index: usize) {
        for slot in self.positions_mut() {
            if index < *slot {
                *slot -= 1;
            }
        }
    }

    fn shift_for_move(&mut self, from: usize, to: usize) {
        for slot in self.positions_mut() {
            if from < to && *slot > from && *slot <= to {
                *slot -= 1;
            } else if to < from && *slot >= to && *slot <= from {
                // The row at the gap is its successor. Moving that row
                // earlier crosses the gap just like any later row does.
                *slot += 1;
            }
        }
    }

    fn shift_for_insert(&mut self, index: usize, count: usize) {
        for slot in self.positions_mut() {
            if *slot >= index {
                *slot += count;
            }
        }
    }

    fn insert_next(&mut self, current: Option<&MediaUri>, index: usize) {
        self.shift_for_insert(index, 1);
        if let Some((_, slot)) = self.recent.iter_mut().find(|(u, _)| Some(u) == current) {
            *slot = index;
        }
    }

    fn remember(&mut self, uri: &MediaUri, index: usize, cursor: Option<&MediaUri>) {
        if cursor == Some(uri) && self.get(uri).is_some() {
            return;
        }
        self.recent.retain(|(u, _)| u != uri);
        if self.recent.len() >= Self::LIMIT {
            self.recent
                .remove(usize::from(Some(&self.recent[0].0) == cursor));
        }
        self.recent.push((uri.clone(), index));
    }
}

fn resolve_step_slot(
    len: usize,
    cur_slot: Option<usize>,
    gap: Option<usize>,
    delta: isize,
    wrap: bool,
) -> Option<usize> {
    if len == 0 {
        return None;
    }
    let (slot, offset) = if let Some(slot) = cur_slot {
        (slot, delta)
    } else if delta == 0 {
        return None;
    } else if let Some(slot) = gap {
        (slot, delta - isize::from(delta > 0))
    } else {
        return Some(if delta < 0 { len - 1 } else { 0 });
    };
    step_index(len, slot, offset, wrap)
}

/// Independent playback queue decoupled from the currently browsed sidebar directory.
/// Supports mixed local, HTTP(S), and `MediaSource` plugin items.
#[derive(Clone, Debug, Default, Serialize)]
pub struct PlayQueue {
    /// Window-local edit stamp. Never part of the persisted queue or its value equality.
    #[serde(skip)]
    revision: u64,
    items: Vec<QueueItem>,
    order: QueueOrder,
    /// O(1) lookup index from `MediaUri` to its index in `items`.
    #[serde(skip)]
    uri_index: HashMap<MediaUri, usize>,
    /// Deterministic seed driving [`QueueOrder::Shuffle`] without mutating user's base `items`.
    #[serde(skip)]
    shuffle_seed: u64,
    /// Permuted indices into `items` (always a bijection over `0..items.len()` while shuffled).
    #[serde(skip)]
    shuffle_plan: ShuffleOrder,
    /// The selected occurrence can outlive its row. Its removal gap remains
    /// authoritative even if another row with the same URI is inserted.
    #[serde(skip)]
    cursor: Option<MediaUri>,
    #[serde(skip)]
    pending: PendingSelections<MediaUri>,
    /// Insertion points left by recent removals, preserving the active item's anchor across consecutive deletes.
    #[serde(skip)]
    removed: RemovalGaps,
    /// Shuffle-slot anchors left by recent removals while in [`QueueOrder::Shuffle`].
    #[serde(skip)]
    removed_shuffle: RemovalGaps,
}

impl<'de> Deserialize<'de> for PlayQueue {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        struct WirePlayQueue {
            items: Vec<QueueItem>,
            #[serde(default)]
            order: QueueOrder,
        }

        let wire = WirePlayQueue::deserialize(deserializer)?;
        let mut queue = Self::new();
        queue.extend(wire.items);
        queue.set_order_with_seed(wire.order, 0);
        queue.revision = 0;
        Ok(queue)
    }
}

impl PartialEq for PlayQueue {
    fn eq(&self, other: &Self) -> bool {
        self.items == other.items
            && self.order == other.order
            && self.shuffle_seed == other.shuffle_seed
            && self.shuffle_plan == other.shuffle_plan
            && self.cursor == other.cursor
            && self.removed == other.removed
            && self.removed_shuffle == other.removed_shuffle
    }
}

impl Eq for PlayQueue {}

impl PlayQueue {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn invalidate_rows(&mut self) {
        self.revision = self.revision.wrapping_add(1);
    }

    /// Replace all runtime queue state while preserving the window's revision lineage.
    pub fn replace(&mut self, mut queue: Self) {
        queue.revision = self.revision.wrapping_add(1);
        queue.pending = std::mem::take(&mut self.pending);
        for (stage, selection) in queue.pending.iter().enumerate() {
            // A replacement can keep a live selection, but a previously deleted
            // occurrence cannot be revived by inserting the same URI again.
            let detached = self.removed.pending[stage].is_some()
                || selection.as_ref().is_some_and(|uri| !queue.contains(uri));
            queue.removed.pending[stage] = detached.then_some(0);
            queue.removed_shuffle.pending[stage] =
                (detached && queue.order == QueueOrder::Shuffle).then_some(0);
        }
        *self = queue;
    }

    /// The currently committed permutation, without advancing or starting a round.
    pub fn shuffle_order(&self) -> Option<&[usize]> {
        (self.order == QueueOrder::Shuffle).then_some(&self.shuffle_plan)
    }

    /// Display position of a base index in the current order.
    pub fn slot_of(&self, index: usize) -> Option<usize> {
        if self.order == QueueOrder::Shuffle {
            self.shuffle_plan.slot(index)
        } else {
            (index < self.len()).then_some(index)
        }
    }

    pub fn items(&self) -> &[QueueItem] {
        &self.items
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn get(&self, index: usize) -> Option<&QueueItem> {
        self.items.get(index)
    }

    pub fn order(&self) -> QueueOrder {
        self.order
    }

    /// Switches queue playback order while preserving user's base item order.
    pub fn set_order(&mut self, order: QueueOrder) {
        let seed = if order == QueueOrder::Shuffle {
            self.shuffle_seed.wrapping_add(1)
        } else {
            self.shuffle_seed
        };
        self.set_order_with_seed(order, seed);
    }

    /// Switches queue playback order with an explicit deterministic seed (useful for tests).
    pub fn set_order_with_seed(&mut self, order: QueueOrder, seed: u64) {
        if self.order != order || order == QueueOrder::Shuffle {
            self.invalidate_rows();
        }
        self.order = order;
        self.shuffle_seed = seed;
        if order == QueueOrder::Shuffle {
            self.rebuild_shuffle_plan();
        } else {
            self.shuffle_plan.edit().clear();
            self.removed_shuffle = RemovalGaps::default();
        }
    }

    pub fn cycle_order(&mut self) -> QueueOrder {
        let next = self.order.next();
        self.set_order(next);
        next
    }

    fn rebuild_shuffle_plan(&mut self) {
        self.shuffle_plan = ShuffleOrder::new(self.len(), self.shuffle_seed);
        self.removed_shuffle = RemovalGaps::default();
    }

    fn shuffle_insert_slot_after(&self, current: Option<&MediaUri>) -> usize {
        let Some(cur) = current else {
            return 0;
        };
        if let Some(cur_base) = self.current_position(cur)
            && let Some(cur_slot) = self.shuffle_plan.iter().position(|&ix| ix == cur_base)
        {
            return cur_slot + 1;
        }
        if let Some(slot) = self.removed_shuffle.get(cur) {
            return slot.min(self.shuffle_plan.len());
        }
        0
    }

    fn place_in_shuffle_after(&mut self, current: Option<&MediaUri>, target_base: usize) {
        if let Some(old_slot) = self.shuffle_plan.iter().position(|&ix| ix == target_base) {
            self.shuffle_plan.edit().remove(old_slot);
            self.removed_shuffle.shift_for_removal(old_slot);
        }
        let dest_slot = self.shuffle_insert_slot_after(current);
        self.shuffle_plan.edit().insert(dest_slot, target_base);
        self.removed_shuffle.insert_next(current, dest_slot);
    }

    pub fn position_of(&self, uri: &MediaUri) -> Option<usize> {
        self.uri_index.get(uri).copied()
    }

    /// Remember the selected row during asynchronous preparation without
    /// changing which item is currently playing. Cancellation drops the request.
    pub fn prepare_selection(&mut self, uri: Option<&MediaUri>) {
        self.pending[PREPARING] = uri.filter(|uri| self.contains(uri)).cloned();
        self.removed.pending[PREPARING] = None;
        self.removed_shuffle.pending[PREPARING] = None;
    }

    pub fn preparing_selection(&self) -> Option<&MediaUri> {
        self.pending[PREPARING].as_ref()
    }

    /// Reserve the prepared occurrence until the decoder confirms or fails.
    /// The current cursor and its removal gap remain in effect meanwhile.
    pub fn admit_selection(&mut self) {
        self.pending[ADMITTED] = self.pending[PREPARING].take();
        self.removed.pending[ADMITTED] = self.removed.pending[PREPARING].take();
        self.removed_shuffle.pending[ADMITTED] = self.removed_shuffle.pending[PREPARING].take();
    }

    pub fn admitted_selection(&self) -> Option<&MediaUri> {
        self.pending[ADMITTED].as_ref()
    }

    pub fn admitted_gap(&self, uri: &MediaUri) -> bool {
        self.admitted_selection() == Some(uri) && self.removed.pending[ADMITTED].is_some()
    }

    /// Immediately select the prepared row for opens that reserve the cursor at admission.
    pub fn select_prepared(&mut self, uri: &MediaUri) -> bool {
        self.admit_selection();
        self.finish_admission(Some(uri))
    }

    /// Select the surviving row or the gap it left. Failure releases only this request.
    pub fn finish_admission(&mut self, loaded: Option<&MediaUri>) -> bool {
        let selected = self.pending[ADMITTED].take();
        let base = self.removed.pending[ADMITTED].take();
        let shuffle = self.removed_shuffle.pending[ADMITTED].take();
        let Some(uri) = loaded else { return false };
        if selected.as_ref() == Some(uri)
            && let Some(position) = base
        {
            self.select(Some(uri.clone()));
            self.removed.remember(uri, position, self.cursor.as_ref());
            if self.order == QueueOrder::Shuffle {
                self.removed_shuffle
                    .remember(uri, shuffle.unwrap_or(0), self.cursor.as_ref());
            }
        } else if self.contains(uri) {
            self.select(Some(uri.clone()));
        } else {
            return false;
        }
        true
    }

    /// Select the live occurrence, releasing any earlier gap for this URI.
    pub fn select(&mut self, uri: Option<MediaUri>) {
        if let Some(uri) = &uri {
            self.removed.recent.retain(|(u, _)| u != uri);
            self.removed_shuffle.recent.retain(|(u, _)| u != uri);
        }
        self.cursor = uri;
    }

    /// A manual opening may finish after its exact occurrence was deleted.
    /// Keep the existing gap, even if another occurrence now has this URI.
    pub fn select_removed(&mut self, uri: &MediaUri) -> bool {
        if self.removed.get(uri).is_none() {
            return false;
        }
        self.cursor = Some(uri.clone());
        true
    }

    /// A history click may refer to an item older than the bounded gap list.
    /// It still cannot claim a future alias. With no saved slot, resume at the head.
    pub fn select_detached(&mut self, uri: &MediaUri) {
        self.cursor = Some(uri.clone());
        self.removed.remember(uri, 0, self.cursor.as_ref());
        if self.order == QueueOrder::Shuffle {
            self.removed_shuffle.remember(uri, 0, self.cursor.as_ref());
        }
    }

    pub fn cursor(&self) -> Option<&MediaUri> {
        self.cursor.as_ref()
    }

    /// Navigation follows the selected occurrence. Editing and deduplication
    /// always use position_of, which locates the live row.
    pub fn current_position(&self, uri: &MediaUri) -> Option<usize> {
        if self.cursor() == Some(uri) && self.has_removal_gap(uri) {
            return None;
        }
        self.position_of(uri)
    }

    pub fn contains(&self, uri: &MediaUri) -> bool {
        self.position_of(uri).is_some()
    }

    /// A removed occurrence can still anchor a step even after the URI is reinserted.
    pub fn has_removal_gap(&self, uri: &MediaUri) -> bool {
        self.removed.get(uri).is_some()
    }

    pub fn owns_or_anchored(&self, uri: &MediaUri) -> bool {
        self.contains(uri) || self.has_removal_gap(uri)
    }

    /// Appends `item` if its `uri` is not already in the queue. Returns `true` if inserted.
    pub fn push(&mut self, item: QueueItem) -> bool {
        self.extend([item]) != 0
    }

    /// Append unique items. A shuffled queue randomizes only the new suffix.
    pub fn extend(&mut self, extra: impl IntoIterator<Item = QueueItem>) -> usize {
        self.insert_before(self.len(), extra)
    }

    /// Drop a batch before a live base row, preserving the drop order in
    /// both lists. Existing URIs stay in place and retain their grants.
    pub fn insert_before(
        &mut self,
        at: usize,
        extra: impl IntoIterator<Item = QueueItem>,
    ) -> usize {
        let start = self.len();
        if at > start {
            return 0;
        }
        let iter = extra.into_iter();
        let (lower, _) = iter.size_hint();
        self.items.reserve(lower);
        self.uri_index.reserve(lower);
        for item in iter {
            if let std::collections::hash_map::Entry::Vacant(slot) =
                self.uri_index.entry(item.uri.clone())
            {
                slot.insert(self.items.len());
                self.items.push(item);
            }
        }
        self.finish_insert(at, start)
    }

    /// Append the first accepted occurrence of each playable media URI.
    /// Rejected rows leave the target available for a later alias.
    pub fn extend_catalog_if<'a>(
        &mut self,
        rows: impl IntoIterator<Item = &'a CatalogItem>,
        mut accept: impl FnMut(&CatalogItem) -> bool,
    ) -> usize {
        let start = self.len();
        for row in rows {
            if let Some(item) =
                QueueItem::from_catalog_if(row, |row| !self.contains(&row.uri) && accept(row))
            {
                self.uri_index.insert(item.uri.clone(), self.items.len());
                self.items.push(item);
            }
        }
        self.finish_insert(start, start)
    }

    /// Append playable catalog rows in display order, deduplicating by media URI.
    pub fn extend_catalog<'a>(&mut self, rows: impl IntoIterator<Item = &'a CatalogItem>) -> usize {
        // A fresh local directory normally has distinct URIs. Hash each only once.
        if self.is_empty() {
            return self.extend(rows.into_iter().filter_map(QueueItem::from_catalog_item));
        }
        self.extend_catalog_if(rows, |_| true)
    }

    fn finish_insert(&mut self, at: usize, start: usize) -> usize {
        let added = self.len() - start;
        if added == 0 {
            return 0;
        }
        self.invalidate_rows();
        if at == start {
            if self.order == QueueOrder::Shuffle {
                let suffix = build_shuffle_plan(added, self.shuffle_seed ^ start as u64);
                self.shuffle_plan
                    .edit()
                    .extend(suffix.into_iter().map(|i| i + start));
            }
            return added;
        }
        self.items[at..].rotate_right(added);
        for i in self.uri_index.values_mut() {
            if *i >= start {
                *i = at + (*i - start);
            } else if *i >= at {
                *i += added;
            }
        }
        self.removed.shift_for_insert(at, added);
        if self.order == QueueOrder::Shuffle {
            let slot = self.shuffle_plan.iter().position(|&i| i == at).unwrap();
            for i in self.shuffle_plan.edit() {
                if *i >= at {
                    *i += added;
                }
            }
            self.shuffle_plan.edit().splice(slot..slot, at..at + added);
            self.removed_shuffle.shift_for_insert(slot, added);
        }
        added
    }

    /// Replaces the entire queue from local [`Entry`] items.
    pub fn replace_from_entries(&mut self, entries: &[Entry]) {
        self.clear();
        self.extend(entries.iter().map(QueueItem::from_local_entry));
    }

    /// Reorders the item at `from` to `to`, keeping shuffle permutation pointers intact.
    pub fn move_item(&mut self, from: usize, to: usize) -> bool {
        let len = self.items.len();
        if from >= len || to >= len || from == to {
            return false;
        }
        self.invalidate_rows();
        let item = self.items.remove(from);
        self.items.insert(to, item);
        self.removed.shift_for_move(from, to);
        for ix in self.uri_index.values_mut().chain(self.shuffle_plan.edit()) {
            if *ix == from {
                *ix = to;
            } else if from < to && *ix > from && *ix <= to {
                *ix -= 1;
            } else if to < from && *ix >= to && *ix < from {
                *ix += 1;
            }
        }
        true
    }

    /// Reorder visible slots. Shuffling never rewrites the user's stored base order.
    pub fn move_slot(&mut self, from: usize, to: usize) -> bool {
        if self.order != QueueOrder::Shuffle {
            return self.move_item(from, to);
        }
        if from >= self.len() || to >= self.len() || from == to {
            return false;
        }
        self.invalidate_rows();
        self.shuffle_plan.move_slot(from, to);
        self.removed_shuffle.shift_for_move(from, to);
        true
    }

    /// Restore a different occurrence of the same media in its current base
    /// and shuffle slots. Invalidate old row keys even if only its grant changed.
    pub fn replace_occurrence(&mut self, item: &QueueItem) -> bool {
        let Some(index) = self.position_of(&item.uri) else {
            return false;
        };
        self.detach_pending_rows(index, index, None);
        self.items[index] = item.clone();
        self.invalidate_rows();
        true
    }

    /// Inserts (or moves) `item` so it plays immediately after `current` ("Play Next").
    /// Returns the item's resulting base index in the queue.
    pub fn insert_next(&mut self, current: Option<&MediaUri>, item: QueueItem) -> usize {
        if let Some(existing) = self.position_of(&item.uri) {
            let mut anchored_gap = false;
            let target_base = match current {
                Some(cur) => {
                    if let Some(cur_ix) = self.current_position(cur) {
                        if cur_ix == existing {
                            return cur_ix;
                        }
                        if existing < cur_ix {
                            cur_ix
                        } else {
                            cur_ix + 1
                        }
                    } else if let Some(gap) = self.removed.get(cur) {
                        anchored_gap = true;
                        let clamped_gap = gap.min(self.items.len());
                        if existing < clamped_gap {
                            clamped_gap - 1
                        } else {
                            clamped_gap
                        }
                    } else {
                        0
                    }
                }
                None => 0,
            }
            .min(self.items.len() - 1);
            if existing != target_base {
                self.move_item(existing, target_base);
            }
            if anchored_gap
                && let Some(cur) = current
                && let Some((_, saved_ix)) = self.removed.recent.iter_mut().find(|(u, _)| u == cur)
            {
                *saved_ix = target_base;
            }
            if self.order == QueueOrder::Shuffle {
                self.invalidate_rows();
                self.place_in_shuffle_after(current, target_base);
            }
            return target_base;
        }
        let insert_base = match current {
            Some(cur) => {
                if let Some(cur_ix) = self.current_position(cur) {
                    cur_ix + 1
                } else if let Some(gap) = self.removed.get(cur) {
                    gap.min(self.items.len())
                } else {
                    0
                }
            }
            None => 0,
        };
        self.invalidate_rows();
        for ix in self.uri_index.values_mut() {
            if *ix >= insert_base {
                *ix += 1;
            }
        }
        self.uri_index.insert(item.uri.clone(), insert_base);
        self.items.insert(insert_base, item);
        self.removed.insert_next(current, insert_base);
        if self.order == QueueOrder::Shuffle {
            for ix in self.shuffle_plan.edit() {
                if *ix >= insert_base {
                    *ix += 1;
                }
            }
            let insert_slot = self.shuffle_insert_slot_after(current);
            self.shuffle_plan.edit().insert(insert_slot, insert_base);
            self.removed_shuffle.insert_next(current, insert_slot);
        }
        insert_base
    }

    /// Removes the item matching `uri`. Returns `true` if removed.
    pub fn remove(&mut self, uri: &MediaUri) -> bool {
        self.position_of(uri)
            .and_then(|ix| self.remove_at(ix))
            .is_some()
    }

    fn detach_pending_rows(&mut self, index: usize, base: usize, shuffle: Option<usize>) {
        for (stage, selection) in self.pending.iter().enumerate() {
            if selection.as_ref() == Some(&self.items[index].uri)
                && self.removed.pending[stage].is_none()
            {
                self.removed.pending[stage] = Some(base);
                self.removed_shuffle.pending[stage] =
                    shuffle.or_else(|| self.shuffle_plan.slot(index));
            }
        }
    }

    pub fn remove_at(&mut self, index: usize) -> Option<QueueItem> {
        self.remove_indices(&[index]).pop()
    }

    /// Atomically remove strictly increasing base indices. A gap at i maps
    /// to the number of survivors before i, including the gap after the tail.
    pub fn remove_indices(&mut self, indices: &[usize]) -> Vec<QueueItem> {
        let len = self.len();
        if indices.last().is_none_or(|&i| i >= len) || !indices.windows(2).all(|p| p[0] < p[1]) {
            return Vec::new();
        }
        let mut before = vec![0; len + 1];
        for &i in indices {
            before[i + 1] = 1;
        }
        for i in 0..len {
            before[i + 1] = before[i] + 1 - before[i + 1];
        }
        let removed = |i: usize| before[i] == before[i + 1];
        for gap in self.removed.positions_mut() {
            *gap = before[*gap];
        }
        let remap = |i: &mut usize| {
            let keep = !removed(*i);
            *i = before[*i];
            keep
        };
        self.uri_index.retain(|_, i| remap(i));
        let mut slots = Vec::new();
        if self.order == QueueOrder::Shuffle {
            // There are at most LIMIT recent gaps and two pending selections.
            for gap in self.removed_shuffle.positions_mut() {
                *gap = self.shuffle_plan[..*gap]
                    .iter()
                    .filter(|&&i| !removed(i))
                    .count();
            }
            slots.resize(len, 0);
            let mut slot = 0;
            self.shuffle_plan.edit().retain_mut(|i| {
                slots[*i] = slot;
                let keep = remap(i);
                slot += usize::from(keep);
                keep
            });
        }
        // Descending deletions retain the lowest LIMIT rows plus the pinned
        // cursor. Pending playback has its own gap, independent of that limit.
        for (rank, &i) in indices.iter().enumerate().rev() {
            self.detach_pending_rows(i, before[i], slots.get(i).copied());
            let uri = &self.items[i].uri;
            if rank < RemovalGaps::LIMIT || self.cursor.as_ref() == Some(uri) {
                self.removed.remember(uri, before[i], self.cursor.as_ref());
                if let Some(&slot) = slots.get(i) {
                    self.removed_shuffle
                        .remember(uri, slot, self.cursor.as_ref());
                }
            }
        }
        self.invalidate_rows();
        let mut result = Vec::with_capacity(indices.len());
        let mut i = indices[0];
        result.extend(self.items.extract_if(i.., |_| {
            let drop = removed(i);
            i += 1;
            drop
        }));
        result
    }

    pub fn clear(&mut self) {
        self.invalidate_rows();
        self.items.clear();
        self.uri_index.clear();
        self.cursor = None;
        self.removed.recent.clear();
        self.removed.pending = self.pending.each_ref().map(|row| row.as_ref().map(|_| 0));
        self.shuffle_plan.edit().clear();
        self.removed_shuffle = RemovalGaps::default();
    }

    /// Selects the entry to start from when stepping with no active item.
    pub fn first_for_step(&self, delta: isize) -> Option<&QueueItem> {
        let len = self.items.len();
        if len == 0 {
            return None;
        }
        if self.order == QueueOrder::Shuffle {
            let plan = &self.shuffle_plan;
            let idx = if delta < 0 {
                *plan.last()?
            } else {
                *plan.first()?
            };
            return self.items.get(idx);
        }
        if delta < 0 {
            self.items.last()
        } else {
            self.items.first()
        }
    }

    /// Steps relative to the current item or to the gap left by its removal (raw base order).
    /// With no known position, starts from the first (next) or last (previous) item.
    pub fn step(&self, current: &MediaUri, delta: isize, wrap: bool) -> Option<&QueueItem> {
        let target = resolve_step_slot(
            self.items.len(),
            self.current_position(current),
            self.removed.get(current),
            delta,
            wrap,
        )?;
        self.items.get(target)
    }

    /// A new selection can share a URI with the removed playing row. A turn
    /// follows the selected occurrence, while history still follows the cursor.
    fn turn_origin(&self, uri: &MediaUri) -> (Option<usize>, Option<usize>) {
        let gaps = if self.order == QueueOrder::Shuffle {
            &self.removed_shuffle
        } else {
            &self.removed
        };
        if let Some(stage) = self
            .pending
            .iter()
            .position(|row| row.as_ref() == Some(uri))
        {
            if self.removed.pending[stage].is_some() {
                return (None, Some(gaps.pending[stage].unwrap_or(0)));
            }
            return (self.position_of(uri), None);
        }
        (self.current_position(uri), gaps.get(uri))
    }

    pub fn turn_position(&self, uri: &MediaUri) -> Option<usize> {
        self.turn_origin(uri).0
    }

    pub fn can_advance(&self, uri: &MediaUri, delta: isize) -> bool {
        let (base, gap) = self.turn_origin(uri);
        let slot = base.and_then(|index| self.slot_of(index));
        resolve_step_slot(self.len(), slot, gap, delta, true).is_some_and(|next| Some(next) != slot)
    }

    /// Steps relative to `current` honoring [`Self::order`] and mutating the shuffle round on wrap:
    /// - `Sequential`: obeys `wrap`.
    /// - `RepeatAll`: always wraps around at queue boundaries.
    /// - `Shuffle`: walks the seeded permutation without repeats; when wrapping past a round
    ///   boundary (`wrap = true`), increments `shuffle_seed` and rebuilds the permutation while
    ///   avoiding immediately repeating `current` whenever `len >= 2`.
    pub fn advance_with_order(
        &mut self,
        current: &MediaUri,
        delta: isize,
        wrap: bool,
    ) -> Option<&QueueItem> {
        let (base, gap) = self.turn_origin(current);
        let slot = base.and_then(|index| self.slot_of(index));
        let shuffled = self.order == QueueOrder::Shuffle;
        if shuffled && delta == 0 {
            return None;
        }
        let wrap_round = self.order == QueueOrder::RepeatAll || (wrap && !shuffled);
        if let Some(target) = resolve_step_slot(self.len(), slot, gap, delta, wrap_round) {
            return self.get(if shuffled {
                *self.shuffle_plan.get(target)?
            } else {
                target
            });
        }
        if !shuffled || !wrap || self.is_empty() {
            return None;
        }
        if self.len() == 1 {
            return self.items.first();
        }
        self.invalidate_rows();
        self.shuffle_seed = self.shuffle_seed.wrapping_add(1);
        self.removed_shuffle = RemovalGaps::default();
        self.shuffle_plan = ShuffleOrder::next(self.len(), self.shuffle_seed, base, delta);
        self.first_for_step(delta)
    }

    /// Walk this playback order at most once without consuming a shuffle round.
    /// Resolve the current occurrence or its removal gap before restricting the
    /// walk to ascending display slots from the same revision.
    pub fn walk_ordered<'q>(
        &'q self,
        current: &MediaUri,
        delta: isize,
        wrap: bool,
        slots: Option<&[usize]>,
    ) -> impl Iterator<Item = &'q QueueItem> {
        let dir = delta.signum();
        let plan = self.shuffle_order();
        let (base, gap) = self.turn_origin(current);
        let slot = base.and_then(|ix| self.slot_of(ix));
        let len = slots.map_or(self.len(), <[usize]>::len);
        let first = resolve_step_slot(self.len(), slot, gap, dir, wrap)
            .filter(|_| dir != 0)
            .and_then(|start| match slots {
                None => Some(start),
                Some(s) if dir > 0 => step_index(len, s.partition_point(|&i| i < start), 0, wrap),
                Some(s) => step_index(len, s.partition_point(|&i| i <= start), -1, wrap),
            });
        std::iter::successors(first, move |&i| step_index(len, i, dir, wrap))
            .take(len)
            .map_while(move |pos| {
                let slot = slots.map_or(pos, |s| s[pos]);
                let index = match plan {
                    Some(order) => *order.get(slot)?,
                    None => slot,
                };
                self.items.get(index)
            })
    }

    /// Steps relative to `current` honoring [`Self::order`]:
    /// - `Sequential`: obeys `wrap`.
    /// - `RepeatAll`: always wraps around at queue boundaries.
    /// - `Shuffle`: walks the deterministic seeded permutation cleanly in both directions.
    pub fn step_with_order(
        &self,
        current: &MediaUri,
        delta: isize,
        wrap: bool,
    ) -> Option<&QueueItem> {
        match self.order {
            QueueOrder::Sequential => self.step(current, delta, wrap),
            QueueOrder::RepeatAll => self.step(current, delta, true),
            QueueOrder::Shuffle => {
                let len = self.items.len();
                let plan = &self.shuffle_plan;
                let cur_slot = self
                    .current_position(current)
                    .and_then(|base| plan.slot(base));
                let target_slot = resolve_step_slot(
                    len,
                    cur_slot,
                    self.removed_shuffle.get(current),
                    delta,
                    wrap,
                )?;
                plan.get(target_slot).and_then(|&ix| self.items.get(ix))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        CatalogItem, CatalogItemKind, Entry, FolderEntry, Kind, MediaFilter, MediaUri, PlayQueue,
        QueueItem, QueueOrder, SidebarMode, SortBy, filter_catalog_items, sort_catalog_items,
    };
    use std::path::PathBuf;

    #[test]
    fn sidebar_mode_serde_uses_canonical_names() {
        for (raw, mode) in [
            ("\"files\"", SidebarMode::Browse),
            ("\"queue\"", SidebarMode::Playlist),
        ] {
            assert_eq!(serde_json::from_str::<SidebarMode>(raw).unwrap(), mode);
            assert_eq!(serde_json::to_string(&mode).unwrap(), raw);
        }
        for unknown in ["\"browse\"", "\"sources\"", "\"plugins\"", "\"playlist\""] {
            assert!(serde_json::from_str::<SidebarMode>(unknown).is_err());
        }
        assert_eq!(SidebarMode::default(), SidebarMode::Browse);
    }

    fn mixed_catalog() -> Vec<CatalogItem> {
        vec![
            CatalogItem::from_local_entry(&Entry {
                path: PathBuf::from("/v/ep10.mkv"),
                name: "ep10.mkv".into(),
                kind: Kind::Video,
                size: 500,
                modified_secs: 20,
            }),
            CatalogItem::from_local_folder(&FolderEntry {
                path: PathBuf::from("/v/Extras"),
                name: "Extras".into(),
            }),
            CatalogItem::from_local_entry(&Entry {
                path: PathBuf::from("/v/ep2.mkv"),
                name: "ep2.mkv".into(),
                kind: Kind::Video,
                size: 100,
                modified_secs: 50,
            }),
            CatalogItem {
                uri: MediaUri::Plugin {
                    plugin_id: "acme.cloud".into(),
                    source_id: "drive".into(),
                    entry_id: "ost-1".into(),
                },
                source_row: None,
                unavailable: false,
                name: "OST Track 1.flac".into(),
                kind: CatalogItemKind::Media(Kind::Audio),
                size: 300,
                modified_secs: 15,
                duration: Some(210.0),
                subtitle: Some("Lossless".into()),
                is_live: false,
                variants: Vec::new(),
            },
        ]
    }

    #[test]
    fn catalog_queue_skips_folders_unavailable_rows_and_existing_items() {
        let mut rows = mixed_catalog();
        rows[2].unavailable = true;
        rows.push(rows[3].clone());
        rows[4].name = "Duplicate".into();
        let mut queue = PlayQueue::new();
        queue.set_order_with_seed(QueueOrder::Shuffle, 7);
        assert_eq!(queue.extend_catalog(&rows[..1]), 1);
        rows[0].name = "Changed".into();
        assert_eq!(queue.extend_catalog(&rows), 1);
        assert_eq!(queue.items()[0].title, "ep10.mkv");
        assert_eq!(queue.items()[1].title, "OST Track 1.flac");
        let revision = queue.revision();
        assert_eq!(queue.extend_catalog(&rows), 0);
        assert_eq!(queue.revision(), revision);
        assert_eq!(queue.shuffle_order(), Some([0, 1].as_slice()));
    }

    #[test]
    fn catalog_batch_retries_a_rejected_alias_and_shuffles_the_accepted_suffix_once() {
        let rows = mixed_catalog();
        let mut rejected = rows[3].clone();
        rejected.name = "Rejected".into();
        let mut queue = PlayQueue::new();
        queue.set_order_with_seed(QueueOrder::Shuffle, 0);
        queue.extend_catalog(&rows[..1]);
        queue.select(Some(rows[0].uri.clone()));
        let mut expected = queue.clone();
        expected.extend(rows[2..].iter().filter_map(QueueItem::from_catalog_item));

        let input = rows[..3].iter().chain([&rejected, &rows[3], &rows[2]]);
        let mut attempts = Vec::new();
        let added = queue.extend_catalog_if(input, |row| {
            attempts.push(row.name.clone());
            row.name != "Rejected"
        });
        assert_eq!(attempts, ["ep2.mkv", "Rejected", "OST Track 1.flac"]);
        assert_eq!(added, 2);
        assert_eq!(queue, expected);
        assert_eq!(queue.revision(), expected.revision());
    }

    #[test]
    fn catalog_sort_pins_folders_first_and_filters_cleanly() {
        let mut items = mixed_catalog();
        sort_catalog_items(&mut items, SortBy::Name, true);
        assert_eq!(items[0].name, "Extras");
        assert_eq!(items[1].name, "ep2.mkv");
        assert_eq!(items[2].name, "ep10.mkv");
        assert_eq!(items[3].name, "OST Track 1.flac");

        // Descending size sort still keeps folders pinned on top.
        sort_catalog_items(&mut items, SortBy::Size, false);
        assert!(items[0].is_folder());
        assert_eq!(items[1].name, "ep10.mkv");
        assert_eq!(items[2].name, "OST Track 1.flac");
        assert_eq!(items[3].name, "ep2.mkv");

        let fav_uri = MediaUri::Local(PathBuf::from("/v/ep2.mkv"));
        let only_audio = filter_catalog_items(&items, "lossless", MediaFilter::Audio, |_| false);
        assert_eq!(only_audio.len(), 1);
        assert_eq!(only_audio[0].name, "OST Track 1.flac");

        // Media-type filters preserve subfolders for folder navigation while filtering media.
        let video_and_folders = filter_catalog_items(&items, "", MediaFilter::Video, |_| false);
        assert_eq!(
            video_and_folders
                .iter()
                .map(|i| i.name.as_str())
                .collect::<Vec<_>>(),
            vec!["Extras", "ep10.mkv", "ep2.mkv"]
        );
        let photo_and_folders = filter_catalog_items(&items, "", MediaFilter::Photo, |_| false);
        assert_eq!(
            photo_and_folders
                .iter()
                .map(|i| i.name.as_str())
                .collect::<Vec<_>>(),
            vec!["Extras"]
        );

        let only_fav =
            filter_catalog_items(&items, "", MediaFilter::FavoritesOnly, |u| u == &fav_uri);
        assert_eq!(only_fav.len(), 1);
        assert_eq!(only_fav[0].name, "ep2.mkv");
    }

    #[test]
    fn bulk_queue_keeps_first_occurrence_and_input_order() {
        let make_item = |i: usize, title: &str| {
            QueueItem::new(
                MediaUri::Local(format!("{i}.mp4").into()),
                title,
                Kind::Video,
            )
        };
        let mut queue = PlayQueue::new();
        queue.push(make_item(0, "existing"));
        assert_eq!(
            queue.extend(
                (0..10_000).flat_map(|i| [make_item(i, "first"), make_item(i, "duplicate")])
            ),
            9_999
        );
        assert_eq!(queue.len(), 10_000);
        assert_eq!(queue.items()[0].title, "existing");
        for (i, item) in queue.items().iter().enumerate().skip(1) {
            assert_eq!(item, &make_item(i, "first"));
        }
    }

    #[test]
    fn play_queue_supports_mixed_sources_dedup_and_step_wrap() {
        let local_uri = MediaUri::Local(PathBuf::from("/local/ep1.mp4"));
        let cloud_uri = MediaUri::Plugin {
            plugin_id: "iris.webdav".into(),
            source_id: "nas".into(),
            entry_id: "/Anime/ep2.mkv".into(),
        };
        let http_uri = MediaUri::HttpUrl("https://cdn.example.com/ep3.mp4".into());

        let mut q = PlayQueue::new();
        assert!(q.push(QueueItem::new(cloud_uri.clone(), "ep2.mkv", Kind::Video)));
        assert!(!q.push(QueueItem::new(cloud_uri.clone(), "ep2.mkv", Kind::Video)));
        assert!(q.push(QueueItem::new(http_uri.clone(), "ep3.mp4", Kind::Video)));
        assert!(q.push(QueueItem::new(local_uri.clone(), "ep10.mp4", Kind::Video)));
        assert_eq!(q.len(), 3);
        assert_eq!(q.items()[0].uri, cloud_uri);
        assert_eq!(q.items()[1].uri, http_uri);
        assert_eq!(q.items()[2].uri, local_uri);

        assert_eq!(q.step(&cloud_uri, -1, false), None);
        assert_eq!(
            q.step(&cloud_uri, -1, true).map(|i| &i.uri),
            Some(&local_uri)
        );
        assert_eq!(q.step(&local_uri, 1, false), None);
        assert_eq!(
            q.step(&local_uri, 1, true).map(|i| &i.uri),
            Some(&cloud_uri)
        );
        assert_eq!(
            q.step(&cloud_uri, 1, false).map(|i| &i.uri),
            Some(&http_uri)
        );

        assert!(q.remove(&http_uri));
        assert_eq!(q.len(), 2);
        assert_eq!(
            q.step(&http_uri, 1, false).map(|q| &q.uri),
            Some(&local_uri)
        );
        assert_eq!(
            q.step(&http_uri, -1, false).map(|q| &q.uri),
            Some(&cloud_uri)
        );
        q.clear();
        assert!(q.is_empty());
    }

    #[test]
    fn photo_step_matches_ordered_walk_including_removed_slots_and_restored_queues() {
        let uri = |n: usize| MediaUri::Local(PathBuf::from(format!("/gallery/{n}")));
        let check = |queue: &PlayQueue, current: &MediaUri| {
            let order = queue.shuffle_order();
            let matches = |item: &QueueItem| item.kind == Kind::Photo && item.uri != uri(4);
            let slots: Vec<_> = (0..queue.len())
                .filter(|&i| matches(&queue.items()[order.map_or(i, |plan| plan[i])]))
                .collect();
            for dir in [-1, 1] {
                for wrap in [false, true] {
                    let walk = |filter: bool| {
                        (1..=queue.len()).find_map(|distance| {
                            let delta = dir * distance as isize;
                            let item = if order.is_some() {
                                queue.step_with_order(current, delta, wrap)?
                            } else {
                                queue.step(current, delta, wrap)?
                            };
                            (item.kind == Kind::Photo
                                && &item.uri != current
                                && (!filter || matches(item)))
                            .then_some(item)
                        })
                    };
                    assert_eq!(
                        queue
                            .walk_ordered(current, dir, wrap, Some(&slots))
                            .find(|item| &item.uri != current),
                        walk(true)
                    );
                    assert_eq!(
                        queue
                            .walk_ordered(current, dir, wrap, None)
                            .find(|item| item.kind == Kind::Photo && &item.uri != current),
                        walk(false)
                    );
                }
            }
        };
        for order in [
            QueueOrder::Sequential,
            QueueOrder::RepeatAll,
            QueueOrder::Shuffle,
        ] {
            let mut queue = PlayQueue::new();
            assert!(queue.walk_ordered(&uri(0), 1, true, None).next().is_none());
            queue.extend((0..17).map(|n| {
                let kind = if n % 4 == 0 { Kind::Photo } else { Kind::Video };
                QueueItem::new(uri(n), format!("Item {n}"), kind)
            }));
            queue.set_order_with_seed(order, 20_261_212);
            let restored: PlayQueue =
                serde_json::from_slice(&serde_json::to_vec(&queue).unwrap()).unwrap();
            for q in [&queue, &restored] {
                let before = q.clone();
                for item in q.items() {
                    check(q, &item.uri);
                }
                assert_eq!(q, &before);
                assert!(q.walk_ordered(&uri(4), 0, true, None).next().is_none());
            }
            for n in [0, 8, 16] {
                assert!(queue.remove(&uri(n)));
                check(&queue, &uri(n));
            }
            queue.insert_next(Some(&uri(8)), QueueItem::new(uri(18), "Next", Kind::Photo));
            assert_eq!(
                queue
                    .walk_ordered(&uri(8), 1, true, None)
                    .next()
                    .unwrap()
                    .uri,
                uri(18)
            );
            check(&queue, &uri(8));
        }
    }

    #[test]
    fn restored_shuffle_edits_preserve_the_existing_order_and_removed_slot() {
        let item = |n: usize| {
            QueueItem::new(
                MediaUri::Local(PathBuf::from(format!("{n}.mp4"))),
                "",
                Kind::Video,
            )
        };
        let mut original = PlayQueue::new();
        original.extend((0..12).map(item));
        original.set_order_with_seed(QueueOrder::Shuffle, 0);
        let bytes = serde_json::to_vec(&original).unwrap();
        let current = original.items()[original.shuffle_plan[3]].uri.clone();
        for edit in 0..5 {
            let mut restored: PlayQueue = serde_json::from_slice(&bytes).unwrap();
            let mut expected = original.clone();
            for queue in [&mut expected, &mut restored] {
                match edit {
                    0 => {
                        assert!(queue.remove(&current));
                    }
                    1 => {
                        assert!(queue.move_item(0, 9));
                    }
                    2 => {
                        assert!(queue.push(item(12)));
                    }
                    3 => {
                        queue.extend((12..16).map(item));
                    }
                    _ => {
                        queue.insert_next(Some(&current), item(12));
                    }
                }
            }
            for delta in [-1, 1] {
                assert_eq!(
                    restored.step_with_order(&current, delta, false),
                    expected.step_with_order(&current, delta, false)
                );
            }
            assert_eq!(restored, expected);
        }
    }

    #[test]
    fn sparse_photo_step_wraps_across_long_shuffle_without_reseeding() {
        let len = 8192;
        let seed = 20_261_212;
        let plan = super::build_shuffle_plan(len, seed);
        let current = plan[len - 1];
        let other = plan[len - 2];
        let mut queue = PlayQueue::new();
        queue.extend((0..len).map(|i| {
            let kind = if i == current || i == other {
                Kind::Photo
            } else {
                Kind::Video
            };
            QueueItem::new(
                MediaUri::Local(PathBuf::from(format!("/sparse/{i}"))),
                "",
                kind,
            )
        }));
        queue.set_order_with_seed(QueueOrder::Shuffle, seed);
        let uri = &queue.items()[current].uri;
        for dir in [1, -1] {
            let mut walk = queue.walk_ordered(uri, dir, true, None);
            assert_eq!(
                walk.find(|item| item.kind == Kind::Photo && &item.uri != uri),
                queue.get(other)
            );
            assert_eq!(queue.walk_ordered(uri, dir, true, None).count(), len);
        }
        assert_eq!(queue.shuffle_order(), Some(plan.as_slice()));
        assert_eq!(queue.shuffle_seed, seed);
    }

    #[test]
    fn play_queue_reorder_insert_next_repeat_all_and_deterministic_shuffle() {
        let uri = |n: usize| MediaUri::Local(PathBuf::from(format!("/q/{n}.mp4")));
        let item = |n: usize| QueueItem::new(uri(n), format!("Track {n}"), Kind::Video);

        let mut q = PlayQueue::new();
        q.extend((1..=5).map(item));
        assert_eq!(q.order(), QueueOrder::Sequential);

        // Reorder via `move_item` (out-of-bounds and no-op return false).
        assert!(!q.move_item(0, 0));
        assert!(!q.move_item(0, 5));
        assert!(q.move_item(0, 3)); // [2, 3, 4, 1, 5]
        let names: Vec<&str> = q.items().iter().map(|i| i.title.as_str()).collect();
        assert_eq!(
            names,
            vec!["Track 2", "Track 3", "Track 4", "Track 1", "Track 5"]
        );

        // `insert_next` inserts new item right after current, and moves existing item right after current.
        assert_eq!(q.insert_next(Some(&uri(3)), item(6)), 2); // [2, 3, 6, 4, 1, 5]
        assert_eq!(
            q.step_with_order(&uri(3), 1, false).map(|i| &i.uri),
            Some(&uri(6))
        );
        assert_eq!(q.insert_next(Some(&uri(3)), item(5)), 2); // [2, 3, 5, 6, 4, 1]
        assert_eq!(
            q.step_with_order(&uri(3), 1, false).map(|i| &i.uri),
            Some(&uri(5))
        );
        assert_eq!(q.insert_next(Some(&uri(3)), item(2)), 1); // moving earlier item after current -> [3, 2, 5, 6, 4, 1]
        assert_eq!(
            q.step_with_order(&uri(3), 1, false).map(|i| &i.uri),
            Some(&uri(2))
        );

        // RepeatAll always wraps at queue boundaries even when `wrap == false`.
        q.set_order(QueueOrder::RepeatAll);
        assert_eq!(
            q.step_with_order(&uri(1), 1, false).map(|i| &i.uri),
            Some(&uri(3))
        );
        assert_eq!(
            q.step_with_order(&uri(3), -1, false).map(|i| &i.uri),
            Some(&uri(1))
        );

        // Deterministic seeded shuffle preserves base order and walks Prev/Next cleanly.
        let base_before: Vec<MediaUri> = q.items().iter().map(|i| i.uri.clone()).collect();
        q.set_order_with_seed(QueueOrder::Shuffle, 42);
        let base_after: Vec<MediaUri> = q.items().iter().map(|i| i.uri.clone()).collect();
        assert_eq!(base_before, base_after);

        let first = q.first_for_step(1).unwrap().uri.clone();
        let mut forward = vec![first.clone()];
        let mut cur = first;
        while let Some(nxt) = q.step_with_order(&cur, 1, false) {
            forward.push(nxt.uri.clone());
            cur = nxt.uri.clone();
        }
        assert_eq!(forward.len(), q.len());
        let unique: std::collections::HashSet<_> = forward.iter().collect();
        assert_eq!(unique.len(), q.len(), "shuffle must visit every item once");

        // Stepping backwards retraces the exact reverse shuffle history.
        let mut backward = vec![cur.clone()];
        while let Some(prev) = q.step_with_order(&cur, -1, false) {
            backward.push(prev.uri.clone());
            cur = prev.uri.clone();
        }
        backward.reverse();
        assert_eq!(backward, forward);

        // `insert_next` while shuffled places the item immediately next in shuffle order too.
        let anchor = forward[1].clone();
        q.insert_next(Some(&anchor), item(99));
        assert_eq!(
            q.step_with_order(&anchor, 1, false).map(|i| &i.uri),
            Some(&uri(99))
        );
        assert_eq!(
            q.step_with_order(&uri(99), -1, false).map(|i| &i.uri),
            Some(&anchor)
        );

        // Removing the current item in Shuffle keeps gap anchor intact for Prev/Next.
        assert!(q.remove(&uri(99)));
        assert_eq!(
            q.step_with_order(&uri(99), -1, false).map(|i| &i.uri),
            Some(&anchor)
        );
        assert_eq!(
            q.step_with_order(&uri(99), 1, false).map(|i| &i.uri),
            Some(&forward[2])
        );
    }

    fn audio_item(n: usize) -> QueueItem {
        QueueItem::new(
            MediaUri::Local(format!("{n}.mp3").into()),
            n.to_string(),
            Kind::Audio,
        )
    }

    #[test]
    fn batch_edits_preserve_both_orders_and_playback_gaps() {
        for order in [
            QueueOrder::Sequential,
            QueueOrder::RepeatAll,
            QueueOrder::Shuffle,
        ] {
            for seed in 0..12 {
                let mut q = PlayQueue::new();
                q.extend((0..64).map(audio_item));
                q.set_order_with_seed(order, seed);
                let check_slots = |queue: &PlayQueue| {
                    for i in 0..queue.len() {
                        let base = queue.shuffle_order().map_or(i, |order| order[i]);
                        assert_eq!(queue.slot_of(base), Some(i));
                    }
                    assert_eq!(queue.slot_of(queue.len()), None);
                };
                check_slots(&q);
                q.select(Some(audio_item(62).uri));
                q.prepare_selection(Some(&audio_item(55).uri));
                q.remove_at(3);
                let mut expected = q.clone();
                let rev = q.revision();
                for invalid in [&[][..], &[0, 63], &[0, 0], &[7, 6]] {
                    assert!(q.remove_indices(invalid).is_empty());
                    assert_eq!(q, expected);
                    assert_eq!(q.revision(), rev);
                }
                let indices: Vec<_> = (0..q.len()).filter(|i| i % 3 != 2).collect();
                let removed = q.remove_indices(&indices);
                check_slots(&q);
                assert_eq!(q.revision(), rev.wrapping_add(1));
                for (&i, item) in indices.iter().zip(removed).rev() {
                    assert_eq!(expected.remove_at(i), Some(item));
                }
                assert_eq!(q, expected);
                // Drop over a live anchor, including an existing row and a duplicate.
                let at = seed as usize;
                let start = expected.len();
                let drop = [70, 71, 70, 2, 72].map(audio_item);
                assert_eq!(q.insert_before(at, drop.clone()), 3);
                check_slots(&q);
                assert_eq!(expected.extend(drop), 3);
                for offset in 0..3 {
                    let (from, to) = (start + offset, at + offset);
                    if let Some(plan) = expected.shuffle_order() {
                        let slot = |i| plan.iter().position(|&j| j == i).unwrap();
                        expected.move_slot(slot(from), slot(to));
                    }
                    expected.move_item(from, to);
                }
                assert_eq!(q, expected);
                for (i, item) in q.items().iter().enumerate() {
                    assert_eq!(q.position_of(&item.uri), Some(i));
                }
                assert!(q.select_prepared(&audio_item(55).uri));
                assert!(expected.select_prepared(&audio_item(55).uri));
                assert_eq!(q, expected);
            }
        }
    }

    #[test]
    fn shuffle_moves_preserve_inverse_and_base_order_for_every_pair_of_slots() {
        let mut q = PlayQueue::new();
        q.extend((0..10).map(audio_item));
        q.set_order_with_seed(QueueOrder::Shuffle, 17);
        let base = q.items().to_vec();
        let mut order = q.shuffle_order().unwrap().to_vec();
        for warm in [false, true] {
            for from in 0..=q.len() {
                for to in 0..=q.len() {
                    if !warm {
                        q.shuffle_plan.slots.take();
                    }
                    let previous = q.revision();
                    let valid = from < q.len() && to < q.len() && from != to;
                    assert_eq!(q.move_slot(from, to), valid);
                    assert_eq!(q.revision() != previous, valid);
                    assert_eq!(q.shuffle_plan.slots.get().is_some(), warm);
                    if valid {
                        let row = order.remove(from);
                        order.insert(to, row);
                    }
                    assert_eq!(q.items(), base);
                    assert_eq!(q.shuffle_order().unwrap(), order);
                    for (slot, &index) in order.iter().enumerate() {
                        assert_eq!(q.slot_of(index), Some(slot));
                    }
                }
            }
        }
    }

    #[test]
    fn moving_the_successor_before_a_removed_row_keeps_the_queue_gap() {
        for order in [QueueOrder::Sequential, QueueOrder::Shuffle] {
            let mut queue = PlayQueue::new();
            queue.extend((0..4).map(audio_item));
            queue.set_order_with_seed(order, 17);
            let [a, b, c, d] = [0, 1, 2, 3].map(|slot| {
                queue
                    .get(queue.shuffle_order().map_or(slot, |plan| plan[slot]))
                    .unwrap()
                    .clone()
            });
            queue.select(Some(b.uri.clone()));
            queue.prepare_selection(Some(&b.uri));
            assert!(queue.remove(&b.uri));
            // A | C D -> C A | D. A must not play again when B ends.
            assert!(queue.move_slot(1, 0));
            assert_eq!(queue.first_for_step(1), Some(&c));
            assert_eq!(queue.step_with_order(&b.uri, 1, false), Some(&d));
            assert_eq!(queue.step_with_order(&b.uri, -1, false), Some(&a));
            assert!(queue.select_prepared(&b.uri));
            assert_eq!(queue.step_with_order(&b.uri, 1, false), Some(&d));
            // Moving C past the gap in the other direction restores A | D C.
            assert!(queue.move_slot(0, 2));
            assert_eq!(queue.step_with_order(&b.uri, 1, false), Some(&d));
            assert_eq!(queue.step_with_order(&b.uri, -1, false), Some(&a));
        }
    }

    #[test]
    fn preparing_a_new_occurrence_of_the_playing_uri_has_its_own_gap() {
        for order in [QueueOrder::Sequential, QueueOrder::Shuffle] {
            let mut queue = PlayQueue::new();
            queue.set_order_with_seed(order, 17);
            let [a, b, c] = [0, 1, 2].map(audio_item);
            queue.push(a.clone());
            queue.push(b.clone());
            queue.select(Some(a.uri.clone()));
            assert!(queue.remove(&a.uri));
            queue.push(a.clone());
            queue.push(c.clone());
            queue.prepare_selection(Some(&a.uri));
            assert!(queue.remove(&a.uri));
            assert!(queue.push(a.clone()));
            assert_eq!(queue.step_with_order(&a.uri, 1, false), Some(&b));
            // Inserting before the preparation must move its gap as well.
            let mut inserted = queue.clone();
            inserted.insert_next(Some(&a.uri), audio_item(3));
            assert!(inserted.select_prepared(&a.uri));
            assert_eq!(inserted.step_with_order(&a.uri, 1, false), Some(&c));

            let mut cancelled = queue.clone();
            cancelled.prepare_selection(None);
            assert_eq!(cancelled.step_with_order(&a.uri, 1, false), Some(&b));
            assert!(queue.select_prepared(&a.uri));
            assert_eq!(queue.current_position(&a.uri), None);
            assert_eq!(queue.step_with_order(&a.uri, 1, false), Some(&c));
        }
    }

    #[test]
    fn playing_admitted_and_preparing_occurrences_of_one_uri_have_independent_gaps() {
        for order in [QueueOrder::Sequential, QueueOrder::Shuffle] {
            let mut queue = PlayQueue::new();
            queue.set_order_with_seed(order, 17);
            let [a, b, c, d] = [0, 1, 2, 3].map(audio_item);
            queue.push(a.clone());
            queue.select(Some(a.uri.clone()));
            assert!(queue.remove(&a.uri));
            queue.push(b.clone());
            queue.push(a.clone());
            queue.prepare_selection(Some(&a.uri));
            queue.admit_selection();
            assert!(queue.remove(&a.uri));
            queue.push(c.clone());
            queue.push(a.clone());
            queue.prepare_selection(Some(&a.uri));
            assert!(queue.remove(&a.uri));
            queue.push(d.clone());
            queue.push(a.clone());
            // B follows the playing occurrence, C the decoder's, D the new request's.
            assert!(queue.can_advance(&a.uri, 1));
            assert_eq!(queue.advance_with_order(&a.uri, 1, false), Some(&d));
            assert_eq!(queue.walk_ordered(&a.uri, -1, false, None).next(), Some(&c));
            let mut failed = queue.clone();
            assert!(!failed.finish_admission(None));
            assert_eq!(failed.step_with_order(&a.uri, 1, false), Some(&b));
            assert!(failed.select_prepared(&a.uri));
            assert_eq!(failed.step_with_order(&a.uri, 1, false), Some(&d));

            queue.prepare_selection(None);
            assert_eq!(queue.step_with_order(&a.uri, 1, false), Some(&b));
            assert_eq!(queue.advance_with_order(&a.uri, 1, false), Some(&c));
            assert_eq!(queue.walk_ordered(&a.uri, -1, false, None).next(), Some(&b));
            assert!(queue.finish_admission(Some(&a.uri)));
            assert_eq!(queue.current_position(&a.uri), None);
            assert_eq!(queue.step_with_order(&a.uri, 1, false), Some(&c));
        }
    }

    #[test]
    fn preparing_a_row_preserves_both_the_playing_and_pending_gaps() {
        for order in [QueueOrder::Sequential, QueueOrder::Shuffle] {
            let mut queue = PlayQueue::new();
            queue.extend((0..6).map(audio_item));
            queue.set_order_with_seed(order, 17);
            let at = |slot: usize| {
                queue
                    .get(queue.shuffle_order().map_or(slot, |plan| plan[slot]))
                    .unwrap()
                    .clone()
            };
            let [playing, first, pending, next] = [0, 1, 3, 4].map(at);
            queue.select(Some(playing.uri.clone()));
            assert!(queue.remove(&playing.uri));
            queue.prepare_selection(Some(&pending.uri));
            assert_eq!(queue.cursor(), Some(&playing.uri));
            assert!(queue.remove(&pending.uri));
            assert!(queue.push(pending.clone()));
            assert!(queue.remove(&pending.uri));
            for index in 6..30 {
                queue.push(audio_item(index));
                queue.remove(&audio_item(index).uri);
            }
            assert!(queue.push(pending.clone()));
            assert_eq!(queue.step_with_order(&playing.uri, 1, false), Some(&first));
            assert!(queue.select_prepared(&pending.uri));
            assert_eq!(queue.current_position(&pending.uri), None);
            assert_eq!(queue.step_with_order(&pending.uri, 1, false), Some(&next));

            // A second explicit selection opens the newly inserted occurrence.
            queue.prepare_selection(Some(&pending.uri));
            assert!(queue.select_prepared(&pending.uri));
            assert_eq!(
                queue.current_position(&pending.uri),
                queue.position_of(&pending.uri)
            );
            queue.prepare_selection(Some(&first.uri));
            assert!(queue.remove(&first.uri));
            queue.prepare_selection(None);
            assert_eq!(queue.cursor(), Some(&pending.uri));
            assert!(queue.push(first.clone()));
            assert!(queue.select_prepared(&first.uri));
            assert!(queue.current_position(&first.uri).is_some());
        }
    }

    #[test]
    fn deleted_cursor_keeps_its_gap_across_same_uri_insertions_in_both_orders() {
        for order in [QueueOrder::Sequential, QueueOrder::Shuffle] {
            let mut queue = PlayQueue::new();
            queue.extend((0..4).map(audio_item));
            queue.set_order_with_seed(order, 17);
            let index = queue.shuffle_order().map_or(1, |plan| plan[1]);
            let current = queue.get(index).unwrap().uri.clone();
            let successor = queue.step_with_order(&current, 1, false).unwrap().clone();
            queue.select(Some(current.clone()));
            let mut alias = queue.remove_at(index).unwrap();
            alias.title = "alias".into();

            assert!(queue.push(alias.clone()));
            assert_eq!(queue.current_position(&current), None);
            assert_eq!(queue.step_with_order(&current, 1, false), Some(&successor));
            // Removing the alias must leave the original gap intact.
            assert!(queue.remove(&current));
            assert_eq!(queue.insert_next(Some(&current), alias.clone()), index);
            assert_eq!(queue.step_with_order(&current, 1, false), Some(&alias));
            assert_eq!(queue.current_position(&current), None);
            assert_eq!(queue.position_of(&current), Some(index));

            queue.select(Some(current.clone()));
            assert_eq!(queue.current_position(&current), Some(index));
            assert_eq!(queue.step_with_order(&current, 1, false), Some(&successor));
        }
    }

    #[test]
    fn play_queue_owns_or_anchored_and_insert_next_preserves_removed_anchors() {
        let uri = |n: usize| MediaUri::Local(PathBuf::from(format!("/gap/{n}.mp4")));
        let item = |n: usize| QueueItem::new(uri(n), format!("Track {n}"), Kind::Video);

        let mut q = PlayQueue::new();
        q.extend((1..=5).map(item)); // [1, 2, 3, 4, 5]
        assert!(q.owns_or_anchored(&uri(2)));
        assert!(!q.owns_or_anchored(&uri(99)));

        // Remove active Track 2 (gap at index 1) -> [1, 3, 4, 5], removed = [(2, 1)].
        assert!(q.remove(&uri(2)));
        assert!(!q.contains(&uri(2)));
        assert!(q.owns_or_anchored(&uri(2)));

        // Play Next on existing item AFTER gap (Track 5 at index 3 -> index 1): [1, 5, 3, 4].
        assert_eq!(q.insert_next(Some(&uri(2)), item(5)), 1);
        assert_eq!(
            q.step_with_order(&uri(2), 1, false).map(|i| &i.uri),
            Some(&uri(5))
        );
        assert_eq!(
            q.step_with_order(&uri(2), -1, false).map(|i| &i.uri),
            Some(&uri(1))
        );

        // Play Next on existing item BEFORE gap (Track 1 at index 0, gap=1 -> stays at 0, anchor=0).
        assert_eq!(q.insert_next(Some(&uri(2)), item(1)), 0);
        assert_eq!(
            q.step_with_order(&uri(2), 1, false).map(|i| &i.uri),
            Some(&uri(1))
        );

        // New item inserted at removed anchor must be next, not skipped.
        let mut q2 = PlayQueue::new();
        q2.extend((1..=4).map(item)); // [1, 2, 3, 4]
        assert!(q2.remove(&uri(3))); // [1, 2, 4], gap at index 2
        assert_eq!(q2.insert_next(Some(&uri(3)), item(1)), 1); // [2, 1, 4], anchor=1
        assert_eq!(
            q2.step_with_order(&uri(3), 1, false).map(|i| &i.uri),
            Some(&uri(1))
        );
        assert_eq!(
            q2.step_with_order(&uri(3), -1, false).map(|i| &i.uri),
            Some(&uri(2))
        );
        assert_eq!(q2.insert_next(Some(&uri(3)), item(9)), 1); // [2, 9, 1, 4], anchor=1
        assert_eq!(
            q2.step_with_order(&uri(3), 1, false).map(|i| &i.uri),
            Some(&uri(9))
        );
        assert_eq!(
            q2.step_with_order(&uri(3), -1, false).map(|i| &i.uri),
            Some(&uri(2))
        );

        // Shuffle mode: moving existing item across removed_shuffle anchors preserves both anchors.
        let mut sq = PlayQueue::new();
        sq.extend((1..=5).map(item));
        sq.set_order_with_seed(QueueOrder::Shuffle, 7);
        let first = sq.first_for_step(1).unwrap().uri.clone();
        let mut order = vec![first.clone()];
        let mut cur = first;
        while let Some(nxt) = sq.step_with_order(&cur, 1, false) {
            order.push(nxt.uri.clone());
            cur = nxt.uri.clone();
        }
        assert_eq!(order.len(), 5);
        let removed_mid = order[2].clone();
        let before_mid = order[0].clone();
        let after_mid = order[4].clone();
        assert!(sq.remove(&removed_mid));
        assert!(sq.owns_or_anchored(&removed_mid));

        // Move an item from AFTER the removed slot to Play Next after `removed_mid`.
        let after_item = QueueItem::new(after_mid.clone(), "After", Kind::Video);
        sq.insert_next(Some(&removed_mid), after_item);
        assert_eq!(
            sq.step_with_order(&removed_mid, 1, false).map(|i| &i.uri),
            Some(&after_mid)
        );
        assert_eq!(
            sq.step_with_order(&removed_mid, -1, false).map(|i| &i.uri),
            Some(&order[1])
        );

        // Move an item from BEFORE the removed slot to Play Next after `removed_mid`.
        let before_item = QueueItem::new(before_mid.clone(), "Before", Kind::Video);
        sq.insert_next(Some(&removed_mid), before_item);
        assert_eq!(
            sq.step_with_order(&removed_mid, 1, false).map(|i| &i.uri),
            Some(&before_mid)
        );
        assert_eq!(
            sq.step_with_order(&removed_mid, -1, false).map(|i| &i.uri),
            Some(&order[1])
        );

        sq.clear();
        assert!(!sq.owns_or_anchored(&removed_mid));
    }

    #[test]
    fn catalog_filter_handles_unicode_titlecase_and_caseless_invariant() {
        let make = |name: &str| {
            CatalogItem::from_local_entry(&Entry {
                path: PathBuf::from(format!("/{name}.mp4")),
                name: name.into(),
                kind: Kind::Video,
                size: 1,
                modified_secs: 1,
            })
        };
        assert!(super::matches_catalog_filter(
            &make("ǆep"),
            "ǅep",
            MediaFilter::All,
            |_| false
        ));
        assert!(super::matches_catalog_filter(
            &make("ǄEP"),
            "ǅep",
            MediaFilter::All,
            |_| false
        ));
        assert!(super::matches_catalog_filter(
            &make("ᾀ"),
            "ᾈ",
            MediaFilter::All,
            |_| false
        ));
    }

    #[test]
    fn shuffle_plan_avoids_boundary_repeats_and_advance_with_order_loops_continuously() {
        for len in [0usize, 1, 2, 3, 5] {
            for seed in 0..8u64 {
                for avoid in 0..len {
                    let fwd = super::build_shuffle_round(len, seed, Some(avoid), 1);
                    let rev = super::build_shuffle_round(len, seed, Some(avoid), -1);
                    assert_eq!(fwd.len(), len);
                    assert_eq!(rev.len(), len);
                    let mut sf = fwd.clone();
                    sf.sort_unstable();
                    assert_eq!(sf, (0..len).collect::<Vec<_>>());
                    let mut sr = rev.clone();
                    sr.sort_unstable();
                    assert_eq!(sr, (0..len).collect::<Vec<_>>());
                    if len >= 2 {
                        assert_ne!(fwd[0], avoid);
                        assert_ne!(*rev.last().unwrap(), avoid);
                    }
                }
            }
        }

        // Single-item queue: RepeatAll/Shuffle with wrap=true returns the sole item.
        let mut solo = PlayQueue::new();
        let u0 = MediaUri::Local(PathBuf::from("/solo.mp4"));
        solo.push(QueueItem::new(u0.clone(), "Solo", Kind::Video));
        solo.set_order_with_seed(QueueOrder::Shuffle, 1);
        assert_eq!(
            solo.advance_with_order(&u0, 1, true).map(|q| &q.uri),
            Some(&u0)
        );
        assert!(solo.advance_with_order(&u0, 1, false).is_none());

        // Multi-item queue: continuous shuffle-repeat across 3 full rounds never repeats
        // back-to-back across round boundaries while covering every track each round.
        let mut q = PlayQueue::new();
        for i in 0..4 {
            q.push(QueueItem::new(
                MediaUri::Local(PathBuf::from(format!("/q/{i}.mp4"))),
                format!("Track {i}"),
                Kind::Video,
            ));
        }
        q.set_order_with_seed(QueueOrder::Shuffle, 7);
        let mut cur = q.first_for_step(1).unwrap().uri.clone();
        for round in 0..3 {
            let mut seen = std::collections::HashSet::new();
            seen.insert(cur.clone());
            for _ in 0..3 {
                let next = q
                    .advance_with_order(&cur, 1, true)
                    .expect("shuffle round item")
                    .uri
                    .clone();
                assert_ne!(next, cur, "repeat within round {round}");
                assert!(seen.insert(next.clone()), "duplicate within round {round}");
                cur = next;
            }
            assert_eq!(seen.len(), 4);
            let next_round_first = q
                .advance_with_order(&cur, 1, true)
                .expect("next shuffle round start")
                .uri
                .clone();
            assert_ne!(
                next_round_first, cur,
                "back-to-back repeat across round {round} boundary"
            );
            cur = next_round_first;
        }
    }

    #[test]
    fn uri_index_preserves_exact_positions_across_rehash_deletes_moves_and_serde() {
        let make = |i: usize| {
            QueueItem::new(
                MediaUri::Local(PathBuf::from(format!("/library/item_{i:04}.mp4"))),
                format!("Item {i}"),
                Kind::Video,
            )
        };
        let assert_index_exact = |q: &PlayQueue| {
            assert_eq!(q.uri_index.len(), q.len());
            for (ix, item) in q.items().iter().enumerate() {
                assert_eq!(q.position_of(&item.uri), Some(ix), "index mismatch at {ix}");
            }
        };

        let mut q = PlayQueue::new();
        // Exercise several index resizes.
        for i in 0..300 {
            assert!(q.push(make(i)));
            assert!(!q.push(make(i)));
        }
        assert_index_exact(&q);

        // Large forward and backward moves.
        assert!(q.move_item(0, 299));
        assert_index_exact(&q);
        assert!(q.move_item(299, 0));
        assert_index_exact(&q);
        assert!(q.move_item(10, 250));
        assert_index_exact(&q);
        assert!(q.move_item(250, 5));
        assert_index_exact(&q);

        // Insert_next at beginning, middle, and end.
        let anchor = q.get(100).unwrap().uri.clone();
        q.insert_next(Some(&anchor), make(900));
        q.insert_next(None, make(901));
        let last_anchor = q.get(q.len() - 1).unwrap().uri.clone();
        q.insert_next(Some(&last_anchor), make(902));
        assert_index_exact(&q);

        // Delete across hash buckets (delete every 2nd and 3rd item).
        let mut removed_uris = Vec::new();
        for step in (0..q.len()).rev() {
            if step % 2 == 0 || step % 3 == 0 {
                let removed = q.remove_at(step).unwrap();
                removed_uris.push(removed.uri);
            }
        }
        assert_index_exact(&q);
        for uri in &removed_uris {
            assert_eq!(q.position_of(uri), None);
        }

        // Roundtrip through serde rebuilds `uri_index` upfront while enforcing unique URIs.
        let json = serde_json::to_string(&q).unwrap();
        let mut decoded: PlayQueue = serde_json::from_str(&json).unwrap();
        assert_index_exact(&decoded);
        assert!(decoded.push(make(999)));
        assert_index_exact(&decoded);
    }

    #[test]
    fn replace_keeps_live_selections_and_never_revives_a_removed_occurrence() {
        let mk = |n: usize| {
            QueueItem::new(
                MediaUri::Local(PathBuf::from(format!("/q/{n}.mp4"))),
                format!("Track {n}"),
                Kind::Video,
            )
        };

        // 1. Live preparing item present in replacement queue keeps live highlight and Next position.
        let mut q = PlayQueue::new();
        q.extend([mk(1), mk(2), mk(3)]);
        let u2 = mk(2).uri;
        q.prepare_selection(Some(&u2));

        let mut replacement = PlayQueue::new();
        replacement.extend([mk(1), mk(2), mk(3), mk(4)]);
        q.replace(replacement);
        assert!(q.select_prepared(&u2));
        assert_eq!(q.current_position(&u2), Some(1));
        assert_eq!(q.step(&u2, 1, false).map(|i| &i.uri), Some(&mk(3).uri));

        // The admitted occurrence was removed, then a fresh request selected its
        // replacement. A whole-list swap must keep the two choices distinct.
        q.prepare_selection(Some(&u2));
        q.admit_selection();
        assert!(q.remove(&u2));
        q.push(mk(2));
        q.prepare_selection(Some(&u2));
        let mut fresh = PlayQueue::new();
        fresh.extend([mk(5), mk(2)]);
        q.replace(fresh);
        assert!(q.finish_admission(Some(&u2)));
        assert_eq!(q.current_position(&u2), None);
        assert_eq!(q.step(&u2, 1, false).map(|i| &i.uri), Some(&mk(5).uri));
        assert!(q.select_prepared(&u2));
        assert_eq!(q.current_position(&u2), Some(1));

        // A missing item detaches to gap 0 so Next plays the head.
        let mut q_detached = PlayQueue::new();
        q_detached.extend([mk(1), mk(2)]);
        q_detached.prepare_selection(Some(&u2));
        let mut other = PlayQueue::new();
        other.extend([mk(10), mk(11)]);
        other.set_order_with_seed(QueueOrder::Shuffle, 7);
        let first_shuffled = other.first_for_step(1).unwrap().uri.clone();
        q_detached.replace(other);
        assert!(q_detached.select_prepared(&u2));
        assert_eq!(q_detached.current_position(&u2), None);
        assert_eq!(
            q_detached.step_with_order(&u2, 1, false).map(|i| &i.uri),
            Some(&first_shuffled)
        );
    }

    #[test]
    fn deserialize_deduplicates_duplicate_uris_preserving_first_occurrence_and_index_invariant() {
        let raw = r#"{
            "items": [
                {"uri": "https://example.com/a.mp4", "title": "First A", "kind": "video"},
                {"uri": "https://example.com/b.mp4", "title": "First B", "kind": "audio"},
                {"uri": "https://example.com/a.mp4", "title": "Duplicate A", "kind": "video"},
                {"uri": "https://example.com/c.mp4", "title": "First C", "kind": "video"},
                {"uri": "https://example.com/b.mp4", "title": "Duplicate B", "kind": "audio"}
            ],
            "order": "sequential"
        }"#;
        let mut q: PlayQueue = serde_json::from_str(raw).unwrap();
        assert_eq!(q.len(), 3);
        assert_eq!(q.uri_index.len(), 3);
        assert_eq!(q.get(0).unwrap().title, "First A");
        assert_eq!(q.get(1).unwrap().title, "First B");
        assert_eq!(q.get(2).unwrap().title, "First C");

        let ua = MediaUri::HttpUrl("https://example.com/a.mp4".into());
        assert!(q.remove(&ua));
        assert!(!q.contains(&ua));
        assert_eq!(q.len(), 2);
        assert_eq!(q.uri_index.len(), 2);
    }

    #[test]
    fn large_index_sort_and_unicode_scratch_filter_preserve_exact_semantics() {
        let mut items: Vec<CatalogItem> = (0..120)
            .rev()
            .map(|i| CatalogItem {
                uri: MediaUri::Local(PathBuf::from(format!("/dir/ep{i}.mkv"))),
                source_row: None,
                unavailable: false,
                name: if i % 15 == 0 {
                    format!("Übung_{i}.mkv")
                } else {
                    format!("ep{i}.mkv")
                },
                kind: if i >= 115 {
                    CatalogItemKind::Folder { folder_id: None }
                } else {
                    CatalogItemKind::Media(Kind::Video)
                },
                size: (i as u64) * 10,
                modified_secs: 1000 - i as u64,
                duration: None,
                subtitle: (i == 7).then(|| "Москва Live".into()),
                is_live: false,
                variants: Vec::new(),
            })
            .collect();

        sort_catalog_items(&mut items, SortBy::Name, true);
        assert!(items[..5].iter().all(CatalogItem::is_folder));
        assert_eq!(items[0].name, "ep115.mkv");
        assert_eq!(items[4].name, "ep119.mkv");
        assert!(!items[5].is_folder());

        let umlaut = filter_catalog_items(&items, "übung_30", MediaFilter::All, |_| false);
        assert_eq!(umlaut.len(), 1);
        assert_eq!(umlaut[0].name, "Übung_30.mkv");

        let cyrillic = filter_catalog_items(&items, "МОСКВА", MediaFilter::All, |_| false);
        assert_eq!(cyrillic.len(), 1);
        assert_eq!(cyrillic[0].name, "ep7.mkv");

        let greek_items: Vec<CatalogItem> = ["ΟΔΥΣΣΕΥΣ.mkv", "οδυσσευς.mkv"]
            .into_iter()
            .map(|name| CatalogItem {
                uri: MediaUri::Local(PathBuf::from(format!("/dir/{name}"))),
                source_row: None,
                unavailable: false,
                name: name.into(),
                kind: CatalogItemKind::Media(Kind::Video),
                size: 1,
                modified_secs: 1,
                duration: None,
                subtitle: None,
                is_live: false,
                variants: Vec::new(),
            })
            .collect();
        for q in ["ΟΔΥΣΣΕΥΣ", "οδυσσευς", "οδυσσευσ"] {
            assert_eq!(
                filter_catalog_items(&greek_items, q, MediaFilter::All, |_| false).len(),
                2,
                "greek final sigma filter failed for {q:?}"
            );
            for item in &greek_items {
                assert!(super::matches_catalog_filter(
                    item,
                    q,
                    MediaFilter::All,
                    |_| false
                ));
            }
        }
    }
}
