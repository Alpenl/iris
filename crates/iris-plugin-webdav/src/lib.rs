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

const MAX_PENDING_WINDOW_EVENTS: usize = 8;

enum WindowOp {
    Load,
    Config,
    Job(Id),
    Probe(u64),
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
    probe: Option<Box<probe::ProbeJob>>,
    probe_seq: u64,
    pending_events: Vec<HostEvent<Value>>,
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
        if let Some(job) = self.probe.take() {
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
                let _ = self.reload_global(host);
                Ok(Vec::new())
            }
            HostEvent::Completed {
                operation_id,
                result,
                ..
            } => self.global_load_completed(operation_id, result),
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
    fn reload_global(&mut self, host: &mut impl Host) -> Result<(), ErrorCode> {
        if matches!(self.config, ConfigState::Unloaded) {
            self.config = ConfigState::Loading {
                scope: None,
                op: ops::state_read(host, "servers")?,
            };
        }
        Ok(())
    }
    fn ensure_window_load(
        &mut self,
        window: Id,
        state: &mut WindowState,
        host: &mut impl Host,
    ) -> Result<(), ErrorCode> {
        if state.ops.values().any(|op| matches!(op, WindowOp::Load)) {
            return Ok(());
        }
        let op = ops::state_read(host, "servers")?;
        if let Err(code) = state.ops.track(op, WindowOp::Load) {
            host.close(op);
            return Err(code);
        }
        if matches!(self.config, ConfigState::Unloaded) {
            self.config = ConfigState::Loading {
                scope: Some(window),
                op,
            };
        }
        Ok(())
    }
    fn replace_servers(
        &mut self,
        servers: Vec<WebDavConnection>,
        current: Option<&mut WindowState>,
    ) {
        // An open edit (including an in-flight check) belongs to the connection as
        // originally shown. A stale submission must never overwrite another window's changes.
        let previous = &self.servers;
        let reconcile = |win: &mut WindowState| {
            win.cache = None;
            if let Some(id) = win.editing.as_deref()
                && previous.iter().find(|c| c.id == id) != servers.iter().find(|c| c.id == id)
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
        self.servers = servers;
    }
    fn global_load_completed(
        &mut self,
        id: Id,
        value: Value,
    ) -> Result<Vec<HostCommand>, ErrorCode> {
        if !matches!(self.config, ConfigState::Loading { scope: None, op } if op == id) {
            return Ok(Vec::new());
        }
        self.config = ConfigState::Unloaded;
        let read: StoreRead = completed(value)?;
        self.replace_servers(config::decode_servers(read.store_value.as_deref())?, None);
        self.config = ConfigState::Ready;
        Ok(modal::source_commands(&self.servers))
    }
    fn window_load_completed(
        &mut self,
        window: Id,
        state: &mut WindowState,
        op_id: Id,
        value: Value,
        host: &mut impl Host,
    ) -> Result<Vec<HostCommand>, ErrorCode> {
        let mut commands = Vec::new();
        if !self.config.is_loaded() {
            let decoded = completed::<StoreRead>(value)
                .and_then(|read| config::decode_servers(read.store_value.as_deref()));
            match decoded {
                Ok(servers) => {
                    self.replace_servers(servers, Some(state));
                    self.config = ConfigState::Ready;
                    commands.extend(modal::source_commands(&self.servers));
                }
                Err(code) => {
                    if matches!(
                        self.config,
                        ConfigState::Loading { scope: Some(w), op } if w == window && op == op_id
                    ) {
                        self.config = ConfigState::Unloaded;
                    }
                    let pending = std::mem::take(&mut state.pending_events);
                    return Ok(fail_pending_window_events(pending, code));
                }
            }
        }
        commands.extend(self.drain_pending_window_events(window, state, host));
        Ok(commands)
    }
    fn drain_pending_window_events(
        &mut self,
        window: Id,
        state: &mut WindowState,
        host: &mut impl Host,
    ) -> Vec<HostCommand> {
        let mut commands = Vec::new();
        for pending in std::mem::take(&mut state.pending_events) {
            commands.extend(self.dispatch_loaded_window_event(window, state, pending, host));
        }
        commands
    }
    fn queue_pending_window_event(
        &mut self,
        window: Id,
        state: &mut WindowState,
        event: HostEvent<Value>,
        host: &mut impl Host,
    ) -> Vec<HostCommand> {
        let replace_idx = match &event {
            HostEvent::Command { id, .. } | HostEvent::Action { id, .. } if id == "add_server" => {
                state.pending_events.iter().position(|existing| {
                    matches!(
                        existing,
                        HostEvent::Command { id, .. } | HostEvent::Action { id, .. }
                            if id == "add_server"
                    )
                })
            }
            HostEvent::SourceManage { source_id, action } => {
                state.pending_events.iter().position(|existing| {
                    matches!(
                        existing,
                        HostEvent::SourceManage {
                            source_id: s,
                            action: a,
                        } if s == source_id && a == action
                    )
                })
            }
            HostEvent::ModalSubmit { id, .. } => state.pending_events.iter().position(|existing| {
                matches!(existing, HostEvent::ModalSubmit { id: existing_id, .. } if existing_id == id)
            }),
            HostEvent::SourceBrowse { request_id, .. }
            | HostEvent::SourceResolve { request_id, .. } => {
                let duplicate = state.pending_events.iter().any(|existing| {
                    matches!(
                        existing,
                        HostEvent::SourceBrowse { request_id: r, .. }
                        | HostEvent::SourceResolve { request_id: r, .. }
                            if r == request_id
                    )
                });
                if duplicate {
                    return browse::failure(*request_id, ErrorCode::Backpressure, None);
                }
                None
            }
            _ => return Vec::new(),
        };
        if replace_idx.is_none() && state.pending_events.len() >= MAX_PENDING_WINDOW_EVENTS {
            return match event {
                HostEvent::SourceBrowse { request_id, .. }
                | HostEvent::SourceResolve { request_id, .. } => {
                    browse::failure(request_id, ErrorCode::Backpressure, None)
                }
                _ => modal::toast("WebDAV 的设置还在读取。稍等几秒再试。"),
            };
        }
        if let Err(code) = self.ensure_window_load(window, state, host) {
            return fail_pending_window_event(event, code);
        }
        if let Some(idx) = replace_idx {
            state.pending_events[idx] = event;
        } else {
            state.pending_events.push(event);
        }
        Vec::new()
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
            let request = match state.ops.take(operation_id) {
                Some(WindowOp::Load) => {
                    return self.window_load_completed(window, state, operation_id, result, host);
                }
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
            state.pending_events.retain(|ev| {
                !matches!(
                    ev,
                    HostEvent::SourceBrowse { request_id: r, .. }
                    | HostEvent::SourceResolve { request_id: r, .. }
                        if *r == request_id
                )
            });
            state.cancel(request_id, host);
            return Ok(Vec::new());
        }
        if let HostEvent::ModalCancel { id } = event {
            state.pending_events.retain(|ev| {
                !matches!(ev, HostEvent::ModalSubmit { id: pending_id, .. } if pending_id == &id)
            });
            if state.probe.as_ref().is_some_and(|job| job.modal_id == id) {
                state.clear_probe(host);
            }
            self.cancel_submission(window, &id);
            if id == modal::EDIT_MODAL_ID {
                state.editing = None;
            }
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
                Some(p) if p.origin_request_id == request_id && p.waiting_origin()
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
            return Ok(self.queue_pending_window_event(window, state, event, host));
        }
        let mut commands = Vec::new();
        if !state.pending_events.is_empty() {
            state
                .ops
                .cancel_where(host, |op| matches!(op, WindowOp::Load));
            commands.extend(self.drain_pending_window_events(window, state, host));
        }
        commands.extend(self.dispatch_loaded_window_event(window, state, event, host));
        Ok(commands)
    }
    fn dispatch_loaded_window_event(
        &mut self,
        window: Id,
        state: &mut WindowState,
        event: HostEvent<Value>,
        host: &mut impl Host,
    ) -> Vec<HostCommand> {
        match event {
            HostEvent::Command { id, .. } | HostEvent::Action { id, .. } if id == "add_server" => {
                state.clear_probe(host);
                state.editing = None;
                vec![HostCommand::OpenModal {
                    modal: Box::new(modal::build_modal(None)),
                }]
            }
            HostEvent::SourceManage { source_id, action } => {
                let Some(conn) = self.servers.iter().find(|c| c.id == source_id) else {
                    return modal::toast("找不到这个 WebDAV 位置，它可能已经被移除了。");
                };
                match action {
                    SourceManageAction::Configure => {
                        state.clear_probe(host);
                        state.editing = Some(conn.id.clone());
                        vec![HostCommand::OpenModal {
                            modal: Box::new(modal::build_modal(Some(conn))),
                        }]
                    }
                    SourceManageAction::Remove => {
                        self.remove_config(window, state, &source_id, host)
                    }
                }
            }
            HostEvent::ModalSubmit {
                id,
                values,
                action: None,
            } => self.start_probe(state, id, &values, host),
            HostEvent::ModalSubmit { .. } => {
                modal::toast("不支持这个表单操作。请重新打开表单后再试。")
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
                    return browse::error(
                        request_id,
                        browse::failure_message_for_auth(ErrorCode::InvalidArgument, None),
                        SourceErrorKind::Config,
                        None,
                    );
                }
                let path = protocol::normalize_dav_path(folder_id.as_deref().unwrap_or("/"));
                if let Some(cursor) = page {
                    return state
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
                        .unwrap_or_else(|e| browse::failure(request_id, e, None));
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
                    return browse::failure(request_id, ErrorCode::Unsupported, None);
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
        }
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
        &self,
        state: &mut WindowState,
        modal_id: String,
        values: &BTreeMap<String, String>,
        host: &mut impl Host,
    ) -> Vec<HostCommand> {
        if self.config.is_saving() {
            return modal::toast("另一个位置的设置正在保存。等它保存完再试。");
        }
        let validated = match modal::validate_modal_submit(
            &self.servers,
            &modal_id,
            state.editing.as_deref(),
            values,
        ) {
            Ok(value) => value,
            Err(e) => return modal::toast(e),
        };
        state.clear_probe(host);
        state.probe_seq = state.probe_seq.wrapping_add(1).max(1);
        let seq = state.probe_seq;
        let auth = validated.conn.auth.clone();
        match probe::ProbeJob::start(seq, modal_id, validated, host) {
            Ok((job, op)) => {
                if let Err(code) = state.ops.track(op, WindowOp::Probe(seq)) {
                    host.close(op);
                    job.cancel(host);
                    return modal::toast(browse::failure_message_for_auth(code, Some(&auth)));
                }
                state.probe = Some(Box::new(job));
                Vec::new()
            }
            Err(code) => modal::toast(browse::failure_message_for_auth(code, Some(&auth))),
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
        let Some(mut job) = state.probe.take() else {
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
                state.probe = Some(job);
                Vec::new()
            }
            Err(code) => {
                job.cancel(host);
                modal::toast(browse::failure_message_for_auth(code, Some(&auth)))
            }
        }
    }

    fn probe_completed(
        &mut self,
        window: Id,
        state: &mut WindowState,
        seq: u64,
        result: Value,
        host: &mut impl Host,
    ) -> Vec<HostCommand> {
        let Some(mut job) = state.probe.take_if(|job| job.seq == seq) else {
            return Vec::new();
        };
        let auth = job.validated.conn.auth.clone();
        match job.complete(result, host) {
            Ok(probe::Progress::Pending { commands, next_op }) => {
                if let Some(op) = next_op
                    && let Err(code) = state.ops.track(op, WindowOp::Probe(seq))
                {
                    host.close(op);
                    job.cancel(host);
                    return modal::toast(browse::failure_message_for_auth(code, Some(&auth)));
                }
                state.probe = Some(job);
                commands
            }
            Ok(probe::Progress::Ready { item_count }) => self.commit_validated_config(
                window,
                state,
                job.modal_id,
                job.validated,
                item_count,
                host,
            ),
            Ok(probe::Progress::Failed(message)) => {
                job.cancel(host);
                modal::toast(message)
            }
            Err(code) => {
                job.cancel(host);
                modal::toast(browse::failure_message_for_auth(code, Some(&auth)))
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

fn config_load_failure_message(code: ErrorCode) -> String {
    format!(
        "读取 WebDAV 设置失败（{}）。请稍后再试。",
        iris_plugin_sdk::error_message(code)
    )
}

fn config_load_error_kind(code: ErrorCode) -> SourceErrorKind {
    match code {
        ErrorCode::InvalidArgument => SourceErrorKind::Config,
        _ => SourceErrorKind::Network,
    }
}

fn fail_pending_window_event(event: HostEvent<Value>, code: ErrorCode) -> Vec<HostCommand> {
    let msg = config_load_failure_message(code);
    match event {
        HostEvent::SourceBrowse { request_id, .. }
        | HostEvent::SourceResolve { request_id, .. } => {
            browse::error(request_id, msg, config_load_error_kind(code), None)
        }
        HostEvent::Command { .. }
        | HostEvent::Action { .. }
        | HostEvent::SourceManage { .. }
        | HostEvent::ModalSubmit { .. } => modal::toast(msg),
        _ => Vec::new(),
    }
}

fn fail_pending_window_events(pending: Vec<HostEvent<Value>>, code: ErrorCode) -> Vec<HostCommand> {
    let mut commands = Vec::new();
    let mut toasted = false;
    let msg = config_load_failure_message(code);
    let kind = config_load_error_kind(code);
    for event in pending {
        match event {
            HostEvent::SourceBrowse { request_id, .. }
            | HostEvent::SourceResolve { request_id, .. } => {
                commands.extend(browse::error(request_id, msg.clone(), kind, None));
            }
            HostEvent::Command { .. }
            | HostEvent::Action { .. }
            | HostEvent::SourceManage { .. }
            | HostEvent::ModalSubmit { .. }
                if !toasted =>
            {
                commands.extend(modal::toast(msg.clone()));
                toasted = true;
            }
            _ => {}
        }
    }
    commands
}

#[cfg(test)]
mod tests;
