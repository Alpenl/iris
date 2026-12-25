//! Put a line, a conclusion or an action into the note of the same plugin.
//! The note is another panel. It opens behind the minutes and may still be loading its text.
use super::*;

/// How long an opened note may take to load.
const NOTE_WAIT: Duration = Duration::from_secs(10);

pub(in crate::ui::plugin_ui::panels) struct Excerpt {
    /// The panel it comes from, which stays in front.
    from: Id,
    /// The panel of the note.
    into: Id,
    media: MediaUri,
    rows: Vec<Row>,
    /// The revision that holds the rows, once they are in the note.
    written: Option<(Id, u64)>,
    _wait: gpui::Task<()>,
}
enum Row {
    Heading(String),
    Text(String),
    Said { ms: u64, text: String },
    Task { ms: u64, text: String, done: bool },
    Quote { ms: u64, text: String },
}
/// `media` is what the time links of the note call the recording.
fn markdown(rows: &[Row], media: &str) -> String {
    let mut out = String::new();
    let (mut tasks, mut heading) = (false, false);
    for row in rows {
        let task = matches!(row, Row::Task { .. });
        if !out.is_empty() {
            out += if heading || (task && tasks) {
                "\n"
            } else {
                "\n\n"
            };
        }
        tasks = task;
        heading = matches!(row, Row::Heading(_));
        let plain = |text: &str| escape(text, " ");
        let _ = match row {
            Row::Heading(text) => write!(out, "## {}", plain(text)),
            Row::Text(text) => write!(out, "{}", plain(text)),
            Row::Said { ms, text } => write!(out, "{} {}", anchor(*ms, media), plain(text)),
            Row::Task { ms, text, done } => {
                let mark = if *done { 'x' } else { ' ' };
                write!(out, "- [{mark}] {} {}", anchor(*ms, media), plain(text))
            }
            Row::Quote { ms, text } => write!(out, "{}\n{}", anchor(*ms, media), quote(text)),
        };
    }
    out.push('\n');
    out
}
/// What separates new Markdown from the note before it. Actions stay in one list.
fn gap(note: &str, added: &str) -> &'static str {
    let is_task = |line: &str| line.starts_with("- [");
    let last = note.trim_end_matches('\n');
    let breaks = note.len() - last.len();
    let list = is_task(added) && is_task(last.rsplit('\n').next().unwrap_or_default());
    let wanted = if last.is_empty() {
        0
    } else if list {
        1
    } else {
        2
    };
    &"\n\n"[..wanted - breaks.min(wanted)]
}

impl Notebook {
    /// The picked item, or the whole summary without one. A transcript is only taken line by line.
    fn excerpt(&self) -> Option<Vec<Row>> {
        let m = &self.minutes;
        let at = |line: usize| self.lines[line].ms;
        if let Some(Pick::Line(i)) = m.pick {
            let line = self.lines.get(i)?;
            return Some(vec![Row::Quote {
                ms: line.ms,
                text: line.text.clone(),
            }]);
        }
        let h = m.highlights.as_ref()?;
        let decision = |i: usize| {
            h.decisions.get(i).map(|item| Row::Said {
                ms: at(item.agreed),
                text: item.text.clone(),
            })
        };
        let action = |i: usize| {
            h.actions.get(i).map(|item| Row::Task {
                ms: at(item.sources[0]),
                text: format!("{}（{}）", item.text, owner(item)),
                done: m.done.contains(&i),
            })
        };
        match m.pick {
            Some(Pick::Decision(i)) => return Some(vec![decision(i)?]),
            Some(Pick::Action(i)) => return Some(vec![action(i)?]),
            _ if m.page != Page::Summary => return None,
            _ => {}
        }
        let mut rows = vec![];
        let mut section = |title: String, items: Vec<Row>| {
            if !items.is_empty() {
                rows.push(Row::Heading(title));
                rows.extend(items);
            }
        };
        let overview = h.overview.iter().map(|item| Row::Text(item.text.clone()));
        section(overview_title(m), overview.collect());
        section(
            decisions_title(h).into(),
            (0..h.decisions.len()).filter_map(decision).collect(),
        );
        section(
            "待办".into(),
            (0..h.actions.len()).filter_map(action).collect(),
        );
        let chapters = h.chapters.iter().map(|item| Row::Said {
            ms: at(item.sources[0]),
            text: item.text.clone(),
        });
        section("章节".into(), chapters.collect());
        Some(rows)
    }
}

