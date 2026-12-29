//! Acknowledging 'set aid' does not establish the decoder clock.
//! Keep a single operation in flight and let the renderer keep pumping.
use super::{Duration, Event, Format, Instant, Mpv, Observed, Value};

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Request {
    Select(u32),
    SampleRate,
    Clock,
    EnablePreroll,
    Resync,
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
            Self::Resync => client.command_with_reply(id, &["seek", "0", "relative+exact"]),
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
    AwaitRestart,
    Resetting,
    Confirmed { paused_only: bool },
}

pub(super) struct Switch {
    target: u32,
    deadline: Instant,
    configured: bool,
    step: Step,
    retry_at: Instant,
    retried: bool,
}

pub(super) enum Progress {
    Send(Request),
    Wait,
    Done,
    Reject,
}

impl Switch {
    pub(super) fn new(target: u32, now: Instant) -> Self {
        Self {
            target,
            deadline: now + Duration::from_secs(3),
            configured: false,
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
            Step::Send(Request::Resync | Request::Restore) | Step::AwaitRestart | Step::Resetting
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
                                && (unavailable
                                    || (*error == 0
                                        && name == "audio-pts"
                                        && matches!(value,Value::Double(v) if v.is_finite()))) =>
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
        if pending || now < self.retry_at {
            return Progress::Wait;
        }
        match self.step {
            Step::Confirmed { paused_only } => {
                if self.matches(current)
                    && current.audio_samples
                    && (!paused_only || current.state.paused)
                {
                    return Progress::Done;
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
            Request::Restore => Step::Resetting,
            Request::Select(_) if !current.seeking => Step::Send(Request::SampleRate),
            Request::Select(_) => return Progress::Wait,
            Request::Resync if !current.state.paused || current.state.ended => {
                return Progress::Reject;
            }
            Request::Resync => Step::AwaitRestart,
            _ if !self.matches(current) => return Progress::Wait,
            Request::SampleRate => Step::ReadingRate,
            Request::Clock => Step::ReadingClock,
            Request::EnablePreroll => {
                self.retried = true;
                Step::Send(Request::Resync)
            }
        };
        Progress::Send(request)
    }
}
