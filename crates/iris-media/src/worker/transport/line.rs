//! mpv reads interleaved subtitles when it presents a video frame. Once
//! paused it does not revisit that frame as the demuxer reads ahead
//! (player/video.c, player/playloop.c and sub/dec_sub.c). Establish a
//! seekable range at the actual frame, then present that frame from the
//! filled range. Only the subsequent sub-seek can satisfy the user input.
use super::{
    Action, Duration, Error, Event, Format, Instant, LINE_OBSERVER as OBSERVER, Motion, Mpv,
    Observed, Receipts, Request, SubtitleAction, Value, Waiting,
};

const CACHE: &str = "demuxer-seekable-cache";
const IDLE: &str = "demuxer-cache-idle";

enum Phase {
    // Switching sid starts a refresh that can discard old keyframes.
    // Use the same seek preroll as a paused audio-track switch.
    Preroll,
    Enabling,
    Buffer(Motion),
    Filling,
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
    reply: Option<bool>,
}

#[derive(Debug, PartialEq)]
enum Next {
    Enable,
    Wait,
    Seek(Duration),
    ReadClock,
    Observe,
    Restore,
    RestorePreroll,
    Submit,
    Reject,
}

impl Preparation {
    pub(super) fn needed(current: &Observed) -> bool {
        !current.live && current.state.paused && !current.state.ended && current.can_step_frames()
    }

    fn new(request: SubtitleAction, frame: Duration, now: Instant) -> Self {
        Self {
            request,
            frame,
            deadline: now + Duration::from_secs(3),
            phase: Phase::Preroll,
            reply: None,
        }
    }

    pub(super) fn observe(
        &mut self,
        last: u64,
        current: &mut Observed,
        event: &Event,
        now: Instant,
    ) {
        if matches!(self.phase, Phase::Filling) {
            if let Event::PropertyChange { id, name, value } = event
                && *id == (last | OBSERVER)
                && name == IDLE
            {
                self.reply = match value {
                    Value::Flag(true) => Some(true),
                    Value::Flag(false) => None,
                    _ => Some(false),
                };
            }
            return;
        }
        if let Event::CommandReply { id, error } = event
            && *id == last
        {
            self.reply = Some(*error == 0);
        }
        if let Phase::Buffer(motion) | Phase::Decode(motion) | Phase::Recover(motion) =
            &mut self.phase
        {
            motion.observe(event);
            motion.read_clock(event, current, now);
        }
    }

