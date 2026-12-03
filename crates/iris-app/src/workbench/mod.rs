//! Headless workbench vertical slice (`crates/iris-app/src/workbench/`).
//!
//! Single authoritative owner of [`Settings`], [`PresetManager`], [`PresetRuntime`],
//! and [`Keymap`].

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

/// Domain change summary emitted by workbench settings, preset, and keymap commands.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct WorkbenchDomainChanges {
    /// Any workbench setting, preset, or keymap state changed (UI should repaint).
    pub changed: bool,
    /// Theme ID, UI font scale, or plugin theme/chrome overrides changed (`ThemeTokens` global update).
    pub theme_changed: bool,
    /// Viewport-affecting layout or chrome preference changed (`sync_viewport_effects` required).
    pub layout_changed: bool,
    /// Keymap scheme or shortcut overrides changed (`ui::rebind_keys` required).
    pub keymap_changed: bool,
    /// Target native `always_on_top` window attribute when changed.
    pub always_on_top_changed: Option<bool>,
    /// Target window logical dimensions `(width, height)` requested by a preset switch.
    pub window_resize: Option<(f32, f32)>,
}

impl WorkbenchDomainChanges {
    pub const fn empty() -> Self {
        Self {
            changed: false,
            theme_changed: false,
            layout_changed: false,
            keymap_changed: false,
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
        Self::from_loaded(presets, keymap, iris_core::settings::path())
    }

    /// Deterministic constructor using explicit backing paths.
    pub fn from_paths(settings_path: PathBuf, presets_path: PathBuf, keymap_path: PathBuf) -> Self {
        let keymap = Keymap::load_from(&keymap_path);
        let presets = PresetManager::load_from(&presets_path);
        Self::from_loaded(presets, keymap, Some(settings_path))
    }

    fn from_loaded(presets: PresetManager, keymap: Keymap, settings_path: Option<PathBuf>) -> Self {
        // An unreadable `settings.conf` runs on defaults with no backing path, so
        // the runtime never writes those defaults over the user's file.
        let (loaded_settings, settings_path) = match settings_path {
            Some(path) => match Settings::try_load_from(&path) {
                Ok(loaded) => (loaded, Some(path)),
                Err(e) => {
                    log::warn!(
                        "reading settings from {} failed ({e}); keeping file intact and blocking writes",
                        path.display()
                    );
                    (Settings::default(), None)
                }
            },
            None => (Settings::default(), None),
        };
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
    pub(crate) fn persist_shutdown_baseline(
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
