//! Cohesive UI domain state structs: overlays, dialogs, window-local catalog GPUI
//! handles, scrub/pointer tracking, escape-dismissal priority, and bounded LRU thumbnail cache.

use std::cell::Cell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use gpui::{RenderImage, ScrollHandle, SharedString, Task, UniformListScrollHandle};
use iris_core::keymap::{ActionCategory, ConflictTarget};
use iris_core::player::{
    MAX_HOVER_CACHE, MAX_THUMB_CACHE as MAX_VIDEO_THUMB_CACHE, PreviewEvent, VideoPreviewService,
};
use iris_core::preset::PresetCaptureScope;
use iris_core::store::ColorLabel;

use super::chrome::DirectoryPopup;
use super::context_menu::ContextMenu;
use super::kit::text_buffer::TextInputBuffers;
use super::sidebar::PlaylistFocusTarget;
use crate::platform::FileAssociationStatus;

/// Centralized form-field keys for Settings text inputs (`TextInputBuffers::form_fields`).
pub(in crate::ui) mod settings_keys {
    use super::TextInputBuffers;

    pub(in crate::ui) const PREFIX: &str = "settings:";
    pub(in crate::ui) const GLOBAL_SEARCH: &str = "settings:global-search";
    pub(in crate::ui) const UI_FONT: &str = "settings:ui-font";
    pub(in crate::ui) const MONO_FONT: &str = "settings:mono-font";
    pub(in crate::ui) const SUB_FONT: &str = "settings:sub-font";
    pub(in crate::ui) const SHORTCUT_FILTER: &str = "settings:shortcut-filter";
    pub(in crate::ui) const PLUGIN_DIR_SEARCH: &str = "settings:plugin-dir-search";

    /// Transient search/filter inputs cleared whenever Settings opens or closes.
    pub(in crate::ui) const TRANSIENT: &[&str] =
        &[GLOBAL_SEARCH, SHORTCUT_FILTER, PLUGIN_DIR_SEARCH];

    /// Font draft inputs cleared on backup restore or `ResetAppearance`.
    pub(in crate::ui) const FONT_DRAFTS: &[&str] = &[UI_FONT, MONO_FONT, SUB_FONT];

    pub(in crate::ui) fn is_transient(key: &str) -> bool {
        TRANSIENT.contains(&key)
    }

    pub(in crate::ui) fn is_font_draft(key: &str) -> bool {
        FONT_DRAFTS.contains(&key)
    }

    pub(in crate::ui) fn clear_transient(buffers: &mut TextInputBuffers) {
        for key in TRANSIENT {
            buffers.form_fields.remove(*key);
        }
        if buffers
            .active_form_key
            .as_deref()
            .is_some_and(|k| k.starts_with(PREFIX))
        {
            buffers.active_form_key = None;
        }
    }

    pub(in crate::ui) fn clear_font_drafts(buffers: &mut TextInputBuffers) -> bool {
        for key in FONT_DRAFTS {
            buffers.form_fields.remove(*key);
        }
        if buffers
            .active_form_key
            .as_deref()
            .is_some_and(is_font_draft)
        {
            buffers.active_form_key = None;
            true
        } else {
            false
        }
    }

    pub(in crate::ui) fn clear_all(buffers: &mut TextInputBuffers) {
        clear_transient(buffers);
        let _ = clear_font_drafts(buffers);
    }
}

/// State of the anchored Windows in-window App Menu popup.
///
/// `index` is only a render/navigation cache. `action_id` is the source of
/// truth for a selected row because the menu can be rebuilt while it is open
/// when plugins or workbenches are added or removed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(in crate::ui) struct AppMenuState {
    pub(in crate::ui) index: Option<usize>,
    pub(in crate::ui) action_id: Option<String>,
}

/// Cap in-memory decoded thumbnails to keep RAM usage tiny.
pub(super) const MAX_THUMB_CACHE: usize = 80;
/// Maximum simultaneous background thumbnail decode tasks.
pub(super) const MAX_THUMB_CONCURRENT: usize = 3;
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum PopoverKind {
    Subtitles,
    Audio,
    Speed,
    PhotoZoom,
    PlaybackMode,
    More,
    PluginOverflow,
    Variants,
    Presets,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum SettingsTab {
    General,
    Appearance,
    Playback,
    Tracks,
    Shortcuts,
    Plugins,
    About,
}

/// Sub-page of Settings -> General.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum GeneralView {
    Basic,
    DataBackup,
}

/// Sub-page of Settings -> Appearance.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum AppearanceView {
    ThemeFonts,
    LayoutOverlays,
    Presets,
}

/// Sub-page of Settings -> Playback.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum PlaybackView {
    Video,
    Gestures,
    Photo,
}

/// Sub-page of Settings -> Subtitles & Audio.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum TracksView {
    Subtitles,
    Audio,
}

/// Sub-page of Settings -> Plugins; `OverlayState::plugin_detail` drills into one
/// installed plugin from `Installed`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum PluginsView {
    Installed,
    Discover,
    Permissions,
}

/// Category / override filter chip active on Settings -> Shortcuts.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(crate) enum ShortcutFilter {
    #[default]
    All,
    Modified,
    Category(ActionCategory),
    Presets,
    Plugins,
}

/// Optional sub-view target paired with a [`SettingsTab`] for direct settings-search navigation.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum SettingsSubView {
    General(GeneralView),
    Appearance(AppearanceView),
    Playback(PlaybackView),
    Tracks(TracksView),
    Plugins(PluginsView),
}

/// Host built-in lightweight modals (`OpenUrl`, `JumpToTime`, `EditTimeMarker`, `InstallGithubPlugin`, `ConfirmUninstallPlugin`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum BuiltinDialog {
    OpenUrl,
    JumpToTime,
    EditTimeMarker {
        id: String,
        position_ms: u64,
        label: String,
        color: Option<ColorLabel>,
    },
    InstallGithubPlugin,
    ConfirmUninstallPlugin {
        plugin_id: String,
        plugin_name: String,
        keep_data: bool,
    },
    SavePreset {
        scope: PresetCaptureScope,
    },
    EditPreset {
        id: String,
    },
}

impl BuiltinDialog {
    pub(super) fn has_input(&self, key: &str) -> bool {
        match self {
            Self::OpenUrl => key == "url",
            Self::JumpToTime => key == "jump_time",
            Self::EditTimeMarker { .. } => key == "marker_label",
            Self::InstallGithubPlugin => key == "github_plugin_spec",
            Self::SavePreset { .. } | Self::EditPreset { .. } => {
                matches!(key, "preset_name" | "preset_desc")
            }
            Self::ConfirmUninstallPlugin { .. } => false,
        }
    }
}

/// Deterministic single-step outcome of pressing `Esc` across the entire window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum EscapeStep {
    CancelRecording,
    CancelPluginModal,
    CloseBuiltinDialog,
    CloseContextMenu,
    CloseAppMenu,
    ClosePalette,
    LeavePluginDetail,
    CloseSettings,
    ClosePopover,
    CloseInfo,
    CloseDirPopup,
    BlurSidebarForm,
    ClearSearchText,
    CloseSearch,
    ExitFullscreen,
    Noop,
}

