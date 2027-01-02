use super::policy::{ACTUAL, Field, OPTIONS, Route, Signal};
use iris_core::audio_output::Passthrough;
use iris_mpv::{Event, Mpv, Value};
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Operation {
    DisablePassthrough,
    Set(Field),
    Read(Field),
}

impl Operation {
    pub(super) fn send(self, client: &Mpv, id: u64, route: &Route) -> bool {
        match self {
            Self::DisablePassthrough => client.command_with_reply(id, &["set", "audio-spdif", ""]),
            Self::Set(field) => {
                client.command_with_reply(id, &["set", field.name(), &route.option(field)])
            }
            Self::Read(field) => client.get_property_async(id, field.name(), field.format()),
        }
        .is_ok()
    }
}

pub(super) enum Step {
    Wait,
    Sent,
    Verified,
    Failed,
    Uncertain,
}

/// Exactly one outstanding native operation. Policy readback, AO format
/// and a fresh running PTS are all scoped to this attempt.
pub(super) struct Attempt {
    pub(super) target: Route,
    pub(super) restoring: bool,
    pub(super) signal: Signal,
    pub(super) invalid: bool,
    writes: VecDeque<Operation>,
    checks: VecDeque<Field>,
    pending: Option<(u64, Operation)>,
    deadline: Instant,
    retry_at: Instant,
    clock: bool,
    arm_passthrough: bool,
}

impl Attempt {
    pub(super) fn new(
        previous: &Route,
        target: Route,
        reapply: bool,
        restoring: bool,
        now: Instant,
    ) -> Self {
        let mut writes = VecDeque::new();
        // Never move an enabled bitstream to another device before that
        // device and its PCM options have been selected.
        let disable = reapply || restoring || previous.policy.passthrough != Passthrough::Off;
        if disable {
            writes.push_back(Operation::DisablePassthrough);
        }
        for field in OPTIONS {
            if field != Field::Spdif
                && (restoring || reapply || previous.option(field) != target.option(field))
            {
                writes.push_back(Operation::Set(field));
            }
        }
        let mut attempt = Self {
            arm_passthrough: target.policy.passthrough != Passthrough::Off,
            target,
            restoring,
            signal: Signal::default(),
            invalid: false,
            writes,
            checks: VecDeque::new(),
            pending: None,
            deadline: now + Duration::from_secs(3),
            retry_at: now,
            clock: false,
        };
        attempt.restart_checks(now);
        attempt
    }

    fn restart_checks(&mut self, retry_at: Instant) {
        self.signal = Signal::default();
        self.clock = false;
        self.checks = if self.arm_passthrough {
            [Field::Device, Field::Driver].into()
        } else {
            OPTIONS.into_iter().chain(ACTUAL).collect()
        };
        self.retry_at = retry_at;
    }

    fn retry(&mut self, now: Instant) {
        self.restart_checks(now + Duration::from_millis(50));
    }

    pub(super) fn observe(&mut self, event: &Event, now: Instant) {
        // Device and format notifications can precede AudioReconfig, or
        // arrive alone after the final clock read. A receipt for the old
        // AO must not overwrite a later disconnect with a stale success.
        let output_changed = matches!(event, Event::PropertyChange { name, .. }
            if name == Field::Device.name() || ACTUAL.iter().any(|field| name == field.name()));
        if output_changed || matches!(event, Event::AudioReconfig | Event::Seek) {
            if matches!(self.pending, Some((_, Operation::Read(_)))) {
                // Its eventual reply cannot validate the replacement route.
                self.pending = None;
            }
            self.restart_checks(now);
            return;
        }
        let Some((serial, op)) = self.pending else {
            return;
        };
        match (op, event) {
            (
                Operation::Read(field),
                Event::GetPropertyReply {
                    id,
                    name,
                    error,
                    value,
                },
            ) if *id == serial => {
                self.pending = None;
                if now >= self.deadline || *error != 0 || name != field.name() {
                    self.retry(now);
                    return;
                }
                match field {
                    Field::Clock => {
                        self.clock = matches!(value, Value::Double(v) if v.is_finite());
                        if !self.clock {
                            self.retry(now);
                        }
                    }
                    Field::Driver | Field::Layout | Field::Format | Field::Rate => {
                        self.signal.update(name, value);
                    }
                    _ if !self.target.matches(field, value) => self.retry(now),
                    Field::Device => self.signal.update(name, value),
                    _ => {}
                }
            }
            (
                Operation::Set(_) | Operation::DisablePassthrough,
                Event::CommandReply { id, error },
            ) if *id == serial => {
                self.pending = None;
                self.invalid |= *error != 0;
            }
            _ => {}
        }
    }

    pub(super) fn writes_done(&self) -> bool {
        self.writes.is_empty()
            && !matches!(
                self.pending,
                Some((_, Operation::Set(_) | Operation::DisablePassthrough))
            )
    }

    pub(super) fn poll(
        &mut self,
        now: Instant,
        moving: bool,
        issue: impl FnOnce(Operation, &Route) -> bool,
        serial: u64,
    ) -> Step {
        if matches!(
            self.pending,
            Some((_, Operation::Set(_) | Operation::DisablePassthrough))
        ) {
            // A second write cannot safely race one whose outcome is unknown.
            return if now < self.deadline {
                Step::Wait
            } else {
                Step::Uncertain
            };
        }
        if self.invalid || now >= self.deadline {
            return Step::Failed;
        }
        if self.pending.is_some() || now < self.retry_at {
            return Step::Wait;
        }
        let operation = if let Some(write) = self.writes.pop_front() {
            write
        } else if let Some(field) = self.checks.pop_front() {
            Operation::Read(field)
        } else if self.arm_passthrough {
            if !self.signal.driver_matches(&self.target) {
                self.retry(now);
                return Step::Wait;
            }
            self.arm_passthrough = false;
            self.restart_checks(now);
            Operation::Set(Field::Spdif)
        } else if !self
            .signal
            .actual(&self.target)
            .is_some_and(|format| self.target.accepts(format))
        {
            self.retry(now);
            return Step::Wait;
        } else if moving && !self.clock {
            Operation::Read(Field::Clock)
        } else {
            return Step::Verified;
        };
        if !issue(operation, &self.target) {
            return Step::Failed;
        }
        self.pending = Some((serial, operation));
        Step::Sent
    }
}
