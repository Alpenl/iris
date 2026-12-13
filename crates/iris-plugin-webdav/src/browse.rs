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
pub(super) struct Job {
    request: Id,
    pub conn: WebDavConnection,
    intent: Intent,
    phase: Phase,
    origin: String,
    grant: Option<Id>,
    headers: Vec<(String, String)>,
    path: String,
    url: url::Url,
    handle: Option<Id>,
    body: Vec<u8>,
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
        let url = conn
            .build_url(&path, true)
            .map_err(|_| ErrorCode::InvalidArgument)?;
        let origin = url.origin().ascii_serialization();
        let id = ops::origin_lookup(host, origin.clone())?;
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
                phase: Phase::Origin,
                origin,
                grant: None,
                headers: Vec::new(),
                path,
                url,
                handle: None,
                body: Vec::new(),
                cached,
            },
            id,
        ))
    }
    pub fn waiting_origin(&self) -> bool {
        matches!(self.phase, Phase::WaitingOrigin)
    }
    pub fn same_intent(&self, intent: &Intent) -> bool {
        matches!(
            (&self.intent, intent),
            (Intent::Browse { .. }, Intent::Browse { .. })
                | (Intent::Resolve { .. }, Intent::Resolve { .. })
        )
    }
    pub fn cancel(mut self, host: &mut impl Host) {
        if let Some(id) = self.handle.take() {
            host.close(id);
        }
    }
    fn needs_plaintext_consent(&self) -> bool {
        self.url.scheme() == "http" && self.conn.auth != WebDavAuth::None
    }
    pub fn authorized(
        &mut self,
        origin: String,
        grant: Option<Id>,
        insecure: bool,
        host: &mut impl Host,
    ) -> Result<Progress, ErrorCode> {
        if url::Url::parse(&origin)
            .map_err(|_| ErrorCode::Denied)?
            .origin()
            != self.url.origin()
            || grant.is_none()
            || (self.needs_plaintext_consent() && !insecure)
        {
            return Err(ErrorCode::Denied);
        }
        self.grant = grant;
        if self.conn.auth == WebDavAuth::None {
            self.headers.clear();
            return self.start_propfind_or_finish(host);
        }
        let key = config::secret_key(&self.conn)
            .ok_or(ErrorCode::AuthFailed)?
            .to_owned();
        self.phase = Phase::Secret;
        let op = ops::secret_read(host, CredentialBucket::Plugin, key)?;
        Ok(Progress::Pending {
            commands: Vec::new(),
            next_op: Some(op),
        })
    }
    fn start_propfind_or_finish(&mut self, host: &mut impl Host) -> Result<Progress, ErrorCode> {
        if let Some(cached) = self.cached.take() {
            return self.finish(cached);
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
            timeout_ms: Some(30_000),
            origin_grant: self.grant,
        })?;
        self.phase = Phase::Http;
        Ok(Progress::Pending {
            commands: Vec::new(),
            next_op: Some(op),
        })
    }
    fn request_origin(&mut self) -> Progress {
        self.phase = Phase::WaitingOrigin;
        Progress::Pending {
            commands: vec![HostCommand::RequestOrigin {
                request_id: self.request,
                origin: self.origin.clone(),
            }],
            next_op: None,
        }
    }
    pub fn complete(&mut self, value: Value, host: &mut impl Host) -> Result<Progress, ErrorCode> {
        let phase = std::mem::replace(&mut self.phase, Phase::Finished);
        let next_op = match phase {
            Phase::Origin => match completed::<OriginResult>(value) {
                Ok(result) if !self.needs_plaintext_consent() || result.insecure_auth => {
                    return self.authorized(
                        result.origin,
                        Some(result.origin_grant),
                        result.insecure_auth,
                        host,
                    );
                }
                Ok(_) | Err(ErrorCode::Denied) => return Ok(self.request_origin()),
                Err(e) => return Err(e),
            },
            Phase::Secret => {
                let secret: StoreRead = completed(value)?;
                if self.conn.auth != WebDavAuth::None && secret.store_value.is_none() {
                    return Err(ErrorCode::AuthFailed);
                }
                self.headers = self
                    .conn
                    .auth_headers_with_secret(secret.store_value.as_deref())
                    .into_iter()
                    .collect();
                return self.start_propfind_or_finish(host);
            }
            Phase::Http => {
                let response: HttpResult = completed(value)?;
                let HttpResult::Response {
                    stream_handle,
                    status,
                    url,
                    headers,
                    ..
                } = response
                else {
                    return Err(ErrorCode::BadState);
                };
                self.handle = Some(stream_handle);
                if !matches!(status, 200 | 207) {
                    if status == 401
                        && headers.iter().any(|(k, v)| {
                            k.eq_ignore_ascii_case("www-authenticate")
                                && v.to_ascii_lowercase().contains("digest")
                        })
                        && !headers.iter().any(|(k, v)| {
                            k.eq_ignore_ascii_case("www-authenticate")
                                && (v.to_ascii_lowercase().contains("basic")
                                    || v.to_ascii_lowercase().contains("bearer"))
                        })
                    {
                        host.close(self.handle.take().unwrap());
                        return Ok(Progress::Finished(
                            error(
                                self.request,
                                "服务器要求用 Digest 方式登录，Iris 现在只支持账号密码（Basic）和令牌（Bearer）。在 NAS 的 WebDAV 设置里打开 Basic 登录后再试。",
                                SourceErrorKind::Config,
                                None,
                            ),
                            None,
                        ));
                    }
                    if matches!(status, 401 | 403) {
                        return Err(ErrorCode::AuthFailed);
                    }
                    if matches!(status, 301 | 302 | 303 | 307 | 308) {
                        host.close(self.handle.take().unwrap());
                        return Ok(Progress::Finished(
                            error(
                                self.request,
                                "服务器把地址跳转到了别处。请填 WebDAV 的最终地址再试一次。",
                                SourceErrorKind::Config,
                                Some("endpoint".into()),
                            ),
                            None,
                        ));
                    }
                    if status == 404 {
                        host.close(self.handle.take().unwrap());
                        return Ok(Progress::Finished(
                            error(
                                self.request,
                                "找不到这个目录（HTTP 404）。检查地址和「从哪个文件夹开始」写得对不对。",
                                SourceErrorKind::NotFound,
                                Some("base_path".into()),
                            ),
                            None,
                        ));
                    }
                    if status == 405 {
                        host.close(self.handle.take().unwrap());
                        return Ok(Progress::Finished(
                            error(
                                self.request,
                                "服务器不支持 WebDAV 目录读取（HTTP 405）。请检查地址是不是完整的 WebDAV 路径。",
                                SourceErrorKind::Config,
                                Some("endpoint".into()),
                            ),
                            None,
                        ));
                    }
                    return Err(ErrorCode::IoError);
                }
                if url::Url::parse(&url).map_err(|_| ErrorCode::InvalidArgument)? != self.url {
                    return Err(ErrorCode::Denied);
                }
                self.read(host)?
            }
            Phase::Read => {
                let response: ReadResult = completed(value)?;
                let bytes = host.take_blob(response.blob)?;
                if self.body.len() + bytes.len() > protocol::MAX_PROPFIND_XML_BYTES {
                    return Err(ErrorCode::QuotaExceeded);
                }
                self.body.extend_from_slice(&bytes);
                if response.eof {
                    host.close(self.handle.take().ok_or(ErrorCode::BadState)?);
                    let xml =
                        std::str::from_utf8(&self.body).map_err(|_| ErrorCode::InvalidArgument)?;
                    let (_, root) = self
                        .conn
                        .root_segments()
                        .map_err(|_| ErrorCode::InvalidArgument)?;
                    let listing = protocol::parse_propfind_xml(xml, &self.url, &root, &self.path)
                        .map_err(|_| ErrorCode::InvalidArgument)?;
                    self.body = Vec::new();
                    return self.finish(Rc::new(listing));
                }
                if bytes.is_empty() {
                    return Err(ErrorCode::IoError);
                }
                self.read(host)?
            }
            _ => return Err(ErrorCode::BadState),
        };
        Ok(Progress::Pending {
            commands: Vec::new(),
            next_op: Some(next_op),
        })
    }
    fn read(&mut self, host: &mut impl Host) -> Result<Id, ErrorCode> {
        self.phase = Phase::Read;
        ops::http_read(host, self.handle.ok_or(ErrorCode::BadState)?, 256 * 1024)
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
        )?;
        let (commands, next_cache) = match &self.intent {
            Intent::Browse { folder_id, .. } => (
                cache.first_page(self.request, folder_id.as_deref())?,
                Some(Box::new(cache)),
            ),
            Intent::Resolve { entry } => (
                cache.resolve(self.request, entry, &self.headers, self.grant)?,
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
            "还没允许 Iris 连接这台服务器，或者地址是 http:// 而没允许明文发送密码。重新打开这个位置并在弹出的确认里允许；能用 https:// 的话换成 https://。"
        }
        ErrorCode::AuthFailed => match auth {
            Some(WebDavAuth::Bearer) => {
                "服务器拒绝了这个访问令牌。如果令牌已过期或已重置，请在这里更新。"
            }
            Some(WebDavAuth::None) => {
                "这台服务器需要登录后才能访问。请编辑设置并选择账号密码或令牌登录。"
            }
            _ => "服务器说用户名或密码不对。如果最近在 NAS 上改过密码，这里也要更新。",
        },
        ErrorCode::Backpressure => "同时在读的文件夹太多了。稍等几秒再试。",
        ErrorCode::QuotaExceeded => {
            "这个文件夹里的东西太多，一次读不完。把「从哪个文件夹开始」改到更深一层再试。"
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
        _ => (SourceErrorKind::Network, None),
    };
    error(
        request,
        failure_message_for_auth(code, auth),
        kind,
        focus_field,
    )
}
