//! Read-only, opt-in telemetry for tests/probes/audio_output/run.py.
//! This observer never starts playback, selects a device or writes settings.

use iris_app::{
    Action, Command, LoadId, Receipt, State,
    audio_output::{DeviceChoice, Encoding, OutputSnapshot, OutputStatus},
};
use std::{
    path::Path,
    time::{Duration, Instant},
};

#[cfg(test)]
mod tests;

#[derive(Clone, Copy)]
enum Stage {
    Select,
    Awaiting {
        command: Command,
        at: Duration,
        recovery: bool,
    },
    Measuring {
        command: Command,
        start: Duration,
        at: Duration,
        advances: u8,
        recovery: bool,
    },
    Watch {
        device: DeviceChoice,
        count: usize,
    },
    Reselect,
    Done,
}

pub(super) struct Probe {
    owner: LoadId,
    started: Instant,
    removal: bool,
    stage: Stage,
    saved: State,
    elapsed: Duration,
}

fn synthetic(root: &Path, file: &Path) -> bool {
    root.is_absolute()
        && root
            .file_name()
            .is_some_and(|s| s.as_encoded_bytes().starts_with(b"iris-audio-output-"))
        && file == root.join("silence.wav")
}

fn observed(snapshot: &OutputSnapshot) -> Option<DeviceChoice> {
    let choice = snapshot.selected?;
    let actual = snapshot.actual?;
    (matches!(
        snapshot.status,
        OutputStatus::Ready | OutputStatus::PcmFallback
    ) && snapshot.menu()?.contains(choice)
        && snapshot.contains(choice)
        && actual.sample_rate != 0
        && actual.channels != 0)
        .then_some(choice)
}

fn usable(state: State) -> bool {
    state.duration == Some(Duration::from_secs(90))
        && !state.paused
        && !state.ended
        && !state.still_image
        && !state.can_step_frames
        && state.audio.is_some_and(|track| track.count == 1)
        && state.speed_percent == 100
}

fn verified_route(
    command: Command,
    state: State,
    snapshot: &OutputSnapshot,
) -> Option<DeviceChoice> {
    let Action::AudioOutput(request) = command.action() else {
        return None;
    };
    (usable(state)
        && snapshot.policy == request.policy
        && observed(snapshot) == Some(request.device))
    .then_some(request.device)
}

// Only bounded values from the current media and verified format enter the
// probe output. Device names, native IDs, file paths and volume never do.
fn report(event: &str, elapsed: Duration, state: State, snapshot: &OutputSnapshot) -> String {
    let device = observed(snapshot);
    let index = device.map_or(-1, |choice| i16::from(choice.index));
    let (channels, rate, codec) = match snapshot.actual.filter(|_| device.is_some()) {
        Some(actual) => (
            actual.channels,
            actual.sample_rate,
            match actual.encoding {
                Encoding::Pcm => "pcm",
                Encoding::Ac3 => "ac3",
                Encoding::Dts => "dts",
                Encoding::Eac3 => "eac3",
                Encoding::DtsHd => "dts-hd",
                Encoding::TrueHd => "truehd",
            },
        ),
        None => (0, 0, "none"),
    };
    format!(
        "iris-probe: audio-output {event} {} {} {} {index} {channels} {rate} {codec}",
        elapsed.as_millis(),
        state.position.as_millis(),
        snapshot.devices.len()
    )
}

impl Probe {
    pub(super) fn arm(owner: LoadId, state: State, snapshot: &OutputSnapshot) -> Option<Self> {
        let removal = crate::platform::simulate("audio-output-removal");
        if !removal && !crate::platform::simulate("audio-output") {
            return None;
        }
        let mut args = std::env::args_os().skip(1);
        if args.next()? != "--"
            || !synthetic(&std::env::temp_dir(), Path::new(&args.next()?))
            || args.next().is_some()
            || !usable(state)
        {
            return None;
        }
        if observed(snapshot).is_none()
            || snapshot.devices.len() < 2
            || state.output_menu != snapshot.menu()
        {
            println!("{}", report("unavailable", Duration::ZERO, state, snapshot));
            return None;
        }
        println!("{}", report("ready", Duration::ZERO, state, snapshot));
        Some(Self::new(owner, state, removal))
    }

    fn new(owner: LoadId, state: State, removal: bool) -> Self {
        Self {
            owner,
            started: Instant::now(),
            removal,
            stage: Stage::Select,
            saved: state,
            elapsed: Duration::ZERO,
        }
    }

    pub(super) fn submitted(&mut self, command: Command, snapshot: &OutputSnapshot) {
        let at = self.started.elapsed();
        if !matches!(self.stage, Stage::Done) && !self.track(command, snapshot, at) {
            self.stage = Stage::Done;
            println!("{}", report("interference", at, self.saved, snapshot));
        }
    }

