//! Headless workbench vertical slice (`crates/iris-app/src/workbench/`).
//!
//! Single authoritative owner of [`Settings`] (with `1B+` clean-baseline protection),
//! [`PresetManager`], [`PresetRuntime`], and [`Keymap`].

mod backup;
mod presets;
mod settings_ops;
mod shortcuts;
mod window_fit;

use std::path::PathBuf;

use iris_core::bookmarks::LocationStore;
use iris_core::keymap::Keymap;
use iris_core::locale::{AppLocale, UiLocale};
use iris_core::preset::{
    PresetLayout, PresetManager, PresetRuntime, PresetTransition, is_plugin_preset_id,
};
use iris_core::settings::{
    DEFAULT_WINDOW_SIZE, MAX_SPEED, MIN_SPEED, Settings, SettingsLoad, WindowFrame,
};

pub use backup::BackupImportOutcome;
pub use presets::{PresetDeleteStep, PresetSaveStep, PresetSwitchStep};
pub use settings_ops::{
    BOTTOM_DRAWER_HEIGHT_RATIO, BOTTOM_DRAWER_MIN_H, BOTTOM_DRAWER_TOP_CLEARANCE,
    COMPACT_SIDEBAR_WINDOW_H, MIN_DOCKED_SIDEBAR_WINDOW_W, MIN_SIDE_DRAWER_WINDOW_W,
    NARROW_SIDEBAR_LAYOUT_W, PORTRAIT_ASPECT_RATIO, SIDE_DRAWER_MAX_W, SidebarLayoutMode,
    SidebarWidthParams, apply_appearance_reset_defaults, compute_auto_sidebar_width,
    compute_bottom_drawer_height, compute_side_drawer_width, max_sidebar_width,
    resolve_responsive_sidebar_width, resolve_sidebar_layout_mode, sidebar_compact_height_at,
    sidebar_floats_at, sidebar_is_narrow_at,
};
pub use shortcuts::ShortcutRecordOutcome;
pub use window_fit::{
    FIT_ASPECT_DEADBAND, FitWindowRect, MIN_WINDOW_SIZE, ResizeEdge, WindowFitAnchor, WorkRect,
    aspect_within_deadband, compute_fitted_window_rect, compute_sidebar_adjusted_window_rect,
    constrain_aspect_resize_rect, effective_video_display_size, fit_video_viewport_size,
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
    /// Keymap scheme or shortcut overrides changed (`ui::rebind_keys` required).
    pub keymap_changed: bool,
    /// UI language preference changed (`ActiveLocale` global and app menus update required).
    pub locale_changed: bool,
    /// Target native `always_on_top` window attribute when changed.
    pub always_on_top_changed: Option<bool>,
    /// Target logical window size `(width, height)` requested by a preset switch.
    pub window_resize: Option<(f32, f32)>,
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
        if other.always_on_top_changed.is_some() {
            self.always_on_top_changed = other.always_on_top_changed;
        }
        if other.window_resize.is_some() {
            self.window_resize = other.window_resize;
        }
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

/// Computes the initial window logical `(width, height)` from restored startup `settings`.
pub fn initial_window_size(settings: &Settings) -> (f32, f32) {
    initial_window_state(settings).size
}

/// Pre-window startup workbench bundle loaded before opening `PluginHost` and the GPUI window.
pub struct StartupWorkbench {
    pub(crate) workbench: WorkbenchController,
    /// Populated when startup recovery or a sibling's restore cannot safely
    /// reload the shared locations file.
    pub(crate) blocked_locations: Option<LocationStore>,
}

impl StartupWorkbench {
    /// Loads `Keymap`, `Settings`, and `PresetManager` from default user config paths
    /// with Fail-Closed protection.
    pub fn load() -> Self {
        let settings_path = iris_core::settings::path();
        if let (Some(settings), Some(keymap), Some(presets)) = (
            settings_path.as_ref(),
            iris_core::keymap::keymap_path(),
            iris_core::preset::presets_path(),
        ) {
            return Self::from_paths_with_presets(settings.clone(), keymap, presets);
        }
        let keymap = Keymap::load();
        let loaded_settings = Settings::load_checked();
        let presets = PresetManager::load();
        Self {
            blocked_locations: None,
            workbench: WorkbenchController::from_loaded(
                loaded_settings,
                keymap,
                presets,
                settings_path,
            ),
        }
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
        // Resolve a previous process's undo record before loading any store,
        // applying startup presets, or starting plugin and catalog services.
        let recovery = backup::recover_before_load(&settings_path, &keymap_path, &presets_path);
        let mut keymap = Keymap::load_from(&keymap_path);
        let mut loaded_settings = Settings::load_from_checked(&settings_path);
        let mut presets = PresetManager::load_from(&presets_path);
        let blocked_locations = recovery.err().map(|err| {
            log::error!(
                "profile recovery incomplete, blocking configuration writes: {:?}",
                err.kind()
            );
            // A partially installed setting must not disable privacy or
            // trigger a startup action from a different version of presets.
            loaded_settings.settings.privacy_mode = true;
            loaded_settings.settings.active_preset = "default".into();
            loaded_settings.write_blocked = true;
            keymap.block_writes();
            presets.block_writes();
            let mut locations =
                LocationStore::load_from(&settings_path.with_file_name("locations.json"));
            locations.block_writes();
            locations
        });
        Self {
            blocked_locations,
            workbench: WorkbenchController::from_loaded(
                loaded_settings,
                keymap,
                presets,
                Some(settings_path),
            ),
        }
    }

    pub fn settings(&self) -> &Settings {
        self.workbench.settings()
    }

    pub(crate) fn into_workbench(self, locations: &mut LocationStore) -> WorkbenchController {
        if let Some(blocked) = self.blocked_locations {
            *locations = blocked;
        }
        self.workbench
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

    pub fn initial_window_size(&self) -> (f32, f32) {
        self.initial_window_state().size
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
        let preset_rt = PresetRuntime::new(settings.clone(), None, false);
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
        let mut settings = loaded.settings;
        // Only new() explicitly requests an in-memory workbench. A live
        // profile without a resolvable destination cannot report a saved edit.
        let blocked = loaded.write_blocked || settings_path.is_none();
        let mut preset_rt = PresetRuntime::new(settings.clone(), settings_path.clone(), blocked);
        let mut pending_startup_preset = None;
        let mut startup_preset_transition = None;
        let mut pending_startup_open_source = None;
        let wanted = settings.active_preset.trim().to_owned();
        if wanted.is_empty() || wanted == "default" {
            settings.active_preset = "default".into();
        } else if is_plugin_preset_id(&wanted) {
            pending_startup_preset = Some(wanted);
        } else if let Some(preset) = presets.get(&wanted).cloned() {
            let initial_layout = PresetLayout {
                window_size: settings.window_width.zip(settings.window_height),
                speed: settings.speed.unwrap_or(1.0),
                ..PresetLayout::default()
            };
            let tr = preset_rt.apply_startup_preset(&preset, &mut settings, initial_layout);
            pending_startup_open_source = tr.open_source.clone();
            startup_preset_transition = Some(tr);
        } else if !presets.is_write_blocked() {
            if wanted == "minimal" {
                // Retired built-in `minimal` preset: frameless is now an independent window toggle.
                // Preserve the user's frameless frame without keeping a dangling preset ID.
                settings.active_preset = "default".into();
                settings.window_frame = WindowFrame::Frameless;
                preset_rt = PresetRuntime::new(settings.clone(), settings_path, blocked);
            } else {
                settings.active_preset = "default".into();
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

    pub(crate) fn save_settings(&mut self) {
        self.preset_rt.record_user_edit(&self.settings);
    }

    pub(crate) fn save_settings_with_forced_plugin(&mut self, plugin_id: &str) {
        self.preset_rt
            .record_user_edit_with_forced(&self.settings, Some(plugin_id));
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

    pub fn pending_startup_preset(&self) -> Option<&str> {
        self.pending_startup_preset.as_deref()
    }

    pub fn ui_locale(&self, system_tag: Option<&str>) -> UiLocale {
        iris_core::locale::resolve_locale(self.settings.locale, system_tag)
    }

    pub fn set_locale(&mut self, locale: AppLocale) -> Option<WorkbenchDomainChanges> {
        if self.settings.locale == locale {
            return None;
        }
        self.settings.locale = locale;
        self.save_settings();
        Some(WorkbenchDomainChanges {
            changed: true,
            locale_changed: true,
            ..WorkbenchDomainChanges::empty()
        })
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

    pub fn keymap(&self) -> &Keymap {
        &self.keymap
    }

    /// Returns config filenames whose disk copies failed to load/parse and are protected
    /// by Fail-Closed write blocking.
    pub fn write_blocked_configs(&self) -> Vec<&'static str> {
        let mut blocked = Vec::new();
        if self.is_settings_write_blocked() {
            blocked.push("settings.conf");
        }
        if self.keymap.is_write_blocked() {
            blocked.push("keymap.json");
        }
        if self.presets.is_write_blocked() {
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
        settings.always_on_top = false;
        settings.window_fullscreen = false;
        settings.window_maximized = false;
        StartupWorkbench {
            blocked_locations: None,
            workbench: Self {
                settings,
                presets: self.presets.clone(),
                preset_rt: self.preset_rt.clone(),
                pending_startup_preset: None,
                startup_preset_transition: None,
                pending_startup_open_source: None,
                keymap: self.keymap.clone(),
                locale: self.locale,
            },
        }
    }

    /// Applies a sibling window's [`WorkbenchSyncSnapshot`] in memory without writing
    /// to disk, preserving window-local layout/geometry/pin/volume/speed state.
    pub fn apply_sync_snapshot(&mut self, snap: &WorkbenchSyncSnapshot) -> WorkbenchDomainChanges {
        let mut merged = snap.active_settings.clone();
        merged.directory_open = self.settings.directory_open;
        merged.always_on_top = self.settings.always_on_top;
        merged.window_width = self.settings.window_width;
        merged.window_height = self.settings.window_height;
        merged.window_x = self.settings.window_x;
        merged.window_y = self.settings.window_y;
        merged.window_maximized = self.settings.window_maximized;
        merged.window_fullscreen = self.settings.window_fullscreen;
        merged.volume = self.settings.volume;
        merged.speed = self.settings.speed;

        let pending = self.settings_save_pending();
        let blocked = self.is_settings_write_blocked();
        self.preset_rt
            .sync_external_runtime(&snap.preset_rt, &merged);

        let mut changes = WorkbenchDomainChanges::empty();
        changes.changed =
            pending != self.settings_save_pending() || blocked != self.is_settings_write_blocked();
        if self.settings.theme_id != merged.theme_id
            || self.settings.ui_size != merged.ui_size
            || self.settings.ui_font != merged.ui_font
            || self.settings.mono_font != merged.mono_font
        {
            changes.theme_changed = true;
            changes.layout_changed = true;
            changes.changed = true;
        }
        if self.settings.window_frame != merged.window_frame
            || self.settings.dock_style != merged.dock_style
            || self.settings.fit_window_to_video != merged.fit_window_to_video
            || self.settings.directory_side != merged.directory_side
            || self.settings.directory_width != merged.directory_width
            || self.settings.directory_width_auto != merged.directory_width_auto
            || self.settings.sidebar_row_density != merged.sidebar_row_density
            || self.settings.osd_anchor != merged.osd_anchor
            || self.settings.photo_filmstrip != merged.photo_filmstrip
        {
            changes.layout_changed = true;
            changes.changed = true;
        }
        if self.settings.locale != merged.locale {
            changes.locale_changed = true;
            changes.changed = true;
        }
        if self.settings != merged {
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
            let blocked = self.presets.is_write_blocked();
            self.presets = snap.presets.clone();
            if blocked {
                self.presets.block_writes();
            }
            changes.changed = true;
        }
        changes
    }

    /// Persists user-edited `volume`, `speed`, and optional window geometry/mode into
    /// `settings.conf` during graceful window shutdown without letting window-local
    /// toggles (`always_on_top`, `directory_open`) clobber peer windows' saved settings.
    pub(crate) fn persist_shutdown_baseline(
        &mut self,
        volume: f64,
        speed: f64,
        window_state_to_save: Option<WindowStateSnapshot>,
    ) {
        let clamped_vol = volume.clamp(0., self.settings.max_volume());
        let save_speed = (self.settings.remember_speed && !self.preset_rt.owns_speed())
            .then(|| speed.clamp(MIN_SPEED, MAX_SPEED));
        let remember_win = self.settings.remember_window_size;
        let owns_win_size = self.preset_rt.owns_window_size();

        let apply_fields = |s: &mut Settings| {
            s.volume = Some(clamped_vol);
            if let Some(sp) = save_speed {
                s.speed = Some(sp);
            }
            if remember_win && let Some(snap) = window_state_to_save {
                if !owns_win_size
                    && let Some((w, h)) = snap.normal_size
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
