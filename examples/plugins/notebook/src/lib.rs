//! Notes on shareable media are stored in the plugin's private host state.
//! When the host withholds the media URI, notes live only in this session.
#[path = "../../shared/support.rs"]
mod demo;
#[path = "../../shared/playback.rs"]
mod playback;
mod storage;

use demo::Rows;
use iris_plugin_sdk::{
    api::{
        content::{CollectionRow, ContentAction, ContentScope},
        v2::{Generation, HostCommand, HostEvent, WireU64},
    },
    client::Host,
    serde_json::Value,
    ui::{self, SectionBuilder, SidebarBuilder},
    window::WindowMap,
};

#[derive(Default)]
struct Session {
    generation: Generation,
    storage: storage::Storage,
    position: Option<f64>,
    query: String,
    query_id: u64,
    closed: bool,
    rows: Rows,
}

impl Session {
    fn data_key(&self) -> String {
        format!("search-{}", self.query_id)
    }

    fn panel(&self) -> HostCommand {
        let panel = SidebarBuilder::new("时间笔记");
        if self.closed {
            return panel
                .section(SectionBuilder::new("当前媒体").button(
                    "重新打开笔记",
                    "reopen",
                    None,
                    true,
                ))
                .into_command();
        }
        let mut controls = SectionBuilder::new(self.storage.label()).widget(demo::editor(
            &playback::draft_key(self.generation, "note"),
            "save",
            "记录当前播放位置…",
        ));
        if self.storage.can_reload() {
            controls = controls.button("重新读取并核对", "reload", None, false);
        }
        panel
            .section(
                SectionBuilder::new("")
                    .input(
                        "query",
                        None,
                        &self.query,
                        "输入关键词，留空显示全部",
                        Some("search".into()),
                    )
                    .widget(ui::collection(
                        "notes",
                        self.data_key(),
                        ContentScope::Media,
                    )),
            )
            .section(controls.button("合上笔记", "close", None, false))
            .into_command()
    }

    fn results(&self) -> Vec<CollectionRow> {
        let mut notes = self
            .storage
            .notes
            .iter()
            .filter(|n| n.text.contains(&self.query))
            .collect::<Vec<_>>();
        notes.sort_by(|a, b| {
            a.seconds
                .total_cmp(&b.seconds)
                .then_with(|| a.key.cmp(&b.key))
        });
        notes
            .into_iter()
            .map(|note| CollectionRow {
                key: note.key.clone(),
                revision: WireU64(1),
                widgets: vec![playback::timestamp(note.seconds, &note.text)],
            })
            .collect()
    }

    fn save(&mut self, host: &mut impl Host, action: ContentAction) -> Vec<HostCommand> {
        let Some(seconds) = self.position else {
            return vec![ui::content_result(
                &action,
                ui::ContentOutcome::Rejected,
                Some("请先打开媒体".into()),
            )];
        };
        if self.closed || action.action_id != "save" {
            return demo::rejected(&action);
        }
        let Some(text) = demo::submission(&action, &playback::draft_key(self.generation, "note"))
        else {
            return demo::rejected(&action);
        };
        if let Some(receipt) = self.storage.save(host, &action, seconds, text) {
            let mut out = vec![receipt];
            out.extend(self.rows.refresh());
            out
        } else if self.storage.writing(action.invocation_id) {
            vec![self.panel()]
        } else {
            demo::rejected(&action)
        }
    }

    fn event(&mut self, host: &mut impl Host, event: HostEvent<Value>) -> Vec<HostCommand> {
        self.position = playback::position(&event).or(self.position);
        let loading = match &event {
            HostEvent::WindowOpened {
                snapshot: Some(snapshot),
            }
            | HostEvent::Command {
                snapshot: Some(snapshot),
                ..
            }
            | HostEvent::MediaOpened { snapshot, .. }
            | HostEvent::StateChanged { snapshot, .. } => snapshot
                .uri
                .as_deref()
                .is_some_and(|uri| self.storage.open(uri, host)),
            _ => false,
        };
        match event {
            HostEvent::WindowOpened { .. }
            | HostEvent::MediaOpened { .. }
            | HostEvent::PresetActivated => vec![self.panel()],
            HostEvent::StateChanged { .. } if loading => vec![self.panel()],
            HostEvent::Command { id, .. } if id == "open_panel" => {
                self.closed = false;
                self.storage.reload(host);
                demo::open(self.panel())
            }
            HostEvent::Action { id, value, .. } => {
                match id.as_str() {
                    "search" => {
                        let query = value.unwrap_or_default();
                        if self.query != query && query.len() <= 512 {
                            self.query = query;
                            self.query_id += 1;
                        }
                    }
                    "close" => self.closed = true,
                    "reopen" | "reload" => {
                        self.closed = false;
                        self.storage.reload(host);
                    }
                    _ => {}
                }
                vec![self.panel()]
            }
            HostEvent::Completed {
                operation_id,
                result,
                ..
            } => {
                if let Some(mut out) = self.storage.finish(host, operation_id, result) {
                    if !self.closed {
                        out.push(self.panel());
                        out.extend(self.rows.refresh());
                    }
                    out
                } else {
                    vec![]
                }
            }
            HostEvent::ContentAction { action } => self.save(host, action),
            HostEvent::CollectionRead { request }
                if !self.closed && request.data_key == self.data_key() =>
            {
                vec![self.rows.read(&request, self.results())]
            }
            _ => vec![],
        }
    }
}

