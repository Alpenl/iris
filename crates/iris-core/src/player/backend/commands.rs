use anyhow::Result;

use crate::library::Kind;
use crate::player::{
    SeekStatus, TrackKind, TransportEffect,
    machine::{MediaSourceState, MpvOp},
};

use super::{Command, PlayerActionError, Session};

impl Session {
    pub fn execute(&mut self, command: Command) -> Result<TransportEffect> {
        let Some(command) = self
            .machine
            .resolve_chapter_command(command, self.enhancements.timeline_owner.is_some())
        else {
            return Ok(TransportEffect::None);
        };
        let effect = command.transport_effect();
        if effect == TransportEffect::Step {
            let state = self.state();
            // Backstep and subtitle navigation need a settled reference.
            // Forward steps can accumulate in mpv's native frame counter.
            if state.seek_status != SeekStatus::Settled
                && !(matches!(command, Command::FrameStep) && state.seek_status.advancing_frame())
            {
                return Ok(TransportEffect::None);
            }
            // A source can default to Video even when it has no video
            // output. mpv then accepts frame-step but never pauses.
            if matches!(command, Command::FrameStep | Command::FrameBackStep)
                && (self.kind() != Some(Kind::Video)
                    || state.video_size.0 <= 0
                    || state.video_size.1 <= 0
                    || (state.ended && matches!(command, Command::FrameStep)))
            {
                return Ok(TransportEffect::None);
            }
        }
        // mpv can accept a queued seek and then reject it in the demuxer
        // without sending a Seek event. Do not retire the current handoff.
        if (effect == TransportEffect::Seek
            || effect == TransportEffect::Step && !matches!(command, Command::FrameStep)
            || matches!(command, Command::CycleAbLoop | Command::SetAbLoop { .. }))
            && self.seekable() == Some(false)
        {
            return Err(PlayerActionError::NotSeekable.into());
        }
        if (effect.repositions()
            || (matches!(command, Command::TogglePlayback | Command::SetPaused(false))
                && self.machine.state.ended))
            && let Some(playback) = self.machine.source.scoped_playback()
        {
            playback.stream.advance_seek()?;
        }

        // mpv silently disables playback of a track when given a stale id.
        // Leave native selection available while new tracks are being added.
        let track = match command {
            Command::SelectAudio(Some(id)) => Some((TrackKind::Audio, id)),
            Command::SelectSubtitle(Some(id)) | Command::SelectSecondarySubtitle(Some(id)) => {
                Some((TrackKind::Sub, id))
            }
            _ => None,
        };
        if let Some((kind, id)) = track
            && self.machine.tracks_complete
            && matches!(&self.machine.source, MediaSourceState::Loaded { dirty, .. } if !dirty.tracks)
            && !self.enhancements.tracks.has_pending_adds()
            && !self.machine.source.has_in_flight_scoped_adds()
            && self.machine.pending_external_subtitles.is_empty()
            && !self
                .state()
                .tracks
                .iter()
                .any(|t| t.kind == kind && t.id == id)
        {
            return Ok(TransportEffect::None);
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
                // A seek clears mpv's frame counter without restoring pause.
                // Finish that temporary playback before a seek or an explicit
                // resume, which otherwise leaves the auto-pause armed.
                if self.state().seek_status.advancing_frame()
                    && (effect == TransportEffect::Seek
                        || matches!(command, Command::SetPaused(false) | Command::TogglePlayback))
                {
                    ops.push(MpvOp::cmd_async(&["set", "pause", "yes"]));
                }
                let receipt = self.receipts.next()?;
                ops.push(MpvOp::CommandWithReply { receipt, args });
                self.run_ops(ops)?;
                self.machine.state.track_submission(&command, receipt);
            } else {
                self.run_ops(ops)?;
            }
            return Ok(effect);
        }

        match command {
            Command::LoadSubtitle { path, slot } => {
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
                let repaired = self.subtitle_repair.prepare(&resolved);
                let resolved = repaired.as_deref().unwrap_or(resolved.as_path());
                let ops = self.machine.queue_or_emit_local_subtitle(
                    resolved,
                    slot,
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
