//! Popover action definitions, keyboard navigation, and action dispatch on [`WindowShell`].

use gpui::{Context, SharedString, Window};

use super::menus::{
    build_photo_zoom_model, build_playback_mode_model, build_plugin_overflow_model,
    build_speed_model, build_variants_model,
};
use super::{PopoverEntry, PopoverModel, more, presets, tracks};
use crate::ui::WindowShell;
use crate::ui::nav::MenuKey;
use crate::ui::state::{ChapterTarget, PopoverKind};
use iris_core::player::SubtitleSlot;
use iris_core::settings::OnEof;

#[derive(Clone, Debug, PartialEq)]
pub(in crate::ui) enum PopoverAction {
    Dispatch {
        id: &'static str,
        dismiss: bool,
    },
    SelectSubtitle(i64),
    SelectSecondarySubtitle(i64),
    ClearSubtitleSlot(SubtitleSlot),
    LoadExternalSubtitle(SubtitleSlot),
    ToggleVolumeBoost,
    SelectAudioTrack(i64),
    SelectAudioDevice {
        name: String,
        osd_label: String,
    },
    SetSpeed(f64),
    SetPhotoScale(f64),
    FitPhotoWidth,
    SetPlaybackMode(OnEof),
    SelectVariant(String),
    // A plugin may bind the same command and label to distinct controls.
    // Toolbar and status IDs are scoped to their own surfaces.
    PluginControl {
        plugin_id: SharedString,
        control: PluginControlId,
        action_id: SharedString,
    },
    OpenPopover(PopoverKind),
    TogglePortraitWindow,
    Fullscreen,
    SelectChapter(ChapterTarget),
    ActivatePreset(String),
    SaveNewPreset,
    UpdateActivePreset(String),
    ReapplyActivePreset,
    ManagePresets,
}

#[derive(Clone, Debug, PartialEq)]
pub(in crate::ui) enum PluginControlId {
    Toolbar(SharedString),
    Status(SharedString),
}

impl PopoverAction {
    pub(super) fn plugin_toolbar(plugin_id: &str, button: &iris_api::ToolbarButton) -> Self {
        Self::PluginControl {
            plugin_id: plugin_id.into(),
            control: PluginControlId::Toolbar((&button.id).into()),
            action_id: (&button.action_id).into(),
        }
    }

    pub(super) const fn dismiss(id: &'static str) -> Self {
        Self::Dispatch { id, dismiss: true }
    }

    pub(super) const fn stay(id: &'static str) -> Self {
        Self::Dispatch { id, dismiss: false }
    }
}

/// A selection stays attached to the action the user saw, across live menu changes.
#[derive(Clone, Debug, PartialEq)]
pub(in crate::ui) struct PopoverSelection {
    pub(in crate::ui) generation: u64,
    pub(in crate::ui) label: SharedString,
    pub(in crate::ui) action: PopoverAction,
}

impl PopoverSelection {
    pub(super) fn matches(&self, label: &SharedString, action: &PopoverAction) -> bool {
        &self.action == action && &self.label == label
    }
}

impl<S, A> PopoverModel<S, A> {
    fn target_entry(&self, m: &WindowShell, command: MenuKey) -> Option<PopoverEntry> {
        let with_chapters = m.overlays.popover == Some(PopoverKind::More);
        let chapters = &m.playback_view().state().chapters;
        let count = self.entry_count();
        let len = if with_chapters {
            count + chapters.len()
        } else {
            count
        };
        let current = match m.live_popover_selection().map(|s| &s.action) {
            Some(PopoverAction::SelectChapter(target)) if with_chapters => target
                .resolve(m.playback().committed_generation(), chapters)
                .map(|i| count + i),
            _ => self.focused_index(m),
        };
        let ix = command.target(current, len, |_| true)?;
        if ix < count {
            // Select by reference before cloning. Mapping first also copies skipped actions.
            return self.rows().nth(ix).map(Self::owned_entry);
        }
        let index = ix - count;
        let (target, label) = more::chapter_item(m, index)?;
        Some(PopoverEntry {
            label,
            action: PopoverAction::SelectChapter(target),
            scroll_child: Some(self.scroll_nodes.len() + index),
        })
    }
}

