//! Decoder parameters and demand-driven audio analysis. Only the post-EQ summary
//! leaves libmpv. The event pump overwrites one frame instead of queuing samples.

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use iris_mpv::{Format, Mpv, Value};
use serde::Deserialize;

use super::{Command, Session};
use crate::settings::{AudioEqPreset, MAX_AUDIO_GAIN_DB, MIN_AUDIO_GAIN_DB};

/// Selected decoder parameters. Format is the decoder's sample format, not the
/// original bit depth or the audio output device format. Bitrate is in bits/s.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
pub struct AudioParameters {
    #[serde(skip)]
    pub codec: Option<String>,
    /// Source bit depth is only known for codecs specifying their sample width.
    #[serde(skip)]
    pub bit_depth: Option<u8>,
    #[serde(rename = "samplerate")]
    pub sample_rate: Option<u32>,
    pub channels: Option<String>,
    #[serde(rename = "channel-count")]
    pub channel_count: Option<u8>,
    pub format: Option<String>,
    #[serde(skip)]
    pub bitrate: Option<u64>,
}

pub(super) fn read_parameters(mpv: &Mpv) -> Option<AudioParameters> {
    let raw = mpv.get_property_string("audio-params").ok()?;
    let mut params: AudioParameters = serde_json::from_str(&raw).ok()?;
    params.codec = mpv
        .get_property_string("audio-codec-name")
        .ok()
        .filter(|s| !s.is_empty());
    params.bit_depth = pcm_bit_depth(params.codec.as_deref());
    params.bitrate = mpv
        .get_property_string("audio-bitrate")
        .ok()
        .and_then(|v| v.parse().ok())
        .filter(|v| *v > 0);
    Some(params)
}

fn pcm_bit_depth(codec: Option<&str>) -> Option<u8> {
    // Exact PCM codec identifiers describe the encoded samples. The decoder
    // may output wider samples, e.g. signed 32-bit for packed 24-bit input.
    Some(match codec? {
        "pcm_u8" | "pcm_s8" => 8,
        "pcm_s16le" | "pcm_s16be" | "pcm_u16le" | "pcm_u16be" => 16,
        "pcm_s24le" | "pcm_s24be" | "pcm_u24le" | "pcm_u24be" => 24,
        "pcm_s32le" | "pcm_s32be" | "pcm_u32le" | "pcm_u32be" | "pcm_f32le" | "pcm_f32be" => 32,
        "pcm_f64le" | "pcm_f64be" | "pcm_s64le" | "pcm_s64be" => 64,
        _ => return None,
    })
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum AudioAnalysisMode {
    #[default]
    Off,
    Levels,
    Spectrum,
}

/// The outer limits are DC and half the decoder sample rate.
pub const SPECTRUM_EDGES_HZ: [u32; 5] = [120, 300, 750, 1800, 4200];

/// Digital silence is reported at the display floor, missing data as no frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AudioLevel {
    pub rms_db: f32,
    pub peak_db: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AudioAnalysisFrame {
    pub levels: Vec<AudioLevel>,
    pub bands_db: Option<[f32; 6]>,
}

pub(super) const OBSERVER_BASE: u64 = 1 << 63;
const SAMPLE_INTERVAL: Duration = Duration::from_millis(80);
const STATS: &str =
    "astats=metadata=1:reset=1:measure_overall=none:measure_perchannel=Peak_level+RMS_level";

/// Use a fixed graph and only layouts whose original channels can be extracted
/// verbatim. No media or plugin string is interpolated into the graph.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct AnalysisFilter {
    observer: u64,
    channels: u8,
    spectrum: bool,
    format: &'static str,
}

impl AudioParameters {
    /// A spectrum view cannot consume levels alone. Check each visible view
    /// before selecting the window's highest requested mode.
    pub fn supports_analysis(&self, mode: AudioAnalysisMode) -> bool {
        self.analysis_input(mode).is_some()
    }

