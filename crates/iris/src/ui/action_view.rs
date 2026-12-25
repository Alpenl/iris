//! Window, sidebar, overlay, screenshot, and photo-view action handlers.

use std::path::{Path, PathBuf};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use gpui::{Context, PathPromptOptions, Window};
use iris_app::{ActiveSource, OpenOrigin};
use iris_core::library::Kind;
use iris_core::settings::WindowFrame;

use super::WindowShell;
use super::actions::{
    ActivatePreset, CycleAspect, CyclePreset, CycleWindowSize, ExitFullscreen, FitImage,
    FullscreenDisplay1, FullscreenDisplay2, JumpToTime, NewWindow, NextPhoto, OpenCommandPalette,
    OpenFile, OpenFolder, OpenSettings, OpenStreamUrl, PreviousPhoto, RefreshDirectory, RotateCcw,
    RotateCw, TakeScreenshot, ToggleAlwaysOnTop, ToggleDirectory, ToggleFavorite, ToggleFilmstrip,
    ToggleFullscreen, ToggleHFlip, ToggleImageSize, ToggleInfo, TogglePrivacyMode, ToggleSearch,
    ToggleStatsHud, ToggleVFlip, ToggleWindowFrame, TriggerPluginCommand, ZoomIn, ZoomOut,
};
use super::chrome::DirectoryPopup;
use super::state::{
    ActiveOverlayLayer, BrowsePage, BuiltinDialog, EscapeStep, PortableImportPromptMode,
};
use super::window_manager::WindowManager;
use crate::platform;
use crate::platform::photo_transfer::Target;

fn screenshot_directory(target: Option<Target>, custom: &str) -> Option<PathBuf> {
    let dir = match target? {
        Target::Desktop if custom.is_empty() => platform::default_screenshot_dir(),
        Target::Desktop => PathBuf::from(custom),
        #[cfg(feature = "devtools")]
        Target::Isolated { profile, .. } => profile.join("Screenshots"),
    };
    dir.is_absolute().then_some(dir)
}

fn format_screenshot_stamp() -> String {
    let dur = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let total_secs = dur.as_secs() as i64;
    let ms = dur.subsec_millis();
    let days = total_secs.div_euclid(86_400);
    let secs_of_day = total_secs.rem_euclid(86_400);
    let (hour, min, sec) = (
        secs_of_day / 3600,
        (secs_of_day % 3600) / 60,
        secs_of_day % 60,
    );
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { y + 1 } else { y };
    format!("{year:04}{month:02}{day:02}-{hour:02}{min:02}{sec:02}-{ms:03}")
}

impl WindowShell {
    pub(super) fn fullscreen_display_1(
        &mut self,
        _: &FullscreenDisplay1,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.fullscreen_on_display(0, window, cx);
    }

    pub(super) fn fullscreen_display_2(
        &mut self,
        _: &FullscreenDisplay2,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.fullscreen_on_display(1, window, cx);
    }

