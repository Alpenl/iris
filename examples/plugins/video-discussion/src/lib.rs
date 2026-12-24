//! A media-scoped discussion. Comments are in-memory and timed scrolling
//! messages use the existing playback overlay API, without any network access.
#[path = "../../shared/support.rs"]
mod demo;
#[path = "../../shared/playback.rs"]
mod playback;

#[path = "../../shared/mock.rs"]
mod mock;
use demo::Rows;
use iris_plugin_sdk::{
    api::{
        Color,
        content::{
            CollectionRow, ContentAction, ContentOutcome, ContentScope, ContentTarget, TextContent,
        },
        v2::{
            Generation, HostCommand, HostEvent, Id, WireU64,
            enhance::{CueContent, CueLayout, OverlayWindow, TimedCue},
        },
    },
    client::Host,
    serde_json::Value,
    ui::{self, SectionBuilder, SidebarBuilder},
    window::WindowMap,
};
use mock::MockService;

struct Thread {
    key: String,
    text: String,
    replies: Vec<String>,
    expanded: bool,
    revision: u64,
}

impl Thread {
    fn append_rows(&self, rows: &mut Vec<CollectionRow>) {
        let mut buttons = SectionBuilder::new("").button("回复", "reply", None, false);
        if !self.replies.is_empty() {
            let toggle = if self.expanded { "收起" } else { "展开" };
            buttons = buttons.button(
                format!("{toggle} {} 条回复", self.replies.len()),
                "toggle",
                None,
                false,
            );
        }
        rows.push(CollectionRow {
            key: self.key.clone(),
            revision: WireU64(self.revision),
            widgets: SectionBuilder::new("")
                .widget(ui::rich_text("comment", TextContent::plain(&self.text)))
                .row(buttons.build().widgets, Some(4.), true)
                .build()
                .widgets,
        });
        if self.expanded {
            for (index, reply) in self.replies.iter().enumerate() {
                rows.push(CollectionRow {
                    key: format!("{}-{index}", self.key),
                    revision: WireU64(1),
                    widgets: vec![ui::rich_text(
                        "reply",
                        TextContent::plain(format!("↳ {reply}")),
                    )],
                });
            }
        }
    }
}

struct Session {
    generation: Generation,
    threads: Vec<Thread>,
    target: String,
    position: Option<f64>,
    overlay: Option<(Id, Generation, OverlayWindow)>,
    rows: Rows,
    service: MockService,
}

impl Default for Session {
    fn default() -> Self {
        Self {
            threads: vec![Thread {
                key: "thread-1".into(),
                text: "小文 · 这里的转场很有意思，能直接跳回去吗？".into(),
                replies: vec!["阿林 · 点上面的蓝色时间就可以。".into()],
                expanded: false,
                revision: 1,
            }],
            target: "comment".into(),
            generation: Generation::default(),
            position: None,
            overlay: None,
            rows: Rows::default(),
            service: MockService::default(),
        }
    }
}

impl Session {
    fn panel(&self) -> HostCommand {
        let (hint, button) = match self.target.as_str() {
            "comment" => ("发表短评".to_owned(), "切换为弹幕"),
            "cue" => ("在当前时间点发送滚动弹幕".into(), "切换为短评"),
            key => (format!("回复 {key}"), "取消回复"),
        };
        SidebarBuilder::new("视频讨论")
            .section(SectionBuilder::new("").widget(ui::collection(
                "comments",
                "discussion",
                ContentScope::Media,
            )))
            .section(
                self.service.controls(
                    SectionBuilder::new("离线演示")
                        .widget(demo::editor(
                            &playback::draft_key(self.generation, &self.target),
                            "send",
                            &hint,
                        ))
                        .button(button, "mode", None, false),
                ),
            )
            .into_command()
    }

    fn comments(&self) -> Vec<CollectionRow> {
        let mut rows = vec![CollectionRow {
            key: "intro".into(),
            revision: WireU64(1),
            widgets: vec![
                ui::markdown(
                    "intro",
                    "**镜头笔记**\n\n点击时间回看片段，展开每条短评下的讨论。",
                ),
                playback::timestamp(5.0, "开场转场"),
            ],
        }];
        for thread in &self.threads {
            thread.append_rows(&mut rows);
        }
        rows
    }

