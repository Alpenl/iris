//! Main `IrisWindow` shell and `WindowShell` GPUI adapter around [`iris_app::AppModel`]:
//! window/focus lifecycle observers, two-phase native shutdown, and side-effect-free `Render`.
//!
//! ## Five-Layer Input Priority Stack
//! 1. **`ShortcutRecorder`** (`KeyContext: ShortcutRecorder + TextInput` when Settings Shortcuts
//!    recorder is open & focused): captures raw chords before workspace bindings (`Esc` cancels
//!    recording; reserved `⌘⌥⇧R` / `Ctrl+Alt+Shift+R` `ResetAppearance` still passes through).
//! 2. **Active `TextInput`** (`KeyContext: Workspace + TextInput` on search, palette, modal, or
//!    sidebar form field): `!TextInput` firewall blocks single-key and text-editing workspace
//!    shortcuts while IME/typing owns the keystroke (`Esc` peels input/modal via `text_field`).
//! 3. **Modal / Context-Menu / Palette / Overlay `Esc` & `!Modal` Stack** (`KeyContext: Workspace + Modal`
//!    when consent, plugin modal, built-in dialog, settings, palette, context menu, or popover is open):
//!    blocks background workspace chords while `handle_escape` peels exactly one top-most layer in
//!    strict reverse Z-order (`HostConsent > ShortcutRecorder > PluginModal > BuiltinDialog > Palette
//!    > Settings > ContextMenu > Popover > MediaInfo > FullscreenDirPopup > SidebarForm > Search`).
//! 4. **`Workspace` / `Viewport` Keymap** (`KeyContext: Workspace` + `Viewport[media=...]`):
//!    dispatches active scheme (`Modern` / `MpvClassic` / `PotPlayer` / `Iina`) + user overrides
//!    + plugin bindings when unobstructed by layers 1–3.
//! 5. **Fullscreen `Esc` Exit**: reached only after layers 1–3 have zero active overlays or inputs.

mod action_playback;
mod action_view;
mod actions;
mod chrome;
mod context_menu;
mod controls;
#[cfg(any(debug_assertions, feature = "devtools"))]
mod debug_cmd;
mod dialogs;
mod events;
mod info;
mod kit;
mod native_photo;
mod nav;
mod palette;
mod photo_controls;
mod photo_gallery;
mod photo_transfer;
mod plugin_ctrl;
mod plugin_runtime;
mod plugin_ui;
mod popover;
mod settings;
mod sidebar;
mod state;
pub(crate) mod strings;
mod titlebar;
mod updater_ctrl;
mod vfs_ctrl;
mod viewport;
mod viewport_cards;
mod views;
pub(crate) mod window_manager;
mod workbench_ctrl;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::StreamExt;
use gpui::{
    AnyWindowHandle, App, AppContext as _, Context, CursorStyle, Entity, ExternalPaths,
    FocusHandle, InteractiveElement, IntoElement, KeyContext, ParentElement, Pixels, Point, Render,
    RenderImage, Styled, Subscription, Task, WeakEntity, Window, canvas, div,
    prelude::FluentBuilder, px,
};
use iris_api::TitlebarMode;
use iris_app::{
    AppModel, CatalogController, InitialWindowMode, MediaKeyInput, MediaKeyOutcome, OpenOrigin,
    PlaybackController, PlaybackView, PluginController, StartupWorkbench,
    WindowShutdownCoordinator,
};
use iris_core::catalog::SidebarMode;
use iris_core::input::{self, PointerCommand, PointerInput};
use iris_core::keymap::Keymap;
use iris_core::library::Kind;
use iris_core::locale::UiLocale;
use iris_core::media_uri::MediaUri;
use iris_core::player::Session;
use iris_core::settings::{Settings, Side};
use iris_plugin_host::{PluginHost, PluginUpdaterHandle};

pub(crate) use actions::{HideApp, NewWindow, Quit, app_menus, rebind_keys};
pub(crate) use window_manager::{WindowLaunchAction, WindowManager};

use chrome::WindowChromeState;
use kit::text_field::TextInputHub;
use state::{CatalogUiState, OverlayState, VideoPreviewUiState};
use viewport::Viewport;
use views::model_listener;

use crate::platform::{self, MediaKey, MediaKeyBridge, PinchMonitor, SleepPreventer};
use crate::theme::{ActiveLocale, ThemeFonts, ThemeTokens};

/// Window-owned GPUI shell pairing headless [`iris_app::AppModel`] (whose internal fields are all
/// non-`pub`) with window-local focus handles, `VideoSurface`, overlays, and async executor tasks.
pub(in crate::ui) struct WindowShell {
    pub(in crate::ui) window_id: u64,
    #[cfg(any(debug_assertions, feature = "devtools"))]
    pause_dispatches: u64,
    #[cfg(any(debug_assertions, feature = "devtools"))]
    timeline_activity: debug_cmd::TimelineActivity,
    #[cfg(any(debug_assertions, feature = "devtools"))]
    render_probe: Option<std::rc::Rc<std::cell::RefCell<debug_cmd::RenderProbe>>>,
    pub(in crate::ui) app: AppModel,
    window_handle: AnyWindowHandle,
    focus: FocusHandle,
    viewport: Viewport,
    photos: native_photo::NativePhotos,
    photo_transfer: photo_transfer::PhotoTransfer,
    catalog_ui: CatalogUiState,
    overlays: OverlayState,
    text_inputs: TextInputHub,
    chrome: WindowChromeState,
    plugin_ui: plugin_runtime::PluginUiState,
    video_preview: VideoPreviewUiState,
    shutdown: WindowShutdownCoordinator,
    sleep_preventer: SleepPreventer,
    _pinch_monitor: Option<PinchMonitor>,
    media_keys: Option<MediaKeyBridge>,
    pending_launch_action: Option<WindowLaunchAction>,
    _pending_launch_timeout: Option<Task<()>>,
    root_view: Option<WeakEntity<IrisWindow>>,
    _subscriptions: Vec<Subscription>,
    _events: Task<()>,
    _plugin_events: Task<()>,
}

impl WindowShell {
    fn handle_root_key_up(
        &mut self,
        event: &gpui::KeyUpEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.end_photo_peek(Some(&event.keystroke.key), cx);
        self.app.playback_mut().reset_speed_shortcut_ramp();
    }

