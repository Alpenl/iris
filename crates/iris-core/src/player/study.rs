//! Read-only media operations for user-initiated notes. Run off the UI thread.
use super::{Mpv, Session};
use anyhow::{Context, Result, ensure};
use iris_base::{fs_util, rt::CancelToken};
use iris_mpv::{EndReason, Event};
use std::{
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};

/// `MPV_ERROR_NOTHING_TO_PLAY`: not a single frame was decoded.
const NOTHING_TO_PLAY: i32 = -16;
const STUDY_AUDIO_RATE: u32 = 16_000;
const MAX_STUDY_START_SECS: f64 = 359_999.999;

fn bgra_to_rgba_owned(
    mut bgra: Vec<u8>,
    width: u32,
    height: u32,
    stride: usize,
) -> Result<Vec<u8>> {
    let row = (width as usize).checked_mul(4).context("invalid frame")?;
    let total = row.checked_mul(height as usize).context("invalid frame")?;
    ensure!(row > 0 && stride >= row && height > 0, "invalid frame");
    if stride == row {
        ensure!(bgra.len() >= total, "short frame");
        bgra.truncate(total);
        for pixel in bgra.as_chunks_mut::<4>().0 {
            pixel.swap(0, 2);
            pixel[3] = 255;
        }
        return Ok(bgra);
    }
    let mut rgba = Vec::with_capacity(total);
    for line in bgra.chunks(stride).take(height as usize) {
        let bytes = line.get(..row).context("short pixel row")?;
        for pixel in bytes.as_chunks::<4>().0 {
            rgba.extend_from_slice(&[pixel[2], pixel[1], pixel[0], 255]);
        }
    }
    ensure!(rgba.len() == total, "short frame");
    Ok(rgba)
}

