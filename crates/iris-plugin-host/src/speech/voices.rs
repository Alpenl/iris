//! Tells the people in a recording apart by the sound of their voices, on this machine only.
//! One small network turns a stretch of speech into a direction; stretches of the same
//! person point the same way.
use super::minutes::MAX_PEOPLE;
use crate::github::remote::download_verified_bytes;
use anyhow::{Context, Result, ensure};
use iris_base::{fs_util, rt::CancelToken};
use std::{f32::consts::PI, path::PathBuf, sync::Arc};
use tract_onnx::prelude::*;

/// 3D-Speaker CAM++ for Mandarin and English, Apache-2.0, by Alibaba DAMO Academy.
const MODEL: &str = "3dspeaker_speech_campplus_sv_zh-cn_16k-common.onnx";
const MODEL_FROM: &str =
    "https://github.com/k2-fsa/sherpa-onnx/releases/download/speaker-recongition-models";
const MODEL_SHA256: &str = "e6af4d4c444f3dab01d991bb9b7d5af98eb979e329f6c8880a19d5553561ed25";

fn model() -> Option<PathBuf> {
    Some(fs_util::data_dir()?.join("models").join(MODEL))
}
pub fn installed() -> bool {
    model().is_some_and(|file| file.is_file())
}
/// Fetch the network the user asked for. Nothing is stored unless every byte is right.
pub fn install() -> Result<()> {
    let file = model().context("no data directory")?;
    let url = format!("{MODEL_FROM}/{MODEL}");
    let data = download_verified_bytes(&url, MODEL_SHA256, false, &CancelToken::default())
        .map_err(anyhow::Error::msg)?;
    fs_util::create_parent(&file)?;
    fs_util::atomic_write_private(&file, &data)?;
    Ok(())
}

/// Mel bands per frame and frames per window, 10 ms each.
const BANDS: usize = 80;
const WINDOW: usize = 150;
const STEP: usize = 160;
const FRAME: usize = 400;
/// Bytes of 16-bit PCM in one step.
const STEP_BYTES: usize = STEP * 2;
/// Quieter stretches than this many frames do not end a phrase.
const PAUSE: usize = 20;
/// A phrase below the first length says nothing about who speaks, one below the second is
/// not enough to hear a change or a new person by.
const HEARD: usize = 30;
const SURE: usize = 60;
/// How alike the voices of two turns by one person are at least. Different people stayed
/// below 0.5 in test recordings, one person above 0.6.
const SAME: f32 = 0.56;
/// The same for one window against the turn so far, which varies more.
const SAME_WINDOW: f32 = 0.5;

type Plan = Arc<SimplePlan<TypedFact, Box<dyn TypedOp>, TypedModel>>;

pub struct Voices {
    plan: Plan,
    people: Vec<Vec<f32>>,
}

/// The next stretch of a recording with one person speaking.
pub struct Turn {
    /// How much of the audio it takes, always whole samples.
    pub bytes: usize,
    voice: Vec<f32>,
    frames: usize,
}

impl Voices {
    /// `people` are already in the record, so new ones are numbered after them.
    pub fn open(people: usize) -> Result<Self> {
        let plan = tract_onnx::onnx()
            .model_for_path(model().context("no data directory")?)?
            .with_input_fact(0, f32::fact([1, WINDOW, BANDS]).into())?
            .into_optimized()?
            .into_runnable()?;
        Ok(Self {
            plan: Arc::new(plan),
            people: vec![vec![]; people],
        })
    }

    /// Take a line whose speaker is known, so the same person is recognised further on.
    pub fn learn(&mut self, person: usize, pcm: &[u8]) -> Result<()> {
        let sound = Sound::new(pcm);
        for window in sound.windows(sound.levels.len()) {
            let voice = self.listen(&sound, window.clone())?;
            sum(&mut self.people[person], &voice, window.len());
        }
        Ok(())
    }

    /// Cut `pcm` before another person starts, or where `split` would without one.
    pub fn turn(&self, pcm: &[u8]) -> Result<Turn> {
        let whole = super::split(pcm);
        let sound = Sound::new(pcm);
        let mut turn = Turn {
            bytes: whole,
            voice: vec![],
            frames: 0,
        };
        for window in sound.windows(whole / STEP_BYTES) {
            let voice = self.listen(&sound, window.clone())?;
            let sure = window.len() >= SURE;
            if sure && turn.frames >= SURE && alike(&turn.voice, &voice) < SAME_WINDOW {
                turn.bytes = sound.gap(window) * STEP_BYTES;
                break;
            }
            sum(&mut turn.voice, &voice, window.len());
            turn.frames += window.len();
        }
        Ok(turn)
    }