/// Identifies a remote-source pagination request already auto-triggered for a
/// specific catalog view generation, preventing duplicate per-frame requests
/// and infinite retry loops while resetting automatically on new views/filters.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::ui) struct AutoLoadMoreKey {
    pub(in crate::ui) dir_generation: u64,
    pub(in crate::ui) plugin_id: String,
    pub(in crate::ui) source_id: String,
    pub(in crate::ui) folder_id: Option<String>,
    pub(in crate::ui) next_page: String,
}

/// Context for a plugin form modal rendered inline inside the 浏览 sidebar
/// (e.g. `首页 / 添加位置 / WebDAV` or editing a configured WebDAV server).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::ui) struct InlinePluginForm {
    pub(in crate::ui) plugin_id: String,
    /// Existing location `(source_id, display_name)` when editing, or `None` when adding.
    pub(in crate::ui) editing_source: Option<(String, String)>,
    /// Short breadcrumb leaf label when adding a location (e.g. `"WebDAV"`).
    pub(in crate::ui) add_label: String,
    /// Optional input field id to focus as soon as the plugin modal arrives (e.g. `"secret"`).
    pub(in crate::ui) focus_field: Option<String>,
}

/// Which view the 浏览 (browse) sidebar page shows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(in crate::ui) enum BrowsePage {
    /// 首页: 继续观看, 位置, 插件面板.
    #[default]
    Home,
    /// The active source (local folder or a plugin's sources).
    Location,
    /// A plugin's sidebar panel (its 设置 page when it also has sources).
    PluginPanel(String),
    /// An inline add/edit location form backed by a plugin's declarative modal.
    InlineForm,
}

/// Window-local GPUI handles (`ThumbCache`, virtual-list scroll handle, and background
/// `gpui::Task`s) paired with [`iris_app::CatalogController`].
#[derive(Default)]
pub(in crate::ui) struct CatalogUiState {
    pub(in crate::ui) thumbs: ThumbCache,
    pub(in crate::ui) gallery: super::photo_gallery::Gallery,
    pub(in crate::ui) dir_scroll: UniformListScrollHandle,
    pub(in crate::ui) dir_focus_index: Option<usize>,
    pub(in crate::ui) playlist_focus: Option<PlaylistFocusTarget>,
    pub(in crate::ui) sidebar_kb_active: bool,
    pub(in crate::ui) source_tab_dropdown_open: bool,
    pub(in crate::ui) auto_load_more_key: Option<AutoLoadMoreKey>,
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
    pub(in crate::ui) pending_remote_search_clear_gen: Cell<Option<u64>>,
}

impl CatalogUiState {
    pub(in crate::ui) fn mark_pending_remote_search_clear(&self, dir_gen: u64) {
        self.pending_remote_search_clear_gen.set(Some(dir_gen));
    }

    pub(in crate::ui) fn clear_pending_remote_search_clear(&self) {
        self.pending_remote_search_clear_gen.set(None);
    }

    pub(in crate::ui) fn take_pending_remote_search_clear(&self, current_gen: u64) -> bool {
        self.pending_remote_search_clear_gen.take() == Some(current_gen)
    }
}

/// Structured shortcut recording conflict kept alive until dismissed or resolved.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ShortcutConflictInfo {
    pub(super) message: String,
    pub(super) target_id: String,
    pub(super) context_pred: String,
    pub(super) canonical: String,
    pub(super) display: String,
    pub(super) conflict_target: ConflictTarget,
}

/// Manages mutually exclusive modals, popovers, command palette, and shortcut recorder.
pub(super) struct OverlayState {
    pub(super) focus: super::focus::OverlayFocus,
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
    pub(super) info_scroll: ScrollHandle,
    pub(super) popover: Option<PopoverKind>,
    pub(super) popover_index: Option<usize>,
    pub(super) context_menu: Option<ContextMenu>,
    pub(super) context_menu_index: Option<usize>,
    pub(in crate::ui) app_menu: Option<AppMenuState>,
    pub(super) palette_open: bool,
    pub(super) palette_index: usize,
    pub(super) palette_scroll: ScrollHandle,
    pub(super) menu_scroll: ScrollHandle,
    pub(super) dialog: Option<BuiltinDialog>,
    pub(super) dialog_error: Option<SharedString>,
    pub(super) recording_shortcut: Option<(String, String)>,
    pub(super) shortcut_conflict: Option<ShortcutConflictInfo>,
    pub(super) pending_confirm: Option<(String, Instant)>,
    pub(super) file_association_status: Option<FileAssociationStatus>,
    pub(super) backup_selection: iris_core::backup::BackupSelection,
}

impl Default for OverlayState {
    fn default() -> Self {
        Self {
            focus: Default::default(),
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
            info_scroll: ScrollHandle::new(),
            popover: None,
            popover_index: None,
            context_menu: None,
            context_menu_index: None,
            app_menu: None,
            palette_open: false,
            palette_index: 0,
            palette_scroll: ScrollHandle::new(),
            menu_scroll: ScrollHandle::new(),
            dialog: None,
            dialog_error: None,
            recording_shortcut: None,
            shortcut_conflict: None,
            pending_confirm: None,
            file_association_status: None,
            backup_selection: Default::default(),
        }
    }
}

/// Placement of the active plugin modal for Escape-layer priority.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PluginModalLayer {
    None,
    /// Center-screen floating plugin modal (outranks dialogs, Settings, menus, and popovers).
    Floating,
    /// Inline sidebar plugin form (demoted below Settings, dialogs, menus, popovers, and info).
    Inline,
}

impl OverlayState {
    pub(super) fn has_menu_or_modal(&self) -> bool {
        self.popover.is_some()
            || self.settings_open
            || self.palette_open
            || self.context_menu.is_some()
            || self.app_menu.is_some()
            || self.dialog.is_some()
    }

    pub(super) fn is_recording(&self, focused: bool) -> bool {
        self.settings_open && self.recording_shortcut.is_some() && focused
    }

    pub(in crate::ui) fn close_app_menu(&mut self) -> bool {
        self.app_menu.take().is_some()
    }

    pub(in crate::ui) fn open_app_menu(&mut self) {
        self.close_menus();
        self.palette_open = false;
        self.close_settings();
        self.dialog = None;
        self.dialog_error = None;
        self.reset_menu_scroll();
        self.app_menu = Some(AppMenuState::default());
    }

    pub(super) fn close_menus(&mut self) {
        self.popover = None;
        self.popover_index = None;
        self.context_menu = None;
        self.context_menu_index = None;
        self.app_menu = None;
    }

