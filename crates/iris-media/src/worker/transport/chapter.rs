//! Paused audio-only chapter landings. mpv 0.37's push AOs can reuse
//! prepause_state after ao_reset: time-pos then subtracts the *old*
//! device delay from the new chapter, even on a fresh property read.
use super::{Action, Duration, Event, Format, Instant, Observed, Receipts, Value};
use iris_core::{AudioTrack, Chapter};

#[derive(Clone, Copy)]
enum Step {
    Index,
    Start(Chapter),
    Clock(Chapter, Duration),
    Aligned(Chapter, Duration),
}

pub(super) struct Paused {
    from: Chapter,
    forward: bool,
    track: AudioTrack,
    aid: u32,
    duration: Duration,
    step: Step,
    reading: Option<u64>,
}

// A stale device delay can only put the clock *behind* the confirmed
// chapter. Leave larger discrepancies, short reads and gaps to mpv.
fn consistent(start: Duration, clock: f64) -> bool {
    clock >= 0.0 && (0.0..=0.25).contains(&(start.as_secs_f64() - clock))
}

impl Paused {
    fn begin(action: Action, current: &Observed) -> Option<Self> {
        let check = Self {
            from: current.state.chapter?,
            forward: action == Action::NextChapter,
            track: current.state.audio?,
            aid: current.aid?,
            duration: current.state.duration?,
            step: Step::Index,
            reading: None,
        };
        (check.same_source(current) && !current.seeking).then_some(check)
    }

    fn same_source(&self, current: &Observed) -> bool {
        current.loaded
            && current.no_video
            && current.audio_output
            && current.audio_samples
            && current.state.paused
            && !current.state.ended
            && current.state.audio == Some(self.track)
            && current.state.duration == Some(self.duration)
    }

    fn awaiting_motion(&self) -> bool {
        self.reading.is_none() && matches!(self.step, Step::Index)
    }

    // The worker drains a whole batch before polling. A brief track
    // switch or seek can otherwise be hidden by a return to the old state.
    fn accepts_property(&self, name: &str, value: &Value) -> bool {
        match name {
            "aid" => matches!(value, Value::Str(id) if id.parse::<u32>() == Ok(self.aid)),
            "pause" => matches!(value, Value::Flag(true)),
            "eof-reached" => !matches!(value, Value::Flag(true)),
            "seeking" if !self.awaiting_motion() => matches!(value, Value::Flag(false)),
            "time-pos" => {
                let at = match self.step {
                    Step::Aligned(_, at) => at,
                    // A notification can overtake the asynchronous read.
                    Step::Clock(_, at) if self.reading.is_some() => at,
                    _ => return true,
                };
                matches!(value, Value::Double(time) if consistent(at, *time))
            }
            _ => true,
        }
    }

    fn read(&self, name: &str, value: &Value) -> Option<Step> {
        match (self.step, name, value) {
            (Step::Index, "chapter", Value::Int(index)) => {
                let ordinal = usize::try_from(*index).ok()?.checked_add(1)?;
                let from = self.from.ordinal;
                // Native previous can also restart the current chapter.
                let valid = if self.forward {
                    from.checked_add(1) == Some(ordinal)
                } else {
                    ordinal == from || from.checked_sub(1) == Some(ordinal)
                };
                (valid && ordinal <= self.from.count).then_some(Step::Start(Chapter {
                    ordinal,
                    count: self.from.count,
                }))
            }
            (Step::Start(chapter), key, Value::Double(time)) if key == start_key(chapter) => {
                let at = Duration::try_from_secs_f64(*time).ok()?;
                (at < self.duration).then_some(Step::Clock(chapter, at))
            }
            (Step::Clock(chapter, at), "time-pos", Value::Double(time))
                if consistent(at, *time) =>
            {
                Some(Step::Aligned(chapter, at))
            }
            _ => None,
        }
    }
}

