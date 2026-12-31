use super::{
    Capability, Command, DENIED, Desktop, Mode, Outcome, Panel, transcript, transcription,
};
use crate::ui::{
    controls::command_button,
    kit::{
        BannerTone, ButtonSize, ButtonStyle, ButtonVariant, Glyph, ThemeTokens, divider_h,
        ellipsis_text, facts, hbetween, hstack, modal_backdrop, modal_card, modal_footer,
        modal_header, status_banner, style_button, style_icon_button, vstack,
    },
};
use gpui::{
    AnyElement, Context, Div, FocusHandle, KeyDownEvent, Role, SharedString, Stateful, Window, div,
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

/// Where a button sits in the panel, in reading order.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Place {
    Target,
    Insert,
    Line,
    Cue,
    Task,
    Answer,
    Main,
    Header,
}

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

    fn place(self) -> Place {
        use transcript::Control::{Earlier, Later};
        match self {
            Previous | Next => Place::Target,
            Subtitle | Frame => Place::Insert,
            Transcript(Earlier | Later) => Place::Line,
            Transcript(_) => Place::Cue,
            Transcribe(_) | Analyze | Restore | Unbind => Place::Task,
            New | Save | Keep | Reject => Place::Answer,
            Record | Review | Play | Confirm | Discard => Place::Main,
            Reload | Close => Place::Header,
        }
    }
}

