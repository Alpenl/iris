mod page;
use super::{
    config,
    protocol::{self, WebDavAuth, WebDavConnection, WebDavListResult},
};
use iris_plugin_sdk::{
    api::{
        SourceErrorKind,
        v2::{
            ErrorCode, HostCommand, Id,
            task::{CredentialBucket, Task},
            task_result::{HttpResult, OriginResult, ReadResult, StoreRead},
        },
    },
    client::{Host, completed},
    ops, source,
};
pub(super) use page::Cache;
use serde_json::Value;
use std::rc::Rc;

pub(super) enum Intent {
    Browse {
        path: String,
        folder_id: Option<String>,
        query: Option<String>,
    },
    Resolve {
        entry: String,
    },
}
enum Phase {
    Origin,
    WaitingOrigin,
    Secret,
    Http,
    Read,
    Finished,
}
pub(super) struct PropfindHttpError {
    pub message: &'static str,
    pub kind: SourceErrorKind,
    pub focus_field: Option<&'static str>,
}

pub(super) enum PropfindStep {
    Pending {
        commands: Vec<HostCommand>,
        next_op: Option<Id>,
    },
    CachedReady,
    Listing(WebDavListResult),
    HttpError(PropfindHttpError),
}

/// Shared origin-lookup -> secret-read -> PROPFIND -> streamed XML state machine
/// used by both [`Job`] (browse/resolve) and `probe::ProbeJob`.
pub(super) struct PropfindOp {
    phase: Phase,
    origin: String,
    pub grant: Option<Id>,
    pub headers: Vec<(String, String)>,
    url: url::Url,
    handle: Option<Id>,
    propfind: protocol::Propfind,
    timeout_ms: u32,
}

impl PropfindOp {
    pub fn start(
        conn: &WebDavConnection,
        path: &str,
        timeout_ms: u32,
        host: &mut impl Host,
    ) -> Result<(Self, Id), ErrorCode> {
        let url = conn
            .build_url(path, true)
            .map_err(|_| ErrorCode::InvalidArgument)?;
        let propfind = protocol::Propfind::new(&url, path)?;
        let origin = url.origin().ascii_serialization();
        let op = ops::origin_lookup(host, origin.clone())?;
        Ok((
            Self {
                phase: Phase::Origin,
                origin,
                grant: None,
                headers: Vec::new(),
                url,
                handle: None,
                propfind,
                timeout_ms,
            },
            op,
        ))
    }

    pub fn waiting_origin(&self) -> bool {
        matches!(self.phase, Phase::WaitingOrigin)
    }

    pub fn cancel(mut self, host: &mut impl Host) {
        if let Some(id) = self.handle.take() {
            host.close(id);
        }
    }

    fn needs_plaintext_consent(&self, auth: &WebDavAuth) -> bool {
        self.url.scheme() == "http" && *auth != WebDavAuth::None
    }

    #[allow(clippy::too_many_arguments)]
    pub fn authorized(
        &mut self,
        conn: &WebDavConnection,
        origin: &str,
        grant: Option<Id>,
        insecure: bool,
        inline_secret: Option<&str>,
        skip_http: bool,
        host: &mut impl Host,
    ) -> Result<PropfindStep, ErrorCode> {
        if url::Url::parse(origin)
            .map_err(|_| ErrorCode::Denied)?
            .origin()
            != self.url.origin()
            || (self.needs_plaintext_consent(&conn.auth) && !insecure)
        {
            return Err(ErrorCode::Denied);
        }
        self.grant = Some(grant.ok_or(ErrorCode::Denied)?);
        if conn.auth == WebDavAuth::None {
            self.headers.clear();
            return self.start_http_or_cached(skip_http, host);
        }
        if let Some(secret) = inline_secret {
            self.headers = conn
                .auth_headers_with_secret(Some(secret))
                .into_iter()
                .collect();
            return self.start_http_or_cached(skip_http, host);
        }
        let key = config::secret_key(conn)
            .ok_or(ErrorCode::AuthFailed)?
            .to_owned();
        self.phase = Phase::Secret;
        let op = ops::secret_read(host, CredentialBucket::Plugin, key)?;
        Ok(PropfindStep::Pending {
            commands: Vec::new(),
            next_op: Some(op),
        })
    }

