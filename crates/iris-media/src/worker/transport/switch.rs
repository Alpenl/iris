//! Acknowledging 'set aid' does not establish the decoder clock.
//! Keep a single operation in flight and let the renderer keep pumping.
use super::{Action, Duration, Event, Format, Instant, Mpv, Observed, Value};

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Request {
    Select(u32),
    SampleRate,
    Clock,
    EnablePreroll,
    Resync(Duration),
    Restore,
}

impl Request {
    pub(super) fn send(self, client: &Mpv, id: u64) -> iris_mpv::Result<()> {
        match self {
            Self::Select(track) => {
                client.command_with_reply(id, &["set", "aid", &track.to_string()])
            }
            Self::SampleRate => {
                client.get_property_async(id, "audio-params/samplerate", Format::Int)
            }
            Self::Clock => client.get_property_async(id, "audio-pts", Format::Double),
            // At the end of a file the replacement decoder may receive no
            // packets. Read from just before the displayed picture. This
            // offset affects the demuxer, never the user's target time.
            Self::EnablePreroll => {
                client.set_property_f64_with_reply(id, "hr-seek-demuxer-offset", 0.5)
            }
            Self::Resync(at) => client.command_with_reply(
                id,
                &["seek", &at.as_secs_f64().to_string(), "absolute+exact"],
            ),
            Self::Restore => client.set_property_f64_with_reply(id, "hr-seek-demuxer-offset", 0.0),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Step {
    Send(Request),
    ReadingRate,
    ReadingClock,
    Discard,
    AwaitSeek,
    AwaitRestart,
    Resetting,
    Confirmed { paused_only: bool },
}

pub(super) struct Switch {
    pub(super) action: Action,
    target: u32,
    deadline: Instant,
    configured: bool,
    paused_at: Option<Duration>,
    step: Step,
    retry_at: Instant,
    retried: bool,
}

pub(super) enum Progress {
    Send(Request),
    Wait,
    Done,
    CheckOnResume(u32),
    Reject,
}

const CLOCK_TIMEOUT: Duration = Duration::from_secs(3);

fn valid_clock(name: &str, error: i32, value: &Value) -> bool {
    error == 0 && name == "audio-pts" && matches!(value, Value::Double(v) if v.is_finite())
}

/// A paused switch can finish without a clock. Verify the selected route
/// once it runs, without blocking normal controls or polling while paused.
pub(super) struct ResumeClock {
    pub(super) action: Action,
    target: u32,
    deadline: Option<Instant>,
    retry_at: Instant,
    reading: Option<u64>,
    confirmed: bool,
}

impl ResumeClock {
    pub(super) fn new(target: u32, action: Action, now: Instant) -> Self {
        Self {
            action,
            target,
            deadline: None,
            retry_at: now,
            reading: None,
            confirmed: false,
        }
    }

    pub(super) fn observe(&mut self, event: &Event, now: Instant) {
        match event {
            Event::Seek => *self = Self::new(self.target, self.action, now),
            Event::AudioReconfig => {
                self.reading = None;
                self.confirmed = false;
            }
            Event::GetPropertyReply {
                id,
                name,
                error,
                value,
            } if self.reading == Some(*id) => {
                self.reading = None;
                self.confirmed = self.deadline.is_some_and(|limit| now < limit)
                    && valid_clock(name, *error, value);
            }
            _ => {}
        }
    }

    pub(super) fn poll(
        &mut self,
        current: &Observed,
        now: Instant,
        serial: Option<u64>,
    ) -> Progress {
        if current.aid != Some(self.target)
            || matches!(self.action, Action::SelectAudio(track) if track.revision != current.track_revision)
        {
            return Progress::Done;
        }
        if current.state.paused || current.state.ended || current.seeking {
            *self = Self::new(self.target, self.action, now);
            return Progress::Wait;
        }
        let configured = current.audio_samples && current.audio_output;
        if configured && self.confirmed {
            return Progress::Done;
        }
        if now >= *self.deadline.get_or_insert(now + CLOCK_TIMEOUT) {
            return Progress::Reject;
        }
        if !configured {
            self.confirmed = false;
            self.reading = None;
        } else if let Some(serial) = serial
            && self.reading.is_none()
            && now >= self.retry_at
        {
            self.reading = Some(serial);
            self.retry_at = now + Duration::from_millis(50);
            return Progress::Send(Request::Clock);
        }
        Progress::Wait
    }
}

impl Switch {
    pub(super) fn new(target: u32, action: Action, now: Instant) -> Self {
        Self {
            action,
            target,
            deadline: now + CLOCK_TIMEOUT,
            configured: false,
            paused_at: None,
            step: Step::Send(Request::Select(target)),
            retry_at: now,
            retried: false,
        }
    }

    fn matches(&self, current: &Observed) -> bool {
        self.configured
            && current.aid == Some(self.target)
            && current.audio_output
            && !current.seeking
    }

    pub(super) fn restoring(&self) -> bool {
        matches!(
            self.step,
            Step::Send(Request::Resync(_) | Request::Restore)
                | Step::AwaitSeek
                | Step::AwaitRestart
                | Step::Resetting
        )
    }

    pub(super) fn observe(
        &mut self,
        serial: u64,
        event: &Event,
        current: &mut Observed,
        now: Instant,
    ) {
        match event {
            Event::AudioReconfig if !matches!(self.step, Step::Send(Request::Select(_))) => {
                self.configured = true;
                self.retry_at = now;
                // Drain an outstanding read. A newer configuration invalidates
                // the answer even when the selected numeric ID stayed the same.
                self.step = match self.step {
                    Step::ReadingRate | Step::ReadingClock => Step::Discard,
                    Step::Confirmed { .. }
                    | Step::Send(Request::Clock | Request::EnablePreroll) => {
                        Step::Send(Request::SampleRate)
                    }
                    other => other,
                };
            }
            Event::CommandReply { id, error: 0 }
                if *id == serial && self.step == Step::Resetting =>
            {
                self.step = Step::Send(Request::SampleRate);
            }
            // A restart from changing aid can arrive before our own seek.
            // A further seek in this batch also invalidates a pending restart.
            Event::Seek if matches!(self.step, Step::AwaitSeek | Step::Send(Request::Restore)) => {
                self.step = Step::AwaitRestart;
            }
            Event::PlaybackRestart if self.step == Step::AwaitRestart => {
                self.step = Step::Send(Request::Restore);
            }
            Event::GetPropertyReply {
                id,
                name,
                error,
                value,
            } if *id == serial
                && matches!(
                    self.step,
                    Step::ReadingRate | Step::ReadingClock | Step::Discard
                ) =>
            {
                if now < self.deadline && self.matches(current) {
                    let unavailable =
                        *error == iris_mpv::PROPERTY_UNAVAILABLE && current.state.paused;
                    match self.step {
                        // An output reused at the same sample rate may never send
                        // a second notification. Refresh even audio-only readiness.
                        Step::ReadingRate
                            if *error == 0
                                && name == "audio-params/samplerate"
                                && matches!(value,Value::Int(rate) if *rate > 0) =>
                        {
                            current.audio_samples = true;
                            self.step = Step::Send(Request::Clock);
                            return;
                        }
                        Step::ReadingRate
                            if unavailable
                                && !self.retried
                                && current.has_frame
                                && !current.state.ended =>
                        {
                            self.step = Step::Send(Request::EnablePreroll);
                            return;
                        }
                        // Paused time stretching can withhold PTS indefinitely.
                        // The sample rate above must still be from this route.
                        Step::ReadingClock
                            if current.audio_samples
                                && (unavailable || valid_clock(name, *error, value)) =>
                        {
                            self.step = Step::Confirmed {
                                paused_only: unavailable,
                            };
                            return;
                        }
                        _ => {}
                    }
                }
                self.step = Step::Send(Request::SampleRate);
                self.retry_at = now + Duration::from_millis(10);
            }
            _ => {}
        }
    }

    // Called only after draining the event batch. Command receipts and the
    // playback restart following a seek may arrive in either order.
    pub(super) fn poll(&mut self, current: &Observed, pending: bool, now: Instant) -> Progress {
        if now >= self.deadline {
            return Progress::Reject;
        }
        // During a temporary preroll the old policy must still be restored.
        if !self.restoring()
            && matches!(self.action, Action::SelectAudio(track) if track.revision != current.track_revision)
        {
            return Progress::Reject;
        }
        if pending || now < self.retry_at {
            return Progress::Wait;
        }
        match self.step {
            Step::Confirmed { paused_only } => {
                if self.matches(current)
                    && current.audio_samples
                    && (!paused_only || current.state.paused)
                {
                    return if paused_only {
                        Progress::CheckOnResume(self.target)
                    } else {
                        Progress::Done
                    };
                }
                self.step = Step::Send(Request::SampleRate);
            }
            Step::Send(Request::Clock) if !current.audio_samples => {
                self.step = Step::Send(Request::SampleRate)
            }
            Step::Send(Request::EnablePreroll) if !current.state.paused || current.state.ended => {
                self.step = Step::Send(Request::SampleRate)
            }
            _ => {}
        }
        let Step::Send(request) = self.step else {
            return Progress::Wait;
        };
        self.step = match request {
            Request::Restore | Request::Resync(_) | Request::Select(_) if current.seeking => {
                return Progress::Wait;
            }
            Request::Restore => Step::Resetting,
            Request::Select(_) => {
                // Anchor the fallback to the paused picture before changing aid,
                // after any earlier user seek has finished. Never publish it as a clock.
                self.paused_at =
                    (current.state.paused && current.has_frame && !current.state.ended)
                        .then_some(current.state.position);
                Step::Send(Request::SampleRate)
            }
            Request::Resync(_) if !current.state.paused || current.state.ended => {
                return Progress::Reject;
            }
            Request::Resync(_) => Step::AwaitSeek,
            _ if !self.matches(current) => return Progress::Wait,
            Request::SampleRate => Step::ReadingRate,
            Request::Clock => Step::ReadingClock,
            Request::EnablePreroll => {
                self.retried = true;
                Step::Send(Request::Resync(
                    self.paused_at.unwrap_or(current.state.position),
                ))
            }
        };
        Progress::Send(request)
    }
}