pub(super) struct Controls(Vec<(Button, FocusHandle)>);
impl Controls {
    pub(super) fn new(
        actions: impl IntoIterator<Item = Button>,
        cx: &Context<Desktop>,
    ) -> Rc<Self> {
        let mut actions: Vec<_> = actions.into_iter().collect();
        actions.sort_by_key(|a| a.place());
        Rc::new(Self(
            actions
                .into_iter()
                .map(|a| (a, cx.focus_handle()))
                .collect(),
        ))
    }
    fn first(&self, wanted: &[Button]) -> &FocusHandle {
        let found = wanted
            .iter()
            .find_map(|b| self.0.iter().find(|(k, _)| k == b));
        &found.unwrap_or(&self.0[0]).1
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
        let focus = if panel.editable(mode) {
            &panel.field.read(cx).focus
        } else {
            panel.controls.first(&[Keep, Reject, Close])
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
                    let at = controls
                        .0
                        .iter()
                        .take_while(|(b, _)| b.place() == Place::Target)
                        .count();
                    all.insert(at, panel.field.read(cx).focus.clone());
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
        let title = match mode {
            Mode::Editor => "学习笔记",
            Mode::Minutes => "追加到通用笔记",
            Mode::Highlight(_) => "高能片段",
        };
        let live = self.study_live(cx);
        let row = panel.row();
        let (mut turns, mut insert, mut steps, mut cue, mut task, mut answers, mut top) =
            (vec![], vec![], vec![], vec![], vec![], vec![], vec![]);
        for (action, focus) in &panel.controls.0 {
            let action = *action;
            if !live && action != Close {
                continue;
            }
            let choices = panel.controls.clone();
            let label = action.label(mode);
            let base = command_button(action.id().to_owned(), label, focus, cx, move |v, w, cx| {
                v.study_action(&choices, action, w, cx);
            });
            if action == Close {
                top.push(style_icon_button(
                    base,
                    Glyph::Close,
                    false,
                    false,
                    false,
                    t,
                ));
                continue;
            }
            use {ButtonSize::*, ButtonVariant::*};
            let (group, variant, size) = match action.place() {
                Place::Target => (&mut turns, Ghost, Xs),
                Place::Line => (&mut steps, Ghost, Xs),
                Place::Insert => (&mut insert, Secondary, Sm),
                Place::Cue => (&mut cue, Secondary, Sm),
                Place::Task => (&mut task, Secondary, Sm),
                Place::Header => (&mut top, Ghost, Md),
                Place::Answer if action == New && row.is_none() => (&mut answers, Primary, Md),
                Place::Answer => (&mut answers, Secondary, Md),
                Place::Main if action == Discard => (&mut answers, Danger, Md),
                Place::Main => (&mut answers, Primary, Md),
            };
            group.push(
                style_button(base, ButtonStyle::new(variant, size), t)
                    .max_w_full()
                    .child(ellipsis_text(label)),
            );
        }

        // Each section covers one subject. A line keeps neighbours apart.
        let mut sections: Vec<Div> = Vec::new();
        if !live {
            sections.push(section(t).child(quiet(DENIED, t).text_color(t.danger)));
        }
        if live && let Mode::Highlight(cmd) = mode {
            let mut part = section(t);
            let mut any = !task.is_empty();
            if !self.study_peaks(entry, cx) {
                any = true;
                part = part.child(quiet(
                    if panel.controls.has(Analyze) {
                        "暂无高能数据。可在本地分析单音轨 16 位 PCM WAV。声音不会外发。"
                    } else {
                        "没有可用的热度或响度授权，保留普通进度条。"
                    },
                    t,
                ));
            }
            if self.study_status(cmd, cx) == Status::Conflict {
                any = true;
                part = part.child(
                    quiet("旧快捷键与现有操作冲突，请先在快捷键设置中处理。", t)
                        .text_color(t.danger),
                );
            } else if panel.key.is_some() {
                any = true;
                let keys = self.keymap.recorded(cmd, self.shortcut_content());
                part = part.child(quiet(format!("待恢复的快捷键：{}", keys.join("、")), t));
            }
            if any {
                sections.push(part.children(tools(std::mem::take(&mut task))));
            }
        }
        if live && let Some(catalog) = &panel.catalog {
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
                let revision = format!("修订 {}", row.target.revision);
                let empty = row.preview.is_empty();
                sections.push(
                    section(t)
                        .child(line(
                            vec![kind.into(), format!("{number} / {total}"), revision],
                            std::mem::take(&mut turns),
                            t,
                        ))
                        .child(
                            document(
                                "study-target",
                                format!(
                                    "{kind}，第 {number} 份，共 {total} 份，修订 {}",
                                    row.target.revision
                                ),
                                row.preview.clone(),
                                t,
                            )
                            .when(empty, |v| v.text_color(t.text_dim).child("（空白）")),
                        ),
                );
            } else if total != 0 {
                sections.push(section(t).child(line(
                    vec![format!("共有 {total} 份可选笔记，用上一份或下一份选择。")],
                    std::mem::take(&mut turns),
                    t,
                )));
            }
        }
        if live && panel.discard {
            sections.push(
                section(t).child(
                    div()
                        .w_full()
                        .p(px(12.))
                        .rounded(t.r_sm)
                        .border_1()
                        .border_color(t.line)
                        .bg(t.bg)
                        .line_height(relative(1.5))
                        .child(panel.field.read(cx).draft.text.clone()),
                ),
            );
        } else if live && panel.editable(mode) {
            let mut part = section(t)
                .child(panel.field.clone())
                .children(tools(std::mem::take(&mut insert)));
            if mode == Mode::Minutes {
                part = part.child(quiet(
                    "只追加你在这里填写的纯文本。插件看不到笔记正文或文件路径。",
                    t,
                ));
            } else {
                part = part.child(quiet(
                    "摘录使用当前显示的文字字幕。插帧前请暂停，硬件表面不可直接读取时保留原画面。",
                    t,
                ));
            }
            sections.push(part);
        }
        if live && mode == Mode::Editor {
            if let Some((title, content)) = self.transcript_view(panel, entry) {
                sections.push(
                    section(t)
                        .child(line(title, std::mem::take(&mut steps), t))
                        .child(content)
                        .children(tools(std::mem::take(&mut cue))),
                );
            } else if !cue.is_empty() || !steps.is_empty() {
                let mut part = section(t);
                if panel.controls.has(Transcript(transcript::Control::Choose)) {
                    part = part.child(quiet(
                        "可选择已有的本地 SRT，按媒体时间跟随。文件仅本次使用，不改变播放字幕。",
                        t,
                    ));
                }
                steps.append(&mut cue);
                sections.push(part.children(tools(std::mem::take(&mut steps))));
            }
            let status = panel
                .transcription
                .status_detail(entry.auth.contains(Capability::TranscribeAudio));
            if status.is_some() || !task.is_empty() {
                sections.push(
                    section(t)
                        .children(status.map(|text| {
                            div()
                                .id("study-transcription-status")
                                .role(Role::Status)
                                .accessibility_id("study-transcription-status")
                                .aria_label(text.clone())
                                .w_full()
                                .child(quiet(text, t))
                        }))
                        .children(tools(std::mem::take(&mut task))),
                );
            }
            let missing: Vec<_> = [
                (
                    Capability::ReadSubtitleCue,
                    "未授权读取字幕，不能跟随转写或摘录字幕。",
                ),
                (Capability::InsertVideoFrame, "未授权插入视频帧。"),
            ]
            .into_iter()
            .filter(|(capability, _)| !entry.auth.contains(*capability))
            .map(|(_, text)| quiet(text, t))
            .collect();
            if !missing.is_empty() {
                sections.push(section(t).children(missing));
            }
        }
        if live && let Some(review) = panel.review.as_ref().map(|a| &a.request) {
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
            sections.push(
                section(t)
                    .child(quiet(text.clone(), t))
                    .child(document(
                        "study-review-body",
                        text,
                        review.preview.clone(),
                        t,
                    ))
                    .child(quiet("仅确认这一次，60 秒内有效。", t)),
            );
        }

        let empty = sections.is_empty();
        let body = (!empty).then(|| {
            let mut body = div()
                .id("study-body")
                .w_full()
                .flex_shrink_1()
                .min_h_0()
                .overflow_y_scroll()
                .p(px(16.))
                .flex()
                .flex_col()
                .gap(px(14.));
            for (index, part) in sections.into_iter().enumerate() {
                body = body
                    .when(index != 0, |v| v.child(divider_h(t).flex_none()))
                    .child(part);
            }
            body
        });
        let receipt = panel.receipt.as_ref().map(|response| {
            let (status, problem) = match response.outcome {
                Outcome::Completed => ("已完成", false),
                Outcome::Rejected => ("已拒绝", true),
                Outcome::Failed => ("未写入", true),
                Outcome::Unknown => ("结果不确定", false),
            };
            facts(
                vec![(
                    format!("本次请求 {} · {status}", response.id.0).into(),
                    problem,
                )],
                t,
            )
            .flex_none()
        });
        let status = live.then(|| {
            hbetween(12.)
                .w_full()
                .flex_none()
                .px(px(16.))
                .pb(px(12.))
                .when(empty, |v| v.pt(px(16.)))
                .child(div().flex_1().min_w_0().child(status_banner(
                    "study-status",
                    panel.status,
                    if empty || panel.review.is_some() {
                        BannerTone::Accent
                    } else {
                        BannerTone::Info
                    },
                    t,
                )))
                .children(receipt)
        });
        let subtitle = format!("{} · {}", entry.name, entry.auth.owner().id());
        let top = hstack(4.).flex_none().children(top).into_any_element();
        let scale = t.ui_scale.max(1.);
        let card = modal_card(
            &panel.dialog,
            title,
            (620. * scale).round(),
            (620. * scale).round(),
            false,
            t,
        )
        .accessibility_id("study-dialog")
        .font_family(self.appearance.font())
        .text_size(t.text_md)
        .text_color(t.text)
        .child(modal_header(
            None,
            title,
            Some(subtitle.into()),
            Some(top),
            t,
        ))
        .children(body)
        .children(status)
        .when(!answers.is_empty(), |v| {
            v.child(modal_footer(t).children(answers))
        });
        Some(
            modal_backdrop("study-backdrop", px(0.), t)
                .on_pinch(|_, _, cx| cx.stop_propagation())
                .child(card)
                .into_any_element(),
        )
    }
}