    fn cue(&self, host: &mut impl Host, id: Id, text: &str) -> Option<HostCommand> {
        let (media, generation, window) = self.overlay.as_ref()?;
        let start = (self.position? * 1_000.0) as u64;
        if start < window.start_ms.0 || start.checked_add(6_000)? > window.end_ms.0 {
            return None;
        }
        let cue = TimedCue {
            id: format!("cue-{}", id.0),
            start_ms: WireU64(start),
            duration_ms: WireU64(6_000),
            layout: CueLayout::Scroll,
            content: CueContent::Text {
                text: text.into(),
                size: 22,
                color: Color::White,
                bold: true,
                opacity: None,
                bg: None,
            },
        };
        let bytes = iris_plugin_sdk::serde_json::to_vec(&[cue]).ok()?;
        Some(HostCommand::AppendTimedCues {
            media: *media,
            generation: *generation,
            track: "discussion".into(),
            window_revision: window.revision,
            cues: host.blob(&bytes).ok()?,
        })
    }

    fn action(&mut self, action: ContentAction, host: &mut impl Host) -> Vec<HostCommand> {
        if !self.service.can_write(&action) {
            return demo::rejected(&action);
        }
        if let ContentTarget::Row { key, revision, .. } = &action.target {
            let Some(thread) = self
                .threads
                .iter_mut()
                .find(|t| t.key == *key && t.revision == revision.0)
            else {
                return demo::rejected(&action);
            };
            let mut out = vec![ui::content_result(&action, ContentOutcome::Confirmed, None)];
            match action.action_id.as_str() {
                "reply" => {
                    self.target = key.clone();
                    out.push(self.panel());
                }
                "toggle" => {
                    thread.expanded = !thread.expanded;
                    thread.revision += 1;
                    out.extend(self.rows.refresh());
                }
                _ => return demo::rejected(&action),
            }
            return out;
        }
        let Some(text) =
            demo::submission(&action, &playback::draft_key(self.generation, &self.target))
                .filter(|_| action.action_id == "send")
        else {
            return demo::rejected(&action);
        };
        let mut out = vec![];
        if self.target == "cue" {
            let Some(cue) = self.cue(host, action.invocation_id, text) else {
                return vec![ui::content_result(
                    &action,
                    ContentOutcome::Rejected,
                    Some("请先播放媒体，等待弹幕窗口就绪。".into()),
                )];
            };
            out.push(cue);
        } else if self
            .threads
            .iter()
            .map(|t| 1 + t.replies.len())
            .sum::<usize>()
            >= 16
        {
            return demo::rejected(&action);
        } else if self.target == "comment" {
            self.threads.push(Thread {
                key: format!("thread-{}", self.threads.len() + 1),
                text: text.into(),
                replies: vec![],
                expanded: false,
                revision: 1,
            });
        } else if let Some(thread) = self.threads.iter_mut().find(|t| t.key == self.target) {
            thread.replies.push(text.into());
            thread.expanded = true;
            thread.revision += 1;
        } else {
            return demo::rejected(&action);
        }
        out.push(self.service.commit(&action, &self.target));
        if self.service.pending() {
            out.push(self.panel());
        } else if self.target != "cue" {
            out.extend(self.rows.refresh());
        }
        out
    }

    fn event(&mut self, event: HostEvent<Value>, host: &mut impl Host) -> Vec<HostCommand> {
        self.position = playback::position(&event).or(self.position);
        match event {
            HostEvent::WindowOpened { .. }
            | HostEvent::PresetActivated
            | HostEvent::MediaOpened { .. } => vec![self.panel()],
            HostEvent::Command { id, .. } if id == "open_panel" => demo::open(self.panel()),
            HostEvent::Action { id, .. } => {
                let mut out = self.service.control(&id);
                if id == "mode" {
                    self.target = if self.target == "comment" {
                        "cue"
                    } else {
                        "comment"
                    }
                    .into();
                } else if id == "verify" {
                    out.extend(self.rows.refresh());
                }
                out.push(self.panel());
                out
            }
            HostEvent::OverlayWindowChanged {
                media,
                generation,
                window,
            } => {
                self.overlay = Some((media, generation, window));
                vec![]
            }
            HostEvent::CollectionRead { request } => {
                vec![self.rows.read(&request, self.comments())]
            }
            HostEvent::ContentAction { action } => self.action(action, host),
            _ => vec![],
        }
    }
}