    pub(in crate::ui) fn fullscreen_on_display(
        &mut self,
        display_index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !platform::IS_WINDOWS || self.has_blocking_overlay() {
            return;
        }
        let primary = cx.primary_display().map(|display| display.id());
        let mut displays = cx.displays();
        displays.sort_by(|a, b| {
            let a_bounds = a.visible_bounds();
            let b_bounds = b.visible_bounds();
            f32::from(a_bounds.origin.x)
                .total_cmp(&f32::from(b_bounds.origin.x))
                .then_with(|| f32::from(a_bounds.origin.y).total_cmp(&f32::from(b_bounds.origin.y)))
        });
        let mut ordered = Vec::with_capacity(displays.len());
        if let Some(primary) = primary {
            ordered.push(primary);
        }
        ordered.extend(
            displays
                .into_iter()
                .map(|display| display.id())
                .filter(|id| Some(*id) != primary),
        );
        let Some(display_id) = ordered.get(display_index).copied() else {
            let loc = self.ui_locale();
            self.show_toast(
                loc.pick(
                    "没有可用的目标显示器",
                    "The requested display is unavailable",
                ),
                cx,
            );
            return;
        };
        let origin_display = window.display(cx).map(|display| display.id());
        let presenter_plan = super::presenter_control::plan_presenter_throw(
            origin_display,
            display_id,
            self.chrome.presenter_origin_display,
        );
        self.overlays.close_menus();
        self.chrome.display_move_task = None;
        let wid = self.window_id;
        let target_num = display_index + 1;

        if !window.is_fullscreen() {
            // Enter fullscreen directly onto `display_id` without moving the windowed HWND
            // off its origin monitor first. That preserves the exact pre-fullscreen restore
            // display, bounds, DPI, and maximized flag across `F12 -> Esc`, `F12 -> F11 -> Esc`,
            // `F11 -> F12 -> Esc`, and maximized throws (#324).
            if !platform::enter_fullscreen_on_display(
                window,
                display_id,
                self.always_on_top_target(),
            ) {
                let loc = self.ui_locale();
                self.show_toast(
                    loc.pick(
                        "无法移动到目标显示器",
                        "Could not move to the requested display",
                    ),
                    cx,
                );
                return;
            }
            self.chrome.geometry.prepare_manual_fullscreen_toggle(false);
            self.record_windowed_display(window, cx);
            platform::sync_window_aspect_lock(window, None);
            match presenter_plan {
                super::presenter_control::PresenterThrowPlan::OpenControl {
                    return_display,
                    ..
                } => {
                    self.chrome.presenter_origin_display = return_display;
                    self.chrome.presenter_target_display_num = Some(target_num);
                    // `on_presenter_fullscreen_changed` opens the Presenter Control Window
                    // once fullscreen finishes settling on the audience screen.
                }
                super::presenter_control::PresenterThrowPlan::CloseControl => {
                    self.chrome.presenter_origin_display = None;
                    self.chrome.presenter_target_display_num = None;
                    cx.defer(move |cx| WindowManager::close_presenter_control(wid, cx));
                }
            }
            self.notify_ui(cx);
            return;
        }

        let Some(apply_move) = platform::prepare_move_window_to_display(
            window,
            display_id,
            self.always_on_top_target(),
        ) else {
            let loc = self.ui_locale();
            self.show_toast(
                loc.pick(
                    "无法移动到目标显示器",
                    "Could not move to the requested display",
                ),
                cx,
            );
            return;
        };
        let window_handle = self.window_handle;
        let task = cx.spawn(async move |this, cx| {
            // Execute `SetWindowPos` outside GPUI's `App`/`Window` borrow so synchronous
            // `WM_MOVE`/`WM_SIZE`/`WM_DPICHANGED` callbacks can run `Window::bounds_changed`.
            let moved = apply_move();
            let _ = window_handle.update(cx, |_, window, app| {
                let _ = this.update(app, |this, cx| {
                    this.chrome.display_move_task = None;
                    if !moved {
                        let loc = this.ui_locale();
                        this.show_toast(
                            loc.pick(
                                "无法移动到目标显示器",
                                "Could not move to the requested display",
                            ),
                            cx,
                        );
                        return;
                    }
                    match presenter_plan {
                        super::presenter_control::PresenterThrowPlan::OpenControl {
                            control_display,
                            return_display,
                        } => {
                            this.chrome.presenter_origin_display = return_display;
                            this.chrome.presenter_target_display_num = Some(target_num);
                            // Moving a fullscreen window across displays leaves the pointer on
                            // the previous monitor; reconcile hover chrome and open/refocus
                            // the Presenter Control Window on the operator monitor.
                            this.reconcile_pointer_inside_window(window, cx);
                            this.sync_window_and_viewport(window, cx);
                            cx.defer(move |cx| {
                                WindowManager::open_presenter_control(
                                    wid,
                                    control_display,
                                    target_num,
                                    cx,
                                );
                            });
                        }
                        super::presenter_control::PresenterThrowPlan::CloseControl => {
                            this.chrome.presenter_origin_display = None;
                            this.chrome.presenter_target_display_num = None;
                            cx.defer(move |cx| WindowManager::close_presenter_control(wid, cx));
                            // The console that sent this may be closing; keep the keyboard here.
                            window.activate_window();
                            this.reconcile_pointer_inside_window(window, cx);
                            this.sync_window_and_viewport(window, cx);
                        }
                    }
                    this.notify_ui(cx);
                });
            });
        });
        self.chrome.display_move_task = Some(task);
    }

    /// Synchronizes the dual-screen Presenter Control Window with fullscreen transitions (#324).
    /// Returns `true` when fullscreen exit initiates moving the restored windowed player back
    /// onto its original operator display.
    pub(in crate::ui) fn on_presenter_fullscreen_changed(
        &mut self,
        fullscreen: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let wid = self.window_id;
        if fullscreen {
            if let Some(control_display) = self.chrome.presenter_origin_display {
                let target_num = self.chrome.presenter_target_display_num.unwrap_or(2);
                cx.defer(move |cx| {
                    WindowManager::open_presenter_control(wid, control_display, target_num, cx);
                });
            }
            return false;
        }
        let return_display = self.chrome.presenter_origin_display.take();
        self.chrome.presenter_target_display_num = None;
        let window_handle = self.window_handle;
        let Some(return_display) = return_display else {
            cx.defer(move |cx| WindowManager::close_presenter_control(wid, cx));
            return false;
        };
        if window.display(cx).map(|d| d.id()) == Some(return_display) {
            cx.defer(move |cx| {
                WindowManager::close_presenter_control(wid, cx);
                let _ = window_handle.update(cx, |_, window, cx| {
                    window.activate_window();
                    cx.activate(true);
                });
            });
            return false;
        }
        let Some(apply_move) = platform::prepare_move_window_to_display(
            window,
            return_display,
            self.always_on_top_target(),
        ) else {
            cx.defer(move |cx| {
                WindowManager::close_presenter_control(wid, cx);
                let _ = window_handle.update(cx, |_, window, cx| {
                    window.activate_window();
                    cx.activate(true);
                });
            });
            return false;
        };
        cx.defer(move |cx| WindowManager::close_presenter_control(wid, cx));
        let task = cx.spawn(async move |this, cx| {
            let moved = apply_move();
            let _ = window_handle.update(cx, |_, window, app| {
                if moved {
                    window.activate_window();
                    app.activate(true);
                }
                let _ = this.update(app, |this, cx| {
                    this.chrome.display_move_task = None;
                    if moved {
                        this.record_windowed_display(window, cx);
                        this.sync_window_and_viewport(window, cx);
                        this.notify_ui(cx);
                    }
                });
            });
        });
        self.chrome.display_move_task = Some(task);
        true
    }