    fn analysis_input(&self, mode: AudioAnalysisMode) -> Option<(u8, &'static str)> {
        let channels = self.channel_count.filter(|n| (1..=8).contains(n))?;
        let format = match self.format.as_deref()? {
            "floatp" => "fltp",
            "float" => "flt",
            "doublep" => "dblp",
            "double" => "dbl",
            "s16p" => "s16p",
            "s16" => "s16",
            "s32p" => "s32p",
            "s32" => "s32",
            _ => return None,
        };
        let supported = match mode {
            AudioAnalysisMode::Off => false,
            AudioAnalysisMode::Levels => true,
            AudioAnalysisMode::Spectrum => {
                self.sample_rate.is_some_and(|rate| rate >= 12000)
                    && matches!(
                        (channels, self.channels.as_deref()),
                        (1, Some("mono")) | (2, Some("stereo"))
                    )
            }
        };
        supported.then_some((channels, format))
    }
}

impl AnalysisFilter {
    fn select(mode: AudioAnalysisMode, params: &AudioParameters, observer: u64) -> Option<Self> {
        let (channels, format) = params.analysis_input(mode)?;
        Some(Self {
            observer,
            channels,
            spectrum: mode == AudioAnalysisMode::Spectrum,
            format,
        })
    }

    fn label(self) -> String {
        format!("iris_meter_{}", self.observer)
    }

    fn graph(self) -> String {
        if !self.spectrum {
            return STATS.into();
        }
        let (layout, pan) = if self.channels == 1 {
            ("mono", "mono|c0=c0")
        } else {
            ("stereo", "stereo|c0=c0|c1=c1")
        };
        let precision = if matches!(self.format, "s32p" | "s32" | "dblp" | "dbl") {
            "dblp"
        } else {
            "fltp"
        };
        let [a, b, c, d, e] = SPECTRUM_EDGES_HZ;
        // First channels are the untouched program. Analyze all six crossover
        // outputs in the same frame and discard them before the device chain.
        format!(
            "aformat=sample_fmts={precision}:channel_layouts={layout},asplit=2[orig][analysis];[analysis]acrossover=split={a} {b} {c} {d} {e}:order=4th[a][b][c][d][e][f];[orig][a][b][c][d][e][f]amerge=inputs=7,{STATS},pan={pan},aformat=sample_fmts={}",
            self.format
        )
    }

    fn parse(self, raw: &str) -> Option<AudioAnalysisFrame> {
        let values: HashMap<&str, &str> = serde_json::from_str(raw).ok()?;
        let read = |channel, name| {
            let key = format!("lavfi.astats.{channel}.{name}");
            let db = values.get(key.as_str())?.parse::<f32>().ok()?;
            if db.is_nan() || db == f32::INFINITY {
                return None;
            }
            Some(db.max(-120.))
        };
        let levels = (1..=self.channels)
            .map(|i| {
                Some(AudioLevel {
                    rms_db: read(i, "RMS_level")?,
                    peak_db: read(i, "Peak_level")?,
                })
            })
            .collect::<Option<Vec<_>>>()?;
        let bands_db = if self.spectrum {
            let mut bands = [0.; 6];
            for (index, band) in bands.iter_mut().enumerate() {
                // Average channel powers, preserving energy for anti-phase stereo.
                let mut power = 0.;
                for channel in 1..=self.channels {
                    let rms = read((index as u8 + 1) * self.channels + channel, "RMS_level")?;
                    power += 10_f32.powf(rms / 10.);
                }
                *band = 10. * (power / f32::from(self.channels)).log10();
                if !band.is_finite() {
                    return None;
                }
            }
            Some(bands)
        } else {
            None
        };
        Some(AudioAnalysisFrame { levels, bands_db })
    }
}

