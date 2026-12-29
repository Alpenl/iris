use super::super::NoteTarget;
use super::{Action, Appearance, Context, Desktop, Edit, Key, Notes, Page, frames, lines, source};
use crate::ui::controls::command_button;
use gpui::{AnyElement, Role, div, prelude::*, px, relative, rgb, rgba};

impl Action {
    fn label(self, a: Appearance) -> (&'static str, &'static str) {
        use Action::*;
        let (id, zh, en) = match self {
            Close => ("notes-close", "关闭", "Close"),
            Copy => ("notes-copy", "复制本次输入", "Copy this input"),
            Stop => ("notes-stop", "取消操作", "Cancel operation"),
            Back => ("notes-back", "返回", "Back"),
            Keep => ("notes-keep", "继续编辑", "Keep editing"),
            Discard => ("notes-discard", "放弃本次输入", "Discard input"),
            Previous => ("notes-previous", "上一份", "Previous"),
            Next => ("notes-next", "下一份", "Next"),
            Originals => ("notes-originals", "找回原文…", "Recover original…"),
            RestoreOriginal => (
                "notes-restore-original",
                "确认另存为新草稿",
                "Confirm new draft",
            ),
            History => ("notes-history", "全部历史与草稿", "History and drafts"),
            Search => ("notes-search", "搜索笔记", "Search notes"),
            Find => ("notes-find", "搜索已保存笔记", "Search saved notes"),
            New => ("notes-new", "新建通用笔记", "New general note"),
            Media => ("notes-media", "为当前媒体新建", "New media note"),
            Append => ("notes-append", "追加一段", "Append paragraph"),
            Links => ("notes-links", "查看时间链接", "View time links"),
            PreviousLink => ("notes-link-previous", "上一个链接", "Previous link"),
            NextLink => ("notes-link-next", "下一个链接", "Next link"),
            Frames => ("notes-frames", "查看帧图", "View frames"),
            PreviousFrame => ("notes-frame-previous", "上一张", "Previous frame"),
            NextFrame => ("notes-frame-next", "下一张", "Next frame"),
            FrameLine => ("notes-frame-line", "查看原文行", "Go to source line"),
            Zoom(frames::Scale::Fit) => ("notes-frame-fit", "适应窗口", "Fit"),
            Zoom(frames::Scale::Actual) => ("notes-frame-actual", "缩放至 100%", "Zoom to 100%"),
            Zoom(frames::Scale::Double) => ("notes-frame-double", "缩放至 200%", "Zoom to 200%"),
            Jump => ("notes-link-jump", "关闭笔记并跳转", "Close notes and seek"),
            Quote => ("notes-link-quote", "引用此时间写批注", "Annotate this time"),
            Undo => ("notes-undo", "撤销刚才的追加…", "Undo last append…"),
            ConfirmUndo => ("notes-undo-confirm", "确认撤销追加", "Confirm undo"),
            Lines => ("notes-lines", "选择要编辑的行", "Select a line to edit"),
            PreviousLine => ("notes-previous-line", "上一行", "Previous line"),
            NextLine => ("notes-next-line", "下一行", "Next line"),
            Change => ("notes-change", "编辑这一行", "Edit this line"),
            Save => ("notes-save", "保存作品", "Save note"),
            SaveCopy => ("notes-save-copy", "另存冲突副本", "Save conflict copy"),
            Recover => ("notes-recover", "保存此草稿为作品", "Save this draft"),
            Export => ("notes-export", "导出 ZIP…", "Export ZIP…"),
            Confirm => ("notes-confirm", "确认导出本次修订", "Export this revision"),
        };
        (id, a.label(zh, en))
    }
}

