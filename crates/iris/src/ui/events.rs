//! Session event batching, adaptive 0/1/4Hz timeline pixel throttle, on-demand 5Hz
//! plugin `Tick`, two-phase media opening, thumbnail pumping, and progress persistence.

use std::borrow::Cow;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use gpui::{Context, Window};
use iris_app::{
    EofOutcome, LocalOpen, MediaOpenCommit, NowPlayingSnapshot, OpenMediaBatchAction, SAVE_EVERY,
    StoreFlushIntent, SubtitleFlushOutcome, plan_open_paths,
};
use iris_core::library::Kind;
use iris_core::player::{self, SessionUpdate};

use super::WindowShell;
use super::views::should_repaint_playback;
use super::window_manager::WindowManager;
use crate::platform;

const MIN_BAR_TICK_INTERVAL: Duration = Duration::from_millis(250);
const LOCAL_LOAD_DELAY: Duration = Duration::from_millis(150);

impl WindowShell {
    pub(super) fn on_events(&mut self, batch: Vec<SessionUpdate>, cx: &mut Context<Self>) {
        let now = Instant::now();
        let was_decoding_photo = self.playback_view().photo_decode_pending();
        let report = self
            .app
            .process_session_updates(batch, self.chrome.scrub.seeking, now);
        let changes = report.changes;
        let mut tick_dirty = false;
        let mut stats_refreshed = false;

        if report.clock_changed {
            self.sync_overlay_clock();
        }
        if changes.seeked {
            self.advance_plugin_seek(cx);
            let pos = self.playback_view().state().time_pos;
            let seek_out = self.app.broadcast_plugin_seeked(pos, now);
            self.apply_plugin_outcome(seek_out, None, cx);
        }
        if changes.loaded_or_reconfigured {
            if was_decoding_photo && self.playback_view().state().loaded {
                self.catalog_ui.slideshow.photo_ready(now);
            }
            self.announce_plugin_media_if_loaded(cx);
        }
        if changes.seeked || changes.loaded_or_reconfigured {
            self.reconcile_enhancements(cx);
        } else if report.clock_changed {
            self.update_overlay_window(cx);
        }
        if report.clock_changed || changes.seeked || changes.loaded_or_reconfigured {
            self.step_timed_overlay_frame(cx);
        }
        if changes.loaded_or_reconfigured || changes.other_session_changed {
            self.schedule_sync_window_fit(false, cx);
        }
        if changes.loaded_or_reconfigured
            || changes.buffering_changed
            || changes.other_session_changed
            || (matches!(changes.media_kind, Some(Kind::Audio))
                && (changes.duration_changed || changes.pause_or_speed_changed))
        {
            self.sync_viewport_effects(cx);
        }
        if report.should_flush_subtitles {
            self.flush_pending_subtitles(cx);
        }

        self.sleep_preventer.set_active(report.sleep_prevent_active);
        if self.catalog().last_save().elapsed() >= SAVE_EVERY {
            self.save_progress_periodic(cx);
        }

        if changes.loaded_or_reconfigured && self.overlays.info_open {
            self.app.playback_mut().refresh_cached_stats(true, now);
            stats_refreshed = true;
        }
        if let Some(t) = report.position {
            if self.overlays.info_open && self.app.playback_mut().refresh_stats_if_due(now) {
                stats_refreshed = true;
                tick_dirty = true;
            }
            if self.dock_is_visible() || changes.media_kind == Some(Kind::Audio) {
                let sec = t.max(0.).floor() as i64;
                let bar_px = if report.duration > 0. {
                    let logical_w = self
                        .chrome
                        .probes
                        .progress_bounds
                        .get()
                        .map_or(800., |b| f32::from(b.size.width).max(1.) as f64);
                    ((t / report.duration).clamp(0., 1.)
                        * logical_w
                        * self.chrome.geometry.last_scale())
                    .round() as i32
                } else {
                    -1
                };
                if self.chrome.render.should_repaint_position(
                    sec,
                    bar_px,
                    now,
                    MIN_BAR_TICK_INTERVAL,
                ) {
                    tick_dirty = true;
                }
            }
            if self.plugins().has_state_listeners() {
                let out = self.app.maybe_tick_plugins(now);
                self.apply_plugin_outcome(out, None, cx);
                let ws_out = self.app.broadcast_plugin_workspace_changed(now);
                self.apply_plugin_outcome(ws_out, None, cx);
                let q_out = self.app.broadcast_plugin_queue_changed(now);
                self.apply_plugin_outcome(q_out, None, cx);
            }
        }

        if let (Some(position), Some(ratio)) =
            (report.position, self.chrome.scrub.seek_preview_ratio)
            && !self.chrome.scrub.seeking
            && (position - f64::from(ratio) * report.duration).abs() <= 0.5
        {
            self.chrome.scrub.seek_preview_ratio = None;
            self.chrome.scrub.seek_preview_timeout = None;
            tick_dirty = true;
        }
        if report.cache_duration_changed
            && self.dock_is_visible()
            && !report.paused
            && report.duration > 0.
        {
            let width = self
                .chrome
                .probes
                .progress_bounds
                .get()
                .map_or(800., |bounds| f64::from(f32::from(bounds.size.width)));
            let ratio = report
                .cache_end
                .map_or(0., |end| (end / report.duration).clamp(0., 1.));
            let cache_px = (ratio * width * self.chrome.geometry.last_scale()).round() as i32;
            if self
                .chrome
                .render
                .should_repaint_cache(cache_px, now, MIN_BAR_TICK_INTERVAL)
            {
                tick_dirty = true;
            }
        }

        if let Some(np) = report.now_playing_updated {
            self.apply_now_playing_snapshot(np, cx);
        }

        if changes.affects_plugin_state() {
            let out = self.app.broadcast_plugin_state_changed(now);
            self.apply_plugin_outcome(out, None, cx);
            if self.plugins().has_state_listeners() {
                let ws_out = self.app.broadcast_plugin_workspace_changed(now);
                self.apply_plugin_outcome(ws_out, None, cx);
                let q_out = self.app.broadcast_plugin_queue_changed(now);
                self.apply_plugin_outcome(q_out, None, cx);
            }
        }

        if report.eof_outcome != EofOutcome::None {
            self.save_progress_sync();
            let eof_out = self.app.broadcast_plugin_media_ended(now);
            self.apply_plugin_outcome(eof_out, None, cx);
            cx.defer(WindowManager::maybe_flush_deferred_github_updates);
        }

        if let EofOutcome::SaveAndStepNext { wrap, shuffle } = report.eof_outcome
            && !self.media_load_pending()
            && self.playback_view().state().ended
        {
            self.step_with_mode(1, wrap, shuffle, cx);
        }

        for osd in report.osd_messages {
            self.show_osd(osd, cx);
        }

        if let Some(code) = report.error_code {
            let loc = self.ui_locale();
            let msg = super::strings::errors::mpv_error(loc, code);
            let text = match loc {
                iris_core::locale::UiLocale::ZhHans => format!("{msg}（错误 {code}）"),
                iris_core::locale::UiLocale::En => format!("{msg} (code {code})"),
            };
            self.show_media_toast(text, true, cx);
        }

        if should_repaint_playback(
            &changes,
            tick_dirty,
            stats_refreshed,
            self.dock_is_visible(),
            self.overlays.settings_open,
            self.overlays.popover.is_some(),
        ) {
            self.notify_ui(cx);
        }
    }

