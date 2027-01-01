//! Unified virtual media source controller: GPUI bridge delegating local folders,
//! `MediaSource` plugins, bookmarks, direct HTTP(S) streams, remote photo header
//! probing, and `step` navigation to [`iris_app::AppModel`].

use std::time::{Duration, Instant};

use gpui::{Context, Window};
use iris_api::SourceManageAction;
use iris_app::{
    ActiveSource, BookmarkAction, DirectStreamTarget, MediaOpenCommit, StepAction,
    parse_direct_stream_input,
};
use iris_core::bookmarks::PinnedBookmark;
use iris_core::catalog::{CatalogItem, CatalogItemKind, MediaFilter};
use iris_core::library::{self, Kind};
use iris_core::media_uri::MediaUri;
use iris_core::photo;
use iris_core::player::RemoteMediaRequest;

use super::WindowShell;
use super::state::AutoLoadMoreKey;
use super::window_manager::WindowManager;

impl WindowShell {
    /// Cancels in-flight remote/plugin media loads without interrupting directory browsing.
    pub(super) fn cancel_media_loads(&mut self) {
        self.clear_media_load_ui();
        let _ = self.app.cancel_in_flight_media_loads();
    }

    pub(super) fn clear_media_load_ui(&mut self) {
        self.photo_transfer.cancel_current();
        self.photos.cancel();
        self.plugin_ui.resolve_timeout = None;
        self.catalog_ui.remote_load = None;
    }

    pub(in crate::ui) fn clear_search_on_navigation(&mut self) {
        if !self.text_inputs.search_input.is_empty() || !self.catalog().search_query().is_empty() {
            self.text_inputs.search_input.clear();
            self.app.set_search_query(String::new());
        }
    }

    fn auto_load_more_key(
        &self,
        plugin_id: &str,
        source_id: &str,
        folder_id: Option<String>,
        next_page: String,
    ) -> AutoLoadMoreKey {
        AutoLoadMoreKey {
            dir_generation: self.catalog().dir_generation(),
            plugin_id: plugin_id.to_owned(),
            source_id: source_id.to_owned(),
            folder_id,
            next_page,
        }
    }

    pub(super) fn browse_local_source(&mut self, cx: &mut Context<Self>) {
        self.clear_search_on_navigation();
        self.cancel_inline_plugin_form(None, cx);
        self.catalog_ui.dir_focus_index = None;
        self.catalog_ui.auto_load_more_key = None;
        self.catalog_ui.source_tab_dropdown_open = false;
        self.reset_directory_scroll();
        let out = self.app.browse_local_source();
        self.apply_plugin_outcome(out, None, cx);
        self.ensure_filmstrip_thumbnails(cx);
        self.notify_ui(cx);
    }

    /// Reloads the open plugin directory at the user's request, starting again from the top.
    pub(super) fn refresh_plugin_source(
        &mut self,
        plugin_id: &str,
        source_id: &str,
        cx: &mut Context<Self>,
    ) {
        if self.reload_plugin_source(plugin_id, source_id, cx) {
            self.catalog_ui.dir_focus_index = None;
            self.reset_directory_scroll();
        }
    }

    /// Reloads the open plugin directory without moving the list. A plugin asks for this when
    /// its rows changed, often because the user just clicked one of them. Returns `false` when
    /// that source is not open.
    pub(super) fn reload_plugin_source(
        &mut self,
        plugin_id: &str,
        source_id: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        let query = if self.text_inputs.search_open {
            self.text_inputs.search_input.text().to_owned()
        } else {
            String::new()
        };
        let Some((_, out)) = self.app.refresh_plugin_source(
            plugin_id,
            source_id,
            query,
            self.text_inputs.search_open,
            Instant::now(),
        ) else {
            return false;
        };
        self.catalog_ui.auto_load_more_key = None;
        self.apply_plugin_outcome(out, None, cx);
        true
    }