    #[allow(clippy::too_many_arguments)]
    fn new_shared(
        window_id: u64,
        session: Session,
        plugin_host: Arc<PluginHost>,
        github_updater: Arc<PluginUpdaterHandle>,
        startup: StartupWorkbench,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let now = Instant::now();
        let initial_window = startup.initial_window_state();
        let has_saved_size = startup.settings().remember_window_size
            && startup.settings().window_width.is_some()
            && startup.settings().window_height.is_some();
        let opening_fullscreen = initial_window.mode == InitialWindowMode::Fullscreen;
        let opening_maximized = initial_window.mode == InitialWindowMode::Maximized;
        let (mut app, mut rx, mut plugin_wake_rx) =
            AppModel::open_shared_window(session, plugin_host, github_updater, startup, now)
                .expect("open window app model");
        let ui_locale = app.set_system_locale_tag(platform::system_locale_tag());
        cx.set_global(ActiveLocale(ui_locale));
        let attach_slot = app
            .take_video_attach_slot()
            .expect("initial window video attach slot");
        let (video, video_reset_rx) = match crate::video::attach(window, attach_slot) {
            Ok((v, rx)) => (Some(v), Some(rx)),
            Err(e) => {
                log::error!("video surface failed: {e:#}");
                if WindowManager::has_other_windows(window_id, cx) {
                    window.remove_window();
                } else {
                    cx.quit();
                }
                (None, None)
            }
        };
        if let Some(mut reset_rx) = video_reset_rx {
            cx.spawn(async move |this, cx| {
                while let Some(reset) = reset_rx.next().await {
                    if reset.photo_failed {
                        if this
                            .update(cx, |this, cx| this.sync_native_photo(cx))
                            .is_err()
                        {
                            break;
                        }
                        continue;
                    }
                    let Ok((is_photo, load_gen)) = this.update(cx, |this, _| {
                        (
                            this.playback_view().kind() == Some(Kind::Photo),
                            this.playback().load_generation(),
                        )
                    }) else {
                        break;
                    };
                    if !is_photo {
                        cx.background_executor()
                            .timer(Duration::from_millis(120))
                            .await;
                    }
                    if this
                        .update(cx, |this, cx| {
                            let (zoom, pan) = (this.active().image.zoom, this.active().image.pan);
                            if this.app.recover_after_gpu_reset(
                                load_gen,
                                reset.restored_vid,
                                zoom,
                                pan,
                            ) {
                                this.notify_ui(cx);
                            }
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            })
            .detach();
        }
        let initial_tokens = ThemeTokens::of(cx);
        let initial_shell = app.effective_shell_config();
        platform::sync_window_icon(window);
        platform::sync_window_appearance(window, initial_tokens.is_dark());
        if platform::IS_MACOS {
            let show_tl = opening_fullscreen
                || initial_shell.titlebar != TitlebarMode::Hidden
                || app.settings().directory_open;
            platform::sync_traffic_lights(window, show_tl, f32::from(initial_tokens.titlebar_h));
        }
        if app.settings().always_on_top && !(platform::IS_MACOS && opening_fullscreen) {
            platform::set_always_on_top(window, true);
        }
        if opening_fullscreen || opening_maximized {
            cx.spawn_in(window, async move |this, cx| {
                cx.background_executor().timer(Duration::from_secs(2)).await;
                let _ = this.update_in(cx, |this, window, cx| {
                    let was_pending_fs = this.chrome.geometry.finish_startup_grace();
                    if was_pending_fs
                        && platform::IS_MACOS
                        && !window.is_fullscreen()
                        && this.settings().always_on_top
                    {
                        platform::set_always_on_top(window, true);
                    }
                    this.snapshot_window_state(window, cx);
                });
            })
            .detach();
        }
        let focus = cx.focus_handle();
        let text_inputs = TextInputHub::new(cx);
        focus.focus(window);

        let weak_for_close = cx.weak_entity();
        window.on_window_should_close(cx, move |window, cx| {
            let _ = weak_for_close.update(cx, |this, cx| {
                this.snapshot_window_state(window, cx);
                this.shutdown_with_persist(true);
            });
            WindowManager::on_window_closed(window_id, cx);
            true
        });

        let subscriptions = vec![
            cx.observe_window_bounds(window, |this, window, cx| {
                this.sync_window_and_viewport(window, cx);
            }),
            cx.observe_window_activation(window, |this, window, cx| {
                if window.is_window_active() {
                    let wid = this.window_id;
                    cx.defer(move |cx| WindowManager::on_window_activated(wid, cx));
                } else {
                    if platform::IS_MACOS {
                        this.chrome.titlebar_hover = false;
                    }
                    this.end_photo_peek(None, cx);
                    this.photo_transfer.cancel_current();
                    this.app.playback_mut().reset_speed_shortcut_ramp();
                }
                this.sync_window_and_viewport(window, cx);
                this.notify_ui(cx);
            }),
            cx.on_focus_out(&text_inputs.form_focus, window, |this, _, window, cx| {
                this.reconcile_input_focus(window, cx);
            }),
            cx.on_focus_out(
                &text_inputs.recorder_focus,
                window,
                |this, _, window, cx| {
                    this.reconcile_input_focus(window, cx);
                },
            ),
            cx.on_focus_out(&text_inputs.search_focus, window, |this, _, window, cx| {
                this.reconcile_input_focus(window, cx);
            }),
            cx.on_focus_out(&text_inputs.palette_focus, window, |this, _, window, cx| {
                this.reconcile_input_focus(window, cx);
            }),
        ];

        let events = cx.spawn(async move |this, cx| {
            while let Some(first) = rx.next().await {
                let mut batch = vec![first];
                while let Ok(ev) = rx.try_recv() {
                    batch.push(ev);
                    if batch.len() >= 64 {
                        break;
                    }
                }
                if this
                    .update(cx, |this, cx| this.on_events(batch, cx))
                    .is_err()
                {
                    break;
                }
            }
        });

        let plugin_events = cx.spawn_in(window, async move |this, cx| {
            while plugin_wake_rx.next().await.is_some() {
                if this
                    .update_in(cx, |this, window, cx| this.poll_plugins(window, cx))
                    .is_err()
                {
                    break;
                }
            }
        });

        let pinch_monitor = PinchMonitor::attach(window).map(|(monitor, mut pinch_rx)| {
            cx.spawn(async move |this, cx| {
                while let Some(ev) = pinch_rx.next().await {
                    let ok = this.update(cx, |this, cx| {
                        let pt = Point::new(px(ev.position[0] as f32), px(ev.position[1] as f32));
                        if this.playback_view().kind() == Some(Kind::Photo)
                            && !this.photo_pinch_allowed(pt, cx)
                        {
                            return;
                        }
                        if let Some(PointerCommand::Zoom(delta)) = input::resolve_pointer_input(
                            PointerInput::Pinch(ev.delta),
                            this.input_context(),
                        ) {
                            this.zoom_at(delta, Some(pt), cx);
                        }
                    });
                    if ok.is_err() {
                        break;
                    }
                }
            })
            .detach();
            monitor
        });
        if window.is_fullscreen() {
            platform::sync_fullscreen_shell(window, true, app.settings().always_on_top);
        }

        // On macOS, `attach` returns `None` because `WindowManager` owns the process-wide
        // `MPRemoteCommandCenter` / `MPNowPlayingInfoCenter` bridge; on Windows, SMTC is per-HWND.
        let media_keys = MediaKeyBridge::attach(window).map(|(bridge, mut mk_rx)| {
            cx.spawn(async move |this, cx| {
                while let Some(key) = mk_rx.next().await {
                    let ok = this.update(cx, |this, cx| {
                        this.handle_platform_media_key(key, cx);
                    });
                    if ok.is_err() {
                        break;
                    }
                }
            })
            .detach();
            bridge
        });

        let initial_scale = window.scale_factor() as f64;
        let window_handle = window.window_handle();

        Self {
            window_id,
            #[cfg(any(debug_assertions, feature = "devtools"))]
            pause_dispatches: 0,
            #[cfg(any(debug_assertions, feature = "devtools"))]
            timeline_activity: debug_cmd::TimelineActivity::default(),
            #[cfg(any(debug_assertions, feature = "devtools"))]
            render_probe: None,
            app,
            window_handle,
            focus,
            viewport: Viewport::new(video),
            photos: native_photo::NativePhotos::default(),
            photo_transfer: photo_transfer::PhotoTransfer::default(),
            catalog_ui: CatalogUiState::default(),
            overlays: OverlayState::default(),
            text_inputs,
            chrome: WindowChromeState::new(
                now,
                initial_scale,
                initial_window,
                has_saved_size,
                initial_shell,
            ),
            plugin_ui: plugin_runtime::PluginUiState::default(),
            video_preview: VideoPreviewUiState::default(),
            shutdown: WindowShutdownCoordinator::default(),
            sleep_preventer: SleepPreventer::new(),
            _pinch_monitor: pinch_monitor,
            media_keys,
            pending_launch_action: None,
            _pending_launch_timeout: None,
            root_view: None,
            _subscriptions: subscriptions,
            _events: events,
            _plugin_events: plugin_events,
        }
    }

    pub(super) fn handle_platform_media_key(&mut self, key: MediaKey, cx: &mut Context<Self>) {
        let input = match key {
            MediaKey::Play => MediaKeyInput::Play,
            MediaKey::Pause => MediaKeyInput::Pause,
            MediaKey::Toggle => MediaKeyInput::Toggle,
            MediaKey::Next => MediaKeyInput::Next,
            MediaKey::Prev => MediaKeyInput::Prev,
            MediaKey::Seek(seconds) => MediaKeyInput::Seek(seconds),
        };
        match self.app.playback_mut().handle_media_key(input) {
            MediaKeyOutcome::Ignored | MediaKeyOutcome::Executed => {}
            MediaKeyOutcome::StepQueue { delta } => self.step(delta, true, cx),
            MediaKeyOutcome::Failed(e) => {
                log::warn!("media key command failed: {e:#}");
                let loc = self.ui_locale();
                self.show_error_toast(strings::errors::player_action_error(loc, &e), cx);
            }
        }
    }

    fn finish_startup(
        &mut self,
        launch_action: WindowLaunchAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Record the desktop work area before GPUI's async initial `toggleFullScreen:`, so a
        // fullscreen launch's first exit has Dock-aware bounds.
        self.record_windowed_display(window, cx);
        if self.plugins().active_modal().is_some() {
            self.app.mark_plugin_modal_focus_pending();
        }
        self.sync_plugin_modal_focus(window);
        self.sync_theme_tokens(cx);
        let init_shell = self.effective_shell_config();
        self.chrome.last_titlebar_hidden = init_shell.titlebar == TitlebarMode::Hidden;
        self.chrome.startup_synced = true;
        self.reconcile_plugin_presets(Some(window), cx);
        self.app.rebuild_directory_rows();
        self.sync_favorite_scan_handle();
        self.execute_launch_action(launch_action, Some(window), cx);
        self.sync_view_timer(cx);
        self.sync_window_and_viewport(window, cx);
    }

    fn execute_launch_action(
        &mut self,
        action: WindowLaunchAction,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        let needs_plugin_wait = match &action {
            WindowLaunchAction::MediaUri {
                uri: MediaUri::Plugin { plugin_id, .. },
                ..
            }
            | WindowLaunchAction::Folder {
                uri: MediaUri::Plugin { plugin_id, .. },
                ..
            } => !self.plugins().is_ready(plugin_id),
            WindowLaunchAction::UserUrl { resolver, .. } => {
                resolver != "direct" && self.plugins().list().is_empty()
            }
            _ => false,
        };
        if needs_plugin_wait {
            self.pending_launch_action = Some(action);
            self._pending_launch_timeout = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(Duration::from_secs(2)).await;
                let _ = this.update(cx, |this, cx| {
                    this._pending_launch_timeout = None;
                    if let Some(pending) = this.pending_launch_action.take() {
                        this.dispatch_launch_action_now(pending, None, cx);
                    }
                });
            }));
            return;
        }
        self.dispatch_launch_action_now(action, window, cx);
    }

