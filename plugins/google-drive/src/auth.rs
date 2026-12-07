//! Multi-mode Google OAuth 2.0 state machines (`desktop_loopback`, `desktop_paste`,
//! `device_code`, `token_import`), buffered HTTP helpers, `/drive/v3/about` identity
//! discovery, account deduplication, and token refresh payload parsers.

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use iris_plugin_sdk::{
    api::v2::{
        ErrorCode, Id,
        task_result::{HttpResult, ReadResult},
    },
    client::{Host, completed, crypto},
    ops,
};
use serde::Deserialize;
use serde_json::Value;
use url::Url;

use crate::api::{
    AboutResponse, OAUTH_AUTH_URL, OAUTH_DEVICE_URL, OAUTH_TOKEN_URL, SCOPE_DRIVE_FILE,
    SCOPE_DRIVE_READONLY, bearer_headers, build_about_url,
};
use crate::config::{
    AccountRecord, AccountSecret, AuthMode, CachedToken, MAX_ACCOUNTS, RootPreference,
    clean_descriptor_text, mint_account_id, mint_credential_key,
};

const HTTP_READ_CHUNK: u32 = 64 * 1024;
const MAX_JSON_BODY_BYTES: usize = 2 * 1024 * 1024;
pub const PASTE_REDIRECT_URI: &str = "http://127.0.0.1";
pub const LOOPBACK_CALLBACK_PATH: &str = "/oauth/callback";
pub const POLL_DEVICE_ACTION_ID: &str = "poll_device_token";

pub fn now_epoch_ms(host: &mut impl Host) -> u64 {
    host.clock(false).map(|id| id.0).unwrap_or(0)
}

pub fn now_epoch_secs(host: &mut impl Host) -> u64 {
    now_epoch_ms(host) / 1000
}

/// Multi-chunk buffered HTTP fetcher that always closes its `stream_handle` and
/// consumes every completion blob without leaking handles.
pub enum HttpFetch {
    AwaitingResponse,
    ReadingBody {
        stream_handle: Id,
        status: u16,
        body: Vec<u8>,
    },
}

pub enum HttpFetchStep {
    Continue(Id),
    Done { status: u16, body: Vec<u8> },
}

impl HttpFetch {
    pub fn start_get(
        url: impl Into<String>,
        headers: Vec<(String, String)>,
        host: &mut impl Host,
    ) -> Result<(Self, Id), ErrorCode> {
        let op = ops::http_start(
            host,
            "GET",
            url,
            headers,
            None,
            false,
            true,
            Some(30_000),
            None,
        )?;
        Ok((Self::AwaitingResponse, op))
    }

    pub fn start_post_form(
        url: impl Into<String>,
        form_pairs: &[(&str, &str)],
        host: &mut impl Host,
    ) -> Result<(Self, Id), ErrorCode> {
        let mut ser = url::form_urlencoded::Serializer::new(String::new());
        for &(k, v) in form_pairs {
            ser.append_pair(k, v);
        }
        let encoded = ser.finish();
        let mut scoped = host.scoped_blob(encoded.as_bytes())?;
        let blob_id = scoped.id();
        let op = ops::http_start(
            scoped.host(),
            "POST",
            url,
            vec![(
                "Content-Type".into(),
                "application/x-www-form-urlencoded".into(),
            )],
            Some(blob_id),
            false,
            false,
            Some(30_000),
            None,
        )?;
        Ok((Self::AwaitingResponse, op))
    }

