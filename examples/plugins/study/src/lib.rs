//! One local notebook shared by the windows of this plugin instance. Serialize
//! writes and reject outdated editors instead of overwriting a different window.
use iris_plugin_sdk::{
    api::{
        Widget,
        v2::{
            DeliveryOutcome, ErrorCode, HostCommand as Cmd, HostEvent as Event, Id, WireU64,
            task_result::{StoreRead, StoreWrite},
        },
    },
    client::{Host, completed},
    ops,
    serde_json::Value,
    ui::{self, DockPanel, Document, MarkdownOptions, TextSubmitOutcome as Outcome},
    window::WindowMap,
};
#[derive(Default)]
pub struct Study {
    windows: WindowMap<Notebook>,
    epoch: u64,
    writer: Option<(Id, Id)>,
    append: Option<Append>,
}

struct Append {
    delivery: Id,
    stage: AppendStage,
}
enum AppendStage {
    Reading(String),
    Writing,
}
#[derive(Default)]
struct Notebook {
    session: Option<Id>,
    read: Option<(Id, u64)>,
    epoch: Option<u64>,
    save: Option<(Id, Id, WireU64)>,
}
const KEY: &str = "notebook";
impl Study {
    pub fn event(
        &mut self,
        event: Event<Value>,
        host: &mut impl Host,
    ) -> Result<Vec<Cmd>, ErrorCode> {
        let Event::Window {
            window,
            generation,
            body,
        } = event
        else {
            match event {
                Event::WindowClosed { window } => {
                    self.windows.remove(window);
                    if self.writer.is_some_and(|w| w.0 == window) {
                        self.epoch += 1;
                        self.writer = None;
                        self.append = None;
                    }
                }
                Event::Shutdown => *self = Self::default(),
                _ => {}
            }
            return Ok(vec![]);
        };
        let mut context_reset = false;
        self.windows.route(
            window,
            generation,
            |note, old, next| {
                if old.context != next.context {
                    *note = Notebook::default();
                    context_reset = true;
                }
            },
            |_| {},
        );
        if context_reset && self.writer.is_some_and(|w| w.0 == window) {
            self.epoch += 1;
            self.writer = None;
            self.append = None;
        }
        // Never replace an editor with unsaved local changes.
        let editing = self.windows.values().any(|n| n.session.is_some());
        let Some(note) = self.windows.get_mut(&window) else {
            return Ok(vec![]);
        };
        let mut commands = Vec::new();
        match *body {
            Event::ReceiveText {
                delivery_id,
                contract,
                text,
                ..
            } => {
                if contract.id != "notes.append"
                    || contract.version != 1
                    || self.writer.is_some()
                    || editing
                    || text.trim().is_empty()
                {
                    commands.push(ui::resolve_delivery(delivery_id, DeliveryOutcome::Rejected));
                } else if let Ok(op) = ops::state_read(host, KEY) {
                    self.writer = Some((window, op));
                    self.append = Some(Append {
                        delivery: delivery_id,
                        stage: AppendStage::Reading(text),
                    });
                } else {
                    commands.push(ui::resolve_delivery(delivery_id, DeliveryOutcome::Failed));
                }
            }
            Event::DockPanelOpened { mount_id, .. } => {
                commands.push(
                    DockPanel::new(mount_id, WireU64(1))
                        .widget(
                            Document::editor("body", "study")
                                .label("课堂笔记")
                                .placeholder("写下笔记，或输入 / 选择格式")
                                .markdown_with(MarkdownOptions {
                                    time_links: true,
                                    video_frame: true,
                                    subtitle_cue: true,
                                    transcription: true,
                                })
                                .fill()
                                .build(),
                        )
                        .widget(Widget::ButtonGroup {
                            buttons: vec![
                                ui::button_spec("上一帧", "back", false),
                                ui::button_spec("下一帧", "forward", false),
                                ui::button_spec("上一句", "prev-sub", false),
                                ui::button_spec("下一句", "next-sub", false),
                            ],
                        })
                        .build_command(),
                );
            }
            Event::TextAreaReady { session_id, .. } => {
                note.session = Some(session_id);
                note.epoch = None;
                note.read = ops::state_read(host, KEY).ok().map(|op| (op, self.epoch));
            }
            Event::TextAreaClosed { session_id } if note.session == Some(session_id) => {
                note.session = None;
                note.read = None;
                note.epoch = None;
            }
            Event::Completed {
                operation_id,
                result,
                ..
            } if note.read.is_some_and(|(op, _)| op == operation_id) => {
                let (_, epoch) = note.read.take().unwrap();
                if let (Some(id), Ok(read)) = (note.session, completed::<StoreRead>(result))
                    && self.writer.is_none()
                    && epoch == self.epoch
                {
                    let value = read.store_value.unwrap_or_default();
                    commands.push(ui::initialize_text(host, id, operation_id, &value)?);
                    note.epoch = Some(epoch);
                }
            }
            Event::TextAreaSubmit {
                session_id,
                delivery_id,
                revision,
                text_blob,
                ..
            } => {
                // Consume the attachment even on rejection. 24 KiB of LF/tab/UTF-8 text fits
                // the 48 KiB state value limit and leaves headroom for JSON escaping.
                let text = ui::take_text(host, text_blob)?;
                if note.session == Some(session_id)
                    && note.epoch == Some(self.epoch)
                    && self.writer.is_none()
                    && text.len() <= 24 * 1024
                    && let Ok(op) = ops::state_write(host, KEY, Some(text))
                {
                    self.writer = Some((window, op));
                    note.save = Some((session_id, delivery_id, revision));
                } else {
                    commands.push(ui::resolve_text(
                        session_id,
                        delivery_id,
                        revision,
                        Outcome::Rejected,
                    ));
                }
            }
            Event::Completed {
                operation_id,
                result,
                ..
            } if self.writer == Some((window, operation_id)) => {
                self.writer = None;
                if let Some(Append { delivery, stage }) = self.append.take() {
                    let outcome = match stage {
                        AppendStage::Reading(text) => {
                            if let Ok(read) = completed::<StoreRead>(result)
                                && !editing
                            {
                                let mut next = read.store_value.unwrap_or_default();
                                if !next.is_empty() {
                                    next.push_str("\n\n");
                                }
                                // Treat received text as a literal Markdown code block.
                                for line in text.lines() {
                                    next.push_str("    ");
                                    next.push_str(line);
                                    next.push('\n');
                                }
                                if next.len() <= 24 * 1024
                                    && let Ok(op) = ops::state_write(host, KEY, Some(next))
                                {
                                    self.writer = Some((window, op));
                                    self.append = Some(Append {
                                        delivery,
                                        stage: AppendStage::Writing,
                                    });
                                    return Ok(commands);
                                }
                            }
                            DeliveryOutcome::Failed
                        }
                        AppendStage::Writing => {
                            self.epoch += 1;
                            if completed::<StoreWrite>(result).is_ok_and(|w| w.stored) {
                                DeliveryOutcome::Completed
                            } else {
                                DeliveryOutcome::Unknown
                            }
                        }
                    };
                    commands.push(ui::resolve_delivery(delivery, outcome));
                } else if let Some((id, delivery, rev)) = note.save.take() {
                    let ok = completed::<StoreWrite>(result).is_ok_and(|w| w.stored);
                    if ok {
                        self.epoch += 1;
                        if note.session == Some(id) {
                            note.epoch = Some(self.epoch);
                        }
                    }
                    commands.push(ui::resolve_text(
                        id,
                        delivery,
                        rev,
                        if ok {
                            Outcome::Accepted
                        } else {
                            Outcome::Rejected
                        },
                    ));
                }
            }
            Event::DockPanelAction { id, .. } => match id.as_str() {
                "back" => commands.push(ui::playback::frame_back_step()),
                "forward" => commands.push(ui::playback::frame_step()),
                "prev-sub" => commands.push(ui::playback::sub_seek_prev()),
                "next-sub" => commands.push(ui::playback::sub_seek_next()),
                _ => {}
            },
            _ => {}
        }
        Ok(commands)
    }
}
iris_plugin_sdk::export_typed_plugin!(Study, |app, event| app
    .event(event, &mut iris_plugin_sdk::client::WasmHost));

