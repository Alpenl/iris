//! Keyboard bindings and the command palette use one revalidated route.
use super::route::{Operation, Target};
use crate::ui::Desktop;
use gpui::{Context, Window};
use iris_app::{
    LoadId, Phase, PlaybackMode,
    shortcuts::{Command, Content},
};

impl Desktop {
    pub(in crate::ui) fn command_owner(&self) -> Option<LoadId> {
        self.media
            .as_ref()
            .map(|media| media.id())
            .filter(|id| self.player.is_current(*id))
    }

    pub(in crate::ui) fn shortcut_content(&self) -> Content {
        if !matches!(
            self.player.phase(),
            Phase::Playing | Phase::Paused | Phase::Ended
        ) {
            Content::Idle
        } else if self.player.state().still_image {
            Content::Image
        } else if self.player.state().can_step_frames || self.video.layout().is_some() {
            Content::Video
        } else {
            Content::Audio
        }
    }

    pub(super) fn command_target(&self) -> Target {
        Target {
            owner: self.command_owner(),
            content: self.shortcut_content(),
        }
    }

    fn plan_command(&self, command: Command, owner: Option<LoadId>) -> Option<Operation> {
        let target = self.command_target();
        if self.choosing || target.owner != owner {
            return None;
        }
        let operation = target.plan(command, &self.player, self.speed.step_points())?;
        match operation {
            Operation::PrivateWindow if !self.can_open_private() => None,
            Operation::Preset if !self.can_cycle_preset() => None,
            Operation::Directory if !self.directory_available() => None,
            Operation::Details if !self.details_available() => None,
            Operation::Filmstrip if !self.filmstrip_available() => None,
            Operation::Slideshow if !self.slideshow_available() => None,
            Operation::Subtitle if !self.subtitle_command_available(command) => None,
            Operation::Marker if !self.marker_available(command) => None,
            Operation::Screenshot if !self.screenshot_available() => None,
            Operation::Stats if !self.stats_available() => None,
            Operation::Trash if !self.photo_trash_available() => None,
            Operation::PhotoMark if !self.photo_marks_available() => None,
            _ => Some(operation),
        }
    }

    pub(in crate::ui) fn command_available(&self, command: Command, owner: Option<LoadId>) -> bool {
        self.plan_command(command, owner).is_some()
    }

    pub(in crate::ui) fn execute_command(
        &mut self,
        command: Command,
        owner: Option<LoadId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.modal_open() || self.choosing || owner != self.command_owner() {
            return false;
        }
        if command == Command::PhotoCompare {
            return owner.is_some() && self.begin_culling(window, cx);
        }
        if matches!(
            command,
            Command::NextHighlight | Command::PlayHighlights | Command::NoteHighlight
        ) {
            return owner.is_some()
                && command.applies(self.shortcut_content())
                && self.study_command(command, window, cx);
        }
        let Some(operation) = self.plan_command(command, owner) else {
            return false;
        };
        if command == Command::PhotoAdvance && self.gallery.slideshow_active() {
            self.stop_slideshow(window, cx);
            return true;
        }
        match operation {
            Operation::Slideshow => {
                return self.slideshow_command(command == Command::PhotoShuffle, window, cx);
            }
            Operation::Perform(action) => self.perform(action, cx),
            Operation::Select(step) => {
                if self.step_slideshow(step, window, cx) {
                    return true;
                }
                self.checkpoint_progress(cx);
                let Some(action) = self.player.step_queue(step) else {
                    return false;
                };
                self.queue_action(action, window, cx);
            }
            Operation::CycleMode | Operation::ToggleLoop => {
                let mode = if command == Command::CyclePlaybackMode {
                    self.player.cycle_playback_mode()
                } else {
                    self.player.toggle_loop()
                };
                self.message = Some(match mode {
                    PlaybackMode::Pause => "播完暂停",
                    PlaybackMode::Next => "按顺序播放",
                    PlaybackMode::RepeatAll => "列表循环",
                    PlaybackMode::Loop => "单项循环",
                    PlaybackMode::Shuffle => "随机播放",
                });
                cx.notify();
            }
            Operation::Choose { folder } => self.choose(folder, window, cx),
            Operation::Window => self.new_window(window, cx),
            Operation::PrivateWindow => return self.new_private_window(window, cx),
            Operation::Fullscreen => self.toggle_display(window, cx),
            Operation::Palette => self.begin_palette(false, window, cx),
            Operation::Settings => self.begin_palette(true, window, cx),
            Operation::Preset => return self.cycle_preset(window, cx),
            Operation::Scale(direction) => {
                self.cancel_preview(cx);
                self.appearance.scale(direction);
                cx.notify();
            }
            Operation::Directory => self.toggle_directory(window, cx),
            Operation::Details => self.begin_details(window, cx),
            Operation::Filmstrip => self.toggle_filmstrip(window, cx),
            Operation::Subtitle => self.subtitle_command(command, window, cx),
            Operation::Marker => self.marker_command(command, cx),
            Operation::Screenshot => self.begin_screenshot(window, cx),
            Operation::Stats => self.toggle_stats(cx),
            Operation::Trash => self.begin_photo_trash(window, cx),
            Operation::PhotoMark => return self.photo_mark_command(command, window, cx),
            Operation::Jump => self.begin_jump(window, cx),
            Operation::Quit => self.request_quit(window, cx),
        }
        true
    }
}
