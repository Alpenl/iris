//! One device menu and one asynchronous settings transaction per player.
//! All requests use the transport's serial allocator and the existing pump.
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
            self.devices.update_json(&raw);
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
        // Rollback restores the already-committed route/graph, so unrelated
        // device-list churn must not abort it; if the committed device itself
        // disappeared, `self.lost` lets rollback finish writes and degrade
        // gracefully to Reselect instead of retiring with Error::Audio.
        if let Some(attempt) = &mut self.attempt
            && !attempt.restoring
        {
            attempt.invalid = true;
        }
        if let Some(edit) = &mut self.edit
            && !edit.restoring
        {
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
                if self.devices.update_json(raw) {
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
        if attempt.restoring && !attempt.invalid && attempt.writes_done() && self.lost {
            // Safe rollback writes have completed, but the committed device
            // disappeared and cannot supply a live output clock.
            return Progress::Rejected;
        }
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
mod captured {
    use super::tests::{healthy, prop_ev, read_named};
    use super::*;
    use iris_core::audio_output::MixLevel;

    fn pcm() -> AudioOutput {
        let (mut output, now) = (AudioOutput::default(), Instant::now());
        for (k, v) in [
            ("audio-device", Value::Str("auto".into())),
            ("current-ao", Value::Str("wasapi".into())),
            ("audio-out-params/channels", Value::Str("stereo".into())),
            ("audio-out-params/samplerate", Value::Int(48000)),
            ("audio-out-params/format", Value::Str("float".into())),
        ] {
            output.observe(&prop_ev(1, k, v), now);
        }
        output
    }

    fn voice() -> AudioEffects {
        AudioEffects {
            equalizer: Equalizer::Voice,
            gain: MixLevel::new(3.5),
        }
    }

    fn run(
        output: &mut AudioOutput,
        now: Instant,
        base: u64,
        af: &mut String,
        reject: bool,
    ) -> Progress {
        for serial in base..base + 20 {
            let mut reply = None;
            let result = output.advance_effects(serial, true, now, |op, route| {
                reply = Some(match op {
                    EffectOp::Read => read_named(serial, "af", Value::Str(af.clone())),
                    EffectOp::Write(graph) => {
                        *af = graph;
                        Event::CommandReply {
                            id: serial,
                            error: if reject { -10 } else { 0 },
                        }
                    }
                    EffectOp::Verify(op @ Operation::Read(_)) => healthy(serial, op, route),
                    EffectOp::Verify(_) => panic!("PCM verification must be read-only"),
                });
                true
            });
            if result != Progress::Sent {
                return result;
            }
            output.observe(&reply.unwrap(), now);
        }
        panic!("unbounded effect verification")
    }

    #[test]
    fn presets_are_static_and_default_clears_the_owned_graph() {
        let (mut out, now, mut af) = (pcm(), Instant::now(), String::new());
        let dev = out.snapshot().selected.unwrap();
        for (i, (equalizer, filter)) in [
            (Equalizer::Voice, "highpass=f=100"),
            (Equalizer::BassBoost, "equalizer=f=80"),
            (Equalizer::Cinema, "equalizer=f=10000"),
            (Equalizer::LateNight, "dynaudnorm=f=150"),
            (Equalizer::Flat, "volume=3.5dB"),
        ]
        .into_iter()
        .enumerate()
        {
            let effects = AudioEffects {
                equalizer,
                ..voice()
            };
            assert!(out.begin_effects(dev, effects, now));
            assert_eq!(
                run(&mut out, now, 2 + i as u64 * 20, &mut af, false),
                Progress::Applied
            );
            assert_eq!(out.snapshot().effects, effects);
            assert!(af.contains(filter) && af.contains("volume=3.5dB"));
        }
        assert!(out.begin_effects(dev, AudioEffects::default(), now));
        assert_eq!(run(&mut out, now, 130, &mut af, false), Progress::Applied);
        assert!(af.is_empty());
    }

    #[test]
    fn foreign_filters_and_unconfirmed_routes_are_never_replaced() {
        let (now, mut out) = (Instant::now(), pcm());
        let dev = out.snapshot().selected.unwrap();
        assert!(!AudioOutput::default().begin_effects(dev, voice(), now));
        assert!(out.begin_effects(dev, voice(), now));
        let mut af = String::from("@marker:lavfi=[astats]");
        assert_eq!(run(&mut out, now, 2, &mut af, false), Progress::Rejected);
        assert_eq!(
            (af.as_str(), out.snapshot().effects),
            ("@marker:lavfi=[astats]", AudioEffects::default())
        );
        out.committed.policy.passthrough = Passthrough::All;
        assert!(!out.begin_effects(dev, voice(), now));
    }

    #[test]
    fn a_failed_edit_verifies_the_restore_before_retaining_the_previous_preset() {
        let (mut out, now, mut af) = (pcm(), Instant::now(), String::new());
        let dev = out.snapshot().selected.unwrap();
        assert!(out.begin_effects(dev, voice(), now));
        assert_eq!(run(&mut out, now, 2, &mut af, false), Progress::Applied);
        let prev = af.clone();
        assert!(out.begin_effects(dev, AudioEffects::default(), now));
        assert_eq!(run(&mut out, now, 30, &mut af, true), Progress::Wait);
        assert_eq!(out.snapshot().status, OutputStatus::Restoring);
        assert_eq!(run(&mut out, now, 60, &mut af, false), Progress::Rejected);
        assert_eq!(
            (af, out.snapshot().effects, out.snapshot().status),
            (prev, voice(), OutputStatus::Ready)
        );
    }

    #[test]
    fn wrong_receipt_cannot_authorize_a_write_or_unlock_a_late_one() {
        let (mut out, now) = (pcm(), Instant::now());
        let dev = out.snapshot().selected.unwrap();
        assert!(out.begin_effects(dev, voice(), now));
        assert_eq!(
            out.advance_effects(2, true, now, |op, _| matches!(op, EffectOp::Read)),
            Progress::Sent
        );
        out.observe(&read_named(1, "af", Value::Str(String::new())), now);
        assert_eq!(
            out.advance_effects(3, true, now, |_, _| panic!()),
            Progress::Wait
        );
        out.observe(&read_named(2, "af", Value::Str(String::new())), now);
        assert_eq!(
            out.advance_effects(3, true, now, |op, _| matches!(op, EffectOp::Write(_))),
            Progress::Sent
        );
        out.observe(&Event::CommandReply { id: 4, error: 0 }, now);
        let expired = now + Duration::from_secs(4);
        assert_eq!(
            out.advance_effects(4, true, expired, |_, _| panic!()),
            Progress::Retire
        );
    }

    #[test]
    fn confirmation_requires_the_whole_filter_and_disallows_a_foreign_tail() {
        let (effects, spec, graph) = (voice(), graph_spec(voice()), effect_graph(voice()));
        assert!(confirmed_graph(effects, &spec));
        assert!(confirmed_graph(
            effects,
            &format!("@iris-effects:lavfi=graph=%{}%{graph}", graph.len())
        ));
        assert!(!confirmed_graph(
            effects,
            &format!("{spec},lavfi=[volume=9dB]")
        ));
        assert!(!confirmed_graph(AudioEffects::default(), &spec));
    }

    #[test]
    fn locked_engine_accepts_effect_specs_on_the_null_sink() {
        let client = super::super::open(0.into()).unwrap();
        for effects in [voice(), AudioEffects::default()] {
            client
                .command(&["set", "af", &graph_spec(effects)])
                .unwrap();
            assert!(confirmed_graph(
                effects,
                &client.get_property_string("af").unwrap()
            ));
        }
    }

    #[test]
    fn removal_after_a_filter_write_preserves_reselection_after_the_restore() {
        let (mut out, now, mut af) = (pcm(), Instant::now(), String::new());
        let dev = out.snapshot().selected.unwrap();
        assert!(out.begin_effects(dev, voice(), now));
        assert_eq!(run(&mut out, now, 2, &mut af, true), Progress::Wait);
        out.observe(&prop_ev(21, "current-ao", Value::None), now);
        assert_eq!(run(&mut out, now, 30, &mut af, false), Progress::Rejected);
        let recovered = out.snapshot();
        assert!(af.is_empty() && recovered.status == OutputStatus::Reselect);
        assert!(recovered.actual.is_none() && recovered.selected.is_none());
        assert!(recovered.menu().is_some() && !out.busy());
    }

    #[test]
    fn ir050_device_list_change_during_rollback_degrades_gracefully_without_retiring() {
        // 1. Effect rollback + committed device disappears from audio-device-list:
        //    must finish reading back the restored filter graph and degrade to Reselect
        //    (Progress::Rejected) instead of aborting into Progress::Retire (Error::Audio).
        let (mut out, now, mut af) = (pcm(), Instant::now(), String::new());
        out.devices
            .replace([("wasapi/headset", "Headset")].into_iter());
        out.committed.device = "wasapi/headset".into();
        out.observe(
            &prop_ev(1, "audio-device", Value::Str("wasapi/headset".into())),
            now,
        );
        let dev = out.snapshot().selected.unwrap();
        assert!(out.begin_effects(dev, voice(), now));
        assert_eq!(run(&mut out, now, 2, &mut af, true), Progress::Wait);
        assert_eq!(out.snapshot().status, OutputStatus::Restoring);
        // Simulate hotplug removing the committed device mid-rollback.
        out.devices.replace([("wasapi/other", "Other")].into_iter());
        out.changed_list();
        assert_eq!(
            run(&mut out, now, 30, &mut af, false),
            Progress::Rejected,
            "IR-050: device-list change during effect rollback retired instead of degrading"
        );
        assert!(af.is_empty());
        assert_eq!(out.snapshot().status, OutputStatus::Reselect);

        // 2. Effect rollback + unrelated device hotplug:
        //    committed device still exists, so rollback must complete cleanly to Ready.
        let (mut out, mut af) = (pcm(), String::new());
        out.devices
            .replace([("wasapi/headset", "Headset")].into_iter());
        out.committed.device = "wasapi/headset".into();
        out.observe(
            &prop_ev(1, "audio-device", Value::Str("wasapi/headset".into())),
            now,
        );
        let dev = out.snapshot().selected.unwrap();
        assert!(out.begin_effects(dev, voice(), now));
        assert_eq!(run(&mut out, now, 2, &mut af, true), Progress::Wait);
        assert_eq!(out.snapshot().status, OutputStatus::Restoring);
        out.devices
            .replace([("wasapi/headset", "Headset"), ("wasapi/usb", "USB")].into_iter());
        out.changed_list();
        assert_eq!(
            run(&mut out, now, 30, &mut af, false),
            Progress::Rejected,
            "IR-050: unrelated device hotplug aborted effect rollback into Retire"
        );
        assert!(af.is_empty());
        assert_eq!(out.snapshot().status, OutputStatus::Ready);
    }
}

#[cfg(test)]
mod null_playback {
    use super::*;
    use crate::{Playback, timeline::CLIP};
    use iris_core::{Action, AudioTrack, Receipt, Session, State};
    use std::sync::mpsc::sync_channel;

    #[test]
    fn stale_settings_are_rejected_and_the_same_null_sink_playback_keeps_moving() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("output-interruption.mkv");
        std::fs::write(&path, CLIP).unwrap();
        let mut session = Session::default();
        let id = session.begin().unwrap();
        let old = OutputSnapshot {
            status: OutputStatus::Reselect,
            devices: AudioOutput::default().snapshot().devices,
            ..Default::default()
        };
        assert!(session.observe(
            id,
            State {
                output_menu: old.menu(),
                ..State::default()
            }
        ));
        let device = old.devices[0].choice;
        let route = Action::AudioOutput(OutputRequest {
            device,
            policy: Default::default(),
        });
        let effects = Action::AudioEffects {
            device,
            effects: AudioEffects {
                equalizer: Equalizer::Voice,
                ..Default::default()
            },
        };
        let (stale_route, stale_effect) = (
            session.command(route).unwrap(),
            session.command(effects).unwrap(),
        );
        let (wake, updates) = sync_channel(1);
        let player = Playback::start(id, path, 0, move || {
            let _ = wake.try_send(());
        })
        .unwrap();
        let until = Instant::now() + Duration::from_secs(5);
        let (mut expected, mut receipts, mut resumed) = (None, Vec::new(), None);
        loop {
            updates
                .recv_timeout(until.saturating_duration_since(Instant::now()))
                .unwrap();
            let Some(delivery) = player.take() else {
                continue;
            };
            let u = delivery.unwrap();
            assert!(u.id == id && session.observe(id, u.state));
            assert!(
                u.output.status == OutputStatus::Waiting
                    && u.output.actual.is_none()
                    && u.output.selected.is_none()
                    && u.output.menu().is_none()
                    && u.state.output_menu.is_none()
                    && u.output.effects == AudioEffects::default()
            );
            assert!(session.command(route).is_none() && session.command(effects).is_none());
            assert!(!u.state.ended && Instant::now() < until);
            receipts.extend(u.receipts);
            if let Some((ordinal, order)) = &expected {
                let order: &[Receipt; 4] = order;
                assert!(order.starts_with(&receipts));
                if receipts.len() == order.len() {
                    assert_eq!(u.state.audio.map(|t| t.ordinal), Some(*ordinal));
                    let start = *resumed.get_or_insert(u.state.position);
                    if u.state.position.saturating_sub(start) >= Duration::from_millis(250) {
                        assert!(
                            !u.state.paused && u.state.audio_delay_ms == 50 && u.state.volume == 0
                        );
                        break;
                    }
                }
            } else if let Some(track) = u.state.audio.filter(|t| t.count == 2)
                && u.state.position >= Duration::from_millis(50)
            {
                let ordinal = 3 - track.ordinal;
                let select = session
                    .command(Action::SelectAudio(AudioTrack { ordinal, ..track }))
                    .unwrap();
                let delay = session.command(Action::AudioDelayMs(50)).unwrap();
                for cmd in [stale_route, stale_effect, select, delay] {
                    player.send(cmd).unwrap();
                }
                expected = Some((
                    ordinal,
                    [
                        Receipt::Rejected(stale_route),
                        Receipt::Rejected(stale_effect),
                        Receipt::Applied(select),
                        Receipt::Applied(delay),
                    ],
                ));
            }
        }
        player.shutdown().unwrap();
        dir.close().unwrap();
    }
}

#[cfg(test)]
mod tests;
