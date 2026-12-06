//! Thin GPUI catalog synchronization bridge (`sync_favorite_scan_handle`,
//! `scroll_directory_to_current`, `reset_directory_scroll`, `scan_visible_favorites`,
//! `submit_directory_search`, `clear_directory_search`) delegating domain row &
//! generation management to [`iris_app::AppModel`].

use std::cell::Cell;
use std::time::Instant;

use gpui::{Context, ScrollStrategy, point, px};
use iris_app::ActiveSource;
use iris_core::catalog::MediaFilter;

use super::super::WindowShell;

thread_local! {
    static PENDING_REMOTE_SEARCH_CLEAR_GEN: Cell<Option<u64>> = const { Cell::new(None) };
}

fn mark_pending_remote_search_clear(dir_gen: u64) {
    PENDING_REMOTE_SEARCH_CLEAR_GEN.with(|slot| slot.set(Some(dir_gen)));
}

pub(in crate::ui) fn clear_pending_remote_search_clear() {
    PENDING_REMOTE_SEARCH_CLEAR_GEN.with(|slot| slot.set(None));
}

pub(super) fn take_pending_remote_search_clear(current_gen: u64) -> bool {
    PENDING_REMOTE_SEARCH_CLEAR_GEN.with(|slot| slot.take() == Some(current_gen))
}

impl WindowShell {
    pub(in crate::ui) fn active_plugin_remote_search_active(&self) -> bool {
        matches!(
            self.catalog().active_source(),
            ActiveSource::Plugin(ps) if ps.remote_search_query.is_some()
        )
    }

    pub(in crate::ui) fn submit_directory_search(&mut self, cx: &mut Context<Self>) {
        clear_pending_remote_search_clear();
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
            self.notify_ui(cx);
        }
    }

    pub(in crate::ui) fn clear_directory_search(&mut self, cx: &mut Context<Self>) {
        clear_pending_remote_search_clear();
        self.catalog_ui.dir_focus_index = None;
        self.catalog_ui.auto_load_more_key = None;
        self.reset_directory_scroll();
        if let Some((_, out)) = self.app.clear_directory_search(Instant::now()) {
            self.apply_plugin_outcome(out, None, cx);
        } else {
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
                        this.notify_ui(cx);
                    }
                }
            });
        }));
    }

    pub(in crate::ui) fn filter_directory_rows(&mut self) {
        let query = if self.text_inputs.search_open {
            self.text_inputs.search_input.text().to_owned()
        } else {
            String::new()
        };
        let was_non_empty = !self.catalog().search_query().trim().is_empty();
        let now_empty = query.trim().is_empty();
        self.reset_directory_scroll();
        self.app.set_search_query(query);
        if was_non_empty && now_empty && self.active_plugin_remote_search_active() {
            mark_pending_remote_search_clear(self.catalog().dir_generation());
        } else if !now_empty {
            clear_pending_remote_search_clear();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        clear_pending_remote_search_clear, mark_pending_remote_search_clear,
        take_pending_remote_search_clear,
    };

    #[test]
    fn pending_remote_search_clear_is_one_shot_and_generation_fenced() {
        clear_pending_remote_search_clear();
        assert!(!take_pending_remote_search_clear(7));

        mark_pending_remote_search_clear(7);
        assert!(take_pending_remote_search_clear(7));
        assert!(!take_pending_remote_search_clear(7));

        mark_pending_remote_search_clear(7);
        assert!(!take_pending_remote_search_clear(8));
        assert!(!take_pending_remote_search_clear(7));
    }
}
