//! Window-local multi-page & multi-tab catalog visit manager for declarative
//! custom workbenches (Issue #269: 06§12–13).
//!
//! Guarantees:
//! - Independent catalog tabs/visits (e.g. "电影" and "音乐") share the same
//!   `catalog` view template without cross-contaminating queries, filters,
//!   cursors, selections, scroll anchors, or focus.
//! - Every entry is keyed by strict 3-part provenance
//!   `(provider_installation_id, source_id, entry_id)` so identical `entry_id`
//!   values across different sources or installations NEVER collide.
//! - Non-advancing or duplicate cursors stop pagination cleanly and surface Retry.
//! - Evicted/stale cursors on single-folder sources recover with a strictly
//!   bounded `MAX_STALE_REQUERY_PAGES = 2` budget (initial + 1 follow-up), then
//!   pause with an explicit "继续加载" (`Load more`) prompt instead of scanning
//!   an entire remote directory.
//! - Rapid double-click `play_entry` is single-flight (at most one playback
//!   submission); Back/Forward navigation restores visit/page state with ZERO
//!   replayed `play_entry` or `translate_track` side effects.
//! - Grid virtualization delegates directly to [`iris_api::GridMetrics`] and
//!   recovers keyboard/selection focus by exact [`CatalogEntryKey`] across
//!   column reflows (e.g. 6 -> 3 columns).

mod playback_group;
pub(crate) use playback_group::{PendingPlaybackGroup, PlaybackGroup};

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;
use std::time::Instant;

use super::sources::{SOURCE_TIMEOUT, build_browse_target};
use super::{PendingIntentKind, PluginBatchOutcome, PluginController, PluginSideEffect};
use iris_api::GridMetrics;
use iris_api::v2::source::SourceEntry;
use iris_api::v2::{ErrorCode, Id};
use iris_plugin_host::{AcceptedPage, Binding, SourceError};

use crate::state_util::NavigationHistory;

/// Strict upper bound on automatic pages fetched during stale-cursor recovery
/// (1 initial page + 1 follow-up page) before prompting the user with "继续加载".
pub const MAX_STALE_REQUERY_PAGES: u8 = 2;

/// Maximum number of concurrent catalog visits retained per window.
pub const MAX_CATALOG_VISITS_PER_WINDOW: usize = 32;

/// Strict 3-part provenance key for every remote catalog entry.
/// Identical `entry_id` values across distinct installations or sources NEVER collide.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CatalogEntryKey {
    pub provider_installation_id: String,
    pub source_id: String,
    pub entry_id: String,
}

impl CatalogEntryKey {
    pub(crate) fn distinct_row(
        &self,
        plugin: &str,
        playback_id: &str,
    ) -> Option<Box<iris_core::media_uri::MediaUri>> {
        (self.entry_id != playback_id).then(|| {
            Box::new(iris_core::media_uri::MediaUri::Plugin {
                plugin_id: plugin.to_owned(),
                source_id: self.source_id.clone(),
                entry_id: self.entry_id.clone(),
            })
        })
    }

    pub fn new(
        provider_installation_id: impl Into<String>,
        source_id: impl Into<String>,
        entry_id: impl Into<String>,
    ) -> Self {
        Self {
            provider_installation_id: provider_installation_id.into(),
            source_id: source_id.into(),
            entry_id: entry_id.into(),
        }
    }
}

/// Catalog item paired with its immutable provenance [`CatalogEntryKey`].
#[derive(Clone, Debug, PartialEq)]
pub struct CatalogVisitEntry {
    pub key: CatalogEntryKey,
    pub entry: SourceEntry,
}

/// Structured pagination or fetch error surfaced on a [`CatalogVisit`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CatalogPaginationError {
    /// Plugin returned the exact same cursor that was just requested.
    NonAdvancingCursor { cursor: String },
    /// Plugin returned a previously seen cursor (pagination cycle).
    DuplicateCursor { cursor: String },
    /// Underlying source reported an error.
    SourceFailed(String),
}

/// Closed pagination state machine for a [`CatalogVisit`], structurally preventing
/// contradictory flag combinations (e.g. `Failed` + `next_cursor`, `Exhausted` + `StaleRequery`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum VisitPaginationState {
    #[default]
    Idle,
    Paging {
        next_cursor: String,
    },
    StaleRequery {
        pages_used: u8,
        next_cursor: Option<String>,
    },
    PromptLoadMore {
        next_cursor: String,
        pages_used: u8,
    },
    Exhausted,
    Failed(CatalogPaginationError),
}

/// Outcome of applying an incoming page response onto a [`CatalogVisit`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PageApplyOutcome {
    Applied {
        added_entries: usize,
        total_entries: usize,
        has_more: bool,
        /// `true` when bounded stale-cursor recovery hit [`MAX_STALE_REQUERY_PAGES`]
        /// and paused auto-fetching so the UI presents recovered entries + "继续加载".
        stale_requery_paused_for_user: bool,
    },
    StoppedWithError(CatalogPaginationError),
    /// Response carried a superseded `page_generation` or mismatched request cursor.
    StaleGeneration,
    UnknownVisit,
}

/// Next step for bounded stale-cursor recovery when returning to a tab whose
/// upstream cursor was evicted by a single-folder provider (e.g. WebDAV).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StaleCursorRecoveryAction {
    /// Discard stale cursor and fetch page 1 from the start.
    FetchInitialPage,
    /// Fetch one bounded follow-up page (`stale_requery_pages_used < MAX_STALE_REQUERY_PAGES`).
    FetchFollowUpPage { cursor: String },
    /// Bounded budget exhausted; stop auto-fetching and display recovered entries
    /// with an explicit "继续加载" (`Load more`) button.
    ShowLoadMorePrompt { next_cursor: Option<String> },
    /// Listing is already exhausted; no further pagination needed.
    Complete,
}

/// A particular row of a particular directory page. Two rows may play the same media.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CatalogEntryTarget {
    pub visit_id: u64,
    pub page_generation: u64,
    pub key: CatalogEntryKey,
}

/// Read-only Back/Forward navigation snapshot.
/// Structurally carries ZERO side-effect actions (`play_entry` / `translate_track`
/// can never be replayed by history navigation).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CatalogHistorySnapshot {
    pub page_id: String,
    pub visit_id: Option<u64>,
    pub selected_entry_id: Option<CatalogEntryKey>,
    pub scroll_anchor_entry_id: Option<CatalogEntryKey>,
    pub focus_entry_id: Option<CatalogEntryKey>,
}

/// Computed virtualized grid viewport slice + focus coordinates across column reflows.
#[derive(Clone, Debug, PartialEq)]
pub struct CatalogGridWindow {
    pub metrics: GridMetrics,
    pub first_visible_row: u32,
    pub visible_range: (usize, usize),
    pub focused_index: Option<usize>,
    pub focused_row_col: Option<(u32, u32)>,
}

/// Parameters for creating a new independent catalog tab/visit.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NewCatalogVisit {
    pub tab_label: String,
    pub provider_installation_id: String,
    pub plugin_id: String,
    pub source_id: String,
    pub folder_id: Option<String>,
    pub query: Option<String>,
    pub filter: BTreeMap<String, String>,
    pub sort: Option<String>,
}

/// Independent catalog visit/tab state owned strictly by one host window.
#[derive(Clone, Debug)]
pub struct CatalogVisit {
    pub visit_id: u64,
    pub tab_label: String,
    pub provider_installation_id: String,
    pub plugin_id: String,
    pub source_id: String,
    pub folder_id: Option<String>,
    pub query: Option<String>,
    pub filter: BTreeMap<String, String>,
    pub sort: Option<String>,
    pub selected_entry_id: Option<CatalogEntryKey>,
    pub scroll_anchor_entry_id: Option<CatalogEntryKey>,
    pub focus_entry_id: Option<CatalogEntryKey>,
    pub entries: Vec<CatalogVisitEntry>,
    pub filters: Vec<iris_api::v2::source::SourceFilter>,
    pub siblings: Vec<SourceEntry>,
    pub folder: Option<CatalogVisitEntry>,
    pub fixed: Option<iris_api::CatalogSource>,
    pub episode_segment: Option<u32>,
    pub jump: Option<u32>,

    pub(crate) provider_digest: Option<[u8; 32]>,
    pub(crate) page_leases: Vec<iris_plugin_host::SourcePageLease>,
    pub(super) revision: Option<String>,
    view: Option<Id>,
    pending: Option<VisitRequest>,
    pagination: VisitPaginationState,
    page_generation: u64,
    seen_cursors: BTreeSet<String>,
    entry_index: HashMap<String, usize>,
}

