//! Headless workbench vertical slice (`crates/iris-app/src/workbench/`).
//!
//! Single authoritative owner of [`Settings`] (with `1B+` clean-baseline protection),
//! [`PresetManager`], [`PresetRuntime`], and [`Keymap`].

mod backup;
mod presets;
mod settings_ops;
mod shortcuts;
mod window_fit;

use std::io;
use std::path::{Path, PathBuf};

use iris_core::bookmarks::LocationStore;
use iris_core::keymap::Keymap;
use iris_core::locale::{AppLocale, UiLocale};
use iris_core::portable_import::PortableProfileFile;
use iris_core::preset::{
    PresetLayout, PresetManager, PresetRuntime, PresetTransition, is_plugin_preset_id,
};
use iris_core::settings::{AlwaysOnTopMode, DEFAULT_WINDOW_SIZE, Settings, SettingsLoad};
use iris_core::write_guard::WriteBlock;

pub use backup::BackupImportOutcome;
pub use iris_core::preset::PersistMode;
pub use presets::{PresetDeleteStep, PresetSwitchStep};
pub use settings_ops::{
    BOTTOM_DRAWER_HEIGHT_RATIO, BOTTOM_DRAWER_MIN_H, BOTTOM_DRAWER_TOP_CLEARANCE,
    COMPACT_SIDEBAR_WINDOW_H, MIN_DOCKED_SIDEBAR_WINDOW_W, MIN_SIDE_DRAWER_WINDOW_W,
    NARROW_SIDEBAR_LAYOUT_W, PORTRAIT_ASPECT_RATIO, SIDE_DRAWER_MAX_W, SidebarLayoutMode,
    SidebarWidthParams, apply_appearance_reset_defaults, compute_auto_sidebar_width,
    compute_bottom_drawer_height, compute_side_drawer_width, max_sidebar_width,
    resolve_responsive_sidebar_width, resolve_sidebar_layout_mode, sidebar_compact_height_at,
    sidebar_is_narrow_at,
};
pub use shortcuts::{ShortcutRecordMode, ShortcutRecordOutcome};
pub use window_fit::{
    FIT_ASPECT_DEADBAND, FitWindowRect, MIN_WINDOW_SIZE, ResizeEdge, WindowFitAnchor, WorkRect,
    aspect_within_deadband, compute_fitted_window_rect, constrain_aspect_resize_rect,
    effective_video_display_size, fit_video_viewport_size,
};

/// Domain change summary emitted by workbench settings and keymap commands.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct WorkbenchDomainChanges {
    /// Any workbench setting or keymap state changed (UI should repaint).
    pub changed: bool,
    /// Theme ID, UI font scale, custom fonts, or plugin theme overrides changed (`ThemeTokens` global update).
    pub theme_changed: bool,
    /// Viewport-affecting layout or chrome preference changed (`sync_viewport_effects` required).
    pub layout_changed: bool,
    /// The scheme, overrides or availability of a bound preset changed (rebind keys).
    pub keymap_changed: bool,
    /// UI language preference changed (`ActiveLocale` global and app menus update required).
    pub locale_changed: bool,
    /// Target native `always_on_top` window attribute when changed.
    pub always_on_top_changed: Option<bool>,
    /// Target logical window size `(width, height)` requested by a preset switch.
    pub window_resize: Option<(f32, f32)>,
    /// A high-frequency remembered setting updated `baseline` in memory and needs a
    /// debounced disk flush (`WorkbenchController::flush_deferred_save`).
    pub deferred_save: bool,
}

impl WorkbenchDomainChanges {
    pub const fn empty() -> Self {
        Self {
            changed: false,
            theme_changed: false,
            layout_changed: false,
            keymap_changed: false,
            locale_changed: false,
            always_on_top_changed: None,
            window_resize: None,
            deferred_save: false,
        }
    }

    pub const fn changed() -> Self {
        Self {
            changed: true,
            ..Self::empty()
        }
    }

    pub const fn layout() -> Self {
        Self {
            changed: true,
            layout_changed: true,
            ..Self::empty()
        }
    }

    pub const fn theme() -> Self {
        Self {
            changed: true,
            theme_changed: true,
            layout_changed: true,
            ..Self::empty()
        }
    }