    /// Exits cross-screen fullscreen presentation from the Presenter Control Window (#324).
    pub(in crate::ui) fn exit_presenter_fullscreen(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if window.is_fullscreen() {
            self.overlays.close_menus();
            self.chrome.geometry.prepare_manual_fullscreen_toggle(true);
            platform::toggle_fullscreen(window, self.always_on_top_target());
        } else {
            self.chrome.presenter_origin_display = None;
            self.chrome.presenter_target_display_num = None;
            let wid = self.window_id;
            cx.defer(move |cx| WindowManager::close_presenter_control(wid, cx));
            self.notify_ui(cx);
        }
    }

    pub(super) fn toggle_favorite(
        &mut self,
        _: &ToggleFavorite,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.playback_view().current_media_uri().is_none() {
            return;
        }
        let loc = self.ui_locale();
        if !self.playback_view().may_share_current_identity() {
            self.show_media_toast(
                loc.pick(
                    "此链接仅用于本次播放，无法收藏",
                    "This session-only link cannot be favorited",
                ),
                false,
                cx,
            );
            return;
        }
        let Some((_, added)) = self.app.toggle_current_favorite() else {
            return;
        };
        if !self.catalog().is_favorite_scan_in_flight() {
            self.catalog_ui.favorite_scan = None;
        }
        self.scan_visible_favorites(cx);
        let wid = self.window_id;
        cx.defer(move |cx| WindowManager::broadcast_store_sync(wid, cx));
        self.notify_ui(cx);
        self.show_media_toast(
            if added {
                loc.pick("已收藏", "Added to Favorites")
            } else {
                loc.pick("已取消收藏", "Removed from Favorites")
            },
            false,
            cx,
        );
    }

    pub(super) fn open_stream_url_action(
        &mut self,
        _: &OpenStreamUrl,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.has_active_modal() {
            return;
        }
        self.open_builtin_dialog(BuiltinDialog::OpenUrl, window, cx);
    }

    pub(super) fn jump_to_time(
        &mut self,
        _: &JumpToTime,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.has_active_modal() {
            return;
        }
        self.overlays.close_app_menu();
        let (kind, loaded, is_live, duration) = {
            let view = self.playback_view();
            let st = view.state();
            (view.kind(), view.is_loaded(), st.is_live, st.duration)
        };
        let loc = self.ui_locale();
        if !matches!(kind, Some(Kind::Video | Kind::Audio)) || !loaded {
            self.show_toast(
                loc.pick("请先打开视频或音频", "Open a video or audio file first"),
                cx,
            );
            return;
        }
        if is_live || !duration.is_finite() || duration <= 0. {
            self.show_toast(
                loc.pick(
                    "当前媒体不支持按时间跳转",
                    "Current media does not support seeking to time",
                ),
                cx,
            );
            return;
        }
        self.open_builtin_dialog(BuiltinDialog::JumpToTime, window, cx);
    }

    pub(super) fn trigger_plugin_command_action(
        &mut self,
        act: &TriggerPluginCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.has_active_modal() {
            return;
        }
        self.overlays.close_menus();
        self.invoke_plugin_command(&act.plugin_id, &act.command_id, window, cx);
    }

    pub(super) fn cycle_preset_action(
        &mut self,
        _: &CyclePreset,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.has_active_modal() {
            return;
        }
        self.overlays.close_menus();
        self.cycle_preset(window, cx);
    }

    pub(super) fn activate_preset_action(
        &mut self,
        act: &ActivatePreset,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.has_active_modal() {
            return;
        }
        self.overlays.close_menus();
        self.activate_preset(&act.id, Some(window), cx);
    }

    pub(super) fn toggle_always_on_top(
        &mut self,
        _: &ToggleAlwaysOnTop,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.overlays.close_app_menu();
        let (pinned, wb) = self.app.workbench_mut().toggle_always_on_top();
        self.apply_workbench_changes(wb, Some(window), cx);
        let loc = self.ui_locale();
        self.show_toast(
            if pinned {
                loc.pick("窗口已置顶", "Always on Top Enabled")
            } else {
                loc.pick("已取消窗口置顶", "Always on Top Disabled")
            },
            cx,
        );
    }