#[cfg(test)]
mod tests {
    use super::*;
    use iris_plugin_sdk::{
        api::v2::{DeliveryContract, task::Task},
        serde_json::json,
        testing::{MockHost, completed_err, completed_ok},
    };
    fn window(body: Event<Value>) -> Event<Value> {
        Event::Window {
            window: Id(7),
            generation: Default::default(),
            body: Box::new(body),
        }
    }
    fn receive() -> Event<Value> {
        window(Event::ReceiveText {
            delivery_id: Id(1),
            sender: "example.minutes".into(),
            contract: DeliveryContract {
                id: "notes.append".into(),
                version: 1,
            },
            text: "Sample".into(),
        })
    }
    #[test]
    fn append_preserves_existing_notes_and_acknowledges_after_storage() {
        let mut app = Study::default();
        let mut host = MockHost::default();
        assert!(app.event(receive(), &mut host).unwrap().is_empty());
        let (read, Task::StateRead { .. }) = host.pop() else {
            panic!()
        };
        let event = window(completed_ok(read, json!({"store_value":"Old"})));
        assert!(app.event(event, &mut host).unwrap().is_empty());
        let (write, Task::StateWrite { value: Some(v), .. }) = host.pop() else {
            panic!()
        };
        assert_eq!(v, "Old\n\n    Sample\n");
        let out = app
            .event(
                window(completed_ok(write, json!({"stored":true}))),
                &mut host,
            )
            .unwrap();
        assert!(matches!(
            out.as_slice(),
            [Cmd::ResolveDelivery {
                delivery_id: Id(1),
                outcome: DeliveryOutcome::Completed
            }]
        ));
        app.event(receive(), &mut host).unwrap();
        let (read, _) = host.pop();
        let out = app
            .event(
                window(completed_err(read, ErrorCode::Internal, None)),
                &mut host,
            )
            .unwrap();
        assert!(matches!(
            out.as_slice(),
            [Cmd::ResolveDelivery {
                outcome: DeliveryOutcome::Failed,
                ..
            }]
        ));
        assert!(host.tasks.is_empty());
    }