impl CatalogVisit {
    pub(super) fn binding<'a>(&self, plugins: &'a PluginController) -> Option<&'a Arc<Binding>> {
        self.page_leases.first()?;
        plugins
            .list()
            .iter()
            .find(|p| p.id == self.plugin_id && p.enabled)?
            .binding
            .as_ref()
            .filter(|b| {
                b.installed.installation_id == self.provider_installation_id
                    && Some(b.installed.digest) == self.provider_digest
            })
    }

    // SourceBrowse carries ordering through the same filter map as browsing.
    fn browse_target(&self) -> Result<iris_plugin_host::BrowseTarget, ErrorCode> {
        let mut filters = self.filter.clone();
        if let Some(sort) = &self.sort
            && filters
                .insert("sort".into(), sort.clone())
                .is_some_and(|old| old != *sort)
        {
            return Err(ErrorCode::InvalidArgument);
        }
        Ok(build_browse_target(
            &self.source_id,
            self.folder_id.clone(),
            self.query.clone(),
            filters,
        ))
    }

    pub(crate) fn playlist_entry(
        &self,
        row: &CatalogVisitEntry,
    ) -> iris_api::v2::source::PlaylistEntry {
        super::sources::page_playlist_entry(&row.entry, &self.source_id, self.revision.as_deref())
    }

    pub(crate) fn queue_replace_ready(&self) -> bool {
        self.pending.is_none() && self.is_exhausted()
    }

    pub fn loading(&self) -> bool {
        self.pending.is_some()
    }
    pub fn replacing_entries(&self) -> bool {
        self.loading() && matches!(self.pagination, VisitPaginationState::Idle)
    }

    /// Several clicks can arrive from one frame. Rebase each filter choice on
    /// the latest visit, but never replay it on another query or provider.
    pub fn filter_request(
        &self,
        origin: &NewCatalogVisit,
        field: &str,
        value: &str,
    ) -> Option<NewCatalogVisit> {
        if self.provider_installation_id != origin.provider_installation_id
            || self.plugin_id != origin.plugin_id
            || self.source_id != origin.source_id
            || self.folder_id != origin.folder_id
            || self.query != origin.query
            || self.sort != origin.sort
        {
            return None;
        }
        let filter = self.filters.iter().find(|f| f.id == field)?;
        if !filter.options.iter().any(|o| o.value == value) {
            return None;
        }
        let mut next = self.request();
        if self
            .filter
            .get(field)
            .or(filter.selected.as_ref())
            .is_some_and(|v| v == value)
        {
            if filter.required {
                return None;
            }
            next.filter.remove(field);
        } else {
            next.filter.insert(field.to_owned(), value.to_owned());
        }
        Some(next)
    }

    pub fn request(&self) -> NewCatalogVisit {
        NewCatalogVisit {
            tab_label: self.tab_label.clone(),
            provider_installation_id: self.provider_installation_id.clone(),
            plugin_id: self.plugin_id.clone(),
            source_id: self.source_id.clone(),
            folder_id: self.folder_id.clone(),
            query: self.query.clone(),
            filter: self.filter.clone(),
            sort: self.sort.clone(),
        }
    }
    pub fn pagination(&self) -> &VisitPaginationState {
        &self.pagination
    }

    pub const fn page_generation(&self) -> u64 {
        self.page_generation
    }

    pub fn entry_target(&self, key: CatalogEntryKey) -> CatalogEntryTarget {
        CatalogEntryTarget {
            visit_id: self.visit_id,
            page_generation: self.page_generation,
            key,
        }
    }

    /// A revision pins both the order and identity of episodes across group page requests.
    pub fn has_stable_revision(&self) -> bool {
        self.revision.is_some()
    }

    /// Never chase an unbounded stream of empty pages or bypass recovery prompts.
    pub fn episode_page_cursor(&self) -> Option<&str> {
        if !self.loading()
            && self.entries.len() < 2000
            && self.seen_cursors.len() < 64
            && let VisitPaginationState::Paging { next_cursor } = &self.pagination
        {
            Some(next_cursor)
        } else {
            None
        }
    }

    pub fn next_cursor(&self) -> Option<&str> {
        match &self.pagination {
            VisitPaginationState::Paging { next_cursor }
            | VisitPaginationState::PromptLoadMore { next_cursor, .. } => Some(next_cursor),
            VisitPaginationState::StaleRequery { next_cursor, .. } => next_cursor.as_deref(),
            VisitPaginationState::Idle
            | VisitPaginationState::Exhausted
            | VisitPaginationState::Failed(_) => None,
        }
    }

    pub fn error(&self) -> Option<&CatalogPaginationError> {
        match &self.pagination {
            VisitPaginationState::Failed(err) => Some(err),
            _ => None,
        }
    }

    pub const fn is_exhausted(&self) -> bool {
        matches!(self.pagination, VisitPaginationState::Exhausted)
    }

    pub const fn stale_requery_pages_used(&self) -> u8 {
        match self.pagination {
            VisitPaginationState::StaleRequery { pages_used, .. }
            | VisitPaginationState::PromptLoadMore { pages_used, .. } => pages_used,
            _ => 0,
        }
    }

    /// Returns `true` when bounded stale-cursor recovery stopped auto-fetching and
    /// the UI should show an explicit "继续加载" (`Load more`) control.
    pub const fn should_show_load_more_prompt(&self) -> bool {
        matches!(self.pagination, VisitPaginationState::PromptLoadMore { .. })
    }

    /// Returns `true` when stale-cursor automatic recovery is currently active and
    /// has remaining page budget (`stale_requery_pages_used < MAX_STALE_REQUERY_PAGES`).
    pub const fn is_stale_requery_in_progress(&self) -> bool {
        matches!(
            self.pagination,
            VisitPaginationState::StaleRequery { pages_used, .. } if pages_used < MAX_STALE_REQUERY_PAGES
        )
    }

    fn bump_page_generation(&mut self) -> u64 {
        self.pending = None;
        self.page_generation = self.page_generation.wrapping_add(1).max(1);
        self.page_generation
    }

    /// Looks up an entry by strict provenance key `(provider_installation_id, source_id, entry_id)`
    /// in $O(1)$ time.
    pub fn find_entry(&self, key: &CatalogEntryKey) -> Option<&CatalogVisitEntry> {
        if let Some(slot) = self.entry_index(key) {
            return self.entries.get(slot);
        }
        self.folder.as_ref().filter(|item| &item.key == key)
    }

    /// Returns the $O(1)$ slot index of `key` in `self.entries`, if present.
    pub fn entry_index(&self, key: &CatalogEntryKey) -> Option<usize> {
        if key.provider_installation_id != self.provider_installation_id
            || key.source_id != self.source_id
        {
            return None;
        }
        self.entry_index
            .get(&key.entry_id)
            .copied()
            .filter(|&slot| self.entries.get(slot).is_some_and(|item| &item.key == key))
    }

    /// Computes virtualized grid slots via [`GridMetrics::compute`] and
    /// [`GridMetrics::visible_item_range`], preserving focus by exact
    /// [`CatalogEntryKey`] across column reflows (e.g. 6 -> 3 columns).
    #[allow(clippy::too_many_arguments)]
    pub fn compute_grid_window(
        &self,
        content_width: f32,
        min_column_width: f32,
        gap: f32,
        visible_rows: u32,
        prefetch_rows: u8,
        requested_first_row: u32,
        keep_focus_in_view: bool,
    ) -> CatalogGridWindow {
        let metrics = GridMetrics::compute(
            content_width,
            min_column_width,
            gap,
            visible_rows,
            prefetch_rows,
        );
        let cols = metrics.columns.max(1);
        let focused_index = self
            .focus_entry_id
            .as_ref()
            .and_then(|key| self.entry_index(key));
        let focused_row_col = focused_index.map(|idx| ((idx as u32) / cols, (idx as u32) % cols));

        let total_rows = if self.entries.is_empty() {
            0
        } else {
            (self.entries.len() as u32).div_ceil(cols)
        };
        let max_first_row = total_rows.saturating_sub(visible_rows.max(1));

        let mut first_visible_row = requested_first_row.min(max_first_row);
        if keep_focus_in_view {
            if let Some((focus_row, _)) = focused_row_col {
                if visible_rows == 0 {
                    first_visible_row = focus_row.min(max_first_row);
                } else if focus_row < first_visible_row {
                    first_visible_row = focus_row;
                } else if focus_row >= first_visible_row.saturating_add(visible_rows) {
                    first_visible_row = focus_row
                        .saturating_sub(visible_rows.saturating_sub(1))
                        .min(max_first_row);
                }
            } else if let Some(anchor_idx) = self
                .scroll_anchor_entry_id
                .as_ref()
                .and_then(|key| self.entry_index(key))
            {
                first_visible_row = ((anchor_idx as u32) / cols).min(max_first_row);
            }
        }

        let visible_range = metrics.visible_item_range(first_visible_row, self.entries.len());
        CatalogGridWindow {
            metrics,
            first_visible_row,
            visible_range,
            focused_index,
            focused_row_col,
        }
    }
}

/// Window-local manager for multi-tab catalog visits, bounded stale-cursor
/// recovery and side-effect-free
/// Back/Forward navigation history.
#[derive(Clone, Debug, Default)]
pub struct CatalogVisitManager {
    retired_views: Vec<(String, Id)>,
    next_visit_id: u64,
    visits: BTreeMap<u64, CatalogVisit>,
    tab_order: Vec<u64>,
    active_visit_id: Option<u64>,
    history: NavigationHistory<CatalogHistorySnapshot>,
}

impl CatalogVisitManager {
    pub fn new() -> Self {
        Self::default()
    }

