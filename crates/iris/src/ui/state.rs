//! Cohesive UI domain state structs: overlays, dialogs, window-local catalog GPUI
//! handles, scrub/pointer tracking, escape-dismissal priority, and bounded LRU thumbnail cache.

use std::borrow::Borrow;
use std::cell::Cell;
use std::collections::HashMap;
use std::hash::Hash;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use gpui::{Bounds, Pixels, Point, RenderImage, Task, Window};
use iris_app::{FitWindowRect, ShortcutRecordMode};
use iris_core::keymap::ActionCategory;
use iris_core::library::Kind;
use iris_core::media_uri::MediaUri;
use iris_core::photo::FileVersion;
use iris_core::player::{
    MAX_FIRST_FRAME_CACHE, MAX_HOVER_CACHE, MAX_THUMB_CACHE as MAX_VIDEO_THUMB_CACHE, PreviewEvent,
    VideoPreviewService,
};
use iris_core::preset::PresetCaptureScope;
use iris_core::store::ColorLabel;

use super::kit::text_buffer::TextInputBuffers;

pub(in crate::ui) fn bounds_to_window_rect(bounds: Bounds<Pixels>) -> FitWindowRect {
    FitWindowRect {
        x: f32::from(bounds.origin.x),
        y: f32::from(bounds.origin.y),
        w: f32::from(bounds.size.width),
        h: f32::from(bounds.size.height),
    }
}

#[inline]
pub(in crate::ui) fn is_normal_window(window: &Window) -> bool {
    !window.is_fullscreen() && !is_window_maximized(window)
}

#[inline]
pub(in crate::ui) fn is_window_maximized(window: &Window) -> bool {
    !window.is_fullscreen()
        && (window.is_maximized()
            || matches!(window.window_bounds(), gpui::WindowBounds::Maximized(_)))
}

/// Clamps a desired window size inside a display work area leaving `(24, 48)` margin.
pub(in crate::ui) fn clamp_centered_size_in_display(
    desired: (f32, f32),
    display_w: f32,
    display_h: f32,
    enforce_min: bool,
) -> (f32, f32) {
    let (min_w, min_h) = iris_app::MIN_WINDOW_SIZE;
    let w = desired.0.min((display_w - 24.).max(min_w));
    let h = desired.1.min((display_h - 48.).max(min_h));
    if enforce_min {
        (w.max(min_w), h.max(min_h))
    } else {
        (w, h)
    }
}

/// Returns whether a windowed candidate rect keeps a usable titlebar overlap (`>= 120px` wide)
/// on `display` (relative to `min_y`).
pub(in crate::ui) fn rect_overlaps_display(
    rect: FitWindowRect,
    display: FitWindowRect,
    min_y: f32,
) -> bool {
    let overlap_x = (rect.x + rect.w).min(display.x + display.w) - rect.x.max(display.x);
    let max_y = (display.y + display.h - 60.).max(min_y);
    overlap_x >= 120. && rect.y >= display.y - 8. && rect.y <= max_y
}