pub struct FrameCapture(Arc<Mpv>);
pub struct VideoFrame {
    pub pts: f64,
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

impl Session {
    pub fn frame_capture(&self) -> FrameCapture {
        FrameCapture(self.mpv.clone())
    }
}

impl FrameCapture {
    /// libmpv can report video-pts unavailable on macOS. Pair the screenshot
    /// with the stable playback position, including after a paused frame step.
    /// Reject a frame transition rather than labelling an image with a guessed FPS.
    pub fn capture(self) -> Result<VideoFrame> {
        let mpv = self.0;
        ensure!(mpv.get_property_string("seeking")? == "no", "seeking");
        let before = mpv.get_property_f64("time-pos")?;
        let frame = mpv.screenshot_raw_video()?;
        let pts = mpv.get_property_f64("time-pos")?;
        ensure!(
            pts.is_finite()
                && pts >= 0.
                && pts == before
                && mpv.get_property_string("seeking")? == "no",
            "frame changed"
        );
        let rgba = bgra_to_rgba_owned(frame.bgra, frame.width, frame.height, frame.stride)?;
        Ok(VideoFrame {
            pts,
            width: frame.width,
            height: frame.height,
            rgba,
        })
    }
}

/// Re-decode the selected local audio stream without tapping speakers, microphone,
/// playback volume or speed. libmpv's PCM output uses a file, so the host owns a
/// private temporary file per bounded request, removed on all return paths.
///
/// Sample `n` always belongs to `start + n / 16000` seconds: a track that begins late,
/// skips or ends before the video is filled with silence. The result is only shorter
/// than `duration` where the file itself ends.
pub fn audio_segment(
    path: &Path,
    track: i64,
    start: f64,
    duration: f64,
    cancel: &CancelToken,
) -> Result<Vec<u8>> {
    ensure!(
        path.is_absolute()
            && path.is_file()
            && track > 0
            && start.is_finite()
            && (0.0..=MAX_STUDY_START_SECS).contains(&start)
            && duration.is_finite()
            && duration > 0.
            && duration <= 15.
            && !cancel.is_cancelled(),
        "invalid clip"
    );
    let source = path.to_str().context("invalid path")?;
    let output = tempfile::NamedTempFile::new()?;
    let mut player = Mpv::create()?;
    for (key, value) in [
        ("config", "no"),
        ("terminal", "no"),
        ("input-default-bindings", "no"),
        ("access-references", "no"),
        ("autoload-files", "no"),
        ("audio-file-auto", "no"),
        ("sub-auto", "no"),
        ("sid", "no"),
        ("vid", "no"),
        ("vo", "null"),
        ("demuxer-lavf-o", "protocol_whitelist=file"),
        ("idle", "yes"),
    ] {
        player.set_option(key, value)?;
    }
    // mpv writes frames back to back and drops their timestamps; put gaps back first.
    // The first pass fills gaps, the second trims or pads the front to `start`: one pass
    // doing both loses a gap that directly follows the trimmed frame.
    let first = (start * f64::from(STUDY_AUDIO_RATE)).round() as u64;
    player.set_option(
        "af",
        &format!("lavfi=[aresample={STUDY_AUDIO_RATE}:async=1:min_hard_comp=0.01,aresample=async=1:min_hard_comp=0.01:first_pts={first}]"),
    )?;
    super::backend::disable_optional_mpv_scripts(&mut player)?;
    super::backend::initialize_pcm_output(&mut player, output.path(), STUDY_AUDIO_RATE)?;
    let entry = player.loadfile_with_options(
        source,
        "replace",
        &[
            ("aid", &track.to_string()),
            ("start", &format!("{start:.6}")),
            ("length", &format!("{duration:.6}")),
        ],
    )?;
    let until = Instant::now() + Duration::from_secs(20);
    let mut selected = false;
    let mut left = 0.;
    let pcm_bytes = |seconds: f64| (seconds * f64::from(STUDY_AUDIO_RATE)).round() as usize * 2;
    let cap = pcm_bytes(duration);
    loop {
        ensure!(
            !cancel.is_cancelled() && Instant::now() < until,
            "audio decode cancelled or timed out"
        );
        ensure!(
            output.as_file().metadata()?.len() <= (cap + 8192) as u64,
            "unexpected audio length"
        );
        match super::backend::poll_pcm(&player, 0.035)? {
            Some(Event::FileLoaded) => {
                ensure!(
                    player.get_property_string("aid")? == track.to_string(),
                    "audio track mismatch"
                );
                // Unknown for a few raw streams; those are returned as decoded.
                left = player.get_property_f64("duration").unwrap_or(0.) - start;
                selected = true;
            }
            Some(Event::EndFile {
                reason,
                playlist_entry_id,
                error,
            }) => {
                // The file goes on, but the whole range lies in a gap of its audio.
                let silent = error == NOTHING_TO_PLAY && left > 0.;
                ensure!(
                    selected
                        && playlist_entry_id == entry
                        && (reason == EndReason::Eof && error >= 0 || silent),
                    "audio decode failed"
                );
                break;
            }
            Some(Event::Shutdown | Event::QueueOverflow) => anyhow::bail!("decoder unavailable"),
            _ => {}
        }
    }
    drop(player);
    let mut pcm =
        fs_util::read_regular_file_bounded(output.path(), cap + 8192)?.context("missing audio")?;
    let length = pcm_bytes(left.clamp(0., duration));
    pcm.resize(pcm.len().max(length).min(cap), 0);
    ensure!(
        !cancel.is_cancelled() && !pcm.is_empty() && pcm.len().is_multiple_of(2),
        "empty audio"
    );
    Ok(pcm)
}

#[cfg(test)]
#[test]
fn study_audio_selects_and_limits_pcm() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("tone.wav");
    let mut data = b"RIFF".to_vec();
    data.extend_from_slice(&64036u32.to_le_bytes());
    data.extend_from_slice(b"WAVEfmt \x10\0\0\0\x01\0\x01\0");
    data.extend_from_slice(&16000u32.to_le_bytes());
    data.extend_from_slice(&32000u32.to_le_bytes());
    data.extend_from_slice(b"\x02\0\x10\0data");
    data.extend_from_slice(&64000u32.to_le_bytes());
    for i in 0..32000 {
        data.extend_from_slice(&(if i < 16000 { 0i16 } else { 1200 }).to_le_bytes());
    }
    std::fs::write(&path, data)?;
    let token = CancelToken::default();
    let pcm = audio_segment(&path, 1, 1., 0.5, &token)?;
    assert_eq!(pcm.len(), 16000);
    assert!(pcm.contains(&176));
    assert!(audio_segment(&path, 2, 1., 0.5, &token).is_err());
    token.cancel();
    assert!(audio_segment(&path, 1, 0., 1., &token).is_err());
    Ok(())
}