    /// Opens a new independent catalog visit/tab and sets it active.
    pub fn open_visit(&mut self, spec: NewCatalogVisit) -> u64 {
        self.next_visit_id = self.next_visit_id.saturating_add(1).max(1);
        let visit_id = self.next_visit_id;
        if self.tab_order.len() >= MAX_CATALOG_VISITS_PER_WINDOW
            && let Some(evict_id) = self
                .tab_order
                .iter()
                .copied()
                .find(|&id| Some(id) != self.active_visit_id)
        {
            self.close_visit(evict_id);
        }
        let visit = CatalogVisit {
            visit_id,
            tab_label: spec.tab_label,
            provider_installation_id: spec.provider_installation_id,
            plugin_id: spec.plugin_id,
            source_id: spec.source_id,
            folder_id: spec.folder_id,
            query: spec.query,
            filter: spec.filter,
            sort: spec.sort,
            selected_entry_id: None,
            scroll_anchor_entry_id: None,
            focus_entry_id: None,
            entries: Vec::new(),
            filters: vec![],
            siblings: vec![],
            folder: None,
            fixed: None,
            episode_segment: None,
            jump: None,
            provider_digest: None,
            page_leases: Vec::new(),
            revision: None,
            view: None,
            pending: None,
            pagination: VisitPaginationState::Idle,
            page_generation: 1,
            seen_cursors: BTreeSet::new(),
            entry_index: HashMap::new(),
        };
        self.visits.insert(visit_id, visit);
        self.tab_order.push(visit_id);
        self.active_visit_id = Some(visit_id);
        visit_id
    }

    pub fn fixed_visit(
        &self,
        plugin: &str,
        source: &iris_api::CatalogSource,
    ) -> Option<&CatalogVisit> {
        self.visits
            .values()
            .find(|v| v.plugin_id == plugin && v.fixed.as_ref() == Some(source))
    }

    /// Keep the previous result visible during first-page search/filter I/O. The
    /// new visit owns its request, so a late reply can only update the old page.
    pub fn open_refinement(&mut self, previous: u64, spec: NewCatalogVisit) -> u64 {
        let snapshot = self
            .visit(previous)
            .filter(|v| {
                v.provider_installation_id == spec.provider_installation_id
                    && v.plugin_id == spec.plugin_id
                    && v.source_id == spec.source_id
                    && v.folder_id == spec.folder_id
            })
            .map(|v| {
                (
                    v.entries.clone(),
                    v.entry_index.clone(),
                    v.filters.clone(),
                    v.page_leases.clone(),
                    v.provider_digest,
                )
            });
        let id = self.open_visit(spec);
        if let Some((entries, entry_index, filters, leases, digest)) = snapshot
            && let Some(v) = self.visit_mut(id)
        {
            v.entries = entries;
            v.entry_index = entry_index;
            v.filters = filters;
            v.page_leases = leases;
            v.provider_digest = digest;
        }
        id
    }

    pub fn open_fixed(&mut self, spec: NewCatalogVisit, source: iris_api::CatalogSource) -> u64 {
        let old = self.active_visit_id;
        let id = self.open_visit(spec);
        self.visits.get_mut(&id).unwrap().fixed = Some(source);
        self.active_visit_id = old;
        id
    }

    pub fn prepare_refresh(&mut self, id: u64) -> bool {
        let Some(v) = self.visit_mut(id) else {
            return false;
        };
        // Refresh supersedes even an in-flight page. Retire the old view and
        // request together so a late reply cannot replace the new snapshot.
        v.bump_page_generation();
        v.pagination = VisitPaginationState::Idle;
        self.release_view(id);
        true
    }

    /// Closes a visit/tab, moving focus to an adjacent tab if it was active and
    /// pruning dangling history entries targeting the closed visit.
    pub fn close_visit(&mut self, visit_id: u64) -> bool {
        let Some(visit) = self.visits.remove(&visit_id) else {
            return false;
        };
        if let Some(view) = visit.view {
            self.retired_views.push((visit.plugin_id, view));
        }
        if let Some(pos) = self.tab_order.iter().position(|&id| id == visit_id) {
            self.tab_order.remove(pos);
            if self.active_visit_id == Some(visit_id) {
                self.active_visit_id = if self.tab_order.is_empty() {
                    None
                } else {
                    Some(self.tab_order[pos.min(self.tab_order.len() - 1)])
                };
            }
        }
        self.history.retain(|s| s.visit_id != Some(visit_id));
        true
    }

    /// Switches the active catalog tab without mutating other tabs' state.
    pub fn activate_visit(&mut self, visit_id: u64) -> bool {
        if !self.visits.contains_key(&visit_id) {
            return false;
        }
        self.active_visit_id = Some(visit_id);
        true
    }

    pub const fn active_visit_id(&self) -> Option<u64> {
        self.active_visit_id
    }

    pub fn active_visit(&self) -> Option<&CatalogVisit> {
        self.active_visit_id.and_then(|id| self.visits.get(&id))
    }

    /// A bound page keeps its provider even if a sibling activates another
    /// tab. An evicted visit must not fall through to the active provider.
    pub fn page_visit(&self, bound: Option<u64>) -> Option<&CatalogVisit> {
        self.visit(bound.or(self.active_visit_id)?)
    }

    pub fn visit(&self, visit_id: u64) -> Option<&CatalogVisit> {
        self.visits.get(&visit_id)
    }

    pub fn visit_mut(&mut self, visit_id: u64) -> Option<&mut CatalogVisit> {
        self.visits.get_mut(&visit_id)
    }

    /// Returns all open visits in stable tab order.
    pub fn ordered_visits(&self) -> Vec<&CatalogVisit> {
        self.tab_order
            .iter()
            .filter_map(|id| self.visits.get(id))
            .collect()
    }

    pub fn visit_count(&self) -> usize {
        self.visits.len()
    }

    /// Updates selection, scroll anchor, and keyboard focus for `visit_id`.
    pub fn set_visit_focus(
        &mut self,
        visit_id: u64,
        selected: Option<CatalogEntryKey>,
        scroll_anchor: Option<CatalogEntryKey>,
        focus: Option<CatalogEntryKey>,
    ) -> bool {
        let Some(visit) = self.visits.get_mut(&visit_id) else {
            return false;
        };
        if let Some(sel) = selected {
            visit.selected_entry_id = Some(sel);
        }
        if let Some(anchor) = scroll_anchor {
            visit.scroll_anchor_entry_id = Some(anchor);
        }
        if let Some(foc) = focus {
            visit.focus_entry_id = Some(foc);
        }
        true
    }

    /// Applies an incoming page to `visit_id`, enforcing monotonic `request_generation` and
    /// expected cursor fencing, strict 3-part entry provenance, non-advancing / duplicate
    /// cursor guards, and bounded stale-cursor re-query limits.
    pub fn apply_page(
        &mut self,
        visit_id: u64,
        request_generation: u64,
        request_cursor: Option<&str>,
        new_entries: Vec<SourceEntry>,
        next_cursor: Option<String>,
    ) -> PageApplyOutcome {
        let Some(visit) = self.visits.get_mut(&visit_id) else {
            return PageApplyOutcome::UnknownVisit;
        };
        if visit.page_generation != request_generation {
            return PageApplyOutcome::StaleGeneration;
        }
        // The host validates cursor length and rejects empty values. Tokens
        // are opaque and must round-trip exactly, including whitespace.

        let stale_requery_pages_after: Option<u8> = match request_cursor {
            None => {
                let stale_pages = match &visit.pagination {
                    VisitPaginationState::StaleRequery {
                        pages_used: 0,
                        next_cursor: None,
                    } => Some(1),
                    VisitPaginationState::StaleRequery { .. } => {
                        return PageApplyOutcome::StaleGeneration;
                    }
                    _ => None,
                };
                // A retry or stale-cursor refresh leaves the old rows visible while
                // loading. Row ids may be reused for different media by the next
                // snapshot, so retire those targets at the actual replacement.
                if !visit.entries.is_empty() {
                    visit.bump_page_generation();
                }
                visit.entries.clear();
                visit.entry_index.clear();
                visit.page_leases.clear();
                visit.seen_cursors.clear();
                stale_pages
            }
            Some(req_cursor) => {
                let expected = visit.next_cursor();
                if expected != Some(req_cursor) {
                    return PageApplyOutcome::StaleGeneration;
                }
                if next_cursor.as_deref() == Some(req_cursor) {
                    let err = CatalogPaginationError::NonAdvancingCursor {
                        cursor: req_cursor.to_owned(),
                    };
                    visit.pagination = VisitPaginationState::Failed(err.clone());
                    visit.bump_page_generation();
                    return PageApplyOutcome::StoppedWithError(err);
                }
                if let Some(next) = next_cursor.as_deref()
                    && visit.seen_cursors.contains(next)
                {
                    let err = CatalogPaginationError::DuplicateCursor {
                        cursor: next.to_owned(),
                    };
                    visit.pagination = VisitPaginationState::Failed(err.clone());
                    visit.bump_page_generation();
                    return PageApplyOutcome::StoppedWithError(err);
                }
                visit.seen_cursors.insert(req_cursor.to_owned());
                match visit.pagination {
                    VisitPaginationState::StaleRequery { pages_used, .. } => {
                        Some(pages_used.saturating_add(1))
                    }
                    _ => None,
                }
            }
        };

        let mut added_entries = 0usize;
        for entry in new_entries {
            if visit.entry_index.contains_key(&entry.id) {
                continue;
            }
            let slot = visit.entries.len();
            let entry_id = entry.id.clone();
            let key = CatalogEntryKey {
                provider_installation_id: visit.provider_installation_id.clone(),
                source_id: visit.source_id.clone(),
                entry_id: entry_id.clone(),
            };
            visit.entry_index.insert(entry_id, slot);
            visit.entries.push(CatalogVisitEntry { key, entry });
            added_entries += 1;
        }

        let mut stale_requery_paused_for_user = false;
        let has_more = next_cursor.is_some();
        visit.pagination = match (next_cursor, stale_requery_pages_after) {
            (None, _) => VisitPaginationState::Exhausted,
            (Some(cursor), Some(pages_used)) if pages_used >= MAX_STALE_REQUERY_PAGES => {
                stale_requery_paused_for_user = true;
                VisitPaginationState::PromptLoadMore {
                    next_cursor: cursor,
                    pages_used,
                }
            }
            (Some(cursor), Some(pages_used)) => VisitPaginationState::StaleRequery {
                pages_used,
                next_cursor: Some(cursor),
            },
            (Some(cursor), None) => VisitPaginationState::Paging {
                next_cursor: cursor,
            },
        };

        PageApplyOutcome::Applied {
            added_entries,
            total_entries: visit.entries.len(),
            has_more,
            stale_requery_paused_for_user,
        }
    }