/// Clamps a windowed rect's size (`>= MIN_WINDOW_SIZE`, `<= display`) and vertical origin (`>= min_y`)
/// so the titlebar stays reachable on `display`.
pub(in crate::ui) fn clamp_rect_on_display(
    origin: (f32, f32),
    desired: (f32, f32),
    display: FitWindowRect,
    top_inset: f32,
) -> FitWindowRect {
    let (min_w, min_h) = iris_app::MIN_WINDOW_SIZE;
    let w = desired.0.clamp(min_w, display.w.max(min_w));
    let h = desired.1.clamp(min_h, display.h.max(min_h));
    let min_y = display.y + top_inset.max(0.);
    let max_y = (display.y + display.h - 60.).max(min_y);
    FitWindowRect {
        x: origin.0,
        y: origin.1.clamp(min_y, max_y),
        w,
        h,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::ui) enum DirectoryPopup {
    Hidden,
    Hover,
    Manual,
}

impl DirectoryPopup {
    pub(in crate::ui) fn is_open(self) -> bool {
        self != Self::Hidden
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(in crate::ui) enum ContextTarget {
    Viewport,
    Playlist(iris_app::sidebar_pages::PlaylistRowKey),
    SidebarFolder,
    PluginSource {
        plugin_id: String,
        source_id: String,
        source_name: String,
        configurable: bool,
        removable: bool,
    },
    Media {
        uri: MediaUri,
        catalog_row: Option<Box<MediaUri>>,
        title: String,
        kind: Option<Kind>,
        folder_id: Option<String>,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub(in crate::ui) struct ContextMenu {
    /// None belongs to the main window. Child coordinates must stay in the originating surface.
    pub(in crate::ui) child: Option<gpui::WindowId>,
    pub(in crate::ui) pos: Point<Pixels>,
    pub(in crate::ui) target: ContextTarget,
}

/// Declarative Z-order of all blocking overlays and modals from lowest (painted first)
/// to highest (painted last, highest keyboard & `Esc` priority).
///
/// Single source of truth shared across visual mounting (`ui/mod.rs`), capture-phase
/// key handling (`handle_root_capture_key_down`), bubble-phase root navigation (`nav.rs`),
/// `Esc` dismissal (`action_view.rs` / `state.rs`), and modal-open guards.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(in crate::ui) enum ActiveOverlayLayer {
    Popover,
    AppMenu,
    ContextMenu,
    Settings,
    Palette,
    BuiltinDialog,
    FloatingPluginModal,
    DocumentConfirmation,
    WorkbenchEntryMenu,
    TrustedWorkbenchModal,
    HostConsent,
}

impl ActiveOverlayLayer {
    /// True for host-trusted security surfaces that must preempt all other modals,
    /// text inputs, and shortcut recording.
    pub(in crate::ui) const fn is_trusted(self) -> bool {
        matches!(
            self,
            Self::HostConsent | Self::TrustedWorkbenchModal | Self::WorkbenchEntryMenu
        )
    }

    /// True for centered modals (`Settings` and above), excluding anchored menus.
    pub(in crate::ui) const fn is_modal(self) -> bool {
        !matches!(self, Self::Popover | Self::AppMenu | Self::ContextMenu)
    }
}

/// Window-independent snapshot of all active blocking overlay surfaces used to resolve
/// the single top-most [`ActiveOverlayLayer`] identically across render, key routing,
/// `Esc` dismissal, and modal-open guards.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::ui) struct OverlayStackSnapshot {
    pub(in crate::ui) has_host_consent: bool,
    pub(in crate::ui) has_trusted_workbench_modal: bool,
    pub(in crate::ui) has_workbench_entry_menu: bool,
    pub(in crate::ui) has_document_confirmation: bool,
    pub(in crate::ui) has_floating_plugin_modal: bool,
    pub(in crate::ui) has_builtin_dialog: bool,
    pub(in crate::ui) palette_open: bool,
    pub(in crate::ui) settings_open: bool,
    pub(in crate::ui) has_context_menu: bool,
    pub(in crate::ui) has_app_menu: bool,
    pub(in crate::ui) has_popover: bool,
}

impl OverlayStackSnapshot {
    /// Resolves the single highest-priority active overlay layer in strict reverse Z-order.
    pub(in crate::ui) const fn top_layer(self) -> Option<ActiveOverlayLayer> {
        if self.has_host_consent {
            Some(ActiveOverlayLayer::HostConsent)
        } else if self.has_trusted_workbench_modal {
            Some(ActiveOverlayLayer::TrustedWorkbenchModal)
        } else if self.has_workbench_entry_menu {
            Some(ActiveOverlayLayer::WorkbenchEntryMenu)
        } else if self.has_document_confirmation {
            Some(ActiveOverlayLayer::DocumentConfirmation)
        } else if self.has_floating_plugin_modal {
            Some(ActiveOverlayLayer::FloatingPluginModal)
        } else if self.has_builtin_dialog {
            Some(ActiveOverlayLayer::BuiltinDialog)
        } else if self.palette_open {
            Some(ActiveOverlayLayer::Palette)
        } else if self.settings_open {
            Some(ActiveOverlayLayer::Settings)
        } else if self.has_context_menu {
            Some(ActiveOverlayLayer::ContextMenu)
        } else if self.has_app_menu {
            Some(ActiveOverlayLayer::AppMenu)
        } else if self.has_popover {
            Some(ActiveOverlayLayer::Popover)
        } else {
            None
        }
    }

    /// True when no higher-priority modal (`BuiltinDialog`, `FloatingPluginModal`,
    /// `WorkbenchEntryMenu`, `TrustedWorkbenchModal`, or `HostConsent`) blocks opening
    /// Settings, Command Palette, or a new BuiltinDialog.
    pub(in crate::ui) fn can_open_host_modal(self) -> bool {
        self.top_layer()
            .is_none_or(|layer| layer < ActiveOverlayLayer::BuiltinDialog)
    }

    /// True when no centered modal (`Settings` or above) blocks opening an anchored
    /// menu (`Popover`, `AppMenu`, or `ContextMenu`).
    pub(in crate::ui) fn can_open_anchored_menu(self) -> bool {
        self.top_layer().is_none_or(|layer| !layer.is_modal())
    }
}

/// Centralized form-field keys for host [`BuiltinDialog`] inputs (`TextInputBuffers::form_fields`).
pub(in crate::ui) mod dialog_keys {
    pub(in crate::ui) const URL: &str = "url";
    pub(in crate::ui) const URL_RESOLVER: &str = "url-resolver";
    pub(in crate::ui) const JUMP_TIME: &str = "jump_time";
    pub(in crate::ui) const MARKER_LABEL: &str = "marker_label";
    pub(in crate::ui) const GITHUB_PLUGIN_SPEC: &str = "github_plugin_spec";
    pub(in crate::ui) const PRESET_NAME: &str = "preset_name";
    pub(in crate::ui) const PRESET_DESC: &str = "preset_desc";

    pub(in crate::ui) fn is_dialog_input(key: &str) -> bool {
        matches!(
            key,
            URL | JUMP_TIME | MARKER_LABEL | GITHUB_PLUGIN_SPEC | PRESET_NAME | PRESET_DESC
        )
    }
}

pub(in crate::ui) const DOCUMENT_PAGE_FIELD: &str = "document-page-jump";
pub(in crate::ui) const PLAYLIST_EPISODE: &str = "playlist-episode";

pub(in crate::ui) fn catalog_field(instance: u64, visit: u64, control: &str) -> String {
    format!("catalog:{instance}:{visit}:{control}")
}

/// Structured classification of a [`TextInputBuffers::form_fields`] key, eliminating
/// ad-hoc prefix sniffing across focus capture, visibility checks, and `Esc` dismissal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::ui) enum FormKeyScope<'a> {
    PlaylistEpisode,
    DocumentPage,
    Catalog {
        instance: u64,
        visit: u64,
    },
    PluginModal(&'a str),
    SidebarPlugin {
        plugin_id: &'a str,
        input_id: &'a str,
    },
    Settings(&'a str),
    BuiltinDialog(&'a str),
    Other(&'a str),
}

impl FormKeyScope<'_> {
    /// True for keys owned by a blocking modal overlay whose focus must be saved
    /// when a trusted security modal temporarily covers it.
    pub(in crate::ui) const fn belongs_to_modal_overlay(self) -> bool {
        matches!(
            self,
            Self::Settings(_) | Self::PluginModal(_) | Self::BuiltinDialog(_)
        )
    }
}

/// Classifies a [`TextInputBuffers::form_fields`] key into its owning UI scope.
pub(in crate::ui) fn classify_form_key(key: &str) -> FormKeyScope<'_> {
    if key == PLAYLIST_EPISODE {
        FormKeyScope::PlaylistEpisode
    } else if key == DOCUMENT_PAGE_FIELD {
        FormKeyScope::DocumentPage
    } else if let Some(rest) = key.strip_prefix("catalog:")
        && let Some((instance, field)) = rest.split_once(':')
        && let Some((visit, control)) = field.split_once(':')
        && !control.is_empty()
        && let (Ok(instance), Ok(visit)) = (instance.parse(), visit.parse())
    {
        FormKeyScope::Catalog { instance, visit }
    } else if let Some(rest) = key.strip_prefix("modal:") {
        FormKeyScope::PluginModal(rest)
    } else if let Some(rest) = key.strip_prefix("sb:") {
        match rest.split_once(':') {
            Some((plugin_id, input_id)) => FormKeyScope::SidebarPlugin {
                plugin_id,
                input_id,
            },
            None => FormKeyScope::Other(key),
        }
    } else if key.starts_with(settings_keys::PREFIX) {
        FormKeyScope::Settings(key)
    } else if dialog_keys::is_dialog_input(key) {
        FormKeyScope::BuiltinDialog(key)
    } else {
        FormKeyScope::Other(key)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum FocusTarget {
    Viewport,
    Search,
    Palette,
    Form(String),
}

impl FocusTarget {
    pub(super) fn validated(
        self,
        inputs: &TextInputBuffers,
        search_visible: bool,
        palette_visible: bool,
        field_visible: impl FnOnce(&str) -> bool,
    ) -> Self {
        match &self {
            Self::Search if inputs.search_open && search_visible => self,
            Self::Palette if palette_visible => self,
            // The overlay can still own its local handle after another native
            // window claimed the shared form slot. Do not reclaim that slot.
            Self::Form(key)
                if inputs.active_form_key().is_none()
                    && inputs.form_fields.contains_key(key)
                    && field_visible(key) =>
            {
                self
            }
            _ => Self::Viewport,
        }
    }
}

#[derive(Default)]
pub(super) struct OverlayFocus {
    origin: Option<FocusTarget>,
    // Settings inputs covered by a built-in dialog or the shortcut recorder.
    covered_settings_field: Option<String>,
    // Any overlay input (Settings, BuiltinDialog, PluginModal, or Palette) covered
    // when a higher prompt temporarily takes focus.
    covered_by_prompt: Option<FocusTarget>,
}

impl OverlayFocus {
    pub(super) fn active(&self) -> bool {
        self.origin.is_some()
    }

    pub(super) fn needs_capture(
        &self,
        blocking: bool,
        prompt: bool,
        overlay_focused: bool,
    ) -> bool {
        // A higher prompt can arrive over Settings, BuiltinDialog, PluginModal, or
        // Palette while the outer overlay already owns the original focus target.
        blocking && (!self.active() || (prompt && !overlay_focused))
    }

    pub(super) fn capture(
        &mut self,
        inputs: &mut TextInputBuffers,
        search: bool,
        palette: bool,
        form: bool,
        for_prompt: bool,
    ) {
        let target = if search && inputs.search_open {
            inputs.search_input.finish_composition();
            FocusTarget::Search
        } else if palette {
            inputs.palette_input.finish_composition();
            FocusTarget::Palette
        } else if form && let Some(key) = inputs.take_active_form() {
            FocusTarget::Form(key)
        } else {
            FocusTarget::Viewport
        };
        if self.origin.is_none() {
            self.origin = Some(target);
        } else if for_prompt {
            match target {
                FocusTarget::Palette => self.covered_by_prompt = Some(FocusTarget::Palette),
                FocusTarget::Form(key) if classify_form_key(&key).belongs_to_modal_overlay() => {
                    self.covered_by_prompt = Some(FocusTarget::Form(key));
                }
                _ => {}
            }
        } else if let FocusTarget::Form(key) = target
            && matches!(classify_form_key(&key), FormKeyScope::Settings(_))
        {
            self.covered_settings_field = Some(key);
        }
    }

    pub(super) fn release(
        &mut self,
        blocking: bool,
        prompt: bool,
        covering_settings: bool,
        owns_handle: bool,
        focused_field: Option<&str>,
    ) -> Option<FocusTarget> {
        let target = if !blocking {
            self.covered_by_prompt = None;
            self.covered_settings_field = None;
            self.origin.take()
        } else if !prompt && self.covered_by_prompt.is_some() {
            self.covered_by_prompt.take()
        } else if !prompt && !covering_settings {
            self.covered_settings_field.take().map(FocusTarget::Form)
        } else {
            None
        };
        target.filter(|_| owns_handle && focused_field.is_none())
    }
}

/// Centralized form-field keys for Settings text inputs (`TextInputBuffers::form_fields`).
pub(in crate::ui) mod settings_keys {
    use iris_core::settings::Settings;

    use super::TextInputBuffers;
    use crate::ui::kit::text_buffer::TextInputState;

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

    /// Font drafts are discarded on explicit settings restore or `ResetAppearance`.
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
            .active_form_key()
            .is_some_and(|k| k.starts_with(PREFIX))
        {
            buffers.clear_active_form();
        }
    }

    fn font_fields(s: &Settings) -> [(&'static str, &str); 3] {
        [
            (UI_FONT, &s.ui_font),
            (MONO_FONT, &s.mono_font),
            (SUB_FONT, &s.sub_font),
        ]
    }

    // A preset, import or sibling may change just one font. Only follow it
    // when the input still represents the last applied value, never an IME draft.
    pub(in crate::ui) fn clean_font_fields(buffers: &TextInputBuffers, s: &Settings) -> [bool; 3] {
        font_fields(s).map(|(key, value)| {
            buffers
                .form_fields
                .get(key)
                .is_some_and(|field| field.marked_range.is_none() && field.text() == value)
        })
    }

    pub(in crate::ui) fn sync_font_fields(
        buffers: &mut TextInputBuffers,
        s: &Settings,
        clean: [bool; 3],
    ) {
        for ((key, value), clean) in font_fields(s).into_iter().zip(clean) {
            if clean
                && let Some(field) = buffers.form_fields.get_mut(key)
                && field.text() != value
            {
                *field = TextInputState::with_text(value);
                if buffers.active_form_key() == Some(key) {
                    buffers.reset_text_interaction();
                }
            }
        }
    }

    pub(in crate::ui) fn clear_font_drafts(buffers: &mut TextInputBuffers) -> bool {
        for key in FONT_DRAFTS {
            buffers.form_fields.remove(*key);
        }
        if buffers.active_form_key().is_some_and(is_font_draft) {
            buffers.clear_active_form();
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
    Account,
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

/// A search result identifies exactly one page, including tabs without sub-pages.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum SettingsTarget {
    General(GeneralView),
    Appearance(AppearanceView),
    Playback(PlaybackView),
    Tracks(TracksView),
    Shortcuts,
    Plugins(PluginsView),
    About,
}

impl SettingsTarget {
    pub(super) const fn tab(self) -> SettingsTab {
        match self {
            Self::General(_) => SettingsTab::General,
            Self::Appearance(_) => SettingsTab::Appearance,
            Self::Playback(_) => SettingsTab::Playback,
            Self::Tracks(_) => SettingsTab::Tracks,
            Self::Shortcuts => SettingsTab::Shortcuts,
            Self::Plugins(_) => SettingsTab::Plugins,
            Self::About => SettingsTab::About,
        }
    }
}

/// Entry context for [`BuiltinDialog::PortableConfigImport`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PortableImportPromptMode {
    /// Automatic first-launch prompt for a fresh `portable_data/` directory.
    /// Dismissing or choosing "Start Fresh" persists `declined` so it never reappears.
    Startup,
    /// Explicit manual trigger from Settings -> General -> Data & Backup.
    /// Cancelling closes the confirmation dialog without modifying disk state.
    SettingsManual,
}

/// Identity of the package displayed in Settings. The same plugin ID can
/// refer to a different installation after a sibling refreshes the catalog.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct PluginInstallTarget {
    pub(super) plugin_id: String,
    package: Option<(String, [u8; 32])>,
}

impl PluginInstallTarget {
    pub(super) fn capture(info: &iris_plugin_host::PluginInfo) -> Self {
        Self {
            plugin_id: info.id.clone(),
            package: info
                .installed
                .as_ref()
                .map(|p| (p.installation_id.clone(), p.digest)),
        }
    }

    fn matches(&self, id: &str, record: Option<(&str, &[u8; 32])>) -> bool {
        self.plugin_id == id
            && self
                .package
                .as_ref()
                .map(|(id, digest)| (id.as_str(), digest))
                == record
    }

    pub(super) fn current<'a>(
        &self,
        list: &'a [iris_plugin_host::PluginInfo],
    ) -> Option<&'a iris_plugin_host::PluginInfo> {
        list.iter().find(|info| {
            self.matches(
                &info.id,
                info.installed
                    .as_ref()
                    .map(|p| (p.installation_id.as_str(), &p.digest)),
            )
        })
    }
}

/// Host built-in lightweight modals (`OpenUrl`, `JumpToTime`, `EditTimeMarker`, `InstallGithubPlugin`, `ConfirmUninstallPlugin`, `PortableConfigImport`).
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
        target: PluginInstallTarget,
        plugin_name: String,
        keep_data: bool,
    },
    SavePreset {
        scope: PresetCaptureScope,
    },
    EditPreset {
        id: String,
    },
    PortableConfigImport {
        mode: PortableImportPromptMode,
        candidate: iris_core::portable_import::PortableImportCandidate,
    },
}

impl BuiltinDialog {
    pub(super) fn has_input(&self, key: &str) -> bool {
        match self {
            Self::OpenUrl => key == dialog_keys::URL,
            Self::JumpToTime => key == dialog_keys::JUMP_TIME,
            Self::EditTimeMarker { .. } => key == dialog_keys::MARKER_LABEL,
            Self::InstallGithubPlugin => key == dialog_keys::GITHUB_PLUGIN_SPEC,
            Self::SavePreset { .. } | Self::EditPreset { .. } => {
                matches!(key, dialog_keys::PRESET_NAME | dialog_keys::PRESET_DESC)
            }
            Self::ConfirmUninstallPlugin { .. } | Self::PortableConfigImport { .. } => false,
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
    CloseSourceTabDropdown,
    CloseDirPopup,
    BlurSidebarForm,
    ClearSearchText,
    CloseSearch,
    ExitFullscreen,
    Noop,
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

pub(super) const RESET_ALL_SHORTCUTS: &str = "reset-all-shortcuts";

/// Active shortcut recording session in Settings -> Shortcuts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct RecordingShortcut {
    pub(super) target_id: String,
    pub(super) mode: ShortcutRecordMode,
}

/// A plugin can replace a chapter timeline without changing the current media.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct ChapterTarget {
    generation: u64,
    index: usize,
    time: u64,
}

impl ChapterTarget {
    pub(super) fn new(generation: u64, index: usize, time: f64) -> Self {
        Self {
            generation,
            index,
            time: time.to_bits(),
        }
    }

    pub(super) fn time(self) -> f64 {
        f64::from_bits(self.time)
    }

    pub(super) fn resolve(
        self,
        generation: u64,
        chapters: &[iris_core::player::Chapter],
    ) -> Option<usize> {
        let chapter = chapters.get(self.index)?;
        (self == Self::new(generation, self.index, chapter.time)).then_some(self.index)
    }
}

/// Plugin form targeted by Escape in the window that received the key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PluginFormLayer {
    None,
    /// Center-screen floating plugin modal (outranks dialogs, Settings, menus, and popovers).
    Floating,
    /// Inline sidebar plugin form (demoted below Settings, dialogs, menus, popovers, and info).
    Inline,
    /// A plain sidebar field in this window, with no modal to cancel.
    Sidebar,
}

impl PluginFormLayer {
    pub(super) fn sidebar(buffers: &TextInputBuffers, owns_form: bool) -> Self {
        if owns_form
            && buffers.active_form_key().is_some_and(|key| {
                matches!(classify_form_key(key), FormKeyScope::SidebarPlugin { .. })
            })
        {
            Self::Sidebar
        } else {
            Self::None
        }
    }
}

/// Identifies whichever window-captured pointer drag is currently active across
/// chrome, viewport, text inputs, and plugin controls.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::ui) enum ActivePointerDrag {
    Panel,
    InfoCard,
    TextField,
    Scrollbar(ScrollbarDrag),
    Volume,
    TimelineSeek,
    PluginSlider,
    ViewportPan,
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

/// Extracts the active signed scroll delta in logical pixels (1 line = 20px).
///
/// On Windows, `gpui_platform_windows::events::handle_mouse_wheel_msg` maps
/// `WM_MOUSEWHEEL` onto `delta.x` (with `delta.y == 0`) whenever `modifiers.shift`
/// is held; on macOS, AppKit `NSEventType::ScrollWheel` similarly remaps
/// `Shift + vertical mouse wheel` into `scrollingDeltaX` while preserving sign.
/// When `ev.modifiers.shift` is held or horizontal scrolling is explicitly
/// accepted (e.g. the photo filmstrip), pick the dominant axis so both remapped
/// mouse wheels (`delta.x`) and vertical trackpad scrolls (`delta.y`) work.
///
/// Returns `None` if either delta component is non-finite.
pub(super) fn scroll_axis_delta(ev: &gpui::ScrollEvent, accept_horizontal: bool) -> Option<f64> {
    let delta = ev.delta.pixel_delta(gpui::px(20.));
    let (x, y) = (f64::from(f32::from(delta.x)), f64::from(f32::from(delta.y)));
    if !x.is_finite() || !y.is_finite() {
        return None;
    }
    let raw = if (accept_horizontal || ev.modifiers.shift) && x.abs() > y.abs() {
        x
    } else {
        y
    };
    Some(raw)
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
        let Some(raw) = scroll_axis_delta(ev, target == WheelTarget::Filmstrip) else {
            return 0.;
        };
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
    /// drag capture, hover debounce, click-to-toggle timer, or wheel remainder attached to
    /// the next media item.
    pub(super) fn reset_for_media_change(&mut self) {
        self.cancel_active_drags();
    }

    /// Cancels all scrub/volume/scrollbar pointer drags, hover preview state, wheel
    /// remainders, and pending click-to-toggle timers. Returns `true` if any active drag
    /// or hover state was cleared.
    pub(in crate::ui) fn cancel_active_drags(&mut self) -> bool {
        let had_drag = self.seeking
            || self.seek_dragged
            || self.dragging_volume
            || self.scrollbar_drag.is_some()
            || self.seek_preview_ratio.is_some()
            || self.timeline_hover;
        self.timeline_hover = false;
        self.seeking = false;
        self.seek_dragged = false;
        self.seek_preview_ratio = None;
        self.seek_preview_timeout = None;
        self.dragging_volume = false;
        self.scrollbar_drag = None;
        self.wheel = None;
        self.click_seq = self.click_seq.wrapping_add(1);
        had_drag
    }
}

/// Generic bounded LRU image cache owning monotonic recency ticks (`Cell<u64>`,
/// allowing `&self` touch during GPUI `Render`) and structural `images_rev` revision
/// tracking (bumped only on insert, replace, evict, or clear so `PresentedImages`
/// never rebuilds on pure cache hits).
pub(in crate::ui) struct BoundedImageCache<K, V = Arc<RenderImage>> {
    entries: HashMap<K, (Cell<u64>, V)>,
    /// Monotonic LRU access counter (bumped on cache hits, inserts, and clears).
    tick: Cell<u64>,
    /// Structural image-set revision (bumped ONLY on insert, replace, evict, or clear).
    images_rev: u64,
}

impl<K, V> Default for BoundedImageCache<K, V> {
    fn default() -> Self {
        Self {
            entries: HashMap::new(),
            tick: Cell::new(0),
            images_rev: 0,
        }
    }
}

impl<K, V> BoundedImageCache<K, V> {
    pub(in crate::ui) fn len(&self) -> usize {
        self.entries.len()
    }

    pub(in crate::ui) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub(in crate::ui) fn image_revision(&self) -> u64 {
        self.images_rev
    }

    pub(in crate::ui) fn next_tick(&self) -> u64 {
        let next = self.tick.get().wrapping_add(1);
        self.tick.set(next);
        next
    }

    #[cfg(test)]
    pub(in crate::ui) fn tick(&self) -> u64 {
        self.tick.get()
    }

    pub(in crate::ui) fn keys(&self) -> impl Iterator<Item = &K> {
        self.entries.keys()
    }

    pub(in crate::ui) fn values(&self) -> impl Iterator<Item = &V> {
        self.entries.values().map(|(_, v)| v)
    }

    pub(in crate::ui) fn iter(&self) -> impl Iterator<Item = (&K, &V)> {
        self.entries.iter().map(|(k, (_, v))| (k, v))
    }

    pub(in crate::ui) fn clear(&mut self) -> bool {
        self.next_tick();
        if self.entries.is_empty() {
            return false;
        }
        self.entries.clear();
        self.images_rev = self.images_rev.wrapping_add(1);
        true
    }
}

impl<K: Eq + Hash, V> BoundedImageCache<K, V> {
    pub(in crate::ui) fn contains_key<Q>(&self, key: &Q) -> bool
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        self.entries.contains_key(key)
    }

    /// Pure lookup that does not touch recency or structural revision.
    pub(in crate::ui) fn get<Q>(&self, key: &Q) -> Option<&V>
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        self.entries.get(key).map(|(_, v)| v)
    }

    /// Lookup that bumps the entry's LRU recency tick without bumping `images_rev`.
    pub(in crate::ui) fn touch<Q>(&self, key: &Q) -> Option<&V>
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        let (stamp, value) = self.entries.get(key)?;
        stamp.set(self.next_tick());
        Some(value)
    }

    pub(in crate::ui) fn remove<Q>(&mut self, key: &Q, bump_rev: bool) -> Option<V>
    where
        K: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        let (_, value) = self.entries.remove(key)?;
        if bump_rev {
            self.images_rev = self.images_rev.wrapping_add(1);
        }
        Some(value)
    }
}

