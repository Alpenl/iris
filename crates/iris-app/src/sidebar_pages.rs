//! Data rules for the two sidebar pages, 播放列表 (playlist) and 浏览 (browse).
//!
//! The GPUI layer renders these; everything that decides *what* shows lives here so it
//! can be tested without a window.

use std::borrow::Cow;
use std::ops::Range;
use std::rc::Rc;

use iris_api::CommandSpec;
use iris_api::v2::source::PlaylistEntry;
use iris_core::catalog::{CatalogItem, PlayQueue, QueueItem};
use iris_core::media_uri::MediaUri;
use iris_core::settings::OnEof;
use iris_core::store::Store;
use iris_plugin_host::PluginStatus;

use crate::catalog::CatalogController;
pub use crate::catalog::default_sidebar_mode;
use crate::plugins::{PluginController, PluginMediaSource};
use crate::state_util::EpisodeGridLayout;
pub use crate::state_util::{
    NUMBER_GRID_COLUMNS, NUMBER_GRID_MIN_ENTRIES, NUMBER_GRID_SEGMENT, episode_number,
};

/// Effective watch progress ratio (`0.0..=1.0`) for a playlist item, preferring real `Store`
/// watch records (including completed items) and falling back to plugin metadata
/// (`SourceEntry::watched_ratio`).
pub fn effective_watched_ratio(
    store: &Store,
    uri: &MediaUri,
    entry_watched_ratio: Option<f32>,
) -> Option<f32> {
    store
        .watched_ratio(uri)
        .or(entry_watched_ratio)
        .filter(|r| r.is_finite() && *r > 0.0)
        .map(|r| r.clamp(0.0, 1.0))
}

/// An earlier position alone is not evidence of playback.
pub fn is_row_watched(
    row_index: usize,
    anchor: Option<usize>,
    played: Range<usize>,
    watched_ratio: Option<f32>,
) -> bool {
    anchor != Some(row_index)
        && (played.contains(&row_index) || watched_ratio.is_some_and(|r| r.is_finite() && r > 0.0))
}

/// Tab label of a source inside its plugin's location: the text after the last
/// 「 · 」 in `name`, or the whole name when there is none.
pub fn source_tab_label(name: &str) -> &str {
    match name.rfind(" · ") {
        Some(at) => {
            let tail = name[at + " · ".len()..].trim();
            if tail.is_empty() { name } else { tail }
        }
        None => name,
    }
}

/// One recent / continue-watching item surfaced on the 浏览 home and empty-state UI.
#[derive(Clone, Debug, PartialEq)]
pub struct BrowseRecentItem {
    pub uri: MediaUri,
    pub title: Option<String>,
    pub display_name: String,
    pub progress_ratio: Option<f32>,
}

/// Returns up to `limit` recent / continue-watching items for the 浏览 home and empty-state UI.
/// Always returns an empty list when `privacy_mode` is enabled (without modifying `Store` on disk).
pub fn browse_home_recent_items(
    catalog: &CatalogController,
    privacy_mode: bool,
    limit: usize,
) -> Vec<BrowseRecentItem> {
    if privacy_mode || limit == 0 {
        return Vec::new();
    }
    let store = catalog.store();
    store
        .recent()
        .iter()
        .take(limit)
        .map(|uri| BrowseRecentItem {
            uri: uri.clone(),
            title: store.recent_title(uri).map(str::to_owned),
            display_name: store.recent_display_name(uri),
            progress_ratio: store.progress_ratio(uri),
        })
        .collect()
}

/// An entry in Browse Home 「位置」 contributed by media-source plugins:
/// either an independent user-managed location (e.g. a WebDAV server, whether
/// live or persisted as a dormant summary) or a plugin whose non-standalone
/// sources fold into one location with tabs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BrowseLocation<'a> {
    /// One standalone server/location promoted directly into 「位置」.
    Standalone(PluginMediaSource<'a>),
    /// One plugin's sources folded into a single 「位置」 entry.
    PluginGroup(PluginLocation<'a>),
}

impl<'a> BrowseLocation<'a> {
    pub fn plugin_id(&self) -> &'a str {
        match self {
            Self::Standalone(source) => source.plugin_id,
            Self::PluginGroup(group) => group.plugin_id,
        }
    }
}

/// Organizes unified [`PluginMediaSource`] entries into Browse Home 「位置」
/// entries, promoting standalone user-managed sources (such as live or dormant
/// WebDAV servers) to top-level entries while folding multi-tab plugin sources
/// by `plugin_id`.
pub fn browse_locations<'a>(sources: &[PluginMediaSource<'a>]) -> Vec<BrowseLocation<'a>> {
    let mut out: Vec<BrowseLocation<'a>> = Vec::new();
    for &source in sources {
        if source.standalone {
            out.push(BrowseLocation::Standalone(source));
        } else if let Some(BrowseLocation::PluginGroup(loc)) = out.iter_mut().find(|entry| {
            matches!(entry, BrowseLocation::PluginGroup(g) if g.plugin_id == source.plugin_id)
        }) {
            loc.sources.push(source);
        } else {
            out.push(BrowseLocation::PluginGroup(PluginLocation {
                plugin_id: source.plugin_id,
                plugin_name: source.plugin_name,
                icon: source.icon,
                sources: vec![source],
            }));
        }
    }
    out
}

/// One plugin's sources folded into a single 位置 entry on the browse home.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginLocation<'a> {
    pub plugin_id: &'a str,
    pub plugin_name: &'a str,
    /// Icon of the plugin's first source.
    pub icon: Option<&'a str>,
    /// Sources in catalog/manifest order.
    pub sources: Vec<PluginMediaSource<'a>>,
}

/// A plugin command shown in the playlist page's action button row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActionButton {
    pub command_id: String,
    pub label: String,
}

/// The current item's plugin commands that opted into the context menu, in manifest
/// order, labelled with the 「插件名：」 prefix removed from the title.
pub fn plugin_action_buttons(
    commands: &[(&str, &str, &CommandSpec)],
    plugin_id: &str,
) -> Vec<ActionButton> {
    commands
        .iter()
        .filter(|(pid, _, c)| *pid == plugin_id && c.context_menu)
        .map(|(_, pname, c)| ActionButton {
            command_id: c.id.clone(),
            label: strip_plugin_prefix(&c.title, pname).to_owned(),
        })
        .collect()
}

fn strip_plugin_prefix<'a>(title: &'a str, plugin_name: &str) -> &'a str {
    let Some(rest) = title.strip_prefix(plugin_name) else {
        return title;
    };
    let rest = rest.trim_start();
    let stripped = rest
        .strip_prefix('：')
        .or_else(|| rest.strip_prefix(':'))
        .map(str::trim_start);
    match stripped {
        Some(label) if !label.is_empty() => label,
        _ => title,
    }
}

/// A plugin opens the occurrence in the row key. Catalog entries stay borrowed
/// until an action has revalidated the key against the current source.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PlaylistTarget<'a> {
    PluginEntry,
    Catalog(&'a CatalogItem),
}

#[derive(Clone, Debug, PartialEq)]
pub struct PlaylistRow<'a> {
    pub key: PlaylistRowKey,
    pub title: &'a str,
    pub target: PlaylistTarget<'a>,
    /// Watch progress ratio (`0.0..=1.0`) from `Store` or plugin `SourceEntry::watched_ratio`.
    pub watched_ratio: Option<f32>,
    /// True for a played occurrence or real watch progress.
    pub watched: bool,
}

/// Which collapsible sections on the 播放列表 page are currently expanded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PlaylistExpansion {
    pub upcoming: bool,
    pub played: bool,
}

impl Default for PlaylistExpansion {
    fn default() -> Self {
        Self {
            upcoming: true,
            played: false,
        }
    }
}

/// Section header kind in the 播放列表 virtualized list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PlaylistSection {
    NowPlaying,
    Queue,
    Upcoming,
    Played,
}