    pub(super) fn try_dispatch_pending_launch_action(
        &mut self,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        let ready = match self.pending_launch_action.as_ref() {
            None => return,
            Some(
                WindowLaunchAction::MediaUri {
                    uri: MediaUri::Plugin { plugin_id, .. },
                    ..
                }
                | WindowLaunchAction::Folder {
                    uri: MediaUri::Plugin { plugin_id, .. },
                    ..
                },
            ) => self.plugins().is_ready(plugin_id),
            Some(WindowLaunchAction::UserUrl { .. }) => !self.plugins().list().is_empty(),
            Some(_) => true,
        };
        if ready && let Some(action) = self.pending_launch_action.take() {
            self._pending_launch_timeout = None;
            self.dispatch_launch_action_now(action, window, cx);
        }
    }

    fn dispatch_launch_action_now(
        &mut self,
        action: WindowLaunchAction,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        match action {
            WindowLaunchAction::Paths(paths) => self.open_paths_in(paths, window, cx),
            WindowLaunchAction::MediaUri { uri, title } => {
                self.open_media_uri(&uri, title, cx);
            }
            WindowLaunchAction::Folder { uri, folder_id } => match uri {
                MediaUri::Local(path) => self.open_path(&path, cx),
                MediaUri::Plugin {
                    plugin_id,
                    source_id,
                    entry_id,
                } => {
                    let fid = folder_id.or(Some(entry_id));
                    self.browse_plugin_source(&plugin_id, &source_id, fid, None, None, cx);
                    self.set_sidebar_mode(SidebarMode::Browse, cx);
                }
                other => self.open_media_uri(&other, None, cx),
            },
            WindowLaunchAction::UserUrl { url, resolver } => {
                let _ = self.open_user_url(&url, &resolver, cx);
            }
        }
    }