    pub const fn keymap() -> Self {
        Self {
            changed: true,
            keymap_changed: true,
            ..Self::empty()
        }
    }

    pub fn merge(&mut self, other: Self) {
        self.changed |= other.changed;
        self.theme_changed |= other.theme_changed;
        self.layout_changed |= other.layout_changed;
        self.keymap_changed |= other.keymap_changed;
        self.locale_changed |= other.locale_changed;
        self.always_on_top_changed = other.always_on_top_changed.or(self.always_on_top_changed);
        self.window_resize = other.window_resize.or(self.window_resize);
        self.deferred_save |= other.deferred_save;
    }
}

/// Snapshot of shared workbench preferences broadcast between open windows when
/// a user edits global settings, keymaps, or presets.
#[derive(Clone, Debug)]
pub struct WorkbenchSyncSnapshot {
    pub active_settings: Settings,
    pub preset_rt: PresetRuntime,
    pub keymap: Keymap,
    pub presets: PresetManager,
    pub(crate) blocked_locations_path: Option<PathBuf>,
}

/// Snapshot of the host window's normal geometry and presentation mode captured for shutdown persistence.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct WindowStateSnapshot {
    pub normal_origin: Option<(f32, f32)>,
    pub normal_size: Option<(f32, f32)>,
    pub maximized: bool,
    pub fullscreen: bool,
}

/// Startup presentation mode for the initial host window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InitialWindowMode {
    Windowed,
    Maximized,
    Fullscreen,
}

/// Resolved startup geometry and presentation mode derived from persisted [`Settings`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct InitialWindowState {
    pub origin: Option<(f32, f32)>,
    pub size: (f32, f32),
    pub mode: InitialWindowMode,
}

/// Resolves the initial window origin, logical size, and presentation mode from restored `settings`.
pub fn initial_window_state(settings: &Settings) -> InitialWindowState {
    if !settings.remember_window_size {
        return InitialWindowState {
            origin: None,
            size: DEFAULT_WINDOW_SIZE,
            mode: InitialWindowMode::Windowed,
        };
    }
    let size = (
        settings
            .window_width
            .filter(|w| w.is_finite())
            .unwrap_or(DEFAULT_WINDOW_SIZE.0)
            .clamp(480., 7680.),
        settings
            .window_height
            .filter(|h| h.is_finite())
            .unwrap_or(DEFAULT_WINDOW_SIZE.1)
            .clamp(300., 4320.),
    );
    let origin = match (settings.window_x, settings.window_y) {
        (Some(x), Some(y)) if x.is_finite() && y.is_finite() => {
            Some((x.clamp(-16384., 16384.), y.clamp(-16384., 16384.)))
        }
        _ => None,
    };
    let mode = if settings.window_fullscreen {
        InitialWindowMode::Fullscreen
    } else if settings.window_maximized {
        InitialWindowMode::Maximized
    } else {
        InitialWindowMode::Windowed
    };
    InitialWindowState { origin, size, mode }
}

/// Pre-window startup workbench bundle loaded before opening `PluginHost` and the GPUI window.
pub struct StartupWorkbench {
    pub(crate) workbench: WorkbenchController,
    /// Loaded under the same restore lock as settings, keymap and presets.
    /// Secondary windows may instead inherit their sibling's write block.
    pub(crate) locations: Option<LocationStore>,
}

impl StartupWorkbench {
    /// A failed recovery must stop cold startup before enabling plugins, applying
    /// key bindings, or triggering any other effect of an uncommitted profile.
    pub fn load() -> io::Result<Self> {
        if let Some(settings) = iris_core::settings::path() {
            let keymap = iris_core::keymap::keymap_path().ok_or(io::ErrorKind::InvalidInput)?;
            let presets = iris_core::preset::presets_path().ok_or(io::ErrorKind::InvalidInput)?;
            return Self::load_from_paths(settings, keymap, presets);
        }
        let keymap = Keymap::load();
        let loaded_settings = Settings::load_checked();
        let presets = PresetManager::load();
        Ok(Self {
            locations: None,
            workbench: WorkbenchController::from_loaded(loaded_settings, keymap, presets, None),
        })
    }

