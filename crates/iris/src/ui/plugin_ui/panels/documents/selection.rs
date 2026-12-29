use super::*;
use crate::ui::kit::text_buffer::markdown::{Align, Crop, Format, image_bytes, read_jpeg};

#[derive(Clone)]
pub(super) struct SelectionTarget {
    version: (u64, u64),
    range: Range<usize>,
}

impl SelectionTarget {
    fn matches(&self, field: &TextInputState) -> bool {
        field.selected_range == self.range
            && field.marked_range.is_none()
            && field.area.as_ref().is_some_and(|a| {
                a.markdown && !a.source_mode && !a.read_only && a.version() == self.version
            })
    }
}

#[derive(Clone, Copy)]
enum Action {
    Format(Format),
    Resize(u8),
    More,
    Reset,
    Crop,
    Apply,
    Cancel,
    Full,
    Caption,
    Image,
    Path,
    Reveal,
    Replay,
    Copy,
    Delete,
}

fn target(field: &TextInputState) -> Option<SelectionTarget> {
    let target = SelectionTarget {
        version: field.area.as_ref()?.version(),
        range: field.selected_range.clone(),
    };
    (!target.range.is_empty() && target.matches(field)).then_some(target)
}

pub(super) fn image_menu(
    model: &Entity<WindowShell>,
    d: &Document,
    field: &TextInputState,
    cx: &App,
) -> Option<AnyElement> {
    let frame = field.selected_frame()?;
    let target = target(field)?;
    let t = ThemeTokens::of(cx);
    let loc = model.read(cx).ui_locale();
    let id = d.info.id;
    let mut menu = vstack(1.).w_full().flex_none().p(px(4.));
    let replay = field.area.as_ref()?.time_links && field.timestamp_at(frame.offset).is_some();
    for (key, label, icon, action) in [
        (
            "replay",
            loc.pick("回到截图的时间", "Go to frame time"),
            Icon::Play,
            Action::Replay,
        ),
        (
            "image",
            loc.pick("复制图片", "Copy image"),
            Icon::CopyImage,
            Action::Image,
        ),
        (
            "copy",
            loc.pick("复制引用", "Copy reference"),
            Icon::Link,
            Action::Copy,
        ),
        (
            "reveal",
            loc.pick("在文件管理器中显示", "Show in file manager"),
            Icon::FolderOpen,
            Action::Reveal,
        ),
        (
            "path",
            loc.pick("复制路径", "Copy path"),
            Icon::FilePath,
            Action::Path,
        ),
        (
            "reset",
            loc.pick("恢复原图", "Reset image"),
            Icon::Refresh,
            Action::Reset,
        ),
        (
            "remove",
            loc.pick("删除图片", "Delete image"),
            Icon::DeleteImage,
            Action::Delete,
        ),
    ] {
        if matches!(action, Action::Replay) && !replay {
            continue;
        }
        let color = if matches!(action, Action::Delete) {
            t.danger
        } else {
            t.text_muted
        };
        let button = Button::ghost(format!("image-{}-{key}", id.0), t)
            .w_full()
            .justify_start()
            .h(px(30.))
            .gap(px(8.))
            .px(px(8.))
            .text_color(color)
            .child(icon_px(icon, px(15.), color))
            .child(label);
        let button = note_control!(d, format!("image-{key}"), button);
        menu = menu.child(bind(model, button, id, target.clone(), action));
    }
    Some(menu.into_any_element())
}