    pub(super) fn refresh_shared_stores(&mut self, cx: &mut Context<Self>) {
        let favs_changed = self.app.refresh_shared_stores();
        self.sync_favorite_scan_handle();
        if favs_changed {
            self.scan_visible_favorites(cx);
        }
        self.notify_ui(cx);
    }

    pub(super) fn reset_item_progress(&mut self, uri: &MediaUri, cx: &mut Context<Self>) {
        let loc = self.ui_locale();
        match self.app.reset_progress(uri) {
            Ok(true) => {
                let wid = self.window_id;
                cx.defer(move |cx| WindowManager::broadcast_store_sync(wid, cx));
                self.notify_ui(cx);
                self.show_toast(loc.pick("已重置该项播放进度", "Item progress reset"), cx);
            }
            Ok(false) => {}
            Err(err) => {
                log::warn!("resetting playback progress failed: {err}");
                self.show_toast(
                    loc.pick(
                        "无法重置播放进度，请检查记录文件后重试",
                        "Could not reset progress. Check the records file and retry.",
                    ),
                    cx,
                );
            }
        }
    }

    pub(super) fn toggle_current_location_bookmark(
        &mut self,
        displayed: Option<&PinnedBookmark>,
        cx: &mut Context<Self>,
    ) {
        if self.catalog().current_location_bookmark() != displayed {
            return;
        }
        if let Some(bookmark) = displayed {
            self.remove_bookmark(bookmark, cx);
        } else {
            self.pin_current_location(cx);
        }
    }

    pub(super) fn remove_bookmark(&mut self, bookmark: &PinnedBookmark, cx: &mut Context<Self>) {
        match self.app.remove_bookmark(bookmark) {
            Ok(()) => {
                let wid = self.window_id;
                cx.defer(move |cx| WindowManager::broadcast_store_sync(wid, cx));
                self.notify_ui(cx);
                self.show_toast(self.ui_locale().pick("已移除书签", "Bookmark removed"), cx);
            }
            Err(msg) => self.show_toast(msg, cx),
        }
    }

    pub(super) fn pin_current_location(&mut self, cx: &mut Context<Self>) {
        let result = self.app.pin_current_location();
        self.finish_pin_bookmark(result, cx);
    }

    fn finish_pin_bookmark(
        &mut self,
        result: Result<PinnedBookmark, &'static str>,
        cx: &mut Context<Self>,
    ) {
        match result {
            Ok(bm) => {
                let wid = self.window_id;
                cx.defer(move |cx| WindowManager::broadcast_store_sync(wid, cx));
                self.notify_ui(cx);
                let prefix = self.ui_locale().pick("已固定书签", "Pinned bookmark");
                self.show_toast(format!("{prefix} · {}", bm.name), cx);
            }
            Err(msg) => self.show_toast(msg, cx),
        }
    }

    pub(super) fn pin_bookmark(
        &mut self,
        name: String,
        uri: MediaUri,
        folder_id: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let result = self.app.pin_bookmark(name, uri, folder_id);
        self.finish_pin_bookmark(result, cx);
    }

    pub(super) fn open_bookmark(&mut self, bm: &PinnedBookmark, cx: &mut Context<Self>) {
        let (action, outcome) = self.app.prepare_open_bookmark(bm);
        self.apply_plugin_outcome(outcome, None, cx);
        match action {
            BookmarkAction::OpenLocal(path) => {
                self.sync_view_timer(cx);
                self.notify_ui(cx);
                self.open_path(&path, cx);
            }
            BookmarkAction::OpenArchiveEntry { archive, entry } => {
                self.sync_view_timer(cx);
                self.notify_ui(cx);
                self.open_archive_entry(&archive, &entry, cx);
            }
            BookmarkAction::BrowsePlugin {
                plugin_id,
                source_id,
                folder_id,
            } => {
                self.sync_view_timer(cx);
                self.browse_plugin_source(&plugin_id, &source_id, folder_id, None, None, cx);
            }
            BookmarkAction::OpenDirectStream { url, title } => {
                self.open_direct_stream_url(&url, title, cx);
            }
        }
    }