    pub fn on_completed(
        &mut self,
        result: Value,
        host: &mut impl Host,
    ) -> Result<HttpFetchStep, (ErrorCode, Option<String>)> {
        match self {
            Self::AwaitingResponse => {
                let resp: HttpResult = ops::completed_with_message(result)?;
                match resp {
                    HttpResult::Response {
                        stream_handle,
                        status,
                        ..
                    } => match ops::http_read(host, stream_handle, HTTP_READ_CHUNK) {
                        Ok(read_op) => {
                            *self = Self::ReadingBody {
                                stream_handle,
                                status,
                                body: Vec::new(),
                            };
                            Ok(HttpFetchStep::Continue(read_op))
                        }
                        Err(code) => {
                            host.close(stream_handle);
                            Err((code, None))
                        }
                    },
                    HttpResult::Upload { stream_handle, .. } => {
                        host.close(stream_handle);
                        Err((ErrorCode::BadState, None))
                    }
                }
            }
            Self::ReadingBody {
                stream_handle,
                status,
                body,
            } => {
                let handle = *stream_handle;
                let http_status = *status;
                let read: ReadResult = match ops::completed_with_message(result) {
                    Ok(r) => r,
                    Err(err) => {
                        host.close(handle);
                        *self = Self::AwaitingResponse;
                        return Err(err);
                    }
                };
                let chunk = match host.take_blob(read.blob) {
                    Ok(bytes) => bytes,
                    Err(code) => {
                        host.close(handle);
                        *self = Self::AwaitingResponse;
                        return Err((code, None));
                    }
                };
                if body.len().saturating_add(chunk.len()) > MAX_JSON_BODY_BYTES {
                    host.close(handle);
                    *self = Self::AwaitingResponse;
                    return Err((
                        ErrorCode::QuotaExceeded,
                        Some("HTTP 响应体超过 2 MiB 安全上限".into()),
                    ));
                }
                let chunk_empty = chunk.is_empty();
                body.extend_from_slice(&chunk);
                if read.eof || chunk_empty {
                    host.close(handle);
                    let finished = std::mem::take(body);
                    *self = Self::AwaitingResponse;
                    Ok(HttpFetchStep::Done {
                        status: http_status,
                        body: finished,
                    })
                } else {
                    match ops::http_read(host, handle, HTTP_READ_CHUNK) {
                        Ok(next_op) => Ok(HttpFetchStep::Continue(next_op)),
                        Err(code) => {
                            host.close(handle);
                            *self = Self::AwaitingResponse;
                            Err((code, None))
                        }
                    }
                }
            }
        }
    }

    pub fn cancel(self, host: &mut impl Host) {
        if let Self::ReadingBody { stream_handle, .. } = self {
            host.close(stream_handle);
        }
    }
}

/// Builds the Google OAuth 2.0 authorization URL with S256 PKCE, `access_type=offline`,
/// and `prompt=consent select_account` (essential for multi-account switching and refresh tokens).
pub fn build_google_auth_url(
    client_id: &str,
    redirect_uri: &str,
    state: &str,
    code_challenge: &str,
    code_challenge_method: &str,
) -> Result<String, ErrorCode> {
    let mut url = Url::parse(OAUTH_AUTH_URL).map_err(|_| ErrorCode::Internal)?;
    {
        let mut qp = url.query_pairs_mut();
        qp.append_pair("client_id", client_id);
        qp.append_pair("redirect_uri", redirect_uri);
        qp.append_pair("response_type", "code");
        qp.append_pair("scope", SCOPE_DRIVE_READONLY);
        qp.append_pair("code_challenge", code_challenge);
        qp.append_pair("code_challenge_method", code_challenge_method);
        qp.append_pair("state", state);
        qp.append_pair("access_type", "offline");
        qp.append_pair("prompt", "consent select_account");
    }
    Ok(url.into())
}

#[derive(Clone, Debug)]
pub struct PastePkceSession {
    pub client_id: String,
    pub code_verifier: String,
    pub code_challenge: String,
    pub state: String,
    pub auth_url: Option<String>,
}

impl PastePkceSession {
    pub fn generate(client_id: &str, host: &mut impl Host) -> Result<Self, ErrorCode> {
        let mut verifier_rnd = [0u8; 32];
        host.random(&mut verifier_rnd)?;
        let code_verifier = URL_SAFE_NO_PAD.encode(verifier_rnd);
        let digest = crypto::sha256(host, code_verifier.as_bytes())?;
        let code_challenge = URL_SAFE_NO_PAD.encode(digest);

        let mut state_rnd = [0u8; 16];
        host.random(&mut state_rnd)?;
        let state = URL_SAFE_NO_PAD.encode(state_rnd);

        let trimmed_cid = client_id.trim();
        let auth_url = if !trimmed_cid.is_empty() {
            Some(build_google_auth_url(
                trimmed_cid,
                PASTE_REDIRECT_URI,
                &state,
                &code_challenge,
                "S256",
            )?)
        } else {
            None
        };

        Ok(Self {
            client_id: trimmed_cid.to_owned(),
            code_verifier,
            code_challenge,
            state,
            auth_url,
        })
    }

