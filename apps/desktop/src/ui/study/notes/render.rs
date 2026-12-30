use super::super::NoteTarget;
use super::{Action, Appearance, Context, Desktop, Edit, Key, Notes, Page, frames, lines, source};
use crate::ui::{
    controls::command_button,
    kit::{
        BadgeTone, ButtonSize, ButtonStyle, ButtonVariant, Glyph, IconSize, badge, ellipsis_text,
        hbetween, hstack, icons, inset_card, keycap, modal_backdrop, modal_footer, modal_header,
        panel_card, section_label, style_button, vstack,
    },
};
use gpui::{AnyElement, FontWeight, MouseButton, Role, div, prelude::*, px, relative};

#[derive(Clone, Copy)]
enum BodyTone {
    Standard,
    Quote,
    Recovery,
    Danger,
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

    fn presentation(self, conflict: bool) -> (ButtonVariant, Option<Glyph>) {
        use Action::*;
        match self {
            Save if !conflict => (ButtonVariant::Primary, Some(Glyph::Check)),
            Save => (ButtonVariant::Secondary, Some(Glyph::Check)),
            SaveCopy | Find | Confirm | RestoreOriginal | Recover | Change => (
                ButtonVariant::Primary,
                Some(match self {
                    Find => Glyph::Search,
                    _ => Glyph::Check,
                }),
            ),
            Jump => (ButtonVariant::Primary, Some(Glyph::Play)),
            Discard | ConfirmUndo | Stop => (ButtonVariant::Danger, Some(Glyph::Close)),
            Close => (ButtonVariant::Secondary, Some(Glyph::Close)),
            Back => (ButtonVariant::Secondary, Some(Glyph::Prev)),
            Keep => (ButtonVariant::Secondary, None),
            Copy => (ButtonVariant::Secondary, Some(Glyph::CopyImage)),
            Previous | PreviousLink | PreviousFrame | PreviousLine => {
                (ButtonVariant::Secondary, Some(Glyph::Prev))
            }
            Next | NextLink | NextFrame | NextLine => (ButtonVariant::Secondary, Some(Glyph::Next)),
            History => (ButtonVariant::Chip, Some(Glyph::Layers)),
            Search => (ButtonVariant::Chip, Some(Glyph::Search)),
            New | Append => (ButtonVariant::Chip, Some(Glyph::Plus)),
            Media => (ButtonVariant::Chip, Some(Glyph::Video)),
            Links => (ButtonVariant::Chip, Some(Glyph::Link)),
            Frames => (ButtonVariant::Chip, Some(Glyph::Photo)),
            FrameLine => (ButtonVariant::Chip, Some(Glyph::FilePath)),
            Zoom(frames::Scale::Fit) => (ButtonVariant::Chip, Some(Glyph::Fit)),
            Zoom(_) => (ButtonVariant::Chip, Some(Glyph::Expand)),
            Quote => (ButtonVariant::Chip, Some(Glyph::Bookmark)),
            Undo | Originals => (ButtonVariant::Chip, Some(Glyph::Restore)),
            Lines => (ButtonVariant::Chip, Some(Glyph::Sliders)),
            Export => (ButtonVariant::Chip, Some(Glyph::FilePath)),
        }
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

    fn header_badge(&self) -> (&'static str, BadgeTone) {
        let a = self.appearance;
        if self.discard {
            return (a.label("未保存", "Unsaved"), BadgeTone::Danger);
        }
        if self.conflict {
            return (a.label("修订冲突", "Conflict"), BadgeTone::Danger);
        }
        match self.page {
            Page::Browse => (a.label("本机笔记", "Local"), BadgeTone::Neutral),
            Page::Originals => (a.label("找回原文", "Recovery"), BadgeTone::Accent),
            Page::Interrupted => (a.label("已留存", "Retained"), BadgeTone::Accent),
            Page::Search => (a.label("搜索", "Search"), BadgeTone::Neutral),
            Page::Picking(_) | Page::Confirm(_) => (a.label("导出 ZIP", "ZIP"), BadgeTone::Accent),
            Page::Issues => (a.label("附件异常", "Omissions"), BadgeTone::Danger),
            Page::Lines(_) => (a.label("按行编辑", "Lines"), BadgeTone::Neutral),
            Page::Links(_) => (a.label("时间链接", "Links"), BadgeTone::Accent),
            Page::Frame => (a.label("已存帧图", "Frames"), BadgeTone::Neutral),
            Page::Undo => (a.label("撤销", "Undo"), BadgeTone::Danger),
            Page::Edit(_) => (a.label("编辑", "Edit"), BadgeTone::Accent),
        }
    }

    fn body(&self, id: &'static str, label: String, body: String, tone: BodyTone) -> AnyElement {
        let t = self.appearance.tokens();
        let text = gpui::SharedString::from(body);
        let base = div()
            .id(&self.document)
            .track_focus(&self.document)
            .role(Role::Document)
            .accessibility_id(id)
            .aria_label(label)
            .aria_value(text.clone())
            .track_scroll(&self.scroll)
            .overflow_y_scroll()
            .h(px(164.))
            .w_full()
            .flex_none()
            .p(px(12.))
            .rounded(t.r_sm)
            .border_1()
            .text_size(t.text_md)
            .line_height(t.text_md * 1.5)
            .focus_visible(move |s| s.border_color(t.accent));
        match tone {
            BodyTone::Standard => base
                .border_color(t.line)
                .bg(t.bg)
                .text_color(t.text)
                .child(text)
                .into_any_element(),
            BodyTone::Quote => base
                .border_color(t.line)
                .bg(t.bg)
                .text_color(t.text)
                .child(
                    div()
                        .w_full()
                        .border_l_2()
                        .border_color(t.accent)
                        .pl(t.sp_2)
                        .child(text),
                )
                .into_any_element(),
            BodyTone::Recovery => base
                .border_color(t.line_strong)
                .bg(t.bg)
                .text_color(t.text)
                .child(text)
                .into_any_element(),
            BodyTone::Danger => base
                .border_color(t.danger)
                .bg(t.danger_tint)
                .font_family(t.font_mono)
                .text_size(t.text_sm)
                .text_color(t.text)
                .child(text)
                .into_any_element(),
        }
    }

    pub(in crate::ui::study) fn render(&self, cx: &Context<Desktop>) -> AnyElement {
        let a = self.appearance;
        let t = a.tokens();
        let title = self.title();
        let (mode_text, mode_tone) = self.header_badge();
        let header = modal_header(
            title,
            None,
            Some(badge(mode_text, mode_tone, t).into_any_element()),
            t,
        );

        let mut body = div()
            .id("notes-body")
            .w_full()
            .flex_1()
            .min_h(px(0.))
            .overflow_y_scroll()
            .p(px(14.))
            .flex()
            .flex_col()
            .gap(t.sp_3);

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
                let (state_badge, state_tone) = match &view.selected {
                    None => (a.label("无法读取", "Unreadable"), BadgeTone::Danger),
                    Some(entry) if !entry.available() => (
                        a.label("已有找回记录", "Already recovered"),
                        BadgeTone::Muted,
                    ),
                    Some(_) => (
                        a.label("原件保留 · 可找回", "Recoverable · intact"),
                        BadgeTone::Accent,
                    ),
                };
                let text = match &view.selected {
                    None => a.label("（无法读取）", "(Unreadable)"),
                    Some(entry) if entry.markdown().is_empty() => a.label("（空白）", "(Empty)"),
                    Some(entry) => entry.markdown(),
                };
                let mut hints = hstack(8.).flex_wrap();
                if view.count > 1 {
                    hints = hints.child(keycap("←/→", t)).child(
                        div()
                            .text_size(t.text_xs)
                            .text_color(t.text_dim)
                            .child(a.label("切换原文", "Switch original")),
                    );
                }
                hints = hints.child(keycap("Esc", t)).child(
                    div()
                        .text_size(t.text_xs)
                        .text_color(t.text_dim)
                        .child(a.label("返回", "Back")),
                );
                body = body.child(
                    panel_card(8., t)
                        .flex_none()
                        .child(
                            hbetween(8.)
                                .w_full()
                                .flex_wrap()
                                .child(
                                    hstack(6.)
                                        .child(icons::accent(Glyph::Restore, IconSize::Sm, t))
                                        .child(section_label(
                                            a.label("未收录原文与旧修订", "Detached original"),
                                            t,
                                        ))
                                        .child(badge(
                                            format!("{} / {}", view.at + 1, view.count),
                                            BadgeTone::Neutral,
                                            t,
                                        )),
                                )
                                .child(badge(state_badge, state_tone, t)),
                        )
                        .child(self.body(
                            "notes-original",
                            label,
                            text.to_owned(),
                            BodyTone::Recovery,
                        ))
                        .child(hints),
                );
            }
        } else if self.page == Page::Issues {
            body = body.child(
                panel_card(8., t)
                    .flex_none()
                    .border_color(t.danger)
                    .child(
                        hbetween(8.)
                            .w_full()
                            .flex_wrap()
                            .child(
                                hstack(6.)
                                    .child(icons::render(Glyph::Info, IconSize::Sm, t.danger, t))
                                    .child(section_label(
                                        a.label("未包含在 ZIP 中的附件清单", "Omitted attachments"),
                                        t,
                                    )),
                            )
                            .child(badge(
                                a.label("原件未修改", "Originals intact"),
                                BadgeTone::Danger,
                                t,
                            )),
                    )
                    .child(self.body(
                        "notes-export-issues",
                        title.into(),
                        self.issues.clone(),
                        BodyTone::Danger,
                    )),
            );
        } else if self.page == Page::Frame
            && let (Some(doc), Some(at), Some(frame)) =
                (&self.history.document, self.frame_at, &self.frame)
            && let Some(reference) = at.current(doc)
        {
            let label = reference.description(a, at.index, doc.frames.len());
            body = match frame {
                frames::Preview::Image(image) => {
                    body.child(image.render(a, label, &self.document, &self.scroll))
                }
                frames::Preview::Missing | frames::Preview::Damaged => {
                    let (tag, reason) = if matches!(frame, frames::Preview::Missing) {
                        (
                            a.label("缺失", "Missing"),
                            a.label("找不到这张帧图。", "This frame is missing."),
                        )
                    } else {
                        (
                            a.label("损坏", "Damaged"),
                            a.label("这张帧图已损坏。", "This frame is damaged."),
                        )
                    };
                    let hint =
                        a.label("回车查看原文行。", "Press Enter to review the source line.");
                    let text = format!("{reason} {hint}\nattachment:{}", reference.digest);
                    let accessible = format!("{label} · {reason}");
                    body.child(
                        panel_card(8., t)
                            .flex_none()
                            .border_color(t.danger)
                            .child(
                                hbetween(8.)
                                    .w_full()
                                    .flex_wrap()
                                    .child(
                                        hstack(6.)
                                            .flex_1()
                                            .min_w(px(0.))
                                            .child(icons::render(
                                                Glyph::Photo,
                                                IconSize::Sm,
                                                t.danger,
                                                t,
                                            ))
                                            .child(
                                                ellipsis_text(label)
                                                    .flex_1()
                                                    .text_size(t.text_sm)
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(t.text),
                                            ),
                                    )
                                    .child(badge(tag, BadgeTone::Danger, t)),
                            )
                            .child(self.body(
                                "notes-frame-issue",
                                accessible,
                                text,
                                BodyTone::Danger,
                            )),
                    )
                }
            };
        } else if self.preview()
            && let Some(excerpt) = &self.excerpt
        {
            body = body.child(
                panel_card(8., t)
                    .flex_none()
                    .child(
                        hbetween(8.)
                            .w_full()
                            .flex_wrap()
                            .child(
                                hstack(6.)
                                    .child(icons::accent(Glyph::Bookmark, IconSize::Sm, t))
                                    .child(section_label(
                                        a.label("所选原文", "Selected excerpt"),
                                        t,
                                    )),
                            )
                            .child(badge(
                                a.label("字面摘录", "Literal quote"),
                                BadgeTone::Muted,
                                t,
                            )),
                    )
                    .child(self.body(
                        "notes-viewer-excerpt",
                        a.label("所选原文", "Selected excerpt").into(),
                        excerpt.clone(),
                        BodyTone::Quote,
                    )),
            );
        } else if self.preview() && self.page == Page::Interrupted {
            let text = self.field.read(cx).draft.text.clone();
            body = body.child(
                panel_card(8., t)
                    .flex_none()
                    .border_color(t.accent)
                    .child(
                        hbetween(8.)
                            .w_full()
                            .child(
                                hstack(6.)
                                    .child(icons::accent(Glyph::Info, IconSize::Sm, t))
                                    .child(section_label(
                                        a.label("本窗口保留的输入", "Retained local input"),
                                        t,
                                    )),
                            )
                            .child(badge(
                                a.label("未自动重发", "Not retried"),
                                BadgeTone::Accent,
                                t,
                            )),
                    )
                    .child(self.body("notes-retained", title.into(), text, BodyTone::Standard)),
            );
        } else if self.preview()
            && let Some(doc) = &self.history.document
        {
            let (category, cat_tone) = if matches!(doc.selection.key, Key::Draft(_)) {
                (a.label("草稿", "Draft"), BadgeTone::Accent)
            } else if doc.copy {
                (a.label("冲突副本", "Conflict copy"), BadgeTone::Danger)
            } else {
                match &doc.target {
                    NoteTarget::General => {
                        (a.label("通用笔记", "General note"), BadgeTone::Neutral)
                    }
                    NoteTarget::Media(key) if self.media.is_some_and(|t| t.media == *key) => (
                        a.label("当前媒体笔记", "Current media note"),
                        BadgeTone::Accent,
                    ),
                    NoteTarget::Media(_) => (a.label("媒体笔记", "Media note"), BadgeTone::Neutral),
                    NoteTarget::Unmatched(_) => (
                        a.label("未关联媒体的旧笔记", "Unmatched imported note"),
                        BadgeTone::Muted,
                    ),
                }
            };
            let mut label = format!(
                "{category}  {} / {} · {} {}",
                self.history.at + 1,
                self.history.rows.len(),
                a.label("修订", "Revision"),
                doc.selection.revision
            );
            let mut trailing_chips = hstack(6.).flex_wrap();
            let raw = match self.page {
                Page::Undo => {
                    trailing_chips = trailing_chips.child(badge(
                        a.label("将撤销此段", "To be undone"),
                        BadgeTone::Danger,
                        t,
                    ));
                    self.history
                        .undo
                        .as_ref()
                        .and_then(|u| u.added(doc))
                        .unwrap_or_default()
                }
                Page::Links(i) | Page::Edit(Edit::Quote(super::Citation { index: i, .. })) => {
                    if let Some((row, link)) = doc.links.get(i) {
                        let stamp = source::stamp(link.position_ms);
                        let ok = self.link_available(i);
                        label.push_str(&format!(
                            " · {} {} / {} · {} · {} {}",
                            a.label("时间链接", "Time link"),
                            i + 1,
                            doc.links.len(),
                            stamp,
                            a.label("行", "Line"),
                            row + 1,
                        ));
                        trailing_chips = trailing_chips
                            .child(badge(
                                stamp,
                                if ok {
                                    BadgeTone::Accent
                                } else {
                                    BadgeTone::Muted
                                },
                                t,
                            ))
                            .child(badge(
                                format!("{} / {}", i + 1, doc.links.len()),
                                BadgeTone::Neutral,
                                t,
                            ))
                            .child(badge(
                                format!("{} {}", a.label("行", "L"), row + 1),
                                BadgeTone::Muted,
                                t,
                            ));
                        lines::get(doc.body(), *row).unwrap_or_default()
                    } else {
                        doc.body()
                    }
                }
                Page::Lines(i) | Page::Edit(Edit::Line(_, i)) => {
                    let count = lines::count(doc.body());
                    label.push_str(&format!(
                        " · {} {} / {}",
                        a.label("行", "Line"),
                        i + 1,
                        count
                    ));
                    trailing_chips = trailing_chips.child(badge(
                        format!("{} {} / {}", a.label("行", "Line"), i + 1, count),
                        BadgeTone::Accent,
                        t,
                    ));
                    lines::get(doc.body(), i).unwrap_or_default()
                }
                _ => {
                    if !doc.links.is_empty() {
                        trailing_chips = trailing_chips.child(badge(
                            format!("{} {}", doc.links.len(), a.label("时间链接", "links")),
                            BadgeTone::Neutral,
                            t,
                        ));
                    }
                    if !doc.frames.is_empty() {
                        trailing_chips = trailing_chips.child(badge(
                            format!("{} {}", doc.frames.len(), a.label("帧图", "frames")),
                            BadgeTone::Neutral,
                            t,
                        ));
                    }
                    doc.body()
                }
            };
            let text = if raw.is_empty() {
                a.label("（空白）", "(Empty)")
            } else {
                raw
            };
            let doc_tone = match self.page {
                Page::Undo => BodyTone::Danger,
                Page::Links(_) | Page::Edit(Edit::Quote(_)) => BodyTone::Quote,
                _ => BodyTone::Standard,
            };
            let mut card_wrap = panel_card(8., t)
                .flex_none()
                .child(
                    hbetween(8.)
                        .w_full()
                        .flex_wrap()
                        .child(
                            hstack(6.)
                                .flex_wrap()
                                .child(badge(category, cat_tone, t))
                                .child(badge(
                                    format!(
                                        "{} / {}",
                                        self.history.at + 1,
                                        self.history.rows.len()
                                    ),
                                    BadgeTone::Neutral,
                                    t,
                                ))
                                .child(badge(
                                    format!(
                                        "{} {}",
                                        a.label("修订", "Rev"),
                                        doc.selection.revision
                                    ),
                                    BadgeTone::Muted,
                                    t,
                                )),
                        )
                        .child(trailing_chips),
                )
                .child(self.body("notes-document", label, text.to_owned(), doc_tone));

            if let Page::Links(index) = self.page {
                let available = self.link_available(index);
                let note = if !available {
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
                };
                card_wrap = card_wrap.child(
                    hstack(8.)
                        .w_full()
                        .px(px(10.))
                        .py(px(6.))
                        .rounded(t.r_sm)
                        .bg(if available { t.accent_tint } else { t.bg })
                        .border_1()
                        .border_color(if available { t.accent } else { t.line })
                        .child(icons::render(
                            Glyph::Link,
                            IconSize::Sm,
                            if available { t.accent } else { t.text_dim },
                            t,
                        ))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .text_size(t.text_xs)
                                .text_color(if available { t.text } else { t.text_muted })
                                .child(note),
                        ),
                );
            }
            body = body.child(card_wrap);
        }

        if self.history.unavailable != 0 && self.page == Page::Browse {
            let n = self.history.unavailable;
            body = body.child(
                inset_card(4., t).flex_none().child(
                    hstack(8.)
                        .child(icons::muted(Glyph::Info, IconSize::Sm, t))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .text_size(t.text_xs)
                                .text_color(t.text_muted)
                                .child(if a.english() {
                                    format!(
                                        "{n} unreadable or unlinked entries. Originals are untouched."
                                    )
                                } else {
                                    format!("{n} 份记录暂时无法读取或关联，已保留原件。")
                                }),
                        ),
                ),
            );
        }
        if self.field() {
            body = body.child(self.field.clone());
        } else if self.discard {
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
                            .child(a.label("未保存的文字", "Unsaved text")),
                    )
                    .child(
                        div()
                            .text_size(t.text_md)
                            .text_color(t.text)
                            .child(self.field.read(cx).draft.text.clone()),
                    ),
            );
        }
        if let Some(output) = &self.destination {
            let path_text = output.path.display().to_string();
            body = body.child(
                inset_card(6., t)
                    .flex_none()
                    .border_color(t.accent)
                    .child(
                        hbetween(8.)
                            .w_full()
                            .child(
                                hstack(6.)
                                    .child(icons::accent(Glyph::FilePath, IconSize::Sm, t))
                                    .child(section_label(
                                        a.label("导出目标", "Export destination"),
                                        t,
                                    )),
                            )
                            .child(badge("ZIP", BadgeTone::Accent, t)),
                    )
                    .child(
                        div()
                            .id("notes-destination")
                            .role(Role::Document)
                            .accessibility_id("notes-destination")
                            .aria_label(a.label("导出目标", "Export destination"))
                            .aria_value(path_text.clone())
                            .font_family(t.font_mono)
                            .text_size(t.text_sm)
                            .text_color(t.text)
                            .child(path_text),
                    ),
            );
        }

        let status_strip = (!self.status.is_empty()).then(|| {
            let dot_color = if self.conflict || self.discard || self.page == Page::Issues {
                t.danger
            } else if matches!(self.page, Page::Confirm(_) | Page::Originals) {
                t.accent
            } else {
                t.text_dim
            };
            div()
                .id("notes-status")
                .role(Role::Status)
                .accessibility_id("notes-status")
                .aria_label(self.status.clone())
                .w_full()
                .flex_none()
                .px(px(14.))
                .py(px(7.))
                .bg(t.bg)
                .border_t_1()
                .border_color(t.line)
                .flex()
                .items_center()
                .gap(t.sp_2)
                .child(div().flex_none().size(px(6.)).bg(dot_color))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .text_size(t.text_xs)
                        .text_color(t.text_muted)
                        .child(self.status.clone()),
                )
        });

        let mut footer = modal_footer(t).justify_start();
        for (action, focus) in &self.controls {
            let origin = focus.clone();
            let (id, mut label) = action.label(a);
            if *action == Action::Frames && self.page == Page::Issues {
                label = a.label("定位首个未导出项", "Locate first omission");
            }
            let (variant, glyph) = action.presentation(self.conflict);
            let icon_color = match variant {
                ButtonVariant::Primary => t.on_accent,
                ButtonVariant::Danger => t.danger,
                _ => t.text_dim,
            };
            let danger = variant == ButtonVariant::Danger;
            let btn = style_button(
                command_button(id, label, focus, cx, move |view, window, cx| {
                    view.notes_action(&origin, window, cx)
                }),
                ButtonStyle::new(variant, ButtonSize::Sm),
                t,
            )
            .when(danger, |b| b.group("notes-danger"))
            .when_some(glyph, |b, g| {
                b.child(
                    icons::render(g, IconSize::Sm, icon_color, t).when(danger, |s| {
                        s.group_hover("notes-danger", move |st| st.text_color(t.bg))
                    }),
                )
            })
            .child(label);
            footer = footer.child(btn);
        }

        let card = div()
            .id(&self.dialog)
            .role(Role::Dialog)
            .a11y_synthetic_children(|tree| tree.parent_node().set_modal())
            .accessibility_id("notes-dialog")
            .aria_label(title)
            .w(px((640. * t.ui_scale).min(780.)))
            .max_w(relative(0.94))
            .max_h(relative(0.92))
            .flex()
            .flex_col()
            .rounded(t.r_lg)
            .bg(t.surface)
            .border_1()
            .border_color(
                if self.conflict || self.discard || self.page == Page::Issues {
                    t.danger
                } else if matches!(self.page, Page::Confirm(_) | Page::Undo) {
                    t.accent
                } else {
                    t.line_strong
                },
            )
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

        modal_backdrop("notes-backdrop", px(0.), t)
            .child(card)
            .into_any_element()
    }
}
