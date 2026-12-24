//! A random private state key per note prevents read/modify/write races
//! between windows. Only a digest of the host-approved URI enters the key.
use iris_plugin_sdk::{
    api::{
        content::{ContentAction, ContentOutcome},
        manifest::validate_text,
        v2::{
            HostCommand, Id,
            task_result::{StoreList, StoreRead, StoreWrite},
        },
    },
    client::{Host, completed, crypto},
    ops,
    serde_json::{self, Value},
    ui,
};

#[derive(Debug, PartialEq)]
pub struct Note {
    pub key: String,
    pub seconds: f64,
    pub text: String,
}

impl Note {
    fn decode(key: String, value: Value) -> Option<Self> {
        let raw = completed::<StoreRead>(value).ok()?.store_value?;
        let (seconds, text): (f64, String) =
            iris_plugin_sdk::json::decode(raw.as_bytes(), 4096).ok()?;
        (seconds.is_finite()
            && seconds >= 0.
            && !text.trim().is_empty()
            && text.chars().count() <= 240
            && validate_text(&text, 1024).is_ok())
        .then_some(Self { key, seconds, text })
    }
}

#[derive(Default)]
enum State {
    #[default]
    Temporary,
    Ready,
    Listing(Id),
    Reading {
        op: Id,
        remaining: Vec<String>,
        staged: Vec<Note>,
    },
    Writing {
        op: Id,
        invocation: Id,
        note: Note,
    },
    Unknown {
        invocation: Id,
        note: Note,
        checking: Option<Id>,
    },
    Failed,
}

#[derive(Default)]
pub struct Storage {
    prefix: String,
    state: State,
    pub notes: Vec<Note>,
}