    pub(super) fn open_media_uri(
        &mut self,
        uri: &MediaUri,
        fallback_title: Option<String>,
        cx: &mut Context<Self>,
    ) {
        match uri {
            MediaUri::Local(path) => self.open_path(path, cx),
            MediaUri::Archive { archive, entry } => self.open_archive_entry(archive, entry, cx),
            MediaUri::HttpUrl(url) => self.open_direct_stream_url(url, fallback_title, cx),
            MediaUri::Plugin {
                plugin_id,
                source_id,
                entry_id,
            } => {
                self.cancel_media_loads();
                self.end_photo_peek(None, cx);
                let out = self.app.resolve_plugin_uri(
                    plugin_id,
                    source_id,
                    entry_id,
                    fallback_title,
                    Instant::now(),
                );
                self.apply_plugin_outcome(out, None, cx);
            }
        }
    }

    pub(super) fn open_catalog_item(&mut self, item: CatalogItem, cx: &mut Context<Self>) {
        if !item.is_folder() && !matches!(item.uri, MediaUri::Plugin { .. }) {
            self.app.select_playlist_source(item.uri.clone());
        }
        let variant = item.variants.first().map(|v| v.id.clone());
        match (item.kind, item.uri) {
            (CatalogItemKind::Folder { .. }, MediaUri::Local(path)) => {
                self.clear_search_on_navigation();
                self.open_path(&path, cx);
            }
            (_, MediaUri::Local(path)) => self.open_path(&path, cx),
            (_, MediaUri::Archive { archive, entry }) => {
                self.open_archive_entry(&archive, &entry, cx);
            }
            (_, MediaUri::HttpUrl(url)) => self.open_direct_stream_url(&url, Some(item.name), cx),
            (
                CatalogItemKind::Folder { folder_id },
                MediaUri::Plugin {
                    plugin_id,
                    source_id,
                    entry_id,
                },
            ) => {
                let fid = folder_id.or(Some(entry_id));
                self.browse_plugin_source(&plugin_id, &source_id, fid, None, None, cx);
            }
            (
                CatalogItemKind::Media(_),
                MediaUri::Plugin {
                    plugin_id,
                    source_id,
                    entry_id,
                },
            ) => self.open_plugin_item(
                iris_app::ResolveEntryParams {
                    plugin_id: &plugin_id,
                    source_id: &source_id,
                    entry_id: &entry_id,
                    title: Some(item.name),
                    variant,
                },
                item.source_row,
                None,
                cx,
            ),
        }
    }

    pub(super) fn browse_plugin_source(
        &mut self,
        plugin_id: &str,
        source_id: &str,
        folder_id: Option<String>,
        page: Option<String>,
        query: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let is_new_view = page.is_none();
        if is_new_view && query.is_none() {
            self.clear_search_on_navigation();
        }
        if is_new_view {
            self.cancel_inline_plugin_form(None, cx);
        }
        let next_key = page.as_ref().map(|next_page| {
            self.auto_load_more_key(plugin_id, source_id, folder_id.clone(), next_page.clone())
        });

        // Save the visible directory position before navigating into a nested plugin folder.
        // A comment page is represented as a child folder by plugins such as Pipi Gaoxiao.
        let previous_folder = match self.catalog().active_source() {
            ActiveSource::Plugin(view)
                if view.plugin_id == plugin_id && view.source_id == source_id =>
            {
                Some(view.folder_id.clone())
            }
            _ => None,
        };
        if is_new_view
            && let Some(previous_folder) = previous_folder
            && previous_folder != folder_id
        {
            let offset = self.catalog_ui.dir_scroll.0.borrow().base_handle.offset();
            let key = (plugin_id.to_owned(), source_id.to_owned(), previous_folder);
            if !self.catalog_ui.plugin_folder_scroll.contains_key(&key)
                && self.catalog_ui.plugin_folder_scroll.len() >= 32
                && let Some(oldest) = self.catalog_ui.plugin_folder_scroll.keys().next().cloned()
            {
                self.catalog_ui.plugin_folder_scroll.remove(&oldest);
            }
            self.catalog_ui
                .plugin_folder_scroll
                .insert(key, (offset, self.catalog_ui.dir_focus_index));
        }
        let restore_key = (plugin_id.to_owned(), source_id.to_owned(), folder_id.clone());
        let restore = is_new_view
            .then(|| self.catalog_ui.plugin_folder_scroll.remove(&restore_key))
            .flatten();

        let (_, out) = self.app.browse_plugin_source(
            plugin_id,
            source_id,
            folder_id.clone(),
            page,
            query,
            Instant::now(),
        );
        if is_new_view {
            self.catalog_ui.dir_focus_index = None;
            self.catalog_ui.source_tab_dropdown_open = false;
            self.catalog_ui.pending_plugin_scroll_restore = restore.map(|(offset, focus)| {
                (plugin_id.to_owned(), source_id.to_owned(), folder_id, offset, focus)
            });
            self.reset_directory_scroll();
            self.refresh_gallery(cx);
        }
        self.catalog_ui.auto_load_more_key = next_key;
        self.apply_plugin_outcome(out, None, cx);
        if self.catalog_ui.pending_plugin_scroll_restore.is_some() {
            self.schedule_plugin_directory_scroll_restore(cx);
        }
    }