/// Zero-clone descriptor of one virtualized row in the 播放列表 list.
///
/// Indices pair with [`PlaylistView`] O(1) lookup methods (`queue_item_by_index`,
/// `source_row`, `played_queue_item`) so `uniform_list` computes row data and
/// `effective_watched_ratio` lazily only for the visible range.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PlaylistVirtualRow {
    Section(PlaylistSection, usize),
    NowPlaying,
    /// Queue entry: `queue_index` is the real index in `PlayQueue::items()`.
    Queue {
        queue_index: usize,
    },
    /// Source entry at `source_index` (`0..view.source_len()`).
    Source {
        source_index: usize,
    },
    /// Number-grid segment header (1-based inclusive episode span `from..=to`).
    GridLabel {
        from: usize,
        to: usize,
    },
    /// Number-grid row covering source indices `start..end`.
    Grid {
        start: usize,
        end: usize,
    },
    /// Played queue entry at `played_index`, in chronological order.
    PlayedQueue {
        played_index: usize,
    },
}

/// Only the blank drop zone follows a changing tail. A row hit keeps its
/// original occurrence until the background path lookup has finished.
#[derive(Clone)]
pub enum QueueDrop {
    Append,
    Before(Rc<PlaylistRowKey>),
    After(Rc<PlaylistRowKey>),
}

/// Captured by pointer, keyboard and accessibility actions. Equality includes
/// both the exact displayed occurrence and the media identity, never the title.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct PlaylistRowKey {
    row: PlaylistVirtualRow,
    uri: MediaUri,
    occurrence: usize,
    revision: PlaylistRevision,
}

impl PlaylistRowKey {
    pub fn row(&self) -> PlaylistVirtualRow {
        self.row
    }
    pub fn uri(&self) -> &MediaUri {
        &self.uri
    }
    pub fn occurrence(&self) -> usize {
        self.occurrence
    }
}

#[derive(Hash, Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlaylistEdit {
    Play,
    Remove,
    MoveBy(isize),
    PlayNext,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct PlaylistRevision {
    queue: u64,
    source: u64,
    plugin: bool,
    mode: u8,
    round: u64,
}

enum PlaylistSourceRef<'a> {
    Empty,
    Plugin {
        plugin_id: &'a str,
        entries: &'a [PlaylistEntry],
    },
    Catalog(&'a crate::catalog::CatalogItems),
}

impl PlaylistSourceRef<'_> {
    fn len(&self) -> usize {
        match self {
            Self::Empty => 0,
            Self::Plugin { entries, .. } => entries.len(),
            Self::Catalog(items) => items.len(),
        }
    }
}

enum PlaybackOrigin {
    Idle,
    Source,
    // The selected row may still be opening, or have been removed during playback.
    Queue(Option<usize>),
}

/// Zero-clone, borrowed indexed view over the 播放列表 sidebar page.
///
/// Provides O(1) row counts, O(1) virtual row mapping, and lazy per-index
/// [`Self::source_row`] materialization so `uniform_list` renders large queues
/// and folders without cloning the full list or scanning `Store` on every frame.
pub struct PlaylistView<'a> {
    store: &'a Store,
    plugins: &'a PluginController,
    source_title: Option<&'a str>,
    action_plugin: Option<Cow<'a, str>>,
    source: PlaylistSourceRef<'a>,
    anchor: Option<usize>,
    revision: PlaylistRevision,
    played_slots: Range<usize>,
    source_order: Option<&'a [usize]>,
    queue: &'a PlayQueue,
    playback: PlaybackOrigin,
    played_queue: &'a [crate::catalog::PlayedQueueItem],
    grid: Option<&'a EpisodeGridLayout>,
    visible: usize,
}

impl<'a> PlaylistView<'a> {
    /// Builds a zero-clone indexed view for `current` (the media now playing or loading).
    pub fn new(
        catalog: &'a CatalogController,
        plugins: &'a PluginController,
        current: Option<&MediaUri>,
    ) -> Self {
        Self::with_mode(catalog, plugins, current, OnEof::Next)
    }

    pub fn with_mode(
        catalog: &'a CatalogController,
        plugins: &'a PluginController,
        current: Option<&MediaUri>,
        mode: OnEof,
    ) -> Self {
        let (queue_active, current_queue_index) = catalog.queue_playback(current);
        let playback = match current {
            None => PlaybackOrigin::Idle,
            Some(_) if queue_active => PlaybackOrigin::Queue(current_queue_index),
            Some(_) => PlaybackOrigin::Source,
        };
        let playing_queue_item = matches!(playback, PlaybackOrigin::Queue(_));
        let anchor_uri = if playing_queue_item {
            catalog.queue_return_anchor().or(current)
        } else {
            current
        };
        let action_plugin = match current {
            Some(MediaUri::Plugin { plugin_id, .. }) => Some(
                plugins
                    .list()
                    .iter()
                    .find(|p| p.id == *plugin_id)
                    .map_or_else(
                        || Cow::Owned(plugin_id.clone()),
                        |p| Cow::Borrowed(p.id.as_str()),
                    ),
            ),
            _ => plugins
                .active_stream_meta()
                .and_then(|m| m.plugin_id.as_deref().map(Cow::Borrowed)),
        };

        let mut source_title = None;
        let mut source = PlaylistSourceRef::Empty;
        let mut anchor = None;

        if let Some((pid, ix)) = plugins.playlist_position(anchor_uri) {
            source_title = plugin_playlist_source_title(plugins, pid);
            let entries = plugins.playlist();
            source = PlaylistSourceRef::Plugin {
                plugin_id: pid,
                entries,
            };
            anchor = Some(ix);
        } else if let Some((title, items, pos)) = catalog.play_source_view(anchor_uri)
            && (pos.is_some() || anchor_uri.is_none() || playing_queue_item)
        {
            source_title = Some(title);
            source = PlaylistSourceRef::Catalog(items);
            anchor = pos;
        }

        let plugin = matches!(source, PlaylistSourceRef::Plugin { .. });
        let (plan, source_revision) = if plugin {
            (plugins.playlist_shuffle(), plugins.playlist_revision())
        } else {
            (
                catalog.play_source_shuffle(),
                catalog.play_source_revision(),
            )
        };
        let shuffled = mode == OnEof::Shuffle;
        let source_order = shuffled.then(|| {
            let order = plan.order();
            if order.len() == source.len() {
                anchor = anchor.and_then(|ix| order.slot(ix));
                &order[..]
            } else {
                anchor = None;
                &[][..]
            }
        });
        let grid = match source {
            _ if shuffled => None,
            PlaylistSourceRef::Plugin { .. } => plugins.playlist_episode_grid(),
            PlaylistSourceRef::Catalog(_) => catalog.play_source_episode_grid(),
            PlaylistSourceRef::Empty => None,
        };
        let first =
            anchor.unwrap_or(0) + usize::from(anchor.is_some() && !catalog.queue().is_empty());
        let visible = grid.and_then(|g| g.segment(first)).unwrap_or_default();
        let revision = PlaylistRevision {
            queue: catalog.queue().revision(),
            source: source_revision,
            plugin,
            mode: mode as u8,
            round: plan.round(),
        };
        Self {
            revision,
            played_slots: plan.played_slots(anchor, shuffled),
            source_order,
            queue: catalog.queue(),
            store: catalog.store(),
            plugins,
            source_title,
            action_plugin,
            source,
            anchor,
            playback,
            played_queue: catalog.queue_played(),
            grid,
            visible,
        }
    }

