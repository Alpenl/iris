//! Window-owned overlays combine the live menu models with shared focus
//! and input state. Lower-level controls only need the layer snapshot.

use std::cell::OnceCell;
use std::time::Instant;

use gpui::{ScrollHandle, SharedString, Task};
use iris_core::keymap::ShortcutConflict;

use super::kit::text_buffer::TextInputBuffers;
use super::popover::PopoverSelection;
use super::state::{
    ActiveOverlayLayer, AppMenuState, AppearanceView, BuiltinDialog, ContextMenu, DirectoryPopup,
    EscapeStep, FormKeyScope, GeneralView, OverlayFocus, OverlayStackSnapshot, PlaybackView,
    PluginFormLayer, PluginsView, PopoverKind, RESET_ALL_SHORTCUTS, RecordingShortcut, SettingsTab,
    ShortcutFilter, TracksView, classify_form_key, settings_keys,
};
use crate::platform::FileAssociationStatus;

/// Manages mutually exclusive modals, popovers, command palette, and shortcut recorder.
pub(super) struct OverlayState {
    pub(super) focus: OverlayFocus,
    pub(super) settings_focus: OverlayFocus,
    pub(super) dir_popup: DirectoryPopup,
    pub(super) settings_open: bool,
    pub(super) settings_tab: SettingsTab,
    pub(super) settings_search_index: Option<usize>,
    pub(super) settings_tab_kb_focused: bool,
    pub(super) settings_scroll: ScrollHandle,
    pub(super) general_view: GeneralView,
    pub(super) appearance_view: AppearanceView,
    pub(super) playback_view: PlaybackView,
    pub(super) tracks_view: TracksView,
    pub(super) plugins_view: PluginsView,
    pub(super) plugin_detail: Option<String>,
    pub(super) shortcut_filter: ShortcutFilter,
    pub(super) info_open: bool,
    pub(super) info_pinned: bool,
    pub(super) info_pos: Option<(f32, f32)>,
    pub(super) info_drag: Option<(f32, f32, f32, f32)>,
    pub(super) stats_hud_open: bool,
    pub(super) info_scroll: ScrollHandle,
    pub(super) popover: Option<PopoverKind>,
    pub(super) popover_selection: Option<PopoverSelection>,
    pub(super) popover_view: super::popover::PopoverView,
    pub(super) context_menu: Option<ContextMenu>,
    pub(super) context_menu_selection: Option<gpui::ElementId>,
    pub(super) context_submenu_parent: Option<gpui::ElementId>,
    pub(in crate::ui) app_menu: Option<AppMenuState>,
    pub(super) palette_open: bool,
    pub(super) palette_selection: OnceCell<(usize, gpui::ElementId)>,
    pub(super) palette_media: std::cell::RefCell<Option<super::palette::PaletteMedia>>,
    pub(super) palette_scroll: gpui::ListState,
    pub(super) popover_rows: gpui::ListState,
    pub(super) menu_scroll: ScrollHandle,
    pub(super) dialog: Option<BuiltinDialog>,
    pub(super) dialog_in_settings: bool,
    pub(super) dialog_error: Option<SharedString>,
    pub(super) recording_shortcut: Option<RecordingShortcut>,
    pub(super) shortcut_conflict: Option<ShortcutConflict>,
    pub(super) pending_confirm: Option<(String, Instant)>,
    pub(super) pending_confirm_task: Option<Task<()>>,
    pub(super) thumbnail_status: Option<crate::platform::thumbnails::Status>,
    pub(super) file_association_status: Option<FileAssociationStatus>,
    pub(super) portable_import_probe: Option<iris_core::portable_import::PortableImportCandidate>,
    pub(super) backup_selection: iris_core::backup::BackupSelection,
}

