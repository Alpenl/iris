//! Offline post, reply and social actions. The second view pages through
//! 1,000 generated items without retaining the whole timeline in the plugin.
#[path = "../../shared/support.rs"]
mod demo;

#[path = "../../shared/mock.rs"]
mod mock;
use demo::Rows;
use iris_plugin_sdk::{
    api::{
        Widget,
        content::{
            CollectionChange, CollectionRead, CollectionReason, CollectionRow, ContentAction,
            ContentOutcome, ContentScope, ContentTarget, TextContent,
        },
        v2::{HostCommand, HostEvent, WireU64},
    },
    serde_json::Value,
    ui::{self, SectionBuilder, SidebarBuilder},
    window::WindowMap,
};
use mock::MockService;

const SUNRISE: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="280" height="100" viewBox="0 0 280 100"><rect width="280" height="100" fill="#e8d7c6"/><circle cx="177" cy="45" r="23" fill="#fa935e"/><path d="M0 74L65 23L166 80L230 51L280 84V100H0Z" fill="#486673"/><path d="M0 82L92 59L203 89L280 65V100H0Z" fill="#253e52"/></svg>"##;

#[derive(Default)]
struct Post {
    key: String,
    author: String,
    author_id: &'static str,
    text: String,
    reply_to: Option<String>,
    revision: u64,
    liked: bool,
    saved: bool,
    reposted: bool,
    followed: bool,
    shares: usize,
}

impl Post {
    fn row(&self) -> CollectionRow {
        let heading = self.reply_to.as_ref().map_or_else(
            || self.author.clone(),
            |key| format!("↳ {} · 回复 {key}", self.author),
        );
        let mut body = SectionBuilder::new("").label(heading, true, false);
        if self.key == "post-1" {
            body = body.image_svg(SUNRISE, Some("晨光里的山脊".into()));
        }
        let buttons = SectionBuilder::new("")
            .button("回复", "reply", None, false)
            .button(
                if self.liked { "取消赞" } else { "点赞" },
                "like",
                None,
                self.liked,
            )
            .button(
                if self.saved { "取消收藏" } else { "收藏" },
                "save",
                None,
                self.saved,
            )
            .button(
                if self.reposted {
                    "取消转发"
                } else {
                    "转发"
                },
                "repost",
                None,
                self.reposted,
            );
        let buttons = if self.author_id == "me" {
            buttons
        } else {
            buttons.button(
                if self.followed {
                    "取消关注"
                } else {
                    "关注"
                },
                "follow",
                None,
                self.followed,
            )
        };
        let buttons = buttons
            .button(format!("分享 {}", self.shares), "share", None, false)
            .build()
            .widgets;
        CollectionRow {
            key: self.key.clone(),
            revision: WireU64(self.revision),
            widgets: body
                .widget(ui::rich_text("body", TextContent::plain(&self.text)))
                .row(buttons, Some(4.), true)
                .build()
                .widgets,
        }
    }
}

struct Session {
    posts: Vec<Post>,
    reply_to: Option<String>,
    long_list: bool,
    newest: bool,
    service: MockService,
    rows: Rows,
}

impl Default for Session {
    fn default() -> Self {
        let post = Post {
            key: "post-1".into(),
            revision: 1,
            author: "清禾 · @haru".into(),
            author_id: "user-1",
            text: "清晨五点，云层只让开了两分钟。\n你们见过最难忘的日出在哪里？ 🌄".into(),
            ..Post::default()
        };
        let reply = Post {
            key: "post-2".into(),
            revision: 1,
            reply_to: Some(post.key.clone()),
            author: "小岛 · @isla".into(),
            author_id: "user-2",
            text: "在去海岛的第一班轮渡上。".into(),
            ..Post::default()
        };
        Self {
            posts: vec![post, reply],
            reply_to: None,
            long_list: false,
            newest: false,
            service: MockService::default(),
            rows: Rows::default(),
        }
    }
}

