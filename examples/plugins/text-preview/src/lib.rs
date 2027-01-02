//! Offline example. One read-only output in a panel and a separate sidebar document.
use iris_plugin_sdk::{
    api::{
        TextSurface, Widget,
        v2::{ErrorCode, HostCommand as Cmd, HostEvent as Event, Id, WireU64},
    },
    client::Host,
    serde_json::Value,
    ui::{self, DockPanel, Document, SectionBuilder, SidebarBuilder, TextEdit, TextWriteResult},
    window::WindowMap,
};
const START: &str = "逐段输出预览\n点击“追加”生成一段模拟文字。";
const DRAFT: &str = "\n[草稿] 下一步是整理讨论内容。";
const FINAL: &str = "\n[已确认] 周五前整理讨论内容。";
#[derive(Default)]
pub struct Preview {
    windows: WindowMap<Output>,
}
#[derive(Default)]
struct Output {
    session: Option<Id>,
    revision: WireU64,
    size: usize,
    tail: usize,
    pending: Option<(Id, usize, usize)>,
    request: u64,
}
impl Preview {
    pub fn event(&mut self, e: Event<Value>, host: &mut impl Host) -> Result<Vec<Cmd>, ErrorCode> {
        let Event::Window {
            window,
            generation,
            body,
        } = e
        else {
            match e {
                Event::WindowClosed { window } => {
                    self.windows.remove(window);
                }
                Event::Shutdown => {
                    self.windows.clear();
                }
                _ => {}
            }
            return Ok(vec![]);
        };
        self.windows.route(
            window,
            generation,
            |output, old, next| {
                if old.context != next.context {
                    *output = Output::default();
                }
            },
            |_| {},
        );
        let Some(s) = self.windows.get_mut(&window) else {
            return Ok(vec![]);
        };
        let mut out = vec![];
        match *body {
            Event::DockPanelOpened { mount_id, .. } => {
                out.push(
                    DockPanel::new(mount_id, WireU64(1))
                        .widget(Widget::ButtonGroup {
                            buttons: vec![
                                ui::button_spec("追加", "append", true),
                                ui::button_spec("修订末段", "revise", false),
                                ui::button_spec("重置", "reset", false),
                            ],
                        })
                        .widget(
                            Document::read_only("output", "preview")
                                .label("模拟记录")
                                .fill()
                                .follow_tail(true)
                                .build(),
                        )
                        .build_command(),
                );
            }
            Event::WindowOpened { .. } => out.push(Cmd::SetSidebar {
                panel: Some(Box::new(
                    SidebarBuilder::new("输出预览")
                        .section(
                            SectionBuilder::new("说明").widget(
                                Document::read_only("help", "help")
                                    .label("使用方法")
                                    .rows(4)
                                    .build(),
                            ),
                        )
                        .build(),
                )),
            }),
            Event::TextAreaReady {
                session_id,
                surface: TextSurface::Sidebar,
                ..
            } => out.push(ui::initialize_text(
                host,
                session_id,
                Id(1),
                "打开命令面板，选择输出预览。\n内容可以选择和复制。",
            )?),
            Event::TextAreaReady { session_id, .. } => {
                *s = Output {
                    session: Some(session_id),
                    pending: Some((Id(1), START.len(), 0)),
                    request: 1,
                    ..Default::default()
                };
                out.push(ui::initialize_text(host, session_id, Id(1), START)?);
            }
            Event::TextAreaWriteResult {
                session_id,
                request_id,
                revision,
                result,
            } if s.session == Some(session_id) => {
                if let Some((req, size, tail)) = s.pending
                    && request_id == req
                {
                    s.pending = None;
                    if result == TextWriteResult::Applied {
                        s.revision = revision;
                        s.size = size;
                        s.tail = tail;
                    }
                }
            }
            Event::TextAreaClosed { session_id } if s.session == Some(session_id) => {
                *s = Default::default()
            }
            Event::DockPanelAction { id, .. }
                if s.pending.is_none() && s.session.is_some() && s.revision.0 > 0 =>
            {
                let (text, size, tail) = match id.as_str() {
                    "append" => (DRAFT, s.size + DRAFT.len(), DRAFT.len()),
                    "revise" if s.tail > 0 => (FINAL, s.size - s.tail + FINAL.len(), 0),
                    "reset" => (START, START.len(), 0),
                    _ => return Ok(out),
                };
                s.request += 1;
                let request = Id(s.request);
                out.push(ui::write_text(
                    host,
                    s.session.unwrap(),
                    request,
                    s.revision,
                    text,
                    |text_blob| match id.as_str() {
                        "append" => TextEdit::Append { text_blob },
                        "revise" => TextEdit::Splice {
                            start: (s.size - s.tail) as u32,
                            end: s.size as u32,
                            text_blob,
                        },
                        _ => TextEdit::Replace { text_blob },
                    },
                )?);
                s.pending = Some((request, size, tail));
            }
            _ => {}
        }
        Ok(out)
    }
}
iris_plugin_sdk::export_typed_plugin!(Preview, |app, event| app
    .event(event, &mut iris_plugin_sdk::client::WasmHost));

