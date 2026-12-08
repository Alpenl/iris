//! Cohesive keyboard navigation controller, pure `ListCursor` helpers, 5-layer root
//! key priority routing, Chinese IME `marked_range` guard helper, and window-captured
//! virtual scrollbar drag coordination.

use gpui::{Context, KeyDownEvent, MouseButton, MouseMoveEvent, ScrollStrategy, Window, point, px};
use iris_app::{ActiveSource, DirRow};
use iris_core::catalog::SidebarMode;
use iris_core::library::Kind;

use super::WindowShell;
use super::kit::list_row::scrollbar_offset_for_pointer;
use super::kit::text_field::TextFieldKind;
use super::state::{BuiltinDialog, ScrollbarDrag, ScrollbarTarget, settings_keys};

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
    PluginModal,
    BuiltinDialog,
    Palette,
    Settings,
    ContextMenu,
    Popover,
    AppMenu,
    Workspace,
}

/// Window-independent snapshot of active overlays/inputs for root keyboard nav priority routing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::ui) struct RootNavSnapshot {
    pub(in crate::ui) recording_shortcut: bool,
    pub(in crate::ui) text_input_focused: bool,
    pub(in crate::ui) has_host_consent: bool,
    pub(in crate::ui) has_plugin_modal: bool,
    pub(in crate::ui) has_builtin_dialog: bool,
    pub(in crate::ui) palette_open: bool,
    pub(in crate::ui) settings_open: bool,
    pub(in crate::ui) has_context_menu: bool,
    pub(in crate::ui) has_popover: bool,
    pub(in crate::ui) has_app_menu: bool,
}

