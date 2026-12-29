use super::{
    ConfigState, WebDav, WindowOp, WindowState, modal,
    protocol::{WebDavAuth, WebDavConnection},
};
use iris_plugin_sdk::{
    api::{
        is_valid_id,
        v2::{ErrorCode, HostCommand, Id, task::CredentialBucket, task_result::StoreWrite},
    },
    client::{Host, completed},
    ops, ui,
};
use serde_json::Value;
use std::collections::BTreeSet;

pub(super) fn is_credential_key(key: &str) -> bool {
    let Some(hex) = key.strip_prefix("cred.") else {
        return false;
    };
    !hex.is_empty()
        && is_valid_id(key)
        && key.len() <= 128
        && hex.bytes().all(|b| b.is_ascii_hexdigit())
}

pub(super) fn decode_servers(raw: Option<&str>) -> Result<Vec<WebDavConnection>, ErrorCode> {
    let servers: Vec<WebDavConnection> = raw
        .map(serde_json::from_str)
        .transpose()
        .map_err(|_| ErrorCode::InvalidArgument)?
        .unwrap_or_default();
    let mut ids = BTreeSet::new();
    if raw.is_some_and(|s| s.len() > 32 * 1024)
        || servers.len() > 32
        || servers.iter().any(|c| {
            !is_valid_id(&c.id)
                || !ids.insert(&c.id)
                || c.name.is_empty()
                || c.name.len() > 256
                || c.endpoint.len() > 4096
                || c.base_path.len() > 4096
                || c.root_segments().is_err()
                || match (&c.auth, c.credential_key.as_deref()) {
                    (WebDavAuth::None, None) => false,
                    (WebDavAuth::None, Some(_)) => true,
                    (_, Some(key)) => !is_credential_key(key),
                    (_, None) => true,
                }
        })
    {
        return Err(ErrorCode::InvalidArgument);
    }
    Ok(servers)
}
pub(super) fn secret_key(conn: &WebDavConnection) -> Option<&str> {
    (conn.auth != WebDavAuth::None)
        .then_some(conn.credential_key.as_deref())
        .flatten()
        .filter(|key| is_credential_key(key))
}
fn write_state(servers: &[WebDavConnection], host: &mut impl Host) -> Result<Id, ErrorCode> {
    let raw = serde_json::to_string(servers).map_err(|_| ErrorCode::Internal)?;
    if raw.len() > 32 * 1024 {
        return Err(ErrorCode::QuotaExceeded);
    }
    ops::state_write(host, "servers", Some(raw))
}
enum Phase {
    Secret,
    State,
}
pub(super) struct Transaction {
    phase: Phase,
    servers: Vec<WebDavConnection>,
    new_key: Option<String>,
    old_key: Option<String>,
    change: Change,
}
enum Change {
    Connect {
        modal: String,
        source_id: String,
        item_count: usize,
    },
    Remove,
    Cancelled,
}
impl Transaction {
    fn cleanup(key: Option<String>, host: &mut impl Host) {
        if let Some(key) = key {
            // The old key is retained until the new configuration is committed.
            // Cleanup failure may leave an unreachable secret, never a lost one.
            let _ = ops::secret_write(host, CredentialBucket::Plugin, key, None);
        }
    }
}
impl WebDav {
    pub(super) fn cancel_submission(&mut self, window: Id, id: &str) {
        if let ConfigState::Saving { owner, tx } = &mut self.config
            && *owner == window
            && matches!(&tx.change, Change::Connect { modal, .. } if modal == id)
        {
            // Keep tracking the receipt. An issued StateWrite may already be durable.
            tx.change = Change::Cancelled;
        }
    }
    pub(super) fn commit_validated_config(
        &mut self,
        window: Id,
        state: &mut WindowState,
        modal: String,
        mut validated: modal::ValidatedServer,
        item_count: usize,
        host: &mut impl Host,
    ) -> Vec<HostCommand> {
        if !self.config.is_loaded() {
            let _ = self.ensure_window_load(window, state, host);
            return modal::toast("WebDAV 的设置还在读取。稍等几秒再试。");
        }
        if self.config.is_saving() {
            return modal::toast("另一个位置的设置正在保存。等它保存完再试。");
        }
        // The configuration can change in another window while PROPFIND is pending.
        let mut servers = self.servers.clone();
        let existing = servers.iter().find(|c| c.id == validated.conn.id);
        let old_key = if modal == modal::ADD_MODAL_ID {
            if servers.len() >= 32 {
                return modal::toast("最多只能添加 32 个 WebDAV 位置。先移除不用的再添加。");
            }
            if existing.is_some() {
                validated.conn.id =
                    modal::allocate_id(&servers, &validated.conn.name, &validated.conn.endpoint);
            }
            None
        } else if modal == modal::EDIT_MODAL_ID {
            let Some(old) = existing else {
                return modal::toast("这个位置已经被移除了。需要的话重新添加一次。");
            };
            if state.editing.as_deref() != Some(old.id.as_str()) {
                return modal::toast("这个位置已在另一个窗口更改。请重新打开编辑。");
            }
            secret_key(old).map(str::to_owned)
        } else {
            return modal::toast("这个表单已经过期。请关掉它重新打开。");
        };
        let source_id = validated.conn.id.clone();
        let mut new_key = None;
        if validated.secret.is_some() {
            let mut entropy = [0; 16];
            if let Err(e) = host.random(&mut entropy) {
                return modal::toast(format!(
                    "凭据没能保存（{}），设置没有改动。请稍后重新连接。",
                    iris_plugin_sdk::error_message(e)
                ));
            }
            let suffix: String = entropy.iter().map(|b| format!("{b:02x}")).collect();
            let key = format!("cred.{suffix}");
            if servers.iter().any(|c| secret_key(c) == Some(key.as_str())) {
                return modal::toast("无法创建新凭据，设置没有改动。请重新连接。");
            }
            validated.conn.credential_key = Some(key.clone());
            new_key = Some(key);
        }
        if let Some(c) = servers.iter_mut().find(|c| c.id == validated.conn.id) {
            *c = validated.conn;
        } else {
            servers.push(validated.conn);
        }
        // Validate size before any credential mutation.
        let Ok(encoded) = serde_json::to_string(&servers) else {
            return modal::toast("WebDAV 设置序列化失败，设置没有改动。");
        };
        if decode_servers(Some(&encoded)).is_err() {
            return modal::toast("WebDAV 设置太多，存不下了。先移除不用的位置再连接。");
        }
        let (phase, operation) = if let Some(key) = &new_key {
            (
                Phase::Secret,
                ops::secret_write(
                    host,
                    CredentialBucket::Plugin,
                    key.clone(),
                    validated.secret,
                ),
            )
        } else {
            (Phase::State, write_state(&servers, host))
        };
        match operation.and_then(|id| {
            state
                .ops
                .track(id, WindowOp::Config)
                .inspect_err(|_| host.close(id))
        }) {
            Ok(()) => {
                self.config = ConfigState::Saving {
                    owner: window,
                    tx: Transaction {
                        phase,
                        servers,
                        new_key,
                        old_key,
                        change: Change::Connect {
                            modal,
                            source_id,
                            item_count,
                        },
                    },
                };
                Vec::new()
            }
            Err(e) => modal::toast(format!(
                "设置还没保存（{}）。请稍后重新连接。",
                iris_plugin_sdk::error_message(e)
            )),
        }
    }
    pub(super) fn remove_config(
        &mut self,
        window: Id,
        state: &mut WindowState,
        source: &str,
        host: &mut impl Host,
    ) -> Vec<HostCommand> {
        if !self.config.is_loaded() {
            let _ = self.ensure_window_load(window, state, host);
            return modal::toast("WebDAV 的设置还在读取。稍等几秒再试。");
        }
        if self.config.is_saving() {
            return modal::toast("设置正在保存。等它保存完再移除。");
        }
        let Some(conn) = self.servers.iter().find(|c| c.id == source) else {
            return Vec::new();
        };
        let old_key = secret_key(conn).map(str::to_owned);
        let servers: Vec<_> = self
            .servers
            .iter()
            .filter(|c| c.id != source)
            .cloned()
            .collect();
        match write_state(&servers, host).and_then(|id| {
            state
                .ops
                .track(id, WindowOp::Config)
                .inspect_err(|_| host.close(id))
        }) {
            Ok(()) => {
                state.clear_probe(host);
                self.config = ConfigState::Saving {
                    owner: window,
                    tx: Transaction {
                        phase: Phase::State,
                        servers,
                        new_key: None,
                        old_key,
                        change: Change::Remove,
                    },
                };
                Vec::new()
            }
            Err(e) => modal::toast(format!(
                "位置还没移除（{}）。稍后再试一次。",
                iris_plugin_sdk::error_message(e)
            )),
        }
    }
    pub(super) fn config_completed(
        &mut self,
        window: Id,
        state: &mut WindowState,
        result: Value,
        host: &mut impl Host,
    ) -> Result<Vec<HostCommand>, ErrorCode> {
        let mut tx = match std::mem::replace(&mut self.config, ConfigState::Ready) {
            ConfigState::Saving { owner, tx } if owner == window => tx,
            other => {
                self.config = other;
                return Err(ErrorCode::StaleHandle);
            }
        };
        if matches!(tx.phase, Phase::Secret) && matches!(tx.change, Change::Cancelled) {
            // The new key was never published. The original connection remains authoritative.
            Transaction::cleanup(tx.new_key, host);
            return Ok(Vec::new());
        }
        if !completed::<StoreWrite>(result).is_ok_and(|v| v.stored) {
            if matches!(tx.phase, Phase::Secret) {
                Transaction::cleanup(tx.new_key, host);
                return Ok(modal::toast("凭据没能保存，设置没有改动。请稍后重新连接。"));
            }
            // A failed StateWrite has no commit receipt. Keep both versions: a
            // cancelled atomic write may already be durable. Reload to reconcile.
            self.config = ConfigState::Unloaded;
            let _ = self.ensure_window_load(window, state, host);
            return Ok(modal::toast(
                "没收到保存成功的确认，正在重新读取设置。读完后看一下改动有没有生效。",
            ));
        }
        match tx.phase {
            Phase::Secret => {
                match write_state(&tx.servers, host).and_then(|id| {
                    state
                        .ops
                        .track(id, WindowOp::Config)
                        .inspect_err(|_| host.close(id))
                }) {
                    Ok(()) => {
                        tx.phase = Phase::State;
                        self.config = ConfigState::Saving { owner: window, tx };
                    }
                    Err(e) => {
                        Transaction::cleanup(tx.new_key, host);
                        return Ok(modal::toast(format!(
                            "新设置还没保存（{}），原来的设置没变。请稍后重新连接。",
                            iris_plugin_sdk::error_message(e)
                        )));
                    }
                }
                Ok(Vec::new())
            }
            Phase::State => {
                self.replace_servers(tx.servers, Some(state));
                let unused = tx.old_key.filter(|key| {
                    !self
                        .servers
                        .iter()
                        .any(|c| secret_key(c) == Some(key.as_str()))
                });
                Transaction::cleanup(unused, host);
                let mut commands = modal::source_commands(&self.servers);
                match tx.change {
                    Change::Connect {
                        modal,
                        source_id,
                        item_count,
                    } => {
                        if modal == modal::EDIT_MODAL_ID {
                            state.editing = None;
                        }
                        commands.push(ui::close_modal(Some(modal)));
                        commands.push(HostCommand::OpenSourceFolder {
                            source_id,
                            folder_id: None,
                        });
                        commands.push(ui::toast(format!(
                            "已连通 · {item_count} 项，已保存 WebDAV 位置"
                        )));
                    }
                    Change::Remove => commands.push(ui::toast("已移除 WebDAV 位置")),
                    Change::Cancelled => {}
                }
                Ok(commands)
            }
        }
    }
}
