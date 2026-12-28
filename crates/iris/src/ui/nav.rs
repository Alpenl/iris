//! Cohesive keyboard navigation controller, pure `ListCursor` helpers, 5-layer root
//! key priority routing, Chinese IME `marked_range` guard helper, and window-captured
//! virtual scrollbar drag coordination.

use gpui::{Context, KeyDownEvent, MouseButton, MouseMoveEvent, ScrollStrategy, Window};
use iris_app::catalog::CatalogItemKey;
use iris_app::sidebar_pages::PlaylistEdit;
use iris_app::{CatalogController, DirRow};
use iris_core::catalog::SidebarMode;

use super::WindowShell;
use super::actions::ContentIntent;
use super::kit::list_row::drag_scrollbar;
use super::kit::text_field::TextFieldKind;
use super::sidebar::{PlaylistNavKey, initial_playlist_focus};
use super::state::{
    ActiveOverlayLayer, BrowsePage, BuiltinDialog, OverlayStackSnapshot, ScrollbarDrag,
    ScrollbarTarget, settings_keys,
};

/// An entry follows the same file through reorder and rescan. Only the
/// pagination control hands its old position to the first newly appended row.
pub(in crate::ui) enum DirectoryFocus {
    Item(CatalogItemKey),
    LoadMore(usize),
}

impl DirectoryFocus {
    fn at(catalog: &CatalogController, index: usize) -> Option<Self> {
        Some(match catalog.row_at(index)? {
            DirRow::Up(_) => return None,
            DirRow::Item(item) => Self::Item(CatalogItemKey::new(item)),
            DirRow::LoadMore(_) => Self::LoadMore(index),
        })
    }

    fn index(&self, catalog: &CatalogController) -> Option<usize> {
        match self {
            Self::Item(key) => key.resolve(catalog).map(|(index, _)| index),
            Self::LoadMore(index) => {
                matches!(catalog.row_at(*index), Some(DirRow::LoadMore(_))).then_some(*index)
            }
        }
    }
}

/// Parse first so unrelated shortcuts never rebuild a live menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::ui) enum MenuKey {
    Up,
    Down,
    Home,
    End,
    Activate,
}

impl MenuKey {
    pub(in crate::ui) fn parse(key: &str, allow_space: bool) -> Option<Self> {
        match key {
            "up" => Some(Self::Up),
            "down" => Some(Self::Down),
            "home" => Some(Self::Home),
            "end" => Some(Self::End),
            "enter" => Some(Self::Activate),
            "space" if allow_space => Some(Self::Activate),
            _ => None,
        }
    }

    pub(in crate::ui) fn target(
        self,
        current: Option<usize>,
        len: usize,
        mut selectable: impl FnMut(usize) -> bool,
    ) -> Option<usize> {
        match self {
            Self::Up => ListCursor::skip_non_selectable(current, -1, len, selectable),
            Self::Down => ListCursor::skip_non_selectable(current, 1, len, selectable),
            Self::Home => ListCursor::edge_selectable(false, len, selectable),
            Self::End => ListCursor::edge_selectable(true, len, selectable),
            Self::Activate => current.filter(|&i| i < len && selectable(i)),
        }
    }
}

/// Pure cursor stepping helpers for flat lists and divider/header-bearing menus.
pub(in crate::ui) struct ListCursor;

impl ListCursor {
    /// Clamps an optional cursor index into `0..len` (returning `None` when `len == 0`).
    pub(in crate::ui) fn clamp(current: Option<usize>, len: usize) -> Option<usize> {
        if len == 0 {
            None
        } else {
            current.map(|i| i.min(len - 1))
        }
    }

    /// Moves a cursor by `delta` with wrap-around across `0..len`.
    /// When `current` is `None`: positive delta picks `0`, negative delta picks `len - 1`.
    pub(in crate::ui) fn move_by(
        current: Option<usize>,
        delta: isize,
        len: usize,
    ) -> Option<usize> {
        if len == 0 {
            return None;
        }
        match current {
            Some(i) => {
                let clamped = i.min(len - 1) as isize;
                Some((clamped + delta).rem_euclid(len as isize) as usize)
            }
            None if delta > 0 => Some(0),
            None if delta < 0 => Some(len - 1),
            None => None,
        }
    }

    /// Jumps to the first (`0`) or last (`len - 1`) item when `len > 0`.
    pub(in crate::ui) fn edge(to_end: bool, len: usize) -> Option<usize> {
        if len == 0 {
            None
        } else if to_end {
            Some(len - 1)
        } else {
            Some(0)
        }
    }

