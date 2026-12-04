//! Semantic appearance, layout, playback, subtitle/audio, and view settings
//! mutations on [`super::WorkbenchController`].

use iris_api::{
    BarPlacement, ControlDisplayStyle, HostControlId, LayoutItem, ShellLayoutSpec, SidebarTabId,
    TimelineStyle,
};
use iris_core::library::{SortBy, SortOrder};
use iris_core::settings::{
    AutoUpdateMode, DEFAULT_DIRECTORY_WIDTH, DEFAULT_LAYOUT_TEMPLATE, DEFAULT_SUB_SCALE,
    DEFAULT_UI_FONT_SCALE, Hwdec, MAX_DIRECTORY_WIDTH, MAX_FULLSCREEN_HIDE_MS, MAX_SUB_SCALE,
    MAX_UI_FONT_SCALE, MIN_DIRECTORY_WIDTH, MIN_FULLSCREEN_HIDE_MS, MIN_SUB_SCALE,
    MIN_UI_FONT_SCALE, MouseAction, OnEof, OsdAnchor, PhotoDefault, Side, SideButtonsMode, SubLang,
    VideoWheel, WheelAction,
};

use super::layout::LayoutZone;
use super::{WorkbenchController, WorkbenchDomainChanges};

impl WorkbenchController {
    pub fn set_theme_id(&mut self, theme_id: &str) -> WorkbenchDomainChanges {
        let clean = theme_id.trim();
        let next = if clean.is_empty() { "graphite" } else { clean };
        self.settings.theme_id = next.to_owned();
        self.preset_rt.record_user_edit(&self.settings);
        WorkbenchDomainChanges::theme()
    }

    pub fn step_ui_font_scale(&mut self, delta: f32) -> WorkbenchDomainChanges {
        self.settings.ui_font_scale = (((self.settings.ui_font_scale + delta) * 100.).round()
            / 100.)
            .clamp(MIN_UI_FONT_SCALE, MAX_UI_FONT_SCALE);
        self.preset_rt.record_user_edit(&self.settings);
        WorkbenchDomainChanges::theme()
    }

    pub fn reset_ui_font_scale(&mut self) -> WorkbenchDomainChanges {
        self.settings.ui_font_scale = DEFAULT_UI_FONT_SCALE;
        self.preset_rt.record_user_edit(&self.settings);
        WorkbenchDomainChanges::theme()
    }

    pub fn set_directory_side(&mut self, side: Side) -> Option<WorkbenchDomainChanges> {
        if self.settings.directory_side == side {
            return None;
        }
        self.settings.directory_side = side;
        self.preset_rt.record_user_edit(&self.settings);
        Some(WorkbenchDomainChanges::layout())
    }

    pub fn step_directory_width(&mut self, delta: f32) -> WorkbenchDomainChanges {
        self.settings.directory_width =
            (self.settings.directory_width + delta).clamp(MIN_DIRECTORY_WIDTH, MAX_DIRECTORY_WIDTH);
        self.preset_rt.record_user_edit(&self.settings);
        WorkbenchDomainChanges::layout()
    }

    pub fn reset_directory_width(&mut self) -> WorkbenchDomainChanges {
        self.settings.directory_width = DEFAULT_DIRECTORY_WIDTH;
        self.preset_rt.record_user_edit(&self.settings);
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
        self.preset_rt.record_user_edit(&self.settings);
        WorkbenchDomainChanges::layout()
    }

    pub fn toggle_docked_directory(&mut self) -> (bool, WorkbenchDomainChanges) {
        self.settings.directory_open = !self.settings.directory_open;
        self.preset_rt.record_user_edit(&self.settings);
        (
            self.settings.directory_open,
            WorkbenchDomainChanges::layout(),
        )
    }