    /// Wait for the parent directory to finish loading and laying out before restoring its
    /// scroll position. A single frame is not reliable for remote comment pages: their parent
    /// may be restored from cache or arrive after asynchronous page construction.
    fn schedule_plugin_directory_scroll_restore(&mut self, cx: &mut Context<Self>) {
        let Some((plugin_id, source_id, folder_id, ..)) =
            self.catalog_ui.pending_plugin_scroll_restore.as_ref()
        else {
            return;
        };
        let plugin_id = plugin_id.clone();
        let source_id = source_id.clone();
        let folder_id = folder_id.clone();
        let executor = cx.background_executor().clone();
        cx.spawn(async move |this, cx| {
            for _ in 0..50 {
                executor.timer(Duration::from_millis(80)).await;
                let completed = this
                    .update(cx, |this, cx| {
                        let same_target = this
                            .catalog_ui
                            .pending_plugin_scroll_restore
                            .as_ref()
                            .is_some_and(|(pid, sid, fid, ..)| {
                                pid == &plugin_id && sid == &source_id && fid == &folder_id
                            });
                        if !same_target {
                            return true;
                        }
                        if this.restore_plugin_directory_scroll() {
                            this.notify_ui(cx);
                            true
                        } else {
                            false
                        }
                    })
                    .unwrap_or(true);
                if completed {
                    break;
                }
            }
        })
        .detach();
    }

    /// Restores a saved plugin directory position after the target page has loaded.
    /// The position is applied after rows arrive so an empty loading view cannot clamp it to zero.
    pub(in crate::ui) fn restore_plugin_directory_scroll(&mut self) -> bool {
        let Some((plugin_id, source_id, folder_id, offset, focus)) =
            self.catalog_ui.pending_plugin_scroll_restore.clone()
        else {
            return false;
        };
        let view_ready = matches!(
            self.catalog().active_source(),
            ActiveSource::Plugin(view)
                if view.plugin_id == plugin_id
                    && view.source_id == source_id
                    && view.folder_id == folder_id
                    && !view.loading
        );
        if !view_ready {
            return false;
        }
        let row_count = self.catalog().rows().len();
        self.catalog_ui.dir_focus_index = focus.filter(|index| *index < row_count);
        if row_count > 0 {
            self.catalog_ui
                .dir_scroll
                .0
                .borrow_mut()
                .base_handle
                .set_offset(offset);
        }
        self.catalog_ui.pending_plugin_scroll_restore = None;
        true
    }