impl Default for OverlayState {
    fn default() -> Self {
        Self {
            focus: Default::default(),
            settings_focus: Default::default(),
            dir_popup: DirectoryPopup::Hidden,
            settings_open: false,
            settings_tab: SettingsTab::General,
            settings_search_index: None,
            settings_tab_kb_focused: false,
            settings_scroll: ScrollHandle::new(),
            general_view: GeneralView::Basic,
            appearance_view: AppearanceView::ThemeFonts,
            playback_view: PlaybackView::Video,
            tracks_view: TracksView::Subtitles,
            plugins_view: PluginsView::Installed,
            plugin_detail: None,
            shortcut_filter: ShortcutFilter::All,
            info_open: false,
            info_pinned: false,
            info_pos: None,
            info_drag: None,
            stats_hud_open: false,
            info_scroll: ScrollHandle::new(),
            popover: None,
            popover_selection: None,
            popover_view: Default::default(),
            context_menu: None,
            context_menu_selection: None,
            context_submenu_parent: None,
            app_menu: None,
            palette_open: false,
            palette_selection: OnceCell::new(),
            palette_media: Default::default(),
            palette_scroll: gpui::ListState::new(0, gpui::ListAlignment::Top, gpui::px(96.)),
            popover_rows: gpui::ListState::new(0, gpui::ListAlignment::Top, gpui::px(96.)),
            menu_scroll: ScrollHandle::new(),
            dialog: None,
            dialog_in_settings: false,
            dialog_error: None,
            recording_shortcut: None,
            shortcut_conflict: None,
            pending_confirm: None,
            pending_confirm_task: None,
            thumbnail_status: None,
            file_association_status: None,
            portable_import_probe: None,
            backup_selection: Default::default(),
        }
    }
}

impl OverlayState {
    /// Returns whether any media stats surface (Media Info card or Stats HUD) is active.
    pub(super) fn stats_overlay_open(&self) -> bool {
        self.info_open || self.stats_hud_open
    }

    /// Closes both the Media Info card and the Stats HUD overlay.
    pub(super) fn close_stats_overlays(&mut self) {
        self.info_open = false;
        self.info_drag = None;
        self.stats_hud_open = false;
    }

    /// Toggles the floating Media Info card, closing the Stats HUD when opening so
    /// the two stats surfaces remain mutually exclusive.
    pub(super) fn toggle_info_card(&mut self) -> bool {
        self.info_open = !self.info_open;
        if self.info_open {
            self.stats_hud_open = false;
        } else {
            self.info_drag = None;
        }
        self.info_open
    }

    /// Toggles the transparent on-screen Stats HUD, closing the Media Info card when
    /// opening so the two stats surfaces never overlap.
    pub(super) fn toggle_stats_hud(&mut self) -> bool {
        self.stats_hud_open = !self.stats_hud_open;
        if self.stats_hud_open {
            self.info_open = false;
            self.info_drag = None;
        }
        self.stats_hud_open
    }

    pub(super) fn focus_for(&mut self, settings: bool) -> &mut OverlayFocus {
        if settings {
            &mut self.settings_focus
        } else {
            &mut self.focus
        }
    }

    pub(super) fn has_menu_or_modal(&self) -> bool {
        self.popover.is_some()
            || self.palette_open
            || self.context_menu.is_some()
            || self.app_menu.is_some()
            || (self.dialog.is_some() && !self.dialog_in_settings)
    }

    pub(super) fn finish_profile_import(
        &mut self,
        buffers: &mut TextInputBuffers,
        settings_changed: bool,
    ) {
        self.recording_shortcut = None;
        self.shortcut_conflict = None;
        if settings_changed {
            settings_keys::clear_font_drafts(buffers);
        }
    }

    /// Deleting an unbound preset or removing a plugin can invalidate the
    /// recording target without changing the keymap. A conflict may outlive
    /// its recorder after "Locate". Return whether focus needs repair.
    pub(super) fn reconcile_shortcut_edits(
        &mut self,
        keymap_changed: bool,
        target_exists: impl FnOnce(&str) -> bool,
    ) -> bool {
        if !keymap_changed {
            let target = self
                .recording_shortcut
                .as_ref()
                .map(|rec| rec.target_id.as_str())
                .or_else(|| {
                    self.shortcut_conflict
                        .as_ref()
                        .map(ShortcutConflict::target_id)
                });
            if target.is_none_or(target_exists) {
                return false;
            }
        } else if self
            .pending_confirm
            .as_ref()
            .is_some_and(|(key, _)| key == RESET_ALL_SHORTCUTS)
        {
            self.clear_pending_confirm();
        }
        self.shortcut_conflict = None;
        self.recording_shortcut.take().is_some()
    }

    pub(super) fn is_recording(&self, focused: bool) -> bool {
        self.settings_open && self.recording_shortcut.is_some() && focused
    }

    pub(in crate::ui) fn close_app_menu(&mut self) -> bool {
        self.app_menu.take().is_some()
    }