    pub(super) fn close_variants_popover(&mut self) {
        if self.popover == Some(PopoverKind::Variants) {
            self.popover = None;
            self.popover_index = None;
        }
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
            self.pending_confirm = None;
            true
        } else {
            self.pending_confirm = Some((key, now + ttl));
            false
        }
    }

    pub(super) fn reset_settings_scroll(&self) {
        self.settings_scroll
            .set_offset(gpui::point(gpui::px(0.), gpui::px(0.)));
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
        self.settings_search_index = None;
        self.settings_tab_kb_focused = false;
        self.plugin_detail = None;
        self.recording_shortcut = None;
        self.shortcut_conflict = None;
        self.shortcut_filter = ShortcutFilter::All;
        self.reset_settings_scroll();
    }

    pub(super) fn close_all(&mut self) {
        self.dir_popup = DirectoryPopup::Hidden;
        self.close_menus();
        self.close_settings();
        self.palette_open = false;
        self.dialog = None;
        self.dialog_error = None;
        self.pending_confirm = None;
        self.file_association_status = None;
    }

    pub(super) fn open_settings(&mut self, tab: Option<SettingsTab>) {
        self.close_all();
        if let Some(t) = tab {
            self.settings_tab = t;
        }
        self.file_association_status = Some(crate::platform::file_association_status());
        self.settings_open = true;
    }

    pub(super) fn toggle_settings(&mut self) -> bool {
        if self.settings_open {
            self.close_settings();
        } else {
            self.open_settings(None);
        }
        self.settings_open
    }

    pub(super) fn reset_menu_scroll(&self) {
        self.menu_scroll
            .set_offset(gpui::point(gpui::px(0.), gpui::px(0.)));
    }

    pub(super) fn toggle_palette(&mut self) -> bool {
        if self.palette_open {
            self.palette_open = false;
        } else {
            self.close_all();
            self.palette_scroll
                .set_offset(gpui::point(gpui::px(0.), gpui::px(0.)));
            self.palette_open = true;
        }
        self.palette_open
    }

    pub(super) fn toggle_popover(&mut self, kind: PopoverKind) {
        let closing = self.popover == Some(kind);
        self.close_menus();
        self.palette_open = false;
        self.dialog = None;
        self.dialog_error = None;
        if !closing {
            self.popover = Some(kind);
            self.reset_menu_scroll();
            self.close_settings();
        }
    }

    pub(super) fn open_context_menu(&mut self, menu: ContextMenu) {
        self.close_menus();
        self.palette_open = false;
        self.close_settings();
        self.dialog = None;
        self.dialog_error = None;
        self.reset_menu_scroll();
        self.context_menu = Some(menu);
    }

    pub(super) fn open_dialog(&mut self, dialog: BuiltinDialog) {
        self.close_all();
        self.dialog_error = None;
        self.dialog = Some(dialog);
    }

    pub(super) fn open_dialog_over_settings(&mut self, dialog: BuiltinDialog) {
        self.close_menus();
        self.palette_open = false;
        self.recording_shortcut = None;
        self.dialog_error = None;
        self.dialog = Some(dialog);
    }

    pub(super) fn close_dialog(&mut self, buffers: &mut TextInputBuffers) -> bool {
        let Some(dialog) = self.dialog.take() else {
            return false;
        };
        self.dialog_error = None;
        if buffers
            .active_form_key
            .as_deref()
            .is_some_and(|key| dialog.has_input(key))
        {
            buffers.active_form_key = None;
        }
        true
    }

    /// Peels exactly one top-most UI layer on `Esc` without skipping levels.
    pub(super) fn dismiss_next_escape(
        &mut self,
        buffers: &mut TextInputBuffers,
        plugin_modal: PluginModalLayer,
        is_fullscreen: bool,
    ) -> EscapeStep {
        if self.recording_shortcut.take().is_some() {
            self.shortcut_conflict = None;
            EscapeStep::CancelRecording
        } else if plugin_modal == PluginModalLayer::Floating {
            buffers.clear_modal_fields();
            EscapeStep::CancelPluginModal
        } else if self.close_dialog(buffers) {
            EscapeStep::CloseBuiltinDialog
        } else if self.palette_open {
            self.palette_open = false;
            buffers.palette_input.clear();
            EscapeStep::ClosePalette
        } else if self.settings_open {
            if let Some(key) = buffers
                .active_form_key
                .clone()
                .filter(|k| k.starts_with(settings_keys::PREFIX))
            {
                if settings_keys::is_transient(&key)
                    && let Some(st) = buffers.form_fields.get_mut(&key)
                    && !st.is_empty()
                {
                    st.clear();
                    if key == settings_keys::GLOBAL_SEARCH {
                        self.settings_search_index = None;
                        self.reset_settings_scroll();
                    }
                }
                buffers.active_form_key = None;
                EscapeStep::BlurSidebarForm
            } else if buffers
                .form_fields
                .get(settings_keys::GLOBAL_SEARCH)
                .is_some_and(|st| !st.text().trim().is_empty())
            {
                buffers.form_fields.remove(settings_keys::GLOBAL_SEARCH);
                self.settings_search_index = None;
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
        } else if self.context_menu.take().is_some() {
            self.context_menu_index = None;
            EscapeStep::CloseContextMenu
        } else if self.app_menu.take().is_some() {
            EscapeStep::CloseAppMenu
        } else if self.popover.take().is_some() {
            self.popover_index = None;
            EscapeStep::ClosePopover
        } else if self.info_open {
            self.info_open = false;
            EscapeStep::CloseInfo
        } else if plugin_modal == PluginModalLayer::Inline {
            buffers.clear_modal_fields();
            EscapeStep::CancelPluginModal
        } else if self.dir_popup.is_open() {
            self.dir_popup = DirectoryPopup::Hidden;
            EscapeStep::CloseDirPopup
        } else if buffers
            .active_form_key
            .as_deref()
            .is_some_and(|k| k.starts_with("sb:"))
        {
            buffers.active_form_key = None;
            EscapeStep::BlurSidebarForm
        } else if buffers.search_open && !buffers.search_input.is_empty() {
            buffers.search_input.clear();
            EscapeStep::ClearSearchText
        } else if buffers.search_open {
            buffers.search_open = false;
            EscapeStep::CloseSearch
        } else if is_fullscreen {
            EscapeStep::ExitFullscreen
        } else {
            EscapeStep::Noop
        }
    }
}

/// Which virtualized list owns an active pointer scrollbar drag.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::ui) enum ScrollbarTarget {
    Gallery,
    Files,
    Queue,
}

/// Active window-captured pointer drag state for a virtual list scrollbar thumb.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::ui) struct ScrollbarDrag {
    pub(in crate::ui) target: ScrollbarTarget,
    pub(in crate::ui) grab_offset: f32,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum WheelTarget {
    Seek,
    Speed,
    SpeedButton,
    Filmstrip,
    Volume,
}

/// Timeline scrubbing, volume/scrollbar dragging, wheel damping, and double-click debounce.
pub(super) struct ScrubState {
    pub(super) timeline_hover: bool,
    pub(super) seeking: bool,
    pub(super) seek_dragged: bool,
    pub(super) seek_preview_ratio: Option<f32>,
    pub(super) seek_preview_timeout: Option<gpui::Task<()>>,
    pub(super) last_seek_drag: Instant,
    pub(super) dragging_volume: bool,
    pub(in crate::ui) scrollbar_drag: Option<ScrollbarDrag>,
    wheel: Option<(WheelTarget, f64)>,
    pub(super) click_seq: u64,
}

impl Default for ScrubState {
    fn default() -> Self {
        Self {
            timeline_hover: false,
            seeking: false,
            seek_dragged: false,
            seek_preview_ratio: None,
            seek_preview_timeout: None,
            last_seek_drag: Instant::now(),
            dragging_volume: false,
            scrollbar_drag: None,
            wheel: None,
            click_seq: 0,
        }
    }
}