    /// Steps across a list that may contain non-selectable entries (dividers, headers),
    /// wrapping around while skipping indices where `is_selectable(ix)` returns `false`.
    pub(in crate::ui) fn skip_non_selectable<F>(
        current: Option<usize>,
        delta: isize,
        len: usize,
        mut is_selectable: F,
    ) -> Option<usize>
    where
        F: FnMut(usize) -> bool,
    {
        if len == 0 {
            return None;
        }
        if delta == 0 {
            if let Some(ix) = current.filter(|&i| i < len)
                && is_selectable(ix)
            {
                return Some(ix);
            }
            return (0..len).find(|&i| is_selectable(i));
        }
        let step: isize = if delta > 0 { 1 } else { -1 };
        let steps = delta.unsigned_abs();
        let mut cursor = match current {
            Some(i) => i.min(len - 1),
            None => {
                return if step > 0 {
                    (0..len).find(|&i| is_selectable(i))
                } else {
                    (0..len).rev().find(|&i| is_selectable(i))
                };
            }
        };
        for _ in 0..steps {
            let mut found = None;
            for offset in 1..=len {
                let candidate =
                    (cursor as isize + step * offset as isize).rem_euclid(len as isize) as usize;
                if is_selectable(candidate) {
                    found = Some(candidate);
                    break;
                }
            }
            cursor = found?;
        }
        Some(cursor)
    }

    /// Jumps to the first or last index where `is_selectable(ix)` returns `true`.
    pub(in crate::ui) fn edge_selectable<F>(
        to_end: bool,
        len: usize,
        mut is_selectable: F,
    ) -> Option<usize>
    where
        F: FnMut(usize) -> bool,
    {
        if to_end {
            (0..len).rev().find(|&i| is_selectable(i))
        } else {
            (0..len).find(|&i| is_selectable(i))
        }
    }
}

/// Top-most active surface owning `#root` keyboard navigation under the 5-Layer Priority Stack.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::ui) enum RootNavLayer {
    /// Layer 1 (`ShortcutRecorder`) or Layer 2 (active `TextInput`) owns the keystroke.
    Blocked,
    HostConsent,
    TrustedWorkbenchModal,
    WorkbenchEntryMenu,
    PluginModal,
    BuiltinDialog,
    Palette,
    Settings,
    ContextMenu,
    AppMenu,
    Popover,
    Workspace,
}

/// Window-independent snapshot of active overlays/inputs for root keyboard nav priority routing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::ui) struct RootNavSnapshot {
    pub(in crate::ui) recording_shortcut: bool,
    pub(in crate::ui) text_input_focused: bool,
    pub(in crate::ui) overlays: OverlayStackSnapshot,
}

/// Resolves which surface owns `#root` key navigation in strict reverse Z-order,
/// derived from the single [`OverlayStackSnapshot::top_layer`] truth source.
pub(in crate::ui) fn resolve_root_nav_layer(s: RootNavSnapshot) -> RootNavLayer {
    let top = s.overlays.top_layer();
    // Trusted host security prompts preempt all lower surfaces, including transient
    // text-input or shortcut-recorder focus before focus reconciliation completes.
    match top {
        Some(ActiveOverlayLayer::HostConsent) => return RootNavLayer::HostConsent,
        Some(ActiveOverlayLayer::TrustedWorkbenchModal) => {
            return RootNavLayer::TrustedWorkbenchModal;
        }
        Some(ActiveOverlayLayer::WorkbenchEntryMenu) => return RootNavLayer::WorkbenchEntryMenu,
        _ => {}
    }
    if s.recording_shortcut || s.text_input_focused {
        return RootNavLayer::Blocked;
    }
    match top {
        Some(ActiveOverlayLayer::DocumentConfirmation) => RootNavLayer::Blocked,
        Some(ActiveOverlayLayer::FloatingPluginModal) => RootNavLayer::PluginModal,
        Some(ActiveOverlayLayer::BuiltinDialog) => RootNavLayer::BuiltinDialog,
        Some(ActiveOverlayLayer::Palette) => RootNavLayer::Palette,
        Some(ActiveOverlayLayer::Settings) => RootNavLayer::Settings,
        Some(ActiveOverlayLayer::ContextMenu) => RootNavLayer::ContextMenu,
        Some(ActiveOverlayLayer::AppMenu) => RootNavLayer::AppMenu,
        Some(ActiveOverlayLayer::Popover) => RootNavLayer::Popover,
        Some(
            ActiveOverlayLayer::HostConsent
            | ActiveOverlayLayer::TrustedWorkbenchModal
            | ActiveOverlayLayer::WorkbenchEntryMenu,
        ) => unreachable!("trusted security layers resolved above"),
        None => RootNavLayer::Workspace,
    }
}