impl Session {
    fn data_key(&self) -> &'static str {
        match (self.long_list, self.newest) {
            (false, _) => "thread",
            (true, false) => "oldest",
            (true, true) => "newest",
        }
    }

    fn draft_key(&self) -> String {
        self.reply_to
            .as_ref()
            .map_or_else(|| "post".into(), |key| format!("reply-{key}"))
    }

    fn panel(&self) -> HostCommand {
        let controls = if self.long_list {
            SectionBuilder::new("1,000 条样例")
                .button(
                    if self.newest {
                        "切换至最早优先"
                    } else {
                        "切换至最新优先"
                    },
                    "sort",
                    None,
                    false,
                )
                .button("返回图文讨论", "switch", None, false)
        } else {
            let mut controls = SectionBuilder::new("本窗口模拟发布");
            if let Some(key) = &self.reply_to {
                controls = controls.button(format!("回复 {key} · 取消"), "cancel", None, false);
            }
            self.service.controls(
                controls
                    .widget(demo::editor(&self.draft_key(), "publish", "写下你的故事…"))
                    .button("浏览 1,000 条样例", "switch", None, false),
            )
        };
        SidebarBuilder::new("图文讨论")
            .section(SectionBuilder::new("").widget(ui::collection(
                "posts",
                self.data_key(),
                ContentScope::Window,
            )))
            .section(controls)
            .into_command()
    }

    fn action(&mut self, action: ContentAction) -> Vec<HostCommand> {
        if self.long_list || !self.service.can_write(&action) {
            return demo::rejected(&action);
        }
        let target = if let ContentTarget::Row { key, revision, .. } = &action.target {
            let Some(post) = self
                .posts
                .iter_mut()
                .find(|p| &p.key == key && p.revision == revision.0)
            else {
                return demo::rejected(&action);
            };
            match action.action_id.as_str() {
                "reply" => {
                    self.reply_to = Some(key.clone());
                    return vec![
                        ui::content_result(&action, ContentOutcome::Confirmed, None),
                        self.panel(),
                    ];
                }
                "like" => post.liked = !post.liked,
                "save" => post.saved = !post.saved,
                "repost" => post.reposted = !post.reposted,
                "follow" if post.author_id != "me" => post.followed = !post.followed,
                "share" => post.shares += 1,
                _ => return demo::rejected(&action),
            }
            post.revision += 1;
            if action.action_id == "follow" {
                post.author_id.to_owned()
            } else {
                key.clone()
            }
        } else if action.action_id == "publish"
            && self.posts.len() < 16
            && let Some(text) = demo::submission(&action, &self.draft_key())
        {
            let target = self.reply_to.clone().unwrap_or_else(|| "timeline".into());
            self.posts.push(Post {
                key: format!("post-{}", self.posts.len() + 1),
                author: "我".into(),
                author_id: "me",
                text: text.into(),
                reply_to: self.reply_to.clone(),
                revision: 1,
                ..Post::default()
            });
            target
        } else {
            return demo::rejected(&action);
        };
        let mut output = vec![self.service.commit(&action, &target)];
        if self.service.pending() {
            output.push(self.panel());
        } else {
            output.extend(self.rows.refresh());
        }
        output
    }

    fn event(&mut self, event: HostEvent<Value>) -> Vec<HostCommand> {
        match event {
            HostEvent::WindowOpened { .. } | HostEvent::PresetActivated => vec![self.panel()],
            HostEvent::Command { id, .. } if id == "open_panel" => demo::open(self.panel()),
            HostEvent::Action { id, .. } => {
                let mut out = self.service.control(&id);
                match id.as_str() {
                    "verify" => out.extend(self.rows.refresh()),
                    "switch" if !self.service.pending() => self.long_list = !self.long_list,
                    "sort" => self.newest = !self.newest,
                    "cancel" => self.reply_to = None,
                    _ => {}
                }
                out.push(self.panel());
                out
            }
            HostEvent::CollectionRead { request } if request.data_key == self.data_key() => {
                if self.long_list {
                    vec![sample_page(&request, self.newest)]
                } else {
                    vec![
                        self.rows
                            .read(&request, self.posts.iter().map(Post::row).collect()),
                    ]
                }
            }
            HostEvent::ContentAction { action } => self.action(action),
            _ => vec![],
        }
    }
}

