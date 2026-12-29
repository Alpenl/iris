use super::{Error, Frame, Shared, Update};
use iris_core::{Action, Command, LoadId, State};
use iris_mpv::{EndReason, Event, Format, Mpv, RenderHandle, Value, render::SoftwareRenderer};
use std::{
    path::Path,
    sync::{Arc, atomic::Ordering, mpsc::Receiver},
    thread,
    time::{Duration, Instant},
};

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
        ("duration", Format::Double),
        ("volume", Format::Double),
        ("eof-reached", Format::Flag),
        ("dwidth", Format::Int),
        ("dheight", Format::Int),
        ("vid", Format::Str),
        ("aid", Format::Str),
    ]
    .into_iter()
    .enumerate()
    {
        client.observe_property(i as u64 + 1, name, format)?;
    }
    Ok(client)
}

// One outstanding transport command per session. The client can deliver
// its receipt after newer observations. Never use a receipt as a clock.
#[derive(Default)]
struct Receipts {
    last: u64,
    pending: Option<Action>,
}

#[derive(Debug, PartialEq)]
enum Reply {
    Stale,
    Done,
    Rejected(Action),
    Resume,
}

impl Receipts {
    fn ready(&self) -> bool {
        self.pending.is_none()
    }

    fn begin(&mut self, action: Action) -> u64 {
        debug_assert!(self.ready());
        // 0 ignores replies and 1 is reserved for loadfile.
        self.last = self.last.wrapping_add(1).max(2);
        self.pending = Some(action);
        self.last
    }

    fn reply(&mut self, id: u64, error: i32) -> Reply {
        if id != self.last {
            return Reply::Stale;
        }
        let Some(action) = self.pending.take() else {
            return Reply::Stale;
        };
        if error < 0 {
            return Reply::Rejected(action);
        }
        if action == Action::Replay {
            Reply::Resume
        } else {
            Reply::Done
        }
    }

    fn submit(&mut self, client: &Mpv, action: Action, resume: bool) -> Option<Action> {
        let id = self.begin(action);
        let queued = match action {
            Action::Toggle if resume => client.command_with_reply(id, &["set", "pause", "no"]),
            Action::Toggle => client.command_with_reply(id, &["cycle", "pause"]),
            Action::Replay => client.command_with_reply(id, &["seek", "0", "absolute+exact"]),
            Action::Seek(at) => client.command_with_reply(
                id,
                &["seek", &at.as_secs_f64().to_string(), "absolute+exact"],
            ),
            Action::Volume(level) => client.set_property_f64_with_reply(id, "volume", level.into()),
        };
        if queued.is_err() {
            self.pending.take()
        } else {
            None
        }
    }
}

#[derive(Default)]
struct Observed {
    state: State,
    width: i64,
    height: i64,
    loaded: bool,
    has_frame: bool,
    no_video: bool,
    has_audio: bool,
}