impl ScrubState {
    pub(super) fn clear_wheel(&mut self) {
        self.wheel = None;
    }

    /// Trackpad steps use pixel thresholds, while volume uses fractional
    /// percentage points. A new action must never inherit the previous units.
    pub(super) fn wheel_delta(&mut self, ev: &gpui::ScrollEvent, target: WheelTarget) -> f64 {
        use gpui::TouchPhase;
        let old = self.wheel.take();
        if ev.touch_phase == TouchPhase::Cancelled {
            return 0.;
        }
        let delta = ev.delta.pixel_delta(gpui::px(20.));
        let (x, y) = (f64::from(f32::from(delta.x)), f64::from(f32::from(delta.y)));
        let raw = if target == WheelTarget::Filmstrip && x.abs() > y.abs() {
            x
        } else {
            y
        };
        if !raw.is_finite() {
            return 0.;
        }
        if !ev.delta.precise() {
            return if target == WheelTarget::Volume {
                (raw / 10.).clamp(-10., 10.)
            } else if raw == 0. {
                0.
            } else {
                raw.signum()
            };
        }
        let remainder = old
            .filter(|(kind, _)| *kind == target && ev.touch_phase != TouchPhase::Started)
            .map_or(0., |(_, n)| n);
        let (result, rest) = if target == WheelTarget::Volume {
            let sum = remainder + raw * 0.14;
            (sum.trunc().clamp(-8., 8.), sum.fract())
        } else {
            let sum = remainder + raw;
            let threshold = if target == WheelTarget::Speed {
                48.
            } else {
                36.
            };
            if sum.abs() >= threshold {
                (sum.signum(), 0.)
            } else {
                (0., sum)
            }
        };
        if rest != 0. && ev.touch_phase != TouchPhase::Ended {
            self.wheel = Some((target, rest));
        }
        result
    }

    /// Media changes invalidate every pointer interaction tied to the previous source.  A
    /// keyboard or side-button navigation can happen without a matching mouse-up, so leave no
    /// drag capture, hover debounce, or wheel remainder attached to the next media item.
    pub(super) fn reset_for_media_change(&mut self) {
        self.timeline_hover = false;
        self.seeking = false;
        self.seek_dragged = false;
        self.seek_preview_ratio = None;
        self.seek_preview_timeout = None;
        self.dragging_volume = false;
        self.scrollbar_drag = None;
        self.wheel = None;
    }
}

/// Bounded LRU thumbnail cache with priority decode queue and concurrency cap.
#[derive(Default)]
pub(in crate::ui) struct ThumbCache {
    entries: HashMap<PathBuf, (u64, Arc<RenderImage>)>,
    /// Missing paths in the latest window, including those already decoding.
    needed: Vec<PathBuf>,
    inflight: HashMap<PathBuf, ThumbDecode>,
    // One screen at the current grid density, not the size of the catalog.
    visible_capacity: usize,
    next_job: u64,
    /// Monotonic LRU access counter (bumped on cache hits & inserts).
    tick: u64,
    /// Structural image-set revision (bumped ONLY on insert, replace, evict, or clear).
    images_rev: u64,
}

struct ThumbDecode {
    id: u64,
    invalidated: bool,
}

impl ThumbCache {
    #[cfg(any(debug_assertions, feature = "devtools"))]
    pub(super) fn len(&self) -> usize {
        self.entries.len()
    }

    #[cfg(any(debug_assertions, feature = "devtools"))]
    pub(super) fn workload(&self) -> (usize, usize, u64) {
        (self.inflight.len(), self.needed.len(), self.next_job)
    }

    pub(super) fn image_revision(&self) -> u64 {
        self.images_rev
    }

    pub(super) fn get(&self, path: &Path) -> Option<Arc<RenderImage>> {
        self.entries.get(path).map(|(_, img)| img.clone())
    }

    pub(super) fn enqueue_window(&mut self, prioritized: Vec<PathBuf>) {
        self.needed.clear();
        if prioritized.is_empty() {
            // Closing the strip or clearing history invalidates even a same-path reopen.
            // The workers still occupy their slots until their callbacks arrive.
            for job in self.inflight.values_mut() {
                job.invalidated = true;
            }
        }
        self.visible_capacity = MAX_THUMB_CACHE.max(prioritized.len());
        for path in prioritized {
            if let Some((stamp, _)) = self.entries.get_mut(&path) {
                self.tick += 1;
                *stamp = self.tick;
            } else if !self.needed.contains(&path) {
                self.needed.push(path);
            }
        }
        self.trim_to(self.visible_capacity);
    }

    pub(super) fn clear(&mut self) {
        self.tick = self.tick.wrapping_add(1);
        if !self.entries.is_empty() {
            self.entries.clear();
            self.images_rev = self.images_rev.wrapping_add(1);
        }
        self.enqueue_window(Vec::new());
    }

    pub(super) fn pop_next_batch(&mut self) -> Vec<(u64, PathBuf)> {
        let mut out = Vec::new();
        for path in &self.needed {
            if self.inflight.len() >= MAX_THUMB_CONCURRENT {
                break;
            }
            if self.inflight.contains_key(path) {
                continue;
            }
            self.next_job = self.next_job.wrapping_add(1);
            let id = self.next_job;
            self.inflight.insert(
                path.clone(),
                ThumbDecode {
                    id,
                    invalidated: false,
                },
            );
            out.push((id, path.clone()));
        }
        out
    }

    pub(super) fn finish(
        &mut self,
        job_id: u64,
        path: PathBuf,
        decoded: Option<Arc<RenderImage>>,
    ) -> bool {
        let Some(job) = self.inflight.get(&path).filter(|job| job.id == job_id) else {
            return false;
        };
        let invalidated = job.invalidated;
        self.inflight.remove(&path);
        if invalidated {
            return false;
        }
        let Some(index) = self.needed.iter().position(|p| p == &path) else {
            return false;
        };
        // Consume failures too. A future window request may retry this path.
        self.needed.remove(index);
        let Some(img) = decoded else {
            return false;
        };
        self.trim_to(self.visible_capacity.saturating_sub(1));
        self.tick = self.tick.wrapping_add(1);
        self.entries.insert(path, (self.tick, img));
        self.images_rev = self.images_rev.wrapping_add(1);
        true
    }

    fn trim_to(&mut self, limit: usize) {
        let mut evicted = false;
        while self.entries.len() > limit
            && let Some(oldest) = self
                .entries
                .iter()
                .min_by_key(|(_, (stamp, _))| *stamp)
                .map(|(path, _)| path.clone())
        {
            self.entries.remove(&oldest);
            evicted = true;
        }
        if evicted {
            self.images_rev = self.images_rev.wrapping_add(1);
        }
    }
}

/// Window-local GPUI `RenderImage` cache backed by [`VideoPreviewService`] for
/// seekbar hover previews (bounded LRU 64, evicted on video change) and local
/// video sidebar thumbnails (bounded LRU 96).
#[derive(Default)]
pub(in crate::ui) struct VideoPreviewUiState {
    service: Option<VideoPreviewService>,
    wake_task: Option<Task<()>>,
    clear_epoch: u64,
    hover_path: Option<PathBuf>,
    hover_images: HashMap<u32, (u64, Arc<RenderImage>)>,
    hover_latest: Option<Arc<RenderImage>>,
    thumb_images: HashMap<PathBuf, (u64, Arc<RenderImage>)>,
    /// Monotonic LRU access counter (bumped on cache hits & inserts).
    tick: u64,
    /// Structural image-set revision (bumped ONLY on insert, replace, evict, or clear).
    images_rev: u64,
}