    pub(super) fn toggle_window_frame_action(
        &mut self,
        _: &ToggleWindowFrame,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.overlays.close_app_menu();
        self.toggle_window_frame(Some(window), cx);
        let frameless = self.settings().window_frame == WindowFrame::Frameless;
        let loc = self.ui_locale();
        self.show_toast(
            if frameless {
                loc.pick("无边框窗口", "Frameless Window")
            } else {
                loc.pick("标准窗口", "Standard Window")
            },
            cx,
        );
    }

    pub(super) fn toggle_privacy_mode(
        &mut self,
        _: &TogglePrivacyMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let next = !self.settings().privacy_mode;
        self.set_privacy_mode(next, Some(window), cx);
    }

    pub(super) fn toggle_info(&mut self, _: &ToggleInfo, _: &mut Window, cx: &mut Context<Self>) {
        if self.overlays.toggle_info_card() {
            self.overlays.info_scroll.set_offset(Default::default());
            self.app
                .playback_mut()
                .refresh_cached_stats(true, Instant::now());
            self.refresh_annotations(cx);
        } else {
            self.touch_dock_if_visible(cx);
        }
        self.notify_ui(cx);
    }

    pub(super) fn toggle_stats_hud(
        &mut self,
        _: &ToggleStatsHud,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let can_show = self.playback_view().current_media_uri().is_some()
            && !self.gallery_open()
            && !self.photo_open_failed();
        if !can_show && !self.overlays.stats_hud_open {
            return;
        }
        if self.overlays.toggle_stats_hud() {
            self.app
                .playback_mut()
                .refresh_cached_stats(true, Instant::now());
        }
        self.notify_ui(cx);
    }

    pub(super) fn take_screenshot(
        &mut self,
        _: &TakeScreenshot,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let session = self.playback_view();
        let loc = self.ui_locale();
        if self.gallery_open()
            || self.photos.comparing()
            || self.photo_open_failed()
            || self.photo_animated()
        {
            self.show_toast(
                loc.pick("请先打开一张静态照片", "Open a still photo first"),
                cx,
            );
            return;
        }
        if session.kind() == Some(Kind::Audio) {
            self.show_toast(
                loc.pick(
                    "当前为音频文件，无法截图",
                    "Screenshots are unavailable for audio",
                ),
                cx,
            );
            return;
        }
        if session.current().is_none() && session.current_uri().is_none() {
            return;
        }
        let mut stem = String::new();
        if let Some(name) = session.current().and_then(Path::file_stem) {
            for ch in name
                .to_string_lossy()
                .chars()
                .map(|ch| if ch.is_control() { '_' } else { ch })
            {
                if stem.len() + ch.len_utf8() > 180 {
                    break;
                }
                stem.push(ch);
            }
        } else if let Some(title) = session.current_title() {
            stem.extend(
                title
                    .chars()
                    .take(24)
                    .map(|ch| if ch.is_alphanumeric() { ch } else { '_' }),
            );
        }
        let stem = if stem.is_empty() { "iris" } else { &stem };
        let ext = self.settings().screenshot_format.extension();
        let filename = format!("Iris-{stem}-{}.{ext}", format_screenshot_stamp());
        // Resolve test isolation before either backend can touch a user's folder.
        let unavailable = loc.pick("截图保存目录不可用", "Screenshot folder unavailable");
        let Some(dir) = screenshot_directory(Target::resolve(), &self.settings().screenshot_dir)
        else {
            self.show_error_toast(unavailable, cx);
            return;
        };
        let out = dir.join(filename);
        if session.native_photo_rotation().is_some() {
            self.save_native_screenshot(out, window, cx);
            return;
        }
        if !dir.is_dir() && std::fs::create_dir_all(&dir).is_err() {
            self.show_error_toast(unavailable, cx);
            return;
        }
        let with_subs = self.settings().screenshot_subs;
        let copy_to_clipboard =
            self.settings().screenshot_copy_clipboard && !self.settings().privacy_mode;
        let clipboard = if copy_to_clipboard && window.is_window_active() {
            platform::photo_transfer::Clipboard::snapshot()
        } else {
            None
        };
        let receipt = match self
            .app
            .playback_mut()
            .screenshot(out, with_subs, copy_to_clipboard)
        {
            Ok(receipt) => receipt,
            Err(e) => {
                log::warn!("screenshot failed: {e:#}");
                self.show_error_toast(
                    loc.pick("截图失败，请稍后重试", "Screenshot failed; please retry"),
                    cx,
                );
                return;
            }
        };
        self.register_video_screenshot(receipt, clipboard);
    }

    pub(super) fn cycle_aspect(&mut self, _: &CycleAspect, _: &mut Window, cx: &mut Context<Self>) {
        let out = self.app.playback_mut().cycle_aspect();
        self.apply_playback_action(out, cx);
    }

    pub(super) fn toggle_directory(
        &mut self,
        _: &ToggleDirectory,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.toggle_directory_with_kb(true, window, cx);
    }

