//! Edits always start from the last verified worker snapshot. Closing
//! the dialog does not cancel a command already accepted by the worker.
use iris_app::{
    Action, Command, LoadId, Receipt,
    audio_output::{
        AudioEffects, Channels, DeviceChoice, Encoding, Equalizer, MixLevel, OutputPolicy,
        OutputRequest, OutputSnapshot, OutputStatus, Passthrough,
    },
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Page {
    Devices,
    Channels,
    Effects,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Level {
    Center,
    Surround,
    Gain,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Step {
    Less,
    Zero,
    More,
}

impl Step {
    fn apply(self, current: MixLevel) -> MixLevel {
        let db = f64::from(current.tenths()) / 10.;
        match self {
            Self::Less => MixLevel::new(db - 0.5),
            Self::Zero => MixLevel::default(),
            Self::More => MixLevel::new(db + 0.5),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Item {
    Page(Page),
    Device(DeviceChoice),
    Channel(Channels),
    Pass(Passthrough),
    Normalize,
    Lfe,
    Adjust(Level, Step),
    Preset(Equalizer),
    ResetEffects,
    ResetOutput,
    Close,
}

#[derive(Clone, Copy)]
pub(super) enum Feedback {
    NotQueued,
    Confirmed,
    Changed,
    OutputRejected,
    EffectsRejected,
}

#[derive(Default)]
pub(super) struct Model {
    owner: Option<LoadId>,
    pub(super) snapshot: OutputSnapshot,
    pending: Option<Command>,
    pub(super) feedback: Option<Feedback>,
}

impl Model {
    pub(super) fn submitted(&mut self, command: Command) {
        if self.owner == Some(command.id())
            && matches!(
                command.action(),
                Action::AudioOutput(_) | Action::AudioEffects { .. }
            )
        {
            self.pending = Some(command);
            self.feedback = None;
        }
    }

    pub(super) fn submission_failed(&mut self) {
        self.feedback = Some(Feedback::NotQueued);
    }

    pub(super) fn routing(&self) -> bool {
        self.pending
            .is_some_and(|c| matches!(c.action(), Action::AudioOutput(_)))
    }

    pub(super) fn confirmed_route(&self) -> Option<iris_media::AudioRoute> {
        if !matches!(self.feedback, Some(Feedback::Confirmed)) {
            return None;
        }
        let choice = self.live_device()?;
        let device = self
            .snapshot
            .devices
            .get(usize::from(choice.index))?
            .fingerprint;
        if device.is_some() != (choice.index != 0) {
            return None;
        }
        Some(
            iris_media::AudioRoute {
                device,
                policy: self.snapshot.policy,
            }
            .for_next_load(),
        )
    }

    pub(super) fn pending(&self) -> bool {
        self.pending.is_some()
    }

    pub(super) fn observe(
        &mut self,
        id: LoadId,
        snapshot: &OutputSnapshot,
        receipts: &[Receipt],
    ) -> bool {
        if self.owner.is_some_and(|owner| owner != id) {
            return false;
        }
        let changed = self.owner.is_none() || self.snapshot != *snapshot;
        if changed {
            self.owner = Some(id);
            self.snapshot = snapshot.clone();
            self.feedback = None;
        }
        let Some(receipt) = self
            .pending
            .and_then(|command| receipts.iter().find(|r| r.command() == command))
        else {
            return changed;
        };
        self.pending = None;
        // A successful receipt may be coalesced with a disconnect or a
        // reordered list. Never attribute that receipt to a different row.
        let matches = match receipt.command().action() {
            Action::AudioOutput(request) => {
                snapshot.selected == Some(request.device) && snapshot.policy == request.policy
            }
            Action::AudioEffects { device, effects } => {
                snapshot.selected == Some(device) && snapshot.effects == effects
            }
            _ => false,
        };
        self.feedback = Some(match receipt {
            Receipt::Applied(_) if matches && self.live_device().is_some() => Feedback::Confirmed,
            Receipt::Applied(_) => Feedback::Changed,
            Receipt::Rejected(command)
                if matches!(command.action(), Action::AudioEffects { .. }) =>
            {
                Feedback::EffectsRejected
            }
            Receipt::Rejected(_) => Feedback::OutputRejected,
        });
        true
    }

    pub(super) fn available(&self) -> bool {
        !self.pending() && self.snapshot.menu().is_some()
    }

    pub(super) fn live_device(&self) -> Option<DeviceChoice> {
        let selected = self.snapshot.selected?;
        (self.available()
            && self.snapshot.status != OutputStatus::Reselect
            && self.snapshot.contains(selected)
            && self.snapshot.menu()?.contains(selected))
        .then_some(selected)
    }

    pub(super) fn pcm(&self) -> bool {
        self.live_device().is_some()
            && self.snapshot.status == OutputStatus::Ready
            && self.snapshot.policy.passthrough == Passthrough::Off
            && self
                .snapshot
                .actual
                .is_some_and(|format| format.encoding == Encoding::Pcm)
    }

    pub(super) fn action(&self, item: Item) -> Option<Action> {
        let snapshot = &self.snapshot;
        if !self.available() {
            return None;
        }
        let mut policy = snapshot.policy;
        if let Item::Device(device) = item {
            if !snapshot.contains(device)
                || !snapshot.menu()?.contains(device)
                || self.live_device() == Some(device)
            {
                return None;
            }
            if self.live_device().is_none() {
                policy = OutputPolicy::default();
            }
            // A new device has not opted into the old receiver's bitstream.
            policy.passthrough = Passthrough::Off;
            return Some(Action::AudioOutput(OutputRequest { device, policy }));
        }

        let device = self.live_device()?;
        let mut effects = snapshot.effects;
        match item {
            Item::ResetOutput => policy = OutputPolicy::default(),
            Item::Pass(pass) if pass == Passthrough::Off || effects == AudioEffects::default() => {
                policy.passthrough = pass;
            }
            _ if !self.pcm() => return None,
            Item::Channel(layout) => policy.channels = layout,
            Item::Normalize => policy.downmix.normalize = !policy.downmix.normalize,
            Item::Lfe => policy.downmix.lfe = !policy.downmix.lfe,
            Item::Adjust(Level::Center, step) => {
                policy.downmix.center = step.apply(policy.downmix.center);
            }
            Item::Adjust(Level::Surround, step) => {
                policy.downmix.surround = step.apply(policy.downmix.surround);
            }
            Item::Adjust(Level::Gain, step) => effects.gain = step.apply(effects.gain),
            Item::Preset(preset) => effects.equalizer = preset,
            Item::ResetEffects => effects = AudioEffects::default(),
            _ => return None,
        }
        if effects != snapshot.effects {
            return Some(Action::AudioEffects { device, effects });
        }
        (policy != snapshot.policy).then_some(Action::AudioOutput(OutputRequest { device, policy }))
    }
}
