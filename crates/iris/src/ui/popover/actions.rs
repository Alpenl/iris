//! Popover action definitions, keyboard navigation, and action dispatch on [`WindowShell`].

use gpui::{Context, Window};

use super::menus::{
    build_photo_zoom_model, build_playback_mode_model, build_plugin_overflow_model,
    build_speed_model, build_variants_model,
};
use super::{PopoverEntry, more, presets, tracks};
use crate::ui::WindowShell;
use crate::ui::actions::{
    AddTimeMarker, ClearAbLoop, CycleAbLoop, FitImage, FrameBack, FrameForward, JumpToTime,
    RotateCw, TakeScreenshot, ToggleFavorite, ToggleFilmstrip, ToggleHFlip, ToggleImageSize,
    ToggleInfo, ToggleMute, ToggleSlideshow, ToggleVFlip,
};
use crate::ui::nav::{ListCursor, MenuKeyAction};
use crate::ui::state::PopoverKind;
use iris_core::player::SubtitleSlot;
use iris_core::settings::OnEof;

#[derive(Clone, Debug, PartialEq)]
pub(in crate::ui) enum PopoverAction {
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
    KeepPhotoView,
    ComparePhotos,
    Gallery,
    SetPlaybackMode(OnEof),
    SelectVariant {
        id: String,
        label: String,
    },
    PluginToolbar {
        plugin_id: String,
        action_id: String,
    },
    OpenPopover(PopoverKind),
    ToggleMute,
    ToggleFavorite,
    FitImage,
    FitPhotoWidth,
    ToggleImageSize,
    ToggleFilmstrip,
    ToggleSlideshow,
    ShuffleSlideshow,
    RotateCw,
    ToggleHFlip,
    ToggleVFlip,
    JumpToTime,
    AddTimeMarker,
    CycleAbLoop,
    ClearAbLoop,
    FrameBack,
    FrameForward,
    TakeScreenshot,
    ToggleInfo,
    SelectChapter(usize),
    ActivatePreset(String),
    SaveNewPreset,
    UpdateActivePreset(String),
    ReapplyActivePreset,
    ManagePresets,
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
                let (out, wb) = self.app.clear_primary_subtitle();
                self.dismiss_popover(cx);
                self.apply_remembered_playback_action(out, wb, cx);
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
            PopoverAction::KeepPhotoView => {
                self.dismiss_popover(cx);
                self.toggle_keep_photo_view(cx);
            }
            PopoverAction::Gallery => {
                self.dismiss_popover(cx);
                self.toggle_gallery(cx);
            }
            PopoverAction::ComparePhotos => {
                self.dismiss_popover(cx);
                self.toggle_photo_compare(cx);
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
            PopoverAction::SelectVariant { id, label } => {
                let loc = self.ui_locale();
                self.switch_stream_variant(&id, cx);
                self.show_osd(format!("{} · {label}", loc.pick("清晰度", "Quality")), cx);
                self.notify_ui(cx);
            }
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
            PopoverAction::ToggleMute => self.toggle_mute(&ToggleMute, window, cx),
            PopoverAction::ToggleFavorite => self.toggle_favorite(&ToggleFavorite, window, cx),
            PopoverAction::FitImage => {
                self.dismiss_popover(cx);
                self.fit_image(&FitImage, window, cx);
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
            PopoverAction::ToggleImageSize => {
                self.toggle_image_size(&ToggleImageSize, window, cx);
            }
            PopoverAction::ToggleFilmstrip => self.toggle_filmstrip(&ToggleFilmstrip, window, cx),
            PopoverAction::ShuffleSlideshow => {
                self.dismiss_popover(cx);
                self.toggle_slideshow_shuffle(cx);
            }
            PopoverAction::ToggleSlideshow => {
                self.dismiss_popover(cx);
                self.toggle_slideshow(&ToggleSlideshow, window, cx);
            }
            PopoverAction::RotateCw => self.rotate_cw(&RotateCw, window, cx),
            PopoverAction::ToggleHFlip => self.toggle_hflip(&ToggleHFlip, window, cx),
            PopoverAction::ToggleVFlip => self.toggle_vflip(&ToggleVFlip, window, cx),
            PopoverAction::JumpToTime => {
                self.dismiss_popover(cx);
                self.jump_to_time(&JumpToTime, window, cx);
            }
            PopoverAction::AddTimeMarker => {
                self.dismiss_popover(cx);
                self.add_time_marker(&AddTimeMarker, window, cx);
                self.notify_ui(cx);
            }
            PopoverAction::CycleAbLoop => {
                self.dismiss_popover(cx);
                self.cycle_ab_loop(&CycleAbLoop, window, cx);
                self.notify_ui(cx);
            }
            PopoverAction::ClearAbLoop => {
                self.dismiss_popover(cx);
                self.clear_ab_loop(&ClearAbLoop, window, cx);
                self.notify_ui(cx);
            }
            PopoverAction::FrameBack => {
                self.dismiss_popover(cx);
                self.frame_back(&FrameBack, window, cx);
                self.notify_ui(cx);
            }
            PopoverAction::FrameForward => {
                self.dismiss_popover(cx);
                self.frame_forward(&FrameForward, window, cx);
                self.notify_ui(cx);
            }
            PopoverAction::TakeScreenshot => {
                self.dismiss_popover(cx);
                self.take_screenshot(&TakeScreenshot, window, cx);
                self.notify_ui(cx);
            }
            PopoverAction::ToggleInfo => {
                self.dismiss_popover(cx);
                self.toggle_info(&ToggleInfo, window, cx);
                self.notify_ui(cx);
            }
            PopoverAction::SelectChapter(i) => {
                let out = self.app.playback_mut().select_chapter(i);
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
