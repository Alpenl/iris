//! Capture playback timestamps per window. Notes is optional and receives only
//! the text already shown in the panel, never a media URI or file handle.
use iris_plugin_sdk::{
    api::v2::{DeliveryOutcome, ErrorCode, HostCommand, HostEvent, Id},
    serde_json::Value,
    ui::{self, SectionBuilder, SidebarBuilder},
    window::WindowMap,
};

#[derive(Default)]
pub struct Minutes(WindowMap<Session>);

#[derive(Default)]
struct Session {
    marks: Vec<String>,
    next: u64,
    waiting: Option<Id>,
    receipt: Option<&'static str>,
}

impl Session {
    fn panel(&self) -> HostCommand {
        let mut section = SectionBuilder::new("当前窗口").button(
            "记录当前时间点",
            "mark",
            None,
            self.marks.len() >= 16,
        );
        for line in &self.marks {
            section = section.label(line.clone(), false, false);
        }
        section = section
            .button(
                "记到笔记",
                "send",
                None,
                self.marks.is_empty() || self.waiting.is_some(),
            )
            .button(
                "清空纪要",
                "clear",
                None,
                self.marks.is_empty() || self.waiting.is_some(),
            );
        if let Some(message) = self.receipt {
            section = section.label(message, true, false);
        }
        SidebarBuilder::new("影音纪要")
            .section(section)
            .into_command()
    }

    fn handle(&mut self, event: HostEvent<Value>) -> Vec<HostCommand> {
        let mut out = vec![];
        match event {
            HostEvent::WindowOpened { .. } => {}
            HostEvent::Action { id, snapshot, .. } if id == "mark" && self.marks.len() < 16 => {
                if let Some(s) = snapshot.filter(|s| s.media.is_some()) {
                    let secs = s.position as u64;
                    let title = s
                        .title
                        .as_deref()
                        .unwrap_or("媒体")
                        .chars()
                        .filter(|c| !c.is_control())
                        .take(80)
                        .collect::<String>();
                    self.marks.push(format!(
                        "{:02}:{:02}:{:02}  {title}",
                        secs / 3600,
                        secs / 60 % 60,
                        secs % 60
                    ));
                    self.receipt = None;
                } else {
                    self.receipt = Some("请先打开媒体");
                }
            }
            HostEvent::Action { id, .. } if id == "clear" && self.waiting.is_none() => {
                self.marks.clear();
                self.receipt = None;
            }
            HostEvent::Action { id, .. }
                if id == "send" && !self.marks.is_empty() && self.waiting.is_none() =>
            {
                self.next += 1;
                self.waiting = Some(Id(self.next));
                self.receipt = Some("等待确认和回执");
                out.push(ui::deliver_text(
                    Id(self.next),
                    "example.study",
                    self.marks.join("\n"),
                ));
            }
            HostEvent::DeliveryResult {
                request_id,
                outcome,
            } if self.waiting == Some(request_id) => {
                self.waiting = None;
                self.receipt = Some(match outcome {
                    DeliveryOutcome::Completed => "已追加到学习笔记",
                    DeliveryOutcome::Rejected => "未保存。若笔记正在编辑，请先保存并关闭。",
                    DeliveryOutcome::Failed => "未保存。请检查学习笔记是否已安装并启用。",
                    DeliveryOutcome::Unknown => "结果未知。请先查看笔记，避免重复保存。",
                });
            }
            _ => return out,
        }
        out.push(self.panel());
        out
    }
}

impl Minutes {
    pub fn event(&mut self, event: HostEvent<Value>) -> Result<Vec<HostCommand>, ErrorCode> {
        match event {
            HostEvent::Window {
                window,
                generation,
                body,
            } => self
                .0
                .route(window, generation, |_, _, _| {}, |s| s.handle(*body))
                .ok_or(ErrorCode::QuotaExceeded),
            HostEvent::WindowClosed { window } => {
                self.0.remove(window);
                Ok(Vec::new())
            }
            _ => Ok(Vec::new()),
        }
    }
}
iris_plugin_sdk::export_typed_plugin!(Minutes, |app, event| app.event(event));

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_explicit_send_dispatches_and_unknown_never_replays() {
        let mut s = Session {
            marks: vec!["00:02:30  Example".into()],
            ..Default::default()
        };
        let send = || HostEvent::Action {
            id: "send".into(),
            value: None,
            snapshot: None,
        };
        assert!(
            matches!(&s.handle(send())[..],[HostCommand::DeliverText{request_id:Id(1),text,..},HostCommand::SetSidebar{..}] if text==&s.marks[0])
        );
        assert!(s.handle(send()).is_empty());
        let receipt = |id| HostEvent::DeliveryResult {
            request_id: Id(id),
            outcome: DeliveryOutcome::Unknown,
        };
        assert!(s.handle(receipt(2)).is_empty());
        assert!(matches!(
            &s.handle(receipt(1))[..],
            [HostCommand::SetSidebar { .. }]
        ));
        assert_eq!(s.marks.len(), 1);
        assert!(s.waiting.is_none());
    }
}