impl WindowShell {
    pub(super) fn live_popover_selection(&self) -> Option<&PopoverSelection> {
        self.overlays
            .popover_selection
            .as_ref()
            .filter(|s| s.generation == self.playback().load_generation())
    }

    pub(in crate::ui) fn select_chapter_target(
        &mut self,
        target: ChapterTarget,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(index) = target.resolve(
            self.playback().committed_generation(),
            &self.playback_view().state().chapters,
        ) else {
            return false;
        };
        let out = self.app.select_chapter(index);
        self.apply_playback_action(out, cx);
        true
    }

    #[cfg(any(debug_assertions, feature = "devtools"))]
    pub(in crate::ui) fn photo_width_menu_index(&self) -> Option<usize> {
        if self.overlays.popover != Some(PopoverKind::PhotoZoom) {
            return None;
        }
        build_photo_zoom_model(self)
            .rows()
            .position(|(_, action, _)| matches!(action, PopoverAction::FitPhotoWidth))
    }

    pub(in crate::ui) fn dismiss_popover(&mut self, cx: &mut Context<Self>) {
        self.overlays.popover = None;
        self.overlays.popover_selection = None;
        self.touch_dock_if_visible(cx);
    }

    pub(super) fn set_volume_boost(&mut self, enabled: bool, cx: &mut Context<Self>) {
        let (out, wb) = self.app.set_volume_boost(enabled);
        self.apply_remembered_playback_action(out, wb, cx);
        self.notify_ui(cx);
    }