    pub fn ensure_docked_directory_open(&mut self) -> Option<WorkbenchDomainChanges> {
        if self.settings.directory_open {
            return None;
        }
        self.settings.directory_open = true;
        self.preset_rt.record_user_edit(&self.settings);
        Some(WorkbenchDomainChanges::layout())
    }

    pub fn toggle_floating_dock(&mut self) -> WorkbenchDomainChanges {
        self.settings.floating_dock = !self.settings.floating_dock;
        self.preset_rt.record_user_edit(&self.settings);
        WorkbenchDomainChanges::layout()
    }

    pub fn toggle_compact_controls(&mut self) -> WorkbenchDomainChanges {
        self.settings.compact_controls = !self.settings.compact_controls;
        self.preset_rt.record_user_edit(&self.settings);
        WorkbenchDomainChanges::layout()
    }

    pub fn toggle_show_titlebar_meta(&mut self) -> WorkbenchDomainChanges {
        self.settings.show_titlebar_meta = !self.settings.show_titlebar_meta;
        self.preset_rt.record_user_edit(&self.settings);
        WorkbenchDomainChanges::changed()
    }

    pub fn toggle_remember_window_size(&mut self) -> WorkbenchDomainChanges {
        self.settings.remember_window_size = !self.settings.remember_window_size;
        self.preset_rt.record_user_edit(&self.settings);
        WorkbenchDomainChanges::changed()
    }

    pub(crate) fn set_auto_update_mode(
        &mut self,
        mode: AutoUpdateMode,
    ) -> Option<WorkbenchDomainChanges> {
        if self.settings.auto_update == mode {
            return None;
        }
        self.settings.auto_update = mode;
        self.preset_rt.record_user_edit(&self.settings);
        Some(WorkbenchDomainChanges::changed())
    }

    pub fn toggle_always_on_top(&mut self) -> (bool, WorkbenchDomainChanges) {
        self.settings.always_on_top = !self.settings.always_on_top;
        self.preset_rt.record_user_edit(&self.settings);
        let pinned = self.settings.always_on_top;
        (
            pinned,
            WorkbenchDomainChanges {
                changed: true,
                always_on_top_changed: Some(pinned),
                ..WorkbenchDomainChanges::empty()
            },
        )
    }

    pub fn toggle_hide_titlebar(&mut self) -> WorkbenchDomainChanges {
        self.settings.hide_titlebar = !self.settings.hide_titlebar;
        self.preset_rt.record_user_edit(&self.settings);
        WorkbenchDomainChanges::layout()
    }

    pub fn set_osd_anchor(&mut self, anchor: OsdAnchor) -> WorkbenchDomainChanges {
        self.settings.osd_anchor = anchor;
        self.preset_rt.record_user_edit(&self.settings);
        WorkbenchDomainChanges::layout()
    }

    pub fn set_layout_template(&mut self, template_id: &str) -> WorkbenchDomainChanges {
        let clean = template_id.trim();
        let next = if clean.is_empty() {
            DEFAULT_LAYOUT_TEMPLATE
        } else {
            clean
        };
        self.settings.layout_template = next.to_owned();
        match next {
            "iina_floating" => {
                self.settings.floating_dock = true;
                self.settings.hide_titlebar = true;
                self.settings.compact_controls = false;
            }
            "potplayer_dual" => {
                self.settings.floating_dock = false;
                self.settings.hide_titlebar = false;
                self.settings.compact_controls = false;
            }
            "minimal" => {
                self.settings.floating_dock = true;
                self.settings.hide_titlebar = false;
                self.settings.compact_controls = true;
            }
            _ => {
                self.settings.floating_dock = false;
                self.settings.hide_titlebar = false;
                self.settings.compact_controls = false;
            }
        }
        self.layout.clear();
        self.preset_rt.record_user_edit(&self.settings);
        WorkbenchDomainChanges::layout()
    }

