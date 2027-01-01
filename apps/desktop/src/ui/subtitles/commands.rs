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
        let has_tracks = !snapshot.tracks.is_empty() || !snapshot.embedded.is_empty();
        match cmd {
            ToggleSubs => {
                snapshot.selected.iter().any(Option::is_some)
                    || snapshot.embedded_selected.is_some()
                    || self.subtitles.rested.is_some()
            }
            CycleSub => has_tracks,
            SubSeekPrev => snapshot.previous.is_some_and(can_seek),
            SubSeekNext => snapshot.next.is_some_and(can_seek),
            SubDelayBack => has_tracks && snapshot.delay_ms > -60_000,
            SubDelayForward => has_tracks && snapshot.delay_ms < 60_000,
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
                // The menu's order: embedded, then external, then off.
                let choices: Vec<_> = snapshot
                    .embedded
                    .iter()
                    .map(|track| SubtitleAction::Embedded(Some(track.id)))
                    .chain(
                        (snapshot.tracks.iter())
                            .map(|&id| SubtitleAction::Select(Primary, Some(id))),
                    )
                    .collect();
                let current = match snapshot.embedded_selected {
                    Some(id) => SubtitleAction::Embedded(Some(id)),
                    None => SubtitleAction::Select(Primary, snapshot.selected[0]),
                };
                let next = choices.iter().position(|&choice| choice == current);
                let next = choices.get(next.map_or(0, |index| index + 1)).copied();
                self.cancel_subtitle_read();
                self.subtitles.visible = true;
                next.unwrap_or_else(|| self.no_primary_subtitle())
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

    pub(in crate::ui) fn toggle_subtitles(&mut self, cx: &mut Context<Self>) {
        let snapshot = &self.subtitles.snapshot;
        let external = snapshot.selected.iter().any(Option::is_some);
        // The player draws an embedded track, so hiding it switches it off.
        let embedded = match snapshot.embedded_selected {
            Some(id) => {
                self.subtitles.rested = Some(id);
                Some(None)
            }
            None => self
                .subtitles
                .rested
                .take()
                .filter(|_| snapshot.selected[0].is_none())
                .map(Some),
        };
        if let Some(id) = embedded {
            self.subtitles.visible = id.is_some() || !external;
            self.perform(Action::Subtitle(SubtitleAction::Embedded(id)), cx);
        } else {
            self.subtitles.visible = !self.subtitles.visible;
        }
        cx.notify();
    }

    /// Only one kind of primary subtitle is ever on.
    pub(super) fn no_primary_subtitle(&self) -> SubtitleAction {
        if self.subtitles.snapshot.embedded_selected.is_some() {
            SubtitleAction::Embedded(None)
        } else {
            SubtitleAction::Select(Primary, None)
        }
    }

    pub(super) fn cancel_subtitle_read(&mut self) {
        self.subtitles.reading = [None, None];
        for revision in &mut self.subtitles.revision {
            *revision += 1;
        }
    }
}