/// Paths found while rendering can cross a history clear before the next frame,
/// even before the window has started its decoder.
pub(in crate::ui) struct PendingVideoThumbnails {
    paths: Vec<PathBuf>,
    epoch: u64,
}

impl PendingVideoThumbnails {
    pub(in crate::ui) fn into_current_paths(
        self,
        state: &VideoPreviewUiState,
    ) -> Option<Vec<PathBuf>> {
        (self.epoch == state.clear_epoch && !self.paths.is_empty()).then_some(self.paths)
    }
}

impl VideoPreviewUiState {
    /// Snapshot without touching recency or retaining decoded images.
    #[cfg(any(debug_assertions, feature = "devtools"))]
    pub(super) fn debug_cache_state(&self) -> (u64, Vec<u32>, usize) {
        let mut buckets: Vec<_> = self.hover_images.keys().copied().collect();
        buckets.sort_unstable();
        (self.clear_epoch, buckets, self.thumb_images.len())
    }

    #[cfg(any(debug_assertions, feature = "devtools"))]
    pub(super) fn debug_hover_bucket(&self, id: gpui::ImageId) -> Option<u32> {
        self.hover_images
            .iter()
            .find_map(|(bucket, (_, img))| (img.id == id).then_some(*bucket))
    }

    pub(super) fn image_revision(&self) -> u64 {
        self.images_rev
    }

    pub(in crate::ui) fn defer_thumbnails(&self, paths: Vec<PathBuf>) -> PendingVideoThumbnails {
        PendingVideoThumbnails {
            paths,
            epoch: self.clear_epoch,
        }
    }

    pub(in crate::ui) fn ensure_service(
        &mut self,
    ) -> Option<(
        &VideoPreviewService,
        Option<futures::channel::mpsc::Receiver<()>>,
    )> {
        if self.service.is_none() {
            match VideoPreviewService::new() {
                Ok((svc, wake_rx)) => {
                    self.service = Some(svc);
                    return self.service.as_ref().map(|s| (s, Some(wake_rx)));
                }
                Err(err) => {
                    log::warn!("failed to start video preview worker: {err:#}");
                    return None;
                }
            }
        }
        self.service.as_ref().map(|s| (s, None))
    }

    pub(in crate::ui) fn set_wake_task(&mut self, task: Task<()>) {
        self.wake_task = Some(task);
    }

    /// Side-effect-free lookup of a decoded seekbar hover frame for `(path, bucket_sec)`,
    /// falling back to the latest frame for the same video while scrubbing between buckets.
    pub(in crate::ui) fn cached_hover(
        &self,
        path: &Path,
        bucket_sec: u32,
    ) -> Option<Arc<RenderImage>> {
        if self.hover_path.as_deref() != Some(path) {
            return None;
        }
        self.hover_images
            .get(&bucket_sec)
            .map(|(_, img)| Arc::clone(img))
            .or_else(|| self.hover_latest.clone())
    }

    pub(in crate::ui) fn prepare_hover_request(
        &mut self,
        path: &Path,
        bucket_sec: u32,
    ) -> Option<Arc<RenderImage>> {
        if self.hover_path.as_deref() != Some(path) {
            self.tick = self.tick.wrapping_add(1);
            self.hover_path = Some(path.to_path_buf());
            if !self.hover_images.is_empty() || self.hover_latest.is_some() {
                self.hover_images.clear();
                self.hover_latest = None;
                self.images_rev = self.images_rev.wrapping_add(1);
            }
        }
        if let Some((stamp, img)) = self.hover_images.get_mut(&bucket_sec) {
            self.tick = self.tick.wrapping_add(1);
            *stamp = self.tick;
            let hit = Arc::clone(img);
            self.hover_latest = Some(Arc::clone(&hit));
            return Some(hit);
        }
        None
    }

    pub(in crate::ui) fn clear_hover(&mut self) {
        self.tick = self.tick.wrapping_add(1);
        self.hover_path = None;
        if !self.hover_images.is_empty() || self.hover_latest.is_some() {
            self.hover_images.clear();
            self.hover_latest = None;
            self.images_rev = self.images_rev.wrapping_add(1);
        }
        if let Some(svc) = &self.service {
            svc.clear_hover_cache();
        }
    }

    /// Evicts all UI-held hover preview and video thumbnail images (e.g. Privacy Mode or history clear).
    pub(in crate::ui) fn clear_caches(&mut self) {
        self.tick = self.tick.wrapping_add(1);
        self.clear_epoch = self.clear_epoch.wrapping_add(1);
        self.hover_path = None;
        if !self.hover_images.is_empty()
            || self.hover_latest.is_some()
            || !self.thumb_images.is_empty()
        {
            self.hover_images.clear();
            self.hover_latest = None;
            self.thumb_images.clear();
            self.images_rev = self.images_rev.wrapping_add(1);
        }
        if let Some(svc) = &self.service {
            svc.clear_all();
        }
    }

    /// Side-effect-free lookup of a decoded local video thumbnail.
    pub(in crate::ui) fn cached_thumbnail(&self, path: &Path) -> Option<Arc<RenderImage>> {
        self.thumb_images.get(path).map(|(_, img)| Arc::clone(img))
    }

    /// Side-effect-free check whether `path` should be queued for background video thumbnail decode
    /// or hydrated from the backing service cache.
    pub(in crate::ui) fn needs_thumbnail(&self, path: &Path) -> bool {
        if iris_core::library::is_slow_network_path(path) || self.thumb_images.contains_key(path) {
            return false;
        }
        self.service
            .as_ref()
            .is_none_or(|svc| svc.cached_thumbnail(path).is_some() || svc.needs_thumbnail(path))
    }

    pub(in crate::ui) fn drain_ready_events(&mut self) -> bool {
        let Some(svc) = &self.service else {
            return false;
        };
        let events = svc.drain_events();
        let mut changed = false;
        for ev in events {
            match ev {
                PreviewEvent::HoverReady {
                    path,
                    bucket_sec,
                    frame,
                } => {
                    if self.hover_path.as_deref() != Some(path.as_path()) {
                        continue;
                    }
                    if let Some(img) = preview_frame_to_render_image(frame) {
                        self.insert_hover_image(bucket_sec, img);
                        changed = true;
                    }
                }
                PreviewEvent::ThumbnailReady { path, frame } => {
                    if let Some(img) = preview_frame_to_render_image(frame) {
                        self.insert_thumb_image(path, img);
                        changed = true;
                    }
                }
            }
        }
        changed
    }

