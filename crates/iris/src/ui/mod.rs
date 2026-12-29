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
//!    when consent, plugin modal, built-in dialog, palette, context menu, or popover is open):
//!    blocks background workspace chords while `handle_escape` peels exactly one top-most layer in
//!    strict reverse Z-order within the player window.
//!    The native Settings window handles its own shortcuts, dialogs, and Escape.
//! 4. **`Workspace` / `Viewport` Keymap** (`KeyContext: Workspace` + `Viewport[media=...]`):
//!    dispatches active scheme (`Modern` / `MpvClassic` / `PotPlayer` / `Iina`) + user overrides
//!    + plugin bindings when unobstructed by layers 1–3.
//! 5. **Fullscreen `Esc` Exit**: reached only after layers 1–3 have zero active overlays or inputs.

mod action_playback;
mod action_view;
mod actions;
mod audio_card;
mod chrome;
mod content_control;
mod context_menu;
#[cfg(any(debug_assertions, feature = "devtools"))]
mod control_preview;
mod controls;
#[cfg(any(debug_assertions, feature = "devtools"))]
mod debug_cmd;
#[cfg(feature = "devtools")]
mod devtools_mock;
mod dialogs;
mod document_viewer;
mod draft;
mod events;
mod focus;
mod info;
mod kit;
mod native_photo;
mod nav;
mod overlays;
mod page;
mod palette;
mod photo_controls;
mod photo_gallery;
mod photo_transfer;
mod plugin_ctrl;
mod plugin_runtime;
use plugin_ui::panels;
mod highlights;
mod plugin_ui;
mod popover;
pub(in crate::ui) mod presenter_control;
mod settings;
mod settings_window;
mod sidebar;
pub(crate) mod startup;
mod state;
pub(crate) mod strings;
mod timeline_curve;
mod titlebar;
mod updater_ctrl;
mod vfs_ctrl;
mod viewport;
mod viewport_cards;
mod views;
mod volume;
pub(crate) mod window_manager;
mod workbench_ctrl;
pub(in crate::ui) mod workbench_view;

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrome::TitlebarState;
use futures::StreamExt;
use gpui::{
    AnyWindowHandle, App, AppContext as _, Context, Entity, ExternalPaths, FocusHandle,
    InteractiveElement, IntoElement, KeyContext, ParentElement, Pixels, Point, Render, RenderImage,
    Styled, Subscription, Task, UniformListScrollHandle, WeakEntity, Window, canvas, div,
    prelude::FluentBuilder, px,
};
use iris_app::{
    AppModel, CatalogController, InitialWindowMode, MediaKeyInput, MediaKeyOutcome, OpenOrigin,
    PlaybackController, PlaybackView, PluginController, StartupWorkbench, WindowOccupancy,
    WindowShutdownCoordinator, drop_media_opens_new_window,
};
use iris_core::catalog::{QueueItem, SidebarMode};
use iris_core::input::{self, PointerCommand, PointerInput};
use iris_core::keymap::Keymap;
use iris_core::library::{self, Kind};
use iris_core::locale::UiLocale;
use iris_core::media_uri::MediaUri;
use iris_core::player::Session;
use iris_core::settings::{MAX_SUB_POS, Settings};
use iris_plugin_host::{PluginHost, PluginUpdaterHandle};

pub(crate) use actions::{HideApp, NewWindow, Quit, app_menus, rebind_keys};
pub(crate) use window_manager::{WindowLaunchAction, WindowManager};

use chrome::WindowChromeState;
use kit::text_field::TextInputHub;
use overlays::OverlayState;
use state::{
    ActiveOverlayLayer, BrowsePage, InlinePluginForm, LiveImageSet, OverlayStackSnapshot,
    ThumbCache, VideoPreviewUiState,
};
use viewport::Viewport;
use views::model_listener;

use crate::platform::{self, MediaKey, MediaKeyBridge, SleepPreventer};
use crate::theme::{ActiveLocale, ThemeFonts, ThemeTokens};

pub(in crate::ui) struct MediaUriDisplay {
    pub(in crate::ui) glyph: crate::assets::Icon,
    pub(in crate::ui) kind: Option<Kind>,
    pub(in crate::ui) setup: Option<&'static str>,
    pub(in crate::ui) remote: bool,
}

fn media_kind_icon(kind: Option<Kind>) -> crate::assets::Icon {
    use crate::assets::Icon;
    match kind {
        Some(Kind::Video) => Icon::Video,
        Some(Kind::Photo) => Icon::Photo,
        Some(Kind::Audio) => Icon::Music,
        None => Icon::Folder,
    }
}

pub(in crate::ui) fn register_scoped_font_slots<'a, B: AsRef<[u8]>>(
    cx: &mut App,
    plugin_id: &str,
    content_digest: [u8; 32],
    generation: u64,
    slots: impl IntoIterator<Item = (&'a str, B)>,
) -> (Option<gpui::SharedString>, Option<gpui::SharedString>) {
    let mut scoped_ui = None;
    let mut scoped_mono = None;
    for (slot, bytes) in slots {
        if let Some(family) = crate::theme::register_scoped_font(
            cx,
            plugin_id,
            content_digest,
            generation,
            slot,
            bytes.as_ref(),
        ) {
            match slot {
                "ui" => scoped_ui = Some(family),
                "mono" => scoped_mono = Some(family),
                _ => {}
            }
        }
    }
    (scoped_ui, scoped_mono)
}

impl LiveImageSet for plugin_ui::InlineSvgCache {
    fn live_image_revision(&self) -> u64 {
        self.image_revision()
    }

    fn for_each_live_image<'a>(&'a self, f: &mut dyn FnMut(&'a Arc<RenderImage>)) {
        for image in self.images() {
            f(image);
        }
    }
}

/// Window-local GPUI handles (`ThumbCache`, virtual-list scroll handle, and background
/// `gpui::Task`s) paired with [`iris_app::CatalogController`].
#[derive(Default)]
pub(in crate::ui) struct CatalogUiState {
    pub(in crate::ui) thumbs: ThumbCache,
    pub(in crate::ui) gallery: photo_gallery::Gallery,
    pub(in crate::ui) dir_scroll: UniformListScrollHandle,
    pub(in crate::ui) dir_focus: Option<nav::DirectoryFocus>,
    pub(in crate::ui) playlist_segment_menu: Option<iris_app::sidebar_pages::PlaylistRowKey>,
    pub(in crate::ui) playlist_jump: Option<iris_app::sidebar_pages::PlaylistRowKey>,
    pub(in crate::ui) playlist_selection: sidebar::playlist::PlaylistSelection,
    pub(in crate::ui) sidebar_kb_active: bool,
    pub(in crate::ui) source_tab_dropdown_open: bool,
    pub(in crate::ui) auto_load_more_key: Option<(u64, iris_app::CatalogPage)>,
    pub(in crate::ui) queue_scroll: UniformListScrollHandle,
    pub(in crate::ui) recent_history_collapsed: bool,
    /// Last 浏览 view the user picked; any catalog navigation since
    /// (`browse_page_gen` ≠ `dir_generation`) shows the location instead.
    pub(in crate::ui) browse_page: BrowsePage,
    pub(in crate::ui) browse_page_gen: u64,
    /// Active or pending inline sidebar form backed by a plugin's declarative modal.
    pub(in crate::ui) inline_form: Option<InlinePluginForm>,
    /// Exclusive-preset plugin whose location was last pulled in, and the
    /// `dir_generation` right after; stops a failing browse from retrying each frame.
    pub(in crate::ui) exclusive_pull: Option<(String, u64)>,
    /// Auto-continue source section (`PlaylistSection::Upcoming`) disclosure preference:
    /// `None` uses `PlaylistView::default_upcoming_expanded` (collapsed by default for regular
    /// local folders; expanded for multi-item plugin playlists and >30-episode number grids
    /// when the manual queue is empty).
    pub(in crate::ui) upcoming_expanded: Option<bool>,
    /// 已播放 section of the playlist page is expanded.
    pub(in crate::ui) played_expanded: bool,
    pub(in crate::ui) slideshow: iris_app::SlideshowState,
    pub(in crate::ui) slideshow_task: Option<gpui::Task<()>>,
    pub(in crate::ui) favorite_scan: Option<gpui::Task<()>>,
    pub(in crate::ui) capture_sort: Option<gpui::Task<()>>,
    pub(in crate::ui) directory_refresh: Option<gpui::Task<()>>,
    /// Catalog generation owning `directory_refresh`. A stale completion must not
    /// clear a newer refresh task that replaced this handle.
    pub(in crate::ui) directory_refresh_gen: Option<u64>,
    pub(in crate::ui) remote_load: Option<gpui::Task<()>>,
    pub(in crate::ui) store_flush: Option<gpui::Task<()>>,
}

/// Startup parameters for constructing an [`IrisWindow`] / [`WindowShell`].
pub(in crate::ui) struct WindowInitSpec {
    pub(in crate::ui) window_id: u64,
    pub(in crate::ui) session: Session,
    pub(in crate::ui) plugin_host: Arc<PluginHost>,
    pub(in crate::ui) plugin_updater: Option<Arc<PluginUpdaterHandle>>,
    pub(in crate::ui) startup: StartupWorkbench,
    pub(in crate::ui) launch_mode: iris_core::safe_mode::LaunchMode,
}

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
    #[cfg(any(debug_assertions, feature = "devtools"))]
    control_preview: Option<Box<control_preview::Preview>>,
    #[cfg(feature = "devtools")]
    pub(in crate::ui) mock_scenario: devtools_mock::MockScenarioState,
    pub(in crate::ui) app: AppModel,
    pub(in crate::ui) window_theme_fonts: ThemeFonts,
    theme_illustration: Option<Arc<RenderImage>>,
    theme_home_art: Option<Arc<RenderImage>>,
    pub(in crate::ui) window_workbench_fonts: Option<ThemeFonts>,
    window_handle: AnyWindowHandle,
    settings_window: Option<AnyWindowHandle>,
    focus: FocusHandle,
    viewport: Viewport,
    document_viewer: document_viewer::DocumentViewerState,
    photos: native_photo::NativePhotos,
    photo_transfer: photo_transfer::PhotoTransfer,
    catalog_ui: CatalogUiState,
    overlays: OverlayState,
    text_inputs: TextInputHub,
    draft_dialog: Option<draft::Dialog>,
    panels: panels::PanelWorkspace,
    chrome: WindowChromeState,
    plugin_ui: plugin_runtime::PluginUiState,
    pub(in crate::ui) workbench_assets: Option<crate::assets::ScopedAssetLease>,
    pub(in crate::ui) trusted_modals: workbench_view::TrustedModalStack,
    pub(in crate::ui) workbench_ui: workbench_view::WorkbenchUiState,
    video_preview: VideoPreviewUiState,
    highlights: highlights::Highlights,
    timeline_curve: timeline_curve::TimelineCurveState,
    audio_cover: state::AudioCoverState,
    lyrics: audio_card::LyricsState,
    shutdown: WindowShutdownCoordinator,
    sleep_preventer: SleepPreventer,
    native_always_on_top: bool,
    macos_floating_grace_pending: bool,
    cursor_hidden: bool,
    url_drop_hover: bool,
    subtitle_drag_pointer: Option<Point<Pixels>>,
    last_macos_traffic_lights: Cell<Option<(bool, bool, f32)>>,
    media_keys: Option<MediaKeyBridge>,
    pending_key_action: Option<gpui::KeyBinding>,
    speed_ramp_key: Option<iris_core::keymap::HeldKey>,
    memory_flush_task: Option<Task<()>>,
    pending_launch_action: Option<WindowLaunchAction>,
    _pending_launch_timeout: Option<Task<()>>,
    root_view: Option<WeakEntity<IrisWindow>>,
    _subscriptions: Vec<Subscription>,
    _events: Task<()>,
    _plugin_events: Task<()>,
}

/// Only the action displayed in this window may consume a pending confirmation.
#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
enum WorkbenchInput {
    Prompt {
        session: u64,
        route: Option<usize>,
        language: Option<&'static str>,
    },
    Entry {
        session: u64,
        selected: Option<usize>,
    },
}