    pub(in crate::ui) fn execute_popover_action(
        &mut self,
        action: PopoverAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            PopoverAction::Dispatch { id, dismiss } => {
                if dismiss {
                    self.dismiss_popover(cx);
                }
                self.dispatch_action_id(id, window, cx);
                if dismiss {
                    self.notify_ui(cx);
                }
            }
            PopoverAction::SelectSubtitle(id) => {
                let (out, wb) = self.app.select_subtitle(id);
                self.dismiss_popover(cx);
                self.apply_remembered_playback_action(out, wb, cx);
                self.notify_ui(cx);
            }
            PopoverAction::SelectSecondarySubtitle(id) => {
                let out = self.app.playback_mut().select_secondary_subtitle(Some(id));
                self.dismiss_popover(cx);
                self.apply_playback_action(out, cx);
                self.notify_ui(cx);
            }
            PopoverAction::ClearSubtitleSlot(SubtitleSlot::Primary) => {
                let out = self.app.playback_mut().clear_primary_subtitle();
                self.dismiss_popover(cx);
                self.apply_playback_action(out, cx);
                self.notify_ui(cx);
            }
            PopoverAction::ClearSubtitleSlot(SubtitleSlot::Secondary) => {
                let out = self.app.playback_mut().select_secondary_subtitle(None);
                self.dismiss_popover(cx);
                self.apply_playback_action(out, cx);
                self.notify_ui(cx);
            }
            PopoverAction::LoadExternalSubtitle(slot) => {
                self.dismiss_popover(cx);
                self.notify_ui(cx);
                self.prompt_load_subtitles(slot, cx);
            }
            PopoverAction::ToggleVolumeBoost => {
                self.set_volume_boost(!self.settings().volume_boost, cx);
            }
            PopoverAction::SelectAudioTrack(id) => {
                let out = self.app.playback_mut().select_audio(id);
                self.dismiss_popover(cx);
                self.apply_playback_action(out, cx);
                self.notify_ui(cx);
            }
            PopoverAction::SelectAudioDevice { name, osd_label } => {
                let loc = self.ui_locale();
                let (out, wb) = self.app.set_audio_device(name);
                self.apply_playback_action(out, cx);
                self.dismiss_popover(cx);
                self.show_osd(
                    format!("{} · {osd_label}", loc.pick("音频输出", "Audio Output")),
                    cx,
                );
                self.apply_workbench_changes(wb, None, cx);
                self.notify_ui(cx);
            }
            PopoverAction::SetSpeed(speed) => {
                let (out, wb) = self.app.set_speed(speed);
                self.dismiss_popover(cx);
                self.apply_remembered_playback_action(out, wb, cx);
                self.notify_ui(cx);
            }
            PopoverAction::SetPhotoScale(scale) => {
                self.dismiss_popover(cx);
                if let Some(view) = self.photo_view_at_scale(scale) {
                    let previous = self.active().image;
                    self.active_mut().image = view;
                    self.apply_image_change(previous, cx);
                }
                self.notify_ui(cx);
            }
            PopoverAction::SetPlaybackMode(mode) => {
                self.dismiss_popover(cx);
                self.apply_playback_mode_selection(mode, Some(window), cx);
            }
            PopoverAction::SelectVariant(id) => self.switch_stream_variant(&id, cx),
            PopoverAction::PluginControl {
                plugin_id,
                action_id,
                ..
            } => {
                self.dismiss_popover(cx);
                self.invoke_plugin_action(&plugin_id, &action_id, window, cx);
            }
            PopoverAction::OpenPopover(target) => {
                self.overlays.popover = Some(target);
                self.overlays.popover_selection = None;
                self.overlays.reset_menu_scroll();
                self.notify_ui(cx);
            }
            PopoverAction::FitPhotoWidth => {
                self.dismiss_popover(cx);
                if let Some(view) = self.photo_view_at_width() {
                    self.app.playback_mut().take_pending_photo_actual();
                    let previous = self.active().image;
                    self.active_mut().image = view;
                    self.apply_image_change(previous, cx);
                }
                self.notify_ui(cx);
            }
            PopoverAction::Fullscreen => {
                self.dismiss_popover(cx);
                self.toggle_fullscreen(window, cx);
            }
            PopoverAction::TogglePortraitWindow => {
                self.dismiss_popover(cx);
                self.set_portrait_window(!self.is_portrait_window(), window, cx);
            }
            PopoverAction::SelectChapter(target) => {
                if self.overlays.popover == Some(PopoverKind::More)
                    && self.select_chapter_target(target, cx)
                {
                    self.dismiss_popover(cx);
                    self.notify_ui(cx);
                }
            }
            PopoverAction::ActivatePreset(id) => {
                self.dismiss_popover(cx);
                self.activate_preset(&id, Some(window), cx);
            }
            PopoverAction::SaveNewPreset => {
                self.dismiss_popover(cx);
                self.open_save_preset_dialog(window, cx);
            }
            PopoverAction::UpdateActivePreset(id) => {
                self.dismiss_popover(cx);
                self.update_preset_from_current(&id, Some(window), cx);
            }
            PopoverAction::ReapplyActivePreset => {
                self.dismiss_popover(cx);
                self.reapply_active_preset(Some(window), cx);
            }
            PopoverAction::ManagePresets => {
                self.dismiss_popover(cx);
                self.open_presets_settings(window, cx);
            }
        }
        self.reconcile_input_focus(window, cx);
    }

    pub(in crate::ui) fn handle_popover_key(
        &mut self,
        key: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(kind) = self.overlays.popover else {
            return false;
        };
        let Some(command) = MenuKey::parse(key, false) else {
            return false;
        };
        let target = match kind {
            PopoverKind::Subtitles => tracks::build_sub_model(self).target_entry(self, command),
            PopoverKind::Audio => tracks::build_audio_model(self).target_entry(self, command),
            PopoverKind::Speed => build_speed_model(self).target_entry(self, command),
            PopoverKind::PhotoZoom => build_photo_zoom_model(self).target_entry(self, command),
            PopoverKind::PlaybackMode => {
                build_playback_mode_model(self).target_entry(self, command)
            }
            PopoverKind::Variants => build_variants_model(self).target_entry(self, command),
            PopoverKind::PluginOverflow => build_plugin_overflow_model(self, window)
                .1
                .target_entry(self, command),
            PopoverKind::More => more::build_more_model(self, window)
                .1
                .target_entry(self, command),
            PopoverKind::Presets => presets::build_presets_model(self).target_entry(self, command),
        };
        let Some(entry) = target else {
            return command == MenuKey::Activate && self.overlays.popover_selection.is_some();
        };
        if command == MenuKey::Activate {
            self.execute_popover_action(entry.action, window, cx);
            return true;
        }
        self.overlays.popover_selection = Some(PopoverSelection {
            generation: self.playback().load_generation(),
            label: entry.label,
            action: entry.action,
        });
        if let Some(child) = entry.scroll_child {
            if kind == PopoverKind::More {
                crate::ui::kit::list_row::reveal_menu_row(&self.overlays.more_scroll, child);
            } else {
                self.overlays.menu_scroll.scroll_to_item(child);
            }
        }
        self.notify_ui(cx);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::{ChapterTarget, PopoverAction, PopoverSelection};
    use iris_core::keymap;

    #[test]
    fn chapter_cursor_follows_the_target_and_rejects_a_replaced_timeline() {
        use iris_core::player::Chapter;
        let target = ChapterTarget::new(7, 0, 9.);
        let selected = PopoverSelection {
            generation: 7,
            label: "Intro".into(),
            action: PopoverAction::SelectChapter(target),
        };
        let row = PopoverAction::SelectChapter(target);
        let other = PopoverAction::ToggleVolumeBoost;
        let locate = |rows: &[&PopoverAction]| {
            rows.iter()
                .position(|row| selected.matches(&"Intro".into(), row))
        };
        assert_eq!(locate(&[&other, &row]), Some(1));
        assert_eq!(locate(&[&other]), None);
        let replaced = PopoverAction::SelectChapter(ChapterTarget::new(7, 0, 5.));
        assert_eq!(locate(&[&replaced]), None);
        let mut chapters = [Chapter {
            time: 9.,
            title: String::new(),
        }];
        assert_eq!(target.resolve(7, &chapters), Some(0));
        assert_eq!(target.resolve(8, &chapters), None);
        chapters[0].time = 5.;
        assert_eq!(target.resolve(7, &chapters), None);
        assert_eq!(target.resolve(7, &[]), None);
    }

    #[test]
    fn inserting_clear_ab_loop_cannot_switch_frame_direction() {
        let forward = PopoverAction::dismiss("frame_forward");
        let back = PopoverAction::dismiss("frame_back");
        let clear = PopoverAction::dismiss("clear_ab_loop");
        let selected = PopoverSelection {
            generation: 1,
            label: "Next".into(),
            action: forward.clone(),
        };
        let locate = |rows: &[&PopoverAction]| {
            rows.iter()
                .position(|row| selected.matches(&"Next".into(), row))
        };
        assert_eq!(locate(&[&back, &forward]), Some(1));
        assert_eq!(locate(&[&clear, &back, &forward]), Some(2));
        assert_eq!(locate(&[&clear, &back]), None);
        assert!(!selected.matches(&"Previous".into(), &forward));
    }

    #[test]
    fn popover_dispatch_constructors_target_registered_keymap_actions() {
        for id in [
            "fit_image",
            "photo_gallery",
            "photo_keep_view",
            "photo_compare",
            "toggle_slideshow",
            "photo_shuffle",
            "rotate_cw",
            "toggle_hflip",
            "toggle_vflip",
            "jump_to_time",
            "add_time_marker",
            "cycle_ab_loop",
            "clear_ab_loop",
            "frame_back",
            "frame_forward",
            "take_screenshot",
            "toggle_info",
            "toggle_mute",
            "toggle_favorite",
            "toggle_image_size",
            "toggle_filmstrip",
        ] {
            assert!(
                keymap::find_action(id).is_some(),
                "unregistered popover action id: {id}"
            );
        }
        assert_eq!(
            PopoverAction::dismiss("fit_image"),
            PopoverAction::Dispatch {
                id: "fit_image",
                dismiss: true,
            }
        );
        assert_eq!(
            PopoverAction::stay("toggle_mute"),
            PopoverAction::Dispatch {
                id: "toggle_mute",
                dismiss: false,
            }
        );
    }
}
