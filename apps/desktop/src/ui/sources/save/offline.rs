//! Independent offline-package review. No playlist, grant or destination is
//! recovered across a window, a profile switch, or a fresh directory listing.
use super::{Desktop, Mode, Panel, Phase, Session, Target, target};
use crate::ui::{
    kit::{Appearance, BannerTone, status_banner, vstack},
    sources::{
        Action as Control, Place,
        archive::display::{lead, note},
        media,
    },
};
use gpui::{Context, Div, Task, Window, prelude::*};
use iris_app::{
    download::{DownloadError, HlsDownload},
    resources::{
        ReadError,
        hls::offline::{End, Intent, MAX_CAPTION_BYTES, Summary, caption_digest},
        strong_http_revision,
    },
};
use iris_base::{fs_util::new_file::NewFile, rt::CancelToken};
use std::{path::Path, time::Instant};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::ui::sources) enum Action {
    Review,
    Caption,
    Duration,
    Pick,
    Start,
    Exit,
}

struct Caption {
    row: usize,
    name: String,
    bytes: u64,
}

struct Draft {
    intent: Intent,
    captions: Vec<Caption>,
    selected: Option<usize>,
    target: Option<(NewFile, String)>,
}

enum Stage {
    Review(Draft),
    Saving {
        session: u64,
        cancel: CancelToken,
        path: String,
        intent: Intent,
    },
    Finished {
        result: Result<Summary, DownloadError>,
        path: String,
    },
}

pub(in crate::ui::sources) struct Save {
    owner: CancelToken,
    stage: Stage,
    work: Option<Task<()>>,
}

impl Drop for Save {
    fn drop(&mut self) {
        self.owner.cancel();
        if let Stage::Saving { cancel, .. } = &self.stage {
            cancel.cancel();
        }
    }
}

impl Draft {
    fn new(session: &Session, live: bool) -> Self {
        let mut captions = Vec::new();
        if !live {
            for (row, entry) in session.rows().iter().enumerate() {
                let Target::File {
                    url,
                    size: Some(bytes),
                    etag: Some(tag),
                } = &entry.target
                else {
                    continue;
                };
                let Some(leaf) = url.as_str().strip_prefix(session.folder().url().as_str()) else {
                    continue;
                };
                if caption_digest(leaf).is_some()
                    && (1..=MAX_CAPTION_BYTES as u64).contains(bytes)
                    && strong_http_revision(tag)
                    && session.unique_leaf_row(leaf) == Some(row)
                {
                    captions.push(Caption {
                        row,
                        name: entry.name.clone(),
                        bytes: *bytes,
                    });
                }
            }
        }
        Self {
            intent: if live {
                Intent::Record { seconds: 30 }
            } else {
                Intent::Vod
            },
            captions,
            selected: None,
            target: None,
        }
    }

    fn caption(&self) -> Option<&Caption> {
        self.captions.get(self.selected?)
    }

    fn next_caption(&mut self) {
        let next = self.selected.map_or(0, |i| i + 1);
        self.selected = (next < self.captions.len()).then_some(next);
    }
}

impl Action {
    pub(in crate::ui::sources) fn place(self) -> Place {
        match self {
            Self::Review | Self::Pick | Self::Caption | Self::Duration => Place::Choice,
            Self::Start => Place::Main,
            Self::Exit => Place::Answer,
        }
    }

    pub(in crate::ui::sources) fn label(self, panel: &Panel, a: Appearance) -> String {
        let stage = panel.offline.as_ref().map(|save| &save.stage);
        let (zh, en) = match self {
            Self::Review if panel.playlist.as_ref().is_some_and(media::Playlist::live) => {
                ("核对限时录制权限", "Review recording permission")
            }
            Self::Review => ("核对离线保存权限", "Review offline save permission"),
            Self::Duration => ("切换录制时长上限", "Change recording duration limit"),
            Self::Caption => ("切换字幕或不保存字幕", "Cycle captions or skip captions"),
            Self::Pick => ("选择新 ZIP 文件", "Choose a new ZIP file"),
            Self::Start
                if matches!(
                    stage,
                    Some(Stage::Review(Draft {
                        intent: Intent::Record { .. },
                        ..
                    }))
                ) =>
            {
                ("我有录制许可，开始录制", "I have permission to record")
            }
            Self::Start => ("我有保存许可，开始保存", "I have permission to save"),
            Self::Exit => match stage {
                Some(Stage::Saving { .. }) => ("取消并断开", "Cancel and disconnect"),
                Some(Stage::Finished { .. }) => ("返回来源目录", "Back to source folder"),
                _ => ("返回分片核对", "Back to segment review"),
            },
        };
        a.label(zh, en).to_owned()
    }
}