    /// Deterministic constructor using explicit backing paths (`presets.json` co-located
    /// beside `settings_path`).
    pub fn from_paths(settings_path: PathBuf, keymap_path: PathBuf) -> Self {
        let presets_path = settings_path
            .parent()
            .map_or_else(|| PathBuf::from("presets.json"), |p| p.join("presets.json"));
        Self::from_paths_with_presets(settings_path, keymap_path, presets_path)
    }

    /// Deterministic constructor with explicit backing paths for all three config files.
    pub fn from_paths_with_presets(
        settings_path: PathBuf,
        keymap_path: PathBuf,
        presets_path: PathBuf,
    ) -> Self {
        Self::load_from_paths(settings_path, keymap_path, presets_path).unwrap_or_else(|err| {
            // Keep explicit-path headless consumers inert without opening any
            // unverified section (even if it is a symlink or special file).
            log::error!("profile recovery failed: {:?}", err.kind());
            let settings = Settings {
                privacy_mode: true,
                auto_update: iris_core::settings::AutoUpdateMode::Off,
                ..Settings::default()
            };
            let mut workbench = WorkbenchController::new(settings, Keymap::default());
            workbench.preset_rt.block_settings_writes();
            workbench.keymap.block_writes();
            workbench.presets.block_writes();
            let mut locations = LocationStore::default();
            locations.block_writes();
            Self {
                workbench,
                locations: Some(locations),
            }
        })
    }

    fn load_from_paths(
        settings_path: PathBuf,
        keymap_path: PathBuf,
        presets_path: PathBuf,
    ) -> io::Result<Self> {
        if settings_path.file_name().is_none() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        // A first launch should not create a profile just to read defaults.
        let parent = settings_path.parent().filter(|p| !p.as_os_str().is_empty());
        let missing = parent.map(|p| p.try_exists()).transpose()? == Some(false);
        let _guard = if missing {
            None
        } else {
            backup::recover_before_load(&settings_path, &keymap_path, &presets_path)?
        };
        let keymap = Keymap::load_from(&keymap_path);
        let loaded_settings = Settings::load_from_checked(&settings_path);
        let presets = PresetManager::load_from(&presets_path);
        let locations = LocationStore::load_from(&settings_path.with_file_name("locations.json"));
        // Another process may have created the profile between unguarded reads.
        if missing && parent.map(|p| p.try_exists()).transpose()? == Some(true) {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        Ok(Self {
            locations: Some(locations),
            workbench: WorkbenchController::from_loaded(
                loaded_settings,
                keymap,
                presets,
                Some(settings_path),
            ),
        })
    }

    pub fn settings(&self) -> &Settings {
        self.workbench.settings()
    }

    pub(crate) fn into_parts(self) -> (WorkbenchController, LocationStore) {
        (
            self.workbench,
            self.locations.unwrap_or_else(LocationStore::load),
        )
    }

    pub fn keymap(&self) -> &Keymap {
        self.workbench.keymap()
    }

    pub fn initial_window_state(&self) -> InitialWindowState {
        let mut st = initial_window_state(self.workbench.settings());
        if let Some((w, h)) = self
            .workbench
            .startup_preset_transition
            .as_ref()
            .and_then(|t| t.window_size)
        {
            st.size = (w.clamp(480., 7680.), h.clamp(300., 4320.));
        }
        st
    }
}

/// Single authoritative owner of `Settings`, `PresetManager`, `PresetRuntime`, and `Keymap`.
pub struct WorkbenchController {
    pub(crate) settings: Settings,
    pub(crate) presets: PresetManager,
    pub(crate) preset_rt: PresetRuntime,
    /// Deferred `"plugin:<pid>:<id>"` preset persisted in `settings.conf` awaiting plugin ready.
    pub(crate) pending_startup_preset: Option<String>,
    /// Transition emitted by a built-in/custom preset replayed during cold startup.
    pub(crate) startup_preset_transition: Option<PresetTransition>,
    /// Optional `(plugin_id, source_id)` deferred from a cold-startup custom preset until plugins initialize.
    pub(crate) pending_startup_open_source: Option<(String, String)>,
    pub(crate) keymap: Keymap,
    pub(crate) locale: UiLocale,
}

impl WorkbenchController {
    /// In-memory workbench controller (no disk writes to user config directories).
    pub fn new(settings: Settings, keymap: Keymap) -> Self {
        let preset_rt = PresetRuntime::new(settings.clone(), None, WriteBlock::None);
        Self {
            settings,
            presets: PresetManager::in_memory(),
            preset_rt,
            pending_startup_preset: None,
            startup_preset_transition: None,
            pending_startup_open_source: None,
            keymap,
            locale: UiLocale::default(),
        }
    }

