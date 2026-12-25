use super::*;
use crate::ui::kit::text_buffer::{
    SelectionAnchor,
    markdown::{Align, Crop, Format, image_bytes, read_jpeg},
};

#[derive(Clone)]
pub(super) struct SelectionTarget {
    revision: u64,
    range: Range<usize>,
}

impl SelectionTarget {
    fn matches(&self, field: &TextInputState) -> bool {
        field.selected_range == self.range
            && field.marked_range.is_none()
            && field
                .area
                .as_ref()
                .is_some_and(|a| a.revision == self.revision)
    }
}

#[derive(Clone, Copy)]
enum Action {
    Format(Format),
    Resize(u8),
    Align(Align),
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

fn placement(anchor: SelectionAnchor, count: usize, cell: f32, height: f32) -> (f32, f32, f32) {
    let width = (count as f32 * cell + 8.).min(anchor.width);
    let left = (anchor.center - width / 2.).clamp(0., (anchor.width - width).max(0.));
    let top = if anchor.top >= height + 6. {
        anchor.top - height - 6.
    } else if anchor.bottom + 6. + height <= anchor.height {
        anchor.bottom + 6.
    } else {
        (anchor.height - height).max(0.)
    };
    (left, top, width)
}

pub(super) fn toolbar(
    model: &Entity<WindowShell>,
    d: &Document,
    window: &Window,
    cx: &App,
) -> Option<AnyElement> {
    let shell = model.read(cx);
    let ti = &shell.text_inputs;
    if ti.active_form_key.as_ref() == Some(&d.caption_key()) {
        return Some(caption_bar(model, d, window, cx));
    }
    if ti.active_form_key.as_ref() != Some(&d.key)
        || ti.is_dragging()
        || !ti.form_focus.is_focused(window)
        || d.searching(shell)
        || d.view_options
    {
        return None;
    }
    let input = ti.form_fields.get(&d.key)?;
    let area = input.area.as_ref()?;
    if area.source_mode
        || area.read_only
        || input.marked_range.is_some()
        || input.selected_range.is_empty()
    {
        return None;
    }
    let anchor = area.scroll.anchor.get()?;
    let t = ThemeTokens::of(cx);
    let session = d.info.id;
    let frame = input.selected_frame();
    let mut items = vec![];
    if let Some(frame) = frame {
        if area.crop.is_some_and(|(offset, _)| offset == frame.offset) {
            items.extend([
                ("保存", "保存裁剪 · Enter", Action::Apply),
                ("全图", "恢复完整取景", Action::Full),
                ("取消", "取消裁剪 · Esc", Action::Cancel),
            ]);
        } else {
            if area.time_links && input.timestamp_at(frame.offset).is_some() {
                items.push(("回看", "回到截图时间", Action::Replay));
            }
            for (label, scale) in [("25%", 25), ("50%", 50), ("75%", 75), ("100%", 100)] {
                items.push((label, label, Action::Resize(scale)));
            }
            items.push(("复制", "复制图片", Action::Image));
            items.push(("引用", "复制 Markdown 引用", Action::Copy));
            items.push(("删除", "删除图片", Action::Delete));
            items.extend([
                ("裁剪", "裁剪图片", Action::Crop),
                ("重置", "重置大小、裁剪与对齐", Action::Reset),
                ("图注", "编辑图片描述", Action::Caption),
                ("左", "左对齐", Action::Align(Align::Left)),
                ("中", "居中对齐", Action::Align(Align::Center)),
                ("右", "右对齐", Action::Align(Align::Right)),
                ("路径", "复制原图路径", Action::Path),
                ("目录", "在文件管理器中显示原图", Action::Reveal),
            ]);
        }
    } else {
        use Format::*;
        for (label, hint, format) in [
            ("B", "粗体", Bold),
            ("I", "斜体", Italic),
            ("S", "删除线", Strike),
            ("<>", "行内代码", Code),
            ("链接", "链接", Link),
            ("H2", "标题", Heading),
            ("❝", "引用", Quote),
            ("☐", "待办", Task),
        ] {
            items.push((label, hint, Action::Format(format)));
        }
    }
    let cell = if frame.is_some() { 36. } else { 32. };
    let cols = (((anchor.width - 8.) / cell).floor() as usize)
        .max(1)
        .min(items.len());
    let h = items.len().div_ceil(cols) as f32 * f32::from(t.control_h_sm) + 8.;
    let (x, y, width) = placement(anchor, cols, cell, h);
    let mut row = hstack(0.)
        .absolute()
        .left(px(x + 8.))
        .top(px(y + 6.))
        .w(px(width))
        .p(px(3.))
        .flex_wrap()
        .rounded(px(8.))
        .bg(t.panel)
        .border_1()
        .border_color(t.line_strong)
        .shadow_md()
        .occlude()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());
    for (i, (label, hint, action)) in items.into_iter().enumerate() {
        let selected = frame.is_some_and(|f| match action {
            Action::Resize(n) => f.picture.percent == n,
            Action::Align(a) => f.picture.align == a,
            _ => false,
        });
        let target = SelectionTarget {
            revision: area.revision,
            range: input.selected_range.clone(),
        };
        let glyph = match action {
            Action::Align(Align::Left) => Some(Icon::AlignLeft),
            Action::Align(Align::Center) => Some(Icon::AlignCenter),
            Action::Align(Align::Right) => Some(Icon::AlignRight),
            Action::Replay => Some(Icon::Play),
            Action::Crop => Some(Icon::Crop),
            Action::Caption => Some(Icon::Subtitles),
            Action::Reset => Some(Icon::Refresh),
            Action::Copy => Some(Icon::Link),
            Action::Image => Some(Icon::CopyImage),
            Action::Path => Some(Icon::FilePath),
            Action::Reveal => Some(Icon::FolderOpen),
            Action::Delete => Some(Icon::DeleteImage),
            _ => None,
        };
        let button = Button::ghost(format!("sel-{}-{i}", session.0), t)
            .w(px(cell))
            .min_w_0()
            .h(t.control_h_sm)
            .text_size(t.text_sm)
            .text_color(t.text)
            .rounded(px(5.))
            .selected(selected)
            .tooltip(tip(hint, None))
            .when(matches!(action, Action::Format(Format::Bold)), |b| {
                b.font_weight(gpui::FontWeight::BOLD)
            })
            .when(matches!(action, Action::Format(Format::Italic)), |b| {
                b.italic()
            })
            .when(matches!(action, Action::Format(Format::Strike)), |b| {
                b.line_through()
            })
            .when_some(glyph, |b, g| {
                b.child(icon_px(
                    g,
                    px(15.),
                    if selected { t.accent } else { t.text_muted },
                ))
            })
            .when(glyph.is_none(), |b| b.child(label));
        row = row.child(button.on_click(model_listener(model, move |s, _, w, cx| {
            let Some(doc) = s.panels.docs.get_mut(&session) else {
                return;
            };
            let key = doc.key.clone();
            let Some(field) = s.text_inputs.form_fields.get_mut(&key) else {
                return;
            };
            if !target.matches(field) {
                return;
            }
            match action {
                Action::Format(fmt) => field.format_markdown(fmt),
                Action::Resize(n) => {
                    field.edit_frame(|f| f.picture.percent = n);
                }
                Action::Align(side) => {
                    field.edit_frame(|f| f.picture.align = side);
                }
                Action::Reset => {
                    field.edit_frame(|f| f.picture = Default::default());
                }
                Action::Crop | Action::Full | Action::Cancel | Action::Apply => {
                    let Some(frame) = field.selected_frame() else {
                        return;
                    };
                    let offset = frame.offset;
                    let current = frame.picture.crop;
                    let a = field.area.as_mut().unwrap();
                    match action {
                        Action::Apply => {
                            if let Some((at, crop)) = a.crop.take()
                                && offset == at
                            {
                                field.edit_frame(|f| f.picture.crop = crop);
                            }
                        }
                        Action::Cancel => a.crop = None,
                        Action::Full => a.crop = Some((offset, Crop::default())),
                        _ => a.crop = Some((offset, current)),
                    }
                    if !matches!(action, Action::Apply) {
                        s.notify_ui(cx);
                        return;
                    }
                }
                Action::Caption => {
                    let Some(frame) = field.selected_frame() else {
                        return;
                    };
                    let mut input = TextInputState::with_text(frame.caption.clone());
                    input.select_all();
                    doc.caption_target = Some(target.clone());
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
                        s.show_error_toast("原图不可用", cx);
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
                                s.show_error_toast("无法复制图片", cx)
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
        })));
    }
    #[cfg(any(debug_assertions, feature = "devtools"))]
    {
        let probe = d.toolbar.clone();
        let live_anchor = area.scroll.anchor.clone();
        row = row.child(
            gpui::canvas(
                move |b, _, _| {
                    // Only publish bounds if the document paint in this frame
                    // did not move the anchor out from under this toolbar.
                    if live_anchor.get() == Some(anchor) {
                        probe.set([
                            b.origin.x.into(),
                            b.origin.y.into(),
                            b.size.width.into(),
                            b.size.height.into(),
                        ]);
                    }
                },
                |_, _, _, _| {},
            )
            .absolute()
            .inset_0()
            .size_full(),
        );
    }
    Some(row.into_any_element())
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
        let Some(key) = self.text_inputs.active_form_key.clone() else {
            return false;
        };
        let Some(d) = self
            .panels
            .docs
            .values_mut()
            .find(|d| d.caption_key() == key)
        else {
            return false;
        };
        let editor = d.key.clone();
        if save {
            let Some(caption) = self.text_inputs.form_fields.get(&key) else {
                return false;
            };
            if caption.marked_range.is_some() {
                return true;
            }
            let value = caption.text().trim().to_string();
            if value.contains(['\r', '\n']) || value.chars().count() > 256 || value == "视频帧" {
                self.show_error_toast("请输入 256 字以内的单行图注，清空可移除", cx);
                return true;
            }
            let saved = self
                .text_inputs
                .form_fields
                .get_mut(&editor)
                .is_some_and(|input| {
                    d.caption_target
                        .as_ref()
                        .is_some_and(|target| target.matches(input))
                        && input.edit_frame(|f| f.caption = value)
                });
            if !saved {
                self.show_error_toast("选区已变更或图注超过容量", cx);
                return true;
            }
        }
        d.caption_target = None;
        self.text_inputs.form_fields.remove(&key);
        self.focus_form_field(editor, None, false, w, cx);
        w.notify_text_input_changed(&self.text_inputs.form_focus);
        if save {
            self.document_edited(cx);
        }
        self.notify_ui(cx);
        true
    }
}
fn caption_bar(model: &Entity<WindowShell>, d: &Document, w: &Window, cx: &App) -> AnyElement {
    use crate::ui::kit::text_field::{TextFieldSpec, render_text_field};
    let t = ThemeTokens::of(cx);
    let spec = TextFieldSpec::form(
        d.caption_key(),
        None,
        "输入图注",
        false,
        Some(std::rc::Rc::new(|s, w, cx| {
            s.finish_caption(true, w, cx);
        })),
    );
    let mut row = hstack(3.)
        .absolute()
        .top(px(5.))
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
    for (save, label) in [(true, "保存"), (false, "取消")] {
        row = row.child(
            tool(format!("caption-{}-{save}", d.info.id.0), label, false, t).on_click(
                model_listener(model, move |s, _, w, cx| {
                    s.finish_caption(save, w, cx);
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
            revision: field.area.as_ref().unwrap().revision,
            range: field.selected_range.clone(),
        };
        assert!(target.matches(&field));
        field.selected_range = image.len() + 1..field.text().len();
        assert!(field.selected_frame().is_some());
        assert!(!target.matches(&field));
        field.selected_range = target.range.clone();
        assert!(field.edit_frame(|f| f.caption = "新图注".into()));
        assert_eq!(field.selected_range, target.range);
        assert!(!target.matches(&field));
    }

    #[test]
    fn bar_stays_in_editor_and_flips_below_first_line() {
        let mut a = SelectionAnchor {
            center: 1.,
            top: 0.,
            bottom: 23.,
            width: 316.,
            height: 460.,
        };
        assert_eq!(placement(a, 8, 32., 32.), (0., 29., 264.));
        a.center = 315.;
        a.top = 400.;
        a.bottom = 423.;
        assert_eq!(placement(a, 8, 32., 32.), (52., 362., 264.));
        a.width = 184.;
        assert_eq!(placement(a, 4, 40., 56.), (16., 338., 168.));
    }
}
