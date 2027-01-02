//! mpv reads interleaved subtitles when it presents a video frame. Once
//! paused it does not revisit that frame as the demuxer reads ahead
//! (player/video.c, player/playloop.c and sub/dec_sub.c). Establish a
//! seekable range at the actual frame, then present that frame from the
//! filled range. Only the subsequent sub-seek can satisfy the user input.
use super::{
    Action, BUSY_WAIT, Duration, Error, Event, Format, Instant, Motion, Mpv, Observed,
    PendingReply, Receipts, Request, SubtitleAction, Value, Waiting,
};

// In mpv's prune_old_packets, zero disables borrowing. One byte
// offsets the reserved byte, borrowing only unused forward space.
const BACK_BYTES: &str = "demuxer-max-back-bytes";
const IDLE: &str = "demuxer-cache-idle";

enum Phase {
    // A sid refresh can discard the preceding keyframe. The very first
    // seek needs the same preroll as a paused audio-track switch, or it
    // can land after a VFR gap before even the first read.
    Preroll,
    // With sid just reselected the paused demuxer can be empty, or
    // halfway through a refresh. Seeking before retaining past data
    // starts it reading and keeps mpv from joining a partial range
    // that drops the next sparse packet (demux.c: attempt_range_joining).
    Prime(Motion),
    Refresh { retry_at: Option<Instant> },
    Enabling,
    Buffer(Motion),
    Filling { retry_at: Option<Instant> },
    Decode(Motion),
    Restore { proceed: bool, until: Instant },
    RestorePreroll { proceed: bool, until: Instant },
    Recover(Motion),
}

pub(super) struct Preparation {
    request: SubtitleAction,
    frame: Duration,
    deadline: Instant,
    phase: Phase,
    serial: u64,
    reply: Option<bool>,
}

#[derive(Debug, PartialEq)]
enum Next {
    Enable,
    Wait,
    Seek(Duration),
    ReadClock,
    ReadIdle,
    Restore,
    RestorePreroll,
    Submit,
    Reject,
}

impl Preparation {
    pub(super) fn needed(current: &Observed) -> bool {
        !current.live && current.state.paused && !current.state.ended && current.can_step_frames()
    }

    pub(super) fn awaiting_cache_read(&self) -> bool {
        matches!(
            self.phase,
            Phase::Refresh { retry_at: Some(_) } | Phase::Filling { retry_at: Some(_) }
        )
    }

    fn new(request: SubtitleAction, frame: Duration, serial: u64, now: Instant) -> Self {
        Self {
            request,
            frame,
            deadline: now + Duration::from_secs(3),
            phase: Phase::Preroll,
            serial,
            reply: None,
        }
    }

    pub(super) fn observe(&mut self, current: &mut Observed, event: &Event, now: Instant) {
        if let Phase::Refresh { retry_at } | Phase::Filling { retry_at } = &mut self.phase {
            if let Event::GetPropertyReply {
                id,
                name,
                value,
                error,
            } = event
                && *id == self.serial
                && retry_at.is_none()
                && self.reply.is_none()
            {
                self.reply = match (*error, name.as_str(), value) {
                    (0, IDLE, Value::Flag(true)) => Some(true),
                    (0, IDLE, Value::Flag(false)) => {
                        *retry_at = Some(now + BUSY_WAIT);
                        None
                    }
                    _ => Some(false),
                };
            }
            return;
        }
        if let Event::CommandReply { id, error } = event
            && *id == self.serial
        {
            self.reply = Some(*error == 0);
        }
        if let Phase::Prime(motion)
        | Phase::Buffer(motion)
        | Phase::Decode(motion)
        | Phase::Recover(motion) = &mut self.phase
        {
            motion.observe(event);
            motion.read_clock(event, current, now);
        }
    }