    pub fn source_title(&self) -> Option<&'a str> {
        self.source_title
    }

    pub fn action_plugin(&self) -> Option<&str> {
        self.action_plugin.as_deref()
    }

    pub fn anchor(&self) -> Option<usize> {
        self.anchor
    }

    /// A cut-in retains the source anchor for return and navigation only.
    pub fn current_source_index(&self) -> Option<usize> {
        self.anchor
            .filter(|_| matches!(self.playback, PlaybackOrigin::Source))
    }

    pub fn is_playing_queue_item(&self) -> bool {
        matches!(self.playback, PlaybackOrigin::Queue(_))
    }

    pub fn current_queue_index(&self) -> Option<usize> {
        match self.playback {
            PlaybackOrigin::Queue(index) => index,
            _ => None,
        }
    }

    pub fn number_grid(&self) -> bool {
        self.grid.is_some()
    }

    pub fn show_episode_slot(&mut self, slot: usize) {
        if self.source_span().contains(&slot)
            && let Some(segment) = self.grid.and_then(|grid| grid.segment(slot))
        {
            self.visible = segment;
        }
    }

    /// First source slot and inclusive episode range for each non-empty segment.
    pub fn episode_segments(&self) -> &[(usize, usize, usize)] {
        self.grid.map_or(&[], |grid| &grid.segments)
    }

    pub fn episode_segment_index(&self) -> Option<usize> {
        self.grid.map(|_| self.visible)
    }

    /// Cells in the same displayed row as this source occurrence, excluding labels.
    pub fn episode_row(&self, source_index: usize) -> Option<Range<usize>> {
        let grid = self.grid?;
        if self.queue_is_empty() {
            return grid.row(source_index);
        }
        let slots = self.segment_slots(grid.segment(source_index)?);
        if !slots.contains(&source_index) {
            return None;
        }
        let first =
            slots.start + (source_index - slots.start) / NUMBER_GRID_COLUMNS * NUMBER_GRID_COLUMNS;
        Some(first..(first + NUMBER_GRID_COLUMNS).min(slots.end))
    }

    pub fn source_len(&self) -> usize {
        self.source.len()
    }

    /// 「第 n / N」 of the source, 1-based.
    pub fn position(&self) -> Option<(usize, usize)> {
        self.anchor.map(|ix| (ix + 1, self.source_len()))
    }

    /// Number of source rows visible in the current order (`source_order` under active
    /// shuffle, otherwise `source_len()`).
    pub fn visible_source_len(&self) -> usize {
        self.source_order
            .map_or_else(|| self.source_len(), |order| order.len())
    }

    /// Contiguous source display slots walked in the current sequential/shuffle run.
    pub fn played_slots(&self) -> Range<usize> {
        self.played_slots.clone()
    }

    // Source keys and episode numbers always refer to original display slots.
    // Only the tail after the return anchor will run after a manual queue.
    fn source_span(&self) -> Range<usize> {
        let end = self.visible_source_len();
        let start = if self.queue_is_empty() {
            0
        } else {
            self.anchor.map_or(0, |slot| slot + 1)
        };
        start.min(end)..end
    }

    pub fn segment_slots(&self, segment: usize) -> Range<usize> {
        let Some(grid) = self.grid.filter(|g| segment < g.segments.len()) else {
            return 0..0;
        };
        let slots = grid.slots(segment);
        slots.start.max(self.source_span().start).min(slots.end)..slots.end
    }

    pub fn has_upcoming(&self) -> bool {
        !self.source_span().is_empty()
    }

    pub fn navigable_source_range(&self, expanded: bool) -> Range<usize> {
        if expanded { self.source_span() } else { 0..0 }
    }

    pub fn queue_len(&self) -> usize {
        self.queue.len()
    }

    pub fn queue_is_empty(&self) -> bool {
        self.queue.is_empty()
    }

    pub fn queue_item_by_index(&self, index: usize) -> Option<&'a QueueItem> {
        self.queue.get(index)
    }

    pub fn first_queue_index(&self) -> Option<usize> {
        self.queue_index(0)
    }

    pub fn last_queue_index(&self) -> Option<usize> {
        self.queue_index(self.queue_len().checked_sub(1)?)
    }

    pub fn queue_index(&self, slot: usize) -> Option<usize> {
        match self.queue.shuffle_order() {
            Some(order) => order.get(slot).copied(),
            None => (slot < self.queue_len()).then_some(slot),
        }
    }

    pub fn queue_key_at_slot(&self, slot: usize) -> Option<PlaylistRowKey> {
        self.row_key(PlaylistVirtualRow::Queue {
            queue_index: self.queue_index(slot)?,
        })
    }

    pub fn queue_drop_slot(&self, target: &QueueDrop) -> Option<usize> {
        match target {
            QueueDrop::Append => Some(self.queue_len()),
            QueueDrop::Before(key) => self.queue_row_slot(key),
            QueueDrop::After(key) => Some(self.queue_row_slot(key)? + 1),
        }
    }

    pub(crate) fn queue_row_slot(&self, key: &PlaylistRowKey) -> Option<usize> {
        let PlaylistVirtualRow::Queue { queue_index } = key.row() else {
            return None;
        };
        self.matches_row(key)
            .then(|| self.queue_slot(queue_index))
            .flatten()
    }

    pub fn queue_slot(&self, index: usize) -> Option<usize> {
        self.queue.slot_of(index)
    }

    fn occurrence_at(&self, index: usize) -> Option<usize> {
        match self.source_order {
            Some(order) => order.get(index).copied(),
            None => (index < self.source_len()).then_some(index),
        }
    }

    fn row_identity(&self, row: PlaylistVirtualRow) -> Option<(Cow<'a, MediaUri>, usize)> {
        Some(match row {
            PlaylistVirtualRow::Queue { queue_index } => (
                Cow::Borrowed(&self.queue_item_by_index(queue_index)?.uri),
                queue_index,
            ),
            PlaylistVirtualRow::PlayedQueue { played_index } => (
                Cow::Borrowed(&self.played_queue_item(played_index)?.uri),
                played_index,
            ),
            PlaylistVirtualRow::Source { source_index } => {
                let ix = self.occurrence_at(source_index)?;
                let uri = match self.source {
                    PlaylistSourceRef::Empty => return None,
                    PlaylistSourceRef::Catalog(items) => Cow::Borrowed(&items.get(ix)?.uri),
                    PlaylistSourceRef::Plugin { plugin_id, entries } => {
                        let entry = entries.get(ix)?;
                        Cow::Owned(MediaUri::Plugin {
                            plugin_id: plugin_id.to_owned(),
                            source_id: entry.source_id.clone(),
                            entry_id: entry.entry_id.clone(),
                        })
                    }
                };
                (uri, ix)
            }
            _ => return None,
        })
    }

    pub fn row_key(&self, row: PlaylistVirtualRow) -> Option<PlaylistRowKey> {
        let (uri, occurrence) = self.row_identity(row)?;
        Some(PlaylistRowKey {
            uri: uri.into_owned(),
            row,
            occurrence,
            revision: self.revision,
        })
    }

    /// Resolve a plugin's base index only against its originating queue.
    pub fn queue_target(&self, revision: u64, index: u32) -> Option<PlaylistRowKey> {
        if self.revision.queue != revision {
            return None;
        }
        self.row_key(PlaylistVirtualRow::Queue {
            queue_index: index as usize,
        })
    }

    pub fn matches_row(&self, key: &PlaylistRowKey) -> bool {
        key.revision == self.revision
            && self
                .row_identity(key.row)
                .is_some_and(|(uri, occurrence)| occurrence == key.occurrence && *uri == key.uri)
    }

    pub fn played_queue_item(&self, played_index: usize) -> Option<&'a QueueItem> {
        Some(&self.played_queue.get(played_index)?.item)
    }

    fn source_at(&self, occurrence: usize) -> Option<(&'a str, PlaylistTarget<'a>)> {
        match self.source {
            PlaylistSourceRef::Empty => None,
            PlaylistSourceRef::Plugin { entries, .. } => {
                Some((&entries.get(occurrence)?.title, PlaylistTarget::PluginEntry))
            }
            PlaylistSourceRef::Catalog(items) => {
                let item = items.get(occurrence)?;
                Some((&item.name, PlaylistTarget::Catalog(item)))
            }
        }
    }

    pub fn source_title_at(&self, index: usize) -> Option<&'a str> {
        Some(self.source_at(self.occurrence_at(index)?)?.0)
    }

    /// Revalidate source actions after a refresh, reorder, or change of mode.
    pub fn source_target(&self, key: &PlaylistRowKey) -> Option<PlaylistTarget<'a>> {
        if !matches!(key.row, PlaylistVirtualRow::Source { .. }) || !self.matches_row(key) {
            return None;
        }
        Some(self.source_at(key.occurrence)?.1)
    }

    /// Materialize one visible row. Display, progress and gestures share one occurrence.
    pub fn source_row(&self, index: usize) -> Option<PlaylistRow<'a>> {
        let key = self.row_key(PlaylistVirtualRow::Source {
            source_index: index,
        })?;
        let (title, target) = self.source_at(key.occurrence)?;
        let row_uri = match target {
            PlaylistTarget::PluginEntry => key.uri(),
            PlaylistTarget::Catalog(item) => item.row_uri(),
        };
        let entry_watched = match row_uri {
            MediaUri::Plugin {
                plugin_id,
                source_id,
                entry_id,
            } => self
                .plugins
                .source_entry_for_plugin(plugin_id, source_id, entry_id)
                .and_then(|entry| entry.watched_ratio),
            _ => None,
        };
        let ratio = effective_watched_ratio(self.store, key.uri(), entry_watched);
        let watched = is_row_watched(index, self.anchor, self.played_slots.clone(), ratio);
        Some(PlaylistRow {
            key,
            title,
            target,
            watched_ratio: ratio.or(watched.then_some(1.0)),
            watched,
        })
    }

    fn queue_rows(&self, has_now_playing: bool) -> Range<usize> {
        let separate = has_now_playing
            && self.current_queue_index().is_none()
            && (!self.queue_is_empty() || self.current_source_index().is_none());
        let start = if separate { 2 } else { 0 };
        start..start + usize::from(!self.queue_is_empty()) + self.queue_len()
    }

    fn upcoming_row_count(&self, expanded: bool) -> usize {
        if !self.has_upcoming() {
            0
        } else if !expanded {
            1
        } else if self.number_grid() {
            1 + self
                .segment_slots(self.visible)
                .len()
                .div_ceil(NUMBER_GRID_COLUMNS)
        } else {
            1 + self.source_span().len()
        }
    }

    /// O(1) total virtual row count for `uniform_list`.
    pub fn virtual_row_count(&self, has_now_playing: bool, expansion: PlaylistExpansion) -> usize {
        let played_start =
            self.queue_rows(has_now_playing).end + self.upcoming_row_count(expansion.upcoming);
        let played_count = self.played_queue.len();
        if played_count == 0 {
            played_start
        } else if expansion.played {
            played_start + 1 + played_count
        } else {
            played_start + 1
        }
    }

    /// O(1) flat row lookup for `uniform_list` rendering.
    pub fn virtual_row_at(
        &self,
        flat_index: usize,
        has_now_playing: bool,
        expansion: PlaylistExpansion,
    ) -> Option<PlaylistVirtualRow> {
        let queue = self.queue_rows(has_now_playing);
        if flat_index < queue.start {
            return Some(if flat_index == 0 {
                PlaylistVirtualRow::Section(PlaylistSection::NowPlaying, 0)
            } else {
                PlaylistVirtualRow::NowPlaying
            });
        }
        if !queue.is_empty() && flat_index == queue.start {
            return Some(PlaylistVirtualRow::Section(
                PlaylistSection::Queue,
                self.queue_len(),
            ));
        }
        if flat_index < queue.end {
            let queue_index = self.queue_index(flat_index - queue.start - 1)?;
            return Some(PlaylistVirtualRow::Queue { queue_index });
        }
        let rel = flat_index - queue.end;
        let upcoming = self.upcoming_row_count(expansion.upcoming);
        if rel < upcoming {
            if let Some(grid) = self.grid.filter(|_| expansion.upcoming) {
                let (_, from, to) = grid.segments[self.visible];
                return Some(if rel == 0 {
                    PlaylistVirtualRow::GridLabel { from, to }
                } else {
                    let slots = self.segment_slots(self.visible);
                    let start = slots.start + (rel - 1) * NUMBER_GRID_COLUMNS;
                    let end = (start + NUMBER_GRID_COLUMNS).min(slots.end);
                    PlaylistVirtualRow::Grid { start, end }
                });
            }
            let span = self.source_span();
            return Some(if rel == 0 {
                PlaylistVirtualRow::Section(PlaylistSection::Upcoming, span.len())
            } else {
                PlaylistVirtualRow::Source {
                    source_index: span.start + rel - 1,
                }
            });
        }
        let played_count = self.played_queue.len();
        if played_count == 0 {
            return None;
        }
        let rel = rel - upcoming;
        if rel == 0 {
            return Some(PlaylistVirtualRow::Section(
                PlaylistSection::Played,
                played_count,
            ));
        }
        if !expansion.played {
            return None;
        }
        let body_rel = rel - 1;
        (body_rel < played_count).then(|| PlaylistVirtualRow::PlayedQueue {
            played_index: played_count - 1 - body_rel,
        })
    }

    /// Find the current display slot of a real queue item.
    pub fn flat_row_index_for_queue(
        &self,
        queue_index: usize,
        has_now_playing: bool,
    ) -> Option<usize> {
        Some(self.queue_rows(has_now_playing).start + 1 + self.queue_slot(queue_index)?)
    }

    /// O(1) flat row index for scrolling to a source item or number-grid cell.
    pub fn flat_row_index_for_source(
        &self,
        source_index: usize,
        has_now_playing: bool,
        expansion: PlaylistExpansion,
    ) -> Option<usize> {
        if !self
            .navigable_source_range(expansion.upcoming)
            .contains(&source_index)
        {
            return None;
        }
        let upcoming_start = self.queue_rows(has_now_playing).end;
        if self.number_grid() {
            let slots = self.segment_slots(self.visible);
            return slots
                .contains(&source_index)
                .then(|| upcoming_start + 1 + (source_index - slots.start) / NUMBER_GRID_COLUMNS);
        }
        Some(upcoming_start + 1 + source_index - self.source_span().start)
    }
}

