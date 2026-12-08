//! Semantic appearance, chrome style, playback, subtitle/audio, and view settings
//! mutations on [`super::WorkbenchController`].

use iris_core::library::{SortBy, SortOrder};
use iris_core::settings::{
    AutoUpdateMode, ChromeStylePreference, DEFAULT_DIRECTORY_WIDTH, DEFAULT_SUB_SCALE,
    DEFAULT_UI_FONT_SCALE, FitWindowToVideoPreference, Hwdec, MAX_DIRECTORY_WIDTH,
    MAX_FULLSCREEN_HIDE_MS, MAX_SUB_SCALE, MAX_UI_FONT_SCALE, MIN_DIRECTORY_WIDTH,
    MIN_FULLSCREEN_HIDE_MS, MIN_SUB_SCALE, MIN_UI_FONT_SCALE, MouseAction, OnEof, OsdAnchor,
    PhotoDefault, Settings, Side, SideButtonsMode, SubLang, VideoWheel, WheelAction,
};

use super::{WorkbenchController, WorkbenchDomainChanges};

/// Matches `field!(ui_font/mono_font: opt_text max 128)` byte limit in `settings.conf`.
const MAX_FONT_NAME_BYTES: usize = 128;

fn sanitize_font_name(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len().min(MAX_FONT_NAME_BYTES));
    let mut started = false;
    for ch in raw.chars() {
        if ch.is_control() || (!started && ch.is_whitespace()) {
            continue;
        }
        started = true;
        if out.len() + ch.len_utf8() > MAX_FONT_NAME_BYTES {
            break;
        }
        out.push(ch);
    }
    let trimmed_len = out.trim_end().len();
    out.truncate(trimmed_len);
    out
}

/// Resets appearance and chrome fields on `settings` back to the safe built-in Graphite defaults.
pub fn apply_appearance_reset_defaults(settings: &mut Settings) {
    settings.theme_id = "graphite".into();
    settings.chrome_style = ChromeStylePreference::Auto;
    settings.fit_window_to_video = FitWindowToVideoPreference::Auto;
    settings.osd_anchor = OsdAnchor::TopCenter;
    settings.always_on_top = false;
    settings.ui_font_scale = DEFAULT_UI_FONT_SCALE;
    settings.ui_font.clear();
    settings.mono_font.clear();
}

impl WorkbenchController {
    pub(crate) fn set_theme_id(&mut self, theme_id: &str) -> WorkbenchDomainChanges {
        let clean = theme_id.trim();
        let next = if clean.is_empty() { "graphite" } else { clean };
        self.settings.theme_id = next.to_owned();
        self.save_settings();
        WorkbenchDomainChanges::theme()
    }

    /// Updates persisted `settings.chrome_style` cleanly with no destructive side effects.
    pub fn set_chrome_style(&mut self, pref: ChromeStylePreference) -> WorkbenchDomainChanges {
        if self.settings.chrome_style == pref {
            return WorkbenchDomainChanges::empty();
        }
        self.settings.chrome_style = pref;
        self.save_settings();
        WorkbenchDomainChanges::layout()
    }

    /// Updates persisted `settings.fit_window_to_video` cleanly.
    pub fn set_fit_window_to_video(
        &mut self,
        pref: FitWindowToVideoPreference,
    ) -> WorkbenchDomainChanges {
        if self.settings.fit_window_to_video == pref {
            return WorkbenchDomainChanges::empty();
        }
        self.settings.fit_window_to_video = pref;
        self.save_settings();
        WorkbenchDomainChanges::layout()
    }

    /// Resets all appearance fields (`theme_id`, `chrome_style`, `osd_anchor`, `always_on_top`,
    /// `ui_font_scale`, `ui_font`, `mono_font`) back to Graphite defaults, resets `active_preset`
    /// to `"default"`, and persists `settings.conf`.
    pub fn reset_appearance(&mut self) -> WorkbenchDomainChanges {
        self.finish_appearance_reset(None)
    }

    pub fn step_ui_font_scale(&mut self, delta: f32) -> WorkbenchDomainChanges {
        self.settings.ui_font_scale = (((self.settings.ui_font_scale + delta) * 100.).round()
            / 100.)
            .clamp(MIN_UI_FONT_SCALE, MAX_UI_FONT_SCALE);
        self.save_settings();
        WorkbenchDomainChanges::theme()
    }