impl<K: Eq + Hash + Clone, V> BoundedImageCache<K, V> {
    /// Inserts `(key, value)` while enforcing `max_entries` via LRU eviction.
    /// Always bumps `tick` and `images_rev`.
    pub(in crate::ui) fn insert_bounded(
        &mut self,
        key: K,
        value: V,
        max_entries: usize,
    ) -> Option<V> {
        let stamp = self.next_tick();
        if max_entries > 0 && self.entries.len() >= max_entries && !self.entries.contains_key(&key)
        {
            self.evict_oldest_internal();
        }
        let prev = self
            .entries
            .insert(key, (Cell::new(stamp), value))
            .map(|(_, v)| v);
        self.images_rev = self.images_rev.wrapping_add(1);
        prev
    }

    /// Evicts oldest entries until `self.len() <= limit`, bumping `images_rev` once if any were evicted.
    pub(in crate::ui) fn trim_to(&mut self, limit: usize) -> usize {
        let mut evicted = 0usize;
        while self.entries.len() > limit && self.evict_oldest_internal().is_some() {
            evicted += 1;
        }
        if evicted > 0 {
            self.images_rev = self.images_rev.wrapping_add(1);
        }
        evicted
    }

    /// Evicts the least-recently-used entry matching `pred`, bumping `images_rev` when `bump_rev` holds.
    pub(in crate::ui) fn evict_oldest_matching(
        &mut self,
        mut pred: impl FnMut(&K, &V) -> bool,
        bump_rev: bool,
    ) -> Option<(K, V)> {
        let oldest = self
            .entries
            .iter()
            .filter(|(k, (_, v))| pred(k, v))
            .min_by_key(|(_, (stamp, _))| stamp.get())
            .map(|(k, _)| k.clone())?;
        let (_, val) = self.entries.remove(&oldest)?;
        if bump_rev {
            self.images_rev = self.images_rev.wrapping_add(1);
        }
        Some((oldest, val))
    }

    fn evict_oldest_internal(&mut self) -> Option<(K, V)> {
        let oldest = self
            .entries
            .iter()
            .min_by_key(|(_, (stamp, _))| stamp.get())
            .map(|(k, _)| k.clone())?;
        self.entries.remove(&oldest).map(|(_, v)| (oldest, v))
    }
}

/// Source of live GPUI `RenderImage`s tracked by [`PresentedImages`] for atlas retirement.
pub(in crate::ui) trait LiveImageSet {
    fn live_image_revision(&self) -> u64;
    fn for_each_live_image<'a>(&'a self, f: &mut dyn FnMut(&'a Arc<RenderImage>));
}

impl<K> LiveImageSet for BoundedImageCache<K, Arc<RenderImage>> {
    fn live_image_revision(&self) -> u64 {
        self.image_revision()
    }

    fn for_each_live_image<'a>(&'a self, f: &mut dyn FnMut(&'a Arc<RenderImage>)) {
        for image in self.values() {
            f(image);
        }
    }
}

/// Bounded LRU thumbnail cache with priority decode queue and concurrency cap.
#[derive(Default)]
pub(in crate::ui) struct ThumbCache {
    cache: BoundedImageCache<MediaUri, Thumbnail>,
    /// Keep one visible window pinned as playlist focus moves. Missing entries
    /// are indices into this window, including those already decoding.
    window: Vec<MediaUri>,
    needed: Vec<usize>,
    /// Playlist focus is independent of the visible gallery or filmstrip window.
    playlist: Option<MediaUri>,
    recheck_preview: bool,
    inflight: HashMap<MediaUri, ThumbDecode>,
    next_job: u64,
}

struct Thumbnail {
    // A failed preview can still have a usable strip image of this version.
    image: Option<Arc<RenderImage>>,
    version: Option<FileVersion>,
    /// Whether the playlist decode has already been attempted for this version.
    playlist: bool,
}

pub(super) type ThumbnailResult = (Option<FileVersion>, Option<Arc<RenderImage>>);

struct ThumbDecode {
    id: u64,
    playlist: bool,
    expected: Option<FileVersion>,
    invalidated: bool,
}

impl ThumbCache {
    #[cfg(any(debug_assertions, feature = "devtools"))]
    pub(super) fn len(&self) -> usize {
        self.cache
            .values()
            .filter(|thumb| thumb.image.is_some())
            .count()
    }

    #[cfg(any(debug_assertions, feature = "devtools"))]
    pub(super) fn workload(&self) -> (usize, usize, u64) {
        (self.inflight.len(), self.needed.len(), self.next_job)
    }

    pub(super) fn image_revision(&self) -> u64 {
        self.cache.image_revision()
    }

    pub(super) fn get(&self, uri: &MediaUri) -> Option<Arc<RenderImage>> {
        self.cache.get(uri)?.image.clone()
    }

    pub(super) fn focus_playlist(&mut self, uri: Option<MediaUri>) {
        if self.playlist == uri {
            return;
        }
        // A → B → A can happen before A's previous version check returns.
        // Keep its worker slot occupied until the stale result is retired.
        if let Some(old) = &self.playlist
            && let Some(job) = self.inflight.get_mut(old)
            && job.playlist
        {
            job.invalidated = true;
        }
        // A scrolling playlist must not evict a visible grid cell to make room
        // for its next selection, even when the grid fills the entire LRU.
        for cell in &self.window {
            self.cache.touch(cell);
        }
        self.recheck_preview = uri
            .as_ref()
            .and_then(|key| self.cache.touch(key))
            .is_some_and(|thumb| thumb.playlist);
        self.playlist = uri;
        self.cache.trim_to(self.capacity());
    }

    pub(super) fn playlist_photo(&self) -> Option<&MediaUri> {
        self.playlist.as_ref()
    }

    pub(super) fn playlist_loading(&self, uri: &MediaUri) -> bool {
        self.playlist_photo() == Some(uri)
            && (self.recheck_preview || self.cache.get(uri).is_none_or(|thumb| !thumb.playlist))
    }

    pub(super) fn playlist_image(&self, uri: &MediaUri) -> Option<Arc<RenderImage>> {
        if self.recheck_preview && self.playlist_photo() == Some(uri) {
            return None;
        }
        self.get(uri)
    }

    /// Workers can reuse either a full preview or a failed decode of the same
    /// file version. A strip thumbnail alone still needs the larger decode.
    pub(super) fn preview_to_check(&self, uri: &MediaUri) -> Option<ThumbnailResult> {
        if !self.recheck_preview || self.playlist_photo() != Some(uri) {
            return None;
        }
        let thumb = self.cache.get(uri)?;
        (thumb.playlist && (thumb.version.is_some() || thumb.image.is_none()))
            .then(|| (thumb.version.clone(), thumb.image.clone()))
    }

    pub(super) fn decode_edge(&self, uri: &MediaUri) -> u32 {
        if self.inflight.get(uri).is_some_and(|job| job.playlist) {
            240
        } else {
            160
        }
    }

    fn capacity(&self) -> usize {
        MAX_THUMB_CACHE.max(self.window.len() + usize::from(self.playlist.is_some()))
    }

    // A visible strip cell with a cached image has no pending request. If the
    // file changes, the viewport can stay still and never enqueue it again.
    fn invalidate_thumbnail(&mut self, uri: &MediaUri) {
        if self.cache.remove(uri, true).is_some()
            && let Some(index) = self.window.iter().position(|key| key == uri)
            && !self.needed.contains(&index)
        {
            self.needed.push(index);
        }
    }

    /// A committed photo identifies the file behind all pages of the same archive.
    /// Compare only versions already obtained by workers, never stat paths on the UI thread.
    pub(super) fn photo_opened(&mut self, uri: &MediaUri, version: &FileVersion) {
        let same_file = |other: &MediaUri| {
            if uri.is_archive() {
                uri.same_photo_album(other)
            } else {
                uri == other
            }
        };
        let stale: Vec<_> = self
            .cache
            .iter()
            .filter(|(key, thumb)| {
                (thumb.version.as_ref() != Some(version) || thumb.image.is_none()) && same_file(key)
            })
            .map(|(key, _)| key.clone())
            .collect();
        for key in stale {
            self.invalidate_thumbnail(&key);
        }
        for (key, job) in &mut self.inflight {
            if same_file(key) {
                job.expected = Some(version.clone());
            }
        }
    }

