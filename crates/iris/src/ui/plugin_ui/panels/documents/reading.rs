//! The editor remains mounted in the document store while reading or browsing.
use super::*;
use crate::ui::kit::text_field::{TextFieldSpec, render_text_field};
use crate::ui::kit::{stable_element_id, text_label};
use gpui::{HighlightStyle, ListAlignment, ListOffset, ListState, StyledText};
use std::{cell::Cell, collections::HashSet, rc::Rc, time::SystemTime};

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub(super) enum Tab {
    #[default]
    Body,
    Transcript,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct TranscriptRow {
    ms: u64,
    media: Option<String>,
    words: String,
    summary: Option<String>,
    line: Option<u64>,
}

#[derive(Default)]
struct TranscriptCache {
    revisions: Option<(u64, u64)>,
    rows: Rc<Vec<TranscriptRow>>,
    hits: Option<Rc<[usize]>>,
    width: f32,
}

fn merge_transcript_rows(
    lines: &[(u64, notebook::Line)],
    excerpts: Vec<(u64, Option<String>, String)>,
) -> Vec<TranscriptRow> {
    let seen: HashSet<(u64, &str, &str)> = lines
        .iter()
        .map(|(_, l)| (l.ms, l.media.as_str(), l.text.as_str()))
        .collect();
    let mut rows = Vec::with_capacity(lines.len() + excerpts.len());
    for (key, l) in lines {
        rows.push(TranscriptRow {
            ms: l.ms,
            media: Some(l.media.clone()),
            words: l.text.clone(),
            summary: l.summary.clone(),
            line: Some(*key),
        });
    }
    for (ms, key, words) in excerpts {
        if key
            .as_deref()
            .is_none_or(|k| !seen.contains(&(ms, k, words.as_str())))
        {
            rows.push(TranscriptRow {
                ms,
                media: key,
                words,
                summary: None,
                line: None,
            });
        }
    }
    rows.sort_by_key(|r| r.ms);
    rows
}

fn active_row(rows: &[TranscriptRow], media: Option<&str>, now: u64) -> Option<usize> {
    let end = if rows.last().is_some_and(|row| row.ms <= now) {
        rows.len()
    } else {
        rows.partition_point(|row| row.ms <= now)
    };
    rows[..end]
        .iter()
        .rposition(|r| r.media.is_none() || r.media.as_deref() == media)
}

pub(super) struct Reader {
    tab: Tab,
    history_list: ListState,
    history_query: std::cell::RefCell<String>,
    list: ListState,
    transcript_cache: std::cell::RefCell<TranscriptCache>,
    paused: bool,
    target: Cell<Option<usize>>,
    last_query: std::cell::RefCell<String>,
    hit: Cell<usize>,
    history: Rc<[Record]>,
    loading: Option<gpui::Task<()>>,
    failed: bool,
}

impl Default for Reader {
    fn default() -> Self {
        Self {
            tab: Tab::default(),
            history_list: ListState::new(0, ListAlignment::Top, px(100.)),
            history_query: Default::default(),
            list: ListState::new(0, ListAlignment::Top, px(144.)),
            transcript_cache: Default::default(),
            paused: false,
            target: Cell::new(None),
            last_query: Default::default(),
            hit: Cell::new(0),
            history: Default::default(),
            loading: None,
            failed: false,
        }
    }
}

struct Record {
    key: Option<String>,
    title: String,
    modified: SystemTime,
}

fn history_matches<'a>(
    records: &[Record],
    open_titles: impl Iterator<Item = (Option<&'a str>, &'a str)>,
    query: &str,
) -> Option<Vec<usize>> {
    if query.is_empty() {
        return None;
    }
    let needle = iris_app::CaseInsensitiveNeedle::new(query);
    let mut scratch = String::new();
    let open: HashSet<_> = open_titles
        .filter_map(|(key, title)| {
            needle
                .matches_with_scratch(title, &mut scratch)
                .then_some(key)
        })
        .collect();
    Some(
        records
            .iter()
            .enumerate()
            .filter_map(|(i, row)| {
                (needle.matches_with_scratch(&row.title, &mut scratch)
                    || open.contains(&row.key.as_deref()))
                .then_some(i)
            })
            .collect(),
    )
}