    pub fn layout_toggle_control(
        &mut self,
        zone: LayoutZone,
        row_ix: usize,
        id: HostControlId,
        base: &ShellLayoutSpec,
    ) -> WorkbenchDomainChanges {
        self.layout.toggle_control(zone, row_ix, id, base);
        WorkbenchDomainChanges::layout()
    }

    pub fn layout_move_item(
        &mut self,
        zone: LayoutZone,
        row_ix: usize,
        idx: usize,
        delta: isize,
        base: &ShellLayoutSpec,
    ) -> WorkbenchDomainChanges {
        self.layout.move_item(zone, row_ix, idx, delta, base);
        WorkbenchDomainChanges::layout()
    }

    pub fn layout_has_custom_zone(&self, zone: LayoutZone) -> bool {
        self.layout.has_custom_zone(zone)
    }

    pub fn layout_insert_item(
        &mut self,
        zone: LayoutZone,
        row_ix: usize,
        item: LayoutItem,
        base: &ShellLayoutSpec,
    ) -> WorkbenchDomainChanges {
        self.layout.insert_item(zone, row_ix, item, base);
        WorkbenchDomainChanges::layout()
    }

    pub fn layout_try_insert_item(
        &mut self,
        zone: LayoutZone,
        row_ix: usize,
        item: LayoutItem,
        base: &ShellLayoutSpec,
    ) -> Result<(usize, WorkbenchDomainChanges), String> {
        let idx = self.layout.try_insert_item(zone, row_ix, item, base)?;
        Ok((idx, WorkbenchDomainChanges::layout()))
    }

    pub fn layout_update_item(
        &mut self,
        zone: LayoutZone,
        row_ix: usize,
        idx: usize,
        item: LayoutItem,
        base: &ShellLayoutSpec,
    ) -> Result<WorkbenchDomainChanges, String> {
        self.layout.update_item(zone, row_ix, idx, item, base)?;
        Ok(WorkbenchDomainChanges::layout())
    }

    pub fn layout_move_item_to_row(
        &mut self,
        zone: LayoutZone,
        from_row: usize,
        idx: usize,
        to_row: usize,
        base: &ShellLayoutSpec,
    ) -> Option<(usize, WorkbenchDomainChanges)> {
        self.layout
            .move_item_to_row(zone, from_row, idx, to_row, base)
            .map(|new_idx| (new_idx, WorkbenchDomainChanges::layout()))
    }

    pub fn layout_set_control_style(
        &mut self,
        zone: LayoutZone,
        row_ix: usize,
        idx: usize,
        style: ControlDisplayStyle,
        base: &ShellLayoutSpec,
    ) -> WorkbenchDomainChanges {
        self.layout
            .set_control_style(zone, row_ix, idx, style, base);
        WorkbenchDomainChanges::layout()
    }

    pub fn layout_set_item_priority(
        &mut self,
        zone: LayoutZone,
        row_ix: usize,
        idx: usize,
        priority: u8,
        base: &ShellLayoutSpec,
    ) -> WorkbenchDomainChanges {
        self.layout
            .set_item_priority(zone, row_ix, idx, priority, base);
        WorkbenchDomainChanges::layout()
    }

    pub fn layout_wrap_item_in_group(
        &mut self,
        zone: LayoutZone,
        row_ix: usize,
        idx: usize,
        pill: bool,
        include_next: bool,
        base: &ShellLayoutSpec,
    ) -> WorkbenchDomainChanges {
        self.layout
            .wrap_item_in_group(zone, row_ix, idx, pill, include_next, base);
        WorkbenchDomainChanges::layout()
    }

    pub fn layout_toggle_group_pill(
        &mut self,
        zone: LayoutZone,
        row_ix: usize,
        idx: usize,
        base: &ShellLayoutSpec,
    ) -> WorkbenchDomainChanges {
        self.layout.toggle_group_pill(zone, row_ix, idx, base);
        WorkbenchDomainChanges::layout()
    }