pub(super) fn toolbar(
    model: &Entity<WindowShell>,
    d: &Document,
    window: &Window,
    cx: &App,
) -> Option<AnyElement> {
    let shell = model.read(cx);
    let ti = &shell.text_inputs;
    if d.caption_target.is_some()
        || ti.active_form_key() != Some(&d.key)
        || ti.is_dragging()
        || !ti.form_focus.is_focused(window)
        || d.searching(shell)
    {
        return None;
    }
    let input = ti.form_fields.get(&d.key)?;
    let area = input.area.as_ref()?;
    let target = target(input)?;
    let frame = input.selected_frame();
    let t = ThemeTokens::of(cx);
    let session = d.info.id;
    let loc = shell.ui_locale();
    let mut items = vec![];
    if let Some(frame) = frame {
        if area.crop.is_some_and(|(offset, _)| offset == frame.offset) {
            items.extend([
                (
                    loc.pick("取消", "Cancel"),
                    loc.pick("取消裁剪", "Cancel crop"),
                    Action::Cancel,
                ),
                (
                    loc.pick("恢复完整画面", "Full image"),
                    loc.pick("恢复完整画面", "Full image"),
                    Action::Full,
                ),
                (
                    loc.pick("完成", "Done"),
                    loc.pick("完成裁剪", "Apply crop"),
                    Action::Apply,
                ),
            ]);
        } else {
            items.extend([
                (
                    loc.pick("半宽", "Half"),
                    loc.pick("半宽", "Half width"),
                    Action::Resize(50),
                ),
                (
                    loc.pick("全宽", "Full"),
                    loc.pick("全宽", "Full width"),
                    Action::Resize(100),
                ),
                (
                    loc.pick("图注", "Caption"),
                    loc.pick("图注", "Caption"),
                    Action::Caption,
                ),
                (
                    loc.pick("裁剪", "Crop"),
                    loc.pick("裁剪", "Crop"),
                    Action::Crop,
                ),
                (
                    "…",
                    loc.pick("图片的更多操作", "More image actions"),
                    Action::More,
                ),
            ]);
        }
    } else {
        use Format::*;
        for (label, hint, format) in [
            ("B", loc.pick("粗体", "Bold"), Bold),
            ("I", loc.pick("斜体", "Italic"), Italic),
            ("S", loc.pick("删除线", "Strikethrough"), Strike),
            ("</>", loc.pick("行内代码", "Inline code"), Code),
            ("H", loc.pick("标题", "Heading"), Heading),
            ("❝", loc.pick("引用", "Quote"), Quote),
            ("✓", loc.pick("待办", "Task"), Task),
            ("", loc.pick("链接", "Link"), Link),
        ] {
            items.push((label, hint, Action::Format(format)));
        }
    }
    let mut row = hstack(0.)
        .relative()
        .w_full()
        .flex_none()
        .flex_wrap()
        .py(px(4.))
        .border_t_1()
        .border_color(t.line)
        .justify_between()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());
    for (i, (label, hint, action)) in items.into_iter().enumerate() {
        let on = match action {
            Action::Resize(scale) => frame.is_some_and(|f| f.picture.percent == scale),
            Action::More => d.menu == Some(Menu::Image),
            _ => false,
        };
        let glyph = match action {
            Action::Format(Format::Link) => Some(Icon::Link),
            Action::More => Some(Icon::More),
            _ => None,
        };
        let button = Button::ghost(format!("sel-{}-{i}", session.0), t)
            .min_w(px(24.))
            .h(t.control_h_sm)
            .px(px(4.))
            .text_size(t.text_sm)
            .when(frame.is_none(), |v| v.flex_1())
            .text_color(t.text)
            .selected(on)
            .tooltip(tip(hint, None))
            .when(matches!(action, Action::Format(Format::Bold)), |v| {
                v.font_weight(gpui::FontWeight::BOLD)
            })
            .when(matches!(action, Action::Format(Format::Italic)), |v| {
                v.italic()
            })
            .when(matches!(action, Action::Format(Format::Strike)), |v| {
                v.line_through()
            })
            .when_some(glyph, |v, g| v.child(icon_px(g, px(15.), t.text_muted)))
            .when(glyph.is_none(), |v| v.child(label));
        #[cfg(any(debug_assertions, feature = "devtools"))]
        let button = d.measure(
            match action {
                Action::Resize(50) => "half".into(),
                Action::Resize(_) => "full".into(),
                Action::More => "image-more".into(),
                Action::Caption => "caption".into(),
                Action::Crop => "crop".into(),
                Action::Cancel => "crop-cancel".into(),
                Action::Full => "crop-full".into(),
                Action::Apply => "crop-apply".into(),
                _ => format!("text-{i}"),
            },
            button,
        );
        row = row.child(bind(model, button, session, target.clone(), action));
    }
    Some(row.into_any_element())
}

