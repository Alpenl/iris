use super::{
    Capability, Command, DENIED, Desktop, Mode, Outcome, Panel, transcript, transcription,
};
use crate::ui::{ACCENT, HOVER, LINE, SECONDARY, TEXT, controls::command_button};
use gpui::{
    AnyElement, Context, FocusHandle, KeyDownEvent, Role, Window, div, prelude::*, px, relative,
    rgb, rgba,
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
        let title = match mode {
            Mode::Editor => "学习笔记",
            Mode::Minutes => "追加到通用笔记",
            Mode::Highlight(_) => "高能片段",
        };
        let live = self.study_live(cx);
        let mut card = div()
            .id(&panel.dialog)
            .role(Role::Dialog)
            .a11y_synthetic_children(|tree| tree.parent_node().set_modal())
            .accessibility_id("study-dialog")
            .aria_label(title)
            .w(relative(0.92))
            .max_w(px(590.))
            .max_h(relative(0.96))
            .flex()
            .flex_col()
            .gap(px(10.))
            .p(px(16.))
            .rounded_lg()
            .overflow_y_scroll()
            .bg(rgb(0x191a1d))
            .text_color(rgb(TEXT))
            .text_size(px(14.))
            .child(div().text_size(px(18.)).child(title))
            .child(div().text_color(rgb(SECONDARY)).child(format!(
                "{} · {}",
                entry.name,
                entry.auth.owner().id()
            )));
        if !live {
            card = card.child(DENIED);
        } else {
            if let Mode::Highlight(cmd) = mode {
                if !self.study_peaks(entry, cx) {
                    card = card.child(if panel.controls.has(Analyze) {
                        "暂无高能数据。可在本地分析单音轨 16 位 PCM WAV。声音不会外发。"
                    } else {
                        "没有可用的热度或响度授权，保留普通进度条。"
                    });
                }
                if self.study_status(cmd, cx) == Status::Conflict {
                    card = card.child("旧快捷键与现有操作冲突，请先在快捷键设置中处理。");
                } else if panel.key.is_some() {
                    let keys = self
                        .keymap
                        .recorded(cmd, self.shortcut_content())
                        .join("、");
                    card = card.child(format!("待恢复的快捷键  {keys}"));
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
                    card = card
                        .child(format!(
                            "{kind}  {number} / {total} · 修订 {}",
                            row.target.revision
                        ))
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
                                .p(px(10.))
                                .bg(rgb(LINE))
                                .rounded_md()
                                .child(row.preview.clone()),
                        );
                } else if total != 0 {
                    card = card.child(format!("共有 {total} 份可选笔记，用上一份或下一份选择。"));
                }
            }
            if mode == Mode::Editor {
                if let Some(body) = self.transcript_card(panel, entry) {
                    card = card.child(body);
                } else if panel.controls.has(Transcript(transcript::Control::Choose)) {
                    card = card.child(
                        "可选择已有的本地 SRT，按媒体时间跟随。文件仅本次使用，不改变播放字幕。",
                    );
                }
                card = card.child(
                    "摘录使用当前显示的文字字幕。插帧前请暂停，硬件表面不可直接读取时保留原画面。",
                );
                if !entry.auth.contains(Capability::ReadSubtitleCue) {
                    card = card.child("未授权读取字幕，不能跟随转写或摘录字幕。");
                }
                if let Some(status) = panel
                    .transcription
                    .status_detail(entry.auth.contains(Capability::TranscribeAudio))
                {
                    card = card.child(
                        div()
                            .id("study-transcription-status")
                            .role(Role::Status)
                            .accessibility_id("study-transcription-status")
                            .aria_label(status.clone())
                            .child(status),
                    );
                }
                if !entry.auth.contains(Capability::InsertVideoFrame) {
                    card = card.child("未授权插入视频帧。");
                }
            } else if mode == Mode::Minutes {
                card = card.child("只追加你在这里填写的纯文本。插件看不到笔记正文或文件路径。");
            }
            if panel.discard {
                card = card.child(panel.field.read(cx).draft.text.clone());
            } else if panel.editable(mode) {
                card = card.child(panel.field.clone());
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
                card = card.child(
                    div()
                        .id("study-review-body")
                        .role(Role::Document)
                        .accessibility_id("study-review-body")
                        .aria_label(text.clone())
                        .aria_value(review.preview.clone())
                        .child(div().text_color(rgb(ACCENT)).child(text))
                        .child(review.preview.clone()),
                );
            }
            if let Some(response) = &panel.receipt {
                let status = match response.outcome {
                    Outcome::Completed => "已完成",
                    Outcome::Rejected => "已拒绝",
                    Outcome::Failed => "未写入",
                    Outcome::Unknown => "结果不确定",
                };
                card = card.child(format!("本次请求 {} · {status}", response.id.0));
            }
            card = card.child(
                div()
                    .id("study-status")
                    .role(Role::Status)
                    .accessibility_id("study-status")
                    .aria_label(panel.status)
                    .child(panel.status),
            );
        }
        let mut row = div().flex().flex_wrap().gap(px(7.));
        for (button, focus) in &panel.controls.0 {
            let action = *button;
            if !live && action != Close {
                continue;
            }
            let choices = panel.controls.clone();
            let label = action.label(mode);
            row = row.child(
                command_button(action.id().to_owned(), label, focus, cx, move |v, w, cx| {
                    v.study_action(&choices, action, w, cx);
                })
                .rounded_md()
                .border_1()
                .border_color(rgb(LINE))
                .px(px(10.))
                .py(px(7.))
                .cursor_pointer()
                .hover(|s| s.bg(rgb(HOVER)))
                .focus_visible(|s| s.border_color(rgb(ACCENT)))
                .child(label),
            );
        }
        Some(
            div()
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .bg(rgba(0x00000088))
                .child(card.child(row))
                .into_any_element(),
        )
    }
}
