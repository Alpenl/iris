use anyhow::Result;

use crate::library::Kind;
use crate::player::{SeekStatus, TransportEffect, machine::MpvOp};

use super::{Command, PlayerActionError, Session};

impl Session {
    pub fn execute(&mut self, command: Command) -> Result<TransportEffect> {
        let Some(command) = self
            .state()
            .resolve_chapter_command(command, self.enhancements.timeline_owner.is_some())
        else {
            return Ok(TransportEffect::None);
        };
        let effect = command.transport_effect();
        // mpv can accept a queued seek and then reject it in the demuxer
        // without sending a Seek event. Do not retire the current handoff.
        if effect == TransportEffect::Seek && self.seekable() == Some(false) {
            return Err(PlayerActionError::NotSeekable.into());
        }
        if (effect.repositions()
            || (matches!(command, Command::TogglePlayback | Command::SetPaused(false))
                && self.machine.state.ended))
            && let Some(playback) = self.machine.source.scoped_playback()
        {
            playback.stream.advance_seek()?;
        }

        // mpv can coalesce 1 → 2 → 1 before emitting any aid notification.
        // Revoke before dispatch without clearing a still-valid decoder snapshot.
        if matches!(command, Command::NextAudio)
            || matches!(command, Command::SelectAudio(id) if id != self.state().audio.parse().ok())
        {
            self.machine.advance_audio_revision();
            self.set_audio_analysis_mode(crate::player::AudioAnalysisMode::Off);
        }

        if let Some(pure_res) = self.machine.reduce_pure_command(&command) {
            let mut ops = pure_res?;
            if ops.is_empty() {
                return Ok(TransportEffect::None);
            }
            if effect != TransportEffect::None {
                // Playing from EOF emits a seek followed by unpause. The last
                // command fences all earlier operations in this submission.
                let Some(MpvOp::CommandAsync(args)) = ops.pop() else {
                    unreachable!("transport commands end in an asynchronous mpv command");
                };
                let receipt = self.receipts.next()?;
                ops.push(MpvOp::CommandWithReply { receipt, args });
                self.run_ops(ops)?;
                let state = &mut self.machine.state;
                match effect {
                    TransportEffect::Pause => state.pause_receipt = Some(receipt),
                    TransportEffect::Seek => state.seek_status = SeekStatus::Submitted(receipt),
                    TransportEffect::Step
                        if matches!(
                            state.seek_status,
                            SeekStatus::Settled | SeekStatus::Stepping(_)
                        ) =>
                    {
                        state.seek_status = SeekStatus::Stepping(receipt);
                    }
                    _ => {}
                }
            } else {
                self.run_ops(ops)?;
            }
            return Ok(effect);
        }

        match command {
            Command::LoadSubtitle(path) => {
                let raw_in = super::super::mpv_path(&path)?;
                if raw_in.split_once("://").is_some_and(|(scheme, _)| {
                    !scheme.is_empty()
                        && scheme
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
                }) {
                    return Err(PlayerActionError::InvalidSubtitlePath.into());
                }
                let resolved = crate::library::safe_resolve_path(&path);
                if !(resolved.is_absolute()
                    && std::fs::metadata(&resolved).is_ok_and(|m| m.is_file()))
                {
                    return Err(PlayerActionError::SubtitleFileNotFound.into());
                }
                let ops = self.machine.queue_or_emit_local_subtitle(
                    &resolved,
                    self.enhancements.tracks.has_pending_adds(),
                    self.enhancements.tracks.has_any_tracks(),
                )?;
                self.run_ops(ops)?;
            }
            // Plugin commands can reach Session directly without the UI action checks.
            Command::RotateMedia(_) | Command::ToggleHFlip | Command::ToggleVFlip
                if !matches!(self.kind(), Some(Kind::Photo | Kind::Video)) || self.is_failed() =>
            {
                return Ok(TransportEffect::None);
            }
            Command::RotateMedia(delta_deg) => {
                let next = (self.visual.extra_rotate + delta_deg.rem_euclid(360) as u16) % 360;
                if self.is_native_photo() {
                    self.visual.extra_rotate = next;
                } else if self.uses_filter_orientation() {
                    let previous = std::mem::replace(&mut self.visual.extra_rotate, next);
                    if let Err(error) = self.apply_vf_filters() {
                        self.visual.extra_rotate = previous;
                        return Err(error);
                    }
                } else {
                    self.mpv
                        .command_async(&["set", "video-rotate", &next.to_string()])?;
                    self.visual.extra_rotate = next;
                }
            }
            command @ (Command::ToggleHFlip | Command::ToggleVFlip) => {
                let horizontal = matches!(command, Command::ToggleHFlip);
                let previous = (self.machine.state.hflip, self.machine.state.vflip);
                if horizontal != self.display_axes_swapped() {
                    self.machine.state.hflip = !self.machine.state.hflip;
                } else {
                    self.machine.state.vflip = !self.machine.state.vflip;
                }
                if !self.is_native_photo()
                    && let Err(error) = self.apply_vf_filters()
                {
                    (self.machine.state.hflip, self.machine.state.vflip) = previous;
                    // Filter submission may already have changed the hardware decoder.
                    let _ = self.apply_vf_filters();
                    return Err(error);
                }
            }
            _ => unreachable!("handled by PlayerMachine::reduce_pure_command"),
        }
        Ok(effect)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::{Command, Kind, Session};
    use crate::photo::Photo;
    use crate::player::MonitorLutFilter;
    use crate::player::machine::{MediaIdentity, OpeningTransport};

    struct RejectedFilter;

    impl MonitorLutFilter for RejectedFilter {
        fn filter_spec(&self) -> anyhow::Result<String> {
            anyhow::bail!("filter unavailable")
        }
    }

    #[test]
    fn direct_commands_skip_nonvisual_sources_and_preserve_orientation_on_filter_error() {
        let mut session = Session::new_headless(true).unwrap();
        let transforms = || {
            [
                Command::RotateMedia(90),
                Command::ToggleHFlip,
                Command::ToggleVFlip,
            ]
        };
        for command in transforms() {
            session.execute(command).unwrap();
        }
        assert_eq!(session.display_rotation(), 0);
        assert_eq!(session.display_flips(), (false, false));
        for kind in [Kind::Audio, Kind::Photo] {
            session.machine.begin_load(
                1,
                MediaIdentity {
                    local_path: None,
                    uri: "memory://transform-test".into(),
                    title: None,
                    private_identity: false,
                    kind,
                    photo: (kind == Kind::Photo).then_some(Photo {
                        filter_orientation: true,
                        ..Default::default()
                    }),
                },
                false,
                OpeningTransport::Local,
                false,
            );
            session.enhancements.monitor_lut = Some(Arc::new(RejectedFilter));
            if kind == Kind::Photo {
                session.visual.extra_rotate = 180;
                session.machine.state.hflip = true;
            }
            let rotation = session.display_rotation();
            let flips = session.display_flips();
            for command in transforms() {
                let result = session.execute(command);
                if kind == Kind::Photo {
                    assert_eq!(result.unwrap_err().to_string(), "filter unavailable");
                } else {
                    result.unwrap();
                }
                assert_eq!(session.display_rotation(), rotation);
                assert_eq!(session.display_flips(), flips);
            }
        }
        session.shutdown();
    }
}