    pub(super) fn save_progress_sync(&mut self) {
        self.catalog_ui.store_flush = None;
        self.app.save_current_progress_sync(Instant::now());
    }

    fn save_progress_periodic(&mut self, cx: &mut Context<Self>) {
        if let Some(intent) = self.app.maybe_periodic_store_flush(Instant::now()) {
            self.spawn_store_flush(intent, cx);
        }
    }

    fn spawn_store_flush(&mut self, intent: StoreFlushIntent, cx: &mut Context<Self>) {
        let work = cx.background_executor().spawn(async move { intent.run() });
        self.catalog_ui.store_flush = Some(cx.spawn(async move |this, cx| {
            let receipt = work.await;
            let _ = this.update(cx, |this, cx| {
                if let Some(next_intent) = this.app.complete_store_flush(receipt) {
                    this.spawn_store_flush(next_intent, cx);
                } else if !this.catalog().is_store_flush_in_flight() {
                    this.catalog_ui.store_flush = None;
                }
            });
        }));
    }

    pub(super) fn failed_photo_path(&self) -> Option<&Path> {
        let media = self.playback_view();
        self.playback().failed_photo().or_else(|| {
            (media.kind() == Some(Kind::Photo) && media.is_failed())
                .then(|| media.current())
                .flatten()
        })
    }