fn history(root: PathBuf, loc: UiLocale) -> std::io::Result<Vec<Record>> {
    let entries = match std::fs::read_dir(root) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
        other => other?,
    };
    let mut rows = vec![];
    for e in entries {
        let e = e?;
        let path = e.path();
        let Some(name) = path
            .file_name()
            .and_then(|s| s.to_str())
            .and_then(|s| s.strip_suffix(".md"))
        else {
            continue;
        };
        if !(name == "notes" || crate::ui::kit::text_buffer::markdown::valid_digest(name))
            || !e.file_type()?.is_file()
        {
            continue;
        }
        let meta = e.metadata()?;
        let title = if name == "notes" {
            loc.pick("通用笔记", "General notes").into()
        } else {
            fs_util::read_regular_utf8_bounded(&path, iris_api::TEXT_DOCUMENT_BYTES)
                .ok()
                .flatten()
                .and_then(|s| {
                    s.lines()
                        .map(str::trim)
                        .find(|s| {
                            !s.is_empty() && !s.contains("](#t=") && !s.contains("](attachment:")
                        })
                        .map(|s| {
                            s.trim_start_matches(['#', '>', ' '])
                                .chars()
                                .take(60)
                                .collect::<String>()
                        })
                })
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| {
                    format!("{} · {}", loc.pick("媒体笔记", "Media note"), &name[..8])
                })
        };
        rows.push(Record {
            key: (name != "notes").then(|| name.to_string()),
            title,
            modified: meta.modified()?,
        });
    }
    rows.sort_by_key(|r| std::cmp::Reverse(r.modified));
    Ok(rows)
}

impl Document {
    pub(super) fn tab(&self) -> Tab {
        self.info.local.as_ref().map_or(Tab::Body, |f| f.reader.tab)
    }
    pub(super) fn history_key(&self) -> String {
        format!("{}:history", self.key)
    }
    pub(super) fn reader_key(&self) -> String {
        format!("{}:reader", self.key)
    }
    #[cfg(any(debug_assertions, feature = "devtools"))]
    pub(super) fn diagnostics(&self) -> String {
        let reader = self.info.local.as_ref().map(|file| &file.reader);
        format!(
            r#"{},"tab":"{:?}","history":{},"hit":{},"hits":{},"manual":{}"#,
            self.notebook.diagnostics(),
            self.tab(),
            reader.map_or(0, |r| r.history.len()),
            reader.map_or(0, |r| r.hit.get()),
            reader
                .filter(|r| r.tab == Tab::Transcript)
                .map_or(0, |r| r.list.item_count()),
            reader.is_some_and(|r| r.paused)
        )
    }
}

impl WindowShell {
    pub(super) fn note_reader(&mut self, id: Id) -> Option<&mut Reader> {
        Some(&mut self.panels.docs.get_mut(&id)?.info.local.as_mut()?.reader)
    }
    pub(super) fn select_note_tab(&mut self, id: Id, tab: Tab, cx: &mut Context<Self>) {
        let Some(doc) = self.panels.docs.get(&id) else {
            return;
        };
        if doc.tab() == tab {
            self.set_note_menu(id, None, cx);
            return;
        }
        if self.text_inputs.form_fields[&doc.key]
            .marked_range
            .is_some()
        {
            return;
        }
        let key = doc.reader_key();
        if !self.finish_caption_for(id, true, None, cx) {
            return;
        }
        if let Some(r) = self.note_reader(id) {
            r.tab = tab;
            if tab == Tab::Transcript {
                let weak = cx.weak_entity();
                r.list.set_scroll_handler(move |_, _, cx| {
                    let _ = weak.update(cx, |s, cx| {
                        if let Some(r) = s.note_reader(id)
                            && !r.paused
                        {
                            r.paused = true;
                            s.notify_ui(cx);
                        }
                    });
                });
            }
        }
        self.text_inputs.form_fields.entry(key).or_default();
        self.set_note_menu(id, None, cx);
    }