    pub(in crate::ui) fn insert_hover_image(&mut self, bucket_sec: u32, img: Arc<RenderImage>) {
        self.tick = self.tick.wrapping_add(1);
        let stamp = self.tick;
        if self.hover_images.len() >= MAX_HOVER_CACHE
            && !self.hover_images.contains_key(&bucket_sec)
            && let Some(oldest) = self
                .hover_images
                .iter()
                .min_by_key(|(_, (t, _))| *t)
                .map(|(k, _)| *k)
        {
            self.hover_images.remove(&oldest);
        }
        self.hover_latest = Some(Arc::clone(&img));
        self.hover_images.insert(bucket_sec, (stamp, img));
        self.images_rev = self.images_rev.wrapping_add(1);
    }

    pub(in crate::ui) fn insert_thumb_image(&mut self, path: PathBuf, img: Arc<RenderImage>) {
        self.tick = self.tick.wrapping_add(1);
        let stamp = self.tick;
        if self.thumb_images.len() >= MAX_VIDEO_THUMB_CACHE
            && !self.thumb_images.contains_key(&path)
            && let Some(oldest) = self
                .thumb_images
                .iter()
                .min_by_key(|(_, (t, _))| *t)
                .map(|(k, _)| k.clone())
        {
            self.thumb_images.remove(&oldest);
        }
        self.thumb_images.insert(path, (stamp, img));
        self.images_rev = self.images_rev.wrapping_add(1);
    }

    pub(in crate::ui) fn shutdown(&mut self) {
        self.wake_task.take();
        if let Some(svc) = self.service.take() {
            svc.shutdown();
        }
        self.clear_caches();
    }
}

/// Tracks the set of live `RenderImage` IDs presented by this window across its
/// decoder caches so each evicted image calls `Window::drop_image` once per window
/// (GPUI 0.3.0's `WindowImageAtlasCache` defers atlas removal until neither the
/// rendered frame nor the next frame references the image).
#[derive(Default)]
pub(super) struct PresentedImages {
    ticks: (u64, u64, u64),
    images: HashMap<gpui::ImageId, Arc<RenderImage>>,
}

impl PresentedImages {
    #[cfg(any(debug_assertions, feature = "devtools"))]
    pub(super) fn len(&self) -> usize {
        self.images.len()
    }

    pub(super) fn take_retired(
        &mut self,
        video: &VideoPreviewUiState,
        photos: &ThumbCache,
        svgs: &super::plugin_ui::InlineSvgCache,
    ) -> Vec<Arc<RenderImage>> {
        let ticks = (
            video.image_revision(),
            photos.image_revision(),
            svgs.image_revision(),
        );
        if self.ticks == ticks {
            return Vec::new();
        }
        self.ticks = ticks;
        let live = video
            .hover_images
            .values()
            .chain(video.thumb_images.values())
            .chain(photos.entries.values())
            .map(|(_, img)| img)
            .chain(video.hover_latest.iter())
            .chain(svgs.images());
        let mut next = HashMap::with_capacity(self.images.len());
        for image in live {
            next.entry(image.id).or_insert_with(|| {
                self.images
                    .remove(&image.id)
                    .unwrap_or_else(|| Arc::clone(image))
            });
        }
        std::mem::replace(&mut self.images, next)
            .into_values()
            .collect()
    }
}

/// Converts a decoded [`PreviewFrame`] into a GPUI [`RenderImage`], moving the BGRA buffer
/// directly without cloning when this `Arc` is uniquely owned.
pub(in crate::ui) fn preview_frame_to_render_image(
    frame: Arc<iris_core::player::PreviewFrame>,
) -> Option<Arc<RenderImage>> {
    let (width, height, bgra) = match Arc::try_unwrap(frame) {
        Ok(owned) => (owned.width, owned.height, owned.bgra),
        Err(shared) => (shared.width, shared.height, shared.bgra.clone()),
    };
    crate::platform::render_image_from_bgra(width, height, bgra)
}

#[cfg(test)]
mod tests {
    use super::{
        BuiltinDialog, MAX_THUMB_CONCURRENT, OverlayState, ScrollbarDrag, ScrollbarTarget,
        ScrubState, TextInputBuffers, ThumbCache, VideoPreviewUiState,
    };
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    #[test]
    fn wheel_remainders_stay_with_one_action_and_one_gesture() {
        use super::WheelTarget::*;
        use gpui::{ScrollDelta, ScrollEvent, TouchPhase, point, px};
        let sample = |v| ScrollEvent {
            delta: ScrollDelta::Pixels(point(px(0.), px(v))),
            ..Default::default()
        };
        let mut scrub = ScrubState::default();
        assert_eq!(scrub.wheel_delta(&sample(35.), Seek), 0.);
        assert_eq!(scrub.wheel_delta(&sample(1.), Volume), 0.);
        assert_eq!(scrub.wheel_delta(&sample(7.), Volume), 1.);
        assert_eq!(scrub.wheel_delta(&sample(35.), Filmstrip), 0.);
        assert_eq!(scrub.wheel_delta(&sample(1.), SpeedButton), 0.);
        assert_eq!(scrub.wheel_delta(&sample(46.), Speed), 0.);
        let cancelled = ScrollEvent {
            touch_phase: TouchPhase::Cancelled,
            ..sample(2.)
        };
        assert_eq!(scrub.wheel_delta(&cancelled, Speed), 0.);
        assert_eq!(scrub.wheel_delta(&sample(2.), Speed), 0.);
        assert_eq!(scrub.wheel_delta(&sample(f32::NAN), Speed), 0.);
        assert_eq!(scrub.wheel_delta(&sample(48.), Speed), 1.);
    }

    #[test]
    fn media_change_reset_releases_all_pointer_capture_state() {
        let mut scrub = ScrubState {
            timeline_hover: true,
            seeking: true,
            seek_dragged: true,
            seek_preview_ratio: Some(0.5),
            dragging_volume: true,
            scrollbar_drag: Some(ScrollbarDrag {
                target: ScrollbarTarget::Files,
                grab_offset: 12.,
            }),
            wheel: Some((super::WheelTarget::Seek, 24.)),
            ..Default::default()
        };

        scrub.reset_for_media_change();

        assert!(!scrub.timeline_hover);
        assert!(!scrub.seeking);
        assert!(!scrub.seek_dragged);
        assert!(scrub.seek_preview_ratio.is_none());
        assert!(!scrub.dragging_volume);
        assert!(scrub.scrollbar_drag.is_none());
        assert!(scrub.wheel.is_none());
    }

    #[test]
    fn closing_a_dialog_only_releases_its_own_active_field() {
        let mut overlays = OverlayState::default();
        let mut buffers = TextInputBuffers::default();
        overlays.open_dialog(BuiltinDialog::OpenUrl);
        overlays.dialog_error = Some("invalid".into());
        buffers.active_form_key = Some("url".into());
        assert!(overlays.close_dialog(&mut buffers));
        assert!(overlays.dialog_error.is_none());
        assert!(buffers.active_form_key.is_none());
        assert!(!overlays.close_dialog(&mut buffers));

        overlays.open_dialog(BuiltinDialog::JumpToTime);
        buffers.active_form_key = Some("sb:plugin:query".into());
        assert!(overlays.close_dialog(&mut buffers));
        assert_eq!(buffers.active_form_key.as_deref(), Some("sb:plugin:query"));
    }

