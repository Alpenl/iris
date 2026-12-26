//! Popover action definitions, keyboard navigation, and action dispatch on [`WindowShell`].

use gpui::{Context, Window};

use super::menus::{
    build_photo_zoom_model, build_playback_mode_model, build_plugin_overflow_model,
    build_speed_model, build_variants_model,
};
use super::{PopoverEntry, more, presets, tracks};
use crate::ui::WindowShell;
use crate::ui::nav::{ListCursor, MenuKeyAction};
use crate::ui::state::PopoverKind;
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
    PluginToolbar {
        plugin_id: String,
        action_id: String,
    },
    OpenPopover(PopoverKind),
    SelectChapter(usize),
    ActivatePreset(String),
    SaveNewPreset,
    UpdateActivePreset(String),
    ReapplyActivePreset,
    ManagePresets,
}

impl PopoverAction {
    pub(super) const fn dismiss(id: &'static str) -> Self {
        Self::Dispatch { id, dismiss: true }
    }

    pub(super) const fn stay(id: &'static str) -> Self {
        Self::Dispatch { id, dismiss: false }
    }
}

impl WindowShell {
    #[cfg(any(debug_assertions, feature = "devtools"))]
    pub(in crate::ui) fn photo_width_menu_index(&self) -> Option<usize> {
        if self.overlays.popover != Some(PopoverKind::PhotoZoom) {
            return None;
        }
        build_photo_zoom_model(self)
            .entries()
            .iter()
            .position(|entry| entry.action == PopoverAction::FitPhotoWidth)
    }

    pub(in crate::ui) fn dismiss_popover(&mut self, cx: &mut Context<Self>) {
        self.overlays.popover = None;
        self.overlays.popover_index = None;
        self.touch_dock_if_visible(cx);
    }

    fn popover_entries(&self, kind: PopoverKind, window: &Window) -> Vec<PopoverEntry> {
        match kind {
            PopoverKind::Subtitles => tracks::build_sub_model(self).entries(),
            PopoverKind::Audio => tracks::build_audio_model(self).entries(),
            PopoverKind::Speed => build_speed_model(self).entries(),
            PopoverKind::PhotoZoom => build_photo_zoom_model(self).entries(),
            PopoverKind::PlaybackMode => build_playback_mode_model(self).entries(),
            PopoverKind::Variants => build_variants_model(self).entries(),
            PopoverKind::PluginOverflow => build_plugin_overflow_model(self, window).1.entries(),
            PopoverKind::More => more::build_more_model(self, window).1.entries(),
            PopoverKind::Presets => presets::build_presets_model(self).entries(),
        }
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
                let (out, wb) = self.app.toggle_volume_boost();
                self.apply_playback_action(out, cx);
                self.apply_workbench_changes(wb, None, cx);
                self.notify_ui(cx);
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
            PopoverAction::PluginToolbar {
                plugin_id,
                action_id,
            } => {
                self.dismiss_popover(cx);
                self.invoke_plugin_action(&plugin_id, &action_id, window, cx);
            }
            PopoverAction::OpenPopover(target) => {
                self.overlays.popover = Some(target);
                self.overlays.popover_index = None;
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
            PopoverAction::SelectChapter(i) => {
                let out = self.app.select_chapter(i);
                self.dismiss_popover(cx);
                self.apply_playback_action(out, cx);
                self.notify_ui(cx);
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
        let mut entries = self.popover_entries(kind, window);
        let len = entries.len();
        if len == 0 {
            return false;
        }
        let current = ListCursor::clamp(self.overlays.popover_index, len);
        match ListCursor::handle_menu_key(key, current, len, false, |_| true) {
            Some(MenuKeyAction::Move(ix)) => {
                self.overlays.popover_index = Some(ix);
                if let Some(child_ix) = entries.get(ix).and_then(|e| e.scroll_child) {
                    self.overlays.menu_scroll.scroll_to_item(child_ix);
                }
                self.notify_ui(cx);
                true
            }
            Some(MenuKeyAction::Activate(idx)) => {
                let entry = entries.swap_remove(idx);
                self.execute_popover_action(entry.action, window, cx);
                true
            }
            None => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::PopoverAction;
    use iris_core::keymap;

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