impl WindowShell {
    /// The other panel of a package that has exactly two: the minutes and a note.
    fn note_panel(&self, d: &Document) -> Option<(String, String)> {
        let own = &self.panels.mounts.get(&d.mount()?)?.spec.id;
        let host = self.plugins().window();
        let mut others = host
            .panel_specs()
            .into_iter()
            .filter(|(plugin, _, spec)| *plugin == d.info.plugin() && spec.id != *own);
        let (plugin, _, spec) = others.next()?;
        others
            .next()
            .is_none()
            .then(|| (plugin.into(), spec.id.clone()))
    }
    fn take_excerpt(&mut self, id: Id, cx: &mut Context<Self>) {
        if self.panels.excerpt.is_some() {
            self.show_error_toast("上一条还没有记完，请稍后再点", cx);
            return;
        }
        let Some(d) = self.panels.docs.get(&id) else {
            return;
        };
        let (Some(from), Some(rows), Some((plugin, panel)), Some(media)) = (
            d.mount(),
            d.notebook.excerpt(),
            self.note_panel(d),
            self.playback_view().current_media_uri(),
        ) else {
            return;
        };
        let open = self.panels.mounts.values().find(|m| {
            m.plugin() == plugin && m.spec.id == panel && self.note_document(m.mount_id).is_some()
        });
        let into = match open {
            Some(mount) => Ok(mount.mount_id),
            None => self.plugins().window().open_panel(&plugin, &panel),
        };
        let Ok(into) = into else {
            self.show_error_toast("没有记上，打不开笔记", cx);
            return;
        };
        let wait = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(NOTE_WAIT).await;
            let _ = this.update(cx, |shell, cx| {
                let reason = match shell.panels.excerpt.take() {
                    Some(Excerpt {
                        written: Some(_), ..
                    }) => "已写进笔记，还没有确认存上",
                    _ => "没有记上，笔记没有准备好",
                };
                shell.show_error_toast(reason, cx);
            });
        });
        self.panels.excerpt = Some(Excerpt {
            from,
            into,
            media,
            rows,
            written: None,
            _wait: wait,
        });
        self.sync_panels(cx);
    }
    pub(in crate::ui::plugin_ui::panels) fn opens_for_excerpt(&self, mount: Id) -> bool {
        let waiting = |e: &Excerpt| e.into == mount && e.written.is_none();
        self.panels.excerpt.as_ref().is_some_and(waiting)
    }
    /// Give the note its place among the panels while the reader stays in the minutes.
    pub(in crate::ui::plugin_ui::panels) fn place_behind(
        &mut self,
        mount: Id,
        cx: &mut Context<Self>,
    ) {
        if self.panels.deck.get(Plugin(mount)).is_some() {
            return;
        }
        let from = self.panels.excerpt.as_ref().map(|e| e.from);
        let layout = self.initial_layout(Plugin(mount));
        if let (Some(from), Some(layout)) = (from, layout) {
            self.place_panel(Plugin(mount), layout, false, cx);
            self.activate_panel(Plugin(from), cx);
        }
    }
    /// The editable document of a panel, once the plugin has filled it.
    fn note_document(&self, mount: Id) -> Option<&Document> {
        self.panels.docs.values().find(|d| {
            !d.orphan
                && d.mount() == Some(mount)
                && matches!(d.info.content, Content::Editor { .. })
                && d.info.markdown.is_some_and(|m| m.time_links)
                && d.delivery.accepted != 0
        })
    }
    /// Write what was taken as soon as the note can hold it.
    pub(in crate::ui::plugin_ui::panels) fn deliver_excerpt(&mut self, cx: &mut Context<Self>) {
        let Some(e) = self.panels.excerpt.as_ref().filter(|e| e.written.is_none()) else {
            return;
        };
        let Some(id) = self.note_document(e.into).map(|d| d.info.id) else {
            if !self.panels.mounts.contains_key(&e.into) {
                self.panels.excerpt = None;
                self.show_error_toast("没有记上，笔记已经关闭", cx);
            }
            return;
        };
        let same = self.playback_view().current_media_uri().as_ref() == Some(&e.media);
        let text = self
            .note_grant(id, Capability::ControlPlayback)
            .filter(|_| same)
            .and_then(|_| self.media_key(id, &e.media))
            .map(|media| markdown(&e.rows, &media));
        let key = &self.panels.docs[&id].key;
        let written = match (text, self.text_inputs.form_fields.get_mut(key)) {
            (Some(text), Some(field)) => append(field, &text),
            _ => Err("没有记上，视频或授权已变化"),
        };
        match written {
            Ok(revision) => {
                if let Some(e) = &mut self.panels.excerpt {
                    e.written = Some((id, revision));
                }
                self.update_limits();
                self.submit_document(id, Cause::Submit, cx);
            }
            Err(reason) => {
                self.panels.excerpt = None;
                self.show_error_toast(reason, cx);
            }
        }
    }
    /// The plugin has answered a save of the note.
    pub(in crate::ui::plugin_ui::panels) fn excerpt_receipt(
        &mut self,
        id: Id,
        outcome: Option<TextSubmitOutcome>,
        cx: &mut Context<Self>,
    ) {
        let written = self.panels.excerpt.as_ref().and_then(|e| e.written);
        let Some((_, revision)) = written.filter(|(note, _)| *note == id) else {
            return;
        };
        if outcome != Some(TextSubmitOutcome::Accepted) {
            self.panels.excerpt = None;
            self.show_error_toast("已写进笔记，但笔记没有存上", cx);
        } else if self.panels.docs[&id].delivery.accepted >= revision {
            self.panels.excerpt = None;
            self.show_toast("已记到笔记", cx);
        }
    }
}