    fn track(&mut self, command: Command, snapshot: &OutputSnapshot, at: Duration) -> bool {
        let Action::AudioOutput(request) = command.action() else {
            return false;
        };
        if at < self.elapsed
            || command.id() != self.owner
            || request.policy != snapshot.policy
            || !snapshot.contains(request.device)
            || !snapshot
                .menu()
                .is_some_and(|menu| menu.contains(request.device))
        {
            return false;
        }
        let recovery = match self.stage {
            Stage::Select
                if request.device.index > 0
                    && observed(snapshot).is_some_and(|current| current != request.device) =>
            {
                false
            }
            Stage::Reselect
                if snapshot.status == OutputStatus::Reselect
                    && snapshot.selected.is_none()
                    && snapshot.actual.is_none() =>
            {
                true
            }
            _ => return false,
        };
        self.stage = Stage::Awaiting {
            command,
            recovery,
            at,
        };
        true
    }

    pub(super) fn observe(
        &mut self,
        id: LoadId,
        state: State,
        snapshot: &OutputSnapshot,
        receipts: &[Receipt],
    ) {
        if id != self.owner || matches!(self.stage, Stage::Done) {
            return;
        }
        let now = self.started.elapsed();
        if let Some(event) = self.advance(now, state, snapshot, receipts) {
            println!("{}", report(event, now, state, snapshot));
        }
    }

    fn fail(&mut self, event: &'static str) -> Option<&'static str> {
        self.stage = Stage::Done;
        Some(event)
    }

    fn advance(
        &mut self,
        now: Duration,
        state: State,
        snapshot: &OutputSnapshot,
        receipts: &[Receipt],
    ) -> Option<&'static str> {
        // Manual selection may take much longer than the transaction itself.
        // Allow two three-second worker attempts plus UI delivery, starting
        // at submission. A running clock or stale reply cannot renew it.
        if let Stage::Awaiting { at, .. } = self.stage
            && now.checked_sub(at)? > Duration::from_secs(8)
        {
            return self.fail("unverified");
        }
        let previous = self.saved;
        let interval = now.checked_sub(self.elapsed)?;
        self.elapsed = now;
        self.saved = state;
        if (state.muted, state.volume, state.volume_boost)
            != (previous.muted, previous.volume, previous.volume_boost)
            || state.duration != previous.duration
            || state.ended
            || state.output_menu != snapshot.menu()
        {
            return self.fail("interference");
        }
        // Allow short reconfiguration jitter. Restarting the clip and then
        // returning fresh samples is not playback continuity.
        let tolerance = Duration::from_millis(400);
        if previous.position.saturating_sub(state.position) > tolerance
            || state.position.saturating_sub(previous.position) > interval + tolerance
        {
            return self.fail("interrupted");
        }
        match self.stage {
            Stage::Awaiting {
                command, recovery, ..
            } => {
                let mut matching = receipts.iter().filter(|r| r.command() == command);
                let receipt = matching.next()?;
                if matching.next().is_some() {
                    return self.fail("interference");
                }
                if matches!(receipt, Receipt::Rejected(_)) {
                    return self.fail("rejected");
                }
                if verified_route(command, state, snapshot).is_none() {
                    return self.fail("unverified");
                }
                self.stage = Stage::Measuring {
                    command,
                    start: state.position,
                    at: now,
                    advances: 0,
                    recovery,
                };
                Some(if recovery { "recovered" } else { "switched" })
            }
            Stage::Measuring {
                command,
                start,
                at,
                mut advances,
                recovery,
            } => {
                // A second result for this same command is ambiguous even
                // if the worker delivered it in a later update.
                if receipts.iter().any(|r| r.command() == command) {
                    return self.fail("interference");
                }
                let Some(device) = verified_route(command, state, snapshot) else {
                    return self.fail("interrupted");
                };
                let elapsed = now.saturating_sub(at);
                let progress = state.position.saturating_sub(start);
                // A seek, a single delayed tick, or a frozen observer cannot
                // prove the post-switch playback clock is running.
                if state.position < previous.position || elapsed > Duration::from_secs(5) {
                    return self.fail("interrupted");
                }
                if state.position > previous.position {
                    advances = advances.saturating_add(1);
                }
                if advances < 2
                    || progress < Duration::from_millis(250)
                    || elapsed < Duration::from_millis(200)
                {
                    self.stage = Stage::Measuring {
                        command,
                        start,
                        at,
                        advances,
                        recovery,
                    };
                    return None;
                }
                self.stage = if self.removal && !recovery {
                    Stage::Watch {
                        device,
                        count: snapshot.devices.len(),
                    }
                } else {
                    Stage::Done
                };
                Some(if recovery { "continued" } else { "moving" })
            }
            Stage::Watch { device, count } => {
                // A format mismatch, a transient AO reset or a menu reorder
                // does not show that the selected output disappeared.
                if snapshot.status == OutputStatus::Reselect
                    && snapshot.selected.is_none()
                    && snapshot.actual.is_none()
                    && snapshot.devices.len() < count
                    && snapshot.menu().is_some_and(|menu| !menu.contains(device))
                {
                    self.stage = Stage::Reselect;
                    Some("missing")
                } else {
                    None
                }
            }
            Stage::Select | Stage::Reselect | Stage::Done => None,
        }
    }
}