    pub(crate) fn from_loaded(
        loaded: SettingsLoad,
        keymap: Keymap,
        presets: PresetManager,
        settings_path: Option<PathBuf>,
    ) -> Self {
        // Only new() explicitly requests an in-memory workbench. A live
        // profile without a resolvable destination cannot report a saved edit.
        let write_block = if settings_path.is_none() {
            match loaded.write_block() {
                WriteBlock::RestoreConflict => WriteBlock::RestoreConflict,
                WriteBlock::None | WriteBlock::LoadError => WriteBlock::LoadError,
            }
        } else {
            loaded.write_block()
        };
        let mut settings = loaded.settings;
        // Keep the original selection until the next save can reconcile a missing preset.
        let mut preset_rt = PresetRuntime::new(settings.clone(), settings_path, write_block);
        let wanted = settings.active_preset.trim();
        let mut pending_startup_preset = None;
        let mut startup_preset_transition = None;
        let mut pending_startup_open_source = None;
        if is_plugin_preset_id(wanted) {
            pending_startup_preset = Some(wanted.to_owned());
        } else if let Some(preset) = presets.get(wanted).or_else(|| {
            if wanted.is_empty() || !presets.is_write_blocked() {
                presets.get("default")
            } else {
                None
            }
        }) {
            let initial_layout = PresetLayout {
                window_size: settings.window_width.zip(settings.window_height),
                speed: settings.speed.unwrap_or(1.0),
                ..PresetLayout::default()
            };
            let mut tr = preset_rt.apply_startup_preset(preset, &mut settings, initial_layout);
            if preset.id != "default" {
                pending_startup_open_source = tr.open_source.take();
                startup_preset_transition = Some(tr);
            }
        }
        Self {
            settings,
            presets,
            preset_rt,
            pending_startup_preset,
            startup_preset_transition,
            pending_startup_open_source,
            keymap,
            locale: UiLocale::default(),
        }
    }

    /// Assign precomputed values to the effective settings and the personal baseline.
    /// In particular, compute toggles and relative adjustments once in the initiating window.
    pub(crate) fn commit_settings_edit(
        &mut self,
        mode: PersistMode,
        assign: impl Fn(&mut Settings),
    ) -> WorkbenchDomainChanges {
        let changed = self
            .preset_rt
            .record_user_edit(&mut self.settings, mode, assign);
        WorkbenchDomainChanges {
            changed,
            deferred_save: changed && mode == PersistMode::Deferred && self.has_deferred_save(),
            ..WorkbenchDomainChanges::empty()
        }
    }

    /// Returns `true` when deferred high-frequency edits await a debounced disk flush.
    pub fn has_deferred_save(&self) -> bool {
        self.preset_rt.has_deferred_save()
    }

    /// Flushes pending deferred baseline edits to `settings.conf`.
    pub fn flush_deferred_save(&mut self) -> bool {
        self.preset_rt.flush_deferred_save()
    }

    pub fn is_settings_write_blocked(&self) -> bool {
        self.preset_rt.is_settings_write_blocked()
    }

    pub fn settings_save_pending(&self) -> bool {
        self.preset_rt.settings_save_pending()
    }

    pub fn retry_settings_save(&mut self) -> bool {
        self.preset_rt.retry_settings_save()
    }

    pub fn is_presets_write_blocked(&self) -> bool {
        self.presets.is_write_blocked()
    }

    pub fn presets(&self) -> &PresetManager {
        &self.presets
    }

    pub fn is_preset_modified(&self) -> bool {
        self.preset_rt.is_modified(&self.settings)
    }

    pub fn baseline_settings(&self) -> &Settings {
        self.preset_rt.baseline()
    }

    /// Compare a pending restore with the last successful save, excluding live preset overrides.
    pub fn saved_settings(&self) -> &std::sync::Arc<Settings> {
        self.preset_rt.saved_baseline()
    }