    #[test]
    fn context_reset_and_shutdown_release_in_flight_append_for_sibling_windows() {
        use iris_plugin_sdk::api::v2::Generation;

        let mut app = Study::default();
        let mut host = MockHost::default();
        let gen1 = Generation {
            media: Id(1),
            seek: Id(0),
            context: Id(1),
        };
        let gen_seek = Generation {
            media: Id(2),
            seek: Id(1),
            context: Id(1),
        };
        let gen2 = Generation {
            media: Id(2),
            seek: Id(1),
            context: Id(2),
        };
        let deliver = |win: u64, generation: Generation, id: u64| Event::Window {
            window: Id(win),
            generation,
            body: Box::new(Event::ReceiveText {
                delivery_id: Id(id),
                sender: "example.minutes".into(),
                contract: DeliveryContract {
                    id: "notes.append".into(),
                    version: 1,
                },
                text: "Note".into(),
            }),
        };

        // Window 1 begins an append (holding `writer` + `append`).
        assert!(
            app.event(deliver(1, gen1, 1), &mut host)
                .unwrap()
                .is_empty()
        );
        let (_read_op, _) = host.pop();

        // Media/seek-only advance preserves the in-flight append so sibling window 2 is rejected.
        app.event(
            Event::Window {
                window: Id(1),
                generation: gen_seek,
                body: Box::new(Event::StateChanged {
                    generation: gen_seek,
                    snapshot: Default::default(),
                }),
            },
            &mut host,
        )
        .unwrap();
        let blocked = app.event(deliver(2, gen1, 2), &mut host).unwrap();
        assert!(matches!(
            blocked.as_slice(),
            [Cmd::ResolveDelivery {
                delivery_id: Id(2),
                outcome: DeliveryOutcome::Rejected,
            }]
        ));

        // Context generation advance on window 1 releases `writer` + `append`, unblocking window 2.
        app.event(
            Event::Window {
                window: Id(1),
                generation: gen2,
                body: Box::new(Event::StateChanged {
                    generation: gen2,
                    snapshot: Default::default(),
                }),
            },
            &mut host,
        )
        .unwrap();
        assert!(app.writer.is_none() && app.append.is_none());
        assert!(
            app.event(deliver(2, gen1, 3), &mut host)
                .unwrap()
                .is_empty()
        );
        let (read_op, Task::StateRead { .. }) = host.pop() else {
            panic!("expected window 2 append read")
        };
        assert!(read_op.0 > 0);

        // Shutdown clears all windows, writer and append state cleanly.
        assert!(app.event(Event::Shutdown, &mut host).unwrap().is_empty());
        assert!(app.writer.is_none() && app.append.is_none() && app.epoch == 0);
    }
}