/// Guard ensuring `TextField` list navigation NEVER steals `Up`/`Down`/`Enter` while
/// an IME composition (`marked_range.is_some()`) or modifier chord is active.
pub(in crate::ui) fn should_intercept_text_field_nav(
    marked_range_active: bool,
    alt: bool,
    ctrl: bool,
    platform: bool,
    key: &str,
) -> bool {
    !marked_range_active && !alt && !ctrl && !platform && matches!(key, "up" | "down" | "enter")
}

/// Returns whether `mods` matches the OS-native Settings tab-switch modifier:
/// `⌘1..6` (`platform`) on macOS, `Ctrl+1..6` or `Alt+1..6` on Windows.
pub(in crate::ui) fn is_settings_tab_shortcut_modifier(
    mods: gpui::Modifiers,
    is_macos: bool,
) -> bool {
    if is_macos {
        mods.platform && !mods.control && !mods.alt && !mods.shift
    } else {
        (mods.control ^ mods.alt) && !mods.platform && !mods.shift
    }
}

/// The focused row wins. Only local searches implicitly open the first result.
/// Without a target the controller handles submission for the visible source.
pub(in crate::ui) fn directory_search_target(
    focused_index: Option<usize>,
    row_count: usize,
    query: &str,
    supports_remote_search: bool,
) -> Option<usize> {
    ListCursor::clamp(focused_index, row_count).or_else(|| {
        (!supports_remote_search && row_count > 0 && !query.trim().is_empty()).then_some(0)
    })
}

impl WindowShell {
    pub(in crate::ui) fn begin_scrollbar_drag(
        &mut self,
        target: ScrollbarTarget,
        grab_offset: f32,
        cx: &mut Context<Self>,
    ) {
        self.chrome.scrub.scrollbar_drag = Some(ScrollbarDrag {
            target,
            grab_offset,
        });
        self.wake_cursor(cx);
        self.notify_ui(cx);
    }

    pub(in crate::ui) fn handle_scrollbar_drag_move(
        &mut self,
        ev: &MouseMoveEvent,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(drag) = self.chrome.scrub.scrollbar_drag else {
            return false;
        };
        if ev.pressed_button != Some(MouseButton::Left) {
            self.chrome.scrub.scrollbar_drag = None;
            self.wake_cursor(cx);
            self.notify_ui(cx);
            return true;
        }
        let handle = match drag.target {
            ScrollbarTarget::Gallery => &self.catalog_ui.gallery.scroll,
            ScrollbarTarget::Files => &self.catalog_ui.dir_scroll,
            ScrollbarTarget::Queue => &self.catalog_ui.queue_scroll,
        };
        drag_scrollbar(handle, ev.position.y, drag.grab_offset);
        self.notify_ui(cx);
        true
    }

    pub(in crate::ui) fn finish_scrollbar_drag(&mut self, cx: &mut Context<Self>) {
        if self.chrome.scrub.scrollbar_drag.take().is_some() {
            self.wake_cursor(cx);
            self.notify_ui(cx);
        }
    }