    /// Records a source failure on `visit_id`, stopping auto-pagination, clearing any
    /// cursor, fencing superseded in-flight pages, and surfacing Retry.
    pub fn record_visit_error(&mut self, visit_id: u64, message: impl Into<String>) -> bool {
        let Some(visit) = self.visits.get_mut(&visit_id) else {
            return false;
        };
        visit.pagination =
            VisitPaginationState::Failed(CatalogPaginationError::SourceFailed(message.into()));
        visit.bump_page_generation();
        true
    }

    /// Clears a pagination error on `visit_id` and bumps `page_generation` so the UI can retry cleanly.
    pub fn retry_visit(&mut self, visit_id: u64) -> bool {
        let Some(visit) = self.visits.get_mut(&visit_id) else {
            return false;
        };
        visit.seen_cursors.clear();
        visit.pagination = VisitPaginationState::Idle;
        visit.bump_page_generation();
        true
    }

    /// Invoked when returning to `visit_id` and discovering its cursor was evicted
    /// by a single-folder provider (e.g. WebDAV). Discards the stale cursor, bumps
    /// `page_generation` to fence in-flight responses, and begins bounded recovery
    /// (`<= MAX_STALE_REQUERY_PAGES`).
    pub fn on_stale_cursor_evicted(&mut self, visit_id: u64) -> StaleCursorRecoveryAction {
        let Some(visit) = self.visits.get_mut(&visit_id) else {
            return StaleCursorRecoveryAction::Complete;
        };
        // An automatic continuation shares the original recovery budget.
        if visit.is_stale_requery_in_progress() {
            return StaleCursorRecoveryAction::Complete;
        }
        visit.seen_cursors.clear();
        visit.pagination = VisitPaginationState::StaleRequery {
            pages_used: 0,
            next_cursor: None,
        };
        visit.bump_page_generation();
        StaleCursorRecoveryAction::FetchInitialPage
    }

    /// Computes the next bounded recovery step for `visit_id`.
    pub fn next_stale_requery_action(&self, visit_id: u64) -> StaleCursorRecoveryAction {
        let Some(visit) = self.visits.get(&visit_id) else {
            return StaleCursorRecoveryAction::Complete;
        };
        match &visit.pagination {
            VisitPaginationState::Idle
            | VisitPaginationState::Exhausted
            | VisitPaginationState::Failed(_) => StaleCursorRecoveryAction::Complete,
            VisitPaginationState::StaleRequery {
                pages_used,
                next_cursor,
            } if *pages_used < MAX_STALE_REQUERY_PAGES => {
                if *pages_used == 0 {
                    StaleCursorRecoveryAction::FetchInitialPage
                } else if let Some(cursor) = next_cursor {
                    StaleCursorRecoveryAction::FetchFollowUpPage {
                        cursor: cursor.clone(),
                    }
                } else {
                    StaleCursorRecoveryAction::Complete
                }
            }
            VisitPaginationState::StaleRequery {
                next_cursor: Some(cursor),
                ..
            }
            | VisitPaginationState::PromptLoadMore {
                next_cursor: cursor,
                ..
            }
            | VisitPaginationState::Paging {
                next_cursor: cursor,
            } => StaleCursorRecoveryAction::ShowLoadMorePrompt {
                next_cursor: Some(cursor.clone()),
            },
            VisitPaginationState::StaleRequery {
                next_cursor: None, ..
            } => StaleCursorRecoveryAction::Complete,
        }
    }

    /// Records a pure navigation transition onto the history stack, clearing any
    /// forward stack. Stores ONLY presentation/visit restoration state (zero side effects).
    pub fn navigate_to(&mut self, next: CatalogHistorySnapshot) {
        let visit_id = next.visit_id;
        let snap_for_visit = next.clone();
        self.history.push(next);
        if let Some(visit_id) = visit_id {
            self.apply_snapshot_to_visit(visit_id, &snap_for_visit);
        }
    }

    /// Navigates Back to the prior page/visit snapshot WITHOUT replaying `play_entry`
    /// or `translate_track` actions.
    pub fn navigate_back(&mut self) -> Option<CatalogHistorySnapshot> {
        let prev = self.history.go_back()?;
        if let Some(visit_id) = prev.visit_id {
            self.apply_snapshot_to_visit(visit_id, &prev);
        }
        Some(prev)
    }

    /// Navigates Forward to the next page/visit snapshot WITHOUT replaying `play_entry`
    /// or `translate_track` actions.
    pub fn navigate_forward(&mut self) -> Option<CatalogHistorySnapshot> {
        let next = self.history.go_forward()?;
        if let Some(visit_id) = next.visit_id {
            self.apply_snapshot_to_visit(visit_id, &next);
        }
        Some(next)
    }

    pub fn current_history(&self) -> Option<&CatalogHistorySnapshot> {
        self.history.current()
    }

    pub fn can_go_back(&self) -> bool {
        self.history.can_go_back()
    }

    pub fn can_go_forward(&self) -> bool {
        self.history.can_go_forward()
    }

    /// Clears visits and history owned by `plugin_id`.
    pub fn clear_for_plugin(&mut self, plugin_id: &str) {
        let doomed: Vec<u64> = self
            .visits
            .iter()
            .filter(|(_, v)| v.plugin_id == plugin_id)
            .map(|(&id, _)| id)
            .collect();
        for id in doomed {
            self.close_visit(id);
        }
    }

    fn apply_snapshot_to_visit(&mut self, visit_id: u64, snap: &CatalogHistorySnapshot) {
        if let Some(visit) = self.visits.get_mut(&visit_id) {
            self.active_visit_id = Some(visit_id);
            if snap.selected_entry_id.is_some() {
                visit.selected_entry_id = snap.selected_entry_id.clone();
            }
            if snap.scroll_anchor_entry_id.is_some() {
                visit.scroll_anchor_entry_id = snap.scroll_anchor_entry_id.clone();
            }
            if snap.focus_entry_id.is_some() {
                visit.focus_entry_id = snap.focus_entry_id.clone();
            }
        }
    }
}

#[derive(Clone, Debug)]
struct VisitRequest {
    id: Id,
    generation: u64,
    cursor: Option<String>,
    deadline: Instant,
}

impl CatalogVisitManager {
    fn take_request(&mut self, plugin: &str, request: Id) -> Option<(u64, VisitRequest)> {
        let v = self.visits.values_mut().find(|v| {
            v.plugin_id == plugin && v.pending.as_ref().is_some_and(|p| p.id == request)
        })?;
        let pending = v.pending.take()?;
        (pending.generation == v.page_generation && pending.cursor.as_deref() == v.next_cursor())
            .then_some((v.visit_id, pending))
    }

    pub(super) fn has_request(&self, id: Id) -> bool {
        self.visits
            .values()
            .any(|v| v.pending.as_ref().is_some_and(|p| p.id == id))
    }

    fn release_view(&mut self, id: u64) {
        if let Some(v) = self.visits.get_mut(&id)
            && let Some(view) = v.view.take()
        {
            self.retired_views.push((v.plugin_id.clone(), view));
            v.pending = None;
        }
    }
}

impl PluginController {
    fn close_retired_views(&mut self) {
        for (plugin, view) in self.catalog_visits.retired_views.drain(..) {
            let _ = self.window.close_view(&plugin, view);
        }
    }

    pub(super) fn reconcile_visit_providers(&mut self) {
        let stale: Vec<_> = self
            .catalog_visits
            .visits
            .values()
            .filter(|v| {
                v.provider_digest.is_some_and(|digest| {
                    self.plugin_identity(&v.plugin_id)
                        != Some((v.provider_installation_id.as_str(), digest))
                })
            })
            .map(|v| v.visit_id)
            .collect();
        for id in stale {
            self.catalog_visits.close_visit(id);
        }
        self.close_retired_views();
    }