    pub fn bind_client_id(&mut self, client_id: &str) -> Result<String, ErrorCode> {
        let trimmed = client_id.trim();
        let url = build_google_auth_url(
            trimmed,
            PASTE_REDIRECT_URI,
            &self.state,
            &self.code_challenge,
            "S256",
        )?;
        self.client_id = trimmed.to_owned();
        self.auth_url = Some(url.clone());
        Ok(url)
    }
}

/// Tolerant parser for manual `desktop_paste` input:
/// accepts a full loopback redirect URL (`http://127.0.0.1/?state=...&code=4%2F0A...`),
/// a query string fragment (`state=...&code=...` or `?code=...`), or a bare authorization code
/// (including percent-encoded `4%2F0A...` tokens copied directly from a URL bar).
pub fn parse_pasted_auth_input(raw: &str, expected_state: Option<&str>) -> Result<String, String> {
    parse_pasted_auth_input_anyhow(raw, expected_state).map_err(|err| err.to_string())
}

fn parse_pasted_auth_input_anyhow(
    raw: &str,
    expected_state: Option<&str>,
) -> anyhow::Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        anyhow::bail!("请粘贴浏览器跳转后的回调 URL 或授权码 (code)");
    }
    if trimmed.len() > 4096 {
        anyhow::bail!("粘贴的回调内容超长");
    }

    let check_pairs = |pairs: &[(String, String)]| -> anyhow::Result<String> {
        if let Some((_, err)) = pairs.iter().find(|(k, _)| k == "error") {
            let clean = clean_descriptor_text(err, 128);
            anyhow::bail!("Google 授权被拒绝或失败：{clean}");
        }
        if let Some((_, got_state)) = pairs.iter().find(|(k, _)| k == "state")
            && let Some(exp) = expected_state.filter(|s| !s.is_empty())
            && got_state != exp
        {
            anyhow::bail!("回调链接中的 state 校验不匹配，请使用当前弹窗最新生成的授权链接重试");
        }
        let code = pairs
            .iter()
            .find(|(k, _)| k == "code")
            .map(|(_, v)| v.trim())
            .filter(|v| !v.is_empty())
            .ok_or_else(|| anyhow::anyhow!("回调链接中未找到有效的 code 参数"))?;
        if code.len() > 2048 || code.chars().any(char::is_control) {
            anyhow::bail!("授权码格式无效");
        }
        Ok(code.to_owned())
    };

    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        let parsed = Url::parse(trimmed).map_err(|_| anyhow::anyhow!("粘贴的回调 URL 格式无效"))?;
        let mut pairs: Vec<(String, String)> = parsed.query_pairs().into_owned().collect();
        if pairs.is_empty()
            && let Some(frag) = parsed.fragment()
        {
            pairs = url::form_urlencoded::parse(frag.as_bytes())
                .into_owned()
                .collect();
        }
        return check_pairs(&pairs);
    }

    let stripped = trimmed.trim_start_matches(['?', '#']);
    if stripped.contains("code=") || stripped.contains("error=") {
        let pairs: Vec<(String, String)> = url::form_urlencoded::parse(stripped.as_bytes())
            .into_owned()
            .collect();
        return check_pairs(&pairs);
    }

    let decoded = if stripped.contains('%') {
        percent_encoding::percent_decode_str(stripped)
            .decode_utf8()
            .map(|cow| cow.into_owned())
            .unwrap_or_else(|_| stripped.to_owned())
    } else {
        stripped.to_owned()
    };

    if decoded.is_empty()
        || decoded.len() > 2048
        || decoded.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        anyhow::bail!("授权码不能包含空白或控制字符");
    }
    Ok(decoded)
}