impl Notes {
    fn title(&self) -> &'static str {
        let a = self.appearance;
        if self.discard {
            return a.label("放弃未保存的输入？", "Discard unsaved input?");
        }
        match self.page {
            Page::Browse => a.label("本机笔记与导出", "Local notes and export"),
            Page::Originals => a.label(
                "检查未收录的原文和旧修订",
                "Review detached originals and earlier revisions",
            ),
            Page::Interrupted => a.label("已保留本次输入", "Retained note input"),
            Page::Search => a.label("搜索已保存笔记的正文", "Search saved note text"),
            Page::Picking(_) | Page::Confirm(_) => a.label("导出所选笔记", "Export selected note"),
            Page::Issues => a.label("未能导出的附件", "Attachments omitted from the ZIP"),
            Page::Lines(_) => a.label("选择要编辑的行", "Select a line to edit"),
            Page::Links(_) => a.label("回看笔记中的时间链接", "Review time links"),
            Page::Frame => a.label("已保存的帧图", "Saved frames"),
            Page::Undo => a.label("仅撤销下面这段追加？", "Undo only the addition below?"),
            Page::Edit(Edit::Quote(_)) => a.label(
                "在笔记末尾追加时间与批注",
                "Append a time link and annotation",
            ),
            Page::Edit(Edit::New(None)) if self.excerpt.is_some() => {
                a.label("为所选段落添加批注", "Annotate selected passage")
            }
            Page::Edit(Edit::New(None)) => a.label("新建通用笔记", "New general note"),
            Page::Edit(Edit::New(Some(_))) => {
                a.label("为当前媒体新建笔记", "New note for current media")
            }
            Page::Edit(Edit::Line(..)) => a.label("修改所选行", "Edit selected line"),
            Page::Edit(_) => a.label("在末尾追加一段", "Append paragraph"),
        }
    }

    fn body(&self, id: &'static str, label: String, body: String) -> AnyElement {
        let p = self.appearance.colors();
        let text = gpui::SharedString::from(body);
        div()
            .id(&self.document)
            .track_focus(&self.document)
            .role(Role::Document)
            .accessibility_id(id)
            .aria_label(label)
            .aria_value(text.clone())
            .track_scroll(&self.scroll)
            .overflow_y_scroll()
            .h(px(150.))
            .flex_none()
            .p(px(8.))
            .border_1()
            .border_color(rgb(p.line))
            .focus_visible(|s| s.border_color(rgb(p.accent)))
            .bg(rgb(p.window))
            .child(text)
            .into_any_element()
    }

    pub(in crate::ui::study) fn render(&self, cx: &Context<Desktop>) -> AnyElement {
        let a = self.appearance;
        let p = a.colors();
        let title = self.title();
        let mut card = div()
            .id(&self.dialog)
            .role(Role::Dialog)
            .a11y_synthetic_children(|tree| tree.parent_node().set_modal())
            .accessibility_id("notes-dialog")
            .aria_label(title)
            .w(relative(0.92))
            .max_w(px(620.))
            .max_h(relative(0.96))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(10.))
            .p(px(16.))
            .rounded_lg()
            .bg(rgb(p.panel))
            .text_color(rgb(p.text))
            .text_size(px(a.metrics().text))
            .child(div().text_size(px(a.metrics().text + 4.)).child(title));
        if self.page == Page::Originals {
            if self.preview()
                && let Some(view) = &self.originals
            {
                let label = format!(
                    "{}  {} / {}",
                    a.label("原文", "Original"),
                    view.at + 1,
                    view.count
                );
                let body = match &view.selected {
                    None => a.label("（无法读取）", "(Unreadable)"),
                    Some(entry) if entry.markdown().is_empty() => a.label("（空白）", "(Empty)"),
                    Some(entry) => entry.markdown(),
                };
                card = card.child(label.clone()).child(self.body(
                    "notes-original",
                    label,
                    body.to_owned(),
                ));
            }
        } else if self.page == Page::Issues {
            card = card.child(self.body("notes-export-issues", title.into(), self.issues.clone()));
        } else if self.page == Page::Frame
            && let (Some(doc), Some(at), Some(frame)) =
                (&self.history.document, self.frame_at, &self.frame)
            && let Some(reference) = at.current(doc)
        {
            let label = reference.description(a, at.index, doc.frames.len());
            card = match frame {
                frames::Preview::Image(image) => {
                    card.child(image.render(a, label, &self.document, &self.scroll))
                }
                frames::Preview::Missing | frames::Preview::Damaged => {
                    let reason = if matches!(frame, frames::Preview::Missing) {
                        a.label("找不到这张帧图。", "This frame is missing.")
                    } else {
                        a.label("这张帧图已损坏。", "This frame is damaged.")
                    };
                    let hint =
                        a.label("回车查看原文行。", "Press Enter to review the source line.");
                    let body = format!("{reason} {hint}\nattachment:{}", reference.digest);
                    let accessible = format!("{label} · {reason}");
                    card.child(label)
                        .child(self.body("notes-frame-issue", accessible, body))
                }
            };
        } else if self.preview()
            && let Some(excerpt) = &self.excerpt
        {
            card = card.child(self.body(
                "notes-viewer-excerpt",
                a.label("所选原文", "Selected excerpt").into(),
                excerpt.clone(),
            ));
        } else if self.preview() && self.page == Page::Interrupted {
            let body = self.field.read(cx).draft.text.clone();
            card = card.child(self.body("notes-retained", title.into(), body));
        } else if self.preview()
            && let Some(doc) = &self.history.document
        {
            let category = if matches!(doc.selection.key, Key::Draft(_)) {
                a.label("草稿", "Draft")
            } else if doc.copy {
                a.label("冲突副本", "Conflict copy")
            } else {
                match &doc.target {
                    NoteTarget::General => a.label("通用笔记", "General note"),
                    NoteTarget::Media(key) if self.media.is_some_and(|t| t.media == *key) => {
                        a.label("当前媒体笔记", "Current media note")
                    }
                    NoteTarget::Media(_) => a.label("媒体笔记", "Media note"),
                    NoteTarget::Unmatched(_) => {
                        a.label("未关联媒体的旧笔记", "Unmatched imported note")
                    }
                }
            };
            let mut label = format!(
                "{category}  {} / {} · {} {}",
                self.history.at + 1,
                self.history.rows.len(),
                a.label("修订", "Revision"),
                doc.selection.revision
            );
            let raw = match self.page {
                Page::Undo => self
                    .history
                    .undo
                    .as_ref()
                    .and_then(|u| u.added(doc))
                    .unwrap_or_default(),
                Page::Links(i) | Page::Edit(Edit::Quote(super::Citation { index: i, .. })) => {
                    if let Some((row, link)) = doc.links.get(i) {
                        label.push_str(&format!(
                            " · {} {} / {} · {} · {} {}",
                            a.label("时间链接", "Time link"),
                            i + 1,
                            doc.links.len(),
                            source::stamp(link.position_ms),
                            a.label("行", "Line"),
                            row + 1,
                        ));
                        lines::get(doc.body(), *row).unwrap_or_default()
                    } else {
                        doc.body()
                    }
                }
                Page::Lines(i) | Page::Edit(Edit::Line(_, i)) => {
                    label.push_str(&format!(
                        " · {} {} / {}",
                        a.label("行", "Line"),
                        i + 1,
                        lines::count(doc.body())
                    ));
                    lines::get(doc.body(), i).unwrap_or_default()
                }
                _ => doc.body(),
            };
            let body = if raw.is_empty() {
                a.label("（空白）", "(Empty)")
            } else {
                raw
            };
            card = card.child(label.clone()).child(self.body(
                "notes-document",
                label,
                body.to_owned(),
            ));
            if let Page::Links(index) = self.page {
                card = card.child(if !self.link_available(index) {
                    a.label(
                        "当前影音与链接未关联，无法跳转。请先核对原件。",
                        "No matching local media. Check the original before seeking.",
                    )
                } else if matches!(doc.selection.key, Key::Draft(_)) {
                    a.label(
                        "草稿可回看。请先保存为作品，再追加时间批注。",
                        "You can revisit a draft. Save it before adding an annotation.",
                    )
                } else {
                    a.label(
                        "跳转前会核对媒体和时长。再次打开笔记可回到此链接。",
                        "Media and duration are checked before seeking. Reopen notes to return here.",
                    )
                });
            }
        }
        if self.history.unavailable != 0 && self.page == Page::Browse {
            let n = self.history.unavailable;
            card = card.child(if a.english() {
                format!("{n} unreadable or unlinked entries. Originals are untouched.")
            } else {
                format!("{n} 份记录暂时无法读取或关联，已保留原件。")
            });
        }
        if self.field() {
            card = card.child(self.field.clone());
        } else if self.discard {
            card = card.child(self.field.read(cx).draft.text.clone());
        }
        if let Some(output) = &self.destination {
            let label = output.path.display().to_string();
            card = card.child(
                div()
                    .id("notes-destination")
                    .role(Role::Document)
                    .accessibility_id("notes-destination")
                    .aria_label(a.label("导出目标", "Export destination"))
                    .aria_value(label.clone())
                    .child(label),
            );
        }
        let mut row = div().flex().flex_wrap().gap(px(7.));
        for (action, focus) in &self.controls {
            let origin = focus.clone();
            let (id, mut label) = action.label(a);
            if *action == Action::Frames && self.page == Page::Issues {
                label = a.label("定位首个未导出项", "Locate first omission");
            }
            row = row.child(
                command_button(id, label, focus, cx, move |view, window, cx| {
                    view.notes_action(&origin, window, cx)
                })
                .border_1()
                .border_color(rgb(p.line))
                .px(px(9.))
                .py(px(6.))
                .rounded_md()
                .cursor_pointer()
                .hover(|s| s.bg(rgb(p.hover)))
                .focus_visible(|s| s.border_color(rgb(p.accent)))
                .child(label),
            );
        }
        if !self.status.is_empty() {
            card = card.child(
                div()
                    .id("notes-status")
                    .role(Role::Status)
                    .accessibility_id("notes-status")
                    .aria_label(self.status.clone())
                    .text_color(rgb(p.muted))
                    .child(self.status.clone()),
            );
        }
        div()
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .bg(rgba(p.scrim))
            .child(card.child(row))
            .into_any_element()
    }
}