    fn restore(&mut self, proceed: bool, now: Instant) -> Next {
        let until = now + Duration::from_secs(3);
        self.reply = None;
        if matches!(
            self.phase,
            Phase::Preroll | Phase::Enabling | Phase::Buffer(_)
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
                    return Ok(self.restore(false, now));
                }
                self.phase = Phase::Filling;
                self.reply = None;
                Next::Observe
            } else if current.state.paused && current.state.position != self.frame {
                // A cache may lack the keyframe before our target. mpv
                // can then pick the first keyframe *after* it. Undo that
                // motion without cache seeking before rejecting the input.
                self.phase = Phase::Recover(
                    Motion::begin(Action::Seek(self.frame), current.state.position, now).unwrap(),
                );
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
        } else if let Phase::Buffer(motion) | Phase::Decode(motion) = &self.phase
            && self.reply != Some(false)
        {
            // An accepted seek can still be queued while seeking=false.
            // Even a revoked input must drain its own Seek, Restart and
            // clock read. Retire the client if that cannot be proved.
            if now >= motion.deadline {
                return Err(Error::Decoder);
            }
        } else if !valid || self.reply == Some(false) {
            return Ok(self.restore(false, now));
        }
        if self.reply.is_none() {
            return Ok(Next::Wait);
        }
        match &mut self.phase {
            Phase::Preroll => {
                self.phase = Phase::Enabling;
                self.reply = None;
                Ok(Next::Enable)
            }
            Phase::Enabling | Phase::Filling => {
                let motion = Motion {
                    action: Action::Seek(self.frame),
                    origin: self.frame,
                    deadline: self.deadline,
                    waiting: Waiting::Seek,
                };
                self.phase = if matches!(self.phase, Phase::Enabling) {
                    Phase::Buffer(motion)
                } else {
                    Phase::Decode(motion)
                };
                self.reply = None;
                Ok(Next::Seek(self.frame))
            }
            Phase::Buffer(motion) | Phase::Decode(motion) | Phase::Recover(motion) => {
                match motion.waiting {
                    Waiting::Rejected => {
                        return if matches!(self.phase, Phase::Recover(_)) {
                            Err(Error::Decoder)
                        } else {
                            Ok(self.restore(false, now))
                        };
                    }
                    Waiting::Settled if !current.seeking => {
                        motion.waiting = Waiting::CheckingClock(serial);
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
                Ok(self.restore(valid && current.state.position == self.frame, now))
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
        self.line = Some(Preparation::new(request, frame, Instant::now()));
        None
    }

    pub(in crate::worker) fn cancel_line(&mut self, client: &Mpv) {
        if let Some(id) = self.motion.as_ref().and_then(Motion::line_observer) {
            let _ = client.unobserve_property(id);
        }
        if let Some(line) = self.line.take() {
            if matches!(line.phase, Phase::Filling) {
                let _ = client.unobserve_property(self.last | OBSERVER);
            }
            // Shutdown retires the client. Do not wait for a stopped stream.
            let _ = client.command_async(&["set", CACHE, "auto"]);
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
        let observing = matches!(line.phase, Phase::Filling);
        let mut next = match line.poll(current, serial, now) {
            Ok(next) => next,
            Err(error) => {
                self.line = Some(line);
                self.cancel_line(client);
                return Err(error);
            }
        };
        if observing
            && !matches!(line.phase, Phase::Filling)
            && client.unobserve_property(self.last | OBSERVER).is_err()
        {
            next = line.restore(false, now);
        }
        let action = Action::Subtitle(line.request);
        let result = match next {
            Next::Enable => client.command_with_reply(serial, &["set", CACHE, "yes"]),
            Next::Wait => {
                self.line = Some(line);
                return Ok(None);
            }
            Next::Seek(frame) => client.command_with_reply(
                serial,
                &["seek", &frame.as_secs_f64().to_string(), "absolute+exact"],
            ),
            Next::ReadClock => client.get_property_async(serial, "time-pos", Format::Double),
            // A new subscription supplies a fresh value even if the
            // previous seek and this one both ended in idle=true.
            Next::Observe => client.observe_property(serial | OBSERVER, IDLE, Format::Flag),
            Next::Restore => client.command_with_reply(serial, &["set", CACHE, "auto"]),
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
                self.pending = Some(action);
                self.motion = Some(Motion {
                    action,
                    origin: line.frame,
                    deadline: line.deadline,
                    waiting: Waiting::Seek,
                });
                self.last = serial;
                return Ok(None);
            }
        };
        if result.is_err() {
            if matches!(next, Next::Restore | Next::RestorePreroll)
                || matches!(line.phase, Phase::Recover(_))
            {
                return Err(Error::Decoder);
            }
            match line.restore(false, now) {
                Next::RestorePreroll => Request::Restore.send(client, serial),
                _ => client.command_with_reply(serial, &["set", CACHE, "auto"]),
            }
            .map_err(|_| Error::Decoder)?;
        }
        self.last = serial;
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
        (Preparation::new(request, frame, now), current)
    }

    fn reply(id: u64) -> Event {
        Event::CommandReply { id, error: 0 }
    }

    fn idle(id: u64, ready: bool) -> Event {
        Event::PropertyChange {
            id: id | OBSERVER,
            name: IDLE.into(),
            value: Value::Flag(ready),
        }
    }

    fn frame(line: &mut Preparation, current: &mut Observed, id: u64, now: Instant) {
        line.observe(id, current, &reply(id), now);
        line.observe(id, current, &Event::PlaybackRestart, now);
        assert_eq!(line.poll(current, id + 1, now), Ok(Next::Wait));
        line.observe(id, current, &Event::Seek, now);
        assert_eq!(line.poll(current, id + 1, now), Ok(Next::Wait));
        line.observe(id, current, &Event::PlaybackRestart, now);
        assert_eq!(line.poll(current, id + 1, now), Ok(Next::ReadClock));
        let clock = |id| Event::GetPropertyReply {
            id,
            name: "time-pos".into(),
            value: Value::Double(1.4),
            error: 0,
        };
        line.observe(id + 1, current, &clock(id), now);
        assert_eq!(line.poll(current, id + 2, now), Ok(Next::Wait));
        line.observe(id + 1, current, &clock(id + 1), now);
    }

    #[test]
    fn both_frame_restarts_cache_observation_and_restoration_are_fenced() {
        let now = Instant::now();
        let (mut line, mut current) = paused(now);
        line.observe(1, &mut current, &idle(0, true), now);
        assert_eq!(line.poll(&current, 2, now), Ok(Next::Wait));
        line.observe(1, &mut current, &reply(1), now);
        assert_eq!(line.poll(&current, 2, now), Ok(Next::Enable));
        line.observe(2, &mut current, &reply(2), now);
        assert_eq!(line.poll(&current, 3, now), Ok(Next::Seek(line.frame)));
        frame(&mut line, &mut current, 3, now);
        assert_eq!(line.poll(&current, 5, now), Ok(Next::RestorePreroll));
        line.observe(5, &mut current, &reply(5), now);
        assert_eq!(line.poll(&current, 6, now), Ok(Next::Observe));
        for event in [idle(5, true), idle(6, false), Event::PlaybackRestart] {
            line.observe(6, &mut current, &event, now);
            assert_eq!(line.poll(&current, 7, now), Ok(Next::Wait));
        }
        line.observe(6, &mut current, &idle(6, true), now);
        assert_eq!(line.poll(&current, 7, now), Ok(Next::Seek(line.frame)));
        frame(&mut line, &mut current, 7, now);
        assert_eq!(line.poll(&current, 9, now), Ok(Next::Restore));
        line.observe(9, &mut current, &reply(6), now);
        assert_eq!(line.poll(&current, 10, now), Ok(Next::Wait));
        line.observe(9, &mut current, &reply(9), now);
        assert_eq!(line.poll(&current, 10, now), Ok(Next::Submit));
        current.subtitles.embedded_selected(None);
        current.subtitles.embedded_selected(Some(1));
        assert_eq!(line.poll(&current, 10, now), Ok(Next::Reject));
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
            line.observe(1, &mut current, &reply(1), now);
            assert_eq!(line.poll(&current, 2, now), Ok(Next::Enable));
            let at = match event {
                None => line.deadline,
                Some(event) => {
                    line.observe(2, &mut current, &event, now);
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
            line.observe(3, &mut current, &reply(3), at);
            assert_eq!(line.poll(&current, 4, at), Ok(Next::Restore));
            line.observe(4, &mut current, &reply(4), at);
            assert_eq!(line.poll(&current, 5, at), Ok(Next::Reject));
        }
    }

    #[test]
    fn an_unconfirmed_private_seek_retires_the_client_on_timeout() {
        let now = Instant::now();
        for phase in [Phase::Buffer, Phase::Decode] {
            let (mut line, mut current) = paused(now);
            line.phase = phase(Motion::begin(Action::Seek(line.frame), line.frame, now).unwrap());
            line.observe(6, &mut current, &reply(6), now);
            line.observe(6, &mut current, &Event::PlaybackRestart, now);
            assert!(!current.seeking);
            assert_eq!(line.poll(&current, 7, line.deadline), Err(Error::Decoder));
            line.observe(6, &mut current, &Event::Seek, now);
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
        current.subtitles.embedded_selected(None);
        line.observe(6, &mut current, &reply(6), now);
        assert_eq!(line.poll(&current, 7, now), Ok(Next::Wait));
        line.observe(6, &mut current, &Event::Seek, now);
        current.seeking = true;
        assert_eq!(line.poll(&current, 7, now), Ok(Next::Wait));
        line.observe(6, &mut current, &Event::PlaybackRestart, now);
        current.seeking = false;
        assert_eq!(line.poll(&current, 7, now), Ok(Next::ReadClock));
        line.observe(
            7,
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
        line.observe(8, &mut current, &reply(8), now);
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
        line.observe(7, &mut current, &reply(7), now);
        assert_eq!(line.poll(&current, 8, now), Ok(Next::Restore));
        line.observe(8, &mut current, &reply(8), now);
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
    fn stop_during_prefetch_unsubscribes_and_restores_the_isolated_client() {
        let client = crate::worker::open(0.into()).unwrap();
        let original = client.get_property_string(CACHE).unwrap();
        let (mut preparation, _) = paused(Instant::now());
        client.command(&["set", CACHE, "yes"]).unwrap();
        client
            .command(&["set", "hr-seek-demuxer-offset", "0.5"])
            .unwrap();
        client
            .observe_property(OBSERVER | 5, IDLE, Format::Flag)
            .unwrap();
        preparation.phase = Phase::Filling;
        let mut receipts = Receipts {
            last: 5,
            line: Some(preparation),
            ..Receipts::default()
        };
        assert!(!receipts.ready());
        receipts.cancel_line(&client);
        assert!(receipts.line.is_none());
        client.get_property_async(6, CACHE, Format::Str).unwrap();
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