pub(super) fn filter_chain(
    preset: AudioEqPreset,
    gain_db: f64,
    analysis: Option<AnalysisFilter>,
) -> Cow<'static, str> {
    let eq = preset.mpv_af();
    let gain = (gain_db.is_finite() && gain_db.abs() >= 0.05)
        .then(|| gain_db.clamp(MIN_AUDIO_GAIN_DB, MAX_AUDIO_GAIN_DB))
        .map(|db| format!("lavfi=[volume={db:.1}dB]"));
    if gain.is_none() && analysis.is_none() {
        return Cow::Borrowed(eq);
    }
    let mut parts: Vec<String> = Vec::with_capacity(3);
    if !eq.is_empty() {
        parts.push(eq.to_owned());
    }
    if let Some(gain) = gain {
        parts.push(gain);
    }
    if let Some(filter) = analysis {
        parts.push(format!("@{}:lavfi=[{}]", filter.label(), filter.graph()));
    }
    Cow::Owned(parts.join(","))
}

#[derive(Default)]
struct Latest {
    filter: Option<AnalysisFilter>,
    frame: Option<AudioAnalysisFrame>,
    pending: Option<String>,
    updated: Option<Instant>,
    #[cfg(test)]
    published: u64,
}

impl Latest {
    fn clear(&mut self) {
        self.pending = None;
        self.frame = None;
        self.updated = None;
    }

    // Constant signals (including silence) may produce just one notification.
    // Keep only the newest raw summary until the event pump can publish it.
    fn flush(&mut self, now: Instant) -> Option<Instant> {
        let raw = self.pending.as_deref()?;
        if let Some(due) = self.updated.map(|last| last + SAMPLE_INTERVAL)
            && now < due
        {
            return Some(due);
        }
        self.frame = self.filter?.parse(raw);
        self.pending = None;
        #[cfg(test)]
        if self.frame.is_some() {
            self.published += 1;
        }
        // An initial {} must not delay the first measurement.
        self.updated = self.frame.as_ref().map(|_| now);
        None
    }
}

#[derive(Default)]
pub(super) struct AnalysisSlot(Mutex<Latest>);

impl AnalysisSlot {
    fn lock(&self) -> MutexGuard<'_, Latest> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn select(&self, filter: Option<AnalysisFilter>) {
        *self.lock() = Latest {
            filter,
            ..Default::default()
        };
    }

    pub(super) fn invalidate(&self) {
        self.lock().clear();
    }

    pub(super) fn publish(&self, observer: u64, value: Value, now: Instant) -> Option<Instant> {
        let mut state = self.lock();
        if state.filter.is_some_and(|f| f.observer == observer) {
            match value {
                Value::Str(raw) if raw.len() <= 8192 => state.pending = Some(raw),
                _ => state.clear(),
            }
        }
        state.flush(now)
    }

    pub(super) fn flush(&self, now: Instant) -> Option<Instant> {
        self.lock().flush(now)
    }
}

impl Session {
    /// Call with the highest demand among this window's authorized visible views.
    pub fn set_audio_analysis_mode(&mut self, mode: AudioAnalysisMode) {
        self.analysis_mode = mode;
        self.refresh_audio_analysis();
    }

    fn analysis_playing(&self) -> bool {
        let state = self.state();
        self.is_loaded() && !state.paused && !state.buffering && !state.ended
    }

    pub fn audio_analysis_frame(&self) -> Option<AudioAnalysisFrame> {
        if !self.analysis_playing() {
            return None;
        }
        self.event_pump.audio.0.try_lock().ok()?.frame.clone()
    }