    pub(super) fn enqueue_window(&mut self, prioritized: Vec<MediaUri>) {
        self.needed.clear();
        if prioritized.is_empty() {
            // Closing the strip leaves the independent playlist request intact.
            for (uri, job) in &mut self.inflight {
                job.invalidated |= self.playlist.as_ref() != Some(uri);
            }
        }
        self.window = prioritized;
        for (index, uri) in self.window.iter().enumerate() {
            if self
                .cache
                .touch(uri)
                .is_none_or(|thumb| thumb.image.is_none())
                && !self.needed.iter().any(|&i| self.window[i] == *uri)
            {
                self.needed.push(index);
            }
        }
        if let Some(uri) = &self.playlist {
            self.cache.touch(uri);
        }
        self.cache.trim_to(self.capacity());
    }

    pub(super) fn clear(&mut self) {
        self.cache.clear();
        self.playlist = None;
        self.recheck_preview = false;
        self.enqueue_window(Vec::new());
    }

    /// Evicts a single media URI (e.g. a trashed photo) from the thumbnail cache, pending
    /// queue, and any in-flight decode job so stale thumbnails are retired immediately.
    pub(super) fn evict(&mut self, uri: &MediaUri) {
        self.cache.remove(uri, true);
        if self.playlist_photo() == Some(uri) {
            self.focus_playlist(None);
        }
        self.needed.retain(|&i| self.window[i] != *uri);
        if let Some(job) = self.inflight.get_mut(uri) {
            job.invalidated = true;
        }
    }

    pub(super) fn pop_next_batch(&mut self) -> Vec<(u64, MediaUri)> {
        let mut out = Vec::new();
        let preview = self
            .playlist
            .as_ref()
            .filter(|uri| self.playlist_loading(uri));
        for uri in preview
            .into_iter()
            .chain(self.needed.iter().map(|&i| &self.window[i]))
        {
            if self.inflight.len() >= MAX_THUMB_CONCURRENT {
                break;
            }
            if self.inflight.contains_key(uri) {
                continue;
            }
            self.next_job = self.next_job.wrapping_add(1);
            let id = self.next_job;
            self.inflight.insert(
                uri.clone(),
                ThumbDecode {
                    id,
                    playlist: preview == Some(uri),
                    expected: None,
                    invalidated: false,
                },
            );
            out.push((id, uri.clone()));
        }
        out
    }

    pub(super) fn finish(
        &mut self,
        job_id: u64,
        uri: MediaUri,
        version: Option<FileVersion>,
        decoded: Option<Arc<RenderImage>>,
    ) -> bool {
        let Some(job) = self.inflight.get(&uri).filter(|job| job.id == job_id) else {
            return false;
        };
        let preview = job.playlist;
        let invalidated = job.invalidated || job.expected.is_some() && job.expected != version;
        self.inflight.remove(&uri);
        if invalidated {
            return false;
        }
        let playlist = self.playlist_loading(&uri);
        if let Some(index) = self.needed.iter().position(|&i| self.window[i] == uri) {
            // A failed large preview cannot satisfy a pending strip request.
            if !preview || decoded.is_some() {
                self.needed.remove(index);
            }
        } else if !playlist {
            return false;
        }
        if preview
            && decoded.is_none()
            && self.cache.get(&uri).is_some_and(|t| t.version != version)
        {
            self.invalidate_thumbnail(&uri);
        }
        let previous = self
            .cache
            .get(&uri)
            .filter(|thumb| thumb.version == version);
        if preview && playlist {
            self.recheck_preview = false;
            if previous.is_some_and(|thumb| {
                thumb.playlist
                    && thumb.image.as_ref().map(|i| i.id) == decoded.as_ref().map(|i| i.id)
            }) {
                return true;
            }
        } else if decoded.is_none() {
            return false;
        }
        self.cache.insert_bounded(
            uri,
            Thumbnail {
                image: decoded.or_else(|| previous.and_then(|thumb| thumb.image.clone())),
                version,
                playlist: preview || previous.is_some_and(|thumb| thumb.playlist),
            },
            self.capacity(),
        );
        true
    }
}

impl LiveImageSet for ThumbCache {
    fn live_image_revision(&self) -> u64 {
        self.image_revision()
    }

    fn for_each_live_image<'a>(&'a self, f: &mut dyn FnMut(&'a Arc<RenderImage>)) {
        for image in self.cache.values().filter_map(|thumb| thumb.image.as_ref()) {
            f(image);
        }
    }
}

/// Window-local GPUI `RenderImage` cache backed by [`VideoPreviewService`] for
/// seekbar hover previews (bounded LRU 64, evicted on video change), playlist
/// first-frame previews (bounded LRU 24), and local video sidebar thumbnails (bounded LRU 96).
#[derive(Default)]
pub(in crate::ui) struct VideoPreviewUiState {
    service: Option<VideoPreviewService>,
    wake_task: Option<Task<()>>,
    clear_epoch: u64,
    hover_path: Option<PathBuf>,
    hover_images: BoundedImageCache<u32>,
    hover_latest: Option<Arc<RenderImage>>,
    hover_latest_rev: u64,
    first_frame_images: BoundedImageCache<PathBuf>,
    thumb_images: BoundedImageCache<PathBuf>,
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
            .find_map(|(bucket, img)| (img.id == id).then_some(*bucket))
    }

    pub(super) fn image_revision(&self) -> u64 {
        self.hover_images
            .image_revision()
            .wrapping_add(self.first_frame_images.image_revision())
            .wrapping_add(self.thumb_images.image_revision())
            .wrapping_add(self.hover_latest_rev)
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
            .cloned()
            .or_else(|| self.hover_latest.clone())
    }

    fn clear_hover_storage(&mut self) {
        let cleared_map = self.hover_images.clear();
        let cleared_latest = self.hover_latest.take().is_some();
        if cleared_latest && !cleared_map {
            self.hover_latest_rev = self.hover_latest_rev.wrapping_add(1);
        }
    }

    pub(in crate::ui) fn prepare_hover_request(
        &mut self,
        path: &Path,
        bucket_sec: u32,
    ) -> Option<Arc<RenderImage>> {
        if self.hover_path.as_deref() != Some(path) {
            self.hover_path = Some(path.to_path_buf());
            self.clear_hover_storage();
        }
        if let Some(hit) = self.hover_images.touch(&bucket_sec).cloned() {
            self.hover_latest = Some(Arc::clone(&hit));
            return Some(hit);
        }
        None
    }

    pub(in crate::ui) fn clear_hover(&mut self) {
        self.hover_path = None;
        self.clear_hover_storage();
        if let Some(svc) = &self.service {
            svc.clear_hover_cache();
        }
    }

    /// Evicts all UI-held hover preview, first-frame, and video thumbnail images
    /// (e.g. Privacy Mode or history clear).
    pub(in crate::ui) fn clear_caches(&mut self) {
        self.clear_epoch = self.clear_epoch.wrapping_add(1);
        self.hover_path = None;
        self.clear_hover_storage();
        self.first_frame_images.clear();
        self.thumb_images.clear();
        if let Some(svc) = &self.service {
            svc.clear_all();
        }
    }

    /// Side-effect-free lookup of a decoded playlist first-frame preview.
    pub(in crate::ui) fn cached_first_frame(&self, path: &Path) -> Option<Arc<RenderImage>> {
        self.first_frame_images.get(path).cloned()
    }

    /// Side-effect-free check whether a first-frame decode is actively queued or running for `path`.
    pub(in crate::ui) fn is_first_frame_loading(&self, path: &Path) -> bool {
        self.service
            .as_ref()
            .is_some_and(|svc| svc.is_first_frame_loading(path))
    }

    pub(in crate::ui) fn insert_first_frame_image(&mut self, path: PathBuf, img: Arc<RenderImage>) {
        self.first_frame_images
            .insert_bounded(path, img, MAX_FIRST_FRAME_CACHE);
    }

    /// Side-effect-free lookup of a decoded local video thumbnail.
    pub(in crate::ui) fn cached_thumbnail(&self, path: &Path) -> Option<Arc<RenderImage>> {
        self.thumb_images.get(path).cloned()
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
                PreviewEvent::FirstFrameReady { path, frame } => {
                    if let Some(img) = preview_frame_to_render_image(frame) {
                        self.insert_first_frame_image(path, img);
                        changed = true;
                    }
                }
                // The service owns the bounded negative cache. Redraw the ended spinner.
                PreviewEvent::FirstFrameFailed { .. } => changed = true,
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
        self.hover_latest = Some(Arc::clone(&img));
        self.hover_images
            .insert_bounded(bucket_sec, img, MAX_HOVER_CACHE);
    }

    pub(in crate::ui) fn insert_thumb_image(&mut self, path: PathBuf, img: Arc<RenderImage>) {
        self.thumb_images
            .insert_bounded(path, img, MAX_VIDEO_THUMB_CACHE);
    }

    pub(in crate::ui) fn shutdown(&mut self) {
        self.wake_task.take();
        if let Some(svc) = self.service.take() {
            svc.shutdown();
        }
        self.clear_caches();
    }
}

impl LiveImageSet for VideoPreviewUiState {
    fn live_image_revision(&self) -> u64 {
        self.image_revision()
    }

    fn for_each_live_image<'a>(&'a self, f: &mut dyn FnMut(&'a Arc<RenderImage>)) {
        self.hover_images.for_each_live_image(f);
        self.first_frame_images.for_each_live_image(f);
        self.thumb_images.for_each_live_image(f);
        if let Some(latest) = self.hover_latest.as_ref() {
            f(latest);
        }
    }
}

/// Window-local decoded embedded cover art for the currently playing local audio file,
/// fenced by `load_generation` and tracked by [`PresentedImages`] for GPU atlas retirement.
#[derive(Default)]
pub(in crate::ui) struct AudioCoverState {
    generation: u64,
    cover: Option<crate::platform::DecodedAudioCover>,
    rev: u64,
}

impl AudioCoverState {
    pub(in crate::ui) fn set(
        &mut self,
        generation: u64,
        cover: Option<crate::platform::DecodedAudioCover>,
    ) {
        let changed = self.cover.is_some() || cover.is_some();
        self.generation = generation;
        self.cover = cover;
        if changed {
            self.rev = self.rev.wrapping_add(1);
        }
    }

    pub(in crate::ui) fn clear(&mut self) {
        if self.cover.take().is_some() {
            self.rev = self.rev.wrapping_add(1);
        }
        self.generation = 0;
    }

    pub(in crate::ui) fn clear_if_stale(&mut self, active_generation: u64) {
        if self.generation != active_generation {
            self.clear();
        }
    }

    pub(in crate::ui) fn current_for(
        &self,
        generation: u64,
    ) -> Option<&crate::platform::DecodedAudioCover> {
        (self.generation == generation)
            .then_some(self.cover.as_ref())
            .flatten()
    }
}

impl LiveImageSet for AudioCoverState {
    fn live_image_revision(&self) -> u64 {
        self.rev
    }

    fn for_each_live_image<'a>(&'a self, f: &mut dyn FnMut(&'a Arc<RenderImage>)) {
        if let Some(cover) = &self.cover {
            f(&cover.image);
        }
    }
}

/// Tracks the set of live `RenderImage` IDs presented by this window across its
/// decoder caches so each evicted image calls `Window::drop_image` once per window
/// (GPUI 0.3.0's `WindowImageAtlasCache` defers atlas removal until neither the
/// rendered frame nor the next frame references the image).
#[derive(Default)]
pub(super) struct PresentedImages {
    ticks: [u64; 5],
    single_image_ids: [Option<gpui::ImageId>; 3],
    images: HashMap<gpui::ImageId, Arc<RenderImage>>,
}

impl PresentedImages {
    #[cfg(any(debug_assertions, feature = "devtools"))]
    pub(super) fn len(&self) -> usize {
        self.images.len()
    }

