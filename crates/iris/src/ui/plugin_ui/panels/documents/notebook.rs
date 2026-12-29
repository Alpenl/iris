//! Native tools are scoped to a live document and an explicit user gesture.
//! The plugin sees submitted Markdown and opaque references, never a path or a frame buffer.
use super::*;
use crate::ui::strings::feedback;
use anyhow::{Context as _, Result as AnyResult, ensure};
use iris_api::{
    MarkdownOptions, SpeechService,
    v2::{Capability, Generation},
};
use iris_base::rt::CancelToken;
use iris_core::{
    media_uri::MediaUri,
    player::{TrackKind, VideoFrame},
};
use std::path::Path;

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
    let mut out = String::from("> ");
    for c in s.chars() {
        if c == '\n' {
            out.push_str("\n> ");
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
    consent: Option<Rc<Clip>>,
    pub(super) lines: Vec<(u64, Line)>,
    pub(super) revision: u64,
    failure: Option<(bool, SpeechFailure)>,
}
#[derive(Clone, Copy)]
enum SpeechFailure {
    Expired,
    Changed,
    Decode,
    Service,
}
impl SpeechFailure {
    fn label(self, loc: UiLocale) -> &'static str {
        match self {
            Self::Expired => loc.pick("授权已到期，请重新开始", "Permission expired. Start again."),
            Self::Changed => loc.pick("视频换了，重新开始转写", "Media changed. Start again."),
            Self::Decode => loc.pick("这里没有声音可以转写", "Couldn’t decode audio here"),
            Self::Service => loc.pick(
                "转写没成功，检查服务和模型",
                "Check the transcription service and model",
            ),
        }
    }
}
impl Notebook {
    pub(super) fn busy(&self) -> bool {
        self.job.is_some() || self.consent.is_some()
    }
    fn take_consent(&mut self, expected: &Rc<Clip>) -> Option<Rc<Clip>> {
        self.consent.take_if(|offer| Rc::ptr_eq(offer, expected))
    }
    // Clicks can outlive the front of the rolling buffer, or even the media.
    // The revision that introduced a line remains its key until eviction.
    fn push_line(&mut self, line: Line) {
        if self.lines.len() == 64 {
            self.lines.remove(0);
        }
        self.revision = self.revision.wrapping_add(1);
        self.lines.push((self.revision, line));
    }

    fn line(&self, id: u64) -> Option<&Line> {
        self.lines
            .iter()
            .find_map(|(key, line)| (*key == id).then_some(line))
    }

    fn reset_media(&mut self) {
        let next_rev = self.revision.wrapping_add(1);
        *self = Self {
            revision: next_rev,
            ..Self::default()
        };
    }
}
#[cfg(any(debug_assertions, feature = "devtools"))]
impl Notebook {
    pub(super) fn diagnostics(&self) -> String {
        format!(
            r#""working":{},"consent":{},"lines":{}"#,
            self.job.is_some(),
            self.consent.is_some(),
            self.lines.len()
        )
    }
}

struct Job {
    cancel: CancelToken,
    source: Source,
    _task: gpui::Task<()>,
}
impl Drop for Job {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}
#[derive(Clone)]
struct Source {
    generation: Option<Generation>,
    load: u64,
    track: Option<i64>,
    media: String,
}
#[derive(Clone)]
struct Clip {
    source: Source,
    path: PathBuf,
    service: SpeechService,
    start: f64,
    end: f64,
    follow: bool,
}
pub(super) struct Line {
    pub(super) ms: u64,
    pub(super) media: String,
    pub(super) text: String,
    pub(super) summary: Option<String>,
}
struct Cursor {
    version: (u64, u64),
    range: Range<usize>,
}

