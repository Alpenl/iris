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

use std::collections::{BTreeMap, BTreeSet};
use std::time::Instant;

use iris_api::GridMetrics;
use iris_api::v2::source::SourceEntry;

/// Strict upper bound on automatic pages fetched during stale-cursor recovery
/// (1 initial page + 1 follow-up page) before prompting the user with "继续加载".
pub const MAX_STALE_REQUERY_PAGES: u8 = 2;

/// Maximum number of concurrent catalog visits retained per window.
pub const MAX_CATALOG_VISITS_PER_WINDOW: usize = 32;

/// Maximum number of navigation history snapshots retained per window.
pub const MAX_CATALOG_HISTORY_ENTRIES: usize = 64;

/// Strict 3-part provenance key for every remote catalog entry.
/// Identical `entry_id` values across distinct installations or sources NEVER collide.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CatalogEntryKey {
    pub provider_installation_id: String,
    pub source_id: String,
    pub entry_id: String,
}

impl CatalogEntryKey {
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

/// Single-flight gate outcome for `play_entry` clicks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlayEntryGate {
    /// First in-flight submission for this entry; caller may initiate playback.
    Submit { generation: u64 },
    /// Rapid duplicate click on an already in-flight entry; suppress duplicate submit.
    SuppressedDuplicate,
}

/// In-flight `play_entry` guard entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InFlightPlayEntry {
    pub key: CatalogEntryKey,
    pub generation: u64,
    pub submitted_at: Instant,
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
    pub next_cursor: Option<String>,
    pub stale_requery_pages_used: u8,
    pub exhausted: bool,
    pub error: Option<CatalogPaginationError>,
    seen_cursors: BTreeSet<String>,
    stale_requery_active: bool,
    load_more_prompt_visible: bool,
}

impl CatalogVisit {
    /// Returns `true` when bounded stale-cursor recovery stopped auto-fetching and
    /// the UI should show an explicit "继续加载" (`Load more`) control.
    pub const fn should_show_load_more_prompt(&self) -> bool {
        self.load_more_prompt_visible && !self.exhausted && self.next_cursor.is_some()
    }

    /// Returns `true` when stale-cursor automatic recovery is currently active and
    /// has remaining page budget (`stale_requery_pages_used < MAX_STALE_REQUERY_PAGES`).
    pub const fn is_stale_requery_in_progress(&self) -> bool {
        self.stale_requery_active && self.stale_requery_pages_used < MAX_STALE_REQUERY_PAGES
    }

    /// Looks up an entry by strict provenance key `(provider_installation_id, source_id, entry_id)`.
    pub fn find_entry(&self, key: &CatalogEntryKey) -> Option<&CatalogVisitEntry> {
        self.entries.iter().find(|item| &item.key == key)
    }

    /// Returns the index of `key` in `self.entries`, if present.
    pub fn entry_index(&self, key: &CatalogEntryKey) -> Option<usize> {
        self.entries.iter().position(|item| &item.key == key)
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
/// recovery, single-flight `play_entry` deduplication, and side-effect-free
/// Back/Forward navigation history.
#[derive(Clone, Debug, Default)]
pub struct CatalogVisitManager {
    next_visit_id: u64,
    visits: BTreeMap<u64, CatalogVisit>,
    tab_order: Vec<u64>,
    active_visit_id: Option<u64>,
    back_stack: Vec<CatalogHistorySnapshot>,
    forward_stack: Vec<CatalogHistorySnapshot>,
    current_history: Option<CatalogHistorySnapshot>,
    next_play_generation: u64,
    in_flight_play: Option<InFlightPlayEntry>,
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
            next_cursor: None,
            stale_requery_pages_used: 0,
            exhausted: false,
            error: None,
            seen_cursors: BTreeSet::new(),
            stale_requery_active: false,
            load_more_prompt_visible: false,
        };
        self.visits.insert(visit_id, visit);
        self.tab_order.push(visit_id);
        self.active_visit_id = Some(visit_id);
        visit_id
    }