    /// Root `#root` `on_key_down` handler obeying the 5-Layer Input Priority Stack.
    pub(in crate::ui) fn handle_root_key_down(
        &mut self,
        ev: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mods = ev.keystroke.modifiers;
        let key = ev.keystroke.key.as_str();
        self.reconcile_app_menu();
        let settings = self.is_settings_window(window);
        if !settings && self.dismiss_sidebar_menu_key(key, window, cx) {
            cx.stop_propagation();
            return;
        }
        let layer = resolve_root_nav_layer(RootNavSnapshot {
            recording_shortcut: settings && self.overlays.recording_shortcut.is_some(),
            text_input_focused: self.text_inputs.is_any_focused(window),
            overlays: if settings {
                OverlayStackSnapshot {
                    settings_open: true,
                    has_builtin_dialog: self.overlays.dialog_in_settings,
                    ..Default::default()
                }
            } else {
                self.overlay_stack_snapshot()
            },
        });

        if layer == RootNavLayer::Settings
            && is_settings_tab_shortcut_modifier(mods, crate::platform::IS_MACOS)
        {
            if self.handle_settings_alt_digit(key, cx) {
                cx.stop_propagation();
            }
            return;
        }

        if layer == RootNavLayer::Workspace
            && self.catalog_ui.sidebar_kb_active
            && self.sidebar_is_visible()
            && is_settings_tab_shortcut_modifier(mods, crate::platform::IS_MACOS)
        {
            if self.handle_sidebar_tab_digit(key, window, cx) {
                cx.stop_propagation();
            }
            return;
        }

        if (matches!(
            layer,
            RootNavLayer::PluginModal | RootNavLayer::BuiltinDialog | RootNavLayer::Settings
        ) || (layer == RootNavLayer::Workspace && self.is_active_plugin_modal_inline()))
            && key == "tab"
            && !mods.alt
            && !mods.control
            && !mods.platform
        {
            self.cycle_form_field(mods.shift, window, cx);
            cx.stop_propagation();
            return;
        }

        if mods.alt || mods.control || mods.platform || mods.shift {
            return;
        }

        let handled = match layer {
            RootNavLayer::Blocked
            | RootNavLayer::Palette
            | RootNavLayer::TrustedWorkbenchModal
            | RootNavLayer::WorkbenchEntryMenu => false,
            RootNavLayer::Workspace => {
                if self.sidebar_kb_nav_active() {
                    self.handle_sidebar_workspace_key(key, window, cx)
                } else if self.document_viewer.is_open() {
                    match key {
                        "home" => self.first_document_page(cx),
                        "end" => self.last_document_page(cx),
                        _ => {
                            let Some(intent) =
                                ContentIntent::document_key(&self.live_keymap(), key)
                            else {
                                return;
                            };
                            if !ev.is_held {
                                self.run_content(intent, true, cx);
                            }
                        }
                    }
                    true
                } else {
                    self.gallery_key(key, cx)
                }
            }
            RootNavLayer::HostConsent if key == "enter" => {
                self.approve_host_consent(window, cx);
                true
            }
            RootNavLayer::PluginModal if key == "enter" => {
                self.submit_active_plugin_modal(None, window, cx);
                true
            }
            RootNavLayer::BuiltinDialog => match key {
                "enter" => {
                    if matches!(
                        self.overlays.dialog,
                        Some(
                            BuiltinDialog::ConfirmUninstallPlugin { .. }
                                | BuiltinDialog::PortableConfigImport { .. }
                        )
                    ) {
                        true
                    } else {
                        self.submit_builtin_dialog(window, cx);
                        true
                    }
                }
                "space" => {
                    if let Some(BuiltinDialog::ConfirmUninstallPlugin { keep_data, .. }) =
                        self.overlays.dialog.as_mut()
                    {
                        *keep_data = !*keep_data;
                        self.notify_ui(cx);
                        true
                    } else {
                        false
                    }
                }
                _ => false,
            },
            RootNavLayer::Settings => self.handle_settings_key(key, window, cx),
            RootNavLayer::ContextMenu => self.handle_context_menu_key(key, window, cx),
            RootNavLayer::Popover => self.handle_popover_key(key, window, cx),
            RootNavLayer::AppMenu => self.handle_app_menu_key(key, window, cx),
            _ => false,
        };
        if handled {
            cx.stop_propagation();
        }
    }

    /// Handles `Up`/`Down` inside focused text fields (invoked strictly AFTER IME `marked_range` guard).
    pub(in crate::ui) fn handle_text_field_vertical_nav(
        &mut self,
        kind: &TextFieldKind,
        delta: isize,
        window: &gpui::Window,
        cx: &mut Context<Self>,
    ) -> bool {
        match kind {
            TextFieldKind::Palette => {
                self.move_palette_selection(delta, window, cx);
                true
            }
            TextFieldKind::Search => {
                self.move_directory_search_focus(delta, cx);
                true
            }
            TextFieldKind::Form { key, .. } if key == settings_keys::GLOBAL_SEARCH => {
                self.move_settings_search_focus(delta, cx)
            }
            TextFieldKind::Form { .. } => false,
        }
    }

    pub(in crate::ui) fn directory_focus_index(&self) -> Option<usize> {
        self.catalog_ui.dir_focus.as_ref()?.index(self.catalog())
    }