    pub(in crate::ui) fn toggle_directory_with_kb(
        &mut self,
        activate_kb: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.has_active_modal() || self.app.active_custom_workbench().is_some() {
            return;
        }
        self.overlays.close_menus();
        if self.page_open() {
            self.toggle_page_column(cx);
            return;
        }
        let opening = !self.sidebar_is_visible();
        if opening {
            self.app.apply_default_sidebar_mode_on_open();
        } else {
            self.on_sidebar_hidden(Some(window), cx);
        }

        self.cancel_edge_hover_dwell();
        let changes = if self.is_fullscreen()
            || (self.opens_sidebar_as_overlay() && !self.settings().directory_open)
        {
            self.overlays.dir_popup = if opening {
                DirectoryPopup::Manual
            } else {
                DirectoryPopup::Hidden
            };
            None
        } else {
            self.overlays.dir_popup = DirectoryPopup::Hidden;
            self.app.workbench_mut().set_docked_directory_open(opening)
        };
        if opening {
            self.sync_exclusive_sidebar_location(cx);
            self.scroll_directory_to_current();
        }
        if opening && activate_kb {
            self.activate_sidebar_kb_nav(cx);
        } else {
            self.catalog_ui.sidebar_kb_active = false;
        }
        self.sync_view_timer(cx);
        self.reconcile_input_focus(window, cx);
        if let Some(changes) = changes {
            self.apply_workbench_changes(changes, Some(window), cx);
        } else {
            self.wake_cursor(cx);
            self.broadcast_workspace_changed_now(Some(window), cx);
            self.notify_ui(cx);
        }
    }

    pub(super) fn toggle_search(
        &mut self,
        _: &ToggleSearch,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.has_active_modal() || self.app.active_custom_workbench().is_some() {
            return;
        }
        self.overlays.close_menus();
        // When search is already visible, close it directly without re-opening a hidden sidebar.
        if self.search_visible() {
            self.text_inputs.search_open = false;
            self.text_inputs.search_input.clear();
            self.clear_directory_search(cx);
            self.focus.focus(window, cx);
            self.notify_ui(cx);
            return;
        }
        self.cancel_edge_hover_dwell();
        self.cancel_inline_plugin_form(Some(window), cx);
        if self.opens_sidebar_as_overlay() {
            self.overlays.dir_popup = DirectoryPopup::Manual;
            self.wake_cursor(cx);
        } else {
            self.overlays.dir_popup = DirectoryPopup::Hidden;
            if let Some(wb) = self.app.workbench_mut().set_docked_directory_open(true) {
                self.apply_workbench_changes(wb, Some(window), cx);
            }
        }
        self.show_browse_page(BrowsePage::Location, cx);
        self.broadcast_workspace_changed_now(Some(window), cx);
        if self.effective_browse_page() == BrowsePage::Location {
            self.text_inputs.search_open = true;
            self.focus_directory_search(window, cx);
        } else {
            self.text_inputs.search_open = false;
            self.text_inputs.search_input.clear();
        }
        self.reconcile_input_focus(window, cx);
        self.notify_ui(cx);
    }

    pub(super) fn refresh_directory(
        &mut self,
        _: &RefreshDirectory,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.has_active_modal() {
            return;
        }
        if let ActiveSource::Plugin(ps) = self.catalog().active_source() {
            let (pid, sid) = (ps.plugin_id.clone(), ps.source_id.clone());
            self.refresh_plugin_source(&pid, &sid, cx);
            return;
        }
        let Some((ticket, load_generation)) = self.app.begin_local_directory_refresh() else {
            return;
        };
        let ticket_scan = ticket.clone();
        let refresh_generation = ticket.generation;
        let task = cx
            .background_executor()
            .spawn(async move { ticket_scan.run_scan() });
        self.catalog_ui.directory_refresh_gen = Some(refresh_generation);
        self.catalog_ui.directory_refresh = Some(cx.spawn(async move |this, cx| {
            let scan = task.await;
            let _ = this.update(cx, |this, cx| {
                let focused = this.catalog_ui.dir_focus_index.and_then(|i| {
                    match this.catalog().rows().get(i)? {
                        iris_app::DirRow::Item(item) => Some(item.uri.clone()),
                        _ => None,
                    }
                });
                let archive_err = match &scan {
                    iris_app::LocalRefreshOutcome::Archive(Err(err)) => {
                        Some(err.localized_message(this.ui_locale()))
                    }
                    _ => None,
                };
                let is_archive = ticket.is_archive;
                let accepted =
                    this.app
                        .finish_local_directory_refresh(&ticket, scan, load_generation);
                // Only the request that installed the current UI handle may clear
                // it. Older completions can arrive after a newer refresh starts.
                if this.catalog_ui.directory_refresh_gen != Some(refresh_generation) {
                    return;
                }
                this.catalog_ui.directory_refresh = None;
                this.catalog_ui.directory_refresh_gen = None;
                if !accepted {
                    if let Some(msg) = archive_err {
                        this.show_error_toast(msg, cx);
                    }
                    return;
                }
                this.catalog_ui.dir_focus_index = focused
                    .as_ref()
                    .and_then(|uri| this.catalog().current_row_index(Some(uri)));
                // A directory refresh can replace a file at the same path.
                // Path-only thumbnail caches must not keep presenting pixels
                // decoded from the previous file contents.
                this.catalog_ui.thumbs.clear();
                this.video_preview.clear_caches();
                if this.catalog_ui.sidebar_kb_active {
                    this.request_playlist_preview_for_focus(cx);
                }
                this.scroll_directory_to_current();
                this.ensure_filmstrip_thumbnails(cx);
                this.notify_ui(cx);
                let loc = this.ui_locale();
                this.show_toast(
                    if is_archive {
                        loc.pick("压缩包已刷新", "Archive Refreshed")
                    } else {
                        loc.pick("目录已刷新", "Folder Refreshed")
                    },
                    cx,
                );
            });
        }));
    }

