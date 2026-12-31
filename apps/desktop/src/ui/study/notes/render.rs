use super::super::NoteTarget;
use super::{
    Action, Appearance, Context, Desktop, Edit, Key, Notes, Page, Place, frames, lines, source,
};
use crate::ui::{
    controls::command_button,
    kit::{
        BannerTone, ButtonSize, ButtonStyle, ButtonVariant, Glyph, ThemeTokens, ellipsis_text,
        facts, hbetween, hstack, modal_backdrop, modal_card, modal_footer, modal_header,
        status_banner, style_back_button, style_button, style_icon_button,
    },
};
use gpui::{AnyElement, Div, Role, SharedString, div, prelude::*, px, relative};

/// The text or picture a page is about, with what is known about it.
struct Reading {
    facts: Vec<(SharedString, bool)>,
    content: AnyElement,
    hint: Option<SharedString>,
}

fn quiet(text: impl Into<SharedString>, t: ThemeTokens) -> Div {
    div()
        .w_full()
        .text_size(t.text_sm)
        .line_height(relative(1.5))
        .text_color(t.text_dim)
        .child(text.into())
}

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
            Originals => ("notes-originals", "找回原文", "Recover original"),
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
            Undo => ("notes-undo", "撤销刚才的追加", "Undo last append"),
            ConfirmUndo => ("notes-undo-confirm", "确认撤销追加", "Confirm undo"),
            Lines => ("notes-lines", "选择要编辑的行", "Select a line to edit"),
            PreviousLine => ("notes-previous-line", "上一行", "Previous line"),
            NextLine => ("notes-next-line", "下一行", "Next line"),
            Change => ("notes-change", "编辑这一行", "Edit this line"),
            Save => ("notes-save", "保存作品", "Save note"),
            SaveCopy => ("notes-save-copy", "另存冲突副本", "Save conflict copy"),
            Recover => ("notes-recover", "保存此草稿为作品", "Save this draft"),
            Export => ("notes-export", "导出 ZIP", "Export ZIP"),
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

    fn body(&self, id: &'static str, label: String, text: String, code: bool) -> AnyElement {
        let t = self.appearance.tokens();
        let text = SharedString::from(text);
        div()
            .id(&self.document)
            .track_focus(&self.document)
            .role(Role::Document)
            .accessibility_id(id)
            .aria_label(label)
            .aria_value(text.clone())
            .track_scroll(&self.scroll)
            .overflow_y_scroll()
            .min_h(px((72. * t.ui_scale).round()))
            .max_h(px((220. * t.ui_scale).round()))
            .w_full()
            .flex_none()
            .p(px(12.))
            .rounded(t.r_sm)
            .border_1()
            .border_color(t.line)
            .bg(t.bg)
            .text_color(t.text)
            .line_height(relative(1.5))
            .when(code, |v| v.font_family(t.font_mono).text_size(t.text_sm))
            .focus_visible(move |s| s.border_color(t.accent))
            .child(text)
            .into_any_element()
    }

    fn category(&self, doc: &source::Document) -> &'static str {
        let a = self.appearance;
        if matches!(doc.selection.key, Key::Draft(_)) {
            return a.label("草稿", "Draft");
        }
        if doc.copy {
            return a.label("冲突副本", "Conflict copy");
        }
        match &doc.target {
            NoteTarget::General => a.label("通用笔记", "General note"),
            NoteTarget::Media(key) if self.media.is_some_and(|t| t.media == *key) => {
                a.label("当前媒体笔记", "Current media note")
            }
            NoteTarget::Media(_) => a.label("媒体笔记", "Media note"),
            NoteTarget::Unmatched(_) => a.label("未关联媒体的旧笔记", "Unmatched imported note"),
        }
    }

    fn reading(&self, cx: &Context<Desktop>) -> Option<Reading> {
        let a = self.appearance;
        if self.page == Page::Issues {
            return Some(Reading {
                facts: vec![(
                    a.label("未包含在 ZIP 中的附件清单", "Omitted attachments")
                        .into(),
                    false,
                )],
                content: self.body(
                    "notes-export-issues",
                    self.title().into(),
                    self.issues.clone(),
                    true,
                ),
                hint: None,
            });
        }
        if self.page == Page::Originals {
            let view = self.originals.as_ref().filter(|_| self.preview())?;
            let name = a.label("原文", "Original");
            let place = format!("{} / {}", view.at + 1, view.count);
            let text = match &view.selected {
                None => a.label("（无法读取）", "(Unreadable)"),
                Some(entry) if entry.markdown().is_empty() => a.label("（空白）", "(Empty)"),
                Some(entry) => entry.markdown(),
            };
            return Some(Reading {
                facts: vec![(name.into(), false), (place.clone().into(), false)],
                content: self.body(
                    "notes-original",
                    format!("{name}  {place}"),
                    text.to_owned(),
                    false,
                ),
                hint: None,
            });
        }
        if self.page == Page::Frame
            && let (Some(doc), Some(at), Some(frame)) =
                (&self.history.document, self.frame_at, &self.frame)
            && let Some(reference) = at.current(doc)
        {
            let label = reference.description(a, at.index, doc.frames.len());
            let mut facts = vec![(label.clone().into(), false)];
            let reason = match frame {
                frames::Preview::Image(image) => {
                    facts.extend(image.facts(a).map(|fact| (fact.into(), false)));
                    return Some(Reading {
                        facts,
                        content: image.render(a, &label, &self.document, &self.scroll),
                        hint: Some(image.hint(a).into()),
                    });
                }
                frames::Preview::Missing => a.label("找不到这张帧图。", "This frame is missing."),
                frames::Preview::Damaged => a.label("这张帧图已损坏。", "This frame is damaged."),
            };
            let next = a.label("回车查看原文行。", "Press Enter to review the source line.");
            return Some(Reading {
                facts,
                content: self.body(
                    "notes-frame-issue",
                    format!("{label} · {reason}"),
                    format!("{reason} {next}\nattachment:{}", reference.digest),
                    true,
                ),
                hint: None,
            });
        }
        if !self.preview() {
            return None;
        }
        if let Some(excerpt) = &self.excerpt {
            let label = a.label("所选原文", "Selected excerpt");
            return Some(Reading {
                facts: vec![(label.into(), false)],
                content: self.body("notes-viewer-excerpt", label.into(), excerpt.clone(), false),
                hint: None,
            });
        }
        if self.page == Page::Interrupted {
            return Some(Reading {
                facts: Vec::new(),
                content: self.body(
                    "notes-retained",
                    self.title().into(),
                    self.field.read(cx).draft.text.clone(),
                    false,
                ),
                hint: None,
            });
        }
        let doc = self.history.document.as_ref()?;
        let category = self.category(doc);
        let place = format!("{} / {}", self.history.at + 1, self.history.rows.len());
        let revision = format!("{} {}", a.label("修订", "Revision"), doc.selection.revision);
        let mut label = format!("{category}  {place} · {revision}");
        let mut facts: Vec<(SharedString, bool)> = vec![
            (category.into(), false),
            (place.into(), false),
            (revision.into(), false),
        ];
        let mut detail = |fact: String| {
            label.push_str(" · ");
            label.push_str(&fact);
            facts.push((fact.into(), false));
        };
        let mut hint = None;
        let raw = match self.page {
            Page::Undo => self
                .history
                .undo
                .as_ref()
                .and_then(|u| u.added(doc))
                .unwrap_or_default(),
            Page::Links(i) | Page::Edit(Edit::Quote(super::Citation { index: i, .. })) => {
                if let Some((row, link)) = doc.links.get(i) {
                    detail(format!(
                        "{} {} / {}",
                        a.label("时间链接", "Time link"),
                        i + 1,
                        doc.links.len()
                    ));
                    detail(source::stamp(link.position_ms));
                    detail(format!("{} {}", a.label("行", "Line"), row + 1));
                    lines::get(doc.body(), *row).unwrap_or_default()
                } else {
                    doc.body()
                }
            }
            Page::Lines(i) | Page::Edit(Edit::Line(_, i)) => {
                detail(format!(
                    "{} {} / {}",
                    a.label("行", "Line"),
                    i + 1,
                    lines::count(doc.body())
                ));
                lines::get(doc.body(), i).unwrap_or_default()
            }
            _ => {
                for (count, name) in [
                    (doc.links.len(), a.label("时间链接", "links")),
                    (doc.frames.len(), a.label("帧图", "frames")),
                ] {
                    if count != 0 {
                        facts.push((format!("{count} {name}").into(), false));
                    }
                }
                doc.body()
            }
        };
        if let Page::Links(index) = self.page {
            hint = Some(SharedString::from(if !self.link_available(index) {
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
            }));
        }
        let text = if raw.is_empty() {
            a.label("（空白）", "(Empty)")
        } else {
            raw
        };
        Some(Reading {
            facts,
            content: self.body("notes-document", label, text.to_owned(), false),
            hint,
        })
    }

    pub(in crate::ui::study) fn render(&self, cx: &Context<Desktop>) -> AnyElement {
        let a = self.appearance;
        let t = a.tokens();
        let title = self.title();
        let (mut back, mut turns, mut tools, mut aside, mut answers, mut header) =
            (None, vec![], vec![], vec![], vec![], vec![]);
        // With nothing to read yet, writing the first note is the main thing to do.
        let first =
            self.page == Page::Browse && self.history.document.is_none() && self.pending.is_none();
        for (action, focus) in &self.controls {
            let origin = focus.clone();
            let (id, mut label) = action.label(a);
            if *action == Action::Frames && self.page == Page::Issues {
                label = a.label("定位首个未导出项", "Locate first omission");
            }
            let base = command_button(id, label, focus, cx, move |view, window, cx| {
                view.notes_action(&origin, window, cx)
            });
            let place = self.place(*action);
            if place == Place::Back {
                back = Some(style_back_button(base, t).into_any_element());
                continue;
            }
            if *action == Action::Close {
                header.push(style_icon_button(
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
            let (group, variant, size) = match place {
                Place::Turn => (&mut turns, Ghost, Xs),
                Place::Tool => (&mut tools, Secondary, Sm),
                Place::Aside => (&mut aside, Ghost, Md),
                Place::Header | Place::Back => (&mut header, Ghost, Md),
                Place::Answer if first && *action == Action::New && self.media.is_none() => {
                    (&mut answers, Primary, Md)
                }
                Place::Answer if first && *action == Action::Media => (&mut answers, Primary, Md),
                Place::Answer => (&mut answers, Secondary, Md),
                Place::Main if matches!(action, Action::Discard | Action::ConfirmUndo) => {
                    (&mut answers, Danger, Md)
                }
                Place::Main => (&mut answers, Primary, Md),
            };
            group.push(
                style_button(base, ButtonStyle::new(variant, size), t)
                    .max_w_full()
                    .child(ellipsis_text(label)),
            );
        }

        let mut parts: Vec<AnyElement> = Vec::new();
        let (about, content, hint) = match self.reading(cx) {
            Some(view) => (view.facts, Some(view.content), view.hint),
            None => (Vec::new(), None, None),
        };
        if !about.is_empty() || !turns.is_empty() {
            parts.push(
                hbetween(8.)
                    .w_full()
                    .flex_none()
                    .child(facts(about, t).flex_1().min_w_0())
                    .when(!turns.is_empty(), |v| {
                        v.child(hstack(4.).flex_none().mr(px(-7.)).children(turns))
                    })
                    .into_any_element(),
            );
        }
        parts.extend(content);
        parts.extend(hint.map(|text| quiet(text, t).into_any_element()));
        if !tools.is_empty() {
            parts.push(
                hstack(8.)
                    .w_full()
                    .flex_none()
                    .flex_wrap()
                    .children(tools)
                    .into_any_element(),
            );
        }
        if self.history.unavailable != 0 && self.page == Page::Browse {
            let n = self.history.unavailable;
            parts.push(
                quiet(
                    if a.english() {
                        format!("{n} unreadable or unlinked entries. Originals are untouched.")
                    } else {
                        format!("{n} 份记录暂时无法读取或关联，已保留原件。")
                    },
                    t,
                )
                .into_any_element(),
            );
        }
        if self.field() {
            parts.push(self.field.clone().into_any_element());
        } else if self.discard {
            parts.push(
                div()
                    .w_full()
                    .flex_none()
                    .p(px(12.))
                    .rounded(t.r_sm)
                    .border_1()
                    .border_color(t.line)
                    .bg(t.bg)
                    .line_height(relative(1.5))
                    .child(self.field.read(cx).draft.text.clone())
                    .into_any_element(),
            );
        }
        if let Some(output) = &self.destination {
            let path = output.path.display().to_string();
            let label = a.label("导出目标", "Export destination");
            parts.push(
                div()
                    .w_full()
                    .flex_none()
                    .flex()
                    .flex_col()
                    .gap(t.sp_1)
                    .child(quiet(label, t))
                    .child(
                        div()
                            .id("notes-destination")
                            .role(Role::Document)
                            .accessibility_id("notes-destination")
                            .aria_label(label)
                            .aria_value(path.clone())
                            .font_family(t.font_mono)
                            .text_size(t.text_sm)
                            .child(path),
                    )
                    .into_any_element(),
            );
        }

        let empty = parts.is_empty();
        let status = (!self.status.is_empty()).then(|| {
            let tone = if self.failed {
                BannerTone::Danger
            } else if empty
                || matches!(
                    self.page,
                    Page::Confirm(_) | Page::Originals | Page::Interrupted
                )
            {
                BannerTone::Accent
            } else {
                BannerTone::Info
            };
            div()
                .w_full()
                .flex_none()
                .px(px(16.))
                .pb(px(12.))
                .when(empty, |v| v.pt(px(16.)))
                .child(status_banner("notes-status", self.status.clone(), tone, t))
        });
        let body = (!empty).then(|| {
            div()
                .id("notes-body")
                .w_full()
                .flex_shrink_1()
                .min_h_0()
                .overflow_y_scroll()
                .p(px(16.))
                .flex()
                .flex_col()
                .gap(t.sp_3)
                .children(parts)
        });
        let footer = (!aside.is_empty() || !answers.is_empty()).then(|| {
            modal_footer(t)
                .child(hstack(4.).ml(px(-7.)).mr_auto().flex_wrap().children(aside))
                .children(answers)
        });
        let actions = (!header.is_empty())
            .then(|| hstack(4.).flex_none().children(header).into_any_element());
        let scale = t.ui_scale.max(1.);
        let card = modal_card(
            &self.dialog,
            title,
            (640. * scale).round(),
            (600. * scale).round(),
            false,
            t,
        )
        .accessibility_id("notes-dialog")
        .font_family(a.font())
        .text_size(t.text_md)
        .text_color(t.text)
        .child(modal_header(back, title, None, actions, t))
        .children(body)
        .children(status)
        .children(footer);
        modal_backdrop("notes-backdrop", px(0.), t)
            .on_pinch(|_, _, cx| cx.stop_propagation())
            .child(card)
            .into_any_element()
    }
}