    pub(crate) fn close_catalog_visits<P: crate::playback::SessionPort>(
        &mut self,
        player: &mut P,
    ) -> bool {
        let (_, stopped_opening) = self.cancel_playback_group_with_player(player);
        for id in self.catalog_visits.tab_order.clone() {
            self.catalog_visits.close_visit(id);
        }
        self.close_retired_views();
        self.pending_intents
            .retain(|intent| !matches!(intent.kind, PendingIntentKind::CatalogVisit { .. }));
        stopped_opening
    }

    pub(crate) fn browse_visit(
        &mut self,
        id: u64,
        cursor: Option<String>,
        now: Instant,
    ) -> PluginBatchOutcome {
        let mut out = PluginBatchOutcome::default();
        out.domain.workbench_region_changed = true;
        if let Err(error) = self.issue_visit(id, cursor, now, &mut out) {
            self.catalog_visits
                .record_visit_error(id, crate::i18n::error_code_label(self.locale, error));
        }
        out
    }

    fn make_room_for_catalog_view(&mut self) -> Result<(), ErrorCode> {
        // Keep room for the sidebar to open a replacement before closing
        // its old view. Never evict an outstanding request.
        if self
            .catalog_visits
            .visits
            .values()
            .filter(|v| v.view.is_some())
            .count()
            + usize::from(self.pending_group.is_some())
            >= iris_plugin_host::MAX_SOURCE_VIEWS - 2
        {
            let oldest = self
                .catalog_visits
                .visits
                .values()
                .find(|v| v.view.is_some() && v.pending.is_none())
                .ok_or(ErrorCode::Backpressure)?
                .visit_id;
            self.catalog_visits.release_view(oldest);
        }
        self.close_retired_views();
        Ok(())
    }

    fn issue_visit(
        &mut self,
        id: u64,
        mut cursor: Option<String>,
        now: Instant,
        out: &mut PluginBatchOutcome,
    ) -> Result<(), ErrorCode> {
        self.close_retired_views();
        let Some(v) = self.catalog_visits.visit(id) else {
            return Ok(());
        };
        if v.pending.is_some() || cursor.as_deref() != v.next_cursor() {
            return Ok(());
        }
        let pid = v.plugin_id.clone();
        let (installation, digest) = self.plugin_identity(&pid).ok_or(ErrorCode::StaleHandle)?;
        if self.safe_mode
            || installation != v.provider_installation_id
            || v.provider_digest.is_some_and(|d| d != digest)
        {
            return Err(ErrorCode::StaleHandle);
        }
        let target = v.browse_target()?;
        let ready = self.window.is_ready(&pid);
        if ready
            && !self
                .window
                .media_sources()
                .iter()
                .any(|(plugin, _, s)| *plugin == pid && s.id == v.source_id)
        {
            return Err(ErrorCode::StaleHandle);
        }
        let v = self
            .catalog_visits
            .visit_mut(id)
            .ok_or(ErrorCode::StaleHandle)?;
        v.provider_digest = Some(digest);
        if !ready || (cursor.is_some() && v.view.is_none()) {
            if cursor.take().is_some()
                && self.catalog_visits.on_stale_cursor_evicted(id)
                    != StaleCursorRecoveryAction::FetchInitialPage
            {
                return Err(ErrorCode::StaleHandle);
            }
            if !ready {
                let generation = self
                    .catalog_visits
                    .visit(id)
                    .ok_or(ErrorCode::StaleHandle)?
                    .page_generation;
                return self.enqueue_pending_intent_for_plugin(
                    &pid,
                    PendingIntentKind::CatalogVisit {
                        visit_id: id,
                        generation,
                    },
                    now,
                );
            }
        }
        let next = if let Some(token) = cursor.as_deref() {
            let view = self
                .catalog_visits
                .visit(id)
                .and_then(|v| v.view)
                .ok_or(ErrorCode::StaleHandle)?;
            match self.window.next_page(&pid, view, token) {
                Ok(req) => Some((view, req)),
                Err(ErrorCode::StaleHandle)
                    if self.catalog_visits.on_stale_cursor_evicted(id)
                        == StaleCursorRecoveryAction::FetchInitialPage =>
                {
                    cursor = None;
                    None
                }
                Err(err) => return Err(err),
            }
        } else {
            None
        };
        let (view, req) = if let Some(pair) = next {
            pair
        } else {
            self.catalog_visits.release_view(id);
            self.make_room_for_catalog_view()?;
            self.window.browse(&pid, target)?
        };
        let v = self
            .catalog_visits
            .visit_mut(id)
            .ok_or(ErrorCode::StaleHandle)?;
        v.view = Some(view);
        v.pending = Some(VisitRequest {
            id: req,
            generation: v.page_generation,
            cursor,
            deadline: now + SOURCE_TIMEOUT,
        });
        out.effects.push(PluginSideEffect::ScheduleBrowseTimeout {
            plugin_id: pid,
            request_id: req,
            timeout: SOURCE_TIMEOUT,
        });
        Ok(())
    }

    pub(super) fn accept_visit_page(
        &mut self,
        installed: &iris_plugin_host::Installed,
        request: Id,
        page: &AcceptedPage,
        now: Instant,
    ) -> Option<PluginBatchOutcome> {
        let (id, pending) = self
            .catalog_visits
            .take_request(&installed.plugin_id, request)?;
        let v = self.catalog_visits.visit(id)?;
        let mut out = PluginBatchOutcome::default();
        out.domain.workbench_region_changed = true;
        if v.view != Some(page.view)
            || v.provider_installation_id != installed.installation_id
            || v.provider_digest != Some(installed.digest)
            || page.page.source_id != v.source_id
            || page.append != pending.cursor.is_some()
            || now >= pending.deadline
        {
            self.catalog_visits.record_visit_error(
                id,
                self.locale
                    .pick("目录请求已失效", "Catalog request expired"),
            );
            return Some(out);
        }
        // The host validates the folder and lets providers canonicalize a root.
        if !page.append {
            let visit = self.catalog_visits.visit_mut(id)?;
            visit.folder_id.clone_from(&page.page.folder_id);
            visit.revision.clone_from(&page.page.revision);
            visit.filters.clone_from(&page.page.filters);
            visit.siblings.clone_from(&page.page.siblings);
            if let Some(folder) = &mut visit.folder
                && let Some(updated) = visit.siblings.iter().find(|row| row.id == folder.entry.id)
            {
                folder.entry.clone_from(updated);
                visit.tab_label.clone_from(&updated.name);
            }
        }
        let result = self.catalog_visits.apply_page(
            id,
            pending.generation,
            pending.cursor.as_deref(),
            page.page.entries.clone(),
            page.page.next_page.clone(),
        );
        if let PageApplyOutcome::Applied { added_entries, .. } = result {
            if added_entries > 0 || !page.page.siblings.is_empty() || !page.page.filters.is_empty()
            {
                self.catalog_visits
                    .visit_mut(id)?
                    .page_leases
                    .push(page.lease.clone());
            }
            if let StaleCursorRecoveryAction::FetchFollowUpPage { cursor } =
                self.catalog_visits.next_stale_requery_action(id)
            {
                out.merge(self.browse_visit(id, Some(cursor), now));
            } else if page.page.next_page.is_none() {
                self.catalog_visits.release_view(id);
                self.close_retired_views();
            }
        }
        Some(out)
    }

    pub(super) fn visit_error(
        &mut self,
        pid: &str,
        request: Id,
        error: &SourceError,
    ) -> Option<PluginBatchOutcome> {
        if self
            .pending_group
            .as_ref()
            .is_some_and(|g| g.matches(pid, request))
        {
            self.cancel_pre_open_playback_group();
            return Some(self.playback_group_error(&error.message));
        }
        let (id, pending) = self.catalog_visits.take_request(pid, request)?;
        if is_stale_cursor_error(pending.cursor.is_some(), error.kind)
            && self.catalog_visits.on_stale_cursor_evicted(id)
                == StaleCursorRecoveryAction::FetchInitialPage
        {
            return Some(self.browse_visit(id, None, Instant::now()));
        }
        self.catalog_visits
            .record_visit_error(id, error.message.clone());
        let mut out = PluginBatchOutcome::default();
        out.domain.workbench_region_changed = true;
        Some(out)
    }
}

#[inline]
fn is_stale_cursor_error(pagination: bool, kind: iris_api::SourceErrorKind) -> bool {
    pagination
        && matches!(
            kind,
            iris_api::SourceErrorKind::NotFound | iris_api::SourceErrorKind::Config
        )
}

#[cfg(test)]
mod tests {
    #[test]
    fn stale_cursor_recovery_uses_structured_error_kind_only() {
        use iris_api::SourceErrorKind;

        assert!(is_stale_cursor_error(true, SourceErrorKind::NotFound));
        assert!(is_stale_cursor_error(true, SourceErrorKind::Config));
        // Non-pagination errors never trigger stale-cursor pagination recovery.
        assert!(!is_stale_cursor_error(false, SourceErrorKind::NotFound));
        assert!(!is_stale_cursor_error(false, SourceErrorKind::Config));
        // Auth/Network errors never trigger stale-cursor requery regardless of text.
        assert!(!is_stale_cursor_error(true, SourceErrorKind::Auth));
        assert!(!is_stale_cursor_error(true, SourceErrorKind::Network));
    }