    #[cfg(test)]
    pub(in crate::ui) fn open_app_menu(&mut self) {
        self.close_blocking_overlays();
        self.reset_menu_scroll();
        self.app_menu = Some(AppMenuState::default());
    }

    pub(in crate::ui) fn open_app_menu_with_inputs(&mut self, buffers: &mut TextInputBuffers) {
        self.close_blocking_overlays_with_inputs(buffers);
        self.reset_menu_scroll();
        self.app_menu = Some(AppMenuState::default());
    }

    fn close_dialog_state(&mut self) {
        self.dialog = None;
        self.dialog_in_settings = false;
        self.dialog_error = None;
    }

    pub(super) fn clear_pending_confirm(&mut self) {
        self.pending_confirm = None;
        self.pending_confirm_task = None;
    }

    fn close_palette_state(&mut self) {
        self.palette_open = false;
        self.palette_selection.take();
        self.palette_media.take();
        if self.palette_scroll.item_count() != 0 {
            self.palette_scroll.reset(0);
        }
    }

    pub(in crate::ui) fn close_palette_with_inputs(&mut self, buffers: &mut TextInputBuffers) {
        self.close_palette_state();
        buffers.palette_input.clear();
    }

    /// Clears transient Settings / Palette / closed-dialog input state whenever those
    /// overlay surfaces are no longer open (keeping buffer-free callers symmetric).
    pub(in crate::ui) fn sync_closed_overlay_inputs(&mut self, buffers: &mut TextInputBuffers) {
        if !self.settings_open {
            let has_transient = settings_keys::TRANSIENT
                .iter()
                .any(|key| buffers.form_fields.contains_key(*key))
                || buffers
                    .active_form_key()
                    .is_some_and(|key| matches!(classify_form_key(key), FormKeyScope::Settings(_)));
            if has_transient {
                settings_keys::clear_transient(buffers);
            }
        }
        if !self.palette_open {
            self.close_palette_state();
            if !buffers.palette_input.is_empty() {
                buffers.palette_input.clear();
            }
        }
        if self.dialog.is_none()
            && buffers
                .active_form_key()
                .is_some_and(|key| matches!(classify_form_key(key), FormKeyScope::BuiltinDialog(_)))
        {
            buffers.clear_active_form();
        }
    }

    fn close_blocking_overlays(&mut self) {
        self.close_menus();
        self.close_palette_state();
        if !self.dialog_in_settings {
            self.close_dialog_state();
        }
    }

    fn close_blocking_overlays_with_inputs(&mut self, buffers: &mut TextInputBuffers) {
        self.close_blocking_overlays();
        self.sync_closed_overlay_inputs(buffers);
    }

    pub(super) fn close_menus(&mut self) {
        self.close_popover();
        self.context_menu = None;
        self.context_menu_selection = None;
        self.context_submenu_parent = None;
        self.app_menu = None;
    }

    pub(super) fn leave_context_submenu(&mut self) -> bool {
        let Some(parent) = self.context_submenu_parent.take() else {
            return false;
        };
        self.context_menu_selection = Some(parent);
        self.reset_menu_scroll();
        true
    }

    pub(super) fn close_variants_popover(&mut self) {
        if self.popover == Some(PopoverKind::Variants) {
            self.close_popover();
        }
    }

    pub(super) fn close_popover(&mut self) {
        self.popover = None;
        self.popover_selection = None;
        self.popover_view = Default::default();
    }

    /// Swaps the panel in place: into one of "More"'s own panels, or back to "More".
    pub(super) fn open_popover_from_more(&mut self, kind: PopoverKind) {
        self.close_popover();
        self.popover = Some(kind);
        self.popover_view.from_more = kind != PopoverKind::More;
        self.reset_menu_scroll();
    }

    pub(super) fn is_confirming(&self, key: &str, now: Instant) -> bool {
        self.pending_confirm
            .as_ref()
            .is_some_and(|(k, until)| k == key && now < *until)
    }

    pub(super) fn is_confirming_parts(&self, parts: &[&str], now: Instant) -> bool {
        self.pending_confirm.as_ref().is_some_and(|(k, until)| {
            if now >= *until {
                return false;
            }
            let mut rest = k.as_str();
            for &part in parts {
                let Some(tail) = rest.strip_prefix(part) else {
                    return false;
                };
                rest = tail;
            }
            rest.is_empty()
        })
    }