#[cfg(test)]
mod tests {
    use super::*;
    use iris_plugin_sdk::{
        api::v2::Generation,
        testing::{MockHost, scoped_event},
    };

    fn ready(session_id: u64) -> Event<Value> {
        Event::TextAreaReady {
            session_id: Id(session_id),
            field_id: "output".into(),
            document_id: "preview".into(),
            surface: TextSurface::DockPanel { mount_id: Id(1) },
        }
    }

    #[test]
    fn context_reset_and_shutdown_clear_stale_pending_writes() {
        let (mut app, mut host) = (Preview::default(), MockHost::default());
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

        let init = app
            .event(scoped_event(1, gen1, ready(10)), &mut host)
            .unwrap();
        assert!(matches!(init.as_slice(), [Cmd::WriteTextArea { .. }]));
        app.event(
            scoped_event(
                1,
                gen1,
                Event::TextAreaWriteResult {
                    session_id: Id(10),
                    request_id: Id(1),
                    revision: WireU64(1),
                    result: TextWriteResult::Applied,
                },
            ),
            &mut host,
        )
        .unwrap();

        // Start an append that leaves `pending = Some(...)`.
        let append = app
            .event(
                scoped_event(
                    1,
                    gen1,
                    Event::DockPanelAction {
                        mount_id: Id(1),
                        revision: WireU64(1),
                        id: "append".into(),
                        value: None,
                        snapshot: None,
                        editor: None,
                    },
                ),
                &mut host,
            )
            .unwrap();
        assert!(matches!(append.as_slice(), [Cmd::WriteTextArea { .. }]));

        // Media/seek-only advance keeps pending state intact so duplicate append is blocked.
        let dup = app
            .event(
                scoped_event(
                    1,
                    gen_seek,
                    Event::DockPanelAction {
                        mount_id: Id(1),
                        revision: WireU64(1),
                        id: "append".into(),
                        value: None,
                        snapshot: None,
                        editor: None,
                    },
                ),
                &mut host,
            )
            .unwrap();
        assert!(dup.is_empty());

        // Context generation advance resets stale output/pending state; new session works cleanly.
        app.event(
            scoped_event(
                1,
                gen2,
                Event::StateChanged {
                    generation: gen2,
                    snapshot: Default::default(),
                },
            ),
            &mut host,
        )
        .unwrap();
        assert!(app.windows.get(&Id(1)).unwrap().pending.is_none());
        assert!(app.windows.get(&Id(1)).unwrap().session.is_none());
        let reinit = app
            .event(scoped_event(1, gen2, ready(11)), &mut host)
            .unwrap();
        assert!(matches!(reinit.as_slice(), [Cmd::WriteTextArea { .. }]));

        // Shutdown clears all window state.
        assert!(app.event(Event::Shutdown, &mut host).unwrap().is_empty());
        assert!(app.windows.get(&Id(1)).is_none());
    }
}
