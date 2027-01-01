//! Requested channels and codecs are options. Only a verified observation
//! supplies the actual format shown in this dialog.
use super::model::{Feedback, Item, Level, Model, Page, Step};
use crate::ui::kit::Appearance;
use iris_app::audio_output::{
    AudioEffects, Channels, Encoding, Equalizer, OutputDevice, OutputFormat, OutputPolicy,
    OutputStatus, Passthrough,
};

pub(super) enum Row {
    Status(String),
    Note(String),
    Buttons(Vec<Item>),
}

pub(super) fn device_label(device: &OutputDevice, a: Appearance) -> String {
    let index = device.choice.index;
    if index == 0 {
        a.label("自动选择", "Automatic").into()
    } else if device.label.is_empty() {
        format!("{} {index}", a.label("音频设备", "Audio device"))
    } else {
        device.label.clone()
    }
}

pub(super) fn device_name(device: &OutputDevice, a: Appearance) -> String {
    let label = device_label(device, a);
    if device.choice.index == 0 || device.label.is_empty() {
        label
    } else {
        format!("{} · {label}", device.choice.index)
    }
}

fn channel_name(value: Channels, a: Appearance) -> &'static str {
    match value {
        Channels::AutoSafe => a.label("自动", "Auto"),
        Channels::Mono => a.label("单声道", "Mono"),
        Channels::Stereo => a.label("双声道", "Stereo"),
        Channels::Surround51 => "5.1",
        Channels::Surround71 => "7.1",
    }
}

fn describe_format(format: OutputFormat, fallback: bool, a: Appearance) -> String {
    let (zh, en) = match format.encoding {
        Encoding::Pcm if fallback => ("直通未生效，当前为 PCM", "Passthrough inactive. Using PCM"),
        Encoding::Pcm => ("PCM", "PCM"),
        Encoding::Ac3 => ("AC-3 直通", "AC-3 passthrough"),
        Encoding::Dts => ("DTS 直通", "DTS passthrough"),
        Encoding::Eac3 => ("E-AC-3 直通", "E-AC-3 passthrough"),
        Encoding::DtsHd => ("DTS-HD 直通", "DTS-HD passthrough"),
        Encoding::TrueHd => ("TrueHD 直通", "TrueHD passthrough"),
    };
    let ch_word = a.label("声道", "channels");
    let channels = if format.encoding != Encoding::Pcm {
        format!(
            "{} {} {ch_word}",
            a.label("载体", "Carrier"),
            format.channels
        )
    } else if let Some(layout) = format.layout {
        channel_name(layout, a).to_owned()
    } else {
        format!("{} {ch_word}", format.channels)
    };
    format!(
        "{} · {channels} · {} Hz",
        a.label(zh, en),
        format.sample_rate
    )
}

impl Model {
    pub(super) fn status(&self, a: Appearance) -> String {
        let s = &self.snapshot;
        let msg = |zh, en| a.label(zh, en).to_owned();
        let mut text = match s.status {
            OutputStatus::Restoring => msg("正在恢复先前设置", "Restoring previous settings"),
            _ if self.pending() || s.status == OutputStatus::Applying => {
                msg("正在确认输出设置", "Checking output settings")
            }
            _ if s.devices.is_empty() => msg(
                "尚未检测到可用音轨或输出设备",
                "No audio track or output device detected",
            ),
            OutputStatus::Reselect => match s.actual {
                None => msg(
                    "输出已失效，请重新选择设备",
                    "Output lost. Choose a device again.",
                ),
                Some(f) => format!(
                    "{}\n{}",
                    describe_format(f, false, a),
                    a.label(
                        "当前格式与设置不符，请重新选择设备",
                        "Format mismatch. Choose a device again."
                    )
                ),
            },
            _ if self.live_device().is_none() => msg(
                "尚未确认音频输出，请检查音轨和设备",
                "Output unconfirmed. Check the audio track and device.",
            ),
            _ => match s.actual {
                Some(f) => describe_format(f, s.status == OutputStatus::PcmFallback, a),
                None => return msg("尚未确认音频输出", "Output unconfirmed"),
            },
        };
        if let Some(fb) = self.feedback {
            let (zh, en) = match fb {
                Feedback::NotQueued => (
                    "设置未提交，请稍后重试",
                    "Could not send this change. Try again shortly.",
                ),
                Feedback::Confirmed => ("设置已确认", "Settings confirmed"),
                Feedback::Changed => (
                    "输出状态已变化，请检查当前设置",
                    "Output changed. Check the current settings.",
                ),
                Feedback::EffectsRejected => (
                    "未能应用音效，请检查音轨或滤镜",
                    "Could not apply effects. Check the track or audio filters.",
                ),
                Feedback::OutputRejected => (
                    "未能更改输出，请检查设备或换用双声道",
                    "Could not change output. Check the device or try stereo.",
                ),
            };
            text.push('\n');
            text.push_str(a.label(zh, en));
        }
        text
    }