fn plugin_playlist_source_title<'a>(plugins: &'a PluginController, pid: &str) -> Option<&'a str> {
    if plugins.is_safe_mode() {
        return None;
    }
    let info = plugins.list().iter().find(|p| {
        p.id == pid
            && p.enabled
            && matches!(
                p.status,
                PluginStatus::Dormant | PluginStatus::Loading | PluginStatus::Ready
            )
    })?;
    let has_sources = info.has_capability(iris_api::v2::Capability::MediaSource)
        && if let Some(snapshot) = info.sources.as_ref().filter(|s| s.dynamic) {
            !snapshot.sources.is_empty()
        } else {
            info.sources.as_ref().is_some_and(|s| !s.sources.is_empty())
                || info
                    .manifest
                    .as_ref()
                    .is_some_and(|m| !m.sources.is_empty())
                || info
                    .source_summaries
                    .values()
                    .any(|entries| !entries.is_empty())
        };
    if has_sources {
        return Some(
            info.manifest
                .as_ref()
                .map_or(info.id.as_str(), |m| m.name.as_str()),
        );
    }
    info.manifest
        .as_ref()
        .filter(|m| !m.commands.is_empty())
        .map(|m| m.name.as_str())
}

#[cfg(test)]
mod tests {
    use iris_api::v2::source::SourceDescriptor;
    use std::path::{Path, PathBuf};
    use std::time::Instant;

    use futures::channel::mpsc::UnboundedReceiver;
    use iris_core::bookmarks::LocationStore;
    use iris_core::catalog::{LocalDirectory, QueueOrder, SidebarMode};
    use iris_core::library::{Entry, Kind, SortBy, SortOrder};
    use iris_core::vault::CredentialVault;
    use iris_plugin_host::PluginHost;

    use super::*;
    use crate::test_support::TempDir;

    fn video(path: PathBuf, name: impl Into<String>) -> Entry {
        Entry {
            path,
            name: name.into(),
            kind: Kind::Video,
            size: 0,
            modified_secs: 0,
        }
    }

