//! Session event batching, adaptive 0/1/4Hz timeline pixel throttle, on-demand 5Hz
//! plugin `Tick`, two-phase media opening, thumbnail pumping, and progress persistence.

use std::borrow::Cow;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use gpui::{Context, Task, Window};
use iris_app::{
    EofOutcome, LocalOpenIntent, MediaOpenCommit, NowPlayingSnapshot, OpenMediaBatchAction,
    PendingSubtitle, StoreFlushIntent, SubtitleFlushOutcome,
};
use iris_core::library::Kind;
use iris_core::media_uri::MediaUri;
use iris_core::player::{self, SessionUpdate, SubtitleSlot};

use super::WindowShell;
use super::native_photo::LaunchDecode;
use super::views::should_repaint_playback;
use super::window_manager::{LaunchPaths, LocalOpen, WindowManager};
use crate::platform;

const MIN_BAR_TICK_INTERVAL: Duration = Duration::from_millis(250);
const LOCAL_LOAD_DELAY: Duration = Duration::from_millis(150);

impl WindowShell {
    pub(super) fn on_events(&mut self, batch: Vec<SessionUpdate>, cx: &mut Context<Self>) {
        let now = Instant::now();
        let was_decoding_photo = self.playback_view().photo_decode_pending();
        // The presenter owns its pointer capture but seeks the same session.
        let presenter = WindowManager::presenter_control(self.window_id, cx);
        let scrub_seeking = self.chrome.scrub.seeking
            || presenter.is_some_and(|handle| {
                handle.read(cx).is_ok_and(|view| {
                    view.seek_preview(self.playback().committed_generation())
                        .is_some()
                })
            });
        let report = self.app.process_session_updates(batch, scrub_seeking, now);
        let changes = report.changes;
        let mut tick_dirty = false;
        let mut stats_refreshed = false;

        if changes.seeked {
            self.advance_plugin_seek(cx);
        }
        // An acknowledged position in the same batch is the new clock anchor.
        if report.clock_changed {
            self.sync_overlay_clock();
        }
        if changes.seek_settled {
            let pos = self.playback_view().state().time_pos;
            let seek_out = self.app.broadcast_plugin_seeked(pos, now);
            self.apply_plugin_outcome(seek_out, None, cx);
        }
        if changes.loaded_or_reconfigured {
            if was_decoding_photo && self.playback_view().is_loaded() {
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
        if changes.seeked {
            self.cancel_note_jobs_on_seek(cx);
        } else if changes.loaded_or_reconfigured || changes.other_session_changed {
            self.reconcile_note_jobs(cx);
        }
        if changes.loaded_or_reconfigured || changes.other_session_changed {
            self.schedule_sync_window_fit(cx);
        }
        if changes.loaded_or_reconfigured
            || changes.buffering_changed
            || changes.other_session_changed
            || (matches!(changes.media_kind, Some(Kind::Audio))
                && (changes.duration_changed || changes.pause_or_speed_changed))
        {
            self.sync_viewport_effects(cx);
        }
        self.step_highlights(changes.seeked, changes.seek_settled, cx);
        if report.position.is_some()
            || changes.pause_or_speed_changed
            || changes.loaded_or_reconfigured
            || changes.other_session_changed
        {
            self.sync_media_views(cx);
            if report.position.is_some() && !changes.seeked {
                self.sample_stream_levels();
                self.capture_stream_peak(cx);
            }
        }
        self.sync_lyrics(cx);
        if self.lyric_line_changed() {
            tick_dirty = true;
        }
        if changes.loaded_or_reconfigured || changes.audio_track_changed || changes.duration_changed
        {
            self.sync_timeline_curve(cx);
        }
        if report.should_flush_subtitles {
            self.flush_pending_subtitles(cx);
        }
        if report.workbench_synced {
            WindowManager::defer_workbench_sync(self, cx);
        }

        self.sleep_preventer.set_active(report.sleep_prevent_active);
        if report.became_actively_playing {
            WindowManager::defer_claim_active_playback(self.window_id, cx);
        }
        if report.should_flush_progress {
            self.flush_progress_async(cx);
        }

        if (changes.loaded_or_reconfigured || changes.audio_track_changed)
            && self.overlays.stats_overlay_open()
        {
            self.app.playback_mut().refresh_cached_stats(true, now);
            stats_refreshed = true;
        }
        if let Some(t) = report.position {
            if self.overlays.stats_overlay_open()
                && self.app.playback_mut().refresh_stats_if_due(now)
            {
                stats_refreshed = true;
                tick_dirty = true;
            }
            if self.dock_is_visible()
                || changes.media_kind == Some(Kind::Audio)
                || presenter.is_some()
            {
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

        for completed in report.completed_screenshots {
            self.handle_completed_video_screenshot(completed, cx);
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
            self.page_shows_caption(),
        ) {
            self.notify_ui(cx);
        }
    }

    pub(super) fn save_progress_sync(&mut self) {
        // A contended synchronous save leaves the background slot occupied.
        // Its receipt must still arrive to release the slot for the next pause.
        self.app.save_current_progress_sync();
    }

    pub(in crate::ui) fn flush_progress_async(&mut self, cx: &mut Context<Self>) {
        if let Some(intent) = self.app.flush_current_progress() {
            self.spawn_store_flush(intent, cx);
        }
    }

    fn spawn_store_flush(&mut self, intent: StoreFlushIntent, cx: &mut Context<Self>) {
        let work = cx.background_executor().spawn(async move { intent.run() });
        self.catalog_ui.store_flush = Some(cx.spawn(async move |this, cx| {
            let receipt = work.await;
            let _ = this.update(cx, |this, cx| {
                if let Some(next_intent) = this.app.catalog_mut().complete_store_flush(receipt) {
                    this.spawn_store_flush(next_intent, cx);
                } else if !this.catalog().is_store_flush_in_flight() {
                    this.catalog_ui.store_flush = None;
                }
            });
        }));
    }

    pub(super) fn failed_photo_uri(&self) -> Option<MediaUri> {
        let media = self.playback_view();
        self.playback().failed_photo_uri().cloned().or_else(|| {
            (media.kind() == Some(Kind::Photo) && media.is_failed())
                .then(|| media.current_media_uri())
                .flatten()
        })
    }

    pub(super) fn photo_open_failed(&self) -> bool {
        self.failed_photo_uri().is_some()
    }

    /// Resets transient media-scoped UI interactions (viewport drag capture, timeline scrub,
    /// hover preview, workbench dial/bar drag, and media-scoped trusted modals).
    /// When `stopped` is true, also resets image zoom/pan, stops any active slideshow, and
    /// clears native photo viewer state. Returns `true` if a trusted modal was dismissed.
    pub(in crate::ui) fn reset_ui_for_media_stop_or_change(
        &mut self,
        stopped: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        self.reset_note_media();
        // Plugin stops and media replacements can bypass the local open path.
        self.photo_transfer.cancel_current();
        {
            let vp = self.active_mut();
            vp.clear_viewport_gestures();
            if stopped {
                vp.image.reset();
            }
        }
        self.chrome.render.reset();
        self.chrome.scrub.reset_for_media_change();
        let modal_dismissed = self.trusted_modals.clear_media_scoped();
        let _ = self.cancel_workbench_interactions(iris_app::DialCancelReason::MediaChanged, cx);
        self.video_preview.clear_hover();
        self.sync_lyrics(cx);
        self.timeline_curve.stop();
        if stopped {
            self.overlays.close_stats_overlays();
            self.stop_slideshow();
            self.photos.clear_viewer();
            self.audio_cover.clear();
            self.schedule_sync_window_fit(cx);
        }
        modal_dismissed
    }

    pub(super) fn on_playback_stopped_ui(&mut self, cx: &mut Context<Self>) -> bool {
        self.plugin_ui.reset_marker_page();
        let dismissed_modal = self.reset_ui_for_media_stop_or_change(true, cx);
        self.sync_viewport_effects(cx);
        self.sleep_preventer
            .set_active(self.app.playback().should_prevent_sleep());
        self.sync_now_playing(true, cx);
        dismissed_modal
    }

    /// Synchronizes window-local chrome/thumbnail/annotation UI state after `AppModel` has
    /// already committed a media open.
    pub(super) fn on_media_opened_ui(&mut self, cx: &mut Context<Self>) {
        self.close_document(cx);
        let current_uri = self.playback_view().current_media_uri();
        let can_open_gallery = self.can_open_gallery();
        let queue_active = self.app.photo_queue_active();
        self.catalog_ui.gallery.sync_for_media_open(
            current_uri.as_ref(),
            can_open_gallery,
            queue_active,
        );
        self.photos.discard_peek();
        self.audio_cover
            .clear_if_stale(self.playback().committed_generation());
        if self.playback_view().native_photo_rotation().is_some()
            || self.active_audio_cover().is_some()
            || self.chrome.geometry.is_in_music_fit()
        {
            if self.playback_view().native_photo_rotation().is_some() {
                self.catalog_ui.slideshow.photo_ready(Instant::now());
            }
            self.schedule_sync_window_fit(cx);
        }
        self.overlays.info_scroll.set_offset(Default::default());
        if self.playback_view().kind() != Some(Kind::Photo) {
            self.stop_slideshow();
        }
        self.chrome.feedback.dismiss_media_toast();
        self.refresh_annotations(cx);
        self.reset_ui_for_media_stop_or_change(false, cx);
        self.sync_favorite_scan_handle();
        self.scan_visible_favorites(cx);
        self.scroll_directory_to_current();
        self.sync_photo_load_ui(cx);
        let wid = self.window_id;
        if self.app.should_claim_playback_after_open() {
            WindowManager::defer_claim_active_playback(wid, cx);
        }
        self.sync_now_playing(true, cx);
        self.announce_plugin_media_if_loaded(cx);
        cx.defer(move |cx| {
            WindowManager::broadcast_store_sync(wid, cx);
            WindowManager::maybe_flush_deferred_github_updates(cx);
        });
        if self.overlays.stats_overlay_open() {
            self.app
                .playback_mut()
                .refresh_cached_stats(true, Instant::now());
        }
        if self.settings().privacy_mode
            && (self.catalog().active_source().is_local()
                || self.catalog().active_source().is_archive())
        {
            platform::clear_os_recent_documents();
        }
        self.sync_viewport_effects(cx);
        self.photos.set_reusable(!self.settings().privacy_mode);
    }

    fn sync_photo_load_ui(&mut self, cx: &mut Context<Self>) {
        self.ensure_filmstrip_thumbnails(cx);
        if self.playback_view().current_media_uri().is_some()
            && self.playback_view().photo_decode_pending()
        {
            self.schedule_loading_indicator(self.playback().load_generation(), cx);
        }
    }

    pub(super) fn on_media_open_failed_ui(&mut self, cx: &mut Context<Self>) {
        self.close_document(cx);
        self.photos.discard_peek();
        self.photos.clear_pending_compare();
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
        if self.chrome.geometry.is_in_music_fit() {
            self.schedule_sync_window_fit(cx);
        }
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
            MediaOpenCommit::PhotoRecovered => {
                // Preserve the user's view, keep_view, direction, and cache policy.
                // `sync_native_photo` releases only the rejected native plane without
                // wiping album state; a cleared history stays non-reusable.
                let reusable = self.photos.is_reusable() && !self.settings().privacy_mode;
                self.chrome.render.reset();
                self.sync_photo_load_ui(cx);
                let before = self.active().image;
                self.sync_viewport_effects(cx);
                let after = self.active().image;
                if (before.zoom, before.pan) == (after.zoom, after.pan) {
                    self.apply_image_view(cx);
                }
                self.photos.set_reusable(reusable);
            }
            MediaOpenCommit::Opened {
                queued_count,
                flush_idle_subtitles,
            } => {
                if previous.is_some() {
                    self.app.playback_mut().take_pending_photo_actual();
                }
                self.active_mut().image = previous.unwrap_or_default();
                self.on_media_opened_ui(cx);
                if self.playback_view().current().is_some() {
                    self.reveal_local_workbench_media(cx);
                }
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
                if self.playback().failed_photo_uri().is_none() {
                    self.stop_slideshow();
                } else {
                    let queue_active = self.app.photo_queue_active();
                    self.catalog_ui.gallery.hide_on_failed_open(queue_active);
                    self.overlays.close_stats_overlays();
                }
                if let Some(snapshot) = now_playing {
                    self.apply_now_playing_snapshot(snapshot, cx);
                }
                self.sync_favorite_scan_handle();
                self.video_preview.clear_hover();
                self.on_media_open_failed_ui(cx);
                if self.playback().failed_photo_uri().is_none() {
                    self.show_media_toast(message, is_error_toast, cx);
                }
            }
        }
        if self.catalog_ui.sidebar_kb_active {
            self.sync_sidebar_kb_cursor(cx);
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
        self.dispatch_launch_action_now(super::WindowLaunchAction::paths(paths), window, cx);
    }

    pub(super) fn open_launch_paths(
        &mut self,
        paths: LaunchPaths,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        let LaunchPaths { plan, opening } = paths;
        if self.settings().privacy_mode
            && (plan.package_to_review.is_some() || !plan.subtitles.is_empty())
        {
            platform::clear_os_recent_documents();
        }
        if let Some(package) = plan.package_to_review {
            self.review_plugin_path(package, window, cx);
        }
        match plan.media_action {
            OpenMediaBatchAction::None => {}
            OpenMediaBatchAction::Document(path) => self.open_document(path, cx),
            OpenMediaBatchAction::SinglePath(path) => {
                self.start_local_open(&path, LocalOpenIntent::Select, opening, cx)
            }
            OpenMediaBatchAction::MultiQueue(paths) => self.open_multi_queue(paths, cx),
        }
        if plan.ignored_paths > 0 {
            let count = plan.ignored_paths;
            let message = match self.ui_locale() {
                iris_core::locale::UiLocale::ZhHans => {
                    format!("已按首个文件类型打开，跳过 {count} 项")
                }
                iris_core::locale::UiLocale::En => {
                    format!("Used the first file type and skipped {count} item(s)")
                }
            };
            self.show_toast(message, cx);
        }
        let pending = self.media_load_pending();
        let subtitles = plan
            .subtitles
            .into_iter()
            .map(|path| PendingSubtitle {
                path,
                slot: SubtitleSlot::Primary,
            })
            .collect();
        if self
            .app
            .playback_mut()
            .enqueue_subtitles(subtitles, pending)
        {
            self.flush_pending_subtitles(cx);
        }
    }

    pub(super) fn media_load_pending(&self) -> bool {
        self.app.has_media_load_pending()
    }

    pub(in crate::ui) fn flush_pending_subtitles(&mut self, cx: &mut Context<Self>) {
        self.flush_pending_subtitles_with_ignored(0, cx);
    }

    pub(in crate::ui) fn flush_pending_subtitles_with_ignored(
        &mut self,
        ignored: usize,
        cx: &mut Context<Self>,
    ) {
        let loc = self.ui_locale();
        let (outcome, wb) = self.app.flush_pending_subtitles();
        self.apply_workbench_changes(wb, None, cx);
        match outcome {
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
                let msg = match (loc, ignored > 0) {
                    (iris_core::locale::UiLocale::ZhHans, true) => {
                        format!("已请求加载 {count} 个字幕文件（忽略其余 {ignored} 个）")
                    }
                    (iris_core::locale::UiLocale::ZhHans, false) => {
                        format!("已请求加载 {count} 个字幕文件")
                    }
                    (iris_core::locale::UiLocale::En, true) => {
                        format!("Loading {count} subtitle file(s) (ignored {ignored} extra)")
                    }
                    (iris_core::locale::UiLocale::En, false) => {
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
        self.open_paths(vec![path.to_owned()], cx);
    }

    pub(in crate::ui) fn open_archive_entry(
        &mut self,
        archive: &Path,
        entry: &str,
        cx: &mut Context<Self>,
    ) {
        self.open_archive_entry_with_intent(archive, entry, LocalOpenIntent::Select, cx);
    }

    pub(in crate::ui) fn open_archive_entry_with_intent(
        &mut self,
        archive: &Path,
        entry: &str,
        intent: LocalOpenIntent,
        cx: &mut Context<Self>,
    ) {
        self.end_photo_peek(None, cx);
        let uri = MediaUri::archive(archive, entry);
        let coalesce = self.playback().should_coalesce_photo_uri(&uri);
        if self.settings().privacy_mode {
            platform::clear_os_recent_documents();
        }
        self.cancel_media_loads();
        if self.catalog().active_source().is_plugin() {
            self.close_plugin_browse();
        }
        self.save_progress_sync();
        if !self.advance_plugin_media(cx) {
            return;
        }
        self.overlays.close_menus();
        let generation = self.app.begin_local_uri_open(uri, intent);
        if coalesce {
            self.ensure_filmstrip_thumbnails(cx);
            self.notify_ui(cx);
        }

        cx.spawn(async move |this, cx| {
            if coalesce {
                cx.background_executor()
                    .timer(Duration::from_millis(32))
                    .await;
            }
            let Ok(Some(job)) = this.update(cx, |this, cx| {
                let pending = this.playback().pending_uri_for(generation)?.clone();
                let MediaUri::Archive { archive, entry } = &pending else {
                    return None;
                };
                this.schedule_loading_indicator(generation, cx);
                let cached = this.catalog().cached_archive_scan(archive);
                let request = this
                    .active()
                    .video
                    .borrow()
                    .is_some()
                    .then(|| this.photos.request(&pending));
                Some(LocalOpen::spawn_archive(
                    archive.clone(),
                    entry.clone(),
                    cached,
                    request,
                    cx.background_executor(),
                ))
            }) else {
                return;
            };
            let result = job.await;
            let _ = this.update(cx, |this, cx| {
                if this.playback().pending_uri_for(generation).is_none() {
                    return;
                }
                let (prepared, decoded, audio_cover) = result.select();
                let view = prepared
                    .as_ref()
                    .ok()
                    .and_then(|item| this.view_for_photo_turn(item));
                let was_comparing =
                    this.photos.comparing() || this.photos.has_pending_compare(generation);
                let commit =
                    this.app
                        .commit_prepared_local_open(generation, prepared, Instant::now());
                let opened = matches!(
                    commit,
                    MediaOpenCommit::Opened { .. } | MediaOpenCommit::PhotoRecovered
                );
                if opened {
                    let committed = this.playback().committed_generation();
                    this.audio_cover.set(committed, audio_cover);
                    if let Some(frame) = decoded {
                        this.install_native_photo(
                            frame,
                            !this.settings().privacy_mode,
                            Some(generation),
                            cx,
                        );
                    }
                } else {
                    this.photos.clear_pending_compare();
                }
                this.finish_open_with_view(commit, view, cx);
                if opened
                    && was_comparing
                    && this.playback_view().kind() == Some(Kind::Photo)
                    && this.playback_view().native_photo_rotation().is_none()
                {
                    this.show_toast(
                        this.ui_locale().pick(
                            "此照片不支持并排比较，已恢复单图",
                            "Comparison unavailable for this photo",
                        ),
                        cx,
                    );
                }
                if this.playback_view().native_photo_rotation().is_some()
                    && !this.media_load_pending()
                {
                    this.prefetch_photos(cx);
                } else if this.playback_view().kind() == Some(Kind::Photo)
                    && !this.media_load_pending()
                {
                    this.trim_photo_cache();
                }
            });
        })
        .detach();
    }

    /// Switch the active photo to mpv if the GPU surface rejected its native plane.
    pub(super) fn fallback_photo_to_mpv(&mut self, cx: &mut Context<Self>) {
        if let Some(path) = self.playback_view().current().map(Path::to_owned) {
            self.start_local_open(&path, LocalOpenIntent::PhotoFallback, None, cx);
        }
    }

    pub(super) fn start_local_open(
        &mut self,
        path: &Path,
        intent: LocalOpenIntent,
        opening: Option<(LaunchDecode, Task<LocalOpen>)>,
        cx: &mut Context<Self>,
    ) {
        self.end_photo_peek(None, cx);
        let selecting = intent != LocalOpenIntent::PhotoFallback;
        let coalesce = selecting && self.playback().should_coalesce_photo_open(path);
        if self.settings().privacy_mode {
            platform::clear_os_recent_documents();
        }
        self.cancel_media_loads();
        if selecting {
            self.close_plugin_browse();
            self.save_progress_sync();
            if !self.advance_plugin_media(cx) {
                return;
            }
        }
        self.overlays.close_menus();
        let generation = self.app.begin_local_uri_open(MediaUri::from(path), intent);
        let opening = opening.and_then(|(scope, task)| {
            if selecting && self.active().video.borrow().is_some() {
                scope.attach(&mut self.photos);
                Some(task)
            } else {
                // Drop `LaunchDecode` immediately when there is no native video
                // surface so we do not decode and install a plane that must fall back.
                None
            }
        });
        if coalesce {
            self.ensure_filmstrip_thumbnails(cx);
            self.notify_ui(cx);
        }

        cx.spawn(async move |this, cx| {
            // A second loadfile during decode can block on mpv's core lock.
            // Let a short burst of repeated navigation keys settle.
            if coalesce {
                cx.background_executor()
                    .timer(Duration::from_millis(32))
                    .await;
            }
            // Check before scanning or reusing the job started for this window.
            let Ok(Some(job)) = this.update(cx, |this, cx| {
                let path = this.playback().pending_path_for(generation)?;
                this.schedule_loading_indicator(generation, cx);
                Some(opening.unwrap_or_else(|| {
                    let cached = this.catalog().cached_parent_scan(path);
                    let request = (selecting && this.active().video.borrow().is_some())
                        .then(|| this.photos.request(&MediaUri::Local(path.to_owned())));
                    LocalOpen::spawn(path.to_owned(), cached, request, cx.background_executor())
                }))
            }) else {
                return;
            };
            let result = job.await;
            let _ = this.update(cx, |this, cx| {
                if this.playback().pending_path_for(generation).is_none() {
                    return;
                }
                let (prepared, decoded, audio_cover) = result.select();
                let view = prepared
                    .as_ref()
                    .ok()
                    .filter(|_| selecting)
                    .and_then(|item| this.view_for_photo_turn(item));
                let was_comparing =
                    this.photos.comparing() || this.photos.has_pending_compare(generation);
                let commit =
                    this.app
                        .commit_prepared_local_open(generation, prepared, Instant::now());
                let opened = matches!(
                    commit,
                    MediaOpenCommit::Opened { .. } | MediaOpenCommit::PhotoRecovered
                );
                if matches!(commit, MediaOpenCommit::Opened { .. }) {
                    let committed = this.playback().committed_generation();
                    this.audio_cover.set(committed, audio_cover);
                }
                if opened && let Some(frame) = decoded {
                    this.install_native_photo(
                        frame,
                        !this.settings().privacy_mode,
                        Some(generation),
                        cx,
                    );
                } else if !opened {
                    this.photos.clear_pending_compare();
                }
                this.finish_open_with_view(commit, view, cx);
                if opened
                    && was_comparing
                    && this.playback_view().kind() == Some(Kind::Photo)
                    && this.playback_view().native_photo_rotation().is_none()
                {
                    this.show_toast(
                        this.ui_locale().pick(
                            "此照片不支持并排比较，已恢复单图",
                            "Comparison unavailable for this photo",
                        ),
                        cx,
                    );
                }
                if this.playback_view().native_photo_rotation().is_some()
                    && !this.media_load_pending()
                {
                    this.prefetch_photos(cx);
                } else if this.playback_view().kind() == Some(Kind::Photo)
                    && !this.media_load_pending()
                {
                    this.trim_photo_cache();
                }
            });
        })
        .detach();
    }

    fn open_multi_queue(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        self.end_photo_peek(None, cx);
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
        let request = paths
            .first()
            .filter(|_| self.active().video.borrow().is_some())
            .map(|path| self.photos.request(&MediaUri::Local(path.clone())));
        let task = cx
            .background_executor()
            .spawn(async move { LocalOpen::decode(player::prepare_queue(paths), request).await });
        self.schedule_loading_indicator(generation, cx);

        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                let (prepared, decoded, audio_cover) = result.select();
                let commit =
                    this.app
                        .commit_prepared_batch_open(generation, prepared, Instant::now());
                if matches!(commit, MediaOpenCommit::Opened { .. }) {
                    let committed = this.playback().committed_generation();
                    this.audio_cover.set(committed, audio_cover);
                    if let Some(frame) = decoded {
                        this.install_native_photo(
                            frame,
                            !this.settings().privacy_mode,
                            Some(generation),
                            cx,
                        );
                    }
                }
                this.finish_media_open_commit(commit, cx);
                if this.playback_view().native_photo_rotation().is_some()
                    && !this.media_load_pending()
                {
                    this.prefetch_photos(cx);
                } else if this.playback_view().kind() == Some(Kind::Photo)
                    && !this.media_load_pending()
                {
                    this.trim_photo_cache();
                }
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
        for (job_id, uri) in self.catalog_ui.thumbs.pop_next_batch() {
            let task = cx.background_executor().spawn(async move {
                let decoded = platform::decode_thumbnail_uri(&uri, 160);
                (uri, decoded)
            });
            cx.spawn(async move |this, cx| {
                let (uri, decoded) = task.await;
                let _ = this.update(cx, |this, cx| {
                    let changed = this.catalog_ui.thumbs.finish(job_id, uri, decoded);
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
        let view = self.app.playback_view();
        let loaded = view.is_loaded();
        let state = view.state();
        let media = snapshot.as_ref().map(|info| platform::NowPlaying {
            title: Cow::Borrowed(info.title.as_str()),
            is_video: info.is_video,
            loaded,
            state,
        });
        bridge.update_now_playing(media);
    }
}
