use super::devices::usable_driver;
use iris_core::audio_output::{
    Channels, Downmix, Encoding, OutputFormat, OutputPolicy, Passthrough,
};
use iris_mpv::{Format, Value};

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Route {
    pub(super) device: String,
    pub(super) policy: OutputPolicy,
}

impl Default for Route {
    fn default() -> Self {
        Self {
            device: "auto".into(),
            policy: OutputPolicy::default(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Field {
    Device,
    Channels,
    Normalize,
    Mix,
    Spdif,
    Driver,
    Layout,
    Rate,
    Format,
    Clock,
}

pub(super) const OPTIONS: [Field; 5] = [
    Field::Normalize,
    Field::Mix,
    Field::Channels,
    Field::Device,
    Field::Spdif,
];
pub(super) const ACTUAL: [Field; 4] = [Field::Driver, Field::Layout, Field::Rate, Field::Format];

impl Field {
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Device => "audio-device",
            Self::Channels => "audio-channels",
            Self::Normalize => "audio-normalize-downmix",
            Self::Mix => "audio-swresample-o",
            Self::Spdif => "audio-spdif",
            Self::Driver => "current-ao",
            Self::Layout => "audio-out-params/channels",
            Self::Rate => "audio-out-params/samplerate",
            Self::Format => "audio-out-params/format",
            Self::Clock => "audio-pts",
        }
    }

    pub(super) fn format(self) -> Format {
        match self {
            Self::Rate => Format::Int,
            Self::Clock => Format::Double,
            _ => Format::Str,
        }
    }
}

fn matrix(mix: Downmix) -> String {
    let mut parts = Vec::with_capacity(3);
    for (key, db) in [
        ("center_mix_level", mix.center),
        ("surround_mix_level", mix.surround),
    ] {
        if db.tenths() != 0 {
            let level =
                std::f64::consts::FRAC_1_SQRT_2 * 10_f64.powf(f64::from(db.tenths()) / 200.);
            parts.push(format!("{key}={level:.4}"));
        }
    }
    if mix.lfe {
        parts.push("lfe_mix_level=0.7071".into());
    }
    parts.join(",")
}

impl Route {
    pub(super) fn option(&self, field: Field) -> String {
        match field {
            Field::Device => self.device.clone(),
            Field::Channels => match self.policy.channels {
                Channels::AutoSafe => "auto-safe",
                Channels::Mono => "mono",
                Channels::Stereo => "stereo",
                Channels::Surround51 => "5.1",
                Channels::Surround71 => "7.1",
            }
            .into(),
            Field::Normalize => (if self.policy.downmix.normalize {
                "yes"
            } else {
                "no"
            })
            .into(),
            Field::Mix => matrix(self.policy.downmix),
            Field::Spdif => match self.policy.passthrough {
                Passthrough::Off => "",
                Passthrough::Ac3Dts => "ac3,dts",
                Passthrough::All => "ac3,eac3,dts,dts-hd,truehd",
            }
            .into(),
            _ => unreachable!("read-only audio observation"),
        }
    }

    pub(super) fn matches(&self, field: Field, value: &Value) -> bool {
        let Value::Str(actual) = value else {
            return false;
        };
        let expected = self.option(field);
        if field != Field::Mix || actual == &expected {
            return actual == &expected;
        }
        // libswresample's named options can be returned in a different order.
        if actual.len() != expected.len() {
            return false;
        }
        let (mut a, mut b): (Vec<_>, Vec<_>) =
            (actual.split(',').collect(), expected.split(',').collect());
        a.sort_unstable();
        b.sort_unstable();
        a == b
    }

    pub(super) fn accepts(&self, format: OutputFormat) -> bool {
        match format.encoding {
            Encoding::Pcm => {
                self.policy.channels == Channels::AutoSafe
                    || format.layout == Some(self.policy.channels)
            }
            Encoding::Ac3 | Encoding::Dts => self.policy.passthrough != Passthrough::Off,
            _ => self.policy.passthrough == Passthrough::All,
        }
    }
}

fn layout(text: &str) -> Option<(u8, Option<Channels>)> {
    Some(match text {
        "mono" | "1.0" => (1, Some(Channels::Mono)),
        "stereo" | "2.0" => (2, Some(Channels::Stereo)),
        "2.1" | "3.0" | "3.0(back)" => (3, None),
        "quad" | "quad(side)" | "4.0" | "3.1" => (4, None),
        "4.1" | "5.0" | "5.0(side)" => (5, None),
        "5.1" | "5.1(side)" => (6, Some(Channels::Surround51)),
        "6.0" | "6.0(front)" => (6, None),
        "6.1" | "6.1(back)" | "6.1(front)" | "7.0" => (7, None),
        "7.1" | "7.1(wide)" | "7.1(wide-side)" => (8, Some(Channels::Surround71)),
        "octagonal" => (8, None),
        _ => return None,
    })
}

fn encoding(text: &str) -> Option<Encoding> {
    match text {
        "u8" | "u8p" | "s16" | "s16p" | "s32" | "s32p" | "s64" | "s64p" | "float" | "floatp"
        | "double" | "doublep" => Some(Encoding::Pcm),
        "spdif-ac3" => Some(Encoding::Ac3),
        "spdif-dts" => Some(Encoding::Dts),
        "spdif-eac3" => Some(Encoding::Eac3),
        "spdif-dts-hd" | "spdif-dtshd" => Some(Encoding::DtsHd),
        "spdif-truehd" => Some(Encoding::TrueHd),
        _ => None,
    }
}

#[derive(Default)]
pub(super) struct Signal {
    device: Option<String>,
    driver: Option<String>,
    channels: Option<u8>,
    layout: Option<Channels>,
    sample_rate: Option<u32>,
    encoding: Option<Encoding>,
}

impl Signal {
    pub(super) fn update(&mut self, name: &str, value: &Value) {
        let text = match value {
            Value::Str(v) if v.len() <= 4096 => v.as_str(),
            _ => "",
        };
        match name {
            "audio-device" => self.device = (!text.is_empty()).then(|| text.to_owned()),
            "current-ao" => self.driver = usable_driver(text).then(|| text.to_owned()),
            "audio-out-params/channels" => match layout(text) {
                Some((ch, lay)) => (self.channels, self.layout) = (Some(ch), lay),
                None => (self.channels, self.layout) = (None, None),
            },
            "audio-out-params/format" => self.encoding = encoding(text),
            "audio-out-params/samplerate" => {
                self.sample_rate = match value {
                    Value::Int(n) if *n > 0 => u32::try_from(*n).ok(),
                    _ => None,
                };
            }
            _ => {}
        }
    }

    pub(super) fn driver_matches(&self, route: &Route) -> bool {
        self.device.as_deref() == Some(&route.device)
            && self.driver.as_deref().is_some_and(|driver| {
                route.device == "auto" || route.device.split('/').next() == Some(driver)
            })
    }

    pub(super) fn actual(&self, route: &Route) -> Option<OutputFormat> {
        self.driver_matches(route).then_some(OutputFormat {
            channels: self.channels?,
            layout: self.layout,
            sample_rate: self.sample_rate?,
            encoding: self.encoding?,
        })
    }
}