    pub(super) fn open_settings(
        &mut self,
        _: &OpenSettings,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.can_open_host_modal() {
            return;
        }
        self.open_settings_tab(None, Some(window), cx);
        self.reconcile_input_focus(window, cx);
        self.wake_cursor(cx);
        self.notify_ui(cx);
    }

    pub(super) fn open_command_palette(
        &mut self,
        _: &OpenCommandPalette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.can_open_host_modal() {
            return;
        }
        let was_dir_open = self.overlays.dir_popup.is_open();
        if self
            .overlays
            .toggle_palette_with_inputs(&mut self.text_inputs)
        {
            self.begin_overlay_focus(window, cx);
            self.finish_overlay_transition_from_dir_popup(was_dir_open, true, Some(window), cx);
            self.text_inputs.palette_input.clear();
            self.overlays.palette_index = 0;
            self.text_inputs.palette_focus.focus(window, cx);
        }
        self.reconcile_input_focus(window, cx);
        self.wake_cursor(cx);
        self.notify_ui(cx);
    }

    pub(super) fn toggle_fullscreen(
        &mut self,
        _: &ToggleFullscreen,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.overlays.close_menus();
        let currently_fs = window.is_fullscreen();
        if self
            .chrome
            .geometry
            .prepare_manual_fullscreen_toggle(currently_fs)
        {
            self.record_windowed_display(window, cx);
            platform::sync_window_aspect_lock(window, None);
        }
        platform::toggle_fullscreen(window, self.always_on_top_target());
    }

    pub(super) fn cycle_window_size(
        &mut self,
        _: &CycleWindowSize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.perform_window_size_cycle(window, cx);
    }

    pub(super) fn exit_fullscreen(
        &mut self,
        _: &ExitFullscreen,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.handle_escape(window, cx);
    }

