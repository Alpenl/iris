//! The user selects one existing local SubRip result for one learning panel.
//! Its words never go to a guest, recognition service or playback track.
#[cfg(test)]
mod attachment;
mod export;
mod lines;
mod link;

use super::{
    Capability, Contribution, Desktop, Mode, Panel, Purpose, SingleLine, Target, foreground,
    panel::document,
};
use crate::startup::Selection;
use gpui::{Context, Div, Entity, PathPromptOptions, Stateful, Window, prelude::*};
use iris_app::{Command, Receipt, shortcuts::Content};
use lines::Lines;
pub(in crate::ui) use link::Link;
use std::{path::Path, rc::Rc, sync::Arc, time::Duration};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Control {
    Choose,
    Earlier,
    Later,
    Pin,
    Follow,
    Jump,
    Quote,
    Find,
    FindPrevious,
    FindNext,
    EndFind,
    ExportMatches,
    Remove,
}
use Control::*;

impl Control {
    pub(super) fn strings(self) -> (&'static str, &'static str) {
        match self {
            Choose => ("study-srt-choose", "选择本地转写 SRT"),
            Earlier => ("study-srt-earlier", "上一句"),
            Later => ("study-srt-later", "下一句"),
            Pin => ("study-srt-pin", "选中当前句"),
            Follow => ("study-srt-follow", "恢复跟随"),
            Jump => ("study-srt-jump", "定位到所选句首"),
            Quote => ("study-srt-quote", "摘录所选句"),
            Find => ("study-srt-find", "查找转写"),
            FindPrevious => ("study-srt-find-previous", "上一条匹配"),
            FindNext => ("study-srt-find-next", "下一条匹配"),
            EndFind => ("study-srt-find-close", "结束查找"),
            ExportMatches => ("study-srt-find-export", "导出匹配句为 SRT"),
            Remove => ("study-srt-remove", "移除转写"),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Cut {
    target: Target,
    duration: Duration,
    audio: super::transcription::TrackGeneration,
}

pub(super) struct Document {
    cut: Cut,
    digest: String,
    lines: Lines,
    query: Option<Entity<SingleLine>>,
    pub(super) sent: Option<Command>,
}

fn settle(sent: &mut Option<Command>, receipts: &[Receipt]) -> Option<bool> {
    let req = (*sent)?;
    let applied = if receipts.contains(&Receipt::Rejected(req)) {
        false
    } else if receipts.contains(&Receipt::Applied(req)) {
        true
    } else {
        return None;
    };
    *sent = None;
    Some(applied)
}

pub(super) fn allowed(entry: &Contribution) -> bool {
    entry.mode == Mode::Editor
        && [
            Capability::UiDockPanel,
            Capability::ReadState,
            Capability::ReadSubtitleCue,
        ]
        .into_iter()
        .all(|cap| entry.auth.contains(cap))
}

impl Panel {
    pub(super) fn transcript_query(&self) -> Option<&Entity<SingleLine>> {
        if self.pending.is_some() || self.review.is_some() || self.discard {
            return None;
        }
        self.transcript.as_ref()?.query.as_ref()
    }

    pub(super) fn transcript_controls(&self, entry: &Contribution) -> Vec<Control> {
        if !allowed(entry) || self.catalog.is_none() {
            return Vec::new();
        }
        let Some(doc) = &self.transcript else {
            return vec![Choose];
        };
        let mut actions = if doc.query.is_some() {
            let mut find = vec![FindPrevious, FindNext, EndFind];
            if doc.lines.match_position().is_some() {
                find.push(ExportMatches);
            }
            find
        } else {
            vec![Earlier, Later, Find]
        };
        if doc.lines.selected().is_some() {
            if doc.query.is_none() {
                actions.push(Follow);
            }
            actions.push(Jump);
            if self.row().is_some() {
                actions.push(Quote);
            }
        } else if doc.query.is_none() {
            actions.push(Pin);
        }
        actions.push(Remove);
        actions
    }
}

pub(super) fn stamp(ms: u64) -> String {
    format!(
        "{:02}:{:02}:{:02}.{:03}",
        ms / 3_600_000,
        ms / 60_000 % 60,
        ms / 1000 % 60,
        ms % 1000
    )
}

fn read(path: &Path, duration: Duration) -> Option<Lines> {
    if !path.is_absolute()
        || !crate::startup::is_local_path(path)
        || !path.extension()?.eq_ignore_ascii_case("srt")
    {
        return None;
    }
    let path = crate::startup::resolve_local(path)?;
    path.extension()?
        .eq_ignore_ascii_case("srt")
        .then_some(())?;
    Lines::new(
        Selection::subtitle_file(&path)?,
        duration.as_millis().try_into().ok()?,
    )
}

impl Desktop {
    fn transcript_cut(&self) -> Option<Cut> {
        let target = self.current_media()?;
        let state = self.player.state();
        let audio = self
            .study
            .panel
            .as_ref()?
            .transcription
            .current_generation();
        let duration = state.duration?;
        (!self.reference_mode().preview()
            && self.source_playback.is_none()
            && matches!(self.shortcut_content(), Content::Video | Content::Audio)
            && self.command_owner() == Some(target.load)
            && self.subtitle_owner() == Some(target.load)
            && audio.track == state.audio
            && !duration.is_zero())
        .then_some(Cut {
            target,
            duration,
            audio,
        })
    }

    fn transcript_ms(&self) -> u64 {
        self.player
            .state()
            .timeline_position()
            .as_millis()
            .try_into()
            .unwrap_or(u64::MAX)
    }

    /// What the current line is, and its words.
    pub(super) fn transcript_view(
        &self,
        panel: &Panel,
        entry: &Contribution,
    ) -> Option<(Vec<String>, Stateful<Div>)> {
        let doc = panel.transcript.as_ref()?;
        if !allowed(entry) || self.transcript_cut() != Some(doc.cut) || panel.discard {
            return None;
        }
        let t = self.appearance.tokens();
        let mode = if doc.lines.selected().is_some() {
            "已选中"
        } else {
            "跟随播放"
        };
        let mut about = vec!["本地 SRT".to_owned(), mode.to_owned()];
        if let Some((current, count)) = doc.lines.match_position() {
            about.push(format!("匹配 {current} / {count}"));
        }
        let displayed = doc.lines.displayed(self.transcript_ms());
        let text = match displayed {
            Some((index, line)) => {
                about.push(format!("{} / {}", index + 1, doc.lines.len()));
                about.push(format!(
                    "{} – {}",
                    stamp(line.span.start),
                    stamp(line.span.end)
                ));
                line.text.to_string()
            }
            None => "此处没有转写文字，可用上一句或下一句选择。".to_owned(),
        };
        let content = document("study-srt-line", about.join(" · "), text, t)
            .when(displayed.is_none(), |v| v.text_color(t.text_dim));
        Some((about, content))
    }

    pub(super) fn transcript_action(
        &mut self,
        entry: Rc<Contribution>,
        action: Control,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(panel) = self.study.panel.as_ref() else {
            return;
        };
        if self.choosing
            || !foreground(window)
            || !self.study_live(cx)
            || !panel.transcript_controls(&entry).contains(&action)
        {
            return;
        }
        let Some(cut) = self.transcript_cut().filter(|c| c.target == entry.target) else {
            return self.study_done(super::CHANGED, window, cx);
        };
        if action == Choose {
            return self.pick_transcript(entry, cut, window, cx);
        }
        let Some(doc) = &panel.transcript else { return };
        if doc.cut != cut
            || panel
                .catalog
                .as_ref()
                .is_none_or(|c| c.digest != doc.digest)
        {
            return self.clear_transcript(super::CHANGED, window, cx);
        }
        if action == Remove {
            return self.clear_transcript("已移除本次转写，原文件未更改。", window, cx);
        }
        if action == ExportMatches {
            return self.export_transcript_matches(entry, window, cx);
        }
        if matches!(action, Jump | Quote) {
            return self.use_transcript(entry, action, window, cx);
        }
        let ms = self.transcript_ms();
        let Some(panel) = &mut self.study.panel else {
            return;
        };
        let Some(doc) = &mut panel.transcript else {
            return;
        };
        doc.sent = None;
        panel.status = match action {
            Find => {
                let english = self.appearance.english();
                doc.query =
                    Some(cx.new(|cx| SingleLine::new(Purpose::TranscriptSearch { english }, cx)));
                "输入关键词查找本次转写，不会修改笔记。"
            }
            FindPrevious | FindNext => {
                let Some(field) = &doc.query else { return };
                let draft = &field.read(cx).draft;
                if draft.error.is_some() || draft.text.trim().is_empty() {
                    doc.lines.end_search();
                    "请先输入有效的查找文字。"
                } else if doc
                    .lines
                    .find(&draft.text, ms, action == FindNext)
                    .is_some()
                {
                    "已选中匹配句。可跳到句首、摘录或导出所有匹配句。"
                } else {
                    "没有匹配的句子，原选择不变。"
                }
            }
            EndFind => {
                doc.query = None;
                doc.lines.end_search();
                "已结束查找，保留当前选择。"
            }
            Pin if !doc.lines.pin(ms) => "此处没有转写文字，请选择上一句或下一句。",
            Earlier | Later if !doc.lines.step(ms, action == Later) => "已到转写边界。",
            Follow => {
                doc.lines.follow();
                "正在按播放位置跟随本地 SRT。"
            }
            _ => "已固定所选句，播放继续时选择不变。",
        };
        self.mount_study(window, cx);
        if !matches!(action, Find | FindPrevious | FindNext)
            && let Some(panel) = &self.study.panel
        {
            panel.controls.focus_transcript(action, window, cx);
        }
    }

    fn clear_transcript(&mut self, msg: &'static str, w: &mut Window, cx: &mut Context<Self>) {
        if let Some(p) = &mut self.study.panel {
            (p.transcript, p.status) = (None, msg);
        }
        self.mount_study(w, cx);
    }

    fn pick_transcript(
        &mut self,
        entry: Rc<Contribution>,
        cut: Cut,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(panel) = &self.study.panel else {
            return;
        };
        let surface = panel.surface.clone();
        self.choosing = true;
        let choice = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("选择本地转写 SRT".into()),
        });
        // The native picker may deactivate this window. No read was queued
        // yet. Confirm the exact panel and foreground again on return.
        cx.spawn_in(window, async move |weak, cx| {
            let result = choice.await;
            let _ = weak.update_in(cx, |view, window, cx| {
                view.choosing = false;
                cx.notify();
                let ok = view.study.panel.as_ref().is_some_and(|p| {
                    Arc::ptr_eq(&surface, &p.surface)
                        && foreground(window)
                        && view.transcript_cut() == Some(cut)
                        && view.study_live(cx)
                        && p.transcript_controls(&entry).contains(&Choose)
                });
                if !ok {
                    return;
                }
                let path = match result {
                    Ok(Ok(Some(mut paths))) if paths.len() == 1 => paths.remove(0),
                    Ok(Ok(None)) => return,
                    _ => return view.study_done("请选择一份本地 SRT 文件。", window, cx),
                };
                let Some(guard) = view.study_guard(&entry, Capability::ReadSubtitleCue, cx) else {
                    return view.revoke_study(window, cx);
                };
                view.study_pending(&guard, "正在读取所选 SRT…", window, cx);
                let worker = guard.clone();
                cx.spawn_in(window, async move |weak, cx| {
                    let loaded = cx
                        .background_executor()
                        .spawn(async move {
                            worker
                                .active()
                                .then(|| read(&path, cut.duration))
                                .flatten()
                                .filter(|_| worker.active())
                        })
                        .await;
                    let _ = weak.update_in(cx, |view, window, cx| {
                        if !view.study_current(&guard, window, cx) {
                            return;
                        }
                        let status = if view.transcript_cut() != Some(cut) {
                            super::CHANGED
                        } else if let Some(panel) = &mut view.study.panel
                            && let Some(catalog) = &panel.catalog
                            && let Some(lines) = loaded
                        {
                            let digest = catalog.digest.clone();
                            panel.transcript = Some(Document { cut, digest, lines, query: None, sent: None });
                            "正在跟随本地 SRT。选中一句后可定位，选择媒体笔记后可摘录。"
                        } else {
                            "无法读取。请选择本地 UTF-8 SRT，文件不超过 8 MiB、每句不超过 4096 字节，时间需在媒体范围内。"
                        };
                        view.study_done(status, window, cx);
                    });
                })
                .detach();
            });
        })
        .detach();
    }

    pub(in crate::ui) fn transcript_tick(
        &mut self,
        receipts: &[Receipt],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(doc) = self
            .study
            .panel
            .as_ref()
            .and_then(|p| p.transcript.as_ref())
        else {
            return;
        };
        if self.transcript_cut() != Some(doc.cut) {
            self.clear_transcript("媒体或音轨已变化，已移除本次转写。", window, cx);
            return;
        }
        if doc.sent.is_some()
            && let Some(panel) = &mut self.study.panel
            && let Some(doc) = &mut panel.transcript
            && let Some(applied) = settle(&mut doc.sent, receipts)
            && panel.pending.is_none()
            && panel.review.is_none()
            && !panel.discard
        {
            panel.status = if applied {
                "播放器已接受定位。可恢复跟随。"
            } else {
                "播放器拒绝了定位，请重试。"
            };
            cx.notify();
        }
    }
}
