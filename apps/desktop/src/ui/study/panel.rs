use super::{
    Capability, Command, DENIED, Desktop, Mode, Outcome, Panel, transcript, transcription,
};
use crate::ui::{
    controls::command_button,
    kit::{
        BadgeTone, ButtonSize, ButtonStyle, ButtonVariant, Glyph, IconSize, badge, hbetween,
        hstack, icons, inset_card, keycap, modal_backdrop, modal_footer, modal_header, panel_card,
        section_label, style_button, vstack,
    },
};
use gpui::{
    AnyElement, Context, FocusHandle, FontWeight, KeyDownEvent, MouseButton, Role, Window, div,
    prelude::*, px, relative,
};
use iris_app::shortcuts::extension::Status;
use std::rc::Rc;

#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) enum Button {
    Close,
    Keep,
    Discard,
    New,
    Reload,
    Previous,
    Next,
    Record,
    Save,
    Review,
    Confirm,
    Reject,
    Subtitle,
    Transcript(transcript::Control),
    Transcribe(transcription::Control),
    Frame,
    Analyze,
    Play,
    Restore,
    Unbind,
}
use Button::*;
impl Button {
    fn id(self) -> &'static str {
        match self {
            Close => "study-close",
            Keep => "study-keep",
            Discard => "study-discard",
            Reload => "study-reload",
            Previous => "study-previous",
            Next => "study-next",
            New => "study-new",
            Record => "study-record",
            Save => "study-save",
            Review => "study-review",
            Confirm => "study-confirm",
            Reject => "study-reject",
            Subtitle => "study-subtitle",
            Transcript(action) => action.strings().0,
            Transcribe(action) => action.strings().0,
            Frame => "study-frame",
            Analyze => "study-analyze",
            Play => "study-play",
            Restore => "study-restore",
            Unbind => "study-unbind",
        }
    }

    fn label(self, mode: Mode) -> &'static str {
        match self {
            Close => "关闭",
            Keep => "继续编辑",
            Discard => "放弃未提交文字并关闭",
            Reload => "重新读取",
            Previous => "上一份",
            Next => "下一份",
            New if mode == Mode::Minutes => "新建通用笔记",
            New => "新建媒体草稿",
            Record => "把这段文字记入草稿",
            Save => "保存作品",
            Review if mode == Mode::Minutes => "核对纪要和目标",
            Review => "把最近的高能点记入笔记",
            Confirm => "确认追加一次",
            Reject => "取消追加",
            Subtitle => "摘录当前字幕",
            Transcript(action) => action.strings().1,
            Transcribe(action) => action.strings().1,
            Frame => "插入暂停帧",
            Analyze => "分析当前位置起 15 秒响度",
            Play if mode == Mode::Highlight(Command::NextHighlight) => "跳到下一个高能点",
            Play => "开始或停止连播",
            Restore => "确认恢复旧快捷键",
            Unbind => "撤销快捷键恢复",
        }
    }

    fn presentation(self) -> (ButtonVariant, Option<Glyph>) {
        use transcript::Control as Srt;
        use transcription::Control as Asr;
        match self {
            Confirm | Save | Record | Review | Play | Restore => (
                ButtonVariant::Primary,
                Some(match self {
                    Play => Glyph::Play,
                    Restore => Glyph::Restore,
                    _ => Glyph::Check,
                }),
            ),
            Discard | Transcript(Srt::Remove) | Transcribe(Asr::Cancel) => {
                (ButtonVariant::Danger, Some(Glyph::Close))
            }
            Close => (ButtonVariant::Secondary, Some(Glyph::Close)),
            Keep | Reject => (ButtonVariant::Secondary, None),
            Unbind => (ButtonVariant::Secondary, Some(Glyph::Restore)),
            Reload => (ButtonVariant::Secondary, Some(Glyph::Refresh)),
            Previous => (ButtonVariant::Secondary, Some(Glyph::Prev)),
            Next => (ButtonVariant::Secondary, Some(Glyph::Next)),
            New => (ButtonVariant::Secondary, Some(Glyph::Plus)),
            Subtitle => (ButtonVariant::Chip, Some(Glyph::Subtitles)),
            Frame => (ButtonVariant::Chip, Some(Glyph::Camera)),
            Analyze => (ButtonVariant::Chip, Some(Glyph::Sliders)),
            Transcript(action) => (
                ButtonVariant::Chip,
                Some(match action {
                    Srt::Choose => Glyph::Subtitles,
                    Srt::Earlier => Glyph::Prev,
                    Srt::Later => Glyph::Next,
                    Srt::Pin => Glyph::Pin,
                    Srt::Follow => Glyph::Repeat,
                    Srt::Jump => Glyph::Link,
                    Srt::Quote => Glyph::Bookmark,
                    Srt::Remove => Glyph::Close,
                }),
            ),
            Transcribe(action) => (
                ButtonVariant::Chip,
                Some(match action {
                    Asr::Start | Asr::Resume => Glyph::Play,
                    Asr::Pause => Glyph::Pause,
                    Asr::Cancel => Glyph::Close,
                    Asr::ExportSrt => Glyph::FilePath,
                }),
            ),
        }
    }
}