    pub fn pending_startup_preset(&self) -> Option<&str> {
        self.pending_startup_preset.as_deref()
    }

    pub fn ui_locale(&self, system_tag: Option<&str>) -> UiLocale {
        iris_core::locale::resolve_locale(self.settings.locale, system_tag)
    }

    pub fn set_locale(&mut self, locale: AppLocale) -> Option<WorkbenchDomainChanges> {
        self.commit_field_opt(
            |s| &mut s.locale,
            locale,
            WorkbenchDomainChanges {
                changed: true,
                locale_changed: true,
                ..WorkbenchDomainChanges::empty()
            },
        )
    }

    pub(crate) fn set_resolved_locale(&mut self, locale: UiLocale) {
        self.locale = locale;
    }

    pub const fn resolved_locale(&self) -> UiLocale {
        self.locale
    }

    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    /// Returns `true` when the active workspace preset explicitly owns window dimensions
    /// (e.g. Compact 640×360), so open-window sizing yields to the preset.
    pub fn preset_owns_window_size(&self) -> bool {
        self.preset_rt.owns_window_size()
    }

    pub fn keymap(&self) -> &Keymap {
        &self.keymap
    }

    /// Returns config filenames whose disk copies failed to load/parse and are protected
    /// by Fail-Closed write blocking.
    pub fn write_blocked_configs(&self) -> Vec<&'static str> {
        self.blocked_profile_sections(iris_core::backup::BackupSelection::all())
    }