    /// Closes a visit/tab, moving focus to an adjacent tab if it was active and
    /// pruning dangling history entries targeting the closed visit.
    pub fn close_visit(&mut self, visit_id: u64) -> bool {
        if self.visits.remove(&visit_id).is_none() {
            return false;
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
        self.back_stack.retain(|s| s.visit_id != Some(visit_id));
        self.forward_stack.retain(|s| s.visit_id != Some(visit_id));
        if self
            .current_history
            .as_ref()
            .is_some_and(|s| s.visit_id == Some(visit_id))
        {
            self.current_history = None;
        }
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

    /// Applies an incoming page to `visit_id`, enforcing strict 3-part entry provenance,
    /// non-advancing / duplicate cursor guards, and bounded stale-cursor re-query limits.
    pub fn apply_page(
        &mut self,
        visit_id: u64,
        request_cursor: Option<&str>,
        new_entries: Vec<SourceEntry>,
        next_cursor: Option<String>,
    ) -> PageApplyOutcome {
        let Some(visit) = self.visits.get_mut(&visit_id) else {
            return PageApplyOutcome::UnknownVisit;
        };
        let normalized_next = next_cursor.and_then(|c| {
            let trimmed = c.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_owned())
        });

        match request_cursor {
            None => {
                visit.entries.clear();
                visit.seen_cursors.clear();
                visit.error = None;
                visit.exhausted = false;
                visit.load_more_prompt_visible = false;
                if visit.stale_requery_active {
                    visit.stale_requery_pages_used = 1;
                } else {
                    visit.stale_requery_pages_used = 0;
                }
            }
            Some(req_cursor) => {
                let req_trimmed = req_cursor.trim();
                if normalized_next.as_deref() == Some(req_trimmed) {
                    let err = CatalogPaginationError::NonAdvancingCursor {
                        cursor: req_trimmed.to_owned(),
                    };
                    visit.error = Some(err.clone());
                    visit.next_cursor = None;
                    visit.stale_requery_active = false;
                    visit.load_more_prompt_visible = false;
                    return PageApplyOutcome::StoppedWithError(err);
                }
                if let Some(next) = normalized_next.as_deref()
                    && visit.seen_cursors.contains(next)
                {
                    let err = CatalogPaginationError::DuplicateCursor {
                        cursor: next.to_owned(),
                    };
                    visit.error = Some(err.clone());
                    visit.next_cursor = None;
                    visit.stale_requery_active = false;
                    visit.load_more_prompt_visible = false;
                    return PageApplyOutcome::StoppedWithError(err);
                }
                if !req_trimmed.is_empty() {
                    visit.seen_cursors.insert(req_trimmed.to_owned());
                }
                visit.error = None;
                if visit.stale_requery_active {
                    visit.stale_requery_pages_used =
                        visit.stale_requery_pages_used.saturating_add(1);
                }
            }
        }

        let existing_keys: BTreeSet<CatalogEntryKey> =
            visit.entries.iter().map(|e| e.key.clone()).collect();
        let mut seen_keys = existing_keys;
        let mut added_entries = 0usize;
        for entry in new_entries {
            let key = CatalogEntryKey {
                provider_installation_id: visit.provider_installation_id.clone(),
                source_id: visit.source_id.clone(),
                entry_id: entry.id.clone(),
            };
            if seen_keys.insert(key.clone()) {
                visit.entries.push(CatalogVisitEntry { key, entry });
                added_entries += 1;
            }
        }

        visit.next_cursor = normalized_next;
        visit.exhausted = visit.next_cursor.is_none();

        let mut stale_requery_paused_for_user = false;
        if visit.stale_requery_active {
            if visit.exhausted {
                visit.stale_requery_active = false;
                visit.load_more_prompt_visible = false;
            } else if visit.stale_requery_pages_used >= MAX_STALE_REQUERY_PAGES {
                visit.stale_requery_active = false;
                visit.load_more_prompt_visible = true;
                stale_requery_paused_for_user = true;
            }
        } else {
            visit.load_more_prompt_visible = false;
        }

        PageApplyOutcome::Applied {
            added_entries,
            total_entries: visit.entries.len(),
            has_more: !visit.exhausted,
            stale_requery_paused_for_user,
        }
    }

    /// Records a source failure on `visit_id`, stopping auto-pagination and surfacing Retry.
    pub fn record_visit_error(&mut self, visit_id: u64, message: impl Into<String>) -> bool {
        let Some(visit) = self.visits.get_mut(&visit_id) else {
            return false;
        };
        visit.error = Some(CatalogPaginationError::SourceFailed(message.into()));
        visit.stale_requery_active = false;
        visit.load_more_prompt_visible = false;
        true
    }

    /// Clears a pagination error on `visit_id` so the UI can retry cleanly.
    pub fn retry_visit(&mut self, visit_id: u64) -> bool {
        let Some(visit) = self.visits.get_mut(&visit_id) else {
            return false;
        };
        visit.error = None;
        visit.seen_cursors.clear();
        visit.next_cursor = None;
        visit.exhausted = false;
        visit.stale_requery_active = false;
        visit.stale_requery_pages_used = 0;
        visit.load_more_prompt_visible = false;
        true
    }

    /// Invoked when returning to `visit_id` and discovering its cursor was evicted
    /// by a single-folder provider (e.g. WebDAV). Discards the stale cursor and
    /// begins bounded recovery (`<= MAX_STALE_REQUERY_PAGES`).
    pub fn on_stale_cursor_evicted(&mut self, visit_id: u64) -> StaleCursorRecoveryAction {
        let Some(visit) = self.visits.get_mut(&visit_id) else {
            return StaleCursorRecoveryAction::Complete;
        };
        visit.next_cursor = None;
        visit.seen_cursors.clear();
        visit.error = None;
        visit.exhausted = false;
        visit.stale_requery_active = true;
        visit.stale_requery_pages_used = 0;
        visit.load_more_prompt_visible = false;
        StaleCursorRecoveryAction::FetchInitialPage
    }

    /// Computes the next bounded recovery step for `visit_id`.
    pub fn next_stale_requery_action(&self, visit_id: u64) -> StaleCursorRecoveryAction {
        let Some(visit) = self.visits.get(&visit_id) else {
            return StaleCursorRecoveryAction::Complete;
        };
        if visit.exhausted {
            return StaleCursorRecoveryAction::Complete;
        }
        if visit.stale_requery_active && visit.stale_requery_pages_used < MAX_STALE_REQUERY_PAGES {
            if visit.stale_requery_pages_used == 0 {
                return StaleCursorRecoveryAction::FetchInitialPage;
            }
            if let Some(cursor) = &visit.next_cursor {
                return StaleCursorRecoveryAction::FetchFollowUpPage {
                    cursor: cursor.clone(),
                };
            }
            return StaleCursorRecoveryAction::Complete;
        }
        if visit.load_more_prompt_visible || visit.next_cursor.is_some() {
            StaleCursorRecoveryAction::ShowLoadMorePrompt {
                next_cursor: visit.next_cursor.clone(),
            }
        } else {
            StaleCursorRecoveryAction::Complete
        }
    }

    /// Single-flight gate for `play_entry`: rapid double-clicks targeting the same
    /// entry while a playback submit is already in flight are suppressed so
    /// playback is submitted AT MOST ONCE.
    pub fn begin_play_entry(&mut self, key: CatalogEntryKey, now: Instant) -> PlayEntryGate {
        if self
            .in_flight_play
            .as_ref()
            .is_some_and(|active| active.key == key)
        {
            return PlayEntryGate::SuppressedDuplicate;
        }
        self.next_play_generation = self.next_play_generation.saturating_add(1).max(1);
        let generation = self.next_play_generation;
        self.in_flight_play = Some(InFlightPlayEntry {
            key,
            generation,
            submitted_at: now,
        });
        PlayEntryGate::Submit { generation }
    }

    /// Completes an in-flight `play_entry` submission (only if `generation` matches).
    pub fn finish_play_entry(&mut self, generation: u64) {
        if self
            .in_flight_play
            .as_ref()
            .is_some_and(|active| active.generation == generation)
        {
            self.in_flight_play = None;
        }
    }

    /// Cancels any in-flight `play_entry` guard (e.g. on media change or user cancel).
    pub fn cancel_in_flight_play(&mut self) {
        self.in_flight_play = None;
    }

    pub fn in_flight_play(&self) -> Option<&InFlightPlayEntry> {
        self.in_flight_play.as_ref()
    }

    /// Records a pure navigation transition onto the history stack, clearing any
    /// forward stack. Stores ONLY presentation/visit restoration state (zero side effects).
    pub fn navigate_to(&mut self, next: CatalogHistorySnapshot) {
        if let Some(prev) = self.current_history.replace(next.clone()) {
            if self.back_stack.len() >= MAX_CATALOG_HISTORY_ENTRIES {
                self.back_stack.remove(0);
            }
            self.back_stack.push(prev);
        }
        self.forward_stack.clear();
        if let Some(visit_id) = next.visit_id {
            self.apply_snapshot_to_visit(visit_id, &next);
        }
    }

    /// Navigates Back to the prior page/visit snapshot WITHOUT replaying `play_entry`
    /// or `translate_track` actions.
    pub fn navigate_back(&mut self) -> Option<CatalogHistorySnapshot> {
        let prev = self.back_stack.pop()?;
        if let Some(cur) = self.current_history.replace(prev.clone()) {
            self.forward_stack.push(cur);
        }
        if let Some(visit_id) = prev.visit_id {
            self.apply_snapshot_to_visit(visit_id, &prev);
        }
        Some(prev)
    }

    /// Navigates Forward to the next page/visit snapshot WITHOUT replaying `play_entry`
    /// or `translate_track` actions.
    pub fn navigate_forward(&mut self) -> Option<CatalogHistorySnapshot> {
        let next = self.forward_stack.pop()?;
        if let Some(cur) = self.current_history.replace(next.clone()) {
            self.back_stack.push(cur);
        }
        if let Some(visit_id) = next.visit_id {
            self.apply_snapshot_to_visit(visit_id, &next);
        }
        Some(next)
    }

    pub fn current_history(&self) -> Option<&CatalogHistorySnapshot> {
        self.current_history.as_ref()
    }

    pub fn can_go_back(&self) -> bool {
        !self.back_stack.is_empty()
    }

    pub fn can_go_forward(&self) -> bool {
        !self.forward_stack.is_empty()
    }

    /// Clears all visits, history, and in-flight play guards for a plugin (e.g. when disabled/uninstalled).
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
        if self.in_flight_play.as_ref().is_some_and(|p| {
            self.visits
                .values()
                .all(|v| v.provider_installation_id != p.key.provider_installation_id)
        }) {
            self.in_flight_play = None;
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

#[cfg(test)]
mod tests {
    use super::*;
    use iris_api::SourceEntryKind;

    fn sample_entry(id: &str, name: &str) -> SourceEntry {
        SourceEntry {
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

        assert_eq!(mgr.active_visit_id(), Some(music));
        assert_eq!(
            mgr.apply_page(
                movies,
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
        assert_eq!(mv.next_cursor.as_deref(), Some("cur-m2"));
        assert_eq!(mv.selected_entry_id, Some(movie_key));
        assert_eq!(mv.focus_entry_id, None);
        assert_eq!(mv.entries.len(), 1);

        assert_eq!(mu.tab_label, "音乐");
        assert_eq!(mu.folder_id.as_deref(), Some("/Music"));
        assert_eq!(mu.query.as_deref(), Some("jazz"));
        assert_eq!(mu.next_cursor, None);
        assert!(mu.exhausted);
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
        assert_eq!(
            mgr.apply_page(visit_id, None, entries, None),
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

        let _ = mgr.apply_page(
            tab_a,
            None,
            vec![sample_entry("ep-01", "Source A Ep 1")],
            None,
        );
        let _ = mgr.apply_page(
            tab_b,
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
        assert!(matches!(
            mgr.apply_page(vid, None, vec![sample_entry("e1", "E1")], Some("p2".into())),
            PageApplyOutcome::Applied { .. }
        ));
        // Non-advancing cursor: requested "p2", plugin returned "p2" again -> stops with Retry error!
        assert_eq!(
            mgr.apply_page(
                vid,
                Some("p2"),
                vec![sample_entry("e2", "E2")],
                Some("p2".into()),
            ),
            PageApplyOutcome::StoppedWithError(CatalogPaginationError::NonAdvancingCursor {
                cursor: "p2".into(),
            })
        );
        assert!(mgr.visit(vid).unwrap().error.is_some());
        assert_eq!(mgr.visit(vid).unwrap().next_cursor, None);

        // Retry resets error and cursor history cleanly.
        assert!(mgr.retry_visit(vid));
        assert!(mgr.visit(vid).unwrap().error.is_none());

        // Page 1 -> "p2", Page 2 ("p2") -> "p3", Page 3 ("p3") -> "p2" (duplicate cycle!).
        let _ = mgr.apply_page(vid, None, vec![sample_entry("e1", "E1")], Some("p2".into()));
        let _ = mgr.apply_page(
            vid,
            Some("p2"),
            vec![sample_entry("e2", "E2")],
            Some("p3".into()),
        );
        assert_eq!(
            mgr.apply_page(
                vid,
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
        let _ = mgr.apply_page(
            vid,
            None,
            vec![sample_entry("e1", "E1")],
            Some("evicted-cursor".into()),
        );

        // Returning to tab after single-folder provider evicted cursor:
        assert_eq!(
            mgr.on_stale_cursor_evicted(vid),
            StaleCursorRecoveryAction::FetchInitialPage
        );
        // Recovery Page 1 (initial):
        assert_eq!(
            mgr.apply_page(
                vid,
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
        assert_eq!(
            mgr.apply_page(
                vid,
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
        assert_eq!(visit.stale_requery_pages_used, MAX_STALE_REQUERY_PAGES);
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
    fn source_failure_hides_stale_load_more_prompt_and_keeps_retry_error() {
        let mut mgr = CatalogVisitManager::new();
        let vid = mgr.open_visit(NewCatalogVisit {
            tab_label: "NAS".into(),
            provider_installation_id: "inst-webdav".into(),
            plugin_id: "iris.webdav".into(),
            source_id: "nas".into(),
            ..Default::default()
        });
        let _ = mgr.apply_page(
            vid,
            None,
            vec![sample_entry("e1", "E1")],
            Some("next".into()),
        );
        mgr.on_stale_cursor_evicted(vid);
        let _ = mgr.apply_page(
            vid,
            None,
            vec![sample_entry("e1", "E1")],
            Some("fresh".into()),
        );
        let _ = mgr.apply_page(
            vid,
            Some("fresh"),
            vec![sample_entry("e2", "E2")],
            Some("fresh-2".into()),
        );
        assert!(mgr.visit(vid).unwrap().should_show_load_more_prompt());

        assert!(mgr.record_visit_error(vid, "network unavailable"));
        let visit = mgr.visit(vid).unwrap();
        assert!(matches!(
            visit.error,
            Some(CatalogPaginationError::SourceFailed(ref message)) if message == "network unavailable"
        ));
        assert!(!visit.should_show_load_more_prompt());
    }

    #[test]
    fn rapid_double_click_play_entry_is_single_flight_and_history_never_replays_actions() {
        let mut mgr = CatalogVisitManager::new();
        let now = Instant::now();
        let vid = mgr.open_visit(NewCatalogVisit {
            tab_label: "Movies".into(),
            provider_installation_id: "inst-1".into(),
            plugin_id: "vendor.src".into(),
            source_id: "movies".into(),
            ..Default::default()
        });
        let key = CatalogEntryKey::new("inst-1", "movies", "ep-1");

        // Rapid double-click submits playback AT MOST ONCE.
        let first = mgr.begin_play_entry(key.clone(), now);
        let play_gen = match first {
            PlayEntryGate::Submit { generation } => generation,
            PlayEntryGate::SuppressedDuplicate => panic!("first click must submit"),
        };
        assert_eq!(
            mgr.begin_play_entry(key.clone(), now),
            PlayEntryGate::SuppressedDuplicate
        );
        mgr.finish_play_entry(play_gen);
        assert!(matches!(
            mgr.begin_play_entry(key.clone(), now),
            PlayEntryGate::Submit { .. }
        ));
        mgr.cancel_in_flight_play();

        // Back / Forward history restores visit/page snapshots ONLY, with zero in-flight play triggered.
        let catalog_snap = CatalogHistorySnapshot {
            page_id: "catalog".into(),
            visit_id: Some(vid),
            selected_entry_id: Some(key.clone()),
            scroll_anchor_entry_id: Some(key.clone()),
            focus_entry_id: Some(key.clone()),
        };
        let detail_snap = CatalogHistorySnapshot {
            page_id: "detail".into(),
            visit_id: Some(vid),
            selected_entry_id: Some(key.clone()),
            scroll_anchor_entry_id: None,
            focus_entry_id: Some(key),
        };
        mgr.navigate_to(catalog_snap.clone());
        mgr.navigate_to(detail_snap.clone());
        assert!(mgr.can_go_back());
        assert_eq!(mgr.navigate_back(), Some(catalog_snap));
        assert!(mgr.in_flight_play().is_none());
        assert!(mgr.can_go_forward());
        assert_eq!(mgr.navigate_forward(), Some(detail_snap));
        assert!(mgr.in_flight_play().is_none());
    }
}