pub(super) struct Controls(Vec<(Button, FocusHandle)>);
impl Controls {
    pub(super) fn new(
        actions: impl IntoIterator<Item = Button>,
        cx: &Context<Desktop>,
    ) -> Rc<Self> {
        Rc::new(Self(
            actions
                .into_iter()
                .map(|a| (a, cx.focus_handle()))
                .collect(),
        ))
    }
    pub(super) fn has(&self, button: Button) -> bool {
        self.0.iter().any(|(k, _)| *k == button)
    }

    pub(super) fn focus_transcript(
        &self,
        action: transcript::Control,
        window: &mut Window,
        cx: &mut Context<Desktop>,
    ) {
        use transcript::Control::{Earlier, Follow, Pin};
        let next = match action {
            Pin => Follow,
            Follow => Pin,
            _ => action,
        };
        if let Some((_, focus)) = [next, action, Earlier]
            .into_iter()
            .find_map(|a| self.0.iter().find(|(b, _)| *b == Transcript(a)))
        {
            window.focus(focus, cx);
        }
    }
}

impl Panel {
    pub(super) fn editable(&self, mode: Mode) -> bool {
        self.row().is_some()
            && !self.discard
            && self.review.is_none()
            && self.pending.is_none()
            && matches!(mode, Mode::Editor | Mode::Minutes)
    }
}

impl Desktop {
    pub(super) fn mount_study(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(entry) = self.study.entry.clone() else {
            return;
        };
        let Some(panel) = self.study.panel.as_ref() else {
            return;
        };
        let mode = entry.mode;
        let mut buttons = vec![Close];
        let mut key = None;
        if panel.discard {
            buttons = vec![Keep, Discard];
        } else if panel.review.is_some() {
            buttons.extend([Reject, Confirm]);
        } else if panel.pending.is_none() {
            if let Mode::Highlight(cmd) = mode {
                if entry.auth.contains(Capability::ReadMediaAudio)
                    && entry.auth.contains(Capability::ReadState)
                {
                    buttons.push(Analyze);
                }
                if self.study_peaks(&entry, cx) {
                    if cmd != Command::NoteHighlight {
                        buttons.push(Play);
                    } else if panel.row().is_some() {
                        buttons.push(Review);
                    }
                    match self.study_status(cmd, cx) {
                        Status::AwaitingConfirmation => {
                            key = self
                                .study
                                .bindings
                                .review(
                                    &self.keymap,
                                    cmd,
                                    self.shortcut_content(),
                                    entry.auth.owner(),
                                )
                                .ok();
                            if key.is_some() {
                                buttons.push(Restore)
                            }
                        }
                        Status::Restored => buttons.push(Unbind),
                        _ => {}
                    }
                }
            }
            if !matches!(
                mode,
                Mode::Highlight(Command::NextHighlight | Command::PlayHighlights)
            ) {
                buttons.extend(
                    panel
                        .transcript_controls(&entry)
                        .into_iter()
                        .map(Transcript),
                );
                if mode == Mode::Editor {
                    buttons.extend(
                        panel
                            .transcription
                            .controls(entry.auth.contains(Capability::TranscribeAudio))
                            .into_iter()
                            .map(Transcribe),
                    );
                }
                buttons.push(Reload);
                if let Some(catalog) = &panel.catalog {
                    buttons.push(New);
                    if !catalog.rows.is_empty() {
                        buttons.extend([Previous, Next]);
                    }
                    if let Some(row) = panel.row() {
                        if row.draft.is_some() {
                            buttons.push(Save)
                        }
                        if mode == Mode::Editor {
                            buttons.push(Record);
                            if entry.auth.contains(Capability::ReadSubtitleCue) {
                                buttons.push(Subtitle)
                            }
                            if entry.auth.contains(Capability::InsertVideoFrame) {
                                buttons.push(Frame)
                            }
                        } else if mode == Mode::Minutes {
                            buttons.push(Review);
                        }
                    }
                }
            }
        }
        let controls = Controls::new(buttons, cx);
        let panel = self.study.panel.as_mut().expect("mounted");
        panel.key = key;
        panel.controls = controls;
        let focus = if panel.review.is_some() {
            &panel.controls.0[1].1
        } else if panel.editable(mode) {
            &panel.field.read(cx).focus
        } else {
            &panel.controls.0[0].1
        };
        let focus = focus.clone();
        window.focus(&focus, cx);
        cx.notify();
    }