impl Storage {
    pub fn label(&self) -> &'static str {
        match &self.state {
            State::Temporary => "临时笔记 · 关闭窗口或切换媒体后清空",
            State::Ready => "当前媒体 · 保存在插件私有存储",
            State::Listing(_) | State::Reading { .. } => "正在读取笔记…",
            State::Writing { .. } => "正在保存笔记…",
            State::Unknown { .. } => "结果未知，请先核对写入",
            State::Failed => "读取失败，已阻止写入",
        }
    }

    pub fn can_reload(&self) -> bool {
        !self.prefix.is_empty()
            && matches!(
                self.state,
                State::Failed | State::Ready | State::Unknown { checking: None, .. }
            )
    }

    pub fn open(&mut self, uri: &str, host: &mut impl Host) -> bool {
        if !matches!(self.state, State::Temporary) || !self.notes.is_empty() || uri.is_empty() {
            return false;
        }
        let Ok(hash) = crypto::sha256(host, uri.as_bytes()) else {
            self.state = State::Failed;
            return true;
        };
        let Ok(digest) = <[u8; 16]>::try_from(&hash[..hash.len().min(16)]) else {
            self.state = State::Failed;
            return true;
        };
        self.prefix = format!("n{:032x}.", u128::from_be_bytes(digest));
        self.reload(host);
        true
    }

    pub fn reload(&mut self, host: &mut impl Host) {
        if let State::Unknown { note, checking, .. } = &mut self.state {
            if checking.is_none() {
                *checking = ops::state_read(host, &note.key).ok();
            }
        } else if !self.prefix.is_empty()
            && matches!(self.state, State::Ready | State::Failed | State::Temporary)
        {
            self.state = ops::state_list(host, Some(self.prefix.clone()))
                .map_or(State::Failed, State::Listing);
        }
    }

    pub fn save(
        &mut self,
        host: &mut impl Host,
        action: &ContentAction,
        seconds: f64,
        text: &str,
    ) -> Option<HostCommand> {
        if self.notes.len() >= 16 {
            return None;
        }
        if matches!(self.state, State::Temporary) {
            let key = format!("local-{}", action.invocation_id.0);
            if self.notes.iter().any(|n| n.key == key) {
                return None;
            }
            self.notes.push(Note {
                key,
                seconds,
                text: text.into(),
            });
            return Some(ui::content_result(
                action,
                ContentOutcome::Confirmed,
                Some("已暂存到当前窗口".into()),
            ));
        }
        if !matches!(self.state, State::Ready) {
            return None;
        }
        let mut random = [0u8; 12];
        host.random(&mut random).ok()?;
        let mut key = self.prefix.clone();
        use std::fmt::Write;
        for byte in random {
            write!(&mut key, "{byte:02x}").ok()?;
        }
        if self.notes.iter().any(|note| note.key == key) {
            return None;
        }
        let raw = serde_json::to_string(&(seconds, text)).ok()?;
        let op = ops::state_write(host, &key, Some(raw)).ok()?;
        self.state = State::Writing {
            op,
            invocation: action.invocation_id,
            note: Note {
                key,
                seconds,
                text: text.into(),
            },
        };
        // The actual command will be produced by the matching task completion.
        None
    }

    pub fn writing(&self, id: Id) -> bool {
        matches!(self.state,State::Writing { invocation,.. } if invocation == id)
    }

    fn next_read(&mut self, host: &mut impl Host, remaining: Vec<String>, staged: Vec<Note>) {
        self.state = if let Some(key) = remaining.last() {
            match ops::state_read(host, key) {
                Ok(op) => State::Reading {
                    op,
                    remaining,
                    staged,
                },
                Err(_) => State::Failed,
            }
        } else {
            self.notes = staged;
            State::Ready
        };
    }

    /// None means a stale completion. A subset of a failed read never replaces
    /// the visible data. An ambiguous write can only be resolved by a read.
    pub fn finish(
        &mut self,
        host: &mut impl Host,
        id: Id,
        result: Value,
    ) -> Option<Vec<HostCommand>> {
        let mut out = vec![];
        match std::mem::take(&mut self.state) {
            State::Listing(op) if op == id => {
                if let Ok(list) = completed::<StoreList>(result)
                    && !list.truncated
                    && list.keys.len() <= 32
                    && list.keys.iter().all(|k| {
                        k.starts_with(&self.prefix) && iris_plugin_sdk::api::is_valid_id(k)
                    })
                {
                    self.next_read(host, list.keys, vec![]);
                } else {
                    self.state = State::Failed;
                }
            }
            State::Reading {
                op,
                mut remaining,
                mut staged,
            } if op == id => {
                if let Some(note) = remaining.pop().and_then(|k| Note::decode(k, result)) {
                    staged.push(note);
                    self.next_read(host, remaining, staged);
                } else {
                    self.state = State::Failed;
                }
            }
            State::Writing {
                op,
                invocation,
                note,
            } if op == id => {
                let confirmed = completed::<StoreWrite>(result).is_ok_and(|r| r.stored);
                let outcome = if confirmed {
                    self.notes.push(note);
                    self.state = State::Ready;
                    ContentOutcome::Confirmed
                } else {
                    self.state = State::Unknown {
                        invocation,
                        note,
                        checking: None,
                    };
                    ContentOutcome::Unknown
                };
                out.push(HostCommand::ContentResult {
                    invocation_id: invocation,
                    outcome,
                    message: None,
                });
            }
            State::Unknown {
                invocation,
                note,
                checking: Some(op),
            } if op == id => {
                let outcome = if Note::decode(note.key.clone(), result.clone()).as_ref()
                    == Some(&note)
                {
                    self.notes.push(note);
                    self.state = State::Ready;
                    ContentOutcome::Confirmed
                } else if completed::<StoreRead>(result).is_ok_and(|r| r.store_value.is_none()) {
                    self.state = State::Ready;
                    ContentOutcome::Rejected
                } else {
                    self.state = State::Unknown {
                        invocation,
                        note,
                        checking: None,
                    };
                    ContentOutcome::Unknown
                };
                out.push(HostCommand::ContentResult {
                    invocation_id: invocation,
                    outcome,
                    message: None,
                });
            }
            other => {
                self.state = other;
                return None;
            }
        }
        if matches!(self.state, State::Reading { .. }) {
            return None;
        }
        Some(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::demo;
    use iris_plugin_sdk::{api::v2::task::Task, serde_json::json, testing::MockHost};

    #[test]
    fn ambiguous_write_is_read_back_once_and_a_fresh_session_restores_the_note() {
        let mut host = MockHost::with_random_fill(7);
        let mut store = Storage {
            prefix: "n123.".into(),
            state: State::Ready,
            ..Default::default()
        };
        let action = demo::submit(51, "save", "note", "晨光");
        assert!(store.save(&mut host, &action, 12.25, "晨光").is_none());
        let (
            id,
            Task::StateWrite {
                key,
                value: Some(raw),
            },
        ) = host.pop()
        else {
            panic!()
        };
        assert!(key.starts_with("n123."));
        assert_eq!(store.notes.len(), 0);
        let output = store
            .finish(&mut host, id, json!({"error":{"code": -6}}))
            .unwrap();
        assert!(matches!(
            output[0],
            HostCommand::ContentResult {
                outcome: ContentOutcome::Unknown,
                ..
            }
        ));
        store.save(&mut host, &action, 12.25, "晨光");
        assert!(host.tasks.is_empty());
        store.reload(&mut host);
        let (id, Task::StateRead { key: check }) = host.pop() else {
            panic!()
        };
        assert_eq!(check, key);
        let value = json!({"ok":{"store_value":raw,"revision":"1"}});
        let output = store.finish(&mut host, id, value.clone()).unwrap();
        assert!(matches!(
            output[0],
            HostCommand::ContentResult {
                invocation_id: Id(51),
                outcome: ContentOutcome::Confirmed,
                ..
            }
        ));
        let mut reopened = Storage {
            prefix: store.prefix.clone(),
            ..Default::default()
        };
        reopened.reload(&mut host);
        let (list, Task::StateList { prefix }) = host.pop() else {
            panic!()
        };
        assert_eq!(prefix, Some("n123.".into()));
        reopened.finish(
            &mut host,
            list,
            json!({"ok":{"keys":[key],"truncated":false}}),
        );
        let (read, Task::StateRead { key: reloaded }) = host.pop() else {
            panic!()
        };
        assert_eq!(reloaded, key);
        reopened.finish(&mut host, read, value);
        assert_eq!(reopened.notes, store.notes);
        assert_eq!(reopened.notes[0].text, "晨光");
        assert_eq!(reopened.notes[0].seconds, 12.25);
        assert!(host.tasks.is_empty());
    }

    #[test]
    fn malformed_state_blocks_writes_without_replacing_the_current_view() {
        let mut host = MockHost::default();
        let mut store = Storage {
            prefix: "n123.".into(),
            state: State::Ready,
            notes: vec![Note {
                key: "n123.1".into(),
                seconds: 1.0,
                text: "原文".into(),
            }],
        };
        store.reload(&mut host);
        let (op, _) = host.pop();
        store.finish(&mut host, op, json!({"ok":{"keys":["n123.2"]}}));
        let (op, _) = host.pop();
        store.finish(&mut host, op, json!({"ok":{"store_value":"[oops]"}}));
        assert!(matches!(store.state, State::Failed));
        assert_eq!(store.notes[0].text, "原文");
        store.save(&mut host, &demo::submit(4, "save", "note", "新"), 3.0, "新");
        assert!(host.tasks.is_empty());
    }
}
