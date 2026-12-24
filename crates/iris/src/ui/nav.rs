//! Cohesive keyboard navigation controller, pure `ListCursor` helpers, 5-layer root
//! key priority routing, Chinese IME `marked_range` guard helper, and window-captured
//! virtual scrollbar drag coordination.

use gpui::{Context, KeyDownEvent, MouseButton, MouseMoveEvent, ScrollStrategy, Window, point, px};
use iris_app::{ActiveSource, DirRow};
use iris_core::catalog::SidebarMode;

use super::WindowShell;
use super::kit::list_row::scrollbar_offset_for_pointer;
use super::kit::text_field::TextFieldKind;
use super::sidebar::{
    PlaylistFocusTarget, PlaylistNavKey, clamp_playlist_focus, initial_playlist_focus,
    step_playlist_focus,
};
use super::state::{
    ActiveOverlayLayer, BrowsePage, BuiltinDialog, OverlayStackSnapshot, ScrollbarDrag,
    ScrollbarTarget, settings_keys,
};

/// Shared keyboard navigation outcome across `ContextMenu`, `Popover`, and `AppMenu`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::ui) enum MenuKeyAction {
    Move(usize),
    Activate(usize),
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

    /// Unified keyboard navigation (`up`, `down`, `home`, `end`, `enter`, optional `space`)
    /// shared across `ContextMenu`, `Popover`, and `AppMenu`.
    pub(in crate::ui) fn handle_menu_key<F>(
        key: &str,
        current: Option<usize>,
        len: usize,
        allow_space_activate: bool,
        mut is_selectable: F,
    ) -> Option<MenuKeyAction>
    where
        F: FnMut(usize) -> bool,
    {
        match key {
            "up" | "down" => {
                let delta = if key == "down" { 1 } else { -1 };
                Self::skip_non_selectable(current, delta, len, is_selectable)
                    .map(MenuKeyAction::Move)
            }
            "home" | "end" => {
                Self::edge_selectable(key == "end", len, is_selectable).map(MenuKeyAction::Move)
            }
            "enter" => current
                .filter(|&ix| ix < len && is_selectable(ix))
                .map(MenuKeyAction::Activate),
            "space" if allow_space_activate => current
                .filter(|&ix| ix < len && is_selectable(ix))
                .map(MenuKeyAction::Activate),
            _ => None,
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

/// Outcome of pressing `Enter` in the `Files` sidebar search input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::ui) enum DirSearchEnterAction {
    OpenFocused(usize),
    RemoteSearch,
    OpenFirst,
    SubmitOnly,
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

/// Pure decision for `Enter` in `Files` sidebar search: respects explicit `Up`/`Down`
/// focus first, then remote plugin search, then opening the first filtered local row.
pub(in crate::ui) fn resolve_dir_search_enter(
    focused_index: Option<usize>,
    row_count: usize,
    query: &str,
    supports_remote_search: bool,
) -> DirSearchEnterAction {
    if let Some(ix) = ListCursor::clamp(focused_index, row_count) {
        DirSearchEnterAction::OpenFocused(ix)
    } else if supports_remote_search {
        DirSearchEnterAction::RemoteSearch
    } else if !query.trim().is_empty() && row_count > 0 {
        DirSearchEnterAction::OpenFirst
    } else {
        DirSearchEnterAction::SubmitOnly
    }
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
        let (track_top_y, view_h, max_y, cur_x) = {
            let st = handle.0.borrow();
            let b = st.base_handle.bounds();
            (
                f32::from(b.origin.y),
                f32::from(b.size.height),
                f32::from(st.base_handle.max_offset().y),
                st.base_handle.offset().x,
            )
        };
        let local_y = f32::from(ev.position.y) - track_top_y;
        let next_y = scrollbar_offset_for_pointer(local_y, view_h, max_y, drag.grab_offset);
        {
            let mut st = handle.0.borrow_mut();
            st.deferred_scroll_to_item = None;
            st.base_handle.set_offset(point(cur_x, px(next_y)));
        }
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
        let layer = resolve_root_nav_layer(RootNavSnapshot {
            recording_shortcut: self.overlays.recording_shortcut.is_some(),
            text_input_focused: self.text_inputs.is_any_focused(window),
            overlays: self.overlay_stack_snapshot(),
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
                        Some(BuiltinDialog::ConfirmUninstallPlugin { .. })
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
        cx: &mut Context<Self>,
    ) -> bool {
        match kind {
            TextFieldKind::Palette => {
                self.move_palette_selection(delta, cx);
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

    pub(in crate::ui) fn move_directory_search_focus(
        &mut self,
        delta: isize,
        cx: &mut Context<Self>,
    ) {
        let len = self.catalog().rows().len();
        let Some(next) = ListCursor::move_by(self.catalog_ui.dir_focus_index, delta, len) else {
            self.catalog_ui.dir_focus_index = None;
            return;
        };
        self.catalog_ui.dir_focus_index = Some(next);
        self.catalog_ui
            .dir_scroll
            .scroll_to_item(next, ScrollStrategy::Nearest);
        self.notify_ui(cx);
    }

    pub(in crate::ui) fn submit_or_open_directory_search(&mut self, cx: &mut Context<Self>) {
        let supports_remote = matches!(
            self.catalog().active_source(),
            ActiveSource::Plugin(ps) if ps.supports_search
        );
        let row_count = self.catalog().rows().len();
        let query = if self.text_inputs.search_open {
            self.text_inputs.search_input.text()
        } else {
            ""
        };
        match resolve_dir_search_enter(
            self.catalog_ui.dir_focus_index,
            row_count,
            query,
            supports_remote,
        ) {
            DirSearchEnterAction::OpenFocused(ix) => {
                self.activate_dir_row(ix, cx);
            }
            DirSearchEnterAction::OpenFirst => {
                self.activate_dir_row(0, cx);
            }
            DirSearchEnterAction::RemoteSearch | DirSearchEnterAction::SubmitOnly => {
                self.catalog_ui.dir_focus_index = None;
                self.submit_directory_search(cx);
            }
        }
    }

    pub(in crate::ui) fn sidebar_kb_nav_active(&self) -> bool {
        self.catalog_ui.sidebar_kb_active
            && self.sidebar_is_visible()
            && match self.app.sidebar_mode() {
                SidebarMode::Playlist => true,
                SidebarMode::Browse => self.effective_browse_page() == BrowsePage::Location,
            }
    }

    /// True when keyboard focus is active on a Playlist page displaying a 6-column episode grid,
    /// allowing `Left`/`Right` to move horizontally across grid cells without seeking video.
    pub(in crate::ui) fn sidebar_grid_nav_active(&self) -> bool {
        self.sidebar_kb_nav_active()
            && self.app.sidebar_mode() == SidebarMode::Playlist
            && self.app.playlist_view().number_grid()
    }

    pub(in crate::ui) fn activate_sidebar_kb_nav(&mut self) {
        self.catalog_ui.sidebar_kb_active = true;
        self.sync_sidebar_kb_cursor();
    }

    pub(in crate::ui) fn sync_sidebar_kb_cursor(&mut self) {
        match self.app.sidebar_mode() {
            SidebarMode::Browse => {
                let len = self.catalog().rows().len();
                if len == 0 {
                    self.catalog_ui.dir_focus_index = None;
                } else {
                    let cur = self.playback_view().current_media_uri();
                    let ix = self
                        .catalog()
                        .current_row_index(cur.as_ref())
                        .or_else(|| ListCursor::clamp(self.catalog_ui.dir_focus_index, len))
                        .unwrap_or(0);
                    self.catalog_ui.dir_focus_index = Some(ix);
                    self.catalog_ui
                        .dir_scroll
                        .scroll_to_item(ix, ScrollStrategy::Center);
                }
            }
            SidebarMode::Playlist => {
                let next = {
                    let view = self.app.playlist_view();
                    initial_playlist_focus(&view, self.catalog_ui.playlist_focus)
                };
                self.catalog_ui.playlist_focus = next;
                if let Some(target) = next {
                    self.scroll_playlist_to_target(target, ScrollStrategy::Center);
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
        self.cancel_inline_plugin_form(Some(window), cx);
        if reset_browse_home_if_same
            && target_mode == SidebarMode::Browse
            && self.app.sidebar_mode() == target_mode
        {
            // Clicking 浏览 again goes back to its root.
            self.catalog_ui.browse_page = BrowsePage::Home;
            self.catalog_ui.browse_page_gen = self.catalog().dir_generation();
        }
        self.app.set_sidebar_mode(target_mode);
        self.focus_native_panel(target_mode, cx);
        if self.catalog_ui.sidebar_kb_active {
            self.sync_sidebar_kb_cursor();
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
            .position(|&m| m == self.app.sidebar_mode())
            .unwrap_or(0);
        let next = (cur as isize + delta).rem_euclid(tabs.len() as isize) as usize;
        self.switch_visible_sidebar_mode(tabs[next], false, window, cx);
        true
    }

    fn move_playlist_focus(&mut self, nav_key: PlaylistNavKey, cx: &mut Context<Self>) {
        let Some(next) = ({
            let view = self.app.playlist_view();
            step_playlist_focus(&view, self.catalog_ui.playlist_focus, nav_key)
        }) else {
            self.catalog_ui.playlist_focus = None;
            return;
        };
        self.catalog_ui.playlist_focus = Some(next);
        self.scroll_playlist_to_target(next, ScrollStrategy::Nearest);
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

        match self.app.sidebar_mode() {
            SidebarMode::Browse if self.effective_browse_page() == BrowsePage::Location => {
                let len = self.catalog().rows().len();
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
                            self.catalog_ui.dir_focus_index = Some(next);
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
                        if let Some(ix) = ListCursor::clamp(self.catalog_ui.dir_focus_index, len)
                            .or_else(|| (len > 0).then_some(0))
                        {
                            self.activate_dir_row(ix, cx);
                        }
                        true
                    }
                    "backspace" => {
                        if matches!(self.catalog().rows().first(), Some(DirRow::Up { .. })) {
                            self.activate_dir_row(0, cx);
                        }
                        true
                    }
                    _ => false,
                }
            }
            SidebarMode::Browse => false,
            SidebarMode::Playlist => {
                let number_grid = self.app.playlist_view().number_grid();
                match key {
                    "up" => {
                        self.move_playlist_focus(PlaylistNavKey::Up, cx);
                        true
                    }
                    "down" => {
                        self.move_playlist_focus(PlaylistNavKey::Down, cx);
                        true
                    }
                    "left" if number_grid => {
                        self.move_playlist_focus(PlaylistNavKey::Left, cx);
                        true
                    }
                    "right" if number_grid => {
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
                        let action = {
                            let view = self.app.playlist_view();
                            let target =
                                clamp_playlist_focus(&view, self.catalog_ui.playlist_focus)
                                    .or_else(|| initial_playlist_focus(&view, None));
                            match target {
                                Some(PlaylistFocusTarget::Queue(qix)) => Some(Ok(qix)),
                                Some(PlaylistFocusTarget::Source(six)) => {
                                    view.source_row(six).map(Err)
                                }
                                None => None,
                            }
                        };
                        match action {
                            Some(Ok(qix)) => self.play_queue_row(qix, cx),
                            Some(Err(row)) => self.open_playlist_target(row.target, row.title, cx),
                            None => {}
                        }
                        true
                    }
                    "backspace" | "delete" => {
                        let target = {
                            let view = self.app.playlist_view();
                            clamp_playlist_focus(&view, self.catalog_ui.playlist_focus)
                        };
                        if let Some(PlaylistFocusTarget::Queue(qix)) = target {
                            self.app.remove_queue_at(qix);
                            let next = {
                                let next_view = self.app.playlist_view();
                                clamp_playlist_focus(
                                    &next_view,
                                    Some(PlaylistFocusTarget::Queue(qix)),
                                )
                                .or_else(|| initial_playlist_focus(&next_view, None))
                            };
                            self.catalog_ui.playlist_focus = next;
                            self.broadcast_queue_changed_now(Some(window), cx);
                            self.notify_ui(cx);
                        }
                        true
                    }
                    _ => false,
                }
            }
        }
    }

    fn activate_dir_row(&mut self, ix: usize, cx: &mut Context<Self>) {
        let Some(row) = self.catalog().rows().get(ix).cloned() else {
            return;
        };
        match row {
            DirRow::Up {
                parent_local,
                parent_plugin,
            } => {
                self.catalog_ui.dir_focus_index = None;
                if let Some(p) = parent_local {
                    self.open_path(&p, cx);
                } else if let Some((pid, sid, fid)) = parent_plugin {
                    self.browse_plugin_source(&pid, &sid, fid, None, None, cx);
                }
            }
            DirRow::LoadMore {
                plugin_id,
                source_id,
                folder_id,
                next_page,
            } => {
                self.browse_plugin_source(
                    &plugin_id,
                    &source_id,
                    folder_id,
                    Some(next_page),
                    None,
                    cx,
                );
            }
            DirRow::Item(item) => {
                let is_folder = item.is_folder();
                if is_folder {
                    self.catalog_ui.dir_focus_index = None;
                }
                self.open_catalog_item(item, cx);
                // A drawer over the video gets out of the way once something starts playing.
                if !is_folder {
                    self.dismiss_floating_sidebar_if_open(cx);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        ListCursor, MenuKeyAction, OverlayStackSnapshot, RootNavLayer, RootNavSnapshot,
        is_settings_tab_shortcut_modifier, resolve_root_nav_layer,
    };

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
        assert_eq!(
            ListCursor::handle_menu_key("down", None, items.len(), false, |i| items[i]),
            Some(MenuKeyAction::Move(1))
        );
        assert_eq!(
            ListCursor::handle_menu_key("down", Some(1), items.len(), false, |i| items[i]),
            Some(MenuKeyAction::Move(3))
        );
        assert_eq!(
            ListCursor::handle_menu_key("home", Some(3), items.len(), false, |i| items[i]),
            Some(MenuKeyAction::Move(1))
        );
        assert_eq!(
            ListCursor::handle_menu_key("enter", Some(3), items.len(), false, |i| items[i]),
            Some(MenuKeyAction::Activate(3))
        );
        assert_eq!(
            ListCursor::handle_menu_key("space", Some(3), items.len(), false, |i| items[i]),
            None
        );
        assert_eq!(
            ListCursor::handle_menu_key("space", Some(3), items.len(), true, |i| items[i]),
            Some(MenuKeyAction::Activate(3))
        );
        assert_eq!(
            ListCursor::handle_menu_key("enter", Some(0), items.len(), true, |i| items[i]),
            None
        );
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
}