    /// Who speaks in a turn. Someone not heard before gets the next number.
    pub fn who(&mut self, turn: &Turn) -> Option<usize> {
        let known = self.closest(&turn.voice);
        let person = match known {
            Some((person, alike)) if alike >= SAME => person,
            _ if turn.frames >= WINDOW && self.people.len() < MAX_PEOPLE => {
                self.people.push(vec![]);
                self.people.len() - 1
            }
            _ => return None,
        };
        sum(&mut self.people[person], &turn.voice, 1);
        Some(person)
    }

    fn closest(&self, voice: &[f32]) -> Option<(usize, f32)> {
        self.people
            .iter()
            .enumerate()
            .map(|(person, known)| (person, alike(known, voice)))
            .max_by(|a, b| a.1.total_cmp(&b.1))
    }

    fn listen(&self, sound: &Sound, window: std::ops::Range<usize>) -> Result<Vec<f32>> {
        let frames = &sound.frames[window];
        let mut mean = [0.; BANDS];
        for frame in frames {
            for (mean, x) in mean.iter_mut().zip(frame) {
                *mean += x / frames.len() as f32;
            }
        }
        let input = tract_ndarray::Array3::from_shape_fn((1, WINDOW, BANDS), |(_, t, band)| {
            frames[t % frames.len()][band] - mean[band]
        });
        let output = self.plan.run(tvec!(Tensor::from(input).into()))?;
        let voice = output.first().context("no voice")?.as_slice::<f32>()?;
        ensure!(voice.iter().all(|x| x.is_finite()), "invalid voice");
        let size = voice.iter().map(|x| x * x).sum::<f32>().sqrt().max(1e-9);
        Ok(voice.iter().map(|x| x / size).collect())
    }
}

fn sum(total: &mut Vec<f32>, voice: &[f32], weight: usize) {
    total.resize(voice.len(), 0.);
    for (total, x) in total.iter_mut().zip(voice) {
        *total += x * weight as f32;
    }
}

/// The cosine between two directions, or nothing alike when one was never heard.
fn alike(a: &[f32], b: &[f32]) -> f32 {
    let dot = |a: &[f32], b: &[f32]| a.iter().zip(b).map(|(a, b)| a * b).sum::<f32>();
    let size = (dot(a, a) * dot(b, b)).sqrt();
    if size > 0. { dot(a, b) / size } else { -1. }
}

/// Mel levels the way the network was trained on them, and how loud each frame is.
struct Sound {
    frames: Vec<[f32; BANDS]>,
    levels: Vec<f32>,
}

impl Sound {
    fn new(pcm: &[u8]) -> Self {
        let samples: Vec<f32> = (pcm.as_chunks::<2>().0.iter())
            .map(|&s| f32::from(i16::from_le_bytes(s)))
            .collect();
        let mel = |hz: f32| 1127. * (1. + hz / 700.).ln();
        let low = mel(20.);
        let width = (mel(8000.) - low) / (BANDS + 1) as f32;
        let shape: Vec<f32> = (0..FRAME)
            .map(|i| (0.5 - 0.5 * (2. * PI * i as f32 / (FRAME - 1) as f32).cos()).powf(0.85))
            .collect();
        let bands: Vec<f32> = (0..256)
            .map(|k| (mel(k as f32 * 31.25) - low) / width)
            .collect();
        let (mut frames, mut levels) = (vec![], vec![]);
        for part in samples.windows(FRAME).step_by(STEP) {
            let mean = part.iter().sum::<f32>() / FRAME as f32;
            let power = part.iter().map(|x| (x - mean).powi(2)).sum::<f32>() / FRAME as f32;
            levels.push(10. * power.max(1.).log10());
            let (mut re, mut im) = ([0.; 512], [0.; 512]);
            for i in 0..FRAME {
                let before = part[i.saturating_sub(1)] - mean;
                re[i] = (part[i] - mean - 0.97 * before) * shape[i];
            }
            fft(&mut re, &mut im);
            let mut frame = [0.; BANDS];
            for (k, &at) in bands.iter().enumerate().filter(|(_, at)| **at > 0.) {
                let (band, part) = (at as usize, at.fract());
                let power = re[k] * re[k] + im[k] * im[k];
                if (1..=BANDS).contains(&band) {
                    frame[band - 1] += power * (1. - part);
                }
                if band < BANDS {
                    frame[band] += power * part;
                }
            }
            frames.push(frame.map(|x| x.max(f32::EPSILON).ln()));
        }
        Self { frames, levels }
    }