    fn playlist_directory(label: &str) -> (TempDir, PathBuf) {
        let dir = TempDir::new(label);
        let data = dir.0.join("app-data");
        std::fs::create_dir_all(&data).unwrap();
        (dir, data)
    }

    fn local_playlist(
        data: &Path,
        entries: Vec<Entry>,
        current: &MediaUri,
        store: Store,
        safe_mode: bool,
    ) -> (CatalogController, PluginController, UnboundedReceiver<()>) {
        let folder = current.as_local_path().unwrap().parent().unwrap();
        let host = PluginHost::open_in(data, CredentialVault::in_memory(), &[], safe_mode)
            .expect("open test PluginHost");
        let (plugins, wake_rx) =
            PluginController::open_window(host, &[], "graphite", Instant::now());
        let mut catalog = CatalogController::with_stores(
            LocationStore::load_from(&data.join("locations.json")),
            store,
            SidebarMode::Playlist,
            SortBy::Name,
            SortOrder::Asc,
        );
        catalog.set_local_directory(
            LocalDirectory {
                folder: Some(folder.to_owned()),
                entries,
                subfolders: Vec::new(),
            },
            &plugins,
            Some(current),
            current.as_local_path(),
        );
        (catalog, plugins, wake_rx)
    }

    fn src(id: &str, name: &str, icon: Option<&str>) -> SourceDescriptor {
        SourceDescriptor {
            id: id.into(),
            name: name.into(),
            subtitle: None,
            icon: icon.map(Into::into),
            badge: None,
            supports_search: false,
            requires_auth: false,
            auth_command_id: None,
            configurable: false,
            removable: false,
        }
    }

    fn cmd(id: &str, title: &str, context_menu: bool) -> CommandSpec {
        CommandSpec {
            id: id.into(),
            title: title.into(),
            subtitle: None,
            shortcut_hint: None,
            context_menu,
        }
    }

    #[test]
    fn tab_label_is_text_after_last_separator() {
        assert_eq!(source_tab_label("哔哩哔哩 · 收藏"), "收藏");
        assert_eq!(source_tab_label("B站 · 我的 · 稍后再看"), "稍后再看");
        assert_eq!(source_tab_label("红果短剧"), "红果短剧");
        assert_eq!(source_tab_label("a·b"), "a·b");
        assert_eq!(source_tab_label("尾巴 · "), "尾巴 · ");
    }

    #[test]
    fn browse_locations_promotes_standalone_sources_and_groups_tabbed_plugins() {
        let mut nas_a = src("home-nas", "家里的 NAS", Some("globe"));
        nas_a.configurable = true;
        nas_a.removable = true;
        let mut nas_b = src("work-dav", "公司 Nextcloud", Some("globe"));
        nas_b.configurable = true;
        nas_b.removable = true;
        let bili_fav = src("fav", "哔哩哔哩 · 收藏", Some("bilibili"));
        let bili_later = src("later", "哔哩哔哩 · 稍后再看", Some("clock"));

        let list = [
            PluginMediaSource::from_descriptor("iris.webdav", "WebDAV 远程存储", &nas_a),
            PluginMediaSource::from_descriptor("bili", "哔哩哔哩", &bili_fav),
            PluginMediaSource::from_descriptor("iris.webdav", "WebDAV 远程存储", &nas_b),
            PluginMediaSource::from_descriptor("bili", "哔哩哔哩", &bili_later),
        ];
        let locs = browse_locations(&list);
        assert_eq!(locs.len(), 3);
        assert!(matches!(
            locs[0],
            BrowseLocation::Standalone(source)
                if source.plugin_id == "iris.webdav"
                    && source.id == "home-nas"
                    && source.name == "家里的 NAS"
        ));
        assert!(matches!(
            &locs[1],
            BrowseLocation::PluginGroup(g) if g.plugin_id == "bili" && g.sources.len() == 2
        ));
        assert!(matches!(
            locs[2],
            BrowseLocation::Standalone(source)
                if source.plugin_id == "iris.webdav" && source.id == "work-dav"
        ));
    }

    #[test]
    fn browse_locations_promotes_dormant_provider_summaries_and_groups_non_provider_summaries() {
        let dormant_webdav = PluginMediaSource {
            plugin_id: "iris.webdav",
            plugin_name: "WebDAV 远程存储",
            id: "6pan",
            name: "6盘",
            subtitle: None,
            icon: Some("globe"),
            standalone: true,
            configurable: true,
            removable: true,
        };
        let dormant_tab_a = PluginMediaSource {
            plugin_id: "vendor.tabs",
            plugin_name: "云端媒体库",
            id: "movies",
            name: "电影",
            subtitle: None,
            icon: Some("folder"),
            standalone: false,
            configurable: false,
            removable: false,
        };
        let dormant_tab_b = PluginMediaSource {
            plugin_id: "vendor.tabs",
            plugin_name: "云端媒体库",
            id: "series",
            name: "剧集",
            subtitle: None,
            icon: Some("folder"),
            standalone: false,
            configurable: false,
            removable: false,
        };

        let locs = browse_locations(&[dormant_webdav, dormant_tab_a, dormant_tab_b]);
        assert_eq!(locs.len(), 2);
        assert_eq!(locs[0], BrowseLocation::Standalone(dormant_webdav));
        assert!(matches!(
            &locs[1],
            BrowseLocation::PluginGroup(g)
                if g.plugin_id == "vendor.tabs"
                    && g.plugin_name == "云端媒体库"
                    && g.sources.len() == 2
                    && g.sources[0].id == "movies"
                    && g.sources[1].id == "series"
        ));
    }

    #[test]
    fn action_buttons_keep_manifest_order_and_strip_plugin_prefix() {
        let c1 = cmd("like", "哔哩哔哩：点赞", true);
        let c2 = cmd("hidden", "哔哩哔哩：设置", false);
        let c3 = cmd("coin", "哔哩哔哩: 投币", true);
        let c4 = cmd("plain", "一键三连", true);
        let other = cmd("x", "别的插件：动作", true);
        let commands = [
            ("bili", "哔哩哔哩", &c1),
            ("bili", "哔哩哔哩", &c2),
            ("other", "别的插件", &other),
            ("bili", "哔哩哔哩", &c3),
            ("bili", "哔哩哔哩", &c4),
        ];
        let buttons = plugin_action_buttons(&commands, "bili");
        assert_eq!(
            buttons
                .iter()
                .map(|b| (b.command_id.as_str(), b.label.as_str()))
                .collect::<Vec<_>>(),
            [("like", "点赞"), ("coin", "投币"), ("plain", "一键三连")]
        );
        assert!(plugin_action_buttons(&commands, "none").is_empty());
        // A bare plugin name is not stripped down to nothing.
        assert_eq!(strip_plugin_prefix("哔哩哔哩：", "哔哩哔哩"), "哔哩哔哩：");
    }

    #[test]
    fn episode_numbers_cover_digits_chapter_and_part_forms() {
        assert_eq!(episode_number("12"), Some(12));
        assert_eq!(episode_number(" 007 "), Some(7));
        assert_eq!(episode_number("第 3 集"), Some(3));
        assert_eq!(episode_number("第45话"), Some(45));
        assert_eq!(episode_number("P8"), Some(8));
        assert_eq!(episode_number("p10"), Some(10));
        assert_eq!(episode_number("第3集 重逢"), None);
        assert_eq!(episode_number("Pilot"), None);
        assert_eq!(episode_number(""), None);
        assert_eq!(episode_number("第集"), None);
    }

    #[test]
    fn number_grid_needs_more_than_thirty_sequence_titles() {
        let thirty: Vec<String> = (1..=30).map(|n| format!("第{n}集")).collect();
        assert!(EpisodeGridLayout::new(thirty.iter().map(String::as_str)).is_none());
        let thirty_one: Vec<String> = (1..=31).map(|n| format!("第{n}集")).collect();
        assert!(EpisodeGridLayout::new(thirty_one.iter().map(String::as_str)).is_some());
        let mut mixed = thirty_one.clone();
        mixed[5] = "花絮".into();
        assert!(EpisodeGridLayout::new(mixed.iter().map(String::as_str)).is_none());
        let parts: Vec<String> = (1..=40).map(|n| format!("P{n}")).collect();
        assert!(EpisodeGridLayout::new(parts.iter().map(String::as_str)).is_some());
    }