    pub fn layout_unwrap_group(
        &mut self,
        zone: LayoutZone,
        row_ix: usize,
        idx: usize,
        base: &ShellLayoutSpec,
    ) -> WorkbenchDomainChanges {
        self.layout.unwrap_group(zone, row_ix, idx, base);
        WorkbenchDomainChanges::layout()
    }

    pub fn layout_reset_zone(&mut self, zone: LayoutZone) -> WorkbenchDomainChanges {
        self.layout.reset_zone(zone);
        WorkbenchDomainChanges::layout()
    }

    pub fn layout_remove_item(
        &mut self,
        zone: LayoutZone,
        row_ix: usize,
        idx: usize,
        base: &ShellLayoutSpec,
    ) -> WorkbenchDomainChanges {
        self.layout.remove_item(zone, row_ix, idx, base);
        WorkbenchDomainChanges::layout()
    }

    pub fn layout_set_bar_placement(
        &mut self,
        zone: LayoutZone,
        placement: BarPlacement,
        base: &ShellLayoutSpec,
    ) -> WorkbenchDomainChanges {
        self.layout.set_bar_placement(zone, placement, base);
        WorkbenchDomainChanges::layout()
    }

    pub fn layout_set_timeline_style(
        &mut self,
        zone: LayoutZone,
        style: TimelineStyle,
        base: &ShellLayoutSpec,
    ) -> WorkbenchDomainChanges {
        self.layout.set_timeline_style(zone, style, base);
        WorkbenchDomainChanges::layout()
    }

    pub fn layout_set_bar_visible(
        &mut self,
        zone: LayoutZone,
        visible: bool,
        base: &ShellLayoutSpec,
    ) -> WorkbenchDomainChanges {
        self.layout.set_bar_visible(zone, visible, base);
        WorkbenchDomainChanges::layout()
    }

    pub fn layout_set_bar_dual_row(
        &mut self,
        zone: LayoutZone,
        dual: bool,
        base: &ShellLayoutSpec,
    ) -> WorkbenchDomainChanges {
        self.layout.set_bar_dual_row(zone, dual, base);
        WorkbenchDomainChanges::layout()
    }

    pub fn layout_set_floating_max_width(
        &mut self,
        zone: LayoutZone,
        max_width: Option<f32>,
        base: &ShellLayoutSpec,
    ) -> WorkbenchDomainChanges {
        self.layout.set_floating_max_width(zone, max_width, base);
        WorkbenchDomainChanges::layout()
    }

    pub fn layout_toggle_sidebar_tab(
        &mut self,
        tab: SidebarTabId,
        base: &ShellLayoutSpec,
    ) -> WorkbenchDomainChanges {
        self.layout.toggle_sidebar_tab(tab, base);
        WorkbenchDomainChanges::layout()
    }

    pub fn layout_move_sidebar_tab(
        &mut self,
        tab: SidebarTabId,
        delta: isize,
        base: &ShellLayoutSpec,
    ) -> WorkbenchDomainChanges {
        self.layout.move_sidebar_tab(tab, delta, base);
        WorkbenchDomainChanges::layout()
    }

    pub fn layout_import_json(&mut self, raw: &str) -> Result<WorkbenchDomainChanges, String> {
        self.layout.import_json(raw)?;
        Ok(WorkbenchDomainChanges::layout())
    }

    pub fn layout_reset_custom(&mut self) -> WorkbenchDomainChanges {
        self.layout.clear();
        WorkbenchDomainChanges::layout()
    }

    pub(crate) fn set_on_eof(&mut self, val: OnEof) -> WorkbenchDomainChanges {
        self.settings.on_eof = val;
        self.preset_rt.record_user_edit(&self.settings);
        WorkbenchDomainChanges::changed()
    }

    pub fn set_seek_step(&mut self, secs: f64) -> WorkbenchDomainChanges {
        self.settings.seek_step = secs.clamp(1.0, 60.0);
        self.preset_rt.record_user_edit(&self.settings);
        WorkbenchDomainChanges::changed()
    }

