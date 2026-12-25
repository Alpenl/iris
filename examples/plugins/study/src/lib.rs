//! Two panels in one package: a notebook and the minutes of the open media.
//!
//! The notebook is one local document shared by the windows of this plugin instance.
//! Serialize writes and reject outdated editors instead of overwriting a different window.
//! The host transcribes, stores and draws the minutes; this plugin only mounts them.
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
    ui::{self, DockPanel, Document, MarkdownOptions, TextSubmitOutcome as Outcome},
    window::WindowMap,
};
#[derive(Default)]
pub struct Study {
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
const MINUTES: &str = "minutes";

fn minutes_panel(mount: Id) -> Cmd {
    DockPanel::new(mount, WireU64(1))
        .widget(
            Document::read_only("transcript", MINUTES)
                .label("原文")
                .markdown_with(MarkdownOptions {
                    time_links: true,
                    transcription: true,
                    ..MarkdownOptions::default()
                })
                .fill()
                .build(),
        )
        .build_command()
}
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
            if let Event::WindowClosed { window } = event {
                self.windows.remove(window);
                if self.writer.is_some_and(|w| w.0 == window) {
                    self.epoch += 1;
                    self.writer = None;
                }
            }
            return Ok(vec![]);
        };
        self.windows.route(window, generation, |_, _, _| {}, |_| {});
        let Some(note) = self.windows.get_mut(&window) else {
            return Ok(vec![]);
        };
        let mut commands = Vec::new();
        match *body {
            Event::DockPanelOpened { mount_id, panel_id } if panel_id == MINUTES => {
                commands.push(minutes_panel(mount_id));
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
            Event::TextAreaReady {
                session_id,
                document_id,
                ..
            } if document_id == MINUTES => {
                commands.push(ui::initialize_text(host, session_id, Id(1), "")?);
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