    pub(super) fn rows(&self, page: Page, a: Appearance) -> Vec<Row> {
        use Row::{Buttons, Note, Status};
        let note = |rows: &mut Vec<Row>, zh, en| rows.push(Note(a.label(zh, en).into()));
        let mut rows = vec![
            Buttons(vec![
                Item::Page(Page::Devices),
                Item::Page(Page::Channels),
                Item::Page(Page::Effects),
                Item::Close,
            ]),
            Status(self.status(a)),
        ];
        if !self.available() {
            return rows;
        }
        let s = &self.snapshot;
        if page == Page::Devices {
            if self.live_device().is_none() {
                note(
                    &mut rows,
                    "重新连接将使用双声道 PCM 和默认下混。",
                    "Reconnecting uses stereo PCM and default downmix settings.",
                );
            } else if s.devices.len() > 1 {
                note(
                    &mut rows,
                    "切换设备会关闭直通，并沿用本片的声道与下混设置。",
                    "Switching devices disables passthrough and keeps channel and downmix settings.",
                );
            }
            if s.devices.len() == 1 {
                note(
                    &mut rows,
                    "未列出独立设备，仅可使用自动选择。",
                    "No individual devices listed. Only automatic selection is available.",
                );
            }
            rows.extend(
                s.devices
                    .iter()
                    .map(|d| Buttons(vec![Item::Device(d.choice)])),
            );
        } else if self.live_device().is_some() {
            if page == Page::Channels {
                self.channel_rows(&mut rows, a);
            } else if self.pcm() {
                note(&mut rows, "均衡器", "Equalizer");
                rows.push(Buttons(vec![
                    Item::Preset(Equalizer::Flat),
                    Item::Preset(Equalizer::Voice),
                    Item::Preset(Equalizer::BassBoost),
                ]));
                rows.push(Buttons(vec![
                    Item::Preset(Equalizer::Cinema),
                    Item::Preset(Equalizer::LateNight),
                ]));
                self.level_rows(&mut rows, Level::Gain, a);
                note(
                    &mut rows,
                    "正增益可能引起削波。建议先降低播放音量。",
                    "Positive gain may clip. Lower the playback volume first.",
                );
                if s.effects != AudioEffects::default() {
                    rows.push(Buttons(vec![Item::ResetEffects]));
                }
            } else {
                note(
                    &mut rows,
                    "请先在“声道”中关闭直通，再调整增益或均衡器。",
                    "Turn off passthrough in Channels before changing gain or EQ.",
                );
            }
        }
        rows
    }

    fn channel_rows(&self, rows: &mut Vec<Row>, a: Appearance) {
        use Channels::{AutoSafe, Mono, Stereo, Surround51, Surround71};
        use Row::{Buttons, Note};
        let note = |rows: &mut Vec<Row>, zh, en| rows.push(Note(a.label(zh, en).into()));
        let s = &self.snapshot;
        if self.pcm() {
            note(rows, "PCM 输出声道", "PCM output channels");
            rows.push(Buttons(vec![
                Item::Channel(AutoSafe),
                Item::Channel(Mono),
                Item::Channel(Stereo),
            ]));
            rows.push(Buttons(vec![
                Item::Channel(Surround51),
                Item::Channel(Surround71),
            ]));
        }
        if s.effects == AudioEffects::default() {
            note(
                rows,
                "直通仅适用于支持对应格式的接收设备。",
                "Enable passthrough only on a compatible receiver.",
            );
            rows.push(Buttons(vec![
                Item::Pass(Passthrough::Off),
                Item::Pass(Passthrough::Ac3Dts),
                Item::Pass(Passthrough::All),
            ]));
            note(
                rows,
                "扩展格式另含 E-AC-3、DTS-HD 和 TrueHD。",
                "Extended adds E-AC-3, DTS-HD and TrueHD.",
            );
        } else {
            note(
                rows,
                "如需直通，请先在“音效”中重置增益和均衡。",
                "Reset gain and EQ in Effects before enabling passthrough.",
            );
        }
        if self.pcm() {
            note(
                rows,
                "下混仅在需要减少声道时生效。",
                "Downmix settings apply when reducing the channel count.",
            );
            rows.push(Buttons(vec![Item::Normalize, Item::Lfe]));
            self.level_rows(rows, Level::Center, a);
            self.level_rows(rows, Level::Surround, a);
        }
        if s.policy != OutputPolicy::default() {
            rows.push(Buttons(vec![Item::ResetOutput]));
        }
    }