    pub fn toggle_single_click_pause(&mut self) -> WorkbenchDomainChanges {
        self.settings.single_click_pause = !self.settings.single_click_pause;
        self.preset_rt.record_user_edit(&self.settings);
        WorkbenchDomainChanges::changed()
    }

    pub(crate) fn set_hwdec(&mut self, val: Hwdec) -> WorkbenchDomainChanges {
        self.settings.hwdec = val;
        self.preset_rt.record_user_edit(&self.settings);
        WorkbenchDomainChanges::changed()
    }

    pub fn toggle_resume_playback(&mut self) -> WorkbenchDomainChanges {
        self.settings.resume_playback = !self.settings.resume_playback;
        self.preset_rt.record_user_edit(&self.settings);
        WorkbenchDomainChanges::changed()
    }

    pub fn toggle_remember_speed(&mut self) -> WorkbenchDomainChanges {
        self.settings.remember_speed = !self.settings.remember_speed;
        self.preset_rt.record_user_edit(&self.settings);
        WorkbenchDomainChanges::changed()
    }

    pub fn toggle_screenshot_subs(&mut self) -> WorkbenchDomainChanges {
        self.settings.screenshot_subs = !self.settings.screenshot_subs;
        self.preset_rt.record_user_edit(&self.settings);
        WorkbenchDomainChanges::changed()
    }

    pub(crate) fn set_sub_lang(&mut self, val: SubLang) -> WorkbenchDomainChanges {
        self.settings.sub_lang = val;
        self.preset_rt.record_user_edit(&self.settings);
        WorkbenchDomainChanges::changed()
    }

    pub(crate) fn step_sub_scale(&mut self, delta: f64) -> (f64, WorkbenchDomainChanges) {
        let scale = (((self.settings.sub_scale + delta) * 100.).round() / 100.)
            .clamp(MIN_SUB_SCALE, MAX_SUB_SCALE);
        self.settings.sub_scale = scale;
        self.preset_rt.record_user_edit(&self.settings);
        (scale, WorkbenchDomainChanges::changed())
    }

    pub(crate) fn reset_sub_scale(&mut self) -> (f64, WorkbenchDomainChanges) {
        self.settings.sub_scale = DEFAULT_SUB_SCALE;
        self.preset_rt.record_user_edit(&self.settings);
        (DEFAULT_SUB_SCALE, WorkbenchDomainChanges::changed())
    }

    pub fn set_video_wheel(&mut self, val: VideoWheel) -> WorkbenchDomainChanges {
        self.settings.video_wheel = val;
        self.preset_rt.record_user_edit(&self.settings);
        WorkbenchDomainChanges::changed()
    }

    pub fn set_ctrl_wheel(&mut self, val: WheelAction) -> WorkbenchDomainChanges {
        self.settings.ctrl_wheel = val;
        self.preset_rt.record_user_edit(&self.settings);
        WorkbenchDomainChanges::changed()
    }

    pub fn set_shift_wheel(&mut self, val: WheelAction) -> WorkbenchDomainChanges {
        self.settings.shift_wheel = val;
        self.preset_rt.record_user_edit(&self.settings);
        WorkbenchDomainChanges::changed()
    }

    pub fn set_middle_click(&mut self, val: MouseAction) -> WorkbenchDomainChanges {
        self.settings.middle_click = val;
        self.preset_rt.record_user_edit(&self.settings);
        WorkbenchDomainChanges::changed()
    }

    pub fn set_video_double_click(&mut self, val: MouseAction) -> WorkbenchDomainChanges {
        self.settings.video_double_click = val;
        self.preset_rt.record_user_edit(&self.settings);
        WorkbenchDomainChanges::changed()
    }

