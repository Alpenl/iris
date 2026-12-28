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
    consent: Option<Clip>,
    pub(super) lines: Vec<(u64, Line)>,
    pub(super) revision: u64,
    message: Option<&'static str>,
}
impl Notebook {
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
    revision: u64,
    range: Range<usize>,
}

impl WindowShell {
    fn note_access(&self, id: Id, cap: Capability) -> Option<MarkdownOptions> {
        let d = self.panels.docs.get(&id)?;
        if self.visible_document_panel(d).is_none()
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
        let Some(mut cursor) = self.note_cursor(id) else {
            return;
        };
        cursor.range = cursor.range.end..cursor.range.end;
        self.insert_note(id, Some(cursor), &format!("\n{link} {label} "), cx);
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
            self.note_source(id, false),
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
                _task: task,
            });
            d.notebook.message = None;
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
            self.show_error_toast("请选择本地视频的内置音轨，并关闭隐私模式", cx);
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
            self.show_error_toast("当前媒体没有可转写的片段", cx);
            return;
        }
        if let Some(d) = self.panels.docs.get_mut(&id) {
            d.notebook.consent = Some(Clip {
                source,
                path,
                service,
                start,
                end,
                follow,
            });
            d.notebook.message = None;
        }
        self.notify_ui(cx);
    }
    fn begin_transcription(&mut self, id: Id, cx: &mut Context<Self>) {
        let Some(clip) = self
            .panels
            .docs
            .get_mut(&id)
            .and_then(|d| d.notebook.consent.take())
        else {
            return;
        };
        if !self.same_source(id, &clip.source)
            || self.panels.docs.values().any(|d| d.notebook.job.is_some())
        {
            self.show_error_toast("音轨或会话已变化，或有其他任务正在进行", cx);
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
            let mut message = "转写完成";
            let deadline = Instant::now() + Duration::from_secs(15 * 60);
            while pos + 0.02 < clip.end && !signal.is_cancelled() {
                if Instant::now() > deadline {
                    message = "授权已到期，请重新开始";
                    break;
                }
                let next = (pos + BLOCK).min(clip.end);
                let Ok(Some((clock, paused))) = this.update(cx, |shell, _| {
                    let st = shell.playback_view().state();
                    shell
                        .same_source(id, &clip.source)
                        .then_some((st.time_pos, st.paused))
                }) else {
                    message = "媒体或授权已变化";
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
                    message = "音轨解码失败";
                    break;
                };
                if !this
                    .update(cx, |shell, _| shell.same_source(id, &clip.source))
                    .unwrap_or(false)
                    || signal.is_cancelled()
                {
                    message = "媒体或授权已变化";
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
                    message = "转写失败，请检查服务和模型";
                    break;
                };
                let applied = this
                    .update(cx, |shell, cx| {
                        if signal.is_cancelled() || !shell.same_source(id, &clip.source) {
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
                    message = "媒体或授权已变化";
                    break;
                }
                pos = next;
            }
            let _ = this.update(cx, |shell, cx| {
                if let Some(d) = shell.panels.docs.get_mut(&id)
                    && !signal.is_cancelled()
                {
                    d.notebook.job = None;
                    d.notebook.message = Some(message);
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
            d.notebook.message = Some("已停止");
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
                note.message = Some("已停止");
                cx.notify();
            }
        }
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
            text += &format!("**摘要**\n\n{}\n\n", quote(summary));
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
    let native = d.info.local.is_some();
    let shell = model.read(cx);
    let available = shell.note_access(id, Capability::ControlPlayback).is_some();
    if (d.focus_mode || (native && (d.tab() == reading::Tab::History || !available)))
        && n.job.is_none()
        && n.consent.is_none()
    {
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
        let mode = if clip.follow {
            "跟播转写，每 8 秒发送一次"
        } else {
            "发送一个音频片段"
        };
        section = section.child(
            vstack(4.)
                .p(px(8.))
                .w_full()
                .bg(t.selected)
                .rounded(t.radius_sm)
                .child(format!("{} · {mode}", d.info.owner))
                .child(format!(
                    "音轨 {}   {} – {}",
                    clip.source.track.unwrap_or_default(),
                    stamp((clip.start * 1000.) as u64),
                    stamp((clip.end * 1000.) as u64)
                ))
                .child(format!("模型   {}", clip.service.model))
                .child(
                    div()
                        .id(("speech-endpoint", id.0))
                        .w_full()
                        .overflow_x_scroll()
                        .whitespace_nowrap()
                        .child(clip.service.endpoint.clone()),
                )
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
                        s.begin_transcription(id, cx)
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
        if native && d.tab() == reading::Tab::Body {
            row = row.child(
                div()
                    .text_size(t.text_xs)
                    .text_color(t.text_muted)
                    .px(px(5.))
                    .child(reading::clock(shell)),
            );
        }
        if d.tab() == reading::Tab::Body {
            row = row.child(action("time", Icon::Bookmark, "插入当前时间").on_click(
                model_listener(model, move |s, _, _, cx| s.note_timestamp(id, false, cx)),
            ));
            let audio =
                model.read(cx).playback_view().kind() == Some(iris_core::library::Kind::Audio);
            if options.video_frame && !audio {
                row = row.child(
                    action("frame", Icon::Camera, "插入帧")
                        .on_click(model_listener(model, move |s, _, _, cx| {
                            s.note_capture(id, cx)
                        })),
                );
            }
            if options.subtitle_cue {
                row = row.child(action("cue", Icon::Subtitles, "摘录字幕").on_click(
                    model_listener(model, move |s, _, _, cx| s.note_timestamp(id, true, cx)),
                ));
            }
        }
        if options.transcription && (!native || d.tab() == reading::Tab::Transcript) {
            if native {
                row = row
                    .child(
                        button("clip", "转写 8 秒")
                            .on_click(model_listener(model, move |s, _, _, cx| {
                                s.ask_transcription(id, false, cx)
                            })),
                    )
                    .child(
                        button("follow", "跟播转写")
                            .on_click(model_listener(model, move |s, _, _, cx| {
                                s.ask_transcription(id, true, cx)
                            })),
                    );
            } else {
                row = row
                    .child(
                        action("clip", Icon::Audio, "转写 8 秒")
                            .on_click(model_listener(model, move |s, _, _, cx| {
                                s.ask_transcription(id, false, cx)
                            })),
                    )
                    .child(
                        action("follow", Icon::Repeat, "跟播")
                            .on_click(model_listener(model, move |s, _, _, cx| {
                                s.ask_transcription(id, true, cx)
                            })),
                    );
            }
        }
    }
    if n.consent.is_none() {
        if native && d.tab() == reading::Tab::Body && n.job.is_none() {
            let expanded = d.info.local.as_ref().unwrap().reader.more;
            row = row.child(
                action("more", Icon::More, "逐帧和字幕定位")
                    .selected(expanded)
                    .on_click(model_listener(model, move |s, _, _, cx| {
                        if let Some(reader) = s.note_reader(id) {
                            reader.more = !reader.more;
                            s.notify_ui(cx);
                        }
                    })),
            );
            if expanded {
                let mut navigation = hstack(1.).flex_wrap();
                for (key, label, frame, forward) in [
                    ("back", "上一帧", true, false),
                    ("forward", "下一帧", true, true),
                    ("prev", "上一句", false, false),
                    ("next", "下一句", false, true),
                ] {
                    navigation = navigation.child(
                        button(key, label)
                            .border_0()
                            .px(px(4.))
                            .text_size(t.text_xs)
                            .on_click(model_listener(model, move |s, _, _, cx| {
                                if s.note_access(id, Capability::ControlPlayback).is_none() {
                                    return;
                                }
                                let out = if frame {
                                    s.app.frame_step(forward)
                                } else {
                                    s.app.seek_subtitle_cue(forward)
                                };
                                s.apply_playback_action(out, cx);
                            })),
                    );
                }
                section = section.child(navigation.justify_center());
            }
        }
        row = row.children(extra);
    }
    if let Some(text) = n.message {
        section = section.child(div().text_color(t.text_dim).child(text));
    }
    if !native && !n.lines.is_empty() {
        let mut transcript = vstack(6.)
            .id(("asr", id.0))
            .w_full()
            .max_h(px(138.))
            .overflow_y_scroll();
        for (key, line) in n.lines.iter().rev() {
            let line_id = *key;
            let ms = line.ms;
            let media = line.media.clone();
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
                                Button::ghost(format!("note-at-{}-{line_id}", id.0), t)
                                    .h(t.control_h_sm)
                                    .px(px(7.))
                                    .text_color(t.accent)
                                    .child(stamp(ms))
                                    .on_click(model_listener(model, move |s, _, _, cx| {
                                        s.note_seek(id, ms, Some(&media), cx)
                                    })),
                            )
                            .child(button(&format!("add-{line_id}"), "加入笔记").on_click(
                                model_listener(model, move |s, _, _, cx| {
                                    s.insert_transcript(id, line_id, cx)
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

#[cfg(test)]
mod tests {
    use super::*;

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
        nb.message = Some("转写完成");
        let media_a_rev = nb.revision;
        assert_eq!(media_a_rev, 1);

        nb.reset_media();
        assert!(nb.lines.is_empty());
        assert!(nb.message.is_none());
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