#[derive(Clone, Debug, Deserialize)]
pub struct TokenEndpointResponse {
    pub access_token: String,
    #[serde(default)]
    pub expires_in: Option<u64>,
    #[serde(default)]
    pub refresh_token: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct OAuthErrorResponse {
    #[serde(default)]
    pub error: String,
    #[serde(default)]
    pub error_description: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct DeviceCodeResponse {
    pub device_code: String,
    pub user_code: String,
    #[serde(alias = "verification_uri")]
    pub verification_url: String,
    #[serde(default)]
    pub expires_in: Option<u64>,
    #[serde(default)]
    pub interval: Option<u64>,
}

#[derive(Clone, Debug)]
pub struct DeviceFlowSession {
    pub client_id: String,
    pub client_secret: Option<String>,
    pub scope: String,
    pub device_code: String,
    pub user_code: String,
    pub verification_url: String,
    pub interval_ms: u32,
    pub started_at_ms: u64,
    pub deadline_ms: u64,
    pub poll_in_flight: bool,
    pub expired_or_denied: Option<String>,
}

impl DeviceFlowSession {
    pub fn remaining_ratio(&self, now_ms: u64) -> f32 {
        let total = self.deadline_ms.saturating_sub(self.started_at_ms);
        if total == 0 || now_ms >= self.deadline_ms {
            return 0.0;
        }
        let rem = self.deadline_ms.saturating_sub(now_ms);
        ((rem as f64) / (total as f64)).clamp(0.0, 1.0) as f32
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ImportedTokenPayload {
    pub refresh_token: Option<String>,
    pub access_token: Option<String>,
    pub client_id: Option<String>,
    pub client_secret: Option<String>,
}

#[derive(Deserialize)]
struct RcloneTokenJson {
    #[serde(default)]
    access_token: Option<String>,
    #[serde(default)]
    refresh_token: Option<String>,
    #[serde(default)]
    client_id: Option<String>,
    #[serde(default)]
    client_secret: Option<String>,
}

/// Parses a `token_import` input field: supports `rclone` / OAuth Playground JSON blobs
/// (`{"access_token":"...","refresh_token":"..."}`), raw Refresh Tokens, or raw Access Tokens
/// (with optional `"Bearer "` prefix stripped).
pub fn parse_imported_token_payload(
    raw: &str,
    expect_refresh: bool,
) -> Result<ImportedTokenPayload, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(if expect_refresh {
            "请粘贴 Refresh Token 或 rclone JSON 令牌".into()
        } else {
            "请粘贴 Access Token 或 rclone JSON 令牌".into()
        });
    }
    if trimmed.len() > 16 * 1024 {
        return Err("导入的令牌内容超过长度上限".into());
    }

    if trimmed.starts_with('{') {
        let blob: RcloneTokenJson = serde_json::from_str(trimmed).map_err(|_| {
            "JSON 令牌解析失败，请确认粘贴了完整的 rclone / OAuth JSON 对象".to_string()
        })?;
        let clean_opt = |opt: Option<String>| -> Option<String> {
            opt.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty())
        };
        let rt = clean_opt(blob.refresh_token);
        let at = clean_opt(blob.access_token);
        if expect_refresh && rt.is_none() {
            return Err("该 JSON 对象中不包含 refresh_token 字段；如需仅导入临时令牌，请切换为 Access Token 子模式".into());
        }
        if !expect_refresh && at.is_none() {
            return Err("该 JSON 对象中不包含 access_token 字段".into());
        }
        return Ok(ImportedTokenPayload {
            refresh_token: rt,
            access_token: at,
            client_id: clean_opt(blob.client_id),
            client_secret: clean_opt(blob.client_secret),
        });
    }

    let token = if !expect_refresh {
        if trimmed.len() > 7 && trimmed[..7].eq_ignore_ascii_case("bearer ") {
            trimmed[7..].trim()
        } else {
            trimmed
        }
    } else {
        trimmed
    };

    if token.is_empty()
        || token.len() > 2048
        || token.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err("令牌格式无效（不能包含空白或控制字符，且长度不超过 2048 字节）".into());
    }

    if expect_refresh {
        Ok(ImportedTokenPayload {
            refresh_token: Some(token.to_owned()),
            ..Default::default()
        })
    } else {
        Ok(ImportedTokenPayload {
            access_token: Some(token.to_owned()),
            ..Default::default()
        })
    }
}