    use super::*;
    use iris_api::SourceEntryKind;

    fn sample_entry(id: &str, name: &str) -> SourceEntry {
        SourceEntry {
            playback_id: None,
            details: None,
            id: id.to_owned(),
            name: name.to_owned(),
            kind: SourceEntryKind::Video,
            size: None,
            modified_secs: None,
            duration: Some(120.0),
            subtitle: None,
            variants: Vec::new(),
            thumbnail: None,
            badge: None,
            description: None,
            watched_ratio: None,
            actions: Vec::new(),
            playable_folder: false,
        }
    }

    #[test]
    fn refresh_retires_pending_pages_without_losing_the_episode_anchor() {
        let mut visits = CatalogVisitManager::new();
        let id = visits.open_visit(NewCatalogVisit {
            plugin_id: "video".into(),
            source_id: "shows".into(),
            folder_id: Some("season".into()),
            ..Default::default()
        });
        let other = visits.open_visit(NewCatalogVisit::default());
        let v = visits.visit_mut(id).unwrap();
        let generation = v.page_generation();
        v.episode_segment = Some(3);
        v.jump = Some(398);
        v.view = Some(Id(42));
        v.pending = Some(VisitRequest {
            id: Id(43),
            generation,
            cursor: Some("next".into()),
            deadline: Instant::now() + SOURCE_TIMEOUT,
        });
        assert!(visits.prepare_refresh(id));
        assert!(visits.take_request("video", Id(43)).is_none());
        assert_eq!(visits.retired_views, vec![("video".to_string(), Id(42))]);
        assert_eq!(visits.active_visit_id(), Some(other));
        assert_eq!(
            visits.apply_page(id, generation, None, vec![], None),
            PageApplyOutcome::StaleGeneration
        );
        let v = visits.visit(id).unwrap();
        assert!(!v.loading());
        assert_eq!((v.episode_segment, v.jump), (Some(3), Some(398)));
    }

    #[test]
    fn three_filter_clicks_from_one_frame_use_the_latest_visit_and_live_options() {
        let mut visits = CatalogVisitManager::new();
        let origin = NewCatalogVisit {
            source_id: "audio".into(),
            query: Some("1".into()),
            ..Default::default()
        };
        let mut id = visits.open_visit(origin.clone());
        visits
            .visit_mut(id)
            .unwrap()
            .filters
            .push(iris_api::v2::source::SourceFilter {
                id: "length".into(),
                label: "Length".into(),
                selected: None,
                required: false,
                options: ["short", "all", "long"]
                    .map(|v| iris_api::SelectOption {
                        value: v.into(),
                        label: v.into(),
                    })
                    .into(),
            });
        for value in ["short", "all", "long"] {
            let next = visits
                .visit(id)
                .unwrap()
                .filter_request(&origin, "length", value)
                .unwrap();
            let old = id;
            id = visits.open_refinement(old, next);
            visits.close_visit(old);
        }
        let v = visits.visit_mut(id).unwrap();
        assert_eq!(v.filter["length"], "long");
        assert!(
            v.filter_request(&origin, "length", "long")
                .unwrap()
                .filter
                .is_empty()
        );
        v.filters[0].required = true;
        assert!(v.filter_request(&origin, "length", "long").is_none());
        v.filters[0].options.remove(0);
        assert!(v.filter_request(&origin, "length", "short").is_none());
        v.query = None;
        assert!(v.filter_request(&origin, "length", "all").is_none());
    }

    #[test]
    fn refining_a_catalog_keeps_old_content_but_never_accepts_an_old_reply() {
        let mut visits = CatalogVisitManager::new();
        let spec = NewCatalogVisit {
            source_id: "audio".into(),
            ..Default::default()
        };
        let root = visits.open_visit(spec.clone());
        let gen0 = visits.visit(root).unwrap().page_generation();
        visits.apply_page(root, gen0, None, vec![sample_entry("first", "First")], None);
        let search = visits.open_refinement(
            root,
            NewCatalogVisit {
                query: Some("Second".into()),
                ..spec.clone()
            },
        );
        let latest = visits.open_refinement(
            search,
            NewCatalogVisit {
                query: Some("Third".into()),
                ..spec
            },
        );
        assert_eq!(visits.visit(latest).unwrap().entries[0].entry.id, "first");
        for (id, key) in [(latest, "third"), (search, "second")] {
            let generation = visits.visit(id).unwrap().page_generation();
            visits.apply_page(id, generation, None, vec![sample_entry(key, key)], None);
        }
        assert_eq!(visits.visit(root).unwrap().entries[0].entry.id, "first");
        assert_eq!(visits.visit(latest).unwrap().entries[0].entry.id, "third");
    }

    #[test]
    fn independent_movie_and_music_tabs_do_not_cross_contaminate() {
        let mut mgr = CatalogVisitManager::new();
        let movies = mgr.open_visit(NewCatalogVisit {
            tab_label: "电影".into(),
            provider_installation_id: "inst-webdav-1".into(),
            plugin_id: "iris.webdav".into(),
            source_id: "nas-home".into(),
            folder_id: Some("/Movies".into()),
            query: Some("sci-fi".into()),
            filter: BTreeMap::from([("year".into(), "2024".into())]),
            sort: Some("date_desc".into()),
        });
        let music = mgr.open_visit(NewCatalogVisit {
            tab_label: "音乐".into(),
            provider_installation_id: "inst-webdav-1".into(),
            plugin_id: "iris.webdav".into(),
            source_id: "nas-home".into(),
            folder_id: Some("/Music".into()),
            query: Some("jazz".into()),
            filter: BTreeMap::from([("format".into(), "flac".into())]),
            sort: Some("name_asc".into()),
        });

        let movies_gen = mgr.visit(movies).unwrap().page_generation();
        let music_gen = mgr.visit(music).unwrap().page_generation();
        assert_eq!(mgr.active_visit_id(), Some(music));
        assert_eq!(
            mgr.apply_page(
                movies,
                movies_gen,
                None,
                vec![sample_entry("m-1", "Dune.mkv")],
                Some("cur-m2".into()),
            ),
            PageApplyOutcome::Applied {
                added_entries: 1,
                total_entries: 1,
                has_more: true,
                stale_requery_paused_for_user: false,
            }
        );
        assert_eq!(
            mgr.apply_page(
                music,
                music_gen,
                None,
                vec![sample_entry("a-1", "KindOfBlue.flac")],
                None,
            ),
            PageApplyOutcome::Applied {
                added_entries: 1,
                total_entries: 1,
                has_more: false,
                stale_requery_paused_for_user: false,
            }
        );

        let movie_key = CatalogEntryKey::new("inst-webdav-1", "nas-home", "m-1");
        let music_key = CatalogEntryKey::new("inst-webdav-1", "nas-home", "a-1");
        assert!(mgr.set_visit_focus(movies, Some(movie_key.clone()), None, None));
        assert!(mgr.set_visit_focus(music, None, None, Some(music_key.clone())));

        let mv = mgr.visit(movies).unwrap();
        let mu = mgr.visit(music).unwrap();
        assert_eq!(mv.tab_label, "电影");
        assert_eq!(mv.folder_id.as_deref(), Some("/Movies"));
        assert_eq!(mv.query.as_deref(), Some("sci-fi"));
        assert_eq!(mv.next_cursor(), Some("cur-m2"));
        assert_eq!(mv.selected_entry_id, Some(movie_key));
        assert_eq!(mv.focus_entry_id, None);
        assert_eq!(mv.entries.len(), 1);

        assert_eq!(mu.tab_label, "音乐");
        assert_eq!(mu.folder_id.as_deref(), Some("/Music"));
        assert_eq!(mu.query.as_deref(), Some("jazz"));
        assert_eq!(mu.next_cursor(), None);
        assert!(mu.is_exhausted());
        assert_eq!(mu.selected_entry_id, None);
        assert_eq!(mu.focus_entry_id, Some(music_key));
        assert_eq!(mu.entries.len(), 1);
    }