    pub(in crate::ui::plugin_ui::panels) fn load_history(
        &mut self,
        id: Id,
        cx: &mut Context<Self>,
    ) {
        let loc = self.ui_locale();
        let Some(d) = self.panels.docs.get(&id).filter(|d| d.info.local.is_some()) else {
            return;
        };
        self.text_inputs
            .form_fields
            .entry(d.history_key())
            .or_default();
        let Some(reader) = self.note_reader(id) else {
            return;
        };
        if reader.loading.is_some() {
            return;
        }
        let Some(dir) = fs_util::data_dir() else {
            reader.failed = true;
            return;
        };
        reader.failed = false;
        reader.loading = Some(cx.spawn(async move |this, cx| {
            let records = cx
                .background_executor()
                .spawn(async move { history(dir.join("notes"), loc) })
                .await;
            let _ = this.update(cx, |s, cx| {
                if let Some(r) = s.note_reader(id) {
                    r.failed = records.is_err();
                    if let Ok(records) = records {
                        r.history = records.into();
                        r.history_list.reset(0);
                    }
                    r.loading = None;
                    s.notify_ui(cx);
                }
            });
        }));
    }
}

fn modified_label(at: SystemTime, loc: UiLocale) -> String {
    let hours = at.elapsed().unwrap_or_default().as_secs() / 3600;
    match hours {
        0 => loc.pick("最近一小时", "Within the hour").into(),
        1..=23 if loc.is_zh() => format!("{hours} 小时前"),
        1..=23 => format!("{hours}h ago"),
        _ if loc.is_zh() => format!("{} 天前", hours / 24),
        _ => format!("{}d ago", hours / 24),
    }
}

enum NoteChoice {
    Playing(String),
    Stored(Option<String>),
}

fn history_row(
    model: &Entity<WindowShell>,
    d: &Document,
    choice: NoteChoice,
    title: String,
    detail: Option<String>,
    query: &str,
    cx: &App,
) -> AnyElement {
    let t = ThemeTokens::of(cx);
    let id = d.info.id;
    let key = match &choice {
        NoteChoice::Playing(key) => Some(key),
        NoteChoice::Stored(key) => key.as_ref(),
    };
    let current = d
        .info
        .local
        .as_ref()
        .is_some_and(|f| f.media.as_ref() == key);
    let text = StyledText::new(title.clone()).with_highlights(
        iris_app::CaseInsensitiveNeedle::new(query)
            .match_ranges(&title)
            .into_iter()
            .map(|r| {
                (
                    r,
                    HighlightStyle {
                        background_color: Some(t.selected.into()),
                        color: Some(t.accent.into()),
                        ..Default::default()
                    },
                )
            }),
    );
    let row = vstack(2.);
    #[cfg(any(debug_assertions, feature = "devtools"))]
    let row = match &choice {
        NoteChoice::Playing(_) => d.measure("playing", row),
        NoteChoice::Stored(None) => d.measure("general", row),
        NoteChoice::Stored(Some(_)) => d.measure("recent", row),
    };
    row.id(stable_element_id("note-history", (id.0, &key)))
        .w_full()
        .flex_none()
        .py(px(7.))
        .px(px(12.))
        .border_l_2()
        .border_color(if current { t.accent } else { t.panel })
        .when(current, |v| v.bg(t.selected))
        .hover(|v| v.bg(t.hover))
        .cursor_pointer()
        .child(div().w_full().truncate().child(text))
        .when_some(detail, |v, detail| {
            v.child(text_label(detail, t.text_xs, t.text_muted))
        })
        .on_click(model_listener(model, move |s, _, _, cx| {
            s.set_note_menu(id, None, cx);
            match &choice {
                NoteChoice::Playing(key) => {
                    if s.playback_view()
                        .current_media_uri()
                        .is_some_and(|uri| notebook::digest(uri.to_uri_string().as_bytes()) == *key)
                    {
                        s.open_notes(true, cx);
                    }
                }
                NoteChoice::Stored(key) => s.open_note_file(title.clone(), key.clone(), cx),
            }
        }))
        .into_any_element()
}