fn sample_page(read: &CollectionRead, newest: bool) -> HostCommand {
    const COUNT: usize = 1_000;
    const PAGE: usize = 24;
    let ordered = |i| if newest { COUNT - 1 - i } else { i };
    let anchor = read
        .anchor
        .as_deref()
        .and_then(|k| k.strip_prefix("sample-"))
        .and_then(|s| s.parse::<usize>().ok())
        .filter(|&i| i < COUNT)
        .map(ordered)
        .unwrap_or(0);
    let (start, end) = match read.reason {
        CollectionReason::Before => (anchor.saturating_sub(PAGE), anchor),
        CollectionReason::After => (anchor + 1, COUNT.min(anchor + 1 + PAGE)),
        _ => {
            let start = anchor.saturating_sub(PAGE / 2);
            (start, COUNT.min(start + PAGE))
        }
    };
    let rows = (start..end)
        .map(ordered)
        .map(|i| CollectionRow {
            key: format!("sample-{i}"),
            revision: WireU64(1),
            widgets: vec![Widget::RichText {
                id: "body".into(),
                max_lines: Some(4),
                expandable: true,
                content: TextContent::plain(format!(
                    "第 {} 条 · 山间笔记\n{}",
                    i + 1,
                    "云雾散开，峡谷里慢慢有了光。".repeat(1 + i % 12)
                )),
            }],
        })
        .collect();
    // Echo the opposite edge reported by the host, including any eviction.
    match read.reason {
        CollectionReason::Before => ui::collection_batch(
            read,
            vec![CollectionChange::Insert { after: None, rows }],
            start > 0,
            read.after,
        ),
        CollectionReason::After => ui::collection_batch(
            read,
            vec![CollectionChange::Insert {
                after: read.anchor.clone(),
                rows,
            }],
            read.before,
            end < COUNT,
        ),
        _ => ui::collection_batch(
            read,
            vec![CollectionChange::Reset { rows }],
            start > 0,
            end < COUNT,
        ),
    }
}

#[derive(Default)]
pub struct Reader {
    windows: WindowMap<Session>,
}

impl Reader {
    pub fn event(&mut self, event: HostEvent<Value>) -> Vec<HostCommand> {
        demo::route(
            &mut self.windows,
            event,
            ContentScope::Window,
            |s, _, event| s.event(event),
        )
    }
}

iris_plugin_sdk::export_typed_plugin!(Reader, |plugin, event| Ok(plugin.event(event)));

#[cfg(test)]
mod tests {
    use super::*;
    use iris_plugin_sdk::api::v2::Id;

    fn row(id: u64, action: &str, rev: u64) -> ContentAction {
        ContentAction {
            invocation_id: Id(id),
            action_id: action.into(),
            input: None,
            target: ContentTarget::Row {
                mount_id: Id(1),
                key: "post-1".into(),
                revision: WireU64(rev),
                widget_id: None,
            },
        }
    }

    fn read(reason: CollectionReason, anchor: Option<String>) -> CollectionRead {
        CollectionRead {
            mount_id: Id(1),
            request_id: Id(1),
            id: "posts".into(),
            data_key: "thread".into(),
            base_revision: WireU64(0),
            before: false,
            after: false,
            reason,
            anchor,
            byte_budget: iris_plugin_sdk::api::v2::MESSAGE_LIMIT as u32,
        }
    }

    #[test]
    fn thousand_sample_pages_fit_the_wire_budget_in_both_orders() {
        for newest in [false, true] {
            let mut request = read(CollectionReason::Initial, None);
            let mut keys = std::collections::BTreeSet::new();
            loop {
                let command = sample_page(&request, newest);
                iris_plugin_sdk::json::encode(
                    &iris_plugin_sdk::api::v2::Reply::Ok { ok: vec![&command] },
                    request.byte_budget as usize,
                )
                .unwrap();
                let HostCommand::CollectionBatch { batch } = command else {
                    panic!()
                };
                let rows = match &batch.changes[0] {
                    CollectionChange::Insert { after, rows } => {
                        assert_eq!(after, &request.anchor);
                        rows
                    }
                    CollectionChange::Reset { rows } => {
                        assert_eq!(rows[0].key, if newest { "sample-999" } else { "sample-0" });
                        rows
                    }
                    _ => panic!(),
                };
                assert_eq!(batch.revision.0, request.base_revision.0 + 1);
                assert_eq!(batch.before, request.before);
                for row in rows {
                    let expected = if newest { 999 - keys.len() } else { keys.len() };
                    assert_eq!(row.key, format!("sample-{expected}"));
                    assert!(keys.insert(row.key.clone()));
                }
                if !batch.after {
                    break;
                }
                request.before = keys.len() > 256;
                request.after = batch.after;
                request.reason = CollectionReason::After;
                request.base_revision = batch.revision;
                request.anchor = Some(rows.last().unwrap().key.clone());
            }
            assert_eq!(keys.len(), 1_000);
        }
    }

