//! Audio output choices for one live player. Native device IDs stay in media.
use std::{fmt, sync::Arc};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Channels {
    AutoSafe,
    Mono,
    #[default]
    Stereo,
    Surround51,
    Surround71,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Passthrough {
    #[default]
    Off,
    Ac3Dts,
    All,
}

/// Tenths of a dB. Invalid settings revert to the unmodified mix.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MixLevel(i8);

impl MixLevel {
    pub fn new(db: f64) -> Self {
        if db.is_finite() {
            Self((db.clamp(-12., 12.) * 10.).round() as i8)
        } else {
            Self::default()
        }
    }
    pub fn tenths(self) -> i8 {
        self.0
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Equalizer {
    #[default]
    Flat,
    Voice,
    BassBoost,
    Cinema,
    LateNight,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AudioEffects {
    pub equalizer: Equalizer,
    pub gain: MixLevel,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Downmix {
    pub normalize: bool,
    pub center: MixLevel,
    pub surround: MixLevel,
    pub lfe: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OutputPolicy {
    pub channels: Channels,
    pub passthrough: Passthrough,
    pub downmix: Downmix,
}

/// Index zero always means the backend's automatic device. Every choice,
/// including automatic, belongs to one revision of one player's menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DeviceChoice {
    pub revision: u64,
    pub index: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OutputRequest {
    pub device: DeviceChoice,
    pub policy: OutputPolicy,
}

#[derive(Clone, PartialEq, Eq)]
pub struct OutputDevice {
    pub choice: DeviceChoice,
    /// Device-local lookup only. Never a grant, log field, label or remote ID.
    pub fingerprint: Option<[u8; 32]>,
    /// Local menu text. Use the localized automatic label for index zero.
    pub label: String,
}

impl fmt::Debug for OutputDevice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OutputDevice")
            .field("choice", &self.choice)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OutputStatus {
    #[default]
    Waiting,
    Ready,
    PcmFallback,
    Applying,
    Restoring,
    Reselect,
}

/// A PCM observation is not evidence of bitstream passthrough, even if
/// passthrough has been enabled for other codecs in the current policy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Encoding {
    Pcm,
    Ac3,
    Dts,
    Eac3,
    DtsHd,
    TrueHd,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OutputFormat {
    pub channels: u8,
    /// A plain six-channel observation need not have a subwoofer.
    pub layout: Option<Channels>,
    pub sample_rate: u32,
    pub encoding: Encoding,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OutputSnapshot {
    pub devices: Arc<[OutputDevice]>,
    /// Last verified device and policy. A lost device has no valid choice.
    pub selected: Option<DeviceChoice>,
    pub policy: OutputPolicy,
    pub effects: AudioEffects,
    pub status: OutputStatus,
    pub actual: Option<OutputFormat>,
}

/// Playback state carries no device names or labels. Check this generation
/// at submission, then resolve the exact native ID again on the worker.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OutputMenu {
    revision: u64,
    count: u8,
}

impl OutputMenu {
    pub fn contains(self, choice: DeviceChoice) -> bool {
        choice.revision == self.revision && choice.index < self.count
    }
}

impl OutputSnapshot {
    pub fn menu(&self) -> Option<OutputMenu> {
        let ok = self.status == OutputStatus::Reselect
            || (matches!(self.status, OutputStatus::Ready | OutputStatus::PcmFallback)
                && self.actual.is_some());
        ok.then(|| {
            Some(OutputMenu {
                revision: self.devices.first()?.choice.revision,
                count: u8::try_from(self.devices.len()).ok()?,
            })
        })
        .flatten()
    }

    pub fn contains(&self, choice: DeviceChoice) -> bool {
        self.devices
            .get(usize::from(choice.index))
            .is_some_and(|d| d.choice == choice)
    }
}

#[cfg(test)]
mod tests;
