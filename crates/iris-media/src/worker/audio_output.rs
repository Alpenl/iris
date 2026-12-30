//! One device menu and one asynchronous settings transaction per player.
//! All requests use the transport's serial allocator and the existing pump.
mod device_list;
mod devices;
mod policy;
mod transaction;

use devices::Devices;
use iris_core::audio_output::{
    AudioEffects, DeviceChoice, Encoding, Equalizer, OutputRequest, OutputSnapshot, OutputStatus,
    Passthrough,
};
use iris_mpv::{Event, Format, Mpv, Value};
use policy::{Field, OPTIONS, Route, Signal};
use std::time::{Duration, Instant};
use transaction::{Attempt, Operation, Step};

/// Worker startup, before initialize. Never change the system default device
/// or the existing gain/EQ filter graph.
pub(super) fn configure(client: &mut Mpv) -> iris_mpv::Result<()> {
    let initial = Route::default();
    for field in OPTIONS {
        client.set_option(field.name(), &initial.option(field))?;
    }
    Ok(())
}

/// The pump observes current-ao. Null-sink tests never enumerate hardware.
pub(super) fn register(client: &Mpv) -> iris_mpv::Result<()> {
    #[cfg(not(test))]
    client.observe_property(0x100, "audio-device-list", Format::Str)?;
    for (index, field) in [Field::Device, Field::Layout, Field::Rate, Field::Format]
        .into_iter()
        .enumerate()
    {
        client.observe_property(0x101 + index as u64, field.name(), field.format())?;
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Progress {
    Wait,
    Sent,
    Applied,
    Rejected,
    /// A native write may still execute. Retire only this load.
    Retire,
}

#[derive(Default)]
pub(super) struct AudioOutput {
    devices: Devices,
    committed: Route,
    live: Signal,
    attempt: Option<Attempt>,
    effects: AudioEffects,
    // Keep only the exact native serialization of a verified graph we own.
    owned_graph: String,
    edit: Option<EffectEdit>,
    lost: bool,
    heard: bool,
}

impl AudioOutput {
    /// The renderer has not loaded any media. Start only on a current
    /// match. If it disappeared, allow re-selection with muted stereo,
    /// never send a bitstream or an audible first sample to the default.
    pub(super) fn restore(
        &mut self,
        client: &Mpv,
        saved: crate::AudioRoute,
    ) -> iris_mpv::Result<()> {
        let saved = saved.for_next_load();
        if saved == crate::AudioRoute::default() {
            return Ok(());
        }
        if let Some(digest) = saved.device {
            let raw = client
                .get_property_string("audio-device-list")
                .unwrap_or_default();
            device_list::update(&mut self.devices, &raw);
            let Some(name) = self.devices.match_saved(digest) else {
                client.set_property_string("mute", "yes")?;
                self.lost = true;
                return Ok(());
            };
            self.committed.device = name.to_owned();
        }
        self.committed.policy = saved.policy;
        for field in OPTIONS {
            client.set_property_string(field.name(), &self.committed.option(field))?;
        }
        Ok(())
    }

    pub(super) fn snapshot(&self) -> OutputSnapshot {
        let actual = (!self.lost)
            .then(|| self.live.actual(&self.committed))
            .flatten();
        let selected = actual.and_then(|_| self.devices.find(&self.committed.device));
        let status = match &self.attempt {
            Some(attempt) if attempt.restoring => OutputStatus::Restoring,
            Some(_) => OutputStatus::Applying,
            None if self.edit.as_ref().is_some_and(|edit| edit.restoring) => {
                OutputStatus::Restoring
            }
            None if self.edit.is_some() => OutputStatus::Applying,
            None if self.lost || (self.heard && actual.is_none()) => OutputStatus::Reselect,
            None => match actual {
                None => OutputStatus::Waiting,
                Some(format) if !self.committed.accepts(format) => OutputStatus::Reselect,
                Some(format)
                    if format.encoding == Encoding::Pcm
                        && self.committed.policy.passthrough != Passthrough::Off =>
                {
                    OutputStatus::PcmFallback
                }
                Some(_) => OutputStatus::Ready,
            },
        };
        OutputSnapshot {
            devices: self.devices.menu.clone(),
            selected,
            policy: self.committed.policy,
            effects: self.effects,
            status,
            actual: if self.busy() { None } else { actual },
        }
    }

    pub(super) fn busy(&self) -> bool {
        self.attempt.is_some() || self.edit.is_some()
    }

    pub(super) fn begin(&mut self, request: OutputRequest, now: Instant) -> bool {
        if self.busy()
            || (request.policy.passthrough != Passthrough::Off
                && self.effects != AudioEffects::default())
        {
            return false;
        }
        let Some(name) = self.devices.resolve(request.device) else {
            return false;
        };
        let target = Route {
            device: name.to_owned(),
            policy: request.policy,
        };
        // A device which disappeared and returned is a new choice. Reapply
        // the full safe policy instead of trusting the previous native state.
        let reapply = self.snapshot().status == OutputStatus::Reselect;
        self.attempt = Some(Attempt::new(&self.committed, target, reapply, false, now));
        true
    }

    fn changed_list(&mut self) {
        if self.devices.find(&self.committed.device).is_none() {
            self.lost = true;
        }
        // Even A → B → A should not authorize an outstanding A choice.
        if let Some(attempt) = &mut self.attempt {
            attempt.invalid = true;
        }
        if let Some(edit) = &mut self.edit {
            edit.invalid = true;
        }
    }

    pub(super) fn observe(&mut self, event: &Event, now: Instant) {
        if let Event::PropertyChange { name, value, .. } = event {
            if name == "audio-device-list" {
                let raw = match value {
                    Value::Str(raw) => raw.as_str(),
                    _ => "",
                };
                if device_list::update(&mut self.devices, raw) {
                    self.changed_list();
                }
            } else {
                self.live.update(name, value);
                if !self.busy() && self.live.actual(&self.committed).is_some() {
                    self.heard = true;
                }
            }
        }
        if let Some(attempt) = &mut self.attempt {
            attempt.observe(event, now);
        }
        if let Some(edit) = &mut self.edit {
            edit.observe(event, now, &self.owned_graph, &self.committed);
        }
    }

    /// The caller consumes serial only for Sent. A playing output needs a
    /// fresh audio clock. A paused one still needs a live AO and format.
    pub(super) fn poll(
        &mut self,
        client: &Mpv,
        serial: u64,
        moving: bool,
        now: Instant,
    ) -> Progress {
        if self.edit.is_some() {
            return self.advance_effects(serial, moving, now, |op, route| match op {
                EffectOp::Read => client.get_property_async(serial, "af", Format::Str).is_ok(),
                EffectOp::Write(graph) => client
                    .command_with_reply(serial, &["set", "af", &graph])
                    .is_ok(),
                EffectOp::Verify(operation) => operation.send(client, serial, route),
            });
        }
        self.advance(serial, moving, now, |operation, route| {
            operation.send(client, serial, route)
        })
    }

    fn advance(
        &mut self,
        serial: u64,
        moving: bool,
        now: Instant,
        issue: impl FnOnce(Operation, &Route) -> bool,
    ) -> Progress {
        let Some(mut attempt) = self.attempt.take() else {
            return Progress::Wait;
        };
        let step = attempt.poll(now, moving, issue, serial);
        match step {
            Step::Sent | Step::Wait => {
                self.attempt = Some(attempt);
                if matches!(step, Step::Sent) {
                    Progress::Sent
                } else {
                    Progress::Wait
                }
            }
            Step::Verified => {
                self.committed = attempt.target;
                self.live = attempt.signal;
                self.lost = false;
                self.heard = true;
                if attempt.restoring {
                    Progress::Rejected
                } else {
                    Progress::Applied
                }
            }
            Step::Failed
                if !attempt.restoring
                    && !self.lost
                    && self.devices.find(&self.committed.device).is_some() =>
            {
                // Some writes may already have taken effect. Restore the
                // whole last verified policy and verify it before releasing
                // the command slot. Never retry a failed restoration forever.
                self.attempt = Some(Attempt::new(
                    &attempt.target,
                    self.committed.clone(),
                    false,
                    true,
                    now,
                ));
                Progress::Wait
            }
            Step::Failed => {
                self.lost = true;
                Progress::Rejected
            }
            Step::Uncertain => {
                self.lost = true;
                Progress::Retire
            }
        }
    }
}

// The graph contains only fixed filters and a bounded integer gain. No
// filter text from the device, a file or the UI is executed or replayed.
fn effect_graph(effects: AudioEffects) -> String {
    let eq = match effects.equalizer {
        Equalizer::Flat => "",
        Equalizer::Voice => "highpass=f=100,equalizer=f=2500:t=q:w=1.2:g=4",
        Equalizer::BassBoost => "equalizer=f=80:t=q:w=1.0:g=5",
        Equalizer::Cinema => {
            "equalizer=f=70:t=q:w=1.0:g=3,equalizer=f=2500:t=q:w=1.2:g=2,equalizer=f=10000:t=q:w=1.0:g=2"
        }
        Equalizer::LateNight => "dynaudnorm=f=150:g=15:p=0.9:m=10",
    };
    let mut graph = eq.to_owned();
    if effects.gain.tenths() != 0 {
        if !graph.is_empty() {
            graph.push(',');
        }
        graph.push_str(&format!(
            "volume={:.1}dB",
            f64::from(effects.gain.tenths()) / 10.
        ));
    }
    graph
}

fn graph_spec(effects: AudioEffects) -> String {
    let graph = effect_graph(effects);
    if graph.is_empty() {
        String::new()
    } else {
        format!("@iris-effects:lavfi=[{graph}]")
    }
}

fn confirmed_graph(effects: AudioEffects, text: &str) -> bool {
    let graph = effect_graph(effects);
    if graph.is_empty() {
        return text.is_empty();
    }
    let Some(value) = text.strip_prefix("@iris-effects:lavfi=") else {
        return false;
    };
    // libmpv can print a named graph and length-quote a value supplied
    // with square brackets. Never absorb extra filters into our ownership.
    let value = value.strip_prefix("graph=").unwrap_or(value);
    value == graph || value == format!("[{graph}]") || value == format!("%{}%{graph}", graph.len())
}

enum EffectOp {
    Read,
    Write(String),
    Verify(Operation),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum EditPhase {
    Inspect,
    Write,
    ReadBack,
    CheckOutput,
}

struct EffectEdit {
    target: AudioEffects,
    restoring: bool,
    phase: EditPhase,
    pending: Option<u64>,
    deadline: Instant,
    invalid: bool,
    written: bool,
    readback: String,
    verify: Option<Attempt>,
}

impl EffectEdit {
    fn new(target: AudioEffects, restoring: bool, now: Instant) -> Self {
        Self {
            target,
            restoring,
            phase: if restoring {
                EditPhase::Write
            } else {
                EditPhase::Inspect
            },
            pending: None,
            deadline: now + Duration::from_secs(3),
            invalid: false,
            written: false,
            readback: String::new(),
            verify: None,
        }
    }

    fn observe(&mut self, event: &Event, now: Instant, owned: &str, route: &Route) {
        if let Some(verify) = self.verify.as_mut() {
            verify.observe(event, now);
            return;
        }
        let Some(serial) = self.pending else { return };
        match event {
            Event::CommandReply { id, error }
                if *id == serial && self.phase == EditPhase::Write =>
            {
                self.pending = None;
                self.invalid |= *error != 0;
                self.phase = EditPhase::ReadBack;
            }
            Event::GetPropertyReply {
                id,
                error,
                name,
                value,
            } if *id == serial
                && matches!(self.phase, EditPhase::Inspect | EditPhase::ReadBack) =>
            {
                self.pending = None;
                let Value::Str(text) = value else {
                    self.invalid = true;
                    return;
                };
                if *error != 0 || name != "af" || text.len() > 4096 {
                    self.invalid = true;
                } else if self.phase == EditPhase::Inspect {
                    // Treat any pre-existing filter, including the audio
                    // analysis probe, as foreign unless verified by this load.
                    self.invalid |= text != owned;
                    self.phase = EditPhase::Write;
                } else {
                    self.invalid |= !confirmed_graph(self.target, text);
                    self.readback.clone_from(text);
                    self.phase = EditPhase::CheckOutput;
                    self.verify = Some(Attempt::new(route, route.clone(), false, false, now));
                }
            }
            _ => {}
        }
    }

    fn poll(
        &mut self,
        serial: u64,
        moving: bool,
        now: Instant,
        issue: impl FnOnce(EffectOp) -> bool,
    ) -> Step {
        if self.pending.is_some() && self.phase == EditPhase::Write {
            return if now < self.deadline {
                Step::Wait
            } else {
                Step::Uncertain
            };
        }
        if self.invalid || now >= self.deadline {
            return Step::Failed;
        }
        if self.pending.is_some() {
            return Step::Wait;
        }
        if let Some(verify) = self.verify.as_mut() {
            return verify.poll(now, moving, |op, _| issue(EffectOp::Verify(op)), serial);
        }
        let op = if self.phase == EditPhase::Write {
            EffectOp::Write(graph_spec(self.target))
        } else {
            EffectOp::Read
        };
        if !issue(op) {
            return Step::Failed;
        }
        self.written |= self.phase == EditPhase::Write;
        self.pending = Some(serial);
        Step::Sent
    }
}

impl AudioOutput {
    pub(super) fn begin_effects(
        &mut self,
        device: DeviceChoice,
        effects: AudioEffects,
        now: Instant,
    ) -> bool {
        let snapshot = self.snapshot();
        if snapshot.status != OutputStatus::Ready
            || snapshot.selected != Some(device)
            || snapshot.policy.passthrough != Passthrough::Off
        {
            return false;
        }
        self.edit = Some(EffectEdit::new(effects, false, now));
        true
    }

    fn advance_effects(
        &mut self,
        serial: u64,
        moving: bool,
        now: Instant,
        issue: impl FnOnce(EffectOp, &Route) -> bool,
    ) -> Progress {
        let Some(mut edit) = self.edit.take() else {
            return Progress::Wait;
        };
        if edit.restoring
            && !edit.invalid
            && edit.verify.is_some()
            && (self.lost || self.live.actual(&self.committed).is_none())
        {
            // The previous graph has been read back, but a removed device
            // cannot provide an output clock. Keep the selector available.
            self.owned_graph = edit.readback;
            self.lost = true;
            return Progress::Rejected;
        }
        let step = edit.poll(serial, moving, now, |op| issue(op, &self.committed));
        match step {
            Step::Sent | Step::Wait => {
                self.edit = Some(edit);
                if matches!(step, Step::Sent) {
                    Progress::Sent
                } else {
                    Progress::Wait
                }
            }
            Step::Verified => {
                let Some(verified) = edit.verify else {
                    return Progress::Retire;
                };
                self.live = verified.signal;
                self.effects = edit.target;
                self.owned_graph = edit.readback;
                if edit.restoring {
                    Progress::Rejected
                } else {
                    Progress::Applied
                }
            }
            Step::Failed if !edit.written && !edit.restoring => Progress::Rejected,
            Step::Failed if !edit.restoring => {
                self.edit = Some(EffectEdit::new(self.effects, true, now));
                Progress::Wait
            }
            Step::Failed | Step::Uncertain => Progress::Retire,
        }
    }
}

#[cfg(test)]
mod captured;
#[cfg(test)]
mod null_playback;
#[cfg(test)]
mod tests;