fn start_key(chapter: Chapter) -> String {
    format!("chapter-list/{}/time", chapter.ordinal - 1)
}

impl Receipts {
    pub(super) fn chapter_command(&mut self, action: Action, current: &Observed) {
        match action {
            Action::NextChapter | Action::PrevChapter => {
                self.paused_chapter = Paused::begin(action, current);
            }
            Action::CycleAbLoop
            | Action::ClearAbLoop
            | Action::Volume(_)
            | Action::Mute(_)
            | Action::VolumeBoost(_) => {}
            _ => self.paused_chapter = None,
        }
    }

    pub(super) fn chapter_event(&mut self, event: &Event) {
        let Some(check) = self.paused_chapter.as_mut() else {
            return;
        };
        match event {
            Event::GetPropertyReply {
                id,
                name,
                error,
                value,
            } if Some(*id) == check.reading => {
                check.reading = None;
                if *error == 0
                    && let Some(step) = check.read(name, value)
                {
                    check.step = step;
                    return;
                }
            }
            Event::Seek if check.awaiting_motion() => return,
            Event::Seek
            | Event::AudioReconfig
            | Event::StartFile(_)
            | Event::FileLoaded
            | Event::EndFile { .. }
            | Event::Shutdown
            | Event::QueueOverflow => {}
            Event::PropertyChange { name, value, .. } if !check.accepts_property(name, value) => {}
            _ => return,
        }
        self.paused_chapter = None;
    }

    // Keep the existing motion fence and its original deadline while
    // sampling the native result. A missing property falls back to the
    // media clock. Never relaunch the seek or unpause the device.
    pub(super) fn poll_chapter(
        &mut self,
        current: &mut Observed,
        now: Instant,
        issue: impl FnOnce(u64, &str, Format) -> bool,
    ) -> bool {
        let Some(mut check) = self.paused_chapter.take() else {
            return false;
        };
        if !check.same_source(current) || self.motion.as_ref().is_some_and(|m| now >= m.deadline) {
            return false;
        }
        if let Step::Aligned(chapter, at) = check.step {
            if !current.seeking && current.state.chapter == Some(chapter) {
                current.state.position = at;
                self.paused_chapter = Some(check);
            } else if self.motion.is_some() && current.state.chapter == Some(check.from) {
                // The direct reads can beat the coalesced chapter notification.
                // Retain this motion's fence until the index agrees or it expires.
                self.paused_chapter = Some(check);
                return true;
            }
            return false;
        }
        let Some(motion) = &self.motion else {
            return false;
        };
        if self.pending.is_some() || !motion.settled(current) {
            self.paused_chapter = Some(check);
            return false;
        }
        if check.reading.is_none() {
            let id = self.next_id();
            let queued = match check.step {
                Step::Index => issue(id, "chapter", Format::Int),
                Step::Start(chapter) => issue(id, &start_key(chapter), Format::Double),
                Step::Clock(..) => issue(id, "time-pos", Format::Double),
                Step::Aligned(..) => unreachable!(),
            };
            if !queued {
                return false;
            }
            self.last = id;
            check.reading = Some(id);
        }
        self.paused_chapter = Some(check);
        true
    }

    pub(super) fn mark_position(
        &mut self,
        current: &mut Observed,
        seconds: f64,
    ) -> Option<Duration> {
        let clock = Duration::try_from_secs_f64(seconds).ok()?;
        if let Some(check) = &self.paused_chapter
            && let Step::Aligned(chapter, at) = check.step
            && check.same_source(current)
            && !current.seeking
            && current.state.chapter == Some(chapter)
        {
            if consistent(at, seconds) {
                return Some(at);
            }
            // An A–B mark reads time-pos again. Do not keep publishing the
            // chapter start if that newer sample disproves the correction.
            if clock <= check.duration {
                current.state.position = clock;
            }
            self.paused_chapter = None;
        }
        Some(clock)
    }
}

#[cfg(test)]
mod tests;