    fn restore(&mut self, proceed: bool, serial: u64, now: Instant) -> Next {
        let until = now + Duration::from_secs(3);
        self.serial = serial;
        self.reply = None;
        if matches!(
            self.phase,
            Phase::Preroll
                | Phase::Prime(_)
                | Phase::Refresh { .. }
                | Phase::Enabling
                | Phase::Buffer(_)
        ) {
            self.phase = Phase::RestorePreroll { proceed, until };
            Next::RestorePreroll
        } else {
            self.phase = Phase::Restore { proceed, until };
            Next::Restore
        }
    }

    fn poll(&mut self, current: &Observed, serial: u64, now: Instant) -> Result<Next, Error> {
        let valid = now < self.deadline
            && Self::needed(current)
            && current
                .subtitles
                .resolve_line(self.request, self.frame, current.state.duration)
                == Some(Action::Subtitle(self.request));
        if let Phase::Restore { proceed, until } | Phase::RestorePreroll { proceed, until } =
            self.phase
        {
            // No later command may inherit the temporary cache policy.
            if now >= until || self.reply == Some(false) {
                return Err(Error::Decoder);
            }
            // A restore reply may overtake a delayed frame. Keep the
            // position private until mpv has actually finished seeking.
            return Ok(if self.reply.is_none() || current.seeking {
                Next::Wait
            } else if matches!(self.phase, Phase::RestorePreroll { .. }) {
                // The second seek must be inside the newly filled range,
                // not at the preroll's earlier keyframe boundary.
                if !proceed || !valid {
                    return Ok(self.restore(false, serial, now));
                }
                self.phase = Phase::Filling { retry_at: None };
                self.serial = serial;
                self.reply = None;
                Next::ReadIdle
            } else if current.state.paused && current.state.position != self.frame {
                // A cache may lack the keyframe before our target. mpv
                // can then pick the first keyframe *after* it. Undo that
                // motion after restoring the normal buffer budget.
                self.phase = Phase::Recover(
                    Motion::begin(Action::Seek(self.frame), current.state.position, now).unwrap(),
                );
                self.serial = serial;
                self.reply = None;
                Next::Seek(self.frame)
            } else if proceed && valid && current.state.position == self.frame {
                Next::Submit
            } else {
                Next::Reject
            });
        }
        if let Phase::Recover(motion) = &self.phase {
            if now >= motion.deadline || self.reply == Some(false) {
                return Err(Error::Decoder);
            }
        } else if let Phase::Prime(motion) | Phase::Buffer(motion) | Phase::Decode(motion) =
            &self.phase
            && self.reply != Some(false)
        {
            // An accepted seek can still be queued while seeking=false.
            // Even a revoked input must drain its own Seek, Restart and
            // clock read. Retire the client if that cannot be proved.
            if now >= motion.deadline {
                return Err(Error::Decoder);
            }
        } else if !valid || self.reply == Some(false) {
            return Ok(self.restore(false, serial, now));
        }
        // mpv's handle_update_cache can stop scheduling MP_EVENT_CACHE_UPDATE
        // on a paused frame while its last observed idle value is still false.
        // Only request a fresh sample after the prior read returned busy.
        if let Phase::Refresh { retry_at } | Phase::Filling { retry_at } = &mut self.phase
            && retry_at.is_some_and(|at| now >= at)
        {
            *retry_at = None;
            self.serial = serial;
            return Ok(Next::ReadIdle);
        }
        if self.reply.is_none() {
            return Ok(Next::Wait);
        }
        match &mut self.phase {
            Phase::Refresh { .. } => {
                self.phase = Phase::Enabling;
                self.serial = serial;
                self.reply = None;
                Ok(Next::Enable)
            }
            Phase::Preroll | Phase::Enabling | Phase::Filling { .. } => {
                let motion = Motion {
                    action: Action::Seek(self.frame),
                    origin: self.frame,
                    deadline: self.deadline,
                    waiting: Waiting::Seek,
                };
                self.phase = if matches!(self.phase, Phase::Preroll) {
                    Phase::Prime(motion)
                } else if matches!(self.phase, Phase::Enabling) {
                    Phase::Buffer(motion)
                } else {
                    Phase::Decode(motion)
                };
                self.serial = serial;
                self.reply = None;
                Ok(Next::Seek(self.frame))
            }
            Phase::Prime(motion)
            | Phase::Buffer(motion)
            | Phase::Decode(motion)
            | Phase::Recover(motion) => {
                match motion.waiting {
                    Waiting::Rejected => {
                        return if matches!(self.phase, Phase::Recover(_)) {
                            Err(Error::Decoder)
                        } else {
                            Ok(self.restore(false, serial, now))
                        };
                    }
                    Waiting::Settled if !current.seeking => {
                        motion.waiting = Waiting::CheckingClock(serial);
                        self.serial = serial;
                        return Ok(Next::ReadClock);
                    }
                    Waiting::Confirmed if !current.seeking => {}
                    _ => return Ok(Next::Wait),
                }
                if matches!(self.phase, Phase::Recover(_)) {
                    return if current.state.position == self.frame {
                        Ok(Next::Reject)
                    } else {
                        Err(Error::Decoder)
                    };
                }
                let proceed = valid && current.state.position == self.frame;
                if matches!(self.phase, Phase::Prime(_)) && proceed {
                    self.phase = Phase::Refresh { retry_at: None };
                    self.serial = serial;
                    self.reply = None;
                    return Ok(Next::ReadIdle);
                }
                Ok(self.restore(proceed, serial, now))
            }
            Phase::Restore { .. } | Phase::RestorePreroll { .. } => unreachable!(),
        }
    }
}