impl WindowShell {
    pub(super) fn note_access(&self, id: Id, cap: Capability) -> Option<MarkdownOptions> {
        let d = self.panels.docs.get(&id)?;
        if d.revision(self) == 0
            || self.visible_document_panel(d).is_none()
            || self.settings().privacy_mode
            || !self.playback_view().is_loaded()
            || self.media_load_pending()
        {
            return None;
        }
        let opts = if let Some(note) = &d.info.local {
            if !note.matches(self) {
                return None;
            }
            d.info.markdown?
        } else {
            let host = self.plugins().window();
            let live = host.document(id).ok()?;
            host.precheck_capability(live.plugin(), cap).ok()?;
            host.precheck_capability(live.plugin(), Capability::ReadState)
                .ok()?;
            live.markdown?
        };
        (match cap {
            Capability::ControlPlayback => opts.time_links,
            Capability::InsertVideoFrame => opts.video_frame,
            Capability::ReadSubtitleCue => opts.subtitle_cue,
            Capability::TranscribeAudio => opts.transcription,
            _ => false,
        })
        .then_some(opts)
    }
    pub(super) fn note_media(&self, id: Id) -> Option<String> {
        let d = self.panels.docs.get(&id)?;
        let path = asset_dir(self, d)?;
        let uri = self.playback_view().current_media_uri()?.to_uri_string();
        let mut key = path.as_os_str().as_encoded_bytes().to_vec();
        key.extend_from_slice(uri.as_bytes());
        Some(digest(&key))
    }
    fn note_source(&self, id: Id, audio: bool) -> Option<Source> {
        self.note_access(
            id,
            if audio {
                Capability::TranscribeAudio
            } else {
                Capability::InsertVideoFrame
            },
        )?;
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
            generation: self
                .panels
                .docs
                .get(&id)?
                .info
                .local
                .is_none()
                .then(|| self.plugins().window().generation()),
            load: self.playback().load_generation(),
            track,
            media: self.note_media(id)?,
        })
    }
    fn same_source(&self, id: Id, s: &Source) -> bool {
        self.note_source(id, s.track.is_some()).is_some_and(|now| {
            now.load == s.load
                && now.generation == s.generation
                && now.track == s.track
                && now.media == s.media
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
            self.show_error_toast(
                self.ui_locale().pick(
                    "先打开笔记对应的视频，并确认允许跳转",
                    "Open the matching media and allow seeking",
                ),
                cx,
            );
            return;
        }
        self.commit_workbench_seek(seconds, cx);
    }
    fn note_cursor(&self, id: Id) -> Option<Cursor> {
        let d = self.panels.docs.get(&id)?;
        let field = self.text_inputs.form_fields.get(&d.key)?;
        let version = field.area.as_ref()?.version();
        (version.1 != 0
            && d.caption_target.is_none()
            && field.marked_range.is_none()
            && matches!(d.info.content, Content::Editor { .. }))
        .then(|| Cursor {
            version,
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
            let value = if field.text().get(..c.range.end).is_some_and(|prefix| {
                prefix.is_empty()
                    || prefix.strip_suffix('\n').is_some_and(|s| {
                        !s.rsplit('\n').next().unwrap_or_default().starts_with("> ")
                    })
            }) {
                value.strip_prefix('\n').unwrap_or(value)
            } else {
                value
            };
            field.insert_note_after_selection(c.version, c.range, value)
        });
        if applied {
            self.update_limits();
            self.schedule_change(id, cx);
        } else {
            self.show_error_toast(
                self.ui_locale().pick(
                    "没有插入，请检查选区和笔记长度",
                    "Check the selection and note length",
                ),
                cx,
            );
        }
        self.notify_ui(cx);
    }
    pub(in crate::ui) fn note_highlight(&mut self, seconds: f64, cx: &mut Context<Self>) {
        if self.settings().privacy_mode || self.media_load_pending() {
            return self.show_error_toast(feedback::notes_unavailable(self.ui_locale()), cx);
        }
        self.open_notes(true, cx);
        let Some((&id, _)) = self.panels.docs.iter().find(|(_, doc)| {
            doc.info
                .local
                .as_ref()
                .is_some_and(|n| n.media.is_some() && n.matches(self))
        }) else {
            return;
        };
        let Some(media) = self.note_media(id) else {
            return;
        };
        let link = anchor((seconds * 1000.).round() as u64, &media);
        let label = self.ui_locale().pick("高能片段", "Highlight");
        self.insert_note(id, self.note_cursor(id), &format!("\n{link} {label} "), cx);
    }

    fn note_timestamp(&mut self, id: Id, subtitle: bool, cx: &mut Context<Self>) {
        let Some(media) = self.note_media(id) else {
            self.show_error_toast(
                self.ui_locale()
                    .pick("先打开视频或音频", "Open a video or audio file first"),
                cx,
            );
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
                self.show_error_toast(
                    self.ui_locale()
                        .pick("这会儿没有可摘录的文字字幕", "No text subtitle here"),
                    cx,
                );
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
            self.note_source(id, false),
            asset_dir(self, doc),
            self.note_cursor(id),
        ) else {
            self.show_error_toast(
                self.ui_locale()
                    .pick("当前画面或笔记不可用", "Frame or note unavailable"),
                cx,
            );
            return;
        };
        if self.panels.docs.values().any(|d| d.notebook.job.is_some()) {
            return;
        }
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
                    Err(_) => shell.show_error_toast(
                        shell
                            .ui_locale()
                            .pick("没截到图，暂停后再试", "Pause and try capturing again"),
                        cx,
                    ),
                }
            });
        });
        if let Some(d) = self.panels.docs.get_mut(&id) {
            d.notebook.job = Some(Job {
                source,
                cancel,
                _task: task,
            });
            d.notebook.failure = None;
        }
        self.notify_ui(cx);
    }
}

