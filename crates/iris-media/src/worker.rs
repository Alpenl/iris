use super::{Error, Shared, Update, renderer::Renderer};
use iris_core::{AudioTrack, Command, LoadId, State};
use iris_mpv::{EndReason, Event, Format, Mpv, RenderHandle, Value};
use std::{
    path::Path,
    sync::{Arc, atomic::Ordering, mpsc::Receiver},
    thread,
    time::{Duration, Instant},
};

#[cfg(all(test, target_os = "macos"))]
mod macos_test;
mod still;
mod transport;
use transport::Receipts;

fn open(volume: u8) -> iris_mpv::Result<Mpv> {
    let mut client = Mpv::create()?;
    for (name, value) in [
        ("config", "no"),
        ("terminal", "no"),
        ("input-default-bindings", "no"),
        ("resume-playback", "no"),
        ("save-position-on-quit", "no"),
        ("autoload-files", "no"),
        ("cover-art-auto", "no"),
        ("sub-auto", "no"),
        ("audio-file-auto", "no"),
        ("access-references", "no"),
        ("demuxer-lavf-o", "protocol_whitelist=file"),
        ("idle", "yes"),
        ("keep-open", "yes"),
        ("hwdec", "no"),
        ("vo", "libmpv"),
        // Both render paths disable BLOCK_FOR_TARGET_TIME. Let the player
        // schedule the frame at its timestamp instead of waking us early.
        ("video-timing-offset", "0"),
        ("volume-max", "100"),
    ] {
        client.set_option(name, value)?;
    }
    // The locked SDK omits scripting at compile time. System builds may
    // provide it, in which case both switches must be disabled explicitly.
    for name in ["load-scripts", "ytdl"] {
        if let Err(error) = client.set_option(name, "no")
            && !error.is_unknown_option()
        {
            return Err(error);
        }
    }
    client.set_option("volume", &volume.to_string())?;
    // Unit tests must advance audio without requiring a sound device or
    // selecting the developer's speakers. Integration builds retain system AO.
    #[cfg(test)]
    client.set_option("ao", "null")?;
    client.initialize()?;
    client.bind_event_thread()?;
    for (i, (name, format)) in [
        ("pause", Format::Flag),
        ("time-pos", Format::Double),
        ("current-tracks/video/image", Format::Flag),
        ("duration", Format::Double),
        ("volume", Format::Double),
        ("eof-reached", Format::Flag),
        ("dwidth", Format::Int),
        ("dheight", Format::Int),
        ("vid", Format::Str),
        ("aid", Format::Str),
        ("track-list", Format::AudioTracks),
        ("speed", Format::Double),
        ("seeking", Format::Flag),
        ("current-ao", Format::Str),
        ("audio-params/samplerate", Format::Int),
    ]
    .into_iter()
    .enumerate()
    {
        client.observe_property(i as u64 + 1, name, format)?;
    }
    Ok(client)
}

#[derive(Default)]
struct Observed {
    state: State,
    width: i64,
    height: i64,
    loaded: bool,
    has_frame: bool,
    no_video: bool,
    image: bool,
    aid: Option<u32>,
    tracks: Vec<u32>,
    audio_output: bool,
    audio_samples: bool,
    seeking: bool,
    #[cfg(test)]
    probe: tests::Signals,
}

impl Observed {
    fn can_step_frames(&self) -> bool {
        self.has_frame && !self.no_video && !self.image
    }

    fn ready(&self) -> bool {
        self.loaded
            && (self.has_frame
                || (self.no_video && self.aid.is_some() && self.audio_samples && self.audio_output))
    }

    fn check_wait(
        &self,
        visible: bool,
        since: &mut Option<Instant>,
        now: Instant,
    ) -> Result<(), Error> {
        // A transient audio route change after hours of playback must not
        // inherit the initial open deadline. Hidden video needs no first draw.
        if self.ready() || (self.loaded && !self.no_video && !visible) {
            *since = None;
        } else if now.duration_since(*since.get_or_insert(now)) >= Duration::from_secs(15) {
            return Err(if !self.loaded {
                Error::Open
            } else if self.no_video {
                Error::Audio
            } else {
                Error::Render
            });
        }
        Ok(())
    }