    pub(super) fn refresh_audio_analysis(&mut self) {
        let old = self.machine.audio_filter;
        let next = if self.analysis_playing() {
            AnalysisFilter::select(
                self.analysis_mode,
                &self.state().audio_parameters,
                old.map_or(self.next_analysis_id, |f| f.observer),
            )
        } else {
            None
        };
        if next == old {
            return;
        }
        self.event_pump.audio.select(None);
        if let Some(filter) = old {
            let _ = self.mpv.unobserve_property(filter.observer);
        }
        self.machine.audio_filter = next.and_then(|mut filter| {
            filter.observer = self.next_analysis_id;
            self.next_analysis_id = self.next_analysis_id.checked_add(1)?;
            let property = format!("af-metadata/{}", filter.label());
            self.mpv
                .observe_property(filter.observer, &property, Format::Str)
                .ok()?;
            Some(filter)
        });
        self.event_pump.audio.select(self.machine.audio_filter);
        if self
            .execute(Command::SetAudioEqPreset(self.state().audio_eq_preset))
            .is_err()
        {
            self.set_audio_analysis_mode(AudioAnalysisMode::Off);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unavailable_decoder_is_not_an_empty_format_observation() {
        let session = Session::new_headless(true).unwrap();
        assert!(read_parameters(&session.mpv).is_none());
    }

    fn decoder() -> AudioParameters {
        AudioParameters {
            sample_rate: Some(48_000),
            channels: Some("mono".into()),
            channel_count: Some(1),
            format: Some("floatp".into()),
            ..AudioParameters::default()
        }
    }

    #[test]
    fn sample_format_does_not_claim_an_unknown_source_depth() {
        assert_eq!(decoder().bit_depth, None);
        assert_eq!(pcm_bit_depth(Some("aac")), None);
        assert_eq!(pcm_bit_depth(Some("floatp")), None);
        assert_eq!(pcm_bit_depth(Some("flac")), None);
        assert_eq!(pcm_bit_depth(Some("pcm_s24le")), Some(24));
    }

    #[test]
    fn metadata_is_scoped_and_silence_is_not_missing_data() {
        let filter =
            AnalysisFilter::select(AudioAnalysisMode::Levels, &decoder(), OBSERVER_BASE).unwrap();
        let slot = AnalysisSlot::default();
        let data = Value::Str(
            r#"{"lavfi.astats.1.RMS_level":"-inf","lavfi.astats.1.Peak_level":"-inf"}"#.into(),
        );
        slot.select(Some(filter));
        let now = Instant::now();
        slot.publish(OBSERVER_BASE + 1, data.clone(), now);
        slot.publish(OBSERVER_BASE, Value::Str("{}".into()), now);
        assert!(slot.lock().updated.is_none());
        assert!(slot.lock().frame.is_none());
        slot.publish(OBSERVER_BASE, data.clone(), now);
        assert_eq!(
            slot.lock().frame.as_ref().unwrap().levels,
            vec![AudioLevel {
                rms_db: -120.,
                peak_db: -120.
            }]
        );
        slot.invalidate();
        assert!(slot.lock().frame.is_none());
        slot.publish(OBSERVER_BASE, data.clone(), now);
        assert!(slot.lock().frame.is_some());
        slot.publish(OBSERVER_BASE, Value::None, now);
        assert!(slot.lock().frame.is_none());
        slot.select(None);
        slot.publish(OBSERVER_BASE, data.clone(), now);
        assert!(slot.lock().frame.is_none());
        assert!(
            filter
                .parse(r#"{"lavfi.astats.1.Peak_level":"NaN"}"#)
                .is_none()
        );
    }

    #[test]
    fn final_silence_is_published_once_without_another_notification() {
        let slot = AnalysisSlot::default();
        let filter = AnalysisFilter::select(AudioAnalysisMode::Levels, &decoder(), OBSERVER_BASE);
        let now = Instant::now();
        let due = now + SAMPLE_INTERVAL;
        let sample = |db: &str| {
            Value::Str(format!(
                r#"{{"lavfi.astats.1.RMS_level":"{db}","lavfi.astats.1.Peak_level":"{db}"}}"#
            ))
        };
        let start = || {
            slot.select(filter);
            assert_eq!(slot.publish(OBSERVER_BASE, sample("-20"), now), None);
            assert_eq!(slot.publish(OBSERVER_BASE, sample("-36"), now), Some(due));
            assert_eq!(slot.publish(OBSERVER_BASE, sample("-inf"), now), Some(due));
        };
        start();
        assert_eq!(
            slot.publish(OBSERVER_BASE + 1, sample("-10"), now),
            Some(due)
        );
        assert_eq!(slot.flush(due - Duration::from_nanos(1)), Some(due));
        let rms = || slot.lock().frame.as_ref().unwrap().levels[0].rms_db;
        assert_eq!(rms(), -20.);
        assert_eq!(slot.flush(due), None);
        assert_eq!(rms(), -120.);
        assert_eq!(slot.flush(due + SAMPLE_INTERVAL), None);
        assert_eq!(slot.lock().published, 2);

        start();
        slot.invalidate();
        assert_eq!(slot.flush(due), None);
        assert!(slot.lock().frame.is_none());
        start();
        slot.select(None);
        assert_eq!(slot.flush(due), None);
        assert!(slot.lock().frame.is_none());
    }

    #[test]
    fn analysis_restores_eq_and_skips_unsupported_layouts() {
        let mode = AudioAnalysisMode::Spectrum;
        let mut params = decoder();
        let filter = AnalysisFilter::select(mode, &params, OBSERVER_BASE).unwrap();
        assert!(filter.spectrum);
        for preset in AudioEqPreset::ALL {
            let chain = filter_chain(preset, 0.0, Some(filter));
            assert!(chain.starts_with(preset.mpv_af()));
            assert!(chain.contains("acrossover"));
            assert_eq!(filter_chain(preset, 0.0, None), preset.mpv_af());
        }
        assert_eq!(filter_chain(AudioEqPreset::Flat, 0.0, None), "");
        assert_eq!(filter_chain(AudioEqPreset::Flat, f64::NAN, None), "");
        assert_eq!(
            filter_chain(AudioEqPreset::Flat, 3.5, None),
            "lavfi=[volume=3.5dB]"
        );
        assert_eq!(
            filter_chain(AudioEqPreset::Flat, -25.0, None),
            "lavfi=[volume=-12.0dB]"
        );
        let combined = filter_chain(AudioEqPreset::Voice, 4.0, Some(filter));
        assert!(combined.starts_with(AudioEqPreset::Voice.mpv_af()));
        assert!(combined.contains(",lavfi=[volume=4.0dB],@iris_meter_"));
        for (channels, layout, rate) in [(2, "stereo", 8000), (6, "5.1", 48000)] {
            params.channel_count = Some(channels);
            params.channels = Some(layout.into());
            params.sample_rate = Some(rate);
            assert!(!params.supports_analysis(mode));
            assert!(AnalysisFilter::select(mode, &params, OBSERVER_BASE).is_none());
            assert!(params.supports_analysis(AudioAnalysisMode::Levels));
            assert!(
                AnalysisFilter::select(AudioAnalysisMode::Levels, &params, OBSERVER_BASE).is_some()
            );
        }
        params.format = Some("spdif-ac3".into());
        assert!(!params.supports_analysis(AudioAnalysisMode::Levels));
    }

    #[test]
    #[ignore = "requires the repository's reference.mp4 440 Hz test fixture"]
    fn headless_audio_analysis_probe() {
        use std::path::PathBuf;
        use std::thread;
        let file = PathBuf::from(std::env::var_os("IRIS_AUDIO_PROBE_FIXTURE").expect("fixture"));
        let mut session = Session::new_headless(false).unwrap();
        let mut events = session.events().unwrap();
        session
            .open(super::super::prepare(&file, None).unwrap(), 0.)
            .unwrap();
        let mut drain = |session: &mut Session, duration: Duration| {
            let end = Instant::now() + duration;
            let mut received = 0;
            while Instant::now() < end {
                while let Ok(update) = events.try_recv() {
                    received += 1;
                    session.apply_update(&update);
                }
                thread::sleep(Duration::from_millis(4));
            }
            received
        };
        let mode = AudioAnalysisMode::Spectrum;
        // A cold Windows decoder can take more than 500 ms to open. Start the
        // fixed measurement windows only once the track and its metadata arrive.
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline
            && (!session.is_loaded()
                || session.state().audio_parameters.sample_rate.is_none()
                || session.state().audio_parameters.codec.is_none())
        {
            drain(&mut session, Duration::from_millis(10));
        }
        assert!(session.is_loaded());
        assert_eq!(session.state().audio_parameters.sample_rate, Some(48000));
        assert_eq!(
            session.state().audio_parameters.codec.as_deref(),
            Some("aac")
        );
        assert_eq!(session.state().audio_parameters.bit_depth, None);
        assert!(session.audio_analysis_frame().is_none());
        for selected in [
            AudioAnalysisMode::Off,
            AudioAnalysisMode::Levels,
            mode,
            AudioAnalysisMode::Off,
        ] {
            eprintln!("starting {selected:?}");
            session.set_audio_analysis_mode(selected);
            let events = drain(&mut session, Duration::from_millis(700));
            let frame = session.audio_analysis_frame();
            let published = session.event_pump.audio.lock().published;
            eprintln!(
                "mode {selected:?}, {published} samples, {events} ordinary events, time {:.3}, parameters {:?}, frame {frame:?}",
                session.state().time_pos,
                session.state().audio_parameters
            );
            if selected == AudioAnalysisMode::Off {
                assert!(frame.is_none());
                assert_eq!(published, 0);
                continue;
            }
            assert!(published > 0);
            let frame = frame.expect("analysis result");
            let level = frame.levels[0];
            assert!((-23.0..=-19.).contains(&level.rms_db));
            assert!((-21.0..=-16.).contains(&level.peak_db));
            if selected == mode {
                let bands = frame.bands_db.unwrap();
                assert_eq!(
                    bands
                        .iter()
                        .enumerate()
                        .max_by(|a, b| a.1.total_cmp(b.1))
                        .unwrap()
                        .0,
                    2
                );
            } else {
                assert!(frame.bands_db.is_none());
            }
        }
        session.set_audio_analysis_mode(mode);
        session
            .execute(Command::SetAudioEqPreset(AudioEqPreset::Voice))
            .unwrap();
        drain(&mut session, Duration::from_millis(450));
        assert!(session.audio_analysis_frame().unwrap().bands_db.is_some());
        session.execute(Command::SetPaused(true)).unwrap();
        drain(&mut session, Duration::from_millis(200));
        assert!(session.audio_analysis_frame().is_none());
        assert!(session.machine.audio_filter.is_none());
        assert_eq!(session.state().audio_eq_preset, AudioEqPreset::Voice);
        let af = session.mpv.get_property_string("af").unwrap();
        assert!(
            af.contains("highpass") && !af.contains("iris_meter_"),
            "{af}"
        );
        session.execute(Command::SetPaused(false)).unwrap();
        drain(&mut session, Duration::from_millis(240));
        assert!(session.audio_analysis_frame().is_some());
        session.execute(Command::SelectAudio(None)).unwrap();
        drain(&mut session, Duration::from_millis(240));
        assert!(session.audio_analysis_frame().is_none());
        assert!(session.state().audio_parameters.codec.is_none());
        session.execute(Command::SelectAudio(Some(1))).unwrap();
        drain(&mut session, Duration::from_millis(240));
        assert!(session.audio_analysis_frame().is_none());
        assert_eq!(session.analysis_mode, AudioAnalysisMode::Off);
        session.set_audio_analysis_mode(mode);
        drain(&mut session, Duration::from_millis(220));
        assert!(session.audio_analysis_frame().is_some());
        session.stop().unwrap();
        assert!(session.state().audio_parameters.codec.is_none());
        session.shutdown();
    }
}
