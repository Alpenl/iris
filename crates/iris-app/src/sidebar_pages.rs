//! Data rules for the two sidebar pages, 播放列表 (playlist) and 浏览 (browse).
//!
//! The GPUI layer renders these; everything that decides *what* shows lives here so it
//! can be tested without a window.

use std::ops::Range;

use iris_api::CommandSpec;
use iris_api::v2::source::{PlaylistEntry, SourceDescriptor};
use iris_core::catalog::{CatalogItem, QueueItem};
use iris_core::media_uri::MediaUri;
use iris_core::store::Store;
use iris_plugin_host::PluginStatus;

use crate::catalog::CatalogController;
pub use crate::catalog::default_sidebar_mode;
use crate::plugins::PluginController;

/// Effective watch progress ratio (`0.0..=1.0`) for a playlist item, preferring real `Store`
/// progress records (`watched_ratio` / `progress_ratio`) and falling back to plugin metadata
/// (`SourceEntry::watched_ratio`).
pub fn effective_watched_ratio(
    store: &Store,
    uri: &MediaUri,
    entry_watched_ratio: Option<f32>,
) -> Option<f32> {
    store
        .watched_ratio(uri)
        .or_else(|| store.progress_ratio(uri))
        .or(entry_watched_ratio)
        .filter(|r| r.is_finite() && *r > 0.0)
        .map(|r| r.clamp(0.0, 1.0))
}

/// Returns whether a playlist row / episode number grid cell should render as watched:
/// `true` when it precedes `anchor` OR has real watch progress (`watched_ratio > 0.0`),
/// while never dimming the currently active `anchor` cell.
pub fn is_row_watched(row_index: usize, anchor: Option<usize>, watched_ratio: Option<f32>) -> bool {
    if anchor == Some(row_index) {
        return false;
    }
    anchor.is_some_and(|a| row_index < a) || watched_ratio.is_some_and(|r| r.is_finite() && r > 0.0)
}

/// Above this many entries a sequence-style playlist renders as a number grid.
pub const NUMBER_GRID_MIN_ENTRIES: usize = 30;
/// Number grid columns.
pub const NUMBER_GRID_COLUMNS: usize = 6;
/// Number grid segment size (one titled block per 30 entries).
pub const NUMBER_GRID_SEGMENT: usize = 30;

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

/// Whether a media source represents an independent user-managed location
/// (e.g. a WebDAV server) promoted directly into Browse Home 「位置」 rather
/// than folded under its plugin's group.
pub fn is_standalone_location_source(desc: &SourceDescriptor) -> bool {
    desc.configurable || desc.removable
}

/// An entry in Browse Home 「位置」 contributed by media-source plugins:
/// either an independent user-managed location (e.g. a WebDAV server) or
/// a plugin whose non-configurable sources fold into one location with tabs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BrowseLocation<'a> {
    /// One standalone server/location promoted directly into 「位置」.
    Standalone {
        plugin_id: &'a str,
        plugin_name: &'a str,
        source: &'a SourceDescriptor,
    },
    /// One plugin's sources folded into a single 「位置」 entry.
    PluginGroup(PluginLocation<'a>),
}

impl<'a> BrowseLocation<'a> {
    pub fn plugin_id(&self) -> &'a str {
        match self {
            Self::Standalone { plugin_id, .. } => plugin_id,
            Self::PluginGroup(group) => group.plugin_id,
        }
    }
}