    fn next_audio(&self) -> Option<u32> {
        let track = self.state.audio?;
        if track.count < 2 {
            return None;
        }
        self.tracks.get(track.ordinal % track.count).copied()
    }

    fn refresh_audio(&mut self) {
        self.state.audio = self
            .tracks
            .iter()
            .position(|&id| Some(id) == self.aid)
            .map(|index| AudioTrack {
                ordinal: index + 1,
                count: self.tracks.len(),
            });
    }

    fn property(&mut self, name: &str, value: Value) {
        match (name, value) {
            ("pause", Value::Flag(v)) => self.state.paused = v,
            ("eof-reached", Value::Flag(v)) => self.state.ended = v,
            ("volume", Value::Double(v)) if v.is_finite() => {
                self.state.volume = v.round().clamp(0., 100.) as u8
            }
            ("time-pos", Value::Double(v)) => {
                if let Ok(time) = Duration::try_from_secs_f64(v) {
                    self.state.position = time;
                }
            }
            ("duration", Value::Double(v)) => {
                self.state.duration = Duration::try_from_secs_f64(v).ok()
            }
            ("duration", Value::None) => self.state.duration = None,
            ("dwidth", Value::Int(v)) => self.width = v,
            ("dheight", Value::Int(v)) => self.height = v,
            ("vid", Value::Str(v)) => self.no_video = v == "no",
            ("current-tracks/video/image", value) => {
                self.image = matches!(value, Value::Flag(true))
            }
            ("current-ao", value) => {
                self.audio_output = matches!(value, Value::Str(v) if !v.is_empty())
            }
            ("audio-params/samplerate", value) => {
                self.audio_samples = matches!(value, Value::Int(v) if v>0)
            }
            ("seeking", value) => self.seeking = !matches!(value, Value::Flag(false)),
            ("aid", value) => {
                self.aid = match value {
                    Value::Str(v) => v.parse::<u32>().ok().filter(|&n| n > 0),
                    _ => None,
                };
                self.refresh_audio();
            }
            ("track-list", value) => {
                self.tracks = match value {
                    Value::AudioTracks(ids) => ids,
                    _ => Vec::new(),
                };
                self.refresh_audio();
            }
            ("speed", Value::Double(v)) if v.is_finite() && v > 0. => {
                self.state.speed_percent = (v * 100.).round() as u16;
            }
            _ => {}
        }
    }

    fn size(&self, (max_w, max_h): (u32, u32)) -> Option<(u32, u32)> {
        if !self.loaded || self.width <= 0 || self.height <= 0 {
            return None;
        }
        // Bound presentation cost independently of decoded size and aspect.
        let (w, h) = (self.width as f64, self.height as f64);
        let scale = 1.0_f64.min(f64::from(max_w) / w).min(f64::from(max_h) / h);
        Some((
            (w * scale).round().max(1.) as u32,
            (h * scale).round().max(1.) as u32,
        ))
    }

    fn event(&mut self, event: Event) -> Result<(), Error> {
        #[cfg(test)]
        self.probe.observe(&event);
        match event {
            Event::PropertyChange { name, value, .. } => self.property(&name, value),
            Event::FileLoaded => self.loaded = true,
            Event::EndFile {
                reason: EndReason::Eof,
                ..
            } => self.state.ended = true,
            Event::EndFile { .. } => return Err(Error::Open),
            Event::CommandReply { id: 1, error } if error < 0 => return Err(Error::Open),
            Event::Shutdown | Event::QueueOverflow => return Err(Error::Decoder),
            _ => {}
        }
        Ok(())
    }
}

