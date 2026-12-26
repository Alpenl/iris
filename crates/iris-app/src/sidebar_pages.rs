//! Data rules for the two sidebar pages, 播放列表 (playlist) and 浏览 (browse).
//!
//! The GPUI layer renders these; everything that decides *what* shows lives here so it
//! can be tested without a window.

use std::borrow::Cow;
use std::ops::Range;
use std::sync::Arc;

use iris_api::CommandSpec;
use iris_api::v2::source::PlaylistEntry;
use iris_core::catalog::{CatalogItem, QueueItem};
use iris_core::media_uri::MediaUri;
use iris_core::settings::OnEof;
use iris_core::store::Store;
use iris_plugin_host::PluginStatus;

pub use crate::catalog::default_sidebar_mode;
use crate::catalog::{CatalogController, QueueShuffleIndex};
use crate::plugins::{PluginController, PluginMediaSource};
use crate::state_util::{EpisodeGridLayout, EpisodeGridRow};
pub use crate::state_util::{NUMBER_GRID_COLUMNS, NUMBER_GRID_MIN_ENTRIES, NUMBER_GRID_SEGMENT};

/// Effective watch progress ratio (`0.0..=1.0`) for a playlist item, preferring real `Store`
/// progress records (`watched_ratio`) and falling back to plugin metadata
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

/// Episode number of a sequence-style title: pure digits, 第 N 集 / 第 N 话 / 第 N 話, or PN.
pub fn episode_number(title: &str) -> Option<u32> {
    crate::state_util::episode_number(title)
}

/// What clicking a playlist-page row opens.
#[derive(Clone, Debug, PartialEq)]
pub enum PlaylistTarget {
    /// An entry of the live plugin playlist.
    PluginEntry {
        plugin_id: String,
        entry: PlaylistEntry,
    },
    /// An item of the catalog list `Next` follows.
    Catalog(CatalogItem),
}

/// One row of the source list (接下来 / 已播放 / number grid cell).
#[derive(Clone, Debug, PartialEq)]
pub struct PlaylistRow {
    pub title: String,
    pub target: PlaylistTarget,
    /// Watch progress ratio (`0.0..=1.0`) from `Store` or plugin `SourceEntry::watched_ratio`.
    pub watched_ratio: Option<f32>,
    /// True for a played occurrence or real watch progress.
    pub watched: bool,
}

/// Which collapsible sections on the 播放列表 page are currently expanded.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PlaylistExpansion {
    pub upcoming: bool,
    pub played: bool,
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
    EmptyQueue,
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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
    Catalog(&'a [CatalogItem]),
}

/// Zero-allocation borrowed cursor into a cached [`EpisodeGridLayout`].
struct EpisodeGrid<'a> {
    layout: &'a EpisodeGridLayout,
    visible: Range<usize>,
}

impl<'a> EpisodeGrid<'a> {
    fn from_cached(layout: &'a EpisodeGridLayout, anchor: Option<usize>) -> Self {
        let visible = anchor
            .and_then(|slot| layout.compute_visible_range(slot))
            .unwrap_or_else(|| layout.default_visible());
        Self { layout, visible }
    }

    fn show_slot(&mut self, slot: usize) {
        if let Some(visible) = self.layout.compute_visible_range(slot) {
            self.visible = visible;
        }
    }