/// Resolves which surface owns `#root` key navigation in strict reverse Z-order.
pub(in crate::ui) fn resolve_root_nav_layer(s: RootNavSnapshot) -> RootNavLayer {
    if s.recording_shortcut || s.text_input_focused {
        RootNavLayer::Blocked
    } else if s.has_host_consent {
        RootNavLayer::HostConsent
    } else if s.has_plugin_modal {
        RootNavLayer::PluginModal
    } else if s.has_builtin_dialog {
        RootNavLayer::BuiltinDialog
    } else if s.palette_open {
        RootNavLayer::Palette
    } else if s.settings_open {
        RootNavLayer::Settings
    } else if s.has_context_menu {
        RootNavLayer::ContextMenu
    } else if s.has_popover {
        RootNavLayer::Popover
    } else if s.has_app_menu {
        RootNavLayer::AppMenu
    } else {
        RootNavLayer::Workspace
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
            ScrollbarTarget::Files => &self.catalog_ui.dir_scroll,
            ScrollbarTarget::Queue => &self.catalog_ui.queue_scroll,
        };
        let (track_top_y, view_h, max_y, cur_x) = {
            let st = handle.0.borrow();
            let b = st.base_handle.bounds();
            (
                f32::from(b.origin.y),
                f32::from(b.size.height),
                f32::from(st.base_handle.max_offset().height),
                st.base_handle.offset().x,
            )
        };
        let local_y = f32::from(ev.position.y) - track_top_y;
        let next_y = scrollbar_offset_for_pointer(local_y, view_h, max_y, drag.grab_offset);
        handle
            .0
            .borrow()
            .base_handle
            .set_offset(point(cur_x, px(next_y)));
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
            has_host_consent: self.has_host_consent(),
            has_plugin_modal: self.plugins().active_modal().is_some(),
            has_builtin_dialog: self.overlays.dialog.is_some(),
            palette_open: self.overlays.palette_open,
            settings_open: self.overlays.settings_open,
            has_context_menu: self.overlays.context_menu.is_some(),
            has_popover: self.overlays.popover.is_some(),
            has_app_menu: self.app_menu_visible(),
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
            && self.sidebar_kb_nav_active()
            && is_settings_tab_shortcut_modifier(mods, crate::platform::IS_MACOS)
        {
            if self.handle_sidebar_tab_digit(key, window, cx) {
                cx.stop_propagation();
            }
            return;
        }

        if matches!(layer, RootNavLayer::PluginModal | RootNavLayer::Settings)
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
            RootNavLayer::Blocked | RootNavLayer::Palette => false,
            RootNavLayer::Workspace => {
                self.sidebar_kb_nav_active() && self.handle_sidebar_workspace_key(key, window, cx)
            }
            RootNavLayer::HostConsent if key == "enter" => {
                self.approve_host_consent(window, cx);
                true
            }
            RootNavLayer::PluginModal if key == "enter" => {
                self.submit_active_plugin_modal(window, cx);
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
        let strategy = if next == 0 {
            ScrollStrategy::Top
        } else if next + 1 == len || delta > 0 {
            ScrollStrategy::Bottom
        } else {
            ScrollStrategy::Top
        };
        self.catalog_ui.dir_scroll.scroll_to_item(next, strategy);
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
        self.catalog_ui.sidebar_kb_active && self.sidebar_is_visible()
    }

    pub(in crate::ui) fn activate_sidebar_kb_nav(&mut self) {
        self.catalog_ui.sidebar_kb_active = true;
        self.sync_sidebar_kb_cursor();
    }

    pub(in crate::ui) fn sync_sidebar_kb_cursor(&mut self) {
        match self.catalog().sidebar_mode() {
            SidebarMode::Files => {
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
            SidebarMode::Queue => {
                let len = self.catalog().queue().len();
                if len == 0 {
                    self.catalog_ui.queue_focus_index = None;
                } else {
                    let cur = self.playback_view().current_media_uri();
                    let cur_ix = cur
                        .as_ref()
                        .and_then(|u| self.catalog().queue().position_of(u));
                    let ix = cur_ix
                        .or_else(|| ListCursor::clamp(self.catalog_ui.queue_focus_index, len))
                        .unwrap_or(0);
                    self.catalog_ui.queue_focus_index = Some(ix);
                    self.catalog_ui
                        .queue_scroll
                        .scroll_to_item(ix, ScrollStrategy::Center);
                }
            }
            SidebarMode::Sources | SidebarMode::Plugins => {}
        }
    }

    fn switch_visible_sidebar_mode(
        &mut self,
        target_mode: SidebarMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.catalog_ui.hovered_queue_row = None;
        self.catalog_ui.hovered_recent_row = None;
        self.plugin_ui.active_slider_drag = None;
        self.app.set_sidebar_mode(target_mode);
        self.sync_sidebar_kb_cursor();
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
        let idx = match key {
            "1" => 0,
            "2" => 1,
            "3" => 2,
            "4" => 3,
            _ => return false,
        };
        let tabs = self.app.effective_sidebar_tabs();
        let Some(&target_mode) = tabs.get(idx) else {
            return false;
        };
        self.switch_visible_sidebar_mode(target_mode, window, cx);
        true
    }

    fn cycle_visible_sidebar_tab(
        &mut self,
        delta: isize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let tabs = self.app.effective_sidebar_tabs();
        if tabs.len() < 2 {
            return false;
        }
        let cur = tabs
            .iter()
            .position(|&m| m == self.catalog().sidebar_mode())
            .unwrap_or(0);
        let next = (cur as isize + delta).rem_euclid(tabs.len() as isize) as usize;
        self.switch_visible_sidebar_mode(tabs[next], window, cx);
        true
    }

    fn move_queue_focus(&mut self, delta: isize, cx: &mut Context<Self>) {
        let len = self.catalog().queue().len();
        let Some(next) = ListCursor::move_by(self.catalog_ui.queue_focus_index, delta, len) else {
            self.catalog_ui.queue_focus_index = None;
            return;
        };
        self.catalog_ui.queue_focus_index = Some(next);
        let strategy = if next == 0 {
            ScrollStrategy::Top
        } else if next + 1 == len || delta > 0 {
            ScrollStrategy::Bottom
        } else {
            ScrollStrategy::Top
        };
        self.catalog_ui.queue_scroll.scroll_to_item(next, strategy);
        self.notify_ui(cx);
    }

    fn handle_sidebar_workspace_key(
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
            "space" => {
                return match self.playback_view().kind() {
                    Some(Kind::Video | Kind::Audio) => {
                        self.dispatch_action_id("toggle_pause", window, cx);
                        true
                    }
                    Some(Kind::Photo) => {
                        self.dispatch_action_id("toggle_image_size", window, cx);
                        true
                    }
                    None => false,
                };
            }
            "left" | "right" => {
                let forward = key == "right";
                return match self.playback_view().kind() {
                    Some(Kind::Video | Kind::Audio) => {
                        self.dispatch_action_id(
                            if forward { "seek_forward" } else { "seek_back" },
                            window,
                            cx,
                        );
                        true
                    }
                    Some(Kind::Photo) => {
                        self.dispatch_action_id(
                            if forward { "photo_next" } else { "photo_prev" },
                            window,
                            cx,
                        );
                        true
                    }
                    None => false,
                };
            }
            _ => {}
        }

        match self.catalog().sidebar_mode() {
            SidebarMode::Files => {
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
            SidebarMode::Queue => {
                let len = self.catalog().queue().len();
                match key {
                    "up" => {
                        self.move_queue_focus(-1, cx);
                        true
                    }
                    "down" => {
                        self.move_queue_focus(1, cx);
                        true
                    }
                    "home" | "end" => {
                        if let Some(next) = ListCursor::edge(key == "end", len) {
                            self.catalog_ui.queue_focus_index = Some(next);
                            self.catalog_ui.queue_scroll.scroll_to_item(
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
                        if let Some(ix) = ListCursor::clamp(self.catalog_ui.queue_focus_index, len)
                            .or_else(|| (len > 0).then_some(0))
                            && let Some(item) = self.catalog().queue().get(ix).cloned()
                        {
                            self.open_media_uri(&item.uri, Some(item.title), cx);
                        }
                        true
                    }
                    "backspace" | "delete" => {
                        if let Some(ix) = ListCursor::clamp(self.catalog_ui.queue_focus_index, len)
                        {
                            self.app.remove_queue_at(ix);
                            let new_len = self.catalog().queue().len();
                            self.catalog_ui.queue_focus_index =
                                ListCursor::clamp(Some(ix), new_len);
                            self.catalog_ui.hovered_queue_row =
                                self.catalog_ui.hovered_queue_row.filter(|&h| h < new_len);
                            self.broadcast_queue_changed_now(Some(window), cx);
                            self.notify_ui(cx);
                        }
                        true
                    }
                    _ => false,
                }
            }
            SidebarMode::Sources | SidebarMode::Plugins => false,
        }
    }

    fn activate_dir_row(&mut self, ix: usize, cx: &mut Context<Self>) {
        let Some(row) = self.catalog().rows().get(ix).cloned() else {
            return;
        };
        let keep_kb = self.catalog_ui.sidebar_kb_active;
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
                if keep_kb {
                    self.sync_sidebar_kb_cursor();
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
                if is_folder && keep_kb {
                    self.sync_sidebar_kb_cursor();
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        RootNavLayer, RootNavSnapshot, is_settings_tab_shortcut_modifier, resolve_root_nav_layer,
    };

    #[test]
    fn app_menu_root_nav_layer_sits_below_modals_and_above_workspace() {
        assert_eq!(
            resolve_root_nav_layer(RootNavSnapshot {
                has_app_menu: true,
                ..Default::default()
            }),
            RootNavLayer::AppMenu
        );
        assert_eq!(
            resolve_root_nav_layer(RootNavSnapshot {
                has_popover: true,
                has_app_menu: true,
                ..Default::default()
            }),
            RootNavLayer::Popover
        );
        assert_eq!(
            resolve_root_nav_layer(RootNavSnapshot {
                text_input_focused: true,
                has_app_menu: true,
                ..Default::default()
            }),
            RootNavLayer::Blocked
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