/// Sound at 0–0.1 s, 2–3 s and 4–5 s of an 8 s file, in a container with timestamps
/// (FLV, 11025 Hz mono PCM).
#[cfg(test)]
#[test]
fn audio_with_gaps_stays_on_the_timeline() -> Result<()> {
    let mut flv = b"FLV\x01\x04\0\0\0\x09\0\0\0\0".to_vec();
    let mut meta = b"\x02\0\x0aonMetaData\x08\0\0\0\x01\0\x08duration\0".to_vec();
    meta.extend_from_slice(&8_f64.to_be_bytes());
    meta.extend_from_slice(b"\0\0\x09");
    let size = meta.len() as u32;
    flv.push(18);
    flv.extend_from_slice(&size.to_be_bytes()[1..]);
    flv.extend_from_slice(&[0; 7]);
    flv.extend_from_slice(&meta);
    flv.extend_from_slice(&(size + 11).to_be_bytes());
    for ms in [0..100_u32, 2000..3000, 4000..5000]
        .into_iter()
        .flat_map(|sound| sound.step_by(100))
    {
        let samples = (ms + 100) * 11025 / 1000 - ms * 11025 / 1000;
        let size = 1 + samples * 2;
        flv.push(8);
        flv.extend_from_slice(&size.to_be_bytes()[1..]);
        flv.extend_from_slice(&ms.to_be_bytes()[1..]);
        flv.extend_from_slice(&[0, 0, 0, 0, 0x36]);
        for i in 0..samples {
            let level = if i / 20 % 2 == 0 { 8000_i16 } else { -8000 };
            flv.extend_from_slice(&level.to_le_bytes());
        }
        flv.extend_from_slice(&(size + 11).to_be_bytes());
    }
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("gaps.flv");
    std::fs::write(&path, flv)?;
    for (start, duration) in [
        (0., 1.5),
        (1.5, 1.),
        (2.5, 2.),
        (3.2, 0.5),
        (0., 4.8),
        (4.5, 3.),
        (6., 1.),
    ] {
        let pcm = audio_segment(&path, 1, start, duration, &CancelToken::default())?;
        assert_eq!(pcm.len(), (duration * 32000.) as usize, "{start}");
        for (at, tenth) in pcm.chunks(3200).enumerate() {
            let ms = (start * 1000.) as usize + at * 100 + 50;
            // Edges may be a few milliseconds off.
            let loud = tenth[640..2560]
                .as_chunks::<2>()
                .0
                .iter()
                .any(|s| i16::from_le_bytes(*s).unsigned_abs() > 4000);
            assert_eq!(loud, ms < 100 || matches!(ms / 1000, 2 | 4), "{start} {ms}");
        }
    }
    let silent = audio_segment(&path, 1, 5.5, 1.001, &CancelToken::default())?;
    assert_eq!(silent.len(), 16_016 * 2);
    assert!(silent.iter().all(|&byte| byte == 0));

    // Only the end of the file makes a result shorter.
    let last = audio_segment(&path, 1, 7., 5., &CancelToken::default())?;
    assert_eq!(last.len(), 32000);

    // Out-of-range huge `start` timestamps are rejected upfront before spawning mpv.
    for bad_start in [360_000.0, 1e20, f64::INFINITY, -0.1, f64::NAN] {
        assert!(audio_segment(&path, 1, bad_start, 1.0, &CancelToken::default()).is_err());
    }

    // In-place tight-stride BGRA->RGBA swizzle reuses the input Vec allocation cleanly.
    let tight = vec![10, 20, 30, 0, 40, 50, 60, 128];
    let ptr = tight.as_ptr();
    let swizzled = bgra_to_rgba_owned(tight, 2, 1, 8)?;
    assert_eq!(swizzled.as_ptr(), ptr);
    assert_eq!(swizzled, vec![30, 20, 10, 255, 60, 50, 40, 255]);
    Ok(())
}
