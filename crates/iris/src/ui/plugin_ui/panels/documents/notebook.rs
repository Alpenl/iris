//! Native tools are scoped to a live document and an explicit user gesture.
//! The plugin sees submitted Markdown and opaque references, never a path or a frame buffer.
use super::*;
use anyhow::{Context as _, Result as AnyResult, ensure};
use iris_api::{
    MarkdownOptions,
    v2::{Capability, Generation},
};
use iris_base::rt::CancelToken;
use iris_core::{
    media_uri::MediaUri,
    player::{TrackKind, VideoFrame},
};
use iris_plugin_host::speech::{
    SpeechEndpoint,
    minutes::{Line, Record},
    voices::Voices,
};
use std::path::Path;
use std::sync::Arc;

pub(in crate::ui::plugin_ui) mod minutes;

pub(super) use crate::ui::kit::text_buffer::markdown::digest;
pub(super) fn asset_dir(shell: &WindowShell, d: &Document) -> Option<PathBuf> {
    let mount = shell.panels.mounts.get(&d.mount()?)?;
    let (key, _) = d.info.content.document()?;
    Some(
        mount
            .layout_file
            .as_ref()?
            .with_extension("attachments")
            .join(digest(key.as_bytes())),
    )
}

fn encode_frame(frame: VideoFrame) -> AnyResult<Vec<u8>> {
    let image = image::RgbaImage::from_raw(frame.width, frame.height, frame.rgba)
        .context("invalid pixels")?;
    let mut image = image::DynamicImage::ImageRgba8(image);
    if image.width() > 1600 || image.height() > 1000 {
        image = image.thumbnail(1600, 1000);
    }
    let mut encoded = vec![];
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut encoded, 89)
        .encode_image(&image.to_rgb8())?;
    ensure!(encoded.len() <= 4 * 1024 * 1024, "attachment too large");
    Ok(encoded)
}

fn store_frame(dir: &Path, bytes: &[u8]) -> AnyResult<String> {
    let name = digest(bytes);
    let file = dir.join(format!("{name}.jpg"));
    fs_util::create_parent(&file)?;
    let _lock = fs_util::lock_file_with_timeout(&dir.join(".lock"), Duration::from_millis(300))?;
    if let Some(prior) = fs_util::read_regular_file_bounded(&file, 4 * 1024 * 1024)? {
        ensure!(prior == bytes, "attachment conflict");
        return Ok(name);
    }
    let mut size = bytes.len() as u64;
    for entry in std::fs::read_dir(dir)? {
        size = size.saturating_add(entry?.metadata()?.len());
        ensure!(size <= 128 * 1024 * 1024, "attachment budget full");
    }
    fs_util::atomic_write_private(&file, bytes)?;
    Ok(name)
}

fn stamp(ms: u64) -> String {
    format!(
        "{:02}:{:02}:{:02}.{:03}",
        ms / 3600000,
        ms / 60000 % 60,
        ms / 1000 % 60,
        ms % 1000
    )
}
fn anchor(ms: u64, media: &str) -> String {
    format!("[{}](#t={ms}&media={media})", stamp(ms))
}
fn quote(s: &str) -> String {
    format!("> {}", escape(s, "\n> "))
}
/// Plain text as Markdown, with `line` for every line break.
fn escape(s: &str, line: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        if c == '\n' {
            out.push_str(line);
            continue;
        }
        if c.is_ascii_punctuation() {
            out.push('\\');
        }
        if !c.is_control() {
            out.push(c);
        }
    }
    out
}