impl Observed {
    fn ready(&self) -> bool {
        self.loaded && (self.has_frame || (self.no_video && self.has_audio))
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
            ("aid", Value::Str(v)) => self.has_audio = v.parse::<u32>().is_ok_and(|n| n > 0),
            _ => {}
        }
    }

    fn size(&self) -> Option<(u32, u32)> {
        if !self.loaded || self.width <= 0 || self.height <= 0 {
            return None;
        }
        // Bound software upload cost independently of decoded size and aspect.
        let (w, h) = (self.width as f64, self.height as f64);
        let scale = 1.0_f64.min(1280.0 / w).min(720.0 / h);
        Some((
            (w * scale).round().max(1.) as u32,
            (h * scale).round().max(1.) as u32,
        ))
    }

    fn event(&mut self, event: Event) -> Result<(), Error> {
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
    let path = file.to_str().ok_or(Error::Open)?;
    let client = Arc::new(open(volume).map_err(|_| Error::Decoder)?);
    if shared.stop.is_cancelled() {
        return Ok(());
    }
    // Drop order matters: detach the renderer and its callback before the client.
    let mut renderer =
        SoftwareRenderer::new(RenderHandle::new(Arc::clone(&client))).map_err(|_| Error::Render)?;
    let pump = thread::current();
    renderer.set_update_callback(move || pump.unpark());
    if shared.stop.is_cancelled() {
        return Ok(());
    }
    client
        .command_with_reply(1, &["loadfile", path, "replace"])
        .map_err(|_| Error::Open)?;
    let mut deadline = Instant::now() + Duration::from_secs(15);
    let mut current = Observed::default();
    current.state.volume = volume;
    let mut receipts = Receipts::default();
    let mut was_visible = false;
    while !shared.stop.is_cancelled() {
        let before = (current.ready(), current.state);
        let old_size = current.size();
        let mut rejected = None;
        while let Some(event) = client.wait_event(0.0) {
            if shared.stop.is_cancelled() {
                return Ok(());
            }
            if let Event::CommandReply { id, error } = event
                && id > 1
            {
                match receipts.reply(id, error) {
                    Reply::Rejected(action) => rejected = Some(action),
                    Reply::Resume => rejected = receipts.submit(&client, Action::Toggle, true),
                    Reply::Done | Reply::Stale => {}
                }
            } else {
                current.event(event)?;
            }
        }
        if receipts.ready()
            && let Ok(command) = commands.try_recv()
        {
            let failed = receipts.submit(&client, command.action(), false);
            rejected = failed.or(rejected);
        }
        let visible = shared.visible.load(Ordering::Relaxed);
        if current.loaded && !visible {
            // A hidden surface must not time out while deliberately skipping.
            deadline = Instant::now() + Duration::from_secs(15);
        }
        if !current.ready() && Instant::now() >= deadline {
            return Err(if current.loaded {
                Error::Render
            } else {
                Error::Open
            });
        }
        let update = renderer.update();
        let size = current.size();
        let frame = if let Some((width, height)) = size
            && visible
            && (update || !was_visible || size != old_size)
        {
            let bgra = renderer.render(width, height).map_err(|_| Error::Render)?;
            current.has_frame = true;
            Some(Frame {
                width,
                height,
                bgra,
            })
        } else {
            if update {
                renderer.skip_frame().map_err(|_| Error::Render)?;
            }
            None
        };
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
            notify();
        }
        // Both callbacks and the command sender unpark this one worker.
        // Retain an opening deadline even when no event arrives.
        if rejected.is_none() {
            thread::park_timeout(Duration::from_millis(250));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn isolated_player_options_are_accepted_by_the_linked_sdk() {
        let mut client = open(100).expect("isolated libmpv initialization");
        assert!(client.bind_event_thread().is_err());
    }

    #[test]
    fn delayed_or_failed_controls_cannot_end_the_player() {
        let mut receipts = Receipts::default();
        let first = receipts.begin(Action::Toggle);
        assert_eq!(receipts.reply(first + 1, -1), Reply::Stale);
        assert!(!receipts.ready());
        assert_eq!(receipts.reply(first, -1), Reply::Rejected(Action::Toggle));
        let replay = receipts.begin(Action::Replay);
        assert_eq!(receipts.reply(first, -1), Reply::Stale);
        assert_eq!(receipts.reply(replay, 0), Reply::Resume);
        assert!(receipts.ready());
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
        let mut input = Observed {
            loaded: true,
            width: 320,
            height: 180,
            ..Observed::default()
        };
        assert!(!input.ready());
        input.has_frame = true;
        assert!(input.ready());
        let mut audio = Observed {
            loaded: true,
            ..Observed::default()
        };
        audio.property("vid", Value::Str("no".into()));
        audio.property("aid", Value::Str("1".into()));
        assert!(audio.ready());
    }

    #[test]
    fn oversized_and_missing_metadata_cannot_drive_allocations() {
        let mut input = Observed {
            loaded: true,
            ..Observed::default()
        };
        assert_eq!(input.size(), None);
        input.width = i64::MAX;
        input.height = i64::MAX;
        assert_eq!(input.size(), Some((720, 720)));
        input.height = 1;
        assert_eq!(input.size(), Some((1280, 1)));
        input.property("duration", Value::Double(f64::INFINITY));
        input.property("time-pos", Value::Double(f64::NAN));
        assert_eq!(input.state, State::default());
    }
}