    pub(super) fn confirm_or_arm(
        &mut self,
        key: impl Into<String>,
        now: Instant,
        ttl: std::time::Duration,
    ) -> bool {
        let key = key.into();
        if self.is_confirming(&key, now) {
            self.clear_pending_confirm();
            true
        } else {
            self.pending_confirm_task = None;
            self.pending_confirm = Some((key, now + ttl));
            false
        }
    }

    pub(super) fn reset_settings_scroll(&mut self) {
        self.settings_search_index = None;
        // A handle may have a deferred scroll_to_item for the previous result set.
        self.settings_scroll = ScrollHandle::new();
    }

    pub(in crate::ui) fn is_settings_form_key_visible(
        &self,
        key: &str,
        global_search_active: bool,
    ) -> bool {
        if key == settings_keys::GLOBAL_SEARCH {
            return true;
        }
        if global_search_active {
            return false;
        }
        match key {
            settings_keys::UI_FONT | settings_keys::MONO_FONT => {
                self.settings_tab == SettingsTab::Appearance
                    && self.appearance_view == AppearanceView::ThemeFonts
            }
            settings_keys::SUB_FONT => {
                self.settings_tab == SettingsTab::Tracks
                    && self.tracks_view == TracksView::Subtitles
            }
            settings_keys::SHORTCUT_FILTER => self.settings_tab == SettingsTab::Shortcuts,
            settings_keys::PLUGIN_DIR_SEARCH => {
                self.settings_tab == SettingsTab::Plugins
                    && self.plugins_view == PluginsView::Discover
            }
            _ => false,
        }
    }

    pub(super) fn close_settings(&mut self) {
        self.settings_open = false;
        self.settings_focus = OverlayFocus::default();
        self.settings_tab_kb_focused = false;
        self.plugin_detail = None;
        self.recording_shortcut = None;
        self.shortcut_conflict = None;
        self.shortcut_filter = ShortcutFilter::All;
        self.file_association_status = None;
        self.portable_import_probe = None;
        self.clear_pending_confirm();
        self.reset_settings_scroll();
    }

    /// Closes menus, command palette, built-in dialogs, and pending
    /// confirmations while preserving an open floating directory popup (e.g., for
    /// inline sidebar plugin forms).
    pub(in crate::ui) fn close_overlays_keep_dir_popup(&mut self) {
        self.close_blocking_overlays();
        self.clear_pending_confirm();
    }

    pub(super) fn close_all(&mut self) -> bool {
        let was_dir_open = self.dir_popup.is_open();
        self.dir_popup = DirectoryPopup::Hidden;
        self.close_overlays_keep_dir_popup();
        was_dir_open
    }

    pub(super) fn close_all_with_inputs(&mut self, buffers: &mut TextInputBuffers) -> bool {
        let was_dir_open = self.close_all();
        self.sync_closed_overlay_inputs(buffers);
        was_dir_open
    }

    #[cfg(test)]
    pub(super) fn open_settings(&mut self, tab: Option<SettingsTab>) {
        self.close_all();
        if let Some(t) = tab {
            self.settings_tab = t;
        }
        self.file_association_status = Some(crate::platform::file_association_status());
        self.settings_open = true;
    }

    pub(super) fn open_settings_with_inputs(
        &mut self,
        tab: Option<SettingsTab>,
        buffers: &mut TextInputBuffers,
    ) {
        self.close_all_with_inputs(buffers);
        if let Some(t) = tab {
            self.settings_tab = t;
        }
        self.file_association_status = Some(crate::platform::file_association_status());
        self.settings_open = true;
    }

    pub(super) fn reset_menu_scroll(&self) {
        self.popover_rows.reset(0);
        self.menu_scroll
            .set_offset(gpui::point(gpui::px(0.), gpui::px(0.)));
    }

    #[cfg(test)]
    pub(super) fn toggle_palette(&mut self) -> bool {
        if self.palette_open {
            self.close_palette_state();
        } else {
            self.close_all();
            self.palette_open = true;
        }
        self.palette_open
    }

    pub(super) fn toggle_palette_with_inputs(&mut self, buffers: &mut TextInputBuffers) -> bool {
        if self.palette_open {
            self.close_palette_with_inputs(buffers);
        } else {
            self.close_all_with_inputs(buffers);
            self.palette_open = true;
        }
        self.palette_open
    }

