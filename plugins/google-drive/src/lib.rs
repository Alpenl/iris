//! Multi-account Google Drive (`community.gdrive`) ABI v2 Wasm plugin.
//! Supports up to 24 simultaneous Google accounts, 4 OAuth 2.0 login modes,
//! strict 1-in-flight serialized storage/vault access, single-flight token
//! refresh, virtual root navigation, remote search, sidecar subtitles, and
//! `DirectHttp` range streaming.

pub mod api;
pub mod auth;
pub mod browse;
pub mod config;
pub mod modal;

use std::collections::BTreeMap;

use iris_plugin_sdk::{
    api::{
        SourceManageAction,
        v2::{
            ErrorCode, Generation, HostCommand, HostEvent, Id,
            task_result::{AuthBegin, StoreRead, StoreWrite},
        },
    },
    client::{Host, completed},
    ops::{self, PendingOps},
    ui,
    window::WindowMap,
};
use serde_json::Value;

use crate::api::{AboutResponse, DriveLocation, SCOPE_DRIVE_FILE, resolve_location};
use crate::auth::{
    ActiveAuthFlow, AuthDraft, DeviceCodeResponse, DeviceFlowSession, HttpFetch, HttpFetchStep,
    LOOPBACK_CALLBACK_PATH, POLL_DEVICE_ACTION_ID, PastePkceSession, build_google_auth_url,
    decode_open_auth_result, decode_token_response, now_epoch_ms, now_epoch_secs,
    parse_imported_token_payload, parse_pasted_auth_input, plan_account_commit,
    start_about_discovery, start_background_refresh_http, start_code_exchange,
    start_device_code_request, start_device_token_poll, start_refresh_token_validation,
    translate_oauth_error,
};
use crate::browse::{
    Job, JobIntent, JobOutcome, JobStage, OverflowCache, build_hub_page, normalize_opt_query,
    source_error, source_failure, unauthenticated_page,
};
use crate::config::{
    AccountRecord, AccountSecret, AuthMode, BROWSE_MIN_TTL_SECS, CachedToken, MAX_ACCOUNTS,
    RESOLVE_MIN_TTL_SECS, StorageQueue, StoreStep, clean_descriptor_text, decode_accounts_state,
    encode_accounts_state, source_descriptors,
};
use crate::modal::{
    ACCOUNT_MODAL_ID, ACTION_CANCEL_AUTH_FLOW, ACTION_CLOSE_MANAGE, ACTION_COPY_DEVICE_CODE,
    ACTION_COPY_LOOPBACK_URL, ACTION_COPY_PASTE_URL, ACTION_OPEN_ADD_ACCOUNT,
    ACTION_POLL_DEVICE_NOW, ACTION_RESET_DEVICE_FLOW, ACTION_RESET_PASTE_PKCE, ACTION_SWITCH_MODE,
    ACTION_SWITCH_TOKEN_KIND, MANAGE_MODAL_ID, PREFIX_CONFIGURE_ACCOUNT, PREFIX_REMOVE_ACCOUNT,
    build_account_modal, build_manage_modal, require_client_id, sync_draft_from_submit,
};

const MAX_ACTIVE_JOBS: usize = 8;

#[derive(Clone, Debug, PartialEq, Eq)]
enum WindowOp {
    Job(Id),
    Auth,
    Refresh(String),
}

#[derive(Default)]
struct WindowState {
    jobs: BTreeMap<Id, Job>,
    ops: PendingOps<WindowOp>,
    overflow_cache: Option<Box<OverflowCache>>,
    editing: Option<String>,
    draft: AuthDraft,
    auth_flow: Option<ActiveAuthFlow>,
    manage_open: bool,
}

impl WindowState {
    fn cancel_job(&mut self, request_id: Id, host: &mut impl Host) {
        self.ops.cancel_where(
            host,
            |op| matches!(op, WindowOp::Job(id) if *id == request_id),
        );
        if let Some(job) = self.jobs.remove(&request_id) {
            job.cancel(host);
        }
    }

    fn cancel_auth_flow(&mut self, host: &mut impl Host) {
        self.ops
            .cancel_where(host, |op| matches!(op, WindowOp::Auth));
        if let Some(flow) = self.auth_flow.take() {
            flow.cancel(host);
        }
        self.draft.loopback_auth_url = None;
        if let Some(df) = &mut self.draft.device_flow {
            df.poll_in_flight = false;
        }
    }
}

struct RefreshFlight {
    owner_window: Id,
    fetch: HttpFetch,
    waiters: Vec<(Id, Id)>,
}

#[derive(Default)]
pub struct GDrive {
    accounts: Vec<AccountRecord>,
    loaded: bool,
    corrupt_state: bool,
    storage: StorageQueue,
    secrets: BTreeMap<String, AccountSecret>,
    token_cache: BTreeMap<String, CachedToken>,
    refreshes: BTreeMap<String, RefreshFlight>,
    windows: WindowMap<WindowState>,
    entropy_nonce: u64,
    page_serial: u64,
}

impl GDrive {
    pub fn event(
        &mut self,
        event: HostEvent<Value>,
        host: &mut impl Host,
    ) -> Result<Vec<HostCommand>, ErrorCode> {
        match event {
            HostEvent::Init { .. } => {
                self.storage.ensure_load_accounts(false);
                let _ = self.storage.pump(None, host);
                Ok(Vec::new())
            }
            HostEvent::Completed {
                operation_id,
                result,
                ..
            } => {
                if let Some(step) = self.storage.take_completed(operation_id) {
                    let mut dummy_win = WindowState::default();
                    let cmds =
                        self.on_store_step_completed(None, &mut dummy_win, step, result, host)?;
                    let _ = self.storage.pump(None, host);
                    return Ok(cmds);
                }
                Ok(Vec::new())
            }
            HostEvent::Window {
                window,
                generation,
                body,
            } => {
                let Some(mut lease) = self.windows.checkout(window, generation) else {
                    return Err(ErrorCode::QuotaExceeded);
                };
                if let Some((old, next)) = lease.generation_changed() {
                    self.on_window_scope_revoked(window, &mut lease.state, old, next);
                }
                let result = self.handle_window_event(window, &mut lease.state, *body, host);
                let _ = self.storage.pump(Some(window), host);
                self.windows.checkin(lease);
                result
            }
            HostEvent::WindowClosed { window } => {
                if let Some(mut removed) = self.windows.remove(window) {
                    removed.ops.clear_revoked();
                }
                self.cleanup_revoked_window_links(window, true);
                Ok(Vec::new())
            }
            HostEvent::Shutdown => {
                *self = Self::default();
                Ok(Vec::new())
            }
            _ => Ok(Vec::new()),
        }
    }

    fn on_window_scope_revoked(
        &mut self,
        window: Id,
        state: &mut WindowState,
        old: Generation,
        next: Generation,
    ) {
        let same_context = old.context == next.context;
        let overflow_cache = same_context.then(|| state.overflow_cache.take()).flatten();
        let editing = same_context.then(|| state.editing.take()).flatten();
        let preserve_loopback = same_context
            && state
                .auth_flow
                .as_ref()
                .is_some_and(ActiveAuthFlow::is_loopback_listener);
        let preserved_auth_ops: Vec<Id> = if preserve_loopback {
            state
                .ops
                .iter()
                .filter(|(_, op)| matches!(op, WindowOp::Auth))
                .map(|(id, _)| id)
                .collect()
        } else {
            Vec::new()
        };
        let auth_flow = preserve_loopback.then(|| state.auth_flow.take()).flatten();
        let draft = if same_context {
            let mut d = std::mem::take(&mut state.draft);
            if !preserve_loopback {
                d.loopback_auth_url = None;
            }
            if let Some(df) = &mut d.device_flow {
                df.poll_in_flight = false;
            }
            d
        } else {
            AuthDraft::default()
        };
        let manage_open = same_context && state.manage_open;

        // Never call `host.close` on handles belonging to a revoked host scope.
        // Note: `State*`, `Secret*`, `BeginAuth`, and `OpenAuth` are context-scoped
        // (`(window, generation.context)`), so they survive media/seek advances (`same_context`).
        state.ops.clear_revoked();
        let mut ops = PendingOps::default();
        for id in preserved_auth_ops {
            let _ = ops.track(id, WindowOp::Auth);
        }
        *state = WindowState {
            ops,
            overflow_cache,
            editing,
            draft,
            auth_flow,
            manage_open,
            ..Default::default()
        };
        self.cleanup_revoked_window_links(window, !same_context);
    }

    fn cleanup_revoked_window_links(&mut self, window: Id, context_lost: bool) {
        if context_lost && self.storage.on_lost_window_scope(window) {
            self.loaded = false;
        }
        let affected_accounts: Vec<String> = self
            .refreshes
            .iter()
            .filter(|(_, rf)| {
                rf.owner_window == window || rf.waiters.iter().any(|(w, _)| *w == window)
            })
            .map(|(acct_id, _)| acct_id.clone())
            .collect();
        for acct_id in affected_accounts {
            if let Some(mut rf) = self.refreshes.remove(&acct_id) {
                rf.waiters.retain(|(w, _)| *w != window);
                if rf.owner_window != window && !rf.waiters.is_empty() {
                    self.refreshes.insert(acct_id, rf);
                }
            }
        }
    }

    fn handle_window_event(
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
            if let Some(step) = self.storage.take_completed(operation_id) {
                let cmds = self.on_store_step_completed(Some(window), state, step, result, host)?;
                let _ = self.storage.pump(Some(window), host);
                return Ok(cmds);
            }
            if let Some(op) = state.ops.take(operation_id) {
                return self.on_window_op_completed(window, state, op, result, host);
            }
            // Fallback for multi-window MockHost tests delivering a sibling-resumed op completion.
            let sibling_owner = self
                .windows
                .iter()
                .find_map(|(w_id, w_state)| w_state.ops.contains(operation_id).then_some(w_id));
            if let Some(sib_win) = sibling_owner
                && let Some(sib_gen) = self.windows.generation(&sib_win)
                && let Some(mut sib_lease) = self.windows.checkout(sib_win, sib_gen)
            {
                let res = if let Some(op) = sib_lease.state.ops.take(operation_id) {
                    self.on_window_op_completed(sib_win, &mut sib_lease.state, op, result, host)
                } else {
                    Ok(Vec::new())
                };
                self.windows.checkin(sib_lease);
                return res;
            }
            return Ok(Vec::new());
        }

        if let HostEvent::RequestCancelled { request_id } = event {
            state.cancel_job(request_id, host);
            self.remove_refresh_waiter(window, request_id, state, host);
            return Ok(Vec::new());
        }

