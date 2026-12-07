//! Headless workbench vertical slice (`crates/iris-app/src/workbench/`).
//!
//! Single authoritative owner of [`Settings`] (with Fail-Closed write protection)
//! and [`Keymap`].

mod backup;
mod settings_ops;
mod shortcuts;
mod window_fit;

use std::path::PathBuf;

use iris_core::keymap::Keymap;
use iris_core::locale::{AppLocale, UiLocale};
use iris_core::settings::{DEFAULT_WINDOW_SIZE, MAX_SPEED, MIN_SPEED, Settings, SettingsLoad};

pub use backup::BackupImportOutcome;
pub use settings_ops::apply_appearance_reset_defaults;
pub use shortcuts::ShortcutRecordOutcome;
pub use window_fit::{
    FitWindowRect, MIN_WINDOW_SIZE, ResizeEdge, WindowFitAnchor, WorkRect,
    compute_fitted_window_rect, compute_sidebar_adjusted_window_rect, constrain_aspect_resize_rect,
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
    /// Keymap scheme or shortcut overrides changed (`ui::rebind_keys` required).
    pub keymap_changed: bool,
    /// UI language preference changed (`ActiveLocale` global and app menus update required).
    pub locale_changed: bool,
    /// Target native `always_on_top` window attribute when changed.
    pub always_on_top_changed: Option<bool>,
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
    }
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
}

impl StartupWorkbench {
    /// Loads `Keymap` and `Settings` from default user config paths with Fail-Closed protection.
    pub fn load() -> Self {
        let keymap = Keymap::load();
        let loaded_settings = Settings::load_checked();
        let settings_path = iris_core::settings::path();
        Self {
            workbench: WorkbenchController::from_loaded(loaded_settings, keymap, settings_path),
        }
    }

    /// Deterministic constructor using explicit backing paths.
    pub fn from_paths(settings_path: PathBuf, keymap_path: PathBuf) -> Self {
        let keymap = Keymap::load_from(&keymap_path);
        let loaded_settings = Settings::load_from_checked(&settings_path);
        Self {
            workbench: WorkbenchController::from_loaded(
                loaded_settings,
                keymap,
                Some(settings_path),
            ),
        }
    }

    pub fn settings(&self) -> &Settings {
        self.workbench.settings()
    }

    pub fn keymap(&self) -> &Keymap {
        self.workbench.keymap()
    }

    pub fn initial_window_state(&self) -> InitialWindowState {
        initial_window_state(self.workbench.settings())
    }

    pub fn initial_window_size(&self) -> (f32, f32) {
        initial_window_size(self.workbench.settings())
    }
}

/// Single authoritative owner of `Settings` and `Keymap`.
pub struct WorkbenchController {
    pub(crate) settings: Settings,
    pub(crate) settings_path: Option<PathBuf>,
    pub(crate) settings_write_blocked: bool,
    pub(crate) keymap: Keymap,
    pub(crate) locale: UiLocale,
}

impl WorkbenchController {
    /// In-memory workbench controller (no disk writes to user config directories).
    pub fn new(settings: Settings, keymap: Keymap) -> Self {
        Self {
            settings,
            settings_path: None,
            settings_write_blocked: false,
            keymap,
            locale: UiLocale::default(),
        }
    }

    pub(crate) fn from_loaded(
        loaded: SettingsLoad,
        keymap: Keymap,
        settings_path: Option<PathBuf>,
    ) -> Self {
        Self {
            settings: loaded.settings,
            settings_path,
            settings_write_blocked: loaded.write_blocked,
            keymap,
            locale: UiLocale::default(),
        }
    }

    pub(crate) fn save_settings(&self) {
        if self.settings_write_blocked {
            return;
        }
        if let Some(ref path) = self.settings_path
            && let Err(e) = self.settings.save_to(path)
        {
            log::error!("saving settings to {} failed: {e}", path.display());
        }
    }

    pub fn is_settings_write_blocked(&self) -> bool {
        self.settings_write_blocked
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
        if self.settings_write_blocked {
            blocked.push("settings.conf");
        }
        if self.keymap.is_write_blocked() {
            blocked.push("keymap.json");
        }
        blocked
    }

    /// Persists user-edited `volume`, `speed`, and optional window geometry/mode into
    /// `settings.conf` during graceful window shutdown.
    pub(crate) fn persist_shutdown_baseline(
        &mut self,
        volume: f64,
        speed: f64,
        window_state_to_save: Option<WindowStateSnapshot>,
    ) {
        self.settings.volume = Some(volume.clamp(0., self.settings.max_volume()));
        if self.settings.remember_speed {
            self.settings.speed = Some(speed.clamp(MIN_SPEED, MAX_SPEED));
        }
        if self.settings.remember_window_size
            && let Some(snap) = window_state_to_save
        {
            if let Some((w, h)) = snap.normal_size
                && w.is_finite()
                && h.is_finite()
                && w >= 480.
                && h >= 300.
            {
                self.settings.window_width = Some(w);
                self.settings.window_height = Some(h);
            }
            if let Some((x, y)) = snap.normal_origin
                && x.is_finite()
                && y.is_finite()
            {
                self.settings.window_x = Some(x);
                self.settings.window_y = Some(y);
            }
            self.settings.window_fullscreen = snap.fullscreen;
            self.settings.window_maximized = !snap.fullscreen && snap.maximized;
        }
        self.save_settings();
    }
}

#[cfg(test)]
mod tests;
