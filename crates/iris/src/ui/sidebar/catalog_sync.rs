//! Thin GPUI catalog synchronization bridge (`sync_favorite_scan_handle`,
//! `scroll_directory_to_current`, `reset_directory_scroll`, `scan_visible_favorites`,
//! `submit_directory_search`, `clear_directory_search`) delegating domain row &
//! generation management to [`iris_app::AppModel`].

use std::time::Instant;

use gpui::{Context, PathPromptOptions, ScrollStrategy, point, px};
use iris_core::catalog::MediaFilter;

use super::super::WindowShell;

impl WindowShell {
    pub(in crate::ui) fn submit_directory_search(&mut self, cx: &mut Context<Self>) {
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

    pub(in crate::ui) fn prompt_open_folder(&mut self, cx: &mut Context<Self>) {
        if self.has_active_modal() {
            return;
        }
        let loc = self.ui_locale();
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(loc.pick("打开文件夹", "Open Folder").into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await {
                let _ = this.update(cx, |this, cx| this.open_paths(paths, cx));
            }
        })
        .detach();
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
        self.reset_directory_scroll();
        self.app.set_search_query(query);
    }
}