fn limit(intent: Intent, en: bool) -> String {
    match intent {
        Intent::Record { seconds } if en => format!("Record up to {seconds} seconds of complete segments, 32 segments or 16 MiB. Refresh this folder until the first limit or gap. No backfill."),
        Intent::Record { seconds } => format!("按清单时长最多录制 {seconds} 秒、32 个完整分片或 16 MiB。定期重读当前目录，到限或遇到断档即停，标记缺段，不回补。"),
        Intent::Vod if en => "Keep this rendition, its embedded tracks and the selected WebVTT file. Only the files you approve are read again.".to_owned(),
        Intent::Vod => "保存所选清单的画质、内嵌音轨和勾选的 WebVTT 字幕。只重新读取你确认的文件。".to_owned(),
    }
}

pub(in crate::ui::sources) fn completion(summary: Summary, en: bool) -> String {
    let reason = match (summary.end, en) {
        (End::Gap { first, last }, true) => {
            format!("Stopped before missing segments {first}–{last}")
        }
        (End::Gap { first, last }, false) => format!("已在断档前停止，缺少序号 {first}–{last}"),
        (End::Stalled, true) => "Stopped after three unchanged windows".into(),
        (End::Stalled, false) => "连续三次没有新分片，已停止".into(),
        (End::Limit, true) => "Recording limit reached".into(),
        (End::Limit, false) => "录制已到上限".into(),
        (End::EndList, true) => "Stream ended".into(),
        (End::EndList, false) => "直播已结束".into(),
        (End::Vod, true) => "VOD saved".into(),
        (End::Vod, false) => "点播已保存".into(),
    };
    let subs = if summary.subtitles {
        if en { " with captions" } else { "，含字幕" }
    } else {
        ""
    };
    if en {
        format!(
            "{reason}. {} segments{subs}, {:.3} seconds, {} bytes.",
            summary.segments,
            summary.duration.as_secs_f64(),
            summary.bytes
        )
    } else {
        format!(
            "{reason}。共 {} 段{subs}，清单时长 {:.3} 秒，{} 字节。",
            summary.segments,
            summary.duration.as_secs_f64(),
            summary.bytes
        )
    }
}

impl Save {
    pub(in crate::ui::sources) fn session_id(&self) -> Option<u64> {
        match self.stage {
            Stage::Saving { session, .. } => Some(session),
            _ => None,
        }
    }

    pub(in crate::ui::sources) fn escape(&self) -> Control {
        Control::Offline(Action::Exit)
    }

    pub(in crate::ui::sources) fn controls(&self, add: &mut impl FnMut(Control)) {
        add(self.escape());
        if let Stage::Review(draft) = &self.stage
            && self.work.is_none()
        {
            if !draft.captions.is_empty() {
                add(Control::Offline(Action::Caption));
            }
            if matches!(draft.intent, Intent::Record { .. }) {
                add(Control::Offline(Action::Duration));
            }
            add(Control::Offline(Action::Pick));
            if draft.target.is_some() {
                add(Control::Offline(Action::Start));
            }
        }
    }