    pub(super) fn photo_open_failed(&self) -> bool {
        self.failed_photo_path().is_some()
    }

    /// Synchronizes window-local chrome/thumbnail/annotation UI state after `AppModel` has
    /// already committed a media open.
    pub(super) fn on_media_opened_ui(&mut self, cx: &mut Context<Self>) {
        if self.playback_view().kind() != Some(Kind::Photo) || self.gallery_open() {
            self.catalog_ui.gallery.reset();
        }
        self.photos.peek = None;
        if self.playback_view().native_photo_rotation().is_some() {
            self.catalog_ui.slideshow.photo_ready(Instant::now());
            self.schedule_sync_window_fit(false, cx);
        }
        self.overlays.info_scroll.set_offset(Default::default());
        if self.playback_view().kind() != Some(Kind::Photo) {
            self.stop_slideshow();
        }
        self.chrome.feedback.dismiss_media_toast();
        self.refresh_annotations(cx);
        {
            let vp = self.active_mut();
            vp.drag_origin = None;
            vp.pending_win_drag_origin = None;
            vp.pending_click_origin = None;
        }
        self.chrome.render.reset();
        self.chrome.scrub.seeking = false;
        self.chrome.scrub.seek_preview_ratio = None;
        self.chrome.scrub.seek_preview_timeout = None;
        self.chrome.scrub.timeline_hover = false;
        self.video_preview.clear_hover();
        self.sync_favorite_scan_handle();
        self.scan_visible_favorites(cx);
        self.scroll_directory_to_current();
        self.sync_photo_load_ui(cx);
        self.sync_now_playing(true, cx);
        self.announce_plugin_media_if_loaded(cx);
        let wid = self.window_id;
        cx.defer(move |cx| {
            WindowManager::broadcast_store_sync(wid, cx);
            WindowManager::maybe_flush_deferred_github_updates(cx);
        });
        if self.overlays.info_open {
            self.app
                .playback_mut()
                .refresh_cached_stats(true, Instant::now());
        }
        if self.settings().privacy_mode && self.catalog().active_source().is_local() {
            platform::clear_os_recent_documents();
        }
        self.sync_viewport_effects(cx);
        self.photos.reusable = !self.settings().privacy_mode;
    }

    fn sync_photo_load_ui(&mut self, cx: &mut Context<Self>) {
        self.ensure_filmstrip_thumbnails(cx);
        if self.playback_view().current().is_some() && self.playback_view().photo_decode_pending() {
            self.schedule_loading_indicator(self.playback().load_generation(), cx);
        }
    }

    pub(super) fn on_media_open_failed_ui(&mut self, cx: &mut Context<Self>) {
        let session = self.playback_view();
        let keep_visual =
            matches!(session.kind(), Some(Kind::Photo | Kind::Video)) && !session.is_failed();
        if !keep_visual {
            self.app.playback_mut().take_pending_photo_actual();
        }
        let had_transform = self.active_mut().finish_failed_open(keep_visual);
        let view = self.active().image;
        self.sync_viewport_effects(cx);
        // Preparation can fail before loadfile, or loadfile itself can fail
        // after the backend has already reset zoom and pan. Restore either
        // outcome once, unless viewport sync already submitted a new transform.
        if had_transform && self.active().image == view {
            self.apply_image_view(cx);
        }
        // The pending selection may have displaced the current thumbnail
        // window. A late decode can also have finished during preparation.
        self.sync_photo_load_ui(cx);
        self.announce_plugin_media_if_loaded(cx);
    }

    pub(in crate::ui) fn finish_media_open_commit(
        &mut self,
        commit: MediaOpenCommit,
        cx: &mut Context<Self>,
    ) {
        self.finish_open_with_view(commit, None, cx);
    }