        if self.corrupt_state {
            return Ok(match event {
                HostEvent::SourceBrowse { request_id, .. }
                | HostEvent::SourceResolve { request_id, .. } => source_error(
                    request_id,
                    "Google Drive 账号配置数据损坏，已进入只读保护模式以保留原文件",
                ),
                HostEvent::Command { .. }
                | HostEvent::Action { .. }
                | HostEvent::SourceManage { .. }
                | HostEvent::ModalSubmit { .. } => {
                    modal::toast("账号状态数据解析失败，已阻止覆盖写入以保护磁盘原件")
                }
                _ => Vec::new(),
            });
        }

        if !self.loaded {
            self.storage.ensure_load_accounts(false);
            let _ = self.storage.pump(Some(window), host);
            return Ok(match event {
                HostEvent::SourceBrowse { request_id, .. }
                | HostEvent::SourceResolve { request_id, .. } => {
                    source_error(request_id, "正在加载 Google Drive 账号配置，请稍后重试")
                }
                HostEvent::Command { .. }
                | HostEvent::SourceManage { .. }
                | HostEvent::ModalSubmit { .. } => {
                    modal::toast("正在读取 Google Drive 账号列表，请稍后重试")
                }
                _ => Vec::new(),
            });
        }

        match event {
            HostEvent::Command { id, .. } => self.handle_command(state, &id, host),
            HostEvent::Action { id, value, .. } => {
                self.handle_action(window, state, &id, value.as_deref(), host)
            }
            HostEvent::SourceManage { source_id, action } => {
                self.handle_source_manage(window, state, &source_id, action, host)
            }
            HostEvent::ModalSubmit { id, values } => {
                self.handle_modal_submit(window, state, &id, &values, host)
            }
            HostEvent::ModalCancel { id } => {
                if id == ACCOUNT_MODAL_ID {
                    state.cancel_auth_flow(host);
                    state.editing = None;
                    state.draft.status_message = None;
                    state.draft.device_flow = None;
                } else if id == MANAGE_MODAL_ID {
                    state.manage_open = false;
                }
                Ok(Vec::new())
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
                    return Ok(source_failure(request_id, ErrorCode::InvalidArgument));
                }
                self.handle_source_browse(
                    window, state, request_id, &source_id, folder_id, page, query, host,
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
                    return Ok(source_failure(request_id, ErrorCode::Unsupported));
                }
                self.handle_source_resolve(window, state, request_id, &source_id, entry_id, host)
            }
            _ => Ok(Vec::new()),
        }
    }

    fn handle_command(
        &mut self,
        state: &mut WindowState,
        id: &str,
        host: &mut impl Host,
    ) -> Result<Vec<HostCommand>, ErrorCode> {
        match id {
            "add_account" => Ok(self.open_add_account_modal(state, host)),
            "manage_accounts" => {
                state.cancel_auth_flow(host);
                state.manage_open = true;
                Ok(vec![HostCommand::OpenModal {
                    modal: Box::new(build_manage_modal(&self.accounts)),
                }])
            }
            _ => Ok(Vec::new()),
        }
    }

    fn open_add_account_modal(
        &self,
        state: &mut WindowState,
        host: &mut impl Host,
    ) -> Vec<HostCommand> {
        if self.accounts.len() >= MAX_ACCOUNTS {
            return modal::toast(format!("已达到 {MAX_ACCOUNTS} 个 Google Drive 账号上限"));
        }
        state.cancel_auth_flow(host);
        state.manage_open = false;
        state.editing = None;
        state.draft = AuthDraft::for_new_account();
        let now_ms = now_epoch_ms(host);
        vec![HostCommand::OpenModal {
            modal: Box::new(build_account_modal(None, &state.draft, false, now_ms)),
        }]
    }

    fn open_configure_account_modal(
        &self,
        state: &mut WindowState,
        account_id: &str,
        host: &mut impl Host,
    ) -> Vec<HostCommand> {
        let Some(acct) = self.accounts.iter().find(|a| a.account_id == account_id) else {
            return modal::toast("未找到该 Google Drive 账号");
        };
        state.cancel_auth_flow(host);
        state.manage_open = false;
        state.editing = Some(acct.account_id.clone());
        state.draft = AuthDraft::for_existing_account(acct);
        let now_ms = now_epoch_ms(host);
        vec![HostCommand::OpenModal {
            modal: Box::new(build_account_modal(Some(acct), &state.draft, false, now_ms)),
        }]
    }

    fn reopen_current_account_modal(
        &self,
        state: &WindowState,
        host: &mut impl Host,
    ) -> HostCommand {
        let existing = state
            .editing
            .as_deref()
            .and_then(|id| self.accounts.iter().find(|a| a.account_id == id));
        let now_ms = now_epoch_ms(host);
        HostCommand::OpenModal {
            modal: Box::new(build_account_modal(
                existing,
                &state.draft,
                state.auth_flow.is_some(),
                now_ms,
            )),
        }
    }

    fn handle_action(
        &mut self,
        window: Id,
        state: &mut WindowState,
        id: &str,
        value: Option<&str>,
        host: &mut impl Host,
    ) -> Result<Vec<HostCommand>, ErrorCode> {
        // ViewTimer periodic tick (`user_initiated == false`): MUST NEVER emit CopyToClipboard.
        if id == POLL_DEVICE_ACTION_ID {
            return self.poll_device_flow(state, false, host);
        }
        if id == ACTION_POLL_DEVICE_NOW {
            return self.poll_device_flow(state, true, host);
        }

        match id {
            "add_account" | ACTION_OPEN_ADD_ACCOUNT => Ok(self.open_add_account_modal(state, host)),
            "manage_accounts" => self.handle_command(state, "manage_accounts", host),
            ACTION_CLOSE_MANAGE => {
                state.manage_open = false;
                Ok(vec![ui::close_modal(Some(MANAGE_MODAL_ID.into()))])
            }
            ACTION_SWITCH_MODE => {
                if let Some(new_mode) = value.map(str::trim).filter(|s| !s.is_empty()) {
                    state.cancel_auth_flow(host);
                    state.draft.mode = new_mode.to_owned();
                    state.draft.status_message = None;
                    if new_mode == "desktop_paste"
                        && state.draft.paste_pkce.is_none()
                        && let Ok(pkce) = PastePkceSession::generate(&state.draft.client_id, host)
                    {
                        state.draft.paste_pkce = Some(pkce);
                    }
                }
                Ok(vec![self.reopen_current_account_modal(state, host)])
            }
            ACTION_SWITCH_TOKEN_KIND => {
                if let Some(kind) = value.map(str::trim).filter(|s| !s.is_empty()) {
                    state.draft.token_kind = kind.to_owned();
                    state.draft.status_message = None;
                }
                Ok(vec![self.reopen_current_account_modal(state, host)])
            }
            ACTION_COPY_LOOPBACK_URL => {
                if let Some(url) = state.draft.loopback_auth_url.clone() {
                    Ok(vec![
                        HostCommand::CopyToClipboard { text: url },
                        ui::toast("已复制 Google 授权链接到剪贴板"),
                    ])
                } else {
                    Ok(modal::toast("当前没有进行中的浏览器授权链接"))
                }
            }
            ACTION_COPY_PASTE_URL => {
                if let Some(url) = state
                    .draft
                    .paste_pkce
                    .as_ref()
                    .and_then(|p| p.auth_url.clone())
                {
                    Ok(vec![
                        HostCommand::CopyToClipboard { text: url },
                        ui::toast("已复制 PKCE 授权链接到剪贴板"),
                    ])
                } else {
                    Ok(modal::toast("请先填写 Client ID 生成授权链接"))
                }
            }
            ACTION_COPY_DEVICE_CODE => {
                if let Some(code) = state
                    .draft
                    .device_flow
                    .as_ref()
                    .map(|df| df.user_code.clone())
                {
                    Ok(vec![
                        HostCommand::CopyToClipboard { text: code },
                        ui::toast("已复制设备验证码到剪贴板"),
                    ])
                } else {
                    Ok(modal::toast("请先获取设备验证码"))
                }
            }
            ACTION_RESET_PASTE_PKCE => {
                state.cancel_auth_flow(host);
                state.draft.paste_pkce =
                    PastePkceSession::generate(&state.draft.client_id, host).ok();
                state.draft.status_message = Some("已重新生成新的 PKCE 授权挑战与链接。".into());
                Ok(vec![self.reopen_current_account_modal(state, host)])
            }
            ACTION_RESET_DEVICE_FLOW => {
                state.cancel_auth_flow(host);
                state.draft.device_flow = None;
                state.draft.status_message =
                    Some("已重置设备验证码，请点击底部按钮重新获取。".into());
                Ok(vec![self.reopen_current_account_modal(state, host)])
            }
            ACTION_CANCEL_AUTH_FLOW => {
                state.cancel_auth_flow(host);
                state.draft.status_message = Some("已取消等待浏览器授权回调。".into());
                Ok(vec![self.reopen_current_account_modal(state, host)])
            }
            _ => {
                if let Some(account_id) = id.strip_prefix(PREFIX_CONFIGURE_ACCOUNT) {
                    return Ok(self.open_configure_account_modal(state, account_id, host));
                }
                if let Some(account_id) = id.strip_prefix(PREFIX_REMOVE_ACCOUNT) {
                    return Ok(self.begin_remove_account(
                        window,
                        state,
                        account_id,
                        state.manage_open,
                        host,
                    ));
                }
                Ok(Vec::new())
            }
        }
    }

    fn handle_source_manage(
        &mut self,
        window: Id,
        state: &mut WindowState,
        source_id: &str,
        action: SourceManageAction,
        host: &mut impl Host,
    ) -> Result<Vec<HostCommand>, ErrorCode> {
        match action {
            SourceManageAction::Configure => {
                Ok(self.open_configure_account_modal(state, source_id, host))
            }
            SourceManageAction::Remove => {
                Ok(self.begin_remove_account(window, state, source_id, false, host))
            }
        }
    }

    fn cancel_any_plugin_loopback_listener(
        &mut self,
        active_state: &mut WindowState,
        host: &mut impl Host,
    ) {
        if active_state
            .auth_flow
            .as_ref()
            .is_some_and(ActiveAuthFlow::is_loopback_listener)
        {
            active_state.cancel_auth_flow(host);
        }
        for (_, win) in self.windows.iter_mut() {
            if win
                .auth_flow
                .as_ref()
                .is_some_and(ActiveAuthFlow::is_loopback_listener)
            {
                win.cancel_auth_flow(host);
            }
        }
    }

    fn handle_modal_submit(
        &mut self,
        window: Id,
        state: &mut WindowState,
        modal_id: &str,
        values: &BTreeMap<String, String>,
        host: &mut impl Host,
    ) -> Result<Vec<HostCommand>, ErrorCode> {
        if modal_id != ACCOUNT_MODAL_ID {
            return Ok(Vec::new());
        }
        if self.storage.has_pending_mutation() {
            return Ok(modal::toast("另一项账号变更正在写入存储，请稍后重试"));
        }

        if let Err(msg) = sync_draft_from_submit(&mut state.draft, values) {
            state.draft.status_message = Some(msg.clone());
            return Ok(vec![
                self.reopen_current_account_modal(state, host),
                ui::toast(msg),
            ]);
        }

        match state.draft.mode.as_str() {
            "settings_only" => {
                let Some(edit_id) = state.editing.as_deref() else {
                    return Ok(modal::toast("未找到正在编辑的账号，请重新打开配置"));
                };
                let Some(idx) = self.accounts.iter().position(|a| a.account_id == edit_id) else {
                    state.editing = None;
                    return Ok(modal::toast("该账号已被移除，请重新打开配置"));
                };
                let mut updated = self.accounts.clone();
                if !state.draft.display_name.trim().is_empty() {
                    updated[idx].display_name =
                        clean_descriptor_text(state.draft.display_name.trim(), 256);
                }
                updated[idx].default_root = state.draft.default_root.clone();
                updated[idx].acknowledge_abuse = state.draft.acknowledge_abuse;

                let state_json = match encode_accounts_state(&updated) {
                    Ok(j) => j,
                    Err(_) => return Ok(modal::toast("账号配置超出存储配额限制")),
                };
                self.storage.enqueue_back(StoreStep::UpdatePrefsState {
                    window,
                    accounts: updated,
                    state_json,
                    close_modal: Some(ACCOUNT_MODAL_ID.into()),
                    toast_msg: "Google Drive 账号偏好设置已保存".into(),
                });
                let _ = self.storage.pump(Some(window), host);
                Ok(Vec::new())
            }

            "desktop_loopback" => {
                let client_id = match require_client_id(&state.draft.client_id) {
                    Ok(id) => id,
                    Err(msg) => {
                        state.draft.status_message = Some(msg.clone());
                        return Ok(vec![
                            self.reopen_current_account_modal(state, host),
                            ui::toast(msg),
                        ]);
                    }
                };
                let client_secret = self.resolve_effective_client_secret(state, &client_id);

                // Host `Resource::Auth` allows 1 concurrent loopback transaction per plugin.
                self.cancel_any_plugin_loopback_listener(state, host);
                state.cancel_auth_flow(host);

                match ops::auth_begin(host, LOOPBACK_CALLBACK_PATH, None) {
                    Ok(op) => {
                        if let Err(code) = state.ops.track(op, WindowOp::Auth) {
                            host.close(op);
                            return Ok(modal::toast(format!(
                                "无法启动本地回调监听：{}",
                                iris_plugin_sdk::error_message(code)
                            )));
                        }
                        state.auth_flow = Some(ActiveAuthFlow::LoopbackBegin {
                            client_id,
                            client_secret,
                        });
                        state.draft.status_message =
                            Some("正在启动本地 127.0.0.1 PKCE 回调监听…".into());
                        Ok(vec![self.reopen_current_account_modal(state, host)])
                    }
                    Err(code) => {
                        let msg = format!(
                            "启动本地授权监听失败：{}",
                            iris_plugin_sdk::error_message(code)
                        );
                        state.draft.status_message = Some(msg.clone());
                        Ok(vec![
                            self.reopen_current_account_modal(state, host),
                            ui::toast(msg),
                        ])
                    }
                }
            }

            "desktop_paste" => {
                let client_id = match require_client_id(&state.draft.client_id) {
                    Ok(id) => id,
                    Err(msg) => {
                        state.draft.status_message = Some(msg.clone());
                        return Ok(vec![
                            self.reopen_current_account_modal(state, host),
                            ui::toast(msg),
                        ]);
                    }
                };
                let client_secret = self.resolve_effective_client_secret(state, &client_id);
                let pasted = values
                    .get("pasted_callback")
                    .map(String::as_str)
                    .unwrap_or("")
                    .trim();

                if pasted.is_empty() {
                    // Step 1: Generate or re-bind guest PKCE URL and update the live modal.
                    state.cancel_auth_flow(host);
                    let pkce_res = match &mut state.draft.paste_pkce {
                        Some(existing)
                            if existing.client_id == client_id || existing.client_id.is_empty() =>
                        {
                            existing.bind_client_id(&client_id).map(|_| ())
                        }
                        _ => PastePkceSession::generate(&client_id, host).map(|p| {
                            state.draft.paste_pkce = Some(p);
                        }),
                    };
                    return match pkce_res {
                        Ok(()) => {
                            state.draft.status_message = Some(
                                "PKCE 授权链接已就绪：请点击下方链接在浏览器完成授权，然后将跳转后的 127.0.0.1 地址栏链接粘贴回来并提交。".into(),
                            );
                            Ok(vec![self.reopen_current_account_modal(state, host)])
                        }
                        Err(code) => {
                            let msg = format!(
                                "生成 PKCE 挑战失败：{}",
                                iris_plugin_sdk::error_message(code)
                            );
                            state.draft.status_message = Some(msg.clone());
                            Ok(vec![
                                self.reopen_current_account_modal(state, host),
                                ui::toast(msg),
                            ])
                        }
                    };
                }

                // Step 2: Parse pasted redirect URL / query / code and exchange via PKCE.
                if state.draft.paste_pkce.is_none() {
                    state.draft.paste_pkce = Some(PastePkceSession::generate(&client_id, host)?);
                }
                let pkce = state.draft.paste_pkce.as_ref().expect("initialized");
                let code = match parse_pasted_auth_input(pasted, Some(&pkce.state)) {
                    Ok(c) => c,
                    Err(msg) => {
                        state.draft.status_message = Some(msg.clone());
                        return Ok(vec![
                            self.reopen_current_account_modal(state, host),
                            ui::toast(msg),
                        ]);
                    }
                };
                let verifier = pkce.code_verifier.clone();
                state.cancel_auth_flow(host);
                match start_code_exchange(
                    AuthMode::DesktopPaste,
                    client_id,
                    client_secret,
                    &code,
                    &verifier,
                    auth::PASTE_REDIRECT_URI,
                    host,
                ) {
                    Ok((flow, op)) => {
                        if let Err(err) = state.ops.track(op, WindowOp::Auth) {
                            host.close(op);
                            flow.cancel(host);
                            return Ok(modal::toast(iris_plugin_sdk::error_message(err)));
                        }
                        state.auth_flow = Some(flow);
                        state.draft.status_message = Some("正在向 Google 交换 OAuth 令牌…".into());
                        Ok(vec![self.reopen_current_account_modal(state, host)])
                    }
                    Err(err) => Ok(modal::toast(format!(
                        "无法发起令牌交换：{}",
                        iris_plugin_sdk::error_message(err)
                    ))),
                }
            }

            "device_code" => {
                let client_id = match require_client_id(&state.draft.client_id) {
                    Ok(id) => id,
                    Err(msg) => {
                        state.draft.status_message = Some(msg.clone());
                        return Ok(vec![
                            self.reopen_current_account_modal(state, host),
                            ui::toast(msg),
                        ]);
                    }
                };
                let client_secret = self.resolve_effective_client_secret(state, &client_id);
                let scope = if state.draft.device_scope.trim().is_empty() {
                    SCOPE_DRIVE_FILE.to_owned()
                } else {
                    state.draft.device_scope.trim().to_owned()
                };
                state.cancel_auth_flow(host);
                state.draft.device_flow = None;
                match start_device_code_request(client_id, client_secret, scope, host) {
                    Ok((flow, op)) => {
                        if let Err(err) = state.ops.track(op, WindowOp::Auth) {
                            host.close(op);
                            flow.cancel(host);
                            return Ok(modal::toast(iris_plugin_sdk::error_message(err)));
                        }
                        state.auth_flow = Some(flow);
                        state.draft.status_message = Some("正在请求 Google 设备授权验证码…".into());
                        Ok(vec![self.reopen_current_account_modal(state, host)])
                    }
                    Err(err) => Ok(modal::toast(format!(
                        "请求设备验证码失败：{}",
                        iris_plugin_sdk::error_message(err)
                    ))),
                }
            }

            "token_import" => {
                let expect_refresh = state.draft.token_kind != "access_token";
                let raw_payload = values
                    .get("token_payload")
                    .map(String::as_str)
                    .unwrap_or("");
                let imported = match parse_imported_token_payload(raw_payload, expect_refresh) {
                    Ok(p) => p,
                    Err(msg) => {
                        state.draft.status_message = Some(msg.clone());
                        return Ok(vec![
                            self.reopen_current_account_modal(state, host),
                            ui::toast(msg),
                        ]);
                    }
                };

                state.cancel_auth_flow(host);
                if expect_refresh {
                    let effective_cid = if !state.draft.client_id.trim().is_empty() {
                        state.draft.client_id.trim().to_owned()
                    } else if let Some(cid) = imported.client_id {
                        state.draft.client_id = cid.clone();
                        cid
                    } else {
                        let msg =
                            "导入 Refresh Token 时必须填写 OAuth Client ID（或提供含 client_id 的 JSON）"
                                .to_string();
                        state.draft.status_message = Some(msg.clone());
                        return Ok(vec![
                            self.reopen_current_account_modal(state, host),
                            ui::toast(msg),
                        ]);
                    };
                    if let Err(msg) = require_client_id(&effective_cid) {
                        state.draft.status_message = Some(msg.clone());
                        return Ok(vec![
                            self.reopen_current_account_modal(state, host),
                            ui::toast(msg),
                        ]);
                    }
                    let effective_csec = self
                        .resolve_effective_client_secret(state, &effective_cid)
                        .or(imported.client_secret);
                    let rt = imported.refresh_token.expect("checked in parser");
                    match start_refresh_token_validation(effective_cid, effective_csec, rt, host) {
                        Ok((flow, op)) => {
                            if let Err(err) = state.ops.track(op, WindowOp::Auth) {
                                host.close(op);
                                flow.cancel(host);
                                return Ok(modal::toast(iris_plugin_sdk::error_message(err)));
                            }
                            state.auth_flow = Some(flow);
                            state.draft.status_message =
                                Some("正在验证 Refresh Token 并刷新访问令牌…".into());
                            Ok(vec![self.reopen_current_account_modal(state, host)])
                        }
                        Err(err) => Ok(modal::toast(iris_plugin_sdk::error_message(err))),
                    }
                } else {
                    let at = imported.access_token.expect("checked in parser");
                    let cached = CachedToken {
                        access_token: at.clone(),
                        expires_at_epoch: None,
                    };
                    let secret = AccountSecret {
                        client_secret: None,
                        refresh_token: None,
                        access_token: Some(at),
                        expires_at_epoch: None,
                    };
                    match start_about_discovery(
                        AuthMode::AccessToken,
                        String::new(),
                        secret,
                        cached,
                        host,
                    ) {
                        Ok((flow, op)) => {
                            if let Err(err) = state.ops.track(op, WindowOp::Auth) {
                                host.close(op);
                                flow.cancel(host);
                                return Ok(modal::toast(iris_plugin_sdk::error_message(err)));
                            }
                            state.auth_flow = Some(flow);
                            state.draft.status_message =
                                Some("正在验证 Access Token 并读取 Google 账号信息…".into());
                            Ok(vec![self.reopen_current_account_modal(state, host)])
                        }
                        Err(err) => Ok(modal::toast(iris_plugin_sdk::error_message(err))),
                    }
                }
            }

            _ => Ok(modal::toast("未知的登录模式")),
        }
    }

    fn resolve_effective_client_secret(
        &self,
        state: &WindowState,
        client_id: &str,
    ) -> Option<String> {
        if !state.draft.client_secret.trim().is_empty() {
            return Some(state.draft.client_secret.trim().to_owned());
        }
        if let Some(edit_id) = state.editing.as_deref()
            && let Some(acct) = self.accounts.iter().find(|a| a.account_id == edit_id)
            && acct.client_id == client_id
            && let Some(sec) = self.secrets.get(edit_id)
        {
            return sec.client_secret.clone();
        }
        None
    }

    fn poll_device_flow(
        &mut self,
        state: &mut WindowState,
        manual_click: bool,
        host: &mut impl Host,
    ) -> Result<Vec<HostCommand>, ErrorCode> {
        let now_ms = now_epoch_ms(host);
        let Some(df) = &mut state.draft.device_flow else {
            return Ok(Vec::new());
        };
        if df.expired_or_denied.is_some() {
            return Ok(if manual_click {
                modal::toast("当前设备验证码已结束，请重新获取")
            } else {
                Vec::new()
            });
        }
        if df.poll_in_flight || state.auth_flow.is_some() {
            return Ok(Vec::new());
        }
        if now_ms >= df.deadline_ms {
            let msg = "设备验证码已超时过期，请点击底部按钮重新获取验证码。".to_string();
            df.expired_or_denied = Some(msg.clone());
            state.draft.status_message = Some(msg);
            return Ok(vec![self.reopen_current_account_modal(state, host)]);
        }

        let df_snapshot = df.clone();
        match start_device_token_poll(&df_snapshot, host) {
            Ok((flow, op)) => {
                if let Err(code) = state.ops.track(op, WindowOp::Auth) {
                    host.close(op);
                    flow.cancel(host);
                    return Ok(if manual_click {
                        modal::toast(iris_plugin_sdk::error_message(code))
                    } else {
                        Vec::new()
                    });
                }
                if let Some(live_df) = &mut state.draft.device_flow {
                    live_df.poll_in_flight = true;
                }
                state.auth_flow = Some(flow);
                Ok(Vec::new())
            }
            Err(code) => Ok(if manual_click {
                modal::toast(iris_plugin_sdk::error_message(code))
            } else {
                Vec::new()
            }),
        }
    }

    fn begin_remove_account(
        &mut self,
        window: Id,
        state: &mut WindowState,
        account_id: &str,
        refresh_manage_modal: bool,
        host: &mut impl Host,
    ) -> Vec<HostCommand> {
        if self.storage.has_pending_mutation() {
            return modal::toast("另一项账号配置正在保存，请稍后重试");
        }
        let Some(target) = self
            .accounts
            .iter()
            .find(|a| a.account_id == account_id)
            .cloned()
        else {
            return modal::toast("未找到该 Google Drive 账号");
        };

        // Clear `editing` and cancel active jobs for this account across ALL open windows
        // so a stale edit modal in another window can never resurrect a removed account.
        if state.editing.as_deref() == Some(account_id) {
            state.cancel_auth_flow(host);
            state.editing = None;
        }
        let active_reqs: Vec<Id> = state
            .jobs
            .iter()
            .filter_map(|(&req, j)| (j.account_id == account_id).then_some(req))
            .collect();
        for req in active_reqs {
            state.cancel_job(req, host);
        }
        for (_, win) in self.windows.iter_mut() {
            if win.editing.as_deref() == Some(account_id) {
                win.cancel_auth_flow(host);
                win.editing = None;
            }
            let reqs: Vec<Id> = win
                .jobs
                .iter()
                .filter_map(|(&req, j)| (j.account_id == account_id).then_some(req))
                .collect();
            for req in reqs {
                win.cancel_job(req, host);
            }
        }
        if let Some(rf) = self.refreshes.remove(account_id) {
            if rf.owner_window == window {
                state.ops.cancel_where(
                    host,
                    |op| matches!(op, WindowOp::Refresh(id) if id == account_id),
                );
            } else if let Some(owner_win) = self.windows.get_mut(&rf.owner_window) {
                owner_win.ops.cancel_where(
                    host,
                    |op| matches!(op, WindowOp::Refresh(id) if id == account_id),
                );
            }
            rf.fetch.cancel(host);
        }

        let remaining: Vec<AccountRecord> = self
            .accounts
            .iter()
            .filter(|a| a.account_id != account_id)
            .cloned()
            .collect();
        let state_json = match encode_accounts_state(&remaining) {
            Ok(j) => j,
            Err(e) => {
                return modal::toast(format!(
                    "账号移除序列化失败：{}",
                    iris_plugin_sdk::error_message(e)
                ));
            }
        };

        self.storage.enqueue_back(StoreStep::RemoveState {
            window,
            removed_id: account_id.to_owned(),
            accounts: remaining,
            state_json,
            old_key: Some(target.credential_key),
            refresh_manage_modal,
        });
        let _ = self.storage.pump(Some(window), host);
        Vec::new()
    }

    fn on_window_op_completed(
        &mut self,
        window: Id,
        state: &mut WindowState,
        op: WindowOp,
        result: Value,
        host: &mut impl Host,
    ) -> Result<Vec<HostCommand>, ErrorCode> {
        match op {
            WindowOp::Auth => self.on_auth_op_completed(window, state, result, host),
            WindowOp::Job(request_id) => {
                self.on_job_op_completed(window, state, request_id, result, host)
            }
            WindowOp::Refresh(account_id) => {
                self.on_refresh_op_completed(window, state, &account_id, result, host)
            }
        }
    }

    fn on_auth_op_completed(
        &mut self,
        window: Id,
        state: &mut WindowState,
        result: Value,
        host: &mut impl Host,
    ) -> Result<Vec<HostCommand>, ErrorCode> {
        let Some(mut flow) = state.auth_flow.take() else {
            return Ok(Vec::new());
        };

        match &mut flow {
            ActiveAuthFlow::LoopbackBegin {
                client_id,
                client_secret,
            } => {
                let begin: AuthBegin = match ops::completed_with_message(result) {
                    Ok(b) => b,
                    Err((code, msg)) => {
                        let err_text = match msg {
                            Some(m) => format!(
                                "本地授权监听启动失败 ({})：{}",
                                iris_plugin_sdk::error_message(code),
                                clean_descriptor_text(&m, 200)
                            ),
                            None => format!(
                                "本地授权监听启动失败：{}",
                                iris_plugin_sdk::error_message(code)
                            ),
                        };
                        state.draft.status_message = Some(err_text.clone());
                        return Ok(vec![
                            self.reopen_current_account_modal(state, host),
                            ui::toast(err_text),
                        ]);
                    }
                };
                let auth_url = build_google_auth_url(
                    client_id,
                    &begin.redirect_uri,
                    &begin.state,
                    &begin.code_challenge,
                    &begin.code_challenge_method,
                )?;
                match ops::auth_open(host, begin.transaction, auth_url.clone(), None) {
                    Ok(open_op) => {
                        if let Err(code) = state.ops.track(open_op, WindowOp::Auth) {
                            host.close(open_op);
                            return Ok(modal::toast(iris_plugin_sdk::error_message(code)));
                        }
                        state.draft.loopback_auth_url = Some(auth_url);
                        state.draft.status_message = Some(
                            "已拉起系统浏览器，请在 Google 页面选择要登录的账号并点击允许。".into(),
                        );
                        state.auth_flow = Some(ActiveAuthFlow::LoopbackWaitBrowser {
                            client_id: client_id.clone(),
                            client_secret: client_secret.clone(),
                        });
                        // NOTE: Never emit CopyToClipboard on Completed turns!
                        Ok(vec![self.reopen_current_account_modal(state, host)])
                    }
                    Err(code) => {
                        let msg = format!(
                            "打开系统浏览器失败：{}",
                            iris_plugin_sdk::error_message(code)
                        );
                        state.draft.status_message = Some(msg.clone());
                        Ok(vec![
                            self.reopen_current_account_modal(state, host),
                            ui::toast(msg),
                        ])
                    }
                }
            }

            ActiveAuthFlow::LoopbackWaitBrowser {
                client_id,
                client_secret,
            } => {
                state.draft.loopback_auth_url = None;
                let auth_code = match decode_open_auth_result(result) {
                    Ok(c) => c,
                    Err(msg) => {
                        state.draft.status_message = Some(msg.clone());
                        return Ok(vec![
                            self.reopen_current_account_modal(state, host),
                            ui::toast(msg),
                        ]);
                    }
                };
                match start_code_exchange(
                    AuthMode::DesktopLoopback,
                    client_id.clone(),
                    client_secret.clone(),
                    &auth_code.code,
                    &auth_code.code_verifier,
                    &auth_code.redirect_uri,
                    host,
                ) {
                    Ok((next_flow, op)) => {
                        if let Err(code) = state.ops.track(op, WindowOp::Auth) {
                            host.close(op);
                            next_flow.cancel(host);
                            return Ok(modal::toast(iris_plugin_sdk::error_message(code)));
                        }
                        state.auth_flow = Some(next_flow);
                        state.draft.status_message =
                            Some("已收到浏览器授权回调，正在交换 Google OAuth 令牌…".into());
                        Ok(vec![self.reopen_current_account_modal(state, host)])
                    }
                    Err(code) => Ok(modal::toast(iris_plugin_sdk::error_message(code))),
                }
            }

            ActiveAuthFlow::TokenExchange {
                auth_mode,
                client_id,
                client_secret,
                fallback_refresh_token,
                fetch,
            } => match fetch.on_completed(result, host) {
                Ok(HttpFetchStep::Continue(next_op)) => {
                    if let Err(code) = state.ops.track(next_op, WindowOp::Auth) {
                        host.close(next_op);
                        flow.cancel(host);
                        return Ok(modal::toast(iris_plugin_sdk::error_message(code)));
                    }
                    state.auth_flow = Some(flow);
                    Ok(Vec::new())
                }
                Ok(HttpFetchStep::Done { status, body }) => {
                    let now_secs = now_epoch_secs(host);
                    let (secret, cached) = match decode_token_response(
                        status,
                        &body,
                        now_secs,
                        client_secret.clone(),
                        fallback_refresh_token.clone(),
                    ) {
                        Ok(pair) => pair,
                        Err(msg) => {
                            state.draft.status_message = Some(msg.clone());
                            return Ok(vec![
                                self.reopen_current_account_modal(state, host),
                                ui::toast(msg),
                            ]);
                        }
                    };
                    match start_about_discovery(*auth_mode, client_id.clone(), secret, cached, host)
                    {
                        Ok((next_flow, op)) => {
                            if let Err(code) = state.ops.track(op, WindowOp::Auth) {
                                host.close(op);
                                next_flow.cancel(host);
                                return Ok(modal::toast(iris_plugin_sdk::error_message(code)));
                            }
                            state.auth_flow = Some(next_flow);
                            state.draft.status_message =
                                Some("令牌验证成功，正在读取 Google 账号身份…".into());
                            Ok(Vec::new())
                        }
                        Err(code) => Ok(modal::toast(iris_plugin_sdk::error_message(code))),
                    }
                }
                Err((code, msg)) => {
                    let text = msg.unwrap_or_else(|| {
                        format!("令牌交换网络错误：{}", iris_plugin_sdk::error_message(code))
                    });
                    state.draft.status_message = Some(text.clone());
                    Ok(vec![
                        self.reopen_current_account_modal(state, host),
                        ui::toast(text),
                    ])
                }
            },

            ActiveAuthFlow::DeviceCodeRequest {
                client_id,
                client_secret,
                scope,
                fetch,
            } => match fetch.on_completed(result, host) {
                Ok(HttpFetchStep::Continue(next_op)) => {
                    if let Err(code) = state.ops.track(next_op, WindowOp::Auth) {
                        host.close(next_op);
                        flow.cancel(host);
                        return Ok(modal::toast(iris_plugin_sdk::error_message(code)));
                    }
                    state.auth_flow = Some(flow);
                    Ok(Vec::new())
                }
                Ok(HttpFetchStep::Done { status, body }) => {
                    if !(200..300).contains(&status) {
                        let (_, msg) = translate_oauth_error(status, &body, true);
                        state.draft.status_message = Some(msg.clone());
                        return Ok(vec![
                            self.reopen_current_account_modal(state, host),
                            ui::toast(msg),
                        ]);
                    }
                    let parsed: DeviceCodeResponse = match serde_json::from_slice(&body) {
                        Ok(d) => d,
                        Err(_) => {
                            let msg = "Google 设备验证码响应解析失败".to_string();
                            state.draft.status_message = Some(msg.clone());
                            return Ok(vec![
                                self.reopen_current_account_modal(state, host),
                                ui::toast(msg),
                            ]);
                        }
                    };
                    let interval_secs = parsed.interval.unwrap_or(5).max(5);
                    let interval_ms =
                        (interval_secs.saturating_mul(1000)).clamp(5_000, 60_000) as u32;
                    let expires_in_secs = parsed.expires_in.unwrap_or(1800).max(30);
                    let started_at_ms = now_epoch_ms(host);
                    let deadline_ms =
                        started_at_ms.saturating_add(expires_in_secs.saturating_mul(1000));

                    state.draft.device_flow = Some(DeviceFlowSession {
                        client_id: client_id.clone(),
                        client_secret: client_secret.clone(),
                        scope: scope.clone(),
                        device_code: parsed.device_code,
                        user_code: parsed.user_code,
                        verification_url: parsed.verification_url,
                        interval_ms,
                        started_at_ms,
                        deadline_ms,
                        poll_in_flight: false,
                        expired_or_denied: None,
                    });
                    state.draft.status_message = Some(
                        "请在浏览器打开 Google 设备验证页并输入下方验证码；验证完成后窗口将自动完成登录。".into(),
                    );
                    // NOTE: Never emit CopyToClipboard on Completed turns!
                    Ok(vec![self.reopen_current_account_modal(state, host)])
                }
                Err((code, msg)) => {
                    let text = msg.unwrap_or_else(|| {
                        format!(
                            "获取设备验证码失败：{}",
                            iris_plugin_sdk::error_message(code)
                        )
                    });
                    state.draft.status_message = Some(text.clone());
                    Ok(vec![
                        self.reopen_current_account_modal(state, host),
                        ui::toast(text),
                    ])
                }
            },

            ActiveAuthFlow::DeviceTokenPoll {
                client_id,
                client_secret,
                fetch,
            } => match fetch.on_completed(result, host) {
                Ok(HttpFetchStep::Continue(next_op)) => {
                    if state.ops.track(next_op, WindowOp::Auth).is_err() {
                        host.close(next_op);
                        flow.cancel(host);
                        if let Some(df) = &mut state.draft.device_flow {
                            df.poll_in_flight = false;
                        }
                        return Ok(Vec::new());
                    }
                    state.auth_flow = Some(flow);
                    Ok(Vec::new())
                }
                Ok(HttpFetchStep::Done { status, body }) => {
                    if let Some(df) = &mut state.draft.device_flow {
                        df.poll_in_flight = false;
                    }
                    if (200..300).contains(&status) {
                        let now_secs = now_epoch_secs(host);
                        let (secret, cached) = match decode_token_response(
                            status,
                            &body,
                            now_secs,
                            client_secret.clone(),
                            None,
                        ) {
                            Ok(pair) => pair,
                            Err(msg) => {
                                state.draft.device_flow = None;
                                state.draft.status_message = Some(msg.clone());
                                return Ok(vec![
                                    self.reopen_current_account_modal(state, host),
                                    ui::toast(msg),
                                ]);
                            }
                        };
                        state.draft.device_flow = None;
                        match start_about_discovery(
                            AuthMode::DeviceCode,
                            client_id.clone(),
                            secret,
                            cached,
                            host,
                        ) {
                            Ok((next_flow, op)) => {
                                if let Err(code) = state.ops.track(op, WindowOp::Auth) {
                                    host.close(op);
                                    next_flow.cancel(host);
                                    return Ok(modal::toast(iris_plugin_sdk::error_message(code)));
                                }
                                state.auth_flow = Some(next_flow);
                                return Ok(Vec::new());
                            }
                            Err(code) => {
                                return Ok(modal::toast(iris_plugin_sdk::error_message(code)));
                            }
                        }
                    }

                    let (oauth_code, msg) = translate_oauth_error(status, &body, false);
                    match oauth_code.as_str() {
                        "authorization_pending" => Ok(Vec::new()),
                        "slow_down" => {
                            if let Some(df) = &mut state.draft.device_flow {
                                df.interval_ms = df.interval_ms.saturating_add(5_000).min(60_000);
                            }
                            Ok(vec![self.reopen_current_account_modal(state, host)])
                        }
                        "access_denied" | "expired_token" => {
                            if let Some(df) = &mut state.draft.device_flow {
                                df.expired_or_denied = Some(msg.clone());
                            }
                            state.draft.status_message = Some(msg.clone());
                            Ok(vec![
                                self.reopen_current_account_modal(state, host),
                                ui::toast(msg),
                            ])
                        }
                        _ => {
                            if let Some(df) = &mut state.draft.device_flow {
                                df.expired_or_denied = Some(msg.clone());
                            }
                            state.draft.status_message = Some(msg.clone());
                            Ok(vec![
                                self.reopen_current_account_modal(state, host),
                                ui::toast(msg),
                            ])
                        }
                    }
                }
                Err(_) => {
                    if let Some(df) = &mut state.draft.device_flow {
                        df.poll_in_flight = false;
                    }
                    Ok(Vec::new())
                }
            },

            ActiveAuthFlow::AboutDiscovery {
                auth_mode,
                client_id,
                secret,
                cached_token,
                fetch,
            } => match fetch.on_completed(result, host) {
                Ok(HttpFetchStep::Continue(next_op)) => {
                    if let Err(code) = state.ops.track(next_op, WindowOp::Auth) {
                        host.close(next_op);
                        flow.cancel(host);
                        return Ok(modal::toast(iris_plugin_sdk::error_message(code)));
                    }
                    state.auth_flow = Some(flow);
                    Ok(Vec::new())
                }
                Ok(HttpFetchStep::Done { status, body }) => {
                    if !(200..300).contains(&status) {
                        let err = api::translate_drive_error(status, &body, false);
                        let msg = format!("读取 Google 账号信息失败：{}", err.message);
                        state.draft.status_message = Some(msg.clone());
                        return Ok(vec![
                            self.reopen_current_account_modal(state, host),
                            ui::toast(msg),
                        ]);
                    }
                    let about: AboutResponse = match serde_json::from_slice(&body) {
                        Ok(a) => a,
                        Err(_) => {
                            let msg = "Google /drive/v3/about 响应解析失败".to_string();
                            state.draft.status_message = Some(msg.clone());
                            return Ok(vec![
                                self.reopen_current_account_modal(state, host),
                                ui::toast(msg),
                            ]);
                        }
                    };

                    if self.storage.has_pending_mutation() {
                        let msg = "另一项账号配置正在写入存储，请稍后重试".to_string();
                        state.draft.status_message = Some(msg.clone());
                        return Ok(vec![
                            self.reopen_current_account_modal(state, host),
                            ui::toast(msg),
                        ]);
                    }

                    let planned = match plan_account_commit(
                        &self.accounts,
                        state.editing.as_deref(),
                        &state.draft,
                        *auth_mode,
                        client_id.clone(),
                        secret.clone(),
                        cached_token.clone(),
                        about,
                        &self.secrets,
                        &mut self.entropy_nonce,
                        host,
                    ) {
                        Ok(p) => p,
                        Err(msg) => {
                            state.draft.status_message = Some(msg.clone());
                            return Ok(vec![
                                self.reopen_current_account_modal(state, host),
                                ui::toast(msg),
                            ]);
                        }
                    };

                    if encode_accounts_state(&planned.accounts).is_err() {
                        let msg = "账号列表体积超出状态存储上限".to_string();
                        state.draft.status_message = Some(msg.clone());
                        return Ok(vec![
                            self.reopen_current_account_modal(state, host),
                            ui::toast(msg),
                        ]);
                    }

                    // Keep live access_token in memory immediately even if `encode_for_vault`
                    // stripped it from the persisted 2048B vault entry.
                    self.token_cache.insert(
                        planned.committed_account.account_id.clone(),
                        planned.cached_token,
                    );

                    let toast_msg = if planned.updated_existing {
                        format!(
                            "Google Drive 账号「{}」已更新授权",
                            planned.committed_account.display_name
                        )
                    } else {
                        format!(
                            "已登录 Google Drive 账号「{}」",
                            planned.committed_account.display_name
                        )
                    };

                    self.storage.enqueue_back(StoreStep::UpsertSecret {
                        window,
                        accounts: planned.accounts,
                        committed_account: planned.committed_account,
                        secret: planned.secret,
                        secret_json: planned.secret_json,
                        new_key: planned.new_key,
                        old_key: planned.old_key,
                        close_modal: Some(ACCOUNT_MODAL_ID.into()),
                        toast_msg,
                    });
                    let _ = self.storage.pump(Some(window), host);
                    Ok(Vec::new())
                }
                Err((code, msg)) => {
                    let text = msg.unwrap_or_else(|| {
                        format!(
                            "读取 Google 账号信息失败：{}",
                            iris_plugin_sdk::error_message(code)
                        )
                    });
                    state.draft.status_message = Some(text.clone());
                    Ok(vec![
                        self.reopen_current_account_modal(state, host),
                        ui::toast(text),
                    ])
                }
            },
        }
    }

    fn on_store_step_completed(
        &mut self,
        active_window: Option<Id>,
        active_state: &mut WindowState,
        step: StoreStep,
        result: Value,
        host: &mut impl Host,
    ) -> Result<Vec<HostCommand>, ErrorCode> {
        match step {
            StoreStep::LoadAccounts => {
                let read: StoreRead = completed(result)?;
                match decode_accounts_state(read.store_value.as_deref()) {
                    Ok(accounts) => {
                        self.accounts = accounts;
                        self.loaded = true;
                        self.corrupt_state = false;
                        Ok(vec![HostCommand::SetSources {
                            sources: source_descriptors(&self.accounts),
                        }])
                    }
                    Err(code) => {
                        // Fail-closed: preserve disk state and refuse any subsequent overwrites.
                        self.loaded = false;
                        self.corrupt_state = true;
                        Err(code)
                    }
                }
            }

            StoreStep::ReadSecret {
                account_id,
                credential_key,
            } => {
                let valid_acct = self
                    .accounts
                    .iter()
                    .find(|a| a.account_id == account_id && a.credential_key == credential_key)
                    .cloned();
                let Some(acct) = valid_acct else {
                    return Ok(Vec::new());
                };

                match completed::<StoreRead>(result) {
                    Ok(read) => match read.store_value.as_deref() {
                        Some(raw) => match serde_json::from_str::<AccountSecret>(raw) {
                            Ok(sec) => {
                                if let Some(at) =
                                    sec.access_token.as_ref().filter(|s| !s.is_empty())
                                    && !self.token_cache.contains_key(&account_id)
                                {
                                    self.token_cache.insert(
                                        account_id.clone(),
                                        CachedToken {
                                            access_token: at.clone(),
                                            expires_at_epoch: sec.expires_at_epoch,
                                        },
                                    );
                                }
                                self.secrets.insert(account_id.clone(), sec);
                                self.advance_jobs_waiting_secret(
                                    &acct,
                                    active_window,
                                    active_state,
                                    host,
                                )
                            }
                            Err(_) => Ok(self.fail_jobs_waiting_secret(
                                &acct,
                                "本地凭据库数据损坏，请重新登录该账号",
                                true,
                                active_window,
                                active_state,
                            )),
                        },
                        None => Ok(self.fail_jobs_waiting_secret(
                            &acct,
                            "未找到该账号的本地凭据，请重新登录",
                            true,
                            active_window,
                            active_state,
                        )),
                    },
                    Err(ErrorCode::Cancelled) => {
                        // A `SecretRead` submitted during `req1` inherits `req1`'s per-request
                        // cancellation token. Never flag `needs_reauth` on cancellation; if a
                        // sibling uncancelled job is still waiting, re-enqueue `ReadSecret`.
                        if self.has_jobs_waiting_secret(
                            &acct.account_id,
                            active_window,
                            active_state,
                        ) {
                            self.storage
                                .ensure_secret_read(&acct.account_id, &acct.credential_key);
                        }
                        Ok(Vec::new())
                    }
                    Err(code) => {
                        let err_msg = format!(
                            "读取系统凭据库失败：{}",
                            iris_plugin_sdk::error_message(code)
                        );
                        Ok(self.fail_jobs_waiting_secret(
                            &acct,
                            &err_msg,
                            false,
                            active_window,
                            active_state,
                        ))
                    }
                }
            }

            StoreStep::UpsertSecret {
                window,
                accounts,
                committed_account,
                secret,
                new_key,
                old_key,
                close_modal,
                toast_msg,
                ..
            } => {
                if !completed::<StoreWrite>(result).is_ok_and(|w| w.stored) {
                    self.storage
                        .enqueue_front(StoreStep::DeleteSecret { key: new_key });
                    return Ok(modal::toast("凭据未能写入系统凭据库，请稍后重试"));
                }
                let state_json = match encode_accounts_state(&accounts) {
                    Ok(j) => j,
                    Err(code) => {
                        self.storage
                            .enqueue_front(StoreStep::DeleteSecret { key: new_key });
                        return Ok(modal::toast(format!(
                            "账号状态编码失败：{}",
                            iris_plugin_sdk::error_message(code)
                        )));
                    }
                };
                self.storage.enqueue_front(StoreStep::UpsertState {
                    window,
                    accounts,
                    state_json,
                    committed_account,
                    secret,
                    new_key,
                    old_key,
                    close_modal,
                    toast_msg,
                });
                Ok(Vec::new())
            }

            StoreStep::UpsertState {
                window,
                accounts,
                committed_account,
                secret,
                new_key,
                old_key,
                close_modal,
                toast_msg,
                ..
            } => {
                if !completed::<StoreWrite>(result).is_ok_and(|w| w.stored) {
                    // Uncertain commit receipt: retain both old_key and new_key and reload state.
                    self.loaded = false;
                    self.storage.ensure_load_accounts(true);
                    return Ok(modal::toast(
                        "账号状态保存未确认，正在重新读取配置；新旧凭据均已安全保留",
                    ));
                }
                self.accounts = accounts;
                self.secrets
                    .insert(committed_account.account_id.clone(), secret);
                if let Some(old) = old_key.filter(|k| k != &new_key) {
                    self.storage
                        .enqueue_back(StoreStep::DeleteSecret { key: old });
                }

                self.clear_all_browse_caches(active_state);
                if active_window == Some(window) {
                    active_state.editing = None;
                    active_state.draft.status_message = None;
                    active_state.draft.paste_pkce = None;
                    active_state.draft.device_flow = None;
                } else if let Some(win) = self.windows.get_mut(&window) {
                    win.editing = None;
                    win.draft.status_message = None;
                    win.draft.paste_pkce = None;
                    win.draft.device_flow = None;
                }

                let mut cmds = vec![HostCommand::SetSources {
                    sources: source_descriptors(&self.accounts),
                }];
                if let Some(mid) = close_modal {
                    cmds.push(ui::close_modal(Some(mid)));
                }
                cmds.push(ui::toast(toast_msg));
                Ok(cmds)
            }

            StoreStep::UpdatePrefsState {
                window,
                accounts,
                close_modal,
                toast_msg,
                ..
            } => {
                if !completed::<StoreWrite>(result).is_ok_and(|w| w.stored) {
                    self.loaded = false;
                    self.storage.ensure_load_accounts(true);
                    return Ok(modal::toast("设置保存未确认，正在重新同步账号状态"));
                }
                self.accounts = accounts;
                self.clear_all_browse_caches(active_state);
                if active_window == Some(window) {
                    active_state.editing = None;
                } else if let Some(win) = self.windows.get_mut(&window) {
                    win.editing = None;
                }
                let mut cmds = vec![HostCommand::SetSources {
                    sources: source_descriptors(&self.accounts),
                }];
                if let Some(mid) = close_modal {
                    cmds.push(ui::close_modal(Some(mid)));
                }
                cmds.push(ui::toast(toast_msg));
                Ok(cmds)
            }

            StoreStep::RemoveState {
                removed_id,
                accounts,
                old_key,
                refresh_manage_modal,
                ..
            } => {
                if !completed::<StoreWrite>(result).is_ok_and(|w| w.stored) {
                    self.loaded = false;
                    self.storage.ensure_load_accounts(true);
                    return Ok(modal::toast("账号移除未确认，正在重新读取配置"));
                }
                self.accounts = accounts;
                self.secrets.remove(&removed_id);
                self.token_cache.remove(&removed_id);
                if let Some(old) = old_key {
                    self.storage
                        .enqueue_back(StoreStep::DeleteSecret { key: old });
                }
                self.clear_all_browse_caches(active_state);

                let mut cmds = vec![HostCommand::SetSources {
                    sources: source_descriptors(&self.accounts),
                }];
                if refresh_manage_modal || active_state.manage_open {
                    cmds.push(HostCommand::OpenModal {
                        modal: Box::new(build_manage_modal(&self.accounts)),
                    });
                }
                cmds.push(ui::toast("已移除 Google Drive 账号并清理本地凭据"));
                Ok(cmds)
            }

            StoreStep::RotateRefreshSecret {
                account_id,
                credential_key,
                secret,
                ..
            } => {
                if completed::<StoreWrite>(result).is_ok_and(|w| w.stored)
                    && self
                        .accounts
                        .iter()
                        .any(|a| a.account_id == account_id && a.credential_key == credential_key)
                {
                    self.secrets.insert(account_id, secret);
                }
                Ok(Vec::new())
            }

            StoreStep::DeleteSecret { .. } => Ok(Vec::new()),
        }
    }

    fn clear_all_browse_caches(&mut self, active_state: &mut WindowState) {
        active_state.overflow_cache = None;
        if active_state
            .editing
            .as_deref()
            .is_some_and(|id| !self.accounts.iter().any(|a| a.account_id == id))
        {
            active_state.editing = None;
        }
        for (_, win) in self.windows.iter_mut() {
            win.overflow_cache = None;
            if win
                .editing
                .as_deref()
                .is_some_and(|id| !self.accounts.iter().any(|a| a.account_id == id))
            {
                win.editing = None;
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn handle_source_browse(
        &mut self,
        window: Id,
        state: &mut WindowState,
        request_id: Id,
        source_id: &str,
        folder_id: Option<String>,
        page: Option<String>,
        query: Option<String>,
        host: &mut impl Host,
    ) -> Result<Vec<HostCommand>, ErrorCode> {
        let Some(acct) = self
            .accounts
            .iter()
            .find(|a| a.account_id == source_id)
            .cloned()
        else {
            return Ok(source_error(request_id, "该 Google Drive 账号已被移除"));
        };

        if let Some(cursor) = page.as_deref()
            && OverflowCache::is_local_cursor(cursor)
        {
            return Ok(state
                .overflow_cache
                .as_ref()
                .ok_or(ErrorCode::StaleHandle)
                .and_then(|cache| {
                    cache.serve_slice(
                        request_id,
                        source_id,
                        folder_id.as_deref(),
                        query.as_deref(),
                        cursor,
                    )
                })
                .unwrap_or_else(|code| source_failure(request_id, code)));
        }

        let resolved =
            match resolve_location(&acct.display_name, folder_id.as_deref(), &acct.default_root) {
                Ok(r) => r,
                Err(code) => return Ok(source_failure(request_id, code)),
            };

        // Zero-network instant virtual hub when not searching.
        if normalize_opt_query(query.as_deref()).is_none()
            && resolved.location == DriveLocation::Hub
        {
            if page.is_some() {
                return Ok(source_failure(request_id, ErrorCode::InvalidArgument));
            }
            return build_hub_page(request_id, &acct, folder_id, resolved);
        }

        let job = match Job::new_browse(request_id, &acct, folder_id, page, query) {
            Ok(j) => j,
            Err(code) => return Ok(source_failure(request_id, code)),
        };
        self.enqueue_and_start_job(window, state, &acct, job, host)
    }

    fn handle_source_resolve(
        &mut self,
        window: Id,
        state: &mut WindowState,
        request_id: Id,
        source_id: &str,
        entry_id: String,
        host: &mut impl Host,
    ) -> Result<Vec<HostCommand>, ErrorCode> {
        let Some(acct) = self
            .accounts
            .iter()
            .find(|a| a.account_id == source_id)
            .cloned()
        else {
            return Ok(source_error(request_id, "该 Google Drive 账号已被移除"));
        };

        let job = match Job::new_resolve(request_id, acct.account_id.clone(), entry_id) {
            Ok(j) => j,
            Err(code) => return Ok(source_failure(request_id, code)),
        };
        self.enqueue_and_start_job(window, state, &acct, job, host)
    }

    fn enqueue_and_start_job(
        &mut self,
        window: Id,
        state: &mut WindowState,
        acct: &AccountRecord,
        job: Job,
        host: &mut impl Host,
    ) -> Result<Vec<HostCommand>, ErrorCode> {
        let total_jobs =
            state.jobs.len() + self.windows.values().map(|w| w.jobs.len()).sum::<usize>();
        let duplicate_browse = !job.intent.is_resolve()
            && state
                .jobs
                .values()
                .any(|j| j.account_id == job.account_id && j.same_active_browse(&job.intent));
        if total_jobs >= MAX_ACTIVE_JOBS
            || duplicate_browse
            || state.jobs.contains_key(&job.request_id)
        {
            return Ok(source_failure(job.request_id, ErrorCode::Backpressure));
        }

        let request_id = job.request_id;
        state.jobs.insert(request_id, job);

        if !self.secrets.contains_key(&acct.account_id) {
            self.storage
                .ensure_secret_read(&acct.account_id, &acct.credential_key);
            let _ = self.storage.pump(Some(window), host);
            return Ok(Vec::new());
        }

        self.dispatch_job_with_loaded_secret(window, state, acct, request_id, false, host)
    }

    fn dispatch_job_with_loaded_secret(
        &mut self,
        window: Id,
        state: &mut WindowState,
        acct: &AccountRecord,
        request_id: Id,
        force_refresh: bool,
        host: &mut impl Host,
    ) -> Result<Vec<HostCommand>, ErrorCode> {
        let Some(secret) = self.secrets.get(&acct.account_id).cloned() else {
            return Ok(Vec::new());
        };
        let Some(is_resolve) = state.jobs.get(&request_id).map(|j| j.intent.is_resolve()) else {
            return Ok(Vec::new());
        };

        let min_ttl = if is_resolve {
            RESOLVE_MIN_TTL_SECS
        } else {
            BROWSE_MIN_TTL_SECS
        };
        let can_refresh = secret.can_refresh(&acct.client_id);
        let now_secs = now_epoch_secs(host);

        if !force_refresh {
            if let Some(cached) = self.token_cache.get(&acct.account_id)
                && cached.is_fresh(now_secs, min_ttl, can_refresh)
            {
                let token = cached.access_token.clone();
                return Ok(self.launch_job_http(state, request_id, token, host));
            }
            if !can_refresh
                && let Some(raw_at) = secret.access_token.as_ref().filter(|s| !s.is_empty())
                && secret.expires_at_epoch.is_none_or(|exp| now_secs < exp)
            {
                return Ok(self.launch_job_http(state, request_id, raw_at.clone(), host));
            }
        }

        if !can_refresh {
            let Some(failed_job) = state.jobs.remove(&request_id) else {
                return Ok(Vec::new());
            };
            let hint =
                "临时 Access Token 已过期或不可用，请在数据源设置中重新导入或切换 OAuth 登录";
            return Ok(self.fail_job_auth_invalid(acct, failed_job, hint));
        }

        // Single-flight coalesced refresh per `account_id`.
        if let Some(existing_rf) = self.refreshes.get_mut(&acct.account_id) {
            if let Some(job) = state.jobs.get_mut(&request_id) {
                job.stage = JobStage::WaitingRefresh;
            }
            if !existing_rf.waiters.contains(&(window, request_id)) {
                existing_rf.waiters.push((window, request_id));
            }
            return Ok(Vec::new());
        }

        let rt = secret
            .refresh_token
            .as_deref()
            .unwrap_or("")
            .trim()
            .to_owned();
        match start_background_refresh_http(
            &acct.client_id,
            secret.client_secret.as_deref(),
            &rt,
            host,
        ) {
            Ok((fetch, op)) => {
                if let Err(code) = state
                    .ops
                    .track(op, WindowOp::Refresh(acct.account_id.clone()))
                {
                    host.close(op);
                    fetch.cancel(host);
                    state.jobs.remove(&request_id);
                    return Ok(source_failure(request_id, code));
                }
                if let Some(job) = state.jobs.get_mut(&request_id) {
                    job.stage = JobStage::WaitingRefresh;
                }
                self.refreshes.insert(
                    acct.account_id.clone(),
                    RefreshFlight {
                        owner_window: window,
                        fetch,
                        waiters: vec![(window, request_id)],
                    },
                );
                Ok(Vec::new())
            }
            Err(code) => {
                state.jobs.remove(&request_id);
                Ok(source_failure(request_id, code))
            }
        }
    }

    fn launch_job_http(
        &mut self,
        state: &mut WindowState,
        request_id: Id,
        access_token: String,
        host: &mut impl Host,
    ) -> Vec<HostCommand> {
        let Some(mut job) = state.jobs.remove(&request_id) else {
            return Vec::new();
        };
        match job.begin_with_token(access_token, host) {
            Ok(op) => {
                if let Err(code) = state.ops.track(op, WindowOp::Job(request_id)) {
                    host.close(op);
                    job.cancel(host);
                    return source_failure(request_id, code);
                }
                state.jobs.insert(request_id, job);
                Vec::new()
            }
            Err(code) => {
                job.cancel(host);
                source_failure(request_id, code)
            }
        }
    }

    fn has_jobs_waiting_secret(
        &self,
        account_id: &str,
        active_window: Option<Id>,
        active_state: &WindowState,
    ) -> bool {
        let in_active = active_window.is_some()
            && active_state
                .jobs
                .values()
                .any(|j| j.account_id == account_id && matches!(j.stage, JobStage::WaitingSecret));
        in_active
            || self.windows.values().any(|w| {
                w.jobs.values().any(|j| {
                    j.account_id == account_id && matches!(j.stage, JobStage::WaitingSecret)
                })
            })
    }

    fn advance_jobs_waiting_secret(
        &mut self,
        acct: &AccountRecord,
        active_window: Option<Id>,
        active_state: &mut WindowState,
        host: &mut impl Host,
    ) -> Result<Vec<HostCommand>, ErrorCode> {
        let mut cmds = Vec::new();
        if let Some(win_id) = active_window {
            let waiting: Vec<Id> = active_state
                .jobs
                .iter()
                .filter_map(|(&req, j)| {
                    (j.account_id == acct.account_id && matches!(j.stage, JobStage::WaitingSecret))
                        .then_some(req)
                })
                .collect();
            for req in waiting {
                cmds.extend(self.dispatch_job_with_loaded_secret(
                    win_id,
                    active_state,
                    acct,
                    req,
                    false,
                    host,
                )?);
            }
        }

        let sibling_ids: Vec<Id> = self.windows.iter().map(|(id, _)| id).collect();
        for sib_id in sibling_ids {
            let Some(sib_gen) = self.windows.generation(&sib_id) else {
                continue;
            };
            let Some(mut sib_lease) = self.windows.checkout(sib_id, sib_gen) else {
                continue;
            };
            let waiting: Vec<Id> = sib_lease
                .state
                .jobs
                .iter()
                .filter_map(|(&req, j)| {
                    (j.account_id == acct.account_id && matches!(j.stage, JobStage::WaitingSecret))
                        .then_some(req)
                })
                .collect();
            for req in waiting {
                if let Ok(more) = self.dispatch_job_with_loaded_secret(
                    sib_id,
                    &mut sib_lease.state,
                    acct,
                    req,
                    false,
                    host,
                ) {
                    cmds.extend(more);
                }
            }
            self.windows.checkin(sib_lease);
        }
        Ok(cmds)
    }

    fn fail_jobs_waiting_secret(
        &mut self,
        acct: &AccountRecord,
        hint: &str,
        mark_reauth: bool,
        active_window: Option<Id>,
        active_state: &mut WindowState,
    ) -> Vec<HostCommand> {
        let mut cmds = Vec::new();
        if mark_reauth {
            cmds.extend(self.mark_account_needs_reauth(&acct.account_id, true));
        }
        if active_window.is_some() {
            let waiting: Vec<Id> = active_state
                .jobs
                .iter()
                .filter_map(|(&req, j)| {
                    (j.account_id == acct.account_id && matches!(j.stage, JobStage::WaitingSecret))
                        .then_some(req)
                })
                .collect();
            for req in waiting {
                if let Some(job) = active_state.jobs.remove(&req) {
                    cmds.extend(self.rebuild_failed_job_reply(acct, job, hint));
                }
            }
        }
        for (_, win) in self.windows.iter_mut() {
            let waiting: Vec<Id> = win
                .jobs
                .iter()
                .filter_map(|(&req, j)| {
                    (j.account_id == acct.account_id && matches!(j.stage, JobStage::WaitingSecret))
                        .then_some(req)
                })
                .collect();
            for req in waiting {
                if let Some(job) = win.jobs.remove(&req) {
                    cmds.extend(Self::failed_job_reply_static(acct, job, hint));
                }
            }
        }
        cmds
    }

    fn fail_job_auth_invalid(
        &mut self,
        acct: &AccountRecord,
        job: Job,
        hint: &str,
    ) -> Vec<HostCommand> {
        let mut cmds = self.mark_account_needs_reauth(&acct.account_id, true);
        cmds.extend(self.rebuild_failed_job_reply(acct, job, hint));
        cmds
    }

    fn rebuild_failed_job_reply(
        &self,
        acct: &AccountRecord,
        job: Job,
        hint: &str,
    ) -> Vec<HostCommand> {
        Self::failed_job_reply_static(acct, job, hint)
    }

    fn failed_job_reply_static(acct: &AccountRecord, job: Job, hint: &str) -> Vec<HostCommand> {
        match job.intent {
            JobIntent::Browse {
                requested_folder_id,
                ..
            } => unauthenticated_page(job.request_id, acct, requested_folder_id, hint),
            JobIntent::Resolve { .. } => source_error(job.request_id, hint),
        }
    }

    fn mark_account_needs_reauth(&mut self, account_id: &str, needs: bool) -> Vec<HostCommand> {
        if let Some(acct) = self
            .accounts
            .iter_mut()
            .find(|a| a.account_id == account_id)
            && acct.needs_reauth != needs
        {
            acct.needs_reauth = needs;
            return vec![HostCommand::SetSources {
                sources: source_descriptors(&self.accounts),
            }];
        }
        Vec::new()
    }

    fn remove_refresh_waiter(
        &mut self,
        window: Id,
        request_id: Id,
        state: &mut WindowState,
        host: &mut impl Host,
    ) {
        let empty_acct = self.refreshes.iter_mut().find_map(|(acct_id, rf)| {
            let before = rf.waiters.len();
            rf.waiters
                .retain(|&(w, r)| !(w == window && r == request_id));
            (before != rf.waiters.len() && rf.waiters.is_empty()).then(|| acct_id.clone())
        });
        if let Some(acct_id) = empty_acct
            && let Some(rf) = self.refreshes.remove(&acct_id)
        {
            if rf.owner_window == window {
                state.ops.cancel_where(
                    host,
                    |op| matches!(op, WindowOp::Refresh(id) if id == &acct_id),
                );
            } else if let Some(owner_win) = self.windows.get_mut(&rf.owner_window) {
                owner_win.ops.cancel_where(
                    host,
                    |op| matches!(op, WindowOp::Refresh(id) if id == &acct_id),
                );
            }
            rf.fetch.cancel(host);
        }
    }

    fn on_refresh_op_completed(
        &mut self,
        window: Id,
        state: &mut WindowState,
        account_id: &str,
        result: Value,
        host: &mut impl Host,
    ) -> Result<Vec<HostCommand>, ErrorCode> {
        let Some(mut rf) = self.refreshes.remove(account_id) else {
            return Ok(Vec::new());
        };

        match rf.fetch.on_completed(result, host) {
            Ok(HttpFetchStep::Continue(next_op)) => {
                if let Err(code) = state
                    .ops
                    .track(next_op, WindowOp::Refresh(account_id.to_owned()))
                {
                    host.close(next_op);
                    rf.fetch.cancel(host);
                    return Ok(self.fail_refresh_waiters(
                        window,
                        state,
                        account_id,
                        &rf.waiters,
                        &format!("续期读取中断：{}", iris_plugin_sdk::error_message(code)),
                        false,
                    ));
                }
                self.refreshes.insert(account_id.to_owned(), rf);
                Ok(Vec::new())
            }
            Ok(HttpFetchStep::Done { status, body }) => {
                let Some(acct) = self
                    .accounts
                    .iter()
                    .find(|a| a.account_id == account_id)
                    .cloned()
                else {
                    return Ok(Vec::new());
                };
                let old_secret = self.secrets.get(account_id).cloned().unwrap_or_default();
                let now_secs = now_epoch_secs(host);

                if !(200..300).contains(&status) {
                    let (oauth_code, msg) = translate_oauth_error(status, &body, false);
                    let invalid_grant = oauth_code == "invalid_grant" || status == 401;
                    if invalid_grant {
                        self.token_cache.remove(account_id);
                    }
                    let hint = if oauth_code == "invalid_grant" {
                        "授权已失效（如 GCP 测试模式 7 天过期或已被撤销），请在数据源设置中重新登录"
                            .to_string()
                    } else {
                        msg
                    };
                    return Ok(self.fail_refresh_waiters(
                        window,
                        state,
                        account_id,
                        &rf.waiters,
                        &hint,
                        invalid_grant,
                    ));
                }

                let (new_secret, cached) = match decode_token_response(
                    status,
                    &body,
                    now_secs,
                    old_secret.client_secret.clone(),
                    old_secret.refresh_token.clone(),
                ) {
                    Ok(pair) => pair,
                    Err(msg) => {
                        return Ok(self.fail_refresh_waiters(
                            window,
                            state,
                            account_id,
                            &rf.waiters,
                            &msg,
                            false,
                        ));
                    }
                };

                let fresh_token = cached.access_token.clone();
                self.token_cache.insert(account_id.to_owned(), cached);

                let rotated_rt = new_secret.refresh_token != old_secret.refresh_token;
                self.secrets
                    .insert(account_id.to_owned(), new_secret.clone());
                if rotated_rt && let Ok(secret_json) = new_secret.encode_for_vault() {
                    self.storage.enqueue_back(StoreStep::RotateRefreshSecret {
                        account_id: account_id.to_owned(),
                        credential_key: acct.credential_key.clone(),
                        secret: new_secret,
                        secret_json,
                    });
                    let _ = self.storage.pump(Some(window), host);
                }

                let mut cmds = self.mark_account_needs_reauth(account_id, false);
                for (wait_win, req_id) in rf.waiters {
                    if wait_win == window {
                        cmds.extend(self.launch_job_http(state, req_id, fresh_token.clone(), host));
                    } else if let Some(sib_win) = self.windows.get_mut(&wait_win) {
                        cmds.extend(Self::launch_job_http_on_window(
                            sib_win,
                            req_id,
                            fresh_token.clone(),
                            host,
                        ));
                    }
                }
                Ok(cmds)
            }
            Err((ErrorCode::Cancelled, _)) => {
                // The originating request whose `request_cancel` spawned this single-flight
                // `/token` call was cancelled. Re-dispatch refresh for any remaining live
                // coalesced waiters instead of failing them.
                let Some(acct) = self
                    .accounts
                    .iter()
                    .find(|a| a.account_id == account_id)
                    .cloned()
                else {
                    return Ok(Vec::new());
                };
                let mut cmds = Vec::new();
                for (wait_win, req_id) in rf.waiters {
                    if wait_win == window {
                        if state.jobs.contains_key(&req_id) {
                            cmds.extend(self.dispatch_job_with_loaded_secret(
                                window, state, &acct, req_id, true, host,
                            )?);
                        }
                    } else if self
                        .windows
                        .get(&wait_win)
                        .is_some_and(|w| w.jobs.contains_key(&req_id))
                        && let Some(sib_gen) = self.windows.generation(&wait_win)
                        && let Some(mut sib_lease) = self.windows.checkout(wait_win, sib_gen)
                    {
                        let res = self.dispatch_job_with_loaded_secret(
                            wait_win,
                            &mut sib_lease.state,
                            &acct,
                            req_id,
                            true,
                            host,
                        );
                        self.windows.checkin(sib_lease);
                        cmds.extend(res?);
                    }
                }
                Ok(cmds)
            }
            Err((code, msg)) => {
                let text = msg.unwrap_or_else(|| {
                    format!(
                        "刷新 Google 访问令牌失败：{}",
                        iris_plugin_sdk::error_message(code)
                    )
                });
                Ok(self.fail_refresh_waiters(window, state, account_id, &rf.waiters, &text, false))
            }
        }
    }

    fn launch_job_http_on_window(
        win: &mut WindowState,
        request_id: Id,
        access_token: String,
        host: &mut impl Host,
    ) -> Vec<HostCommand> {
        let Some(mut job) = win.jobs.remove(&request_id) else {
            return Vec::new();
        };
        match job.begin_with_token(access_token, host) {
            Ok(op) => {
                if let Err(code) = win.ops.track(op, WindowOp::Job(request_id)) {
                    host.close(op);
                    job.cancel(host);
                    return source_failure(request_id, code);
                }
                win.jobs.insert(request_id, job);
                Vec::new()
            }
            Err(code) => {
                job.cancel(host);
                source_failure(request_id, code)
            }
        }
    }

    fn fail_refresh_waiters(
        &mut self,
        window: Id,
        state: &mut WindowState,
        account_id: &str,
        waiters: &[(Id, Id)],
        hint: &str,
        mark_reauth: bool,
    ) -> Vec<HostCommand> {
        let mut cmds = Vec::new();
        if mark_reauth {
            cmds.extend(self.mark_account_needs_reauth(account_id, true));
        }
        let Some(acct) = self
            .accounts
            .iter()
            .find(|a| a.account_id == account_id)
            .cloned()
        else {
            return cmds;
        };

        for &(wait_win, req_id) in waiters {
            if wait_win == window {
                if let Some(job) = state.jobs.remove(&req_id) {
                    if mark_reauth {
                        cmds.extend(Self::failed_job_reply_static(&acct, job, hint));
                    } else {
                        cmds.extend(source_error(req_id, hint));
                    }
                }
            } else if let Some(sib_win) = self.windows.get_mut(&wait_win)
                && let Some(job) = sib_win.jobs.remove(&req_id)
            {
                if mark_reauth {
                    cmds.extend(Self::failed_job_reply_static(&acct, job, hint));
                } else {
                    cmds.extend(source_error(req_id, hint));
                }
            }
        }
        cmds
    }

    fn on_job_op_completed(
        &mut self,
        window: Id,
        state: &mut WindowState,
        request_id: Id,
        result: Value,
        host: &mut impl Host,
    ) -> Result<Vec<HostCommand>, ErrorCode> {
        let Some(mut job) = state.jobs.remove(&request_id) else {
            return Ok(Vec::new());
        };
        let Some(acct) = self
            .accounts
            .iter()
            .find(|a| a.account_id == job.account_id)
            .cloned()
        else {
            job.cancel(host);
            return Ok(source_error(
                request_id,
                "该 Google Drive 账号配置已变更或已被移除",
            ));
        };
        let can_refresh = self
            .secrets
            .get(&acct.account_id)
            .is_some_and(|s| s.can_refresh(&acct.client_id));

        match job.on_http_completed(&acct, can_refresh, &mut self.page_serial, result, host) {
            Ok(JobOutcome::Pending(next_op)) => {
                if let Some(op) = next_op
                    && let Err(code) = state.ops.track(op, WindowOp::Job(request_id))
                {
                    host.close(op);
                    job.cancel(host);
                    return Ok(source_failure(request_id, code));
                }
                state.jobs.insert(request_id, job);
                Ok(Vec::new())
            }
            Ok(JobOutcome::NeedRefreshRetry) => {
                self.token_cache.remove(&acct.account_id);
                state.jobs.insert(request_id, job);
                self.dispatch_job_with_loaded_secret(window, state, &acct, request_id, true, host)
            }
            Ok(JobOutcome::AuthInvalid(hint)) => {
                self.token_cache.remove(&acct.account_id);
                Ok(self.fail_job_auth_invalid(&acct, job, &hint))
            }
            Ok(JobOutcome::Finished { commands, overflow }) => {
                if let Some(cache) = overflow {
                    state.overflow_cache = Some(cache);
                }
                Ok(commands)
            }
            Err(code) => {
                job.cancel(host);
                Ok(source_failure(request_id, code))
            }
        }
    }
}

iris_plugin_sdk::export_typed_plugin!(GDrive, |plugin, event| {
    plugin.event(event, &mut iris_plugin_sdk::client::WasmHost)
});

#[cfg(test)]
mod tests;
