use super::{
    Error, Frame, PlaybackStats, Shared, Update, VideoLayout, geometry::Transform,
    renderer::Renderer,
};
use crate::TrackName;
use iris_core::audio_output::{OutputSnapshot, OutputStatus};
use iris_core::{Action, AudioLevels, AudioTrack, Chapter, Command, LoadId, Receipt, State};
use iris_mpv::{EndReason, Event, Format, Mpv, RenderHandle, TrackKind, Value};
use std::{
    path::Path,
    sync::{Arc, atomic::Ordering, mpsc::Receiver},
    thread,
    time::{Duration, Instant},
};

mod audio_output;
pub(crate) mod color;
mod decoder;
mod levels;
#[cfg(all(test, target_os = "macos"))]
mod macos_test;
pub(super) mod still;
pub(crate) mod subtitles;
mod transport;
use transport::Receipts;

#[cfg(test)]
fn open(levels: AudioLevels) -> iris_mpv::Result<Mpv> {
    open_with_sink::<true>(levels, None, &crate::PlaybackInput::File)
}

fn open_with_sink<const TIMED_NULL: bool>(
    levels: AudioLevels,
    resume: Option<Duration>,
    input: &crate::PlaybackInput,
) -> iris_mpv::Result<Mpv> {
    let mut client = super::local::local_client()?;
    if let Some(position) = resume {
        // Set both before loadfile. Never play from zero while waiting for a seek.
        client.set_option("pause", "yes")?;
        client.set_option("hr-seek", "yes")?;
        client.set_option("start", &format!("{:.6}", position.as_secs_f64()))?;
    }
    client.set_option("ab-loop-count", "inf")?;
    client.set_option("audio-pitch-correction", "yes")?;
    client.set_option("mute", if levels.muted { "yes" } else { "no" })?;
    client.set_option(
        "volume-max",
        &AudioLevels::limit(levels.volume_boost).to_string(),
    )?;
    client.set_option("volume", &levels::mpv_volume(levels.volume).to_string())?;
    audio_output::configure(&mut client)?;
    // Media unit tests and explicitly silent desktop exercises only.
    #[cfg(any(test, feature = "test-audio-clock"))]
    if cfg!(test) || TIMED_NULL {
        client.set_option("ao", "null")?;
        // With gapless playback mpv can seek back to A while B is still
        // buffered. Keep the timed null sink small enough to observe the
        // last 400 ms of a one-second loop, even with 8 kHz PCM bursts.
        client.set_option("ao-null-buffer", "0.08")?;
    }
    match input {
        crate::PlaybackInput::SilentFollower => {
            // Read-ahead must neither play future audio nor discard frames
            // that are late for this decoder but still ahead of the master.
            client.set_option("audio", "no")?;
            client.set_option("framedrop", "no")?;
        }
        crate::PlaybackInput::Split(audio) => {
            // Autoload remains off. mpv lists explicitly added external files
            // but leaves them unselected in that mode. Admission has checked
            // that the main file has no audio and the companion has one track.
            client.set_audio_file(audio.as_os_str())?;
            client.set_option("aid", "1")?;
        }
        crate::PlaybackInput::Live(_) => {
            for (key, value) in [
                ("cache", "no"),
                ("demuxer-lavf-format", "mpegts"),
                ("demuxer-lavf-analyzeduration", "0.5"),
                ("demuxer-lavf-probesize", "65536"),
                ("demuxer-max-bytes", "8388608"),
                ("demuxer-max-back-bytes", "0"),
                ("demuxer-readahead-secs", "1"),
                ("stream-buffer-size", "65536"),
            ] {
                client.set_option(key, value)?;
            }
        }
        _ => {}
    }
    if matches!(
        input,
        crate::PlaybackInput::File
            | crate::PlaybackInput::SyncMaster
            | crate::PlaybackInput::SilentFollower
            | crate::PlaybackInput::Split(_)
    ) {
        // In mpv's demux.c an immediate seek can race a track refresh.
        // Without a fresh range the old ds->refreshing flag survives a
        // queue reset and add_packet_locked can drop the first keyframe.
        // Reset stream cursors and refresh flags together on a range miss.
        // Index the forward queue without reserving a backward cache.
        client.set_option("demuxer-seekable-cache", "yes")?;
        client.set_option("demuxer-max-back-bytes", "0")?;
    }
    client.initialize()?;
    if let crate::PlaybackInput::Live(stream) = input {
        client.install_live(stream.clone())?;
    }
    client.bind_event_thread()?;
    // Observed starts with subscription zero and replaces it on a pause timeout.
    client.observe_property(0, "pause", Format::Flag)?;
    for (i, (name, format)) in [
        ("time-pos", Format::Double),
        ("current-tracks/video/image", Format::Flag),
        ("current-tracks/video/albumart", Format::Flag),
        ("video-out-params/rotate", Format::Int),
        ("duration", Format::Double),
        ("volume", Format::Double),
        ("volume-max", Format::Double),
        ("mute", Format::Flag),
        ("audio-delay", Format::Double),
        ("eof-reached", Format::Flag),
        ("dwidth", Format::Int),
        ("dheight", Format::Int),
        ("vid", Format::Str),
        ("aid", Format::Str),
        ("sid", Format::Str),
        ("sub-text", Format::Str),
        ("track-list", Format::Tracks),
        ("speed", Format::Double),
        ("audio-pitch-correction", Format::Flag),
        ("seeking", Format::Flag),
        ("current-ao", Format::Str),
        ("audio-params/samplerate", Format::Int),
        ("frame-drop-count", Format::Int),
        ("decoder-frame-drop-count", Format::Int),
        ("chapter-list/count", Format::Int),
        ("chapter", Format::Int),
        ("avsync", Format::Double),
    ]
    .into_iter()
    .enumerate()
    {
        client.observe_property(i as u64 + 1, name, format)?;
    }
    audio_output::register(&client)?;
    decoder::register(&client);
    super::landmarks::register(&client);
    subtitles::register(&client);
    Ok(client)
}

#[derive(Default)]
struct Observed {
    state: State,
    pause_observer: u64,
    decoder: decoder::Settings,
    color: color::Observation,
    adjustments: color::adjustment::Controls,
    timeline: super::landmarks::Observed,
    subtitles: subtitles::Subtitles,
    output: OutputSnapshot,
    output_changed: bool,
    had_output: bool,
    width: i64,
    height: i64,
    loaded: bool,
    has_frame: bool,
    no_video: bool,
    image: Option<bool>,
    cover: Option<bool>,
    source_degrees: i64,
    transform: Transform,
    pending_video: Vec<Command>,
    aid: Option<u32>,
    audio_names: Arc<[TrackName]>,
    track_revision: u64,
    chapter_count: usize,
    chapter_ordinal: Option<usize>,
    audio_output: bool,
    audio_samples: bool,
    split: bool,
    live: bool,
    av_sync_ms: Option<i32>,
    vo_dropped_frames: Option<u64>,
    decoder_dropped_frames: Option<u64>,
    published_stats: PlaybackStats,
    seeking: bool,
    #[cfg(test)]
    probe: tests::Signals,
}