    fn blocked_profile_sections(
        &self,
        selection: iris_core::backup::BackupSelection,
    ) -> Vec<&'static str> {
        let mut blocked = Vec::new();
        if selection.settings && self.is_settings_write_blocked() {
            blocked.push("settings.conf");
        }
        if selection.keymap && self.keymap.is_write_blocked() {
            blocked.push("keymap.json");
        }
        if selection.presets && self.presets.is_write_blocked() {
            blocked.push("presets.json");
        }
        blocked
    }

    /// The runtime carries the personal baseline and write status. Receiving
    /// windows apply this snapshot without saving it again.
    pub fn export_sync_snapshot(&self) -> WorkbenchSyncSnapshot {
        WorkbenchSyncSnapshot {
            active_settings: self.settings.clone(),
            preset_rt: self.preset_rt.clone(),
            keymap: self.keymap.clone(),
            presets: self.presets.clone(),
            blocked_locations_path: None,
        }
    }

    /// Clones this workbench state into a [`StartupWorkbench`] for a newly spawned
    /// secondary window, preserving Fail-Closed write-block flags while ensuring the
    /// new window starts windowed and unpinned without mutating the shared baseline.
    pub fn clone_for_secondary_window(&self) -> StartupWorkbench {
        let mut settings = self.settings.clone();
        settings.always_on_top_mode = AlwaysOnTopMode::Never;
        settings.window_fullscreen = false;
        settings.window_maximized = false;
        let preset_rt = self.preset_rt.for_secondary_window(&settings);
        StartupWorkbench {
            locations: None,
            workbench: Self {
                settings,
                presets: self.presets.clone(),
                preset_rt,
                pending_startup_preset: None,
                startup_preset_transition: None,
                pending_startup_open_source: None,
                keymap: self.keymap.clone(),
                locale: self.locale,
            },
        }
    }

    fn clear_pending_preset(&mut self) {
        self.pending_startup_preset = None;
        self.pending_startup_open_source = None;
        self.startup_preset_transition = None;
    }

    fn adopt_imported_settings(&mut self, settings: Settings) -> WorkbenchDomainChanges {
        self.clear_pending_preset();
        let previous = std::mem::replace(&mut self.settings, settings);
        WorkbenchDomainChanges {
            locale_changed: previous.locale != self.settings.locale,
            always_on_top_changed: (previous.always_on_top_mode
                != self.settings.always_on_top_mode)
                .then_some(self.settings.always_on_top_mode.should_pin(false)),
            ..WorkbenchDomainChanges::theme()
        }
    }

    /// Reloads whichever workbench config files (`settings.conf`, `keymap.json`,
    /// `presets.json`) were copied into `dir` during portable profile inheritance.
    pub(crate) fn reload_imported_files(
        &mut self,
        dir: &Path,
        copied_files: &[PortableProfileFile],
    ) -> (WorkbenchDomainChanges, bool, bool) {
        let mut changes = WorkbenchDomainChanges::empty();
        let mut settings_changed = false;
        let mut presets_changed = false;

        if copied_files.contains(&PortableProfileFile::Settings) {
            let path = self
                .preset_rt
                .settings_path()
                .map(Path::to_owned)
                .unwrap_or_else(|| dir.join(PortableProfileFile::Settings.file_name()));
            let loaded = Settings::load_from_checked(&path);
            if loaded.is_write_blocked() {
                self.preset_rt
                    .merge_settings_write_guard(&loaded.write_guard);
                changes.changed = true;
            } else {
                changes = self.adopt_imported_settings(loaded.settings);
                self.preset_rt =
                    PresetRuntime::new(self.settings.clone(), Some(path), WriteBlock::None);
                settings_changed = true;
            }
        }

        if copied_files.contains(&PortableProfileFile::Keymap) {
            let path = self
                .keymap
                .persistence_path()
                .unwrap_or_else(|| dir.join(PortableProfileFile::Keymap.file_name()));
            self.keymap = Keymap::load_from(&path);
            changes.changed = true;
            changes.keymap_changed = true;
        }

        if copied_files.contains(&PortableProfileFile::Presets) {
            let path = self
                .presets
                .persistence_path()
                .unwrap_or_else(|| dir.join(PortableProfileFile::Presets.file_name()));
            self.replace_presets(PresetManager::load_from(&path));
            presets_changed = true;
            changes.changed = true;
        }

        (changes, settings_changed, presets_changed)
    }

    /// Applies a sibling window's [`WorkbenchSyncSnapshot`] in memory without writing
    /// to disk, updating shared global preferences (including remembered playback/photo
    /// baselines for newly opened windows and relaunches) while preserving window-local
    /// layout, geometry, and pin state.
    pub fn apply_sync_snapshot(&mut self, snap: &WorkbenchSyncSnapshot) -> WorkbenchDomainChanges {
        let mut merged = snap.active_settings.clone();
        merged.directory_open = self.settings.directory_open;
        merged.always_on_top_mode = self.settings.always_on_top_mode;
        merged.window_width = self.settings.window_width;
        merged.window_height = self.settings.window_height;
        merged.window_x = self.settings.window_x;
        merged.window_y = self.settings.window_y;
        merged.window_maximized = self.settings.window_maximized;
        merged.window_fullscreen = self.settings.window_fullscreen;

        let pending = self.settings_save_pending();
        let blocked = self.is_settings_write_blocked();
        self.preset_rt
            .sync_external_runtime(&snap.preset_rt, &merged);

        let mut changes = WorkbenchDomainChanges::empty();
        changes.changed =
            pending != self.settings_save_pending() || blocked != self.is_settings_write_blocked();
        changes.theme_changed = self.settings.theme_id != merged.theme_id
            || self.settings.ui_size != merged.ui_size
            || self.settings.ui_font != merged.ui_font
            || self.settings.mono_font != merged.mono_font;
        changes.layout_changed = changes.theme_changed
            || self.settings.window_frame != merged.window_frame
            || self.settings.dock_style != merged.dock_style
            || self.settings.timeline_visibility != merged.timeline_visibility
            || self.settings.timeline_curve != merged.timeline_curve
            || self.settings.fullscreen_clock != merged.fullscreen_clock
            || self.settings.dock_precision_controls != merged.dock_precision_controls
            || self.settings.fit_window_to_video != merged.fit_window_to_video
            || self.settings.music_fit_window != merged.music_fit_window
            || self.settings.directory_side != merged.directory_side
            || self.settings.directory_width != merged.directory_width
            || self.settings.directory_width_auto != merged.directory_width_auto
            || self.settings.sidebar_row_density != merged.sidebar_row_density
            || self.settings.windowed_edge_hover_sidebar != merged.windowed_edge_hover_sidebar
            || self.settings.osd_anchor != merged.osd_anchor
            || self.settings.photo_filmstrip != merged.photo_filmstrip;
        changes.locale_changed = self.settings.locale != merged.locale;
        if self.settings != merged {
            if self.settings.active_preset != merged.active_preset {
                self.clear_pending_preset();
            }
            self.settings = merged;
            changes.changed = true;
        }
        if self.keymap != snap.keymap {
            let blocked = self.keymap.is_write_blocked();
            self.keymap = snap.keymap.clone();
            if blocked {
                self.keymap.block_writes();
            }
            changes.keymap_changed = true;
            changes.changed = true;
        }
        if self.presets.list() != snap.presets.list() {
            // Preset-only imports keep saved bindings. When their target appears or
            // disappears, the foreground window must reclaim or release those keys.
            changes.keymap_changed = changes.keymap_changed
                || self
                    .keymap
                    .dynamic_targets()
                    .filter_map(|target| target.strip_prefix("preset:"))
                    .any(|id| self.presets.get(id).is_some() != snap.presets.get(id).is_some());
            let blocked = self.presets.is_write_blocked();
            self.replace_presets(snap.presets.clone());
            if blocked {
                self.presets.block_writes();
            }
            changes.changed = true;
        }
        changes
    }

    /// Persists disabling `plugin_id` into `settings.conf` under strict Fail-Closed guarantees
    /// for Safe Mode recovery. Returns `Err` and rolls back in-memory state if `settings.conf`
    /// is write-blocked or cannot be saved, never claiming the plugin was disabled.
    pub fn safe_mode_disable_plugin(&mut self, plugin_id: &str) -> Result<(), String> {
        if !iris_api::is_valid_id(plugin_id) {
            return Err(self
                .locale
                .pick("无效的插件标识符", "Invalid plugin identifier")
                .to_owned());
        }
        if self.is_settings_write_blocked() {
            return Err(self
                .locale
                .pick(
                    "settings.conf 处于只读保护状态，无法持久化禁用插件",
                    "settings.conf is write-protected; cannot persist disabled plugin",
                )
                .to_owned());
        }
        let prev_settings = self.settings.clone();
        let prev_rt = self.preset_rt.clone();
        self.preset_rt
            .set_plugin_disabled(&mut self.settings, plugin_id, true);
        if self.settings_save_pending() {
            let _ = self.retry_settings_save();
        }
        if self.is_settings_write_blocked() || self.settings_save_pending() {
            let blocked_now = self.is_settings_write_blocked();
            self.settings = prev_settings;
            self.preset_rt = prev_rt;
            if blocked_now {
                self.preset_rt.block_settings_writes();
            }
            return Err(self
                .locale
                .pick(
                    "写入 settings.conf 失败，未标记该插件为已禁用",
                    "Failed to save settings.conf; plugin was not marked disabled",
                )
                .to_owned());
        }
        Ok(())
    }

    /// Persists optional window geometry/mode and flushes any pending deferred baseline
    /// edits into `settings.conf` during graceful window shutdown without letting
    /// window-local toggles (`always_on_top`, `directory_open`) or live playback state
    /// clobber peer windows' remembered settings.
    pub(crate) fn persist_shutdown_baseline(
        &mut self,
        window_state_to_save: Option<WindowStateSnapshot>,
    ) {
        let remember_win = self.settings.remember_window_size;
        let remembered_size = window_state_to_save
            .and_then(|snap| snap.normal_size)
            .filter(|&size| self.preset_rt.can_remember_window_size(size));

        let apply_fields = |s: &mut Settings| {
            if remember_win && let Some(snap) = window_state_to_save {
                if let Some((w, h)) = remembered_size
                    && w.is_finite()
                    && h.is_finite()
                    && w >= 480.
                    && h >= 300.
                {
                    s.window_width = Some(w);
                    s.window_height = Some(h);
                }
                if let Some((x, y)) = snap.normal_origin
                    && x.is_finite()
                    && y.is_finite()
                {
                    s.window_x = Some(x);
                    s.window_y = Some(y);
                }
                s.window_fullscreen = snap.fullscreen;
                s.window_maximized = !snap.fullscreen && snap.maximized;
            }
        };

        apply_fields(&mut self.settings);
        self.preset_rt.commit_shutdown_fields(apply_fields);
    }
}

#[cfg(test)]
mod tests;