#[derive(Default)]
pub struct Notebook {
    windows: WindowMap<Session>,
}

impl Notebook {
    pub fn event(&mut self, host: &mut impl Host, event: HostEvent<Value>) -> Vec<HostCommand> {
        demo::route(
            &mut self.windows,
            event,
            ContentScope::Media,
            |s, generation, e| {
                s.generation = generation;
                s.event(host, e)
            },
        )
    }
}

iris_plugin_sdk::export_typed_plugin!(Notebook, |plugin, event| Ok(
    plugin.event(&mut iris_plugin_sdk::client::WasmHost, event)
));

#[cfg(test)]
mod tests {
    use super::*;
    use iris_plugin_sdk::{
        api::{
            Widget,
            content::TextAction,
            v2::{Generation, Id},
        },
        testing::scoped_event,
    };

    use iris_plugin_sdk::testing::MockHost;
    #[test]
    fn reopen_search_and_seek_are_scoped_to_the_current_window_and_media() {
        let mut app = Notebook::default();
        let mut host = MockHost::default();
        let mut generation = Generation {
            media: Id(2),
            ..Generation::default()
        };
        let tick = |generation, position| HostEvent::Tick {
            generation,
            position,
            duration: 60.,
            paused: false,
        };
        let control = |id: &str| HostEvent::Action {
            id: id.into(),
            value: Some("日出".into()),
            snapshot: None,
        };
        for (id, text) in [(1, "日出"), (2, "云层")] {
            app.event(
                &mut host,
                scoped_event(1, generation, tick(generation, id as f64 + 0.25)),
            );
            app.event(
                &mut host,
                scoped_event(
                    1,
                    generation,
                    HostEvent::ContentAction {
                        action: demo::submit(id, "save", "c0-m2-note", text),
                    },
                ),
            );
        }
        app.event(&mut host, scoped_event(1, generation, control("close")));
        assert!(app.windows[&Id(1)].closed);
        generation.seek = Id(3);
        app.event(&mut host, scoped_event(1, generation, control("reopen")));
        app.event(&mut host, scoped_event(1, generation, control("search")));
        let session = &app.windows[&Id(1)];
        assert_eq!(session.storage.notes.len(), 2);
        let results = session.results();
        assert_eq!(results.len(), 1);
        let Widget::RichText { content, .. } = &results[0].widgets[0] else {
            panic!()
        };
        assert_eq!(
            content.spans().next().unwrap().action,
            Some(TextAction::Seek { seconds: 1.25 })
        );
        app.event(&mut host, scoped_event(2, generation, control("reopen")));
        assert!(app.windows[&Id(2)].storage.notes.is_empty());
        generation.media = Id(4);
        app.event(
            &mut host,
            scoped_event(1, generation, tick(generation, 0.0)),
        );
        let rejected = app.event(
            &mut host,
            scoped_event(
                1,
                generation,
                HostEvent::ContentAction {
                    action: demo::submit(3, "save", "c0-m2-note", "旧媒体草稿"),
                },
            ),
        );
        assert!(matches!(
            rejected[0],
            HostCommand::ContentResult {
                outcome: ui::ContentOutcome::Rejected,
                ..
            }
        ));
        assert!(app.windows[&Id(1)].storage.notes.is_empty());
    }

    #[test]
    fn seeked_event_updates_saved_note_timestamp_while_paused() {
        let mut app = Notebook::default();
        let mut host = MockHost::default();
        let mut generation = Generation {
            media: Id(5),
            ..Generation::default()
        };
        app.event(
            &mut host,
            scoped_event(
                1,
                generation,
                HostEvent::Tick {
                    generation,
                    position: 0.25,
                    duration: 30.0,
                    paused: true,
                },
            ),
        );
        generation.seek = Id(1);
        app.event(
            &mut host,
            scoped_event(
                1,
                generation,
                HostEvent::Seeked {
                    generation,
                    position: 12.5,
                },
            ),
        );
        app.event(
            &mut host,
            scoped_event(
                1,
                generation,
                HostEvent::ContentAction {
                    action: demo::submit(9, "save", "c0-m5-note", "暂停后定位"),
                },
            ),
        );
        let results = app.windows[&Id(1)].results();
        assert_eq!(results.len(), 1);
        let Widget::RichText { content, .. } = &results[0].widgets[0] else {
            panic!()
        };
        assert_eq!(
            content.spans().next().unwrap().action,
            Some(TextAction::Seek { seconds: 12.5 })
        );
    }
}