    pub(in crate::ui) fn move_directory_search_focus(
        &mut self,
        delta: isize,
        cx: &mut Context<Self>,
    ) {
        let len = self.catalog().list_len();
        let Some(next) = ListCursor::move_by(
            self.directory_focus_index()
                .and_then(|i| i.checked_sub(self.catalog().list_offset())),
            delta,
            len,
        ) else {
            self.catalog_ui.dir_focus = None;
            return;
        };
        self.catalog_ui.dir_focus =
            DirectoryFocus::at(self.catalog(), next + self.catalog().list_offset());
        self.catalog_ui
            .dir_scroll
            .scroll_to_item(next, ScrollStrategy::Nearest);
        self.notify_ui(cx);
    }

    pub(in crate::ui) fn submit_or_open_directory_search(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let query = if self.text_inputs.search_open {
            self.text_inputs.search_input.text()
        } else {
            ""
        };
        let focused = self
            .directory_focus_index()
            .and_then(|i| i.checked_sub(self.catalog().list_offset()));
        if self.catalog_ui.dir_focus.is_some() && focused.is_none() {
            return;
        }
        if let Some(ix) = directory_search_target(
            focused,
            self.catalog().list_len(),
            query,
            self.catalog().supports_remote_search(),
        ) {
            self.leave_directory_search(window, cx);
            self.activate_dir_row(ix + self.catalog().list_offset(), cx);
        } else {
            self.submit_directory_search(cx);
        }
    }

    pub(in crate::ui) fn sidebar_kb_nav_active(&self) -> bool {
        self.catalog_ui.sidebar_kb_active
            && match self.catalog().sidebar_mode() {
                SidebarMode::Playlist => self.native_panel_visible(SidebarMode::Playlist),
                SidebarMode::Browse => {
                    self.native_panel_visible(SidebarMode::Browse)
                        && self.effective_browse_page() == BrowsePage::Location
                }
            }
    }

    /// True when keyboard focus is active on a Playlist page displaying an expanded 6-column
    /// episode grid, allowing `Left`/`Right` to move horizontally across grid cells without seeking video.
    pub(in crate::ui) fn sidebar_grid_nav_active(&self) -> bool {
        if !self.sidebar_kb_nav_active() || self.catalog().sidebar_mode() != SidebarMode::Playlist {
            return false;
        }
        let view = self.app.playlist_view();
        (view.number_grid() || self.horizontal_playlist())
            && self.playlist_expansion(&view).upcoming
    }

    pub(in crate::ui) fn activate_sidebar_kb_nav(&mut self, cx: &mut Context<Self>) {
        self.catalog_ui.sidebar_kb_active = true;
        self.sync_sidebar_kb_cursor(cx);
    }

    /// Passive plugin catalog updates only initialize and center the directory cursor when
    /// an async initial page (`!catalog_pagination`) populates a freshly reset Browse view
    /// (`dir_focus_index.is_none()`); pagination and background refreshes clamp in place.
    pub(in crate::ui) const fn should_initial_sync_browse_kb_cursor(
        sidebar_mode: SidebarMode,
        catalog_pagination: bool,
        dir_focus_index: Option<usize>,
    ) -> bool {
        matches!(sidebar_mode, SidebarMode::Browse)
            && !catalog_pagination
            && dir_focus_index.is_none()
    }

    /// Clamps the active sidebar keyboard cursor in place without scrolling the viewport.
    pub(in crate::ui) fn clamp_sidebar_kb_cursor(&mut self) {
        match self.catalog().sidebar_mode() {
            SidebarMode::Browse => {
                if let Some(DirectoryFocus::LoadMore(index)) = self.catalog_ui.dir_focus {
                    self.catalog_ui.dir_focus = DirectoryFocus::at(self.catalog(), index);
                }
            }
            SidebarMode::Playlist => {
                self.clamp_playlist_focus();
            }
        }
    }