    pub(in crate::ui) fn study_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.study.marks.is_open() {
            self.photo_marks_key(event, window, cx);
            return;
        }
        if self.study.notes.is_some() {
            self.notes_key(event, window, cx);
            return;
        }
        let Some(panel) = self.study.panel.as_ref() else {
            return;
        };
        let Some(entry) = self.study.entry.as_ref() else {
            return;
        };
        let key = &event.keystroke;
        let mods = key.modifiers;
        if !super::foreground(window)
            || mods.platform
            || mods.control
            || mods.alt
            || (panel.editable(entry.mode) && panel.field.read(cx).draft.mark.is_some())
        {
            return;
        }
        let controls = panel.controls.clone();
        match key.key.as_str() {
            "escape" if !event.is_held => {
                let action = if panel.discard {
                    Keep
                } else if panel.review.is_some() {
                    Reject
                } else {
                    Close
                };
                self.study_action(&controls, action, window, cx);
            }
            "tab" | "f6" => {
                let mut all = controls
                    .0
                    .iter()
                    .map(|(_, h)| h.clone())
                    .collect::<Vec<_>>();
                if panel.editable(entry.mode) {
                    all.push(panel.field.read(cx).focus.clone());
                }
                let n = all.len();
                let next = all
                    .iter()
                    .position(|h| h.is_focused(window))
                    .map_or(0, |i| (i + if mods.shift { n - 1 } else { 1 }) % n);
                window.focus(&all[next], cx);
            }
            "enter"
                if !event.is_held
                    && panel.editable(entry.mode)
                    && panel.field.read(cx).focus.is_focused(window) =>
            {
                let action = if entry.mode == Mode::Editor {
                    Record
                } else {
                    Review
                };
                self.study_action(&controls, action, window, cx);
            }
            _ => return,
        }
        window.prevent_default();
        cx.stop_propagation();
    }

    pub(in crate::ui) fn study_panel(&self, cx: &Context<Self>) -> Option<AnyElement> {
        if self.study.marks.is_open() {
            return self.study.marks.render(cx);
        }
        if let Some(notes) = &self.study.notes {
            return Some(notes.render(cx));
        }
        let entry = self.study.entry.as_ref()?;
        let panel = self.study.panel.as_ref()?;
        let mode = entry.mode;
        let t = self.appearance.tokens();
        let (title, mode_badge) = match mode {
            Mode::Editor => ("学习笔记", "学习"),
            Mode::Minutes => ("追加到通用笔记", "纪要"),
            Mode::Highlight(_) => ("高能片段", "高能"),
        };
        let live = self.study_live(cx);
        let subtitle = format!("{} · {}", entry.name, entry.auth.owner().id());
        let header = modal_header(
            title,
            Some(subtitle.into()),
            Some(
                badge(
                    mode_badge,
                    if !live {
                        BadgeTone::Danger
                    } else if panel.review.is_some() {
                        BadgeTone::Accent
                    } else {
                        BadgeTone::Neutral
                    },
                    t,
                )
                .into_any_element(),
            ),
            t,
        );

        let mut body = div()
            .id("study-body")
            .w_full()
            .flex_1()
            .min_h(px(0.))
            .overflow_y_scroll()
            .p(px(14.))
            .flex()
            .flex_col()
            .gap(t.sp_3);

        if !live {
            body = body.child(
                vstack(6.)
                    .w_full()
                    .p(px(10.))
                    .rounded(t.r_md)
                    .bg(t.danger_tint)
                    .border_1()
                    .border_color(t.danger)
                    .text_size(t.text_sm)
                    .text_color(t.danger)
                    .child(DENIED),
            );
        } else {
            if let Mode::Highlight(cmd) = mode {
                if !self.study_peaks(entry, cx) {
                    body = body.child(
                        inset_card(6., t).child(
                            hstack(8.)
                                .items_start()
                                .child(icons::muted(Glyph::Sliders, IconSize::Sm, t))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(0.))
                                        .text_size(t.text_sm)
                                        .text_color(t.text_muted)
                                        .child(if panel.controls.has(Analyze) {
                                            "暂无高能数据。可在本地分析单音轨 16 位 PCM WAV。声音不会外发。"
                                        } else {
                                            "没有可用的热度或响度授权，保留普通进度条。"
                                        }),
                                ),
                        ),
                    );
                }
                if self.study_status(cmd, cx) == Status::Conflict {
                    body = body.child(
                        div()
                            .w_full()
                            .p(px(10.))
                            .rounded(t.r_sm)
                            .bg(t.danger_tint)
                            .border_1()
                            .border_color(t.danger)
                            .text_size(t.text_sm)
                            .text_color(t.danger)
                            .child("旧快捷键与现有操作冲突，请先在快捷键设置中处理。"),
                    );
                } else if panel.key.is_some() {
                    let keys = self.keymap.recorded(cmd, self.shortcut_content());
                    let mut strip = hstack(6.)
                        .flex_wrap()
                        .w_full()
                        .p(px(10.))
                        .rounded(t.r_sm)
                        .bg(t.accent_tint)
                        .border_1()
                        .border_color(t.accent)
                        .child(
                            div()
                                .text_size(t.text_sm)
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(t.text)
                                .child("待恢复的快捷键"),
                        );
                    for k in keys {
                        strip = strip.child(keycap(k, t));
                    }
                    body = body.child(strip);
                }
            }
            if let Some(catalog) = &panel.catalog {
                let total = catalog.rows.len();
                if let Some(row) = catalog.row() {
                    let number = catalog.selected.unwrap_or_default() + 1;
                    let kind = if row.target.draft.is_some() {
                        "媒体草稿"
                    } else if row.target.media.is_some() {
                        "媒体笔记"
                    } else {
                        "通用笔记"
                    };
                    let preview_empty = row.preview.is_empty();
                    body = body.child(
                        panel_card(8., t)
                            .flex_none()
                            .child(
                                hbetween(8.)
                                    .w_full()
                                    .flex_wrap()
                                    .child(
                                        hstack(6.)
                                            .child(badge(
                                                kind,
                                                if row.target.draft.is_some() {
                                                    BadgeTone::Accent
                                                } else {
                                                    BadgeTone::Neutral
                                                },
                                                t,
                                            ))
                                            .child(section_label("写入目标", t)),
                                    )
                                    .child(
                                        hstack(6.)
                                            .child(badge(
                                                format!("{number} / {total}"),
                                                BadgeTone::Neutral,
                                                t,
                                            ))
                                            .child(badge(
                                                format!("修订 {}", row.target.revision),
                                                BadgeTone::Muted,
                                                t,
                                            )),
                                    ),
                            )
                            .child(
                                div()
                                    .id("study-target")
                                    .role(Role::Document)
                                    .accessibility_id("study-target")
                                    .aria_label(format!(
                                        "{kind}，第 {number} 份，共 {total} 份，修订 {}",
                                        row.target.revision
                                    ))
                                    .aria_value(row.preview.clone())
                                    .w_full()
                                    .max_h(px(132.))
                                    .overflow_y_scroll()
                                    .p(px(10.))
                                    .rounded(t.r_sm)
                                    .bg(t.bg)
                                    .border_1()
                                    .border_color(t.line)
                                    .text_size(t.text_md)
                                    .line_height(t.text_md * 1.45)
                                    .text_color(if preview_empty { t.text_dim } else { t.text })
                                    .child(if preview_empty {
                                        "（空白）".to_owned()
                                    } else {
                                        row.preview.clone()
                                    }),
                            ),
                    );
                } else if total != 0 {
                    body = body.child(
                        inset_card(4., t).child(
                            div()
                                .text_size(t.text_sm)
                                .text_color(t.text_muted)
                                .child(format!("共有 {total} 份可选笔记，用上一份或下一份选择。")),
                        ),
                    );
                }
            }
            if mode == Mode::Editor {
                if let Some(srt_card) = self.transcript_card(panel, entry) {
                    body = body.child(srt_card);
                } else if panel.controls.has(Transcript(transcript::Control::Choose)) {
                    body = body.child(
                        inset_card(4., t).child(
                            hstack(8.)
                                .items_start()
                                .child(icons::muted(Glyph::Subtitles, IconSize::Sm, t))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(0.))
                                        .text_size(t.text_xs)
                                        .text_color(t.text_dim)
                                        .child(
                                            "可选择已有的本地 SRT，按媒体时间跟随。文件仅本次使用，不改变播放字幕。",
                                        ),
                                ),
                        ),
                    );
                }
                if let Some(status) = panel
                    .transcription
                    .status_detail(entry.auth.contains(Capability::TranscribeAudio))
                {
                    let phase = panel.transcription.phase();
                    let active = matches!(
                        phase,
                        transcription::Phase::Running | transcription::Phase::Paused
                    );
                    let (phase_label, phase_tone) = match phase {
                        transcription::Phase::Idle => ("未启动", BadgeTone::Muted),
                        transcription::Phase::Running => ("转写中", BadgeTone::Accent),
                        transcription::Phase::Paused => ("已暂停", BadgeTone::Accent),
                        transcription::Phase::Completed => ("已完成", BadgeTone::Accent),
                        transcription::Phase::Cancelled => ("已重置", BadgeTone::Danger),
                    };
                    let (model_label, model_tone) = match panel.transcription.provider() {
                        Some(p) => (format!("模型 {} {}", p.id, p.version), BadgeTone::Accent),
                        None => ("本地模型：未选择".to_owned(), BadgeTone::Neutral),
                    };
                    let track_label = panel.transcription.current_generation().track.map(|tr| {
                        format!("音轨 {}/{} · 修订 {}", tr.ordinal, tr.count, tr.revision)
                    });
                    let progress_label = panel
                        .transcription
                        .confirmed_progress()
                        .map(|(segs, pts_ms)| format!("{segs} 段 · {pts_ms} ms"));
                    body = body.child(
                        div()
                            .id("study-transcription-status")
                            .role(Role::Status)
                            .accessibility_id("study-transcription-status")
                            .aria_label(status.clone())
                            .w_full()
                            .flex_none()
                            .p(px(10.))
                            .rounded(t.r_md)
                            .bg(if active { t.accent_tint } else { t.bg })
                            .border_1()
                            .border_color(if active { t.accent } else { t.line })
                            .flex()
                            .flex_col()
                            .gap(px(6.))
                            .child(
                                hbetween(8.)
                                    .w_full()
                                    .flex_wrap()
                                    .child(
                                        hstack(6.)
                                            .child(icons::render(
                                                Glyph::Audio,
                                                IconSize::Sm,
                                                if active { t.accent } else { t.text_dim },
                                                t,
                                            ))
                                            .child(
                                                div()
                                                    .text_size(t.text_sm)
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(t.text)
                                                    .child("本地转写"),
                                            )
                                            .child(badge("仅离线本机", BadgeTone::Muted, t))
                                            .child(badge(phase_label, phase_tone, t)),
                                    )
                                    .child(
                                        hstack(6.)
                                            .flex_wrap()
                                            .child(badge(model_label, model_tone, t))
                                            .when_some(track_label, |row, label| {
                                                row.child(badge(label, BadgeTone::Neutral, t))
                                            })
                                            .when_some(progress_label, |row, label| {
                                                row.child(badge(label, BadgeTone::Accent, t))
                                            }),
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(t.text_xs)
                                    .text_color(t.text_muted)
                                    .child(status),
                            ),
                    );
                }
                let mut hints = vstack(4.)
                    .w_full()
                    .px(px(2.))
                    .text_size(t.text_xs)
                    .text_color(t.text_dim)
                    .child("摘录使用当前显示的文字字幕。插帧前请暂停，硬件表面不可直接读取时保留原画面。");
                if !entry.auth.contains(Capability::ReadSubtitleCue) {
                    hints = hints.child(
                        div()
                            .text_color(t.text_faint)
                            .child("未授权读取字幕，不能跟随转写或摘录字幕。"),
                    );
                }
                if !entry.auth.contains(Capability::InsertVideoFrame) {
                    hints = hints.child(div().text_color(t.text_faint).child("未授权插入视频帧。"));
                }
                body = body.child(hints);
            } else if mode == Mode::Minutes {
                body = body.child(
                    inset_card(4., t).child(
                        hstack(8.)
                            .items_start()
                            .child(icons::muted(Glyph::Info, IconSize::Sm, t))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.))
                                    .text_size(t.text_sm)
                                    .text_color(t.text_muted)
                                    .child(
                                        "只追加你在这里填写的纯文本。插件看不到笔记正文或文件路径。",
                                    ),
                            ),
                    ),
                );
            }
            if panel.discard {
                body = body.child(
                    vstack(6.)
                        .w_full()
                        .p(px(10.))
                        .rounded(t.r_md)
                        .bg(t.danger_tint)
                        .border_1()
                        .border_color(t.danger)
                        .child(
                            div()
                                .text_size(t.text_xs)
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(t.danger)
                                .child("未提交的输入"),
                        )
                        .child(
                            div()
                                .text_size(t.text_md)
                                .text_color(t.text)
                                .child(panel.field.read(cx).draft.text.clone()),
                        ),
                );
            } else if panel.editable(mode) {
                body = body.child(panel.field.clone());
            }
            if let Some(review) = panel.review.as_ref().map(|a| &a.request) {
                let text = if review.contract.is_some() {
                    format!(
                        "{} → 通用笔记 · notes.append v1 · {} 字节",
                        review.sender.id(),
                        review.bytes
                    )
                } else {
                    format!(
                        "{} → 选定媒体笔记 · {} 字节",
                        review.sender.id(),
                        review.bytes
                    )
                };
                body = body.child(
                    div()
                        .id("study-review-body")
                        .role(Role::Document)
                        .accessibility_id("study-review-body")
                        .aria_label(text.clone())
                        .aria_value(review.preview.clone())
                        .w_full()
                        .flex_none()
                        .p(px(12.))
                        .rounded(t.r_md)
                        .bg(t.accent_tint)
                        .border_1()
                        .border_color(t.accent)
                        .flex()
                        .flex_col()
                        .gap(t.sp_2)
                        .child(
                            hbetween(8.)
                                .w_full()
                                .flex_wrap()
                                .child(
                                    div()
                                        .font_family(t.font_mono)
                                        .text_size(t.text_xs)
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(t.accent)
                                        .child(text),
                                )
                                .child(badge("单次确认 · 60s", BadgeTone::Accent, t)),
                        )
                        .child(
                            div()
                                .id("study-review-preview")
                                .w_full()
                                .max_h(px(120.))
                                .overflow_y_scroll()
                                .p(px(8.))
                                .rounded(t.r_sm)
                                .bg(t.bg)
                                .border_1()
                                .border_color(t.line)
                                .text_size(t.text_md)
                                .text_color(t.text)
                                .child(review.preview.clone()),
                        ),
                );
            }
        }

        let status_strip = live.then(|| {
            let receipt_badge = panel.receipt.as_ref().map(|response| {
                let (status, tone) = match response.outcome {
                    Outcome::Completed => ("已完成", BadgeTone::Accent),
                    Outcome::Rejected => ("已拒绝", BadgeTone::Danger),
                    Outcome::Failed => ("未写入", BadgeTone::Danger),
                    Outcome::Unknown => ("结果不确定", BadgeTone::Neutral),
                };
                badge(format!("本次请求 {} · {status}", response.id.0), tone, t)
            });
            hbetween(8.)
                .w_full()
                .flex_none()
                .flex_wrap()
                .px(px(14.))
                .py(px(7.))
                .bg(t.bg)
                .border_t_1()
                .border_color(t.line)
                .child(
                    div()
                        .id("study-status")
                        .role(Role::Status)
                        .accessibility_id("study-status")
                        .aria_label(panel.status)
                        .flex_1()
                        .min_w(px(0.))
                        .flex()
                        .items_center()
                        .gap(t.sp_2)
                        .child(div().flex_none().size(px(6.)).bg(if panel.discard {
                            t.danger
                        } else if panel.review.is_some() {
                            t.accent
                        } else {
                            t.text_dim
                        }))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .text_size(t.text_xs)
                                .text_color(t.text_muted)
                                .child(panel.status),
                        ),
                )
                .when_some(receipt_badge, |strip, pill| strip.child(pill))
        });

        let mut footer = modal_footer(t).justify_start();
        for (button, focus) in &panel.controls.0 {
            let action = *button;
            if !live && action != Close {
                continue;
            }
            let choices = panel.controls.clone();
            let label = action.label(mode);
            let (variant, glyph) = action.presentation();
            let icon_color = match variant {
                ButtonVariant::Primary => t.on_accent,
                ButtonVariant::Danger => t.danger,
                _ => t.text_dim,
            };
            let danger = variant == ButtonVariant::Danger;
            let btn = style_button(
                command_button(action.id().to_owned(), label, focus, cx, move |v, w, cx| {
                    v.study_action(&choices, action, w, cx);
                }),
                ButtonStyle::new(variant, ButtonSize::Sm),
                t,
            )
            .when(danger, |b| b.group("study-danger"))
            .when_some(glyph, |b, g| {
                b.child(
                    icons::render(g, IconSize::Sm, icon_color, t).when(danger, |s| {
                        s.group_hover("study-danger", move |st| st.text_color(t.bg))
                    }),
                )
            })
            .child(label);
            footer = footer.child(btn);
        }

        let card = div()
            .id(&panel.dialog)
            .role(Role::Dialog)
            .a11y_synthetic_children(|tree| tree.parent_node().set_modal())
            .accessibility_id("study-dialog")
            .aria_label(title)
            .w(px((620. * t.ui_scale).min(760.)))
            .max_w(relative(0.94))
            .max_h(relative(0.92))
            .flex()
            .flex_col()
            .rounded(t.r_lg)
            .bg(t.surface)
            .border_1()
            .border_color(if panel.review.is_some() {
                t.accent
            } else if panel.discard || !live {
                t.danger
            } else {
                t.line_strong
            })
            .shadow(t.elevation_shadow())
            .overflow_hidden()
            .font_family(t.font_ui)
            .text_color(t.text)
            .text_size(t.text_md)
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .child(header)
            .child(body)
            .children(status_strip)
            .child(footer);

        Some(
            modal_backdrop("study-backdrop", px(0.), t)
                .child(card)
                .into_any_element(),
        )
    }
}
