//! Headless workbench vertical slice (`crates/iris-app/src/workbench/`).
//!
//! Single authoritative owner of [`Settings`], [`PresetManager`], [`PresetRuntime`],
//! and [`Keymap`]. Intentionally free of window-visibility flags and UI region names
//! (`DirtyRegions` mapping belongs exclusively to `crates/iris/src/ui/views.rs`).

mod presets;
mod settings_ops;
mod shortcuts;

use std::path::PathBuf;

use iris_core::keymap::Keymap;
use iris_core::preset::{DEFAULT_WINDOW_SIZE, PresetManager, PresetRuntime};
use iris_core::settings::{MAX_SPEED, MIN_SPEED, Settings};

pub use presets::{
    PresetDeleteStep, PresetSaveStep, PresetSwitchStep, apply_appearance_reset_defaults,
};
pub use shortcuts::ShortcutRecordOutcome;

/// Pure domain change summary emitted by workbench settings, preset, and keymap commands.
///
/// Contains zero window-visibility assumptions and zero UI region identifiers;
/// `crates/iris/src/ui/views.rs` maps this onto `DirtyRegions` using live `UiVisibility`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct WorkbenchDomainChanges {
    /// Theme ID, UI font scale, or plugin theme/chrome overrides changed (`ThemeTokens` global update).
    pub theme_changed: bool,
    /// Settings values rendered inside `SettingsPanel` changed.
    pub settings_changed: bool,
    /// Root layout geometry changed (`directory_open`, `directory_side`, `directory_width`, `floating_dock`).
    pub root_layout_changed: bool,
    /// Sidebar layout, mode, or sort order changed.
    pub sidebar_changed: bool,
    /// Control bar density, floating mode, hidden buttons, or `on_eof` loop state changed.
    pub dock_changed: bool,
    /// Titlebar metadata visibility, pinned badge, or active preset pill changed.
    pub titlebar_changed: bool,
    /// Viewport-affecting preference changed (e.g. `photo_filmstrip`).
    pub viewport_changed: bool,
    /// Keymap scheme or shortcut overrides changed (`ui::rebind_keys` required).
    pub keymap_changed: bool,
    /// Target native `always_on_top` window attribute when changed.
    pub always_on_top_changed: Option<bool>,
    /// Target window logical dimensions `(width, height)` requested by a preset switch.
    pub window_resize: Option<(f32, f32)>,
}

impl WorkbenchDomainChanges {
    pub const fn settings_only() -> Self {
        Self {
            settings_changed: true,
            ..Self::empty()
        }
    }

    pub const fn empty() -> Self {
        Self {
            theme_changed: false,
            settings_changed: false,
            root_layout_changed: false,
            sidebar_changed: false,
            dock_changed: false,
            titlebar_changed: false,
            viewport_changed: false,
            keymap_changed: false,
            always_on_top_changed: None,
            window_resize: None,
        }
    }

    pub fn merge(&mut self, other: Self) {
        self.theme_changed |= other.theme_changed;
        self.settings_changed |= other.settings_changed;
        self.root_layout_changed |= other.root_layout_changed;
        self.sidebar_changed |= other.sidebar_changed;
        self.dock_changed |= other.dock_changed;
        self.titlebar_changed |= other.titlebar_changed;
        self.viewport_changed |= other.viewport_changed;
        self.keymap_changed |= other.keymap_changed;
        if other.always_on_top_changed.is_some() {
            self.always_on_top_changed = other.always_on_top_changed;
        }
        if other.window_resize.is_some() {
            self.window_resize = other.window_resize;
        }
    }
}

/// Computes the initial window logical `(width, height)` from restored startup `settings`.
pub fn initial_window_size(settings: &Settings) -> (f32, f32) {
    let use_saved_size = settings.remember_window_size || settings.active_preset != "default";
    if use_saved_size {
        (
            settings
                .window_width
                .unwrap_or(DEFAULT_WINDOW_SIZE.0)
                .clamp(480., 7680.),
            settings
                .window_height
                .unwrap_or(DEFAULT_WINDOW_SIZE.1)
                .clamp(300., 4320.),
        )
    } else {
        DEFAULT_WINDOW_SIZE
    }
}

