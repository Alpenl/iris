//! The shortcut catalog owns bindings and focus routing. Both the palette
//! and keyboard use the same confirmed clock and selected track identities.
use super::{Desktop, Primary, SubtitleAction};
use gpui::{Context, Window};
use iris_app::{Action, shortcuts::Command};

impl Desktop {
    pub(in crate::ui) fn subtitle_command_available(&self, cmd: Command) -> bool {
        use Command::*;
        if self.choosing || self.subtitle_owner().is_none() {
            return false;
        }
        let snapshot = &self.subtitles.snapshot;
        let can_seek = |time| {
            self.player
                .state()
                .duration
                .is_some_and(|total| time < total)
        };
        match cmd {
            ToggleSubs => snapshot.selected.iter().any(Option::is_some),
            CycleSub => !snapshot.tracks.is_empty(),
            SubSeekPrev => snapshot.previous.is_some_and(can_seek),
            SubSeekNext => snapshot.next.is_some_and(can_seek),
            SubDelayBack => !snapshot.tracks.is_empty() && snapshot.delay_ms > -60_000,
            SubDelayForward => !snapshot.tracks.is_empty() && snapshot.delay_ms < 60_000,
            SubDelayReset => snapshot.delay_ms != 0,
            LoadSubtitle => true,
            _ => false,
        }
    }

    pub(in crate::ui) fn subtitle_command(
        &mut self,
        cmd: Command,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use Command::*;
        if self.modal_open() || !self.subtitle_command_available(cmd) {
            return;
        }
        let snapshot = &self.subtitles.snapshot;
        let action = match cmd {
            ToggleSubs => {
                self.toggle_subtitles(cx);
                return;
            }
            LoadSubtitle => {
                if let Some(id) = self.subtitle_owner() {
                    self.choose_subtitle(id, Primary, window, cx);
                }
                return;
            }
            CycleSub => {
                let next = snapshot.selected[0]
                    .and_then(|id| snapshot.tracks.iter().position(|&track| track == id))
                    .map_or(0, |index| index + 1);
                let id = snapshot.tracks.get(next).copied();
                self.cancel_subtitle_read();
                SubtitleAction::Select(Primary, id)
            }
            SubSeekPrev | SubSeekNext => {
                let time = if cmd == SubSeekPrev {
                    snapshot.previous
                } else {
                    snapshot.next
                };
                if let Some(time) = time {
                    self.perform(Action::Seek(time), cx);
                }
                return;
            }
            SubDelayBack => SubtitleAction::DelayByMs(-100),
            SubDelayForward => SubtitleAction::DelayByMs(100),
            SubDelayReset => SubtitleAction::ResetDelay,
            _ => return,
        };
        self.perform(Action::Subtitle(action), cx);
    }

    pub(super) fn toggle_subtitles(&mut self, cx: &mut Context<Self>) {
        self.subtitles.visible = !self.subtitles.visible;
        cx.notify();
    }

    pub(super) fn cancel_subtitle_read(&mut self) {
        self.subtitles.reading = [None, None];
        for revision in &mut self.subtitles.revision {
            *revision += 1;
        }
    }
}