    fn start_http_or_cached(
        &mut self,
        skip_http: bool,
        host: &mut impl Host,
    ) -> Result<PropfindStep, ErrorCode> {
        if skip_http {
            return Ok(PropfindStep::CachedReady);
        }
        let mut headers = self.headers.clone();
        headers.push(("Depth".into(), "1".into()));
        headers.push((
            "Content-Type".into(),
            "application/xml; charset=utf-8".into(),
        ));
        let mut body = host.scoped_blob(protocol::PROPFIND_REQUEST_XML)?;
        let body_id = body.id();
        let op = body.host().submit(&Task::HttpStart {
            method: "PROPFIND".into(),
            url: self.url.to_string(),
            headers,
            body_handle: Some(body_id),
            stream_body: false,
            // DAV identity is tied to this exact server/root. Configure
            // its canonical endpoint explicitly instead of forwarding credentials.
            follow_redirects: false,
            timeout_ms: Some(self.timeout_ms),
            origin_grant: self.grant,
        })?;
        self.phase = Phase::Http;
        Ok(PropfindStep::Pending {
            commands: Vec::new(),
            next_op: Some(op),
        })
    }

    fn read(&mut self, host: &mut impl Host) -> Result<Id, ErrorCode> {
        self.phase = Phase::Read;
        match ops::http_read(
            host,
            self.handle.ok_or(ErrorCode::BadState)?,
            protocol::PROPFIND_READ_BYTES,
        ) {
            Ok(operation) => Ok(operation),
            Err(error) => {
                self.close_handle(host);
                Err(error)
            }
        }
    }

    fn close_handle(&mut self, host: &mut impl Host) {
        if let Some(handle) = self.handle.take() {
            host.close(handle);
        }
    }

    pub fn complete(
        &mut self,
        conn: &WebDavConnection,
        origin_request_id: Id,
        value: Value,
        inline_secret: Option<&str>,
        skip_http: bool,
        host: &mut impl Host,
    ) -> Result<PropfindStep, ErrorCode> {
        let phase = std::mem::replace(&mut self.phase, Phase::Finished);
        let next_op = match phase {
            Phase::Origin => match completed::<OriginResult>(value) {
                Ok(result) if !self.needs_plaintext_consent(&conn.auth) || result.insecure_auth => {
                    return self.authorized(
                        conn,
                        &result.origin,
                        Some(result.origin_grant),
                        result.insecure_auth,
                        inline_secret,
                        skip_http,
                        host,
                    );
                }
                Ok(_) | Err(ErrorCode::Denied) => {
                    self.phase = Phase::WaitingOrigin;
                    return Ok(PropfindStep::Pending {
                        commands: vec![HostCommand::RequestOrigin {
                            request_id: origin_request_id,
                            origin: self.origin.clone(),
                        }],
                        next_op: None,
                    });
                }
                Err(e) => return Err(e),
            },
            Phase::Secret => {
                let secret: StoreRead = completed(value)?;
                if conn.auth != WebDavAuth::None && secret.store_value.is_none() {
                    return Err(ErrorCode::AuthFailed);
                }
                self.headers = conn
                    .auth_headers_with_secret(secret.store_value.as_deref())
                    .into_iter()
                    .collect();
                return self.start_http_or_cached(skip_http, host);
            }
            Phase::Http => {
                let HttpResult::Response {
                    stream_handle,
                    status,
                    url,
                    headers,
                    ..
                } = completed::<HttpResult>(value)?
                else {
                    return Err(ErrorCode::BadState);
                };
                self.handle = Some(stream_handle);
                if !matches!(status, 200 | 207) {
                    let is_digest_only = status == 401
                        && headers.iter().any(|(k, v)| {
                            k.eq_ignore_ascii_case("www-authenticate")
                                && v.to_ascii_lowercase().contains("digest")
                        })
                        && !headers.iter().any(|(k, v)| {
                            k.eq_ignore_ascii_case("www-authenticate")
                                && (v.to_ascii_lowercase().contains("basic")
                                    || v.to_ascii_lowercase().contains("bearer"))
                        });
                    let http_err = if is_digest_only {
                        Some(PropfindHttpError {
                            message: "服务器要求用 Digest 方式登录，Iris 现在只支持账号密码（Basic）和令牌（Bearer）。在 NAS 的 WebDAV 设置里打开 Basic 登录后再试。",
                            kind: SourceErrorKind::Config,
                            focus_field: None,
                        })
                    } else if matches!(status, 401 | 403) {
                        None
                    } else if matches!(status, 301 | 302 | 303 | 307 | 308) {
                        Some(PropfindHttpError {
                            message: "服务器把地址跳转到了别处。请填 WebDAV 的最终地址再试一次。",
                            kind: SourceErrorKind::Config,
                            focus_field: Some("endpoint"),
                        })
                    } else if status == 404 {
                        Some(PropfindHttpError {
                            message: "找不到这个文件夹（HTTP 404）。请检查地址和「更多选项」里的起始文件夹。",
                            kind: SourceErrorKind::NotFound,
                            focus_field: Some(
                                if conn.base_path.is_empty() || conn.base_path == "/" {
                                    "endpoint"
                                } else {
                                    "base_path"
                                },
                            ),
                        })
                    } else if status == 405 {
                        Some(PropfindHttpError {
                            message: "服务器不支持 WebDAV 目录读取（HTTP 405）。请检查地址是不是完整的 WebDAV 路径。",
                            kind: SourceErrorKind::Config,
                            focus_field: Some("endpoint"),
                        })
                    } else {
                        None
                    };
                    if let Some(err) = http_err {
                        self.close_handle(host);
                        return Ok(PropfindStep::HttpError(err));
                    }
                    self.close_handle(host);
                    if matches!(status, 401 | 403) {
                        return Err(ErrorCode::AuthFailed);
                    }
                    return Err(ErrorCode::IoError);
                }
                let response_url = match url::Url::parse(&url) {
                    Ok(url) => url,
                    Err(_) => {
                        self.close_handle(host);
                        return Err(ErrorCode::InvalidArgument);
                    }
                };
                if response_url != self.url {
                    self.close_handle(host);
                    return Err(ErrorCode::Denied);
                }
                self.read(host)?
            }
            Phase::Read => {
                let response: ReadResult = match completed(value) {
                    Ok(response) => response,
                    Err(error) => {
                        self.close_handle(host);
                        return Err(error);
                    }
                };
                let bytes = match host.take_blob(response.blob) {
                    Ok(bytes) => bytes,
                    Err(error) => {
                        self.close_handle(host);
                        return Err(error);
                    }
                };
                let listing = match self.propfind.push(&self.url, &bytes, response.eof) {
                    Ok(listing) => listing,
                    Err(error) => {
                        self.close_handle(host);
                        return Err(error);
                    }
                };
                if let Some(listing) = listing {
                    self.close_handle(host);
                    return Ok(PropfindStep::Listing(listing));
                }
                self.read(host)?
            }
            _ => return Err(ErrorCode::BadState),
        };
        Ok(PropfindStep::Pending {
            commands: Vec::new(),
            next_op: Some(next_op),
        })
    }
}