/// Pre-window startup workbench bundle loaded before opening `PluginHost` and the GPUI window.
pub struct StartupWorkbench {
    pub(crate) workbench: WorkbenchController,
    pub(crate) deferred_plugin_commands: Vec<(String, String)>,
}

impl StartupWorkbench {
    /// Loads `Keymap`, `PresetManager`, and `Settings` from default user config paths
    /// and restores the active preset over the clean personal baseline.
    pub fn load() -> Self {
        let keymap = Keymap::load();
        let presets = PresetManager::load();
        let loaded_settings = Settings::load();
        Self::from_loaded(
            loaded_settings,
            presets,
            keymap,
            iris_core::settings::path(),
        )
    }

    /// Deterministic constructor using explicit backing paths.
    pub fn from_paths(settings_path: PathBuf, presets_path: PathBuf, keymap_path: PathBuf) -> Self {
        let keymap = Keymap::load_from(&keymap_path);
        let presets = PresetManager::load_from(&presets_path);
        let loaded_settings = Settings::load_from(&settings_path);
        Self::from_loaded(loaded_settings, presets, keymap, Some(settings_path))
    }

    fn from_loaded(
        loaded_settings: Settings,
        presets: PresetManager,
        keymap: Keymap,
        settings_path: Option<PathBuf>,
    ) -> Self {
        let (active_settings, preset_rt, deferred_plugin_commands) =
            PresetRuntime::restore_on_startup_with_path(&presets, loaded_settings, settings_path);
        let workbench = WorkbenchController::new(active_settings, presets, preset_rt, keymap);
        Self {
            workbench,
            deferred_plugin_commands,
        }
    }

    pub fn settings(&self) -> &Settings {
        self.workbench.settings()
    }

    pub fn keymap(&self) -> &Keymap {
        self.workbench.keymap()
    }

    pub fn initial_window_size(&self) -> (f32, f32) {
        initial_window_size(self.workbench.settings())
    }
}

/// Single authoritative owner of `Settings`, `PresetManager`, `PresetRuntime`, and `Keymap`.
pub struct WorkbenchController {
    pub(crate) settings: Settings,
    pub(crate) presets: PresetManager,
    pub(crate) preset_rt: PresetRuntime,
    pub(crate) keymap: Keymap,
}

impl WorkbenchController {
    pub fn new(
        settings: Settings,
        presets: PresetManager,
        preset_rt: PresetRuntime,
        keymap: Keymap,
    ) -> Self {
        Self {
            settings,
            presets,
            preset_rt,
            keymap,
        }
    }

    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    pub fn baseline_settings(&self) -> &Settings {
        self.preset_rt.baseline()
    }

    pub fn presets(&self) -> &PresetManager {
        &self.presets
    }

    pub fn is_preset_modified(&self) -> bool {
        self.preset_rt.is_modified(&self.settings)
    }

    pub fn keymap(&self) -> &Keymap {
        &self.keymap
    }

    /// Persists user-edited `volume`, `speed`, and optional windowed `(width, height)` into the
    /// clean personal baseline during graceful window shutdown.
    pub fn persist_shutdown_baseline(
        &mut self,
        volume: f64,
        speed: f64,
        window_size_to_save: Option<(f32, f32)>,
    ) {
        self.settings.volume = Some(volume.clamp(0., 100.));
        if self.settings.remember_speed {
            self.settings.speed = Some(speed.clamp(MIN_SPEED, MAX_SPEED));
        }
        if self.settings.remember_window_size
            && let Some((w, h)) = window_size_to_save
        {
            self.settings.window_width = Some(w);
            self.settings.window_height = Some(h);
        }
        self.preset_rt.record_user_edit(&self.settings);
    }
}

#[cfg(test)]
mod tests;