fn bind(
    model: &Entity<WindowShell>,
    button: Button,
    session: Id,
    target: SelectionTarget,
    action: Action,
) -> AnyElement {
    button
        .stop_mouse_down(MouseButton::Left)
        .on_click(model_listener(model, move |s, _, w, cx| {
            let loc = s.ui_locale();
            let Some(doc) = s.panels.docs.get_mut(&session) else {
                return;
            };
            let key = doc.key.clone();
            let Some(field) = s.text_inputs.form_fields.get_mut(&key) else {
                return;
            };
            if doc.orphan
                || doc.preview.show
                || doc.tab() != reading::Tab::Body
                || !target.matches(field)
            {
                return;
            }
            if doc.menu.take().is_some() {
                cx.notify();
            }
            match action {
                Action::More => {
                    doc.menu = Some(Menu::Image);
                    s.notify_ui(cx);
                    return;
                }
                Action::Format(fmt) => field.format_markdown(fmt),
                Action::Resize(n) => {
                    field.edit_frame(|f| {
                        f.picture.percent = n;
                        f.picture.align = if n == 50 { Align::Left } else { Align::Center };
                    });
                }
                Action::Reset => {
                    field.edit_frame(|f| f.picture = Default::default());
                }
                Action::Cancel | Action::Apply => {
                    if field.finish_crop(matches!(action, Action::Apply)) != Some(true) {
                        s.notify_ui(cx);
                        return;
                    }
                }
                Action::Crop | Action::Full => {
                    let Some(frame) = field.selected_frame() else {
                        return;
                    };
                    let crop = if matches!(action, Action::Full) {
                        Crop::default()
                    } else {
                        frame.picture.crop
                    };
                    field.area.as_mut().unwrap().crop = Some((frame.offset, crop));
                    s.notify_ui(cx);
                    return;
                }
                Action::Caption => {
                    let Some(frame) = field.selected_frame() else {
                        return;
                    };
                    let mut input = TextInputState::with_text(frame.caption.clone());
                    input.select_all();
                    let y = field
                        .area
                        .as_ref()
                        .and_then(|a| a.scroll.anchor.get())
                        .map(|a| a.bottom.clamp(0., (a.height - 36.).max(0.)))
                        .unwrap_or_default();
                    doc.caption_target = Some((target.clone(), y));
                    let caption = doc.caption_key();
                    s.text_inputs.form_fields.insert(caption.clone(), input);
                    s.focus_form_field(caption, None, false, w, cx);
                    s.notify_ui(cx);
                    return;
                }
                Action::Path | Action::Reveal | Action::Image => {
                    let Some(frame) = field.selected_frame() else {
                        return;
                    };
                    let Some(dir) = field.area.as_ref().and_then(|a| a.attachments.as_ref()) else {
                        return;
                    };
                    let path = dir.join(format!("{}.jpg", frame.digest));
                    let Some(bytes) = read_jpeg(&path, &frame.digest) else {
                        s.show_error_toast(
                            loc.pick("找不到原图", "Original image unavailable"),
                            cx,
                        );
                        return;
                    };
                    match action {
                        Action::Path => cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                            path.to_string_lossy().into_owned(),
                        )),
                        Action::Reveal => cx.reveal_path(&path),
                        _ => {
                            if let Some(image) = image_bytes(bytes, frame.picture.crop) {
                                cx.write_to_clipboard(gpui::ClipboardItem::new_image(&image));
                            } else {
                                s.show_error_toast(
                                    loc.pick("没复制成功", "Couldn’t copy image"),
                                    cx,
                                )
                            }
                        }
                    }
                    return;
                }
                Action::Replay => {
                    if let Some(frame) = field.selected_frame()
                        && let Some((ms, media)) = field.timestamp_at(frame.offset)
                    {
                        s.note_seek(session, ms, media.as_deref(), cx);
                    }
                    return;
                }
                Action::Copy => {
                    if let Some(text) = field.clipboard_text(false) {
                        cx.write_to_clipboard(gpui::ClipboardItem::new_string(text.to_owned()));
                    }
                    return;
                }
                Action::Delete => field.backspace(),
            }
            s.focus_form_field(key, None, false, w, cx);
            w.notify_text_input_changed(&s.text_inputs.form_focus);
            s.document_edited(cx);
            s.notify_ui(cx);
        }))
}

impl Document {
    pub(super) fn caption_key(&self) -> String {
        format!("{}:caption", self.key)
    }
}
impl WindowShell {
    pub(in crate::ui) fn finish_caption(
        &mut self,
        save: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(key) = self.text_inputs.active_form_key().map(str::to_owned) else {
            return false;
        };
        let Some((&id, _)) = self
            .panels
            .docs
            .iter()
            .find(|(_, d)| d.caption_target.is_some() && d.caption_key() == key)
        else {
            return false;
        };
        self.finish_caption_for(id, save, Some(w), cx);
        true
    }