pub(super) fn run(
    id: LoadId,
    file: &Path,
    volume: u8,
    shared: &Shared,
    commands: Receiver<Command>,
    notify: &impl Fn(),
) -> Result<(), Error> {
    if shared.stop.is_cancelled() {
        return Ok(());
    }
    if let Some(image) = still::load(file, &shared.stop)? {
        drop(commands);
        return image.present(id, file, volume, shared, notify);
    }
    if shared.stop.is_cancelled() {
        return Ok(());
    }
    let path = file.to_str().ok_or(Error::Open)?;
    let client = Arc::new(open(volume).map_err(|_| Error::Decoder)?);
    pump(id, path, volume, shared, commands, |_| notify(), client)
}

fn pump(
    id: LoadId,
    path: &str,
    volume: u8,
    shared: &Shared,
    commands: Receiver<Command>,
    mut notify: impl FnMut(&Observed),
    client: Arc<Mpv>,
) -> Result<(), Error> {
    if shared.stop.is_cancelled() {
        return Ok(());
    }
    // Drop order matters: detach the renderer and its callback before the client.
    let mut renderer = Renderer::new(RenderHandle::new(Arc::clone(&client)), shared.output)?;
    let limit = renderer.limit();
    if shared.stop.is_cancelled() {
        return Ok(());
    }
    renderer.load(&client, path)?;
    let mut waiting = Some(Instant::now());
    let mut current = Observed::default();
    current.state.volume = volume;
    let mut receipts = Receipts::default();
    let mut was_visible = false;
    while !shared.stop.is_cancelled() {
        let before = (current.ready(), current.state);
        let old_size = current.size(limit);
        let mut rejected = None;
        while let Some(event) = client.wait_event(0.0) {
            if shared.stop.is_cancelled() {
                return Ok(());
            }
            rejected = receipts
                .observe(&client, &mut current, &event)?
                .or(rejected);
            current.event(event)?;
        }
        if rejected.is_none() {
            rejected = receipts.dispatch(&client, &current, &commands)?;
        }
        let visible = shared.visible.load(Ordering::Relaxed);
        let size = current.size(limit);
        let frame = renderer.present(
            size.filter(|_| visible),
            !was_visible || size != old_size,
            Instant::now(),
        )?;
        current.has_frame |= frame.is_some();
        current.state.can_step_frames = current.can_step_frames();
        current.check_wait(visible, &mut waiting, Instant::now())?;
        was_visible = visible;
        if current.ready()
            && (frame.is_some() || rejected.is_some() || before != (true, current.state))
        {
            shared.publish(Ok(Update {
                id,
                state: current.state,
                frame,
                rejected,
            }));
            notify(&current);
        }
        // Both callbacks and the command sender unpark this one worker.
        // Retain an opening deadline even when no event arrives.
        if rejected.is_none() {
            // A paused image can become writable without another media event.
            // Don't delay a concurrent audio reconfiguration waiting for it.
            let idle = receipts.idle_wait();
            thread::park_timeout(if renderer.pending() {
                idle.min(Duration::from_millis(16))
            } else {
                idle
            });
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    // Read the entire filter map. Some system libmpv builds cannot look
    // up individual fields before filter initialization.
    const FILTER: &str = "af-metadata/marker";

    #[derive(Default)]
    pub(super) struct Signals {
        peak: Option<f64>,
        seeking: bool,
        completed: usize,
    }

    impl Signals {
        pub(super) fn observe(&mut self, event: &Event) {
            match event {
                Event::Seek => {
                    self.seeking = true;
                    self.peak = None;
                }
                Event::PlaybackRestart if self.seeking => {
                    self.completed += 1;
                    self.seeking = false;
                }
                Event::PropertyChange { name, value, .. } if name == FILTER => {
                    self.peak = decoded_peak(value);
                }
                _ => {}
            }
        }
    }

    fn decoded_peak(value: &Value) -> Option<f64> {
        let Value::Str(json) = value else { return None };
        let tags: serde_json::Value = serde_json::from_str(json).ok()?;
        tags["lavfi.astats.Overall.Max_level"]
            .as_str()?
            .parse::<f64>()
            .ok()
            .filter(|v| v.is_finite())
    }

    #[test]
    fn decoded_peak_requires_a_fresh_marker_and_a_completed_seek() {
        let mut probe = Signals::default();
        let set = |value| Event::PropertyChange {
            id: 60,
            name: FILTER.into(),
            value,
        };
        let valid = set(Value::Str(
            r#"{"lavfi.astats.Overall.Max_level":"2001.000000"}"#.into(),
        ));
        for invalid in [
            Value::None,
            Value::Str("{}".into()),
            Value::Str("999".into()),
            Value::Str(r#"{"lavfi.astats.1.Max_level":"1001"}"#.into()),
            Value::Str(r#"{"lavfi.astats.Overall.Max_level":"NaN"}"#.into()),
        ] {
            probe.observe(&valid);
            assert_eq!(probe.peak, Some(2001.));
            probe.observe(&set(invalid));
            assert_eq!(probe.peak, None);
        }
        probe.observe(&Event::PlaybackRestart);
        probe.observe(&valid);
        probe.observe(&Event::Seek);
        assert_eq!(probe.peak, None);
        assert_eq!(probe.completed, 0);
        probe.observe(&Event::PlaybackRestart);
        probe.observe(&Event::PlaybackRestart);
        assert_eq!(probe.completed, 1);
    }

    #[test]
    fn playing_switches_reach_the_expected_decoded_audio() {
        use crate::VideoOutput;
        use iris_core::{Action, Session};

        let mut session = Session::default();
        let id = session.begin().unwrap();
        let (commands, incoming) = std::sync::mpsc::sync_channel(8);
        let shared = Shared::new(VideoOutput::Software);
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("same-title.mkv");
        std::fs::write(&file, crate::timeline::CLIP).unwrap();
        let client = Arc::new(open(100).unwrap());
        // Observe actual decoded samples ahead of the isolated null sink.
        // The two FLAC tracks have identical titles and different impulses.
        client
            .command(&[
                "af",
                "add",
                "@marker:lavfi=[aformat=sample_fmts=s16,astats=metadata=1:reset=0]",
            ])
            .unwrap();
        client.observe_property(60, FILTER, Format::Str).unwrap();
        let mut progress = 0;
        let deadline = Instant::now() + Duration::from_secs(8);
        let inspect = |current: &Observed| {
            let update = shared.latest.lock().unwrap().take().unwrap().unwrap();
            let state = update.state;
            assert_eq!(update.rejected, None);
            assert!(session.observe(id, state));
            let peak = current.probe.peak.unwrap_or_default();
            assert!(
                Instant::now() < deadline && !state.ended,
                "step={progress} peak={peak} {state:?}"
            );
            let (track, start, end, target) = [
                (1, 100, 1200, 4300),
                (2, 4300, 5500, 1400),
                (1, 1400, 2000, 0),
            ][progress];
            // Natural playback through the time range is not a seek.
            if current.probe.completed != progress
                || state.paused
                || state.audio.is_none_or(|t| t.ordinal != track)
                || !(start..end).contains(&state.position.as_millis())
            {
                return;
            }
            // Decoder buffering can already include the next interval. It
            // must still belong to this track, never the previous one.
            let base = (track * 1000) as f64;
            let earliest = base + (start / 1000) as f64;
            if !(earliest..=base + 5.).contains(&peak) {
                return;
            }
            eprintln!(
                "playing audio track={track} seeks={progress} time={}ms decoded peak={peak}",
                state.position.as_millis()
            );
            progress += 1;
            if target == 0 {
                shared.stop.cancel();
            } else {
                for action in [
                    Action::CycleAudio,
                    Action::Seek(Duration::from_millis(target)),
                ] {
                    commands.try_send(session.command(action).unwrap()).unwrap();
                }
            }
        };
        pump(
            id,
            file.to_str().unwrap(),
            100,
            &shared,
            incoming,
            inspect,
            client,
        )
        .unwrap();
        assert_eq!(progress, 3);
        tmp.close().unwrap();
    }

    #[test]
    fn isolated_player_options_are_accepted_by_the_linked_sdk() {
        let mut client = open(100).expect("isolated libmpv initialization");
        assert!(client.bind_event_thread().is_err());
    }

    #[test]
    fn audio_only_does_not_wait_for_a_video_frame() {
        use crate::Playback;
        use iris_core::Session;
        use std::sync::mpsc;

        // Two seconds of silent PCM. No external tools or user media.
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("silence.wav");
        let mut wav = b"RIFF".to_vec();
        wav.extend_from_slice(&32_036u32.to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt \x10\0\0\0\x01\0\x01\0");
        wav.extend_from_slice(&8_000u32.to_le_bytes());
        wav.extend_from_slice(&16_000u32.to_le_bytes());
        wav.extend_from_slice(b"\x02\0\x10\0data");
        wav.extend_from_slice(&32_000u32.to_le_bytes());
        wav.resize(32_044, 0);
        std::fs::write(&path, wav).unwrap();
        let id = Session::default().begin().unwrap();
        let (notify, wake) = mpsc::sync_channel(1);
        let player = Playback::start(id, path, 0, move || {
            let _ = notify.try_send(());
        })
        .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            assert!(Instant::now() < deadline, "audio clock never advanced");
            wake.recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .unwrap();
            if let Some(result) = player.take() {
                let update = result.expect("audio decoded");
                assert!(update.frame.is_none());
                assert!(!update.state.can_step_frames);
                if update.state.position > Duration::from_millis(50) {
                    assert_eq!(update.state.duration, Some(Duration::from_secs(2)));
                    break;
                }
            }
        }
        player.shutdown().unwrap();
        tmp.close().unwrap();
    }

    #[test]
    fn loading_a_file_is_not_a_video_frame() {
        let client = Arc::new(open(0).unwrap());
        let mut renderer =
            Renderer::new(RenderHandle::new(client), crate::VideoOutput::Software).unwrap();
        assert!(
            renderer
                .present(Some((320, 180)), true, Instant::now())
                .unwrap()
                .is_none(),
            "a resize without a decoded frame is not a successful open"
        );
        let mut input = Observed {
            loaded: true,
            width: 320,
            height: 180,
            ..Observed::default()
        };
        assert!(!input.ready());
        assert!(!input.can_step_frames());
        input.has_frame = true;
        assert!(input.ready());
        assert!(input.can_step_frames());
        input.property("current-tracks/video/image", Value::Flag(true));
        assert!(!input.can_step_frames(), "cover art is not timed video");
    }

    #[test]
    fn oversized_and_missing_metadata_cannot_drive_allocations() {
        let mut input = Observed {
            loaded: true,
            ..Observed::default()
        };
        assert_eq!(input.size((1280, 720)), None);
        input.width = i64::MAX;
        input.height = i64::MAX;
        assert_eq!(input.size((1280, 720)), Some((720, 720)));
        input.height = 1;
        assert_eq!(input.size((1280, 720)), Some((1280, 1)));
        input.property("duration", Value::Double(f64::INFINITY));
        input.property("time-pos", Value::Double(f64::NAN));
        assert_eq!(input.state, State::default());
    }

    #[test]
    fn audio_only_requires_decoded_samples_and_an_output() {
        let mut observed = Observed::default();
        observed.event(Event::FileLoaded).unwrap();
        observed.property("vid", Value::Str("no".into()));
        observed.property("aid", Value::Str("1".into()));
        assert!(!observed.ready());
        observed.property("current-ao", Value::Str("null".into()));
        assert!(!observed.ready());
        observed.property("audio-params/samplerate", Value::Int(16000));
        assert!(observed.ready());
        let now = Instant::now();
        let mut since = Some(now);
        let later = now + Duration::from_secs(60);
        observed.check_wait(true, &mut since, later).unwrap();
        assert!(since.is_none());
        observed.property("current-ao", Value::None);
        assert!(!observed.ready());
        observed.check_wait(false, &mut since, later).unwrap();
        assert_eq!(
            observed.check_wait(false, &mut since, later + Duration::from_secs(15)),
            Err(Error::Audio)
        );
        observed.property("vid", Value::Str("1".into()));
        observed.has_frame = true;
        assert!(observed.ready(), "a silent video needs no audio device");
    }
}
