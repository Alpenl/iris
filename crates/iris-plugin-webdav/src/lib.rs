//! Official WebDAV provider. No filesystem, socket, thread, or process imports.
mod browse;
mod config;
mod media;
mod modal;
mod probe;
mod protocol;

use iris_plugin_sdk::{
    api::{
        SourceErrorKind, SourceManageAction,
        v2::{ErrorCode, HostCommand, HostEvent, Id, task_result::StoreRead},
    },
    client::{Host, completed},
    ops::{self, PendingOps},
    window::WindowMap,
};
use protocol::WebDavConnection;
use serde_json::Value;
use std::collections::BTreeMap;

enum WindowOp {
    Config,
    Job(Id),
    Probe(u64),
}

#[derive(Default)]
enum ProbeState {
    #[default]
    Idle,
    Running(Box<probe::ProbeJob>),
    Verified(probe::ProbeReceipt),
}

#[derive(Default)]
enum ConfigState {
    #[default]
    Unloaded,
    Loading {
        scope: Option<Id>,
        op: Id,
    },
    Ready,
    Saving {
        owner: Id,
        tx: config::Transaction,
    },
}
impl ConfigState {
    fn is_loaded(&self) -> bool {
        matches!(self, Self::Ready | Self::Saving { .. })
    }
    fn is_saving(&self) -> bool {
        matches!(self, Self::Saving { .. })
    }
}

