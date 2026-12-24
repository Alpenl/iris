//! Offline example. One read-only output in a panel and a separate sidebar document.
use iris_plugin_sdk::{
    api::{
        TextSurface, Widget,
        v2::{ErrorCode, HostCommand as Cmd, HostEvent as Event, Id, WireU64},
    },
    client::Host,
    serde_json::Value,
    ui::{self, DockPanel, SectionBuilder, SidebarBuilder, TextArea, TextEdit, TextWriteResult},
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
            if let Event::WindowClosed { window } = e {
                self.windows.remove(window);
            }
            return Ok(vec![]);
        };
        self.windows.route(window, generation, |_, _, _| {}, |_| {});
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
                            TextArea::read_only("output", "preview")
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
                                TextArea::read_only("help", "help")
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