const BLOCK: f64 = 8.;
const MAX_FOLLOW: f64 = 300.;
impl WindowShell {
    fn ask_transcription(&mut self, id: Id, follow: bool, cx: &mut Context<Self>) {
        let view = self.playback_view();
        let st = view.state();
        let (Some(source), Some(MediaUri::Local(path)), Some(service)) = (
            self.note_source(id, true),
            view.current_media_uri(),
            self.panels
                .docs
                .get(&id)
                .and_then(Document::mount)
                .and_then(|mount| self.panels.mounts.get(&mount))
                .and_then(|m| m.spec.speech.clone()),
        ) else {
            self.show_error_toast(
                self.ui_locale().pick(
                    "请选择本地媒体自带的音轨，并关闭隐私模式",
                    "Select an internal audio track of a local file and turn off private mode",
                ),
                cx,
            );
            return;
        };
        let start = st.time_pos;
        let end = st
            .duration
            .min(start + if follow { MAX_FOLLOW } else { BLOCK });
        if st.is_live
            || !st.duration.is_finite()
            || !start.is_finite()
            || start < 0.
            || end - start < 0.1
        {
            self.show_error_toast(
                self.ui_locale()
                    .pick("这里没有声音可以转写", "No audio to transcribe here"),
                cx,
            );
            return;
        }
        if let Some(d) = self.panels.docs.get_mut(&id) {
            d.notebook.consent = Some(Rc::new(Clip {
                source,
                path,
                service,
                start,
                end,
                follow,
            }));
            d.notebook.failure = None;
        }
        self.notify_ui(cx);
    }
    fn clip_current(&self, id: Id, clip: &Clip) -> bool {
        self.same_source(id, &clip.source)
            && self
                .panels
                .docs
                .get(&id)
                .and_then(Document::mount)
                .and_then(|m| self.panels.mounts.get(&m))
                .and_then(|m| m.spec.speech.as_ref())
                .is_some_and(|s| {
                    s.endpoint == clip.service.endpoint && s.model == clip.service.model
                })
    }
    fn begin_transcription(&mut self, id: Id, expected: &Rc<Clip>, cx: &mut Context<Self>) {
        let Some(clip) = self
            .panels
            .docs
            .get_mut(&id)
            .and_then(|d| d.notebook.take_consent(expected))
        else {
            return;
        };
        if !self.clip_current(id, &clip)
            || self.panels.docs.values().any(|d| d.notebook.job.is_some())
        {
            self.show_error_toast(
                self.ui_locale().pick(
                    "音轨、服务或会话已变化，或有其他任务正在进行",
                    "Track, service or session changed, or another task is running",
                ),
                cx,
            );
            return;
        }
        let Some(track) = clip.source.track else {
            return;
        };
        let source = clip.source.clone();
        let cancel = CancelToken::default();
        let signal = cancel.clone();
        let task = cx.spawn(async move |this, cx| {
            let mut pos = clip.start;
            let mut failure = None;
            let deadline = Instant::now() + Duration::from_secs(15 * 60);
            while pos + 0.02 < clip.end && !signal.is_cancelled() {
                if Instant::now() > deadline {
                    failure = Some(SpeechFailure::Expired);
                    break;
                }
                let next = (pos + BLOCK).min(clip.end);
                let Ok(Some((clock, paused))) = this.update(cx, |shell, _| {
                    let st = shell.playback_view().state();
                    shell
                        .clip_current(id, &clip)
                        .then_some((st.time_pos, st.paused))
                }) else {
                    failure = Some(SpeechFailure::Changed);
                    break;
                };
                if clip.follow && (clock + 0.05 < next || paused) {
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
                        iris_core::player::audio_segment(&path, track, pos, next - pos, &token)
                    })
                    .await;
                let Ok(pcm) = pcm else {
                    failure = Some(SpeechFailure::Decode);
                    break;
                };
                if !this
                    .update(cx, |shell, _| shell.clip_current(id, &clip))
                    .unwrap_or(false)
                    || signal.is_cancelled()
                {
                    failure = Some(SpeechFailure::Changed);
                    break;
                }
                let token = signal.clone();
                let service = clip.service.clone();
                let response = cx
                    .background_executor()
                    .spawn(
                        async move { iris_plugin_host::speech::transcribe(&service, &pcm, &token) },
                    )
                    .await;
                let Ok(result) = response else {
                    failure = Some(SpeechFailure::Service);
                    break;
                };
                let applied = this
                    .update(cx, |shell, cx| {
                        if signal.is_cancelled() || !shell.clip_current(id, &clip) {
                            return false;
                        }
                        let Some(d) = shell.panels.docs.get_mut(&id) else {
                            return false;
                        };
                        if !result.text.is_empty() {
                            d.notebook.push_line(Line {
                                ms: (pos * 1000.).round() as u64,
                                media: clip.source.media.clone(),
                                text: result.text,
                                summary: result.summary,
                            });
                            shell.notify_ui(cx);
                        }
                        true
                    })
                    .unwrap_or(false);
                if !applied {
                    failure = Some(SpeechFailure::Changed);
                    break;
                }
                pos = next;
            }
            let _ = this.update(cx, |shell, cx| {
                if let Some(d) = shell.panels.docs.get_mut(&id)
                    && !signal.is_cancelled()
                {
                    d.notebook.job = None;
                    d.notebook.failure = failure.map(|error| (clip.follow, error));
                    shell.notify_ui(cx);
                }
            });
        });
        if let Some(d) = self.panels.docs.get_mut(&id) {
            d.notebook.job = Some(Job {
                cancel,
                source,
                _task: task,
            });
        }
        self.notify_ui(cx);
    }
    fn stop_note_job(&mut self, id: Id, cx: &mut Context<Self>) {
        if let Some(d) = self.panels.docs.get_mut(&id) {
            d.notebook.job = None;
            d.notebook.consent = None;
            d.notebook.failure = None;
            self.notify_ui(cx);
        }
    }
    // Seeking invalidates both pending consent and running capture, even when
    // the player has no active plugin session. Keep completed transcript lines.
    pub(in crate::ui) fn cancel_note_jobs_on_seek(&mut self, cx: &mut Context<Self>) {
        for doc in self.panels.docs.values_mut() {
            let note = &mut doc.notebook;
            if note.job.is_some() || note.consent.is_some() {
                note.job = None;
                note.consent = None;
                note.failure = None;
                cx.notify();
            }
        }
    }
    pub(in crate::ui) fn reconcile_note_jobs(&mut self, cx: &mut Context<Self>) {
        self.refresh_note_titles();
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
    }
    pub(in crate::ui) fn reset_note_media(&mut self) {
        for d in self.panels.docs.values_mut() {
            d.notebook.reset_media();
        }
    }
    pub(super) fn insert_transcript(&mut self, id: Id, line_id: u64, cx: &mut Context<Self>) {
        let Some(line) = self
            .panels
            .docs
            .get(&id)
            .and_then(|d| d.notebook.line(line_id))
        else {
            return;
        };
        if self.note_media(id).as_ref() != Some(&line.media)
            || self.note_access(id, Capability::TranscribeAudio).is_none()
        {
            return;
        }
        let mut text = format!(
            "\n{}\n{}\n\n",
            anchor(line.ms, &line.media),
            quote(&line.text)
        );
        if let Some(summary) = &line.summary {
            text += &format!("{}\n\n", quote(summary));
        }
        let revision = self.panels.docs[&id].revision(self);
        self.insert_note(id, self.note_cursor(id), &text, cx);
        if self.panels.docs[&id].revision(self) != revision
            && self.panels.docs[&id].info.local.is_some()
        {
            self.select_note_tab(id, reading::Tab::Body, cx);
        }
    }
}