    pub fn set_side_buttons(&mut self, val: SideButtonsMode) -> WorkbenchDomainChanges {
        self.settings.side_buttons = val;
        self.preset_rt.record_user_edit(&self.settings);
        WorkbenchDomainChanges::changed()
    }

    pub fn set_ui_font(&mut self, font: &str) -> WorkbenchDomainChanges {
        let clean: String = font
            .chars()
            .filter(|c| !c.is_control())
            .collect::<String>()
            .trim()
            .chars()
            .take(128)
            .collect();
        self.settings.ui_font = clean;
        self.preset_rt.record_user_edit(&self.settings);
        WorkbenchDomainChanges::theme()
    }

    pub fn set_mono_font(&mut self, font: &str) -> WorkbenchDomainChanges {
        let clean: String = font
            .chars()
            .filter(|c| !c.is_control())
            .collect::<String>()
            .trim()
            .chars()
            .take(128)
            .collect();
        self.settings.mono_font = clean;
        self.preset_rt.record_user_edit(&self.settings);
        WorkbenchDomainChanges::theme()
    }

    pub(crate) fn set_audio_device(&mut self, dev_name: String) -> WorkbenchDomainChanges {
        self.settings.audio_device = dev_name;
        self.preset_rt.record_user_edit(&self.settings);
        WorkbenchDomainChanges::changed()
    }

    pub fn set_fullscreen_hide_ms(&mut self, ms: u64) -> WorkbenchDomainChanges {
        self.settings.fullscreen_hide_ms = ms.clamp(MIN_FULLSCREEN_HIDE_MS, MAX_FULLSCREEN_HIDE_MS);
        self.preset_rt.record_user_edit(&self.settings);
        WorkbenchDomainChanges::changed()
    }

    pub fn set_photo_default(&mut self, val: PhotoDefault) -> WorkbenchDomainChanges {
        self.settings.photo_default = val;
        self.preset_rt.record_user_edit(&self.settings);
        WorkbenchDomainChanges::changed()
    }

    pub fn set_photo_double_click_actual(&mut self, val: bool) -> WorkbenchDomainChanges {
        self.settings.photo_double_click_actual = val;
        self.preset_rt.record_user_edit(&self.settings);
        WorkbenchDomainChanges::changed()
    }

    pub fn toggle_photo_filmstrip(&mut self) -> (bool, WorkbenchDomainChanges) {
        self.settings.photo_filmstrip = !self.settings.photo_filmstrip;
        self.preset_rt.record_user_edit(&self.settings);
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
        self.preset_rt.record_user_edit(&self.settings);
        WorkbenchDomainChanges::layout()
    }

    pub(crate) fn set_plugin_enabled_preference(&mut self, id: &str, enabled: bool) {
        self.preset_rt
            .set_plugin_enabled(&mut self.settings, id, enabled);
    }

    /// Clears a plugin's disabled entry and falls back to `"graphite"` if that plugin owned `theme_id`.
    pub(crate) fn on_plugin_uninstalled(&mut self, id: &str) -> WorkbenchDomainChanges {
        self.preset_rt
            .set_plugin_enabled(&mut self.settings, id, true);
        if self.settings.theme_id == format!("plugin:{id}") {
            self.settings.theme_id = "graphite".into();
            self.preset_rt.record_user_edit(&self.settings);
            return WorkbenchDomainChanges::theme();
        }
        WorkbenchDomainChanges::changed()
    }

    /// Ensures `settings.theme_id` falls back to `"graphite"` if its backing `plugin:<id>` is missing.
    pub(crate) fn ensure_valid_plugin_theme(
        &mut self,
        has_plugin: impl FnOnce(&str) -> bool,
    ) -> bool {
        if let Some(pid) = self.settings.theme_id.strip_prefix("plugin:")
            && !has_plugin(pid)
        {
            self.settings.theme_id = "graphite".into();
            self.preset_rt.record_user_edit(&self.settings);
            return true;
        }
        false
    }
}