    /// Triggers automatic next-page pagination once per `(dir_generation, plugin, source, folder, page)`
    /// while the active plugin source is unfiltered, unsearched, idle, and error-free.
    pub(super) fn auto_load_more_plugin_source(
        &mut self,
        plugin_id: String,
        source_id: String,
        folder_id: Option<String>,
        next_page: String,
        cx: &mut Context<Self>,
    ) {
        if self.catalog().filter() != MediaFilter::All
            || !self.catalog().search_query().trim().is_empty()
        {
            return;
        }
        let ActiveSource::Plugin(ps) = self.catalog().active_source() else {
            return;
        };
        if ps.plugin_id != plugin_id
            || ps.source_id != source_id
            || ps.folder_id != folder_id
            || ps.next_page.as_deref() != Some(next_page.as_str())
            || ps.loading
            || ps.error.is_some()
            || ps.remote_search_query.is_some()
        {
            return;
        }
        let key =
            self.auto_load_more_key(&plugin_id, &source_id, folder_id.clone(), next_page.clone());
        if self.catalog_ui.auto_load_more_key.as_ref() == Some(&key) {
            return;
        }
        self.catalog_ui.auto_load_more_key = Some(key);
        self.browse_plugin_source(&plugin_id, &source_id, folder_id, Some(next_page), None, cx);
    }

    pub(super) fn manage_plugin_source(
        &mut self,
        plugin_id: &str,
        source_id: &str,
        action: SourceManageAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let out = self
            .app
            .manage_plugin_source(plugin_id, source_id, action, Instant::now());
        self.apply_plugin_outcome(out, Some(window), cx);
        self.notify_ui(cx);
    }

    pub(super) fn open_plugin_item(
        &mut self,
        params: iris_app::ResolveEntryParams<'_>,
        row: Option<Box<MediaUri>>,
        start: Option<iris_api::v2::source::PlaybackStart>,
        cx: &mut Context<Self>,
    ) {
        self.cancel_media_loads();
        self.end_photo_peek(None, cx);
        let out = self
            .app
            .open_plugin_item(params, row, start, Instant::now());
        self.apply_plugin_outcome(out, None, cx);
    }

    pub(super) fn switch_stream_variant(&mut self, variant_id: &str, cx: &mut Context<Self>) {
        self.dismiss_popover(cx);
        let Some(out) = self.app.switch_stream_variant(variant_id, Instant::now()) else {
            return;
        };
        self.apply_plugin_outcome(out, None, cx);
    }

    pub(super) fn open_direct_stream_url(
        &mut self,
        raw_url: &str,
        title: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.open_direct_stream(raw_url, title, None, cx);
    }

    fn open_direct_stream(
        &mut self,
        raw_url: &str,
        title: Option<String>,
        replay: Option<iris_app::QueueReplay>,
        cx: &mut Context<Self>,
    ) {
        let loc = self.ui_locale();
        match parse_direct_stream_input(loc, raw_url, title) {
            DirectStreamTarget::Empty => {}
            DirectStreamTarget::LocalPath(path) => self.open_path(&path, cx),
            DirectStreamTarget::InvalidScheme => {
                self.show_toast(
                    loc.pick(
                        "仅支持合法的 http:// 或 https:// 媒体地址",
                        "Only valid http:// or https:// media URLs are supported",
                    ),
                    cx,
                );
            }
            DirectStreamTarget::Remote(req) => {
                let out = self.app.prepare_direct_remote_entry();
                self.apply_plugin_outcome(out, None, cx);
                self.overlays.close_variants_popover();
                self.sync_favorite_scan_handle();
                self.open_remote_media(*req, replay, cx);
            }
        }
    }