impl Observed {
    fn can_step_frames(&self) -> bool {
        self.has_frame && !self.no_video && self.image != Some(true) && self.cover != Some(true)
    }

    fn audio_presentation(&self) -> bool {
        self.no_video || self.cover == Some(true)
    }

    fn ready(&self) -> bool {
        // Album art never proves that audio started. A missing cover frame
        // must not prevent an otherwise playable song from opening.
        if !self.loaded || (self.split && (!self.had_output || self.audio_presentation())) {
            return false;
        }
        if self.audio_presentation() {
            self.aid.is_some() && self.audio_samples && self.audio_output
        } else {
            self.has_frame
        }
    }

    fn refresh_output(&mut self, mut snapshot: OutputSnapshot) {
        // Never offer an enumerated name or a null sink as a working route.
        self.had_output |= self.loaded
            && self.aid.is_some()
            && self.audio_samples
            && self.audio_output
            && (snapshot.actual.is_some() || snapshot.status == OutputStatus::Reselect);
        // The command pump rejects output writes while seeking (including
        // the initial seek). Do not present an actionable stale menu.
        if self.seeking && snapshot.menu().is_some() {
            snapshot.status = OutputStatus::Waiting;
            snapshot.selected = None;
            snapshot.actual = None;
        }
        if self.had_output && self.output != snapshot {
            self.state.output_menu = snapshot.menu();
            self.output = snapshot;
            self.output_changed = true;
        }
    }

    fn can_publish(&self) -> bool {
        // After a verified audio-only load, keep its device selector live
        // through a disconnect. Opening still needs a usable first output.
        self.ready()
            || (!self.split
                && self.loaded
                && self.audio_presentation()
                && self.had_output
                && matches!(
                    self.output.status,
                    OutputStatus::Reselect | OutputStatus::Applying | OutputStatus::Restoring
                ))
    }

    fn stats(&self) -> PlaybackStats {
        let audio_active = self.aid.is_some() && self.audio_output && self.audio_samples;
        PlaybackStats {
            vo_dropped_frames: self.vo_dropped_frames,
            decoder_dropped_frames: self.decoder_dropped_frames,
            av_sync_ms: self.av_sync_ms.filter(|_| {
                audio_active && self.can_step_frames() && !self.seeking && !self.state.ended
            }),
            audio_active,
        }
    }

    fn update(
        &mut self,
        id: LoadId,
        before: (bool, State),
        frame: Option<Frame>,
        video: Option<VideoLayout>,
        finished: &mut Vec<Receipt>,
    ) -> Option<Update> {
        // Keep receipts during a temporary outage. They belong to the next
        // usable observation, even when the clock and picture are unchanged.
        if !self.can_publish() {
            return None;
        }
        let audio = self.audio_presentation();
        let song_changed = self
            .subtitles
            .refresh_song(audio, !self.no_video && self.has_frame);
        let captions_changed = self.subtitles.take_embedded_change();
        let stats = self.stats();
        let stats_changed = stats != self.published_stats;
        if !song_changed
            && !captions_changed
            && !self.timeline.changed()
            && !self.color.changed()
            && !self.output_changed
            && !stats_changed
            && frame.is_none()
            && finished.is_empty()
            && before == (true, self.state)
        {
            return None;
        }
        self.output_changed = false;
        self.published_stats = stats;
        Some(Update {
            id,
            state: self.state,
            still_revision: None,
            embedded_sensor: None,
            full_size: None,
            timeline: self.timeline.snapshot(),
            source_color: self.color.snapshot(self.state.can_step_frames),
            output: self.output.clone(),
            audio_names: Arc::clone(&self.audio_names),
            subtitles: self.subtitles.snapshot(self.state.position),
            stats,
            video,
            earlier: Default::default(),
            frame_position: frame.as_ref().map(|_| self.state.position),
            frame,
            receipts: std::mem::take(finished),
        })
    }

    fn check_wait(
        &self,
        visible: bool,
        since: &mut Option<Instant>,
        now: Instant,
    ) -> Result<(), Error> {
        // A transient audio route change after hours of playback must not
        // inherit the initial open deadline. Hidden video needs no first draw.
        if self.can_publish() || (self.loaded && !self.audio_presentation() && !visible) {
            *since = None;
        } else if now.duration_since(*since.get_or_insert(now)) >= Duration::from_secs(15) {
            return Err(if !self.loaded {
                Error::Open
            } else if self.audio_presentation() || (self.split && !self.had_output) {
                Error::Audio
            } else {
                Error::Render
            });
        }
        Ok(())
    }

    fn audio_target(&self, action: Action) -> Option<u32> {
        let track = self.state.audio?;
        let index = match action {
            Action::CycleAudio if track.count > 1 => track.ordinal % track.count,
            Action::SelectAudio(choice) if track.includes(choice) => choice.ordinal - 1,
            _ => return None,
        };
        self.audio_names.get(index).map(|track| track.id)
    }

    fn refresh_audio(&mut self) {
        self.state.audio = self
            .audio_names
            .iter()
            .position(|track| Some(track.id) == self.aid)
            .map(|index| AudioTrack {
                ordinal: index + 1,
                count: self.audio_names.len(),
                revision: self.track_revision,
            });
    }

    fn refresh_chapter(&mut self) {
        let count = self.chapter_count;
        self.state.chapter = self
            .chapter_ordinal
            .filter(|&ordinal| count > 0 && ordinal <= count)
            .map(|ordinal| Chapter { ordinal, count });
    }

