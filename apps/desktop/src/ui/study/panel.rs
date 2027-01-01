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
    fn meta(self, mode: Mode) -> (&'static str, &'static str, Place) {
        use {
            Place::*,
            transcript::Control::{Earlier, Later},
        };
        match self {
            Close => ("study-close", "关闭", Header),
            Reload => ("study-reload", "重新读取", Header),
            Keep => ("study-keep", "继续编辑", Answer),
            Discard => ("study-discard", "放弃未提交文字并关闭", Main),
            Previous => ("study-previous", "上一份", Target),
            Next => ("study-next", "下一份", Target),
            New if mode == Mode::Minutes => ("study-new", "新建通用笔记", Answer),
            New => ("study-new", "新建媒体草稿", Answer),
            Record => ("study-record", "把这段文字记入草稿", Main),
            Save => ("study-save", "保存作品", Answer),
            Review if mode == Mode::Minutes => ("study-review", "核对纪要和目标", Main),
            Review => ("study-review", "把最近的高能点记入笔记", Main),
            Confirm => ("study-confirm", "确认追加一次", Main),
            Reject => ("study-reject", "取消追加", Answer),
            Subtitle => ("study-subtitle", "摘录当前字幕", Insert),
            Frame => ("study-frame", "插入暂停帧", Insert),
            Transcript(a) => {
                let (id, lbl) = a.strings();
                let p = if matches!(a, Earlier | Later) {
                    Line
                } else {
                    Cue
                };
                (id, lbl, p)
            }
            Transcribe(a) => (a.strings().0, a.strings().1, Task),
            Analyze => ("study-analyze", "分析当前位置起 15 秒响度", Task),
            Play if mode == Mode::Highlight(Command::NextHighlight) => {
                ("study-play", "跳到下一个高能点", Main)
            }
            Play => ("study-play", "开始或停止连播", Main),
            Restore => ("study-restore", "确认恢复旧快捷键", Task),
            Unbind => ("study-unbind", "撤销快捷键恢复", Task),
        }
    }

    fn place(self) -> Place {
        self.meta(Mode::Editor).2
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
        &wanted
            .iter()
            .find_map(|b| self.0.iter().find(|(k, _)| k == b))
            .unwrap_or(&self.0[0])
            .1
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
        use transcript::Control::{Earlier, EndFind, Find, Follow, Pin};
        let next = match action {
            Pin => Follow,
            Follow => Pin,
            EndFind => Find,
            _ => action,
        };
        if let Some((_, f)) = [next, action, Earlier]
            .into_iter()
            .find_map(|a| self.0.iter().find(|(b, _)| *b == Transcript(a)))
        {
            window.focus(f, cx);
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
        let (Some(entry), Some(panel)) = (self.study.entry.clone(), self.study.panel.as_ref())
        else {
            return;
        };
        let (mode, mut buttons, mut key) = (entry.mode, vec![Close], None);
        let has = |cap| entry.auth.contains(cap);
        if panel.discard {
            buttons = vec![Keep, Discard];
        } else if panel.review.is_some() {
            buttons.extend([Reject, Confirm]);
        } else if panel.pending.is_none() {
            if let Mode::Highlight(cmd) = mode {
                if has(Capability::ReadMediaAudio) && has(Capability::ReadState) {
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
                            let content = self.shortcut_content();
                            key = self
                                .study
                                .bindings
                                .review(&self.keymap, cmd, content, entry.auth.owner())
                                .ok();
                            buttons.extend(key.is_some().then_some(Restore));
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
                    let ok = has(Capability::TranscribeAudio);
                    buttons.extend(panel.transcription.controls(ok).into_iter().map(Transcribe));
                }
                buttons.push(Reload);
                if let Some(catalog) = &panel.catalog {
                    buttons.push(New);
                    if !catalog.rows.is_empty() {
                        buttons.extend([Previous, Next]);
                    }
                    if let Some(row) = panel.row() {
                        buttons.extend(row.draft.map(|_| Save));
                        if mode == Mode::Editor {
                            buttons.push(Record);
                            buttons.extend(has(Capability::ReadSubtitleCue).then_some(Subtitle));
                            buttons.extend(has(Capability::InsertVideoFrame).then_some(Frame));
                        } else if mode == Mode::Minutes {
                            buttons.push(Review);
                        }
                    }
                }
            }
        }
        let controls = Controls::new(buttons, cx);
        let Some(panel) = self.study.panel.as_mut() else {
            return;
        };
        (panel.key, panel.controls) = (key, controls);
        let focus = if let Some(query) = panel.transcript_query() {
            query.read(cx).focus.clone()
        } else if panel.editable(mode) {
            panel.field.read(cx).focus.clone()
        } else {
            panel.controls.first(&[Keep, Reject, Close]).clone()
        };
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
            return self.photo_marks_key(event, window, cx);
        }
        let (Some(panel), Some(entry)) = (self.study.panel.as_ref(), self.study.entry.as_ref())
        else {
            return;
        };
        let (key, mods, editable) = (
            &event.keystroke,
            event.keystroke.modifiers,
            panel.editable(entry.mode),
        );
        let query = panel.transcript_query().map(|field| field.read(cx));
        use transcript::Control::{EndFind, Find, FindNext, FindPrevious};
        let controls = panel.controls.clone();
        if !super::foreground(window)
            || mods.alt
            || (editable && panel.field.read(cx).draft.mark.is_some())
            || query.is_some_and(|field| field.draft.mark.is_some())
        {
            return;
        }
        if mods.platform || mods.control {
            if key.key == "f" && !mods.shift && !event.is_held {
                if let Some(field) = query {
                    let focus = field.focus.clone();
                    window.focus(&focus, cx);
                } else if controls.has(Transcript(Find)) {
                    self.study_action(&controls, Transcript(Find), window, cx);
                } else {
                    return;
                }
                window.prevent_default();
                cx.stop_propagation();
            }
            return;
        }
        match key.key.as_str() {
            "escape" if !event.is_held => {
                let action = if panel.discard {
                    Keep
                } else if panel.review.is_some() {
                    Reject
                } else if query.is_some() {
                    Transcript(EndFind)
                } else {
                    Close
                };
                self.study_action(&controls, action, window, cx);
            }
            "tab" | "f6" => {
                let mut all: Vec<_> = controls.0.iter().map(|(_, h)| h.clone()).collect();
                if let Some(field) = query {
                    let at = controls
                        .0
                        .iter()
                        .take_while(|(button, _)| button.place() < Place::Cue)
                        .count();
                    all.insert(at, field.focus.clone());
                }
                if editable {
                    let at = controls
                        .0
                        .iter()
                        .take_while(|(b, _)| b.place() == Place::Target)
                        .count();
                    all.insert(at, panel.field.read(cx).focus.clone());
                }
                if all.is_empty() {
                    return;
                }
                let n = all.len();
                let next = all
                    .iter()
                    .position(|h| h.is_focused(window))
                    .map_or(0, |i| (i + if mods.shift { n - 1 } else { 1 }) % n);
                window.focus(&all[next], cx);
            }
            "enter"
                if !event.is_held && query.is_some_and(|field| field.focus.is_focused(window)) =>
            {
                let action = if mods.shift { FindPrevious } else { FindNext };
                self.study_action(&controls, Transcript(action), window, cx);
            }
            "enter"
                if !event.is_held && editable && panel.field.read(cx).focus.is_focused(window) =>
            {
                let act = if entry.mode == Mode::Editor {
                    Record
                } else {
                    Review
                };
                self.study_action(&controls, act, window, cx);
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
        let (entry, panel) = (self.study.entry.as_ref()?, self.study.panel.as_ref()?);
        let (mode, t, live, row) = (
            entry.mode,
            self.appearance.tokens(),
            self.study_live(cx),
            panel.row(),
        );
        let title = match mode {
            Mode::Editor => "学习笔记",
            Mode::Minutes => "追加到通用笔记",
            Mode::Highlight(_) => "高能片段",
        };
        let mut groups: [Vec<Stateful<Div>>; 7] = Default::default();
        for &(action, ref focus) in &panel.controls.0 {
            if !live && action != Close {
                continue;
            }
            let choices = panel.controls.clone();
            let (id, label, place) = action.meta(mode);
            let base = command_button(id.to_owned(), label, focus, cx, move |v, w, cx| {
                v.study_action(&choices, action, w, cx);
            });
            if action == Close {
                groups[6].push(style_icon_button(
                    base,
                    Glyph::Close,
                    false,
                    false,
                    false,
                    t,
                ));
                continue;
            }
            use {ButtonSize::*, ButtonVariant::*, Place::*};
            let (slot, variant, size) = match place {
                Target => (0, Ghost, Xs),
                Insert => (1, Secondary, Sm),
                Line => (2, Ghost, Xs),
                Cue => (3, Secondary, Sm),
                Task => (4, Secondary, Sm),
                Header => (6, Ghost, Md),
                Answer if action == New && row.is_none() => (5, Primary, Md),
                Answer => (5, Secondary, Md),
                Main if action == Discard => (5, Danger, Md),
                Main => (5, Primary, Md),
            };
            groups[slot].push(
                style_button(base, ButtonStyle::new(variant, size), t)
                    .max_w_full()
                    .child(ellipsis_text(label)),
            );
        }
        let [
            mut turns,
            mut insert,
            mut steps,
            mut cue,
            mut task,
            answers,
            top,
        ] = groups;

        let mut sections: Vec<Div> = Vec::new();
        if !live {
            sections.push(section(t).child(quiet(DENIED, t).text_color(t.danger)));
        }
        if live && let Mode::Highlight(cmd) = mode {
            let (mut part, mut any) = (section(t), !task.is_empty());
            if !self.study_peaks(entry, cx) {
                any = true;
                let msg = if panel.controls.has(Analyze) {
                    "暂无高能数据。可在本地分析单音轨 16 位 PCM WAV。声音不会外发。"
                } else {
                    "没有可用的热度或响度授权，保留普通进度条。"
                };
                part = part.child(quiet(msg, t));
            }
            if self.study_status(cmd, cx) == Status::Conflict {
                any = true;
                let msg = "旧快捷键与现有操作冲突，请先在快捷键设置中处理。";
                part = part.child(quiet(msg, t).text_color(t.danger));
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
            if let Some(r) = catalog.row() {
                let n = catalog.selected.unwrap_or_default() + 1;
                let kind = if r.target.draft.is_some() {
                    "媒体草稿"
                } else if r.target.media.is_some() {
                    "媒体笔记"
                } else {
                    "通用笔记"
                };
                let rev = r.target.revision;
                let lbl = format!("{kind}，第 {n} 份，共 {total} 份，修订 {rev}");
                let doc = document("study-target", lbl, r.preview.clone(), t)
                    .when(r.preview.is_empty(), |v| {
                        v.text_color(t.text_dim).child("（空白）")
                    });
                let facts_line = line(
                    vec![kind.into(), format!("{n} / {total}"), format!("修订 {rev}")],
                    std::mem::take(&mut turns),
                    t,
                );
                sections.push(section(t).child(facts_line).child(doc));
            } else if total != 0 {
                let msg = format!("共有 {total} 份可选笔记，用上一份或下一份选择。");
                sections.push(section(t).child(line(vec![msg], std::mem::take(&mut turns), t)));
            }
        }
        if live && panel.discard {
            let draft = panel.field.read(cx).draft.text.clone();
            sections.push(section(t).child(text_card(t).child(draft)));
        } else if live && panel.editable(mode) {
            let hint = if mode == Mode::Minutes {
                "只追加你在这里填写的纯文本。插件看不到笔记正文或文件路径。"
            } else {
                "摘录使用当前显示的文字字幕。插帧前请暂停，硬件表面不可直接读取时保留原画面。"
            };
            sections.push(
                section(t)
                    .child(panel.field.clone())
                    .children(tools(std::mem::take(&mut insert)))
                    .child(quiet(hint, t)),
            );
        }
        if live && mode == Mode::Editor {
            if let Some((title, content)) = self.transcript_view(panel, entry) {
                sections.push(
                    section(t)
                        .child(line(title, std::mem::take(&mut steps), t))
                        .child(content)
                        .children(panel.transcript_query().cloned())
                        .children(tools(std::mem::take(&mut cue))),
                );
            } else if !cue.is_empty() || !steps.is_empty() {
                let has_choose = panel.controls.has(Transcript(transcript::Control::Choose));
                steps.append(&mut cue);
                sections.push(
                    section(t)
                        .when(has_choose, |p| {
                            p.child(quiet(
                                "可选择已有的本地 SRT，按媒体时间跟随。文件仅本次使用，不改变播放字幕。",
                                t,
                            ))
                        })
                        .children(tools(std::mem::take(&mut steps))),
                );
            }
            let status = panel
                .transcription
                .status_detail(entry.auth.contains(Capability::TranscribeAudio));
            if status.is_some() || !task.is_empty() {
                let label = status.map(|text| {
                    quiet(text.clone(), t)
                        .id("study-transcription-status")
                        .role(Role::Status)
                        .accessibility_id("study-transcription-status")
                        .aria_label(text)
                });
                sections.push(
                    section(t)
                        .children(label)
                        .children(tools(std::mem::take(&mut task))),
                );
            }
            let mut missing = Vec::new();
            if !entry.auth.contains(Capability::ReadSubtitleCue) {
                missing.push(quiet("未授权读取字幕，不能跟随转写或摘录字幕。", t));
            }
            if !entry.auth.contains(Capability::InsertVideoFrame) {
                missing.push(quiet("未授权插入视频帧。", t));
            }
            if !missing.is_empty() {
                sections.push(section(t).children(missing));
            }
        }
        if live && let Some(r) = panel.review.as_ref().map(|a| &a.request) {
            let target_lbl = if r.contract.is_some() {
                "通用笔记 · notes.append v1"
            } else {
                "选定媒体笔记"
            };
            let text = format!("{} → {target_lbl} · {} 字节", r.sender.id(), r.bytes);
            sections.push(
                section(t)
                    .child(quiet(text.clone(), t))
                    .child(document("study-review-body", text, r.preview.clone(), t))
                    .child(quiet("仅确认这一次，60 秒内有效。", t)),
            );
        }

        let empty = sections.is_empty();
        let body = (!empty).then(|| {
            let base = vstack(14.)
                .id("study-body")
                .w_full()
                .flex_shrink_1()
                .min_h_0()
                .overflow_y_scroll()
                .p(px(16.));
            sections.into_iter().enumerate().fold(base, |b, (i, part)| {
                b.when(i != 0, |v| v.child(divider_h(t).flex_none()))
                    .child(part)
            })
        });
        let receipt = panel.receipt.as_ref().map(|r| {
            let (s, err) = match r.outcome {
                Outcome::Completed => ("已完成", false),
                Outcome::Rejected => ("已拒绝", true),
                Outcome::Failed => ("未写入", true),
                Outcome::Unknown => ("结果不确定", false),
            };
            facts(vec![(format!("本次请求 {} · {s}", r.id.0).into(), err)], t).flex_none()
        });
        let tone = if empty || panel.review.is_some() {
            BannerTone::Accent
        } else {
            BannerTone::Info
        };
        let status = live.then(|| {
            let banner = status_banner("study-status", panel.status, tone, t);
            hbetween(12.)
                .w_full()
                .flex_none()
                .px(px(16.))
                .pb(px(12.))
                .when(empty, |v| v.pt(px(16.)))
                .child(div().flex_1().min_w_0().child(banner))
                .children(receipt)
        });
        let subtitle = format!("{} · {}", entry.name, entry.auth.owner().id()).into();
        let top = hstack(4.).flex_none().children(top).into_any_element();
        let dim = (620. * t.ui_scale.max(1.)).round();
        let card = modal_card(&panel.dialog, title, dim, dim, false, t)
            .accessibility_id("study-dialog")
            .font_family(self.appearance.font())
            .text_size(t.text_md)
            .text_color(t.text)
            .child(modal_header(None, title, Some(subtitle), Some(top), t))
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

fn text_card(t: ThemeTokens) -> Div {
    div()
        .w_full()
        .p(px(12.))
        .rounded(t.r_sm)
        .bg(t.bg)
        .border_1()
        .border_color(t.line)
        .line_height(relative(1.5))
}

pub(super) fn document(
    id: &'static str,
    label: String,
    text: String,
    t: ThemeTokens,
) -> Stateful<Div> {
    text_card(t)
        .id(id)
        .role(Role::Document)
        .accessibility_id(id)
        .aria_label(label)
        .aria_value(text.clone())
        .flex_none()
        .max_h(px((132. * t.ui_scale).round()))
        .overflow_y_scroll()
        .when(!text.is_empty(), |v| v.child(text))
}