pub(in crate::ui::plugin_ui) fn history_list(
    model: &Entity<WindowShell>,
    d: &Document,
    window: &Window,
    cx: &App,
) -> AnyElement {
    let shell = model.read(cx);
    let loc = shell.ui_locale();
    let t = ThemeTokens::of(cx);
    let id = d.info.id;
    let reader = &d.info.local.as_ref().unwrap().reader;
    let key = d.history_key();
    let query = shell
        .text_inputs
        .form_fields
        .get(&key)
        .map_or("", |f| f.text().trim())
        .to_owned();
    let search = TextFieldSpec::form(key, None, loc.pick("搜索笔记", "Search notes"), false, None);
    let mut list = vstack(0.)
        .size_full()
        .min_h_0()
        .text_color(t.text)
        .text_size(t.text_sm)
        .child(
            note_control!(d, "history-search", div())
                .w_full()
                .flex_none()
                .p(px(8.))
                .child(render_text_field(model, search, Some(window), cx)),
        );
    let current = shell
        .playback_view()
        .current_media_uri()
        .filter(|_| {
            shell.playback_view().is_loaded()
                && !shell.media_load_pending()
                && !shell.settings().privacy_mode
        })
        .map(|uri| {
            (
                notebook::digest(uri.to_uri_string().as_bytes()),
                uri.display_name(),
            )
        });
    let records = reader.history.clone();
    let needle = iris_app::CaseInsensitiveNeedle::new(&query);
    let mut scratch = String::new();
    let mut matches =
        |title: &str| query.is_empty() || needle.matches_with_scratch(title, &mut scratch);
    let mut pinned = 0;
    if let Some((key, name)) = &current {
        let label = loc.pick("本片笔记", "Media notes");
        if matches(label) || matches(name) {
            let page = shell.page_lists_notes(id);
            let title = if page {
                name.clone()
            } else {
                label.to_string()
            };
            let detail = page.then(|| loc.pick("正在播放", "Playing").to_owned());
            list = list.child(history_row(
                model,
                d,
                NoteChoice::Playing(key.clone()),
                title,
                detail,
                &query,
                cx,
            ));
            pinned += 1;
        }
    }
    let general = loc.pick("通用笔记", "General notes");
    if matches(general) {
        list = list.child(history_row(
            model,
            d,
            NoteChoice::Stored(None),
            general.to_owned(),
            None,
            &query,
            cx,
        ));
        pinned += 1;
    }
    // Include drafts which have never made it to disk. The disk snapshot
    // stays shared while scrolling and search only collects row indices.
    let media = current.as_ref().map(|(key, _)| key.as_str());
    let open = shell.panels.docs.values().filter_map(|d| {
        Some((
            d.info.local.as_ref()?.media.as_deref(),
            d.info.owner.as_str(),
        ))
    });
    let hits = history_matches(&records, open, &query);
    let indices = hits
        .unwrap_or_else(|| (0..records.len()).collect())
        .into_iter()
        .filter(|&i| records[i].key.is_some() && records[i].key.as_deref() != media)
        .collect::<Vec<_>>();
    let drafts = shell
        .panels
        .docs
        .values()
        .filter_map(|doc| {
            let key = doc.info.local.as_ref()?.media.as_ref()?;
            (Some(key.as_str()) != media
                && !records.iter().any(|r| r.key.as_ref() == Some(key))
                && matches(&doc.info.owner))
            .then(|| (key.clone(), doc.info.owner.clone()))
        })
        .collect::<Vec<_>>();
    let count = indices.len() + drafts.len();
    if count != reader.history_list.item_count() || *reader.history_query.borrow() != query {
        reader.history_query.replace(query.clone());
        reader.history_list.reset(count);
    }
    if reader.failed {
        list = list.child(
            hstack(4.)
                .w_full()
                .flex_wrap()
                .p(px(6.))
                .child(
                    div()
                        .flex_1()
                        .child(loc.pick("读不出以前的笔记", "Couldn’t read previous notes")),
                )
                .child(
                    tool(("retry-history", id.0), loc.pick("重试", "Retry"), false, t).on_click(
                        model_listener(model, move |s, _, _, cx| s.load_history(id, cx)),
                    ),
                ),
        );
    }
    if count > 0 {
        if query.is_empty() {
            list = list.child(
                div()
                    .text_color(t.text_dim)
                    .text_size(t.text_xs)
                    .px(px(12.))
                    .pt(px(10.))
                    .child(loc.pick("最近", "Recent")),
            );
        }
        let rows = model.clone();
        list = list.child(
            gpui::list(reader.history_list.clone(), move |position, _, cx| {
                let shell = rows.read(cx);
                let Some(doc) = shell.panels.docs.get(&id) else {
                    return div().into_any_element();
                };
                if let Some((key, title)) = drafts.get(position) {
                    return history_row(
                        &rows,
                        doc,
                        NoteChoice::Stored(Some(key.clone())),
                        title.clone(),
                        None,
                        &query,
                        cx,
                    );
                }
                let Some(record) = indices
                    .get(position - drafts.len())
                    .and_then(|&i| records.get(i))
                else {
                    return div().into_any_element();
                };
                let open = shell
                    .panels
                    .docs
                    .values()
                    .find(|d| d.info.local.as_ref().is_some_and(|n| n.media == record.key));
                let title = open.map_or(&record.title, |d| &d.info.owner).clone();
                history_row(
                    &rows,
                    doc,
                    NoteChoice::Stored(record.key.clone()),
                    title,
                    Some(modified_label(record.modified, loc)),
                    &query,
                    cx,
                )
            })
            .w_full()
            .flex_1()
            .min_h_0(),
        );
    } else if pinned == 0 && !query.is_empty() && !reader.failed && reader.loading.is_none() {
        list = list.child(div().p(px(12.)).child(no_matches(&query, loc)));
    }
    list.into_any_element()
}

