//! Popover action definitions, keyboard navigation, and action dispatch on [`WindowShell`].

use gpui::{Context, SharedString, Window};

use super::{PopoverSection, build_model};
use crate::ui::WindowShell;
use crate::ui::nav::MenuKey;
use crate::ui::state::{ChapterTarget, PopoverKind};
use iris_app::UiLocale;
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
    ToggleSecondaryFollow(i64),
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
    ToggleSection(PopoverSection),
    OpenNotes,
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
    pub(in crate::ui) fn selected_chapter_index(&self) -> Option<usize> {
        let PopoverAction::SelectChapter(target) = self.live_popover_selection()?.action else {
            return None;
        };
        target.resolve(
            self.playback().committed_generation(),
            &self.playback_view().state().chapters,
        )
    }

    #[cfg(any(debug_assertions, feature = "devtools"))]
    pub(in crate::ui) fn photo_width_menu_index(&self) -> Option<usize> {
        if self.overlays.popover != Some(PopoverKind::PhotoZoom) {
            return None;
        }
        super::PopoverModel(super::menus::photo_zoom_nodes(self))
            .rows()
            .position(|(_, action, _)| matches!(action, PopoverAction::FitPhotoWidth))
            .map(|index| index + usize::from(self.overlays.popover_view.from_more))
    }

    pub(in crate::ui) fn dismiss_popover(&mut self, cx: &mut Context<Self>) {
        self.overlays.close_popover();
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
            PopoverAction::ToggleSecondaryFollow(id) => {
                let state = self.playback_view().state();
                if !state.secondary_subs_visible
                    || state.secondary_sub.parse::<i64>().ok() != Some(id)
                {
                    return;
                }
                let follow = !self.settings().secondary_sub_follow_primary;
                let (out, wb) = self.app.set_secondary_sub_follow_primary(follow);
                self.apply_remembered_playback_action(out, wb, cx);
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
                    match loc {
                        UiLocale::ZhHans => format!("输出到 {osd_label}"),
                        UiLocale::En => format!("Output to {osd_label}"),
                    },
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
                    self.apply_photo_view(view, cx);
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
                self.overlays.open_popover_from_more(target);
                self.notify_ui(cx);
            }
            PopoverAction::ToggleSection(section) => {
                self.overlays.popover_view.toggle(section);
                self.notify_ui(cx);
            }
            PopoverAction::OpenNotes => {
                self.dismiss_popover(cx);
                self.open_notes(!self.settings().privacy_mode, cx);
            }
            PopoverAction::FitPhotoWidth => {
                self.dismiss_popover(cx);
                if let Some(view) = self.photo_view_at_width() {
                    self.apply_photo_view(view, cx);
                }
                self.notify_ui(cx);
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
        let model = build_model(self, kind, window, cx);
        let target = command
            .target(model.focused_index(self), model.entry_count(), |_| true)
            .and_then(|ix| model.entry_at(ix));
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
        crate::ui::kit::list_row::reveal_menu_row(&self.overlays.popover_rows, entry.node);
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
    fn rows_appearing_above_cannot_move_the_selection_to_another_action() {
        let info = PopoverAction::dismiss("toggle_info");
        let shot = PopoverAction::dismiss("take_screenshot");
        let clear = PopoverAction::stay("clear_ab_loop");
        let selected = PopoverSelection {
            generation: 1,
            label: "Info".into(),
            action: info.clone(),
        };
        let locate = |rows: &[&PopoverAction]| {
            rows.iter()
                .position(|row| selected.matches(&"Info".into(), row))
        };
        assert_eq!(locate(&[&shot, &info]), Some(1));
        assert_eq!(locate(&[&shot, &clear, &info]), Some(2));
        assert_eq!(locate(&[&shot, &clear]), None);
        assert!(!selected.matches(&"Other".into(), &info));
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
            "jump_to_time",
            "cycle_ab_loop",
            "frame_back",
            "frame_forward",
            "clear_ab_loop",
            "take_screenshot",
            "toggle_info",
            "toggle_mute",
            "toggle_filmstrip",
            "fullscreen_display_1",
            "fullscreen_display_2",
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