    #[test]
    fn preview_retirement_is_once_per_window_and_waits_for_all_cache_owners() {
        let make = || crate::platform::render_image_from_bgra(1, 1, vec![0; 4]).unwrap();
        let mut photos = ThumbCache::default();
        let mut video = VideoPreviewUiState::default();
        let svgs = Default::default();
        let mut first = super::PresentedImages::default();
        let mut second = super::PresentedImages::default();
        let path = PathBuf::from("clip.mp4");
        let image = make();
        let shared = image.id;
        video.prepare_hover_request(&path, 4);
        video.insert_hover_image(4, Arc::clone(&image));
        video.insert_thumb_image(path.clone(), Arc::clone(&image));
        photos.enqueue_window(vec![path]);
        let (job_id, path) = photos.pop_next_batch().pop().unwrap();
        photos.finish(job_id, path, Some(image));
        assert!(first.take_retired(&video, &photos, &svgs).is_empty());
        assert!(second.take_retired(&video, &photos, &svgs).is_empty());
        assert_eq!(first.images.len(), 1);

        let replacement = make();
        let replaced_id = replacement.id;
        video.insert_hover_image(4, replacement);
        assert!(first.take_retired(&video, &photos, &svgs).is_empty());
        video.prepare_hover_request(&PathBuf::from("new.mp4"), 0);
        let retired = first.take_retired(&video, &photos, &svgs);
        assert_eq!(retired.len(), 1);
        assert_eq!(retired[0].id, replaced_id);
        video.clear_caches();
        assert!(first.take_retired(&video, &photos, &svgs).is_empty());
        photos.clear();
        for window in [&mut first, &mut second] {
            let retired = window.take_retired(&video, &photos, &svgs);
            assert_eq!(retired.len(), 1);
            assert_eq!(retired[0].id, shared);
            assert!(window.take_retired(&video, &photos, &svgs).is_empty());
        }
    }

    #[test]
    fn preview_lru_eviction_retires_the_oldest_unreferenced_image() {
        let make = || crate::platform::render_image_from_bgra(1, 1, vec![0; 4]).unwrap();
        let svgs = Default::default();
        let mut window = super::PresentedImages::default();
        let mut video = VideoPreviewUiState::default();
        let photos = ThumbCache::default();
        let path = PathBuf::from("movie.mp4");
        video.prepare_hover_request(&path, 0);
        for n in 0..super::MAX_HOVER_CACHE as u32 {
            video.insert_hover_image(n, make());
        }
        let oldest = video.cached_hover(&path, 0).unwrap();
        let next = video.cached_hover(&path, 1).unwrap();
        assert!(window.take_retired(&video, &photos, &svgs).is_empty());
        video.prepare_hover_request(&path, 0);
        assert_eq!(video.cached_hover(&path, 999).unwrap().id, oldest.id);
        video.insert_hover_image(999, make());
        let retired = window.take_retired(&video, &photos, &svgs);
        assert_eq!(retired.len(), 1);
        assert_eq!(retired[0].id, next.id);
        assert!(window.images.contains_key(&oldest.id));
        video.clear_hover();
        assert_eq!(
            window.take_retired(&video, &photos, &svgs).len(),
            super::MAX_HOVER_CACHE
        );
        assert!(window.images.is_empty());
    }

    fn photo_paths(names: &[&str]) -> Vec<PathBuf> {
        names.iter().map(PathBuf::from).collect()
    }

    #[test]
    fn filmstrip_reprioritizes_without_decoding_overlapping_paths_twice() {
        let mut cache = ThumbCache::default();
        cache.enqueue_window(photo_paths(&["a", "b", "c", "obsolete"]));
        let mut active = std::collections::VecDeque::from(cache.pop_next_batch());
        assert_eq!(active.len(), MAX_THUMB_CONCURRENT);
        cache.enqueue_window(photo_paths(&["b", "c", "d"]));
        assert!(cache.pop_next_batch().is_empty());

        let mut dispatched = Vec::new();
        while let Some((id, path)) = active.pop_front() {
            dispatched.push(path.clone());
            let image = crate::platform::render_image_from_bgra(1, 1, vec![0; 4]).unwrap();
            cache.finish(id, path, Some(image));
            active.extend(cache.pop_next_batch());
            assert!(active.len() <= MAX_THUMB_CONCURRENT);
        }
        assert_eq!(dispatched, photo_paths(&["a", "b", "c", "d"]));
        assert_eq!(cache.entries.len(), 3);
        for path in photo_paths(&["b", "c", "d"]) {
            assert!(cache.get(&path).is_some());
        }
    }

    #[test]
    fn filmstrip_retries_failed_paths_only_on_demand_and_ignores_late_callbacks() {
        let mut cache = ThumbCache::default();
        cache.enqueue_window(photo_paths(&["a", "b", "a", "b"]));
        let mut active = cache.pop_next_batch();
        assert_eq!(active.len(), 2);
        let (failed, b) = active.pop().unwrap();
        let (first, a) = active.pop().unwrap();
        cache.enqueue_window(photo_paths(&["b", "b"]));
        assert!(!cache.finish(failed, b.clone(), None));
        assert!(cache.pop_next_batch().is_empty());

        cache.enqueue_window(photo_paths(&["b", "a"]));
        let mut retry = cache.pop_next_batch();
        assert_eq!(retry.len(), 1);
        let (fresh, path) = retry.pop().unwrap();
        assert_eq!(path, b);
        let make = || crate::platform::render_image_from_bgra(1, 1, vec![0; 4]);
        assert!(!cache.finish(failed, b.clone(), make()));
        assert!(cache.get(&b).is_none());
        assert!(cache.pop_next_batch().is_empty());
        assert!(cache.finish(fresh, b, make()));
        assert!(cache.finish(first, a, make()));
        assert!(cache.pop_next_batch().is_empty());
    }

    #[test]
    fn filmstrip_reopen_waits_for_closed_jobs_without_reusing_their_results() {
        let mut cache = ThumbCache::default();
        cache.enqueue_window(photo_paths(&["a", "b", "c"]));
        let mut active = cache.pop_next_batch();
        cache.enqueue_window(Vec::new());
        cache.enqueue_window(photo_paths(&["a", "b", "c", "d"]));
        assert!(cache.pop_next_batch().is_empty());
        let (old, path) = active.pop().unwrap();
        let make = || crate::platform::render_image_from_bgra(1, 1, vec![0; 4]).unwrap();
        assert!(!cache.finish(old, path.clone(), Some(make())));
        assert!(cache.get(&path).is_none());
        let mut next = cache.pop_next_batch();
        assert_eq!(next.len(), 1);
        let (fresh, retry) = next.pop().unwrap();
        assert_eq!(retry, path);
        assert!(cache.finish(fresh, retry, Some(make())));
        assert_eq!(cache.pop_next_batch().pop().unwrap().1, PathBuf::from("d"));
    }