#[derive(Default)]
struct WindowState {
    jobs: BTreeMap<Id, browse::Job>,
    ops: PendingOps<WindowOp>,
    cache: Option<browse::Cache>,
    editing: Option<String>,
    probe: ProbeState,
    probe_seq: u64,
}
impl WindowState {
    fn cancel(&mut self, request: Id, host: &mut impl Host) {
        self.ops
            .cancel_where(host, |op| matches!(op, WindowOp::Job(id) if *id == request));
        if let Some(job) = self.jobs.remove(&request) {
            job.cancel(host);
        }
    }
    fn clear_probe(&mut self, host: &mut impl Host) {
        if let ProbeState::Running(job) = std::mem::take(&mut self.probe) {
            let seq = job.seq;
            self.ops
                .cancel_where(host, |op| matches!(op, WindowOp::Probe(s) if *s == seq));
            job.cancel(host);
        }
    }
}
#[derive(Default)]
pub struct WebDav {
    servers: Vec<WebDavConnection>,
    config: ConfigState,
    windows: WindowMap<WindowState>,
}
impl WebDav {
    pub fn event(
        &mut self,
        event: HostEvent<Value>,
        host: &mut impl Host,
    ) -> Result<Vec<HostCommand>, ErrorCode> {
        match event {
            HostEvent::Init { .. } => {
                let _ = self.reload(None, host);
                Ok(Vec::new())
            }
            HostEvent::Completed {
                operation_id,
                result,
                ..
            } => self.loaded_result(None, operation_id, None, result),
            HostEvent::Window {
                window,
                generation,
                body,
            } => {
                let Some(mut lease) = self.windows.checkout(window, generation) else {
                    return Err(ErrorCode::QuotaExceeded);
                };
                if let Some((old, next)) = lease.generation_changed()
                    && old.context != next.context
                {
                    // Context advances revoke every per-window Control task and handle;
                    // media/seek-only advances preserve in-flight Control HTTP/Storage jobs
                    // and explicit `SourceResolve` cancellations arrive via `RequestCancelled`.
                    self.lost_scope(window);
                    lease.state.ops.clear_revoked();
                    lease.state = WindowState::default();
                }
                let result = self.window(window, &mut lease.state, *body, host);
                self.windows.checkin(lease);
                result
            }
            HostEvent::WindowClosed { window } => {
                self.windows.remove(window);
                self.lost_scope(window);
                Ok(Vec::new())
            }
            HostEvent::Shutdown => {
                *self = Self::default();
                Ok(Vec::new())
            }
            _ => Ok(Vec::new()),
        }
    }
    fn lost_scope(&mut self, window: Id) {
        match &self.config {
            ConfigState::Saving { owner, .. } if *owner == window => {
                // A cancelled write may already have committed. Reload before any
                // subsequent edit instead of guessing whether the disk was updated.
                self.config = ConfigState::Unloaded;
            }
            ConfigState::Loading { scope, .. } if *scope == Some(window) => {
                self.config = ConfigState::Unloaded;
            }
            _ => {}
        }
    }
    fn reload(&mut self, scope: Option<Id>, host: &mut impl Host) -> Result<(), ErrorCode> {
        if matches!(self.config, ConfigState::Unloaded) {
            self.config = ConfigState::Loading {
                scope,
                op: ops::state_read(host, "servers")?,
            };
        }
        Ok(())
    }
    fn reconcile_windows_after_server_change(&mut self, current: Option<&mut WindowState>) {
        let servers = &self.servers;
        let reconcile = |win: &mut WindowState| {
            win.cache = None;
            if matches!(win.probe, ProbeState::Verified(_)) {
                win.probe = ProbeState::Idle;
            }
            if win
                .editing
                .as_deref()
                .is_some_and(|id| !servers.iter().any(|c| c.id == id))
            {
                win.editing = None;
            }
        };
        if let Some(state) = current {
            reconcile(state);
        }
        for win in self.windows.values_mut() {
            reconcile(win);
        }
    }
    fn loaded_result(
        &mut self,
        scope: Option<Id>,
        id: Id,
        current: Option<&mut WindowState>,
        value: Value,
    ) -> Result<Vec<HostCommand>, ErrorCode> {
        if !matches!(self.config, ConfigState::Loading { scope: s, op } if s == scope && op == id) {
            return Ok(Vec::new());
        }
        self.config = ConfigState::Unloaded;
        let read: StoreRead = completed(value)?;
        self.servers = config::decode_servers(read.store_value.as_deref())?;
        self.config = ConfigState::Ready;
        self.reconcile_windows_after_server_change(current);
        Ok(modal::source_commands(&self.servers))
    }
    fn window(
        &mut self,
        window: Id,
        state: &mut WindowState,
        event: HostEvent<Value>,
        host: &mut impl Host,
    ) -> Result<Vec<HostCommand>, ErrorCode> {
        if let HostEvent::Completed {
            operation_id,
            result,
            ..
        } = event
        {
            if matches!(
                self.config,
                ConfigState::Loading { scope: Some(w), op } if w == window && op == operation_id
            ) {
                return self.loaded_result(Some(window), operation_id, Some(state), result);
            }
            let request = match state.ops.take(operation_id) {
                Some(WindowOp::Config) => {
                    return self.config_completed(window, state, result, host);
                }
                Some(WindowOp::Probe(seq)) => {
                    return Ok(self.probe_completed(window, state, seq, result, host));
                }
                Some(WindowOp::Job(request)) => request,
                None => return Ok(Vec::new()),
            };
            let Some(mut job) = state.jobs.remove(&request) else {
                return Ok(Vec::new());
            };
            if !self.servers.iter().any(|c| c == &job.conn) {
                job.cancel(host);
                return Ok(browse::error(
                    request,
                    "这个位置的设置刚改过。重新打开它就能看到新的内容。",
                    SourceErrorKind::Network,
                    None,
                ));
            }
            let outcome = job.complete(result, host);
            return Ok(self.advance_job(state, request, job, outcome, host));
        }
        if let HostEvent::RequestCancelled { request_id } = event {
            state.cancel(request_id, host);
            return Ok(Vec::new());
        }
        if let HostEvent::OriginGranted {
            request_id,
            origin,
            grant,
            insecure_auth,
        } = event
        {
            if matches!(
                &state.probe,
                ProbeState::Running(p) if p.origin_request_id == request_id && p.waiting_origin()
            ) {
                return Ok(self.probe_origin_granted(state, origin, grant, insecure_auth, host));
            }
            let Some(mut job) = state.jobs.remove(&request_id) else {
                return Ok(Vec::new());
            };
            if !job.waiting_origin() {
                state.jobs.insert(request_id, job);
                return Ok(Vec::new());
            }
            if !self.servers.iter().any(|c| c == &job.conn) {
                job.cancel(host);
                return Ok(browse::error(
                    request_id,
                    "这个位置的设置刚改过。重新打开它就能看到新的内容。",
                    SourceErrorKind::Network,
                    None,
                ));
            }
            let outcome = job.authorized(origin, grant, insecure_auth, host);
            return Ok(self.advance_job(state, request_id, job, outcome, host));
        }
        if !self.config.is_loaded() {
            let _ = self.reload(Some(window), host);
            return Ok(match event {
                HostEvent::SourceBrowse { request_id, .. }
                | HostEvent::SourceResolve { request_id, .. } => browse::error(
                    request_id,
                    "WebDAV 的设置还在读取。稍等几秒再试。",
                    SourceErrorKind::Network,
                    None,
                ),
                HostEvent::Command { .. }
                | HostEvent::SourceManage { .. }
                | HostEvent::ModalSubmit { .. } => {
                    modal::toast("WebDAV 的设置还在读取。稍等几秒再试。")
                }
                _ => Vec::new(),
            });
        }
        let commands = match event {
            HostEvent::Command { id, .. } | HostEvent::Action { id, .. } if id == "add_server" => {
                state.clear_probe(host);
                state.editing = None;
                vec![HostCommand::OpenModal {
                    modal: Box::new(modal::build_modal(None, false)),
                }]
            }
            HostEvent::SourceManage { source_id, action } => {
                let Some(conn) = self.servers.iter().find(|c| c.id == source_id) else {
                    return Ok(modal::toast("找不到这个 WebDAV 位置，它可能已经被移除了。"));
                };
                match action {
                    SourceManageAction::Configure => {
                        state.clear_probe(host);
                        state.editing = Some(conn.id.clone());
                        vec![HostCommand::OpenModal {
                            modal: Box::new(modal::build_modal(
                                Some(conn),
                                config::secret_key(conn).is_some(),
                            )),
                        }]
                    }
                    SourceManageAction::Remove => {
                        self.remove_config(window, state, &source_id, host)
                    }
                }
            }
            HostEvent::ModalSubmit { id, values, action } => match action.as_deref() {
                Some(modal::TEST_ACTION_ID) => {
                    self.start_probe(window, state, &id, &values, false, host)
                }
                None => self.start_probe(window, state, &id, &values, true, host),
                Some(_) => modal::toast("不支持这个表单操作。请重新打开表单后再试。"),
            },
            HostEvent::ModalCancel { id } => {
                state.clear_probe(host);
                if id == modal::EDIT_MODAL_ID {
                    state.editing = None;
                }
                Vec::new()
            }
            HostEvent::SourceBrowse {
                request_id,
                source_id,
                folder_id,
                page,
                query,
                filters,
            } => {
                if !filters.is_empty() {
                    return Ok(browse::error(
                        request_id,
                        browse::failure_message_for_auth(ErrorCode::InvalidArgument, None),
                        SourceErrorKind::Config,
                        None,
                    ));
                }
                let path = protocol::normalize_dav_path(folder_id.as_deref().unwrap_or("/"));
                if let Some(cursor) = page {
                    return Ok(state
                        .cache
                        .as_ref()
                        .ok_or(ErrorCode::StaleHandle)
                        .and_then(|cache| {
                            cache.page(
                                request_id,
                                &source_id,
                                folder_id.as_deref(),
                                query.as_deref(),
                                &cursor,
                            )
                        })
                        .unwrap_or_else(|e| browse::failure(request_id, e, None)));
                }
                self.start_job(
                    state,
                    browse::Intent::Browse {
                        path,
                        folder_id,
                        query,
                    },
                    request_id,
                    &source_id,
                    host,
                )
            }
            HostEvent::SourceResolve {
                request_id,
                source_id,
                entry_id,
                variant,
                ..
            } => {
                if variant.is_some() {
                    return Ok(browse::failure(request_id, ErrorCode::Unsupported, None));
                }
                self.start_job(
                    state,
                    browse::Intent::Resolve {
                        entry: protocol::normalize_dav_path(&entry_id),
                    },
                    request_id,
                    &source_id,
                    host,
                )
            }
            _ => Vec::new(),
        };
        Ok(commands)
    }
    fn advance_job(
        &self,
        state: &mut WindowState,
        request: Id,
        job: browse::Job,
        outcome: Result<browse::Progress, ErrorCode>,
        host: &mut impl Host,
    ) -> Vec<HostCommand> {
        let auth = job.conn.auth.clone();
        match outcome {
            Ok(browse::Progress::Pending { commands, next_op }) => {
                if let Some(op) = next_op
                    && let Err(code) = state.ops.track(op, WindowOp::Job(request))
                {
                    host.close(op);
                    job.cancel(host);
                    return browse::failure(request, code, Some(&auth));
                }
                state.jobs.insert(request, job);
                commands
            }
            Ok(browse::Progress::Finished(commands, cache)) => {
                if let Some(cache) = cache {
                    state.cache = Some(*cache);
                }
                commands
            }
            Err(code) => {
                job.cancel(host);
                browse::failure(request, code, Some(&auth))
            }
        }
    }
    fn start_probe(
        &mut self,
        window: Id,
        state: &mut WindowState,
        modal_id: &str,
        values: &BTreeMap<String, String>,
        save_after: bool,
        host: &mut impl Host,
    ) -> Vec<HostCommand> {
        if save_after && self.config.is_saving() {
            return modal::toast("另一个位置的设置正在保存。等它保存完再试。");
        }
        let validated = match modal::validate_modal_submit(
            &self.servers,
            modal_id,
            state.editing.as_deref(),
            values,
        ) {
            Ok(value) => value,
            Err(e) => return modal::toast(e),
        };
        if save_after
            && let ProbeState::Verified(receipt) = &state.probe
            && receipt.conn == validated.conn
            && receipt.secret == validated.secret
        {
            let count = receipt.item_count;
            return self.commit_validated_config(
                window,
                state,
                modal_id,
                validated,
                Some(count),
                true,
                host,
            );
        }
        state.clear_probe(host);
        state.probe_seq = state.probe_seq.wrapping_add(1).max(1);
        let seq = state.probe_seq;
        let auth = validated.conn.auth.clone();
        match probe::ProbeJob::start(seq, modal_id.to_owned(), save_after, validated, host) {
            Ok((job, op)) => {
                if let Err(code) = state.ops.track(op, WindowOp::Probe(seq)) {
                    host.close(op);
                    job.cancel(host);
                    return modal::toast(probe::error_message(code, Some(&auth)));
                }
                state.probe = ProbeState::Running(Box::new(job));
                Vec::new()
            }
            Err(code) => modal::toast(probe::error_message(code, Some(&auth))),
        }
    }