pub fn translate_oauth_error(
    status: u16,
    body: &[u8],
    is_device_code_req: bool,
) -> (String, String) {
    let parsed = serde_json::from_slice::<OAuthErrorResponse>(body).ok();
    let code = parsed
        .as_ref()
        .map(|e| e.error.trim().to_owned())
        .unwrap_or_default();
    let desc = parsed
        .as_ref()
        .and_then(|e| e.error_description.as_deref())
        .map(|s| clean_descriptor_text(s.trim(), 200))
        .unwrap_or_default();

    let message = match code.as_str() {
        "invalid_scope" if is_device_code_req => format!(
            "Google 设备验证码接口拒绝了该 Scope（TV/受限输入客户端仅允许 {SCOPE_DRIVE_FILE}）；如需完整只读访问全部既有文件，请改用「桌面浏览器一键授权」或「手动粘贴回调」模式"
        ),
        "invalid_grant" => {
            "授权码或刷新令牌已失效 (invalid_grant)：可能是授权码已被使用、GCP 测试模式 7 天到期或授权已被撤销，请重新登录".into()
        }
        "invalid_client" | "unauthorized_client" => {
            "OAuth Client ID 或 Client Secret 无效（桌面应用客户端通常需一并填写 GOCSPX-... Client Secret）".into()
        }
        "access_denied" => "用户拒绝了 Google Drive 授权请求".into(),
        "expired_token" => "设备验证码已超时过期，请重新获取".into(),
        _ if !code.is_empty() && !desc.is_empty() => {
            format!("Google OAuth 错误 ({code})：{desc}")
        }
        _ if !code.is_empty() => format!("Google OAuth 错误：{code} (HTTP {status})"),
        _ => format!("Google OAuth 请求失败 (HTTP {status})"),
    };
    (code, message)
}

/// Per-window mutable form & interactive OAuth draft state for `gdrive.account`.
#[derive(Clone, Debug)]
pub struct AuthDraft {
    pub mode: String,
    pub token_kind: String,
    pub display_name: String,
    pub client_id: String,
    pub client_secret: String,
    pub default_root: RootPreference,
    pub acknowledge_abuse: bool,
    pub device_scope: String,
    pub status_message: Option<String>,
    pub loopback_auth_url: Option<String>,
    pub paste_pkce: Option<PastePkceSession>,
    pub device_flow: Option<DeviceFlowSession>,
}

impl Default for AuthDraft {
    fn default() -> Self {
        Self {
            mode: "desktop_loopback".into(),
            token_kind: "refresh_token".into(),
            display_name: String::new(),
            client_id: String::new(),
            client_secret: String::new(),
            default_root: RootPreference::Hub,
            acknowledge_abuse: false,
            device_scope: SCOPE_DRIVE_FILE.into(),
            status_message: None,
            loopback_auth_url: None,
            paste_pkce: None,
            device_flow: None,
        }
    }
}

impl AuthDraft {
    pub fn for_new_account() -> Self {
        Self::default()
    }

    pub fn for_existing_account(acct: &AccountRecord) -> Self {
        let mode = if acct.needs_reauth {
            acct.auth_mode.modal_mode_key().to_owned()
        } else {
            "settings_only".into()
        };
        let token_kind = if acct.auth_mode == AuthMode::AccessToken {
            "access_token".into()
        } else {
            "refresh_token".into()
        };
        Self {
            mode,
            token_kind,
            display_name: acct.display_name.clone(),
            client_id: acct.client_id.clone(),
            client_secret: String::new(),
            default_root: acct.default_root.clone(),
            acknowledge_abuse: acct.acknowledge_abuse,
            device_scope: SCOPE_DRIVE_FILE.into(),
            status_message: acct.needs_reauth.then(|| {
                "该账号当前登录凭证已过期或失效，请选择下方任一登录方式完成重新授权。".into()
            }),
            loopback_auth_url: None,
            paste_pkce: None,
            device_flow: None,
        }
    }
}

/// Active asynchronous OAuth login operation owned by a window.
pub enum ActiveAuthFlow {
    LoopbackBegin {
        client_id: String,
        client_secret: Option<String>,
    },
    LoopbackWaitBrowser {
        client_id: String,
        client_secret: Option<String>,
    },
    TokenExchange {
        auth_mode: AuthMode,
        client_id: String,
        client_secret: Option<String>,
        fallback_refresh_token: Option<String>,
        fetch: HttpFetch,
    },
    DeviceCodeRequest {
        client_id: String,
        client_secret: Option<String>,
        scope: String,
        fetch: HttpFetch,
    },
    DeviceTokenPoll {
        client_id: String,
        client_secret: Option<String>,
        fetch: HttpFetch,
    },
    AboutDiscovery {
        auth_mode: AuthMode,
        client_id: String,
        secret: AccountSecret,
        cached_token: CachedToken,
        fetch: HttpFetch,
    },
}

