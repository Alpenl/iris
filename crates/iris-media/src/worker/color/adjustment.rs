//! libmpv accepts the same properties with its software renderer but does
//! not apply them to those pixels. Only a live native surface may opt in.
use super::super::{Event, Format, Mpv, Observed, Value};
use iris_core::{Action, VideoAdjustments};
use std::time::{Duration, Instant};

const NAMES: [&str; 4] = ["brightness", "contrast", "saturation", "gamma"];
const FIRST: u64 = 0x160;
const TIMEOUT: Duration = Duration::from_secs(3);

fn component(value: &Value) -> Option<i8> {
    let Value::Double(number) = value else {
        return None;
    };
    (number.fract() == 0. && (-100.0..=100.0).contains(number)).then_some(*number as i8)
}

fn values(settings: VideoAdjustments) -> [i8; 4] {
    [
        settings.brightness,
        settings.contrast,
        settings.saturation,
        settings.gamma,
    ]
}

#[derive(Default)]
pub(in crate::worker) struct Controls {
    enabled: bool,
    hidden: bool,
    observed: [Option<i8>; 4],
}

impl Controls {
    pub(in crate::worker) fn open(client: &Mpv, software: bool) -> Self {
        let enabled = cfg!(target_os = "macos")
            && !software
            && NAMES.iter().enumerate().all(|(i, name)| {
                client
                    .observe_property(FIRST + i as u64, name, Format::Double)
                    .is_ok()
            });
        Self {
            enabled,
            ..Self::default()
        }
    }

    pub(in crate::worker) fn observe(&mut self, event: &Event) {
        if self.enabled
            && let Event::PropertyChange { id, name, value } = event
            && let Some(index) = id.checked_sub(FIRST).and_then(|n| usize::try_from(n).ok())
            && NAMES.get(index).is_some_and(|key| name == key)
        {
            self.observed[index] = component(value);
        }
    }

    pub(in crate::worker) fn disable(&mut self) {
        self.enabled = false;
    }

    pub(in crate::worker) fn set_visible(&mut self, visible: bool) {
        self.hidden = !visible;
    }

    fn sample(&self, revision: u64) -> Option<VideoAdjustments> {
        let [brightness, contrast, saturation, gamma] = self.observed;
        Some(VideoAdjustments {
            revision,
            brightness: brightness?,
            contrast: contrast?,
            saturation: saturation?,
            gamma: gamma?,
        })
    }
}

impl Observed {
    pub(in crate::worker) fn adjustment_revision(&self) -> Option<u64> {
        if !self.adjustments.enabled
            || !self.loaded
            || self.state.ended
            || !self.can_step_frames()
            || self.image != Some(false)
            || self.cover != Some(false)
        {
            return None;
        }
        self.color.subscription
    }

