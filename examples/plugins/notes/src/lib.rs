//! One local notebook shared by the windows of this plugin instance. Serialize
//! writes and reject outdated editors instead of overwriting a different window.
use iris_plugin_sdk::{
    api::{
        Widget,
        v2::{
            ErrorCode, HostCommand as Cmd, HostEvent as Event, Id, WireU64,
            task_result::{StoreRead, StoreWrite},
        },
    },
    client::{Host, completed},
    ops,
    serde_json::Value,
    ui::{self, DockPanel, Document, TextEdit, TextSubmitOutcome as Outcome},
    window::WindowMap,
};
#[derive(Default)]
pub struct Notes {
    windows: WindowMap<Notebook>,
    epoch: u64,
    writer: Option<(Id, Id)>,
}
#[derive(Default)]
struct Notebook {
    session: Option<Id>,
    read: Option<(Id, u64)>,
    epoch: Option<u64>,
    save: Option<(Id, Id, WireU64)>,
}
const KEY: &str = "notebook";
impl Notes {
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
        }
        let Some(note) = self.windows.get_mut(&window) else {
            return Ok(vec![]);
        };
        let mut commands = Vec::new();
        match *body {
            Event::DockPanelOpened { mount_id, .. } => {
                commands.push(
                    DockPanel::new(mount_id, WireU64(1))
                        .widget(
                            Document::editor("body", "scratch")
                                .label("我的笔记")
                                .placeholder("记录想法，按 ⌘ / Ctrl + Enter 提交")
                                .fill()
                                .build(),
                        )
                        .widget(Widget::ButtonGroup {
                            buttons: vec![
                                ui::button_spec("插入分隔线", "divider", false),
                                ui::button_spec("使用说明", "help", false),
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
                if let Some((id, delivery, rev)) = note.save.take() {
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
            Event::DockPanelAction {
                id,
                editor: Some(e),
                ..
            } if id == "divider" => {
                commands.push(ui::write_text(
                    host,
                    e.session_id,
                    Id(1),
                    e.revision,
                    "\n─────\n",
                    |text_blob| TextEdit::InsertAtSelection { text_blob },
                )?);
            }
            Event::DockPanelAction { id, .. } if id == "help" => {
                let help = Document::form(
                    "try",
                    concat!(
                        "在此试写多行文字，关闭后不保存。\n",
                        "便笺保存在本机，最多 24 KiB。\n",
                        "其他窗口已更改时，请先复制草稿，再重新打开。"
                    ),
                )
                .label("试写区")
                .rows(5)
                .build();
                let modal = ui::ModalBuilder::new("help", "便笺使用说明")
                    .widget(help)
                    .submit_label("完成")
                    .build();
                commands.push(Cmd::OpenModal {
                    modal: Box::new(modal),
                });
            }
            Event::ModalSubmit { id, .. } | Event::ModalCancel { id } => {
                commands.push(ui::close_modal(Some(id)))
            }
            _ => {}
        }
        Ok(commands)
    }
}
iris_plugin_sdk::export_typed_plugin!(Notes, |app, event| app
    .event(event, &mut iris_plugin_sdk::client::WasmHost));

#[cfg(test)]
mod tests {
    use super::*;
    use iris_plugin_sdk::{
        api::{TextSubmitCause, TextSurface},
        serde_json::json,
        testing::{MockHost, completed_err, completed_ok, scoped_event},
    };
    fn send(app: &mut Notes, h: &mut MockHost, win: u64, event: Event<Value>) -> Vec<Cmd> {
        app.event(scoped_event(win, Default::default(), event), h)
            .unwrap()
    }
    fn ready(win: u64) -> Event<Value> {
        Event::TextAreaReady {
            session_id: Id(win),
            field_id: "body".into(),
            document_id: "scratch".into(),
            surface: TextSurface::DockPanel { mount_id: Id(9) },
        }
    }
    fn submit(win: u64) -> Event<Value> {
        Event::TextAreaSubmit {
            session_id: Id(win),
            delivery_id: Id(31),
            revision: WireU64(2),
            cause: TextSubmitCause::Submit,
            text_blob: Id(72),
        }
    }
    #[test]
    fn never_acknowledge_a_queued_or_failed_write() {
        let (mut app, mut h) = (Notes::default(), MockHost::default());
        for win in [1, 2] {
            send(&mut app, &mut h, win, ready(win));
            let (op, _) = h.pop();
            let out = send(
                &mut app,
                &mut h,
                win,
                completed_ok(op, json!({"store_value":"一\n二"})),
            );
            assert!(matches!(out[0], Cmd::WriteTextArea { .. }));
        }
        for success in [false, true] {
            h.insert_blob(Id(72), "新笔记".as_bytes());
            assert!(send(&mut app, &mut h, 1, submit(1)).is_empty());
            let (op, _) = h.pop();
            let reply = if success {
                completed_ok(op, json!({"stored":true}))
            } else {
                completed_err(op, ErrorCode::IoError, None)
            };
            let out = send(&mut app, &mut h, 1, reply);
            assert!(
                matches!(out[0],Cmd::ResolveTextAreaSubmit{outcome,..} if (outcome==Outcome::Accepted)==success)
            );
        }
        h.insert_blob(Id(72), vec![1]);
        assert!(matches!(
            send(&mut app, &mut h, 2, submit(2))[0],
            Cmd::ResolveTextAreaSubmit {
                outcome: Outcome::Rejected,
                ..
            }
        ));
    }
    #[test]
    fn failed_read_does_not_seed_an_empty_notebook() {
        let (mut app, mut h) = (Notes::default(), MockHost::default());
        send(&mut app, &mut h, 1, ready(1));
        let (op, _) = h.pop();
        assert!(
            send(
                &mut app,
                &mut h,
                1,
                completed_err(op, ErrorCode::IoError, None)
            )
            .is_empty()
        );
    }

    #[test]
    fn context_reset_and_shutdown_release_writer_lock_for_sibling_windows() {
        use iris_plugin_sdk::api::v2::Generation;

        let (mut app, mut h) = (Notes::default(), MockHost::default());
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

        for win in [1, 2] {
            app.event(scoped_event(win, gen1, ready(win)), &mut h)
                .unwrap();
            let (op, _) = h.pop();
            app.event(
                scoped_event(win, gen1, completed_ok(op, json!({"store_value":"init"}))),
                &mut h,
            )
            .unwrap();
        }

        // Window 1 starts an in-flight write, holding `self.writer`.
        h.insert_blob(Id(72), "w1".as_bytes());
        assert!(
            app.event(scoped_event(1, gen1, submit(1)), &mut h)
                .unwrap()
                .is_empty()
        );
        let (_write_op, _) = h.pop();

        // Media/seek-only advance on window 1 does NOT release the in-flight write lock.
        app.event(
            scoped_event(
                1,
                gen_seek,
                Event::StateChanged {
                    generation: gen_seek,
                    snapshot: Default::default(),
                },
            ),
            &mut h,
        )
        .unwrap();
        h.insert_blob(Id(72), "w2-blocked".as_bytes());
        assert!(matches!(
            app.event(scoped_event(2, gen1, submit(2)), &mut h)
                .unwrap()
                .as_slice(),
            [Cmd::ResolveTextAreaSubmit {
                outcome: Outcome::Rejected,
                ..
            }]
        ));

        // Context generation advance on window 1 revokes its write, releases `self.writer`,
        // and bumps `self.epoch` so sibling window 2 can reload and save.
        app.event(
            scoped_event(
                1,
                gen2,
                Event::StateChanged {
                    generation: gen2,
                    snapshot: Default::default(),
                },
            ),
            &mut h,
        )
        .unwrap();
        assert!(app.writer.is_none());

        app.event(scoped_event(2, gen1, ready(2)), &mut h).unwrap();
        let (op, _) = h.pop();
        let init = app
            .event(
                scoped_event(2, gen1, completed_ok(op, json!({"store_value":"latest"}))),
                &mut h,
            )
            .unwrap();
        assert!(matches!(init.as_slice(), [Cmd::WriteTextArea { .. }]));
        h.insert_blob(Id(72), "w2-saved".as_bytes());
        assert!(
            app.event(scoped_event(2, gen1, submit(2)), &mut h)
                .unwrap()
                .is_empty()
        );
        let (op2, _) = h.pop();
        let accepted = app
            .event(
                scoped_event(2, gen1, completed_ok(op2, json!({"stored":true}))),
                &mut h,
            )
            .unwrap();
        assert!(matches!(
            accepted.as_slice(),
            [Cmd::ResolveTextAreaSubmit {
                outcome: Outcome::Accepted,
                ..
            }]
        ));

        // Shutdown clears all windows and writer locks cleanly.
        assert!(app.event(Event::Shutdown, &mut h).unwrap().is_empty());
        assert!(app.writer.is_none());
        assert_eq!(app.epoch, 0);
    }
}