    fn property(&mut self, name: &str, value: Value) {
        let opt_flag = |v: Value| match v {
            Value::Flag(b) => Some(b),
            _ => None,
        };
        let pos_id = |v: Value| match v {
            Value::Str(s) => s.parse::<u32>().ok().filter(|&n| n > 0),
            _ => None,
        };
        match (name, value) {
            ("time-pos", Value::Double(v)) => {
                if let Ok(time) = Duration::try_from_secs_f64(v) {
                    self.state.position = time;
                }
            }
            (name @ ("chapter-list" | "demuxer-cache-state"), value) => {
                self.timeline.property(name, value);
            }
            (name, value) if name.starts_with("metadata/by-key/") => {
                self.subtitles.metadata(
                    name,
                    match value {
                        Value::Str(text) => Some(text),
                        _ => None,
                    },
                );
            }
            ("pause", Value::Flag(v)) => self.state.paused = v,
            ("eof-reached", Value::Flag(v)) => self.state.ended = v,
            ("volume", Value::Double(v)) => {
                if let Some(level) = levels::volume(v) {
                    self.state.volume = level.min(self.state.volume_limit());
                }
            }
            ("volume-max", Value::Double(100.)) => {
                self.state.volume_boost = false;
                self.state.volume = self.state.volume.min(self.state.volume_limit());
            }
            ("volume-max", Value::Double(200.)) => self.state.volume_boost = true,
            ("mute", Value::Flag(muted)) => self.state.muted = muted,
            ("audio-delay", Value::Double(v)) => {
                if let Some(ms) = levels::delay_ms(v) {
                    self.state.audio_delay_ms = ms;
                }
            }
            ("avsync", Value::Double(v)) if v.is_finite() => {
                self.av_sync_ms = Some((v * 1000.).round() as i32)
            }
            ("avsync", _) => self.av_sync_ms = None,
            // An estimated duration never enables seek or A-B on a non-seekable live pipe.
            ("duration", _) if self.live => self.state.duration = None,
            ("duration", Value::Double(v)) => {
                self.state.duration = Duration::try_from_secs_f64(v).ok()
            }
            ("duration", Value::None) => self.state.duration = None,
            ("dwidth", Value::Int(v)) => self.width = v,
            ("dheight", Value::Int(v)) => self.height = v,
            ("vid", value) => {
                self.decoder.property("vid", &value);
                if let Value::Str(v) = value {
                    self.no_video = v == "no";
                }
            }
            ("current-tracks/video/image", value) => self.image = opt_flag(value),
            ("current-tracks/video/albumart", value) => self.cover = opt_flag(value),
            ("video-out-params/rotate", value) => {
                self.source_degrees = match value {
                    Value::Int(v) => v,
                    _ => 0,
                };
            }
            ("current-ao", value) => {
                self.av_sync_ms = None;
                self.audio_output = matches!(value, Value::Str(v) if !v.is_empty())
            }
            ("audio-params/samplerate", value) => {
                self.audio_samples = matches!(value, Value::Int(v) if v > 0)
            }
            ("frame-drop-count", Value::Int(v)) => self.vo_dropped_frames = u64::try_from(v).ok(),
            ("frame-drop-count", Value::None) => self.vo_dropped_frames = None,
            ("decoder-frame-drop-count", Value::Int(v)) => {
                self.decoder_dropped_frames = u64::try_from(v).ok()
            }
            ("decoder-frame-drop-count", Value::None) => self.decoder_dropped_frames = None,
            ("seeking", value) => self.seeking = !matches!(value, Value::Flag(false)),
            ("chapter-list/count", value) => {
                self.chapter_count = match value {
                    Value::Int(n) => usize::try_from(n).unwrap_or_default(),
                    _ => 0,
                };
                self.refresh_chapter();
            }
            ("chapter", value) => {
                self.chapter_ordinal = match value {
                    Value::Int(s) => s.checked_add(1).and_then(|n| usize::try_from(n).ok()),
                    _ => None,
                };
                self.refresh_chapter();
            }
            ("aid", value) => {
                self.av_sync_ms = None;
                self.aid = pos_id(value);
                self.refresh_audio();
            }
            ("sid", value) => self.subtitles.embedded_selected(pos_id(value)),
            ("sub-text", value) => self.subtitles.embedded_text(match &value {
                Value::Str(text) => text,
                _ => "",
            }),
            ("track-list", value) => {
                let (audio, captions): (Vec<_>, Vec<_>) = match value {
                    Value::Tracks(tracks) => tracks,
                    _ => Vec::new(),
                }
                .into_iter()
                .partition(|track| track.kind == TrackKind::Audio);
                self.subtitles.embedded_tracks(&captions);
                let names: Arc<[_]> = audio.iter().map(TrackName::new).collect();
                if self.audio_names != names {
                    static NEXT: std::sync::atomic::AtomicU64 =
                        std::sync::atomic::AtomicU64::new(1);
                    if let Ok(revision) =
                        NEXT.try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
                    {
                        self.audio_names = names;
                        self.track_revision = revision;
                    } else {
                        self.audio_names = Arc::default();
                    }
                    self.refresh_audio();
                }
            }
            ("audio-pitch-correction", Value::Flag(v)) => self.state.pitch_correction = v,
            ("speed", Value::Double(v)) if v.is_finite() && v > 0. => {
                self.state.speed_percent = (v * 100.).round().clamp(1., f64::from(u16::MAX)) as u16;
            }
            (name, value) => self.decoder.property(name, &value),
        }
    }

    fn layout(&self) -> Option<VideoLayout> {
        if !self.loaded || self.no_video || self.image != Some(false) || self.cover != Some(false) {
            return None;
        }
        self.transform
            .layout(self.width, self.height, self.source_degrees)
    }

    fn render_size(&self, limit: (u32, u32), software: bool) -> Option<(u32, u32)> {
        let Some(video) = self.layout() else {
            return self.size(limit);
        };
        // Bound the actual software image after transposition. GL bakes only
        // the file orientation into its surface. User edits stay in CA.
        if software && video.swapped() {
            return self.size((limit.1, limit.0));
        }
        if !software && video.source_swapped() {
            return self.size((limit.1, limit.0)).map(|(w, h)| (h, w));
        }
        self.size(limit)
    }