#[derive(Default)]
pub struct Discussion {
    windows: WindowMap<Session>,
}

impl Discussion {
    pub fn event(&mut self, event: HostEvent<Value>, host: &mut impl Host) -> Vec<HostCommand> {
        demo::route(
            &mut self.windows,
            event,
            ContentScope::Media,
            |s, generation, e| {
                s.generation = generation;
                s.event(e, host)
            },
        )
    }
}

iris_plugin_sdk::export_typed_plugin!(Discussion, |plugin, event| Ok(
    plugin.event(event, &mut iris_plugin_sdk::client::WasmHost)
));

#[cfg(test)]
mod tests {
    use super::*;
    use iris_plugin_sdk::{
        api::{Widget, content::TextAction},
        testing::MockHost,
    };

    #[test]
    fn changing_media_rejects_a_previous_draft_but_a_seek_keeps_it() {
        let mut discussion = Discussion::default();
        let mut host = MockHost::default();
        let mut generation = Generation {
            context: Id(1),
            media: Id(3),
            seek: Id(2),
        };
        let event = |generation, id| {
            iris_plugin_sdk::testing::scoped_event(
                1,
                generation,
                HostEvent::ContentAction {
                    action: demo::submit(id, "send", "c1-m3-comment", "短评"),
                },
            )
        };
        discussion.event(event(generation, 1), &mut host);
        generation.seek = Id(4);
        discussion.event(event(generation, 2), &mut host);
        assert_eq!(discussion.windows[&Id(1)].service.writes.len(), 2);
        generation.media = Id(5);
        let rejected = discussion.event(event(generation, 3), &mut host);
        assert!(matches!(
            rejected[0],
            HostCommand::ContentResult {
                outcome: ContentOutcome::Rejected,
                ..
            }
        ));
        assert!(discussion.windows[&Id(1)].service.writes.is_empty());
    }

    #[test]
    fn nested_reply_and_scrolling_cue_belong_to_selected_targets() {
        let mut s = Session::default();
        let mut host = MockHost::default();
        let Widget::RichText { content, .. } = &s.comments()[0].widgets[1] else {
            panic!()
        };
        assert_eq!(
            content.spans().next().unwrap().action,
            Some(TextAction::Seek { seconds: 5.0 })
        );
        s.action(demo::submit(1, "send", "c0-m0-comment", "短评"), &mut host);
        s.action(
            ContentAction {
                invocation_id: Id(2),
                action_id: "reply".into(),
                input: None,
                target: ContentTarget::Row {
                    mount_id: Id(1),
                    key: "thread-1".into(),
                    revision: WireU64(1),
                    widget_id: None,
                },
            },
            &mut host,
        );
        s.action(demo::submit(3, "send", "c0-m0-thread-1", "回复"), &mut host);
        assert_eq!(s.comments()[3].key, "thread-1-1");
        assert_eq!(s.service.writes[1].2, "thread-1");
        s.target = "cue".into();
        let request = demo::submit(4, "send", "c0-m0-cue", "好看");
        s.action(request.clone(), &mut host);
        assert_eq!(s.service.writes.len(), 2);
        s.position = Some(12.5);
        s.overlay = Some((
            Id(1),
            Generation::default(),
            OverlayWindow {
                revision: Id(8),
                start_ms: WireU64(0),
                end_ms: WireU64(90_000),
            },
        ));
        let commands = s.action(request, &mut host);
        let HostCommand::AppendTimedCues {
            cues,
            window_revision: Id(8),
            ..
        } = commands[0]
        else {
            panic!()
        };
        let data: Vec<TimedCue> =
            iris_plugin_sdk::serde_json::from_slice(&host.blobs[&cues]).unwrap();
        assert_eq!(data[0].start_ms, WireU64(12_500));
        assert_eq!(s.service.writes.len(), 3);
    }
}