    pub(super) fn take_retired<S: LiveImageSet, C: LiveImageSet>(
        &mut self,
        video: &VideoPreviewUiState,
        photos: &ThumbCache,
        svgs: &S,
        audio_cover: &AudioCoverState,
        timeline_curve: &C,
        single_images: [Option<&Arc<RenderImage>>; 3],
    ) -> Vec<Arc<RenderImage>> {
        let ticks = [
            video.live_image_revision(),
            photos.live_image_revision(),
            svgs.live_image_revision(),
            audio_cover.live_image_revision(),
            timeline_curve.live_image_revision(),
        ];
        let single_image_ids = single_images.map(|art| art.map(|image| image.id));
        if self.ticks == ticks && self.single_image_ids == single_image_ids {
            return Vec::new();
        }
        self.ticks = ticks;
        self.single_image_ids = single_image_ids;
        let mut next = HashMap::with_capacity(self.images.len());
        let mut record = |image: &Arc<RenderImage>| {
            next.entry(image.id).or_insert_with(|| {
                self.images
                    .remove(&image.id)
                    .unwrap_or_else(|| Arc::clone(image))
            });
        };
        video.for_each_live_image(&mut record);
        photos.for_each_live_image(&mut record);
        svgs.for_each_live_image(&mut record);
        audio_cover.for_each_live_image(&mut record);
        timeline_curve.for_each_live_image(&mut record);
        single_images.into_iter().flatten().for_each(&mut record);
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
        BuiltinDialog, MAX_THUMB_CONCURRENT, ScrollbarDrag, ScrollbarTarget, ScrubState,
        TextInputBuffers, ThumbCache, VideoPreviewUiState,
    };
    use crate::ui::overlays::OverlayState;
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    #[test]
    fn plugin_controls_and_uninstall_follow_the_displayed_installation() {
        let target = super::PluginInstallTarget {
            plugin_id: "vendor.a".into(),
            package: Some(("first".into(), [1; 32])),
        };
        assert!(target.matches("vendor.a", Some(("first", &[1; 32]))));
        assert!(!target.matches("vendor.b", Some(("first", &[1; 32]))));
        assert!(!target.matches("vendor.a", None));
        assert!(!target.matches("vendor.a", Some(("second", &[1; 32]))));
        assert!(!target.matches("vendor.a", Some(("first", &[2; 32]))));
    }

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
    fn shift_remapped_horizontal_wheel_deltas_work_for_all_targets() {
        use super::WheelTarget::*;
        use super::scroll_axis_delta;
        use gpui::{Modifiers, ScrollDelta, ScrollEvent, point, px};

        let shift_lines = |x| ScrollEvent {
            delta: ScrollDelta::Lines(point(x, 0.)),
            modifiers: Modifiers {
                shift: true,
                ..Default::default()
            },
            ..Default::default()
        };
        let plain_horiz_lines = |x| ScrollEvent {
            delta: ScrollDelta::Lines(point(x, 0.)),
            ..Default::default()
        };

        let mut scrub = ScrubState::default();
        // Windows GPUI / macOS AppKit remap Shift + vertical wheel into delta.x with delta.y == 0.
        assert_eq!(scroll_axis_delta(&shift_lines(3.), false), Some(60.));
        assert_eq!(scroll_axis_delta(&shift_lines(-3.), false), Some(-60.));
        assert_eq!(scrub.wheel_delta(&shift_lines(3.), Volume), 6.);
        assert_eq!(scrub.wheel_delta(&shift_lines(-3.), Volume), -6.);
        assert_eq!(scrub.wheel_delta(&shift_lines(3.), Seek), 1.);
        assert_eq!(scrub.wheel_delta(&shift_lines(-3.), Seek), -1.);
        assert_eq!(scrub.wheel_delta(&shift_lines(3.), Speed), 1.);
        assert_eq!(scrub.wheel_delta(&shift_lines(-3.), Speed), -1.);
        assert_eq!(scrub.wheel_delta(&shift_lines(3.), SpeedButton), 1.);
        assert_eq!(scrub.wheel_delta(&shift_lines(3.), Filmstrip), 1.);

        // Unshifted horizontal wheel/swipe must not trigger non-filmstrip vertical targets.
        assert_eq!(scroll_axis_delta(&plain_horiz_lines(3.), false), Some(0.));
        assert_eq!(scrub.wheel_delta(&plain_horiz_lines(3.), Volume), 0.);
        assert_eq!(scrub.wheel_delta(&plain_horiz_lines(3.), Seek), 0.);
        assert_eq!(scrub.wheel_delta(&plain_horiz_lines(3.), Speed), 0.);
        assert_eq!(scrub.wheel_delta(&plain_horiz_lines(3.), SpeedButton), 0.);
        assert_eq!(scrub.wheel_delta(&plain_horiz_lines(3.), Filmstrip), 1.);

        // Trackpad vertical scroll with Shift held still uses dominant vertical axis.
        let shift_trackpad_vertical = ScrollEvent {
            delta: ScrollDelta::Pixels(point(px(2.), px(48.))),
            modifiers: Modifiers {
                shift: true,
                ..Default::default()
            },
            ..Default::default()
        };
        assert_eq!(
            scroll_axis_delta(&shift_trackpad_vertical, false),
            Some(48.)
        );
        assert_eq!(scrub.wheel_delta(&shift_trackpad_vertical, Speed), 1.);

        // Trackpad / smooth horizontal scroll with Shift held accumulates across events.
        let shift_trackpad_horiz = |x| ScrollEvent {
            delta: ScrollDelta::Pixels(point(px(x), px(0.))),
            modifiers: Modifiers {
                shift: true,
                ..Default::default()
            },
            ..Default::default()
        };
        assert_eq!(scrub.wheel_delta(&shift_trackpad_horiz(20.), Seek), 0.);
        assert_eq!(scrub.wheel_delta(&shift_trackpad_horiz(16.), Seek), 1.);

        // Non-finite horizontal component is rejected and clears any accumulated remainder.
        assert_eq!(scrub.wheel_delta(&shift_trackpad_horiz(20.), Seek), 0.);
        let nan_x = ScrollEvent {
            delta: ScrollDelta::Pixels(point(px(f32::NAN), px(0.))),
            modifiers: Modifiers {
                shift: true,
                ..Default::default()
            },
            ..Default::default()
        };
        assert_eq!(scroll_axis_delta(&nan_x, false), None);
        assert_eq!(scrub.wheel_delta(&nan_x, Seek), 0.);
        assert_eq!(scrub.wheel_delta(&shift_trackpad_horiz(20.), Seek), 0.);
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
            click_seq: 4,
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
        assert_eq!(scrub.click_seq, 5);

        // cancel_active_drags returns false when idle while still invalidating pending click timers,
        // and clears + bumps click_seq when dragging.
        assert!(!scrub.cancel_active_drags());
        assert_eq!(scrub.click_seq, 6);
        scrub.dragging_volume = true;
        scrub.scrollbar_drag = Some(ScrollbarDrag {
            target: ScrollbarTarget::Queue,
            grab_offset: 3.,
        });
        assert!(scrub.cancel_active_drags());
        assert!(!scrub.dragging_volume);
        assert!(scrub.scrollbar_drag.is_none());
        assert_eq!(scrub.click_seq, 7);
    }

    #[test]
    fn closing_a_dialog_only_releases_its_own_active_field() {
        let mut overlays = OverlayState::default();
        let mut buffers = TextInputBuffers::default();
        overlays.open_dialog(BuiltinDialog::OpenUrl);
        overlays.dialog_error = Some("invalid".into());
        buffers.select_form("url".into(), None);
        assert!(overlays.close_dialog(&mut buffers));
        assert!(overlays.dialog_error.is_none());
        assert!(buffers.active_form_key().is_none());
        assert!(!overlays.close_dialog(&mut buffers));

        overlays.open_dialog(BuiltinDialog::JumpToTime);
        buffers.select_form("sb:plugin:query".into(), None);
        assert!(overlays.close_dialog(&mut buffers));
        assert_eq!(buffers.active_form_key(), Some("sb:plugin:query"));
    }

    #[test]
    fn switching_themes_retires_the_previous_illustration_once() {
        let video = VideoPreviewUiState::default();
        let photos = ThumbCache::default();
        let svgs = super::BoundedImageCache::<u32>::default();
        let audio = super::AudioCoverState::default();
        let mut window = super::PresentedImages::default();
        let mut update =
            |art| window.take_retired(&video, &photos, &svgs, &audio, &audio, [art, None, None]);
        let first = crate::platform::render_image_from_bgra(1, 1, vec![0; 4]).unwrap();
        let second = crate::platform::render_image_from_bgra(1, 1, vec![1; 4]).unwrap();
        assert!(update(Some(&first)).is_empty());
        assert!(update(Some(&first)).is_empty());
        assert_eq!(update(Some(&second))[0].id, first.id);
        assert_eq!(update(None)[0].id, second.id);
        assert!(update(None).is_empty());
    }

    #[test]
    fn preview_retirement_is_once_per_window_and_waits_for_all_cache_owners() {
        let make = || crate::platform::render_image_from_bgra(1, 1, vec![0; 4]).unwrap();
        let mut photos = ThumbCache::default();
        let mut video = VideoPreviewUiState::default();
        let svgs = super::BoundedImageCache::<u32>::default();
        let audio_cover = super::AudioCoverState::default();
        let mut first = super::PresentedImages::default();
        let mut second = super::PresentedImages::default();
        let path = PathBuf::from("clip.mp4");
        let image = make();
        let shared = image.id;
        video.prepare_hover_request(&path, 4);
        video.insert_hover_image(4, Arc::clone(&image));
        video.insert_thumb_image(path.clone(), Arc::clone(&image));
        photos.enqueue_window(vec![super::MediaUri::Local(path)]);
        let (job_id, uri) = photos.pop_next_batch().pop().unwrap();
        photos.finish(job_id, uri, None, Some(image));
        assert!(
            first
                .take_retired(
                    &video,
                    &photos,
                    &svgs,
                    &audio_cover,
                    &audio_cover,
                    [None; 3]
                )
                .is_empty()
        );
        assert!(
            second
                .take_retired(
                    &video,
                    &photos,
                    &svgs,
                    &audio_cover,
                    &audio_cover,
                    [None; 3]
                )
                .is_empty()
        );
        assert_eq!(first.images.len(), 1);

        let replacement = make();
        let replaced_id = replacement.id;
        video.insert_hover_image(4, replacement);
        assert!(
            first
                .take_retired(
                    &video,
                    &photos,
                    &svgs,
                    &audio_cover,
                    &audio_cover,
                    [None; 3]
                )
                .is_empty()
        );
        video.prepare_hover_request(&PathBuf::from("new.mp4"), 0);
        let retired = first.take_retired(
            &video,
            &photos,
            &svgs,
            &audio_cover,
            &audio_cover,
            [None; 3],
        );
        assert_eq!(retired.len(), 1);
        assert_eq!(retired[0].id, replaced_id);
        video.clear_caches();
        assert!(
            first
                .take_retired(
                    &video,
                    &photos,
                    &svgs,
                    &audio_cover,
                    &audio_cover,
                    [None; 3]
                )
                .is_empty()
        );
        photos.clear();
        for window in [&mut first, &mut second] {
            let retired = window.take_retired(
                &video,
                &photos,
                &svgs,
                &audio_cover,
                &audio_cover,
                [None; 3],
            );
            assert_eq!(retired.len(), 1);
            assert_eq!(retired[0].id, shared);
            assert!(
                window
                    .take_retired(
                        &video,
                        &photos,
                        &svgs,
                        &audio_cover,
                        &audio_cover,
                        [None; 3]
                    )
                    .is_empty()
            );
        }
    }

    #[test]
    fn preview_lru_eviction_retires_the_oldest_unreferenced_image() {
        let make = || crate::platform::render_image_from_bgra(1, 1, vec![0; 4]).unwrap();
        let svgs = super::BoundedImageCache::<u32>::default();
        let audio_cover = super::AudioCoverState::default();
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
        assert!(
            window
                .take_retired(
                    &video,
                    &photos,
                    &svgs,
                    &audio_cover,
                    &audio_cover,
                    [None; 3]
                )
                .is_empty()
        );
        video.prepare_hover_request(&path, 0);
        assert_eq!(video.cached_hover(&path, 999).unwrap().id, oldest.id);
        video.insert_hover_image(999, make());
        let retired = window.take_retired(
            &video,
            &photos,
            &svgs,
            &audio_cover,
            &audio_cover,
            [None; 3],
        );
        assert_eq!(retired.len(), 1);
        assert_eq!(retired[0].id, next.id);
        assert!(window.images.contains_key(&oldest.id));
        video.clear_hover();
        assert_eq!(
            window
                .take_retired(
                    &video,
                    &photos,
                    &svgs,
                    &audio_cover,
                    &audio_cover,
                    [None; 3]
                )
                .len(),
            super::MAX_HOVER_CACHE
        );
        assert!(window.images.is_empty());
    }

    fn photo_uris(names: &[&str]) -> Vec<super::MediaUri> {
        names
            .iter()
            .map(|n| super::MediaUri::Local(PathBuf::from(n)))
            .collect()
    }

