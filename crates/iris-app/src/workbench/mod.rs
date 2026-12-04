//! Headless workbench vertical slice (`crates/iris-app/src/workbench/`).
//!
//! Single authoritative owner of [`Settings`], [`PresetManager`], [`PresetRuntime`],
//! and [`Keymap`].

mod backup;
mod layout;
mod presets;
mod settings_ops;
mod shortcuts;

use std::path::PathBuf;

use iris_core::keymap::Keymap;
use iris_core::locale::{AppLocale, UiLocale};
use iris_core::preset::{DEFAULT_WINDOW_SIZE, PresetManager, PresetRuntime};
use iris_core::settings::{MAX_SPEED, MIN_SPEED, Settings, SettingsLoad};

pub use backup::BackupImportOutcome;
pub use layout::{
    BUILTIN_LAYOUT_TEMPLATES, LayoutTemplateInfo, LayoutZone, ShellLayoutStore,
    builtin_shell_layout, core_to_api_osd_anchor, merge_shell_layout, validate_shell_layout,
};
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
    /// UI language preference changed (`ActiveLocale` global and app menus update required).
    pub locale_changed: bool,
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
    /// Loads `Keymap`, `PresetManager`, `Settings`, and `ShellLayoutStore` from default user config
    /// paths and restores the active preset over the clean personal baseline.
    pub fn load() -> Self {
        let keymap = Keymap::load();
        let presets = PresetManager::load();
        let loaded_settings = Settings::load_checked();
        let layout = ShellLayoutStore::load();
        Self::from_loaded(
            loaded_settings,
            presets,
            keymap,
            layout,
            iris_core::settings::path(),
        )
    }

    /// Deterministic constructor using explicit backing paths.
    pub fn from_paths(settings_path: PathBuf, presets_path: PathBuf, keymap_path: PathBuf) -> Self {
        let keymap = Keymap::load_from(&keymap_path);
        let presets = PresetManager::load_from(&presets_path);
        let loaded_settings = Settings::load_from_checked(&settings_path);
        let layout_file = settings_path
            .parent()
            .map(|p| p.join("layout.json"))
            .unwrap_or_else(|| PathBuf::from("layout.json"));
        let layout = ShellLayoutStore::load_from(&layout_file);
        Self::from_loaded(
            loaded_settings,
            presets,
            keymap,
            layout,
            Some(settings_path),
        )
    }

    fn from_loaded(
        loaded_settings: SettingsLoad,
        presets: PresetManager,
        keymap: Keymap,
        layout: ShellLayoutStore,
        settings_path: Option<PathBuf>,
    ) -> Self {
        let (active_settings, preset_rt, deferred_plugin_commands) =
            PresetRuntime::restore_on_startup_checked(&presets, loaded_settings, settings_path);
        let workbench = WorkbenchController::new_with_layout(
            active_settings,
            presets,
            preset_rt,
            keymap,
            layout,
        );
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

/// Single authoritative owner of `Settings`, `PresetManager`, `PresetRuntime`,
/// `Keymap`, and `ShellLayoutStore`.
pub struct WorkbenchController {
    pub(crate) settings: Settings,
    pub(crate) presets: PresetManager,
    pub(crate) preset_rt: PresetRuntime,
    pub(crate) keymap: Keymap,
    pub(crate) layout: ShellLayoutStore,
    pub(crate) locale: UiLocale,
}

impl WorkbenchController {
    pub fn new(
        settings: Settings,
        presets: PresetManager,
        preset_rt: PresetRuntime,
        keymap: Keymap,
    ) -> Self {
        Self::new_with_layout(
            settings,
            presets,
            preset_rt,
            keymap,
            ShellLayoutStore::default(),
        )
    }

    pub fn new_with_layout(
        settings: Settings,
        presets: PresetManager,
        preset_rt: PresetRuntime,
        keymap: Keymap,
        layout: ShellLayoutStore,
    ) -> Self {
        Self {
            settings,
            presets,
            preset_rt,
            keymap,
            layout,
            locale: UiLocale::default(),
        }
    }

    pub fn ui_locale(&self, system_tag: Option<&str>) -> UiLocale {
        iris_core::locale::resolve_locale(self.settings.locale, system_tag)
    }

    pub fn set_locale(&mut self, locale: AppLocale) -> Option<WorkbenchDomainChanges> {
        if self.settings.locale == locale {
            return None;
        }
        self.settings.locale = locale;
        self.preset_rt.record_user_edit(&self.settings);
        Some(WorkbenchDomainChanges {
            changed: true,
            locale_changed: true,
            ..WorkbenchDomainChanges::empty()
        })
    }

    pub(crate) fn set_resolved_locale(&mut self, locale: UiLocale) {
        self.locale = locale;
        self.layout.set_locale(locale);
    }

    pub const fn resolved_locale(&self) -> UiLocale {
        self.locale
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

    pub fn layout_store(&self) -> &ShellLayoutStore {
        &self.layout
    }

    /// Returns config filenames whose disk copies failed to load/parse and are protected
    /// by Fail-Closed write blocking.
    pub fn write_blocked_configs(&self) -> Vec<&'static str> {
        let mut blocked = Vec::new();
        if self.preset_rt.is_settings_write_blocked() {
            blocked.push("settings.conf");
        }
        if self.presets.is_write_blocked() {
            blocked.push("presets.json");
        }
        if self.keymap.is_write_blocked() {
            blocked.push("keymap.json");
        }
        if self.layout.is_write_blocked() {
            blocked.push("layout.json");
        }
        blocked
    }

    /// Persists user-edited `volume`, `speed`, and optional windowed `(width, height)` into the
    /// clean personal baseline during graceful window shutdown.
    pub(crate) fn persist_shutdown_baseline(
        &mut self,
        volume: f64,
        speed: f64,
        window_size_to_save: Option<(f32, f32)>,
    ) {
        self.settings.volume = Some(volume.clamp(0., self.settings.max_volume()));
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