    pub(in crate::ui::sources) fn contents(
        &self,
        panel: &Panel,
        a: Appearance,
        address: impl Fn(&str) -> Div,
    ) -> Div {
        let t = a.tokens();
        let en = a.english();
        let body = vstack(10.).w_full().flex_none();
        match &self.stage {
            Stage::Saving { path, intent, .. } => body
                .child(address(path))
                .child(status_banner(
                    "offline-saving",
                    a.label(
                        "正在核对版本和分段摘要，完成前可以取消。",
                        "Checking versions and segment digests. You can cancel before completion.",
                    ),
                    BannerTone::Accent,
                    t,
                ))
                .child(note(limit(*intent, en), t)),
            Stage::Finished { result: Err(error), .. } => body.child(status_banner(
                "offline-failure", failed(*error, en), BannerTone::Danger, t,
            )),
            Stage::Finished { result: Ok(summary), path } => body
                .child(address(path))
                .child(status_banner(
                    "offline-complete", completion(*summary, en), BannerTone::Accent, t,
                ))
                .child(note(
                    a.label(
                        "断网后，在来源窗口选择本地 ZIP，允许读取目录，再选“校验并播放离线包”。",
                        "Offline, choose the local ZIP in Sources, allow the index, then select Verify and play offline.",
                    ),
                    t,
                )),
            Stage::Review(draft) => {
                let mut body = body;
                if let Some(plan) = &panel.playlist {
                    body = body.child(lead(plan.summary(en), t));
                }
                if let Some(session) = &panel.session
                    && let Some(entry) = panel.selected.and_then(|i| session.rows().get(i))
                    && let Target::File { url, .. } = &entry.target
                {
                    body = body.child(address(url.as_str()));
                }
                body = body.child(lead(limit(draft.intent, en), t));
                if draft.intent == Intent::Vod {
                    if let Some(caption) = draft.caption() {
                        let selected = a.label("所选字幕", "Selected captions");
                        body = body
                            .child(note(format!("{selected} · {} B", caption.bytes), t))
                            .child(address(&caption.name));
                    } else {
                        let count = draft.captions.len();
                        let summary = if en {
                            format!("No captions selected. {count} eligible SHA-256 named WebVTT files in this folder.")
                        } else {
                            format!("未选字幕。当前目录有 {count} 个可选的 SHA-256 命名 WebVTT 文件。")
                        };
                        body = body.child(note(summary, t));
                    }
                }
                body = body.child(note(a.label(
                    "仅保存获准长期保留的内容。将新建独立 ZIP，不覆盖文件。断开来源或清空缓存不会删除已保存的文件。来源禁止保存时停止。",
                    "Only save content you may keep permanently. Creates a new ZIP without overwriting. Disconnecting or clearing the cache leaves it intact. Storage restrictions stop the save."
                ), t));
                if let Some((_, path)) = &draft.target {
                    body = body.child(note(a.label("保存位置", "Destination"), t)).child(address(path));
                }
                body
            }
        }
    }
}

fn failed(error: DownloadError, en: bool) -> &'static str {
    let (zh, english) = match error {
        DownloadError::WaitingForSpace => (
            "空间不足，未提交离线包。",
            "Insufficient space. No package saved.",
        ),
        DownloadError::Output(_) => (
            "目标已有文件或无法安全写入，请重新选择。",
            "Destination occupied or unsafe. Choose again.",
        ),
        DownloadError::Read(ReadError::Denied | ReadError::Revoked | ReadError::Expired) => (
            "未获得保留许可、来源禁止存储或授权已失效。未提交离线包。",
            "Save permission unavailable, storage forbidden or authorization expired. No package saved.",
        ),
        _ => (
            "无法核对来源、分片、字幕或版本，未提交离线包。请刷新后重试。",
            "Could not verify source, media, captions or version. No package saved. Refresh and try again.",
        ),
    };
    if en { english } else { zh }
}