    #[test]
    fn filmstrip_reprioritizes_without_decoding_overlapping_paths_twice() {
        let mut cache = ThumbCache::default();
        cache.enqueue_window(photo_uris(&["a", "b", "c", "obsolete"]));
        let mut active = std::collections::VecDeque::from(cache.pop_next_batch());
        assert_eq!(active.len(), MAX_THUMB_CONCURRENT);
        cache.enqueue_window(photo_uris(&["b", "c", "d"]));
        assert!(cache.pop_next_batch().is_empty());

        let mut dispatched = Vec::new();
        while let Some((id, uri)) = active.pop_front() {
            dispatched.push(uri.clone());
            let image = crate::platform::render_image_from_bgra(1, 1, vec![0; 4]).unwrap();
            cache.finish(id, uri, None, Some(image));
            active.extend(cache.pop_next_batch());
            assert!(active.len() <= MAX_THUMB_CONCURRENT);
        }
        assert_eq!(dispatched, photo_uris(&["a", "b", "c", "d"]));
        assert_eq!(cache.cache.len(), 3);
        for uri in photo_uris(&["b", "c", "d"]) {
            assert!(cache.get(&uri).is_some());
        }
    }

    #[test]
    fn filmstrip_retries_failed_paths_only_on_demand_and_ignores_late_callbacks() {
        let mut cache = ThumbCache::default();
        cache.enqueue_window(photo_uris(&["a", "b", "a", "b"]));
        let mut active = cache.pop_next_batch();
        assert_eq!(active.len(), 2);
        let (failed, b) = active.pop().unwrap();
        let (first, a) = active.pop().unwrap();
        cache.enqueue_window(photo_uris(&["b", "b"]));
        assert!(!cache.finish(failed, b.clone(), None, None));
        assert!(cache.pop_next_batch().is_empty());

        cache.enqueue_window(photo_uris(&["b", "a"]));
        let mut retry = cache.pop_next_batch();
        assert_eq!(retry.len(), 1);
        let (fresh, uri) = retry.pop().unwrap();
        assert_eq!(uri, b);
        let make = || crate::platform::render_image_from_bgra(1, 1, vec![0; 4]);
        assert!(!cache.finish(failed, b.clone(), None, make()));
        assert!(cache.get(&b).is_none());
        assert!(cache.pop_next_batch().is_empty());
        assert!(cache.finish(fresh, b, None, make()));
        assert!(cache.finish(first, a, None, make()));
        assert!(cache.pop_next_batch().is_empty());
    }

    #[test]
    fn filmstrip_reopen_waits_for_closed_jobs_without_reusing_their_results() {
        let mut cache = ThumbCache::default();
        cache.enqueue_window(photo_uris(&["a", "b", "c"]));
        let mut active = cache.pop_next_batch();
        cache.enqueue_window(Vec::new());
        cache.enqueue_window(photo_uris(&["a", "b", "c", "d"]));
        assert!(cache.pop_next_batch().is_empty());
        let (old, uri) = active.pop().unwrap();
        let make = || crate::platform::render_image_from_bgra(1, 1, vec![0; 4]).unwrap();
        assert!(!cache.finish(old, uri.clone(), None, Some(make())));
        assert!(cache.get(&uri).is_none());
        let mut next = cache.pop_next_batch();
        assert_eq!(next.len(), 1);
        let (fresh, retry) = next.pop().unwrap();
        assert_eq!(retry, uri);
        assert!(cache.finish(fresh, retry, None, Some(make())));
        assert_eq!(
            cache.pop_next_batch().pop().unwrap().1,
            super::MediaUri::Local(PathBuf::from("d"))
        );
    }

    #[test]
    fn filmstrip_lru_retires_only_the_evicted_image_after_a_cache_hit() {
        let mut cache = ThumbCache::default();
        let mut window = super::PresentedImages::default();
        let video = VideoPreviewUiState::default();
        let svgs = super::BoundedImageCache::<u32>::default();
        let audio_cover = super::AudioCoverState::default();
        let decode = |cache: &mut ThumbCache| {
            let (id, uri) = cache.pop_next_batch().pop().unwrap();
            let image = crate::platform::render_image_from_bgra(1, 1, vec![0; 4]).unwrap();
            assert!(cache.finish(id, uri, None, Some(image)));
        };
        for i in 0..super::MAX_THUMB_CACHE {
            cache.enqueue_window(vec![super::MediaUri::Local(PathBuf::from(i.to_string()))]);
            decode(&mut cache);
        }
        let evicted = cache
            .get(&super::MediaUri::Local(PathBuf::from("1")))
            .unwrap()
            .id;
        assert!(
            window
                .take_retired(&video, &cache, &svgs, &audio_cover, &audio_cover, [None; 3])
                .is_empty()
        );
        cache.enqueue_window(photo_uris(&["0", "new"]));
        decode(&mut cache);
        assert!(cache.pop_next_batch().is_empty());
        assert!(
            cache
                .get(&super::MediaUri::Local(PathBuf::from("0")))
                .is_some()
        );
        let retired =
            window.take_retired(&video, &cache, &svgs, &audio_cover, &audio_cover, [None; 3]);
        assert_eq!(retired.len(), 1);
        assert_eq!(retired[0].id, evicted);
        assert!(
            window
                .take_retired(&video, &cache, &svgs, &audio_cover, &audio_cover, [None; 3])
                .is_empty()
        );
    }