    fn open_remote_media(
        &mut self,
        mut req: RemoteMediaRequest,
        replay: Option<iris_app::QueueReplay>,
        cx: &mut Context<Self>,
    ) {
        self.cancel_media_loads();
        self.end_photo_peek(None, cx);
        self.save_progress_sync();
        if !self.advance_plugin_media(cx) {
            return;
        }
        self.overlays.close_menus();
        let (generation, worker_cancel, slot) = self.app.begin_remote_stream_open(&req.uri);
        self.notify_ui(cx);

        let sniff_kind = req.kind != Kind::Photo
            && url::Url::parse(&req.playback_url)
                .ok()
                .and_then(|url| library::stream_kind_hint(&url))
                .is_none();
        let task = if req.kind != Kind::Photo && !sniff_kind {
            gpui::Task::ready(Some(req))
        } else {
            cx.background_executor().spawn(async move {
                let _permit = slot.lock().await;
                if worker_cancel.is_cancelled() {
                    return None;
                }
                if req.kind != Kind::Photo {
                    if photo::sniff_remote_photo(&req.playback_url, &req.headers, &worker_cancel) {
                        req.kind = Kind::Photo;
                    } else {
                        return (!worker_cancel.is_cancelled()).then_some(req);
                    }
                }
                if worker_cancel.is_cancelled() {
                    return None;
                }
                req.photo = Some(photo::probe_remote(
                    &req.playback_url,
                    &req.headers,
                    Some(&req.title),
                    &worker_cancel,
                ));
                (!worker_cancel.is_cancelled()).then_some(req)
            })
        };

        let completion = cx.spawn(async move |this, cx| {
            let Some(req) = task.await else { return };
            let _ = this.update(cx, |this, cx| {
                let commit =
                    this.app
                        .commit_prepared_remote_open(generation, req, replay, Instant::now());
                if matches!(commit, MediaOpenCommit::StaleGeneration) {
                    return;
                }
                this.catalog_ui.remote_load = None;
                this.finish_media_open_commit(commit, cx);
            });
        });
        self.catalog_ui.remote_load = Some(completion);
    }

    /// Unified previous/next navigation delegated to [`iris_app::AppModel::step_media`].
    pub(super) fn step(&mut self, delta: isize, wrap: bool, cx: &mut Context<Self>) {
        let action = self.app.step_media(delta, wrap, Instant::now());
        self.apply_step_action(action, wrap, cx);
    }

    /// Explicit mode-parameterized step used by EOF auto-advance (`Next` / `RepeatAll` / `Shuffle`).
    pub(super) fn step_with_mode(
        &mut self,
        delta: isize,
        wrap: bool,
        shuffle: bool,
        cx: &mut Context<Self>,
    ) {
        let action = self
            .app
            .step_media_with_mode(delta, wrap, shuffle, Instant::now());
        self.apply_step_action(action, wrap, cx);
    }

    pub(super) fn apply_step_action(
        &mut self,
        action: StepAction,
        wrap: bool,
        cx: &mut Context<Self>,
    ) {
        match action {
            StepAction::OpenMediaUri { uri, title, replay } => match (&uri, replay) {
                (MediaUri::Local(path), Some(replay)) => {
                    self.start_local_open(
                        path,
                        iris_app::LocalOpenIntent::Replay(replay),
                        None,
                        cx,
                    );
                }
                (MediaUri::Archive { archive, entry }, Some(replay)) => {
                    self.open_archive_entry_with_intent(
                        archive,
                        entry,
                        iris_app::LocalOpenIntent::Replay(replay),
                        cx,
                    );
                }
                (MediaUri::HttpUrl(url), replay) => self.open_direct_stream(url, title, replay, cx),
                _ => self.open_media_uri(&uri, title, cx),
            },
            StepAction::OpenCatalogItem(item) => {
                self.open_catalog_item(item, cx);
            }
            StepAction::PluginPlaylist(out) => {
                self.apply_plugin_outcome(out, None, cx);
            }
            StepAction::ReplayCurrent => {
                let out = self.app.replay_current();
                self.apply_playback_action(out, cx);
                self.notify_ui(cx);
            }
            StepAction::EndOfQueue => {
                if !wrap {
                    let loc = self.ui_locale();
                    self.show_toast(loc.pick("已播完播放队列", "Reached end of play queue"), cx);
                }
            }
            StepAction::EndOfList => {
                if !wrap {
                    let loc = self.ui_locale();
                    self.show_toast(
                        loc.pick("已播完当前列表", "Reached end of current list"),
                        cx,
                    );
                }
            }
            StepAction::Noop => {}
        }
    }
}