fn no_matches(query: &str, loc: UiLocale) -> String {
    if loc.is_zh() {
        format!("没有找到「{query}」")
    } else {
        format!("No results for “{query}”")
    }
}

pub(super) fn back_to_playback(
    model: &Entity<WindowShell>,
    d: &Document,
    cx: &App,
) -> Option<AnyElement> {
    let reader = &d.info.local.as_ref()?.reader;
    let s = model.read(cx);
    if !reader.paused || !reader.last_query.borrow().is_empty() || reader.list.item_count() == 0 {
        return None;
    }
    let id = d.info.id;
    let label = format!("{} {}", s.ui_locale().pick("回到", "Back to"), clock(s));
    Some(
        note_control!(
            d,
            "resume",
            Button::ghost(("note-here", id.0), ThemeTokens::of(cx))
        )
        .px(px(5.))
        .child(label)
        .on_click(model_listener(model, move |s, _, _, cx| {
            if let Some(r) = s.note_reader(id) {
                r.paused = false;
                r.target.set(None);
                s.notify_ui(cx);
            }
        })),
    )
}

pub(super) fn clock(shell: &WindowShell) -> String {
    time((shell.playback_view().state().time_pos * 1000.) as u64)
}
pub(super) fn time(ms: u64) -> String {
    let s = ms / 1000;
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{:02}:{:02}", s / 60, s % 60)
    }
}

pub(in crate::ui::plugin_ui) fn native_contents(
    model: &Entity<WindowShell>,
    doc: &Document,
    widget: &Widget,
    window: &Window,
    width: f32,
    cx: &App,
) -> Vec<AnyElement> {
    let t = ThemeTokens::of(cx);
    let id = doc.info.id;
    let shell = model.read(cx);
    let loc = shell.ui_locale();
    let mut content = vstack(0.).relative().w_full().flex_1().min_h_0();
    if doc.revision(shell) == 0 {
        content = content
            .items_center()
            .justify_center()
            .text_color(t.text_muted)
            .text_size(t.text_sm)
            .child(loc.pick(
                "读不出这篇笔记，原文件没有动",
                "Couldn’t read this note. The file is unchanged.",
            ))
            .child(
                tool(
                    ("retry-read", id.0),
                    loc.pick("重新读取", "Reload"),
                    false,
                    t,
                )
                .on_click(model_listener(model, move |s, _, _, cx| {
                    s.reload_note(id, 0, cx)
                })),
            );
    } else if doc.tab() == Tab::Body {
        content = content.child(text_area(
            model,
            None,
            doc.info.surface,
            widget,
            window,
            width,
            cx,
        ));
    } else {
        content = content
            .children(error_bar(model, doc, cx))
            .children(transcript(model, doc, window, width, cx));
    }
    vec![
        content
            .children(menu::overlay(model, doc, window, cx))
            .into_any_element(),
    ]
}