    #[test]
    fn filmstrip_lru_retires_only_the_evicted_image_after_a_cache_hit() {
        let mut cache = ThumbCache::default();
        let mut window = super::PresentedImages::default();
        let video = VideoPreviewUiState::default();
        let svgs = Default::default();
        let decode = |cache: &mut ThumbCache| {
            let (id, path) = cache.pop_next_batch().pop().unwrap();
            let image = crate::platform::render_image_from_bgra(1, 1, vec![0; 4]).unwrap();
            assert!(cache.finish(id, path, Some(image)));
        };
        for i in 0..super::MAX_THUMB_CACHE {
            cache.enqueue_window(vec![PathBuf::from(i.to_string())]);
            decode(&mut cache);
        }
        let evicted = cache.get(&PathBuf::from("1")).unwrap().id;
        assert!(window.take_retired(&video, &cache, &svgs).is_empty());
        cache.enqueue_window(photo_paths(&["0", "new"]));
        decode(&mut cache);
        assert!(cache.pop_next_batch().is_empty());
        assert!(cache.get(&PathBuf::from("0")).is_some());
        let retired = window.take_retired(&video, &cache, &svgs);
        assert_eq!(retired.len(), 1);
        assert_eq!(retired[0].id, evicted);
        assert!(window.take_retired(&video, &cache, &svgs).is_empty());
    }

    #[test]
    fn filmstrip_clear_releases_images_and_old_jobs_cannot_repopulate_them() {
        let mut cache = ThumbCache::default();
        let paths: Vec<_> = (0..=MAX_THUMB_CONCURRENT)
            .map(|i| PathBuf::from(format!("{i}.jpg")))
            .collect();
        cache.enqueue_window(paths);
        let mut batch = cache.pop_next_batch();
        let (job_id, cached) = batch.pop().unwrap();
        let image = crate::platform::render_image_from_bgra(1, 1, vec![0; 4]).unwrap();
        let old = Arc::downgrade(&image);
        assert!(cache.finish(job_id, cached.clone(), Some(image)));
        assert!(cache.get(&cached).is_some());
        cache.clear();
        assert!(old.upgrade().is_none());
        assert!(cache.pop_next_batch().is_empty());
        let (job_id, path) = batch.pop().unwrap();
        let stale = crate::platform::render_image_from_bgra(1, 1, vec![1; 4]).unwrap();
        assert!(!cache.finish(job_id, path, Some(stale)));
        let retry = batch[0].1.clone();
        cache.enqueue_window(vec![retry.clone()]);
        assert!(cache.pop_next_batch().is_empty());
        for (job_id, path) in batch {
            let stale = crate::platform::render_image_from_bgra(1, 1, vec![1; 4]).unwrap();
            assert!(!cache.finish(job_id, path, Some(stale)));
        }
        assert!(cache.get(&retry).is_none());
        let (job_id, path) = cache.pop_next_batch().pop().unwrap();
        assert_eq!(path, retry);
        let fresh = crate::platform::render_image_from_bgra(1, 1, vec![2; 4]).unwrap();
        assert!(cache.finish(job_id, path, Some(Arc::clone(&fresh))));
        assert!(Arc::ptr_eq(&cache.get(&retry).unwrap(), &fresh));
    }

    #[test]
    fn preview_clear_drops_old_images_and_invalidates_only_pre_clear_thumbnail_batches() {
        let mut preview = VideoPreviewUiState::default();
        let path = PathBuf::from("clip.mp4");
        let pending = preview.defer_thumbnails(vec![path.clone()]);
        let image = crate::platform::render_image_from_bgra(1, 1, vec![0; 4]).unwrap();
        let old = Arc::downgrade(&image);
        preview.prepare_hover_request(&path, 4);
        preview.insert_hover_image(4, Arc::clone(&image));
        preview.insert_thumb_image(path.clone(), image);
        assert!(preview.cached_hover(&path, 5).is_some());
        assert!(preview.cached_thumbnail(&path).is_some());

        preview.clear_caches();
        let retry = preview.defer_thumbnails(vec![path.clone()]);
        assert!(old.upgrade().is_none());
        assert!(pending.into_current_paths(&preview).is_none());
        assert_eq!(retry.into_current_paths(&preview), Some(vec![path.clone()]));
        let fresh = crate::platform::render_image_from_bgra(1, 1, vec![1; 4]).unwrap();
        preview.insert_thumb_image(path.clone(), Arc::clone(&fresh));
        assert!(Arc::ptr_eq(
            &preview.cached_thumbnail(&path).unwrap(),
            &fresh
        ));
    }

    #[test]
    fn is_confirming_parts_matches_joined_key_without_formatting() {
        let mut s = OverlayState::default();
        let now = Instant::now();
        assert!(!s.is_confirming_parts(&["rm-src:", "demo", ":", "s1"], now));
        assert!(!s.confirm_or_arm("rm-src:demo:s1", now, Duration::from_secs(3)));
        assert!(s.is_confirming_parts(
            &["rm-src:", "demo", ":", "s1"],
            now + Duration::from_secs(1)
        ));
        assert!(
            !s.is_confirming_parts(&["rm-src:", "demo", ":", "s"], now + Duration::from_secs(1))
        );
        assert!(!s.is_confirming_parts(
            &["rm-src:", "demo", ":", "s1", "x"],
            now + Duration::from_secs(1)
        ));
        assert!(!s.is_confirming_parts(
            &["rm-src:", "demo", ":", "s1"],
            now + Duration::from_secs(4)
        ));
    }

    #[test]
    fn cache_lru_hits_do_not_bump_image_revision_or_trigger_presented_images_rebuild() {
        let mut presented = super::PresentedImages::default();
        let mut video = VideoPreviewUiState::default();
        let mut photos = ThumbCache::default();
        let svgs = super::super::plugin_ui::InlineSvgCache::default();

        // Populate one photo thumbnail and one video hover frame.
        let photo_path = PathBuf::from("photo-0.jpg");
        photos.enqueue_window(vec![photo_path.clone()]);
        let (job_id, job_path) = photos.pop_next_batch().pop().unwrap();
        let photo_img =
            crate::platform::render_image_from_bgra(1, 1, vec![10, 20, 30, 255]).unwrap();
        assert!(photos.finish(job_id, job_path, Some(Arc::clone(&photo_img))));

        let video_path = PathBuf::from("clip.mp4");
        assert!(video.prepare_hover_request(&video_path, 2).is_none());
        let hover_img =
            crate::platform::render_image_from_bgra(1, 1, vec![40, 50, 60, 255]).unwrap();
        video.insert_hover_image(2, Arc::clone(&hover_img));

        assert!(presented.take_retired(&video, &photos, &svgs).is_empty());
        let rev_before = (video.image_revision(), photos.image_revision());
        let tick_before = (video.tick, photos.tick);

        // Repeated LRU cache hits must update LRU ticks without bumping images_rev.
        photos.enqueue_window(vec![photo_path.clone()]);
        assert!(video.prepare_hover_request(&video_path, 2).is_some());
        assert!(video.tick > tick_before.0);
        assert!(photos.tick > tick_before.1);
        assert_eq!(
            (video.image_revision(), photos.image_revision()),
            rev_before
        );
        assert!(presented.take_retired(&video, &photos, &svgs).is_empty());

        // Real mutations (clear/evict) DO bump images_rev and retire evicted images.
        photos.clear();
        video.clear_hover();
        assert!(photos.image_revision() > rev_before.1);
        assert!(video.image_revision() > rev_before.0);
        let retired = presented.take_retired(&video, &photos, &svgs);
        assert_eq!(retired.len(), 2);
        assert!(retired.iter().any(|img| img.id == photo_img.id));
        assert!(retired.iter().any(|img| img.id == hover_img.id));
    }
}