/// Organizes `(plugin_id, plugin_name, source)` triples into Browse Home 「位置」
/// entries, promoting configurable/removable sources (such as WebDAV servers) to
/// top-level entries while folding multi-tab plugin sources by `plugin_id`.
pub fn browse_locations<'a>(
    sources: &[(&'a str, &'a str, &'a SourceDescriptor)],
) -> Vec<BrowseLocation<'a>> {
    let mut out: Vec<BrowseLocation<'a>> = Vec::new();
    for &(pid, pname, desc) in sources {
        if is_standalone_location_source(desc) {
            out.push(BrowseLocation::Standalone {
                plugin_id: pid,
                plugin_name: pname,
                source: desc,
            });
        } else if let Some(BrowseLocation::PluginGroup(loc)) = out
            .iter_mut()
            .find(|entry| matches!(entry, BrowseLocation::PluginGroup(g) if g.plugin_id == pid))
        {
            loc.sources.push(desc);
        } else {
            out.push(BrowseLocation::PluginGroup(PluginLocation {
                plugin_id: pid,
                plugin_name: pname,
                icon: desc.icon.as_deref(),
                sources: vec![desc],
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
    /// Sources in manifest order.
    pub sources: Vec<&'a SourceDescriptor>,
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
    let t = title.trim();
    let digits = |s: &str| -> Option<u32> {
        let s = s.trim();
        (!s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
            .then(|| s.parse().ok())
            .flatten()
    };
    if let Some(n) = digits(t) {
        return Some(n);
    }
    if let Some(rest) = t.strip_prefix('P').or_else(|| t.strip_prefix('p')) {
        return digits(rest);
    }
    let rest = t.strip_prefix('第')?;
    let rest = rest
        .strip_suffix('集')
        .or_else(|| rest.strip_suffix('话'))
        .or_else(|| rest.strip_suffix('話'))?;
    digits(rest)
}

/// Whether a list renders as a number grid: more than 30 entries, all sequence-style.
pub fn wants_number_grid<'a>(titles: impl ExactSizeIterator<Item = &'a str>) -> bool {
    titles.len() > NUMBER_GRID_MIN_ENTRIES && {
        let mut titles = titles;
        titles.all(|t| episode_number(t).is_some())
    }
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
    /// True when this item is considered watched (anchor precedes it, or real watch progress).
    pub watched: bool,
}

/// Section header kind in the 播放列表 virtualized list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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
    /// Played queue entry at `played_index` (`0..view.played_queue().len()`).
    PlayedQueue {
        played_index: usize,
    },
}

enum PlaylistSourceRef<'a> {
    Empty,
    Plugin {
        plugin_id: &'a str,
        entries: &'a [PlaylistEntry],
    },
    Catalog(&'a [CatalogItem]),
}

const GRID_ROWS_PER_FULL_SEGMENT: usize = 1 + NUMBER_GRID_SEGMENT.div_ceil(NUMBER_GRID_COLUMNS);

/// Zero-clone, borrowed indexed view over the 播放列表 sidebar page.
///
/// Provides O(1) row counts, O(1) virtual row mapping, and lazy per-index
/// [`Self::source_row`] materialization so `uniform_list` renders large queues
/// and folders without cloning the full list or scanning `Store` on every frame.
pub struct PlaylistView<'a> {
    store: &'a Store,
    plugins: &'a PluginController,
    source_title: Option<&'a str>,
    action_plugin: Option<String>,
    source: PlaylistSourceRef<'a>,
    anchor: Option<usize>,
    playing_queue_item: bool,
    queue_items: &'a [QueueItem],
    skip_queue_ix: Option<usize>,
    played_queue: &'a [QueueItem],
    number_grid: bool,
}

impl<'a> PlaylistView<'a> {
    /// Builds a zero-clone indexed view for `current` (the media now playing or loading).
    pub fn new(
        catalog: &'a CatalogController,
        plugins: &'a PluginController,
        current: Option<&MediaUri>,
    ) -> Self {
        let queue_items = catalog.queue().items();
        let skip_queue_ix = current.and_then(|u| catalog.queue().position_of(u));
        let playing_queue_item = skip_queue_ix.is_some();
        let anchor_uri = if playing_queue_item {
            catalog.queue_return_anchor().or(current)
        } else {
            current
        };
        let action_plugin = match current {
            Some(MediaUri::Plugin { plugin_id, .. }) => Some(plugin_id.clone()),
            _ => plugins
                .active_stream_meta()
                .and_then(|m| m.plugin_id.clone()),
        };

        let mut source_title = None;
        let mut source = PlaylistSourceRef::Empty;
        let mut anchor = None;
        let mut number_grid = false;

        if let Some((pid, ix)) = plugins.playlist_position(anchor_uri) {
            source_title = plugin_playlist_source_title(plugins, pid);
            let entries = plugins.playlist();
            number_grid = wants_number_grid(entries.iter().map(|e| e.title.as_str()));
            source = PlaylistSourceRef::Plugin {
                plugin_id: pid,
                entries,
            };
            anchor = Some(ix);
        } else if let Some((title, items, pos)) = catalog.play_source_view(anchor_uri)
            && (pos.is_some() || anchor_uri.is_none() || playing_queue_item)
        {
            source_title = Some(title);
            number_grid = wants_number_grid(items.iter().map(|it| it.name.as_str()));
            source = PlaylistSourceRef::Catalog(items);
            anchor = pos;
        }

        Self {
            store: catalog.store(),
            plugins,
            source_title,
            action_plugin,
            source,
            anchor,
            playing_queue_item,
            queue_items,
            skip_queue_ix,
            played_queue: catalog.queue_played(),
            number_grid,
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

    pub fn playing_queue_item(&self) -> bool {
        self.playing_queue_item
    }

    pub fn number_grid(&self) -> bool {
        self.number_grid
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

    /// Source index span shown under 接下来 · 来自来源.
    pub fn upcoming_range(&self) -> Range<usize> {
        let len = self.source_len();
        match self.anchor {
            Some(ix) => (ix + 1).min(len)..len,
            None => 0..len,
        }
    }

    /// Source index span before `anchor` (shown under 已播放 when not in number-grid mode).
    pub fn played_source_range(&self) -> Range<usize> {
        let len = self.source_len();
        match self.anchor {
            Some(ix) => 0..ix.min(len),
            None => 0..0,
        }
    }

    /// Source index span navigable via keyboard (`0..len` in number-grid mode, else upcoming).
    pub fn navigable_source_range(&self) -> Range<usize> {
        if self.number_grid {
            0..self.source_len()
        } else {
            self.upcoming_range()
        }
    }

    /// Number of visible rows in 你排的队列 (excluding the currently playing queue item).
    pub fn queue_len(&self) -> usize {
        self.queue_items
            .len()
            .saturating_sub(usize::from(self.skip_queue_ix.is_some()))
    }

    pub fn queue_is_empty(&self) -> bool {
        self.queue_len() == 0
    }

    /// O(1) visible queue item at display offset `display_pos` (`0..self.queue_len()`),
    /// returning `(real_queue_index, &QueueItem)`.
    pub fn queue_entry(&self, display_pos: usize) -> Option<(usize, &'a QueueItem)> {
        if display_pos >= self.queue_len() {
            return None;
        }
        let qix = match self.skip_queue_ix {
            Some(skip) if display_pos >= skip => display_pos + 1,
            _ => display_pos,
        };
        Some((qix, self.queue_items.get(qix)?))
    }

    /// O(1) lookup of a visible queue item by its real `PlayQueue` index.
    pub fn queue_item_by_index(&self, queue_index: usize) -> Option<&'a QueueItem> {
        if self.skip_queue_ix == Some(queue_index) {
            return None;
        }
        self.queue_items.get(queue_index)
    }

    /// O(1) display position (`0..self.queue_len()`) of real `PlayQueue` index `queue_index`.
    pub fn queue_display_pos(&self, queue_index: usize) -> Option<usize> {
        if queue_index >= self.queue_items.len() || self.skip_queue_ix == Some(queue_index) {
            return None;
        }
        Some(match self.skip_queue_ix {
            Some(skip) if queue_index > skip => queue_index - 1,
            _ => queue_index,
        })
    }

    pub fn first_queue_index(&self) -> Option<usize> {
        self.queue_entry(0).map(|(qix, _)| qix)
    }

    pub fn last_queue_index(&self) -> Option<usize> {
        let len = self.queue_len();
        len.checked_sub(1)
            .and_then(|pos| self.queue_entry(pos))
            .map(|(qix, _)| qix)
    }

    /// Returns the first visible `PlayQueue` index `>= min_queue_index`, or `None`.
    pub fn next_queue_index_at_or_after(&self, min_queue_index: usize) -> Option<usize> {
        let len = self.queue_items.len();
        if min_queue_index >= len {
            return None;
        }
        let qix = if self.skip_queue_ix == Some(min_queue_index) {
            min_queue_index + 1
        } else {
            min_queue_index
        };
        (qix < len).then_some(qix)
    }

    pub fn played_queue(&self) -> &'a [QueueItem] {
        self.played_queue
    }

    pub fn played_queue_item(&self, played_index: usize) -> Option<&'a QueueItem> {
        self.played_queue.get(played_index)
    }

    /// O(1) zero-allocation title lookup for source row `index`.
    pub fn source_title_at(&self, index: usize) -> Option<&'a str> {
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
        match self.source {
            PlaylistSourceRef::Empty => None,
            PlaylistSourceRef::Plugin { plugin_id, entries } => {
                let e = entries.get(index)?;
                let uri = MediaUri::Plugin {
                    plugin_id: plugin_id.to_owned(),
                    source_id: e.source_id.clone(),
                    entry_id: e.entry_id.clone(),
                };
                let entry_watched = self
                    .plugins
                    .source_entry_for_plugin(plugin_id, &e.source_id, &e.entry_id)
                    .and_then(|se| se.watched_ratio);
                let watched_ratio = effective_watched_ratio(self.store, &uri, entry_watched);
                let watched = is_row_watched(index, self.anchor, watched_ratio);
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
                let it = items.get(index)?;
                let entry_watched = match &it.uri {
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
                let watched_ratio = effective_watched_ratio(self.store, &it.uri, entry_watched);
                let watched = is_row_watched(index, self.anchor, watched_ratio);
                Some(PlaylistRow {
                    title: it.name.clone(),
                    target: PlaylistTarget::Catalog(it.clone()),
                    watched_ratio,
                    watched,
                })
            }
        }
    }

    fn grid_body_rows(&self) -> usize {
        let total = self.source_len();
        let full_segs = total / NUMBER_GRID_SEGMENT;
        let rem = total % NUMBER_GRID_SEGMENT;
        full_segs * GRID_ROWS_PER_FULL_SEGMENT
            + if rem > 0 {
                1 + rem.div_ceil(NUMBER_GRID_COLUMNS)
            } else {
                0
            }
    }

    fn section_offsets(&self, has_now_playing: bool) -> (usize, usize, usize, usize) {
        let queue_section_start = if has_now_playing { 2 } else { 0 };
        let queue_body_len = self.queue_len().max(1);
        let upcoming_section_start = queue_section_start + 1 + queue_body_len;
        let upcoming_total = if self.number_grid {
            1 + self.grid_body_rows()
        } else {
            let len = self.upcoming_range().len();
            if len > 0 { 1 + len } else { 0 }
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
    pub fn virtual_row_count(&self, has_now_playing: bool, played_expanded: bool) -> usize {
        let (_, _, played_start, _) = self.section_offsets(has_now_playing);
        let played_source_len = if self.number_grid {
            0
        } else {
            self.played_source_range().len()
        };
        let played_count = played_source_len + self.played_queue.len();
        if played_count == 0 {
            played_start
        } else if played_expanded {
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
        played_expanded: bool,
    ) -> Option<PlaylistVirtualRow> {
        let (queue_start, upcoming_start, played_start, upcoming_total) =
            self.section_offsets(has_now_playing);
        if has_now_playing {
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
            let (queue_index, _) = self.queue_entry(flat_index - queue_start - 1)?;
            return Some(PlaylistVirtualRow::Queue { queue_index });
        }
        if upcoming_total > 0 && flat_index < played_start {
            let rel = flat_index - upcoming_start;
            if self.number_grid {
                let total = self.source_len();
                if rel == 0 {
                    return Some(PlaylistVirtualRow::Section(
                        PlaylistSection::Upcoming,
                        total,
                    ));
                }
                let grid_offset = rel - 1;
                let seg_idx = grid_offset / GRID_ROWS_PER_FULL_SEGMENT;
                let within = grid_offset % GRID_ROWS_PER_FULL_SEGMENT;
                let seg_start = seg_idx * NUMBER_GRID_SEGMENT;
                let seg_end = (seg_start + NUMBER_GRID_SEGMENT).min(total);
                if within == 0 {
                    return Some(PlaylistVirtualRow::GridLabel {
                        from: seg_start + 1,
                        to: seg_end,
                    });
                }
                let start = seg_start + (within - 1) * NUMBER_GRID_COLUMNS;
                let end = (start + NUMBER_GRID_COLUMNS).min(seg_end);
                return Some(PlaylistVirtualRow::Grid { start, end });
            } else {
                let upcoming = self.upcoming_range();
                if rel == 0 {
                    return Some(PlaylistVirtualRow::Section(
                        PlaylistSection::Upcoming,
                        upcoming.len(),
                    ));
                }
                let source_index = upcoming.start + (rel - 1);
                return (source_index < upcoming.end)
                    .then_some(PlaylistVirtualRow::Source { source_index });
            }
        }
        let played_source_len = if self.number_grid {
            0
        } else {
            self.played_source_range().len()
        };
        let played_count = played_source_len + self.played_queue.len();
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
        if !played_expanded {
            return None;
        }
        let body_rel = rel - 1;
        if body_rel < self.played_queue.len() {
            return Some(PlaylistVirtualRow::PlayedQueue {
                played_index: self.played_queue.len() - 1 - body_rel,
            });
        }
        let src_rel = body_rel - self.played_queue.len();
        (src_rel < played_source_len).then_some(PlaylistVirtualRow::Source {
            source_index: played_source_len - 1 - src_rel,
        })
    }

    /// O(1) flat row index for scrolling to a visible queue item.
    pub fn flat_row_index_for_queue(
        &self,
        queue_index: usize,
        has_now_playing: bool,
    ) -> Option<usize> {
        let display_pos = self.queue_display_pos(queue_index)?;
        let (queue_start, _, _, _) = self.section_offsets(has_now_playing);
        Some(queue_start + 1 + display_pos)
    }

    /// O(1) flat row index for scrolling to a source item or number-grid cell.
    pub fn flat_row_index_for_source(
        &self,
        source_index: usize,
        has_now_playing: bool,
        played_expanded: bool,
    ) -> Option<usize> {
        if source_index >= self.source_len() {
            return None;
        }
        let (_, upcoming_start, played_start, _) = self.section_offsets(has_now_playing);
        if self.number_grid {
            let seg_idx = source_index / NUMBER_GRID_SEGMENT;
            let in_seg = source_index % NUMBER_GRID_SEGMENT;
            let grid_offset =
                seg_idx * GRID_ROWS_PER_FULL_SEGMENT + 1 + (in_seg / NUMBER_GRID_COLUMNS);
            return Some(upcoming_start + 1 + grid_offset);
        }
        let upcoming = self.upcoming_range();
        if upcoming.contains(&source_index) {
            return Some(upcoming_start + 1 + (source_index - upcoming.start));
        }
        let played_source = self.played_source_range();
        if played_expanded && played_source.contains(&source_index) {
            return Some(
                played_start
                    + 1
                    + self.played_queue.len()
                    + (played_source.len() - 1 - source_index),
            );
        }
        None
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
        && (info.sources.as_ref().is_some_and(|s| !s.sources.is_empty())
            || info
                .manifest
                .as_ref()
                .is_some_and(|m| !m.sources.is_empty()));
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

/// Everything the 播放列表 page shows, in display order.
///
/// TEMPORARY (Wave 2A): `crates/iris` still consumes `PlaylistPage::build` until Wave 2B
/// switches `ui/sidebar/playlist.rs` & `ui/nav.rs` to [`PlaylistView`] and removes this
/// owned projection in the same PR (zero dual path per AGENTS.md §0).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PlaylistPage {
    /// Source name for the header (plugin name or captured view title).
    pub source_title: Option<String>,
    /// Plugin owning the current item; its context-menu commands form the action row.
    pub action_plugin: Option<String>,
    /// Every item of the source list.
    pub source_rows: Vec<PlaylistRow>,
    /// Index in `source_rows` of the source item playback is on (or returns to after
    /// the queue that cut in).
    pub anchor: Option<usize>,
    /// Whether the current item is a queued item cutting in on the source.
    pub playing_queue_item: bool,
    /// 你排的队列: queue index and item, without the item now playing.
    pub queue: Vec<(usize, QueueItem)>,
    /// Queued items already played after cutting in (oldest first).
    pub played_queue: Vec<QueueItem>,
    /// Render `source_rows` as a number grid.
    pub number_grid: bool,
}

impl PlaylistPage {
    /// 「第 n / N」 of the source, 1-based.
    pub fn position(&self) -> Option<(usize, usize)> {
        self.anchor.map(|ix| (ix + 1, self.source_rows.len()))
    }

    /// 接下来 · 来自来源: source rows after the anchor (all of them with no anchor).
    pub fn upcoming(&self) -> &[PlaylistRow] {
        match self.anchor {
            Some(ix) => self.source_rows.get(ix + 1..).unwrap_or(&[]),
            None => &self.source_rows,
        }
    }

    /// Source rows before the anchor (shown under 已播放).
    pub fn played_source(&self) -> &[PlaylistRow] {
        match self.anchor {
            Some(ix) => &self.source_rows[..ix.min(self.source_rows.len())],
            None => &[],
        }
    }

    /// Builds the page for `current` (the media now playing or loading).
    ///
    /// TEMPORARY (Wave 2A): delegates to [`PlaylistView`]; Wave 2B removes this method
    /// after migrating `crates/iris/src/ui/sidebar/playlist.rs` and `nav.rs`.
    pub fn build(
        catalog: &CatalogController,
        plugins: &PluginController,
        current: Option<&MediaUri>,
    ) -> Self {
        let view = PlaylistView::new(catalog, plugins, current);
        let queue = (0..view.queue_len())
            .filter_map(|pos| view.queue_entry(pos).map(|(ix, q)| (ix, q.clone())))
            .collect();
        let source_rows = (0..view.source_len())
            .filter_map(|ix| view.source_row(ix))
            .collect();
        PlaylistPage {
            source_title: view.source_title().map(str::to_owned),
            action_plugin: view.action_plugin().map(str::to_owned),
            source_rows,
            anchor: view.anchor(),
            playing_queue_item: view.playing_queue_item(),
            queue,
            played_queue: view.played_queue().to_vec(),
            number_grid: view.number_grid(),
        }
    }
}

#[cfg(test)]
mod tests {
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
            ("iris.webdav", "WebDAV 远程存储", &nas_a),
            ("bili", "哔哩哔哩", &bili_fav),
            ("iris.webdav", "WebDAV 远程存储", &nas_b),
            ("bili", "哔哩哔哩", &bili_later),
        ];
        let locs = browse_locations(&list);
        assert_eq!(locs.len(), 3);
        assert!(matches!(
            locs[0],
            BrowseLocation::Standalone {
                plugin_id: "iris.webdav",
                source,
                ..
            } if source.id == "home-nas" && source.name == "家里的 NAS"
        ));
        assert!(matches!(
            &locs[1],
            BrowseLocation::PluginGroup(g) if g.plugin_id == "bili" && g.sources.len() == 2
        ));
        assert!(matches!(
            locs[2],
            BrowseLocation::Standalone {
                plugin_id: "iris.webdav",
                source,
                ..
            } if source.id == "work-dav"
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
        assert!(!wants_number_grid(thirty.iter().map(String::as_str)));
        let thirty_one: Vec<String> = (1..=31).map(|n| format!("第{n}集")).collect();
        assert!(wants_number_grid(thirty_one.iter().map(String::as_str)));
        let mut mixed = thirty_one.clone();
        mixed[5] = "花絮".into();
        assert!(!wants_number_grid(mixed.iter().map(String::as_str)));
        let parts: Vec<String> = (1..=40).map(|n| format!("P{n}")).collect();
        assert!(wants_number_grid(parts.iter().map(String::as_str)));
    }

    fn row(title: &str) -> PlaylistRow {
        PlaylistRow {
            title: title.into(),
            target: PlaylistTarget::Catalog(CatalogItem::from_local_entry(
                &iris_core::library::Entry {
                    path: title.into(),
                    name: title.into(),
                    kind: iris_core::library::Kind::Video,
                    size: 0,
                    modified_secs: 0,
                },
            )),
            watched_ratio: None,
            watched: false,
        }
    }

    #[test]
    fn page_splits_source_rows_around_the_anchor() {
        let page = PlaylistPage {
            source_rows: vec![row("a"), row("b"), row("c"), row("d")],
            anchor: Some(1),
            ..Default::default()
        };
        assert_eq!(page.position(), Some((2, 4)));
        assert_eq!(
            page.upcoming()
                .iter()
                .map(|r| r.title.as_str())
                .collect::<Vec<_>>(),
            ["c", "d"]
        );
        assert_eq!(
            page.played_source()
                .iter()
                .map(|r| r.title.as_str())
                .collect::<Vec<_>>(),
            ["a"]
        );
        let idle = PlaylistPage {
            source_rows: vec![row("a"), row("b")],
            ..Default::default()
        };
        assert_eq!(idle.position(), None);
        assert_eq!(idle.upcoming().len(), 2);
        assert!(idle.played_source().is_empty());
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
            std::time::Instant::now(),
        );
        let uri = MediaUri::Local(clip.clone());
        catalog.record_media_opened(Some(uri.clone()), true, None, false);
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

        let mut store = Store::load_from_dir(&data_dir);
        // ep2 (current anchor) has progress, ep3 has mid-video progress, ep4 is completed near-end
        // (where `Store::progress_ratio` returns None, but `Store::watched_ratio` keeps real ratio).
        store.remember(&uris[1], 40.0, 600.0, false);
        store.remember(&uris[2], 180.0, 600.0, false);
        store.remember(&uris[3], 100.0, 600.0, false);
        store.remember(&uris[3], 595.0, 600.0, false);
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
        assert!(is_row_watched(0, Some(1), None));
        assert!(!is_row_watched(1, Some(1), Some(0.9)));
        assert!(is_row_watched(2, Some(1), Some(0.3)));
        assert!(!is_row_watched(2, Some(1), None));

        // End-to-end `PlaylistPage::build`: anchor is ep2 (index 1).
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
            now,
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
        let page = PlaylistPage::build(&catalog, &plugins, Some(&uris[1]));
        assert_eq!(page.anchor, Some(1));
        assert_eq!(page.source_rows.len(), 4);
        // ep1: before anchor -> dimmed even without Store record.
        assert!(page.source_rows[0].watched);
        assert_eq!(page.source_rows[0].watched_ratio, None);
        // ep2: active anchor -> NEVER dimmed as watched even with Store progress.
        assert!(!page.source_rows[1].watched);
        assert!(page.source_rows[1].watched_ratio.is_some());
        // ep3: after anchor, mid-video Store progress -> dimmed + ratio populated.
        assert!(page.source_rows[2].watched);
        assert!((page.source_rows[2].watched_ratio.unwrap() - 0.3).abs() < 0.01);
        // ep4: after anchor, near-end Store completion -> dimmed + high ratio populated.
        assert!(page.source_rows[3].watched);
        assert!(page.source_rows[3].watched_ratio.unwrap() > 0.95);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn playlist_view_zero_clone_indexing_matches_playlist_page_and_virtual_rows() {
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
            now,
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

        // Playing q1 skips queue index 1 while keeping indices 0 and 2 visible.
        let view = PlaylistView::new(&catalog, &plugins, Some(&q1));
        let page = PlaylistPage::build(&catalog, &plugins, Some(&q1));
        assert!(view.playing_queue_item());
        assert_eq!(view.queue_len(), 2);
        assert_eq!(view.first_queue_index(), Some(0));
        assert_eq!(view.last_queue_index(), Some(2));
        assert_eq!(view.queue_display_pos(0), Some(0));
        assert_eq!(view.queue_display_pos(1), None);
        assert_eq!(view.queue_display_pos(2), Some(1));
        assert_eq!(view.next_queue_index_at_or_after(1), Some(2));
        assert_eq!(view.next_queue_index_at_or_after(3), None);
        assert!(view.queue_item_by_index(1).is_none());
        assert_eq!(view.queue_item_by_index(2).unwrap().uri, q2);
        assert_eq!(page.queue.len(), 2);
        assert_eq!(page.queue[0].0, 0);
        assert_eq!(page.queue[1].0, 2);

        // Playing source item uris[2] (anchor = 2) verifies lazy source_row & virtual row math.
        let src_view = PlaylistView::new(&catalog, &plugins, Some(&uris[2]));
        let src_page = PlaylistPage::build(&catalog, &plugins, Some(&uris[2]));
        assert_eq!(src_view.anchor(), Some(2));
        assert_eq!(src_view.position(), Some((3, 5)));
        assert_eq!(src_view.upcoming_range(), 3..5);
        assert_eq!(src_view.played_source_range(), 0..2);
        for (ix, row) in src_page.source_rows.iter().enumerate() {
            assert_eq!(src_view.source_row(ix).as_ref(), Some(row));
            assert_eq!(src_view.source_title_at(ix), Some(row.title.as_str()));
        }
        assert!(src_view.source_row(5).is_none());

        // Collapsed played section: NowPlaying(2) + Queue(1+3) + Upcoming(1+2) + PlayedHeader(1) = 10.
        assert_eq!(src_view.virtual_row_count(true, false), 10);
        assert_eq!(
            src_view.virtual_row_at(0, true, false),
            Some(PlaylistVirtualRow::Section(PlaylistSection::NowPlaying, 0))
        );
        assert_eq!(
            src_view.virtual_row_at(1, true, false),
            Some(PlaylistVirtualRow::NowPlaying)
        );
        assert_eq!(src_view.flat_row_index_for_queue(1, true), Some(4));
        assert_eq!(
            src_view.virtual_row_at(4, true, false),
            Some(PlaylistVirtualRow::Queue { queue_index: 1 })
        );
        assert_eq!(src_view.flat_row_index_for_source(4, true, false), Some(8));
        assert_eq!(
            src_view.virtual_row_at(8, true, false),
            Some(PlaylistVirtualRow::Source { source_index: 4 })
        );
        assert_eq!(src_view.flat_row_index_for_source(0, true, false), None);
        // Expanded played section renders played source rows in reverse order (1 then 0).
        assert_eq!(src_view.virtual_row_count(true, true), 12);
        assert_eq!(src_view.flat_row_index_for_source(1, true, true), Some(10));
        assert_eq!(
            src_view.virtual_row_at(10, true, true),
            Some(PlaylistVirtualRow::Source { source_index: 1 })
        );
        assert_eq!(src_view.flat_row_index_for_source(0, true, true), Some(11));
        assert_eq!(
            src_view.virtual_row_at(11, true, true),
            Some(PlaylistVirtualRow::Source { source_index: 0 })
        );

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
        // No NowPlaying: Queue(hdr + EmptyQueue = 2) + Upcoming hdr(1) + Seg0(1+5=6) + Seg1(1+1=2) = 11.
        assert_eq!(grid_view.virtual_row_count(false, false), 11);
        assert_eq!(
            grid_view.virtual_row_at(3, false, false),
            Some(PlaylistVirtualRow::GridLabel { from: 1, to: 30 })
        );
        assert_eq!(
            grid_view.virtual_row_at(4, false, false),
            Some(PlaylistVirtualRow::Grid { start: 0, end: 6 })
        );
        assert_eq!(
            grid_view.virtual_row_at(9, false, false),
            Some(PlaylistVirtualRow::GridLabel { from: 31, to: 35 })
        );
        assert_eq!(
            grid_view.virtual_row_at(10, false, false),
            Some(PlaylistVirtualRow::Grid { start: 30, end: 35 })
        );
        assert_eq!(
            grid_view.flat_row_index_for_source(31, false, false),
            Some(10)
        );
        assert_eq!(grid_view.virtual_row_at(11, false, false), None);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