    pub fn reset_ui_font_scale(&mut self) -> WorkbenchDomainChanges {
        self.settings.ui_font_scale = DEFAULT_UI_FONT_SCALE;
        self.save_settings();
        WorkbenchDomainChanges::theme()
    }

    pub fn set_directory_side(&mut self, side: Side) -> Option<WorkbenchDomainChanges> {
        if self.settings.directory_side == side {
            return None;
        }
        self.settings.directory_side = side;
        self.save_settings();
        Some(WorkbenchDomainChanges::layout())
    }

    pub fn step_directory_width(&mut self, delta: f32) -> WorkbenchDomainChanges {
        self.settings.directory_width =
            (self.settings.directory_width + delta).clamp(MIN_DIRECTORY_WIDTH, MAX_DIRECTORY_WIDTH);
        self.save_settings();
        WorkbenchDomainChanges::layout()
    }

    pub fn reset_directory_width(&mut self) -> WorkbenchDomainChanges {
        self.settings.directory_width = DEFAULT_DIRECTORY_WIDTH;
        self.save_settings();
        WorkbenchDomainChanges::layout()
    }

    /// Updates `directory_width` interactively during drag without disk I/O; call
    /// [`Self::commit_directory_width`] on pointer release.
    pub fn drag_sidebar_width(
        &mut self,
        pointer_x: f32,
        viewport_w: f32,
        start_x: f32,
        start_w: f32,
    ) -> WorkbenchDomainChanges {
        let dx = pointer_x - start_x;
        let signed = if self.settings.directory_side == Side::Left {
            dx
        } else {
            -dx
        };
        let max = if viewport_w > 0. {
            (viewport_w * 0.45).clamp(MIN_DIRECTORY_WIDTH, MAX_DIRECTORY_WIDTH)
        } else {
            MAX_DIRECTORY_WIDTH
        };
        self.settings.directory_width = (start_w + signed).clamp(MIN_DIRECTORY_WIDTH, max);
        WorkbenchDomainChanges::layout()
    }

    pub fn commit_directory_width(&mut self) -> WorkbenchDomainChanges {
        self.save_settings();
        WorkbenchDomainChanges::layout()
    }

    pub fn toggle_docked_directory(&mut self) -> (bool, WorkbenchDomainChanges) {
        self.settings.directory_open = !self.settings.directory_open;
        self.save_settings();
        (
            self.settings.directory_open,
            WorkbenchDomainChanges::layout(),
        )
    }

    pub fn ensure_docked_directory_open(&mut self) -> Option<WorkbenchDomainChanges> {
        self.set_docked_directory_open(true)
    }

    pub fn set_docked_directory_open(&mut self, open: bool) -> Option<WorkbenchDomainChanges> {
        if self.settings.directory_open == open {
            return None;
        }
        self.settings.directory_open = open;
        self.save_settings();
        Some(WorkbenchDomainChanges::layout())
    }

    pub fn set_remember_window_size(&mut self, remember: bool) -> WorkbenchDomainChanges {
        if self.settings.remember_window_size == remember {
            return WorkbenchDomainChanges::empty();
        }
        self.settings.remember_window_size = remember;
        self.save_settings();
        WorkbenchDomainChanges::changed()
    }

    pub fn toggle_remember_window_size(&mut self) -> WorkbenchDomainChanges {
        self.set_remember_window_size(!self.settings.remember_window_size)
    }

    pub(crate) fn set_auto_update_mode(
        &mut self,
        mode: AutoUpdateMode,
    ) -> Option<WorkbenchDomainChanges> {
        if self.settings.auto_update == mode {
            return None;
        }
        self.settings.auto_update = mode;
        self.save_settings();
        Some(WorkbenchDomainChanges::changed())
    }

    pub fn toggle_always_on_top(&mut self) -> (bool, WorkbenchDomainChanges) {
        let next = !self.settings.always_on_top;
        let changes = self
            .set_always_on_top(next)
            .unwrap_or_else(WorkbenchDomainChanges::empty);
        (next, changes)
    }

    pub fn set_always_on_top(&mut self, pinned: bool) -> Option<WorkbenchDomainChanges> {
        if self.settings.always_on_top == pinned {
            return None;
        }
        self.settings.always_on_top = pinned;
        self.save_settings();
        Some(WorkbenchDomainChanges {
            changed: true,
            always_on_top_changed: Some(pinned),
            ..WorkbenchDomainChanges::empty()
        })
    }

