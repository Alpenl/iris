//! Unified virtual media source controller: GPUI bridge delegating local folders,
//! `MediaSource` plugins, bookmarks, direct HTTP(S) streams, remote photo header
//! probing, and `step` navigation to [`iris_app::AppModel`].

use crate::ui::strings::feedback;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::{Context, Window};
use iris_api::SourceManageAction;
use iris_app::{
    BookmarkAction, CatalogPage, DirParent, DirectStreamTarget, MediaOpenCommit, StepAction,
    UiLocale, parse_direct_stream_input,
};
use iris_core::bookmarks::PinnedBookmark;
use iris_core::catalog::{CatalogItem, CatalogItemKind, MediaFilter};
use iris_core::library::{self, Kind};
use iris_core::media_uri::MediaUri;
use iris_core::photo;
use iris_core::player::RemoteMediaRequest;
use iris_core::portable_import::PortableProfileFile;

use super::WindowShell;
use super::window_manager::WindowManager;

// Browsing a folder is independent of whether the provider can play it.
fn catalog_open_error(item: &CatalogItem, locale: UiLocale) -> Option<&'static str> {
    (!item.is_folder() && !item.is_playable())
        .then_some(locale.pick("播放项不可用", "Playback item unavailable"))
}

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
        if self.catalog().filter() == MediaFilter::FavoritesOnly {
            self.app.set_filter(MediaFilter::All);
        }
        if !self.text_inputs.search_input.is_empty() || !self.catalog().search_query().is_empty() {
            self.text_inputs.search_input.clear();
            self.app.set_search_query(String::new());
        }
    }

    pub(super) fn browse_local_source(&mut self, cx: &mut Context<Self>) {
        self.clear_search_on_navigation();
        self.cancel_inline_plugin_form(None, cx);
        self.catalog_ui.dir_focus = None;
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
            self.catalog_ui.dir_focus = None;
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
        let Some((_, out)) = self
            .app
            .refresh_plugin_source(plugin_id, source_id, Instant::now())
        else {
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
        match self.app.catalog_mut().reset_progress(uri) {
            Ok(true) => {
                let wid = self.window_id;
                cx.defer(move |cx| WindowManager::broadcast_store_sync(wid, cx));
                self.notify_ui(cx);
                self.show_toast(feedback::progress_reset(loc), cx);
            }
            Ok(false) => {}
            Err(err) => {
                log::warn!("resetting playback progress failed: {err}");
                self.show_toast(feedback::progress_reset_failed(loc), cx);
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
        match self.app.catalog_mut().remove_bookmark(bookmark) {
            Ok(()) => {
                self.bookmark_saved(cx);
                let removed = Rc::new(bookmark.clone());
                self.panels.removed_bookmark = Some((self.app.privacy_epoch(), removed.clone()));
                cx.spawn(async move |weak, cx| {
                    cx.background_executor().timer(Duration::from_secs(8)).await;
                    let _ = weak.update(cx, |s, cx| {
                        if s.panels
                            .removed_bookmark
                            .as_ref()
                            .is_some_and(|(_, b)| Rc::ptr_eq(b, &removed))
                        {
                            s.panels.removed_bookmark = None;
                            s.notify_ui(cx);
                        }
                    });
                })
                .detach();
            }
            Err(msg) => self.show_toast(msg, cx),
        }
    }

    pub(super) fn undo_removed_bookmark(
        &mut self,
        bookmark: &Rc<PinnedBookmark>,
        cx: &mut Context<Self>,
    ) {
        if !self
            .panels
            .removed_bookmark
            .as_ref()
            .is_some_and(|(epoch, b)| *epoch == self.app.privacy_epoch() && Rc::ptr_eq(b, bookmark))
        {
            return;
        }
        match self.app.catalog_mut().restore_bookmark(bookmark) {
            Ok(changed) => {
                self.panels.removed_bookmark = None;
                if changed {
                    self.bookmark_saved(cx);
                } else {
                    self.notify_ui(cx);
                }
            }
            Err(msg) => self.show_toast(msg, cx),
        }
    }

    pub(super) fn pin_current_location(&mut self, cx: &mut Context<Self>) {
        let result = self.app.catalog_mut().pin_current_location();
        self.finish_pin_bookmark(result, cx);
    }

    fn bookmark_saved(&mut self, cx: &mut Context<Self>) {
        WindowManager::profile_imports(cx).saved(&[PortableProfileFile::Bookmarks]);
        let wid = self.window_id;
        cx.defer(move |cx| WindowManager::broadcast_store_sync(wid, cx));
        self.notify_ui(cx);
    }

    fn finish_pin_bookmark(
        &mut self,
        result: Result<PinnedBookmark, &'static str>,
        cx: &mut Context<Self>,
    ) {
        match result {
            Ok(bm) => {
                self.bookmark_saved(cx);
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
        let result = self.app.catalog_mut().pin_bookmark(name, uri, folder_id);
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
                self.browse_plugin_source(&plugin_id, &source_id, folder_id, cx);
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

    pub(super) fn browse_folder(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        use iris_core::player::PreparedDirectory;
        self.clear_search_on_navigation();
        self.browse_local_source(cx);
        let epoch = self.app.privacy_epoch();
        let revision = self.catalog().dir_generation();
        let generation = self.playback().load_generation();
        cx.spawn(async move |this, cx| {
            let directory = cx
                .background_executor()
                .spawn(async move {
                    let path = iris_core::library::safe_resolve_path(&path);
                    if path.is_dir() {
                        let scan = iris_core::library::scan_local_or_share(&path);
                        Some(PreparedDirectory::Local(
                            iris_core::catalog::LocalDirectory {
                                folder: Some(path),
                                entries: scan.entries,
                                subfolders: scan.subfolders,
                            }
                            .into(),
                        ))
                    } else if iris_core::archive::is_archive(&path) {
                        iris_core::archive::index_archive(&path)
                            .ok()
                            .map(|dir| PreparedDirectory::Archive(dir.into()))
                    } else {
                        None
                    }
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.app.privacy_epoch() != epoch
                    || this.catalog().dir_generation() != revision
                    || this.playback().load_generation() != generation
                {
                    return;
                }
                let Some(directory) = directory else {
                    this.show_toast(
                        this.ui_locale()
                            .pick("文件夹打不开", "Couldn’t open folder"),
                        cx,
                    );
                    return;
                };
                this.app.catalog_mut().install_prepared_directory(directory);
                this.app.rebuild_directory_rows();
                this.refresh_gallery(cx);
                this.ensure_filmstrip_thumbnails(cx);
                this.notify_ui(cx);
            });
        })
        .detach();
    }

    pub(super) fn open_catalog_item(&mut self, item: CatalogItem, cx: &mut Context<Self>) {
        // A disabled row must not preempt a pending open or change its selection.
        if let Some(message) = catalog_open_error(&item, self.ui_locale()) {
            self.show_error_toast(message, cx);
            return;
        }
        let generation = self.playback().load_generation();
        let native_source = (!item.is_folder() && !matches!(item.uri, MediaUri::Plugin { .. }))
            .then(|| item.uri.clone());
        let variant = item.variants.first().map(|v| v.id.clone());
        match (item.kind, item.uri) {
            (CatalogItemKind::Folder { .. }, MediaUri::Local(path)) => {
                self.browse_folder(path, cx);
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
                self.browse_plugin_source(&plugin_id, &source_id, fid, cx);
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
        // The open path first cancels older preparations. Associate this
        // choice with the new request only after it has started.
        if let Some(uri) = native_source
            && self.playback().load_generation() != generation
            && self.media_load_pending()
        {
            self.app.catalog_mut().prepare_native_source(uri);
        }
    }

    pub(super) fn open_directory_parent(&mut self, parent: &DirParent, cx: &mut Context<Self>) {
        self.catalog_ui.dir_focus = None;
        match parent {
            DirParent::Local(path) => {
                self.browse_folder(path.clone(), cx);
            }
            DirParent::Plugin {
                plugin_id,
                source_id,
                folder_id,
            } => self.browse_plugin_source(plugin_id, source_id, folder_id.clone(), cx),
        }
    }

    pub(super) fn activate_directory_item(&mut self, item: CatalogItem, cx: &mut Context<Self>) {
        let folder = item.is_folder();
        if folder {
            self.catalog_ui.dir_focus = None;
        }
        self.open_catalog_item(item, cx);
        if !folder {
            self.dismiss_floating_sidebar_if_open(cx);
        }
    }

    pub(super) fn browse_plugin_source(
        &mut self,
        plugin_id: &str,
        source_id: &str,
        folder_id: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.clear_search_on_navigation();
        self.cancel_inline_plugin_form(None, cx);
        let (_, out) = self.app.browse_plugin_source(
            plugin_id,
            source_id,
            folder_id,
            None,
            None,
            Instant::now(),
        );
        self.catalog_ui.dir_focus = None;
        self.catalog_ui.auto_load_more_key = None;
        self.catalog_ui.source_tab_dropdown_open = false;
        self.reset_directory_scroll();
        self.refresh_gallery(cx);
        self.apply_plugin_outcome(out, None, cx);
    }

    /// Both scheduling and deferred dispatch must still see the same unrequested page.
    pub(super) fn automatic_page(&self) -> Option<(u64, &CatalogPage)> {
        let generation = self.catalog().dir_generation();
        let page = self.catalog().automatic_page(self.plugins())?;
        let sent = self
            .catalog_ui
            .auto_load_more_key
            .as_ref()
            .is_some_and(|(g, p)| *g == generation && p == page);
        (!sent).then_some((generation, page))
    }

    pub(super) fn load_catalog_page(&mut self, page: &CatalogPage, cx: &mut Context<Self>) {
        if self.catalog().available_page() != Some(page) {
            return;
        }
        self.catalog_ui.auto_load_more_key = Some((self.catalog().dir_generation(), page.clone()));
        let (_, out) = self.app.browse_plugin_source(
            &page.plugin_id,
            &page.source_id,
            page.folder_id.clone(),
            Some(page.next_page.clone()),
            None,
            Instant::now(),
        );
        self.apply_plugin_outcome(out, None, cx);
    }

    pub(super) fn manage_plugin_source(
        &mut self,
        plugin_id: &str,
        source_id: &str,
        action: SourceManageAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if action == SourceManageAction::Remove {
            let Some(name) = self
                .plugins()
                .browsable_media_sources()
                .iter()
                .find(|d| d.plugin_id == plugin_id && d.id == source_id && d.removable)
                .map(|d| d.name.to_owned())
            else {
                return;
            };
            let loc = self.ui_locale();
            let (pid, sid) = (plugin_id.to_owned(), source_id.to_owned());
            let generation = self.catalog().dir_generation();
            super::sidebar::confirm_files_action(
                self,
                window,
                cx,
                format!("{} · {name}", loc.pick("移除来源", "Remove Source")),
                loc.pick(
                    "将移除此连接，服务器上的文件会保留。",
                    "Removes the connection and keeps the files on the server.",
                ),
                loc.pick("移除", "Remove"),
                move |s, w, cx| {
                    if generation != s.catalog().dir_generation()
                        || !s.plugins().browsable_media_sources().iter().any(|d| {
                            d.plugin_id == pid && d.id == sid && d.name == name && d.removable
                        })
                    {
                        return;
                    }
                    let active = s
                        .catalog()
                        .visible_plugin_source()
                        .is_some_and(|ps| ps.plugin_id == pid && ps.source_id == sid);
                    s.apply_source_management(&pid, &sid, action, w, cx);
                    if active {
                        s.show_browse_page(super::state::BrowsePage::Home, cx);
                    }
                },
            );
            return;
        }
        self.apply_source_management(plugin_id, source_id, action, window, cx);
    }

    fn apply_source_management(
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
                self.show_toast(feedback::invalid_media_url(loc), cx);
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
                    self.show_toast(feedback::queue_finished(loc), cx);
                }
            }
            StepAction::EndOfList => {
                if !wrap {
                    let loc = self.ui_locale();
                    self.show_toast(feedback::list_finished(loc), cx);
                }
            }
            StepAction::Noop => {}
        }
    }
}

#[test]
fn unavailable_media_is_rejected_before_open_but_folders_remain_browsable() {
    let uri = MediaUri::parse("iris-plugin://demo/drive/clip");
    let mut item = iris_app::fav_uri_to_catalog_item((uri, None));
    assert_eq!(catalog_open_error(&item, UiLocale::En), None);
    item.unavailable = true;
    assert_eq!(
        catalog_open_error(&item, UiLocale::En),
        Some("Playback item unavailable")
    );
    item.kind = CatalogItemKind::Folder { folder_id: None };
    assert_eq!(catalog_open_error(&item, UiLocale::En), None);
}