    pub(super) fn toggle_popover(&mut self, kind: PopoverKind) {
        let closing = self.popover == Some(kind);
        self.close_menus();
        self.close_palette_state();
        if !self.dialog_in_settings {
            self.close_dialog_state();
        }
        if !closing {
            self.popover = Some(kind);
            self.reset_menu_scroll();
        }
    }

    #[cfg(test)]
    pub(super) fn open_context_menu(&mut self, menu: ContextMenu) {
        self.close_blocking_overlays();
        self.reset_menu_scroll();
        self.context_menu = Some(menu);
    }

    pub(super) fn open_context_menu_with_inputs(
        &mut self,
        menu: ContextMenu,
        buffers: &mut TextInputBuffers,
    ) {
        self.close_blocking_overlays_with_inputs(buffers);
        self.reset_menu_scroll();
        self.context_menu = Some(menu);
    }

    #[cfg(test)]
    pub(super) fn open_dialog(&mut self, dialog: BuiltinDialog) {
        self.close_all();
        self.dialog = Some(dialog);
    }

    pub(super) fn open_dialog_with_inputs(
        &mut self,
        dialog: BuiltinDialog,
        buffers: &mut TextInputBuffers,
    ) {
        self.close_all_with_inputs(buffers);
        self.dialog = Some(dialog);
    }

    pub(super) fn open_dialog_over_settings(&mut self, dialog: BuiltinDialog) {
        self.close_menus();
        self.close_palette_state();
        self.recording_shortcut = None;
        self.shortcut_conflict = None;
        self.close_dialog_state();
        self.dialog_in_settings = true;
        self.dialog = Some(dialog);
    }

    pub(super) fn open_dialog_over_settings_with_inputs(
        &mut self,
        dialog: BuiltinDialog,
        buffers: &mut TextInputBuffers,
    ) {
        self.open_dialog_over_settings(dialog);
        if !buffers.palette_input.is_empty() {
            buffers.palette_input.clear();
        }
    }

    pub(super) fn close_dialog(&mut self, buffers: &mut TextInputBuffers) -> bool {
        let Some(dialog) = self.dialog.take() else {
            return false;
        };
        self.dialog_error = None;
        self.dialog_in_settings = false;
        if buffers
            .active_form_key()
            .is_some_and(|key| dialog.has_input(key))
        {
            buffers.clear_active_form();
        }
        true
    }

    pub(super) fn dismiss_settings_escape(&mut self, buffers: &mut TextInputBuffers) -> EscapeStep {
        if self.recording_shortcut.take().is_some() {
            self.shortcut_conflict = None;
            return EscapeStep::CancelRecording;
        }
        if self.dialog_in_settings && self.close_dialog(buffers) {
            return EscapeStep::CloseBuiltinDialog;
        }

        if let Some(key) = buffers
            .active_form_key()
            .map(str::to_owned)
            .filter(|k| matches!(classify_form_key(k), FormKeyScope::Settings(_)))
        {
            if settings_keys::is_transient(&key)
                && let Some(st) = buffers.form_fields.get_mut(&key)
                && !st.is_empty()
            {
                st.clear();
                if key == settings_keys::GLOBAL_SEARCH {
                    self.reset_settings_scroll();
                }
            }
            buffers.clear_active_form();
            EscapeStep::BlurSidebarForm
        } else if buffers
            .form_fields
            .get(settings_keys::GLOBAL_SEARCH)
            .is_some_and(|st| !st.text().trim().is_empty())
        {
            buffers.form_fields.remove(settings_keys::GLOBAL_SEARCH);
            self.reset_settings_scroll();
            EscapeStep::BlurSidebarForm
        } else if self.settings_tab == SettingsTab::Plugins
            && self.plugins_view == PluginsView::Installed
            && self.plugin_detail.take().is_some()
        {
            self.reset_settings_scroll();
            EscapeStep::LeavePluginDetail
        } else {
            self.close_settings();
            settings_keys::clear_transient(buffers);
            EscapeStep::CloseSettings
        }
    }