    #[test]
    fn repeated_episode_ranges_retain_their_own_slots() {
        let mut titles = ["P3"; 34];
        titles[..3].copy_from_slice(&["P1", "P31", "P2"]);
        let grid = EpisodeGridLayout::new(titles.into_iter()).unwrap();
        assert_eq!(grid.segments, [(0, 1, 30), (1, 31, 31), (2, 1, 30)]);
        assert_eq!(grid.segment(2), Some(2));
        assert_eq!(grid.row(2), Some(2..8));
        assert_eq!(grid.row(33), Some(32..34));
        assert_eq!(grid.row(34), None);
    }

    #[test]
    fn sparse_grid_keeps_provider_order_and_skips_empty_number_ranges() {
        for last in [31, 100, 101, 398, 1000] {
            let mut episodes: Vec<_> = (1..=last)
                .filter(|n| last == 31 || !(31..=60).contains(n))
                .map(|n| format!("P{n}"))
                .collect();
            for _ in 0..2 {
                let grid = EpisodeGridLayout::new(episodes.iter().map(String::as_str)).unwrap();
                for (i, title) in episodes.iter().enumerate() {
                    let row = grid.row(i).unwrap();
                    assert!(row.contains(&i) && row.len() <= NUMBER_GRID_COLUMNS);
                    let group = (episode_number(title).unwrap() - 1) / NUMBER_GRID_SEGMENT as u32;
                    assert!(
                        row.into_iter()
                            .all(|ix| (episode_number(&episodes[ix]).unwrap() - 1)
                                / NUMBER_GRID_SEGMENT as u32
                                == group)
                    );
                }
                assert_eq!(grid.row(episodes.len()), None);
                episodes.reverse();
            }
        }
    }

    #[test]
    fn view_splits_source_rows_around_the_anchor() {
        let (temp, data_dir) = playlist_directory("sidebar-split");
        let dir = &temp.0;
        let entries: Vec<Entry> = ["a", "b", "c", "d"]
            .into_iter()
            .map(|name| video(dir.join(format!("{name}.mp4")), name))
            .collect();
        let uri_b = MediaUri::Local(dir.join("b.mp4"));
        let (catalog, plugins, _wake_rx) = local_playlist(
            &data_dir,
            entries,
            &uri_b,
            Store::load_from_dir(&data_dir),
            true,
        );
        let view = PlaylistView::new(&catalog, &plugins, Some(&uri_b));
        assert_eq!(view.position(), Some((2, 4)));
        let all_titles: Vec<_> = (0..view.visible_source_len())
            .filter_map(|ix| view.source_title_at(ix))
            .collect();
        assert_eq!(all_titles, ["a", "b", "c", "d"]);
        assert!(
            view.played_slots().is_empty(),
            "jumping straight to b did not play a"
        );
        assert!(!view.source_row(0).unwrap().watched);

        let expanded = PlaylistExpansion::default();
        assert_eq!(view.virtual_row_count(true, expanded), 5);
        assert_eq!(
            view.virtual_row_at(0, true, expanded),
            Some(PlaylistVirtualRow::Section(PlaylistSection::Upcoming, 4))
        );
        assert_eq!(view.flat_row_index_for_source(1, true, expanded), Some(2));
        assert_eq!(
            view.virtual_row_at(2, true, expanded),
            Some(PlaylistVirtualRow::Source { source_index: 1 })
        );
        let idle = PlaylistView::new(&catalog, &plugins, None);
        assert_eq!(idle.position(), None);
        assert_eq!(idle.visible_source_len(), 4);
        assert!(idle.played_slots().is_empty());
    }

    #[test]
    fn browse_home_recent_items_hides_history_when_privacy_mode_is_enabled() {
        let temp = TempDir::new("sidebar-privacy");
        let dir = &temp.0;
        let clip = dir.join("episode.mkv");
        std::fs::write(&clip, b"data").unwrap();
        let data_dir = dir.join("data");
        let loc_file = data_dir.join("locations.json");
        let mut catalog = CatalogController::with_stores(
            LocationStore::load_from(&loc_file),
            Store::load_from_dir(&data_dir),
            SidebarMode::Browse,
            SortBy::Name,
            SortOrder::Asc,
        );
        let uri = MediaUri::Local(clip.clone());
        catalog.record_media_opened(Some(uri.clone()), true, None);
        assert!(catalog.record_progress(
            Some(crate::plugins::PlayerProgress::Local {
                path: clip,
                pos: 45.0,
                dur: 100.0,
                eof: false,
            }),
            true,
            false,
            false,
        ));

        let visible = browse_home_recent_items(&catalog, false, 20);
        assert_eq!(visible.len(), 1);
        assert_eq!(visible[0].uri, uri);
        assert!(visible[0].progress_ratio.is_some());

        // Privacy mode returns an empty list without mutating underlying Store history.
        assert!(browse_home_recent_items(&catalog, true, 20).is_empty());
        assert_eq!(catalog.store().recent().len(), 1);
    }

    #[test]
    fn default_sidebar_mode_uses_playlist_when_media_active_and_browse_when_idle() {
        assert_eq!(default_sidebar_mode(true), SidebarMode::Playlist);
        assert_eq!(default_sidebar_mode(false), SidebarMode::Browse);
    }

    #[test]
    fn episode_watched_dimming_uses_store_progress_plugin_ratio_and_anchor() {
        let (temp, data_dir) = playlist_directory("sidebar-watched");
        let dir = &temp.0;
        let uris: Vec<MediaUri> = (1..=4)
            .map(|n| MediaUri::Local(dir.join(format!("ep{n}.mp4"))))
            .collect();
        let entries: Vec<Entry> = (1..=4)
            .map(|n| video(dir.join(format!("ep{n}.mp4")), format!("第{n}集")))
            .collect();

        // Seed ep4 as a near-end record that could have been written by an older
        // host. New samples reject this position, while the reader still needs
        // to expose it as watched without offering it as a resume point.
        let ep4_key = uris[3].to_uri_string();
        let ep4_hex: String = ep4_key
            .as_bytes()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        std::fs::write(
            data_dir.join("records.tsv"),
            format!("{ep4_hex}\t0\t595.000\t600.000\n"),
        )
        .unwrap();

        let mut store = Store::load_from_dir(&data_dir);
        // ep2 (current anchor) has progress, ep3 has mid-video progress, ep4 is completed near-end
        // (where `Store::progress_ratio` returns None, but `Store::watched_ratio` keeps real ratio).
        store.remember(&uris[1], 40.0, 600.0, false);
        store.remember(&uris[2], 180.0, 600.0, false);
        assert!(store.progress_ratio(&uris[3]).is_none());
        assert!(store.watched_ratio(&uris[3]).is_some_and(|r| r > 0.95));

        // Pure helper fallback to plugin entry ratio when Store has no record.
        assert_eq!(
            effective_watched_ratio(&store, &uris[0], Some(0.6)),
            Some(0.6)
        );
        assert_eq!(effective_watched_ratio(&store, &uris[0], Some(0.0)), None);
        assert_eq!(
            effective_watched_ratio(&store, &uris[0], Some(f32::NAN)),
            None
        );
        assert!(is_row_watched(0, Some(1), 0..1, None));
        assert!(!is_row_watched(1, Some(1), 0..1, Some(0.9)));
        assert!(is_row_watched(2, Some(1), 0..1, Some(0.3)));
        assert!(!is_row_watched(2, Some(1), 0..1, None));

        // End-to-end `PlaylistView::new`: anchor is ep2 (index 1).
        let (catalog, plugins, _wake_rx) =
            local_playlist(&data_dir, entries, &uris[1], store, false);
        let view = PlaylistView::new(&catalog, &plugins, Some(&uris[1]));
        assert_eq!(view.anchor(), Some(1));
        assert_eq!(view.source_len(), 4);
        let r0 = view.source_row(0).unwrap();
        let r1 = view.source_row(1).unwrap();
        let r2 = view.source_row(2).unwrap();
        let r3 = view.source_row(3).unwrap();
        // An unplayed item before the selected occurrence remains unwatched.
        assert!(!r0.watched);
        assert_eq!(r0.watched_ratio, None);
        // ep2: active anchor -> NEVER dimmed as watched even with Store progress.
        assert!(!r1.watched);
        assert!(r1.watched_ratio.is_some());
        // ep3: after anchor, mid-video Store progress -> dimmed + ratio populated.
        assert!(r2.watched);
        assert!((r2.watched_ratio.unwrap() - 0.3).abs() < 0.01);
        // ep4: after anchor, near-end Store completion -> dimmed + high ratio populated.
        assert!(r3.watched);
        assert!(r3.watched_ratio.unwrap() > 0.95);
    }

