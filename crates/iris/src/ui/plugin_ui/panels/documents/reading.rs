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
    History,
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
    pub more: bool,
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
            more: false,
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
    bytes: usize,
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

fn history(root: PathBuf) -> std::io::Result<Vec<Record>> {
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
            "通用笔记".into()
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
                .unwrap_or_else(|| format!("媒体笔记 · {}", &name[..8]))
        };
        rows.push(Record {
            key: (name != "notes").then(|| name.to_string()),
            title,
            bytes: meta.len() as usize,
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
    pub(super) fn reader_key(&self) -> String {
        format!("{}:reader", self.key)
    }
    #[cfg(any(debug_assertions, feature = "devtools"))]
    pub(super) fn diagnostics(&self) -> String {
        let reader = self.info.local.as_ref().map(|file| &file.reader);
        format!(
            r#"{},"tab":"{:?}","history":{},"more":{},"hits":{},"manual":{}"#,
            self.notebook.diagnostics(),
            self.tab(),
            reader.map_or(0, |r| r.history.len()),
            reader.is_some_and(|r| r.more),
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
            return;
        }
        let key = doc.reader_key();
        let body = &self.text_inputs.form_fields[&doc.key];
        if body.marked_range.is_some() {
            return;
        }
        let mut reader = Reader {
            tab,
            ..Default::default()
        };
        if tab == Tab::Transcript {
            let weak = cx.weak_entity();
            reader.list.set_scroll_handler(move |_, _, cx| {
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
        if tab == Tab::History {
            let Some(dir) = fs_util::data_dir() else {
                return;
            };
            reader.loading = Some(cx.spawn(async move |this, cx| {
                let records = cx
                    .background_executor()
                    .spawn(async move { history(dir.join("notes")) })
                    .await;
                let _ = this.update(cx, |s, cx| {
                    if let Some(r) = s.note_reader(id) {
                        r.failed = records.is_err();
                        r.history = records.unwrap_or_default().into();
                        r.loading = None;
                        s.notify_ui(cx);
                    }
                });
            }));
        }
        if let Some(r) = self.note_reader(id) {
            *r = reader;
        }
        self.text_inputs.form_fields.insert(key, Default::default());
        self.drop_hidden_field();
        self.notify_ui(cx);
    }
}

pub(super) fn clock(shell: &WindowShell) -> String {
    time((shell.playback_view().state().time_pos * 1000.) as u64)
}
fn time(ms: u64) -> String {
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
    let tab = doc.tab();
    let mut children = vec![];
    if !doc.focus_mode || tab != Tab::Body {
        let mut tabs = hstack(3.)
            .w_full()
            .flex_none()
            .h(px(32.))
            .border_b_1()
            .border_color(t.line);
        for (dest, label) in [
            (Tab::Body, "笔记正文"),
            (Tab::Transcript, "转写原文"),
            (Tab::History, "历史笔记"),
        ] {
            tabs = tabs.child(
                tool(format!("note-{}-{dest:?}", id.0), label, tab == dest, t)
                    .flex_1()
                    .accent_when_selected(true)
                    .on_click(model_listener(model, move |s, _, _, cx| {
                        s.select_note_tab(id, dest, cx)
                    })),
            );
        }
        children.push(tabs.into_any_element());
    }
    if tab == Tab::Body {
        children.push(text_area(
            model,
            None,
            doc.info.surface,
            widget,
            window,
            width,
            cx,
        ));
        return children;
    }
    let shell = model.read(cx);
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
        if tab == Tab::History {
            "搜索笔记标题"
        } else {
            "搜索原文"
        },
        false,
        None,
    );
    let mut bar = hstack(6.).w_full().pt(px(5.)).pb(px(4.)).flex_none().child(
        div()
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
    let empty = |msg: &'static str| {
        div()
            .px(px(12.))
            .py(px(24.))
            .text_size(t.text_sm)
            .text_color(t.text_muted)
            .child(msg)
    };
    if tab == Tab::History {
        // Keep the disk snapshot shared. Only a non-empty search needs an
        // index, and a draft can match both its open title and the saved one.
        let records = reader.history.clone();
        let open_titles = shell.panels.docs.values().filter_map(|doc| {
            Some((
                doc.info.local.as_ref()?.media.as_deref(),
                doc.info.owner.as_str(),
            ))
        });
        let indices = history_matches(&records, open_titles, query);
        let count = indices.as_ref().map_or(records.len(), Vec::len);
        if query_changed || count != reader.list.item_count() {
            reader.list.reset(count);
        }
        bar = bar.child(text_label(format!("{count} 篇"), t.text_xs, t.text_dim));
        let list = if count == 0 {
            list.child(empty(if reader.loading.is_some() {
                "正在读取笔记…"
            } else if reader.failed {
                "无法读取笔记目录"
            } else if query.is_empty() {
                "保存后，笔记会按最近修改时间排列在这里。"
            } else {
                "没有匹配的笔记"
            }))
        } else {
            let rows = model.clone();
            let current = file.media.clone();
            list.child(
                gpui::list(reader.list.clone(), move |position, _, cx| {
                    let Some(record) = indices
                        .as_ref()
                        .map_or(Some(position), |hits| hits.get(position).copied())
                        .and_then(|index| records.get(index))
                    else {
                        return div().into_any_element();
                    };
                    let shell = rows.read(cx);
                    let open = shell.panels.docs.values().find(|d| {
                        d.info
                            .local
                            .as_ref()
                            .is_some_and(|note| note.media == record.key)
                    });
                    let title = open.map_or(&record.title, |d| &d.info.owner).clone();
                    let key = record.key.clone();
                    let selected = key == current;
                    let status = if selected {
                        "当前笔记"
                    } else if open.is_some_and(|d| d.dirty(shell)) {
                        "有未保存编辑"
                    } else if key.is_none() {
                        "通用笔记"
                    } else {
                        "媒体笔记"
                    };
                    let item = vstack(5.)
                        .id(stable_element_id("note-history", (id.0, &key)))
                        .w_full()
                        .flex_none()
                        .p(px(10.))
                        .rounded(t.radius_sm)
                        .when(selected, |d| d.bg(t.selected))
                        .hover(|d| d.bg(t.hover))
                        .cursor_pointer()
                        .child(ellipsis_text(title.clone()))
                        .child(div().text_xs().text_color(t.text_muted).child(format!(
                            "{status}   ·   {:.1} KB",
                            record.bytes as f64 / 1024.
                        )))
                        .on_click(model_listener(&rows, move |s, _, _, cx| {
                            s.open_note_file(title.clone(), key.clone(), cx)
                        }));
                    div().w_full().pb(px(4.)).child(item).into_any_element()
                })
                .size_full(),
            )
        };
        children.push(bar.into_any_element());
        children.push(list.into_any_element());
        return children;
    }

    let media = shell.note_media(id);
    let revisions = (doc.notebook.revision, doc.revision(shell));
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
        if active.is_some() {
            bar = bar.child(
                Button::ghost(("note-here", id.0), t)
                    .text_size(t.text_xs)
                    .text_color(t.accent)
                    .child(if reader.paused {
                        "回到播放".into()
                    } else {
                        time(now)
                    })
                    .on_click(model_listener(model, move |s, _, _, cx| {
                        if let Some(r) = s.note_reader(id) {
                            r.paused = false;
                            r.target.set(None);
                            s.notify_ui(cx);
                        }
                    })),
            );
        }
    } else {
        bar = bar.child(text_label(
            if total == 0 {
                "0 条".to_owned()
            } else {
                format!("{}/{total}", current + 1)
            },
            t.text_xs,
            t.text_muted,
        ));
        if total > 1 {
            for (label, index) in [
                ("↑", (current + total - 1) % total),
                ("↓", (current + 1) % total),
            ] {
                bar = bar.child(
                    tool(format!("hit-{}-{label}", id.0), label, false, t).on_click(
                        model_listener(model, move |s, _, _, cx| {
                            if let Some(reader) = s.note_reader(id) {
                                reader.hit.set(index);
                                reader.list.scroll_to(ListOffset {
                                    item_ix: index,
                                    offset_in_item: px(0.),
                                });
                                s.notify_ui(cx);
                            }
                        }),
                    ),
                );
            }
        }
    }

    children.push(bar.into_any_element());
    if total == 0 {
        children.push(
            list.child(empty(if !query.is_empty() {
                "没有匹配的原文"
            } else if !shell.playback_view().is_loaded() {
                "打开媒体后，可在这里转写声音或查看带时间的摘录。"
            } else {
                "在正文中摘录字幕，或使用下方的本机转写。点击原文可回放对应片段。"
            }))
            .into_any_element(),
        );
        return children;
    }

    let row_model = model.clone();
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
            let mut top = hstack(6.)
                .w_full()
                .child(text_label(
                    time(ms),
                    t.text_xs,
                    if playing { t.accent } else { t.text_muted },
                ))
                .child(div().flex_1());
            if let Some(line_id) = row.line {
                top = top.child(
                    tool(
                        stable_element_id("insert-transcript", (id.0, line_id)),
                        "加入笔记",
                        false,
                        t,
                    )
                    .on_click(model_listener(
                        &row_model,
                        move |s, _, _, cx| {
                            cx.stop_propagation();
                            s.insert_transcript(id, line_id, cx);
                        },
                    )),
                );
            }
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
            let mut item = vstack(4.)
                .id(stable_element_id(
                    "transcript-row",
                    (id.0, i, row.line, ms, &row.media),
                ))
                .w_full()
                .flex_none()
                .p(px(9.))
                .rounded(t.radius_sm)
                .when(playing, |d| d.bg(t.selected).text_color(t.accent))
                .when(selected, |d| {
                    d.border_l_2().border_color(t.accent).bg(t.hover)
                })
                .hover(|d| d.bg(t.hover))
                .cursor_pointer()
                .child(top)
                .child(styled);
            if let Some(summary) = row.summary.clone() {
                item = item.child(text_label(summary, t.text_xs, t.text_muted));
            }
            div()
                .w_full()
                .pb(px(4.))
                .child(
                    item.on_click(model_listener(&row_model, move |s, _, _, cx| {
                        s.note_seek(id, ms, row_media.as_deref(), cx)
                    })),
                )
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
            bytes: 0,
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