    pub fn set_osd_anchor(&mut self, anchor: OsdAnchor) -> WorkbenchDomainChanges {
        self.settings.osd_anchor = anchor;
        self.save_settings();
        WorkbenchDomainChanges::layout()
    }

    pub(crate) fn set_on_eof(&mut self, val: OnEof) -> WorkbenchDomainChanges {
        self.settings.on_eof = val;
        self.save_settings();
        WorkbenchDomainChanges::changed()
    }

    pub fn set_seek_step(&mut self, secs: f64) -> WorkbenchDomainChanges {
        self.settings.seek_step = secs.clamp(1.0, 60.0);
        self.save_settings();
        WorkbenchDomainChanges::changed()
    }

    pub fn toggle_single_click_pause(&mut self) -> WorkbenchDomainChanges {
        self.settings.single_click_pause = !self.settings.single_click_pause;
        self.save_settings();
        WorkbenchDomainChanges::changed()
    }

    pub(crate) fn set_hwdec(&mut self, val: Hwdec) -> WorkbenchDomainChanges {
        self.settings.hwdec = val;
        self.save_settings();
        WorkbenchDomainChanges::changed()
    }

    pub fn toggle_resume_playback(&mut self) -> WorkbenchDomainChanges {
        self.settings.resume_playback = !self.settings.resume_playback;
        self.save_settings();
        WorkbenchDomainChanges::changed()
    }

    pub fn toggle_remember_speed(&mut self) -> WorkbenchDomainChanges {
        self.settings.remember_speed = !self.settings.remember_speed;
        self.save_settings();
        WorkbenchDomainChanges::changed()
    }

    pub fn toggle_screenshot_subs(&mut self) -> WorkbenchDomainChanges {
        self.settings.screenshot_subs = !self.settings.screenshot_subs;
        self.save_settings();
        WorkbenchDomainChanges::changed()
    }

    pub(crate) fn set_sub_lang(&mut self, val: SubLang) -> WorkbenchDomainChanges {
        self.settings.sub_lang = val;
        self.save_settings();
        WorkbenchDomainChanges::changed()
    }

    pub(crate) fn step_sub_scale(&mut self, delta: f64) -> (f64, WorkbenchDomainChanges) {
        let scale = (((self.settings.sub_scale + delta) * 100.).round() / 100.)
            .clamp(MIN_SUB_SCALE, MAX_SUB_SCALE);
        self.settings.sub_scale = scale;
        self.save_settings();
        (scale, WorkbenchDomainChanges::changed())
    }

    pub(crate) fn reset_sub_scale(&mut self) -> (f64, WorkbenchDomainChanges) {
        self.settings.sub_scale = DEFAULT_SUB_SCALE;
        self.save_settings();
        (DEFAULT_SUB_SCALE, WorkbenchDomainChanges::changed())
    }

    pub fn set_video_wheel(&mut self, val: VideoWheel) -> WorkbenchDomainChanges {
        self.settings.video_wheel = val;
        self.save_settings();
        WorkbenchDomainChanges::changed()
    }

    pub fn set_ctrl_wheel(&mut self, val: WheelAction) -> WorkbenchDomainChanges {
        self.settings.ctrl_wheel = val;
        self.save_settings();
        WorkbenchDomainChanges::changed()
    }

    pub fn set_shift_wheel(&mut self, val: WheelAction) -> WorkbenchDomainChanges {
        self.settings.shift_wheel = val;
        self.save_settings();
        WorkbenchDomainChanges::changed()
    }

    pub fn set_middle_click(&mut self, val: MouseAction) -> WorkbenchDomainChanges {
        self.settings.middle_click = val;
        self.save_settings();
        WorkbenchDomainChanges::changed()
    }

    pub fn set_video_double_click(&mut self, val: MouseAction) -> WorkbenchDomainChanges {
        self.settings.video_double_click = val;
        self.save_settings();
        WorkbenchDomainChanges::changed()
    }

    pub fn set_side_buttons(&mut self, val: SideButtonsMode) -> WorkbenchDomainChanges {
        self.settings.side_buttons = val;
        self.save_settings();
        WorkbenchDomainChanges::changed()
    }

    pub fn set_ui_font(&mut self, font: &str) -> WorkbenchDomainChanges {
        self.settings.ui_font = sanitize_font_name(font);
        self.save_settings();
        WorkbenchDomainChanges::theme()
    }