/// Add to the end of a note without moving the caret. Returns the revision that has the text.
fn append(
    field: &mut crate::ui::kit::text_buffer::TextInputState,
    text: &str,
) -> Result<u64, &'static str> {
    if field.marked_range.is_some() {
        return Err("没有记上，先选好笔记里输入法的字");
    }
    let end = field.text().len();
    let added = format!("{}{text}", gap(field.text(), text));
    if field
        .area
        .as_ref()
        .is_none_or(|a| end + added.len() > a.limit)
    {
        return Err("没有记上，笔记已经写满了");
    }
    let caret = std::mem::replace(&mut field.selected_range, end..end);
    field.replace_utf16(None, &added);
    if caret.end < end {
        field.selected_range = caret;
    }
    let kept = field.text().len() == end + added.len();
    let revision = field.area.as_ref().map(|a| a.revision);
    revision.filter(|_| kept).ok_or("没有记上，笔记已经写满了")
}

impl View<'_> {
    /// Adds the picked item, or the whole summary, to the note.
    pub(super) fn excerpt_button(&self) -> Option<gpui::Div> {
        let d = self.shell.panels.docs.get(&self.id)?;
        self.shell.note_panel(d)?;
        self.n.excerpt().filter(|rows| !rows.is_empty())?;
        let label = if self.m.pick.is_some() {
            "记到笔记"
        } else {
            "全部记到笔记"
        };
        let button = self
            .tool("excerpt", Some(Icon::Plus), label)
            .on_click(self.on(|s, id, cx| s.take_excerpt(id, cx)));
        Some(self.named("excerpt", div().flex_none(), button))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_become_linked_markdown_that_the_text_cannot_break_out_of() {
        let rows = [
            Row::Heading("待办".into()),
            Row::Task {
                ms: 1000,
                text: "整理 [反馈](x)\n# 标题".into(),
                done: true,
            },
            Row::Task {
                ms: 2000,
                text: "发布（小林）".into(),
                done: false,
            },
            Row::Quote {
                ms: 3000,
                text: "原话".into(),
            },
        ];
        assert_eq!(
            markdown(&rows, "m"),
            "## 待办\n\
             - [x] [00:00:01.000](#t=1000&media=m) 整理 \\[反馈\\]\\(x\\) \\# 标题\n\
             - [ ] [00:00:02.000](#t=2000&media=m) 发布（小林）\n\n\
             [00:00:03.000](#t=3000&media=m)\n> 原话\n"
        );
    }

    #[test]
    fn additions_keep_a_blank_line_and_actions_one_list() {
        assert_eq!(gap("", "text"), "");
        assert_eq!(gap("note", "text"), "\n\n");
        assert_eq!(gap("note\n", "text"), "\n");
        assert_eq!(gap("note\n\n\n", "text"), "");
        assert_eq!(gap("- [ ] a", "- [ ] b"), "\n");
        assert_eq!(gap("- [ ] a\n", "- [ ] b"), "");
        assert_eq!(gap("- [ ] a\n", "text"), "\n");
    }
}