    pub(in crate::ui) fn sync_sidebar_kb_cursor(&mut self, cx: &mut Context<Self>) {
        match self.catalog().sidebar_mode() {
            SidebarMode::Browse => {
                let len = self.catalog().list_len();
                if len == 0 {
                    self.catalog_ui.dir_focus = None;
                } else {
                    let cur = self.playback_view().current_media_uri();
                    let ix = self
                        .catalog()
                        .current_row_index(cur.as_ref())
                        .or_else(|| self.directory_focus_index())
                        .unwrap_or(self.catalog().list_offset());
                    let row = ix.saturating_sub(self.catalog().list_offset());
                    self.catalog_ui.dir_focus = DirectoryFocus::at(self.catalog(), ix);
                    self.catalog_ui
                        .dir_scroll
                        .scroll_to_item(row, ScrollStrategy::Center);
                }
            }
            SidebarMode::Playlist => {
                let view = self.app.playlist_view();
                let upcoming = self.playlist_expansion(&view).upcoming;
                let prior = self.focused_playlist_target(&view);
                let next = initial_playlist_focus(&view, prior, upcoming);
                if self.catalog_ui.playlist_selection.focus().is_none() || prior.is_none() {
                    self.catalog_ui
                        .playlist_selection
                        .reset(next.and_then(|target| target.initial_key(&view)));
                }
                if let Some(target) = next {
                    self.scroll_playlist_to_target(target, ScrollStrategy::Center);
                    self.request_playlist_preview_for_focus(cx);
                }
            }
        }
    }

    pub(in crate::ui) fn switch_visible_sidebar_mode(
        &mut self,
        target_mode: SidebarMode,
        reset_browse_home_if_same: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.catalog_ui.source_tab_dropdown_open = false;
        self.plugin_ui.active_slider_drag = None;
        self.cancel_player_inline_form(Some(window), cx);
        if reset_browse_home_if_same
            && !self.browse_panel_detached()
            && target_mode == SidebarMode::Browse
            && self.catalog().sidebar_mode() == target_mode
        {
            // Clicking 浏览 again goes back to its root.
            self.catalog_ui.browse_page = BrowsePage::Home;
            self.catalog_ui.browse_page_gen = self.catalog().dir_generation();
        }
        self.app.catalog_mut().set_sidebar_mode(target_mode);
        self.focus_native_panel(target_mode, cx);
        if self.catalog_ui.sidebar_kb_active {
            self.sync_sidebar_kb_cursor(cx);
        }
        self.sync_exclusive_sidebar_location(cx);
        self.sync_view_timer(cx);
        self.reconcile_input_focus(window, cx);
        self.broadcast_workspace_changed_now(Some(window), cx);
        self.notify_ui(cx);
    }

    fn handle_sidebar_tab_digit(
        &mut self,
        key: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let target_mode = match key {
            "1" => SidebarMode::Playlist,
            "2" => SidebarMode::Browse,
            _ => return false,
        };
        self.switch_visible_sidebar_mode(target_mode, false, window, cx);
        true
    }

    fn cycle_visible_sidebar_tab(
        &mut self,
        delta: isize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let tabs = [SidebarMode::Playlist, SidebarMode::Browse];
        let cur = tabs
            .iter()
            .position(|&m| m == self.catalog().sidebar_mode())
            .unwrap_or(0);
        let next = (cur as isize + delta).rem_euclid(tabs.len() as isize) as usize;
        self.switch_visible_sidebar_mode(tabs[next], false, window, cx);
        true
    }

    fn move_playlist_focus(&mut self, nav_key: PlaylistNavKey, cx: &mut Context<Self>) {
        let Some(next) = self.playlist_step(nav_key) else {
            self.catalog_ui.playlist_selection.reset(None);
            return;
        };
        self.catalog_ui
            .playlist_selection
            .reset(next.key(&self.app.playlist_view()));
        self.scroll_playlist_to_target(next, ScrollStrategy::Nearest);
        self.request_playlist_preview_for_focus(cx);
        self.notify_ui(cx);
    }