    // Focus may already have moved away from the caption when the user
    // clicks Done, switches notes or closes the panel.
    pub(super) fn finish_caption_for(
        &mut self,
        id: Id,
        save: bool,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(d) = self.panels.docs.get_mut(&id) else {
            return false;
        };
        if d.caption_target.is_none() {
            return true;
        }
        let editor = d.key.clone();
        let key = d.caption_key();
        if save {
            let Some(caption) = self.text_inputs.form_fields.get(&key) else {
                return false;
            };
            if caption.marked_range.is_some() {
                self.show_error_toast(
                    self.ui_locale()
                        .pick("请先结束图注组字", "Finish composing the caption first"),
                    cx,
                );
                return false;
            }
            let value = caption.text().trim().to_string();
            if value.contains(['\r', '\n']) || value.chars().count() > 256 || value == "视频帧" {
                self.show_error_toast(
                    self.ui_locale().pick(
                        "请输入 256 字以内的单行图注，清空可移除",
                        "Use a single line up to 256 characters, or clear the caption",
                    ),
                    cx,
                );
                return false;
            }
            let saved = self
                .text_inputs
                .form_fields
                .get_mut(&editor)
                .is_some_and(|input| {
                    d.caption_target
                        .as_ref()
                        .is_some_and(|(target, _)| target.matches(input))
                        && input.edit_frame(|f| f.caption = value)
                });
            if !saved {
                self.show_error_toast(
                    self.ui_locale().pick(
                        "选区已变更或图注超过容量",
                        "Selection changed or caption too long",
                    ),
                    cx,
                );
                return false;
            }
        }
        d.caption_target = None;
        self.text_inputs.form_fields.remove(&key);
        if self.text_inputs.active_form_key() == Some(&key) {
            self.text_inputs.clear_active_form();
        }
        if let Some(w) = window {
            self.focus_form_field(editor, None, false, w, cx);
            w.notify_text_input_changed(&self.text_inputs.form_focus);
        }
        if save {
            self.update_limits();
            self.schedule_change(id, cx);
        }
        self.notify_ui(cx);
        true
    }
}
pub(super) fn caption_bar(
    model: &Entity<WindowShell>,
    d: &Document,
    w: &Window,
    cx: &App,
) -> AnyElement {
    use crate::ui::kit::text_field::{TextFieldSpec, render_text_field};
    let t = ThemeTokens::of(cx);
    let loc = model.read(cx).ui_locale();
    let id = d.info.id;
    let spec = TextFieldSpec::form(
        d.caption_key(),
        None,
        loc.pick("输入图注", "Caption"),
        false,
        Some(std::rc::Rc::new(|s, w, cx| {
            s.finish_caption(true, w, cx);
        })),
    );
    let mut row = hstack(3.)
        .absolute()
        .top(px(d.caption_target.as_ref().map_or(0., |(_, y)| *y)))
        .left(px(5.))
        .right(px(5.))
        .bg(t.panel)
        .p(px(3.))
        .shadow_md()
        .occlude()
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(render_text_field(model, spec, Some(w), cx)),
        );
    for (save, label) in [
        (true, loc.pick("完成", "Done")),
        (false, loc.pick("取消", "Cancel")),
    ] {
        row = row.child(
            tool(format!("caption-{}-{save}", d.info.id.0), label, false, t).on_click(
                model_listener(model, move |s, _, w, cx| {
                    s.finish_caption_for(id, save, Some(w), cx);
                }),
            ),
        );
    }
    row.into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn caption_target_rejects_another_frame_or_revision() {
        let image = format!("![视频帧](attachment:{})", "a".repeat(64));
        let mut field = TextInputState::document(format!("{image}\n{image}"), false, 4096);
        field.area.as_mut().unwrap().markdown = true;
        field.selected_range = 0..image.len();
        let target = SelectionTarget {
            version: field.area.as_ref().unwrap().version(),
            range: field.selected_range.clone(),
        };
        assert!(target.matches(&field));
        let mut other = TextInputState::document(field.text().to_owned(), false, 4096);
        other.area.as_mut().unwrap().markdown = true;
        other.selected_range = target.range.clone();
        assert!(!target.matches(&other));
        field.selected_range = image.len() + 1..field.text().len();
        assert!(field.selected_frame().is_some());
        assert!(!target.matches(&field));
        field.selected_range = target.range.clone();
        assert!(field.edit_frame(|f| f.caption = "新图注".into()));
        assert_eq!(field.selected_range, target.range);
        assert!(!target.matches(&field));
    }

    #[test]
    fn selection_actions_ignore_preedit_and_source_mode() {
        let mut field = TextInputState::document("text".into(), false, 64);
        field.area.as_mut().unwrap().markdown = true;
        assert!(target(&field).is_none());
        field.select_all();
        let original = target(&field).unwrap();
        field.area.as_mut().unwrap().source_mode = true;
        assert!(target(&field).is_none());
        field.area.as_mut().unwrap().source_mode = false;
        field.replace_and_mark_utf16(None, "pin", None);
        assert!(!original.matches(&field));
    }
}