#[derive(Default)]
pub(super) struct Notebook {
    job: Option<Job>,
    consent: Option<Clip>,
    lines: Vec<Line>,
    /// What the speakers of the lines are called.
    people: Vec<String>,
    line_media: Option<String>,
    message: Option<&'static str>,
    minutes: minutes::Minutes,
}
impl Notebook {
    fn busy(&self) -> bool {
        self.job.is_some() || self.minutes.saving
    }
}
#[cfg(any(debug_assertions, feature = "devtools"))]
impl Notebook {
    pub(super) fn diagnostics(&self) -> String {
        format!(
            r#""working":{},"consent":{},"lines":{},{}"#,
            self.job.is_some(),
            self.consent.is_some(),
            self.lines.len(),
            self.minutes.diagnostics(),
        )
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Work {
    /// Reads the picture or the sound of the media.
    Media,
    Summarize,
    /// Restates one conclusion or action.
    Revise,
}
struct Job {
    cancel: CancelToken,
    source: Source,
    work: Work,
    _task: gpui::Task<()>,
}
impl Drop for Job {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}
#[derive(Clone)]
struct Source {
    generation: Generation,
    load: u64,
    track: Option<i64>,
    /// The whole transcript and its summary keep running while the viewer seeks or the
    /// panel is out of sight. Everything else ends with the view that started it.
    background: bool,
    media: String,
}
impl Source {
    fn same_track(&self, other: &Self) -> bool {
        self.load == other.load
            && self.generation.media == other.generation.media
            && self.generation.context == other.generation.context
            && self.track == other.track
            && self.media == other.media
    }
}
#[derive(Clone)]
struct Clip {
    source: Source,
    path: PathBuf,
    services: Vec<SpeechEndpoint>,
    selected: usize,
    start: f64,
    end: f64,
    mode: TranscriptionMode,
}
struct Cursor {
    revision: u64,
    range: Range<usize>,
}

impl WindowShell {
    /// What a user gesture may do: the document is on screen and nothing covers it.
    fn note_access(&self, id: Id, cap: Capability) -> Option<MarkdownOptions> {
        let d = self.panels.docs.get(&id)?;
        self.panel_key_visible(&d.key)
            .then(|| self.note_grant(id, cap))
            .flatten()
    }
    /// What a task already confirmed by the user may keep doing, on screen or not.
    fn note_grant(&self, id: Id, cap: Capability) -> Option<MarkdownOptions> {
        let d = self.panels.docs.get(&id)?;
        if d.orphan
            || self.settings().privacy_mode
            || !self.playback_view().is_loaded()
            || self.media_load_pending()
        {
            return None;
        }
        let host = self.plugins().window();
        let live = host.document(id).ok()?;
        host.precheck_capability(live.plugin(), cap).ok()?;
        host.precheck_capability(live.plugin(), Capability::ReadState)
            .ok()?;
        let opts = live.markdown?;
        (match cap {
            Capability::ControlPlayback => opts.time_links,
            Capability::InsertVideoFrame => opts.video_frame,
            Capability::ReadSubtitleCue => opts.subtitle_cue,
            Capability::TranscribeAudio => opts.transcription,
            _ => false,
        })
        .then_some(opts)
    }
    fn note_media(&self, id: Id) -> Option<String> {
        self.media_key(id, &self.playback_view().current_media_uri()?)
    }
    /// How time links in one document name a media file without giving its path away.
    fn media_key(&self, id: Id, media: &MediaUri) -> Option<String> {
        let d = self.panels.docs.get(&id)?;
        let path = asset_dir(self, d)?;
        let uri = media.to_uri_string();
        let mut key = path.as_os_str().as_encoded_bytes().to_vec();
        key.extend_from_slice(uri.as_bytes());
        Some(digest(&key))
    }
    fn note_source(&self, id: Id, audio: bool, background: bool) -> Option<Source> {
        let cap = if audio {
            Capability::TranscribeAudio
        } else {
            Capability::InsertVideoFrame
        };
        if background {
            self.note_grant(id, cap)?;
        } else {
            self.note_access(id, cap)?;
        }
        let track = if audio {
            Some(
                self.playback_view()
                    .selected_track(TrackKind::Audio)
                    .filter(|t| !t.external)?
                    .id,
            )
        } else {
            None
        };
        Some(Source {
            generation: self.plugins().window().generation(),
            load: self.playback().load_generation(),
            track,
            background,
            media: self.note_media(id)?,
        })
    }
    fn same_source(&self, id: Id, s: &Source) -> bool {
        self.note_source(id, s.track.is_some(), s.background)
            .is_some_and(|now| {
                now.same_track(s) && (s.background || now.generation.seek == s.generation.seek)
            })
    }
    pub(super) fn note_seek(&mut self, id: Id, ms: u64, key: Option<&str>, cx: &mut Context<Self>) {
        let seconds = ms as f64 / 1000.;
        let st = self.playback_view().state();
        if self.note_access(id, Capability::ControlPlayback).is_none()
            || key.is_some_and(|k| self.note_media(id).as_deref() != Some(k))
            || !self.workbench_seekable()
            || seconds > st.duration
        {
            self.show_error_toast("无法跳转，请确认已打开对应视频且允许定位", cx);
            return;
        }
        self.commit_workbench_seek(seconds, cx);
    }
    fn note_cursor(&self, id: Id) -> Option<Cursor> {
        let d = self.panels.docs.get(&id)?;
        let field = self.text_inputs.form_fields.get(&d.key)?;
        let revision = d.revision(self);
        (revision != 0
            && field.marked_range.is_none()
            && matches!(d.info.content, Content::Editor { .. }))
        .then(|| Cursor {
            revision,
            range: field.selected_range.clone(),
        })
    }
    fn insert_note(&mut self, id: Id, cursor: Option<Cursor>, value: &str, cx: &mut Context<Self>) {
        let applied = cursor.is_some_and(|c| {
            if value.len() > iris_api::TEXT_EDIT_BYTES
                || self.note_access(id, Capability::ControlPlayback).is_none()
            {
                return false;
            }
            let Some(d) = self.panels.docs.get(&id) else {
                return false;
            };
            let Some(field) = self.text_inputs.form_fields.get_mut(&d.key) else {
                return false;
            };
            let value = if field.text().get(..c.range.start).is_some_and(|prefix| {
                prefix.is_empty()
                    || prefix.strip_suffix('\n').is_some_and(|s| {
                        !s.rsplit('\n').next().unwrap_or_default().starts_with("> ")
                    })
            }) {
                value.strip_prefix('\n').unwrap_or(value)
            } else {
                value
            };
            insert_selection(field, c.revision, &c.range, value).is_ok()
        });
        if applied {
            self.update_limits();
            self.schedule_change(id, cx);
        } else {
            self.show_error_toast("未插入，选区、文档或可用容量已变化", cx);
        }
        self.notify_ui(cx);
    }
    fn note_timestamp(&mut self, id: Id, subtitle: bool, cx: &mut Context<Self>) {
        let Some(media) = self.note_media(id) else {
            self.show_error_toast("请先打开媒体", cx);
            return;
        };
        let view = self.playback_view();
        let ms = (view.state().time_pos * 1000.).round() as u64;
        let mut value = format!("{} ", anchor(ms, &media));
        if subtitle {
            let Some(cue) = self
                .note_access(id, Capability::ReadSubtitleCue)
                .and_then(|_| view.current_sub_text())
                .map(str::trim)
                .filter(|s| !s.is_empty() && s.len() <= 8192)
            else {
                self.show_error_toast("当前没有可摘录的文字字幕", cx);
                return;
            };
            value = format!("\n{value}\n{}\n\n", quote(cue));
        }
        self.insert_note(id, self.note_cursor(id), &value, cx);
    }
    fn note_capture(&mut self, id: Id, cx: &mut Context<Self>) {
        let Some(doc) = self.panels.docs.get(&id) else {
            return;
        };
        let (Some(source), Some(dir), Some(cursor)) = (
            self.note_source(id, false, false),
            asset_dir(self, doc),
            self.note_cursor(id),
        ) else {
            self.show_error_toast("当前画面或笔记不可用", cx);
            return;
        };
        let capture = self.playback().frame_capture();
        let cancel = CancelToken::default();
        let signal = cancel.clone();
        let worker = cx.background_executor().spawn(async move {
            let frame = capture.capture()?;
            let ms = (frame.pts * 1000.).round() as u64;
            let data = encode_frame(frame)?;
            ensure!(!signal.is_cancelled(), "cancelled");
            Ok::<_, anyhow::Error>((ms, store_frame(&dir, &data)?))
        });
        let initial = source.clone();
        let task = cx.spawn(async move |this, cx| {
            let result = worker.await;
            let _ = this.update(cx, |shell, cx| {
                let Some(d) = shell.panels.docs.get_mut(&id) else {
                    return;
                };
                d.notebook.job = None;
                if !shell.same_source(id, &initial) {
                    shell.notify_ui(cx);
                    return;
                }
                match result {
                    Ok((ms, hash)) => {
                        let text = format!(
                            "\n{}\n![视频帧](attachment:{hash})\n",
                            anchor(ms, &initial.media)
                        );
                        shell.insert_note(id, Some(cursor), &text, cx);
                    }
                    Err(_) => {
                        shell.show_error_toast("无法保存画面，请暂停后重试或检查附件空间", cx)
                    }
                }
            });
        });
        if let Some(d) = self.panels.docs.get_mut(&id) {
            d.notebook.job = Some(Job {
                source,
                cancel,
                work: Work::Media,
                _task: task,
            });
            d.notebook.message = None;
        }
        self.notify_ui(cx);
    }
}

const BLOCK: f64 = 8.;
/// How often a failed segment goes to the same service again before the task stops.
const RESENDS: u64 = 2;
const MAX_FOLLOW: f64 = 300.;
const MAX_WHOLE: f64 = 8. * 3600.;

#[derive(Clone, Copy, PartialEq, Eq)]
enum TranscriptionMode {
    Clip,
    Follow,
    /// From the start. A longer record on disk stays until this one passes it.
    Whole,
    /// From where the record on disk ends.
    Resume,
}
impl TranscriptionMode {
    fn archived(self) -> bool {
        matches!(self, Self::Whole | Self::Resume)
    }
}

impl WindowShell {
    fn speech_services(&self, id: Id) -> Option<Vec<SpeechEndpoint>> {
        let mount = self.panels.docs.get(&id)?.mount()?;
        let declared = self.panels.mounts.get(&mount)?.spec.speech.clone()?;
        iris_plugin_host::speech::services(declared).ok()
    }
    /// What a transcription in `mode` would send, or why it cannot start.
    fn clip(
        &self,
        id: Id,
        mode: TranscriptionMode,
        services: Vec<SpeechEndpoint>,
        selected: usize,
    ) -> Result<Clip, &'static str> {
        let view = self.playback_view();
        let st = view.state();
        let (Some(source), Some(MediaUri::Local(path))) = (
            self.note_access(id, Capability::TranscribeAudio)
                .and_then(|_| self.note_source(id, true, mode.archived())),
            view.current_media_uri(),
        ) else {
            return Err("请选择本地视频的内置音轨，并关闭隐私模式");
        };
        let (start, end) = match mode {
            TranscriptionMode::Clip => (st.time_pos, st.duration.min(st.time_pos + BLOCK)),
            TranscriptionMode::Follow => (st.time_pos, st.duration.min(st.time_pos + MAX_FOLLOW)),
            TranscriptionMode::Whole => (0., st.duration),
            TranscriptionMode::Resume => {
                let (saved, end) = self.panels.docs[&id].notebook.minutes.saved();
                (saved as f64 / 1000., end as f64 / 1000.)
            }
        };
        if mode.archived() && end > MAX_WHOLE {
            return Err("整段转写最多支持 8 小时的媒体");
        }
        if st.is_live
            || !st.duration.is_finite()
            || !start.is_finite()
            || start < 0.
            || end <= start
            || (mode != TranscriptionMode::Resume && end - start < 0.1)
        {
            return Err("当前媒体没有可转写的片段");
        }
        Ok(Clip {
            source,
            path,
            services,
            selected,
            start,
            end,
            mode,
        })
    }
    fn ask_transcription(&mut self, id: Id, mode: TranscriptionMode, cx: &mut Context<Self>) {
        let clip = self
            .speech_services(id)
            .ok_or("无法读取转写端点，请检查 speech-endpoints.json")
            .and_then(|services| self.clip(id, mode, services, 0));
        match clip {
            Ok(clip) => {
                if let Some(d) = self.panels.docs.get_mut(&id) {
                    d.notebook.consent = Some(clip);
                    d.notebook.message = None;
                }
                self.notify_ui(cx);
            }
            Err(reason) => self.show_error_toast(reason, cx),
        }
    }
    fn confirm_transcription(
        &mut self,
        id: Id,
        displayed: &SpeechEndpoint,
        cx: &mut Context<Self>,
    ) {
        let clip = self
            .panels
            .docs
            .get_mut(&id)
            .and_then(|d| d.notebook.consent.take());
        match clip {
            Some(clip) if &clip.services[clip.selected] == displayed => {
                self.begin_transcription(id, clip, cx);
            }
            _ => self.show_error_toast("转写服务已变化，请重新确认", cx),
        }
    }
    /// The user agreed to send `clip` to its selected service.
    fn begin_transcription(&mut self, id: Id, clip: Clip, cx: &mut Context<Self>) -> bool {
        if self.note_access(id, Capability::TranscribeAudio).is_none()
            || !self.same_source(id, &clip.source)
            || self.panels.docs.values().any(|d| d.notebook.busy())
        {
            self.show_error_toast("音轨或会话已变化，或有其他任务正在进行", cx);
            return false;
        }
        let Some(track) = clip.source.track else {
            return false;
        };
        let whole = clip.mode.archived();
        let duration_ms = (clip.end * 1000.).round() as u64;
        let mut archive = self
            .panels
            .docs
            .get(&id)
            .and_then(|d| d.notebook.minutes.archive().cloned())
            .filter(|_| whole);
        if whole && archive.is_none() {
            self.show_error_toast("无法保存此音轨的原文", cx);
            return false;
        }
        let known = self.panels.docs.get_mut(&id).and_then(|d| match clip.mode {
            TranscriptionMode::Whole => d.notebook.start_over(duration_ms),
            TranscriptionMode::Resume => d.notebook.known_voices(),
            _ => None,
        });
        let source = clip.source.clone();
        let cancel = CancelToken::default();
        let signal = cancel.clone();
        let task = cx.spawn(async move |this, cx| {
            let mut pos = clip.start;
            let mut message = "转写完成";
            let mut voices = None;
            if let Some(known) = known {
                let path = clip.path.clone();
                let token = signal.clone();
                let opened = cx
                    .background_executor()
                    .spawn(async move {
                        let mut voices = Voices::open(known.people)?;
                        for (person, start, length) in known.samples {
                            let pcm = iris_core::player::audio_segment(
                                &path, track, start, length, &token,
                            )?;
                            voices.learn(person, &pcm)?;
                        }
                        Ok::<_, anyhow::Error>(voices)
                    })
                    .await;
                match opened {
                    Ok(opened) => voices = Some(opened),
                    Err(error) if !signal.is_cancelled() => {
                        log::warn!("cannot tell voices apart: {error:#}");
                        let _ = this.update(cx, |shell, cx| {
                            shell.show_error_toast("声纹模型用不了，这次不区分人物", cx);
                        });
                    }
                    Err(_) => {}
                }
            }
            let deadline = Instant::now() + Duration::from_secs(15 * 60);
            'segments: while pos < clip.end && !signal.is_cancelled() {
                if !whole && Instant::now() > deadline {
                    message = "授权已到期，请重新开始";
                    break;
                }
                let block = if whole {
                    iris_plugin_host::speech::LOOKAHEAD
                } else {
                    BLOCK
                };
                let (length, mut next) = if clip.end - pos <= block {
                    (clip.end - pos, clip.end)
                } else {
                    (block, pos + block)
                };
                let Ok(Some((clock, paused))) = this.update(cx, |shell, _| {
                    let st = shell.playback_view().state();
                    shell
                        .same_source(id, &clip.source)
                        .then_some((st.time_pos, st.paused))
                }) else {
                    message = "媒体或授权已变化";
                    break;
                };
                if clip.mode == TranscriptionMode::Follow && (clock + 0.05 < next || paused) {
                    cx.background_executor()
                        .timer(Duration::from_millis(200))
                        .await;
                    continue;
                }
                let path = clip.path.clone();
                let token = signal.clone();
                let pcm = cx
                    .background_executor()
                    .spawn(async move {
                        iris_core::player::audio_segment(&path, track, pos, length, &token)
                    })
                    .await;
                let Ok(mut pcm) = pcm else {
                    message = "音轨解码失败";
                    break;
                };
                let mut turn = None;
                if whole {
                    let cut;
                    (pcm, voices, turn, cut) = cx
                        .background_executor()
                        .spawn(async move {
                            let turn = voices.as_ref().and_then(|v| v.turn(&pcm).ok());
                            let cut = (turn.as_ref()).map_or_else(
                                || iris_plugin_host::speech::split(&pcm),
                                |turn| turn.bytes,
                            );
                            (pcm, voices, turn, cut)
                        })
                        .await;
                    if cut < pcm.len() {
                        pcm.truncate(cut);
                        next = pos + cut as f64 / 32_000.;
                    }
                }
                if !this
                    .update(cx, |shell, _| shell.same_source(id, &clip.source))
                    .unwrap_or(false)
                    || signal.is_cancelled()
                {
                    message = "媒体或授权已变化";
                    break;
                }
                let audio_end = (pos + pcm.len() as f64 / 32_000.).min(next);
                let result = if pcm.is_empty() {
                    None
                } else {
                    let pcm = Arc::new(pcm);
                    let mut resent = 0;
                    loop {
                        let token = signal.clone();
                        let service = clip.services[clip.selected].clone();
                        let pcm = pcm.clone();
                        let response = cx
                            .background_executor()
                            .spawn(async move {
                                iris_plugin_host::speech::transcribe(&service, &pcm, &token)
                            })
                            .await;
                        match response {
                            Ok(result) => break Some(result),
                            Err(error) if resent < RESENDS && !signal.is_cancelled() => {
                                log::warn!("speech request failed, sending it again: {error:#}");
                            }
                            Err(_) => {
                                message = "转写失败，请检查服务和模型";
                                break 'segments;
                            }
                        }
                        resent += 1;
                        cx.background_executor()
                            .timer(Duration::from_secs(resent))
                            .await;
                        // The media or the permission may have changed during the wait.
                        if !this
                            .update(cx, |shell, _| shell.same_source(id, &clip.source))
                            .unwrap_or(false)
                            || signal.is_cancelled()
                        {
                            message = "媒体或授权已变化";
                            break 'segments;
                        }
                    }
                };
                let line = result.filter(|r| !r.text.is_empty()).map(|r| Line {
                    ms: (pos * 1000.).round() as u64,
                    end_ms: (audio_end * 1000.).round() as u64,
                    speaker: (voices.as_mut().zip(turn.as_ref()))
                        .and_then(|(voices, turn)| voices.who(turn)),
                    text: r.text,
                    summary: r.summary,
                });
                let covered_ms = (next * 1000.).round() as u64;
                // Every segment is on disk before it is shown, so a stop, a crash or
                // another file loses at most the segment being processed.
                if let Some(current) = archive.clone() {
                    let record = this.update(cx, |shell, _| {
                        let n = &shell.panels.docs.get(&id)?.notebook;
                        (covered_ms >= n.minutes.saved().0).then(|| {
                            let (highlights, done) = n.minutes.kept();
                            Record {
                                duration_ms,
                                covered_ms,
                                lines: n.lines.iter().chain(&line).cloned().collect(),
                                people: n.people_with(line.as_ref()),
                                highlights,
                                done,
                            }
                        })
                    });
                    if let Ok(Some(record)) = record {
                        let token = signal.clone();
                        let saved = cx
                            .background_executor()
                            .spawn(async move { current.save(&record, &token) })
                            .await;
                        let Ok(saved) = saved else {
                            message = "原文保存失败，磁盘上的记录没有改动";
                            break;
                        };
                        archive = Some(saved);
                    }
                }
                let kept = archive.clone();
                let applied = this
                    .update(cx, |shell, cx| {
                        if signal.is_cancelled() || !shell.same_source(id, &clip.source) {
                            return false;
                        }
                        let Some(d) = shell.panels.docs.get_mut(&id) else {
                            return false;
                        };
                        if let Some(line) = line {
                            d.notebook.people = d.notebook.people_with(Some(&line));
                            d.notebook.line_media = Some(clip.source.media.clone());
                            let lines = &mut d.notebook.lines;
                            if !whole && lines.len() >= 64 {
                                lines.remove(0);
                            }
                            lines.push(line);
                        }
                        if whole {
                            d.notebook.extend_record(kept, covered_ms, duration_ms);
                            shell.track_minutes(cx);
                        }
                        shell.notify_ui(cx);
                        true
                    })
                    .unwrap_or(false);
                if !applied {
                    message = "媒体或授权已变化";
                    break;
                }
                pos = next;
            }
            let completed = pos == clip.end;
            let _ = this.update(cx, |shell, cx| {
                if signal.is_cancelled() {
                    return;
                }
                let Some(d) = shell.panels.docs.get_mut(&id) else {
                    return;
                };
                d.notebook.job = None;
                d.notebook.message = Some(message);
                if whole {
                    shell.transcript_ended(id, completed, cx);
                }
                shell.notify_ui(cx);
            });
        });
        if let Some(d) = self.panels.docs.get_mut(&id) {
            d.notebook.job = Some(Job {
                cancel,
                source,
                work: Work::Media,
                _task: task,
            });
        }
        self.notify_ui(cx);
        true
    }
    fn stop_note_job(&mut self, id: Id, cx: &mut Context<Self>) {
        let Some(d) = self.panels.docs.get_mut(&id) else {
            return;
        };
        let n = &mut d.notebook;
        n.consent = None;
        if let Some(job) = n.job.take() {
            if job.source.background {
                n.message = None;
                drop(job);
                self.load_minutes(id, cx);
            } else {
                n.message = Some("已停止");
            }
        }
        self.notify_ui(cx);
    }
    pub(in crate::ui) fn reconcile_note_jobs(&mut self, cx: &mut Context<Self>) {
        let stale = self
            .panels
            .docs
            .iter()
            .filter_map(|(&id, d)| {
                let n = &d.notebook;
                let source = n
                    .job
                    .as_ref()
                    .map(|j| &j.source)
                    .or_else(|| n.consent.as_ref().map(|c| &c.source))?;
                (!self.same_source(id, source)).then_some(id)
            })
            .collect::<Vec<_>>();
        for id in stale {
            self.stop_note_job(id, cx);
        }
        self.restore_minutes(cx);
    }
    pub(in crate::ui) fn reset_note_media(&mut self, cx: &mut Context<Self>) {
        for id in self.panels.docs.keys().copied().collect::<Vec<_>>() {
            self.flush_edit(id, cx);
        }
        for d in self.panels.docs.values_mut() {
            d.notebook.forget();
        }
    }
    fn insert_transcript(&mut self, id: Id, index: usize, cx: &mut Context<Self>) {
        let Some(n) = self.panels.docs.get(&id).map(|d| &d.notebook) else {
            return;
        };
        let Some(line) = n.lines.get(index) else {
            return;
        };
        let Some(media) = n.line_media.as_deref() else {
            return;
        };
        if self.note_media(id).as_deref() != Some(media)
            || self.note_access(id, Capability::TranscribeAudio).is_none()
        {
            return;
        }
        let mut text = format!("\n{}\n{}\n\n", anchor(line.ms, media), quote(&line.text));
        if let Some(summary) = &line.summary {
            text += &format!("**摘要**\n\n{}\n\n", quote(summary));
        }
        self.insert_note(id, self.note_cursor(id), &text, cx);
    }
}