    #[test]
    fn backfill_and_repeated_restore_follow_keys_in_both_orders() {
        for newest in [false, true] {
            let mut request = read(CollectionReason::Before, Some("sample-500".into()));
            request.before = true;
            request.after = true;
            let HostCommand::CollectionBatch { batch } = sample_page(&request, newest) else {
                panic!()
            };
            let CollectionChange::Insert { after: None, rows } = &batch.changes[0] else {
                panic!()
            };
            assert_eq!(
                rows.last().unwrap().key,
                if newest { "sample-501" } else { "sample-499" }
            );
            assert!(batch.before && batch.after);
            request.reason = CollectionReason::Restore;
            for revision in 1..=2 {
                request.base_revision = WireU64(revision);
                let HostCommand::CollectionBatch { batch } = sample_page(&request, newest) else {
                    panic!()
                };
                let CollectionChange::Reset { rows } = &batch.changes[0] else {
                    panic!()
                };
                assert_eq!(rows[12].key, "sample-500");
                assert_eq!(batch.revision, WireU64(revision + 1));
                assert!(batch.before && batch.after);
            }
        }
    }

    #[test]
    fn like_updates_only_its_row_and_stale_row_is_rejected() {
        let mut s = Session::default();
        let mut request = read(CollectionReason::Initial, None);
        s.event(HostEvent::CollectionRead {
            request: request.clone(),
        });
        let out = s.action(row(1, "like", 1));
        assert!(matches!(
            out.as_slice(),
            [
                HostCommand::ContentResult { .. },
                HostCommand::CollectionChanged { mount_id: Id(1) }
            ]
        ));
        s.action(row(2, "like", 1));
        assert_eq!(s.service.writes.len(), 1);
        request.reason = CollectionReason::Refresh;
        request.base_revision = WireU64(1);
        let commands = s.event(HostEvent::CollectionRead { request });
        let HostCommand::CollectionBatch { batch } = &commands[0] else {
            panic!()
        };
        assert!(
            matches!(batch.changes.as_slice(),[CollectionChange::Replace{row}] if row.key == "post-1" && row.revision.0 == 2)
        );
    }

    #[test]
    fn writes_have_stable_targets_and_lost_response_is_verified_once() {
        let mut s = Session::default();
        for (i, id) in ["like", "like", "save", "repost", "follow", "share"]
            .into_iter()
            .enumerate()
        {
            s.action(row(i as u64 + 1, id, i as u64 + 1));
        }
        let post = &s.posts[0];
        assert!(!post.liked && post.saved && post.reposted && post.followed && post.shares == 1);
        assert_eq!(s.service.writes[4].2, post.author_id);
        s.action(demo::submit(10, "publish", "post", "新帖"));
        s.action(row(11, "reply", 7));
        s.service.control("simulate");
        let reply = demo::submit(12, "publish", "reply-post-1", "回复");
        assert!(matches!(
            s.action(reply.clone())[0],
            HostCommand::ContentResult {
                outcome: ContentOutcome::Unknown,
                ..
            }
        ));
        s.action(reply.clone());
        let receipt = s.service.control("verify");
        assert!(matches!(
            receipt[0],
            HostCommand::ContentResult {
                invocation_id: Id(12),
                outcome: ContentOutcome::Confirmed,
                ..
            }
        ));
        s.action(reply);
        assert_eq!(s.service.writes.len(), 8);
        assert_eq!(s.service.writes[6].2, "timeline");
        assert_eq!(s.service.writes[7].2, "post-1");
        assert_eq!(s.posts.len(), 4);
        assert!(s.service.control("verify").is_empty());
    }
}