    #[test]
    fn playlist_view_zero_clone_indexing_and_virtual_rows() {
        let (temp, data_dir) = playlist_directory("sidebar-view");
        let dir = &temp.0;
        // 1. Regular list with anchor + skipped playing queue item + played queue items.
        let mut store = Store::load_from_dir(&data_dir);
        let uris: Vec<MediaUri> = (1..=5)
            .map(|n| MediaUri::Local(dir.join(format!("ep{n}.mp4"))))
            .collect();
        let entries: Vec<Entry> = (1..=5)
            .map(|n| video(dir.join(format!("ep{n}.mp4")), format!("Episode {n}")))
            .collect();
        store.remember(&uris[3], 120.0, 600.0, false);

        let (mut catalog, plugins, _wake_rx) =
            local_playlist(&data_dir, entries, &uris[1], store, false);
        let q0 = MediaUri::HttpUrl("https://cdn.example.com/q0.mp4".into());
        let q1 = MediaUri::HttpUrl("https://cdn.example.com/q1.mp4".into());
        let q2 = MediaUri::HttpUrl("https://cdn.example.com/q2.mp4".into());
        assert!(catalog.push_queue_item(QueueItem::new(q0.clone(), "Q0", Kind::Video)));
        assert!(catalog.push_queue_item(QueueItem::new(q1.clone(), "Q1", Kind::Video)));
        assert!(catalog.push_queue_item(QueueItem::new(q2.clone(), "Q2", Kind::Video)));

        let collapsed = PlaylistExpansion {
            upcoming: false,
            played: false,
        };
        let expanded_upcoming = PlaylistExpansion {
            upcoming: true,
            played: false,
        };
        let all_expanded = PlaylistExpansion {
            upcoming: true,
            played: true,
        };

        let view = PlaylistView::new(&catalog, &plugins, Some(&q1));
        assert_eq!(view.current_queue_index(), Some(1));
        assert_eq!(view.queue_len(), 3);
        assert_eq!(view.queue_item_by_index(1).unwrap().uri, q1);
        for queue_index in 0..3 {
            assert_eq!(
                view.flat_row_index_for_queue(queue_index, true),
                Some(queue_index + 1)
            );
            assert_eq!(
                view.virtual_row_at(queue_index + 1, true, collapsed),
                Some(PlaylistVirtualRow::Queue { queue_index })
            );
        }
        assert_eq!(view.flat_row_index_for_queue(3, true), None);

        // Playing source item uris[2] (anchor = 2) verifies full in-place source list & virtual row math.
        let src_view = PlaylistView::new(&catalog, &plugins, Some(&uris[2]));
        assert_eq!(src_view.anchor(), Some(2));
        assert_eq!(src_view.position(), Some((3, 5)));
        assert_eq!(src_view.visible_source_len(), 5);
        assert!(PlaylistExpansion::default().upcoming);
        assert!(src_view.navigable_source_range(false).is_empty());
        assert_eq!(src_view.navigable_source_range(true), 3..5);
        assert!(src_view.played_slots().is_empty());
        for ix in 0..5 {
            let expected_title = format!("Episode {}", ix + 1);
            let row = src_view.source_row(ix).expect("source row in range");
            assert_eq!(row.title, expected_title);
            assert_eq!(src_view.source_title_at(ix), Some(expected_title.as_str()));
        }
        assert!(src_view.source_row(5).is_none());

        // Collapsed Upcoming: NowPlaying(2) + Queue(1+3) + Upcoming header only(1) = 7.
        assert_eq!(src_view.virtual_row_count(true, collapsed), 7);
        assert_eq!(
            src_view.virtual_row_at(6, true, collapsed),
            Some(PlaylistVirtualRow::Section(PlaylistSection::Upcoming, 2))
        );
        assert_eq!(src_view.virtual_row_at(7, true, collapsed), None);
        assert_eq!(src_view.flat_row_index_for_source(4, true, collapsed), None);

        // Only the two slots after the anchor are queued for continuation.
        assert_eq!(src_view.virtual_row_count(true, expanded_upcoming), 9);
        assert_eq!(
            src_view.virtual_row_at(0, true, expanded_upcoming),
            Some(PlaylistVirtualRow::Section(PlaylistSection::NowPlaying, 0))
        );
        assert_eq!(
            src_view.virtual_row_at(1, true, expanded_upcoming),
            Some(PlaylistVirtualRow::NowPlaying)
        );
        assert_eq!(src_view.flat_row_index_for_queue(1, true), Some(4));
        assert_eq!(
            src_view.virtual_row_at(4, true, expanded_upcoming),
            Some(PlaylistVirtualRow::Queue { queue_index: 1 })
        );
        for ix in 0..3 {
            assert_eq!(
                src_view.flat_row_index_for_source(ix, true, expanded_upcoming),
                None
            );
        }
        for ix in 3..5 {
            let flat = src_view
                .flat_row_index_for_source(ix, true, expanded_upcoming)
                .unwrap();
            assert_eq!(flat, 7 + ix - 3);
            assert_eq!(
                src_view.virtual_row_at(flat, true, expanded_upcoming),
                Some(PlaylistVirtualRow::Source { source_index: ix })
            );
        }
        assert_eq!(src_view.virtual_row_count(true, all_expanded), 9);
        for stale in [5, usize::MAX] {
            assert_eq!(
                src_view.flat_row_index_for_source(stale, true, all_expanded),
                None
            );
            assert_eq!(src_view.flat_row_index_for_queue(stale, true), None);
        }
        assert_eq!(
            src_view.virtual_row_at(usize::MAX, true, all_expanded),
            None
        );
        let key = src_view.source_row(2).unwrap().key;
        assert!(src_view.matches_row(&key));
        for stale in [
            PlaylistRowKey {
                occurrence: 1,
                ..key.clone()
            },
            PlaylistRowKey {
                uri: uris[1].clone(),
                ..key
            },
        ] {
            assert!(!src_view.matches_row(&stale));
            assert!(src_view.source_target(&stale).is_none());
        }

        // Playing the final episode uris[4] (anchor = 4) leaves no continuation.
        let last_view = PlaylistView::new(&catalog, &plugins, Some(&uris[4]));
        assert_eq!(last_view.anchor(), Some(4));
        assert!(!last_view.has_upcoming());
        assert_eq!(last_view.virtual_row_count(true, expanded_upcoming), 6);

        // 2. Number grid (> 30 numbered episodes): verify segment labels, 6-col chunks & scroll lookup.
        let grid_entries: Vec<Entry> = (1..=35)
            .map(|n| video(dir.join(format!("g{n:02}.mp4")), format!("第{n}集")))
            .collect();
        let grid_cur = MediaUri::Local(dir.join("g32.mp4"));
        catalog.clear_queue();
        catalog.set_local_directory(
            LocalDirectory {
                folder: Some(dir.clone()),
                entries: grid_entries,
                subfolders: Vec::new(),
            },
            &plugins,
            Some(&grid_cur),
            grid_cur.as_local_path(),
        );
        let grid_view = PlaylistView::new(&catalog, &plugins, Some(&grid_cur));
        assert!(grid_view.number_grid());
        assert_eq!(
            grid_view.virtual_row_count(true, PlaylistExpansion::default()),
            2
        );
        // Collapsed number grid hides all grid cells behind the Upcoming header.
        assert_eq!(grid_view.virtual_row_count(false, collapsed), 1);
        assert_eq!(
            grid_view.virtual_row_at(0, false, collapsed),
            Some(PlaylistVirtualRow::Section(PlaylistSection::Upcoming, 35))
        );
        assert_eq!(
            grid_view.flat_row_index_for_source(31, false, collapsed),
            None
        );
        // Only the playing segment contributes virtual rows.
        assert_eq!(grid_view.virtual_row_count(false, expanded_upcoming), 2);
        assert_eq!(
            grid_view.virtual_row_at(0, false, expanded_upcoming),
            Some(PlaylistVirtualRow::GridLabel { from: 31, to: 35 })
        );
        assert_eq!(
            grid_view.virtual_row_at(1, false, expanded_upcoming),
            Some(PlaylistVirtualRow::Grid { start: 30, end: 35 })
        );
        assert_eq!(
            grid_view.flat_row_index_for_source(31, false, expanded_upcoming),
            Some(1)
        );
        assert_eq!(
            grid_view.flat_row_index_for_source(0, false, expanded_upcoming),
            None
        );
        assert_eq!(grid_view.virtual_row_at(2, false, expanded_upcoming), None);

        let mut other = PlaylistView::new(&catalog, &plugins, Some(&grid_cur));
        assert!(std::ptr::eq(grid_view.grid.unwrap(), other.grid.unwrap()));
        other.show_episode_slot(0);
        assert_ne!(grid_view.visible, other.visible);

        let old_key = grid_view.source_row(34).unwrap().key;
        assert!(grid_view.source_target(&old_key).is_some());
        // A rename can disqualify the same URI sequence from the grid.
        let mut renamed = catalog.local_dir().clone();
        renamed.entries.last_mut().unwrap().name = "第35集 特别篇".into();
        catalog.set_local_directory(renamed, &plugins, Some(&grid_cur), grid_cur.as_local_path());
        let updated = PlaylistView::new(&catalog, &plugins, Some(&grid_cur));
        assert!(!updated.number_grid());
        assert!(updated.source_target(&old_key).is_none());
        assert_eq!(updated.source_title_at(34), Some("第35集 特别篇"));
    }