    pub fn set_mono_font(&mut self, font: &str) -> WorkbenchDomainChanges {
        self.settings.mono_font = sanitize_font_name(font);
        self.save_settings();
        WorkbenchDomainChanges::theme()
    }

    pub(crate) fn set_audio_device(&mut self, dev_name: String) -> WorkbenchDomainChanges {
        self.settings.audio_device = dev_name;
        self.save_settings();
        WorkbenchDomainChanges::changed()
    }

    pub fn set_fullscreen_hide_ms(&mut self, ms: u64) -> WorkbenchDomainChanges {
        self.settings.fullscreen_hide_ms = ms.clamp(MIN_FULLSCREEN_HIDE_MS, MAX_FULLSCREEN_HIDE_MS);
        self.save_settings();
        WorkbenchDomainChanges::changed()
    }

    pub fn set_photo_default(&mut self, val: PhotoDefault) -> WorkbenchDomainChanges {
        self.settings.photo_default = val;
        self.save_settings();
        WorkbenchDomainChanges::changed()
    }

    pub fn set_photo_double_click_actual(&mut self, val: bool) -> WorkbenchDomainChanges {
        self.settings.photo_double_click_actual = val;
        self.save_settings();
        WorkbenchDomainChanges::changed()
    }

    pub fn toggle_photo_filmstrip(&mut self) -> (bool, WorkbenchDomainChanges) {
        self.settings.photo_filmstrip = !self.settings.photo_filmstrip;
        self.save_settings();
        (
            self.settings.photo_filmstrip,
            WorkbenchDomainChanges::layout(),
        )
    }

    pub(crate) fn set_sort_preference(
        &mut self,
        sort_by: SortBy,
        sort_order: SortOrder,
    ) -> WorkbenchDomainChanges {
        self.settings.sort_by = sort_by;
        self.settings.sort_order = sort_order;
        self.save_settings();
        WorkbenchDomainChanges::layout()
    }

    pub(crate) fn set_plugin_enabled_preference(&mut self, id: &str, enabled: bool) {
        let changed = if enabled {
            let before = self.settings.disabled_plugins.len();
            self.settings.disabled_plugins.retain(|d| d != id);
            self.settings.disabled_plugins.len() != before
        } else if !self.settings.disabled_plugins.iter().any(|d| d == id) {
            self.settings.disabled_plugins.push(id.to_owned());
            true
        } else {
            false
        };
        if changed {
            self.save_settings_with_forced_plugin(id);
        }
    }

    /// Clears a plugin's disabled entry and falls back if that plugin owned `theme_id`.
    /// When the active preset owned `theme_id`, avoids clobbering `baseline.theme_id`.
    pub(crate) fn on_plugin_uninstalled(&mut self, id: &str) -> WorkbenchDomainChanges {
        self.set_plugin_enabled_preference(id, true);
        if self.settings.theme_id == format!("plugin:{id}") {
            if self.preset_rt.owns_theme(&self.settings) {
                let fallback = self.preset_rt.baseline().theme_id.clone();
                let target = if fallback == format!("plugin:{id}") {
                    "graphite".to_owned()
                } else {
                    fallback
                };
                self.preset_rt
                    .fallback_rejected_theme(&mut self.settings, &target);
            } else {
                self.settings.theme_id = "graphite".into();
                self.save_settings();
            }
            return WorkbenchDomainChanges::theme();
        }
        WorkbenchDomainChanges::changed()
    }

    /// Ensures `settings.theme_id` falls back if its backing `plugin:<id>` is missing.
    /// Preserves `baseline.theme_id` when the missing theme came from an active preset overlay.
    pub(crate) fn ensure_valid_plugin_theme(&mut self, has_plugin: impl Fn(&str) -> bool) -> bool {
        if let Some(pid) = self.settings.theme_id.strip_prefix("plugin:")
            && !has_plugin(pid)
        {
            if self.preset_rt.owns_theme(&self.settings) {
                let base_theme = self.preset_rt.baseline().theme_id.clone();
                let base_valid = base_theme.strip_prefix("plugin:").is_none_or(&has_plugin);
                let target = if base_valid {
                    base_theme
                } else {
                    "graphite".to_owned()
                };
                self.preset_rt
                    .fallback_rejected_theme(&mut self.settings, &target);
            } else {
                self.settings.theme_id = "graphite".into();
                self.save_settings();
            }
            return true;
        }
        false
    }
}