pub(super) fn tools(
    model: &Entity<WindowShell>,
    d: &Document,
    extra: Option<AnyElement>,
    cx: &App,
) -> Option<AnyElement> {
    let options = d.info.markdown?;
    if !options.time_links || !matches!(d.info.content, Content::Editor { .. }) {
        return extra;
    }
    let t = ThemeTokens::of(cx);
    let id = d.info.id;
    let n = &d.notebook;
    if d.focus_mode && n.job.is_none() && n.consent.is_none() {
        return None;
    }
    let mut section = vstack(4.)
        .text_size(t.text_sm)
        .text_color(t.text_muted)
        .w_full()
        .flex_none()
        .pt(px(4.))
        .border_t_1()
        .border_color(t.line);
    let mut row = hstack(1.).w_full().flex_wrap().justify_center();
    let button =
        |key: &str, label: &'static str| tool(format!("note-{}-{key}", id.0), label, false, t);
    let action = |key: &str, icon: Icon, hint: &'static str| {
        Button::compact_icon(format!("note-{}-{key}", id.0), icon, t).tooltip(tip(hint, None))
    };
    if let Some(clip) = &n.consent {
        let service = clip.services[clip.selected].clone();
        if clip.services.len() > 1 {
            row = row.child(button("endpoint", "切换端点").on_click(model_listener(
                model,
                move |s, _, _, cx| {
                    if let Some(clip) = s
                        .panels
                        .docs
                        .get_mut(&id)
                        .and_then(|d| d.notebook.consent.as_mut())
                    {
                        clip.selected = (clip.selected + 1) % clip.services.len();
                        s.notify_ui(cx);
                    }
                },
            )));
        }
        let mode = match clip.mode {
            TranscriptionMode::Clip => "发送一个音频片段",
            _ => "跟播转写，每 8 秒发送一次",
        };
        section = section.child(
            vstack(4.)
                .p(px(8.))
                .w_full()
                .bg(t.selected)
                .rounded(t.radius_sm)
                .child(format!("{} · {mode}", d.info.plugin()))
                .child(format!(
                    "音轨 {}   {} – {}",
                    clip.source.track.unwrap_or_default(),
                    stamp((clip.start * 1000.) as u64),
                    stamp((clip.end * 1000.) as u64)
                ))
                .child(format!(
                    "端点 {}/{} · 模型 {}",
                    clip.selected + 1,
                    clip.services.len(),
                    service.model
                ))
                .child(
                    div()
                        .id(("speech-endpoint", id.0))
                        .w_full()
                        .overflow_x_scroll()
                        .whitespace_nowrap()
                        .child(service.endpoint.clone()),
                )
                .when(service.codex_login, |card| {
                    card.child("使用本机 Codex 的 ChatGPT 登录")
                })
                .when_some(service.language.clone(), |card, language| {
                    card.child(format!("语言提示 {language}"))
                })
                .child("仅发送选中音轨的声音。停止后无法撤回已发出的片段。"),
        );
        row = row
            .child(
                button("deny", "取消").on_click(model_listener(model, move |s, _, _, cx| {
                    s.stop_note_job(id, cx)
                })),
            )
            .child(
                button("confirm", "确认发送")
                    .on_click(model_listener(model, move |s, _, _, cx| {
                        s.confirm_transcription(id, &service, cx)
                    })),
            );
    } else if let Some(job) = &n.job {
        row = row
            .child(if job.source.track.is_some() {
                "转写中 · 跟播时请播放视频"
            } else {
                "正在截取画面"
            })
            .child(
                button("stop", "停止").on_click(model_listener(model, move |s, _, _, cx| {
                    s.stop_note_job(id, cx)
                })),
            );
    } else {
        row = row.child(
            action("time", Icon::Bookmark, "插入当前时间")
                .on_click(model_listener(model, move |s, _, _, cx| {
                    s.note_timestamp(id, false, cx)
                })),
        );
        let audio = model.read(cx).playback_view().kind() == Some(iris_core::library::Kind::Audio);
        if options.video_frame && !audio {
            row = row.child(
                action("frame", Icon::Camera, "插入帧")
                    .on_click(model_listener(model, move |s, _, _, cx| {
                        s.note_capture(id, cx)
                    })),
            );
        }
        if options.subtitle_cue {
            row = row.child(
                action("cue", Icon::Subtitles, "摘录字幕")
                    .on_click(model_listener(model, move |s, _, _, cx| {
                        s.note_timestamp(id, true, cx)
                    })),
            );
        }
        if options.transcription {
            row = row
                .child(
                    action("clip", Icon::Audio, "转写 8 秒")
                        .on_click(model_listener(model, move |s, _, _, cx| {
                            s.ask_transcription(id, TranscriptionMode::Clip, cx)
                        })),
                )
                .child(
                    action("follow", Icon::Repeat, "跟播")
                        .on_click(model_listener(model, move |s, _, _, cx| {
                            s.ask_transcription(id, TranscriptionMode::Follow, cx)
                        })),
                );
        }
    }
    if n.consent.is_none() {
        row = row.children(extra);
    }
    if let Some(text) = n.message {
        section = section.child(div().text_color(t.text_dim).child(text));
    }
    if !n.lines.is_empty() {
        let mut transcript = vstack(6.)
            .id(format!("asr-{}", id.0))
            .w_full()
            .max_h(px(138.))
            .overflow_y_scroll();
        for (i, line) in n.lines.iter().enumerate().rev() {
            let ms = line.ms;
            let media = n.line_media.clone();
            transcript = transcript.child(
                vstack(3.)
                    .w_full()
                    .flex_none()
                    .p(px(6.))
                    .bg(t.hover)
                    .rounded(px(6.))
                    .child(
                        hstack(6.)
                            .child(
                                Button::ghost(format!("note-at-{}-{i}", id.0), t)
                                    .h(t.control_h_sm)
                                    .px(px(7.))
                                    .text_color(t.accent)
                                    .child(stamp(ms))
                                    .on_click(model_listener(model, move |s, _, _, cx| {
                                        if let Some(media) = &media {
                                            s.note_seek(id, ms, Some(media), cx);
                                        }
                                    })),
                            )
                            .child(button(&format!("add-{i}"), "加入笔记").on_click(
                                model_listener(model, move |s, _, _, cx| {
                                    s.insert_transcript(id, i, cx)
                                }),
                            )),
                    )
                    .child(line.text.clone())
                    .when_some(line.summary.clone(), |v, text| {
                        v.child(
                            div()
                                .text_color(t.text_muted)
                                .child(format!("摘要  {text}")),
                        )
                    }),
            );
        }
        section = section.child(transcript);
    }
    Some(section.child(row).into_any_element())
}