    #[test]
    fn ten_thousand_item_virtualization_and_six_to_three_column_reflow_focus_recovery() {
        let mut mgr = CatalogVisitManager::new();
        let visit_id = mgr.open_visit(NewCatalogVisit {
            tab_label: "Library".into(),
            provider_installation_id: "inst-nas".into(),
            plugin_id: "iris.webdav".into(),
            source_id: "nas".into(),
            ..Default::default()
        });
        let entries: Vec<SourceEntry> = (0..10_000)
            .map(|i| sample_entry(&format!("item-{i:05}"), &format!("Movie {i:05}")))
            .collect();
        let page_gen = mgr.visit(visit_id).unwrap().page_generation();
        assert_eq!(
            mgr.apply_page(visit_id, page_gen, None, entries, None),
            PageApplyOutcome::Applied {
                added_entries: 10_000,
                total_entries: 10_000,
                has_more: false,
                stale_requery_paused_for_user: false,
            }
        );

        let focused = CatalogEntryKey::new("inst-nas", "nas", "item-04321");
        assert!(mgr.set_visit_focus(visit_id, None, None, Some(focused.clone())));

        let visit = mgr.visit(visit_id).unwrap();
        // Wide viewport: 6 columns (6 * 180 + 5 * 16 = 1160px).
        let wide = visit.compute_grid_window(1160.0, 180.0, 16.0, 4, 1, 0, true);
        assert_eq!(wide.metrics.columns, 6);
        assert_eq!(wide.focused_index, Some(4321));
        assert_eq!(wide.focused_row_col, Some((4321 / 6, 4321 % 6)));
        assert!(wide.visible_range.0 <= 4321 && 4321 < wide.visible_range.1);
        assert!(
            wide.visible_range.1 - wide.visible_range.0 <= 48,
            "virtualized slice must stay bounded far below 10,000 items"
        );

        // Reflow narrower viewport to 3 columns (3 * 180 + 2 * 16 = 572px):
        // focus MUST be recovered by exact 3-part CatalogEntryKey and stay visible.
        let narrow =
            visit.compute_grid_window(572.0, 180.0, 16.0, 4, 1, wide.first_visible_row, true);
        assert_eq!(narrow.metrics.columns, 3);
        assert_eq!(narrow.focused_index, Some(4321));
        assert_eq!(narrow.focused_row_col, Some((4321 / 3, 4321 % 3)));
        assert!(narrow.visible_range.0 <= 4321 && 4321 < narrow.visible_range.1);
        assert_eq!(visit.entries[4321].key, focused);
    }

    #[test]
    fn strict_three_part_provenance_isolates_identical_entry_ids_across_sources() {
        let mut mgr = CatalogVisitManager::new();
        let tab_a = mgr.open_visit(NewCatalogVisit {
            tab_label: "NAS A".into(),
            provider_installation_id: "inst-a".into(),
            plugin_id: "vendor.nas".into(),
            source_id: "shared".into(),
            ..Default::default()
        });
        let tab_b = mgr.open_visit(NewCatalogVisit {
            tab_label: "NAS B".into(),
            provider_installation_id: "inst-b".into(),
            plugin_id: "vendor.nas".into(),
            source_id: "shared".into(),
            ..Default::default()
        });

        let gen_a = mgr.visit(tab_a).unwrap().page_generation();
        let gen_b = mgr.visit(tab_b).unwrap().page_generation();
        let _ = mgr.apply_page(
            tab_a,
            gen_a,
            None,
            vec![sample_entry("ep-01", "Source A Ep 1")],
            None,
        );
        let _ = mgr.apply_page(
            tab_b,
            gen_b,
            None,
            vec![sample_entry("ep-01", "Source B Ep 1")],
            None,
        );

        let key_a = CatalogEntryKey::new("inst-a", "shared", "ep-01");
        let key_b = CatalogEntryKey::new("inst-b", "shared", "ep-01");
        assert_ne!(key_a, key_b);
        assert_eq!(
            mgr.visit(tab_a)
                .unwrap()
                .find_entry(&key_a)
                .unwrap()
                .entry
                .name,
            "Source A Ep 1"
        );
        assert!(mgr.visit(tab_a).unwrap().find_entry(&key_b).is_none());
        assert_eq!(
            mgr.visit(tab_b)
                .unwrap()
                .find_entry(&key_b)
                .unwrap()
                .entry
                .name,
            "Source B Ep 1"
        );
        assert!(mgr.visit(tab_b).unwrap().find_entry(&key_a).is_none());
        assert_eq!(mgr.page_visit(None).unwrap().visit_id, tab_b);
        let page = mgr.page_visit(Some(tab_a)).unwrap();
        assert_eq!(page.provider_installation_id, "inst-a");
        assert_eq!(page.find_entry(&key_a).unwrap().entry.name, "Source A Ep 1");
        assert!(mgr.close_visit(tab_a));
        assert!(mgr.page_visit(Some(tab_a)).is_none());
        assert_eq!(mgr.page_visit(None).unwrap().visit_id, tab_b);
    }

    #[test]
    fn opaque_cursors_keep_whitespace_and_recovery_cannot_restart_itself() {
        let mut mgr = CatalogVisitManager::new();
        let id = mgr.open_visit(NewCatalogVisit::default());
        let first = mgr.visit(id).unwrap().page_generation();
        mgr.apply_page(id, first, None, vec![], Some(" p ".into()));
        assert_eq!(mgr.visit(id).unwrap().next_cursor(), Some(" p "));
        assert_eq!(
            mgr.apply_page(id, first, Some("p"), vec![], None),
            PageApplyOutcome::StaleGeneration
        );
        assert!(matches!(
            mgr.apply_page(id, first, Some(" p "), vec![], Some("p".into())),
            PageApplyOutcome::Applied { .. }
        ));
        assert_eq!(
            mgr.on_stale_cursor_evicted(id),
            StaleCursorRecoveryAction::FetchInitialPage
        );
        let generation = mgr.visit(id).unwrap().page_generation();
        mgr.apply_page(id, generation, None, vec![], Some(" ".into()));
        assert_eq!(
            mgr.next_stale_requery_action(id),
            StaleCursorRecoveryAction::FetchFollowUpPage { cursor: " ".into() }
        );
        assert_eq!(
            mgr.on_stale_cursor_evicted(id),
            StaleCursorRecoveryAction::Complete
        );
        let v = mgr.visit(id).unwrap();
        assert_eq!(v.page_generation(), generation);
        assert_eq!(v.stale_requery_pages_used(), 1);
    }

    #[test]
    fn non_advancing_and_duplicate_cursors_stop_pagination_and_surface_retry() {
        let mut mgr = CatalogVisitManager::new();
        let vid = mgr.open_visit(NewCatalogVisit {
            tab_label: "Movies".into(),
            provider_installation_id: "inst-1".into(),
            plugin_id: "vendor.src".into(),
            source_id: "s1".into(),
            ..Default::default()
        });

        // Initial page -> cursor "p2"
        let gen1 = mgr.visit(vid).unwrap().page_generation();
        assert!(matches!(
            mgr.apply_page(
                vid,
                gen1,
                None,
                vec![sample_entry("e1", "E1")],
                Some("p2".into())
            ),
            PageApplyOutcome::Applied { .. }
        ));
        // Non-advancing cursor: requested "p2", plugin returned "p2" again -> stops with Retry error!
        assert_eq!(
            mgr.apply_page(
                vid,
                gen1,
                Some("p2"),
                vec![sample_entry("e2", "E2")],
                Some("p2".into()),
            ),
            PageApplyOutcome::StoppedWithError(CatalogPaginationError::NonAdvancingCursor {
                cursor: "p2".into(),
            })
        );
        assert!(mgr.visit(vid).unwrap().error().is_some());
        assert_eq!(mgr.visit(vid).unwrap().next_cursor(), None);

        // Retry resets error and cursor history cleanly and bumps page_generation.
        assert!(mgr.retry_visit(vid));
        let gen2 = mgr.visit(vid).unwrap().page_generation();
        assert_ne!(gen2, gen1);
        assert!(mgr.visit(vid).unwrap().error().is_none());

        // Late response from pre-retry generation is rejected as StaleGeneration.
        assert_eq!(
            mgr.apply_page(vid, gen1, None, vec![sample_entry("stale", "Stale")], None),
            PageApplyOutcome::StaleGeneration
        );

        // Page 1 -> "p2", Page 2 ("p2") -> "p3", Page 3 ("p3") -> "p2" (duplicate cycle!).
        let _ = mgr.apply_page(
            vid,
            gen2,
            None,
            vec![sample_entry("e1", "E1")],
            Some("p2".into()),
        );
        let delivered = mgr.visit(vid).unwrap().page_generation();
        assert_ne!(delivered, gen2);
        let _ = mgr.apply_page(
            vid,
            delivered,
            Some("p2"),
            vec![sample_entry("e2", "E2")],
            Some("p3".into()),
        );
        assert_eq!(
            mgr.apply_page(
                vid,
                delivered,
                Some("p3"),
                vec![sample_entry("e3", "E3")],
                Some("p2".into()),
            ),
            PageApplyOutcome::StoppedWithError(CatalogPaginationError::DuplicateCursor {
                cursor: "p2".into(),
            })
        );
    }

