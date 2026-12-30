//! The user selects one existing local SubRip result for one learning panel.
//! Its words never go to a guest, recognition service or playback track.
#[cfg(test)]
mod attachment;
mod lines;
mod link;

use super::{Capability, Contribution, Desktop, Mode, Panel, Target, foreground};
use crate::{
    startup::Selection,
    ui::kit::{BadgeTone, Glyph, IconSize, badge, hbetween, hstack, icons, inset_card},
};
use gpui::{Context, Div, FontWeight, PathPromptOptions, Role, Window, div, prelude::*, px};
use iris_app::{AudioTrack, Command, Receipt, shortcuts::Content};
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
            Remove => ("study-srt-remove", "移除转写"),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Cut {
    target: Target,
    duration: Duration,
    audio: Option<AudioTrack>,
}

pub(super) struct Document {
    cut: Cut,
    digest: String,
    lines: Lines,
    sent: Option<Command>,
}

// A clock change or a reply to an earlier click on the same timestamp is
// not evidence that this request reached the decoder.
fn settle(sent: &mut Option<Command>, receipts: &[Receipt]) -> Option<bool> {
    let request = (*sent)?;
    let applied = if receipts.contains(&Receipt::Rejected(request)) {
        false
    } else if receipts.contains(&Receipt::Applied(request)) {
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
    pub(super) fn transcript_controls(&self, entry: &Contribution) -> Vec<Control> {
        if !allowed(entry) || self.catalog.is_none() {
            return Vec::new();
        }
        let Some(doc) = &self.transcript else {
            return vec![Choose];
        };
        let mut actions = vec![Earlier, Later];
        if doc.lines.selected().is_some() {
            actions.extend([Follow, Jump]);
            if self.row().is_some() {
                actions.push(Quote);
            }
        } else {
            actions.push(Pin);
        }
        actions.push(Remove);
        actions
    }
}

fn stamp(ms: u64) -> String {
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
    if !path.extension()?.eq_ignore_ascii_case("srt") {
        return None;
    }
    Lines::new(
        Selection::subtitle_file(&path)?,
        duration.as_millis().try_into().ok()?,
    )
}

impl Desktop {
    fn transcript_cut(&self) -> Option<Cut> {
        let target = self.current_progress()?;
        let state = self.player.state();
        let duration = state.duration?;
        (!self.reference_mode().preview()
            && self.source_playback.is_none()
            && matches!(self.shortcut_content(), Content::Video | Content::Audio)
            && self.command_owner() == Some(target.load)
            && self.subtitle_owner() == Some(target.load)
            && !duration.is_zero())
        .then_some(Cut {
            target,
            duration,
            audio: state.audio,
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

    pub(super) fn transcript_card(&self, panel: &Panel, entry: &Contribution) -> Option<Div> {
        let doc = panel.transcript.as_ref()?;
        if !allowed(entry) || self.transcript_cut() != Some(doc.cut) || panel.discard {
            return None;
        }
        let t = self.appearance.tokens();
        let pinned = doc.lines.selected().is_some();
        let mode = if pinned { "已选中" } else { "跟随播放" };
        let displayed = doc.lines.displayed(self.transcript_ms());
        let (title, text, span_chip, index_chip) = match displayed {
            Some((index, line)) => (
                format!(
                    "本地 SRT · {mode} · {} / {} · {} – {}",
                    index + 1,
                    doc.lines.len(),
                    stamp(line.span.start),
                    stamp(line.span.end)
                ),
                line.text.to_string(),
                Some(format!(
                    "{} – {}",
                    stamp(line.span.start),
                    stamp(line.span.end)
                )),
                Some(format!("{} / {}", index + 1, doc.lines.len())),
            ),
            None => (
                "本地 SRT · 跟随播放".to_owned(),
                "此处没有转写文字，可用上一句或下一句选择。".to_owned(),
                None,
                None,
            ),
        };
        let header = hbetween(8.)
            .w_full()
            .flex_wrap()
            .child(
                hstack(6.)
                    .child(icons::render(
                        Glyph::Subtitles,
                        IconSize::Sm,
                        if pinned { t.accent } else { t.text_dim },
                        t,
                    ))
                    .child(
                        div()
                            .text_size(t.text_sm)
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(t.text)
                            .child("本地 SRT"),
                    )
                    .child(badge(
                        mode,
                        if pinned {
                            BadgeTone::Accent
                        } else {
                            BadgeTone::Neutral
                        },
                        t,
                    )),
            )
            .child(
                hstack(6.)
                    .when_some(index_chip, |row, chip| {
                        row.child(badge(chip, BadgeTone::Neutral, t))
                    })
                    .when_some(span_chip, |row, chip| {
                        row.child(badge(
                            chip,
                            if pinned {
                                BadgeTone::Accent
                            } else {
                                BadgeTone::Muted
                            },
                            t,
                        ))
                    }),
            );
        Some(
            inset_card(8., t)
                .flex_none()
                .when(pinned, |c| c.border_color(t.accent))
                .child(header)
                .child(
                    div()
                        .id("study-srt-line")
                        .role(Role::Document)
                        .accessibility_id("study-srt-line")
                        .aria_label(title)
                        .aria_value(text.clone())
                        .max_h(px(124.))
                        .overflow_y_scroll()
                        .when(pinned, |d| d.border_l_2().border_color(t.accent).pl(t.sp_2))
                        .text_size(t.text_md)
                        .line_height(t.text_md * 1.45)
                        .text_color(if displayed.is_some() {
                            t.text
                        } else {
                            t.text_dim
                        })
                        .child(text),
                ),
        )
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
        let Some(cut) = self
            .transcript_cut()
            .filter(|cut| cut.target == entry.target)
        else {
            self.study_done(super::CHANGED, window, cx);
            return;
        };
        if action == Choose {
            self.pick_transcript(entry, cut, window, cx);
            return;
        }
        let Some(doc) = &panel.transcript else {
            return;
        };
        if doc.cut != cut
            || panel
                .catalog
                .as_ref()
                .is_none_or(|c| c.digest != doc.digest)
        {
            self.clear_transcript(super::CHANGED, window, cx);
            return;
        }
        if action == Remove {
            self.clear_transcript("已移除本次转写，原文件未更改。", window, cx);
            return;
        }
        if action == Jump || action == Quote {
            self.use_transcript(entry, action, window, cx);
            return;
        }
        let ms = self.transcript_ms();
        let Some(panel) = &mut self.study.panel else {
            return;
        };
        let Some(doc) = &mut panel.transcript else {
            return;
        };
        // Navigating again owns the status line; ignore a delayed seek reply.
        doc.sent = None;
        panel.status = match action {
            Pin if !doc.lines.pin(ms) => "此处没有转写文字，请选择上一句或下一句。",
            Earlier | Later if !doc.lines.step(ms, action == Later) => "已到转写边界。",
            Follow => {
                doc.lines.follow();
                "正在按播放位置跟随本地 SRT。"
            }
            _ => "已固定所选句，播放继续时选择不变。",
        };
        self.mount_study(window, cx);
        if let Some(panel) = &self.study.panel {
            panel.controls.focus_transcript(action, window, cx);
        }
    }

    fn clear_transcript(
        &mut self,
        message: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(panel) = &mut self.study.panel {
            panel.transcript = None;
            panel.status = message;
        }
        self.mount_study(window, cx);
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
                let Some(panel) = view.study.panel.as_ref() else {
                    return;
                };
                if !Arc::ptr_eq(&surface, &panel.surface)
                    || !foreground(window)
                    || view.transcript_cut() != Some(cut)
                    || !view.study_live(cx)
                    || !panel.transcript_controls(&entry).contains(&Choose)
                {
                    return;
                }
                let path = match result {
                    Ok(Ok(Some(mut paths))) if paths.len() == 1 => paths.remove(0),
                    Ok(Ok(None)) => return,
                    _ => return view.study_done("请选择一份本地 SRT 文件。", window, cx),
                };
                let Some(guard) = view.study_guard(&entry, Capability::ReadSubtitleCue, cx) else {
                    view.revoke_study(window, cx);
                    return;
                };
                view.study_pending(&guard, "正在读取所选 SRT…", window, cx);
                cx.spawn_in(window, async move |weak, cx| {
                    let worker = guard.clone();
                    let loaded = cx
                        .background_executor()
                        .spawn(async move {
                            if !worker.active() {
                                return None;
                            }
                            read(&path, cut.duration).filter(|_| worker.active())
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
                            panel.transcript = Some(Document {
                                cut,
                                digest: catalog.digest.clone(),
                                lines,
                                sent: None,
                            });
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
            && !panel.discard
        {
            panel.status = if applied {
                "播放器已接受定位。可恢复跟随。"
            } else {
                "播放器拒绝了定位，请重试。"
            };
        }
    }
}
