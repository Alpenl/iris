//! Bounded WebDAV connection probe run before saving or on "Test Connection".
use super::{
    browse, config,
    modal::ValidatedServer,
    protocol::{self, WebDavAuth, WebDavConnection},
};
use iris_plugin_sdk::{
    api::v2::{
        ErrorCode, HostCommand, Id,
        task::{CredentialBucket, Task},
        task_result::{HttpResult, OriginResult, ReadResult, StoreRead},
    },
    client::{Host, completed},
    ops,
};
use serde_json::Value;

/// High-bit tag so probe origin consent requests never collide with host-allocated
/// sequential `SourceBrowse` / `SourceResolve` request IDs (`1, 2, 3, ...`),
/// while staying strictly within `1..=i64::MAX`.
const PROBE_ORIGIN_ID_BASE: u64 = 1 << 48;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ProbeReceipt {
    pub conn: WebDavConnection,
    pub secret: Option<String>,
    pub item_count: usize,
}

enum Phase {
    Origin,
    WaitingOrigin,
    Secret,
    Http,
    Read,
    Finished,
}

pub(super) enum Progress {
    Pending {
        commands: Vec<HostCommand>,
        next_op: Option<Id>,
    },
    Ready {
        item_count: usize,
    },
    Failed(String),
}

pub(super) struct ProbeJob {
    pub seq: u64,
    pub origin_request_id: Id,
    pub modal_id: String,
    pub save_after: bool,
    pub validated: ValidatedServer,
    phase: Phase,
    origin: String,
    grant: Option<Id>,
    url: url::Url,
    handle: Option<Id>,
    body: Vec<u8>,
}

impl ProbeJob {
    pub fn start(
        seq: u64,
        modal_id: String,
        save_after: bool,
        validated: ValidatedServer,
        host: &mut impl Host,
    ) -> Result<(Self, Id), ErrorCode> {
        let url = validated
            .conn
            .build_url("/", true)
            .map_err(|_| ErrorCode::InvalidArgument)?;
        let origin = url.origin().ascii_serialization();
        let op = ops::origin_lookup(host, origin.clone())?;
        Ok((
            Self {
                seq,
                origin_request_id: Id(PROBE_ORIGIN_ID_BASE | (seq & 0xFFFF_FFFF)),
                modal_id,
                save_after,
                validated,
                phase: Phase::Origin,
                origin,
                grant: None,
                url,
                handle: None,
                body: Vec::new(),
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

    fn needs_plaintext_consent(&self) -> bool {
        self.url.scheme() == "http" && self.validated.conn.auth != WebDavAuth::None
    }

    fn request_origin(&mut self) -> Progress {
        self.phase = Phase::WaitingOrigin;
        Progress::Pending {
            commands: vec![HostCommand::RequestOrigin {
                request_id: self.origin_request_id,
                origin: self.origin.clone(),
            }],
            next_op: None,
        }
    }

    pub fn authorized(
        &mut self,
        origin: String,
        grant: Option<Id>,
        insecure: bool,
        host: &mut impl Host,
    ) -> Result<Id, ErrorCode> {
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
        if self.validated.conn.auth != WebDavAuth::None && self.validated.secret.is_none() {
            let key = config::secret_key(&self.validated.conn)
                .ok_or(ErrorCode::AuthFailed)?
                .to_owned();
            self.phase = Phase::Secret;
            ops::secret_read(host, CredentialBucket::Plugin, key)
        } else {
            let secret = self.validated.secret.clone();
            self.start_propfind(secret.as_deref(), host)
        }
    }

    fn start_propfind(
        &mut self,
        secret: Option<&str>,
        host: &mut impl Host,
    ) -> Result<Id, ErrorCode> {
        let mut headers: Vec<(String, String)> = self
            .validated
            .conn
            .auth_headers_with_secret(secret)
            .into_iter()
            .collect();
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
            follow_redirects: false,
            timeout_ms: Some(15_000),
            origin_grant: self.grant,
        })?;
        self.phase = Phase::Http;
        Ok(op)
    }

    fn read(&mut self, host: &mut impl Host) -> Result<Id, ErrorCode> {
        self.phase = Phase::Read;
        ops::http_read(host, self.handle.ok_or(ErrorCode::BadState)?, 256 * 1024)
    }

    pub fn complete(&mut self, value: Value, host: &mut impl Host) -> Result<Progress, ErrorCode> {
        let phase = std::mem::replace(&mut self.phase, Phase::Finished);
        let next_op = match phase {
            Phase::Origin => match completed::<OriginResult>(value) {
                Ok(result) if !self.needs_plaintext_consent() || result.insecure_auth => self
                    .authorized(
                        result.origin,
                        Some(result.origin_grant),
                        result.insecure_auth,
                        host,
                    )?,
                Ok(_) | Err(ErrorCode::Denied) => return Ok(self.request_origin()),
                Err(e) => return Err(e),
            },
            Phase::Secret => {
                let secret: StoreRead = completed(value)?;
                if self.validated.conn.auth != WebDavAuth::None && secret.store_value.is_none() {
                    return Err(ErrorCode::AuthFailed);
                }
                self.start_propfind(secret.store_value.as_deref(), host)?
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
                        return Ok(Progress::Failed(
                            "服务器要求用 Digest 方式登录，Iris 现在只支持账号密码（Basic）和令牌（Bearer）。在 NAS 的 WebDAV 设置里打开 Basic 登录后再试。"
                                .into(),
                        ));
                    }
                    if matches!(status, 401 | 403) {
                        return Err(ErrorCode::AuthFailed);
                    }
                    if matches!(status, 301 | 302 | 303 | 307 | 308) {
                        host.close(self.handle.take().unwrap());
                        return Ok(Progress::Failed(
                            "服务器把地址跳转到了别处。请填 WebDAV 的最终地址再试一次。".into(),
                        ));
                    }
                    if status == 404 {
                        host.close(self.handle.take().unwrap());
                        return Ok(Progress::Failed(
                            "找不到这个目录（HTTP 404）。检查地址和「从哪个文件夹开始」写得对不对。"
                                .into(),
                        ));
                    }
                    if status == 405 {
                        host.close(self.handle.take().unwrap());
                        return Ok(Progress::Failed(
                            "服务器不支持 WebDAV 目录读取（HTTP 405）。请检查地址是不是完整的 WebDAV 路径。"
                                .into(),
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
                        .validated
                        .conn
                        .root_segments()
                        .map_err(|_| ErrorCode::InvalidArgument)?;
                    let listing = protocol::parse_propfind_xml(xml, &self.url, &root, "/")
                        .map_err(|_| ErrorCode::InvalidArgument)?;
                    self.body = Vec::new();
                    let item_count = listing.subfolders.len() + listing.entries.len();
                    return Ok(Progress::Ready { item_count });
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
}

pub(super) fn error_message(code: ErrorCode, auth: Option<&WebDavAuth>) -> &'static str {
    browse::failure_message_for_auth(code, auth)
}