    /// Peels exactly one top-most non-trusted UI layer on `Esc` without skipping levels,
    /// deriving modal/menu priority from [`OverlayStackSnapshot::top_layer`].
    pub(super) fn dismiss_next_escape(
        &mut self,
        buffers: &mut TextInputBuffers,
        plugin_form: PluginFormLayer,
        source_tab_dropdown_open: bool,
        is_fullscreen: bool,
    ) -> EscapeStep {
        let snapshot = OverlayStackSnapshot {
            has_floating_plugin_modal: plugin_form == PluginFormLayer::Floating,
            has_builtin_dialog: self.dialog.is_some() && !self.dialog_in_settings,
            palette_open: self.palette_open,
            settings_open: false,
            has_context_menu: self.context_menu.is_some(),
            has_app_menu: self.app_menu.is_some(),
            has_popover: self.popover.is_some(),
            ..Default::default()
        };
        match snapshot.top_layer() {
            Some(ActiveOverlayLayer::FloatingPluginModal) => {
                buffers.clear_modal_fields();
                EscapeStep::CancelPluginModal
            }
            Some(ActiveOverlayLayer::BuiltinDialog) => {
                self.close_dialog(buffers);
                EscapeStep::CloseBuiltinDialog
            }
            Some(ActiveOverlayLayer::Palette) => {
                self.close_palette_with_inputs(buffers);
                EscapeStep::ClosePalette
            }
            Some(ActiveOverlayLayer::Settings) => unreachable!("settings owns its Escape path"),
            Some(ActiveOverlayLayer::DocumentConfirmation) => {
                unreachable!("the draft has its own Escape path")
            }
            Some(ActiveOverlayLayer::ContextMenu) => {
                if !self.leave_context_submenu() {
                    self.context_menu = None;
                    self.context_menu_selection = None;
                }
                EscapeStep::CloseContextMenu
            }
            Some(ActiveOverlayLayer::AppMenu) => {
                self.app_menu = None;
                EscapeStep::CloseAppMenu
            }
            Some(ActiveOverlayLayer::Popover) => {
                self.close_popover();
                EscapeStep::ClosePopover
            }
            Some(
                ActiveOverlayLayer::HostConsent
                | ActiveOverlayLayer::TrustedWorkbenchModal
                | ActiveOverlayLayer::WorkbenchEntryMenu,
            ) => unreachable!("trusted security layers are dispatched before dismiss_next_escape"),
            None => {
                if plugin_form == PluginFormLayer::Inline {
                    buffers.clear_modal_fields();
                    EscapeStep::CancelPluginModal
                } else if plugin_form == PluginFormLayer::Sidebar {
                    buffers.clear_active_form();
                    EscapeStep::BlurSidebarForm
                } else if buffers.search_open && !buffers.search_input.is_empty() {
                    buffers.search_input.clear();
                    EscapeStep::ClearSearchText
                } else if buffers.search_open {
                    buffers.search_open = false;
                    EscapeStep::CloseSearch
                } else if source_tab_dropdown_open {
                    EscapeStep::CloseSourceTabDropdown
                } else if self.dir_popup.is_open() {
                    self.dir_popup = DirectoryPopup::Hidden;
                    EscapeStep::CloseDirPopup
                } else if is_fullscreen {
                    // Fullscreen `Esc` exits fullscreen directly and keeps Media Info /
                    // Stats HUD open across the transition (#319).
                    EscapeStep::ExitFullscreen
                } else if (self.info_open && !self.info_pinned) || self.stats_hud_open {
                    if !self.info_pinned {
                        self.info_open = false;
                        self.info_drag = None;
                    }
                    self.stats_hud_open = false;
                    EscapeStep::CloseInfo
                } else {
                    EscapeStep::Noop
                }
            }
        }
    }
}

#[cfg(test)]
mod context_tests {
    use super::*;
    use crate::ui::state::ContextTarget;

    #[test]
    fn escape_restores_parent_selection_before_closing_the_context_menu() {
        let mut overlays = OverlayState::default();
        let mut inputs = TextInputBuffers::default();
        overlays.open_context_menu(ContextMenu {
            child: None,
            pos: gpui::point(gpui::px(10.), gpui::px(20.)),
            target: ContextTarget::Viewport,
        });
        overlays.context_submenu_parent = Some("aspect".into());
        overlays.context_menu_selection = Some("16-9".into());
        overlays.dismiss_next_escape(&mut inputs, PluginFormLayer::None, false, false);
        assert!(overlays.context_menu.is_some());
        assert!(overlays.context_submenu_parent.is_none());
        assert_eq!(overlays.context_menu_selection, Some("aspect".into()));
        overlays.dismiss_next_escape(&mut inputs, PluginFormLayer::None, false, false);
        assert!(overlays.context_menu.is_none());
        assert!(overlays.context_menu_selection.is_none());
    }
}