fn section(t: ThemeTokens) -> Div {
    vstack(8.)
        .w_full()
        .flex_none()
        .text_size(t.text_md)
        .text_color(t.text)
}

fn quiet(text: impl Into<SharedString>, t: ThemeTokens) -> Div {
    div()
        .w_full()
        .text_size(t.text_sm)
        .line_height(relative(1.5))
        .text_color(t.text_dim)
        .child(text.into())
}

/// What a passage is, with the buttons that move to its neighbours.
fn line(about: Vec<String>, turns: Vec<Stateful<Div>>, t: ThemeTokens) -> Div {
    let about = about.into_iter().map(|text| (text.into(), false)).collect();
    hbetween(8.)
        .w_full()
        .child(facts(about, t).flex_1().min_w_0())
        .when(!turns.is_empty(), |v| {
            v.child(hstack(4.).flex_none().mr(px(-7.)).children(turns))
        })
}

fn tools(buttons: Vec<Stateful<Div>>) -> Option<Div> {
    (!buttons.is_empty()).then(|| hstack(8.).w_full().flex_wrap().children(buttons))
}

pub(super) fn document(
    id: &'static str,
    label: String,
    text: String,
    t: ThemeTokens,
) -> Stateful<Div> {
    div()
        .id(id)
        .role(Role::Document)
        .accessibility_id(id)
        .aria_label(label)
        .aria_value(text.clone())
        .w_full()
        .flex_none()
        .max_h(px((132. * t.ui_scale).round()))
        .overflow_y_scroll()
        .p(px(12.))
        .rounded(t.r_sm)
        .bg(t.bg)
        .border_1()
        .border_color(t.line)
        .line_height(relative(1.5))
        .when(!text.is_empty(), |v| v.child(text))
}
