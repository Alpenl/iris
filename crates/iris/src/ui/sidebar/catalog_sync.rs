//! Thin GPUI catalog synchronization bridge (`sync_favorite_scan_handle`,
//! `scroll_directory_to_current`, `reset_directory_scroll`, `scan_visible_favorites`,
//! `submit_directory_search`, `clear_directory_search`) delegating domain row &
//! generation management to [`iris_app::AppModel`].

use std::time::Instant;

use gpui::{Context, ScrollStrategy, point, px};
use iris_app::{ActiveSource, DirRow};
use iris_core::catalog::MediaFilter;

use super::super::WindowShell;

impl WindowShell {
    pub(in crate::ui) fn active_plugin_remote_search_active(&self) -> bool {
        matches!(
            self.catalog().active_source(),
            ActiveSource::Plugin(ps) if ps.remote_search_query.is_some()
        )
    }

    pub(in crate::ui) fn submit_directory_search(&mut self, cx: &mut Context<Self>) {
        self.catalog_ui.clear_pending_remote_search_clear();
        let query = if self.text_inputs.search_open {
            self.text_inputs.search_input.text().to_owned()
        } else {
            String::new()
        };
        self.catalog_ui.dir_focus_index = None;
        self.catalog_ui.auto_load_more_key = None;
        self.reset_directory_scroll();
        if let Some((_, out)) = self.app.submit_directory_search(query, Instant::now()) {
            self.apply_plugin_outcome(out, None, cx);
        } else {
            self.ensure_filmstrip_thumbnails(cx);
            self.notify_ui(cx);
        }
    }

    pub(in crate::ui) fn clear_directory_search(&mut self, cx: &mut Context<Self>) {
        self.catalog_ui.clear_pending_remote_search_clear();
        self.catalog_ui.dir_focus_index = None;
        self.catalog_ui.auto_load_more_key = None;
        self.reset_directory_scroll();
        if let Some((_, out)) = self.app.clear_directory_search(Instant::now()) {
            self.apply_plugin_outcome(out, None, cx);
        } else {
            self.ensure_filmstrip_thumbnails(cx);
            self.notify_ui(cx);
        }
    }

    pub(in crate::ui) fn reset_directory_scroll(&self) {
        let mut state = self.catalog_ui.dir_scroll.0.borrow_mut();
        state.deferred_scroll_to_item = None;
        state.base_handle.set_offset(point(px(0.), px(0.)));
    }

    pub(in crate::ui) fn scroll_directory_to_current(&self) {
        let cur = self.playback_view().current_media_uri();
        if let Some(ix) = self.catalog().current_row_index(cur.as_ref()) {
            self.catalog_ui
                .dir_scroll
                .scroll_to_item(ix, ScrollStrategy::Center);
        }
    }

    pub(in crate::ui) fn sync_favorite_scan_handle(&mut self) {
        if !self.catalog().is_favorite_scan_in_flight() {
            self.catalog_ui.favorite_scan = None;
        }
    }

    pub(in crate::ui) fn scan_capture_times(&mut self, cx: &mut Context<Self>) {
        // Let a cancelled worker leave its current read before starting the
        // latest request. Rapid sort clicks cannot queue multiple folder scans.
        if self.catalog_ui.capture_sort.is_some() {
            return;
        }
        let Some(job) = self.app.begin_capture_sort() else {
            return;
        };
        let scan = cx.background_executor().spawn(async move { job.run() });
        self.catalog_ui.capture_sort = Some(cx.spawn(async move |this, cx| {
            let completed = scan.await;
            let _ = this.update(cx, |this, cx| {
                this.catalog_ui.capture_sort = None;
                // Search and keyboard navigation stay live while reading headers.
                let focused = this.catalog_ui.dir_focus_index.and_then(|i| {
                    match this.catalog().rows().get(i)? {
                        DirRow::Item(item) => Some(item.uri.clone()),
                        _ => None,
                    }
                });
                if this.app.finish_capture_sort(completed) {
                    if let Some(uri) = focused {
                        this.catalog_ui.dir_focus_index =
                            this.catalog().current_row_index(Some(&uri));
                        if let Some(i) = this.catalog_ui.dir_focus_index {
                            this.catalog_ui
                                .dir_scroll
                                .scroll_to_item(i, ScrollStrategy::Center);
                        }
                    } else if this.catalog_ui.dir_focus_index.is_none() {
                        this.scroll_directory_to_current();
                    }
                    this.ensure_filmstrip_thumbnails(cx);
                } else {
                    this.scan_capture_times(cx);
                }
                this.notify_ui(cx);
            });
        }));
    }

    pub(in crate::ui) fn scan_visible_favorites(&mut self, cx: &mut Context<Self>) {
        let Some(job) = self.app.begin_favorite_scan() else {
            return;
        };
        let scan = cx.background_executor().spawn(async move { job.run() });
        self.catalog_ui.favorite_scan = Some(cx.spawn(async move |this, cx| {
            let completed = scan.await;
            let _ = this.update(cx, |this, cx| {
                if this.app.finish_favorite_scan(completed) {
                    this.catalog_ui.favorite_scan = None;
                    if this.catalog().filter() == MediaFilter::FavoritesOnly {
                        this.ensure_filmstrip_thumbnails(cx);
                        this.notify_ui(cx);
                    }
                } else if !this.catalog().is_favorite_scan_in_flight() {
                    // The store changed while this scan was running and no
                    // replacement scan owns the catalog slot. Retire the
                    // completed task handle instead of leaving stale loading
                    // state attached to the window indefinitely.
                    this.catalog_ui.favorite_scan = None;
                    this.notify_ui(cx);
                }
            });
        }));
    }

    pub(in crate::ui) fn filter_directory_rows(&mut self, cx: &mut Context<Self>) {
        let query = if self.text_inputs.search_open {
            self.text_inputs.search_input.text().to_owned()
        } else {
            String::new()
        };
        let was_non_empty = !self.catalog().search_query().trim().is_empty();
        let now_empty = query.trim().is_empty();
        self.reset_directory_scroll();
        if self.catalog().search_query() != query {
            self.app.set_search_query(query);
            if self.gallery_open() || self.settings().photo_filmstrip {
                self.ensure_filmstrip_thumbnails(cx);
            }
        }
        if was_non_empty && now_empty && self.active_plugin_remote_search_active() {
            self.catalog_ui
                .mark_pending_remote_search_clear(self.catalog().dir_generation());
        } else if !now_empty {
            self.catalog_ui.clear_pending_remote_search_clear();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::super::state::CatalogUiState;

    #[test]
    fn pending_remote_search_clear_is_one_shot_and_generation_fenced_per_window() {
        let win_a = CatalogUiState::default();
        let win_b = CatalogUiState::default();
        win_a.clear_pending_remote_search_clear();
        assert!(!win_a.take_pending_remote_search_clear(7));

        win_a.mark_pending_remote_search_clear(7);
        assert!(!win_b.take_pending_remote_search_clear(7));
        assert!(win_a.take_pending_remote_search_clear(7));
        assert!(!win_a.take_pending_remote_search_clear(7));

        win_a.mark_pending_remote_search_clear(7);
        assert!(!win_a.take_pending_remote_search_clear(8));
        assert!(!win_a.take_pending_remote_search_clear(7));
    }
}