    fn probe_origin_granted(
        &mut self,
        state: &mut WindowState,
        origin: String,
        grant: Option<Id>,
        insecure_auth: bool,
        host: &mut impl Host,
    ) -> Vec<HostCommand> {
        let ProbeState::Running(mut job) = std::mem::take(&mut state.probe) else {
            return Vec::new();
        };
        let seq = job.seq;
        let auth = job.validated.conn.auth.clone();
        match job
            .authorized(origin, grant, insecure_auth, host)
            .and_then(|op| {
                state
                    .ops
                    .track(op, WindowOp::Probe(seq))
                    .inspect_err(|_| host.close(op))
            }) {
            Ok(()) => {
                state.probe = ProbeState::Running(job);
                Vec::new()
            }
            Err(code) => {
                job.cancel(host);
                modal::toast(probe::error_message(code, Some(&auth)))
            }
        }
    }

    fn revalidate_probed_server(
        &self,
        state: &WindowState,
        modal_id: &str,
        validated: &mut modal::ValidatedServer,
    ) -> Result<(), &'static str> {
        if modal_id == modal::EDIT_MODAL_ID {
            if state.editing.as_deref() != Some(validated.conn.id.as_str()) {
                return Err("这个位置已经被移除了。需要的话重新添加一次。");
            }
            let Some(current) = self.servers.iter().find(|c| c.id == validated.conn.id) else {
                return Err("这个位置已经被移除了。需要的话重新添加一次。");
            };
            if validated.secret.is_none()
                && validated.conn.auth != protocol::WebDavAuth::None
                && (current.auth != validated.conn.auth
                    || config::secret_key(current).is_none()
                    || config::secret_key(current) != validated.conn.credential_key.as_deref())
            {
                return Err("这个位置的凭据刚在另一个窗口改过。请重新打开编辑后再保存。");
            }
        } else if modal_id == modal::ADD_MODAL_ID {
            if self.servers.len() >= 32 {
                return Err("最多只能添加 32 个 WebDAV 位置。先移除不用的再添加。");
            }
            if self.servers.iter().any(|c| c.id == validated.conn.id) {
                validated.conn.id = modal::allocate_id(
                    &self.servers,
                    &validated.conn.name,
                    &validated.conn.endpoint,
                );
            }
        } else {
            return Err("这个表单已经过期。请关掉它重新打开。");
        }
        Ok(())
    }

    fn probe_completed(
        &mut self,
        window: Id,
        state: &mut WindowState,
        seq: u64,
        result: Value,
        host: &mut impl Host,
    ) -> Vec<HostCommand> {
        if !matches!(&state.probe, ProbeState::Running(job) if job.seq == seq) {
            return Vec::new();
        }
        let ProbeState::Running(mut job) = std::mem::take(&mut state.probe) else {
            unreachable!();
        };
        let auth = job.validated.conn.auth.clone();
        match job.complete(result, host) {
            Ok(probe::Progress::Pending { commands, next_op }) => {
                if let Some(op) = next_op
                    && let Err(code) = state.ops.track(op, WindowOp::Probe(seq))
                {
                    host.close(op);
                    job.cancel(host);
                    return modal::toast(probe::error_message(code, Some(&auth)));
                }
                state.probe = ProbeState::Running(job);
                commands
            }
            Ok(probe::Progress::Ready { item_count }) => {
                if !self.config.is_loaded() {
                    let _ = self.reload(Some(window), host);
                    return modal::toast("WebDAV 的设置还在读取。稍等几秒再试。");
                }
                if let Err(msg) =
                    self.revalidate_probed_server(state, &job.modal_id, &mut job.validated)
                {
                    return modal::toast(msg);
                }
                state.probe = ProbeState::Verified(probe::ProbeReceipt {
                    conn: job.validated.conn.clone(),
                    secret: job.validated.secret.clone(),
                    item_count,
                });
                if job.save_after {
                    self.commit_validated_config(
                        window,
                        state,
                        &job.modal_id,
                        job.validated,
                        Some(item_count),
                        true,
                        host,
                    )
                } else {
                    let existing = if job.modal_id == modal::EDIT_MODAL_ID {
                        let Some(found) = state
                            .editing
                            .as_deref()
                            .filter(|id| *id == job.validated.conn.id)
                            .and_then(|id| self.servers.iter().find(|c| c.id == id))
                        else {
                            state.probe = ProbeState::Idle;
                            return modal::toast("这个位置已经被移除了。需要的话重新添加一次。");
                        };
                        Some(found)
                    } else {
                        None
                    };
                    let has_secret = existing.is_some_and(|c| config::secret_key(c).is_some());
                    vec![HostCommand::OpenModal {
                        modal: Box::new(modal::build_modal_with_probe(
                            existing,
                            has_secret,
                            Some(item_count),
                        )),
                    }]
                }
            }
            Ok(probe::Progress::Failed(message)) => {
                job.cancel(host);
                modal::toast(message)
            }
            Err(code) => {
                job.cancel(host);
                modal::toast(probe::error_message(code, Some(&auth)))
            }
        }
    }

    fn start_job(
        &self,
        state: &mut WindowState,
        intent: browse::Intent,
        request: Id,
        source: &str,
        host: &mut impl Host,
    ) -> Vec<HostCommand> {
        let count = state.jobs.len() + self.windows.values().map(|w| w.jobs.len()).sum::<usize>();
        let same_intent = state.jobs.values().any(|j| j.same_intent(&intent));
        if same_intent || count >= 8 || state.jobs.contains_key(&request) {
            return browse::failure(request, ErrorCode::Backpressure, None);
        }
        let Some(conn) = self.servers.iter().find(|c| c.id == source) else {
            return browse::error(
                request,
                "这个 WebDAV 位置已经被移除了。需要的话重新添加一次。",
                SourceErrorKind::NotFound,
                None,
            );
        };
        let auth = conn.auth.clone();
        match browse::Job::start(request, conn.clone(), intent, state.cache.as_ref(), host) {
            Ok((job, op)) => {
                if let Err(code) = state.ops.track(op, WindowOp::Job(request)) {
                    host.close(op);
                    job.cancel(host);
                    return browse::failure(request, code, Some(&auth));
                }
                state.jobs.insert(request, job);
                Vec::new()
            }
            Err(e) => browse::failure(request, e, Some(&auth)),
        }
    }
}

iris_plugin_sdk::export_typed_plugin!(WebDav, |plugin, event| {
    plugin.event(event, &mut iris_plugin_sdk::client::WasmHost)
});

#[cfg(test)]
mod tests;