impl Desktop {
    pub(in crate::ui::sources) fn hls_save_action(
        &mut self,
        action: Action,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(panel) = self.sources.as_mut() else {
            return;
        };
        let a = self.appearance;
        match action {
            Action::Review => {
                let (Some(session), Some(plan)) = (panel.session.as_ref(), panel.playlist.as_ref())
                else {
                    return;
                };
                if !session.confirmed_local()
                    || session.is_authenticated()
                    || !self.inputs.current(plan.revision)
                {
                    return;
                }
                panel.offline = Some(Save {
                    owner: CancelToken::new(),
                    stage: Stage::Review(Draft::new(session, plan.live())),
                    work: None,
                });
            }
            Action::Exit => {
                if let Some(id) = panel.offline.as_ref().and_then(Save::session_id) {
                    self.remote_queue.revoke_source(id);
                    panel.disconnect_with_ui(cx);
                } else {
                    panel.offline = None;
                }
            }
            Action::Start => {
                if let Some(review) = &panel.playlist
                    && self.inputs.current(review.revision)
                    && panel.start_offline(window, cx).is_ok()
                {
                    panel.mount(window, cx);
                    return;
                }
                panel.offline = None;
                panel.cancel_reading();
                panel.notice = Some(failed(DownloadError::Read(ReadError::Changed), a.english()));
            }
            Action::Caption | Action::Duration | Action::Pick => {
                let Some(save) = panel.offline.as_mut() else {
                    return;
                };
                let Stage::Review(draft) = &mut save.stage else {
                    return;
                };
                match action {
                    Action::Caption => draft.next_caption(),
                    Action::Duration => {
                        if let Intent::Record { seconds } = &mut draft.intent {
                            *seconds = match *seconds {
                                30 => 60,
                                60 => 120,
                                _ => 30,
                            };
                        }
                    }
                    Action::Pick => {
                        draft.target = None;
                        panel.notice = None;
                        save.choose(window, cx);
                    }
                    _ => return,
                }
                if action != Action::Pick {
                    panel.focus_action(Control::Offline(action), window, cx);
                    return;
                }
            }
        }
        panel.mount(window, cx);
    }
}

impl Save {
    fn choose(&mut self, window: &mut Window, cx: &mut Context<Desktop>) {
        let picked = cx.prompt_for_new_path(Path::new(""), Some("Iris-HLS.zip"));
        let owner = self.owner.clone();
        self.work = Some(cx.spawn_in(window, async move |weak, cx| {
            let output = match picked.await {
                Ok(Ok(Some(path))) if !owner.is_cancelled() => cx
                    .background_executor()
                    .spawn(async move { zip_target(&path) })
                    .await
                    .map(Some),
                Ok(Ok(None)) => Ok(None),
                _ => Err(std::io::ErrorKind::InvalidInput.into()),
            };
            let _ = weak.update_in(cx, |host, window, cx| {
                let profile = host.source_profile();
                let Some(panel) = &mut host.sources else {
                    return;
                };
                let Some(save) = panel
                    .offline
                    .as_mut()
                    .filter(|s| s.owner.same_token(&owner))
                else {
                    return;
                };
                if host.mode != Mode::Normal
                    || host.player.phase() == Phase::Closed
                    || panel.profile != profile
                {
                    panel.disconnect_with_ui(cx);
                } else if let Stage::Review(draft) = &mut save.stage {
                    save.work = None;
                    match output {
                        Ok(Some(target)) => draft.target = Some(target),
                        Ok(None) => {}
                        Err(_) => {
                            panel.notice = Some(host.appearance.label(
                                "请选择可写入、尚不存在的新 .zip 文件。",
                                "Choose a writable new .zip file that does not already exist.",
                            ))
                        }
                    }
                }
                panel.mount(window, cx);
            });
        }));
    }
}

fn zip_target(path: &Path) -> std::io::Result<(NewFile, String)> {
    if !path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("zip"))
    {
        return Err(std::io::ErrorKind::InvalidInput.into());
    }
    target::capture(path)
}