    fn finish_open_with_view(
        &mut self,
        commit: MediaOpenCommit,
        previous: Option<iris_core::geometry::ImageView>,
        cx: &mut Context<Self>,
    ) {
        match commit {
            MediaOpenCommit::StaleGeneration => return,
            MediaOpenCommit::Opened {
                queued_count,
                flush_idle_subtitles,
            } => {
                if previous.is_some() {
                    self.app.playback_mut().take_pending_photo_actual();
                }
                self.active_mut().image = previous.unwrap_or_default();
                self.on_media_opened_ui(cx);
                if previous.is_some() && self.playback_view().native_photo_rotation().is_none() {
                    self.apply_image_view(cx);
                }
                if flush_idle_subtitles {
                    self.flush_pending_subtitles(cx);
                    let closed_out = self.app.broadcast_plugin_media_closed(Instant::now());
                    self.apply_plugin_outcome(closed_out, None, cx);
                }
                if let Some(count) = queued_count {
                    let q_out = self.app.broadcast_plugin_queue_changed(Instant::now());
                    self.apply_plugin_outcome(q_out, None, cx);
                    let msg = match self.ui_locale() {
                        iris_core::locale::UiLocale::ZhHans => {
                            format!("已加入播放队列 · {count} 个文件")
                        }
                        iris_core::locale::UiLocale::En => {
                            format!("Added {count} files to queue")
                        }
                    };
                    self.show_queue_update(msg, cx);
                }
            }
            MediaOpenCommit::Failed {
                message,
                is_error_toast,
                now_playing,
            } => {
                if self.playback().failed_photo().is_none() {
                    self.stop_slideshow();
                } else {
                    self.catalog_ui.gallery.hide_on_failed_open();
                    self.overlays.info_open = false;
                }
                if let Some(snapshot) = now_playing {
                    self.apply_now_playing_snapshot(snapshot, cx);
                }
                self.sync_favorite_scan_handle();
                self.video_preview.clear_hover();
                self.on_media_open_failed_ui(cx);
                if self.playback().failed_photo().is_none() {
                    self.show_media_toast(message, is_error_toast, cx);
                }
            }
        }
        if self.catalog_ui.sidebar_kb_active {
            self.sync_sidebar_kb_cursor();
        }
        self.notify_ui(cx);
    }

    pub(crate) fn open_paths(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        self.open_paths_in(paths, None, cx);
    }

    pub(crate) fn open_paths_in(
        &mut self,
        paths: Vec<PathBuf>,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        if self.settings().privacy_mode && !paths.is_empty() {
            platform::clear_os_recent_documents();
        }
        let plan = plan_open_paths(paths);
        if let Some(package) = plan.package_to_review {
            self.review_plugin_path(package, window, cx);
        }
        match plan.media_action {
            OpenMediaBatchAction::None => {}
            OpenMediaBatchAction::SinglePath(path) => self.open_path(&path, cx),
            OpenMediaBatchAction::MultiQueue(paths) => self.open_multi_queue(paths, cx),
        }
        let pending = self.media_load_pending();
        if self
            .app
            .playback_mut()
            .enqueue_subtitles(plan.subtitles, pending)
        {
            self.flush_pending_subtitles(cx);
        }
    }

    pub(super) fn media_load_pending(&self) -> bool {
        self.app.has_media_load_pending()
    }

    fn flush_pending_subtitles(&mut self, cx: &mut Context<Self>) {
        let loc = self.ui_locale();
        match self.app.playback_mut().flush_pending_subtitles() {
            SubtitleFlushOutcome::Empty => {}
            SubtitleFlushOutcome::MediaNotReady => {
                self.show_toast(
                    loc.pick(
                        "请先打开视频或音频，再加载字幕",
                        "Open a video or audio file before loading subtitles",
                    ),
                    cx,
                );
            }
            SubtitleFlushOutcome::Loaded { count } => {
                let msg = match loc {
                    iris_core::locale::UiLocale::ZhHans => format!("已请求加载 {count} 个字幕文件"),
                    iris_core::locale::UiLocale::En => {
                        format!("Loading {count} subtitle file(s)")
                    }
                };
                self.show_toast(msg, cx);
            }
            SubtitleFlushOutcome::PartialFailure {
                count,
                failed,
                last_error,
            } => {
                log::warn!("subtitle load failed: {last_error:#}");
                let reason = super::strings::errors::player_action_error(loc, &last_error);
                let msg = match loc {
                    iris_core::locale::UiLocale::ZhHans => {
                        format!("{count} 个字幕文件中有 {failed} 个加载失败 · {reason}")
                    }
                    iris_core::locale::UiLocale::En => {
                        format!("{failed} of {count} subtitle files failed · {reason}")
                    }
                };
                self.show_toast(msg, cx);
            }
        }
    }