    #[inline]
    pub(in crate::ui) fn playback_view(&self) -> PlaybackView<'_> {
        self.app.playback_view()
    }

    #[inline]
    pub(in crate::ui) fn playback(&self) -> &PlaybackController {
        self.app.playback()
    }

    #[inline]
    pub(in crate::ui) fn catalog(&self) -> &CatalogController {
        self.app.catalog()
    }

    #[inline]
    pub(in crate::ui) fn plugins(&self) -> &PluginController {
        self.app.plugins()
    }

    /// Plugin sidebar panels on screen: only the owner's while an exclusive preset is active.
    pub(in crate::ui) fn visible_sidebar_panels(&self) -> Vec<(&str, &iris_api::SidebarPanel)> {
        let mut panels = self.plugins().sidebar_panels();
        panels.retain(|(pid, _)| self.app.plugin_surface_visible(pid));
        panels
    }

    /// Plugin toolbar buttons on screen: only the owner's while an exclusive preset is
    /// active, and a source plugin's only while its own stream plays.
    pub(in crate::ui) fn visible_toolbar_buttons(&self) -> Vec<(&str, &iris_api::ToolbarButton)> {
        let mut buttons = self.plugins().toolbar_buttons();
        buttons.retain(|(pid, _)| self.plugin_control_visible(pid));
        buttons
    }

    /// Plugin status badges on screen, filtered like [`Self::visible_toolbar_buttons`].
    pub(in crate::ui) fn visible_status_badges(&self) -> Vec<(&str, &iris_api::StatusBadge)> {
        let mut badges = self.plugins().status_badges();
        badges.retain(|(pid, _)| self.plugin_control_visible(pid));
        badges
    }

    fn plugin_control_visible(&self, plugin_id: &str) -> bool {
        self.app.plugin_surface_visible(plugin_id)
            && self.plugins().playback_controls_visible(plugin_id)
    }

    #[inline]
    pub(in crate::ui) fn ui_locale(&self) -> UiLocale {
        self.app.active_ui_locale()
    }

    #[inline]
    pub(in crate::ui) fn settings(&self) -> &Settings {
        self.app.settings()
    }

    #[inline]
    pub(in crate::ui) fn keymap(&self) -> &Keymap {
        self.app.keymap()
    }

    #[inline]
    pub(in crate::ui) fn active(&self) -> &Viewport {
        &self.viewport
    }

    #[inline]
    pub(in crate::ui) fn active_mut(&mut self) -> &mut Viewport {
        &mut self.viewport
    }

    #[inline]
    pub(in crate::ui) fn notify_ui(&self, cx: &mut App) {
        if let Some(root) = self.root_view.as_ref().and_then(WeakEntity::upgrade) {
            cx.notify(root.entity_id());
        }
    }

    pub(in crate::ui) fn sync_viewport_effects(&mut self, cx: &mut Context<Self>) {
        if self.playback_view().kind() == Some(Kind::Photo) && self.image_geometry_ready() {
            let (viewport, media) = self.image_geometry();
            let scale = self.photo_backing_scale();
            let previous = self.active().image;
            // Consume the preference even during a slideshow. Its next photo
            // starts at fit so only an explicit user zoom holds the timer.
            if self.app.playback_mut().take_pending_photo_actual()
                && !self.catalog_ui.slideshow.is_active()
                && self.photo_fits_window()
            {
                self.active_mut()
                    .image
                    .toggle_actual_size(viewport, media, scale);
            } else {
                self.active_mut()
                    .image
                    .sync_photo_viewport(viewport, media, scale);
            }
            self.apply_image_change(previous, cx);
        }
        self.sync_native_photo(cx);
        let t = ThemeTokens::of(cx);
        let pres = self.shell_presentation();
        let inset = if pres.dock_floating && self.chrome.chrome_visible {
            let extra = if pres.floating_dock.margin_bottom > 0. {
                pres.floating_dock.margin_bottom + 6.
            } else {
                8.
            };
            (self.effective_dock_height(t) + extra) as f64
        } else {
            0.
        };
        let rect_h = self.active().rect.get().map(|r| r.0[3]).unwrap_or(0.);
        let height = if self.is_fullscreen() {
            self.chrome.geometry.last_viewport_height().max(rect_h)
        } else {
            rect_h
        };
        self.app.playback_mut().set_subtitle_inset(inset, height);
    }

    #[inline]
    pub(in crate::ui) fn modal_scrim_top(&self, t: ThemeTokens) -> Pixels {
        if self.shell_presentation().docked_titlebar {
            t.titlebar_h
        } else {
            px(0.)
        }
    }

    pub(in crate::ui) fn reconcile_app_menu(&mut self) -> bool {
        if self.overlays.app_menu.is_some() && !self.app_menu_visible() {
            self.overlays.close_app_menu();
            true
        } else {
            false
        }
    }

    pub(in crate::ui) fn app_menu_visible(&self) -> bool {
        !platform::IS_MACOS
            && self.overlays.app_menu.is_some()
            && !self.is_fullscreen()
            && !self.has_active_modal()
            && self.overlays.popover.is_none()
            && self.overlays.context_menu.is_none()
            && (!self.windowed_titlebar_hidden()
                || (self.docked_sidebar_open()
                    && self.effective_shell_config().shows_sidebar_entries()))
    }

    pub(in crate::ui) fn show_overlay_titlebar(&self) -> bool {
        self.overlay_titlebar_enabled()
            && !self.has_active_modal()
            && (self.chrome.titlebar_hover
                || self.app_menu_visible()
                || self.overlays.popover == Some(state::PopoverKind::Presets))
    }

    /// Returns `Some(new_title)` only when the desired window title differs from `current`,
    /// avoiding a heap `String` allocation on every steady-state render frame.
    fn window_title_if_changed(&self, current: &str) -> Option<String> {
        let session = self.playback_view();
        let title = session
            .current()
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy())
            .or_else(|| session.current_title().map(std::borrow::Cow::Borrowed))
            .filter(|s| !s.trim().is_empty());
        match title {
            Some(name) => {
                const SUFFIX: &str = " — Iris";
                if current.len() == name.len() + SUFFIX.len()
                    && current.starts_with(name.as_ref())
                    && current.ends_with(SUFFIX)
                {
                    None
                } else {
                    Some(format!("{name}{SUFFIX}"))
                }
            }
            None => (current != "Iris").then(|| "Iris".to_string()),
        }
    }

    pub(in crate::ui) fn blur_modal_form_focus(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.overlays.recording_shortcut.is_some() {
            return;
        }
        let cleared = self.text_inputs.active_form_key.take().is_some();
        let was_form_focused = self.text_inputs.form_focus.is_focused(window);
        if cleared || was_form_focused {
            self.focus.focus(window);
            self.notify_ui(cx);
        }
    }

    pub(in crate::ui) fn sync_macos_traffic_lights(&self, window: &Window, cx: &App) {
        if !platform::IS_MACOS {
            return;
        }
        let t = ThemeTokens::of(cx);
        let visible = self.should_show_macos_traffic_lights();
        platform::sync_traffic_lights(window, visible, f32::from(t.titlebar_h));
    }

    fn schedule_macos_traffic_lights_resync(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !platform::IS_MACOS {
            return;
        }
        // 1. Main-queue async turn (`dispatch_async_f` via ForegroundExecutor): runs strictly
        //    after AppKit's synchronous `windowDidResize:` calls GPUI's `move_traffic_light()`.
        //    Follow up once after a short delay so `windowDidExitFullScreen:` cannot leave
        //    traffic lights visible in hidden-titlebar (`Minimal`) windowed mode.
        self.chrome._traffic_lights_resync = Some(cx.spawn_in(window, async move |this, cx| {
            let _ = this.update_in(cx, |this, window, cx| {
                this.sync_macos_traffic_lights(window, cx);
            });
            cx.background_executor()
                .timer(Duration::from_millis(250))
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.chrome._traffic_lights_resync = None;
                this.sync_macos_traffic_lights(window, cx);
            });
        }));
        // 2. Next-frame safety net (e.g. if `NSFullScreenWindowMask` clears on the next frame).
        let weak = cx.weak_entity();
        window.on_next_frame(move |window, cx| {
            let _ = weak.update(cx, |this, cx| {
                this.sync_macos_traffic_lights(window, cx);
            });
        });
    }

    pub(in crate::ui) fn sync_window_and_viewport(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let vp_size = window.viewport_size();
        let vp_w = f32::from(vp_size.width);
        let vp_h = f32::from(vp_size.height);
        let mut vp_changed = false;
        if vp_w.is_finite() && vp_w > 0. {
            self.chrome.last_viewport_w = vp_w;
            vp_changed = true;
        }
        if vp_h.is_finite() && vp_h > 0. {
            self.chrome.last_viewport_h = vp_h;
            vp_changed = true;
        }
        self.sync_fullscreen(window, cx);
        self.reconcile_app_menu();
        if self.plugins().modal().focus_pending() {
            self.sync_plugin_modal_focus(window);
        }
        if vp_changed && !self.sidebar_floats() && self.overlays.dir_popup.is_open() {
            // Widened past the dock threshold (and non-portrait): docked sidebar takes over.
            self.overlays.dir_popup = chrome::DirectoryPopup::Hidden;
            self.catalog_ui.sidebar_kb_active = false;
            self.catalog_ui.source_tab_dropdown_open = false;
        }
        self.chrome
            .geometry
            .set_viewport_height(f32::from(vp_size.height) as f64);
        let user_resized = self.snapshot_window_state(window, cx);
        let scale = window.scale_factor() as f64;
        self.chrome.geometry.set_scale(scale);
        if let Some(v) = self.active().video.borrow_mut().as_mut() {
            v.set_scale(scale);
        }
        if platform::IS_MACOS {
            self.chrome.traffic_lights_epoch = self.chrome.traffic_lights_epoch.wrapping_add(1);
            self.sync_macos_traffic_lights(window, cx);
            self.schedule_macos_traffic_lights_resync(window, cx);
        }
        self.sync_window_fit(window, cx);
        if user_resized {
            self.schedule_macos_chrome_aspect_settle(window, cx);
        }
        self.reconcile_input_focus(window, cx);
        self.sync_viewport_effects(cx);
    }

    /// Captures final window geometry/mode, runs graceful
    /// shutdown, unregisters from `WindowManager`, and closes only this window.
    pub(super) fn close_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.snapshot_window_state(window, cx);
        self.shutdown_with_persist(true);
        let wid = self.window_id;
        cx.defer(move |cx| WindowManager::on_window_closed(wid, cx));
        window.remove_window();
    }

    fn install_preview_wake_task(
        &mut self,
        wake_rx: Option<futures::channel::mpsc::Receiver<()>>,
        cx: &mut Context<Self>,
    ) {
        if let Some(mut rx) = wake_rx {
            let task = cx.spawn(async move |this, cx| {
                while rx.next().await.is_some() {
                    if this
                        .update(cx, |this, cx| {
                            if this.video_preview.drain_ready_events() {
                                this.notify_ui(cx);
                            }
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            });
            self.video_preview.set_wake_task(task);
        }
    }

    pub(in crate::ui) fn cached_timeline_preview(
        &self,
        path: &Path,
        bucket_sec: u32,
    ) -> Option<Arc<RenderImage>> {
        self.video_preview.cached_hover(path, bucket_sec)
    }

    pub(in crate::ui) fn request_timeline_preview_at(&mut self, x: Pixels, cx: &mut Context<Self>) {
        let (path, duration) = {
            let view = self.playback_view();
            let st = view.state();
            if view.kind() != Some(Kind::Video)
                || st.is_live
                || !st.duration.is_finite()
                || st.duration <= 0.
            {
                return;
            }
            let Some(path) = view.current() else {
                return;
            };
            (path.to_path_buf(), st.duration)
        };
        let Some(b) = self.chrome.probes.progress_bounds.get() else {
            return;
        };
        let width = f32::from(b.size.width);
        if !width.is_finite() || width <= 0. {
            return;
        }
        let local_x = f32::from(x - b.origin.x).clamp(0., width);
        let hover_t = (local_x as f64 / width as f64) * duration;
        let bucket = iris_core::player::quantize_preview_secs(hover_t, duration);
        if self
            .video_preview
            .prepare_hover_request(&path, bucket)
            .is_some()
        {
            return;
        }
        let Some((svc, wake_rx)) = self.video_preview.ensure_service() else {
            return;
        };
        let immediate = svc.request_hover(path, bucket);
        #[cfg(any(debug_assertions, feature = "devtools"))]
        {
            self.timeline_activity.previews += 1;
        }
        self.install_preview_wake_task(wake_rx, cx);
        if let Some(frame) = immediate
            && let Some(img) = state::preview_frame_to_render_image(frame)
        {
            self.video_preview.insert_hover_image(bucket, img);
            self.notify_ui(cx);
        }
    }

    pub(in crate::ui) fn cached_local_video_thumbnail(
        &self,
        path: &Path,
    ) -> Option<Arc<RenderImage>> {
        self.video_preview.cached_thumbnail(path)
    }

    pub(in crate::ui) fn needs_local_video_thumbnail(&self, path: &Path) -> bool {
        self.video_preview.needs_thumbnail(path)
    }

    pub(in crate::ui) fn request_local_video_thumbnails(
        &mut self,
        paths: Vec<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        if paths.is_empty() {
            return;
        }
        let Some((svc, wake_rx)) = self.video_preview.ensure_service() else {
            return;
        };
        let mut ready_now = Vec::new();
        for path in paths {
            if let Some(frame) = svc.cached_thumbnail(&path) {
                ready_now.push((path, frame));
            } else {
                svc.request_thumbnail(path);
            }
        }
        self.install_preview_wake_task(wake_rx, cx);
        let mut updated = false;
        for (path, frame) in ready_now {
            if let Some(img) = state::preview_frame_to_render_image(frame) {
                self.video_preview.insert_thumb_image(path, img);
                updated = true;
            }
        }
        if updated {
            self.notify_ui(cx);
        }
    }

    /// Single explicit window shutdown coordinator used by window close, frameless close buttons,
    /// `WindowManager::shutdown_all_for_quit`, and `Drop` fallback.
    /// Destroys `VideoSurface` strictly BEFORE `Session::shutdown()`.
    pub(super) fn shutdown_with_persist(&mut self, persist_settings: bool) {
        if self.shutdown.is_done() {
            return;
        }
        if self.settings().privacy_mode {
            platform::clear_os_recent_documents();
        }
        self.catalog_ui.store_flush.take();
        self.photos.clear_viewer();
        self.photo_transfer.clear();
        self.video_preview.shutdown();
        self.plugin_ui.inline_svgs.clear_all();
        let window_state_to_save =
            persist_settings.then(|| self.chrome.geometry.shutdown_snapshot());
        let sleep_preventer = &mut self.sleep_preventer;
        let media_keys = &mut self.media_keys;
        let viewport = &self.viewport;
        let _ = self.app.shutdown_with_coordinator_and_persist(
            &mut self.shutdown,
            window_state_to_save,
            persist_settings,
            Instant::now(),
            || sleep_preventer.set_active(false),
            || {
                media_keys.take();
            },
            || drop(viewport.take_video_surface()),
        );
    }
}

impl Drop for WindowShell {
    fn drop(&mut self) {
        self.shutdown_with_persist(false);
    }
}

pub(crate) struct IrisWindow {
    model: Entity<WindowShell>,
    presented_images: state::PresentedImages,
    last_window_title: String,
    last_window_dark: Option<bool>,
    last_macos_traffic_lights: Option<(bool, bool, f32, u64)>,
    light_hover: titlebar::LightHover,
    drag_exit_watch: Option<Task<()>>,
    _appearance_subscription: Subscription,
}

impl IrisWindow {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new_shared(
        window_id: u64,
        session: Session,
        plugin_host: Arc<PluginHost>,
        github_updater: Arc<PluginUpdaterHandle>,
        startup: StartupWorkbench,
        launch_action: WindowLaunchAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let model = cx.new(|cx| {
            WindowShell::new_shared(
                window_id,
                session,
                plugin_host,
                github_updater,
                startup,
                window,
                cx,
            )
        });
        let root_view = Some(cx.weak_entity());
        model.update(cx, |m, cx| {
            m.root_view = root_view;
            m.finish_startup(launch_action, window, cx);
        });
        let appearance_subscription = cx.observe_window_appearance(window, |this, window, cx| {
            this.last_window_dark = None;
            if !platform::IS_MACOS {
                // GPUI Windows calls `configure_dwm_dark_mode` right AFTER `appearance_changed`;
                // defer invalidation + refresh onto the next loop turn so Iris re-applies its own
                // theme polarity after GPUI's `ImmersiveColorSet` handler finishes.
                cx.spawn_in(window, async move |this, cx| {
                    let _ = this.update_in(cx, |this, window, cx| {
                        this.last_window_dark = None;
                        window.refresh();
                        cx.notify();
                    });
                })
                .detach();
            }
            cx.notify();
        });
        Self {
            model,
            presented_images: state::PresentedImages::default(),
            last_window_title: "Iris".to_string(),
            last_window_dark: None,
            last_macos_traffic_lights: None,
            light_hover: Default::default(),
            drag_exit_watch: None,
            _appearance_subscription: appearance_subscription,
        }
    }

    pub(in crate::ui) fn shell_entity(&self) -> Entity<WindowShell> {
        self.model.clone()
    }

    pub(crate) fn open_paths(
        &mut self,
        paths: Vec<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.model
            .update(cx, |m, cx| m.open_paths_in(paths, Some(window), cx));
    }
}

pub(in crate::ui) fn build_root_key_context(
    recording: bool,
    has_blocking_overlay: bool,
    text_input_focused: bool,
) -> KeyContext {
    let mut root_ctx = KeyContext::default();
    if recording {
        root_ctx.add("ShortcutRecorder");
        root_ctx.add("TextInput");
    } else {
        root_ctx.add("Workspace");
        if has_blocking_overlay {
            root_ctx.add("Modal");
        }
        if text_input_focused {
            root_ctx.add("TextInput");
        }
    }
    root_ctx
}

/// Returns whether `haystack` contains `lower_needle` (already lowercased), using a
/// zero-allocation ASCII case-insensitive scan for ASCII needles and a fast exact
/// substring check for CJK / non-ASCII needles before falling back to Unicode lowercasing.
#[inline]
pub(super) fn contains_lowercased_needle(haystack: &str, lower_needle: &str) -> bool {
    if lower_needle.is_empty() {
        return true;
    }
    if lower_needle.is_ascii() {
        let nb = lower_needle.as_bytes();
        let hb = haystack.as_bytes();
        if hb.len() < nb.len() {
            return false;
        }
        let first = nb[0];
        let rest = &nb[1..];
        let last_start = hb.len() - nb.len();
        if first.is_ascii_lowercase() {
            let mut i = 0;
            while i <= last_start {
                if (hb[i] | 0x20) == first
                    && (rest.is_empty() || hb[i + 1..i + nb.len()].eq_ignore_ascii_case(rest))
                {
                    return true;
                }
                i += 1;
            }
        } else {
            let mut pos = 0;
            while pos <= last_start {
                let Some(rel) = hb[pos..=last_start].iter().position(|&b| b == first) else {
                    break;
                };
                let i = pos + rel;
                if rest.is_empty() || hb[i + 1..i + nb.len()].eq_ignore_ascii_case(rest) {
                    return true;
                }
                pos = i + 1;
            }
        }
        // Only two non-ASCII Unicode scalars (`'İ'` U+0130 -> "i\u{0307}", `'K'` U+212A -> "k")
        // produce ASCII bytes under `str::to_lowercase`.
        return !haystack.is_ascii()
            && haystack.contains(['\u{0130}', '\u{212A}'])
            && haystack.to_lowercase().contains(lower_needle);
    }
    if haystack.is_ascii() {
        return false;
    }
    if haystack.contains(lower_needle) {
        return true;
    }
    // Pure CJK / symbol needles contain no lowercase characters (and no U+0307 combining dot
    // produced by `'İ'.to_lowercase()`), so case-folding `haystack` cannot create a match.
    if !lower_needle
        .chars()
        .any(|c| c.is_lowercase() || c == '\u{0307}')
    {
        return false;
    }
    // Check both uppercase and titlecase (`Lt`, e.g. `'ǅ'`, `'ᾈ'`) via `to_lowercase()`.
    haystack.chars().any(|c| {
        let mut lc = c.to_lowercase();
        lc.next() != Some(c) || lc.next().is_some()
    }) && haystack.to_lowercase().contains(lower_needle)
}

/// Returns whether every whitespace-separated lowercased token in `tokens` matches at least
/// one string in `fields` (equivalent to searching space-joined fields, with zero per-item
/// heap allocations).
#[inline]
pub(super) fn fields_match_query_tokens(tokens: &[String], fields: &[&str]) -> bool {
    tokens.iter().all(|tok| {
        fields
            .iter()
            .any(|field| contains_lowercased_needle(field, tok))
    })
}

impl Render for IrisWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let shell = self.model.read(cx);
        let retired = self.presented_images.take_retired(
            &shell.video_preview,
            &shell.catalog_ui.thumbs,
            &shell.plugin_ui.inline_svgs,
        );
        #[cfg(any(debug_assertions, feature = "devtools"))]
        if let Some(probe) = &shell.render_probe
            && probe
                .borrow_mut()
                .sample(Instant::now(), self.presented_images.len(), retired.len())
        {
            window.request_animation_frame();
        }
        if !retired.is_empty() {
            // Schedule from the replacement render. An eviction callback can
            // run before GPUI has stopped replaying the previous scene.
            #[cfg(any(debug_assertions, feature = "devtools"))]
            let probe = shell.render_probe.clone();
            window.on_next_frame(move |window, _| {
                for image in retired {
                    let result = window.drop_image(image);
                    #[cfg(any(debug_assertions, feature = "devtools"))]
                    if let Some(probe) = &probe {
                        probe.borrow_mut().drop_result(result.is_ok());
                    }
                    if let Err(err) = result {
                        log::warn!("could not retire image texture: {err:#}");
                    }
                }
            });
        }
        let live_vp = window.viewport_size();
        let live_vw = f32::from(live_vp.width);
        let live_vh = f32::from(live_vp.height);
        let (update_vw, update_vh, clear_sb_bottom) = {
            let m = self.model.read(cx);
            (
                live_vw.is_finite()
                    && live_vw > 0.
                    && (m.chrome.last_viewport_w - live_vw).abs() > 0.5,
                live_vh.is_finite()
                    && live_vh > 0.
                    && (m.chrome.last_viewport_h - live_vh).abs() > 0.5,
                m.chrome.sidebar_bottom_hover && !m.sidebar_is_visible(),
            )
        };
        if update_vw || update_vh || clear_sb_bottom {
            self.model.update(cx, |m, _| {
                if update_vw {
                    m.chrome.last_viewport_w = live_vw;
                }
                if update_vh {
                    m.chrome.last_viewport_h = live_vh;
                }
                if (update_vw || update_vh) && !m.sidebar_floats() && m.overlays.dir_popup.is_open()
                {
                    // Widened past the dock threshold (and non-portrait): docked sidebar takes over.
                    m.overlays.dir_popup = chrome::DirectoryPopup::Hidden;
                    m.catalog_ui.sidebar_kb_active = false;
                    m.catalog_ui.source_tab_dropdown_open = false;
                }
                if clear_sb_bottom {
                    m.chrome.sidebar_bottom_hover = false;
                }
            });
        }

        if !platform::IS_MACOS
            && !window.is_window_hovered()
            && self.model.read(cx).has_pointer_hover_state()
        {
            self.model
                .update(cx, |m, cx| m.reconcile_pointer_inside_window(window, cx));
        }

        let t = ThemeTokens::of(cx);
        let (updated_title, show_traffic_lights, traffic_lights_epoch, needs_focus_reconcile) = {
            let m = self.model.read(cx);
            let show_tl = platform::IS_MACOS && m.should_show_macos_traffic_lights();
            let reconcile = m.chrome.pending_focus_reconcile
                || (!m.has_host_consent() && m.plugins().modal().focus_pending())
                || (m.has_host_consent() && m.text_inputs.is_any_focused(window));
            (
                m.window_title_if_changed(&self.last_window_title),
                show_tl,
                m.chrome.traffic_lights_epoch,
                reconcile,
            )
        };
        if needs_focus_reconcile {
            let weak = self.model.downgrade();
            window.on_next_frame(move |window, cx| {
                let _ = weak.update(cx, |this, cx| {
                    this.chrome.pending_focus_reconcile = false;
                    this.sync_plugin_modal_focus(window);
                    this.reconcile_input_focus(window, cx);
                    this.notify_ui(cx);
                });
            });
        }
        if let Some(desired_title) = updated_title {
            window.set_window_title(&desired_title);
            self.last_window_title = desired_title;
            self.last_macos_traffic_lights = None;
        }
        let is_dark = t.is_dark();
        if self.last_window_dark != Some(is_dark) {
            platform::sync_window_appearance(window, is_dark);
            self.last_window_dark = Some(is_dark);
        }
        let pin_opacity = if platform::IS_MACOS {
            platform::sync_app_menus();
            let tb_h = f32::from(t.titlebar_h);
            let desired = (
                show_traffic_lights,
                window.is_fullscreen(),
                tb_h,
                traffic_lights_epoch,
            );
            if self.last_macos_traffic_lights != Some(desired) {
                platform::sync_traffic_lights(window, show_traffic_lights, tb_h);
                self.last_macos_traffic_lights = Some(desired);
            }
            // The first move onto a hidden frameless titlebar mounts the controls.
            // Sync after AppKit unhides its buttons, even without another mouse move.
            let hoverable = show_traffic_lights
                && !window.is_fullscreen()
                && self.model.read(cx).chrome.titlebar_hover;
            self.light_hover.update(window, hoverable)
        } else {
            0.
        };

        let has_active_drag = cx.has_active_drag();
        if !has_active_drag {
            self.drag_exit_watch = None;
        } else if self.drag_exit_watch.is_none() {
            // GPUI 0.2.2 clears `cx.active_drag` on `FileDropEvent::Exited` without calling
            // `window.refresh()`; poll briefly while a drag is active so exiting clears the overlay.
            self.drag_exit_watch = Some(cx.spawn_in(window, async move |this, cx| {
                loop {
                    cx.background_executor()
                        .timer(Duration::from_millis(80))
                        .await;
                    let still_active = this
                        .update_in(cx, |this, window, cx| {
                            if cx.has_active_drag() {
                                true
                            } else {
                                this.drag_exit_watch = None;
                                cx.notify();
                                window.refresh();
                                false
                            }
                        })
                        .unwrap_or(false);
                    if !still_active {
                        break;
                    }
                }
            }));
        }

        let m = self.model.read(cx);
        m.chrome.render.record_render();

        let fullscreen = m.is_fullscreen();
        let pres = m.shell_presentation();
        let dock_bottom_docked =
            !fullscreen && pres.dock_visible && !pres.dock_floating && !m.gallery_open();
        let recorder_focused = m.text_inputs.recorder_focus.is_focused(window);
        let recording = m.overlays.is_recording(recorder_focused);
        let probes_reset = m.chrome.probes.clone();

        let root_ctx = build_root_key_context(
            recording,
            m.has_blocking_overlay(),
            m.text_inputs.is_any_focused(window),
        );

        let show_overlay_tb = m.show_overlay_titlebar();
        let show_app_menu = m.app_menu_visible();
        let show_drop_overlay = has_active_drag && !m.has_active_modal();
        let drop_label = if m.app.window_occupancy().is_protected() {
            m.ui_locale().pick(
                "松开以在新窗口打开媒体，或加载字幕",
                "Drop to Open Media in New Window or Load Subtitles",
            )
        } else {
            m.ui_locale()
                .pick("松开以打开媒体或字幕", "Drop to Open Media or Subtitles")
        };

        let root = div()
            .id("root")
            .relative()
            .key_context(root_ctx)
            .on_key_down(model_listener(
                &self.model,
                WindowShell::handle_root_key_down,
            ))
            .on_key_up(model_listener(&self.model, WindowShell::handle_root_key_up))
            .on_any_mouse_down(model_listener(
                &self.model,
                |this, ev: &gpui::MouseDownEvent, window, cx| {
                    if this.overlays.recording_shortcut.is_some()
                        || ev.button != gpui::MouseButton::Left
                    {
                        return;
                    }
                    if this.has_active_modal() {
                        this.blur_modal_form_focus(window, cx);
                        return;
                    }
                    if this.text_inputs.active_form_key.take().is_some() {
                        this.notify_ui(cx);
                    }
                    this.focus.focus(window);
                },
            ))
            .size_full()
            .flex()
            .flex_col()
            .font_family(ThemeFonts::of(cx).ui)
            .text_color(t.text);

        let resizing = m.chrome.resizing_dir.is_some();
        let hide_cursor = fullscreen && !m.cursor_shown() && !m.has_host_consent();
        let dir_open = m.docked_sidebar_open();
        let dir_side = m.settings().directory_side;
        let popover = m.overlays.popover;
        let context_menu = m.overlays.context_menu.clone();
        // The next pointer dispatch hit-tests the last rendered scene, which
        // can briefly differ from the model after keyboard activation.
        #[cfg(any(debug_assertions, feature = "devtools"))]
        m.chrome
            .render
            .context_menu_scene
            .set(context_menu.is_some());
        let settings_open = m.overlays.settings_open;
        let palette_open = m.overlays.palette_open;

        actions::bind_window_actions(root, &self.model)
            .on_drop(model_listener(
                &self.model,
                |this, paths: &ExternalPaths, _window, cx| {
                    if this.has_active_modal() {
                        return;
                    }
                    let wid = this.window_id;
                    let dropped = paths.paths().to_vec();
                    cx.defer(move |cx| {
                        WindowManager::route_open_paths_from_window(
                            wid,
                            OpenOrigin::DropOnWindow,
                            dropped,
                            cx,
                        );
                    });
                },
            ))
            .when(resizing, |d| d.cursor(CursorStyle::ResizeLeftRight))
            .when(hide_cursor, |d| d.cursor(CursorStyle::None))
            // Reset frame layout probes at the start of prepaint so hidden controls report `None`.
            .child(
                canvas(
                    move |_, _, _| probes_reset.reset_frame_anchors(),
                    |_, _, _, _| {},
                )
                .absolute()
                .size(px(0.)),
            )
            .when(pres.docked_titlebar, |d| {
                d.child(titlebar::render_titlebar(
                    &self.model,
                    false,
                    pin_opacity,
                    window,
                    cx,
                ))
            })
            .child({
                let sidebar = (!fullscreen && dir_open).then(|| {
                    sidebar::render_sidebar(&self.model, false, false, window, cx)
                        .into_any_element()
                });
                let player = div()
                    .flex_1()
                    .min_w(px(0.))
                    .h_full()
                    .flex()
                    .flex_col()
                    .child(viewport::render_viewport(&self.model, window, cx))
                    .when(dock_bottom_docked, |d| {
                        d.child(controls::render_dock(&self.model, false, window, cx))
                    })
                    .into_any_element();
                let row = div().flex_1().min_h(px(0.)).flex();
                if dir_side == Side::Left {
                    row.children(sidebar).child(player)
                } else {
                    row.child(player).children(sidebar)
                }
            })
            // Layer 1.5: frameless overlay titlebar or Minimal-mode corner window controls
            // (always below anchored overlays & modals)
            .when(show_overlay_tb, |d| {
                d.child(div().absolute().top_0().left_0().right_0().occlude().child(
                    titlebar::render_titlebar(&self.model, true, pin_opacity, window, cx),
                ))
            })
            .when(self.model.read(cx).show_minimal_window_controls(), |d| {
                d.child(titlebar::render_minimal_window_controls(
                    &self.model,
                    pin_opacity,
                    window,
                    cx,
                ))
            })
            // Layer 2: anchored overlays (Popover, ContextMenu & Windows App Menu) on #root
            .when_some(popover, |d, pop| {
                d.child(popover::render_popover(
                    &self.model,
                    pop,
                    fullscreen,
                    window,
                    cx,
                ))
            })
            .when_some(context_menu, |d, menu| {
                d.child(context_menu::render_context_menu(
                    &self.model,
                    &menu,
                    window,
                    cx,
                ))
            })
            .when(show_app_menu, |d| {
                d.child(titlebar::render_app_menu(&self.model, window, cx))
            })
            // Layer 3: modal shells (scrims anchored below docked titlebar)
            .when(settings_open, |d| {
                d.child(settings::render_settings(&self.model, window, cx))
            })
            .when(palette_open, |d| {
                d.child(palette::render_command_palette(&self.model, window, cx))
            })
            .children(dialogs::render_builtin_dialog(&self.model, window, cx))
            .children(plugin_ui::render_plugin_modal(&self.model, window, cx))
            .children(plugin_runtime::render_host_consent(&self.model, window, cx))
            // Layer 4: feedback (Toast / OSD / loading pill) always on top
            .children(chrome::render_top_pill(&self.model, fullscreen, t, cx))
            // Drop-target affordance & handler mounted above Layer 1.5 `.occlude()` overlay
            // titlebar, suppressed whenever a modal/consent blocks drops.
            .when(show_drop_overlay, |d| {
                let mut tint = t.accent;
                tint.a = 0.12;
                d.child(
                    div()
                        .id("drop-target-overlay")
                        .group("drop-target-overlay")
                        .absolute()
                        .inset_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .border_2()
                        .border_color(t.accent)
                        .bg(tint)
                        .opacity(0.)
                        .drag_over::<ExternalPaths>(|style, _, _, _| style.opacity(1.))
                        .on_drop(model_listener(
                            &self.model,
                            |this, paths: &ExternalPaths, _window, cx| {
                                if this.has_active_modal() {
                                    return;
                                }
                                let wid = this.window_id;
                                let dropped = paths.paths().to_vec();
                                cx.defer(move |cx| {
                                    WindowManager::route_open_paths_from_window(
                                        wid,
                                        OpenOrigin::DropOnWindow,
                                        dropped,
                                        cx,
                                    );
                                });
                            },
                        ))
                        .child(
                            div()
                                .px(px(14.))
                                .py(px(8.))
                                .rounded(t.radius_lg)
                                .bg(t.overlay)
                                .border_1()
                                .border_color(t.accent)
                                .text_size(t.text_md)
                                .text_color(t.text)
                                .child(drop_label),
                        ),
                )
            })
    }
}

#[cfg(test)]
mod contract_tests;