    /// Stretches of speech of up to one window, in order, that begin before `end`.
    fn windows(&self, end: usize) -> Vec<std::ops::Range<usize>> {
        let mut sorted = self.levels.clone();
        sorted.sort_by(f32::total_cmp);
        let Some(&high) = sorted.get(sorted.len() * 9 / 10) else {
            return vec![];
        };
        let low = sorted[sorted.len() / 20];
        let quiet = low + (high - low) * 0.35;
        let mut phrases: Vec<std::ops::Range<usize>> = vec![];
        for (i, _) in self.levels.iter().enumerate().filter(|(_, l)| **l > quiet) {
            match phrases.last_mut() {
                Some(last) if i - last.end < PAUSE => last.end = i + 1,
                _ => phrases.push(i..i + 1),
            }
        }
        let mut windows = vec![];
        for phrase in phrases.iter().filter(|p| p.len() >= HEARD) {
            let spare = phrase.len().saturating_sub(WINDOW);
            let steps = spare.div_ceil(WINDOW / 2);
            windows.extend((0..=steps).map(|i| {
                let start = phrase.start + spare * i / steps.max(1);
                start..(start + WINDOW).min(phrase.end)
            }));
        }
        windows.retain(|window| window.start < end);
        windows
    }

    /// The quietest moment around the start of a window in which someone else speaks.
    fn gap(&self, window: std::ops::Range<usize>) -> usize {
        const AROUND: usize = 5;
        let middle = window.start + window.len() / 2;
        (window.start.saturating_sub(PAUSE)..middle)
            .min_by(|&a, &b| {
                let level = |at: usize| {
                    let near = at.saturating_sub(AROUND)..(at + AROUND).min(self.levels.len());
                    self.levels[near].iter().sum::<f32>()
                };
                level(a).total_cmp(&level(b))
            })
            .unwrap_or(window.start)
    }
}

fn fft(re: &mut [f32; 512], im: &mut [f32; 512]) {
    let n = re.len();
    for i in 0..n {
        let j = i.reverse_bits() >> (usize::BITS - n.trailing_zeros());
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }
    let mut half = 1;
    while half < n {
        for k in 0..half {
            let (sin, cos) = (-PI * k as f32 / half as f32).sin_cos();
            for a in (k..n).step_by(half * 2) {
                let b = a + half;
                let (x, y) = (re[b] * cos - im[b] * sin, re[b] * sin + im[b] * cos);
                (re[b], im[b]) = (re[a] - x, im[a] - y);
                re[a] += x;
                im[a] += y;
            }
        }
        half *= 2;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(out: &mut Vec<u8>, hz: f32, loud: f32, frames: usize) {
        for i in 0..frames * STEP {
            let x = (2. * PI * hz * i as f32 / 16_000.).sin() * loud;
            out.extend((x as i16).to_le_bytes());
        }
    }

    #[test]
    fn a_tone_lands_in_its_band() {
        let mut pcm = vec![];
        tone(&mut pcm, 1000., 8000., 20);
        let sound = Sound::new(&pcm);
        assert_eq!(sound.frames.len(), sound.levels.len());
        let loudest = |frame: &[f32; BANDS]| {
            (0..BANDS)
                .max_by(|&a, &b| frame[a].total_cmp(&frame[b]))
                .unwrap()
        };
        // 1000 Hz is 1000 mel, between the edges at 32 and 2840 mel.
        assert!(sound.frames.iter().all(|f| (26..=28).contains(&loudest(f))));
    }

    #[test]
    fn windows_cover_speech_and_leave_pauses_out() {
        let mut pcm = vec![];
        for (loud, frames) in [(10., 50), (8000., 200), (10., 60), (8000., 20), (10., 70)] {
            tone(&mut pcm, 300., loud, frames);
        }
        let sound = Sound::new(&pcm);
        let windows = sound.windows(sound.levels.len());
        assert_eq!(
            windows.len(),
            2,
            "the short sound says too little: {windows:?}"
        );
        assert!(windows[0].start.abs_diff(50) <= 3 && windows[1].end.abs_diff(250) <= 3);
        assert!(windows.iter().all(|w| w.len() == WINDOW));
        assert_eq!(sound.windows(windows[1].start).len(), 1);
        assert!((250..310).contains(&sound.gap(310..330)));
    }

    #[test]
    fn silence_has_no_speaker_and_voices_compare_by_direction() {
        let sound = Sound::new(&vec![0; 32_000]);
        assert!(sound.windows(100).is_empty() && Sound::new(&[]).windows(1).is_empty());
        assert!((alike(&[2., 0.], &[5., 0.]) - 1.).abs() < 1e-6);
        assert!(alike(&[2., 0.], &[0., 1.]).abs() < 1e-6);
        assert!(alike(&[], &[0., 1.]) < 0., "never heard");
    }
}
