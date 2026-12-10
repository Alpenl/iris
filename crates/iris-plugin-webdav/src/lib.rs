//! Official WebDAV provider. No filesystem, socket, thread, or process imports.
mod browse;
mod config;
mod media;
mod modal;
mod protocol;

use iris_plugin_sdk::{
    api::{
        SourceManageAction,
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
}

#[derive(Default)]
struct WindowState {
    jobs: BTreeMap<Id, browse::Job>,
    ops: PendingOps<WindowOp>,
    cache: Option<browse::Cache>,
    config: Option<config::Transaction>,
    editing: Option<String>,
}
impl WindowState {
    fn cancel(&mut self, request: Id, host: &mut impl Host) {
        self.ops
            .cancel_where(host, |op| matches!(op, WindowOp::Job(id) if *id == request));
        if let Some(job) = self.jobs.remove(&request) {
            job.cancel(host);
        }
    }
}
#[derive(Default)]
pub struct WebDav {
    servers: Vec<WebDavConnection>,
    loaded: bool,
    loading: Option<(Option<Id>, Id)>,
    config_owner: Option<Id>,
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
            } => self.loaded_result(None, operation_id, result),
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
        if self.config_owner == Some(window) {
            // A cancelled write may already have committed. Reload before any
            // subsequent edit instead of guessing whether the disk was updated.
            self.config_owner = None;
            self.loaded = false;
        }
        if self.loading.is_some_and(|(scope, _)| scope == Some(window)) {
            self.loading = None;
        }
    }
    fn reload(&mut self, scope: Option<Id>, host: &mut impl Host) -> Result<(), ErrorCode> {
        if self.loading.is_none() {
            self.loading = Some((scope, ops::state_read(host, "servers")?));
        }
        Ok(())
    }
    fn loaded_result(
        &mut self,
        scope: Option<Id>,
        id: Id,
        value: Value,
    ) -> Result<Vec<HostCommand>, ErrorCode> {
        if self.loading != Some((scope, id)) {
            return Ok(Vec::new());
        }
        self.loading = None;
        let read: StoreRead = completed(value)?;
        self.servers = config::decode_servers(read.store_value.as_deref())?;
        self.loaded = true;
        Ok(vec![HostCommand::SetSources {
            sources: modal::source_descriptors(&self.servers),
        }])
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
            if self.loading == Some((Some(window), operation_id)) {
                return self.loaded_result(Some(window), operation_id, result);
            }
            let request = match state.ops.take(operation_id) {
                Some(WindowOp::Config) => {
                    return self.config_completed(window, state, result, host);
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
                ));
            }
            return Ok(match job.complete(result, host) {
                Ok(browse::Progress::Pending { commands, next_op }) => {
                    if let Some(op) = next_op
                        && let Err(code) = state.ops.track(op, WindowOp::Job(request))
                    {
                        host.close(op);
                        job.cancel(host);
                        return Ok(browse::failure(request, code));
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
                    browse::failure(request, code)
                }
            });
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
                ));
            }
            return Ok(
                match job
                    .authorized(origin, grant, insecure_auth, host)
                    .and_then(|op| {
                        state
                            .ops
                            .track(op, WindowOp::Job(request_id))
                            .inspect_err(|_| host.close(op))
                    }) {
                    Ok(()) => {
                        state.jobs.insert(request_id, job);
                        Vec::new()
                    }
                    Err(code) => {
                        job.cancel(host);
                        browse::failure(request_id, code)
                    }
                },
            );
        }
        if !self.loaded {
            let _ = self.reload(Some(window), host);
            return Ok(match event {
                HostEvent::SourceBrowse { request_id, .. }
                | HostEvent::SourceResolve { request_id, .. } => {
                    browse::error(request_id, "WebDAV 的设置还在读取。稍等几秒再试。")
                }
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
                        state.editing = Some(conn.id.clone());
                        vec![HostCommand::OpenModal {
                            modal: Box::new(modal::build_modal(
                                Some(conn),
                                conn.auth != protocol::WebDavAuth::None,
                            )),
                        }]
                    }
                    SourceManageAction::Remove => {
                        self.remove_config(window, state, &source_id, host)
                    }
                }
            }
            HostEvent::ModalSubmit { id, values } => {
                self.save_config(window, state, &id, &values, host)
            }
            HostEvent::ModalCancel { id } => {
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
                    return Ok(browse::failure(request_id, ErrorCode::InvalidArgument));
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
                        .unwrap_or_else(|e| browse::failure(request_id, e)));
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
                    return Ok(browse::failure(request_id, ErrorCode::Unsupported));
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
            return browse::failure(request, ErrorCode::Backpressure);
        }
        let Some(conn) = self.servers.iter().find(|c| c.id == source) else {
            return browse::error(
                request,
                "这个 WebDAV 位置已经被移除了。需要的话重新添加一次。",
            );
        };
        match browse::Job::start(request, conn.clone(), intent, state.cache.as_ref(), host) {
            Ok((job, op)) => {
                if let Err(code) = state.ops.track(op, WindowOp::Job(request)) {
                    host.close(op);
                    job.cancel(host);
                    return browse::failure(request, code);
                }
                state.jobs.insert(request, job);
                Vec::new()
            }
            Err(e) => browse::failure(request, e),
        }
    }
}

iris_plugin_sdk::export_typed_plugin!(WebDav, |plugin, event| {
    plugin.event(event, &mut iris_plugin_sdk::client::WasmHost)
});

#[cfg(test)]
mod tests;