    #[test]
    fn filmstrip_clear_releases_images_and_old_jobs_cannot_repopulate_them() {
        let mut cache = ThumbCache::default();
        let uris: Vec<_> = (0..=MAX_THUMB_CONCURRENT)
            .map(|i| super::MediaUri::Local(PathBuf::from(format!("{i}.jpg"))))
            .collect();
        cache.enqueue_window(uris);
        let mut batch = cache.pop_next_batch();
        let (job_id, cached) = batch.pop().unwrap();
        let image = crate::platform::render_image_from_bgra(1, 1, vec![0; 4]).unwrap();
        let old = Arc::downgrade(&image);
        assert!(cache.finish(job_id, cached.clone(), None, Some(image)));
        assert!(cache.get(&cached).is_some());
        cache.clear();
        assert!(old.upgrade().is_none());
        assert!(cache.pop_next_batch().is_empty());
        let (job_id, uri) = batch.pop().unwrap();
        let stale = crate::platform::render_image_from_bgra(1, 1, vec![1; 4]).unwrap();
        assert!(!cache.finish(job_id, uri, None, Some(stale)));
        let retry = batch[0].1.clone();
        cache.enqueue_window(vec![retry.clone()]);
        assert!(cache.pop_next_batch().is_empty());
        for (job_id, uri) in batch {
            let stale = crate::platform::render_image_from_bgra(1, 1, vec![1; 4]).unwrap();
            assert!(!cache.finish(job_id, uri, None, Some(stale)));
        }
        assert!(cache.get(&retry).is_none());
        let (job_id, uri) = cache.pop_next_batch().pop().unwrap();
        assert_eq!(uri, retry);
        let fresh = crate::platform::render_image_from_bgra(1, 1, vec![2; 4]).unwrap();
        assert!(cache.finish(job_id, uri, None, Some(Arc::clone(&fresh))));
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
        #[derive(Default)]
        struct EmptyLiveSet;
        impl super::LiveImageSet for EmptyLiveSet {
            fn live_image_revision(&self) -> u64 {
                0
            }
            fn for_each_live_image<'a>(&'a self, _f: &mut dyn FnMut(&'a Arc<gpui::RenderImage>)) {}
        }
        let mut presented = super::PresentedImages::default();
        let mut video = VideoPreviewUiState::default();
        let mut photos = ThumbCache::default();
        let svgs = EmptyLiveSet;
        let mut audio_cover = super::AudioCoverState::default();

        // Populate one photo thumbnail and one video hover frame.
        let photo_uri = super::MediaUri::Local(PathBuf::from("photo-0.jpg"));
        photos.enqueue_window(vec![photo_uri.clone()]);
        let (job_id, job_uri) = photos.pop_next_batch().pop().unwrap();
        let photo_img =
            crate::platform::render_image_from_bgra(1, 1, vec![10, 20, 30, 255]).unwrap();
        assert!(photos.finish(job_id, job_uri, None, Some(Arc::clone(&photo_img))));

        let video_path = PathBuf::from("clip.mp4");
        assert!(video.prepare_hover_request(&video_path, 2).is_none());
        let hover_img =
            crate::platform::render_image_from_bgra(1, 1, vec![40, 50, 60, 255]).unwrap();
        video.insert_hover_image(2, Arc::clone(&hover_img));

        assert!(
            presented
                .take_retired(
                    &video,
                    &photos,
                    &svgs,
                    &audio_cover,
                    &audio_cover,
                    [None; 3]
                )
                .is_empty()
        );
        let rev_before = (video.image_revision(), photos.image_revision());
        let tick_before = (video.hover_images.tick(), photos.cache.tick());

        // Repeated LRU cache hits must update LRU ticks without bumping images_rev.
        photos.enqueue_window(vec![photo_uri]);
        assert!(video.prepare_hover_request(&video_path, 2).is_some());
        assert!(video.hover_images.tick() > tick_before.0);
        assert!(photos.cache.tick() > tick_before.1);
        assert_eq!(
            (video.image_revision(), photos.image_revision()),
            rev_before
        );

        // Audio cover replacement and clear retire the previous cover texture cleanly.
        let cover_a = crate::platform::DecodedAudioCover {
            image: crate::platform::render_image_from_bgra(2, 2, vec![1; 16]).unwrap(),
            display_size: (2, 2),
        };
        let cover_a_id = cover_a.image.id;
        audio_cover.set(10, Some(cover_a));
        assert!(audio_cover.current_for(10).is_some());
        assert!(audio_cover.current_for(11).is_none());
        assert!(
            presented
                .take_retired(
                    &video,
                    &photos,
                    &svgs,
                    &audio_cover,
                    &audio_cover,
                    [None; 3]
                )
                .is_empty()
        );
        audio_cover.clear_if_stale(11);
        let retired = presented.take_retired(
            &video,
            &photos,
            &svgs,
            &audio_cover,
            &audio_cover,
            [None; 3],
        );
        assert_eq!(retired.len(), 1);
        assert_eq!(retired[0].id, cover_a_id);
        assert!(
            presented
                .take_retired(
                    &video,
                    &photos,
                    &svgs,
                    &audio_cover,
                    &audio_cover,
                    [None; 3]
                )
                .is_empty()
        );

        // Real mutations (clear/evict) DO bump images_rev and retire evicted images.
        photos.clear();
        video.clear_hover();
        assert!(photos.image_revision() > rev_before.1);
        assert!(video.image_revision() > rev_before.0);
        let retired = presented.take_retired(
            &video,
            &photos,
            &svgs,
            &audio_cover,
            &audio_cover,
            [None; 3],
        );
        assert_eq!(retired.len(), 2);
        assert!(retired.iter().any(|img| img.id == photo_img.id));
        assert!(retired.iter().any(|img| img.id == hover_img.id));
    }

    #[test]
    fn player_overlay_clear_preserves_settings_until_native_close() {
        let mut overlays = OverlayState::default();
        overlays.open_settings(None);
        overlays.dir_popup = super::DirectoryPopup::Manual;
        overlays.pending_confirm = Some(("k".into(), Instant::now() + Duration::from_secs(5)));
        assert!(overlays.file_association_status.is_some());

        overlays.close_overlays_keep_dir_popup();
        assert!(overlays.settings_open);
        assert!(overlays.file_association_status.is_some());
        overlays.close_settings();
        assert!(overlays.file_association_status.is_none());
        assert!(overlays.pending_confirm.is_none());
        assert_eq!(overlays.dir_popup, super::DirectoryPopup::Manual);

        overlays.close_all();
        assert_eq!(overlays.dir_popup, super::DirectoryPopup::Hidden);
    }

    #[test]
    fn bounded_image_cache_evicts_lru_and_preserves_rev_on_touch() {
        let make = |b: u8| crate::platform::render_image_from_bgra(1, 1, vec![b; 4]).unwrap();
        let mut cache = super::BoundedImageCache::<u32>::default();
        let a = make(1);
        let b = make(2);
        let c = make(3);
        cache.insert_bounded(1, Arc::clone(&a), 2);
        cache.insert_bounded(2, Arc::clone(&b), 2);
        let rev = cache.image_revision();
        let tick = cache.tick();
        assert!(cache.touch(&1).is_some());
        assert!(cache.tick() > tick);
        assert_eq!(cache.image_revision(), rev);
        // Inserting key 3 evicts key 2 (oldest) and retains touched key 1.
        cache.insert_bounded(3, Arc::clone(&c), 2);
        assert!(cache.get(&1).is_some());
        assert!(cache.get(&2).is_none());
        assert!(cache.get(&3).is_some());
        assert!(cache.image_revision() > rev);

        // `evict_oldest_matching` & `remove` behave consistently with revision tracking.
        let rev2 = cache.image_revision();
        let evicted = cache.evict_oldest_matching(|&k, _| k == 1 || k == 3, true);
        assert_eq!(evicted.map(|(k, _)| k), Some(1));
        assert!(cache.image_revision() > rev2);
        let rev3 = cache.image_revision();
        assert!(cache.remove(&3, false).is_some());
        assert_eq!(cache.image_revision(), rev3);
        assert!(cache.is_empty());
    }

    #[test]
    fn overlay_stack_snapshot_z_order_and_host_modal_guards() {
        use super::{ActiveOverlayLayer, OverlayStackSnapshot};

        let ordered = [
            ActiveOverlayLayer::Popover,
            ActiveOverlayLayer::AppMenu,
            ActiveOverlayLayer::ContextMenu,
            ActiveOverlayLayer::Settings,
            ActiveOverlayLayer::Palette,
            ActiveOverlayLayer::BuiltinDialog,
            ActiveOverlayLayer::FloatingPluginModal,
            ActiveOverlayLayer::DocumentConfirmation,
            ActiveOverlayLayer::WorkbenchEntryMenu,
            ActiveOverlayLayer::TrustedWorkbenchModal,
            ActiveOverlayLayer::HostConsent,
        ];
        for pair in ordered.windows(2) {
            assert!(
                pair[0] < pair[1],
                "{:?} must be below {:?}",
                pair[0],
                pair[1]
            );
        }

        assert!(ActiveOverlayLayer::HostConsent.is_trusted());
        assert!(ActiveOverlayLayer::TrustedWorkbenchModal.is_trusted());
        assert!(ActiveOverlayLayer::WorkbenchEntryMenu.is_trusted());
        assert!(!ActiveOverlayLayer::FloatingPluginModal.is_trusted());
        assert!(!ActiveOverlayLayer::Popover.is_modal());
        assert!(!ActiveOverlayLayer::AppMenu.is_modal());
        assert!(!ActiveOverlayLayer::ContextMenu.is_modal());
        assert!(ActiveOverlayLayer::Settings.is_modal());

        // HostConsent > TrustedWorkbenchModal > WorkbenchEntryMenu > DocumentConfirmation > FloatingPluginModal > BuiltinDialog > Palette > Settings > ContextMenu > AppMenu > Popover
        let mut snap = OverlayStackSnapshot {
            has_host_consent: true,
            has_trusted_workbench_modal: true,
            has_workbench_entry_menu: true,
            has_document_confirmation: true,
            has_floating_plugin_modal: true,
            has_builtin_dialog: true,
            palette_open: true,
            settings_open: true,
            has_context_menu: true,
            has_app_menu: true,
            has_popover: true,
        };
        assert_eq!(snap.top_layer(), Some(ActiveOverlayLayer::HostConsent));
        assert!(!snap.can_open_host_modal());

        snap.has_host_consent = false;
        assert_eq!(
            snap.top_layer(),
            Some(ActiveOverlayLayer::TrustedWorkbenchModal)
        );
        assert!(!snap.can_open_host_modal());

        snap.has_trusted_workbench_modal = false;
        assert_eq!(
            snap.top_layer(),
            Some(ActiveOverlayLayer::WorkbenchEntryMenu)
        );
        assert!(!snap.can_open_host_modal());

        snap.has_workbench_entry_menu = false;
        assert_eq!(
            snap.top_layer(),
            Some(ActiveOverlayLayer::DocumentConfirmation)
        );
        assert!(!snap.can_open_host_modal());
        snap.has_document_confirmation = false;
        assert_eq!(
            snap.top_layer(),
            Some(ActiveOverlayLayer::FloatingPluginModal)
        );
        assert!(!snap.can_open_host_modal());

        snap.has_floating_plugin_modal = false;
        assert_eq!(snap.top_layer(), Some(ActiveOverlayLayer::BuiltinDialog));
        assert!(!snap.can_open_host_modal());

        snap.has_builtin_dialog = false;
        assert_eq!(snap.top_layer(), Some(ActiveOverlayLayer::Palette));
        assert!(snap.can_open_host_modal());

        snap.palette_open = false;
        assert_eq!(snap.top_layer(), Some(ActiveOverlayLayer::Settings));
        assert!(snap.can_open_host_modal());

        snap.settings_open = false;
        assert_eq!(snap.top_layer(), Some(ActiveOverlayLayer::ContextMenu));
        assert!(snap.can_open_host_modal());

        snap.has_context_menu = false;
        assert_eq!(snap.top_layer(), Some(ActiveOverlayLayer::AppMenu));
        assert!(snap.can_open_host_modal());

        snap.has_app_menu = false;
        assert_eq!(snap.top_layer(), Some(ActiveOverlayLayer::Popover));
        assert!(snap.can_open_host_modal());

        snap.has_popover = false;
        assert_eq!(snap.top_layer(), None);
        assert!(snap.can_open_host_modal());
    }

    #[test]
    fn classify_form_key_covers_dialogs_settings_and_plugin_scopes() {
        use super::{FormKeyScope, classify_form_key, dialog_keys, settings_keys};

        for key in [
            dialog_keys::URL,
            dialog_keys::JUMP_TIME,
            dialog_keys::MARKER_LABEL,
            dialog_keys::GITHUB_PLUGIN_SPEC,
            dialog_keys::PRESET_NAME,
            dialog_keys::PRESET_DESC,
        ] {
            assert_eq!(classify_form_key(key), FormKeyScope::BuiltinDialog(key));
        }
        assert_eq!(
            classify_form_key(settings_keys::GLOBAL_SEARCH),
            FormKeyScope::Settings(settings_keys::GLOBAL_SEARCH)
        );
        assert_eq!(
            classify_form_key("modal:demo.plugin:auth:token"),
            FormKeyScope::PluginModal("demo.plugin:auth:token")
        );
        assert_eq!(
            classify_form_key("sb:demo.plugin:query"),
            FormKeyScope::SidebarPlugin {
                plugin_id: "demo.plugin",
                input_id: "query",
            }
        );
        assert_eq!(
            classify_form_key(super::DOCUMENT_PAGE_FIELD),
            FormKeyScope::DocumentPage
        );
        assert_eq!(
            classify_form_key(super::PLAYLIST_EPISODE),
            FormKeyScope::PlaylistEpisode
        );
        assert_eq!(
            classify_form_key(&super::catalog_field(1, 2, "search:home")),
            FormKeyScope::Catalog {
                instance: 1,
                visit: 2
            }
        );
        for key in ["catalog:", "catalog:1:2:", "catalog:bad:2:search"] {
            assert_eq!(classify_form_key(key), FormKeyScope::Other(key));
        }
        assert_eq!(classify_form_key("unknown"), FormKeyScope::Other("unknown"));
    }

    fn pending_shortcut(target: &str) -> iris_core::keymap::ShortcutConflict {
        use iris_core::keymap::{BindingResult, Keymap, ShortcutRecordMode};
        let result = Keymap::default().record_binding(
            target,
            &ShortcutRecordMode::Add,
            "a",
            false,
            &Default::default(),
        );
        let BindingResult::Conflict(conflict) = result else {
            panic!("shortcut should conflict with cycle_audio")
        };
        conflict
    }

    #[test]
    fn keymap_changes_cancel_pending_shortcut_edits_only() {
        use super::{RESET_ALL_SHORTCUTS, RecordingShortcut};
        use iris_app::ShortcutRecordMode;

        let mut ov = OverlayState::default();
        let now = Instant::now();
        let ttl = Duration::from_secs(3);
        assert!(!ov.confirm_or_arm(RESET_ALL_SHORTCUTS, now, ttl));
        let rec = RecordingShortcut {
            target_id: "seek_back".into(),
            mode: ShortcutRecordMode::Replace(Some("alt-9".into())),
        };
        ov.shortcut_conflict = Some(pending_shortcut(&rec.target_id));
        ov.recording_shortcut = Some(rec);
        assert!(ov.reconcile_shortcut_edits(true, |_| true));
        assert!(ov.recording_shortcut.is_none());
        assert!(ov.shortcut_conflict.is_none());
        assert!(!ov.confirm_or_arm(RESET_ALL_SHORTCUTS, now, ttl));
        assert!(!ov.confirm_or_arm("clear-recent", now, ttl));
        assert!(!ov.reconcile_shortcut_edits(true, |_| true));
        assert!(ov.is_confirming("clear-recent", now));
    }

    #[test]
    fn removing_an_unbound_preset_cancels_recording_and_detached_conflict() {
        use super::RecordingShortcut;
        use iris_app::ShortcutRecordMode;

        let rec = RecordingShortcut {
            target_id: "preset:cinema".into(),
            mode: ShortcutRecordMode::Add,
        };
        let mut ov = OverlayState {
            recording_shortcut: Some(rec.clone()),
            ..OverlayState::default()
        };
        assert!(!ov.reconcile_shortcut_edits(false, |target| target == "preset:cinema"));
        assert_eq!(ov.recording_shortcut.as_ref(), Some(&rec));
        assert!(ov.reconcile_shortcut_edits(false, |_| false));
        assert!(ov.recording_shortcut.is_none());

        // Locate stopped recording, but the conflict still offers an override.
        ov.shortcut_conflict = Some(pending_shortcut(&rec.target_id));
        assert!(!ov.reconcile_shortcut_edits(false, |_| false));
        assert!(ov.shortcut_conflict.is_none());
    }

    #[test]
    fn asymmetric_overlay_teardown_clears_transient_inputs_confirm_and_conflicts() {
        use super::settings_keys;
        use crate::ui::kit::text_buffer::TextInputState;

        let mut ov = OverlayState::default();
        let mut buf = TextInputBuffers::default();
        ov.open_settings_with_inputs(Some(super::SettingsTab::Shortcuts), &mut buf);
        ov.pending_confirm = Some(("k".into(), Instant::now() + Duration::from_secs(5)));
        ov.shortcut_conflict = Some(pending_shortcut("seek_back"));
        ov.palette_selection = std::cell::OnceCell::from((0, gpui::ElementId::from("selected")));
        ov.palette_scroll.reset(12);
        buf.palette_input = TextInputState::with_text("old");
        buf.form_fields.insert(
            settings_keys::GLOBAL_SEARCH.into(),
            TextInputState::with_text("query"),
        );

        // Opening a dialog over Settings clears shortcut_conflict, palette_selection, and palette_input.
        ov.open_dialog_over_settings_with_inputs(BuiltinDialog::InstallGithubPlugin, &mut buf);
        assert!(ov.shortcut_conflict.is_none());
        assert!(ov.palette_selection.get().is_none());
        assert_eq!(ov.palette_scroll.item_count(), 0);
        assert!(buf.palette_input.is_empty());
        assert!(ov.settings_open);

        // Player menus preserve the settings window and its dialog.
        ov.open_app_menu_with_inputs(&mut buf);
        assert!(ov.settings_open && ov.dialog_in_settings);
        assert!(buf.form_fields.contains_key(settings_keys::GLOBAL_SEARCH));
        ov.close_dialog(&mut buf);
        ov.close_settings();
        ov.sync_closed_overlay_inputs(&mut buf);
        assert!(ov.dialog.is_none());
        assert!(ov.pending_confirm.is_none());
        assert!(!buf.form_fields.contains_key(settings_keys::GLOBAL_SEARCH));
    }

    #[test]
    fn anchored_menu_guard_blocks_all_centered_modals_and_close_all_reports_dir_popup() {
        use super::{ActiveOverlayLayer, OverlayStackSnapshot};
        use crate::ui::chrome::DirectoryPopup;

        let mut snap = OverlayStackSnapshot {
            has_host_consent: true,
            has_trusted_workbench_modal: true,
            has_workbench_entry_menu: true,
            has_document_confirmation: true,
            has_floating_plugin_modal: true,
            has_builtin_dialog: true,
            palette_open: true,
            settings_open: true,
            has_context_menu: true,
            has_app_menu: true,
            has_popover: true,
        };
        assert!(!snap.can_open_anchored_menu());

        snap.has_host_consent = false;
        assert!(!snap.can_open_anchored_menu());
        snap.has_trusted_workbench_modal = false;
        assert!(!snap.can_open_anchored_menu());
        snap.has_workbench_entry_menu = false;
        assert!(!snap.can_open_anchored_menu());
        snap.has_document_confirmation = false;
        assert!(!snap.can_open_anchored_menu());
        snap.has_floating_plugin_modal = false;
        assert!(!snap.can_open_anchored_menu());
        snap.has_builtin_dialog = false;
        assert_eq!(snap.top_layer(), Some(ActiveOverlayLayer::Palette));
        assert!(!snap.can_open_anchored_menu());
        snap.palette_open = false;
        assert_eq!(snap.top_layer(), Some(ActiveOverlayLayer::Settings));
        assert!(!snap.can_open_anchored_menu());

        snap.settings_open = false;
        assert_eq!(snap.top_layer(), Some(ActiveOverlayLayer::ContextMenu));
        assert!(snap.can_open_anchored_menu());
        snap.has_context_menu = false;
        assert_eq!(snap.top_layer(), Some(ActiveOverlayLayer::AppMenu));
        assert!(snap.can_open_anchored_menu());
        snap.has_app_menu = false;
        assert_eq!(snap.top_layer(), Some(ActiveOverlayLayer::Popover));
        assert!(snap.can_open_anchored_menu());
        snap.has_popover = false;
        assert_eq!(snap.top_layer(), None);
        assert!(snap.can_open_anchored_menu());

        // `close_all_with_inputs` returns whether a floating `dir_popup` was hidden so
        // callers always run `on_sidebar_hidden` symmetrically.
        let mut ov = OverlayState::default();
        let mut buf = TextInputBuffers::default();
        assert!(!ov.close_all_with_inputs(&mut buf));
        ov.dir_popup = DirectoryPopup::Manual;
        assert!(ov.close_all_with_inputs(&mut buf));
        assert!(!ov.dir_popup.is_open());
        assert!(!ov.close_all_with_inputs(&mut buf));
    }

    #[test]
    fn first_frame_cache_retires_via_presented_images() {
        let make = || crate::platform::render_image_from_bgra(1, 1, vec![0; 4]).unwrap();
        let svgs = super::BoundedImageCache::<u32>::default();
        let mut presented = super::PresentedImages::default();
        let photos = ThumbCache::default();
        let audio = super::AudioCoverState::default();
        let mut video = VideoPreviewUiState::default();

        let clip = PathBuf::from("queue_clip.mp4");
        let img = make();
        let img_id = img.id;
        video.insert_first_frame_image(clip.clone(), img);
        assert!(video.cached_first_frame(&clip).is_some());
        assert!(
            presented
                .take_retired(&video, &photos, &svgs, &audio, &audio, [None; 3])
                .is_empty()
        );

        video.clear_caches();
        let retired = presented.take_retired(&video, &photos, &svgs, &audio, &audio, [None; 3]);
        assert_eq!(retired.len(), 1);
        assert_eq!(retired[0].id, img_id);
    }

    #[test]
    fn playlist_photo_reopen_fences_prior_jobs_and_survives_filmstrip_close() {
        let mut cache = ThumbCache::default();
        let uri = super::MediaUri::Local("queue_pic.png".into());
        let image = || crate::platform::render_image_from_bgra(1, 1, vec![0; 4]);
        cache.focus_playlist(Some(uri.clone()));
        let (old, _) = cache.pop_next_batch().pop().unwrap();
        cache.clear();
        cache.focus_playlist(Some(uri.clone()));
        assert!(cache.pop_next_batch().is_empty());
        assert!(!cache.finish(old, uri.clone(), None, image()));
        let (fresh, _) = cache.pop_next_batch().pop().unwrap();
        assert!(!cache.finish(old, uri.clone(), None, None));
        assert!(cache.playlist_loading(&uri));
        assert!(cache.pop_next_batch().is_empty());
        cache.enqueue_window(Vec::new());
        assert!(cache.finish(fresh, uri.clone(), None, image()));
        assert!(cache.get(&uri).is_some());
        cache.evict(&uri);
        assert!(cache.get(&uri).is_none());
        assert!(cache.pop_next_batch().is_empty());

        cache.focus_playlist(Some(uri.clone()));
        let (retry, _) = cache.pop_next_batch().pop().unwrap();
        assert!(cache.finish(retry, uri.clone(), None, None));
        assert!(!cache.playlist_loading(&uri));
        cache.focus_playlist(Some(uri.clone()));
        assert!(cache.pop_next_batch().is_empty());
        cache.enqueue_window(vec![uri.clone()]);
        let (strip, _) = cache.pop_next_batch().pop().unwrap();
        assert!(cache.finish(strip, uri.clone(), None, image()));
        assert!(cache.get(&uri).is_some());
    }

    #[test]
    fn failed_playlist_preview_does_not_consume_the_strip_request() {
        let mut cache = ThumbCache::default();
        let uri = super::MediaUri::Local("pending.jpg".into());
        cache.focus_playlist(Some(uri.clone()));
        cache.enqueue_window(vec![uri.clone()]);
        let (preview, _) = cache.pop_next_batch().pop().unwrap();
        assert_eq!(cache.decode_edge(&uri), 240);
        assert!(cache.finish(preview, uri.clone(), None, None));
        assert!(!cache.playlist_loading(&uri));
        let (strip, _) = cache.pop_next_batch().pop().unwrap();
        assert_eq!(cache.decode_edge(&uri), 160);
        let image = crate::platform::render_image_from_bgra(1, 1, vec![0; 4]).unwrap();
        assert!(cache.finish(strip, uri.clone(), None, Some(image.clone())));
        assert_eq!(cache.playlist_image(&uri).unwrap().id, image.id);
        assert!(cache.pop_next_batch().is_empty());
    }

    #[test]
    fn closing_playlist_focus_drops_queued_and_inflight_previews_but_keeps_strip_work() {
        let mut cache = ThumbCache::default();
        let uri = super::MediaUri::Local("preview.jpg".into());
        let image = || crate::platform::render_image_from_bgra(1, 1, vec![0; 4]);
        cache.enqueue_window(photo_uris(&["a", "b", "c", "d"]));
        let mut batch = cache.pop_next_batch();
        assert_eq!(batch.len(), MAX_THUMB_CONCURRENT);
        cache.focus_playlist(Some(uri.clone()));
        assert!(cache.pop_next_batch().is_empty());
        cache.focus_playlist(None);
        let (id, cell) = batch.pop().unwrap();
        assert!(cache.finish(id, cell, None, image()));
        let remaining = cache.pop_next_batch();
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].1, super::MediaUri::Local("d".into()));