impl ActiveAuthFlow {
    pub fn cancel(self, host: &mut impl Host) {
        match self {
            Self::LoopbackBegin { .. } | Self::LoopbackWaitBrowser { .. } => {}
            Self::TokenExchange { fetch, .. }
            | Self::DeviceCodeRequest { fetch, .. }
            | Self::DeviceTokenPoll { fetch, .. }
            | Self::AboutDiscovery { fetch, .. } => fetch.cancel(host),
        }
    }

    pub fn is_loopback_listener(&self) -> bool {
        matches!(
            self,
            Self::LoopbackBegin { .. } | Self::LoopbackWaitBrowser { .. }
        )
    }
}

pub fn start_code_exchange(
    auth_mode: AuthMode,
    client_id: String,
    client_secret: Option<String>,
    code: &str,
    code_verifier: &str,
    redirect_uri: &str,
    host: &mut impl Host,
) -> Result<(ActiveAuthFlow, Id), ErrorCode> {
    let mut pairs = vec![
        ("client_id", client_id.as_str()),
        ("code", code),
        ("code_verifier", code_verifier),
        ("redirect_uri", redirect_uri),
        ("grant_type", "authorization_code"),
    ];
    if let Some(sec) = client_secret.as_deref().filter(|s| !s.is_empty()) {
        pairs.push(("client_secret", sec));
    }
    let (fetch, op) = HttpFetch::start_post_form(OAUTH_TOKEN_URL, &pairs, host)?;
    Ok((
        ActiveAuthFlow::TokenExchange {
            auth_mode,
            client_id,
            client_secret,
            fallback_refresh_token: None,
            fetch,
        },
        op,
    ))
}

pub fn start_refresh_token_validation(
    client_id: String,
    client_secret: Option<String>,
    refresh_token: String,
    host: &mut impl Host,
) -> Result<(ActiveAuthFlow, Id), ErrorCode> {
    let mut pairs = vec![
        ("client_id", client_id.as_str()),
        ("refresh_token", refresh_token.as_str()),
        ("grant_type", "refresh_token"),
    ];
    if let Some(sec) = client_secret.as_deref().filter(|s| !s.is_empty()) {
        pairs.push(("client_secret", sec));
    }
    let (fetch, op) = HttpFetch::start_post_form(OAUTH_TOKEN_URL, &pairs, host)?;
    Ok((
        ActiveAuthFlow::TokenExchange {
            auth_mode: AuthMode::RefreshToken,
            client_id,
            client_secret,
            fallback_refresh_token: Some(refresh_token),
            fetch,
        },
        op,
    ))
}

pub fn start_device_code_request(
    client_id: String,
    client_secret: Option<String>,
    scope: String,
    host: &mut impl Host,
) -> Result<(ActiveAuthFlow, Id), ErrorCode> {
    let pairs = [("client_id", client_id.as_str()), ("scope", scope.as_str())];
    let (fetch, op) = HttpFetch::start_post_form(OAUTH_DEVICE_URL, &pairs, host)?;
    Ok((
        ActiveAuthFlow::DeviceCodeRequest {
            client_id,
            client_secret,
            scope,
            fetch,
        },
        op,
    ))
}

pub fn start_device_token_poll(
    session: &DeviceFlowSession,
    host: &mut impl Host,
) -> Result<(ActiveAuthFlow, Id), ErrorCode> {
    let mut pairs = vec![
        ("client_id", session.client_id.as_str()),
        ("device_code", session.device_code.as_str()),
        ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
    ];
    if let Some(sec) = session.client_secret.as_deref().filter(|s| !s.is_empty()) {
        pairs.push(("client_secret", sec));
    }
    let (fetch, op) = HttpFetch::start_post_form(OAUTH_TOKEN_URL, &pairs, host)?;
    Ok((
        ActiveAuthFlow::DeviceTokenPoll {
            client_id: session.client_id.clone(),
            client_secret: session.client_secret.clone(),
            fetch,
        },
        op,
    ))
}