    fn readout(&self, level: Level, a: Appearance) -> String {
        let mix = self.snapshot.policy.downmix;
        let (name, value) = match level {
            Level::Center => (a.label("中置混合", "Center mix"), mix.center),
            Level::Surround => (a.label("环绕混合", "Surround mix"), mix.surround),
            Level::Gain => (
                a.label("音频增益", "Audio gain"),
                self.snapshot.effects.gain,
            ),
        };
        format!("{name} {:+.1} dB", f64::from(value.tenths()) / 10.)
    }

    fn level_rows(&self, rows: &mut Vec<Row>, level: Level, a: Appearance) {
        rows.push(Row::Note(self.readout(level, a)));
        rows.push(Row::Buttons(
            [Step::Less, Step::Zero, Step::More]
                .into_iter()
                .map(|step| Item::Adjust(level, step))
                .filter(|item| self.action(*item).is_some())
                .collect(),
        ));
    }

    pub(super) fn selected(&self, page: Page, item: Item) -> Option<bool> {
        let policy = self.snapshot.policy;
        Some(match item {
            Item::Page(target) => target == page,
            Item::Device(device) => self.live_device() == Some(device),
            Item::Channel(channels) => policy.channels == channels,
            Item::Pass(pass) => policy.passthrough == pass,
            Item::Normalize => policy.downmix.normalize,
            Item::Lfe => policy.downmix.lfe,
            Item::Preset(eq) => self.snapshot.effects.equalizer == eq,
            _ => return None,
        })
    }

    pub(super) fn caption(&self, item: Item, a: Appearance) -> String {
        let (zh, en) = match item {
            Item::Page(Page::Devices) => ("设备", "Devices"),
            Item::Page(Page::Channels) => ("声道", "Channels"),
            Item::Page(Page::Effects) => ("音效", "Effects"),
            Item::Close => ("关闭", "Close"),
            Item::Device(device) => {
                return self
                    .snapshot
                    .devices
                    .get(usize::from(device.index))
                    .filter(|d| d.choice == device)
                    .map_or_else(
                        || a.label("设备不可用", "Device unavailable").into(),
                        |d| device_name(d, a),
                    );
            }
            Item::Channel(channels) => return channel_name(channels, a).into(),
            Item::Pass(Passthrough::Off) => ("关闭直通", "Off"),
            Item::Pass(Passthrough::Ac3Dts) => ("AC-3 / DTS", "AC-3 / DTS"),
            Item::Pass(Passthrough::All) => ("扩展格式", "Extended"),
            Item::Normalize => ("下混归一化", "Normalize"),
            Item::Lfe => ("混入低频 LFE", "Mix LFE"),
            Item::Adjust(_, Step::Less) => ("−0.5 dB", "−0.5 dB"),
            Item::Adjust(_, Step::Zero) => ("归零", "Reset"),
            Item::Adjust(_, Step::More) => ("+0.5 dB", "+0.5 dB"),
            Item::Preset(Equalizer::Flat) => ("平直", "Flat"),
            Item::Preset(Equalizer::Voice) => ("人声", "Voice"),
            Item::Preset(Equalizer::BassBoost) => ("低音增强", "Bass boost"),
            Item::Preset(Equalizer::Cinema) => ("影院", "Cinema"),
            Item::Preset(Equalizer::LateNight) => ("深夜", "Late night"),
            Item::ResetEffects => ("重置增益与均衡", "Reset gain and EQ"),
            Item::ResetOutput => (
                "恢复双声道 PCM 与默认下混",
                "Restore stereo PCM and default downmix",
            ),
        };
        a.label(zh, en).to_owned()
    }

    pub(super) fn accessible(&self, item: Item, caption: &str, a: Appearance) -> String {
        let prefix = match item {
            Item::Adjust(level, _) => return format!("{} · {caption}", self.readout(level, a)),
            Item::Channel(_) => a.label("输出声道", "Output channels"),
            Item::Preset(_) => a.label("均衡器", "Equalizer"),
            Item::Device(_) => a.label("音频输出设备", "Output device"),
            Item::Pass(Passthrough::Off) => {
                return a.label("关闭直通", "Disable passthrough").into();
            }
            Item::Pass(Passthrough::All) => {
                return a
                    .label(
                        "直通 AC-3、DTS、E-AC-3、DTS-HD 和 TrueHD",
                        "Pass through AC-3, DTS, E-AC-3, DTS-HD and TrueHD",
                    )
                    .into();
            }
            Item::Pass(Passthrough::Ac3Dts) => {
                return a
                    .label("直通 AC-3 和 DTS", "Pass through AC-3 and DTS")
                    .into();
            }
            _ => return caption.to_owned(),
        };
        format!("{prefix} · {caption}")
    }
}