    #[test]
    fn interrupted_source_anchor_never_impersonates_a_playing_queue_item() {
        for grid in [false, true] {
            let (dir, data) = playlist_directory("sidebar-cut-in");
            let entries: Vec<_> = (1..=35)
                .map(|n| {
                    let name = if grid {
                        format!("P{n}")
                    } else {
                        format!("Chapter {n} special")
                    };
                    video(dir.0.join(format!("ep-{n:02}.mp4")), name)
                })
                .collect();
            let source = MediaUri::Local(entries[31].path.clone());
            let (mut catalog, plugins, _wake_rx) =
                local_playlist(&data, entries, &source, Store::load_from_dir(&data), true);
            let queued = MediaUri::Local(dir.0.join("first.mp4"));
            let second = MediaUri::Local(dir.0.join("second.mp4"));
            for uri in [&queued, &second] {
                assert!(catalog.push_queue_item(QueueItem::new(uri.clone(), "clip", Kind::Video)));
            }
            let view = PlaylistView::new(&catalog, &plugins, Some(&source));
            assert_eq!(view.number_grid(), grid);
            assert_eq!(view.current_source_index(), Some(31));
            assert!(!view.is_playing_queue_item());
            catalog.begin_queue_cut_in(&plugins, &source);

            let check = |catalog: &CatalogController, expected: Option<usize>| {
                let view = PlaylistView::new(catalog, &plugins, Some(&queued));
                assert!(view.is_playing_queue_item());
                assert_eq!(view.current_queue_index(), expected);
                assert_eq!(view.current_source_index(), None);
                assert_eq!(view.position(), Some((32, 35)));
                assert_eq!(view.episode_segment_index(), grid.then_some(1));
                assert_eq!(
                    view.virtual_row_at(1, true, PlaylistExpansion::default()),
                    Some(
                        expected.map_or(PlaylistVirtualRow::NowPlaying, |queue_index| {
                            PlaylistVirtualRow::Queue { queue_index }
                        })
                    )
                );
            };
            check(&catalog, None);
            catalog.record_media_opened(Some(queued.clone()), false, None);
            check(&catalog, Some(0));
            let removed = catalog.remove_queue_at(0).unwrap();
            check(&catalog, None);
            assert!(catalog.push_queue_item(removed));
            check(&catalog, None);
            catalog.select_playlist_source(source.clone());
            assert_eq!(
                PlaylistView::new(&catalog, &plugins, Some(&source)).current_source_index(),
                Some(31)
            );
        }
    }

    #[test]
    fn playlist_view_caches_10k_episode_grid_and_o1_shuffle_slots() {
        let (temp, data_dir) = playlist_directory("sidebar-10k-grid");
        let dir = &temp.0;
        let total = 10_000usize;
        let entries: Vec<Entry> = (1..=total)
            .map(|n| video(dir.join(format!("ep-{n:05}.mp4")), format!("P{n}")))
            .collect();
        let active_uri = MediaUri::Local(entries[5_432].path.clone());

        let (mut catalog, plugins, _wake_rx) = local_playlist(
            &data_dir,
            entries,
            &active_uri,
            Store::load_from_dir(&data_dir),
            false,
        );
        catalog.record_media_opened(Some(active_uri.clone()), false, Some("P5433"));

        let queue_items: Vec<QueueItem> = (0..1_000)
            .map(|i| {
                QueueItem::new(
                    MediaUri::HttpUrl(format!("https://cdn.example.com/{i}.mp4")),
                    format!("Q{i}"),
                    Kind::Video,
                )
            })
            .collect();
        let _ = catalog.insert_queue_items(queue_items, None, false);
        catalog.set_queue_order(QueueOrder::Shuffle);

        // Prime cached `EpisodeGridLayout` (sequential mode) and inverse shuffle slot tables once,
        // then run 100 simulated render-frame `PlaylistView::with_mode` calls verifying pointer
        // identity & O(1) shuffle slots.
        let first_grid_view =
            PlaylistView::with_mode(&catalog, &plugins, Some(&active_uri), OnEof::Next);
        assert!(first_grid_view.number_grid());
        let first_layout_ptr = first_grid_view.grid.unwrap() as *const _;
        assert_eq!(first_grid_view.episode_row(5_433), Some(5_433..5_439));

        let first_shuffle_view =
            PlaylistView::with_mode(&catalog, &plugins, Some(&active_uri), OnEof::Shuffle);
        let expected_anchor = catalog.play_source_shuffle().order().slot(5_432);
        assert_eq!(first_shuffle_view.anchor(), expected_anchor);

        for slot in [0usize, 17, 511, 999] {
            let q_ix = first_shuffle_view.queue_index(slot).unwrap();
            assert_eq!(first_shuffle_view.queue_slot(q_ix), Some(slot));
        }

        for _ in 0..100 {
            let gv = PlaylistView::with_mode(&catalog, &plugins, Some(&active_uri), OnEof::Next);
            let ptr = gv.grid.unwrap() as *const _;
            assert_eq!(
                ptr, first_layout_ptr,
                "EpisodeGridLayout must be cached without reparsing"
            );
            assert_eq!(gv.episode_row(5_433), Some(5_433..5_439));

            let sv = PlaylistView::with_mode(&catalog, &plugins, Some(&active_uri), OnEof::Shuffle);
            assert_eq!(sv.anchor(), expected_anchor);
        }
    }
}