    /// Single unified `Esc` dismissal pipeline across workspace, modals, menus, and text inputs.
    pub(in crate::ui) fn handle_escape(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.reconcile_app_menu();
        if self.is_settings_window(window) {
            return self.settings_escape(window, cx);
        }
        // Trusted security surfaces always match `ActiveOverlayLayer` top-down priority.
        match self.top_overlay_layer() {
            Some(ActiveOverlayLayer::HostConsent) => {
                self.cancel_host_consent(window, cx);
                return;
            }
            Some(ActiveOverlayLayer::TrustedWorkbenchModal) => {
                if let Some(kind) = self.trusted_modals.top_kind() {
                    self.dismiss_top_trusted_modal(kind, window, cx);
                }
                return;
            }
            Some(ActiveOverlayLayer::WorkbenchEntryMenu) => {
                self.close_entry_menu(window, cx);
                return;
            }
            _ => {}
        }
        if self
            .app
            .active_custom_workbench()
            .is_some_and(|wb| wb.has_active_drag())
        {
            let _ = self.cancel_workbench_interactions(iris_app::DialCancelReason::EscapeKey, cx);
            return;
        }
        let modal_layer = if self.has_floating_plugin_modal() {
            super::state::PluginModalLayer::Floating
        } else if self.is_active_plugin_modal_inline() || self.catalog_ui.inline_form.is_some() {
            super::state::PluginModalLayer::Inline
        } else {
            super::state::PluginModalLayer::None
        };
        let portable_startup_target = match &self.overlays.dialog {
            Some(BuiltinDialog::PortableConfigImport {
                mode: PortableImportPromptMode::Startup,
                candidate,
            }) if !self.overlays.dialog_in_settings => Some(candidate.target_dir.clone()),
            _ => None,
        };
        let step = self.overlays.dismiss_next_escape(
            &mut self.text_inputs,
            modal_layer,
            self.catalog_ui.source_tab_dropdown_open,
            window.is_fullscreen(),
        );
        if step == EscapeStep::CloseBuiltinDialog
            && let Some(target_dir) = portable_startup_target
        {
            self.record_portable_startup_declined(&target_dir);
        }
        // Plugin cancellation reconciles after the host actually removes the modal.
        if step != EscapeStep::CancelPluginModal {
            self.reconcile_input_focus(window, cx);
        }
        match step {
            EscapeStep::CancelRecording
            | EscapeStep::CloseContextMenu
            | EscapeStep::CloseAppMenu
            | EscapeStep::CloseInfo
            | EscapeStep::LeavePluginDetail => {
                self.wake_cursor(cx);
                self.notify_ui(cx);
            }
            EscapeStep::CancelPluginModal => {
                self.cancel_active_plugin_modal(Some(window), cx);
            }
            EscapeStep::ClosePopover => {
                self.sync_view_timer(cx);
                self.touch_dock_if_visible(cx);
                self.notify_ui(cx);
            }
            EscapeStep::CloseBuiltinDialog
            | EscapeStep::ClosePalette
            | EscapeStep::CloseSettings
            | EscapeStep::BlurSidebarForm => {
                self.sync_view_timer(cx);
                self.wake_cursor(cx);
                self.notify_ui(cx);
            }
            EscapeStep::CloseSourceTabDropdown => {
                self.catalog_ui.source_tab_dropdown_open = false;
                self.wake_cursor(cx);
                self.notify_ui(cx);
            }
            EscapeStep::CloseDirPopup => {
                self.on_sidebar_hidden(Some(window), cx);
                self.wake_cursor(cx);
                self.notify_ui(cx);
            }
            EscapeStep::ClearSearchText | EscapeStep::CloseSearch => {
                self.clear_directory_search(cx);
                self.wake_cursor(cx);
                self.notify_ui(cx);
            }
            EscapeStep::ExitFullscreen | EscapeStep::Noop
                if self.dismiss_tool_picker(window, cx) => {}
            EscapeStep::ExitFullscreen | EscapeStep::Noop if self.photos.comparing() => {
                self.toggle_photo_compare(cx);
            }
            EscapeStep::ExitFullscreen | EscapeStep::Noop
                if !self.sidebar_kb_nav_active() && self.dismiss_gallery_layer(cx) => {}
            EscapeStep::ExitFullscreen => {
                self.catalog_ui.sidebar_kb_active = false;
                self.chrome.geometry.prepare_manual_fullscreen_toggle(true);
                platform::toggle_fullscreen(window, self.always_on_top_target());
            }
            EscapeStep::Noop => {
                if self.sidebar_kb_nav_active() {
                    self.catalog_ui.sidebar_kb_active = false;
                    self.focus.focus(window, cx);
                    self.wake_cursor(cx);
                    self.notify_ui(cx);
                }
            }
        }
    }

    pub(super) fn toggle_image_size(
        &mut self,
        _: &ToggleImageSize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.toggle_image_size_at(None, window, cx);
    }

    pub(super) fn fit_image(&mut self, _: &FitImage, _: &mut Window, cx: &mut Context<Self>) {
        self.app.playback_mut().take_pending_photo_actual();
        let previous = self.active().image;
        self.active_mut().image.reset();
        self.apply_image_change(previous, cx);
    }

    pub(super) fn rotate_cw(&mut self, _: &RotateCw, _: &mut Window, cx: &mut Context<Self>) {
        let label = self.ui_locale().pick("顺时针旋转 90°", "Rotate 90° CW");
        self.rotate_media(90, label, cx);
    }

    pub(super) fn rotate_ccw(&mut self, _: &RotateCcw, _: &mut Window, cx: &mut Context<Self>) {
        let label = self.ui_locale().pick("逆时针旋转 90°", "Rotate 90° CCW");
        self.rotate_media(-90, label, cx);
    }

    fn rotate_media(&mut self, degrees: i64, label: &'static str, cx: &mut Context<Self>) {
        let out = self.app.playback_mut().rotate_media(degrees, label);
        self.apply_playback_action(out, cx);
    }

    pub(super) fn toggle_hflip(&mut self, _: &ToggleHFlip, _: &mut Window, cx: &mut Context<Self>) {
        self.flip_display_axis(true, cx);
    }

    pub(super) fn toggle_vflip(&mut self, _: &ToggleVFlip, _: &mut Window, cx: &mut Context<Self>) {
        self.flip_display_axis(false, cx);
    }

    fn flip_display_axis(&mut self, horizontal: bool, cx: &mut Context<Self>) {
        let out = self.app.playback_mut().flip_display_axis(horizontal);
        self.apply_playback_action(out, cx);
    }

    pub(super) fn next_photo(&mut self, _: &NextPhoto, _: &mut Window, cx: &mut Context<Self>) {
        self.step_photo(1, cx);
    }

    pub(super) fn prev_photo(&mut self, _: &PreviousPhoto, _: &mut Window, cx: &mut Context<Self>) {
        self.step_photo(-1, cx);
    }