    fn prepare_video(
        &mut self,
        frame: &mut Frame,
        finished: &mut Vec<Receipt>,
    ) -> Option<VideoLayout> {
        let Some(layout) = self.layout() else {
            if !self.pending_video.is_empty() {
                self.transform = Transform::default();
                finished.extend(self.pending_video.drain(..).map(Receipt::Rejected));
            }
            return None;
        };
        let ready = match frame {
            Frame::Bgra {
                width,
                height,
                bgra,
            } => layout.orient_bgra(width, height, bgra),
            #[cfg(target_os = "macos")]
            Frame::Surface(_) => true,
        };
        if !ready {
            // The bounded transpose could not be allocated. Show the
            // unmodified decoded image and leave controls and playback live.
            self.transform = Transform::default();
            finished.extend(self.pending_video.drain(..).map(Receipt::Rejected));
            return self.transform.layout(self.width, self.height, 0);
        }
        finished.extend(self.pending_video.drain(..).map(Receipt::Applied));
        Some(layout)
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

    fn pump_event(
        &mut self,
        client: &Mpv,
        receipts: &mut Receipts,
        event: Event,
    ) -> Result<(), Error> {
        // A retired observer must neither confirm a command nor replace the
        // snapshot used by the next one.
        if matches!(&event, Event::PropertyChange { id, name, .. }
            if name == "pause" && *id != self.pause_observer)
        {
            return Ok(());
        }
        let failure = receipts.observe(client, self, &event)?;
        receipts.settle(failure);
        self.color.observe(client, &event);
        self.adjustments.observe(&event);
        self.event(event)
    }

    fn event(&mut self, event: Event) -> Result<(), Error> {
        #[cfg(test)]
        self.probe.observe(&event);
        match event {
            Event::PropertyChange { id, name, .. }
                if id & transport::LINE_OBSERVER != 0 && name == "seeking" => {}
            Event::PropertyChange { name, value, .. } => self.property(&name, value),
            Event::FileLoaded => self.loaded = true,
            Event::AudioReconfig | Event::VideoReconfig | Event::Seek => self.av_sync_ms = None,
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

pub(super) fn run<const TIMED_NULL: bool>(
    id: LoadId,
    file: &Path,
    levels: AudioLevels,
    shared: &Shared,
    commands: Receiver<Command>,
    notify: &impl Fn(),
) -> Result<(), Error> {
    if shared.stop.is_cancelled() {
        return Ok(());
    }
    if let Some(resume) = &shared.resume {
        resume.verify()?;
    } else if matches!(shared.input, crate::PlaybackInput::Photo) {
        return still::photo(file, &shared.stop)?
            .present(id, file, levels, shared, commands, notify);
    } else if matches!(shared.input, crate::PlaybackInput::File)
        && let Some(image) = still::load(file, &shared.stop)?
    {
        return image.present(id, file, levels, shared, commands, notify);
    }
    if shared.stop.is_cancelled() {
        return Ok(());
    }
    let path = if matches!(shared.input, crate::PlaybackInput::Live(_)) {
        iris_mpv::LiveStream::URI
    } else {
        file.to_str().ok_or(Error::Open)?
    };
    if matches!(shared.input, crate::PlaybackInput::File)
        && let Some(grant) = super::preview::Grant::capture(file)
    {
        let _ = shared.preview_source.set(grant);
    }
    let client = Arc::new(
        open_with_sink::<TIMED_NULL>(
            levels,
            shared.resume.as_ref().map(|resume| resume.position()),
            &shared.input,
        )
        .map_err(|_| Error::Decoder)?,
    );
    pump(id, path, levels, shared, commands, |_| notify(), client)
}

fn apply_subtitle_style(client: &Mpv, shared: &Shared, version: &mut u64) {
    let next = shared.subtitle_style_version.load(Ordering::Acquire);
    if next == *version {
        return;
    }
    let style = shared
        .subtitle_style
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    *version = next;
    style.apply_async(client);
}

fn apply_secondary_sub_pos(client: &Mpv, shared: &Shared, applied: &mut u32) {
    let next = shared.secondary_sub_pos.load(Ordering::Relaxed);
    if next == u32::MAX || next == *applied {
        return;
    }
    *applied = next;
    let _ = client.set_property_f64_async(
        "secondary-sub-pos",
        crate::secondary_sub_pos_value(next as u16),
    );
}

fn pump(
    id: LoadId,
    path: &str,
    levels: AudioLevels,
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
    renderer.sync = matches!(
        shared.input,
        crate::PlaybackInput::SyncMaster | crate::PlaybackInput::SilentFollower
    );
    let mut clock = super::follower::FrameClock::default();
    let limit = renderer.limit();
    let software = renderer.software();
    if shared.stop.is_cancelled() {
        return Ok(());
    }
    let mut recovery = shared.resume.as_ref();
    if let Some(resume) = recovery {
        resume.verify()?;
    }
    let mut receipts = Receipts::default();
    receipts
        .output
        .restore(&client, shared.audio)
        .map_err(|_| Error::Audio)?;
    let mut subtitle_style_version = 0u64;
    let mut secondary_sub_pos = u32::MAX;
    apply_subtitle_style(&client, shared, &mut subtitle_style_version);
    apply_secondary_sub_pos(&client, shared, &mut secondary_sub_pos);
    let live = matches!(shared.input, crate::PlaybackInput::Live(_));
    // sub-seek only searches cues already decoded from the interleaved
    // stream. mpv's one-second default misses even short pauses in dialogue
    // when a software decoder needs few video packets (e.g. one thread).
    // Request a short look-ahead while an embedded track is selected. Keep
    // the demuxer's byte limit and never change the live input budget.
    const READAHEAD: &str = "demuxer-readahead-secs";
    const DIALOGUE_SECONDS: f64 = 5.0;
    let normal_readahead = if live {
        None
    } else {
        client
            .get_property_f64(READAHEAD)
            .ok()
            .filter(|&v| v < DIALOGUE_SECONDS)
    };
    renderer.load(&client, path)?;
    let mut waiting = Some(Instant::now());
    let mut current = Observed {
        split: matches!(shared.input, crate::PlaybackInput::Split(_)),
        live,
        decoder: decoder::Settings::new(!software),
        adjustments: color::adjustment::Controls::open(&client, software),
        subtitles: subtitles::Subtitles::new(id, shared.subtitle_input.clone()),
        ..Observed::default()
    };
    current.state.volume = levels.volume;
    current.state.muted = levels.muted;
    current.state.volume_boost = levels.volume_boost;
    let mut was_visible = false;
    let mut caption_lift = 0;
    'pump: while !shared.stop.is_cancelled() {
        let before = (current.can_publish(), current.state);
        let old_size = current.render_size(limit, software);
        let old_layout = current.layout();
        let prior = receipts.finished.len();
        let embedded = current.subtitles.native_active();
        while let Some(event) = client.wait_event(0.0) {
            if shared.stop.is_cancelled() {
                break 'pump;
            }
            let seek = matches!(event, Event::Seek);
            let paused = current.state.paused;
            let speed = current.state.speed_percent;
            current.pump_event(&client, &mut receipts, event)?;
            if renderer.sync {
                if seek || current.state.paused || speed != current.state.speed_percent {
                    clock = Default::default();
                } else if paused {
                    clock = super::follower::FrameClock::resume(
                        client.render_time_ns(),
                        current.state.position,
                    );
                }
            }
        }
        let active = current.subtitles.native_active();
        if let Some(normal) = normal_readahead
            && embedded != active
        {
            let _ = client
                .set_property_f64_async(READAHEAD, if active { DIALOGUE_SECONDS } else { normal });
        }
        let visible = shared.visible.load(Ordering::Relaxed);
        current.adjustments.set_visible(visible);
        let lift = shared.caption_lift.load(Ordering::Relaxed);
        if lift != caption_lift {
            caption_lift = lift;
            // Playback goes on with captions in their usual place on failure.
            let _ =
                client.set_property_f64_async("sub-pos", f64::from(100_u32.saturating_sub(lift)));
        }
        apply_subtitle_style(&client, shared, &mut subtitle_style_version);
        apply_secondary_sub_pos(&client, shared, &mut secondary_sub_pos);
        let failure = receipts.dispatch(&client, &mut current, &commands)?;
        receipts.settle(failure);
        current.refresh_output(receipts.output.snapshot());
        let size = current.render_size(limit, software);
        let changed = old_layout != current.layout();
        let redraw = receipts.adjustment_redraw();
        // Keep the last complete surface while a multi-control edit or its
        // restoration is in flight. Do not copy frames or alter the clock.
        let hold = receipts.adjusting() && !redraw;
        // Existing surface backpressure must keep its original deadline.
        let draw = visible && (!hold || renderer.pending());
        let mut frame = renderer.present(
            size.filter(|_| draw),
            redraw || !was_visible || size != old_size || changed,
            Instant::now(),
        )?;
        if hold || (redraw && frame.is_some() && !receipts.adjustment_presented(Instant::now())) {
            frame = None;
        }
        let video = frame
            .as_mut()
            .and_then(|frame| current.prepare_video(frame, &mut receipts.finished));
        current.has_frame |= frame.is_some();
        current.state.can_step_frames = current.can_step_frames();
        if frame.is_some() && current.state.can_step_frames {
            current.color.frame(&client);
        }
        if !receipts.adjusting() {
            current.state.video_adjustments = current.observed_adjustments();
        }
        current
            .decoder
            .publish(&mut current.state, receipts.decoder_action());
        current.check_wait(visible, &mut waiting, Instant::now())?;
        was_visible = visible;
        // Unpublished receipts must not spin the pump while audio is down.
        let completed = receipts.finished.len() > prior;
        // Keep the last visible frame and caption while mpv fills and
        // confirms the original PTS, including a possible cache miss.
        if !receipts.staging_line()
            && let Some(mut update) =
                current.update(id, before, frame, video, &mut receipts.finished)
        {
            if renderer.sync && !update.state.paused {
                clock.stamp(&mut update, renderer.target_ns);
            }
            if let Some(resume) = recovery.take() {
                resume.verify()?;
                if !update.state.paused
                    || update.state.ended
                    || !update.state.can_step_frames
                    || update.state.position.abs_diff(resume.position())
                        > Duration::from_millis(250)
                    || !matches!(update.frame, Some(Frame::Bgra { .. }))
                {
                    return Err(Error::Render);
                }
            }
            shared.publish(Ok(update));
            notify(&current);
        }
        // Both callbacks and the command sender unpark this one worker.
        // Retain an opening deadline even when no event arrives.
        if !completed && !changed {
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
    receipts.cancel_line(&client);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use iris_core::VideoAction;

    pub(super) fn audio_tracks(ids: &[u32]) -> Value {
        Value::Tracks(
            ids.iter()
                .map(|&id| iris_mpv::Track {
                    kind: TrackKind::Audio,
                    id,
                    language: String::new(),
                    title: String::new(),
                })
                .collect(),
        )
    }

    #[test]
    fn reused_audio_ids_refresh_names_and_revoke_old_choices() {
        let mut observed = Observed::default();
        let list = |language: &str, title: &str| {
            let Value::Tracks(mut tracks) = audio_tracks(&[1, 7]) else {
                unreachable!()
            };
            tracks[1].language = language.to_owned();
            tracks[1].title = title.to_owned();
            Value::Tracks(tracks)
        };
        observed.property("aid", Value::Str("1".into()));
        observed.property("track-list", list("EN", "Commentary"));
        let original = observed.state.audio.unwrap();
        let choice = Action::SelectAudio(AudioTrack {
            ordinal: 2,
            ..original
        });
        observed.property("track-list", list("en", " Commentary "));
        assert_eq!(observed.audio_target(choice), Some(7));
        observed.property("track-list", list("ja", "Original"));
        let track = &observed.audio_names[1];
        assert_eq!(track.language.as_deref(), Some("ja"));
        assert_eq!(track.title.as_deref(), Some("Original"));
        assert_eq!(observed.audio_target(choice), None);
        assert_eq!(observed.audio_target(Action::CycleAudio), Some(7));
        observed.property("track-list", list("en", "Commentary"));
        assert_eq!(observed.audio_target(choice), None);
    }

    #[test]
    fn chapter_index_and_count_may_arrive_in_either_order() {
        let mut current = Observed::default();
        let ch = |ordinal, count| Some(Chapter { ordinal, count });
        current.property("chapter", Value::Int(-1));
        assert_eq!(current.state.chapter, None);
        current.property("chapter-list/count", Value::Int(3));
        assert_eq!(current.state.chapter, ch(0, 3));
        for invalid in [
            Value::None,
            Value::Int(-2),
            Value::Int(3),
            Value::Int(i64::MAX),
        ] {
            current.property("chapter", invalid);
            assert_eq!(current.state.chapter, None);
        }
        current.property("chapter", Value::Int(2));
        assert_eq!(current.state.chapter, ch(3, 3));
        current.property("chapter-list/count", Value::Int(2));
        assert_eq!(current.state.chapter, None);
        current.property("chapter", Value::Int(1));
        assert_eq!(current.state.chapter, ch(2, 2));
        current.property("chapter-list/count", Value::None);
        assert_eq!(current.state.chapter, None);
    }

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
        let client = Arc::new(open(100.into()).unwrap());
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
            assert!(
                update
                    .receipts
                    .iter()
                    .all(|r| matches!(r, Receipt::Applied(_)))
            );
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
            let Some(sync) = update.stats.av_sync_ms else {
                return;
            };
            let base = (track * 1000) as f64;
            let earliest = base + (start / 1000) as f64;
            if !(earliest..=base + 5.).contains(&peak) {
                return;
            }
            eprintln!(
                "playing audio track={track} seeks={progress} time={}ms avsync={sync}ms decoded peak={peak}",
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
            100.into(),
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
        let mut client = open(100.into()).expect("isolated libmpv initialization");
        assert!(client.bind_event_thread().is_err());
    }

    #[test]
    fn initial_mute_and_gain_are_applied_before_loading() {
        let client = open(AudioLevels {
            volume: 20,
            muted: true,
            volume_boost: false,
        })
        .unwrap();
        assert_eq!(client.get_property_string("mute").unwrap(), "yes");
        assert_eq!(client.get_property_f64("volume-max").unwrap(), 100.);
        let raw = client.get_property_f64("volume").unwrap();
        assert!((raw - 58.480_354_764).abs() < 1e-4, "mpv gain {raw}");
    }

    #[test]
    fn audio_only_does_not_wait_for_a_video_frame() {
        use crate::Playback;
        use iris_core::Session;
        use std::sync::mpsc;

        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("silence.wav");
        std::fs::write(&path, subtitles::playback_test::tagged_audio()).unwrap();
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
        let client = Arc::new(open(0.into()).unwrap());
        let handle = RenderHandle::new(client);
        let mut renderer = Renderer::new(handle, crate::VideoOutput::Software).unwrap();
        assert!(
            renderer
                .present(Some((320, 180)), true, Instant::now())
                .unwrap()
                .is_none()
        );
        let mut input = Observed {
            loaded: true,
            width: 320,
            height: 180,
            ..Observed::default()
        };
        assert!(!input.ready() && !input.can_step_frames());
        input.has_frame = true;
        assert!(input.ready() && input.can_step_frames());
        input.property("current-tracks/video/image", Value::Flag(true));
        assert!(!input.can_step_frames(), "cover art is not timed video");
    }

    #[test]
    fn an_undrawn_picture_keeps_its_geometry_and_time_when_clock_updates_merge() {
        let id = iris_core::Session::default().begin().unwrap();
        let shared = Shared::new(crate::VideoOutput::Software);
        let mut transform = Transform::default();
        transform.apply(VideoAction::RotateClockwise);
        let video = transform.layout(3, 2, 0);
        let upd = |frame, video: Option<VideoLayout>, sec| {
            let state = State {
                position: Duration::from_secs(sec),
                ..State::default()
            };
            Ok(Update {
                state,
                frame_position: video.map(|_| state.position),
                frame,
                video,
                ..Update::empty(id)
            })
        };
        shared.publish(upd(
            Some(Frame::Bgra {
                width: 2,
                height: 3,
                bgra: vec![0; 24],
            }),
            video,
            1,
        ));
        shared.publish(upd(None, None, 2));
        let merged = shared.latest.lock().unwrap().take().unwrap().unwrap();
        assert!(merged.frame.is_some());
        assert_eq!(merged.frame_position, Some(Duration::from_secs(1)));
        assert_eq!(
            (merged.video, merged.state.position),
            (video, Duration::from_secs(2))
        );
    }

    #[test]
    fn a_real_output_observation_keeps_reselection_live_without_a_clock_tick() {
        let mut session = iris_core::Session::default();
        let id = session.begin().unwrap();
        let mut cur = Observed {
            loaded: true,
            no_video: true,
            aid: Some(1),
            audio_samples: true,
            ..Observed::default()
        };
        let (mut out, now) = (audio_output::AudioOutput::default(), Instant::now());
        let feed = |c: &mut Observed, o: &mut audio_output::AudioOutput, k: &str, v: Value| {
            let ev = Event::PropertyChange {
                id: 12,
                name: k.into(),
                value: v,
            };
            o.observe(&ev, now);
            c.event(ev).unwrap();
            c.refresh_output(o.snapshot());
        };
        for (k, v) in [
            ("audio-device", Value::Str("auto".into())),
            ("audio-out-params/channels", Value::Str("stereo".into())),
            ("audio-out-params/samplerate", Value::Int(48000)),
            ("audio-out-params/format", Value::Str("float".into())),
            ("current-ao", Value::Str("null".into())),
        ] {
            feed(&mut cur, &mut out, k, v);
        }
        assert!(!cur.had_output && cur.state.output_menu.is_none());
        let mut since = Some(now);
        feed(&mut cur, &mut out, "current-ao", Value::None);
        assert_eq!(
            cur.check_wait(true, &mut since, now + Duration::from_secs(16)),
            Err(Error::Audio)
        );

        feed(
            &mut cur,
            &mut out,
            "current-ao",
            Value::Str("wasapi".into()),
        );
        let (mut done, before) = (Vec::new(), (true, cur.state));
        let first = cur.update(id, before, None, None, &mut done).unwrap();
        assert_eq!(first.output.status, OutputStatus::Ready);
        assert!(session.observe(id, first.state));
        assert!(cur.update(id, before, None, None, &mut done).is_none());
        feed(&mut cur, &mut out, "current-ao", Value::None);
        assert!(!cur.ready() && cur.can_publish());
        cur.check_wait(true, &mut since, now + Duration::from_secs(32))
            .unwrap();
        assert!(since.is_none());
        let lost = cur.update(id, before, None, None, &mut done).unwrap();
        assert!(lost.output.status == OutputStatus::Reselect && lost.output.actual.is_none());
        assert!(session.observe(id, lost.state));
        let req = iris_core::audio_output::OutputRequest {
            device: lost.output.devices[0].choice,
            policy: lost.output.policy,
        };
        assert!(session.command(Action::AudioOutput(req)).is_some());
        assert_eq!(lost.state.position, first.state.position);
    }

    #[test]
    fn audio_outage_defers_all_receipts_until_the_next_usable_observation() {
        let mut session = iris_core::Session::default();
        let id = session.begin().unwrap();
        let mut cur = Observed {
            loaded: true,
            no_video: true,
            aid: Some(1),
            audio_samples: true,
            audio_output: true,
            ..Observed::default()
        };
        assert!(session.observe(id, cur.state));
        let muted = session.command(Action::Mute(true)).unwrap();
        let speed = session.command(Action::SpeedPercent(125)).unwrap();
        let before = (true, cur.state);
        cur.property("current-ao", Value::None);
        let mut done = vec![Receipt::Rejected(muted)];
        assert!(cur.update(id, before, None, None, &mut done).is_none());
        done.push(Receipt::Rejected(speed));
        assert!(cur.update(id, before, None, None, &mut done).is_none());
        cur.property("current-ao", Value::Str("null".into()));
        let update = cur.update(id, before, None, None, &mut done).unwrap();
        assert_eq!(update.receipts, [muted, speed].map(Receipt::Rejected));
        assert!(done.is_empty() && cur.update(id, before, None, None, &mut done).is_none());
    }

    #[test]
    fn video_geometry_excludes_unknown_tracks_stills_covers_and_audio() {
        let mut input = Observed {
            loaded: true,
            width: 1920,
            height: 1080,
            ..Observed::default()
        };
        assert!(input.layout().is_none());
        input.property("current-tracks/video/image", Value::Flag(false));
        input.property("current-tracks/video/albumart", Value::Flag(true));
        input.has_frame = true;
        assert!(!input.can_step_frames() && input.layout().is_none());
        input.property("current-tracks/video/image", Value::Flag(true));
        input.property("current-tracks/video/albumart", Value::Flag(false));
        assert!(input.layout().is_none());
        input.property("current-tracks/video/image", Value::Flag(false));
        assert!(input.layout().is_some() && input.can_step_frames());
        input.property("video-out-params/rotate", Value::Int(90));
        assert_eq!(input.render_size((1280, 720), true), Some((720, 405)));
        assert_eq!(input.render_size((3840, 2160), false), Some((1080, 1920)));
        input.transform.apply(VideoAction::RotateCounterclockwise);
        assert_eq!(input.render_size((1280, 720), true), Some((1280, 720)));
        assert_eq!(input.render_size((3840, 2160), false), Some((1080, 1920)));
        input.property("vid", Value::Str("no".into()));
        assert!(input.layout().is_none());
    }

    #[test]
    fn rejected_orientation_resets_only_the_picture() {
        let mut session = iris_core::Session::default();
        let id = session.begin().unwrap();
        assert!(session.observe(id, State::default()));
        let rotate = session
            .command(Action::Video(VideoAction::RotateClockwise))
            .unwrap();
        let second = session.command(rotate.action()).unwrap();
        let speed = session.command(Action::SpeedPercent(175)).unwrap();
        let mut input = Observed {
            loaded: true,
            has_frame: true,
            image: Some(false),
            cover: Some(false),
            width: 3,
            height: 2,
            pending_video: vec![rotate, second],
            ..Observed::default()
        };
        input.state.paused = true;
        input.state.position = Duration::from_secs(5);
        let clock = input.state;
        input.transform.apply(VideoAction::RotateClockwise);
        let mut done = vec![Receipt::Rejected(speed)];
        let mut frame = Frame::Bgra {
            width: 3,
            height: 2,
            bgra: vec![0; 4],
        };
        assert!(
            !input
                .prepare_video(&mut frame, &mut done)
                .unwrap()
                .adjusted()
        );
        assert_eq!(done, [speed, rotate, second].map(Receipt::Rejected));
        assert!(input.state == clock && input.ready() && !input.layout().unwrap().adjusted());
    }

    #[test]
    fn oversized_and_missing_metadata_cannot_drive_allocations() {
        let mut input = Observed {
            loaded: true,
            ..Observed::default()
        };
        assert_eq!(input.size((1280, 720)), None);
        (input.width, input.height) = (i64::MAX, i64::MAX);
        assert_eq!(input.size((1280, 720)), Some((720, 720)));
        input.height = 1;
        assert_eq!(input.size((1280, 720)), Some((1280, 1)));
        input.property("duration", Value::Double(f64::INFINITY));
        input.property("time-pos", Value::Double(f64::NAN));
        assert_eq!(input.state, State::default());
    }

    #[test]
    fn audio_only_requires_decoded_samples_and_an_output() {
        let mut obs = Observed::default();
        obs.event(Event::FileLoaded).unwrap();
        obs.property("vid", Value::Str("no".into()));
        obs.property("aid", Value::Str("1".into()));
        assert!(!obs.ready());
        obs.property("current-ao", Value::Str("null".into()));
        assert!(!obs.ready());
        obs.property("audio-params/samplerate", Value::Int(16000));
        assert!(obs.ready());
        let now = Instant::now();
        let (mut since, later) = (Some(now), now + Duration::from_secs(60));
        obs.check_wait(true, &mut since, later).unwrap();
        assert!(since.is_none());
        obs.property("current-ao", Value::None);
        assert!(!obs.ready());
        obs.check_wait(false, &mut since, later).unwrap();
        assert_eq!(
            obs.check_wait(false, &mut since, later + Duration::from_secs(15)),
            Err(Error::Audio)
        );
        obs.property("vid", Value::Str("1".into()));
        obs.has_frame = true;
        assert!(obs.ready(), "a silent video needs no audio device");
    }

    #[test]
    fn av_sync_requires_both_streams_and_a_fresh_measurement_after_reconfiguration() {
        let mut current = Observed {
            loaded: true,
            has_frame: true,
            audio_samples: true,
            audio_output: true,
            aid: Some(1),
            ..Observed::default()
        };
        for event in [Event::Seek, Event::AudioReconfig, Event::VideoReconfig] {
            current.property("avsync", Value::Double(-0.0135));
            assert_eq!(current.stats().av_sync_ms, Some(-14));
            current.event(event).unwrap();
            assert_eq!(current.stats().av_sync_ms, None);
        }
        current.property("avsync", Value::Double(0.027));
        current.property("aid", Value::Str("2".into()));
        assert_eq!(current.stats().av_sync_ms, None);
        current.property("avsync", Value::Double(0.027));
        current.property("current-ao", Value::None);
        current.property("current-ao", Value::Str("null".into()));
        assert_eq!(current.stats().av_sync_ms, None);
        current.property("avsync", Value::Double(f64::NAN));
        assert_eq!(current.stats().av_sync_ms, None);
        current.property("avsync", Value::Double(0.027));
        assert_eq!(current.stats().av_sync_ms, Some(27));
        current.cover = Some(true);
        assert_eq!(current.stats().av_sync_ms, None);
    }

    #[test]
    fn dropped_frame_and_audio_active_stats_track_real_properties() {
        let id = iris_core::Session::default().begin().unwrap();
        let mut obs = Observed {
            loaded: true,
            has_frame: true,
            ..Observed::default()
        };
        assert_eq!(obs.stats(), PlaybackStats::default());
        obs.property("frame-drop-count", Value::Int(-3));
        obs.property("decoder-frame-drop-count", Value::Int(-1));
        assert!(
            obs.stats().vo_dropped_frames.is_none() && obs.stats().decoder_dropped_frames.is_none()
        );
        obs.property("frame-drop-count", Value::Int(2));
        obs.property("decoder-frame-drop-count", Value::Int(5));
        assert_eq!(
            (
                obs.stats().vo_dropped_frames,
                obs.stats().decoder_dropped_frames
            ),
            (Some(2), Some(5))
        );
        assert!(!obs.stats().audio_active);
        obs.property("aid", Value::Str("1".into()));
        obs.property("current-ao", Value::Str("coreaudio".into()));
        assert!(!obs.stats().audio_active);
        obs.property("audio-params/samplerate", Value::Int(48_000));
        assert!(obs.stats().audio_active);
        let (mut done, before) = (Vec::new(), (true, obs.state));
        let u = obs.update(id, before, None, None, &mut done).unwrap();
        assert_eq!(
            u.stats,
            PlaybackStats {
                vo_dropped_frames: Some(2),
                decoder_dropped_frames: Some(5),
                audio_active: true,
                av_sync_ms: None
            }
        );
        assert!(obs.update(id, before, None, None, &mut done).is_none());
        obs.property("frame-drop-count", Value::Int(3));
        assert_eq!(
            obs.update(id, before, None, None, &mut done)
                .unwrap()
                .stats
                .vo_dropped_frames,
            Some(3)
        );
        obs.property("current-ao", Value::None);
        assert!(
            !obs.update(id, before, None, None, &mut done)
                .unwrap()
                .stats
                .audio_active
        );
        obs.property("speed", Value::Double(0.001));
        assert_eq!(obs.state.speed_percent, 1);
    }

    #[test]
    #[ignore = "manual timing benchmark"]
    fn bench_hotspot_subtitles_pump_and_4k_geometry() {
        use crate::SubtitleTrack;
        use iris_base::rt::CancelToken;
        use iris_core::{Session, SubtitleAction, SubtitleSlot};
        use std::{fmt::Write as _, hint::black_box};

        fn ms_of(f: impl FnOnce()) -> f64 {
            let t = Instant::now();
            f();
            t.elapsed().as_secs_f64() * 1000.0
        }
        let (mut srt, mut lrc, mut ass) = (
            String::new(),
            String::new(),
            String::from("[Script Info]\n[Events]\n"),
        );
        for i in 0..50_000_u64 {
            let (s, e) = (i * 1000, i * 1000 + 900);
            let (sh, sm, ss, sms) = (s / 3_600_000, (s / 60_000) % 60, (s / 1000) % 60, s % 1000);
            let (eh, em, es, ems) = (e / 3_600_000, (e / 60_000) % 60, (e / 1000) % 60, e % 1000);
            let _ = writeln!(
                srt,
                "{}\n{sh:02}:{sm:02}:{ss:02},{sms:03} --> {eh:02}:{em:02}:{es:02},{ems:03}\nCue line {i}\n",
                i + 1
            );
            let _ = writeln!(lrc, "[{:02}:{ss:02}.{:02}]V{i}", s / 60_000, sms / 10);
            let _ = writeln!(
                ass,
                "Dialogue: 0,{sh}:{sm:02}:{ss:02}.{:02},{eh}:{em:02}:{es:02}.{:02},Default,,0,0,0,,Dialogue text {i}",
                sms / 10,
                ems / 10
            );
        }
        let mut srt_track = None;
        let srt_ms = ms_of(|| srt_track = SubtitleTrack::parse("srt", black_box(&srt)));
        let srt_track = srt_track.unwrap();
        let lrc_ms = ms_of(|| {
            black_box(SubtitleTrack::parse("lrc", black_box(&lrc)).unwrap());
        });
        let ass_ms = ms_of(|| {
            black_box(SubtitleTrack::parse("ass", black_box(&ass)).unwrap());
        });
        let ranges: Vec<_> = srt_track.subrip_cues().unwrap().map(|(r, _)| r).collect();
        let linear_500k_ms = 1000.0
            * ms_of(|| {
                (0..500_i64).for_each(|k| {
                    black_box(
                        ranges
                            .iter()
                            .rposition(|r| r.contains(&black_box(k * 99_991 % 50_000_000))),
                    );
                })
            });
        let bsearch_500k_ms = ms_of(|| {
            (0..500_000_i64).for_each(|k| {
                black_box(srt_track.visible_subrip_cue(black_box((k * 99_991) % 50_000_000)));
            })
        });
        let lookup_500k_ms = ms_of(|| {
            (0..500_000_i64).for_each(|k| {
                black_box(srt_track.visible_subrip_cue(black_box(k * 16)));
            })
        });

        let (srt_32k, lrc_32k) = (
            srt.find("\n32001\n").unwrap() + 1,
            lrc.find("V32000\n").unwrap() - 10,
        );
        let run_pump = |audio_only: bool, with_subs: bool| {
            let mut s = Session::default();
            let (id, input) = (s.begin().unwrap(), subtitles::SubtitleInput::default());
            assert!(s.observe(id, State::default()));
            let mut obs = Observed {
                loaded: true,
                no_video: audio_only,
                has_frame: !audio_only,
                aid: Some(1),
                audio_samples: true,
                audio_output: true,
                subtitles: subtitles::Subtitles::new(id, input.clone()),
                ..Observed::default()
            };
            if with_subs {
                for (slot, ext, src) in [
                    (SubtitleSlot::Primary, "srt", &srt[..srt_32k]),
                    (SubtitleSlot::Secondary, "lrc", &lrc[..lrc_32k]),
                ] {
                    let cmd = s
                        .command(Action::Subtitle(SubtitleAction::Attach(slot)))
                        .unwrap();
                    input
                        .enqueue(cmd, SubtitleTrack::parse(ext, src).unwrap(), || Ok(()))
                        .unwrap();
                    assert!(obs.subtitles.apply(cmd));
                }
            }
            let mut done = Vec::new();
            ms_of(|| {
                (0..100_000_u64).for_each(|k| {
                    let before = (obs.can_publish(), obs.state);
                    obs.property("time-pos", Value::Double((k as f64) * 0.016));
                    black_box(obs.update(id, before, None, None, &mut done));
                })
            })
        };
        let (pump_def_ms, pump_vid_ms, pump_aud_ms) = (
            run_pump(false, false),
            run_pump(false, true),
            run_pump(true, true),
        );

        let jpeg_16mb: Vec<u8> = (0..(16 << 20))
            .map(|i| ((i * 73 + 19) % 251) as u8)
            .collect();
        let jpeg_old_ms = ms_of(|| {
            (0..5).for_each(|_| {
                assert!(
                    !black_box(&jpeg_16mb)
                        .windows(4)
                        .any(|p| p == b"\xff\xd9\xff\xd8")
                )
            })
        });
        let jpeg_scan_ms = ms_of(|| {
            (0..5).for_each(|_| assert!(!still::has_second_jpeg_frame(black_box(&jpeg_16mb))))
        });

        let (w4k, h4k, stop) = (3840_u32, 2160_u32, CancelToken::new());
        let raw_4k: Vec<u8> = (0..(w4k as usize * h4k as usize * 4))
            .map(|i| ((i * 31 + 17) & 0xFF) as u8)
            .collect();
        let mut px = still::Pixels {
            size: (w4k, h4k),
            reduced_from: None,
            orientation: 1,
            raw: raw_4k,
        };
        let frame_alloc_ms = ms_of(|| {
            (0..20).for_each(|_| {
                black_box(black_box(&px).frame(&stop).unwrap());
            })
        });
        let into_hot_ms = ms_of(|| {
            (0..20).for_each(|_| {
                let next = std::mem::replace(
                    &mut px,
                    still::Pixels {
                        size: (w4k, h4k),
                        reduced_from: None,
                        orientation: 1,
                        raw: Vec::new(),
                    },
                );
                px.raw = match black_box(next).into_frame(&stop).unwrap() {
                    Frame::Bgra { bgra, .. } => black_box(bgra),
                    #[cfg(target_os = "macos")]
                    Frame::Surface(_) => unreachable!(),
                };
            })
        });
        let mut buf = px.raw;
        let resample_ms = ms_of(|| {
            (0..10).for_each(|_| {
                black_box(
                    still::thumbnail::resample((w4k, h4k), black_box(&buf), (160, 90), || false)
                        .unwrap(),
                );
            })
        });

        let (mut vflip, mut cw) = (Transform::default(), Transform::default());
        vflip.apply(VideoAction::FlipVertical);
        cw.apply(VideoAction::RotateClockwise);
        let vflip_layout = vflip.layout(i64::from(w4k), i64::from(h4k), 0).unwrap();
        let vflip_ms = ms_of(|| {
            (0..20).for_each(|_| {
                assert!(vflip_layout.orient_bgra(&mut { w4k }, &mut { h4k }, black_box(&mut buf)))
            })
        });
        let (mut rw, mut rh) = (w4k, h4k);
        let rot90_ms = ms_of(|| {
            (0..10).for_each(|_| {
                assert!(
                    cw.layout(i64::from(rw), i64::from(rh), 0)
                        .unwrap()
                        .orient_bgra(&mut rw, &mut rh, black_box(&mut buf))
                )
            })
        });

        let (cw1080, ch1080) = (1920_u32, 1080_u32);
        let mut canvas = still::Pixels {
            size: (cw1080, ch1080),
            reduced_from: None,
            orientation: 1,
            raw: vec![128_u8; (cw1080 * ch1080 * 4) as usize],
        };
        let patch_bytes: Vec<u8> = (0..(cw1080 * ch1080 * 4) as usize)
            .map(|i| if i % 4 == 3 { 255 } else { (i & 0xFF) as u8 })
            .collect();
        let mut backup = Vec::new();
        let compose_ms = ms_of(|| {
            (0..30_u32).for_each(|i| {
                let p = still::Patch {
                    origin: (0, 0),
                    size: (cw1080, ch1080),
                    channels: 4,
                    stride: (cw1080 as usize) * 4,
                    bytes: black_box(&patch_bytes),
                    over: i % 2 == 0,
                    dispose: png::DisposeOp::Previous,
                };
                black_box(p.render(&mut canvas, &mut backup, &stop).unwrap());
            })
        });
        eprintln!(
            "[BENCH iris-media] srt_50k={srt_ms:.3}ms | lrc_50k={lrc_ms:.3}ms | ass_50k={ass_ms:.3}ms | lookup_500k: linear={linear_500k_ms:.1}ms -> bsearch={bsearch_500k_ms:.3}ms -> cursor={lookup_500k_ms:.3}ms | pump_100k_def={pump_def_ms:.3}ms | pump_100k_video={pump_vid_ms:.3}ms | pump_100k_audio={pump_aud_ms:.3}ms | jpeg_16mb_x5_old={jpeg_old_ms:.3}ms -> jpeg_16mb_x5={jpeg_scan_ms:.3}ms | frame_4k_x20={frame_alloc_ms:.3}ms -> into_4k_x20={into_hot_ms:.3}ms | resample_4k_x10={resample_ms:.3}ms | vflip_4k_x20={vflip_ms:.3}ms | rot90_4k_x10={rot90_ms:.3}ms | compose_1080p_x30={compose_ms:.3}ms"
        );
    }
}