    pub(in crate::ui) fn schedule_loading_indicator(
        &self,
        generation: u64,
        cx: &mut Context<Self>,
    ) {
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(LOCAL_LOAD_DELAY).await;
            let _ = this.update(cx, |this, cx| {
                if this
                    .app
                    .playback_mut()
                    .maybe_show_loading_indicator(generation)
                {
                    this.notify_ui(cx);
                }
            });
        })
        .detach();
    }

    pub(crate) fn open_path(&mut self, path: &Path, cx: &mut Context<Self>) {
        let native = self.photos.enabled() && self.active().video.borrow().is_some();
        self.start_local_open(path, native, LocalOpen::Select, cx);
    }

    pub(super) fn switch_photo_backend(&mut self, native: bool, cx: &mut Context<Self>) {
        if let Some(path) = self.playback_view().current().map(Path::to_owned) {
            self.start_local_open(&path, native, LocalOpen::SwitchPhotoBackend, cx);
        }
    }

    fn start_local_open(
        &mut self,
        path: &Path,
        native: bool,
        intent: LocalOpen,
        cx: &mut Context<Self>,
    ) {
        self.end_photo_peek(None, cx);
        let coalesce = self.playback().should_coalesce_photo_open(path);
        if self.settings().privacy_mode {
            platform::clear_os_recent_documents();
        }
        self.cancel_media_loads();
        if intent == LocalOpen::Select {
            self.close_plugin_browse();
            self.save_progress_sync();
            if !self.advance_plugin_media(cx) {
                return;
            }
        }
        self.overlays.close_menus();
        let generation = self.app.begin_local_open(Some(path.to_path_buf()));
        if coalesce {
            self.ensure_filmstrip_thumbnails(cx);
            self.notify_ui(cx);
        }

        cx.spawn(async move |this, cx| {
            // A second loadfile during decode can block on mpv's core lock.
            // Give repeated keys one loading-indicator interval to settle.
            if coalesce {
                let delay = if native {
                    Duration::from_millis(32)
                } else {
                    LOCAL_LOAD_DELAY
                };
                cx.background_executor().timer(delay).await;
            }
            // Check before taking the directory snapshot or probing the file.
            // Commit checks again in case navigation continued during prepare.
            let Ok(Some((path, cached, request))) = this.update(cx, |this, cx| {
                let path = this.playback().pending_path_for(generation)?;
                this.schedule_loading_indicator(generation, cx);
                Some((
                    path.to_owned(),
                    this.catalog().cached_parent_scan(path),
                    ((native || intent == LocalOpen::Select)
                        && this.active().video.borrow().is_some())
                    .then(|| this.photos.request(path)),
                ))
            }) else {
                return;
            };
            let decode_scope = request.as_ref().map(|req| req.scope.clone());
            let (mut prepared, decoded) = cx
                .background_executor()
                .spawn(async move {
                    let prepared = player::prepare(&path, cached);
                    let decoded = match (request, &prepared) {
                        (Some(req), Ok(item)) => req.decode_open(item, native).await,
                        _ => None,
                    };
                    (prepared, decoded)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.playback().pending_path_for(generation).is_none() {
                    return;
                }
                let decoded = decoded
                    .filter(|_| decode_scope.as_ref().is_some_and(|scope| scope.live()))
                    .filter(|result| {
                        prepared
                            .as_mut()
                            .is_ok_and(|item| result.frame.select(item))
                    });
                let view = if intent == LocalOpen::SwitchPhotoBackend {
                    Some(this.active().image)
                } else {
                    prepared
                        .as_ref()
                        .ok()
                        .and_then(|item| this.view_for_photo_turn(item))
                };
                let compare = this.photos.compare_pending.take() == Some(generation);
                let was_comparing = this.photos.comparing();
                let commit = this.app.commit_prepared_local_open(
                    generation,
                    prepared,
                    intent,
                    Instant::now(),
                );
                let opened = matches!(commit, MediaOpenCommit::Opened { .. });
                let reusable = !this.settings().privacy_mode
                    && (intent == LocalOpen::Select || this.photos.reusable);
                if opened && let Some(frame) = decoded {
                    this.install_native_photo(frame, reusable, cx);
                }
                this.finish_open_with_view(commit, view, cx);
                if opened && intent == LocalOpen::SwitchPhotoBackend {
                    this.photos.reusable = reusable;
                }
                if compare && !opened {
                    this.show_toast(
                        this.ui_locale()
                            .pick("此照片无法并排比较", "This photo cannot be compared"),
                        cx,
                    );
                }
                if opened
                    && this.playback_view().kind() == Some(Kind::Photo)
                    && (compare || was_comparing)
                {
                    if this.playback_view().native_photo_rotation().is_none() {
                        this.show_toast(
                            this.ui_locale().pick(
                                "此照片不支持并排比较，已恢复单图",
                                "Comparison unavailable for this photo",
                            ),
                            cx,
                        );
                    } else if compare {
                        this.toggle_photo_compare(cx);
                    }
                }
                if this.playback_view().native_photo_rotation().is_some()
                    && !this.media_load_pending()
                {
                    this.prefetch_photos(cx);
                }
            });
        })
        .detach();
    }

    fn open_multi_queue(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        if self.settings().privacy_mode && !paths.is_empty() {
            platform::clear_os_recent_documents();
        }
        self.cancel_media_loads();
        self.close_plugin_browse();
        self.save_progress_sync();
        if !self.advance_plugin_media(cx) {
            return;
        }
        self.overlays.close_menus();
        let generation = self.app.begin_local_open(paths.first().cloned());
        let native = self.photos.enabled();
        let request = paths
            .first()
            .filter(|_| self.active().video.borrow().is_some())
            .map(|path| self.photos.request(path));
        let scope = request.as_ref().map(|req| req.scope.clone());
        let task = cx.background_executor().spawn(async move {
            let prepared = player::prepare_queue(paths);
            let decoded = match (request, prepared.as_ref()) {
                (Some(req), Ok(item)) => req.decode_open(item, native).await,
                _ => None,
            };
            (prepared, decoded)
        });
        self.schedule_loading_indicator(generation, cx);

        cx.spawn(async move |this, cx| {
            let (mut prepared, decoded) = task.await;
            let _ = this.update(cx, |this, cx| {
                let decoded = decoded
                    .filter(|_| scope.as_ref().is_some_and(|scope| scope.live()))
                    .filter(|result| {
                        prepared
                            .as_mut()
                            .is_ok_and(|item| result.frame.select(item))
                    });
                let commit =
                    this.app
                        .commit_prepared_batch_open(generation, prepared, Instant::now());
                if matches!(commit, MediaOpenCommit::Opened { .. })
                    && let Some(frame) = decoded
                {
                    this.install_native_photo(frame, !this.settings().privacy_mode, cx);
                }
                this.finish_media_open_commit(commit, cx);
            });
        })
        .detach();
    }

    pub(super) fn ensure_filmstrip_thumbnails(&mut self, cx: &mut Context<Self>) {
        self.scan_capture_times(cx);
        if self.gallery_open() {
            self.refresh_gallery(cx);
            return;
        }
        let prioritized = self.app.prioritized_filmstrip_window();
        self.catalog_ui.thumbs.enqueue_window(prioritized);
        self.pump_thumbnail_queue(cx);
    }

    pub(super) fn pump_thumbnail_queue(&mut self, cx: &mut Context<Self>) {
        for (job_id, path) in self.catalog_ui.thumbs.pop_next_batch() {
            let task = cx.background_executor().spawn(async move {
                let decoded = platform::decode_thumbnail(&path, 160);
                (path, decoded)
            });
            cx.spawn(async move |this, cx| {
                let (path, decoded) = task.await;
                let _ = this.update(cx, |this, cx| {
                    let changed = this.catalog_ui.thumbs.finish(job_id, path, decoded);
                    this.pump_thumbnail_queue(cx);
                    if changed
                        && (this.gallery_open()
                            || (this.dock_is_visible() && this.settings().photo_filmstrip))
                    {
                        this.notify_ui(cx);
                    }
                });
            })
            .detach();
        }
    }

    pub(super) fn sync_now_playing(&mut self, force: bool, cx: &mut Context<Self>) {
        if let Some(snapshot) = self
            .app
            .playback_mut()
            .poll_now_playing(force, Instant::now())
        {
            self.apply_now_playing_snapshot(snapshot, cx);
        }
    }

    pub(super) fn apply_now_playing_snapshot(
        &mut self,
        snapshot: Option<NowPlayingSnapshot>,
        cx: &mut Context<Self>,
    ) {
        if platform::IS_MACOS {
            cx.defer(WindowManager::refresh_macos_now_playing);
            return;
        }
        let Some(bridge) = &mut self.media_keys else {
            return;
        };
        let state = self.app.playback_view().state();
        let media = snapshot.as_ref().map(|info| platform::NowPlaying {
            title: Cow::Borrowed(info.title.as_str()),
            is_video: info.is_video,
            state,
        });
        bridge.update_now_playing(media);
    }
}
