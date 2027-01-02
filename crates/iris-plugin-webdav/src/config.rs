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
#[derive(Clone, Copy, PartialEq, Eq)]
enum Action {
    Save,
    Remove,
}
pub(super) struct Transaction {
    action: Action,
    phase: Phase,
    servers: Vec<WebDavConnection>,
    new_key: Option<String>,
    old_key: Option<String>,
    modal: Option<String>,
    saved_id: Option<String>,
    probe_items: Option<usize>,
    open_after_save: bool,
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
    #[allow(clippy::too_many_arguments)]
    pub(super) fn commit_validated_config(
        &mut self,
        window: Id,
        state: &mut WindowState,
        modal: &str,
        mut validated: modal::ValidatedServer,
        probe_items: Option<usize>,
        open_after_save: bool,
        host: &mut impl Host,
    ) -> Vec<HostCommand> {
        if !self.config.is_loaded() {
            let _ = self.ensure_window_load(window, state, host);
            return modal::toast("WebDAV 的设置还在读取。稍等几秒再试。");
        }
        if self.config.is_saving() {
            return modal::toast("另一个位置的设置正在保存。等它保存完再试。");
        }
        let mut servers = self.servers.clone();
        let existing = servers.iter().find(|c| c.id == validated.conn.id);
        if modal == modal::ADD_MODAL_ID {
            if servers.len() >= 32 {
                return modal::toast("最多只能添加 32 个 WebDAV 位置。先移除不用的再添加。");
            }
            if existing.is_some() {
                validated.conn.id =
                    modal::allocate_id(&servers, &validated.conn.name, &validated.conn.endpoint);
            }
        } else if modal == modal::EDIT_MODAL_ID {
            let Some(old) = existing else {
                return modal::toast("这个位置已经被移除了。需要的话重新添加一次。");
            };
            if validated.secret.is_none()
                && validated.conn.auth != WebDavAuth::None
                && (old.auth != validated.conn.auth
                    || secret_key(old).is_none()
                    || secret_key(old) != validated.conn.credential_key.as_deref())
            {
                return modal::toast("这个位置的凭据刚在另一个窗口改过。请重新打开编辑后再保存。");
            }
        }
        let saved_id = validated.conn.id.clone();
        let old = servers.iter().find(|c| c.id == validated.conn.id);
        let old_key = old.and_then(secret_key).map(str::to_owned);
        let mut new_key = None;
        if validated.secret.is_some() {
            let mut entropy = [0; 16];
            if let Err(e) = host.random(&mut entropy) {
                return modal::toast(format!(
                    "密码没能保存（{}），设置没有改动。稍后再点一次保存。",
                    iris_plugin_sdk::error_message(e)
                ));
            }
            let suffix: String = entropy.iter().map(|b| format!("{b:02x}")).collect();
            let key = format!("cred.{suffix}");
            validated.conn.credential_key = Some(key.clone());
            new_key = Some(key);
        }
        let old_key = old_key.filter(|old| Some(old) != validated.conn.credential_key.as_ref());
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
            return modal::toast("WebDAV 设置太多，存不下了。先移除不用的位置再保存。");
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
                        action: Action::Save,
                        phase,
                        servers,
                        new_key,
                        old_key,
                        modal: Some(modal.into()),
                        saved_id: Some(saved_id),
                        probe_items,
                        open_after_save,
                    },
                };
                Vec::new()
            }
            Err(e) => modal::toast(format!(
                "设置还没保存（{}）。稍后再点一次保存。",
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
                        action: Action::Remove,
                        phase: Phase::State,
                        servers,
                        new_key: None,
                        old_key,
                        modal: None,
                        saved_id: None,
                        probe_items: None,
                        open_after_save: false,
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
        if !completed::<StoreWrite>(result).is_ok_and(|v| v.stored) {
            if matches!(tx.phase, Phase::Secret) {
                Transaction::cleanup(tx.new_key, host);
                return Ok(modal::toast(
                    "密码没能存进系统钥匙串，设置没有改动。稍后再点一次保存。",
                ));
            }
            // A failed StateWrite has no commit receipt. Keep both versions: a
            // cancelled atomic write may already be durable. Reload to reconcile.
            self.config = ConfigState::Unloaded;
            let _ = self.ensure_window_load(window, state, host);
            let msg = match tx.action {
                Action::Save => {
                    "没收到保存成功的确认，正在重新读取设置，原来的密码还在。读完后看一下改动有没有生效。"
                }
                Action::Remove => {
                    "没收到移除成功的确认，正在重新读取设置，原来的密码还在。读完后看一下这个位置有没有移除。"
                }
            };
            return Ok(modal::toast(msg));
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
                            "新设置还没保存（{}），原来的设置没变。稍后再点一次保存。",
                            iris_plugin_sdk::error_message(e)
                        )));
                    }
                }
                Ok(Vec::new())
            }
            Phase::State => {
                self.servers = tx.servers;
                self.reconcile_windows_after_server_change(Some(state));
                Transaction::cleanup(tx.old_key, host);
                let mut commands = modal::source_commands(&self.servers);
                if let Some(id) = tx.modal {
                    if id == modal::EDIT_MODAL_ID {
                        state.editing = None;
                    }
                    commands.push(ui::close_modal(Some(id)));
                }
                if tx.open_after_save
                    && let Some(source_id) = tx.saved_id
                {
                    commands.push(HostCommand::OpenSourceFolder {
                        source_id,
                        folder_id: None,
                    });
                }
                let msg = match (tx.action, tx.probe_items) {
                    (Action::Remove, _) => "已移除 WebDAV 位置".into(),
                    (Action::Save, Some(count)) => {
                        format!("已连通 · {count} 项，已保存 WebDAV 位置")
                    }
                    (Action::Save, None) => "已保存 WebDAV 位置".into(),
                };
                commands.extend(modal::toast(msg));
                Ok(commands)
            }
        }
    }
}