pub(super) fn add_transcript_button(
    model: &Entity<WindowShell>,
    id: Id,
    line_id: u64,
    selected: bool,
    loc: UiLocale,
    t: ThemeTokens,
) -> AnyElement {
    let label = loc.pick("加入笔记", "Add to note");
    div()
        .id(stable_element_id("insert-transcript", (id.0, line_id)))
        .role(gpui::Role::Button)
        .aria_label(label)
        .tab_index(0)
        .tab_stop(true)
        .size(t.control_h_sm)
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .when(!selected, |v| {
            v.opacity(0.).group_hover("transcript", |v| v.opacity(1.))
        })
        .focus_visible(|v| v.opacity(1.).bg(t.selected))
        .hover(|v| v.bg(t.selected))
        .tooltip(tip(label, None))
        .child(icon_px(Icon::Plus, px(15.), t.accent))
        .on_click(model_listener(model, move |s, _, _, cx| {
            cx.stop_propagation();
            s.insert_transcript(id, line_id, cx)
        }))
        .into_any_element()
}

fn transcript(
    model: &Entity<WindowShell>,
    doc: &Document,
    window: &Window,
    width: f32,
    cx: &App,
) -> Vec<AnyElement> {
    let shell = model.read(cx);
    let loc = shell.ui_locale();
    let t = ThemeTokens::of(cx);
    let id = doc.info.id;
    let mut children = vec![];
    let file = doc.info.local.as_ref().unwrap();
    let reader = &file.reader;
    let key = doc.reader_key();
    let query = shell.text_inputs.form_fields[&key].text().trim();
    let query_changed = *reader.last_query.borrow() != query;
    if query_changed {
        reader.last_query.replace(query.to_owned());
        reader.hit.set(0);
    }
    let search = TextFieldSpec::form(
        key,
        None,
        loc.pick("搜索原文", "Search transcript"),
        false,
        None,
    );
    let mut bar = hstack(6.).w_full().pt(px(5.)).pb(px(4.)).flex_none().child(
        note_control!(doc, "reader-search", div())
            .flex_1()
            .min_w_0()
            .child(render_text_field(model, search, Some(window), cx)),
    );
    let list = div()
        .id(("note-reader", id.0))
        .w_full()
        .flex_1()
        .min_h_0()
        .overflow_hidden()
        .text_size(t.text_sm)
        .text_color(t.text)
        .on_scroll(|_, _, cx| cx.stop_propagation());
    let media = shell.note_media(id);
    let revisions = (doc.notebook.revision, doc.revision(shell));
    let search_text = query;
    let query = iris_app::CaseInsensitiveNeedle::new(query);
    let (rows, hits) = {
        let mut cache = reader.transcript_cache.borrow_mut();
        let rows_changed = cache.revisions != Some(revisions);
        if rows_changed {
            let excerpts = markdown::excerpts(shell.text_inputs.form_fields[&doc.key].text());
            cache.rows = Rc::new(merge_transcript_rows(&doc.notebook.lines, excerpts));
            cache.revisions = Some(revisions);
        }
        if rows_changed || query_changed {
            cache.hits = (!query.is_empty()).then(|| {
                let mut scratch = String::new();
                (0..cache.rows.len())
                    .filter(|&i| query.matches_with_scratch(&cache.rows[i].words, &mut scratch))
                    .collect()
            });
            let count = cache.hits.as_ref().map_or(cache.rows.len(), |h| h.len());
            // Splicing into an empty GPUI list advances its old end anchor to
            // the new end. A fresh query always starts at the first match.
            let top = (!query_changed && reader.paused).then(|| reader.list.logical_scroll_top());
            reader.list.reset(count);
            if let Some(top) = top {
                reader.list.scroll_to(top);
            }
            reader.target.set(None);
            cache.width = width;
        } else if (cache.width - width).abs() > 0.5 {
            cache.width = width;
            reader.list.remeasure_items(0..reader.list.item_count());
        }
        (cache.rows.clone(), cache.hits.clone())
    };

    let now = (shell.playback_view().state().time_pos * 1000.) as u64;
    let can_highlight =
        file.matches(shell) && shell.playback_view().is_loaded() && !shell.settings().privacy_mode;
    let active = can_highlight
        .then(|| active_row(&rows, media.as_deref(), now))
        .flatten();
    let total = reader.list.item_count();
    let current = reader.hit.get().min(total.saturating_sub(1));
    reader.hit.set(current);
    if query.is_empty() {
        if !reader.paused
            && reader.target.replace(active) != active
            && let Some(index) = active
        {
            reader.list.scroll_to(ListOffset {
                item_ix: index,
                offset_in_item: px(0.),
            });
        }
    } else if total > 0 {
        bar = bar.child(text_label(
            format!("{}/{total}", current + 1),
            t.text_xs,
            t.text_muted,
        ));
        if total > 1 {
            for (label, index, _probe) in [
                ("↑", (current + total - 1) % total, "hit-prev"),
                ("↓", (current + 1) % total, "hit-next"),
            ] {
                bar = bar.child(
                    note_control!(
                        doc,
                        _probe,
                        tool(format!("hit-{}-{label}", id.0), label, false, t)
                    )
                    .on_click(model_listener(model, move |s, _, _, cx| {
                        if let Some(reader) = s.note_reader(id) {
                            reader.hit.set(index);
                            reader.list.scroll_to(ListOffset {
                                item_ix: index,
                                offset_in_item: px(0.),
                            });
                            s.notify_ui(cx);
                        }
                    })),
                );
            }
        }
    }

    if !rows.is_empty() || !query.is_empty() {
        children.push(bar.into_any_element());
    }
    if total == 0 {
        let message = if !query.is_empty() {
            no_matches(search_text, loc)
        } else if !shell.playback_view().is_loaded() {
            loc.pick(
                "打开视频或音频后可以转写",
                "Open a video or audio file to transcribe.",
            )
            .to_owned()
        } else {
            loc.pick("还没有原文\n\n转写一段声音，或者在正文里摘录字幕，都会带着时间出现在这里。","No transcript yet\n\nTranscribe audio or quote a subtitle in the note to see it here with a timestamp.").to_owned()
        };
        children.push(
            list.child(div().p(px(14.)).text_color(t.text_muted).child(message))
                .into_any_element(),
        );
        return children;
    }
    let row_model = model.clone();
    #[cfg(any(debug_assertions, feature = "devtools"))]
    let controls = doc.controls.clone();
    let virtual_list = list.child(
        gpui::list(reader.list.clone(), move |position, _, _| {
            let Some(i) = hits
                .as_ref()
                .map_or(Some(position), |indices| indices.get(position).copied())
            else {
                return div().into_any_element();
            };
            let Some(row) = rows.get(i) else {
                return div().into_any_element();
            };
            let playing = Some(i) == active;
            let selected = !query.is_empty() && position == current;
            let ms = row.ms;
            let row_media = row.media.clone();
            let styled = StyledText::new(row.words.clone()).with_highlights(
                query.match_ranges(&row.words).into_iter().map(|range| {
                    (
                        range,
                        HighlightStyle {
                            color: Some(t.accent.into()),
                            font_weight: Some(gpui::FontWeight::BOLD),
                            ..Default::default()
                        },
                    )
                }),
            );
            let mut body = vstack(5.).flex_1().min_w_0().child(styled);
            if let Some(summary) = row.summary.clone() {
                body = body.child(text_label(summary, t.text_xs, t.text_muted));
            }
            let item = hstack(8.);
            #[cfg(any(debug_assertions, feature = "devtools"))]
            let item = {
                let controls = controls.clone();
                let can_insert = row.line.is_some();
                item.on_children_prepainted(move |bounds, window, _| {
                    if position == 0
                        && let Some(&time) = bounds.first()
                    {
                        controls.record("first-hit", time, window);
                    }
                    if can_insert && let Some(&button) = bounds.last() {
                        controls.record("insert", button, window);
                    }
                })
            };
            let mut item = item
                .id(stable_element_id(
                    "transcript-row",
                    (id.0, i, row.line, ms, &row.media),
                ))
                .group("transcript")
                .w_full()
                .items_start()
                .flex_none()
                .p(px(9.))
                .border_l_2()
                .border_color(if playing { t.accent } else { t.panel })
                .when(selected, |v| v.bg(t.hover))
                .hover(|v| v.bg(t.hover))
                .cursor_pointer()
                .child(text_label(
                    time(ms),
                    t.text_xs,
                    if playing { t.accent } else { t.text_muted },
                ))
                .child(body);
            if let Some(line_id) = row.line {
                let add = add_transcript_button(&row_model, id, line_id, selected, loc, t);
                item = item.child(add);
            }
            item.on_click(model_listener(&row_model, move |s, _, _, cx| {
                s.note_seek(id, ms, row_media.as_deref(), cx)
            }))
            .into_any_element()
        })
        .size_full(),
    );
    children.push(virtual_list.into_any_element());
    children
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_matches_both_draft_and_saved_titles_in_disk_order() {
        let records = [
            (Some("a"), "Résumé"),
            (None, "通用笔记"),
            (Some("b"), "Beta"),
        ]
        .map(|(key, title)| Record {
            key: key.map(str::to_owned),
            title: title.into(),
            modified: SystemTime::UNIX_EPOCH,
        });
        let hits = |query| {
            history_matches(
                &records,
                [(Some("b"), "RÉSUMÉ"), (None, "Notes")].into_iter(),
                query,
            )
        };
        assert_eq!(hits(""), None);
        assert_eq!(hits("résumé"), Some(vec![0, 2]));
        assert_eq!(hits("notes"), Some(vec![1]));
        assert_eq!(hits("通用"), Some(vec![1]));
        assert_eq!(hits("beta"), Some(vec![2]));
        assert_eq!(hits("unmatched"), Some(vec![]));
    }

    #[test]
    fn active_transcript_respects_media_and_the_last_equal_timestamp() {
        let rows = merge_transcript_rows(
            &[],
            vec![
                (2, Some("a".to_owned()), "1".to_owned()),
                (2, Some("a".to_owned()), "2".to_owned()),
                (2, Some("b".to_owned()), "3".to_owned()),
                (1, None, "4".to_owned()),
            ],
        );
        assert_eq!(active_row(&rows, None, 0), None);
        assert_eq!(active_row(&rows, Some("a"), 1), Some(0));
        assert_eq!(active_row(&rows, Some("a"), 2), Some(2));
        assert_eq!(active_row(&rows, Some("b"), u64::MAX), Some(3));
        assert_eq!(active_row(&rows, None, 3), Some(0));
    }

    #[test]
    fn merge_transcript_rows_deduplicates_in_linear_time_and_sorts_by_timestamp() {
        let lines: Vec<_> = (0..2_500_u64)
            .map(|i| {
                (
                    i,
                    notebook::Line {
                        ms: i * 1_000,
                        media: "m1".into(),
                        text: format!("Line {i}"),
                        summary: (i % 500 == 0).then(|| format!("Summary {i}")),
                    },
                )
            })
            .collect();
        let mut excerpts: Vec<(u64, Option<String>, String)> = (0..2_500_u64)
            .map(|i| (i * 1_000, Some("m1".into()), format!("Line {i}")))
            .collect();
        for i in 0..2_500_u64 {
            excerpts.push((i * 1_000 + 500, None, format!("Excerpt {i}")));
        }

        let start = std::time::Instant::now();
        let merged = merge_transcript_rows(&lines, excerpts);
        assert!(
            start.elapsed() < std::time::Duration::from_millis(200),
            "5k transcript merge took {:?}",
            start.elapsed()
        );
        assert_eq!(merged.len(), 5_000);
        assert!(merged.windows(2).all(|w| w[0].ms <= w[1].ms));
        assert_eq!(merged[0].words, "Line 0");
        assert_eq!(merged[0].line, Some(0));
        assert_eq!(merged[1].words, "Excerpt 0");
        assert_eq!(merged[1].line, None);
    }
}