    pub(in crate::ui) fn handle_sidebar_workspace_key(
        &mut self,
        key: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        match key {
            "[" => return self.cycle_visible_sidebar_tab(-1, window, cx),
            "]" => return self.cycle_visible_sidebar_tab(1, window, cx),
            "/" => {
                self.dispatch_action_id("toggle_search", window, cx);
                return true;
            }
            _ => {}
        }

        match self.catalog().sidebar_mode() {
            SidebarMode::Browse if self.effective_browse_page() == BrowsePage::Location => {
                let len = self.catalog().list_len();
                match key {
                    "up" => {
                        self.move_directory_search_focus(-1, cx);
                        true
                    }
                    "down" => {
                        self.move_directory_search_focus(1, cx);
                        true
                    }
                    "home" | "end" => {
                        if let Some(next) = ListCursor::edge(key == "end", len) {
                            self.catalog_ui.dir_focus = DirectoryFocus::at(
                                self.catalog(),
                                next + self.catalog().list_offset(),
                            );
                            self.catalog_ui.dir_scroll.scroll_to_item(
                                next,
                                if key == "end" {
                                    ScrollStrategy::Bottom
                                } else {
                                    ScrollStrategy::Top
                                },
                            );
                            self.notify_ui(cx);
                        }
                        true
                    }
                    "enter" => {
                        // A removed entry must not turn Enter into an action on another file.
                        let target = match &self.catalog_ui.dir_focus {
                            Some(focus) => focus.index(self.catalog()),
                            None => (len > 0).then_some(self.catalog().list_offset()),
                        };
                        if let Some(ix) = target {
                            self.activate_dir_row(ix, cx);
                        }
                        true
                    }
                    "backspace" => {
                        if matches!(self.catalog().row_at(0), Some(DirRow::Up(_))) {
                            self.activate_dir_row(0, cx);
                        } else if self.app.exclusive_sidebar_plugin().is_none() {
                            self.show_browse_page(BrowsePage::Home, cx);
                        }
                        true
                    }
                    _ => false,
                }
            }
            SidebarMode::Browse => false,
            SidebarMode::Playlist => {
                let grid_nav = {
                    let view = self.app.playlist_view();
                    (view.number_grid() || self.horizontal_playlist())
                        && self.playlist_expansion(&view).upcoming
                };
                match key {
                    "up" => {
                        self.move_playlist_focus(PlaylistNavKey::Up, cx);
                        true
                    }
                    "down" => {
                        self.move_playlist_focus(PlaylistNavKey::Down, cx);
                        true
                    }
                    "left" if grid_nav => {
                        self.move_playlist_focus(PlaylistNavKey::Left, cx);
                        true
                    }
                    "right" if grid_nav => {
                        self.move_playlist_focus(PlaylistNavKey::Right, cx);
                        true
                    }
                    "home" => {
                        self.move_playlist_focus(PlaylistNavKey::Home, cx);
                        true
                    }
                    "end" => {
                        self.move_playlist_focus(PlaylistNavKey::End, cx);
                        true
                    }
                    "enter" => {
                        let view = self.app.playlist_view();
                        if let Some(row) = self
                            .focused_playlist_target(&view)
                            .and_then(|target| target.key(&view))
                        {
                            self.activate_playlist_row(&row, PlaylistEdit::Play, cx);
                        }
                        true
                    }
                    "backspace" | "delete" => {
                        if let Some(row) = self.catalog_ui.playlist_selection.focus().cloned() {
                            self.remove_playlist_queue_row(&row, true, Some(window), cx);
                        }
                        true
                    }
                    _ => false,
                }
            }
        }
    }