fn consent_card(
    model: &Entity<WindowShell>,
    d: &Document,
    clip: &Rc<Clip>,
    cx: &App,
) -> AnyElement {
    let s = model.read(cx);
    let t = ThemeTokens::of(cx);
    let loc = s.ui_locale();
    let id = d.info.id;
    let question = if clip.follow {
        loc.pick("每 8 秒发送一段声音？", "Send a clip every 8 seconds?")
            .to_owned()
    } else {
        let duration = clip.end - clip.start;
        if loc.is_zh() {
            format!("把 {duration:.1} 秒声音发给转写服务？")
        } else {
            format!("Send {duration:.1} seconds of audio for transcription?")
        }
    };
    let start = stamp((clip.start * 1000.) as u64);
    let end = stamp((clip.end * 1000.) as u64);
    let track = clip.source.track.unwrap_or_default();
    let range = if clip.follow {
        loc.pick("最多 5 分钟", "Up to 5 minutes")
    } else {
        ""
    };
    let cancel = clip.clone();
    let confirm = clip.clone();
    let label = if clip.follow {
        loc.pick("开始", "Start")
    } else {
        loc.pick("发送", "Send")
    };
    vstack(7.)
        .w_full()
        .p(px(10.))
        .text_size(t.text_sm)
        .text_color(t.text)
        .child(div().font_weight(gpui::FontWeight::BOLD).child(question))
        .when(d.info.local.is_none(), |v| {
            v.child(s.app.plugins().display_name(&d.info.owner))
        })
        .child(format!(
            "{}  {track} · {start} – {end} {range}",
            loc.pick("音轨", "Track")
        ))
        .child(format!(
            "{}  {}",
            loc.pick("模型", "Model"),
            clip.service.model
        ))
        .child(
            div()
                .id(("speech-endpoint", id.0))
                .w_full()
                .overflow_x_scroll()
                .whitespace_nowrap()
                .child(format!(
                    "{}  {}",
                    loc.pick("发到", "Send to"),
                    clip.service.endpoint
                )),
        )
        .child(div().text_color(t.text_muted).child(loc.pick(
            "只发这条音轨的声音。发出后不能撤回。",
            "Only this audio track is sent. Sent clips cannot be recalled.",
        )))
        .child(
            hstack(6.)
                .w_full()
                .justify_end()
                .child(
                    note_control!(
                        d,
                        "deny",
                        Button::text(
                            ("note-deny", id.0),
                            loc.pick("取消", "Cancel"),
                            ButtonVariant::Secondary,
                            ButtonSize::Sm,
                            t,
                        )
                    )
                    .on_click(model_listener(model, move |s, _, _, cx| {
                        if s.panels
                            .docs
                            .get(&id)
                            .and_then(|d| d.notebook.consent.as_ref())
                            .is_some_and(|c| Rc::ptr_eq(c, &cancel))
                        {
                            s.stop_note_job(id, cx)
                        }
                    })),
                )
                .child(
                    note_control!(
                        d,
                        "confirm",
                        Button::text(
                            ("note-confirm", id.0),
                            label,
                            ButtonVariant::Primary,
                            ButtonSize::Sm,
                            t,
                        )
                    )
                    .on_click(model_listener(model, move |s, _, _, cx| {
                        s.begin_transcription(id, &confirm, cx)
                    })),
                ),
        )
        .into_any_element()
}