fn held_key(binding: gpui::Keystroke) -> iris_core::keymap::HeldKey {
    let mods = binding.modifiers;
    iris_core::keymap::HeldKey::from_parts(
        binding.key,
        mods.shift,
        mods.control,
        mods.alt,
        mods.platform,
    )
}

impl WindowShell {
    pub(in crate::ui) fn active_audio_cover(&self) -> Option<&platform::DecodedAudioCover> {
        let session = self.playback_view();
        if session.kind() != Some(Kind::Audio) || session.is_failed() {
            return None;
        }
        self.audio_cover
            .current_for(self.playback().committed_generation())
    }

    /// Captures the single declarative snapshot of all active blocking overlay surfaces
    /// used identically by visual rendering, keyboard capture/bubble routing, `Esc`
    /// dismissal, and modal-open guards.
    pub(in crate::ui) fn overlay_stack_snapshot(&self) -> OverlayStackSnapshot {
        OverlayStackSnapshot {
            has_host_consent: self.has_host_consent(),
            has_trusted_workbench_modal: !self.trusted_modals.is_empty(),
            has_workbench_entry_menu: self.workbench_ui.entry_menu.is_some(),
            has_document_confirmation: self.has_document_confirmation(),
            has_floating_plugin_modal: self.has_floating_plugin_modal(),
            has_builtin_dialog: self.overlays.dialog.is_some() && !self.overlays.dialog_in_settings,
            palette_open: self.overlays.palette_open,
            settings_open: false,
            has_context_menu: self.overlays.context_menu.is_some(),
            has_app_menu: self.app_menu_visible(),
            has_popover: self.overlays.popover.is_some(),
        }
    }

    /// Returns the single top-most active blocking overlay layer (if any).
    pub(in crate::ui) fn top_overlay_layer(&self) -> Option<ActiveOverlayLayer> {
        self.overlay_stack_snapshot().top_layer()
    }

    /// Unified modal-open guard blocking Settings, Command Palette, and new BuiltinDialogs
    /// while any higher-priority modal (`BuiltinDialog`, `FloatingPluginModal`,
    /// `WorkbenchEntryMenu`, `TrustedWorkbenchModal`, or `HostConsent`) is active.
    pub(in crate::ui) fn can_open_host_modal(&self) -> bool {
        self.overlay_stack_snapshot().can_open_host_modal()
    }

    /// Unified anchored-menu guard blocking Popovers and Context Menus while any centered
    /// modal (`Palette`, `BuiltinDialog`, `FloatingPluginModal`,
    /// `WorkbenchEntryMenu`, `TrustedWorkbenchModal`, or `HostConsent`) is active.
    pub(in crate::ui) fn can_open_anchored_menu(&self) -> bool {
        self.overlay_stack_snapshot().can_open_anchored_menu()
    }

    /// Closes every overlay (including a floating `dir_popup`), syncing closed overlay
    /// text-input buffers and running unified sidebar-hide teardown whenever `dir_popup`
    /// was open.
    pub(in crate::ui) fn close_all_overlays(
        &mut self,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        self.cancel_edge_hover_dwell();
        let was_dir_open = self.overlays.close_all_with_inputs(&mut self.text_inputs);
        if was_dir_open {
            self.on_sidebar_hidden(window, cx);
        }
        self.sync_secondary_subtitle_titlebar_clearance(cx);
    }

    /// Reconciles sidebar-hosted state (`inline_form`, `sidebar_kb_active`,
    /// `source_tab_dropdown_open`, `active_slider_drag`, view timers) after an overlay
    /// transition that may have hidden a floating `dir_popup`.
    pub(in crate::ui) fn finish_overlay_transition_from_dir_popup(
        &mut self,
        was_dir_open: bool,
        cancel_inline_if_docked: bool,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        if was_dir_open && !self.overlays.dir_popup.is_open() {
            self.on_sidebar_hidden(window, cx);
        } else {
            if cancel_inline_if_docked {
                self.cancel_player_inline_form(window, cx);
            }
            self.clear_plugin_slider_drag();
        }
    }

    /// Unified sidebar-close teardown whenever a docked or floating sidebar hides:
    /// ends the player's inline form, clears keyboard nav / source-tab dropdown / slider drag,
    /// and updates sidebar view timers.
    pub(in crate::ui) fn on_sidebar_hidden(
        &mut self,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        self.cancel_panel_drag();
        self.cancel_edge_hover_dwell();
        self.dismiss_docked_sidebar_menus();
        self.cancel_player_inline_form(window, cx);
        self.catalog_ui.sidebar_kb_active = false;
        self.catalog_ui.source_tab_dropdown_open = false;
        self.clear_plugin_slider_drag();
        self.sync_view_timer(cx);
    }

    /// True when an exclusive-preset (刷剧模式) plugin sidebar needs its first location
    /// pulled in while Browse -> Location is visible.
    pub(in crate::ui) fn needs_exclusive_sidebar_pull(&self) -> bool {
        if self.app.active_custom_workbench().is_some()
            || !self.native_panel_visible(SidebarMode::Browse)
            || self.effective_browse_page() != BrowsePage::Location
        {
            return false;
        }
        let Some(pid) = self.app.exclusive_sidebar_plugin() else {
            return false;
        };
        if matches!(
            self.catalog().active_source(),
            iris_app::ActiveSource::Plugin(ps) if ps.plugin_id == pid
        ) {
            return false;
        }
        let gen_now = self.catalog().dir_generation();
        !self
            .catalog_ui
            .exclusive_pull
            .as_ref()
            .is_some_and(|(p, g)| p == pid && *g == gen_now)
    }

    /// Synchronizes an exclusive-preset plugin's initial sidebar location outside `Render`.
    pub(in crate::ui) fn sync_exclusive_sidebar_location(&mut self, cx: &mut Context<Self>) {
        if self.app.exclusive_sidebar_plugin().is_none() {
            self.catalog_ui.exclusive_pull = None;
            return;
        }
        if !self.needs_exclusive_sidebar_pull() {
            return;
        }
        let Some(pid) = self.app.exclusive_sidebar_plugin().map(str::to_owned) else {
            return;
        };
        self.open_plugin_location(&pid, None, cx);
        // A browse that never starts must not retry on subsequent frames.
        self.catalog_ui.exclusive_pull = Some((pid, self.catalog().dir_generation()));
    }

    /// Balances thread-global Win32 `ShowCursor` / app-global macOS `[NSCursor hide]`
    /// immediately on deactivation, minimize, exit, or drop rather than waiting for `Render`.
    pub(in crate::ui) fn sync_cursor_hidden(&mut self, hide: bool) {
        if hide == self.cursor_hidden {
            return;
        }
        self.cursor_hidden = hide;
        platform::set_cursor_hidden(hide);
    }