    fn activate_dir_row(&mut self, ix: usize, cx: &mut Context<Self>) {
        let Some(row) = self.catalog().row_at(ix) else {
            return;
        };
        match row {
            DirRow::Up(parent) => self.open_directory_parent(&parent.clone(), cx),
            DirRow::LoadMore(page) => self.load_catalog_page(&page.clone(), cx),
            DirRow::Item(item) => self.activate_directory_item(item.clone(), cx),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        MenuKey, OverlayStackSnapshot, RootNavLayer, RootNavSnapshot,
        is_settings_tab_shortcut_modifier, resolve_root_nav_layer,
    };

    #[test]
    fn document_close_prompt_blocks_shortcuts_without_preempting_host_consent() {
        let mut snapshot = RootNavSnapshot::default();
        snapshot.overlays.has_document_confirmation = true;
        snapshot.overlays.has_floating_plugin_modal = true;
        assert_eq!(resolve_root_nav_layer(snapshot), RootNavLayer::Blocked);
        snapshot.overlays.has_host_consent = true;
        assert_eq!(resolve_root_nav_layer(snapshot), RootNavLayer::HostConsent);
    }

    #[test]
    fn app_menu_and_trusted_modals_match_overlay_stack_z_order() {
        assert_eq!(
            resolve_root_nav_layer(RootNavSnapshot {
                overlays: OverlayStackSnapshot {
                    has_app_menu: true,
                    ..Default::default()
                },
                ..Default::default()
            }),
            RootNavLayer::AppMenu
        );
        // AppMenu outranks Popover identically to render stacking and Esc dismissal.
        assert_eq!(
            resolve_root_nav_layer(RootNavSnapshot {
                overlays: OverlayStackSnapshot {
                    has_popover: true,
                    has_app_menu: true,
                    ..Default::default()
                },
                ..Default::default()
            }),
            RootNavLayer::AppMenu
        );
        assert_eq!(
            resolve_root_nav_layer(RootNavSnapshot {
                text_input_focused: true,
                overlays: OverlayStackSnapshot {
                    has_app_menu: true,
                    ..Default::default()
                },
                ..Default::default()
            }),
            RootNavLayer::Blocked
        );
        // Trusted workbench modals & entry menus preempt all lower modals, menus, and text inputs.
        assert_eq!(
            resolve_root_nav_layer(RootNavSnapshot {
                recording_shortcut: true,
                text_input_focused: true,
                overlays: OverlayStackSnapshot {
                    has_trusted_workbench_modal: true,
                    has_floating_plugin_modal: true,
                    has_builtin_dialog: true,
                    settings_open: true,
                    ..Default::default()
                },
            }),
            RootNavLayer::TrustedWorkbenchModal
        );
        assert_eq!(
            resolve_root_nav_layer(RootNavSnapshot {
                text_input_focused: true,
                overlays: OverlayStackSnapshot {
                    has_workbench_entry_menu: true,
                    has_builtin_dialog: true,
                    has_app_menu: true,
                    ..Default::default()
                },
                ..Default::default()
            }),
            RootNavLayer::WorkbenchEntryMenu
        );
        // HostConsent outranks TrustedWorkbenchModal & WorkbenchEntryMenu.
        assert_eq!(
            resolve_root_nav_layer(RootNavSnapshot {
                overlays: OverlayStackSnapshot {
                    has_host_consent: true,
                    has_trusted_workbench_modal: true,
                    has_workbench_entry_menu: true,
                    ..Default::default()
                },
                ..Default::default()
            }),
            RootNavLayer::HostConsent
        );
    }

    #[test]
    fn list_cursor_menu_key_helper_steps_and_activates_selectables() {
        let items = [false, true, false, true];
        let navigate = |key: &str, current, allow_space| {
            let command = MenuKey::parse(key, allow_space)?;
            Some((command, command.target(current, items.len(), |i| items[i])?))
        };
        assert_eq!(navigate("down", None, false), Some((MenuKey::Down, 1)));
        assert_eq!(navigate("down", Some(1), false), Some((MenuKey::Down, 3)));
        assert_eq!(navigate("home", Some(3), false), Some((MenuKey::Home, 1)));
        assert_eq!(
            navigate("enter", Some(3), false),
            Some((MenuKey::Activate, 3))
        );
        assert_eq!(navigate("space", Some(3), false), None);
        assert_eq!(
            navigate("space", Some(3), true),
            Some((MenuKey::Activate, 3))
        );
        assert_eq!(navigate("enter", Some(0), true), None);
    }

    #[test]
    fn settings_tab_shortcut_modifier_matches_platform_conventions() {
        let cmd = gpui::Modifiers {
            platform: true,
            ..Default::default()
        };
        let ctrl = gpui::Modifiers {
            control: true,
            ..Default::default()
        };
        let alt = gpui::Modifiers {
            alt: true,
            ..Default::default()
        };
        let ctrl_alt = gpui::Modifiers {
            control: true,
            alt: true,
            ..Default::default()
        };
        let shift_cmd = gpui::Modifiers {
            platform: true,
            shift: true,
            ..Default::default()
        };

        assert!(is_settings_tab_shortcut_modifier(cmd, true));
        assert!(!is_settings_tab_shortcut_modifier(alt, true));
        assert!(!is_settings_tab_shortcut_modifier(ctrl, true));
        assert!(!is_settings_tab_shortcut_modifier(shift_cmd, true));

        assert!(is_settings_tab_shortcut_modifier(ctrl, false));
        assert!(is_settings_tab_shortcut_modifier(alt, false));
        assert!(!is_settings_tab_shortcut_modifier(cmd, false));
        assert!(!is_settings_tab_shortcut_modifier(ctrl_alt, false));
    }

    #[test]
    fn passive_catalog_cursor_sync_only_scrolls_fresh_non_paginated_browse_views() {
        use super::{SidebarMode, WindowShell};

        assert!(WindowShell::should_initial_sync_browse_kb_cursor(
            SidebarMode::Browse,
            false,
            None,
        ));
        assert!(!WindowShell::should_initial_sync_browse_kb_cursor(
            SidebarMode::Browse,
            true,
            None,
        ));
        assert!(!WindowShell::should_initial_sync_browse_kb_cursor(
            SidebarMode::Browse,
            false,
            Some(4),
        ));
        assert!(!WindowShell::should_initial_sync_browse_kb_cursor(
            SidebarMode::Playlist,
            false,
            None,
        ));
    }
}