pub(super) fn tools(model: &Entity<WindowShell>, d: &Document, cx: &App) -> Option<AnyElement> {
    let options = d.info.markdown?;
    if !matches!(d.info.content, Content::Editor { .. }) {
        return None;
    }
    let shell = model.read(cx);
    let t = ThemeTokens::of(cx);
    let loc = shell.ui_locale();
    let id = d.info.id;
    let n = &d.notebook;
    let native = d.info.local.is_some();
    let body = d.tab() == reading::Tab::Body;
    let available = shell.note_access(id, Capability::ControlPlayback).is_some();
    if (d.caption_target.is_some() || body && d.focus_mode || !body && !available) && !n.busy() {
        return None;
    }
    let mut section = vstack(4.)
        .w_full()
        .flex_none()
        .pt(px(4.))
        .border_t_1()
        .border_color(t.line)
        .text_size(t.text_sm)
        .text_color(t.text_muted);
    let mut row = hstack(3.).w_full().flex_wrap();
    let action = |key: &str, icon: Icon, label: String, hint: &'static str| {
        note_control!(d, key, Button::ghost(format!("note-{}-{key}", id.0), t))
            .min_w_0()
            .h(t.control_h_sm)
            .px(px(5.))
            .gap(px(4.))
            .tooltip(tip(hint, None))
            .child(icon_px(icon, px(14.), t.text_muted))
            .child(label)
    };
    if let Some(clip) = &n.consent {
        return Some(consent_card(model, d, clip, cx));
    }
    if let Some(job) = &n.job {
        let status = if job.source.track.is_some() {
            loc.pick("转写中，保持播放", "Transcribing. Keep playing.")
        } else {
            loc.pick("正在截图", "Capturing frame")
        };
        row = row
            .child(div().size(px(6.)).bg(t.accent))
            .child(div().flex_1().child(status))
            .child(
                note_control!(
                    d,
                    "stop",
                    Button::text(
                        ("note-stop", id.0),
                        loc.pick("停止", "Stop"),
                        ButtonVariant::Secondary,
                        ButtonSize::Sm,
                        t,
                    )
                )
                .on_click(model_listener(model, move |s, _, _, cx| {
                    s.stop_note_job(id, cx)
                })),
            );
    } else {
        if available && body {
            row = row.child(
                action(
                    "time",
                    Icon::Bookmark,
                    reading::clock(shell),
                    loc.pick("记下现在的时间", "Insert current time"),
                )
                .on_click(model_listener(model, move |s, _, _, cx| {
                    s.note_timestamp(id, false, cx)
                })),
            );
            if options.video_frame
                && shell.playback_view().kind() != Some(iris_core::library::Kind::Audio)
            {
                row = row.child(
                    action(
                        "frame",
                        Icon::Camera,
                        loc.pick("截图", "Frame").into(),
                        loc.pick("截一张图放进笔记", "Insert a frame"),
                    )
                    .on_click(model_listener(model, move |s, _, _, cx| {
                        s.note_capture(id, cx)
                    })),
                );
            }
            if options.subtitle_cue {
                row = row.child(
                    action(
                        "cue",
                        Icon::Subtitles,
                        loc.pick("字幕", "Subtitle").into(),
                        loc.pick("摘录这句字幕", "Quote current subtitle"),
                    )
                    .on_click(model_listener(model, move |s, _, _, cx| {
                        s.note_timestamp(id, true, cx)
                    })),
                );
            }
        }
        if options.transcription && available && (!body || !native) {
            if let Some((follow, failure)) = n.failure {
                row =
                    row.child(div().size(px(6.)).bg(t.danger))
                        .child(div().flex_1().child(failure.label(loc)))
                        .child(
                            tool(("retry-speech", id.0), loc.pick("重试", "Retry"), false, t)
                                .on_click(model_listener(model, move |s, _, _, cx| {
                                    s.ask_transcription(id, follow, cx)
                                })),
                        )
                        .child(
                            Button::compact_icon(("dismiss-speech", id.0), Icon::Close, t)
                                .tooltip(tip(loc.pick("关闭", "Dismiss"), None))
                                .on_click(model_listener(model, move |s, _, _, cx| {
                                    s.stop_note_job(id, cx)
                                })),
                        );
            } else {
                for (key, icon, label, follow) in [
                    (
                        "clip",
                        Icon::Audio,
                        loc.pick("转写 8 秒", "Transcribe 8s"),
                        false,
                    ),
                    (
                        "follow",
                        Icon::Repeat,
                        loc.pick("跟着播放转写", "Follow playback"),
                        true,
                    ),
                ] {
                    row = row.child(action(key, icon, label.to_string(), label).on_click(
                        model_listener(model, move |s, _, _, cx| {
                            s.ask_transcription(id, follow, cx)
                        }),
                    ));
                }
            }
        }
        if body {
            let selected = d.menu == Some(Menu::Formats);
            row = row.child(div().flex_1()).child(
                note_control!(
                    d,
                    "format",
                    tool(
                        ("note-format", id.0),
                        loc.pick("/  格式", "/  Format"),
                        selected,
                        t,
                    )
                )
                .stop_mouse_down(MouseButton::Left)
                .on_click(model_listener(model, move |s, _, _, cx| {
                    s.set_note_menu(id, (!selected).then_some(Menu::Formats), cx)
                })),
            );
        }
    }
    if !body && available {
        row = row
            .child(div().flex_1())
            .children(reading::back_to_playback(model, d, cx));
    }
    if !native && !n.lines.is_empty() {
        let mut transcript = vstack(4.)
            .id(("asr", id.0))
            .w_full()
            .max_h(px(138.))
            .overflow_y_scroll();
        for (key, line) in n.lines.iter().rev() {
            let line_id = *key;
            let ms = line.ms;
            let media = line.media.clone();
            transcript = transcript.child(
                hstack(4.)
                    .id(format!("speech-line-{}-{line_id}", id.0))
                    .group("transcript")
                    .w_full()
                    .flex_none()
                    .child(
                        Button::ghost(format!("note-at-{}-{line_id}", id.0), t)
                            .text_color(t.accent)
                            .child(reading::time(ms))
                            .on_click(model_listener(model, move |s, _, _, cx| {
                                s.note_seek(id, ms, Some(&media), cx)
                            })),
                    )
                    .child(
                        vstack(3.)
                            .flex_1()
                            .min_w_0()
                            .child(line.text.clone())
                            .when_some(line.summary.clone(), |v, text| {
                                v.child(div().text_color(t.text_dim).child(text))
                            }),
                    )
                    .child(reading::add_transcript_button(
                        model, id, line_id, false, loc, t,
                    )),
            );
        }
        section = section.child(transcript);
    }
    Some(section.child(row).into_any_element())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_displayed_offer_can_start_one_transcription() {
        let offer = Rc::new(Clip {
            source: Source {
                generation: None,
                load: 4,
                track: Some(2),
                media: "one".into(),
            },
            path: PathBuf::from("clip"),
            service: SpeechService {
                endpoint: "http://localhost/transcribe".into(),
                model: "model".into(),
            },
            start: 2.,
            end: 10.,
            follow: false,
        });
        let mut book = Notebook {
            consent: Some(offer.clone()),
            ..Default::default()
        };
        let retry = Rc::new((*offer).clone());
        assert!(book.take_consent(&retry).is_none());
        assert!(book.take_consent(&offer).is_some());
        assert!(book.take_consent(&offer).is_none());
        book.consent = Some(retry.clone());
        assert!(book.take_consent(&offer).is_none());
        book.reset_media();
        assert!(book.take_consent(&retry).is_none());
    }

    #[test]
    fn transcript_clicks_follow_the_same_line_across_eviction_and_expire_on_reset() {
        let mut book = Notebook {
            revision: u64::MAX - 1,
            ..Default::default()
        };
        let line = |ms| Line {
            ms,
            media: "a".into(),
            text: ms.to_string(),
            summary: None,
        };
        for ms in 0..64 {
            book.push_line(line(ms));
        }
        let first = book.lines[0].0;
        let second = book.lines[1].0;
        book.push_line(line(64));
        assert!(book.line(first).is_none());
        assert_eq!(book.line(second).unwrap().ms, 1);
        book.reset_media();
        book.push_line(line(65));
        assert!(book.line(second).is_none());
    }

    #[test]
    fn reset_media_clears_state_while_monotonically_advancing_revision() {
        let mut nb = Notebook::default();
        assert_eq!(nb.revision, 0);

        nb.push_line(Line {
            ms: 1_200,
            media: "media-a".into(),
            text: "Media A transcript".into(),
            summary: Some("A".into()),
        });
        nb.failure = Some((false, SpeechFailure::Service));
        let media_a_rev = nb.revision;
        assert_eq!(media_a_rev, 1);

        nb.reset_media();
        assert!(nb.lines.is_empty());
        assert!(nb.failure.is_none());
        assert!(nb.job.is_none());
        assert!(nb.consent.is_none());
        assert_eq!(nb.revision, 2);

        // First transcript line on Media B must never collide with Media A's cached revision.
        nb.revision = nb.revision.wrapping_add(1);
        assert_ne!(nb.revision, media_a_rev);
        assert_eq!(nb.revision, 3);

        nb.revision = u64::MAX;
        nb.reset_media();
        assert_eq!(nb.revision, 0);
    }
}