        let (id, cell) = batch.pop().unwrap();
        assert!(cache.finish(id, cell, None, image()));
        cache.focus_playlist(Some(uri.clone()));
        let (pending, _) = cache.pop_next_batch().pop().unwrap();
        cache.focus_playlist(None);
        assert!(!cache.finish(pending, uri.clone(), None, image()));
        assert!(cache.get(&uri).is_none());
        assert!(cache.pop_next_batch().is_empty());
    }

    #[test]
    fn cached_strip_upgrades_once_and_keeps_the_small_image_on_failure() {
        let image = || crate::platform::render_image_from_bgra(1, 1, vec![0; 4]).unwrap();
        for success in [false, true] {
            let mut cache = ThumbCache::default();
            let uri = super::MediaUri::Local("cached.jpg".into());
            cache.enqueue_window(vec![uri.clone()]);
            let (strip, _) = cache.pop_next_batch().pop().unwrap();
            let small = image();
            assert!(cache.finish(strip, uri.clone(), None, Some(small.clone())));
            cache.focus_playlist(Some(uri.clone()));
            let (upgrade, _) = cache.pop_next_batch().pop().unwrap();
            assert_eq!(cache.decode_edge(&uri), 240);
            assert_eq!(cache.playlist_image(&uri).unwrap().id, small.id);
            let larger = success.then(image);
            assert!(cache.finish(upgrade, uri.clone(), None, larger.clone()));
            assert_eq!(
                cache.playlist_image(&uri).unwrap().id,
                larger.unwrap_or(small).id
            );
            cache.focus_playlist(Some(uri.clone()));
            cache.enqueue_window(vec![uri.clone()]);
            assert!(cache.pop_next_batch().is_empty());
            cache.focus_playlist(None);
            cache.focus_playlist(Some(uri.clone()));
            cache.enqueue_window(vec![uri]);
            assert_eq!(cache.pop_next_batch().len(), 1);
            assert!(cache.pop_next_batch().is_empty());
        }
    }

    #[test]
    fn refocused_playlist_keeps_stale_jobs_in_the_worker_limit_until_retired() {
        let mut cache = ThumbCache::default();
        let uri = super::MediaUri::Local("preview.jpg".into());
        let other = super::MediaUri::Local("other.jpg".into());
        let image = || crate::platform::render_image_from_bgra(1, 1, vec![0; 4]);
        cache.focus_playlist(Some(uri.clone()));
        let (initial, _) = cache.pop_next_batch().pop().unwrap();
        assert!(cache.finish(initial, uri.clone(), None, image()));
        cache.focus_playlist(Some(other.clone()));
        cache.focus_playlist(Some(uri.clone()));
        cache.enqueue_window(photo_uris(&["a", "b", "c"]));
        let jobs = cache.pop_next_batch();
        assert_eq!(jobs.len(), MAX_THUMB_CONCURRENT);
        let (old, target) = &jobs[0];
        assert_eq!(target, &uri);
        cache.focus_playlist(Some(other));
        assert!(cache.pop_next_batch().is_empty());
        cache.focus_playlist(Some(uri.clone()));
        assert!(cache.pop_next_batch().is_empty());
        assert!(!cache.finish(*old, uri.clone(), None, image()));
        assert!(cache.playlist_image(&uri).is_none());
        let fresh = cache.pop_next_batch();
        assert_eq!(fresh.len(), 1);
        assert_eq!(fresh[0].1, uri);
        assert!(cache.finish(fresh[0].0, uri.clone(), None, image()));
        assert!(cache.playlist_image(&uri).is_some());
        assert!(!cache.playlist_loading(&uri));
    }

    #[test]
    fn playlist_photo_and_filmstrip_reject_replaced_pixels_together() {
        let path =
            std::env::temp_dir().join(format!("iris-playlist-version-{}.jpg", std::process::id()));
        std::fs::File::create_new(&path)
            .unwrap()
            .set_len(1)
            .unwrap();
        let first = super::FileVersion::read(&path).unwrap();
        std::fs::write(&path, b"new").unwrap();
        let second = super::FileVersion::read(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        assert_ne!(first, second);

        let uri = super::MediaUri::from(path);
        let mut cache = ThumbCache::default();
        let image = || crate::platform::render_image_from_bgra(1, 1, vec![0; 4]);
        cache.enqueue_window(vec![uri.clone()]);
        let (small, _) = cache.pop_next_batch().pop().unwrap();
        assert_eq!(cache.decode_edge(&uri), 160);
        cache.focus_playlist(Some(uri.clone()));
        assert!(cache.finish(small, uri.clone(), Some(first.clone()), image()));
        assert!(cache.get(&uri).is_some());
        let (preview, _) = cache.pop_next_batch().pop().unwrap();
        assert_eq!(cache.decode_edge(&uri), 240);
        assert!(cache.finish(preview, uri.clone(), Some(first.clone()), image()));
        assert!(cache.pop_next_batch().is_empty());
        cache.enqueue_window(Vec::new());
        cache.photo_opened(&uri, &second);
        assert!(cache.get(&uri).is_none());
        cache.enqueue_window(Vec::new());
        let (pending, _) = cache.pop_next_batch().pop().unwrap();
        assert_eq!(cache.decode_edge(&uri), 240);
        cache.photo_opened(&uri, &second);
        assert!(!cache.finish(pending, uri.clone(), Some(first), image()));
        let (retry, _) = cache.pop_next_batch().pop().unwrap();
        assert!(cache.finish(retry, uri.clone(), Some(second.clone()), image()));
        assert!(cache.get(&uri).is_some());

        // Replacing the file while the viewport stands still invalidates
        // the previous pixels, even when the new large preview fails.
        cache.enqueue_window(vec![uri.clone()]);
        cache.focus_playlist(None);
        cache.focus_playlist(Some(uri.clone()));
        let (check, _) = cache.pop_next_batch().pop().unwrap();
        assert!(cache.finish(check, uri.clone(), None, None));
        assert!(cache.get(&uri).is_none());
        let (strip, _) = cache.pop_next_batch().pop().unwrap();
        assert_eq!(cache.decode_edge(&uri), 160);
        assert!(cache.finish(strip, uri.clone(), None, image()));
        cache.focus_playlist(None);
        cache.photo_opened(&uri, &second);
        let (fresh, _) = cache.pop_next_batch().pop().unwrap();
        assert!(cache.finish(fresh, uri.clone(), Some(second), image()));
        assert!(cache.pop_next_batch().is_empty());
    }
}