impl Receipts {
    pub(in crate::worker) fn staging_line(&self) -> bool {
        self.line.is_some()
    }

    pub(super) fn start_line(
        &mut self,
        client: &Mpv,
        request: SubtitleAction,
        frame: Duration,
    ) -> Option<Action> {
        let serial = self.next_id();
        if Request::EnablePreroll.send(client, serial).is_err() {
            return Some(Action::Subtitle(request));
        }
        self.last = serial;
        self.line = Some(Preparation::new(request, frame, serial, Instant::now()));
        None
    }

    pub(in crate::worker) fn cancel_line(&mut self, client: &Mpv) {
        if let Some(id) = self.motion.as_ref().and_then(Motion::line_observer) {
            let _ = client.unobserve_property(id);
        }
        if self.line.take().is_some() {
            // Shutdown retires the client. Do not wait for a stopped stream.
            let _ = client.command_async(&["set", BACK_BYTES, "0"]);
            let _ = client.set_property_f64_async("hr-seek-demuxer-offset", 0.0);
        }
    }

    pub(super) fn poll_line(
        &mut self,
        client: &Mpv,
        current: &Observed,
        now: Instant,
    ) -> Result<Option<Action>, Error> {
        let serial = self.next_id();
        let mut line = self.line.take().unwrap();
        let next = match line.poll(current, serial, now) {
            Ok(next) => next,
            Err(error) => {
                self.line = Some(line);
                self.cancel_line(client);
                return Err(error);
            }
        };
        let action = Action::Subtitle(line.request);
        let result = match next {
            Next::Enable => client.command_with_reply(serial, &["set", BACK_BYTES, "1"]),
            Next::Wait => {
                self.line = Some(line);
                return Ok(None);
            }
            Next::Seek(frame) => Request::Resync(frame).send(client, serial),
            Next::ReadClock => client.get_property_async(serial, "time-pos", Format::Double),
            Next::ReadIdle => client.get_property_async(serial, IDLE, Format::Flag),
            Next::Restore => client.command_with_reply(serial, &["set", BACK_BYTES, "0"]),
            Next::RestorePreroll => Request::Restore.send(client, serial),
            Next::Reject => return Ok(Some(action)),
            Next::Submit => {
                let SubtitleAction::SeekLine { forward, .. } = line.request else {
                    unreachable!()
                };
                if client
                    .command_with_reply(serial, &["sub-seek", if forward { "1" } else { "-1" }])
                    .is_err()
                {
                    return Ok(Some(action));
                }
                self.last = serial;
                self.pending = Some(PendingReply { id: serial, action });
                self.motion = Some(Motion {
                    action,
                    origin: line.frame,
                    deadline: line.deadline,
                    waiting: Waiting::Seek,
                });
                return Ok(None);
            }
        };
        self.last = serial;
        if result.is_err() {
            if matches!(next, Next::Restore | Next::RestorePreroll)
                || matches!(line.phase, Phase::Recover(_))
            {
                return Err(Error::Decoder);
            }
            let restore_serial = self.alloc_id();
            match line.restore(false, restore_serial, now) {
                Next::RestorePreroll => Request::Restore.send(client, restore_serial),
                _ => client.command_with_reply(restore_serial, &["set", BACK_BYTES, "0"]),
            }
            .map_err(|_| Error::Decoder)?;
        }
        self.line = Some(line);
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paused(now: Instant) -> (Preparation, Observed) {
        let mut current = Observed {
            has_frame: true,
            ..Observed::default()
        };
        current.state.paused = true;
        current.state.position = Duration::from_millis(1400);
        current.state.duration = Some(Duration::from_secs(30));
        current.subtitles.embedded_tracks(&[iris_mpv::Track {
            kind: iris_mpv::TrackKind::Subtitle,
            id: 1,
            title: String::new(),
            language: "en".into(),
        }]);
        current.subtitles.embedded_selected(Some(1));
        let frame = current.state.position;
        let request = current
            .subtitles
            .snapshot(frame)
            .seek_line(true, current.state.duration)
            .unwrap();
        (Preparation::new(request, frame, 1, now), current)
    }

    fn reply(id: u64) -> Event {
        Event::CommandReply { id, error: 0 }
    }

    fn idle(id: u64, ready: bool) -> Event {
        Event::GetPropertyReply {
            id,
            name: IDLE.into(),
            value: Value::Flag(ready),
            error: 0,
        }
    }

    fn frame(line: &mut Preparation, current: &mut Observed, id: u64, now: Instant) {
        line.observe(current, &reply(id), now);
        line.observe(current, &Event::PlaybackRestart, now);
        assert_eq!(line.poll(current, id + 1, now), Ok(Next::Wait));
        line.observe(current, &Event::Seek, now);
        assert_eq!(line.poll(current, id + 1, now), Ok(Next::Wait));
        line.observe(current, &Event::PlaybackRestart, now);
        assert_eq!(line.poll(current, id + 1, now), Ok(Next::ReadClock));
        let clock = |id| Event::GetPropertyReply {
            id,
            name: "time-pos".into(),
            value: Value::Double(1.4),
            error: 0,
        };
        line.observe(current, &clock(id), now);
        assert_eq!(line.poll(current, id + 2, now), Ok(Next::Wait));
        line.observe(current, &clock(id + 1), now);
    }

    #[test]
    fn a_busy_cache_is_read_again_without_a_change_notification() {
        let now = Instant::now();
        let (mut line, mut current) = paused(now);
        line.phase = Phase::Filling { retry_at: None };
        line.serial = 6;
        let ordinary = Receipts::default().idle_wait();
        line.observe(&mut current, &idle(6, false), now);
        let mut receipts = Receipts {
            line: Some(line),
            ..Receipts::default()
        };
        assert_eq!(receipts.idle_wait(), BUSY_WAIT);
        let line = receipts.line.as_mut().unwrap();
        let due = now + BUSY_WAIT;
        for _ in 0..100 {
            line.observe(&mut current, &idle(6, true), now);
            assert_eq!(
                line.poll(&current, 7, due - Duration::from_nanos(1)),
                Ok(Next::Wait)
            );
        }
        assert_eq!(line.poll(&current, 7, due), Ok(Next::ReadIdle));
        assert_eq!(receipts.idle_wait(), ordinary);
        let line = receipts.line.as_mut().unwrap();
        let later = due + BUSY_WAIT;
        line.observe(&mut current, &idle(6, true), later);
        assert_eq!(line.poll(&current, 8, later), Ok(Next::Wait));
        line.observe(&mut current, &idle(7, true), later);
        assert_eq!(line.poll(&current, 8, later), Ok(Next::Seek(line.frame)));
    }

    #[test]
    fn an_unavailable_or_expired_cache_read_restores_and_rejects() {
        let now = Instant::now();
        for event in [
            idle(6, false),
            Event::GetPropertyReply {
                id: 6,
                error: -1,
                name: IDLE.into(),
                value: Value::Flag(true),
            },
        ] {
            let (mut line, mut current) = paused(now);
            line.phase = Phase::Filling { retry_at: None };
            line.serial = 6;
            line.observe(&mut current, &event, now);
            let at = if line.awaiting_cache_read() {
                line.deadline
            } else {
                now
            };
            assert_eq!(line.poll(&current, 7, at), Ok(Next::Restore));
            line.observe(&mut current, &idle(6, true), at);
            assert_eq!(line.poll(&current, 8, at), Ok(Next::Wait));
            line.observe(&mut current, &reply(7), at);
            assert_eq!(line.poll(&current, 8, at), Ok(Next::Reject));
        }
    }

    #[test]
    fn refresh_must_finish_before_the_buffered_and_decoded_frame_checks() {
        let now = Instant::now();
        let (mut line, mut current) = paused(now);
        assert!(matches!(line.phase, Phase::Preroll));
        line.observe(&mut current, &reply(0), now);
        assert_eq!(line.poll(&current, 2, now), Ok(Next::Wait));
        line.observe(&mut current, &reply(1), now);
        assert_eq!(line.poll(&current, 2, now), Ok(Next::Seek(line.frame)));
        frame(&mut line, &mut current, 2, now);
        assert_eq!(line.poll(&current, 4, now), Ok(Next::ReadIdle));
        line.observe(&mut current, &idle(4, false), now);
        assert_eq!(line.poll(&current, 5, now), Ok(Next::Wait));
        let now = now + BUSY_WAIT;
        assert_eq!(line.poll(&current, 5, now), Ok(Next::ReadIdle));
        line.observe(&mut current, &idle(4, true), now);
        assert_eq!(line.poll(&current, 6, now), Ok(Next::Wait));
        line.observe(&mut current, &idle(5, true), now);
        assert_eq!(line.poll(&current, 6, now), Ok(Next::Enable));
        line.observe(&mut current, &reply(6), now);
        assert_eq!(line.poll(&current, 7, now), Ok(Next::Seek(line.frame)));
        frame(&mut line, &mut current, 7, now);
        assert_eq!(line.poll(&current, 9, now), Ok(Next::RestorePreroll));
        line.observe(&mut current, &reply(9), now);
        assert_eq!(line.poll(&current, 10, now), Ok(Next::ReadIdle));
        for event in [
            idle(9, true),
            Event::PropertyChange {
                id: 10,
                name: IDLE.into(),
                value: Value::Flag(true),
            },
            Event::PlaybackRestart,
        ] {
            line.observe(&mut current, &event, now);
            assert_eq!(line.poll(&current, 11, now), Ok(Next::Wait));
        }
        line.observe(&mut current, &idle(10, true), now);
        assert_eq!(line.poll(&current, 11, now), Ok(Next::Seek(line.frame)));
        frame(&mut line, &mut current, 11, now);
        assert_eq!(line.poll(&current, 13, now), Ok(Next::Restore));
        line.observe(&mut current, &reply(10), now);
        assert_eq!(line.poll(&current, 14, now), Ok(Next::Wait));
        line.observe(&mut current, &reply(13), now);
        assert_eq!(line.poll(&current, 14, now), Ok(Next::Submit));
        current.subtitles.embedded_selected(None);
        current.subtitles.embedded_selected(Some(1));
        assert_eq!(line.poll(&current, 14, now), Ok(Next::Reject));
    }

    #[test]
    fn preroll_is_restored_if_the_first_seek_fails_or_the_refresh_is_revoked() {
        let now = Instant::now();
        for fail_seek in [true, false] {
            let (mut line, mut current) = paused(now);
            line.observe(&mut current, &reply(1), now);
            assert_eq!(line.poll(&current, 2, now), Ok(Next::Seek(line.frame)));
            let serial = if fail_seek {
                line.observe(&mut current, &Event::CommandReply { id: 2, error: -1 }, now);
                3
            } else {
                frame(&mut line, &mut current, 2, now);
                assert_eq!(line.poll(&current, 4, now), Ok(Next::ReadIdle));
                current.subtitles.embedded_selected(None);
                line.observe(&mut current, &idle(4, true), now);
                5
            };
            assert_eq!(line.poll(&current, serial, now), Ok(Next::RestorePreroll));
            line.observe(&mut current, &reply(serial), now);
            assert_eq!(line.poll(&current, serial + 1, now), Ok(Next::Restore));
            line.observe(&mut current, &reply(serial + 1), now);
            assert_eq!(line.poll(&current, serial + 2, now), Ok(Next::Reject));
        }
    }

    #[test]
    fn a_revoked_track_timeout_or_failed_seek_restores_before_releasing_the_queue() {
        let now = Instant::now();
        for event in [
            None,
            Some(Event::CommandReply { id: 2, error: -1 }),
            Some(reply(2)),
        ] {
            let (mut line, mut current) = paused(now);
            line.phase = Phase::Refresh { retry_at: None };
            line.serial = 1;
            line.observe(&mut current, &idle(1, true), now);
            assert_eq!(line.poll(&current, 2, now), Ok(Next::Enable));
            let at = match event {
                None => line.deadline,
                Some(event) => {
                    line.observe(&mut current, &event, now);
                    if line.reply == Some(true) {
                        current.subtitles.embedded_selected(None);
                    }
                    now
                }
            };
            assert_eq!(line.poll(&current, 3, at), Ok(Next::RestorePreroll));
            assert_eq!(line.poll(&current, 4, at), Ok(Next::Wait));
            assert_eq!(
                line.poll(&current, 4, at + Duration::from_secs(3)),
                Err(Error::Decoder)
            );
            line.observe(&mut current, &reply(3), at);
            assert_eq!(line.poll(&current, 4, at), Ok(Next::Restore));
            line.observe(&mut current, &reply(4), at);
            assert_eq!(line.poll(&current, 5, at), Ok(Next::Reject));
        }
    }

    #[test]
    fn an_unconfirmed_private_seek_retires_the_client_on_timeout() {
        let now = Instant::now();
        for phase in [Phase::Prime, Phase::Buffer, Phase::Decode] {
            let (mut line, mut current) = paused(now);
            line.phase = phase(Motion::begin(Action::Seek(line.frame), line.frame, now).unwrap());
            line.serial = 6;
            line.observe(&mut current, &reply(6), now);
            line.observe(&mut current, &Event::PlaybackRestart, now);
            assert!(!current.seeking);
            assert_eq!(line.poll(&current, 7, line.deadline), Err(Error::Decoder));
            line.observe(&mut current, &Event::Seek, now);
            current.seeking = true;
            assert_eq!(line.poll(&current, 7, line.deadline), Err(Error::Decoder));
        }
    }

    #[test]
    fn a_revoked_input_drains_the_late_seek_and_recovers_before_rejection() {
        let now = Instant::now();
        let (mut line, mut current) = paused(now);
        line.phase =
            Phase::Decode(Motion::begin(Action::Seek(line.frame), line.frame, now).unwrap());
        line.serial = 6;
        current.subtitles.embedded_selected(None);
        line.observe(&mut current, &reply(6), now);
        assert_eq!(line.poll(&current, 7, now), Ok(Next::Wait));
        line.observe(&mut current, &Event::Seek, now);
        current.seeking = true;
        assert_eq!(line.poll(&current, 7, now), Ok(Next::Wait));
        line.observe(&mut current, &Event::PlaybackRestart, now);
        current.seeking = false;
        assert_eq!(line.poll(&current, 7, now), Ok(Next::ReadClock));
        line.observe(
            &mut current,
            &Event::GetPropertyReply {
                id: 7,
                name: "time-pos".into(),
                value: Value::Double(3.0),
                error: 0,
            },
            now,
        );
        assert_eq!(line.poll(&current, 8, now), Ok(Next::Restore));
        line.observe(&mut current, &reply(8), now);
        current.seeking = true;
        assert_eq!(line.poll(&current, 9, now), Ok(Next::Wait));
        current.seeking = false;
        assert_eq!(line.poll(&current, 9, now), Ok(Next::Seek(line.frame)));
        frame(&mut line, &mut current, 9, now);
        assert_eq!(line.poll(&current, 11, now), Ok(Next::Reject));
    }

    #[test]
    fn a_missing_cached_keyframe_restores_the_original_clock_before_rejection() {
        let now = Instant::now();
        let (mut line, mut current) = paused(now);
        line.phase = Phase::Buffer(Motion {
            action: Action::Seek(line.frame),
            origin: line.frame,
            deadline: line.deadline,
            waiting: Waiting::Confirmed,
        });
        line.reply = Some(true);
        current.state.position = Duration::from_secs(3);
        assert_eq!(line.poll(&current, 7, now), Ok(Next::RestorePreroll));
        line.observe(&mut current, &reply(7), now);
        assert_eq!(line.poll(&current, 8, now), Ok(Next::Restore));
        line.observe(&mut current, &reply(8), now);
        assert_eq!(
            line.poll(&current, 9, now),
            Ok(Next::Seek(Duration::from_millis(1400)))
        );
        frame(&mut line, &mut current, 9, now);
        assert_eq!(current.state.position, Duration::from_millis(1400));
        assert_eq!(line.poll(&current, 11, now), Ok(Next::Reject));
    }

    #[test]
    fn only_paused_local_video_uses_the_temporary_cache() {
        let (_, mut current) = paused(Instant::now());
        assert!(Preparation::needed(&current));
        current.live = true;
        assert!(!Preparation::needed(&current));
        current.live = false;
        current.state.paused = false;
        assert!(!Preparation::needed(&current));
        current.state.paused = true;
        current.state.ended = true;
        assert!(!Preparation::needed(&current));
        current.state.ended = false;
        current.cover = Some(true);
        assert!(!Preparation::needed(&current));
    }

    #[test]
    fn stop_during_prefetch_restores_the_isolated_client() {
        let client = crate::worker::open(0.into()).unwrap();
        let original = client.get_property_string(BACK_BYTES).unwrap();
        let (mut preparation, _) = paused(Instant::now());
        client.command(&["set", BACK_BYTES, "1"]).unwrap();
        client
            .command(&["set", "hr-seek-demuxer-offset", "0.5"])
            .unwrap();
        client.get_property_async(5, IDLE, Format::Flag).unwrap();
        preparation.phase = Phase::Filling { retry_at: None };
        let mut receipts = Receipts {
            last: 5,
            line: Some(preparation),
            ..Receipts::default()
        };
        assert!(!receipts.ready());
        receipts.cancel_line(&client);
        assert!(receipts.line.is_none());
        client
            .get_property_async(6, BACK_BYTES, Format::Str)
            .unwrap();
        let until = Instant::now() + Duration::from_secs(3);
        loop {
            let left = until.checked_duration_since(Instant::now()).unwrap();
            if let Some(Event::GetPropertyReply {
                id: 6,
                value,
                error,
                ..
            }) = client.wait_event(left.as_secs_f64())
            {
                assert_eq!(error, 0);
                assert_eq!(value, Value::Str(original));
                assert_eq!(
                    client.get_property_f64("hr-seek-demuxer-offset").unwrap(),
                    0.0
                );
                break;
            }
        }
    }
}