    /// Synchronously restores global cursor visibility and titlebar hover state before minimizing.
    pub(in crate::ui) fn minimize_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sync_cursor_hidden(false);
        self.chrome.titlebar_hover = false;
        self.chrome.cursor_visible = true;
        self.sync_secondary_subtitle_titlebar_clearance(cx);
        self.notify_ui(cx);
        window.minimize_window();
    }

    fn handle_root_capture_key_down(
        &mut self,
        event: &gpui::KeyDownEvent,
        rendered_workbench: Option<WorkbenchInput>,
        rendered_consent: Option<&plugin_runtime::ConsentInput>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if matches!(event.keystroke.key.as_str(), "enter" | "escape")
            && (self.consent_input().as_ref() != rendered_consent
                || self.workbench_input() != rendered_workbench)
        {
            self.pending_key_action = None;
            cx.stop_propagation();
            return;
        }
        if self.capture_document_prompt_key(event, window, cx) {
            self.pending_key_action = None;
            return;
        }
        if let Some(binding) = self.pending_key_action.take() {
            if !event.is_held {
                window.dispatch_action(binding.action().boxed_clone(), cx);
            }
            cx.stop_propagation();
            return;
        }
        self.reconcile_app_menu();
        let top = self.top_overlay_layer();
        let recorder_focused = self.text_inputs.recorder_focus.is_focused(window);
        if !top.is_some_and(ActiveOverlayLayer::is_trusted)
            && self.overlays.is_recording(recorder_focused)
        {
            return;
        }
        let mods = &event.keystroke.modifiers;
        if mods.control || mods.alt || mods.platform || mods.function {
            return;
        }
        if event.keystroke.key == "tab"
            && self.app.active_custom_workbench().is_some()
            && top.is_none()
            && !self.text_inputs.is_any_focused(window)
        {
            if mods.shift {
                window.focus_prev(cx);
            } else {
                window.focus_next(cx);
            }
            cx.stop_propagation();
            return;
        }
        if mods.shift {
            return;
        }
        if event.keystroke.key == "enter" {
            let trusted_top = top.is_some_and(ActiveOverlayLayer::is_trusted);
            if event.is_held && trusted_top {
                cx.stop_propagation();
                return;
            }
            if !trusted_top && self.text_inputs.is_any_focused(window) {
                return;
            }
            match top {
                // Destructive replacements require the explicit danger action.
                Some(ActiveOverlayLayer::HostConsent) if self.consent_deletes_data() => {
                    cx.stop_propagation();
                }
                Some(ActiveOverlayLayer::TrustedWorkbenchModal) => {
                    if let Some(kind) = self.trusted_modals.top_kind() {
                        self.confirm_top_trusted_modal(kind, window, cx);
                        cx.stop_propagation();
                    }
                }
                Some(ActiveOverlayLayer::WorkbenchEntryMenu) => {
                    self.confirm_entry_menu(window, cx);
                    cx.stop_propagation();
                }
                _ => {}
            }
        }
    }

    fn confirm_top_trusted_modal(
        &mut self,
        kind: workbench_view::TrustedModalKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use workbench_view::TrustedModalKind;
        match kind {
            TrustedModalKind::AutomationConflict => {
                self.confirm_pending_automation_conflict(window, cx);
            }
            TrustedModalKind::SubtitleTransfer => {
                self.confirm_subtitle_transfer_prompt(window, cx);
            }
            TrustedModalKind::WorkbenchConsent => {
                self.confirm_custom_workbench_consent(window, cx);
            }
            TrustedModalKind::PresetStreamGuard => {
                self.confirm_preset_stream_guard(window, cx);
            }
        }
    }

    pub(in crate::ui) fn dismiss_top_trusted_modal(
        &mut self,
        kind: workbench_view::TrustedModalKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use workbench_view::TrustedModalKind;
        match kind {
            TrustedModalKind::AutomationConflict => {
                self.cancel_pending_automation_conflict(window, cx);
            }
            TrustedModalKind::SubtitleTransfer => {
                self.cancel_subtitle_transfer_prompt(window, cx);
            }
            TrustedModalKind::WorkbenchConsent => {
                self.cancel_custom_workbench_consent(window, cx);
            }
            TrustedModalKind::PresetStreamGuard => {
                self.cancel_preset_stream_guard(window, cx);
            }
        }
    }

    fn handle_root_key_up(
        &mut self,
        event: &gpui::KeyUpEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.end_photo_peek(Some(&event.keystroke.key), cx);
        self.handle_speed_boost_key_up(&event.keystroke.key, cx);
        if self
            .speed_ramp_key
            .as_ref()
            .is_some_and(|key| key.matches_key_up(&event.keystroke.key))
        {
            self.end_speed_ramp();
        }
        self.flush_deferred_memory_save(cx);
    }

    fn handle_root_modifiers_changed(
        &mut self,
        event: &gpui::ModifiersChangedEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mods = event.modifiers;
        if self.photos.peek_key().is_some_and(|key| {
            key.matches_modifiers_released(mods.shift, mods.control, mods.alt, mods.platform)
        }) {
            self.end_photo_peek(None, cx);
        }
        if self.speed_ramp_key.as_ref().is_some_and(|key| {
            key.matches_modifiers_released(mods.shift, mods.control, mods.alt, mods.platform)
        }) {
            self.end_speed_ramp();
        }
        self.handle_speed_boost_modifiers_changed(mods, cx);
    }

    fn handle_pinch(&mut self, ev: &gpui::PinchEvent, _: &mut Window, cx: &mut Context<Self>) {
        // Match Iris's trackpad zoom gain (`1.6x` raw magnification / scale delta)
        // and ignore zero-delta `Started`/`Ended` boundary events.
        let delta = f64::from(ev.delta) * 1.6;
        if !delta.is_finite() || delta.abs() < 1e-4 {
            return;
        }
        if self.playback_view().kind() == Some(Kind::Photo)
            && !self.photo_pinch_allowed(ev.position, cx)
        {
            return;
        }
        if let Some(PointerCommand::Zoom(delta)) =
            input::resolve_pointer_input(PointerInput::Pinch(delta), self.input_context())
        {
            self.zoom_at(delta, Some(ev.position), cx);
        }
    }

    pub(in crate::ui) fn new_with_mode(
        init: WindowInitSpec,
        window_handle: AnyWindowHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let WindowInitSpec {
            window_id,
            session,
            plugin_host,
            plugin_updater,
            startup,
            launch_mode,
        } = init;
        let now = Instant::now();
        let initial_window = startup.initial_window_state();
        let has_saved_size = startup.settings().remember_window_size
            && startup.settings().window_width.is_some()
            && startup.settings().window_height.is_some();
        let opening_fullscreen = initial_window.mode == InitialWindowMode::Fullscreen;
        let opening_maximized = initial_window.mode == InitialWindowMode::Maximized;
        let (mut app, mut rx, mut plugin_wake_rx) = AppModel::open_shared_window(
            session,
            plugin_host,
            plugin_updater,
            startup,
            launch_mode,
            now,
        )
        .expect("open window app model");
        let ui_locale = app.set_system_locale_tag(platform::system_locale_tag());
        cx.set_global(ActiveLocale(ui_locale));
        let attach_slot = app
            .playback_mut()
            .take_video_attach_slot()
            .expect("initial window video attach slot");
        let (video, video_reset_rx) = match crate::video::attach(window, attach_slot) {
            Ok((v, rx)) => (Some(v), Some(rx)),
            Err(e) => {
                log::error!("video surface failed: {e:#}");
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
        platform::sync_window_appearance(window, initial_tokens.is_dark(), cx);
        let initial_macos_traffic_lights = if platform::IS_MACOS {
            // The first frame is the empty window with a full titlebar.
            let tb_h = f32::from(initial_tokens.titlebar_h);
            platform::sync_traffic_lights(window, true, tb_h);
            Some((true, window.is_fullscreen(), tb_h))
        } else {
            None
        };
        // AppKit can switch Spaces after makeKeyAndOrderFront, even after
        // the first visible frame. Raising a restored window to floating
        // level during that transition can leave it off the active Space.
        // Use the same startup grace as native fullscreen restoration.
        let restore_floating =
            platform::IS_MACOS && app.settings().always_on_top_mode.should_pin(false);
        let initial_native_always_on_top =
            !platform::IS_MACOS && app.settings().always_on_top_mode.should_pin(false);
        if initial_native_always_on_top {
            platform::set_always_on_top(window, true);
        }
        let macos_floating_grace_pending =
            platform::IS_MACOS && (opening_fullscreen || opening_maximized || restore_floating);
        if opening_fullscreen || opening_maximized || restore_floating {
            cx.spawn_in(window, async move |this, cx| {
                cx.background_executor().timer(Duration::from_secs(2)).await;
                let _ = this.update_in(cx, |this, window, cx| {
                    this.macos_floating_grace_pending = false;
                    let _ = this.chrome.geometry.finish_startup_grace();
                    this.sync_always_on_top_for_playback(window, cx);
                    if opening_fullscreen || opening_maximized {
                        this.snapshot_window_state(window, cx);
                    }
                });
            })
            .detach();
        }
        let focus = cx.focus_handle();
        let text_inputs = TextInputHub::new(cx);
        focus.focus(window, cx);

        let weak_for_close = cx.weak_entity();
        window.on_window_should_close(cx, move |window, cx| {
            weak_for_close
                .update(cx, |this, cx| {
                    if this.defer_close_for_drafts(cx) {
                        return false;
                    }
                    this.prepare_window_close(window, cx);
                    true
                })
                .unwrap_or(true)
        });

        let subscriptions = vec![
            Self::observe_shortcut_input(window, cx),
            cx.observe_window_visibility(window, |this, visibility, _, cx| {
                this.plugin_ui.window_hidden = !visibility.is_visible();
                this.sync_view_timer(cx);
                if visibility.is_visible() {
                    this.chrome.last_cursor_activity = Instant::now();
                    if this.cursor_auto_hide_eligible() {
                        this.arm_chrome_hide(cx);
                    }
                    this.notify_ui(cx);
                } else {
                    this.sync_cursor_hidden(false);
                    this.chrome.cursor_visible = true;
                    this.chrome.cancel_chrome_hide();
                }
            }),
            cx.observe_window_bounds(window, |this, window, cx| {
                let was_hidden = !std::mem::replace(&mut this.chrome.cursor_visible, true);
                this.sync_cursor_hidden(false);
                this.chrome.last_cursor_activity = Instant::now();
                this.sync_window_and_viewport(window, cx);
                if was_hidden {
                    this.notify_ui(cx);
                }
            }),
            cx.observe_window_activation(window, |this, window, cx| {
                if window.is_window_active() {
                    let wid = this.window_id;
                    let shell = cx.weak_entity();
                    cx.defer(move |cx| {
                        WindowManager::on_window_activated(wid, cx);
                        let _ = shell.update(cx, |this, cx| this.refresh_dynamic_bindings(cx));
                    });
                    this.chrome.last_cursor_activity = Instant::now();
                    if this.cursor_auto_hide_eligible() {
                        this.arm_chrome_hide(cx);
                    }
                } else {
                    // A deactivated/minimized window may not receive a final mouse-exit or
                    // MouseUp event, and may skip `Render`. Release global cursor hiding and
                    // cancel every active pointer drag immediately at the activation edge.
                    this.sync_cursor_hidden(false);
                    this.chrome.titlebar_hover = false;
                    this.chrome.cursor_visible = true;
                    this.chrome.cancel_chrome_hide();
                    this.chrome.cancel_edge_hover_dwell();
                    if !this.is_fullscreen()
                        && this.overlays.dir_popup == chrome::DirectoryPopup::Hover
                        && this.directory_hover_allowed(window)
                    {
                        this.overlays.dir_popup = chrome::DirectoryPopup::Hidden;
                        this.on_sidebar_hidden(Some(window), cx);
                    }
                    this.cancel_all_pointer_drags(cx);
                    this.end_photo_peek(None, cx);
                    this.photo_transfer.cancel_clipboard();
                    this.cancel_temporary_speed_boost(
                        iris_app::SpeedBoostCancelReason::ResetToIdle,
                        cx,
                    );
                    this.end_speed_ramp();
                    this.flush_deferred_memory_save(cx);
                    this.flush_progress_async(cx);
                }
                this.sync_window_and_viewport(window, cx);
                this.notify_ui(cx);
            }),
            cx.on_focus_out(&focus, window, |this, _, window, cx| {
                let reason = if window.is_window_active() {
                    iris_app::SpeedBoostCancelReason::SuppressUntilRelease
                } else {
                    iris_app::SpeedBoostCancelReason::ResetToIdle
                };
                this.end_speed_ramp();
                this.end_photo_peek(None, cx);
                this.cancel_temporary_speed_boost(reason, cx);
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

        if let Some(mut touch) = platform::touchscreen_pinches(window) {
            cx.spawn_in(window, async move |this, cx| {
                while let Some(event) = touch.next().await {
                    if this
                        .update_in(cx, |this, window, cx| this.handle_pinch(&event, window, cx))
                        .is_err()
                    {
                        break;
                    }
                }
            })
            .detach();
        }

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
                    .update(cx, |this, cx| {
                        let was_cursor_eligible = this.cursor_auto_hide_eligible();
                        let wb_before = this.app.active_custom_workbench().is_some().then(|| {
                            let view = this.playback_view();
                            (
                                view.state().time_pos,
                                view.current_sub_text().map(str::to_owned),
                            )
                        });
                        this.on_events(batch, cx);
                        this.reconcile_cursor_auto_hide(was_cursor_eligible, cx);
                        if let Some((position, prev_sub)) = wb_before
                            && this.app.active_custom_workbench().is_some()
                        {
                            let view = this.playback_view();
                            let sub_changed = view.current_sub_text() != prev_sub.as_deref();
                            if sub_changed
                                || this.workbench_ui.position_changed(position, view.state())
                            {
                                this.notify_ui(cx);
                            }
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
        });

        let plugin_events = cx.spawn_in(window, async move |this, cx| {
            use futures::future::{Either, select};
            let mut deadline: Option<Instant> = None;
            loop {
                if let Some(at) = deadline {
                    let timer = cx
                        .background_executor()
                        .timer(at.saturating_duration_since(Instant::now()));
                    if matches!(
                        select(plugin_wake_rx.next(), timer).await,
                        Either::Left((None, _))
                    ) {
                        break;
                    }
                } else if plugin_wake_rx.next().await.is_none() {
                    break;
                }
                let Ok(next) = this.update_in(cx, |this, window, cx| {
                    this.poll_plugins(window, cx);
                    this.plugins().poll_deadline()
                }) else {
                    break;
                };
                deadline = next;
            }
        });

        if window.is_fullscreen() {
            platform::sync_fullscreen_shell(
                window,
                true,
                app.settings().always_on_top_mode.should_pin(false),
            );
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
        let initial_photo_bg =
            crate::video::photo_background_pixels(app.settings().photo_background)
                .ok()
                .flatten();
        let mut photos = native_photo::NativePhotos::default();
        photos.background = initial_photo_bg;
        photos.keep_view = app.settings().photo_keep_view;
        let catalog_ui = CatalogUiState {
            slideshow: iris_app::SlideshowState::with_preferences(
                app.settings().slideshow_interval,
                app.settings().slideshow_shuffle,
            ),
            ..CatalogUiState::default()
        };

        Self {
            window_id,
            #[cfg(any(debug_assertions, feature = "devtools"))]
            pause_dispatches: 0,
            #[cfg(any(debug_assertions, feature = "devtools"))]
            timeline_activity: debug_cmd::TimelineActivity::default(),
            #[cfg(any(debug_assertions, feature = "devtools"))]
            render_probe: None,
            #[cfg(any(debug_assertions, feature = "devtools"))]
            control_preview: None,
            #[cfg(feature = "devtools")]
            mock_scenario: devtools_mock::MockScenarioState::default(),
            app,
            window_theme_fonts: ThemeFonts::builtin(),
            theme_illustration: None,
            theme_home_art: None,
            window_workbench_fonts: None,
            window_handle,
            settings_window: None,
            focus,
            viewport: Viewport::new(video),
            document_viewer: document_viewer::DocumentViewerState::default(),
            photos,
            photo_transfer: photo_transfer::PhotoTransfer::default(),
            catalog_ui,
            overlays: OverlayState::default(),
            text_inputs,
            draft_dialog: None,
            chrome: WindowChromeState::new(
                now,
                initial_scale,
                initial_window,
                has_saved_size,
                initial_shell,
            ),
            panels: Default::default(),
            plugin_ui: {
                let mut state = plugin_runtime::PluginUiState::default();
                state.window_hidden = !window.is_visible();
                state
            },
            workbench_assets: None,
            trusted_modals: workbench_view::TrustedModalStack::default(),
            workbench_ui: workbench_view::WorkbenchUiState::default(),
            video_preview: VideoPreviewUiState::default(),
            highlights: Default::default(),
            timeline_curve: Default::default(),
            audio_cover: state::AudioCoverState::default(),
            lyrics: Default::default(),
            shutdown: WindowShutdownCoordinator::default(),
            sleep_preventer: SleepPreventer::new(),
            native_always_on_top: initial_native_always_on_top,
            macos_floating_grace_pending,
            cursor_hidden: false,
            url_drop_hover: false,
            subtitle_drag_pointer: None,
            last_macos_traffic_lights: Cell::new(initial_macos_traffic_lights),
            media_keys,
            pending_key_action: None,
            speed_ramp_key: None,
            memory_flush_task: None,
            pending_launch_action: None,
            _pending_launch_timeout: None,
            root_view: None,
            _subscriptions: subscriptions,
            _events: events,
            _plugin_events: plugin_events,
        }
    }

    fn open_dropped_paths(
        &mut self,
        paths: &ExternalPaths,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.subtitle_drag_pointer = None;
        if self.has_active_modal() {
            self.notify_ui(cx);
            return;
        }
        let dropped = paths.paths().to_vec();
        if !dropped.is_empty() && dropped.iter().all(|path| library::is_subtitle(path)) {
            let cursor = window.mouse_position();
            match self.subtitle_drop_target_kind() {
                Some(Kind::Video) => {
                    let slot = if self.drop_surface(cx).is_some() {
                        self.video_subtitle_drop_target_at(cursor, window, cx)
                    } else if !self.pointer_occluded_by_floating_chrome(cursor, window, cx)
                        && f32::from(cursor.y) >= self.overlay_titlebar_height(cx)
                    {
                        Some(iris_core::player::SubtitleSlot::Primary)
                    } else {
                        None
                    };
                    if let Some(slot) = slot {
                        window.activate_window();
                        cx.activate(true);
                        self.load_subtitles_in_slot(dropped, slot, cx);
                    }
                    self.notify_ui(cx);
                    return;
                }
                Some(Kind::Audio) => {
                    let in_audio_content = !self
                        .pointer_occluded_by_floating_chrome(cursor, window, cx)
                        && f32::from(cursor.y) >= self.overlay_titlebar_height(cx)
                        && self
                            .drop_surface(cx)
                            .is_none_or(|surface| surface.contains_content_point(cursor));
                    if in_audio_content {
                        window.activate_window();
                        cx.activate(true);
                        self.load_subtitles_in_slot(
                            dropped,
                            iris_core::player::SubtitleSlot::Primary,
                            cx,
                        );
                    }
                    self.notify_ui(cx);
                    return;
                }
                _ => {}
            }
        }
        let wid = self.window_id;
        cx.defer(move |cx| {
            WindowManager::route_open_paths_from_window(wid, OpenOrigin::DropOnWindow, dropped, cx);
        });
    }

    /// Media kind that a subtitle drop will attach to: the requested load while
    /// one is settling (even before it reaches the active session), otherwise
    /// the current playback. Photos and idle surfaces do not accept slots.
    fn subtitle_drop_target_kind(&self) -> Option<Kind> {
        if self.media_load_pending()
            && let Some(pending) = self.playback().pending_path()
        {
            return library::kind_of(pending)
                .filter(|kind| matches!(kind, Kind::Video | Kind::Audio));
        }
        self.playback_view()
            .kind()
            .filter(|kind| matches!(kind, Kind::Video | Kind::Audio))
    }

    fn overlay_titlebar_height(&self, cx: &App) -> f32 {
        if self.show_overlay_titlebar() {
            f32::from(ThemeTokens::of(cx).titlebar_h)
        } else {
            0.0
        }
    }

    /// Shared geometry for drop feedback and hit-testing inside `#video` when
    /// the video layout probe has reported real bounds.
    fn drop_surface(&self, cx: &App) -> Option<viewport::DropSurface> {
        let video = self.active().probe.get().rect?;
        viewport::DropSurface::new(video, self.overlay_titlebar_height(cx))
    }

    /// True only when active video playback (not audio-only cover mode) owns a
    /// live `#video` surface without an active modal, enabling the 2-half
    /// Primary / Secondary split drop overlay.
    pub(super) fn video_dual_subtitle_drop_active(&self, cx: &App) -> bool {
        self.subtitle_drop_target_kind() == Some(Kind::Video)
            && !self.has_active_modal()
            && self.drop_surface(cx).is_some()
    }

    /// True when `pointer` sits over floating chrome above the media content plane
    /// (menus/modals, manual drawer scrim, floating panels/drawers, dock, info card,
    /// or photo filmstrip).
    pub(super) fn pointer_occluded_by_floating_chrome(
        &self,
        pointer: Point<Pixels>,
        window: &Window,
        cx: &App,
    ) -> bool {
        if self.has_blocking_overlay() {
            return true;
        }
        if self.floating_sidebar_open()
            && (self.bottom_drawer_open()
                || (!self.is_fullscreen()
                    && self.overlays.dir_popup == chrome::DirectoryPopup::Manual))
        {
            return true;
        }
        if self.pointer_in_floating_panel(pointer, window, cx) {
            return true;
        }
        if self
            .chrome
            .probes
            .dock_bounds
            .get()
            .is_some_and(|b| b.contains(&pointer))
        {
            return true;
        }
        if self.overlays.info_open
            && !self.page_open()
            && self
                .chrome
                .probes
                .info_bounds
                .get()
                .is_some_and(|b| b.contains(&pointer))
        {
            return true;
        }
        self.photo_filmstrip_visible()
            && self
                .chrome
                .probes
                .filmstrip_bounds
                .get()
                .is_some_and(|b| b.contains(&pointer))
    }

    /// Video subtitle slot under `pointer`, excluding overlaid titlebar and floating chrome.
    pub(super) fn video_subtitle_drop_target_at(
        &self,
        pointer: Point<Pixels>,
        window: &Window,
        cx: &App,
    ) -> Option<iris_core::player::SubtitleSlot> {
        if !self.video_dual_subtitle_drop_active(cx)
            || self.pointer_occluded_by_floating_chrome(pointer, window, cx)
        {
            return None;
        }
        self.drop_surface(cx)?.target_at(pointer)
    }

    /// Drop feedback from the native target that GPUI's file-only pipeline
    /// cannot express: browser URL drags and the pointer during a subtitle-file
    /// drag. Local file drops still arrive through GPUI's `.on_drop`
    /// (`open_dropped_paths`).
    fn on_native_drop(
        &mut self,
        event: platform::NativeDropEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            platform::NativeDropEvent::UrlHover(hovering) => {
                if self.url_drop_hover != hovering {
                    self.url_drop_hover = hovering;
                    if hovering {
                        self.restore_cursor_immediately(cx);
                    } else {
                        self.wake_cursor(cx);
                    }
                    self.notify_ui(cx);
                }
            }
            platform::NativeDropEvent::UrlDrop(url) => {
                if self.url_drop_hover {
                    self.url_drop_hover = false;
                    self.wake_cursor(cx);
                    self.notify_ui(cx);
                }
                if !self.has_active_modal() {
                    window.activate_window();
                    cx.activate(true);
                    let wid = self.window_id;
                    cx.defer(move |cx| {
                        WindowManager::route_open_media_uri_from_window(
                            wid,
                            OpenOrigin::DropOnWindow,
                            MediaUri::HttpUrl(url),
                            None,
                            cx,
                        );
                    });
                }
            }
            platform::NativeDropEvent::SubtitleHover(pointer) => {
                if self.subtitle_drag_pointer != pointer {
                    self.subtitle_drag_pointer = pointer;
                    if pointer.is_some() {
                        self.restore_cursor_immediately(cx);
                    } else {
                        self.wake_cursor(cx);
                    }
                    self.notify_ui(cx);
                }
            }
        }
    }

    pub(super) fn handle_platform_media_key(&mut self, key: MediaKey, cx: &mut Context<Self>) {
        #[cfg(any(debug_assertions, feature = "devtools"))]
        if self.control_preview.is_some() {
            return;
        }
        let input = match key {
            MediaKey::Play => {
                self.chrome.scrub.click_seq = self.chrome.scrub.click_seq.wrapping_add(1);
                MediaKeyInput::Play
            }
            MediaKey::Pause => {
                self.chrome.scrub.click_seq = self.chrome.scrub.click_seq.wrapping_add(1);
                MediaKeyInput::Pause
            }
            MediaKey::Toggle => {
                self.chrome.scrub.click_seq = self.chrome.scrub.click_seq.wrapping_add(1);
                MediaKeyInput::Toggle
            }
            MediaKey::Next => MediaKeyInput::Next,
            MediaKey::Prev => MediaKeyInput::Prev,
            MediaKey::Seek(seconds) => MediaKeyInput::Seek(seconds),
        };
        match self.app.handle_media_key(input) {
            MediaKeyOutcome::Ignored
            | MediaKeyOutcome::Executed {
                claimed_playback: false,
            } => {}
            MediaKeyOutcome::Executed {
                claimed_playback: true,
            } => {
                WindowManager::defer_claim_active_playback(self.window_id, cx);
            }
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
        if self.plugins().window().active_modal().is_some() {
            self.app.plugins_mut().modal_mut().mark_focus_pending();
        }
        self.sync_plugin_modal_focus(window, cx);
        self.sync_theme_tokens(cx);
        self.reconcile_plugin_presets(Some(window), cx);
        self.app.rebuild_directory_rows();
        self.sync_favorite_scan_handle();
        self.execute_launch_action(launch_action, Some(window), cx);
        self.sync_view_timer(cx);
        self.sync_window_and_viewport(window, cx);
        if !self.app.is_safe_mode() && !self.workbench_ui.startup_settled_notified {
            let weak = cx.weak_entity();
            window.on_next_frame(move |_, cx| {
                let _ = weak.update(cx, |this, cx| {
                    if !this.workbench_ui.startup_settled_notified {
                        this.workbench_ui.startup_settled_notified = true;
                        cx.defer(WindowManager::notify_first_window_settled);
                    }
                });
            });
        }
    }

    pub(in crate::ui) fn classify_media_uri(&self, uri: &MediaUri) -> MediaUriDisplay {
        use crate::assets::Icon;
        match uri {
            MediaUri::Local(p) => {
                let kind = library::kind_of(p);
                MediaUriDisplay {
                    glyph: media_kind_icon(kind),
                    kind,
                    setup: None,
                    remote: false,
                }
            }
            MediaUri::Archive { entry, .. } => {
                let kind = library::kind_of(Path::new(entry));
                MediaUriDisplay {
                    glyph: media_kind_icon(kind),
                    kind,
                    setup: None,
                    remote: false,
                }
            }
            MediaUri::Plugin {
                plugin_id,
                source_id,
                ..
            } => {
                let setup = self.plugins().source_setup_action(plugin_id);
                MediaUriDisplay {
                    glyph: self.plugin_source_icon(plugin_id, source_id),
                    kind: Some(Kind::Video),
                    setup,
                    remote: true,
                }
            }
            MediaUri::HttpUrl(_) => MediaUriDisplay {
                glyph: Icon::Link,
                kind: Some(Kind::Video),
                setup: None,
                remote: true,
            },
        }
    }

    /// Returns this window's resolved UI and monospace font families (including any
    /// per-window isolated scoped plugin theme font, never leaking to sibling windows).
    pub(in crate::ui) fn window_theme_fonts(&self) -> ThemeFonts {
        self.window_theme_fonts.clone()
    }

    /// Returns the effective fonts for this window's active custom workbench (layering
    /// workbench-scoped bundled fonts over the window's theme fonts).
    pub(in crate::ui) fn effective_workbench_fonts(&self) -> ThemeFonts {
        self.window_workbench_fonts
            .clone()
            .unwrap_or_else(|| self.window_theme_fonts.clone())
    }

    /// Registers any bundled SFNT fonts declared by this window's active custom workbench
    /// under unique `(plugin_id, content_digest, workbench_instance_id, slot)` family names.
    pub(in crate::ui) fn sync_custom_workbench_fonts(&mut self, cx: &mut Context<Self>) {
        self.window_workbench_fonts = None;
        let Some((plugin_id, content_digest, instance_id, font_assets)) = self
            .app
            .active_custom_workbench()
            .filter(|wb| !wb.bundle.font_assets.is_empty())
            .map(|wb| {
                (
                    wb.plugin_id.clone(),
                    wb.content_digest,
                    wb.workbench_instance_id.0,
                    wb.bundle.font_assets.clone(),
                )
            })
        else {
            return;
        };
        let (scoped_ui, scoped_mono) = register_scoped_font_slots(
            cx,
            &plugin_id,
            content_digest,
            instance_id,
            font_assets.iter().map(|(s, b)| (s.as_str(), b)),
        );
        if scoped_ui.is_some() || scoped_mono.is_some() {
            let user_ui = self.settings().ui_font.clone();
            let user_mono = self.settings().mono_font.clone();
            self.window_workbench_fonts = Some(crate::theme::resolve_workbench_fonts(
                &self.window_theme_fonts,
                &user_ui,
                &user_mono,
                scoped_ui,
                scoped_mono,
            ));
        }
    }

    /// Checks on cold startup of the primary window whether portable mode is running
    /// against a fresh `portable_data/` directory while standard user config exists,
    /// opening the explicit user-confirmed inheritance prompt when applicable.
    pub(in crate::ui) fn maybe_prompt_portable_import(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.app.is_safe_mode() {
            return;
        }
        if let Some(candidate) = iris_core::portable_import::detect_startup_import() {
            self.open_builtin_dialog(
                state::BuiltinDialog::PortableConfigImport {
                    mode: state::PortableImportPromptMode::Startup,
                    candidate,
                },
                window,
                cx,
            );
        }
    }

    /// Rebuilds this window's versioned content-addressed [`crate::assets::ScopedAssetLease`]
    /// for the active custom workbench (`plugin-assets/{scope}/{digest}/{path}`).
    /// Dropping any previous lease immediately invalidates old URIs so stale/uninstalled assets
    /// can never be served.
    pub(in crate::ui) fn sync_custom_workbench_assets(&mut self, cx: &mut Context<Self>) {
        self.workbench_assets = None;
        self.window_workbench_fonts = None;
        let Some(wb) = self.app.active_custom_workbench() else {
            self.workbench_ui.reset_on_exit();
            return;
        };
        self.workbench_ui.last_pre_enter_normal_size = wb.pre_enter_normal_size;
        let scope_prefix = format!("win{}-{}", self.window_id, wb.installation_id);
        let lease = crate::assets::ScopedAssetLease::unique(&scope_prefix);
        let digest_hex = crate::assets::format_digest_hex(&wb.content_digest);
        for (icon_id, svg) in &wb.bundle.icon_svgs {
            if let Some(asset_path) = wb.spec.icons.get(icon_id) {
                let _ = lease.register(&digest_hex, asset_path, Arc::<[u8]>::from(svg.as_bytes()));
            }
        }
        for (asset_path, svg) in &wb.bundle.decor_svgs {
            let _ = lease.register(&digest_hex, asset_path, Arc::<[u8]>::from(svg.as_bytes()));
        }
        // Register active component-slot plugins strictly under EACH slot plugin's own
        // content digest so slot SVGs resolve cleanly with zero cross-package contamination.
        let slot_entries: Vec<(String, Arc<iris_plugin_host::ValidatedWorkbenchBundle>)> = self
            .plugins()
            .window()
            .component_slots(None)
            .into_iter()
            .map(|(pid, _, bundle)| (pid.to_owned(), bundle))
            .collect();
        for (slot_pid, slot_bundle) in slot_entries {
            let Some(info) = self.plugins().list().iter().find(|p| p.id == slot_pid) else {
                continue;
            };
            let Some(inst) = info.installed.as_ref() else {
                continue;
            };
            let slot_digest_hex = crate::assets::format_digest_hex(&inst.digest);
            if let Some(wb_spec) = info.manifest.as_ref().and_then(|m| m.workbench.as_ref()) {
                for (icon_id, svg) in &slot_bundle.icon_svgs {
                    if let Some(asset_path) = wb_spec.icons.get(icon_id) {
                        let _ = lease.register(
                            &slot_digest_hex,
                            asset_path,
                            Arc::<[u8]>::from(svg.as_bytes()),
                        );
                    }
                }
            }
            for (asset_path, svg) in &slot_bundle.decor_svgs {
                let _ = lease.register(
                    &slot_digest_hex,
                    asset_path,
                    Arc::<[u8]>::from(svg.as_bytes()),
                );
            }
        }
        self.workbench_assets = Some(lease);
        self.sync_custom_workbench_fonts(cx);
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
            } => !self.plugins().window().is_ready(plugin_id),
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
            ) => self.plugins().window().is_ready(plugin_id),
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
            WindowLaunchAction::Paths(paths) => self.open_launch_paths(*paths, window, cx),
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
                    self.browse_plugin_source(&plugin_id, &source_id, fid, cx);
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
    pub(in crate::ui) fn visible_sidebar_panels(
        &self,
    ) -> impl Iterator<Item = (&str, &iris_api::SidebarPanel, u64)> {
        self.plugins()
            .window()
            .sidebar_panel_sessions()
            .filter(|(pid, _, _)| self.app.plugin_surface_visible(pid))
    }

    /// Plugin toolbar buttons on screen: only the owner's while an exclusive preset is
    /// active, and a source plugin's only while its own stream plays.
    pub(in crate::ui) fn visible_toolbar_buttons(&self) -> Vec<(&str, &iris_api::ToolbarButton)> {
        let mut buttons = self.plugins().window().toolbar_buttons();
        buttons.retain(|(pid, _)| self.plugin_control_visible(pid));
        buttons
    }

    /// Plugin status badges on screen, filtered like [`Self::visible_toolbar_buttons`].
    pub(in crate::ui) fn visible_status_badges(&self) -> Vec<(&str, &iris_api::StatusBadge)> {
        let mut badges = self.plugins().window().status_badges();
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

    pub(in crate::ui) fn always_on_top_target(&self) -> bool {
        self.app.always_on_top_target()
    }

    pub(in crate::ui) fn sync_always_on_top_for_playback(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.sync_native_always_on_top(window, cx);
    }

    #[inline]
    pub(in crate::ui) fn keymap(&self) -> &Keymap {
        self.app.workbench().keymap()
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
        let inset = if self.dock_is_visible() && !self.dock_is_flow_docked() {
            let extra = if pres.floating_dock.margin_bottom > 0. {
                pres.floating_dock.margin_bottom + 6.
            } else {
                8.
            };
            (self.effective_dock_height(t) + extra) as f64
        } else {
            0.
        };
        let rect_h = self.active().probe.get().rect.map(|r| r.0[3]).unwrap_or(0.);
        let height = if self.is_fullscreen() {
            f64::from(self.chrome.last_viewport_h).max(rect_h)
        } else {
            rect_h
        };
        self.app.playback_mut().set_subtitle_inset(inset, height);
        self.sync_secondary_subtitle_titlebar_clearance(cx);
        if !self.cursor_auto_hide_eligible() {
            self.restore_cursor_immediately(cx);
        } else if self.chrome.cursor_visible && !self.chrome.is_hide_armed() {
            self.chrome.last_cursor_activity = Instant::now();
            self.arm_chrome_hide(cx);
        }
    }

    /// Percent points added to the secondary subtitle position while the overlay
    /// titlebar actually overlaps its nominal slot, rounded up to mpv's integer
    /// percent step. Stacked subtitles keep their primary-relative layout.
    pub(in crate::ui) fn secondary_subtitle_titlebar_clearance(&self, cx: &App) -> i64 {
        let Some(rect) = self.active().probe.get().rect else {
            return 0;
        };
        viewport::secondary_subtitle_titlebar_clearance(
            rect,
            self.overlay_titlebar_height(cx),
            self.app.settings().secondary_sub_pos,
            self.app.settings().sub_scale,
            self.app.settings().secondary_sub_follow_primary,
            MAX_SUB_POS,
        )
    }

    pub(in crate::ui) fn sync_secondary_subtitle_titlebar_clearance(
        &mut self,
        cx: &mut Context<Self>,
    ) {
        let clearance = self.secondary_subtitle_titlebar_clearance(cx);
        if clearance == self.app.secondary_subtitle_clearance() {
            return;
        }
        let out = self.app.set_secondary_subtitle_clearance(clearance);
        if let Some(err) = out.error {
            log::warn!("secondary subtitle titlebar clearance failed: {err:#}");
        }
    }

    #[inline]
    pub(in crate::ui) fn is_player_window(&self, window: &Window) -> bool {
        window.window_handle().window_id() == self.window_handle.window_id()
    }

    /// Runs `f` immediately when `window` is this player's native `IrisWindow`,
    /// or defers onto `self.window_handle` when `window` is `None` or a companion window.
    pub(in crate::ui) fn on_player_window(
        &mut self,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) {
        if let Some(window) = window.filter(|w| self.is_player_window(w)) {
            f(self, window, cx);
            return;
        }
        self.defer_on_player_window(cx, f);
    }

    pub(in crate::ui) fn defer_on_player_window(
        &self,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) {
        self.spawn_after_on_player_window(cx, std::future::ready(()), move |this, (), w, cx| {
            f(this, w, cx);
        })
        .detach();
    }

    pub(in crate::ui) fn spawn_timer_on_player_window(
        &self,
        delay: Duration,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> Task<()> {
        let timer = cx.background_executor().timer(delay);
        self.spawn_after_on_player_window(cx, timer, move |this, (), w, cx| f(this, w, cx))
    }

    pub(in crate::ui) fn spawn_after_on_player_window<T: 'static>(
        &self,
        cx: &mut Context<Self>,
        work: impl std::future::Future<Output = T> + 'static,
        f: impl FnOnce(&mut Self, T, &mut Window, &mut Context<Self>) + 'static,
    ) -> Task<()> {
        let window_handle = self.window_handle;
        cx.spawn(async move |this, cx| {
            let out = work.await;
            let _ = window_handle.update(cx, |_, window, app| {
                let _ = this.update(app, |this, cx| f(this, out, window, cx));
            });
        })
    }

    #[inline]
    pub(in crate::ui) fn modal_scrim_top(&self, t: ThemeTokens) -> Pixels {
        if self.shell_presentation().titlebar == TitlebarState::Docked {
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
            && self.shell_presentation().titlebar != TitlebarState::Hidden
            && !self.has_active_modal()
            && self.overlays.popover.is_none()
            && self.overlays.context_menu.is_none()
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
        let cleared = self.clear_form_key_here(window, cx);
        let was_form_focused = self.text_inputs.form_focus.is_focused(window);
        if was_form_focused {
            self.focus_surface(window, cx);
        }
        if cleared || was_form_focused {
            self.notify_ui(cx);
        }
    }

    pub(in crate::ui) fn sync_macos_traffic_lights(&self, window: &Window, cx: &App) {
        if !platform::IS_MACOS {
            return;
        }
        let t = ThemeTokens::of(cx);
        let visible = self.should_show_macos_traffic_lights();
        let tb_h = f32::from(t.titlebar_h);
        let desired = (visible, window.is_fullscreen(), tb_h);
        if self.last_macos_traffic_lights.get() != Some(desired) {
            platform::sync_traffic_lights(window, visible, tb_h);
            self.last_macos_traffic_lights.set(Some(desired));
        }
    }

    /// GPUI can paint a new size before delivering its bounds notification.
    /// Both paths must cross the drawer breakpoint on the same frame.
    fn changed_viewport(&self, window: &Window) -> Option<(f32, f32)> {
        let size = window.viewport_size();
        let w = f32::from(size.width);
        let h = f32::from(size.height);
        (w.is_finite()
            && h.is_finite()
            && w > 0.
            && h > 0.
            && (w != self.chrome.last_viewport_w || h != self.chrome.last_viewport_h))
            .then_some((w, h))
    }

    fn apply_viewport_size(&mut self, (w, h): (f32, f32), cx: &mut Context<Self>) {
        // A later resize back to the old coordinates cannot revive a captured grip.
        self.cancel_panel_drag();
        self.cancel_workbench_interactions(iris_app::DialCancelReason::LayoutDiscontinuity, cx);
        self.cancel_edge_hover_dwell();
        self.chrome.last_viewport_w = w;
        self.chrome.last_viewport_h = h;
        if self.overlays.dir_popup.is_open()
            && (!self.opens_sidebar_as_overlay()
                || (self.sidebar_is_bottom_drawer()
                    && self.overlays.dir_popup == chrome::DirectoryPopup::Hover))
        {
            self.overlays.dir_popup = chrome::DirectoryPopup::Hidden;
            if !self.sidebar_is_visible() {
                self.on_sidebar_hidden(None, cx);
            } else {
                self.catalog_ui.sidebar_kb_active = false;
                self.catalog_ui.source_tab_dropdown_open = false;
            }
        }
    }

    pub(in crate::ui) fn sync_window_and_viewport(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(size) = self.changed_viewport(window) {
            self.apply_viewport_size(size, cx);
        }
        self.sync_fullscreen(window, cx);
        self.reconcile_app_menu();
        if self.plugins().modal().focus_pending() {
            self.sync_plugin_modal_focus(window, cx);
        }
        let user_resized = self.snapshot_window_state(window, cx);
        let scale = window.scale_factor() as f64;
        if self.chrome.geometry.last_scale() != scale && self.cancel_panel_drag() {
            self.notify_ui(cx);
        }
        self.chrome.geometry.set_scale(scale);
        if let Some(v) = self.active().video.borrow_mut().as_mut() {
            v.sync_display(scale);
        }
        if platform::IS_MACOS {
            self.sync_macos_traffic_lights(window, cx);
        }
        self.sync_window_fit(window, cx);
        if user_resized {
            self.schedule_macos_chrome_aspect_settle(window, cx);
        }
        self.reconcile_input_focus(window, cx);
        self.sync_viewport_effects(cx);
        if !self.chrome.cursor_visible && !self.should_hide_os_cursor(window, cx) {
            self.restore_cursor_immediately(cx);
        }
    }

    /// Captures final window geometry/mode, runs graceful
    /// shutdown and closes only this window. GPUI reports the actual removal.
    pub(super) fn close_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.defer_close_for_drafts(cx) {
            self.prepare_window_close(window, cx);
            window.remove_window();
        }
    }

    fn prepare_window_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.snapshot_window_state(window, cx);
        platform::hide_window_for_close(window);
        self.shutdown_with_persist(true);
        // A final retry may have succeeded or acquired a write guard. A
        // surviving window must inherit that result before its next edit.
        WindowManager::sync_workbench(self, cx);
        let wid = self.window_id;
        cx.defer(move |cx| {
            WindowManager::close_auxiliary_windows_for_parent(wid, cx);
            WindowManager::close_presenter_control(wid, cx);
        });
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

    fn with_video_preview_service<T>(
        &mut self,
        cx: &mut Context<Self>,
        f: impl FnOnce(&iris_core::player::VideoPreviewService) -> T,
    ) -> Option<T> {
        let (svc, wake_rx) = self.video_preview.ensure_service()?;
        let out = f(svc);
        self.install_preview_wake_task(wake_rx, cx);
        Some(out)
    }

    fn decoded_frame_to_render_image(
        frame: Option<Arc<iris_core::player::PreviewFrame>>,
    ) -> Option<Arc<RenderImage>> {
        frame.and_then(state::preview_frame_to_render_image)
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
        let Some(immediate) =
            self.with_video_preview_service(cx, |svc| svc.request_hover(path, bucket))
        else {
            return;
        };
        #[cfg(any(debug_assertions, feature = "devtools"))]
        {
            self.timeline_activity.previews += 1;
        }
        if let Some(img) = Self::decoded_frame_to_render_image(immediate) {
            self.video_preview.insert_hover_image(bucket, img);
            self.notify_ui(cx);
        }
    }

    pub(in crate::ui) fn cached_playlist_first_frame(
        &self,
        path: &Path,
    ) -> Option<Arc<RenderImage>> {
        self.video_preview
            .cached_first_frame(path)
            .or_else(|| self.catalog_ui.thumbs.get(&MediaUri::from(path)))
    }

    pub(in crate::ui) fn is_playlist_first_frame_loading(&self, path: &Path) -> bool {
        self.video_preview.is_first_frame_loading(path)
    }

    pub(in crate::ui) fn request_playlist_first_frame(
        &mut self,
        item: &QueueItem,
        cx: &mut Context<Self>,
    ) {
        let MediaUri::Local(path) = &item.uri else {
            return;
        };
        if iris_core::library::is_slow_network_path(path) {
            return;
        }
        match item.kind {
            Kind::Video => {
                if self.video_preview.cached_first_frame(path).is_some()
                    || self.video_preview.is_first_frame_failed(path)
                {
                    return;
                }
                let Some(immediate) = self
                    .with_video_preview_service(cx, |svc| svc.request_first_frame(path.clone()))
                else {
                    return;
                };
                if let Some(img) = Self::decoded_frame_to_render_image(immediate) {
                    self.video_preview
                        .insert_first_frame_image(path.clone(), img);
                    self.notify_ui(cx);
                }
            }
            Kind::Photo => {
                if self.cached_playlist_first_frame(path).is_some()
                    || self.video_preview.is_first_frame_failed(path)
                {
                    return;
                }
                let Some(epoch) = self.video_preview.begin_photo_first_frame(path) else {
                    return;
                };
                let decode_path = path.clone();
                let task = cx
                    .background_executor()
                    .spawn(async move { platform::decode_thumbnail(&decode_path, 240) });
                let result_path = path.clone();
                cx.spawn(async move |this, cx| {
                    let decoded = task.await;
                    let _ = this.update(cx, |this, cx| {
                        if this
                            .video_preview
                            .finish_photo_first_frame(epoch, result_path, decoded)
                        {
                            this.notify_ui(cx);
                        }
                    });
                })
                .detach();
            }
            Kind::Audio => {}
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
        let Some(ready_now) = self.with_video_preview_service(cx, |svc| {
            let mut ready = Vec::new();
            for path in paths {
                if let Some(frame) = svc.cached_thumbnail(&path) {
                    ready.push((path, frame));
                } else {
                    svc.request_thumbnail(path);
                }
            }
            ready
        }) else {
            return;
        };
        let mut updated = false;
        for (path, frame) in ready_now {
            if let Some(img) = Self::decoded_frame_to_render_image(Some(frame)) {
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
        self.sync_cursor_hidden(false);
        self.chrome.cancel_chrome_hide();
        self.chrome.cancel_edge_hover_dwell();
        if self.shutdown.is_done() {
            return;
        }
        if self.settings().privacy_mode {
            platform::clear_os_recent_documents();
        }
        self.document_viewer.reset();
        self.catalog_ui.store_flush.take();
        self.photos.clear_viewer();
        self.photo_transfer.clear();
        self.video_preview.shutdown();
        self.timeline_curve.clear();
        self.plugin_ui.inline_svgs.clear_all();
        self.workbench_assets = None;
        self.workbench_ui.reset_on_exit();
        let window_state_to_save =
            persist_settings.then(|| self.chrome.geometry.shutdown_snapshot());
        let sleep_preventer = &mut self.sleep_preventer;
        let media_keys = &mut self.media_keys;
        let viewport = &self.viewport;
        let _ = self.app.shutdown_with_coordinator_and_persist(
            &mut self.shutdown,
            window_state_to_save,
            persist_settings,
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

pub(in crate::ui) fn observe_native_window_appearance<V: 'static>(
    window: &mut Window,
    clear: fn(&mut V),
    cx: &mut Context<V>,
) -> Subscription {
    cx.observe_window_appearance(window, move |this, window, cx| {
        clear(this);
        if !platform::IS_MACOS {
            // GPUI Windows calls `configure_dwm_dark_mode` right AFTER `appearance_changed`;
            // defer invalidation + refresh onto the next loop turn so Iris re-applies its own
            // theme polarity and DWM border color after GPUI's `ImmersiveColorSet` handler finishes.
            cx.spawn_in(window, async move |this, cx| {
                let _ = this.update_in(cx, |this, window, cx| {
                    clear(this);
                    window.refresh();
                    cx.notify();
                });
            })
            .detach();
        }
        cx.notify();
    })
}

pub(crate) struct IrisWindow {
    model: Entity<WindowShell>,
    presented_images: state::PresentedImages,
    clock_wake: Option<(iris_core::settings::FullscreenClock, Task<()>)>,
    last_window_title: String,
    window_appearance: Option<platform::WindowAppearanceState>,
    light_hover: titlebar::LightHover,
    _appearance_subscription: Subscription,
    _media_visibility: Subscription,
}

impl IrisWindow {
    pub(in crate::ui) fn new_with_mode(
        init: WindowInitSpec,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let window_handle = window.window_handle();
        let model = cx.new(|cx| WindowShell::new_with_mode(init, window_handle, window, cx));
        let root_view = cx.weak_entity();
        model.update(cx, |m, _| m.root_view = Some(root_view));
        let drop_model = model.downgrade();
        platform::install_external_drop_target(window, cx, move |event, window, cx| {
            if let Some(model) = drop_model.upgrade() {
                model.update(cx, |shell, cx| shell.on_native_drop(event, window, cx));
            }
        });
        let appearance_subscription = observe_native_window_appearance(
            window,
            |this: &mut Self| this.window_appearance = None,
            cx,
        );
        Self {
            model,
            presented_images: state::PresentedImages::default(),
            clock_wake: None,
            last_window_title: "Iris".to_string(),
            window_appearance: None,
            light_hover: Default::default(),
            _appearance_subscription: appearance_subscription,
            _media_visibility: cx.observe_window_visibility(window, |this, visibility, _, cx| {
                this.model.update(cx, |shell, cx| {
                    shell.media_view_visibility(None, visibility.is_visible(), cx)
                });
            }),
        }
    }

    fn render_detached_panel(
        model: &Entity<WindowShell>,
        id: panels::PanelKey,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<gpui::AnyElement> {
        use gpui::MouseButton;
        use panels::PanelKey::Native;

        let body = panels::detached_body(model, id, window, cx)?;
        let child_menu = WindowShell::child_context_menu(model, window, cx);
        let shell = model.read(cx);
        let ui_font = shell.window_theme_fonts().ui;
        let overlay = shell.text_inputs.overlay_focus.clone();
        let focus = shell.focus.clone();
        let popover = popover::for_window(shell, Some(id));
        if matches!(id, Native(_)) && window.focused(cx).is_none() {
            focus.focus(window, cx);
        }
        Some(
            div()
                .relative()
                .size_full()
                .bg(ThemeTokens::of(cx).panel)
                .font_family(ui_font)
                .text_color(ThemeTokens::of(cx).text)
                .capture_key_down(model_listener(model, |shell, event, window, cx| {
                    shell.capture_document_prompt_key(event, window, cx);
                }))
                .when(matches!(id, Native(_)), |d| {
                    d.track_focus(&focus)
                        .child(div().absolute().size(px(0.)).track_focus(&overlay))
                        .on_key_down(model_listener(
                            model,
                            move |s, e: &gpui::KeyDownEvent, w, cx| {
                                let Native(mode) = id else {
                                    return;
                                };
                                if s.dismiss_sidebar_menu_key(&e.keystroke.key, w, cx) {
                                    cx.stop_propagation();
                                    return;
                                }
                                if popover::for_window(s, Some(id)).is_some() {
                                    if e.keystroke.key == "escape" {
                                        s.dismiss_popover(cx);
                                        s.reconcile_input_focus(w, cx);
                                        s.notify_ui(cx);
                                    } else {
                                        s.handle_popover_key(&e.keystroke.key, w, cx);
                                    }
                                    cx.stop_propagation();
                                    return;
                                }
                                if s.overlays.context_menu.as_ref().is_some_and(|menu| {
                                    menu.child == Some(w.window_handle().window_id())
                                }) {
                                    if e.keystroke.key == "escape" {
                                        s.overlays.close_menus();
                                        s.reconcile_input_focus(w, cx);
                                        s.notify_ui(cx);
                                    } else {
                                        s.handle_context_menu_key(&e.keystroke.key, w, cx);
                                    }
                                    cx.stop_propagation();
                                    return;
                                }
                                if s.text_inputs.is_any_focused(w)
                                    || s.has_blocking_overlay()
                                    || e.keystroke.modifiers.modified()
                                {
                                    return;
                                }
                                s.app.catalog_mut().set_sidebar_mode(mode);
                                s.catalog_ui.sidebar_kb_active = true;
                                if s.handle_sidebar_workspace_key(&e.keystroke.key, w, cx) {
                                    cx.stop_propagation();
                                }
                            },
                        ))
                })
                .on_mouse_move(model_listener(model, |s, e, w, cx| {
                    s.handle_text_field_drag_move(e, w, cx);
                    s.handle_scrollbar_drag_move(e, cx);
                    s.handle_plugin_slider_drag_move(
                        e.position,
                        e.pressed_button == Some(MouseButton::Left),
                        w,
                        cx,
                    );
                }))
                .on_mouse_up(
                    MouseButton::Left,
                    model_listener(model, |s, e: &gpui::MouseUpEvent, w, cx| {
                        if s.handle_text_field_drag_up(e.position, w, cx) {
                            s.notify_ui(cx);
                        }
                        s.finish_scrollbar_drag(cx);
                        s.finish_plugin_slider_drag(Some(e.position), w, cx);
                    }),
                )
                .child(body)
                .when_some(popover, |d, kind| {
                    d.child(popover::render_popover(model, kind, false, window, cx))
                })
                .children(child_menu)
                .children(sidebar::files_confirmation(model, window, cx))
                .children(panels::documents::confirmation(model, cx))
                .into_any_element(),
        )
    }

    pub(in crate::ui) fn shell_entity(&self) -> Entity<WindowShell> {
        self.model.clone()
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

/// Derives the drag-drop overlay prompt from [`drop_media_opens_new_window`] (single
/// source of truth shared with `route_open_request`) so overlay copy never diverges from
/// actual drop routing.
pub(in crate::ui) fn drop_overlay_label(
    loc: UiLocale,
    playlist_drop_visible: bool,
    occupancy: WindowOccupancy,
    single_window: bool,
) -> &'static str {
    let opens_new_window = drop_media_opens_new_window(occupancy, single_window);
    match (playlist_drop_visible, opens_new_window) {
        (true, true) => loc.pick(
            "在新窗口打开，或拖到播放列表",
            "Open in a new window or drag to Playlist",
        ),
        (true, false) => loc.pick(
            "松开打开，或拖到播放列表",
            "Drop to open or drag to Playlist",
        ),
        (false, true) => loc.pick("松开，在新窗口打开", "Drop to open in a new window"),
        (false, false) => loc.pick("松开打开", "Drop to open"),
    }
}

/// Match each word in any one field. Prepare case folding once per query and
/// reuse its Unicode workspace across all rows.
struct SearchQuery {
    tokens: Vec<iris_app::CaseInsensitiveNeedle>,
    scratch: String,
}

impl SearchQuery {
    fn new(raw: &str) -> Self {
        Self {
            tokens: raw
                .split_whitespace()
                .map(iris_app::CaseInsensitiveNeedle::new)
                .collect(),
            scratch: String::new(),
        }
    }

    fn is_empty(&self) -> bool {
        self.tokens.is_empty()
    }

    fn matches<'a>(&mut self, fields: impl IntoIterator<Item = &'a str, IntoIter: Clone>) -> bool {
        let fields = fields.into_iter();
        self.tokens.iter().all(|token| {
            fields
                .clone()
                .any(|field| token.matches_with_scratch(field, &mut self.scratch))
        })
    }
}

pub(super) fn render_drop_target_overlay(
    label: impl Into<gpui::SharedString>,
    url_drop_hover: bool,
    t: ThemeTokens,
    place: impl FnOnce(gpui::Stateful<gpui::Div>) -> gpui::Stateful<gpui::Div>,
) -> gpui::Stateful<gpui::Div> {
    let mut tint = t.accent;
    tint.a = 0.12;
    place(
        div()
            .id("drop-target-overlay")
            .group("drop-target-overlay")
            .absolute(),
    )
    .flex()
    .items_center()
    .justify_center()
    .border_2()
    .border_color(t.accent)
    .bg(tint)
    .opacity(if url_drop_hover { 1. } else { 0. })
    .drag_over::<ExternalPaths>(|style, _, _, _| style.opacity(1.))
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
            .child(label.into()),
    )
}

impl Render for IrisWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = ThemeTokens::of(cx);
        WindowShell::begin_cover_frame(&self.model, None, cx);
        WindowShell::begin_media_view(&self.model, None, window.is_visible(), cx);
        self.model.update(cx, |shell, cx| {
            shell.sync_always_on_top_for_playback(window, cx);
            shell.sync_timeline_curve_sprites(t, window.scale_factor());
        });
        let shell = self.model.read(cx);
        let clock = shell.fullscreen_clock(window);
        if self.clock_wake.as_ref().map(|(mode, _)| *mode) != clock {
            self.clock_wake = clock.map(|mode| {
                let period = match mode {
                    iris_core::settings::FullscreenClock::Minutes => 60_000,
                    _ => 1_000,
                };
                let task = cx.spawn(async move |this, cx| {
                    loop {
                        let now = std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .unwrap_or_default();
                        let delay = period - now.as_millis() as u64 % period;
                        cx.background_executor()
                            .timer(std::time::Duration::from_millis(delay))
                            .await;
                        if this.update(cx, |_, cx| cx.notify()).is_err() {
                            break;
                        }
                    }
                });
                (mode, task)
            });
        }
        let shell = self.model.read(cx);
        let retired = self.presented_images.take_retired(
            &shell.video_preview,
            &shell.catalog_ui.thumbs,
            &shell.plugin_ui.inline_svgs,
            &shell.audio_cover,
            &shell.timeline_curve,
            [
                shell.theme_illustration.as_ref(),
                shell.theme_home_art.as_ref(),
                shell.document_viewer.image(),
            ],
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
            // GPUI 0.3.0's `WindowImageAtlasCache::request_drop` defers atlas removal
            // until no rendered or in-flight frame references the image.
            #[cfg(any(debug_assertions, feature = "devtools"))]
            let probe = shell.render_probe.clone();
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
        }
        // The preview owns its dispatch tree. Never mount workspace actions,
        // input handlers or media overlays behind the examples.
        #[cfg(any(debug_assertions, feature = "devtools"))]
        if shell.control_preview.is_some() {
            if shell.cursor_hidden {
                self.model.update(cx, |m, _| m.sync_cursor_hidden(false));
            }
            let preview = self.model.read(cx).control_preview.as_ref().unwrap();
            return preview.render(&self.model, window, cx);
        }
        if let Some(size) = self.model.read(cx).changed_viewport(window) {
            self.model
                .update(cx, |m, cx| m.apply_viewport_size(size, cx));
        }

        self.model.update(cx, |m, _| m.sync_native_panels());
        if !platform::IS_MACOS
            && !window.is_window_hovered()
            && self.model.read(cx).has_pointer_hover_state()
        {
            self.model
                .update(cx, |m, cx| m.reconcile_pointer_inside_window(window, cx));
        }

        self.model.update(cx, |m, _| m.sync_page_surface());
        let (updated_title, needs_focus_reconcile, needs_exclusive_pull) = {
            let m = self.model.read(cx);
            let prompt = m.prompt_covers_forms();
            let reconcile = m.chrome.pending_focus_reconcile
                || (!prompt && m.plugins().modal().focus_pending())
                || (prompt && m.text_inputs.is_any_focused(window))
                || (m.text_inputs.form_focus.is_focused(window)
                    && (!m.text_inputs.form_belongs_here(window)
                        || m.text_inputs
                            .active_form_key()
                            .is_none_or(|key| !m.is_form_key_visible(key))))
                || m.overlays.focus.active() != m.has_blocking_overlay();
            let exclusive_pull = m.needs_exclusive_sidebar_pull();
            (
                m.window_title_if_changed(&self.last_window_title),
                reconcile,
                exclusive_pull,
            )
        };
        if needs_exclusive_pull {
            self.model.update(cx, |this, cx| {
                this.sync_exclusive_sidebar_location(cx);
            });
        }
        if needs_focus_reconcile {
            // Some background outcomes carry no Window. Resolve their current
            // ownership before constructing this frame's key contexts.
            self.model.update(cx, |this, cx| {
                this.chrome.pending_focus_reconcile = false;
                this.sync_plugin_modal_focus(window, cx);
                this.reconcile_input_focus(window, cx);
            });
        }
        if let Some(desired_title) = updated_title {
            window.set_window_title(&desired_title);
            self.last_window_title = desired_title;
        }
        let _ = platform::sync_window_appearance_for_tokens(
            window,
            &t,
            &mut self.window_appearance,
            cx,
        );
        let pin_opacity = if platform::IS_MACOS {
            platform::sync_app_menus();
            let shell = self.model.read(cx);
            shell.sync_macos_traffic_lights(window, cx);
            // The first move onto a hidden frameless titlebar mounts the controls.
            // Sync after AppKit unhides its buttons, even without another mouse move.
            let hoverable = shell.should_show_macos_traffic_lights()
                && !window.is_fullscreen()
                && shell.chrome.titlebar_hover;
            self.light_hover.update(window, hoverable)
        } else {
            0.
        };

        let m = self.model.read(cx);
        m.chrome.render.record_render();

        let fullscreen = m.is_fullscreen();
        let pres = m.shell_presentation();
        let recorder_focused = m.text_inputs.recorder_focus.is_focused(window);
        let recording = !m.has_trusted_modal() && m.overlays.is_recording(recorder_focused);
        let probes_reset = m.chrome.probes.clone();
        #[cfg(any(debug_assertions, feature = "devtools"))]
        let wb_probes_reset = m.workbench_ui.probes.clone();

        let mut root_ctx = build_root_key_context(
            recording,
            m.has_blocking_overlay(),
            m.text_inputs.is_any_focused(window),
        );

        if m.app.active_custom_workbench().is_some()
            && !m.has_blocking_overlay()
            && !recording
            && !m.text_inputs.is_any_focused(window)
        {
            root_ctx.add("WorkbenchNavigation");
        }
        let show_overlay_tb = m.show_overlay_titlebar();
        let show_app_menu = m.app_menu_visible();
        let root_has_active_drag = cx.has_active_drag();
        let root_url_drop_hover = m.url_drop_hover;
        let show_root_fallback_drop = m.drop_surface(cx).is_none()
            && (root_has_active_drag || root_url_drop_hover)
            && !m.has_active_modal();
        let root_drop_top = if pres.titlebar == TitlebarState::Docked {
            t.titlebar_h
        } else {
            px(m.overlay_titlebar_height(cx))
        };
        let root_drop_label = drop_overlay_label(
            m.ui_locale(),
            root_has_active_drag && m.playlist_drop_visible(),
            m.window_occupancy(),
            m.settings().single_window,
        );

        let rendered_consent = m.consent_input();
        let rendered_workbench = m.workbench_input();
        let root = div()
            .id("root")
            .relative()
            .key_context(root_ctx)
            // A zero-size focus node keeps menu keys on the root dispatch path
            // without making the whole window a mouse focus target.
            .child(
                div()
                    .absolute()
                    .size(px(0.))
                    .track_focus(&m.text_inputs.overlay_focus),
            )
            .capture_key_down(model_listener(&self.model, move |this, ev, window, cx| {
                this.handle_root_capture_key_down(
                    ev,
                    rendered_workbench,
                    rendered_consent.as_ref(),
                    window,
                    cx,
                )
            }))
            .on_key_down(model_listener(
                &self.model,
                WindowShell::handle_root_key_down,
            ))
            .on_key_up(model_listener(&self.model, WindowShell::handle_root_key_up))
            .on_modifiers_changed(model_listener(
                &self.model,
                WindowShell::handle_root_modifiers_changed,
            ))
            .on_any_mouse_down(model_listener(
                &self.model,
                |this, ev: &gpui::MouseDownEvent, window, cx| {
                    if ev.button != gpui::MouseButton::Left {
                        return;
                    }
                    if this.has_active_modal() {
                        this.blur_modal_form_focus(window, cx);
                        return;
                    }
                    if this.clear_form_key_here(window, cx) {
                        this.notify_ui(cx);
                    }
                    // A GPUI focusable child prevents the default after taking focus.
                    // Re-focusing the surface would discard slider and button navigation.
                    if this.app.active_custom_workbench().is_none() || !window.default_prevented() {
                        this.focus.focus(window, cx);
                    }
                },
            ))
            .size_full()
            .flex()
            .flex_col()
            .font_family(m.window_theme_fonts().ui)
            .text_color(t.text);

        let resizing = m.panels.resize_cursor();
        let top_overlay = m.top_overlay_layer();
        let flow_docked_kind = m.flow_docked_dock_kind();
        let flow_docked_h = m.effective_dock_height(t);
        let popover = popover::for_window(m, None);
        let context_menu = m
            .overlays
            .context_menu
            .as_ref()
            .filter(|m| m.child.is_none())
            .cloned();
        // The next pointer dispatch hit-tests the last rendered scene, which
        // can briefly differ from the model after keyboard activation.
        #[cfg(any(debug_assertions, feature = "devtools"))]
        m.chrome
            .render
            .context_menu_scene
            .set(context_menu.is_some());

        let palette_open = m.overlays.palette_open;
        let custom_workbench_active = m.app.active_custom_workbench().is_some();
        let page_open = m.page_open();
        let panel_frames = (!custom_workbench_active && !page_open)
            .then(|| panels::frames(&self.model, window, cx));
        let panel_confirmation = panels::documents::confirmation(&self.model, cx);
        m.chrome.floating_panel_overlay_mounted.set(
            panel_frames
                .as_ref()
                .is_some_and(|frames| !frames.floating.is_empty()),
        );
        m.chrome
            .panel_confirmation_mounted
            .set(panel_confirmation.is_some());

        let hide_cursor = m.should_hide_os_cursor(window, cx);
        let cursor_needs_sync = hide_cursor != m.cursor_hidden;
        let cursor_needs_restore = !hide_cursor && !m.chrome.cursor_visible;

        if cursor_needs_sync || cursor_needs_restore {
            self.model.update(cx, |shell, _| {
                shell.sync_cursor_hidden(hide_cursor);
                if cursor_needs_restore {
                    shell.chrome.cursor_visible = true;
                    shell.chrome.last_cursor_activity = Instant::now();
                }
            });
        }
        // Hover chrome and capture drags belong to the window. A workbench
        // can have no viewport at all, or hide it while browsing a catalog.
        let on_down = model_listener(&self.model, |this, _: &gpui::MouseDownEvent, _, cx| {
            this.cancel_edge_hover_dwell();
            this.wake_cursor(cx);
        });
        let on_move = model_listener(&self.model, WindowShell::on_root_mouse_move);
        let on_up = model_listener(&self.model, WindowShell::on_root_mouse_up);
        let on_exit = model_listener(&self.model, |this, _: &gpui::MouseExitEvent, window, cx| {
            this.on_window_pointer_exit(window, cx);
        });
        let on_pinch = model_listener(&self.model, WindowShell::handle_pinch);

        actions::bind_window_actions(root, &self.model)
            .on_drop(model_listener(&self.model, WindowShell::open_dropped_paths))
            .on_file_drop_exit(cx.listener(|this, _, window, cx| {
                this.model.update(cx, |m, cx| m.wake_cursor(cx));
                window.refresh();
                cx.notify();
            }))
            .when_some(resizing, |d, cursor| d.cursor(cursor))
            // Reset frame layout probes at the start of prepaint so hidden controls report `None`,
            // and handle native GPUI 0.3.0 `PinchEvent` in bubble phase without `hitbox.is_hovered`
            // suppression (which drops trackpad pinch right after keyboard shortcuts or over HUDs).
            .child(
                canvas(
                    move |_, _, _| {
                        probes_reset.reset_frame_anchors();
                        #[cfg(any(debug_assertions, feature = "devtools"))]
                        wb_probes_reset.reset_frame();
                    },
                    move |_, _, window, _| {
                        // Scrims occlude sibling hitboxes and native drag release may be outside
                        // the client area. Both still belong to the window pointer state machine.
                        window.on_mouse_event(move |event, phase, window, cx| {
                            if phase.capture() {
                                on_down(event, window, cx);
                            }
                        });
                        window.on_mouse_event(move |event, phase, window, cx| {
                            if phase.capture() {
                                on_move(event, window, cx);
                            }
                        });
                        window.on_mouse_event(
                            move |event: &gpui::MouseUpEvent, phase, window, cx| {
                                if phase.capture() && event.button == gpui::MouseButton::Left {
                                    on_up(event, window, cx);
                                }
                            },
                        );
                        window.on_mouse_event(move |event, phase, window, cx| {
                            if phase.capture() {
                                on_exit(event, window, cx);
                            }
                        });
                        window.on_mouse_event(move |ev: &gpui::PinchEvent, phase, window, cx| {
                            if phase.bubble() {
                                on_pinch(ev, window, cx);
                            }
                        });
                    },
                )
                .absolute()
                .size(px(0.)),
            )
            .when(pres.titlebar == TitlebarState::Docked, |d| {
                d.child(titlebar::render_titlebar(
                    &self.model,
                    false,
                    pin_opacity,
                    window,
                    cx,
                ))
            })
            .child({
                if custom_workbench_active {
                    workbench_view::render_custom_workbench(
                        &self.model,
                        |m, w, cx| viewport::render_viewport(m, w, cx).into_any_element(),
                        window,
                        cx,
                    )
                } else {
                    let docked_dock = flow_docked_kind.map(|kind| {
                        viewport::docked_dock_bar(
                            flow_docked_h,
                            t,
                            controls::render_dock(&self.model, kind, window, cx),
                        )
                        .into_any_element()
                    });
                    if let Some(page) = page::render(&self.model, window, cx) {
                        div()
                            .flex_1()
                            .min_h_0()
                            .w_full()
                            .flex()
                            .flex_col()
                            .child(page)
                            .children(docked_dock)
                            .into_any_element()
                    } else {
                        let frames = panel_frames.expect("panel frames built for player layout");
                        let player = div()
                            .flex_1()
                            .min_w(px(0.))
                            .h_full()
                            .flex()
                            .flex_col()
                            .children(frames.top)
                            .child(viewport::render_viewport(&self.model, window, cx))
                            .children(frames.bottom)
                            .children(docked_dock)
                            .into_any_element();
                        let player = div()
                            .relative()
                            .flex_1()
                            .min_w(px(0.))
                            .flex()
                            .overflow_hidden()
                            .children(frames.left)
                            .child(player)
                            .children(frames.right)
                            .children(frames.floating);
                        player.min_h(px(0.)).into_any_element()
                    }
                }
            })
            // The same titlebar overlays media without resizing its surface.
            // (always below anchored overlays & modals)
            .when(show_overlay_tb, |d| {
                // This titlebar occludes the root drop target.
                d.child(
                    div()
                        .absolute()
                        .top_0()
                        .left_0()
                        .right_0()
                        .occlude()
                        .on_drop(model_listener(&self.model, WindowShell::open_dropped_paths))
                        .child(titlebar::render_titlebar(
                            &self.model,
                            true,
                            pin_opacity,
                            window,
                            cx,
                        )),
                )
            })
            // Fallback drop overlay for custom workbench pages or folded notebook
            // pages where no `#video` viewport surface is mounted.
            .when(show_root_fallback_drop, |d| {
                d.child(render_drop_target_overlay(
                    root_drop_label,
                    root_url_drop_hover,
                    t,
                    |el| el.top(root_drop_top).left_0().right_0().bottom_0(),
                ))
            })
            // Layer 2: anchored overlays mounted in strict `ActiveOverlayLayer` order
            // (`Popover < AppMenu < ContextMenu`, matching keyboard & `Esc` priority).
            .when_some(popover, |d, pop| {
                d.child(popover::render_popover(
                    &self.model,
                    pop,
                    fullscreen,
                    window,
                    cx,
                ))
            })
            .when(show_app_menu, |d| {
                d.child(titlebar::render_app_menu(&self.model, window, cx))
            })
            .when_some(context_menu, |d, menu| {
                d.child(context_menu::render_context_menu(
                    &self.model,
                    &menu,
                    window,
                    cx,
                ))
            })
            // Layer 3: modal shells mounted in strict `ActiveOverlayLayer` order
            // (`Palette < BuiltinDialog < FloatingPluginModal < DocumentConfirmation < Trusted`).
            .when(palette_open, |d| {
                d.child(palette::render_command_palette(&self.model, window, cx))
            })
            .children(dialogs::render_builtin_dialog(&self.model, window, cx))
            .children(plugin_ui::render_plugin_modal(&self.model, window, cx))
            .children(panel_confirmation)
            .children({
                #[cfg(feature = "devtools")]
                {
                    devtools_mock::render_devtools_mock_panel(&self.model, window, cx)
                }
                #[cfg(not(feature = "devtools"))]
                {
                    None::<gpui::AnyElement>
                }
            })
            // Mount ONLY the single highest active trusted security prompt so a lower
            // trusted modal never paints over or competes with a higher-priority consent.
            .children(match top_overlay {
                Some(ActiveOverlayLayer::HostConsent) => {
                    plugin_runtime::render_host_consent(&self.model, window, cx)
                }
                Some(
                    ActiveOverlayLayer::TrustedWorkbenchModal
                    | ActiveOverlayLayer::WorkbenchEntryMenu,
                ) => workbench_view::render_trusted_workbench_modals(&self.model, window, cx),
                _ => None,
            })
            // Layer 4: feedback (Toast / OSD / loading pill) always on top
            .children(chrome::render_top_pill(
                &self.model,
                fullscreen,
                window,
                t,
                cx,
            ))
    }
}

/// Awaits a native save dialog opened with `initial_dir`, retrying once via `retry_default`
/// (which should pass an empty initial directory) if the platform rejects `initial_dir` —
/// for example when Windows `IFileSaveDialog` fails `SHCreateItemFromParsingName` on UNC,
/// long (`> 260`), or virtual paths (#376).
pub(in crate::ui) async fn await_save_dialog(
    initial_dir: &Path,
    first: futures::channel::oneshot::Receiver<anyhow::Result<Option<PathBuf>>>,
    retry_default: impl FnOnce() -> Option<
        futures::channel::oneshot::Receiver<anyhow::Result<Option<PathBuf>>>,
    >,
) -> Result<Option<PathBuf>, String> {
    match first.await {
        Ok(Ok(path)) => Ok(path),
        Ok(Err(err)) if !initial_dir.as_os_str().is_empty() => {
            log::warn!(
                "native save dialog failed for initial directory ({err:#}); retrying with default directory"
            );
            let Some(second) = retry_default() else {
                return Err(err.to_string());
            };
            match second.await {
                Ok(Ok(path)) => Ok(path),
                Ok(Err(retry_err)) => {
                    log::warn!("native save dialog fallback failed: {retry_err:#}");
                    Err(retry_err.to_string())
                }
                Err(_) => {
                    log::warn!("native save dialog fallback channel closed");
                    Err("save dialog channel closed".into())
                }
            }
        }
        Ok(Err(err)) => {
            log::warn!("native save dialog failed: {err:#}");
            Err(err.to_string())
        }
        Err(_) => {
            log::warn!("native save dialog channel closed");
            Err("save dialog channel closed".into())
        }
    }
}

#[cfg(test)]
mod contract_tests;

#[cfg(test)]
mod save_dialog_tests {
    use std::path::{Path, PathBuf};

    use futures::channel::oneshot;

    use super::await_save_dialog;

    #[test]
    fn await_save_dialog_retries_with_default_dir_when_initial_dir_fails() {
        let (tx1, rx1) = oneshot::channel();
        tx1.send(Err(anyhow::anyhow!("SHCreateItemFromParsingName failed")))
            .unwrap();
        let mut retried = false;
        let out =
            futures::executor::block_on(await_save_dialog(Path::new(r"\\nas\media"), rx1, || {
                retried = true;
                let (tx2, rx2) = oneshot::channel();
                tx2.send(Ok(Some(PathBuf::from("backup.json")))).unwrap();
                Some(rx2)
            }));
        assert!(retried);
        assert_eq!(out, Ok(Some(PathBuf::from("backup.json"))));
    }

    #[test]
    fn await_save_dialog_propagates_cancel_and_errors_without_retrying_empty_dir() {
        let (tx_cancel, rx_cancel) = oneshot::channel();
        tx_cancel.send(Ok(None)).unwrap();
        let mut retried = false;
        let canceled =
            futures::executor::block_on(await_save_dialog(Path::new("/tmp"), rx_cancel, || {
                retried = true;
                None
            }));
        assert!(!retried);
        assert_eq!(canceled, Ok(None));

        let (tx_empty_err, rx_empty_err) = oneshot::channel();
        tx_empty_err
            .send(Err(anyhow::anyhow!("COM failure")))
            .unwrap();
        let failed =
            futures::executor::block_on(await_save_dialog(Path::new(""), rx_empty_err, || {
                retried = true;
                None
            }));
        assert!(!retried);
        assert!(failed.is_err());

        let (tx_drop, rx_drop) = oneshot::channel();
        drop(tx_drop);
        let closed =
            futures::executor::block_on(await_save_dialog(Path::new("/tmp"), rx_drop, || None));
        assert!(closed.is_err());
    }
}