impl Panel {
    fn start_offline(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Desktop>,
    ) -> Result<(), ReadError> {
        let save = self.offline.as_mut().ok_or(ReadError::Denied)?;
        let Stage::Review(draft) = &mut save.stage else {
            return Err(ReadError::Denied);
        };
        let (target, path) = draft.target.take().ok_or(ReadError::Denied)?;
        let intent = draft.intent;
        let (plan, selection) = self
            .playlist
            .take()
            .ok_or(ReadError::Denied)?
            .for_download(
                self.session.as_mut().ok_or(ReadError::Denied)?,
                self.selected.ok_or(ReadError::Denied)?,
                self.reading.as_ref().ok_or(ReadError::Denied)?,
                draft.caption().map(|c| c.row),
            )?;
        let mut session = self.session.take().ok_or(ReadError::Denied)?;
        let owner = save.owner.clone();
        save.stage = Stage::Saving {
            session: session.id(),
            cancel: session.cancellation(),
            path,
            intent,
        };
        self.reading = None;
        self.selected = None;
        let executor = cx.background_executor().clone();
        let start =
            executor.spawn(async move { HlsDownload::start(&plan, selection, intent, target) });
        save.work = Some(cx.spawn_in(window, async move |weak, cx| {
            let mut next = start.await;
            let outcome = loop {
                let task = match next {
                    Ok(task) => task,
                    Err(error) => break Err(error),
                };
                let Some(delay) = task.interval() else {
                    break executor
                        .spawn(async move {
                            task.finish(|vtt| {
                                iris_media::SubtitleTrack::parse("vtt", vtt).is_some()
                            })
                        })
                        .await;
                };
                executor.timer(delay).await;
                (next, session) = executor
                    .spawn(async move {
                        let next = media::advance_recording(&mut session, task);
                        (next, session)
                    })
                    .await;
            };
            let _ = weak.update_in(cx, |host, window, cx| {
                let profile = host.source_profile();
                let Some(panel) = &mut host.sources else {
                    return;
                };
                let Some(save) = panel
                    .offline
                    .as_mut()
                    .filter(|s| s.owner.same_token(&owner))
                else {
                    return;
                };
                let Stage::Saving {
                    session: expected,
                    cancel,
                    path,
                    ..
                } = &mut save.stage
                else {
                    return;
                };
                if host.mode != Mode::Normal
                    || host.player.phase() == Phase::Closed
                    || panel.profile != profile
                    || session.id() != *expected
                    || !session.cancellation().same_token(cancel)
                    || Instant::now() >= session.expires
                    || cancel.is_cancelled()
                {
                    panel.disconnect_with_ui(cx);
                    panel.notice = Some(host.appearance.label(
                        "来源授权已失效，请在所选位置核对导出结果。",
                        "Source authorization ended. Check the chosen destination for the result.",
                    ));
                } else {
                    let path = std::mem::take(path);
                    save.work = None;
                    panel.session = Some(session);
                    save.stage = Stage::Finished {
                        path,
                        result: outcome,
                    };
                }
                panel.mount(window, cx);
            });
        }));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::sources::session::tests::{listener, seed_propfind};

    #[test]
    fn only_explicit_eligible_captions_and_new_zip_destinations_can_be_used() {
        let (server, review) = listener();
        let mut session = review.approve(7).unwrap();
        let leaf = format!("{}.vtt", "5".repeat(64));
        let large = format!("{}.vtt", "4".repeat(64));
        let weak = format!("{}.vtt", "3".repeat(64));
        seed_propfind(
            &server,
            &mut session,
            &[
                ("notes.vtt", 48, "\"v1\""),
                (&weak, 25, "W/\"v1\""),
                (&leaf, 80, "\"v1\""),
                (&large, MAX_CAPTION_BYTES as u64 + 1, "\"v1\""),
            ],
        );
        let mut draft = Draft::new(&session, false);
        assert!(draft.target.is_none() && draft.caption().is_none());
        draft.next_caption();
        assert_eq!(draft.caption().unwrap().row, 2);
        draft.next_caption();
        assert!(draft.caption().is_none());
        let live = Draft::new(&session, true);
        assert!(live.captions.is_empty());
        assert_eq!(live.intent, Intent::Record { seconds: 30 });
        let dir = tempfile::tempdir().unwrap();
        assert!(zip_target(&dir.path().join("file.mp4")).is_err());
        let path = dir.path().join("saved.ZIP");
        assert!(zip_target(&path).is_ok());
        assert!(!path.exists());
        std::fs::write(&path, b"existing").unwrap();
        assert!(zip_target(&path).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"existing");
    }

    #[test]
    fn abandoning_the_panel_interrupts_its_transferred_session() {
        let (_server, review) = listener();
        let session = review.approve(7).unwrap();
        let save = Save {
            owner: CancelToken::new(),
            stage: Stage::Saving {
                session: session.id(),
                cancel: session.cancellation(),
                path: "saved.zip".into(),
                intent: Intent::Record { seconds: 30 },
            },
            work: None,
        };
        assert_eq!(save.session_id(), Some(session.id()));
        assert!(!session.cancellation().is_cancelled());
        drop(save);
        assert!(session.cancellation().is_cancelled());
    }
}