    pub(super) fn toggle_filmstrip(
        &mut self,
        _: &ToggleFilmstrip,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.photo_filmstrip_available() {
            self.show_toast(
                self.ui_locale().pick(
                    "请在含多张照片的本地列表中打开照片",
                    "Open a photo in a local list with multiple photos",
                ),
                cx,
            );
            return;
        }
        self.toggle_filmstrip_preference(cx);
    }

    pub(super) fn toggle_filmstrip_preference(&mut self, cx: &mut Context<Self>) {
        let (_, wb) = self.app.workbench_mut().toggle_photo_filmstrip();
        self.ensure_filmstrip_thumbnails(cx);
        self.apply_workbench_changes(wb, None, cx);
    }

    pub(super) fn zoom_in(&mut self, _: &ZoomIn, window: &mut Window, cx: &mut Context<Self>) {
        self.zoom_by_key(0.25, window, cx);
    }

    pub(super) fn zoom_out(&mut self, _: &ZoomOut, window: &mut Window, cx: &mut Context<Self>) {
        self.zoom_by_key(-0.25, window, cx);
    }

    pub(super) fn new_window(&mut self, _: &NewWindow, _: &mut Window, cx: &mut Context<Self>) {
        if self.has_active_modal() {
            return;
        }
        self.overlays.close_menus();
        let wid = self.window_id;
        cx.defer(move |cx| WindowManager::spawn_new_empty_window(Some(wid), cx));
    }

    pub(super) fn open_file(&mut self, _: &OpenFile, window: &mut Window, cx: &mut Context<Self>) {
        if self.has_active_modal() {
            return;
        }
        self.overlays.close_menus();
        let loc = self.ui_locale();
        let mixed = cx.can_select_mixed_files_and_dirs();
        let epoch = self.app.privacy_epoch();
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: mixed,
            multiple: true,
            prompt: Some(loc.pick("打开", "Open").into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await {
                let _ = this.update_in(cx, |this, _window, cx| {
                    if this.app.privacy_epoch() != epoch {
                        return;
                    }
                    let wid = this.window_id;
                    cx.defer(move |cx| {
                        WindowManager::route_open_paths_from_window(
                            wid,
                            OpenOrigin::InAppExplicit,
                            paths,
                            cx,
                        );
                    });
                });
            }
        })
        .detach();
    }

    pub(super) fn open_folder(
        &mut self,
        _: &OpenFolder,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.has_active_modal() {
            return;
        }
        self.overlays.close_menus();
        let loc = self.ui_locale();
        let epoch = self.app.privacy_epoch();
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(loc.pick("打开文件夹", "Open Folder").into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await {
                let _ = this.update_in(cx, |this, _window, cx| {
                    if this.app.privacy_epoch() != epoch {
                        return;
                    }
                    let wid = this.window_id;
                    cx.defer(move |cx| {
                        WindowManager::route_open_paths_from_window(
                            wid,
                            OpenOrigin::InAppExplicit,
                            paths,
                            cx,
                        );
                    });
                });
            }
        })
        .detach();
    }

    pub(in crate::ui) fn prompt_screenshot_dir(&mut self, cx: &mut Context<Self>) {
        let loc = self.ui_locale();
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(
                loc.pick("选择截图保存目录", "Choose Screenshot Folder")
                    .into(),
            ),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else {
                return;
            };
            let Some(dir) = paths.into_iter().next() else {
                return;
            };
            let Some(utf8) = dir.to_str().map(str::to_owned) else {
                let _ = this.update(cx, |this, cx| {
                    let loc = this.ui_locale();
                    this.show_error_toast(
                        loc.pick(
                            "所选目录路径包含无法识别的字符",
                            "Selected folder path contains invalid characters",
                        ),
                        cx,
                    );
                });
                return;
            };
            let _ = this.update(cx, |this, cx| {
                let wb = match this.app.set_screenshot_dir(&utf8) {
                    Ok(wb) => wb,
                    Err(message) => {
                        this.show_error_toast(message, cx);
                        return;
                    }
                };
                this.apply_workbench_changes(wb, None, cx);
                let loc = this.ui_locale();
                this.show_toast(
                    loc.pick("已更新截图保存目录", "Screenshot folder updated"),
                    cx,
                );
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn screenshot_directory_honors_isolation_before_using_a_desktop_destination() {
        let custom = std::env::temp_dir().join("用户截图");
        let path = custom.to_str().unwrap();
        assert_eq!(screenshot_directory(None, ""), None);
        assert_eq!(screenshot_directory(None, path), None);
        assert_eq!(
            screenshot_directory(Some(Target::Desktop), "relative"),
            None
        );
        assert_eq!(
            screenshot_directory(Some(Target::Desktop), path).as_ref(),
            Some(&custom)
        );

        #[cfg(feature = "devtools")]
        for setting in ["", path] {
            let profile = std::env::temp_dir().join("isolated-profile");
            let target = Target::Isolated {
                profile: profile.clone(),
                #[cfg(target_os = "macos")]
                name: String::new(),
            };
            assert_eq!(
                screenshot_directory(Some(target), setting),
                Some(profile.join("Screenshots"))
            );
        }
    }
}