pub fn start_about_discovery(
    auth_mode: AuthMode,
    client_id: String,
    secret: AccountSecret,
    cached_token: CachedToken,
    host: &mut impl Host,
) -> Result<(ActiveAuthFlow, Id), ErrorCode> {
    let headers = bearer_headers(&cached_token.access_token);
    let (fetch, op) = HttpFetch::start_get(build_about_url(), headers, host)?;
    Ok((
        ActiveAuthFlow::AboutDiscovery {
            auth_mode,
            client_id,
            secret,
            cached_token,
            fetch,
        },
        op,
    ))
}

pub fn start_background_refresh_http(
    client_id: &str,
    client_secret: Option<&str>,
    refresh_token: &str,
    host: &mut impl Host,
) -> Result<(HttpFetch, Id), ErrorCode> {
    let mut pairs = vec![
        ("client_id", client_id),
        ("refresh_token", refresh_token),
        ("grant_type", "refresh_token"),
    ];
    if let Some(sec) = client_secret.filter(|s| !s.is_empty()) {
        pairs.push(("client_secret", sec));
    }
    HttpFetch::start_post_form(OAUTH_TOKEN_URL, &pairs, host)
}

pub struct PlannedAccountCommit {
    pub accounts: Vec<AccountRecord>,
    pub committed_account: AccountRecord,
    pub secret: AccountSecret,
    pub secret_json: String,
    pub cached_token: CachedToken,
    pub new_key: String,
    pub old_key: Option<String>,
    pub updated_existing: bool,
}

/// Resolves account deduplication / in-place re-authentication from `/drive/v3/about`
/// and prepares a 2-phase versioned credential commit (`cred.<32hex>` <= 2048 bytes).
#[allow(clippy::too_many_arguments)]
pub fn plan_account_commit(
    existing: &[AccountRecord],
    editing_id: Option<&str>,
    draft: &AuthDraft,
    auth_mode: AuthMode,
    client_id: String,
    mut secret: AccountSecret,
    cached_token: CachedToken,
    about: AboutResponse,
    existing_secrets: &std::collections::BTreeMap<String, AccountSecret>,
    nonce: &mut u64,
    host: &mut impl Host,
) -> Result<PlannedAccountCommit, String> {
    let email = clean_descriptor_text(about.user.email_address.trim(), 256);
    let google_name = clean_descriptor_text(about.user.display_name.trim(), 256);
    let permission_id = about
        .user
        .permission_id
        .map(|p| clean_descriptor_text(p.trim(), 128))
        .filter(|p| !p.is_empty());

    let custom_alias = clean_descriptor_text(draft.display_name.trim(), 256);

    // Match existing account: explicit `editing_id` first, else identity match by
    // `permission_id` or case-insensitive `email` unless user entered a distinct custom alias.
    let matched_idx = if let Some(edit_id) = editing_id {
        existing.iter().position(|a| a.account_id == edit_id)
    } else {
        existing.iter().position(|acct| {
            let same_identity = match (&permission_id, &acct.permission_id) {
                (Some(p1), Some(p2)) if !p1.is_empty() && !p2.is_empty() => p1 == p2,
                _ => !email.is_empty() && acct.email.eq_ignore_ascii_case(&email),
            };
            if !same_identity {
                return false;
            }
            let distinct_alias = !custom_alias.is_empty()
                && custom_alias != acct.display_name
                && !custom_alias.eq_ignore_ascii_case(&google_name)
                && !custom_alias.eq_ignore_ascii_case(&email);
            !distinct_alias
        })
    };

    if matched_idx.is_none() && existing.len() >= MAX_ACCOUNTS {
        return Err(format!(
            "最多支持同时添加 {MAX_ACCOUNTS} 个 Google Drive 账号"
        ));
    }

    let old_record = matched_idx.map(|idx| &existing[idx]);

    // Preserve previous refresh_token / client_secret when re-authenticating if Google omitted them.
    if let Some(prev) = old_record.and_then(|r| existing_secrets.get(&r.account_id)) {
        if secret.client_secret.is_none() && old_record.is_some_and(|r| r.client_id == client_id) {
            secret.client_secret = prev.client_secret.clone();
        }
        if secret.refresh_token.is_none()
            && auth_mode != AuthMode::AccessToken
            && old_record.is_some_and(|r| r.client_id == client_id)
        {
            secret.refresh_token = prev.refresh_token.clone();
        }
    }

    let secret_json = secret
        .encode_for_vault()
        .map_err(|_| "凭据体积超出宿主 2048 字节安全上限，请检查令牌格式".to_string())?;

    let account_id = match old_record {
        Some(prev) => prev.account_id.clone(),
        None => mint_account_id(existing, nonce, host)
            .map_err(|e| format!("无法生成账号标识：{}", iris_plugin_sdk::error_message(e)))?,
    };
    let old_key = old_record.map(|prev| prev.credential_key.clone());
    let new_key = mint_credential_key(existing, old_key.as_deref(), nonce, host)
        .map_err(|e| format!("无法生成凭据版本：{}", iris_plugin_sdk::error_message(e)))?;

    let display_name = if !custom_alias.is_empty() {
        custom_alias
    } else if !google_name.is_empty() {
        google_name
    } else if !email.is_empty() {
        email.clone()
    } else {
        account_id.clone()
    };

    let committed_account = AccountRecord {
        account_id,
        email,
        display_name,
        permission_id,
        client_id,
        auth_mode,
        default_root: draft.default_root.clone(),
        acknowledge_abuse: draft.acknowledge_abuse,
        credential_key: new_key.clone(),
        needs_reauth: false,
    };

    let mut accounts = existing.to_vec();
    if let Some(idx) = matched_idx {
        accounts[idx] = committed_account.clone();
    } else {
        accounts.push(committed_account.clone());
    }

    Ok(PlannedAccountCommit {
        accounts,
        committed_account,
        secret,
        secret_json,
        cached_token,
        new_key,
        old_key,
        updated_existing: matched_idx.is_some(),
    })
}