pub(super) struct Job {
    request: Id,
    pub conn: WebDavConnection,
    intent: Intent,
    op: PropfindOp,
    cached: Option<Rc<WebDavListResult>>,
}
pub(super) enum Progress {
    Pending {
        commands: Vec<HostCommand>,
        next_op: Option<Id>,
    },
    Finished(Vec<HostCommand>, Option<Box<Cache>>),
}
impl Job {
    pub fn start(
        request: Id,
        conn: WebDavConnection,
        intent: Intent,
        cache: Option<&Cache>,
        host: &mut impl Host,
    ) -> Result<(Self, Id), ErrorCode> {
        let path = match &intent {
            Intent::Browse { path, .. } => path.clone(),
            Intent::Resolve { entry } => {
                protocol::parent_dav_path(entry).ok_or(ErrorCode::InvalidArgument)?
            }
        };
        let (op, id) = PropfindOp::start(&conn, &path, 60_000, host)?;
        let cached = matches!(intent, Intent::Resolve { .. })
            .then_some(cache)
            .flatten()
            .filter(|c| c.conn == conn && c.listing.path == path)
            .map(|c| c.listing.clone());
        Ok((
            Self {
                request,
                conn,
                intent,
                op,
                cached,
            },
            id,
        ))
    }
    pub fn waiting_origin(&self) -> bool {
        self.op.waiting_origin()
    }
    pub fn same_intent(&self, intent: &Intent) -> bool {
        matches!(
            (&self.intent, intent),
            (Intent::Browse { .. }, Intent::Browse { .. })
                | (Intent::Resolve { .. }, Intent::Resolve { .. })
        )
    }
    pub fn cancel(self, host: &mut impl Host) {
        self.op.cancel(host);
    }
    pub fn authorized(
        &mut self,
        origin: String,
        grant: Option<Id>,
        insecure: bool,
        host: &mut impl Host,
    ) -> Result<Progress, ErrorCode> {
        let step = self.op.authorized(
            &self.conn,
            &origin,
            grant,
            insecure,
            None,
            self.cached.is_some(),
            host,
        )?;
        self.map_step(step)
    }
    pub fn complete(&mut self, value: Value, host: &mut impl Host) -> Result<Progress, ErrorCode> {
        let step = self.op.complete(
            &self.conn,
            self.request,
            value,
            None,
            self.cached.is_some(),
            host,
        )?;
        self.map_step(step)
    }
    fn map_step(&mut self, step: PropfindStep) -> Result<Progress, ErrorCode> {
        match step {
            PropfindStep::Pending { commands, next_op } => {
                Ok(Progress::Pending { commands, next_op })
            }
            PropfindStep::CachedReady => {
                let listing = self.cached.take().ok_or(ErrorCode::BadState)?;
                self.finish(listing)
            }
            PropfindStep::Listing(listing) => self.finish(Rc::new(listing)),
            PropfindStep::HttpError(err) => Ok(Progress::Finished(
                error(
                    self.request,
                    err.message,
                    err.kind,
                    err.focus_field.map(str::to_owned),
                ),
                None,
            )),
        }
    }
    fn finish(&self, listing: Rc<WebDavListResult>) -> Result<Progress, ErrorCode> {
        let cache = Cache::new(
            self.conn.clone(),
            listing,
            self.request,
            match &self.intent {
                Intent::Browse { query, .. } => query.clone(),
                _ => None,
            },
            match &self.intent {
                Intent::Browse { folder_id, .. } => folder_id.clone(),
                _ => None,
            },
        )?;
        let (commands, next_cache) = match &self.intent {
            Intent::Browse { folder_id, .. } => (
                cache.first_page(self.request, folder_id.as_deref())?,
                Some(Box::new(cache)),
            ),
            Intent::Resolve { entry } => (
                cache.resolve(self.request, entry, &self.op.headers, self.op.grant)?,
                None,
            ),
        };
        Ok(Progress::Finished(commands, next_cache))
    }
}
pub(super) fn error(
    request_id: Id,
    message: impl Into<String>,
    kind: SourceErrorKind,
    focus_field: Option<String>,
) -> Vec<HostCommand> {
    vec![source::source_error(request_id, message, kind, focus_field)]
}
pub(super) fn auth_focus_field(auth: &WebDavAuth) -> Option<String> {
    match auth {
        WebDavAuth::Basic { .. } => Some("password".into()),
        WebDavAuth::Bearer => Some("token".into()),
        WebDavAuth::None => None,
    }
}
pub(super) fn failure_message_for_auth(code: ErrorCode, auth: Option<&WebDavAuth>) -> &'static str {
    match code {
        ErrorCode::Denied => {
            "没有获得连接授权。请确认服务器地址和授权，使用 HTTP 发送密码或令牌还需允许明文传输。"
        }
        ErrorCode::AuthFailed => match auth {
            Some(WebDavAuth::Bearer) => {
                "服务器拒绝了这个访问令牌。如果令牌已过期或已重置，请在这里更新。"
            }
            Some(WebDavAuth::None) => {
                "这台服务器需要登录后才能访问。请编辑设置并选择账号密码或令牌登录。"
            }
            _ => "用户名或密码不对。最近改过 NAS 密码的话，这里也要更新。",
        },
        ErrorCode::Backpressure => "同时在读的文件夹太多了。稍等几秒再试。",
        ErrorCode::QuotaExceeded => {
            "这个文件夹里的内容太多。请在「更多选项」里选择更深一层的起始文件夹。"
        }
        ErrorCode::StaleHandle => "文件夹内容刚刚变了，这份列表已经过期。刷新一下这个文件夹。",
        ErrorCode::Cancelled => "已停止读取这个文件夹。需要时重新打开就行。",
        ErrorCode::Timeout => "服务器太久没有回应。确认 NAS 开着、和这台电脑在同一网络，再重试。",
        _ => "没能读到这个文件夹。检查地址对不对、这个账号有没有这个文件夹的权限，再重试。",
    }
}
pub(super) fn failure(request: Id, code: ErrorCode, auth: Option<&WebDavAuth>) -> Vec<HostCommand> {
    let (kind, focus_field) = match code {
        ErrorCode::AuthFailed => (SourceErrorKind::Auth, auth.and_then(auth_focus_field)),
        ErrorCode::QuotaExceeded => (SourceErrorKind::Config, Some("base_path".into())),
        ErrorCode::InvalidArgument => (SourceErrorKind::Config, Some("endpoint".into())),
        ErrorCode::StaleHandle => (SourceErrorKind::NotFound, None),
        _ => (SourceErrorKind::Network, None),
    };
    error(
        request,
        failure_message_for_auth(code, auth),
        kind,
        focus_field,
    )
}
