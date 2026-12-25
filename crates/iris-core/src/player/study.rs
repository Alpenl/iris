//! Read-only media operations for user-initiated notes. Run off the UI thread.
use super::{Mpv, Session};
use anyhow::{Context, Result, ensure};
use iris_base::{fs_util, rt::CancelToken};
use iris_mpv::{ERROR_NOTHING_TO_PLAY, EndReason, Event};
use std::{
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};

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
        let row = frame.width as usize * 4;
        ensure!(
            row > 0 && frame.stride >= row && frame.height > 0,
            "invalid frame"
        );
        let mut rgba = Vec::with_capacity(row * frame.height as usize);
        for line in frame.bgra.chunks(frame.stride).take(frame.height as usize) {
            let bytes = line.get(..row).context("short pixel row")?;
            for pixel in bytes.as_chunks::<4>().0 {
                rgba.extend_from_slice(&[pixel[2], pixel[1], pixel[0], 255]);
            }
        }
        ensure!(rgba.len() == row * frame.height as usize, "short frame");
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
            && start >= 0.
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
        ("ao", "pcm"),
        ("ao-pcm-waveheader", "no"),
        (
            "ao-pcm-file",
            output.path().to_str().context("invalid temp path")?,
        ),
        ("audio-format", "s16"),
        ("audio-channels", "mono"),
        ("audio-samplerate", "16000"),
        ("demuxer-lavf-o", "protocol_whitelist=file"),
        ("idle", "yes"),
    ] {
        player.set_option(key, value)?;
    }
    super::backend::disable_optional_mpv_scripts(&mut player)?;
    player.initialize()?;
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
    let cap = (duration * 16000.).round() as usize * 2;
    loop {
        ensure!(
            !cancel.is_cancelled() && Instant::now() < until,
            "audio decode cancelled or timed out"
        );
        ensure!(
            output.as_file().metadata()?.len() <= (cap + 8192) as u64,
            "unexpected audio length"
        );
        match player.wait_event(0.035) {
            Some(Event::FileLoaded) => {
                ensure!(
                    player.get_property_string("aid")? == track.to_string(),
                    "audio track mismatch"
                );
                selected = true;
            }
            Some(Event::EndFile {
                reason,
                playlist_entry_id,
                error,
            }) => {
                // The video can outlast its audio. With video disabled, libmpv
                // reports an empty seeked range as NOTHING_TO_PLAY after loading
                // the selected audio stream.
                let empty_range =
                    start > 0. && reason == EndReason::Error && error == ERROR_NOTHING_TO_PLAY;
                ensure!(
                    selected
                        && playlist_entry_id == entry
                        && ((reason == EndReason::Eof && error >= 0) || empty_range),
                    "audio decode failed ({reason:?}, {error}, selected={selected})"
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
    pcm.truncate(cap);
    ensure!(
        !cancel.is_cancelled() && pcm.len().is_multiple_of(2),
        "invalid decoded audio"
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
    assert!((15000..=16000).contains(&pcm.len()), "{}", pcm.len());
    assert!(pcm.contains(&176));
    assert!(audio_segment(&path, 1, 2.5, 0.5, &token)?.is_empty());
    token.cancel();
    assert!(audio_segment(&path, 1, 0., 1., &token).is_err());
    Ok(())
}