/// Decodes an `OpenAuth` completion JSON value, distinguishing `AuthRejected` (`oauth_error`)
/// from `AuthCode` (`code`, `code_verifier`, `redirect_uri`).
pub fn decode_open_auth_result(
    result: Value,
) -> Result<iris_plugin_sdk::api::v2::task_result::AuthCode, String> {
    if let Some(ok_obj) = result.get("ok").and_then(Value::as_object)
        && let Some(oauth_err) = ok_obj.get("oauth_error").and_then(Value::as_str)
    {
        let clean = clean_descriptor_text(oauth_err, 128);
        return Err(format!("Google 浏览器授权未完成：{clean}"));
    }
    match ops::completed_with_message::<iris_plugin_sdk::api::v2::task_result::AuthCode>(result) {
        Ok(code) => Ok(code),
        Err((err_code, Some(msg))) => Err(format!(
            "浏览器授权回调失败 ({})：{}",
            iris_plugin_sdk::error_message(err_code),
            clean_descriptor_text(&msg, 200)
        )),
        Err((err_code, None)) => Err(format!(
            "浏览器授权回调失败：{}",
            iris_plugin_sdk::error_message(err_code)
        )),
    }
}

pub fn decode_token_response(
    status: u16,
    body: &[u8],
    now_secs: u64,
    client_secret: Option<String>,
    fallback_refresh_token: Option<String>,
) -> Result<(AccountSecret, CachedToken), String> {
    if !(200..300).contains(&status) {
        let (_, msg) = translate_oauth_error(status, body, false);
        return Err(msg);
    }
    let parsed: TokenEndpointResponse = serde_json::from_slice(body)
        .map_err(|_| "Google OAuth /token 响应 JSON 解析失败".to_string())?;
    let access_token = parsed.access_token.trim().to_owned();
    if access_token.is_empty() {
        return Err("Google OAuth /token 返回了空的 access_token".into());
    }
    let expires_in = parsed.expires_in.unwrap_or(3600);
    let expires_at_epoch = Some(now_secs.saturating_add(expires_in.saturating_sub(30)));
    let refresh_token = parsed
        .refresh_token
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .or(fallback_refresh_token);

    let cached = CachedToken {
        access_token: access_token.clone(),
        expires_at_epoch,
    };
    let secret = AccountSecret {
        client_secret,
        refresh_token,
        access_token: Some(access_token),
        expires_at_epoch,
    };
    Ok((secret, cached))
}

#[allow(dead_code)]
pub fn decode_store_write_ok(value: Value) -> bool {
    completed::<iris_plugin_sdk::api::v2::task_result::StoreWrite>(value).is_ok_and(|w| w.stored)
}