    fn row(&self, slot: usize) -> Option<Range<usize>> {
        self.layout.cell_range(slot)
    }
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
    queue_shuffle: Option<Arc<QueueShuffleIndex>>,
    queue_items: &'a [QueueItem],
    current_queue_index: Option<usize>,
    played_queue: &'a [crate::catalog::PlayedQueueItem],
    grid: Option<EpisodeGrid<'a>>,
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
        let queue_items = catalog.queue().items();
        // A removed playing row still occupies a gap in the interrupted queue.
        let playing_queue_item = current.is_some() && catalog.is_queue_active(current);
        let current_queue_index = current
            .filter(|_| playing_queue_item)
            .and_then(|u| catalog.current_queue_index(u));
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
        let source_order = shuffled.then(|| match source {
            PlaylistSourceRef::Plugin { entries, .. } if plan.order().len() == entries.len() => {
                plan.order()
            }
            PlaylistSourceRef::Catalog(items) if plan.order().len() == items.len() => plan.order(),
            _ => &[][..],
        });
        if let Some(order) = source_order {
            anchor = if order.is_empty() {
                None
            } else {
                anchor.and_then(|ix| plan.slot_of(ix))
            };
        }
        let grid = match &source {
            _ if shuffled => None,
            PlaylistSourceRef::Plugin { .. } => plugins
                .playlist_episode_grid()
                .map(|layout| EpisodeGrid::from_cached(layout, anchor)),
            PlaylistSourceRef::Catalog(_) => catalog
                .play_source_episode_grid()
                .map(|layout| EpisodeGrid::from_cached(layout, anchor)),
            PlaylistSourceRef::Empty => None,
        };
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
            queue_shuffle: catalog.queue_shuffle_index(),
            store: catalog.store(),
            plugins,
            source_title,
            action_plugin,
            source,
            anchor,
            queue_items,
            current_queue_index,
            played_queue: catalog.queue_played(),
            grid,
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

    pub fn current_queue_index(&self) -> Option<usize> {
        self.current_queue_index
    }

    pub fn number_grid(&self) -> bool {
        self.grid.is_some()
    }

    pub fn show_episode_slot(&mut self, slot: usize) {
        if let Some(grid) = &mut self.grid {
            grid.show_slot(slot);
        }
    }