    #[test]
    fn bounded_two_page_stale_cursor_requery_pauses_with_load_more_prompt() {
        let mut mgr = CatalogVisitManager::new();
        let vid = mgr.open_visit(NewCatalogVisit {
            tab_label: "NAS".into(),
            provider_installation_id: "inst-webdav".into(),
            plugin_id: "iris.webdav".into(),
            source_id: "nas".into(),
            ..Default::default()
        });
        let gen1 = mgr.visit(vid).unwrap().page_generation();
        let _ = mgr.apply_page(
            vid,
            gen1,
            None,
            vec![sample_entry("e1", "E1")],
            Some("evicted-cursor".into()),
        );

        // Returning to tab after single-folder provider evicted cursor:
        assert_eq!(
            mgr.on_stale_cursor_evicted(vid),
            StaleCursorRecoveryAction::FetchInitialPage
        );
        let gen2 = mgr.visit(vid).unwrap().page_generation();
        assert_ne!(gen2, gen1);
        // Late response from evicted generation cannot mutate recovery state.
        assert_eq!(
            mgr.apply_page(
                vid,
                gen1,
                Some("evicted-cursor"),
                vec![sample_entry("late", "Late")],
                Some("late-next".into()),
            ),
            PageApplyOutcome::StaleGeneration
        );
        // Recovery Page 1 (initial):
        assert_eq!(
            mgr.apply_page(
                vid,
                gen2,
                None,
                vec![sample_entry("e1", "E1"), sample_entry("e2", "E2")],
                Some("fresh-p2".into()),
            ),
            PageApplyOutcome::Applied {
                added_entries: 2,
                total_entries: 2,
                has_more: true,
                stale_requery_paused_for_user: false,
            }
        );
        assert_eq!(
            mgr.next_stale_requery_action(vid),
            StaleCursorRecoveryAction::FetchFollowUpPage {
                cursor: "fresh-p2".into(),
            }
        );
        // Recovery Page 2 (hits MAX_STALE_REQUERY_PAGES = 2): MUST stop auto-fetching and prompt "继续加载"!
        let delivered = mgr.visit(vid).unwrap().page_generation();
        assert_ne!(delivered, gen2);
        assert_eq!(
            mgr.apply_page(
                vid,
                delivered,
                Some("fresh-p2"),
                vec![sample_entry("e3", "E3"), sample_entry("e4", "E4")],
                Some("fresh-p3".into()),
            ),
            PageApplyOutcome::Applied {
                added_entries: 2,
                total_entries: 4,
                has_more: true,
                stale_requery_paused_for_user: true,
            }
        );
        let visit = mgr.visit(vid).unwrap();
        assert_eq!(visit.stale_requery_pages_used(), MAX_STALE_REQUERY_PAGES);
        assert!(visit.should_show_load_more_prompt());
        assert!(!visit.is_stale_requery_in_progress());
        assert_eq!(
            mgr.next_stale_requery_action(vid),
            StaleCursorRecoveryAction::ShowLoadMorePrompt {
                next_cursor: Some("fresh-p3".into()),
            }
        );
    }

    #[test]
    fn source_failure_hides_stale_load_more_prompt_clears_cursor_and_stops_requery() {
        let mut mgr = CatalogVisitManager::new();
        let vid = mgr.open_visit(NewCatalogVisit {
            tab_label: "NAS".into(),
            provider_installation_id: "inst-webdav".into(),
            plugin_id: "iris.webdav".into(),
            source_id: "nas".into(),
            ..Default::default()
        });
        let gen1 = mgr.visit(vid).unwrap().page_generation();
        let _ = mgr.apply_page(
            vid,
            gen1,
            None,
            vec![sample_entry("e1", "E1")],
            Some("next".into()),
        );
        mgr.on_stale_cursor_evicted(vid);
        let gen2 = mgr.visit(vid).unwrap().page_generation();
        let _ = mgr.apply_page(
            vid,
            gen2,
            None,
            vec![sample_entry("e1", "E1")],
            Some("fresh".into()),
        );
        let _ = mgr.apply_page(
            vid,
            mgr.visit(vid).unwrap().page_generation(),
            Some("fresh"),
            vec![sample_entry("e2", "E2")],
            Some("fresh-2".into()),
        );
        assert!(mgr.visit(vid).unwrap().should_show_load_more_prompt());

        assert!(mgr.record_visit_error(vid, "network unavailable"));
        let visit = mgr.visit(vid).unwrap();
        assert!(matches!(
            visit.error(),
            Some(CatalogPaginationError::SourceFailed(message)) if message == "network unavailable"
        ));
        assert_eq!(visit.next_cursor(), None);
        assert!(!visit.should_show_load_more_prompt());
        assert_eq!(
            mgr.next_stale_requery_action(vid),
            StaleCursorRecoveryAction::Complete
        );
    }

    #[test]
    fn history_restores_directory_and_selection() {
        let mut mgr = CatalogVisitManager::new();
        let key = CatalogEntryKey::new("inst-1", "movies", "ep-1");
        let vid2 = mgr.open_visit(NewCatalogVisit {
            tab_label: "Movies".into(),
            provider_installation_id: "inst-1".into(),
            plugin_id: "vendor.src".into(),
            source_id: "movies".into(),
            ..Default::default()
        });
        let catalog_snap = CatalogHistorySnapshot {
            page_id: "catalog".into(),
            visit_id: Some(vid2),
            selected_entry_id: Some(key.clone()),
            scroll_anchor_entry_id: Some(key.clone()),
            focus_entry_id: Some(key.clone()),
        };
        let detail_snap = CatalogHistorySnapshot {
            page_id: "detail".into(),
            visit_id: Some(vid2),
            selected_entry_id: Some(key.clone()),
            scroll_anchor_entry_id: None,
            focus_entry_id: Some(key),
        };
        mgr.navigate_to(catalog_snap.clone());
        mgr.navigate_to(detail_snap.clone());
        assert!(mgr.can_go_back());
        assert_eq!(mgr.navigate_back(), Some(catalog_snap));
        assert!(mgr.can_go_forward());
        assert_eq!(mgr.navigate_forward(), Some(detail_snap));
    }

    #[test]
    fn catalog_visit_10k_paginated_entries_o1_lookup_and_provenance_isolation() {
        let spec = NewCatalogVisit {
            tab_label: "Big Feed".into(),
            provider_installation_id: "inst-10k".into(),
            plugin_id: "vendor.big".into(),
            source_id: "feed".into(),
            ..Default::default()
        };
        let mut mgr = CatalogVisitManager::new();
        let vid = mgr.open_visit(spec.clone());

        // Paginate 50 pages × 200 entries = 10,000 entries with duplicate overlaps.
        for page_ix in 0..50usize {
            let page_gen = mgr.visit(vid).unwrap().page_generation();
            let req = (page_ix > 0).then(|| format!("c-{page_ix}"));
            let next = (page_ix + 1 < 50).then(|| format!("c-{}", page_ix + 1));
            let mut batch: Vec<SourceEntry> = (0..200)
                .map(|j| {
                    let id_num = page_ix * 200 + j;
                    sample_entry(&format!("ep-{id_num}"), &format!("Episode {id_num}"))
                })
                .collect();
            if page_ix > 0 {
                // Inject a duplicate from the previous page to exercise O(1) `entry_index` dedup.
                let dup_num = (page_ix - 1) * 200 + 7;
                batch.push(sample_entry(&format!("ep-{dup_num}"), "Duplicate"));
            }
            assert!(matches!(
                mgr.apply_page(vid, page_gen, req.as_deref(), batch, next),
                PageApplyOutcome::Applied {
                    added_entries: 200,
                    ..
                }
            ));
        }

        let anchor = CatalogEntryKey::new("inst-10k", "feed", "ep-5000");
        mgr.visit_mut(vid).unwrap().focus_entry_id = Some(anchor.clone());

        let visit = mgr.visit(vid).unwrap();
        assert_eq!(visit.entries.len(), 10_000);
        assert!(visit.is_exhausted());

        // 1,000 O(1) `find_entry` / `entry_index` / `compute_grid_window` queries + provenance checks.
        for k in 0..1_000usize {
            let slot = (k * 9 + 3) % 10_000;
            let entry_id = format!("ep-{slot}");
            let valid_key = CatalogEntryKey::new("inst-10k", "feed", &entry_id);
            assert_eq!(visit.entry_index(&valid_key), Some(slot));
            assert_eq!(
                visit.find_entry(&valid_key).map(|e| e.entry.id.as_str()),
                Some(entry_id.as_str())
            );
            let wrong_inst = CatalogEntryKey::new("inst-other", "feed", &entry_id);
            let wrong_src = CatalogEntryKey::new("inst-10k", "other", &entry_id);
            assert_eq!(visit.entry_index(&wrong_inst), None);
            assert_eq!(visit.entry_index(&wrong_src), None);
        }

        let win = visit.compute_grid_window(1000.0, 180.0, 12.0, 4, 2, 0, true);
        assert_eq!(win.focused_index, Some(5_000));

        // Refinement clones `entry_index` intact; fresh initial page resets `entry_index`.
        let mut refine_spec = spec;
        refine_spec.query = Some("ep".into());
        let refined = mgr.open_refinement(vid, refine_spec);
        assert_eq!(
            mgr.visit(refined).unwrap().entry_index(&anchor),
            Some(5_000)
        );

        let reset_gen = mgr.visit(vid).unwrap().page_generation();
        assert!(matches!(
            mgr.apply_page(
                vid,
                reset_gen,
                None,
                vec![sample_entry("fresh-0", "Fresh")],
                None,
            ),
            PageApplyOutcome::Applied {
                added_entries: 1,
                total_entries: 1,
                ..
            }
        ));
        let after_reset = mgr.visit(vid).unwrap();
        assert_eq!(after_reset.entry_index(&anchor), None);
        assert_eq!(
            after_reset.entry_index(&CatalogEntryKey::new("inst-10k", "feed", "fresh-0")),
            Some(0)
        );
    }
}