    pub(in crate::worker) fn observed_adjustments(&self) -> Option<VideoAdjustments> {
        self.adjustments.sample(self.adjustment_revision()?)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::worker) enum Request {
    Write(usize, i8),
    Read(usize),
}

impl Request {
    pub(in crate::worker) fn send(self, client: &Mpv, id: u64) -> bool {
        match self {
            Self::Write(i, value) => {
                client.set_property_f64_with_reply(id, NAMES[i], f64::from(value))
            }
            Self::Read(i) => client.get_property_async(id, NAMES[i], Format::Double),
        }
        .is_ok()
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(in crate::worker) enum Progress {
    Send(Request),
    Wait,
    Reject,
    Unconfirmed,
}

#[derive(Clone, Copy)]
enum Step {
    Next(usize),
    Read(usize),
    Waiting(Request),
    Verify,
    Redraw,
    Failed(usize),
}

pub(in crate::worker) struct Change {
    original: VideoAdjustments,
    target: VideoAdjustments,
    touched: [bool; 4],
    restoring: bool,
    incomplete: bool,
    deadline: Instant,
    step: Step,
}

impl Change {
    pub(in crate::worker) fn new(
        target: VideoAdjustments,
        current: &Observed,
        now: Instant,
    ) -> Option<Self> {
        let original = current.observed_adjustments()?;
        if current.seeking
            || current.adjustments.hidden
            || current.state.video_adjustments != Some(original)
            || !original.permits(target)
        {
            return None;
        }
        Some(Self {
            original,
            target,
            touched: [false; 4],
            restoring: false,
            incomplete: false,
            deadline: now + TIMEOUT,
            step: Step::Next(0),
        })
    }

    pub(in crate::worker) fn action(&self) -> Action {
        Action::VideoAdjust(self.target)
    }

    fn expected(&self) -> VideoAdjustments {
        if self.restoring {
            self.original
        } else {
            self.target
        }
    }

    pub(in crate::worker) fn observe(&mut self, serial: u64, event: &Event) {
        match (self.step, event) {
            (Step::Waiting(Request::Write(index, _)), Event::CommandReply { id, error })
                if *id == serial =>
            {
                self.step = if *error == 0 {
                    Step::Read(index)
                } else {
                    Step::Failed(index)
                };
            }
            (
                Step::Waiting(Request::Read(index)),
                Event::GetPropertyReply {
                    id,
                    error,
                    name,
                    value,
                },
            ) if *id == serial => {
                self.step = if *error == 0
                    && name == NAMES[index]
                    && component(value) == Some(values(self.expected())[index])
                {
                    Step::Next(index + 1)
                } else {
                    Step::Failed(index)
                };
            }
            _ => {}
        }
    }

    pub(in crate::worker) fn sent(&mut self, request: Request, accepted: bool) {
        if accepted {
            if let Request::Write(i, _) = request {
                self.touched[i] = true;
            }
            self.step = Step::Waiting(request);
        } else {
            let (Request::Write(i, _) | Request::Read(i)) = request;
            self.step = Step::Failed(i);
        }
    }

    pub(in crate::worker) fn poll(&mut self, current: &Observed, now: Instant) -> Progress {
        if current.color.subscription != Some(self.target.revision) {
            // No compensating write can belong to a different track.
            return Progress::Reject;
        }
        let can_present = !current.adjustments.hidden && current.adjustment_revision().is_some();
        if self.restoring {
            if now >= self.deadline {
                return Progress::Unconfirmed;
            }
            if let Step::Failed(i) = self.step {
                // A missing reply for one field does not prevent rolling
                // the remaining fields back within the same deadline.
                self.incomplete = true;
                self.step = Step::Next(i + 1);
            }
        } else if !can_present || now >= self.deadline || matches!(self.step, Step::Failed(_)) {
            if !self.touched.contains(&true) {
                return Progress::Reject;
            }
            // A timed-out write may have reached mpv. Restore even those
            // components for which no native reply could be trusted.
            self.restoring = true;
            self.deadline = now + TIMEOUT;
            self.step = Step::Next(0);
        }
        match self.step {
            Step::Next(start) => {
                let target = values(self.expected());
                let previous = values(self.original);
                if let Some(i) = (start..NAMES.len()).find(|&i| {
                    if self.restoring {
                        self.touched[i]
                    } else {
                        previous[i] != target[i]
                    }
                }) {
                    return Progress::Send(Request::Write(i, target[i]));
                }
            }
            Step::Read(i) => return Progress::Send(Request::Read(i)),
            Step::Waiting(_) | Step::Failed(_) => return Progress::Wait,
            Step::Verify | Step::Redraw => {}
        }
        if self.incomplete {
            return Progress::Unconfirmed;
        }
        let verified = current.adjustments.sample(self.target.revision) == Some(self.expected());
        // No partial edit has been published. An invisible window or EOF
        // needs confirmed restoration, never a fictitious display receipt.
        if self.restoring && !can_present && verified {
            return Progress::Reject;
        }
        self.step = if !current.seeking && verified {
            Step::Redraw
        } else {
            Step::Verify
        };
        Progress::Wait
    }

    pub(in crate::worker) fn redraw(&self) -> bool {
        matches!(self.step, Step::Redraw)
    }

    pub(in crate::worker) fn presented(&self, now: Instant) -> bool {
        self.redraw() && now < self.deadline
    }

    pub(in crate::worker) fn restoring(&self) -> bool {
        self.restoring
    }
}

#[cfg(test)]
mod tests;