    /// First source occurrence and inclusive episode range for each non-empty segment.
    pub fn episode_segments(&self) -> impl Iterator<Item = (usize, usize, usize)> + '_ {
        self.grid
            .iter()
            .flat_map(|grid| grid.layout.rows.windows(2))
            .filter_map(|pair| match pair {
                [
                    EpisodeGridRow::Label { from, to },
                    EpisodeGridRow::Cells { start, .. },
                ] => Some((*start, *from, *to)),
                _ => None,
            })
    }

    /// Cells in the same displayed row as this source occurrence, excluding labels.
    pub fn episode_row(&self, source_index: usize) -> Option<Range<usize>> {
        self.grid.as_ref()?.row(source_index)
    }

    pub fn source_len(&self) -> usize {
        match self.source {
            PlaylistSourceRef::Empty => 0,
            PlaylistSourceRef::Plugin { entries, .. } => entries.len(),
            PlaylistSourceRef::Catalog(items) => items.len(),
        }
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

    /// Whether the auto-continue source section has any rows to disclose.
    ///
    /// Multi-item sources remain visible in full (`0..visible_source_len()`, including when
    /// playing the final item); a 1-item source is disclosed only when idle so a standalone
    /// single file does not duplicate `Now Playing`.
    pub fn has_upcoming(&self) -> bool {
        if self.number_grid() {
            self.source_len() > 0
        } else {
            let len = self.visible_source_len();
            len > 1 || (len == 1 && self.anchor.is_none())
        }
    }

    /// Default disclosure state for the auto-continue source section: collapsed by default
    /// for regular local folders so the manual playlist stays unambiguous, and expanded
    /// automatically for multi-item plugin playlists and multi-episode number grids when
    /// the manual queue is empty.
    pub fn default_upcoming_expanded(&self) -> bool {
        let auto_expand_source = self.number_grid()
            || matches!(
                self.source,
                PlaylistSourceRef::Plugin { entries, .. } if entries.len() > 1
            );
        auto_expand_source && self.queue_is_empty()
    }

    /// Source index span navigable via keyboard (`0..visible_source_len()` when expanded),
    /// empty whenever the auto-continue source section is collapsed or absent.
    pub fn navigable_source_range(&self, upcoming_expanded: bool) -> Range<usize> {
        if !upcoming_expanded || !self.has_upcoming() {
            return 0..0;
        }
        if self.number_grid() {
            0..self.source_len()
        } else {
            0..self.visible_source_len()
        }
    }

    pub fn queue_len(&self) -> usize {
        self.queue_items.len()
    }

    pub fn queue_is_empty(&self) -> bool {
        self.queue_items.is_empty()
    }

    pub fn queue_item_by_index(&self, index: usize) -> Option<&'a QueueItem> {
        self.queue_items.get(index)
    }

    pub fn first_queue_index(&self) -> Option<usize> {
        self.queue_index(0)
    }

    pub fn last_queue_index(&self) -> Option<usize> {
        self.queue_index(self.queue_len().checked_sub(1)?)
    }

    pub fn queue_index(&self, slot: usize) -> Option<usize> {
        match &self.queue_shuffle {
            Some(shuf) => shuf.order().get(slot).copied(),
            None => (slot < self.queue_len()).then_some(slot),
        }
    }

    pub fn queue_key_at_slot(&self, slot: usize) -> Option<PlaylistRowKey> {
        self.row_key(PlaylistVirtualRow::Queue {
            queue_index: self.queue_index(slot)?,
        })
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
        match &self.queue_shuffle {
            Some(shuf) => shuf.slot_of(index),
            None => (index < self.queue_len()).then_some(index),
        }
    }

    fn occurrence_at(&self, index: usize) -> Option<usize> {
        match self.source_order {
            Some(order) => order.get(index).copied(),
            None => (index < self.source_len()).then_some(index),
        }
    }

    pub fn row_key(&self, row: PlaylistVirtualRow) -> Option<PlaylistRowKey> {
        let (uri, occurrence) = match row {
            PlaylistVirtualRow::Queue { queue_index } => (
                self.queue_item_by_index(queue_index)?.uri.clone(),
                queue_index,
            ),
            PlaylistVirtualRow::PlayedQueue { played_index } => (
                self.played_queue_item(played_index)?.uri.clone(),
                played_index,
            ),
            PlaylistVirtualRow::Source { source_index } => {
                let ix = self.occurrence_at(source_index)?;
                let uri = match self.source {
                    PlaylistSourceRef::Empty => return None,
                    PlaylistSourceRef::Catalog(items) => items.get(ix)?.uri.clone(),
                    PlaylistSourceRef::Plugin { plugin_id, entries } => {
                        let entry = entries.get(ix)?;
                        MediaUri::Plugin {
                            plugin_id: plugin_id.to_owned(),
                            source_id: entry.source_id.clone(),
                            entry_id: entry.entry_id.clone(),
                        }
                    }
                };
                (uri, ix)
            }
            _ => return None,
        };
        Some(PlaylistRowKey {
            uri,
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
        key.revision == self.revision && self.row_key(key.row).as_ref() == Some(key)
    }

    pub fn played_queue_item(&self, played_index: usize) -> Option<&'a QueueItem> {
        Some(&self.played_queue.get(played_index)?.item)
    }

    /// O(1) zero-allocation title lookup for source row `index`.
    pub fn source_title_at(&self, index: usize) -> Option<&'a str> {
        let index = self.occurrence_at(index)?;
        match self.source {
            PlaylistSourceRef::Empty => None,
            PlaylistSourceRef::Plugin { entries, .. } => {
                entries.get(index).map(|e| e.title.as_str())
            }
            PlaylistSourceRef::Catalog(items) => items.get(index).map(|it| it.name.as_str()),
        }
    }

    /// O(1) lazy materialization of one visible source row, computing `effective_watched_ratio`
    /// and `is_row_watched` only for `index`.
    pub fn source_row(&self, index: usize) -> Option<PlaylistRow> {
        let occurrence = self.occurrence_at(index)?;
        match self.source {
            PlaylistSourceRef::Empty => None,
            PlaylistSourceRef::Plugin { plugin_id, entries } => {
                let e = entries.get(occurrence)?;
                let uri = MediaUri::Plugin {
                    plugin_id: plugin_id.to_owned(),
                    source_id: e.source_id.clone(),
                    entry_id: e.entry_id.clone(),
                };
                let entry_watched = self
                    .plugins
                    .source_entry_for_plugin(plugin_id, &e.source_id, &e.entry_id)
                    .and_then(|se| se.watched_ratio);
                let raw_ratio = effective_watched_ratio(self.store, &uri, entry_watched);
                let watched =
                    is_row_watched(index, self.anchor, self.played_slots.clone(), raw_ratio);
                let watched_ratio = if watched {
                    Some(raw_ratio.unwrap_or(1.0))
                } else {
                    raw_ratio
                };
                Some(PlaylistRow {
                    title: e.title.clone(),
                    target: PlaylistTarget::PluginEntry {
                        plugin_id: plugin_id.to_owned(),
                        entry: e.clone(),
                    },
                    watched_ratio,
                    watched,
                })
            }
            PlaylistSourceRef::Catalog(items) => {
                let it = items.get(occurrence)?;
                let entry_watched = match it.row_uri() {
                    MediaUri::Plugin {
                        plugin_id,
                        source_id,
                        entry_id,
                    } => self
                        .plugins
                        .source_entry_for_plugin(plugin_id, source_id, entry_id)
                        .and_then(|se| se.watched_ratio),
                    _ => None,
                };
                let raw_ratio = effective_watched_ratio(self.store, &it.uri, entry_watched);
                let watched =
                    is_row_watched(index, self.anchor, self.played_slots.clone(), raw_ratio);
                let watched_ratio = if watched {
                    Some(raw_ratio.unwrap_or(1.0))
                } else {
                    raw_ratio
                };
                Some(PlaylistRow {
                    title: it.name.clone(),
                    target: PlaylistTarget::Catalog(it.clone()),
                    watched_ratio,
                    watched,
                })
            }
        }
    }

    fn section_offsets(
        &self,
        has_now_playing: bool,
        upcoming_expanded: bool,
    ) -> (usize, usize, usize, usize) {
        let queue_section_start = if has_now_playing && self.current_queue_index.is_none() {
            2
        } else {
            0
        };
        let queue_body_len = self.queue_len().max(1);
        let upcoming_section_start = queue_section_start + 1 + queue_body_len;
        let upcoming_total = if !self.has_upcoming() {
            0
        } else if !upcoming_expanded {
            1
        } else if let Some(grid) = &self.grid {
            1 + grid.visible.len()
        } else {
            1 + self.visible_source_len()
        };
        let played_section_start = upcoming_section_start + upcoming_total;
        (
            queue_section_start,
            upcoming_section_start,
            played_section_start,
            upcoming_total,
        )
    }

    /// O(1) total virtual row count for `uniform_list`.
    pub fn virtual_row_count(&self, has_now_playing: bool, expansion: PlaylistExpansion) -> usize {
        let (_, _, played_start, _) = self.section_offsets(has_now_playing, expansion.upcoming);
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
        let (queue_start, upcoming_start, played_start, upcoming_total) =
            self.section_offsets(has_now_playing, expansion.upcoming);
        if flat_index < queue_start {
            if flat_index == 0 {
                return Some(PlaylistVirtualRow::Section(PlaylistSection::NowPlaying, 0));
            }
            if flat_index == 1 {
                return Some(PlaylistVirtualRow::NowPlaying);
            }
        }
        if flat_index == queue_start {
            return Some(PlaylistVirtualRow::Section(
                PlaylistSection::Queue,
                self.queue_len(),
            ));
        }
        if flat_index < upcoming_start {
            if self.queue_is_empty() {
                return Some(PlaylistVirtualRow::EmptyQueue);
            }
            let queue_index = self.queue_index(flat_index - queue_start - 1)?;
            return Some(PlaylistVirtualRow::Queue { queue_index });
        }
        if upcoming_total > 0 && flat_index < played_start {
            let rel = flat_index - upcoming_start;
            if rel == 0 {
                return Some(PlaylistVirtualRow::Section(
                    PlaylistSection::Upcoming,
                    self.visible_source_len(),
                ));
            }
            if !expansion.upcoming {
                return None;
            }
            if let Some(grid) = &self.grid {
                return grid.layout.rows[grid.visible.clone()]
                    .get(rel - 1)
                    .map(|&row| match row {
                        EpisodeGridRow::Label { from, to } => {
                            PlaylistVirtualRow::GridLabel { from, to }
                        }
                        EpisodeGridRow::Cells { start, end } => {
                            PlaylistVirtualRow::Grid { start, end }
                        }
                    });
            }
            return Some(PlaylistVirtualRow::Source {
                source_index: rel - 1,
            });
        }
        let played_count = self.played_queue.len();
        if played_count == 0 {
            return None;
        }
        let rel = flat_index.checked_sub(played_start)?;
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
        self.queue_item_by_index(queue_index)?;
        let (queue_start, _, _, _) = self.section_offsets(has_now_playing, false);
        Some(queue_start + 1 + self.queue_slot(queue_index)?)
    }

    /// O(1) flat row index for scrolling to a source item or number-grid cell.
    pub fn flat_row_index_for_source(
        &self,
        source_index: usize,
        has_now_playing: bool,
        expansion: PlaylistExpansion,
    ) -> Option<usize> {
        if !expansion.upcoming || !self.has_upcoming() {
            return None;
        }
        let (_, upcoming_start, _, _) = self.section_offsets(has_now_playing, expansion.upcoming);
        if let Some(grid) = &self.grid {
            let row = *grid.layout.row_for_slot.get(source_index)?;
            return grid
                .visible
                .contains(&row)
                .then(|| upcoming_start + 1 + row - grid.visible.start);
        }
        (source_index < self.visible_source_len()).then_some(upcoming_start + 1 + source_index)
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
    use iris_core::catalog::SidebarMode;

    use super::*;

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
    fn sparse_grid_keeps_provider_order_and_skips_empty_number_ranges() {
        for last in [31, 100, 101, 398, 1000] {
            let mut episodes: Vec<_> = (1..=last)
                .filter(|n| last == 31 || !(31..=60).contains(n))
                .map(|n| format!("P{n}"))
                .collect();
            for _ in 0..2 {
                let grid = EpisodeGridLayout::new(episodes.iter().map(String::as_str)).unwrap();
                for (i, title) in episodes.iter().enumerate() {
                    let row = grid.cell_range(i).unwrap();
                    assert!(row.contains(&i) && row.len() <= NUMBER_GRID_COLUMNS);
                    let group = (episode_number(title).unwrap() - 1) / NUMBER_GRID_SEGMENT as u32;
                    assert!(
                        row.into_iter()
                            .all(|ix| (episode_number(&episodes[ix]).unwrap() - 1)
                                / NUMBER_GRID_SEGMENT as u32
                                == group)
                    );
                }
                assert_eq!(grid.cell_range(episodes.len()), None);
                episodes.reverse();
            }
        }
    }

    #[test]
    fn view_splits_source_rows_around_the_anchor() {
        use std::time::Instant;

        use iris_core::bookmarks::LocationStore;
        use iris_core::catalog::LocalDirectory;
        use iris_core::library::{Entry, Kind, SortBy, SortOrder};
        use iris_core::store::Store;
        use iris_core::vault::CredentialVault;
        use iris_plugin_host::PluginHost;

        let dir =
            std::env::temp_dir().join(format!("iris-sidebar-pages-split-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let data_dir = dir.join("app-data");
        std::fs::create_dir_all(&data_dir).unwrap();
        let now = Instant::now();
        let host = PluginHost::open_in(&data_dir, CredentialVault::in_memory(), &[], true)
            .expect("open test PluginHost");
        let (plugins, _wake_rx) = PluginController::open_window(host, &[], "graphite", now);
        let mut catalog = CatalogController::with_stores(
            LocationStore::load_from(&data_dir.join("locations.json")),
            Store::load_from_dir(&data_dir),
            SidebarMode::Playlist,
            SortBy::Name,
            SortOrder::Asc,
        );
        let entries: Vec<Entry> = ["a", "b", "c", "d"]
            .into_iter()
            .map(|name| Entry {
                path: dir.join(format!("{name}.mp4")),
                name: name.into(),
                kind: Kind::Video,
                size: 0,
                modified_secs: 0,
            })
            .collect();
        let uri_b = MediaUri::Local(dir.join("b.mp4"));
        catalog.set_local_directory(
            LocalDirectory {
                folder: Some(dir.clone()),
                entries,
                subfolders: Vec::new(),
            },
            &plugins,
            Some(&uri_b),
            uri_b.as_local_path(),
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

        let idle = PlaylistView::new(&catalog, &plugins, None);
        assert_eq!(idle.position(), None);
        assert_eq!(idle.visible_source_len(), 4);
        assert!(idle.played_slots().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn browse_home_recent_items_hides_history_when_privacy_mode_is_enabled() {
        let dir =
            std::env::temp_dir().join(format!("iris-sidebar-pages-privacy-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let clip = dir.join("episode.mkv");
        std::fs::write(&clip, b"data").unwrap();
        let data_dir = dir.join("data");
        let loc_file = data_dir.join("locations.json");
        let mut catalog = CatalogController::with_stores(
            iris_core::bookmarks::LocationStore::load_from(&loc_file),
            iris_core::store::Store::load_from_dir(&data_dir),
            iris_core::catalog::SidebarMode::Browse,
            iris_core::library::SortBy::Name,
            iris_core::library::SortOrder::Asc,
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
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn default_sidebar_mode_uses_playlist_when_media_active_and_browse_when_idle() {
        assert_eq!(default_sidebar_mode(true), SidebarMode::Playlist);
        assert_eq!(default_sidebar_mode(false), SidebarMode::Browse);
    }

    #[test]
    fn episode_watched_dimming_uses_store_progress_plugin_ratio_and_anchor() {
        use std::time::Instant;

        use iris_core::bookmarks::LocationStore;
        use iris_core::catalog::LocalDirectory;
        use iris_core::library::{Entry, Kind, SortBy, SortOrder};
        use iris_core::store::Store;
        use iris_core::vault::CredentialVault;
        use iris_plugin_host::PluginHost;

        let dir =
            std::env::temp_dir().join(format!("iris-sidebar-pages-watched-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let data_dir = dir.join("app-data");
        std::fs::create_dir_all(&data_dir).unwrap();

        let uris: Vec<MediaUri> = (1..=4)
            .map(|n| MediaUri::Local(dir.join(format!("ep{n}.mp4"))))
            .collect();
        let entries: Vec<Entry> = (1..=4)
            .map(|n| Entry {
                path: dir.join(format!("ep{n}.mp4")),
                name: format!("第{n}集"),
                kind: Kind::Video,
                size: 0,
                modified_secs: 0,
            })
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
        let now = Instant::now();
        let host = PluginHost::open_in(&data_dir, CredentialVault::in_memory(), &[], false)
            .expect("open test PluginHost");
        let (plugins, _wake_rx) = PluginController::open_window(host, &[], "graphite", now);
        let mut catalog = CatalogController::with_stores(
            LocationStore::load_from(&data_dir.join("locations.json")),
            store,
            SidebarMode::Playlist,
            SortBy::Name,
            SortOrder::Asc,
        );
        catalog.set_local_directory(
            LocalDirectory {
                folder: Some(dir.clone()),
                entries,
                subfolders: Vec::new(),
            },
            &plugins,
            Some(&uris[1]),
            uris[1].as_local_path(),
        );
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

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn playlist_view_zero_clone_indexing_and_virtual_rows() {
        use std::time::Instant;

        use iris_core::bookmarks::LocationStore;
        use iris_core::catalog::LocalDirectory;
        use iris_core::library::{Entry, Kind, SortBy, SortOrder};
        use iris_core::store::Store;
        use iris_core::vault::CredentialVault;
        use iris_plugin_host::PluginHost;

        let dir =
            std::env::temp_dir().join(format!("iris-sidebar-pages-view-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let data_dir = dir.join("app-data");
        std::fs::create_dir_all(&data_dir).unwrap();
        let now = Instant::now();
        let host = PluginHost::open_in(&data_dir, CredentialVault::in_memory(), &[], false)
            .expect("open test PluginHost");
        let (plugins, _wake_rx) = PluginController::open_window(host, &[], "graphite", now);

        // 1. Regular list with anchor + skipped playing queue item + played queue items.
        let mut store = Store::load_from_dir(&data_dir);
        let uris: Vec<MediaUri> = (1..=5)
            .map(|n| MediaUri::Local(dir.join(format!("ep{n}.mp4"))))
            .collect();
        let entries: Vec<Entry> = (1..=5)
            .map(|n| Entry {
                path: dir.join(format!("ep{n}.mp4")),
                name: format!("Episode {n}"),
                kind: Kind::Video,
                size: 0,
                modified_secs: 0,
            })
            .collect();
        store.remember(&uris[3], 120.0, 600.0, false);

        let mut catalog = CatalogController::with_stores(
            LocationStore::load_from(&data_dir.join("locations.json")),
            store,
            SidebarMode::Playlist,
            SortBy::Name,
            SortOrder::Asc,
        );
        catalog.set_local_directory(
            LocalDirectory {
                folder: Some(dir.clone()),
                entries,
                subfolders: Vec::new(),
            },
            &plugins,
            Some(&uris[1]),
            uris[1].as_local_path(),
        );
        let q0 = MediaUri::HttpUrl("https://cdn.example.com/q0.mp4".into());
        let q1 = MediaUri::HttpUrl("https://cdn.example.com/q1.mp4".into());
        let q2 = MediaUri::HttpUrl("https://cdn.example.com/q2.mp4".into());
        assert!(catalog.push_queue_item(QueueItem::new(q0.clone(), "Q0", Kind::Video)));
        assert!(catalog.push_queue_item(QueueItem::new(q1.clone(), "Q1", Kind::Video)));
        assert!(catalog.push_queue_item(QueueItem::new(q2.clone(), "Q2", Kind::Video)));

        let collapsed = PlaylistExpansion::default();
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
        assert!(!src_view.default_upcoming_expanded());
        assert!(src_view.navigable_source_range(false).is_empty());
        assert_eq!(src_view.navigable_source_range(true), 0..5);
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
            Some(PlaylistVirtualRow::Section(PlaylistSection::Upcoming, 5))
        );
        assert_eq!(src_view.virtual_row_at(7, true, collapsed), None);
        assert_eq!(src_view.flat_row_index_for_source(4, true, collapsed), None);

        // Expanded Upcoming: NowPlaying(2) + Queue(1+3) + Upcoming(1+5 = 6) = 12 (all 0..5 stay in-place).
        assert_eq!(src_view.virtual_row_count(true, expanded_upcoming), 12);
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
        for ix in 0..5 {
            assert_eq!(
                src_view.flat_row_index_for_source(ix, true, expanded_upcoming),
                Some(7 + ix)
            );
            assert_eq!(
                src_view.virtual_row_at(7 + ix, true, expanded_upcoming),
                Some(PlaylistVirtualRow::Source { source_index: ix })
            );
        }
        assert_eq!(src_view.virtual_row_count(true, all_expanded), 12);

        // Playing the final episode uris[4] (anchor = 4) still retains all 5 items in Upcoming.
        let last_view = PlaylistView::new(&catalog, &plugins, Some(&uris[4]));
        assert_eq!(last_view.anchor(), Some(4));
        assert!(last_view.has_upcoming());
        assert_eq!(last_view.virtual_row_count(true, expanded_upcoming), 12);

        // 2. Number grid (> 30 numbered episodes): verify segment labels, 6-col chunks & scroll lookup.
        let grid_entries: Vec<Entry> = (1..=35)
            .map(|n| Entry {
                path: dir.join(format!("g{n:02}.mp4")),
                name: format!("第{n}集"),
                kind: Kind::Video,
                size: 0,
                modified_secs: 0,
            })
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
        assert!(grid_view.default_upcoming_expanded());
        // Collapsed number grid hides all grid cells behind the Upcoming header (Queue 2 + header 1 = 3).
        assert_eq!(grid_view.virtual_row_count(false, collapsed), 3);
        assert_eq!(
            grid_view.virtual_row_at(2, false, collapsed),
            Some(PlaylistVirtualRow::Section(PlaylistSection::Upcoming, 35))
        );
        assert_eq!(
            grid_view.flat_row_index_for_source(31, false, collapsed),
            None
        );
        // Only the playing segment contributes virtual rows.
        assert_eq!(grid_view.virtual_row_count(false, expanded_upcoming), 5);
        assert_eq!(
            grid_view.virtual_row_at(3, false, expanded_upcoming),
            Some(PlaylistVirtualRow::GridLabel { from: 31, to: 35 })
        );
        assert_eq!(
            grid_view.virtual_row_at(4, false, expanded_upcoming),
            Some(PlaylistVirtualRow::Grid { start: 30, end: 35 })
        );
        assert_eq!(
            grid_view.flat_row_index_for_source(31, false, expanded_upcoming),
            Some(4)
        );
        assert_eq!(
            grid_view.flat_row_index_for_source(0, false, expanded_upcoming),
            None
        );
        assert_eq!(grid_view.virtual_row_at(5, false, expanded_upcoming), None);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn playlist_view_caches_10k_episode_grid_and_o1_shuffle_slots() {
        use std::time::Instant;

        use iris_core::bookmarks::LocationStore;
        use iris_core::catalog::{LocalDirectory, QueueOrder};
        use iris_core::library::{Entry, Kind, SortBy, SortOrder};
        use iris_core::store::Store;
        use iris_core::vault::CredentialVault;
        use iris_plugin_host::PluginHost;

        let dir = std::env::temp_dir().join(format!(
            "iris-sidebar-pages-10k-grid-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let data_dir = dir.join("app-data");
        std::fs::create_dir_all(&data_dir).unwrap();
        let now = Instant::now();
        let host = PluginHost::open_in(&data_dir, CredentialVault::in_memory(), &[], false)
            .expect("open test PluginHost");
        let (plugins, _wake_rx) = PluginController::open_window(host, &[], "graphite", now);

        let total = 10_000usize;
        let entries: Vec<Entry> = (1..=total)
            .map(|n| Entry {
                path: dir.join(format!("ep-{n:05}.mp4")),
                name: format!("P{n}"),
                kind: Kind::Video,
                size: 0,
                modified_secs: 0,
            })
            .collect();
        let active_uri = MediaUri::Local(entries[5_432].path.clone());

        let mut catalog = CatalogController::with_stores(
            LocationStore::load_from(&data_dir.join("locations.json")),
            Store::load_from_dir(&data_dir),
            SidebarMode::Playlist,
            SortBy::Name,
            SortOrder::Asc,
        );
        catalog.set_local_directory(
            LocalDirectory {
                folder: Some(dir.clone()),
                entries,
                subfolders: Vec::new(),
            },
            &plugins,
            Some(&active_uri),
            active_uri.as_local_path(),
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
        let first_layout_ptr = first_grid_view.grid.as_ref().unwrap().layout as *const _;
        assert_eq!(first_grid_view.episode_row(5_432), Some(5_430..5_436));

        let first_shuffle_view =
            PlaylistView::with_mode(&catalog, &plugins, Some(&active_uri), OnEof::Shuffle);
        let expected_anchor = catalog.play_source_shuffle().slot_of(5_432);
        assert_eq!(first_shuffle_view.anchor(), expected_anchor);

        for slot in [0usize, 17, 511, 999] {
            let q_ix = first_shuffle_view.queue_index(slot).unwrap();
            assert_eq!(first_shuffle_view.queue_slot(q_ix), Some(slot));
        }

        for _ in 0..100 {
            let gv = PlaylistView::with_mode(&catalog, &plugins, Some(&active_uri), OnEof::Next);
            let ptr = gv.grid.as_ref().unwrap().layout as *const _;
            assert_eq!(
                ptr, first_layout_ptr,
                "EpisodeGridLayout must be cached without reparsing"
            );
            assert_eq!(gv.episode_row(5_432), Some(5_430..5_436));

            let sv = PlaylistView::with_mode(&catalog, &plugins, Some(&active_uri), OnEof::Shuffle);
            assert_eq!(sv.anchor(), expected_anchor);
        }

        let _ = std::fs::remove_dir_all(&dir);
    }
}
